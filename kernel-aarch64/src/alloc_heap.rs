//! ARM64 `#![no_std]` Multi-Arena Coalescing Kernel Heap & High-RAM Physical Frame Pool.
//!
//! Exposes [`LockedArm64Heap`] implementing [`core::alloc::GlobalAlloc`] backed by
//! an IRQ-safe `AtomicBool` CAS spinlock and a multi-arena address-ordered coalescing
//! free-list allocator ([`Arm64Heap`], up to [`MAX_HEAP_ARENAS`] arenas). Boots immediately
//! on Arena 0 (`4 MiB` static `.bss`) and supports dynamic secondary arena linking plus
//! [`Arm64HighFramePool`] tracking up to `32 GiB` of DTB `/memory` physical RAM frames.

use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::vec::Vec;
use core::alloc::{GlobalAlloc, Layout};
use core::cell::UnsafeCell;
use core::mem::size_of;
use core::ptr::null_mut;
use core::sync::atomic::{AtomicBool, Ordering};

/// Static primary kernel heap arena capacity (`4 MiB` in `.bss`).
pub const HEAP_SIZE: usize = 4 * 1024 * 1024;
/// Maximum number of disjoint contiguous memory arenas managed by [`Arm64Heap`].
pub const MAX_HEAP_ARENAS: usize = 8;

/// Physical frame granule (`4 KiB`) managed by [`Arm64HighFramePool`].
pub const HIGH_FRAME_SIZE: u64 = 4096;
/// `4 KiB` physical frame alignment mask (`0xFFF`).
pub const HIGH_FRAME_MASK: u64 = HIGH_FRAME_SIZE - 1;
/// Maximum physical high-RAM capacity (`32 GiB`) tracked by [`Arm64HighFramePool`].
pub const MAX_HIGH_RAM_GIB: u64 = 32;
/// Maximum physical high-RAM capacity in bytes (`32 GiB`).
pub const MAX_HIGH_RAM_BYTES: u64 = MAX_HIGH_RAM_GIB * 1024 * 1024 * 1024;
/// Maximum number of DTB high-RAM physical banks registered in [`Arm64HighFramePool`].
pub const MAX_HIGH_RAM_ARENAS: usize = 16;
/// Maximum number of disjoint free frame extents tracked simultaneously in [`Arm64HighFramePool`].
pub const MAX_HIGH_FRAME_EXTENTS: usize = 64;
/// Maximum buddy allocation order (`4 KiB << 23 == 32 GiB`).
pub const MAX_BUDDY_ORDER: u32 = 23;

const MIN_ALIGN: usize = 16;
const MIN_BLOCK_SIZE: usize = 32;
const ALLOC_MAGIC: usize = 0x574D_4F53_4136_3401;
const FREED_MAGIC: usize = 0x574D_4F53_4652_4545;

/// Live kernel heap utilization statistics across all active arenas.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HeapStats {
    pub total_bytes: usize,
    pub used_bytes: usize,
    pub free_bytes: usize,
    pub alloc_count: u64,
    pub free_count: u64,
}

/// Aligned `[start, end)` bounds of an individual [`Arm64Heap`] arena.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HeapArenaBounds {
    pub start: usize,
    pub end: usize,
}

impl HeapArenaBounds {
    pub const fn empty() -> Self {
        Self { start: 0, end: 0 }
    }
}

#[repr(C)]
struct FreeNode {
    size: usize,
    next: *mut FreeNode,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct AllocHeader {
    magic: usize,
    block_start: usize,
    block_size: usize,
    _pad: usize,
}

/// Multi-arena address-ordered coalescing free-list allocator supporting up to [`MAX_HEAP_ARENAS`]
/// disjoint contiguous memory regions.
pub struct Arm64Heap {
    initialized: bool,
    arenas: [HeapArenaBounds; MAX_HEAP_ARENAS],
    arena_count: usize,
    head: *mut FreeNode,
    total_bytes: usize,
    used_bytes: usize,
    alloc_count: u64,
    free_count: u64,
}

// Compile-time structural layout checks.
const _: () = assert!(size_of::<FreeNode>() <= MIN_BLOCK_SIZE);
const _: () = assert!(size_of::<AllocHeader>() == 32);
const _: () = assert!(size_of::<AllocHeader>() % MIN_ALIGN == 0);

#[inline]
fn checked_align_up(val: usize, align: usize) -> Option<usize> {
    let mask = align.checked_sub(1)?;
    val.checked_add(mask).map(|v| v & !mask)
}

#[inline]
const fn checked_align_up_u64(val: u64, align: u64) -> Option<u64> {
    if align == 0 || (align & (align - 1)) != 0 {
        return None;
    }
    let mask = align - 1;
    match val.checked_add(mask) {
        Some(v) => Some(v & !mask),
        None => None,
    }
}

impl Arm64Heap {
    /// Creates an uninitialized multi-arena allocator instance.
    pub const fn new() -> Self {
        Self {
            initialized: false,
            arenas: [HeapArenaBounds::empty(); MAX_HEAP_ARENAS],
            arena_count: 0,
            head: null_mut(),
            total_bytes: 0,
            used_bytes: 0,
            alloc_count: 0,
            free_count: 0,
        }
    }

