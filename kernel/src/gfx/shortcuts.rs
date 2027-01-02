use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::arch::asm;
use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicBool, Ordering};

use crate::arch::cpu;
use crate::fs;
use crate::gfx::color::{self, Color};
use crate::gfx::plugin::{APP_COUNT, TAB_LABELS};
use crate::gfx::wallpaper;
use crate::pkg;
use crate::serial_println;

#[derive(Clone, PartialEq, Eq)]
pub enum ShortcutTarget {
    BuiltinApp(usize),
    Package(String),
    File(String),
    Dir(String),
}

impl ShortcutTarget {
    pub fn kind_code(&self) -> &'static str {
        match self {
            Self::BuiltinApp(_) => "app",
            Self::Package(_) => "pkg",
            Self::File(_) => "file",
            Self::Dir(_) => "dir",
        }
    }

    pub fn value_str(&self) -> String {
        match self {
            Self::BuiltinApp(idx) => format!("{}", idx),
            Self::Package(id) => id.clone(),
            Self::File(path) => path.clone(),
            Self::Dir(path) => path.clone(),
        }
    }

    pub fn parse(kind: &str, val: &str) -> Option<Self> {
        match kind.trim() {
            "app" => val
                .trim()
                .parse::<usize>()
                .ok()
                .filter(|&i| i < APP_COUNT)
                .map(Self::BuiltinApp),
            "pkg" => Some(Self::Package(String::from(val.trim()))),
            "file" => Some(Self::File(String::from(val.trim().trim_start_matches('/')))),
            "dir" => Some(Self::Dir(String::from(val.trim().trim_start_matches('/')))),
            _ => None,
        }
    }
}

#[derive(Clone)]
pub struct DesktopShortcut {
    pub id: String,
    pub label: String,
    pub glyph: String,
    #[allow(dead_code)]
    pub color: Color,
    pub target: ShortcutTarget,
    pub is_builtin: bool,
    pub col: usize,
    pub row: usize,
}

struct ShortcutLock {
    locked: AtomicBool,
    inner: UnsafeCell<Vec<DesktopShortcut>>,
}

unsafe impl Sync for ShortcutLock {}

static SHORTCUTS: ShortcutLock = ShortcutLock {
    locked: AtomicBool::new(false),
    inner: UnsafeCell::new(Vec::new()),
};

struct IrqGuard<'a> {
    lock: &'a ShortcutLock,
    saved_if: bool,
}

