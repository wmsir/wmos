//! Native ARM64 VMSAv8-64 4-Level MMU Page Table Manager (`4 KiB` granule, `2 MiB` L2 blocks, 48-bit VA).
//!
//! Pure `#![no_std]` + `alloc`, zero-float implementation backed by a `4 KiB`-aligned static
//! `.bss` fast pool of 64 page tables (`256 KiB`) with seamless dynamic heap-backed `4 KiB`
//! page-table expansion when the static pool fills. Supports `TTBR0_EL1` (lower 48-bit user /
//! identity VA space), `TTBR1_EL1` (upper 48-bit kernel VA space), `4 KiB` L3 pages, and `2 MiB`
//! L2 huge-block descriptors (`BLOCK_2M_SIZE`, `512x` more compact leaf coverage) with strict
//! hardware W^X enforcement via `AP[2:1]`, `PXN`, and `UXN`.

use alloc::alloc::{alloc_zeroed, dealloc, Layout};
use alloc::vec::Vec;
use core::cell::UnsafeCell;
use core::ptr::{read_volatile, write_bytes, write_volatile};
use core::sync::atomic::{AtomicU64, Ordering};

/// Page size in bytes (`4 KiB` translation granule).
pub const PAGE_SIZE: usize = 4096;
/// Bit shift for a `4 KiB` page (`1 << 12`).
pub const PAGE_SHIFT: u64 = 12;
/// Page offset mask (`0xFFF`).
pub const PAGE_MASK: u64 = (PAGE_SIZE as u64) - 1;
/// `2 MiB` Level-2 huge-block span (`512 * 4 KiB = 2,097,152` bytes).
pub const BLOCK_2M_SIZE: u64 = 2 * 1024 * 1024;
/// `2 MiB` Level-2 block offset mask (`0x001F_FFFF`).
pub const BLOCK_2M_MASK: u64 = BLOCK_2M_SIZE - 1;
/// 48-bit Output Address mask for a `2 MiB` L2 block descriptor (`bits [47:21]`).
pub const BLOCK_2M_OA_MASK: u64 = 0x0000_FFFF_FFE0_0000;
/// `1 GiB` Level-1 block span (`1 << 30`).
pub const BLOCK_1G_SIZE: u64 = 1024 * 1024 * 1024;
/// `1 GiB` Level-1 block offset mask (`0x3FFF_FFFF`).
pub const BLOCK_1G_MASK: u64 = BLOCK_1G_SIZE - 1;
/// 48-bit Output Address mask for a `1 GiB` L1 block descriptor (`bits [47:30]`).
pub const BLOCK_1G_OA_MASK: u64 = 0x0000_FFFF_C000_0000;

/// Number of 64-bit descriptors per `4 KiB` translation table (`512`).
pub const ENTRIES_PER_TABLE: usize = 512;
/// Number of `4 KiB` translation tables in the fast static `.bss` pool (`256 KiB`).
pub const PT_POOL_CAPACITY: usize = 64;

/// Output Address mask for 48-bit `4 KiB` physical addresses (`bits [47:12]`).
pub const OA_MASK: u64 = 0x0000_FFFF_FFFF_F000;

/// Descriptor type mask (`bits [1:0]`).
pub const DESC_TYPE_MASK: u64 = 0b11;
/// Descriptor bit 0: valid entry (`0b01` at L1/L2 encodes a huge-block leaf descriptor).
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
/// Shareability mask (`SH[1:0]`, bits `[9:8]`).
pub const SH_MASK: u64 = 3 << 8;

/// `MAIR_EL1` attribute index 0: Normal memory, Outer/Inner Write-Back RW-Allocate (`0xFF`).
pub const ATTR_NORMAL_IDX: u64 = 0;
/// `MAIR_EL1` attribute index 1: Device-nGnRnE (`0x00`).
pub const ATTR_DEVICE_IDX: u64 = 1;
/// `AttrIndx[2:0]` field mask (`bits [4:2]`).
pub const ATTR_INDX_MASK: u64 = 0x7 << 2;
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

/// Allowed software-supplied attribute/permission bits for `map_block_2m` raw `flags`.
pub const BLOCK_ATTR_FLAGS_MASK: u64 = ATTR_INDX_MASK | AP_MASK | SH_MASK | AF | PXN | UXN;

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

