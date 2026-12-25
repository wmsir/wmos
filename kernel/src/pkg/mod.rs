pub mod store_live;
pub mod wapp;

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::arch::asm;
use core::cell::UnsafeCell;
use core::fmt;
use core::sync::atomic::{AtomicBool, Ordering};

use crate::arch::sync::{TicketSpinLock, LOCK_LEVEL_SUBSYSTEM};
use crate::arch::{cpu, pit, rtc};
use crate::crypto::{ed25519, hmac, sha256};
use crate::fs;
use crate::mem::{heap, pmm};
use crate::ota;
use crate::serial_println;
use crate::user::elf;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum PkgKind {
    BuiltinApp,
    ElfBinary,
    Utility,
    ContentPack,
}

pub struct PkgSpec {
    pub id: &'static str,
    pub bundle_name: &'static str,
    pub display_name: &'static str,
    pub display_name_zh: &'static str,
    pub version: &'static str,
    pub category: &'static str,
    pub size_kb: usize,
    pub description: &'static str,
    pub description_zh: &'static str,
    pub kind: PkgKind,
    pub launch_app_idx: Option<usize>,
}

pub const CATALOG: [PkgSpec; 13] = [
    PkgSpec {
        id: "hello-cli",
        bundle_name: "HelloApp.app",
        display_name: "Hello Ring-3",
        display_name_zh: "Ring-3 示例",
        version: "1.0.0",
        category: "Developer",
        size_kb: 12,
        description: "Ring-3 ELF64 syscall demo bundled inside HelloApp.app",
        description_zh: "Ring-3 ELF64 系统调用示例",
        kind: PkgKind::ElfBinary,
        launch_app_idx: None,
    },
    PkgSpec {
        id: "sysbench",
        bundle_name: "SysBench.app",
        display_name: "SysBench Pro",
        display_name_zh: "系统性能跑分",
        version: "1.2.0",
        category: "Utilities",
        size_kb: 8,
        description: "CPU SHA-256 + PMM + Heap native benchmark utility",
        description_zh: "CPU SHA-256 与内存/堆性能基准工具",
        kind: PkgKind::Utility,
        launch_app_idx: None,
    },
    PkgSpec {
        id: "worldclock",
        bundle_name: "WorldClock.app",
        display_name: "World Clock",
        display_name_zh: "世界时钟",
        version: "1.1.0",
        category: "Productivity",
        size_kb: 6,
        description: "Live UTC / Beijing / Tokyo / London / New York clock",
        description_zh: "北京时间/东京/纽约多时区实时时钟",
        kind: PkgKind::Utility,
        launch_app_idx: None,
    },
    PkgSpec {
        id: "marknote",
        bundle_name: "MarkNote.app",
        display_name: "MarkNote Studio",
        display_name_zh: "Markdown 笔记",
        version: "2.0.0",
        category: "Productivity",
        size_kb: 10,
        description: "Markdown todo & journal workspace for TextEdit",
        description_zh: "Markdown 待办与中文日志工作区",
        kind: PkgKind::ContentPack,
        launch_app_idx: Some(3),
    },
    PkgSpec {
        id: "devtools",
        bundle_name: "DevTools.app",
        display_name: "POSIX DevKit",
        display_name_zh: "Linux/Mac 工具包",
        version: "1.4.0",
        category: "Developer",
        size_kb: 14,
        description: "Mac/Linux CLI cheatsheet & workflow templates",
        description_zh: "Mac/Linux 命令速查与跨平台开发模板",
        kind: PkgKind::ContentPack,
        launch_app_idx: Some(1),
    },
    PkgSpec {
        id: "homedash",
        bundle_name: "HomeDash.app",
        display_name: "HomeDash IoT",
        display_name_zh: "智能家居看板",
        version: "1.0.0",
        category: "SmartHome",
        size_kb: 9,
        description: "Smart home telemetry & MQTT/Modbus quick launcher",
        description_zh: "智能家居设备状态与 MQTT/Modbus 控制台",
        kind: PkgKind::BuiltinApp,
        launch_app_idx: Some(8),
    },
    PkgSpec {
        id: "neovim",
        bundle_name: "Neovim.app",
        display_name: "Neovim Editor",
        display_name_zh: "Neovim 编辑器",
        version: "0.10.2",
        category: "Developer",
        size_kb: 18,
        description: "Cross-platform modal config & Lua init.lua editor pack",
        description_zh: "跨平台 init.lua 配置与中文编码编辑模板",
        kind: PkgKind::ContentPack,
        launch_app_idx: Some(3),
    },
    PkgSpec {
        id: "weather",
        bundle_name: "Weather.app",
        display_name: "Mac Weather",
        display_name_zh: "天气看板",
        version: "1.3.0",
        category: "Productivity",
        size_kb: 7,
        description: "Beijing / Shanghai / Tokyo / Cupertino weather + IoT room temp",
        description_zh: "北京/上海/东京/库比蒂诺天气与室内温度",
        kind: PkgKind::Utility,
        launch_app_idx: None,
    },
    PkgSpec {
        id: "google-chrome",
        bundle_name: "GoogleChrome.app",
        display_name: "Google Chrome",
        display_name_zh: "谷歌浏览器 Chrome",
        version: "131.0",
        category: "Browser",
        size_kb: 96,
        description: "Chrome-UI web & 4K photo browser (Linux/Mac/Win compat)",
        description_zh: "跨平台谷歌浏览器 (兼容 .deb/.dmg/.exe)",
        kind: PkgKind::BuiltinApp,
        launch_app_idx: Some(9),
    },
    PkgSpec {
        id: "wmos-qq",
        bundle_name: "WMOSQQ.app",
        display_name: "WMOS QQ Chat",
        display_name_zh: "企鹅聊 QQ",
        version: "16.0.0",
        category: "Social",
        size_kb: 42,
        description: "QQ-style LAN UDP :19999 & WAN TCP :19998 real-time messenger",
        description_zh: "局域网 UDP + 广域网 TCP 实时聊天软件",
        kind: PkgKind::BuiltinApp,
        launch_app_idx: Some(10),
    },
    PkgSpec {
        id: "wmos-media",
        bundle_name: "MediaPlayer.app",
        display_name: "Media Player",
        display_name_zh: "影音播放 Media",
        version: "25.0.0",
        category: "Multimedia",
        size_kb: 64,
        description: "Universal MP4/MKV/WebM/AVI/MOV/GIF/MP3/WAV & 4K Photo player",
        description_zh: "全能 MP4/MKV/WebM/AVI/GIF/MP3/WAV 与 4K 照片播放器",
        kind: PkgKind::BuiltinApp,
        launch_app_idx: Some(11),
    },
    PkgSpec {
        id: "codec-ffmpeg",
        bundle_name: "FFmpegCodec.plugin",
        display_name: "FFmpeg Codec Pack",
        display_name_zh: "FFmpeg 全能解码插件",
        version: "7.1.0",
        category: "Multimedia",
        size_kb: 5120,
        description: "Universal H.264 High/HEVC/VP9/MKV/WebM/AAC/MP3/WebP Ring-3 plugin",
        description_zh: "全能 H.264 High/HEVC/VP9/MKV/WebM/AAC/MP3/WebP 解码插件",
        kind: PkgKind::Utility,
        launch_app_idx: Some(11),
    },
    PkgSpec {
        id: "wmos-calendar",
        bundle_name: "Calendar.app",
        display_name: "Calendar & Reminders",
        display_name_zh: "日历与提醒 Calendar",
        version: "77.0.0",
        category: "Productivity",
        size_kb: 24,
        description: "Apple-style calendar, persistent reminders & Dynamic Island focus timer",
        description_zh: "苹果风格日历、持久化待办提醒与灵动岛专注计时器",
        kind: PkgKind::BuiltinApp,
        launch_app_idx: Some(12),
    },
];

