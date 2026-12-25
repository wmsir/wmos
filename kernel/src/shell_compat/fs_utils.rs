//! Full Linux & macOS filesystem, path, symlink, xattr, permission & VFS utilities.
//!
//! Pure `#![no_std]` (`alloc`), 100% Stable Rust, zero floating-point arithmetic.
//! Implements persistent symlink resolution, extended attributes (`xattr`), macOS/BSD file flags
//! (`chflags`), and POSIX/GNU/macOS filesystem tools spanning RAMFS, `/disk`, `/usb`, `/ext4`,
//! `/proc`, `/sys`, and `/dev`.

#![allow(dead_code)]

use alloc::collections::{BTreeMap, BTreeSet};
use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU64, Ordering};

use crate::arch::pit;
use crate::arch::sync::{TicketSpinLock, LOCK_LEVEL_SUBSYSTEM};
use crate::auth;
use crate::boot_info::{BootSummary, FramebufferInfo};
use crate::drivers::{block, xhci};
use crate::fs;
use crate::fs::procfs;
use crate::gfx::color::{self, Color, Theme};
use crate::gfx::plugin::UiPluginId;
use crate::shell::ShellAction;

use super::{format_human_size, glob_match, CompatResult, ShellContext, ShellOut};

const MAX_SYMLINK_HOPS: usize = 8;
const MAX_WALK_DEPTH: usize = 24;

/// macOS/BSD `chflags` bit: hidden in Finder / standard listings.
const FLAG_HIDDEN: u32 = 1 << 0;
/// macOS/BSD `chflags` bit: user immutable (`uchg`).
const FLAG_UCHG: u32 = 1 << 1;

static MKTEMP_SEQ: AtomicU64 = AtomicU64::new(1);

struct FsCompatState {
    symlinks: BTreeMap<String, String>,
    xattrs: BTreeMap<String, BTreeMap<String, Vec<u8>>>,
    flags: BTreeMap<String, u32>,
    mtimes: BTreeMap<String, u64>,
}

impl FsCompatState {
    fn new() -> Self {
        Self {
            symlinks: BTreeMap::new(),
            xattrs: BTreeMap::new(),
            flags: BTreeMap::new(),
            mtimes: BTreeMap::new(),
        }
    }
}

static FS_COMPAT: TicketSpinLock<Option<FsCompatState>> =
    TicketSpinLock::with_level(None, LOCK_LEVEL_SUBSYSTEM, "shell_fs_compat");

// ============================================================================
// Persistent Symlink Table, Extended Attributes & File Flags API
// ============================================================================

/// Normalizes any path into a clean canonical absolute path starting with `/`.
fn normalize_abs_path(raw: &str) -> String {
    let trimmed = raw.trim();
    let mut parts: Vec<&str> = Vec::new();
    for seg in trimmed.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            s => parts.push(s),
        }
    }
    if parts.is_empty() {
        String::from("/")
    } else {
        let mut out = String::new();
        for p in parts {
            out.push('/');
            out.push_str(p);
        }
        out
    }
}

fn parent_dir(abs: &str) -> String {
    let norm = normalize_abs_path(abs);
    if norm == "/" {
        return String::from("/");
    }
    match norm.rsplit_once('/') {
        Some(("", _)) => String::from("/"),
        Some((p, _)) => String::from(p),
        None => String::from("/"),
    }
}

fn leaf_name(abs: &str) -> &str {
    let trimmed = abs.trim_end_matches('/');
    if trimmed.is_empty() {
        "/"
    } else {
        trimmed.rsplit('/').next().unwrap_or(trimmed)
    }
}

fn join_abs(dir: &str, name: &str) -> String {
    if dir == "/" {
        format!("/{}", name.trim_start_matches('/'))
    } else {
        format!("{}/{}", dir.trim_end_matches('/'), name.trim_start_matches('/'))
    }
}

fn resolve_link_target(link_abs: &str, target: &str) -> String {
    if target.starts_with('/') {
        normalize_abs_path(target)
    } else {
        let parent = parent_dir(link_abs);
        normalize_abs_path(&join_abs(&parent, target))
    }
}

/// Resolves up to 8 symlink hops safely (preventing cycles) across full paths and intermediate
/// directory components.
pub fn resolve_symlink_path(abs_path: &str) -> String {
    let mut cur = normalize_abs_path(abs_path);
    for _ in 0..MAX_SYMLINK_HOPS {
        let step = {
            let mut g = FS_COMPAT.lock();
            let st = g.get_or_insert_with(FsCompatState::new);
            if st.symlinks.is_empty() {
                return cur;
            }
            if let Some(target) = st.symlinks.get(&cur) {
                Some((cur.clone(), target.clone(), String::new()))
            } else {
                let parts: Vec<&str> = cur.split('/').filter(|s| !s.is_empty()).collect();
                let mut prefix = String::new();
                let mut found = None;
                for (i, seg) in parts.iter().enumerate() {
                    prefix.push('/');
                    prefix.push_str(seg);
                    if let Some(target) = st.symlinks.get(&prefix) {
                        let mut rest = String::new();
                        for tail in &parts[i + 1..] {
                            rest.push('/');
                            rest.push_str(tail);
                        }
                        found = Some((prefix.clone(), target.clone(), rest));
                        break;
                    }
                }
                found
            }
        };

        let Some((link_path, target, rest)) = step else {
            break;
        };
        let resolved = resolve_link_target(&link_path, &target);
        let combined = if rest.is_empty() {
            resolved
        } else if resolved == "/" {
            rest
        } else {
            format!("{}{}", resolved, rest)
        };
        cur = normalize_abs_path(&combined);
    }
    cur
}

/// Creates or updates a persistent symbolic link entry (`link_abs -> target`).
pub fn set_symlink(link_abs: &str, target: &str) {
    let key = normalize_abs_path(link_abs);
    let now = pit::ticks();
    let mut g = FS_COMPAT.lock();
    let st = g.get_or_insert_with(FsCompatState::new);
    st.symlinks.insert(key.clone(), String::from(target));
    st.mtimes.insert(key, now);
}

/// Looks up the raw stored target of a symbolic link at `link_abs`.
pub fn get_symlink(link_abs: &str) -> Option<String> {
    let key = normalize_abs_path(link_abs);
    let mut g = FS_COMPAT.lock();
    let st = g.get_or_insert_with(FsCompatState::new);
    st.symlinks.get(&key).cloned()
}

/// Removes a symbolic link at `link_abs`, returning `true` if one existed.
pub fn remove_symlink(link_abs: &str) -> bool {
    let key = normalize_abs_path(link_abs);
    let mut g = FS_COMPAT.lock();
    let st = g.get_or_insert_with(FsCompatState::new);
    let existed = st.symlinks.remove(&key).is_some();
    if existed {
        st.xattrs.remove(&key);
        st.flags.remove(&key);
        st.mtimes.remove(&key);
    }
    existed
}

/// Returns a sorted snapshot of all `(link_abs, target)` symlink entries.
pub fn list_symlinks() -> Vec<(String, String)> {
    let mut g = FS_COMPAT.lock();
    let st = g.get_or_insert_with(FsCompatState::new);
    st.symlinks
        .iter()
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect()
}

fn record_mtime(abs_path: &str) {
    let key = normalize_abs_path(abs_path);
    let now = pit::ticks();
    let mut g = FS_COMPAT.lock();
    let st = g.get_or_insert_with(FsCompatState::new);
    st.mtimes.insert(key, now);
}

fn get_mtime(abs_path: &str) -> u64 {
    let key = normalize_abs_path(abs_path);
    let mut g = FS_COMPAT.lock();
    let st = g.get_or_insert_with(FsCompatState::new);
    st.mtimes.get(&key).copied().unwrap_or(0)
}

fn get_flags(abs_path: &str) -> u32 {
    let key = normalize_abs_path(abs_path);
    let mut g = FS_COMPAT.lock();
    let st = g.get_or_insert_with(FsCompatState::new);
    st.flags.get(&key).copied().unwrap_or(0)
}

fn set_flags_bits(abs_path: &str, set_mask: u32, clear_mask: u32, reset: bool) -> u32 {
    let key = normalize_abs_path(abs_path);
    let mut g = FS_COMPAT.lock();
    let st = g.get_or_insert_with(FsCompatState::new);
    let cur = if reset {
        0
    } else {
        st.flags.get(&key).copied().unwrap_or(0)
    };
    let next = (cur & !clear_mask) | set_mask;
    if next == 0 {
        st.flags.remove(&key);
    } else {
        st.flags.insert(key, next);
    }
    next
}

fn format_flags_str(bits: u32) -> String {
    let mut parts: Vec<&'static str> = Vec::new();
    if (bits & FLAG_HIDDEN) != 0 {
        parts.push("hidden");
    }
    if (bits & FLAG_UCHG) != 0 {
        parts.push("uchg");
    }
    if parts.is_empty() {
        String::from("-")
    } else {
        parts.join(",")
    }
}

fn xattr_list_for(abs_path: &str) -> Vec<(String, Vec<u8>)> {
    let key = normalize_abs_path(abs_path);
    let mut g = FS_COMPAT.lock();
    let st = g.get_or_insert_with(FsCompatState::new);
    match st.xattrs.get(&key) {
        Some(m) => m.iter().map(|(k, v)| (k.clone(), v.clone())).collect(),
        None => Vec::new(),
    }
}

fn xattr_get_for(abs_path: &str, attr: &str) -> Option<Vec<u8>> {
    let key = normalize_abs_path(abs_path);
    let mut g = FS_COMPAT.lock();
    let st = g.get_or_insert_with(FsCompatState::new);
    st.xattrs.get(&key).and_then(|m| m.get(attr).cloned())
}

fn xattr_set_for(abs_path: &str, attr: &str, value: Vec<u8>) {
    let key = normalize_abs_path(abs_path);
    let mut g = FS_COMPAT.lock();
    let st = g.get_or_insert_with(FsCompatState::new);
    st.xattrs
        .entry(key)
        .or_default()
        .insert(String::from(attr), value);
}

fn xattr_remove_for(abs_path: &str, attr: &str) -> bool {
    let key = normalize_abs_path(abs_path);
    let mut g = FS_COMPAT.lock();
    let st = g.get_or_insert_with(FsCompatState::new);
    if let Some(m) = st.xattrs.get_mut(&key) {
        let removed = m.remove(attr).is_some();
        if m.is_empty() {
            st.xattrs.remove(&key);
        }
        removed
    } else {
        false
    }
}

fn xattr_clear_for(abs_path: &str) {
    let key = normalize_abs_path(abs_path);
    let mut g = FS_COMPAT.lock();
    let st = g.get_or_insert_with(FsCompatState::new);
    st.xattrs.remove(&key);
}

fn purge_metadata_exact(abs_path: &str) {
    let key = normalize_abs_path(abs_path);
    let mut g = FS_COMPAT.lock();
    let st = g.get_or_insert_with(FsCompatState::new);
    st.symlinks.remove(&key);
    st.xattrs.remove(&key);
    st.flags.remove(&key);
    st.mtimes.remove(&key);
}

fn purge_metadata_subtree(abs_dir: &str) {
    let key = normalize_abs_path(abs_dir);
    let prefix = if key == "/" {
        String::from("/")
    } else {
        format!("{}/", key)
    };
    let mut g = FS_COMPAT.lock();
    let st = g.get_or_insert_with(FsCompatState::new);
    st.symlinks
        .retain(|k, _| k != &key && !k.starts_with(&prefix));
    st.xattrs
        .retain(|k, _| k != &key && !k.starts_with(&prefix));
    st.flags
        .retain(|k, _| k != &key && !k.starts_with(&prefix));
    st.mtimes
        .retain(|k, _| k != &key && !k.starts_with(&prefix));
}

fn copy_metadata(src_abs: &str, dst_abs: &str) {
    let sk = normalize_abs_path(src_abs);
    let dk = normalize_abs_path(dst_abs);
    let mut g = FS_COMPAT.lock();
    let st = g.get_or_insert_with(FsCompatState::new);
    if let Some(attrs) = st.xattrs.get(&sk).cloned() {
        st.xattrs.insert(dk.clone(), attrs);
    }
    if let Some(&fl) = st.flags.get(&sk) {
        st.flags.insert(dk.clone(), fl);
    }
    st.mtimes.insert(dk, pit::ticks());
}

fn move_metadata_exact(src_abs: &str, dst_abs: &str) {
    let sk = normalize_abs_path(src_abs);
    let dk = normalize_abs_path(dst_abs);
    let mut g = FS_COMPAT.lock();
    let st = g.get_or_insert_with(FsCompatState::new);
    if let Some(tgt) = st.symlinks.remove(&sk) {
        st.symlinks.insert(dk.clone(), tgt);
    }
    if let Some(attrs) = st.xattrs.remove(&sk) {
        st.xattrs.insert(dk.clone(), attrs);
    }
    if let Some(fl) = st.flags.remove(&sk) {
        st.flags.insert(dk.clone(), fl);
    }
    st.mtimes.remove(&sk);
    st.mtimes.insert(dk, pit::ticks());
}

fn move_metadata_subtree(src_dir: &str, dst_dir: &str) {
    let sk = normalize_abs_path(src_dir);
    let dk = normalize_abs_path(dst_dir);
    let sprefix = format!("{}/", sk);
    let mut g = FS_COMPAT.lock();
    let st = g.get_or_insert_with(FsCompatState::new);

    let sym_moves: Vec<(String, String)> = st
        .symlinks
        .iter()
        .filter(|(k, _)| *k == &sk || k.starts_with(&sprefix))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    for (k, v) in sym_moves {
        st.symlinks.remove(&k);
        let nk = if k == sk {
            dk.clone()
        } else {
            format!("{}/{}", dk, &k[sprefix.len()..])
        };
        st.symlinks.insert(nk, v);
    }

    let xa_moves: Vec<(String, BTreeMap<String, Vec<u8>>)> = st
        .xattrs
        .iter()
        .filter(|(k, _)| *k == &sk || k.starts_with(&sprefix))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    for (k, v) in xa_moves {
        st.xattrs.remove(&k);
        let nk = if k == sk {
            dk.clone()
        } else {
            format!("{}/{}", dk, &k[sprefix.len()..])
        };
        st.xattrs.insert(nk, v);
    }

    let fl_moves: Vec<(String, u32)> = st
        .flags
        .iter()
        .filter(|(k, _)| *k == &sk || k.starts_with(&sprefix))
        .map(|(k, &v)| (k.clone(), v))
        .collect();
    for (k, v) in fl_moves {
        st.flags.remove(&k);
        let nk = if k == sk {
            dk.clone()
        } else {
            format!("{}/{}", dk, &k[sprefix.len()..])
        };
        st.flags.insert(nk, v);
    }
}

// ============================================================================
// Unified VFS Introspection (RAMFS + /disk + /usb + /ext4 + /proc + /sys + /dev)
// ============================================================================

#[derive(Clone, Copy, PartialEq, Eq)]
enum EntryKind {
    Dir,
    File,
    Symlink,
    CharDev,
}

#[derive(Clone)]
struct VfsEntry {
    name: String,
    abs_path: String,
    kind: EntryKind,
    size: u64,
    mode: u16,
    uid: u32,
    gid: u32,
    link_target: Option<String>,
    dev_maj_min: Option<(u32, u32)>,
    flags: u32,
    mtime: u64,
}

impl VfsEntry {
    fn type_char(&self) -> char {
        match self.kind {
            EntryKind::Dir => 'd',
            EntryKind::File => '-',
            EntryKind::Symlink => 'l',
            EntryKind::CharDev => 'c',
        }
    }

    fn mode_with_type_bits(&self) -> u32 {
        let ft: u32 = match self.kind {
            EntryKind::Dir => 0o040000,
            EntryKind::File => 0o100000,
            EntryKind::Symlink => 0o120000,
            EntryKind::CharDev => 0o020000,
        };
        ft | ((self.mode & 0o7777) as u32)
    }

    fn classify_suffix(&self) -> &'static str {
        match self.kind {
            EntryKind::Dir => "/",
            EntryKind::Symlink => "@",
            EntryKind::CharDev => "",
            EntryKind::File => {
                if (self.mode & 0o111) != 0 {
                    "*"
                } else {
                    ""
                }
            }
        }
    }

    fn gnu_type_name(&self) -> &'static str {
        match self.kind {
            EntryKind::Dir => "directory",
            EntryKind::Symlink => "symbolic link",
            EntryKind::CharDev => "character special file",
            EntryKind::File => {
                if self.size == 0 {
                    "regular empty file"
                } else {
                    "regular file"
                }
            }
        }
    }

    fn bsd_type_name(&self) -> &'static str {
        match self.kind {
            EntryKind::Dir => "Directory",
            EntryKind::Symlink => "Symbolic Link",
            EntryKind::CharDev => "Character Device",
            EntryKind::File => "Regular File",
        }
    }
}

fn fs_err(msg: impl Into<String>) -> CompatResult {
    CompatResult {
        lines: vec![(msg.into(), color::DOT_RED)],
        exit_code: 1,
        action: ShellAction::None,
    }
}

fn fs_err_code(msg: impl Into<String>, code: i32) -> CompatResult {
    CompatResult {
        lines: vec![(msg.into(), color::DOT_RED)],
        exit_code: code,
        action: ShellAction::None,
    }
}

fn ext4_lookup_entry(rel: &str) -> Option<(bool, u64)> {
    if !fs::is_ext4_mounted() {
        return None;
    }
    let clean = rel.trim_matches('/');
    if clean.is_empty() {
        return Some((true, 0));
    }
    if fs::ext4_list_dir(clean).is_ok() {
        return Some((true, 0));
    }
    let (parent_rel, leaf) = match clean.rsplit_once('/') {
        Some((p, l)) => (p, l),
        None => ("", clean),
    };
    let entries = fs::ext4_list_dir(parent_rel).ok()?;
    for e in entries {
        if e.name == leaf {
            return Some((e.is_dir, e.size as u64));
        }
    }
    None
}

fn stat_entry(abs_path: &str, follow_links: bool) -> Option<VfsEntry> {
    let norm = normalize_abs_path(abs_path);
    if !follow_links {
        if let Some(target) = get_symlink(&norm) {
            let perms = auth::get_perms(&norm);
            return Some(VfsEntry {
                name: String::from(leaf_name(&norm)),
                abs_path: norm.clone(),
                kind: EntryKind::Symlink,
                size: target.len() as u64,
                mode: 0o777,
                uid: perms.uid,
                gid: perms.gid,
                link_target: Some(target),
                dev_maj_min: None,
                flags: get_flags(&norm),
                mtime: get_mtime(&norm),
            });
        }
    }

    let p = if follow_links {
        resolve_symlink_path(&norm)
    } else {
        norm
    };
    let leaf = String::from(leaf_name(&p));
    let fl = get_flags(&p);
    let mt = get_mtime(&p);

    if let Some(dev) = procfs::dev_descriptor(&p) {
        return Some(VfsEntry {
            name: leaf,
            abs_path: p,
            kind: EntryKind::CharDev,
            size: 0,
            mode: 0o666,
            uid: 0,
            gid: 0,
            link_target: None,
            dev_maj_min: Some((dev.major, dev.minor)),
            flags: fl,
            mtime: mt,
        });
    }

    if procfs::is_virtual_dir(&p) {
        return Some(VfsEntry {
            name: leaf,
            abs_path: p,
            kind: EntryKind::Dir,
            size: 0,
            mode: 0o555,
            uid: 0,
            gid: 0,
            link_target: None,
            dev_maj_min: None,
            flags: fl,
            mtime: mt,
        });
    }

    if procfs::is_virtual_path(&p) {
        let bytes = procfs::read_virtual(&p)?;
        return Some(VfsEntry {
            name: leaf,
            abs_path: p,
            kind: EntryKind::File,
            size: bytes.len() as u64,
            mode: 0o444,
            uid: 0,
            gid: 0,
            link_target: None,
            dev_maj_min: None,
            flags: fl,
            mtime: mt,
        });
    }

    if p == "/" {
        let perms = auth::get_perms("/");
        return Some(VfsEntry {
            name: String::from("/"),
            abs_path: p,
            kind: EntryKind::Dir,
            size: 0,
            mode: perms.mode,
            uid: perms.uid,
            gid: perms.gid,
            link_target: None,
            dev_maj_min: None,
            flags: fl,
            mtime: mt,
        });
    }

    if p == "/ext4" || p.starts_with("/ext4/") {
        if !fs::is_ext4_mounted() {
            return None;
        }
        let rel = p.strip_prefix("/ext4").unwrap_or("").trim_start_matches('/');
        let (is_d, sz) = ext4_lookup_entry(rel)?;
        let perms = auth::get_perms(&p);
        return Some(VfsEntry {
            name: leaf,
            abs_path: p,
            kind: if is_d { EntryKind::Dir } else { EntryKind::File },
            size: sz,
            mode: if is_d { perms.mode | 0o111 } else { perms.mode },
            uid: perms.uid,
            gid: perms.gid,
            link_target: None,
            dev_maj_min: None,
            flags: fl,
            mtime: mt,
        });
    }

    if p == "/disk" {
        if !fs::is_disk_mounted() {
            return None;
        }
        let perms = auth::get_perms(&p);
        return Some(VfsEntry {
            name: leaf,
            abs_path: p,
            kind: EntryKind::Dir,
            size: 0,
            mode: perms.mode,
            uid: perms.uid,
            gid: perms.gid,
            link_target: None,
            dev_maj_min: None,
            flags: fl,
            mtime: mt,
        });
    }

    if p == "/usb" {
        if !fs::is_usb_mounted() {
            return None;
        }
        let perms = auth::get_perms(&p);
        return Some(VfsEntry {
            name: leaf,
            abs_path: p,
            kind: EntryKind::Dir,
            size: 0,
            mode: perms.mode,
            uid: perms.uid,
            gid: perms.gid,
            link_target: None,
            dev_maj_min: None,
            flags: fl,
            mtime: mt,
        });
    }

    let fs_p = p.trim_start_matches('/');

    if fs::is_dir(fs_p) {
        let perms = auth::get_perms(&p);
        return Some(VfsEntry {
            name: leaf,
            abs_path: p,
            kind: EntryKind::Dir,
            size: 0,
            mode: perms.mode,
            uid: perms.uid,
            gid: perms.gid,
            link_target: None,
            dev_maj_min: None,
            flags: fl,
            mtime: mt,
        });
    }

    // Check implicit FAT32 /disk or /usb intermediate directory if any file sits underneath it.
    if fs_p.starts_with("disk/") {
        let pref = format!("{}/", fs_p);
        if fs::list_disk().iter().any(|e| e.name.starts_with(&pref)) {
            let perms = auth::get_perms(&p);
            return Some(VfsEntry {
                name: leaf,
                abs_path: p,
                kind: EntryKind::Dir,
                size: 0,
                mode: 0o755,
                uid: perms.uid,
                gid: perms.gid,
                link_target: None,
                dev_maj_min: None,
                flags: fl,
                mtime: mt,
            });
        }
    } else if fs_p.starts_with("usb/") {
        let pref = format!("{}/", fs_p);
        if fs::list_usb().iter().any(|e| e.name.starts_with(&pref)) {
            let perms = auth::get_perms(&p);
            return Some(VfsEntry {
                name: leaf,
                abs_path: p,
                kind: EntryKind::Dir,
                size: 0,
                mode: 0o755,
                uid: perms.uid,
                gid: perms.gid,
                link_target: None,
                dev_maj_min: None,
                flags: fl,
                mtime: mt,
            });
        }
    }

    if let Some(sz) = fs::file_size(fs_p) {
        let perms = auth::get_perms(&p);
        return Some(VfsEntry {
            name: leaf,
            abs_path: p,
            kind: EntryKind::File,
            size: sz as u64,
            mode: perms.mode,
            uid: perms.uid,
            gid: perms.gid,
            link_target: None,
            dev_maj_min: None,
            flags: fl,
            mtime: mt,
        });
    }

    None
}