/// Validates strict VMSAv8-64 hardware W^X and privilege-isolation rules on raw leaf/block
/// attribute flags (`AP[2:1]`, `PXN`, `UXN`, `AttrIndx`).
pub const fn validate_wx_raw_flags(flags: u64) -> Result<u64, &'static str> {
    if (flags & DESC_TABLE) != 0 {
        return Err("L2 2 MiB block flags must keep descriptor bit 1 clear");
    }
    if (flags & !(BLOCK_ATTR_FLAGS_MASK | DESC_VALID)) != 0 {
        return Err("unsupported reserved bits set in 2 MiB block flags");
    }

    let ap = flags & AP_MASK;
    let writable = ap == AP_EL1_RW || ap == AP_EL0_RW;
    let user_accessible = ap == AP_EL0_RW || ap == AP_EL0_RO;
    let el1_exec = (flags & PXN) == 0;
    let el0_exec = (flags & UXN) == 0;
    let is_device = (flags & ATTR_INDX_MASK) == attr_index(ATTR_DEVICE_IDX);

    if writable && (el1_exec || el0_exec) {
        return Err("W^X violation: 2 MiB block cannot be both writable and executable");
    }
    if is_device && (el1_exec || el0_exec) {
        return Err("device memory 2 MiB block cannot be executable");
    }
    if el1_exec && el0_exec {
        return Err("privilege W^X violation: block cannot be executable at both EL0 and EL1");
    }
    if user_accessible && el1_exec {
        return Err("privilege isolation violation: EL0-accessible block must set PXN");
    }
    if !user_accessible && el0_exec {
        return Err("privilege isolation violation: EL1-only block must set UXN");
    }

    Ok((flags & BLOCK_ATTR_FLAGS_MASK) | AF | DESC_VALID)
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

/// 64-bit allocation bitmap for `PAGE_TABLE_POOL` (`1` = allocated, `0` = free).
static POOL_BITMAP: AtomicU64 = AtomicU64::new(0);
/// Count of active dynamically heap-allocated `4 KiB` translation tables across address spaces.
static DYNAMIC_PT_ALLOCATED: AtomicU64 = AtomicU64::new(0);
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
    // SAFETY: Caller guarantees `slot < PT_POOL_CAPACITY`, within the static `[PageTable; 64]` array.
    unsafe { pool_base_ptr().add(slot) }
}

fn alloc_static_table() -> Option<(usize, u64)> {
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
            bits | (1u64 << idx),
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
        POOL_BITMAP.fetch_and(!(1u64 << claimed_slot), Ordering::Release);
        return None;
    }
    Some((claimed_slot, phys))
}

fn alloc_dynamic_heap_table() -> Option<(*mut PageTable, u64)> {
    let layout = match Layout::from_size_align(PAGE_SIZE, PAGE_SIZE) {
        Ok(l) => l,
        Err(_) => return None,
    };
    // SAFETY: `layout` has non-zero size `4096` and power-of-two alignment `4096`.
    let raw = unsafe { alloc_zeroed(layout) };
    if raw.is_null() {
        return None;
    }
    let ptr = raw.cast::<PageTable>();
    let phys = ptr as u64;
    if (phys & PAGE_MASK) != 0 || (phys & !OA_MASK) != 0 {
        // SAFETY: `raw` was just allocated with `layout`.
        unsafe {
            dealloc(raw, layout);
        }
        return None;
    }
    DYNAMIC_PT_ALLOCATED.fetch_add(1, Ordering::Relaxed);
    Some((ptr, phys))
}

/// Returns the number of translation tables currently allocated from the static `.bss` pool.
#[allow(dead_code)]
pub fn pool_allocated_count() -> u32 {
    POOL_BITMAP.load(Ordering::Acquire).count_ones()
}

/// Returns the number of dynamically heap-allocated `4 KiB` translation tables currently active.
#[allow(dead_code)]
pub fn dynamic_pool_allocated_count() -> u64 {
    DYNAMIC_PT_ALLOCATED.load(Ordering::Acquire)
}

