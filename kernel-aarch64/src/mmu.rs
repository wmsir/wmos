//! Native ARM64 VMSAv8-64 4-Level MMU Page Table Manager (`4 KiB` granule, 48-bit VA).
//!
//! Pure `#![no_std]`, zero-float, zero-heap implementation backed by a 4 KiB-aligned
//! static `.bss` pool of 32 page tables (`128 KiB`). Supports both `TTBR0_EL1` (lower
//! 48-bit user / identity VA space) and `TTBR1_EL1` (upper 48-bit kernel VA space) with
//! strict hardware W^X enforcement via `AP[2:1]`, `PXN`, and `UXN`.

use core::cell::UnsafeCell;
use core::ptr::{read_volatile, write_bytes, write_volatile};
use core::sync::atomic::{AtomicU32, AtomicU64, Ordering};

/// Page size in bytes (`4 KiB` translation granule).
pub const PAGE_SIZE: usize = 4096;
/// Bit shift for a `4 KiB` page (`1 << 12`).
pub const PAGE_SHIFT: u64 = 12;
/// Page offset mask (`0xFFF`).
pub const PAGE_MASK: u64 = (PAGE_SIZE as u64) - 1;
/// Number of 64-bit descriptors per `4 KiB` translation table (`512`).
pub const ENTRIES_PER_TABLE: usize = 512;
/// Number of `4 KiB` translation tables in the static `.bss` pool.
pub const PT_POOL_CAPACITY: usize = 32;

/// Output Address mask for 48-bit physical addresses (`bits [47:12]`).
pub const OA_MASK: u64 = 0x0000_FFFF_FFFF_F000;

/// Descriptor bit 0: valid entry.
pub const DESC_VALID: u64 = 1 << 0;
/// Descriptor bit 1 (L0/L1/L2): next-level table descriptor (`0b11` with `DESC_VALID`).
pub const DESC_TABLE: u64 = 1 << 1;
/// Descriptor bit 1 (L3): `4 KiB` page leaf descriptor (`0b11` with `DESC_VALID`).
pub const DESC_PAGE: u64 = 1 << 1;

/// Access Flag (`AF`, bit 10): must be set to avoid Access Flag faults.
pub const AF: u64 = 1 << 10;
/// Non-Shareable (`SH[1:0] = 0b00`, bits `[9:8]`, used for Device-nGnRnE).
pub const SH_NONE: u64 = 0 << 8;
/// Inner Shareable (`SH[1:0] = 0b11`, bits `[9:8]`, used for Normal cacheable memory).
pub const SH_INNER: u64 = 3 << 8;

/// `MAIR_EL1` attribute index 0: Normal memory, Outer/Inner Write-Back RW-Allocate (`0xFF`).
pub const ATTR_NORMAL_IDX: u64 = 0;
/// `MAIR_EL1` attribute index 1: Device-nGnRnE (`0x00`).
pub const ATTR_DEVICE_IDX: u64 = 1;
/// `MAIR_EL1` register value: `Attr0 = 0xFF` (Normal WB-RA-WA), `Attr1 = 0x00` (Device-nGnRnE).
pub const MAIR_VALUE: u64 = (0x00u64 << 8) | 0xFFu64;

/// Access permissions `AP[2:1]` (bits `[7:6]`): EL1 Read/Write, EL0 No Access.
pub const AP_EL1_RW: u64 = 0 << 6;
/// Access permissions `AP[2:1]` (bits `[7:6]`): EL1 Read/Write, EL0 Read/Write.
pub const AP_EL0_RW: u64 = 1 << 6;
/// Access permissions `AP[2:1]` (bits `[7:6]`): EL1 Read-Only, EL0 No Access.
pub const AP_EL1_RO: u64 = 2 << 6;
/// Access permissions `AP[2:1]` (bits `[7:6]`): EL1 Read-Only, EL0 Read-Only.
pub const AP_EL0_RO: u64 = 3 << 6;
/// Mask for `AP[2:1]` permission bits (`bits [7:6]`).
pub const AP_MASK: u64 = 3 << 6;

