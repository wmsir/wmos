//! Commercial multi-user authentication, PBKDF2-HMAC-SHA256 credential store, RBAC, screen lock, and audit log.

pub mod keychain;
pub mod passkey;

use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::arch::asm;
use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicBool, Ordering};

use crate::arch::{cpu, rtc};
use crate::crypto;
use crate::crypto::hmac::{ct_eq, pbkdf2_hmac_sha256};
use crate::crypto::sha256;
use crate::fs;
use crate::serial_println;

const USERS_DISK_PATH: &str = "disk/users.cfg";
const PERMS_DISK_PATH: &str = "disk/perms.cfg";
const PBKDF2_ITERS: u32 = 1000;
const MAX_USERS: usize = 16;
const MAX_AUDIT_ENTRIES: usize = 64;
const MAX_PERM_ENTRIES: usize = 512;

/// POSIX read permission bit (`r`, octal `4`).
#[allow(dead_code)]
pub const PERM_READ: u8 = 4;
/// POSIX write permission bit (`w`, octal `2`).
#[allow(dead_code)]
pub const PERM_WRITE: u8 = 2;
/// POSIX execute/traverse permission bit (`x`, octal `1`).
#[allow(dead_code)]
pub const PERM_EXEC: u8 = 1;

/// POSIX file/directory ownership and permission bits (`rwxrwxrwx`, plus optional special bits).
#[allow(dead_code)]
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct PosixPerms {
    pub uid: u32,
    pub gid: u32,
    pub mode: u16,
}

#[derive(Clone)]
struct UserAccount {
    username: String,
    uid: u32,
    gid: u32,
    is_admin: bool,
    home: String,
    salt: [u8; 16],
    hash: [u8; 32],
}

/// Public summary of a WMOS user identity (never exposes password hash material).
#[derive(Clone)]
pub struct UserSummary {
    pub username: String,
    pub uid: u32,
    pub gid: u32,
    pub is_admin: bool,
    pub home: String,
}

/// Structured security audit record stamped by hardware CMOS RTC.
#[derive(Clone)]
pub struct AuditEntry {
    pub timestamp: String,
    pub user: String,
    pub category: String,
    pub detail: String,
}

struct AuthState {
    users: Vec<UserAccount>,
    active_idx: usize,
    locked: bool,
    failed_attempts: u32,
    audit: Vec<AuditEntry>,
    perms: BTreeMap<String, PosixPerms>,
}

struct AuthLock {
    locked: AtomicBool,
    inner: UnsafeCell<Option<AuthState>>,
}

unsafe impl Sync for AuthLock {}

static AUTH: AuthLock = AuthLock {
    locked: AtomicBool::new(false),
    inner: UnsafeCell::new(None),
};

struct AuthGuard<'a> {
    lock: &'a AuthLock,
    saved_if: bool,
}

