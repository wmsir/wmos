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
use core::fmt::{self, Write};
use core::sync::atomic::{AtomicBool, Ordering};

/// Metadata snapshot for a regular VFS node or virtual `/proc` node.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VfsStat {
    pub size: usize,
    pub is_dir: bool,
    pub is_proc: bool,
}

/// Fixed-size zero-allocation snapshot of a live VFS file entry.
#[derive(Clone, Copy)]
pub struct VfsEntrySummary {
    pub path: [u8; 48],
    pub path_len: usize,
    pub size: usize,
    pub is_proc: bool,
}

impl VfsEntrySummary {
    pub const fn empty() -> Self {
        Self {
            path: [0u8; 48],
            path_len: 0,
            size: 0,
            is_proc: false,
        }
    }

    #[inline]
    pub fn path_str(&self) -> &str {
        let n = self.path_len.min(self.path.len());
        core::str::from_utf8(&self.path[..n]).unwrap_or("")
    }

    fn from_path(path: &str, size: usize, is_proc: bool) -> Self {
        let mut entry = Self::empty();
        let mut copy_len = path.len().min(entry.path.len());
        while copy_len > 0 && !path.is_char_boundary(copy_len) {
            copy_len -= 1;
        }
        entry.path[..copy_len].copy_from_slice(&path.as_bytes()[..copy_len]);
        entry.path_len = copy_len;
        entry.size = size;
        entry.is_proc = is_proc;
        entry
    }
}

struct CountWriter(usize);

impl Write for CountWriter {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        self.0 = self.0.saturating_add(s.len());
        Ok(())
    }
}

const PROC_VIRTUAL_PATHS: [&str; 4] = [
    "/proc/cpuinfo",
    "/proc/meminfo",
    "/proc/uptime",
    "/proc/version",
];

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
            b"NAME=\"WMOS ARM64 Unified OS\"\nID=wmos-arm64\nVERSION=\"87.0.0\"\nARCH=aarch64\nPRETTY_NAME=\"WMOS ARM64 Unified OS\"\n"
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