/// Privileged Execute-Never (`PXN`, bit 53): forbids instruction fetch at EL1.
pub const PXN: u64 = 1 << 53;
/// Unprivileged Execute-Never (`UXN`, bit 54): forbids instruction fetch at EL0.
pub const UXN: u64 = 1 << 54;

/// `TCR_EL1` configuration for 48-bit VA (`T0SZ=16`, `T1SZ=16`), `4 KiB` granule
/// (`TG0=0b00`, `TG1=0b10`), Inner Shareable (`SH0=SH1=0b11`), Inner/Outer WB-RA-WA
/// (`IRGN0=ORGN0=IRGN1=ORGN1=0b01`), and 48-bit IPS (`IPS=0b101`, clamped at activation
/// against `ID_AA64MMFR0_EL1.PARange`).
pub const TCR_48BIT_4K: u64 = (16u64 << 0)
    | (1u64 << 8)
    | (1u64 << 10)
    | (3u64 << 12)
    | (0u64 << 14)
    | (16u64 << 16)
    | (1u64 << 24)
    | (1u64 << 26)
    | (3u64 << 28)
    | (2u64 << 30)
    | (5u64 << 32);

/// `SCTLR_EL1.M` (bit 0): Stage 1 EL1/EL0 MMU enable.
#[allow(dead_code)]
pub const SCTLR_M: u64 = 1 << 0;
/// `SCTLR_EL1.C` (bit 2): Data & unified cache enable.
#[allow(dead_code)]
pub const SCTLR_C: u64 = 1 << 2;
/// `SCTLR_EL1.I` (bit 12): Instruction cache enable.
#[allow(dead_code)]
pub const SCTLR_I: u64 = 1 << 12;

/// Encodes `AttrIndx[2:0]` into leaf descriptor bits `[4:2]`.
#[inline]
pub const fn attr_index(idx: u64) -> u64 {
    (idx & 0x7) << 2
}

/// Returns `true` if `va` is a canonical 48-bit ARMv8 virtual address
/// (`TTBR0` lower half `0x0000_xxxx_xxxx_xxxx` or `TTBR1` upper half `0xFFFF_xxxx_xxxx_xxxx`).
#[inline]
pub const fn is_canonical_va(va: u64) -> bool {
    let top16 = va >> 48;
    top16 == 0x0000 || top16 == 0xFFFF
}

/// Extracts the 9-bit translation table index for level `0..=3` (4 KiB granule).
#[inline]
pub const fn level_index(va: u64, level: usize) -> usize {
    let shift = 39 - (level * 9);
    ((va >> shift) & 0x1FF) as usize
}

/// A single `4 KiB`-aligned VMSAv8-64 translation table (`512` 64-bit descriptors).
#[repr(C, align(4096))]
#[derive(Clone, Copy)]
pub struct PageTable {
    pub entries: [u64; ENTRIES_PER_TABLE],
}

impl PageTable {
    /// Returns a zero-initialized translation table with all entries invalid.
    pub const fn zeroed() -> Self {
        Self {
            entries: [0u64; ENTRIES_PER_TABLE],
        }
    }
}

#[repr(C, align(4096))]
struct PageTablePool {
    tables: UnsafeCell<[PageTable; PT_POOL_CAPACITY]>,
}

// SAFETY: Individual table slots are exclusively owned via atomic bits in `POOL_BITMAP`.
// Each `Arm64AddressSpace` accesses only the slots it owns (and never frees slots while
// pinned as the active `TTBR0_EL1` or `TTBR1_EL1` root).
unsafe impl Sync for PageTablePool {}

const ZERO_PAGE_TABLE: PageTable = PageTable::zeroed();

static PAGE_TABLE_POOL: PageTablePool = PageTablePool {
    tables: UnsafeCell::new([ZERO_PAGE_TABLE; PT_POOL_CAPACITY]),
};

