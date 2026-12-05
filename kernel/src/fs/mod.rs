pub mod fat32;

use alloc::collections::{BTreeMap, BTreeSet};
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::arch::asm;
use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicBool, Ordering};

use crate::arch::cpu;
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

static DISK_READONLY: AtomicBool = AtomicBool::new(false);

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
        if prefix != "disk" && !prefix.starts_with("disk/") {
            dirs.insert(prefix.clone());
        }
    }
}

/// Creates a virtual directory (and missing parent segments) in RAMFS.
pub fn mkdir(path: &str) -> Result<(), &'static str> {
    let norm = normalize_name(path)?;
    if is_disk_path(&norm) {
        return Err("FAT32 /disk subdirectories are not supported");
    }
    {
        let mut fs_guard = IrqGuard::acquire(&RAMFS);
        let map = fs_guard.inner_mut().get_or_insert_with(BTreeMap::new);
        if map.contains_key(&norm) {
            return Err("File exists at path");
        }
    }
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
    Ok(())
}

/// Removes an empty virtual directory from RAMFS.
pub fn rmdir(path: &str) -> Result<(), &'static str> {
    let norm = normalize_name(path)?;
    if is_disk_path(&norm) {
        return Err("Cannot remove /disk directory");
    }
    let child_prefix = format!("{}/", norm);
    {
        let mut fs_guard = IrqGuard::acquire(&RAMFS);
        let map = fs_guard.inner_mut().get_or_insert_with(BTreeMap::new);
        if map.keys().any(|k| k.starts_with(&child_prefix)) {
            return Err("Directory not empty");
        }
    }
    let mut guard = IrqGuard::acquire(&RAMDIRS);
    let dirs = guard.inner_mut().get_or_insert_with(BTreeSet::new);
    if !dirs.contains(&norm) {
        return Err("Directory not found");
    }
    if dirs.iter().any(|d| d.starts_with(&child_prefix)) {
        return Err("Directory not empty");
    }
    dirs.remove(&norm);
    Ok(())
}

/// Returns `true` if `path` refers to `/`, `/disk`, or a registered RAMFS directory.
pub fn is_dir(path: &str) -> bool {
    let trimmed = path.trim().trim_matches('/');
    if trimmed.is_empty() || trimmed == "." || trimmed == "disk" {
        return true;
    }
    let Ok(norm) = normalize_name(trimmed) else {
        return false;
    };
    if norm == "disk" {
        return true;
    }
    let mut guard = IrqGuard::acquire(&RAMDIRS);
    let dirs = guard.inner_mut().get_or_insert_with(BTreeSet::new);
    dirs.contains(&norm)
}

/// Lists all virtual directories registered in RAMFS.
pub fn list_dirs() -> Vec<String> {
    let mut guard = IrqGuard::acquire(&RAMDIRS);
    let dirs = guard.inner_mut().get_or_insert_with(BTreeSet::new);
    dirs.iter().cloned().collect()
}

/// Copies file contents from `src` to `dst` across RAMFS or `/disk/`.
pub fn copy(src: &str, dst: &str) -> Result<usize, &'static str> {
    let bytes = read(src).ok_or("Source file not found")?;
    write(dst, &bytes)
}

/// Moves or renames a file from `src` to `dst`.
pub fn rename(src: &str, dst: &str) -> Result<(), &'static str> {
    let _ = copy(src, dst)?;
    remove(src)
}

#[inline]
fn is_disk_path(norm: &str) -> bool {
    norm == "disk" || norm.starts_with("disk/")
}

fn split_disk_root(norm: &str) -> Result<&str, &'static str> {
    let Some(rest) = norm.strip_prefix("disk/") else {
        return Err("Protected disk subdirectory (root /disk/<8.3> only)");
    };
    if rest.is_empty() || rest.contains('/') {
        return Err("Protected disk subdirectory (root /disk/<8.3> only)");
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
    let mut guard = IrqGuard::acquire(&RAMFS);
    *guard.inner_mut() = Some(snap);
}

