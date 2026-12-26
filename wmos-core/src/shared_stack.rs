//! Cross-architecture shared FAT32, HTTP/1.1, PNG, and WAV codecs for WMOS (`x86_64` + `aarch64`).
//!
//! 100% Rust Stable `#![no_std]` + `alloc`, pure integer arithmetic, zero `unsafe` code,
//! and strictly bounded loops/allocations across all untrusted media and wire parsers.

use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use core::fmt::Write as _;

// ---------------------------------------------------------------------------
// 1. Read-Only 512-Byte Block Trait & FAT32 Volume Parser
// ---------------------------------------------------------------------------

/// Minimal read-only 512-byte sector device trait for shared filesystems.
pub trait BlockRead512 {
    /// Reads one 512-byte logical block at `lba` into `out`, returning `true` on success.
    fn read_sector(&self, lba: u64, out: &mut [u8; 512]) -> bool;
}

const FAT32_SECTOR_SIZE: usize = 512;
const FAT32_DIR_ENTRY_SIZE: usize = 32;
const FAT32_ENTRIES_PER_SECTOR: usize = FAT32_SECTOR_SIZE / FAT32_DIR_ENTRY_SIZE;
const FAT32_ATTR_VOLUME_ID: u8 = 0x08;
const FAT32_ATTR_DIRECTORY: u8 = 0x10;
const FAT32_ATTR_LFN: u8 = 0x0F;
const FAT32_ENTRY_MASK: u32 = 0x0FFF_FFFF;
const FAT32_BAD_CLUSTER: u32 = 0x0FFF_FFF7;
const FAT32_EOC_MIN: u32 = 0x0FFF_FFF8;
const FAT32_MAX_LFN_ENTRIES: usize = 20;
const FAT32_MAX_CHAIN_CLUSTERS: usize = 65_536;
const FAT32_MAX_DIR_SECTORS: usize = 4_096;

/// Metadata for a resolved FAT32 directory entry (file or subdirectory).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CoreFat32Entry {
    pub name: String,
    pub short_name: String,
    pub first_cluster: u32,
    pub size: u32,
    pub attr: u8,
    pub is_dir: bool,
}

/// Validated read-only FAT32 volume backed by a [`BlockRead512`] sector reader.
pub struct CoreFat32Volume<'a, B: BlockRead512> {
    dev: &'a B,
    pub base_lba: u64,
    pub bytes_per_sector: u16,
    pub sectors_per_cluster: u8,
    pub reserved_sectors: u16,
    pub num_fats: u8,
    pub fat_size_32: u32,
    pub root_cluster: u32,
    pub total_sectors: u32,
    pub fat_start_lba: u64,
    pub data_start_lba: u64,
    pub cluster_count: u32,
}

impl<'a, B: BlockRead512> CoreFat32Volume<'a, B> {
    /// Mounts and validates a FAT32 BPB starting at `base_lba`.
    pub fn mount(dev: &'a B, base_lba: u64) -> Option<Self> {
        let mut bpb = [0u8; FAT32_SECTOR_SIZE];
        if !dev.read_sector(base_lba, &mut bpb) {
            return None;
        }
        if bpb[510] != 0x55 || bpb[511] != 0xAA {
            return None;
        }

        let bytes_per_sector = u16::from_le_bytes([bpb[11], bpb[12]]);
        let sectors_per_cluster = bpb[13];
        let reserved_sectors = u16::from_le_bytes([bpb[14], bpb[15]]);
        let num_fats = bpb[16];
        let root_entry_count = u16::from_le_bytes([bpb[17], bpb[18]]);
        let total_sectors_16 = u16::from_le_bytes([bpb[19], bpb[20]]);
        let fat_size_16 = u16::from_le_bytes([bpb[22], bpb[23]]);
        let total_sectors_32 = u32::from_le_bytes([bpb[32], bpb[33], bpb[34], bpb[35]]);
        let fat_size_32 = u32::from_le_bytes([bpb[36], bpb[37], bpb[38], bpb[39]]);
        let root_cluster = u32::from_le_bytes([bpb[44], bpb[45], bpb[46], bpb[47]]) & FAT32_ENTRY_MASK;

        if bytes_per_sector != 512
            || sectors_per_cluster == 0
            || !sectors_per_cluster.is_power_of_two()
            || reserved_sectors == 0
            || num_fats == 0
            || root_entry_count != 0
            || total_sectors_16 != 0
            || fat_size_16 != 0
            || fat_size_32 == 0
            || total_sectors_32 == 0
            || root_cluster < 2
        {
            return None;
        }

        let fat_sectors_total = (num_fats as u64).checked_mul(fat_size_32 as u64)?;
        let data_rel_start = (reserved_sectors as u64).checked_add(fat_sectors_total)?;
        if (total_sectors_32 as u64) <= data_rel_start {
            return None;
        }
        let data_sectors = (total_sectors_32 as u64).checked_sub(data_rel_start)?;
        let cluster_count_u64 = data_sectors / (sectors_per_cluster as u64);
        if cluster_count_u64 == 0 || cluster_count_u64 > (u32::MAX as u64 - 2) {
            return None;
        }
        let cluster_count = cluster_count_u64 as u32;
        if root_cluster >= cluster_count.checked_add(2)? {
            return None;
        }

        let fat_start_lba = base_lba.checked_add(reserved_sectors as u64)?;
        let data_start_lba = base_lba.checked_add(data_rel_start)?;

        Some(Self {
            dev,
            base_lba,
            bytes_per_sector,
            sectors_per_cluster,
            reserved_sectors,
            num_fats,
            fat_size_32,
            root_cluster,
            total_sectors: total_sectors_32,
            fat_start_lba,
            data_start_lba,
            cluster_count,
        })
    }

