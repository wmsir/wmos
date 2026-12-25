//! Pure-Rust `#![no_std]` Production `ext4` JBD2 Journal Replay & Filesystem Consistency Auto-Repair (`fsck`).
//!
//! Features:
//! - Authentic JBD2 big-endian header (`JBD2_MAGIC_NUMBER = 0xC03B_3998`, descriptor/commit/revoke/superblock v1+v2)
//!   two-pass transaction scanner and atomic replay (`replay_jbd2_journal`), honoring `JBD2_FLAG_ESCAPE`,
//!   `JBD2_FLAG_SAME_UUID`, `JBD2_FLAG_DELETED`, `JBD2_FLAG_LAST_TAG`, 64-bit tags, and revoke lists.
//! - Committed vs. uncommitted (torn power-loss) transaction isolation: replays ONLY complete committed transactions
//!   in sequence order and cleanly discards torn/uncommitted tail transactions.
//! - Full `ext4` consistency checker and auto-repair (`fsck_verify_and_repair`): validates `0xEF53` superblock,
//!   block/inode bounds, metadata bitmap reservations, orphan inode cleanup, group & global free-block/free-inode
//!   count reconciliation, `GDT_CSUM` CRC-16 recalculation, and post-repair clean verification.

#![allow(dead_code)]

use alloc::collections::BTreeMap;
use alloc::vec;
use alloc::vec::Vec;

/// Authentic `ext4` on-disk constants.
pub const EXT4_SUPER_MAGIC: u16 = 0xEF53;
pub const EXT4_VALID_FS: u16 = 0x0001;
pub const EXT4_ERROR_FS: u16 = 0x0002;
pub const EXT4_ORPHAN_FS: u16 = 0x0004;
pub const EXT4_ROOT_INO: u32 = 2;
pub const EXT4_JOURNAL_INO_DEFAULT: u32 = 8;
pub const EXT4_EXTENTS_FL: u32 = 0x0008_0000;
pub const EXT4_EXTENT_MAGIC: u16 = 0xF30A;
pub const EXT4_COMPAT_HAS_JOURNAL: u32 = 0x0004;
pub const EXT4_INCOMPAT_64BIT: u32 = 0x0080;
pub const EXT4_RO_COMPAT_GDT_CSUM: u32 = 0x0010;

/// Authentic JBD2 big-endian header magic and block type discriminants (`include/linux/jbd2.h`).
pub const JBD2_MAGIC_NUMBER: u32 = 0xC03B_3998;
pub const JBD2_DESCRIPTOR_BLOCK: u32 = 1;
pub const JBD2_COMMIT_BLOCK: u32 = 2;
pub const JBD2_SUPERBLOCK_V1: u32 = 3;
pub const JBD2_SUPERBLOCK_V2: u32 = 4;
pub const JBD2_REVOKE_BLOCK: u32 = 5;

/// Authentic JBD2 descriptor tag flags.
pub const JBD2_FLAG_ESCAPE: u16 = 0x0001;
pub const JBD2_FLAG_SAME_UUID: u16 = 0x0002;
pub const JBD2_FLAG_DELETED: u16 = 0x0004;
pub const JBD2_FLAG_LAST_TAG: u16 = 0x0008;

/// Authentic JBD2 incompat feature flags.
pub const JBD2_FEATURE_INCOMPAT_REVOKE: u32 = 0x0001;
pub const JBD2_FEATURE_INCOMPAT_64BIT: u32 = 0x0002;
pub const JBD2_FEATURE_INCOMPAT_CSUM_V2: u32 = 0x0008;

const EXT4_SB_OFFSET: usize = 1024;
const EXT4_SB_SIZE: usize = 1024;

/// Parsed 12-byte big-endian JBD2 block header (`journal_header_t`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Jbd2Header {
    pub magic: u32,
    pub block_type: u32,
    pub sequence: u32,
}

impl Jbd2Header {
    /// Decodes a JBD2 big-endian header from the start of a journal block.
    pub fn parse(block: &[u8]) -> Option<Self> {
        if block.len() < 12 {
            return None;
        }
        let magic = be32(block, 0);
        if magic != JBD2_MAGIC_NUMBER {
            return None;
        }
        Some(Self {
            magic,
            block_type: be32(block, 4),
            sequence: be32(block, 8),
        })
    }
}

/// Summary returned by [`replay_jbd2_journal`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Jbd2ReplaySummary {
    pub journal_present: bool,
    pub was_dirty: bool,
    pub start_sequence: u32,
    pub end_sequence: u32,
    pub replayed_txns: usize,
    pub replayed_blocks: usize,
    pub discarded_incomplete_txns: usize,
    pub journal_clean: bool,
}

/// Comprehensive report produced by [`fsck_verify_and_repair`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FsckReport {
    pub superblock_ok: bool,
    pub replayed_txns: usize,
    pub discarded_incomplete_txns: usize,
    pub repaired_inconsistencies: usize,
    pub clean: bool,
}

#[derive(Clone, Copy)]
struct JournalTag {
    fs_block: u64,
    checksum: u16,
    flags: u16,
}

#[derive(Clone, Copy)]
struct JournalWrite {
    fs_block: u64,
    journal_phys_block: u64,
    escaped: bool,
    deleted: bool,
}

struct CommittedTxn {
    seq: u32,
    writes: Vec<JournalWrite>,
    revokes: Vec<u64>,
}

struct ParsedSuperblock {
    inodes_count: u32,
    blocks_count: u32,
    free_blocks: u32,
    free_inodes: u32,
    first_data_block: u32,
    block_size: usize,
    blocks_per_group: u32,
    inodes_per_group: u32,
    state: u16,
    first_ino: u32,
    inode_size: usize,
    compat: u32,
    incompat: u32,
    ro_compat: u32,
    uuid: [u8; 16],
    journal_ino: u32,
    last_orphan: u32,
    desc_size: usize,
}

#[inline]
fn le16(b: &[u8], off: usize) -> u16 {
    u16::from_le_bytes([b[off], b[off + 1]])
}

#[inline]
fn le32(b: &[u8], off: usize) -> u32 {
    u32::from_le_bytes([b[off], b[off + 1], b[off + 2], b[off + 3]])
}

#[inline]
fn be16(b: &[u8], off: usize) -> u16 {
    u16::from_be_bytes([b[off], b[off + 1]])
}

#[inline]
fn be32(b: &[u8], off: usize) -> u32 {
    u32::from_be_bytes([b[off], b[off + 1], b[off + 2], b[off + 3]])
}

#[inline]
fn be64(b: &[u8], off: usize) -> u64 {
    u64::from_be_bytes([
        b[off],
        b[off + 1],
        b[off + 2],
        b[off + 3],
        b[off + 4],
        b[off + 5],
        b[off + 6],
        b[off + 7],
    ])
}

#[inline]
fn put_le16(b: &mut [u8], off: usize, v: u16) {
    let bytes = v.to_le_bytes();
    b[off] = bytes[0];
    b[off + 1] = bytes[1];
}

#[inline]
fn put_le32(b: &mut [u8], off: usize, v: u32) {
    b[off..off + 4].copy_from_slice(&v.to_le_bytes());
}

#[inline]
fn put_be16(b: &mut [u8], off: usize, v: u16) {
    let bytes = v.to_be_bytes();
    b[off] = bytes[0];
    b[off + 1] = bytes[1];
}

#[inline]
fn put_be32(b: &mut [u8], off: usize, v: u32) {
    b[off..off + 4].copy_from_slice(&v.to_be_bytes());
}

fn crc16_update(mut crc: u16, bytes: &[u8]) -> u16 {
    for &b in bytes {
        crc ^= b as u16;
        for _ in 0..8 {
            if (crc & 1) != 0 {
                crc = (crc >> 1) ^ 0xA001;
            } else {
                crc >>= 1;
            }
        }
    }
    crc
}

#[inline]
fn block_range(blk: u64, block_size: usize, image_len: usize) -> Option<(usize, usize)> {
    let start = usize::try_from(blk).ok()?.checked_mul(block_size)?;
    let end = start.checked_add(block_size)?;
    if end <= image_len {
        Some((start, end))
    } else {
        None
    }
}

#[inline]
fn bitmap_get(bitmap: &[u8], bit: usize) -> bool {
    let byte = bit / 8;
    let mask = 1u8 << (bit % 8);
    byte < bitmap.len() && (bitmap[byte] & mask) != 0
}

#[inline]
fn bitmap_set(bitmap: &mut [u8], bit: usize) {
    let byte = bit / 8;
    let mask = 1u8 << (bit % 8);
    if byte < bitmap.len() {
        bitmap[byte] |= mask;
    }
}

#[inline]
fn bitmap_clear(bitmap: &mut [u8], bit: usize) {
    let byte = bit / 8;
    let mask = 1u8 << (bit % 8);
    if byte < bitmap.len() {
        bitmap[byte] &= !mask;
    }
}

#[inline]
fn jbd2_next_pos(pos: usize, first: usize, maxlen: usize) -> usize {
    let next = pos + 1;
    if next >= maxlen { first } else { next }
}

fn crc32c_update(mut crc: u32, bytes: &[u8]) -> u32 {
    for &b in bytes {
        crc ^= b as u32;
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0x82F6_3B78u32 & mask);
        }
    }
    crc
}