    /// Returns the number of active arenas currently linked into this heap (`0..=MAX_HEAP_ARENAS`).
    #[allow(dead_code)]
    #[inline]
    pub const fn arena_count(&self) -> usize {
        self.arena_count
    }

    /// Returns the aligned `[start, end)` bounds of arena `index`, if active.
    #[allow(dead_code)]
    #[inline]
    pub const fn arena_bounds(&self, index: usize) -> Option<HeapArenaBounds> {
        if index < self.arena_count {
            Some(self.arenas[index])
        } else {
            None
        }
    }

    #[inline]
    fn find_arena(&self, addr: usize) -> Option<HeapArenaBounds> {
        let mut i = 0usize;
        while i < self.arena_count {
            let a = self.arenas[i];
            if addr >= a.start && addr < a.end {
                return Some(a);
            }
            i += 1;
        }
        None
    }

    /// Initializes the primary free-list arena (Arena 0) over `[base, base + size)`.
    ///
    /// # Safety
    /// Caller must guarantee `[base, base + size)` is valid writable memory exclusively
    /// owned by this allocator for the lifetime of allocations made from it.
    pub unsafe fn init_region(&mut self, base: *mut u8, size: usize) {
        if base.is_null() {
            return;
        }
        let raw_start = base as usize;
        let raw_end = raw_start.saturating_add(size);
        let start = match checked_align_up(raw_start, MIN_ALIGN) {
            Some(v) => v,
            None => return,
        };
        let end = raw_end & !(MIN_ALIGN - 1);
        if end <= start || (end - start) < MIN_BLOCK_SIZE {
            return;
        }

        let usable = end - start;
        let node = start as *mut FreeNode;
        (*node).size = usable;
        (*node).next = null_mut();

        self.initialized = true;
        self.arenas = [HeapArenaBounds::empty(); MAX_HEAP_ARENAS];
        self.arenas[0] = HeapArenaBounds { start, end };
        self.arena_count = 1;
        self.head = node;
        self.total_bytes = usable;
        self.used_bytes = 0;
        self.alloc_count = 0;
        self.free_count = 0;
    }

    /// Seamlessly links an additional disjoint contiguous writable memory arena into this heap.
    ///
    /// Returns `true` if the arena was aligned, non-overlapping, within [`MAX_HEAP_ARENAS`],
    /// and linked into the address-ordered free list. Never merges free nodes across distinct
    /// arena boundaries so per-arena pointer provenance remains strictly isolated.
    ///
    /// # Safety
    /// Caller must guarantee `[base, base + size)` is valid writable memory exclusively
    /// owned by this allocator for the lifetime of allocations made from it.
    pub unsafe fn add_secondary_arena(&mut self, base: *mut u8, size: usize) -> bool {
        if base.is_null() || size < MIN_BLOCK_SIZE {
            return false;
        }
        if !self.initialized {
            self.init_region(base, size);
            return self.initialized;
        }
        if self.arena_count >= MAX_HEAP_ARENAS {
            return false;
        }

        let raw_start = base as usize;
        let raw_end = match raw_start.checked_add(size) {
            Some(v) => v,
            None => return false,
        };
        let start = match checked_align_up(raw_start, MIN_ALIGN) {
            Some(v) => v,
            None => return false,
        };
        let end = raw_end & !(MIN_ALIGN - 1);
        if end <= start || (end - start) < MIN_BLOCK_SIZE {
            return false;
        }

        // Reject overlapping or duplicate arena registrations.
        let mut i = 0usize;
        while i < self.arena_count {
            let existing = self.arenas[i];
            if !(end <= existing.start || start >= existing.end) {
                return false;
            }
            i += 1;
        }

        let usable = end - start;
        self.arenas[self.arena_count] = HeapArenaBounds { start, end };
        self.arena_count += 1;
        self.total_bytes = self.total_bytes.saturating_add(usable);

        // Insert new arena's initial FreeNode into address-ordered list without cross-arena merge.
        let mut prev: *mut FreeNode = null_mut();
        let mut curr = self.head;
        while !curr.is_null() && (curr as usize) < start {
            prev = curr;
            curr = (*curr).next;
        }

        let new_node = start as *mut FreeNode;
        (*new_node).size = usable;
        (*new_node).next = curr;
        if prev.is_null() {
            self.head = new_node;
        } else {
            (*prev).next = new_node;
        }

        true
    }

