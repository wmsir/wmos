//! RFC 8484 DNS-over-HTTPS (DoH) wire codec, HTTP/1.1 & HTTP/2 `POST /dns-query` framing,
//! and bounded 32-entry TTL cache expiring entries against `pit::uptime_secs()` (`#![no_std]`).

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use crate::arch::pit;
use crate::arch::sync::{TicketSpinLock, LOCK_LEVEL_SUBSYSTEM};
use crate::net::http2;

/// RFC 1035 DNS resource record type: IPv4 address (`A = 1`).
#[allow(dead_code)]
pub const DNS_TYPE_A: u16 = 1;
/// RFC 1035 DNS resource record type: canonical name (`CNAME = 5`).
#[allow(dead_code)]
pub const DNS_TYPE_CNAME: u16 = 5;
/// RFC 1035 DNS resource record type: text strings (`TXT = 16`).
#[allow(dead_code)]
pub const DNS_TYPE_TXT: u16 = 16;
/// RFC 3596 DNS resource record type: IPv6 address (`AAAA = 28`).
#[allow(dead_code)]
pub const DNS_TYPE_AAAA: u16 = 28;
/// RFC 1035 DNS class: Internet (`IN = 1`).
#[allow(dead_code)]
pub const DNS_CLASS_IN: u16 = 1;

/// RFC 8484 §6 media type for DNS wire messages.
#[allow(dead_code)]
pub const DOH_MEDIA_TYPE: &str = "application/dns-message";
/// Default RFC 8484 URI template path.
#[allow(dead_code)]
pub const DOH_DEFAULT_PATH: &str = "/dns-query";
/// Maximum number of cached encrypted-DNS entries.
#[allow(dead_code)]
pub const DOH_CACHE_CAPACITY: usize = 32;

const MAX_DNS_QUESTIONS: usize = 64;
const MAX_DNS_ANSWERS: usize = 128;
const MAX_DNS_PTR_JUMPS: usize = 16;
const MAX_DNS_WIRE_NAME_LEN: usize = 255;

/// Typed payload of a decoded DNS resource record.
#[allow(dead_code)]
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum DnsRdata {
    /// IPv4 `A` record (`4` bytes).
    A([u8; 4]),
    /// IPv6 `AAAA` record (`16` bytes).
    Aaaa([u8; 16]),
    /// `TXT` record split into RFC 1035 `<character-string>` segments.
    Txt(Vec<Vec<u8>>),
    /// Decompressed `CNAME` target hostname.
    Cname(String),
    /// Uninterpreted RDATA for other RR types.
    Raw(Vec<u8>),
}

/// Decoded DNS answer resource record.
#[allow(dead_code)]
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct DnsRecord {
    pub name: String,
    pub rtype: u16,
    pub rclass: u16,
    pub ttl: u32,
    pub rdata: DnsRdata,
    /// Original RDATA wire bytes as received.
    pub raw_rdata: Vec<u8>,
}

impl DnsRecord {
    /// Returns the IPv4 address if this record is an `A` record.
    #[allow(dead_code)]
    pub fn as_ipv4(&self) -> Option<[u8; 4]> {
        match self.rdata {
            DnsRdata::A(ip) => Some(ip),
            _ => None,
        }
    }

    /// Returns the IPv6 address if this record is an `AAAA` record.
    #[allow(dead_code)]
    pub fn as_ipv6(&self) -> Option<[u8; 16]> {
        match self.rdata {
            DnsRdata::Aaaa(ip) => Some(ip),
            _ => None,
        }
    }

    /// Concatenates `TXT` character-string segments as UTF-8 if this record is a `TXT` record.
    #[allow(dead_code)]
    pub fn as_txt(&self) -> Option<String> {
        match &self.rdata {
            DnsRdata::Txt(parts) => {
                let mut combined = Vec::new();
                for part in parts {
                    combined.extend_from_slice(part);
                }
                Some(String::from(String::from_utf8_lossy(&combined).as_ref()))
            }
            _ => None,
        }
    }
}

fn normalize_domain(domain: &str) -> Option<String> {
    let trimmed = domain.trim();
    let without_dot = trimmed.strip_suffix('.').unwrap_or(trimmed);
    if without_dot.is_empty() || without_dot.len() > 253 {
        return None;
    }
    let mut wire_len = 1usize; // Root NUL terminator.
    let mut normalized = String::with_capacity(without_dot.len());
    for (idx, label) in without_dot.split('.').enumerate() {
        let lb = label.as_bytes();
        if lb.is_empty() || lb.len() > 63 {
            return None;
        }
        if !lb.iter().all(|&b| b > 0x20 && b < 0x7F) {
            return None;
        }
        wire_len = wire_len.checked_add(1 + lb.len())?;
        if wire_len > MAX_DNS_WIRE_NAME_LEN {
            return None;
        }
        if idx > 0 {
            normalized.push('.');
        }
        for &b in lb {
            normalized.push(b.to_ascii_lowercase() as char);
        }
    }
    Some(normalized)
}

