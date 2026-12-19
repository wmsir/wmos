//! Pure-Rust `#![no_std]` Microsoft exFAT Filesystem Engine (Cross-OS USB/SD >4 GiB Interop).
//!
//! Implements Microsoft exFAT specification structures:
//! - 512-byte Volume Boot Record (`EXFAT   `), Main + Backup Boot Regions (24 sectors),
//!   and authentic Microsoft Boot Region Checksum (§3.4, skipping bytes 106, 107, 112).
//! - Allocation Bitmap (`0x81`), Up-case Table (`0x82`) with TableChecksum (§7.2.1),
//!   Volume Label (`0x83`), and FAT cluster chains / contiguous `NoFatChain` streams.
//! - Directory Entry Sets (`0x85` File + 16-bit SetChecksum §7.4.2, `0xC0` Stream Extension
//!   with 64-bit `DataLength` & `NameHash` §7.6.4, `0xC1` UTF-16LE File Name up to 255 chars).

use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

/// 8-byte OEM FileSystemName signature in the exFAT Volume Boot Record (offset 3..11).
#[allow(dead_code)]
pub const EXFAT_OEM: &[u8; 8] = b"EXFAT   ";

const EXFAT_SECTOR_SIZE: usize = 512;
const EXFAT_BOOT_REGION_SECTORS: usize = 12;
const EXFAT_MIN_SECTORS: usize = 64;

const EXFAT_FAT_MEDIA: u32 = 0xFFFF_FFF8;
const EXFAT_FAT_EOC: u32 = 0xFFFF_FFFF;
const EXFAT_FAT_BAD: u32 = 0xFFFF_FFF7;

const ENTRY_EOD: u8 = 0x00;
const ENTRY_ALLOC_BITMAP: u8 = 0x81;
const ENTRY_UPCASE_TABLE: u8 = 0x82;
const ENTRY_VOLUME_LABEL: u8 = 0x83;
const ENTRY_VOLUME_LABEL_EMPTY: u8 = 0x03;
const ENTRY_FILE: u8 = 0x85;
const ENTRY_STREAM_EXT: u8 = 0xC0;
const ENTRY_FILE_NAME: u8 = 0xC1;

const ATTR_DIRECTORY: u16 = 0x0010;
const ATTR_ARCHIVE: u16 = 0x0020;

const FLAG_ALLOC_POSSIBLE: u8 = 0x01;
const FLAG_NO_FAT_CHAIN: u8 = 0x02;

/// Default DOS timestamp (2026-01-01 00:00:00): year=(2026-1980)=46, month=1, day=1.
const DEFAULT_DOS_TIMESTAMP: u32 = (46 << 25) | (1 << 21) | (1 << 16);

/// Parsed metadata from a mounted exFAT Volume Boot Record and root directory.
#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExfatInfo {
    pub volume_length: u64,
    pub fat_offset: u32,
    pub fat_length: u32,
    pub cluster_heap_offset: u32,
    pub cluster_count: u32,
    pub first_cluster_of_root: u32,
    pub bytes_per_sector_shift: u8,
    pub sectors_per_cluster_shift: u8,
    pub bytes_per_sector: usize,
    pub bytes_per_cluster: usize,
    pub volume_serial: u32,
    pub fs_revision: u16,
    pub num_fats: u8,
    pub boot_checksum: u32,
    pub label: String,
}

/// Decoded file or directory metadata from an exFAT Directory Entry Set (`0x85`/`0xC0`/`0xC1`).
#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExfatDirEntry {
    pub name: String,
    pub size: u64,
    pub first_cluster: u32,
    pub is_dir: bool,
    pub attributes: u16,
    pub no_fat_chain: bool,
    pub set_checksum: u16,
}

/// In-memory or sector-buffer-backed exFAT volume handle.
#[allow(dead_code)]
pub struct ExfatVolume {
    image: Vec<u8>,
    info: ExfatInfo,
}

impl ExfatVolume {
    /// Formats a fresh exFAT volume of `total_sectors` (512 bytes each) and mounts it.
    #[allow(dead_code)]
    pub fn format(total_sectors: usize, label: &str) -> Result<Self, &'static str> {
        let image = format_exfat(total_sectors, label);
        Self::from_image(image)
    }

    /// Mounts an existing exFAT disk image buffer after verifying its VBR and boot checksum.
    #[allow(dead_code)]
    pub fn from_image(image: Vec<u8>) -> Result<Self, &'static str> {
        let info = mount_exfat(&image)?;
        Ok(Self { image, info })
    }

    /// Returns parsed VBR and volume metadata.
    #[allow(dead_code)]
    pub fn info(&self) -> &ExfatInfo {
        &self.info
    }

    /// Borrows the raw underlying volume bytes.
    #[allow(dead_code)]
    pub fn as_bytes(&self) -> &[u8] {
        &self.image
    }

    /// Mutably borrows the raw underlying volume bytes.
    #[allow(dead_code)]
    pub fn as_bytes_mut(&mut self) -> &mut [u8] {
        &mut self.image
    }

    /// Consumes the handle and returns the underlying volume buffer.
    #[allow(dead_code)]
    pub fn into_bytes(self) -> Vec<u8> {
        self.image
    }

    /// Writes or replaces a file in the root directory.
    #[allow(dead_code)]
    pub fn write_file(&mut self, name: &str, data: &[u8]) -> Result<(), &'static str> {
        write_exfat_file(&mut self.image, name, data)
    }

    /// Reads a file by name from the root directory.
    #[allow(dead_code)]
    pub fn read_file(&self, name: &str) -> Option<Vec<u8>> {
        read_exfat_file(&self.image, name)
    }

    /// Lists all valid file and directory entries in the root directory.
    #[allow(dead_code)]
    pub fn list_root(&self) -> Vec<ExfatDirEntry> {
        list_exfat_root(&self.image)
    }
}

#[inline]
fn le16(buf: &[u8], off: usize) -> u16 {
    u16::from_le_bytes([buf[off], buf[off + 1]])
}

