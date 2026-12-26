use alloc::boxed::Box;
use alloc::vec;
use alloc::vec::Vec;
use core::arch::asm;
use core::cell::UnsafeCell;
use core::ptr::{null_mut, read_volatile, write_bytes, write_volatile};
use core::sync::atomic::{AtomicBool, AtomicPtr, AtomicU16, AtomicUsize, Ordering};

use limine::memory_map::EntryType;
use limine::response::MemoryMapResponse;

use crate::arch::cpu;
use crate::mem::{heap, vmm};

const PAGE_SIZE: u64 = 4096;
const BITMAP_WORDS: usize = 16384;
const FRAMES_PER_ZONE: usize = BITMAP_WORDS * 64; // 1,048,576 frames = 4 GiB per zone
const ZONE_SPAN_BYTES: u64 = (FRAMES_PER_ZONE as u64) * PAGE_SIZE; // 4 GiB
const MIN_USABLE_PHYS: u64 = 0x10_0000; // 1 MiB

/// Maximum physical RAM supported by the 64-zone physical memory manager (`256 GiB`).
#[allow(dead_code)]
pub const MAX_PHYS_256G: u64 = 256 * 1024 * 1024 * 1024;
/// Total number of `4 GiB` physical memory zones (`0..64` => `0..256 GiB`).
#[allow(dead_code)]
pub const MAX_ZONES: usize = 64;
/// Maximum buddy block order (`order 9` = `512` x 4 KiB frames = `2 MiB`).
#[allow(dead_code)]
pub const MAX_BUDDY_ORDER: u8 = 9;
/// Byte size of an `order 9` (`2 MiB`) huge physical block.
#[allow(dead_code)]
pub const HUGE_2M_BYTES: u64 = 2 * 1024 * 1024;

const FULL_META_BITMAP_BYTES: usize = BITMAP_WORDS * 8; // 128 KiB (32 frames)
const FULL_META_REFCNT_BYTES: usize = FRAMES_PER_ZONE * 2; // 2 MiB (512 frames)
const FULL_META_FRAMES: usize = (FULL_META_BITMAP_BYTES + FULL_META_REFCNT_BYTES) / 4096; // 544 frames
const FULL_ZONE_THRESHOLD_FRAMES: usize = 1024; // 4 MiB threshold for full 4 GiB zone slab
const MAX_STAGED_HIGH_SEGMENTS: usize = 256;

/// Physical memory allocator frame statistics.
#[derive(Clone, Copy)]
pub struct PmmStats {
    pub total_frames: usize,
    pub used_frames: usize,
    pub free_frames: usize,
}

#[derive(Clone, Copy)]
struct StagedHighSegment {
    start: u64,
    end: u64,
}

impl StagedHighSegment {
    const EMPTY: Self = Self { start: 0, end: 0 };
}

struct ZoneRefMeta {
    refcnt_ptr: AtomicPtr<AtomicU16>,
    base_rel_frame: AtomicUsize,
    frame_cap: AtomicUsize,
}

impl ZoneRefMeta {
    const fn new() -> Self {
        Self {
            refcnt_ptr: AtomicPtr::new(null_mut()),
            base_rel_frame: AtomicUsize::new(0),
            frame_cap: AtomicUsize::new(0),
        }
    }

    fn reset(&self) {
        self.refcnt_ptr.store(null_mut(), Ordering::Release);
        self.base_rel_frame.store(0, Ordering::Relaxed);
        self.frame_cap.store(0, Ordering::Relaxed);
    }

    fn publish(&self, ptr: *mut AtomicU16, base_rel: usize, cap: usize) {
        self.base_rel_frame.store(base_rel, Ordering::Relaxed);
        self.frame_cap.store(cap, Ordering::Relaxed);
        self.refcnt_ptr.store(ptr, Ordering::Release);
    }
}

#[derive(Clone, Copy)]
struct HighZone {
    active: bool,
    zone_base_phys: u64,
    base_rel_frame: usize,
    bitmap_words: usize,
    bitmap_ptr: *mut u64,
    refcnt_ptr: *mut AtomicU16,
    #[allow(dead_code)]
    total_frames: usize,
    free_frames: usize,
    next_hint: usize,
}

impl HighZone {
    const EMPTY: Self = Self {
        active: false,
        zone_base_phys: 0,
        base_rel_frame: 0,
        bitmap_words: 0,
        bitmap_ptr: null_mut(),
        refcnt_ptr: null_mut(),
        total_frames: 0,
        free_frames: 0,
        next_hint: 0,
    };

    #[inline]
    fn frame_cap(&self) -> usize {
        self.bitmap_words * 64
    }

    #[inline]
    unsafe fn bitmap_slice_mut(&mut self) -> &mut [u64] {
        unsafe { core::slice::from_raw_parts_mut(self.bitmap_ptr, self.bitmap_words) }
    }

    #[inline]
    unsafe fn refcnt_slot(&self, local_idx: usize) -> &AtomicU16 {
        unsafe { &*self.refcnt_ptr.add(local_idx) }
    }
}

/// Multi-zone physical frame & buddy manager covering Zones `1..=63` (`4 GiB..256 GiB`).
/// Also instantiated in isolation by [`mem_256g_v81_selftest`] to validate `64 GiB` and `256 GiB` zones.
struct HighZoneAllocator {
    zones: [HighZone; MAX_ZONES],
    active_high_zones: usize,
    max_active_zone: usize,
    rr_cursor: usize,
}

impl HighZoneAllocator {
    const fn new() -> Self {
        Self {
            zones: [HighZone::EMPTY; MAX_ZONES],
            active_high_zones: 0,
            max_active_zone: 0,
            rr_cursor: 1,
        }
    }

    fn reset(&mut self) {
        self.zones = [HighZone::EMPTY; MAX_ZONES];
        self.active_high_zones = 0;
        self.max_active_zone = 0;
        self.rr_cursor = 1;
    }

