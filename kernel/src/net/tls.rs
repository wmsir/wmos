//! Pure-Rust `#![no_std]` RFC 8446 TLS 1.3 client & HTTPS/1.1 transport with X.509 inspection and SHA-256 certificate pinning.

use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::arch::asm;
use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicBool, Ordering};

use crate::arch::{cpu, rtc};
use crate::crypto::ca;
use crate::crypto::ed25519;
use crate::crypto::hmac::{ct_eq, hkdf_expand_label, hkdf_extract, hmac_sha256};
use crate::crypto::p256;
use crate::crypto::rsa;
use crate::crypto::sha256::Sha256;
use crate::crypto::x509::{self, CertSigAlg, X509Info};
use crate::crypto::{aes_gcm, chacha20, csprng_fill, x25519};
use crate::fs;
use crate::net;
use crate::net::tcp::TcpStream;
use crate::serial_println;

const CIPHER_AES_128_GCM_SHA256: u16 = 0x1301;
const CIPHER_CHACHA20_POLY1305_SHA256: u16 = 0x1303;
const MAX_TLS_RECORD_LEN: usize = 16384 + 256;
const MAX_HTTPS_BODY_BYTES: usize = 512 * 1024;
const TLS_PINS_DISK_PATH: &str = "disk/tlspins.cfg";

const HRR_MAGIC_RANDOM: [u8; 32] = [
    0xCF, 0x21, 0xAD, 0x74, 0xE5, 0x9A, 0x61, 0x11, 0xBE, 0x1D, 0x8C, 0x02, 0x1E, 0x65, 0xB8, 0x91,
    0xC2, 0xA2, 0x11, 0x16, 0x7A, 0xBB, 0x8C, 0x5E, 0x07, 0x9E, 0x09, 0xE2, 0xC8, 0xA8, 0x33, 0x9C,
];

/// Negotiated TLS 1.3 AEAD cipher suite.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum TlsCipher {
    Aes128GcmSha256,
    ChaCha20Poly1305Sha256,
}

impl TlsCipher {
    pub const fn name(&self) -> &'static str {
        match self {
            Self::Aes128GcmSha256 => "TLS_AES_128_GCM_SHA256",
            Self::ChaCha20Poly1305Sha256 => "TLS_CHACHA20_POLY1305_SHA256",
        }
    }

    const fn key_len(&self) -> usize {
        match self {
            Self::Aes128GcmSha256 => 16,
            Self::ChaCha20Poly1305Sha256 => 32,
        }
    }
}

/// Classification of peer certificate trust established during the TLS 1.3 handshake.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum TrustLevel {
    Pinned,
    VerifiedCa,
    Tofu,
}

impl TrustLevel {
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::Pinned => "PINNED",
            Self::VerifiedCa => "CA-VERIFIED",
            Self::Tofu => "TOFU",
        }
    }
}

/// Summary metadata from a completed TLS 1.3 handshake.
#[derive(Clone)]
pub struct TlsSessionInfo {
    pub cipher: TlsCipher,
    pub cert: X509Info,
    pub chain_len: usize,
    pub hostname_match: bool,
    pub time_valid: bool,
    pub pin_matched: Option<bool>,
    pub trust_level: TrustLevel,
    pub trusted_ca: Option<String>,
    pub ed25519_sig_ok: bool,
    pub cert_verify_ed25519_ok: bool,
    pub ca_sig_ok: bool,
    pub cert_verify_ok: bool,
    pub sig_alg: &'static str,
}

/// Complete HTTPS/1.1 response with TLS 1.3 security metadata.
pub struct HttpsResponse {
    pub status: u16,
    pub body: Vec<u8>,
    pub tls: TlsSessionInfo,
    pub final_url: String,
}

struct PinStoreLock {
    locked: AtomicBool,
    pins: UnsafeCell<Option<BTreeMap<String, String>>>,
}

unsafe impl Sync for PinStoreLock {}

static PIN_STORE: PinStoreLock = PinStoreLock {
    locked: AtomicBool::new(false),
    pins: UnsafeCell::new(None),
};

struct PinGuard<'a> {
    lock: &'a PinStoreLock,
    saved_if: bool,
}

impl<'a> PinGuard<'a> {
    fn acquire(lock: &'a PinStoreLock) -> Self {
        let rflags: u64;
        unsafe {
            asm!("pushfq", "pop {}", out(reg) rflags, options(nomem, preserves_flags));
        }
        let saved_if = (rflags & 0x200) != 0;
        cpu::cli();
        while lock
            .locked
            .compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            core::hint::spin_loop();
        }
        Self { lock, saved_if }
    }

    fn map_mut(&mut self) -> &mut BTreeMap<String, String> {
        let slot = unsafe { &mut *self.lock.pins.get() };
        slot.get_or_insert_with(BTreeMap::new)
    }
}

impl Drop for PinGuard<'_> {
    fn drop(&mut self) {
        self.lock.locked.store(false, Ordering::Release);
        if self.saved_if {
            cpu::sti();
        }
    }
}

/// Loads persisted host SHA-256 certificate pins from `/disk/tlspins.cfg`.
pub fn load_pins_from_disk() {
    let Some(bytes) = fs::read(TLS_PINS_DISK_PATH) else {
        return;
    };
    let text = String::from_utf8_lossy(&bytes);
    let mut g = PinGuard::acquire(&PIN_STORE);
    let map = g.map_mut();
    for line in text.lines() {
        let t = line.trim();
        if t.is_empty() || t.starts_with('#') {
            continue;
        }
        if let Some((host, fp)) = t.split_once('=') {
            let h = host.trim().to_ascii_lowercase();
            let f = fp.trim().to_ascii_lowercase();
            if !h.is_empty() && f.len() == 64 && f.bytes().all(|b| b.is_ascii_hexdigit()) {
                map.insert(h, f);
            }
        }
    }
}

