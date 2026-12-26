//! End-to-End Encrypted Zero-Knowledge Cloud Sync (`net/cloud.rs`).
//!
//! Derives a 256-bit client-side master key via PBKDF2-HMAC-SHA256 from the user passphrase,
//! encrypts Notes, Reminders, Cookies, and Custom CAs locally with RFC 8439 ChaCha20-Poly1305
//! before uploading opaque ciphertext blobs to any HTTP/HTTPS WMOS Cloud Sync server
//! (`tools/wmos_cloud_sync.py`), and authenticates + restores on `cloud pull`.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::arch::asm;
use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicBool, Ordering};

use crate::arch::cpu;
use crate::crypto::{self, chacha20, hmac, sha256};
use crate::fs;
use crate::net::{self, tcp, tls};
use crate::serial_println;

const CLOUD_PBKDF2_ITERS: u32 = 1000;
const SYNC_PATHS: [&str; 4] = [
    "home/wmos/Documents/cloud_secret.txt",
    "home/wmos/Documents/notes.txt",
    "disk/reminders.cfg",
    "disk/cookies.cfg",
];

#[derive(Clone)]
pub struct CloudSession {
    pub endpoint: String,
    pub user: String,
    pub master_key: [u8; 32],
    pub pushes: u32,
    pub pulls: u32,
}

struct CloudLock {
    locked: AtomicBool,
    inner: UnsafeCell<Option<CloudSession>>,
}

unsafe impl Sync for CloudLock {}

static CLOUD: CloudLock = CloudLock {
    locked: AtomicBool::new(false),
    inner: UnsafeCell::new(None),
};

struct Guard<'a> {
    lock: &'a CloudLock,
    saved_if: bool,
}

impl<'a> Guard<'a> {
    fn acquire(lock: &'a CloudLock) -> Self {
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

    fn inner_mut(&mut self) -> &mut Option<CloudSession> {
        unsafe { &mut *self.lock.inner.get() }
    }
}

impl Drop for Guard<'_> {
    fn drop(&mut self) {
        self.lock.locked.store(false, Ordering::Release);
        if self.saved_if {
            cpu::sti();
        }
    }
}

fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0F) as usize] as char);
    }
    out
}

fn hex_decode(s: &str) -> Option<Vec<u8>> {
    let trimmed = s.trim();
    if trimmed.len() % 2 != 0 {
        return None;
    }
    let bytes = trimmed.as_bytes();
    let mut out = Vec::with_capacity(bytes.len() / 2);
    let mut i = 0usize;
    while i < bytes.len() {
        let hi = hex_nibble(bytes[i])?;
        let lo = hex_nibble(bytes[i + 1])?;
        out.push((hi << 4) | lo);
        i += 2;
    }
    Some(out)
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn parse_endpoint(url: &str) -> Result<(bool, String, u16), &'static str> {
    let (is_https, rest) = if let Some(r) = url.strip_prefix("https://") {
        (true, r)
    } else if let Some(r) = url.strip_prefix("http://") {
        (false, r)
    } else {
        (false, url)
    };
    let host_port = rest.split('/').next().unwrap_or(rest).trim();
    if host_port.is_empty() {
        return Err("Invalid cloud sync URL");
    }
    if let Some((h, p)) = host_port.split_once(':') {
        let port = p.parse::<u16>().map_err(|_| "Invalid port")?;
        Ok((is_https, String::from(h), port))
    } else {
        Ok((is_https, String::from(host_port), if is_https { 443 } else { 80 }))
    }
}