/// Initializes the RAMFS, default POSIX directory hierarchy, and seed files.
pub fn init() {
    {
        let mut dir_guard = IrqGuard::acquire(&RAMDIRS);
        let dirs = dir_guard.inner_mut().get_or_insert_with(BTreeSet::new);
        dirs.clear();
        for &d in &[
            "bin",
            "etc",
            "home",
            "home/wmos",
            "home/wmos/Desktop",
            "home/wmos/Documents",
            "tmp",
        ] {
            dirs.insert(String::from(d));
        }
    }

    let mut guard = IrqGuard::acquire(&RAMFS);
    let map = guard.inner_mut().get_or_insert_with(BTreeMap::new);
    map.clear();

    map.insert(
        String::from("readme.txt"),
        Vec::from(
            &b"WMOS v8.0.0 Personal Desktop OS (macOS-style Pluggable UI + Mac/Linux POSIX Shell)\n\
               Shortcuts: F1 Spotlight | F2 Switch UI (macos/classic/terminal/kiosk) | F3 Theme\n\
               Root /disk/<8.3> persists across reboots; backend HTTP :8080 starts only on demand ('httpd start').\n"[..],
        ),
    );
    map.insert(
        String::from("motd.txt"),
        Vec::from(
            &b"Welcome to WMOS v8.0.0 Personal Desktop!\n\
               Try: sw_vers, uname -a, neofetch, ls -la, cat readme.txt | grep POSIX, ui list, open calc.\n"[..],
        ),
    );
    map.insert(
        String::from("notes.txt"),
        Vec::from(
            &b"WMOS TextEdit\n\
               Edit this note and click [Save] to store it in RAMFS or /disk/<8.3>.\n"[..],
        ),
    );
    map.insert(
        String::from("etc/hostname"),
        Vec::from(&b"wmos-mac\n"[..]),
    );
    map.insert(
        String::from("etc/os-release"),
        Vec::from(&b"NAME=\"WMOS\"\nVERSION=\"8.0.0\"\nID=wmos\nPRETTY_NAME=\"WMOS v8.0.0 Personal Desktop\"\n"[..]),
    );
    map.insert(
        String::from("home/wmos/welcome.txt"),
        Vec::from(&b"Hello wmos! Home directory is ~/ (/home/wmos). Try 'ui use classic' or 'defaults write theme light'.\n"[..]),
    );
}

