use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use crate::drivers::block;

const EFI_SYSTEM_PART_GUID: [u8; 16] = [
    0x28, 0x73, 0x2A, 0xC1, 0x1F, 0xF8, 0xD2, 0x11, 0xBA, 0x4B, 0x00, 0xA0, 0xC9, 0x3E, 0xC9, 0x3B,
];
const MS_BASIC_DATA_GUID: [u8; 16] = [
    0xA2, 0xA0, 0xD0, 0xEB, 0xE5, 0xB9, 0x33, 0x44, 0x87, 0xC0, 0x68, 0xB6, 0xB7, 0x26, 0x99, 0xC7,
];

/// Maximum nested directory depth indexed and created on FAT32 volumes.
pub const MAX_DIR_DEPTH: usize = 16;
/// Maximum number of file records indexed per mounted FAT32 volume.
pub const MAX_FAT_FILES: usize = 4096;
/// Maximum FAT cluster chain hops traversed during read, scan, or free operations.
pub const MAX_CLUSTER_HOPS: usize = 524_288;
/// Maximum single-file read or write byte size (`96 MiB`, sufficient for GNU `cc1plus`).
pub const MAX_READ_BYTES: usize = 96 * 1024 * 1024;
/// Maximum contiguous sector run coalesced per `read_file` DMA transfer (`64 KiB`).
pub const MAX_READ_BURST_SECTORS: u64 = 128;
const FAT_EOC: u32 = 0x0FFF_FFFF;

/// Summary metadata for a mounted FAT32 volume.
#[allow(dead_code)]
#[derive(Clone)]
pub struct Fat32Info {
    pub bus: block::BlockBus,
    pub mount_prefix: &'static str,
    pub volume_label: String,
    pub sectors_per_cluster: u64,
    pub total_clusters: u32,
    pub file_count: usize,
    pub dir_count: usize,
}

/// Indexed FAT32 file location on disk.
#[derive(Clone)]
pub struct FatFileRecord {
    pub path: String,
    pub start_cluster: u32,
    pub size: usize,
}

/// Mounted FAT32 partition metadata, file index, and directory index.
pub struct Fat32Volume {
    pub bus: block::BlockBus,
    pub mount_prefix: &'static str,
    pub volume_label: String,
    pub sectors_per_cluster: u64,
    pub fat_start_lba: u64,
    pub data_start_lba: u64,
    pub num_fats: u64,
    pub sectors_per_fat: u64,
    pub root_cluster: u32,
    pub total_clusters: u32,
    pub files: Vec<FatFileRecord>,
    pub dirs: Vec<String>,
    pub file_index: Vec<(String, usize)>,
    pub dir_index: Vec<String>,
}

#[inline]
fn cmp_lower_with_raw(lower_key: &str, raw_query: &str) -> core::cmp::Ordering {
    let a = lower_key.as_bytes();
    let b = raw_query.as_bytes();
    let n = a.len().min(b.len());
    for i in 0..n {
        let ca = a[i];
        let cb = b[i].to_ascii_lowercase();
        if ca != cb {
            return ca.cmp(&cb);
        }
    }
    a.len().cmp(&b.len())
}

impl Fat32Volume {
    /// Returns summary metadata for this mounted FAT32 volume.
    pub fn info(&self) -> Fat32Info {
        Fat32Info {
            bus: self.bus,
            mount_prefix: self.mount_prefix,
            volume_label: self.volume_label.clone(),
            sectors_per_cluster: self.sectors_per_cluster,
            total_clusters: self.total_clusters,
            file_count: self.files.len(),
            dir_count: self.dirs.len(),
        }
    }

    /// Rebuilds the sorted ASCII-lowercase `O(log N)` lookup indexes from `self.files` and `self.dirs`.
    pub fn rebuild_index(&mut self) {
        self.file_index.clear();
        self.file_index.reserve(self.files.len());
        for (idx, rec) in self.files.iter().enumerate() {
            self.file_index.push((rec.path.to_ascii_lowercase(), idx));
        }
        self.file_index
            .sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));

        self.dir_index.clear();
        self.dir_index.reserve(self.dirs.len());
        for d in &self.dirs {
            self.dir_index.push(d.to_ascii_lowercase());
        }
        self.dir_index.sort();
        self.dir_index.dedup();
    }

    fn find_file_idx(&self, norm: &str) -> Option<usize> {
        let pos = self
            .file_index
            .partition_point(|(k, _)| cmp_lower_with_raw(k, norm) == core::cmp::Ordering::Less);
        let mut first_ci: Option<usize> = None;
        for (k, idx) in &self.file_index[pos..] {
            if cmp_lower_with_raw(k, norm) != core::cmp::Ordering::Equal {
                break;
            }
            if let Some(rec) = self.files.get(*idx) {
                if rec.path == norm {
                    return Some(*idx);
                }
                if first_ci.is_none() {
                    first_ci = Some(*idx);
                }
            }
        }
        first_ci
    }

    /// Looks up a file record by normalized path using `O(log N)` ASCII-case-insensitive binary search
    /// (preferring an exact-case match when present).
    pub fn find_file(&self, norm: &str) -> Option<&FatFileRecord> {
        let idx = self.find_file_idx(norm)?;
        self.files.get(idx)
    }

    /// Looks up a mutable file record by normalized path using `O(log N)` binary search.
    #[allow(dead_code)]
    pub fn find_file_mut(&mut self, norm: &str) -> Option<&mut FatFileRecord> {
        let idx = self.find_file_idx(norm)?;
        self.files.get_mut(idx)
    }

    /// Returns `true` if a directory matching `norm` (ASCII case-insensitive) exists in `O(log N)`.
    pub fn has_dir(&self, norm: &str) -> bool {
        self.dir_index
            .binary_search_by(|k| cmp_lower_with_raw(k, norm))
            .is_ok()
    }

    /// Returns `true` if this volume carries the `WMOSGCC` volume label or a `<prefix>/bin/gcc` binary.
    pub fn is_gcc_toolchain_volume(&self) -> bool {
        if self.volume_label.eq_ignore_ascii_case("WMOSGCC") {
            return true;
        }
        let expected = format!("{}/bin/gcc", self.mount_prefix);
        self.find_file(&expected).is_some()
    }
}

fn decode_volume_label(raw: &[u8]) -> String {
    let mut s = String::new();
    for &b in raw.iter().take(11) {
        if b == 0 {
            break;
        }
        if (0x20..=0x7E).contains(&b) {
            s.push(b as char);
        }
    }
    let trimmed = s.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("NO NAME") {
        String::new()
    } else {
        String::from(trimmed)
    }
}

#[inline]
fn cluster_to_lba(data_start_lba: u64, sectors_per_cluster: u64, cluster: u32) -> u64 {
    data_start_lba + ((cluster as u64 - 2) * sectors_per_cluster)
}