/// Logs into a zero-knowledge WMOS Cloud Sync endpoint and derives the client-side 256-bit master key.
pub fn login(endpoint: &str, user: &str, passphrase: &str) -> Result<String, &'static str> {
    let _ = parse_endpoint(endpoint)?;
    if user.is_empty() || passphrase.len() < 4 {
        return Err("Usage: cloud login <http(s)://host:port> <user> <passphrase>");
    }
    let salt = format!("wmos-cloud-v36:{}", user);
    let master_key = hmac::pbkdf2_hmac_sha256(passphrase.as_bytes(), salt.as_bytes(), CLOUD_PBKDF2_ITERS);
    let key_fp = hex_encode(&master_key[..6]);
    {
        let mut g = Guard::acquire(&CLOUD);
        *g.inner_mut() = Some(CloudSession {
            endpoint: String::from(endpoint.trim_end_matches('/')),
            user: String::from(user),
            master_key,
            pushes: 0,
            pulls: 0,
        });
    }
    serial_println!("[wmos] cloud login ok user={} key_fp={}", user, key_fp);
    Ok(key_fp)
}

pub fn status() -> Option<CloudSession> {
    let mut g = Guard::acquire(&CLOUD);
    g.inner_mut().clone()
}

/// Packs & encrypts local user files with ChaCha20-Poly1305 and POSTs ciphertext to the zero-knowledge server.
pub fn push() -> Result<(usize, usize, usize), &'static str> {
    let sess = status().ok_or("Not logged into WMOS Cloud (run 'cloud login <url> <user> <pass>')")?;
    let (is_https, host, port) = parse_endpoint(&sess.endpoint)?;

    // Serialize bundle: count(u16) + [path_len(u16) + path + data_len(u32) + data]
    let mut plain = Vec::new();
    let mut items: Vec<(&str, Vec<u8>)> = Vec::new();
    for &p in &SYNC_PATHS {
        if let Some(bytes) = fs::read(p) {
            if bytes.len() <= 32 * 1024 {
                items.push((p, bytes));
            }
        }
    }
    plain.extend_from_slice(&(items.len() as u16).to_le_bytes());
    for (p, data) in &items {
        plain.extend_from_slice(&(p.len() as u16).to_le_bytes());
        plain.extend_from_slice(p.as_bytes());
        plain.extend_from_slice(&(data.len() as u32).to_le_bytes());
        plain.extend_from_slice(data);
    }

    let mut nonce = [0u8; 12];
    crypto::csprng_fill(&mut nonce);
    let aad = format!("wmos-cloud-v36:{}", sess.user);
    let ct = chacha20::seal(&sess.master_key, &nonce, aad.as_bytes(), &plain);

    let mut wire = Vec::with_capacity(12 + ct.len());
    wire.extend_from_slice(&nonce);
    wire.extend_from_slice(&ct);
    let payload_hex = format!("WMOS-CLOUD1:{}", hex_encode(&wire));

    let path = format!("/cloud/vault/{}", sess.user);
    let status_code = if is_https {
        tls::https_post_with_meta(&host, port, &path, "text/plain", payload_hex.as_bytes())?.status
    } else {
        let ip = net::parse_ipv4(&host).or_else(|| net::dns_resolve(&host).ok()).ok_or("Cloud DNS failed")?;
        tcp::http_post_body_host(ip, port, &host, &path, "text/plain", payload_hex.as_bytes())?.0
    };
    if status_code >= 400 {
        return Err("Cloud server rejected encrypted vault upload");
    }

    {
        let mut g = Guard::acquire(&CLOUD);
        if let Some(s) = g.inner_mut().as_mut() {
            s.pushes = s.pushes.saturating_add(1);
        }
    }
    serial_println!(
        "[wmos] cloud push ok user={} files={} plain={} cipher={}",
        sess.user,
        items.len(),
        plain.len(),
        payload_hex.len()
    );
    Ok((items.len(), plain.len(), payload_hex.len()))
}