impl<'a> IrqGuard<'a> {
    fn acquire(lock: &'a ShortcutLock) -> Self {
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
    fn list_mut(&mut self) -> &mut Vec<DesktopShortcut> {
        unsafe { &mut *self.lock.inner.get() }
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

fn sanitize_id(raw: &str) -> String {
    let mut out = String::new();
    for ch in raw.trim().chars() {
        let low = ch.to_ascii_lowercase();
        if low.is_ascii_alphanumeric() || low == '-' || low == '_' {
            out.push(low);
            if out.len() >= 20 {
                break;
            }
        }
    }
    if out.is_empty() {
        String::from("shortcut")
    } else {
        out
    }
}

fn appearance_for_target(target: &ShortcutTarget) -> (String, Color) {
    match target {
        ShortcutTarget::BuiltinApp(idx) => {
            let glyphs = ["MON", ">_", "DIR", "TXT", "+-=", "ART", "APP", "CFG", "IOT", "CHR"];
            let cols = [
                Color::rgb(34, 197, 94),
                Color::rgb(30, 41, 59),
                Color::rgb(59, 130, 246),
                Color::rgb(234, 179, 8),
                Color::rgb(249, 115, 22),
                Color::rgb(236, 72, 153),
                Color::rgb(37, 99, 235),
                Color::rgb(100, 116, 139),
                Color::rgb(14, 165, 233),
                Color::rgb(66, 133, 244),
            ];
            let i = (*idx).min(APP_COUNT - 1);
            (String::from(glyphs[i]), cols[i])
        }
        ShortcutTarget::Package(id) => match id.as_str() {
            "google-chrome" => (String::from("CHR"), Color::rgb(66, 133, 244)),
            "hello-cli" => (String::from("ELF"), Color::rgb(16, 185, 129)),
            "sysbench" => (String::from("BEN"), Color::rgb(14, 165, 233)),
            "worldclock" => (String::from("CLK"), Color::rgb(99, 102, 241)),
            "marknote" => (String::from("DOC"), Color::rgb(245, 158, 11)),
            "devtools" => (String::from("DEV"), Color::rgb(139, 92, 246)),
            "homedash" => (String::from("IOT"), Color::rgb(6, 182, 212)),
            "wmos-calc-pro" => (String::from("CLC"), Color::rgb(249, 115, 22)),
            "wmos-hex-inspect" => (String::from("HEX"), Color::rgb(139, 92, 246)),
            "wmos-net-bench" => (String::from("NET"), Color::rgb(14, 165, 233)),
            "wmos-sys-diag" => (String::from("DIA"), Color::rgb(16, 185, 129)),
            "wmos-md-viewer" => (String::from("MD"), Color::rgb(245, 158, 11)),
            "wmos-audio-tone" => (String::from("AUD"), Color::rgb(236, 72, 153)),
            _ => (String::from("APP"), Color::rgb(59, 130, 246)),
        },
        ShortcutTarget::Dir(path) => {
            if path == "disk" {
                (String::from("DSK"), Color::rgb(56, 189, 248))
            } else if path == ".Trash" {
                (String::from("TRH"), Color::rgb(100, 116, 139))
            } else if path.ends_with("Pictures") {
                (String::from("IMG"), Color::rgb(236, 72, 153))
            } else {
                (String::from("DIR"), color::TERM_AMBER)
            }
        }
        ShortcutTarget::File(path) => {
            if wallpaper::is_image_path(path) {
                (String::from("IMG"), Color::rgb(236, 72, 153))
            } else if path.ends_with(".elf") {
                (String::from("ELF"), color::DOT_GREEN)
            } else {
                (String::from("DOC"), Color::rgb(34, 197, 94))
            }
        }
    }
}

fn next_free_slot(items: &[DesktopShortcut], max_rows: usize) -> (usize, usize) {
    let rows = max_rows.max(4);
    for col in 0..8usize {
        for row in 0..rows {
            if !items.iter().any(|it| it.col == col && it.row == row) {
                return (col, row);
            }
        }
    }
    (0, items.len())
}

fn write_lnk_file(sc: &DesktopShortcut) {
    let path = format!("home/wmos/Desktop/{}.lnk", sc.id);
    let content = format!(
        "target={}:{}\nlabel={}\n",
        sc.target.kind_code(),
        sc.target.value_str(),
        sc.label
    );
    let _ = fs::write(&path, content.as_bytes());

    let exec_line = match &sc.target {
        ShortcutTarget::Package(pid) => format!("pkg run {}", pid),
        ShortcutTarget::BuiltinApp(idx) => {
            let names = [
                "monitor", "term", "finder", "notes", "calc", "paint", "store", "settings", "iot",
                "chrome", "qq", "media", "calendar",
            ];
            format!("open {}", names[(*idx).min(APP_COUNT - 1)])
        }
        ShortcutTarget::Dir(d) => format!("open {}", d),
        ShortcutTarget::File(f) => format!("open {}", f),
    };
    let desktop_content = format!(
        "[Desktop Entry]\nType=Application\nName={}\nExec={}\nWMOS-Target={}:{}\n",
        sc.label,
        exec_line,
        sc.target.kind_code(),
        sc.target.value_str()
    );
    let _ = fs::write(
        &format!("home/wmos/Desktop/{}.desktop", sc.id),
        desktop_content.as_bytes(),
    );
}

fn save_desk_cfg(items: &[DesktopShortcut]) {
    if !fs::is_disk_mounted() || fs::is_disk_readonly() {
        return;
    }
    let mut payload = String::new();
    for sc in items.iter().filter(|s| !s.is_builtin) {
        let line = format!(
            "{}|{}|{}|{}|{}|{}\n",
            sc.id,
            sc.target.kind_code(),
            sc.target.value_str(),
            sc.label.replace('|', "-"),
            sc.col,
            sc.row
        );
        payload.push_str(&line);
    }
    let _ = fs::write("/disk/desk.cfg", payload.as_bytes());
}

fn seed_builtin_icons(items: &mut Vec<DesktopShortcut>) {
    let builtins: [(&str, &str, ShortcutTarget, usize, usize); 4] = [
        ("disk", "WMOS Disk", ShortcutTarget::Dir(String::from("disk")), 0, 0),
        (
            "pictures",
            "Pictures",
            ShortcutTarget::Dir(String::from("home/wmos/Pictures")),
            0,
            1,
        ),
        ("store", "App Store", ShortcutTarget::BuiltinApp(6), 0, 2),
        ("trash", "Trash", ShortcutTarget::Dir(String::from(".Trash")), 0, 3),
    ];
    for (id, label, target, col, row) in builtins {
        let (glyph, col_rgb) = appearance_for_target(&target);
        items.push(DesktopShortcut {
            id: String::from(id),
            label: String::from(label),
            glyph,
            color: col_rgb,
            target,
            is_builtin: true,
            col,
            row,
        });
    }
}

fn find_store_live_app(spec: &str) -> Option<(String, String)> {
    let clean = spec.trim().trim_start_matches('/').trim_end_matches('/');
    let stripped = clean.strip_suffix(".wapp").unwrap_or(clean);
    if stripped.is_empty() {
        return None;
    }
    if let Some(rec) = pkg::store_live::list_installed_persistent()
        .into_iter()
        .find(|r| r.id.eq_ignore_ascii_case(stripped) || r.name.eq_ignore_ascii_case(stripped))
    {
        return Some((rec.id, rec.name));
    }
    pkg::store_live::catalog()
        .iter()
        .find(|c| c.id.eq_ignore_ascii_case(stripped) || c.name.eq_ignore_ascii_case(stripped))
        .map(|c| (String::from(c.id), String::from(c.name)))
}

/// Initializes desktop icons (4 built-in + persisted user shortcuts in `/disk/desk.cfg`).
pub fn init() {
    let mut user_restored = 0usize;
    {
        let mut g = IrqGuard::acquire(&SHORTCUTS);
        let list = g.list_mut();
        list.clear();
        seed_builtin_icons(list);

        if let Some(cfg) = fs::read_to_string("/disk/desk.cfg") {
            for raw_line in cfg.lines() {
                let line = raw_line.trim();
                if line.is_empty() {
                    continue;
                }
                let mut parts = line.split('|');
                let (Some(id), Some(kind), Some(val), Some(label), Some(cs), Some(rs)) = (
                    parts.next(),
                    parts.next(),
                    parts.next(),
                    parts.next(),
                    parts.next(),
                    parts.next(),
                ) else {
                    continue;
                };
                let Some(target) = ShortcutTarget::parse(kind, val) else {
                    continue;
                };
                if let ShortcutTarget::Package(ref pid) = target {
                    if !pkg::is_installed(pid)
                        && !pkg::store_live::is_installed(pid)
                        && find_store_live_app(pid).is_none()
                    {
                        continue;
                    }
                }
                let clean_id = sanitize_id(id);
                if list.iter().any(|it| it.id == clean_id) {
                    continue;
                }
                let (col, row) = match (cs.parse::<usize>(), rs.parse::<usize>()) {
                    (Ok(c), Ok(r)) if !list.iter().any(|it| it.col == c && it.row == r) => (c, r),
                    _ => next_free_slot(list, 8),
                };
                let (glyph, col_rgb) = appearance_for_target(&target);
                let sc = DesktopShortcut {
                    id: clean_id,
                    label: String::from(label),
                    glyph,
                    color: col_rgb,
                    target,
                    is_builtin: false,
                    col,
                    row,
                };
                write_lnk_file(&sc);
                list.push(sc);
                user_restored += 1;
            }
        }
    }

    serial_println!(
        "[wmos] shortcuts ok built_in=4 user={}",
        user_restored
    );
}

/// Returns a snapshot list of all desktop icons and shortcuts.
pub fn list() -> Vec<DesktopShortcut> {
    let mut g = IrqGuard::acquire(&SHORTCUTS);
    g.list_mut().clone()
}

/// Returns `true` if a user desktop shortcut exists for package `pkg_id`.
pub fn has_package_shortcut(pkg_id: &str) -> bool {
    let key = pkg_id.trim();
    let mut g = IrqGuard::acquire(&SHORTCUTS);
    g.list_mut().iter().any(|s| match s.target {
        ShortcutTarget::Package(ref pid) => pid.eq_ignore_ascii_case(key),
        _ => false,
    })
}

fn insert_user_shortcut(
    base_id: &str,
    label: String,
    target: ShortcutTarget,
) -> DesktopShortcut {
    let mut snapshot = Vec::new();
    let added = {
        let mut g = IrqGuard::acquire(&SHORTCUTS);
        let list = g.list_mut();
        let clean_id = sanitize_id(base_id);
        let existing_pos = list.iter().position(|s| {
            !s.is_builtin && (s.id == clean_id || s.target == target)
        });
        let (glyph, col_rgb) = appearance_for_target(&target);
        let sc = if let Some(pos) = existing_pos {
            let old = &list[pos];
            DesktopShortcut {
                id: old.id.clone(),
                label,
                glyph,
                color: col_rgb,
                target,
                is_builtin: false,
                col: old.col,
                row: old.row,
            }
        } else {
            let mut uid = clean_id;
            if list.iter().any(|s| s.id == uid) {
                uid = format!("u_{}", uid);
            }
            let (col, row) = next_free_slot(list, 8);
            DesktopShortcut {
                id: uid,
                label,
                glyph,
                color: col_rgb,
                target,
                is_builtin: false,
                col,
                row,
            }
        };
        if let Some(pos) = existing_pos {
            list[pos] = sc.clone();
        } else {
            list.push(sc.clone());
        }
        snapshot.clone_from(list);
        sc
    };
    write_lnk_file(&added);
    save_desk_cfg(&snapshot);
    serial_println!("[wmos] shortcut add {} -> {}", added.id, added.label);
    added
}

/// Creates a desktop shortcut for an installed `.app` package or signed `.wapp` catalog app.
pub fn add_package(pkg_id: &str, label_opt: Option<&str>) -> Result<DesktopShortcut, &'static str> {
    let inst = pkg::installed();
    let clean = pkg_id
        .trim()
        .trim_start_matches('/')
        .strip_prefix("Applications/")
        .unwrap_or_else(|| pkg_id.trim().trim_start_matches('/'))
        .trim_end_matches('/');
    let resolved = inst
        .into_iter()
        .find(|p| {
            p.id.eq_ignore_ascii_case(clean)
                || p.bundle_name.eq_ignore_ascii_case(clean)
                || p.bundle_name
                    .strip_suffix(".app")
                    .map_or(false, |b| b.eq_ignore_ascii_case(clean))
        })
        .map(|p| (p.id, p.display_name))
        .or_else(|| find_store_live_app(clean))
        .ok_or("Package not installed (install via App Store or 'brew install' first)")?;

    let (resolved_id, default_label) = resolved;
    let label = label_opt
        .map(|s| String::from(s.trim()))
        .filter(|s| !s.is_empty())
        .unwrap_or(default_label);
    Ok(insert_user_shortcut(
        &resolved_id,
        label,
        ShortcutTarget::Package(resolved_id.clone()),
    ))
}

fn match_builtin_app(spec: &str) -> Option<(usize, &'static str)> {
    let low = spec.trim().to_ascii_lowercase();
    match low.as_str() {
        "monitor" | "sys" | "info" => Some((0, "Monitor")),
        "term" | "terminal" => Some((1, "Terminal")),
        "finder" | "files" => Some((2, "Finder")),
        "notes" | "notepad" | "textedit" => Some((3, "TextEdit")),
        "calc" | "calculator" => Some((4, "Calculator")),
        "paint" => Some((5, "Paint")),
        "store" | "appstore" => Some((6, "App Store")),
        "settings" | "prefs" => Some((7, "Settings")),
        "iot" | "hub" => Some((8, "IoT Hub")),
        _ => None,
    }
}

/// Creates a desktop shortcut from a package ID, built-in app name, directory, or file path.
pub fn add_target(spec: &str, label_opt: Option<&str>) -> Result<DesktopShortcut, &'static str> {
    let clean = spec.trim().trim_start_matches('/');
    if clean.is_empty() {
        return Err("Missing shortcut target");
    }
    if pkg::is_installed(clean)
        || pkg::store_live::is_installed(clean)
        || find_store_live_app(clean).is_some()
    {
        return add_package(clean, label_opt);
    }
    if clean.starts_with("Applications/") {
        if let Some(pkg_part) = clean.strip_prefix("Applications/") {
            if pkg::is_installed(pkg_part) {
                return add_package(pkg_part, label_opt);
            }
        }
    }
    if let Some((idx, def_label)) = match_builtin_app(clean) {
        let lbl = label_opt
            .map(|s| String::from(s.trim()))
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| String::from(def_label));
        return Ok(insert_user_shortcut(
            TAB_LABELS[idx],
            lbl,
            ShortcutTarget::BuiltinApp(idx),
        ));
    }
    if fs::is_dir(clean) {
        let leaf = clean.rsplit('/').next().unwrap_or(clean);
        let lbl = label_opt
            .map(|s| String::from(s.trim()))
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| String::from(leaf));
        return Ok(insert_user_shortcut(
            leaf,
            lbl,
            ShortcutTarget::Dir(String::from(clean)),
        ));
    }
    if fs::read(clean).is_some() {
        let leaf = clean.rsplit('/').next().unwrap_or(clean);
        let base_id = leaf.split('.').next().unwrap_or(leaf);
        let lbl = label_opt
            .map(|s| String::from(s.trim()))
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| String::from(leaf));
        return Ok(insert_user_shortcut(
            base_id,
            lbl,
            ShortcutTarget::File(String::from(clean)),
        ));
    }
    Err("Target not found (install package first or pass app/file/dir)")
}

