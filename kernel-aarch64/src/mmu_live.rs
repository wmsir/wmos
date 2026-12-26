//! Live ARM64 Stage-1 Hardware MMU (`SCTLR_EL1.M = 1`) Activation & Dynamic 32 GiB DTB `/memory` Probe.
//!
//! Pure `#![no_std]`, zero-float, zero-heap module providing an identity-mapped VMSAv8-64
//! translation hierarchy backed by two static `4 KiB`-aligned tables (`LIVE_L0` and `LIVE_L1`,
//! `8 KiB` total in `.bss`):
//! - `L0[0]` -> `L1` table descriptor (`0b11`).
//! - `L1[0]` (`0x0000_0000 ..= 0x3FFF_FFFF`): `1 GiB` Device-nGnRnE block (`PXN=1`, `UXN=1`, `SH=0b00`).
//! - `L1[1..=32]` (`0x4000_0000 ..= 0x8_3FFF_FFFF`): dynamically populated `1 GiB` Normal WB-RA-WA
//!   blocks (`PXN=0`, `UXN=1`, `SH=0b11`, `AF=1`, `MAIR Attr0`) scaling from `128 MiB` QEMU `virt`
//!   up to `32 GiB` physical RAM (`8 GiB` Pi 5, `16 GiB` Snapdragon 8 Gen 3, `24/32 GiB` RK3588).
//!
//! Clears `SCTLR_EL1.WXN` (bit 19) before enabling `M | C | I` so EL1 code in `L1[1]` executes
//! without a Permission Fault, probes hardware FDT `/memory` banks, expands `LIVE_L1` with
//! `tlbi vmalle1` synchronization, and registers usable expansion RAM above `0x4600_0000` (`> 16 MiB`)
//! into [`crate::alloc_heap::register_high_ram_arena`].

use core::alloc::Layout;
use core::cell::UnsafeCell;
use core::ptr::{null_mut, read_volatile, write_volatile};
use core::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};

use crate::dtb::{
    parse_dtb, parse_fdt_header, FDT_BEGIN_NODE, FDT_END, FDT_END_NODE, FDT_HEADER_SIZE, FDT_MAGIC,
    FDT_NOP, FDT_PROP,
};

/// Number of 64-bit descriptors in a `4 KiB` VMSAv8-64 translation table.
pub const ENTRIES_PER_TABLE: usize = 512;
/// `4 KiB` page/table alignment mask (`0xFFF`).
pub const PAGE_MASK: u64 = 0xFFF;
/// `1 GiB` L1 block span (`1 << 30`).
pub const BLOCK_1G_SIZE: u64 = 0x4000_0000;
/// `1 GiB` block alignment mask (`0x3FFF_FFFF`).
pub const BLOCK_1G_MASK: u64 = BLOCK_1G_SIZE - 1;
/// 48-bit table Output Address mask (bits `[47:12]`).
pub const OA_MASK: u64 = 0x0000_FFFF_FFFF_F000;
/// 48-bit `1 GiB` L1 block Output Address mask (bits `[47:30]`).
pub const BLOCK_1G_OA_MASK: u64 = 0x0000_FFFF_C000_0000;

/// Maximum dynamic physical RAM capacity (`32 GiB`) identity-mapped via `LIVE_L1[1..=32]`.
pub const MAX_ARM64_RAM_GIB: usize = 32;
/// Upper physical address ceiling (`0x8_4000_0000`) for `32 GiB` RAM starting at `0x4000_0000`.
pub const MAX_ARM64_RAM_END_PA: u64 =
    NORMAL_BASE_PA + (MAX_ARM64_RAM_GIB as u64) * BLOCK_1G_SIZE;
/// Reserved physical address ceiling (`0x4600_0000`, first `96 MiB` of RAM) protecting hardware
/// DTB (`0x4000_0000` / `0x4400_0000`), kernel image (`0x4008_0000`), `.bss`, stack, and EL0 arena.
pub const SAFE_KERNEL_DTB_RESERVE_END_PA: u64 = 0x4600_0000;
/// Minimum usable physical RAM threshold (`16 MiB`) above [`SAFE_KERNEL_DTB_RESERVE_END_PA`]
/// required before registering a high-RAM expansion arena.
pub const MIN_EXPANSION_ARENA_BYTES: u64 = 16 * 1024 * 1024;
/// Maximum number of physical DRAM banks extracted from FDT `/memory` nodes.
pub const MAX_DTB_MEM_BANKS: usize = 16;

/// Descriptor type mask (bits `[1:0]`).
pub const DESC_TYPE_MASK: u64 = 0b11;
/// Valid descriptor bit (bit 0).
pub const DESC_VALID: u64 = 1 << 0;
/// Table descriptor bit (bit 1; combined with `DESC_VALID` gives `0b11`).
pub const DESC_TABLE: u64 = 1 << 1;

/// `AttrIndx[2:0]` mask (bits `[4:2]`).
pub const ATTR_INDX_MASK: u64 = 0b111 << 2;
/// `MAIR_EL1` attribute index 0: Normal WB-RA-WA (`0xFF`).
pub const ATTR_NORMAL_IDX: u64 = 0;
/// `MAIR_EL1` attribute index 1: Device-nGnRnE (`0x00`).
pub const ATTR_DEVICE_IDX: u64 = 1;
/// `MAIR_EL1` value: `Attr0 = 0xFF` (Normal WB-RA-WA), `Attr1 = 0x00` (Device-nGnRnE).
pub const MAIR_VALUE: u64 = (0x00u64 << 8) | 0xFFu64;

/// Access permissions `AP[2:1]` mask (bits `[7:6]`).
pub const AP_MASK: u64 = 0b11 << 6;
/// Access permissions `AP[2:1] = 0b00`: EL1 Read/Write, EL0 No Access.
pub const AP_EL1_RW: u64 = 0 << 6;

/// Shareability `SH[1:0]` mask (bits `[9:8]`).
pub const SH_MASK: u64 = 0b11 << 8;
/// Non-Shareable (`SH[1:0] = 0b00`, used for Device-nGnRnE).
pub const SH_NONE: u64 = 0 << 8;
/// Inner Shareable (`SH[1:0] = 0b11`, used for Normal cacheable RAM).
pub const SH_INNER: u64 = 0b11 << 8;

/// Access Flag (`AF`, bit 10).
pub const AF: u64 = 1 << 10;
/// Privileged Execute-Never (`PXN`, bit 53).
pub const PXN: u64 = 1 << 53;
/// Unprivileged Execute-Never (`UXN`, bit 54).
pub const UXN: u64 = 1 << 54;

/// Base physical address mapped by `L1[0]` (`0x0000_0000 ..= 0x3FFF_FFFF`, MMIO peripherals).
pub const DEVICE_BASE_PA: u64 = 0x0000_0000;
/// Base physical address mapped by `L1[1]` (`0x4000_0000 ..= 0x7FFF_FFFF`, RAM + DTB + kernel).
pub const NORMAL_BASE_PA: u64 = 0x4000_0000;
/// Standard QEMU `virt` hardware DTB address at RAM base.
pub const QEMU_VIRT_DTB_BASE: usize = 0x4000_0000;
/// Secondary QEMU `virt` bare-metal ELF loader DTB address (`+64 MiB` into RAM, well clear of the kernel at `0x4008_0000`).
pub const QEMU_VIRT_DTB_LOADER_BASE: usize = 0x4400_0000;
/// Upper sanity bound (`2 MiB`) enforced before slicing a hardware DTB from memory.
pub const MAX_HW_DTB_SIZE: u32 = 2 * 1024 * 1024;

/// `TCR_EL1` IPS field shift (`bits [34:32]`).
pub const TCR_IPS_SHIFT: u64 = 32;
/// `TCR_EL1` IPS field mask (`bits [34:32]`).
pub const TCR_IPS_MASK: u64 = 0b111 << TCR_IPS_SHIFT;
/// `TCR_EL1.IPS` encoding `0b000`: 32-bit PA (`4 GiB`).
#[allow(dead_code)]
pub const TCR_IPS_32BIT: u64 = 0b000;
/// `TCR_EL1.IPS` encoding `0b001`: 36-bit PA (`64 GiB`).
pub const TCR_IPS_36BIT: u64 = 0b001;
/// Default safe IPS encoding (`0b010` = 40-bit PA, `1 TiB`), supported on every Cortex-A72.
pub const TCR_IPS_40BIT: u64 = 0b010;
/// `TCR_EL1.IPS` encoding `0b011`: 42-bit PA (`4 TiB`).
#[allow(dead_code)]
pub const TCR_IPS_42BIT: u64 = 0b011;
/// `TCR_EL1.IPS` encoding `0b100`: 44-bit PA (`16 TiB`).
pub const TCR_IPS_44BIT: u64 = 0b100;
/// `TCR_EL1.IPS` encoding `0b101`: 48-bit PA (`256 TiB`).
pub const TCR_IPS_48BIT: u64 = 0b101;

/// `TCR_EL1.EPD1` (bit 23): disables `TTBR1_EL1` table walks until the upper half is mapped.
pub const TCR_EPD1: u64 = 1 << 23;
/// `TCR_EL1` base value (`T0SZ=16`, `TG0=4K`, `SH0=IS`, `ORGN0=WBWA`, `IRGN0=WBWA`,
/// `T1SZ=16`, `EPD1=1`, `TG1=4K`, `SH1=IS`, `ORGN1=WBWA`, `IRGN1=WBWA`), without `IPS`.
pub const TCR_LIVE_BASE: u64 = (16u64 << 0)
    | (1u64 << 8)
    | (1u64 << 10)
    | (3u64 << 12)
    | (0u64 << 14)
    | (16u64 << 16)
    | TCR_EPD1
    | (1u64 << 24)
    | (1u64 << 26)
    | (3u64 << 28)
    | (2u64 << 30);

