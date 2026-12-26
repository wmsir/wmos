//! Unified Async Page Cache, Dirty Writeback Elevator, and 2 MiB HugePage Pool (`mem/pagecache.rs`).
//!
//! Architecture:
//! - Bounded 4 KiB (`CACHE_PAGE_SIZE`) page cache backed by heap-allocated `Box<[u8; 4096]>`
//!   buffers to keep kernel task stack frames minimal.
//! - Deterministic `BTreeMap<PageKey, CacheEntry>` indexing provides `O(log N)` lookups and
//!   native ascending `(dev_id, page_idx)` elevator ordering during `flush_dirty`.
//! - Every cached page carries an IEEE 802.3 CRC32 integrity tag verified on cache hits,
//!   dirty eviction writebacks, and explicit `flush_dirty` sweeps.
//! - True LRU eviction skips pinned pages (`pin_count > 0`) and automatically flushes dirty
//!   victims via the caller's write callback before reclaiming their slot.
//! - `HugePagePool` manages 2 MiB (`HUGE_PAGE_SIZE`) aligned physical reservations with a
//!   compact `u64` bitmap, rejecting unaligned, out-of-range, and double-free requests.

use alloc::boxed::Box;
use alloc::collections::BTreeMap;
use alloc::vec;
use alloc::vec::Vec;
use core::cell::RefCell;
use core::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

use crate::arch::sync::{TicketSpinLock, LOCK_LEVEL_UNORDERED};

/// Size of a single cached block page in bytes (4 KiB).
#[allow(dead_code)]
pub const CACHE_PAGE_SIZE: usize = 4096;

/// Maximum dynamic unified page-cache ceiling (524,288 × 4 KiB = 2 GiB).
#[allow(dead_code)]
pub const MAX_DYNAMIC_PAGECACHE_PAGES: usize = 524_288;

/// Number of independent hash-sharded SMP stripes in [`ShardedUnifiedPageCache`].
#[allow(dead_code)]
pub const SHARDED_PAGECACHE_STRIPES: usize = 16;

/// Initial adaptive sequential read-ahead window (4 pages = 16 KiB).
#[allow(dead_code)]
pub const MIN_ADAPTIVE_READAHEAD_WINDOW: usize = 4;

/// Maximum adaptive sequential read-ahead window (64 pages = 256 KiB).
#[allow(dead_code)]
pub const MAX_ADAPTIVE_READAHEAD_WINDOW: usize = 64;

const TINY_VM_RAM_THRESHOLD_BYTES: u64 = 128 * 1024 * 1024;
const MAX_TRACKED_READAHEAD_STREAMS: usize = 1024;

/// Size of a single x86_64 2 MiB transparent huge page in bytes.
#[allow(dead_code)]
pub const HUGE_PAGE_SIZE: usize = 2 * 1024 * 1024;

/// Default bounded in-kernel page cache capacity (64 pages = 256 KiB).
#[allow(dead_code)]
pub const DEFAULT_CACHE_CAPACITY: usize = 64;

/// Upper bound on sequential pages prefetched by a single `read_ahead` request.
#[allow(dead_code)]
pub const MAX_READAHEAD_WINDOW: usize = 16;

const HUGE_PAGE_MASK: u64 = (HUGE_PAGE_SIZE as u64) - 1;

const fn build_crc32_table() -> [u32; 256] {
    let mut table = [0u32; 256];
    let mut i = 0usize;
    while i < 256 {
        let mut crc = i as u32;
        let mut bit = 0;
        while bit < 8 {
            if (crc & 1) != 0 {
                crc = (crc >> 1) ^ 0xEDB8_8320;
            } else {
                crc >>= 1;
            }
            bit += 1;
        }
        table[i] = crc;
        i += 1;
    }
    table
}

const CRC32_TABLE: [u32; 256] = build_crc32_table();

/// Computes the standard IEEE 802.3 CRC32 checksum (reflected polynomial `0xEDB88320`).
#[allow(dead_code)]
pub fn crc32_ieee(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    let mut i = 0usize;
    while i < data.len() {
        let idx = ((crc ^ (data[i] as u32)) & 0xFF) as usize;
        crc = (crc >> 8) ^ CRC32_TABLE[idx];
        i += 1;
    }
    !crc
}

#[inline]
fn alloc_zeroed_page() -> Box<[u8; CACHE_PAGE_SIZE]> {
    let slice = vec![0u8; CACHE_PAGE_SIZE].into_boxed_slice();
    match slice.try_into() {
        Ok(page) => page,
        Err(_) => unreachable!(),
    }
}

/// Unique address of a 4 KiB page on a block device, ordered in ascending `(dev_id, page_idx)`
/// elevator order.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PageKey {
    pub dev_id: u32,
    pub page_idx: u64,
}

impl PageKey {
    /// Constructs a new `(dev_id, page_idx)` page identifier.
    #[allow(dead_code)]
    pub const fn new(dev_id: u32, page_idx: u64) -> Self {
        Self { dev_id, page_idx }
    }
}

/// Snapshot of runtime page-cache residency and I/O coalescing metrics.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PageCacheStats {
    pub capacity: usize,
    pub resident_pages: usize,
    pub dirty_pages: usize,
    pub pinned_pages: usize,
    pub hits: u64,
    pub misses: u64,
    pub writebacks: u64,
    pub evictions: u64,
    pub readaheads: u64,
}

struct CacheEntry {
    data: Box<[u8; CACHE_PAGE_SIZE]>,
    crc32: u32,
    dirty: bool,
    pin_count: u32,
    last_access: u64,
}

/// Bounded in-kernel 4 KiB page cache with deferred dirty writeback, pin protection,
/// sequential read-ahead, and IEEE CRC32 page integrity verification.
#[allow(dead_code)]
pub struct PageCache {
    capacity: usize,
    entries: BTreeMap<PageKey, CacheEntry>,
    dirty_pages: usize,
    pinned_pages: usize,
    access_clock: u64,
    hits: u64,
    misses: u64,
    writebacks: u64,
    evictions: u64,
    readaheads: u64,
}

impl Default for PageCache {
    fn default() -> Self {
        Self::new(DEFAULT_CACHE_CAPACITY)
    }
}

impl PageCache {
    /// Creates an empty page cache bounded to `capacity` resident 4 KiB pages.
    #[allow(dead_code)]
    pub fn new(capacity: usize) -> Self {
        Self {
            capacity,
            entries: BTreeMap::new(),
            dirty_pages: 0,
            pinned_pages: 0,
            access_clock: 0,
            hits: 0,
            misses: 0,
            writebacks: 0,
            evictions: 0,
            readaheads: 0,
        }
    }

    fn next_tick(&mut self) -> u64 {
        if self.access_clock == u64::MAX {
            let mut order: Vec<(u64, PageKey)> = self
                .entries
                .iter()
                .map(|(&key, entry)| (entry.last_access, key))
                .collect();
            order.sort_unstable();
            for (idx, (_, key)) in order.into_iter().enumerate() {
                if let Some(entry) = self.entries.get_mut(&key) {
                    entry.last_access = (idx as u64) + 1;
                }
            }
            self.access_clock = self.entries.len() as u64;
        }
        self.access_clock += 1;
        self.access_clock
    }

    fn select_lru_victim(&self) -> Option<PageKey> {
        let mut victim: Option<(u64, PageKey)> = None;
        for (&key, entry) in &self.entries {
            if entry.pin_count > 0 {
                continue;
            }
            let candidate = (entry.last_access, key);
            match victim {
                None => victim = Some(candidate),
                Some(best) if candidate < best => victim = Some(candidate),
                Some(_) => {}
            }
        }
        victim.map(|(_, key)| key)
    }

    fn evict_one<W>(&mut self, write_fn: &mut W) -> Result<(), &'static str>
    where
        W: FnMut(PageKey, &[u8; CACHE_PAGE_SIZE]) -> Result<(), &'static str>,
    {
        let victim_key = self
            .select_lru_victim()
            .ok_or("pagecache: all resident pages are pinned")?;

        let is_dirty = match self.entries.get(&victim_key) {
            Some(entry) => {
                if entry.dirty {
                    if crc32_ieee(&entry.data[..]) != entry.crc32 {
                        return Err("pagecache: dirty victim crc32 integrity mismatch");
                    }
                    write_fn(victim_key, &entry.data)?;
                    true
                } else {
                    false
                }
            }
            None => return Err("pagecache: lru victim missing"),
        };

        if let Some(removed) = self.entries.remove(&victim_key) {
            if is_dirty {
                self.writebacks += 1;
            }
            if removed.dirty {
                self.dirty_pages = self.dirty_pages.saturating_sub(1);
            }
            self.evictions += 1;
        }
        Ok(())
    }

    /// Reads a 4 KiB page from RAM on hit, or loads it via `read_fn` on miss.
    ///
    /// When the cache is at capacity on a miss, the least-recently-used unpinned page is
    /// evicted and automatically written back through `write_fn` if dirty.
    #[allow(dead_code)]
    pub fn read_page<R, W>(
        &mut self,
        key: PageKey,
        read_fn: &mut R,
        write_fn: &mut W,
    ) -> Result<[u8; CACHE_PAGE_SIZE], &'static str>
    where
        R: FnMut(PageKey, &mut [u8; CACHE_PAGE_SIZE]) -> Result<(), &'static str>,
        W: FnMut(PageKey, &[u8; CACHE_PAGE_SIZE]) -> Result<(), &'static str>,
    {
        if self.entries.contains_key(&key) {
            let tick = self.next_tick();
            if let Some(entry) = self.entries.get_mut(&key) {
                if crc32_ieee(&entry.data[..]) != entry.crc32 {
                    return Err("pagecache: resident page crc32 integrity mismatch");
                }
                entry.last_access = tick;
                self.hits += 1;
                return Ok(*entry.data);
            }
        }

        self.misses += 1;

        if self.capacity == 0 {
            let mut page = alloc_zeroed_page();
            read_fn(key, &mut page)?;
            return Ok(*page);
        }

        if self.entries.len() >= self.capacity && self.select_lru_victim().is_none() {
            return Err("pagecache: all resident pages are pinned");
        }

        let mut page = alloc_zeroed_page();
        read_fn(key, &mut page)?;

        if self.entries.len() >= self.capacity {
            self.evict_one(write_fn)?;
        }

        let crc32 = crc32_ieee(&page[..]);
        let tick = self.next_tick();
        let out = *page;
        self.entries.insert(
            key,
            CacheEntry {
                data: page,
                crc32,
                dirty: false,
                pin_count: 0,
                last_access: tick,
            },
        );
        Ok(out)
    }