/// Fetches ciphertext vault from server, authenticates & decrypts locally with ChaCha20-Poly1305, and restores files.
pub fn pull() -> Result<(usize, usize), &'static str> {
    let sess = status().ok_or("Not logged into WMOS Cloud")?;
    let (is_https, host, port) = parse_endpoint(&sess.endpoint)?;
    let path = format!("/cloud/vault/{}", sess.user);

    let body = if is_https {
        tls::https_get_with_meta(&host, port, &path)?.body
    } else {
        let ip = net::parse_ipv4(&host).or_else(|| net::dns_resolve(&host).ok()).ok_or("Cloud DNS failed")?;
        tcp::http_get_body_host(ip, port, &host, &path)?
    };
    let text = String::from_utf8_lossy(&body);
    let hex_part = text
        .trim()
        .strip_prefix("WMOS-CLOUD1:")
        .ok_or("Invalid cloud ciphertext envelope")?;
    let wire = hex_decode(hex_part).ok_or("Corrupted hex ciphertext")?;
    if wire.len() < 28 {
        return Err("Truncated cloud ciphertext");
    }
    let mut nonce = [0u8; 12];
    nonce.copy_from_slice(&wire[..12]);
    let aad = format!("wmos-cloud-v36:{}", sess.user);
    let plain = chacha20::open(&sess.master_key, &nonce, aad.as_bytes(), &wire[12..])?;

    if plain.len() < 2 {
        return Err("Empty cloud bundle");
    }
    let count = u16::from_le_bytes([plain[0], plain[1]]) as usize;
    let mut pos = 2usize;
    let mut restored = 0usize;
    for _ in 0..count {
        if pos + 2 > plain.len() {
            break;
        }
        let plen = u16::from_le_bytes([plain[pos], plain[pos + 1]]) as usize;
        pos += 2;
        if pos + plen + 4 > plain.len() {
            break;
        }
        let fpath = String::from(String::from_utf8_lossy(&plain[pos..pos + plen]));
        pos += plen;
        let dlen = u32::from_le_bytes([plain[pos], plain[pos + 1], plain[pos + 2], plain[pos + 3]]) as usize;
        pos += 4;
        if pos + dlen > plain.len() {
            break;
        }
        let fdata = &plain[pos..pos + dlen];
        pos += dlen;
        if fs::write(&fpath, fdata).is_ok() {
            restored += 1;
        }
    }

    {
        let mut g = Guard::acquire(&CLOUD);
        if let Some(s) = g.inner_mut().as_mut() {
            s.pulls = s.pulls.saturating_add(1);
        }
    }
    serial_println!(
        "[wmos] cloud pull ok user={} restored={} plain={}",
        sess.user,
        restored,
        plain.len()
    );
    Ok((restored, plain.len()))
}

// ============================================================================
// Multi-Domain E2EE Cloud Sync & Incremental Delta Engine (v82.0.0)
// ============================================================================

/// Wire prefix identifying authenticated v2 multi-domain E2EE sync envelopes.
#[allow(dead_code)]
pub const SYNC2_MAGIC: &[u8; 11] = b"WMOS-SYNC2:";

const SYNC2_VERSION: u8 = 2;
const SYNC2_NONCE_LEN: usize = 16;
const SYNC2_HEADER_LEN: usize = 11 + 1 + 1 + SYNC2_NONCE_LEN + 4;
const SYNC2_TAG_LEN: usize = 32;

/// Isolated user-data domains synchronized end-to-end encrypted by WMOS Cloud.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
#[repr(u8)]
pub enum CloudSyncDomain {
    Wallpaper = 1,
    Notes = 2,
    Calendar = 3,
    Contacts = 4,
    MailDrafts = 5,
    KeychainPasskeys = 6,
    UniversalClipboard = 7,
}

impl CloudSyncDomain {
    /// Canonical ordered list of all seven WMOS Cloud sync domains.
    #[allow(dead_code)]
    pub const ALL: [CloudSyncDomain; 7] = [
        Self::Wallpaper,
        Self::Notes,
        Self::Calendar,
        Self::Contacts,
        Self::MailDrafts,
        Self::KeychainPasskeys,
        Self::UniversalClipboard,
    ];

    /// Encodes the sync domain as its stable wire discriminator byte.
    #[allow(dead_code)]
    pub const fn as_u8(self) -> u8 {
        self as u8
    }

    /// Decodes a wire discriminator byte back into a [`CloudSyncDomain`].
    #[allow(dead_code)]
    pub const fn from_u8(v: u8) -> Option<Self> {
        match v {
            1 => Some(Self::Wallpaper),
            2 => Some(Self::Notes),
            3 => Some(Self::Calendar),
            4 => Some(Self::Contacts),
            5 => Some(Self::MailDrafts),
            6 => Some(Self::KeychainPasskeys),
            7 => Some(Self::UniversalClipboard),
            _ => None,
        }
    }

