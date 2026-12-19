//! Unified Storage Hot-Path Integration Bridge (`fs/hotpath.rs`).
//!
//! Wires WMOS's four production storage subsystems into one IRQ-safe runtime layer:
//! - `crate::mem::pagecache::PageCache` (4 KiB CRC32-verified LRU cache & dirty writeback elevator)
//! - `crate::fs::fsck::fsck_verify_and_repair` (ext4 JBD2 replay & metadata consistency auto-repair)
//! - `crate::fs::exfat::{mount_exfat, list_exfat_root}` (Microsoft exFAT boot-checksum mount probe)
//! - `crate::fs::snapshot::TimeMachineStore` (4 KiB SHA-256 content-addressed deduplicated snapshots)
//!
//! Locking contract:
//! - The global `HOTPATH` singleton uses `TicketSpinLock` at `LOCK_LEVEL_SUBSYSTEM`.
//! - Slow external operations (`fsck_verify_and_repair`, `exfat` probing, and `crate::fs` VFS scans)
//!   execute outside the `HOTPATH` lock before committing telemetry or snapshot records.
//! - Backing read/write callbacks passed to `cached_read_page` and `flush_dirty_pages` must not
//!   re-enter `crate::fs::hotpath`.

#![allow(dead_code)]

use alloc::boxed::Box;
use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use crate::arch::pit;
use crate::arch::rtc;
use crate::arch::sync::{TicketSpinLock, LOCK_LEVEL_SUBSYSTEM};
use crate::fs::exfat;
use crate::fs::fsck::{
    self, FsckReport, EXT4_COMPAT_HAS_JOURNAL, EXT4_ERROR_FS, EXT4_EXTENTS_FL, EXT4_EXTENT_MAGIC,
    EXT4_JOURNAL_INO_DEFAULT, EXT4_RO_COMPAT_GDT_CSUM, EXT4_ROOT_INO, EXT4_SUPER_MAGIC,
    EXT4_VALID_FS, JBD2_COMMIT_BLOCK, JBD2_DESCRIPTOR_BLOCK, JBD2_FLAG_LAST_TAG,
    JBD2_FLAG_SAME_UUID, JBD2_MAGIC_NUMBER, JBD2_SUPERBLOCK_V2,
};
use crate::fs::snapshot::TimeMachineStore;
use crate::mem::pagecache::{PageCache, PageKey, CACHE_PAGE_SIZE, DEFAULT_CACHE_CAPACITY};

/// Runtime telemetry snapshot exported by [`stats`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StorageHotPathStats {
    pub initialized: bool,
    pub cache_hits: u64,
    pub cache_misses: u64,
    pub resident_pages: usize,
    pub dirty_pages: usize,
    pub dirty_flushes: u64,
    pub fsck_replays: u64,
    pub exfat_mounts: u64,
    pub snapshots_taken: u64,
    pub snapshot_count: usize,
    pub unique_chunks: usize,
    pub dedup_savings_pct: u32,
    pub last_fsck_clean: bool,
}

/// Live storage hot-path state integrating page caching, dirty writeback, fsck, exFAT, and snapshots.
pub struct StorageHotPath {
    cache: PageCache,
    snapshots: TimeMachineStore,
    inode_to_dev: BTreeMap<u64, u32>,
    dev_to_inode: BTreeMap<u32, u64>,
    next_dev_id: u32,
    pub cache_hits: u64,
    pub cache_misses: u64,
    pub dirty_flushes: u64,
    pub fsck_replays: u64,
    pub exfat_mounts: u64,
    pub snapshots_taken: u64,
    pub last_fsck_clean: bool,
}

impl Default for StorageHotPath {
    fn default() -> Self {
        Self::new()
    }
}

impl StorageHotPath {
    /// Creates a new storage hot-path controller with default cache capacity and an empty snapshot store.
    pub fn new() -> Self {
        Self {
            cache: PageCache::new(DEFAULT_CACHE_CAPACITY),
            snapshots: TimeMachineStore::new(),
            inode_to_dev: BTreeMap::new(),
            dev_to_inode: BTreeMap::new(),
            next_dev_id: 1,
            cache_hits: 0,
            cache_misses: 0,
            dirty_flushes: 0,
            fsck_replays: 0,
            exfat_mounts: 0,
            snapshots_taken: 0,
            last_fsck_clean: false,
        }
    }