/// Builds an RFC 1035 DNS wire query message for `domain` and `qtype` (`DNS_TYPE_A`,
/// `DNS_TYPE_AAAA`, `DNS_TYPE_TXT`, or any valid non-zero RR type) with transaction ID `txid`.
///
/// For RFC 8484 DoH requests, callers typically pass `txid = 0` for HTTP cacheability.
#[allow(dead_code)]
pub fn build_dns_query(domain: &str, qtype: u16, txid: u16) -> Option<Vec<u8>> {
    if qtype == 0 {
        return None;
    }
    let clean = normalize_domain(domain)?;
    let mut msg = Vec::with_capacity(12 + clean.len() + 6);
    msg.extend_from_slice(&txid.to_be_bytes());
    msg.extend_from_slice(&0x0100u16.to_be_bytes()); // Standard query, RD=1.
    msg.extend_from_slice(&1u16.to_be_bytes()); // QDCOUNT = 1
    msg.extend_from_slice(&0u16.to_be_bytes()); // ANCOUNT = 0
    msg.extend_from_slice(&0u16.to_be_bytes()); // NSCOUNT = 0
    msg.extend_from_slice(&0u16.to_be_bytes()); // ARCOUNT = 0

    for label in clean.split('.') {
        let bytes = label.as_bytes();
        msg.push(bytes.len() as u8);
        msg.extend_from_slice(bytes);
    }
    msg.push(0x00);
    msg.extend_from_slice(&qtype.to_be_bytes());
    msg.extend_from_slice(&DNS_CLASS_IN.to_be_bytes());
    Some(msg)
}

/// Decodes an RFC 1035 domain name starting at `start`, resolving compression pointers safely
/// against cycles, header-region jumps, reserved label bits, and out-of-bounds offsets.
///
/// Returns `(decoded_name, offset_immediately_after_field)`.
fn decode_dns_name(raw: &[u8], start: usize) -> Option<(String, usize)> {
    if start >= raw.len() {
        return None;
    }

    let mut name = String::new();
    let mut pos = start;
    let mut resume_pos: Option<usize> = None;
    let mut jumps = 0usize;
    let mut visited = [0usize; MAX_DNS_PTR_JUMPS];
    let mut total_wire_len = 0usize;

    loop {
        let len_byte = *raw.get(pos)?;
        let tag = len_byte & 0xC0;

        if len_byte == 0 {
            total_wire_len = total_wire_len.checked_add(1)?;
            if total_wire_len > MAX_DNS_WIRE_NAME_LEN {
                return None;
            }
            let next_pos = resume_pos.unwrap_or(pos + 1);
            return Some((name, next_pos));
        }

        if tag == 0xC0 {
            let low = *raw.get(pos + 1)?;
            let target = (((len_byte & 0x3F) as usize) << 8) | (low as usize);
            if target < 12 || target >= raw.len() || target == pos {
                return None;
            }
            if jumps >= MAX_DNS_PTR_JUMPS || visited[..jumps].contains(&target) {
                return None;
            }
            visited[jumps] = target;
            jumps += 1;
            if resume_pos.is_none() {
                resume_pos = Some(pos + 2);
            }
            pos = target;
            continue;
        }

        if tag != 0 {
            return None;
        }

        let label_len = len_byte as usize;
        let label_start = pos + 1;
        let label_end = label_start.checked_add(label_len)?;
        if label_end > raw.len() {
            return None;
        }
        total_wire_len = total_wire_len.checked_add(1 + label_len)?;
        if total_wire_len > MAX_DNS_WIRE_NAME_LEN {
            return None;
        }
        let label_str = core::str::from_utf8(&raw[label_start..label_end]).ok()?;
        if !name.is_empty() {
            name.push('.');
        }
        name.push_str(label_str);
        pos = label_end;
    }
}

fn parse_txt_rdata(rdata: &[u8]) -> Option<Vec<Vec<u8>>> {
    if rdata.is_empty() {
        return None;
    }
    let mut parts = Vec::new();
    let mut pos = 0usize;
    while pos < rdata.len() {
        let seg_len = rdata[pos] as usize;
        pos += 1;
        let end = pos.checked_add(seg_len)?;
        if end > rdata.len() {
            return None;
        }
        parts.push(rdata[pos..end].to_vec());
        pos = end;
    }
    Some(parts)
}