/// `SCTLR_EL1.M` (bit 0): Stage-1 EL1/EL0 MMU enable.
pub const SCTLR_M: u64 = 1 << 0;
/// `SCTLR_EL1.C` (bit 2): Data and unified cache enable.
pub const SCTLR_C: u64 = 1 << 2;
/// `SCTLR_EL1.I` (bit 12): Instruction cache enable.
pub const SCTLR_I: u64 = 1 << 12;
/// `SCTLR_EL1.WXN` (bit 19): Write permission implies XN (must be cleared for RWX `L1[1]`).
pub const SCTLR_WXN: u64 = 1 << 19;

const FDT_MAX_WALK_DEPTH: usize = 16;

/// Single physical DRAM bank `(base_pa, size_bytes)` decoded from an FDT `/memory` node.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DtbMemoryBank {
    pub base_pa: u64,
    pub size_bytes: u64,
}

impl DtbMemoryBank {
    pub const fn empty() -> Self {
        Self {
            base_pa: 0,
            size_bytes: 0,
        }
    }

    #[inline]
    pub const fn end_pa(&self) -> u64 {
        self.base_pa.saturating_add(self.size_bytes)
    }
}

/// Aggregated physical memory map extracted from FDT `/memory` (`device_type = "memory"`
/// or `memory` / `memory@...`) nodes across 1-cell and 2-cell 64-bit `reg` tuples.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DtbMemoryMap {
    pub banks: [DtbMemoryBank; MAX_DTB_MEM_BANKS],
    pub bank_count: usize,
    pub total_bytes: u64,
    pub min_base_pa: u64,
    pub max_end_pa: u64,
}

impl DtbMemoryMap {
    pub const fn empty() -> Self {
        Self {
            banks: [DtbMemoryBank::empty(); MAX_DTB_MEM_BANKS],
            bank_count: 0,
            total_bytes: 0,
            min_base_pa: 0,
            max_end_pa: 0,
        }
    }

    fn push_bank(&mut self, base_pa: u64, size_bytes: u64) {
        if size_bytes == 0 || self.bank_count >= MAX_DTB_MEM_BANKS {
            return;
        }
        let end_pa = base_pa.saturating_add(size_bytes);
        if self.bank_count == 0 || base_pa < self.min_base_pa {
            self.min_base_pa = base_pa;
        }
        if end_pa > self.max_end_pa {
            self.max_end_pa = end_pa;
        }
        self.banks[self.bank_count] = DtbMemoryBank {
            base_pa,
            size_bytes,
        };
        self.bank_count += 1;
        self.total_bytes = self.total_bytes.saturating_add(size_bytes);
    }
}

/// Encodes `AttrIndx[2:0]` into descriptor bits `[4:2]`.
#[inline]
pub const fn attr_index(idx: u64) -> u64 {
    (idx & 0b111) << 2
}

/// Computes baseline `TCR_EL1` from `ID_AA64MMFR0_EL1`, clamping `IPS` to `min(PARange, 40-bit)`.
#[inline]
pub const fn compute_tcr_el1(id_aa64mmfr0: u64) -> u64 {
    let parange = id_aa64mmfr0 & 0xF;
    let ips = if parange < TCR_IPS_40BIT {
        parange
    } else {
        TCR_IPS_40BIT
    };
    TCR_LIVE_BASE | (ips << TCR_IPS_SHIFT)
}

/// Computes dynamic `TCR_EL1` for physical ceiling `max_pa`, automatically upgrading `IPS`
/// across `40-bit (1 TiB)`, `44-bit (16 TiB)`, and `48-bit (256 TiB)` while clamping safely
/// to `min(ID_AA64MMFR0_EL1.PARange, 48-bit)`.
#[inline]
pub const fn compute_dynamic_tcr_el1(id_aa64mmfr0: u64, max_pa: u64) -> u64 {
    let parange = id_aa64mmfr0 & 0xF;
    let hw_cap = if parange > TCR_IPS_48BIT {
        TCR_IPS_48BIT
    } else {
        parange
    };
    let desired_ips = if max_pa > (1u64 << 44) {
        TCR_IPS_48BIT
    } else if max_pa > (1u64 << 40) {
        TCR_IPS_44BIT
    } else {
        TCR_IPS_40BIT
    };
    let ips = if desired_ips < hw_cap {
        desired_ips
    } else {
        hw_cap
    };
    TCR_LIVE_BASE | (ips << TCR_IPS_SHIFT)
}

/// Encodes an L0 table descriptor pointing to a `4 KiB`-aligned 48-bit physical L1 table.
#[inline]
pub const fn encode_l0_table_desc(l1_table_phys: u64) -> Option<u64> {
    if (l1_table_phys & PAGE_MASK) != 0 || (l1_table_phys & !OA_MASK) != 0 {
        return None;
    }
    Some((l1_table_phys & OA_MASK) | DESC_VALID | DESC_TABLE)
}

/// Encodes a `1 GiB` L1 Device-nGnRnE block descriptor (`EL1 RW`, `SH_NONE`, `AF`, `PXN`, `UXN`).
#[inline]
pub const fn encode_l1_device_block(base_pa: u64) -> Option<u64> {
    if (base_pa & BLOCK_1G_MASK) != 0 || (base_pa & !BLOCK_1G_OA_MASK) != 0 {
        return None;
    }
    Some(
        (base_pa & BLOCK_1G_OA_MASK)
            | DESC_VALID
            | AF
            | SH_NONE
            | AP_EL1_RW
            | PXN
            | UXN
            | attr_index(ATTR_DEVICE_IDX),
    )
}

/// Encodes a `1 GiB` L1 Normal WB-RA-WA block descriptor (`EL1 RW`, `SH_INNER`, `AF`, `PXN=0`, `UXN=1`).
#[inline]
pub const fn encode_l1_normal_block(base_pa: u64) -> Option<u64> {
    if (base_pa & BLOCK_1G_MASK) != 0 || (base_pa & !BLOCK_1G_OA_MASK) != 0 {
        return None;
    }
    Some(
        (base_pa & BLOCK_1G_OA_MASK)
            | DESC_VALID
            | AF
            | SH_INNER
            | AP_EL1_RW
            | UXN
            | attr_index(ATTR_NORMAL_IDX),
    )
}

/// Populates `1 GiB` L1 Normal WB-RA-WA RAM block descriptors in `l1[1..=blocks]` covering
/// `NORMAL_BASE_PA` (`0x4000_0000`) up to `ram_end_pa` (clamped to [`MAX_ARM64_RAM_GIB`] = `32 GiB`,
/// `0x8_4000_0000`). Always maps at least `L1[1]` (`1 GiB`) and zeroes unused trailing slots
/// `l1[(blocks + 1)..=33]`. Returns the number of mapped `1 GiB` RAM blocks (`1..=32`).
pub fn populate_dynamic_l1_ram_blocks(
    l1: &mut [u64; ENTRIES_PER_TABLE],
    ram_end_pa: u64,
) -> usize {
    let clamped_end = if ram_end_pa > MAX_ARM64_RAM_END_PA {
        MAX_ARM64_RAM_END_PA
    } else {
        ram_end_pa
    };
    let blocks = if clamped_end <= NORMAL_BASE_PA + BLOCK_1G_SIZE {
        1usize
    } else {
        let span = clamped_end - NORMAL_BASE_PA;
        let count = ((span + BLOCK_1G_MASK) / BLOCK_1G_SIZE) as usize;
        if count > MAX_ARM64_RAM_GIB {
            MAX_ARM64_RAM_GIB
        } else {
            count
        }
    };

    let mut i = 0usize;
    while i < blocks {
        let slot = 1 + i;
        let pa = NORMAL_BASE_PA + (i as u64) * BLOCK_1G_SIZE;
        if let Some(desc) = encode_l1_normal_block(pa) {
            // SAFETY: `slot` is in `1..=32`, well within `[u64; 512]`.
            unsafe {
                write_volatile(&mut l1[slot], desc);
            }
        }
        i += 1;
    }

    let mut clear_slot = 1 + blocks;
    while clear_slot <= MAX_ARM64_RAM_GIB + 1 {
        // SAFETY: `clear_slot <= 33 < 512`.
        unsafe {
            write_volatile(&mut l1[clear_slot], 0);
        }
        clear_slot += 1;
    }

    blocks
}

#[derive(Clone, Copy)]
struct MemWalkFrame<'a> {
    is_memory: bool,
    disabled: bool,
    child_addr_cells: u32,
    child_size_cells: u32,
    parent_addr_cells: u32,
    parent_size_cells: u32,
    reg_bytes: Option<&'a [u8]>,
}

impl<'a> MemWalkFrame<'a> {
    const fn empty(default_addr_cells: u32, default_size_cells: u32) -> Self {
        Self {
            is_memory: false,
            disabled: false,
            child_addr_cells: default_addr_cells,
            child_size_cells: default_size_cells,
            parent_addr_cells: default_addr_cells,
            parent_size_cells: default_size_cells,
            reg_bytes: None,
        }
    }
}

#[inline]
fn fdt_read_be_u32(buf: &[u8], off: usize) -> Option<u32> {
    let end = off.checked_add(4)?;
    let s = buf.get(off..end)?;
    Some(u32::from_be_bytes([s[0], s[1], s[2], s[3]]))
}