fn list_dir_entries(abs_dir: &str) -> Option<Vec<VfsEntry>> {
    let resolved = resolve_symlink_path(abs_dir);
    let mut map: BTreeMap<String, VfsEntry> = BTreeMap::new();

    if procfs::is_virtual_dir(&resolved) {
        let names = procfs::list_dir(&resolved)?;
        for name in names {
            let clean = name.trim_end_matches('/');
            if clean.is_empty() || clean == "." || clean == ".." {
                continue;
            }
            let child_abs = join_abs(&resolved, clean);
            if let Some(ent) = stat_entry(&child_abs, false) {
                map.insert(String::from(clean), ent);
            }
        }
    } else if resolved == "/ext4" || resolved.starts_with("/ext4/") {
        if !fs::is_ext4_mounted() {
            return None;
        }
        let rel = resolved
            .strip_prefix("/ext4")
            .unwrap_or("")
            .trim_start_matches('/');
        let entries = fs::ext4_list_dir(rel).ok()?;
        for e in entries {
            if e.name.is_empty() || e.name == "." || e.name == ".." {
                continue;
            }
            let child_abs = join_abs(&resolved, &e.name);
            let perms = auth::get_perms(&child_abs);
            let mode = if e.is_dir {
                perms.mode | 0o111
            } else {
                perms.mode
            };
            map.insert(
                e.name.clone(),
                VfsEntry {
                    name: e.name,
                    abs_path: child_abs.clone(),
                    kind: if e.is_dir {
                        EntryKind::Dir
                    } else {
                        EntryKind::File
                    },
                    size: e.size as u64,
                    mode,
                    uid: perms.uid,
                    gid: perms.gid,
                    link_target: None,
                    dev_maj_min: None,
                    flags: get_flags(&child_abs),
                    mtime: get_mtime(&child_abs),
                },
            );
        }
    } else if resolved == "/disk" || resolved.starts_with("/disk/") {
        if !fs::is_disk_mounted() {
            return None;
        }
        let fs_dir = resolved.trim_start_matches('/');
        if resolved != "/disk" && stat_entry(&resolved, true).map(|e| e.kind) != Some(EntryKind::Dir)
        {
            return None;
        }
        let prefix = format!("{}/", fs_dir);
        for d in fs::list_dirs() {
            if let Some(rest) = d.strip_prefix(&prefix) {
                if let Some(first) = rest.split('/').next() {
                    if !first.is_empty() && !map.contains_key(first) {
                        let child_abs = join_abs(&resolved, first);
                        let perms = auth::get_perms(&child_abs);
                        map.insert(
                            String::from(first),
                            VfsEntry {
                                name: String::from(first),
                                abs_path: child_abs.clone(),
                                kind: EntryKind::Dir,
                                size: 0,
                                mode: 0o755,
                                uid: perms.uid,
                                gid: perms.gid,
                                link_target: None,
                                dev_maj_min: None,
                                flags: get_flags(&child_abs),
                                mtime: get_mtime(&child_abs),
                            },
                        );
                    }
                }
            }
        }
        for f in fs::list_disk() {
            if let Some(rest) = f.name.strip_prefix(&prefix) {
                if let Some((dir_name, _)) = rest.split_once('/') {
                    if !dir_name.is_empty() && !map.contains_key(dir_name) {
                        let child_abs = join_abs(&resolved, dir_name);
                        let perms = auth::get_perms(&child_abs);
                        map.insert(
                            String::from(dir_name),
                            VfsEntry {
                                name: String::from(dir_name),
                                abs_path: child_abs.clone(),
                                kind: EntryKind::Dir,
                                size: 0,
                                mode: 0o755,
                                uid: perms.uid,
                                gid: perms.gid,
                                link_target: None,
                                dev_maj_min: None,
                                flags: get_flags(&child_abs),
                                mtime: get_mtime(&child_abs),
                            },
                        );
                    }
                } else if !rest.is_empty() {
                    let child_abs = join_abs(&resolved, rest);
                    let perms = auth::get_perms(&child_abs);
                    map.insert(
                        String::from(rest),
                        VfsEntry {
                            name: String::from(rest),
                            abs_path: child_abs.clone(),
                            kind: EntryKind::File,
                            size: f.size as u64,
                            mode: perms.mode,
                            uid: perms.uid,
                            gid: perms.gid,
                            link_target: None,
                            dev_maj_min: None,
                            flags: get_flags(&child_abs),
                            mtime: get_mtime(&child_abs),
                        },
                    );
                }
            }
        }
    } else if resolved == "/usb" || resolved.starts_with("/usb/") {
        if !fs::is_usb_mounted() {
            return None;
        }
        let fs_dir = resolved.trim_start_matches('/');
        if resolved != "/usb" && stat_entry(&resolved, true).map(|e| e.kind) != Some(EntryKind::Dir)
        {
            return None;
        }
        let prefix = format!("{}/", fs_dir);
        for d in fs::list_dirs() {
            if let Some(rest) = d.strip_prefix(&prefix) {
                if let Some(first) = rest.split('/').next() {
                    if !first.is_empty() && !map.contains_key(first) {
                        let child_abs = join_abs(&resolved, first);
                        let perms = auth::get_perms(&child_abs);
                        map.insert(
                            String::from(first),
                            VfsEntry {
                                name: String::from(first),
                                abs_path: child_abs.clone(),
                                kind: EntryKind::Dir,
                                size: 0,
                                mode: 0o755,
                                uid: perms.uid,
                                gid: perms.gid,
                                link_target: None,
                                dev_maj_min: None,
                                flags: get_flags(&child_abs),
                                mtime: get_mtime(&child_abs),
                            },
                        );
                    }
                }
            }
        }
        for f in fs::list_usb() {
            if let Some(rest) = f.name.strip_prefix(&prefix) {
                if let Some((dir_name, _)) = rest.split_once('/') {
                    if !dir_name.is_empty() && !map.contains_key(dir_name) {
                        let child_abs = join_abs(&resolved, dir_name);
                        let perms = auth::get_perms(&child_abs);
                        map.insert(
                            String::from(dir_name),
                            VfsEntry {
                                name: String::from(dir_name),
                                abs_path: child_abs.clone(),
                                kind: EntryKind::Dir,
                                size: 0,
                                mode: 0o755,
                                uid: perms.uid,
                                gid: perms.gid,
                                link_target: None,
                                dev_maj_min: None,
                                flags: get_flags(&child_abs),
                                mtime: get_mtime(&child_abs),
                            },
                        );
                    }
                } else if !rest.is_empty() {
                    let child_abs = join_abs(&resolved, rest);
                    let perms = auth::get_perms(&child_abs);
                    map.insert(
                        String::from(rest),
                        VfsEntry {
                            name: String::from(rest),
                            abs_path: child_abs.clone(),
                            kind: EntryKind::File,
                            size: f.size as u64,
                            mode: perms.mode,
                            uid: perms.uid,
                            gid: perms.gid,
                            link_target: None,
                            dev_maj_min: None,
                            flags: get_flags(&child_abs),
                            mtime: get_mtime(&child_abs),
                        },
                    );
                }
            }
        }
    } else {
        // RAMFS root `/` or subdirectory
        let fs_dir = resolved.trim_start_matches('/');
        if !fs_dir.is_empty() && !fs::is_dir(fs_dir) {
            return None;
        }
        let prefix = if fs_dir.is_empty() {
            String::new()
        } else {
            format!("{}/", fs_dir)
        };

        if fs_dir.is_empty() {
            for v in ["proc", "sys", "dev"] {
                let child_abs = format!("/{}", v);
                if let Some(ent) = stat_entry(&child_abs, false) {
                    map.insert(String::from(v), ent);
                }
            }
            if fs::is_disk_mounted() {
                if let Some(ent) = stat_entry("/disk", false) {
                    map.insert(String::from("disk"), ent);
                }
            }
            if fs::is_usb_mounted() {
                if let Some(ent) = stat_entry("/usb", false) {
                    map.insert(String::from("usb"), ent);
                }
            }
            if fs::is_ext4_mounted() {
                if let Some(ent) = stat_entry("/ext4", false) {
                    map.insert(String::from("ext4"), ent);
                }
            }
        }

        for d in fs::list_dirs() {
            if fs_dir.is_empty()
                && (d == "disk"
                    || d.starts_with("disk/")
                    || d == "usb"
                    || d.starts_with("usb/"))
            {
                continue;
            }
            if let Some(rest) = d.strip_prefix(&prefix) {
                if let Some(first) = rest.split('/').next() {
                    if !first.is_empty() && !map.contains_key(first) {
                        let child_abs = join_abs(&resolved, first);
                        let perms = auth::get_perms(&child_abs);
                        map.insert(
                            String::from(first),
                            VfsEntry {
                                name: String::from(first),
                                abs_path: child_abs.clone(),
                                kind: EntryKind::Dir,
                                size: 0,
                                mode: perms.mode,
                                uid: perms.uid,
                                gid: perms.gid,
                                link_target: None,
                                dev_maj_min: None,
                                flags: get_flags(&child_abs),
                                mtime: get_mtime(&child_abs),
                            },
                        );
                    }
                }
            }
        }

        for f in fs::list() {
            if let Some(rest) = f.name.strip_prefix(&prefix) {
                if let Some((dir_name, _)) = rest.split_once('/') {
                    if !dir_name.is_empty() && !map.contains_key(dir_name) {
                        let child_abs = join_abs(&resolved, dir_name);
                        let perms = auth::get_perms(&child_abs);
                        map.insert(
                            String::from(dir_name),
                            VfsEntry {
                                name: String::from(dir_name),
                                abs_path: child_abs.clone(),
                                kind: EntryKind::Dir,
                                size: 0,
                                mode: perms.mode,
                                uid: perms.uid,
                                gid: perms.gid,
                                link_target: None,
                                dev_maj_min: None,
                                flags: get_flags(&child_abs),
                                mtime: get_mtime(&child_abs),
                            },
                        );
                    }
                } else if !rest.is_empty() {
                    let child_abs = join_abs(&resolved, rest);
                    let perms = auth::get_perms(&child_abs);
                    map.insert(
                        String::from(rest),
                        VfsEntry {
                            name: String::from(rest),
                            abs_path: child_abs.clone(),
                            kind: EntryKind::File,
                            size: f.size as u64,
                            mode: perms.mode,
                            uid: perms.uid,
                            gid: perms.gid,
                            link_target: None,
                            dev_maj_min: None,
                            flags: get_flags(&child_abs),
                            mtime: get_mtime(&child_abs),
                        },
                    );
                }
            }
        }
    }

    // Overlay symbolic links whose parent directory matches `resolved`
    for (link_abs, target) in list_symlinks() {
        if parent_dir(&link_abs) == resolved && link_abs != resolved {
            let name = String::from(leaf_name(&link_abs));
            let perms = auth::get_perms(&link_abs);
            map.insert(
                name.clone(),
                VfsEntry {
                    name,
                    abs_path: link_abs.clone(),
                    kind: EntryKind::Symlink,
                    size: target.len() as u64,
                    mode: 0o777,
                    uid: perms.uid,
                    gid: perms.gid,
                    link_target: Some(target),
                    dev_maj_min: None,
                    flags: get_flags(&link_abs),
                    mtime: get_mtime(&link_abs),
                },
            );
        }
    }

    Some(map.into_values().collect())
}

fn user_name_for_uid(uid: u32, users: &[auth::UserSummary]) -> String {
    if let Some(u) = users.iter().find(|u| u.uid == uid) {
        u.username.clone()
    } else if uid == 0 {
        String::from("root")
    } else {
        format!("{}", uid)
    }
}

fn group_name_for_gid(gid: u32, users: &[auth::UserSummary]) -> String {
    if gid == 0 {
        String::from("wheel")
    } else if let Some(u) = users.iter().find(|u| u.gid == gid) {
        u.username.clone()
    } else {
        format!("{}", gid)
    }
}

fn resolve_uid_spec(spec: &str, users: &[auth::UserSummary]) -> Option<u32> {
    if let Ok(id) = spec.parse::<u32>() {
        return Some(id);
    }
    users.iter().find(|u| u.username == spec).map(|u| u.uid)
}

fn resolve_gid_spec(spec: &str, users: &[auth::UserSummary]) -> Option<u32> {
    if let Ok(id) = spec.parse::<u32>() {
        return Some(id);
    }
    if spec == "root" || spec == "wheel" || spec == "admin" {
        return Some(0);
    }
    if spec == "staff" || spec == "users" {
        return Some(1000);
    }
    users.iter().find(|u| u.username == spec).map(|u| u.gid)
}

fn entry_color(entry: &VfsEntry, use_color: bool) -> Color {
    if !use_color {
        return color::TEXT_PRIMARY;
    }
    match entry.kind {
        EntryKind::Dir => color::TERM_CYAN,
        EntryKind::Symlink => color::TERM_AMBER,
        EntryKind::CharDev => color::DOT_YELLOW,
        EntryKind::File => {
            if (entry.mode & 0o111) != 0 {
                color::TERM_GREEN
            } else {
                color::TEXT_PRIMARY
            }
        }
    }
}

// ============================================================================
// Top-Level Command Dispatcher
// ============================================================================

pub fn dispatch(
    prog: &str,
    args: &[String],
    _stdin: Option<&str>,
    ctx: &mut ShellContext<'_>,
) -> Option<CompatResult> {
    match prog {
        "ls" => Some(cmd_ls(args, ctx, false, false)),
        "ll" => Some(cmd_ls(args, ctx, true, true)),
        "la" => Some(cmd_ls(args, ctx, false, true)),
        "dir" => Some(cmd_ls(args, ctx, false, false)),
        "find" => Some(cmd_find(args, ctx)),
        "du" => Some(cmd_du(args, ctx)),
        "df" => Some(cmd_df(args, ctx)),
        "stat" => Some(cmd_stat(args, ctx)),
        "file" => Some(cmd_file(args, ctx)),
        "basename" => Some(cmd_basename(args)),
        "dirname" => Some(cmd_dirname(args)),
        "realpath" => Some(cmd_realpath(args, ctx)),
        "readlink" => Some(cmd_readlink(args, ctx)),
        "ln" => Some(cmd_ln(args, ctx)),
        "mktemp" => Some(cmd_mktemp(args, ctx)),
        "tree" => Some(cmd_tree(args, ctx)),
        "cp" => Some(cmd_cp(args, ctx)),
        "mv" => Some(cmd_mv(args, ctx)),
        "rm" => Some(cmd_rm(args, ctx)),
        "mkdir" => Some(cmd_mkdir(args, ctx)),
        "rmdir" => Some(cmd_rmdir(args, ctx)),
        "touch" => Some(cmd_touch(args, ctx)),
        "chmod" => Some(cmd_chmod(args, ctx)),
        "chown" => Some(cmd_chown(args, ctx)),
        "mount" => Some(cmd_mount(args)),
        "umount" => Some(cmd_umount(args, ctx)),
        "sync" => Some(cmd_sync()),
        "xattr" => Some(cmd_xattr(args, ctx)),
        "chflags" => Some(cmd_chflags(args, ctx)),
        "ditto" => Some(cmd_ditto(args, ctx)),
        _ => None,
    }
}

// ============================================================================
// 1. `ls` / `ll` / `la` / `dir`
// ============================================================================

#[derive(Clone, Copy)]
struct LsOpts {
    long: bool,
    all: bool,
    almost_all: bool,
    human: bool,
    recursive: bool,
    one_per_line: bool,
    reverse: bool,
    sort_size: bool,
    sort_time: bool,
    dir_only: bool,
    classify: bool,
    show_flags: bool,
    use_color: bool,
}

fn cmd_ls(args: &[String], ctx: &ShellContext<'_>, default_long: bool, default_all: bool) -> CompatResult {
    let mut opts = LsOpts {
        long: default_long,
        all: default_long && default_all,
        almost_all: !default_long && default_all,
        human: false,
        recursive: false,
        one_per_line: false,
        reverse: false,
        sort_size: false,
        sort_time: false,
        dir_only: false,
        classify: false,
        show_flags: false,
        use_color: true,
    };

    let mut targets: Vec<&str> = Vec::new();
    let mut end_opts = false;
    for a in args {
        if !end_opts && a == "--" {
            end_opts = true;
            continue;
        }
        if !end_opts && a.starts_with("--") {
            match a.as_str() {
                "--all" => opts.all = true,
                "--almost-all" => opts.almost_all = true,
                "--human-readable" => opts.human = true,
                "--recursive" => opts.recursive = true,
                "--reverse" => opts.reverse = true,
                "--directory" => opts.dir_only = true,
                "--classify" => opts.classify = true,
                "--color" | "--color=auto" | "--color=always" => opts.use_color = true,
                "--color=never" => opts.use_color = false,
                _ => {
                    return fs_err(format!("ls: unrecognized option '{}'", a));
                }
            }
        } else if !end_opts && a.starts_with('-') && a.len() > 1 {
            for ch in a.chars().skip(1) {
                match ch {
                    'l' => opts.long = true,
                    'a' => opts.all = true,
                    'A' => opts.almost_all = true,
                    'h' => opts.human = true,
                    'R' => opts.recursive = true,
                    '1' => opts.one_per_line = true,
                    'r' => opts.reverse = true,
                    'S' => {
                        opts.sort_size = true;
                        opts.sort_time = false;
                    }
                    't' => {
                        opts.sort_time = true;
                        opts.sort_size = false;
                    }
                    'd' => opts.dir_only = true,
                    'F' => opts.classify = true,
                    'G' => opts.use_color = true,
                    'O' => opts.show_flags = true,
                    'C' | 'k' | 'n' | 'p' => {
                        if ch == 'p' {
                            opts.classify = true;
                        }
                    }
                    other => {
                        return fs_err(format!("ls: invalid option -- '{}'", other));
                    }
                }
            }
        } else {
            targets.push(a.as_str());
        }
    }

    let users = auth::list_users();
    let mut out: ShellOut = Vec::new();
    let mut exit_code = 0i32;

    if targets.is_empty() {
        let cur = ctx.cwd.clone();
        if opts.dir_only {
            if let Some(mut ent) = stat_entry(&cur, false) {
                ent.name = String::from(".");
                out.push(format_ls_entry(&ent, opts, &users));
            }
        } else {
            ls_list_directory(&cur, &cur, opts, &users, false, 0, &mut out);
        }
        return CompatResult {
            lines: out,
            exit_code,
            action: ShellAction::None,
        };
    }

    let multi = targets.len() > 1;
    let mut file_entries: Vec<VfsEntry> = Vec::new();
    let mut dir_targets: Vec<(String, String)> = Vec::new();

    for raw in targets {
        let abs = ctx.resolve_path(raw);
        let lstat = stat_entry(&abs, false);
        let Some(mut ent) = lstat else {
            out.push((
                format!("ls: cannot access '{}': No such file or directory", raw),
                color::DOT_RED,
            ));
            exit_code = 1;
            continue;
        };

        if opts.dir_only {
            ent.name = String::from(raw);
            file_entries.push(ent);
            continue;
        }

        if ent.kind == EntryKind::Dir {
            dir_targets.push((String::from(raw), abs));
        } else if ent.kind == EntryKind::Symlink && !opts.long {
            if stat_entry(&abs, true).map(|t| t.kind) == Some(EntryKind::Dir) {
                dir_targets.push((String::from(raw), abs));
            } else {
                ent.name = String::from(raw);
                file_entries.push(ent);
            }
        } else {
            ent.name = String::from(raw);
            file_entries.push(ent);
        }
    }

    sort_ls_entries(&mut file_entries, opts);
    for fe in &file_entries {
        out.push(format_ls_entry(fe, opts, &users));
    }

    for (idx, (display, abs)) in dir_targets.iter().enumerate() {
        if !file_entries.is_empty() || idx > 0 {
            out.push((String::new(), color::TEXT_PRIMARY));
        }
        ls_list_directory(
            display,
            abs,
            opts,
            &users,
            multi || opts.recursive,
            0,
            &mut out,
        );
    }

    CompatResult {
        lines: out,
        exit_code,
        action: ShellAction::None,
    }
}