impl<'a> AuthGuard<'a> {
    fn acquire(lock: &'a AuthLock) -> Self {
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

    fn state_mut(&mut self) -> &mut AuthState {
        let slot = unsafe { &mut *self.lock.inner.get() };
        slot.get_or_insert_with(default_state)
    }
}

impl Drop for AuthGuard<'_> {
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

fn hex_decode_fixed<const N: usize>(s: &str) -> Option<[u8; N]> {
    if s.len() != N * 2 {
        return None;
    }
    let mut out = [0u8; N];
    let bytes = s.as_bytes();
    for i in 0..N {
        let hi = from_hex(bytes[i * 2])?;
        let lo = from_hex(bytes[i * 2 + 1])?;
        out[i] = (hi << 4) | lo;
    }
    Some(out)
}

#[inline]
fn from_hex(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn rtc_stamp() -> String {
    let dt = rtc::read();
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
        dt.year, dt.month, dt.day, dt.hour, dt.minute, dt.second
    )
}

fn make_account(
    username: &str,
    uid: u32,
    gid: u32,
    is_admin: bool,
    home: &str,
    password: &str,
    salt: [u8; 16],
) -> UserAccount {
    let hash = pbkdf2_hmac_sha256(password.as_bytes(), &salt, PBKDF2_ITERS);
    UserAccount {
        username: String::from(username),
        uid,
        gid,
        is_admin,
        home: String::from(home),
        salt,
        hash,
    }
}

fn default_state() -> AuthState {
    let root_salt: [u8; 16] = [
        0x57, 0x4D, 0x4F, 0x53, 0x00, 0x00, 0x00, 0x00, 0xA1, 0xB2, 0xC3, 0xD4, 0xE5, 0xF6, 0x18,
        0x00,
    ];
    let wmos_salt: [u8; 16] = [
        0x57, 0x4D, 0x4F, 0x53, 0x03, 0xE8, 0x03, 0xE8, 0x10, 0x20, 0x30, 0x40, 0x50, 0x60, 0x18,
        0x00,
    ];
    let mut users = Vec::new();
    users.push(make_account("root", 0, 0, true, "/root", "root", root_salt));
    users.push(make_account(
        "wmos",
        1000,
        1000,
        true,
        "/home/wmos",
        "wmos",
        wmos_salt,
    ));

    let mut audit = Vec::new();
    audit.push(AuditEntry {
        timestamp: rtc_stamp(),
        user: String::from("wmos"),
        category: String::from("BOOT"),
        detail: String::from("Desktop session initialized (PBKDF2-HMAC-SHA256)"),
    });

    AuthState {
        users,
        active_idx: 1,
        locked: false,
        failed_attempts: 0,
        audit,
        perms: BTreeMap::new(),
    }
}

fn push_audit(st: &mut AuthState, category: &str, detail: &str) {
    let user = st
        .users
        .get(st.active_idx)
        .map(|u| u.username.clone())
        .unwrap_or_else(|| String::from("system"));
    if st.audit.len() >= MAX_AUDIT_ENTRIES {
        st.audit.remove(0);
    }
    st.audit.push(AuditEntry {
        timestamp: rtc_stamp(),
        user,
        category: String::from(category),
        detail: String::from(detail),
    });
}

fn serialize_users(users: &[UserAccount]) -> String {
    let mut out = String::from("# WMOS v18 Users (username:uid:gid:role:home:salt:pbkdf2_sha256)\n");
    for u in users {
        let role = if u.is_admin { "admin" } else { "user" };
        out.push_str(&format!(
            "{}:{}:{}:{}:{}:{}:{}\n",
            u.username,
            u.uid,
            u.gid,
            role,
            u.home,
            hex_encode(&u.salt),
            sha256::hex_of(&u.hash),
        ));
    }
    out
}

fn persist_users_text(payload: &str) {
    if fs::is_disk_mounted() && !fs::is_disk_readonly() {
        let _ = fs::write(USERS_DISK_PATH, payload.as_bytes());
    }
}

fn normalize_perm_path(raw: &str) -> Result<String, &'static str> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.contains('\0')
        || trimmed.contains('\n')
        || trimmed.contains('\r')
        || trimmed.contains("..")
    {
        return Err("Invalid path for permission entry");
    }
    let stripped = trimmed.trim_matches('/');
    if stripped.is_empty() || stripped == "." {
        return Ok(String::from("/"));
    }
    let mut out = String::new();
    for seg in stripped.split('/') {
        if seg.is_empty() || seg == "." {
            continue;
        }
        if !out.is_empty() {
            out.push('/');
        }
        out.push_str(seg);
    }
    if out.is_empty() {
        Ok(String::from("/"))
    } else {
        Ok(out)
    }
}

fn is_executable_or_dir_path(norm: &str, is_dir: bool) -> bool {
    if is_dir || norm == "/" || norm == "bin" || norm == "disk/bin" {
        return true;
    }
    norm.starts_with("bin/")
        || norm.starts_with("disk/bin/")
        || norm.ends_with(".elf")
        || norm.ends_with(".sh")
}

fn default_perms_for(norm: &str, is_dir: bool, users: &[UserAccount]) -> PosixPerms {
    let mode = if is_executable_or_dir_path(norm, is_dir) {
        0o755
    } else {
        0o644
    };
    if let Some(rest) = norm.strip_prefix("home/") {
        let owner_name = rest.split('/').next().unwrap_or("");
        if let Some(u) = users.iter().find(|u| u.username == owner_name) {
            return PosixPerms {
                uid: u.uid,
                gid: u.gid,
                mode,
            };
        }
    }
    PosixPerms {
        uid: 0,
        gid: 0,
        mode,
    }
}