/// Parses an RFC 1035 DNS wire response message into its answer [`DnsRecord`] entries,
/// safely resolving RFC 1035 label compression pointers.
#[allow(dead_code)]
pub fn parse_dns_response(raw: &[u8]) -> Option<Vec<DnsRecord>> {
    if raw.len() < 12 {
        return None;
    }
    let flags_hi = raw[2];
    let flags_lo = raw[3];
    // Must be a response (QR=1) with RCODE=0 (NOERROR).
    if (flags_hi & 0x80) == 0 || (flags_lo & 0x0F) != 0 {
        return None;
    }

    let qdcount = u16::from_be_bytes([raw[4], raw[5]]) as usize;
    let ancount = u16::from_be_bytes([raw[6], raw[7]]) as usize;
    if qdcount > MAX_DNS_QUESTIONS || ancount > MAX_DNS_ANSWERS {
        return None;
    }

    let mut pos = 12usize;
    for _ in 0..qdcount {
        let (_, next_pos) = decode_dns_name(raw, pos)?;
        pos = next_pos.checked_add(4)?;
        if pos > raw.len() {
            return None;
        }
    }

    let mut records = Vec::with_capacity(ancount);
    for _ in 0..ancount {
        let (name, next_pos) = decode_dns_name(raw, pos)?;
        let header_end = next_pos.checked_add(10)?;
        if header_end > raw.len() {
            return None;
        }
        let rtype = u16::from_be_bytes([raw[next_pos], raw[next_pos + 1]]);
        let rclass = u16::from_be_bytes([raw[next_pos + 2], raw[next_pos + 3]]);
        let ttl = u32::from_be_bytes([
            raw[next_pos + 4],
            raw[next_pos + 5],
            raw[next_pos + 6],
            raw[next_pos + 7],
        ]);
        let rdlength = u16::from_be_bytes([raw[next_pos + 8], raw[next_pos + 9]]) as usize;
        let rdata_start = header_end;
        let rdata_end = rdata_start.checked_add(rdlength)?;
        if rdata_end > raw.len() {
            return None;
        }

        let rdata_slice = &raw[rdata_start..rdata_end];
        let rdata = match rtype {
            DNS_TYPE_A => {
                if rdlength != 4 {
                    return None;
                }
                DnsRdata::A([
                    rdata_slice[0],
                    rdata_slice[1],
                    rdata_slice[2],
                    rdata_slice[3],
                ])
            }
            DNS_TYPE_AAAA => {
                if rdlength != 16 {
                    return None;
                }
                let mut ip6 = [0u8; 16];
                ip6.copy_from_slice(rdata_slice);
                DnsRdata::Aaaa(ip6)
            }
            DNS_TYPE_TXT => DnsRdata::Txt(parse_txt_rdata(rdata_slice)?),
            DNS_TYPE_CNAME => {
                let (target, consumed_end) = decode_dns_name(raw, rdata_start)?;
                if consumed_end != rdata_end {
                    return None;
                }
                DnsRdata::Cname(target)
            }
            _ => DnsRdata::Raw(rdata_slice.to_vec()),
        };

        records.push(DnsRecord {
            name,
            rtype,
            rclass,
            ttl,
            rdata,
            raw_rdata: rdata_slice.to_vec(),
        });
        pos = rdata_end;
    }

    Some(records)
}

fn sanitize_header_token(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.trim().chars() {
        if ch != '\r' && ch != '\n' {
            out.push(ch);
        }
    }
    out
}

/// Formats an RFC 8484 HTTP/1.1 `POST /dns-query` request carrying `dns_query` wire bytes.
#[allow(dead_code)]
pub fn build_doh_http_post(host: &str, path: &str, dns_query: &[u8]) -> Vec<u8> {
    let clean_host = sanitize_header_token(host);
    let clean_path_raw = sanitize_header_token(path);
    let clean_path = if clean_path_raw.is_empty() {
        DOH_DEFAULT_PATH
    } else {
        clean_path_raw.as_str()
    };

    let head = format!(
        "POST {} HTTP/1.1\r\nHost: {}\r\nContent-Type: {}\r\nAccept: {}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        clean_path,
        clean_host,
        DOH_MEDIA_TYPE,
        DOH_MEDIA_TYPE,
        dns_query.len()
    );
    let mut out = Vec::with_capacity(head.len() + dns_query.len());
    out.extend_from_slice(head.as_bytes());
    out.extend_from_slice(dns_query);
    out
}

fn find_header_terminator(raw: &[u8]) -> Option<usize> {
    if raw.len() < 4 {
        return None;
    }
    for i in 0..=raw.len() - 4 {
        if &raw[i..i + 4] == b"\r\n\r\n" {
            return Some(i);
        }
    }
    None
}

fn content_type_is_dns_message(value: &str) -> bool {
    let media = value.split(';').next().unwrap_or("").trim();
    media.eq_ignore_ascii_case(DOH_MEDIA_TYPE)
}

fn decode_chunked_body(mut body: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    loop {
        let crlf = body.windows(2).position(|w| w == b"\r\n")?;
        let size_line = core::str::from_utf8(&body[..crlf]).ok()?;
        let size_hex = size_line.split(';').next().unwrap_or("").trim();
        if size_hex.is_empty() {
            return None;
        }
        let chunk_len = usize::from_str_radix(size_hex, 16).ok()?;
        body = &body[crlf + 2..];
        if chunk_len == 0 {
            return Some(out);
        }
        let chunk_end = chunk_len.checked_add(2)?;
        if body.len() < chunk_end || &body[chunk_len..chunk_end] != b"\r\n" {
            return None;
        }
        out.extend_from_slice(&body[..chunk_len]);
        body = &body[chunk_end..];
    }
}