/// Removes a user-created desktop shortcut (refuses built-in desktop icons).
pub fn remove(id_or_label: &str) -> Result<(), &'static str> {
    let key = id_or_label.trim();
    let mut snapshot = Vec::new();
    let removed_id = {
        let mut g = IrqGuard::acquire(&SHORTCUTS);
        let list = g.list_mut();
        let pos = list
            .iter()
            .position(|s| s.id.eq_ignore_ascii_case(key) || s.label.eq_ignore_ascii_case(key))
            .ok_or("Desktop shortcut not found")?;
        if list[pos].is_builtin {
            return Err("Cannot remove built-in desktop icon");
        }
        let sc = list.remove(pos);
        snapshot.clone_from(list);
        sc.id
    };
    let _ = fs::remove(&format!("home/wmos/Desktop/{}.lnk", removed_id));
    let _ = fs::remove(&format!("home/wmos/Desktop/{}.desktop", removed_id));
    save_desk_cfg(&snapshot);
    serial_println!("[wmos] shortcut remove {}", removed_id);
    Ok(())
}

/// Removes any non-builtin desktop shortcuts targeting package `pkg_id`, returning `true` if removed.
pub fn remove_by_target_pkg(pkg_id: &str) -> bool {
    let key = pkg_id.trim();
    let mut removed_ids = Vec::new();
    let mut snapshot = Vec::new();
    {
        let mut g = IrqGuard::acquire(&SHORTCUTS);
        let list = g.list_mut();
        list.retain(|s| {
            let match_pkg = !s.is_builtin
                && matches!(s.target, ShortcutTarget::Package(ref pid) if pid.eq_ignore_ascii_case(key));
            if match_pkg {
                removed_ids.push(s.id.clone());
                false
            } else {
                true
            }
        });
        if !removed_ids.is_empty() {
            snapshot.clone_from(list);
        }
    }
    for id in &removed_ids {
        let _ = fs::remove(&format!("home/wmos/Desktop/{}.lnk", id));
        let _ = fs::remove(&format!("home/wmos/Desktop/{}.desktop", id));
        serial_println!("[wmos] shortcut remove {}", id);
    }
    if !removed_ids.is_empty() {
        save_desk_cfg(&snapshot);
        true
    } else {
        false
    }
}