fn write_proc_virtual<W: Write>(norm: &str, out: &mut W) -> bool {
    match norm {
        "/proc/version" => {
            let _ = out.write_str(
                "WMOS version 87.0.0-aarch64 (WMOS ARM64 Unified OS, Rust stable no_std) #1 SMP PREEMPT\n",
            );
            true
        }
        "/proc/cpuinfo" => {
            let (el, midr, freq) = cpu_identity();
            let imp = (midr >> 24) & 0xFF;
            let part = (midr >> 4) & 0xFFF;
            let irqs = crate::exc::irq_count();
            let faults = crate::exc::sync_fault_count();
            let _ = write!(
                out,
                "processor       : 0\nArchitecture    : aarch64\nModel name      : ARM Cortex-A72 (WMOS EL{})\nCurrentEL       : EL{}\nMIDR_EL1        : {:#010x}\nImplementer     : {:#04x}\nPart            : {:#05x}\nTimerFreqHz     : {}\nIRQCount        : {}\nSyncFaultCount  : {}\n",
                el, el, midr, imp, part, freq, irqs, faults
            );
            true
        }
        "/proc/meminfo" => {
            let st = crate::alloc_heap::stats();
            let total_kb = st.total_bytes / 1024;
            let free_kb = st.free_bytes / 1024;
            let used_kb = st.used_bytes / 1024;
            let _ = write!(
                out,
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
            true
        }
        "/proc/uptime" => {
            let ms = crate::gic::uptime_ms();
            let ticks = crate::gic::ticks();
            let secs = ms / 1000;
            let rem_ms = ms % 1000;
            let _ = write!(
                out,
                "{}.{:03} {}.{:03} ticks={}\n",
                secs, rem_ms, secs, rem_ms, ticks
            );
            true
        }
        _ => false,
    }
}

fn proc_virtual_size(norm: &str) -> usize {
    let mut cw = CountWriter(0);
    if write_proc_virtual(norm, &mut cw) {
        cw.0
    } else {
        0
    }
}

fn read_proc_virtual(norm: &str) -> Option<Vec<u8>> {
    let mut body = String::new();
    if write_proc_virtual(norm, &mut body) {
        Some(body.into_bytes())
    } else {
        None
    }
}

/// Returns the total live count of regular VFS files plus `/proc/*` virtual files (zero heap allocation).
#[allow(dead_code)]
pub fn file_count() -> usize {
    let reg_files = {
        let guard = VfsGuard::acquire();
        let slot = unsafe { &*VFS.tree.get() };
        let count = if let Some(tree) = slot.as_ref() {
            tree.values()
                .filter(|node| matches!(node, VfsNode::File(_)))
                .count()
        } else {
            0
        };
        drop(guard);
        count
    };
    reg_files + PROC_VIRTUAL_PATHS.len()
}

/// Copies up to `out.len()` live VFS file entries (real in-memory files first, followed by
/// `/proc/*` virtual telemetry files) with exact live byte sizes and zero heap allocation.
#[allow(dead_code)]
pub fn list_entries_copy(out: &mut [VfsEntrySummary]) -> usize {
    if out.is_empty() {
        return 0;
    }
    let mut written = 0usize;
    {
        let guard = VfsGuard::acquire();
        let slot = unsafe { &*VFS.tree.get() };
        if let Some(tree) = slot.as_ref() {
            for (k, node) in tree.iter() {
                if written >= out.len() {
                    break;
                }
                if let VfsNode::File(data) = node {
                    out[written] = VfsEntrySummary::from_path(k.as_str(), data.len(), false);
                    written += 1;
                }
            }
        }
        drop(guard);
    }

    for &proc_path in &PROC_VIRTUAL_PATHS {
        if written >= out.len() {
            break;
        }
        let sz = proc_virtual_size(proc_path);
        out[written] = VfsEntrySummary::from_path(proc_path, sz, true);
        written += 1;
    }

    written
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

/// Resolves a raw path against `cwd` and `home` supporting `~`, `~/...`, `.`, `..`,
/// relative paths, and absolute paths into a normalized leading-`/` path.
#[allow(dead_code)]
pub fn resolve_path(cwd: &str, home: &str, raw: &str) -> String {
    let eff_home = if home.is_empty() { "/home/wmos" } else { home };
    let combined = if raw.is_empty() {
        String::from(cwd)
    } else if raw == "~" {
        String::from(eff_home)
    } else if let Some(rest) = raw.strip_prefix("~/") {
        format!("{}/{}", eff_home.trim_end_matches('/'), rest)
    } else if raw.starts_with('/') {
        String::from(raw)
    } else if cwd.is_empty() || cwd == "/" {
        format!("/{}", raw)
    } else {
        format!("{}/{}", cwd.trim_end_matches('/'), raw)
    };
    normalize_path(&combined).unwrap_or_else(|| String::from("/"))
}

/// Returns metadata (`size`, `is_dir`, `is_proc`) for `path`, or `None` if absent.
#[allow(dead_code)]
pub fn stat(path: &str) -> Option<VfsStat> {
    let norm = normalize_path(path)?;
    if norm == "/proc" {
        return Some(VfsStat {
            size: 0,
            is_dir: true,
            is_proc: true,
        });
    }
    if norm.starts_with("/proc/") {
        if PROC_VIRTUAL_PATHS.iter().any(|&p| p == norm.as_str()) {
            return Some(VfsStat {
                size: proc_virtual_size(&norm),
                is_dir: false,
                is_proc: true,
            });
        }
        return None;
    }

    let mut guard = VfsGuard::acquire();
    let tree = guard.tree_mut();
    match tree.get(&norm) {
        Some(VfsNode::Dir) => Some(VfsStat {
            size: 0,
            is_dir: true,
            is_proc: false,
        }),
        Some(VfsNode::File(data)) => Some(VfsStat {
            size: data.len(),
            is_dir: false,
            is_proc: false,
        }),
        None => None,
    }
}

/// Returns `true` if `path` exists and is a directory (including `/` and `/proc`).
#[allow(dead_code)]
pub fn is_dir(path: &str) -> bool {
    stat(path).map(|s| s.is_dir).unwrap_or(false)
}

/// Returns `true` if `path` exists in the VFS or `/proc`.
#[allow(dead_code)]
pub fn exists(path: &str) -> bool {
    stat(path).is_some()
}

/// Appends `data` to an existing regular file or creates a new file at `path`.
#[allow(dead_code)]
pub fn append(path: &str, data: &[u8]) -> Result<usize, &'static str> {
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

    match tree.get_mut(&norm) {
        Some(VfsNode::Dir) => Err("path is a directory"),
        Some(VfsNode::File(existing)) => {
            existing.extend_from_slice(data);
            Ok(data.len())
        }
        None => {
            tree.insert(norm, VfsNode::File(data.to_vec()));
            Ok(data.len())
        }
    }
}

/// Recursively creates `path` and any missing parent directories (like `mkdir -p`).
#[allow(dead_code)]
pub fn mkdir_p(path: &str) -> Result<(), &'static str> {
    let norm = normalize_path(path).ok_or("invalid path")?;
    if norm == "/" {
        return Ok(());
    }
    if is_proc_path(&norm) {
        return Err("read-only virtual filesystem");
    }

    let mut guard = VfsGuard::acquire();
    let tree = guard.tree_mut();

    let mut cur = String::new();
    for seg in norm.trim_start_matches('/').split('/') {
        if seg.is_empty() {
            continue;
        }
        cur.push('/');
        cur.push_str(seg);
        if is_proc_path(&cur) {
            return Err("read-only virtual filesystem");
        }
        match tree.get(&cur) {
            Some(VfsNode::Dir) => {}
            Some(VfsNode::File(_)) => return Err("component is not a directory"),
            None => {
                tree.insert(cur.clone(), VfsNode::Dir);
            }
        }
    }
    Ok(())
}

