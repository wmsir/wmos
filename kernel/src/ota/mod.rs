//! Self-verifying HTTP OTA firmware update engine with FIPS 180-4 SHA-256 + RFC 8032 Ed25519 signature verification.

pub mod ab;
pub mod delta;

use alloc::format;
use alloc::string::String;
use core::arch::asm;
use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicBool, Ordering};

use crate::arch::cpu;
use crate::crypto::{ed25519, sha256};
use crate::fs;
use crate::net::tcp;
use crate::serial_println;

const OTA_PUBKEY_DISK_PATH: &str = "disk/ota_pub.key";

/// Default WMOS Release Ed25519 Public Key (RFC 8032 reference key; overridable via `ota pubkey <64-hex>`).
const DEFAULT_OTA_PUBKEY: [u8; 32] = [
    0xd7, 0x5a, 0x98, 0x01, 0x82, 0xb1, 0x0a, 0xb7,
    0xd5, 0x4b, 0xfe, 0xd3, 0xc9, 0x64, 0x07, 0x3a,
    0x0e, 0xe1, 0x72, 0xf3, 0xda, 0xa6, 0x23, 0x25,
    0xaf, 0x02, 0x1a, 0x68, 0xf7, 0x07, 0x51, 0x1a,
];

struct OtaKeyLock {
    locked: AtomicBool,
    custom_pub: UnsafeCell<Option<[u8; 32]>>,
}

unsafe impl Sync for OtaKeyLock {}

static OTA_KEY: OtaKeyLock = OtaKeyLock {
    locked: AtomicBool::new(false),
    custom_pub: UnsafeCell::new(None),
};

static STRICT_MODE: AtomicBool = AtomicBool::new(false);

struct KeyGuard<'a> {
    lock: &'a OtaKeyLock,
    saved_if: bool,
}

impl<'a> KeyGuard<'a> {
    fn acquire(lock: &'a OtaKeyLock) -> Self {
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

    fn slot_mut(&mut self) -> &mut Option<[u8; 32]> {
        unsafe { &mut *self.lock.custom_pub.get() }
    }
}

impl Drop for KeyGuard<'_> {
    fn drop(&mut self) {
        self.lock.locked.store(false, Ordering::Release);
        if self.saved_if {
            cpu::sti();
        }
    }
}

/// Loads persisted custom enterprise Ed25519 OTA public key from `/disk/ota_pub.key`.
pub fn load_config_from_disk() {
    let Some(bytes) = fs::read(OTA_PUBKEY_DISK_PATH) else {
        return;
    };
    let text = String::from_utf8_lossy(&bytes);
    if let Some(first) = text.split_whitespace().next() {
        if let Some(pk) = ed25519::parse_hex::<32>(first) {
            let mut g = KeyGuard::acquire(&OTA_KEY);
            *g.slot_mut() = Some(pk);
        }
    }
}

/// Returns `(active_ed25519_pubkey, is_custom_key)`.
pub fn active_pubkey() -> ([u8; 32], bool) {
    let mut g = KeyGuard::acquire(&OTA_KEY);
    if let Some(pk) = *g.slot_mut() {
        (pk, true)
    } else {
        (DEFAULT_OTA_PUBKEY, false)
    }
}

/// Configures and persists a 32-byte (64-hex) Ed25519 public key for OTA signature verification.
pub fn set_pubkey(hex_key: &str) -> Result<String, &'static str> {
    let pk = ed25519::parse_hex::<32>(hex_key)
        .ok_or("Usage: ota pubkey <64-hex-ed25519-pubkey>")?;
    let hex_clean = ed25519::hex_encode(&pk);
    {
        let mut g = KeyGuard::acquire(&OTA_KEY);
        *g.slot_mut() = Some(pk);
    }
    if fs::is_disk_mounted() && !fs::is_disk_readonly() {
        let content = format!("{}\n", hex_clean);
        let _ = fs::write(OTA_PUBKEY_DISK_PATH, content.as_bytes());
    }
    serial_println!("[wmos] ota pubkey set ok pub={}", &hex_clean[..16]);
    Ok(hex_clean)
}

