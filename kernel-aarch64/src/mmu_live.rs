//! Live ARM64 Stage-1 Hardware MMU (`SCTLR_EL1.M = 1`) Activation & QEMU `virt` DTB Probe.
//!
//! Pure `#![no_std]`, zero-float, zero-heap module providing an identity-mapped VMSAv8-64
//! translation hierarchy backed by two static `4 KiB`-aligned tables (`LIVE_L0` and `LIVE_L1`,
//! `8 KiB` total in `.bss`):
//! - `L0[0]` -> `L1` table descriptor (`0b11`).
//! - `L1[0]` (`0x0000_0000 ..= 0x3FFF_FFFF`): `1 GiB` Device-nGnRnE block (`PXN=1`, `UXN=1`, `SH=0b00`).
//! - `L1[1]` (`0x4000_0000 ..= 0x7FFF_FFFF`): `1 GiB` Normal WB-RA-WA block (`PXN=0`, `UXN=1`, `SH=0b11`).
//!
//! Covers QEMU `virt` (`-M virt -cpu cortex-a72 -m 128M`) peripherals (GICv2 `0x0800_0000`,
//! PL011 UART `0x0900_0000`, VirtIO-MMIO `0x0A00_0000`, PCIe ECAM/IO `0x3EFF_0000`), DTB at
//! `0x4000_0000`, kernel ELF at `0x4008_0000`, `.bss`, stack, and all `128 MiB` RAM up to
//! `0x4800_0000`. Clears `SCTLR_EL1.WXN` (bit 19) before enabling `M | C | I` so EL1 code in
//! `L1[1]` executes without a Permission Fault.

use core::cell::UnsafeCell;
use core::ptr::read_volatile;
use core::sync::atomic::{AtomicBool, Ordering};

use crate::dtb::{parse_dtb, FDT_HEADER_SIZE, FDT_MAGIC};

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
/// Default safe IPS encoding (`0b010` = 40-bit PA, `1 TiB`), supported on every Cortex-A72.
pub const TCR_IPS_40BIT: u64 = 0b010;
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

/// Encodes `AttrIndx[2:0]` into descriptor bits `[4:2]`.
#[inline]
pub const fn attr_index(idx: u64) -> u64 {
    (idx & 0b111) << 2
}

/// Computes `TCR_EL1` from `ID_AA64MMFR0_EL1`, clamping `IPS` to `min(PARange, 40-bit)`.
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

// SAFETY: `LIVE_L0` and `LIVE_L1` are written exclusively during single-threaded early EL1
// boot before `SCTLR_EL1.M` is raised, and remain immutable thereafter.
unsafe impl Sync for SyncPageTable {}

static LIVE_L0: SyncPageTable = SyncPageTable(UnsafeCell::new(LivePageTable::zeroed()));
static LIVE_L1: SyncPageTable = SyncPageTable(UnsafeCell::new(LivePageTable::zeroed()));
static LIVE_MMU_ENABLED: AtomicBool = AtomicBool::new(false);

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
        core::ptr::write_volatile(&mut (*l1_ptr).entries[0], l1_entry0);
        core::ptr::write_volatile(&mut (*l1_ptr).entries[1], l1_entry1);
        core::ptr::write_volatile(&mut (*l0_ptr).entries[0], l0_entry0);
    }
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
fn probe_hw_dtb_at(base: usize) -> (bool, u32, usize) {
    let magic = read_be_u32_volatile(base, 0);
    if magic != FDT_MAGIC {
        return (false, 0, 0);
    }
    let totalsize = read_be_u32_volatile(base, 4);
    if totalsize < FDT_HEADER_SIZE as u32 || totalsize > MAX_HW_DTB_SIZE {
        return (false, 0, 0);
    }
    let end = match (base as u64).checked_add(totalsize as u64) {
        Some(v) if v <= NORMAL_BASE_PA + BLOCK_1G_SIZE => v,
        _ => return (false, 0, 0),
    };
    let _ = end;
    // SAFETY: Magic `0xD00DFEED` and `FDT_HEADER_SIZE <= totalsize <= 2 MiB` are verified
    // inside the identity-mapped `L1[1]` RAM region (`0x4000_0000 ..= 0x7FFF_FFFF`).
    let blob = unsafe { core::slice::from_raw_parts(base as *const u8, totalsize as usize) };
    probe_dtb_slice(blob)
}

#[cfg(target_arch = "aarch64")]
fn probe_hw_dtb_default() -> (bool, u32, usize) {
    let first = probe_hw_dtb_at(QEMU_VIRT_DTB_BASE);
    if first.0 {
        return first;
    }
    probe_hw_dtb_at(QEMU_VIRT_DTB_LOADER_BASE)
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

/// Enables hardware Stage-1 MMU translation (`SCTLR_EL1.M = 1`) with the static 2-table
/// identity map on `aarch64` (or simulates it deterministically on host targets), then probes
/// and parses the QEMU `virt` hardware DTB at `0x4000_0000`.
///
/// Idempotent: if `SCTLR_EL1.M` is already `1`, leaves the live tables untouched and returns
/// the active register state plus the DTB probe result.
pub fn enable_live_mmu_and_probe_hw_dtb() -> LiveMmuStatus {
    #[cfg(target_arch = "aarch64")]
    {
        let existing_sctlr = read_sctlr_el1();
        if (existing_sctlr & SCTLR_M) != 0 {
            LIVE_MMU_ENABLED.store(true, Ordering::Release);
            let (hw_dtb_found, hw_dtb_size, hw_dtb_nodes) = probe_hw_dtb_default();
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

        let tcr = compute_tcr_el1(read_id_aa64mmfr0_el1());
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
                tcr = in(reg) tcr,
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
        let (hw_dtb_found, hw_dtb_size, hw_dtb_nodes) = probe_hw_dtb_default();
        LiveMmuStatus {
            enabled,
            sctlr_el1: readback,
            ttbr0_el1: l0_phys,
            tcr_el1: tcr,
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
        // Simulate Cortex-A72 ID_AA64MMFR0_EL1.PARange = 4 (44-bit PA -> clamped to 40-bit IPS).
        let tcr = compute_tcr_el1(4);
        let sctlr = (SCTLR_M | SCTLR_C | SCTLR_I) & !SCTLR_WXN;
        LIVE_MMU_ENABLED.store(true, Ordering::Release);
        let (sample_dtb, sample_len) = crate::dtb::build_sample_dtb_rk3588();
        let (hw_dtb_found, hw_dtb_size, hw_dtb_nodes) =
            probe_dtb_slice(&sample_dtb[..sample_len]);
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