fn sort_ls_entries(entries: &mut Vec<VfsEntry>, opts: LsOpts) {
    if opts.sort_size {
        entries.sort_by(|a, b| b.size.cmp(&a.size).then_with(|| a.name.cmp(&b.name)));
    } else if opts.sort_time {
        entries.sort_by(|a, b| b.mtime.cmp(&a.mtime).then_with(|| a.name.cmp(&b.name)));
    } else {
        entries.sort_by(|a, b| a.name.cmp(&b.name));
    }
    if opts.reverse {
        entries.reverse();
    }
}

fn format_ls_entry(ent: &VfsEntry, opts: LsOpts, users: &[auth::UserSummary]) -> (String, Color) {
    let col = entry_color(ent, opts.use_color);
    let suffix = if opts.classify {
        ent.classify_suffix()
    } else {
        ""
    };
    if opts.long {
        let mode_str = auth::format_mode(ent.mode);
        let uname = user_name_for_uid(ent.uid, users);
        let gname = group_name_for_gid(ent.gid, users);
        let nlink: u32 = if ent.kind == EntryKind::Dir { 2 } else { 1 };
        let size_str = if let Some((maj, min)) = ent.dev_maj_min {
            format!("{:>3}, {:>3}", maj, min)
        } else if opts.human {
            format!("{:>7}", format_human_size(ent.size))
        } else {
            format!("{:>8}", ent.size)
        };
        let flags_col = if opts.show_flags {
            format!(" {:<8}", format_flags_str(ent.flags))
        } else {
            String::new()
        };
        let display_name = if let Some(ref tgt) = ent.link_target {
            format!("{}{} -> {}", ent.name, suffix, tgt)
        } else {
            format!("{}{}", ent.name, suffix)
        };
        let line = format!(
            "{}{} {:>2} {:<8} {:<8}{} {} {}",
            ent.type_char(),
            mode_str,
            nlink,
            uname,
            gname,
            flags_col,
            size_str,
            display_name
        );
        (line, col)
    } else if opts.one_per_line {
        (format!("{}{}", ent.name, suffix), col)
    } else {
        (format!("{}{}", ent.name, suffix), col)
    }
}

fn ls_list_directory(
    display_label: &str,
    abs_dir: &str,
    opts: LsOpts,
    users: &[auth::UserSummary],
    show_header: bool,
    depth: usize,
    out: &mut ShellOut,
) {
    if depth > MAX_WALK_DEPTH {
        return;
    }
    let Some(raw_entries) = list_dir_entries(abs_dir) else {
        out.push((
            format!("ls: cannot open directory '{}': No such file or directory", display_label),
            color::DOT_RED,
        ));
        return;
    };

    if show_header {
        out.push((format!("{}:", display_label), color::TERM_CYAN));
    }

    let mut visible: Vec<VfsEntry> = Vec::new();
    if opts.all {
        let dot_perms = auth::get_perms(abs_dir);
        visible.push(VfsEntry {
            name: String::from("."),
            abs_path: String::from(abs_dir),
            kind: EntryKind::Dir,
            size: 0,
            mode: dot_perms.mode,
            uid: dot_perms.uid,
            gid: dot_perms.gid,
            link_target: None,
            dev_maj_min: None,
            flags: 0,
            mtime: get_mtime(abs_dir),
        });
        let pdir = parent_dir(abs_dir);
        let p_perms = auth::get_perms(&pdir);
        visible.push(VfsEntry {
            name: String::from(".."),
            abs_path: pdir.clone(),
            kind: EntryKind::Dir,
            size: 0,
            mode: p_perms.mode,
            uid: p_perms.uid,
            gid: p_perms.gid,
            link_target: None,
            dev_maj_min: None,
            flags: 0,
            mtime: get_mtime(&pdir),
        });
    }

    for ent in raw_entries {
        let is_hidden = ent.name.starts_with('.') || (ent.flags & FLAG_HIDDEN) != 0;
        if is_hidden && !opts.all && !opts.almost_all {
            continue;
        }
        visible.push(ent);
    }

    sort_ls_entries(&mut visible, opts);

    if opts.long {
        let total_blocks: u64 = visible.iter().map(|e| (e.size + 511) / 512).sum();
        out.push((format!("total {}", total_blocks), color::TEXT_MUTED));
    }

    let mut subdirs: Vec<(String, String)> = Vec::new();
    for ent in &visible {
        out.push(format_ls_entry(ent, opts, users));
        if opts.recursive
            && ent.kind == EntryKind::Dir
            && ent.name != "."
            && ent.name != ".."
        {
            let child_display = if display_label == "/" {
                format!("/{}", ent.name)
            } else {
                format!("{}/{}", display_label.trim_end_matches('/'), ent.name)
            };
            subdirs.push((child_display, ent.abs_path.clone()));
        }
    }

    for (child_disp, child_abs) in subdirs {
        out.push((String::new(), color::TEXT_PRIMARY));
        ls_list_directory(&child_disp, &child_abs, opts, users, true, depth + 1, out);
    }
}

// ============================================================================
// 2. `find`
// ============================================================================

#[derive(Clone, Copy)]
enum SizeCmp {
    Greater,
    Less,
    Equal,
}

#[derive(Clone)]
enum FindPred {
    Name(String),
    IName(String),
    Path(String),
    IPath(String),
    Type(Vec<EntryKind>),
    Size { cmp: SizeCmp, value: u64, unit: u64 },
    Empty,
}

#[derive(Clone)]
struct FindTerm {
    negated: bool,
    pred: FindPred,
}

fn parse_find_size(spec: &str) -> Option<(SizeCmp, u64, u64)> {
    let (cmp, rest) = if let Some(s) = spec.strip_prefix('+') {
        (SizeCmp::Greater, s)
    } else if let Some(s) = spec.strip_prefix('-') {
        (SizeCmp::Less, s)
    } else {
        (SizeCmp::Equal, spec)
    };
    if rest.is_empty() {
        return None;
    }
    let last = rest.as_bytes()[rest.len() - 1];
    let (num_str, unit) = match last {
        b'c' => (&rest[..rest.len() - 1], 1u64),
        b'b' => (&rest[..rest.len() - 1], 512u64),
        b'k' | b'K' => (&rest[..rest.len() - 1], 1024u64),
        b'M' | b'm' => (&rest[..rest.len() - 1], 1024u64 * 1024u64),
        b'G' | b'g' => (&rest[..rest.len() - 1], 1024u64 * 1024u64 * 1024u64),
        b'0'..=b'9' => (rest, 512u64),
        _ => return None,
    };
    let val = num_str.parse::<u64>().ok()?;
    Some((cmp, val, unit))
}

fn eval_find_term(term: &FindTerm, ent: &VfsEntry, display_path: &str) -> bool {
    let raw = match &term.pred {
        FindPred::Name(pat) => glob_match(pat, &ent.name),
        FindPred::IName(pat) => {
            let lp = pat.to_ascii_lowercase();
            let ln = ent.name.to_ascii_lowercase();
            glob_match(&lp, &ln)
        }
        FindPred::Path(pat) => glob_match(pat, display_path) || glob_match(pat, &ent.abs_path),
        FindPred::IPath(pat) => {
            let lp = pat.to_ascii_lowercase();
            glob_match(&lp, &display_path.to_ascii_lowercase())
                || glob_match(&lp, &ent.abs_path.to_ascii_lowercase())
        }
        FindPred::Type(kinds) => kinds.contains(&ent.kind),
        FindPred::Size { cmp, value, unit } => {
            let measured = if *unit == 1 {
                ent.size
            } else if ent.size == 0 {
                0
            } else {
                (ent.size + *unit - 1) / *unit
            };
            match cmp {
                SizeCmp::Greater => measured > *value,
                SizeCmp::Less => measured < *value,
                SizeCmp::Equal => measured == *value,
            }
        }
        FindPred::Empty => match ent.kind {
            EntryKind::File => ent.size == 0,
            EntryKind::Dir => list_dir_entries(&ent.abs_path)
                .map(|v| v.is_empty())
                .unwrap_or(false),
            _ => false,
        },
    };
    if term.negated {
        !raw
    } else {
        raw
    }
}

fn eval_find_expr(clauses: &[Vec<FindTerm>], ent: &VfsEntry, display_path: &str) -> bool {
    if clauses.is_empty() || (clauses.len() == 1 && clauses[0].is_empty()) {
        return true;
    }
    for and_terms in clauses {
        if and_terms
            .iter()
            .all(|t| eval_find_term(t, ent, display_path))
        {
            return true;
        }
    }
    false
}

fn cmd_find(args: &[String], ctx: &ShellContext<'_>) -> CompatResult {
    let mut start_paths: Vec<String> = Vec::new();
    let mut idx = 0usize;
    while idx < args.len() {
        let a = args[idx].as_str();
        if a.starts_with('-') || a == "!" || a == "(" {
            break;
        }
        start_paths.push(String::from(a));
        idx += 1;
    }
    if start_paths.is_empty() {
        start_paths.push(String::from("."));
    }

    let mut maxdepth: Option<usize> = None;
    let mut mindepth: usize = 0;
    let mut do_delete = false;
    let mut explicit_print = false;
    let mut clauses: Vec<Vec<FindTerm>> = vec![Vec::new()];
    let mut next_neg = false;

    while idx < args.len() {
        let tok = args[idx].as_str();
        match tok {
            "-maxdepth" => {
                idx += 1;
                let Some(v) = args.get(idx).and_then(|s| s.parse::<usize>().ok()) else {
                    return fs_err("find: -maxdepth requires a non-negative integer");
                };
                maxdepth = Some(v);
            }
            "-mindepth" => {
                idx += 1;
                let Some(v) = args.get(idx).and_then(|s| s.parse::<usize>().ok()) else {
                    return fs_err("find: -mindepth requires a non-negative integer");
                };
                mindepth = v;
            }
            "-not" | "!" => {
                next_neg = !next_neg;
            }
            "-a" | "-and" => {}
            "-o" | "-or" => {
                clauses.push(Vec::new());
            }
            "-name" => {
                idx += 1;
                let Some(pat) = args.get(idx) else {
                    return fs_err("find: missing argument to `-name'");
                };
                clauses.last_mut().unwrap().push(FindTerm {
                    negated: next_neg,
                    pred: FindPred::Name(pat.clone()),
                });
                next_neg = false;
            }
            "-iname" => {
                idx += 1;
                let Some(pat) = args.get(idx) else {
                    return fs_err("find: missing argument to `-iname'");
                };
                clauses.last_mut().unwrap().push(FindTerm {
                    negated: next_neg,
                    pred: FindPred::IName(pat.clone()),
                });
                next_neg = false;
            }
            "-path" | "-wholename" => {
                idx += 1;
                let Some(pat) = args.get(idx) else {
                    return fs_err("find: missing argument to `-path'");
                };
                clauses.last_mut().unwrap().push(FindTerm {
                    negated: next_neg,
                    pred: FindPred::Path(pat.clone()),
                });
                next_neg = false;
            }
            "-ipath" | "-iwholename" => {
                idx += 1;
                let Some(pat) = args.get(idx) else {
                    return fs_err("find: missing argument to `-ipath'");
                };
                clauses.last_mut().unwrap().push(FindTerm {
                    negated: next_neg,
                    pred: FindPred::IPath(pat.clone()),
                });
                next_neg = false;
            }
            "-type" => {
                idx += 1;
                let Some(ts) = args.get(idx) else {
                    return fs_err("find: missing argument to `-type'");
                };
                let mut kinds = Vec::new();
                for part in ts.split(',') {
                    match part {
                        "f" => kinds.push(EntryKind::File),
                        "d" => kinds.push(EntryKind::Dir),
                        "l" => kinds.push(EntryKind::Symlink),
                        "c" => kinds.push(EntryKind::CharDev),
                        other => {
                            return fs_err(format!("find: unknown argument to -type: {}", other));
                        }
                    }
                }
                clauses.last_mut().unwrap().push(FindTerm {
                    negated: next_neg,
                    pred: FindPred::Type(kinds),
                });
                next_neg = false;
            }
            "-size" => {
                idx += 1;
                let Some(ss) = args.get(idx) else {
                    return fs_err("find: missing argument to `-size'");
                };
                let Some((cmp, value, unit)) = parse_find_size(ss) else {
                    return fs_err(format!("find: invalid -size argument '{}'", ss));
                };
                clauses.last_mut().unwrap().push(FindTerm {
                    negated: next_neg,
                    pred: FindPred::Size { cmp, value, unit },
                });
                next_neg = false;
            }
            "-empty" => {
                clauses.last_mut().unwrap().push(FindTerm {
                    negated: next_neg,
                    pred: FindPred::Empty,
                });
                next_neg = false;
            }
            "-delete" => {
                do_delete = true;
            }
            "-print" => {
                explicit_print = true;
            }
            "(" | ")" => {}
            other => {
                return fs_err(format!("find: unknown predicate `{}'", other));
            }
        }
        idx += 1;
    }

    let should_print = explicit_print || !do_delete;
    let mut out: ShellOut = Vec::new();
    let mut exit_code = 0i32;
    let mut to_delete: Vec<(usize, VfsEntry)> = Vec::new();

    for sp in &start_paths {
        let abs = ctx.resolve_path(sp);
        let Some(root_ent) = stat_entry(&abs, false) else {
            out.push((
                format!("find: '{}': No such file or directory", sp),
                color::DOT_RED,
            ));
            exit_code = 1;
            continue;
        };
        let base_disp = if sp.len() > 1 {
            sp.trim_end_matches('/')
        } else {
            sp.as_str()
        };
        find_walk(
            &root_ent,
            base_disp,
            0,
            mindepth,
            maxdepth,
            &clauses,
            should_print,
            do_delete,
            &mut out,
            &mut to_delete,
        );
    }

    if do_delete {
        to_delete.sort_by(|a, b| b.0.cmp(&a.0));
        for (_, ent) in to_delete {
            if ent.abs_path == "/" {
                continue;
            }
            if let Err(e) = delete_single_entry(&ent) {
                out.push((format!("find: cannot delete '{}': {}", ent.abs_path, e), color::DOT_RED));
                exit_code = 1;
            }
        }
    }

    CompatResult {
        lines: out,
        exit_code,
        action: ShellAction::None,
    }
}

#[allow(clippy::too_many_arguments)]
fn find_walk(
    ent: &VfsEntry,
    display_path: &str,
    depth: usize,
    mindepth: usize,
    maxdepth: Option<usize>,
    clauses: &[Vec<FindTerm>],
    should_print: bool,
    do_delete: bool,
    out: &mut ShellOut,
    to_delete: &mut Vec<(usize, VfsEntry)>,
) {
    if depth > MAX_WALK_DEPTH {
        return;
    }
    if depth >= mindepth && eval_find_expr(clauses, ent, display_path) {
        if should_print {
            out.push((String::from(display_path), entry_color(ent, true)));
        }
        if do_delete {
            to_delete.push((depth, ent.clone()));
        }
    }

    if let Some(md) = maxdepth {
        if depth >= md {
            return;
        }
    }

    if ent.kind == EntryKind::Dir {
        if let Some(children) = list_dir_entries(&ent.abs_path) {
            for ch in children {
                let child_disp = if display_path == "/" {
                    format!("/{}", ch.name)
                } else {
                    format!("{}/{}", display_path, ch.name)
                };
                find_walk(
                    &ch,
                    &child_disp,
                    depth + 1,
                    mindepth,
                    maxdepth,
                    clauses,
                    should_print,
                    do_delete,
                    out,
                    to_delete,
                );
            }
        }
    }
}

fn delete_single_entry(ent: &VfsEntry) -> Result<(), &'static str> {
    if (ent.flags & FLAG_UCHG) != 0 {
        return Err("Operation not permitted (uchg)");
    }
    match ent.kind {
        EntryKind::Symlink => {
            remove_symlink(&ent.abs_path);
            Ok(())
        }
        EntryKind::Dir => {
            let fs_p = ent.abs_path.trim_start_matches('/');
            fs::rmdir(fs_p)?;
            purge_metadata_exact(&ent.abs_path);
            Ok(())
        }
        EntryKind::File => {
            let fs_p = ent.abs_path.trim_start_matches('/');
            fs::remove(fs_p)?;
            purge_metadata_exact(&ent.abs_path);
            Ok(())
        }
        EntryKind::CharDev => Err("Cannot delete device node"),
    }
}

// ============================================================================
// 3. `du`
// ============================================================================

#[derive(Clone, Copy)]
enum DuUnit {
    Bytes,
    KiB,
    MiB,
    Human,
}

fn format_du_size(bytes: u64, unit: DuUnit) -> String {
    match unit {
        DuUnit::Human => format_human_size(bytes),
        DuUnit::Bytes => format!("{}", bytes),
        DuUnit::KiB => {
            let k = if bytes == 0 { 0 } else { (bytes + 1023) / 1024 };
            format!("{}", k)
        }
        DuUnit::MiB => {
            let m = if bytes == 0 {
                0
            } else {
                (bytes + (1024 * 1024 - 1)) / (1024 * 1024)
            };
            format!("{}", m)
        }
    }
}

fn cmd_du(args: &[String], ctx: &ShellContext<'_>) -> CompatResult {
    let mut unit = DuUnit::KiB;
    let mut summarize = false;
    let mut all_files = false;
    let mut grand_total = false;
    let mut max_depth: Option<usize> = None;
    let mut targets: Vec<&str> = Vec::new();

    let mut i = 0usize;
    while i < args.len() {
        let a = args[i].as_str();
        if let Some(d_str) = a.strip_prefix("--max-depth=") {
            match d_str.parse::<usize>() {
                Ok(v) => max_depth = Some(v),
                Err(_) => return fs_err(format!("du: invalid maximum depth '{}'", d_str)),
            }
        } else if a == "-d" {
            i += 1;
            let Some(v) = args.get(i).and_then(|s| s.parse::<usize>().ok()) else {
                return fs_err("du: option '-d' requires a numeric depth");
            };
            max_depth = Some(v);
        } else if let Some(d_str) = a.strip_prefix("-d") {
            match d_str.parse::<usize>() {
                Ok(v) => max_depth = Some(v),
                Err(_) => return fs_err(format!("du: invalid maximum depth '{}'", d_str)),
            }
        } else if a.starts_with('-') && a.len() > 1 {
            for ch in a.chars().skip(1) {
                match ch {
                    'h' => unit = DuUnit::Human,
                    'b' => unit = DuUnit::Bytes,
                    'k' => unit = DuUnit::KiB,
                    'm' => unit = DuUnit::MiB,
                    's' => summarize = true,
                    'a' => all_files = true,
                    'c' => grand_total = true,
                    _ => return fs_err(format!("du: invalid option -- '{}'", ch)),
                }
            }
        } else {
            targets.push(a);
        }
        i += 1;
    }

    if summarize {
        max_depth = Some(0);
    }
    if targets.is_empty() {
        targets.push(".");
    }

    let mut out: ShellOut = Vec::new();
    let mut exit_code = 0i32;
    let mut grand_bytes = 0u64;

    for t in targets {
        let abs = ctx.resolve_path(t);
        let Some(ent) = stat_entry(&abs, false) else {
            out.push((
                format!("du: cannot access '{}': No such file or directory", t),
                color::DOT_RED,
            ));
            exit_code = 1;
            continue;
        };
        let disp = if t.len() > 1 { t.trim_end_matches('/') } else { t };
        let total = du_walk(&ent, disp, 0, max_depth, all_files, unit, &mut out);
        grand_bytes = grand_bytes.saturating_add(total);
    }

    if grand_total {
        out.push((
            format!("{}\ttotal", format_du_size(grand_bytes, unit)),
            color::TERM_GREEN,
        ));
    }

    CompatResult {
        lines: out,
        exit_code,
        action: ShellAction::None,
    }
}

fn du_walk(
    ent: &VfsEntry,
    display_path: &str,
    depth: usize,
    max_depth: Option<usize>,
    all_files: bool,
    unit: DuUnit,
    out: &mut ShellOut,
) -> u64 {
    if depth > MAX_WALK_DEPTH {
        return 0;
    }
    if ent.kind != EntryKind::Dir {
        let sz = ent.size;
        if depth == 0 || (all_files && max_depth.map_or(true, |md| depth <= md)) {
            out.push((
                format!("{}\t{}", format_du_size(sz, unit), display_path),
                color::TEXT_PRIMARY,
            ));
        }
        return sz;
    }

    let mut sum = 0u64;
    if let Some(children) = list_dir_entries(&ent.abs_path) {
        for ch in children {
            // Avoid double counting mounted/virtual trees when traversing root `/`
            if ent.abs_path == "/" && matches!(ch.name.as_str(), "proc" | "sys" | "dev") {
                continue;
            }
            let child_disp = if display_path == "/" {
                format!("/{}", ch.name)
            } else {
                format!("{}/{}", display_path, ch.name)
            };
            sum = sum.saturating_add(du_walk(
                &ch,
                &child_disp,
                depth + 1,
                max_depth,
                all_files,
                unit,
                out,
            ));
        }
    }

    if max_depth.map_or(true, |md| depth <= md) {
        out.push((
            format!("{}\t{}", format_du_size(sum, unit), display_path),
            color::TERM_CYAN,
        ));
    }
    sum
}

// ============================================================================
// 4. `df`
// ============================================================================

struct DfRow {
    fs_name: String,
    fs_type: &'static str,
    total_bytes: u64,
    used_bytes: u64,
    avail_bytes: u64,
    inodes_total: u64,
    inodes_used: u64,
    mount_point: &'static str,
    col: Color,
}