fn find_fat32_partition_lba(bus: block::BlockBus) -> Option<u64> {
    let mut sector = [0u8; 512];
    block::read_bus_sectors(bus, 1, 1, &mut sector).ok()?;

    if &sector[0..8] == b"EFI PART" {
        let part_lba = u64::from_le_bytes([
            sector[72], sector[73], sector[74], sector[75], sector[76], sector[77], sector[78],
            sector[79],
        ]);
        let num_entries = u32::from_le_bytes([sector[80], sector[81], sector[82], sector[83]]);
        let entry_size = u32::from_le_bytes([sector[84], sector[85], sector[86], sector[87]]) as usize;

        if entry_size >= 128 && (512 % entry_size) == 0 {
            let per_sector = 512 / entry_size;
            let max_entries = (num_entries as usize).min(128);
            let mut cur_sec = u64::MAX;

            for idx in 0..max_entries {
                let sec = part_lba + (idx / per_sector) as u64;
                if sec != cur_sec {
                    block::read_bus_sectors(bus, sec, 1, &mut sector).ok()?;
                    cur_sec = sec;
                }
                let off = (idx % per_sector) * entry_size;
                let guid = &sector[off..off + 16];
                if guid == &EFI_SYSTEM_PART_GUID || guid == &MS_BASIC_DATA_GUID {
                    let first_lba = u64::from_le_bytes([
                        sector[off + 32],
                        sector[off + 33],
                        sector[off + 34],
                        sector[off + 35],
                        sector[off + 36],
                        sector[off + 37],
                        sector[off + 38],
                        sector[off + 39],
                    ]);
                    if first_lba > 0 {
                        let mut psec = [0u8; 512];
                        if block::read_bus_sectors(bus, first_lba, 1, &mut psec).is_ok()
                            && &psec[82..87] == b"FAT32"
                        {
                            return Some(first_lba);
                        }
                        if guid == &EFI_SYSTEM_PART_GUID {
                            return Some(first_lba);
                        }
                    }
                }
            }
        }
    }

    block::read_bus_sectors(bus, 0, 1, &mut sector).ok()?;
    if sector[510] == 0x55 && sector[511] == 0xAA {
        if &sector[82..87] == b"FAT32" {
            return Some(0);
        }
        // Standard MBR Partition Table (common on Windows/Rufus USB flash drives)
        for p in 0..4usize {
            let off = 446 + p * 16;
            let ptype = sector[off + 4];
            if matches!(ptype, 0x0B | 0x0C | 0x0E) {
                let first_lba = u32::from_le_bytes([
                    sector[off + 8],
                    sector[off + 9],
                    sector[off + 10],
                    sector[off + 11],
                ]) as u64;
                if first_lba > 0 {
                    let mut psec = [0u8; 512];
                    if block::read_bus_sectors(bus, first_lba, 1, &mut psec).is_ok()
                        && &psec[82..87] == b"FAT32"
                    {
                        return Some(first_lba);
                    }
                }
            }
        }
    }

    None
}

fn next_cluster(bus: block::BlockBus, fat_start_lba: u64, cluster: u32) -> Option<u32> {
    let fat_offset = (cluster as u64) * 4;
    let fat_sector = fat_start_lba + (fat_offset / 512);
    let ent_offset = (fat_offset % 512) as usize;

    let mut sec = [0u8; 512];
    block::read_bus_sectors(bus, fat_sector, 1, &mut sec).ok()?;
    let val = u32::from_le_bytes([
        sec[ent_offset],
        sec[ent_offset + 1],
        sec[ent_offset + 2],
        sec[ent_offset + 3],
    ]) & 0x0FFF_FFFF;

    if (2..0x0FFF_FFF8).contains(&val) {
        Some(val)
    } else {
        None
    }
}

fn set_fat_entry(vol: &Fat32Volume, cluster: u32, val: u32) -> Result<(), &'static str> {
    if cluster < 2 || cluster >= vol.total_clusters.saturating_add(2) {
        return Err("Cluster index out of range");
    }

    let fat_offset = (cluster as u64) * 4;
    let rel_sector = fat_offset / 512;
    let ent_off = (fat_offset % 512) as usize;
    let mut sec = [0u8; 512];

    for fat_idx in 0..vol.num_fats {
        let sec_lba = vol.fat_start_lba + fat_idx * vol.sectors_per_fat + rel_sector;
        block::read_bus_sectors(vol.bus, sec_lba, 1, &mut sec)?;
        let existing = u32::from_le_bytes([
            sec[ent_off],
            sec[ent_off + 1],
            sec[ent_off + 2],
            sec[ent_off + 3],
        ]);
        let updated = (existing & 0xF000_0000) | (val & 0x0FFF_FFFF);
        let bytes = updated.to_le_bytes();
        sec[ent_off..ent_off + 4].copy_from_slice(&bytes);
        block::write_bus_sectors(vol.bus, sec_lba, 1, &sec)?;
    }

    Ok(())
}

fn free_chain(vol: &Fat32Volume, start_cluster: u32) -> Result<(), &'static str> {
    let mut cluster = start_cluster;
    for _ in 0..MAX_CLUSTER_HOPS {
        if cluster < 2 || cluster >= vol.total_clusters.saturating_add(2) {
            break;
        }
        let next = next_cluster(vol.bus, vol.fat_start_lba, cluster);
        set_fat_entry(vol, cluster, 0)?;
        match next {
            Some(nc) => cluster = nc,
            None => break,
        }
    }
    Ok(())
}

fn alloc_chain_vec(vol: &Fat32Volume, num_clusters: usize) -> Result<Vec<u32>, &'static str> {
    if num_clusters == 0 {
        return Ok(Vec::new());
    }

    let max_cluster = vol.total_clusters.saturating_add(2);
    let mut found = Vec::with_capacity(num_clusters);
    let mut sec = [0u8; 512];

    let mut c = 2u32;
    let mut loaded_sec = u64::MAX;

    while c < max_cluster && found.len() < num_clusters {
        let fat_offset = (c as u64) * 4;
        let rel_sec = fat_offset / 512;
        let ent_off = (fat_offset % 512) as usize;

        if rel_sec != loaded_sec {
            block::read_bus_sectors(vol.bus, vol.fat_start_lba + rel_sec, 1, &mut sec)?;
            loaded_sec = rel_sec;
        }

        let val = u32::from_le_bytes([
            sec[ent_off],
            sec[ent_off + 1],
            sec[ent_off + 2],
            sec[ent_off + 3],
        ]) & 0x0FFF_FFFF;

        if val == 0 {
            found.push(c);
        }
        c += 1;
    }

    if found.len() < num_clusters {
        return Err("FAT32 disk full");
    }

    // Batch FAT entry updates by FAT sector (up to 128 clusters per sector write) for fast multi-MiB writes.
    let mut idx = 0usize;
    while idx < found.len() {
        let rel_sec = ((found[idx] as u64) * 4) / 512;
        let mut end = idx + 1;
        while end < found.len() && (((found[end] as u64) * 4) / 512) == rel_sec {
            end += 1;
        }
        for fat_idx in 0..vol.num_fats {
            let sec_lba = vol.fat_start_lba + fat_idx * vol.sectors_per_fat + rel_sec;
            if let Err(e) = block::read_bus_sectors(vol.bus, sec_lba, 1, &mut sec) {
                for &written in &found[..idx] {
                    let _ = set_fat_entry(vol, written, 0);
                }
                return Err(e);
            }
            for j in idx..end {
                let ent_off = (((found[j] as u64) * 4) % 512) as usize;
                let next_val = if j + 1 < found.len() {
                    found[j + 1]
                } else {
                    FAT_EOC
                };
                let existing = u32::from_le_bytes([
                    sec[ent_off],
                    sec[ent_off + 1],
                    sec[ent_off + 2],
                    sec[ent_off + 3],
                ]);
                let updated = (existing & 0xF000_0000) | (next_val & 0x0FFF_FFFF);
                sec[ent_off..ent_off + 4].copy_from_slice(&updated.to_le_bytes());
            }
            if let Err(e) = block::write_bus_sectors(vol.bus, sec_lba, 1, &sec) {
                for &written in &found[..idx] {
                    let _ = set_fat_entry(vol, written, 0);
                }
                return Err(e);
            }
        }
        crate::task::wdt_kick();
        idx = end;
    }

    Ok(found)
}

