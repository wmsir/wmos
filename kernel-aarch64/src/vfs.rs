//! Unified ARM64 In-Memory VFS & Live `/proc` Virtual Telemetry.
//!
//! Backed by `alloc::collections::BTreeMap` protected by an IRQ-safe spinlock.
//! Pre-populates core system files (`/etc/hostname`, `/etc/os-release`,
//! `/home/wmos/README.txt`, `/home/wmos/Documents/notes.txt`) and dynamically
//! synthesizes `/proc/version`, `/proc/cpuinfo`, `/proc/meminfo`, and `/proc/uptime`
//! on every read with pure integer formatting (zero floating-point instructions).

use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicBool, Ordering};

enum VfsNode {
    Dir,
    File(Vec<u8>),
}

struct VfsState {
    locked: AtomicBool,
    tree: UnsafeCell<Option<BTreeMap<String, VfsNode>>>,
}

unsafe impl Sync for VfsState {}

static VFS: VfsState = VfsState {
    locked: AtomicBool::new(false),
    tree: UnsafeCell::new(None),
};

#[inline]
fn irq_save_disable() -> u64 {
    #[cfg(target_arch = "aarch64")]
    unsafe {
        let daif: u64;
        core::arch::asm!(
            "mrs {daif}, daif",
            "msr daifset, #2",
            daif = out(reg) daif,
            options(nostack)
        );
        daif
    }
    #[cfg(not(target_arch = "aarch64"))]
    {
        0
    }
}

#[inline]
fn irq_restore(daif: u64) {
    #[cfg(target_arch = "aarch64")]
    unsafe {
        core::arch::asm!(
            "msr daif, {daif}",
            daif = in(reg) daif,
            options(nostack)
        );
    }
    #[cfg(not(target_arch = "aarch64"))]
    {
        let _ = daif;
    }
}

struct VfsGuard {
    saved_daif: u64,
}

impl VfsGuard {
    fn acquire() -> Self {
        let saved_daif = irq_save_disable();
        while VFS
            .locked
            .compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            core::hint::spin_loop();
        }
        Self { saved_daif }
    }

    fn tree_mut(&mut self) -> &mut BTreeMap<String, VfsNode> {
        let slot = unsafe { &mut *VFS.tree.get() };
        if slot.is_none() {
            *slot = Some(build_initial_tree());
        }
        slot.as_mut().expect("vfs initialized")
    }
}

impl Drop for VfsGuard {
    fn drop(&mut self) {
        VFS.locked.store(false, Ordering::Release);
        irq_restore(self.saved_daif);
    }
}

fn build_initial_tree() -> BTreeMap<String, VfsNode> {
    let mut tree = BTreeMap::new();
    tree.insert(String::from("/"), VfsNode::Dir);
    tree.insert(String::from("/etc"), VfsNode::Dir);
    tree.insert(String::from("/home"), VfsNode::Dir);
    tree.insert(String::from("/home/wmos"), VfsNode::Dir);
    tree.insert(String::from("/home/wmos/Documents"), VfsNode::Dir);
    tree.insert(String::from("/tmp"), VfsNode::Dir);

    tree.insert(
        String::from("/etc/hostname"),
        VfsNode::File(b"wmos-arm64\n".to_vec()),
    );
    tree.insert(
        String::from("/etc/os-release"),
        VfsNode::File(
            b"NAME=\"WMOS ARM64 Unified OS\"\nID=wmos-arm64\nVERSION=\"59.0.0\"\nARCH=aarch64\nPRETTY_NAME=\"WMOS ARM64 Unified OS\"\n"
                .to_vec(),
        ),
    );
    tree.insert(
        String::from("/home/wmos/README.txt"),
        VfsNode::File(
            b"Welcome to WMOS ARM64 Unified OS!\nKernel: aarch64 EL1 (VBAR_EL1, GICv2, Generic Timer, 4 MiB Heap, Unified VFS)\nExplore live system telemetry under /proc (version, cpuinfo, meminfo, uptime).\n"
                .to_vec(),
        ),
    );
    tree.insert(
        String::from("/home/wmos/Documents/notes.txt"),
        VfsNode::File(
            b"WMOS ARM64 Notes:\n- Exception vectors: EL1 VBAR_EL1 (2048B aligned)\n- Interrupts: QEMU virt GICv2 + Virtual Timer PPI 27\n- Storage: In-memory BTreeMap VFS + live /proc telemetry\n"
                .to_vec(),
        ),
    );
    tree
}