fn format_df_val(bytes: u64, human: bool, unit_div: u64) -> String {
    if human {
        format_human_size(bytes)
    } else {
        format!("{}", bytes / unit_div)
    }
}

fn cmd_df(args: &[String], ctx: &ShellContext<'_>) -> CompatResult {
    let mut human = false;
    let mut show_type = false;
    let mut inode_mode = false;
    let mut unit_div = 1024u64;
    let mut paths: Vec<String> = Vec::new();

    for a in args {
        if a.starts_with('-') && a.len() > 1 {
            for ch in a.chars().skip(1) {
                match ch {
                    'h' => human = true,
                    'k' => {
                        human = false;
                        unit_div = 1024;
                    }
                    'm' => {
                        human = false;
                        unit_div = 1024 * 1024;
                    }
                    'T' => show_type = true,
                    'i' => inode_mode = true,
                    'P' | 'a' => {}
                    _ => return fs_err(format!("df: invalid option -- '{}'", ch)),
                }
            }
        } else {
            paths.push(ctx.resolve_path(a));
        }
    }

    let ram_st = fs::stats();
    let ram_cap = if ctx.summary.usable_ram_bytes > 0 {
        (ctx.summary.usable_ram_bytes / 2).max(ram_st.total_bytes as u64)
    } else {
        64 * 1024 * 1024
    };
    let ram_used = ram_st.total_bytes as u64;
    let ram_avail = ram_cap.saturating_sub(ram_used);

    let mut rows: Vec<DfRow> = Vec::new();
    rows.push(DfRow {
        fs_name: String::from("ramfs"),
        fs_type: "ramfs",
        total_bytes: ram_cap,
        used_bytes: ram_used,
        avail_bytes: ram_avail,
        inodes_total: 65536,
        inodes_used: (ram_st.file_count + fs::list_dirs().len()) as u64,
        mount_point: "/",
        col: color::TEXT_PRIMARY,
    });

    if fs::is_disk_mounted() {
        let disk_files = fs::list_disk();
        let used: u64 = disk_files.iter().map(|f| f.size as u64).sum();
        let (fs_name, total) = if let Some(d) = block::active_disk() {
            (
                format!("/dev/{}", d.bus.name()),
                d.sectors.saturating_mul(d.lba_bytes as u64),
            )
        } else {
            (String::from("/dev/sda1"), used.max(32 * 1024 * 1024))
        };
        rows.push(DfRow {
            fs_name,
            fs_type: "fat32",
            total_bytes: total,
            used_bytes: used,
            avail_bytes: total.saturating_sub(used),
            inodes_total: 65536,
            inodes_used: disk_files.len() as u64,
            mount_point: "/disk",
            col: color::TERM_GREEN,
        });
    }

    if fs::is_usb_mounted() {
        let usb_files = fs::list_usb();
        let used: u64 = usb_files.iter().map(|f| f.size as u64).sum();
        let total = xhci::usb_storage_info()
            .map(|u| u.sectors.saturating_mul(u.lba_bytes as u64))
            .unwrap_or_else(|| used.max(16 * 1024 * 1024));
        rows.push(DfRow {
            fs_name: String::from("/dev/sdb1"),
            fs_type: "usb-fat32",
            total_bytes: total,
            used_bytes: used,
            avail_bytes: total.saturating_sub(used),
            inodes_total: 32768,
            inodes_used: usb_files.len() as u64,
            mount_point: "/usb",
            col: color::TERM_CYAN,
        });
    }

    if let Some(info) = fs::ext4_info() {
        let bsz = info.block_size as u64;
        let total = (info.blocks_count as u64).saturating_mul(bsz);
        let avail = (info.free_blocks as u64).saturating_mul(bsz);
        let used = total.saturating_sub(avail);
        rows.push(DfRow {
            fs_name: format!("/dev/{}", info.bus.name()),
            fs_type: "ext4",
            total_bytes: total,
            used_bytes: used,
            avail_bytes: avail,
            inodes_total: info.inodes_count as u64,
            inodes_used: info.inodes_count.saturating_sub(info.free_inodes) as u64,
            mount_point: "/ext4",
            col: color::TERM_GREEN,
        });
    }

    rows.push(DfRow {
        fs_name: String::from("procfs"),
        fs_type: "proc",
        total_bytes: 0,
        used_bytes: 0,
        avail_bytes: 0,
        inodes_total: 0,
        inodes_used: procfs::list_dir("/proc").map(|v| v.len() as u64).unwrap_or(0),
        mount_point: "/proc",
        col: color::TEXT_MUTED,
    });
    rows.push(DfRow {
        fs_name: String::from("sysfs"),
        fs_type: "sysfs",
        total_bytes: 0,
        used_bytes: 0,
        avail_bytes: 0,
        inodes_total: 0,
        inodes_used: procfs::list_dir("/sys").map(|v| v.len() as u64).unwrap_or(0),
        mount_point: "/sys",
        col: color::TEXT_MUTED,
    });
    rows.push(DfRow {
        fs_name: String::from("devfs"),
        fs_type: "devtmpfs",
        total_bytes: 0,
        used_bytes: 0,
        avail_bytes: 0,
        inodes_total: 0,
        inodes_used: procfs::DEV_NODES.len() as u64,
        mount_point: "/dev",
        col: color::TEXT_MUTED,
    });

    let selected_mounts: Option<BTreeSet<&'static str>> = if paths.is_empty() {
        None
    } else {
        let mut set = BTreeSet::new();
        for p in &paths {
            let m = if p == "/disk" || p.starts_with("/disk/") {
                "/disk"
            } else if p == "/usb" || p.starts_with("/usb/") {
                "/usb"
            } else if p == "/ext4" || p.starts_with("/ext4/") {
                "/ext4"
            } else if p == "/proc" || p.starts_with("/proc/") {
                "/proc"
            } else if p == "/sys" || p.starts_with("/sys/") {
                "/sys"
            } else if p == "/dev" || p.starts_with("/dev/") {
                "/dev"
            } else {
                "/"
            };
            set.insert(m);
        }
        Some(set)
    };

    let mut out: ShellOut = Vec::new();
    let header = match (show_type, inode_mode) {
        (true, true) => {
            "Filesystem       Type       Inodes    IUsed    IFree IUse% Mounted on"
        }
        (false, true) => "Filesystem        Inodes    IUsed    IFree IUse% Mounted on",
        (true, false) if human => {
            "Filesystem       Type       Size    Used   Avail Use% Mounted on"
        }
        (true, false) => "Filesystem       Type    1K-blks    Used   Avail Use% Mounted on",
        (false, false) if human => "Filesystem        Size    Used   Avail Use% Mounted on",
        (false, false) if unit_div == 1024 * 1024 => {
            "Filesystem     1M-blks    Used   Avail Use% Mounted on"
        }
        (false, false) => "Filesystem     1K-blks    Used   Avail Use% Mounted on",
    };
    out.push((String::from(header), color::TERM_CYAN));

    for r in rows {
        if let Some(ref set) = selected_mounts {
            if !set.contains(r.mount_point) {
                continue;
            }
        }
        let line = if inode_mode {
            let ifree = r.inodes_total.saturating_sub(r.inodes_used);
            let pct = if r.inodes_total == 0 {
                0
            } else {
                r.inodes_used.saturating_mul(100) / r.inodes_total
            };
            if show_type {
                format!(
                    "{:<16} {:<9} {:>7} {:>8} {:>8} {:>4}% {}",
                    r.fs_name, r.fs_type, r.inodes_total, r.inodes_used, ifree, pct, r.mount_point
                )
            } else {
                format!(
                    "{:<16} {:>7} {:>8} {:>8} {:>4}% {}",
                    r.fs_name, r.inodes_total, r.inodes_used, ifree, pct, r.mount_point
                )
            }
        } else {
            let sz_s = format_df_val(r.total_bytes, human, unit_div);
            let us_s = format_df_val(r.used_bytes, human, unit_div);
            let av_s = format_df_val(r.avail_bytes, human, unit_div);
            let pct = if r.total_bytes == 0 {
                0
            } else {
                r.used_bytes.saturating_mul(100) / r.total_bytes
            };
            if show_type {
                format!(
                    "{:<16} {:<9} {:>7} {:>7} {:>7} {:>3}% {}",
                    r.fs_name, r.fs_type, sz_s, us_s, av_s, pct, r.mount_point
                )
            } else {
                format!(
                    "{:<16} {:>7} {:>7} {:>7} {:>3}% {}",
                    r.fs_name, sz_s, us_s, av_s, pct, r.mount_point
                )
            }
        };
        out.push((line, r.col));
    }

    CompatResult::ok(out)
}

// ============================================================================
// 5. `stat` (GNU `-c` + macOS/BSD `-f` + default multi-line)
// ============================================================================

enum StatFmtMode<'a> {
    Default,
    Gnu(&'a str),
    Bsd(&'a str),
}

fn format_gnu_stat(fmt: &str, raw_name: &str, ent: &VfsEntry, users: &[auth::UserSummary]) -> String {
    let mut out = String::new();
    let chars: Vec<char> = fmt.chars().collect();
    let mut i = 0usize;
    while i < chars.len() {
        if chars[i] == '%' && i + 1 < chars.len() {
            i += 1;
            match chars[i] {
                'n' => out.push_str(raw_name),
                'N' => {
                    if let Some(ref tgt) = ent.link_target {
                        out.push_str(&format!("'{}' -> '{}'", raw_name, tgt));
                    } else {
                        out.push_str(&format!("'{}'", raw_name));
                    }
                }
                's' => out.push_str(&format!("{}", ent.size)),
                'b' => out.push_str(&format!("{}", (ent.size + 511) / 512)),
                'B' => out.push_str("512"),
                'a' => out.push_str(&format!("{:o}", ent.mode & 0o7777)),
                'A' => out.push_str(&format!("{}{}", ent.type_char(), auth::format_mode(ent.mode))),
                'u' => out.push_str(&format!("{}", ent.uid)),
                'U' => out.push_str(&user_name_for_uid(ent.uid, users)),
                'g' => out.push_str(&format!("{}", ent.gid)),
                'G' => out.push_str(&group_name_for_gid(ent.gid, users)),
                'F' => out.push_str(ent.gnu_type_name()),
                'f' => out.push_str(&format!("{:x}", ent.mode_with_type_bits())),
                '%' => out.push('%'),
                other => {
                    out.push('%');
                    out.push(other);
                }
            }
        } else if chars[i] == '\\' && i + 1 < chars.len() {
            i += 1;
            match chars[i] {
                'n' => out.push('\n'),
                't' => out.push('\t'),
                '\\' => out.push('\\'),
                other => {
                    out.push('\\');
                    out.push(other);
                }
            }
        } else {
            out.push(chars[i]);
        }
        i += 1;
    }
    out
}

fn format_bsd_stat(fmt: &str, raw_name: &str, ent: &VfsEntry, users: &[auth::UserSummary]) -> String {
    let mut out = String::new();
    let bytes = fmt.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 1 < bytes.len() {
            let rest = &fmt[i + 1..];
            if rest.starts_with("Lp") {
                out.push_str(&format!("{:o}", ent.mode & 0o7777));
                i += 3;
                continue;
            } else if rest.starts_with("Op") {
                out.push_str(&format!("{:04o}", ent.mode & 0o7777));
                i += 3;
                continue;
            } else if rest.starts_with("Sp") {
                out.push_str(&format!("{}{}", ent.type_char(), auth::format_mode(ent.mode)));
                i += 3;
                continue;
            } else if rest.starts_with("HT") {
                out.push_str(ent.bsd_type_name());
                i += 3;
                continue;
            } else if rest.starts_with("Su") {
                out.push_str(&user_name_for_uid(ent.uid, users));
                i += 3;
                continue;
            } else if rest.starts_with("Sg") {
                out.push_str(&group_name_for_gid(ent.gid, users));
                i += 3;
                continue;
            } else if rest.starts_with("Sf") {
                out.push_str(&format_flags_str(ent.flags));
                i += 3;
                continue;
            }
            let ch = bytes[i + 1] as char;
            match ch {
                'N' => out.push_str(raw_name),
                'Y' => {
                    if let Some(ref tgt) = ent.link_target {
                        out.push_str(tgt);
                    }
                }
                'z' => out.push_str(&format!("{}", ent.size)),
                'b' => out.push_str(&format!("{}", (ent.size + 511) / 512)),
                'p' => out.push_str(&format!("{:o}", ent.mode_with_type_bits())),
                'u' => out.push_str(&format!("{}", ent.uid)),
                'g' => out.push_str(&format!("{}", ent.gid)),
                'T' => out.push_str(ent.classify_suffix()),
                '%' => out.push('%'),
                other => {
                    out.push('%');
                    out.push(other);
                }
            }
            i += 2;
        } else {
            out.push(bytes[i] as char);
            i += 1;
        }
    }
    out
}

fn cmd_stat(args: &[String], ctx: &ShellContext<'_>) -> CompatResult {
    let mut follow = false;
    let mut fmt_mode = StatFmtMode::Default;
    let mut targets: Vec<&str> = Vec::new();

    let mut i = 0usize;
    while i < args.len() {
        let a = args[i].as_str();
        if a == "-L" || a == "--dereference" {
            follow = true;
        } else if a == "-c" {
            i += 1;
            let Some(f) = args.get(i) else {
                return fs_err("stat: option '-c' requires a format string");
            };
            fmt_mode = StatFmtMode::Gnu(f.as_str());
        } else if let Some(f) = a.strip_prefix("--format=") {
            fmt_mode = StatFmtMode::Gnu(f);
        } else if a == "-f" {
            i += 1;
            let Some(f) = args.get(i) else {
                return fs_err("stat: option '-f' requires a format string");
            };
            fmt_mode = StatFmtMode::Bsd(f.as_str());
        } else if a.starts_with("-c") && a.len() > 2 {
            fmt_mode = StatFmtMode::Gnu(&a[2..]);
        } else if a.starts_with("-f") && a.len() > 2 {
            fmt_mode = StatFmtMode::Bsd(&a[2..]);
        } else {
            targets.push(a);
        }
        i += 1;
    }

    if targets.is_empty() {
        return fs_err("stat: missing operand");
    }

    let users = auth::list_users();
    let mut out: ShellOut = Vec::new();
    let mut exit_code = 0i32;

    for raw in targets {
        let abs = ctx.resolve_path(raw);
        let Some(ent) = stat_entry(&abs, follow) else {
            out.push((
                format!("stat: cannot stat '{}': No such file or directory", raw),
                color::DOT_RED,
            ));
            exit_code = 1;
            continue;
        };

        match fmt_mode {
            StatFmtMode::Gnu(fmt) => {
                let text = format_gnu_stat(fmt, raw, &ent, &users);
                for l in text.split('\n') {
                    out.push((String::from(l), color::TEXT_PRIMARY));
                }
            }
            StatFmtMode::Bsd(fmt) => {
                let text = format_bsd_stat(fmt, raw, &ent, &users);
                for l in text.split('\n') {
                    out.push((String::from(l), color::TEXT_PRIMARY));
                }
            }
            StatFmtMode::Default => {
                let file_line = if let Some(ref tgt) = ent.link_target {
                    format!("  File: {} -> {}", ent.abs_path, tgt)
                } else {
                    format!("  File: {}", ent.abs_path)
                };
                let blocks = (ent.size + 511) / 512;
                let uname = user_name_for_uid(ent.uid, &users);
                let gname = group_name_for_gid(ent.gid, &users);
                out.push((file_line, color::TERM_CYAN));
                out.push((
                    format!(
                        "  Size: {:<15} Blocks: {:<10} IO Block: 4096   {}",
                        ent.size,
                        blocks,
                        ent.gnu_type_name()
                    ),
                    color::TEXT_PRIMARY,
                ));
                out.push((
                    format!(
                        "Access: ({:04o}/{}{})  Uid: ({:>5}/{:<8})   Gid: ({:>5}/{:<8})",
                        ent.mode & 0o7777,
                        ent.type_char(),
                        auth::format_mode(ent.mode),
                        ent.uid,
                        uname,
                        ent.gid,
                        gname
                    ),
                    color::TEXT_PRIMARY,
                ));
                if ent.flags != 0 {
                    out.push((
                        format!(" Flags: {}", format_flags_str(ent.flags)),
                        color::TERM_AMBER,
                    ));
                }
                let xattrs = xattr_list_for(&ent.abs_path);
                if !xattrs.is_empty() {
                    out.push((
                        format!("Xattrs: {} attribute(s)", xattrs.len()),
                        color::TERM_AMBER,
                    ));
                }
            }
        }
    }

    CompatResult {
        lines: out,
        exit_code,
        action: ShellAction::None,
    }
}

// ============================================================================
// 6. `file` (Magic-Byte & Content File Type Detector)
// ============================================================================

fn detect_file_type(abs_path: &str, bytes: &[u8]) -> (String, &'static str) {
    if bytes.is_empty() {
        return (String::from("empty"), "inode/x-empty");
    }

    // ELF binary
    if bytes.len() >= 20 && &bytes[0..4] == b"\x7fELF" {
        let bits = match bytes[4] {
            1 => "32-bit",
            2 => "64-bit",
            _ => "unknown-bit",
        };
        let endian = match bytes[5] {
            1 => "LSB",
            2 => "MSB",
            _ => "unknown-endian",
        };
        let (e_type, e_machine) = if bytes[5] == 2 {
            (
                u16::from_be_bytes([bytes[16], bytes[17]]),
                u16::from_be_bytes([bytes[18], bytes[19]]),
            )
        } else {
            (
                u16::from_le_bytes([bytes[16], bytes[17]]),
                u16::from_le_bytes([bytes[18], bytes[19]]),
            )
        };
        let (kind_str, mime) = match e_type {
            1 => ("relocatable", "application/x-object"),
            2 => ("executable", "application/x-executable"),
            3 => ("shared object", "application/x-sharedlib"),
            4 => ("core file", "application/x-coredump"),
            _ => ("binary", "application/x-executable"),
        };
        let arch_str = match e_machine {
            0x03 => "Intel 80386",
            0x28 => "ARM",
            0x3E => "x86-64",
            0xB7 => "ARM aarch64",
            0xF3 => "UCB RISC-V",
            _ => "unknown arch",
        };
        return (
            format!("ELF {} {} {}, {}", bits, endian, kind_str, arch_str),
            mime,
        );
    }

    // PNG image with IHDR WxH
    if bytes.len() >= 8 && &bytes[0..8] == b"\x89PNG\r\n\x1a\n" {
        if bytes.len() >= 24 && &bytes[12..16] == b"IHDR" {
            let w = u32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]);
            let h = u32::from_be_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]);
            return (
                format!("PNG image data, {} x {}, 8-bit/color", w, h),
                "image/png",
            );
        }
        return (String::from("PNG image data"), "image/png");
    }

    // JPEG
    if bytes.len() >= 3 && bytes[0] == 0xFF && bytes[1] == 0xD8 && bytes[2] == 0xFF {
        return (String::from("JPEG image data"), "image/jpeg");
    }

    // GIF
    if bytes.len() >= 6 && (&bytes[0..6] == b"GIF87a" || &bytes[0..6] == b"GIF89a") {
        let ver = core::str::from_utf8(&bytes[3..6]).unwrap_or("89a");
        if bytes.len() >= 10 {
            let w = u16::from_le_bytes([bytes[6], bytes[7]]);
            let h = u16::from_le_bytes([bytes[8], bytes[9]]);
            return (
                format!("GIF image data, version {}, {} x {}", ver, w, h),
                "image/gif",
            );
        }
        return (format!("GIF image data, version {}", ver), "image/gif");
    }

    // RIFF -> WebP or WAV
    if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" {
        if &bytes[8..12] == b"WEBP" {
            return (
                String::from("RIFF (little-endian) data, Web/P image"),
                "image/webp",
            );
        }
        if &bytes[8..12] == b"WAVE" {
            return (
                String::from("RIFF (little-endian) data, WAVE audio"),
                "audio/wav",
            );
        }
    }

    // BMP
    if bytes.len() >= 26 && &bytes[0..2] == b"BM" {
        let w = i32::from_le_bytes([bytes[18], bytes[19], bytes[20], bytes[21]]).unsigned_abs();
        let h = i32::from_le_bytes([bytes[22], bytes[23], bytes[24], bytes[25]]).unsigned_abs();
        return (
            format!("PC bitmap, Windows 3.x format, {} x {}", w, h),
            "image/bmp",
        );
    }

    // PDF
    if bytes.starts_with(b"%PDF-") {
        return (String::from("PDF document"), "application/pdf");
    }

    // MP4 / ISO BMFF
    if bytes.len() >= 12 && &bytes[4..8] == b"ftyp" {
        return (String::from("ISO Media, MP4 Base Media"), "video/mp4");
    }

    // MP3 / ID3
    if bytes.starts_with(b"ID3")
        || (bytes.len() >= 2 && bytes[0] == 0xFF && matches!(bytes[1] & 0xFE, 0xFA | 0xF2 | 0xE2))
    {
        return (
            String::from("Audio file with ID3 / MPEG ADTS, layer III"),
            "audio/mpeg",
        );
    }

    // ZIP
    if bytes.len() >= 4
        && (&bytes[0..4] == b"PK\x03\x04" || &bytes[0..4] == b"PK\x05\x06")
    {
        return (String::from("Zip archive data"), "application/zip");
    }

    // GZIP
    if bytes.len() >= 2 && bytes[0] == 0x1F && bytes[1] == 0x8B {
        return (String::from("gzip compressed data"), "application/gzip");
    }

    // TAR (POSIX ustar)
    if bytes.len() >= 263 && &bytes[257..262] == b"ustar" {
        return (String::from("POSIX tar archive"), "application/x-tar");
    }

    // SQLite3
    if bytes.starts_with(b"SQLite format 3\0") {
        return (
            String::from("SQLite 3.x database"),
            "application/vnd.sqlite3",
        );
    }

    // WebAssembly
    if bytes.len() >= 4 && &bytes[0..4] == b"\x00asm" {
        return (
            String::from("WebAssembly (wasm) binary module"),
            "application/wasm",
        );
    }

    // WMOS Application Bundle (.wapp)
    if bytes.starts_with(b"WAPP") || abs_path.ends_with(".wapp") {
        return (
            String::from("WMOS Application Bundle (.wapp)"),
            "application/x-wmos-app",
        );
    }

    // PE / MZ executable
    if bytes.len() >= 2 && &bytes[0..2] == b"MZ" {
        return (
            String::from("PE/MS-DOS executable"),
            "application/vnd.microsoft.portable-executable",
        );
    }

    // Text-based inspection
    if let Ok(text) = core::str::from_utf8(bytes) {
        let non_text = bytes
            .iter()
            .filter(|&&b| b < 0x09 || (b > 0x0D && b < 0x20 && b != 0x1B))
            .count();
        if non_text == 0 {
            let trimmed = text.trim();
            if let Some(first_line) = text.lines().next() {
                if let Some(shebang) = first_line.strip_prefix("#!") {
                    let sb = shebang.trim();
                    if sb.contains("python") {
                        return (
                            format!("Python script, UTF-8 text executable ({})", sb),
                            "text/x-python",
                        );
                    }
                    if sb.contains("sh") || sb.contains("bash") || sb.contains("zsh") {
                        return (
                            format!("POSIX shell script, ASCII text executable ({})", sb),
                            "text/x-shellscript",
                        );
                    }
                    return (
                        format!("script text executable ({})", sb),
                        "text/x-script",
                    );
                }
            }

            if (trimmed.starts_with('{') && trimmed.ends_with('}'))
                || (trimmed.starts_with('[') && trimmed.ends_with(']'))
            {
                if trimmed.contains(':') || trimmed.contains('"') || trimmed == "[]" || trimmed == "{}"
                {
                    return (String::from("JSON text data"), "application/json");
                }
            }

            let lower_head: String = trimmed
                .chars()
                .take(32)
                .map(|c| c.to_ascii_lowercase())
                .collect();
            if lower_head.starts_with("<!doctype html") || lower_head.starts_with("<html") {
                return (String::from("HTML document, UTF-8 text"), "text/html");
            }
            if lower_head.starts_with("<?xml") {
                return (String::from("XML 1.0 document, UTF-8 text"), "application/xml");
            }

            if abs_path.ends_with(".rs")
                || text.contains("fn main(")
                || text.contains("pub fn ")
            {
                return (String::from("Rust source, UTF-8 text"), "text/x-rust");
            }
            if abs_path.ends_with(".c")
                || abs_path.ends_with(".h")
                || text.contains("#include <")
                || text.contains("#include \"")
            {
                return (String::from("C source, ASCII text"), "text/x-c");
            }
            if abs_path.ends_with(".md") || trimmed.starts_with("# ") {
                return (String::from("Markdown document, UTF-8 text"), "text/markdown");
            }

            if bytes.is_ascii() {
                return (String::from("ASCII text"), "text/plain; charset=us-ascii");
            }
            return (
                String::from("UTF-8 Unicode text"),
                "text/plain; charset=utf-8",
            );
        }
    }

    (String::from("data"), "application/octet-stream")
}

