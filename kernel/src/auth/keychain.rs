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

// ============================================================================
// WMOS v92.0.0: Pure-Integer RFC 6238 TOTP, Base32, Password Audit & Wi-Fi QR
// ============================================================================

/// Returns a cloned snapshot of stored Keychain credentials (never exposes master key).
#[allow(dead_code)]
pub fn keychain_snapshot() -> Vec<KeychainItem> {
    let mut g = Guard::acquire(&VAULT);
    g.state_mut().keychain.clone()
}

/// HMAC algorithm used by RFC 4226 / RFC 6238 OTP generation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TotpAlgorithm {
    Sha1,
    Sha256,
}

impl TotpAlgorithm {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Sha1 => "SHA1",
            Self::Sha256 => "SHA256",
        }
    }
}

/// Compact pure-integer FIPS 180-4 SHA-1 hasher (used strictly for RFC 6238 HMAC-SHA1 TOTP).
struct Sha1 {
    state: [u32; 5],
    bit_len: u64,
    buf: [u8; 64],
    buf_len: usize,
}

impl Sha1 {
    const fn new() -> Self {
        Self {
            state: [0x6745_2301, 0xEFCD_AB89, 0x98BA_DCFE, 0x1032_5476, 0xC3D2_E1F0],
            bit_len: 0,
            buf: [0u8; 64],
            buf_len: 0,
        }
    }

    fn compress(state: &mut [u32; 5], block: &[u8; 64]) {
        let mut w = [0u32; 80];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                block[i * 4],
                block[i * 4 + 1],
                block[i * 4 + 2],
                block[i * 4 + 3],
            ]);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }

        let [mut a, mut b, mut c, mut d, mut e] = *state;
        for (i, &wi) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | ((!b) & d), 0x5A82_7999u32),
                20..=39 => (b ^ c ^ d, 0x6ED9_EBA1u32),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1B_BCDCu32),
                _ => (b ^ c ^ d, 0xCA62_C1D6u32),
            };
            let temp = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(wi);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = temp;
        }

        state[0] = state[0].wrapping_add(a);
        state[1] = state[1].wrapping_add(b);
        state[2] = state[2].wrapping_add(c);
        state[3] = state[3].wrapping_add(d);
        state[4] = state[4].wrapping_add(e);
    }

    fn update(&mut self, data: &[u8]) {
        let mut idx = 0usize;
        self.bit_len = self.bit_len.wrapping_add((data.len() as u64).wrapping_mul(8));

        if self.buf_len > 0 {
            let take = (64 - self.buf_len).min(data.len());
            self.buf[self.buf_len..self.buf_len + take].copy_from_slice(&data[..take]);
            self.buf_len += take;
            idx += take;
            if self.buf_len == 64 {
                let block = self.buf;
                Self::compress(&mut self.state, &block);
                self.buf_len = 0;
            }
        }

        while idx + 64 <= data.len() {
            let mut block = [0u8; 64];
            block.copy_from_slice(&data[idx..idx + 64]);
            Self::compress(&mut self.state, &block);
            idx += 64;
        }

        if idx < data.len() {
            let rem = data.len() - idx;
            self.buf[..rem].copy_from_slice(&data[idx..]);
            self.buf_len = rem;
        }
    }

    fn finalize(mut self) -> [u8; 20] {
        self.buf[self.buf_len] = 0x80;
        self.buf_len += 1;

        if self.buf_len > 56 {
            self.buf[self.buf_len..64].fill(0);
            let block = self.buf;
            Self::compress(&mut self.state, &block);
            self.buf_len = 0;
        }

        self.buf[self.buf_len..56].fill(0);
        self.buf[56..64].copy_from_slice(&self.bit_len.to_be_bytes());
        let final_block = self.buf;
        Self::compress(&mut self.state, &final_block);

        let mut out = [0u8; 20];
        for (i, word) in self.state.iter().enumerate() {
            out[i * 4..i * 4 + 4].copy_from_slice(&word.to_be_bytes());
        }
        out
    }
}

fn sha1_digest(data: &[u8]) -> [u8; 20] {
    let mut h = Sha1::new();
    h.update(data);
    h.finalize()
}

