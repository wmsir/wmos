//! macOS Time Machine / Shadow Copy Content-Addressed Deduplicated Backup Engine.
//!
//! Pure-Rust `#![no_std]` fixed-size (4 KiB) SHA-256 content-addressed chunk store
//! with point-in-time snapshots, full-file SHA-256 restore integrity verification,
//! snapshot diffing (added / modified / deleted), and reference-counted chunk GC.

use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use crate::crypto::sha256;

/// Fixed deduplication block size (4 KiB).
#[allow(dead_code)]
pub const CHUNK_SIZE: usize = 4096;

/// 256-bit SHA-256 content address identifying a deduplicated data chunk.
#[allow(dead_code)]
pub type ChunkHash = [u8; 32];

/// Metadata for a single file captured inside a point-in-time snapshot.
#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SnapshotFileEntry {
    pub path: String,
    pub size: usize,
    pub chunks: Vec<ChunkHash>,
    pub sha256: [u8; 32],
}

/// Immutable point-in-time snapshot manifest referencing deduplicated chunks.
#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SnapshotRecord {
    pub id: u32,
    pub label: String,
    pub timestamp_sec: u64,
    pub files: Vec<SnapshotFileEntry>,
    pub logical_bytes: usize,
}

/// Aggregate storage and deduplication efficiency metrics across active snapshots.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TimeMachineStats {
    pub snapshot_count: usize,
    pub unique_chunks: usize,
    pub logical_bytes: usize,
    pub stored_bytes: usize,
    pub dedup_savings_pct: u32,
}

#[derive(Clone)]
struct StoredChunk {
    data: Vec<u8>,
    ref_count: usize,
}

/// Content-addressed deduplicated snapshot timeline store.
#[allow(dead_code)]
pub struct TimeMachineStore {
    chunks: BTreeMap<ChunkHash, StoredChunk>,
    snapshots: Vec<SnapshotRecord>,
    next_id: u32,
}

impl Default for TimeMachineStore {
    fn default() -> Self {
        Self::new()
    }
}

impl TimeMachineStore {
    /// Creates an empty Time Machine deduplicated backup store.
    #[allow(dead_code)]
    pub fn new() -> Self {
        Self {
            chunks: BTreeMap::new(),
            snapshots: Vec::new(),
            next_id: 1,
        }
    }

    /// Captures a new point-in-time snapshot of `files`, splitting each file into
    /// `CHUNK_SIZE` SHA-256 content-addressed blocks and updating chunk reference counts.
    ///
    /// Duplicate paths in `files` resolve last-write-wins, and manifest entries are
    /// stored in deterministic lexicographical path order.
    #[allow(dead_code)]
    pub fn create_snapshot(&mut self, label: &str, files: &[(&str, &[u8])], ts: u64) -> u32 {
        let mut ordered: BTreeMap<&str, &[u8]> = BTreeMap::new();
        for &(path, data) in files {
            ordered.insert(path, data);
        }

        let mut entries = Vec::with_capacity(ordered.len());
        let mut logical_bytes = 0usize;

        for (path, data) in ordered {
            let file_hash = sha256::digest(data);
            let mut chunk_hashes = Vec::with_capacity(data.len().div_ceil(CHUNK_SIZE));

            for block in data.chunks(CHUNK_SIZE) {
                let hash = sha256::digest(block);
                if let Some(existing) = self.chunks.get_mut(&hash) {
                    existing.ref_count = existing.ref_count.saturating_add(1);
                } else {
                    self.chunks.insert(
                        hash,
                        StoredChunk {
                            data: Vec::from(block),
                            ref_count: 1,
                        },
                    );
                }
                chunk_hashes.push(hash);
            }

            logical_bytes = logical_bytes.saturating_add(data.len());
            entries.push(SnapshotFileEntry {
                path: String::from(path),
                size: data.len(),
                chunks: chunk_hashes,
                sha256: file_hash,
            });
        }

        let id = self.next_id;
        self.next_id = self.next_id.wrapping_add(1);
        if self.next_id == 0 {
            self.next_id = 1;
        }

        self.snapshots.push(SnapshotRecord {
            id,
            label: String::from(label),
            timestamp_sec: ts,
            files: entries,
            logical_bytes,
        });

        id
    }

    /// Restores a file from snapshot `snap_id` and verifies its reconstructed bytes
    /// against both expected length and the recorded full-file SHA-256 digest.
    #[allow(dead_code)]
    pub fn restore_file(&self, snap_id: u32, path: &str) -> Option<Vec<u8>> {
        let snap = self.snapshots.iter().find(|s| s.id == snap_id)?;
        let entry = snap.files.iter().find(|f| f.path == path)?;

        let mut out = Vec::with_capacity(entry.size);
        for hash in &entry.chunks {
            let stored = self.chunks.get(hash)?;
            out.extend_from_slice(&stored.data);
        }

        if out.len() != entry.size {
            return None;
        }
        if sha256::digest(&out) != entry.sha256 {
            return None;
        }
        Some(out)
    }