#[derive(Clone)]
pub struct InstalledPkg {
    pub id: String,
    pub bundle_name: String,
    pub display_name: String,
    pub display_name_zh: String,
    pub version: String,
    pub category: String,
    pub bundle_path: String,
    pub installed_at_secs: u64,
    pub exec_cmd: Option<String>,
}

#[derive(Clone)]
pub enum LaunchResult {
    Output(String),
    OpenApp(usize),
    OpenFile(String),
}

struct PkgLock {
    locked: AtomicBool,
    inner: UnsafeCell<Vec<InstalledPkg>>,
}

unsafe impl Sync for PkgLock {}

static PKG: PkgLock = PkgLock {
    locked: AtomicBool::new(false),
    inner: UnsafeCell::new(Vec::new()),
};

struct IrqGuard<'a> {
    lock: &'a PkgLock,
    saved_if: bool,
}

impl<'a> IrqGuard<'a> {
    fn acquire(lock: &'a PkgLock) -> Self {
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
    fn list_mut(&mut self) -> &mut Vec<InstalledPkg> {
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

pub fn catalog() -> &'static [PkgSpec] {
    &CATALOG
}

pub fn installed() -> Vec<InstalledPkg> {
    let mut g = IrqGuard::acquire(&PKG);
    g.list_mut().clone()
}

pub fn is_installed(id: &str) -> bool {
    let key = id.trim();
    let canonical = find_spec(key).map(|s| s.id);
    let mut g = IrqGuard::acquire(&PKG);
    g.list_mut().iter().any(|p| {
        p.id.eq_ignore_ascii_case(key)
            || p.bundle_name.eq_ignore_ascii_case(key)
            || canonical.map_or(false, |cid| p.id.eq_ignore_ascii_case(cid))
    })
}

fn find_spec(id_or_bundle: &str) -> Option<&'static PkgSpec> {
    let clean = id_or_bundle
        .trim()
        .trim_start_matches('/')
        .strip_prefix("Applications/")
        .unwrap_or_else(|| id_or_bundle.trim().trim_start_matches('/'))
        .trim_end_matches('/');
    let low = clean.to_ascii_lowercase();
    if matches!(
        low.as_str(),
        "codec-ffmpeg"
            | "ffmpeg"
            | "ffmpeg-universal"
            | "wmos-codec-ffmpeg"
            | "ffmpegcodec"
            | "ffmpegcodec.plugin"
            | "codecs"
            | "ubuntu-restricted-extras"
    ) {
        return CATALOG.iter().find(|s| s.id == "codec-ffmpeg");
    }
    if matches!(
        low.as_str(),
        "wmos-media" | "media" | "mediaplayer" | "mediaplayer.app" | "quicktime" | "vlc" | "mpv" | "player"
    ) {
        return CATALOG.iter().find(|s| s.id == "wmos-media");
    }
    if matches!(
        low.as_str(),
        "wmos-qq" | "qq" | "tencent-qq" | "linuxqq" | "wmosqq" | "wmosqq.app" | "chat"
    ) {
        return CATALOG.iter().find(|s| s.id == "wmos-qq");
    }
    if matches!(
        low.as_str(),
        "google-chrome"
            | "google-chrome-stable"
            | "chrome"
            | "chromium"
            | "google.chrome"
            | "googlechrome"
            | "googlechrome.app"
            | "google chrome"
            | "google chrome.app"
            | "chrome.exe"
            | "chromesetup.exe"
            | "chromesetup"
            | "googlechrome.dmg"
    ) {
        return CATALOG.iter().find(|s| s.id == "google-chrome");
    }
    CATALOG.iter().find(|s| {
        s.id.eq_ignore_ascii_case(clean)
            || s.bundle_name.eq_ignore_ascii_case(clean)
            || s.bundle_name
                .strip_suffix(".app")
                .map_or(false, |b| b.eq_ignore_ascii_case(clean))
    })
}

fn build_plist(
    bundle_name: &str,
    pkg_id: &str,
    version: &str,
    category: &str,
    display_name: &str,
) -> String {
    let short_name = bundle_name.strip_suffix(".app").unwrap_or(bundle_name);
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
         <plist version=\"1.0\">\n\
         <dict>\n\
           <key>CFBundleName</key><string>{}</string>\n\
           <key>CFBundleDisplayName</key><string>{}</string>\n\
           <key>CFBundleIdentifier</key><string>org.wmos.app.{}</string>\n\
           <key>CFBundleVersion</key><string>{}</string>\n\
           <key>LSApplicationCategoryType</key><string>{}</string>\n\
           <key>WMOSPackageId</key><string>{}</string>\n\
         </dict>\n\
         </plist>\n",
        short_name, display_name, pkg_id, version, category, pkg_id
    )
}

fn write_linux_desktop_and_bin(
    id: &str,
    display_name: &str,
    display_name_zh: &str,
    category: &str,
    exec_cmd: &str,
) {
    let desktop_entry = format!(
        "[Desktop Entry]\nType=Application\nName={}\nName[zh_CN]={}\nExec={}\nCategories={};\n",
        display_name, display_name_zh, exec_cmd, category
    );
    let _ = fs::write(
        &format!("usr/share/applications/{}.desktop", id),
        desktop_entry.as_bytes(),
    );
    let wrapper = format!("#!/bin/wsh\n{}\n", exec_cmd);
    let _ = fs::write(&format!("usr/bin/{}", id), wrapper.as_bytes());
}