/// 32-bit allocation bitmap for `PAGE_TABLE_POOL` (`1` = allocated, `0` = free).
static POOL_BITMAP: AtomicU32 = AtomicU32::new(0);
/// Physical root address currently activated in `TTBR0_EL1` (`0` = none).
static ACTIVE_TTBR0_PHYS: AtomicU64 = AtomicU64::new(0);
/// Physical root address currently activated in `TTBR1_EL1` (`0` = none).
static ACTIVE_TTBR1_PHYS: AtomicU64 = AtomicU64::new(0);

#[inline]
fn pool_base_ptr() -> *mut PageTable {
    PAGE_TABLE_POOL.tables.get().cast::<PageTable>()
}

#[inline]
fn pool_slot_ptr_mut(slot: usize) -> *mut PageTable {
    debug_assert!(slot < PT_POOL_CAPACITY);
    // SAFETY: Caller guarantees `slot < PT_POOL_CAPACITY`, within the static `[PageTable; 32]` array.
    unsafe { pool_base_ptr().add(slot) }
}

/// Resolves a `4 KiB`-aligned physical address to a table pointer with valid provenance
/// inside `PAGE_TABLE_POOL` when it falls inside the static pool, falling back to an
/// identity-mapped raw pointer otherwise.
#[inline]
fn phys_to_table_ptr(phys: u64) -> *mut PageTable {
    let base_ptr = pool_base_ptr();
    let base_addr = base_ptr as u64;
    let pool_bytes = (PT_POOL_CAPACITY * PAGE_SIZE) as u64;
    if phys >= base_addr && phys < base_addr.wrapping_add(pool_bytes) {
        let off = phys - base_addr;
        if (off & PAGE_MASK) == 0 {
            let slot = (off >> PAGE_SHIFT) as usize;
            // SAFETY: `off < pool_bytes` and `4 KiB`-aligned, so `slot < PT_POOL_CAPACITY`.
            return unsafe { base_ptr.add(slot) };
        }
    }
    phys as *mut PageTable
}

fn alloc_table() -> Option<(usize, u64)> {
    let mut bits = POOL_BITMAP.load(Ordering::Acquire);
    let claimed_slot = loop {
        let free = !bits;
        if free == 0 {
            return None;
        }
        let idx = free.trailing_zeros() as usize;
        if idx >= PT_POOL_CAPACITY {
            return None;
        }
        match POOL_BITMAP.compare_exchange_weak(
            bits,
            bits | (1u32 << idx),
            Ordering::AcqRel,
            Ordering::Acquire,
        ) {
            Ok(_) => break idx,
            Err(actual) => bits = actual,
        }
    };

    let ptr = pool_slot_ptr_mut(claimed_slot);
    // SAFETY: `claimed_slot` was atomically reserved exclusively for the caller.
    unsafe {
        write_bytes(ptr, 0, 1);
    }
    let phys = ptr as u64;
    if (phys & !OA_MASK) != 0 {
        POOL_BITMAP.fetch_and(!(1u32 << claimed_slot), Ordering::Release);
        return None;
    }
    Some((claimed_slot, phys))
}

/// Returns the number of translation tables currently allocated from the static pool.
#[allow(dead_code)]
pub fn pool_allocated_count() -> u32 {
    POOL_BITMAP.load(Ordering::Acquire).count_ones()
}

/// Memory mapping permissions and attributes for a `4 KiB` VMSAv8-64 leaf page.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MapFlags {
    /// `true` allows EL0 (userspace) access; `false` restricts access to EL1 (kernel).
    pub user: bool,
    /// `true` grants write permission; must never be combined with `executable`.
    pub writable: bool,
    /// `true` grants execute permission for the target privilege level (`EL0` or `EL1`).
    pub executable: bool,
    /// `true` maps as Device-nGnRnE (`MAIR` index 1); `false` maps as Normal WB-RA-WA (`MAIR` index 0).
    pub device: bool,
}

impl MapFlags {
    /// Kernel read-only executable code (`EL1 RO`, `PXN=0`, `UXN=1`, Normal WB-RA-WA).
    #[allow(dead_code)]
    pub const fn kernel_rx() -> Self {
        Self {
            user: false,
            writable: false,
            executable: true,
            device: false,
        }
    }