    fn resolve_dev_id(&mut self, inode: u64) -> Option<u32> {
        if let Some(&dev_id) = self.inode_to_dev.get(&inode) {
            return Some(dev_id);
        }
        let dev_id = self.next_dev_id;
        self.next_dev_id = dev_id.checked_add(1)?;
        self.inode_to_dev.insert(inode, dev_id);
        self.dev_to_inode.insert(dev_id, inode);
        Some(dev_id)
    }

    /// Reads a 4 KiB page through the LRU page cache, loading via `backing` on miss.
    ///
    /// Dirty victims are never silently discarded on eviction; if the cache is saturated with
    /// dirty or pinned pages, callers must run `flush_dirty_pages` first.
    pub fn cached_read_page(
        &mut self,
        inode: u64,
        page_idx: u64,
        backing: &mut dyn FnMut(u64, u64, &mut [u8; CACHE_PAGE_SIZE]) -> bool,
    ) -> Option<[u8; CACHE_PAGE_SIZE]> {
        let dev_id = self.resolve_dev_id(inode)?;
        let key = PageKey::new(dev_id, page_idx);
        let before = self.cache.stats();

        let mut read_fn = |k: PageKey, buf: &mut [u8; CACHE_PAGE_SIZE]| {
            if backing(inode, k.page_idx, buf) {
                Ok(())
            } else {
                Err("hotpath: backing read failed")
            }
        };
        let mut reject_dirty_evict = |_k: PageKey, _buf: &[u8; CACHE_PAGE_SIZE]| {
            Err("hotpath: dirty victim requires flush_dirty_pages")
        };

        let res = self
            .cache
            .read_page(key, &mut read_fn, &mut reject_dirty_evict);
        let after = self.cache.stats();
        self.cache_hits = self
            .cache_hits
            .saturating_add(after.hits.saturating_sub(before.hits));
        self.cache_misses = self
            .cache_misses
            .saturating_add(after.misses.saturating_sub(before.misses));
        res.ok()
    }

    /// Stages a 4 KiB write in the page cache and marks the page dirty for deferred writeback.
    ///
    /// Returns `false` if the cache is saturated with dirty or pinned pages requiring a flush.
    pub fn cached_write_page(
        &mut self,
        inode: u64,
        page_idx: u64,
        data: &[u8; CACHE_PAGE_SIZE],
    ) -> bool {
        let Some(dev_id) = self.resolve_dev_id(inode) else {
            return false;
        };
        let key = PageKey::new(dev_id, page_idx);
        let mut reject_dirty_evict = |_k: PageKey, _buf: &[u8; CACHE_PAGE_SIZE]| {
            Err("hotpath: dirty victim requires flush_dirty_pages")
        };
        self.cache
            .write_page(key, data, &mut reject_dirty_evict)
            .is_ok()
    }

    /// Flushes all dirty cached pages in ascending `(dev_id, page_idx)` elevator order.
    ///
    /// Returns the exact count of pages durably accepted by `backing_write`, even if a later
    /// page writeback fails.
    pub fn flush_dirty_pages(
        &mut self,
        backing_write: &mut dyn FnMut(u64, u64, &[u8; CACHE_PAGE_SIZE]) -> bool,
    ) -> usize {
        let before_wb = self.cache.stats().writebacks;
        let dev_to_inode = &self.dev_to_inode;
        let mut write_fn = |key: PageKey, data: &[u8; CACHE_PAGE_SIZE]| {
            let Some(&inode) = dev_to_inode.get(&key.dev_id) else {
                return Err("hotpath: missing inode mapping for dirty page");
            };
            if backing_write(inode, key.page_idx, data) {
                Ok(())
            } else {
                Err("hotpath: backing write failed")
            }
        };
        let _ = self.cache.flush_dirty(None, &mut write_fn);
        let flushed = self.cache.stats().writebacks.saturating_sub(before_wb);
        self.dirty_flushes = self.dirty_flushes.saturating_add(flushed);
        flushed as usize
    }

    /// Records the result of an `ext4` pre-mount fsck run into hot-path telemetry.
    pub fn record_fsck_report(&mut self, report: FsckReport) {
        self.fsck_replays = self
            .fsck_replays
            .saturating_add(report.replayed_txns as u64);
        self.last_fsck_clean = report.clean;
    }