    /// Initializes zone `zone_idx` (`1..64`) using caller-supplied metadata memory `[meta_virt, meta_virt + meta_bytes)`
    /// and releases `[usable_start_phys, usable_end_phys)` minus `[meta_phys_start, meta_phys_end)`.
    unsafe fn init_zone_with_backing(
        &mut self,
        zone_idx: usize,
        base_rel_frame: usize,
        bitmap_words: usize,
        bitmap_ptr: *mut u64,
        refcnt_ptr: *mut AtomicU16,
        segments: &[StagedHighSegment],
        meta_phys_start: u64,
        meta_phys_end: u64,
    ) -> (usize, usize) {
        if zone_idx == 0 || zone_idx >= MAX_ZONES || bitmap_words == 0 {
            return (0, 0);
        }
        let zone_base_phys = (zone_idx as u64) * ZONE_SPAN_BYTES;
        let zone_end_phys = zone_base_phys + ZONE_SPAN_BYTES;
        let frame_cap = bitmap_words * 64;

        unsafe {
            write_bytes(bitmap_ptr as *mut u8, 0xFF, bitmap_words * 8);
            write_bytes(refcnt_ptr as *mut u8, 0x00, frame_cap * 2);
        }

        let mut zone = HighZone {
            active: true,
            zone_base_phys,
            base_rel_frame,
            bitmap_words,
            bitmap_ptr,
            refcnt_ptr,
            total_frames: 0,
            free_frames: 0,
            next_hint: 0,
        };

        let mut usable_total = 0usize;
        let mut released_free = 0usize;

        for seg in segments {
            let s = seg.start.max(zone_base_phys);
            let e = seg.end.min(zone_end_phys);
            if e <= s {
                continue;
            }
            let mut addr = s;
            while addr < e {
                let rel_frame = ((addr - zone_base_phys) / PAGE_SIZE) as usize;
                if rel_frame >= base_rel_frame && rel_frame < base_rel_frame + frame_cap {
                    let local_idx = rel_frame - base_rel_frame;
                    usable_total += 1;
                    if addr >= meta_phys_start && addr < meta_phys_end {
                        unsafe {
                            zone.refcnt_slot(local_idx).store(1, Ordering::Relaxed);
                        }
                    } else {
                        let word = local_idx / 64;
                        let bit = local_idx % 64;
                        let bslice = unsafe { zone.bitmap_slice_mut() };
                        if (bslice[word] & (1u64 << bit)) != 0 {
                            bslice[word] &= !(1u64 << bit);
                            released_free += 1;
                        }
                    }
                }
                addr += PAGE_SIZE;
            }
        }

        zone.total_frames = usable_total;
        zone.free_frames = released_free;
        self.zones[zone_idx] = zone;
        if usable_total > 0 {
            self.active_high_zones += 1;
            if zone_idx > self.max_active_zone {
                self.max_active_zone = zone_idx;
            }
        }
        (usable_total, released_free)
    }

    fn alloc_order0_round_robin(&mut self) -> Option<u64> {
        if self.active_high_zones == 0 || self.max_active_zone == 0 {
            return None;
        }
        let span = self.max_active_zone;
        let start = if self.rr_cursor >= 1 && self.rr_cursor <= span {
            self.rr_cursor
        } else {
            1
        };

        for step in 0..span {
            let z = ((start - 1 + step) % span) + 1;
            let zone = &mut self.zones[z];
            if !zone.active || zone.free_frames == 0 {
                continue;
            }
            if let Some(local_idx) = unsafe {
                alloc_order0_from_bitmap(
                    zone.bitmap_ptr,
                    zone.bitmap_words,
                    &mut zone.next_hint,
                    0,
                )
            } {
                zone.free_frames -= 1;
                unsafe {
                    zone.refcnt_slot(local_idx).store(1, Ordering::Release);
                }
                self.rr_cursor = (z % span) + 1;
                let rel_frame = zone.base_rel_frame + local_idx;
                return Some(zone.zone_base_phys + (rel_frame as u64) * PAGE_SIZE);
            }
        }
        None
    }

    fn alloc_buddy(&mut self, order: u8) -> Option<u64> {
        if order > MAX_BUDDY_ORDER || self.active_high_zones == 0 {
            return None;
        }
        let frames = 1usize << (order as usize);
        for z in (1..=self.max_active_zone).rev() {
            let zone = &mut self.zones[z];
            if !zone.active || zone.free_frames < frames {
                continue;
            }
            if let Some(local_start) = unsafe {
                alloc_buddy_from_bitmap(
                    zone.bitmap_ptr,
                    zone.bitmap_words,
                    zone.base_rel_frame,
                    order,
                    0,
                )
            } {
                zone.free_frames -= frames;
                for i in 0..frames {
                    unsafe {
                        zone.refcnt_slot(local_start + i).store(1, Ordering::Release);
                    }
                }
                let rel_frame = zone.base_rel_frame + local_start;
                return Some(zone.zone_base_phys + (rel_frame as u64) * PAGE_SIZE);
            }
        }
        None
    }

    #[allow(dead_code)]
    fn zone_slot(&self, phys: u64) -> Option<(usize, usize, &AtomicU16)> {
        if (phys & (PAGE_SIZE - 1)) != 0 || phys < ZONE_SPAN_BYTES || phys >= MAX_PHYS_256G {
            return None;
        }
        let global_frame = (phys / PAGE_SIZE) as usize;
        let z = global_frame / FRAMES_PER_ZONE;
        let rel = global_frame % FRAMES_PER_ZONE;
        let zone = &self.zones[z];
        if !zone.active || rel < zone.base_rel_frame || rel >= zone.base_rel_frame + zone.frame_cap()
        {
            return None;
        }
        let local = rel - zone.base_rel_frame;
        Some((z, local, unsafe { zone.refcnt_slot(local) }))
    }

    fn release_local_frame(&mut self, z: usize, local_idx: usize) -> bool {
        let zone = &mut self.zones[z];
        if !zone.active || local_idx >= zone.frame_cap() {
            return false;
        }
        let word = local_idx / 64;
        let bit = local_idx % 64;
        let bslice = unsafe { zone.bitmap_slice_mut() };
        if (bslice[word] & (1u64 << bit)) != 0 {
            bslice[word] &= !(1u64 << bit);
            zone.free_frames += 1;
            if word < zone.next_hint {
                zone.next_hint = word;
            }
            return true;
        }
        false
    }

    #[allow(dead_code)]
    #[inline]
    fn total_free_frames(&self) -> usize {
        let mut sum = 0usize;
        for z in 1..=self.max_active_zone {
            if self.zones[z].active {
                sum += self.zones[z].free_frames;
            }
        }
        sum
    }

    #[allow(dead_code)]
    fn ref_count_isolated(&self, phys: u64) -> u16 {
        self.zone_slot(phys)
            .map(|(_, _, s)| s.load(Ordering::Acquire))
            .unwrap_or(0)
    }

    #[allow(dead_code)]
    fn retain_isolated(&self, phys: u64) -> u16 {
        let Some((_, _, slot)) = self.zone_slot(phys) else {
            return 0;
        };
        atomic_inc_nonzero(slot)
    }

    #[allow(dead_code)]
    fn free_isolated(&mut self, phys: u64) -> u16 {
        let Some((z, local, slot)) = self.zone_slot(phys) else {
            return 0;
        };
        let next = atomic_dec_nonzero(slot);
        if next == 0 {
            let _ = self.release_local_frame(z, local);
        }
        next
    }

    #[allow(dead_code)]
    fn free_buddy_isolated(&mut self, phys: u64, order: u8) {
        if order > MAX_BUDDY_ORDER {
            return;
        }
        let count = 1u64 << order;
        for i in 0..count {
            let _ = self.free_isolated(phys + i * PAGE_SIZE);
        }
    }
}