fn alloc_chain(vol: &Fat32Volume, num_clusters: usize) -> Result<u32, &'static str> {
    let found = alloc_chain_vec(vol, num_clusters)?;
    Ok(found.first().copied().unwrap_or(0))
}

fn read_sectors_burst(
    bus: block::BlockBus,
    lba: u64,
    sectors: u16,
    dst: &mut [u8],
) -> Result<(), &'static str> {
    if block::read_bus_sectors(bus, lba, sectors, dst).is_ok() {
        return Ok(());
    }
    if sectors <= 8 {
        return Err("Block sector read failed");
    }
    let mut rem = sectors;
    let mut cur_lba = lba;
    let mut off = 0usize;
    while rem > 0 {
        let chunk = rem.min(8);
        let bytes = (chunk as usize) * 512;
        block::read_bus_sectors(bus, cur_lba, chunk, &mut dst[off..off + bytes])?;
        rem -= chunk;
        cur_lba += chunk as u64;
        off += bytes;
    }
    Ok(())
}

fn read_chain(
    bus: block::BlockBus,
    fat_start_lba: u64,
    data_start_lba: u64,
    sectors_per_cluster: u64,
    start_cluster: u32,
    max_bytes: usize,
    exact_size: bool,
) -> Option<Vec<u8>> {
    if start_cluster < 2 || sectors_per_cluster == 0 {
        return None;
    }

    let cluster_bytes = (sectors_per_cluster as usize) * 512;
    let init_cap = if exact_size {
        max_bytes
    } else {
        cluster_bytes.max(4096).min(max_bytes)
    };
    let mut out = Vec::with_capacity(init_cap);

    // Coalesce contiguous clusters up to 128 sectors (64 KiB) per DMA burst, capped to file need,
    // with automatic 8-sector fallback if a storage controller rejects large transfers.
    let burst_clusters = (MAX_READ_BURST_SECTORS / sectors_per_cluster).max(1) as usize;
    let needed_clusters = max_bytes.div_ceil(cluster_bytes).max(1);
    let max_run_clusters = burst_clusters.min(needed_clusters);
    let mut run_buf = vec![0u8; max_run_clusters * cluster_bytes];

    // Cache the active 512-byte FAT sector across consecutive cluster lookups (128x fewer FAT reads).
    let mut cached_fat_sec: u64 = u64::MAX;
    let mut fat_sec = [0u8; 512];
    let mut next_cluster_cached = |cluster_idx: u32| -> Option<u32> {
        let fat_offset = (cluster_idx as u64) * 4;
        let sec_lba = fat_start_lba + (fat_offset / 512);
        let ent_offset = (fat_offset % 512) as usize;
        if sec_lba != cached_fat_sec {
            block::read_bus_sectors(bus, sec_lba, 1, &mut fat_sec).ok()?;
            cached_fat_sec = sec_lba;
        }
        let val = u32::from_le_bytes([
            fat_sec[ent_offset],
            fat_sec[ent_offset + 1],
            fat_sec[ent_offset + 2],
            fat_sec[ent_offset + 3],
        ]) & 0x0FFF_FFFF;
        if (2..0x0FFF_FFF8).contains(&val) {
            Some(val)
        } else {
            None
        }
    };

    let mut cluster = Some(start_cluster);
    let mut hops = 0usize;
    let mut last_wdt_hops = 0usize;

    while let Some(c) = cluster {
        if out.len() >= max_bytes || hops >= MAX_CLUSTER_HOPS {
            break;
        }

        let mut run_len = 1usize;
        let mut cur = c;
        hops += 1;
        let mut next_after = None;
        let mut fetched_next = false;

        while run_len < max_run_clusters
            && out.len().saturating_add(run_len * cluster_bytes) < max_bytes
            && hops < MAX_CLUSTER_HOPS
        {
            let nxt = next_cluster_cached(cur);
            if nxt == Some(cur + 1) {
                cur += 1;
                run_len += 1;
                hops += 1;
            } else {
                next_after = nxt;
                fetched_next = true;
                break;
            }
        }

        let lba = cluster_to_lba(data_start_lba, sectors_per_cluster, c);
        let run_sectors = (run_len as u64) * sectors_per_cluster;
        let run_bytes = run_len * cluster_bytes;
        read_sectors_burst(bus, lba, run_sectors as u16, &mut run_buf[..run_bytes]).ok()?;

        let need = (max_bytes - out.len()).min(run_bytes);
        out.extend_from_slice(&run_buf[..need]);

        if hops.saturating_sub(last_wdt_hops) >= 64 {
            crate::task::wdt_kick();
            last_wdt_hops = hops;
        }
        if out.len() >= max_bytes {
            break;
        }
        cluster = if fetched_next {
            next_after
        } else {
            next_cluster_cached(cur)
        };
    }

    Some(out)
}

fn is_valid_83_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'-'
}

fn encode_short_name(name: &str) -> Option<([u8; 11], u8)> {
    if name.is_empty() || name.contains('/') || !name.is_ascii() {
        return None;
    }

    let (base, ext) = match name.split_once('.') {
        Some((b, e)) => {
            if e.is_empty() || e.contains('.') {
                return None;
            }
            (b, e)
        }
        None => (name, ""),
    };

    if base.is_empty() || base.len() > 8 || ext.len() > 3 {
        return None;
    }

    let mut base_lower = false;
    let mut base_upper = false;
    for b in base.bytes() {
        if !is_valid_83_char(b) {
            return None;
        }
        if b.is_ascii_lowercase() {
            base_lower = true;
        } else if b.is_ascii_uppercase() {
            base_upper = true;
        }
    }
    if base_lower && base_upper {
        return None;
    }

    let mut ext_lower = false;
    let mut ext_upper = false;
    for b in ext.bytes() {
        if !is_valid_83_char(b) {
            return None;
        }
        if b.is_ascii_lowercase() {
            ext_lower = true;
        } else if b.is_ascii_uppercase() {
            ext_upper = true;
        }
    }
    if ext_lower && ext_upper {
        return None;
    }

    let mut short = [b' '; 11];
    for (i, b) in base.bytes().enumerate() {
        short[i] = b.to_ascii_uppercase();
    }
    for (i, b) in ext.bytes().enumerate() {
        short[8 + i] = b.to_ascii_uppercase();
    }

    let nt_flags = (if base_lower { 0x08 } else { 0 }) | (if ext_lower { 0x10 } else { 0 });
    Some((short, nt_flags))
}