/// Computes the 16-bit JBD2 v2 descriptor tag checksum (`t_checksum`) over `(j_uuid, sequence, data_block)`.
pub fn jbd2_tag_csum16(j_uuid: &[u8; 16], seq: u32, journal_data_block: &[u8]) -> u16 {
    let mut crc = 0xFFFF_FFFFu32;
    crc = crc32c_update(crc, j_uuid);
    crc = crc32c_update(crc, &seq.to_be_bytes());
    crc = crc32c_update(crc, journal_data_block);
    (!crc) as u16
}

fn parse_descriptor_tags(block: &[u8], is_64bit: bool) -> Vec<JournalTag> {
    let mut tags = Vec::new();
    let tag_base = if is_64bit { 12 } else { 8 };
    let mut off = 12usize;
    while off + tag_base <= block.len() {
        let lo = be32(block, off) as u64;
        let checksum = be16(block, off + 4);
        let flags = be16(block, off + 6);
        let hi = if is_64bit {
            be32(block, off + 8) as u64
        } else {
            0
        };
        let fs_block = (hi << 32) | lo;
        tags.push(JournalTag {
            fs_block,
            checksum,
            flags,
        });
        off += tag_base;
        if (flags & JBD2_FLAG_SAME_UUID) == 0 {
            off = off.saturating_add(16);
        }
        if (flags & JBD2_FLAG_LAST_TAG) != 0 {
            break;
        }
    }
    tags
}

fn parse_revoke_block(block: &[u8], is_64bit: bool) -> Vec<u64> {
    let mut out = Vec::new();
    if block.len() < 16 {
        return out;
    }
    let count_bytes = (be32(block, 12) as usize).min(block.len());
    let stride = if is_64bit { 8 } else { 4 };
    let mut off = 16usize;
    while off + stride <= count_bytes {
        let blk = if is_64bit {
            be64(block, off)
        } else {
            be32(block, off) as u64
        };
        out.push(blk);
        off += stride;
    }
    out
}

/// Scans a JBD2 journal located at `journal_blocks` and atomically replays ONLY complete committed transactions.
///
/// Any trailing torn/uncommitted transaction lacking a matching `JBD2_COMMIT_BLOCK` is cleanly discarded
/// without mutating filesystem target blocks. Once recovery completes, `s_sequence` is advanced and `s_start`
/// is cleared to `0` to mark the journal cleanly checkpointed.
pub fn replay_jbd2_journal(
    image: &mut [u8],
    journal_blocks: &[u64],
    block_size: usize,
) -> Result<Jbd2ReplaySummary, &'static str> {
    if block_size < 1024 || !block_size.is_power_of_two() {
        return Err("Invalid JBD2 block size");
    }
    if journal_blocks.is_empty() {
        return Err("Empty JBD2 journal block list");
    }
    let sb_phys = journal_blocks[0];
    let (sb_s, sb_e) = block_range(sb_phys, block_size, image.len())
        .ok_or("JBD2 superblock block out of image bounds")?;
    let sb_hdr = Jbd2Header::parse(&image[sb_s..sb_e]).ok_or("Invalid JBD2 magic number")?;
    if sb_hdr.block_type != JBD2_SUPERBLOCK_V1 && sb_hdr.block_type != JBD2_SUPERBLOCK_V2 {
        return Err("Unexpected JBD2 superblock block type");
    }

    let j_bs = be32(&image[sb_s..sb_e], 12) as usize;
    if j_bs != block_size {
        return Err("JBD2 block size mismatch with ext4 superblock");
    }
    let j_maxlen = (be32(&image[sb_s..sb_e], 16) as usize).min(journal_blocks.len());
    let j_first = be32(&image[sb_s..sb_e], 20) as usize;
    let start_seq = be32(&image[sb_s..sb_e], 24);
    let j_start = be32(&image[sb_s..sb_e], 28) as usize;
    let j_incompat = if sb_hdr.block_type == JBD2_SUPERBLOCK_V2 {
        be32(&image[sb_s..sb_e], 40)
    } else {
        0
    };
    let is_64bit = (j_incompat & JBD2_FEATURE_INCOMPAT_64BIT) != 0;
    let has_tag_csum = sb_hdr.block_type == JBD2_SUPERBLOCK_V2
        && (j_incompat & JBD2_FEATURE_INCOMPAT_CSUM_V2) != 0;
    let mut j_uuid = [0u8; 16];
    if sb_e - sb_s >= 64 {
        j_uuid.copy_from_slice(&image[sb_s + 48..sb_s + 64]);
    }

    if j_first == 0 || j_first >= j_maxlen {
        return Err("JBD2 superblock log bounds invalid");
    }

    // s_start == 0 means the journal was cleanly unmounted / checkpointed: no replay required.
    if j_start == 0 {
        return Ok(Jbd2ReplaySummary {
            journal_present: true,
            was_dirty: false,
            start_sequence: start_seq,
            end_sequence: start_seq,
            replayed_txns: 0,
            replayed_blocks: 0,
            discarded_incomplete_txns: 0,
            journal_clean: true,
        });
    }
    if j_start < j_first || j_start >= j_maxlen {
        return Err("JBD2 s_start points outside journal log region");
    }

    // Pass 1: Scan journal log for complete committed transactions and detect torn power-loss transactions.
    let log_capacity = j_maxlen - j_first;
    let mut pos = j_start;
    let mut scanned = 0usize;
    let mut expected_seq = start_seq;
    let mut committed: Vec<CommittedTxn> = Vec::new();
    let mut pending_writes: Vec<JournalWrite> = Vec::new();
    let mut pending_revokes: Vec<u64> = Vec::new();
    let mut saw_txn_start = false;
    let mut discarded_incomplete = 0usize;

    while scanned < log_capacity {
        let j_phys = journal_blocks[pos];
        let Some((bs, be)) = block_range(j_phys, block_size, image.len()) else {
            if saw_txn_start {
                discarded_incomplete += 1;
            }
            break;
        };
        let Some(hdr) = Jbd2Header::parse(&image[bs..be]) else {
            if saw_txn_start {
                discarded_incomplete += 1;
            }
            break;
        };
        if hdr.sequence != expected_seq {
            if saw_txn_start {
                discarded_incomplete += 1;
            }
            break;
        }

        match hdr.block_type {
            JBD2_DESCRIPTOR_BLOCK => {
                saw_txn_start = true;
                let tags = parse_descriptor_tags(&image[bs..be], is_64bit);
                pos = jbd2_next_pos(pos, j_first, j_maxlen);
                scanned += 1;

                // Handle empty checkpoint descriptor (single tag with fs_block == 0 immediately followed by commit).
                let is_empty_checkpoint = tags.len() == 1
                    && tags[0].fs_block == 0
                    && (tags[0].flags & JBD2_FLAG_LAST_TAG) != 0
                    && scanned < log_capacity
                    && block_range(journal_blocks[pos], block_size, image.len())
                        .and_then(|(ns, ne)| Jbd2Header::parse(&image[ns..ne]))
                        .map(|nh| nh.block_type == JBD2_COMMIT_BLOCK && nh.sequence == expected_seq)
                        .unwrap_or(false);

                if !is_empty_checkpoint {
                    let mut truncated = false;
                    let mut bad_tag_csum = false;
                    for tag in tags {
                        if scanned >= log_capacity {
                            truncated = true;
                            break;
                        }
                        let data_phys = journal_blocks[pos];
                        let Some((ds, de)) = block_range(data_phys, block_size, image.len()) else {
                            truncated = true;
                            break;
                        };
                        if has_tag_csum {
                            let expected_csum =
                                jbd2_tag_csum16(&j_uuid, expected_seq, &image[ds..de]);
                            if tag.checksum != expected_csum {
                                bad_tag_csum = true;
                                break;
                            }
                        }
                        pending_writes.push(JournalWrite {
                            fs_block: tag.fs_block,
                            journal_phys_block: data_phys,
                            escaped: (tag.flags & JBD2_FLAG_ESCAPE) != 0,
                            deleted: (tag.flags & JBD2_FLAG_DELETED) != 0,
                        });
                        pos = jbd2_next_pos(pos, j_first, j_maxlen);
                        scanned += 1;
                    }
                    if truncated || bad_tag_csum {
                        pending_writes.clear();
                        pending_revokes.clear();
                        saw_txn_start = false;
                        discarded_incomplete += 1;
                        break;
                    }
                }
            }
            JBD2_REVOKE_BLOCK => {
                saw_txn_start = true;
                let revoked = parse_revoke_block(&image[bs..be], is_64bit);
                pending_revokes.extend(revoked);
                pos = jbd2_next_pos(pos, j_first, j_maxlen);
                scanned += 1;
            }
            JBD2_COMMIT_BLOCK => {
                committed.push(CommittedTxn {
                    seq: expected_seq,
                    writes: core::mem::take(&mut pending_writes),
                    revokes: core::mem::take(&mut pending_revokes),
                });
                saw_txn_start = false;
                expected_seq = expected_seq.wrapping_add(1);
                pos = jbd2_next_pos(pos, j_first, j_maxlen);
                scanned += 1;
            }
            _ => {
                if saw_txn_start {
                    discarded_incomplete += 1;
                }
                break;
            }
        }
    }

    // If log filled while inside an uncommitted transaction, count it as discarded.
    if scanned >= log_capacity && saw_txn_start {
        discarded_incomplete += 1;
    }

    // Build revoke ceiling table from committed transactions only.
    let mut revoke_max_seq: BTreeMap<u64, u32> = BTreeMap::new();
    for txn in &committed {
        for &blk in &txn.revokes {
            let entry = revoke_max_seq.entry(blk).or_insert(0);
            if txn.seq > *entry {
                *entry = txn.seq;
            }
        }
    }

    // Pass 2: Atomically replay all committed transactions in sequence order.
    let mut replayed_blocks = 0usize;
    let mut scratch = vec![0u8; block_size];
    for txn in &committed {
        for w in &txn.writes {
            if w.deleted {
                continue;
            }
            if let Some(&rev_seq) = revoke_max_seq.get(&w.fs_block) {
                if rev_seq >= txn.seq {
                    continue;
                }
            }
            let Some((src_s, src_e)) = block_range(w.journal_phys_block, block_size, image.len()) else {
                continue;
            };
            let Some((dst_s, dst_e)) = block_range(w.fs_block, block_size, image.len()) else {
                continue;
            };
            scratch.copy_from_slice(&image[src_s..src_e]);
            if w.escaped {
                put_be32(&mut scratch, 0, JBD2_MAGIC_NUMBER);
            }
            image[dst_s..dst_e].copy_from_slice(&scratch);
            replayed_blocks += 1;
        }
    }

    // Checkpoint JBD2 superblock: advance s_sequence and clear s_start = 0 (clean).
    let next_seq = expected_seq.max(1);
    put_be32(&mut image[sb_s..sb_e], 24, next_seq);
    put_be32(&mut image[sb_s..sb_e], 28, 0);

    Ok(Jbd2ReplaySummary {
        journal_present: true,
        was_dirty: true,
        start_sequence: start_seq,
        end_sequence: next_seq,
        replayed_txns: committed.len(),
        replayed_blocks,
        discarded_incomplete_txns: discarded_incomplete,
        journal_clean: true,
    })
}