    /// Computes `(added, modified, deleted)` file paths transitioning from snapshot `a` to `b`.
    #[allow(dead_code)]
    pub fn diff_snapshots(&self, a: u32, b: u32) -> (Vec<String>, Vec<String>, Vec<String>) {
        let (Some(snap_a), Some(snap_b)) = (
            self.snapshots.iter().find(|s| s.id == a),
            self.snapshots.iter().find(|s| s.id == b),
        ) else {
            return (Vec::new(), Vec::new(), Vec::new());
        };

        let mut map_a: BTreeMap<&str, &SnapshotFileEntry> = BTreeMap::new();
        for entry in &snap_a.files {
            map_a.insert(entry.path.as_str(), entry);
        }

        let mut map_b: BTreeMap<&str, &SnapshotFileEntry> = BTreeMap::new();
        for entry in &snap_b.files {
            map_b.insert(entry.path.as_str(), entry);
        }

        let mut added = Vec::new();
        let mut modified = Vec::new();
        let mut deleted = Vec::new();

        for (&path, &entry_b) in &map_b {
            match map_a.get(path) {
                None => added.push(String::from(path)),
                Some(&entry_a) => {
                    if entry_a.size != entry_b.size || entry_a.sha256 != entry_b.sha256 {
                        modified.push(String::from(path));
                    }
                }
            }
        }

        for &path in map_a.keys() {
            if !map_b.contains_key(path) {
                deleted.push(String::from(path));
            }
        }

        (added, modified, deleted)
    }

    /// Removes the oldest snapshot and garbage-collects any chunks whose reference count
    /// drops to zero. Returns `false` if no snapshots exist.
    #[allow(dead_code)]
    pub fn prune_oldest(&mut self) -> bool {
        if self.snapshots.is_empty() {
            return false;
        }
        let oldest = self.snapshots.remove(0);
        for file in oldest.files {
            for hash in file.chunks {
                let reclaim = match self.chunks.get_mut(&hash) {
                    Some(stored) => {
                        stored.ref_count = stored.ref_count.saturating_sub(1);
                        stored.ref_count == 0
                    }
                    None => false,
                };
                if reclaim {
                    self.chunks.remove(&hash);
                }
            }
        }
        true
    }

    /// Returns aggregate deduplication and capacity statistics across all active snapshots.
    #[allow(dead_code)]
    pub fn stats(&self) -> TimeMachineStats {
        let mut logical_bytes = 0usize;
        for snap in &self.snapshots {
            logical_bytes = logical_bytes.saturating_add(snap.logical_bytes);
        }

        let mut stored_bytes = 0usize;
        for chunk in self.chunks.values() {
            stored_bytes = stored_bytes.saturating_add(chunk.data.len());
        }

        let dedup_savings_pct = if logical_bytes == 0 || stored_bytes >= logical_bytes {
            0
        } else {
            let saved = (logical_bytes - stored_bytes) as u128;
            ((saved * 100) / (logical_bytes as u128)) as u32
        };

        TimeMachineStats {
            snapshot_count: self.snapshots.len(),
            unique_chunks: self.chunks.len(),
            logical_bytes,
            stored_bytes,
            dedup_savings_pct,
        }
    }

    /// Returns all active snapshots in chronological creation order.
    #[allow(dead_code)]
    pub fn snapshots(&self) -> &[SnapshotRecord] {
        &self.snapshots
    }

    /// Looks up a single snapshot record by ID.
    #[allow(dead_code)]
    pub fn get_snapshot(&self, id: u32) -> Option<&SnapshotRecord> {
        self.snapshots.iter().find(|s| s.id == id)
    }
}

fn make_test_block(seed: u8) -> Vec<u8> {
    let mut buf = vec![0u8; CHUNK_SIZE];
    for (i, byte) in buf.iter_mut().enumerate() {
        *byte = seed
            .wrapping_mul(37)
            .wrapping_add((i & 0xFF) as u8)
            ^ ((i >> 4) as u8);
    }
    buf
}