    /// Returns the canonical ASCII domain identifier.
    #[allow(dead_code)]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Wallpaper => "wallpaper",
            Self::Notes => "notes",
            Self::Calendar => "calendar",
            Self::Contacts => "contacts",
            Self::MailDrafts => "mail_drafts",
            Self::KeychainPasskeys => "keychain_passkeys",
            Self::UniversalClipboard => "universal_clipboard",
        }
    }

    /// Parses a domain name (case-insensitive) into a [`CloudSyncDomain`].
    #[allow(dead_code)]
    pub fn from_str(s: &str) -> Option<Self> {
        let low = s.trim().to_ascii_lowercase();
        match low.as_str() {
            "wallpaper" => Some(Self::Wallpaper),
            "notes" => Some(Self::Notes),
            "calendar" => Some(Self::Calendar),
            "contacts" => Some(Self::Contacts),
            "mail_drafts" | "maildrafts" => Some(Self::MailDrafts),
            "keychain_passkeys" | "passkeys" | "keychain" => Some(Self::KeychainPasskeys),
            "universal_clipboard" | "clipboard" => Some(Self::UniversalClipboard),
            _ => None,
        }
    }
}

/// Signed/hashed per-account sync manifest recording each domain's SHA-256 digest and byte length.
#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CloudSyncManifest {
    pub account: String,
    pub revision: u64,
    pub domain_hashes: Vec<(CloudSyncDomain, [u8; 32], usize)>,
}

impl CloudSyncManifest {
    /// Creates an empty manifest for `account` at `revision`.
    #[allow(dead_code)]
    pub fn new(account: &str, revision: u64) -> Self {
        Self {
            account: String::from(account),
            revision,
            domain_hashes: Vec::new(),
        }
    }

    /// Records or replaces a domain's precomputed SHA-256 content hash and payload byte length.
    #[allow(dead_code)]
    pub fn set_domain_hash(&mut self, domain: CloudSyncDomain, hash: [u8; 32], byte_len: usize) {
        if let Some(slot) = self.domain_hashes.iter_mut().find(|(d, _, _)| *d == domain) {
            slot.1 = hash;
            slot.2 = byte_len;
        } else {
            self.domain_hashes.push((domain, hash, byte_len));
        }
    }

    /// Hashes `payload` with FIPS 180-4 SHA-256 and updates `domain` in this manifest.
    #[allow(dead_code)]
    pub fn set_domain_payload(&mut self, domain: CloudSyncDomain, payload: &[u8]) {
        let digest = sha256::digest(payload);
        self.set_domain_hash(domain, digest, payload.len());
    }

    /// Looks up `(sha256_hash, byte_len)` for `domain`, if present.
    #[allow(dead_code)]
    pub fn entry_for(&self, domain: CloudSyncDomain) -> Option<([u8; 32], usize)> {
        self.domain_hashes
            .iter()
            .find(|(d, _, _)| *d == domain)
            .map(|(_, h, len)| (*h, *len))
    }
}

fn derive_sync2_subkeys(
    master_key: &[u8; 32],
    domain: CloudSyncDomain,
    nonce: &[u8; SYNC2_NONCE_LEN],
) -> ([u8; 32], [u8; 32]) {
    let mut enc_ctx = [0u8; 15 + 1 + SYNC2_NONCE_LEN];
    enc_ctx[..15].copy_from_slice(b"WMOS-SYNC2-ENC:");
    enc_ctx[15] = domain.as_u8();
    enc_ctx[16..].copy_from_slice(nonce);

    let mut mac_ctx = [0u8; 15 + 1 + SYNC2_NONCE_LEN];
    mac_ctx[..15].copy_from_slice(b"WMOS-SYNC2-MAC:");
    mac_ctx[15] = domain.as_u8();
    mac_ctx[16..].copy_from_slice(nonce);

    (
        hmac::hmac_sha256(master_key, &enc_ctx),
        hmac::hmac_sha256(master_key, &mac_ctx),
    )
}

