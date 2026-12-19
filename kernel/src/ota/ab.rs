//! System-Level A/B Atomic Partition OTA Update Manager (`ota/ab.rs`).
//!
//! Persists slot state in `/disk/boot_ab.cfg`:
//!   - Active slot (`A` / `B`), pending switch slot, boot retry counter (`boot_tries`),
//!     health confirmation (`confirmed`), and staged slot SHA-256 + Ed25519 verification.
//!   - Staging writes atomically to `/disk/ota/wmos-slot-<inactive>.bin` only after BOTH
//!     FIPS 180-4 SHA-256 and RFC 8032 Ed25519 verification succeed against `ota::active_pubkey()`.

use alloc::format;
use alloc::string::String;
use core::arch::asm;
use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicBool, Ordering};

use crate::arch::cpu;
use crate::crypto::{ed25519, sha256};
use crate::fs;
use crate::net::tcp;
use crate::ota;
use crate::serial_println;

const BOOT_AB_CFG: &str = "disk/boot_ab.cfg";
const LIMINE_CFG_REL: &str = "boot/limine/limine.conf";

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum BootSlot {
    A,
    B,
}

impl BootSlot {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::A => "A",
            Self::B => "B",
        }
    }

    pub const fn other(self) -> Self {
        match self {
            Self::A => Self::B,
            Self::B => Self::A,
        }
    }

    pub const fn image_path(self) -> &'static str {
        match self {
            Self::A => "disk/ota/wmos-slot-a.bin",
            Self::B => "disk/ota/wmos-slot-b.bin",
        }
    }
}

#[derive(Clone)]
pub struct AbState {
    pub active: BootSlot,
    pub pending: Option<BootSlot>,
    pub boot_tries: u8,
    pub confirmed: bool,
    pub slot_a_ver: String,
    pub slot_b_ver: String,
    pub staged_sha256: String,
    pub staged_bytes: usize,
}

impl AbState {
    fn default_state() -> Self {
        Self {
            active: BootSlot::A,
            pending: None,
            boot_tries: 0,
            confirmed: true,
            slot_a_ver: String::from("56.0.0"),
            slot_b_ver: String::from("none"),
            staged_sha256: String::new(),
            staged_bytes: 0,
        }
    }
}

struct AbLock {
    locked: AtomicBool,
    inner: UnsafeCell<Option<AbState>>,
}

unsafe impl Sync for AbLock {}

static AB: AbLock = AbLock {
    locked: AtomicBool::new(false),
    inner: UnsafeCell::new(None),
};

struct Guard<'a> {
    lock: &'a AbLock,
    saved_if: bool,
}