fn decode_lfn(slots: &[[u16; 13]; 20], mask: u32) -> Option<String> {
    if (mask & 1) == 0 {
        return None;
    }

    let mut name = String::new();
    for slot in 0..20 {
        if (mask & (1 << slot)) == 0 {
            break;
        }
        for &code in &slots[slot] {
            if code == 0x0000 || code == 0xFFFF {
                return if name.is_empty() { None } else { Some(name) };
            }
            if code <= 0x7F {
                name.push((code as u8) as char);
            } else if let Some(ch) = char::from_u32(code as u32) {
                name.push(ch);
            } else {
                name.push('?');
            }
        }
    }

    if name.is_empty() {
        None
    } else {
        Some(name)
    }
}

fn decode_short_name(ent: &[u8]) -> String {
    let nt_flags = ent[12];
    let lower_base = (nt_flags & 0x08) != 0;
    let lower_ext = (nt_flags & 0x10) != 0;

    let mut out = String::new();
    for &raw in &ent[0..8] {
        if raw == b' ' {
            break;
        }
        let b = if raw == 0x05 { 0xE5 } else { raw };
        let ch = b as char;
        if lower_base {
            out.push(ch.to_ascii_lowercase());
        } else {
            out.push(ch);
        }
    }

    let mut has_ext = false;
    for &raw in &ent[8..11] {
        if raw != b' ' {
            has_ext = true;
            break;
        }
    }

    if has_ext {
        out.push('.');
        for &raw in &ent[8..11] {
            if raw == b' ' {
                break;
            }
            let ch = raw as char;
            if lower_ext {
                out.push(ch.to_ascii_lowercase());
            } else {
                out.push(ch);
            }
        }
    }

    out
}

fn lfn_checksum(short: &[u8; 11]) -> u8 {
    let mut sum: u8 = 0;
    for &b in short {
        sum = sum.rotate_right(1).wrapping_add(b);
    }
    sum
}

fn generate_short_alias(name: &str, existing: &[[u8; 11]]) -> [u8; 11] {
    let trimmed = name.trim().trim_start_matches('.');
    let (raw_base, raw_ext) = match trimmed.rsplit_once('.') {
        Some((b, e)) if !b.is_empty() && !e.is_empty() => (b, e),
        _ => (trimmed, ""),
    };

    let mut base_chars = Vec::new();
    for b in raw_base.bytes() {
        if b.is_ascii_alphanumeric() || b == b'_' {
            base_chars.push(b.to_ascii_uppercase());
            if base_chars.len() >= 6 {
                break;
            }
        }
    }
    if base_chars.is_empty() {
        base_chars.extend_from_slice(b"WMOS");
    }

    let mut ext_chars = Vec::new();
    for b in raw_ext.bytes() {
        if b.is_ascii_alphanumeric() || b == b'_' {
            ext_chars.push(b.to_ascii_uppercase());
            if ext_chars.len() >= 3 {
                break;
            }
        }
    }

    for n in 1u32..=99 {
        let mut short = [b' '; 11];
        let suffix = if n < 10 {
            [b'~', b'0' + (n as u8), b' ']
        } else {
            [b'~', b'0' + ((n / 10) as u8), b'0' + ((n % 10) as u8)]
        };
        let suf_len = if n < 10 { 2usize } else { 3usize };
        let base_take = base_chars.len().min(8 - suf_len);
        for i in 0..base_take {
            short[i] = base_chars[i];
        }
        for i in 0..suf_len {
            short[base_take + i] = suffix[i];
        }
        for (i, &c) in ext_chars.iter().enumerate() {
            short[8 + i] = c;
        }
        if !existing.iter().any(|e| e == &short) {
            return short;
        }
    }

    let mut fallback = [b' '; 11];
    fallback[0..6].copy_from_slice(b"WMOS~9");
    for (i, &c) in ext_chars.iter().enumerate() {
        fallback[8 + i] = c;
    }
    fallback
}

fn build_lfn_entries(name: &str, short: &[u8; 11]) -> Vec<[u8; 32]> {
    const OFFSETS: [usize; 13] = [1, 3, 5, 7, 9, 14, 16, 18, 20, 22, 24, 28, 30];
    let mut u16s: Vec<u16> = name.encode_utf16().collect();
    if u16s.len() > 240 {
        u16s.truncate(240);
    }
    let count = u16s.len().div_ceil(13).max(1);
    let csum = lfn_checksum(short);
    let mut out = Vec::with_capacity(count);

    for seq in (1..=count).rev() {
        let mut ent = [0u8; 32];
        ent[0] = (seq as u8) | if seq == count { 0x40 } else { 0 };
        ent[11] = 0x0F;
        ent[12] = 0x00;
        ent[13] = csum;
        ent[26] = 0x00;
        ent[27] = 0x00;

        let base = (seq - 1) * 13;
        for (j, &off) in OFFSETS.iter().enumerate() {
            let idx = base + j;
            let code: u16 = if idx < u16s.len() {
                u16s[idx]
            } else if idx == u16s.len() {
                0x0000
            } else {
                0xFFFF
            };
            ent[off..off + 2].copy_from_slice(&code.to_le_bytes());
        }
        out.push(ent);
    }

    out
}