fn sha256_ctr_xor(
    enc_key: &[u8; 32],
    domain: CloudSyncDomain,
    nonce: &[u8; SYNC2_NONCE_LEN],
    buf: &mut [u8],
) {
    let mut offset = 0usize;
    let mut ctr: u32 = 0;
    while offset < buf.len() {
        let mut h = sha256::Sha256::new();
        h.update(b"WMOS-SYNC2-KS:");
        h.update(enc_key);
        h.update(nonce);
        h.update(&[domain.as_u8()]);
        h.update(&ctr.to_le_bytes());
        let ks = h.finalize();

        let take = (buf.len() - offset).min(32);
        for i in 0..take {
            buf[offset + i] ^= ks[i];
        }
        offset += take;
        ctr = ctr.wrapping_add(1);
    }
}

/// Encrypts and authenticates a single [`CloudSyncDomain`] payload into a `WMOS-SYNC2:` E2EE envelope.
///
/// Uses per-envelope 128-bit CSPRNG nonces, HMAC-SHA256 domain-separated subkeys,
/// SHA-256 CTR stream encryption (zero plaintext leakage), and Encrypt-then-MAC HMAC-SHA256.
#[allow(dead_code)]
pub fn build_e2ee_sync_envelope(
    domain: CloudSyncDomain,
    payload: &[u8],
    master_key: &[u8; 32],
) -> Vec<u8> {
    let mut nonce = [0u8; SYNC2_NONCE_LEN];
    crypto::csprng_fill(&mut nonce);

    let (enc_key, mac_key) = derive_sync2_subkeys(master_key, domain, &nonce);

    let mut ciphertext = Vec::with_capacity(payload.len());
    ciphertext.extend_from_slice(payload);
    sha256_ctr_xor(&enc_key, domain, &nonce, &mut ciphertext);

    let payload_len_u32 = payload.len().min(u32::MAX as usize) as u32;
    let mut envelope =
        Vec::with_capacity(SYNC2_HEADER_LEN + ciphertext.len() + SYNC2_TAG_LEN);
    envelope.extend_from_slice(SYNC2_MAGIC);
    envelope.push(SYNC2_VERSION);
    envelope.push(domain.as_u8());
    envelope.extend_from_slice(&nonce);
    envelope.extend_from_slice(&payload_len_u32.to_le_bytes());
    envelope.extend_from_slice(&ciphertext);

    let tag = hmac::hmac_sha256(&mac_key, &envelope);
    envelope.extend_from_slice(&tag);
    envelope
}

/// Authenticates and decrypts a `WMOS-SYNC2:` E2EE envelope using constant-time HMAC-SHA256 verification.
#[allow(dead_code)]
pub fn open_e2ee_sync_envelope(
    envelope: &[u8],
    master_key: &[u8; 32],
) -> Result<(CloudSyncDomain, Vec<u8>), &'static str> {
    if envelope.len() < SYNC2_HEADER_LEN + SYNC2_TAG_LEN {
        return Err("Truncated WMOS-SYNC2 envelope");
    }
    if &envelope[..SYNC2_MAGIC.len()] != SYNC2_MAGIC {
        return Err("Invalid WMOS-SYNC2 magic");
    }
    if envelope[11] != SYNC2_VERSION {
        return Err("Unsupported WMOS-SYNC2 version");
    }
    let domain = CloudSyncDomain::from_u8(envelope[12]).ok_or("Unknown CloudSyncDomain")?;

    let mut nonce = [0u8; SYNC2_NONCE_LEN];
    nonce.copy_from_slice(&envelope[13..13 + SYNC2_NONCE_LEN]);
    let len_off = 13 + SYNC2_NONCE_LEN;
    let payload_len = u32::from_le_bytes([
        envelope[len_off],
        envelope[len_off + 1],
        envelope[len_off + 2],
        envelope[len_off + 3],
    ]) as usize;

    let expected_total = SYNC2_HEADER_LEN
        .checked_add(payload_len)
        .and_then(|n| n.checked_add(SYNC2_TAG_LEN))
        .ok_or("Overflow in WMOS-SYNC2 payload length")?;
    if envelope.len() != expected_total {
        return Err("Mismatched WMOS-SYNC2 envelope length");
    }

    let auth_end = SYNC2_HEADER_LEN + payload_len;
    let (enc_key, mac_key) = derive_sync2_subkeys(master_key, domain, &nonce);
    let expected_tag = hmac::hmac_sha256(&mac_key, &envelope[..auth_end]);
    if !hmac::ct_eq(&expected_tag, &envelope[auth_end..]) {
        return Err("WMOS-SYNC2 HMAC authentication failed");
    }

    let mut plain = Vec::with_capacity(payload_len);
    plain.extend_from_slice(&envelope[SYNC2_HEADER_LEN..auth_end]);
    sha256_ctr_xor(&enc_key, domain, &nonce, &mut plain);
    Ok((domain, plain))
}