/// Memory mapping permissions and attributes for VMSAv8-64 `4 KiB` leaf pages and `2 MiB` blocks.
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

    /// Converts typed [`MapFlags`] into validated VMSAv8-64 hardware attribute/permission bits
    /// suitable for [`Arm64AddressSpace::map_block_2m`], enforcing strict W^X.
    pub const fn to_hw_attr_flags(self) -> Result<u64, &'static str> {
        if self.writable && self.executable {
            return Err("W^X violation: mapping cannot be both writable and executable");
        }
        if self.device && self.executable {
            return Err("device memory mapping cannot be executable");
        }

        let ap = match (self.user, self.writable) {
            (false, true) => AP_EL1_RW,
            (true, true) => AP_EL0_RW,
            (false, false) => AP_EL1_RO,
            (true, false) => AP_EL0_RO,
        };

        let xn = if self.executable {
            if self.user {
                PXN
            } else {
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

        Ok(AF | sh | ap | attr | xn)
    }

    /// Encodes `pa` and `self` into a VMSAv8-64 L3 `4 KiB` leaf descriptor, enforcing W^X.
    pub fn encode_leaf_descriptor(self, pa: u64) -> Result<u64, &'static str> {
        let hw_attrs = self.to_hw_attr_flags()?;
        if (pa & PAGE_MASK) != 0 {
            return Err("physical address is not 4 KiB aligned");
        }
        if (pa & !OA_MASK) != 0 {
            return Err("physical address exceeds 48-bit output address range");
        }
        Ok((pa & OA_MASK) | DESC_VALID | DESC_PAGE | hw_attrs)
    }

    /// Encodes `pa` and `self` into a VMSAv8-64 L2 `2 MiB` block descriptor (`bits [1:0] == 0b01`),
    /// enforcing `2 MiB` alignment and strict W^X.
    #[allow(dead_code)]
    pub const fn encode_block_2m_descriptor(self, pa: u64) -> Result<u64, &'static str> {
        let hw_attrs = match self.to_hw_attr_flags() {
            Ok(a) => a,
            Err(e) => return Err(e),
        };
        if (pa & BLOCK_2M_MASK) != 0 {
            return Err("physical address is not 2 MiB aligned");
        }
        if (pa & !BLOCK_2M_OA_MASK) != 0 {
            return Err("physical address exceeds 48-bit output address range");
        }
        Ok((pa & BLOCK_2M_OA_MASK) | DESC_VALID | hw_attrs)
    }
}

/// Hardware 4-level VMSAv8-64 address space rooted at an L0 translation table, supporting
/// static `.bss` fast-pool allocation with seamless dynamic heap-backed page-table expansion.
pub struct Arm64AddressSpace {
    root_phys: u64,
    owned_mask: u64,
    dyn_tables: Vec<*mut PageTable>,
}

impl Arm64AddressSpace {
    /// Allocates a fresh zeroed L0 root translation table from the static pool (falling back
    /// to a `4 KiB`-aligned dynamic heap page table when the static pool is full).
    pub fn new() -> Option<Self> {
        if let Some((slot, root_phys)) = alloc_static_table() {
            return Some(Self {
                root_phys,
                owned_mask: 1u64 << slot,
                dyn_tables: Vec::new(),
            });
        }
        let (ptr, root_phys) = alloc_dynamic_heap_table()?;
        let mut dyn_tables = Vec::with_capacity(4);
        dyn_tables.push(ptr);
        Some(Self {
            root_phys,
            owned_mask: 0,
            dyn_tables,
        })
    }

    fn alloc_child_table(&mut self) -> Option<u64> {
        if let Some((slot, phys)) = alloc_static_table() {
            self.owned_mask |= 1u64 << slot;
            return Some(phys);
        }
        let (ptr, phys) = alloc_dynamic_heap_table()?;
        self.dyn_tables.push(ptr);
        Some(phys)
    }

    /// Resolves a `4 KiB`-aligned physical address to a table pointer with valid provenance
    /// inside `PAGE_TABLE_POOL` or `self.dyn_tables`, falling back to an identity-mapped pointer.
    #[inline]
    fn resolve_table_ptr(&self, phys: u64) -> *mut PageTable {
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
        let mut i = 0usize;
        while i < self.dyn_tables.len() {
            let p = self.dyn_tables[i];
            if (p as u64) == phys {
                return p;
            }
            i += 1;
        }
        phys as *mut PageTable
    }