fn serialize_perms(perms: &BTreeMap<String, PosixPerms>) -> String {
    let mut out = String::from("# WMOS v42 POSIX Perms (path:uid:gid:octal_mode)\n");
    for (path, p) in perms {
        out.push_str(&format!("{}:{}:{}:{:04o}\n", path, p.uid, p.gid, p.mode & 0o7777));
    }
    out
}

fn persist_perms_text(payload: &str) {
    if fs::is_disk_mounted() && !fs::is_disk_readonly() {
        let _ = fs::write(PERMS_DISK_PATH, payload.as_bytes());
    }
}

/// Initializes the authentication subsystem and restores persisted accounts from `/disk/users.cfg`.
pub fn init() {
    let loaded = fs::read(USERS_DISK_PATH);
    let mut g = AuthGuard::acquire(&AUTH);
    let st = g.state_mut();

    if let Some(bytes) = loaded {
        let text = String::from_utf8_lossy(&bytes);
        let mut parsed = Vec::new();
        for line in text.lines() {
            let t = line.trim();
            if t.is_empty() || t.starts_with('#') {
                continue;
            }
            let parts: Vec<&str> = t.split(':').collect();
            if parts.len() != 7 {
                continue;
            }
            let Ok(uid) = parts[1].parse::<u32>() else {
                continue;
            };
            let Ok(gid) = parts[2].parse::<u32>() else {
                continue;
            };
            let Some(salt) = hex_decode_fixed::<16>(parts[5]) else {
                continue;
            };
            let Some(hash) = hex_decode_fixed::<32>(parts[6]) else {
                continue;
            };
            let is_admin = parts[3] == "admin" || uid == 0;
            parsed.push(UserAccount {
                username: String::from(parts[0]),
                uid,
                gid,
                is_admin,
                home: String::from(parts[4]),
                salt,
                hash,
            });
            if parsed.len() >= MAX_USERS {
                break;
            }
        }
        if !parsed.is_empty() {
            let wmos_idx = parsed
                .iter()
                .position(|u| u.username == "wmos")
                .unwrap_or(0);
            st.users = parsed;
            st.active_idx = wmos_idx;
            push_audit(st, "BOOT", "Loaded persisted accounts from /disk/users.cfg");
        }
    }
    drop(g);
    let _ = load_perms_from_disk();
}

/// Returns the currently logged-in user summary.
pub fn current_user() -> UserSummary {
    let mut g = AuthGuard::acquire(&AUTH);
    let st = g.state_mut();
    let u = &st.users[st.active_idx.min(st.users.len().saturating_sub(1))];
    UserSummary {
        username: u.username.clone(),
        uid: u.uid,
        gid: u.gid,
        is_admin: u.is_admin,
        home: u.home.clone(),
    }
}

/// Lists all registered user accounts.
pub fn list_users() -> Vec<UserSummary> {
    let mut g = AuthGuard::acquire(&AUTH);
    let st = g.state_mut();
    st.users
        .iter()
        .map(|u| UserSummary {
            username: u.username.clone(),
            uid: u.uid,
            gid: u.gid,
            is_admin: u.is_admin,
            home: u.home.clone(),
        })
        .collect()
}

/// Creates a new user account (requires current user to be admin) and persists to `/disk/users.cfg`.
pub fn add_user(username: &str, password: &str, is_admin: bool) -> Result<u32, &'static str> {
    let uname = username.trim();
    if uname.is_empty()
        || uname.len() > 24
        || !uname
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        return Err("Invalid username (1-24 ASCII letters, digits, '_', '-')");
    }
    if password.is_empty() {
        return Err("Password cannot be empty");
    }

    let mut salt = [0u8; 16];
    crypto::csprng_fill(&mut salt);
    let home = format!("/home/{}", uname);

    let (new_uid, disk_payload) = {
        let mut g = AuthGuard::acquire(&AUTH);
        let st = g.state_mut();
        if !st.users[st.active_idx].is_admin {
            return Err("Permission denied: admin privileges required");
        }
        if st.users.len() >= MAX_USERS {
            return Err("Maximum local user accounts reached (16)");
        }
        if st.users.iter().any(|u| u.username == uname) {
            return Err("User already exists");
        }
        let max_uid = st
            .users
            .iter()
            .map(|u| u.uid)
            .filter(|&u| u >= 1000)
            .max()
            .unwrap_or(999);
        let uid = max_uid + 1;
        let acc = make_account(uname, uid, uid, is_admin, &home, password, salt);
        st.users.push(acc);
        let role = if is_admin { "admin" } else { "user" };
        push_audit(st, "USERADD", &format!("Created {} (uid={}, {})", uname, uid, role));
        (uid, serialize_users(&st.users))
    };

    let _ = fs::mkdir(&format!("home/{}", uname));
    persist_users_text(&disk_payload);
    serial_println!(
        "[wmos] auth useradd {} uid={} role={}",
        uname,
        new_uid,
        if is_admin { "admin" } else { "user" }
    );
    Ok(new_uid)
}