fn cmd_file(args: &[String], ctx: &ShellContext<'_>) -> CompatResult {
    let mut brief = false;
    let mut mime = false;
    let mut deref = false;
    let mut targets: Vec<&str> = Vec::new();

    for a in args {
        if a == "--brief" {
            brief = true;
        } else if a == "--mime" || a == "--mime-type" {
            mime = true;
        } else if a == "--dereference" {
            deref = true;
        } else if a.starts_with('-') && a.len() > 1 {
            for ch in a.chars().skip(1) {
                match ch {
                    'b' => brief = true,
                    'i' | 'I' => mime = true,
                    'L' => deref = true,
                    _ => return fs_err(format!("file: invalid option -- '{}'", ch)),
                }
            }
        } else {
            targets.push(a.as_str());
        }
    }

    if targets.is_empty() {
        return fs_err("file: missing file operand");
    }

    let mut out: ShellOut = Vec::new();
    let mut exit_code = 0i32;

    for raw in targets {
        let abs = ctx.resolve_path(raw);
        let Some(ent) = stat_entry(&abs, deref) else {
            let msg = format!("{}: cannot open `{}' (No such file or directory)", raw, raw);
            out.push((msg, color::DOT_RED));
            exit_code = 1;
            continue;
        };

        let (desc, mime_str) = match ent.kind {
            EntryKind::Dir => (String::from("directory"), "inode/directory"),
            EntryKind::Symlink => {
                let tgt = ent.link_target.as_deref().unwrap_or("");
                (format!("symbolic link to {}", tgt), "inode/symlink")
            }
            EntryKind::CharDev => {
                let (maj, min) = ent.dev_maj_min.unwrap_or((0, 0));
                (
                    format!("character special ({}/{})", maj, min),
                    "inode/chardevice",
                )
            }
            EntryKind::File => {
                if let Some(bytes) = ctx.read_file_bytes(&ent.abs_path) {
                    detect_file_type(&ent.abs_path, &bytes)
                } else {
                    (String::from("cannot read"), "application/octet-stream")
                }
            }
        };

        let val = if mime { String::from(mime_str) } else { desc };
        let line = if brief {
            val
        } else {
            format!("{}: {}", raw, val)
        };
        out.push((line, color::TERM_CYAN));
    }

    CompatResult {
        lines: out,
        exit_code,
        action: ShellAction::None,
    }
}

// ============================================================================
// 7-10. `basename`, `dirname`, `realpath`, `readlink`
// ============================================================================

fn compute_basename(path: &str, suffix: Option<&str>) -> String {
    if path.is_empty() {
        return String::new();
    }
    let stripped = path.trim_end_matches('/');
    if stripped.is_empty() {
        return String::from("/");
    }
    let base = stripped.rsplit('/').next().unwrap_or(stripped);
    if let Some(suf) = suffix {
        if !suf.is_empty() && base.len() > suf.len() {
            if let Some(trimmed) = base.strip_suffix(suf) {
                return String::from(trimmed);
            }
        }
    }
    String::from(base)
}

fn cmd_basename(args: &[String]) -> CompatResult {
    let mut multiple = false;
    let mut suffix: Option<String> = None;
    let mut pos: Vec<&str> = Vec::new();

    let mut i = 0usize;
    let mut end_opts = false;
    while i < args.len() {
        let a = args[i].as_str();
        if !end_opts && a == "--" {
            end_opts = true;
        } else if !end_opts && a == "-a" {
            multiple = true;
        } else if !end_opts && a == "-s" {
            i += 1;
            let Some(s) = args.get(i) else {
                return fs_err("basename: option '-s' requires an argument");
            };
            suffix = Some(s.clone());
            multiple = true;
        } else if !end_opts && a.starts_with("--suffix=") {
            suffix = Some(String::from(&a[9..]));
            multiple = true;
        } else if !end_opts && a.starts_with("-s") && a.len() > 2 {
            suffix = Some(String::from(&a[2..]));
            multiple = true;
        } else {
            pos.push(a);
        }
        i += 1;
    }

    if pos.is_empty() {
        return fs_err("basename: missing operand");
    }

    let mut out: ShellOut = Vec::new();
    if multiple {
        for p in pos {
            out.push((
                compute_basename(p, suffix.as_deref()),
                color::TEXT_PRIMARY,
            ));
        }
    } else {
        let suf = pos.get(1).copied();
        out.push((compute_basename(pos[0], suf), color::TEXT_PRIMARY));
    }
    CompatResult::ok(out)
}

fn compute_dirname(path: &str) -> String {
    if path.is_empty() {
        return String::from(".");
    }
    let trimmed = path.trim_end_matches('/');
    if trimmed.is_empty() {
        return String::from("/");
    }
    match trimmed.rsplit_once('/') {
        None => String::from("."),
        Some(("", _)) => String::from("/"),
        Some((parent, _)) => {
            let clean = parent.trim_end_matches('/');
            if clean.is_empty() {
                String::from("/")
            } else {
                String::from(clean)
            }
        }
    }
}

fn cmd_dirname(args: &[String]) -> CompatResult {
    let mut pos: Vec<&str> = Vec::new();
    let mut end_opts = false;
    for a in args {
        if !end_opts && a == "--" {
            end_opts = true;
        } else {
            pos.push(a.as_str());
        }
    }
    if pos.is_empty() {
        return fs_err("dirname: missing operand");
    }
    let out = pos
        .into_iter()
        .map(|p| (compute_dirname(p), color::TEXT_PRIMARY))
        .collect();
    CompatResult::ok(out)
}

fn cmd_realpath(args: &[String], ctx: &ShellContext<'_>) -> CompatResult {
    let mut must_exist = false;
    let mut no_symlinks = false;
    let mut paths: Vec<&str> = Vec::new();

    for a in args {
        if a == "--no-symlinks" {
            no_symlinks = true;
        } else if a == "--canonicalize-existing" {
            must_exist = true;
        } else if a == "--canonicalize-missing" {
            must_exist = false;
        } else if a.starts_with('-') && a.len() > 1 {
            for ch in a.chars().skip(1) {
                match ch {
                    'e' => must_exist = true,
                    'm' => must_exist = false,
                    's' => no_symlinks = true,
                    'q' => {}
                    _ => return fs_err(format!("realpath: invalid option -- '{}'", ch)),
                }
            }
        } else {
            paths.push(a.as_str());
        }
    }

    if paths.is_empty() {
        return fs_err("realpath: missing operand");
    }

    let mut out: ShellOut = Vec::new();
    let mut exit_code = 0i32;

    for raw in paths {
        let abs = ctx.resolve_path(raw);
        let final_p = if no_symlinks {
            abs
        } else {
            resolve_symlink_path(&abs)
        };
        if must_exist && stat_entry(&final_p, true).is_none() {
            out.push((
                format!("realpath: {}: No such file or directory", raw),
                color::DOT_RED,
            ));
            exit_code = 1;
        } else {
            out.push((final_p, color::TEXT_PRIMARY));
        }
    }

    CompatResult {
        lines: out,
        exit_code,
        action: ShellAction::None,
    }
}

fn cmd_readlink(args: &[String], ctx: &ShellContext<'_>) -> CompatResult {
    let mut canonicalize = false;
    let mut must_exist = false;
    let mut paths: Vec<&str> = Vec::new();

    for a in args {
        if a.starts_with('-') && a.len() > 1 {
            for ch in a.chars().skip(1) {
                match ch {
                    'f' | 'm' => canonicalize = true,
                    'e' => {
                        canonicalize = true;
                        must_exist = true;
                    }
                    'n' | 'q' | 's' => {}
                    _ => return fs_err(format!("readlink: invalid option -- '{}'", ch)),
                }
            }
        } else {
            paths.push(a.as_str());
        }
    }

    if paths.is_empty() {
        return fs_err("readlink: missing operand");
    }

    let mut out: ShellOut = Vec::new();
    let mut exit_code = 0i32;

    for raw in paths {
        let abs = ctx.resolve_path(raw);
        if canonicalize {
            let resolved = resolve_symlink_path(&abs);
            if must_exist && stat_entry(&resolved, true).is_none() {
                exit_code = 1;
            } else {
                out.push((resolved, color::TEXT_PRIMARY));
            }
        } else if let Some(target) = get_symlink(&abs) {
            out.push((target, color::TEXT_PRIMARY));
        } else {
            exit_code = 1;
        }
    }

    CompatResult {
        lines: out,
        exit_code,
        action: ShellAction::None,
    }
}

// ============================================================================
// 11-13. `ln`, `mktemp`, `tree`
// ============================================================================

fn cmd_ln(args: &[String], ctx: &ShellContext<'_>) -> CompatResult {
    let mut symbolic = false;
    let mut force = false;
    let mut verbose = false;
    let mut pos: Vec<&str> = Vec::new();

    for a in args {
        if a.starts_with('-') && a.len() > 1 {
            for ch in a.chars().skip(1) {
                match ch {
                    's' => symbolic = true,
                    'f' => force = true,
                    'v' => verbose = true,
                    'n' | 'h' => {}
                    _ => return fs_err(format!("ln: invalid option -- '{}'", ch)),
                }
            }
        } else {
            pos.push(a.as_str());
        }
    }

    if pos.is_empty() {
        return fs_err("ln: missing file operand");
    }

    let mut out: ShellOut = Vec::new();
    let mut pairs: Vec<(&str, String)> = Vec::new();

    if pos.len() == 1 {
        let base = compute_basename(pos[0], None);
        let dst_abs = ctx.resolve_path(&base);
        pairs.push((pos[0], dst_abs));
    } else if pos.len() == 2 {
        let mut dst_abs = ctx.resolve_path(pos[1]);
        if stat_entry(&dst_abs, true).map(|e| e.kind) == Some(EntryKind::Dir) {
            let base = compute_basename(pos[0], None);
            dst_abs = join_abs(&dst_abs, &base);
        }
        pairs.push((pos[0], dst_abs));
    } else {
        let dir_raw = *pos.last().unwrap();
        let dir_abs = ctx.resolve_path(dir_raw);
        if stat_entry(&dir_abs, true).map(|e| e.kind) != Some(EntryKind::Dir) {
            return fs_err(format!("ln: target '{}' is not a directory", dir_raw));
        }
        for &src in &pos[..pos.len() - 1] {
            let base = compute_basename(src, None);
            pairs.push((src, join_abs(&dir_abs, &base)));
        }
    }

    for (target_raw, link_abs) in pairs {
        if let Some(existing) = stat_entry(&link_abs, false) {
            if !force {
                return fs_err(format!(
                    "ln: failed to create link '{}': File exists",
                    link_abs
                ));
            }
            if existing.kind == EntryKind::Symlink {
                remove_symlink(&link_abs);
            } else if existing.kind == EntryKind::File {
                let _ = fs::remove(link_abs.trim_start_matches('/'));
                purge_metadata_exact(&link_abs);
            } else {
                return fs_err(format!(
                    "ln: cannot overwrite directory '{}'",
                    link_abs
                ));
            }
        }

        if symbolic {
            set_symlink(&link_abs, target_raw);
            if verbose {
                out.push((
                    format!("'{}' -> '{}'", link_abs, target_raw),
                    color::TERM_GREEN,
                ));
            }
        } else {
            let src_abs = ctx.resolve_path(target_raw);
            let Some(src_ent) = stat_entry(&src_abs, true) else {
                return fs_err(format!(
                    "ln: failed to access '{}': No such file or directory",
                    target_raw
                ));
            };
            if src_ent.kind == EntryKind::Dir {
                return fs_err(format!(
                    "ln: '{}': hard link not allowed for directory",
                    target_raw
                ));
            }
            let Some(bytes) = ctx.read_file_bytes(&src_ent.abs_path) else {
                return fs_err(format!("ln: failed to read '{}'", target_raw));
            };
            if let Err(e) = fs::write(link_abs.trim_start_matches('/'), &bytes) {
                return fs_err(format!("ln: {}", e));
            }
            record_mtime(&link_abs);
            if verbose {
                out.push((
                    format!("'{}' => '{}'", link_abs, src_abs),
                    color::TERM_GREEN,
                ));
            }
        }
    }

    CompatResult::ok(out)
}

fn fill_mktemp_template(template: &str, seed_in: u64) -> Option<String> {
    const ALPHABET: &[u8] = b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";
    let bytes = template.as_bytes();
    let mut end = bytes.len();
    while end > 0 && bytes[end - 1] != b'X' {
        end -= 1;
    }
    let mut start = end;
    while start > 0 && bytes[start - 1] == b'X' {
        start -= 1;
    }
    let x_count = end.saturating_sub(start);
    if x_count < 3 {
        return None;
    }

    let mut state = seed_in ^ 0x9E37_79B9_7F4A_7C15;
    if state == 0 {
        state = 0x574D_4F53_7200_0001;
    }
    let mut out = String::with_capacity(bytes.len());
    out.push_str(&template[..start]);
    for _ in 0..x_count {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        let idx = (state as usize) % ALPHABET.len();
        out.push(ALPHABET[idx] as char);
    }
    out.push_str(&template[end..]);
    Some(out)
}

fn cmd_mktemp(args: &[String], ctx: &ShellContext<'_>) -> CompatResult {
    let mut make_dir = false;
    let mut dry_run = false;
    let mut quiet = false;
    let mut custom_dir: Option<String> = None;
    let mut template: Option<&str> = None;

    let mut i = 0usize;
    while i < args.len() {
        let a = args[i].as_str();
        if a == "-d" || a == "--directory" {
            make_dir = true;
        } else if a == "-u" || a == "--dry-run" {
            dry_run = true;
        } else if a == "-q" || a == "--quiet" {
            quiet = true;
        } else if a == "-p" {
            i += 1;
            let Some(d) = args.get(i) else {
                return fs_err("mktemp: option '-p' requires a directory");
            };
            custom_dir = Some(d.clone());
        } else if let Some(d) = a.strip_prefix("--tmpdir=") {
            custom_dir = Some(String::from(d));
        } else if a == "--tmpdir" {
            custom_dir = Some(
                ctx.env
                    .get("TMPDIR")
                    .cloned()
                    .unwrap_or_else(|| String::from("/tmp")),
            );
        } else if a.starts_with('-') && a.len() > 1 {
            for ch in a.chars().skip(1) {
                match ch {
                    'd' => make_dir = true,
                    'u' => dry_run = true,
                    'q' => quiet = true,
                    't' => {}
                    _ => return fs_err(format!("mktemp: invalid option -- '{}'", ch)),
                }
            }
        } else {
            template = Some(a);
        }
        i += 1;
    }

    let tpl = template.unwrap_or("tmp.XXXXXXXXXX");
    let base_dir = if let Some(d) = custom_dir {
        ctx.resolve_path(&d)
    } else if tpl.contains('/') {
        String::new()
    } else {
        ctx.env
            .get("TMPDIR")
            .map(|s| ctx.resolve_path(s))
            .unwrap_or_else(|| String::from("/tmp"))
    };

    for attempt in 0..32u64 {
        let seq = MKTEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let seed = pit::ticks()
            .wrapping_mul(6364136223846793005)
            .wrapping_add(seq.wrapping_mul(1442695040888963407))
            .wrapping_add(attempt);
        let Some(filled) = fill_mktemp_template(tpl, seed) else {
            return if quiet {
                CompatResult {
                    lines: Vec::new(),
                    exit_code: 1,
                    action: ShellAction::None,
                }
            } else {
                fs_err(format!("mktemp: too few X's in template '{}'", tpl))
            };
        };

        let candidate_abs = if base_dir.is_empty() {
            ctx.resolve_path(&filled)
        } else {
            join_abs(&base_dir, &filled)
        };

        if stat_entry(&candidate_abs, false).is_some() {
            continue;
        }

        if !dry_run {
            let fs_p = candidate_abs.trim_start_matches('/');
            let res = if make_dir {
                fs::mkdir(fs_p)
            } else {
                fs::write(fs_p, &[]).map(|_| ())
            };
            if let Err(e) = res {
                return if quiet {
                    CompatResult {
                        lines: Vec::new(),
                        exit_code: 1,
                        action: ShellAction::None,
                    }
                } else {
                    fs_err(format!("mktemp: failed to create '{}': {}", candidate_abs, e))
                };
            }
            record_mtime(&candidate_abs);
        }

        return CompatResult::ok_line(candidate_abs, color::TEXT_PRIMARY);
    }

    fs_err("mktemp: could not create unique temporary path")
}

#[derive(Clone, Copy)]
struct TreeOpts {
    max_level: Option<usize>,
    dirs_only: bool,
    all: bool,
    full_path: bool,
    human: bool,
    ascii: bool,
    no_report: bool,
}

fn cmd_tree(args: &[String], ctx: &ShellContext<'_>) -> CompatResult {
    let mut opts = TreeOpts {
        max_level: None,
        dirs_only: false,
        all: false,
        full_path: false,
        human: false,
        ascii: false,
        no_report: false,
    };
    let mut roots: Vec<&str> = Vec::new();

    let mut i = 0usize;
    while i < args.len() {
        let a = args[i].as_str();
        if a == "-L" {
            i += 1;
            let Some(v) = args.get(i).and_then(|s| s.parse::<usize>().ok()) else {
                return fs_err("tree: -L requires a positive level");
            };
            if v == 0 {
                return fs_err("tree: Invalid level, must be greater than 0.");
            }
            opts.max_level = Some(v);
        } else if let Some(l_str) = a.strip_prefix("-L") {
            let Ok(v) = l_str.parse::<usize>() else {
                return fs_err(format!("tree: invalid level '{}'", l_str));
            };
            if v == 0 {
                return fs_err("tree: Invalid level, must be greater than 0.");
            }
            opts.max_level = Some(v);
        } else if a == "--ascii" {
            opts.ascii = true;
        } else if a == "--noreport" {
            opts.no_report = true;
        } else if a.starts_with('-') && a.len() > 1 {
            for ch in a.chars().skip(1) {
                match ch {
                    'd' => opts.dirs_only = true,
                    'a' => opts.all = true,
                    'f' => opts.full_path = true,
                    'h' => opts.human = true,
                    _ => return fs_err(format!("tree: invalid option -- '{}'", ch)),
                }
            }
        } else {
            roots.push(a);
        }
        i += 1;
    }

    if roots.is_empty() {
        roots.push(".");
    }

    let mut out: ShellOut = Vec::new();
    let mut total_dirs = 0usize;
    let mut total_files = 0usize;
    let mut exit_code = 0i32;

    for r in roots {
        let abs = ctx.resolve_path(r);
        let Some(root_ent) = stat_entry(&abs, true) else {
            out.push((
                format!("{} [error opening dir]", r),
                color::DOT_RED,
            ));
            exit_code = 1;
            continue;
        };
        let label = if opts.full_path {
            abs.as_str()
        } else if r.len() > 1 {
            r.trim_end_matches('/')
        } else {
            r
        };
        out.push((String::from(label), color::TERM_CYAN));
        if root_ent.kind == EntryKind::Dir {
            tree_walk(
                &abs,
                label,
                "",
                1,
                opts,
                &mut total_dirs,
                &mut total_files,
                &mut out,
            );
        }
    }

    if !opts.no_report {
        out.push((String::new(), color::TEXT_PRIMARY));
        let summary = if opts.dirs_only {
            format!("{} directories", total_dirs)
        } else {
            format!("{} directories, {} files", total_dirs, total_files)
        };
        out.push((summary, color::TEXT_MUTED));
    }

    CompatResult {
        lines: out,
        exit_code,
        action: ShellAction::None,
    }
}

