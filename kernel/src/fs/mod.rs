pub mod cowfs;
pub mod exfat;
pub mod ext4;
pub mod fat32;
pub mod fsck;
pub mod home_sync;
pub mod hotpath;
pub mod procfs;
pub mod snapshot;
pub mod spotlight;

use alloc::collections::{BTreeMap, BTreeSet};
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::arch::asm;
use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use crate::arch::cpu;
use crate::arch::sync::SeqLock;
use crate::fs::ext4::{Ext4Info, Ext4Volume};
pub use crate::fs::fat32::Fat32Info;
use crate::fs::fat32::Fat32Volume;

/// Metadata for a file stored in RAMFS or the FAT32 disk mount.
pub struct FileEntry {
    pub name: String,
    pub size: usize,
}

/// Summary statistics for the in-memory RAMFS.
#[derive(Clone, Copy)]
pub struct FsStats {
    pub file_count: usize,
    pub total_bytes: usize,
}

struct FsLock<T> {
    locked: AtomicBool,
    inner: UnsafeCell<T>,
}

unsafe impl<T> Sync for FsLock<T> {}

static RAMFS: FsLock<Option<BTreeMap<String, Vec<u8>>>> = FsLock {
    locked: AtomicBool::new(false),
    inner: UnsafeCell::new(None),
};

static RAMDIRS: FsLock<Option<BTreeSet<String>>> = FsLock {
    locked: AtomicBool::new(false),
    inner: UnsafeCell::new(None),
};

static DISKFS: FsLock<Option<Fat32Volume>> = FsLock {
    locked: AtomicBool::new(false),
    inner: UnsafeCell::new(None),
};

static USBFS: FsLock<Option<Fat32Volume>> = FsLock {
    locked: AtomicBool::new(false),
    inner: UnsafeCell::new(None),
};

static GCCFS: FsLock<Option<Fat32Volume>> = FsLock {
    locked: AtomicBool::new(false),
    inner: UnsafeCell::new(None),
};

static EXT4FS: FsLock<Option<Ext4Volume>> = FsLock {
    locked: AtomicBool::new(false),
    inner: UnsafeCell::new(None),
};

static TRASH_ORIG: FsLock<Option<BTreeMap<String, String>>> = FsLock {
    locked: AtomicBool::new(false),
    inner: UnsafeCell::new(None),
};

static DISK_READONLY: AtomicBool = AtomicBool::new(false);

const RCU_DENTRY_SLOTS: usize = 64;
const RCU_DENTRY_WAYS: usize = 4;
/// Maximum normalized inline path byte length cached in [`RcuDentryEntry`].
pub const RCU_DENTRY_MAX_PATH: usize = 64;

/// Lock-free RCU/SeqLock VFS dentry lookup cache record for normalized `<= 64`-byte paths.
#[allow(dead_code)]
#[derive(Clone, Copy)]
pub struct RcuDentryEntry {
    pub path_hash: u64,
    pub path_bytes: [u8; RCU_DENTRY_MAX_PATH],
    pub path_len: u8,
    pub valid: bool,
    pub exists: bool,
    pub is_dir: bool,
    pub size: usize,
    pub generation: u64,
}

impl RcuDentryEntry {
    pub const fn empty() -> Self {
        Self {
            path_hash: 0,
            path_bytes: [0u8; RCU_DENTRY_MAX_PATH],
            path_len: 0,
            valid: false,
            exists: false,
            is_dir: false,
            size: 0,
            generation: 0,
        }
    }
}

static RCU_DENTRY_CACHE: [SeqLock<RcuDentryEntry>; RCU_DENTRY_SLOTS] =
    [const { SeqLock::new(RcuDentryEntry::empty()) }; RCU_DENTRY_SLOTS];
static RCU_DENTRY_GEN: AtomicU64 = AtomicU64::new(1);
static RCU_DENTRY_HITS: AtomicU64 = AtomicU64::new(0);
static RCU_DENTRY_MISSES: AtomicU64 = AtomicU64::new(0);
static RCU_DENTRY_INVALIDATIONS: AtomicU64 = AtomicU64::new(0);

#[inline]
fn fnv1a_hash64(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        hash ^= b as u64;
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

#[inline]
fn normalize_path_inline(raw: &str, out: &mut [u8; RCU_DENTRY_MAX_PATH]) -> Option<usize> {
    let trimmed = raw.trim().trim_matches('/');
    if trimmed.is_empty() || trimmed.contains("..") || trimmed.contains('\0') {
        return None;
    }
    let mut len = 0usize;
    for seg in trimmed.split('/') {
        if seg.is_empty() || seg == "." {
            continue;
        }
        let sb = seg.as_bytes();
        let need = if len == 0 { sb.len() } else { 1 + sb.len() };
        if len + need > RCU_DENTRY_MAX_PATH {
            return None;
        }
        if len > 0 {
            out[len] = b'/';
            len += 1;
        }
        out[len..len + sb.len()].copy_from_slice(sb);
        len += sb.len();
    }
    if len == 0 {
        return None;
    }
    Some(len)
}

#[inline]
fn is_uncacheable_virtual_path(norm: &str) -> bool {
    procfs::is_virtual_path(norm) || procfs::is_virtual_dir(norm)
}

#[inline]
fn rcu_dentry_lookup_norm(norm_bytes: &[u8]) -> Option<RcuDentryEntry> {
    if norm_bytes.is_empty() || norm_bytes.len() > RCU_DENTRY_MAX_PATH {
        return None;
    }
    let norm_str = unsafe { core::str::from_utf8_unchecked(norm_bytes) };
    if is_uncacheable_virtual_path(norm_str) {
        return None;
    }
    let hash = fnv1a_hash64(norm_bytes);
    let _rcu = crate::arch::sync::rcu_read_lock();
    let cur_gen = RCU_DENTRY_GEN.load(Ordering::Acquire);
    let base = hash as usize;
    for way in 0..RCU_DENTRY_WAYS {
        let idx = base.wrapping_add(way) & (RCU_DENTRY_SLOTS - 1);
        let entry = RCU_DENTRY_CACHE[idx].read();
        if entry.valid
            && entry.generation == cur_gen
            && entry.path_hash == hash
            && (entry.path_len as usize) == norm_bytes.len()
            && &entry.path_bytes[..norm_bytes.len()] == norm_bytes
        {
            RCU_DENTRY_HITS.fetch_add(1, Ordering::Relaxed);
            return Some(entry);
        }
    }
    RCU_DENTRY_MISSES.fetch_add(1, Ordering::Relaxed);
    None
}

fn rcu_dentry_populate_norm(norm_bytes: &[u8], exists: bool, is_dir: bool, size: usize) {
    if norm_bytes.is_empty() || norm_bytes.len() > RCU_DENTRY_MAX_PATH {
        return;
    }
    let norm_str = unsafe { core::str::from_utf8_unchecked(norm_bytes) };
    if is_uncacheable_virtual_path(norm_str) {
        return;
    }
    let hash = fnv1a_hash64(norm_bytes);
    let cur_gen = RCU_DENTRY_GEN.load(Ordering::Acquire);
    let mut path_bytes = [0u8; RCU_DENTRY_MAX_PATH];
    path_bytes[..norm_bytes.len()].copy_from_slice(norm_bytes);
    let new_entry = RcuDentryEntry {
        path_hash: hash,
        path_bytes,
        path_len: norm_bytes.len() as u8,
        valid: true,
        exists,
        is_dir,
        size,
        generation: cur_gen,
    };

    let base = hash as usize;
    let mut free_slot: Option<usize> = None;
    for way in 0..RCU_DENTRY_WAYS {
        let idx = base.wrapping_add(way) & (RCU_DENTRY_SLOTS - 1);
        let cur = RCU_DENTRY_CACHE[idx].read();
        if cur.valid
            && cur.generation == cur_gen
            && cur.path_hash == hash
            && (cur.path_len as usize) == norm_bytes.len()
            && &cur.path_bytes[..norm_bytes.len()] == norm_bytes
        {
            let _ = RCU_DENTRY_CACHE[idx].write(new_entry);
            return;
        }
        if free_slot.is_none() && (!cur.valid || cur.generation != cur_gen) {
            free_slot = Some(idx);
        }
    }

    let target_idx = match free_slot {
        Some(idx) => idx,
        None => {
            let victim_way = ((hash >> 16) as usize) & (RCU_DENTRY_WAYS - 1);
            base.wrapping_add(victim_way) & (RCU_DENTRY_SLOTS - 1)
        }
    };
    let _ = RCU_DENTRY_CACHE[target_idx].write(new_entry);
}

/// Performs a lock-free RCU/SeqLock VFS dentry cache probe returning `Some((exists, size))` on hit.
#[allow(dead_code)]
pub fn rcu_dentry_lookup(path: &str) -> Option<(bool, usize)> {
    let mut key = [0u8; RCU_DENTRY_MAX_PATH];
    let len = normalize_path_inline(path, &mut key)?;
    let entry = rcu_dentry_lookup_norm(&key[..len])?;
    Some((entry.exists, entry.size))
}

/// Returns `(hits, misses, invalidations)` counters for the lock-free RCU VFS dentry cache.
#[allow(dead_code)]
pub fn rcu_dentry_cache_stats() -> (u64, u64, u64) {
    (
        RCU_DENTRY_HITS.load(Ordering::Relaxed),
        RCU_DENTRY_MISSES.load(Ordering::Relaxed),
        RCU_DENTRY_INVALIDATIONS.load(Ordering::Relaxed),
    )
}

/// Invalidates any cached RCU dentry entry matching `path`.
#[allow(dead_code)]
pub fn rcu_dentry_invalidate(path: &str) {
    let mut key = [0u8; RCU_DENTRY_MAX_PATH];
    if let Some(len) = normalize_path_inline(path, &mut key) {
        let norm_bytes = &key[..len];
        let hash = fnv1a_hash64(norm_bytes);
        let base = hash as usize;
        for way in 0..RCU_DENTRY_WAYS {
            let idx = base.wrapping_add(way) & (RCU_DENTRY_SLOTS - 1);
            let cur = RCU_DENTRY_CACHE[idx].read();
            if cur.valid
                && cur.path_hash == hash
                && (cur.path_len as usize) == len
                && &cur.path_bytes[..len] == norm_bytes
            {
                let _ = RCU_DENTRY_CACHE[idx].write(RcuDentryEntry::empty());
            }
        }
    }
    RCU_DENTRY_INVALIDATIONS.fetch_add(1, Ordering::Relaxed);
}

/// Atomically invalidates all 64 slots of the RCU VFS dentry cache in `O(1)` by advancing generation.
#[allow(dead_code)]
pub fn rcu_dentry_invalidate_all() {
    RCU_DENTRY_GEN.fetch_add(1, Ordering::AcqRel);
    RCU_DENTRY_INVALIDATIONS.fetch_add(1, Ordering::Relaxed);
}

fn probe_vfs_dentry_uncached(norm: &str) -> (bool, bool, usize) {
    if procfs::is_virtual_dir(norm) {
        return (true, true, 0);
    }
    if procfs::is_virtual_path(norm) {
        return match procfs::read_virtual(norm) {
            Some(v) => (true, false, v.len()),
            None => (false, false, 0),
        };
    }
    if norm == "disk" || norm == "usb" || norm == "ext4" || norm == "opt" {
        return (true, true, 0);
    }
    if norm == "opt/gcc" {
        let mut guard = IrqGuard::acquire(&GCCFS);
        if guard.inner_mut().is_some() {
            return (true, true, 0);
        }
    }
    if norm.starts_with("opt/gcc/") {
        let mut guard = IrqGuard::acquire(&GCCFS);
        if let Some(vol) = guard.inner_mut().as_ref() {
            if let Some(rec) = vol.find_file(norm) {
                return (true, false, rec.size);
            }
            if vol.has_dir(norm) {
                return (true, true, 0);
            }
            return (false, false, 0);
        }
    }
    if norm.starts_with("disk/") {
        let mut guard = IrqGuard::acquire(&DISKFS);
        if let Some(vol) = guard.inner_mut().as_ref() {
            if let Some(rec) = vol.find_file(norm) {
                return (true, false, rec.size);
            }
            if vol.has_dir(norm) {
                return (true, true, 0);
            }
        }
        return (false, false, 0);
    }
    if norm.starts_with("usb/") {
        let mut guard = IrqGuard::acquire(&USBFS);
        if let Some(vol) = guard.inner_mut().as_ref() {
            if let Some(rec) = vol.find_file(norm) {
                return (true, false, rec.size);
            }
            if vol.has_dir(norm) {
                return (true, true, 0);
            }
        }
        return (false, false, 0);
    }
    if let Some(rel) = norm.strip_prefix("ext4/") {
        let mut guard = IrqGuard::acquire(&EXT4FS);
        let Some(vol) = guard.inner_mut().as_ref() else {
            return (false, false, 0);
        };
        let found = if let Some((parent, leaf)) = rel.rsplit_once('/') {
            vol.list_dir(parent)
                .ok()
                .and_then(|entries| entries.into_iter().find(|e| e.name == leaf))
        } else {
            vol.list_root().into_iter().find(|e| e.name == rel)
        };
        return match found {
            Some(e) if e.is_dir => (true, true, 0),
            Some(e) => (true, false, e.size),
            None => (false, false, 0),
        };
    }

    {
        let mut guard = IrqGuard::acquire(&RAMFS);
        let map = guard.inner_mut().get_or_insert_with(BTreeMap::new);
        if let Some(v) = map.get(norm) {
            return (true, false, v.len());
        }
    }
    let mut dir_guard = IrqGuard::acquire(&RAMDIRS);
    let dirs = dir_guard.inner_mut().get_or_insert_with(BTreeSet::new);
    if dirs.contains(norm) {
        (true, true, 0)
    } else {
        (false, false, 0)
    }
}

/// Returns `true` if `path` exists as a regular file, virtual file, or directory across VFS mounts,
/// consulting and populating the lock-free RCU/SeqLock VFS dentry cache first on `<= 64`-byte paths.
#[allow(dead_code)]
pub fn exists(path: &str) -> bool {
    let trimmed = path.trim().trim_matches('/');
    if trimmed.is_empty() || trimmed == "." {
        return true;
    }
    let mut key = [0u8; RCU_DENTRY_MAX_PATH];
    if let Some(len) = normalize_path_inline(path, &mut key) {
        let norm_bytes = &key[..len];
        if let Some(entry) = rcu_dentry_lookup_norm(norm_bytes) {
            return entry.exists;
        }
        let norm_str = unsafe { core::str::from_utf8_unchecked(norm_bytes) };
        let (ex, dir, sz) = probe_vfs_dentry_uncached(norm_str);
        rcu_dentry_populate_norm(norm_bytes, ex, dir, sz);
        return ex;
    }
    let Ok(norm) = normalize_name(path) else {
        return false;
    };
    probe_vfs_dentry_uncached(&norm).0
}

struct IrqGuard<'a, T> {
    lock: &'a FsLock<T>,
    saved_if: bool,
}