/// Removes a non-system user account (cannot delete `root`, `wmos`, or active user).
pub fn del_user(username: &str) -> Result<(), &'static str> {
    let uname = username.trim();
    if uname == "root" || uname == "wmos" {
        return Err("Cannot delete built-in system account");
    }
    let disk_payload = {
        let mut g = AuthGuard::acquire(&AUTH);
        let st = g.state_mut();
        if !st.users[st.active_idx].is_admin {
            return Err("Permission denied: admin privileges required");
        }
        let Some(pos) = st.users.iter().position(|u| u.username == uname) else {
            return Err("User not found");
        };
        if pos == st.active_idx {
            return Err("Cannot delete currently logged-in user");
        }
        st.users.remove(pos);
        if pos < st.active_idx {
            st.active_idx -= 1;
        }
        push_audit(st, "USERDEL", &format!("Removed user {}", uname));
        serialize_users(&st.users)
    };
    persist_users_text(&disk_payload);
    serial_println!("[wmos] auth userdel {} ok", uname);
    Ok(())
}

/// Updates the PBKDF2-HMAC-SHA256 password hash for `username` (self or admin).
pub fn set_password(username: &str, new_password: &str) -> Result<(), &'static str> {
    if new_password.is_empty() {
        return Err("Password cannot be empty");
    }
    let mut salt = [0u8; 16];
    crypto::csprng_fill(&mut salt);
    let new_hash = pbkdf2_hmac_sha256(new_password.as_bytes(), &salt, PBKDF2_ITERS);

    let disk_payload = {
        let mut g = AuthGuard::acquire(&AUTH);
        let st = g.state_mut();
        let cur_is_admin = st.users[st.active_idx].is_admin;
        let cur_name = st.users[st.active_idx].username.clone();
        if !cur_is_admin && cur_name != username {
            return Err("Permission denied: can only change own password");
        }
        let Some(target) = st.users.iter_mut().find(|u| u.username == username) else {
            return Err("User not found");
        };
        target.salt = salt;
        target.hash = new_hash;
        push_audit(st, "PASSWD", &format!("Updated password for {}", username));
        serialize_users(&st.users)
    };
    persist_users_text(&disk_payload);
    serial_println!("[wmos] auth passwd {} ok", username);
    Ok(())
}

/// Switches the active user session after verifying `password` (or unconditionally if current user is `root`).
pub fn switch_user(username: &str, password: Option<&str>) -> Result<UserSummary, &'static str> {
    let mut g = AuthGuard::acquire(&AUTH);
    let st = g.state_mut();
    let cur_is_root = st.users[st.active_idx].uid == 0;
    let Some(pos) = st.users.iter().position(|u| u.username == username) else {
        push_audit(st, "AUTH_FAIL", &format!("su unknown user {}", username));
        return Err("Unknown user");
    };
    if !cur_is_root {
        let pw = password.ok_or("Password required (usage: su <user> <password>)")?;
        let candidate = pbkdf2_hmac_sha256(pw.as_bytes(), &st.users[pos].salt, PBKDF2_ITERS);
        if !ct_eq(&candidate, &st.users[pos].hash) {
            st.failed_attempts = st.failed_attempts.saturating_add(1);
            push_audit(st, "AUTH_FAIL", &format!("su wrong password for {}", username));
            return Err("Authentication failure: invalid password");
        }
    }
    st.active_idx = pos;
    let u = &st.users[pos];
    let summary = UserSummary {
        username: u.username.clone(),
        uid: u.uid,
        gid: u.gid,
        is_admin: u.is_admin,
        home: u.home.clone(),
    };
    push_audit(st, "SU", &format!("Switched session to {} (uid={})", summary.username, summary.uid));
    serial_println!("[wmos] auth su {} ok", summary.username);
    Ok(summary)
}