#[allow(clippy::too_many_arguments)]
fn tree_walk(
    abs_dir: &str,
    disp_prefix: &str,
    indent: &str,
    level: usize,
    opts: TreeOpts,
    dir_cnt: &mut usize,
    file_cnt: &mut usize,
    out: &mut ShellOut,
) {
    if level > MAX_WALK_DEPTH {
        return;
    }
    if let Some(max_l) = opts.max_level {
        if level > max_l {
            return;
        }
    }

    let Some(mut children) = list_dir_entries(abs_dir) else {
        return;
    };
    children.retain(|e| {
        if !opts.all && (e.name.starts_with('.') || (e.flags & FLAG_HIDDEN) != 0) {
            return false;
        }
        if opts.dirs_only && e.kind != EntryKind::Dir {
            return false;
        }
        true
    });
    children.sort_by(|a, b| a.name.cmp(&b.name));

    let count = children.len();
    for (idx, ch) in children.into_iter().enumerate() {
        let is_last = idx + 1 == count;
        let (branch, next_seg) = if opts.ascii {
            if is_last {
                ("`-- ", "    ")
            } else {
                ("|-- ", "|   ")
            }
        } else if is_last {
            ("└── ", "    ")
        } else {
            ("├── ", "│   ")
        };

        let size_prefix = if opts.human {
            format!("[{:>6}]  ", format_human_size(ch.size))
        } else {
            String::new()
        };
        let shown_name = if opts.full_path {
            if disp_prefix == "/" {
                format!("/{}", ch.name)
            } else {
                format!("{}/{}", disp_prefix, ch.name)
            }
        } else {
            ch.name.clone()
        };
        let link_tail = if let Some(ref tgt) = ch.link_target {
            format!(" -> {}", tgt)
        } else {
            String::new()
        };

        out.push((
            format!("{}{}{}{}{}", indent, branch, size_prefix, shown_name, link_tail),
            entry_color(&ch, true),
        ));

        if ch.kind == EntryKind::Dir {
            *dir_cnt += 1;
            let next_indent = format!("{}{}", indent, next_seg);
            let next_disp = if disp_prefix == "/" {
                format!("/{}", ch.name)
            } else {
                format!("{}/{}", disp_prefix, ch.name)
            };
            tree_walk(
                &ch.abs_path,
                &next_disp,
                &next_indent,
                level + 1,
                opts,
                dir_cnt,
                file_cnt,
                out,
            );
        } else {
            *file_cnt += 1;
        }
    }
}

// ============================================================================
// 14-19. `cp`, `mv`, `rm`, `mkdir`, `rmdir`, `touch`
// ============================================================================

fn copy_file_with_opts(
    src_abs: &str,
    dst_abs: &str,
    preserve: bool,
    no_deref: bool,
    verbose: bool,
    ctx: &ShellContext<'_>,
    out: &mut ShellOut,
) -> Result<(), &'static str> {
    if no_deref {
        if let Some(tgt) = get_symlink(src_abs) {
            if stat_entry(dst_abs, false).is_some() {
                remove_symlink(dst_abs);
                let _ = fs::remove(dst_abs.trim_start_matches('/'));
            }
            set_symlink(dst_abs, &tgt);
            if verbose {
                out.push((format!("'{}' -> '{}'", src_abs, dst_abs), color::TERM_GREEN));
            }
            return Ok(());
        }
    }

    let bytes = ctx
        .read_file_bytes(src_abs)
        .ok_or("No such file or directory")?;
    let _ = ctx.write_file_bytes(dst_abs, &bytes)?;
    record_mtime(dst_abs);
    if preserve {
        let perms = auth::get_perms(src_abs);
        let _ = auth::chmod(dst_abs, perms.mode);
        copy_metadata(src_abs, dst_abs);
    }
    if verbose {
        out.push((format!("'{}' -> '{}'", src_abs, dst_abs), color::TERM_GREEN));
    }
    Ok(())
}

fn copy_dir_recursive(
    src_dir: &str,
    dst_dir: &str,
    preserve: bool,
    verbose: bool,
    depth: usize,
    ctx: &ShellContext<'_>,
    out: &mut ShellOut,
) -> Result<(), &'static str> {
    if depth > MAX_WALK_DEPTH {
        return Err("Maximum recursion depth exceeded");
    }
    if dst_dir == src_dir || dst_dir.starts_with(&format!("{}/", src_dir)) {
        return Err("Cannot copy a directory into itself");
    }

    // Snapshot entries BEFORE modifying destination
    let children = list_dir_entries(src_dir).ok_or("Source directory not found")?;

    let dst_fs = dst_dir.trim_start_matches('/');
    if !dst_fs.is_empty() && !fs::is_dir(dst_fs) {
        fs::mkdir(dst_fs)?;
        record_mtime(dst_dir);
        if verbose {
            out.push((format!("'{}' -> '{}'", src_dir, dst_dir), color::TERM_GREEN));
        }
    }
    if preserve {
        let perms = auth::get_perms(src_dir);
        let _ = auth::chmod(dst_dir, perms.mode);
        copy_metadata(src_dir, dst_dir);
    }

    for ch in children {
        let child_dst = join_abs(dst_dir, &ch.name);
        match ch.kind {
            EntryKind::Dir => {
                copy_dir_recursive(
                    &ch.abs_path,
                    &child_dst,
                    preserve,
                    verbose,
                    depth + 1,
                    ctx,
                    out,
                )?;
            }
            EntryKind::Symlink => {
                if let Some(ref tgt) = ch.link_target {
                    set_symlink(&child_dst, tgt);
                    if verbose {
                        out.push((
                            format!("'{}' -> '{}'", ch.abs_path, child_dst),
                            color::TERM_GREEN,
                        ));
                    }
                }
            }
            EntryKind::File => {
                copy_file_with_opts(&ch.abs_path, &child_dst, preserve, false, verbose, ctx, out)?;
            }
            EntryKind::CharDev => {}
        }
    }
    Ok(())
}

fn cmd_cp(args: &[String], ctx: &ShellContext<'_>) -> CompatResult {
    let mut recursive = false;
    let mut force = false;
    let mut verbose = false;
    let mut preserve = false;
    let mut no_deref = false;
    let mut pos: Vec<&str> = Vec::new();

    for a in args {
        if a == "--recursive" {
            recursive = true;
        } else if a == "--force" {
            force = true;
        } else if a == "--verbose" {
            verbose = true;
        } else if a == "--preserve" {
            preserve = true;
        } else if a == "--archive" {
            recursive = true;
            preserve = true;
            no_deref = true;
        } else if a == "--no-dereference" {
            no_deref = true;
        } else if a.starts_with('-') && a.len() > 1 {
            for ch in a.chars().skip(1) {
                match ch {
                    'r' | 'R' => recursive = true,
                    'f' => force = true,
                    'v' => verbose = true,
                    'p' => preserve = true,
                    'P' => no_deref = true,
                    'a' => {
                        recursive = true;
                        preserve = true;
                        no_deref = true;
                    }
                    'i' | 'n' | 'L' => {}
                    _ => return fs_err(format!("cp: invalid option -- '{}'", ch)),
                }
            }
        } else {
            pos.push(a.as_str());
        }
    }

    if pos.len() < 2 {
        return fs_err("cp: missing file operand");
    }

    let _ = force;
    let dst_raw = *pos.last().unwrap();
    let dst_base_abs = ctx.resolve_path(dst_raw);
    let dst_is_dir = stat_entry(&dst_base_abs, true).map(|e| e.kind) == Some(EntryKind::Dir);
    let srcs = &pos[..pos.len() - 1];

    if srcs.len() > 1 && !dst_is_dir {
        return fs_err(format!("cp: target '{}' is not a directory", dst_raw));
    }

    let mut out: ShellOut = Vec::new();
    let mut exit_code = 0i32;

    for &src_raw in srcs {
        let src_abs = ctx.resolve_path(src_raw);
        let Some(src_ent) = stat_entry(&src_abs, !no_deref) else {
            out.push((
                format!("cp: cannot stat '{}': No such file or directory", src_raw),
                color::DOT_RED,
            ));
            exit_code = 1;
            continue;
        };

        let target_abs = if dst_is_dir {
            join_abs(&dst_base_abs, leaf_name(&src_abs))
        } else {
            dst_base_abs.clone()
        };

        let res = if src_ent.kind == EntryKind::Dir {
            if !recursive {
                out.push((
                    format!("cp: -r not specified; omitting directory '{}'", src_raw),
                    color::DOT_RED,
                ));
                exit_code = 1;
                continue;
            }
            copy_dir_recursive(
                &src_ent.abs_path,
                &target_abs,
                preserve,
                verbose,
                0,
                ctx,
                &mut out,
            )
        } else {
            copy_file_with_opts(
                &src_abs,
                &target_abs,
                preserve,
                no_deref,
                verbose,
                ctx,
                &mut out,
            )
        };

        if let Err(e) = res {
            out.push((format!("cp: '{}': {}", src_raw, e), color::DOT_RED));
            exit_code = 1;
        }
    }

    CompatResult {
        lines: out,
        exit_code,
        action: ShellAction::None,
    }
}

fn cmd_mv(args: &[String], ctx: &ShellContext<'_>) -> CompatResult {
    let mut force = false;
    let mut verbose = false;
    let mut no_clobber = false;
    let mut pos: Vec<&str> = Vec::new();

    for a in args {
        if a.starts_with('-') && a.len() > 1 {
            for ch in a.chars().skip(1) {
                match ch {
                    'f' => force = true,
                    'v' => verbose = true,
                    'n' => no_clobber = true,
                    'i' => {}
                    _ => return fs_err(format!("mv: invalid option -- '{}'", ch)),
                }
            }
        } else {
            pos.push(a.as_str());
        }
    }

    if pos.len() < 2 {
        return fs_err("mv: missing file operand");
    }

    let _ = force;
    let dst_raw = *pos.last().unwrap();
    let dst_base_abs = ctx.resolve_path(dst_raw);
    let dst_is_dir = stat_entry(&dst_base_abs, true).map(|e| e.kind) == Some(EntryKind::Dir);
    let srcs = &pos[..pos.len() - 1];

    if srcs.len() > 1 && !dst_is_dir {
        return fs_err(format!("mv: target '{}' is not a directory", dst_raw));
    }

    let mut out: ShellOut = Vec::new();
    let mut exit_code = 0i32;

    for &src_raw in srcs {
        let src_abs = ctx.resolve_path(src_raw);
        let Some(src_ent) = stat_entry(&src_abs, false) else {
            out.push((
                format!("mv: cannot stat '{}': No such file or directory", src_raw),
                color::DOT_RED,
            ));
            exit_code = 1;
            continue;
        };

        if (src_ent.flags & FLAG_UCHG) != 0 {
            out.push((
                format!("mv: cannot move '{}': Operation not permitted (uchg)", src_raw),
                color::DOT_RED,
            ));
            exit_code = 1;
            continue;
        }

        let target_abs = if dst_is_dir {
            join_abs(&dst_base_abs, leaf_name(&src_abs))
        } else {
            dst_base_abs.clone()
        };

        if target_abs == src_abs {
            continue;
        }
        if no_clobber && stat_entry(&target_abs, false).is_some() {
            continue;
        }

        match src_ent.kind {
            EntryKind::Symlink => {
                if stat_entry(&target_abs, false).is_some() {
                    remove_symlink(&target_abs);
                    let _ = fs::remove(target_abs.trim_start_matches('/'));
                }
                move_metadata_exact(&src_abs, &target_abs);
                if verbose {
                    out.push((
                        format!("renamed '{}' -> '{}'", src_abs, target_abs),
                        color::TERM_GREEN,
                    ));
                }
            }
            EntryKind::Dir => {
                if target_abs.starts_with(&format!("{}/", src_abs)) {
                    out.push((
                        format!("mv: cannot move '{}' to a subdirectory of itself", src_raw),
                        color::DOT_RED,
                    ));
                    exit_code = 1;
                    continue;
                }
                if let Err(e) =
                    copy_dir_recursive(&src_abs, &target_abs, true, false, 0, ctx, &mut out)
                {
                    out.push((format!("mv: '{}': {}", src_raw, e), color::DOT_RED));
                    exit_code = 1;
                    continue;
                }
                move_metadata_subtree(&src_abs, &target_abs);
                if let Err(e) = fs::remove_tree(src_abs.trim_start_matches('/')) {
                    out.push((format!("mv: cleanup '{}': {}", src_raw, e), color::DOT_RED));
                    exit_code = 1;
                    continue;
                }
                if verbose {
                    out.push((
                        format!("renamed '{}' -> '{}'", src_abs, target_abs),
                        color::TERM_GREEN,
                    ));
                }
            }
            EntryKind::File => {
                if let Err(e) = fs::rename(
                    src_abs.trim_start_matches('/'),
                    target_abs.trim_start_matches('/'),
                ) {
                    out.push((format!("mv: '{}': {}", src_raw, e), color::DOT_RED));
                    exit_code = 1;
                    continue;
                }
                move_metadata_exact(&src_abs, &target_abs);
                if verbose {
                    out.push((
                        format!("renamed '{}' -> '{}'", src_abs, target_abs),
                        color::TERM_GREEN,
                    ));
                }
            }
            EntryKind::CharDev => {
                out.push((
                    format!("mv: cannot move device node '{}'", src_raw),
                    color::DOT_RED,
                ));
                exit_code = 1;
            }
        }
    }

    CompatResult {
        lines: out,
        exit_code,
        action: ShellAction::None,
    }
}

fn remove_dir_tree_any(abs_dir: &str, verbose: bool, out: &mut ShellOut) -> Result<(), &'static str> {
    if abs_dir == "/" {
        return Err("Refusing to remove root directory '/'");
    }
    if abs_dir.starts_with("/disk/") || abs_dir.starts_with("/usb/") || abs_dir.starts_with("/ext4/") {
        if let Some(children) = list_dir_entries(abs_dir) {
            for ch in children {
                match ch.kind {
                    EntryKind::Symlink => {
                        remove_symlink(&ch.abs_path);
                    }
                    EntryKind::Dir => {
                        remove_dir_tree_any(&ch.abs_path, verbose, out)?;
                    }
                    EntryKind::File => {
                        fs::remove(ch.abs_path.trim_start_matches('/'))?;
                        purge_metadata_exact(&ch.abs_path);
                        if verbose {
                            out.push((format!("removed '{}'", ch.abs_path), color::TERM_GREEN));
                        }
                    }
                    EntryKind::CharDev => {}
                }
            }
        }
        purge_metadata_subtree(abs_dir);
        return Ok(());
    }

    purge_metadata_subtree(abs_dir);
    let _ = fs::remove_tree(abs_dir.trim_start_matches('/'))?;
    if verbose {
        out.push((format!("removed directory '{}'", abs_dir), color::TERM_GREEN));
    }
    Ok(())
}

fn cmd_rm(args: &[String], ctx: &ShellContext<'_>) -> CompatResult {
    let mut recursive = false;
    let mut force = false;
    let mut verbose = false;
    let mut empty_dir = false;
    let mut targets: Vec<&str> = Vec::new();

    let mut end_opts = false;
    for a in args {
        if !end_opts && a == "--" {
            end_opts = true;
            continue;
        }
        if !end_opts && a == "--recursive" {
            recursive = true;
        } else if !end_opts && a == "--force" {
            force = true;
        } else if !end_opts && a == "--verbose" {
            verbose = true;
        } else if !end_opts && a == "--dir" {
            empty_dir = true;
        } else if !end_opts && a.starts_with('-') && a.len() > 1 {
            for ch in a.chars().skip(1) {
                match ch {
                    'r' | 'R' => recursive = true,
                    'f' => force = true,
                    'v' => verbose = true,
                    'd' => empty_dir = true,
                    'i' | 'I' => {}
                    _ => return fs_err(format!("rm: invalid option -- '{}'", ch)),
                }
            }
        } else {
            targets.push(a.as_str());
        }
    }

    if targets.is_empty() {
        return if force {
            CompatResult::empty_ok()
        } else {
            fs_err("rm: missing operand")
        };
    }

    let mut out: ShellOut = Vec::new();
    let mut exit_code = 0i32;

    for raw in targets {
        let abs = ctx.resolve_path(raw);
        if abs == "/" {
            out.push((
                String::from("rm: it is dangerous to operate recursively on '/'"),
                color::DOT_RED,
            ));
            exit_code = 1;
            continue;
        }

        let Some(ent) = stat_entry(&abs, false) else {
            if !force {
                out.push((
                    format!("rm: cannot remove '{}': No such file or directory", raw),
                    color::DOT_RED,
                ));
                exit_code = 1;
            }
            continue;
        };

        if (ent.flags & FLAG_UCHG) != 0 {
            out.push((
                format!("rm: cannot remove '{}': Operation not permitted (uchg)", raw),
                color::DOT_RED,
            ));
            exit_code = 1;
            continue;
        }

        match ent.kind {
            EntryKind::Symlink => {
                remove_symlink(&abs);
                if verbose {
                    out.push((format!("removed '{}'", abs), color::TERM_GREEN));
                }
            }
            EntryKind::Dir => {
                if recursive {
                    if let Err(e) = remove_dir_tree_any(&abs, verbose, &mut out) {
                        out.push((format!("rm: cannot remove '{}': {}", raw, e), color::DOT_RED));
                        exit_code = 1;
                    }
                } else if empty_dir {
                    match fs::rmdir(abs.trim_start_matches('/')) {
                        Ok(()) => {
                            purge_metadata_exact(&abs);
                            if verbose {
                                out.push((format!("removed directory '{}'", abs), color::TERM_GREEN));
                            }
                        }
                        Err(e) => {
                            out.push((format!("rm: cannot remove '{}': {}", raw, e), color::DOT_RED));
                            exit_code = 1;
                        }
                    }
                } else {
                    out.push((
                        format!("rm: cannot remove '{}': Is a directory", raw),
                        color::DOT_RED,
                    ));
                    exit_code = 1;
                }
            }
            EntryKind::File => match fs::remove(abs.trim_start_matches('/')) {
                Ok(()) => {
                    purge_metadata_exact(&abs);
                    if verbose {
                        out.push((format!("removed '{}'", abs), color::TERM_GREEN));
                    }
                }
                Err(e) => {
                    if !force {
                        out.push((format!("rm: cannot remove '{}': {}", raw, e), color::DOT_RED));
                        exit_code = 1;
                    }
                }
            },
            EntryKind::CharDev => {
                out.push((
                    format!("rm: cannot remove device node '{}'", raw),
                    color::DOT_RED,
                ));
                exit_code = 1;
            }
        }
    }

    CompatResult {
        lines: out,
        exit_code,
        action: ShellAction::None,
    }
}

fn cmd_mkdir(args: &[String], ctx: &ShellContext<'_>) -> CompatResult {
    let mut parents = false;
    let mut verbose = false;
    let mut mode_opt: Option<u16> = None;
    let mut targets: Vec<&str> = Vec::new();

    let mut i = 0usize;
    while i < args.len() {
        let a = args[i].as_str();
        if a == "--parents" {
            parents = true;
        } else if a == "--verbose" {
            verbose = true;
        } else if a == "-m" {
            i += 1;
            let Some(ms) = args.get(i) else {
                return fs_err("mkdir: option '-m' requires a mode");
            };
            let Ok(m) = u16::from_str_radix(ms, 8) else {
                return fs_err(format!("mkdir: invalid mode '{}'", ms));
            };
            mode_opt = Some(m & 0o7777);
        } else if a.starts_with('-') && a.len() > 1 {
            for ch in a.chars().skip(1) {
                match ch {
                    'p' => parents = true,
                    'v' => verbose = true,
                    _ => return fs_err(format!("mkdir: invalid option -- '{}'", ch)),
                }
            }
        } else {
            targets.push(a);
        }
        i += 1;
    }

    if targets.is_empty() {
        return fs_err("mkdir: missing operand");
    }

    let mut out: ShellOut = Vec::new();
    let mut exit_code = 0i32;

    for raw in targets {
        let abs = ctx.resolve_path(raw);
        let fs_p = abs.trim_start_matches('/');
        if let Some(existing) = stat_entry(&abs, true) {
            if existing.kind == EntryKind::Dir {
                if parents {
                    continue;
                }
                out.push((
                    format!("mkdir: cannot create directory '{}': File exists", raw),
                    color::DOT_RED,
                ));
                exit_code = 1;
                continue;
            } else {
                out.push((
                    format!("mkdir: cannot create directory '{}': File exists", raw),
                    color::DOT_RED,
                ));
                exit_code = 1;
                continue;
            }
        }

        if !parents {
            let par = parent_dir(&abs);
            if par != "/" && stat_entry(&par, true).map(|e| e.kind) != Some(EntryKind::Dir) {
                out.push((
                    format!(
                        "mkdir: cannot create directory '{}': No such file or directory",
                        raw
                    ),
                    color::DOT_RED,
                ));
                exit_code = 1;
                continue;
            }
        }

        match fs::mkdir(fs_p) {
            Ok(()) => {
                record_mtime(&abs);
                if let Some(m) = mode_opt {
                    let _ = auth::chmod(&abs, m);
                }
                if verbose {
                    out.push((
                        format!("mkdir: created directory '{}'", abs),
                        color::TERM_GREEN,
                    ));
                }
            }
            Err(e) => {
                out.push((
                    format!("mkdir: cannot create directory '{}': {}", raw, e),
                    color::DOT_RED,
                ));
                exit_code = 1;
            }
        }
    }

    CompatResult {
        lines: out,
        exit_code,
        action: ShellAction::None,
    }
}