impl<'a, T> IrqGuard<'a, T> {
    fn acquire(lock: &'a FsLock<T>) -> Self {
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
    fn inner_mut(&mut self) -> &mut T {
        unsafe { &mut *self.lock.inner.get() }
    }
}

impl<T> Drop for IrqGuard<'_, T> {
    fn drop(&mut self) {
        self.lock.locked.store(false, Ordering::Release);
        if self.saved_if {
            cpu::sti();
        }
    }
}

fn normalize_name(raw: &str) -> Result<String, &'static str> {
    let trimmed = raw.trim().trim_matches('/');
    if trimmed.is_empty() || trimmed.contains("..") || trimmed.contains('\0') {
        return Err("Invalid filename");
    }
    let mut out = String::new();
    for seg in trimmed.split('/') {
        if seg.is_empty() || seg == "." {
            continue;
        }
        if !out.is_empty() {
            out.push('/');
        }
        out.push_str(seg);
    }
    if out.is_empty() {
        return Err("Invalid filename");
    }
    Ok(out)
}

fn ensure_parent_dirs(norm: &str) {
    if !norm.contains('/') {
        return;
    }
    let mut created_any = false;
    {
        let mut guard = IrqGuard::acquire(&RAMDIRS);
        let dirs = guard.inner_mut().get_or_insert_with(BTreeSet::new);
        let mut prefix = String::new();
        let mut parts = norm.split('/').peekable();
        while let Some(seg) = parts.next() {
            if parts.peek().is_none() {
                break;
            }
            if !prefix.is_empty() {
                prefix.push('/');
            }
            prefix.push_str(seg);
            if prefix != "disk"
                && !prefix.starts_with("disk/")
                && prefix != "usb"
                && !prefix.starts_with("usb/")
                && prefix != "ext4"
                && !prefix.starts_with("ext4/")
                && prefix != "opt/gcc"
                && !prefix.starts_with("opt/gcc/")
                && dirs.insert(prefix.clone())
            {
                created_any = true;
            }
        }
    }
    if created_any {
        rcu_dentry_invalidate_all();
    }
}

/// Creates a directory (and missing parents) in RAMFS or on mounted FAT32 `/disk/` / `/usb/`.
pub fn mkdir(path: &str) -> Result<(), &'static str> {
    let norm = normalize_name(path)?;
    if is_gcc_path(&norm) && has_gcc_disk() {
        return Err("Read-only GCC toolchain mount (/opt/gcc)");
    }
    if is_disk_path(&norm) {
        if is_disk_readonly() {
            crate::serial_println!("[wmos] fs write blocked (ro)");
            return Err("Read-only kiosk mode");
        }
        let rel = split_disk_rel(&norm)?;
        {
            let mut guard = IrqGuard::acquire(&DISKFS);
            let vol = guard.inner_mut().as_mut().ok_or("No FAT32 disk mounted")?;
            fat32::mkdir_path(vol, rel)?;
        }
        rcu_dentry_invalidate_all();
        crate::serial_println!("[wmos] fs disk mkdir {} ok", norm);
        return Ok(());
    }
    if is_usb_path(&norm) {
        if is_disk_readonly() {
            crate::serial_println!("[wmos] fs write blocked (ro)");
            return Err("Read-only kiosk mode");
        }
        let rel = split_usb_rel(&norm)?;
        {
            let mut guard = IrqGuard::acquire(&USBFS);
            let vol = guard.inner_mut().as_mut().ok_or("No USB FAT32 drive mounted")?;
            fat32::mkdir_path(vol, rel)?;
        }
        rcu_dentry_invalidate_all();
        crate::serial_println!("[wmos] fs usb mkdir {} ok", norm);
        return Ok(());
    }
    if let Some(rel) = norm.strip_prefix("ext4/") {
        if is_disk_readonly() {
            crate::serial_println!("[wmos] fs write blocked (ro)");
            return Err("Read-only kiosk mode");
        }
        {
            let mut guard = IrqGuard::acquire(&EXT4FS);
            let vol = guard.inner_mut().as_mut().ok_or("No ext4 disk mounted")?;
            vol.mkdir(rel)?;
        }
        rcu_dentry_invalidate_all();
        return Ok(());
    }
    {
        let mut fs_guard = IrqGuard::acquire(&RAMFS);
        let map = fs_guard.inner_mut().get_or_insert_with(BTreeMap::new);
        if map.contains_key(&norm) {
            return Err("File exists at path");
        }
    }
    {
        let mut guard = IrqGuard::acquire(&RAMDIRS);
        let dirs = guard.inner_mut().get_or_insert_with(BTreeSet::new);
        let mut prefix = String::new();
        for seg in norm.split('/') {
            if !prefix.is_empty() {
                prefix.push('/');
            }
            prefix.push_str(seg);
            dirs.insert(prefix.clone());
        }
    }
    rcu_dentry_invalidate_all();
    Ok(())
}

/// Removes an empty virtual directory from RAMFS.
pub fn rmdir(path: &str) -> Result<(), &'static str> {
    let norm = normalize_name(path)?;
    if is_disk_path(&norm) || is_usb_path(&norm) || (is_gcc_path(&norm) && has_gcc_disk()) {
        return Err("Cannot remove /disk, /usb, or /opt/gcc directory");
    }
    let child_prefix = format!("{}/", norm);
    {
        let mut fs_guard = IrqGuard::acquire(&RAMFS);
        let map = fs_guard.inner_mut().get_or_insert_with(BTreeMap::new);
        if map.keys().any(|k| k.starts_with(&child_prefix)) {
            return Err("Directory not empty");
        }
    }
    {
        let mut guard = IrqGuard::acquire(&RAMDIRS);
        let dirs = guard.inner_mut().get_or_insert_with(BTreeSet::new);
        if !dirs.contains(&norm) {
            return Err("Directory not found");
        }
        if dirs.iter().any(|d| d.starts_with(&child_prefix)) {
            return Err("Directory not empty");
        }
        dirs.remove(&norm);
    }
    rcu_dentry_invalidate(&norm);
    Ok(())
}

/// Returns `true` if `path` refers to `/`, `/disk`, `/usb`, `/ext4`, `/opt`, or a registered directory.
pub fn is_dir(path: &str) -> bool {
    let trimmed = path.trim().trim_matches('/');
    if trimmed.is_empty()
        || trimmed == "."
        || trimmed == "disk"
        || trimmed == "usb"
        || trimmed == "ext4"
        || trimmed == "opt"
    {
        return true;
    }
    let mut key = [0u8; RCU_DENTRY_MAX_PATH];
    if let Some(len) = normalize_path_inline(trimmed, &mut key) {
        let norm_bytes = &key[..len];
        if let Some(entry) = rcu_dentry_lookup_norm(norm_bytes) {
            return entry.exists && entry.is_dir;
        }
        let norm_str = unsafe { core::str::from_utf8_unchecked(norm_bytes) };
        let (ex, dir, sz) = probe_vfs_dentry_uncached(norm_str);
        rcu_dentry_populate_norm(norm_bytes, ex, dir, sz);
        return ex && dir;
    }
    let Ok(norm) = normalize_name(trimmed) else {
        return false;
    };
    let (ex, dir, _) = probe_vfs_dentry_uncached(&norm);
    ex && dir
}

/// Lists all virtual directories registered in RAMFS plus mounted FAT32 `/disk/` and `/usb/` subdirectories.
pub fn list_dirs() -> Vec<String> {
    let mut out: Vec<String> = {
        let mut guard = IrqGuard::acquire(&RAMDIRS);
        let dirs = guard.inner_mut().get_or_insert_with(BTreeSet::new);
        dirs.iter().cloned().collect()
    };
    {
        let mut dguard = IrqGuard::acquire(&DISKFS);
        if let Some(vol) = dguard.inner_mut().as_ref() {
            out.extend(vol.dirs.iter().cloned());
        }
    }
    {
        let mut uguard = IrqGuard::acquire(&USBFS);
        if let Some(vol) = uguard.inner_mut().as_ref() {
            out.extend(vol.dirs.iter().cloned());
        }
    }
    {
        let mut gguard = IrqGuard::acquire(&GCCFS);
        if let Some(vol) = gguard.inner_mut().as_ref() {
            out.push(String::from("opt"));
            out.push(String::from("opt/gcc"));
            out.extend(vol.dirs.iter().cloned());
        }
    }
    out.sort();
    out.dedup();
    out
}

/// Copies file contents from `src` to `dst` across RAMFS or `/disk/`.
pub fn copy(src: &str, dst: &str) -> Result<usize, &'static str> {
    let bytes = read(src).ok_or("Source file not found")?;
    write(dst, &bytes)
}