    /// Records a verified exFAT volume probe/mount event.
    pub fn record_exfat_mount(&mut self) {
        self.exfat_mounts = self.exfat_mounts.saturating_add(1);
    }

    /// Commits a content-addressed deduplicated snapshot into the live `TimeMachineStore`.
    pub fn commit_snapshot(
        &mut self,
        label: &str,
        files: &[(&str, &[u8])],
        timestamp_sec: u64,
    ) -> Result<u64, &'static str> {
        if label.trim().is_empty() {
            return Err("Snapshot label cannot be empty");
        }
        let id = self.snapshots.create_snapshot(label, files, timestamp_sec);
        self.snapshots_taken = self.snapshots_taken.saturating_add(1);
        Ok(id as u64)
    }

    /// Restores a single file from a captured snapshot with SHA-256 integrity verification.
    pub fn restore_snapshot_file(&self, snap_id: u64, path: &str) -> Option<Vec<u8>> {
        let id = u32::try_from(snap_id).ok()?;
        self.snapshots.restore_file(id, path)
    }

    /// Returns a snapshot of hot-path, page-cache, and deduplication telemetry counters.
    pub fn stats(&self) -> StorageHotPathStats {
        let cache_st = self.cache.stats();
        let snap_st = self.snapshots.stats();
        StorageHotPathStats {
            initialized: true,
            cache_hits: self.cache_hits,
            cache_misses: self.cache_misses,
            resident_pages: cache_st.resident_pages,
            dirty_pages: cache_st.dirty_pages,
            dirty_flushes: self.dirty_flushes,
            fsck_replays: self.fsck_replays,
            exfat_mounts: self.exfat_mounts,
            snapshots_taken: self.snapshots_taken,
            snapshot_count: snap_st.snapshot_count,
            unique_chunks: snap_st.unique_chunks,
            dedup_savings_pct: snap_st.dedup_savings_pct,
            last_fsck_clean: self.last_fsck_clean,
        }
    }
}

static HOTPATH: TicketSpinLock<Option<StorageHotPath>> =
    TicketSpinLock::with_level(None, LOCK_LEVEL_SUBSYSTEM, "storage_hotpath");

fn premount_ext4_on(hp: &mut StorageHotPath, image: &mut [u8]) -> FsckReport {
    let report = fsck::fsck_verify_and_repair(image);
    hp.record_fsck_report(report);
    report
}

fn probe_exfat_on(hp: &mut StorageHotPath, image: &[u8]) -> Option<usize> {
    let _info = exfat::mount_exfat(image).ok()?;
    let entry_count = exfat::list_exfat_root(image).len();
    hp.record_exfat_mount();
    Some(entry_count)
}

/// Idempotently initializes the global IRQ-safe storage hot-path singleton.
pub fn init() {
    let mut guard = HOTPATH.lock();
    let _ = guard.get_or_insert_with(StorageHotPath::new);
}

/// Reads a 4 KiB page through the global IRQ-safe page cache, loading from `backing` on miss.
pub fn cached_read_page(
    inode: u64,
    page_idx: u64,
    backing: &mut dyn FnMut(u64, u64, &mut [u8; 4096]) -> bool,
) -> Option<[u8; 4096]> {
    let mut guard = HOTPATH.lock();
    let hp = guard.get_or_insert_with(StorageHotPath::new);
    hp.cached_read_page(inode, page_idx, backing)
}

/// Writes a 4 KiB page into the global IRQ-safe page cache and marks it dirty.
pub fn cached_write_page(inode: u64, page_idx: u64, data: &[u8; 4096]) -> bool {
    let mut guard = HOTPATH.lock();
    let hp = guard.get_or_insert_with(StorageHotPath::new);
    hp.cached_write_page(inode, page_idx, data)
}

/// Flushes all dirty cached pages in the global page cache via `backing_write`.
pub fn flush_dirty_pages(backing_write: &mut dyn FnMut(u64, u64, &[u8; 4096]) -> bool) -> usize {
    let mut guard = HOTPATH.lock();
    let hp = guard.get_or_insert_with(StorageHotPath::new);
    hp.flush_dirty_pages(backing_write)
}