    /// Prefetches up to `count` sequential pages starting at `start`, capped by
    /// `MAX_READAHEAD_WINDOW` and available unpinned cache capacity.
    ///
    /// Already-resident pages are skipped without issuing backing reads. Returns the number
    /// of newly loaded pages.
    #[allow(dead_code)]
    pub fn read_ahead<R, W>(
        &mut self,
        start: PageKey,
        count: usize,
        read_fn: &mut R,
        write_fn: &mut W,
    ) -> usize
    where
        R: FnMut(PageKey, &mut [u8; CACHE_PAGE_SIZE]) -> Result<(), &'static str>,
        W: FnMut(PageKey, &[u8; CACHE_PAGE_SIZE]) -> Result<(), &'static str>,
    {
        if self.capacity == 0 || count == 0 {
            return 0;
        }

        let max_scan = count.min(MAX_READAHEAD_WINDOW);
        let max_admit = self.capacity.saturating_sub(self.pinned_pages);
        if max_admit == 0 {
            return 0;
        }

        let mut loaded = 0usize;
        for offset in 0..max_scan {
            if loaded >= max_admit {
                break;
            }
            let Some(page_idx) = start.page_idx.checked_add(offset as u64) else {
                break;
            };
            let key = PageKey {
                dev_id: start.dev_id,
                page_idx,
            };
            if self.entries.contains_key(&key) {
                continue;
            }
            if self.entries.len() >= self.capacity && self.select_lru_victim().is_none() {
                break;
            }

            let mut page = alloc_zeroed_page();
            if read_fn(key, &mut page).is_err() {
                break;
            }

            if self.entries.len() >= self.capacity && self.evict_one(write_fn).is_err() {
                break;
            }

            let crc32 = crc32_ieee(&page[..]);
            let tick = self.next_tick();
            self.entries.insert(
                key,
                CacheEntry {
                    data: page,
                    crc32,
                    dirty: false,
                    pin_count: 0,
                    last_access: tick,
                },
            );
            loaded += 1;
            self.readaheads += 1;
        }
        loaded
    }

    /// Writes a 4 KiB page into the cache, tagging it dirty with an IEEE CRC32 checksum and
    /// deferring the backing write until `flush_dirty` or LRU eviction.
    #[allow(dead_code)]
    pub fn write_page<W>(
        &mut self,
        key: PageKey,
        data: &[u8; CACHE_PAGE_SIZE],
        write_fn: &mut W,
    ) -> Result<(), &'static str>
    where
        W: FnMut(PageKey, &[u8; CACHE_PAGE_SIZE]) -> Result<(), &'static str>,
    {
        if self.capacity == 0 {
            write_fn(key, data)?;
            self.writebacks += 1;
            return Ok(());
        }

        let crc32 = crc32_ieee(&data[..]);

        if self.entries.contains_key(&key) {
            let tick = self.next_tick();
            if let Some(entry) = self.entries.get_mut(&key) {
                entry.data.copy_from_slice(data);
                entry.crc32 = crc32;
                if !entry.dirty {
                    entry.dirty = true;
                    self.dirty_pages += 1;
                }
                entry.last_access = tick;
                return Ok(());
            }
        }

        if self.entries.len() >= self.capacity {
            self.evict_one(write_fn)?;
        }

        let mut page = alloc_zeroed_page();
        page.copy_from_slice(data);
        let tick = self.next_tick();
        self.entries.insert(
            key,
            CacheEntry {
                data: page,
                crc32,
                dirty: true,
                pin_count: 0,
                last_access: tick,
            },
        );
        self.dirty_pages += 1;
        Ok(())
    }

    /// Pins a resident page so LRU eviction skips it. Returns `false` if not resident.
    #[allow(dead_code)]
    pub fn pin(&mut self, key: PageKey) -> bool {
        let Some(entry) = self.entries.get_mut(&key) else {
            return false;
        };
        if entry.pin_count == u32::MAX {
            return false;
        }
        if entry.pin_count == 0 {
            self.pinned_pages += 1;
        }
        entry.pin_count += 1;
        true
    }

    /// Releases one pin reference on a resident page. Returns `false` if not resident or not pinned.
    #[allow(dead_code)]
    pub fn unpin(&mut self, key: PageKey) -> bool {
        let Some(entry) = self.entries.get_mut(&key) else {
            return false;
        };
        if entry.pin_count == 0 {
            return false;
        }
        entry.pin_count -= 1;
        if entry.pin_count == 0 {
            self.pinned_pages = self.pinned_pages.saturating_sub(1);
        }
        true
    }

    /// Flushes dirty pages in deterministic ascending `(dev_id, page_idx)` elevator order.
    ///
    /// When `dev_filter` is `Some(dev_id)`, only dirty pages belonging to `dev_id` are flushed.
    /// Returns the number of pages written back.
    #[allow(dead_code)]
    pub fn flush_dirty<W>(
        &mut self,
        dev_filter: Option<u32>,
        write_fn: &mut W,
    ) -> Result<usize, &'static str>
    where
        W: FnMut(PageKey, &[u8; CACHE_PAGE_SIZE]) -> Result<(), &'static str>,
    {
        let mut flushed = 0usize;
        match dev_filter {
            Some(dev_id) => {
                let start = PageKey::new(dev_id, 0);
                let end = PageKey::new(dev_id, u64::MAX);
                for (&key, entry) in self.entries.range_mut(start..=end) {
                    if !entry.dirty {
                        continue;
                    }
                    if crc32_ieee(&entry.data[..]) != entry.crc32 {
                        return Err("pagecache: dirty page crc32 integrity mismatch");
                    }
                    write_fn(key, &entry.data)?;
                    entry.dirty = false;
                    self.dirty_pages = self.dirty_pages.saturating_sub(1);
                    self.writebacks += 1;
                    flushed += 1;
                }
            }
            None => {
                for (&key, entry) in self.entries.iter_mut() {
                    if !entry.dirty {
                        continue;
                    }
                    if crc32_ieee(&entry.data[..]) != entry.crc32 {
                        return Err("pagecache: dirty page crc32 integrity mismatch");
                    }
                    write_fn(key, &entry.data)?;
                    entry.dirty = false;
                    self.dirty_pages = self.dirty_pages.saturating_sub(1);
                    self.writebacks += 1;
                    flushed += 1;
                }
            }
        }
        Ok(flushed)
    }

    /// Drops all cached pages belonging to `dev_id` and returns the number of invalidated pages.
    #[allow(dead_code)]
    pub fn invalidate_device(&mut self, dev_id: u32) -> usize {
        let mut removed = 0usize;
        let mut removed_dirty = 0usize;
        let mut removed_pinned = 0usize;
        self.entries.retain(|key, entry| {
            if key.dev_id == dev_id {
                removed += 1;
                if entry.dirty {
                    removed_dirty += 1;
                }
                if entry.pin_count > 0 {
                    removed_pinned += 1;
                }
                false
            } else {
                true
            }
        });
        self.dirty_pages = self.dirty_pages.saturating_sub(removed_dirty);
        self.pinned_pages = self.pinned_pages.saturating_sub(removed_pinned);
        removed
    }

    /// Returns whether `key` is currently resident in RAM.
    #[allow(dead_code)]
    pub fn contains(&self, key: PageKey) -> bool {
        self.entries.contains_key(&key)
    }

    /// Returns the stored IEEE CRC32 integrity tag for a resident page.
    #[allow(dead_code)]
    pub fn page_crc32(&self, key: PageKey) -> Option<u32> {
        self.entries.get(&key).map(|entry| entry.crc32)
    }

    /// Verifies the IEEE CRC32 checksum of every resident page.
    ///
    /// Returns `Ok(verified_count)` if intact, or `Err(corrupted_key)` on the first mismatch.
    #[allow(dead_code)]
    pub fn verify_integrity(&self) -> Result<usize, PageKey> {
        let mut verified = 0usize;
        for (&key, entry) in &self.entries {
            if crc32_ieee(&entry.data[..]) != entry.crc32 {
                return Err(key);
            }
            verified += 1;
        }
        Ok(verified)
    }

    /// Returns a snapshot of current cache residency, hit/miss, writeback, and eviction counters.
    #[allow(dead_code)]
    pub fn stats(&self) -> PageCacheStats {
        PageCacheStats {
            capacity: self.capacity,
            resident_pages: self.entries.len(),
            dirty_pages: self.dirty_pages,
            pinned_pages: self.pinned_pages,
            hits: self.hits,
            misses: self.misses,
            writebacks: self.writebacks,
            evictions: self.evictions,
            readaheads: self.readaheads,
        }
    }
}

/// 2 MiB transparent huge-page reservation and alignment bitmap allocator over a contiguous
/// physical address range.
#[allow(dead_code)]
pub struct HugePagePool {
    base_phys: u64,
    total_count: usize,
    free_count: usize,
    bitmap: Vec<u64>,
    next_hint: usize,
}

impl HugePagePool {
    /// Creates a 2 MiB huge-page pool over `[base_phys, base_phys + count * HUGE_PAGE_SIZE)`.
    ///
    /// If `base_phys` is not 2 MiB-aligned, the pool aligns up to the next 2 MiB boundary and
    /// reserves only complete 2 MiB frames that fit strictly inside the caller's range.
    #[allow(dead_code)]
    pub fn new(base_phys: u64, count: usize) -> Self {
        let huge = HUGE_PAGE_SIZE as u64;
        let is_aligned = (base_phys & HUGE_PAGE_MASK) == 0;
        let aligned_base = if is_aligned {
            base_phys
        } else {
            match base_phys.checked_add(HUGE_PAGE_MASK) {
                Some(v) => v & !HUGE_PAGE_MASK,
                None => {
                    return Self {
                        base_phys: 0,
                        total_count: 0,
                        free_count: 0,
                        bitmap: Vec::new(),
                        next_hint: 0,
                    };
                }
            }
        };

        let raw_usable = if is_aligned {
            count
        } else {
            count.saturating_sub(1)
        };

        let max_by_addr = ((u64::MAX - aligned_base) / huge) as usize;
        let total_count = raw_usable.min(max_by_addr);

        if total_count == 0 {
            return Self {
                base_phys: aligned_base,
                total_count: 0,
                free_count: 0,
                bitmap: Vec::new(),
                next_hint: 0,
            };
        }

        let words = total_count.div_ceil(64);
        let mut bitmap = vec![0u64; words];
        let rem = total_count % 64;
        if rem != 0 {
            bitmap[words - 1] = u64::MAX << rem;
        }

        Self {
            base_phys: aligned_base,
            total_count,
            free_count: total_count,
            bitmap,
            next_hint: 0,
        }
    }