fn parse_superblock(image: &[u8]) -> Option<ParsedSuperblock> {
    if image.len() < EXT4_SB_OFFSET + EXT4_SB_SIZE {
        return None;
    }
    let sb = &image[EXT4_SB_OFFSET..EXT4_SB_OFFSET + EXT4_SB_SIZE];
    if le16(sb, 0x38) != EXT4_SUPER_MAGIC {
        return None;
    }
    let log_blk = le32(sb, 0x18);
    if log_blk > 4 {
        return None;
    }
    let block_size = 1024usize << log_blk;
    let inodes_count = le32(sb, 0x00);
    let blocks_count = le32(sb, 0x04);
    let free_blocks = le32(sb, 0x0C);
    let free_inodes = le32(sb, 0x10);
    let first_data_block = le32(sb, 0x14);
    let blocks_per_group = le32(sb, 0x20);
    let inodes_per_group = le32(sb, 0x28);
    if inodes_count == 0
        || blocks_count == 0
        || blocks_per_group == 0
        || inodes_per_group == 0
    {
        return None;
    }
    let needed_bytes = (blocks_count as usize).checked_mul(block_size)?;
    if image.len() < needed_bytes {
        return None;
    }
    let state = le16(sb, 0x3A);
    let rev_level = le32(sb, 0x4C);
    let first_ino = if rev_level >= 1 {
        le32(sb, 0x54).max(11)
    } else {
        11
    };
    let inode_size = if rev_level >= 1 {
        (le16(sb, 0x58) as usize).max(128)
    } else {
        128
    };
    if inode_size > block_size {
        return None;
    }
    let compat = le32(sb, 0x5C);
    let incompat = le32(sb, 0x60);
    let ro_compat = le32(sb, 0x64);
    let mut uuid = [0u8; 16];
    uuid.copy_from_slice(&sb[0x68..0x78]);
    let raw_j_ino = le32(sb, 0xE0);
    let journal_ino = if raw_j_ino != 0 {
        raw_j_ino
    } else {
        EXT4_JOURNAL_INO_DEFAULT
    };
    let last_orphan = le32(sb, 0xE8);
    let desc_size = if (incompat & EXT4_INCOMPAT_64BIT) != 0 {
        (le16(sb, 0xFE) as usize).max(64)
    } else {
        32
    };

    Some(ParsedSuperblock {
        inodes_count,
        blocks_count,
        free_blocks,
        free_inodes,
        first_data_block,
        block_size,
        blocks_per_group,
        inodes_per_group,
        state,
        first_ino,
        inode_size,
        compat,
        incompat,
        ro_compat,
        uuid,
        journal_ino,
        last_orphan,
        desc_size,
    })
}

fn bgdt_block(block_size: usize) -> u64 {
    if block_size == 1024 { 2 } else { 1 }
}

fn group_desc_offset(sb: &ParsedSuperblock, grp: u32) -> Option<(u64, usize)> {
    let byte_off = (grp as usize).checked_mul(sb.desc_size)?;
    let blk = bgdt_block(sb.block_size) + (byte_off / sb.block_size) as u64;
    let off = byte_off % sb.block_size;
    if off + 32 <= sb.block_size {
        Some((blk, off))
    } else {
        None
    }
}

fn compute_gdt_csum(sb: &ParsedSuperblock, grp: u32, desc_slice: &[u8]) -> u16 {
    let mut crc = crc16_update(0xFFFF, &sb.uuid);
    crc = crc16_update(crc, &grp.to_le_bytes());
    crc = crc16_update(crc, &desc_slice[0..0x1E]);
    if sb.desc_size > 32 && desc_slice.len() >= sb.desc_size {
        crc = crc16_update(crc, &desc_slice[0x20..sb.desc_size]);
    }
    crc
}

fn read_inode_bytes<'a>(image: &'a [u8], sb: &ParsedSuperblock, ino: u32) -> Option<&'a [u8]> {
    if ino == 0 || ino > sb.inodes_count {
        return None;
    }
    let grp = (ino - 1) / sb.inodes_per_group;
    let idx = ((ino - 1) % sb.inodes_per_group) as usize;
    let (gd_blk, gd_off) = group_desc_offset(sb, grp)?;
    let (gds, gde) = block_range(gd_blk, sb.block_size, image.len())?;
    let itable_blk = le32(&image[gds..gde], gd_off + 8) as u64;
    let byte_off = idx.checked_mul(sb.inode_size)?;
    let blk = itable_blk + (byte_off / sb.block_size) as u64;
    let off = byte_off % sb.block_size;
    let (bs, be) = block_range(blk, sb.block_size, image.len())?;
    if off + sb.inode_size <= be - bs {
        Some(&image[bs + off..bs + off + sb.inode_size])
    } else {
        None
    }
}

fn collect_inode_blocks(image: &[u8], sb: &ParsedSuperblock, ino: u32) -> Vec<u64> {
    let mut blocks = Vec::new();
    let Some(inode) = read_inode_bytes(image, sb, ino) else {
        return blocks;
    };
    if inode.len() < 128 {
        return blocks;
    }
    let flags = le32(inode, 0x20);
    let iblock = &inode[0x28..0x64];
    if (flags & EXT4_EXTENTS_FL) != 0 {
        let magic = le16(iblock, 0);
        let entries = le16(iblock, 2) as usize;
        let depth = le16(iblock, 6);
        if magic == EXT4_EXTENT_MAGIC && depth == 0 {
            let max_entries = entries.min(4);
            for i in 0..max_entries {
                let off = 12 + i * 12;
                let raw_len = le16(iblock, off + 4);
                let len = if raw_len > 32768 {
                    (raw_len - 32768) as u64
                } else {
                    raw_len as u64
                };
                let start_hi = le16(iblock, off + 6) as u64;
                let start_lo = le32(iblock, off + 8) as u64;
                let phys_start = (start_hi << 32) | start_lo;
                for k in 0..len {
                    let b = phys_start + k;
                    if b < sb.blocks_count as u64 {
                        blocks.push(b);
                    }
                }
            }
        }
    } else {
        for i in 0..12 {
            let b = le32(iblock, i * 4) as u64;
            if b != 0 && b < sb.blocks_count as u64 {
                blocks.push(b);
            }
        }
    }
    blocks
}