    /// Returns `true` when `cluster` addresses a valid data cluster on this volume.
    #[inline]
    pub fn is_valid_cluster(&self, cluster: u32) -> bool {
        cluster >= 2 && cluster < self.cluster_count.saturating_add(2)
    }

    /// Converts a valid FAT32 data cluster index (`>= 2`) to its starting absolute LBA.
    pub fn cluster_to_lba(&self, cluster: u32) -> Option<u64> {
        if !self.is_valid_cluster(cluster) {
            return None;
        }
        let rel_cluster = (cluster - 2) as u64;
        let rel_sector = rel_cluster.checked_mul(self.sectors_per_cluster as u64)?;
        self.data_start_lba.checked_add(rel_sector)
    }

    /// Reads the raw masked 28-bit FAT32 entry for `cluster`.
    pub fn read_fat_entry(&self, cluster: u32) -> Option<u32> {
        if !self.is_valid_cluster(cluster) {
            return None;
        }
        let byte_offset = (cluster as u64).checked_mul(4)?;
        let fat_sector = byte_offset / (FAT32_SECTOR_SIZE as u64);
        if fat_sector >= (self.fat_size_32 as u64) {
            return None;
        }
        let in_sector = (byte_offset % (FAT32_SECTOR_SIZE as u64)) as usize;
        if in_sector + 4 > FAT32_SECTOR_SIZE {
            return None;
        }
        let lba = self.fat_start_lba.checked_add(fat_sector)?;
        let mut sec = [0u8; FAT32_SECTOR_SIZE];
        if !self.dev.read_sector(lba, &mut sec) {
            return None;
        }
        let val = u32::from_le_bytes([
            sec[in_sector],
            sec[in_sector + 1],
            sec[in_sector + 2],
            sec[in_sector + 3],
        ]);
        Some(val & FAT32_ENTRY_MASK)
    }

    /// Follows a FAT32 cluster chain from `start_cluster`, guarding against cycles and overruns.
    pub fn follow_chain(&self, start_cluster: u32, max_clusters: usize) -> Option<Vec<u32>> {
        if !self.is_valid_cluster(start_cluster) || max_clusters == 0 {
            return None;
        }
        let limit = max_clusters.min(FAT32_MAX_CHAIN_CLUSTERS).min(self.cluster_count as usize);
        let mut chain = Vec::new();
        let mut cur = start_cluster;

        for _ in 0..limit {
            if !self.is_valid_cluster(cur) {
                return None;
            }
            if chain.contains(&cur) {
                return None;
            }
            chain.push(cur);

            let next = self.read_fat_entry(cur)?;
            if next >= FAT32_EOC_MIN {
                return Some(chain);
            }
            if next == 0 || next == 1 || next == FAT32_BAD_CLUSTER || !self.is_valid_cluster(next) {
                return None;
            }
            cur = next;
        }

        // Chain exceeded `limit` without terminating cleanly.
        None
    }

    /// Reads all bytes from the cluster chain starting at `start_cluster`, capped at `max_bytes`.
    pub fn read_chain(&self, start_cluster: u32, max_bytes: usize) -> Option<Vec<u8>> {
        if max_bytes == 0 {
            return Some(Vec::new());
        }
        let cluster_bytes = (self.sectors_per_cluster as usize).checked_mul(FAT32_SECTOR_SIZE)?;
        let needed_clusters = max_bytes.saturating_add(cluster_bytes - 1) / cluster_bytes;
        let chain = self.follow_chain(start_cluster, needed_clusters.max(1))?;

        let mut out = Vec::with_capacity(max_bytes.min(chain.len().saturating_mul(cluster_bytes)));
        let mut sec = [0u8; FAT32_SECTOR_SIZE];

        for cluster in chain {
            let base_lba = self.cluster_to_lba(cluster)?;
            for s in 0..(self.sectors_per_cluster as u64) {
                if out.len() >= max_bytes {
                    return Some(out);
                }
                let lba = base_lba.checked_add(s)?;
                if !self.dev.read_sector(lba, &mut sec) {
                    return None;
                }
                let rem = max_bytes - out.len();
                let take = rem.min(FAT32_SECTOR_SIZE);
                out.extend_from_slice(&sec[..take]);
            }
        }
        Some(out)
    }

    /// Lists non-deleted entries inside the directory rooted at `dir_cluster`.
    pub fn list_dir_cluster(&self, dir_cluster: u32, max_entries: usize) -> Option<Vec<CoreFat32Entry>> {
        let cluster = if dir_cluster == 0 {
            self.root_cluster
        } else {
            dir_cluster
        };
        let chain = self.follow_chain(cluster, FAT32_MAX_CHAIN_CLUSTERS)?;
        let mut entries = Vec::new();
        let mut lfn_state = LfnAccumulator::new();
        let mut sec = [0u8; FAT32_SECTOR_SIZE];
        let mut sectors_read = 0usize;

        for cl in chain {
            let cl_lba = self.cluster_to_lba(cl)?;
            for s in 0..(self.sectors_per_cluster as u64) {
                if sectors_read >= FAT32_MAX_DIR_SECTORS || entries.len() >= max_entries {
                    return Some(entries);
                }
                sectors_read += 1;
                let lba = cl_lba.checked_add(s)?;
                if !self.dev.read_sector(lba, &mut sec) {
                    return None;
                }

                for i in 0..FAT32_ENTRIES_PER_SECTOR {
                    let off = i * FAT32_DIR_ENTRY_SIZE;
                    let rec = &sec[off..off + FAT32_DIR_ENTRY_SIZE];
                    let first = rec[0];
                    if first == 0x00 {
                        return Some(entries);
                    }
                    if first == 0xE5 {
                        lfn_state.reset();
                        continue;
                    }
                    let attr = rec[11];
                    if attr == FAT32_ATTR_LFN {
                        lfn_state.push_record(rec);
                        continue;
                    }
                    if (attr & FAT32_ATTR_VOLUME_ID) != 0 {
                        lfn_state.reset();
                        continue;
                    }

                    let mut raw_short = [0u8; 11];
                    raw_short.copy_from_slice(&rec[0..11]);
                    let short_name = decode_short_name(&raw_short, rec[12]);
                    let long_name = lfn_state.take_if_matches(&raw_short);
                    let display_name = long_name.unwrap_or_else(|| short_name.clone());

                    let hi = u16::from_le_bytes([rec[20], rec[21]]) as u32;
                    let lo = u16::from_le_bytes([rec[26], rec[27]]) as u32;
                    let first_cluster = ((hi << 16) | lo) & FAT32_ENTRY_MASK;
                    let size = u32::from_le_bytes([rec[28], rec[29], rec[30], rec[31]]);
                    let is_dir = (attr & FAT32_ATTR_DIRECTORY) != 0;

                    if display_name != "." && display_name != ".." {
                        entries.push(CoreFat32Entry {
                            name: display_name,
                            short_name,
                            first_cluster,
                            size,
                            attr,
                            is_dir,
                        });
                        if entries.len() >= max_entries {
                            return Some(entries);
                        }
                    }
                }
            }
        }

        Some(entries)
    }