/// Returns `true` when the Sequoia desktop lock screen is currently engaged.
pub fn is_locked() -> bool {
    let mut g = AuthGuard::acquire(&AUTH);
    g.state_mut().locked
}

/// Engages the full-screen Sequoia lock screen immediately.
pub fn lock_screen() {
    let mut g = AuthGuard::acquire(&AUTH);
    let st = g.state_mut();
    st.locked = true;
    push_audit(st, "LOCK", "Engaged Sequoia screen lock");
    serial_println!("[wmos] auth lock");
}

/// Verifies `password` against the active user (or `root` emergency admin) and unlocks the desktop.
pub fn unlock_with_password(password: &str) -> Result<(), &'static str> {
    let mut g = AuthGuard::acquire(&AUTH);
    let st = g.state_mut();
    let active = &st.users[st.active_idx];
    let active_cand = pbkdf2_hmac_sha256(password.as_bytes(), &active.salt, PBKDF2_ITERS);
    let matched_active = ct_eq(&active_cand, &active.hash);
    let matched_root = st
        .users
        .iter()
        .find(|u| u.uid == 0)
        .map(|r| {
            let rc = pbkdf2_hmac_sha256(password.as_bytes(), &r.salt, PBKDF2_ITERS);
            ct_eq(&rc, &r.hash)
        })
        .unwrap_or(false);

    if matched_active || matched_root {
        st.locked = false;
        let uname = active.username.clone();
        push_audit(st, "UNLOCK", &format!("Unlocked desktop for {}", uname));
        serial_println!("[wmos] auth unlock user={} ok", uname);
        Ok(())
    } else {
        st.failed_attempts = st.failed_attempts.saturating_add(1);
        push_audit(st, "AUTH_FAIL", "Lock screen password rejected");
        Err("Incorrect password")
    }
}

/// Records an external security audit event (e.g. TLS 1.3 connection, sudo invocation).
pub fn record_audit(category: &str, detail: &str) {
    let mut g = AuthGuard::acquire(&AUTH);
    let st = g.state_mut();
    push_audit(st, category, detail);
}

/// Returns a snapshot of the security audit log and total failed login count.
pub fn audit_snapshot() -> (Vec<AuditEntry>, u32) {
    let mut g = AuthGuard::acquire(&AUTH);
    let st = g.state_mut();
    (st.audit.clone(), st.failed_attempts)
}

/// Records a `sudo` privilege-elevation audit event (granted or denied).
#[allow(dead_code)]
pub fn record_sudo_audit(command: &str, allowed: bool) {
    let mut g = AuthGuard::acquire(&AUTH);
    let st = g.state_mut();
    let category = if allowed { "SUDO" } else { "SUDO_DENY" };
    push_audit(st, category, command);
}

/// Formats a POSIX permission mode into a 9-character string (e.g. `0o755` -> `"rwxr-xr-x"`, `0o600` -> `"rw-------"`).
#[allow(dead_code)]
pub fn format_mode(mode: u16) -> String {
    let m = mode & 0o7777;
    let mut out = String::with_capacity(9);
    let shifts = [6u16, 3u16, 0u16];
    let special = [0o4000u16, 0o2000u16, 0o1000u16];
    for i in 0..3 {
        let bits = (m >> shifts[i]) & 0x7;
        out.push(if (bits & (PERM_READ as u16)) != 0 { 'r' } else { '-' });
        out.push(if (bits & (PERM_WRITE as u16)) != 0 { 'w' } else { '-' });
        let exec = (bits & (PERM_EXEC as u16)) != 0;
        let sp = (m & special[i]) != 0;
        let xch = match (i, exec, sp) {
            (0 | 1, true, true) => 's',
            (0 | 1, false, true) => 'S',
            (_, true, true) => 't',
            (_, false, true) => 'T',
            (_, true, false) => 'x',
            (_, false, false) => '-',
        };
        out.push(xch);
    }
    out
}