#[inline]
fn le32(buf: &[u8], off: usize) -> u32 {
    u32::from_le_bytes([buf[off], buf[off + 1], buf[off + 2], buf[off + 3]])
}

#[inline]
fn le64(buf: &[u8], off: usize) -> u64 {
    u64::from_le_bytes([
        buf[off],
        buf[off + 1],
        buf[off + 2],
        buf[off + 3],
        buf[off + 4],
        buf[off + 5],
        buf[off + 6],
        buf[off + 7],
    ])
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
fn put_le64(buf: &mut [u8], off: usize, v: u64) {
    buf[off..off + 8].copy_from_slice(&v.to_le_bytes());
}

#[inline]
fn upcase_u16(cu: u16) -> u16 {
    if (b'a' as u16..=b'z' as u16).contains(&cu) {
        cu - 32
    } else {
        cu
    }
}

/// Computes the official Microsoft exFAT Boot Region Checksum (§3.4) over sectors 0..=10,
/// skipping `VolumeFlags` (bytes 106, 107) and `PercentInUse` (byte 112).
#[allow(dead_code)]
pub fn exfat_boot_checksum(sectors_0_to_10: &[u8]) -> u32 {
    let mut checksum: u32 = 0;
    for (idx, &byte) in sectors_0_to_10.iter().enumerate() {
        if idx == 106 || idx == 107 || idx == 112 {
            continue;
        }
        checksum = checksum.rotate_right(1).wrapping_add(byte as u32);
    }
    checksum
}

/// Computes the Microsoft exFAT Up-case Table checksum (§7.2.1).
fn exfat_table_checksum(table_bytes: &[u8]) -> u32 {
    let mut checksum: u32 = 0;
    for &byte in table_bytes {
        checksum = checksum.rotate_right(1).wrapping_add(byte as u32);
    }
    checksum
}

/// Computes the 16-bit Microsoft exFAT Directory Entry Set Checksum (§7.4.2),
/// skipping bytes 2 and 3 (the `SetChecksum` field inside the primary `0x85` entry).
#[allow(dead_code)]
pub fn exfat_entry_set_checksum(entry_set: &[u8]) -> u16 {
    let mut checksum: u16 = 0;
    for (idx, &byte) in entry_set.iter().enumerate() {
        if idx == 2 || idx == 3 {
            continue;
        }
        checksum = checksum.rotate_right(1).wrapping_add(byte as u16);
    }
    checksum
}

/// Computes the 16-bit Microsoft exFAT Stream Extension `NameHash` (§7.6.4) over
/// the up-cased UTF-16LE code units of a filename.
#[allow(dead_code)]
pub fn exfat_name_hash(utf16_units: &[u16]) -> u16 {
    let mut hash: u16 = 0;
    for &cu in utf16_units {
        let up = upcase_u16(cu).to_le_bytes();
        hash = hash.rotate_right(1).wrapping_add(up[0] as u16);
        hash = hash.rotate_right(1).wrapping_add(up[1] as u16);
    }
    hash
}

fn validate_and_encode_name(name: &str) -> Result<Vec<u16>, &'static str> {
    if name.is_empty() {
        return Err("Empty exFAT filename");
    }
    for ch in name.chars() {
        if (ch as u32) < 0x20
            || matches!(ch, '"' | '*' | '/' | ':' | '<' | '>' | '?' | '\\' | '|')
        {
            return Err("Invalid character in exFAT filename");
        }
    }
    let units: Vec<u16> = name.encode_utf16().collect();
    if units.is_empty() || units.len() > 255 {
        return Err("exFAT filename length must be 1..=255 UTF-16 code units");
    }
    Ok(units)
}

fn decode_utf16(units: &[u16]) -> String {
    let mut out = String::new();
    for res in char::decode_utf16(units.iter().copied()) {
        match res {
            Ok(ch) => out.push(ch),
            Err(_) => out.push('\u{FFFD}'),
        }
    }
    out
}

fn names_equal_exfat(a: &[u16], b: &[u16]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    for (&ca, &cb) in a.iter().zip(b.iter()) {
        if upcase_u16(ca) != upcase_u16(cb) {
            return false;
        }
    }
    true
}

#[inline]
fn cluster_byte_offset(info: &ExfatInfo, cluster: u32) -> Option<usize> {
    if cluster < 2 || cluster >= info.cluster_count.saturating_add(2) {
        return None;
    }
    let heap_off = (info.cluster_heap_offset as usize).checked_mul(info.bytes_per_sector)?;
    let rel = ((cluster - 2) as usize).checked_mul(info.bytes_per_cluster)?;
    heap_off.checked_add(rel)
}

#[inline]
fn fat_entry_offset(info: &ExfatInfo, fat_idx: u8, cluster: u32) -> Option<usize> {
    let fat_base_sec = (info.fat_offset as usize)
        .checked_add((fat_idx as usize).checked_mul(info.fat_length as usize)?)?;
    let fat_base = fat_base_sec.checked_mul(info.bytes_per_sector)?;
    let entry_off = (cluster as usize).checked_mul(4)?;
    let fat_bytes = (info.fat_length as usize).checked_mul(info.bytes_per_sector)?;
    if entry_off + 4 > fat_bytes {
        return None;
    }
    fat_base.checked_add(entry_off)
}

fn read_fat(img: &[u8], info: &ExfatInfo, cluster: u32) -> Option<u32> {
    let off = fat_entry_offset(info, 0, cluster)?;
    if off + 4 > img.len() {
        return None;
    }
    Some(le32(img, off))
}

fn write_fat(img: &mut [u8], info: &ExfatInfo, cluster: u32, value: u32) -> Result<(), &'static str> {
    for fat_idx in 0..info.num_fats {
        let off = fat_entry_offset(info, fat_idx, cluster).ok_or("FAT offset out of range")?;
        if off + 4 > img.len() {
            return Err("FAT write out of bounds");
        }
        put_le32(img, off, value);
    }
    Ok(())
}