#[inline]
fn fdt_read_be_u64(buf: &[u8], off: usize) -> Option<u64> {
    let end = off.checked_add(8)?;
    let s = buf.get(off..end)?;
    Some(u64::from_be_bytes([
        s[0], s[1], s[2], s[3], s[4], s[5], s[6], s[7],
    ]))
}

#[inline]
fn fdt_align4(n: usize) -> Option<usize> {
    n.checked_add(3).map(|v| v & !3)
}

#[inline]
fn fdt_read_cstr(buf: &[u8], off: usize) -> Option<(&[u8], usize)> {
    let tail = buf.get(off..)?;
    let mut idx = 0usize;
    while idx < tail.len() {
        if tail[idx] == 0 {
            return Some((&tail[..idx], off + idx));
        }
        idx += 1;
    }
    None
}

#[inline]
fn fdt_trim_nul(bytes: &[u8]) -> &[u8] {
    let mut end = bytes.len();
    while end > 0 && bytes[end - 1] == 0 {
        end -= 1;
    }
    &bytes[..end]
}

#[inline]
fn fdt_read_cells(buf: &[u8], off: usize, cells: u32) -> Option<u64> {
    match cells {
        1 => fdt_read_be_u32(buf, off).map(|v| v as u64),
        2 => fdt_read_be_u64(buf, off),
        _ => None,
    }
}

/// Parses all `/memory` (`device_type = "memory"` or `memory` / `memory@...`) physical DRAM
/// banks from an IEEE 1275 FDT blob, supporting 1-cell (`32-bit`) and 2-cell (`64-bit`)
/// `(base_pa, size_bytes)` tuples across single-node and multi-node SoC devicetrees.
///
/// `address_cells` and `size_cells` supply the root fallback cell widths (`1` or `2`), which
/// are automatically overridden if the FDT root `/` node declares explicit `#address-cells`
/// or `#size-cells` properties.
pub fn probe_dtb_memory_banks(
    dtb_bytes: &[u8],
    address_cells: u32,
    size_cells: u32,
) -> DtbMemoryMap {
    let mut out = DtbMemoryMap::empty();
    if address_cells == 0 || address_cells > 2 || size_cells == 0 || size_cells > 2 {
        return out;
    }
    let hdr = match parse_fdt_header(dtb_bytes) {
        Ok(h) => h,
        Err(_) => return out,
    };
    if hdr.totalsize > MAX_HW_DTB_SIZE {
        return out;
    }

    let struct_off = hdr.off_dt_struct as usize;
    let struct_end = struct_off + (hdr.size_dt_struct as usize);
    let dt_struct = &dtb_bytes[struct_off..struct_end];

    let strings_off = hdr.off_dt_strings as usize;
    let strings_end = strings_off + (hdr.size_dt_strings as usize);
    let dt_strings = &dtb_bytes[strings_off..strings_end];

    let mut stack = [MemWalkFrame::empty(address_cells, size_cells); FDT_MAX_WALK_DEPTH];
    let mut depth = 0usize;
    let mut pos = 0usize;

    while pos < dt_struct.len() {
        let token = match fdt_read_be_u32(dt_struct, pos) {
            Some(t) => t,
            None => return DtbMemoryMap::empty(),
        };
        pos += 4;

        match token {
            FDT_NOP => {}
            FDT_BEGIN_NODE => {
                if depth >= FDT_MAX_WALK_DEPTH {
                    return DtbMemoryMap::empty();
                }
                let (name, nul_idx) = match fdt_read_cstr(dt_struct, pos) {
                    Some(v) => v,
                    None => return DtbMemoryMap::empty(),
                };
                let next_pos = match fdt_align4(nul_idx + 1) {
                    Some(p) if p <= dt_struct.len() => p,
                    _ => return DtbMemoryMap::empty(),
                };
                pos = next_pos;

                let (p_addr, p_size) = if depth >= 1 {
                    (
                        stack[depth - 1].child_addr_cells,
                        stack[depth - 1].child_size_cells,
                    )
                } else {
                    (address_cells, size_cells)
                };

                let mut frame = MemWalkFrame::empty(address_cells, size_cells);
                frame.parent_addr_cells = p_addr;
                frame.parent_size_cells = p_size;
                frame.is_memory =
                    name == b"memory" || (name.len() > 7 && &name[..7] == b"memory@");
                stack[depth] = frame;
                depth += 1;
            }
            FDT_END_NODE => {
                if depth == 0 {
                    return DtbMemoryMap::empty();
                }
                depth -= 1;
                let frame = stack[depth];
                if frame.is_memory && !frame.disabled {
                    if let Some(reg) = frame.reg_bytes {
                        let ac = frame.parent_addr_cells;
                        let sc = frame.parent_size_cells;
                        if (ac == 1 || ac == 2) && (sc == 1 || sc == 2) {
                            let addr_b = (ac as usize) * 4;
                            let size_b = (sc as usize) * 4;
                            let step = addr_b + size_b;
                            let mut off = 0usize;
                            while off + step <= reg.len() {
                                if let (Some(base), Some(sz)) = (
                                    fdt_read_cells(reg, off, ac),
                                    fdt_read_cells(reg, off + addr_b, sc),
                                ) {
                                    out.push_bank(base, sz);
                                }
                                off += step;
                            }
                        }
                    }
                }
            }
            FDT_PROP => {
                if depth == 0 {
                    return DtbMemoryMap::empty();
                }
                let prop_len = match fdt_read_be_u32(dt_struct, pos) {
                    Some(n) => n as usize,
                    None => return DtbMemoryMap::empty(),
                };
                let nameoff = match fdt_read_be_u32(dt_struct, pos + 4) {
                    Some(n) => n as usize,
                    None => return DtbMemoryMap::empty(),
                };
                pos += 8;

                let val_end = match pos.checked_add(prop_len) {
                    Some(e) if e <= dt_struct.len() => e,
                    _ => return DtbMemoryMap::empty(),
                };
                let next_pos = match fdt_align4(val_end) {
                    Some(p) if p <= dt_struct.len() => p,
                    _ => return DtbMemoryMap::empty(),
                };
                let val = &dt_struct[pos..val_end];
                pos = next_pos;

                let (prop_name, _) = match fdt_read_cstr(dt_strings, nameoff) {
                    Some(v) => v,
                    None => return DtbMemoryMap::empty(),
                };

                let frame = &mut stack[depth - 1];
                match prop_name {
                    b"#address-cells" => {
                        if val.len() == 4 {
                            if let Some(c) = fdt_read_be_u32(val, 0) {
                                if c == 1 || c == 2 {
                                    frame.child_addr_cells = c;
                                }
                            }
                        }
                    }
                    b"#size-cells" => {
                        if val.len() == 4 {
                            if let Some(c) = fdt_read_be_u32(val, 0) {
                                if c == 1 || c == 2 {
                                    frame.child_size_cells = c;
                                }
                            }
                        }
                    }
                    b"device_type" => {
                        if fdt_trim_nul(val) == b"memory" {
                            frame.is_memory = true;
                        }
                    }
                    b"status" => {
                        let st = fdt_trim_nul(val);
                        if st == b"disabled" || st == b"fail" {
                            frame.disabled = true;
                        }
                    }
                    b"reg" => {
                        frame.reg_bytes = Some(val);
                    }
                    _ => {}
                }
            }
            FDT_END => {
                if depth != 0 {
                    return DtbMemoryMap::empty();
                }
                return out;
            }
            _ => return DtbMemoryMap::empty(),
        }
    }

    DtbMemoryMap::empty()
}

/// Registers any usable physical RAM spans above [`SAFE_KERNEL_DTB_RESERVE_END_PA`] (`0x4600_0000`)
/// into [`crate::alloc_heap::register_high_ram_arena`] when total usable expansion RAM exceeds
/// [`MIN_EXPANSION_ARENA_BYTES`] (`16 MiB`).
fn register_dtb_expansion_ram(mem_map: &DtbMemoryMap) {
    let mut usable_total = 0u64;
    let mut i = 0usize;
    while i < mem_map.bank_count {
        let bank = mem_map.banks[i];
        let start = if bank.base_pa < SAFE_KERNEL_DTB_RESERVE_END_PA {
            SAFE_KERNEL_DTB_RESERVE_END_PA
        } else {
            bank.base_pa
        };
        let end = if bank.end_pa() > MAX_ARM64_RAM_END_PA {
            MAX_ARM64_RAM_END_PA
        } else {
            bank.end_pa()
        };
        if end > start {
            usable_total = usable_total.saturating_add(end - start);
        }
        i += 1;
    }

    if usable_total <= MIN_EXPANSION_ARENA_BYTES {
        return;
    }

    let mut j = 0usize;
    while j < mem_map.bank_count {
        let bank = mem_map.banks[j];
        let arena_base = if bank.base_pa < SAFE_KERNEL_DTB_RESERVE_END_PA {
            SAFE_KERNEL_DTB_RESERVE_END_PA
        } else {
            bank.base_pa
        };
        let arena_end = if bank.end_pa() > MAX_ARM64_RAM_END_PA {
            MAX_ARM64_RAM_END_PA
        } else {
            bank.end_pa()
        };
        if arena_end > arena_base {
            let arena_size = arena_end - arena_base;
            crate::alloc_heap::register_high_ram_arena(arena_base, arena_size);
        }
        j += 1;
    }
}