    /// Kernel read-write data (`EL1 RW`, `PXN=1`, `UXN=1`, Normal WB-RA-WA).
    #[allow(dead_code)]
    pub const fn kernel_rw() -> Self {
        Self {
            user: false,
            writable: true,
            executable: false,
            device: false,
        }
    }

    /// Kernel MMIO device mapping (`EL1 RW`, `PXN=1`, `UXN=1`, Device-nGnRnE).
    #[allow(dead_code)]
    pub const fn kernel_device() -> Self {
        Self {
            user: false,
            writable: true,
            executable: false,
            device: true,
        }
    }

    /// Userspace read-only executable code (`EL0 RO`, `PXN=1`, `UXN=0`, Normal WB-RA-WA).
    #[allow(dead_code)]
    pub const fn user_rx() -> Self {
        Self {
            user: true,
            writable: false,
            executable: true,
            device: false,
        }
    }

    /// Userspace read-write data/stack (`EL0 RW`, `PXN=1`, `UXN=1`, Normal WB-RA-WA).
    #[allow(dead_code)]
    pub const fn user_rw() -> Self {
        Self {
            user: true,
            writable: true,
            executable: false,
            device: false,
        }
    }

    /// Encodes `pa` and `self` into a VMSAv8-64 L3 `4 KiB` leaf descriptor, enforcing W^X.
    pub fn encode_leaf_descriptor(self, pa: u64) -> Result<u64, &'static str> {
        if self.writable && self.executable {
            return Err("W^X violation: mapping cannot be both writable and executable");
        }
        if self.device && self.executable {
            return Err("device memory mapping cannot be executable");
        }
        if (pa & PAGE_MASK) != 0 {
            return Err("physical address is not 4 KiB aligned");
        }
        if (pa & !OA_MASK) != 0 {
            return Err("physical address exceeds 48-bit output address range");
        }

        let ap = match (self.user, self.writable) {
            (false, true) => AP_EL1_RW,
            (true, true) => AP_EL0_RW,
            (false, false) => AP_EL1_RO,
            (true, false) => AP_EL0_RO,
        };

        let xn = if self.executable {
            if self.user {
                // EL0 code must never be executed at EL1.
                PXN
            } else {
                // EL1 code must never be executed at EL0.
                UXN
            }
        } else {
            PXN | UXN
        };

        let (attr, sh) = if self.device {
            (attr_index(ATTR_DEVICE_IDX), SH_NONE)
        } else {
            (attr_index(ATTR_NORMAL_IDX), SH_INNER)
        };

        Ok((pa & OA_MASK) | DESC_VALID | DESC_PAGE | AF | sh | ap | attr | xn)
    }
}

/// Hardware 4-level VMSAv8-64 address space rooted at an L0 translation table.
pub struct Arm64AddressSpace {
    root_phys: u64,
    owned_mask: u32,
}

impl Arm64AddressSpace {
    /// Allocates a fresh zeroed L0 root translation table from the static `.bss` pool.
    pub fn new() -> Option<Self> {
        let (slot, root_phys) = alloc_table()?;
        Some(Self {
            root_phys,
            owned_mask: 1u32 << slot,
        })
    }

    /// Returns the `4 KiB`-aligned physical address of the L0 root table (`TTBR0_EL1`/`TTBR1_EL1`).
    #[inline]
    pub fn root_phys(&self) -> u64 {
        self.root_phys
    }

    /// Returns the number of `4 KiB` translation tables owned by this address space.
    #[allow(dead_code)]
    #[inline]
    pub fn table_count(&self) -> u32 {
        self.owned_mask.count_ones()
    }

    /// Maps a single `4 KiB` virtual page `va` to physical page `pa` with `flags`,
    /// allocating intermediate L1/L2/L3 tables on demand from the static pool.
    pub fn map_page(&mut self, va: u64, pa: u64, flags: MapFlags) -> Result<(), &'static str> {
        if !is_canonical_va(va) {
            return Err("virtual address is not canonical 48-bit");
        }
        if (va & PAGE_MASK) != 0 {
            return Err("virtual address is not 4 KiB aligned");
        }
        let leaf_desc = flags.encode_leaf_descriptor(pa)?;

