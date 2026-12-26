use alloc::boxed::Box;
use alloc::string::String;
use alloc::vec::Vec;
use core::alloc::{GlobalAlloc, Layout};
use core::arch::asm;
use core::cell::UnsafeCell;
use core::mem::size_of;
use core::ptr::{null_mut, write_bytes};
use core::sync::atomic::{AtomicBool, Ordering};

use crate::arch::cpu;
use crate::mem::{pmm, vmm};

/// Virtual base address of the kernel heap arena (`PML4[320]`).
pub const HEAP_START: u64 = 0xFFFF_A000_0000_0000;

/// Maximum virtual capacity of the on-demand auto-growing kernel heap (`4 GiB`).
#[allow(dead_code)]
pub const MAX_DYNAMIC_HEAP_BYTES: usize = 4 * 1024 * 1024 * 1024;

const PAGE_SIZE: usize = 4096;
const MIN_PAGES: usize = 512; // 2 MiB fast-boot minimum window
const BOOT_MAX_PAGES: usize = 16384; // 64 MiB fast-boot pre-mapped window (< 100ms on QEMU TCG)
const MAX_DYNAMIC_PAGES: usize = MAX_DYNAMIC_HEAP_BYTES / PAGE_SIZE; // 1,048,576 pages (4 GiB)
const GROW_STEP_PAGES: usize = 256; // 1 MiB minimum auto-grow increment
const PMM_RESERVE_FRAMES: usize = 2048; // 8 MiB reserved in PMM for page tables & user processes
const MIN_ALIGN: usize = 16;
const MIN_BLOCK_SIZE: usize = 32;

/// Kernel heap utilization statistics.
#[derive(Clone, Copy)]
pub struct HeapStats {
    pub total_bytes: usize,
    pub used_bytes: usize,
    pub free_bytes: usize,
    pub alloc_count: usize,
}

#[repr(C)]
struct FreeNode {
    size: usize,
    next: *mut FreeNode,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct AllocHeader {
    start: usize,
    size: usize,
}

struct HeapInner {
    head: *mut FreeNode,
    mapped_pages: usize,
    total_bytes: usize,
    used_bytes: usize,
    alloc_count: usize,
    #[allow(dead_code)]
    grow_events: usize,
}

struct LockedHeap {
    locked: AtomicBool,
    inner: UnsafeCell<HeapInner>,
}

unsafe impl Sync for LockedHeap {}

struct IrqGuard<'a> {
    lock: &'a LockedHeap,
    saved_if: bool,
}

impl<'a> IrqGuard<'a> {
    fn acquire(lock: &'a LockedHeap) -> Self {
        let rflags: u64;
        unsafe {
            asm!("pushfq", "pop {}", out(reg) rflags, options(nomem, preserves_flags));
        }
        let saved_if = (rflags & 0x200) != 0;
        cpu::cli();
        while lock
            .locked
            .compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            core::hint::spin_loop();
        }
        Self { lock, saved_if }
    }

    #[inline]
    fn inner_mut(&mut self) -> &mut HeapInner {
        unsafe { &mut *self.lock.inner.get() }
    }
}

impl Drop for IrqGuard<'_> {
    fn drop(&mut self) {
        self.lock.locked.store(false, Ordering::Release);
        if self.saved_if {
            cpu::sti();
        }
    }
}

#[inline]
const fn align_up(val: usize, align: usize) -> usize {
    (val + align - 1) & !(align - 1)
}

struct KernelAllocator;

#[global_allocator]
static ALLOCATOR: KernelAllocator = KernelAllocator;

static HEAP: LockedHeap = LockedHeap {
    locked: AtomicBool::new(false),
    inner: UnsafeCell::new(HeapInner {
        head: null_mut(),
        mapped_pages: 0,
        total_bytes: 0,
        used_bytes: 0,
        alloc_count: 0,
        grow_events: 0,
    }),
};