struct PmmInner {
    bitmap: [u64; BITMAP_WORDS],
    zone0_total_frames: usize,
    zone0_free_frames: usize,
    total_frames: usize,
    free_frames: usize,
    next_hint: usize,
    staged_high: [StagedHighSegment; MAX_STAGED_HIGH_SEGMENTS],
    staged_high_len: usize,
    staged_high_non_usable_frames: usize,
    high_activated: bool,
    high: HighZoneAllocator,
}

struct PmmLock {
    locked: AtomicBool,
    inner: UnsafeCell<PmmInner>,
}

unsafe impl Sync for PmmLock {}

const ZERO_REF: AtomicU16 = AtomicU16::new(0);
static FRAME_REFCNT: [AtomicU16; FRAMES_PER_ZONE] = [ZERO_REF; FRAMES_PER_ZONE];

const EMPTY_ZONE_META: ZoneRefMeta = ZoneRefMeta::new();
static ZONE_REFCNT_META: [ZoneRefMeta; MAX_ZONES] = [EMPTY_ZONE_META; MAX_ZONES];

static PMM: PmmLock = PmmLock {
    locked: AtomicBool::new(false),
    inner: UnsafeCell::new(PmmInner {
        bitmap: [u64::MAX; BITMAP_WORDS],
        zone0_total_frames: 0,
        zone0_free_frames: 0,
        total_frames: 0,
        free_frames: 0,
        next_hint: 0,
        staged_high: [StagedHighSegment::EMPTY; MAX_STAGED_HIGH_SEGMENTS],
        staged_high_len: 0,
        staged_high_non_usable_frames: 0,
        high_activated: false,
        high: HighZoneAllocator::new(),
    }),
};

struct IrqGuard<'a> {
    lock: &'a PmmLock,
    saved_if: bool,
}