fn normalize_path(raw: &str) -> Option<String> {
    if raw.is_empty() || raw.contains('\0') {
        return None;
    }
    let mut segments: Vec<&str> = Vec::new();
    for seg in raw.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                segments.pop();
            }
            s => segments.push(s),
        }
    }
    if segments.is_empty() {
        return Some(String::from("/"));
    }
    let mut out = String::new();
    for seg in segments {
        out.push('/');
        out.push_str(seg);
    }
    Some(out)
}

fn parent_dir(norm: &str) -> Option<&str> {
    if norm == "/" {
        return None;
    }
    match norm.rfind('/') {
        Some(0) => Some("/"),
        Some(idx) => Some(&norm[..idx]),
        None => None,
    }
}

fn is_proc_path(norm: &str) -> bool {
    norm == "/proc" || norm.starts_with("/proc/")
}

fn cpu_identity() -> (u64, u64, u64) {
    #[cfg(target_arch = "aarch64")]
    unsafe {
        let el_raw: u64;
        let midr: u64;
        core::arch::asm!("mrs {}, CurrentEL", out(reg) el_raw, options(nomem, nostack));
        core::arch::asm!("mrs {}, midr_el1", out(reg) midr, options(nomem, nostack));
        let el = (el_raw >> 2) & 3;
        let freq = crate::gic::read_cntfrq_el0();
        (el, midr, freq)
    }
    #[cfg(not(target_arch = "aarch64"))]
    {
        (1, 0x410F_D083, crate::gic::read_cntfrq_el0())
    }
}

fn read_proc_virtual(norm: &str) -> Option<Vec<u8>> {
    match norm {
        "/proc/version" => Some(
            b"WMOS version 59.0.0-aarch64 (WMOS ARM64 Unified OS, Rust stable no_std) #1 SMP PREEMPT\n"
                .to_vec(),
        ),
        "/proc/cpuinfo" => {
            let (el, midr, freq) = cpu_identity();
            let imp = (midr >> 24) & 0xFF;
            let part = (midr >> 4) & 0xFFF;
            let irqs = crate::exc::irq_count();
            let faults = crate::exc::sync_fault_count();
            let body = format!(
                "processor       : 0\nArchitecture    : aarch64\nModel name      : ARM Cortex-A72 (WMOS EL{})\nCurrentEL       : EL{}\nMIDR_EL1        : {:#010x}\nImplementer     : {:#04x}\nPart            : {:#05x}\nTimerFreqHz     : {}\nIRQCount        : {}\nSyncFaultCount  : {}\n",
                el, el, midr, imp, part, freq, irqs, faults
            );
            Some(body.into_bytes())
        }
        "/proc/meminfo" => {
            let st = crate::alloc_heap::stats();
            let total_kb = st.total_bytes / 1024;
            let free_kb = st.free_bytes / 1024;
            let used_kb = st.used_bytes / 1024;
            let body = format!(
                "MemTotal:       {} kB\nMemFree:        {} kB\nMemUsed:        {} kB\nHeapTotalBytes: {}\nHeapUsedBytes:  {}\nHeapFreeBytes:  {}\nHeapAllocCount: {}\nHeapFreeCount:  {}\n",
                total_kb,
                free_kb,
                used_kb,
                st.total_bytes,
                st.used_bytes,
                st.free_bytes,
                st.alloc_count,
                st.free_count
            );
            Some(body.into_bytes())
        }
        "/proc/uptime" => {
            let ms = crate::gic::uptime_ms();
            let ticks = crate::gic::ticks();
            let secs = ms / 1000;
            let rem_ms = ms % 1000;
            let body = format!("{}.{:03} {}.{:03} ticks={}\n", secs, rem_ms, secs, rem_ms, ticks);
            Some(body.into_bytes())
        }
        _ => None,
    }
}

/// Initializes the in-memory VFS with standard system files and directories (idempotent).
#[allow(dead_code)]
pub fn init() {
    let mut guard = VfsGuard::acquire();
    let _ = guard.tree_mut();
}