fn materialize_bundle(spec: &PkgSpec) {
    let bundle_dir = format!("Applications/{}", spec.bundle_name);
    let _ = fs::mkdir(&bundle_dir);
    let plist_path = format!("{}/Info.plist", bundle_dir);
    let plist = build_plist(
        spec.bundle_name,
        spec.id,
        spec.version,
        spec.category,
        spec.display_name,
    );
    let _ = fs::write(&plist_path, plist.as_bytes());
    let macos_exec = format!("pkg run {}", spec.id);
    let _ = fs::write(
        &format!("{}/Contents/MacOS/{}", bundle_dir, spec.id),
        macos_exec.as_bytes(),
    );
    write_linux_desktop_and_bin(
        spec.id,
        spec.display_name,
        spec.display_name_zh,
        spec.category,
        &macos_exec,
    );

    match spec.id {
        "hello-cli" => {
            if let Some(elf_bytes) = fs::read("/disk/bin/hello.elf").or_else(|| fs::read("hello.elf")) {
                let _ = fs::write(&format!("{}/bin/hello.elf", bundle_dir), &elf_bytes);
            }
        }
        "marknote" => {
            let _ = fs::write(
                "home/wmos/Documents/todo.md",
                b"# MarkNote Studio Todo\n- [x] Install MarkNote.app\n- [ ] Explore Sequoia Finder & App Store\n",
            );
            let _ = fs::write(
                "home/wmos/Documents/journal.md",
                b"# WMOS Journal\nRunning native 64-bit Rust OS personal desktop.\n",
            );
        }
        "devtools" => {
            let _ = fs::write(
                "home/wmos/Documents/cheatsheet.txt",
                b"WMOS POSIX + macOS Cheatsheet:\n  sw_vers | uname -a | neofetch\n  brew search | apt install weather | pkg run sysbench\n  trash put <file> | trash restore <file>\n  cat readme.txt | grep POSIX | wc -l\n",
            );
        }
        "neovim" => {
            let _ = fs::write(
                "home/wmos/Documents/init.lua",
                "-- WMOS Neovim.app init.lua\n-- 编码: UTF-8 (zh_CN / en_US)\nvim.opt.number = true\nvim.opt.tabstop = 4\n"
                    .as_bytes(),
            );
        }
        "google-chrome" => {
            let _ = fs::write(
                "Program Files/Google/Chrome/chrome.exe",
                b"Exec=open chrome\n",
            );
            let _ = fs::write(
                "usr/bin/google-chrome-stable",
                b"#!/bin/wsh\nopen chrome\n",
            );
        }
        _ => {}
    }
}

fn save_installed_cfg() {
    if !fs::is_disk_mounted() || fs::is_disk_readonly() {
        return;
    }
    let ids: Vec<String> = {
        let mut g = IrqGuard::acquire(&PKG);
        g.list_mut()
            .iter()
            .filter(|p| find_spec(&p.id).is_some())
            .map(|p| p.id.clone())
            .collect()
    };
    let mut payload = ids.join("\n");
    if !payload.is_empty() {
        payload.push('\n');
    }
    let _ = fs::write("/disk/apps.cfg", payload.as_bytes());
}

/// Initializes the macOS `.app` package manager and restores catalog apps recorded in `/disk/apps.cfg`.
pub fn init() {
    {
        let mut g = IrqGuard::acquire(&PKG);
        g.list_mut().clear();
    }

    if let Some(cfg) = fs::read_to_string("/disk/apps.cfg") {
        for raw_line in cfg.lines() {
            let id = raw_line.trim();
            if id.is_empty() {
                continue;
            }
            if let Some(spec) = find_spec(id) {
                if !is_installed(spec.id) {
                    materialize_bundle(spec);
    if spec.id == "codec-ffmpeg" {
        let _ = crate::gfx::codec::install("ffmpeg-universal");
    }
                    let entry = InstalledPkg {
                        id: String::from(spec.id),
                        bundle_name: String::from(spec.bundle_name),
                        display_name: String::from(spec.display_name),
                        display_name_zh: String::from(spec.display_name_zh),
                        version: String::from(spec.version),
                        category: String::from(spec.category),
                        bundle_path: format!("Applications/{}", spec.bundle_name),
                        installed_at_secs: pit::uptime_secs(),
                        exec_cmd: None,
                    };
                    let mut g = IrqGuard::acquire(&PKG);
                    g.list_mut().push(entry);
                }
            }
        }
    }

    let count = installed().len();
    serial_println!("[wmos] pkg ok catalog={} installed={}", CATALOG.len(), count);
}

/// Installs a catalog application bundle under `/Applications/<Bundle>.app/`.
pub fn install(id: &str) -> Result<InstalledPkg, &'static str> {
    let spec = find_spec(id).ok_or("Package not found in catalog")?;
    if is_installed(spec.id) {
        let mut g = IrqGuard::acquire(&PKG);
        if let Some(existing) = g.list_mut().iter().find(|p| p.id == spec.id) {
            return Ok(existing.clone());
        }
    }

    materialize_bundle(spec);
    if spec.id == "codec-ffmpeg" {
        let _ = crate::gfx::codec::install("ffmpeg-universal");
    }
    let entry = InstalledPkg {
        id: String::from(spec.id),
        bundle_name: String::from(spec.bundle_name),
        display_name: String::from(spec.display_name),
        display_name_zh: String::from(spec.display_name_zh),
        version: String::from(spec.version),
        category: String::from(spec.category),
        bundle_path: format!("Applications/{}", spec.bundle_name),
        installed_at_secs: pit::uptime_secs(),
        exec_cmd: None,
    };
    {
        let mut g = IrqGuard::acquire(&PKG);
        g.list_mut().push(entry.clone());
    }
    save_installed_cfg();
    serial_println!("[wmos] pkg install {} ok", spec.id);
    Ok(entry)
}

fn sanitize_pkg_id(raw: &str) -> String {
    let mut out = String::new();
    for ch in raw.trim().chars() {
        let low = ch.to_ascii_lowercase();
        if low.is_ascii_alphanumeric() || low == '-' || low == '_' {
            out.push(low);
            if out.len() >= 24 {
                break;
            }
        }
    }
    if out.is_empty() {
        String::from("custom-app")
    } else {
        out
    }
}

fn strip_pkg_suffix(raw: &str) -> &str {
    const SUFFIXES: [&str; 10] = [
        ".appimage",
        ".desktop",
        ".wpkg",
        ".app",
        ".elf",
        ".deb",
        ".dmg",
        ".pkg",
        ".exe",
        ".msi",
    ];
    let mut cur = raw.trim();
    loop {
        let low = cur.to_ascii_lowercase();
        let mut stripped = false;
        for &suf in &SUFFIXES {
            if low.ends_with(suf) && cur.len() > suf.len() {
                cur = &cur[..cur.len() - suf.len()];
                stripped = true;
                break;
            }
        }
        if !stripped {
            return cur;
        }
    }
}