/// Removes any desktop shortcuts linked to package `pkg_id` when that package is uninstalled.
pub fn remove_for_package(pkg_id: &str) {
    let _ = remove_by_target_pkg(pkg_id);
}

/// Moves a desktop icon to grid cell `(new_col, new_row)` if unoccupied.
pub fn move_icon(id: &str, new_col: usize, new_row: usize) {
    let mut snapshot = Vec::new();
    let mut changed = false;
    {
        let mut g = IrqGuard::acquire(&SHORTCUTS);
        let list = g.list_mut();
        let occupied = list
            .iter()
            .any(|s| s.id != id && s.col == new_col && s.row == new_row);
        if !occupied {
            if let Some(sc) = list.iter_mut().find(|s| s.id == id) {
                if sc.col != new_col || sc.row != new_row {
                    sc.col = new_col;
                    sc.row = new_row;
                    changed = true;
                    snapshot.clone_from(list);
                }
            }
        }
    }
    if changed {
        save_desk_cfg(&snapshot);
    }
}

/// Re-packs all desktop icons sequentially into grid columns up to `max_rows`.
pub fn clean_up_grid(max_rows: usize) {
    let rows = max_rows.max(4);
    let mut snapshot = Vec::new();
    {
        let mut g = IrqGuard::acquire(&SHORTCUTS);
        let list = g.list_mut();
        for (i, sc) in list.iter_mut().enumerate() {
            sc.col = i / rows;
            sc.row = i % rows;
        }
        snapshot.clone_from(list);
    }
    save_desk_cfg(&snapshot);
}