    /// Allocates one 2 MiB-aligned physical frame, or returns `None` when exhausted.
    #[allow(dead_code)]
    pub fn alloc(&mut self) -> Option<u64> {
        if self.free_count == 0 || self.bitmap.is_empty() {
            return None;
        }

        let words = self.bitmap.len();
        for step in 0..words {
            let word_idx = (self.next_hint + step) % words;
            let word = self.bitmap[word_idx];
            if word != u64::MAX {
                let bit = (!word).trailing_zeros() as usize;
                let slot = word_idx * 64 + bit;
                if slot >= self.total_count {
                    continue;
                }
                self.bitmap[word_idx] |= 1u64 << bit;
                self.free_count -= 1;
                self.next_hint = word_idx;
                let phys = self.base_phys + (slot as u64) * (HUGE_PAGE_SIZE as u64);
                return Some(phys);
            }
        }
        None
    }

    /// Releases a previously allocated 2 MiB physical frame.
    ///
    /// Returns `false` on unaligned addresses, out-of-range addresses, or double-free attempts.
    #[allow(dead_code)]
    pub fn free(&mut self, phys: u64) -> bool {
        if (phys & HUGE_PAGE_MASK) != 0 || phys < self.base_phys {
            return false;
        }
        let slot_u64 = (phys - self.base_phys) / (HUGE_PAGE_SIZE as u64);
        if slot_u64 >= self.total_count as u64 {
            return false;
        }
        let slot = slot_u64 as usize;
        let word_idx = slot / 64;
        let bit = slot % 64;
        let mask = 1u64 << bit;
        if (self.bitmap[word_idx] & mask) == 0 {
            return false;
        }
        self.bitmap[word_idx] &= !mask;
        self.free_count += 1;
        if word_idx < self.next_hint {
            self.next_hint = word_idx;
        }
        true
    }

    /// Returns the number of currently unallocated 2 MiB huge pages.
    #[allow(dead_code)]
    pub fn free_count(&self) -> usize {
        self.free_count
    }

    /// Returns the total number of 2 MiB huge pages managed by this pool.
    #[allow(dead_code)]
    pub fn total_count(&self) -> usize {
        self.total_count
    }

    /// Returns the 2 MiB-aligned base physical address of this pool.
    #[allow(dead_code)]
    pub fn base_phys(&self) -> u64 {
        self.base_phys
    }

    /// Returns the number of currently allocated 2 MiB huge pages.
    #[allow(dead_code)]
    pub fn used_count(&self) -> usize {
        self.total_count.saturating_sub(self.free_count)
    }
}

struct SelftestTotals {
    hits: u64,
    misses: u64,
    writebacks: u64,
    evictions: u64,
}

impl SelftestTotals {
    fn absorb(&mut self, stats: PageCacheStats) {
        self.hits += stats.hits;
        self.misses += stats.misses;
        self.writebacks += stats.writebacks;
        self.evictions += stats.evictions;
    }
}

fn fill_pattern(buf: &mut [u8; CACHE_PAGE_SIZE], seed: u32) {
    for (idx, byte) in buf.iter_mut().enumerate() {
        let mixed = seed
            .wrapping_mul(16_645_25)
            .wrapping_add((idx as u32).wrapping_mul(101_390_4223));
        *byte = ((mixed >> 24) ^ (mixed >> 16) ^ mixed) as u8;
    }
}

fn make_pattern_page(seed: u32) -> Box<[u8; CACHE_PAGE_SIZE]> {
    let mut page = alloc_zeroed_page();
    fill_pattern(&mut page, seed);
    page
}

struct MockDisk {
    pages: BTreeMap<PageKey, Box<[u8; CACHE_PAGE_SIZE]>>,
    read_calls: usize,
    write_calls: usize,
    write_log: Vec<PageKey>,
}

impl MockDisk {
    fn new() -> Self {
        Self {
            pages: BTreeMap::new(),
            read_calls: 0,
            write_calls: 0,
            write_log: Vec::new(),
        }
    }

    fn seed(&mut self, key: PageKey, page: Box<[u8; CACHE_PAGE_SIZE]>) {
        self.pages.insert(key, page);
    }

    fn read(&mut self, key: PageKey, out: &mut [u8; CACHE_PAGE_SIZE]) -> Result<(), &'static str> {
        self.read_calls += 1;
        match self.pages.get(&key) {
            Some(stored) => {
                out.copy_from_slice(&stored[..]);
                Ok(())
            }
            None => Err("mock disk: missing block"),
        }
    }

    fn write(&mut self, key: PageKey, data: &[u8; CACHE_PAGE_SIZE]) -> Result<(), &'static str> {
        self.write_calls += 1;
        self.write_log.push(key);
        let mut page = alloc_zeroed_page();
        page.copy_from_slice(data);
        self.pages.insert(key, page);
        Ok(())
    }
}

fn selftest_miss_hit_and_readahead(totals: &mut SelftestTotals) -> bool {
    let disk = RefCell::new(MockDisk::new());
    for idx in 0..24u64 {
        disk.borrow_mut()
            .seed(PageKey::new(1, idx), make_pattern_page(100 + idx as u32));
    }

    let mut cache = PageCache::new(DEFAULT_CACHE_CAPACITY);
    let mut read_fn = |key: PageKey, out: &mut [u8; CACHE_PAGE_SIZE]| disk.borrow_mut().read(key, out);
    let mut write_fn = |key: PageKey, data: &[u8; CACHE_PAGE_SIZE]| disk.borrow_mut().write(key, data);

    // 1. Miss -> Hit verification.
    let k0 = PageKey::new(1, 0);
    let expected0 = make_pattern_page(100);
    let Ok(first_read) = cache.read_page(k0, &mut read_fn, &mut write_fn) else {
        return false;
    };
    if first_read[..] != expected0[..] || disk.borrow().read_calls != 1 {
        return false;
    }
    let Ok(second_read) = cache.read_page(k0, &mut read_fn, &mut write_fn) else {
        return false;
    };
    if second_read[..] != expected0[..] || disk.borrow().read_calls != 1 {
        return false;
    }
    let st = cache.stats();
    if st.hits != 1 || st.misses != 1 || st.resident_pages != 1 {
        return false;
    }

    // 2. Sequential read-ahead verification + already-resident skip + bounded window.
    let loaded = cache.read_ahead(PageKey::new(1, 10), 4, &mut read_fn, &mut write_fn);
    if loaded != 4 || disk.borrow().read_calls != 5 {
        return false;
    }
    let duplicate_ra = cache.read_ahead(PageKey::new(1, 10), 4, &mut read_fn, &mut write_fn);
    if duplicate_ra != 0 || disk.borrow().read_calls != 5 {
        return false;
    }
    for idx in 10..14u64 {
        let expected = make_pattern_page(100 + idx as u32);
        let Ok(page) = cache.read_page(PageKey::new(1, idx), &mut read_fn, &mut write_fn) else {
            return false;
        };
        if page[..] != expected[..] {
            return false;
        }
    }
    if disk.borrow().read_calls != 5 || disk.borrow().write_calls != 0 {
        return false;
    }

    // Window capping check: requesting 32 pages caps at MAX_READAHEAD_WINDOW (16).
    let mut small_cache = PageCache::new(32);
    let capped = small_cache.read_ahead(PageKey::new(1, 0), 32, &mut read_fn, &mut write_fn);
    if capped != MAX_READAHEAD_WINDOW {
        return false;
    }

    let final_st = cache.stats();
    if final_st.hits != 5 || final_st.misses != 1 || final_st.readaheads != 4 {
        return false;
    }
    totals.absorb(final_st);
    true
}

fn selftest_writeback_coalesce_and_elevator(totals: &mut SelftestTotals) -> bool {
    let disk = RefCell::new(MockDisk::new());
    let mut cache = PageCache::new(16);

    let mut read_fn = |key: PageKey, out: &mut [u8; CACHE_PAGE_SIZE]| disk.borrow_mut().read(key, out);
    let mut write_fn = |key: PageKey, data: &[u8; CACHE_PAGE_SIZE]| disk.borrow_mut().write(key, data);

    let p_d2_5 = make_pattern_page(205);
    let p_d1_9 = make_pattern_page(109);
    let p_d1_2_v1 = make_pattern_page(102);
    let p_d1_2_v2 = make_pattern_page(999);
    let p_d2_1 = make_pattern_page(201);

    // Out-of-order dirty writes across two devices plus coalesced overwrite of (1, 2).
    if cache
        .write_page(PageKey::new(2, 5), &p_d2_5, &mut write_fn)
        .is_err()
        || cache
            .write_page(PageKey::new(1, 9), &p_d1_9, &mut write_fn)
            .is_err()
        || cache
            .write_page(PageKey::new(1, 2), &p_d1_2_v1, &mut write_fn)
            .is_err()
        || cache
            .write_page(PageKey::new(2, 1), &p_d2_1, &mut write_fn)
            .is_err()
        || cache
            .write_page(PageKey::new(1, 2), &p_d1_2_v2, &mut write_fn)
            .is_err()
    {
        return false;
    }

    // All writes must be deferred in RAM and coalesced to 4 dirty pages.
    let pre_flush = cache.stats();
    if pre_flush.dirty_pages != 4
        || pre_flush.writebacks != 0
        || !disk.borrow().write_log.is_empty()
    {
        return false;
    }

    // Reading the coalesced dirty page must hit RAM and return v2.
    let Ok(coalesced) = cache.read_page(PageKey::new(1, 2), &mut read_fn, &mut write_fn) else {
        return false;
    };
    if coalesced[..] != p_d1_2_v2[..] {
        return false;
    }

    // Device-scoped elevator flush for dev_id=1: must emit [(1, 2), (1, 9)].
    let Ok(dev1_flushed) = cache.flush_dirty(Some(1), &mut write_fn) else {
        return false;
    };
    {
        let d = disk.borrow();
        if dev1_flushed != 2
            || d.write_log.len() != 2
            || d.write_log[0] != PageKey::new(1, 2)
            || d.write_log[1] != PageKey::new(1, 9)
        {
            return false;
        }
    }
    if cache.stats().dirty_pages != 2 {
        return false;
    }

    // Global elevator flush for remaining dirty pages: must emit [(2, 1), (2, 5)].
    let Ok(rem_flushed) = cache.flush_dirty(None, &mut write_fn) else {
        return false;
    };
    {
        let d = disk.borrow();
        if rem_flushed != 2
            || d.write_log.len() != 4
            || d.write_log[2] != PageKey::new(2, 1)
            || d.write_log[3] != PageKey::new(2, 5)
        {
            return false;
        }

        // Backing store must contain exact coalesced bytes.
        let Some(saved_1_2) = d.pages.get(&PageKey::new(1, 2)) else {
            return false;
        };
        let Some(saved_2_5) = d.pages.get(&PageKey::new(2, 5)) else {
            return false;
        };
        if saved_1_2[..] != p_d1_2_v2[..] || saved_2_5[..] != p_d2_5[..] {
            return false;
        }
    }

    let final_st = cache.stats();
    if final_st.dirty_pages != 0 || final_st.writebacks != 4 {
        return false;
    }
    totals.absorb(final_st);
    true
}