/// Moves or renames a file from `src` to `dst` (zero-copy rename inside `/ext4/`).
pub fn rename(src: &str, dst: &str) -> Result<(), &'static str> {
    let s_norm = normalize_name(src)?;
    let d_norm = normalize_name(dst)?;
    if let (Some(s_rel), Some(d_rel)) = (s_norm.strip_prefix("ext4/"), d_norm.strip_prefix("ext4/")) {
        if is_disk_readonly() {
            crate::serial_println!("[wmos] fs write blocked (ro)");
            return Err("Read-only kiosk mode");
        }
        let res = {
            let mut guard = IrqGuard::acquire(&EXT4FS);
            let vol = guard.inner_mut().as_mut().ok_or("No ext4 disk mounted")?;
            vol.rename(s_rel, d_rel)
        };
        if res.is_ok() {
            rcu_dentry_invalidate(&s_norm);
            rcu_dentry_invalidate(&d_norm);
        }
        return res;
    }
    let _ = copy(src, dst)?;
    remove(src)
}

/// Recursively deletes a RAMFS directory tree (files and subdirectories).
pub fn remove_tree(dir_path: &str) -> Result<usize, &'static str> {
    let norm = normalize_name(dir_path)?;
    if is_disk_path(&norm) || is_usb_path(&norm) || (is_gcc_path(&norm) && has_gcc_disk()) {
        return Err("Cannot recursively delete FAT32 /disk, /usb, or /opt/gcc");
    }
    let prefix = format!("{}/", norm);
    let mut removed_files = 0usize;
    {
        let mut fs_guard = IrqGuard::acquire(&RAMFS);
        let map = fs_guard.inner_mut().get_or_insert_with(BTreeMap::new);
        let keys: Vec<String> = map
            .keys()
            .filter(|k| *k == &norm || k.starts_with(&prefix))
            .cloned()
            .collect();
        for k in keys {
            map.remove(&k);
            removed_files += 1;
        }
    }
    {
        let mut dir_guard = IrqGuard::acquire(&RAMDIRS);
        let dirs = dir_guard.inner_mut().get_or_insert_with(BTreeSet::new);
        let dkeys: Vec<String> = dirs
            .iter()
            .filter(|d| *d == &norm || d.starts_with(&prefix))
            .cloned()
            .collect();
        for d in dkeys {
            dirs.remove(&d);
        }
    }
    rcu_dentry_invalidate_all();
    Ok(removed_files)
}

fn trash_slot_occupied(cand_leaf: &str) -> bool {
    let fpath = format!(".Trash/{}", cand_leaf);
    if read(&fpath).is_some() || is_dir(&fpath) {
        return true;
    }
    let prefix = format!("{}/", fpath);
    let mut g = IrqGuard::acquire(&RAMFS);
    let map = g.inner_mut().get_or_insert_with(BTreeMap::new);
    map.keys().any(|k| k.starts_with(&prefix))
}

fn alloc_trash_leaf(base: &str) -> String {
    if !trash_slot_occupied(base) {
        return String::from(base);
    }
    let mut n = 1usize;
    loop {
        let cand = format!("{}_{}", n, base);
        if !trash_slot_occupied(&cand) {
            return cand;
        }
        n += 1;
    }
}

/// Moves a file or non-system directory into `.Trash/<leaf>` and records its original parent.
pub fn move_to_trash(path: &str) -> Result<String, &'static str> {
    let norm = normalize_name(path)?;
    if norm.starts_with(".Trash/") || norm == ".Trash" {
        return Err("Already in Trash");
    }
    if (is_disk_path(&norm) && norm == "disk")
        || (is_usb_path(&norm) && norm == "usb")
        || (is_gcc_path(&norm) && has_gcc_disk())
    {
        return Err("Cannot trash /disk, /usb, or /opt/gcc mount");
    }
    if matches!(
        norm.as_str(),
        "Applications" | "home" | "home/wmos" | "bin" | "etc" | "tmp"
    ) {
        return Err("Cannot trash system directory");
    }

    let (orig_parent, base) = norm.rsplit_once('/').unwrap_or(("", norm.as_str()));
    let trash_leaf = alloc_trash_leaf(base);
    let trash_path = format!(".Trash/{}", trash_leaf);

    if is_dir(&norm) {
        let src_prefix = format!("{}/", norm);
        let child_files: Vec<(String, Vec<u8>)> = {
            let mut g = IrqGuard::acquire(&RAMFS);
            let map = g.inner_mut().get_or_insert_with(BTreeMap::new);
            map.iter()
                .filter_map(|(k, v)| {
                    k.strip_prefix(&src_prefix)
                        .map(|rel| (String::from(rel), v.clone()))
                })
                .collect()
        };
        let child_dirs: Vec<String> = {
            let mut g = IrqGuard::acquire(&RAMDIRS);
            let dirs = g.inner_mut().get_or_insert_with(BTreeSet::new);
            dirs.iter()
                .filter_map(|d| d.strip_prefix(&src_prefix).map(String::from))
                .collect()
        };
        mkdir(&trash_path)?;
        for d in child_dirs {
            let _ = mkdir(&format!("{}/{}", trash_path, d));
        }
        for (rel, data) in child_files {
            write(&format!("{}/{}", trash_path, rel), &data)?;
        }
        remove_tree(&norm)?;
    } else {
        let bytes = read(&norm).ok_or("File not found")?;
        write(&trash_path, &bytes)?;
        if let Err(e) = remove(&norm) {
            let _ = remove(&trash_path);
            return Err(e);
        }
    }

    {
        let mut g = IrqGuard::acquire(&TRASH_ORIG);
        let origs = g.inner_mut().get_or_insert_with(BTreeMap::new);
        origs.insert(trash_leaf, String::from(orig_parent));
    }
    rcu_dentry_invalidate_all();
    crate::serial_println!("[wmos] trash move {} -> {}", norm, trash_path);
    Ok(trash_path)
}

/// Restores a trashed item from `.Trash/<name>` into `dest_dir` (or its recorded original directory if empty).
pub fn restore_from_trash(name: &str, dest_dir: &str) -> Result<String, &'static str> {
    let base = name
        .trim()
        .trim_start_matches('/')
        .strip_prefix(".Trash/")
        .unwrap_or_else(|| name.trim().trim_start_matches('/'))
        .trim_end_matches('/');
    if base.is_empty() || base.contains('/') || base.contains("..") {
        return Err("Invalid trash item name");
    }
    let trash_path = format!(".Trash/{}", base);
    let recorded_parent = {
        let mut g = IrqGuard::acquire(&TRASH_ORIG);
        let origs = g.inner_mut().get_or_insert_with(BTreeMap::new);
        origs.get(base).cloned()
    };
    let eff_dir = if dest_dir.trim().is_empty() {
        recorded_parent.unwrap_or_default()
    } else {
        String::from(dest_dir.trim().trim_matches('/'))
    };
    let target = if eff_dir.is_empty() {
        String::from(base)
    } else {
        format!("{}/{}", eff_dir, base)
    };

    if is_dir(&trash_path) {
        let prefix = format!("{}/", trash_path);
        let child_files: Vec<(String, Vec<u8>)> = {
            let mut g = IrqGuard::acquire(&RAMFS);
            let map = g.inner_mut().get_or_insert_with(BTreeMap::new);
            map.iter()
                .filter_map(|(k, v)| {
                    k.strip_prefix(&prefix)
                        .map(|rel| (String::from(rel), v.clone()))
                })
                .collect()
        };
        let child_dirs: Vec<String> = {
            let mut g = IrqGuard::acquire(&RAMDIRS);
            let dirs = g.inner_mut().get_or_insert_with(BTreeSet::new);
            dirs.iter()
                .filter_map(|d| d.strip_prefix(&prefix).map(String::from))
                .collect()
        };
        mkdir(&target)?;
        for d in child_dirs {
            let _ = mkdir(&format!("{}/{}", target, d));
        }
        for (rel, data) in child_files {
            write(&format!("{}/{}", target, rel), &data)?;
        }
        let _ = remove_tree(&trash_path);
    } else {
        let bytes = read(&trash_path).ok_or("Item not found in Trash")?;
        write(&target, &bytes)?;
        let _ = remove(&trash_path);
    }

    {
        let mut g = IrqGuard::acquire(&TRASH_ORIG);
        if let Some(origs) = g.inner_mut().as_mut() {
            origs.remove(base);
        }
    }
    rcu_dentry_invalidate_all();
    crate::serial_println!("[wmos] trash restore {} -> {}", base, target);
    Ok(target)
}

/// Permanently deletes all items currently in `.Trash/`.
pub fn empty_trash() -> usize {
    let count = trash_count();
    {
        let mut guard = IrqGuard::acquire(&RAMFS);
        let map = guard.inner_mut().get_or_insert_with(BTreeMap::new);
        let keys: Vec<String> = map
            .keys()
            .filter(|k| k.starts_with(".Trash/"))
            .cloned()
            .collect();
        for k in keys {
            map.remove(&k);
        }
    }
    {
        let mut guard = IrqGuard::acquire(&RAMDIRS);
        let dirs = guard.inner_mut().get_or_insert_with(BTreeSet::new);
        let dkeys: Vec<String> = dirs
            .iter()
            .filter(|d| d.starts_with(".Trash/"))
            .cloned()
            .collect();
        for d in dkeys {
            dirs.remove(&d);
        }
    }
    {
        let mut guard = IrqGuard::acquire(&TRASH_ORIG);
        if let Some(origs) = guard.inner_mut().as_mut() {
            origs.clear();
        }
    }
    rcu_dentry_invalidate_all();
    crate::serial_println!("[wmos] trash empty count={}", count);
    count
}

/// Lists top-level files and directories currently stored inside `.Trash/`.
pub fn list_trash() -> Vec<FileEntry> {
    let mut entries = Vec::new();
    {
        let mut dir_guard = IrqGuard::acquire(&RAMDIRS);
        let dirs = dir_guard.inner_mut().get_or_insert_with(BTreeSet::new);
        for d in dirs.iter() {
            if let Some(rest) = d.strip_prefix(".Trash/") {
                if !rest.is_empty() && !rest.contains('/') {
                    entries.push(FileEntry {
                        name: String::from(rest),
                        size: 0,
                    });
                }
            }
        }
    }
    {
        let mut guard = IrqGuard::acquire(&RAMFS);
        let map = guard.inner_mut().get_or_insert_with(BTreeMap::new);
        for (k, v) in map.iter() {
            if let Some(rest) = k.strip_prefix(".Trash/") {
                if !rest.contains('/') {
                    entries.push(FileEntry {
                        name: String::from(rest),
                        size: v.len(),
                    });
                }
            }
        }
    }
    entries
}

/// Returns the number of top-level items currently in `.Trash/`.
pub fn trash_count() -> usize {
    list_trash().len()
}

#[inline]
fn is_disk_path(norm: &str) -> bool {
    norm == "disk" || norm.starts_with("disk/")
}

#[inline]
fn is_usb_path(norm: &str) -> bool {
    norm == "usb" || norm.starts_with("usb/")
}

#[inline]
fn is_gcc_path(norm: &str) -> bool {
    norm == "opt/gcc" || norm.starts_with("opt/gcc/")
}

fn split_usb_rel(norm: &str) -> Result<&str, &'static str> {
    let Some(rest) = norm.strip_prefix("usb/") else {
        return Err("Invalid /usb path");
    };
    if rest.is_empty() {
        return Err("Invalid /usb path");
    }
    Ok(rest)
}

fn split_disk_rel(norm: &str) -> Result<&str, &'static str> {
    let Some(rest) = norm.strip_prefix("disk/") else {
        return Err("Invalid /disk path");
    };
    if rest.is_empty() {
        return Err("Invalid /disk path");
    }
    // Protect bootloader firmware directories on the EFI System Partition
    let top = rest.split('/').next().unwrap_or("");
    if top.eq_ignore_ascii_case("EFI") || top.eq_ignore_ascii_case("boot") {
        return Err("Protected bootloader directory on /disk");
    }
    Ok(rest)
}

/// Enables or disables Kiosk read-only lock on the `/disk/` FAT32 mount.
#[inline]
pub fn set_disk_readonly(ro: bool) {
    DISK_READONLY.store(ro, Ordering::Release);
}

/// Returns `true` when Kiosk read-only mode locks `/disk/` writes and deletes.
#[inline]
pub fn is_disk_readonly() -> bool {
    DISK_READONLY.load(Ordering::Acquire)
}