/// Restores persisted POSIX file permissions from `/disk/perms.cfg` and returns the count loaded.
#[allow(dead_code)]
pub fn load_perms_from_disk() -> usize {
    let Some(bytes) = fs::read(PERMS_DISK_PATH) else {
        return 0;
    };
    let text = String::from_utf8_lossy(&bytes);
    let mut parsed: Vec<(String, PosixPerms)> = Vec::new();
    for line in text.lines() {
        let t = line.trim();
        if t.is_empty() || t.starts_with('#') {
            continue;
        }
        let mut rparts = t.rsplitn(4, ':');
        let Some(mode_s) = rparts.next() else {
            continue;
        };
        let Some(gid_s) = rparts.next() else {
            continue;
        };
        let Some(uid_s) = rparts.next() else {
            continue;
        };
        let Some(path_s) = rparts.next() else {
            continue;
        };
        let Ok(norm) = normalize_perm_path(path_s) else {
            continue;
        };
        let Ok(uid) = uid_s.parse::<u32>() else {
            continue;
        };
        let Ok(gid) = gid_s.parse::<u32>() else {
            continue;
        };
        let Ok(mode) = u16::from_str_radix(mode_s, 8) else {
            continue;
        };
        parsed.push((
            norm,
            PosixPerms {
                uid,
                gid,
                mode: mode & 0o7777,
            },
        ));
        if parsed.len() >= MAX_PERM_ENTRIES {
            break;
        }
    }

    let count = parsed.len();
    if count == 0 {
        return 0;
    }

    let mut g = AuthGuard::acquire(&AUTH);
    let st = g.state_mut();
    for (k, v) in parsed {
        st.perms.insert(k, v);
    }
    push_audit(
        st,
        "PERMS_LOAD",
        &format!("Loaded {} POSIX permission entries from /disk/perms.cfg", count),
    );
    count
}

/// Returns the effective [`PosixPerms`] for `path` (explicit override or default `0o755` dir/bin, `0o644` file).
#[allow(dead_code)]
pub fn get_perms(path: &str) -> PosixPerms {
    let is_dir = fs::is_dir(path);
    let Ok(norm) = normalize_perm_path(path) else {
        return PosixPerms {
            uid: 0,
            gid: 0,
            mode: if is_dir { 0o755 } else { 0o644 },
        };
    };
    let mut g = AuthGuard::acquire(&AUTH);
    let st = g.state_mut();
    st.perms
        .get(&norm)
        .copied()
        .unwrap_or_else(|| default_perms_for(&norm, is_dir, &st.users))
}

/// Updates the POSIX permission mode for `path` (allowed only for `root` `uid == 0` or the file owner).
#[allow(dead_code)]
pub fn chmod(path: &str, mode: u16) -> Result<(), &'static str> {
    let norm = normalize_perm_path(path)?;
    let is_dir = fs::is_dir(&norm);
    let masked = mode & 0o7777;

    let payload = {
        let mut g = AuthGuard::acquire(&AUTH);
        let st = g.state_mut();
        let cur_uid = st.users[st.active_idx].uid;
        let mut entry = st
            .perms
            .get(&norm)
            .copied()
            .unwrap_or_else(|| default_perms_for(&norm, is_dir, &st.users));
        if cur_uid != 0 && cur_uid != entry.uid {
            push_audit(
                st,
                "PERM_DENY",
                &format!(
                    "chmod denied on {} (caller uid={}, owner uid={})",
                    norm, cur_uid, entry.uid
                ),
            );
            return Err("Permission denied: only root or file owner may chmod");
        }
        if !st.perms.contains_key(&norm) && st.perms.len() >= MAX_PERM_ENTRIES {
            return Err("Maximum POSIX permission table entries reached (512)");
        }
        entry.mode = masked;
        st.perms.insert(norm.clone(), entry);
        push_audit(
            st,
            "CHMOD",
            &format!("{} -> {:04o} ({})", norm, masked, format_mode(masked)),
        );
        serialize_perms(&st.perms)
    };

    persist_perms_text(&payload);
    Ok(())
}

