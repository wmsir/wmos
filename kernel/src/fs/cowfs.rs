//! Modern Copy-on-Write Checksummed Filesystem (`fs/cowfs.rs`, APFS/Btrfs-inspired).
//!
//! Pure-Rust `#![no_std]` block-addressed filesystem featuring:
//! - Content-addressed 4 KiB block store with per-block FIPS 180-4 SHA-256
//!   integrity checksums and exact reference counting.
//! - O(1) zero-copy file clones (`clone_file`) and instant immutable filesystem
//!   snapshots (`create_snapshot` / `rollback_snapshot`) sharing physical blocks.
//! - True Copy-on-Write block allocation on mutation (`write_file` / `write_at`),
//!   preserving original clones and snapshots untouched.
//! - Atomic dual-slot transactional superblock flip verified by IEEE CRC-32 and
//!   SHA-256, plus silent bit-rot scrubbing (`scrub_and_detect_bitrot`).

#![allow(dead_code)]

use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use crate::crypto::hmac::ct_eq;
use crate::crypto::sha256::{self, Sha256};

/// Fixed CowFS allocation block size (4 KiB).
pub const COW_BLOCK_SIZE: usize = 4096;

/// On-metadata magic identifier for CowFS dual-slot superblocks.
pub const COWFS_MAGIC: &[u8; 8] = b"WMOSCOW1";

/// Monotonically allocated physical block identifier (`0` reserved as invalid).
pub type BlockId = u64;

/// 256-bit FIPS 180-4 SHA-256 block or tree integrity checksum.
pub type BlockHash = [u8; 32];

/// Immutable inode descriptor referencing an ordered extent of content-addressed blocks.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CowInode {
    pub inode_id: u64,
    pub size: usize,
    pub blocks: Vec<BlockId>,
    pub generation: u64,
    pub file_hash: BlockHash,
}

/// Consistent namespace root tree captured at a monotonic transaction generation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FsRootTree {
    pub generation: u64,
    pub files: BTreeMap<String, CowInode>,
    pub root_checksum: BlockHash,
}

/// Dual-slot transactional superblock header protected by IEEE CRC-32 and SHA-256.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SuperblockSlot {
    pub magic: [u8; 8],
    pub slot_index: u8,
    pub generation: u64,
    pub root_hash: BlockHash,
    pub crc32: u32,
    pub sha256: BlockHash,
    pub committed: bool,
}

/// Outcome returned by [`CowFs::scrub_and_detect_bitrot`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScrubReport {
    pub scanned_blocks: usize,
    pub healthy_blocks: usize,
    pub corrupted_blocks: Vec<BlockId>,
}

/// Aggregate capacity, sharing, and transaction telemetry for [`CowFs`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CowFsStats {
    pub file_count: usize,
    pub snapshot_count: usize,
    pub unique_blocks: usize,
    pub total_refs: u64,
    pub logical_bytes: usize,
    pub stored_bytes: usize,
    pub generation: u64,
    pub active_slot: usize,
}

#[derive(Clone)]
struct StoredBlock {
    data: Vec<u8>,
    checksum: BlockHash,
    refcount: u64,
}

struct SnapshotEntry {
    root: FsRootTree,
}

/// Copy-on-Write checksummed filesystem with snapshots and dual-slot atomic superblocks.
pub struct CowFs {
    blocks: BTreeMap<BlockId, StoredBlock>,
    dedup_index: BTreeMap<BlockHash, BlockId>,
    next_block_id: BlockId,
    next_inode_id: u64,
    active_slot: usize,
    superblocks: [SuperblockSlot; 2],
    root_trees: [FsRootTree; 2],
    snapshots: BTreeMap<String, SnapshotEntry>,
}

impl Default for CowFs {
    fn default() -> Self {
        Self::new()
    }
}

fn crc32_ieee(bytes: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &b in bytes {
        crc ^= b as u32;
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320u32 & mask);
        }
    }
    !crc
}

fn normalize_path(raw: &str) -> Result<String, &'static str> {
    let trimmed = raw.trim().trim_matches('/');
    if trimmed.is_empty() || trimmed.contains('\0') || trimmed.contains("..") {
        return Err("cowfs: invalid path");
    }
    let mut out = String::new();
    for seg in trimmed.split('/') {
        if seg.is_empty() || seg == "." {
            continue;
        }
        if !out.is_empty() {
            out.push('/');
        }
        out.push_str(seg);
    }
    if out.is_empty() {
        return Err("cowfs: invalid path");
    }
    Ok(out)
}