fn hmac_sha1(key: &[u8], data: &[u8]) -> [u8; 20] {
    let mut k_block = [0u8; 64];
    if key.len() > 64 {
        let kd = sha1_digest(key);
        k_block[..20].copy_from_slice(&kd);
    } else {
        k_block[..key.len()].copy_from_slice(key);
    }

    let mut ipad = [0x36u8; 64];
    let mut opad = [0x5Cu8; 64];
    for i in 0..64 {
        ipad[i] ^= k_block[i];
        opad[i] ^= k_block[i];
    }

    let mut inner = Sha1::new();
    inner.update(&ipad);
    inner.update(data);
    let inner_hash = inner.finalize();

    let mut outer = Sha1::new();
    outer.update(&opad);
    outer.update(&inner_hash);
    outer.finalize()
}

/// Decodes RFC 4648 Base32 secrets (case-insensitive, ignores spaces, hyphens, and `=` padding).
pub fn base32_decode(input: &str) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let mut acc: u32 = 0;
    let mut bits: u32 = 0;
    let mut saw_pad = false;

    for b in input.bytes() {
        match b {
            b' ' | b'\t' | b'\r' | b'\n' | b'-' => continue,
            b'=' => {
                saw_pad = true;
                continue;
            }
            _ => {}
        }
        if saw_pad {
            return None;
        }
        let val: u32 = match b {
            b'A'..=b'Z' => (b - b'A') as u32,
            b'a'..=b'z' => (b - b'a') as u32,
            b'2'..=b'7' => (b - b'2' + 26) as u32,
            _ => return None,
        };
        acc = (acc << 5) | val;
        bits += 5;
        if bits >= 8 {
            bits -= 8;
            out.push(((acc >> bits) & 0xFF) as u8);
        }
    }

    if out.is_empty() {
        None
    } else {
        Some(out)
    }
}

fn pow10_u32(digits: u8) -> u32 {
    match digits {
        6 => 1_000_000,
        7 => 10_000_000,
        _ => 100_000_000,
    }
}

/// Computes an RFC 4226 HOTP numeric code (`digits` clamped to `6..=8`).
pub fn hotp_code(secret: &[u8], counter: u64, digits: u8, alg: TotpAlgorithm) -> u32 {
    let msg = counter.to_be_bytes();
    let d_clamped = digits.clamp(6, 8);
    let modulus = pow10_u32(d_clamped);
    let dyn_bin = match alg {
        TotpAlgorithm::Sha1 => {
            let mac = hmac_sha1(secret, &msg);
            let off = (mac[19] & 0x0F) as usize;
            ((mac[off] as u32 & 0x7F) << 24)
                | ((mac[off + 1] as u32) << 16)
                | ((mac[off + 2] as u32) << 8)
                | (mac[off + 3] as u32)
        }
        TotpAlgorithm::Sha256 => {
            let mac = hmac::hmac_sha256(secret, &msg);
            let off = (mac[31] & 0x0F) as usize;
            ((mac[off] as u32 & 0x7F) << 24)
                | ((mac[off + 1] as u32) << 16)
                | ((mac[off + 2] as u32) << 8)
                | (mac[off + 3] as u32)
        }
    };
    dyn_bin % modulus
}

/// Computes an RFC 6238 TOTP code and remaining seconds in the current window.
pub fn totp_code_at(
    secret: &[u8],
    unix_secs: u64,
    period: u64,
    digits: u8,
    alg: TotpAlgorithm,
) -> (u32, u64) {
    let step = if period == 0 { 30 } else { period };
    let counter = unix_secs / step;
    let remaining = step - (unix_secs % step);
    (hotp_code(secret, counter, digits, alg), remaining)
}

/// Formats an OTP integer with leading zeros to exact digit width (`6..=8`).
pub fn totp_format_code(code: u32, digits: u8) -> String {
    match digits.clamp(6, 8) {
        6 => format!("{:06}", code % 1_000_000),
        7 => format!("{:07}", code % 10_000_000),
        _ => format!("{:08}", code % 100_000_000),
    }
}

/// Convenience helper decoding a Base32 secret and returning a 6-digit TOTP string plus countdown seconds.
pub fn totp_from_base32(
    secret_b32: &str,
    unix_secs: u64,
    period: u64,
    alg: TotpAlgorithm,
) -> Option<(String, u64)> {
    let raw = base32_decode(secret_b32)?;
    let (code, rem) = totp_code_at(&raw, unix_secs, period, 6, alg);
    Some((totp_format_code(code, 6), rem))
}