/// Exports an isolated deep-copy snapshot of the entire in-memory RAMFS.
pub fn export_ramfs_snapshot() -> BTreeMap<String, Vec<u8>> {
    let mut guard = IrqGuard::acquire(&RAMFS);
    guard.inner_mut().get_or_insert_with(BTreeMap::new).clone()
}

/// Restores the in-memory RAMFS from a previously captured snapshot.
pub fn restore_ramfs_snapshot(snap: BTreeMap<String, Vec<u8>>) {
    {
        let mut guard = IrqGuard::acquire(&RAMFS);
        *guard.inner_mut() = Some(snap);
    }
    rcu_dentry_invalidate_all();
}

/// Initializes the RAMFS, default POSIX directory hierarchy, and seed files.
pub fn init() {
    {
        let mut dir_guard = IrqGuard::acquire(&RAMDIRS);
        let dirs = dir_guard.inner_mut().get_or_insert_with(BTreeSet::new);
        dirs.clear();
        for &d in &[
            ".Trash",
            "Applications",
            "Program Files",
            "System",
            "System/Library",
            "System/Library/Desktop Pictures",
            "bin",
            "etc",
            "home",
            "home/wmos",
            "home/wmos/Code",
            "home/wmos/Desktop",
            "home/wmos/Documents",
            "home/wmos/Downloads",
            "home/wmos/Movies",
            "home/wmos/Pictures",
            "lib",
            "lib/codecs",
            "opt",
            "tmp",
            "usr",
            "usr/bin",
            "usr/share",
            "usr/share/applications",
            "usr/share/backgrounds",
        ] {
            dirs.insert(String::from(d));
        }
    }

    {
        let mut orig_guard = IrqGuard::acquire(&TRASH_ORIG);
        *orig_guard.inner_mut() = Some(BTreeMap::new());
    }

    let mut guard = IrqGuard::acquire(&RAMFS);
    let map = guard.inner_mut().get_or_insert_with(BTreeMap::new);
    map.clear();

    map.insert(
        String::from("readme.txt"),
        Vec::from(
            &b"WMOS v36.0.0 Apple Unified Commercial OS (Chunked Video Streaming + Multi-File C99 Make + Full WebPKI RSA/P-256 + Mission Control + Android Super Device APK + Bare-Metal PC Installer)\n\
               Shortcuts: F1 Spotlight | F2 Device/UI | F3 Theme | F4 Home/Desktop | F5 Launchpad | Alt+Tab\n\
               Apps: hwcheck / install / device / mp3 / music / play / codec / cc / gcc / run / js / qq / chrome / ping / telnet.\n"[..],
        ),
    );
    map.insert(
        String::from("motd.txt"),
        Vec::from(
            &b"Welcome to WMOS v36.0.0 Apple Unified Commercial OS (zh_CN.UTF-8 / en_US.UTF-8)!\n\
               Try: hwcheck, install list, device ipad, device iphone, mp3 play /disk/Media/music.mp3, run /home/wmos/Code/hello.c.\n"[..],
        ),
    );
    map.insert(
        String::from("home/wmos/Code/hello.c"),
        Vec::from(
            &b"#include <stdio.h>\n\
#include <unistd.h>\n\
#include <wmos.h>\n\n\
int main(int argc, char **argv) {\n\
    printf(\"Hello from WMOS Native C99 (TinyCC ELF64)!\\n\");\n\
    printf(\"PID=%d Uptime=%lds argc=%d\\n\", getpid(), wmos_uptime(), argc);\n\
    if (argc > 1) {\n\
        printf(\"Args:\");\n\
        for (int i = 1; i < argc; i++) printf(\" [%d]=%s\", i, argv[i]);\n\
        printf(\"\\n\");\n\
    }\n\
    int sum = 0;\n\
    for (int i = 1; i <= 100; i++) sum += i;\n\
    printf(\"Gauss sum(1..100) = %d\\n\", sum);\n\
    return 0;\n\
}\n"[..],
        ),
    );
    map.insert(
        String::from("home/wmos/Code/fib_sort.c"),
        Vec::from(
            &b"#include <stdio.h>\n\
#include <stdlib.h>\n\
#include <stdint.h>\n\n\
static uint64_t fib(int n) {\n\
    uint64_t a = 0, b = 1;\n\
    for (int i = 0; i < n; i++) { uint64_t t = a + b; a = b; b = t; }\n\
    return a;\n\
}\n\n\
static int cmp_int(const void *a, const void *b) {\n\
    int x = *(const int *)a, y = *(const int *)b;\n\
    return (x > y) - (x < y);\n\
}\n\n\
int main(void) {\n\
    int n = 10;\n\
    int *arr = (int *)malloc((size_t)n * sizeof(int));\n\
    if (!arr) return 1;\n\
    int seed[10] = { 42, 7, 99, 13, 256, 3, 18, 64, 1, 88 };\n\
    for (int i = 0; i < n; i++) arr[i] = seed[i];\n\
    qsort(arr, (size_t)n, sizeof(int), cmp_int);\n\
    printf(\"Sorted:\");\n\
    for (int i = 0; i < n; i++) printf(\" %d\", arr[i]);\n\
    printf(\"\\n\");\n\
    printf(\"fib(20)=%llu fib(35)=%llu\\n\", (unsigned long long)fib(20), (unsigned long long)fib(35));\n\
    free(arr);\n\
    return 0;\n\
}\n"[..],
        ),
    );
    map.insert(
        String::from("home/wmos/Code/math_io.c"),
        Vec::from(
            &b"#include <stdio.h>\n\
#include <math.h>\n\
#include <string.h>\n\n\
int main(void) {\n\
    printf(\"SSE2 Math: sqrt(2)=%.6f hypot(3,4)=%.2f sin(30deg)=%.6f\\n\",\n\
           sqrt(2.0), hypot(3.0, 4.0), sin(M_PI / 6.0));\n\
    const char *path = \"/tmp/c_demo_io.txt\";\n\
    FILE *w = fopen(path, \"w\");\n\
    if (!w) return 1;\n\
    fprintf(w, \"WMOS_C99_IO_OK pi=%.5f\\n\", M_PI);\n\
    fclose(w);\n\
    FILE *r = fopen(path, \"r\");\n\
    if (!r) return 2;\n\
    char line[128];\n\
    if (fgets(line, sizeof(line), r)) printf(\"ReadBack: %s\", line);\n\
    fclose(r);\n\
    return 0;\n\
}\n"[..],
        ),
    );
    map.insert(
        String::from("home/wmos/Code/gui_demo.c"),
        Vec::from(
            &b"#include <stdio.h>\n\
#include <stdlib.h>\n\
#include <stdint.h>\n\
#include <string.h>\n\
#include <wmos_gui.h>\n\n\
#define WIN_W 340\n\
#define WIN_H 200\n\n\
int main(int argc, char **argv) {\n\
    int win_id = wmos_win_open(\"WMOS C99 Native GUI App\", WIN_W, WIN_H);\n\
    if (win_id <= 0) { printf(\"GUI_DEMO_FAIL open=%d\\n\", win_id); return 1; }\n\
    uint32_t *fb = (uint32_t *)malloc((size_t)(WIN_W * WIN_H) * sizeof(uint32_t));\n\
    if (!fb) { wmos_win_close(win_id); return 2; }\n\
    for (int y = 0; y < WIN_H; y++) {\n\
        uint32_t row = wmos_rgb((uint8_t)(18 + (y * 36) / WIN_H), (uint8_t)(28 + (y * 62) / WIN_H), (uint8_t)(58 + (y * 92) / WIN_H));\n\
        for (int x = 0; x < WIN_W; x++) fb[y * WIN_W + x] = row;\n\
    }\n\
    wmos_fill_rect(fb, WIN_W, WIN_H, 20, 22, WIN_W - 40, 156, wmos_rgb(28, 36, 54));\n\
    wmos_fill_rect(fb, WIN_W, WIN_H, 20, 22, WIN_W - 40, 4, wmos_rgb(56, 189, 248));\n\
    wmos_fill_rect(fb, WIN_W, WIN_H, 36, 44, 60, 44, wmos_rgb(16, 185, 129));\n\
    wmos_fill_rect(fb, WIN_W, WIN_H, 108, 44, 60, 44, wmos_rgb(59, 130, 246));\n\
    wmos_fill_rect(fb, WIN_W, WIN_H, 180, 44, 60, 44, wmos_rgb(168, 85, 247));\n\
    wmos_fill_rect(fb, WIN_W, WIN_H, 252, 44, 52, 44, wmos_rgb(245, 158, 11));\n\
    wmos_fill_rect(fb, WIN_W, WIN_H, 36, 106, WIN_W - 72, 16, wmos_rgb(51, 65, 85));\n\
    wmos_fill_rect(fb, WIN_W, WIN_H, 36, 106, 196, 16, wmos_rgb(56, 189, 248));\n\
    int pres = wmos_win_present(win_id, fb, WIN_W * WIN_H);\n\
    free(fb);\n\
    if (pres < 0) { wmos_win_close(win_id); return 3; }\n\
    wmos_win_event_t ev;\n\
    int got = wmos_win_poll(win_id, &ev);\n\
    if (argc > 1 && strcmp(argv[1], \"--close\") == 0) wmos_win_close(win_id);\n\
    printf(\"GUI_DEMO_PASS win_id=%d pixels=%d poll=%d\\n\", win_id, WIN_W * WIN_H, got);\n\
    return 0;\n\
}\n"[..],
        ),
    );
    map.insert(
        String::from("home/wmos/Code/ui_kit_demo.c"),
        Vec::from(include_bytes!("../../../user/demos/ui_kit_demo.c").as_slice()),
    );
    map.insert(
        String::from("home/wmos/Code/fib.wasm"),
        Vec::from(crate::user::wasm::DEMO_WASM_BYTES),
    );
    map.insert(
        String::from("home/wmos/Code/project/Makefile"),
        Vec::from(
            &b"# WMOS v36.0.0 Multi-File C99 Project\n\
TARGET = /disk/bin/wmos_calc.elf\n\
SRCS = math_util.c main.c\n\
CFLAGS = -I/home/wmos/Code/project\n"[..],
        ),
    );
    map.insert(
        String::from("home/wmos/Code/project/math_util.h"),
        Vec::from(
            &b"#ifndef WMOS_MATH_UTIL_H\n\
#define WMOS_MATH_UTIL_H\n\
#include <stdint.h>\n\
int wmos_gcd(int a, int b);\n\
uint64_t wmos_fact(int n);\n\
#endif\n"[..],
        ),
    );
    map.insert(
        String::from("home/wmos/Code/project/math_util.c"),
        Vec::from(
            &b"#include \"math_util.h\"\n\
int wmos_gcd(int a, int b) {\n\
    while (b != 0) { int t = a % b; a = b; b = t; }\n\
    return a;\n\
}\n\
uint64_t wmos_fact(int n) {\n\
    uint64_t r = 1;\n\
    for (int i = 2; i <= n; i++) r *= (uint64_t)i;\n\
    return r;\n\
}\n"[..],
        ),
    );
    map.insert(
        String::from("home/wmos/Code/project/main.c"),
        Vec::from(
            &b"#include <stdio.h>\n\
#include \"math_util.h\"\n\
int main(void) {\n\
    int g = wmos_gcd(252, 105);\n\
    unsigned long long f = (unsigned long long)wmos_fact(12);\n\
    printf(\"MultiFile C99 OK gcd=%d fact12=%llu\\n\", g, f);\n\
    return 0;\n\
}\n"[..],
        ),
    );
    map.insert(
        String::from("home/wmos/Movies/aurora_anim.gif"),
        crate::gfx::gif::generate_demo_animated_gif(),
    );
    map.insert(
        String::from("notes.txt"),
        Vec::from(
            "WMOS 文本编辑 (TextEdit)\n支持 Ctrl+Space 拼音输入中文，Ctrl+C / Ctrl+V 跨应用剪贴板，点击 Save 保存。\n"
                .as_bytes(),
        ),
    );
    map.insert(
        String::from("home/wmos/Documents/cn_guide.txt"),
        Vec::from(
            "欢迎使用 WMOS v36.0.0 苹果全形态融合商用操作系统（长视频连续流式播控 + 多文件 C99 Make 构建 + 全算法 WebPKI TLS 1.3 + 安卓原生超级终端伴侣）！\n\
             - 物理 Windows PC 实机引导与磁盘安装（hwcheck / install）：原生支持 xHCI USB HID 键盘/鼠标实时轮询、Realtek RTL8168/8111/8139 与 Intel e1000/e1000e 有线网卡，支持 GPT+FAT32 EFI 实机安装到 SATA/NVMe 硬盘并独立 UEFI 冷启动！\n\
             - 苹果三形态自适应外壳（device auto|mac|ipad|iphone|split|island|home）：横屏桌面默认 macOS Sequoia，支持一键切换 iPadOS 18 台前调度与 50/50 双屏分屏，竖屏手机设备自动进入 iOS 18 灵动岛 + SpringBoard 桌面小组件 + 多任务卡片切换器，控制中心支持设备形态切换与 Intel HDA 音量滑块！\n\
             - 开箱直放原生 MP3 音乐与全能影音（mp3 / music / play / codec）：内置零插件 minimp3 解码器与纯 Rust ID3v1/v2 歌名/歌手/内嵌封面解析，支持 Intel HDA 连续流式播控、进度拖动与歌单自动切歌；一键安装 FFmpeg 全能插件更可通吃 H.264 High/HEVC/VP9/MKV/WebM/AAC/Opus/WebP！\n\
             - 系统内原生编译运行 C99 程序（cc / gcc / tcc / run）：内置真实 TinyCC 编译器与轻量 WMOS C SDK（/disk/sdk/），可将任意 .c 源码秒级编译为独立 x86_64 ELF64 机器码并运行，存入 /disk/bin/ 后即可作为系统原生命令直接调用（示例位于 /home/wmos/Code/）！\n\
             - 现代桌面外设与多媒体：原生 PCIe USB 3.0 xHCI 控制器与热插拔设备枚举（lsusb）、Intel HDA/AC97 48kHz 立体声 PCM 音频播放与混音器（audio）。\n\
             - 多进程 POSIX 与跨核工作窃取：支持 Ring-3 管道（pipe/dup）、子进程嵌套派生与回收（spawn/wait4/jobs/proctest）及每核无锁运行队列（smp runq）。\n\
             - 多核 SMP 与抢占调度：ACPI MADT + Local/IO APIC + Limine 多核唤醒 + PIT 硬件定时器优先级抢占，支持 lscpu / smp bench / sched。\n\
             - 商业存储与云网卡驱动：原生 PCIe NVMe 1.4、VirtIO 1.0 Block/Net 与 AHCI/e1000 统一抽象，支持 AWS/GCP/阿里云/KVM 直接启动。\n\
             - 真实 QuickJS ES2023 引擎：运行于硬件隔离 Ring-3（SSE2 浮点 + Linux/musl 系统调用），支持 js/node 与浏览器 <script>。\n\
             - 企鹅聊 QQ：支持局域网 UDP :19999 自动发现直连与广域网 TCP :19998 实时跨网聊天。\n\
             - 原生谷歌浏览器：支持标签页、HTTP 真实网页浏览、QuickJS 脚本执行、4K 相片预览与一键设为壁纸。\n\
             - 跨生态软件安装：兼容 Linux(.deb)/macOS(.dmg)/Windows(.exe/.msi) 及 apt/brew/winget。\n\
             - 4K 相片壁纸引擎：支持 JPEG/PNG/GIF/BMP/TGA/PPM，内置 3840x2160 4K 风景壁纸。\n\
             - 中文输入：在文本编辑按 Ctrl+Space 开启内置拼音输入法。\n"
                .as_bytes(),
        ),
    );
    map.insert(
        String::from("home/wmos/Documents/demo.js"),
        Vec::from(
            "// Real QuickJS ES2023 running in WMOS Ring-3 with IEEE-754 SSE2 hardware floats\n\
             const nums = [1, 2, 3, 4, 5];\n\
             const squares = nums.map(n => n * n);\n\
             console.log('Engine:', WMOS.engine);\n\
             console.log('SSE2 Float sqrt(2)=', Math.sqrt(2).toFixed(6), 'PI=', Math.PI.toFixed(5));\n\
             console.log('ES2023 Map/JSON:', JSON.stringify({ squares, sum: squares.reduce((a, b) => a + b, 0) }));\n\
             Promise.resolve('Async Promise microtask OK!').then(msg => console.log(msg));\n"
                .as_bytes(),
        ),
    );
    map.insert(
        String::from("home/wmos/Downloads/google-chrome-stable.deb"),
        Vec::from(
            "Package: google-chrome\n\
             Name: Google Chrome\n\
             NameZh: 谷歌浏览器 Chrome\n\
             Version: 131.0\n\
             Category: Browser\n\
             Exec: open chrome\n"
                .as_bytes(),
        ),
    );
    map.insert(
        String::from("home/wmos/Downloads/GoogleChrome.dmg"),
        Vec::from(
            "Package: google-chrome\n\
             Name: Google Chrome\n\
             NameZh: 谷歌浏览器 Chrome\n\
             Version: 131.0\n\
             Category: Browser\n\
             Exec: open chrome\n"
                .as_bytes(),
        ),
    );
    map.insert(
        String::from("home/wmos/Downloads/ChromeSetup.exe"),
        Vec::from(
            "MZ\n\
             Package: google-chrome\n\
             Name: Google Chrome\n\
             NameZh: 谷歌浏览器 Chrome\n\
             Version: 131.0\n\
             Category: Browser\n\
             Exec: open chrome\n"
                .as_bytes(),
        ),
    );
    map.insert(
        String::from("home/wmos/Downloads/demo-tool.deb"),
        Vec::from(
            "Package: demo-tool\n\
             Name: Demo Tool\n\
             NameZh: 演示工具\n\
             Version: 1.0.0\n\
             Category: Utilities\n\
             Exec: echo Hello from Linux .deb package on WMOS!\n"
                .as_bytes(),
        ),
    );
    map.insert(
        String::from("home/wmos/Downloads/sample.desktop"),
        Vec::from(
            "[Desktop Entry]\n\
             Type=Application\n\
             Name=Weather App\n\
             Name[zh_CN]=天气看板\n\
             Exec=pkg run weather\n\
             Categories=Utility;\n"
                .as_bytes(),
        ),
    );
    map.insert(
        String::from("etc/hostname"),
        Vec::from(&b"wmos-mac\n"[..]),
    );
    map.insert(
        String::from("etc/os-release"),
        Vec::from(&b"NAME=\"WMOS\"\nVERSION=\"36.0.0\"\nID=wmos\nPRETTY_NAME=\"WMOS v36.0.0 Apple Unified Commercial OS (Video Stream + C99 Make + WebPKI + Super Device)\"\n"[..]),
    );
    map.insert(
        String::from("home/wmos/welcome.txt"),
        Vec::from(&b"Hello wmos! Home directory is ~/ (/home/wmos). Try 'ui use classic' or 'defaults write theme light'.\n"[..]),
    );
    drop(guard);
    rcu_dentry_invalidate_all();
}