fn cmd_rmdir(args: &[String], ctx: &ShellContext<'_>) -> CompatResult {
    let mut parents = false;
    let mut verbose = false;
    let mut targets: Vec<&str> = Vec::new();

    for a in args {
        if a == "--parents" {
            parents = true;
        } else if a == "--verbose" {
            verbose = true;
        } else if a.starts_with('-') && a.len() > 1 {
            for ch in a.chars().skip(1) {
                match ch {
                    'p' => parents = true,
                    'v' => verbose = true,
                    _ => return fs_err(format!("rmdir: invalid option -- '{}'", ch)),
                }
            }
        } else {
            targets.push(a.as_str());
        }
    }

    if targets.is_empty() {
        return fs_err("rmdir: missing operand");
    }

    let mut out: ShellOut = Vec::new();
    let mut exit_code = 0i32;

    for raw in targets {
        let mut cur = ctx.resolve_path(raw);
        loop {
            if cur == "/" {
                break;
            }
            match fs::rmdir(cur.trim_start_matches('/')) {
                Ok(()) => {
                    purge_metadata_exact(&cur);
                    if verbose {
                        out.push((
                            format!("rmdir: removing directory, '{}'", cur),
                            color::TERM_GREEN,
                        ));
                    }
                }
                Err(e) => {
                    out.push((
                        format!("rmdir: failed to remove '{}': {}", cur, e),
                        color::DOT_RED,
                    ));
                    exit_code = 1;
                    break;
                }
            }
            if !parents {
                break;
            }
            let par = parent_dir(&cur);
            if par == "/" || par == cur {
                break;
            }
            // Stop climbing parents if parent is non-empty
            if list_dir_entries(&par).map(|v| !v.is_empty()).unwrap_or(true) {
                break;
            }
            cur = par;
        }
    }

    CompatResult {
        lines: out,
        exit_code,
        action: ShellAction::None,
    }
}

fn cmd_touch(args: &[String], ctx: &ShellContext<'_>) -> CompatResult {
    let mut no_create = false;
    let mut targets: Vec<&str> = Vec::new();

    let mut i = 0usize;
    while i < args.len() {
        let a = args[i].as_str();
        if a == "-c" || a == "--no-create" {
            no_create = true;
        } else if a == "-t" || a == "-d" || a == "-r" {
            i += 1;
        } else if a.starts_with('-') && a.len() > 1 {
            for ch in a.chars().skip(1) {
                match ch {
                    'c' => no_create = true,
                    'a' | 'm' | 'f' => {}
                    _ => return fs_err(format!("touch: invalid option -- '{}'", ch)),
                }
            }
        } else {
            targets.push(a);
        }
        i += 1;
    }

    if targets.is_empty() {
        return fs_err("touch: missing file operand");
    }

    let mut out: ShellOut = Vec::new();
    let mut exit_code = 0i32;

    for raw in targets {
        let abs = resolve_symlink_path(&ctx.resolve_path(raw));
        if stat_entry(&abs, true).is_some() {
            record_mtime(&abs);
            continue;
        }
        if no_create {
            continue;
        }
        match fs::touch(abs.trim_start_matches('/')) {
            Ok(()) => record_mtime(&abs),
            Err(e) => {
                out.push((format!("touch: cannot touch '{}': {}", raw, e), color::DOT_RED));
                exit_code = 1;
            }
        }
    }

    CompatResult {
        lines: out,
        exit_code,
        action: ShellAction::None,
    }
}

// ============================================================================
// 20-21. `chmod` (Octal + Symbolic) & `chown` (POSIX + Legacy 3-Arg)
// ============================================================================

fn apply_chmod_spec(spec: &str, cur_mode: u16, is_dir: bool) -> Result<u16, &'static str> {
    if !spec.is_empty() && spec.len() <= 4 && spec.bytes().all(|b| (b'0'..=b'7').contains(&b)) {
        let val = u16::from_str_radix(spec, 8).map_err(|_| "invalid octal mode")?;
        return Ok(val & 0o7777);
    }

    let mut mode = cur_mode & 0o7777;
    for clause in spec.split(',') {
        if clause.is_empty() {
            return Err("invalid symbolic mode");
        }
        let bytes = clause.as_bytes();
        let mut idx = 0usize;
        let mut who_mask: u8 = 0; // bit0=u, bit1=g, bit2=o
        while idx < bytes.len() {
            match bytes[idx] {
                b'u' => who_mask |= 1,
                b'g' => who_mask |= 2,
                b'o' => who_mask |= 4,
                b'a' => who_mask |= 7,
                _ => break,
            }
            idx += 1;
        }
        if who_mask == 0 {
            who_mask = 7;
        }
        if idx >= bytes.len() {
            return Err("invalid symbolic mode: missing operator");
        }

        while idx < bytes.len() {
            let op = bytes[idx];
            if !matches!(op, b'+' | b'-' | b'=') {
                return Err("invalid symbolic mode operator");
            }
            idx += 1;
            let mut perm_bits: u16 = 0;
            let mut special_bits: u16 = 0;
            while idx < bytes.len() && !matches!(bytes[idx], b'+' | b'-' | b'=') {
                match bytes[idx] {
                    b'r' => perm_bits |= 4,
                    b'w' => perm_bits |= 2,
                    b'x' => perm_bits |= 1,
                    b'X' => {
                        if is_dir || (mode & 0o111) != 0 {
                            perm_bits |= 1;
                        }
                    }
                    b's' => {
                        if (who_mask & 1) != 0 {
                            special_bits |= 0o4000;
                        }
                        if (who_mask & 2) != 0 {
                            special_bits |= 0o2000;
                        }
                    }
                    b't' => {
                        special_bits |= 0o1000;
                    }
                    _ => return Err("invalid permission character"),
                }
                idx += 1;
            }

            let mut expanded: u16 = 0;
            let mut clear_scope: u16 = 0;
            if (who_mask & 1) != 0 {
                expanded |= perm_bits << 6;
                clear_scope |= 0o0700;
            }
            if (who_mask & 2) != 0 {
                expanded |= perm_bits << 3;
                clear_scope |= 0o0070;
            }
            if (who_mask & 4) != 0 {
                expanded |= perm_bits;
                clear_scope |= 0o0007;
            }
            expanded |= special_bits;

            match op {
                b'+' => mode |= expanded,
                b'-' => mode &= !expanded,
                b'=' => {
                    mode = (mode & !clear_scope) | expanded;
                }
                _ => {}
            }
        }
    }
    Ok(mode & 0o7777)
}

fn collect_recursive_targets(root_abs: &str, depth: usize, acc: &mut Vec<String>) {
    if depth > MAX_WALK_DEPTH {
        return;
    }
    acc.push(String::from(root_abs));
    if let Some(ent) = stat_entry(root_abs, false) {
        if ent.kind == EntryKind::Dir {
            if let Some(children) = list_dir_entries(root_abs) {
                for ch in children {
                    collect_recursive_targets(&ch.abs_path, depth + 1, acc);
                }
            }
        }
    }
}

fn is_chmod_flag(arg: &str) -> bool {
    if arg == "--" || arg == "--recursive" || arg == "--verbose" || arg == "--silent" || arg == "--quiet" {
        return true;
    }
    if !arg.starts_with('-') || arg.len() < 2 {
        return false;
    }
    // Avoid confusing symbolic mode `-x`, `-w`, `-r`, `-rw`, `-rwx` with CLI flags
    arg.chars()
        .skip(1)
        .all(|c| matches!(c, 'R' | 'v' | 'f' | 'c'))
}

fn cmd_chmod(args: &[String], ctx: &ShellContext<'_>) -> CompatResult {
    let mut recursive = false;
    let mut verbose = false;
    let mut silent = false;
    let mut idx = 0usize;

    while idx < args.len() && is_chmod_flag(&args[idx]) {
        let a = args[idx].as_str();
        idx += 1;
        if a == "--" {
            break;
        } else if a == "--recursive" {
            recursive = true;
        } else if a == "--verbose" {
            verbose = true;
        } else if a == "--silent" || a == "--quiet" {
            silent = true;
        } else {
            for ch in a.chars().skip(1) {
                match ch {
                    'R' => recursive = true,
                    'v' => verbose = true,
                    'f' => silent = true,
                    'c' => verbose = true,
                    _ => {}
                }
            }
        }
    }

    if args.len().saturating_sub(idx) < 2 {
        return fs_err("chmod: missing operand (usage: chmod [-R] <mode> <path...>)");
    }

    let mode_spec = args[idx].as_str();
    let paths = &args[idx + 1..];
    let mut out: ShellOut = Vec::new();
    let mut exit_code = 0i32;

    for raw in paths {
        let root_abs = resolve_symlink_path(&ctx.resolve_path(raw));
        let mut targets = Vec::new();
        if recursive {
            collect_recursive_targets(&root_abs, 0, &mut targets);
        } else {
            targets.push(root_abs);
        }

        for target in targets {
            let is_dir = stat_entry(&target, true).map(|e| e.kind) == Some(EntryKind::Dir);
            let cur_mode = auth::get_perms(&target).mode;
            let new_mode = match apply_chmod_spec(mode_spec, cur_mode, is_dir) {
                Ok(m) => m,
                Err(e) => return fs_err(format!("chmod: invalid mode '{}': {}", mode_spec, e)),
            };
            match auth::chmod(&target, new_mode) {
                Ok(()) => {
                    let masked = new_mode & 0o7777;
                    let fmt_m = auth::format_mode(masked);
                    crate::serial_println!("[wmos] chmod ok path={} mode={:04o}", target, masked);
                    if verbose {
                        out.push((
                            format!("mode of '{}' changed to {:04o} ({})", target, masked, fmt_m),
                            color::TERM_GREEN,
                        ));
                    }
                }
                Err(e) => {
                    if !silent {
                        out.push((format!("chmod: {}: {}", target, e), color::DOT_RED));
                    }
                    exit_code = 1;
                }
            }
        }
    }

    CompatResult {
        lines: out,
        exit_code,
        action: ShellAction::None,
    }
}

fn cmd_chown(args: &[String], ctx: &ShellContext<'_>) -> CompatResult {
    let mut recursive = false;
    let mut verbose = false;
    let mut no_deref = false;
    let mut idx = 0usize;

    while idx < args.len() {
        let a = args[idx].as_str();
        if a == "--" {
            idx += 1;
            break;
        } else if a == "--recursive" {
            recursive = true;
            idx += 1;
        } else if a == "--verbose" {
            verbose = true;
            idx += 1;
        } else if a.starts_with('-') && a.len() > 1 {
            for ch in a.chars().skip(1) {
                match ch {
                    'R' => recursive = true,
                    'v' => verbose = true,
                    'h' => no_deref = true,
                    'f' | 'c' => {}
                    _ => return fs_err(format!("chown: invalid option -- '{}'", ch)),
                }
            }
            idx += 1;
        } else {
            break;
        }
    }

    let pos = &args[idx..];
    if pos.len() < 2 {
        return fs_err("chown: missing operand (usage: chown [user][:group] <path> | chown <uid> <gid> <path>)");
    }

    let users = auth::list_users();

    // Detect legacy 3-arg form: `chown <uid> <gid> <path...>`
    let (uid_opt, gid_opt, use_owner_gid, path_slice): (
        Option<u32>,
        Option<u32>,
        bool,
        &[String],
    ) = if pos.len() >= 3
        && !pos[0].contains(':')
        && pos[0].parse::<u32>().is_ok()
        && pos[1].parse::<u32>().is_ok()
        && stat_entry(&ctx.resolve_path(&pos[1]), false).is_none()
    {
        let u = pos[0].parse::<u32>().unwrap();
        let g = pos[1].parse::<u32>().unwrap();
        (Some(u), Some(g), false, &pos[2..])
    } else {
        let spec = pos[0].as_str();
        let (u_part, g_part, has_colon) = if let Some((u, g)) = spec.split_once(':') {
            (u, g, true)
        } else {
            (spec, "", false)
        };
        let u_val = if u_part.is_empty() {
            None
        } else {
            match resolve_uid_spec(u_part, &users) {
                Some(u) => Some(u),
                None => return fs_err(format!("chown: invalid user: '{}'", u_part)),
            }
        };
        let g_val = if g_part.is_empty() {
            None
        } else {
            match resolve_gid_spec(g_part, &users) {
                Some(g) => Some(g),
                None => return fs_err(format!("chown: invalid group: '{}'", g_part)),
            }
        };
        let inherit_owner_gid = has_colon && g_part.is_empty() && u_val.is_some();
        (u_val, g_val, inherit_owner_gid, &pos[1..])
    };

    if path_slice.is_empty() {
        return fs_err("chown: missing file operand");
    }

    let mut out: ShellOut = Vec::new();
    let mut exit_code = 0i32;

    for raw in path_slice {
        let root_abs = if no_deref {
            ctx.resolve_path(raw)
        } else {
            resolve_symlink_path(&ctx.resolve_path(raw))
        };
        let mut targets = Vec::new();
        if recursive {
            collect_recursive_targets(&root_abs, 0, &mut targets);
        } else {
            targets.push(root_abs);
        }

        for target in targets {
            let cur = auth::get_perms(&target);
            let final_uid = uid_opt.unwrap_or(cur.uid);
            let final_gid = if let Some(g) = gid_opt {
                g
            } else if use_owner_gid {
                users
                    .iter()
                    .find(|u| u.uid == final_uid)
                    .map(|u| u.gid)
                    .unwrap_or(final_uid)
            } else {
                cur.gid
            };

            match auth::chown(&target, final_uid, final_gid) {
                Ok(()) => {
                    crate::serial_println!(
                        "[wmos] chown ok path={} uid={} gid={}",
                        target,
                        final_uid,
                        final_gid
                    );
                    if verbose {
                        out.push((
                            format!(
                                "ownership of '{}' changed to {}:{}",
                                target, final_uid, final_gid
                            ),
                            color::TERM_GREEN,
                        ));
                    }
                }
                Err(e) => {
                    out.push((format!("chown: {}: {}", target, e), color::DOT_RED));
                    exit_code = 1;
                }
            }
        }
    }

    CompatResult {
        lines: out,
        exit_code,
        action: ShellAction::None,
    }
}

// ============================================================================
// 22-24. `mount`, `umount`, `sync`
// ============================================================================

fn cmd_mount(args: &[String]) -> CompatResult {
    if args.is_empty() || (args.len() == 1 && args[0] == "-l") {
        let disk_rw = if fs::is_disk_readonly() { "ro" } else { "rw" };
        let mut out: ShellOut = Vec::new();
        out.push((
            String::from("ramfs on / type ramfs (rw,relatime)"),
            color::TEXT_PRIMARY,
        ));
        if fs::is_disk_mounted() {
            out.push((
                format!("fat32 on /disk type fat32 ({},relatime)", disk_rw),
                color::TERM_GREEN,
            ));
        }
        if fs::is_usb_mounted() {
            out.push((
                format!("usb-fat32 on /usb type vfat ({},relatime)", disk_rw),
                color::TERM_CYAN,
            ));
        }
        if fs::is_ext4_mounted() {
            out.push((
                format!("ext4 on /ext4 type ext4 ({},relatime)", disk_rw),
                color::TERM_GREEN,
            ));
        }
        out.push((
            String::from("procfs on /proc type procfs (rw,nosuid,nodev,noexec,relatime)"),
            color::TEXT_MUTED,
        ));
        out.push((
            String::from("sysfs on /sys type sysfs (ro,nosuid,nodev,noexec,relatime)"),
            color::TEXT_MUTED,
        ));
        out.push((
            String::from("devfs on /dev type devtmpfs (rw,nosuid,relatime)"),
            color::TEXT_MUTED,
        ));
        return CompatResult::ok(out);
    }

    // Handle `-o remount,ro|rw` and target mount points (`/usb`, `/disk`, `/ext4`)
    let mut remount_ro: Option<bool> = None;
    let mut target: Option<&str> = None;
    let mut i = 0usize;
    while i < args.len() {
        let a = args[i].as_str();
        if a == "-o" {
            i += 1;
            if let Some(opts) = args.get(i) {
                for o in opts.split(',') {
                    if o == "ro" {
                        remount_ro = Some(true);
                    } else if o == "rw" {
                        remount_ro = Some(false);
                    }
                }
            }
        } else if a == "-t" {
            i += 1;
        } else if !a.starts_with('-') {
            target = Some(a);
        }
        i += 1;
    }

    if let Some(ro) = remount_ro {
        fs::set_disk_readonly(ro);
        return CompatResult::ok_line(
            format!(
                "remounted storage ({})",
                if ro { "read-only" } else { "read-write" }
            ),
            color::TERM_GREEN,
        );
    }

    match target.map(|s| s.trim_end_matches('/')) {
        Some("/usb") | Some("usb") => {
            let cnt = fs::mount_usb_fat32();
            if fs::is_usb_mounted() {
                CompatResult::ok_line(
                    format!("mounted usb-fat32 on /usb ({} files)", cnt),
                    color::TERM_GREEN,
                )
            } else {
                fs_err("mount: /usb: no USB FAT32 storage detected")
            }
        }
        Some("/disk") | Some("disk") => {
            let cnt = fs::mount_fat32_disk();
            if fs::is_disk_mounted() {
                CompatResult::ok_line(
                    format!("mounted fat32 on /disk ({} files)", cnt),
                    color::TERM_GREEN,
                )
            } else {
                fs_err("mount: /disk: no FAT32 partition detected")
            }
        }
        Some("/ext4") | Some("ext4") => {
            if let Some((info, cnt)) = fs::mount_ext4_disk() {
                CompatResult::ok_line(
                    format!(
                        "mounted ext4 ({}) on /ext4 ({} root entries)",
                        info.bus.name(),
                        cnt
                    ),
                    color::TERM_GREEN,
                )
            } else {
                fs_err("mount: /ext4: no ext4 filesystem detected")
            }
        }
        Some(other) => fs_err(format!("mount: {}: mount point not found", other)),
        None => fs_err("mount: missing mount point"),
    }
}

fn cmd_umount(args: &[String], ctx: &ShellContext<'_>) -> CompatResult {
    let target = args.iter().find(|a| !a.starts_with('-'));
    let Some(raw) = target else {
        return fs_err("umount: missing target");
    };
    let abs = ctx.resolve_path(raw);
    match abs.as_str() {
        "/usb" => {
            if fs::unmount_usb_fat32() {
                CompatResult::ok_line(
                    String::from("unmounted /usb (usb-fat32)"),
                    color::TERM_GREEN,
                )
            } else {
                fs_err("umount: /usb: not mounted")
            }
        }
        "/" | "/disk" | "/ext4" | "/proc" | "/sys" | "/dev" => {
            fs_err(format!("umount: {}: target is busy", abs))
        }
        _ => fs_err(format!("umount: {}: not mounted", abs)),
    }
}

fn cmd_sync() -> CompatResult {
    if fs::is_ext4_mounted() && !fs::is_disk_readonly() {
        let _ = fs::ext4_journal_commit_tx();
    }
    CompatResult::empty_ok()
}

// ============================================================================
// 25-27. `xattr`, `chflags`, `ditto`
// ============================================================================

fn parse_hex_bytes(s: &str) -> Option<Vec<u8>> {
    let cleaned: Vec<u8> = s
        .bytes()
        .filter(|b| !b.is_ascii_whitespace())
        .collect();
    if cleaned.len() % 2 != 0 {
        return None;
    }
    let hex_val = |b: u8| -> Option<u8> {
        match b {
            b'0'..=b'9' => Some(b - b'0'),
            b'a'..=b'f' => Some(b - b'a' + 10),
            b'A'..=b'F' => Some(b - b'A' + 10),
            _ => None,
        }
    };
    let mut out = Vec::with_capacity(cleaned.len() / 2);
    for chunk in cleaned.chunks_exact(2) {
        let hi = hex_val(chunk[0])?;
        let lo = hex_val(chunk[1])?;
        out.push((hi << 4) | lo);
    }
    Some(out)
}