fn collect_cluster_chain(
    img: &[u8],
    info: &ExfatInfo,
    start_cluster: u32,
    no_fat_chain: bool,
    max_clusters: Option<usize>,
) -> Result<Vec<u32>, &'static str> {
    if start_cluster < 2 {
        return Ok(Vec::new());
    }
    let limit = max_clusters
        .unwrap_or(info.cluster_count as usize)
        .min(info.cluster_count as usize);

    let mut chain = Vec::new();
    if no_fat_chain {
        for i in 0..limit {
            let c = start_cluster.saturating_add(i as u32);
            if c >= info.cluster_count.saturating_add(2) {
                return Err("Contiguous cluster chain exceeds volume");
            }
            chain.push(c);
        }
        return Ok(chain);
    }

    let mut cur = start_cluster;
    for _ in 0..=info.cluster_count {
        if cur < 2 || cur >= info.cluster_count.saturating_add(2) {
            return Err("Invalid cluster index in FAT chain");
        }
        chain.push(cur);
        if let Some(cap) = max_clusters {
            if chain.len() >= cap {
                break;
            }
        }
        let next = read_fat(img, info, cur).ok_or("FAT read out of bounds")?;
        if next >= EXFAT_FAT_MEDIA {
            break;
        }
        if next == 0 || next == EXFAT_FAT_BAD {
            return Err("Corrupted or free cluster inside FAT chain");
        }
        cur = next;
    }

    if chain.len() > info.cluster_count as usize {
        return Err("FAT cluster chain cycle detected");
    }
    Ok(chain)
}

fn read_chain_bytes(
    img: &[u8],
    info: &ExfatInfo,
    clusters: &[u32],
    max_bytes: usize,
) -> Result<Vec<u8>, &'static str> {
    let mut out = Vec::with_capacity(max_bytes);
    let mut remaining = max_bytes;
    for &cluster in clusters {
        if remaining == 0 {
            break;
        }
        let off = cluster_byte_offset(info, cluster).ok_or("Cluster offset out of range")?;
        let end = off.checked_add(info.bytes_per_cluster).ok_or("Cluster overflow")?;
        if end > img.len() {
            return Err("Cluster read exceeds image size");
        }
        let take = remaining.min(info.bytes_per_cluster);
        out.extend_from_slice(&img[off..off + take]);
        remaining -= take;
    }
    Ok(out)
}

fn build_upcase_table() -> Vec<u8> {
    let mut table = Vec::with_capacity(256);
    for code in 0u16..128u16 {
        let up = upcase_u16(code);
        table.extend_from_slice(&up.to_le_bytes());
    }
    table
}