/// Extracts the DNS wire message body from an RFC 8484 HTTP/1.1 `200 OK` response.
///
/// Validates HTTP `200` status and `Content-Type: application/dns-message`, and supports
/// both `Content-Length` and `Transfer-Encoding: chunked` framing.
#[allow(dead_code)]
pub fn parse_doh_http_response(raw: &[u8]) -> Option<Vec<u8>> {
    let sep = find_header_terminator(raw)?;
    let header_str = core::str::from_utf8(&raw[..sep]).ok()?;
    let body_raw = &raw[sep + 4..];

    let mut lines = header_str.split("\r\n");
    let status_line = lines.next()?;
    let mut status_parts = status_line.split_ascii_whitespace();
    let http_ver = status_parts.next()?;
    let status_code = status_parts.next()?;
    if (!http_ver.eq_ignore_ascii_case("HTTP/1.1") && !http_ver.eq_ignore_ascii_case("HTTP/1.0"))
        || status_code != "200"
    {
        return None;
    }

    let mut valid_content_type = false;
    let mut content_length: Option<usize> = None;
    let mut is_chunked = false;

    for line in lines {
        let Some((name, val)) = line.split_once(':') else {
            continue;
        };
        let name = name.trim();
        let val = val.trim();
        if name.eq_ignore_ascii_case("content-type") {
            valid_content_type = content_type_is_dns_message(val);
        } else if name.eq_ignore_ascii_case("content-length") {
            content_length = val.parse::<usize>().ok();
        } else if name.eq_ignore_ascii_case("transfer-encoding")
            && val.to_ascii_lowercase().contains("chunked")
        {
            is_chunked = true;
        }
    }

    if !valid_content_type {
        return None;
    }

    let body = if is_chunked {
        decode_chunked_body(body_raw)?
    } else if let Some(expected_len) = content_length {
        if body_raw.len() < expected_len {
            return None;
        }
        body_raw[..expected_len].to_vec()
    } else {
        body_raw.to_vec()
    };

    if body.len() < 12 {
        return None;
    }
    Some(body)
}

/// Formats an RFC 8484 HTTP/2 `POST /dns-query` request (`HEADERS` + `DATA` frames) on `stream_id`.
#[allow(dead_code)]
pub fn build_doh_http2_post(host: &str, path: &str, stream_id: u32, dns_query: &[u8]) -> Vec<u8> {
    let clean_host = sanitize_header_token(host);
    let clean_path_raw = sanitize_header_token(path);
    let clean_path = if clean_path_raw.is_empty() {
        DOH_DEFAULT_PATH
    } else {
        clean_path_raw.as_str()
    };
    let len_str = format!("{}", dns_query.len());

    let hpack_block = http2::hpack_encode_headers(&[
        (":method", "POST"),
        (":scheme", "https"),
        (":authority", clean_host.as_str()),
        (":path", clean_path),
        ("accept", DOH_MEDIA_TYPE),
        ("content-type", DOH_MEDIA_TYPE),
        ("content-length", len_str.as_str()),
    ]);
    let sid = stream_id & 0x7FFF_FFFF;
    let headers_frame = http2::H2Frame {
        frame_type: http2::FRAME_HEADERS,
        flags: http2::FLAG_END_HEADERS,
        stream_id: sid,
        payload: hpack_block,
    };
    let data_frame = http2::H2Frame {
        frame_type: http2::FRAME_DATA,
        flags: http2::FLAG_END_STREAM,
        stream_id: sid,
        payload: dns_query.to_vec(),
    };

    let mut wire = http2::encode_frame(&headers_frame);
    wire.extend_from_slice(&http2::encode_frame(&data_frame));
    wire
}

fn strip_h2_padding(payload: &[u8], flags: u8, has_priority: bool) -> Option<&[u8]> {
    let mut start = 0usize;
    let mut end = payload.len();
    if (flags & http2::FLAG_PADDED) != 0 {
        let pad_len = *payload.first()? as usize;
        start = 1;
        end = end.checked_sub(pad_len)?;
    }
    if has_priority && (flags & http2::FLAG_PRIORITY) != 0 {
        start = start.checked_add(5)?;
    }
    if start > end {
        return None;
    }
    Some(&payload[start..end])
}