fn selftest_lru_pinned_dirty_eviction_and_invalidate(totals: &mut SelftestTotals) -> bool {
    let disk = RefCell::new(MockDisk::new());
    for idx in 0..6u64 {
        disk.borrow_mut()
            .seed(PageKey::new(0, idx), make_pattern_page(300 + idx as u32));
    }
    disk.borrow_mut()
        .seed(PageKey::new(7, 0), make_pattern_page(700));

    let mut cache = PageCache::new(3);
    let mut read_fn = |key: PageKey, out: &mut [u8; CACHE_PAGE_SIZE]| disk.borrow_mut().read(key, out);
    let mut write_fn = |key: PageKey, data: &[u8; CACHE_PAGE_SIZE]| disk.borrow_mut().write(key, data);

    let k0 = PageKey::new(0, 0);
    let k1 = PageKey::new(0, 1);
    let k2 = PageKey::new(0, 2);
    let k3 = PageKey::new(0, 3);
    let k4 = PageKey::new(0, 4);
    let k_dev7 = PageKey::new(7, 0);

    // Populate 3 slots: k0 (oldest, pinned), k1 (2nd oldest, dirty), k2 (newest, clean).
    if cache.read_page(k0, &mut read_fn, &mut write_fn).is_err() {
        return false;
    }
    if !cache.pin(k0) || cache.pin(PageKey::new(9, 9)) {
        return false;
    }
    let dirty_k1 = make_pattern_page(888);
    if cache.write_page(k1, &dirty_k1, &mut write_fn).is_err() {
        return false;
    }
    if cache.read_page(k2, &mut read_fn, &mut write_fn).is_err() {
        return false;
    }

    // Loading k3 must skip pinned k0 and evict dirty k1, auto-flushing k1 to disk!
    if cache.read_page(k3, &mut read_fn, &mut write_fn).is_err() {
        return false;
    }
    {
        let d = disk.borrow();
        if d.write_log.len() != 1 || d.write_log[0] != k1 {
            return false;
        }
        let Some(persisted_k1) = d.pages.get(&k1) else {
            return false;
        };
        if persisted_k1[..] != dirty_k1[..] {
            return false;
        }
    }
    if !cache.contains(k0) || cache.contains(k1) || !cache.contains(k2) || !cache.contains(k3) {
        return false;
    }

    // Pin remaining two pages -> cache is 100% pinned -> loading k4 must fail cleanly.
    if !cache.pin(k2) || !cache.pin(k3) {
        return false;
    }
    if cache.stats().pinned_pages != 3 {
        return false;
    }
    if cache.read_page(k4, &mut read_fn, &mut write_fn).is_ok() {
        return false;
    }

    // Unpin k0 (and confirm double-unpin returns false), then admit k_dev7 by evicting k0.
    if !cache.unpin(k0) || cache.unpin(k0) {
        return false;
    }
    if cache.read_page(k_dev7, &mut read_fn, &mut write_fn).is_err() {
        return false;
    }
    if cache.contains(k0) || !cache.contains(k_dev7) {
        return false;
    }

    // Invalidate device 0 -> removes k2 and k3 (both pinned), keeps k_dev7 intact.
    let invalidated = cache.invalidate_device(0);
    let post_inv = cache.stats();
    if invalidated != 2
        || post_inv.resident_pages != 1
        || post_inv.pinned_pages != 0
        || post_inv.dirty_pages != 0
        || !cache.contains(k_dev7)
    {
        return false;
    }

    totals.absorb(post_inv);
    true
}

fn selftest_crc32_integrity(totals: &mut SelftestTotals) -> bool {
    // Standard IEEE 802.3 check value for ASCII "123456789".
    if crc32_ieee(b"123456789") != 0xCBF4_3926 {
        return false;
    }

    let disk = RefCell::new(MockDisk::new());
    let mut cache = PageCache::new(4);
    let mut read_fn = |_k: PageKey, _out: &mut [u8; CACHE_PAGE_SIZE]| Err("unexpected read");
    let mut write_fn = |k: PageKey, data: &[u8; CACHE_PAGE_SIZE]| disk.borrow_mut().write(k, data);

    let key = PageKey::new(3, 42);
    let page = make_pattern_page(4242);
    let expected_crc = crc32_ieee(&page[..]);

    if cache.write_page(key, &page, &mut write_fn).is_err() {
        return false;
    }
    if cache.page_crc32(key) != Some(expected_crc) {
        return false;
    }
    if cache.verify_integrity() != Ok(1) {
        return false;
    }

    // Inject a single-bit RAM corruption and prove read_page, flush_dirty, and verify_integrity
    // all reject the corrupted page without writing bad bytes to backing storage.
    if let Some(entry) = cache.entries.get_mut(&key) {
        entry.data[17] ^= 0x01;
    } else {
        return false;
    }
    if cache.verify_integrity() != Err(key) {
        return false;
    }
    if cache.read_page(key, &mut read_fn, &mut write_fn).is_ok() {
        return false;
    }
    if cache.flush_dirty(None, &mut write_fn).is_ok() || disk.borrow().write_calls != 0 {
        return false;
    }

    totals.absorb(cache.stats());
    true
}

fn selftest_huge_page_pool() -> bool {
    let base = 0x0040_0000u64; // 4 MiB (2 MiB aligned)
    let mut pool = HugePagePool::new(base, 4);
    if pool.total_count() != 4 || pool.free_count() != 4 || pool.base_phys() != base {
        return false;
    }

    let mut addrs = [0u64; 4];
    for slot in &mut addrs {
        let Some(addr) = pool.alloc() else {
            return false;
        };
        if (addr & HUGE_PAGE_MASK) != 0 {
            return false;
        }
        *slot = addr;
    }
    if pool.free_count() != 0 || pool.used_count() != 4 || pool.alloc().is_some() {
        return false;
    }

    // Verify all allocated addresses are distinct and inside [base, base + 4 * 2 MiB).
    let end = base + 4 * (HUGE_PAGE_SIZE as u64);
    for i in 0..4 {
        if addrs[i] < base || addrs[i] >= end {
            return false;
        }
        for j in (i + 1)..4 {
            if addrs[i] == addrs[j] {
                return false;
            }
        }
    }

    // Reject unaligned and out-of-range frees.
    if pool.free(addrs[0] + 4096)
        || pool.free(base - (HUGE_PAGE_SIZE as u64))
        || pool.free(end)
    {
        return false;
    }

    // Free once succeeds, double-free fails, re-alloc reclaims exact 2 MiB frame.
    if !pool.free(addrs[2]) || pool.free_count() != 1 {
        return false;
    }
    if pool.free(addrs[2]) || pool.free_count() != 1 {
        return false;
    }
    if pool.alloc() != Some(addrs[2]) || pool.free_count() != 0 {
        return false;
    }

    // Unaligned physical base must align up and stay strictly within caller's range.
    let mut unaligned = HugePagePool::new(0x0040_1000, 4);
    if unaligned.base_phys() != 0x0060_0000 || unaligned.total_count() != 3 {
        return false;
    }
    let Some(first_aligned) = unaligned.alloc() else {
        return false;
    };
    if first_aligned != 0x0060_0000 || (first_aligned & HUGE_PAGE_MASK) != 0 {
        return false;
    }
    true
}

/// Runs the unified page cache, dirty writeback elevator, CRC32 integrity, and 2 MiB
/// `HugePagePool` self-test suite.
///
/// Emits `[wmos] pagecache selftest ok hits=... misses=... writebacks=... evictions=... huge2m=ok`
/// on full pass.
#[allow(dead_code)]
pub fn pagecache_selftest() -> bool {
    let mut totals = SelftestTotals {
        hits: 0,
        misses: 0,
        writebacks: 0,
        evictions: 0,
    };

    if !selftest_miss_hit_and_readahead(&mut totals) {
        return false;
    }
    if !selftest_writeback_coalesce_and_elevator(&mut totals) {
        return false;
    }
    if !selftest_lru_pinned_dirty_eviction_and_invalidate(&mut totals) {
        return false;
    }
    if !selftest_crc32_integrity(&mut totals) {
        return false;
    }
    if !selftest_huge_page_pool() {
        return false;
    }

    crate::serial_println!(
        "[wmos] pagecache selftest ok hits={} misses={} writebacks={} evictions={} huge2m=ok",
        totals.hits,
        totals.misses,
        totals.writebacks,
        totals.evictions
    );
    true
}

// ============================================================================
// v81.0.0 Pillar 1b: 2 GiB RAM-Proportional 16-Stripe Sharded Unified Page Cache
// ============================================================================

/// Computes the RAM-proportional unified page-cache capacity in 4 KiB pages.
///
/// Scales smoothly at 25% of physical RAM above `128 MiB`, clamped between
/// [`DEFAULT_CACHE_CAPACITY`] (`64` pages = `256 KiB`) on tiny VMs (`<= 128 MiB`) and
/// [`MAX_DYNAMIC_PAGECACHE_PAGES`] (`524,288` pages = `2 GiB`) on `>= 8 GiB` machines.
#[allow(dead_code)]
pub fn compute_ram_proportional_cache_pages(total_ram_bytes: u64) -> usize {
    if total_ram_bytes <= TINY_VM_RAM_THRESHOLD_BYTES {
        return DEFAULT_CACHE_CAPACITY;
    }
    let quarter_ram_bytes = total_ram_bytes / 4;
    let scaled_pages = quarter_ram_bytes / (CACHE_PAGE_SIZE as u64);
    scaled_pages.clamp(
        DEFAULT_CACHE_CAPACITY as u64,
        MAX_DYNAMIC_PAGECACHE_PAGES as u64,
    ) as usize
}

/// Computes the 16-way SMP hash stripe index (`0..16`) for `(dev_id, page_idx)` using
/// `((dev_id as u64 * 0x9E37_79B9) ^ (page_idx >> 2)) & 15`.
#[allow(dead_code)]
#[inline]
pub const fn pagecache_stripe_index(key: PageKey) -> usize {
    ((((key.dev_id as u64).wrapping_mul(0x9E37_79B9)) ^ (key.page_idx >> 2)) & 15) as usize
}

/// Per-stream sequential access tracker entry inside [`AdaptiveReadaheadState`].
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReadaheadStreamEntry {
    pub last_page_idx: u64,
    pub sequential_hits: u32,
    pub window_pages: usize,
    pub last_tick: u64,
}

/// Adaptive sequential read-ahead state machine tracking consecutive sequential page hits
/// per `(dev_id, inode_hint)` stream and scaling the read-ahead window `4 -> 8 -> 16 -> 32 -> 64`
/// pages while collapsing immediately to `0` on any random seek.
#[allow(dead_code)]
pub struct AdaptiveReadaheadState {
    streams: BTreeMap<(u32, u64), ReadaheadStreamEntry>,
    clock: u64,
}