        let mut table_phys = self.root_phys;
        for level in 0..3 {
            let idx = level_index(va, level);
            let table_ptr = phys_to_table_ptr(table_phys);
            // SAFETY: `table_ptr` points to a valid `4 KiB`-aligned `PageTable` owned by `self`.
            let desc = unsafe { read_volatile(&(*table_ptr).entries[idx]) };

            if (desc & DESC_VALID) == 0 {
                let (slot, child_phys) =
                    alloc_table().ok_or("ARM64 MMU static page table pool exhausted")?;
                self.owned_mask |= 1u32 << slot;
                let table_desc = (child_phys & OA_MASK) | DESC_VALID | DESC_TABLE;
                // SAFETY: Exclusive `&mut self` access to owned table entry.
                unsafe {
                    write_volatile(&mut (*table_ptr).entries[idx], table_desc);
                }
                table_phys = child_phys;
            } else if (desc & DESC_TABLE) == 0 {
                return Err("cannot descend through block descriptor");
            } else {
                table_phys = desc & OA_MASK;
            }
        }

        let l3_idx = level_index(va, 3);
        let l3_ptr = phys_to_table_ptr(table_phys);
        // SAFETY: `l3_ptr` points to a valid owned L3 `PageTable`.
        unsafe {
            write_volatile(&mut (*l3_ptr).entries[l3_idx], leaf_desc);
        }

        #[cfg(target_arch = "aarch64")]
        {
            let active0 = ACTIVE_TTBR0_PHYS.load(Ordering::Acquire);
            let active1 = ACTIVE_TTBR1_PHYS.load(Ordering::Acquire);
            if self.root_phys == active0 || self.root_phys == active1 {
                // SAFETY: Ensures updated L3 descriptor is visible to hardware walker and flushes stale TLB entries.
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
        }

        Ok(())
    }

    /// Software L0 -> L1 -> L2 -> L3 page-table walk for `va`.
    ///
    /// Returns `Some((pa, raw_leaf_desc))` where `pa` preserves `va`'s 12-bit page offset,
    /// or `None` if any level is unmapped or non-canonical.
    pub fn translate(&self, va: u64) -> Option<(u64, u64)> {
        if !is_canonical_va(va) {
            return None;
        }

        let mut table_phys = self.root_phys;
        for level in 0..3 {
            let idx = level_index(va, level);
            let table_ptr = phys_to_table_ptr(table_phys);
            // SAFETY: `table_ptr` points to a valid `4 KiB`-aligned table in this hierarchy.
            let desc = unsafe { read_volatile(&(*table_ptr).entries[idx]) };
            if (desc & (DESC_VALID | DESC_TABLE)) != (DESC_VALID | DESC_TABLE) {
                return None;
            }
            table_phys = desc & OA_MASK;
        }

        let l3_idx = level_index(va, 3);
        let l3_ptr = phys_to_table_ptr(table_phys);
        // SAFETY: `l3_ptr` points to a valid `4 KiB`-aligned L3 table in this hierarchy.
        let leaf = unsafe { read_volatile(&(*l3_ptr).entries[l3_idx]) };
        if (leaf & (DESC_VALID | DESC_PAGE)) != (DESC_VALID | DESC_PAGE) {
            return None;
        }

        let pa = (leaf & OA_MASK) | (va & PAGE_MASK);
        Some((pa, leaf))
    }