/// Formats an in-memory Microsoft exFAT disk image of `total_sectors` (512-byte sectors)
/// with Main + Backup Boot Regions, Boot Region Checksum, Allocation Bitmap, Up-case Table,
/// Volume Label, and initialized Root Directory.
#[allow(dead_code)]
pub fn format_exfat(total_sectors: usize, label: &str) -> Vec<u8> {
    let total_sectors = total_sectors.max(EXFAT_MIN_SECTORS);
    let bps_shift: u8 = 9;
    let bps: usize = EXFAT_SECTOR_SIZE;
    let spc_shift: u8 = if total_sectors >= 128 { 3 } else { 0 };
    let spc: usize = 1usize << spc_shift;
    let bpc: usize = bps * spc;

    let fat_offset: u32 = (EXFAT_BOOT_REGION_SECTORS * 2) as u32;
    let avail_sectors = total_sectors - fat_offset as usize;
    let est_clusters = avail_sectors / spc;
    let fat_bytes = (est_clusters + 2) * 4;
    let fat_length: u32 = fat_bytes.div_ceil(bps).max(1) as u32;

    let raw_heap = (fat_offset + fat_length) as usize;
    let aligned_heap = raw_heap.div_ceil(spc) * spc;
    let cluster_heap_offset = if aligned_heap + spc * 4 <= total_sectors {
        aligned_heap as u32
    } else {
        raw_heap as u32
    };

    let cluster_count = ((total_sectors - cluster_heap_offset as usize) / spc) as u32;

    let bitmap_bytes = (cluster_count as usize).div_ceil(8).max(1);
    let bitmap_clusters = bitmap_bytes.div_ceil(bpc).max(1) as u32;
    let bitmap_first: u32 = 2;
    let upcase_first: u32 = bitmap_first + bitmap_clusters;
    let root_first: u32 = upcase_first + 1;

    let mut img = vec![0u8; total_sectors * bps];

    // Sector 0: Volume Boot Record (VBR)
    img[0] = 0xEB;
    img[1] = 0x76;
    img[2] = 0x90;
    img[3..11].copy_from_slice(EXFAT_OEM);
    // Bytes 11..64 remain zero (MustBeZero)
    put_le64(&mut img, 64, 0);
    put_le64(&mut img, 72, total_sectors as u64);
    put_le32(&mut img, 80, fat_offset);
    put_le32(&mut img, 84, fat_length);
    put_le32(&mut img, 88, cluster_heap_offset);
    put_le32(&mut img, 92, cluster_count);
    put_le32(&mut img, 96, root_first);
    put_le32(&mut img, 100, 0x574D_4F53); // "WMOS" serial
    put_le16(&mut img, 104, 0x0100); // Revision 1.00
    put_le16(&mut img, 106, 0x0000); // VolumeFlags (clean)
    img[108] = bps_shift;
    img[109] = spc_shift;
    img[110] = 1; // NumberOfFats
    img[111] = 0x80; // DriveSelect
    let used_init = (bitmap_clusters + 2) as u64;
    img[112] = ((used_init * 100) / (cluster_count.max(1) as u64)) as u8;
    img[510] = 0x55;
    img[511] = 0xAA;

    // Sectors 1..=8: Extended Boot Sectors with trailing 0x000055AA signature
    for sec in 1..=8 {
        let base = sec * bps;
        img[base + bps - 2] = 0x55;
        img[base + bps - 1] = 0xAA;
    }

    // Sector 11: Boot Checksum Sector (128 repetitions of BootChecksum)
    let boot_sum = exfat_boot_checksum(&img[0..bps * 11]);
    let sum_bytes = boot_sum.to_le_bytes();
    let sum_sec_base = 11 * bps;
    for slot in 0..(bps / 4) {
        img[sum_sec_base + slot * 4..sum_sec_base + slot * 4 + 4].copy_from_slice(&sum_bytes);
    }

    // Sectors 12..=23: Backup Boot Region (exact copy of Main Boot Region)
    let main_region = img[0..bps * EXFAT_BOOT_REGION_SECTORS].to_vec();
    img[bps * EXFAT_BOOT_REGION_SECTORS..bps * EXFAT_BOOT_REGION_SECTORS * 2]
        .copy_from_slice(&main_region);

    // Initialize FAT
    let fat_base = (fat_offset as usize) * bps;
    put_le32(&mut img, fat_base, EXFAT_FAT_MEDIA);
    put_le32(&mut img, fat_base + 4, EXFAT_FAT_EOC);
    for i in 0..bitmap_clusters {
        let c = bitmap_first + i;
        let next = if i + 1 < bitmap_clusters { c + 1 } else { EXFAT_FAT_EOC };
        put_le32(&mut img, fat_base + (c as usize) * 4, next);
    }
    put_le32(&mut img, fat_base + (upcase_first as usize) * 4, EXFAT_FAT_EOC);
    put_le32(&mut img, fat_base + (root_first as usize) * 4, EXFAT_FAT_EOC);

    let heap_base = (cluster_heap_offset as usize) * bps;

    // Initialize Allocation Bitmap (clusters bitmap_first..=root_first marked allocated)
    let bitmap_off = heap_base + ((bitmap_first - 2) as usize) * bpc;
    for c in bitmap_first..=root_first {
        let bit_idx = (c - 2) as usize;
        img[bitmap_off + (bit_idx / 8)] |= 1u8 << (bit_idx % 8);
    }

    // Initialize Up-case Table
    let upcase_bytes = build_upcase_table();
    let upcase_sum = exfat_table_checksum(&upcase_bytes);
    let upcase_off = heap_base + ((upcase_first - 2) as usize) * bpc;
    img[upcase_off..upcase_off + upcase_bytes.len()].copy_from_slice(&upcase_bytes);

    // Initialize Root Directory (Volume Label + Allocation Bitmap + Up-case Table)
    let root_off = heap_base + ((root_first - 2) as usize) * bpc;

    // Entry 0: Volume Label (0x83 or 0x03)
    let label_units: Vec<u16> = label.encode_utf16().take(11).collect();
    if label_units.is_empty() {
        img[root_off] = ENTRY_VOLUME_LABEL_EMPTY;
    } else {
        img[root_off] = ENTRY_VOLUME_LABEL;
        img[root_off + 1] = label_units.len() as u8;
        for (i, &cu) in label_units.iter().enumerate() {
            put_le16(&mut img, root_off + 2 + i * 2, cu);
        }
    }

    // Entry 1: Allocation Bitmap (0x81)
    let e1 = root_off + 32;
    img[e1] = ENTRY_ALLOC_BITMAP;
    img[e1 + 1] = 0; // BitmapFlags (first FAT)
    put_le32(&mut img, e1 + 20, bitmap_first);
    put_le64(&mut img, e1 + 24, bitmap_bytes as u64);

    // Entry 2: Up-case Table (0x82)
    let e2 = root_off + 64;
    img[e2] = ENTRY_UPCASE_TABLE;
    put_le32(&mut img, e2 + 4, upcase_sum);
    put_le32(&mut img, e2 + 20, upcase_first);
    put_le64(&mut img, e2 + 24, upcase_bytes.len() as u64);

    img
}