#[allow(clippy::too_many_arguments)]
fn walk_dir(
    bus: block::BlockBus,
    mount_prefix: &str,
    fat_start_lba: u64,
    data_start_lba: u64,
    sectors_per_cluster: u64,
    root_cluster: u32,
    files: &mut Vec<FatFileRecord>,
    dirs: &mut Vec<String>,
    root_label: &mut Option<String>,
) {
    let mut stack: Vec<(u32, String, usize)> = Vec::new();
    stack.push((root_cluster, String::new(), 0));

    while let Some((cluster, prefix, depth)) = stack.pop() {
        if depth > MAX_DIR_DEPTH || files.len() >= MAX_FAT_FILES {
            continue;
        }
        crate::task::wdt_kick();

        let Some(dir_data) = read_chain(
            bus,
            fat_start_lba,
            data_start_lba,
            sectors_per_cluster,
            cluster,
            256 * 1024,
            false,
        ) else {
            continue;
        };

        let mut lfn_slots = [[0u16; 13]; 20];
        let mut lfn_mask: u32 = 0;
        let mut child_dirs: Vec<(u32, String, usize)> = Vec::new();

        for ent in dir_data.chunks_exact(32) {
            let first = ent[0];
            if first == 0x00 {
                break;
            }
            if first == 0xE5 {
                lfn_mask = 0;
                continue;
            }

            let attr = ent[11];
            if attr == 0x0F {
                if (first & 0x40) != 0 {
                    lfn_slots = [[0u16; 13]; 20];
                    lfn_mask = 0;
                }
                let seq = (first & 0x1F) as usize;
                if (1..=20).contains(&seq) {
                    let s = &mut lfn_slots[seq - 1];
                    for i in 0..5 {
                        s[i] = u16::from_le_bytes([ent[1 + i * 2], ent[2 + i * 2]]);
                    }
                    for i in 0..6 {
                        s[5 + i] = u16::from_le_bytes([ent[14 + i * 2], ent[15 + i * 2]]);
                    }
                    for i in 0..2 {
                        s[11 + i] = u16::from_le_bytes([ent[28 + i * 2], ent[29 + i * 2]]);
                    }
                    lfn_mask |= 1 << (seq - 1);
                }
                continue;
            }

            let lfn_name = decode_lfn(&lfn_slots, lfn_mask);
            lfn_mask = 0;

            if (attr & 0x08) != 0 {
                if depth == 0 && root_label.is_none() {
                    let lbl = decode_volume_label(&ent[0..11]);
                    if !lbl.is_empty() {
                        *root_label = Some(lbl);
                    }
                }
                continue;
            }

            let name = lfn_name.unwrap_or_else(|| decode_short_name(ent));
            if name.is_empty() || name == "." || name == ".." {
                continue;
            }

            let hi_cluster = u16::from_le_bytes([ent[20], ent[21]]) as u32;
            let lo_cluster = u16::from_le_bytes([ent[26], ent[27]]) as u32;
            let start_cluster = (hi_cluster << 16) | lo_cluster;
            let size = u32::from_le_bytes([ent[28], ent[29], ent[30], ent[31]]) as usize;

            let full_path = if prefix.is_empty() {
                format!("{}/{}", mount_prefix, name)
            } else {
                format!("{}/{}", prefix, name)
            };

            if (attr & 0x10) != 0 {
                if start_cluster >= 2 {
                    dirs.push(full_path.clone());
                    if depth < MAX_DIR_DEPTH {
                        child_dirs.push((start_cluster, full_path, depth + 1));
                    }
                }
            } else if files.len() < MAX_FAT_FILES {
                files.push(FatFileRecord {
                    path: full_path,
                    start_cluster,
                    size,
                });
            }
        }

        drop(dir_data);
        for child in child_dirs.into_iter().rev() {
            stack.push(child);
        }
    }
}

struct DirSlotMatch {
    sector_lba: u64,
    in_sec_off: usize,
    start_cluster: u32,
    is_dir: bool,
    lfn_slots: Vec<(u64, usize)>,
}

struct DirScan {
    matched: Option<DirSlotMatch>,
    existing_shorts: Vec<[u8; 11]>,
    all_slots: Vec<(u64, usize, bool)>, // (sector_lba, in_sec_off, is_free)
    last_cluster: u32,
}

fn scan_dir(vol: &Fat32Volume, dir_cluster: u32, name: &str) -> Result<DirScan, &'static str> {
    let cluster_bytes = (vol.sectors_per_cluster as usize) * 512;
    let mut cbuf = vec![0u8; cluster_bytes];

    let mut cluster = Some(dir_cluster);
    let mut last_cluster = dir_cluster;
    let mut matched: Option<DirSlotMatch> = None;
    let mut existing_shorts: Vec<[u8; 11]> = Vec::new();
    let mut all_slots: Vec<(u64, usize, bool)> = Vec::new();
    let mut hit_end = false;

    let mut lfn_slots = [[0u16; 13]; 20];
    let mut lfn_mask: u32 = 0;
    let mut pending_lfn: Vec<(u64, usize)> = Vec::new();

    for _ in 0..MAX_CLUSTER_HOPS {
        let Some(c) = cluster else {
            break;
        };
        last_cluster = c;
        let base_lba = cluster_to_lba(vol.data_start_lba, vol.sectors_per_cluster, c);
        block::read_bus_sectors(vol.bus, base_lba, vol.sectors_per_cluster as u16, &mut cbuf)?;

        for (idx, ent) in cbuf.chunks_exact(32).enumerate() {
            let byte_off = idx * 32;
            let sector_lba = base_lba + (byte_off / 512) as u64;
            let in_sec_off = byte_off % 512;

            if hit_end {
                all_slots.push((sector_lba, in_sec_off, true));
                continue;
            }

            let first = ent[0];
            if first == 0x00 {
                hit_end = true;
                lfn_mask = 0;
                pending_lfn.clear();
                all_slots.push((sector_lba, in_sec_off, true));
                continue;
            }
            if first == 0xE5 {
                lfn_mask = 0;
                pending_lfn.clear();
                all_slots.push((sector_lba, in_sec_off, true));
                continue;
            }

            all_slots.push((sector_lba, in_sec_off, false));
            let attr = ent[11];
            if attr == 0x0F {
                if (first & 0x40) != 0 {
                    lfn_slots = [[0u16; 13]; 20];
                    lfn_mask = 0;
                    pending_lfn.clear();
                }
                let seq = (first & 0x1F) as usize;
                if (1..=20).contains(&seq) {
                    let s = &mut lfn_slots[seq - 1];
                    for i in 0..5 {
                        s[i] = u16::from_le_bytes([ent[1 + i * 2], ent[2 + i * 2]]);
                    }
                    for i in 0..6 {
                        s[5 + i] = u16::from_le_bytes([ent[14 + i * 2], ent[15 + i * 2]]);
                    }
                    for i in 0..2 {
                        s[11 + i] = u16::from_le_bytes([ent[28 + i * 2], ent[29 + i * 2]]);
                    }
                    lfn_mask |= 1 << (seq - 1);
                    pending_lfn.push((sector_lba, in_sec_off));
                }
                continue;
            }

            let lfn_name = decode_lfn(&lfn_slots, lfn_mask);
            let cur_lfn_slots = core::mem::take(&mut pending_lfn);
            lfn_mask = 0;

            if (attr & 0x08) != 0 {
                continue;
            }

            let mut sname = [0u8; 11];
            sname.copy_from_slice(&ent[0..11]);
            existing_shorts.push(sname);

            let decoded_short = decode_short_name(ent);
            let is_match = decoded_short.eq_ignore_ascii_case(name)
                || lfn_name
                    .as_deref()
                    .map_or(false, |ln| ln.eq_ignore_ascii_case(name));

            if is_match && matched.is_none() {
                let hi = u16::from_le_bytes([ent[20], ent[21]]) as u32;
                let lo = u16::from_le_bytes([ent[26], ent[27]]) as u32;
                matched = Some(DirSlotMatch {
                    sector_lba,
                    in_sec_off,
                    start_cluster: (hi << 16) | lo,
                    is_dir: (attr & 0x10) != 0,
                    lfn_slots: cur_lfn_slots,
                });
            }
        }

        cluster = next_cluster(vol.bus, vol.fat_start_lba, c);
    }

    Ok(DirScan {
        matched,
        existing_shorts,
        all_slots,
        last_cluster,
    })
}