fn verify_post_repair_clean(image: &[u8], journal_blocks: &[u64]) -> bool {
    let Some(sb) = parse_superblock(image) else {
        return false;
    };
    if sb.state != EXT4_VALID_FS || sb.last_orphan != 0 {
        return false;
    }
    if (sb.compat & EXT4_COMPAT_HAS_JOURNAL) != 0 {
        let Some(&sb_phys) = journal_blocks.first() else {
            return false;
        };
        let Some((js, je)) = block_range(sb_phys, sb.block_size, image.len()) else {
            return false;
        };
        if Jbd2Header::parse(&image[js..je]).is_none() || be32(&image[js..je], 28) != 0 {
            return false;
        }
    }

    let data_blocks = sb.blocks_count.saturating_sub(sb.first_data_block);
    let group_count = data_blocks.div_ceil(sb.blocks_per_group).max(1);
    let mut sum_free_blocks = 0u32;
    let mut sum_free_inodes = 0u32;

    for grp in 0..group_count {
        let Some((gd_blk, gd_off)) = group_desc_offset(&sb, grp) else {
            return false;
        };
        let Some((gds, gde)) = block_range(gd_blk, sb.block_size, image.len()) else {
            return false;
        };
        let bb_blk = le32(&image[gds..gde], gd_off) as u64;
        let ib_blk = le32(&image[gds..gde], gd_off + 4) as u64;
        let gd_fb = le16(&image[gds..gde], gd_off + 12) as u32;
        let gd_fi = le16(&image[gds..gde], gd_off + 14) as u32;

        let grp_start = sb.first_data_block + grp * sb.blocks_per_group;
        let grp_blocks = sb
            .blocks_count
            .saturating_sub(grp_start)
            .min(sb.blocks_per_group) as usize;
        let Some((bbs, bbe)) = block_range(bb_blk, sb.block_size, image.len()) else {
            return false;
        };
        let actual_fb = (0..grp_blocks)
            .filter(|&bit| !bitmap_get(&image[bbs..bbe], bit))
            .count() as u32;
        if actual_fb != gd_fb {
            return false;
        }

        let grp_inodes = sb
            .inodes_count
            .saturating_sub(grp * sb.inodes_per_group)
            .min(sb.inodes_per_group) as usize;
        let Some((ibs, ibe)) = block_range(ib_blk, sb.block_size, image.len()) else {
            return false;
        };
        let actual_fi = (0..grp_inodes)
            .filter(|&bit| !bitmap_get(&image[ibs..ibe], bit))
            .count() as u32;
        if actual_fi != gd_fi {
            return false;
        }

        if (sb.ro_compat & EXT4_RO_COMPAT_GDT_CSUM) != 0 && gd_off + sb.desc_size <= sb.block_size {
            let expected_crc = compute_gdt_csum(&sb, grp, &image[gds + gd_off..gds + gd_off + sb.desc_size]);
            if le16(&image[gds..gde], gd_off + 0x1E) != expected_crc {
                return false;
            }
        }

        sum_free_blocks += actual_fb;
        sum_free_inodes += actual_fi;
    }

    sum_free_blocks == sb.free_blocks && sum_free_inodes == sb.free_inodes
}

/// Validates an `ext4` filesystem image, replays any committed JBD2 journal transactions (discarding torn
/// uncommitted ones), repairs bitmap/orphan/free-count/checksum inconsistencies, and verifies cleanliness.
pub fn fsck_verify_and_repair(image: &mut [u8]) -> FsckReport {
    let Some(mut sb) = parse_superblock(image) else {
        return FsckReport {
            superblock_ok: false,
            replayed_txns: 0,
            discarded_incomplete_txns: 0,
            repaired_inconsistencies: 0,
            clean: false,
        };
    };

    let mut replayed_txns = 0usize;
    let mut discarded_incomplete_txns = 0usize;
    let mut repaired = 0usize;
    let mut journal_blocks: Vec<u64> = Vec::new();

    // 1. Discover and replay JBD2 journal (if present).
    if (sb.compat & EXT4_COMPAT_HAS_JOURNAL) != 0 {
        journal_blocks = collect_inode_blocks(image, &sb, sb.journal_ino);
        if !journal_blocks.is_empty() {
            if let Ok(summary) = replay_jbd2_journal(image, &journal_blocks, sb.block_size) {
                replayed_txns = summary.replayed_txns;
                discarded_incomplete_txns = summary.discarded_incomplete_txns;
            }
            // Reload superblock in case a replayed transaction updated superblock metadata.
            if let Some(updated_sb) = parse_superblock(image) {
                sb = updated_sb;
            } else {
                return FsckReport {
                    superblock_ok: false,
                    replayed_txns,
                    discarded_incomplete_txns,
                    repaired_inconsistencies: repaired,
                    clean: false,
                };
            }
        }
    }

    // 2. Audit and repair every block group's block bitmap, inode bitmap, orphan inodes, and counts.
    let data_blocks = sb.blocks_count.saturating_sub(sb.first_data_block);
    let group_count = data_blocks.div_ceil(sb.blocks_per_group).max(1);
    let itable_blocks_per_grp = ((sb.inodes_per_group as usize)
        .saturating_mul(sb.inode_size)
        .div_ceil(sb.block_size)) as u64;
    let bgdt_start = bgdt_block(sb.block_size);
    let bgdt_blocks = ((group_count as usize)
        .saturating_mul(sb.desc_size)
        .div_ceil(sb.block_size)) as u64;

    let mut total_free_blocks = 0u32;
    let mut total_free_inodes = 0u32;

    for grp in 0..group_count {
        let Some((gd_blk, gd_off)) = group_desc_offset(&sb, grp) else {
            return FsckReport {
                superblock_ok: true,
                replayed_txns,
                discarded_incomplete_txns,
                repaired_inconsistencies: repaired,
                clean: false,
            };
        };
        let Some((gds, gde)) = block_range(gd_blk, sb.block_size, image.len()) else {
            return FsckReport {
                superblock_ok: true,
                replayed_txns,
                discarded_incomplete_txns,
                repaired_inconsistencies: repaired,
                clean: false,
            };
        };

        let bb_blk = le32(&image[gds..gde], gd_off) as u64;
        let ib_blk = le32(&image[gds..gde], gd_off + 4) as u64;
        let it_blk = le32(&image[gds..gde], gd_off + 8) as u64;
        let old_gd_fb = le16(&image[gds..gde], gd_off + 12) as u32;
        let old_gd_fi = le16(&image[gds..gde], gd_off + 14) as u32;

        let grp_start = sb.first_data_block as u64 + (grp as u64) * (sb.blocks_per_group as u64);
        let grp_blocks = (sb.blocks_count as u64)
            .saturating_sub(grp_start)
            .min(sb.blocks_per_group as u64) as usize;
        let grp_end = grp_start + grp_blocks as u64;

        // 2a. Repair inode bitmap reservations, reclaim dead orphan extents, and clear orphaned dead inode bits.
        let grp_inodes = sb
            .inodes_count
            .saturating_sub(grp * sb.inodes_per_group)
            .min(sb.inodes_per_group) as usize;
        let Some((ibs, ibe)) = block_range(ib_blk, sb.block_size, image.len()) else {
            return FsckReport {
                superblock_ok: true,
                replayed_txns,
                discarded_incomplete_txns,
                repaired_inconsistencies: repaired,
                clean: false,
            };
        };

        let mut orphan_reclaim_blocks: Vec<u64> = Vec::new();
        let mut live_data_blocks: Vec<u64> = Vec::new();

        for local_idx in 0..grp_inodes {
            let ino = grp * sb.inodes_per_group + (local_idx as u32) + 1;
            let mut allocated = bitmap_get(&image[ibs..ibe], local_idx);
            let is_reserved_sys = ino == EXT4_ROOT_INO
                || ((sb.compat & EXT4_COMPAT_HAS_JOURNAL) != 0 && ino == sb.journal_ino);

            if is_reserved_sys && !allocated {
                bitmap_set(&mut image[ibs..ibe], local_idx);
                allocated = true;
                repaired += 1;
            }
            if allocated && ino >= sb.first_ino {
                // Check inode table entry: if i_mode == 0 and i_links_count == 0, reclaim orphan extents and clear bit.
                let byte_off = local_idx * sb.inode_size;
                let blk = it_blk + (byte_off / sb.block_size) as u64;
                let off = byte_off % sb.block_size;
                let mut is_dead_orphan = false;
                if let Some((its, ite)) = block_range(blk, sb.block_size, image.len()) {
                    if off + 32 <= ite - its {
                        let i_mode = le16(&image[its + off..ite], 0);
                        let i_links = le16(&image[its + off..ite], 0x1A);
                        if i_mode == 0 && i_links == 0 {
                            is_dead_orphan = true;
                        }
                    }
                }
                if is_dead_orphan {
                    let dead_blks = collect_inode_blocks(image, &sb, ino);
                    orphan_reclaim_blocks.extend(dead_blks);
                    if let Some((its, ite)) = block_range(blk, sb.block_size, image.len()) {
                        if off + 0x64 <= ite - its {
                            image[its + off + 0x28..its + off + 0x64].fill(0);
                        }
                    }
                    bitmap_clear(&mut image[ibs..ibe], local_idx);
                    repaired += 1;
                    continue;
                }
            }
            if allocated && (ino == EXT4_ROOT_INO || ino >= sb.first_ino) {
                live_data_blocks.extend(collect_inode_blocks(image, &sb, ino));
            }
        }
        let actual_fi = (0..grp_inodes)
            .filter(|&bit| !bitmap_get(&image[ibs..ibe], bit))
            .count() as u32;

        // 2b. Repair missing metadata & live-extent reservations and free orphaned blocks in block bitmap.
        let Some((bbs, bbe)) = block_range(bb_blk, sb.block_size, image.len()) else {
            return FsckReport {
                superblock_ok: true,
                replayed_txns,
                discarded_incomplete_txns,
                repaired_inconsistencies: repaired,
                clean: false,
            };
        };
        let mut required_meta: Vec<u64> = Vec::new();
        if grp == 0 {
            required_meta.push(sb.first_data_block as u64);
            for k in 0..bgdt_blocks {
                required_meta.push(bgdt_start + k);
            }
        }
        required_meta.push(bb_blk);
        required_meta.push(ib_blk);
        for k in 0..itable_blocks_per_grp {
            required_meta.push(it_blk + k);
        }
        for &jb in &journal_blocks {
            if jb >= grp_start && jb < grp_end {
                required_meta.push(jb);
            }
        }
        for &lb in &live_data_blocks {
            if lb >= grp_start && lb < grp_end && !required_meta.contains(&lb) {
                required_meta.push(lb);
            }
        }
        for &ob in &orphan_reclaim_blocks {
            if ob >= grp_start && ob < grp_end && !required_meta.contains(&ob) {
                let bit = (ob - grp_start) as usize;
                if bitmap_get(&image[bbs..bbe], bit) {
                    bitmap_clear(&mut image[bbs..bbe], bit);
                    repaired += 1;
                }
            }
        }
        for b in required_meta {
            if b >= grp_start && b < grp_end {
                let bit = (b - grp_start) as usize;
                if !bitmap_get(&image[bbs..bbe], bit) {
                    bitmap_set(&mut image[bbs..bbe], bit);
                    repaired += 1;
                }
            }
        }
        let actual_fb = (0..grp_blocks)
            .filter(|&bit| !bitmap_get(&image[bbs..bbe], bit))
            .count() as u32;

        // 2c. Reconcile group descriptor free block/inode counts and CRC-16 checksum.
        let mut gd_dirty = false;
        if old_gd_fb != actual_fb {
            put_le16(&mut image[gds..gde], gd_off + 12, actual_fb as u16);
            repaired += 1;
            gd_dirty = true;
        }
        if old_gd_fi != actual_fi {
            put_le16(&mut image[gds..gde], gd_off + 14, actual_fi as u16);
            repaired += 1;
            gd_dirty = true;
        }
        if (sb.ro_compat & EXT4_RO_COMPAT_GDT_CSUM) != 0 && gd_off + sb.desc_size <= sb.block_size {
            let expected_crc =
                compute_gdt_csum(&sb, grp, &image[gds + gd_off..gds + gd_off + sb.desc_size]);
            let stored_crc = le16(&image[gds..gde], gd_off + 0x1E);
            if stored_crc != expected_crc {
                put_le16(&mut image[gds..gde], gd_off + 0x1E, expected_crc);
                if !gd_dirty {
                    repaired += 1;
                }
            }
        }

        total_free_blocks = total_free_blocks.saturating_add(actual_fb);
        total_free_inodes = total_free_inodes.saturating_add(actual_fi);
    }

    // 3. Reconcile superblock global free counts, orphan list head, and filesystem state flags.
    let sb_slice = &mut image[EXT4_SB_OFFSET..EXT4_SB_OFFSET + EXT4_SB_SIZE];
    if sb.free_blocks != total_free_blocks {
        put_le32(sb_slice, 0x0C, total_free_blocks);
        repaired += 1;
    }
    if sb.free_inodes != total_free_inodes {
        put_le32(sb_slice, 0x10, total_free_inodes);
        repaired += 1;
    }
    if sb.last_orphan != 0 {
        put_le32(sb_slice, 0xE8, 0);
        repaired += 1;
    }
    if sb.state != EXT4_VALID_FS {
        put_le16(sb_slice, 0x3A, EXT4_VALID_FS);
        repaired += 1;
    }

    // 4. Independent post-repair cleanliness verification.
    let clean = verify_post_repair_clean(image, &journal_blocks);
    FsckReport {
        superblock_ok: true,
        replayed_txns,
        discarded_incomplete_txns,
        repaired_inconsistencies: repaired,
        clean,
    }
}