unsafe fn try_alloc_from_freelist(
    inner: &mut HeapInner,
    header_size: usize,
    user_align: usize,
    user_size: usize,
) -> *mut u8 {
    let mut prev: *mut FreeNode = null_mut();
    let mut curr = inner.head;
    let mut best_prev: *mut FreeNode = null_mut();
    let mut best_curr: *mut FreeNode = null_mut();
    let mut best_size: usize = usize::MAX;
    let mut best_user_addr: usize = 0;
    let mut best_needed_end: usize = 0;

    while !curr.is_null() {
        let block_start = curr as usize;
        let block_size = unsafe { (*curr).size };
        let block_end = block_start.saturating_add(block_size);
        let next_node = unsafe { (*curr).next };

        let user_addr = align_up(block_start.saturating_add(header_size), user_align);
        let needed_end = align_up(user_addr.saturating_add(user_size), MIN_ALIGN)
            .max(block_start.saturating_add(MIN_BLOCK_SIZE));

        if needed_end <= block_end && block_size < best_size {
            best_prev = prev;
            best_curr = curr;
            best_size = block_size;
            best_user_addr = user_addr;
            best_needed_end = needed_end;
            if block_end - needed_end < size_of::<FreeNode>() {
                break;
            }
        }

        prev = curr;
        curr = next_node;
    }

    if best_curr.is_null() {
        return null_mut();
    }

    let block_start = best_curr as usize;
    let block_size = best_size;
    let block_end = block_start.saturating_add(block_size);
    let next_node = unsafe { (*best_curr).next };
    let remaining = block_end - best_needed_end;
    let alloc_size = if remaining >= size_of::<FreeNode>() {
        let rem_node = best_needed_end as *mut FreeNode;
        unsafe {
            (*rem_node).size = remaining;
            (*rem_node).next = next_node;
        }
        if best_prev.is_null() {
            inner.head = rem_node;
        } else {
            unsafe {
                (*best_prev).next = rem_node;
            }
        }
        best_needed_end - block_start
    } else {
        if best_prev.is_null() {
            inner.head = next_node;
        } else {
            unsafe {
                (*best_prev).next = next_node;
            }
        }
        block_size
    };

    let header_ptr = (best_user_addr - header_size) as *mut AllocHeader;
    unsafe {
        (*header_ptr).start = block_start;
        (*header_ptr).size = alloc_size;
    }

    inner.used_bytes += alloc_size;
    inner.alloc_count += 1;
    best_user_addr as *mut u8
}