fn find_or_alloc_dir_slots(
    vol: &Fat32Volume,
    scan: &DirScan,
    needed: usize,
) -> Result<Vec<(u64, usize)>, &'static str> {
    let mut run_start = 0usize;
    let mut run_len = 0usize;
    for (i, &(_, _, is_free)) in scan.all_slots.iter().enumerate() {
        if is_free {
            if run_len == 0 {
                run_start = i;
            }
            run_len += 1;
            if run_len >= needed {
                return Ok(scan.all_slots[run_start..run_start + needed]
                    .iter()
                    .map(|&(sec, off, _)| (sec, off))
                    .collect());
            }
        } else {
            run_len = 0;
        }
    }

    let new_dir_cluster = alloc_chain(vol, 1)?;
    let cluster_bytes = (vol.sectors_per_cluster as usize) * 512;
    let slots_per_cluster = cluster_bytes / 32;
    if needed > slots_per_cluster {
        let _ = free_chain(vol, new_dir_cluster);
        return Err("Filename too long for directory cluster");
    }
    let zero_cluster = vec![0u8; cluster_bytes];
    let new_lba = cluster_to_lba(vol.data_start_lba, vol.sectors_per_cluster, new_dir_cluster);
    if let Err(e) = block::write_bus_sectors(vol.bus, new_lba, vol.sectors_per_cluster as u16, &zero_cluster) {
        let _ = free_chain(vol, new_dir_cluster);
        return Err(e);
    }
    // Per FAT32 spec, 0x00 terminates directory traversal across the entire cluster chain.
    // Convert trailing free (0x00) slots in existing clusters to 0xE5 (unused/deleted)
    // before linking the newly allocated directory cluster so entries in it stay visible.
    let mut del_ent = [0u8; 32];
    del_ent[0] = 0xE5;
    for &(sec, off, is_free) in scan.all_slots.iter().rev() {
        if !is_free {
            break;
        }
        write_dir_entry_slot(vol.bus, sec, off, &del_ent)?;
    }
    set_fat_entry(vol, scan.last_cluster, new_dir_cluster)?;

    let mut out = Vec::with_capacity(needed);
    for i in 0..needed {
        let byte_off = i * 32;
        out.push((new_lba + (byte_off / 512) as u64, byte_off % 512));
    }
    Ok(out)
}

fn write_dir_entry_slot(
    bus: block::BlockBus,
    sector_lba: u64,
    in_sec_off: usize,
    entry: &[u8; 32],
) -> Result<(), &'static str> {
    let mut sec = [0u8; 512];
    block::read_bus_sectors(bus, sector_lba, 1, &mut sec)?;
    sec[in_sec_off..in_sec_off + 32].copy_from_slice(entry);
    block::write_bus_sectors(bus, sector_lba, 1, &sec)
}

fn make_entry_bytes(short: &[u8; 11], attr: u8, nt_flags: u8, first_cluster: u32, size: u32) -> [u8; 32] {
    let mut ent = [0u8; 32];
    ent[0..11].copy_from_slice(short);
    ent[11] = attr;
    ent[12] = nt_flags;
    let hi = ((first_cluster >> 16) as u16).to_le_bytes();
    let lo = ((first_cluster & 0xFFFF) as u16).to_le_bytes();
    ent[20..22].copy_from_slice(&hi);
    ent[26..28].copy_from_slice(&lo);
    ent[28..32].copy_from_slice(&size.to_le_bytes());
    ent
}

fn ensure_child_dir(vol: &Fat32Volume, parent_cluster: u32, name: &str) -> Result<u32, &'static str> {
    if name.is_empty() || name == "." || name == ".." || name.contains('/') {
        return Err("Invalid FAT32 directory name");
    }
    let scan = scan_dir(vol, parent_cluster, name)?;
    if let Some(m) = scan.matched {
        if !m.is_dir {
            return Err("File exists at directory path");
        }
        return Ok(m.start_cluster);
    }

    let (short_name, nt_flags, lfn_entries) = match encode_short_name(name) {
        Some((s, nt)) => (s, nt, Vec::new()),
        None => {
            let alias = generate_short_alias(name, &scan.existing_shorts);
            let lfns = build_lfn_entries(name, &alias);
            (alias, 0, lfns)
        }
    };

    let new_cluster = alloc_chain(vol, 1)?;
    let cluster_bytes = (vol.sectors_per_cluster as usize) * 512;
    let mut cbuf = vec![0u8; cluster_bytes];

    // Standard FAT32 '.' and '..' entries
    let dot_short: [u8; 11] = *b".          ";
    let dotdot_short: [u8; 11] = *b"..         ";
    let parent_ref = if parent_cluster == vol.root_cluster {
        0
    } else {
        parent_cluster
    };
    cbuf[0..32].copy_from_slice(&make_entry_bytes(&dot_short, 0x10, 0, new_cluster, 0));
    cbuf[32..64].copy_from_slice(&make_entry_bytes(&dotdot_short, 0x10, 0, parent_ref, 0));

    let new_lba = cluster_to_lba(vol.data_start_lba, vol.sectors_per_cluster, new_cluster);
    if let Err(e) = block::write_bus_sectors(vol.bus, new_lba, vol.sectors_per_cluster as u16, &cbuf) {
        let _ = free_chain(vol, new_cluster);
        return Err(e);
    }

    let needed = lfn_entries.len() + 1;
    let slots = match find_or_alloc_dir_slots(vol, &scan, needed) {
        Ok(s) => s,
        Err(e) => {
            let _ = free_chain(vol, new_cluster);
            return Err(e);
        }
    };

    for (i, lfn_ent) in lfn_entries.iter().enumerate() {
        write_dir_entry_slot(vol.bus, slots[i].0, slots[i].1, lfn_ent)?;
    }
    let dir_ent = make_entry_bytes(&short_name, 0x10, nt_flags, new_cluster, 0);
    let last = slots[lfn_entries.len()];
    write_dir_entry_slot(vol.bus, last.0, last.1, &dir_ent)?;
    Ok(new_cluster)
}

fn resolve_existing_dir(vol: &Fat32Volume, segments: &[&str]) -> Result<u32, &'static str> {
    let mut cur = vol.root_cluster;
    for &seg in segments {
        let scan = scan_dir(vol, cur, seg)?;
        let m = scan.matched.ok_or("Directory not found on FAT32 disk")?;
        if !m.is_dir || m.start_cluster < 2 {
            return Err("Path component is not a directory");
        }
        cur = m.start_cluster;
    }
    Ok(cur)
}

fn refresh_index(vol: &mut Fat32Volume) {
    vol.files.clear();
    vol.dirs.clear();
    let mut root_label: Option<String> = None;
    walk_dir(
        vol.bus,
        vol.mount_prefix,
        vol.fat_start_lba,
        vol.data_start_lba,
        vol.sectors_per_cluster,
        vol.root_cluster,
        &mut vol.files,
        &mut vol.dirs,
        &mut root_label,
    );
    if let Some(lbl) = root_label {
        vol.volume_label = lbl;
    }
    vol.files.sort_by(|a, b| a.path.cmp(&b.path));
    vol.dirs.sort();
    vol.rebuild_index();
}

/// Scans the active primary disk for a GPT EFI/FAT32 partition and indexes all files.
pub fn scan_disk() -> Option<Fat32Volume> {
    let bus = block::active_disk()?.bus;
    scan_bus(bus)
}

/// Scans a specific storage bus (`ahci`, `nvme`, `virtio-blk`, or `usb`) for a FAT32 partition.
pub fn scan_bus(bus: block::BlockBus) -> Option<Fat32Volume> {
    scan_bus_with_prefix(bus, "disk")
}