/// Parses a `/home/wmos/Desktop/*.lnk` file into a [`ShortcutTarget`].
pub fn parse_lnk_file(path: &str) -> Option<ShortcutTarget> {
    let txt = fs::read_to_string(path)?;
    for line in txt.lines() {
        if let Some(val) = line.trim().strip_prefix("target=") {
            if let Some((kind, target_val)) = val.split_once(':') {
                return ShortcutTarget::parse(kind, target_val);
            }
        }
    }
    None
}

/// Returns a localized display label for a desktop icon (`zh_CN` or `en_US`).
pub fn display_label(sc: &DesktopShortcut) -> String {
    if crate::gfx::i18n::is_zh() {
        match sc.id.as_str() {
            "disk" => return String::from("系统磁盘"),
            "pictures" => return String::from("图片壁纸"),
            "store" => return String::from("应用商店"),
            "trash" => return String::from("废纸篓"),
            _ => {}
        }
        if let ShortcutTarget::Package(ref pid) = sc.target {
            if let Some(spec) = pkg::catalog().iter().find(|s| s.id.eq_ignore_ascii_case(pid)) {
                return String::from(spec.display_name_zh);
            }
        }
    }
    sc.label.clone()
}

/// Parses a Linux `.desktop` entry file into `(display_name, ShortcutTarget)`.
pub fn parse_desktop_file(path: &str) -> Option<(String, ShortcutTarget)> {
    let txt = fs::read_to_string(path)?;
    let mut name_en = String::new();
    let mut name_zh = String::new();
    let mut exec_line = String::new();
    let mut wmos_target: Option<ShortcutTarget> = None;

    for line in txt.lines() {
        let t = line.trim();
        if let Some(v) = t.strip_prefix("Name[zh_CN]=") {
            name_zh = String::from(v.trim());
        } else if let Some(v) = t.strip_prefix("Name=") {
            name_en = String::from(v.trim());
        } else if let Some(v) = t.strip_prefix("Exec=") {
            exec_line = String::from(v.trim());
        } else if let Some(v) = t.strip_prefix("WMOS-Target=") {
            if let Some((kind, val)) = v.split_once(':') {
                wmos_target = ShortcutTarget::parse(kind, val);
            }
        }
    }

    let label = if crate::gfx::i18n::is_zh() && !name_zh.is_empty() {
        name_zh
    } else if !name_en.is_empty() {
        name_en
    } else {
        String::from(path)
    };

    if let Some(tgt) = wmos_target {
        return Some((label, tgt));
    }

    let e = exec_line.trim();
    if let Some(pkg_part) = e.strip_prefix("pkg run ") {
        return Some((label, ShortcutTarget::Package(String::from(pkg_part.trim()))));
    }
    if let Some(open_part) = e.strip_prefix("open ") {
        let arg = open_part.trim();
        if let Some((idx, _)) = match_builtin_app(arg) {
            return Some((label, ShortcutTarget::BuiltinApp(idx)));
        }
        return Some((label, ShortcutTarget::File(String::from(arg.trim_start_matches('/')))));
    }
    None
}

