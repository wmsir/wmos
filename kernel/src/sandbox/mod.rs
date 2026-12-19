pub mod agent_a11y;
pub mod agent_os;
pub mod cgroup;
pub mod hardening;

use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::arch::asm;
use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicBool, Ordering};

use crate::arch::{cpu, pit};
use crate::fs;
use crate::license;
use crate::serial_println;
use crate::user::elf::{self, SandboxPolicy};

pub const CAP_FS_READ: u32 = 1 << 0;
pub const CAP_FS_WRITE: u32 = 1 << 1;
pub const CAP_NET: u32 = 1 << 2;
pub const CAP_EXEC: u32 = 1 << 3;
pub const CAP_SNAP: u32 = 1 << 4;
pub const CAP_ALL: u32 = 0x1F;

const MAX_SNAPS: usize = 16;
const MAX_AUDIT: usize = 64;

/// Metadata describing an isolated RAMFS snapshot.
#[derive(Clone)]
pub struct SnapMeta {
    pub name: String,
    pub files: usize,
    pub bytes: usize,
    pub uptime_secs: u64,
}

/// Immutable audit log entry for AI agent sandbox operations.
#[derive(Clone)]
pub struct AuditEntry {
    pub seq: u64,
    pub uptime_secs: u64,
    pub caps: u32,
    pub op: String,
    pub allowed: bool,
    pub detail: String,
}

struct StoredSnap {
    meta: SnapMeta,
    data: BTreeMap<String, Vec<u8>>,
}

struct SandboxState {
    snaps: Vec<StoredSnap>,
    audit: Vec<AuditEntry>,
    next_seq: u64,
}

struct SandboxLock {
    locked: AtomicBool,
    inner: UnsafeCell<Option<SandboxState>>,
}

unsafe impl Sync for SandboxLock {}

static SANDBOX: SandboxLock = SandboxLock {
    locked: AtomicBool::new(false),
    inner: UnsafeCell::new(None),
};

struct IrqGuard<'a> {
    lock: &'a SandboxLock,
    saved_if: bool,
}

impl<'a> IrqGuard<'a> {
    fn acquire(lock: &'a SandboxLock) -> Self {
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

    #[inline]
    fn state_mut(&mut self) -> &mut SandboxState {
        let slot = unsafe { &mut *self.lock.inner.get() };
        slot.get_or_insert_with(|| SandboxState {
            snaps: Vec::new(),
            audit: Vec::new(),
            next_seq: 1,
        })
    }
}

impl Drop for IrqGuard<'_> {
    fn drop(&mut self) {
        self.lock.locked.store(false, Ordering::Release);
        if self.saved_if {
            cpu::sti();
        }
    }
}

fn valid_snap_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 32
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// Initializes the AI agent sandbox runtime and captures a baseline `"base"` RAMFS snapshot.
pub fn init() {
    {
        let mut guard = IrqGuard::acquire(&SANDBOX);
        let st = guard.state_mut();
        st.snaps.clear();
        st.audit.clear();
        st.next_seq = 1;
    }
    let _ = snap_create("base");
}

/// Parses a capability string (e.g. `"CAP_FS_READ,CAP_EXEC"` or `"0x1F"`) into a bitmask.
pub fn parse_caps(s: &str) -> u32 {
    let trimmed = s.trim();
    if trimmed.is_empty() {
        return 0;
    }
    if let Some(hex) = trimmed.strip_prefix("0x").or_else(|| trimmed.strip_prefix("0X")) {
        if let Ok(v) = u32::from_str_radix(hex, 16) {
            return v & CAP_ALL;
        }
    }
    if trimmed.bytes().all(|b| b.is_ascii_digit()) {
        if let Ok(v) = trimmed.parse::<u32>() {
            return v & CAP_ALL;
        }
    }

    let mut mask = 0u32;
    for tok in trimmed.split(|c: char| c == ',' || c == '|' || c.is_ascii_whitespace()) {
        let t = tok.trim();
        if t.is_empty() {
            continue;
        }
        if t.eq_ignore_ascii_case("CAP_FS_READ")
            || t.eq_ignore_ascii_case("FS_READ")
            || t.eq_ignore_ascii_case("READ")
        {
            mask |= CAP_FS_READ;
        } else if t.eq_ignore_ascii_case("CAP_FS_WRITE")
            || t.eq_ignore_ascii_case("FS_WRITE")
            || t.eq_ignore_ascii_case("WRITE")
        {
            mask |= CAP_FS_WRITE;
        } else if t.eq_ignore_ascii_case("CAP_NET") || t.eq_ignore_ascii_case("NET") {
            mask |= CAP_NET;
        } else if t.eq_ignore_ascii_case("CAP_EXEC") || t.eq_ignore_ascii_case("EXEC") {
            mask |= CAP_EXEC;
        } else if t.eq_ignore_ascii_case("CAP_SNAP") || t.eq_ignore_ascii_case("SNAP") {
            mask |= CAP_SNAP;
        } else if t.eq_ignore_ascii_case("CAP_ALL") || t.eq_ignore_ascii_case("ALL") {
            mask |= CAP_ALL;
        }
    }
    mask
}