/// Runtime snapshot returned after live MMU activation and hardware DTB probing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LiveMmuStatus {
    pub enabled: bool,
    pub sctlr_el1: u64,
    pub ttbr0_el1: u64,
    pub tcr_el1: u64,
    pub hw_dtb_found: bool,
    pub hw_dtb_size: u32,
    pub hw_dtb_nodes: usize,
}

#[repr(C, align(4096))]
struct LivePageTable {
    entries: [u64; ENTRIES_PER_TABLE],
}

impl LivePageTable {
    const fn zeroed() -> Self {
        Self {
            entries: [0u64; ENTRIES_PER_TABLE],
        }
    }
}

#[repr(C, align(4096))]
struct SyncPageTable(UnsafeCell<LivePageTable>);

// SAFETY: `LIVE_L0` and `LIVE_L1` are written during single-threaded early EL1 boot
// with explicit `dsb ish` / `tlbi vmalle1` / `isb` synchronization.
unsafe impl Sync for SyncPageTable {}

static LIVE_L0: SyncPageTable = SyncPageTable(UnsafeCell::new(LivePageTable::zeroed()));
static LIVE_L1: SyncPageTable = SyncPageTable(UnsafeCell::new(LivePageTable::zeroed()));
static LIVE_MMU_ENABLED: AtomicBool = AtomicBool::new(false);
static LIVE_MAPPED_RAM_BLOCKS: AtomicUsize = AtomicUsize::new(0);
static LIVE_DETECTED_RAM_BYTES: AtomicU64 = AtomicU64::new(0);

/// Returns the number of `1 GiB` L1 Normal RAM blocks currently populated in `LIVE_L1`.
#[allow(dead_code)]
pub fn live_mapped_ram_blocks() -> usize {
    LIVE_MAPPED_RAM_BLOCKS.load(Ordering::Acquire)
}

/// Returns total physical DRAM bytes detected from hardware/sample FDT `/memory` probing.
#[allow(dead_code)]
pub fn live_detected_ram_bytes() -> u64 {
    LIVE_DETECTED_RAM_BYTES.load(Ordering::Acquire)
}

fn populate_identity_tables() -> Option<(u64, u64)> {
    let l0_ptr = LIVE_L0.0.get();
    let l1_ptr = LIVE_L1.0.get();
    let l0_phys = l0_ptr as u64;
    let l1_phys = l1_ptr as u64;

    let l0_entry0 = encode_l0_table_desc(l1_phys)?;
    if (l0_phys & PAGE_MASK) != 0 || (l0_phys & !OA_MASK) != 0 {
        return None;
    }
    let l1_entry0 = encode_l1_device_block(DEVICE_BASE_PA)?;
    let l1_entry1 = encode_l1_normal_block(NORMAL_BASE_PA)?;

    // SAFETY: Both pointers reference valid static `4 KiB`-aligned `.bss` tables.
    // Volatile writes ensure descriptors are emitted before subsequent barriers/TTBR0 load.
    unsafe {
        write_volatile(&mut (*l1_ptr).entries[0], l1_entry0);
        write_volatile(&mut (*l1_ptr).entries[1], l1_entry1);
        write_volatile(&mut (*l0_ptr).entries[0], l0_entry0);
    }
    LIVE_MAPPED_RAM_BLOCKS.store(1, Ordering::Release);
    Some((l0_phys, l1_phys))
}

fn read_be_u32_volatile(base: usize, offset: usize) -> u32 {
    let ptr = (base + offset) as *const u8;
    // SAFETY: Caller ensures `base + offset .. base + offset + 4` lies inside mapped RAM.
    unsafe {
        u32::from_be_bytes([
            read_volatile(ptr),
            read_volatile(ptr.add(1)),
            read_volatile(ptr.add(2)),
            read_volatile(ptr.add(3)),
        ])
    }
}

/// Validates big-endian FDT magic (`0xD00DFEED`) and `totalsize <= 2 MiB`, then parses `blob`
/// with `crate::dtb::parse_dtb`. Returns `(found, totalsize, node_count)`.
pub fn probe_dtb_slice(blob: &[u8]) -> (bool, u32, usize) {
    if blob.len() < FDT_HEADER_SIZE {
        return (false, 0, 0);
    }
    let magic = u32::from_be_bytes([blob[0], blob[1], blob[2], blob[3]]);
    if magic != FDT_MAGIC {
        return (false, 0, 0);
    }
    let totalsize = u32::from_be_bytes([blob[4], blob[5], blob[6], blob[7]]);
    if totalsize < FDT_HEADER_SIZE as u32 || totalsize > MAX_HW_DTB_SIZE {
        return (false, 0, 0);
    }
    let total_usize = totalsize as usize;
    if total_usize > blob.len() {
        return (false, 0, 0);
    }
    match parse_dtb(&blob[..total_usize]) {
        Ok(summary) => (true, summary.total_size, summary.node_count),
        Err(_) => (false, 0, 0),
    }
}

#[cfg(target_arch = "aarch64")]
fn probe_hw_dtb_at_with_mem(base: usize) -> (bool, u32, usize, DtbMemoryMap) {
    let magic = read_be_u32_volatile(base, 0);
    if magic != FDT_MAGIC {
        return (false, 0, 0, DtbMemoryMap::empty());
    }
    let totalsize = read_be_u32_volatile(base, 4);
    if totalsize < FDT_HEADER_SIZE as u32 || totalsize > MAX_HW_DTB_SIZE {
        return (false, 0, 0, DtbMemoryMap::empty());
    }
    let end = match (base as u64).checked_add(totalsize as u64) {
        Some(v) if v <= NORMAL_BASE_PA + BLOCK_1G_SIZE => v,
        _ => return (false, 0, 0, DtbMemoryMap::empty()),
    };
    let _ = end;
    // SAFETY: Magic `0xD00DFEED` and `FDT_HEADER_SIZE <= totalsize <= 2 MiB` are verified
    // inside the identity-mapped `L1[1]` RAM region (`0x4000_0000 ..= 0x7FFF_FFFF`).
    let blob = unsafe { core::slice::from_raw_parts(base as *const u8, totalsize as usize) };
    let (found, sz, nodes) = probe_dtb_slice(blob);
    if !found {
        return (false, 0, 0, DtbMemoryMap::empty());
    }
    let mem_map = probe_dtb_memory_banks(blob, 2, 1);
    (true, sz, nodes, mem_map)
}

#[cfg(target_arch = "aarch64")]
fn probe_hw_dtb_default_with_mem() -> (bool, u32, usize, DtbMemoryMap) {
    let first = probe_hw_dtb_at_with_mem(QEMU_VIRT_DTB_BASE);
    if first.0 {
        return first;
    }
    probe_hw_dtb_at_with_mem(QEMU_VIRT_DTB_LOADER_BASE)
}

#[cfg(target_arch = "aarch64")]
#[inline]
fn read_sctlr_el1() -> u64 {
    let val: u64;
    // SAFETY: `SCTLR_EL1` is readable at EL1 with no memory side effects.
    unsafe {
        core::arch::asm!("mrs {}, sctlr_el1", out(reg) val, options(nomem, nostack, preserves_flags));
    }
    val
}

#[cfg(target_arch = "aarch64")]
#[inline]
fn read_ttbr0_el1() -> u64 {
    let val: u64;
    // SAFETY: `TTBR0_EL1` is readable at EL1 with no memory side effects.
    unsafe {
        core::arch::asm!("mrs {}, ttbr0_el1", out(reg) val, options(nomem, nostack, preserves_flags));
    }
    val
}

#[cfg(target_arch = "aarch64")]
#[inline]
fn read_tcr_el1() -> u64 {
    let val: u64;
    // SAFETY: `TCR_EL1` is readable at EL1 with no memory side effects.
    unsafe {
        core::arch::asm!("mrs {}, tcr_el1", out(reg) val, options(nomem, nostack, preserves_flags));
    }
    val
}

#[cfg(target_arch = "aarch64")]
#[inline]
fn read_id_aa64mmfr0_el1() -> u64 {
    let val: u64;
    // SAFETY: `ID_AA64MMFR0_EL1` is a read-only EL1 identification register.
    unsafe {
        core::arch::asm!(
            "mrs {}, id_aa64mmfr0_el1",
            out(reg) val,
            options(nomem, nostack, preserves_flags)
        );
    }
    val
}