/// Validates and mounts an exFAT volume image, verifying VBR geometry, `EXFAT   ` OEM ID,
/// `MustBeZero` region, boot signature, and Microsoft Boot Region Checksum (§3.4).
#[allow(dead_code)]
pub fn mount_exfat(img: &[u8]) -> Result<ExfatInfo, &'static str> {
    if img.len() < EXFAT_SECTOR_SIZE * EXFAT_BOOT_REGION_SECTORS {
        return Err("exFAT image smaller than Main Boot Region");
    }
    if &img[3..11] != EXFAT_OEM {
        return Err("Invalid exFAT OEM signature");
    }
    if !img[11..64].iter().all(|&b| b == 0) {
        return Err("exFAT VBR MustBeZero field is non-zero");
    }
    if img[510] != 0x55 || img[511] != 0xAA {
        return Err("Missing exFAT VBR 0xAA55 signature");
    }

    let bps_shift = img[108];
    let spc_shift = img[109];
    if !(9..=12).contains(&bps_shift) {
        return Err("Invalid exFAT BytesPerSectorShift");
    }
    if spc_shift > 25 - bps_shift {
        return Err("Invalid exFAT SectorsPerClusterShift");
    }

    let bytes_per_sector = 1usize << bps_shift;
    let bytes_per_cluster = bytes_per_sector << spc_shift;
    let boot_region_bytes = bytes_per_sector
        .checked_mul(EXFAT_BOOT_REGION_SECTORS)
        .ok_or("Boot region size overflow")?;
    if img.len() < boot_region_bytes {
        return Err("exFAT image truncated before Boot Checksum sector");
    }

    // Verify Microsoft Boot Region Checksum over sectors 0..=10 against every slot in sector 11
    let sum_len = bytes_per_sector * 11;
    let expected_sum = exfat_boot_checksum(&img[0..sum_len]);
    let sum_sec = &img[sum_len..boot_region_bytes];
    for slot in 0..(bytes_per_sector / 4) {
        if le32(sum_sec, slot * 4) != expected_sum {
            return Err("exFAT boot region checksum mismatch");
        }
    }

    let volume_length = le64(img, 72);
    let fat_offset = le32(img, 80);
    let fat_length = le32(img, 84);
    let cluster_heap_offset = le32(img, 88);
    let cluster_count = le32(img, 92);
    let first_cluster_of_root = le32(img, 96);
    let volume_serial = le32(img, 100);
    let fs_revision = le16(img, 104);
    let num_fats = img[110];

    if num_fats != 1 && num_fats != 2 {
        return Err("Invalid exFAT NumberOfFats");
    }
    if fat_offset < (EXFAT_BOOT_REGION_SECTORS * 2) as u32 || fat_length == 0 {
        return Err("Invalid exFAT FAT geometry");
    }
    let fat_end = (fat_offset as u64)
        .checked_add((fat_length as u64).checked_mul(num_fats as u64).ok_or("FAT overflow")?)
        .ok_or("FAT end overflow")?;
    if (cluster_heap_offset as u64) < fat_end {
        return Err("exFAT ClusterHeapOffset overlaps FAT");
    }
    if cluster_count == 0
        || first_cluster_of_root < 2
        || first_cluster_of_root >= cluster_count.saturating_add(2)
    {
        return Err("Invalid exFAT root directory cluster");
    }

    let data_sectors = (cluster_count as u64)
        .checked_shl(spc_shift as u32)
        .ok_or("Cluster heap sector overflow")?;
    let required_sectors = (cluster_heap_offset as u64)
        .checked_add(data_sectors)
        .ok_or("Volume sector count overflow")?;
    if volume_length < required_sectors {
        return Err("exFAT VolumeLength smaller than Cluster Heap");
    }
    let required_bytes = required_sectors
        .checked_mul(bytes_per_sector as u64)
        .ok_or("Volume byte size overflow")?;
    if (img.len() as u64) < required_bytes {
        return Err("exFAT image truncated before end of Cluster Heap");
    }

    let mut info = ExfatInfo {
        volume_length,
        fat_offset,
        fat_length,
        cluster_heap_offset,
        cluster_count,
        first_cluster_of_root,
        bytes_per_sector_shift: bps_shift,
        sectors_per_cluster_shift: spc_shift,
        bytes_per_sector,
        bytes_per_cluster,
        volume_serial,
        fs_revision,
        num_fats,
        boot_checksum: expected_sum,
        label: String::new(),
    };

    // Extract Volume Label (0x83) if present in root directory
    if let Ok(root_chain) =
        collect_cluster_chain(img, &info, info.first_cluster_of_root, false, None)
    {
        if let Ok(root_bytes) =
            read_chain_bytes(img, &info, &root_chain, root_chain.len() * info.bytes_per_cluster)
        {
            for chunk in root_bytes.chunks_exact(32) {
                if chunk[0] == ENTRY_EOD {
                    break;
                }
                if chunk[0] == ENTRY_VOLUME_LABEL {
                    let count = (chunk[1] as usize).min(11);
                    let mut units = Vec::with_capacity(count);
                    for i in 0..count {
                        units.push(le16(chunk, 2 + i * 2));
                    }
                    info.label = decode_utf16(&units);
                    break;
                }
            }
        }
    }

    Ok(info)
}

struct ParsedRootEntry {
    entry: ExfatDirEntry,
    utf16_name: Vec<u16>,
    first_slot: usize,
    slot_count: usize,
}

fn parse_root_entries(
    img: &[u8],
    info: &ExfatInfo,
) -> Result<(Vec<u32>, Vec<u8>, Vec<ParsedRootEntry>, Option<(u32, usize)>), &'static str> {
    let root_chain = collect_cluster_chain(img, info, info.first_cluster_of_root, false, None)?;
    let root_bytes =
        read_chain_bytes(img, info, &root_chain, root_chain.len() * info.bytes_per_cluster)?;

    let total_slots = root_bytes.len() / 32;
    let mut entries = Vec::new();
    let mut bitmap_loc: Option<(u32, usize)> = None;

    let mut slot = 0usize;
    while slot < total_slots {
        let base = slot * 32;
        let etype = root_bytes[base];

        if etype == ENTRY_EOD {
            break;
        }
        if etype == ENTRY_ALLOC_BITMAP && (root_bytes[base + 1] & 0x01) == 0 {
            let first = le32(&root_bytes, base + 20);
            let len = le64(&root_bytes, base + 24) as usize;
            bitmap_loc = Some((first, len));
            slot += 1;
            continue;
        }
        if etype != ENTRY_FILE {
            slot += 1;
            continue;
        }

        let secondary_count = root_bytes[base + 1] as usize;
        if !(2..=18).contains(&secondary_count) || slot + 1 + secondary_count > total_slots {
            slot += 1;
            continue;
        }

        let set_len = (1 + secondary_count) * 32;
        let set_bytes = &root_bytes[base..base + set_len];
        let stored_sum = le16(set_bytes, 2);
        let computed_sum = exfat_entry_set_checksum(set_bytes);
        if stored_sum != computed_sum {
            slot += 1 + secondary_count;
            continue;
        }

        let stream = &set_bytes[32..64];
        if stream[0] != ENTRY_STREAM_EXT {
            slot += 1 + secondary_count;
            continue;
        }

        let sec_flags = stream[1];
        let name_len = stream[3] as usize;
        let stored_hash = le16(stream, 4);
        let first_cluster = le32(stream, 20);
        let data_length = le64(stream, 24);
        let max_name_slots = (secondary_count - 1) * 15;
        if name_len == 0 || name_len > 255 || name_len > max_name_slots {
            slot += 1 + secondary_count;
            continue;
        }

        let mut units = Vec::with_capacity(name_len);
        let mut valid_names = true;
        for sec_i in 1..secondary_count {
            let fn_entry = &set_bytes[(1 + sec_i) * 32..(2 + sec_i) * 32];
            if fn_entry[0] != ENTRY_FILE_NAME {
                valid_names = false;
                break;
            }
            for ch_i in 0..15 {
                if units.len() >= name_len {
                    break;
                }
                units.push(le16(fn_entry, 2 + ch_i * 2));
            }
        }
        if !valid_names || units.len() != name_len || exfat_name_hash(&units) != stored_hash {
            slot += 1 + secondary_count;
            continue;
        }

        let attributes = le16(set_bytes, 4);
        let name = decode_utf16(&units);
        entries.push(ParsedRootEntry {
            entry: ExfatDirEntry {
                name,
                size: data_length,
                first_cluster,
                is_dir: (attributes & ATTR_DIRECTORY) != 0,
                attributes,
                no_fat_chain: (sec_flags & FLAG_NO_FAT_CHAIN) != 0,
                set_checksum: stored_sum,
            },
            utf16_name: units,
            first_slot: slot,
            slot_count: 1 + secondary_count,
        });

        slot += 1 + secondary_count;
    }

    Ok((root_chain, root_bytes, entries, bitmap_loc))
}