    /// Programs `MAIR_EL1`, `TCR_EL1`, `TTBR0_EL1`, invalidates EL1/EL0 TLBs, and enables
    /// Stage 1 MMU + caches (`SCTLR_EL1.{M,C,I}`) on `aarch64`.
    #[allow(dead_code)]
    pub fn activate_ttbr0(&self) {
        ACTIVE_TTBR0_PHYS.store(self.root_phys, Ordering::Release);

        #[cfg(target_arch = "aarch64")]
        unsafe {
            let mmfr0: u64;
            core::arch::asm!(
                "mrs {mmfr0}, id_aa64mmfr0_el1",
                mmfr0 = out(reg) mmfr0,
                options(nomem, nostack, preserves_flags)
            );
            let parange = mmfr0 & 0xF;
            let ips = if parange < 5 { parange } else { 5 };
            let tcr = (TCR_48BIT_4K & !(0x7u64 << 32)) | (ips << 32);
            let sctlr: u64;
            core::arch::asm!(
                "dsb ish",
                "msr mair_el1, {mair}",
                "msr tcr_el1, {tcr}",
                "msr ttbr0_el1, {ttbr0}",
                "isb",
                "tlbi vmalle1",
                "dsb ish",
                "isb",
                "mrs {sctlr}, sctlr_el1",
                "orr {sctlr}, {sctlr}, {sctlr_bits}",
                "msr sctlr_el1, {sctlr}",
                "isb",
                mair = in(reg) MAIR_VALUE,
                tcr = in(reg) tcr,
                ttbr0 = in(reg) self.root_phys,
                sctlr = out(reg) sctlr,
                sctlr_bits = in(reg) (SCTLR_M | SCTLR_C | SCTLR_I),
                options(nostack, preserves_flags)
            );
            let _ = sctlr;
        }
    }

    /// Loads this address space root into `TTBR1_EL1` (higher-half kernel VA space)
    /// and invalidates EL1/EL0 TLBs on `aarch64`.
    #[allow(dead_code)]
    pub fn activate_ttbr1(&self) {
        ACTIVE_TTBR1_PHYS.store(self.root_phys, Ordering::Release);

        #[cfg(target_arch = "aarch64")]
        unsafe {
            core::arch::asm!(
                "dsb ish",
                "msr ttbr1_el1, {ttbr1}",
                "isb",
                "tlbi vmalle1",
                "dsb ish",
                "isb",
                ttbr1 = in(reg) self.root_phys,
                options(nostack, preserves_flags)
            );
        }
    }
}

impl Drop for Arm64AddressSpace {
    fn drop(&mut self) {
        let active0 = ACTIVE_TTBR0_PHYS.load(Ordering::Acquire);
        let active1 = ACTIVE_TTBR1_PHYS.load(Ordering::Acquire);
        if self.root_phys != 0 && self.root_phys != active0 && self.root_phys != active1 {
            POOL_BITMAP.fetch_and(!self.owned_mask, Ordering::Release);
        }
    }
}