    #[inline]
    fn flush_tlb_if_active(&self) {
        #[cfg(target_arch = "aarch64")]
        {
            let active0 = ACTIVE_TTBR0_PHYS.load(Ordering::Acquire);
            let active1 = ACTIVE_TTBR1_PHYS.load(Ordering::Acquire);
            if self.root_phys == active0 || self.root_phys == active1 {
                // SAFETY: Ensures updated descriptor is visible to hardware walker and flushes stale TLBs.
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
    }

    /// Returns the `4 KiB`-aligned physical address of the L0 root table (`TTBR0_EL1`/`TTBR1_EL1`).
    #[inline]
    pub fn root_phys(&self) -> u64 {
        self.root_phys
    }

    /// Returns the total number of `4 KiB` translation tables (static + dynamic) owned by this space.
    #[allow(dead_code)]
    #[inline]
    pub fn table_count(&self) -> u32 {
        self.owned_mask.count_ones() + (self.dyn_tables.len() as u32)
    }

    /// Returns the number of dynamically heap-allocated `4 KiB` translation tables owned by this space.
    #[allow(dead_code)]
    #[inline]
    pub fn dynamic_table_count(&self) -> usize {
        self.dyn_tables.len()
    }

    /// Maps a single `4 KiB` virtual page `va` to physical page `pa` with `flags`,
    /// allocating intermediate L1/L2/L3 tables on demand.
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
            let table_ptr = self.resolve_table_ptr(table_phys);
            // SAFETY: `table_ptr` points to a valid `4 KiB`-aligned `PageTable` owned by `self`.
            let desc = unsafe { read_volatile(&(*table_ptr).entries[idx]) };

            if (desc & DESC_VALID) == 0 {
                let child_phys = self
                    .alloc_child_table()
                    .ok_or("ARM64 MMU page table allocation exhausted")?;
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
        let l3_ptr = self.resolve_table_ptr(table_phys);
        // SAFETY: `l3_ptr` points to a valid owned L3 `PageTable`.
        unsafe {
            write_volatile(&mut (*l3_ptr).entries[l3_idx], leaf_desc);
        }

        self.flush_tlb_if_active();
        Ok(())
    }

    /// Maps a `2 MiB`-aligned virtual region `[va, va + BLOCK_2M_SIZE)` to `[pa, pa + BLOCK_2M_SIZE)`
    /// using a VMSAv8-64 Level-2 huge-block descriptor (`bit 1 == 0, bit 0 == 1`), enforcing strict
    /// hardware W^X (`AP[2:1]`, `PXN`, `UXN`) on `flags`.
    pub fn map_block_2m(&mut self, va: u64, pa: u64, flags: u64) -> Result<(), &'static str> {
        if !is_canonical_va(va) {
            return Err("virtual address is not canonical 48-bit");
        }
        if (va & BLOCK_2M_MASK) != 0 {
            return Err("virtual address is not 2 MiB aligned");
        }
        if (pa & BLOCK_2M_MASK) != 0 {
            return Err("physical address is not 2 MiB aligned");
        }
        if (pa & !BLOCK_2M_OA_MASK) != 0 {
            return Err("physical address exceeds 48-bit output address range");
        }

        let validated_attrs = validate_wx_raw_flags(flags)?;
        let block_desc = (pa & BLOCK_2M_OA_MASK) | validated_attrs;

        let mut table_phys = self.root_phys;
        for level in 0..2 {
            let idx = level_index(va, level);
            let table_ptr = self.resolve_table_ptr(table_phys);
            // SAFETY: `table_ptr` points to a valid `4 KiB`-aligned `PageTable` owned by `self`.
            let desc = unsafe { read_volatile(&(*table_ptr).entries[idx]) };

            if (desc & DESC_VALID) == 0 {
                let child_phys = self
                    .alloc_child_table()
                    .ok_or("ARM64 MMU page table allocation exhausted")?;
                let table_desc = (child_phys & OA_MASK) | DESC_VALID | DESC_TABLE;
                // SAFETY: Exclusive `&mut self` access to owned table entry.
                unsafe {
                    write_volatile(&mut (*table_ptr).entries[idx], table_desc);
                }
                table_phys = child_phys;
            } else if (desc & DESC_TABLE) == 0 {
                return Err("cannot descend through L1 block descriptor");
            } else {
                table_phys = desc & OA_MASK;
            }
        }

        let l2_idx = level_index(va, 2);
        let l2_ptr = self.resolve_table_ptr(table_phys);
        // SAFETY: `l2_ptr` points to a valid owned L2 `PageTable`.
        let existing_l2 = unsafe { read_volatile(&(*l2_ptr).entries[l2_idx]) };
        if (existing_l2 & (DESC_VALID | DESC_TABLE)) == (DESC_VALID | DESC_TABLE) {
            return Err("cannot overwrite existing L2 page table with 2 MiB block");
        }
        // SAFETY: Exclusive `&mut self` access to owned L2 table entry.
        unsafe {
            write_volatile(&mut (*l2_ptr).entries[l2_idx], block_desc);
        }

        self.flush_tlb_if_active();
        Ok(())
    }

    /// Typed [`MapFlags`] wrapper around [`Self::map_block_2m`].
    #[allow(dead_code)]
    pub fn map_block_2m_flags(
        &mut self,
        va: u64,
        pa: u64,
        flags: MapFlags,
    ) -> Result<(), &'static str> {
        let raw_flags = flags.to_hw_attr_flags()?;
        self.map_block_2m(va, pa, raw_flags)
    }