fn bitmap_get(bitmap: &[u8], cluster: u32) -> bool {
    if cluster < 2 {
        return true;
    }
    let idx = (cluster - 2) as usize;
    let byte_i = idx / 8;
    if byte_i >= bitmap.len() {
        return true;
    }
    (bitmap[byte_i] & (1u8 << (idx % 8))) != 0
}

fn bitmap_set(bitmap: &mut [u8], cluster: u32, used: bool) {
    if cluster < 2 {
        return;
    }
    let idx = (cluster - 2) as usize;
    let byte_i = idx / 8;
    if byte_i >= bitmap.len() {
        return;
    }
    let mask = 1u8 << (idx % 8);
    if used {
        bitmap[byte_i] |= mask;
    } else {
        bitmap[byte_i] &= !mask;
    }
}

fn write_chain_bytes(
    img: &mut [u8],
    info: &ExfatInfo,
    clusters: &[u32],
    data: &[u8],
    zero_tail: bool,
) -> Result<(), &'static str> {
    let mut written = 0usize;
    for &cluster in clusters {
        let off = cluster_byte_offset(info, cluster).ok_or("Cluster offset out of range")?;
        let end = off.checked_add(info.bytes_per_cluster).ok_or("Cluster overflow")?;
        if end > img.len() {
            return Err("Cluster write exceeds image size");
        }
        let rem = data.len().saturating_sub(written);
        let copy_len = rem.min(info.bytes_per_cluster);
        if copy_len > 0 {
            img[off..off + copy_len].copy_from_slice(&data[written..written + copy_len]);
        }
        if zero_tail && copy_len < info.bytes_per_cluster {
            img[off + copy_len..end].fill(0);
        }
        written += copy_len;
    }
    Ok(())
}

fn encode_file_entry_set(
    utf16_name: &[u16],
    data_len: u64,
    first_cluster: u32,
    attributes: u16,
    no_fat_chain: bool,
) -> Vec<u8> {
    let name_entries = utf16_name.len().div_ceil(15);
    let secondary_count = 1 + name_entries;
    let mut buf = vec![0u8; (1 + secondary_count) * 32];

    // Primary entry: 0x85 File Directory Entry
    buf[0] = ENTRY_FILE;
    buf[1] = secondary_count as u8;
    // SetChecksum at 2..4 filled last
    put_le16(&mut buf, 4, attributes);
    put_le32(&mut buf, 8, DEFAULT_DOS_TIMESTAMP);
    put_le32(&mut buf, 12, DEFAULT_DOS_TIMESTAMP);
    put_le32(&mut buf, 16, DEFAULT_DOS_TIMESTAMP);
    buf[22] = 0x80; // UTC+0 valid
    buf[23] = 0x80;
    buf[24] = 0x80;

    // First secondary entry: 0xC0 Stream Extension
    let s = 32;
    buf[s] = ENTRY_STREAM_EXT;
    buf[s + 1] = FLAG_ALLOC_POSSIBLE | if no_fat_chain { FLAG_NO_FAT_CHAIN } else { 0 };
    buf[s + 3] = utf16_name.len() as u8;
    put_le16(&mut buf, s + 4, exfat_name_hash(utf16_name));
    put_le64(&mut buf, s + 8, data_len); // ValidDataLength
    put_le32(&mut buf, s + 20, first_cluster);
    put_le64(&mut buf, s + 24, data_len); // DataLength

    // Remaining secondary entries: 0xC1 File Name entries (15 UTF-16LE code units each)
    for (chunk_i, chunk) in utf16_name.chunks(15).enumerate() {
        let off = (2 + chunk_i) * 32;
        buf[off] = ENTRY_FILE_NAME;
        buf[off + 1] = 0;
        for (i, &cu) in chunk.iter().enumerate() {
            put_le16(&mut buf, off + 2 + i * 2, cu);
        }
    }

    let checksum = exfat_entry_set_checksum(&buf);
    put_le16(&mut buf, 2, checksum);
    buf
}

fn find_free_dir_slot_run(root_bytes: &[u8], needed: usize) -> Option<usize> {
    let total_slots = root_bytes.len() / 32;
    let mut run_start = 0usize;
    let mut run_len = 0usize;

    for slot in 0..total_slots {
        let etype = root_bytes[slot * 32];
        // Available if end-of-directory (0x00) or deleted/unused (high bit 0)
        if etype == ENTRY_EOD || (etype & 0x80) == 0 {
            if run_len == 0 {
                run_start = slot;
            }
            run_len += 1;
            if run_len >= needed {
                return Some(run_start);
            }
        } else {
            run_len = 0;
        }
    }
    None
}

/// Lists all valid files and directories stored in the root directory of an exFAT image.
#[allow(dead_code)]
pub fn list_exfat_root(img: &[u8]) -> Vec<ExfatDirEntry> {
    let Ok(info) = mount_exfat(img) else {
        return Vec::new();
    };
    let Ok((_, _, parsed, _)) = parse_root_entries(img, &info) else {
        return Vec::new();
    };
    parsed.into_iter().map(|p| p.entry).collect()
}