/// Enables hardware Stage-1 MMU translation (`SCTLR_EL1.M = 1`) on `aarch64` (or simulates it
/// deterministically on host targets), probes hardware DTB `/memory` banks, dynamically expands
/// `LIVE_L1[1..=32]` up to `32 GiB` (`tlbi vmalle1` + `dsb ish` + `isb`), and registers usable
/// physical expansion RAM above `0x4600_0000` (`> 16 MiB`) with `alloc_heap::register_high_ram_arena`.
pub fn enable_live_mmu_and_probe_hw_dtb() -> LiveMmuStatus {
    #[cfg(target_arch = "aarch64")]
    {
        let existing_sctlr = read_sctlr_el1();
        if (existing_sctlr & SCTLR_M) != 0 {
            LIVE_MMU_ENABLED.store(true, Ordering::Release);
            let (hw_dtb_found, hw_dtb_size, hw_dtb_nodes, mem_map) =
                probe_hw_dtb_default_with_mem();
            if mem_map.bank_count > 0 {
                LIVE_DETECTED_RAM_BYTES.store(mem_map.total_bytes, Ordering::Release);
                register_dtb_expansion_ram(&mem_map);
            }
            return LiveMmuStatus {
                enabled: true,
                sctlr_el1: existing_sctlr,
                ttbr0_el1: read_ttbr0_el1(),
                tcr_el1: read_tcr_el1(),
                hw_dtb_found,
                hw_dtb_size,
                hw_dtb_nodes,
            };
        }

        let (l0_phys, _l1_phys) = match populate_identity_tables() {
            Some(addrs) => addrs,
            None => {
                return LiveMmuStatus {
                    enabled: false,
                    sctlr_el1: existing_sctlr,
                    ttbr0_el1: 0,
                    tcr_el1: 0,
                    hw_dtb_found: false,
                    hw_dtb_size: 0,
                    hw_dtb_nodes: 0,
                };
            }
        };

        let mmfr0 = read_id_aa64mmfr0_el1();
        let mut active_tcr = compute_tcr_el1(mmfr0);
        let readback: u64;
        // SAFETY: `LIVE_L0` and `LIVE_L1` identity-map `0x0000_0000..0x3FFF_FFFF` (Device)
        // and `0x4000_0000..0x7FFF_FFFF` (Normal WB-RA-WA, PXN=0) covering the executing kernel,
        // stack, DTB, and all QEMU `virt` peripherals. Clearing `WXN` permits EL1 instruction
        // fetches from `L1[1]` immediately upon raising `SCTLR_EL1.M`.
        unsafe {
            core::arch::asm!(
                "msr mair_el1, {mair}",
                "msr tcr_el1, {tcr}",
                "msr ttbr0_el1, {ttbr0}",
                "dsb ish",
                "isb",
                "tlbi vmalle1",
                "dsb ish",
                "isb",
                "mrs {sctlr}, sctlr_el1",
                "orr {sctlr}, {sctlr}, {enable_bits}",
                "bic {sctlr}, {sctlr}, {wxn_bit}",
                "msr sctlr_el1, {sctlr}",
                "dsb sy",
                "isb",
                "mrs {readback}, sctlr_el1",
                mair = in(reg) MAIR_VALUE,
                tcr = in(reg) active_tcr,
                ttbr0 = in(reg) l0_phys,
                enable_bits = in(reg) (SCTLR_M | SCTLR_C | SCTLR_I),
                wxn_bit = in(reg) SCTLR_WXN,
                sctlr = out(reg) _,
                readback = out(reg) readback,
                options(nostack, preserves_flags)
            );
        }

        let enabled = (readback & SCTLR_M) != 0;
        LIVE_MMU_ENABLED.store(enabled, Ordering::Release);

        let (hw_dtb_found, hw_dtb_size, hw_dtb_nodes, mem_map) = probe_hw_dtb_default_with_mem();
        if enabled && mem_map.bank_count > 0 {
            LIVE_DETECTED_RAM_BYTES.store(mem_map.total_bytes, Ordering::Release);
            // SAFETY: Single-threaded early boot owns `LIVE_L1`; `L1[0]` and `L1[1]` preserve
            // identical mappings while `L1[2..=blocks]` add higher `1 GiB` RAM windows.
            let mapped_blocks = unsafe {
                populate_dynamic_l1_ram_blocks(&mut (*LIVE_L1.0.get()).entries, mem_map.max_end_pa)
            };
            LIVE_MAPPED_RAM_BLOCKS.store(mapped_blocks, Ordering::Release);

            let upgraded_tcr = compute_dynamic_tcr_el1(mmfr0, mem_map.max_end_pa);
            if upgraded_tcr != active_tcr {
                active_tcr = upgraded_tcr;
                // SAFETY: `upgraded_tcr` only widens `IPS` within `ID_AA64MMFR0_EL1.PARange`.
                unsafe {
                    core::arch::asm!(
                        "msr tcr_el1, {tcr}",
                        "isb",
                        tcr = in(reg) active_tcr,
                        options(nostack, preserves_flags)
                    );
                }
            }
            if mapped_blocks > 1 || upgraded_tcr == active_tcr {
                // SAFETY: Synchronizes dynamically populated `LIVE_L1` entries with MMU TLBs.
                unsafe {
                    core::arch::asm!(
                        "dsb ish",
                        "tlbi vmalle1",
                        "dsb ish",
                        "isb",
                        options(nostack, preserves_flags)
                    );
                }
            }

            register_dtb_expansion_ram(&mem_map);
        }

        LiveMmuStatus {
            enabled,
            sctlr_el1: readback,
            ttbr0_el1: l0_phys,
            tcr_el1: active_tcr,
            hw_dtb_found,
            hw_dtb_size,
            hw_dtb_nodes,
        }
    }

    #[cfg(not(target_arch = "aarch64"))]
    {
        let l0_phys = match populate_identity_tables() {
            Some((l0, _)) => l0,
            None => {
                return LiveMmuStatus {
                    enabled: false,
                    sctlr_el1: 0,
                    ttbr0_el1: 0,
                    tcr_el1: 0,
                    hw_dtb_found: false,
                    hw_dtb_size: 0,
                    hw_dtb_nodes: 0,
                };
            }
        };
        let (sample_dtb, sample_len) = crate::dtb::build_sample_dtb_rk3588();
        let slice = &sample_dtb[..sample_len];
        let (hw_dtb_found, hw_dtb_size, hw_dtb_nodes) = probe_dtb_slice(slice);
        let mem_map = probe_dtb_memory_banks(slice, 2, 1);
        let max_pa = if mem_map.bank_count > 0 {
            LIVE_DETECTED_RAM_BYTES.store(mem_map.total_bytes, Ordering::Release);
            // SAFETY: Single-threaded initialization of static `.bss` `LIVE_L1` table.
            let blocks = unsafe {
                populate_dynamic_l1_ram_blocks(&mut (*LIVE_L1.0.get()).entries, mem_map.max_end_pa)
            };
            LIVE_MAPPED_RAM_BLOCKS.store(blocks, Ordering::Release);
            register_dtb_expansion_ram(&mem_map);
            mem_map.max_end_pa
        } else {
            NORMAL_BASE_PA + BLOCK_1G_SIZE
        };
        // Simulate Cortex-A72 ID_AA64MMFR0_EL1.PARange = 4 (44-bit PA -> 40-bit IPS for <= 1 TiB).
        let tcr = compute_dynamic_tcr_el1(4, max_pa);
        let sctlr = (SCTLR_M | SCTLR_C | SCTLR_I) & !SCTLR_WXN;
        LIVE_MMU_ENABLED.store(true, Ordering::Release);
        LiveMmuStatus {
            enabled: true,
            sctlr_el1: sctlr,
            ttbr0_el1: l0_phys,
            tcr_el1: tcr,
            hw_dtb_found,
            hw_dtb_size,
            hw_dtb_nodes,
        }
    }
}

/// Returns `true` when Stage-1 MMU address translation (`SCTLR_EL1.M = 1`) is active.
pub fn is_mmu_enabled() -> bool {
    #[cfg(target_arch = "aarch64")]
    {
        (read_sctlr_el1() & SCTLR_M) != 0
    }
    #[cfg(not(target_arch = "aarch64"))]
    {
        LIVE_MMU_ENABLED.load(Ordering::Acquire)
    }
}

/// Minimal zero-heap FDT v17 builder used by [`arm64_mem_scale_v81_selftest`] to construct
/// authentic 1-cell and 2-cell 64-bit `/memory@40000000` devicetrees (`128 MiB` .. `32 GiB`).
struct SyntheticMemFdtBuilder {
    struct_buf: [u8; 256],
    struct_len: usize,
    strings_buf: [u8; 96],
    strings_len: usize,
    overflow: bool,
}

impl SyntheticMemFdtBuilder {
    const fn new() -> Self {
        Self {
            struct_buf: [0u8; 256],
            struct_len: 0,
            strings_buf: [0u8; 96],
            strings_len: 0,
            overflow: false,
        }
    }

    fn push_bytes(&mut self, bytes: &[u8]) {
        if self.overflow || self.struct_len + bytes.len() > self.struct_buf.len() {
            self.overflow = true;
            return;
        }
        self.struct_buf[self.struct_len..self.struct_len + bytes.len()].copy_from_slice(bytes);
        self.struct_len += bytes.len();
    }

    fn push_u32(&mut self, val: u32) {
        self.push_bytes(&val.to_be_bytes());
    }

    fn pad4(&mut self) {
        while (self.struct_len & 3) != 0 {
            self.push_bytes(&[0u8]);
        }
    }

    fn intern(&mut self, name: &str) -> u32 {
        let needle = name.as_bytes();
        let mut pos = 0usize;
        while pos < self.strings_len {
            let mut end = pos;
            while end < self.strings_len && self.strings_buf[end] != 0 {
                end += 1;
            }
            if &self.strings_buf[pos..end] == needle {
                return pos as u32;
            }
            pos = end + 1;
        }
        let off = self.strings_len;
        if off + needle.len() + 1 > self.strings_buf.len() {
            self.overflow = true;
            return 0;
        }
        self.strings_buf[off..off + needle.len()].copy_from_slice(needle);
        self.strings_buf[off + needle.len()] = 0;
        self.strings_len += needle.len() + 1;
        off as u32
    }

    fn begin_node(&mut self, name: &str) {
        self.push_u32(FDT_BEGIN_NODE);
        self.push_bytes(name.as_bytes());
        self.push_bytes(&[0u8]);
        self.pad4();
    }

    fn end_node(&mut self) {
        self.push_u32(FDT_END_NODE);
    }

    fn prop_raw(&mut self, name: &str, val: &[u8]) {
        let nameoff = self.intern(name);
        self.push_u32(FDT_PROP);
        self.push_u32(val.len() as u32);
        self.push_u32(nameoff);
        self.push_bytes(val);
        self.pad4();
    }