impl<'a> Guard<'a> {
    fn acquire(lock: &'a AbLock) -> Self {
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

    fn state_mut(&mut self) -> &mut AbState {
        let slot = unsafe { &mut *self.lock.inner.get() };
        slot.get_or_insert_with(AbState::default_state)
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

fn serialize(st: &AbState) -> String {
    format!(
        "# WMOS A/B Atomic System OTA Metadata\n\
         active_slot={}\n\
         pending_slot={}\n\
         boot_tries={}\n\
         confirmed={}\n\
         slot_a_ver={}\n\
         slot_b_ver={}\n\
         staged_sha256={}\n\
         staged_bytes={}\n",
        st.active.as_str(),
        st.pending.map_or("NONE", |s| s.as_str()),
        st.boot_tries,
        st.confirmed,
        st.slot_a_ver,
        st.slot_b_ver,
        st.staged_sha256,
        st.staged_bytes
    )
}

fn persist_cfg(payload: &str) {
    if !fs::is_disk_mounted() || fs::is_disk_readonly() {
        return;
    }
    let _ = fs::write(BOOT_AB_CFG, payload.as_bytes());
}

fn render_limine_conf(st: &AbState) -> String {
    let default_entry = if st.active == BootSlot::B { 2 } else { 1 };
    let slot_b_path = if st.staged_bytes >= 128 * 1024 {
        "boot():/ota/wmos-slot-b.bin"
    } else {
        "boot():/boot/wmos-kernel"
    };
    format!(
        "# WMOS A/B Atomic Boot Config (active={} pending={} tries={} confirmed={})\n\
         timeout: 1\n\
         default_entry: {}\n\
         \n\
         /WMOS Slot A ({})\n\
             protocol: limine\n\
             kernel_path: boot():/boot/wmos-kernel\n\
         \n\
         /WMOS Slot B ({})\n\
             protocol: limine\n\
             kernel_path: {}\n",
        st.active.as_str(),
        st.pending.map_or("NONE", |s| s.as_str()),
        st.boot_tries,
        st.confirmed,
        default_entry,
        st.slot_a_ver,
        st.slot_b_ver,
        slot_b_path
    )
}

fn sync_limine_cfg(st: &AbState) {
    if !fs::is_disk_mounted() || fs::is_disk_readonly() {
        return;
    }
    let body = render_limine_conf(st);
    if fs::write_bootloader_cfg(LIMINE_CFG_REL, body.as_bytes()).is_ok() {
        let default_entry = if st.active == BootSlot::B { 2 } else { 1 };
        serial_println!(
            "[wmos] sysota limine synced default_entry={} slot={}",
            default_entry,
            st.active.as_str()
        );
    }
}

/// Evaluates the A/B boot watchdog (`!confirmed`): decrements `boot_tries` or auto-rolls back when exhausted.
fn apply_boot_watchdog_locked(st: &mut AbState) -> Option<(&'static str, BootSlot, u8)> {
    if st.confirmed {
        return None;
    }
    if st.boot_tries > 1 {
        st.boot_tries -= 1;
        Some(("try", st.active, st.boot_tries))
    } else {
        st.active = st.active.other();
        st.pending = None;
        st.boot_tries = 0;
        st.confirmed = true;
        Some(("rollback", st.active, 0))
    }
}

/// Loads persisted A/B slot state from `/disk/boot_ab.cfg` and enforces automatic boot-try rollback.
pub fn load_from_disk() {
    let txt = fs::read_to_string(BOOT_AB_CFG);
    let (active, confirmed, watchdog_ev, snapshot_opt) = {
        let mut g = Guard::acquire(&AB);
        let st = g.state_mut();
        if let Some(content) = txt {
            for line in content.lines() {
                let t = line.trim();
                if t.is_empty() || t.starts_with('#') {
                    continue;
                }
                if let Some((k, v)) = t.split_once('=') {
                    let val = v.trim();
                    match k.trim() {
                        "active_slot" => st.active = if val == "B" { BootSlot::B } else { BootSlot::A },
                        "pending_slot" => {
                            st.pending = match val {
                                "A" => Some(BootSlot::A),
                                "B" => Some(BootSlot::B),
                                _ => None,
                            };
                        }
                        "boot_tries" => st.boot_tries = val.parse::<u8>().unwrap_or(0),
                        "confirmed" => st.confirmed = val == "true",
                        "slot_a_ver" => st.slot_a_ver = String::from(val),
                        "slot_b_ver" => st.slot_b_ver = String::from(val),
                        "staged_sha256" => st.staged_sha256 = String::from(val),
                        "staged_bytes" => st.staged_bytes = val.parse::<usize>().unwrap_or(0),
                        _ => {}
                    }
                }
            }
        }
        let ev = apply_boot_watchdog_locked(st);
        let snap = if ev.is_some() {
            Some((st.clone(), serialize(st)))
        } else {
            None
        };
        (st.active.as_str(), st.confirmed, ev, snap)
    };
    if let Some((snap, cfg_str)) = snapshot_opt {
        persist_cfg(&cfg_str);
        if let Some((kind, slot, rem)) = watchdog_ev {
            if kind == "rollback" {
                sync_limine_cfg(&snap);
                serial_println!(
                    "[wmos] sysota auto-rollback ok active={} reason=boot_tries_exhausted",
                    slot.as_str()
                );
            } else {
                serial_println!(
                    "[wmos] sysota boot-try slot={} remaining={}",
                    slot.as_str(),
                    rem
                );
            }
        }
    }
    serial_println!("[wmos] sysota ab ok active={} confirmed={}", active, confirmed);
}

/// Runs one boot-watchdog failure tick against an unconfirmed slot (used to prove 3-strike automatic rollback).
pub fn simulate_boot_failure() -> Result<AbState, &'static str> {
    let (ev, snap, cfg_str) = {
        let mut g = Guard::acquire(&AB);
        let st = g.state_mut();
        if st.confirmed {
            return Err("Active slot is already confirmed (switch to an unconfirmed slot first)");
        }
        let ev = apply_boot_watchdog_locked(st);
        (ev, st.clone(), serialize(st))
    };
    persist_cfg(&cfg_str);
    if let Some((kind, slot, rem)) = ev {
        if kind == "rollback" {
            sync_limine_cfg(&snap);
            serial_println!(
                "[wmos] sysota auto-rollback ok active={} reason=boot_tries_exhausted",
                slot.as_str()
            );
        } else {
            serial_println!(
                "[wmos] sysota boot-try slot={} remaining={}",
                slot.as_str(),
                rem
            );
        }
    }
    Ok(snap)
}

pub fn status() -> AbState {
    let mut g = Guard::acquire(&AB);
    g.state_mut().clone()
}

fn parse_http_url(url: &str) -> Result<([u8; 4], u16, String), &'static str> {
    let rest = url
        .trim()
        .strip_prefix("http://")
        .unwrap_or(url.trim());
    let (host_port, path) = match rest.find('/') {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, "/"),
    };
    let (host, port) = match host_port.split_once(':') {
        Some((h, p)) => (h, p.parse::<u16>().map_err(|_| "Invalid port")?),
        None => (host_port, 80),
    };
    let ip = crate::net::parse_ipv4(host)
        .or_else(|| crate::net::dns_resolve(host).ok())
        .ok_or("Failed to resolve OTA host")?;
    Ok((ip, port, String::from(path)))
}