/// Updates the POSIX owner `uid` and group `gid` for `path` (allowed only for `root` or admin users).
#[allow(dead_code)]
pub fn chown(path: &str, uid: u32, gid: u32) -> Result<(), &'static str> {
    let norm = normalize_perm_path(path)?;
    let is_dir = fs::is_dir(&norm);

    let payload = {
        let mut g = AuthGuard::acquire(&AUTH);
        let st = g.state_mut();
        let cur = &st.users[st.active_idx];
        if cur.uid != 0 && !cur.is_admin {
            push_audit(
                st,
                "PERM_DENY",
                &format!("chown denied on {} (caller uid={}, non-admin)", norm, cur.uid),
            );
            return Err("Permission denied: root or admin privileges required for chown");
        }
        if !st.perms.contains_key(&norm) && st.perms.len() >= MAX_PERM_ENTRIES {
            return Err("Maximum POSIX permission table entries reached (512)");
        }
        let mut entry = st
            .perms
            .get(&norm)
            .copied()
            .unwrap_or_else(|| default_perms_for(&norm, is_dir, &st.users));
        entry.uid = uid;
        entry.gid = gid;
        st.perms.insert(norm.clone(), entry);
        push_audit(st, "CHOWN", &format!("{} -> {}:{}", norm, uid, gid));
        serialize_perms(&st.perms)
    };

    persist_perms_text(&payload);
    Ok(())
}

/// Evaluates whether the active user holds all requested POSIX `rwx` bits (`PERM_READ | PERM_WRITE | PERM_EXEC`) on `path`.
///
/// `root` (`uid == 0`) is always permitted; denied checks record a `PERM_DENY` security audit entry.
#[allow(dead_code)]
pub fn check_access(path: &str, req_bits: u8) -> bool {
    let req = req_bits & 0x07;
    let is_dir = fs::is_dir(path);
    let Ok(norm) = normalize_perm_path(path) else {
        return false;
    };

    let mut g = AuthGuard::acquire(&AUTH);
    let st = g.state_mut();
    let cur = &st.users[st.active_idx];
    if cur.uid == 0 {
        return true;
    }

    let perms = st
        .perms
        .get(&norm)
        .copied()
        .unwrap_or_else(|| default_perms_for(&norm, is_dir, &st.users));

    let granted = if cur.uid == perms.uid {
        ((perms.mode >> 6) & 0x7) as u8
    } else if cur.gid == perms.gid {
        ((perms.mode >> 3) & 0x7) as u8
    } else {
        (perms.mode & 0x7) as u8
    };

    if (granted & req) == req {
        true
    } else {
        let cur_uid = cur.uid;
        let cur_gid = cur.gid;
        push_audit(
            st,
            "PERM_DENY",
            &format!(
                "access denied on {} for {}:{} (req={:#o}, owner={}:{}, mode={:04o})",
                norm, cur_uid, cur_gid, req, perms.uid, perms.gid, perms.mode
            ),
        );
        false
    }
}