/// Scans the AHCI SATA disk for a FAT32 partition and mounts its files under `disk/`.
pub fn mount_fat32_disk() -> usize {
    let vol = fat32::scan_disk();
    let count = vol.as_ref().map_or(0, |v| v.files.len());
    {
        let mut guard = IrqGuard::acquire(&DISKFS);
        *guard.inner_mut() = vol;
    }
    rcu_dentry_invalidate_all();
    count
}

/// Returns `true` if a FAT32 disk partition is mounted under `disk/`.
pub fn is_disk_mounted() -> bool {
    let mut guard = IrqGuard::acquire(&DISKFS);
    guard.inner_mut().is_some()
}

/// Returns all mounted FAT32 files prefixed with `disk/`.
pub fn list_disk() -> Vec<FileEntry> {
    let mut guard = IrqGuard::acquire(&DISKFS);
    match guard.inner_mut() {
        Some(vol) => vol
            .files
            .iter()
            .map(|f| FileEntry {
                name: f.path.clone(),
                size: f.size,
            })
            .collect(),
        None => Vec::new(),
    }
}

/// Scans the attached xHCI USB 3.0 Mass Storage drive for a FAT32 partition and mounts under `usb/`.
pub fn mount_usb_fat32() -> usize {
    let vol = fat32::scan_bus_with_prefix(crate::drivers::block::BlockBus::Usb, "usb");
    let count = vol.as_ref().map_or(0, |v| v.files.len());
    {
        let mut guard = IrqGuard::acquire(&USBFS);
        *guard.inner_mut() = vol;
    }
    rcu_dentry_invalidate_all();
    count
}

/// Safely unmounts the USB Mass Storage FAT32 volume under `usb/`.
pub fn unmount_usb_fat32() -> bool {
    let was_mounted = {
        let mut guard = IrqGuard::acquire(&USBFS);
        guard.inner_mut().take().is_some()
    };
    if was_mounted {
        rcu_dentry_invalidate_all();
    }
    was_mounted
}

/// Returns `true` if a USB Mass Storage FAT32 drive is mounted under `usb/`.
pub fn is_usb_mounted() -> bool {
    let mut guard = IrqGuard::acquire(&USBFS);
    guard.inner_mut().is_some()
}

/// Returns all mounted USB FAT32 files prefixed with `usb/`.
pub fn list_usb() -> Vec<FileEntry> {
    let mut guard = IrqGuard::acquire(&USBFS);
    match guard.inner_mut() {
        Some(vol) => vol
            .files
            .iter()
            .map(|f| FileEntry {
                name: f.path.clone(),
                size: f.size,
            })
            .collect(),
        None => Vec::new(),
    }
}

/// Scans attached AHCI, NVMe, and VirtIO-Blk disks (skipping the primary `/disk` bus unless it
/// itself carries `WMOSGCC`) for a FAT32 GNU GCC toolchain volume (label `WMOSGCC` or containing
/// `bin/gcc`) and mounts it read-only under `/opt/gcc`.
#[allow(dead_code)]
pub fn mount_gcc_fat32() -> Option<(Fat32Info, usize)> {
    let primary_bus = {
        let mut guard = IrqGuard::acquire(&DISKFS);
        guard.inner_mut().as_ref().map(|v| v.bus)
    };
    let buses = [
        crate::drivers::block::BlockBus::VirtioBlk,
        crate::drivers::block::BlockBus::Nvme,
        crate::drivers::block::BlockBus::Ahci,
        crate::drivers::block::BlockBus::Ahci1,
        crate::drivers::block::BlockBus::Ahci2,
        crate::drivers::block::BlockBus::Ahci3,
    ];
    let disks = crate::drivers::block::list_disks();
    for bus in buses {
        if Some(bus) == primary_bus {
            continue;
        }
        if !disks.iter().any(|d| d.bus == bus && d.has_fat32) {
            continue;
        }
        if let Some(vol) = fat32::mount_volume_with_prefix(bus, "opt/gcc") {
            if vol.is_gcc_toolchain_volume() {
                let info = vol.info();
                let count = vol.files.len();
                let lbl = if info.volume_label.is_empty() {
                    "WMOSGCC"
                } else {
                    info.volume_label.as_str()
                };
                {
                    let mut guard = IrqGuard::acquire(&GCCFS);
                    *guard.inner_mut() = Some(vol);
                }
                rcu_dentry_invalidate_all();
                crate::serial_println!(
                    "[wmos] gcc disk fat32 ok bus={} label={} mount=/opt/gcc files={}",
                    info.bus.name(),
                    lbl,
                    count
                );
                return Some((info, count));
            }
        }
    }

    let primary_is_gcc = {
        let mut guard = IrqGuard::acquire(&DISKFS);
        guard.inner_mut().as_ref().map_or(false, |v| {
            v.volume_label.eq_ignore_ascii_case("WMOSGCC") || v.find_file("disk/bin/gcc").is_some()
        })
    };
    if primary_is_gcc {
        if let Some(bus) = primary_bus {
            if let Some(vol) = fat32::mount_volume_with_prefix(bus, "opt/gcc") {
                let info = vol.info();
                let count = vol.files.len();
                let lbl = if info.volume_label.is_empty() {
                    "WMOSGCC"
                } else {
                    info.volume_label.as_str()
                };
                {
                    let mut guard = IrqGuard::acquire(&GCCFS);
                    *guard.inner_mut() = Some(vol);
                }
                rcu_dentry_invalidate_all();
                crate::serial_println!(
                    "[wmos] gcc disk fat32 ok bus={} label={} mount=/opt/gcc files={}",
                    info.bus.name(),
                    lbl,
                    count
                );
                return Some((info, count));
            }
        }
    }

    None
}