/// Captures a named millisecond-level RAMFS snapshot.
pub fn snap_create(name: &str) -> Result<SnapMeta, &'static str> {
    let clean = name.trim();
    if !valid_snap_name(clean) {
        return Err("Invalid snapshot name (use 1..=32 [A-Za-z0-9_-])");
    }

    let data = fs::export_ramfs_snapshot();
    let files = data.len();
    let bytes: usize = data.values().map(|v| v.len()).sum();
    let meta = SnapMeta {
        name: String::from(clean),
        files,
        bytes,
        uptime_secs: pit::uptime_secs(),
    };

    let mut guard = IrqGuard::acquire(&SANDBOX);
    let st = guard.state_mut();
    if let Some(existing) = st.snaps.iter_mut().find(|s| s.meta.name == clean) {
        existing.meta = meta.clone();
        existing.data = data;
    } else {
        if st.snaps.len() >= MAX_SNAPS {
            st.snaps.remove(0);
        }
        st.snaps.push(StoredSnap {
            meta: meta.clone(),
            data,
        });
    }

    Ok(meta)
}

/// Lists metadata for all stored RAMFS snapshots.
pub fn snap_list() -> Vec<SnapMeta> {
    let mut guard = IrqGuard::acquire(&SANDBOX);
    guard
        .state_mut()
        .snaps
        .iter()
        .map(|s| s.meta.clone())
        .collect()
}

/// Restores RAMFS state from the named snapshot and returns restored file count.
pub fn snap_restore(name: &str) -> Result<usize, &'static str> {
    let clean = name.trim();
    let data = {
        let mut guard = IrqGuard::acquire(&SANDBOX);
        let st = guard.state_mut();
        let found = st
            .snaps
            .iter()
            .find(|s| s.meta.name == clean)
            .ok_or("Snapshot not found")?;
        found.data.clone()
    };

    let count = data.len();
    fs::restore_ramfs_snapshot(data);
    Ok(count)
}

/// Compares two snapshots (or `"live"` for current RAMFS) and returns diff summary lines.
pub fn snap_diff(a: &str, b: &str) -> Result<Vec<String>, &'static str> {
    let left = if a.trim() == "live" {
        fs::export_ramfs_snapshot()
    } else {
        let mut guard = IrqGuard::acquire(&SANDBOX);
        guard
            .state_mut()
            .snaps
            .iter()
            .find(|s| s.meta.name == a.trim())
            .ok_or("Left snapshot not found")?
            .data
            .clone()
    };

    let right = if b.trim() == "live" {
        fs::export_ramfs_snapshot()
    } else {
        let mut guard = IrqGuard::acquire(&SANDBOX);
        guard
            .state_mut()
            .snaps
            .iter()
            .find(|s| s.meta.name == b.trim())
            .ok_or("Right snapshot not found")?
            .data
            .clone()
    };

    let mut lines = Vec::new();
    for (k, v_right) in &right {
        match left.get(k) {
            None => lines.push(format!("+ {} ({} B)", k, v_right.len())),
            Some(v_left) if v_left != v_right => {
                lines.push(format!("~ {} ({} -> {} B)", k, v_left.len(), v_right.len()));
            }
            _ => {}
        }
    }
    for k in left.keys() {
        if !right.contains_key(k) {
            lines.push(format!("- {}", k));
        }
    }
    Ok(lines)
}

/// Deletes a stored snapshot by name.
pub fn snap_remove(name: &str) -> Result<(), &'static str> {
    let clean = name.trim();
    if clean == "base" {
        return Err("Cannot delete baseline 'base' snapshot");
    }
    let mut guard = IrqGuard::acquire(&SANDBOX);
    let st = guard.state_mut();
    let Some(pos) = st.snaps.iter().position(|s| s.meta.name == clean) else {
        return Err("Snapshot not found");
    };
    st.snaps.remove(pos);
    Ok(())
}