/// Renames or moves a file or directory (re-prefixing all descendants if `src` is a directory).
#[allow(dead_code)]
pub fn rename(src: &str, dst: &str) -> Result<(), &'static str> {
    let src_norm = normalize_path(src).ok_or("invalid source path")?;
    let dst_norm = normalize_path(dst).ok_or("invalid destination path")?;
    if src_norm == "/" || dst_norm == "/" {
        return Err("cannot rename root directory");
    }
    if is_proc_path(&src_norm) || is_proc_path(&dst_norm) {
        return Err("read-only virtual filesystem");
    }

    let mut guard = VfsGuard::acquire();
    let tree = guard.tree_mut();

    let src_is_dir = match tree.get(&src_norm) {
        Some(VfsNode::Dir) => true,
        Some(VfsNode::File(_)) => false,
        None => return Err("not found"),
    };
    if src_norm == dst_norm {
        return Ok(());
    }

    let src_prefix = format!("{}/", src_norm);
    if src_is_dir && dst_norm.starts_with(&src_prefix) {
        return Err("cannot move directory into itself");
    }

    let dst_parent = parent_dir(&dst_norm).ok_or("invalid destination parent")?;
    match tree.get(dst_parent) {
        Some(VfsNode::Dir) => {}
        Some(VfsNode::File(_)) => return Err("destination parent is not a directory"),
        None => return Err("destination parent directory not found"),
    }

    match tree.get(&dst_norm) {
        Some(VfsNode::Dir) => {
            if !src_is_dir {
                return Err("destination is a directory");
            }
            let dst_prefix = format!("{}/", dst_norm);
            if tree.keys().any(|k| k.starts_with(&dst_prefix)) {
                return Err("destination directory not empty");
            }
            tree.remove(&dst_norm);
        }
        Some(VfsNode::File(_)) => {
            if src_is_dir {
                return Err("destination is not a directory");
            }
            tree.remove(&dst_norm);
        }
        None => {}
    }

    if !src_is_dir {
        if let Some(node) = tree.remove(&src_norm) {
            tree.insert(dst_norm, node);
        }
        return Ok(());
    }

    let keys: Vec<String> = tree
        .keys()
        .filter(|k| k.as_str() == src_norm.as_str() || k.starts_with(&src_prefix))
        .cloned()
        .collect();
    let mut moved: Vec<(String, VfsNode)> = Vec::with_capacity(keys.len());
    for k in keys {
        if let Some(node) = tree.remove(&k) {
            let new_key = if k == src_norm {
                dst_norm.clone()
            } else {
                format!("{}{}", dst_norm, &k[src_norm.len()..])
            };
            moved.push((new_key, node));
        }
    }
    for (k, node) in moved {
        tree.insert(k, node);
    }
    Ok(())
}

/// Copies a single regular file (including `/proc/*` virtual files) to `dst`.
#[allow(dead_code)]
pub fn copy_file(src: &str, dst: &str) -> Result<usize, &'static str> {
    let st = stat(src).ok_or("not found")?;
    if st.is_dir {
        return Err("source is a directory");
    }
    let data = read(src).ok_or("not found")?;
    write(dst, &data)
}