impl Default for AdaptiveReadaheadState {
    fn default() -> Self {
        Self::new()
    }
}

impl AdaptiveReadaheadState {
    /// Creates an empty adaptive read-ahead tracker.
    #[allow(dead_code)]
    pub const fn new() -> Self {
        Self {
            streams: BTreeMap::new(),
            clock: 0,
        }
    }

    fn next_tick(&mut self) -> u64 {
        self.clock = self.clock.wrapping_add(1);
        self.clock
    }

    fn evict_oldest_stream_if_full(&mut self) {
        if self.streams.len() < MAX_TRACKED_READAHEAD_STREAMS {
            return;
        }
        let oldest_key = self
            .streams
            .iter()
            .min_by_key(|(_, entry)| entry.last_tick)
            .map(|(&k, _)| k);
        if let Some(k) = oldest_key {
            self.streams.remove(&k);
        }
    }

    /// Observes a read at `(dev_id, inode_hint, page_idx)` and returns the updated adaptive
    /// read-ahead window (`0`, or `4 -> 8 -> 16 -> 32 -> 64` on consecutive sequential hits).
    #[allow(dead_code)]
    pub fn observe_access(&mut self, dev_id: u32, inode_hint: u64, page_idx: u64) -> usize {
        let tick = self.next_tick();
        let stream_key = (dev_id, inode_hint);

        if let Some(entry) = self.streams.get_mut(&stream_key) {
            entry.last_tick = tick;
            if page_idx == entry.last_page_idx {
                return entry.window_pages;
            }
            if Some(page_idx) == entry.last_page_idx.checked_add(1) {
                entry.last_page_idx = page_idx;
                entry.sequential_hits = entry.sequential_hits.saturating_add(1);
                let shift = (entry.sequential_hits - 1).min(4);
                let scaled = (MIN_ADAPTIVE_READAHEAD_WINDOW << shift)
                    .min(MAX_ADAPTIVE_READAHEAD_WINDOW);
                entry.window_pages = scaled;
                return scaled;
            }
            // Random seek: collapse window and consecutive counter immediately.
            entry.last_page_idx = page_idx;
            entry.sequential_hits = 0;
            entry.window_pages = 0;
            return 0;
        }

        self.evict_oldest_stream_if_full();
        self.streams.insert(
            stream_key,
            ReadaheadStreamEntry {
                last_page_idx: page_idx,
                sequential_hits: 0,
                window_pages: 0,
                last_tick: tick,
            },
        );
        0
    }

    /// Returns the active read-ahead window (`0` or `4..=64`) for `(dev_id, inode_hint)`.
    #[allow(dead_code)]
    pub fn current_window(&self, dev_id: u32, inode_hint: u64) -> usize {
        self.streams
            .get(&(dev_id, inode_hint))
            .map(|e| e.window_pages)
            .unwrap_or(0)
    }

    /// Returns the consecutive sequential hit count for `(dev_id, inode_hint)`.
    #[allow(dead_code)]
    pub fn sequential_hits(&self, dev_id: u32, inode_hint: u64) -> u32 {
        self.streams
            .get(&(dev_id, inode_hint))
            .map(|e| e.sequential_hits)
            .unwrap_or(0)
    }

    /// Drops all tracked read-ahead streams for `dev_id`.
    #[allow(dead_code)]
    pub fn invalidate_device(&mut self, dev_id: u32) {
        self.streams.retain(|&(d, _), _| d != dev_id);
    }

    /// Clears all tracked read-ahead streams.
    #[allow(dead_code)]
    pub fn clear(&mut self) {
        self.streams.clear();
        self.clock = 0;
    }
}

struct CacheStripe {
    entries: BTreeMap<PageKey, CacheEntry>,
}

impl CacheStripe {
    const fn new() -> Self {
        Self {
            entries: BTreeMap::new(),
        }
    }

    fn select_lru_victim(&self) -> Option<PageKey> {
        let mut victim: Option<(u64, PageKey)> = None;
        for (&key, entry) in &self.entries {
            if entry.pin_count > 0 {
                continue;
            }
            let candidate = (entry.last_access, key);
            match victim {
                None => victim = Some(candidate),
                Some(best) if candidate < best => victim = Some(candidate),
                Some(_) => {}
            }
        }
        victim.map(|(_, key)| key)
    }
}

/// 16-stripe SMP-sharded unified 4 KiB page cache scaling up to 2 GiB (`524,288` pages),
/// equipped with per-inode adaptive sequential read-ahead (`4 -> 64` pages), background
/// high/low watermark block-elevator dirty writeback, and IEEE 802.3 CRC-32 bit-rot protection.
#[allow(dead_code)]
pub struct ShardedUnifiedPageCache {
    stripes: [TicketSpinLock<CacheStripe>; SHARDED_PAGECACHE_STRIPES],
    ra_state: TicketSpinLock<AdaptiveReadaheadState>,
    capacity: AtomicUsize,
    resident_pages: AtomicUsize,
    dirty_pages: AtomicUsize,
    pinned_pages: AtomicUsize,
    access_clock: AtomicU64,
    hits: AtomicU64,
    misses: AtomicU64,
    writebacks: AtomicU64,
    evictions: AtomicU64,
    readaheads: AtomicU64,
}

impl Default for ShardedUnifiedPageCache {
    fn default() -> Self {
        Self::new(DEFAULT_CACHE_CAPACITY)
    }
}

impl ShardedUnifiedPageCache {
    /// Const-constructible constructor for static global page-cache instances.
    #[allow(dead_code)]
    pub const fn new_const(capacity: usize) -> Self {
        let capped = if capacity > MAX_DYNAMIC_PAGECACHE_PAGES {
            MAX_DYNAMIC_PAGECACHE_PAGES
        } else {
            capacity
        };
        Self {
            stripes: [
                TicketSpinLock::with_level(CacheStripe::new(), LOCK_LEVEL_UNORDERED, "pc_stripe_0"),
                TicketSpinLock::with_level(CacheStripe::new(), LOCK_LEVEL_UNORDERED, "pc_stripe_1"),
                TicketSpinLock::with_level(CacheStripe::new(), LOCK_LEVEL_UNORDERED, "pc_stripe_2"),
                TicketSpinLock::with_level(CacheStripe::new(), LOCK_LEVEL_UNORDERED, "pc_stripe_3"),
                TicketSpinLock::with_level(CacheStripe::new(), LOCK_LEVEL_UNORDERED, "pc_stripe_4"),
                TicketSpinLock::with_level(CacheStripe::new(), LOCK_LEVEL_UNORDERED, "pc_stripe_5"),
                TicketSpinLock::with_level(CacheStripe::new(), LOCK_LEVEL_UNORDERED, "pc_stripe_6"),
                TicketSpinLock::with_level(CacheStripe::new(), LOCK_LEVEL_UNORDERED, "pc_stripe_7"),
                TicketSpinLock::with_level(CacheStripe::new(), LOCK_LEVEL_UNORDERED, "pc_stripe_8"),
                TicketSpinLock::with_level(CacheStripe::new(), LOCK_LEVEL_UNORDERED, "pc_stripe_9"),
                TicketSpinLock::with_level(CacheStripe::new(), LOCK_LEVEL_UNORDERED, "pc_stripe_a"),
                TicketSpinLock::with_level(CacheStripe::new(), LOCK_LEVEL_UNORDERED, "pc_stripe_b"),
                TicketSpinLock::with_level(CacheStripe::new(), LOCK_LEVEL_UNORDERED, "pc_stripe_c"),
                TicketSpinLock::with_level(CacheStripe::new(), LOCK_LEVEL_UNORDERED, "pc_stripe_d"),
                TicketSpinLock::with_level(CacheStripe::new(), LOCK_LEVEL_UNORDERED, "pc_stripe_e"),
                TicketSpinLock::with_level(CacheStripe::new(), LOCK_LEVEL_UNORDERED, "pc_stripe_f"),
            ],
            ra_state: TicketSpinLock::with_level(
                AdaptiveReadaheadState::new(),
                LOCK_LEVEL_UNORDERED,
                "pc_adaptive_ra",
            ),
            capacity: AtomicUsize::new(capped),
            resident_pages: AtomicUsize::new(0),
            dirty_pages: AtomicUsize::new(0),
            pinned_pages: AtomicUsize::new(0),
            access_clock: AtomicU64::new(0),
            hits: AtomicU64::new(0),
            misses: AtomicU64::new(0),
            writebacks: AtomicU64::new(0),
            evictions: AtomicU64::new(0),
            readaheads: AtomicU64::new(0),
        }
    }

    /// Creates a new 16-stripe sharded unified page cache bounded to `capacity` 4 KiB pages
    /// (clamped to [`MAX_DYNAMIC_PAGECACHE_PAGES`]).
    #[allow(dead_code)]
    pub fn new(capacity: usize) -> Self {
        Self::new_const(capacity)
    }

    /// Creates a new 16-stripe sharded unified page cache sized proportionally to `total_ram_bytes`.
    #[allow(dead_code)]
    pub fn from_ram_bytes(total_ram_bytes: u64) -> Self {
        Self::new(compute_ram_proportional_cache_pages(total_ram_bytes))
    }

    /// Returns the hash stripe index (`0..16`) for `key`.
    #[allow(dead_code)]
    #[inline]
    pub const fn stripe_index(key: PageKey) -> usize {
        pagecache_stripe_index(key)
    }

    /// Returns the configured maximum resident page capacity.
    #[allow(dead_code)]
    #[inline]
    pub fn capacity(&self) -> usize {
        self.capacity.load(Ordering::Acquire)
    }

    /// Updates the maximum resident page budget (clamped to [`MAX_DYNAMIC_PAGECACHE_PAGES`]).
    #[allow(dead_code)]
    pub fn set_capacity(&self, new_capacity: usize) {
        let capped = new_capacity.min(MAX_DYNAMIC_PAGECACHE_PAGES);
        self.capacity.store(capped, Ordering::Release);
    }

    /// Returns the current per-stripe resident page distribution across all 16 stripes.
    #[allow(dead_code)]
    pub fn stripe_resident_counts(&self) -> [usize; SHARDED_PAGECACHE_STRIPES] {
        let mut out = [0usize; SHARDED_PAGECACHE_STRIPES];
        for (idx, stripe_lock) in self.stripes.iter().enumerate() {
            out[idx] = stripe_lock.lock().entries.len();
        }
        out
    }

    #[inline]
    fn next_tick(&self) -> u64 {
        self.access_clock
            .fetch_add(1, Ordering::Relaxed)
            .wrapping_add(1)
    }

    fn has_any_evictable_page(&self, preferred_stripe: usize) -> bool {
        for offset in 0..SHARDED_PAGECACHE_STRIPES {
            let idx = (preferred_stripe + offset) & 15;
            let stripe = self.stripes[idx].lock();
            if stripe.select_lru_victim().is_some() {
                return true;
            }
        }
        false
    }