/// Returns `true` if a GNU GCC toolchain FAT32 volume is mounted under `/opt/gcc`.
pub fn has_gcc_disk() -> bool {
    let mut guard = IrqGuard::acquire(&GCCFS);
    guard.inner_mut().is_some()
}

/// Returns summary metadata for the mounted `/opt/gcc` FAT32 toolchain volume, if present.
pub fn gcc_disk_info() -> Option<Fat32Info> {
    let mut guard = IrqGuard::acquire(&GCCFS);
    guard.inner_mut().as_ref().map(Fat32Volume::info)
}

/// Returns all mounted GNU GCC toolchain FAT32 files prefixed with `opt/gcc/`.
pub fn list_gcc() -> Vec<FileEntry> {
    let mut guard = IrqGuard::acquire(&GCCFS);
    match guard.inner_mut() {
        Some(vol) => vol
            .files
            .iter()
            .map(|f| FileEntry {
                name: f.path.clone(),
                size: f.size,
            })
            .collect(),
        None => Vec::new(),
    }
}

/// Lists all files recursively under `dir_path` (or across all mounts when empty/`/`).
pub fn list_files(dir_path: &str) -> Vec<FileEntry> {
    let norm = dir_path.trim().trim_matches('/');
    let prefix = if norm.is_empty() || norm == "." {
        String::new()
    } else {
        format!("{}/", norm)
    };
    let mut out: Vec<FileEntry> = Vec::new();
    let collect_matching = |entries: Vec<FileEntry>, out: &mut Vec<FileEntry>| {
        for e in entries {
            if prefix.is_empty() || e.name.starts_with(&prefix) {
                out.push(e);
            }
        }
    };

    if norm == "opt/gcc" || norm.starts_with("opt/gcc/") {
        collect_matching(list_gcc(), &mut out);
        if out.is_empty() {
            collect_matching(list(), &mut out);
        }
    } else if norm == "disk" || norm.starts_with("disk/") {
        collect_matching(list_disk(), &mut out);
    } else if norm == "usb" || norm.starts_with("usb/") {
        collect_matching(list_usb(), &mut out);
    } else if norm == "ext4" || norm.starts_with("ext4/") {
        collect_matching(list_ext4(), &mut out);
    } else {
        collect_matching(list(), &mut out);
        if norm.is_empty() || norm == "opt" {
            collect_matching(list_gcc(), &mut out);
        }
        if norm.is_empty() {
            collect_matching(list_disk(), &mut out);
            collect_matching(list_usb(), &mut out);
            collect_matching(list_ext4(), &mut out);
        }
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

/// Lists immediate child directories (with `size = 0`) and files inside `dir_path` across VFS mounts.
pub fn list_dir(dir_path: &str) -> Vec<FileEntry> {
    let norm = dir_path.trim().trim_matches('/');
    let norm = if norm == "." { "" } else { norm };
    let prefix = if norm.is_empty() {
        String::new()
    } else {
        format!("{}/", norm)
    };
    let mut entries: BTreeMap<String, usize> = BTreeMap::new();

    if norm.is_empty() {
        entries.insert(String::from("opt"), 0);
        if is_disk_mounted() {
            entries.insert(String::from("disk"), 0);
        }
        if is_usb_mounted() {
            entries.insert(String::from("usb"), 0);
        }
        if is_ext4_mounted() {
            entries.insert(String::from("ext4"), 0);
        }
    } else if norm == "opt" && has_gcc_disk() {
        entries.insert(String::from("opt/gcc"), 0);
    }

    for d in list_dirs() {
        let trimmed = d.trim_matches('/');
        let rel = if prefix.is_empty() {
            Some(trimmed)
        } else {
            trimmed.strip_prefix(prefix.as_str())
        };
        if let Some(rest) = rel {
            if let Some(seg) = rest.split('/').next() {
                if !seg.is_empty() {
                    let full = if prefix.is_empty() {
                        String::from(seg)
                    } else {
                        format!("{}{}", prefix, seg)
                    };
                    entries.entry(full).or_insert(0);
                }
            }
        }
    }

    for f in list_files(norm) {
        let trimmed = f.name.trim_matches('/');
        let rel = if prefix.is_empty() {
            Some(trimmed)
        } else {
            trimmed.strip_prefix(prefix.as_str())
        };
        if let Some(rest) = rel {
            if let Some((seg, _)) = rest.split_once('/') {
                if !seg.is_empty() {
                    let full = if prefix.is_empty() {
                        String::from(seg)
                    } else {
                        format!("{}{}", prefix, seg)
                    };
                    entries.entry(full).or_insert(0);
                }
            } else if !rest.is_empty() {
                let full = if prefix.is_empty() {
                    String::from(rest)
                } else {
                    format!("{}{}", prefix, rest)
                };
                entries.insert(full, f.size);
            }
        }
    }

    entries
        .into_iter()
        .map(|(name, size)| FileEntry { name, size })
        .collect()
}

/// Scans attached non-FAT32 block buses (VirtIO-Blk, NVMe, AHCI, USB) and mounts the first `ext4` volume under `ext4/`.
pub fn mount_ext4_disk() -> Option<(Ext4Info, usize)> {
    let buses = [
        crate::drivers::block::BlockBus::VirtioBlk,
        crate::drivers::block::BlockBus::Nvme,
        crate::drivers::block::BlockBus::Ahci,
        crate::drivers::block::BlockBus::Ahci1,
        crate::drivers::block::BlockBus::Ahci2,
        crate::drivers::block::BlockBus::Ahci3,
        crate::drivers::block::BlockBus::Usb,
    ];
    let disks = crate::drivers::block::list_disks();
    for bus in buses {
        if !disks.iter().any(|d| d.bus == bus && !d.has_fat32) {
            continue;
        }
        if let Some(vol) = Ext4Volume::mount(bus) {
            let info = vol.info();
            let files = vol.list_root().len();
            {
                let mut guard = IrqGuard::acquire(&EXT4FS);
                *guard.inner_mut() = Some(vol);
            }
            rcu_dentry_invalidate_all();
            return Some((info, files));
        }
    }
    None
}

/// Returns `true` if a Linux `ext4` volume is mounted at `/ext4/`.
pub fn is_ext4_mounted() -> bool {
    let mut guard = IrqGuard::acquire(&EXT4FS);
    guard.inner_mut().is_some()
}

/// Returns mounted `ext4` volume metadata if present.
pub fn ext4_info() -> Option<Ext4Info> {
    let mut guard = IrqGuard::acquire(&EXT4FS);
    guard.inner_mut().as_ref().map(Ext4Volume::info)
}

/// Kernel-internal controlled writer for A/B bootloader config (`boot/limine/limine.conf` ONLY).
/// Preserves the user-facing `"Protected bootloader directory on /disk"` guard for all other paths.
pub(crate) fn write_bootloader_cfg(rel: &str, data: &[u8]) -> Result<usize, &'static str> {
    if rel != "boot/limine/limine.conf" {
        return Err("Protected bootloader directory on /disk");
    }
    if is_disk_readonly() {
        crate::serial_println!("[wmos] fs write blocked (ro)");
        return Err("Read-only kiosk mode");
    }
    let res = {
        let mut guard = IrqGuard::acquire(&DISKFS);
        let vol = guard.inner_mut().as_mut().ok_or("No FAT32 disk mounted")?;
        fat32::write_path(vol, rel, data)
    };
    if res.is_ok() {
        rcu_dentry_invalidate_all();
    }
    res
}

/// Returns JBD2 journal audit info for the mounted `/ext4/` filesystem.
pub fn ext4_journal_info() -> Option<ext4::Ext4JournalInfo> {
    let mut guard = IrqGuard::acquire(&EXT4FS);
    guard.inner_mut().as_ref().map(Ext4Volume::journal_info)
}

/// Commits a cleanly checkpointed JBD2 descriptor + commit transaction into the mounted `/ext4/` journal.
pub fn ext4_journal_commit_tx() -> Result<(u32, u64, u64), &'static str> {
    if is_disk_readonly() {
        return Err("Read-only kiosk mode");
    }
    let mut guard = IrqGuard::acquire(&EXT4FS);
    let vol = guard.inner_mut().as_ref().ok_or("No ext4 disk mounted")?;
    vol.journal_commit_tx()
}

/// Lists entries in any nested `/ext4/<dir>` directory.
pub fn ext4_list_dir(rel: &str) -> Result<Vec<ext4::Ext4DirEntry>, &'static str> {
    let mut guard = IrqGuard::acquire(&EXT4FS);
    let vol = guard.inner_mut().as_ref().ok_or("No ext4 disk mounted")?;
    vol.list_dir(rel)
}

/// Lists all root entries in the mounted `/ext4/` filesystem prefixed with `ext4/`.
pub fn list_ext4() -> Vec<FileEntry> {
    let mut guard = IrqGuard::acquire(&EXT4FS);
    match guard.inner_mut() {
        Some(vol) => vol
            .list_root()
            .into_iter()
            .map(|e| FileEntry {
                name: format!("ext4/{}", e.name),
                size: e.size,
            })
            .collect(),
        None => Vec::new(),
    }
}

/// Returns all RAMFS entries sorted by filename.
pub fn list() -> Vec<FileEntry> {
    let mut guard = IrqGuard::acquire(&RAMFS);
    let map = guard.inner_mut().get_or_insert_with(BTreeMap::new);
    map.iter()
        .map(|(name, data)| FileEntry {
            name: name.clone(),
            size: data.len(),
        })
        .collect()
}

/// Returns the byte length of `name` from mounted FAT32, ext4, or RAMFS metadata without reading disk sectors.
pub fn file_size(name: &str) -> Option<usize> {
    let mut key = [0u8; RCU_DENTRY_MAX_PATH];
    if let Some(len) = normalize_path_inline(name, &mut key) {
        let norm_bytes = &key[..len];
        if let Some(entry) = rcu_dentry_lookup_norm(norm_bytes) {
            return if entry.exists && !entry.is_dir {
                Some(entry.size)
            } else {
                None
            };
        }
        let norm_str = unsafe { core::str::from_utf8_unchecked(norm_bytes) };
        let (ex, dir, sz) = probe_vfs_dentry_uncached(norm_str);
        rcu_dentry_populate_norm(norm_bytes, ex, dir, sz);
        return if ex && !dir { Some(sz) } else { None };
    }
    let norm = normalize_name(name).ok()?;
    let (ex, dir, sz) = probe_vfs_dentry_uncached(&norm);
    if ex && !dir {
        Some(sz)
    } else {
        None
    }
}

/// Returns `(bus, extents, file_size)` for a mounted FAT32 `/disk/` or `/usb/` file without loading payloads.
pub fn file_extents_with_bus(
    path: &str,
) -> Option<(crate::drivers::block::BlockBus, Vec<(u64, u64)>, u64)> {
    let norm = normalize_name(path).ok()?;
    let meta = if norm.starts_with("disk/") {
        let mut guard = IrqGuard::acquire(&DISKFS);
        let vol = guard.inner_mut().as_ref()?;
        let rec = vol.find_file(&norm)?;
        (
            vol.bus,
            vol.fat_start_lba,
            vol.data_start_lba,
            vol.sectors_per_cluster,
            rec.start_cluster,
            rec.size as u64,
        )
    } else if norm.starts_with("usb/") {
        let mut guard = IrqGuard::acquire(&USBFS);
        let vol = guard.inner_mut().as_ref()?;
        let rec = vol.find_file(&norm)?;
        (
            vol.bus,
            vol.fat_start_lba,
            vol.data_start_lba,
            vol.sectors_per_cluster,
            rec.start_cluster,
            rec.size as u64,
        )
    } else if norm.starts_with("opt/gcc/") {
        let mut guard = IrqGuard::acquire(&GCCFS);
        let vol = guard.inner_mut().as_ref()?;
        let rec = vol.find_file(&norm)?;
        (
            vol.bus,
            vol.fat_start_lba,
            vol.data_start_lba,
            vol.sectors_per_cluster,
            rec.start_cluster,
            rec.size as u64,
        )
    } else {
        return None;
    };

    let extents = fat32::cluster_chain_extents(meta.0, meta.1, meta.2, meta.3, meta.4, meta.5)?;
    Some((meta.0, extents, meta.5))
}