fn save_pins_to_disk(entries: &[(String, String)]) {
    if !fs::is_disk_mounted() || fs::is_disk_readonly() {
        return;
    }
    let mut out = String::from("# WMOS TLS 1.3 SHA-256 Certificate Pins\n");
    for (h, f) in entries {
        out.push_str(h);
        out.push('=');
        out.push_str(f);
        out.push('\n');
    }
    let _ = fs::write(TLS_PINS_DISK_PATH, out.as_bytes());
}

/// Pins a host to an expected 64-hex SHA-256 leaf certificate fingerprint.
pub fn set_pin(host: &str, sha256_hex: &str) -> Result<(), &'static str> {
    let h = host.trim().to_ascii_lowercase();
    let f = sha256_hex.trim().to_ascii_lowercase();
    if h.is_empty() || f.len() != 64 || !f.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("Usage: tls pin <host> <64-hex-sha256>");
    }
    let snapshot: Vec<(String, String)> = {
        let mut g = PinGuard::acquire(&PIN_STORE);
        let map = g.map_mut();
        map.insert(h.clone(), f.clone());
        map.iter().map(|(k, v)| (k.clone(), v.clone())).collect()
    };
    save_pins_to_disk(&snapshot);
    serial_println!("[wmos] tls pin set host={} sha256={}", h, &f[..16]);
    Ok(())
}

/// Removes a certificate SHA-256 pin for `host`.
pub fn remove_pin(host: &str) -> bool {
    let h = host.trim().to_ascii_lowercase();
    let (removed, snapshot) = {
        let mut g = PinGuard::acquire(&PIN_STORE);
        let map = g.map_mut();
        let r = map.remove(&h).is_some();
        let snap: Vec<(String, String)> = map.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
        (r, snap)
    };
    if removed {
        save_pins_to_disk(&snapshot);
    }
    removed
}

/// Lists all active TLS certificate pins as `(host, sha256_hex)`.
pub fn list_pins() -> Vec<(String, String)> {
    let mut g = PinGuard::acquire(&PIN_STORE);
    g.map_mut()
        .iter()
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect()
}

fn lookup_pin(host: &str) -> Option<String> {
    let h = host.trim().to_ascii_lowercase();
    let mut g = PinGuard::acquire(&PIN_STORE);
    g.map_mut().get(&h).cloned()
}

struct TrafficKeys {
    cipher: TlsCipher,
    key: [u8; 32],
    iv: [u8; 12],
    seq: u64,
}

impl TrafficKeys {
    fn from_secret(cipher: TlsCipher, secret: &[u8; 32]) -> Self {
        let k_vec = hkdf_expand_label(secret, b"key", &[], cipher.key_len());
        let iv_vec = hkdf_expand_label(secret, b"iv", &[], 12);
        let mut key = [0u8; 32];
        key[..k_vec.len()].copy_from_slice(&k_vec);
        let mut iv = [0u8; 12];
        iv.copy_from_slice(&iv_vec[..12]);
        Self {
            cipher,
            key,
            iv,
            seq: 0,
        }
    }

    fn nonce(&self) -> [u8; 12] {
        let mut n = self.iv;
        let seq_be = self.seq.to_be_bytes();
        for i in 0..8 {
            n[4 + i] ^= seq_be[i];
        }
        n
    }

    fn encrypt_record(&mut self, inner_type: u8, payload: &[u8]) -> Vec<u8> {
        let mut pt = Vec::with_capacity(payload.len() + 1);
        pt.extend_from_slice(payload);
        pt.push(inner_type);

        let ct_total_len = pt.len() + 16;
        let hdr = [
            0x17u8,
            0x03,
            0x03,
            ((ct_total_len >> 8) & 0xFF) as u8,
            (ct_total_len & 0xFF) as u8,
        ];
        let nonce = self.nonce();
        let ct = match self.cipher {
            TlsCipher::ChaCha20Poly1305Sha256 => chacha20::seal(&self.key, &nonce, &hdr, &pt),
            TlsCipher::Aes128GcmSha256 => {
                let mut k16 = [0u8; 16];
                k16.copy_from_slice(&self.key[..16]);
                aes_gcm::seal(&k16, &nonce, &hdr, &pt)
            }
        };
        self.seq = self.seq.wrapping_add(1);

        let mut rec = Vec::with_capacity(5 + ct.len());
        rec.extend_from_slice(&hdr);
        rec.extend_from_slice(&ct);
        rec
    }

    fn decrypt_record(&mut self, hdr: &[u8; 5], ct: &[u8]) -> Result<(u8, Vec<u8>), &'static str> {
        let nonce = self.nonce();
        let mut pt = match self.cipher {
            TlsCipher::ChaCha20Poly1305Sha256 => chacha20::open(&self.key, &nonce, hdr, ct)?,
            TlsCipher::Aes128GcmSha256 => {
                let mut k16 = [0u8; 16];
                k16.copy_from_slice(&self.key[..16]);
                aes_gcm::open(&k16, &nonce, hdr, ct)?
            }
        };
        self.seq = self.seq.wrapping_add(1);

        while pt.last() == Some(&0) {
            pt.pop();
        }
        let inner_type = pt.pop().ok_or("Empty TLS 1.3 inner plaintext")?;
        Ok((inner_type, pt))
    }
}

fn is_ipv4_literal(host: &str) -> bool {
    let mut parts = 0usize;
    for seg in host.split('.') {
        if seg.is_empty() || seg.len() > 3 || !seg.bytes().all(|b| b.is_ascii_digit()) {
            return false;
        }
        if seg.parse::<u8>().is_err() {
            return false;
        }
        parts += 1;
    }
    parts == 4
}