/// Mounts a FAT32 volume on `bus` under a custom VFS mount prefix (e.g. `"disk"`, `"usb"`, `"opt/gcc"`).
pub fn mount_volume_with_prefix(
    bus: block::BlockBus,
    mount_prefix: &'static str,
) -> Option<Fat32Volume> {
    scan_bus_with_prefix(bus, mount_prefix)
}

/// Scans a specific storage bus for a GPT/MBR/superfloppy FAT32 partition mounted under `mount_prefix`.
pub fn scan_bus_with_prefix(
    bus: block::BlockBus,
    mount_prefix: &'static str,
) -> Option<Fat32Volume> {
    let part_lba = find_fat32_partition_lba(bus)?;
    let mut bpb = [0u8; 512];
    block::read_bus_sectors(bus, part_lba, 1, &mut bpb).ok()?;

    let bytes_per_sector = u16::from_le_bytes([bpb[11], bpb[12]]) as u64;
    let sectors_per_cluster = bpb[13] as u64;
    let reserved_sectors = u16::from_le_bytes([bpb[14], bpb[15]]) as u64;
    let num_fats = bpb[16] as u64;
    let total_sectors_16 = u16::from_le_bytes([bpb[19], bpb[20]]) as u64;
    let total_sectors_32 = u32::from_le_bytes([bpb[32], bpb[33], bpb[34], bpb[35]]) as u64;
    let sectors_per_fat = u32::from_le_bytes([bpb[36], bpb[37], bpb[38], bpb[39]]) as u64;
    let root_cluster = u32::from_le_bytes([bpb[44], bpb[45], bpb[46], bpb[47]]);
    let bpb_label = decode_volume_label(&bpb[71..82]);

    if bytes_per_sector != 512
        || sectors_per_cluster == 0
        || num_fats == 0
        || sectors_per_fat == 0
        || root_cluster < 2
    {
        return None;
    }

    let fat_start_lba = part_lba + reserved_sectors;
    let data_start_lba = fat_start_lba + num_fats * sectors_per_fat;

    let total_sectors = if total_sectors_32 != 0 {
        total_sectors_32
    } else {
        total_sectors_16
    };
    let data_offset = data_start_lba.saturating_sub(part_lba);
    let by_bpb = total_sectors.saturating_sub(data_offset) / sectors_per_cluster;
    let by_fat = ((sectors_per_fat * 512) / 4).saturating_sub(2);
    let total_clusters = by_bpb.min(by_fat).min(u32::MAX as u64) as u32;

    if total_clusters < 1 {
        return None;
    }

    let mut vol = Fat32Volume {
        bus,
        mount_prefix,
        volume_label: bpb_label,
        sectors_per_cluster,
        fat_start_lba,
        data_start_lba,
        num_fats,
        sectors_per_fat,
        root_cluster,
        total_clusters,
        files: Vec::new(),
        dirs: Vec::new(),
        file_index: Vec::new(),
        dir_index: Vec::new(),
    };
    refresh_index(&mut vol);

    Some(vol)
}

/// Reads a FAT32 file cluster chain from raw volume parameters on a specific block bus.
pub fn read_file_region_on(
    bus: block::BlockBus,
    fat_start_lba: u64,
    data_start_lba: u64,
    sectors_per_cluster: u64,
    start_cluster: u32,
    size: usize,
) -> Option<Vec<u8>> {
    if size == 0 {
        return Some(Vec::new());
    }
    let limit = size.min(MAX_READ_BYTES);
    read_chain(
        bus,
        fat_start_lba,
        data_start_lba,
        sectors_per_cluster,
        start_cluster,
        limit,
        true,
    )
}

/// Walks a FAT32 cluster chain and returns coalesced `(lba_start, sector_count)` extents
/// covering at least `size` bytes without reading file payloads into memory.
pub fn cluster_chain_extents(
    bus: block::BlockBus,
    fat_start_lba: u64,
    data_start_lba: u64,
    sectors_per_cluster: u64,
    start_cluster: u32,
    size: u64,
) -> Option<Vec<(u64, u64)>> {
    if size == 0 {
        return Some(Vec::new());
    }
    if start_cluster < 2 || sectors_per_cluster == 0 {
        return None;
    }

    let cluster_bytes = sectors_per_cluster.checked_mul(512)?;
    let needed_clusters = size.div_ceil(cluster_bytes);
    let max_hops = needed_clusters.min(1_048_576) as usize;

    let mut cached_fat_sec: u64 = u64::MAX;
    let mut fat_sec = [0u8; 512];
    let mut next_cluster_cached = |cluster_idx: u32| -> Option<u32> {
        let fat_offset = (cluster_idx as u64) * 4;
        let sec_lba = fat_start_lba + (fat_offset / 512);
        let ent_offset = (fat_offset % 512) as usize;
        if sec_lba != cached_fat_sec {
            block::read_bus_sectors(bus, sec_lba, 1, &mut fat_sec).ok()?;
            cached_fat_sec = sec_lba;
        }
        let val = u32::from_le_bytes([
            fat_sec[ent_offset],
            fat_sec[ent_offset + 1],
            fat_sec[ent_offset + 2],
            fat_sec[ent_offset + 3],
        ]) & 0x0FFF_FFFF;
        if (2..0x0FFF_FFF8).contains(&val) {
            Some(val)
        } else {
            None
        }
    };

    let mut extents: Vec<(u64, u64)> = Vec::new();
    let mut covered_sectors: u64 = 0;
    let mut cur = Some(start_cluster);
    let mut hops = 0usize;

    while let Some(c) = cur {
        if covered_sectors.saturating_mul(512) >= size || hops >= max_hops {
            break;
        }
        let lba = cluster_to_lba(data_start_lba, sectors_per_cluster, c);
        if let Some(last) = extents.last_mut() {
            if last.0.saturating_add(last.1) == lba {
                last.1 = last.1.saturating_add(sectors_per_cluster);
            } else {
                extents.push((lba, sectors_per_cluster));
            }
        } else {
            extents.push((lba, sectors_per_cluster));
        }
        covered_sectors = covered_sectors.saturating_add(sectors_per_cluster);
        hops += 1;
        cur = next_cluster_cached(c);
    }

    if extents.is_empty() || covered_sectors.saturating_mul(512) < size {
        return None;
    }
    Some(extents)
}

/// Reads the contents of an indexed FAT32 file from disk via block DMA.
pub fn read_file(vol: &Fat32Volume, rec: &FatFileRecord) -> Option<Vec<u8>> {
    read_file_region_on(
        vol.bus,
        vol.fat_start_lba,
        vol.data_start_lba,
        vol.sectors_per_cluster,
        rec.start_cluster,
        rec.size,
    )
}

/// Creates a nested directory (and missing parent directories up to `MAX_DIR_DEPTH`) on FAT32 with automatic VFAT LFN.
pub fn mkdir_path(vol: &mut Fat32Volume, rel_path: &str) -> Result<(), &'static str> {
    let parts: Vec<&str> = rel_path
        .trim_matches('/')
        .split('/')
        .filter(|s| !s.is_empty())
        .collect();
    if parts.is_empty() || parts.len() > MAX_DIR_DEPTH {
        return Err("Invalid FAT32 directory depth (1..=16)");
    }
    let mut cur = vol.root_cluster;
    for seg in parts {
        cur = ensure_child_dir(vol, cur, seg)?;
    }
    refresh_index(vol);
    Ok(())
}

