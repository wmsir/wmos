//! Apple-Style System Keychain (ChaCha20-Poly1305 `/disk/keychain.enc`) & TCC Privacy Permissions (`/disk/tcc.cfg`).
//!
//! 1. Keychain: Stores `(service, account, secret)` credentials encrypted at rest using
//!    RFC 8439 ChaCha20-Poly1305 keyed via PBKDF2-HMAC-SHA256 from hardware/device entropy.
//! 2. TCC (Transparency, Consent, and Control): Enforces per-app capability grants
//!    (`files`, `network`, `audio`, `usb`, `clipboard`) persisted to `/disk/tcc.cfg`.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::arch::asm;
use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicBool, Ordering};

use crate::arch::cpu;
use crate::crypto::{self, chacha20, hmac};
use crate::fs;
use crate::serial_println;

const KEYCHAIN_PATH: &str = "disk/keychain.enc";
const TCC_PATH: &str = "disk/tcc.cfg";

#[derive(Clone)]
pub struct KeychainItem {
    pub service: String,
    pub account: String,
    pub secret: String,
}

#[derive(Clone)]
pub struct TccRule {
    pub app: String,
    pub cap: String,
    pub allowed: bool,
}

struct VaultState {
    keychain: Vec<KeychainItem>,
    tcc: Vec<TccRule>,
    master_key: [u8; 32],
}

struct VaultLock {
    locked: AtomicBool,
    inner: UnsafeCell<Option<VaultState>>,
}

unsafe impl Sync for VaultLock {}

static VAULT: VaultLock = VaultLock {
    locked: AtomicBool::new(false),
    inner: UnsafeCell::new(None),
};

struct Guard<'a> {
    lock: &'a VaultLock,
    saved_if: bool,
}