    fn prop_u32(&mut self, name: &str, val: u32) {
        self.prop_raw(name, &val.to_be_bytes());
    }

    fn finish(&mut self) -> Option<([u8; 384], usize)> {
        self.push_u32(FDT_END);
        if self.overflow {
            return None;
        }
        let mut out = [0u8; 384];
        let off_rsv = FDT_HEADER_SIZE;
        let off_struct = off_rsv + 16;
        let off_strings = off_struct + self.struct_len;
        let total = fdt_align4(off_strings + self.strings_len)?;
        if total > out.len() {
            return None;
        }
        let hdr: [u32; 10] = [
            FDT_MAGIC,
            total as u32,
            off_struct as u32,
            off_strings as u32,
            off_rsv as u32,
            17,
            16,
            0,
            self.strings_len as u32,
            self.struct_len as u32,
        ];
        let mut i = 0usize;
        while i < 10 {
            out[i * 4..i * 4 + 4].copy_from_slice(&hdr[i].to_be_bytes());
            i += 1;
        }
        out[off_struct..off_struct + self.struct_len]
            .copy_from_slice(&self.struct_buf[..self.struct_len]);
        out[off_strings..off_strings + self.strings_len]
            .copy_from_slice(&self.strings_buf[..self.strings_len]);
        Some((out, total))
    }
}

fn build_synthetic_64bit_mem_fdt(banks: &[(u64, u64)]) -> Option<([u8; 384], usize)> {
    let mut b = SyntheticMemFdtBuilder::new();
    b.begin_node("");
    b.prop_u32("#address-cells", 2);
    b.prop_u32("#size-cells", 2);

    b.begin_node("memory@40000000");
    let mut reg_buf = [0u8; 64];
    let count = banks.len().min(4);
    let mut i = 0usize;
    while i < count {
        let (base, size) = banks[i];
        reg_buf[i * 16..i * 16 + 8].copy_from_slice(&base.to_be_bytes());
        reg_buf[i * 16 + 8..i * 16 + 16].copy_from_slice(&size.to_be_bytes());
        i += 1;
    }
    // Intentionally place `reg` before `device_type = "memory"` to prove order-independent FDT decoding.
    b.prop_raw("reg", &reg_buf[..count * 16]);
    b.prop_raw("device_type", b"memory\0");
    b.end_node();

    b.end_node();
    b.finish()
}

fn build_synthetic_32bit_mem_fdt(base: u32, size: u32) -> Option<([u8; 384], usize)> {
    let mut b = SyntheticMemFdtBuilder::new();
    b.begin_node("");
    b.prop_u32("#address-cells", 1);
    b.prop_u32("#size-cells", 1);
    b.begin_node("memory@40000000");
    let mut reg = [0u8; 8];
    reg[0..4].copy_from_slice(&base.to_be_bytes());
    reg[4..8].copy_from_slice(&size.to_be_bytes());
    b.prop_raw("reg", &reg);
    b.end_node();
    b.end_node();
    b.finish()
}

/// Verifies VMSAv8-64 descriptor encodings (L0 table `0b11`, L1 `1 GiB` block `0b01`, Device vs
/// Normal `AttrIndx`/`SH`/`PXN`/`UXN`/`AF`), `TCR_EL1` bitfields, DTB bounds checking, and live
/// `SCTLR_EL1.M == 1` activation via `enable_live_mmu_and_probe_hw_dtb()`.
pub fn mmu_live_selftest() -> bool {
    if MAIR_VALUE != 0x00FF {
        return false;
    }

    // 1. L0 table descriptor encoding (`0b11`) and alignment/range guards.
    let l0_desc = match encode_l0_table_desc(0x4009_0000) {
        Some(d) => d,
        None => return false,
    };
    if (l0_desc & DESC_TYPE_MASK) != (DESC_VALID | DESC_TABLE)
        || (l0_desc & OA_MASK) != 0x4009_0000
        || (l0_desc & (PXN | UXN)) != 0
    {
        return false;
    }
    if encode_l0_table_desc(0x4009_0001).is_some()
        || encode_l0_table_desc(0x0001_0000_0000_0000).is_some()
    {
        return false;
    }

    // 2. L1[0] 1 GiB Device-nGnRnE block descriptor (`0b01`, PXN=1, UXN=1, SH_NONE, Attr1).
    let dev_desc = match encode_l1_device_block(DEVICE_BASE_PA) {
        Some(d) => d,
        None => return false,
    };
    if (dev_desc & DESC_TYPE_MASK) != DESC_VALID
        || (dev_desc & BLOCK_1G_OA_MASK) != DEVICE_BASE_PA
        || (dev_desc & ATTR_INDX_MASK) != attr_index(ATTR_DEVICE_IDX)
        || (dev_desc & SH_MASK) != SH_NONE
        || (dev_desc & AP_MASK) != AP_EL1_RW
        || (dev_desc & AF) == 0
        || (dev_desc & PXN) == 0
        || (dev_desc & UXN) == 0
        || dev_desc != 0x0060_0000_0000_0405
    {
        return false;
    }
    if encode_l1_device_block(0x0900_0000).is_some() {
        return false;
    }

    // 3. L1[1] 1 GiB Normal WB-RA-WA block descriptor (`0b01`, PXN=0, UXN=1, SH_INNER, Attr0).
    let norm_desc = match encode_l1_normal_block(NORMAL_BASE_PA) {
        Some(d) => d,
        None => return false,
    };
    if (norm_desc & DESC_TYPE_MASK) != DESC_VALID
        || (norm_desc & BLOCK_1G_OA_MASK) != NORMAL_BASE_PA
        || (norm_desc & ATTR_INDX_MASK) != attr_index(ATTR_NORMAL_IDX)
        || (norm_desc & SH_MASK) != SH_INNER
        || (norm_desc & AP_MASK) != AP_EL1_RW
        || (norm_desc & AF) == 0
        || (norm_desc & PXN) != 0
        || (norm_desc & UXN) == 0
        || norm_desc != 0x0040_0000_4000_0701
    {
        return false;
    }
    if encode_l1_normal_block(0x4008_0000).is_some() {
        return false;
    }

    // 4. TCR_EL1 bitfields and PARange clamping.
    let tcr_a72 = compute_tcr_el1(4);
    if (tcr_a72 & 0x3F) != 16
        || ((tcr_a72 >> 7) & 1) != 0
        || ((tcr_a72 >> 8) & 0x3) != 0b01
        || ((tcr_a72 >> 10) & 0x3) != 0b01
        || ((tcr_a72 >> 12) & 0x3) != 0b11
        || ((tcr_a72 >> 14) & 0x3) != 0b00
        || ((tcr_a72 >> 16) & 0x3F) != 16
        || (tcr_a72 & TCR_EPD1) == 0
        || ((tcr_a72 >> 24) & 0x3) != 0b01
        || ((tcr_a72 >> 26) & 0x3) != 0b01
        || ((tcr_a72 >> 28) & 0x3) != 0b11
        || ((tcr_a72 >> 30) & 0x3) != 0b10
        || ((tcr_a72 & TCR_IPS_MASK) >> TCR_IPS_SHIFT) != TCR_IPS_40BIT
        || tcr_a72 != 0x0000_0002_B590_3510
    {
        return false;
    }
    if ((compute_tcr_el1(0) & TCR_IPS_MASK) >> TCR_IPS_SHIFT) != 0
        || ((compute_tcr_el1(5) & TCR_IPS_MASK) >> TCR_IPS_SHIFT) != TCR_IPS_40BIT
    {
        return false;
    }

    // 5. DTB base/alignment invariant, volatile BE32 decode, and boundary validation.
    if QEMU_VIRT_DTB_BASE as u64 != NORMAL_BASE_PA {
        return false;
    }
    let magic_bytes = FDT_MAGIC.to_be_bytes();
    if read_be_u32_volatile(magic_bytes.as_ptr() as usize, 0) != FDT_MAGIC {
        return false;
    }
    let bad_magic = [0u8; 40];
    if probe_dtb_slice(&bad_magic) != (false, 0, 0) || probe_dtb_slice(&[0xD0, 0x0D]).0 {
        return false;
    }
    let mut oversized = [0u8; 40];
    oversized[0..4].copy_from_slice(&FDT_MAGIC.to_be_bytes());
    oversized[4..8].copy_from_slice(&(MAX_HW_DTB_SIZE + 1).to_be_bytes());
    if probe_dtb_slice(&oversized) != (false, 0, 0) {
        return false;
    }

    // 6. Activate live MMU (or host simulation) and verify SCTLR_EL1.M == 1 and WXN == 0.
    let status = enable_live_mmu_and_probe_hw_dtb();
    if !status.enabled
        || (status.sctlr_el1 & SCTLR_M) == 0
        || (status.sctlr_el1 & SCTLR_C) == 0
        || (status.sctlr_el1 & SCTLR_I) == 0
        || (status.sctlr_el1 & SCTLR_WXN) != 0
        || status.ttbr0_el1 == 0
        || (status.ttbr0_el1 & PAGE_MASK) != 0
        || (status.tcr_el1 & TCR_EPD1) == 0
        || !is_mmu_enabled()
    {
        return false;
    }

    // 7. Verify populated static tables match expected L0/L1 hardware entries.
    // SAFETY: `LIVE_L0` and `LIVE_L1` were populated by `enable_live_mmu_and_probe_hw_dtb()`.
    let (live_l0_0, live_l1_0, live_l1_1) = unsafe {
        (
            read_volatile(&(*LIVE_L0.0.get()).entries[0]),
            read_volatile(&(*LIVE_L1.0.get()).entries[0]),
            read_volatile(&(*LIVE_L1.0.get()).entries[1]),
        )
    };
    let l1_phys = LIVE_L1.0.get() as u64;
    if live_l0_0 != ((l1_phys & OA_MASK) | DESC_VALID | DESC_TABLE)
        || live_l1_0 != dev_desc
        || live_l1_1 != norm_desc
    {
        return false;
    }

    #[cfg(not(target_arch = "aarch64"))]
    if !status.hw_dtb_found || status.hw_dtb_size == 0 || status.hw_dtb_nodes == 0 {
        return false;
    }

    true
}

