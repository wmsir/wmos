//! ARM64 `#![no_std]` Coalescing Free-List Kernel Heap (`4 MiB` static `.bss` arena).
//!
//! Exposes [`LockedArm64Heap`] implementing [`core::alloc::GlobalAlloc`] backed by
//! an IRQ-safe `AtomicBool` CAS spinlock and an address-ordered coalescing free-list
//! allocator ([`Arm64Heap`]) supporting arbitrary `Layout` alignments, splitting,
//! and adjacent free-block coalescing.

use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::vec::Vec;
use core::alloc::{GlobalAlloc, Layout};
use core::cell::UnsafeCell;
use core::mem::size_of;
use core::ptr::null_mut;
use core::sync::atomic::{AtomicBool, Ordering};

/// Static kernel heap arena capacity (`4 MiB` in `.bss`).
pub const HEAP_SIZE: usize = 4 * 1024 * 1024;

const MIN_ALIGN: usize = 16;
const MIN_BLOCK_SIZE: usize = 32;
const ALLOC_MAGIC: usize = 0x574D_4F53_4136_3401;
const FREED_MAGIC: usize = 0x574D_4F53_4652_4545;

/// Live kernel heap utilization statistics.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HeapStats {
    pub total_bytes: usize,
    pub used_bytes: usize,
    pub free_bytes: usize,
    pub alloc_count: u64,
    pub free_count: u64,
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

/// Address-ordered coalescing free-list allocator operating over a contiguous memory region.
pub struct Arm64Heap {
    initialized: bool,
    arena_start: usize,
    arena_end: usize,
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

impl Arm64Heap {
    /// Creates an uninitialized allocator instance.
    pub const fn new() -> Self {
        Self {
            initialized: false,
            arena_start: 0,
            arena_end: 0,
            head: null_mut(),
            total_bytes: 0,
            used_bytes: 0,
            alloc_count: 0,
            free_count: 0,
        }
    }

    /// Initializes the free list over `[base, base + size)`.
    ///
    /// # Safety
    /// Caller must guarantee `[base, base + size)` is valid writable memory exclusively
    /// owned by this allocator for the lifetime of allocations made from it.
    pub unsafe fn init_region(&mut self, base: *mut u8, size: usize) {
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
        self.arena_start = start;
        self.arena_end = end;
        self.head = node;
        self.total_bytes = usable;
        self.used_bytes = 0;
        self.alloc_count = 0;
        self.free_count = 0;
    }

    /// Allocates a block satisfying `layout`, splitting prefix/suffix free blocks when possible.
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

    /// Frees a previously allocated pointer and coalesces with adjacent free blocks.
    ///
    /// # Safety
    /// `ptr` must have been returned by [`Self::alloc`] on this heap and not yet freed.
    pub unsafe fn dealloc(&mut self, ptr: *mut u8, _layout: Layout) {
        if !self.initialized || ptr.is_null() {
            return;
        }
        let user_addr = ptr as usize;
        let hdr_size = size_of::<AllocHeader>();
        if user_addr < self.arena_start.saturating_add(hdr_size) || user_addr >= self.arena_end {
            return;
        }

        let hdr_ptr = (user_addr - hdr_size) as *mut AllocHeader;
        let hdr = *hdr_ptr;
        if hdr.magic != ALLOC_MAGIC {
            return;
        }
        if hdr.block_start < self.arena_start
            || hdr.block_size < MIN_BLOCK_SIZE
            || hdr.block_start.saturating_add(hdr.block_size) > self.arena_end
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

        // Coalesce with next neighbor if contiguous.
        if !curr.is_null() && block_addr.saturating_add((*new_node).size) == (curr as usize) {
            (*new_node).size = (*new_node).size.saturating_add((*curr).size);
            (*new_node).next = (*curr).next;
        }

        // Link and coalesce with previous neighbor if contiguous.
        if prev.is_null() {
            self.head = new_node;
        } else {
            let prev_addr = prev as usize;
            if prev_addr.saturating_add((*prev).size) == block_addr {
                (*prev).size = (*prev).size.saturating_add((*new_node).size);
                (*prev).next = (*new_node).next;
            } else {
                (*prev).next = new_node;
            }
        }
    }

    /// Returns a snapshot of allocator utilization metrics.
    pub fn stats(&self) -> HeapStats {
        HeapStats {
            total_bytes: self.total_bytes,
            used_bytes: self.used_bytes,
            free_bytes: self.total_bytes.saturating_sub(self.used_bytes),
            alloc_count: self.alloc_count,
            free_count: self.free_count,
        }
    }

    /// Counts the current number of disjoint free blocks in the free list.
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
        // Lazily initialize the 4 MiB .bss arena on first use so callers never hit an uninit heap.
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

/// Global allocator handle for `#[global_allocator]` registration in `main.rs`.
pub struct LockedArm64Heap;

unsafe impl Sync for LockedArm64Heap {}

impl LockedArm64Heap {
    /// Creates a `const`-constructible handle to the global 4 MiB ARM64 kernel heap.
    pub const fn new() -> Self {
        Self
    }

    /// Returns live statistics for the backing kernel heap.
    #[allow(dead_code)]
    pub fn stats(&self) -> HeapStats {
        stats()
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

/// Explicitly initializes the 4 MiB `.bss` kernel heap (idempotent; also auto-initialized on first use).
#[allow(dead_code)]
pub fn init() {
    let _guard = HeapGuard::acquire();
}

/// Returns live utilization statistics for the global 4 MiB ARM64 kernel heap.
pub fn stats() -> HeapStats {
    let mut guard = HeapGuard::acquire();
    guard.heap_mut().stats()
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
    if before.total_bytes != HEAP_SIZE {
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

        // Free in interleaved order to exercise coalescing on the live 4 MiB heap.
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
    after.used_bytes == before.used_bytes
        && after.free_bytes == before.free_bytes
        && (after.alloc_count - before.alloc_count) == (after.free_count - before.free_count)
}