    /// Resolves a `/`-separated path (supporting both 8.3 and UTF-16LE LFN names, ASCII CI).
    pub fn lookup(&self, path: &str) -> Option<CoreFat32Entry> {
        let mut cur_cluster = self.root_cluster;
        let mut last_entry: Option<CoreFat32Entry> = None;
        let mut saw_file = false;

        for seg in path.split('/') {
            if seg.is_empty() || seg == "." {
                continue;
            }
            if seg == ".." || saw_file {
                return None;
            }
            let dir_entries = self.list_dir_cluster(cur_cluster, 1_024)?;
            let found = dir_entries
                .into_iter()
                .find(|e| fat_name_eq(&e.name, seg) || fat_name_eq(&e.short_name, seg))?;

            if !found.is_dir {
                saw_file = true;
                last_entry = Some(found);
            } else {
                cur_cluster = if found.first_cluster == 0 {
                    self.root_cluster
                } else {
                    found.first_cluster
                };
                last_entry = Some(found);
            }
        }

        if last_entry.is_some() {
            return last_entry;
        }

        // Root directory lookup ("/" or "").
        Some(CoreFat32Entry {
            name: String::from("/"),
            short_name: String::from("/"),
            first_cluster: self.root_cluster,
            size: 0,
            attr: FAT32_ATTR_DIRECTORY,
            is_dir: true,
        })
    }

    /// Lists entries inside the directory addressed by `path`.
    pub fn list_dir(&self, path: &str, max_entries: usize) -> Option<Vec<CoreFat32Entry>> {
        let entry = self.lookup(path)?;
        if !entry.is_dir {
            return None;
        }
        self.list_dir_cluster(entry.first_cluster, max_entries)
    }

    /// Reads the regular file at `path` into a `Vec<u8>`, failing closed if larger than `max_bytes`.
    pub fn read_file(&self, path: &str, max_bytes: usize) -> Option<Vec<u8>> {
        let entry = self.lookup(path)?;
        if entry.is_dir {
            return None;
        }
        let file_size = entry.size as usize;
        if file_size > max_bytes {
            return None;
        }
        if file_size == 0 {
            return Some(Vec::new());
        }
        if !self.is_valid_cluster(entry.first_cluster) {
            return None;
        }
        let mut data = self.read_chain(entry.first_cluster, file_size)?;
        if data.len() < file_size {
            return None;
        }
        data.truncate(file_size);
        Some(data)
    }
}

struct LfnAccumulator {
    slots: [[u16; 13]; FAT32_MAX_LFN_ENTRIES],
    present: [bool; FAT32_MAX_LFN_ENTRIES],
    total_entries: usize,
    expected_ord: usize,
    expected_sum: u8,
    active: bool,
}

impl LfnAccumulator {
    const fn new() -> Self {
        Self {
            slots: [[0u16; 13]; FAT32_MAX_LFN_ENTRIES],
            present: [false; FAT32_MAX_LFN_ENTRIES],
            total_entries: 0,
            expected_ord: 0,
            expected_sum: 0,
            active: false,
        }
    }

    fn reset(&mut self) {
        self.present = [false; FAT32_MAX_LFN_ENTRIES];
        self.total_entries = 0;
        self.expected_ord = 0;
        self.expected_sum = 0;
        self.active = false;
    }

    fn push_record(&mut self, rec: &[u8]) {
        if rec.len() < FAT32_DIR_ENTRY_SIZE || rec[12] != 0 || rec[26] != 0 || rec[27] != 0 {
            self.reset();
            return;
        }
        let ord_raw = rec[0];
        let is_last = (ord_raw & 0x40) != 0;
        let ord = (ord_raw & 0x1F) as usize;
        if ord == 0 || ord > FAT32_MAX_LFN_ENTRIES {
            self.reset();
            return;
        }
        let csum = rec[13];

        if is_last {
            self.reset();
            self.total_entries = ord;
            self.expected_ord = ord;
            self.expected_sum = csum;
            self.active = true;
        } else if !self.active || csum != self.expected_sum || ord != self.expected_ord.saturating_sub(1) {
            self.reset();
            return;
        } else {
            self.expected_ord = ord;
        }

        let slot = &mut self.slots[ord - 1];
        for i in 0..5 {
            slot[i] = u16::from_le_bytes([rec[1 + i * 2], rec[2 + i * 2]]);
        }
        for i in 0..6 {
            slot[5 + i] = u16::from_le_bytes([rec[14 + i * 2], rec[15 + i * 2]]);
        }
        for i in 0..2 {
            slot[11 + i] = u16::from_le_bytes([rec[28 + i * 2], rec[29 + i * 2]]);
        }
        self.present[ord - 1] = true;
    }

