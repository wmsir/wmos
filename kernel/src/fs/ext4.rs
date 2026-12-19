//! Pure-Rust `#![no_std]` Linux `ext4` Read/Write Filesystem Driver (`/ext4/`).
//!
//! Parses standard `ext4` superblock (`0xEF53`), Block Group Descriptor Table (BGDT),
//! inode tables, both Extent Trees (`EXT4_EXTENTS_FL` `0x80000`, magic `0xF30A`) and
//! classic direct blocks, `ext4_dir_entry_2` directories, and supports real file creation
//! and modification with bitmap allocation, extent emission, and superblock/BGDT sync.

use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use crate::drivers::block::{self, BlockBus};

const EXT4_SUPER_MAGIC: u16 = 0xEF53;
const EXT4_ROOT_INO: u32 = 2;
const EXT4_EXTENTS_FL: u32 = 0x0008_0000;
const EXT4_EXTENT_MAGIC: u16 = 0xF30A;
const EXT4_INCOMPAT_64BIT: u32 = 0x0080;
const EXT4_COMPAT_HAS_JOURNAL: u32 = 0x0004;
const EXT4_RO_COMPAT_GDT_CSUM: u32 = 0x0010;
const JBD2_MAGIC: u32 = 0xC03B_3998;
const EXT4_FT_REG_FILE: u8 = 1;
const EXT4_FT_DIR: u8 = 2;
const MAX_EXT4_FILE_BYTES: usize = 256 * 1024;

#[derive(Clone, Copy)]
pub struct Ext4JournalInfo {
    pub has_journal: bool,
    pub journal_ino: u32,
    pub magic: u32,
    pub block_size: u32,
    pub max_blocks: u32,
    pub sequence: u32,
    pub clean: bool,
    pub fs_valid: bool,
}

#[derive(Clone)]
pub struct Ext4Info {
    pub bus: BlockBus,
    pub label: String,
    pub block_size: usize,
    pub blocks_count: u32,
    pub free_blocks: u32,
    pub inodes_count: u32,
    pub free_inodes: u32,
    pub inode_size: usize,
}

#[derive(Clone)]
pub struct Ext4DirEntry {
    pub inode: u32,
    pub name: String,
    pub is_dir: bool,
    pub size: usize,
}