/// Creates or overwrites a file at any nested `/disk/<dir>/<name>` path with automatic 8.3 or VFAT LFN entries.
pub fn write_path(vol: &mut Fat32Volume, rel_path: &str, data: &[u8]) -> Result<usize, &'static str> {
    if data.len() > MAX_READ_BYTES {
        return Err("File exceeds maximum write size");
    }
    let parts: Vec<&str> = rel_path
        .trim_matches('/')
        .split('/')
        .filter(|s| !s.is_empty())
        .collect();
    if parts.is_empty() || parts.len() > MAX_DIR_DEPTH + 1 {
        return Err("Invalid FAT32 file path");
    }
    let (leaf, parents) = parts.split_last().ok_or("Invalid FAT32 filename")?;
    if leaf.is_empty() || *leaf == "." || *leaf == ".." {
        return Err("Invalid FAT32 filename");
    }

    let mut dir_cluster = vol.root_cluster;
    for &pseg in parents {
        dir_cluster = ensure_child_dir(vol, dir_cluster, pseg)?;
    }

    let scan = scan_dir(vol, dir_cluster, leaf)?;
    if let Some(ref m) = scan.matched {
        if m.is_dir {
            return Err("Cannot overwrite directory");
        }
    }

    let cluster_bytes = (vol.sectors_per_cluster as usize) * 512;
    let first_cluster = if !data.is_empty() {
        let clusters_needed = data.len().div_ceil(cluster_bytes);
        let chain = alloc_chain_vec(vol, clusters_needed)?;
        let head = chain[0];

        // Coalesce contiguous clusters up to 64 sectors (32 KiB) per bus write to cut DMA flush overhead.
        let max_run_clusters = (64u64 / vol.sectors_per_cluster).max(1) as usize;
        let mut run_buf = vec![0u8; max_run_clusters * cluster_bytes];
        let mut ci = 0usize;
        let mut offset = 0usize;

        while ci < chain.len() {
            let start_c = chain[ci];
            let mut run_len = 1usize;
            while ci + run_len < chain.len()
                && run_len < max_run_clusters
                && chain[ci + run_len] == start_c + (run_len as u32)
            {
                run_len += 1;
            }
            let run_bytes = run_len * cluster_bytes;
            let take = (data.len() - offset).min(run_bytes);
            run_buf[..take].copy_from_slice(&data[offset..offset + take]);
            if take < run_bytes {
                run_buf[take..run_bytes].fill(0);
            }

            let lba = cluster_to_lba(vol.data_start_lba, vol.sectors_per_cluster, start_c);
            let run_sectors = (run_len as u64) * vol.sectors_per_cluster;
            if let Err(e) =
                block::write_bus_sectors(vol.bus, lba, run_sectors as u16, &run_buf[..run_bytes])
            {
                let _ = free_chain(vol, head);
                return Err(e);
            }

            crate::task::wdt_kick();
            ci += run_len;
            offset = offset.saturating_add(take);
        }
        head
    } else {
        0
    };

    if let Some(m) = scan.matched {
        let mut sec = [0u8; 512];
        block::read_bus_sectors(vol.bus, m.sector_lba, 1, &mut sec)?;
        let ent = &mut sec[m.in_sec_off..m.in_sec_off + 32];
        let hi = ((first_cluster >> 16) as u16).to_le_bytes();
        let lo = ((first_cluster & 0xFFFF) as u16).to_le_bytes();
        let sz = (data.len() as u32).to_le_bytes();
        ent[20..22].copy_from_slice(&hi);
        ent[26..28].copy_from_slice(&lo);
        ent[28..32].copy_from_slice(&sz);
        if let Err(e) = block::write_bus_sectors(vol.bus, m.sector_lba, 1, &sec) {
            if first_cluster >= 2 {
                let _ = free_chain(vol, first_cluster);
            }
            return Err(e);
        }
        if m.start_cluster >= 2 {
            let _ = free_chain(vol, m.start_cluster);
        }
    } else {
        let (short_name, nt_flags, lfn_entries) = match encode_short_name(leaf) {
            Some((s, nt)) => (s, nt, Vec::new()),
            None => {
                let alias = generate_short_alias(leaf, &scan.existing_shorts);
                let lfns = build_lfn_entries(leaf, &alias);
                (alias, 0, lfns)
            }
        };
        let slots = match find_or_alloc_dir_slots(vol, &scan, lfn_entries.len() + 1) {
            Ok(s) => s,
            Err(e) => {
                if first_cluster >= 2 {
                    let _ = free_chain(vol, first_cluster);
                }
                return Err(e);
            }
        };
        for (i, lfn_ent) in lfn_entries.iter().enumerate() {
            if let Err(e) = write_dir_entry_slot(vol.bus, slots[i].0, slots[i].1, lfn_ent) {
                if first_cluster >= 2 {
                    let _ = free_chain(vol, first_cluster);
                }
                return Err(e);
            }
        }
        let ent = make_entry_bytes(&short_name, 0x20, nt_flags, first_cluster, data.len() as u32);
        let target = slots[lfn_entries.len()];
        if let Err(e) = write_dir_entry_slot(vol.bus, target.0, target.1, &ent) {
            if first_cluster >= 2 {
                let _ = free_chain(vol, first_cluster);
            }
            return Err(e);
        }
    }

    refresh_index(vol);
    Ok(data.len())
}

/// Deletes a file at any nested `/disk/<dir>/<name>` path, cleaning up any VFAT LFN entries and cluster chain.
pub fn delete_path(vol: &mut Fat32Volume, rel_path: &str) -> Result<(), &'static str> {
    let parts: Vec<&str> = rel_path
        .trim_matches('/')
        .split('/')
        .filter(|s| !s.is_empty())
        .collect();
    let (leaf, parents) = parts.split_last().ok_or("Invalid FAT32 path")?;
    let dir_cluster = resolve_existing_dir(vol, parents)?;

    let scan = scan_dir(vol, dir_cluster, leaf)?;
    let m = scan.matched.ok_or("File not found")?;
    if m.is_dir {
        return Err("Cannot remove directory");
    }

    for (lsec, loff) in &m.lfn_slots {
        let mut sec = [0u8; 512];
        block::read_bus_sectors(vol.bus, *lsec, 1, &mut sec)?;
        sec[*loff] = 0xE5;
        block::write_bus_sectors(vol.bus, *lsec, 1, &sec)?;
    }

    let mut sec = [0u8; 512];
    block::read_bus_sectors(vol.bus, m.sector_lba, 1, &mut sec)?;
    sec[m.in_sec_off] = 0xE5;
    block::write_bus_sectors(vol.bus, m.sector_lba, 1, &sec)?;

    if m.start_cluster >= 2 {
        free_chain(vol, m.start_cluster)?;
    }

    refresh_index(vol);
    Ok(())
}