// ============================================================================
// v92.0.0 Visual Shortcuts Studio (`快捷指令编排器`)
// ============================================================================

/// Action block categories in a visual chained Shortcuts workflow.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShortcutBlockKind {
    FetchRead,
    TransformSummarize,
    WriteNote,
    NotifySetting,
}

impl ShortcutBlockKind {
    pub const fn label(self) -> &'static str {
        match self {
            Self::FetchRead => "Fetch / Read",
            Self::TransformSummarize => "Transform / Summarize",
            Self::WriteNote => "Write Note",
            Self::NotifySetting => "Notify / Setting",
        }
    }

    pub const fn accent(self) -> Color {
        match self {
            Self::FetchRead => Color::rgb(0x0A, 0x84, 0xFF),
            Self::TransformSummarize => Color::rgb(0xBF, 0x5A, 0xF2),
            Self::WriteNote => Color::rgb(0xF5, 0x9E, 0x0B),
            Self::NotifySetting => Color::rgb(0x30, 0xD1, 0x58),
        }
    }
}

/// Live per-block execution status badge.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BlockRunStatus {
    Idle,
    Running,
    Ok,
    Skipped,
    Failed,
}

impl BlockRunStatus {
    pub const fn badge_text(self) -> &'static str {
        match self {
            Self::Idle => "IDLE",
            Self::Running => "RUN",
            Self::Ok => "OK",
            Self::Skipped => "SKIP",
            Self::Failed => "ERR",
        }
    }

    pub const fn color(self) -> Color {
        match self {
            Self::Idle => Color::rgb(100, 116, 139),
            Self::Running => Color::rgb(0x0A, 0x84, 0xFF),
            Self::Ok => Color::rgb(0x30, 0xD1, 0x58),
            Self::Skipped => Color::rgb(0xF5, 0x9E, 0x0B),
            Self::Failed => Color::rgb(0xFF, 0x45, 0x3A),
        }
    }
}

/// A single graphical action block inside a visual [`ShortcutWorkflow`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ShortcutBlock {
    pub id: u32,
    pub kind: ShortcutBlockKind,
    pub title: String,
    pub config: String,
    pub enabled: bool,
    pub status: BlockRunStatus,
    pub last_output: String,
}

/// Trace record captured for each step of a workflow execution.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ShortcutStepTrace {
    pub step_index: usize,
    pub block_id: u32,
    pub kind: ShortcutBlockKind,
    pub enabled: bool,
    pub status: BlockRunStatus,
    pub input_preview: String,
    pub output_preview: String,
}

/// Graphical chained action-block workflow studio engine & renderer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ShortcutWorkflow {
    pub id: String,
    pub name: String,
    pub blocks: Vec<ShortcutBlock>,
    pub traces: Vec<ShortcutStepTrace>,
    pub last_run_ok: bool,
    pub last_notification: Option<String>,
    next_block_id: u32,
}

fn preview_trunc(s: &str, max_chars: usize) -> String {
    let mut out = String::new();
    for (i, ch) in s.chars().enumerate() {
        if i >= max_chars {
            break;
        }
        out.push(if ch == '\n' || ch == '\r' { ' ' } else { ch });
    }
    out
}