    /// Allocates a block satisfying `layout` from any active arena, splitting prefix/suffix
    /// free blocks when possible.
    ///
    /// # Safety
    /// Caller must ensure exclusive access to `&mut self` (typically via an IRQ-safe lock).
    pub unsafe fn alloc(&mut self, layout: Layout) -> *mut u8 {
        if !self.initialized {
            return null_mut();
        }

        let align = layout.align().max(MIN_ALIGN);
        if !align.is_power_of_two() {
            return null_mut();
        }
        let payload_size = layout.size().max(1);
        let hdr_size = size_of::<AllocHeader>();

        let mut prev: *mut FreeNode = null_mut();
        let mut curr = self.head;

        while !curr.is_null() {
            let node_start = curr as usize;
            let node_size = (*curr).size;
            let node_end = match node_start.checked_add(node_size) {
                Some(end) => end,
                None => return null_mut(),
            };
            let next_node = (*curr).next;

            let min_user = match node_start.checked_add(hdr_size) {
                Some(v) => v,
                None => {
                    prev = curr;
                    curr = next_node;
                    continue;
                }
            };
            let user_ptr = match checked_align_up(min_user, align) {
                Some(v) => v,
                None => return null_mut(),
            };
            let hdr_addr = user_ptr - hdr_size;
            let prefix = hdr_addr - node_start;

            let (alloc_start, keep_prefix) = if prefix >= MIN_BLOCK_SIZE {
                (hdr_addr, true)
            } else {
                (node_start, false)
            };

            let raw_end = match user_ptr.checked_add(payload_size) {
                Some(v) => v,
                None => return null_mut(),
            };
            let aligned_end = match checked_align_up(raw_end, MIN_ALIGN) {
                Some(v) => v,
                None => return null_mut(),
            };
            let min_alloc_end = match alloc_start.checked_add(MIN_BLOCK_SIZE) {
                Some(v) => v,
                None => return null_mut(),
            };
            let desired_end = aligned_end.max(min_alloc_end);

            if desired_end <= node_end {
                let suffix = node_end - desired_end;
                let (alloc_end, tail_node) = if suffix >= MIN_BLOCK_SIZE {
                    let split = desired_end as *mut FreeNode;
                    (*split).size = suffix;
                    (*split).next = next_node;
                    (desired_end, split)
                } else {
                    (node_end, next_node)
                };

                if keep_prefix {
                    (*curr).size = prefix;
                    (*curr).next = tail_node;
                } else if prev.is_null() {
                    self.head = tail_node;
                } else {
                    (*prev).next = tail_node;
                }

                let block_size = alloc_end - alloc_start;
                let hdr = hdr_addr as *mut AllocHeader;
                *hdr = AllocHeader {
                    magic: ALLOC_MAGIC,
                    block_start: alloc_start,
                    block_size,
                    _pad: 0,
                };

                self.used_bytes = self.used_bytes.saturating_add(block_size);
                self.alloc_count = self.alloc_count.saturating_add(1);
                return user_ptr as *mut u8;
            }

            prev = curr;
            curr = next_node;
        }

        null_mut()
    }

    /// Frees a previously allocated pointer and coalesces with adjacent free blocks within the
    /// same arena.
    ///
    /// # Safety
    /// `ptr` must have been returned by [`Self::alloc`] on this heap and not yet freed.
    pub unsafe fn dealloc(&mut self, ptr: *mut u8, _layout: Layout) {
        if !self.initialized || ptr.is_null() {
            return;
        }
        let user_addr = ptr as usize;
        let hdr_size = size_of::<AllocHeader>();
        let arena = match self.find_arena(user_addr) {
            Some(a) => a,
            None => return,
        };
        if user_addr < arena.start.saturating_add(hdr_size) || user_addr >= arena.end {
            return;
        }

        let hdr_ptr = (user_addr - hdr_size) as *mut AllocHeader;
        let hdr = *hdr_ptr;
        if hdr.magic != ALLOC_MAGIC {
            return;
        }
        if hdr.block_start < arena.start
            || hdr.block_size < MIN_BLOCK_SIZE
            || hdr.block_start.saturating_add(hdr.block_size) > arena.end
        {
            return;
        }

        // Poison header magic before returning memory to the free list.
        (*hdr_ptr).magic = FREED_MAGIC;

        self.used_bytes = self.used_bytes.saturating_sub(hdr.block_size);
        self.free_count = self.free_count.saturating_add(1);

        let block_addr = hdr.block_start;
        let block_size = hdr.block_size;

        // Locate insertion point in address-sorted free list.
        let mut prev: *mut FreeNode = null_mut();
        let mut curr = self.head;
        while !curr.is_null() && (curr as usize) < block_addr {
            prev = curr;
            curr = (*curr).next;
        }

        let new_node = block_addr as *mut FreeNode;
        (*new_node).size = block_size;
        (*new_node).next = curr;

        // Coalesce with next neighbor only when contiguous AND inside the same arena.
        if !curr.is_null() {
            let curr_addr = curr as usize;
            let curr_end = curr_addr.saturating_add((*curr).size);
            if curr_end <= arena.end
                && block_addr.saturating_add((*new_node).size) == curr_addr
            {
                (*new_node).size = (*new_node).size.saturating_add((*curr).size);
                (*new_node).next = (*curr).next;
            }
        }

        // Link and coalesce with previous neighbor only when contiguous AND inside the same arena.
        if prev.is_null() {
            self.head = new_node;
        } else {
            let prev_addr = prev as usize;
            if prev_addr >= arena.start
                && prev_addr.saturating_add((*prev).size) == block_addr
            {
                (*prev).size = (*prev).size.saturating_add((*new_node).size);
                (*prev).next = (*new_node).next;
            } else {
                (*prev).next = new_node;
            }
        }
    }