fn write_extent_inode(
    image: &mut [u8],
    itable_start_blk: u64,
    block_size: usize,
    inode_size: usize,
    ino: u32,
    mode: u16,
    links: u16,
    size: u32,
    extent_phys_start: u64,
    extent_len: u16,
) {
    let idx = (ino - 1) as usize;
    let byte_off = idx * inode_size;
    let blk = itable_start_blk + (byte_off / block_size) as u64;
    let off = byte_off % block_size;
    let base = (blk as usize) * block_size + off;
    let raw = &mut image[base..base + inode_size];
    put_le16(raw, 0x00, mode);
    put_le32(raw, 0x04, size);
    put_le16(raw, 0x1A, links);
    put_le32(raw, 0x20, EXT4_EXTENTS_FL);
    // Extent header at 0x28: magic=0xF30A, entries=1, max=4, depth=0
    put_le16(raw, 0x28, EXT4_EXTENT_MAGIC);
    put_le16(raw, 0x2A, 1);
    put_le16(raw, 0x2C, 4);
    put_le16(raw, 0x2E, 0);
    // Extent entry 0 at 0x34: ee_block=0, ee_len, ee_start_hi, ee_start_lo
    put_le32(raw, 0x34, 0);
    put_le16(raw, 0x38, extent_len);
    put_le16(raw, 0x3A, (extent_phys_start >> 32) as u16);
    put_le32(raw, 0x3C, extent_phys_start as u32);
}