pub struct Ext4Volume {
    bus: BlockBus,
    block_size: usize,
    blocks_count: u32,
    inodes_count: u32,
    free_blocks: u32,
    free_inodes: u32,
    first_data_block: u32,
    blocks_per_group: u32,
    inodes_per_group: u32,
    first_ino: u32,
    inode_size: usize,
    desc_size: usize,
    ro_compat: u32,
    extra_isize: u16,
    uuid: [u8; 16],
    label: String,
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
fn le16(b: &[u8], off: usize) -> u16 {
    u16::from_le_bytes([b[off], b[off + 1]])
}

#[inline]
fn le32(b: &[u8], off: usize) -> u32 {
    u32::from_le_bytes([b[off], b[off + 1], b[off + 2], b[off + 3]])
}

#[inline]
fn put_le16(b: &mut [u8], off: usize, v: u16) {
    let bytes = v.to_le_bytes();
    b[off] = bytes[0];
    b[off + 1] = bytes[1];
}

#[inline]
fn put_le32(b: &mut [u8], off: usize, v: u32) {
    let bytes = v.to_le_bytes();
    b[off..off + 4].copy_from_slice(&bytes);
}

impl Ext4Volume {
    /// Attempts to mount an `ext4` filesystem directly from `bus`.
    pub fn mount(bus: BlockBus) -> Option<Self> {
        let mut sb = [0u8; 1024];
        block::read_bus_sectors(bus, 2, 2, &mut sb).ok()?;
        let magic = le16(&sb, 0x38);
        if magic != EXT4_SUPER_MAGIC {
            return None;
        }
        let log_blk = le32(&sb, 0x18);
        if log_blk > 4 {
            return None;
        }
        let block_size = 1024usize << log_blk;
        let inodes_count = le32(&sb, 0x00);
        let blocks_count = le32(&sb, 0x04);
        let free_blocks = le32(&sb, 0x0C);
        let free_inodes = le32(&sb, 0x10);
        let first_data_block = le32(&sb, 0x14);
        let blocks_per_group = le32(&sb, 0x20).max(1);
        let inodes_per_group = le32(&sb, 0x28).max(1);
        let rev_level = le32(&sb, 0x4C);
        let first_ino = if rev_level >= 1 { le32(&sb, 0x54).max(11) } else { 11 };
        let inode_size = if rev_level >= 1 {
            (le16(&sb, 0x58) as usize).max(128)
        } else {
            128
        };
        let incompat = le32(&sb, 0x60);
        let ro_compat = le32(&sb, 0x64);
        let mut uuid = [0u8; 16];
        uuid.copy_from_slice(&sb[0x68..0x78]);
        let desc_size = if (incompat & EXT4_INCOMPAT_64BIT) != 0 {
            (le16(&sb, 0xFE) as usize).max(64)
        } else {
            32
        };
        let want_extra = le16(&sb, 0x15E);
        let min_extra = le16(&sb, 0x15C);
        let extra_isize = if inode_size > 128 {
            let e = if want_extra != 0 { want_extra } else { min_extra };
            if e as usize <= inode_size - 128 { e } else { 0 }
        } else {
            0
        };
        let lbl_raw = &sb[0x78..0x88];
        let nul = lbl_raw.iter().position(|&c| c == 0).unwrap_or(lbl_raw.len());
        let label = String::from(String::from_utf8_lossy(&lbl_raw[..nul]).trim());

        Some(Self {
            bus,
            block_size,
            blocks_count,
            inodes_count,
            free_blocks,
            free_inodes,
            first_data_block,
            blocks_per_group,
            inodes_per_group,
            first_ino,
            inode_size,
            desc_size,
            ro_compat,
            extra_isize,
            uuid,
            label: if label.is_empty() { String::from("EXT4") } else { label },
        })
    }

    pub fn info(&self) -> Ext4Info {
        Ext4Info {
            bus: self.bus,
            label: self.label.clone(),
            block_size: self.block_size,
            blocks_count: self.blocks_count,
            free_blocks: self.free_blocks,
            inodes_count: self.inodes_count,
            free_inodes: self.free_inodes,
            inode_size: self.inode_size,
        }
    }

    /// Audits the `ext4` JBD2 journal superblock (Inode 8, magic `0xC03B3998`) and clean/dirty state.
    pub fn journal_info(&self) -> Ext4JournalInfo {
        let mut sb = [0u8; 1024];
        if block::read_bus_sectors(self.bus, 2, 2, &mut sb).is_err() {
            return Ext4JournalInfo {
                has_journal: false,
                journal_ino: 0,
                magic: 0,
                block_size: 0,
                max_blocks: 0,
                sequence: 0,
                clean: false,
                fs_valid: false,
            };
        }
        let state = le16(&sb, 0x3A);
        let compat = le32(&sb, 0x5C);
        let has_journal = (compat & EXT4_COMPAT_HAS_JOURNAL) != 0;
        let j_ino = le32(&sb, 0xE0);
        let eff_ino = if j_ino != 0 { j_ino } else { 8 };
        let fs_valid = (state & 0x0001) != 0;

        if !has_journal {
            return Ext4JournalInfo {
                has_journal: false,
                journal_ino: 0,
                magic: 0,
                block_size: 0,
                max_blocks: 0,
                sequence: 0,
                clean: true,
                fs_valid,
            };
        }

        if let Ok(ino_raw) = self.read_inode_raw(eff_ino) {
            if let Ok(blks) = self.inode_blocks(&ino_raw, 1) {
                if let Some(&first_blk) = blks.first() {
                    if let Ok(jb) = self.read_block(first_blk) {
                        if jb.len() >= 36 {
                            let magic = u32::from_be_bytes([jb[0], jb[1], jb[2], jb[3]]);
                            let j_bs = u32::from_be_bytes([jb[12], jb[13], jb[14], jb[15]]);
                            let j_maxlen = u32::from_be_bytes([jb[16], jb[17], jb[18], jb[19]]);
                            let j_seq = u32::from_be_bytes([jb[24], jb[25], jb[26], jb[27]]);
                            let j_start = u32::from_be_bytes([jb[28], jb[29], jb[30], jb[31]]);
                            return Ext4JournalInfo {
                                has_journal: true,
                                journal_ino: eff_ino,
                                magic,
                                block_size: j_bs,
                                max_blocks: j_maxlen,
                                sequence: j_seq,
                                clean: magic == JBD2_MAGIC && j_start == 0,
                                fs_valid,
                            };
                        }
                    }
                }
            }
        }

        Ext4JournalInfo {
            has_journal: true,
            journal_ino: eff_ino,
            magic: 0,
            block_size: 0,
            max_blocks: 0,
            sequence: 0,
            clean: false,
            fs_valid,
        }
    }