/// Reads a file from the root directory of an exFAT image by case-insensitive Unicode filename.
#[allow(dead_code)]
pub fn read_exfat_file(img: &[u8], name: &str) -> Option<Vec<u8>> {
    let info = mount_exfat(img).ok()?;
    let target_units = validate_and_encode_name(name).ok()?;
    let (_, _, parsed, _) = parse_root_entries(img, &info).ok()?;

    let found = parsed
        .into_iter()
        .find(|p| !p.entry.is_dir && names_equal_exfat(&p.utf16_name, &target_units))?;

    if found.entry.size == 0 {
        return Some(Vec::new());
    }

    let byte_len = usize::try_from(found.entry.size).ok()?;
    let needed_clusters = byte_len.div_ceil(info.bytes_per_cluster);
    let chain = collect_cluster_chain(
        img,
        &info,
        found.entry.first_cluster,
        found.entry.no_fat_chain,
        Some(needed_clusters),
    )
    .ok()?;
    if chain.len() < needed_clusters {
        return None;
    }
    read_chain_bytes(img, &info, &chain, byte_len).ok()
}

/// Writes (or replaces) a file in the root directory of a formatted exFAT image,
/// updating the Allocation Bitmap, FAT chain, UTF-16LE Directory Entry Set, and `PercentInUse`.
#[allow(dead_code)]
pub fn write_exfat_file(img: &mut [u8], name: &str, data: &[u8]) -> Result<(), &'static str> {
    let info = mount_exfat(img)?;
    let utf16_name = validate_and_encode_name(name)?;

    let (mut root_chain, mut root_bytes, parsed, bitmap_loc) = parse_root_entries(img, &info)?;
    let (bitmap_first, bitmap_len) = bitmap_loc.ok_or("Missing exFAT Allocation Bitmap entry")?;

    let bitmap_clusters = bitmap_len.div_ceil(info.bytes_per_cluster).max(1);
    let bitmap_chain = collect_cluster_chain(img, &info, bitmap_first, false, Some(bitmap_clusters))?;
    let mut bitmap = read_chain_bytes(img, &info, &bitmap_chain, bitmap_len)?;

    // If replacing an existing file, validate it's not a directory and compute reclaimable clusters
    let existing = parsed
        .iter()
        .find(|p| names_equal_exfat(&p.utf16_name, &utf16_name));
    let mut old_clusters = Vec::new();
    let mut old_slots: Option<(usize, usize)> = None;
    if let Some(prev) = existing {
        if prev.entry.is_dir {
            return Err("Cannot overwrite directory with regular file");
        }
        if prev.entry.size > 0 && prev.entry.first_cluster >= 2 {
            let prev_len = usize::try_from(prev.entry.size).unwrap_or(0);
            let prev_need = prev_len.div_ceil(info.bytes_per_cluster);
            old_clusters = collect_cluster_chain(
                img,
                &info,
                prev.entry.first_cluster,
                prev.entry.no_fat_chain,
                Some(prev_need),
            )?;
        }
        old_slots = Some((prev.first_slot, prev.slot_count));
    }

    // Temporarily preview bitmap with old file reclaimed to verify total capacity before mutating
    let mut next_bitmap = bitmap.clone();
    for &c in &old_clusters {
        bitmap_set(&mut next_bitmap, c, false);
    }

    // Mark old directory slots deleted in working copy to compute slot placement accurately
    if let Some((first_slot, slot_count)) = old_slots {
        for s in first_slot..first_slot + slot_count {
            root_bytes[s * 32] &= 0x7F;
        }
    }

    let needed_file_clusters = data.len().div_ceil(info.bytes_per_cluster);
    let entry_set_slots = 2 + utf16_name.len().div_ceil(15);
    let need_root_expand = find_free_dir_slot_run(&root_bytes, entry_set_slots).is_none();
    let total_needed_clusters = needed_file_clusters + if need_root_expand { 1 } else { 0 };

    let mut allocated = Vec::with_capacity(total_needed_clusters);
    for c in 2..info.cluster_count.saturating_add(2) {
        if allocated.len() >= total_needed_clusters {
            break;
        }
        if !bitmap_get(&next_bitmap, c) {
            bitmap_set(&mut next_bitmap, c, true);
            allocated.push(c);
        }
    }
    if allocated.len() < total_needed_clusters {
        return Err("Insufficient free clusters on exFAT volume");
    }

    // Clear old FAT entries now that allocation is guaranteed to succeed
    for &c in &old_clusters {
        write_fat(img, &info, c, 0)?;
    }

    let file_clusters = &allocated[..needed_file_clusters];
    let root_extra = if need_root_expand {
        Some(allocated[needed_file_clusters])
    } else {
        None
    };

    // Write file payload and FAT chain
    if !file_clusters.is_empty() {
        write_chain_bytes(img, &info, file_clusters, data, true)?;
        for i in 0..file_clusters.len() {
            let next = if i + 1 < file_clusters.len() {
                file_clusters[i + 1]
            } else {
                EXFAT_FAT_EOC
            };
            write_fat(img, &info, file_clusters[i], next)?;
        }
    }

    // Expand root directory by 1 cluster if needed
    if let Some(extra_cluster) = root_extra {
        if let Some(&last_root) = root_chain.last() {
            write_fat(img, &info, last_root, extra_cluster)?;
        }
        write_fat(img, &info, extra_cluster, EXFAT_FAT_EOC)?;
        root_chain.push(extra_cluster);
        root_bytes.resize(root_bytes.len() + info.bytes_per_cluster, 0);
    }

    // Encode and place directory entry set in root directory
    let first_cluster = file_clusters.first().copied().unwrap_or(0);
    let entry_set = encode_file_entry_set(
        &utf16_name,
        data.len() as u64,
        first_cluster,
        ATTR_ARCHIVE,
        false,
    );
    let start_slot = find_free_dir_slot_run(&root_bytes, entry_set_slots)
        .ok_or("Failed to allocate root directory entry set")?;
    let start_byte = start_slot * 32;
    root_bytes[start_byte..start_byte + entry_set.len()].copy_from_slice(&entry_set);

    // Flush root directory and updated Allocation Bitmap back to image
    write_chain_bytes(img, &info, &root_chain, &root_bytes, false)?;
    bitmap.copy_from_slice(&next_bitmap);
    write_chain_bytes(img, &info, &bitmap_chain, &bitmap, false)?;

    // Update PercentInUse (byte 112 — excluded from BootChecksum per §3.4)
    let mut used_clusters = 0u64;
    for c in 2..info.cluster_count.saturating_add(2) {
        if bitmap_get(&bitmap, c) {
            used_clusters += 1;
        }
    }
    img[112] = ((used_clusters * 100) / (info.cluster_count.max(1) as u64)) as u8;

    Ok(())
}

