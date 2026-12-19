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
use crate::crypto::{self, chacha20, hmac};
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