fn build_client_hello(host: &str, client_pub: &[u8; 32]) -> Vec<u8> {
    let mut random = [0u8; 32];
    let mut session_id = [0u8; 32];
    csprng_fill(&mut random);
    csprng_fill(&mut session_id);

    let mut exts = Vec::with_capacity(128);

    // 1. SNI (0x0000) for domain names (RFC 6066 forbids raw IPv4 literals in SNI)
    if !host.is_empty() && !is_ipv4_literal(host) {
        let hbytes = host.as_bytes();
        let list_len = 1 + 2 + hbytes.len();
        let ext_len = 2 + list_len;
        exts.extend_from_slice(&0x0000u16.to_be_bytes());
        exts.extend_from_slice(&(ext_len as u16).to_be_bytes());
        exts.extend_from_slice(&(list_len as u16).to_be_bytes());
        exts.push(0x00); // host_name
        exts.extend_from_slice(&(hbytes.len() as u16).to_be_bytes());
        exts.extend_from_slice(hbytes);
    }

    // 2. supported_versions (0x002B): TLS 1.3 (0x0304)
    exts.extend_from_slice(&[0x00, 0x2B, 0x00, 0x03, 0x02, 0x03, 0x04]);

    // 3. supported_groups (0x000A): x25519 (0x001D)
    exts.extend_from_slice(&[0x00, 0x0A, 0x00, 0x04, 0x00, 0x02, 0x00, 0x1D]);

    // 4. signature_algorithms (0x000D)
    exts.extend_from_slice(&[
        0x00, 0x0D, 0x00, 0x0E, 0x00, 0x0C, 0x04, 0x03, // ecdsa_secp256r1_sha256
        0x08, 0x04, // rsa_pss_rsae_sha256
        0x04, 0x01, // rsa_pkcs1_sha256
        0x08, 0x07, // ed25519
        0x05, 0x03, // ecdsa_secp384r1_sha384
        0x08, 0x05, // rsa_pss_rsae_sha384
    ]);

    // 5. key_share (0x0033): X25519 32-byte public key
    exts.extend_from_slice(&[0x00, 0x33, 0x00, 0x26, 0x00, 0x24, 0x00, 0x1D, 0x00, 0x20]);
    exts.extend_from_slice(client_pub);

    let mut body = Vec::with_capacity(256);
    body.extend_from_slice(&[0x03, 0x03]); // legacy_version TLS 1.2
    body.extend_from_slice(&random);
    body.push(32); // legacy_session_id len
    body.extend_from_slice(&session_id);
    // Cipher suites: ChaCha20-Poly1305-SHA256 & AES-128-GCM-SHA256
    body.extend_from_slice(&[0x00, 0x04, 0x13, 0x03, 0x13, 0x01]);
    body.extend_from_slice(&[0x01, 0x00]); // legacy_compression_methods = null
    body.extend_from_slice(&(exts.len() as u16).to_be_bytes());
    body.extend_from_slice(&exts);

    // Handshake message: type=0x01 (ClientHello) + 24-bit length + body
    let blen = body.len();
    let mut hs = Vec::with_capacity(4 + blen);
    hs.push(0x01);
    hs.push(((blen >> 16) & 0xFF) as u8);
    hs.push(((blen >> 8) & 0xFF) as u8);
    hs.push((blen & 0xFF) as u8);
    hs.extend_from_slice(&body);
    hs
}

fn parse_server_hello(body: &[u8]) -> Result<(TlsCipher, [u8; 32]), &'static str> {
    if body.len() < 38 {
        return Err("TLS ServerHello truncated");
    }
    if body[2..34] == HRR_MAGIC_RANDOM {
        return Err("TLS ServerHello requested unsupported HelloRetryRequest group");
    }
    let sid_len = body[34] as usize;
    let mut off = 35 + sid_len;
    if body.len() < off + 5 {
        return Err("TLS ServerHello malformed");
    }
    let cs_id = u16::from_be_bytes([body[off], body[off + 1]]);
    let cipher = match cs_id {
        CIPHER_AES_128_GCM_SHA256 => TlsCipher::Aes128GcmSha256,
        CIPHER_CHACHA20_POLY1305_SHA256 => TlsCipher::ChaCha20Poly1305Sha256,
        _ => return Err("TLS server selected unsupported cipher suite"),
    };
    off += 3; // cipher(2) + compression(1)

    let ext_total = u16::from_be_bytes([body[off], body[off + 1]]) as usize;
    off += 2;
    if body.len() < off + ext_total {
        return Err("TLS ServerHello extensions truncated");
    }
    let ext_end = off + ext_total;

    let mut is_tls13 = false;
    let mut server_pub: Option<[u8; 32]> = None;

    while off + 4 <= ext_end {
        let etype = u16::from_be_bytes([body[off], body[off + 1]]);
        let elen = u16::from_be_bytes([body[off + 2], body[off + 3]]) as usize;
        off += 4;
        if off + elen > ext_end {
            break;
        }
        let edata = &body[off..off + elen];
        off += elen;

        if etype == 0x002B && edata.len() == 2 && edata == [0x03, 0x04] {
            is_tls13 = true;
        } else if etype == 0x0033 && edata.len() >= 36 {
            let group = u16::from_be_bytes([edata[0], edata[1]]);
            let klen = u16::from_be_bytes([edata[2], edata[3]]) as usize;
            if group == 0x001D && klen == 32 && edata.len() >= 36 {
                let mut pk = [0u8; 32];
                pk.copy_from_slice(&edata[4..36]);
                server_pub = Some(pk);
            }
        }
    }

    if !is_tls13 {
        return Err("Remote server did not negotiate TLS 1.3");
    }
    let pk = server_pub.ok_or("TLS ServerHello missing X25519 key_share")?;
    Ok((cipher, pk))
}

