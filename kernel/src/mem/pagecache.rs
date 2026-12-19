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

/// Size of a single cached block page in bytes (4 KiB).
#[allow(dead_code)]
pub const CACHE_PAGE_SIZE: usize = 4096;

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