    /// Software VMSAv8-64 walk for `va` supporting L1 `1 GiB` blocks (`0b01`), L2 `2 MiB` blocks
    /// (`0b01`), and L3 `4 KiB` pages (`0b11`).
    ///
    /// Returns `Some((pa, raw_leaf_or_block_desc))` preserving `va`'s block/page offset,
    /// or `None` if unmapped or non-canonical.
    pub fn translate(&self, va: u64) -> Option<(u64, u64)> {
        if !is_canonical_va(va) {
            return None;
        }

        // Level 0: must resolve via table descriptor (`0b11`).
        let l0_ptr = self.resolve_table_ptr(self.root_phys);
        // SAFETY: `l0_ptr` points to the valid `4 KiB`-aligned L0 root owned by `self`.
        let l0_desc = unsafe { read_volatile(&(*l0_ptr).entries[level_index(va, 0)]) };
        if (l0_desc & (DESC_VALID | DESC_TABLE)) != (DESC_VALID | DESC_TABLE) {
            return None;
        }

        // Level 1: either `1 GiB` block (`0b01`) or L2 table (`0b11`).
        let l1_ptr = self.resolve_table_ptr(l0_desc & OA_MASK);
        // SAFETY: `l1_ptr` points to a valid `4 KiB`-aligned L1 table in this hierarchy.
        let l1_desc = unsafe { read_volatile(&(*l1_ptr).entries[level_index(va, 1)]) };
        if (l1_desc & DESC_VALID) == 0 {
            return None;
        }
        if (l1_desc & DESC_TABLE) == 0 {
            let pa = (l1_desc & BLOCK_1G_OA_MASK) | (va & BLOCK_1G_MASK);
            return Some((pa, l1_desc));
        }

        // Level 2: either `2 MiB` huge block (`0b01`) or L3 table (`0b11`).
        let l2_ptr = self.resolve_table_ptr(l1_desc & OA_MASK);
        // SAFETY: `l2_ptr` points to a valid `4 KiB`-aligned L2 table in this hierarchy.
        let l2_desc = unsafe { read_volatile(&(*l2_ptr).entries[level_index(va, 2)]) };
        if (l2_desc & DESC_VALID) == 0 {
            return None;
        }
        if (l2_desc & DESC_TABLE) == 0 {
            let pa = (l2_desc & BLOCK_2M_OA_MASK) | (va & BLOCK_2M_MASK);
            return Some((pa, l2_desc));
        }

        // Level 3: `4 KiB` page descriptor (`0b11`).
        let l3_ptr = self.resolve_table_ptr(l2_desc & OA_MASK);
        // SAFETY: `l3_ptr` points to a valid `4 KiB`-aligned L3 table in this hierarchy.
        let leaf = unsafe { read_volatile(&(*l3_ptr).entries[level_index(va, 3)]) };
        if (leaf & (DESC_VALID | DESC_PAGE)) != (DESC_VALID | DESC_PAGE) {
            return None;
        }

        let pa = (leaf & OA_MASK) | (va & PAGE_MASK);
        Some((pa, leaf))
    }

    /// Translates `va` across `1 GiB` L1 blocks, `2 MiB` L2 blocks, and `4 KiB` L3 pages,
    /// returning `Some((pa, raw_descriptor))` when mapped.
    #[inline]
    pub fn translate_va(&self, va: u64) -> Option<(u64, u64)> {
        self.translate(va)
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
            if self.owned_mask != 0 {
                POOL_BITMAP.fetch_and(!self.owned_mask, Ordering::Release);
            }
            if let Ok(layout) = Layout::from_size_align(PAGE_SIZE, PAGE_SIZE) {
                while let Some(ptr) = self.dyn_tables.pop() {
                    if !ptr.is_null() {
                        // SAFETY: `ptr` was allocated via `alloc_zeroed(layout)` and is not live in TTBR0/1.
                        unsafe {
                            dealloc(ptr.cast::<u8>(), layout);
                        }
                        DYNAMIC_PT_ALLOCATED.fetch_sub(1, Ordering::Relaxed);
                    }
                }
            }
        }
    }
}

/// Self-test verifying 4-level VMSAv8-64 table building, W^X rejection, `AP`/`PXN`/`UXN`
/// descriptor encoding, `TTBR0`/`TTBR1` canonical walks, and page-offset translation.
pub fn mmu_selftest() -> bool {
    // Sanity-check key architectural constants.
    if MAIR_VALUE != 0x00FF
        || TCR_48BIT_4K != 0x0000_0005_B510_3510
        || BLOCK_2M_SIZE != 2 * 1024 * 1024
    {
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