fn format_xattr_value(bytes: &[u8], force_hex: bool) -> String {
    let printable = !force_hex
        && core::str::from_utf8(bytes).is_ok()
        && bytes
            .iter()
            .all(|&b| b == b'\t' || (0x20..=0x7E).contains(&b) || b >= 0x80);
    if printable {
        String::from(core::str::from_utf8(bytes).unwrap_or(""))
    } else {
        const HEX: &[u8; 16] = b"0123456789ABCDEF";
        let mut s = String::with_capacity(bytes.len() * 3);
        for (i, &b) in bytes.iter().enumerate() {
            if i > 0 {
                s.push(' ');
            }
            s.push(HEX[(b >> 4) as usize] as char);
            s.push(HEX[(b & 0x0F) as usize] as char);
        }
        s
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum XattrMode {
    List,
    Print,
    Write,
    Delete,
    Clear,
}

fn cmd_xattr(args: &[String], ctx: &ShellContext<'_>) -> CompatResult {
    let mut mode = XattrMode::List;
    let mut long_fmt = false;
    let mut hex_mode = false;
    let mut recursive = false;
    let mut no_follow = false;
    let mut pos: Vec<&str> = Vec::new();

    for a in args {
        if a.starts_with('-') && a.len() > 1 && pos.is_empty() {
            for ch in a.chars().skip(1) {
                match ch {
                    'l' => long_fmt = true,
                    'p' => mode = XattrMode::Print,
                    'w' => mode = XattrMode::Write,
                    'd' => mode = XattrMode::Delete,
                    'c' => mode = XattrMode::Clear,
                    'x' => hex_mode = true,
                    'r' => recursive = true,
                    's' => no_follow = true,
                    'v' => {}
                    _ => return fs_err(format!("xattr: invalid option -- '{}'", ch)),
                }
            }
        } else {
            pos.push(a.as_str());
        }
    }

    let (attr_name, attr_val, file_args): (Option<&str>, Option<&str>, &[&str]) = match mode {
        XattrMode::List | XattrMode::Clear => {
            if pos.is_empty() {
                return fs_err("xattr: missing file operand");
            }
            (None, None, &pos[..])
        }
        XattrMode::Print | XattrMode::Delete => {
            if pos.len() < 2 {
                return fs_err("xattr: missing attribute name or file operand");
            }
            (Some(pos[0]), None, &pos[1..])
        }
        XattrMode::Write => {
            if pos.len() < 3 {
                return fs_err("xattr: usage: xattr -w <attr_name> <attr_value> <file...>");
            }
            (Some(pos[0]), Some(pos[1]), &pos[2..])
        }
    };

    let mut out: ShellOut = Vec::new();
    let mut exit_code = 0i32;
    let multi = file_args.len() > 1 || recursive;

    for &raw in file_args {
        let resolved = if no_follow {
            ctx.resolve_path(raw)
        } else {
            resolve_symlink_path(&ctx.resolve_path(raw))
        };
        if stat_entry(&resolved, !no_follow).is_none() {
            out.push((
                format!("xattr: No such file: {}", raw),
                color::DOT_RED,
            ));
            exit_code = 1;
            continue;
        }

        let mut targets = Vec::new();
        if recursive {
            collect_recursive_targets(&resolved, 0, &mut targets);
        } else {
            targets.push(resolved);
        }

        for tgt in targets {
            match mode {
                XattrMode::List => {
                    for (k, v) in xattr_list_for(&tgt) {
                        let line = match (multi, long_fmt) {
                            (true, true) => format!("{}: {}: {}", tgt, k, format_xattr_value(&v, hex_mode)),
                            (false, true) => format!("{}: {}", k, format_xattr_value(&v, hex_mode)),
                            (true, false) => format!("{}: {}", tgt, k),
                            (false, false) => k,
                        };
                        out.push((line, color::TERM_CYAN));
                    }
                }
                XattrMode::Print => {
                    let an = attr_name.unwrap();
                    if let Some(val) = xattr_get_for(&tgt, an) {
                        let formatted = format_xattr_value(&val, hex_mode);
                        let line = if multi {
                            format!("{}: {}", tgt, formatted)
                        } else {
                            formatted
                        };
                        out.push((line, color::TEXT_PRIMARY));
                    } else {
                        out.push((
                            format!("xattr: {}: No such xattr: {}", tgt, an),
                            color::DOT_RED,
                        ));
                        exit_code = 1;
                    }
                }
                XattrMode::Write => {
                    let an = attr_name.unwrap();
                    let av = attr_val.unwrap();
                    let bytes = if hex_mode {
                        let Some(b) = parse_hex_bytes(av) else {
                            return fs_err("xattr: invalid hex byte string");
                        };
                        b
                    } else {
                        av.as_bytes().to_vec()
                    };
                    xattr_set_for(&tgt, an, bytes);
                }
                XattrMode::Delete => {
                    let an = attr_name.unwrap();
                    if !xattr_remove_for(&tgt, an) {
                        out.push((
                            format!("xattr: {}: No such xattr: {}", tgt, an),
                            color::DOT_RED,
                        ));
                        exit_code = 1;
                    }
                }
                XattrMode::Clear => {
                    xattr_clear_for(&tgt);
                }
            }
        }
    }

    CompatResult {
        lines: out,
        exit_code,
        action: ShellAction::None,
    }
}

fn cmd_chflags(args: &[String], ctx: &ShellContext<'_>) -> CompatResult {
    let mut recursive = false;
    let mut no_follow = false;
    let mut idx = 0usize;

    while idx < args.len() {
        let a = args[idx].as_str();
        if a == "--" {
            idx += 1;
            break;
        } else if a.starts_with('-') && a.len() > 1 {
            for ch in a.chars().skip(1) {
                match ch {
                    'R' => recursive = true,
                    'h' => no_follow = true,
                    'H' | 'L' | 'P' | 'v' => {}
                    _ => return fs_err(format!("chflags: invalid option -- '{}'", ch)),
                }
            }
            idx += 1;
        } else {
            break;
        }
    }

    if args.len().saturating_sub(idx) < 2 {
        return fs_err("chflags: usage: chflags [-R] <flags> <file...>");
    }

    let flag_spec = args[idx].as_str();
    let files = &args[idx + 1..];

    let mut set_mask = 0u32;
    let mut clear_mask = 0u32;
    let mut reset = false;

    for tok in flag_spec.split(',') {
        match tok {
            "hidden" => {
                set_mask |= FLAG_HIDDEN;
                clear_mask &= !FLAG_HIDDEN;
            }
            "nohidden" => {
                clear_mask |= FLAG_HIDDEN;
                set_mask &= !FLAG_HIDDEN;
            }
            "uchg" | "uimmutable" | "immutable" => {
                set_mask |= FLAG_UCHG;
                clear_mask &= !FLAG_UCHG;
            }
            "nouchg" | "nouimmutable" | "noimmutable" => {
                clear_mask |= FLAG_UCHG;
                set_mask &= !FLAG_UCHG;
            }
            "0" | "none" => {
                reset = true;
                set_mask = 0;
                clear_mask = 0;
            }
            other => {
                return fs_err(format!("chflags: invalid flag: {}", other));
            }
        }
    }

    let mut out: ShellOut = Vec::new();
    let mut exit_code = 0i32;

    for raw in files {
        let target_abs = if no_follow {
            ctx.resolve_path(raw)
        } else {
            resolve_symlink_path(&ctx.resolve_path(raw))
        };
        if stat_entry(&target_abs, !no_follow).is_none() {
            out.push((
                format!("chflags: {}: No such file or directory", raw),
                color::DOT_RED,
            ));
            exit_code = 1;
            continue;
        }

        let mut targets = Vec::new();
        if recursive {
            collect_recursive_targets(&target_abs, 0, &mut targets);
        } else {
            targets.push(target_abs);
        }

        for t in targets {
            let _ = set_flags_bits(&t, set_mask, clear_mask, reset);
        }
    }

    CompatResult {
        lines: out,
        exit_code,
        action: ShellAction::None,
    }
}

fn cmd_ditto(args: &[String], ctx: &ShellContext<'_>) -> CompatResult {
    let mut verbose = false;
    let mut pos: Vec<&str> = Vec::new();

    for a in args {
        if a.starts_with('-') && a.len() > 1 {
            for ch in a.chars().skip(1) {
                match ch {
                    'v' | 'V' => verbose = true,
                    'r' | 'k' | 'x' | 'c' => {}
                    _ => return fs_err(format!("ditto: invalid option -- '{}'", ch)),
                }
            }
        } else {
            pos.push(a.as_str());
        }
    }

    if pos.len() < 2 {
        return fs_err("ditto: usage: ditto [-v] <src...> <dst>");
    }

    let dst_raw = *pos.last().unwrap();
    let dst_abs = ctx.resolve_path(dst_raw);
    let srcs = &pos[..pos.len() - 1];
    let mut out: ShellOut = Vec::new();
    let mut exit_code = 0i32;

    for &src_raw in srcs {
        let src_abs = ctx.resolve_path(src_raw);
        let Some(src_ent) = stat_entry(&src_abs, false) else {
            out.push((
                format!("ditto: can't get real path for source '{}'", src_raw),
                color::DOT_RED,
            ));
            exit_code = 1;
            continue;
        };

        let res = match src_ent.kind {
            EntryKind::Dir => {
                // macOS ditto merges directory contents directly into dst_abs
                copy_dir_recursive(&src_abs, &dst_abs, true, verbose, 0, ctx, &mut out)
            }
            EntryKind::File | EntryKind::Symlink => {
                let final_dst =
                    if stat_entry(&dst_abs, true).map(|e| e.kind) == Some(EntryKind::Dir) {
                        join_abs(&dst_abs, leaf_name(&src_abs))
                    } else {
                        let par = parent_dir(&dst_abs);
                        if par != "/" {
                            let _ = fs::mkdir(par.trim_start_matches('/'));
                        }
                        dst_abs.clone()
                    };
                copy_file_with_opts(&src_abs, &final_dst, true, true, verbose, ctx, &mut out)
            }
            EntryKind::CharDev => Err("Cannot copy device node"),
        };

        if let Err(e) = res {
            out.push((format!("ditto: '{}': {}", src_raw, e), color::DOT_RED));
            exit_code = 1;
        }
    }

    CompatResult {
        lines: out,
        exit_code,
        action: ShellAction::None,
    }
}

// ============================================================================
// Self-Test (`fs_utils_v72_selftest`)
// ============================================================================

fn run_st(ctx: &mut ShellContext<'_>, prog: &str, args: &[&str]) -> CompatResult {
    let owned: Vec<String> = args.iter().map(|&s| String::from(s)).collect();
    dispatch(prog, &owned, None, ctx).unwrap_or_else(|| fs_err("dispatch returned None"))
}

fn joined_lines(res: &CompatResult) -> String {
    let mut out = String::new();
    for (i, (line, _)) in res.lines.iter().enumerate() {
        if i > 0 {
            out.push('\n');
        }
        out.push_str(line);
    }
    out
}

pub fn fs_utils_v72_selftest() -> bool {
    let mut cwd = String::from("/");
    let mut prev_cwd = String::from("/");
    let mut env = BTreeMap::new();
    env.insert(String::from("HOME"), String::from("/home/wmos"));
    env.insert(String::from("TMPDIR"), String::from("/tmp"));
    let mut aliases = BTreeMap::new();
    let history: Vec<String> = Vec::new();
    let mut dir_stack = Vec::new();
    let summary = BootSummary {
        limine_revision: 0,
        hhdm_offset: 0,
        memmap_entries: 0,
        total_ram_bytes: 128 * 1024 * 1024,
        usable_ram_bytes: 64 * 1024 * 1024,
        fb: FramebufferInfo {
            addr: core::ptr::null_mut(),
            width: 0,
            height: 0,
            pitch: 0,
            bpp: 32,
            red_mask_size: 8,
            red_mask_shift: 16,
            green_mask_size: 8,
            green_mask_shift: 8,
            blue_mask_size: 8,
            blue_mask_shift: 0,
        },
    };

    let mut ctx = ShellContext {
        cwd: &mut cwd,
        prev_cwd: &mut prev_cwd,
        env: &mut env,
        aliases: &mut aliases,
        history: &history,
        dir_stack: &mut dir_stack,
        last_exit_code: 0,
        active_ui: UiPluginId::MacOs,
        active_theme: Theme::Dark,
        summary: &summary,
    };

    // Start from a clean test root
    let _ = run_st(&mut ctx, "rm", &["-rf", "/tmp/.v72_fs"]);

    let passed = (|| -> bool {
        // 1. ls_find: mkdir -p, touch, ls -la, ls -lh /proc, find -name '*.txt' -type f
        if run_st(&mut ctx, "mkdir", &["-p", "/tmp/.v72_fs/sub/deep"]).exit_code != 0 {
            return false;
        }
        if run_st(
            &mut ctx,
            "touch",
            &[
                "/tmp/.v72_fs/alpha.txt",
                "/tmp/.v72_fs/sub/beta.txt",
                "/tmp/.v72_fs/.hidden",
            ],
        )
        .exit_code
            != 0
        {
            return false;
        }
        let ls_res = run_st(&mut ctx, "ls", &["-la", "/tmp/.v72_fs"]);
        let ls_txt = joined_lines(&ls_res);
        if ls_res.exit_code != 0
            || !ls_txt.contains(".hidden")
            || !ls_txt.contains("alpha.txt")
            || !ls_txt.contains("sub")
        {
            return false;
        }
        let proc_ls = run_st(&mut ctx, "ls", &["-lh", "/proc"]);
        let proc_txt = joined_lines(&proc_ls);
        if proc_ls.exit_code != 0 || !proc_txt.contains("version") || !proc_txt.contains("meminfo") {
            return false;
        }
        let find_res = run_st(
            &mut ctx,
            "find",
            &["/tmp/.v72_fs", "-name", "*.txt", "-type", "f"],
        );
        let find_txt = joined_lines(&find_res);
        if find_res.exit_code != 0
            || !find_txt.contains("/tmp/.v72_fs/alpha.txt")
            || !find_txt.contains("/tmp/.v72_fs/sub/beta.txt")
            || find_txt.contains(".hidden")
        {
            return false;
        }

        // 2. du_stat_file: du -sh, df -h, stat -c %s & -f %z, file ELF/PNG/JSON/text, basename/dirname/realpath/mktemp
        let note_payload = b"hello world\n";
        if fs::write("tmp/.v72_fs/note.txt", note_payload).is_err() {
            return false;
        }
        if fs::write("tmp/.v72_fs/sample.json", b"{\"wmos\":72,\"ok\":true}").is_err() {
            return false;
        }
        let mut elf_hdr = [0u8; 64];
        elf_hdr[0..4].copy_from_slice(b"\x7fELF");
        elf_hdr[4] = 2; // 64-bit
        elf_hdr[5] = 1; // LSB
        elf_hdr[6] = 1; // version
        elf_hdr[16] = 2; // ET_EXEC
        elf_hdr[18] = 0x3E; // EM_X86_64
        if fs::write("tmp/.v72_fs/demo.elf", &elf_hdr).is_err() {
            return false;
        }
        let mut png_hdr = [0u8; 28];
        png_hdr[0..8].copy_from_slice(b"\x89PNG\r\n\x1a\n");
        png_hdr[11] = 13;
        png_hdr[12..16].copy_from_slice(b"IHDR");
        png_hdr[16..20].copy_from_slice(&320u32.to_be_bytes());
        png_hdr[20..24].copy_from_slice(&240u32.to_be_bytes());
        if fs::write("tmp/.v72_fs/img.png", &png_hdr).is_err() {
            return false;
        }

        let du_res = run_st(&mut ctx, "du", &["-sh", "/tmp/.v72_fs"]);
        if du_res.exit_code != 0 || du_res.lines.is_empty() {
            return false;
        }
        let df_res = run_st(&mut ctx, "df", &["-h"]);
        let df_txt = joined_lines(&df_res);
        if df_res.exit_code != 0 || !df_txt.contains("ramfs") || !df_txt.contains("/proc") {
            return false;
        }
        let stat_gnu = run_st(&mut ctx, "stat", &["-c", "%s", "/tmp/.v72_fs/note.txt"]);
        let stat_bsd = run_st(&mut ctx, "stat", &["-f", "%z", "/tmp/.v72_fs/note.txt"]);
        if stat_gnu.exit_code != 0
            || stat_bsd.exit_code != 0
            || joined_lines(&stat_gnu).trim() != "12"
            || joined_lines(&stat_bsd).trim() != "12"
        {
            return false;
        }
        let f_elf = joined_lines(&run_st(&mut ctx, "file", &["-b", "/tmp/.v72_fs/demo.elf"]));
        let f_png = joined_lines(&run_st(&mut ctx, "file", &["-b", "/tmp/.v72_fs/img.png"]));
        let f_json = joined_lines(&run_st(&mut ctx, "file", &["-b", "/tmp/.v72_fs/sample.json"]));
        let f_txt = joined_lines(&run_st(&mut ctx, "file", &["-b", "/tmp/.v72_fs/note.txt"]));
        if !f_elf.contains("ELF")
            || !f_elf.contains("64-bit")
            || !f_png.contains("PNG")
            || !f_png.contains("320 x 240")
            || !f_json.contains("JSON")
            || !f_txt.contains("ASCII")
        {
            return false;
        }

        let bn = joined_lines(&run_st(&mut ctx, "basename", &["/tmp/.v72_fs/note.txt", ".txt"]));
        let dn = joined_lines(&run_st(&mut ctx, "dirname", &["/tmp/.v72_fs/note.txt"]));
        let rp = joined_lines(&run_st(&mut ctx, "realpath", &["/tmp/.v72_fs/sub/../note.txt"]));
        if bn != "note" || dn != "/tmp/.v72_fs" || rp != "/tmp/.v72_fs/note.txt" {
            return false;
        }
        let mt_res = run_st(&mut ctx, "mktemp", &["-p", "/tmp/.v72_fs", "v72_XXXXXX"]);
        let mt_path = joined_lines(&mt_res);
        if mt_res.exit_code != 0
            || !mt_path.starts_with("/tmp/.v72_fs/v72_")
            || stat_entry(&mt_path, false).is_none()
        {
            return false;
        }

        // 3. ln_xattr: ln -s, readlink -f, read through symlink, xattr -w/-p/-l/-d
        if run_st(&mut ctx, "ln", &["-s", "note.txt", "/tmp/.v72_fs/note_link"]).exit_code != 0 {
            return false;
        }
        let rl_raw = joined_lines(&run_st(&mut ctx, "readlink", &["/tmp/.v72_fs/note_link"]));
        let rl_full = joined_lines(&run_st(&mut ctx, "readlink", &["-f", "/tmp/.v72_fs/note_link"]));
        if rl_raw != "note.txt" || rl_full != "/tmp/.v72_fs/note.txt" {
            return false;
        }
        if ctx.read_file_string("/tmp/.v72_fs/note_link").as_deref() != Some("hello world\n") {
            return false;
        }
        if run_st(
            &mut ctx,
            "xattr",
            &["-w", "com.wmos.tag", "v72-ok", "/tmp/.v72_fs/note.txt"],
        )
        .exit_code
            != 0
        {
            return false;
        }
        let xp = run_st(&mut ctx, "xattr", &["-p", "com.wmos.tag", "/tmp/.v72_fs/note.txt"]);
        let xl = run_st(&mut ctx, "xattr", &["-l", "/tmp/.v72_fs/note.txt"]);
        if xp.exit_code != 0
            || joined_lines(&xp) != "v72-ok"
            || xl.exit_code != 0
            || !joined_lines(&xl).contains("com.wmos.tag: v72-ok")
        {
            return false;
        }
        if run_st(&mut ctx, "xattr", &["-d", "com.wmos.tag", "/tmp/.v72_fs/note.txt"]).exit_code != 0 {
            return false;
        }
        if run_st(&mut ctx, "xattr", &["-p", "com.wmos.tag", "/tmp/.v72_fs/note.txt"]).exit_code == 0 {
            return false;
        }
        if run_st(&mut ctx, "chflags", &["hidden,uchg", "/tmp/.v72_fs/note.txt"]).exit_code != 0 {
            return false;
        }
        if run_st(&mut ctx, "rm", &["/tmp/.v72_fs/note.txt"]).exit_code == 0 {
            return false;
        }
        if run_st(&mut ctx, "chflags", &["nohidden,nouchg", "/tmp/.v72_fs/note.txt"]).exit_code != 0 {
            return false;
        }
        let tree_res = run_st(&mut ctx, "tree", &["-L", "2", "/tmp/.v72_fs"]);
        if tree_res.exit_code != 0 || !joined_lines(&tree_res).contains("beta.txt") {
            return false;
        }
        let mnt_res = run_st(&mut ctx, "mount", &[]);
        if mnt_res.exit_code != 0 || !joined_lines(&mnt_res).contains("ramfs on /") {
            return false;
        }

        // 4. chmod_cp: chown (to active user so non-root owner can chmod), symbolic chmod u+x, octal chmod 644, cp -r, ditto, rm -rf missing=0
        let active = auth::current_user();
        let owner_spec = format!("{}:{}", active.uid, active.gid);
        if run_st(&mut ctx, "chown", &[&owner_spec, "/tmp/.v72_fs/note.txt"]).exit_code != 0 {
            return false;
        }
        if run_st(&mut ctx, "chmod", &["u+x", "/tmp/.v72_fs/note.txt"]).exit_code != 0 {
            return false;
        }
        if (auth::get_perms("/tmp/.v72_fs/note.txt").mode & 0o100) == 0 {
            return false;
        }
        if run_st(&mut ctx, "chmod", &["644", "/tmp/.v72_fs/note.txt"]).exit_code != 0 {
            return false;
        }
        if auth::get_perms("/tmp/.v72_fs/note.txt").mode != 0o644 {
            return false;
        }

        if run_st(&mut ctx, "cp", &["-r", "/tmp/.v72_fs/sub", "/tmp/.v72_fs/sub_copy"]).exit_code != 0 {
            return false;
        }
        if stat_entry("/tmp/.v72_fs/sub_copy/beta.txt", false).is_none() {
            return false;
        }

        if run_st(&mut ctx, "ditto", &["/tmp/.v72_fs/sub", "/tmp/.v72_fs/sub_ditto"]).exit_code != 0 {
            return false;
        }
        if stat_entry("/tmp/.v72_fs/sub_ditto/beta.txt", false).is_none() {
            return false;
        }

        let rm_missing = run_st(&mut ctx, "rm", &["-rf", "/tmp/.v72_fs/no_such_path_v72"]);
        if rm_missing.exit_code != 0 {
            return false;
        }

        true
    })();

    // Complete cleanup regardless of test outcome
    let cleanup_ok = run_st(&mut ctx, "rm", &["-rf", "/tmp/.v72_fs"]).exit_code == 0
        && stat_entry("/tmp/.v72_fs", false).is_none();

    if passed && cleanup_ok {
        crate::serial_println!(
            "[wmos] fs_utils_v72 selftest ok ls_find=ok du_stat_file=ok ln_xattr=ok chmod_cp=ok"
        );
        true
    } else {
        false
    }
}