/// Scans the AHCI SATA disk for a FAT32 partition and mounts its files under `disk/`.
pub fn mount_fat32_disk() -> usize {
    let vol = fat32::scan_disk();
    let count = vol.as_ref().map_or(0, |v| v.files.len());
    let mut guard = IrqGuard::acquire(&DISKFS);
    *guard.inner_mut() = vol;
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

/// Reads the raw bytes of `name` from either the mounted FAT32 `disk/` or RAMFS.
pub fn read(name: &str) -> Option<Vec<u8>> {
    let norm = normalize_name(name).ok()?;
    if norm.starts_with("disk/") {
        let mut guard = IrqGuard::acquire(&DISKFS);
        let vol = guard.inner_mut().as_ref()?;
        let rec = vol
            .files
            .iter()
            .find(|f| f.path == norm)
            .or_else(|| vol.files.iter().find(|f| f.path.eq_ignore_ascii_case(&norm)))?;
        return fat32::read_file(vol, rec);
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

/// Writes `data` to `name` in RAMFS or root `/disk/<8.3>` FAT32 storage.
pub fn write(name: &str, data: &[u8]) -> Result<usize, &'static str> {
    let norm = normalize_name(name)?;
    if is_disk_path(&norm) {
        if is_disk_readonly() {
            crate::serial_println!("[wmos] fs write blocked (ro)");
            return Err("Read-only kiosk mode");
        }
        let rest = split_disk_root(&norm)?;
        let written = {
            let mut guard = IrqGuard::acquire(&DISKFS);
            let vol = guard.inner_mut().as_mut().ok_or("No FAT32 disk mounted")?;
            fat32::write_root_file(vol, rest, data)?
        };
        crate::serial_println!("[wmos] fs disk write {} ok ({} B)", norm, written);
        return Ok(written);
    }

    ensure_parent_dirs(&norm);
    let mut guard = IrqGuard::acquire(&RAMFS);
    let map = guard.inner_mut().get_or_insert_with(BTreeMap::new);
    map.insert(norm, data.to_vec());
    Ok(data.len())
}

/// Appends `data` to `name` in RAMFS or root `/disk/<8.3>` FAT32 storage.
pub fn append(name: &str, data: &[u8]) -> Result<usize, &'static str> {
    let norm = normalize_name(name)?;
    if is_disk_path(&norm) {
        if is_disk_readonly() {
            crate::serial_println!("[wmos] fs write blocked (ro)");
            return Err("Read-only kiosk mode");
        }
        let rest = split_disk_root(&norm)?;
        let total = {
            let mut guard = IrqGuard::acquire(&DISKFS);
            let vol = guard.inner_mut().as_mut().ok_or("No FAT32 disk mounted")?;
            let mut combined = vol
                .files
                .iter()
                .find(|f| f.path == norm)
                .or_else(|| vol.files.iter().find(|f| f.path.eq_ignore_ascii_case(&norm)))
                .and_then(|rec| fat32::read_file(vol, rec))
                .unwrap_or_default();
            combined.extend_from_slice(data);
            fat32::write_root_file(vol, rest, &combined)?
        };
        crate::serial_println!("[wmos] fs disk write {} ok ({} B)", norm, total);
        return Ok(data.len());
    }

    ensure_parent_dirs(&norm);
    let mut guard = IrqGuard::acquire(&RAMFS);
    let map = guard.inner_mut().get_or_insert_with(BTreeMap::new);
    let buf = map.entry(norm).or_default();
    buf.extend_from_slice(data);
    Ok(data.len())
}

/// Creates an empty file at `name` in RAMFS or root `/disk/<8.3>` FAT32 storage if absent.
pub fn touch(name: &str) -> Result<(), &'static str> {
    let norm = normalize_name(name)?;
    if is_disk_path(&norm) {
        if is_disk_readonly() {
            crate::serial_println!("[wmos] fs write blocked (ro)");
            return Err("Read-only kiosk mode");
        }
        let rest = split_disk_root(&norm)?;
        let mut created = false;
        {
            let mut guard = IrqGuard::acquire(&DISKFS);
            let vol = guard.inner_mut().as_mut().ok_or("No FAT32 disk mounted")?;
            let exists = vol
                .files
                .iter()
                .any(|f| f.path == norm || f.path.eq_ignore_ascii_case(&norm));
            if !exists {
                fat32::write_root_file(vol, rest, &[])?;
                created = true;
            }
        }
        if created {
            crate::serial_println!("[wmos] fs disk write {} ok (0 B)", norm);
        }
        return Ok(());
    }

    ensure_parent_dirs(&norm);
    let mut guard = IrqGuard::acquire(&RAMFS);
    let map = guard.inner_mut().get_or_insert_with(BTreeMap::new);
    map.entry(norm).or_default();
    Ok(())
}

/// Removes `name` from RAMFS or root `/disk/<8.3>` FAT32 storage.
pub fn remove(name: &str) -> Result<(), &'static str> {
    let norm = normalize_name(name)?;
    if is_disk_path(&norm) {
        if is_disk_readonly() {
            crate::serial_println!("[wmos] fs write blocked (ro)");
            return Err("Read-only kiosk mode");
        }
        let rest = split_disk_root(&norm)?;
        {
            let mut guard = IrqGuard::acquire(&DISKFS);
            let vol = guard.inner_mut().as_mut().ok_or("No FAT32 disk mounted")?;
            fat32::delete_root_file(vol, rest)?;
        }
        crate::serial_println!("[wmos] fs disk rm {} ok", norm);
        return Ok(());
    }

    let mut guard = IrqGuard::acquire(&RAMFS);
    let map = guard.inner_mut().get_or_insert_with(BTreeMap::new);
    if map.remove(&norm).is_some() {
        Ok(())
    } else {
        Err("File not found")
    }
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