/// Builds a real in-memory 4 KiB-block `ext4` + JBD2 image, simulates a power cut mid-transaction #2 after
/// committed transaction #1 (plus bitmap/orphan inconsistencies), runs [`fsck_verify_and_repair`], and verifies
/// atomic replay, torn-transaction discard, bitmap repair, and idempotent clean re-check.
pub fn fsck_selftest() -> bool {
    // 0. Negative test: invalid superblock magic must be rejected cleanly.
    let mut bad_img = vec![0u8; 4096];
    let bad_rep = fsck_verify_and_repair(&mut bad_img);
    if bad_rep.superblock_ok || bad_rep.clean {
        return false;
    }

    // 1. Construct authentic 64-block (256 KiB) 4 KiB-block ext4 + JBD2 filesystem image.
    let block_size = 4096usize;
    let total_blocks = 64u32;
    let total_inodes = 32u32;
    let inode_size = 256usize;
    let mut image = vec![0u8; (total_blocks as usize) * block_size];

    // Block 0 @ offset 1024: ext4 superblock (with intentionally corrupted free counts + error/orphan flags).
    {
        let sb = &mut image[EXT4_SB_OFFSET..EXT4_SB_OFFSET + EXT4_SB_SIZE];
        put_le32(sb, 0x00, total_inodes);
        put_le32(sb, 0x04, total_blocks);
        put_le32(sb, 0x0C, 55); // Intentionally wrong global free block count
        put_le32(sb, 0x10, 29); // Intentionally wrong global free inode count
        put_le32(sb, 0x14, 0); // first_data_block = 0 for 4 KiB blocks
        put_le32(sb, 0x18, 2); // log_block_size = 2 -> 4096 bytes
        put_le32(sb, 0x20, total_blocks);
        put_le32(sb, 0x28, total_inodes);
        put_le16(sb, 0x38, EXT4_SUPER_MAGIC);
        put_le16(sb, 0x3A, EXT4_VALID_FS | EXT4_ERROR_FS | EXT4_ORPHAN_FS);
        put_le32(sb, 0x4C, 1); // s_rev_level = 1
        put_le32(sb, 0x54, 11); // s_first_ino = 11
        put_le16(sb, 0x58, inode_size as u16);
        put_le32(sb, 0x5C, EXT4_COMPAT_HAS_JOURNAL);
        put_le32(sb, 0x60, 0);
        put_le32(sb, 0x64, EXT4_RO_COMPAT_GDT_CSUM);
        sb[0x68..0x78].copy_from_slice(b"WMOS-EXT4-FSCK01");
        put_le32(sb, 0xE0, EXT4_JOURNAL_INO_DEFAULT);
        put_le32(sb, 0xE8, 12); // Simulated orphan inode 12
    }

    // Block 1: Group 0 Descriptor (bb=2, ib=3, itable=4..6, intentionally wrong counts + stale checksum).
    {
        let gd = &mut image[block_size..block_size + 32];
        put_le32(gd, 0x00, 2);
        put_le32(gd, 0x04, 3);
        put_le32(gd, 0x08, 4);
        put_le16(gd, 0x0C, 55); // Intentionally wrong bg_free_blocks_count
        put_le16(gd, 0x0E, 29); // Intentionally wrong bg_free_inodes_count
        put_le16(gd, 0x10, 1);
        put_le16(gd, 0x1E, 0x1234); // Intentionally stale CRC-16
    }

    // Block 2: Block Bitmap — mark system/journal/data blocks, but intentionally omit metadata block 5.
    {
        let bb = &mut image[2 * block_size..3 * block_size];
        for b in [0usize, 1, 2, 3, 4, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 24, 25, 26] {
            bitmap_set(bb, b);
        }
        // Block 5 (2nd half of inode table) deliberately left clear to test metadata bitmap auto-repair.
    }

    // Block 3: Inode Bitmap — inodes 1..=10 reserved + orphaned inode 12 (with zeroed inode table entry).
    {
        let ib = &mut image[3 * block_size..4 * block_size];
        for bit in 0..10 {
            bitmap_set(ib, bit);
        }
        bitmap_set(ib, 11); // Inode 12 (0-based bit 11) orphaned after crash
    }

    // Blocks 4..6: Inode table — root directory inode 2 (block 20) & JBD2 journal inode 8 (blocks 8..20).
    write_extent_inode(&mut image, 4, block_size, inode_size, EXT4_ROOT_INO, 0x41ED, 2, block_size as u32, 20, 1);
    write_extent_inode(
        &mut image,
        4,
        block_size,
        inode_size,
        EXT4_JOURNAL_INO_DEFAULT,
        0x8180,
        1,
        (12 * block_size) as u32,
        8,
        12,
    );

    // Pre-crash target data blocks on disk:
    let blk24_off = 24 * block_size;
    let blk25_off = 25 * block_size;
    let blk26_off = 26 * block_size;
    image[blk24_off..blk24_off + 20].copy_from_slice(b"OLD_STALE_DATA_BLK24");
    image[blk25_off..blk25_off + 22].copy_from_slice(b"INTACT_PRE_CRASH_BLK25");
    image[blk26_off..blk26_off + 20].copy_from_slice(b"OLD_STALE_DATA_BLK26");

    // 2. Populate JBD2 Journal in blocks 8..20 (12 blocks).
    // Journal block 0 (phys 8): JBD2 Superblock V2 (dirty: s_start=1, s_sequence=100).
    {
        let jsb = &mut image[8 * block_size..9 * block_size];
        put_be32(jsb, 0, JBD2_MAGIC_NUMBER);
        put_be32(jsb, 4, JBD2_SUPERBLOCK_V2);
        put_be32(jsb, 8, 0);
        put_be32(jsb, 12, block_size as u32);
        put_be32(jsb, 16, 12); // s_maxlen
        put_be32(jsb, 20, 1); // s_first
        put_be32(jsb, 24, 100); // s_sequence
        put_be32(jsb, 28, 1); // s_start (dirty!)
    }

    // Transaction #1 (seq=100, COMMITTED): updates block 24 + escaped-magic block 26.
    // Journal block 1 (phys 9): Descriptor block (2 tags).
    {
        let desc = &mut image[9 * block_size..10 * block_size];
        put_be32(desc, 0, JBD2_MAGIC_NUMBER);
        put_be32(desc, 4, JBD2_DESCRIPTOR_BLOCK);
        put_be32(desc, 8, 100);
        // Tag 0 at offset 12: fs_block=24, flags=SAME_UUID
        put_be32(desc, 12, 24);
        put_be16(desc, 18, JBD2_FLAG_SAME_UUID);
        // Tag 1 at offset 20: fs_block=26, flags=SAME_UUID | ESCAPE | LAST_TAG
        put_be32(desc, 20, 26);
        put_be16(desc, 26, JBD2_FLAG_SAME_UUID | JBD2_FLAG_ESCAPE | JBD2_FLAG_LAST_TAG);
    }
    // Journal block 2 (phys 10): Committed payload for block 24.
    image[10 * block_size..10 * block_size + 22].copy_from_slice(b"WMOS_TXN1_COMMITTED_OK");
    // Journal block 3 (phys 11): Committed payload for block 26 (first 4 bytes zeroed because JBD2_FLAG_ESCAPE set).
    image[11 * block_size + 4..11 * block_size + 21].copy_from_slice(b"_ESCAPED_MAGIC_OK");
    // Journal block 4 (phys 12): Commit block for seq=100.
    {
        let commit = &mut image[12 * block_size..13 * block_size];
        put_be32(commit, 0, JBD2_MAGIC_NUMBER);
        put_be32(commit, 4, JBD2_COMMIT_BLOCK);
        put_be32(commit, 8, 100);
    }

    // Transaction #2 (seq=101, TORN POWER-CUT — descriptor + data written, NO commit block!).
    // Journal block 5 (phys 13): Descriptor block targeting block 25.
    {
        let desc2 = &mut image[13 * block_size..14 * block_size];
        put_be32(desc2, 0, JBD2_MAGIC_NUMBER);
        put_be32(desc2, 4, JBD2_DESCRIPTOR_BLOCK);
        put_be32(desc2, 8, 101);
        put_be32(desc2, 12, 25);
        put_be16(desc2, 18, JBD2_FLAG_SAME_UUID | JBD2_FLAG_LAST_TAG);
    }
    // Journal block 6 (phys 14): Uncommitted payload for block 25 (must NOT overwrite disk!).
    image[14 * block_size..14 * block_size + 24].copy_from_slice(b"TORN_UNCOMMITTED_CORRUPT");
    // Journal block 7 (phys 15) remains zeroed -> simulated sudden power loss before commit!

    // 3. Execute fsck_verify_and_repair and validate every recovery invariant.
    let report = fsck_verify_and_repair(&mut image);
    if !report.superblock_ok
        || report.replayed_txns != 1
        || report.discarded_incomplete_txns != 1
        || report.repaired_inconsistencies == 0
        || !report.clean
    {
        return false;
    }

    // Confirm committed Transaction #1 replayed to block 24 & escaped magic restored on block 26.
    if &image[blk24_off..blk24_off + 22] != b"WMOS_TXN1_COMMITTED_OK" {
        return false;
    }
    if be32(&image[blk26_off..blk26_off + 4], 0) != JBD2_MAGIC_NUMBER
        || &image[blk26_off + 4..blk26_off + 21] != b"_ESCAPED_MAGIC_OK"
    {
        return false;
    }

    // Confirm torn uncommitted Transaction #2 was discarded and block 25 remained intact.
    if &image[blk25_off..blk25_off + 22] != b"INTACT_PRE_CRASH_BLK25" {
        return false;
    }

    // Confirm metadata block 5 bit repaired, orphan inode 12 cleared, and journal checkpointed clean.
    if !bitmap_get(&image[2 * block_size..3 * block_size], 5)
        || bitmap_get(&image[3 * block_size..4 * block_size], 11)
        || be32(&image[8 * block_size..9 * block_size], 28) != 0
        || be32(&image[8 * block_size..9 * block_size], 24) != 101
    {
        return false;
    }

    // 4. Idempotency check: second pass over repaired image must report 0 actions and clean=true.
    let report2 = fsck_verify_and_repair(&mut image);
    if !report2.superblock_ok
        || report2.replayed_txns != 0
        || report2.discarded_incomplete_txns != 0
        || report2.repaired_inconsistencies != 0
        || !report2.clean
    {
        return false;
    }

    crate::serial_println!(
        "[wmos] fsck selftest ok replayed={} discarded={} repaired={} clean={}",
        report.replayed_txns,
        report.discarded_incomplete_txns,
        report.repaired_inconsistencies,
        report.clean
    );
    true
}

fn fill_deterministic_block(dst: &mut [u8], seed: u64) {
    let mut x = seed ^ 0x9E37_79B9_7F4A_7C15;
    for chunk in dst.chunks_exact_mut(8) {
        x = x
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        chunk.copy_from_slice(&x.to_le_bytes());
    }
}