fn valid_snap_name(name: &str) -> Result<&str, &'static str> {
    let clean = name.trim();
    if clean.is_empty() || clean.len() > 64 || clean.contains('\0') {
        return Err("cowfs: invalid snapshot name");
    }
    Ok(clean)
}

fn compute_root_checksum(generation: u64, files: &BTreeMap<String, CowInode>) -> BlockHash {
    let mut h = Sha256::new();
    h.update(b"WMOS-COWFS-ROOT-V1");
    h.update(&generation.to_le_bytes());
    h.update(&(files.len() as u64).to_le_bytes());
    for (path, inode) in files {
        h.update(&(path.len() as u32).to_le_bytes());
        h.update(path.as_bytes());
        h.update(&inode.inode_id.to_le_bytes());
        h.update(&(inode.size as u64).to_le_bytes());
        h.update(&inode.generation.to_le_bytes());
        h.update(&inode.file_hash);
        h.update(&(inode.blocks.len() as u32).to_le_bytes());
        for &bid in &inode.blocks {
            h.update(&bid.to_le_bytes());
        }
    }
    h.finalize()
}

fn superblock_crc_and_hash(
    magic: &[u8; 8],
    slot_index: u8,
    generation: u64,
    root_hash: &BlockHash,
) -> (u32, BlockHash) {
    let mut payload = [0u8; 8 + 1 + 8 + 32];
    payload[0..8].copy_from_slice(magic);
    payload[8] = slot_index;
    payload[9..17].copy_from_slice(&generation.to_le_bytes());
    payload[17..49].copy_from_slice(root_hash);
    let crc = crc32_ieee(&payload);

    let mut h = Sha256::new();
    h.update(b"WMOS-COWFS-SB-V1");
    h.update(&payload);
    h.update(&crc.to_le_bytes());
    (crc, h.finalize())
}

fn build_superblock(slot_index: u8, generation: u64, root_hash: BlockHash) -> SuperblockSlot {
    let (crc32, sha256) = superblock_crc_and_hash(COWFS_MAGIC, slot_index, generation, &root_hash);
    SuperblockSlot {
        magic: *COWFS_MAGIC,
        slot_index,
        generation,
        root_hash,
        crc32,
        sha256,
        committed: true,
    }
}

impl CowFs {
    /// Initializes an empty CowFS volume at transaction generation `1` in slot `0`.
    pub fn new() -> Self {
        let empty_files = BTreeMap::new();
        let root_hash = compute_root_checksum(1, &empty_files);
        let root0 = FsRootTree {
            generation: 1,
            files: empty_files.clone(),
            root_checksum: root_hash,
        };
        let sb0 = build_superblock(0, 1, root_hash);

        let zero_hash = compute_root_checksum(0, &empty_files);
        let root1 = FsRootTree {
            generation: 0,
            files: empty_files,
            root_checksum: zero_hash,
        };
        let sb1 = build_superblock(1, 0, zero_hash);

        Self {
            blocks: BTreeMap::new(),
            dedup_index: BTreeMap::new(),
            next_block_id: 1,
            next_inode_id: 1,
            active_slot: 0,
            superblocks: [sb0, sb1],
            root_trees: [root0, root1],
            snapshots: BTreeMap::new(),
        }
    }

    /// Verifies magic bytes, committed flag, IEEE CRC-32, and SHA-256 of a superblock slot.
    pub fn verify_superblock(slot: &SuperblockSlot) -> bool {
        if &slot.magic != COWFS_MAGIC || !slot.committed || slot.slot_index > 1 {
            return false;
        }
        let (crc, hash) =
            superblock_crc_and_hash(&slot.magic, slot.slot_index, slot.generation, &slot.root_hash);
        crc == slot.crc32 && ct_eq(&hash, &slot.sha256)
    }

    /// Returns the currently active committed superblock slot.
    pub fn active_superblock(&self) -> &SuperblockSlot {
        &self.superblocks[self.active_slot]
    }

    /// Returns both dual superblock generation slots.
    pub fn superblock_slots(&self) -> &[SuperblockSlot; 2] {
        &self.superblocks
    }