    fn sectors_per_block(&self) -> u16 {
        (self.block_size / 512) as u16
    }

    fn read_block(&self, blk: u64) -> Result<Vec<u8>, &'static str> {
        let mut buf = vec![0u8; self.block_size];
        let spb = self.sectors_per_block();
        let lba = blk.saturating_mul(spb as u64);
        block::read_bus_sectors(self.bus, lba, spb, &mut buf)?;
        Ok(buf)
    }

    fn write_block(&self, blk: u64, data: &[u8]) -> Result<(), &'static str> {
        if data.len() != self.block_size {
            return Err("Invalid ext4 block length");
        }
        let spb = self.sectors_per_block();
        let lba = blk.saturating_mul(spb as u64);
        block::write_bus_sectors(self.bus, lba, spb, data)
    }

    fn bgdt_block(&self) -> u64 {
        if self.block_size == 1024 { 2 } else { 1 }
    }

    /// Reads (block_bitmap, inode_bitmap, inode_table, free_blocks, free_inodes) for block group `grp`.
    fn read_group_desc(&self, grp: u32) -> Result<(u64, u64, u64, u16, u16), &'static str> {
        let byte_off = (grp as usize).saturating_mul(self.desc_size);
        let blk = self.bgdt_block() + (byte_off / self.block_size) as u64;
        let off = byte_off % self.block_size;
        let buf = self.read_block(blk)?;
        if off + 32 > buf.len() {
            return Err("Group descriptor out of bounds");
        }
        Ok((
            le32(&buf, off) as u64,
            le32(&buf, off + 4) as u64,
            le32(&buf, off + 8) as u64,
            le16(&buf, off + 12),
            le16(&buf, off + 14),
        ))
    }

    fn update_group_free_counts(
        &mut self,
        grp: u32,
        delta_blocks: i32,
        delta_inodes: i32,
        alloc_ino: Option<u32>,
    ) -> Result<(), &'static str> {
        let byte_off = (grp as usize).saturating_mul(self.desc_size);
        let blk = self.bgdt_block() + (byte_off / self.block_size) as u64;
        let off = byte_off % self.block_size;
        let mut buf = self.read_block(blk)?;
        let fb = (le16(&buf, off + 12) as i32 + delta_blocks).max(0) as u16;
        let fi = (le16(&buf, off + 14) as i32 + delta_inodes).max(0) as u16;
        put_le16(&mut buf, off + 12, fb);
        put_le16(&mut buf, off + 14, fi);
        if let Some(ino) = alloc_ino {
            if off + 30 <= buf.len() {
                let unused = le16(&buf, off + 28) as u32;
                let idx_1based = ((ino - 1) % self.inodes_per_group) + 1;
                let max_unused = self.inodes_per_group.saturating_sub(idx_1based);
                if unused > max_unused {
                    put_le16(&mut buf, off + 28, max_unused as u16);
                }
            }
        }
        if (self.ro_compat & EXT4_RO_COMPAT_GDT_CSUM) != 0 && off + 32 <= buf.len() {
            let mut crc = crc16_update(0xFFFF, &self.uuid);
            crc = crc16_update(crc, &grp.to_le_bytes());
            crc = crc16_update(crc, &buf[off..off + 0x1E]);
            if self.desc_size > 32 && off + self.desc_size <= buf.len() {
                crc = crc16_update(crc, &buf[off + 0x20..off + self.desc_size]);
            }
            put_le16(&mut buf, off + 0x1E, crc);
        }
        self.write_block(blk, &buf)?;

        let mut sb = [0u8; 1024];
        block::read_bus_sectors(self.bus, 2, 2, &mut sb)?;
        let sfb = (le32(&sb, 0x0C) as i64 + delta_blocks as i64).max(0) as u32;
        let sfi = (le32(&sb, 0x10) as i64 + delta_inodes as i64).max(0) as u32;
        put_le32(&mut sb, 0x0C, sfb);
        put_le32(&mut sb, 0x10, sfi);
        block::write_bus_sectors(self.bus, 2, 2, &sb)?;
        self.free_blocks = sfb;
        self.free_inodes = sfi;
        Ok(())
    }

    fn inode_location(&self, ino: u32) -> Result<(u64, usize), &'static str> {
        if ino == 0 || ino > self.inodes_count {
            return Err("Invalid ext4 inode");
        }
        let grp = (ino - 1) / self.inodes_per_group;
        let idx = ((ino - 1) % self.inodes_per_group) as usize;
        let (_, _, inode_table, _, _) = self.read_group_desc(grp)?;
        let byte_off = idx.saturating_mul(self.inode_size);
        let blk = inode_table + (byte_off / self.block_size) as u64;
        let off = byte_off % self.block_size;
        Ok((blk, off))
    }

    fn read_inode_raw(&self, ino: u32) -> Result<Vec<u8>, &'static str> {
        let (blk, off) = self.inode_location(ino)?;
        let buf = self.read_block(blk)?;
        if off + 128 > buf.len() {
            return Err("Inode offset out of bounds");
        }
        let take = self.inode_size.min(buf.len() - off);
        Ok(buf[off..off + take].to_vec())
    }

    fn write_inode_raw(&self, ino: u32, raw: &[u8]) -> Result<(), &'static str> {
        let (blk, off) = self.inode_location(ino)?;
        let mut buf = self.read_block(blk)?;
        let take = raw.len().min(self.inode_size).min(buf.len().saturating_sub(off));
        buf[off..off + take].copy_from_slice(&raw[..take]);
        self.write_block(blk, &buf)
    }

    fn collect_extents(&self, node: &[u8], out: &mut Vec<u64>, max_blocks: usize) -> Result<(), &'static str> {
        if node.len() < 12 || le16(node, 0) != EXT4_EXTENT_MAGIC {
            return Err("Invalid ext4 extent magic");
        }
        let entries = le16(node, 2) as usize;
        let depth = le16(node, 6);
        if depth == 0 {
            for i in 0..entries {
                let off = 12 + i * 12;
                if off + 12 > node.len() {
                    break;
                }
                let raw_len = le16(node, off + 4);
                let len = (raw_len & 0x7FFF) as usize;
                let start_hi = le16(node, off + 6) as u64;
                let start_lo = le32(node, off + 8) as u64;
                let start = (start_hi << 32) | start_lo;
                for k in 0..len {
                    if out.len() >= max_blocks {
                        return Ok(());
                    }
                    out.push(start + k as u64);
                }
            }
        } else {
            for i in 0..entries {
                let off = 12 + i * 12;
                if off + 12 > node.len() {
                    break;
                }
                let leaf_lo = le32(node, off + 4) as u64;
                let leaf_hi = le16(node, off + 8) as u64;
                let leaf_blk = (leaf_hi << 32) | leaf_lo;
                let child = self.read_block(leaf_blk)?;
                self.collect_extents(&child, out, max_blocks)?;
                if out.len() >= max_blocks {
                    return Ok(());
                }
            }
        }
        Ok(())
    }

    fn inode_blocks(&self, raw: &[u8], max_blocks: usize) -> Result<Vec<u64>, &'static str> {
        let flags = le32(raw, 0x20);
        let mut blks = Vec::new();
        if (flags & EXT4_EXTENTS_FL) != 0 {
            self.collect_extents(&raw[0x28..0x64], &mut blks, max_blocks)?;
        } else {
            for i in 0..12 {
                let b = le32(raw, 0x28 + i * 4) as u64;
                if b != 0 {
                    blks.push(b);
                }
                if blks.len() >= max_blocks {
                    break;
                }
            }
        }
        Ok(blks)
    }

    fn read_inode_data(&self, ino: u32) -> Result<Vec<u8>, &'static str> {
        let raw = self.read_inode_raw(ino)?;
        let size = (le32(&raw, 0x04) as usize).min(MAX_EXT4_FILE_BYTES);
        if size == 0 {
            return Ok(Vec::new());
        }
        let need_blks = (size + self.block_size - 1) / self.block_size;
        let blks = self.inode_blocks(&raw, need_blks)?;
        let mut out = Vec::with_capacity(size);
        for blk in blks {
            let b = self.read_block(blk)?;
            let rem = size.saturating_sub(out.len());
            let take = rem.min(b.len());
            out.extend_from_slice(&b[..take]);
            if out.len() >= size {
                break;
            }
        }
        Ok(out)
    }

    /// Lists entries in the ext4 root directory (`/ext4/`).
    pub fn list_root(&self) -> Vec<Ext4DirEntry> {
        let mut out = Vec::new();
        let Ok(raw) = self.read_inode_raw(EXT4_ROOT_INO) else {
            return out;
        };
        let Ok(blks) = self.inode_blocks(&raw, 4) else {
            return out;
        };
        for blk in blks {
            let Ok(buf) = self.read_block(blk) else {
                continue;
            };
            let mut off = 0usize;
            while off + 8 <= buf.len() {
                let ino = le32(&buf, off);
                let rec_len = le16(&buf, off + 4) as usize;
                let name_len = buf[off + 6] as usize;
                let ftype = buf[off + 7];
                if rec_len < 8 || off + rec_len > buf.len() {
                    break;
                }
                if ino != 0 && name_len > 0 && off + 8 + name_len <= buf.len() {
                    let name = String::from(String::from_utf8_lossy(&buf[off + 8..off + 8 + name_len]));
                    if name != "." && name != ".." && name != "lost+found" {
                        let (is_dir, size) = match self.read_inode_raw(ino) {
                            Ok(ir) => {
                                let mode = le16(&ir, 0);
                                let sz = le32(&ir, 4) as usize;
                                (((mode & 0xF000) == 0x4000) || ftype == EXT4_FT_DIR, sz)
                            }
                            Err(_) => (ftype == EXT4_FT_DIR, 0),
                        };
                        out.push(Ext4DirEntry {
                            inode: ino,
                            name,
                            is_dir,
                            size,
                        });
                    }
                }
                off += rec_len;
            }
        }
        out
    }

    /// Reads a file from the ext4 root directory (`/ext4/<name>`).
    pub fn read_file(&self, rel: &str) -> Option<Vec<u8>> {
        let target = rel.trim().trim_matches('/');
        if target.is_empty() || target.contains('/') {
            return None;
        }
        let entries = self.list_root();
        let hit = entries.into_iter().find(|e| !e.is_dir && e.name == target)?;
        self.read_inode_data(hit.inode).ok()
    }

    fn alloc_group0_inode(&mut self) -> Result<u32, &'static str> {
        let (_, inode_bmp_blk, _, _, _) = self.read_group_desc(0)?;
        let mut bmp = self.read_block(inode_bmp_blk)?;
        let start_idx = self.first_ino.saturating_sub(1);
        for idx in start_idx..self.inodes_per_group {
            let byte_i = (idx / 8) as usize;
            let bit = (idx % 8) as u8;
            if byte_i >= bmp.len() {
                break;
            }
            if (bmp[byte_i] & (1u8 << bit)) == 0 {
                bmp[byte_i] |= 1u8 << bit;
                self.write_block(inode_bmp_blk, &bmp)?;
                let ino = idx + 1;
                self.update_group_free_counts(0, 0, -1, Some(ino))?;
                return Ok(ino);
            }
        }
        Err("No free ext4 inodes in group 0")
    }

    fn alloc_group0_blocks(&mut self, count: usize) -> Result<u64, &'static str> {
        let (blk_bmp_blk, _, _, _, _) = self.read_group_desc(0)?;
        let mut bmp = self.read_block(blk_bmp_blk)?;
        let limit = self.blocks_per_group.min(self.blocks_count) as usize;
        let mut run_start = 0usize;
        let mut run_len = 0usize;
        for idx in 1..limit {
            let byte_i = idx / 8;
            let bit = (idx % 8) as u8;
            if byte_i >= bmp.len() {
                break;
            }
            if (bmp[byte_i] & (1u8 << bit)) == 0 {
                if run_len == 0 {
                    run_start = idx;
                }
                run_len += 1;
                if run_len == count {
                    for k in run_start..run_start + count {
                        bmp[k / 8] |= 1u8 << ((k % 8) as u8);
                    }
                    self.write_block(blk_bmp_blk, &bmp)?;
                    self.update_group_free_counts(0, -(count as i32), 0, None)?;
                    return Ok(self.first_data_block as u64 + run_start as u64);
                }
            } else {
                run_len = 0;
            }
        }
        Err("No free contiguous ext4 blocks in group 0")
    }

    fn append_root_dir_entry(&self, name: &str, ino: u32) -> Result<(), &'static str> {
        let nb = name.as_bytes();
        let need_len = ((8 + nb.len() + 3) & !3) as usize;
        let root_raw = self.read_inode_raw(EXT4_ROOT_INO)?;
        let root_blks = self.inode_blocks(&root_raw, 4)?;
        for blk in root_blks {
            let mut buf = self.read_block(blk)?;
            let mut off = 0usize;
            while off + 8 <= buf.len() {
                let e_ino = le32(&buf, off);
                let rec_len = le16(&buf, off + 4) as usize;
                let e_nlen = buf[off + 6] as usize;
                if rec_len < 8 || off + rec_len > buf.len() {
                    break;
                }
                let ideal = if e_ino == 0 { 0 } else { (8 + e_nlen + 3) & !3 };
                let slack = rec_len.saturating_sub(ideal);
                if slack >= need_len {
                    let new_off = if e_ino == 0 {
                        off
                    } else {
                        put_le16(&mut buf, off + 4, ideal as u16);
                        off + ideal
                    };
                    let new_rec_len = if e_ino == 0 { rec_len } else { slack };
                    put_le32(&mut buf, new_off, ino);
                    put_le16(&mut buf, new_off + 4, new_rec_len as u16);
                    buf[new_off + 6] = nb.len() as u8;
                    buf[new_off + 7] = EXT4_FT_REG_FILE;
                    buf[new_off + 8..new_off + 8 + nb.len()].copy_from_slice(nb);
                    let pad_start = new_off + 8 + nb.len();
                    let pad_end = new_off + new_rec_len;
                    if pad_start < pad_end && pad_end <= buf.len() {
                        buf[pad_start..pad_end].fill(0);
                    }
                    return self.write_block(blk, &buf);
                }
                off += rec_len;
            }
        }
        Err("ext4 root directory block full")
    }

    /// Creates or overwrites a regular file in the ext4 root directory (`/ext4/<name>`).
    pub fn write_file(&mut self, rel: &str, data: &[u8]) -> Result<usize, &'static str> {
        let name = rel.trim().trim_matches('/');
        if name.is_empty() || name.contains('/') || name.len() > 240 {
            return Err("Invalid ext4 filename");
        }
        if data.len() > 64 * 1024 {
            return Err("ext4 write exceeds 64 KiB single-extent limit");
        }
        let nblocks = ((data.len() + self.block_size - 1) / self.block_size).max(1);
        let existing = self
            .list_root()
            .into_iter()
            .find(|e| !e.is_dir && e.name == name);

        let (ino, first_blk) = if let Some(entry) = existing {
            let old_raw = self.read_inode_raw(entry.inode)?;
            let old_blks = self.inode_blocks(&old_raw, nblocks).unwrap_or_default();
            if old_blks.len() >= nblocks {
                (entry.inode, old_blks[0])
            } else {
                let fb = self.alloc_group0_blocks(nblocks)?;
                (entry.inode, fb)
            }
        } else {
            let new_ino = self.alloc_group0_inode()?;
            let fb = self.alloc_group0_blocks(nblocks)?;
            self.append_root_dir_entry(name, new_ino)?;
            (new_ino, fb)
        };

        for b_i in 0..nblocks {
            let mut blk_buf = vec![0u8; self.block_size];
            let s0 = b_i * self.block_size;
            if s0 < data.len() {
                let s1 = (s0 + self.block_size).min(data.len());
                blk_buf[..s1 - s0].copy_from_slice(&data[s0..s1]);
            }
            self.write_block(first_blk + b_i as u64, &blk_buf)?;
        }

        let mut inode_buf = vec![0u8; self.inode_size];
        put_le16(&mut inode_buf, 0x00, 0x81A4); // S_IFREG | 0644
        put_le16(&mut inode_buf, 0x02, 0); // uid
        put_le32(&mut inode_buf, 0x04, data.len() as u32); // i_size_lo
        put_le32(&mut inode_buf, 0x08, 0x6950_0000); // i_atime
        put_le32(&mut inode_buf, 0x0C, 0x6950_0000); // i_ctime
        put_le32(&mut inode_buf, 0x10, 0x6950_0000); // i_mtime
        put_le16(&mut inode_buf, 0x1A, 1); // i_links_count
        put_le32(
            &mut inode_buf,
            0x1C,
            (nblocks * (self.block_size / 512)) as u32,
        ); // i_blocks_lo (512B sectors)
        put_le32(&mut inode_buf, 0x20, EXT4_EXTENTS_FL);
        // Extent header at 0x28: magic=0xF30A, entries=1, max=4, depth=0
        put_le16(&mut inode_buf, 0x28, EXT4_EXTENT_MAGIC);
        put_le16(&mut inode_buf, 0x2A, 1);
        put_le16(&mut inode_buf, 0x2C, 4);
        put_le16(&mut inode_buf, 0x2E, 0);
        // Leaf extent at 0x34: ee_block=0, ee_len=nblocks, ee_start_hi=0, ee_start_lo=first_blk
        put_le32(&mut inode_buf, 0x34, 0);
        put_le16(&mut inode_buf, 0x38, nblocks as u16);
        put_le16(&mut inode_buf, 0x3A, ((first_blk >> 32) & 0xFFFF) as u16);
        put_le32(&mut inode_buf, 0x3C, (first_blk & 0xFFFF_FFFF) as u32);
        if self.inode_size >= 160 && self.extra_isize > 0 {
            put_le16(&mut inode_buf, 0x80, self.extra_isize);
        }

        self.write_inode_raw(ino, &inode_buf)?;
        crate::serial_println!(
            "[wmos] ext4 write ok path=/ext4/{} ino={} blk={} bytes={}",
            name,
            ino,
            first_blk,
            data.len()
        );
        Ok(data.len())
    }
}