    fn evict_one_preferring<W>(
        &self,
        preferred_stripe: usize,
        write_fn: &mut W,
    ) -> Result<(), &'static str>
    where
        W: FnMut(PageKey, &[u8; CACHE_PAGE_SIZE]) -> Result<(), &'static str>,
    {
        for offset in 0..SHARDED_PAGECACHE_STRIPES {
            let idx = (preferred_stripe + offset) & 15;
            let dirty_victim = {
                let mut stripe = self.stripes[idx].lock();
                let Some(victim_key) = stripe.select_lru_victim() else {
                    continue;
                };
                let is_dirty = match stripe.entries.get(&victim_key) {
                    Some(entry) => {
                        if entry.dirty {
                            if crc32_ieee(&entry.data[..]) != entry.crc32 {
                                return Err("pagecache: dirty victim crc32 integrity mismatch");
                            }
                            true
                        } else {
                            false
                        }
                    }
                    None => continue,
                };

                let Some(removed) = stripe.entries.remove(&victim_key) else {
                    continue;
                };
                self.resident_pages.fetch_sub(1, Ordering::AcqRel);
                if removed.pin_count > 0 {
                    self.pinned_pages.fetch_sub(1, Ordering::AcqRel);
                }
                if !is_dirty {
                    self.evictions.fetch_add(1, Ordering::Relaxed);
                    return Ok(());
                }
                self.dirty_pages.fetch_sub(1, Ordering::AcqRel);
                (victim_key, removed)
            };

            let (victim_key, removed_entry) = dirty_victim;
            if let Err(e) = write_fn(victim_key, &removed_entry.data) {
                let mut stripe = self.stripes[idx].lock();
                if !stripe.entries.contains_key(&victim_key) {
                    if removed_entry.dirty {
                        self.dirty_pages.fetch_add(1, Ordering::AcqRel);
                    }
                    if removed_entry.pin_count > 0 {
                        self.pinned_pages.fetch_add(1, Ordering::AcqRel);
                    }
                    self.resident_pages.fetch_add(1, Ordering::AcqRel);
                    stripe.entries.insert(victim_key, removed_entry);
                }
                return Err(e);
            }

            self.writebacks.fetch_add(1, Ordering::Relaxed);
            self.evictions.fetch_add(1, Ordering::Relaxed);
            return Ok(());
        }

        Err("pagecache: all resident pages are pinned")
    }

    /// Reads a 4 KiB page into `out` from the sharded cache on hit, or loads via `read_fn` on miss.
    ///
    /// No stripe spinlock is held while invoking `read_fn` or `write_fn`.
    #[allow(dead_code)]
    pub fn read_page_into<R, W>(
        &self,
        key: PageKey,
        out: &mut [u8; CACHE_PAGE_SIZE],
        read_fn: &mut R,
        write_fn: &mut W,
    ) -> Result<(), &'static str>
    where
        R: FnMut(PageKey, &mut [u8; CACHE_PAGE_SIZE]) -> Result<(), &'static str>,
        W: FnMut(PageKey, &[u8; CACHE_PAGE_SIZE]) -> Result<(), &'static str>,
    {
        let s_idx = pagecache_stripe_index(key);
        {
            let mut stripe = self.stripes[s_idx].lock();
            if let Some(entry) = stripe.entries.get_mut(&key) {
                if crc32_ieee(&entry.data[..]) != entry.crc32 {
                    return Err("pagecache: resident page crc32 integrity mismatch");
                }
                entry.last_access = self.next_tick();
                out.copy_from_slice(&entry.data[..]);
                self.hits.fetch_add(1, Ordering::Relaxed);
                return Ok(());
            }
        }

        self.misses.fetch_add(1, Ordering::Relaxed);

        let cap = self.capacity();
        if cap == 0 {
            read_fn(key, out)?;
            return Ok(());
        }

        if self.resident_pages.load(Ordering::Acquire) >= cap && !self.has_any_evictable_page(s_idx)
        {
            return Err("pagecache: all resident pages are pinned");
        }

        let mut page = alloc_zeroed_page();
        read_fn(key, &mut page)?;

        while self.resident_pages.load(Ordering::Acquire) >= cap {
            {
                let stripe = self.stripes[s_idx].lock();
                if stripe.entries.contains_key(&key) {
                    break;
                }
            }
            self.evict_one_preferring(s_idx, write_fn)?;
        }

        let crc32 = crc32_ieee(&page[..]);
        let tick = self.next_tick();
        let mut stripe = self.stripes[s_idx].lock();
        if let Some(existing) = stripe.entries.get_mut(&key) {
            if crc32_ieee(&existing.data[..]) != existing.crc32 {
                return Err("pagecache: resident page crc32 integrity mismatch");
            }
            existing.last_access = tick;
            out.copy_from_slice(&existing.data[..]);
            return Ok(());
        }

        out.copy_from_slice(&page[..]);
        stripe.entries.insert(
            key,
            CacheEntry {
                data: page,
                crc32,
                dirty: false,
                pin_count: 0,
                last_access: tick,
            },
        );
        self.resident_pages.fetch_add(1, Ordering::AcqRel);
        Ok(())
    }

    /// Reads a 4 KiB page by value from the sharded cache on hit, or loads via `read_fn` on miss.
    #[allow(dead_code)]
    pub fn read_page<R, W>(
        &self,
        key: PageKey,
        read_fn: &mut R,
        write_fn: &mut W,
    ) -> Result<[u8; CACHE_PAGE_SIZE], &'static str>
    where
        R: FnMut(PageKey, &mut [u8; CACHE_PAGE_SIZE]) -> Result<(), &'static str>,
        W: FnMut(PageKey, &[u8; CACHE_PAGE_SIZE]) -> Result<(), &'static str>,
    {
        let mut out = [0u8; CACHE_PAGE_SIZE];
        self.read_page_into(key, &mut out, read_fn, write_fn)?;
        Ok(out)
    }

    /// Prefetches up to `count` sequential pages starting at `start`, capped by
    /// [`MAX_ADAPTIVE_READAHEAD_WINDOW`] (`64` pages) and unpinned cache capacity.
    #[allow(dead_code)]
    pub fn read_ahead<R, W>(
        &self,
        start: PageKey,
        count: usize,
        read_fn: &mut R,
        write_fn: &mut W,
    ) -> usize
    where
        R: FnMut(PageKey, &mut [u8; CACHE_PAGE_SIZE]) -> Result<(), &'static str>,
        W: FnMut(PageKey, &[u8; CACHE_PAGE_SIZE]) -> Result<(), &'static str>,
    {
        let cap = self.capacity();
        if cap == 0 || count == 0 {
            return 0;
        }

        let max_scan = count.min(MAX_ADAPTIVE_READAHEAD_WINDOW);
        let max_admit = cap.saturating_sub(self.pinned_pages.load(Ordering::Acquire));
        if max_admit == 0 {
            return 0;
        }

        let mut loaded = 0usize;
        for offset in 0..max_scan {
            if loaded >= max_admit {
                break;
            }
            let Some(page_idx) = start.page_idx.checked_add(offset as u64) else {
                break;
            };
            let key = PageKey::new(start.dev_id, page_idx);
            let s_idx = pagecache_stripe_index(key);
            {
                let stripe = self.stripes[s_idx].lock();
                if stripe.entries.contains_key(&key) {
                    continue;
                }
            }

            if self.resident_pages.load(Ordering::Acquire) >= cap
                && !self.has_any_evictable_page(s_idx)
            {
                break;
            }

            let mut page = alloc_zeroed_page();
            if read_fn(key, &mut page).is_err() {
                break;
            }

            let mut evicted_ok = true;
            while self.resident_pages.load(Ordering::Acquire) >= cap {
                if self.stripes[s_idx].lock().entries.contains_key(&key) {
                    break;
                }
                if self.evict_one_preferring(s_idx, write_fn).is_err() {
                    evicted_ok = false;
                    break;
                }
            }
            if !evicted_ok {
                break;
            }

            let crc32 = crc32_ieee(&page[..]);
            let tick = self.next_tick();
            let mut stripe = self.stripes[s_idx].lock();
            if !stripe.entries.contains_key(&key) {
                stripe.entries.insert(
                    key,
                    CacheEntry {
                        data: page,
                        crc32,
                        dirty: false,
                        pin_count: 0,
                        last_access: tick,
                    },
                );
                self.resident_pages.fetch_add(1, Ordering::AcqRel);
                self.readaheads.fetch_add(1, Ordering::Relaxed);
                loaded += 1;
            }
        }
        loaded
    }

    /// Reads `key` into `out`, updates [`AdaptiveReadaheadState`] for `(key.dev_id, inode_hint)`,
    /// and prefetches `window` sequential lookahead pages (`4 -> 8 -> 16 -> 32 -> 64`, or `0` on
    /// random seek). Returns `(window_pages, newly_prefetched_pages)`.
    #[allow(dead_code)]
    pub fn read_page_adaptive_into<R, W>(
        &self,
        key: PageKey,
        inode_hint: u64,
        out: &mut [u8; CACHE_PAGE_SIZE],
        read_fn: &mut R,
        write_fn: &mut W,
    ) -> Result<(usize, usize), &'static str>
    where
        R: FnMut(PageKey, &mut [u8; CACHE_PAGE_SIZE]) -> Result<(), &'static str>,
        W: FnMut(PageKey, &[u8; CACHE_PAGE_SIZE]) -> Result<(), &'static str>,
    {
        self.read_page_into(key, out, read_fn, write_fn)?;
        let window = self
            .ra_state
            .lock()
            .observe_access(key.dev_id, inode_hint, key.page_idx);
        let prefetched = if window > 0 {
            if let Some(next_idx) = key.page_idx.checked_add(1) {
                self.read_ahead(PageKey::new(key.dev_id, next_idx), window, read_fn, write_fn)
            } else {
                0
            }
        } else {
            0
        };
        Ok((window, prefetched))
    }

    /// Returns the active adaptive read-ahead window (`0` or `4..=64`) for `(dev_id, inode_hint)`.
    #[allow(dead_code)]
    pub fn readahead_window(&self, dev_id: u32, inode_hint: u64) -> usize {
        self.ra_state.lock().current_window(dev_id, inode_hint)
    }