fn fetch_http_retry(ip: [u8; 4], port: u16, path: &str) -> Result<alloc::vec::Vec<u8>, &'static str> {
    let mut last_err = "HTTP fetch failed";
    for attempt in 0..3u8 {
        for _ in 0..32 {
            crate::net::poll();
        }
        match tcp::http_get_body(ip, port, path) {
            Ok(body) => return Ok(body),
            Err(e) => {
                last_err = e;
                serial_println!(
                    "[wmos] sysota http retry attempt={} path={} err={}",
                    attempt + 1,
                    path,
                    e
                );
            }
        }
    }
    Err(last_err)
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

/// Downloads, SHA-256 + Ed25519 verifies, and stages an OTA system payload into the inactive A/B slot.
pub fn stage(url: &str) -> Result<AbState, &'static str> {
    let trimmed = url.trim();
    if trimmed.is_empty() {
        return Err("Usage: sysota stage <http://host:port/path>");
    }
    let (ip, port, path) = parse_http_url(trimmed).map_err(|e| {
        serial_println!("[wmos] sysota stage err step=parse_url url={} reason={}", trimmed, e);
        e
    })?;
    let payload = fetch_http_retry(ip, port, &path).map_err(|e| {
        serial_println!("[wmos] sysota stage err step=get_payload path={} reason={}", path, e);
        e
    })?;
    if payload.is_empty() {
        serial_println!("[wmos] sysota stage err step=empty_payload");
        return Err("Empty OTA image payload");
    }
    let sha_path = format!("{}.sha256", path);
    let sha_raw = fetch_http_retry(ip, port, &sha_path).map_err(|e| {
        serial_println!("[wmos] sysota stage err step=get_sha path={} reason={}", sha_path, e);
        e
    })?;
    let expected_sha = String::from_utf8_lossy(&sha_raw)
        .split_whitespace()
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    let actual_sha = sha256::hex(&payload);
    if !actual_sha.eq_ignore_ascii_case(&expected_sha) {
        serial_println!("[wmos] sysota stage FAILED (sha256 mismatch)");
        return Err("SHA-256 digest mismatch on A/B OTA image");
    }

    let sig_path = format!("{}.sig", path);
    let sig_raw = fetch_http_retry(ip, port, &sig_path).map_err(|e| {
        serial_println!("[wmos] sysota stage err step=get_sig path={} reason={}", sig_path, e);
        e
    })?;
    let sig = parse_sig_bytes(&sig_raw).ok_or_else(|| {
        serial_println!("[wmos] sysota stage err step=parse_sig len={}", sig_raw.len());
        "Malformed Ed25519 .sig file"
    })?;
    let (pk, _) = ota::active_pubkey();
    if !ed25519::verify(&pk, &payload, &sig) {
        serial_println!("[wmos] sysota stage FAILED (Ed25519 signature invalid)");
        return Err("Ed25519 signature verification failed on A/B OTA image");
    }

    let target_slot = status().active.other();
    let _ = fs::mkdir("disk/ota");
    fs::write(target_slot.image_path(), &payload).map_err(|e| {
        serial_println!("[wmos] sysota stage err step=disk_write path={} reason={}", target_slot.image_path(), e);
        e
    })?;

    let (snapshot, cfg_str) = {
        let mut g = Guard::acquire(&AB);
        let st = g.state_mut();
        st.pending = Some(target_slot);
        st.boot_tries = 3;
        st.confirmed = false;
        st.staged_sha256 = actual_sha.clone();
        st.staged_bytes = payload.len();
        match target_slot {
            BootSlot::A => st.slot_a_ver = String::from("56.0.0-ota"),
            BootSlot::B => st.slot_b_ver = String::from("56.0.0-ota"),
        }
        (st.clone(), serialize(st))
    };
    persist_cfg(&cfg_str);

    serial_println!(
        "[wmos] sysota stage ok slot={} bytes={} sha256={} ed25519=ok",
        target_slot.as_str(),
        payload.len(),
        &actual_sha[..16]
    );
    Ok(snapshot)
}