impl ShortcutWorkflow {
    /// Creates an empty visual Shortcuts workflow.
    pub fn new(id: &str, name: &str) -> Self {
        Self {
            id: sanitize_id(id),
            name: String::from(name.trim()),
            blocks: Vec::new(),
            traces: Vec::new(),
            last_run_ok: false,
            last_notification: None,
            next_block_id: 1,
        }
    }

    /// Creates the default 4-step workflow: Fetch/Read -> Transform/Summarize -> Write Note -> Notify/Setting.
    pub fn default_note_summary_flow() -> Self {
        let mut wf = Self::new("daily-brief", "Daily Brief Pipeline");
        wf.add_block(ShortcutBlockKind::FetchRead, "Read Input", "clipboard_or_arg");
        wf.add_block(ShortcutBlockKind::TransformSummarize, "Summarize Lines", "summary");
        wf.add_block(ShortcutBlockKind::WriteNote, "Save Summary Note", "note:daily-brief.md");
        wf.add_block(ShortcutBlockKind::NotifySetting, "Notify Complete", "toast:Brief ready");
        wf
    }

    /// Appends a new action block to the chain and returns its block ID.
    pub fn add_block(&mut self, kind: ShortcutBlockKind, title: &str, config: &str) -> u32 {
        let id = self.next_block_id.max(1);
        self.next_block_id = id.saturating_add(1);
        self.blocks.push(ShortcutBlock {
            id,
            kind,
            title: String::from(title.trim()),
            config: String::from(config.trim()),
            enabled: true,
            status: BlockRunStatus::Idle,
            last_output: String::new(),
        });
        id
    }

    /// Removes block `id` from the workflow, returning `true` if removed.
    #[allow(dead_code)]
    pub fn remove_block(&mut self, id: u32) -> bool {
        let before = self.blocks.len();
        self.blocks.retain(|b| b.id != id);
        self.blocks.len() < before
    }

    /// Reorders a block from `from_idx` to `to_idx`.
    #[allow(dead_code)]
    pub fn move_block(&mut self, from_idx: usize, to_idx: usize) -> bool {
        if from_idx >= self.blocks.len() || to_idx >= self.blocks.len() || from_idx == to_idx {
            return false;
        }
        let item = self.blocks.remove(from_idx);
        self.blocks.insert(to_idx, item);
        true
    }

    /// Toggles enabled/disabled state for block `id`.
    #[allow(dead_code)]
    pub fn toggle_block(&mut self, id: u32) -> Option<bool> {
        let blk = self.blocks.iter_mut().find(|b| b.id == id)?;
        blk.enabled = !blk.enabled;
        if !blk.enabled {
            blk.status = BlockRunStatus::Skipped;
        } else {
            blk.status = BlockRunStatus::Idle;
        }
        Some(blk.enabled)
    }

    /// Executes the workflow sequentially, recording per-block status badges and step traces.
    pub fn execute_with_input(&mut self, initial_input: &str) -> &[ShortcutStepTrace] {
        self.traces.clear();
        self.last_notification = None;
        let mut payload = String::from(initial_input);
        let mut all_ok = true;

        for (step_index, blk) in self.blocks.iter_mut().enumerate() {
            let input_prev = preview_trunc(&payload, 48);
            if !blk.enabled {
                blk.status = BlockRunStatus::Skipped;
                blk.last_output = payload.clone();
                self.traces.push(ShortcutStepTrace {
                    step_index,
                    block_id: blk.id,
                    kind: blk.kind,
                    enabled: false,
                    status: BlockRunStatus::Skipped,
                    input_preview: input_prev.clone(),
                    output_preview: input_prev,
                });
                continue;
            }

            blk.status = BlockRunStatus::Running;
            let (next_payload, status) = match blk.kind {
                ShortcutBlockKind::FetchRead => {
                    if payload.trim().is_empty() && blk.config.starts_with('/') {
                        match fs::read_to_string(&blk.config) {
                            Some(txt) => (txt, BlockRunStatus::Ok),
                            None => (String::from("missing_source"), BlockRunStatus::Failed),
                        }
                    } else if payload.trim().is_empty() {
                        (blk.config.clone(), BlockRunStatus::Ok)
                    } else {
                        (payload.clone(), BlockRunStatus::Ok)
                    }
                }
                ShortcutBlockKind::TransformSummarize => {
                    let words = payload.split_whitespace().count();
                    let lines = payload.lines().count().max(usize::from(!payload.is_empty()));
                    let mode = blk.config.to_ascii_lowercase();
                    let out = if mode.contains("upper") {
                        payload.to_ascii_uppercase()
                    } else if mode.contains("trim") {
                        String::from(payload.trim())
                    } else {
                        let first = payload.lines().next().unwrap_or("").trim();
                        format!("[{} lines, {} words] {}", lines, words, first)
                    };
                    (out, BlockRunStatus::Ok)
                }
                ShortcutBlockKind::WriteNote => {
                    let tag = blk
                        .config
                        .strip_prefix("note:")
                        .unwrap_or(blk.config.as_str())
                        .trim();
                    let note_out = format!("NOTE({}): {}", tag, payload);
                    (note_out, BlockRunStatus::Ok)
                }
                ShortcutBlockKind::NotifySetting => {
                    let prefix = blk
                        .config
                        .strip_prefix("toast:")
                        .unwrap_or(blk.config.as_str())
                        .trim();
                    let msg = format!("{}: {}", prefix, preview_trunc(&payload, 40));
                    self.last_notification = Some(msg.clone());
                    (msg, BlockRunStatus::Ok)
                }
            };

            if status == BlockRunStatus::Failed {
                all_ok = false;
            }
            blk.status = status;
            blk.last_output = next_payload.clone();
            let out_prev = preview_trunc(&next_payload, 48);
            self.traces.push(ShortcutStepTrace {
                step_index,
                block_id: blk.id,
                kind: blk.kind,
                enabled: true,
                status,
                input_preview: input_prev,
                output_preview: out_prev,
            });
            payload = next_payload;
        }

        self.last_run_ok = all_ok;
        &self.traces
    }

