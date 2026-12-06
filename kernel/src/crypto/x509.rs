//! Minimal ASN.1 DER X.509 certificate metadata parser and hostname/validity verifier.

use alloc::string::String;
use alloc::vec::Vec;

use crate::crypto::sha256;

/// Parsed metadata extracted from a leaf X.509 DER certificate.
#[derive(Clone)]
pub struct X509Info {
    pub subject_cn: String,
    pub issuer_cn: String,
    pub san_dns: Vec<String>,
    pub not_before_unix: Option<i64>,
    pub not_after_unix: Option<i64>,
    pub fingerprint_sha256: String,
}

impl X509Info {
    /// Checks whether `host` matches any SAN DNS name (or Subject CN if no SAN DNS entries exist).
    pub fn matches_hostname(&self, host: &str) -> bool {
        let target = host.trim().trim_end_matches('.');
        if target.is_empty() {
            return false;
        }
        if !self.san_dns.is_empty() {
            return self.san_dns.iter().any(|p| match_dns_pattern(p, target));
        }
        if !self.subject_cn.is_empty() {
            return match_dns_pattern(&self.subject_cn, target);
        }
        false
    }

    /// Checks whether `now_unix` falls within the certificate's `[notBefore, notAfter]` window.
    pub fn is_valid_at(&self, now_unix: i64) -> bool {
        if let Some(nb) = self.not_before_unix {
            if now_unix < nb {
                return false;
            }
        }
        if let Some(na) = self.not_after_unix {
            if now_unix > na {
                return false;
            }
        }
        true
    }
}

fn match_dns_pattern(pattern: &str, host: &str) -> bool {
    let p = pattern.trim().trim_end_matches('.');
    if p.eq_ignore_ascii_case(host) {
        return true;
    }
    if let Some(suffix) = p.strip_prefix("*.") {
        if let Some((label, rest)) = host.split_once('.') {
            return !label.is_empty() && rest.eq_ignore_ascii_case(suffix);
        }
    }
    false
}

/// Reads one ASN.1 DER TLV returning `(tag, content_slice, remaining_slice)`.
fn read_tlv(data: &[u8]) -> Option<(u8, &[u8], &[u8])> {
    if data.len() < 2 {
        return None;
    }
    let tag = data[0];
    let len_byte = data[1];
    let (len, hdr_len) = if (len_byte & 0x80) == 0 {
        (len_byte as usize, 2usize)
    } else {
        let n = (len_byte & 0x7F) as usize;
        if n == 0 || n > 4 || data.len() < 2 + n {
            return None;
        }
        let mut l = 0usize;
        for i in 0..n {
            l = (l << 8) | (data[2 + i] as usize);
        }
        (l, 2 + n)
    };
    if data.len() < hdr_len.checked_add(len)? {
        return None;
    }
    Some((tag, &data[hdr_len..hdr_len + len], &data[hdr_len + len..]))
}

/// OID `2.5.4.3` (Common Name / CN).
const OID_CN: [u8; 3] = [0x55, 0x04, 0x03];
/// OID `2.5.29.17` (Subject Alternative Name / SAN).
const OID_SAN: [u8; 3] = [0x55, 0x1D, 0x11];

fn extract_cn(name_der: &[u8]) -> String {
    let mut rem = name_der;
    while let Some((tag, set_val, next)) = read_tlv(rem) {
        rem = next;
        if tag != 0x31 {
            continue;
        }
        let mut set_rem = set_val;
        while let Some((seq_tag, seq_val, snext)) = read_tlv(set_rem) {
            set_rem = snext;
            if seq_tag != 0x30 {
                continue;
            }
            if let Some((oid_tag, oid_val, after_oid)) = read_tlv(seq_val) {
                if oid_tag == 0x06 && oid_val == OID_CN {
                    if let Some((_val_tag, val_bytes, _)) = read_tlv(after_oid) {
                        return String::from_utf8_lossy(val_bytes).into_owned();
                    }
                }
            }
        }
    }
    String::new()
}

fn parse_two(s: &[u8]) -> Option<i64> {
    if s.len() < 2 || !s[0].is_ascii_digit() || !s[1].is_ascii_digit() {
        return None;
    }
    Some(((s[0] - b'0') as i64) * 10 + ((s[1] - b'0') as i64))
}