    /// Returns a snapshot of allocator utilization metrics across all active arenas.
    pub fn stats(&self) -> HeapStats {
        HeapStats {
            total_bytes: self.total_bytes,
            used_bytes: self.used_bytes,
            free_bytes: self.total_bytes.saturating_sub(self.used_bytes),
            alloc_count: self.alloc_count,
            free_count: self.free_count,
        }
    }

    /// Counts the current number of disjoint free blocks across all arenas in the free list.
    #[allow(dead_code)]
    pub unsafe fn free_block_count(&self) -> usize {
        let mut count = 0usize;
        let mut curr = self.head;
        while !curr.is_null() {
            count += 1;
            curr = (*curr).next;
        }
        count
    }
}

/// Contiguous `4 KiB`-aligned physical memory span `[base_pa, base_pa + byte_len)`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HighFrameExtent {
    pub base_pa: u64,
    pub byte_len: u64,
}

impl HighFrameExtent {
    pub const fn empty() -> Self {
        Self {
            base_pa: 0,
            byte_len: 0,
        }
    }

    #[inline]
    pub const fn end_pa(&self) -> u64 {
        self.base_pa.saturating_add(self.byte_len)
    }
}

/// Snapshot of [`Arm64HighFramePool`] utilization across up to `32 GiB` of physical RAM.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HighFramePoolStats {
    pub arena_count: usize,
    pub extent_count: usize,
    pub total_bytes: u64,
    pub used_bytes: u64,
    pub free_bytes: u64,
    pub alloc_count: u64,
    pub free_count: u64,
}

/// Zero-heap physical frame & power-of-two buddy-range allocator tracking up to `32 GiB`
/// of DTB `/memory` expansion RAM without touching unmapped physical memory addresses.
pub struct Arm64HighFramePool {
    arenas: [HighFrameExtent; MAX_HIGH_RAM_ARENAS],
    arena_count: usize,
    extents: [HighFrameExtent; MAX_HIGH_FRAME_EXTENTS],
    extent_count: usize,
    total_bytes: u64,
    used_bytes: u64,
    alloc_count: u64,
    free_count: u64,
}

impl Arm64HighFramePool {
    /// Creates an empty physical frame pool.
    pub const fn new() -> Self {
        Self {
            arenas: [HighFrameExtent::empty(); MAX_HIGH_RAM_ARENAS],
            arena_count: 0,
            extents: [HighFrameExtent::empty(); MAX_HIGH_FRAME_EXTENTS],
            extent_count: 0,
            total_bytes: 0,
            used_bytes: 0,
            alloc_count: 0,
            free_count: 0,
        }
    }

    /// Registers a physical high-RAM arena `[phys_base, phys_base + byte_len)` (clamped to
    /// `4 KiB` frame boundaries and [`MAX_HIGH_RAM_BYTES`] total capacity).
    ///
    /// Never dereferences `phys_base`, making it safe for both live bare-metal DTB expansion
    /// and simulated `32 GiB` host/QEMU verification. Rejects overlapping or duplicate ranges.
    pub fn register_arena(&mut self, phys_base: u64, byte_len: u64) -> bool {
        if byte_len < HIGH_FRAME_SIZE
            || self.arena_count >= MAX_HIGH_RAM_ARENAS
            || self.total_bytes >= MAX_HIGH_RAM_BYTES
        {
            return false;
        }
        let raw_end = match phys_base.checked_add(byte_len) {
            Some(v) => v,
            None => return false,
        };
        let aligned_start = match checked_align_up_u64(phys_base, HIGH_FRAME_SIZE) {
            Some(v) => v,
            None => return false,
        };
        let aligned_end = raw_end & !HIGH_FRAME_MASK;
        if aligned_end <= aligned_start || (aligned_end - aligned_start) < HIGH_FRAME_SIZE {
            return false;
        }

        let remaining_cap = MAX_HIGH_RAM_BYTES - self.total_bytes;
        let usable_len = (aligned_end - aligned_start).min(remaining_cap) & !HIGH_FRAME_MASK;
        if usable_len < HIGH_FRAME_SIZE {
            return false;
        }
        let final_end = aligned_start + usable_len;

        let mut i = 0usize;
        while i < self.arena_count {
            let ex = self.arenas[i];
            if !(final_end <= ex.base_pa || aligned_start >= ex.end_pa()) {
                return false;
            }
            i += 1;
        }

        if !self.insert_and_coalesce_extent(aligned_start, usable_len) {
            return false;
        }

        self.arenas[self.arena_count] = HighFrameExtent {
            base_pa: aligned_start,
            byte_len: usable_len,
        };
        self.arena_count += 1;
        self.total_bytes = self.total_bytes.saturating_add(usable_len);
        true
    }

    fn contains_in_registered_arena(&self, base_pa: u64, byte_len: u64) -> bool {
        let end_pa = match base_pa.checked_add(byte_len) {
            Some(v) => v,
            None => return false,
        };
        let mut cursor = base_pa;
        while cursor < end_pa {
            let mut advanced = false;
            let mut i = 0usize;
            while i < self.arena_count {
                let a = self.arenas[i];
                if cursor >= a.base_pa && cursor < a.end_pa() {
                    cursor = a.end_pa().min(end_pa);
                    advanced = true;
                    break;
                }
                i += 1;
            }
            if !advanced {
                return false;
            }
        }
        true
    }