/// Verifies POSIX `chmod`, `chown`, `check_access`, `format_mode`, and root bypass without leaving dirty test entries.
#[allow(dead_code)]
pub fn posix_perms_selftest() -> bool {
    const TEST_PATH: &str = "tmp/.wmos_perm_selftest";

    if format_mode(0o755) != "rwxr-xr-x"
        || format_mode(0o600) != "rw-------"
        || format_mode(0o644) != "rw-r--r--"
        || format_mode(0o000) != "---------"
    {
        return false;
    }

    // Snapshot auth state so the self-test leaves zero dirty entries behind.
    let (saved_active_idx, saved_audit, saved_entry, root_idx, user_idx, user_uid, user_gid) = {
        let mut g = AuthGuard::acquire(&AUTH);
        let st = g.state_mut();
        let root_idx = st.users.iter().position(|u| u.uid == 0);
        let user_idx = st.users.iter().position(|u| u.uid != 0);
        let (Some(r_idx), Some(u_idx)) = (root_idx, user_idx) else {
            return false;
        };
        let u_uid = st.users[u_idx].uid;
        let u_gid = st.users[u_idx].gid;
        (
            st.active_idx,
            st.audit.clone(),
            st.perms.get(TEST_PATH).copied(),
            r_idx,
            u_idx,
            u_uid,
            u_gid,
        )
    };

    let passed = (|| -> bool {
        // 1. Switch to root and set file ownership to the non-root user (owner test).
        {
            let mut g = AuthGuard::acquire(&AUTH);
            g.state_mut().active_idx = root_idx;
        }
        if chown(TEST_PATH, user_uid, user_gid).is_err() {
            return false;
        }
        if chmod(TEST_PATH, 0o600).is_err() {
            return false;
        }
        let p = get_perms(TEST_PATH);
        if p.uid != user_uid || p.gid != user_gid || p.mode != 0o600 {
            return false;
        }

        // 2. Owner check as non-root user: rw allowed, x denied; owner may chmod own file.
        {
            let mut g = AuthGuard::acquire(&AUTH);
            g.state_mut().active_idx = user_idx;
        }
        if !check_access(TEST_PATH, PERM_READ | PERM_WRITE) {
            return false;
        }
        if check_access(TEST_PATH, PERM_EXEC) {
            return false;
        }
        if chmod(TEST_PATH, 0o700).is_err() {
            return false;
        }
        if !check_access(TEST_PATH, PERM_READ | PERM_WRITE | PERM_EXEC) {
            return false;
        }

        // 3. Group check: owner uid=0, group gid=user_gid, mode 0o040 -> user gets READ only, cannot chmod.
        {
            let mut g = AuthGuard::acquire(&AUTH);
            g.state_mut().active_idx = root_idx;
        }
        if chown(TEST_PATH, 0, user_gid).is_err() || chmod(TEST_PATH, 0o040).is_err() {
            return false;
        }
        {
            let mut g = AuthGuard::acquire(&AUTH);
            g.state_mut().active_idx = user_idx;
        }
        if !check_access(TEST_PATH, PERM_READ) {
            return false;
        }
        if check_access(TEST_PATH, PERM_WRITE) || check_access(TEST_PATH, PERM_EXEC) {
            return false;
        }
        if chmod(TEST_PATH, 0o777).is_ok() {
            return false;
        }

        // 4. Other check: owner 0:0, mode 0o005 -> user gets READ|EXEC, denied WRITE; mode 0o000 denies READ.
        {
            let mut g = AuthGuard::acquire(&AUTH);
            g.state_mut().active_idx = root_idx;
        }
        if chown(TEST_PATH, 0, 0).is_err() || chmod(TEST_PATH, 0o005).is_err() {
            return false;
        }
        {
            let mut g = AuthGuard::acquire(&AUTH);
            g.state_mut().active_idx = user_idx;
        }
        if !check_access(TEST_PATH, PERM_READ | PERM_EXEC) {
            return false;
        }
        if check_access(TEST_PATH, PERM_WRITE) {
            return false;
        }

        // 5. Root bypass on 0o000 mode + verify non-root denied & PERM_DENY logged.
        {
            let mut g = AuthGuard::acquire(&AUTH);
            g.state_mut().active_idx = root_idx;
        }
        if chmod(TEST_PATH, 0o000).is_err() {
            return false;
        }
        if !check_access(TEST_PATH, PERM_READ | PERM_WRITE | PERM_EXEC) {
            return false;
        }
        {
            let mut g = AuthGuard::acquire(&AUTH);
            g.state_mut().active_idx = user_idx;
        }
        if check_access(TEST_PATH, PERM_READ) {
            return false;
        }
        let saw_deny = {
            let mut g = AuthGuard::acquire(&AUTH);
            g.state_mut()
                .audit
                .last()
                .map(|e| e.category == "PERM_DENY")
                .unwrap_or(false)
        };
        saw_deny
    })();

    // Clean up test entry, restore active session and audit log, and re-persist clean perms.cfg.
    let clean_payload = {
        let mut g = AuthGuard::acquire(&AUTH);
        let st = g.state_mut();
        st.active_idx = saved_active_idx;
        if let Some(orig) = saved_entry {
            st.perms.insert(String::from(TEST_PATH), orig);
        } else {
            st.perms.remove(TEST_PATH);
        }
        st.audit = saved_audit;
        serialize_perms(&st.perms)
    };
    persist_perms_text(&clean_payload);

    passed
}