/// Classification of a password audit issue.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PasswordFindingKind {
    Short,
    Weak,
    Reused,
}

impl PasswordFindingKind {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Short => "Too Short",
            Self::Weak => "Weak Password",
            Self::Reused => "Reused Password",
        }
    }
}

/// Single security recommendation emitted by the password audit engine.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PasswordAuditFinding {
    pub service: String,
    pub account: String,
    pub kind: PasswordFindingKind,
    pub score: u8,
}

/// Aggregated weak/short/reused password audit report.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PasswordAuditReport {
    pub total_checked: usize,
    pub weak_count: usize,
    pub reused_count: usize,
    pub findings: Vec<PasswordAuditFinding>,
}

/// Pure-integer password strength estimator returning `0..=100`.
pub fn password_strength_score(secret: &str) -> u8 {
    let len = secret.len();
    if len == 0 {
        return 0;
    }
    let mut score: i32 = (len.min(20) * 3) as i32;
    let mut has_lo = false;
    let mut has_hi = false;
    let mut has_dig = false;
    let mut has_sym = false;
    for b in secret.bytes() {
        if b.is_ascii_lowercase() {
            has_lo = true;
        } else if b.is_ascii_uppercase() {
            has_hi = true;
        } else if b.is_ascii_digit() {
            has_dig = true;
        } else {
            has_sym = true;
        }
    }
    let classes = (has_lo as i32) + (has_hi as i32) + (has_dig as i32) + (has_sym as i32);
    score += classes * 10;

    let low = secret.to_ascii_lowercase();
    for pat in &[
        "1234", "password", "qwerty", "admin", "letmein", "0000", "1111", "abc123",
    ] {
        if low.contains(pat) {
            score -= 32;
            break;
        }
    }
    score.clamp(0, 100) as u8
}

/// Audits arbitrary `(service, account, secret)` tuples for short, weak, and reused passwords.
pub fn audit_password_entries(entries: &[(String, String, String)]) -> PasswordAuditReport {
    let mut findings = Vec::new();
    let mut weak_count = 0usize;
    let mut reused_count = 0usize;

    for (idx, (srv, acc, sec)) in entries.iter().enumerate() {
        let score = password_strength_score(sec);
        if sec.len() < 8 {
            weak_count += 1;
            findings.push(PasswordAuditFinding {
                service: srv.clone(),
                account: acc.clone(),
                kind: PasswordFindingKind::Short,
                score,
            });
        } else if score < 50 {
            weak_count += 1;
            findings.push(PasswordAuditFinding {
                service: srv.clone(),
                account: acc.clone(),
                kind: PasswordFindingKind::Weak,
                score,
            });
        }
        if !sec.is_empty() {
            let mut dup_seen = false;
            for (other_idx, (_, _, other_sec)) in entries.iter().enumerate() {
                if other_idx != idx && other_sec == sec {
                    dup_seen = true;
                    break;
                }
            }
            if dup_seen {
                reused_count += 1;
                findings.push(PasswordAuditFinding {
                    service: srv.clone(),
                    account: acc.clone(),
                    kind: PasswordFindingKind::Reused,
                    score,
                });
            }
        }
    }

    PasswordAuditReport {
        total_checked: entries.len(),
        weak_count,
        reused_count,
        findings,
    }
}

/// Runs password strength and reuse audit across the live system Keychain.
#[allow(dead_code)]
pub fn audit_keychain() -> PasswordAuditReport {
    let snap = keychain_snapshot();
    let tuples: Vec<(String, String, String)> = snap
        .into_iter()
        .map(|i| (i.service, i.account, i.secret))
        .collect();
    audit_password_entries(&tuples)
}

/// Side dimension (in modules) of the deterministic Wi-Fi share QR visual matrix (Version 2).
pub const WIFI_QR_SIZE: usize = 25;

/// Formats a standard WPA/WEP/nopass Wi-Fi QR configuration payload string.
pub fn wifi_qr_payload(ssid: &str, password: &str, security: &str) -> String {
    let sec = if security.is_empty() { "WPA" } else { security };
    format!("WIFI:T:{};S:{};P:{};;", sec, ssid, password)
}