    fn insert_and_coalesce_extent(&mut self, base_pa: u64, byte_len: u64) -> bool {
        let end_pa = match base_pa.checked_add(byte_len) {
            Some(v) => v,
            None => return false,
        };

        // Find sorted insertion index and verify no overlap with existing free extents.
        let mut pos = 0usize;
        while pos < self.extent_count && self.extents[pos].base_pa < base_pa {
            if self.extents[pos].end_pa() > base_pa {
                return false;
            }
            pos += 1;
        }
        if pos < self.extent_count && end_pa > self.extents[pos].base_pa {
            return false;
        }

        let merge_prev = pos > 0 && self.extents[pos - 1].end_pa() == base_pa;
        let merge_next = pos < self.extent_count && end_pa == self.extents[pos].base_pa;

        match (merge_prev, merge_next) {
            (true, true) => {
                let next_len = self.extents[pos].byte_len;
                self.extents[pos - 1].byte_len = self.extents[pos - 1]
                    .byte_len
                    .saturating_add(byte_len)
                    .saturating_add(next_len);
                let mut k = pos;
                while k + 1 < self.extent_count {
                    self.extents[k] = self.extents[k + 1];
                    k += 1;
                }
                self.extents[self.extent_count - 1] = HighFrameExtent::empty();
                self.extent_count -= 1;
                true
            }
            (true, false) => {
                self.extents[pos - 1].byte_len =
                    self.extents[pos - 1].byte_len.saturating_add(byte_len);
                true
            }
            (false, true) => {
                self.extents[pos].base_pa = base_pa;
                self.extents[pos].byte_len = self.extents[pos].byte_len.saturating_add(byte_len);
                true
            }
            (false, false) => {
                if self.extent_count >= MAX_HIGH_FRAME_EXTENTS {
                    return false;
                }
                let mut k = self.extent_count;
                while k > pos {
                    self.extents[k] = self.extents[k - 1];
                    k -= 1;
                }
                self.extents[pos] = HighFrameExtent { base_pa, byte_len };
                self.extent_count += 1;
                true
            }
        }
    }

    /// Allocates `frame_count` contiguous `4 KiB` frames aligned to `align_frames`
    /// (`align_frames` must be a non-zero power of two).
    pub fn alloc_frames(&mut self, frame_count: u64, align_frames: u64) -> Option<u64> {
        if frame_count == 0 || align_frames == 0 || (align_frames & (align_frames - 1)) != 0 {
            return None;
        }
        let req_bytes = frame_count.checked_mul(HIGH_FRAME_SIZE)?;
        let align_bytes = align_frames.checked_mul(HIGH_FRAME_SIZE)?;

        let mut i = 0usize;
        while i < self.extent_count {
            let ext = self.extents[i];
            let ext_end = ext.end_pa();
            if let Some(aligned_base) = checked_align_up_u64(ext.base_pa, align_bytes) {
                if let Some(alloc_end) = aligned_base.checked_add(req_bytes) {
                    if alloc_end <= ext_end {
                        let prefix = aligned_base - ext.base_pa;
                        let suffix = ext_end - alloc_end;

                        match (prefix > 0, suffix > 0) {
                            (false, false) => {
                                let mut k = i;
                                while k + 1 < self.extent_count {
                                    self.extents[k] = self.extents[k + 1];
                                    k += 1;
                                }
                                self.extents[self.extent_count - 1] = HighFrameExtent::empty();
                                self.extent_count -= 1;
                            }
                            (true, false) => {
                                self.extents[i].byte_len = prefix;
                            }
                            (false, true) => {
                                self.extents[i].base_pa = alloc_end;
                                self.extents[i].byte_len = suffix;
                            }
                            (true, true) => {
                                if self.extent_count >= MAX_HIGH_FRAME_EXTENTS {
                                    i += 1;
                                    continue;
                                }
                                let mut k = self.extent_count;
                                while k > i + 1 {
                                    self.extents[k] = self.extents[k - 1];
                                    k -= 1;
                                }
                                self.extents[i].byte_len = prefix;
                                self.extents[i + 1] = HighFrameExtent {
                                    base_pa: alloc_end,
                                    byte_len: suffix,
                                };
                                self.extent_count += 1;
                            }
                        }

                        self.used_bytes = self.used_bytes.saturating_add(req_bytes);
                        self.alloc_count = self.alloc_count.saturating_add(1);
                        return Some(aligned_base);
                    }
                }
            }
            i += 1;
        }
        None
    }

    /// Allocates a naturally aligned `2^order` buddy block of `4 KiB` frames
    /// (`order == 0` -> `4 KiB`, `order == 9` -> `2 MiB`, `order == 18` -> `1 GiB`).
    #[allow(dead_code)]
    #[inline]
    pub fn alloc_buddy_order(&mut self, order: u32) -> Option<u64> {
        if order > MAX_BUDDY_ORDER {
            return None;
        }
        let frames = 1u64 << order;
        self.alloc_frames(frames, frames)
    }