/// Computes an incremental delta sync plan `(domains_to_push, domains_to_pull)` between
/// `local` and `remote` manifests using SHA-256 content hashes and last-writer-wins revision resolution.
#[allow(dead_code)]
pub fn compute_delta_plan(
    local: &CloudSyncManifest,
    remote: &CloudSyncManifest,
) -> (Vec<CloudSyncDomain>, Vec<CloudSyncDomain>) {
    let mut to_push = Vec::new();
    let mut to_pull = Vec::new();

    for domain in CloudSyncDomain::ALL {
        match (local.entry_for(domain), remote.entry_for(domain)) {
            (None, None) => {}
            (Some(_), None) => to_push.push(domain),
            (None, Some(_)) => to_pull.push(domain),
            (Some((lh, llen)), Some((rh, rlen))) => {
                if lh == rh && llen == rlen {
                    continue;
                }
                if local.revision > remote.revision {
                    to_push.push(domain);
                } else {
                    to_pull.push(domain);
                }
            }
        }
    }

    (to_push, to_pull)
}

fn contains_subslice(haystack: &[u8], needle: &[u8]) -> bool {
    if needle.is_empty() || needle.len() > haystack.len() {
        return false;
    }
    haystack.windows(needle.len()).any(|w| w == needle)
}

/// Verifies WMOS v76 multi-domain E2EE envelopes (all 7 domains, zero plaintext leak,
/// tamper & wrong-key rejection) and incremental delta sync planning.
#[allow(dead_code)]
pub fn cloud_v76_selftest() -> bool {
    let master_key = hmac::pbkdf2_hmac_sha256(b"wmos-passkey-vault-v76", b"wmos-cloud-salt", 8);
    let mut wrong_key = master_key;
    wrong_key[0] ^= 0xFF;

    let domain_samples: [(CloudSyncDomain, &[u8]); 7] = [
        (CloudSyncDomain::Wallpaper, b"SEQUOIA_4K_WALLPAPER_HDR_TOKEN"),
        (CloudSyncDomain::Notes, b"SECRET_NOTE_PROJECT_APOLLO_2026"),
        (CloudSyncDomain::Calendar, b"MEETING_BOARD_CONFIDENTIAL_0900"),
        (CloudSyncDomain::Contacts, b"CONTACT_ALICE_CHEN_PRIVATE_KEY"),
        (CloudSyncDomain::MailDrafts, b"DRAFT_EXECUTIVE_ROADMAP_V76"),
        (CloudSyncDomain::KeychainPasskeys, b"PASSKEY_WEBAUTHN_CRED_994411"),
        (CloudSyncDomain::UniversalClipboard, b"CLIPBOARD_OTP_TOKEN_772198"),
    ];

    for (domain, payload) in domain_samples {
        let env1 = build_e2ee_sync_envelope(domain, payload, &master_key);
        let env2 = build_e2ee_sync_envelope(domain, payload, &master_key);
        if !env1.starts_with(SYNC2_MAGIC) || env1 == env2 {
            return false;
        }
        // Zero plaintext leakage check
        if contains_subslice(&env1, payload) || contains_subslice(&env1, &payload[..8]) {
            return false;
        }
        // Valid authenticated decryption
        let Ok((dec_domain, dec_plain)) = open_e2ee_sync_envelope(&env1, &master_key) else {
            return false;
        };
        if dec_domain != domain || dec_plain.as_slice() != payload {
            return false;
        }
        // Wrong key must be rejected
        if open_e2ee_sync_envelope(&env1, &wrong_key).is_ok() {
            return false;
        }
        // Tampered ciphertext byte must be rejected
        let mut bad_ct = env1.clone();
        bad_ct[SYNC2_HEADER_LEN] ^= 0x01;
        if open_e2ee_sync_envelope(&bad_ct, &master_key).is_ok() {
            return false;
        }
        // Tampered domain byte must be rejected
        let mut bad_dom = env1.clone();
        bad_dom[12] = if domain == CloudSyncDomain::Wallpaper {
            CloudSyncDomain::Notes.as_u8()
        } else {
            CloudSyncDomain::Wallpaper.as_u8()
        };
        if open_e2ee_sync_envelope(&bad_dom, &master_key).is_ok() {
            return false;
        }
        // Tampered HMAC tag must be rejected
        let mut bad_tag = env1;
        let last = bad_tag.len() - 1;
        bad_tag[last] ^= 0x80;
        if open_e2ee_sync_envelope(&bad_tag, &master_key).is_ok() {
            return false;
        }
    }

    // Incremental delta sync + LWW conflict resolution (local newer)
    let mut local_newer = CloudSyncManifest::new("alice@wmos.org", 12);
    local_newer.set_domain_payload(CloudSyncDomain::Wallpaper, b"wall-v1");
    local_newer.set_domain_payload(CloudSyncDomain::Notes, b"notes-v2-local");
    local_newer.set_domain_payload(CloudSyncDomain::Contacts, b"contacts-local-only");
    local_newer.set_domain_payload(CloudSyncDomain::KeychainPasskeys, b"passkeys-same");

    let mut remote_older = CloudSyncManifest::new("alice@wmos.org", 10);
    remote_older.set_domain_payload(CloudSyncDomain::Wallpaper, b"wall-v1");
    remote_older.set_domain_payload(CloudSyncDomain::Notes, b"notes-v1-remote");
    remote_older.set_domain_payload(CloudSyncDomain::Calendar, b"calendar-remote-only");
    remote_older.set_domain_payload(CloudSyncDomain::KeychainPasskeys, b"passkeys-same");

    let (push1, pull1) = compute_delta_plan(&local_newer, &remote_older);
    if push1 != alloc::vec![CloudSyncDomain::Notes, CloudSyncDomain::Contacts]
        || pull1 != alloc::vec![CloudSyncDomain::Calendar]
    {
        return false;
    }

    // Incremental delta sync + LWW conflict resolution (remote newer)
    let mut local_older = CloudSyncManifest::new("alice@wmos.org", 7);
    local_older.set_domain_payload(CloudSyncDomain::Wallpaper, b"wall-v1");
    local_older.set_domain_payload(CloudSyncDomain::Notes, b"notes-old");
    local_older.set_domain_payload(CloudSyncDomain::MailDrafts, b"draft-local");

    let mut remote_newer = CloudSyncManifest::new("alice@wmos.org", 11);
    remote_newer.set_domain_payload(CloudSyncDomain::Wallpaper, b"wall-v1");
    remote_newer.set_domain_payload(CloudSyncDomain::Notes, b"notes-remote-latest");
    remote_newer.set_domain_payload(CloudSyncDomain::UniversalClipboard, b"clip-remote");

    let (push2, pull2) = compute_delta_plan(&local_older, &remote_newer);
    push2 == alloc::vec![CloudSyncDomain::MailDrafts]
        && pull2 == alloc::vec![CloudSyncDomain::Notes, CloudSyncDomain::UniversalClipboard]
}
