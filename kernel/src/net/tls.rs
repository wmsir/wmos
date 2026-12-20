//! Pure-Rust `#![no_std]` RFC 8446 TLS 1.3 + RFC 5246/5288/7905/8422 TLS 1.2 client & HTTPS/1.1 transport with X.509 inspection and SHA-256 certificate pinning.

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
use crate::crypto::sha512;
use crate::crypto::x509::{self, CertSigAlg, X509Info};
use crate::crypto::{aes_gcm, chacha20, csprng_fill, x25519};
use crate::fs;
use crate::net;
use crate::net::tcp::TcpStream;
use crate::serial_println;

const CIPHER_TLS13_AES_128_GCM_SHA256: u16 = 0x1301;
const CIPHER_TLS13_CHACHA20_POLY1305_SHA256: u16 = 0x1303;
const CIPHER_TLS12_ECDHE_RSA_AES_128_GCM_SHA256: u16 = 0xC02F;
const CIPHER_TLS12_ECDHE_ECDSA_AES_128_GCM_SHA256: u16 = 0xC02B;
const CIPHER_TLS12_ECDHE_RSA_CHACHA20_POLY1305_SHA256: u16 = 0xCCA8;
const CIPHER_TLS12_ECDHE_ECDSA_CHACHA20_POLY1305_SHA256: u16 = 0xCCA9;
const GROUP_SECP256R1: u16 = 0x0017;
const GROUP_X25519: u16 = 0x001D;
const TLS_ALERT_FATAL: u8 = 0x02;
const TLS_ALERT_PROTOCOL_VERSION: u8 = 70;
const MAX_TLS_RECORD_LEN: usize = 16384 + 256;
const MAX_HTTPS_BODY_BYTES: usize = 512 * 1024;
const TLS_PINS_DISK_PATH: &str = "disk/tlspins.cfg";

const HRR_MAGIC_RANDOM: [u8; 32] = [
    0xCF, 0x21, 0xAD, 0x74, 0xE5, 0x9A, 0x61, 0x11, 0xBE, 0x1D, 0x8C, 0x02, 0x1E, 0x65, 0xB8, 0x91,
    0xC2, 0xA2, 0x11, 0x16, 0x7A, 0xBB, 0x8C, 0x5E, 0x07, 0x9E, 0x09, 0xE2, 0xC8, 0xA8, 0x33, 0x9C,
];

/// RFC 8017 §9.2 ASN.1 DER DigestInfo prefix for SHA-384.
const DIGEST_INFO_SHA384: [u8; 19] = [
    0x30, 0x41, 0x30, 0x0d, 0x06, 0x09, 0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x02, 0x02,
    0x05, 0x00, 0x04, 0x30,
];

/// RFC 8017 §9.2 ASN.1 DER DigestInfo prefix for SHA-512.
const DIGEST_INFO_SHA512: [u8; 19] = [
    0x30, 0x51, 0x30, 0x0d, 0x06, 0x09, 0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x02, 0x03,
    0x05, 0x00, 0x04, 0x40,
];

/// Negotiated TLS 1.3 or TLS 1.2 AEAD cipher suite.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum TlsCipher {
    Aes128GcmSha256,
    ChaCha20Poly1305Sha256,
    EcdheRsaAes128GcmSha256,
    EcdheEcdsaAes128GcmSha256,
    EcdheRsaChaCha20Poly1305Sha256,
    EcdheEcdsaChaCha20Poly1305Sha256,
}

impl TlsCipher {
    pub const fn name(&self) -> &'static str {
        match self {
            Self::Aes128GcmSha256 => "TLS_AES_128_GCM_SHA256",
            Self::ChaCha20Poly1305Sha256 => "TLS_CHACHA20_POLY1305_SHA256",
            Self::EcdheRsaAes128GcmSha256 => "TLS_ECDHE_RSA_WITH_AES_128_GCM_SHA256",
            Self::EcdheEcdsaAes128GcmSha256 => "TLS_ECDHE_ECDSA_WITH_AES_128_GCM_SHA256",
            Self::EcdheRsaChaCha20Poly1305Sha256 => "TLS_ECDHE_RSA_WITH_CHACHA20_POLY1305_SHA256",
            Self::EcdheEcdsaChaCha20Poly1305Sha256 => {
                "TLS_ECDHE_ECDSA_WITH_CHACHA20_POLY1305_SHA256"
            }
        }
    }

    const fn key_len(&self) -> usize {
        match self {
            Self::Aes128GcmSha256
            | Self::EcdheRsaAes128GcmSha256
            | Self::EcdheEcdsaAes128GcmSha256 => 16,
            Self::ChaCha20Poly1305Sha256
            | Self::EcdheRsaChaCha20Poly1305Sha256
            | Self::EcdheEcdsaChaCha20Poly1305Sha256 => 32,
        }
    }

    const fn is_chacha(&self) -> bool {
        matches!(
            self,
            Self::ChaCha20Poly1305Sha256
                | Self::EcdheRsaChaCha20Poly1305Sha256
                | Self::EcdheEcdsaChaCha20Poly1305Sha256
        )
    }

    const fn is_tls12(&self) -> bool {
        matches!(
            self,
            Self::EcdheRsaAes128GcmSha256
                | Self::EcdheEcdsaAes128GcmSha256
                | Self::EcdheRsaChaCha20Poly1305Sha256
                | Self::EcdheEcdsaChaCha20Poly1305Sha256
        )
    }

    const fn is_tls12_ecdsa(&self) -> bool {
        matches!(
            self,
            Self::EcdheEcdsaAes128GcmSha256 | Self::EcdheEcdsaChaCha20Poly1305Sha256
        )
    }

    const fn tls12_implicit_iv_len(&self) -> usize {
        if self.is_chacha() {
            12
        } else {
            4
        }
    }
}

/// Classification of peer certificate trust established during the TLS handshake.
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