/// Lists direct children of `path` as `(name, size_bytes, is_dir)` tuples in sorted order.
#[allow(dead_code)]
pub fn list_dir(path: &str) -> Vec<(String, usize, bool)> {
    let norm = match normalize_path(path) {
        Some(p) => p,
        None => return Vec::new(),
    };

    if norm == "/proc" {
        let entries = ["cpuinfo", "meminfo", "uptime", "version"];
        let mut out = Vec::with_capacity(entries.len());
        for name in entries {
            let full = format!("/proc/{}", name);
            let len = read_proc_virtual(&full).map(|b| b.len()).unwrap_or(0);
            out.push((String::from(name), len, false));
        }
        return out;
    }
    if norm.starts_with("/proc/") {
        return Vec::new();
    }

    let mut guard = VfsGuard::acquire();
    let tree = guard.tree_mut();

    match tree.get(&norm) {
        Some(VfsNode::Dir) => {}
        _ => return Vec::new(),
    }

    let prefix = if norm == "/" {
        String::from("/")
    } else {
        format!("{}/", norm)
    };

    let mut out: Vec<(String, usize, bool)> = Vec::new();
    for (k, node) in tree.iter() {
        if k == &norm {
            continue;
        }
        if let Some(rest) = k.strip_prefix(&prefix) {
            if !rest.is_empty() && !rest.contains('/') {
                match node {
                    VfsNode::Dir => out.push((rest.to_string(), 0, true)),
                    VfsNode::File(data) => out.push((rest.to_string(), data.len(), false)),
                }
            }
        }
    }

    if norm == "/" {
        out.push((String::from("proc"), 0, true));
        out.sort_by(|a, b| a.0.cmp(&b.0));
    }

    out
}

/// Reads the full byte contents of a regular file or live `/proc/*` virtual file.
#[allow(dead_code)]
pub fn read(path: &str) -> Option<Vec<u8>> {
    let norm = normalize_path(path)?;
    if is_proc_path(&norm) {
        return read_proc_virtual(&norm);
    }

    let mut guard = VfsGuard::acquire();
    let tree = guard.tree_mut();
    match tree.get(&norm) {
        Some(VfsNode::File(data)) => Some(data.clone()),
        _ => None,
    }
}

/// Creates or overwrites a regular file at `path`, returning bytes written.
#[allow(dead_code)]
pub fn write(path: &str, data: &[u8]) -> Result<usize, &'static str> {
    let norm = normalize_path(path).ok_or("invalid path")?;
    if norm == "/" {
        return Err("cannot write root directory");
    }
    if is_proc_path(&norm) {
        return Err("read-only virtual filesystem");
    }
    let parent = parent_dir(&norm).ok_or("invalid parent path")?;

    let mut guard = VfsGuard::acquire();
    let tree = guard.tree_mut();

    match tree.get(parent) {
        Some(VfsNode::Dir) => {}
        Some(VfsNode::File(_)) => return Err("parent is not a directory"),
        None => return Err("parent directory not found"),
    }

    if matches!(tree.get(&norm), Some(VfsNode::Dir)) {
        return Err("path is a directory");
    }

    tree.insert(norm, VfsNode::File(data.to_vec()));
    Ok(data.len())
}

/// Creates an empty directory at `path` whose parent directory already exists.
#[allow(dead_code)]
pub fn mkdir(path: &str) -> Result<(), &'static str> {
    let norm = normalize_path(path).ok_or("invalid path")?;
    if norm == "/" {
        return Err("directory already exists");
    }
    if is_proc_path(&norm) {
        return Err("read-only virtual filesystem");
    }
    let parent = parent_dir(&norm).ok_or("invalid parent path")?;

    let mut guard = VfsGuard::acquire();
    let tree = guard.tree_mut();

    if tree.contains_key(&norm) {
        return Err("already exists");
    }
    match tree.get(parent) {
        Some(VfsNode::Dir) => {}
        Some(VfsNode::File(_)) => return Err("parent is not a directory"),
        None => return Err("parent directory not found"),
    }

    tree.insert(norm, VfsNode::Dir);
    Ok(())
}