    fn take_if_matches(&mut self, raw_short: &[u8; 11]) -> Option<String> {
        let valid = self.active
            && self.expected_ord == 1
            && self.total_entries > 0
            && self.expected_sum == lfn_checksum(raw_short)
            && (0..self.total_entries).all(|idx| self.present[idx]);

        if !valid {
            self.reset();
            return None;
        }

        let mut units = Vec::with_capacity(self.total_entries * 13);
        'outer: for idx in 0..self.total_entries {
            for &u in &self.slots[idx] {
                if u == 0x0000 {
                    break 'outer;
                }
                units.push(u);
            }
        }
        self.reset();
        let decoded = decode_utf16le_units(&units);
        if decoded.is_empty() {
            None
        } else {
            Some(decoded)
        }
    }
}

fn lfn_checksum(short_name: &[u8; 11]) -> u8 {
    let mut sum: u8 = 0;
    for &b in short_name {
        sum = ((sum & 1) << 7).wrapping_add(sum >> 1).wrapping_add(b);
    }
    sum
}

fn decode_utf16le_units(units: &[u16]) -> String {
    let mut out = String::new();
    let mut i = 0usize;
    while i < units.len() {
        let u = units[i];
        i += 1;
        if (0xD800..=0xDBFF).contains(&u) {
            if i < units.len() && (0xDC00..=0xDFFF).contains(&units[i]) {
                let hi = (u - 0xD800) as u32;
                let lo = (units[i] - 0xDC00) as u32;
                i += 1;
                let cp = 0x1_0000 + ((hi << 10) | lo);
                if let Some(ch) = char::from_u32(cp) {
                    out.push(ch);
                } else {
                    out.push('\u{FFFD}');
                }
            } else {
                out.push('\u{FFFD}');
            }
        } else if (0xDC00..=0xDFFF).contains(&u) {
            out.push('\u{FFFD}');
        } else if let Some(ch) = char::from_u32(u as u32) {
            out.push(ch);
        } else {
            out.push('\u{FFFD}');
        }
    }
    out
}

fn decode_short_name(raw: &[u8; 11], nt_res: u8) -> String {
    let base_end = raw[..8]
        .iter()
        .rposition(|&b| b != b' ')
        .map(|p| p + 1)
        .unwrap_or(0);
    let ext_end = raw[8..11]
        .iter()
        .rposition(|&b| b != b' ')
        .map(|p| p + 1)
        .unwrap_or(0);

    let lower_base = (nt_res & 0x08) != 0;
    let lower_ext = (nt_res & 0x10) != 0;
    let mut out = String::with_capacity(base_end + ext_end + 1);

    for (idx, &b) in raw[..base_end].iter().enumerate() {
        let mut ch = b;
        if idx == 0 && ch == 0x05 {
            ch = 0xE5;
        }
        if lower_base && ch.is_ascii_uppercase() {
            ch += 32;
        }
        out.push(ch as char);
    }
    if ext_end > 0 {
        out.push('.');
        for &b in &raw[8..8 + ext_end] {
            let mut ch = b;
            if lower_ext && ch.is_ascii_uppercase() {
                ch += 32;
            }
            out.push(ch as char);
        }
    }
    out
}

fn fat_name_eq(a: &str, b: &str) -> bool {
    let mut ia = a.chars();
    let mut ib = b.chars();
    loop {
        match (ia.next(), ib.next()) {
            (None, None) => return true,
            (Some(ca), Some(cb)) => {
                if ca.is_ascii() && cb.is_ascii() {
                    if !ca.eq_ignore_ascii_case(&cb) {
                        return false;
                    }
                } else if ca != cb {
                    return false;
                }
            }
            _ => return false,
        }
    }
}

// ---------------------------------------------------------------------------
// 2. HTTP/1.1 Request Builder, RFC 6265 Cookie Formatter & Chunked Decoder
// ---------------------------------------------------------------------------

const HTTP_MAX_CHUNKS: usize = 512;

/// Parsed HTTP/1.x status line and header block returned by [`CoreHttpCodec::parse_response_head`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CoreHttpResponseHead {
    pub status_code: u16,
    pub reason: String,
    pub content_type: String,
    pub content_length: Option<usize>,
    pub chunked: bool,
    pub set_cookies: Vec<String>,
    pub headers: Vec<(String, String)>,
    pub body_offset: usize,
}

impl CoreHttpResponseHead {
    /// Looks up the first header matching `name` (ASCII case-insensitive).
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
}

/// Shared `#![no_std]` HTTP/1.1 wire codec with RFC 6265 Cookie formatting and bounded chunk decoding.
pub struct CoreHttpCodec;

impl CoreHttpCodec {
    /// Formats `(name, value)` pairs into an RFC 6265 `Cookie` header value (`k1=v1; k2=v2`).
    pub fn format_cookie_header(cookies: &[(&str, &str)]) -> Option<String> {
        let mut out = String::new();
        for &(name, value) in cookies {
            let clean_name = sanitize_http_header(name.trim());
            if clean_name.is_empty() {
                continue;
            }
            let clean_val = sanitize_http_header(value.trim());
            if !out.is_empty() {
                out.push_str("; ");
            }
            out.push_str(&clean_name);
            out.push('=');
            out.push_str(&clean_val);
        }
        if out.is_empty() {
            None
        } else {
            Some(out)
        }
    }

    /// Builds an HTTP/1.1 `GET` request with `Host`, `User-Agent`, and optional `Cookie` header.
    pub fn build_get(host: &str, path: &str, user_agent: &str, cookies: &[(&str, &str)]) -> Vec<u8> {
        Self::build_request("GET", host, path, user_agent, None, &[], cookies)
    }