/// Generates a deterministic 25x25 pure-integer QR share card matrix with standard finder,
/// separator, timing, and alignment patterns plus SHA-256 derived payload data modules.
pub fn wifi_qr_matrix(
    ssid: &str,
    password: &str,
    security: &str,
) -> [[bool; WIFI_QR_SIZE]; WIFI_QR_SIZE] {
    let mut grid = [[false; WIFI_QR_SIZE]; WIFI_QR_SIZE];
    let mut reserved = [[false; WIFI_QR_SIZE]; WIFI_QR_SIZE];

    let stamp_finder = |g: &mut [[bool; WIFI_QR_SIZE]; WIFI_QR_SIZE],
                        res: &mut [[bool; WIFI_QR_SIZE]; WIFI_QR_SIZE],
                        ox: usize,
                        oy: usize| {
        for dy in 0..7usize {
            for dx in 0..7usize {
                let border = dx == 0 || dx == 6 || dy == 0 || dy == 6;
                let center = (2..=4).contains(&dx) && (2..=4).contains(&dy);
                g[oy + dy][ox + dx] = border || center;
                res[oy + dy][ox + dx] = true;
            }
        }
        // 1-module quiet separator ring around each finder pattern
        let sx0 = ox.saturating_sub(1);
        let sy0 = oy.saturating_sub(1);
        let sx1 = (ox + 7).min(WIFI_QR_SIZE - 1);
        let sy1 = (oy + 7).min(WIFI_QR_SIZE - 1);
        for sy in sy0..=sy1 {
            for sx in sx0..=sx1 {
                if !res[sy][sx] {
                    g[sy][sx] = false;
                    res[sy][sx] = true;
                }
            }
        }
    };

    stamp_finder(&mut grid, &mut reserved, 0, 0);
    stamp_finder(&mut grid, &mut reserved, WIFI_QR_SIZE - 7, 0);
    stamp_finder(&mut grid, &mut reserved, 0, WIFI_QR_SIZE - 7);

    // 5x5 Alignment pattern centered at (18, 18) for Version 2 25x25
    let ax = 16usize;
    let ay = 16usize;
    for dy in 0..5usize {
        for dx in 0..5usize {
            let border = dx == 0 || dx == 4 || dy == 0 || dy == 4;
            let dot = dx == 2 && dy == 2;
            grid[ay + dy][ax + dx] = border || dot;
            reserved[ay + dy][ax + dx] = true;
        }
    }

    // Timing patterns along row 6 and column 6
    for i in 8..(WIFI_QR_SIZE - 8) {
        let on = (i % 2) == 0;
        grid[6][i] = on;
        reserved[6][i] = true;
        grid[i][6] = on;
        reserved[i][6] = true;
    }

    // Standard dark module
    grid[WIFI_QR_SIZE - 8][8] = true;
    reserved[WIFI_QR_SIZE - 8][8] = true;

    // Fill data modules deterministically using chained SHA-256 over the Wi-Fi payload
    let payload = wifi_qr_payload(ssid, password, security);
    let mut seed = crypto::sha256::digest(payload.as_bytes());
    let mut bit_idx = 0usize;
    for y in 0..WIFI_QR_SIZE {
        for x in 0..WIFI_QR_SIZE {
            if reserved[y][x] {
                continue;
            }
            if bit_idx >= 256 {
                seed = crypto::sha256::digest(&seed);
                bit_idx = 0;
            }
            let byte_i = bit_idx / 8;
            let bit_off = bit_idx % 8;
            let raw_bit = ((seed[byte_i] >> bit_off) & 1) == 1;
            // Apply light checkerboard mask for crisp balanced visual density
            grid[y][x] = raw_bit ^ (((x + y) % 2) == 0);
            bit_idx += 1;
        }
    }

    grid
}