/// Comprehensive Wave 1 (`v81.0.0`) self-test verifying:
/// (a) Synthetic 64-bit 2-cell FDT `/memory@40000000` probing across `128 MiB`, `8 GiB` (Pi 5),
///     `16 GiB` (Snapdragon 8 Gen 3), `24 GiB` & `32 GiB` (RK3588) single/multi-bank boards,
///     exact `L1[1..=33]` descriptor generation, and `TCR_EL1.IPS` upgrade/clamping;
/// (b) `crate::mmu` `2 MiB` L2 huge-block (`BLOCK_2M_SIZE`) W^X mapping, `translate_va`, and
///     permission/alignment checks;
/// (c) `crate::alloc_heap::Arm64Heap` multi-arena expansion (`Arena 0 + Arena 1` seamless
///     cross-arena allocation, coalescing, and free) + `32 GiB` `Arm64HighFramePool` buddy/range
///     allocation.
#[allow(dead_code)]
pub fn arm64_mem_scale_v81_selftest() -> bool {
    // -------------------------------------------------------------------------
    // (a) Synthetic 64-bit 2-cell & 32-bit 1-cell FDT `/memory@40000000` probing,
    //     `L1[1..=32]` + guard `L1[33]` generation, and `TCR_EL1.IPS` clamping.
    // -------------------------------------------------------------------------
    if (QEMU_VIRT_DTB_LOADER_BASE as u64) + (MAX_HW_DTB_SIZE as u64)
        > SAFE_KERNEL_DTB_RESERVE_END_PA
    {
        return false;
    }
    let (fdt32, fdt32_len) = match build_synthetic_32bit_mem_fdt(0x4000_0000, 0x0800_0000) {
        Some(v) => v,
        None => return false,
    };
    let map_128m = probe_dtb_memory_banks(&fdt32[..fdt32_len], 1, 1);
    if map_128m.bank_count != 1
        || map_128m.banks[0].base_pa != 0x4000_0000
        || map_128m.banks[0].size_bytes != 0x0800_0000
        || map_128m.total_bytes != 0x0800_0000
        || map_128m.max_end_pa != 0x4800_0000
    {
        return false;
    }

    let mut sim_l1 = [0u64; ENTRIES_PER_TABLE];
    let dev_desc = match encode_l1_device_block(DEVICE_BASE_PA) {
        Some(d) => d,
        None => return false,
    };
    sim_l1[0] = dev_desc;

    if populate_dynamic_l1_ram_blocks(&mut sim_l1, map_128m.max_end_pa) != 1
        || sim_l1[0] != dev_desc
        || sim_l1[1] != encode_l1_normal_block(NORMAL_BASE_PA).unwrap_or(0)
        || sim_l1[2] != 0
    {
        return false;
    }

    // Verify 8 GiB, 16 GiB, 24 GiB, and 32 GiB 64-bit 2-cell FDTs -> exact L1[1..=33] descriptors.
    let board_gibs: [usize; 4] = [8, 16, 24, 32];
    let mut b_idx = 0usize;
    while b_idx < board_gibs.len() {
        let gib = board_gibs[b_idx];
        let ram_bytes = (gib as u64) * BLOCK_1G_SIZE;
        let (fdt64, fdt64_len) =
            match build_synthetic_64bit_mem_fdt(&[(NORMAL_BASE_PA, ram_bytes)]) {
                Some(v) => v,
                None => return false,
            };
        // Pass (2, 1) as fallback to verify root `#address-cells = <2>; #size-cells = <2>;` override.
        let mem_map = probe_dtb_memory_banks(&fdt64[..fdt64_len], 2, 1);
        if mem_map.bank_count != 1
            || mem_map.min_base_pa != NORMAL_BASE_PA
            || mem_map.banks[0].base_pa != NORMAL_BASE_PA
            || mem_map.banks[0].size_bytes != ram_bytes
            || mem_map.total_bytes != ram_bytes
            || mem_map.max_end_pa != NORMAL_BASE_PA + ram_bytes
        {
            return false;
        }

        let mapped = populate_dynamic_l1_ram_blocks(&mut sim_l1, mem_map.max_end_pa);
        if mapped != gib || sim_l1[0] != dev_desc {
            return false;
        }

        let mut slot = 1usize;
        while slot <= gib {
            let expected_pa = NORMAL_BASE_PA + ((slot - 1) as u64) * BLOCK_1G_SIZE;
            let expected_desc = match encode_l1_normal_block(expected_pa) {
                Some(d) => d,
                None => return false,
            };
            let actual = sim_l1[slot];
            if actual != expected_desc
                || (actual & DESC_TYPE_MASK) != DESC_VALID
                || (actual & BLOCK_1G_OA_MASK) != expected_pa
                || (actual & SH_MASK) != SH_INNER
                || (actual & ATTR_INDX_MASK) != attr_index(ATTR_NORMAL_IDX)
                || (actual & AF) == 0
                || (actual & UXN) == 0
                || (actual & PXN) != 0
            {
                return false;
            }
            slot += 1;
        }

        let mut guard_slot = gib + 1;
        while guard_slot <= 33 {
            if sim_l1[guard_slot] != 0 {
                return false;
            }
            guard_slot += 1;
        }
        b_idx += 1;
    }

    // Multi-bank RK3588 / Snapdragon 32 GiB split-DRAM hole test + >32 GiB clamping check.
    let split_banks = [
        (0x4000_0000u64, 3 * BLOCK_1G_SIZE),
        (0x1_0000_0000u64, 29 * BLOCK_1G_SIZE),
    ];
    let (split_fdt, split_len) = match build_synthetic_64bit_mem_fdt(&split_banks) {
        Some(v) => v,
        None => return false,
    };
    let split_map = probe_dtb_memory_banks(&split_fdt[..split_len], 2, 2);
    if split_map.bank_count != 2
        || split_map.total_bytes != 32 * BLOCK_1G_SIZE
        || split_map.max_end_pa != 0x8_4000_0000
    {
        return false;
    }
    if populate_dynamic_l1_ram_blocks(&mut sim_l1, 0x10_4000_0000) != MAX_ARM64_RAM_GIB
        || sim_l1[32] == 0
        || sim_l1[33] != 0
    {
        return false;
    }

    // Verify TCR_EL1.IPS dynamic upgrade (40-bit / 44-bit / 48-bit) & PARange clamping.
    let ips_of = |tcr: u64| (tcr & TCR_IPS_MASK) >> TCR_IPS_SHIFT;
    if ips_of(compute_dynamic_tcr_el1(4, 0x8_4000_0000)) != TCR_IPS_40BIT
        || ips_of(compute_dynamic_tcr_el1(1, 0x8_4000_0000)) != TCR_IPS_36BIT
        || ips_of(compute_dynamic_tcr_el1(4, 0x0200_0000_0000)) != TCR_IPS_44BIT
        || ips_of(compute_dynamic_tcr_el1(2, 0x0200_0000_0000)) != TCR_IPS_40BIT
        || ips_of(compute_dynamic_tcr_el1(5, 0x2000_0000_0000)) != TCR_IPS_48BIT
        || ips_of(compute_dynamic_tcr_el1(4, 0x2000_0000_0000)) != TCR_IPS_44BIT
        || ips_of(compute_dynamic_tcr_el1(6, 0x2000_0000_0000)) != TCR_IPS_48BIT
    {
        return false;
    }

    // -------------------------------------------------------------------------
    // (b) `mmu.rs` `2 MiB` L2 huge-block (`BLOCK_2M_SIZE`) W^X mapping + `translate_va`.
    // -------------------------------------------------------------------------
    if crate::mmu::BLOCK_2M_SIZE != 2 * 1024 * 1024 {
        return false;
    }
    let mut space = match crate::mmu::Arm64AddressSpace::new() {
        Some(s) => s,
        None => return false,
    };

    let krx_flags = match crate::mmu::MapFlags::kernel_rx().to_hw_attr_flags() {
        Ok(f) => f,
        Err(_) => return false,
    };
    let urw_flags = match crate::mmu::MapFlags::user_rw().to_hw_attr_flags() {
        Ok(f) => f,
        Err(_) => return false,
    };
    let krw_flags = match crate::mmu::MapFlags::kernel_rw().to_hw_attr_flags() {
        Ok(f) => f,
        Err(_) => return false,
    };

    // Valid 2 MiB mappings across EL1 RX, EL0 RW (>4 GiB PA), and TTBR1 higher-half (~32 GiB PA).
    if space
        .map_block_2m(0x4020_0000, 0x8020_0000, krx_flags)
        .is_err()
        || space
            .map_block_2m(0x0200_0000, 0x1_0020_0000, urw_flags)
            .is_err()
        || space
            .map_block_2m(0xFFFF_8000_4040_0000, 0x7_FFE0_0000, krw_flags)
            .is_err()
    {
        return false;
    }

    // Compactness proof: 8 contiguous 2 MiB blocks (16 MiB) inside one L2 table allocate 0 L3 tables.
    let tables_before = space.table_count();
    let mut blk_i = 0u64;
    while blk_i < 8 {
        let va = 0x1000_0000 + blk_i * crate::mmu::BLOCK_2M_SIZE;
        let pa = 0x2_0000_0000 + blk_i * crate::mmu::BLOCK_2M_SIZE;
        if space.map_block_2m(va, pa, krw_flags).is_err() {
            return false;
        }
        blk_i += 1;
    }
    // At most 1 new L2 table if 0x1000_0000 sat in an unallocated L2 slot, and 0 L3 tables for 8 blocks.
    if space.table_count() > tables_before + 1 {
        return false;
    }

    // Strict W^X and alignment rejection checks on `map_block_2m`.
    let rwx_el1 = crate::mmu::AP_EL1_RW | crate::mmu::UXN | crate::mmu::SH_INNER | crate::mmu::AF;
    let rwx_el0 = crate::mmu::AP_EL0_RW | crate::mmu::PXN | crate::mmu::SH_INNER | crate::mmu::AF;
    let dev_exec = crate::mmu::AP_EL1_RO
        | crate::mmu::UXN
        | crate::mmu::AF
        | crate::mmu::attr_index(crate::mmu::ATTR_DEVICE_IDX);
    if space
        .map_block_2m(0x4060_0000, 0x8060_0000, rwx_el1)
        .is_ok()
        || space
            .map_block_2m(0x0240_0000, 0x1_0060_0000, rwx_el0)
            .is_ok()
        || space
            .map_block_2m(0x0800_0000, 0x0800_0000, dev_exec)
            .is_ok()
        || space
            .map_block_2m(0x4060_1000, 0x8060_0000, krw_flags)
            .is_ok()
        || space
            .map_block_2m(0x4060_0000, 0x8060_1000, krw_flags)
            .is_ok()
        || space
            .map_page(0x4020_1000, 0x8020_1000, crate::mmu::MapFlags::kernel_rw())
            .is_ok()
    {
        return false;
    }

    // Verify `translate_va` offset preservation and L2 block descriptor bits (`0b01`).
    let (pa_rx, desc_rx) = match space.translate_va(0x4020_0000 + 0x12_3456) {
        Some(v) => v,
        None => return false,
    };
    if pa_rx != 0x8020_0000 + 0x12_3456
        || (desc_rx & crate::mmu::DESC_TYPE_MASK) != crate::mmu::DESC_VALID
        || (desc_rx & crate::mmu::AP_MASK) != crate::mmu::AP_EL1_RO
        || (desc_rx & crate::mmu::PXN) != 0
        || (desc_rx & crate::mmu::UXN) == 0
        || (desc_rx & crate::mmu::AF) == 0
    {
        return false;
    }

    let (pa_urw, desc_urw) = match space.translate_va(0x0200_0000 + 0x1F_FFE8) {
        Some(v) => v,
        None => return false,
    };
    if pa_urw != 0x1_0020_0000 + 0x1F_FFE8
        || (desc_urw & crate::mmu::DESC_TYPE_MASK) != crate::mmu::DESC_VALID
        || (desc_urw & crate::mmu::AP_MASK) != crate::mmu::AP_EL0_RW
        || (desc_urw & (crate::mmu::PXN | crate::mmu::UXN))
            != (crate::mmu::PXN | crate::mmu::UXN)
    {
        return false;
    }

    let (pa_hh, desc_hh) = match space.translate_va(0xFFFF_8000_4040_0000 + 0x0015_4320) {
        Some(v) => v,
        None => return false,
    };
    if pa_hh != 0x7_FFE0_0000 + 0x0015_4320
        || (desc_hh & crate::mmu::DESC_TYPE_MASK) != crate::mmu::DESC_VALID
        || (desc_hh & crate::mmu::AP_MASK) != crate::mmu::AP_EL1_RW
        || (desc_hh & (crate::mmu::PXN | crate::mmu::UXN))
            != (crate::mmu::PXN | crate::mmu::UXN)
    {
        return false;
    }

    // -------------------------------------------------------------------------
    // (c) `Arm64Heap` multi-arena expansion (`Arena 0 + Arena 1`) & `32 GiB` `Arm64HighFramePool`.
    // -------------------------------------------------------------------------
    #[repr(C, align(64))]
    struct SmallTestArena([u8; 2048]);
    let mut arena0 = SmallTestArena([0u8; 2048]);
    let mut arena1 = SmallTestArena([0u8; 2048]);

    unsafe {
        if crate::alloc_heap::add_secondary_arena(null_mut(), 0) {
            return false;
        }

        let mut mheap = crate::alloc_heap::Arm64Heap::new();
        mheap.init_region(arena0.0.as_mut_ptr(), arena0.0.len());
        if mheap.arena_count() != 1 || mheap.stats().total_bytes != 2048 {
            return false;
        }

        let l_1400 = match Layout::from_size_align(1400, 32) {
            Ok(l) => l,
            Err(_) => return false,
        };
        let l_256 = match Layout::from_size_align(256, 32) {
            Ok(l) => l,
            Err(_) => return false,
        };

        // First 1400-byte allocation lands in Arena 0; second must fail before Arena 1 is linked.
        let p0 = mheap.alloc(l_1400);
        if p0.is_null() || !mheap.alloc(l_1400).is_null() {
            return false;
        }

        // Link Arena 1 and reject duplicate registration of Arena 1.
        if !mheap.add_secondary_arena(arena1.0.as_mut_ptr(), arena1.0.len())
            || mheap.add_secondary_arena(arena1.0.as_mut_ptr(), arena1.0.len())
            || mheap.arena_count() != 2
            || mheap.stats().total_bytes != 4096
        {
            return false;
        }

        // Second 1400-byte allocation now succeeds seamlessly in Arena 1, plus sub-blocks in both.
        let p1 = mheap.alloc(l_1400);
        let s0 = mheap.alloc(l_256);
        let s1 = mheap.alloc(l_256);
        if p1.is_null() || s0.is_null() || s1.is_null() {
            return false;
        }

        core::ptr::write_bytes(p0, 0x11, 1400);
        core::ptr::write_bytes(p1, 0x22, 1400);
        core::ptr::write_bytes(s0, 0x33, 256);
        core::ptr::write_bytes(s1, 0x44, 256);
        if *p0 != 0x11
            || *p0.add(1399) != 0x11
            || *p1 != 0x22
            || *p1.add(1399) != 0x22
            || *s0 != 0x33
            || *s1 != 0x44
        {
            return false;
        }

        // Interleaved cross-arena deallocation must coalesce each arena back to 1 block (2 total).
        mheap.dealloc(p1, l_1400);
        mheap.dealloc(s0, l_256);
        mheap.dealloc(p0, l_1400);
        mheap.dealloc(s1, l_256);

        let st = mheap.stats();
        if st.used_bytes != 0
            || st.free_bytes != 4096
            || st.alloc_count != 4
            || st.free_count != 4
            || mheap.free_block_count() != 2
        {
            return false;
        }
    }

    // 32 GiB `Arm64HighFramePool` buddy-order (4 KiB / 2 MiB / 1 GiB) and contiguous range checks
    // across a realistic RK3588 2-bank 32 GiB layout with a 256 MiB MMIO hole at 0xF000_0000..0x1_0000_0000.
    let mut fpool = crate::alloc_heap::Arm64HighFramePool::new();
    let bank0_len = 0xB000_0000u64; // 2.75 GiB below 4 GiB MMIO hole
    let bank1_len = 32 * BLOCK_1G_SIZE - bank0_len; // 29.25 GiB above 4 GiB
    if !fpool.register_arena(0x4000_0000, bank0_len)
        || !fpool.register_arena(0x1_0000_0000, bank1_len)
        || fpool.register_arena(0x1_0000_0000, 4096)
    {
        return false;
    }
    if fpool.stats().total_bytes != crate::alloc_heap::MAX_HIGH_RAM_BYTES
        || fpool.stats().arena_count != 2
    {
        return false;
    }

    let pa_4k = match fpool.alloc_buddy_order(0) {
        Some(p) => p,
        None => return false,
    };
    let pa_2m = match fpool.alloc_buddy_order(9) {
        Some(p) => p,
        None => return false,
    };
    let pa_1g = match fpool.alloc_buddy_order(18) {
        Some(p) => p,
        None => return false,
    };
    let pa_16m = match fpool.alloc_frames(4096, 64) {
        Some(p) => p,
        None => return false,
    };

    if (pa_4k & 0xFFF) != 0
        || (pa_2m & (crate::mmu::BLOCK_2M_SIZE - 1)) != 0
        || (pa_1g & BLOCK_1G_MASK) != 0
        || (pa_16m & (64 * 4096 - 1)) != 0
    {
        return false;
    }

    // Free out-of-order, verify double-free rejection, and verify full extent coalescing.
    if !fpool.free_buddy_order(pa_2m, 9)
        || fpool.free_buddy_order(pa_2m, 9)
        || !fpool.free_frames(pa_16m, 4096)
        || !fpool.free_buddy_order(pa_4k, 0)
        || !fpool.free_buddy_order(pa_1g, 18)
    {
        return false;
    }

    let fp_after = fpool.stats();
    fp_after.used_bytes == 0
        && fp_after.free_bytes == crate::alloc_heap::MAX_HIGH_RAM_BYTES
        && fp_after.extent_count == 2
        && fp_after.alloc_count == 4
        && fp_after.free_count == 4
}