    /// Validates both dual superblock slots and root-tree checksums, switching to
    /// the highest-generation intact slot if the active slot was corrupted.
    pub fn recover_active_slot(&mut self) -> Result<usize, &'static str> {
        let mut best: Option<(u64, usize)> = None;
        for slot_idx in 0..2 {
            let sb = &self.superblocks[slot_idx];
            if !Self::verify_superblock(sb) {
                continue;
            }
            let tree = &self.root_trees[slot_idx];
            let expected_hash = compute_root_checksum(tree.generation, &tree.files);
            if tree.generation != sb.generation
                || !ct_eq(&expected_hash, &tree.root_checksum)
                || !ct_eq(&expected_hash, &sb.root_hash)
            {
                continue;
            }
            let all_blocks_present = tree
                .files
                .values()
                .all(|ino| ino.blocks.iter().all(|bid| self.blocks.contains_key(bid)));
            if !all_blocks_present {
                continue;
            }
            match best {
                None => best = Some((sb.generation, slot_idx)),
                Some((best_gen, _)) if sb.generation > best_gen => {
                    best = Some((sb.generation, slot_idx));
                }
                _ => {}
            }
        }
        let (_, chosen) = best.ok_or("cowfs: both superblock slots corrupted")?;
        self.active_slot = chosen;
        Ok(chosen)
    }

    fn alloc_or_dedup_block(&mut self, data: &[u8]) -> Result<BlockId, &'static str> {
        let hash = sha256::digest(data);
        if let Some(&existing_id) = self.dedup_index.get(&hash) {
            if let Some(blk) = self.blocks.get_mut(&existing_id) {
                if ct_eq(&sha256::digest(&blk.data), &blk.checksum) && blk.data.as_slice() == data {
                    blk.refcount = blk.refcount.saturating_add(1);
                    return Ok(existing_id);
                }
            }
        }
        let bid = self.next_block_id;
        self.next_block_id = self
            .next_block_id
            .checked_add(1)
            .ok_or("cowfs: block ID space exhausted")?;
        self.blocks.insert(
            bid,
            StoredBlock {
                data: Vec::from(data),
                checksum: hash,
                refcount: 1,
            },
        );
        self.dedup_index.insert(hash, bid);
        Ok(bid)
    }

    fn retain_block(&mut self, bid: BlockId) -> Result<(), &'static str> {
        let blk = self
            .blocks
            .get_mut(&bid)
            .ok_or("cowfs: missing referenced block")?;
        blk.refcount = blk.refcount.saturating_add(1);
        Ok(())
    }

    fn release_block(&mut self, bid: BlockId) {
        let remove_entry = if let Some(blk) = self.blocks.get_mut(&bid) {
            blk.refcount = blk.refcount.saturating_sub(1);
            blk.refcount == 0
        } else {
            false
        };
        if remove_entry {
            if let Some(blk) = self.blocks.remove(&bid) {
                if self.dedup_index.get(&blk.checksum).copied() == Some(bid) {
                    self.dedup_index.remove(&blk.checksum);
                }
            }
        }
    }

    fn release_tree_blocks(&mut self, blocks: &[BlockId]) {
        for &bid in blocks {
            self.release_block(bid);
        }
    }

    fn read_verified_block(&self, bid: BlockId) -> Result<&[u8], &'static str> {
        let blk = self.blocks.get(&bid).ok_or("cowfs: block not found")?;
        let actual = sha256::digest(&blk.data);
        if !ct_eq(&actual, &blk.checksum) {
            return Err("cowfs: checksum mismatch (silent bit-rot detected)");
        }
        Ok(&blk.data)
    }

    fn commit_root(&mut self, next_files: BTreeMap<String, CowInode>) -> Result<u64, &'static str> {
        let next_gen = self
            .superblocks[self.active_slot]
            .generation
            .checked_add(1)
            .ok_or("cowfs: generation overflow")?;
        let next_hash = compute_root_checksum(next_gen, &next_files);
        let target_slot = self.active_slot ^ 1;
        let next_sb = build_superblock(target_slot as u8, next_gen, next_hash);
        if !Self::verify_superblock(&next_sb) {
            return Err("cowfs: staged superblock failed integrity check");
        }
        self.root_trees[target_slot] = FsRootTree {
            generation: next_gen,
            files: next_files,
            root_checksum: next_hash,
        };
        self.superblocks[target_slot] = next_sb;
        // Atomic superblock flip to the newly committed generation slot.
        self.active_slot = target_slot;
        Ok(next_gen)
    }

    fn next_inode_id(&mut self) -> Result<u64, &'static str> {
        let id = self.next_inode_id;
        self.next_inode_id = self
            .next_inode_id
            .checked_add(1)
            .ok_or("cowfs: inode ID space exhausted")?;
        Ok(id)
    }

    fn store_extent_list(&mut self, data: &[u8]) -> Result<Vec<BlockId>, &'static str> {
        let mut block_ids = Vec::with_capacity(data.len().div_ceil(COW_BLOCK_SIZE));
        for chunk in data.chunks(COW_BLOCK_SIZE) {
            match self.alloc_or_dedup_block(chunk) {
                Ok(bid) => block_ids.push(bid),
                Err(e) => {
                    self.release_tree_blocks(&block_ids);
                    return Err(e);
                }
            }
        }
        Ok(block_ids)
    }

    /// Writes `data` to `path` using Copy-on-Write block allocation and an atomic
    /// superblock generation flip, leaving clones and snapshots untouched.
    pub fn write_file(&mut self, path: &str, data: &[u8]) -> Result<usize, &'static str> {
        let norm = normalize_path(path)?;
        let new_blocks = self.store_extent_list(data)?;
        let old_blocks = self.root_trees[self.active_slot]
            .files
            .get(&norm)
            .map(|ino| ino.blocks.clone())
            .unwrap_or_default();

        let next_gen = self.superblocks[self.active_slot].generation + 1;
        let inode_id = self.next_inode_id()?;
        let mut next_files = self.root_trees[self.active_slot].files.clone();
        next_files.insert(
            norm,
            CowInode {
                inode_id,
                size: data.len(),
                blocks: new_blocks.clone(),
                generation: next_gen,
                file_hash: sha256::digest(data),
            },
        );

        if let Err(e) = self.commit_root(next_files) {
            self.release_tree_blocks(&new_blocks);
            return Err(e);
        }
        self.release_tree_blocks(&old_blocks);
        Ok(data.len())
    }

    /// Overwrites or extends `path` starting at `offset`, performing block-level
    /// Copy-on-Write ONLY on the modified 4 KiB block(s).
    pub fn write_at(
        &mut self,
        path: &str,
        offset: usize,
        data: &[u8],
    ) -> Result<usize, &'static str> {
        let norm = normalize_path(path)?;
        let existing = self.root_trees[self.active_slot]
            .files
            .get(&norm)
            .cloned();
        let mut buf = match existing.as_ref() {
            Some(_) => self.read_file(&norm)?,
            None => Vec::new(),
        };
        let end = offset.checked_add(data.len()).ok_or("cowfs: size overflow")?;
        if end > buf.len() {
            buf.resize(end, 0);
        }
        buf[offset..end].copy_from_slice(data);

        let old_blocks = existing.as_ref().map(|ino| &ino.blocks);
        let total_blocks = buf.len().div_ceil(COW_BLOCK_SIZE);
        let mut new_blocks = Vec::with_capacity(total_blocks);
        let mut newly_retained = Vec::new();
        let mut released_old = Vec::new();

        for idx in 0..total_blocks {
            let start = idx * COW_BLOCK_SIZE;
            let stop = (start + COW_BLOCK_SIZE).min(buf.len());
            let chunk = &buf[start..stop];
            let block_start = start;
            let block_end = stop;
            let untouched = offset >= block_end || end <= block_start;
            if untouched {
                if let Some(prev_list) = old_blocks {
                    if let Some(&prev_bid) = prev_list.get(idx) {
                        if self
                            .blocks
                            .get(&prev_bid)
                            .is_some_and(|b| b.data.len() == chunk.len())
                        {
                            self.retain_block(prev_bid)?;
                            new_blocks.push(prev_bid);
                            newly_retained.push(prev_bid);
                            continue;
                        }
                    }
                }
            }
            match self.alloc_or_dedup_block(chunk) {
                Ok(bid) => {
                    new_blocks.push(bid);
                    newly_retained.push(bid);
                }
                Err(e) => {
                    self.release_tree_blocks(&newly_retained);
                    return Err(e);
                }
            }
        }

        if let Some(prev_list) = old_blocks {
            released_old.extend_from_slice(prev_list);
        }

        let next_gen = self.superblocks[self.active_slot].generation + 1;
        let inode_id = self.next_inode_id()?;
        let mut next_files = self.root_trees[self.active_slot].files.clone();
        next_files.insert(
            norm,
            CowInode {
                inode_id,
                size: buf.len(),
                blocks: new_blocks,
                generation: next_gen,
                file_hash: sha256::digest(&buf),
            },
        );

        if let Err(e) = self.commit_root(next_files) {
            self.release_tree_blocks(&newly_retained);
            return Err(e);
        }
        self.release_tree_blocks(&released_old);
        Ok(data.len())
    }

    /// Reads and SHA-256-verifies every block and the full-file digest of `path`.
    pub fn read_file(&self, path: &str) -> Result<Vec<u8>, &'static str> {
        let norm = normalize_path(path)?;
        let inode = self.root_trees[self.active_slot]
            .files
            .get(&norm)
            .ok_or("cowfs: file not found")?;
        let mut out = Vec::with_capacity(inode.size);
        for &bid in &inode.blocks {
            let bytes = self.read_verified_block(bid)?;
            out.extend_from_slice(bytes);
        }
        if out.len() != inode.size {
            return Err("cowfs: reconstructed size mismatch");
        }
        if !ct_eq(&sha256::digest(&out), &inode.file_hash) {
            return Err("cowfs: file digest mismatch (silent bit-rot detected)");
        }
        Ok(out)
    }

    /// Deletes `path` and releases unreferenced physical blocks.
    pub fn remove_file(&mut self, path: &str) -> Result<(), &'static str> {
        let norm = normalize_path(path)?;
        let mut next_files = self.root_trees[self.active_slot].files.clone();
        let removed = next_files.remove(&norm).ok_or("cowfs: file not found")?;
        self.commit_root(next_files)?;
        self.release_tree_blocks(&removed.blocks);
        Ok(())
    }

    /// Performs an O(1) zero-copy clone of `src` to `dst` sharing all block extents
    /// and incrementing each shared block's reference count.
    pub fn clone_file(&mut self, src: &str, dst: &str) -> Result<(), &'static str> {
        let src_norm = normalize_path(src)?;
        let dst_norm = normalize_path(dst)?;
        let src_inode = self.root_trees[self.active_slot]
            .files
            .get(&src_norm)
            .cloned()
            .ok_or("cowfs: source file not found")?;
        let old_dst_blocks = self.root_trees[self.active_slot]
            .files
            .get(&dst_norm)
            .map(|ino| ino.blocks.clone())
            .unwrap_or_default();

        for &bid in &src_inode.blocks {
            self.retain_block(bid)?;
        }

        let next_gen = self.superblocks[self.active_slot].generation + 1;
        let inode_id = self.next_inode_id()?;
        let mut next_files = self.root_trees[self.active_slot].files.clone();
        next_files.insert(
            dst_norm,
            CowInode {
                inode_id,
                size: src_inode.size,
                blocks: src_inode.blocks.clone(),
                generation: next_gen,
                file_hash: src_inode.file_hash,
            },
        );

        if let Err(e) = self.commit_root(next_files) {
            self.release_tree_blocks(&src_inode.blocks);
            return Err(e);
        }
        self.release_tree_blocks(&old_dst_blocks);
        Ok(())
    }

    /// Captures an instant immutable filesystem snapshot sharing all active blocks.
    pub fn create_snapshot(&mut self, name: &str) -> Result<u64, &'static str> {
        let clean = valid_snap_name(name)?;
        if self.snapshots.contains_key(clean) {
            return Err("cowfs: snapshot already exists");
        }
        let snap_root = self.root_trees[self.active_slot].clone();
        let mut retained = Vec::new();
        for ino in snap_root.files.values() {
            for &bid in &ino.blocks {
                if let Err(e) = self.retain_block(bid) {
                    self.release_tree_blocks(&retained);
                    return Err(e);
                }
                retained.push(bid);
            }
        }
        let snap_gen = snap_root.generation;
        self.snapshots
            .insert(String::from(clean), SnapshotEntry { root: snap_root });
        Ok(snap_gen)
    }

    /// Atomically rolls back the active root tree to snapshot `name` via a dual-slot
    /// superblock generation flip while preserving the snapshot itself.
    pub fn rollback_snapshot(&mut self, name: &str) -> Result<u64, &'static str> {
        let clean = valid_snap_name(name)?;
        let snap_files = self
            .snapshots
            .get(clean)
            .ok_or("cowfs: snapshot not found")?
            .root
            .files
            .clone();

        // Retain snapshot blocks for the new active tree before releasing old ones.
        let mut retained = Vec::new();
        for ino in snap_files.values() {
            for &bid in &ino.blocks {
                if let Err(e) = self.retain_block(bid) {
                    self.release_tree_blocks(&retained);
                    return Err(e);
                }
                retained.push(bid);
            }
        }

        let old_active_blocks: Vec<BlockId> = self.root_trees[self.active_slot]
            .files
            .values()
            .flat_map(|ino| ino.blocks.iter().copied())
            .collect();

        let new_gen = match self.commit_root(snap_files) {
            Ok(g) => g,
            Err(e) => {
                self.release_tree_blocks(&retained);
                return Err(e);
            }
        };
        self.release_tree_blocks(&old_active_blocks);
        Ok(new_gen)
    }

    /// Deletes snapshot `name` and frees any physical blocks whose refcount reaches `0`.
    pub fn delete_snapshot(&mut self, name: &str) -> Result<(), &'static str> {
        let clean = valid_snap_name(name)?;
        let entry = self
            .snapshots
            .remove(clean)
            .ok_or("cowfs: snapshot not found")?;
        let blocks: Vec<BlockId> = entry
            .root
            .files
            .values()
            .flat_map(|ino| ino.blocks.iter().copied())
            .collect();
        self.release_tree_blocks(&blocks);
        Ok(())
    }

    /// Lists all active file paths in deterministic lexicographical order.
    pub fn list_files(&self) -> Vec<String> {
        self.root_trees[self.active_slot]
            .files
            .keys()
            .cloned()
            .collect()
    }

    /// Lists all stored snapshot names in deterministic lexicographical order.
    pub fn list_snapshots(&self) -> Vec<String> {
        self.snapshots.keys().cloned().collect()
    }

    /// Returns the ordered block extent IDs backing `path` in the active root tree.
    pub fn file_blocks(&self, path: &str) -> Option<Vec<BlockId>> {
        let norm = normalize_path(path).ok()?;
        self.root_trees[self.active_slot]
            .files
            .get(&norm)
            .map(|ino| ino.blocks.clone())
    }

    /// Returns the live reference count of physical block `block_id`.
    pub fn block_refcount(&self, block_id: BlockId) -> Option<u64> {
        self.blocks.get(&block_id).map(|b| b.refcount)
    }

    /// Scrubs every stored block in the filesystem and reports any SHA-256 mismatch
    /// caused by silent storage bit-rot.
    pub fn scrub_and_detect_bitrot(&self) -> ScrubReport {
        let mut healthy_blocks = 0usize;
        let mut corrupted_blocks = Vec::new();
        for (&bid, blk) in &self.blocks {
            let actual = sha256::digest(&blk.data);
            if ct_eq(&actual, &blk.checksum) {
                healthy_blocks += 1;
            } else {
                corrupted_blocks.push(bid);
            }
        }
        ScrubReport {
            scanned_blocks: self.blocks.len(),
            healthy_blocks,
            corrupted_blocks,
        }
    }

    /// Returns aggregate storage, sharing, and superblock generation metrics.
    pub fn stats(&self) -> CowFsStats {
        let active = &self.root_trees[self.active_slot];
        let logical_bytes: usize = active.files.values().map(|i| i.size).sum();
        let stored_bytes: usize = self.blocks.values().map(|b| b.data.len()).sum();
        let total_refs: u64 = self.blocks.values().map(|b| b.refcount).sum();
        CowFsStats {
            file_count: active.files.len(),
            snapshot_count: self.snapshots.len(),
            unique_blocks: self.blocks.len(),
            total_refs,
            logical_bytes,
            stored_bytes,
            generation: self.superblocks[self.active_slot].generation,
            active_slot: self.active_slot,
        }
    }
}