/// Extracts the DNS wire response body from a sequence of RFC 7540 HTTP/2 frames on `expected_stream_id`.
#[allow(dead_code)]
pub fn parse_doh_http2_response(wire: &[u8], expected_stream_id: u32) -> Option<Vec<u8>> {
    let target_sid = expected_stream_id & 0x7FFF_FFFF;
    let mut pos = 0usize;
    let mut status_ok = false;
    let mut content_type_ok = false;
    let mut end_stream = false;
    let mut body = Vec::new();

    while pos < wire.len() {
        let (frame, used) = http2::decode_frame(&wire[pos..])?;
        if used == 0 {
            return None;
        }
        pos += used;
        if frame.stream_id != target_sid {
            continue;
        }
        match frame.frame_type {
            http2::FRAME_HEADERS => {
                let block = strip_h2_padding(&frame.payload, frame.flags, true)?;
                let headers = http2::hpack_decode_headers(block)?;
                for (k, v) in headers {
                    if k == ":status" && v == "200" {
                        status_ok = true;
                    } else if k.eq_ignore_ascii_case("content-type")
                        && content_type_is_dns_message(&v)
                    {
                        content_type_ok = true;
                    }
                }
                if (frame.flags & http2::FLAG_END_STREAM) != 0 {
                    end_stream = true;
                }
            }
            http2::FRAME_DATA => {
                let data = strip_h2_padding(&frame.payload, frame.flags, false)?;
                body.extend_from_slice(data);
                if (frame.flags & http2::FLAG_END_STREAM) != 0 {
                    end_stream = true;
                }
            }
            _ => {}
        }
    }

    if status_ok && content_type_ok && end_stream && body.len() >= 12 {
        Some(body)
    } else {
        None
    }
}

/// Snapshot of [`DohCache`] occupancy and hit/miss/eviction/expiry counters.
#[allow(dead_code)]
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub struct DohCacheStats {
    pub entries: usize,
    pub capacity: usize,
    pub hits: u64,
    pub misses: u64,
    pub evictions: u64,
    pub expired: u64,
}

#[derive(Clone)]
struct DohCacheEntry {
    domain: String,
    qtype: u16,
    records: Vec<DnsRecord>,
    expires_at: u64,
    last_used_seq: u64,
}

/// Bounded 32-entry encrypted-DNS TTL cache with LRU eviction and `pit::uptime_secs()` expiration.
#[allow(dead_code)]
#[derive(Clone)]
pub struct DohCache {
    entries: Vec<DohCacheEntry>,
    access_seq: u64,
    hits: u64,
    misses: u64,
    evictions: u64,
    expired: u64,
}

impl DohCache {
    /// Creates an empty [`DohCache`].
    #[allow(dead_code)]
    pub const fn new() -> Self {
        Self {
            entries: Vec::new(),
            access_seq: 0,
            hits: 0,
            misses: 0,
            evictions: 0,
            expired: 0,
        }
    }

    /// Inserts or updates `(domain, qtype)` using the current PIT uptime clock (`pit::uptime_secs()`).
    #[allow(dead_code)]
    pub fn insert(&mut self, domain: &str, qtype: u16, records: Vec<DnsRecord>, ttl_secs: u32) {
        self.insert_at(domain, qtype, records, ttl_secs, pit::uptime_secs());
    }

    /// Pure clock-injected insertion expiring entries where `expires_at <= now_secs`.
    #[allow(dead_code)]
    pub fn insert_at(
        &mut self,
        domain: &str,
        qtype: u16,
        records: Vec<DnsRecord>,
        ttl_secs: u32,
        now_secs: u64,
    ) {
        let Some(norm_domain) = normalize_domain(domain) else {
            return;
        };
        if qtype == 0 {
            return;
        }
        self.purge_expired_at(now_secs);

        // RFC 1035: TTL 0 records must not be cached; drop any existing stale slot.
        if ttl_secs == 0 || records.is_empty() {
            if let Some(idx) = self
                .entries
                .iter()
                .position(|e| e.qtype == qtype && e.domain == norm_domain)
            {
                self.entries.remove(idx);
            }
            return;
        }

        self.access_seq = self.access_seq.wrapping_add(1);
        let seq = self.access_seq;
        let expires_at = now_secs.saturating_add(ttl_secs as u64);

        if let Some(existing) = self
            .entries
            .iter_mut()
            .find(|e| e.qtype == qtype && e.domain == norm_domain)
        {
            existing.records = records;
            existing.expires_at = expires_at;
            existing.last_used_seq = seq;
            return;
        }

        if self.entries.len() >= DOH_CACHE_CAPACITY {
            if let Some((evict_idx, _)) = self
                .entries
                .iter()
                .enumerate()
                .min_by_key(|(_, e)| e.last_used_seq)
            {
                self.entries.remove(evict_idx);
                self.evictions = self.evictions.saturating_add(1);
            }
        }

        self.entries.push(DohCacheEntry {
            domain: norm_domain,
            qtype,
            records,
            expires_at,
            last_used_seq: seq,
        });
    }

    /// Looks up `(domain, qtype)` against `pit::uptime_secs()`, returning remaining-TTL records if fresh.
    #[allow(dead_code)]
    pub fn lookup(&mut self, domain: &str, qtype: u16) -> Option<Vec<DnsRecord>> {
        self.lookup_at(domain, qtype, pit::uptime_secs())
    }