fn parse_certificate_chain(body: &[u8]) -> Vec<X509Info> {
    let mut chain = Vec::new();
    if body.len() < 4 {
        return chain;
    }
    let ctx_len = body[0] as usize;
    let mut off = 1 + ctx_len;
    if body.len() < off + 3 {
        return chain;
    }
    let list_len =
        ((body[off] as usize) << 16) | ((body[off + 1] as usize) << 8) | (body[off + 2] as usize);
    off += 3;
    let list_end = (off + list_len).min(body.len());

    while off + 3 <= list_end && chain.len() < 6 {
        let cert_len =
            ((body[off] as usize) << 16) | ((body[off + 1] as usize) << 8) | (body[off + 2] as usize);
        off += 3;
        if cert_len == 0 || off + cert_len > list_end {
            break;
        }
        chain.push(x509::parse_der(&body[off..off + cert_len]));
        off += cert_len;
        if off + 2 > list_end {
            break;
        }
        let ext_len = u16::from_be_bytes([body[off], body[off + 1]]) as usize;
        off += 2;
        if off + ext_len > list_end {
            break;
        }
        off += ext_len;
    }
    chain
}

/// Verifies RFC 8446 §4.4.3 server `CertificateVerify` for Ed25519, RSA-PSS-SHA256, RSA-PKCS1-SHA256, and ECDSA-P256-SHA256.
/// Returns `Ok((verified, alg_name, is_ed25519))`, or `Err(...)` if a supported signature fails cryptographic verification.
fn verify_tls13_cert_verify(
    leaf: &X509Info,
    transcript_hash: &[u8; 32],
    cv_body: &[u8],
) -> Result<(bool, &'static str, bool), &'static str> {
    if cv_body.len() < 4 {
        return Ok((false, "none", false));
    }
    let alg = u16::from_be_bytes([cv_body[0], cv_body[1]]);
    let sig_len = u16::from_be_bytes([cv_body[2], cv_body[3]]) as usize;
    if cv_body.len() < 4 + sig_len || sig_len == 0 {
        return Ok((false, "none", false));
    }
    let sig_slice = &cv_body[4..4 + sig_len];

    // RFC 8446 §4.4.3 server CertificateVerify signed content
    let mut content = Vec::with_capacity(64 + 34 + 32);
    for _ in 0..64 {
        content.push(0x20);
    }
    content.extend_from_slice(b"TLS 1.3, server CertificateVerify\0");
    content.extend_from_slice(transcript_hash);

    match alg {
        // ed25519
        0x0807 => {
            if sig_len != 64 {
                return Err("TLS 1.3 Ed25519 CertificateVerify length invalid");
            }
            let Some(pk) = leaf.ed25519_pubkey else {
                return Ok((false, "ed25519", false));
            };
            let mut sig = [0u8; 64];
            sig.copy_from_slice(sig_slice);
            if !ed25519::verify(&pk, &content, &sig) {
                return Err("TLS 1.3 Ed25519 CertificateVerify signature invalid");
            }
            Ok((true, "ed25519", true))
        }
        // rsa_pss_rsae_sha256 (0x0804) / rsa_pss_pss_sha256 (0x0809)
        0x0804 | 0x0809 => {
            let Some((ref n, ref e)) = leaf.rsa_pubkey else {
                return Ok((false, "rsa-pss-sha256", false));
            };
            if !rsa::verify_pss_sha256(n, e, &content, sig_slice) {
                return Err("TLS 1.3 RSA-PSS-SHA256 CertificateVerify signature invalid");
            }
            Ok((true, "rsa-pss-sha256", false))
        }
        // rsa_pkcs1_sha256 (0x0401)
        0x0401 => {
            let Some((ref n, ref e)) = leaf.rsa_pubkey else {
                return Ok((false, "rsa-pkcs1-sha256", false));
            };
            if !rsa::verify_pkcs1v15_sha256(n, e, &content, sig_slice) {
                return Err("TLS 1.3 RSA-PKCS1-SHA256 CertificateVerify signature invalid");
            }
            Ok((true, "rsa-pkcs1-sha256", false))
        }
        // ecdsa_secp256r1_sha256 (0x0403)
        0x0403 => {
            let Some(ref pk) = leaf.p256_pubkey else {
                return Ok((false, "ecdsa-p256-sha256", false));
            };
            if !p256::verify_ecdsa_sha256(pk, &content, sig_slice) {
                return Err("TLS 1.3 ECDSA-P256-SHA256 CertificateVerify signature invalid");
            }
            Ok((true, "ecdsa-p256-sha256", false))
        }
        _ => Ok((false, "other", false)),
    }
}

fn read_tls_record(stream: &mut TcpStream, timeout_ticks: u64) -> Result<([u8; 5], Vec<u8>), &'static str> {
    let hdr_vec = stream.recv_exact(5, timeout_ticks)?;
    let mut hdr = [0u8; 5];
    hdr.copy_from_slice(&hdr_vec[..5]);
    let rec_len = u16::from_be_bytes([hdr[3], hdr[4]]) as usize;
    if rec_len > MAX_TLS_RECORD_LEN {
        return Err("TLS record length exceeds RFC 8446 maximum");
    }
    let body = if rec_len == 0 {
        Vec::new()
    } else {
        stream.recv_exact(rec_len, timeout_ticks)?
    };
    Ok((hdr, body))
}