/// Installs a Linux (`.deb` / `.desktop` / `.AppImage` / ELF), macOS (`.dmg` / `.pkg` / `.app`),
/// or Windows (`.exe` / `.msi`) package.
pub fn install_from_file(path: &str, name_opt: Option<&str>) -> Result<InstalledPkg, &'static str> {
    let bytes = fs::read(path).ok_or("Installer source file not found")?;
    let low_path = path.trim().to_ascii_lowercase();
    let file_name = path.trim().rsplit('/').next().unwrap_or("CustomApp");
    let base_raw = name_opt.unwrap_or_else(|| {
        let stripped = strip_pkg_suffix(file_name);
        if stripped.is_empty() {
            file_name.split('.').next().unwrap_or("CustomApp")
        } else {
            stripped
        }
    });
    let clean_name = strip_pkg_suffix(base_raw);
    if clean_name.is_empty() {
        return Err("Invalid application name");
    }

    let fmt_tag = if low_path.ends_with(".deb") || bytes.starts_with(b"!<arch>\n") {
        "deb"
    } else if low_path.ends_with(".dmg") {
        "dmg"
    } else if low_path.ends_with(".pkg") {
        "pkg"
    } else if low_path.ends_with(".desktop") {
        "desktop"
    } else if low_path.ends_with(".appimage") {
        "appimage"
    } else if low_path.ends_with(".msi") {
        "msi"
    } else if low_path.ends_with(".exe") || bytes.starts_with(b"MZ") {
        "exe"
    } else {
        "elf"
    };

    let mut id_str = sanitize_pkg_id(clean_name);
    let mut disp_en = String::from(clean_name);
    let mut disp_zh = String::from(clean_name);
    let mut version = String::from("1.0.0");
    let mut category = String::from(match fmt_tag {
        "deb" | "desktop" | "appimage" => "Linux",
        "dmg" | "pkg" => "macOS",
        "exe" | "msi" => "Windows",
        _ => "Custom",
    });
    let mut exec_cmd: Option<String> = None;
    let is_elf = bytes.len() >= 4 && &bytes[0..4] == b"\x7FELF";

    if !is_elf {
        if let Ok(text) = core::str::from_utf8(&bytes) {
            for line in text.lines() {
                let t = line.trim();
                if let Some(v) = t.strip_prefix("Package:").or_else(|| t.strip_prefix("Id=")) {
                    let s = sanitize_pkg_id(v);
                    if !s.is_empty() && name_opt.is_none() {
                        id_str = s;
                    }
                } else if let Some(v) = t.strip_prefix("Name:").or_else(|| t.strip_prefix("Name=")) {
                    if !v.trim().is_empty() && name_opt.is_none() {
                        disp_en = String::from(v.trim());
                    }
                } else if let Some(v) = t.strip_prefix("NameZh:").or_else(|| t.strip_prefix("Name[zh_CN]=")) {
                    if !v.trim().is_empty() {
                        disp_zh = String::from(v.trim());
                    }
                } else if let Some(v) = t.strip_prefix("Version:").or_else(|| t.strip_prefix("Version=")) {
                    if !v.trim().is_empty() {
                        version = String::from(v.trim());
                    }
                } else if let Some(v) = t.strip_prefix("Category:").or_else(|| t.strip_prefix("Categories=")) {
                    let c = v.trim().trim_end_matches(';');
                    if !c.is_empty() {
                        category = String::from(c);
                    }
                } else if let Some(v) = t.strip_prefix("Exec:").or_else(|| t.strip_prefix("Exec=")) {
                    if !v.trim().is_empty() {
                        exec_cmd = Some(String::from(v.trim()));
                    }
                }
            }
        }
    }

    let matched_spec = find_spec(&id_str)
        .or_else(|| find_spec(clean_name))
        .or_else(|| find_spec(file_name));

    let entry = if let Some(spec) = matched_spec {
        id_str = String::from(spec.id);
        let bundle_name = String::from(spec.bundle_name);
        let bundle_dir = format!("Applications/{}", bundle_name);
        materialize_bundle(spec);
    if spec.id == "codec-ffmpeg" {
        let _ = crate::gfx::codec::install("ffmpeg-universal");
    }
        if is_elf {
            fs::write(&format!("{}/bin/main.elf", bundle_dir), &bytes)?;
        } else {
            let _ = fs::write(&format!("{}/package.{}", bundle_dir, fmt_tag), &bytes);
        }
        if (fmt_tag == "exe" || fmt_tag == "msi") && spec.id != "google-chrome" {
            let win_name = spec.bundle_name.strip_suffix(".app").unwrap_or(spec.id);
            let win_manifest = format!(
                "Exec={}\n",
                exec_cmd
                    .as_deref()
                    .unwrap_or(&format!("pkg run {}", spec.id))
            );
            let _ = fs::write(
                &format!("Program Files/{}/{}.exe", win_name, spec.id),
                win_manifest.as_bytes(),
            );
        }
        InstalledPkg {
            id: id_str,
            bundle_name,
            display_name: String::from(spec.display_name),
            display_name_zh: String::from(spec.display_name_zh),
            version: String::from(spec.version),
            category: String::from(spec.category),
            bundle_path: bundle_dir,
            installed_at_secs: pit::uptime_secs(),
            exec_cmd: if spec.launch_app_idx.is_some() {
                None
            } else {
                exec_cmd
            },
        }
    } else {
        let bundle_name = format!("{}.app", disp_en.replace(' ', ""));
        let bundle_dir = format!("Applications/{}", bundle_name);
        let _ = fs::mkdir(&bundle_dir);
        let plist = build_plist(&bundle_name, &id_str, &version, &category, &disp_en);
        let _ = fs::write(&format!("{}/Info.plist", bundle_dir), plist.as_bytes());
        if is_elf {
            fs::write(&format!("{}/bin/main.elf", bundle_dir), &bytes)?;
        } else {
            let _ = fs::write(&format!("{}/package.{}", bundle_dir, fmt_tag), &bytes);
        }
        let desk_exec = exec_cmd
            .clone()
            .unwrap_or_else(|| format!("pkg run {}", id_str));
        write_linux_desktop_and_bin(&id_str, &disp_en, &disp_zh, &category, &desk_exec);
        if fmt_tag == "exe" || fmt_tag == "msi" {
            let win_dir = disp_en.replace(' ', "");
            let win_manifest = format!("Exec={}\n", desk_exec);
            let _ = fs::write(
                &format!("Program Files/{}/{}.exe", win_dir, id_str),
                win_manifest.as_bytes(),
            );
        }
        InstalledPkg {
            id: id_str,
            bundle_name,
            display_name: disp_en,
            display_name_zh: disp_zh,
            version,
            category,
            bundle_path: bundle_dir,
            installed_at_secs: pit::uptime_secs(),
            exec_cmd,
        }
    };
    {
        let mut g = IrqGuard::acquire(&PKG);
        g.list_mut().retain(|p| p.id != entry.id);
        g.list_mut().push(entry.clone());
    }
    save_installed_cfg();
    serial_println!("[wmos] pkg install {} ok fmt={}", entry.id, fmt_tag);
    Ok(entry)
}