/// Returns `(extents, file_size)` for a mounted FAT32 `/disk/` or `/usb/` file with contiguous clusters coalesced.
/// Each extent is `(lba_start, sector_count)`.
#[allow(dead_code)]
pub fn file_extents(path: &str) -> Option<(Vec<(u64, u64)>, u64)> {
    let (_, extents, size) = file_extents_with_bus(path)?;
    Some((extents, size))
}

/// Reads the raw bytes of `name` from mounted FAT32 `disk/`, USB `usb/`, or RAMFS.
pub fn read(name: &str) -> Option<Vec<u8>> {
    let norm = normalize_name(name).ok()?;
    if procfs::is_virtual_path(&norm) {
        return procfs::read_virtual(&norm);
    }
    if norm.starts_with("disk/") {
        let meta = {
            let mut guard = IrqGuard::acquire(&DISKFS);
            let vol = guard.inner_mut().as_ref()?;
            let rec = vol.find_file(&norm)?;
            (
                vol.bus,
                vol.fat_start_lba,
                vol.data_start_lba,
                vol.sectors_per_cluster,
                rec.start_cluster,
                rec.size,
            )
        };
        return fat32::read_file_region_on(meta.0, meta.1, meta.2, meta.3, meta.4, meta.5);
    }
    if let Some(rel) = norm.strip_prefix("ext4/") {
        let mut guard = IrqGuard::acquire(&EXT4FS);
        let vol = guard.inner_mut().as_ref()?;
        return vol.read_file(rel);
    }
    if norm.starts_with("opt/gcc/") {
        let meta = {
            let mut guard = IrqGuard::acquire(&GCCFS);
            if let Some(vol) = guard.inner_mut().as_ref() {
                vol.find_file(&norm).map(|rec| {
                    (
                        vol.bus,
                        vol.fat_start_lba,
                        vol.data_start_lba,
                        vol.sectors_per_cluster,
                        rec.start_cluster,
                        rec.size,
                    )
                })
            } else {
                None
            }
        };
        if let Some(m) = meta {
            return fat32::read_file_region_on(m.0, m.1, m.2, m.3, m.4, m.5);
        }
        if has_gcc_disk() {
            return None;
        }
    }
    if norm.starts_with("usb/") {
        let meta = {
            let mut guard = IrqGuard::acquire(&USBFS);
            let vol = guard.inner_mut().as_ref()?;
            let rec = vol.find_file(&norm)?;
            (
                vol.bus,
                vol.fat_start_lba,
                vol.data_start_lba,
                vol.sectors_per_cluster,
                rec.start_cluster,
                rec.size,
            )
        };
        return fat32::read_file_region_on(meta.0, meta.1, meta.2, meta.3, meta.4, meta.5);
    }

    let mut guard = IrqGuard::acquire(&RAMFS);
    let map = guard.inner_mut().get_or_insert_with(BTreeMap::new);
    map.get(&norm).cloned()
}

/// Reads `name` as a UTF-8 `String` if it exists.
pub fn read_to_string(name: &str) -> Option<String> {
    let bytes = read(name)?;
    Some(match String::from_utf8(bytes) {
        Ok(s) => s,
        Err(e) => String::from_utf8_lossy(e.as_bytes()).into_owned(),
    })
}

/// Writes `data` to `name` in RAMFS or nested `/disk/` FAT32 storage (with automatic VFAT LFN).
pub fn write(name: &str, data: &[u8]) -> Result<usize, &'static str> {
    let norm = normalize_name(name)?;
    if is_gcc_path(&norm) && has_gcc_disk() {
        return Err("Read-only GCC toolchain mount (/opt/gcc)");
    }
    if is_disk_path(&norm) {
        if is_disk_readonly() {
            crate::serial_println!("[wmos] fs write blocked (ro)");
            return Err("Read-only kiosk mode");
        }
        let rel = split_disk_rel(&norm)?;
        let written = {
            let mut guard = IrqGuard::acquire(&DISKFS);
            let vol = guard.inner_mut().as_mut().ok_or("No FAT32 disk mounted")?;
            fat32::write_path(vol, rel, data)?
        };
        rcu_dentry_invalidate_all();
        crate::serial_println!("[wmos] fs disk write {} ok ({} B)", norm, written);
        return Ok(written);
    }
    if is_usb_path(&norm) {
        if is_disk_readonly() {
            crate::serial_println!("[wmos] fs write blocked (ro)");
            return Err("Read-only kiosk mode");
        }
        let rel = split_usb_rel(&norm)?;
        let written = {
            let mut guard = IrqGuard::acquire(&USBFS);
            let vol = guard.inner_mut().as_mut().ok_or("No USB FAT32 drive mounted")?;
            fat32::write_path(vol, rel, data)?
        };
        rcu_dentry_invalidate_all();
        crate::serial_println!("[wmos] fs usb write {} ok ({} B)", norm, written);
        return Ok(written);
    }
    if let Some(rel) = norm.strip_prefix("ext4/") {
        if is_disk_readonly() {
            crate::serial_println!("[wmos] fs write blocked (ro)");
            return Err("Read-only kiosk mode");
        }
        let written = {
            let mut guard = IrqGuard::acquire(&EXT4FS);
            let vol = guard.inner_mut().as_mut().ok_or("No ext4 disk mounted")?;
            vol.write_file(rel, data)?
        };
        rcu_dentry_invalidate(&norm);
        return Ok(written);
    }

    ensure_parent_dirs(&norm);
    {
        let mut guard = IrqGuard::acquire(&RAMFS);
        let map = guard.inner_mut().get_or_insert_with(BTreeMap::new);
        map.insert(norm.clone(), data.to_vec());
    }
    rcu_dentry_invalidate(&norm);
    Ok(data.len())
}

/// Alias for [`write`] writing `data` into `name` across VFS mounts and coherently invalidating the RCU dentry cache.
#[allow(dead_code)]
#[inline]
pub fn write_file(name: &str, data: &[u8]) -> Result<usize, &'static str> {
    write(name, data)
}

/// Appends `data` to `name` in RAMFS or nested `/disk/` FAT32 storage.
pub fn append(name: &str, data: &[u8]) -> Result<usize, &'static str> {
    let norm = normalize_name(name)?;
    if is_gcc_path(&norm) && has_gcc_disk() {
        return Err("Read-only GCC toolchain mount (/opt/gcc)");
    }
    if is_disk_path(&norm) {
        if is_disk_readonly() {
            crate::serial_println!("[wmos] fs write blocked (ro)");
            return Err("Read-only kiosk mode");
        }
        let rel = split_disk_rel(&norm)?;
        let total = {
            let mut guard = IrqGuard::acquire(&DISKFS);
            let vol = guard.inner_mut().as_mut().ok_or("No FAT32 disk mounted")?;
            let mut combined = vol
                .find_file(&norm)
                .and_then(|rec| fat32::read_file(vol, rec))
                .unwrap_or_default();
            combined.extend_from_slice(data);
            fat32::write_path(vol, rel, &combined)?
        };
        rcu_dentry_invalidate_all();
        crate::serial_println!("[wmos] fs disk write {} ok ({} B)", norm, total);
        return Ok(data.len());
    }
    if is_usb_path(&norm) {
        if is_disk_readonly() {
            crate::serial_println!("[wmos] fs write blocked (ro)");
            return Err("Read-only kiosk mode");
        }
        let rel = split_usb_rel(&norm)?;
        let total = {
            let mut guard = IrqGuard::acquire(&USBFS);
            let vol = guard.inner_mut().as_mut().ok_or("No USB FAT32 drive mounted")?;
            let mut combined = vol
                .find_file(&norm)
                .and_then(|rec| fat32::read_file(vol, rec))
                .unwrap_or_default();
            combined.extend_from_slice(data);
            fat32::write_path(vol, rel, &combined)?
        };
        rcu_dentry_invalidate_all();
        crate::serial_println!("[wmos] fs usb write {} ok ({} B)", norm, total);
        return Ok(data.len());
    }
    if let Some(rel) = norm.strip_prefix("ext4/") {
        if is_disk_readonly() {
            crate::serial_println!("[wmos] fs write blocked (ro)");
            return Err("Read-only kiosk mode");
        }
        {
            let mut guard = IrqGuard::acquire(&EXT4FS);
            let vol = guard.inner_mut().as_mut().ok_or("No ext4 disk mounted")?;
            let mut combined = vol.read_file(rel).unwrap_or_default();
            if combined.len().saturating_add(data.len()) > ext4::MAX_EXT4_FILE_BYTES {
                return Err("ext4 write exceeds 16 MiB limit");
            }
            combined.extend_from_slice(data);
            vol.write_file(rel, &combined)?;
        }
        rcu_dentry_invalidate(&norm);
        return Ok(data.len());
    }

    ensure_parent_dirs(&norm);
    {
        let mut guard = IrqGuard::acquire(&RAMFS);
        let map = guard.inner_mut().get_or_insert_with(BTreeMap::new);
        let buf = map.entry(norm.clone()).or_default();
        buf.extend_from_slice(data);
    }
    rcu_dentry_invalidate(&norm);
    Ok(data.len())
}

/// Creates an empty file at `name` in RAMFS or nested `/disk/` FAT32 storage if absent.
pub fn touch(name: &str) -> Result<(), &'static str> {
    let norm = normalize_name(name)?;
    if is_gcc_path(&norm) && has_gcc_disk() {
        return Err("Read-only GCC toolchain mount (/opt/gcc)");
    }
    if is_disk_path(&norm) {
        if is_disk_readonly() {
            crate::serial_println!("[wmos] fs write blocked (ro)");
            return Err("Read-only kiosk mode");
        }
        let rel = split_disk_rel(&norm)?;
        let mut created = false;
        {
            let mut guard = IrqGuard::acquire(&DISKFS);
            let vol = guard.inner_mut().as_mut().ok_or("No FAT32 disk mounted")?;
            let exists = vol.find_file(&norm).is_some();
            if !exists {
                fat32::write_path(vol, rel, &[])?;
                created = true;
            }
        }
        if created {
            rcu_dentry_invalidate_all();
            crate::serial_println!("[wmos] fs disk write {} ok (0 B)", norm);
        }
        return Ok(());
    }
    if is_usb_path(&norm) {
        if is_disk_readonly() {
            crate::serial_println!("[wmos] fs write blocked (ro)");
            return Err("Read-only kiosk mode");
        }
        let rel = split_usb_rel(&norm)?;
        let mut created = false;
        {
            let mut guard = IrqGuard::acquire(&USBFS);
            let vol = guard.inner_mut().as_mut().ok_or("No USB FAT32 drive mounted")?;
            let exists = vol.find_file(&norm).is_some();
            if !exists {
                fat32::write_path(vol, rel, &[])?;
                created = true;
            }
        }
        if created {
            rcu_dentry_invalidate_all();
            crate::serial_println!("[wmos] fs usb write {} ok (0 B)", norm);
        }
        return Ok(());
    }
    if let Some(rel) = norm.strip_prefix("ext4/") {
        if is_disk_readonly() {
            crate::serial_println!("[wmos] fs write blocked (ro)");
            return Err("Read-only kiosk mode");
        }
        let mut created = false;
        {
            let mut guard = IrqGuard::acquire(&EXT4FS);
            let vol = guard.inner_mut().as_mut().ok_or("No ext4 disk mounted")?;
            if vol.resolve_path(rel).is_none() {
                vol.write_file(rel, &[])?;
                created = true;
            }
        }
        if created {
            rcu_dentry_invalidate(&norm);
        }
        return Ok(());
    }

    ensure_parent_dirs(&norm);
    {
        let mut guard = IrqGuard::acquire(&RAMFS);
        let map = guard.inner_mut().get_or_insert_with(BTreeMap::new);
        map.entry(norm.clone()).or_default();
    }
    rcu_dentry_invalidate(&norm);
    Ok(())
}