    /// Builds an HTTP/1.1 `POST` request with `Content-Type`, `Content-Length`, and optional `Cookie`.
    pub fn build_post(
        host: &str,
        path: &str,
        user_agent: &str,
        content_type: &str,
        body: &[u8],
        cookies: &[(&str, &str)],
    ) -> Vec<u8> {
        Self::build_request(
            "POST",
            host,
            path,
            user_agent,
            Some(content_type),
            body,
            cookies,
        )
    }

    fn build_request(
        method: &str,
        host: &str,
        path: &str,
        user_agent: &str,
        content_type: Option<&str>,
        body: &[u8],
        cookies: &[(&str, &str)],
    ) -> Vec<u8> {
        let clean_host = sanitize_http_header(host.trim());
        let eff_host = if clean_host.is_empty() {
            "localhost"
        } else {
            clean_host.as_str()
        };

        let clean_path = sanitize_http_header(path.trim());
        let mut eff_path = String::with_capacity(clean_path.len() + 1);
        if clean_path.is_empty() {
            eff_path.push('/');
        } else if clean_path.starts_with('/') {
            eff_path.push_str(&clean_path);
        } else {
            eff_path.push('/');
            eff_path.push_str(&clean_path);
        }

        let clean_ua = sanitize_http_header(user_agent.trim());
        let eff_ua = if clean_ua.is_empty() {
            "WMOS-Core/86.0"
        } else {
            clean_ua.as_str()
        };

        let mut head = String::with_capacity(192);
        let _ = write!(
            head,
            "{} {} HTTP/1.1\r\nHost: {}\r\nUser-Agent: {}\r\nAccept: text/html, text/plain;q=0.9, */*;q=0.8\r\nConnection: close\r\n",
            method, eff_path, eff_host, eff_ua
        );

        if let Some(cookie_val) = Self::format_cookie_header(cookies) {
            let _ = write!(head, "Cookie: {}\r\n", cookie_val);
        }
        if let Some(ct) = content_type {
            let clean_ct = sanitize_http_header(ct.trim());
            let eff_ct = if clean_ct.is_empty() {
                "application/octet-stream"
            } else {
                clean_ct.as_str()
            };
            let _ = write!(head, "Content-Type: {}\r\nContent-Length: {}\r\n", eff_ct, body.len());
        } else if !body.is_empty() {
            let _ = write!(head, "Content-Length: {}\r\n", body.len());
        }
        head.push_str("\r\n");

        let mut out = head.into_bytes();
        out.extend_from_slice(body);
        out
    }

    /// Parses an HTTP/1.x status line and headers (case-insensitive `Content-Length` / `Transfer-Encoding`).
    pub fn parse_response_head(raw: &[u8]) -> Option<CoreHttpResponseHead> {
        if raw.len() < 12 {
            return None;
        }
        let (hdr_end, sep_len) = if let Some(idx) = find_bytes(raw, b"\r\n\r\n") {
            (idx, 4usize)
        } else if let Some(idx) = find_bytes(raw, b"\n\n") {
            (idx, 2usize)
        } else {
            return None;
        };

        let hdr_text = core::str::from_utf8(&raw[..hdr_end]).ok()?;
        let mut lines = hdr_text.split('\n');
        let status_line = lines.next()?.trim_end_matches('\r').trim();
        if !status_line.starts_with("HTTP/") {
            return None;
        }

        let sp1 = status_line.find(' ')?;
        let after_ver = status_line[sp1 + 1..].trim_start();
        let (code_str, reason) = match after_ver.find(' ') {
            Some(sp2) => (&after_ver[..sp2], after_ver[sp2 + 1..].trim()),
            None => (after_ver, ""),
        };
        let status_code = parse_u16_decimal(code_str)?;
        if !(100..=599).contains(&status_code) {
            return None;
        }

        let mut content_type = String::new();
        let mut content_length: Option<usize> = None;
        let mut chunked = false;
        let mut set_cookies = Vec::new();
        let mut headers = Vec::new();

        for raw_line in lines {
            let line = raw_line.trim_end_matches('\r');
            let Some(colon) = line.find(':') else {
                continue;
            };
            let key = line[..colon].trim();
            let val = line[colon + 1..].trim();
            if key.is_empty() {
                continue;
            }
            if key.eq_ignore_ascii_case("content-type") {
                content_type = String::from(val);
            } else if key.eq_ignore_ascii_case("content-length") {
                content_length = parse_usize_decimal(val);
            } else if key.eq_ignore_ascii_case("transfer-encoding") {
                if contains_ascii_ci(val.as_bytes(), b"chunked") {
                    chunked = true;
                }
            } else if key.eq_ignore_ascii_case("set-cookie") {
                set_cookies.push(String::from(val));
            }
            headers.push((String::from(key), String::from(val)));
        }

        Some(CoreHttpResponseHead {
            status_code,
            reason: String::from(reason),
            content_type,
            content_length,
            chunked,
            set_cookies,
            headers,
            body_offset: hdr_end + sep_len,
        })
    }

    /// Decodes an HTTP/1.1 `Transfer-Encoding: chunked` body with strict size and loop bounds.
    pub fn decode_chunked_body(raw: &[u8], max_bytes: usize) -> Option<Vec<u8>> {
        let mut out = Vec::new();
        let mut pos = 0usize;

        for _ in 0..HTTP_MAX_CHUNKS {
            if pos >= raw.len() {
                return None;
            }
            let line_rel = find_bytes(&raw[pos..], b"\r\n")?;
            let size_line = core::str::from_utf8(&raw[pos..pos + line_rel]).ok()?;
            let chunk_len = parse_hex_chunk_size(size_line)?;
            pos += line_rel + 2;

            if chunk_len == 0 {
                return Some(out);
            }
            let end = pos.checked_add(chunk_len)?;
            if end.checked_add(2)? > raw.len() {
                return None;
            }
            if out.len().checked_add(chunk_len)? > max_bytes {
                return None;
            }
            out.extend_from_slice(&raw[pos..end]);
            if &raw[end..end + 2] != b"\r\n" {
                return None;
            }
            pos = end + 2;
        }

        None
    }