    /// Pure clock-injected lookup expiring stale entries where `expires_at <= now_secs`.
    #[allow(dead_code)]
    pub fn lookup_at(
        &mut self,
        domain: &str,
        qtype: u16,
        now_secs: u64,
    ) -> Option<Vec<DnsRecord>> {
        let Some(norm_domain) = normalize_domain(domain) else {
            self.misses = self.misses.saturating_add(1);
            return None;
        };
        let Some(idx) = self
            .entries
            .iter()
            .position(|e| e.qtype == qtype && e.domain == norm_domain)
        else {
            self.misses = self.misses.saturating_add(1);
            return None;
        };

        if self.entries[idx].expires_at <= now_secs {
            self.entries.remove(idx);
            self.expired = self.expired.saturating_add(1);
            self.misses = self.misses.saturating_add(1);
            return None;
        }

        self.access_seq = self.access_seq.wrapping_add(1);
        let entry = &mut self.entries[idx];
        entry.last_used_seq = self.access_seq;
        let remaining_ttl = (entry.expires_at - now_secs).min(u32::MAX as u64) as u32;
        let mut records = entry.records.clone();
        for rec in &mut records {
            rec.ttl = rec.ttl.min(remaining_ttl);
        }
        self.hits = self.hits.saturating_add(1);
        Some(records)
    }

    /// Removes all entries whose TTL has expired by `pit::uptime_secs()`.
    #[allow(dead_code)]
    pub fn purge_expired(&mut self) -> usize {
        self.purge_expired_at(pit::uptime_secs())
    }

    /// Pure clock-injected sweep removing all entries where `expires_at <= now_secs`.
    #[allow(dead_code)]
    pub fn purge_expired_at(&mut self, now_secs: u64) -> usize {
        let before = self.entries.len();
        self.entries.retain(|e| e.expires_at > now_secs);
        let removed = before - self.entries.len();
        self.expired = self.expired.saturating_add(removed as u64);
        removed
    }

    /// Empties all entries from the cache.
    #[allow(dead_code)]
    pub fn flush(&mut self) {
        self.entries.clear();
    }

    /// Returns current cache occupancy and telemetry counters.
    #[allow(dead_code)]
    pub fn stats(&self) -> DohCacheStats {
        DohCacheStats {
            entries: self.entries.len(),
            capacity: DOH_CACHE_CAPACITY,
            hits: self.hits,
            misses: self.misses,
            evictions: self.evictions,
            expired: self.expired,
        }
    }
}

static DOH_CACHE: TicketSpinLock<DohCache> =
    TicketSpinLock::with_level(DohCache::new(), LOCK_LEVEL_SUBSYSTEM, "doh_cache");

/// Inserts `(domain, qtype)` records with `ttl_secs` into the global kernel DoH cache.
#[allow(dead_code)]
pub fn doh_cache_put(domain: &str, qtype: u16, records: Vec<DnsRecord>, ttl_secs: u32) {
    DOH_CACHE.lock().insert(domain, qtype, records, ttl_secs);
}

/// Looks up `(domain, qtype)` in the global kernel DoH cache, expiring stale entries automatically.
#[allow(dead_code)]
pub fn doh_cache_get(domain: &str, qtype: u16) -> Option<Vec<DnsRecord>> {
    DOH_CACHE.lock().lookup(domain, qtype)
}

/// Flushes all entries from the global kernel DoH cache.
#[allow(dead_code)]
pub fn doh_cache_flush() {
    DOH_CACHE.lock().flush();
}

/// Returns telemetry counters for the global kernel DoH cache.
#[allow(dead_code)]
pub fn doh_cache_stats() -> DohCacheStats {
    DOH_CACHE.lock().stats()
}

/// Self-test verifying RFC 1035 `A`/`AAAA`/`TXT` DNS query & compressed response codecs,
/// compression-loop protection, RFC 8484 HTTP/1.1 & HTTP/2 POST framing, and 32-entry
/// TTL cache hit, expiry, and LRU eviction behavior.
#[allow(dead_code)]
pub fn doh_selftest() -> bool {
    let saved = DOH_CACHE.lock().clone();
    let ok = run_doh_selftest();
    *DOH_CACHE.lock() = saved;
    ok
}