/// Removes `name` from RAMFS or nested `/disk/` FAT32 storage.
pub fn remove(name: &str) -> Result<(), &'static str> {
    let norm = normalize_name(name)?;
    if is_gcc_path(&norm) && has_gcc_disk() {
        return Err("Read-only GCC toolchain mount (/opt/gcc)");
    }
    if is_disk_path(&norm) {
        if is_disk_readonly() {
            crate::serial_println!("[wmos] fs write blocked (ro)");
            return Err("Read-only kiosk mode");
        }
        let rel = split_disk_rel(&norm)?;
        {
            let mut guard = IrqGuard::acquire(&DISKFS);
            let vol = guard.inner_mut().as_mut().ok_or("No FAT32 disk mounted")?;
            fat32::delete_path(vol, rel)?;
        }
        rcu_dentry_invalidate_all();
        crate::serial_println!("[wmos] fs disk rm {} ok", norm);
        return Ok(());
    }
    if is_usb_path(&norm) {
        if is_disk_readonly() {
            crate::serial_println!("[wmos] fs write blocked (ro)");
            return Err("Read-only kiosk mode");
        }
        let rel = split_usb_rel(&norm)?;
        {
            let mut guard = IrqGuard::acquire(&USBFS);
            let vol = guard.inner_mut().as_mut().ok_or("No USB FAT32 drive mounted")?;
            fat32::delete_path(vol, rel)?;
        }
        rcu_dentry_invalidate_all();
        crate::serial_println!("[wmos] fs usb rm {} ok", norm);
        return Ok(());
    }
    if let Some(rel) = norm.strip_prefix("ext4/") {
        if is_disk_readonly() {
            crate::serial_println!("[wmos] fs write blocked (ro)");
            return Err("Read-only kiosk mode");
        }
        let res = {
            let mut guard = IrqGuard::acquire(&EXT4FS);
            let vol = guard.inner_mut().as_mut().ok_or("No ext4 disk mounted")?;
            vol.unlink(rel)
        };
        if res.is_ok() {
            rcu_dentry_invalidate(&norm);
        }
        return res;
    }

    let removed = {
        let mut guard = IrqGuard::acquire(&RAMFS);
        let map = guard.inner_mut().get_or_insert_with(BTreeMap::new);
        map.remove(&norm).is_some()
    };
    if removed {
        rcu_dentry_invalidate(&norm);
        Ok(())
    } else {
        Err("File not found")
    }
}

/// Alias for [`remove`] deleting `name` across VFS mounts and coherently invalidating the RCU dentry cache.
#[allow(dead_code)]
#[inline]
pub fn delete_file(name: &str) -> Result<(), &'static str> {
    remove(name)
}

/// Returns total file count and byte usage across the RAMFS.
pub fn stats() -> FsStats {
    let mut guard = IrqGuard::acquire(&RAMFS);
    let map = guard.inner_mut().get_or_insert_with(BTreeMap::new);
    let total_bytes = map.values().map(|v| v.len()).sum();
    FsStats {
        file_count: map.len(),
        total_bytes,
    }
}

/// Runs a write/read/remove verification test against the RAMFS.
pub fn self_test() -> bool {
    const TEST_FILE: &str = ".fs_test";
    const PAYLOAD: &[u8] = b"wmos-ramfs-ok\n";

    if write(TEST_FILE, PAYLOAD).is_err() {
        return false;
    }

    match read(TEST_FILE) {
        Some(bytes) if bytes.as_slice() == PAYLOAD => {}
        _ => {
            let _ = remove(TEST_FILE);
            return false;
        }
    }

    if remove(TEST_FILE).is_err() {
        return false;
    }

    read(TEST_FILE).is_none()
}

/// Self-test for WMOS v92.0.0 multi-port AHCI (`BlockBus::Ahci1..3`), C++20 FAT32 capacity
/// constants (`4096` files, `16` dir depth, `96 MiB` reads, `128`-sector bursts), and `O(log N)`
/// case-insensitive `Fat32Volume` binary-search lookup & index rebuild after mutation.
#[allow(dead_code)]
pub fn storage_fat32_v88_selftest() -> bool {
    use crate::drivers::{ahci, block::BlockBus};
    use crate::fs::fat32::FatFileRecord;

    // 1. Verify v88 FAT32 and multi-port AHCI capacity constants.
    if fat32::MAX_DIR_DEPTH < 16
        || fat32::MAX_FAT_FILES < 4096
        || fat32::MAX_CLUSTER_HOPS < 524_288
        || fat32::MAX_READ_BYTES < 96 * 1024 * 1024
        || fat32::MAX_READ_BURST_SECTORS < 128
        || ahci::MAX_AHCI_DISKS < 4
    {
        return false;
    }

    // 2. Verify BlockBus::Ahci..Ahci3 canonical names and slot conversions.
    let ahci_buses = [
        (0usize, BlockBus::Ahci, "ahci"),
        (1usize, BlockBus::Ahci1, "ahci1"),
        (2usize, BlockBus::Ahci2, "ahci2"),
        (3usize, BlockBus::Ahci3, "ahci3"),
    ];
    for &(slot, bus, expected_name) in &ahci_buses {
        if bus.name() != expected_name
            || bus.ahci_slot() != Some(slot)
            || BlockBus::from_ahci_slot(slot) != Some(bus)
        {
            return false;
        }
    }
    if BlockBus::from_ahci_slot(ahci::MAX_AHCI_DISKS).is_some()
        || ahci::disk_info_at(ahci::MAX_AHCI_DISKS).is_some()
    {
        return false;
    }

    // 3. Construct an in-memory Fat32Volume modeling a GNU C++20 toolchain volume on Ahci1.
    let mut files = Vec::with_capacity(72);
    files.push(FatFileRecord {
        path: String::from("opt/gcc/bin/gcc"),
        start_cluster: 10,
        size: 1_240_000,
    });
    files.push(FatFileRecord {
        path: String::from("opt/gcc/bin/g++"),
        start_cluster: 20,
        size: 1_260_000,
    });
    files.push(FatFileRecord {
        path: String::from("opt/gcc/libexec/gcc/x86_64-linux-gnu/13.3.0/cc1plus"),
        start_cluster: 30,
        size: 38_500_000,
    });
    files.push(FatFileRecord {
        path: String::from("opt/gcc/include/c++/13.3.0/MixedCaseHeader.hpp"),
        start_cluster: 40,
        size: 4096,
    });
    for i in 0..64u32 {
        files.push(FatFileRecord {
            path: format!("opt/gcc/include/c++/13.3.0/bits/hdr_{:03}.h", i),
            start_cluster: 100 + i,
            size: 1024 + (i as usize) * 16,
        });
    }

    let dirs = alloc::vec![
        String::from("opt/gcc/bin"),
        String::from("opt/gcc/include"),
        String::from("opt/gcc/include/c++/13.3.0"),
        String::from("opt/gcc/include/c++/13.3.0/bits"),
        String::from("opt/gcc/Libexec/GCC"),
    ];

    let mut vol = Fat32Volume {
        bus: BlockBus::Ahci1,
        mount_prefix: "opt/gcc",
        volume_label: String::from("WMOSGCC"),
        sectors_per_cluster: 8,
        fat_start_lba: 2048,
        data_start_lba: 4096,
        num_fats: 2,
        sectors_per_fat: 1024,
        root_cluster: 2,
        total_clusters: 65536,
        files,
        dirs,
        file_index: Vec::new(),
        dir_index: Vec::new(),
    };
    vol.rebuild_index();

    // 4. Exact-case and case-insensitive O(log N) file & dir lookups.
    let exact = match vol.find_file("opt/gcc/include/c++/13.3.0/MixedCaseHeader.hpp") {
        Some(r) => r,
        None => return false,
    };
    if exact.start_cluster != 40 || exact.size != 4096 {
        return false;
    }

    let ci_hdr = match vol.find_file("OPT/GCC/INCLUDE/C++/13.3.0/mixedcaseheader.hpp") {
        Some(r) => r,
        None => return false,
    };
    if ci_hdr.start_cluster != 40 || ci_hdr.size != 4096 {
        return false;
    }

    let ci_cc1plus = match vol.find_file("opt/gcc/LIBEXEC/gcc/x86_64-linux-gnu/13.3.0/CC1PLUS") {
        Some(r) => r,
        None => return false,
    };
    if ci_cc1plus.start_cluster != 30 || ci_cc1plus.size != 38_500_000 {
        return false;
    }

    let ci_mid = match vol.find_file("opt/gcc/include/c++/13.3.0/BITS/HDR_042.H") {
        Some(r) => r,
        None => return false,
    };
    if ci_mid.start_cluster != 142 || ci_mid.size != 1024 + 42 * 16 {
        return false;
    }

    if !vol.has_dir("opt/gcc/include/c++/13.3.0/bits")
        || !vol.has_dir("OPT/GCC/INCLUDE/C++/13.3.0/BITS")
        || !vol.has_dir("opt/gcc/libexec/gcc")
    {
        return false;
    }

    // 5. Miss lookups (non-existent file, directory queried as file, file queried as dir).
    if vol.find_file("opt/gcc/bin/missing_tool").is_some()
        || vol.find_file("opt/gcc/include/c++/13.3.0/bits").is_some()
        || vol.has_dir("opt/gcc/bin/g++")
        || vol.has_dir("opt/gcc/nonexistent/dir")
    {
        return false;
    }

    // 6. Mutable lookup & toolchain volume detection without volume label.
    if let Some(rec) = vol.find_file_mut("OPT/GCC/BIN/G++") {
        rec.size = 1_300_000;
    } else {
        return false;
    }
    if vol.find_file("opt/gcc/bin/g++").map(|r| r.size) != Some(1_300_000) {
        return false;
    }
    vol.volume_label.clear();
    if !vol.is_gcc_toolchain_volume() {
        return false;
    }

    // 7. Mutation (add, delete, rename) followed by rebuild_index().
    vol.files.push(FatFileRecord {
        path: String::from("opt/gcc/include/c++/13.3.0/ranges"),
        start_cluster: 500,
        size: 8192,
    });
    vol.dirs.push(String::from("opt/gcc/share/doc"));
    vol.files.retain(|f| f.path != "opt/gcc/bin/g++");
    if let Some(rec) = vol
        .files
        .iter_mut()
        .find(|f| f.path == "opt/gcc/include/c++/13.3.0/MixedCaseHeader.hpp")
    {
        rec.path = String::from("opt/gcc/include/c++/13.3.0/RenamedHeader.hpp");
    }
    vol.rebuild_index();

    if vol
        .find_file("OPT/GCC/INCLUDE/C++/13.3.0/RANGES")
        .map(|r| r.start_cluster)
        != Some(500)
        || !vol.has_dir("OPT/GCC/SHARE/DOC")
        || vol.find_file("opt/gcc/bin/g++").is_some()
        || vol
            .find_file("opt/gcc/include/c++/13.3.0/MixedCaseHeader.hpp")
            .is_some()
        || vol
            .find_file("opt/gcc/include/c++/13.3.0/renamedheader.hpp")
            .map(|r| r.start_cluster)
            != Some(40)
    {
        return false;
    }

    true
}

/// Self-test for WMOS v89 multi-block-group `16 MiB` `ext4` driver (Depth-0/1/2 extent trees,
/// multi-group block/inode mapping, `i_blocks` 512-byte sector accounting, and CRC-16 `GDT_CSUM`).
#[allow(dead_code)]
pub fn ext4_large_multigroup_v89_selftest() -> bool {
    ext4::ext4_large_multigroup_v89_selftest()
}