fn build_powerloss_base_image(
    blk_a: u64,
    blk_b: u64,
    payload_a: &[u8],
    payload_b: &[u8],
    j_uuid: &[u8; 16],
) -> Vec<u8> {
    let block_size = 4096usize;
    let total_blocks = 64u32;
    let total_inodes = 32u32;
    let inode_size = 256usize;
    let mut image = vec![0u8; (total_blocks as usize) * block_size];

    // Group 0 layout:
    //   0: boot + ext4 superblock
    //   1: BGDT
    //   2: block bitmap
    //   3: inode bitmap
    //   4..=5: inode table (32 * 256 = 8192 bytes = 2 blocks)
    //   8..=19: JBD2 journal (12 blocks)
    //   20: root directory data block
    //   blk_a, blk_b: regular file home blocks for inodes 11 and 12
    let bb_off = 2 * block_size;
    {
        let bb = &mut image[bb_off..bb_off + block_size];
        for b in [0usize, 1, 2, 3, 4, 5, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20] {
            bitmap_set(bb, b);
        }
        bitmap_set(bb, blk_a as usize);
        bitmap_set(bb, blk_b as usize);
    }
    let free_blocks = (0..total_blocks as usize)
        .filter(|&b| !bitmap_get(&image[bb_off..bb_off + block_size], b))
        .count() as u32;

    let ib_off = 3 * block_size;
    {
        let ib = &mut image[ib_off..ib_off + block_size];
        for bit in 0..10 {
            bitmap_set(ib, bit);
        }
        bitmap_set(ib, 10); // inode 11
        bitmap_set(ib, 11); // inode 12
    }
    let free_inodes = (0..total_inodes as usize)
        .filter(|&b| !bitmap_get(&image[ib_off..ib_off + block_size], b))
        .count() as u32;

    {
        let sb = &mut image[EXT4_SB_OFFSET..EXT4_SB_OFFSET + EXT4_SB_SIZE];
        put_le32(sb, 0x00, total_inodes);
        put_le32(sb, 0x04, total_blocks);
        put_le32(sb, 0x0C, free_blocks);
        put_le32(sb, 0x10, free_inodes);
        put_le32(sb, 0x14, 0);
        put_le32(sb, 0x18, 2);
        put_le32(sb, 0x20, total_blocks);
        put_le32(sb, 0x28, total_inodes);
        put_le16(sb, 0x38, EXT4_SUPER_MAGIC);
        put_le16(sb, 0x3A, EXT4_VALID_FS);
        put_le32(sb, 0x4C, 1);
        put_le32(sb, 0x54, 11);
        put_le16(sb, 0x58, inode_size as u16);
        put_le32(sb, 0x5C, EXT4_COMPAT_HAS_JOURNAL);
        put_le32(sb, 0x60, 0);
        put_le32(sb, 0x64, EXT4_RO_COMPAT_GDT_CSUM);
        sb[0x68..0x78].copy_from_slice(b"WMOS-JBD2-V80-FS");
        put_le32(sb, 0xE0, EXT4_JOURNAL_INO_DEFAULT);
        put_le32(sb, 0xE8, 0);
    }

    {
        let gd = &mut image[block_size..block_size + 32];
        put_le32(gd, 0x00, 2);
        put_le32(gd, 0x04, 3);
        put_le32(gd, 0x08, 4);
        put_le16(gd, 0x0C, free_blocks as u16);
        put_le16(gd, 0x0E, free_inodes as u16);
        put_le16(gd, 0x10, 1);
    }
    if let Some(parsed) = parse_superblock(&image) {
        let csum = compute_gdt_csum(&parsed, 0, &image[block_size..block_size + 32]);
        put_le16(&mut image[block_size..block_size + 32], 0x1E, csum);
    }

    write_extent_inode(
        &mut image,
        4,
        block_size,
        inode_size,
        EXT4_ROOT_INO,
        0x41ED,
        2,
        block_size as u32,
        20,
        1,
    );
    write_extent_inode(
        &mut image,
        4,
        block_size,
        inode_size,
        EXT4_JOURNAL_INO_DEFAULT,
        0x8180,
        1,
        (12 * block_size) as u32,
        8,
        12,
    );
    write_extent_inode(
        &mut image,
        4,
        block_size,
        inode_size,
        11,
        0x81A4,
        1,
        block_size as u32,
        blk_a,
        1,
    );
    write_extent_inode(
        &mut image,
        4,
        block_size,
        inode_size,
        12,
        0x81A4,
        1,
        block_size as u32,
        blk_b,
        1,
    );

    let off_a = (blk_a as usize) * block_size;
    let off_b = (blk_b as usize) * block_size;
    image[off_a..off_a + block_size].copy_from_slice(payload_a);
    image[off_b..off_b + block_size].copy_from_slice(payload_b);

    // Clean JBD2 Superblock V2 with JBD2_FEATURE_INCOMPAT_CSUM_V2 enabled.
    {
        let jsb = &mut image[8 * block_size..9 * block_size];
        put_be32(jsb, 0, JBD2_MAGIC_NUMBER);
        put_be32(jsb, 4, JBD2_SUPERBLOCK_V2);
        put_be32(jsb, 8, 0);
        put_be32(jsb, 12, block_size as u32);
        put_be32(jsb, 16, 12);
        put_be32(jsb, 20, 1);
        put_be32(jsb, 24, 500);
        put_be32(jsb, 28, 0);
        put_be32(jsb, 40, JBD2_FEATURE_INCOMPAT_CSUM_V2);
        jsb[48..64].copy_from_slice(j_uuid);
    }

    image
}

/// Audits that an `ext4` image has 0 leaked allocated blocks, 0 unmarked live blocks, and 0 cross-linked blocks.
fn verify_zero_leaks_and_crosslinks(image: &[u8]) -> bool {
    let Some(sb) = parse_superblock(image) else {
        return false;
    };
    let total_blocks = sb.blocks_count as usize;
    let mut claim_counts = vec![0u16; total_blocks];

    // System metadata blocks in Group 0 (superblock, BGDT, bitmaps, inode table).
    let Some((gd_blk, gd_off)) = group_desc_offset(&sb, 0) else {
        return false;
    };
    let Some((gds, gde)) = block_range(gd_blk, sb.block_size, image.len()) else {
        return false;
    };
    let bb_blk = le32(&image[gds..gde], gd_off) as usize;
    let ib_blk = le32(&image[gds..gde], gd_off + 4) as usize;
    let it_blk = le32(&image[gds..gde], gd_off + 8) as usize;
    let it_cnt = (sb.inodes_per_group as usize)
        .saturating_mul(sb.inode_size)
        .div_ceil(sb.block_size);

    for b in [sb.first_data_block as usize, gd_blk as usize, bb_blk, ib_blk] {
        if b >= total_blocks {
            return false;
        }
        claim_counts[b] += 1;
    }
    for k in 0..it_cnt {
        if it_blk + k >= total_blocks {
            return false;
        }
        claim_counts[it_blk + k] += 1;
    }

    let Some((ibs, ibe)) = block_range(ib_blk as u64, sb.block_size, image.len()) else {
        return false;
    };
    for ino in 1..=sb.inodes_count {
        let allocated = bitmap_get(&image[ibs..ibe], (ino - 1) as usize);
        if !allocated {
            continue;
        }
        if ino == EXT4_ROOT_INO || ino == sb.journal_ino || ino >= sb.first_ino {
            let Some(raw) = read_inode_bytes(image, &sb, ino) else {
                return false;
            };
            let i_mode = le16(raw, 0);
            let i_links = le16(raw, 0x1A);
            if i_mode == 0 || i_links == 0 {
                return false;
            }
            for blk in collect_inode_blocks(image, &sb, ino) {
                let idx = blk as usize;
                if idx >= total_blocks {
                    return false;
                }
                claim_counts[idx] += 1;
            }
        }
    }

    let Some((bbs, bbe)) = block_range(bb_blk as u64, sb.block_size, image.len()) else {
        return false;
    };
    for (blk, &claims) in claim_counts.iter().enumerate() {
        // Cross-link check: no physical block may be claimed more than once.
        if claims > 1 {
            return false;
        }
        let bit_set = bitmap_get(&image[bbs..bbe], blk);
        // Leak / missing-allocation check: bitmap must match exact live claims 1-to-1.
        if (claims == 1) != bit_set {
            return false;
        }
    }
    true
}