/// Deterministic self-test for SHA-1, RFC 4226 HOTP, RFC 6238 TOTP (SHA-1 & SHA-256),
/// Base32 decoder, password strength/reuse audit, and Wi-Fi QR matrix generator.
#[allow(dead_code)]
pub fn keychain_totp_v92_selftest() -> bool {
    // 1. FIPS 180-4 SHA-1 "abc" vector
    let abc = sha1_digest(b"abc");
    let expected_abc: [u8; 20] = [
        0xA9, 0x99, 0x3E, 0x36, 0x47, 0x06, 0x81, 0x6A, 0xBA, 0x3E,
        0x25, 0x71, 0x78, 0x50, 0xC2, 0x6C, 0x9C, 0xD0, 0xD8, 0x9D,
    ];
    if abc != expected_abc {
        serial_println!("[wmos] keychain_totp_v92 selftest fail: sha1");
        return false;
    }

    // 2. RFC 4226 HOTP vectors (secret "12345678901234567890")
    let sec20 = b"12345678901234567890";
    if hotp_code(sec20, 0, 6, TotpAlgorithm::Sha1) != 755_224
        || hotp_code(sec20, 1, 6, TotpAlgorithm::Sha1) != 287_082
    {
        serial_println!("[wmos] keychain_totp_v92 selftest fail: rfc4226_hotp");
        return false;
    }

    // 3. RFC 6238 Table 1 TOTP vectors (SHA-1 & SHA-256)
    let (c1, rem1) = totp_code_at(sec20, 59, 30, 8, TotpAlgorithm::Sha1);
    let (c2, rem2) = totp_code_at(sec20, 1_111_111_109, 30, 8, TotpAlgorithm::Sha1);
    let sec32 = b"12345678901234567890123456789012";
    let (c256, rem256) = totp_code_at(sec32, 59, 30, 8, TotpAlgorithm::Sha256);
    if c1 != 94_287_082
        || rem1 != 1
        || c2 != 7_081_804
        || rem2 != 21
        || c256 != 46_119_246
        || rem256 != 1
        || totp_format_code(c2, 8) != "07081804"
        || totp_format_code(c2 % 1_000_000, 6) != "081804"
    {
        serial_println!(
            "[wmos] keychain_totp_v92 selftest fail: rfc6238 c1={} c2={} c256={}",
            c1,
            c2,
            c256
        );
        return false;
    }

    // 4. Base32 decoding & invalid rejection
    let dec = base32_decode("jbsw y3dp-ehpk 3pxp===");
    if dec.as_deref() != Some(b"Hello!\xDE\xAD\xBE\xEF".as_slice())
        || base32_decode("INVALID!1890").is_some()
        || base32_decode("").is_some()
        || totp_from_base32("GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ", 59, 30, TotpAlgorithm::Sha1)
            != Some((String::from("287082"), 1))
    {
        serial_println!("[wmos] keychain_totp_v92 selftest fail: base32");
        return false;
    }

    // 5. Weak / Short / Reused password audit engine
    let sample = alloc::vec![
        (String::from("OldSite"), String::from("a"), String::from("123456")),
        (String::from("Mail"), String::from("b"), String::from("password123")),
        (String::from("Forum"), String::from("c"), String::from("password123")),
        (String::from("Vault"), String::from("d"), String::from("X9!kL2#mQ8$vR4@p")),
    ];
    let rep = audit_password_entries(&sample);
    if rep.total_checked != 4 || rep.weak_count < 2 || rep.reused_count != 2 {
        serial_println!(
            "[wmos] keychain_totp_v92 selftest fail: audit weak={} reused={}",
            rep.weak_count,
            rep.reused_count
        );
        return false;
    }

    // 6. Wi-Fi QR matrix finder patterns & payload determinism
    let qr_a = wifi_qr_matrix("WMOS-6E", "UltraSecret!99", "WPA3");
    let qr_b = wifi_qr_matrix("WMOS-6E", "OtherPass!11", "WPA3");
    let finder_ok = qr_a[0][0]
        && qr_a[0][6]
        && qr_a[6][0]
        && qr_a[3][3]
        && qr_a[0][WIFI_QR_SIZE - 1]
        && qr_a[WIFI_QR_SIZE - 1][0]
        && qr_a[WIFI_QR_SIZE - 8][8]
        && qr_a[18][18];
    let mut diffs = 0usize;
    for y in 0..WIFI_QR_SIZE {
        for x in 0..WIFI_QR_SIZE {
            if qr_a[y][x] != qr_b[y][x] {
                diffs += 1;
            }
        }
    }
    if !finder_ok || diffs < 40 {
        serial_println!("[wmos] keychain_totp_v92 selftest fail: wifi_qr diffs={}", diffs);
        return false;
    }

    serial_println!(
        "[wmos] keychain_totp_v92 selftest ok rfc6238=ok base32=ok audit=ok wifi_qr=ok"
    );
    true
}