    /// Writes a 4 KiB page into its target stripe, tagging it dirty with IEEE CRC-32 and
    /// deferring disk writeback until eviction or watermark flush.
    #[allow(dead_code)]
    pub fn write_page<W>(
        &self,
        key: PageKey,
        data: &[u8; CACHE_PAGE_SIZE],
        write_fn: &mut W,
    ) -> Result<(), &'static str>
    where
        W: FnMut(PageKey, &[u8; CACHE_PAGE_SIZE]) -> Result<(), &'static str>,
    {
        let cap = self.capacity();
        if cap == 0 {
            write_fn(key, data)?;
            self.writebacks.fetch_add(1, Ordering::Relaxed);
            return Ok(());
        }

        let crc32 = crc32_ieee(&data[..]);
        let s_idx = pagecache_stripe_index(key);

        {
            let mut stripe = self.stripes[s_idx].lock();
            if let Some(entry) = stripe.entries.get_mut(&key) {
                entry.data.copy_from_slice(data);
                entry.crc32 = crc32;
                if !entry.dirty {
                    entry.dirty = true;
                    self.dirty_pages.fetch_add(1, Ordering::AcqRel);
                }
                entry.last_access = self.next_tick();
                return Ok(());
            }
        }

        while self.resident_pages.load(Ordering::Acquire) >= cap {
            if self.stripes[s_idx].lock().entries.contains_key(&key) {
                break;
            }
            self.evict_one_preferring(s_idx, write_fn)?;
        }

        let mut page = alloc_zeroed_page();
        page.copy_from_slice(data);
        let tick = self.next_tick();

        let mut stripe = self.stripes[s_idx].lock();
        if let Some(entry) = stripe.entries.get_mut(&key) {
            entry.data.copy_from_slice(data);
            entry.crc32 = crc32;
            if !entry.dirty {
                entry.dirty = true;
                self.dirty_pages.fetch_add(1, Ordering::AcqRel);
            }
            entry.last_access = tick;
            return Ok(());
        }

        stripe.entries.insert(
            key,
            CacheEntry {
                data: page,
                crc32,
                dirty: true,
                pin_count: 0,
                last_access: tick,
            },
        );
        self.resident_pages.fetch_add(1, Ordering::AcqRel);
        self.dirty_pages.fetch_add(1, Ordering::AcqRel);
        Ok(())
    }

    /// Pins a resident page inside its stripe so LRU eviction skips it.
    #[allow(dead_code)]
    pub fn pin(&self, key: PageKey) -> bool {
        let s_idx = pagecache_stripe_index(key);
        let mut stripe = self.stripes[s_idx].lock();
        let Some(entry) = stripe.entries.get_mut(&key) else {
            return false;
        };
        if entry.pin_count == u32::MAX {
            return false;
        }
        if entry.pin_count == 0 {
            self.pinned_pages.fetch_add(1, Ordering::AcqRel);
        }
        entry.pin_count += 1;
        true
    }

    /// Releases one pin reference on a resident page.
    #[allow(dead_code)]
    pub fn unpin(&self, key: PageKey) -> bool {
        let s_idx = pagecache_stripe_index(key);
        let mut stripe = self.stripes[s_idx].lock();
        let Some(entry) = stripe.entries.get_mut(&key) else {
            return false;
        };
        if entry.pin_count == 0 {
            return false;
        }
        entry.pin_count -= 1;
        if entry.pin_count == 0 {
            self.pinned_pages.fetch_sub(1, Ordering::AcqRel);
        }
        true
    }

    fn collect_sorted_dirty_keys(&self, dev_filter: Option<u32>) -> Vec<PageKey> {
        let mut keys = Vec::new();
        for stripe_lock in &self.stripes {
            let stripe = stripe_lock.lock();
            for (&key, entry) in &stripe.entries {
                if !entry.dirty {
                    continue;
                }
                if let Some(dev_id) = dev_filter {
                    if key.dev_id != dev_id {
                        continue;
                    }
                }
                keys.push(key);
            }
        }
        keys.sort_unstable();
        keys
    }

    fn flush_sorted_keys_until<W>(
        &self,
        sorted_keys: &[PageKey],
        target_dirty_floor: Option<usize>,
        write_fn: &mut W,
    ) -> Result<usize, &'static str>
    where
        W: FnMut(PageKey, &[u8; CACHE_PAGE_SIZE]) -> Result<(), &'static str>,
    {
        if sorted_keys.is_empty() {
            return Ok(0);
        }
        let mut io_buf = alloc_zeroed_page();
        let mut flushed = 0usize;

        for &key in sorted_keys {
            if let Some(floor) = target_dirty_floor {
                if self.dirty_pages.load(Ordering::Acquire) <= floor {
                    break;
                }
            }
            let s_idx = pagecache_stripe_index(key);
            let snapshot_crc = {
                let stripe = self.stripes[s_idx].lock();
                let Some(entry) = stripe.entries.get(&key) else {
                    continue;
                };
                if !entry.dirty {
                    continue;
                }
                if crc32_ieee(&entry.data[..]) != entry.crc32 {
                    return Err("pagecache: dirty page crc32 integrity mismatch");
                }
                io_buf.copy_from_slice(&entry.data[..]);
                entry.crc32
            };

            write_fn(key, &io_buf)?;

            {
                let mut stripe = self.stripes[s_idx].lock();
                if let Some(entry) = stripe.entries.get_mut(&key) {
                    if entry.dirty && entry.crc32 == snapshot_crc {
                        entry.dirty = false;
                        self.dirty_pages.fetch_sub(1, Ordering::AcqRel);
                        self.writebacks.fetch_add(1, Ordering::Relaxed);
                        flushed += 1;
                    }
                }
            }
        }

        Ok(flushed)
    }

    /// Flushes dirty pages across all 16 stripes in strict ascending `(dev_id, page_idx)`
    /// block-elevator order with IEEE CRC-32 verification.
    #[allow(dead_code)]
    pub fn flush_dirty<W>(
        &self,
        dev_filter: Option<u32>,
        write_fn: &mut W,
    ) -> Result<usize, &'static str>
    where
        W: FnMut(PageKey, &[u8; CACHE_PAGE_SIZE]) -> Result<(), &'static str>,
    {
        let sorted_keys = self.collect_sorted_dirty_keys(dev_filter);
        self.flush_sorted_keys_until(&sorted_keys, None, write_fn)
    }

    /// Background dirty-page watermark writeback: when total dirty pages exceed `high_pct`% of
    /// cache capacity, flushes dirty pages in ascending `(dev_id, page_idx)` block-elevator
    /// order (verifying IEEE CRC-32 on every page) until dirty residency drops to `<= low_pct`%.
    #[allow(dead_code)]
    pub fn flush_dirty_above_watermark<W>(
        &self,
        high_pct: u8,
        low_pct: u8,
        write_fn: &mut W,
    ) -> Result<usize, &'static str>
    where
        W: FnMut(PageKey, &[u8; CACHE_PAGE_SIZE]) -> Result<(), &'static str>,
    {
        if high_pct > 100 || low_pct > high_pct {
            return Err("pagecache: invalid watermark percentages");
        }
        let cap = self.capacity();
        if cap == 0 {
            return Ok(0);
        }

        let high_pages = (cap.saturating_mul(high_pct as usize)) / 100;
        let low_pages = (cap.saturating_mul(low_pct as usize)) / 100;
        if self.dirty_pages.load(Ordering::Acquire) <= high_pages {
            return Ok(0);
        }

        let sorted_keys = self.collect_sorted_dirty_keys(None);
        self.flush_sorted_keys_until(&sorted_keys, Some(low_pages), write_fn)
    }

    /// Drops all cached pages and read-ahead streams belonging to `dev_id`.
    #[allow(dead_code)]
    pub fn invalidate_device(&self, dev_id: u32) -> usize {
        let mut total_removed = 0usize;
        for stripe_lock in &self.stripes {
            let mut removed = 0usize;
            let mut removed_dirty = 0usize;
            let mut removed_pinned = 0usize;
            let mut stripe = stripe_lock.lock();
            stripe.entries.retain(|key, entry| {
                if key.dev_id == dev_id {
                    removed += 1;
                    if entry.dirty {
                        removed_dirty += 1;
                    }
                    if entry.pin_count > 0 {
                        removed_pinned += 1;
                    }
                    false
                } else {
                    true
                }
            });
            drop(stripe);
            if removed > 0 {
                self.resident_pages.fetch_sub(removed, Ordering::AcqRel);
                total_removed += removed;
            }
            if removed_dirty > 0 {
                self.dirty_pages.fetch_sub(removed_dirty, Ordering::AcqRel);
            }
            if removed_pinned > 0 {
                self.pinned_pages.fetch_sub(removed_pinned, Ordering::AcqRel);
            }
        }
        self.ra_state.lock().invalidate_device(dev_id);
        total_removed
    }

    /// Drops all resident entries across all 16 stripes and resets read-ahead tracking.
    #[allow(dead_code)]
    pub fn clear(&self) {
        for stripe_lock in &self.stripes {
            let mut removed = 0usize;
            let mut removed_dirty = 0usize;
            let mut removed_pinned = 0usize;
            let mut stripe = stripe_lock.lock();
            for entry in stripe.entries.values() {
                removed += 1;
                if entry.dirty {
                    removed_dirty += 1;
                }
                if entry.pin_count > 0 {
                    removed_pinned += 1;
                }
            }
            stripe.entries.clear();
            drop(stripe);
            if removed > 0 {
                self.resident_pages.fetch_sub(removed, Ordering::AcqRel);
            }
            if removed_dirty > 0 {
                self.dirty_pages.fetch_sub(removed_dirty, Ordering::AcqRel);
            }
            if removed_pinned > 0 {
                self.pinned_pages.fetch_sub(removed_pinned, Ordering::AcqRel);
            }
        }
        self.ra_state.lock().clear();
    }

    /// Returns whether `key` is currently resident in its target stripe.
    #[allow(dead_code)]
    pub fn contains(&self, key: PageKey) -> bool {
        let s_idx = pagecache_stripe_index(key);
        self.stripes[s_idx].lock().entries.contains_key(&key)
    }

    /// Returns the stored IEEE CRC-32 checksum for `key`, if resident.
    #[allow(dead_code)]
    pub fn page_crc32(&self, key: PageKey) -> Option<u32> {
        let s_idx = pagecache_stripe_index(key);
        self.stripes[s_idx]
            .lock()
            .entries
            .get(&key)
            .map(|e| e.crc32)
    }

    /// Verifies the IEEE CRC-32 integrity tag of every resident page across all 16 stripes.
    #[allow(dead_code)]
    pub fn verify_integrity(&self) -> Result<usize, PageKey> {
        let mut verified = 0usize;
        for stripe_lock in &self.stripes {
            let stripe = stripe_lock.lock();
            for (&key, entry) in &stripe.entries {
                if crc32_ieee(&entry.data[..]) != entry.crc32 {
                    return Err(key);
                }
                verified += 1;
            }
        }
        Ok(verified)
    }