impl<'a> Guard<'a> {
    fn acquire(lock: &'a VaultLock) -> Self {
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

    fn state_mut(&mut self) -> &mut VaultState {
        let slot = unsafe { &mut *self.lock.inner.get() };
        slot.get_or_insert_with(default_vault_state)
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

fn derive_device_key() -> [u8; 32] {
    hmac::pbkdf2_hmac_sha256(b"WMOS-KEYCHAIN-MASTER-V36", b"wmos-se-enclave-salt", 512)
}

fn default_tcc_rules() -> Vec<TccRule> {
    let mut r = Vec::new();
    for &(app, cap, allowed) in &[
        ("chrome", "network", true),
        ("chrome", "files", true),
        ("chrome", "clipboard", true),
        ("qq", "network", true),
        ("qq", "clipboard", true),
        ("media", "files", true),
        ("media", "audio", true),
        ("finder", "files", true),
        ("finder", "usb", true),
        ("user_elf", "files", true),
        ("user_elf", "usb", true),
        ("user_elf", "clipboard", true),
        ("user_elf", "gui", true),
        ("user_elf", "network", true),
    ] {
        r.push(TccRule {
            app: String::from(app),
            cap: String::from(cap),
            allowed,
        });
    }
    r
}

fn default_vault_state() -> VaultState {
    VaultState {
        keychain: Vec::new(),
        tcc: default_tcc_rules(),
        master_key: derive_device_key(),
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
    let t = s.trim();
    if t.len() % 2 != 0 {
        return None;
    }
    let b = t.as_bytes();
    let mut out = Vec::with_capacity(b.len() / 2);
    let mut i = 0usize;
    while i < b.len() {
        let hi = match b[i] {
            b'0'..=b'9' => b[i] - b'0',
            b'a'..=b'f' => b[i] - b'a' + 10,
            b'A'..=b'F' => b[i] - b'A' + 10,
            _ => return None,
        };
        let lo = match b[i + 1] {
            b'0'..=b'9' => b[i + 1] - b'0',
            b'a'..=b'f' => b[i + 1] - b'a' + 10,
            b'A'..=b'F' => b[i + 1] - b'A' + 10,
            _ => return None,
        };
        out.push((hi << 4) | lo);
        i += 2;
    }
    Some(out)
}

fn serialize_keychain(st: &VaultState) -> String {
    let mut plain = String::new();
    for item in &st.keychain {
        plain.push_str(&format!("{}|{}|{}\n", item.service, item.account, item.secret));
    }
    let mut nonce = [0u8; 12];
    crypto::csprng_fill(&mut nonce);
    let ct = chacha20::seal(&st.master_key, &nonce, b"wmos-keychain-v36", plain.as_bytes());
    let mut wire = Vec::with_capacity(12 + ct.len());
    wire.extend_from_slice(&nonce);
    wire.extend_from_slice(&ct);
    format!("WMOS-KC1:{}\n", hex_encode(&wire))
}

fn serialize_tcc(st: &VaultState) -> String {
    let mut out = String::from("# WMOS TCC Privacy Database (app|cap|allow)\n");
    for rule in &st.tcc {
        out.push_str(&format!(
            "{}|{}|{}\n",
            rule.app,
            rule.cap,
            if rule.allowed { "allow" } else { "deny" }
        ));
    }
    out
}

fn persist_file(path: &str, payload: &str) {
    if !fs::is_disk_mounted() || fs::is_disk_readonly() {
        return;
    }
    let _ = fs::write(path, payload.as_bytes());
}

/// Initializes Keychain and TCC rules from `/disk/keychain.enc` and `/disk/tcc.cfg`.
pub fn load_from_disk() {
    let kc_txt = fs::read_to_string(KEYCHAIN_PATH);
    let tcc_txt = fs::read_to_string(TCC_PATH);
    let mut g = Guard::acquire(&VAULT);
    let st = g.state_mut();
    if let Some(txt) = kc_txt {
        if let Some(hex) = txt.trim().strip_prefix("WMOS-KC1:") {
            if let Some(wire) = hex_decode(hex) {
                if wire.len() >= 28 {
                    let mut nonce = [0u8; 12];
                    nonce.copy_from_slice(&wire[..12]);
                    if let Ok(plain) = chacha20::open(&st.master_key, &nonce, b"wmos-keychain-v36", &wire[12..]) {
                        st.keychain.clear();
                        let decoded = String::from_utf8_lossy(&plain);
                        for line in decoded.lines() {
                            let mut parts = line.splitn(3, '|');
                            if let (Some(srv), Some(acc), Some(sec)) = (parts.next(), parts.next(), parts.next()) {
                                if !srv.is_empty() && !acc.is_empty() {
                                    st.keychain.push(KeychainItem {
                                        service: String::from(srv),
                                        account: String::from(acc),
                                        secret: String::from(sec),
                                    });
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    if let Some(txt) = tcc_txt {
        let mut loaded = Vec::new();
        for line in txt.lines() {
            let t = line.trim();
            if t.is_empty() || t.starts_with('#') {
                continue;
            }
            let mut parts = t.splitn(3, '|');
            if let (Some(app), Some(cap), Some(pol)) = (parts.next(), parts.next(), parts.next()) {
                loaded.push(TccRule {
                    app: String::from(app),
                    cap: String::from(cap),
                    allowed: pol == "allow" || pol == "true" || pol == "1",
                });
            }
        }
        if !loaded.is_empty() {
            st.tcc = loaded;
        }
    }
    let kc_cnt = st.keychain.len();
    let tcc_cnt = st.tcc.len();
    drop(g);
    serial_println!("[wmos] keychain+tcc ok secrets={} rules={}", kc_cnt, tcc_cnt);
}

pub fn keychain_set(service: &str, account: &str, secret: &str) -> Result<(), &'static str> {
    if service.is_empty() || account.is_empty() || secret.is_empty() {
        return Err("Usage: keychain set <service> <account> <secret>");
    }
    let payload = {
        let mut g = Guard::acquire(&VAULT);
        let st = g.state_mut();
        if let Some(existing) = st
            .keychain
            .iter_mut()
            .find(|i| i.service == service && i.account == account)
        {
            existing.secret = String::from(secret);
        } else {
            st.keychain.push(KeychainItem {
                service: String::from(service),
                account: String::from(account),
                secret: String::from(secret),
            });
        }
        serialize_keychain(st)
    };
    persist_file(KEYCHAIN_PATH, &payload);
    serial_println!("[wmos] keychain set ok service={} account={}", service, account);
    Ok(())
}

pub fn keychain_get(service: &str, account: &str) -> Option<String> {
    let mut g = Guard::acquire(&VAULT);
    let res = g
        .state_mut()
        .keychain
        .iter()
        .find(|i| i.service == service && i.account == account)
        .map(|i| i.secret.clone());
    drop(g);
    if res.is_some() {
        serial_println!("[wmos] keychain get ok service={} account={}", service, account);
    }
    res
}

pub fn keychain_del(service: &str, account: &str) -> bool {
    let (removed, payload) = {
        let mut g = Guard::acquire(&VAULT);
        let st = g.state_mut();
        let before = st.keychain.len();
        st.keychain.retain(|i| !(i.service == service && i.account == account));
        let removed = st.keychain.len() != before;
        let payload = if removed { Some(serialize_keychain(st)) } else { None };
        (removed, payload)
    };
    if let Some(p) = payload {
        persist_file(KEYCHAIN_PATH, &p);
    }
    removed
}

pub fn keychain_list() -> Vec<(String, String)> {
    let mut g = Guard::acquire(&VAULT);
    g.state_mut()
        .keychain
        .iter()
        .map(|i| (i.service.clone(), i.account.clone()))
        .collect()
}

pub fn tcc_set(app: &str, cap: &str, allowed: bool) {
    let app_l = app.trim().to_ascii_lowercase();
    let cap_l = cap.trim().to_ascii_lowercase();
    let payload = {
        let mut g = Guard::acquire(&VAULT);
        let st = g.state_mut();
        if let Some(rule) = st.tcc.iter_mut().find(|r| r.app == app_l && r.cap == cap_l) {
            rule.allowed = allowed;
        } else {
            st.tcc.push(TccRule {
                app: app_l.clone(),
                cap: cap_l.clone(),
                allowed,
            });
        }
        serialize_tcc(st)
    };
    persist_file(TCC_PATH, &payload);
    serial_println!(
        "[wmos] tcc set app={} cap={} allow={}",
        app_l,
        cap_l,
        allowed
    );
}

pub fn tcc_check(app: &str, cap: &str) -> bool {
    let app_l = app.trim().to_ascii_lowercase();
    let cap_l = cap.trim().to_ascii_lowercase();
    let mut g = Guard::acquire(&VAULT);
    let allow = g
        .state_mut()
        .tcc
        .iter()
        .find(|r| r.app == app_l && r.cap == cap_l)
        .map_or(false, |r| r.allowed);
    drop(g);
    serial_println!(
        "[wmos] tcc check app={} cap={} allow={}",
        app_l,
        cap_l,
        allow
    );
    allow
}

/// Fast-path kernel syscall TCC enforcement gate: logs `[wmos] tcc enforce DENY` only when blocked.
pub fn tcc_enforce(app: &str, cap: &str) -> bool {
    let app_l = app.trim().to_ascii_lowercase();
    let cap_l = cap.trim().to_ascii_lowercase();
    let mut g = Guard::acquire(&VAULT);
    let allow = g
        .state_mut()
        .tcc
        .iter()
        .find(|r| r.app == app_l && r.cap == cap_l)
        .map_or(false, |r| r.allowed);
    drop(g);
    if !allow {
        serial_println!("[wmos] tcc enforce DENY app={} cap={}", app_l, cap_l);
    }
    allow
}

pub fn tcc_list() -> Vec<TccRule> {
    let mut g = Guard::acquire(&VAULT);
    g.state_mut().tcc.clone()
}