    /// Parses a full HTTP/1.x response into `(head, body_bytes)`, bounded by `max_body_bytes`.
    pub fn parse_response(raw: &[u8], max_body_bytes: usize) -> Option<(CoreHttpResponseHead, Vec<u8>)> {
        let head = Self::parse_response_head(raw)?;
        let raw_body = &raw[head.body_offset..];
        let body = if head.chunked {
            Self::decode_chunked_body(raw_body, max_body_bytes)?
        } else if let Some(cl) = head.content_length {
            if cl > max_body_bytes || cl > raw_body.len() {
                return None;
            }
            raw_body[..cl].to_vec()
        } else {
            let take = raw_body.len().min(max_body_bytes);
            raw_body[..take].to_vec()
        };
        Some((head, body))
    }
}

fn sanitize_http_header(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        if ch != '\r' && ch != '\n' && ch != '\0' {
            out.push(ch);
        }
    }
    out
}

fn find_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || needle.len() > haystack.len() {
        return None;
    }
    let last = haystack.len() - needle.len();
    for i in 0..=last {
        if &haystack[i..i + needle.len()] == needle {
            return Some(i);
        }
    }
    None
}

fn contains_ascii_ci(haystack: &[u8], needle_lower: &[u8]) -> bool {
    if needle_lower.is_empty() || needle_lower.len() > haystack.len() {
        return false;
    }
    let last = haystack.len() - needle_lower.len();
    for i in 0..=last {
        let mut matched = true;
        for j in 0..needle_lower.len() {
            if haystack[i + j].to_ascii_lowercase() != needle_lower[j] {
                matched = false;
                break;
            }
        }
        if matched {
            return true;
        }
    }
    false
}

fn parse_u16_decimal(s: &str) -> Option<u16> {
    let t = s.trim();
    if t.is_empty() || t.len() > 5 {
        return None;
    }
    let mut val: u32 = 0;
    for b in t.bytes() {
        if !b.is_ascii_digit() {
            return None;
        }
        val = val * 10 + (b - b'0') as u32;
    }
    u16::try_from(val).ok()
}

fn parse_usize_decimal(s: &str) -> Option<usize> {
    let t = s.trim();
    if t.is_empty() {
        return None;
    }
    let mut val: usize = 0;
    for b in t.bytes() {
        if !b.is_ascii_digit() {
            return None;
        }
        val = val.checked_mul(10)?.checked_add((b - b'0') as usize)?;
    }
    Some(val)
}

fn parse_hex_chunk_size(s: &str) -> Option<usize> {
    let t = s.split(';').next()?.trim();
    if t.is_empty() {
        return None;
    }
    let mut val: usize = 0;
    for b in t.bytes() {
        let digit = match b {
            b'0'..=b'9' => (b - b'0') as usize,
            b'a'..=b'f' => (b - b'a' + 10) as usize,
            b'A'..=b'F' => (b - b'A' + 10) as usize,
            _ => return None,
        };
        val = val.checked_mul(16)?.checked_add(digit)?;
    }
    Some(val)
}

// ---------------------------------------------------------------------------
// 3. Bounded PNG (IHDR + Stored Zlib IDAT + All 5 Filters) & PCM16 WAV Codec
// ---------------------------------------------------------------------------

const PNG_SIGNATURE: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
const PNG_MAX_CHUNKS: usize = 1_024;
const PNG_MAX_IDAT_OVERHEAD: usize = 16 * 1024;

/// Validated PNG `IHDR` header fields.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CorePngHeader {
    pub width: u32,
    pub height: u32,
    pub bit_depth: u8,
    pub color_type: u8,
    pub compression: u8,
    pub filter: u8,
    pub interlace: u8,
}

/// Validated canonical 16-bit PCM `RIFF`/`WAVE` metadata and data slice offset.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CoreWavHeader {
    pub audio_format: u16,
    pub channels: u16,
    pub sample_rate: u32,
    pub byte_rate: u32,
    pub block_align: u16,
    pub bits_per_sample: u16,
    pub data_offset: usize,
    pub data_size: usize,
}

/// Shared `#![no_std]` pure-integer PNG and PCM16 WAV media decoder.
pub struct CoreMediaCodec;

impl CoreMediaCodec {
    /// Computes IEEE 802.3 CRC-32 (used for PNG chunk integrity checks).
    pub fn crc32_ieee(data: &[u8]) -> u32 {
        let mut crc: u32 = 0xFFFF_FFFF;
        for &b in data {
            crc ^= b as u32;
            for _ in 0..8 {
                let mask = (crc & 1).wrapping_neg();
                crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
            }
        }
        !crc
    }

    /// Computes RFC 1950 Adler-32 checksum (used for zlib stream trailer verification).
    pub fn adler32(data: &[u8]) -> u32 {
        const MOD_ADLER: u32 = 65_521;
        let mut a: u32 = 1;
        let mut b: u32 = 0;
        for &byte in data {
            a = (a + byte as u32) % MOD_ADLER;
            b = (b + a) % MOD_ADLER;
        }
        (b << 16) | a
    }

