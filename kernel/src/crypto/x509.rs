//! Minimal ASN.1 DER X.509 certificate metadata parser and hostname/validity verifier.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use crate::crypto::sha256;

/// Recognized X.509 outer signature algorithm OIDs.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum CertSigAlg {
    Ed25519,
    RsaPkcs1Sha256,
    RsaPssSha256,
    EcdsaP256Sha256,
    Unknown,
}

/// Parsed metadata and signature fields extracted from an X.509 DER certificate.
#[derive(Clone)]
pub struct X509Info {
    pub subject_cn: String,
    pub issuer_cn: String,
    pub san_dns: Vec<String>,
    pub not_before_unix: Option<i64>,
    pub not_after_unix: Option<i64>,
    pub fingerprint_sha256: String,
    pub pubkey_alg: String,
    pub ed25519_pubkey: Option<[u8; 32]>,
    pub rsa_pubkey: Option<(Vec<u8>, Vec<u8>)>,
    pub p256_pubkey: Option<[u8; 65]>,
    pub sig_alg: CertSigAlg,
    pub sig_alg_ed25519: bool,
    pub tbs_der: Vec<u8>,
    pub sig_bytes: Vec<u8>,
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

/// Reads one ASN.1 DER TLV returning `(tag, content_slice, remaining_slice, full_tlv_slice)`.
fn read_tlv_raw(data: &[u8]) -> Option<(u8, &[u8], &[u8], &[u8])> {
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
    let total = hdr_len.checked_add(len)?;
    if data.len() < total {
        return None;
    }
    Some((tag, &data[hdr_len..total], &data[total..], &data[..total]))
}

/// Reads one ASN.1 DER TLV returning `(tag, content_slice, remaining_slice)`.
fn read_tlv(data: &[u8]) -> Option<(u8, &[u8], &[u8])> {
    let (tag, val, rem, _) = read_tlv_raw(data)?;
    Some((tag, val, rem))
}

/// OID `2.5.4.3` (Common Name / CN).
const OID_CN: [u8; 3] = [0x55, 0x04, 0x03];
/// OID `2.5.29.17` (Subject Alternative Name / SAN).
const OID_SAN: [u8; 3] = [0x55, 0x1D, 0x11];
/// OID `1.3.101.112` (id-Ed25519).
const OID_ED25519: [u8; 3] = [0x2B, 0x65, 0x70];
/// OID `1.2.840.10045.2.1` (id-ecPublicKey).
const OID_EC_PUBKEY: [u8; 7] = [0x2A, 0x86, 0x48, 0xCE, 0x3D, 0x02, 0x01];
/// OID `1.2.840.10045.3.1.7` (prime256v1 / secp256r1).
const OID_PRIME256V1: [u8; 8] = [0x2A, 0x86, 0x48, 0xCE, 0x3D, 0x03, 0x01, 0x07];
/// OID `1.2.840.113549.1.1.1` (rsaEncryption).
const OID_RSA_ENC: [u8; 9] = [0x2A, 0x86, 0x48, 0x86, 0xF7, 0x0D, 0x01, 0x01, 0x01];
/// OID `1.2.840.113549.1.1.11` (sha256WithRSAEncryption).
const OID_SHA256_WITH_RSA: [u8; 9] = [0x2A, 0x86, 0x48, 0x86, 0xF7, 0x0D, 0x01, 0x01, 0x0B];
/// OID `1.2.840.113549.1.1.10` (id-RSASSA-PSS).
const OID_RSASSA_PSS: [u8; 9] = [0x2A, 0x86, 0x48, 0x86, 0xF7, 0x0D, 0x01, 0x01, 0x0A];
/// OID `1.2.840.10045.4.3.2` (ecdsa-with-SHA256).
const OID_ECDSA_SHA256: [u8; 8] = [0x2A, 0x86, 0x48, 0xCE, 0x3D, 0x04, 0x03, 0x02];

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

/// Parses an ASN.1 DER-encoded X.509 certificate, returning its fingerprint, SPKI, signature, and core fields.
pub fn parse_der(der: &[u8]) -> X509Info {
    let fingerprint_sha256 = sha256::hex(der);
    let mut info = X509Info {
        subject_cn: String::new(),
        issuer_cn: String::new(),
        san_dns: Vec::new(),
        not_before_unix: None,
        not_after_unix: None,
        fingerprint_sha256,
        pubkey_alg: String::from("Unknown"),
        ed25519_pubkey: None,
        rsa_pubkey: None,
        p256_pubkey: None,
        sig_alg: CertSigAlg::Unknown,
        sig_alg_ed25519: false,
        tbs_der: Vec::new(),
        sig_bytes: Vec::new(),
    };

    let Some((0x30, cert_seq, _)) = read_tlv(der) else {
        return info;
    };
    let Some((0x30, mut tbs, after_tbs, tbs_raw)) = read_tlv_raw(cert_seq) else {
        return info;
    };
    info.tbs_der.extend_from_slice(tbs_raw);

    // Outer signatureAlgorithm (SEQUENCE) + signatureValue (BIT STRING)
    if let Some((0x30, sig_alg_val, after_sig_alg)) = read_tlv(after_tbs) {
        if let Some((0x06, oid, _)) = read_tlv(sig_alg_val) {
            if oid == OID_ED25519 {
                info.sig_alg = CertSigAlg::Ed25519;
                info.sig_alg_ed25519 = true;
            } else if oid == OID_SHA256_WITH_RSA {
                info.sig_alg = CertSigAlg::RsaPkcs1Sha256;
            } else if oid == OID_RSASSA_PSS {
                info.sig_alg = CertSigAlg::RsaPssSha256;
            } else if oid == OID_ECDSA_SHA256 {
                info.sig_alg = CertSigAlg::EcdsaP256Sha256;
            }
        }
        if let Some((0x03, bit_str, _)) = read_tlv(after_sig_alg) {
            if bit_str.len() > 1 && bit_str[0] == 0 {
                info.sig_bytes.extend_from_slice(&bit_str[1..]);
            }
        }
    }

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

    // subjectPublicKeyInfo (SEQUENCE { AlgorithmIdentifier, BIT STRING })
    let Some((0x30, spki_val, mut tail)) = read_tlv(rest) else {
        return info;
    };
    if let Some((0x30, alg_seq, after_alg)) = read_tlv(spki_val) {
        if let Some((0x06, oid, alg_params)) = read_tlv(alg_seq) {
            if oid == OID_ED25519 {
                info.pubkey_alg = String::from("Ed25519");
                if let Some((0x03, bits, _)) = read_tlv(after_alg) {
                    if bits.len() == 33 && bits[0] == 0 {
                        let mut pk = [0u8; 32];
                        pk.copy_from_slice(&bits[1..33]);
                        info.ed25519_pubkey = Some(pk);
                    }
                }
            } else if oid == OID_EC_PUBKEY {
                let is_p256 = read_tlv(alg_params)
                    .map(|(t, poid, _)| t == 0x06 && poid == OID_PRIME256V1)
                    .unwrap_or(false);
                if is_p256 {
                    info.pubkey_alg = String::from("ECDSA-P256");
                    if let Some((0x03, bits, _)) = read_tlv(after_alg) {
                        if bits.len() == 66 && bits[0] == 0 && bits[1] == 0x04 {
                            let mut pk = [0u8; 65];
                            pk.copy_from_slice(&bits[1..66]);
                            info.p256_pubkey = Some(pk);
                        }
                    }
                } else {
                    info.pubkey_alg = String::from("ECDSA");
                }
            } else if oid == OID_RSA_ENC {
                info.pubkey_alg = String::from("RSA");
                if let Some((0x03, bits, _)) = read_tlv(after_alg) {
                    if bits.len() > 4 && bits[0] == 0 {
                        if let Some((0x30, rsa_seq, _)) = read_tlv(&bits[1..]) {
                            if let Some((0x02, n_raw, after_n)) = read_tlv(rsa_seq) {
                                if let Some((0x02, e_raw, _)) = read_tlv(after_n) {
                                    let n_trim = if n_raw.len() > 1 && n_raw[0] == 0 {
                                        &n_raw[1..]
                                    } else {
                                        n_raw
                                    };
                                    let e_trim = if e_raw.len() > 1 && e_raw[0] == 0 {
                                        &e_raw[1..]
                                    } else {
                                        e_raw
                                    };
                                    if !n_trim.is_empty() && !e_trim.is_empty() {
                                        let bit_len = (n_trim.len() - 1) * 8
                                            + (8 - n_trim[0].leading_zeros() as usize);
                                        info.pubkey_alg = format!("RSA-{}", bit_len);
                                        info.rsa_pubkey =
                                            Some((n_trim.to_vec(), e_trim.to_vec()));
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }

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