    /// Returns an aggregated telemetry snapshot across all 16 stripes.
    #[allow(dead_code)]
    pub fn stats(&self) -> PageCacheStats {
        PageCacheStats {
            capacity: self.capacity(),
            resident_pages: self.resident_pages.load(Ordering::Acquire),
            dirty_pages: self.dirty_pages.load(Ordering::Acquire),
            pinned_pages: self.pinned_pages.load(Ordering::Acquire),
            hits: self.hits.load(Ordering::Relaxed),
            misses: self.misses.load(Ordering::Relaxed),
            writebacks: self.writebacks.load(Ordering::Relaxed),
            evictions: self.evictions.load(Ordering::Relaxed),
            readaheads: self.readaheads.load(Ordering::Relaxed),
        }
    }

    fn inject_bit_flip_for_selftest(&self, key: PageKey, byte_offset: usize, xor_mask: u8) -> bool {
        if byte_offset >= CACHE_PAGE_SIZE {
            return false;
        }
        let s_idx = pagecache_stripe_index(key);
        let mut stripe = self.stripes[s_idx].lock();
        let Some(entry) = stripe.entries.get_mut(&key) else {
            return false;
        };
        entry.data[byte_offset] ^= xor_mask;
        true
    }
}

/// Global live 16-stripe unified page cache instance shared across SMP cores.
#[allow(dead_code)]
pub static GLOBAL_PAGE_CACHE: ShardedUnifiedPageCache =
    ShardedUnifiedPageCache::new_const(DEFAULT_CACHE_CAPACITY);

/// Auto-tunes [`GLOBAL_PAGE_CACHE`] capacity proportionally to live physical RAM reported by
/// `crate::mem::pmm::stats()` (`64` pages up to `524,288` pages = `2 GiB`) and returns the
/// configured page capacity.
#[allow(dead_code)]
pub fn auto_tune_global_pagecache() -> usize {
    let pmm_st = crate::mem::pmm::stats();
    let total_ram_bytes = (pmm_st.total_frames as u64).saturating_mul(CACHE_PAGE_SIZE as u64);
    let target_pages = compute_ram_proportional_cache_pages(total_ram_bytes);
    GLOBAL_PAGE_CACHE.set_capacity(target_pages);
    target_pages
}

fn selftest_v81_ram_proportional_scaling() -> bool {
    const MIB: u64 = 1024 * 1024;
    const GIB: u64 = 1024 * MIB;

    let p_tiny_64m = compute_ram_proportional_cache_pages(64 * MIB);
    let p_tiny_128m = compute_ram_proportional_cache_pages(128 * MIB);
    let p_256m = compute_ram_proportional_cache_pages(256 * MIB);
    let p_4g = compute_ram_proportional_cache_pages(4 * GIB);
    let p_8g = compute_ram_proportional_cache_pages(8 * GIB);
    let p_16g = compute_ram_proportional_cache_pages(16 * GIB);
    let p_64g = compute_ram_proportional_cache_pages(64 * GIB);

    if p_tiny_64m != DEFAULT_CACHE_CAPACITY || p_tiny_128m != DEFAULT_CACHE_CAPACITY {
        return false;
    }
    if p_256m != 16_384 || p_4g != 262_144 {
        return false;
    }
    if p_8g != MAX_DYNAMIC_PAGECACHE_PAGES
        || p_16g != MAX_DYNAMIC_PAGECACHE_PAGES
        || p_64g != MAX_DYNAMIC_PAGECACHE_PAGES
        || MAX_DYNAMIC_PAGECACHE_PAGES * CACHE_PAGE_SIZE != (2 * 1024 * 1024 * 1024)
    {
        return false;
    }
    if !(p_tiny_128m < p_256m && p_256m < p_4g && p_4g < p_8g) {
        return false;
    }

    let tuned = auto_tune_global_pagecache();
    if !(DEFAULT_CACHE_CAPACITY..=MAX_DYNAMIC_PAGECACHE_PAGES).contains(&tuned)
        || GLOBAL_PAGE_CACHE.capacity() != tuned
    {
        return false;
    }
    true
}

fn selftest_v81_sharded_readahead_watermark_and_crc32() -> bool {
    let disk = RefCell::new(MockDisk::new());
    for idx in 0..160u64 {
        disk.borrow_mut()
            .seed(PageKey::new(1, idx), make_pattern_page(1000 + idx as u32));
    }

    let cache = ShardedUnifiedPageCache::new(160);
    let mut read_fn =
        |key: PageKey, out: &mut [u8; CACHE_PAGE_SIZE]| disk.borrow_mut().read(key, out);
    let mut write_fn =
        |key: PageKey, data: &[u8; CACHE_PAGE_SIZE]| disk.borrow_mut().write(key, data);

    let mut buf = alloc_zeroed_page();

    // 1. Adaptive sequential read-ahead scaling: 0 -> 4 -> 8 -> 16 -> 32 -> 64, then collapse on seek.
    let expected_windows: [usize; 7] = [0, 4, 8, 16, 32, 64, 64];
    for (page_idx, &exp_win) in expected_windows.iter().enumerate() {
        let key = PageKey::new(1, page_idx as u64);
        let Ok((win, _prefetched)) =
            cache.read_page_adaptive_into(key, 77, &mut buf, &mut read_fn, &mut write_fn)
        else {
            return false;
        };
        let expected_page = make_pattern_page(1000 + page_idx as u32);
        if win != exp_win || buf[..] != expected_page[..] {
            return false;
        }
    }

    // Verify all 16 stripes participate across the 64-page sequential prefetched span.
    let counts = cache.stripe_resident_counts();
    if counts.iter().any(|&c| c == 0) {
        return false;
    }

    // Random seek to page 140 must immediately collapse the read-ahead window to 0.
    let Ok((seek_win, seek_prefetched)) = cache.read_page_adaptive_into(
        PageKey::new(1, 140),
        77,
        &mut buf,
        &mut read_fn,
        &mut write_fn,
    ) else {
        return false;
    };
    if seek_win != 0 || seek_prefetched != 0 || cache.readahead_window(1, 77) != 0 {
        return false;
    }

    // Next consecutive read at page 141 restarts scaling cleanly at 4 pages.
    let Ok((restart_win, _)) = cache.read_page_adaptive_into(
        PageKey::new(1, 141),
        77,
        &mut buf,
        &mut read_fn,
        &mut write_fn,
    ) else {
        return false;
    };
    if restart_win != MIN_ADAPTIVE_READAHEAD_WINDOW {
        return false;
    }

    // 2. Dirty high/low watermark writeback in global ascending (dev_id, page_idx) elevator order.
    let wm_disk = RefCell::new(MockDisk::new());
    let wm_cache = ShardedUnifiedPageCache::new(64);
    let mut wm_read_fn =
        |key: PageKey, out: &mut [u8; CACHE_PAGE_SIZE]| wm_disk.borrow_mut().read(key, out);
    let mut wm_write_fn =
        |key: PageKey, data: &[u8; CACHE_PAGE_SIZE]| wm_disk.borrow_mut().write(key, data);

    // Write 30 out-of-order dirty pages (below 75% high watermark = 48 pages).
    for step in 0..30u64 {
        let dev_id = if (step & 1) == 0 { 2 } else { 1 };
        let page_idx = (29 - step) * 3 + 1;
        let p = make_pattern_page(5000 + step as u32);
        if wm_cache
            .write_page(PageKey::new(dev_id, page_idx), &p, &mut wm_write_fn)
            .is_err()
        {
            return false;
        }
    }
    if wm_cache.flush_dirty_above_watermark(75, 25, &mut wm_write_fn) != Ok(0)
        || !wm_disk.borrow().write_log.is_empty()
    {
        return false;
    }

    // Add 22 more out-of-order dirty pages -> 52 dirty pages (> 48 high watermark).
    for step in 30..52u64 {
        let dev_id = if (step & 1) == 0 { 1 } else { 2 };
        let page_idx = (60 - step) * 3 + 2;
        let p = make_pattern_page(5000 + step as u32);
        if wm_cache
            .write_page(PageKey::new(dev_id, page_idx), &p, &mut wm_write_fn)
            .is_err()
        {
            return false;
        }
    }

    // Flushing with (high=75%, low=25%) must flush 52 -> 16 dirty pages (36 pages) in strict ascending order.
    let Ok(flushed) = wm_cache.flush_dirty_above_watermark(75, 25, &mut wm_write_fn) else {
        return false;
    };
    if flushed != 36 || wm_cache.stats().dirty_pages != 16 {
        return false;
    }
    {
        let log = &wm_disk.borrow().write_log;
        if log.len() != 36 {
            return false;
        }
        for pair in log.windows(2) {
            if pair[0] >= pair[1] {
                return false;
            }
        }
    }

    // 3. IEEE CRC-32 bit-rot detection inside a live stripe blocks corrupted reads & writebacks.
    let corrupt_key = PageKey::new(2, 999);
    let clean_payload = make_pattern_page(9999);
    if wm_cache
        .write_page(corrupt_key, &clean_payload, &mut wm_write_fn)
        .is_err()
    {
        return false;
    }
    if !wm_cache.inject_bit_flip_for_selftest(corrupt_key, 123, 0x40) {
        return false;
    }
    if wm_cache.verify_integrity() != Err(corrupt_key) {
        return false;
    }
    if wm_cache
        .read_page_into(corrupt_key, &mut buf, &mut wm_read_fn, &mut wm_write_fn)
        .is_ok()
    {
        return false;
    }
    let writes_before = wm_disk.borrow().write_calls;
    if wm_cache.flush_dirty(Some(2), &mut wm_write_fn).is_ok() {
        return false;
    }
    // Ensure the corrupted key was never written to backing storage.
    if wm_disk.borrow().pages.contains_key(&corrupt_key)
        || wm_disk.borrow().write_calls > writes_before + 16
    {
        return false;
    }

    true
}

/// Runs the v81.0.0 Pillar 1b self-test suite validating:
/// (a) 2 GiB RAM-proportional page-cache scaling (`256 MiB -> 16 GiB -> 64 GiB = 524,288 pages`),
/// (b) 16-stripe sharded `ShardedUnifiedPageCache` adaptive read-ahead (`4 -> 64` pages),
///     dirty high/low watermark block-elevator writeback, and CRC-32 bit-rot detection, and
/// (c) 4 GiB (`1,048,576`-slot) 2-level sparse swap L1/L2 high-slot allocation, `ZswapPool`
///     `WZR1` 4 KiB compression/decompression round-trip, incompressible disk spill, and
///     SHA-256 tamper rejection.
#[allow(dead_code)]
pub fn pagecache_zswap_v81_selftest() -> bool {
    if !selftest_v81_ram_proportional_scaling() {
        return false;
    }
    if !selftest_v81_sharded_readahead_watermark_and_crc32() {
        return false;
    }
    if !crate::mem::swap::zswap_4g_selftest() {
        return false;
    }

    crate::serial_println!(
        "[wmos] pagecache_zswap_v81 selftest ok cache_2g_scale=ok sharded_ra=ok zswap_4g=ok"
    );
    true
}