fn run_doh_selftest() -> bool {
    // 1. Query building for A, AAAA, TXT and malformed input rejection.
    let Some(q_a) = build_dns_query("api.example.com.", DNS_TYPE_A, 0x0000) else {
        return false;
    };
    let Some(q_aaaa) = build_dns_query("api.example.com", DNS_TYPE_AAAA, 0x1234) else {
        return false;
    };
    let Some(q_txt) = build_dns_query("api.example.com", DNS_TYPE_TXT, 0xABCD) else {
        return false;
    };
    if q_a.len() != 33
        || &q_a[0..2] != &[0x00, 0x00]
        || &q_a[q_a.len() - 4..] != &[0x00, 0x01, 0x00, 0x01]
        || &q_aaaa[0..2] != &[0x12, 0x34]
        || &q_aaaa[q_aaaa.len() - 4..] != &[0x00, 0x1C, 0x00, 0x01]
        || &q_txt[q_txt.len() - 4..] != &[0x00, 0x10, 0x00, 0x01]
    {
        return false;
    }
    if build_dns_query("", DNS_TYPE_A, 0).is_some()
        || build_dns_query("bad..example.com", DNS_TYPE_A, 0).is_some()
        || build_dns_query("api.example.com", 0, 0).is_some()
    {
        return false;
    }

    // 2. DNS response parsing with RFC 1035 label compression pointers (full pointer + suffix pointer).
    // Question at offset 12: "\x03api\x07example\x03com\x00" (offset 12 = api.example.com, offset 16 = example.com).
    let mut dns_resp = Vec::new();
    dns_resp.extend_from_slice(&0x0000u16.to_be_bytes()); // ID
    dns_resp.extend_from_slice(&0x8180u16.to_be_bytes()); // QR=1, RD=1, RA=1, NOERROR
    dns_resp.extend_from_slice(&1u16.to_be_bytes()); // QDCOUNT=1
    dns_resp.extend_from_slice(&3u16.to_be_bytes()); // ANCOUNT=3 (A, AAAA, TXT)
    dns_resp.extend_from_slice(&0u16.to_be_bytes()); // NSCOUNT=0
    dns_resp.extend_from_slice(&0u16.to_be_bytes()); // ARCOUNT=0
    dns_resp.extend_from_slice(&q_a[12..]); // Question section (offset 12..33)

    // Answer 1: pointer 0xC00C -> "api.example.com", A = 93.184.216.34, TTL=300.
    dns_resp.extend_from_slice(&[0xC0, 0x0C]);
    dns_resp.extend_from_slice(&DNS_TYPE_A.to_be_bytes());
    dns_resp.extend_from_slice(&DNS_CLASS_IN.to_be_bytes());
    dns_resp.extend_from_slice(&300u32.to_be_bytes());
    dns_resp.extend_from_slice(&4u16.to_be_bytes());
    dns_resp.extend_from_slice(&[93, 184, 216, 34]);

    // Answer 2: label "v6" + pointer 0xC010 ("example.com") -> "v6.example.com", AAAA = 2606:2800:220:1::1, TTL=120.
    let ipv6_expected: [u8; 16] = [
        0x26, 0x06, 0x28, 0x00, 0x02, 0x20, 0x00, 0x01,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01,
    ];
    dns_resp.extend_from_slice(&[2, b'v', b'6', 0xC0, 0x10]);
    dns_resp.extend_from_slice(&DNS_TYPE_AAAA.to_be_bytes());
    dns_resp.extend_from_slice(&DNS_CLASS_IN.to_be_bytes());
    dns_resp.extend_from_slice(&120u32.to_be_bytes());
    dns_resp.extend_from_slice(&16u16.to_be_bytes());
    dns_resp.extend_from_slice(&ipv6_expected);

    // Answer 3: pointer 0xC00C -> "api.example.com", TXT = ["v=spf1 ", "doh=ok"], TTL=60.
    let txt_wire = b"\x07v=spf1 \x06doh=ok";
    dns_resp.extend_from_slice(&[0xC0, 0x0C]);
    dns_resp.extend_from_slice(&DNS_TYPE_TXT.to_be_bytes());
    dns_resp.extend_from_slice(&DNS_CLASS_IN.to_be_bytes());
    dns_resp.extend_from_slice(&60u32.to_be_bytes());
    dns_resp.extend_from_slice(&(txt_wire.len() as u16).to_be_bytes());
    dns_resp.extend_from_slice(txt_wire);

    let Some(parsed) = parse_dns_response(&dns_resp) else {
        return false;
    };
    if parsed.len() != 3
        || parsed[0].name != "api.example.com"
        || parsed[0].as_ipv4() != Some([93, 184, 216, 34])
        || parsed[0].ttl != 300
        || parsed[1].name != "v6.example.com"
        || parsed[1].as_ipv6() != Some(ipv6_expected)
        || parsed[1].ttl != 120
        || parsed[2].name != "api.example.com"
        || parsed[2].as_txt().as_deref() != Some("v=spf1 doh=ok")
    {
        return false;
    }

    // Reject self-referential compression pointer cycle at offset 12 (0xC00C -> 12).
    let mut loop_pkt = alloc::vec![
        0x00, 0x01, 0x81, 0x80, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0xC0, 0x0C, 0x00, 0x01, 0x00, 0x01,
    ];
    if parse_dns_response(&loop_pkt).is_some() {
        return false;
    }
    // Reject pointer targeting DNS header (< 12).
    loop_pkt[13] = 0x04;
    if parse_dns_response(&loop_pkt).is_some() {
        return false;
    }

    // 3. RFC 8484 HTTP/1.1 POST request framing & response body extraction (Content-Length + chunked).
    let http1_req = build_doh_http_post("cloudflare-dns.com", "/dns-query", &q_a);
    let Some(req_sep) = find_header_terminator(&http1_req) else {
        return false;
    };
    let Ok(req_head) = core::str::from_utf8(&http1_req[..req_sep]) else {
        return false;
    };
    if !req_head.starts_with("POST /dns-query HTTP/1.1\r\n")
        || !req_head.contains("Host: cloudflare-dns.com\r\n")
        || !req_head.contains("Content-Type: application/dns-message\r\n")
        || !req_head.contains("Accept: application/dns-message\r\n")
        || &http1_req[req_sep + 4..] != q_a.as_slice()
    {
        return false;
    }

    let mut http1_resp = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: {}\r\nContent-Length: {}\r\n\r\n",
        DOH_MEDIA_TYPE,
        dns_resp.len()
    )
    .into_bytes();
    http1_resp.extend_from_slice(&dns_resp);
    if parse_doh_http_response(&http1_resp).as_deref() != Some(dns_resp.as_slice()) {
        return false;
    }

    let mut chunked_resp = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: {}\r\nTransfer-Encoding: chunked\r\n\r\n{:x}\r\n",
        DOH_MEDIA_TYPE,
        dns_resp.len()
    )
    .into_bytes();
    chunked_resp.extend_from_slice(&dns_resp);
    chunked_resp.extend_from_slice(b"\r\n0\r\n\r\n");
    if parse_doh_http_response(&chunked_resp).as_deref() != Some(dns_resp.as_slice()) {
        return false;
    }
    let bad_ct = b"HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: 12\r\n\r\n0123456789ab";
    if parse_doh_http_response(bad_ct).is_some() {
        return false;
    }

    // 4. RFC 8484 HTTP/2 POST framing & response extraction over stream 1.
    let h2_req = build_doh_http2_post("dns.google", "/dns-query", 1, &q_aaaa);
    let Some((req_f1, used1)) = http2::decode_frame(&h2_req) else {
        return false;
    };
    let Some((req_f2, used2)) = http2::decode_frame(&h2_req[used1..]) else {
        return false;
    };
    if used1 + used2 != h2_req.len()
        || req_f1.frame_type != http2::FRAME_HEADERS
        || req_f2.frame_type != http2::FRAME_DATA
        || req_f2.payload != q_aaaa
    {
        return false;
    }

    let h2_resp_hdr = http2::H2Frame {
        frame_type: http2::FRAME_HEADERS,
        flags: http2::FLAG_END_HEADERS,
        stream_id: 1,
        payload: http2::hpack_encode_headers(&[
            (":status", "200"),
            ("content-type", DOH_MEDIA_TYPE),
        ]),
    };
    let h2_resp_data = http2::H2Frame {
        frame_type: http2::FRAME_DATA,
        flags: http2::FLAG_END_STREAM,
        stream_id: 1,
        payload: dns_resp.clone(),
    };
    let mut h2_resp_wire = http2::encode_frame(&h2_resp_hdr);
    h2_resp_wire.extend_from_slice(&http2::encode_frame(&h2_resp_data));
    if parse_doh_http2_response(&h2_resp_wire, 1).as_deref() != Some(dns_resp.as_slice()) {
        return false;
    }

    // 5. Bounded 32-entry TTL cache: hit, remaining TTL decrement, expiry, and LRU eviction.
    let mut cache = DohCache::new();
    let a_only = alloc::vec![parsed[0].clone()];
    cache.insert_at("API.EXAMPLE.COM.", DNS_TYPE_A, a_only.clone(), 60, 1_000);
    let Some(hit) = cache.lookup_at("api.example.com", DNS_TYPE_A, 1_025) else {
        return false;
    };
    if hit.len() != 1 || hit[0].as_ipv4() != Some([93, 184, 216, 34]) || hit[0].ttl != 35 {
        return false;
    }
    // Exact expiry boundary (1000 + 60 = 1060).
    if cache.lookup_at("api.example.com", DNS_TYPE_A, 1_060).is_some() {
        return false;
    }
    // Zero TTL entries must not be cached.
    cache.insert_at("ephemeral.example.com", DNS_TYPE_A, a_only.clone(), 0, 1_060);
    if cache.lookup_at("ephemeral.example.com", DNS_TYPE_A, 1_060).is_some() {
        return false;
    }
    // Fill past 32-entry bound and verify LRU eviction.
    for i in 0..(DOH_CACHE_CAPACITY + 4) {
        let host = format!("h{}.example.com", i);
        cache.insert_at(&host, DNS_TYPE_A, a_only.clone(), 300, 2_000);
    }
    let st = cache.stats();
    if st.entries != DOH_CACHE_CAPACITY
        || st.evictions != 4
        || st.hits != 1
        || st.expired < 1
        || cache.lookup_at("h0.example.com", DNS_TYPE_A, 2_001).is_some()
        || cache.lookup_at("h35.example.com", DNS_TYPE_A, 2_001).is_none()
    {
        return false;
    }
    cache.flush();
    if cache.stats().entries != 0 {
        return false;
    }

    // 6. Exercise global kernel DoH cache wrappers against `pit::uptime_secs()`.
    doh_cache_flush();
    doh_cache_put("selftest.wmos.local", DNS_TYPE_AAAA, alloc::vec![parsed[1].clone()], 120);
    let Some(global_hit) = doh_cache_get("SELFTEST.WMOS.LOCAL.", DNS_TYPE_AAAA) else {
        return false;
    };
    global_hit.len() == 1 && global_hit[0].as_ipv6() == Some(ipv6_expected)
}