/// Active RFC 8446 TLS 1.3 encrypted connection over [`TcpStream`].
pub struct TlsStream {
    tcp: TcpStream,
    client_app: TrafficKeys,
    server_app: TrafficKeys,
    pub info: TlsSessionInfo,
    peer_closed: bool,
}

impl TlsStream {
    /// Connects to `ip:port` and performs a complete RFC 8446 TLS 1.3 handshake for `host`.
    pub fn connect(ip: [u8; 4], port: u16, host: &str) -> Result<Self, &'static str> {
        let mut tcp = TcpStream::connect(ip, port)?;

        let mut client_priv = [0u8; 32];
        csprng_fill(&mut client_priv);
        let client_pub = x25519::x25519_base(&client_priv);

        let ch_hs = build_client_hello(host, &client_pub);
        let mut transcript = Sha256::new();
        transcript.update(&ch_hs);

        // Send ClientHello inside TLS 1.0 legacy record header (RFC 8446 §5.1)
        let mut ch_rec = Vec::with_capacity(5 + ch_hs.len());
        ch_rec.push(0x16);
        ch_rec.push(0x03);
        ch_rec.push(0x01);
        ch_rec.extend_from_slice(&(ch_hs.len() as u16).to_be_bytes());
        ch_rec.extend_from_slice(&ch_hs);
        tcp.send_all(&ch_rec)?;

        // Receive ServerHello
        let mut hs_buf = Vec::new();
        let (cipher, server_pub) = loop {
            let (hdr, body) = read_tls_record(&mut tcp, 300)?;
            if hdr[0] == 0x15 {
                tcp.close();
                return Err("TLS server sent fatal alert before ServerHello");
            }
            if hdr[0] == 0x14 {
                continue;
            }
            if hdr[0] != 0x16 {
                tcp.close();
                return Err("Unexpected TLS record type before ServerHello");
            }
            hs_buf.extend_from_slice(&body);
            if hs_buf.len() >= 4 {
                let msg_type = hs_buf[0];
                let msg_len =
                    ((hs_buf[1] as usize) << 16) | ((hs_buf[2] as usize) << 8) | (hs_buf[3] as usize);
                if hs_buf.len() >= 4 + msg_len {
                    let msg_bytes: Vec<u8> = hs_buf.drain(..4 + msg_len).collect();
                    if msg_type != 0x02 {
                        tcp.close();
                        return Err("Expected TLS ServerHello message");
                    }
                    let parsed = parse_server_hello(&msg_bytes[4..])?;
                    transcript.update(&msg_bytes);
                    break parsed;
                }
            }
        };

        // RFC 8446 §7.1 Handshake Key Schedule
        let shared_secret = x25519::x25519(&client_priv, &server_pub);
        if shared_secret == [0u8; 32] {
            tcp.close();
            return Err("Invalid all-zero X25519 shared secret");
        }

        let zeros = [0u8; 32];
        let empty_hash = Sha256::new().finalize();
        let early_secret = hkdf_extract(&zeros, &zeros);
        let derived_1_vec = hkdf_expand_label(&early_secret, b"derived", &empty_hash, 32);
        let mut derived_1 = [0u8; 32];
        derived_1.copy_from_slice(&derived_1_vec[..32]);
        let handshake_secret = hkdf_extract(&derived_1, &shared_secret);

        let t_sh = transcript.clone().finalize();
        let c_hs_vec = hkdf_expand_label(&handshake_secret, b"c hs traffic", &t_sh, 32);
        let s_hs_vec = hkdf_expand_label(&handshake_secret, b"s hs traffic", &t_sh, 32);
        let mut c_hs_secret = [0u8; 32];
        let mut s_hs_secret = [0u8; 32];
        c_hs_secret.copy_from_slice(&c_hs_vec[..32]);
        s_hs_secret.copy_from_slice(&s_hs_vec[..32]);

        let mut c_hs_keys = TrafficKeys::from_secret(cipher, &c_hs_secret);
        let mut s_hs_keys = TrafficKeys::from_secret(cipher, &s_hs_secret);

        let s_fin_key_vec = hkdf_expand_label(&s_hs_secret, b"finished", &[], 32);
        let mut s_fin_key = [0u8; 32];
        s_fin_key.copy_from_slice(&s_fin_key_vec[..32]);

        // Receive encrypted server handshake flight (EncryptedExtensions, Certificate, CertificateVerify, Finished)
        let mut enc_hs_buf = Vec::new();
        let mut cert_chain: Vec<X509Info> = Vec::new();
        let mut cert_verify_ed25519_ok = false;
        let mut cert_verify_ok = false;
        let mut cv_sig_alg: &'static str = "none";
        let mut got_server_finished = false;