    /// Frees `frame_count` contiguous `4 KiB` frames at `phys_base` and coalesces adjacent
    /// free extents. Rejects misaligned, out-of-bounds, or double-freed ranges.
    pub fn free_frames(&mut self, phys_base: u64, frame_count: u64) -> bool {
        if frame_count == 0 || (phys_base & HIGH_FRAME_MASK) != 0 {
            return false;
        }
        let byte_len = match frame_count.checked_mul(HIGH_FRAME_SIZE) {
            Some(v) => v,
            None => return false,
        };
        if !self.contains_in_registered_arena(phys_base, byte_len) {
            return false;
        }
        if !self.insert_and_coalesce_extent(phys_base, byte_len) {
            return false;
        }
        self.used_bytes = self.used_bytes.saturating_sub(byte_len);
        self.free_count = self.free_count.saturating_add(1);
        true
    }

    /// Frees a `2^order` buddy block previously allocated by [`Self::alloc_buddy_order`].
    #[allow(dead_code)]
    #[inline]
    pub fn free_buddy_order(&mut self, phys_base: u64, order: u32) -> bool {
        if order > MAX_BUDDY_ORDER {
            return false;
        }
        let frames = 1u64 << order;
        if (phys_base & ((frames * HIGH_FRAME_SIZE) - 1)) != 0 {
            return false;
        }
        self.free_frames(phys_base, frames)
    }

    /// Returns a snapshot of physical frame pool utilization.
    #[inline]
    pub const fn stats(&self) -> HighFramePoolStats {
        HighFramePoolStats {
            arena_count: self.arena_count,
            extent_count: self.extent_count,
            total_bytes: self.total_bytes,
            used_bytes: self.used_bytes,
            free_bytes: self.total_bytes.saturating_sub(self.used_bytes),
            alloc_count: self.alloc_count,
            free_count: self.free_count,
        }
    }
}

#[repr(C, align(16))]
struct HeapArena(UnsafeCell<[u8; HEAP_SIZE]>);

unsafe impl Sync for HeapArena {}

static HEAP_ARENA: HeapArena = HeapArena(UnsafeCell::new([0u8; HEAP_SIZE]));

struct GlobalHeapState {
    locked: AtomicBool,
    heap: UnsafeCell<Arm64Heap>,
}

unsafe impl Sync for GlobalHeapState {}

static GLOBAL_HEAP: GlobalHeapState = GlobalHeapState {
    locked: AtomicBool::new(false),
    heap: UnsafeCell::new(Arm64Heap::new()),
};

struct GlobalHighFramePoolState {
    locked: AtomicBool,
    pool: UnsafeCell<Arm64HighFramePool>,
}

unsafe impl Sync for GlobalHighFramePoolState {}

static GLOBAL_HIGH_FRAME_POOL: GlobalHighFramePoolState = GlobalHighFramePoolState {
    locked: AtomicBool::new(false),
    pool: UnsafeCell::new(Arm64HighFramePool::new()),
};

#[inline]
fn irq_save_disable() -> u64 {
    #[cfg(target_arch = "aarch64")]
    unsafe {
        let daif: u64;
        core::arch::asm!(
            "mrs {daif}, daif",
            "msr daifset, #2",
            daif = out(reg) daif,
            options(nostack)
        );
        daif
    }
    #[cfg(not(target_arch = "aarch64"))]
    {
        0
    }
}

#[inline]
fn irq_restore(daif: u64) {
    #[cfg(target_arch = "aarch64")]
    unsafe {
        core::arch::asm!(
            "msr daif, {daif}",
            daif = in(reg) daif,
            options(nostack)
        );
    }
    #[cfg(not(target_arch = "aarch64"))]
    {
        let _ = daif;
    }
}

struct HeapGuard {
    saved_daif: u64,
}

impl HeapGuard {
    fn acquire() -> Self {
        let saved_daif = irq_save_disable();
        while GLOBAL_HEAP
            .locked
            .compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            core::hint::spin_loop();
        }
        let guard = Self { saved_daif };
        // Lazily initialize Arena 0 (4 MiB .bss) on first use so callers never hit an uninit heap.
        unsafe {
            let heap = &mut *GLOBAL_HEAP.heap.get();
            if !heap.initialized {
                let base = HEAP_ARENA.0.get().cast::<u8>();
                heap.init_region(base, HEAP_SIZE);
            }
        }
        guard
    }

    #[inline]
    fn heap_mut(&mut self) -> &mut Arm64Heap {
        unsafe { &mut *GLOBAL_HEAP.heap.get() }
    }
}

impl Drop for HeapGuard {
    fn drop(&mut self) {
        GLOBAL_HEAP.locked.store(false, Ordering::Release);
        irq_restore(self.saved_daif);
    }
}

struct HighFramePoolGuard {
    saved_daif: u64,
}

impl HighFramePoolGuard {
    fn acquire() -> Self {
        let saved_daif = irq_save_disable();
        while GLOBAL_HIGH_FRAME_POOL
            .locked
            .compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            core::hint::spin_loop();
        }
        Self { saved_daif }
    }

    #[inline]
    fn pool_mut(&mut self) -> &mut Arm64HighFramePool {
        unsafe { &mut *GLOBAL_HIGH_FRAME_POOL.pool.get() }
    }
}