/// Self-test verifying 4-level VMSAv8-64 table building, W^X rejection, `AP`/`PXN`/`UXN`
/// descriptor encoding, `TTBR0`/`TTBR1` canonical walks, and page-offset translation.
pub fn mmu_selftest() -> bool {
    // Sanity-check key architectural constants.
    if MAIR_VALUE != 0x00FF || TCR_48BIT_4K != 0x0000_0005_B510_3510 {
        return false;
    }

    let mut space = match Arm64AddressSpace::new() {
        Some(s) => s,
        None => return false,
    };
    if (space.root_phys() & PAGE_MASK) != 0 || space.root_phys() == 0 {
        return false;
    }

    // 1. Kernel identity mapping at QEMU virt / AVF load base (0x4008_0000), RX.
    let kern_va: u64 = 0x4008_0000;
    let kern_pa: u64 = 0x4008_0000;
    if space
        .map_page(
            kern_va,
            kern_pa,
            MapFlags {
                user: false,
                writable: false,
                executable: true,
                device: false,
            },
        )
        .is_err()
    {
        return false;
    }

    // 2. EL0 user code mapping (0x0040_0000), RX: AP_EL0_RO, PXN=1, UXN=0.
    let user_code_va: u64 = 0x0040_0000;
    let user_code_pa: u64 = 0x4100_0000;
    if space
        .map_page(
            user_code_va,
            user_code_pa,
            MapFlags {
                user: true,
                writable: false,
                executable: true,
                device: false,
            },
        )
        .is_err()
    {
        return false;
    }

    // 3. EL0 user stack mapping (0x007F_F000), RW: AP_EL0_RW, PXN=1, UXN=1.
    let user_stack_va: u64 = 0x007F_F000;
    let user_stack_pa: u64 = 0x4100_1000;
    if space
        .map_page(
            user_stack_va,
            user_stack_pa,
            MapFlags {
                user: true,
                writable: true,
                executable: false,
                device: false,
            },
        )
        .is_err()
    {
        return false;
    }

    // 4. Kernel PL011 UART device mapping (0x0900_0000), Device-nGnRnE, RW, PXN=1, UXN=1.
    if space
        .map_page(0x0900_0000, 0x0900_0000, MapFlags::kernel_device())
        .is_err()
    {
        return false;
    }

    // 5. Strict W^X rejection: writable && executable must fail.
    if space
        .map_page(
            0x0050_0000,
            0x4100_2000,
            MapFlags {
                user: true,
                writable: true,
                executable: true,
                device: false,
            },
        )
        .is_ok()
    {
        return false;
    }

    // 6. Non-canonical VA and misaligned addresses must be rejected.
    if space
        .map_page(0x1234_0000_0000_0000, 0x4100_3000, MapFlags::kernel_rw())
        .is_ok()
    {
        return false;
    }
    if space
        .map_page(0x0050_0004, 0x4100_3000, MapFlags::user_rw())
        .is_ok()
    {
        return false;
    }

    // 7. Verify L0 -> L3 walks and exact raw leaf descriptor bits.
    let (pa_k, desc_k) = match space.translate(kern_va + 0x124) {
        Some(v) => v,
        None => return false,
    };
    if pa_k != kern_pa + 0x124
        || (desc_k & AP_MASK) != AP_EL1_RO
        || (desc_k & PXN) != 0
        || (desc_k & UXN) == 0
        || (desc_k & AF) == 0
        || (desc_k & SH_INNER) != SH_INNER
    {
        return false;
    }

    let (pa_uc, desc_uc) = match space.translate(user_code_va + 0x80) {
        Some(v) => v,
        None => return false,
    };
    if pa_uc != user_code_pa + 0x80
        || (desc_uc & AP_MASK) != AP_EL0_RO
        || (desc_uc & PXN) == 0
        || (desc_uc & UXN) != 0
        || (desc_uc & (0x7 << 2)) != attr_index(ATTR_NORMAL_IDX)
    {
        return false;
    }

    let (pa_us, desc_us) = match space.translate(user_stack_va + 0xFF0) {
        Some(v) => v,
        None => return false,
    };
    if pa_us != user_stack_pa + 0xFF0
        || (desc_us & AP_MASK) != AP_EL0_RW
        || (desc_us & PXN) == 0
        || (desc_us & UXN) == 0
    {
        return false;
    }

    let (pa_dev, desc_dev) = match space.translate(0x0900_0018) {
        Some(v) => v,
        None => return false,
    };
    if pa_dev != 0x0900_0018
        || (desc_dev & AP_MASK) != AP_EL1_RW
        || (desc_dev & PXN) == 0
        || (desc_dev & UXN) == 0
        || (desc_dev & (0x7 << 2)) != attr_index(ATTR_DEVICE_IDX)
    {
        return false;
    }

    // 8. Unmapped address must return None.
    if space.translate(0x0050_0000).is_some() {
        return false;
    }

    // 9. Higher-half TTBR1 canonical kernel VA test (0xFFFF_8000_4008_0000).
    let mut ttbr1_space = match Arm64AddressSpace::new() {
        Some(s) => s,
        None => return false,
    };
    let hh_va: u64 = 0xFFFF_8000_4008_0000;
    if ttbr1_space
        .map_page(hh_va, kern_pa, MapFlags::kernel_rx())
        .is_err()
    {
        return false;
    }
    match ttbr1_space.translate(hh_va + 0x40) {
        Some((pa, desc)) => {
            pa == kern_pa + 0x40 && (desc & AP_MASK) == AP_EL1_RO && (desc & PXN) == 0
        }
        None => false,
    }
}