    /// Renders the visual chained action-block workflow studio with connectors & status badges.
    pub fn draw_workflow_studio(
        &self,
        fb: &mut crate::gfx::fb::Framebuffer,
        x: usize,
        y: usize,
        w: usize,
        h: usize,
        pal: crate::gfx::color::ThemePalette,
    ) {
        if w < 180 || h < 120 {
            return;
        }
        let is_light = pal.win_bg.r > 180;
        let card_bg = if is_light {
            Color::rgb(255, 255, 255)
        } else {
            Color::rgb(32, 36, 46)
        };
        let border_col = if is_light {
            Color::rgb(214, 220, 230)
        } else {
            Color::rgb(64, 72, 92)
        };

        fb.draw_str_clipped(x + 8, y + 4, w.saturating_sub(16), &self.name, pal.text_primary, None);

        let block_h = 46usize;
        let gap = 14usize;
        let mut cy = y + 26;
        let card_w = w.saturating_sub(16);
        let cx = x + 8;

        for (idx, blk) in self.blocks.iter().enumerate() {
            if cy + block_h > y + h {
                break;
            }
            let accent = if blk.enabled {
                blk.kind.accent()
            } else {
                Color::rgb(120, 128, 142)
            };
            fb.fill_rounded_rect_alpha(cx, cy, card_w, block_h, 10, card_bg, if blk.enabled { 240 } else { 140 });
            fb.draw_rounded_rect_outline_alpha(cx, cy, card_w, block_h, 10, border_col, 190);
            fb.fill_rounded_rect_alpha(cx + 6, cy + 8, 6, block_h - 16, 3, accent, 240);

            let header = format!("{}. {}", idx + 1, blk.title);
            fb.draw_str_clipped(
                cx + 18,
                cy + 7,
                card_w.saturating_sub(96),
                &header,
                if blk.enabled { pal.text_primary } else { pal.text_muted },
                None,
            );
            fb.draw_str_clipped(
                cx + 18,
                cy + 25,
                card_w.saturating_sub(96),
                blk.kind.label(),
                pal.text_muted,
                None,
            );

            // Live status pill badge on the right edge.
            let pill_w = 48usize;
            let pill_h = 18usize;
            let px = (cx + card_w).saturating_sub(pill_w + 10);
            let py = cy + 14;
            let scol = blk.status.color();
            fb.fill_rounded_rect_alpha(px, py, pill_w, pill_h, 9, scol, 230);
            fb.draw_str_centered(px, py + 2, pill_w, blk.status.badge_text(), Color::rgb(255, 255, 255), None);

            // Downward connector arrow to next block.
            if idx + 1 < self.blocks.len() && cy + block_h + gap <= y + h {
                let mid_x = (cx + card_w / 2) as i64;
                let ay0 = (cy + block_h) as i64;
                let ay1 = (cy + block_h + gap - 2) as i64;
                fb.draw_line_aa(mid_x, ay0, mid_x, ay1, 14, accent, 200);
                fb.fill_triangle_aa(
                    (mid_x * 16, (ay1 + 2) * 16),
                    ((mid_x - 4) * 16, (ay1 - 4) * 16),
                    ((mid_x + 4) * 16, (ay1 - 4) * 16),
                    accent,
                    220,
                );
            }
            cy += block_h + gap;
        }
    }
}