/// Returns a copy of the immutable sandbox audit log.
pub fn audit_log() -> Vec<AuditEntry> {
    let mut guard = IrqGuard::acquire(&SANDBOX);
    guard.state_mut().audit.clone()
}

fn push_audit(caps: u32, op: &str, allowed: bool, detail: String) {
    let mut guard = IrqGuard::acquire(&SANDBOX);
    let st = guard.state_mut();
    let seq = st.next_seq;
    st.next_seq += 1;
    if st.audit.len() >= MAX_AUDIT {
        st.audit.remove(0);
    }
    st.audit.push(AuditEntry {
        seq,
        uptime_secs: pit::uptime_secs(),
        caps,
        op: String::from(op),
        allowed,
        detail,
    });
}

/// Escapes `s` for embedding inside a JSON string literal.
pub fn json_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {}
            c => out.push(c),
        }
    }
    out
}

fn find_json_value_start<'a>(json: &'a str, key: &str) -> Option<&'a str> {
    let bytes = json.as_bytes();
    let key_bytes = key.as_bytes();
    let mut i = 0usize;
    let mut in_str = false;

    while i < bytes.len() {
        if bytes[i] == b'"' {
            if !in_str {
                let start = i + 1;
                let mut end = start;
                while end < bytes.len() {
                    if bytes[end] == b'\\' {
                        end += 2;
                        continue;
                    }
                    if bytes[end] == b'"' {
                        break;
                    }
                    end += 1;
                }
                if end < bytes.len() && &bytes[start..end] == key_bytes {
                    let mut j = end + 1;
                    while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                        j += 1;
                    }
                    if j < bytes.len() && bytes[j] == b':' {
                        j += 1;
                        while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                            j += 1;
                        }
                        return Some(&json[j..]);
                    }
                }
                i = end + 1;
                continue;
            }
        } else if bytes[i] == b'\\' && in_str {
            i += 2;
            continue;
        }
        if bytes[i] == b'"' {
            in_str = !in_str;
        }
        i += 1;
    }
    None
}

fn json_get_str(json: &str, key: &str) -> Option<String> {
    let rest = find_json_value_start(json, key)?;
    let bytes = rest.as_bytes();
    if bytes.first().copied() != Some(b'"') {
        return None;
    }

    let mut out = String::new();
    let mut i = 1usize;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'"' {
            return Some(out);
        }
        if b == b'\\' && i + 1 < bytes.len() {
            i += 1;
            match bytes[i] {
                b'"' => out.push('"'),
                b'\\' => out.push('\\'),
                b'/' => out.push('/'),
                b'n' => out.push('\n'),
                b'r' => out.push('\r'),
                b't' => out.push('\t'),
                other => out.push(other as char),
            }
        } else {
            out.push(b as char);
        }
        i += 1;
    }
    None
}

fn json_get_u64(json: &str, key: &str) -> Option<u64> {
    let rest = find_json_value_start(json, key)?;
    let mut len = 0usize;
    for b in rest.bytes() {
        if b.is_ascii_digit() {
            len += 1;
        } else {
            break;
        }
    }
    if len == 0 {
        return None;
    }
    rest[..len].parse::<u64>().ok()
}