impl<'a> IrqGuard<'a> {
    fn acquire(lock: &'a PmmLock) -> Self {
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
    fn inner_mut(&mut self) -> &mut PmmInner {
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
const fn align_up(addr: u64, align: u64) -> u64 {
    (addr + align - 1) & !(align - 1)
}

#[inline]
const fn align_down(addr: u64, align: u64) -> u64 {
    addr & !(align - 1)
}

#[inline]
fn atomic_inc_nonzero(slot: &AtomicU16) -> u16 {
    let mut cur = slot.load(Ordering::Acquire);
    loop {
        if cur == 0 {
            return 0;
        }
        if cur == u16::MAX {
            return u16::MAX;
        }
        let next = cur + 1;
        match slot.compare_exchange_weak(cur, next, Ordering::AcqRel, Ordering::Acquire) {
            Ok(_) => return next,
            Err(actual) => cur = actual,
        }
    }
}

#[inline]
fn atomic_dec_nonzero(slot: &AtomicU16) -> u16 {
    let mut cur = slot.load(Ordering::Acquire);
    loop {
        if cur == 0 {
            return 0;
        }
        let next = cur - 1;
        match slot.compare_exchange_weak(cur, next, Ordering::AcqRel, Ordering::Acquire) {
            Ok(_) => return next,
            Err(actual) => cur = actual,
        }
    }
}

#[inline]
fn global_ref_slot(phys: u64) -> Option<(usize, usize, &'static AtomicU16)> {
    if (phys & (PAGE_SIZE - 1)) != 0 || phys < MIN_USABLE_PHYS || phys >= MAX_PHYS_256G {
        return None;
    }
    let global_frame = (phys / PAGE_SIZE) as usize;
    let zone_idx = global_frame / FRAMES_PER_ZONE;
    let rel_frame = global_frame % FRAMES_PER_ZONE;

    if zone_idx == 0 {
        return Some((0, rel_frame, &FRAME_REFCNT[rel_frame]));
    }

    let meta = &ZONE_REFCNT_META[zone_idx];
    let ptr = meta.refcnt_ptr.load(Ordering::Acquire);
    if ptr.is_null() {
        return None;
    }
    let base = meta.base_rel_frame.load(Ordering::Relaxed);
    let cap = meta.frame_cap.load(Ordering::Relaxed);
    if rel_frame < base || rel_frame >= base + cap {
        return None;
    }
    let local_idx = rel_frame - base;
    let slot = unsafe { &*ptr.add(local_idx) };
    Some((zone_idx, local_idx, slot))
}

unsafe fn alloc_order0_from_bitmap(
    bitmap_ptr: *mut u64,
    bitmap_words: usize,
    next_hint: &mut usize,
    min_word: usize,
) -> Option<usize> {
    if bitmap_words <= min_word {
        return None;
    }
    let bslice = unsafe { core::slice::from_raw_parts_mut(bitmap_ptr, bitmap_words) };
    let span = bitmap_words - min_word;
    let start = (*next_hint).max(min_word);
    for offset in 0..span {
        let word_idx = min_word + ((start - min_word + offset) % span);
        let word = bslice[word_idx];
        if word != u64::MAX {
            let free_bit = (!word).trailing_zeros() as usize;
            bslice[word_idx] = word | (1u64 << free_bit);
            *next_hint = word_idx;
            return Some(word_idx * 64 + free_bit);
        }
    }
    None
}

/// Allocates an Order-`0..=9` (`1..=512` frames) naturally aligned buddy block from a zone bitmap.
/// Higher orders scan from the top of the zone downward so Order-0 churn never shatters 2 MiB blocks.
unsafe fn alloc_buddy_from_bitmap(
    bitmap_ptr: *mut u64,
    bitmap_words: usize,
    base_rel_frame: usize,
    order: u8,
    min_local_frame: usize,
) -> Option<usize> {
    if order > MAX_BUDDY_ORDER || bitmap_words == 0 {
        return None;
    }
    if order == 0 {
        let min_word = min_local_frame / 64;
        let mut hint = min_word;
        return unsafe { alloc_order0_from_bitmap(bitmap_ptr, bitmap_words, &mut hint, min_word) };
    }

    let bslice = unsafe { core::slice::from_raw_parts_mut(bitmap_ptr, bitmap_words) };
    let frames = 1usize << (order as usize);

    if frames >= 64 {
        let words_needed = frames / 64; // 1, 2, 4, or 8 u64 words
        let base_word = base_rel_frame / 64;
        let min_word = (min_local_frame + 63) / 64;
        if bitmap_words < words_needed {
            return None;
        }
        let mut word_start = bitmap_words - words_needed;
        let rem = (base_word + word_start) % words_needed;
        if word_start < rem {
            return None;
        }
        word_start -= rem;

        loop {
            if word_start < min_word {
                break;
            }
            let mut acc = 0u64;
            for w in 0..words_needed {
                acc |= bslice[word_start + w];
            }
            if acc == 0 {
                for w in 0..words_needed {
                    bslice[word_start + w] = u64::MAX;
                }
                return Some(word_start * 64);
            }
            if word_start < words_needed {
                break;
            }
            word_start -= words_needed;
        }
        None
    } else {
        // order 1..=5 => 2, 4, 8, 16, or 32 frames within a single u64 word
        let mask = (1u64 << frames) - 1;
        let min_word = min_local_frame / 64;
        let mut word_idx = bitmap_words;
        while word_idx > min_word {
            word_idx -= 1;
            let word = bslice[word_idx];
            if word == u64::MAX {
                continue;
            }
            let mut bit = 64usize;
            while bit >= frames {
                bit -= frames;
                let local_frame = word_idx * 64 + bit;
                if local_frame < min_local_frame {
                    continue;
                }
                let shifted = mask << bit;
                if (word & shifted) == 0 {
                    bslice[word_idx] = word | shifted;
                    return Some(local_frame);
                }
            }
        }
        None
    }
}

fn release_zone0_frame_locked(inner: &mut PmmInner, frame: usize) {
    let word_idx = frame / 64;
    let bit = frame % 64;
    if (inner.bitmap[word_idx] & (1u64 << bit)) != 0 {
        inner.bitmap[word_idx] &= !(1u64 << bit);
        inner.zone0_free_frames += 1;
        inner.free_frames += 1;
        if word_idx < inner.next_hint {
            inner.next_hint = word_idx;
        }
    }
}

fn release_any_frame_locked(inner: &mut PmmInner, zone_idx: usize, local_idx: usize) {
    if zone_idx == 0 {
        release_zone0_frame_locked(inner, local_idx);
    } else if inner.high.release_local_frame(zone_idx, local_idx) {
        inner.free_frames += 1;
    }
}

fn push_staged_high_segment(inner: &mut PmmInner, start: u64, end: u64) {
    if end <= start {
        return;
    }
    if inner.staged_high_len > 0 {
        let last = &mut inner.staged_high[inner.staged_high_len - 1];
        if last.end == start {
            last.end = end;
            return;
        }
    }
    if inner.staged_high_len < MAX_STAGED_HIGH_SEGMENTS {
        inner.staged_high[inner.staged_high_len] = StagedHighSegment { start, end };
        inner.staged_high_len += 1;
    }
}

/// Initializes Zone 0 (`0..4 GiB`) from Limine's memory map and stages usable `4..256 GiB` segments
/// for automatic online activation once [`vmm::init`] establishes `HHDM_OFFSET`.
pub fn init(memmap: &MemoryMapResponse) {
    for z in 1..MAX_ZONES {
        ZONE_REFCNT_META[z].reset();
    }

    let mut guard = IrqGuard::acquire(&PMM);
    let inner = guard.inner_mut();

    inner.bitmap.fill(u64::MAX);
    inner.zone0_total_frames = 0;
    inner.zone0_free_frames = 0;
    inner.total_frames = 0;
    inner.free_frames = 0;
    inner.next_hint = (MIN_USABLE_PHYS / PAGE_SIZE) as usize / 64;
    inner.staged_high = [StagedHighSegment::EMPTY; MAX_STAGED_HIGH_SEGMENTS];
    inner.staged_high_len = 0;
    inner.staged_high_non_usable_frames = 0;
    inner.high_activated = false;
    inner.high.reset();

    let mut zone0_ram_frames: usize = 0;

    for entry in memmap.entries() {
        let entry_end_raw = entry.base.saturating_add(entry.length);
        let is_ram = matches!(
            entry.entry_type,
            EntryType::USABLE
                | EntryType::BOOTLOADER_RECLAIMABLE
                | EntryType::EXECUTABLE_AND_MODULES
                | EntryType::ACPI_RECLAIMABLE
        );

        if is_ram {
            let z0_end = entry_end_raw.min(ZONE_SPAN_BYTES);
            let z0_start = entry.base.min(z0_end);
            zone0_ram_frames =
                zone0_ram_frames.saturating_add(((z0_end - z0_start) / PAGE_SIZE) as usize);

            if entry.entry_type != EntryType::USABLE && entry_end_raw > ZONE_SPAN_BYTES {
                let hi_start = align_up(entry.base.max(ZONE_SPAN_BYTES), PAGE_SIZE);
                let hi_end = align_down(entry_end_raw.min(MAX_PHYS_256G), PAGE_SIZE);
                if hi_end > hi_start {
                    inner.staged_high_non_usable_frames = inner
                        .staged_high_non_usable_frames
                        .saturating_add(((hi_end - hi_start) / PAGE_SIZE) as usize);
                }
            }
        }

        if entry.entry_type == EntryType::USABLE {
            let z0_start = align_up(entry.base.max(MIN_USABLE_PHYS), PAGE_SIZE);
            let z0_end = align_down(entry_end_raw, PAGE_SIZE).min(ZONE_SPAN_BYTES);
            if z0_end > z0_start {
                let mut addr = z0_start;
                while addr < z0_end {
                    let frame = (addr / PAGE_SIZE) as usize;
                    let word = frame / 64;
                    let bit = frame % 64;
                    if (inner.bitmap[word] & (1u64 << bit)) != 0 {
                        inner.bitmap[word] &= !(1u64 << bit);
                        FRAME_REFCNT[frame].store(0, Ordering::Relaxed);
                        inner.zone0_free_frames += 1;
                    }
                    addr += PAGE_SIZE;
                }
            }

            if entry_end_raw > ZONE_SPAN_BYTES {
                let hi_start = align_up(entry.base.max(ZONE_SPAN_BYTES), PAGE_SIZE);
                let hi_end = align_down(entry_end_raw, PAGE_SIZE).min(MAX_PHYS_256G);
                if hi_end > hi_start {
                    push_staged_high_segment(inner, hi_start, hi_end);
                }
            }
        }
    }

    inner.zone0_total_frames = zone0_ram_frames
        .min(FRAMES_PER_ZONE)
        .max(inner.zone0_free_frames);
    inner.total_frames = inner.zone0_total_frames;
    inner.free_frames = inner.zone0_free_frames;
}

/// Ensures `[phys_start, phys_end)` is accessible at `hhdm_offset + phys` before carving high-zone metadata.
fn ensure_hhdm_meta_mapped(hhdm_offset: u64, phys_start: u64, phys_end: u64) -> bool {
    let mut phys = align_down(phys_start, PAGE_SIZE);
    while phys < phys_end {
        let virt = hhdm_offset.wrapping_add(phys);
        if vmm::translate(virt).is_none()
            && vmm::map_page(virt, phys, vmm::PRESENT | vmm::WRITABLE).is_err()
        {
            return false;
        }
        phys += PAGE_SIZE;
    }
    true
}

/// Activates all staged `4 GiB..256 GiB` zones (`Zones 1..=63`) using per-zone self-hosted
/// metadata slabs accessed through `hhdm_offset + phys`, returning the number of active high zones.
pub fn activate_high_zones(hhdm_offset: u64) -> usize {
    if hhdm_offset == 0 {
        return 0;
    }

    let (already_done, existing_cnt, seg_copy, seg_len) = {
        let mut guard = IrqGuard::acquire(&PMM);
        let inner = guard.inner_mut();
        if inner.high_activated {
            return inner.high.active_high_zones;
        }
        if inner.staged_high_len == 0 {
            inner.high_activated = true;
            return 0;
        }
        (
            false,
            inner.high.active_high_zones,
            inner.staged_high,
            inner.staged_high_len,
        )
    };
    if already_done {
        return existing_cnt;
    }

    let segments = &seg_copy[..seg_len];

    #[derive(Clone, Copy)]
    struct PlannedZone {
        zone_idx: usize,
        base_rel_frame: usize,
        bitmap_words: usize,
        meta_phys_start: u64,
        meta_phys_end: u64,
        bitmap_offset_bytes: usize,
        refcnt_offset_bytes: usize,
        single_seg: Option<StagedHighSegment>,
    }

    let mut plans = [PlannedZone {
        zone_idx: 0,
        base_rel_frame: 0,
        bitmap_words: 0,
        meta_phys_start: 0,
        meta_phys_end: 0,
        bitmap_offset_bytes: 0,
        refcnt_offset_bytes: 0,
        single_seg: None,
    }; MAX_ZONES];
    let mut plan_count = 0usize;

    for z in 1..MAX_ZONES {
        let zone_base = (z as u64) * ZONE_SPAN_BYTES;
        let zone_end = zone_base + ZONE_SPAN_BYTES;

        let mut total_zone_frames = 0usize;
        let mut best_seg_start = 0u64;
        let mut best_seg_frames = 0usize;

        for seg in segments {
            let s = seg.start.max(zone_base);
            let e = seg.end.min(zone_end);
            if e <= s {
                continue;
            }
            let frames = ((e - s) / PAGE_SIZE) as usize;
            total_zone_frames += frames;
            if frames > best_seg_frames {
                best_seg_frames = frames;
                best_seg_start = s;
            }
        }

        if total_zone_frames == 0 || best_seg_frames < 2 {
            continue;
        }

        if total_zone_frames >= FULL_ZONE_THRESHOLD_FRAMES && best_seg_frames > FULL_META_FRAMES {
            let meta_bytes = (FULL_META_FRAMES as u64) * PAGE_SIZE;
            if ensure_hhdm_meta_mapped(hhdm_offset, best_seg_start, best_seg_start + meta_bytes) {
                plans[plan_count] = PlannedZone {
                    zone_idx: z,
                    base_rel_frame: 0,
                    bitmap_words: BITMAP_WORDS,
                    meta_phys_start: best_seg_start,
                    meta_phys_end: best_seg_start + meta_bytes,
                    bitmap_offset_bytes: 0,
                    refcnt_offset_bytes: FULL_META_BITMAP_BYTES,
                    single_seg: None,
                };
                plan_count += 1;
            }
        } else {
            // Compact fallback metadata block (< 4 MiB zone): carve 1..3 frames from best segment
            let rel_start = ((best_seg_start - zone_base) / PAGE_SIZE) as usize;
            let base_rel = (rel_start / 64) * 64;
            let span_frames = align_up(((rel_start - base_rel) + best_seg_frames) as u64, 64)
                .min(FRAMES_PER_ZONE as u64) as usize;
            let b_words = span_frames / 64;
            let b_bytes = b_words * 8;
            let r_bytes = span_frames * 2;
            let meta_frames = (b_bytes + r_bytes + 4095) / 4096;
            if best_seg_frames > meta_frames {
                let meta_bytes = (meta_frames as u64) * PAGE_SIZE;
                if ensure_hhdm_meta_mapped(hhdm_offset, best_seg_start, best_seg_start + meta_bytes)
                {
                    plans[plan_count] = PlannedZone {
                        zone_idx: z,
                        base_rel_frame: base_rel,
                        bitmap_words: b_words,
                        meta_phys_start: best_seg_start,
                        meta_phys_end: best_seg_start + meta_bytes,
                        bitmap_offset_bytes: 0,
                        refcnt_offset_bytes: b_bytes,
                        single_seg: Some(StagedHighSegment {
                            start: best_seg_start,
                            end: best_seg_start + (best_seg_frames as u64) * PAGE_SIZE,
                        }),
                    };
                    plan_count += 1;
                }
            }
        }
    }

    let mut guard = IrqGuard::acquire(&PMM);
    let inner = guard.inner_mut();
    if inner.high_activated {
        return inner.high.active_high_zones;
    }

    let mut added_total = inner.staged_high_non_usable_frames;
    let mut added_free = 0usize;

    for plan in &plans[..plan_count] {
        let base_virt = hhdm_offset.wrapping_add(plan.meta_phys_start) as usize;
        let bitmap_ptr = (base_virt + plan.bitmap_offset_bytes) as *mut u64;
        let refcnt_ptr = (base_virt + plan.refcnt_offset_bytes) as *mut AtomicU16;
        let single_arr;
        let use_segs: &[StagedHighSegment] = if let Some(s) = plan.single_seg {
            single_arr = [s];
            &single_arr
        } else {
            segments
        };

        let (z_tot, z_free) = unsafe {
            inner.high.init_zone_with_backing(
                plan.zone_idx,
                plan.base_rel_frame,
                plan.bitmap_words,
                bitmap_ptr,
                refcnt_ptr,
                use_segs,
                plan.meta_phys_start,
                plan.meta_phys_end,
            )
        };
        if z_tot > 0 {
            ZONE_REFCNT_META[plan.zone_idx].publish(
                refcnt_ptr,
                plan.base_rel_frame,
                plan.bitmap_words * 64,
            );
            added_total = added_total.saturating_add(z_tot);
            added_free = added_free.saturating_add(z_free);
        }
    }

    inner.total_frames = inner.total_frames.saturating_add(added_total);
    inner.free_frames = inner.free_frames.saturating_add(added_free);
    inner.high_activated = true;
    inner.high.active_high_zones
}

fn alloc_zone0_order0_locked(inner: &mut PmmInner) -> Option<u64> {
    if inner.zone0_free_frames == 0 {
        return None;
    }
    let min_word = (MIN_USABLE_PHYS / PAGE_SIZE) as usize / 64;
    let frame = unsafe {
        alloc_order0_from_bitmap(
            inner.bitmap.as_mut_ptr(),
            BITMAP_WORDS,
            &mut inner.next_hint,
            min_word,
        )
    }?;
    inner.zone0_free_frames -= 1;
    inner.free_frames -= 1;
    FRAME_REFCNT[frame].store(1, Ordering::Release);
    Some((frame as u64) * PAGE_SIZE)
}

/// Allocates a single 4 KiB physical page frame across all `0..256 GiB` zones,
/// round-robining active high zones (`4..256 GiB`) first to preserve `< 4 GiB` DMA32 headroom.
pub fn alloc_frame() -> Option<u64> {
    let mut guard = IrqGuard::acquire(&PMM);
    let inner = guard.inner_mut();

    if inner.free_frames == 0 {
        return None;
    }

    if let Some(high_phys) = inner.high.alloc_order0_round_robin() {
        inner.free_frames -= 1;
        return Some(high_phys);
    }

    alloc_zone0_order0_locked(inner)
}

/// Allocates a single 4 KiB physical page frame strictly from Zone 0 (`< 4 GiB`) for 32-bit DMA drivers.
#[allow(dead_code)]
pub fn alloc_frame_dma32() -> Option<u64> {
    let mut guard = IrqGuard::acquire(&PMM);
    let inner = guard.inner_mut();
    alloc_zone0_order0_locked(inner)
}

fn alloc_dma32_run_locked(inner: &mut PmmInner, count: usize) -> Option<u64> {
    if count == 0 || count > 512 || inner.zone0_free_frames < count {
        return None;
    }
    let min_frame = (MIN_USABLE_PHYS / PAGE_SIZE) as usize;
    let mut run_start = 0usize;
    let mut run_len = 0usize;
    for frame in min_frame..FRAMES_PER_ZONE {
        let word = inner.bitmap[frame / 64];
        if word == u64::MAX && run_len == 0 && (frame % 64) == 0 {
            continue;
        }
        let is_used = (word & (1u64 << (frame % 64))) != 0;
        if !is_used {
            if run_len == 0 {
                run_start = frame;
            }
            run_len += 1;
            if run_len == count {
                for f in run_start..run_start + count {
                    inner.bitmap[f / 64] |= 1u64 << (f % 64);
                    FRAME_REFCNT[f].store(1, Ordering::Release);
                }
                inner.zone0_free_frames -= count;
                inner.free_frames -= count;
                return Some((run_start as u64) * PAGE_SIZE);
            }
        } else {
            run_len = 0;
        }
    }
    None
}

fn alloc_buddy_order_locked(inner: &mut PmmInner, order: u8) -> Option<u64> {
    if order > MAX_BUDDY_ORDER {
        return None;
    }
    let frames = 1usize << (order as usize);
    if inner.free_frames < frames {
        return None;
    }

    if let Some(high_phys) = inner.high.alloc_buddy(order) {
        inner.free_frames -= frames;
        return Some(high_phys);
    }

    if inner.zone0_free_frames < frames {
        return None;
    }
    let min_frame = (MIN_USABLE_PHYS / PAGE_SIZE) as usize;
    let start_frame = unsafe {
        alloc_buddy_from_bitmap(inner.bitmap.as_mut_ptr(), BITMAP_WORDS, 0, order, min_frame)
    }?;
    inner.zone0_free_frames -= frames;
    inner.free_frames -= frames;
    for f in start_frame..start_frame + frames {
        FRAME_REFCNT[f].store(1, Ordering::Release);
    }
    Some((start_frame as u64) * PAGE_SIZE)
}

#[doc(hidden)]
pub enum ContiguousMode {
    BuddyOrder(u8),
    Dma32Frames(usize),
    Invalid,
}

/// Trait converting buddy orders (`order: u8` in `0..=9` => `2^order` naturally aligned frames)
/// and legacy DMA32 frame counts (`count: usize` => contiguous `< 4 GiB` frames).
pub trait ContiguousAllocSpec {
    fn into_mode(self) -> ContiguousMode;
}

impl ContiguousAllocSpec for u8 {
    #[inline]
    fn into_mode(self) -> ContiguousMode {
        if self <= MAX_BUDDY_ORDER {
            ContiguousMode::BuddyOrder(self)
        } else {
            ContiguousMode::Invalid
        }
    }
}

impl ContiguousAllocSpec for usize {
    #[inline]
    fn into_mode(self) -> ContiguousMode {
        if self >= 1 && self <= 512 {
            ContiguousMode::Dma32Frames(self)
        } else {
            ContiguousMode::Invalid
        }
    }
}

impl ContiguousAllocSpec for i32 {
    #[inline]
    fn into_mode(self) -> ContiguousMode {
        match self {
            0 => ContiguousMode::BuddyOrder(0),
            1..=3 => ContiguousMode::Dma32Frames(self as usize),
            4..=9 => ContiguousMode::BuddyOrder(self as u8),
            _ => ContiguousMode::Invalid,
        }
    }
}

/// Allocates physically contiguous frames:
/// - For `order: u8` (`0..=9`, or literal `9`), allocates `1 << order` frames (`4 KiB..2 MiB`)
///   strictly aligned to `(1 << order) * 4 KiB` across all active `0..256 GiB` zones.
/// - For legacy `count: usize` (or DMA literals `1..=3`), allocates `count` contiguous frames `< 4 GiB`.
pub fn alloc_contiguous_frames<S: ContiguousAllocSpec>(spec: S) -> Option<u64> {
    let mut guard = IrqGuard::acquire(&PMM);
    let inner = guard.inner_mut();
    match spec.into_mode() {
        ContiguousMode::BuddyOrder(order) => alloc_buddy_order_locked(inner, order),
        ContiguousMode::Dma32Frames(count) => alloc_dma32_run_locked(inner, count),
        ContiguousMode::Invalid => None,
    }
}

/// Frees an `order` (`0..=9`, `1 << order` 4 KiB frames) contiguous buddy block at `phys`.
#[allow(dead_code)]
pub fn free_contiguous_frames(phys: u64, order: u8) {
    if order > MAX_BUDDY_ORDER {
        return;
    }
    let align_bytes = PAGE_SIZE << order;
    if (phys & (align_bytes - 1)) != 0 || phys < MIN_USABLE_PHYS || phys >= MAX_PHYS_256G {
        return;
    }

    let count = 1usize << (order as usize);
    let mut to_release = [usize::MAX; 512];
    let mut release_zone = 0usize;
    let mut release_cnt = 0usize;

    for i in 0..count {
        let p = phys + (i as u64) * PAGE_SIZE;
        if let Some((z, local, slot)) = global_ref_slot(p) {
            if atomic_dec_nonzero(slot) == 0 {
                release_zone = z;
                to_release[release_cnt] = local;
                release_cnt += 1;
            }
        }
    }

    if release_cnt > 0 {
        let mut guard = IrqGuard::acquire(&PMM);
        let inner = guard.inner_mut();
        for &local in &to_release[..release_cnt] {
            release_any_frame_locked(inner, release_zone, local);
        }
    }
}

/// Allocates a `2 MiB`-aligned (`order == 9`, `512` x 4 KiB frames) physical HugePage block.
#[allow(dead_code)]
#[inline]
pub fn alloc_huge_2m_frame() -> Option<u64> {
    alloc_contiguous_frames(MAX_BUDDY_ORDER)
}

/// Returns the current atomic reference count for the 4 KiB physical frame at `phys` (`0..256 GiB`).
pub fn ref_count(phys: u64) -> u16 {
    let Some((_, _, slot)) = global_ref_slot(phys) else {
        return 0;
    };
    slot.load(Ordering::Acquire)
}

/// Atomically increments the CoW reference count of an allocated 4 KiB frame across `0..256 GiB`.
pub fn inc_ref(phys: u64) -> u16 {
    let Some((_, _, slot)) = global_ref_slot(phys) else {
        return 0;
    };
    atomic_inc_nonzero(slot)
}

/// Retains an allocated 4 KiB physical frame for Copy-on-Write sharing across all `0..256 GiB` zones.
#[allow(dead_code)]
#[inline]
pub fn retain_frame(phys: u64) -> u16 {
    inc_ref(phys)
}

/// Atomically decrements the reference count of an allocated 4 KiB physical frame across `0..256 GiB`,
/// returning the updated count and releasing the frame to its zone bitmap when it reaches `0`.
pub fn dec_ref(phys: u64) -> u16 {
    let Some((zone_idx, local_idx, slot)) = global_ref_slot(phys) else {
        return 0;
    };
    let mut cur = slot.load(Ordering::Acquire);
    loop {
        if cur == 0 {
            return 0;
        }
        let next = cur - 1;
        match slot.compare_exchange_weak(cur, next, Ordering::AcqRel, Ordering::Acquire) {
            Ok(_) => {
                if next == 0 {
                    let mut guard = IrqGuard::acquire(&PMM);
                    let inner = guard.inner_mut();
                    release_any_frame_locked(inner, zone_idx, local_idx);
                }
                return next;
            }
            Err(actual) => cur = actual,
        }
    }
}

/// Decrements a 4 KiB physical page frame's reference count and frees it when the count reaches `0`.
pub fn free_frame(phys: u64) {
    let _ = dec_ref(phys);
}

/// Returns current physical frame statistics across all active `0..256 GiB` zones.
pub fn stats() -> PmmStats {
    let mut guard = IrqGuard::acquire(&PMM);
    let inner = guard.inner_mut();
    let total = inner.total_frames;
    let free = inner.free_frames;
    PmmStats {
        total_frames: total,
        used_frames: total.saturating_sub(free),
        free_frames: free,
    }
}

/// Returns the maximum physical RAM supported by the multi-zone allocator (`256` GiB).
#[allow(dead_code)]
#[inline]
pub const fn max_supported_ram_gib() -> u64 {
    256
}

/// Returns the number of currently active `4 GiB` physical memory zones (`1..=64`).
#[allow(dead_code)]
pub fn active_zone_count() -> usize {
    let mut guard = IrqGuard::acquire(&PMM);
    let inner = guard.inner_mut();
    let z0 = usize::from(inner.zone0_total_frames > 0);
    z0 + inner.high.active_high_zones
}

/// Deterministic `v82.0.0` self-test validating:
/// (a) Isolated `64 GiB` (`Zone 15` @ `60..64 GiB`) and `256 GiB` (`Zone 63` @ `252..256 GiB`)
///     multi-zone initialization, Order-0/Order-9 allocation, CoW `retain`/`free`, and reclamation;
/// (b) Live `alloc_huge_2m_frame()` / `alloc_contiguous_frames(9)` `2 MiB` alignment and
///     `vmm::map_huge_page_2m` + translation + `unmap_huge_page_2m` round-trip;
/// (c) `alloc_frame_dma32()` strict `< 4 GiB` guarantee;
/// (d) Dynamic `4 GiB` kernel heap allocation & free-list coalescing (`MAX_DYNAMIC_HEAP_BYTES == 4 GiB`).
#[allow(dead_code)]
pub fn mem_256g_v81_selftest() -> bool {
    const GIB: u64 = 1024 * 1024 * 1024;
    const SIM_WORDS: usize = 64; // 4096 frames = 16 MiB window per simulated high zone
    const SIM_FRAMES: usize = SIM_WORDS * 64;

    if max_supported_ram_gib() != 256 || active_zone_count() == 0 {
        return false;
    }

    // (a) Isolated HighZoneAllocator verification for Zone 15 (60..64 GiB) & Zone 63 (252..256 GiB)
    let zones_256g_ok = {
        let mut z15_bitmap = vec![u64::MAX; SIM_WORDS];
        let z15_refcnt: Vec<AtomicU16> = (0..SIM_FRAMES).map(|_| AtomicU16::new(0)).collect();
        let mut z63_bitmap = vec![u64::MAX; SIM_WORDS];
        let z63_refcnt: Vec<AtomicU16> = (0..SIM_FRAMES).map(|_| AtomicU16::new(0)).collect();

        let mut isolated = Box::new(HighZoneAllocator::new());

        let z15_base = 15 * ZONE_SPAN_BYTES; // 60 GiB
        let z15_seg = [StagedHighSegment {
            start: z15_base,
            end: z15_base + (SIM_FRAMES as u64) * PAGE_SIZE,
        }];
        // Simulate 3 carved metadata frames at the start of Zone 15
        let (z15_tot, z15_free) = unsafe {
            isolated.init_zone_with_backing(
                15,
                0,
                SIM_WORDS,
                z15_bitmap.as_mut_ptr(),
                z15_refcnt.as_ptr() as *mut AtomicU16,
                &z15_seg,
                z15_base,
                z15_base + 3 * PAGE_SIZE,
            )
        };

        let z63_base = 63 * ZONE_SPAN_BYTES; // 252 GiB
        let z63_rel = FRAMES_PER_ZONE - SIM_FRAMES; // top 16 MiB window ending right at 256 GiB
        let z63_win_start = z63_base + (z63_rel as u64) * PAGE_SIZE;
        let z63_seg = [StagedHighSegment {
            start: z63_win_start,
            end: MAX_PHYS_256G,
        }];
        let (z63_tot, z63_free) = unsafe {
            isolated.init_zone_with_backing(
                63,
                z63_rel,
                SIM_WORDS,
                z63_bitmap.as_mut_ptr(),
                z63_refcnt.as_ptr() as *mut AtomicU16,
                &z63_seg,
                z63_win_start,
                z63_win_start + 3 * PAGE_SIZE,
            )
        };

        let init_ok = z15_tot == SIM_FRAMES
            && z15_free == SIM_FRAMES - 3
            && z63_tot == SIM_FRAMES
            && z63_free == SIM_FRAMES - 3
            && isolated.active_high_zones == 2
            && isolated.max_active_zone == 63;

        let baseline_free = isolated.total_free_frames();
        let mut ok = init_ok;

        if ok {
            let Some(f15) = isolated.alloc_order0_round_robin() else {
                return false;
            };
            let Some(f63) = isolated.alloc_order0_round_robin() else {
                return false;
            };
            ok &= f15 >= 60 * GIB && f15 < 64 * GIB;
            ok &= f63 >= 252 * GIB && f63 < MAX_PHYS_256G;
            ok &= isolated.ref_count_isolated(f15) == 1 && isolated.ref_count_isolated(f63) == 1;

            // CoW retain / free cycle across 64 GiB & 256 GiB zones
            ok &= isolated.retain_isolated(f15) == 2;
            ok &= isolated.retain_isolated(f15) == 3;
            ok &= isolated.retain_isolated(f63) == 2;

            ok &= isolated.free_isolated(f15) == 2;
            ok &= isolated.total_free_frames() == baseline_free - 2;
            ok &= isolated.free_isolated(f15) == 1;
            ok &= isolated.free_isolated(f15) == 0;
            ok &= isolated.total_free_frames() == baseline_free - 1;

            ok &= isolated.free_isolated(f63) == 1;
            ok &= isolated.free_isolated(f63) == 0;
            ok &= isolated.total_free_frames() == baseline_free;

            // Order-9 (2 MiB) buddy block allocation & reclamation in Zone 63 (252..256 GiB)
            let Some(h63) = isolated.alloc_buddy(9) else {
                return false;
            };
            ok &= h63 >= 252 * GIB && h63 + HUGE_2M_BYTES <= MAX_PHYS_256G;
            ok &= (h63 & (HUGE_2M_BYTES - 1)) == 0;
            ok &= isolated.total_free_frames() == baseline_free - 512;
            isolated.free_buddy_isolated(h63, 9);
            ok &= isolated.total_free_frames() == baseline_free;
        }
        ok
    };
    if !zones_256g_ok {
        return false;
    }

    // (b) Live 2 MiB Huge-Frame Buddy allocation + VMM 2 MiB HugePage map / translate / unmap round-trip
    let pmm_baseline = stats().free_frames;
    let Some(huge_a) = alloc_huge_2m_frame() else {
        return false;
    };
    if (huge_a & (HUGE_2M_BYTES - 1)) != 0 {
        free_contiguous_frames(huge_a, 9);
        return false;
    }

    const HUGE_TEST_BASE: u64 = 0xFFFF_9000_0020_0000;
    const HUGE_MAGIC_LO: u64 = 0x574D_4F53_324D_BEEF;
    const HUGE_MAGIC_HI: u64 = 0x5638_3100_CAFE_1234;

    let cr3 = vmm::kernel_cr3();
    let mut mapped_virt = None;
    for slot in 0..255u64 {
        let candidate = HUGE_TEST_BASE + slot * HUGE_2M_BYTES;
        if vmm::translate(candidate).is_none()
            && vmm::map_huge_page_2m(cr3, candidate, huge_a, vmm::PRESENT | vmm::WRITABLE).is_ok()
        {
            mapped_virt = Some(candidate);
            break;
        }
    }

    let Some(virt_2m) = mapped_virt else {
        free_contiguous_frames(huge_a, 9);
        return false;
    };

    let mut buddy_2m_ok = true;
    buddy_2m_ok &= vmm::translate(virt_2m) == Some(huge_a);
    buddy_2m_ok &= vmm::translate(virt_2m + 0x12_3456) == Some(huge_a + 0x12_3456);
    buddy_2m_ok &= vmm::translate(virt_2m + 0x1F_FFF8) == Some(huge_a + 0x1F_FFF8);
    buddy_2m_ok &= vmm::translate_in(cr3, virt_2m + 0x0A_BCDE) == Some(huge_a + 0x0A_BCDE);

    unsafe {
        let hhdm = vmm::hhdm_offset();
        let saved_lo = read_volatile((huge_a + hhdm) as *const u64);
        let saved_hi = read_volatile((huge_a + 0x15_4320 + hhdm) as *const u64);

        write_volatile(virt_2m as *mut u64, HUGE_MAGIC_LO);
        write_volatile((virt_2m + 0x15_4320) as *mut u64, HUGE_MAGIC_HI);

        let check_lo = read_volatile((huge_a + hhdm) as *const u64);
        let check_hi = read_volatile((huge_a + 0x15_4320 + hhdm) as *const u64);
        buddy_2m_ok &= check_lo == HUGE_MAGIC_LO && check_hi == HUGE_MAGIC_HI;

        write_volatile((huge_a + hhdm) as *mut u64, saved_lo);
        write_volatile((huge_a + 0x15_4320 + hhdm) as *mut u64, saved_hi);
    }

    buddy_2m_ok &= vmm::unmap_huge_page_2m(cr3, virt_2m) == Some(huge_a);
    buddy_2m_ok &= vmm::translate(virt_2m).is_none();
    buddy_2m_ok &= vmm::translate(virt_2m + 0x12_3456).is_none();
    free_contiguous_frames(huge_a, 9);

    if let Some(huge_b) = alloc_contiguous_frames(9) {
        buddy_2m_ok &= (huge_b & (HUGE_2M_BYTES - 1)) == 0;
        free_contiguous_frames(huge_b, 9);
    } else {
        buddy_2m_ok = false;
    }

    buddy_2m_ok &= stats().free_frames == pmm_baseline;
    if !buddy_2m_ok {
        return false;
    }

    // (c) Strict < 4 GiB DMA32 physical frame allocation & CoW refcount verification
    let Some(dma_phys) = alloc_frame_dma32() else {
        return false;
    };
    let mut dma_ok = dma_phys >= MIN_USABLE_PHYS
        && dma_phys < ZONE_SPAN_BYTES
        && (dma_phys & (PAGE_SIZE - 1)) == 0;
    dma_ok &= retain_frame(dma_phys) == 2;
    free_frame(dma_phys);
    dma_ok &= ref_count(dma_phys) == 1;
    free_frame(dma_phys);
    dma_ok &= ref_count(dma_phys) == 0;
    dma_ok &= stats().free_frames == pmm_baseline;
    if !dma_ok {
        return false;
    }

    // (d) Dynamic 4 GiB kernel heap arena & free-list coalescing verification
    if heap::MAX_DYNAMIC_HEAP_BYTES != (4 * 1024 * 1024 * 1024) {
        return false;
    }
    let heap_before = heap::stats();
    {
        let mut block_a = vec![0xA5u8; 64 * 1024];
        let mut block_b = vec![0x5Au64; 16 * 1024];
        let mut block_c = vec![0x3Cu8; 128 * 1024];
        block_a[65535] = 0x7E;
        block_b[16383] = 0xDEAD_BEEF_CAFE_0081;
        block_c[131071] = 0xE7;
        if block_a[0] != 0xA5
            || block_a[65535] != 0x7E
            || block_b[16383] != 0xDEAD_BEEF_CAFE_0081
            || block_c[131071] != 0xE7
        {
            return false;
        }
        drop(block_b);
        let block_d = vec![0x11u8; 96 * 1024];
        if block_d[98303] != 0x11 {
            return false;
        }
    }
    let heap_after = heap::stats();
    let dyn_heap_ok = heap::self_test()
        && heap_after.used_bytes == heap_before.used_bytes
        && heap_after.alloc_count == heap_before.alloc_count;
    if !dyn_heap_ok {
        return false;
    }

    crate::serial_println!(
        "[wmos] mem_256g_v81 selftest ok zones_256g=ok buddy_2m=ok dyn_heap_4g=ok"
    );
    true
}