/// Appends newly mapped physical frames at the current heap ceiling in `1 MiB` (`256`-page)
/// increments up to [`MAX_DYNAMIC_HEAP_BYTES`] (`4 GiB`), keeping at least [`PMM_RESERVE_FRAMES`]
/// (`8 MiB`) free in PMM and coalescing directly into the sorted free list tail.
unsafe fn grow_heap_locked(
    inner: &mut HeapInner,
    header_size: usize,
    user_align: usize,
    user_size: usize,
) -> bool {
    if inner.mapped_pages >= MAX_DYNAMIC_PAGES {
        return false;
    }

    let current_end = (HEAP_START as usize).saturating_add(inner.total_bytes);
    let mut tail_node: *mut FreeNode = null_mut();
    let mut scan = inner.head;
    while !scan.is_null() {
        tail_node = scan;
        scan = unsafe { (*scan).next };
    }

    let candidate_start = if !tail_node.is_null()
        && (tail_node as usize).saturating_add(unsafe { (*tail_node).size }) == current_end
    {
        tail_node as usize
    } else {
        current_end
    };

    let user_addr = align_up(candidate_start.saturating_add(header_size), user_align);
    let needed_end = align_up(user_addr.saturating_add(user_size), MIN_ALIGN)
        .max(candidate_start.saturating_add(MIN_BLOCK_SIZE));
    let min_grow_bytes = needed_end.saturating_sub(current_end).max(PAGE_SIZE);
    let min_pages = align_up(min_grow_bytes, PAGE_SIZE) / PAGE_SIZE;
    let step_pages = align_up(min_pages, GROW_STEP_PAGES);

    let remaining_arena = MAX_DYNAMIC_PAGES.saturating_sub(inner.mapped_pages);
    let avail_pmm = pmm::stats().free_frames.saturating_sub(PMM_RESERVE_FRAMES);
    if remaining_arena < min_pages || avail_pmm < min_pages {
        return false;
    }

    let target_pages = step_pages.min(remaining_arena).min(avail_pmm);
    let mut mapped_now = 0usize;

    for i in 0..target_pages {
        if pmm::stats().free_frames <= PMM_RESERVE_FRAMES {
            break;
        }
        let Some(phys) = pmm::alloc_frame() else {
            break;
        };
        let virt = HEAP_START + ((inner.mapped_pages + i) as u64) * (PAGE_SIZE as u64);
        if vmm::map_page(virt, phys, vmm::PRESENT | vmm::WRITABLE).is_err() {
            pmm::free_frame(phys);
            break;
        }
        mapped_now += 1;
    }

    if mapped_now == 0 {
        return false;
    }

    let added_bytes = mapped_now * PAGE_SIZE;
    inner.mapped_pages += mapped_now;
    inner.total_bytes += added_bytes;
    inner.grow_events += 1;

    if !tail_node.is_null() {
        let tail_end = (tail_node as usize).saturating_add(unsafe { (*tail_node).size });
        if tail_end == current_end {
            unsafe {
                (*tail_node).size += added_bytes;
            }
        } else {
            let new_node = current_end as *mut FreeNode;
            unsafe {
                (*new_node).size = added_bytes;
                (*new_node).next = null_mut();
                (*tail_node).next = new_node;
            }
        }
    } else {
        let new_node = current_end as *mut FreeNode;
        unsafe {
            (*new_node).size = added_bytes;
            (*new_node).next = null_mut();
        }
        inner.head = new_node;
    }

    mapped_now >= min_pages
}

unsafe impl GlobalAlloc for KernelAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let mut guard = IrqGuard::acquire(&HEAP);
        let inner = guard.inner_mut();

        let header_size = size_of::<AllocHeader>();
        let user_align = layout.align().max(8);
        let user_size = layout.size().max(1);

        let ptr = unsafe { try_alloc_from_freelist(inner, header_size, user_align, user_size) };
        if !ptr.is_null() {
            return ptr;
        }

        if unsafe { grow_heap_locked(inner, header_size, user_align, user_size) } {
            return unsafe { try_alloc_from_freelist(inner, header_size, user_align, user_size) };
        }

        null_mut()
    }

    unsafe fn dealloc(&self, ptr: *mut u8, _layout: Layout) {
        if ptr.is_null() {
            return;
        }

        let header_ptr = (ptr as usize - size_of::<AllocHeader>()) as *const AllocHeader;
        let header = unsafe { *header_ptr };
        let block_start = header.start;
        let block_size = header.size;

        let mut guard = IrqGuard::acquire(&HEAP);
        let inner = guard.inner_mut();

        inner.used_bytes = inner.used_bytes.saturating_sub(block_size);
        inner.alloc_count = inner.alloc_count.saturating_sub(1);

        let mut prev: *mut FreeNode = null_mut();
        let mut curr = inner.head;
        while !curr.is_null() && (curr as usize) < block_start {
            prev = curr;
            curr = unsafe { (*curr).next };
        }

        let (merged_size, merged_next) = if !curr.is_null()
            && block_start.saturating_add(block_size) == curr as usize
        {
            unsafe { (block_size + (*curr).size, (*curr).next) }
        } else {
            (block_size, curr)
        };

        let new_node = block_start as *mut FreeNode;
        unsafe {
            (*new_node).size = merged_size;
            (*new_node).next = merged_next;
        }

        if !prev.is_null() {
            let prev_end = (prev as usize).saturating_add(unsafe { (*prev).size });
            if prev_end == block_start {
                unsafe {
                    (*prev).size += merged_size;
                    (*prev).next = merged_next;
                }
            } else {
                unsafe {
                    (*prev).next = new_node;
                }
            }
        } else {
            inner.head = new_node;
        }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        let ptr = unsafe { self.alloc(layout) };
        if !ptr.is_null() {
            unsafe {
                write_bytes(ptr, 0, layout.size());
            }
        }
        ptr
    }
}