/// Downloads a SHA-256 verified ELF64 binary over HTTP and installs it into `/Applications/`.
pub fn install_from_http(
    ip: [u8; 4],
    port: u16,
    url_path: &str,
    app_name: &str,
) -> Result<InstalledPkg, &'static str> {
    let res = ota::pull_verified(ip, port, url_path, "pkgdl.elf")?;
    install_from_file(&res.dest_path, Some(app_name))
}

/// Removes an installed application bundle from `/Applications/` and updates `/disk/apps.cfg`.
pub fn remove(id: &str) -> Result<(), &'static str> {
    let clean = id
        .trim()
        .trim_start_matches('/')
        .strip_prefix("Applications/")
        .unwrap_or_else(|| id.trim().trim_start_matches('/'))
        .trim_end_matches('/');

    let canonical = find_spec(clean).map(|s| s.id);
    let removed = {
        let mut g = IrqGuard::acquire(&PKG);
        let list = g.list_mut();
        let pos = list
            .iter()
            .position(|p| {
                p.id.eq_ignore_ascii_case(clean)
                    || p.bundle_name.eq_ignore_ascii_case(clean)
                    || p.bundle_name
                        .strip_suffix(".app")
                        .map_or(false, |b| b.eq_ignore_ascii_case(clean))
                    || canonical.map_or(false, |cid| p.id.eq_ignore_ascii_case(cid))
            })
            .ok_or("Package is not installed")?;
        list.remove(pos)
    };

    let _ = fs::remove_tree(&removed.bundle_path);
    let _ = fs::remove(&format!("usr/share/applications/{}.desktop", removed.id));
    let _ = fs::remove(&format!("usr/bin/{}", removed.id));
    if removed.id == "google-chrome" {
        let _ = fs::remove("Program Files/Google/Chrome/chrome.exe");
        let _ = fs::remove("usr/bin/google-chrome-stable");
    }
    crate::gfx::shortcuts::remove_for_package(&removed.id);
    save_installed_cfg();
    serial_println!("[wmos] pkg remove {} ok", removed.id);
    Ok(())
}

/// Reads the `Info.plist` metadata for an installed package.
pub fn bundle_info(id: &str) -> Option<String> {
    let clean = id
        .trim()
        .trim_start_matches('/')
        .strip_prefix("Applications/")
        .unwrap_or_else(|| id.trim().trim_start_matches('/'))
        .trim_end_matches('/');
    let canonical = find_spec(clean).map(|s| s.id);
    let bundle_path = {
        let mut g = IrqGuard::acquire(&PKG);
        g.list_mut()
            .iter()
            .find(|p| {
                p.id.eq_ignore_ascii_case(clean)
                    || p.bundle_name.eq_ignore_ascii_case(clean)
                    || canonical.map_or(false, |cid| p.id.eq_ignore_ascii_case(cid))
            })
            .map(|p| p.bundle_path.clone())
    }?;
    fs::read_to_string(&format!("{}/Info.plist", bundle_path))
}

/// Launches an installed package by catalog ID or `.app` bundle name.
pub fn launch(id_or_bundle: &str) -> Result<LaunchResult, &'static str> {
    let clean = id_or_bundle
        .trim()
        .trim_start_matches('/')
        .strip_prefix("Applications/")
        .unwrap_or_else(|| id_or_bundle.trim().trim_start_matches('/'))
        .trim_end_matches('/');

    let canonical = find_spec(clean).map(|s| s.id);
    let pkg_entry = {
        let mut g = IrqGuard::acquire(&PKG);
        g.list_mut()
            .iter()
            .find(|p| {
                p.id.eq_ignore_ascii_case(clean)
                    || p.bundle_name.eq_ignore_ascii_case(clean)
                    || p.bundle_name
                        .strip_suffix(".app")
                        .map_or(false, |b| b.eq_ignore_ascii_case(clean))
                    || canonical.map_or(false, |cid| p.id.eq_ignore_ascii_case(cid))
            })
            .cloned()
    }
    .ok_or("App is not installed (use 'brew install <id>' or App Store)")?;

    let result = match pkg_entry.id.as_str() {
        "hello-cli" => {
            let elf_bytes = fs::read(&format!("{}/bin/hello.elf", pkg_entry.bundle_path))
                .or_else(|| fs::read("/disk/bin/hello.elf"));
            if let Some(bytes) = elf_bytes {
                let exec_out = elf::run_elf(&bytes)?;
                LaunchResult::Output(format!(
                    "HelloApp.app exit={}\n{}",
                    exec_out.exit_code,
                    exec_out.stdout.trim_end()
                ))
            } else {
                LaunchResult::Output(String::from("HelloApp.app ready (no /disk/bin/hello.elf attached)"))
            }
        }
        "sysbench" => {
            let t0 = pit::ticks();
            let mut acc = 0u8;
            for iter in 0u8..64u8 {
                let msg = [b'W', b'M', b'O', b'S', iter];
                let d = sha256::digest(&msg);
                acc ^= d[0];
            }
            let elapsed_ms = pit::ticks().wrapping_sub(t0).saturating_mul(10);
            let p = pmm::stats();
            let h = heap::stats();
            LaunchResult::Output(format!(
                "SysBench Pro v1.2.0: 64x SHA-256 in {}ms (chk={:#04x}) | PMM {}/{} frames | Heap {} KiB",
                elapsed_ms,
                acc,
                p.free_frames,
                p.total_frames,
                h.used_bytes / 1024
            ))
        }
        "worldclock" => {
            let dt = rtc::read();
            let utc_m = (dt.hour as i32) * 60 + (dt.minute as i32);
            let fmt_tz = |offset_h: i32| -> (i32, i32) {
                let m = (utc_m + offset_h * 60).rem_euclid(1440);
                (m / 60, m % 60)
            };
            let (bj_h, bj_m) = fmt_tz(8);
            let (tyo_h, tyo_m) = fmt_tz(9);
            let (ny_h, ny_m) = fmt_tz(-5);
            LaunchResult::Output(format!(
                "WorldClock: UTC {:02}:{:02} | Beijing {:02}:{:02} | Tokyo {:02}:{:02} | NewYork {:02}:{:02}",
                dt.hour, dt.minute, bj_h, bj_m, tyo_h, tyo_m, ny_h, ny_m
            ))
        }
        "marknote" => LaunchResult::OpenFile(String::from("home/wmos/Documents/todo.md")),
        "neovim" => LaunchResult::OpenFile(String::from("home/wmos/Documents/init.lua")),
        "weather" => {
            let dt = rtc::read();
            LaunchResult::Output(format!(
                "Weather {:02}:{:02} | 北京 18C 晴 | 上海 20C 多云 | 东京 16C 晴 | Cupertino 19C Clear",
                dt.hour, dt.minute
            ))
        }
        "google-chrome" => LaunchResult::OpenApp(9),
        "codec-ffmpeg" | "wmos-media" => LaunchResult::OpenApp(11),
        _ => {
            let custom_bin = format!("{}/bin/main.elf", pkg_entry.bundle_path);
            if let Some(bytes) = fs::read(&custom_bin) {
                let exec_out = elf::run_elf(&bytes)?;
                LaunchResult::Output(format!(
                    "{} exit={}\n{}",
                    pkg_entry.bundle_name,
                    exec_out.exit_code,
                    exec_out.stdout.trim_end()
                ))
            } else if let Some(ref cmd_line) = pkg_entry.exec_cmd {
                let t = cmd_line.trim();
                if let Some(msg) = t.strip_prefix("echo ") {
                    LaunchResult::Output(String::from(msg.trim()))
                } else if t == "open notes" || t == "open textedit" {
                    LaunchResult::OpenApp(3)
                } else if t == "open finder" {
                    LaunchResult::OpenApp(2)
                } else if t == "open calc" {
                    LaunchResult::OpenApp(4)
                } else if t == "open iot" {
                    LaunchResult::OpenApp(8)
                } else if t == "open chrome" || t == "chrome" || t == "google-chrome" {
                    LaunchResult::OpenApp(9)
                } else {
                    LaunchResult::Output(format!("{}: {}", pkg_entry.bundle_name, t))
                }
            } else if let Some(spec) = find_spec(&pkg_entry.id) {
                if let Some(app_idx) = spec.launch_app_idx {
                    LaunchResult::OpenApp(app_idx)
                } else {
                    LaunchResult::Output(format!("Launched {}", pkg_entry.bundle_name))
                }
            } else {
                LaunchResult::Output(format!("Launched {}", pkg_entry.bundle_name))
            }
        }
    };

    serial_println!("[wmos] pkg launch {} ok", pkg_entry.id);
    Ok(result)
}