/// Self-test verifying incremental SHA-256 chunk deduplication (>50% savings),
/// snapshot diffing, integrity-checked historical restore, corruption rejection,
/// and reference-counted orphan chunk garbage collection.
#[allow(dead_code)]
pub fn timemachine_selftest() -> bool {
    let blk0 = make_test_block(1);
    let blk1 = make_test_block(2);
    let blk2 = make_test_block(3);
    let blk3 = make_test_block(4);
    let blk_v1 = make_test_block(5);
    let blk_v2 = make_test_block(6);
    let blk_orphan = make_test_block(7);

    let mut manual_v1 = Vec::with_capacity(CHUNK_SIZE * 5);
    manual_v1.extend_from_slice(&blk0);
    manual_v1.extend_from_slice(&blk1);
    manual_v1.extend_from_slice(&blk2);
    manual_v1.extend_from_slice(&blk3);
    manual_v1.extend_from_slice(&blk_v1);

    let mut manual_v2 = Vec::with_capacity(CHUNK_SIZE * 5);
    manual_v2.extend_from_slice(&blk0);
    manual_v2.extend_from_slice(&blk1);
    manual_v2.extend_from_slice(&blk2);
    manual_v2.extend_from_slice(&blk3);
    manual_v2.extend_from_slice(&blk_v2);

    let cfg_v1 = b"version=1\nmode=commercial\n";
    let cfg_v2 = b"version=2\nmode=commercial\n";
    let notes = b"incremental snapshot note";
    let empty: &[u8] = b"";

    let mut store = TimeMachineStore::new();

    let s1 = store.create_snapshot(
        "hourly-01",
        &[
            ("/docs/manual.bin", &manual_v1),
            ("/docs/old_only.bin", &blk_orphan),
            ("/etc/config.txt", cfg_v1),
        ],
        1_700_000_000,
    );

    let s2 = store.create_snapshot(
        "hourly-02",
        &[
            ("/docs/manual.bin", &manual_v2),
            ("/etc/config.txt", cfg_v2),
            ("/docs/notes.txt", notes),
        ],
        1_700_003_600,
    );

    let s3 = store.create_snapshot(
        "hourly-03",
        &[
            ("/docs/manual.bin", &manual_v2),
            ("/etc/config.txt", cfg_v2),
            ("/docs/notes.txt", notes),
            ("/docs/empty.txt", empty),
        ],
        1_700_007_200,
    );

    let st = store.stats();
    if st.snapshot_count != 3 || st.unique_chunks != 10 || st.dedup_savings_pct <= 50 {
        return false;
    }

    let (added12, modified12, deleted12) = store.diff_snapshots(s1, s2);
    if added12.len() != 1 || added12[0] != "/docs/notes.txt" {
        return false;
    }
    if modified12.len() != 2
        || modified12[0] != "/docs/manual.bin"
        || modified12[1] != "/etc/config.txt"
    {
        return false;
    }
    if deleted12.len() != 1 || deleted12[0] != "/docs/old_only.bin" {
        return false;
    }

    let (added23, modified23, deleted23) = store.diff_snapshots(s2, s3);
    if added23.len() != 1
        || added23[0] != "/docs/empty.txt"
        || !modified23.is_empty()
        || !deleted23.is_empty()
    {
        return false;
    }

    // Restore historical version byte-for-byte with SHA-256 check
    if store.restore_file(s1, "/docs/manual.bin").as_deref() != Some(manual_v1.as_slice()) {
        return false;
    }
    if store.restore_file(s1, "/docs/old_only.bin").as_deref() != Some(blk_orphan.as_slice()) {
        return false;
    }
    if store.restore_file(s2, "/docs/old_only.bin").is_some() {
        return false;
    }
    if store.restore_file(s3, "/docs/empty.txt").as_deref() != Some(empty) {
        return false;
    }

    // Prune oldest snapshot and verify orphan chunks (blk_v1, blk_orphan, cfg_v1) are GC'd
    if !store.prune_oldest() {
        return false;
    }
    let st_after = store.stats();
    let expected_stored_after = CHUNK_SIZE * 5 + cfg_v2.len() + notes.len();
    if st_after.snapshot_count != 2
        || st_after.unique_chunks != 7
        || st_after.stored_bytes != expected_stored_after
    {
        return false;
    }
    if store.restore_file(s1, "/docs/manual.bin").is_some() {
        return false;
    }
    if store.restore_file(s2, "/docs/manual.bin").as_deref() != Some(manual_v2.as_slice()) {
        return false;
    }
    if store.restore_file(s3, "/docs/manual.bin").as_deref() != Some(manual_v2.as_slice()) {
        return false;
    }

    // Verify SHA-256 corruption detection on restore
    let blk0_hash = sha256::digest(&blk0);
    if let Some(chunk) = store.chunks.get_mut(&blk0_hash) {
        chunk.data[0] ^= 0xFF;
    } else {
        return false;
    }
    if store.restore_file(s3, "/docs/manual.bin").is_some() {
        return false;
    }

    true
}