/// Runs `cycles` deterministic JBD2 sudden power-loss fault-injection scenarios:
/// 1. Cut before `JBD2_COMMIT_BLOCK` -> torn uncommitted blocks rolled back cleanly;
/// 2. Cut after `JBD2_COMMIT_BLOCK` before final home-location write -> JBD2 replay restores exact SHA-256 payload;
/// 3. Cut with corrupted descriptor tag checksum -> rejected without corrupting home blocks;
/// 4. Orphan/bitmap reconciliation after replay -> 0 leaked blocks & 0 cross-linked blocks.
pub fn run_jbd2_powerloss_fault_injection_cycles(cycles: usize) -> bool {
    if cycles == 0 {
        return false;
    }
    let block_size = 4096usize;
    let j_uuid: [u8; 16] = *b"WMOS-JBD2-CSUM80";

    for cycle in 0..cycles {
        let blk_a = 24u64 + ((cycle as u64 * 2) % 32);
        let blk_b = 24u64 + ((cycle as u64 * 2 + 1) % 32);
        let seq = 1000u32 + (cycle as u32) * 4;

        let mut pre_a = vec![0u8; block_size];
        let mut pre_b = vec![0u8; block_size];
        fill_deterministic_block(&mut pre_a, 0xA100_0000 ^ (cycle as u64));
        fill_deterministic_block(&mut pre_b, 0xB200_0000 ^ (cycle as u64));
        let pre_sha_a = crate::crypto::sha256::digest(&pre_a);
        let pre_sha_b = crate::crypto::sha256::digest(&pre_b);

        let mut image = build_powerloss_base_image(blk_a, blk_b, &pre_a, &pre_b, &j_uuid);
        let off_a = (blk_a as usize) * block_size;
        let off_b = (blk_b as usize) * block_size;

        // Mark journal dirty at log slot 1 with sequence `seq`.
        {
            let jsb = &mut image[8 * block_size..9 * block_size];
            put_be32(jsb, 24, seq);
            put_be32(jsb, 28, 1);
        }

        match cycle % 4 {
            0 => {
                // Scenario 1: Power cut BEFORE JBD2_COMMIT_BLOCK (torn uncommitted blocks in journal).
                let mut torn_a = vec![0u8; block_size];
                let mut torn_b = vec![0u8; block_size];
                fill_deterministic_block(&mut torn_a, 0xDEAD_1111 ^ (cycle as u64));
                fill_deterministic_block(&mut torn_b, 0xDEAD_2222 ^ (cycle as u64));
                // Simulate half-written torn sector tail in second journal data block.
                torn_b[2048..].fill(0xFE);

                let csum_a = jbd2_tag_csum16(&j_uuid, seq, &torn_a);
                let csum_b = jbd2_tag_csum16(&j_uuid, seq, &torn_b);

                image[10 * block_size..11 * block_size].copy_from_slice(&torn_a);
                image[11 * block_size..12 * block_size].copy_from_slice(&torn_b);
                {
                    let desc = &mut image[9 * block_size..10 * block_size];
                    put_be32(desc, 0, JBD2_MAGIC_NUMBER);
                    put_be32(desc, 4, JBD2_DESCRIPTOR_BLOCK);
                    put_be32(desc, 8, seq);
                    put_be32(desc, 12, blk_a as u32);
                    put_be16(desc, 16, csum_a);
                    put_be16(desc, 18, JBD2_FLAG_SAME_UUID);
                    put_be32(desc, 20, blk_b as u32);
                    put_be16(desc, 24, csum_b);
                    put_be16(desc, 26, JBD2_FLAG_SAME_UUID | JBD2_FLAG_LAST_TAG);
                }
                // Slot 4 (phys 12) has NO commit block -> sudden power cut!

                let rep = fsck_verify_and_repair(&mut image);
                if !rep.superblock_ok
                    || !rep.clean
                    || rep.replayed_txns != 0
                    || rep.discarded_incomplete_txns != 1
                {
                    return false;
                }
                if crate::crypto::sha256::digest(&image[off_a..off_a + block_size]) != pre_sha_a
                    || crate::crypto::sha256::digest(&image[off_b..off_b + block_size]) != pre_sha_b
                {
                    return false;
                }
            }
            1 => {
                // Scenario 2: Power cut AFTER JBD2_COMMIT_BLOCK before final home-location write completes.
                let mut post_a = vec![0u8; block_size];
                let mut post_b = vec![0u8; block_size];
                fill_deterministic_block(&mut post_a, 0xC011_A000 ^ (cycle as u64));
                fill_deterministic_block(&mut post_b, 0xC011_B000 ^ (cycle as u64));
                // Exercise JBD2_FLAG_ESCAPE handling on post_b.
                put_be32(&mut post_b, 0, JBD2_MAGIC_NUMBER);
                let post_sha_a = crate::crypto::sha256::digest(&post_a);
                let post_sha_b = crate::crypto::sha256::digest(&post_b);

                let mut j_post_b = post_b.clone();
                put_be32(&mut j_post_b, 0, 0);

                let csum_a = jbd2_tag_csum16(&j_uuid, seq, &post_a);
                let csum_b = jbd2_tag_csum16(&j_uuid, seq, &j_post_b);

                image[10 * block_size..11 * block_size].copy_from_slice(&post_a);
                image[11 * block_size..12 * block_size].copy_from_slice(&j_post_b);
                {
                    let desc = &mut image[9 * block_size..10 * block_size];
                    put_be32(desc, 0, JBD2_MAGIC_NUMBER);
                    put_be32(desc, 4, JBD2_DESCRIPTOR_BLOCK);
                    put_be32(desc, 8, seq);
                    put_be32(desc, 12, blk_a as u32);
                    put_be16(desc, 16, csum_a);
                    put_be16(desc, 18, JBD2_FLAG_SAME_UUID);
                    put_be32(desc, 20, blk_b as u32);
                    put_be16(desc, 24, csum_b);
                    put_be16(
                        desc,
                        26,
                        JBD2_FLAG_SAME_UUID | JBD2_FLAG_ESCAPE | JBD2_FLAG_LAST_TAG,
                    );
                }
                {
                    let commit = &mut image[12 * block_size..13 * block_size];
                    put_be32(commit, 0, JBD2_MAGIC_NUMBER);
                    put_be32(commit, 4, JBD2_COMMIT_BLOCK);
                    put_be32(commit, 8, seq);
                }
                // Simulate mid-checkpoint torn home write on blk_a (first 512B written, rest stale).
                image[off_a..off_a + 512].copy_from_slice(&post_a[..512]);

                let rep = fsck_verify_and_repair(&mut image);
                if !rep.superblock_ok
                    || !rep.clean
                    || rep.replayed_txns != 1
                    || rep.discarded_incomplete_txns != 0
                {
                    return false;
                }
                if crate::crypto::sha256::digest(&image[off_a..off_a + block_size]) != post_sha_a
                    || crate::crypto::sha256::digest(&image[off_b..off_b + block_size]) != post_sha_b
                {
                    return false;
                }
            }
            2 => {
                // Scenario 3: Power cut with CORRUPTED descriptor tag checksum -> rejected cleanly.
                let mut bad_payload = vec![0u8; block_size];
                fill_deterministic_block(&mut bad_payload, 0xBAD0_C500 ^ (cycle as u64));
                let valid_csum = jbd2_tag_csum16(&j_uuid, seq, &bad_payload);
                let corrupted_csum = valid_csum ^ 0x5A5A;

                image[10 * block_size..11 * block_size].copy_from_slice(&bad_payload);
                {
                    let desc = &mut image[9 * block_size..10 * block_size];
                    put_be32(desc, 0, JBD2_MAGIC_NUMBER);
                    put_be32(desc, 4, JBD2_DESCRIPTOR_BLOCK);
                    put_be32(desc, 8, seq);
                    put_be32(desc, 12, blk_a as u32);
                    put_be16(desc, 16, corrupted_csum);
                    put_be16(desc, 18, JBD2_FLAG_SAME_UUID | JBD2_FLAG_LAST_TAG);
                }
                {
                    let commit = &mut image[12 * block_size..13 * block_size];
                    put_be32(commit, 0, JBD2_MAGIC_NUMBER);
                    put_be32(commit, 4, JBD2_COMMIT_BLOCK);
                    put_be32(commit, 8, seq);
                }

                let rep = fsck_verify_and_repair(&mut image);
                if !rep.superblock_ok
                    || !rep.clean
                    || rep.replayed_txns != 0
                    || rep.discarded_incomplete_txns != 1
                {
                    return false;
                }
                if crate::crypto::sha256::digest(&image[off_a..off_a + block_size]) != pre_sha_a
                    || crate::crypto::sha256::digest(&image[off_b..off_b + block_size]) != pre_sha_b
                {
                    return false;
                }
            }
            _ => {
                // Scenario 4: Orphan/bitmap reconciliation after replay -> 0 leaked & 0 cross-linked blocks.
                let mut post_a = vec![0u8; block_size];
                fill_deterministic_block(&mut post_a, 0xD47A_4444 ^ (cycle as u64));
                let post_sha_a = crate::crypto::sha256::digest(&post_a);
                let csum_a = jbd2_tag_csum16(&j_uuid, seq, &post_a);

                image[10 * block_size..11 * block_size].copy_from_slice(&post_a);
                {
                    let desc = &mut image[9 * block_size..10 * block_size];
                    put_be32(desc, 0, JBD2_MAGIC_NUMBER);
                    put_be32(desc, 4, JBD2_DESCRIPTOR_BLOCK);
                    put_be32(desc, 8, seq);
                    put_be32(desc, 12, blk_a as u32);
                    put_be16(desc, 16, csum_a);
                    put_be16(desc, 18, JBD2_FLAG_SAME_UUID | JBD2_FLAG_LAST_TAG);
                }
                {
                    let commit = &mut image[11 * block_size..12 * block_size];
                    put_be32(commit, 0, JBD2_MAGIC_NUMBER);
                    put_be32(commit, 4, JBD2_COMMIT_BLOCK);
                    put_be32(commit, 8, seq);
                }

                // Pick a free block distinct from blk_a & blk_b to attach to dead orphan inode 13.
                let mut orphan_blk = 56u64 + ((cycle as u64) % 7);
                if orphan_blk == blk_a || orphan_blk == blk_b {
                    orphan_blk = 63;
                }
                write_extent_inode(&mut image, 4, block_size, 256, 13, 0, 0, 0, orphan_blk, 1);
                bitmap_set(&mut image[3 * block_size..4 * block_size], 12); // orphan inode 13 bit set
                bitmap_set(&mut image[2 * block_size..3 * block_size], orphan_blk as usize); // leaked block bit set
                bitmap_clear(&mut image[2 * block_size..3 * block_size], blk_a as usize); // live block bit missing
                {
                    let sb = &mut image[EXT4_SB_OFFSET..EXT4_SB_OFFSET + EXT4_SB_SIZE];
                    put_le16(sb, 0x3A, EXT4_VALID_FS | EXT4_ORPHAN_FS);
                    put_le32(sb, 0xE8, 13);
                    put_le32(sb, 0x0C, 3); // stale superblock free blocks
                }

                let rep = fsck_verify_and_repair(&mut image);
                if !rep.superblock_ok
                    || !rep.clean
                    || rep.replayed_txns != 1
                    || rep.repaired_inconsistencies == 0
                {
                    return false;
                }
                if crate::crypto::sha256::digest(&image[off_a..off_a + block_size]) != post_sha_a {
                    return false;
                }
            }
        }

        if !verify_zero_leaks_and_crosslinks(&image) {
            return false;
        }
        // Idempotent second-pass check: 0 additional repairs and clean=true.
        let rep_idem = fsck_verify_and_repair(&mut image);
        if !rep_idem.superblock_ok
            || !rep_idem.clean
            || rep_idem.replayed_txns != 0
            || rep_idem.discarded_incomplete_txns != 0
            || rep_idem.repaired_inconsistencies != 0
        {
            return false;
        }
    }

    true
}