    /// Validates the 8-byte PNG signature and parses the mandatory leading `IHDR` chunk.
    pub fn parse_png_header(data: &[u8]) -> Option<CorePngHeader> {
        if data.len() < 8 + 4 + 4 + 13 + 4 {
            return None;
        }
        if data[..8] != PNG_SIGNATURE {
            return None;
        }
        let chunk_len = u32::from_be_bytes([data[8], data[9], data[10], data[11]]) as usize;
        if chunk_len != 13 || &data[12..16] != b"IHDR" {
            return None;
        }
        let body = &data[16..29];
        let expected_crc = u32::from_be_bytes([data[29], data[30], data[31], data[32]]);
        if Self::crc32_ieee(&data[12..29]) != expected_crc {
            return None;
        }

        let width = u32::from_be_bytes([body[0], body[1], body[2], body[3]]);
        let height = u32::from_be_bytes([body[4], body[5], body[6], body[7]]);
        let bit_depth = body[8];
        let color_type = body[9];
        let compression = body[10];
        let filter = body[11];
        let interlace = body[12];

        if width == 0 || height == 0 || compression != 0 || filter != 0 || interlace > 1 {
            return None;
        }
        let valid_depth = match color_type {
            0 => matches!(bit_depth, 1 | 2 | 4 | 8 | 16),
            2 | 4 | 6 => matches!(bit_depth, 8 | 16),
            3 => matches!(bit_depth, 1 | 2 | 4 | 8),
            _ => false,
        };
        if !valid_depth {
            return None;
        }

        Some(CorePngHeader {
            width,
            height,
            bit_depth,
            color_type,
            compression,
            filter,
            interlace,
        })
    }

    /// Decodes a non-interlaced 8-bit PNG whose `IDAT` carries stored (uncompressed) zlib blocks
    /// into tightly packed RGB bytes (`width * height * 3`), applying all 5 PNG scanline filters
    /// (`None`, `Sub`, `Up`, `Average`, `Paeth`) with pure integer arithmetic.
    pub fn decode_png_rgb_stored(data: &[u8], max_pixels: usize) -> Option<(CorePngHeader, Vec<u8>)> {
        let hdr = Self::parse_png_header(data)?;
        if hdr.interlace != 0 || hdr.bit_depth != 8 {
            return None;
        }
        let bpp = match hdr.color_type {
            0 => 1usize, // Grayscale
            2 => 3usize, // RGB
            4 => 2usize, // Grayscale + Alpha
            6 => 4usize, // RGBA
            _ => return None,
        };

        let w = hdr.width as usize;
        let h = hdr.height as usize;
        let pixels = w.checked_mul(h)?;
        if pixels > max_pixels {
            return None;
        }
        let row_bytes = w.checked_mul(bpp)?;
        let expected_raw_len = h.checked_mul(row_bytes.checked_add(1)?)?;
        let max_idat_bytes = expected_raw_len.checked_add(PNG_MAX_IDAT_OVERHEAD)?;

        let mut idat = Vec::new();
        let mut saw_iend = false;
        let mut pos = 8usize;

        for _ in 0..PNG_MAX_CHUNKS {
            if pos.checked_add(12)? > data.len() {
                return None;
            }
            let len = u32::from_be_bytes([data[pos], data[pos + 1], data[pos + 2], data[pos + 3]]) as usize;
            let ctype = &data[pos + 4..pos + 8];
            let body_start = pos + 8;
            let body_end = body_start.checked_add(len)?;
            let crc_end = body_end.checked_add(4)?;
            if crc_end > data.len() {
                return None;
            }
            let stored_crc = u32::from_be_bytes([
                data[body_end],
                data[body_end + 1],
                data[body_end + 2],
                data[body_end + 3],
            ]);
            if Self::crc32_ieee(&data[pos + 4..body_end]) != stored_crc {
                return None;
            }

            if ctype == b"IDAT" {
                if idat.len().checked_add(len)? > max_idat_bytes {
                    return None;
                }
                idat.extend_from_slice(&data[body_start..body_end]);
            } else if ctype == b"IEND" {
                saw_iend = true;
                break;
            }
            pos = crc_end;
        }

        if !saw_iend || idat.is_empty() {
            return None;
        }

        let raw_scanlines = inflate_zlib_stored(&idat, expected_raw_len)?;
        if raw_scanlines.len() != expected_raw_len {
            return None;
        }

        let mut prev_row = vec![0u8; row_bytes];
        let mut cur_row = vec![0u8; row_bytes];
        let mut rgb = Vec::with_capacity(pixels.checked_mul(3)?);
        let stride = row_bytes + 1;

        for y in 0..h {
            let filter = raw_scanlines[y * stride];
            let src = &raw_scanlines[y * stride + 1..(y + 1) * stride];

            for x in 0..row_bytes {
                let left = if x >= bpp { cur_row[x - bpp] } else { 0 };
                let up = prev_row[x];
                let up_left = if x >= bpp { prev_row[x - bpp] } else { 0 };
                let recon = match filter {
                    0 => src[x],
                    1 => src[x].wrapping_add(left),
                    2 => src[x].wrapping_add(up),
                    3 => {
                        let avg = (((left as u16) + (up as u16)) / 2) as u8;
                        src[x].wrapping_add(avg)
                    }
                    4 => src[x].wrapping_add(paeth_predictor(left, up, up_left)),
                    _ => return None,
                };
                cur_row[x] = recon;
            }

            for px in 0..w {
                let base = px * bpp;
                match hdr.color_type {
                    0 => {
                        let g = cur_row[base];
                        rgb.push(g);
                        rgb.push(g);
                        rgb.push(g);
                    }
                    2 | 6 => {
                        rgb.push(cur_row[base]);
                        rgb.push(cur_row[base + 1]);
                        rgb.push(cur_row[base + 2]);
                    }
                    4 => {
                        let g = cur_row[base];
                        rgb.push(g);
                        rgb.push(g);
                        rgb.push(g);
                    }
                    _ => return None,
                }
            }

            core::mem::swap(&mut prev_row, &mut cur_row);
        }

        Some((hdr, rgb))
    }