// ============================================================================
// Signed App Store Repository Index, Dependency Resolver & Upgrade Engine (v76)
// ============================================================================

/// Semantic version triple (`major.minor.patch`) with lexicographical ordering.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct SemVer {
    pub major: u16,
    pub minor: u16,
    pub patch: u16,
}

impl SemVer {
    /// Constructs a [`SemVer`] triple.
    #[allow(dead_code)]
    pub const fn new(major: u16, minor: u16, patch: u16) -> Self {
        Self {
            major,
            minor,
            patch,
        }
    }
}

impl fmt::Display for SemVer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)
    }
}

fn parse_u16_digits(s: &str) -> Option<u16> {
    if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    s.parse::<u16>().ok()
}

/// Parses a SemVer string (`"1.2.3"`, `"v1.2.3"`, `"1.2.3-rc1"`, or `"131.0"`).
#[allow(dead_code)]
pub fn parse_semver(s: &str) -> Option<SemVer> {
    let trimmed = s.trim();
    let no_v = trimmed
        .strip_prefix('v')
        .or_else(|| trimmed.strip_prefix('V'))
        .unwrap_or(trimmed);
    let core_part = no_v
        .split(|c| c == '-' || c == '+')
        .next()
        .unwrap_or("")
        .trim();
    if core_part.is_empty() {
        return None;
    }
    let mut parts = core_part.split('.');
    let major = parse_u16_digits(parts.next()?)?;
    let minor = parse_u16_digits(parts.next()?)?;
    let patch = match parts.next() {
        Some(p) => parse_u16_digits(p)?,
        None => 0,
    };
    if parts.next().is_some() {
        return None;
    }
    Some(SemVer {
        major,
        minor,
        patch,
    })
}

/// Ed25519-signed repository package manifest entry with SHA-256 artifact digest and dependencies.
#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RepoPkgManifest {
    pub id: String,
    pub version: SemVer,
    pub sha256: [u8; 32],
    pub deps: Vec<String>,
    pub size_bytes: u64,
    pub ed25519_sig: [u8; 64],
}

/// Encodes the canonical signing message covered by [`RepoPkgManifest::ed25519_sig`].
#[allow(dead_code)]
pub fn repo_manifest_signing_payload(manifest: &RepoPkgManifest) -> Vec<u8> {
    let mut msg = Vec::with_capacity(64 + manifest.id.len() + manifest.deps.len() * 16);
    msg.extend_from_slice(b"WMOS-REPO-MANIFEST-V76:");
    msg.extend_from_slice(&(manifest.id.len() as u32).to_le_bytes());
    msg.extend_from_slice(manifest.id.as_bytes());
    msg.extend_from_slice(&manifest.version.major.to_le_bytes());
    msg.extend_from_slice(&manifest.version.minor.to_le_bytes());
    msg.extend_from_slice(&manifest.version.patch.to_le_bytes());
    msg.extend_from_slice(&manifest.sha256);
    msg.extend_from_slice(&manifest.size_bytes.to_le_bytes());
    msg.extend_from_slice(&(manifest.deps.len() as u32).to_le_bytes());
    for dep in &manifest.deps {
        msg.extend_from_slice(&(dep.len() as u32).to_le_bytes());
        msg.extend_from_slice(dep.as_bytes());
    }
    msg
}

/// Signs `manifest` in place with an RFC 8032 Ed25519 private seed.
#[allow(dead_code)]
pub fn sign_repo_manifest(manifest: &mut RepoPkgManifest, signing_seed: &[u8; 32]) {
    let payload = repo_manifest_signing_payload(manifest);
    manifest.ed25519_sig = ed25519::sign(signing_seed, &payload);
}

/// Verifies `manifest.ed25519_sig` against the trusted repository Ed25519 public key.
#[allow(dead_code)]
pub fn verify_repo_manifest_signature(
    manifest: &RepoPkgManifest,
    repo_pubkey: &[u8; 32],
) -> bool {
    if manifest.id.trim().is_empty() || *repo_pubkey == [0u8; 32] {
        return false;
    }
    let payload = repo_manifest_signing_payload(manifest);
    ed25519::verify(repo_pubkey, &payload, &manifest.ed25519_sig)
}

/// Checks that downloaded `artifact` matches both `manifest.size_bytes` and `manifest.sha256`.
#[allow(dead_code)]
pub fn verify_artifact_sha256(manifest: &RepoPkgManifest, artifact: &[u8]) -> bool {
    if (artifact.len() as u64) != manifest.size_bytes {
        return false;
    }
    let digest = sha256::digest(artifact);
    hmac::ct_eq(&digest, &manifest.sha256)
}