/// Runs JBD2 journal replay and `ext4` consistency repair prior to mounting, updating telemetry.
pub fn premount_ext4_check(image: &mut [u8]) -> FsckReport {
    let report = fsck::fsck_verify_and_repair(image);
    let mut guard = HOTPATH.lock();
    let hp = guard.get_or_insert_with(StorageHotPath::new);
    hp.record_fsck_report(report);
    report
}

/// Validates an exFAT volume image (VBR + Microsoft boot checksum) and returns its root entry count.
pub fn probe_and_mount_exfat_volume(image: &[u8]) -> Option<usize> {
    let _info = exfat::mount_exfat(image).ok()?;
    let entry_count = exfat::list_exfat_root(image).len();
    let mut guard = HOTPATH.lock();
    let hp = guard.get_or_insert_with(StorageHotPath::new);
    hp.record_exfat_mount();
    Some(entry_count)
}

/// Captures a deduplicated content-addressed snapshot of all live VFS files from `crate::fs`.
pub fn capture_live_vfs_snapshot(label: &str) -> Result<u64, &'static str> {
    if label.trim().is_empty() {
        return Err("Snapshot label cannot be empty");
    }

    let entries = crate::fs::list();
    let mut captured: Vec<(String, Vec<u8>)> = Vec::with_capacity(entries.len());
    for entry in entries {
        if let Some(bytes) = crate::fs::read(&entry.name) {
            captured.push((entry.name, bytes));
        }
    }

    let ts_raw = rtc::unix_timestamp();
    let ts = if ts_raw > 0 {
        ts_raw as u64
    } else {
        pit::uptime_secs()
    };

    let mut guard = HOTPATH.lock();
    let hp = guard.get_or_insert_with(StorageHotPath::new);
    let refs: Vec<(&str, &[u8])> = captured
        .iter()
        .map(|(path, data)| (path.as_str(), data.as_slice()))
        .collect();
    hp.commit_snapshot(label, &refs, ts)
}

/// Restores a single file from a snapshot stored in the global `TimeMachineStore`.
pub fn restore_snapshot_file(snap_id: u64, path: &str) -> Option<Vec<u8>> {
    let guard = HOTPATH.lock();
    guard
        .as_ref()
        .and_then(|hp| hp.restore_snapshot_file(snap_id, path))
}

/// Returns current telemetry counters for the global storage hot-path layer.
pub fn stats() -> StorageHotPathStats {
    let guard = HOTPATH.lock();
    match guard.as_ref() {
        Some(hp) => hp.stats(),
        None => StorageHotPathStats::default(),
    }
}

#[inline]
fn put_le16(buf: &mut [u8], off: usize, v: u16) {
    buf[off..off + 2].copy_from_slice(&v.to_le_bytes());
}

#[inline]
fn put_le32(buf: &mut [u8], off: usize, v: u32) {
    buf[off..off + 4].copy_from_slice(&v.to_le_bytes());
}

#[inline]
fn put_be16(buf: &mut [u8], off: usize, v: u16) {
    buf[off..off + 2].copy_from_slice(&v.to_be_bytes());
}

#[inline]
fn put_be32(buf: &mut [u8], off: usize, v: u32) {
    buf[off..off + 4].copy_from_slice(&v.to_be_bytes());
}

#[inline]
fn bitmap_set(bitmap: &mut [u8], bit: usize) {
    let byte = bit / 8;
    if byte < bitmap.len() {
        bitmap[byte] |= 1u8 << (bit % 8);
    }
}

fn write_selftest_extent_inode(
    image: &mut [u8],
    itable_blk: usize,
    block_size: usize,
    inode_size: usize,
    ino: u32,
    mode: u16,
    links: u16,
    size: u32,
    extent_phys: u64,
    extent_len: u16,
) {
    let byte_off = ((ino - 1) as usize) * inode_size;
    let base = itable_blk * block_size + byte_off;
    let raw = &mut image[base..base + inode_size];
    put_le16(raw, 0x00, mode);
    put_le32(raw, 0x04, size);
    put_le16(raw, 0x1A, links);
    put_le32(raw, 0x20, EXT4_EXTENTS_FL);
    put_le16(raw, 0x28, EXT4_EXTENT_MAGIC);
    put_le16(raw, 0x2A, 1);
    put_le16(raw, 0x2C, 4);
    put_le16(raw, 0x2E, 0);
    put_le32(raw, 0x34, 0);
    put_le16(raw, 0x38, extent_len);
    put_le16(raw, 0x3A, (extent_phys >> 32) as u16);
    put_le32(raw, 0x3C, extent_phys as u32);
}