    /// Parses and validates a 16-bit PCM `RIFF`/`WAVE` container header.
    pub fn parse_wav_pcm16(data: &[u8]) -> Option<CoreWavHeader> {
        if data.len() < 44 || &data[0..4] != b"RIFF" || &data[8..12] != b"WAVE" {
            return None;
        }
        let riff_size = u32::from_le_bytes([data[4], data[5], data[6], data[7]]) as usize;
        let container_end = riff_size.checked_add(8)?;
        if container_end > data.len() || container_end < 12 {
            return None;
        }

        let mut pos = 12usize;
        let mut fmt: Option<(u16, u16, u32, u32, u16, u16)> = None;
        let mut data_span: Option<(usize, usize)> = None;

        for _ in 0..128 {
            if pos >= container_end {
                break;
            }
            if pos.checked_add(8)? > container_end {
                return None;
            }
            let tag = &data[pos..pos + 4];
            let chunk_size = u32::from_le_bytes([
                data[pos + 4],
                data[pos + 5],
                data[pos + 6],
                data[pos + 7],
            ]) as usize;
            let body_start = pos + 8;
            let body_end = body_start.checked_add(chunk_size)?;
            if body_end > container_end {
                return None;
            }

            if tag == b"fmt " {
                if chunk_size < 16 {
                    return None;
                }
                let audio_format = u16::from_le_bytes([data[body_start], data[body_start + 1]]);
                let channels = u16::from_le_bytes([data[body_start + 2], data[body_start + 3]]);
                let sample_rate = u32::from_le_bytes([
                    data[body_start + 4],
                    data[body_start + 5],
                    data[body_start + 6],
                    data[body_start + 7],
                ]);
                let byte_rate = u32::from_le_bytes([
                    data[body_start + 8],
                    data[body_start + 9],
                    data[body_start + 10],
                    data[body_start + 11],
                ]);
                let block_align = u16::from_le_bytes([data[body_start + 12], data[body_start + 13]]);
                let bits_per_sample = u16::from_le_bytes([data[body_start + 14], data[body_start + 15]]);
                fmt = Some((
                    audio_format,
                    channels,
                    sample_rate,
                    byte_rate,
                    block_align,
                    bits_per_sample,
                ));
            } else if tag == b"data" && data_span.is_none() {
                data_span = Some((body_start, chunk_size));
            }

            let pad = chunk_size & 1;
            pos = body_end.checked_add(pad)?;
            if fmt.is_some() && data_span.is_some() {
                break;
            }
        }

        let (audio_format, channels, sample_rate, byte_rate, block_align, bits_per_sample) = fmt?;
        let (data_offset, data_size) = data_span?;

        if audio_format != 1 || channels == 0 || sample_rate == 0 || bits_per_sample != 16 {
            return None;
        }
        let expected_align = channels.checked_mul(2)?;
        if block_align != expected_align || (data_size % (block_align as usize)) != 0 {
            return None;
        }
        if byte_rate == 0 {
            return None;
        }

        Some(CoreWavHeader {
            audio_format,
            channels,
            sample_rate,
            byte_rate,
            block_align,
            bits_per_sample,
            data_offset,
            data_size,
        })
    }

    /// Parses a 16-bit PCM `RIFF`/`WAVE` buffer and extracts up to `max_samples` signed LE samples.
    pub fn extract_wav_pcm16_samples(
        data: &[u8],
        max_samples: usize,
    ) -> Option<(CoreWavHeader, Vec<i16>)> {
        let hdr = Self::parse_wav_pcm16(data)?;
        let total_samples = hdr.data_size / 2;
        let take = total_samples.min(max_samples);
        let mut out = Vec::with_capacity(take);
        for i in 0..take {
            let off = hdr.data_offset + i * 2;
            out.push(i16::from_le_bytes([data[off], data[off + 1]]));
        }
        Some((hdr, out))
    }
}

fn paeth_predictor(a: u8, b: u8, c: u8) -> u8 {
    let ai = a as i32;
    let bi = b as i32;
    let ci = c as i32;
    let p = ai + bi - ci;
    let pa = (p - ai).abs();
    let pb = (p - bi).abs();
    let pc = (p - ci).abs();
    if pa <= pb && pa <= pc {
        a
    } else if pb <= pc {
        b
    } else {
        c
    }
}

fn inflate_zlib_stored(stream: &[u8], max_out: usize) -> Option<Vec<u8>> {
    if stream.len() < 6 {
        return None;
    }
    let cmf = stream[0];
    let flg = stream[1];
    if (((cmf as u16) << 8) | (flg as u16)) % 31 != 0 {
        return None;
    }
    if (cmf & 0x0F) != 8 || (cmf >> 4) > 7 || (flg & 0x20) != 0 {
        return None;
    }

    let mut pos = 2usize;
    let payload_end = stream.len() - 4;
    let mut out = Vec::new();

    for _ in 0..4_096 {
        if pos >= payload_end {
            return None;
        }
        let header = stream[pos];
        pos += 1;
        let bfinal = (header & 0x01) != 0;
        let btype = (header >> 1) & 0x03;
        if btype != 0 {
            return None;
        }
        if pos.checked_add(4)? > payload_end {
            return None;
        }
        let len = u16::from_le_bytes([stream[pos], stream[pos + 1]]) as usize;
        let nlen = u16::from_le_bytes([stream[pos + 2], stream[pos + 3]]);
        if (len as u16) ^ nlen != 0xFFFF {
            return None;
        }
        pos += 4;
        let end = pos.checked_add(len)?;
        if end > payload_end || out.len().checked_add(len)? > max_out {
            return None;
        }
        out.extend_from_slice(&stream[pos..end]);
        pos = end;

        if bfinal {
            let expected_adler = u32::from_be_bytes([
                stream[payload_end],
                stream[payload_end + 1],
                stream[payload_end + 2],
                stream[payload_end + 3],
            ]);
            if pos != payload_end || CoreMediaCodec::adler32(&out) != expected_adler {
                return None;
            }
            return Some(out);
        }
    }

    None
}