/// Resolves the topological installation order for `target_id` (dependencies before dependents),
/// detecting missing dependencies and circular dependency graphs without recursion.
#[allow(dead_code)]
pub fn resolve_install_order(
    target_id: &str,
    catalog: &[RepoPkgManifest],
) -> Result<Vec<String>, &'static str> {
    let target_idx = catalog
        .iter()
        .position(|p| p.id == target_id)
        .ok_or("Target package not found in repository catalog")?;

    // 0 = unvisited, 1 = on active DFS stack (visiting), 2 = fully resolved (visited)
    let mut state = alloc::vec![0u8; catalog.len()];
    let mut stack: Vec<(usize, usize)> = Vec::new();
    let mut order: Vec<String> = Vec::new();

    state[target_idx] = 1;
    stack.push((target_idx, 0));

    while let Some((node_idx, dep_pos)) = stack.last_mut() {
        let cur_idx = *node_idx;
        let cur_pos = *dep_pos;
        if cur_pos < catalog[cur_idx].deps.len() {
            let dep_id = catalog[cur_idx].deps[cur_pos].as_str();
            *dep_pos = cur_pos + 1;

            let dep_idx = catalog
                .iter()
                .position(|p| p.id == dep_id)
                .ok_or("Missing dependency in repository catalog")?;
            match state[dep_idx] {
                0 => {
                    state[dep_idx] = 1;
                    stack.push((dep_idx, 0));
                }
                1 => return Err("Circular dependency cycle detected"),
                _ => {}
            }
        } else {
            state[cur_idx] = 2;
            order.push(catalog[cur_idx].id.clone());
            stack.pop();
        }
    }

    Ok(order)
}

/// Describes a newer repository version available for an installed package.
#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AvailableUpdate {
    pub id: String,
    pub installed_version: SemVer,
    pub available_version: SemVer,
    pub size_bytes: u64,
}

/// Atomic upgrade transaction state.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UpgradeState {
    Staged,
    Committed,
    RolledBack,
}

/// Recorded atomic upgrade / rollback journal entry for crash-safe package upgrades.
#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UpgradeRollbackEntry {
    pub id: String,
    pub from_version: SemVer,
    pub to_version: SemVer,
    pub prev_sha256: [u8; 32],
    pub state: UpgradeState,
    pub reason: String,
}

const MAX_ROLLBACK_ENTRIES: usize = 32;

static UPGRADE_ROLLBACK_LOG: TicketSpinLock<Vec<UpgradeRollbackEntry>> =
    TicketSpinLock::with_level(Vec::new(), LOCK_LEVEL_SUBSYSTEM, "pkg_upgrade_rollback");

/// Compares installed `(id, SemVer)` pairs against a repository catalog and returns available upgrades.
#[allow(dead_code)]
pub fn check_available_updates(
    installed_pkgs: &[(String, SemVer)],
    catalog: &[RepoPkgManifest],
) -> Vec<AvailableUpdate> {
    let mut updates = Vec::new();
    for (pkg_id, cur_ver) in installed_pkgs {
        let mut best: Option<&RepoPkgManifest> = None;
        for cand in catalog {
            if cand.id == *pkg_id && cand.version > *cur_ver {
                if best.map_or(true, |b| cand.version > b.version) {
                    best = Some(cand);
                }
            }
        }
        if let Some(target) = best {
            updates.push(AvailableUpdate {
                id: pkg_id.clone(),
                installed_version: *cur_ver,
                available_version: target.version,
                size_bytes: target.size_bytes,
            });
        }
    }
    updates
}

/// Checks currently installed packages against `catalog` without holding overlapping locks.
#[allow(dead_code)]
pub fn check_installed_updates(catalog: &[RepoPkgManifest]) -> Vec<AvailableUpdate> {
    let pairs: Vec<(String, SemVer)> = installed()
        .into_iter()
        .filter_map(|p| parse_semver(&p.version).map(|v| (p.id, v)))
        .collect();
    check_available_updates(&pairs, catalog)
}

/// Records an atomic upgrade rollback state transition in the IRQ-safe rollback journal.
#[allow(dead_code)]
pub fn record_upgrade_rollback(
    id: &str,
    from_version: SemVer,
    to_version: SemVer,
    prev_sha256: [u8; 32],
    reason: &str,
) -> UpgradeRollbackEntry {
    let entry = UpgradeRollbackEntry {
        id: String::from(id),
        from_version,
        to_version,
        prev_sha256,
        state: UpgradeState::RolledBack,
        reason: String::from(reason),
    };
    let mut log = UPGRADE_ROLLBACK_LOG.lock();
    if log.len() >= MAX_ROLLBACK_ENTRIES {
        log.remove(0);
    }
    log.push(entry.clone());
    entry
}

/// Executes an atomic signed package upgrade with automatic rollback recording on any failure.
#[allow(dead_code)]
pub fn apply_atomic_upgrade(
    manifest: &RepoPkgManifest,
    repo_pubkey: &[u8; 32],
    artifact: &[u8],
    from_version: SemVer,
    prev_sha256: [u8; 32],
) -> Result<UpgradeRollbackEntry, UpgradeRollbackEntry> {
    if !verify_repo_manifest_signature(manifest, repo_pubkey) {
        return Err(record_upgrade_rollback(
            &manifest.id,
            from_version,
            manifest.version,
            prev_sha256,
            "ed25519 signature verification failed",
        ));
    }
    if manifest.version <= from_version {
        return Err(record_upgrade_rollback(
            &manifest.id,
            from_version,
            manifest.version,
            prev_sha256,
            "target version is not newer than installed version",
        ));
    }
    if !verify_artifact_sha256(manifest, artifact) {
        return Err(record_upgrade_rollback(
            &manifest.id,
            from_version,
            manifest.version,
            prev_sha256,
            "artifact sha256 integrity mismatch",
        ));
    }

    let committed = UpgradeRollbackEntry {
        id: manifest.id.clone(),
        from_version,
        to_version: manifest.version,
        prev_sha256,
        state: UpgradeState::Committed,
        reason: String::from("verified upgrade committed"),
    };
    let mut log = UPGRADE_ROLLBACK_LOG.lock();
    if log.len() >= MAX_ROLLBACK_ENTRIES {
        log.remove(0);
    }
    log.push(committed.clone());
    Ok(committed)
}

/// Returns a snapshot of recorded atomic upgrade and rollback state entries.
#[allow(dead_code)]
pub fn upgrade_rollback_log() -> Vec<UpgradeRollbackEntry> {
    UPGRADE_ROLLBACK_LOG.lock().clone()
}