impl Drop for HighFramePoolGuard {
    fn drop(&mut self) {
        GLOBAL_HIGH_FRAME_POOL.locked.store(false, Ordering::Release);
        irq_restore(self.saved_daif);
    }
}

/// Global allocator handle for `#[global_allocator]` registration in `main.rs`.
pub struct LockedArm64Heap;

unsafe impl Sync for LockedArm64Heap {}

impl LockedArm64Heap {
    /// Creates a `const`-constructible handle to the global multi-arena ARM64 kernel heap.
    pub const fn new() -> Self {
        Self
    }

    /// Returns live statistics for the backing kernel heap.
    #[allow(dead_code)]
    pub fn stats(&self) -> HeapStats {
        stats()
    }

    /// Links a secondary writable contiguous RAM arena into the global kernel heap.
    ///
    /// # Safety
    /// Caller must guarantee `[base, base + size)` is valid writable memory exclusively
    /// owned by the global allocator for the remainder of kernel execution.
    #[allow(dead_code)]
    pub unsafe fn add_secondary_arena(&self, base: *mut u8, size: usize) -> bool {
        add_secondary_arena(base, size)
    }
}

unsafe impl GlobalAlloc for LockedArm64Heap {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let mut guard = HeapGuard::acquire();
        guard.heap_mut().alloc(layout)
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        let mut guard = HeapGuard::acquire();
        guard.heap_mut().dealloc(ptr, layout);
    }
}

/// Explicitly initializes Arena 0 (`4 MiB` `.bss`) of the kernel heap (idempotent).
#[allow(dead_code)]
pub fn init() {
    let _guard = HeapGuard::acquire();
}

/// Returns live utilization statistics for the global ARM64 kernel heap.
pub fn stats() -> HeapStats {
    let mut guard = HeapGuard::acquire();
    guard.heap_mut().stats()
}

/// Seamlessly links an additional contiguous writable RAM arena into the global ARM64 heap
/// (up to [`MAX_HEAP_ARENAS`] total arenas).
///
/// # Safety
/// Caller must guarantee `[base, base + size)` is valid writable memory exclusively owned
/// by the global allocator for the remainder of kernel execution.
#[allow(dead_code)]
pub unsafe fn add_secondary_arena(base: *mut u8, size: usize) -> bool {
    let mut guard = HeapGuard::acquire();
    guard.heap_mut().add_secondary_arena(base, size)
}

/// Registers a DTB-probed high-RAM physical arena `[phys_base, phys_base + byte_len)` in the
/// global [`Arm64HighFramePool`] (up to `32 GiB`) without dereferencing `phys_base`.
pub fn register_high_ram_arena(phys_base: u64, byte_len: u64) {
    let mut guard = HighFramePoolGuard::acquire();
    let _ = guard.pool_mut().register_arena(phys_base, byte_len);
}

/// Returns live physical frame pool statistics from the global [`Arm64HighFramePool`].
#[allow(dead_code)]
pub fn high_ram_pool_stats() -> HighFramePoolStats {
    let mut guard = HighFramePoolGuard::acquire();
    guard.pool_mut().stats()
}

/// Allocates `frame_count` contiguous `4 KiB` frames aligned to `align_frames` from the
/// global DTB high-RAM physical frame pool.
#[allow(dead_code)]
pub fn alloc_high_ram_frames(frame_count: u64, align_frames: u64) -> Option<u64> {
    let mut guard = HighFramePoolGuard::acquire();
    guard.pool_mut().alloc_frames(frame_count, align_frames)
}

/// Frees `frame_count` contiguous `4 KiB` frames back to the global DTB high-RAM pool.
#[allow(dead_code)]
pub fn free_high_ram_frames(phys_base: u64, frame_count: u64) -> bool {
    let mut guard = HighFramePoolGuard::acquire();
    guard.pool_mut().free_frames(phys_base, frame_count)
}