        while !got_server_finished {
            let (hdr, body) = read_tls_record(&mut tcp, 300)?;
            if hdr[0] == 0x14 {
                continue; // Middlebox ChangeCipherSpec
            }
            if hdr[0] == 0x15 {
                tcp.close();
                return Err("TLS server sent alert during handshake");
            }
            if hdr[0] != 0x17 {
                tcp.close();
                return Err("Unexpected plaintext record during encrypted TLS handshake");
            }
            let (inner_type, inner_data) = s_hs_keys.decrypt_record(&hdr, &body)?;
            if inner_type == 0x15 {
                tcp.close();
                return Err("TLS server sent encrypted fatal alert");
            }
            if inner_type != 0x16 {
                continue;
            }
            enc_hs_buf.extend_from_slice(&inner_data);

            while enc_hs_buf.len() >= 4 {
                let msg_type = enc_hs_buf[0];
                let msg_len = ((enc_hs_buf[1] as usize) << 16)
                    | ((enc_hs_buf[2] as usize) << 8)
                    | (enc_hs_buf[3] as usize);
                if enc_hs_buf.len() < 4 + msg_len {
                    break;
                }
                let msg_bytes: Vec<u8> = enc_hs_buf.drain(..4 + msg_len).collect();

                if msg_type == 0x0B {
                    cert_chain = parse_certificate_chain(&msg_bytes[4..]);
                    transcript.update(&msg_bytes);
                } else if msg_type == 0x0F {
                    if let Some(leaf) = cert_chain.first() {
                        let t_before_cv = transcript.clone().finalize();
                        match verify_tls13_cert_verify(leaf, &t_before_cv, &msg_bytes[4..]) {
                            Ok((ok, alg_name, is_ed)) => {
                                cert_verify_ok = ok;
                                cv_sig_alg = alg_name;
                                cert_verify_ed25519_ok = ok && is_ed;
                            }
                            Err(e) => {
                                tcp.close();
                                return Err(e);
                            }
                        }
                    }
                    transcript.update(&msg_bytes);
                } else if msg_type == 0x14 {
                    if msg_len != 32 {
                        tcp.close();
                        return Err("Malformed TLS server Finished verify_data");
                    }
                    let t_before_fin = transcript.clone().finalize();
                    let expected = hmac_sha256(&s_fin_key, &t_before_fin);
                    if !ct_eq(&expected, &msg_bytes[4..36]) {
                        tcp.close();
                        return Err("TLS server Finished MAC verification failed");
                    }
                    transcript.update(&msg_bytes);
                    got_server_finished = true;
                    break;
                } else {
                    transcript.update(&msg_bytes);
                }
            }
        }

        let chain_trust = ca::verify_chain(&cert_chain);
        let chain_len = chain_trust.chain_len;
        let cert = cert_chain.into_iter().next().unwrap_or_else(|| X509Info {
            subject_cn: String::from("(none)"),
            issuer_cn: String::from("(none)"),
            san_dns: Vec::new(),
            not_before_unix: None,
            not_after_unix: None,
            fingerprint_sha256: String::new(),
            pubkey_alg: String::from("Unknown"),
            ed25519_pubkey: None,
            rsa_pubkey: None,
            p256_pubkey: None,
            sig_alg: CertSigAlg::Unknown,
            sig_alg_ed25519: false,
            tbs_der: Vec::new(),
            sig_bytes: Vec::new(),
        });

        let pin_matched = if let Some(expected_pin) = lookup_pin(host) {
            let ok = cert.fingerprint_sha256.eq_ignore_ascii_case(&expected_pin);
            if !ok {
                tcp.close();
                return Err("TLS certificate SHA-256 pin mismatch");
            }
            Some(true)
        } else {
            None
        };

        let trust_level = if chain_trust.revoked || chain_trust.expired {
            TrustLevel::Tofu
        } else if pin_matched == Some(true) {
            TrustLevel::Pinned
        } else if chain_trust.trusted {
            TrustLevel::VerifiedCa
        } else {
            TrustLevel::Tofu
        };

        // Derive Application Traffic Keys (RFC 8446 §7.1)
        let t_sf = transcript.clone().finalize();
        let derived_2_vec = hkdf_expand_label(&handshake_secret, b"derived", &empty_hash, 32);
        let mut derived_2 = [0u8; 32];
        derived_2.copy_from_slice(&derived_2_vec[..32]);
        let master_secret = hkdf_extract(&derived_2, &zeros);

        let c_ap_vec = hkdf_expand_label(&master_secret, b"c ap traffic", &t_sf, 32);
        let s_ap_vec = hkdf_expand_label(&master_secret, b"s ap traffic", &t_sf, 32);
        let mut c_ap_secret = [0u8; 32];
        let mut s_ap_secret = [0u8; 32];
        c_ap_secret.copy_from_slice(&c_ap_vec[..32]);
        s_ap_secret.copy_from_slice(&s_ap_vec[..32]);

        let client_app = TrafficKeys::from_secret(cipher, &c_ap_secret);
        let server_app = TrafficKeys::from_secret(cipher, &s_ap_secret);

        // Send dummy middlebox ChangeCipherSpec + encrypted Client Finished
        let _ = tcp.send_all(&[0x14, 0x03, 0x03, 0x00, 0x01, 0x01]);
        let c_fin_key_vec = hkdf_expand_label(&c_hs_secret, b"finished", &[], 32);
        let mut c_fin_key = [0u8; 32];
        c_fin_key.copy_from_slice(&c_fin_key_vec[..32]);
        let c_verify = hmac_sha256(&c_fin_key, &t_sf);

        let mut c_fin_msg = Vec::with_capacity(36);
        c_fin_msg.extend_from_slice(&[0x14, 0x00, 0x00, 0x20]);
        c_fin_msg.extend_from_slice(&c_verify);
        let c_fin_rec = c_hs_keys.encrypt_record(0x16, &c_fin_msg);
        tcp.send_all(&c_fin_rec)?;

        let hostname_match = cert.matches_hostname(host);
        let time_valid = cert.is_valid_at(rtc::unix_timestamp());

        let sig_alg = if cv_sig_alg != "none" {
            cv_sig_alg
        } else {
            chain_trust.sig_alg
        };

        serial_println!(
            "[wmos] tls13 handshake ok host={} cipher={} cn={} trust={} chain={} ed25519_ca={} ed25519_cv={} fp={} ca_sig={} cv_sig={} sig_alg={}",
            host,
            cipher.name(),
            if cert.subject_cn.is_empty() { "-" } else { cert.subject_cn.as_str() },
            trust_level.as_str(),
            chain_len,
            chain_trust.sig_verified_ed25519,
            cert_verify_ed25519_ok,
            if cert.fingerprint_sha256.len() >= 16 {
                &cert.fingerprint_sha256[..16]
            } else {
                "-"
            },
            chain_trust.sig_verified,
            cert_verify_ok,
            sig_alg
        );