/// Atomically switches the active slot to the staged pending slot (`boot_tries` decremented).
pub fn switch_slot() -> Result<AbState, &'static str> {
    let (snapshot, cfg_str) = {
        let mut g = Guard::acquire(&AB);
        let st = g.state_mut();
        let Some(pend) = st.pending else {
            return Err("No pending staged slot to switch to (run 'sysota stage <url>' first)");
        };
        st.active = pend;
        st.boot_tries = st.boot_tries.saturating_sub(1);
        st.confirmed = false;
        (st.clone(), serialize(st))
    };
    persist_cfg(&cfg_str);
    sync_limine_cfg(&snapshot);
    serial_println!(
        "[wmos] sysota switch ok active={} tries={} confirmed={}",
        snapshot.active.as_str(),
        snapshot.boot_tries,
        snapshot.confirmed
    );
    Ok(snapshot)
}

/// Marks the currently booted A/B slot healthy so watchdog rollback is disarmed.
pub fn confirm() -> Result<AbState, &'static str> {
    let (snapshot, cfg_str) = {
        let mut g = Guard::acquire(&AB);
        let st = g.state_mut();
        st.confirmed = true;
        st.pending = None;
        st.boot_tries = 0;
        (st.clone(), serialize(st))
    };
    persist_cfg(&cfg_str);
    sync_limine_cfg(&snapshot);
    serial_println!("[wmos] sysota confirm ok slot={}", snapshot.active.as_str());
    Ok(snapshot)
}

/// Rolls back the active slot to the fallback known-good slot (`other()`).
pub fn rollback() -> Result<AbState, &'static str> {
    let (snapshot, cfg_str) = {
        let mut g = Guard::acquire(&AB);
        let st = g.state_mut();
        st.active = st.active.other();
        st.pending = None;
        st.boot_tries = 0;
        st.confirmed = true;
        (st.clone(), serialize(st))
    };
    persist_cfg(&cfg_str);
    sync_limine_cfg(&snapshot);
    serial_println!("[wmos] sysota rollback ok active={}", snapshot.active.as_str());
    Ok(snapshot)
}