/// Recursively copies a file or directory tree from `src` to `dst`, returning total bytes copied.
#[allow(dead_code)]
pub fn copy_recursive(src: &str, dst: &str) -> Result<usize, &'static str> {
    let src_norm = normalize_path(src).ok_or("invalid source path")?;
    let dst_norm = normalize_path(dst).ok_or("invalid destination path")?;
    if is_proc_path(&dst_norm) {
        return Err("read-only virtual filesystem");
    }
    let st = stat(&src_norm).ok_or("not found")?;
    if !st.is_dir {
        return copy_file(&src_norm, &dst_norm);
    }

    let src_prefix = if src_norm == "/" {
        String::from("/")
    } else {
        format!("{}/", src_norm)
    };
    if dst_norm == src_norm || dst_norm.starts_with(&src_prefix) {
        return Err("cannot copy directory into itself");
    }

    if src_norm == "/proc" {
        mkdir_p(&dst_norm)?;
        let mut total = 0usize;
        for &pp in &PROC_VIRTUAL_PATHS {
            if let Some(name) = pp.strip_prefix("/proc/") {
                if let Some(bytes) = read_proc_virtual(pp) {
                    let target = format!("{}/{}", dst_norm.trim_end_matches('/'), name);
                    total = total.saturating_add(write(&target, &bytes)?);
                }
            }
        }
        return Ok(total);
    }

    // Snapshot directories and regular files under `src_norm`.
    let (dirs, files): (Vec<String>, Vec<(String, Vec<u8>)>) = {
        let mut guard = VfsGuard::acquire();
        let tree = guard.tree_mut();
        let mut dlist = Vec::new();
        let mut flist = Vec::new();
        for (k, node) in tree.iter() {
            if k == &src_norm || k.starts_with(&src_prefix) {
                let rel = if k == &src_norm {
                    ""
                } else if src_norm == "/" {
                    k.as_str()
                } else {
                    &k[src_norm.len()..]
                };
                match node {
                    VfsNode::Dir => dlist.push(String::from(rel)),
                    VfsNode::File(data) => flist.push((String::from(rel), data.clone())),
                }
            }
        }
        (dlist, flist)
    };

    let dst_parent = parent_dir(&dst_norm).ok_or("invalid destination parent")?;
    if !is_dir(dst_parent) {
        return Err("destination parent directory not found");
    }
    if let Some(dst_st) = stat(&dst_norm) {
        if !dst_st.is_dir {
            return Err("destination is not a directory");
        }
    }

    mkdir_p(&dst_norm)?;
    for rel in dirs {
        if !rel.is_empty() {
            let target = format!("{}{}", dst_norm.trim_end_matches('/'), rel);
            mkdir_p(&target)?;
        }
    }
    let mut total_bytes = 0usize;
    for (rel, data) in files {
        let target = format!("{}{}", dst_norm.trim_end_matches('/'), rel);
        total_bytes = total_bytes.saturating_add(write(&target, &data)?);
    }
    Ok(total_bytes)
}

/// Removes a file or recursively removes a directory and all its descendants.
#[allow(dead_code)]
pub fn remove_recursive(path: &str) -> Result<usize, &'static str> {
    let norm = normalize_path(path).ok_or("invalid path")?;
    if norm == "/" {
        return Err("cannot remove root directory");
    }
    if is_proc_path(&norm) {
        return Err("read-only virtual filesystem");
    }

    let mut guard = VfsGuard::acquire();
    let tree = guard.tree_mut();

    if !tree.contains_key(&norm) {
        return Err("not found");
    }

    let prefix = format!("{}/", norm);
    let keys: Vec<String> = tree
        .keys()
        .filter(|k| k.as_str() == norm.as_str() || k.starts_with(&prefix))
        .cloned()
        .collect();
    let removed = keys.len();
    for k in keys {
        tree.remove(&k);
    }
    Ok(removed)
}