        Ok(Self {
            tcp,
            client_app,
            server_app,
            info: TlsSessionInfo {
                cipher,
                cert,
                chain_len,
                hostname_match,
                time_valid,
                pin_matched,
                trust_level,
                trusted_ca: chain_trust.matched_ca,
                ed25519_sig_ok: chain_trust.sig_verified_ed25519,
                cert_verify_ed25519_ok,
                ca_sig_ok: chain_trust.sig_verified,
                cert_verify_ok,
                sig_alg,
            },
            peer_closed: false,
        })
    }

    /// Sends encrypted application data over the active TLS 1.3 tunnel.
    pub fn write_all(&mut self, data: &[u8]) -> Result<(), &'static str> {
        let mut off = 0usize;
        while off < data.len() {
            let chunk = (data.len() - off).min(16384);
            let rec = self.client_app.encrypt_record(0x17, &data[off..off + chunk]);
            self.tcp.send_all(&rec)?;
            off += chunk;
        }
        Ok(())
    }

    /// Reads encrypted application data until TLS `close_notify`, TCP EOF, or `max_bytes`.
    pub fn read_to_end(&mut self, max_bytes: usize, timeout_ticks: u64) -> Vec<u8> {
        let mut out = Vec::new();
        while !self.peer_closed && out.len() < max_bytes {
            let Ok((hdr, body)) = read_tls_record(&mut self.tcp, timeout_ticks) else {
                break;
            };
            if hdr[0] == 0x14 {
                continue;
            }
            if hdr[0] == 0x15 {
                self.peer_closed = true;
                break;
            }
            if hdr[0] != 0x17 {
                break;
            }
            let Ok((inner_type, inner_data)) = self.server_app.decrypt_record(&hdr, &body) else {
                break;
            };
            match inner_type {
                0x17 => {
                    let take = (max_bytes - out.len()).min(inner_data.len());
                    out.extend_from_slice(&inner_data[..take]);
                }
                0x16 => {
                    // Post-handshake messages such as NewSessionTicket (0x04)
                }
                0x15 => {
                    self.peer_closed = true;
                    break;
                }
                _ => {}
            }
        }
        out
    }

    /// Sends encrypted TLS `close_notify` alert and tears down TCP cleanly.
    pub fn close(&mut self) {
        let alert = self.client_app.encrypt_record(0x15, &[1, 0]);
        let _ = self.tcp.send_all(&alert);
        self.tcp.close();
    }
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || haystack.len() < needle.len() {
        return None;
    }
    haystack.windows(needle.len()).position(|w| w == needle)
}

fn decode_chunked(raw: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut pos = 0usize;
    while pos < raw.len() {
        let Some(crlf) = find_subslice(&raw[pos..], b"\r\n") else {
            break;
        };
        let len_str = String::from_utf8_lossy(&raw[pos..pos + crlf]);
        let hex_part = len_str.split(';').next().unwrap_or("").trim();
        let Ok(chunk_len) = usize::from_str_radix(hex_part, 16) else {
            break;
        };
        pos += crlf + 2;
        if chunk_len == 0 {
            break;
        }
        let end = (pos + chunk_len).min(raw.len());
        out.extend_from_slice(&raw[pos..end]);
        pos = (end + 2).min(raw.len());
    }
    out
}

/// Inspects a TLS 1.3 server endpoint without issuing an HTTP request.
pub fn inspect_endpoint(host: &str, port: u16) -> Result<TlsSessionInfo, &'static str> {
    let (_, ip, _) = net::resolve_host(host)?;
    let mut tls = TlsStream::connect(ip, port, host)?;
    let info = tls.info.clone();
    tls.close();
    Ok(info)
}