fn build_selftest_ext4_image() -> Vec<u8> {
    let block_size = 4096usize;
    let total_blocks = 32u32;
    let total_inodes = 16u32;
    let inode_size = 256usize;
    let mut image = vec![0u8; (total_blocks as usize) * block_size];

    // Block 0 @ 1024: ext4 superblock with dirty state and stale free counts.
    {
        let sb = &mut image[1024..2048];
        put_le32(sb, 0x00, total_inodes);
        put_le32(sb, 0x04, total_blocks);
        put_le32(sb, 0x0C, 30);
        put_le32(sb, 0x10, 15);
        put_le32(sb, 0x14, 0);
        put_le32(sb, 0x18, 2);
        put_le32(sb, 0x20, total_blocks);
        put_le32(sb, 0x28, total_inodes);
        put_le16(sb, 0x38, EXT4_SUPER_MAGIC);
        put_le16(sb, 0x3A, EXT4_VALID_FS | EXT4_ERROR_FS);
        put_le32(sb, 0x4C, 1);
        put_le32(sb, 0x54, 11);
        put_le16(sb, 0x58, inode_size as u16);
        put_le32(sb, 0x5C, EXT4_COMPAT_HAS_JOURNAL);
        put_le32(sb, 0x64, EXT4_RO_COMPAT_GDT_CSUM);
        sb[0x68..0x78].copy_from_slice(b"WMOS-HP-EXT4-TST");
        put_le32(sb, 0xE0, EXT4_JOURNAL_INO_DEFAULT);
    }

    // Block 1: Group 0 Descriptor (bb=2, ib=3, itable=4).
    {
        let gd = &mut image[block_size..block_size + 32];
        put_le32(gd, 0x00, 2);
        put_le32(gd, 0x04, 3);
        put_le32(gd, 0x08, 4);
        put_le16(gd, 0x0C, 30);
        put_le16(gd, 0x0E, 15);
        put_le16(gd, 0x10, 1);
    }

    // Block 2: Block bitmap reserving metadata, journal (8..16), root (16), and target block (20).
    {
        let bb = &mut image[2 * block_size..3 * block_size];
        for b in [0usize, 1, 2, 3, 4, 8, 9, 10, 11, 12, 13, 14, 15, 16, 20] {
            bitmap_set(bb, b);
        }
    }

    // Block 3: Inode bitmap reserving inodes 1..=10.
    {
        let ib = &mut image[3 * block_size..4 * block_size];
        for bit in 0..10 {
            bitmap_set(ib, bit);
        }
    }

    // Block 4: Inode table (root inode 2 at block 16, journal inode 8 at blocks 8..16).
    write_selftest_extent_inode(
        &mut image,
        4,
        block_size,
        inode_size,
        EXT4_ROOT_INO,
        0x41ED,
        2,
        block_size as u32,
        16,
        1,
    );
    write_selftest_extent_inode(
        &mut image,
        4,
        block_size,
        inode_size,
        EXT4_JOURNAL_INO_DEFAULT,
        0x8180,
        1,
        (8 * block_size) as u32,
        8,
        8,
    );

    // Target data block 20 prior to JBD2 replay.
    image[20 * block_size..20 * block_size + 12].copy_from_slice(b"STALE_HP_B20");

    // JBD2 superblock (phys block 8): dirty (s_start=1, s_sequence=7).
    {
        let jsb = &mut image[8 * block_size..9 * block_size];
        put_be32(jsb, 0, JBD2_MAGIC_NUMBER);
        put_be32(jsb, 4, JBD2_SUPERBLOCK_V2);
        put_be32(jsb, 12, block_size as u32);
        put_be32(jsb, 16, 8);
        put_be32(jsb, 20, 1);
        put_be32(jsb, 24, 7);
        put_be32(jsb, 28, 1);
    }
    // JBD2 descriptor (phys block 9) -> updates fs block 20.
    {
        let desc = &mut image[9 * block_size..10 * block_size];
        put_be32(desc, 0, JBD2_MAGIC_NUMBER);
        put_be32(desc, 4, JBD2_DESCRIPTOR_BLOCK);
        put_be32(desc, 8, 7);
        put_be32(desc, 12, 20);
        put_be16(desc, 18, JBD2_FLAG_SAME_UUID | JBD2_FLAG_LAST_TAG);
    }
    // JBD2 data payload (phys block 10).
    image[10 * block_size..10 * block_size + 16].copy_from_slice(b"WMOS_HP_REPLAYOK");
    // JBD2 commit block (phys block 11).
    {
        let commit = &mut image[11 * block_size..12 * block_size];
        put_be32(commit, 0, JBD2_MAGIC_NUMBER);
        put_be32(commit, 4, JBD2_COMMIT_BLOCK);
        put_be32(commit, 8, 7);
    }

    image
}