/// Self-test verifying 256 KiB exFAT formatting, VBR + §3.4 boot region checksum,
/// ASCII multi-cluster + UTF-16LE/CJK filename read/write, directory listing,
/// entry-set checksum verification, and corrupted VBR checksum rejection.
#[allow(dead_code)]
pub fn exfat_selftest() -> bool {
    // Format a 256 KiB exFAT volume (512 sectors * 512 bytes)
    let mut img = format_exfat(512, "WMOS_EXFAT");
    if img.len() != 256 * 1024 {
        return false;
    }

    // Mount and verify VBR + Boot Region Checksum
    let Ok(info) = mount_exfat(&img) else {
        return false;
    };
    if info.volume_length != 512
        || info.bytes_per_sector != 512
        || info.bytes_per_cluster != 4096
        || info.label != "WMOS_EXFAT"
        || info.boot_checksum != exfat_boot_checksum(&img[0..512 * 11])
    {
        return false;
    }

    // Verify §3.4 skip bytes (106, 107, 112): mutating VolumeFlags/PercentInUse preserves checksum
    let orig_sum = exfat_boot_checksum(&img[0..512 * 11]);
    img[106] = 0x02; // VolumeDirty bit
    img[112] = 0x2A; // PercentInUse
    if exfat_boot_checksum(&img[0..512 * 11]) != orig_sum || mount_exfat(&img).is_err() {
        return false;
    }
    img[106] = 0x00;

    // Write & read back a multi-cluster (>4 KiB) ASCII file
    let mut ascii_payload = Vec::with_capacity(6144);
    for i in 0..6144usize {
        ascii_payload.push(b'A' + (i % 26) as u8);
    }
    if write_exfat_file(&mut img, "hello_wmos.txt", &ascii_payload).is_err() {
        return false;
    }
    if read_exfat_file(&img, "hello_wmos.txt").as_deref() != Some(ascii_payload.as_slice()) {
        return false;
    }
    // Verify case-insensitive ASCII lookup
    if read_exfat_file(&img, "HELLO_WMOS.TXT").as_deref() != Some(ascii_payload.as_slice()) {
        return false;
    }

    // Write & read back a CJK UTF-16LE filename
    let cjk_name = "WMOS商业测试文档.txt";
    let cjk_payload = "WMOS 跨平台 exFAT 商业文件测试成功！".as_bytes();
    if write_exfat_file(&mut img, cjk_name, cjk_payload).is_err() {
        return false;
    }
    if read_exfat_file(&img, cjk_name).as_deref() != Some(cjk_payload) {
        return false;
    }

    // Write & read back a >15-char CJK filename spanning multiple 0xC1 File Name entries
    let long_cjk_name = "WMOS商业测试文档_多段UTF16长文件名.txt";
    let long_payload = b"multi-0xC1-utf16le-entry-ok";
    if write_exfat_file(&mut img, long_cjk_name, long_payload).is_err() {
        return false;
    }
    if read_exfat_file(&img, long_cjk_name).as_deref() != Some(long_payload.as_slice()) {
        return false;
    }

    // Verify directory listing and non-zero entry-set checksums
    let entries = list_exfat_root(&img);
    if entries.len() != 3 {
        return false;
    }
    let has_ascii = entries.iter().any(|e| {
        e.name == "hello_wmos.txt" && e.size == 6144 && !e.is_dir && e.set_checksum != 0
    });
    let has_cjk = entries.iter().any(|e| {
        e.name == cjk_name
            && e.size == cjk_payload.len() as u64
            && !e.is_dir
            && e.set_checksum != 0
    });
    let has_long_cjk = entries.iter().any(|e| {
        e.name == long_cjk_name
            && e.size == long_payload.len() as u64
            && !e.is_dir
            && e.set_checksum != 0
    });
    if !has_ascii || !has_cjk || !has_long_cjk {
        return false;
    }

    // Verify overwriting an existing file replaces content cleanly without duplicate entries
    let updated_cjk = b"updated-cjk-content-v2";
    if write_exfat_file(&mut img, cjk_name, updated_cjk).is_err() {
        return false;
    }
    if read_exfat_file(&img, cjk_name).as_deref() != Some(updated_cjk.as_slice()) {
        return false;
    }
    if list_exfat_root(&img).len() != 3 {
        return false;
    }

    // Verify ExfatVolume wrapper round-trip
    let Ok(mut vol) = ExfatVolume::from_image(img.clone()) else {
        return false;
    };
    if vol.read_file(cjk_name).as_deref() != Some(updated_cjk.as_slice()) {
        return false;
    }
    if vol.write_file("zero.bin", b"").is_err() || vol.read_file("zero.bin").as_deref() != Some(b"".as_slice()) {
        return false;
    }
    if vol.list_root().len() != 4 {
        return false;
    }

    // Corrupt a checksummed VBR byte (VolumeSerialNumber at offset 100) and confirm rejection
    let mut corrupted = img;
    corrupted[100] ^= 0x01;
    if mount_exfat(&corrupted).is_ok() {
        return false;
    }
    if !list_exfat_root(&corrupted).is_empty() || read_exfat_file(&corrupted, cjk_name).is_some() {
        return false;
    }

    true
}