/// Executes an AI agent JSON-RPC request under capability bitmask `caps` and logs an audit entry.
pub fn handle_agent_json(caps: u32, body: &str) -> String {
    let Some(op) = json_get_str(body, "op") else {
        push_audit(caps, "invalid", false, String::from("missing op"));
        return String::from("{\"ok\":false,\"error\":\"missing op\"}");
    };

    let required = match op.as_str() {
        "status" | "audit" => 0,
        "fs_list" | "fs_read" => CAP_FS_READ,
        "fs_write" | "fs_rm" => CAP_FS_WRITE,
        "snap_create" | "snap_list" | "snap_restore" => CAP_SNAP,
        "exec" => CAP_EXEC,
        _ => {
            push_audit(caps, &op, false, String::from("unknown op"));
            serial_println!("[wmos] agent deny {}", op);
            return format!(
                "{{\"ok\":false,\"op\":\"{}\",\"error\":\"unknown op\"}}",
                json_escape(&op)
            );
        }
    };

    if (caps & required) != required {
        push_audit(caps, &op, false, String::from("capability denied"));
        serial_println!("[wmos] agent deny {}", op);
        return format!(
            "{{\"ok\":false,\"op\":\"{}\",\"error\":\"capability denied\"}}",
            json_escape(&op)
        );
    }

    match op.as_str() {
        "status" => {
            let lic = license::info();
            let snaps = snap_list().len();
            let audits = audit_log().len();
            let files = fs::list().len();
            push_audit(caps, "status", true, String::from("ok"));
            serial_println!("[wmos] agent allow status");
            format!(
                "{{\"ok\":true,\"op\":\"status\",\"version\":\"v7.0.0\",\"tier\":\"{}\",\"mode\":\"{}\",\"hw_id\":\"{}\",\"snaps\":{},\"audit\":{},\"ramfs_files\":{}}}",
                lic.tier.as_str(),
                lic.mode.as_str(),
                json_escape(&lic.hw_id),
                snaps,
                audits,
                files
            )
        }
        "fs_list" => {
            let files = fs::list();
            push_audit(caps, "fs_list", true, format!("{} files", files.len()));
            serial_println!("[wmos] agent allow fs_list");
            let mut out = String::from("{\"ok\":true,\"op\":\"fs_list\",\"files\":[");
            for (idx, f) in files.iter().enumerate() {
                if idx > 0 {
                    out.push(',');
                }
                out.push_str(&format!(
                    "{{\"name\":\"{}\",\"size\":{}}}",
                    json_escape(&f.name),
                    f.size
                ));
            }
            out.push_str("]}");
            out
        }
        "fs_read" => {
            let name = json_get_str(body, "name")
                .or_else(|| json_get_str(body, "path"))
                .or_else(|| json_get_str(body, "file"))
                .unwrap_or_default();
            match fs::read_to_string(&name) {
                Some(content) => {
                    push_audit(caps, "fs_read", true, name.clone());
                    serial_println!("[wmos] agent allow fs_read");
                    format!(
                        "{{\"ok\":true,\"op\":\"fs_read\",\"name\":\"{}\",\"content\":\"{}\"}}",
                        json_escape(&name),
                        json_escape(&content)
                    )
                }
                None => {
                    push_audit(caps, "fs_read", true, format!("missing {}", name));
                    serial_println!("[wmos] agent allow fs_read");
                    format!(
                        "{{\"ok\":false,\"op\":\"fs_read\",\"error\":\"file not found\"}}"
                    )
                }
            }
        }
        "fs_write" => {
            let name = json_get_str(body, "name")
                .or_else(|| json_get_str(body, "path"))
                .unwrap_or_default();
            let content = json_get_str(body, "content")
                .or_else(|| json_get_str(body, "data"))
                .unwrap_or_default();
            match fs::write(&name, content.as_bytes()) {
                Ok(n) => {
                    push_audit(caps, "fs_write", true, format!("{} ({} B)", name, n));
                    serial_println!("[wmos] agent allow fs_write");
                    format!(
                        "{{\"ok\":true,\"op\":\"fs_write\",\"name\":\"{}\",\"bytes\":{}}}",
                        json_escape(&name),
                        n
                    )
                }
                Err(e) => {
                    push_audit(caps, "fs_write", true, String::from(e));
                    serial_println!("[wmos] agent allow fs_write");
                    format!(
                        "{{\"ok\":false,\"op\":\"fs_write\",\"error\":\"{}\"}}",
                        json_escape(e)
                    )
                }
            }
        }
        "fs_rm" => {
            let name = json_get_str(body, "name")
                .or_else(|| json_get_str(body, "path"))
                .unwrap_or_default();
            match fs::remove(&name) {
                Ok(()) => {
                    push_audit(caps, "fs_rm", true, name.clone());
                    serial_println!("[wmos] agent allow fs_rm");
                    format!(
                        "{{\"ok\":true,\"op\":\"fs_rm\",\"name\":\"{}\"}}",
                        json_escape(&name)
                    )
                }
                Err(e) => {
                    push_audit(caps, "fs_rm", true, String::from(e));
                    serial_println!("[wmos] agent allow fs_rm");
                    format!(
                        "{{\"ok\":false,\"op\":\"fs_rm\",\"error\":\"{}\"}}",
                        json_escape(e)
                    )
                }
            }
        }
        "snap_create" => {
            let name = json_get_str(body, "name").unwrap_or_default();
            match snap_create(&name) {
                Ok(meta) => {
                    push_audit(caps, "snap_create", true, meta.name.clone());
                    serial_println!("[wmos] agent allow snap_create");
                    format!(
                        "{{\"ok\":true,\"op\":\"snap_create\",\"name\":\"{}\",\"files\":{},\"bytes\":{}}}",
                        json_escape(&meta.name),
                        meta.files,
                        meta.bytes
                    )
                }
                Err(e) => {
                    push_audit(caps, "snap_create", true, String::from(e));
                    serial_println!("[wmos] agent allow snap_create");
                    format!(
                        "{{\"ok\":false,\"op\":\"snap_create\",\"error\":\"{}\"}}",
                        json_escape(e)
                    )
                }
            }
        }
        "snap_list" => {
            let snaps = snap_list();
            push_audit(caps, "snap_list", true, format!("{} snaps", snaps.len()));
            serial_println!("[wmos] agent allow snap_list");
            let mut out = String::from("{\"ok\":true,\"op\":\"snap_list\",\"snapshots\":[");
            for (idx, s) in snaps.iter().enumerate() {
                if idx > 0 {
                    out.push(',');
                }
                out.push_str(&format!(
                    "{{\"name\":\"{}\",\"files\":{},\"bytes\":{}}}",
                    json_escape(&s.name),
                    s.files,
                    s.bytes
                ));
            }
            out.push_str("]}");
            out
        }
        "snap_restore" => {
            let name = json_get_str(body, "name").unwrap_or_default();
            match snap_restore(&name) {
                Ok(files) => {
                    push_audit(caps, "snap_restore", true, format!("{} ({} files)", name, files));
                    serial_println!("[wmos] agent allow snap_restore");
                    format!(
                        "{{\"ok\":true,\"op\":\"snap_restore\",\"name\":\"{}\",\"files\":{}}}",
                        json_escape(&name),
                        files
                    )
                }
                Err(e) => {
                    push_audit(caps, "snap_restore", true, String::from(e));
                    serial_println!("[wmos] agent allow snap_restore");
                    format!(
                        "{{\"ok\":false,\"op\":\"snap_restore\",\"error\":\"{}\"}}",
                        json_escape(e)
                    )
                }
            }
        }
        "exec" => {
            let program = json_get_str(body, "program")
                .or_else(|| json_get_str(body, "path"))
                .or_else(|| json_get_str(body, "name"))
                .unwrap_or_else(|| String::from("/disk/bin/hello.elf"));
            let max_syscalls = json_get_u64(body, "max_syscalls").unwrap_or(64);
            let policy = SandboxPolicy {
                max_syscalls,
                allow_write: true,
            };
            match fs::read(&program) {
                Some(bytes) => match elf::run_elf_sandboxed(&bytes, policy) {
                    Ok(res) => {
                        push_audit(
                            caps,
                            "exec",
                            true,
                            format!("{} exit={}", program, res.exit_code),
                        );
                        serial_println!("[wmos] agent allow exec");
                        format!(
                            "{{\"ok\":true,\"op\":\"exec\",\"program\":\"{}\",\"exit_code\":{},\"stdout\":\"{}\"}}",
                            json_escape(&program),
                            res.exit_code,
                            json_escape(&res.stdout)
                        )
                    }
                    Err(e) => {
                        push_audit(caps, "exec", true, String::from(e));
                        serial_println!("[wmos] agent allow exec");
                        format!(
                            "{{\"ok\":false,\"op\":\"exec\",\"error\":\"{}\"}}",
                            json_escape(e)
                        )
                    }
                },
                None => {
                    push_audit(caps, "exec", true, format!("missing {}", program));
                    serial_println!("[wmos] agent allow exec");
                    format!(
                        "{{\"ok\":false,\"op\":\"exec\",\"error\":\"program not found\"}}"
                    )
                }
            }
        }
        "audit" => {
            let entries = audit_log();
            push_audit(caps, "audit", true, format!("{} entries", entries.len()));
            serial_println!("[wmos] agent allow audit");
            let mut out = String::from("{\"ok\":true,\"op\":\"audit\",\"entries\":[");
            for (idx, e) in entries.iter().enumerate() {
                if idx > 0 {
                    out.push(',');
                }
                out.push_str(&format!(
                    "{{\"seq\":{},\"uptime\":{},\"caps\":{},\"op\":\"{}\",\"allowed\":{},\"detail\":\"{}\"}}",
                    e.seq,
                    e.uptime_secs,
                    e.caps,
                    json_escape(&e.op),
                    e.allowed,
                    json_escape(&e.detail)
                ));
            }
            out.push_str("]}");
            out
        }
        _ => String::from("{\"ok\":false,\"error\":\"unsupported\"}"),
    }
}