/// Computes `(file_count, total_bytes)` for a regular file, directory subtree, or `/proc` path.
#[allow(dead_code)]
pub fn usage_bytes(path: &str) -> Option<(usize, usize)> {
    let norm = normalize_path(path)?;
    if norm == "/proc" {
        let mut total = 0usize;
        for &pp in &PROC_VIRTUAL_PATHS {
            total = total.saturating_add(proc_virtual_size(pp));
        }
        return Some((PROC_VIRTUAL_PATHS.len(), total));
    }
    if norm.starts_with("/proc/") {
        if PROC_VIRTUAL_PATHS.iter().any(|&p| p == norm.as_str()) {
            return Some((1, proc_virtual_size(&norm)));
        }
        return None;
    }

    let mut guard = VfsGuard::acquire();
    let tree = guard.tree_mut();
    match tree.get(&norm) {
        None => None,
        Some(VfsNode::File(data)) => Some((1, data.len())),
        Some(VfsNode::Dir) => {
            let prefix = if norm == "/" {
                String::from("/")
            } else {
                format!("{}/", norm)
            };
            let mut files = 0usize;
            let mut bytes = 0usize;
            for (k, node) in tree.iter() {
                let in_scope = if norm == "/" {
                    k != "/"
                } else {
                    k.starts_with(&prefix)
                };
                if in_scope {
                    if let VfsNode::File(data) = node {
                        files += 1;
                        bytes = bytes.saturating_add(data.len());
                    }
                }
            }
            Some((files, bytes))
        }
    }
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

    // Verify zero-alloc summary snapshot & live file count.
    if file_count() < 8 {
        return false;
    }
    let mut summary = [VfsEntrySummary::empty(); 8];
    let n = list_entries_copy(&mut summary);
    if n < 8 {
        return false;
    }
    let has_hostname = summary[..n]
        .iter()
        .any(|e| !e.is_proc && e.path_str() == "/etc/hostname" && e.size == hostname.len());
    let has_proc_ver = summary[..n]
        .iter()
        .any(|e| e.is_proc && e.path_str() == "/proc/version" && e.size > 0);
    if !has_hostname || !has_proc_ver {
        return false;
    }

    // Verify v72 non-breaking VFS helpers (stat, exists, is_dir, resolve_path, mkdir_p,
    // append, copy_file, copy_recursive, rename, usage_bytes, remove_recursive).
    if resolve_path("/etc", "/home/wmos", "~/Documents/../README.txt") != "/home/wmos/README.txt"
        || resolve_path("/home/wmos/Documents", "/home/wmos", "..") != "/home/wmos"
        || !is_dir("/proc")
        || !exists("/proc/version")
    {
        return false;
    }
    let st_host = match stat("/etc/hostname") {
        Some(s) => s,
        None => return false,
    };
    if st_host.is_dir || st_host.is_proc || st_host.size != hostname.len() {
        return false;
    }
    let base = "/tmp/__vfs_v72_probe";
    let _ = remove_recursive(base);
    if mkdir_p("/tmp/__vfs_v72_probe/sub/deep").is_err() {
        let _ = remove_recursive(base);
        return false;
    }
    let f1 = "/tmp/__vfs_v72_probe/sub/a.txt";
    if write(f1, b"hello").is_err() || append(f1, b" world").is_err() {
        let _ = remove_recursive(base);
        return false;
    }
    if read(f1).as_deref() != Some(b"hello world".as_slice()) {
        let _ = remove_recursive(base);
        return false;
    }
    if copy_file(f1, "/tmp/__vfs_v72_probe/sub/b.txt") != Ok(11) {
        let _ = remove_recursive(base);
        return false;
    }
    if copy_recursive("/tmp/__vfs_v72_probe/sub", "/tmp/__vfs_v72_probe/sub_copy") != Ok(22) {
        let _ = remove_recursive(base);
        return false;
    }
    if rename("/tmp/__vfs_v72_probe/sub_copy", "/tmp/__vfs_v72_probe/sub_moved").is_err() {
        let _ = remove_recursive(base);
        return false;
    }
    if read("/tmp/__vfs_v72_probe/sub_moved/b.txt").as_deref() != Some(b"hello world".as_slice()) {
        let _ = remove_recursive(base);
        return false;
    }
    if usage_bytes("/tmp/__vfs_v72_probe/sub_moved") != Some((2, 22)) {
        let _ = remove_recursive(base);
        return false;
    }
    if remove_recursive(base).is_err() || exists(base) {
        return false;
    }

    true
}

/// Adapter bridging ARM64 `virtio_blk::read_sector` to `wmos_core::shared_stack::BlockRead512`.
#[allow(dead_code)]
pub struct VirtioBlkFatReader;

impl wmos_core::shared_stack::BlockRead512 for VirtioBlkFatReader {
    fn read_sector(&self, lba: u64, out: &mut [u8; 512]) -> bool {
        crate::virtio_blk::read_sector(lba, out)
    }
}

/// Mounts a shared `CoreFat32Volume` on `dev` starting at `base_lba` and reads `path` (up to `max_bytes`).
#[allow(dead_code)]
pub fn mount_and_read_fat32<B: wmos_core::shared_stack::BlockRead512>(
    dev: &B,
    base_lba: u64,
    path: &str,
    max_bytes: usize,
) -> Option<Vec<u8>> {
    let vol = wmos_core::shared_stack::CoreFat32Volume::mount(dev, base_lba)?;
    vol.read_file(path, max_bytes)
}

/// Mounts a shared `CoreFat32Volume` on the active VirtIO-Blk device and reads `path` (up to `max_bytes`).
#[allow(dead_code)]
pub fn read_fat32_virtio(base_lba: u64, path: &str, max_bytes: usize) -> Option<Vec<u8>> {
    if crate::virtio_blk::info().is_none() {
        return None;
    }
    mount_and_read_fat32(&VirtioBlkFatReader, base_lba, path, max_bytes)
}