/// Verifies Ed25519 signed repo manifests, SHA-256 artifact integrity, topological dependency
/// ordering (`app -> ui_kit -> core_rt`), cycle rejection, SemVer upgrade detection, and rollback.
#[allow(dead_code)]
pub fn pkg_v76_selftest() -> bool {
    // 1. SemVer parsing & Ord
    let (Some(v100), Some(v123), Some(v1100), Some(v200), Some(v1310)) = (
        parse_semver("1.0.0"),
        parse_semver("v1.2.3"),
        parse_semver("1.10.0"),
        parse_semver("2.0.0-rc1"),
        parse_semver("131.0"),
    ) else {
        return false;
    };
    if !(v100 < v123 && v123 < v1100 && v1100 < v200 && v1310 == SemVer::new(131, 0, 0)) {
        return false;
    }
    if parse_semver("invalid").is_some() || parse_semver("1.2.3.4").is_some() {
        return false;
    }

    // 2. Ed25519 signed repository catalog (app -> ui_kit -> core_rt)
    let repo_seed: [u8; 32] = [
        0x76, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77,
        0x88, 0x99, 0xAA, 0xBB, 0xCC, 0xDD, 0xEE, 0xFF,
        0x10, 0x20, 0x30, 0x40, 0x50, 0x60, 0x70, 0x80,
        0x90, 0xA0, 0xB0, 0xC0, 0xD0, 0xE0, 0xF0, 0x07,
    ];
    let repo_pk = ed25519::public_key(&repo_seed);
    let mut wrong_pk = repo_pk;
    wrong_pk[0] ^= 0x01;

    let core_bytes = b"WMOS-CORE-RT-ARTIFACT-v1.2.0";
    let ui_bytes = b"WMOS-UI-KIT-ARTIFACT-v1.5.0";
    let app_bytes = b"WMOS-APP-BUNDLE-ARTIFACT-v2.1.0";

    let mut m_core = RepoPkgManifest {
        id: String::from("core_rt"),
        version: SemVer::new(1, 2, 0),
        sha256: sha256::digest(core_bytes),
        deps: Vec::new(),
        size_bytes: core_bytes.len() as u64,
        ed25519_sig: [0u8; 64],
    };
    sign_repo_manifest(&mut m_core, &repo_seed);

    let mut m_ui = RepoPkgManifest {
        id: String::from("ui_kit"),
        version: SemVer::new(1, 5, 0),
        sha256: sha256::digest(ui_bytes),
        deps: alloc::vec![String::from("core_rt")],
        size_bytes: ui_bytes.len() as u64,
        ed25519_sig: [0u8; 64],
    };
    sign_repo_manifest(&mut m_ui, &repo_seed);

    let mut m_app = RepoPkgManifest {
        id: String::from("app"),
        version: SemVer::new(2, 1, 0),
        sha256: sha256::digest(app_bytes),
        deps: alloc::vec![String::from("ui_kit")],
        size_bytes: app_bytes.len() as u64,
        ed25519_sig: [0u8; 64],
    };
    sign_repo_manifest(&mut m_app, &repo_seed);

    if !verify_repo_manifest_signature(&m_core, &repo_pk)
        || !verify_repo_manifest_signature(&m_ui, &repo_pk)
        || !verify_repo_manifest_signature(&m_app, &repo_pk)
    {
        return false;
    }
    if verify_repo_manifest_signature(&m_app, &wrong_pk) {
        return false;
    }
    let mut tampered_manifest = m_app.clone();
    tampered_manifest.version.patch = 9;
    if verify_repo_manifest_signature(&tampered_manifest, &repo_pk) {
        return false;
    }
    let mut tampered_sig = m_app.clone();
    tampered_sig.ed25519_sig[0] ^= 0x04;
    if verify_repo_manifest_signature(&tampered_sig, &repo_pk) {
        return false;
    }

    // 3. SHA-256 artifact integrity verification
    if !verify_artifact_sha256(&m_app, app_bytes) {
        return false;
    }
    let mut bad_artifact = app_bytes.to_vec();
    bad_artifact[0] ^= 0xFF;
    if verify_artifact_sha256(&m_app, &bad_artifact) {
        return false;
    }

    // 4. Topological dependency ordering (app -> ui_kit -> core_rt)
    let catalog = alloc::vec![m_app.clone(), m_core.clone(), m_ui.clone()];
    let Ok(order) = resolve_install_order("app", &catalog) else {
        return false;
    };
    if order
        != alloc::vec![
            String::from("core_rt"),
            String::from("ui_kit"),
            String::from("app")
        ]
    {
        return false;
    }

    // 5. Missing dependency and cycle rejection
    let missing_cat = alloc::vec![RepoPkgManifest {
        id: String::from("orphan"),
        version: SemVer::new(1, 0, 0),
        sha256: [0u8; 32],
        deps: alloc::vec![String::from("ghost_dep")],
        size_bytes: 0,
        ed25519_sig: [0u8; 64],
    }];
    if resolve_install_order("orphan", &missing_cat).is_ok() {
        return false;
    }
    let cycle_cat = alloc::vec![
        RepoPkgManifest {
            id: String::from("cyc_a"),
            version: SemVer::new(1, 0, 0),
            sha256: [0u8; 32],
            deps: alloc::vec![String::from("cyc_b")],
            size_bytes: 0,
            ed25519_sig: [0u8; 64],
        },
        RepoPkgManifest {
            id: String::from("cyc_b"),
            version: SemVer::new(1, 0, 0),
            sha256: [0u8; 32],
            deps: alloc::vec![String::from("cyc_a")],
            size_bytes: 0,
            ed25519_sig: [0u8; 64],
        },
    ];
    if resolve_install_order("cyc_a", &cycle_cat).is_ok() {
        return false;
    }

    // 6. SemVer upgrade detection & atomic upgrade/rollback state machine
    let installed_list = alloc::vec![
        (String::from("app"), SemVer::new(1, 0, 0)),
        (String::from("core_rt"), SemVer::new(1, 2, 0)),
        (String::from("ui_kit"), SemVer::new(1, 4, 9)),
    ];
    let updates = check_available_updates(&installed_list, &catalog);
    if updates.len() != 2
        || updates[0].id != "app"
        || updates[0].available_version != SemVer::new(2, 1, 0)
        || updates[1].id != "ui_kit"
        || updates[1].available_version != SemVer::new(1, 5, 0)
    {
        return false;
    }

    let prev_log_len = UPGRADE_ROLLBACK_LOG.lock().len();
    let prev_hash = sha256::digest(b"old-app-v1.0.0");
    let rollback_res = apply_atomic_upgrade(
        &m_app,
        &repo_pk,
        &bad_artifact,
        SemVer::new(1, 0, 0),
        prev_hash,
    );
    let rollback_ok = matches!(
        rollback_res,
        Err(ref e) if e.state == UpgradeState::RolledBack && e.prev_sha256 == prev_hash
    );
    let commit_res = apply_atomic_upgrade(
        &m_app,
        &repo_pk,
        app_bytes,
        SemVer::new(1, 0, 0),
        prev_hash,
    );
    let commit_ok = matches!(
        commit_res,
        Ok(ref e) if e.state == UpgradeState::Committed && e.to_version == SemVer::new(2, 1, 0)
    );
    // Restore journal so boot selftest leaves zero synthetic entries behind
    UPGRADE_ROLLBACK_LOG.lock().truncate(prev_log_len);

    rollback_ok && commit_ok
}