/// Pre-maps a fast boot window (`2 MiB..64 MiB`) at [`HEAP_START`] and enables on-demand growth up to `4 GiB`.
pub fn init() -> usize {
    let free_frames = pmm::stats().free_frames;
    let safe_avail = if free_frames > MIN_PAGES + PMM_RESERVE_FRAMES {
        free_frames - PMM_RESERVE_FRAMES
    } else {
        free_frames
    };
    let cap_pages = ((free_frames * 45) / 100)
        .max(MIN_PAGES)
        .min(BOOT_MAX_PAGES);
    let target_pages = cap_pages.min(safe_avail);

    let mut mapped_pages = 0usize;
    for i in 0..target_pages {
        let Some(phys) = pmm::alloc_frame() else {
            break;
        };
        let virt = HEAP_START + (i as u64) * (PAGE_SIZE as u64);
        if vmm::map_page(virt, phys, vmm::PRESENT | vmm::WRITABLE).is_err() {
            pmm::free_frame(phys);
            break;
        }
        mapped_pages += 1;
    }

    let total_bytes = mapped_pages * PAGE_SIZE;

    let mut guard = IrqGuard::acquire(&HEAP);
    let inner = guard.inner_mut();
    inner.mapped_pages = mapped_pages;
    inner.total_bytes = total_bytes;
    inner.used_bytes = 0;
    inner.alloc_count = 0;
    inner.grow_events = 0;

    if total_bytes >= size_of::<FreeNode>() {
        let head = HEAP_START as *mut FreeNode;
        unsafe {
            (*head).size = total_bytes;
            (*head).next = null_mut();
        }
        inner.head = head;
    } else {
        inner.head = null_mut();
    }

    total_bytes
}

/// Returns current heap allocation and capacity statistics.
pub fn stats() -> HeapStats {
    let mut guard = IrqGuard::acquire(&HEAP);
    let inner = guard.inner_mut();
    HeapStats {
        total_bytes: inner.total_bytes,
        used_bytes: inner.used_bytes,
        free_bytes: inner.total_bytes.saturating_sub(inner.used_bytes),
        alloc_count: inner.alloc_count,
    }
}

/// Returns the maximum virtual arena capacity (`4 GiB`) of the dynamic kernel heap.
#[allow(dead_code)]
#[inline]
pub const fn max_dynamic_bytes() -> usize {
    MAX_DYNAMIC_HEAP_BYTES
}

/// Returns the number of on-demand heap expansion events triggered since boot.
#[allow(dead_code)]
pub fn grow_count() -> usize {
    let mut guard = IrqGuard::acquire(&HEAP);
    guard.inner_mut().grow_events
}

/// Exercises `Box`, `Vec`, and `String` allocations and verifies coalescing deallocation.
pub fn self_test() -> bool {
    let baseline = stats();

    {
        let boxed = Box::new(0x1234_5678_9ABC_DEF0u64);
        if *boxed != 0x1234_5678_9ABC_DEF0u64 {
            return false;
        }

        let mut vec = Vec::new();
        for i in 0u32..64 {
            vec.push(i * 3 + 1);
        }
        if vec.len() != 64 || vec[0] != 1 || vec[63] != 190 {
            return false;
        }

        let mut text = String::from("wmos-");
        text.push_str("v2.0.0-heap");
        if text != "wmos-v2.0.0-heap" {
            return false;
        }
    }

    let after = stats();
    after.used_bytes == baseline.used_bytes && after.alloc_count == baseline.alloc_count
}