/// Runs end-to-end verification of `CowFs`:
/// 1. O(1) zero-copy `clone_file` sharing physical block IDs and refcounts.
/// 2. Block-level Copy-on-Write isolation leaving original & clone untouched.
/// 3. Instant snapshot creation and atomic rollback after mutation & deletion.
/// 4. Dual-slot atomic superblock generation flip & corrupted-slot recovery.
/// 5. Silent 1-bit block corruption caught by `scrub_and_detect_bitrot` and `read_file`.
pub fn cowfs_selftest() -> bool {
    let mut fs = CowFs::new();
    let gen_init = fs.active_superblock().generation;
    let slot_init = fs.active_superblock().slot_index;

    // Create a 2-block (8 KiB) file.
    let mut orig = vec![0u8; COW_BLOCK_SIZE * 2];
    orig[..COW_BLOCK_SIZE].fill(b'A');
    orig[COW_BLOCK_SIZE..].fill(b'B');
    if fs.write_file("/etc/kernel.img", &orig).is_err() {
        return false;
    }
    let Some(orig_blocks) = fs.file_blocks("/etc/kernel.img") else {
        return false;
    };
    if orig_blocks.len() != 2 || fs.active_superblock().generation != gen_init + 1 {
        return false;
    }
    // Superblock must have flipped to the alternate slot.
    if fs.active_superblock().slot_index == slot_init {
        return false;
    }

    // O(1) zero-copy clone shares the exact same block IDs with refcount == 2.
    if fs.clone_file("/etc/kernel.img", "/etc/kernel.clone").is_err() {
        return false;
    }
    let Some(clone_blocks) = fs.file_blocks("/etc/kernel.clone") else {
        return false;
    };
    if clone_blocks != orig_blocks
        || fs.block_refcount(orig_blocks[0]) != Some(2)
        || fs.block_refcount(orig_blocks[1]) != Some(2)
    {
        return false;
    }

    // Snapshot captures both files without duplicating physical blocks.
    let unique_before_snap = fs.stats().unique_blocks;
    if fs.create_snapshot("clean").is_err() || fs.stats().unique_blocks != unique_before_snap {
        return false;
    }
    if fs.block_refcount(orig_blocks[0]) != Some(4) {
        return false;
    }

    // Block-level CoW write mutates ONLY block 0 of the clone; block 1 stays shared.
    if fs.write_at("/etc/kernel.clone", 12, b"COW!").is_err() {
        return false;
    }
    let Some(after_cow) = fs.file_blocks("/etc/kernel.clone") else {
        return false;
    };
    if after_cow[0] == orig_blocks[0] || after_cow[1] != orig_blocks[1] {
        return false;
    }
    if fs.read_file("/etc/kernel.img").ok().as_deref() != Some(orig.as_slice()) {
        return false;
    }
    let Ok(clone_data) = fs.read_file("/etc/kernel.clone") else {
        return false;
    };
    if &clone_data[12..16] != b"COW!" || clone_data[COW_BLOCK_SIZE] != b'B' {
        return false;
    }

    // Delete original file, then roll back snapshot "clean" to restore exact pre-mutation state.
    if fs.remove_file("/etc/kernel.img").is_err() {
        return false;
    }
    if fs.read_file("/etc/kernel.img").is_ok() {
        return false;
    }
    if fs.rollback_snapshot("clean").is_err() {
        return false;
    }
    if fs.read_file("/etc/kernel.img").ok().as_deref() != Some(orig.as_slice())
        || fs.read_file("/etc/kernel.clone").ok().as_deref() != Some(orig.as_slice())
    {
        return false;
    }

    // Verify dual-slot superblock integrity and silent fallback when inactive slot is torn.
    let active_idx = fs.active_slot;
    let inactive_idx = active_idx ^ 1;
    let saved_inactive_crc = fs.superblocks[inactive_idx].crc32;
    fs.superblocks[inactive_idx].crc32 ^= 0xDEAD_BEEF;
    if CowFs::verify_superblock(&fs.superblocks[inactive_idx]) {
        return false;
    }
    if fs.recover_active_slot() != Ok(active_idx) {
        return false;
    }
    fs.superblocks[inactive_idx].crc32 = saved_inactive_crc;

    // Clean scrub before injecting bit-rot.
    let clean_scrub = fs.scrub_and_detect_bitrot();
    if !clean_scrub.corrupted_blocks.is_empty()
        || clean_scrub.healthy_blocks != clean_scrub.scanned_blocks
    {
        return false;
    }

    // Flip 1 bit inside block 0 and confirm BOTH scrub and read_file catch silent bit-rot.
    let victim = orig_blocks[0];
    if let Some(blk) = fs.blocks.get_mut(&victim) {
        blk.data[99] ^= 0x01;
    } else {
        return false;
    }
    let bad_scrub = fs.scrub_and_detect_bitrot();
    if bad_scrub.corrupted_blocks != vec![victim] {
        return false;
    }
    if fs.read_file("/etc/kernel.img").is_ok() {
        return false;
    }

    true
}