/// Runs a comprehensive self-test of alignment, splitting, coalescing, `Vec`/`String`/`BTreeMap`
/// growth, and leak-free memory reuse.
#[allow(dead_code)]
pub fn heap_selftest() -> bool {
    // Part 1: Deterministic isolated coalescing & arbitrary-alignment verification on Arm64Heap
    // (4 KiB stack scratch stays safely within the 64 KiB ARM64 kernel stack).
    #[repr(C, align(1024))]
    struct ScratchArena([u8; 4096]);
    let mut scratch = ScratchArena([0u8; 4096]);
    let mut local = Arm64Heap::new();
    unsafe {
        local.init_region(scratch.0.as_mut_ptr(), scratch.0.len());
        if local.stats().total_bytes != 4096 || local.free_block_count() != 1 {
            return false;
        }

        // Allocate three blocks A, B, C, then free A, C, then B (middle) to prove 3-way coalescing.
        let l_small = match Layout::from_size_align(512, 64) {
            Ok(l) => l,
            Err(_) => return false,
        };
        let p_a = local.alloc(l_small);
        let p_b = local.alloc(l_small);
        let p_c = local.alloc(l_small);
        if p_a.is_null() || p_b.is_null() || p_c.is_null() {
            return false;
        }
        if (p_a as usize) % 64 != 0 || (p_b as usize) % 64 != 0 || (p_c as usize) % 64 != 0 {
            return false;
        }

        // Test 1024-byte over-aligned allocation + prefix split on scratch arena.
        let l_aligned = match Layout::from_size_align(512, 1024) {
            Ok(l) => l,
            Err(_) => return false,
        };
        let p_aligned = local.alloc(l_aligned);
        if p_aligned.is_null() || (p_aligned as usize) % 1024 != 0 {
            return false;
        }
        core::ptr::write_bytes(p_aligned, 0xA5, 512);
        if *p_aligned != 0xA5 || *p_aligned.add(511) != 0xA5 {
            return false;
        }

        local.dealloc(p_a, l_small);
        local.dealloc(p_c, l_small);
        local.dealloc(p_b, l_small);
        local.dealloc(p_aligned, l_aligned);

        let st = local.stats();
        if st.used_bytes != 0
            || st.free_bytes != st.total_bytes
            || st.alloc_count != 4
            || st.free_count != 4
            || local.free_block_count() != 1
        {
            return false;
        }

        // Prove coalesced space can satisfy a single 3 KiB contiguous allocation.
        let l_big = match Layout::from_size_align(3072, 256) {
            Ok(l) => l,
            Err(_) => return false,
        };
        let p_big = local.alloc(l_big);
        if p_big.is_null() || (p_big as usize) % 256 != 0 {
            return false;
        }
        local.dealloc(p_big, l_big);
        if local.stats().used_bytes != 0 || local.free_block_count() != 1 {
            return false;
        }
    }

    // Part 2: Exercise global LockedArm64Heap directly across multi-size & aligned allocations.
    let before = stats();
    if before.total_bytes < HEAP_SIZE {
        return false;
    }

    let handle = LockedArm64Heap::new();
    let specs: [(usize, usize); 5] = [(16, 16), (96, 64), (1024, 256), (4096, 4096), (32768, 128)];
    let mut ptrs: [*mut u8; 5] = [null_mut(); 5];
    let mut layouts: [Layout; 5] = [Layout::new::<u8>(); 5];

    unsafe {
        for i in 0..specs.len() {
            let (sz, al) = specs[i];
            let layout = match Layout::from_size_align(sz, al) {
                Ok(l) => l,
                Err(_) => return false,
            };
            let p = handle.alloc(layout);
            if p.is_null() || (p as usize) % al != 0 {
                for j in 0..i {
                    handle.dealloc(ptrs[j], layouts[j]);
                }
                return false;
            }
            core::ptr::write_bytes(p, (i as u8).wrapping_add(0x31), sz);
            ptrs[i] = p;
            layouts[i] = layout;
        }

        let mid = stats();
        if mid.used_bytes <= before.used_bytes || mid.alloc_count < before.alloc_count + 5 {
            for i in 0..specs.len() {
                handle.dealloc(ptrs[i], layouts[i]);
            }
            return false;
        }

        for i in 0..specs.len() {
            let expected = (i as u8).wrapping_add(0x31);
            let sz = specs[i].0;
            if *ptrs[i] != expected || *ptrs[i].add(sz - 1) != expected {
                for j in 0..specs.len() {
                    handle.dealloc(ptrs[j], layouts[j]);
                }
                return false;
            }
        }

        // Free in interleaved order to exercise coalescing on the live heap.
        for &idx in &[0usize, 2, 4, 1, 3] {
            handle.dealloc(ptrs[idx], layouts[idx]);
        }
    }

    // Part 3: Exercise alloc collections (Vec, String, BTreeMap) growth, lookup, and full drop.
    {
        let mut nums: Vec<u64> = Vec::new();
        for i in 0..256u64 {
            nums.push(i.wrapping_mul(i));
        }
        if nums.len() != 256 || nums[255] != 65025 {
            return false;
        }

        let mut text = String::from("wmos-arm64");
        for _ in 0..32 {
            text.push_str("-heap");
        }
        if !text.starts_with("wmos-arm64-heap") || text.len() != 10 + 32 * 5 {
            return false;
        }

        let mut map: BTreeMap<String, Vec<u8>> = BTreeMap::new();
        for i in 0..16u8 {
            let mut key = String::from("k");
            key.push((b'a' + i) as char);
            let mut val = Vec::with_capacity(64);
            for b in 0..64u8 {
                val.push(i.wrapping_add(b));
            }
            map.insert(key, val);
        }
        if map.len() != 16 {
            return false;
        }
        if let Some(v) = map.get("kp") {
            if v.len() != 64 || v[0] != 15 || v[63] != 78 {
                return false;
            }
        } else {
            return false;
        }
    }

    let after = stats();
    after.total_bytes == before.total_bytes
        && after.used_bytes == before.used_bytes
        && after.free_bytes == before.free_bytes
        && (after.alloc_count - before.alloc_count) == (after.free_count - before.free_count)
}