/// Enables or disables mandatory Ed25519 detached `.sig` enforcement for OTA downloads.
pub fn set_strict(on: bool) {
    STRICT_MODE.store(on, Ordering::Release);
    serial_println!("[wmos] ota strict={}", if on { "on" } else { "off" });
}

/// Returns `true` when OTA downloads reject payloads without a valid Ed25519 `.sig` signature.
#[inline]
pub fn is_strict() -> bool {
    STRICT_MODE.load(Ordering::Acquire)
}

/// Metadata returned after a SHA-256 (and optional/strict Ed25519) verified OTA download.
pub struct OtaResult {
    pub dest_path: String,
    pub bytes: usize,
    pub sha256: String,
    pub sig_verified: bool,
}

fn parse_sig_bytes(raw: &[u8]) -> Option<[u8; 64]> {
    if raw.len() == 64 {
        let mut sig = [0u8; 64];
        sig.copy_from_slice(raw);
        return Some(sig);
    }
    let text = core::str::from_utf8(raw).ok()?;
    let tok = text.split_whitespace().next()?;
    ed25519::parse_hex::<64>(tok)
}

/// Downloads `path`, `path.sha256`, and `path.sig` over HTTP, verifies SHA-256 + Ed25519, and stores the verified binary.
pub fn pull_verified(
    ip: [u8; 4],
    port: u16,
    path: &str,
    dest_name: &str,
) -> Result<OtaResult, &'static str> {
    let payload = tcp::http_get_body(ip, port, path)?;
    let sha_path = format!("{}.sha256", path);
    let sha_bytes = tcp::http_get_body(ip, port, &sha_path)?;

    let sha_text = String::from_utf8_lossy(&sha_bytes);
    let expected = sha_text
        .split_whitespace()
        .next()
        .ok_or("Empty OTA SHA-256 file")?;

    if expected.len() != 64 || !expected.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("Malformed OTA SHA-256 digest");
    }

    let actual = sha256::hex(&payload);
    if !actual.eq_ignore_ascii_case(expected) {
        return Err("OTA SHA-256 verification failed");
    }

    // Detached Ed25519 signature verification (`<path>.sig`: 128-hex or 64 raw bytes)
    let sig_path = format!("{}.sig", path);
    let (pubkey, _) = active_pubkey();
    let sig_verified = match tcp::http_get_body(ip, port, &sig_path) {
        Ok(sig_raw) => {
            let Some(sig) = parse_sig_bytes(&sig_raw) else {
                serial_println!("[wmos] ota ed25519 tamper rejected path={} reason=malformed", path);
                return Err("Malformed OTA Ed25519 .sig signature");
            };
            if !ed25519::verify(&pubkey, &payload, &sig) {
                serial_println!("[wmos] ota ed25519 tamper rejected path={}", path);
                return Err("OTA Ed25519 signature verification failed");
            }
            let pk_hex = ed25519::hex_encode(&pubkey);
            serial_println!(
                "[wmos] ota ed25519 verified ok pub={} path={}",
                &pk_hex[..16],
                path
            );
            true
        }
        Err(_) => {
            if is_strict() {
                serial_println!("[wmos] ota ed25519 missing rejected path={}", path);
                return Err("OTA strict mode requires valid .sig Ed25519 signature");
            }
            false
        }
    };

    let clean_dest = dest_name.trim().trim_start_matches('/');
    if clean_dest.is_empty() || clean_dest.contains("..") {
        return Err("Invalid OTA destination name");
    }

    let dest_path = if fs::is_disk_mounted() && !fs::is_disk_readonly() {
        let disk_key = format!("disk/{}", clean_dest);
        fs::write(&disk_key, &payload)?;
        format!("/disk/{}", clean_dest)
    } else {
        fs::write(clean_dest, &payload)?;
        String::from(clean_dest)
    };

    serial_println!(
        "[wmos] ota verified sha256={} sig={} dest={} bytes={}",
        actual,
        sig_verified,
        dest_path,
        payload.len()
    );

    Ok(OtaResult {
        dest_path,
        bytes: payload.len(),
        sha256: actual,
        sig_verified,
    })
}