/// Removes a file or an empty directory at `path`.
#[allow(dead_code)]
pub fn remove(path: &str) -> Result<(), &'static str> {
    let norm = normalize_path(path).ok_or("invalid path")?;
    if norm == "/" {
        return Err("cannot remove root directory");
    }
    if is_proc_path(&norm) {
        return Err("read-only virtual filesystem");
    }

    let mut guard = VfsGuard::acquire();
    let tree = guard.tree_mut();

    match tree.get(&norm) {
        None => return Err("not found"),
        Some(VfsNode::Dir) => {
            let prefix = format!("{}/", norm);
            let has_children = tree.keys().any(|k| k.starts_with(&prefix));
            if has_children {
                return Err("directory not empty");
            }
        }
        Some(VfsNode::File(_)) => {}
    }

    tree.remove(&norm);
    Ok(())
}

/// Verifies pre-populated files, live `/proc/*` virtual telemetry, and full CRUD lifecycle.
#[allow(dead_code)]
pub fn vfs_selftest() -> bool {
    init();

    // Verify pre-populated static files.
    let hostname = match read("/etc/hostname") {
        Some(b) => b,
        None => return false,
    };
    if !hostname.starts_with(b"wmos-arm64") {
        return false;
    }

    let os_rel = match read("/etc/os-release") {
        Some(b) => b,
        None => return false,
    };
    let os_rel_str = match core::str::from_utf8(&os_rel) {
        Ok(s) => s,
        Err(_) => return false,
    };
    if !os_rel_str.contains("WMOS ARM64 Unified OS") {
        return false;
    }

    if read("/home/wmos/README.txt").map(|v| v.is_empty()).unwrap_or(true) {
        return false;
    }
    if read("/home/wmos/Documents/notes.txt").map(|v| v.is_empty()).unwrap_or(true) {
        return false;
    }

    // Verify live /proc virtual telemetry.
    let proc_checks: [(&str, &str); 4] = [
        ("/proc/version", "WMOS"),
        ("/proc/cpuinfo", "aarch64"),
        ("/proc/meminfo", "MemTotal:"),
        ("/proc/uptime", "ticks="),
    ];
    for &(path, needle) in &proc_checks {
        let bytes = match read(path) {
            Some(b) => b,
            None => return false,
        };
        let text = match core::str::from_utf8(&bytes) {
            Ok(s) => s,
            Err(_) => return false,
        };
        if !text.contains(needle) {
            return false;
        }
    }

    // Verify directory listings and /proc read-only boundary.
    let root_entries = list_dir("/");
    if !root_entries.iter().any(|(n, _, d)| n == "etc" && *d)
        || !root_entries.iter().any(|(n, _, d)| n == "home" && *d)
        || !root_entries.iter().any(|(n, _, d)| n == "proc" && *d)
    {
        return false;
    }

    let proc_entries = list_dir("/proc");
    if proc_entries.len() != 4
        || !proc_entries.iter().any(|(n, sz, d)| n == "meminfo" && *sz > 0 && !*d)
    {
        return false;
    }

    if write("/proc/version", b"overwrite").is_ok()
        || mkdir("/proc/sub").is_ok()
        || remove("/proc/uptime").is_ok()
    {
        return false;
    }

    // Verify mkdir, write, read, list_dir, non-empty dir protection, and clean remove.
    let dir_path = "/tmp/__vfs_selftest";
    let file_path = "/tmp/__vfs_selftest/probe.txt";
    let payload = b"wmos-arm64-vfs-crud-ok";

    let _ = remove(file_path);
    let _ = remove(dir_path);

    if mkdir(dir_path).is_err() {
        return false;
    }
    if write(file_path, payload) != Ok(payload.len()) {
        return false;
    }
    if read(file_path).as_deref() != Some(payload.as_slice()) {
        return false;
    }
    let sub_entries = list_dir(dir_path);
    if sub_entries.len() != 1
        || sub_entries[0].0 != "probe.txt"
        || sub_entries[0].1 != payload.len()
        || sub_entries[0].2
    {
        return false;
    }
    // Non-empty directory removal must fail.
    if remove(dir_path).is_ok() {
        return false;
    }
    if remove(file_path).is_err() {
        return false;
    }
    if remove(dir_path).is_err() {
        return false;
    }
    if read(file_path).is_some() {
        return false;
    }

    true
}