/// Summary metadata from a completed TLS 1.3 or TLS 1.2 handshake.
#[derive(Clone)]
pub struct TlsSessionInfo {
    pub protocol: &'static str,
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

/// Complete HTTPS/1.1 response with TLS 1.3 / TLS 1.2 security metadata.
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

/// FIPS 180-4 SHA-384 digest (reuses SHA-512 compression schedule with SHA-384 initial vectors).
fn sha384_digest(data: &[u8]) -> [u8; 48] {
    const K: [u64; 80] = [
        0x428a2f98d728ae22, 0x7137449123ef65cd, 0xb5c0fbcfec4d3b2f, 0xe9b5dba58189dbbc,
        0x3956c25bf348b538, 0x59f111f1b605d019, 0x923f82a4af194f9b, 0xab1c5ed5da6d8118,
        0xd807aa98a3030242, 0x12835b0145706fbe, 0x243185be4ee4b28c, 0x550c7dc3d5ffb4e2,
        0x72be5d74f27b896f, 0x80deb1fe3b1696b1, 0x9bdc06a725c71235, 0xc19bf174cf692694,
        0xe49b69c19ef14ad2, 0xefbe4786384f25e3, 0x0fc19dc68b8cd5b5, 0x240ca1cc77ac9c65,
        0x2de92c6f592b0275, 0x4a7484aa6ea6e483, 0x5cb0a9dcbd41fbd4, 0x76f988da831153b5,
        0x983e5152ee66dfab, 0xa831c66d2db43210, 0xb00327c898fb213f, 0xbf597fc7beef0ee4,
        0xc6e00bf33da88fc2, 0xd5a79147930aa725, 0x06ca6351e003826f, 0x142929670a0e6e70,
        0x27b70a8546d22ffc, 0x2e1b21385c26c926, 0x4d2c6dfc5ac42aed, 0x53380d139d95b3df,
        0x650a73548baf63de, 0x766a0abb3c77b2a8, 0x81c2c92e47edaee6, 0x92722c851482353b,
        0xa2bfe8a14cf10364, 0xa81a664bbc423001, 0xc24b8b70d0f89791, 0xc76c51a30654be30,
        0xd192e819d6ef5218, 0xd69906245565a910, 0xf40e35855771202a, 0x106aa07032bbd1b8,
        0x19a4c116b8d2d0c8, 0x1e376c085141ab53, 0x2748774cdf8eeb99, 0x34b0bcb5e19b48a8,
        0x391c0cb3c5c95a63, 0x4ed8aa4ae3418acb, 0x5b9cca4f7763e373, 0x682e6ff3d6b2b8a3,
        0x748f82ee5defb2fc, 0x78a5636f43172f60, 0x84c87814a1f0ab72, 0x8cc702081a6439ec,
        0x90befffa23631e28, 0xa4506cebde82bde9, 0xbef9a3f7b2c67915, 0xc67178f2e372532b,
        0xca273eceea26619c, 0xd186b8c721c0c207, 0xeada7dd6cde0eb1e, 0xf57d4f7fee6ed178,
        0x06f067aa72176fba, 0x0a637dc5a2c898a6, 0x113f9804bef90dae, 0x1b710b35131c471b,
        0x28db77f523047d84, 0x32caab7b40c72493, 0x3c9ebe0a15c9bebc, 0x431d67c49c100d4c,
        0x4cc5d4becb3e42b6, 0x597f299cfc657e2a, 0x5fcb6fab3ad6faec, 0x6c44198c4a475817,
    ];
    let mut state: [u64; 8] = [
        0xcbbb9d5dc1059ed8,
        0x629a292a367cd507,
        0x9159015a3070dd17,
        0x152fecd8f70e5939,
        0x67332667ffc00b31,
        0x8eb44a8768581511,
        0xdb0c2e0d64f98fa7,
        0x47b5481dbefa4fa4,
    ];
    let compress = |st: &mut [u64; 8], block: &[u8; 128]| {
        let mut w = [0u64; 80];
        for i in 0..16 {
            let o = i * 8;
            w[i] = u64::from_be_bytes([
                block[o],
                block[o + 1],
                block[o + 2],
                block[o + 3],
                block[o + 4],
                block[o + 5],
                block[o + 6],
                block[o + 7],
            ]);
        }
        for i in 16..80 {
            let s0 = w[i - 15].rotate_right(1) ^ w[i - 15].rotate_right(8) ^ (w[i - 15] >> 7);
            let s1 = w[i - 2].rotate_right(19) ^ w[i - 2].rotate_right(61) ^ (w[i - 2] >> 6);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = *st;
        for i in 0..80 {
            let s1 = e.rotate_right(14) ^ e.rotate_right(18) ^ e.rotate_right(41);
            let ch = (e & f) ^ ((!e) & g);
            let t1 = h
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(28) ^ a.rotate_right(34) ^ a.rotate_right(39);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            h = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        st[0] = st[0].wrapping_add(a);
        st[1] = st[1].wrapping_add(b);
        st[2] = st[2].wrapping_add(c);
        st[3] = st[3].wrapping_add(d);
        st[4] = st[4].wrapping_add(e);
        st[5] = st[5].wrapping_add(f);
        st[6] = st[6].wrapping_add(g);
        st[7] = st[7].wrapping_add(h);
    };

    let bit_len = (data.len() as u128).wrapping_mul(8);
    let mut off = 0usize;
    while off + 128 <= data.len() {
        let mut blk = [0u8; 128];
        blk.copy_from_slice(&data[off..off + 128]);
        compress(&mut state, &blk);
        off += 128;
    }
    let mut tail = [0u8; 128];
    let rem = data.len() - off;
    tail[..rem].copy_from_slice(&data[off..]);
    tail[rem] = 0x80;
    if rem + 1 > 112 {
        compress(&mut state, &tail);
        tail = [0u8; 128];
    }
    tail[112..128].copy_from_slice(&bit_len.to_be_bytes());
    compress(&mut state, &tail);

    let mut out = [0u8; 48];
    for (i, word) in state[..6].iter().enumerate() {
        out[i * 8..(i + 1) * 8].copy_from_slice(&word.to_be_bytes());
    }
    out
}

fn strip_leading_zeros(bytes: &[u8]) -> &[u8] {
    let mut i = 0usize;
    while i < bytes.len() && bytes[i] == 0 {
        i += 1;
    }
    &bytes[i..]
}

fn verify_rsa_pkcs1v15_digest(
    n_be: &[u8],
    e_be: &[u8],
    digest_info: &[u8],
    digest: &[u8],
    sig: &[u8],
) -> bool {
    let n_bytes = strip_leading_zeros(n_be);
    let k = n_bytes.len();
    if !(128..=512).contains(&k) || sig.len() != k {
        return false;
    }
    let Some(em) = rsa::modpow_be(sig, e_be, n_bytes) else {
        return false;
    };
    let t_len = digest_info.len() + digest.len();
    if k < t_len + 11 || em.len() != k || em[0] != 0x00 || em[1] != 0x01 {
        return false;
    }
    let sep_idx = k - t_len - 1;
    if em[2..sep_idx].iter().any(|&b| b != 0xFF) || em[sep_idx] != 0x00 {
        return false;
    }
    let d_off = k - digest.len();
    if &em[k - t_len..d_off] != digest_info {
        return false;
    }
    ct_eq(&em[d_off..k], digest)
}

fn mgf1_sha384(seed: &[u8], out_len: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(out_len + 48);
    let mut buf = Vec::with_capacity(seed.len() + 4);
    let mut counter: u32 = 0;
    while out.len() < out_len {
        buf.clear();
        buf.extend_from_slice(seed);
        buf.extend_from_slice(&counter.to_be_bytes());
        out.extend_from_slice(&sha384_digest(&buf));
        counter = counter.wrapping_add(1);
    }
    out.truncate(out_len);
    out
}

fn verify_rsa_pss_sha384(n_be: &[u8], e_be: &[u8], msg: &[u8], sig: &[u8]) -> bool {
    let n_bytes = strip_leading_zeros(n_be);
    let k = n_bytes.len();
    if !(128..=512).contains(&k) || sig.len() != k {
        return false;
    }
    let mod_bits = (k - 1) * 8 + (8 - n_bytes[0].leading_zeros() as usize);
    if mod_bits < 1024 {
        return false;
    }
    let em_bits = mod_bits - 1;
    let em_len = (em_bits + 7) / 8;
    let Some(em_full) = rsa::modpow_be(sig, e_be, n_bytes) else {
        return false;
    };
    if em_full.len() != k || em_len > k {
        return false;
    }
    let lead = k - em_len;
    if em_full[..lead].iter().any(|&b| b != 0) {
        return false;
    }
    let em = &em_full[lead..];
    const H_LEN: usize = 48;
    const S_LEN: usize = 48;
    if em_len < H_LEN + S_LEN + 2 || em[em_len - 1] != 0xBC {
        return false;
    }
    let db_len = em_len - H_LEN - 1;
    let masked_db = &em[..db_len];
    let h = &em[db_len..db_len + H_LEN];
    let top_zero_bits = 8 * em_len - em_bits;
    if top_zero_bits > 0 {
        let mask = 0xFFu8.wrapping_shl((8 - top_zero_bits) as u32);
        if (masked_db[0] & mask) != 0 {
            return false;
        }
    }
    let db_mask = mgf1_sha384(h, db_len);
    let mut db = Vec::with_capacity(db_len);
    for i in 0..db_len {
        db.push(masked_db[i] ^ db_mask[i]);
    }
    if top_zero_bits > 0 {
        db[0] &= 0xFFu8 >> top_zero_bits;
    }
    let ps_len = db_len - S_LEN - 1;
    if db[..ps_len].iter().any(|&b| b != 0) || db[ps_len] != 0x01 {
        return false;
    }
    let salt = &db[ps_len + 1..];
    let m_hash = sha384_digest(msg);
    let mut h_in = Vec::with_capacity(8 + H_LEN + S_LEN);
    h_in.extend_from_slice(&[0u8; 8]);
    h_in.extend_from_slice(&m_hash);
    h_in.extend_from_slice(salt);
    let h_prime = sha384_digest(&h_in);
    ct_eq(&h_prime, h)
}

/// RFC 5246 §5 TLS 1.2 PRF: `P_SHA256(secret, label || seed)`.
fn tls12_prf_sha256(secret: &[u8], label: &[u8], seed: &[u8], out_len: usize) -> Vec<u8> {
    let mut ls = Vec::with_capacity(label.len() + seed.len());
    ls.extend_from_slice(label);
    ls.extend_from_slice(seed);

    let mut a = hmac_sha256(secret, &ls);
    let mut out = Vec::with_capacity(out_len);
    let mut msg = Vec::with_capacity(32 + ls.len());
    while out.len() < out_len {
        msg.clear();
        msg.extend_from_slice(&a);
        msg.extend_from_slice(&ls);
        let chunk = hmac_sha256(secret, &msg);
        let need = (out_len - out.len()).min(32);
        out.extend_from_slice(&chunk[..need]);
        a = hmac_sha256(secret, &a);
    }
    out
}

fn tls12_derive_master_secret(
    pms: &[u8; 32],
    client_random: &[u8; 32],
    server_random: &[u8; 32],
    transcript_cke_hash: &[u8; 32],
    extended_master_secret: bool,
) -> [u8; 48] {
    let ms_vec = if extended_master_secret {
        tls12_prf_sha256(pms, b"extended master secret", transcript_cke_hash, 48)
    } else {
        let mut seed = [0u8; 64];
        seed[..32].copy_from_slice(client_random);
        seed[32..64].copy_from_slice(server_random);
        tls12_prf_sha256(pms, b"master secret", &seed, 48)
    };
    let mut ms = [0u8; 48];
    ms.copy_from_slice(&ms_vec[..48]);
    ms
}

fn tls12_derive_traffic_keys(
    cipher: TlsCipher,
    master_secret: &[u8; 48],
    server_random: &[u8; 32],
    client_random: &[u8; 32],
) -> (TrafficKeys, TrafficKeys) {
    let mut seed = [0u8; 64];
    seed[..32].copy_from_slice(server_random);
    seed[32..64].copy_from_slice(client_random);

    let key_len = cipher.key_len();
    let iv_len = cipher.tls12_implicit_iv_len();
    let total = 2 * key_len + 2 * iv_len;
    let kb = tls12_prf_sha256(master_secret, b"key expansion", &seed, total);

    let mut c_key = [0u8; 32];
    let mut s_key = [0u8; 32];
    let mut c_iv = [0u8; 12];
    let mut s_iv = [0u8; 12];
    c_key[..key_len].copy_from_slice(&kb[..key_len]);
    s_key[..key_len].copy_from_slice(&kb[key_len..2 * key_len]);
    c_iv[..iv_len].copy_from_slice(&kb[2 * key_len..2 * key_len + iv_len]);
    s_iv[..iv_len].copy_from_slice(&kb[2 * key_len + iv_len..total]);

    let mode = if cipher.is_chacha() {
        RecordMode::Tls12ChaCha
    } else {
        RecordMode::Tls12AesGcm
    };
    (
        TrafficKeys {
            mode,
            cipher,
            key: c_key,
            iv: c_iv,
            seq: 0,
        },
        TrafficKeys {
            mode,
            cipher,
            key: s_key,
            iv: s_iv,
            seq: 0,
        },
    )
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RecordMode {
    Tls13,
    Tls12AesGcm,
    Tls12ChaCha,
}

struct TrafficKeys {
    mode: RecordMode,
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
            mode: RecordMode::Tls13,
            cipher,
            key,
            iv,
            seq: 0,
        }
    }

    fn xor_nonce(&self) -> [u8; 12] {
        let mut n = self.iv;
        let seq_be = self.seq.to_be_bytes();
        for i in 0..8 {
            n[4 + i] ^= seq_be[i];
        }
        n
    }

    fn tls12_aad(&self, content_type: u8, plaintext_len: usize) -> [u8; 13] {
        let mut aad = [0u8; 13];
        aad[..8].copy_from_slice(&self.seq.to_be_bytes());
        aad[8] = content_type;
        aad[9] = 0x03;
        aad[10] = 0x03;
        aad[11..13].copy_from_slice(&(plaintext_len as u16).to_be_bytes());
        aad
    }

    fn encrypt_record(&mut self, content_type: u8, payload: &[u8]) -> Vec<u8> {
        match self.mode {
            RecordMode::Tls13 => {
                let mut pt = Vec::with_capacity(payload.len() + 1);
                pt.extend_from_slice(payload);
                pt.push(content_type);

                let ct_total_len = pt.len() + 16;
                let hdr = [
                    0x17u8,
                    0x03,
                    0x03,
                    ((ct_total_len >> 8) & 0xFF) as u8,
                    (ct_total_len & 0xFF) as u8,
                ];
                let nonce = self.xor_nonce();
                let ct = if self.cipher.is_chacha() {
                    chacha20::seal(&self.key, &nonce, &hdr, &pt)
                } else {
                    let mut k16 = [0u8; 16];
                    k16.copy_from_slice(&self.key[..16]);
                    aes_gcm::seal(&k16, &nonce, &hdr, &pt)
                };
                self.seq = self.seq.wrapping_add(1);

                let mut rec = Vec::with_capacity(5 + ct.len());
                rec.extend_from_slice(&hdr);
                rec.extend_from_slice(&ct);
                rec
            }
            RecordMode::Tls12AesGcm => {
                let explicit_nonce = self.seq.to_be_bytes();
                let mut nonce = [0u8; 12];
                nonce[..4].copy_from_slice(&self.iv[..4]);
                nonce[4..12].copy_from_slice(&explicit_nonce);

                let aad = self.tls12_aad(content_type, payload.len());
                let mut k16 = [0u8; 16];
                k16.copy_from_slice(&self.key[..16]);
                let ct = aes_gcm::seal(&k16, &nonce, &aad, payload);
                self.seq = self.seq.wrapping_add(1);

                let rec_len = 8 + ct.len();
                let hdr = [
                    content_type,
                    0x03,
                    0x03,
                    ((rec_len >> 8) & 0xFF) as u8,
                    (rec_len & 0xFF) as u8,
                ];
                let mut rec = Vec::with_capacity(5 + rec_len);
                rec.extend_from_slice(&hdr);
                rec.extend_from_slice(&explicit_nonce);
                rec.extend_from_slice(&ct);
                rec
            }
            RecordMode::Tls12ChaCha => {
                let nonce = self.xor_nonce();
                let aad = self.tls12_aad(content_type, payload.len());
                let ct = chacha20::seal(&self.key, &nonce, &aad, payload);
                self.seq = self.seq.wrapping_add(1);

                let rec_len = ct.len();
                let hdr = [
                    content_type,
                    0x03,
                    0x03,
                    ((rec_len >> 8) & 0xFF) as u8,
                    (rec_len & 0xFF) as u8,
                ];
                let mut rec = Vec::with_capacity(5 + rec_len);
                rec.extend_from_slice(&hdr);
                rec.extend_from_slice(&ct);
                rec
            }
        }
    }

    fn decrypt_record(&mut self, hdr: &[u8; 5], ct: &[u8]) -> Result<(u8, Vec<u8>), &'static str> {
        match self.mode {
            RecordMode::Tls13 => {
                let nonce = self.xor_nonce();
                let mut pt = if self.cipher.is_chacha() {
                    chacha20::open(&self.key, &nonce, hdr, ct)?
                } else {
                    let mut k16 = [0u8; 16];
                    k16.copy_from_slice(&self.key[..16]);
                    aes_gcm::open(&k16, &nonce, hdr, ct)?
                };
                self.seq = self.seq.wrapping_add(1);

                while pt.last() == Some(&0) {
                    pt.pop();
                }
                let inner_type = pt.pop().ok_or("Empty TLS 1.3 inner plaintext")?;
                Ok((inner_type, pt))
            }
            RecordMode::Tls12AesGcm => {
                if hdr[1] != 0x03 || hdr[2] != 0x03 {
                    return Err("Invalid TLS 1.2 record version");
                }
                if ct.len() < 8 + 16 {
                    return Err("TLS 1.2 AES-GCM record truncated");
                }
                let mut nonce = [0u8; 12];
                nonce[..4].copy_from_slice(&self.iv[..4]);
                nonce[4..12].copy_from_slice(&ct[..8]);
                let ct_and_tag = &ct[8..];
                let pt_len = ct_and_tag.len() - 16;
                let aad = self.tls12_aad(hdr[0], pt_len);
                let mut k16 = [0u8; 16];
                k16.copy_from_slice(&self.key[..16]);
                let pt = aes_gcm::open(&k16, &nonce, &aad, ct_and_tag)?;
                self.seq = self.seq.wrapping_add(1);
                Ok((hdr[0], pt))
            }
            RecordMode::Tls12ChaCha => {
                if hdr[1] != 0x03 || hdr[2] != 0x03 {
                    return Err("Invalid TLS 1.2 record version");
                }
                if ct.len() < 16 {
                    return Err("TLS 1.2 ChaCha20 record truncated");
                }
                let pt_len = ct.len() - 16;
                let nonce = self.xor_nonce();
                let aad = self.tls12_aad(hdr[0], pt_len);
                let pt = chacha20::open(&self.key, &nonce, &aad, ct)?;
                self.seq = self.seq.wrapping_add(1);
                Ok((hdr[0], pt))
            }
        }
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

enum ServerHelloNegotiated {
    Tls13 {
        cipher: TlsCipher,
        server_pub_x25519: [u8; 32],
    },
    Tls12 {
        cipher: TlsCipher,
        server_random: [u8; 32],
        extended_master_secret: bool,
    },
}

enum ServerKeyExchangeCurve {
    X25519([u8; 32]),
    P256([u8; 65]),
}

struct ParsedServerKeyExchange<'a> {
    curve: ServerKeyExchangeCurve,
    ec_params: &'a [u8],
    sig_scheme: u16,
    sig_bytes: &'a [u8],
}

fn build_client_hello(host: &str, client_pub: &[u8; 32], pure_tls12: bool) -> (Vec<u8>, [u8; 32]) {
    let mut random = [0u8; 32];
    let mut session_id = [0u8; 32];
    csprng_fill(&mut random);
    if !pure_tls12 {
        csprng_fill(&mut session_id);
    }

    let mut exts = Vec::with_capacity(192);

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

    // 2. supported_versions (0x002B): TLS 1.3 (0x0304) and TLS 1.2 (0x0303)
    if !pure_tls12 {
        exts.extend_from_slice(&[0x00, 0x2B, 0x00, 0x05, 0x04, 0x03, 0x04, 0x03, 0x03]);
    }

    // 3. supported_groups (0x000A): x25519 (0x001D), secp256r1 (0x0017)
    exts.extend_from_slice(&[0x00, 0x0A, 0x00, 0x06, 0x00, 0x04, 0x00, 0x1D, 0x00, 0x17]);

    // 4. ec_point_formats (0x000B): uncompressed (0x00)
    exts.extend_from_slice(&[0x00, 0x0B, 0x00, 0x02, 0x01, 0x00]);

    // 5. signature_algorithms (0x000D)
    exts.extend_from_slice(&[
        0x00, 0x0D, 0x00, 0x12, 0x00, 0x10, 0x04, 0x03, // ecdsa_secp256r1_sha256
        0x08, 0x04, // rsa_pss_rsae_sha256
        0x04, 0x01, // rsa_pkcs1_sha256
        0x08, 0x07, // ed25519
        0x05, 0x03, // ecdsa_secp384r1_sha384
        0x08, 0x05, // rsa_pss_rsae_sha384
        0x05, 0x01, // rsa_pkcs1_sha384
        0x06, 0x01, // rsa_pkcs1_sha512
    ]);

    // 6. extended_master_secret (0x0017) (RFC 7627)
    exts.extend_from_slice(&[0x00, 0x17, 0x00, 0x00]);

    // 7. key_share (0x0033): X25519 32-byte public key for TLS 1.3 1-RTT
    if !pure_tls12 {
        exts.extend_from_slice(&[0x00, 0x33, 0x00, 0x26, 0x00, 0x24, 0x00, 0x1D, 0x00, 0x20]);
        exts.extend_from_slice(client_pub);
    }

    let mut body = Vec::with_capacity(288);
    body.extend_from_slice(&[0x03, 0x03]); // legacy_version TLS 1.2
    body.extend_from_slice(&random);
    if pure_tls12 {
        body.push(0); // empty session_id for strict TLS 1.2 fallback
    } else {
        body.push(32); // legacy_session_id len for TLS 1.3 middlebox compatibility
        body.extend_from_slice(&session_id);
    }
    if pure_tls12 {
        // 4 TLS 1.2 AEAD cipher suites (8 bytes)
        body.extend_from_slice(&[
            0x00, 0x08, 0xC0, 0x2F, 0xC0, 0x2B, 0xCC, 0xA8, 0xCC, 0xA9,
        ]);
    } else {
        // 2 TLS 1.3 suites + 4 TLS 1.2 AEAD suites (12 bytes)
        body.extend_from_slice(&[
            0x00, 0x0C, 0x13, 0x03, 0x13, 0x01, 0xC0, 0x2F, 0xC0, 0x2B, 0xCC, 0xA8, 0xCC, 0xA9,
        ]);
    }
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
    (hs, random)
}

fn parse_server_hello(body: &[u8]) -> Result<ServerHelloNegotiated, &'static str> {
    if body.len() < 38 {
        return Err("TLS ServerHello truncated");
    }
    let legacy_version = [body[0], body[1]];
    let mut server_random = [0u8; 32];
    server_random.copy_from_slice(&body[2..34]);
    if server_random == HRR_MAGIC_RANDOM {
        return Err("TLS ServerHello requested unsupported HelloRetryRequest group");
    }
    let sid_len = body[34] as usize;
    let mut off = 35 + sid_len;
    if body.len() < off + 3 {
        return Err("TLS ServerHello malformed");
    }
    let cs_id = u16::from_be_bytes([body[off], body[off + 1]]);
    let compression = body[off + 2];
    if compression != 0 {
        return Err("TLS ServerHello requested unsupported compression method");
    }
    off += 3; // cipher(2) + compression(1)

    let mut supported_ver: Option<u16> = None;
    let mut server_pub: Option<[u8; 32]> = None;
    let mut extended_master_secret = false;

    if off < body.len() {
        if body.len() < off + 2 {
            return Err("TLS ServerHello extensions length truncated");
        }
        let ext_total = u16::from_be_bytes([body[off], body[off + 1]]) as usize;
        off += 2;
        if body.len() < off + ext_total {
            return Err("TLS ServerHello extensions truncated");
        }
        let ext_end = off + ext_total;

        while off + 4 <= ext_end {
            let etype = u16::from_be_bytes([body[off], body[off + 1]]);
            let elen = u16::from_be_bytes([body[off + 2], body[off + 3]]) as usize;
            off += 4;
            if off + elen > ext_end {
                break;
            }
            let edata = &body[off..off + elen];
            off += elen;

            if etype == 0x002B && edata.len() == 2 {
                supported_ver = Some(u16::from_be_bytes([edata[0], edata[1]]));
            } else if etype == 0x0033 && edata.len() >= 36 {
                let group = u16::from_be_bytes([edata[0], edata[1]]);
                let klen = u16::from_be_bytes([edata[2], edata[3]]) as usize;
                if group == GROUP_X25519 && klen == 32 && edata.len() >= 36 {
                    let mut pk = [0u8; 32];
                    pk.copy_from_slice(&edata[4..36]);
                    server_pub = Some(pk);
                }
            } else if etype == 0x0017 && edata.is_empty() {
                extended_master_secret = true;
            }
        }
    }

    if supported_ver == Some(0x0304) {
        let cipher = match cs_id {
            CIPHER_TLS13_AES_128_GCM_SHA256 => TlsCipher::Aes128GcmSha256,
            CIPHER_TLS13_CHACHA20_POLY1305_SHA256 => TlsCipher::ChaCha20Poly1305Sha256,
            _ => return Err("TLS 1.3 server selected unsupported cipher suite"),
        };
        let pk = server_pub.ok_or("TLS ServerHello missing X25519 key_share")?;
        return Ok(ServerHelloNegotiated::Tls13 {
            cipher,
            server_pub_x25519: pk,
        });
    }

    if supported_ver == Some(0x0303) || (supported_ver.is_none() && legacy_version == [0x03, 0x03])
    {
        let cipher = match cs_id {
            CIPHER_TLS12_ECDHE_RSA_AES_128_GCM_SHA256 => TlsCipher::EcdheRsaAes128GcmSha256,
            CIPHER_TLS12_ECDHE_ECDSA_AES_128_GCM_SHA256 => TlsCipher::EcdheEcdsaAes128GcmSha256,
            CIPHER_TLS12_ECDHE_RSA_CHACHA20_POLY1305_SHA256 => {
                TlsCipher::EcdheRsaChaCha20Poly1305Sha256
            }
            CIPHER_TLS12_ECDHE_ECDSA_CHACHA20_POLY1305_SHA256 => {
                TlsCipher::EcdheEcdsaChaCha20Poly1305Sha256
            }
            _ => return Err("TLS 1.2 server selected unsupported cipher suite"),
        };
        return Ok(ServerHelloNegotiated::Tls12 {
            cipher,
            server_random,
            extended_master_secret,
        });
    }

    Err("Remote server negotiated unsupported TLS version")
}

fn parse_tls12_certificate_chain(body: &[u8]) -> Vec<X509Info> {
    let mut chain = Vec::new();
    if body.len() < 3 {
        return chain;
    }
    let list_len =
        ((body[0] as usize) << 16) | ((body[1] as usize) << 8) | (body[2] as usize);
    let mut off = 3usize;
    let list_end = (off + list_len).min(body.len());

    while off + 3 <= list_end && chain.len() < 8 {
        let cert_len =
            ((body[off] as usize) << 16) | ((body[off + 1] as usize) << 8) | (body[off + 2] as usize);
        off += 3;
        if cert_len == 0 || off + cert_len > list_end {
            break;
        }
        chain.push(x509::parse_der(&body[off..off + cert_len]));
        off += cert_len;
    }
    chain
}

fn parse_tls12_server_key_exchange(body: &[u8]) -> Result<ParsedServerKeyExchange<'_>, &'static str> {
    if body.len() < 8 {
        return Err("TLS 1.2 ServerKeyExchange truncated");
    }
    let curve_type = body[0];
    if curve_type != 3 {
        return Err("TLS 1.2 ServerKeyExchange unsupported curve type");
    }
    let named_curve = u16::from_be_bytes([body[1], body[2]]);
    let pub_len = body[3] as usize;
    let params_end = 4usize.checked_add(pub_len).ok_or("TLS 1.2 ServerKeyExchange overflow")?;
    if body.len() < params_end + 4 {
        return Err("TLS 1.2 ServerKeyExchange parameters truncated");
    }
    let pub_slice = &body[4..params_end];
    let curve = match named_curve {
        GROUP_X25519 => {
            if pub_len != 32 {
                return Err("TLS 1.2 ServerKeyExchange invalid X25519 key length");
            }
            let mut k = [0u8; 32];
            k.copy_from_slice(pub_slice);
            ServerKeyExchangeCurve::X25519(k)
        }
        GROUP_SECP256R1 => {
            if pub_len != 65 || pub_slice[0] != 0x04 {
                return Err("TLS 1.2 ServerKeyExchange invalid P-256 key encoding");
            }
            let mut k = [0u8; 65];
            k.copy_from_slice(pub_slice);
            ServerKeyExchangeCurve::P256(k)
        }
        _ => return Err("TLS 1.2 ServerKeyExchange unsupported named curve"),
    };
    let sig_scheme = u16::from_be_bytes([body[params_end], body[params_end + 1]]);
    let sig_len = u16::from_be_bytes([body[params_end + 2], body[params_end + 3]]) as usize;
    let sig_start = params_end + 4;
    let sig_end = sig_start
        .checked_add(sig_len)
        .ok_or("TLS 1.2 ServerKeyExchange signature overflow")?;
    if sig_len == 0 || body.len() < sig_end {
        return Err("TLS 1.2 ServerKeyExchange signature truncated");
    }
    Ok(ParsedServerKeyExchange {
        curve,
        ec_params: &body[..params_end],
        sig_scheme,
        sig_bytes: &body[sig_start..sig_end],
    })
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

fn verify_sig_scheme(
    leaf: &X509Info,
    alg: u16,
    content: &[u8],
    sig_slice: &[u8],
    err_ctx: &'static str,
) -> Result<(bool, &'static str, bool), &'static str> {
    match alg {
        // ed25519
        0x0807 => {
            if sig_slice.len() != 64 {
                return Err(err_ctx);
            }
            let Some(pk) = leaf.ed25519_pubkey else {
                return Ok((false, "ed25519", false));
            };
            let mut sig = [0u8; 64];
            sig.copy_from_slice(sig_slice);
            if !ed25519::verify(&pk, content, &sig) {
                return Err(err_ctx);
            }
            Ok((true, "ed25519", true))
        }
        // rsa_pss_rsae_sha256 (0x0804) / rsa_pss_pss_sha256 (0x0809)
        0x0804 | 0x0809 => {
            let Some((ref n, ref e)) = leaf.rsa_pubkey else {
                return Ok((false, "rsa-pss-sha256", false));
            };
            if !rsa::verify_pss_sha256(n, e, content, sig_slice) {
                return Err(err_ctx);
            }
            Ok((true, "rsa-pss-sha256", false))
        }
        // rsa_pss_rsae_sha384 (0x0805) / rsa_pss_pss_sha384 (0x080A)
        0x0805 | 0x080A => {
            let Some((ref n, ref e)) = leaf.rsa_pubkey else {
                return Ok((false, "rsa-pss-sha384", false));
            };
            if !verify_rsa_pss_sha384(n, e, content, sig_slice) {
                return Err(err_ctx);
            }
            Ok((true, "rsa-pss-sha384", false))
        }
        // rsa_pkcs1_sha256 (0x0401)
        0x0401 => {
            let Some((ref n, ref e)) = leaf.rsa_pubkey else {
                return Ok((false, "rsa-pkcs1-sha256", false));
            };
            if !rsa::verify_pkcs1v15_sha256(n, e, content, sig_slice) {
                return Err(err_ctx);
            }
            Ok((true, "rsa-pkcs1-sha256", false))
        }
        // rsa_pkcs1_sha384 (0x0501)
        0x0501 => {
            let Some((ref n, ref e)) = leaf.rsa_pubkey else {
                return Ok((false, "rsa-pkcs1-sha384", false));
            };
            let digest = sha384_digest(content);
            if !verify_rsa_pkcs1v15_digest(n, e, &DIGEST_INFO_SHA384, &digest, sig_slice) {
                return Err(err_ctx);
            }
            Ok((true, "rsa-pkcs1-sha384", false))
        }
        // rsa_pkcs1_sha512 (0x0601)
        0x0601 => {
            let Some((ref n, ref e)) = leaf.rsa_pubkey else {
                return Ok((false, "rsa-pkcs1-sha512", false));
            };
            let digest = sha512::digest(content);
            if !verify_rsa_pkcs1v15_digest(n, e, &DIGEST_INFO_SHA512, &digest, sig_slice) {
                return Err(err_ctx);
            }
            Ok((true, "rsa-pkcs1-sha512", false))
        }
        // ecdsa_secp256r1_sha256 (0x0403)
        0x0403 => {
            let Some(ref pk) = leaf.p256_pubkey else {
                return Ok((false, "ecdsa-p256-sha256", false));
            };
            if !p256::verify_ecdsa_sha256(pk, content, sig_slice) {
                return Err(err_ctx);
            }
            Ok((true, "ecdsa-p256-sha256", false))
        }
        _ => Ok((false, "other", false)),
    }
}

/// Verifies RFC 8446 §4.4.3 server `CertificateVerify` for Ed25519, RSA-PSS, RSA-PKCS1, and ECDSA-P256.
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

    verify_sig_scheme(
        leaf,
        alg,
        &content,
        sig_slice,
        "TLS 1.3 CertificateVerify signature invalid",
    )
}

/// Verifies RFC 8422 §5.4 TLS 1.2 `ServerKeyExchange` signature over `client_random || server_random || ec_params`.
fn verify_tls12_ske_sig(
    cipher: TlsCipher,
    leaf: &X509Info,
    client_random: &[u8; 32],
    server_random: &[u8; 32],
    ske: &ParsedServerKeyExchange<'_>,
) -> Result<(bool, &'static str, bool), &'static str> {
    let is_rsa_sig = matches!(
        ske.sig_scheme,
        0x0401 | 0x0501 | 0x0601 | 0x0804 | 0x0805 | 0x0809 | 0x080A
    );
    let is_ec_sig = matches!(ske.sig_scheme, 0x0403 | 0x0503 | 0x0807);
    if cipher.is_tls12_ecdsa() && !is_ec_sig {
        return Err("TLS 1.2 ECDHE_ECDSA ServerKeyExchange used non-EC signature scheme");
    }
    if cipher.is_tls12() && !cipher.is_tls12_ecdsa() && !is_rsa_sig {
        return Err("TLS 1.2 ECDHE_RSA ServerKeyExchange used non-RSA signature scheme");
    }

    let mut content = Vec::with_capacity(64 + ske.ec_params.len());
    content.extend_from_slice(client_random);
    content.extend_from_slice(server_random);
    content.extend_from_slice(ske.ec_params);

    verify_sig_scheme(
        leaf,
        ske.sig_scheme,
        &content,
        ske.sig_bytes,
        "TLS 1.2 ServerKeyExchange signature invalid",
    )
}

fn empty_cert_info() -> X509Info {
    X509Info {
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
    }
}

fn finalize_session_info(
    protocol: &'static str,
    cipher: TlsCipher,
    host: &str,
    cert_chain: Vec<X509Info>,
    cert_verify_ok: bool,
    cert_verify_ed25519_ok: bool,
    cv_sig_alg: &'static str,
) -> Result<TlsSessionInfo, &'static str> {
    let chain_trust = ca::verify_chain(&cert_chain);
    let chain_len = chain_trust.chain_len;
    let cert = cert_chain.into_iter().next().unwrap_or_else(empty_cert_info);

    let pin_matched = if let Some(expected_pin) = lookup_pin(host) {
        if !cert.fingerprint_sha256.eq_ignore_ascii_case(&expected_pin) {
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

    let hostname_match = cert.matches_hostname(host);
    let time_valid = cert.is_valid_at(rtc::unix_timestamp());
    let sig_alg = if cv_sig_alg != "none" {
        cv_sig_alg
    } else {
        chain_trust.sig_alg
    };

    Ok(TlsSessionInfo {
        protocol,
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
    })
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

enum ConnectAttempt {
    Connected(TlsStream),
    RetryPureTls12,
}

/// Active RFC 8446 TLS 1.3 or RFC 5246 TLS 1.2 encrypted connection over [`TcpStream`].
pub struct TlsStream {
    tcp: TcpStream,
    client_app: TrafficKeys,
    server_app: TrafficKeys,
    pub info: TlsSessionInfo,
    peer_closed: bool,
}

impl TlsStream {
    /// Connects to `ip:port` and negotiates TLS 1.3 (RFC 8446) or falls back transparently to TLS 1.2 (RFC 5246).
    pub fn connect(ip: [u8; 4], port: u16, host: &str) -> Result<Self, &'static str> {
        match Self::connect_once(ip, port, host, false)? {
            ConnectAttempt::Connected(s) => Ok(s),
            ConnectAttempt::RetryPureTls12 => match Self::connect_once(ip, port, host, true)? {
                ConnectAttempt::Connected(s) => Ok(s),
                ConnectAttempt::RetryPureTls12 => Err("TLS 1.2 retry rejected with protocol_version alert"),
            },
        }
    }

    fn connect_once(
        ip: [u8; 4],
        port: u16,
        host: &str,
        pure_tls12: bool,
    ) -> Result<ConnectAttempt, &'static str> {
        let mut tcp = TcpStream::connect(ip, port)?;

        let mut client_priv = [0u8; 32];
        csprng_fill(&mut client_priv);
        let client_pub = x25519::x25519_base(&client_priv);

        let (ch_hs, client_random) = build_client_hello(host, &client_pub, pure_tls12);
        let mut transcript = Sha256::new();
        transcript.update(&ch_hs);

        // Send ClientHello inside TLS 1.0 legacy record header (RFC 8446 §5.1 / RFC 5246 App E.1)
        let mut ch_rec = Vec::with_capacity(5 + ch_hs.len());
        ch_rec.push(0x16);
        ch_rec.push(0x03);
        ch_rec.push(0x01);
        ch_rec.extend_from_slice(&(ch_hs.len() as u16).to_be_bytes());
        ch_rec.extend_from_slice(&ch_hs);
        if let Err(e) = tcp.send_all(&ch_rec) {
            tcp.close();
            return Err(e);
        }

        // Receive ServerHello (preserving any coalesced handshake bytes in `hs_buf`)
        let mut hs_buf = Vec::new();
        let negotiated = loop {
            let (hdr, body) = match read_tls_record(&mut tcp, 300) {
                Ok(r) => r,
                Err(e) => {
                    tcp.close();
                    return Err(e);
                }
            };
            if hdr[0] == 0x15 {
                let is_proto_ver = body.len() >= 2
                    && body[0] == TLS_ALERT_FATAL
                    && body[1] == TLS_ALERT_PROTOCOL_VERSION;
                tcp.close();
                if is_proto_ver && !pure_tls12 {
                    serial_println!(
                        "[wmos] tls protocol_version alert from {}, retrying pure TLS 1.2",
                        host
                    );
                    return Ok(ConnectAttempt::RetryPureTls12);
                }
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
                    let parsed = match parse_server_hello(&msg_bytes[4..]) {
                        Ok(p) => p,
                        Err(e) => {
                            tcp.close();
                            return Err(e);
                        }
                    };
                    transcript.update(&msg_bytes);
                    break parsed;
                }
            }
        };

        let stream = match negotiated {
            ServerHelloNegotiated::Tls13 {
                cipher,
                server_pub_x25519,
            } => Self::handshake_tls13(
                tcp,
                host,
                cipher,
                &client_priv,
                &server_pub_x25519,
                transcript,
            )?,
            ServerHelloNegotiated::Tls12 {
                cipher,
                server_random,
                extended_master_secret,
            } => Self::handshake_tls12(
                tcp,
                host,
                cipher,
                &client_random,
                &server_random,
                extended_master_secret,
                &client_priv,
                &client_pub,
                transcript,
                hs_buf,
            )?,
        };
        Ok(ConnectAttempt::Connected(stream))
    }

    fn handshake_tls13(
        mut tcp: TcpStream,
        host: &str,
        cipher: TlsCipher,
        client_priv: &[u8; 32],
        server_pub: &[u8; 32],
        mut transcript: Sha256,
    ) -> Result<Self, &'static str> {
        // RFC 8446 §7.1 Handshake Key Schedule
        let shared_secret = x25519::x25519(client_priv, server_pub);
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
            let (hdr, body) = match read_tls_record(&mut tcp, 300) {
                Ok(r) => r,
                Err(e) => {
                    tcp.close();
                    return Err(e);
                }
            };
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
            let (inner_type, inner_data) = match s_hs_keys.decrypt_record(&hdr, &body) {
                Ok(r) => r,
                Err(e) => {
                    tcp.close();
                    return Err(e);
                }
            };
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

        let info = match finalize_session_info(
            "TLS 1.3",
            cipher,
            host,
            cert_chain,
            cert_verify_ok,
            cert_verify_ed25519_ok,
            cv_sig_alg,
        ) {
            Ok(i) => i,
            Err(e) => {
                tcp.close();
                return Err(e);
            }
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
        if let Err(e) = tcp.send_all(&c_fin_rec) {
            tcp.close();
            return Err(e);
        }

        serial_println!(
            "[wmos] tls13 handshake ok host={} cipher={} cn={} trust={} chain={} ed25519_ca={} ed25519_cv={} fp={} ca_sig={} cv_sig={} sig_alg={} proto={}",
            host,
            info.cipher.name(),
            if info.cert.subject_cn.is_empty() { "-" } else { info.cert.subject_cn.as_str() },
            info.trust_level.as_str(),
            info.chain_len,
            info.ed25519_sig_ok,
            info.cert_verify_ed25519_ok,
            if info.cert.fingerprint_sha256.len() >= 16 {
                &info.cert.fingerprint_sha256[..16]
            } else {
                "-"
            },
            info.ca_sig_ok,
            info.cert_verify_ok,
            info.sig_alg,
            info.protocol
        );

        Ok(Self {
            tcp,
            client_app,
            server_app,
            info,
            peer_closed: false,
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn handshake_tls12(
        mut tcp: TcpStream,
        host: &str,
        cipher: TlsCipher,
        client_random: &[u8; 32],
        server_random: &[u8; 32],
        extended_master_secret: bool,
        client_x25519_priv: &[u8; 32],
        client_x25519_pub: &[u8; 32],
        mut transcript: Sha256,
        mut hs_buf: Vec<u8>,
    ) -> Result<Self, &'static str> {
        let mut cert_chain: Vec<X509Info> = Vec::new();
        let mut server_ecdhe: Option<ServerKeyExchangeCurve> = None;
        let mut ske_sig_ok = false;
        let mut ske_sig_ed25519_ok = false;
        let mut ske_sig_alg: &'static str = "none";
        let mut got_shd = false;

        // Receive Certificate, optional CertificateStatus, ServerKeyExchange, ServerHelloDone
        while !got_shd {
            while hs_buf.len() >= 4 {
                let msg_type = hs_buf[0];
                let msg_len = ((hs_buf[1] as usize) << 16)
                    | ((hs_buf[2] as usize) << 8)
                    | (hs_buf[3] as usize);
                if hs_buf.len() < 4 + msg_len {
                    break;
                }
                let msg_bytes: Vec<u8> = hs_buf.drain(..4 + msg_len).collect();
                transcript.update(&msg_bytes);

                match msg_type {
                    0x0B => {
                        cert_chain = parse_tls12_certificate_chain(&msg_bytes[4..]);
                    }
                    0x16 => {
                        // CertificateStatus (OCSP stapling) — already hashed into transcript
                    }
                    0x0C => {
                        let Some(leaf) = cert_chain.first() else {
                            tcp.close();
                            return Err("TLS 1.2 ServerKeyExchange received before Certificate");
                        };
                        let ske = match parse_tls12_server_key_exchange(&msg_bytes[4..]) {
                            Ok(s) => s,
                            Err(e) => {
                                tcp.close();
                                return Err(e);
                            }
                        };
                        match verify_tls12_ske_sig(cipher, leaf, client_random, server_random, &ske)
                        {
                            Ok((ok, alg_name, is_ed)) => {
                                ske_sig_ok = ok;
                                ske_sig_alg = alg_name;
                                ske_sig_ed25519_ok = ok && is_ed;
                            }
                            Err(e) => {
                                tcp.close();
                                return Err(e);
                            }
                        }
                        server_ecdhe = Some(ske.curve);
                    }
                    0x0E => {
                        got_shd = true;
                        break;
                    }
                    _ => {}
                }
            }
            if got_shd {
                break;
            }
            let (hdr, body) = match read_tls_record(&mut tcp, 300) {
                Ok(r) => r,
                Err(e) => {
                    tcp.close();
                    return Err(e);
                }
            };
            if hdr[0] == 0x15 {
                tcp.close();
                return Err("TLS 1.2 server sent fatal alert during handshake");
            }
            if hdr[0] != 0x16 {
                tcp.close();
                return Err("Unexpected TLS 1.2 record type before ServerHelloDone");
            }
            hs_buf.extend_from_slice(&body);
        }

        let Some(server_curve) = server_ecdhe else {
            tcp.close();
            return Err("TLS 1.2 server omitted ServerKeyExchange");
        };

        // Compute client ECDHE keypair + premaster secret matching server's chosen named_curve
        let (client_pub_vec, pms): (Vec<u8>, [u8; 32]) = match server_curve {
            ServerKeyExchangeCurve::X25519(s_pub) => {
                let ss = x25519::x25519(client_x25519_priv, &s_pub);
                if ss == [0u8; 32] {
                    tcp.close();
                    return Err("Invalid all-zero X25519 shared secret");
                }
                (client_x25519_pub.to_vec(), ss)
            }
            ServerKeyExchangeCurve::P256(s_pub) => {
                let mut priv_scalar = [0u8; 32];
                let mut pub_opt = None;
                for _ in 0..8 {
                    csprng_fill(&mut priv_scalar);
                    if let Some(pk) = p256::ecdh_public_key(&priv_scalar) {
                        pub_opt = Some(pk);
                        break;
                    }
                }
                let Some(c_pub) = pub_opt else {
                    tcp.close();
                    return Err("Failed to generate P-256 ECDHE keypair");
                };
                let Some(ss) = p256::ecdh_shared_secret(&priv_scalar, &s_pub) else {
                    tcp.close();
                    return Err("Invalid P-256 server ECDHE public key");
                };
                (c_pub.to_vec(), ss)
            }
        };

        // Build ClientKeyExchange (0x10)
        let cke_body_len = 1 + client_pub_vec.len();
        let mut cke_hs = Vec::with_capacity(4 + cke_body_len);
        cke_hs.push(0x10);
        cke_hs.push(0x00);
        cke_hs.push(((cke_body_len >> 8) & 0xFF) as u8);
        cke_hs.push((cke_body_len & 0xFF) as u8);
        cke_hs.push(client_pub_vec.len() as u8);
        cke_hs.extend_from_slice(&client_pub_vec);
        transcript.update(&cke_hs);

        let t_cke = transcript.clone().finalize();
        let master_secret = tls12_derive_master_secret(
            &pms,
            client_random,
            server_random,
            &t_cke,
            extended_master_secret,
        );
        let (mut client_app, mut server_app) =
            tls12_derive_traffic_keys(cipher, &master_secret, server_random, client_random);

        // Compute & encrypt Client Finished (verify_data = 12 bytes)
        let c_verify = tls12_prf_sha256(&master_secret, b"client finished", &t_cke, 12);
        let mut c_fin_hs = Vec::with_capacity(16);
        c_fin_hs.extend_from_slice(&[0x14, 0x00, 0x00, 0x0C]);
        c_fin_hs.extend_from_slice(&c_verify);
        transcript.update(&c_fin_hs);
        let c_fin_rec = client_app.encrypt_record(0x16, &c_fin_hs);

        // Send ClientKeyExchange + ChangeCipherSpec + encrypted Finished
        let mut flight = Vec::with_capacity(5 + cke_hs.len() + 6 + c_fin_rec.len());
        flight.push(0x16);
        flight.push(0x03);
        flight.push(0x03);
        flight.extend_from_slice(&(cke_hs.len() as u16).to_be_bytes());
        flight.extend_from_slice(&cke_hs);
        flight.extend_from_slice(&[0x14, 0x03, 0x03, 0x00, 0x01, 0x01]);
        flight.extend_from_slice(&c_fin_rec);
        if let Err(e) = tcp.send_all(&flight) {
            tcp.close();
            return Err(e);
        }

        // Wait for server ChangeCipherSpec (absorbing optional NewSessionTicket per RFC 5077 §3.3)
        let mut post_hs_buf = Vec::new();
        loop {
            let (hdr, body) = match read_tls_record(&mut tcp, 300) {
                Ok(r) => r,
                Err(e) => {
                    tcp.close();
                    return Err(e);
                }
            };
            if hdr[0] == 0x15 {
                tcp.close();
                return Err("TLS 1.2 server sent fatal alert before ChangeCipherSpec");
            }
            if hdr[0] == 0x14 {
                if body.len() != 1 || body[0] != 0x01 {
                    tcp.close();
                    return Err("Malformed TLS 1.2 ChangeCipherSpec record");
                }
                break;
            }
            if hdr[0] == 0x16 {
                post_hs_buf.extend_from_slice(&body);
                while post_hs_buf.len() >= 4 {
                    let msg_type = post_hs_buf[0];
                    let msg_len = ((post_hs_buf[1] as usize) << 16)
                        | ((post_hs_buf[2] as usize) << 8)
                        | (post_hs_buf[3] as usize);
                    if post_hs_buf.len() < 4 + msg_len {
                        break;
                    }
                    let msg_bytes: Vec<u8> = post_hs_buf.drain(..4 + msg_len).collect();
                    if msg_type != 0x04 {
                        tcp.close();
                        return Err("Unexpected TLS 1.2 handshake message before ChangeCipherSpec");
                    }
                    // RFC 5077 §3.3: NewSessionTicket is included in server Finished hash
                    transcript.update(&msg_bytes);
                }
                continue;
            }
            tcp.close();
            return Err("Unexpected TLS 1.2 record type before ChangeCipherSpec");
        }

        // Receive & verify encrypted server Finished
        let mut enc_hs_buf = Vec::new();
        let mut got_server_finished = false;
        while !got_server_finished {
            let (hdr, body) = match read_tls_record(&mut tcp, 300) {
                Ok(r) => r,
                Err(e) => {
                    tcp.close();
                    return Err(e);
                }
            };
            if hdr[0] == 0x15 {
                tcp.close();
                return Err("TLS 1.2 server sent alert during Finished");
            }
            if hdr[0] != 0x16 {
                tcp.close();
                return Err("Unexpected TLS 1.2 record type waiting for server Finished");
            }
            let (inner_type, inner_data) = match server_app.decrypt_record(&hdr, &body) {
                Ok(r) => r,
                Err(e) => {
                    tcp.close();
                    return Err(e);
                }
            };
            if inner_type != 0x16 {
                tcp.close();
                return Err("Unexpected decrypted TLS 1.2 record during Finished");
            }
            enc_hs_buf.extend_from_slice(&inner_data);
            if enc_hs_buf.len() >= 4 {
                let msg_type = enc_hs_buf[0];
                let msg_len = ((enc_hs_buf[1] as usize) << 16)
                    | ((enc_hs_buf[2] as usize) << 8)
                    | (enc_hs_buf[3] as usize);
                if enc_hs_buf.len() >= 4 + msg_len {
                    let msg_bytes: Vec<u8> = enc_hs_buf.drain(..4 + msg_len).collect();
                    if msg_type != 0x14 || msg_len != 12 {
                        tcp.close();
                        return Err("Malformed TLS 1.2 server Finished message");
                    }
                    let t_before_sfin = transcript.clone().finalize();
                    let expected =
                        tls12_prf_sha256(&master_secret, b"server finished", &t_before_sfin, 12);
                    if !ct_eq(&expected, &msg_bytes[4..16]) {
                        tcp.close();
                        return Err("TLS 1.2 server Finished MAC verification failed");
                    }
                    transcript.update(&msg_bytes);
                    got_server_finished = true;
                }
            }
        }

        let info = match finalize_session_info(
            "TLS 1.2",
            cipher,
            host,
            cert_chain,
            ske_sig_ok,
            ske_sig_ed25519_ok,
            ske_sig_alg,
        ) {
            Ok(i) => i,
            Err(e) => {
                tcp.close();
                return Err(e);
            }
        };

        serial_println!(
            "[wmos] tls12 handshake ok host={} cipher={} ems={} cn={} trust={} chain={} ed25519_ca={} ed25519_cv={} fp={} ca_sig={} cv_sig={} sig_alg={} proto={}",
            host,
            info.cipher.name(),
            extended_master_secret,
            if info.cert.subject_cn.is_empty() { "-" } else { info.cert.subject_cn.as_str() },
            info.trust_level.as_str(),
            info.chain_len,
            info.ed25519_sig_ok,
            info.cert_verify_ed25519_ok,
            if info.cert.fingerprint_sha256.len() >= 16 {
                &info.cert.fingerprint_sha256[..16]
            } else {
                "-"
            },
            info.ca_sig_ok,
            info.cert_verify_ok,
            info.sig_alg,
            info.protocol
        );

        Ok(Self {
            tcp,
            client_app,
            server_app,
            info,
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

/// Runs pure-Rust TLS 1.2 self-tests covering SHA-384, RFC 5246 PRF, key derivation,
/// RFC 5288 AES-128-GCM records, RFC 7905 ChaCha20-Poly1305 records, Certificate chain parsing,
/// and P-256 ECDHE commutativity.
#[allow(dead_code)]
pub fn tls12_selftest() -> bool {
    // 1. FIPS 180-4 SHA-384("abc")
    const SHA384_ABC: [u8; 48] = [
        0xcb, 0x00, 0x75, 0x3f, 0x45, 0xa3, 0x5e, 0x8b, 0xb5, 0xa0, 0x3d, 0x69, 0x9a, 0xc6, 0x50,
        0x07, 0x27, 0x2c, 0x32, 0xab, 0x0e, 0xde, 0xd1, 0x63, 0x1a, 0x8b, 0x60, 0x5a, 0x43, 0xff,
        0x5b, 0xed, 0x80, 0x86, 0x07, 0x2b, 0xa1, 0xe7, 0xcc, 0x23, 0x58, 0xba, 0xec, 0xa1, 0x34,
        0xc8, 0x25, 0xa7,
    ];
    if !ct_eq(&sha384_digest(b"abc"), &SHA384_ABC) {
        return false;
    }

    // 2. RFC 5246 P_SHA256 PRF known-answer vectors + master secret (standard vs EMS)
    let pms = [0x42u8; 32];
    let c_rand = [0x11u8; 32];
    let s_rand = [0x22u8; 32];
    let hs_hash = [0x33u8; 32];

    const EXPECTED_PRF: [u8; 48] = [
        0x41, 0x8a, 0x9b, 0xe3, 0x6f, 0x1c, 0x62, 0xde, 0x29, 0x04, 0x25, 0x42, 0xe6, 0x16, 0x1a,
        0x5b, 0x20, 0x4c, 0x96, 0xe8, 0xa8, 0x8a, 0x0d, 0x47, 0x86, 0xba, 0xdd, 0xad, 0x8b, 0xb9,
        0x84, 0x2c, 0x9c, 0xbd, 0x8f, 0xaf, 0x63, 0x2f, 0x20, 0x39, 0x38, 0x04, 0xc6, 0x3b, 0x45,
        0x6b, 0x31, 0xc6,
    ];
    const EXPECTED_MS_STD: [u8; 48] = [
        0xd8, 0x08, 0x39, 0x8e, 0x72, 0x82, 0x3c, 0x23, 0xc1, 0xdf, 0x49, 0x68, 0x29, 0xd5, 0x87,
        0x94, 0x88, 0x1a, 0x03, 0xa3, 0x7a, 0xd6, 0x9d, 0x46, 0xa8, 0x17, 0xbb, 0x0c, 0x1a, 0xa7,
        0x23, 0xbe, 0x54, 0xfb, 0x2d, 0x65, 0x0c, 0xa5, 0x35, 0xf8, 0xd1, 0xf5, 0x9a, 0xad, 0x1b,
        0xa0, 0x7c, 0x10,
    ];
    const EXPECTED_MS_EMS: [u8; 48] = [
        0xcd, 0x5d, 0x9a, 0x7e, 0x6e, 0xe1, 0xbe, 0xfb, 0x1b, 0x53, 0xfc, 0x18, 0xaa, 0xd1, 0x15,
        0xb3, 0xb0, 0x88, 0xda, 0x3b, 0x29, 0x00, 0x5a, 0x9c, 0x3c, 0x19, 0xe9, 0x22, 0x2f, 0x64,
        0x83, 0x38, 0xe5, 0x27, 0x4e, 0x3b, 0xb6, 0x74, 0x28, 0x50, 0x15, 0xbd, 0x0f, 0xdd, 0xc5,
        0x06, 0x10, 0xe2,
    ];

    let prf_a = tls12_prf_sha256(&pms, b"test label", &c_rand, 48);
    let prf_c = tls12_prf_sha256(&pms, b"other label", &c_rand, 48);
    if !ct_eq(&prf_a, &EXPECTED_PRF) || ct_eq(&prf_a, &prf_c) {
        return false;
    }

    let ms_std = tls12_derive_master_secret(&pms, &c_rand, &s_rand, &hs_hash, false);
    let ms_ems = tls12_derive_master_secret(&pms, &c_rand, &s_rand, &hs_hash, true);
    if !ct_eq(&ms_std, &EXPECTED_MS_STD) || !ct_eq(&ms_ems, &EXPECTED_MS_EMS) {
        return false;
    }

    // 3. RFC 5288 AES-128-GCM TLS 1.2 record round-trip + key separation + tamper/AAD/seq rejection
    let (mut gcm_tx, mut gcm_srv_rx) =
        tls12_derive_traffic_keys(TlsCipher::EcdheRsaAes128GcmSha256, &ms_ems, &s_rand, &c_rand);
    let (mut gcm_rx, _) =
        tls12_derive_traffic_keys(TlsCipher::EcdheRsaAes128GcmSha256, &ms_ems, &s_rand, &c_rand);
    let msg = b"GET / HTTP/1.1\r\nHost: qq.com\r\n\r\n";
    let gcm_rec = gcm_tx.encrypt_record(0x17, msg);
    if gcm_rec.len() != 5 + 8 + msg.len() + 16 {
        return false;
    }
    let mut gcm_hdr = [0u8; 5];
    gcm_hdr.copy_from_slice(&gcm_rec[..5]);
    let gcm_body = &gcm_rec[5..];
    if gcm_srv_rx.decrypt_record(&gcm_hdr, gcm_body).is_ok() {
        return false;
    }
    let Ok((ct, pt)) = gcm_rx.decrypt_record(&gcm_hdr, gcm_body) else {
        return false;
    };
    if ct != 0x17 || pt != msg {
        return false;
    }
    let (mut gcm_rx_bad, _) =
        tls12_derive_traffic_keys(TlsCipher::EcdheRsaAes128GcmSha256, &ms_ems, &s_rand, &c_rand);
    let mut bad_ct = gcm_body.to_vec();
    bad_ct[10] ^= 0x01;
    let mut bad_nonce = gcm_body.to_vec();
    bad_nonce[0] ^= 0x01;
    let mut bad_hdr = gcm_hdr;
    bad_hdr[0] = 0x16;
    if gcm_rx_bad.decrypt_record(&gcm_hdr, &bad_ct).is_ok()
        || gcm_rx_bad.decrypt_record(&gcm_hdr, &bad_nonce).is_ok()
        || gcm_rx_bad.decrypt_record(&bad_hdr, gcm_body).is_ok()
    {
        return false;
    }
    // Wrong sequence number must fail AAD authentication
    let mut gcm_rx_seq = gcm_rx_bad;
    gcm_rx_seq.seq = 1;
    if gcm_rx_seq.decrypt_record(&gcm_hdr, gcm_body).is_ok() {
        return false;
    }

    // 4. RFC 7905 ChaCha20-Poly1305 TLS 1.2 record round-trip + key separation + tamper/AAD/seq rejection
    let (mut cc_tx, mut cc_srv_rx) = tls12_derive_traffic_keys(
        TlsCipher::EcdheRsaChaCha20Poly1305Sha256,
        &ms_ems,
        &s_rand,
        &c_rand,
    );
    let (mut cc_rx, _) = tls12_derive_traffic_keys(
        TlsCipher::EcdheRsaChaCha20Poly1305Sha256,
        &ms_ems,
        &s_rand,
        &c_rand,
    );
    let cc_rec = cc_tx.encrypt_record(0x17, msg);
    if cc_rec.len() != 5 + msg.len() + 16 {
        return false;
    }
    let mut cc_hdr = [0u8; 5];
    cc_hdr.copy_from_slice(&cc_rec[..5]);
    let cc_body = &cc_rec[5..];
    if cc_srv_rx.decrypt_record(&cc_hdr, cc_body).is_ok() {
        return false;
    }
    let Ok((ct2, pt2)) = cc_rx.decrypt_record(&cc_hdr, cc_body) else {
        return false;
    };
    if ct2 != 0x17 || pt2 != msg {
        return false;
    }
    let (mut cc_rx_bad, _) = tls12_derive_traffic_keys(
        TlsCipher::EcdheRsaChaCha20Poly1305Sha256,
        &ms_ems,
        &s_rand,
        &c_rand,
    );
    let mut cc_bad_ct = cc_body.to_vec();
    cc_bad_ct[2] ^= 0x01;
    let mut cc_bad_hdr = cc_hdr;
    cc_bad_hdr[0] = 0x15;
    if cc_rx_bad.decrypt_record(&cc_hdr, &cc_bad_ct).is_ok()
        || cc_rx_bad.decrypt_record(&cc_bad_hdr, cc_body).is_ok()
    {
        return false;
    }
    cc_rx_bad.seq = 1;
    if cc_rx_bad.decrypt_record(&cc_hdr, cc_body).is_ok() {
        return false;
    }

    // 5. TLS 1.2 Certificate list parser (no ctx_len, no per-entry ext_len)
    let cert_body: [u8; 16] = [
        0x00, 0x00, 0x0D, // total list length = 13
        0x00, 0x00, 0x03, 0x30, 0x01, 0x00, // cert 1 (3 bytes)
        0x00, 0x00, 0x04, 0x30, 0x02, 0x00, 0x00, // cert 2 (4 bytes)
    ];
    let parsed_certs = parse_tls12_certificate_chain(&cert_body);
    if parsed_certs.len() != 2 || !parse_tls12_certificate_chain(&[0x00]).is_empty() {
        return false;
    }

    // 6. P-256 ECDHE commutativity & ECDSA verification
    if !p256::self_test() {
        return false;
    }

    serial_println!("[wmos] tls12 selftest ok prf=ok aead_gcm=ok aead_chacha=ok p256_ecdh=ok");
    true
}

/// Inspects a TLS 1.3 / TLS 1.2 server endpoint without issuing an HTTP request.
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