fn civil_to_unix(year: i64, month: i64, day: i64, hour: i64, min: i64, sec: i64) -> i64 {
    let y = year - if month <= 2 { 1 } else { 0 };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let m_adj = month + if month > 2 { -3 } else { 9 };
    let doy = (153 * m_adj + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    days * 86_400 + hour * 3600 + min * 60 + sec
}

fn parse_asn1_time(tag: u8, bytes: &[u8]) -> Option<i64> {
    if tag == 0x17 && bytes.len() >= 12 {
        // UTCTime: YYMMDDHHMMSSZ
        let yy = parse_two(&bytes[0..2])?;
        let year = if yy >= 50 { 1900 + yy } else { 2000 + yy };
        let mo = parse_two(&bytes[2..4])?;
        let dy = parse_two(&bytes[4..6])?;
        let hh = parse_two(&bytes[6..8])?;
        let mm = parse_two(&bytes[8..10])?;
        let ss = parse_two(&bytes[10..12])?;
        return Some(civil_to_unix(year, mo, dy, hh, mm, ss));
    }
    if tag == 0x18 && bytes.len() >= 14 {
        // GeneralizedTime: YYYYMMDDHHMMSSZ
        let y_hi = parse_two(&bytes[0..2])?;
        let y_lo = parse_two(&bytes[2..4])?;
        let year = y_hi * 100 + y_lo;
        let mo = parse_two(&bytes[4..6])?;
        let dy = parse_two(&bytes[6..8])?;
        let hh = parse_two(&bytes[8..10])?;
        let mm = parse_two(&bytes[10..12])?;
        let ss = parse_two(&bytes[12..14])?;
        return Some(civil_to_unix(year, mo, dy, hh, mm, ss));
    }
    None
}

fn extract_san_dns(exts_wrapper: &[u8], out: &mut Vec<String>) {
    let Some((0x30, mut rem, _)) = read_tlv(exts_wrapper) else {
        return;
    };
    while let Some((tag, ext_seq, next)) = read_tlv(rem) {
        rem = next;
        if tag != 0x30 {
            continue;
        }
        let Some((0x06, oid, mut rest)) = read_tlv(ext_seq) else {
            continue;
        };
        if oid != OID_SAN {
            continue;
        }
        // Optional critical BOOLEAN (0x01)
        if let Some((0x01, _, after_bool)) = read_tlv(rest) {
            rest = after_bool;
        }
        if let Some((0x04, octets, _)) = read_tlv(rest) {
            if let Some((0x30, mut names_rem, _)) = read_tlv(octets) {
                while let Some((ntag, nval, nnext)) = read_tlv(names_rem) {
                    names_rem = nnext;
                    if ntag == 0x82 && out.len() < 16 {
                        let dns = String::from_utf8_lossy(nval).into_owned();
                        if !dns.is_empty() {
                            out.push(dns);
                        }
                    }
                }
            }
        }
    }
}

/// Parses an ASN.1 DER-encoded X.509 certificate, returning its fingerprint and core fields.
pub fn parse_der(der: &[u8]) -> X509Info {
    let fingerprint_sha256 = sha256::hex(der);
    let mut info = X509Info {
        subject_cn: String::new(),
        issuer_cn: String::new(),
        san_dns: Vec::new(),
        not_before_unix: None,
        not_after_unix: None,
        fingerprint_sha256,
    };

    let Some((0x30, cert_seq, _)) = read_tlv(der) else {
        return info;
    };
    let Some((0x30, mut tbs, _)) = read_tlv(cert_seq) else {
        return info;
    };

    // Optional [0] EXPLICIT version (tag 0xA0)
    if let Some((0xA0, _, rest)) = read_tlv(tbs) {
        tbs = rest;
    }
    // serialNumber (INTEGER)
    let Some((_, _, rest)) = read_tlv(tbs) else {
        return info;
    };
    // signature AlgorithmIdentifier (SEQUENCE)
    let Some((_, _, rest)) = read_tlv(rest) else {
        return info;
    };
    // issuer (Name SEQUENCE)
    let Some((0x30, issuer_val, rest)) = read_tlv(rest) else {
        return info;
    };
    info.issuer_cn = extract_cn(issuer_val);

    // validity (SEQUENCE { notBefore, notAfter })
    let Some((0x30, validity_val, rest)) = read_tlv(rest) else {
        return info;
    };
    if let Some((t1, v1, after_nb)) = read_tlv(validity_val) {
        info.not_before_unix = parse_asn1_time(t1, v1);
        if let Some((t2, v2, _)) = read_tlv(after_nb) {
            info.not_after_unix = parse_asn1_time(t2, v2);
        }
    }

    // subject (Name SEQUENCE)
    let Some((0x30, subject_val, rest)) = read_tlv(rest) else {
        return info;
    };
    info.subject_cn = extract_cn(subject_val);

    // subjectPublicKeyInfo (SEQUENCE)
    let Some((_, _, mut tail)) = read_tlv(rest) else {
        return info;
    };

    // Optional issuerUniqueID [1], subjectUniqueID [2], extensions [3] (0xA3)
    while let Some((tag, val, next)) = read_tlv(tail) {
        tail = next;
        if tag == 0xA3 {
            extract_san_dns(val, &mut info.san_dns);
            break;
        }
    }

    info
}