fn fill_pattern(buf: &mut [u8], seed: u8) {
    for (i, byte) in buf.iter_mut().enumerate() {
        *byte = seed
            .wrapping_mul(31)
            .wrapping_add((i & 0xFF) as u8)
            ^ ((i >> 4) as u8);
    }
}

/// Runs an end-to-end self-test over an isolated [`StorageHotPath`] instance while confirming
/// global IRQ-safe initialization:
/// (a) read miss -> backing load -> cache hit on 2nd read (`hits >= 1`) plus 64-bit inode isolation,
/// (b) dirty cached write -> `flush_dirty_pages` writes exact bytes and resets `dirty_pages` to 0,
/// (c) `premount_ext4_check` replays JBD2 and auto-repairs ext4 metadata cleanly,
/// (d) exFAT format/write/mount/read round-trip succeeds and rejects corrupt boot checksums,
/// (e) deduplicated snapshot capture/restore round-trips byte-for-byte with positive savings.
pub fn storage_hotpath_selftest() -> bool {
    init();
    if !stats().initialized {
        return false;
    }

    let mut hp = StorageHotPath::new();

    // (a) Page cache read miss -> backing load -> cache hit on 2nd read, with 64-bit inode isolation.
    const TEST_INODE: u64 = 0x0001_0000_0000_0042;
    const TEST_INODE_ALT: u64 = 0x0002_0000_0000_0042;
    let backing_reads = core::cell::Cell::new(0u64);
    let mut backing_read = |ino: u64, pg: u64, dst: &mut [u8; CACHE_PAGE_SIZE]| {
        backing_reads.set(backing_reads.get() + 1);
        let seed = (((ino >> 48) ^ (ino >> 32)) as u8).wrapping_add(pg as u8);
        fill_pattern(dst, seed);
        true
    };

    let Some(first) = hp.cached_read_page(TEST_INODE, 0, &mut backing_read) else {
        return false;
    };
    let Some(second) = hp.cached_read_page(TEST_INODE, 0, &mut backing_read) else {
        return false;
    };
    if backing_reads.get() != 1 || first != second || hp.cache_misses != 1 || hp.cache_hits < 1 {
        return false;
    }

    let Some(alt_page) = hp.cached_read_page(TEST_INODE_ALT, 0, &mut backing_read) else {
        return false;
    };
    if backing_reads.get() != 2 || alt_page == first {
        return false;
    }

    // (b) Dirty write -> flush_dirty_pages writes exact bytes and clears dirty count to 0.
    let mut dirty_page: Box<[u8; CACHE_PAGE_SIZE]> = vec![0u8; CACHE_PAGE_SIZE]
        .into_boxed_slice()
        .try_into()
        .unwrap_or_else(|_| unreachable!());
    fill_pattern(&mut dirty_page[..], 0xA5);

    if !hp.cached_write_page(TEST_INODE, 1, &dirty_page) || hp.stats().dirty_pages != 1 {
        return false;
    }

    let mut flushed_inode = 0u64;
    let mut flushed_pg = u64::MAX;
    let mut flushed_bytes = vec![0u8; CACHE_PAGE_SIZE];
    let flushed_count = hp.flush_dirty_pages(&mut |ino, pg, data| {
        flushed_inode = ino;
        flushed_pg = pg;
        flushed_bytes.copy_from_slice(data);
        true
    });
    if flushed_count != 1
        || flushed_inode != TEST_INODE
        || flushed_pg != 1
        || flushed_bytes.as_slice() != dirty_page.as_slice()
        || hp.stats().dirty_pages != 0
        || hp.dirty_flushes != 1
    {
        return false;
    }

    // (c) Pre-mount ext4 fsck: reject bad magic, replay + repair dirty image, confirm idempotency.
    let mut bad_ext4 = vec![0u8; 4096];
    let bad_rep = premount_ext4_on(&mut hp, &mut bad_ext4);
    if bad_rep.superblock_ok || bad_rep.clean {
        return false;
    }

    let mut ext4_img = build_selftest_ext4_image();
    let rep = premount_ext4_on(&mut hp, &mut ext4_img);
    if !rep.superblock_ok
        || rep.replayed_txns != 1
        || rep.repaired_inconsistencies == 0
        || !rep.clean
        || hp.fsck_replays != 1
        || !hp.last_fsck_clean
    {
        return false;
    }
    if &ext4_img[20 * 4096..20 * 4096 + 16] != b"WMOS_HP_REPLAYOK" {
        return false;
    }
    let rep2 = premount_ext4_on(&mut hp, &mut ext4_img);
    if !rep2.superblock_ok
        || rep2.replayed_txns != 0
        || rep2.repaired_inconsistencies != 0
        || !rep2.clean
    {
        return false;
    }

    // (d) exFAT format / write / mount / read round-trip + corrupted boot-checksum rejection.
    let mut exfat_img = exfat::format_exfat(512, "WMOS_HP");
    const EXFAT_FILE: &str = "hotpath.txt";
    const EXFAT_PAYLOAD: &[u8] = b"WMOS_EXFAT_HOTPATH_OK";
    if exfat::write_exfat_file(&mut exfat_img, EXFAT_FILE, EXFAT_PAYLOAD).is_err() {
        return false;
    }
    if probe_exfat_on(&mut hp, &exfat_img) != Some(1) || hp.exfat_mounts != 1 {
        return false;
    }
    if exfat::read_exfat_file(&exfat_img, EXFAT_FILE).as_deref() != Some(EXFAT_PAYLOAD) {
        return false;
    }
    let mut bad_exfat = exfat_img;
    bad_exfat[100] ^= 0x01;
    if probe_exfat_on(&mut hp, &bad_exfat).is_some() || hp.exfat_mounts != 1 {
        return false;
    }

    // (e) Content-addressed deduplicated snapshot capture & SHA-256 verified restore.
    let mut shared = vec![0u8; CACHE_PAGE_SIZE];
    fill_pattern(&mut shared, 0x11);
    let mut tail_v1 = vec![0u8; CACHE_PAGE_SIZE];
    fill_pattern(&mut tail_v1, 0x22);
    let mut tail_v2 = vec![0u8; CACHE_PAGE_SIZE];
    fill_pattern(&mut tail_v2, 0x33);

    let mut file_v1 = Vec::with_capacity(CACHE_PAGE_SIZE * 2);
    file_v1.extend_from_slice(&shared);
    file_v1.extend_from_slice(&tail_v1);
    let mut file_v2 = Vec::with_capacity(CACHE_PAGE_SIZE * 2);
    file_v2.extend_from_slice(&shared);
    file_v2.extend_from_slice(&tail_v2);

    if hp.commit_snapshot("   ", &[], 0).is_ok() {
        return false;
    }
    let Ok(s1) = hp.commit_snapshot("hp-snap-1", &[("/etc/hp.bin", &file_v1)], 1_700_000_000) else {
        return false;
    };
    let Ok(s2) = hp.commit_snapshot("hp-snap-2", &[("/etc/hp.bin", &file_v2)], 1_700_000_060) else {
        return false;
    };

    let st = hp.stats();
    if st.snapshot_count != 2
        || st.unique_chunks != 3
        || st.dedup_savings_pct == 0
        || hp.snapshots_taken != 2
    {
        return false;
    }
    if hp.restore_snapshot_file(s1, "/etc/hp.bin").as_deref() != Some(file_v1.as_slice()) {
        return false;
    }
    if hp.restore_snapshot_file(s2, "/etc/hp.bin").as_deref() != Some(file_v2.as_slice()) {
        return false;
    }

    true
}