/// Performs an HTTP/1.1 GET over RFC 8446 TLS 1.3 (`https://`), supporting chunked bodies and up to 3 redirects.
pub fn https_get_with_meta(
    initial_host: &str,
    initial_port: u16,
    initial_path: &str,
) -> Result<HttpsResponse, &'static str> {
    let mut host = String::from(initial_host);
    let mut port = initial_port;
    let mut path = if initial_path.starts_with('/') {
        String::from(initial_path)
    } else {
        format!("/{}", initial_path)
    };

    for _hop in 0..4 {
        let (_, ip, _) = net::resolve_host(&host)?;
        let mut tls = TlsStream::connect(ip, port, &host)?;

        let host_hdr = if port == 443 {
            host.clone()
        } else {
            format!("{}:{}", host, port)
        };
        let cookie_line = match net::cookie::header_for_host(&host) {
            Some(c) => format!("Cookie: {}\r\n", c),
            None => String::new(),
        };
        let req = format!(
            "GET {} HTTP/1.1\r\nHost: {}\r\nUser-Agent: WMOS-Chrome/33.0 (MiniHTML+CSS v3; QuickJS ES2023; Full WebPKI TLS 1.3)\r\nAccept: text/html,application/json,*/*\r\nAccept-Encoding: gzip, identity\r\n{}Connection: close\r\n\r\n",
            path, host_hdr, cookie_line
        );
        tls.write_all(req.as_bytes())?;

        let raw = tls.read_to_end(MAX_HTTPS_BODY_BYTES, 280);
        let tls_info = tls.info.clone();
        tls.close();

        let Some(hdr_end) = find_subslice(&raw, b"\r\n\r\n") else {
            return Err("Invalid HTTPS response (missing header delimiter)");
        };
        let hdr_text = String::from_utf8_lossy(&raw[..hdr_end]);
        net::cookie::store_from_headers(&host, &hdr_text);
        let mut lines = hdr_text.lines();
        let status_line = lines.next().unwrap_or("");
        let status: u16 = status_line
            .split_whitespace()
            .nth(1)
            .and_then(|s| s.parse().ok())
            .unwrap_or(0);

        let mut is_chunked = false;
        let mut is_gzip = false;
        let mut location: Option<String> = None;

        for line in lines {
            if let Some((k, v)) = line.split_once(':') {
                let kl = k.trim().to_ascii_lowercase();
                let vt = v.trim();
                if kl == "transfer-encoding" && vt.to_ascii_lowercase().contains("chunked") {
                    is_chunked = true;
                } else if kl == "content-encoding" && vt.to_ascii_lowercase().contains("gzip") {
                    is_gzip = true;
                } else if kl == "location" {
                    location = Some(String::from(vt));
                }
            }
        }

        if matches!(status, 301 | 302 | 303 | 307 | 308) {
            if let Some(loc) = location {
                if let Some(rest) = loc.strip_prefix("https://") {
                    let (hp, next_path) = match rest.find('/') {
                        Some(i) => (&rest[..i], &rest[i..]),
                        None => (rest, "/"),
                    };
                    if let Some((nh, np)) = hp.rsplit_once(':') {
                        if let Ok(p) = np.parse::<u16>() {
                            host = String::from(nh);
                            port = p;
                        } else {
                            host = String::from(hp);
                            port = 443;
                        }
                    } else {
                        host = String::from(hp);
                        port = 443;
                    }
                    path = String::from(next_path);
                    continue;
                } else if loc.starts_with('/') {
                    path = loc;
                    continue;
                }
            }
        }

        let raw_body = &raw[hdr_end + 4..];
        let stage1 = if is_chunked {
            decode_chunked(raw_body)
        } else {
            raw_body.to_vec()
        };
        let body = if is_gzip {
            if let Ok(plain) = crate::gfx::png::decompress_gzip(&stage1, MAX_HTTPS_BODY_BYTES) {
                serial_println!("[wmos] http gzip ok raw={} plain={}", stage1.len(), plain.len());
                plain
            } else {
                stage1
            }
        } else {
            stage1
        };

        let final_url = if port == 443 {
            format!("https://{}{}", host, path)
        } else {
            format!("https://{}:{}{}", host, port, path)
        };

        serial_println!(
            "[wmos] https get ok status={} url={} bytes={}",
            status,
            final_url,
            body.len()
        );

        return Ok(HttpsResponse {
            status,
            body,
            tls: tls_info,
            final_url,
        });
    }

    Err("Too many HTTPS redirects")
}

/// Performs an HTTP/1.1 POST over RFC 8446 TLS 1.3 (`https://`).
pub fn https_post_with_meta(
    host: &str,
    port: u16,
    raw_path: &str,
    content_type: &str,
    body_bytes: &[u8],
) -> Result<HttpsResponse, &'static str> {
    let path = if raw_path.starts_with('/') {
        String::from(raw_path)
    } else {
        format!("/{}", raw_path)
    };
    let (_, ip, _) = net::resolve_host(host)?;
    let mut tls = TlsStream::connect(ip, port, host)?;
    let host_hdr = if port == 443 {
        String::from(host)
    } else {
        format!("{}:{}", host, port)
    };
    let cookie_line = match net::cookie::header_for_host(host) {
        Some(c) => format!("Cookie: {}\r\n", c),
        None => String::new(),
    };
    let hdr_req = format!(
        "POST {} HTTP/1.1\r\nHost: {}\r\nUser-Agent: WMOS-Chrome/33.0 (MiniHTML+CSS v3; QuickJS ES2023; Full WebPKI TLS 1.3)\r\nContent-Type: {}\r\nContent-Length: {}\r\nAccept-Encoding: gzip, identity\r\n{}Connection: close\r\n\r\n",
        path,
        host_hdr,
        content_type,
        body_bytes.len(),
        cookie_line
    );
    tls.write_all(hdr_req.as_bytes())?;
    if !body_bytes.is_empty() {
        tls.write_all(body_bytes)?;
    }
    let raw = tls.read_to_end(MAX_HTTPS_BODY_BYTES, 280);
    let tls_info = tls.info.clone();
    tls.close();

    let Some(hdr_end) = find_subslice(&raw, b"\r\n\r\n") else {
        return Err("Invalid HTTPS POST response");
    };
    let hdr_text = String::from_utf8_lossy(&raw[..hdr_end]);
    net::cookie::store_from_headers(host, &hdr_text);
    let mut lines = hdr_text.lines();
    let status: u16 = lines
        .next()
        .unwrap_or("")
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    let mut is_chunked = false;
    let mut is_gzip = false;
    for l in lines {
        let ll = l.to_ascii_lowercase();
        if ll.starts_with("transfer-encoding:") && ll.contains("chunked") {
            is_chunked = true;
        } else if ll.starts_with("content-encoding:") && ll.contains("gzip") {
            is_gzip = true;
        }
    }
    let raw_body = &raw[hdr_end + 4..];
    let stage1 = if is_chunked {
        decode_chunked(raw_body)
    } else {
        raw_body.to_vec()
    };
    let body = if is_gzip {
        crate::gfx::png::decompress_gzip(&stage1, MAX_HTTPS_BODY_BYTES).unwrap_or(stage1)
    } else {
        stage1
    };
    let final_url = if port == 443 {
        format!("https://{}{}", host, path)
    } else {
        format!("https://{}:{}{}", host, port, path)
    };
    serial_println!(
        "[wmos] https post ok status={} url={} bytes={}",
        status,
        final_url,
        body.len()
    );
    Ok(HttpsResponse {
        status,
        body,
        tls: tls_info,
        final_url,
    })
}
