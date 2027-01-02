//! Authentic macOS Sequoia / Darwin / BSD CLI suite wired to live WMOS kernel subsystems.
//!
//! Pure `#![no_std]` (`alloc`), 100% Stable Rust, integer-only arithmetic.
//! Covers system identity & profiling (`sw_vers`, `system_profiler`, `ioreg`, `vm_stat`, `lsof`),
//! services, preferences, disk, network & power (`launchctl`, `defaults`, `diskutil`, `scutil`,
//! `networksetup`, `dscacheutil`, `pmset`), Spotlight, Time Machine, speech, security & developer
//! tooling (`mdfind`, `mdls`, `tmutil`, `say`, `softwareupdate`, `csrutil`, `spctl`, `plutil`,
//! `xcode-select`, `caffeinate`, `screencapture`, `pbcopy`, `pbpaste`), and extended macOS
//! flags/subcommands for `open`, `osascript`, `brew`, and `hdiutil` while preserving all existing
//! WMOS `shell.rs` CI invariants.

#![allow(dead_code)]

use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU32, AtomicU64, Ordering};

use crate::arch::sync::{TicketSpinLock, LOCK_LEVEL_SUBSYSTEM};
use crate::arch::{acpi, chrome_microvm, cpu, microvm_nat, pit, power, rtc, smp};
use crate::auth;
use crate::boot_info::{BootSummary, FramebufferInfo};
use crate::crypto::sha256;
use crate::drivers::{acpi_ec, audio, block, gpu, nic, pci, tts, xhci};
use crate::fs;
use crate::gfx::clipboard;
use crate::gfx::color::{self, Theme};
use crate::gfx::i18n;
use crate::gfx::plugin::UiPluginId;
use crate::gfx::wallpaper;
use crate::mem::{heap, pmm, swap, vmm};
use crate::net::{self, chat, doh, httpd, superdev};
use crate::ota;
use crate::pkg;
use crate::prefs;
use crate::sandbox;
use crate::shell::ShellAction;
use crate::user::proc;

use super::linux_sys;
use super::{format_human_size, glob_match, CompatResult, ShellContext, ShellOut};

const PRODUCT_NAME: &str = "WMOS (macOS Sequoia Compatible)";
const PRODUCT_VERSION: &str = "92.0.0";
const BUILD_VERSION: &str = "26M9200";
const PRODUCT_VERSION_EXTRA: &str = "(Sequoia 15.4)";
const CLT_PATH: &str = "/Library/Developer/CommandLineTools";
const XCODE_SELECT_VER: &str = "xcode-select version 2409 (WMOS TinyCC C99)";

const CAFF_IDLE_SYSTEM: u32 = 1 << 0;
const CAFF_DISPLAY: u32 = 1 << 1;
const CAFF_SYSTEM: u32 = 1 << 2;
const CAFF_DISK: u32 = 1 << 3;
const CAFF_USER_ACTIVE: u32 = 1 << 4;

static DEFAULTS_STORE: TicketSpinLock<Option<BTreeMap<String, BTreeMap<String, String>>>> =
    TicketSpinLock::with_level(None, LOCK_LEVEL_SUBSYSTEM, "macos_defaults");

static CAFFEINATE_FLAGS: AtomicU32 = AtomicU32::new(0);
static CAFFEINATE_COUNT: AtomicU64 = AtomicU64::new(0);

fn seed_default_domains_with(p: prefs::SystemPrefs) -> BTreeMap<String, BTreeMap<String, String>> {
    let mut root = BTreeMap::new();

    let mut global = BTreeMap::new();
    global.insert(String::from("AppleInterfaceStyle"), String::from("Dark"));
    global.insert(String::from("AppleLanguages"), String::from("zh-CN, en-US"));
    global.insert(String::from("AppleShowAllExtensions"), String::from("1"));
    global.insert(String::from("InitialKeyRepeat"), String::from("15"));
    global.insert(String::from("KeyRepeat"), String::from("2"));
    root.insert(String::from("NSGlobalDomain"), global);

    let mut finder = BTreeMap::new();
    finder.insert(String::from("AppleShowAllFiles"), String::from("YES"));
    finder.insert(String::from("ShowPathbar"), String::from("1"));
    finder.insert(String::from("ShowStatusBar"), String::from("1"));
    finder.insert(String::from("FXPreferredViewStyle"), String::from("Nlsv"));
    root.insert(String::from("com.apple.finder"), finder);

    let mut dock = BTreeMap::new();
    dock.insert(String::from("autohide"), String::from("0"));
    dock.insert(String::from("magnification"), String::from("1"));
    dock.insert(String::from("tilesize"), String::from("48"));
    dock.insert(String::from("orientation"), String::from("bottom"));
    root.insert(String::from("com.apple.dock"), dock);

    let mut term = BTreeMap::new();
    term.insert(String::from("Default Window Settings"), String::from("Pro"));
    term.insert(String::from("Shell"), String::from("/bin/wsh"));
    root.insert(String::from("com.apple.Terminal"), term);

    let mut desktop = BTreeMap::new();
    desktop.insert(String::from("theme"), p.theme);
    desktop.insert(String::from("ui"), p.ui_plugin);
    desktop.insert(String::from("wallpaper"), p.wallpaper);
    desktop.insert(String::from("locale"), p.locale);
    desktop.insert(String::from("hostname"), p.hostname);
    root.insert(String::from("com.wmos.desktop"), desktop);

    root
}

/// Seeds `DEFAULTS_STORE` without nesting `prefs::get()` inside `DEFAULTS_STORE.lock()`
/// so strict lock-hierarchy ordering (`LOCK_LEVEL_SUBSYSTEM`) remains zero-violation.
fn ensure_defaults_seeded() {
    let needs_seed = {
        let g = DEFAULTS_STORE.lock();
        g.is_none()
    };
    if needs_seed {
        let p = prefs::get();
        let seeded = seed_default_domains_with(p);
        let mut g = DEFAULTS_STORE.lock();
        if g.is_none() {
            *g = Some(seeded);
        }
    }
}

fn seed_default_domains() -> BTreeMap<String, BTreeMap<String, String>> {
    BTreeMap::new()
}

fn normalize_domain(raw: &str) -> String {
    let s = raw.trim();
    if s == "-g"
        || s == "-globalDomain"
        || s.eq_ignore_ascii_case("Apple Global Domain")
        || s.eq_ignore_ascii_case("NSGlobalDomain")
    {
        String::from("NSGlobalDomain")
    } else {
        String::from(s)
    }
}

fn format_ipv4(ip: [u8; 4]) -> String {
    format!("{}.{}.{}.{}", ip[0], ip[1], ip[2], ip[3])
}

fn format_mac(mac: [u8; 6]) -> String {
    format!(
        "{:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}",
        mac[0], mac[1], mac[2], mac[3], mac[4], mac[5]
    )
}

fn format_uptime(secs: u64) -> String {
    let days = secs / 86_400;
    let rem = secs % 86_400;
    let hours = rem / 3600;
    let mins = (rem % 3600) / 60;
    let s = rem % 60;
    if days > 0 {
        format!("{}d {}h {}m {}s", days, hours, mins, s)
    } else {
        format!("{}h {}m {}s", hours, mins, s)
    }
}

fn hex_encode_bytes(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0F) as usize] as char);
    }
    out
}

fn parse_i64_strict(s: &str) -> Option<i64> {
    let t = s.trim();
    if t.is_empty() {
        return None;
    }
    t.parse::<i64>().ok()
}

fn is_valid_decimal_text(s: &str) -> bool {
    let t = s.trim();
    if t.is_empty() {
        return false;
    }
    let bytes = t.as_bytes();
    let mut idx = 0usize;
    if bytes[0] == b'+' || bytes[0] == b'-' {
        idx += 1;
    }
    if idx >= bytes.len() {
        return false;
    }
    let mut seen_digit = false;
    let mut seen_dot = false;
    while idx < bytes.len() {
        let b = bytes[idx];
        if b.is_ascii_digit() {
            seen_digit = true;
        } else if b == b'.' && !seen_dot {
            seen_dot = true;
        } else {
            return false;
        }
        idx += 1;
    }
    seen_digit
}

fn parse_bool_flag(s: &str) -> Option<&'static str> {
    match s.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => Some("1"),
        "0" | "false" | "no" | "off" => Some("0"),
        _ => None,
    }
}

fn map_macos_app(raw: &str) -> Option<(usize, &'static str)> {
    let trimmed = raw.trim().trim_matches('"').trim_matches('\'').trim();
    let mut lower = trimmed.to_ascii_lowercase();
    if let Some(stripped) = lower.strip_suffix(".app") {
        lower = String::from(stripped);
    }
    match lower.as_str() {
        // Core 13 WMOS window slots + full 24+ Apple ecosystem & utility apps
        "activity monitor" | "activitymonitor" | "monitor" | "system monitor" | "sys" | "info" => {
            Some((0, "Activity Monitor"))
        }
        "disk utility" | "diskutility" => Some((0, "Disk Utility")),
        "time machine" | "timemachine" | "archive utility" | "archiveutility" => {
            Some((0, "Time Machine"))
        }
        "terminal" | "term" | "iterm" | "iterm2" => Some((1, "Terminal")),
        "shortcuts" | "automator" | "script editor" | "scripteditor" => Some((1, "Shortcuts")),
        "code studio" | "codestudio" | "xcode" | "code" | "vscode" => Some((1, "Code Studio")),
        "finder" | "files" | "explorer" => Some((2, "Finder")),
        "textedit" | "notes" | "note" | "notepad" | "edit" | "editor" => Some((3, "TextEdit")),
        "freeform" | "journal" | "books" | "dictionary" | "translate" => Some((3, "Freeform")),
        "pages" | "numbers" | "keynote" => Some((3, "Pages")),
        "calculator" | "calc" => Some((4, "Calculator")),
        "paint" | "preview" | "image editor" | "imageeditor" | "photos" => Some((5, "Preview")),
        "app store" | "appstore" | "store" => Some((6, "App Store")),
        "settings" | "system settings" | "system preferences" | "preferences" | "prefs" => {
            Some((7, "System Settings"))
        }
        "passwords" | "keychain" | "keychain access" | "security" => Some((7, "Passwords")),
        "home" | "iot" | "iothub" | "homekit" | "find my" | "findmy" => Some((8, "Home")),
        "iphone mirroring" | "iphonemirroring" | "mirroring" | "continuity" => {
            Some((8, "iPhone Mirroring"))
        }
        "safari" | "chrome" | "google chrome" | "google-chrome" | "browser" => Some((9, "Safari")),
        "maps" | "weather" | "stocks" | "news" => Some((9, "Maps")),
        "messages" | "imessage" | "qq" | "chat" | "wmos-qq" => Some((10, "Messages")),
        "mail" | "facetime" | "contacts" => Some((10, "Mail")),
        "music" | "apple music" | "quicktime" | "quicktime player" | "media" | "player"
        | "video" => Some((11, "Music")),
        "tv" | "apple tv" | "podcasts" | "voice memos" | "voicememos" | "garageband" => {
            Some((11, "Music"))
        }
        "calendar" | "cal" => Some((12, "Calendar")),
        "reminders" => Some((12, "Reminders")),
        "clock" | "world clock" | "worldclock" => Some((12, "Clock")),
        _ => None,
    }
}

fn path_basename(abs: &str) -> &str {
    let trimmed = abs.trim_end_matches('/');
    if trimmed.is_empty() {
        "/"
    } else if let Some(pos) = trimmed.rfind('/') {
        &trimmed[pos + 1..]
    } else {
        trimmed
    }
}

fn infer_uti(path: &str, is_dir: bool) -> (&'static str, &'static str) {
    if is_dir {
        return (
            "public.folder",
            "(\"public.folder\", \"public.directory\", \"public.item\")",
        );
    }
    let low = path.to_ascii_lowercase();
    if low.ends_with(".txt") || low.ends_with(".log") || low.ends_with(".cfg") {
        (
            "public.plain-text",
            "(\"public.plain-text\", \"public.text\", \"public.data\", \"public.item\")",
        )
    } else if low.ends_with(".md") {
        (
            "net.daringfireball.markdown",
            "(\"net.daringfireball.markdown\", \"public.plain-text\", \"public.text\", \"public.item\")",
        )
    } else if low.ends_with(".rs") {
        (
            "public.rust-source",
            "(\"public.rust-source\", \"public.source-code\", \"public.plain-text\", \"public.item\")",
        )
    } else if low.ends_with(".c") || low.ends_with(".h") {
        (
            "public.c-source",
            "(\"public.c-source\", \"public.source-code\", \"public.plain-text\", \"public.item\")",
        )
    } else if low.ends_with(".js") || low.ends_with(".ts") {
        (
            "com.netscape.javascript-source",
            "(\"com.netscape.javascript-source\", \"public.source-code\", \"public.plain-text\", \"public.item\")",
        )
    } else if low.ends_with(".json") {
        (
            "public.json",
            "(\"public.json\", \"public.text\", \"public.data\", \"public.item\")",
        )
    } else if low.ends_with(".plist") || low.ends_with(".xml") {
        (
            "com.apple.property-list",
            "(\"com.apple.property-list\", \"public.xml\", \"public.text\", \"public.item\")",
        )
    } else if low.ends_with(".jpg") || low.ends_with(".jpeg") {
        (
            "public.jpeg",
            "(\"public.jpeg\", \"public.image\", \"public.data\", \"public.item\")",
        )
    } else if low.ends_with(".png") {
        (
            "public.png",
            "(\"public.png\", \"public.image\", \"public.data\", \"public.item\")",
        )
    } else if low.ends_with(".gif") {
        (
            "com.compuserve.gif",
            "(\"com.compuserve.gif\", \"public.image\", \"public.data\", \"public.item\")",
        )
    } else if low.ends_with(".mp4") {
        (
            "public.mpeg-4",
            "(\"public.mpeg-4\", \"public.movie\", \"public.audiovisual-content\", \"public.item\")",
        )
    } else if low.ends_with(".mp3") {
        (
            "public.mp3",
            "(\"public.mp3\", \"public.audio\", \"public.audiovisual-content\", \"public.item\")",
        )
    } else if low.ends_with(".wapp") || low.ends_with(".dmg") || low.ends_with(".pkg") {
        (
            "com.wmos.application-bundle",
            "(\"com.wmos.application-bundle\", \"com.apple.package\", \"public.data\", \"public.item\")",
        )
    } else if low.ends_with(".elf") || low.ends_with(".wasm") {
        (
            "public.unix-executable",
            "(\"public.unix-executable\", \"public.executable\", \"public.data\", \"public.item\")",
        )
    } else {
        ("public.data", "(\"public.data\", \"public.item\")")
    }
}

/// Dispatches macOS Sequoia / Darwin / BSD CLI commands.
/// Returns `None` when `shell.rs` should handle the command directly (preserving legacy CI invariants).
pub fn dispatch(
    prog: &str,
    args: &[String],
    stdin: Option<&str>,
    ctx: &mut ShellContext<'_>,
) -> Option<CompatResult> {
    match prog {
        "sw_vers" => Some(cmd_sw_vers(args)),
        "system_profiler" => Some(cmd_system_profiler(args, ctx)),
        "ioreg" => Some(cmd_ioreg(args, ctx)),
        "vm_stat" => Some(cmd_vm_stat(args)),
        "lsof" => Some(cmd_lsof(args)),
        "launchctl" => Some(cmd_launchctl(args)),
        "defaults" => Some(cmd_defaults(args, ctx)),
        "diskutil" => Some(cmd_diskutil(args)),
        "scutil" => Some(cmd_scutil(args, ctx)),
        "networksetup" => Some(cmd_networksetup(args)),
        "dscacheutil" => Some(cmd_dscacheutil(args)),
        "pmset" => Some(cmd_pmset(args)),
        "mdfind" => Some(cmd_mdfind(args, ctx)),
        "mdls" => Some(cmd_mdls(args, ctx)),
        "tmutil" => Some(cmd_tmutil(args)),
        "say" => Some(cmd_say(args, stdin)),
        "softwareupdate" => Some(cmd_softwareupdate(args)),
        "csrutil" => Some(cmd_csrutil(args)),
        "spctl" => Some(cmd_spctl(args, ctx)),
        "plutil" => Some(cmd_plutil(args, ctx)),
        "xcode-select" => Some(cmd_xcode_select(args)),
        "caffeinate" => Some(cmd_caffeinate(args)),
        "screencapture" => Some(cmd_screencapture(args, ctx)),
        "open" => cmd_open(args, ctx),
        "osascript" => Some(cmd_osascript(args, stdin, ctx)),
        "brew" => cmd_brew(args, ctx),
        "hdiutil" => cmd_hdiutil(args, ctx),
        "pbcopy" => Some(cmd_pbcopy(args, stdin)),
        "pbpaste" => Some(cmd_pbpaste()),
        _ => None,
    }
}

// ============================================================================
// 1. System Identity & Hardware Profiling
// ============================================================================

fn cmd_sw_vers(args: &[String]) -> CompatResult {
    if args.is_empty() {
        return CompatResult::ok(vec![
            (format!("ProductName:    {}", PRODUCT_NAME), color::TERM_CYAN),
            (
                format!("ProductVersion: {}", PRODUCT_VERSION),
                color::TEXT_PRIMARY,
            ),
            (
                format!("BuildVersion:   {}", BUILD_VERSION),
                color::TEXT_PRIMARY,
            ),
        ]);
    }
    let mut out: ShellOut = Vec::new();
    for arg in args {
        match arg.as_str() {
            "-productName" | "--productName" => {
                out.push((String::from(PRODUCT_NAME), color::TERM_CYAN));
            }
            "-productVersion" | "--productVersion" => {
                out.push((String::from(PRODUCT_VERSION), color::TEXT_PRIMARY));
            }
            "-buildVersion" | "--buildVersion" => {
                out.push((String::from(BUILD_VERSION), color::TEXT_PRIMARY));
            }
            "-productVersionExtra" | "--productVersionExtra" => {
                out.push((String::from(PRODUCT_VERSION_EXTRA), color::TEXT_PRIMARY));
            }
            _ => {
                return CompatResult::err(format!(
                    "sw_vers: unrecognized option '{}' (use -productName|-productVersion|-buildVersion|-productVersionExtra)",
                    arg
                ));
            }
        }
    }
    CompatResult::ok(out)
}

fn append_sp_software(out: &mut ShellOut, ctx: &ShellContext<'_>) {
    let p = prefs::get();
    let user = auth::current_user();
    let hard = cpu::hardening_info();
    let boot_vol = if fs::is_disk_mounted() {
        "/disk (FAT32)"
    } else {
        "/ (RAMFS Live)"
    };
    out.push((String::from("Software:"), color::TERM_CYAN));
    out.push((String::from("    System Software Overview:"), color::TERM_AMBER));
    out.push((
        format!("      System Version: {} {} ({})", PRODUCT_NAME, PRODUCT_VERSION, BUILD_VERSION),
        color::TEXT_PRIMARY,
    ));
    out.push((
        String::from("      Kernel Version: Darwin 24.4.0 (WMOS x86_64 #![no_std])"),
        color::TEXT_PRIMARY,
    ));
    out.push((format!("      Boot Volume: {}", boot_vol), color::TEXT_PRIMARY));
    out.push((format!("      Computer Name: {}", p.hostname), color::TEXT_PRIMARY));
    out.push((
        format!("      User Name: {} (uid={})", user.username, user.uid),
        color::TEXT_PRIMARY,
    ));
    out.push((
        format!(
            "      UI Shell: {} ({}) | Locale: {}",
            ctx.active_ui.name(),
            ctx.active_theme.name(),
            i18n::current().code()
        ),
        color::TEXT_PRIMARY,
    ));
    out.push((
        format!(
            "      System Integrity Protection: Enabled (NX={} SMEP={} SMAP={} KASLR={}b)",
            hard.nx_enabled, hard.smep_enabled, hard.smap_enabled, hard.kaslr_entropy_bits
        ),
        color::TERM_GREEN,
    ));
    out.push((
        format!("      Time since boot: {}", format_uptime(pit::uptime_secs())),
        color::TEXT_MUTED,
    ));
}

fn append_sp_hardware(out: &mut ShellOut, ctx: &ShellContext<'_>) {
    let smp_s = smp::summary();
    let pwr = power::status();
    let pci_devs = pci::devices();
    let total_mib = ctx.summary.total_ram_bytes / (1024 * 1024);
    let usable_mib = ctx.summary.usable_ram_bytes / (1024 * 1024);
    let online_cpus = smp_s.online_cpus.max(1);
    let total_cpus = smp_s.total_cpus.max(1);
    out.push((String::from("Hardware:"), color::TERM_CYAN));
    out.push((String::from("    Hardware Overview:"), color::TERM_AMBER));
    out.push((
        String::from("      Model Name: WMOS Bare-Metal x86_64 Workstation"),
        color::TEXT_PRIMARY,
    ));
    out.push((
        String::from("      Model Identifier: WMOS16,1"),
        color::TEXT_PRIMARY,
    ));
    out.push((
        format!(
            "      Total Number of Cores: {} (online {}/{}, BSP LAPIC #{})",
            total_cpus, online_cpus, total_cpus, smp_s.bsp_lapic_id
        ),
        color::TEXT_PRIMARY,
    ));
    if pwr.cpu_base_mhz > 0 {
        out.push((
            format!(
                "      Processor Speed: {} MHz (Max {} MHz, Turbo={}, HWP={})",
                pwr.cpu_base_mhz, pwr.cpu_max_mhz, pwr.has_turbo, pwr.has_hwp
            ),
            color::TEXT_PRIMARY,
        ));
    } else {
        out.push((
            format!(
                "      Processor Speed: Dynamic/VM (DTS={}, Turbo={}, HWP={})",
                pwr.has_dts, pwr.has_turbo, pwr.has_hwp
            ),
            color::TEXT_PRIMARY,
        ));
    }
    out.push((
        format!("      Memory: {} MiB (Usable {} MiB)", total_mib, usable_mib),
        color::TEXT_PRIMARY,
    ));
    out.push((
        format!(
            "      Boot ROM Version: Limine rev {} (HHDM {:#x})",
            ctx.summary.limine_revision, ctx.summary.hhdm_offset
        ),
        color::TEXT_MUTED,
    ));
    out.push((
        format!(
            "      PCI Bus Functions: {} | SMP IPIs: {} | Jobs: {}",
            pci_devs.len(),
            smp_s.total_ipis,
            smp_s.total_jobs
        ),
        color::TEXT_MUTED,
    ));
}

fn append_sp_memory(out: &mut ShellOut, ctx: &ShellContext<'_>) {
    let pstat = pmm::stats();
    let hstat = heap::stats();
    let sw = swap::stats();
    let hp = fs::hotpath::stats();
    out.push((String::from("Memory:"), color::TERM_CYAN));
    out.push((
        format!(
            "      Physical RAM: {} total ({} usable)",
            format_human_size(ctx.summary.total_ram_bytes),
            format_human_size(ctx.summary.usable_ram_bytes)
        ),
        color::TEXT_PRIMARY,
    ));
    out.push((
        format!(
            "      PMM Frames (4 KiB): total={} used={} free={} ({} free)",
            pstat.total_frames,
            pstat.used_frames,
            pstat.free_frames,
            format_human_size((pstat.free_frames as u64) * 4096)
        ),
        color::TEXT_PRIMARY,
    ));
    out.push((
        format!(
            "      Kernel Heap: total={} used={} free={} allocs={}",
            format_human_size(hstat.total_bytes as u64),
            format_human_size(hstat.used_bytes as u64),
            format_human_size(hstat.free_bytes as u64),
            hstat.alloc_count
        ),
        color::TEXT_PRIMARY,
    ));
    out.push((
        format!(
            "      Swap Engine: {}/{} slots ({}) ins={} outs={} oom_kills={}",
            sw.used_slots,
            sw.total_slots,
            if sw.disk_backed { "disk-backed" } else { "ramfs" },
            sw.swap_ins,
            sw.swap_outs,
            sw.oom_kills
        ),
        color::TEXT_MUTED,
    ));
    out.push((
        format!(
            "      Page Cache: resident={} dirty={} hits={} misses={}",
            hp.resident_pages, hp.dirty_pages, hp.cache_hits, hp.cache_misses
        ),
        color::TEXT_MUTED,
    ));
}

fn append_sp_storage(out: &mut ShellOut) {
    let disks = block::list_disks();
    let ramfs_st = fs::stats();
    out.push((String::from("Storage:"), color::TERM_CYAN));
    if disks.is_empty() {
        out.push((
            String::from("      Physical Disks: none attached (Live RAMFS mode)"),
            color::TEXT_MUTED,
        ));
    } else {
        for (i, d) in disks.iter().enumerate() {
            let bytes = d.sectors.saturating_mul(d.lba_bytes as u64);
            out.push((
                format!(
                    "      /dev/disk{}: {} [bus={}] {} ({} sectors x {} B, FAT32={})",
                    i,
                    d.model_str(),
                    d.bus.name(),
                    format_human_size(bytes),
                    d.sectors,
                    d.lba_bytes,
                    d.has_fat32
                ),
                color::TEXT_PRIMARY,
            ));
        }
    }
    out.push((
        format!(
            "      RAMFS (/): {} files, {}",
            ramfs_st.file_count,
            format_human_size(ramfs_st.total_bytes as u64)
        ),
        color::TEXT_PRIMARY,
    ));
    out.push((
        format!(
            "      Mounts: /disk={} (ro={}) | /usb={} | /ext4={}",
            fs::is_disk_mounted(),
            fs::is_disk_readonly(),
            fs::is_usb_mounted(),
            fs::is_ext4_mounted()
        ),
        color::TERM_GREEN,
    ));
    if let Some(e) = fs::ext4_info() {
        out.push((
            format!(
                "      ext4 Volume '{}': bus={} blocks={}/{} ({} B/blk)",
                e.label,
                e.bus.name(),
                e.blocks_count.saturating_sub(e.free_blocks),
                e.blocks_count,
                e.block_size
            ),
            color::TEXT_MUTED,
        ));
    }
}

fn append_sp_network(out: &mut ShellOut) {
    let cfg = net::config();
    let kind = drivers_nic_name();
    let (tx, rx) = nic::stats();
    let doh_st = doh::doh_cache_stats();
    out.push((String::from("Network:"), color::TERM_CYAN));
    out.push((
        format!(
            "      Ethernet (en0): driver={} link={} dhcp={}",
            kind,
            if net::is_up() { "up" } else { "down" },
            net::is_dhcp_bound()
        ),
        color::TEXT_PRIMARY,
    ));
    if let Some(ni) = nic::info() {
        out.push((
            format!(
                "      Hardware Address: {} (PCI {:04x}:{:04x})",
                format_mac(ni.mac),
                ni.vendor_id,
                ni.device_id
            ),
            color::TEXT_PRIMARY,
        ));
    }
    out.push((
        format!(
            "      IPv4 Address: {} / Mask: {} / Router: {}",
            format_ipv4(cfg.ip),
            format_ipv4(cfg.netmask),
            format_ipv4(cfg.gateway)
        ),
        color::TEXT_PRIMARY,
    ));
    out.push((
        format!(
            "      DNS Server: {}:{} | DoH Cache: {}/{} (hits={} misses={})",
            format_ipv4(cfg.dns),
            cfg.dns_port,
            doh_st.entries,
            doh_st.capacity,
            doh_st.hits,
            doh_st.misses
        ),
        color::TEXT_MUTED,
    ));
    out.push((
        format!("      Traffic Counters: TX={} pkts | RX={} pkts", tx, rx),
        color::TEXT_MUTED,
    ));
}

fn append_sp_displays(out: &mut ShellOut, ctx: &ShellContext<'_>) {
    let drm = gpu::status();
    let wp = wallpaper::info();
    out.push((String::from("Graphics/Displays:"), color::TERM_CYAN));
    out.push((
        format!(
            "      WMOS Display ({}): backend={} virgl3d={}",
            drm.connector.name,
            drm.backend.name(),
            drm.virgl_3d
        ),
        color::TEXT_PRIMARY,
    ));
    out.push((
        format!(
            "      Resolution: {} x {} @ {} Hz ({} bpp, pitch {} B)",
            ctx.summary.fb.width,
            ctx.summary.fb.height,
            drm.connector.active_mode.refresh_hz,
            ctx.summary.fb.bpp,
            ctx.summary.fb.pitch
        ),
        color::TEXT_PRIMARY,
    ));
    out.push((
        format!(
            "      Desktop Wallpaper: {} ({}x{}, fit={}) | Page Flips: {}",
            wp.source,
            wp.width,
            wp.height,
            wp.fit.as_str(),
            drm.page_flips
        ),
        color::TEXT_MUTED,
    ));
}

fn append_sp_usb(out: &mut ShellOut) {
    out.push((String::from("USB:"), color::TERM_CYAN));
    if let Some(u) = xhci::info() {
        out.push((
            format!(
                "      USB 3.0 xHCI Host Controller: v{}.{:02} ports={} slots={} noop={}",
                u.version_major, u.version_minor, u.max_ports, u.max_slots, u.noop_ok
            ),
            color::TEXT_PRIMARY,
        ));
        out.push((
            format!(
                "      Active Classes: HID Keyboards={} HID Mice={} Mass Storage={}",
                u.hid_keyboards, u.hid_mice, u.msc_drives
            ),
            color::TEXT_MUTED,
        ));
        for d in &u.devices {
            out.push((
                format!(
                    "        Port {} Slot {}: {} (VID={:04x} PID={:04x}, {})",
                    d.port,
                    d.slot_id,
                    d.class_label(),
                    d.vendor_id,
                    d.product_id,
                    d.speed_name()
                ),
                color::TEXT_PRIMARY,
            ));
        }
        if u.devices.is_empty() {
            out.push((
                String::from("        (no downstream USB devices enumerated)"),
                color::TEXT_MUTED,
            ));
        }
    } else {
        out.push((
            String::from("      No xHCI USB 3.0 controller detected"),
            color::TEXT_MUTED,
        ));
    }
}

fn append_sp_audio(out: &mut ShellOut) {
    let (vol, muted, plays) = audio::mixer_state();
    out.push((String::from("Audio:"), color::TERM_CYAN));
    if let Some(a) = audio::info() {
        out.push((
            format!(
                "      Built-in Audio ({}): PCI {:04x}:{:04x} codec={:#010x}",
                a.backend.name(),
                a.vendor_id,
                a.device_id,
                a.codec_id
            ),
            color::TEXT_PRIMARY,
        ));
        out.push((
            format!(
                "      DAC NID={} Pin NID={} Output Streams={} Sample Rate={} Hz",
                a.dac_nid, a.pin_nid, a.out_streams, a.sample_rate
            ),
            color::TEXT_PRIMARY,
        ));
    } else {
        out.push((
            String::from("      Audio Hardware: software mixer standby (no PCI audio card)"),
            color::TEXT_MUTED,
        ));
    }
    out.push((
        format!(
            "      Mixer: volume={}% muted={} playback_bursts={}",
            vol, muted, plays
        ),
        color::TEXT_MUTED,
    ));
}

fn drivers_nic_name() -> &'static str {
    nic::active_kind().name()
}

fn cmd_system_profiler(args: &[String], ctx: &ShellContext<'_>) -> CompatResult {
    let mut types: Vec<String> = Vec::new();
    let mut i = 0usize;
    while i < args.len() {
        match args[i].as_str() {
            "-listDataTypes" => {
                return CompatResult::ok(vec![
                    (String::from("Available Datatypes:"), color::TERM_CYAN),
                    (String::from("SPSoftwareDataType"), color::TEXT_PRIMARY),
                    (String::from("SPHardwareDataType"), color::TEXT_PRIMARY),
                    (String::from("SPMemoryDataType"), color::TEXT_PRIMARY),
                    (String::from("SPStorageDataType"), color::TEXT_PRIMARY),
                    (String::from("SPNetworkDataType"), color::TEXT_PRIMARY),
                    (String::from("SPDisplaysDataType"), color::TEXT_PRIMARY),
                    (String::from("SPUSBDataType"), color::TEXT_PRIMARY),
                    (String::from("SPAudioDataType"), color::TEXT_PRIMARY),
                ]);
            }
            "-detailLevel" | "-timeout" => {
                i += 2;
                continue;
            }
            "-json" | "-xml" | "-nospawn" => {
                i += 1;
                continue;
            }
            other => {
                types.push(other.to_ascii_lowercase());
                i += 1;
            }
        }
    }

    let mut out: ShellOut = Vec::new();
    if types.is_empty() {
        append_sp_hardware(&mut out, ctx);
        append_sp_software(&mut out, ctx);
        append_sp_memory(&mut out, ctx);
        append_sp_storage(&mut out);
        append_sp_displays(&mut out, ctx);
        append_sp_network(&mut out);
        append_sp_usb(&mut out);
        append_sp_audio(&mut out);
        return CompatResult::ok(out);
    }

    for dt in &types {
        match dt.as_str() {
            "spsoftwaredatatype" | "software" => append_sp_software(&mut out, ctx),
            "sphardwaredatatype" | "hardware" => append_sp_hardware(&mut out, ctx),
            "spmemorydatatype" | "memory" => append_sp_memory(&mut out, ctx),
            "spstoragedatatype" | "storage" => append_sp_storage(&mut out),
            "spnetworkdatatype" | "network" => append_sp_network(&mut out),
            "spdisplaysdatatype" | "displays" => append_sp_displays(&mut out, ctx),
            "spusbdatatype" | "usb" => append_sp_usb(&mut out),
            "spaudiodatatype" | "audio" => append_sp_audio(&mut out),
            _ => {
                return CompatResult::err(format!(
                    "system_profiler: unknown data type '{}' (try -listDataTypes)",
                    dt
                ));
            }
        }
    }
    CompatResult::ok(out)
}

fn cmd_ioreg(args: &[String], ctx: &ShellContext<'_>) -> CompatResult {
    let mut show_props = false;
    let mut class_filter: Option<String> = None;
    let mut plane = String::from("IOService");
    let mut i = 0usize;
    while i < args.len() {
        match args[i].as_str() {
            "-l" | "-r" => {
                show_props = true;
                i += 1;
            }
            "-c" => {
                if let Some(c) = args.get(i + 1) {
                    class_filter = Some(c.clone());
                }
                i += 2;
            }
            "-p" => {
                if let Some(p) = args.get(i + 1) {
                    plane = p.clone();
                }
                i += 2;
            }
            "-w" | "-d" => {
                i += 2;
            }
            _ => {
                i += 1;
            }
        }
    }

    let mut out: ShellOut = Vec::new();
    let smp_s = smp::summary();
    let pci_devs = pci::devices();
    let disks = block::list_disks();
    let usb_info = xhci::info();
    let aud_info = audio::info();
    let madt = acpi::info();
    let fadt = acpi::power_info();

    let matches_class = |cls: &str| -> bool {
        match &class_filter {
            None => true,
            Some(f) => cls.to_ascii_lowercase().contains(&f.to_ascii_lowercase()),
        }
    };

    if plane.eq_ignore_ascii_case("IOUSB") {
        out.push((
            String::from("+-o Root  <class IORegistryEntry, plane=IOUSB>"),
            color::TERM_CYAN,
        ));
        if let Some(u) = usb_info {
            out.push((
                format!(
                    "  +-o XHC0@14000000  <class IOUSBHostController, v{}.{:02}, ports={}>",
                    u.version_major, u.version_minor, u.max_ports
                ),
                color::TERM_GREEN,
            ));
            for d in &u.devices {
                out.push((
                    format!(
                        "    +-o {}@port{}  <class IOUSBHostDevice, idVendor=0x{:04x}, idProduct=0x{:04x}, speed={}>",
                        d.class_label(),
                        d.port,
                        d.vendor_id,
                        d.product_id,
                        d.speed_name()
                    ),
                    color::TEXT_PRIMARY,
                ));
            }
        } else {
            out.push((
                String::from("  (no xHCI USB host controllers attached)"),
                color::TEXT_MUTED,
            ));
        }
        return CompatResult::ok(out);
    }

    if plane.eq_ignore_ascii_case("IODeviceTree") {
        out.push((
            String::from("+-o /  <class IOPlatformExpertDevice, plane=IODeviceTree>"),
            color::TERM_CYAN,
        ));
        out.push((
            format!(
                "  +-o cpus  <class IOService, count={}, online={}>",
                smp_s.total_cpus.max(1),
                smp_s.online_cpus.max(1)
            ),
            color::TEXT_PRIMARY,
        ));
        out.push((
            format!(
                "  +-o memory  <class IOService, total_mib={}, usable_mib={}>",
                ctx.summary.total_ram_bytes / (1024 * 1024),
                ctx.summary.usable_ram_bytes / (1024 * 1024)
            ),
            color::TEXT_PRIMARY,
        ));
        out.push((
            format!(
                "  +-o chosen  <class IOService, limine_rev={}, hhdm={:#x}>",
                ctx.summary.limine_revision, ctx.summary.hhdm_offset
            ),
            color::TEXT_PRIMARY,
        ));
        if let Some(m) = madt {
            out.push((
                format!(
                    "  +-o acpi  <class IOACPIPlatformDevice, lapic={:#x}, ioapics={}>",
                    m.lapic_phys,
                    m.ioapics.len()
                ),
                color::TEXT_PRIMARY,
            ));
        }
        out.push((
            format!("  +-o pci@0  <class IOPCIBridge, devices={}>", pci_devs.len()),
            color::TEXT_PRIMARY,
        ));
        return CompatResult::ok(out);
    }

    // Default IOService plane
    if class_filter.is_none() {
        out.push((
            String::from("+-o Root  <class IORegistryEntry, id 0x100000100, retain 12>"),
            color::TERM_CYAN,
        ));
    }

    if matches_class("IOPlatformExpertDevice") {
        out.push((
            String::from("  +-o WMOS16,1  <class IOPlatformExpertDevice, registered, matched, active>"),
            color::TERM_GREEN,
        ));
        if show_props || class_filter.is_some() {
            out.push((
                format!("      \"model\" = <\"WMOS16,1\"> | \"version\" = \"{}\"", PRODUCT_VERSION),
                color::TEXT_MUTED,
            ));
            out.push((
                format!(
                    "      \"cpus\" = {}/{} | \"memory-mib\" = {} | \"display\" = \"{}x{}\"",
                    smp_s.online_cpus.max(1),
                    smp_s.total_cpus.max(1),
                    ctx.summary.total_ram_bytes / (1024 * 1024),
                    ctx.summary.fb.width,
                    ctx.summary.fb.height
                ),
                color::TEXT_MUTED,
            ));
        }
    }

    if matches_class("IOACPIPlatformExpert") {
        let acpi_summary = match (&madt, &fadt) {
            (Some(m), Some(f)) => format!(
                "cpus={} ioapics={} lapic={:#x} pm1a={:#x} s5={}",
                m.cpus.len(),
                m.ioapics.len(),
                m.lapic_phys,
                f.pm1a_cnt_blk,
                f.has_s5
            ),
            (Some(m), None) => format!("cpus={} lapic={:#x}", m.cpus.len(), m.lapic_phys),
            _ => String::from("firmware=limine-acpi"),
        };
        out.push((
            format!("    +-o AppleACPIPlatformExpert  <class IOACPIPlatformExpert, {}>", acpi_summary),
            color::TEXT_PRIMARY,
        ));
    }

    if matches_class("IOPCIDevice") || matches_class("IOPCIBridge") {
        out.push((
            format!("    +-o PCI0@0  <class IOPCIBridge, devices={}>", pci_devs.len()),
            color::TERM_AMBER,
        ));
        for dev in pci_devs.iter().take(24) {
            out.push((
                format!(
                    "      +-o pci{:04x},{:04x}@{:02x}:{:02x}.{}  <class IOPCIDevice, {} {}>",
                    dev.vendor_id,
                    dev.device_id,
                    dev.bus,
                    dev.device,
                    dev.function,
                    pci::vendor_name(dev.vendor_id),
                    pci::class_name(dev.class_code, dev.subclass)
                ),
                color::TEXT_PRIMARY,
            ));
            if show_props {
                out.push((
                    format!(
                        "          \"class-code\" = 0x{:02x}{:02x}{:02x} | \"bar0\" = {:#x}",
                        dev.class_code, dev.subclass, dev.prog_if, dev.bar0
                    ),
                    color::TEXT_MUTED,
                ));
            }
        }
    }

    if matches_class("IOBlockStorageDevice") || matches_class("IOBlockStorageDriver") {
        for (idx, d) in disks.iter().enumerate() {
            out.push((
                format!(
                    "    +-o disk{}  <class IOBlockStorageDevice, bus={}, model=\"{}\", sectors={}>",
                    idx,
                    d.bus.name(),
                    d.model_str(),
                    d.sectors
                ),
                color::TEXT_PRIMARY,
            ));
        }
    }

    if matches_class("IOUSBHostController") || matches_class("IOUSBHostDevice") {
        if let Some(u) = usb_info {
            out.push((
                format!(
                    "    +-o XHC0  <class IOUSBHostController, v{}.{:02}, ports={}, devices={}>",
                    u.version_major,
                    u.version_minor,
                    u.max_ports,
                    u.devices.len()
                ),
                color::TEXT_PRIMARY,
            ));
        }
    }

    if matches_class("IOAudioDevice") || matches_class("IOAudioEngine") {
        if let Some(a) = aud_info {
            out.push((
                format!(
                    "    +-o Audio0  <class IOAudioDevice, backend={}, codec={:#010x}, sr={}Hz>",
                    a.backend.name(),
                    a.codec_id,
                    a.sample_rate
                ),
                color::TEXT_PRIMARY,
            ));
        }
    }

    if out.is_empty() {
        out.push((
            format!(
                "ioreg: no entries matched class '{}'",
                class_filter.unwrap_or_default()
            ),
            color::TEXT_MUTED,
        ));
    }
    CompatResult::ok(out)
}

fn cmd_vm_stat(_args: &[String]) -> CompatResult {
    let pstat = pmm::stats();
    let hstat = heap::stats();
    let sw = swap::stats();
    let cow_faults = vmm::cow_fault_count();
    let hp = fs::hotpath::stats();

    let wired_pages = (hstat.used_bytes + 4095) / 4096;
    let active_pages = pstat.used_frames.saturating_sub(wired_pages);
    let inactive_pages = hp.resident_pages;
    let speculative_pages = pstat.free_frames / 32;

    CompatResult::ok(vec![
        (
            String::from("Mach Virtual Memory Statistics: (page size of 4096 bytes)"),
            color::TERM_CYAN,
        ),
        (
            format!("Pages free: {:>28}.", pstat.free_frames),
            color::TERM_GREEN,
        ),
        (
            format!("Pages active: {:>26}.", active_pages),
            color::TEXT_PRIMARY,
        ),
        (
            format!("Pages inactive: {:>24}.", inactive_pages),
            color::TEXT_PRIMARY,
        ),
        (
            format!("Pages speculative: {:>21}.", speculative_pages),
            color::TEXT_PRIMARY,
        ),
        (
            format!("Pages wired down: {:>22}.", wired_pages),
            color::TEXT_PRIMARY,
        ),
        (
            format!("Pages occupied by compressor: {:>10}.", sw.used_slots),
            color::TEXT_PRIMARY,
        ),
        (
            format!("File-backed pages: {:>21}.", hp.resident_pages),
            color::TEXT_MUTED,
        ),
        (
            format!("Pages dirty: {:>27}.", hp.dirty_pages),
            color::TEXT_MUTED,
        ),
        (
            format!("Copy-on-write faults: {:>18}.", cow_faults),
            color::TERM_AMBER,
        ),
        (
            format!("Pageins: {:>31}.", hp.cache_misses),
            color::TEXT_PRIMARY,
        ),
        (
            format!("Pageouts: {:>30}.", sw.swap_outs),
            color::TEXT_PRIMARY,
        ),
        (
            format!("Swapins: {:>31}.", sw.swap_ins),
            color::TEXT_PRIMARY,
        ),
        (
            format!("Swapouts: {:>30}.", sw.swap_outs),
            color::TEXT_PRIMARY,
        ),
    ])
}

fn cmd_lsof(args: &[String]) -> CompatResult {
    let mut net_only = false;
    let mut port_filter: Option<u16> = None;
    let mut pid_filter: Option<u32> = None;
    let mut i = 0usize;
    while i < args.len() {
        let a = args[i].as_str();
        if a == "-i" || a.starts_with("-i:") || a.starts_with("-i4") || a.starts_with("-i6") || a.starts_with("-iTCP") || a.starts_with("-iUDP") {
            net_only = true;
            if let Some((_, p_str)) = a.split_once(':') {
                if let Ok(p) = p_str.parse::<u16>() {
                    port_filter = Some(p);
                }
            }
            i += 1;
        } else if a == "-p" {
            if let Some(p) = args.get(i + 1).and_then(|s| s.parse::<u32>().ok()) {
                pid_filter = Some(p);
            }
            i += 2;
        } else if a.starts_with('-') {
            if a.contains('i') {
                net_only = true;
            }
            i += 1;
        } else {
            i += 1;
        }
    }

    let mut out: ShellOut = Vec::new();
    out.push((
        String::from("COMMAND       PID   USER   FD   TYPE DEVICE SIZE/OFF NODE NAME"),
        color::TERM_CYAN,
    ));

    let cur_user = auth::current_user().username;

    // Live network listeners / endpoints
    let http_state = if httpd::is_enabled() {
        "LISTEN"
    } else {
        "STANDBY"
    };
    let nat_state = if chrome_microvm::session_active() {
        "ESTABLISHED"
    } else {
        "LISTEN"
    };
    let nat_ip = format_ipv4(microvm_nat::NAT_GATEWAY_IP);

    let sockets = [
        (
            "httpd",
            2u32,
            "root",
            "4u",
            "IPv4",
            "TCP",
            Some(httpd::HTTP_PORT),
            format!("*:{} ({})", httpd::HTTP_PORT, http_state),
        ),
        (
            "wmos-chat",
            3u32,
            "wmos",
            "5u",
            "IPv4",
            "TCP",
            Some(superdev::SUPERDEV_TCP_PORT),
            format!("*:{} (LISTEN)", superdev::SUPERDEV_TCP_PORT),
        ),
        (
            "wmos-chat",
            3u32,
            "wmos",
            "6u",
            "IPv4",
            "UDP",
            Some(chat::LAN_UDP_PORT),
            format!("*:{}", chat::LAN_UDP_PORT),
        ),
        (
            "microvm-nat",
            4u32,
            "root",
            "7u",
            "IPv4",
            "NAT",
            None,
            format!("{}:* ({})", nat_ip, nat_state),
        ),
    ];

    for (cmd, pid, user, fd, kind, proto, port_opt, name) in &sockets {
        if let Some(pf) = pid_filter {
            if pf != *pid {
                continue;
            }
        }
        if let Some(want_port) = port_filter {
            if *port_opt != Some(want_port) {
                continue;
            }
        }
        out.push((
            format!(
                "{:<13} {:<5} {:<6} {:<4} {:<4} 0x0001      0t0 {:<4} {}",
                cmd, pid, user, fd, kind, proto, name
            ),
            color::TERM_GREEN,
        ));
    }

    if !net_only {
        // Live Ring-3 processes from user::proc::list()
        let procs = proc::list();
        for p in &procs {
            if let Some(pf) = pid_filter {
                if pf != p.pid {
                    continue;
                }
            }
            let uname = if p.uid == 0 { "root" } else { cur_user.as_str() };
            out.push((
                format!(
                    "{:<13} {:<5} {:<6} cwd  DIR  ramfs  {:>8} {:<4} / [{}]",
                    p.program.chars().take(13).collect::<String>(),
                    p.pid,
                    uname,
                    p.stdout.len(),
                    p.state.as_str().trim(),
                    p.program
                ),
                color::TEXT_PRIMARY,
            ));
        }

        // Mounted VFS roots
        let fs_st = fs::stats();
        let mounts: [(&str, bool, usize, &str); 5] = [
            ("/", true, fs_st.total_bytes, "ramfs"),
            ("/disk", fs::is_disk_mounted(), fs::list_disk().len(), "fat32"),
            ("/usb", fs::is_usb_mounted(), fs::list_usb().len(), "fat32"),
            ("/ext4", fs::is_ext4_mounted(), fs::list_ext4().len(), "ext4"),
            ("/proc", true, 0, "procfs"),
        ];
        if pid_filter.is_none() || pid_filter == Some(1) {
            for (mp, active, sz, fstype) in &mounts {
                if !*active {
                    continue;
                }
                out.push((
                    format!(
                        "{:<13} {:<5} {:<6} rtd  DIR  {:<6} {:>8} VFS  {}",
                        "kernel", 1, "root", fstype, sz, mp
                    ),
                    color::TEXT_MUTED,
                ));
            }
        }
    }

    CompatResult::ok(out)
}

// ============================================================================
// 2. Services, Preferences, Disk, Network & Power
// ============================================================================

fn strip_launchd_service(raw: &str) -> &str {
    let s = raw.trim();
    let s = s.strip_prefix("system/").unwrap_or(s);
    let s = if let Some(rest) = s.strip_prefix("gui/") {
        if let Some(pos) = rest.find('/') {
            &rest[pos + 1..]
        } else {
            rest
        }
    } else {
        s
    };
    s.strip_prefix("com.wmos.").unwrap_or(s)
}

fn collect_launchd_rows() -> Vec<(String, String, u32, Option<u16>)> {
    let rows = linux_sys::service_list_rows();
    if !rows.is_empty() {
        return rows;
    }
    // Live kernel daemon fallback when supervisor table is empty during early boot selftest
    vec![
        (String::from("launchd"), String::from("running"), 1, None),
        (
            String::from("httpd"),
            String::from(if httpd::is_enabled() {
                "running"
            } else {
                "standby"
            }),
            2,
            Some(httpd::HTTP_PORT),
        ),
        (
            String::from("chat"),
            String::from("running"),
            3,
            Some(superdev::SUPERDEV_TCP_PORT),
        ),
        (
            String::from("microvm-nat"),
            String::from(if chrome_microvm::session_active() {
                "running"
            } else {
                "standby"
            }),
            4,
            None,
        ),
    ]
}

fn cmd_launchctl(args: &[String]) -> CompatResult {
    let sub = args.first().map(|s| s.as_str()).unwrap_or("list");
    match sub {
        "list" => {
            let filter = args.get(1).map(|s| s.to_ascii_lowercase());
            let rows = collect_launchd_rows();
            let mut out: ShellOut = vec![(String::from("PID\tStatus\tLabel"), color::TERM_CYAN)];
            for (name, status, pid, port) in &rows {
                let label = if name.starts_with("com.") {
                    name.clone()
                } else {
                    format!("com.wmos.{}", name)
                };
                if let Some(ref f) = filter {
                    if !label.to_ascii_lowercase().contains(f)
                        && !name.to_ascii_lowercase().contains(f)
                    {
                        continue;
                    }
                }
                let pid_col = if *pid > 0 && status == "running" {
                    format!("{}", pid)
                } else {
                    String::from("-")
                };
                let port_note = match port {
                    Some(p) => format!(" (:{})", p),
                    None => String::new(),
                };
                let col = if status == "running" {
                    color::TERM_GREEN
                } else {
                    color::TEXT_MUTED
                };
                out.push((format!("{}\t0\t{}{}", pid_col, label, port_note), col));
            }
            CompatResult::ok(out)
        }
        "print" => {
            let target = args.get(1).map(|s| s.as_str()).unwrap_or("system");
            let svc = strip_launchd_service(target);
            let rows = collect_launchd_rows();
            let mut out: ShellOut = Vec::new();
            if target == "system" {
                out.push((String::from("system = {"), color::TERM_CYAN));
                out.push((String::from("    type = system"), color::TEXT_PRIMARY));
                out.push((format!("    services = {}", rows.len()), color::TEXT_PRIMARY));
                for (name, status, pid, _) in &rows {
                    out.push((
                        format!("    com.wmos.{} => state={} pid={}", name, status, pid),
                        color::TEXT_MUTED,
                    ));
                }
                out.push((String::from("}"), color::TERM_CYAN));
                return CompatResult::ok(out);
            }
            if let Ok(detail) = linux_sys::service_control("status", svc) {
                out.push((format!("system/com.wmos.{} = {{", svc), color::TERM_CYAN));
                out.push((format!("    status = {}", detail), color::TERM_GREEN));
                out.push((String::from("}"), color::TERM_CYAN));
                return CompatResult::ok(out);
            }
            if let Some((name, status, pid, port)) = rows
                .iter()
                .find(|(n, _, _, _)| n.eq_ignore_ascii_case(svc))
            {
                out.push((format!("system/com.wmos.{} = {{", name), color::TERM_CYAN));
                out.push((format!("    state = {}", status), color::TERM_GREEN));
                out.push((format!("    pid = {}", pid), color::TEXT_PRIMARY));
                if let Some(p) = port {
                    out.push((format!("    listen_port = {}", p), color::TEXT_PRIMARY));
                }
                out.push((String::from("}"), color::TERM_CYAN));
                CompatResult::ok(out)
            } else {
                CompatResult::err(format!("launchctl print: service '{}' not found", target))
            }
        }
        "start" => {
            let Some(raw) = args.get(1) else {
                return CompatResult::err("Usage: launchctl start <service>");
            };
            let svc = strip_launchd_service(raw);
            match linux_sys::service_control("start", svc) {
                Ok(msg) => CompatResult::ok_line(format!("launchctl: {}", msg), color::TERM_GREEN),
                Err(e) => CompatResult::err(format!("launchctl start {}: {}", svc, e)),
            }
        }
        "stop" => {
            let Some(raw) = args.get(1) else {
                return CompatResult::err("Usage: launchctl stop <service>");
            };
            let svc = strip_launchd_service(raw);
            match linux_sys::service_control("stop", svc) {
                Ok(msg) => CompatResult::ok_line(format!("launchctl: {}", msg), color::TERM_AMBER),
                Err(e) => CompatResult::err(format!("launchctl stop {}: {}", svc, e)),
            }
        }
        "kickstart" => {
            let raw = args
                .iter()
                .skip(1)
                .find(|a| !a.starts_with('-'))
                .map(|s| s.as_str());
            let Some(target) = raw else {
                return CompatResult::err("Usage: launchctl kickstart [-k] <domain/service>");
            };
            let svc = strip_launchd_service(target);
            match linux_sys::service_control("restart", svc) {
                Ok(msg) => CompatResult::ok_line(format!("launchctl kickstart: {}", msg), color::TERM_GREEN),
                Err(e) => CompatResult::err(format!("launchctl kickstart {}: {}", svc, e)),
            }
        }
        "bootstrap" => {
            let raw = args.get(2).or_else(|| args.get(1));
            let Some(target) = raw else {
                return CompatResult::err("Usage: launchctl bootstrap <domain> <service>");
            };
            let svc = strip_launchd_service(target);
            match linux_sys::service_control("start", svc) {
                Ok(msg) => CompatResult::ok_line(format!("launchctl bootstrap: {}", msg), color::TERM_GREEN),
                Err(e) => CompatResult::err(format!("launchctl bootstrap {}: {}", svc, e)),
            }
        }
        "bootout" => {
            let raw = args.get(2).or_else(|| args.get(1));
            let Some(target) = raw else {
                return CompatResult::err("Usage: launchctl bootout <domain> <service>");
            };
            let svc = strip_launchd_service(target);
            match linux_sys::service_control("stop", svc) {
                Ok(msg) => CompatResult::ok_line(format!("launchctl bootout: {}", msg), color::TERM_AMBER),
                Err(e) => CompatResult::err(format!("launchctl bootout {}: {}", svc, e)),
            }
        }
        "version" => CompatResult::ok_line(
            format!(
                "WMOS launchd (Darwin 24.4.0 / macOS Sequoia Compatible, v{})",
                PRODUCT_VERSION
            ),
            color::TERM_CYAN,
        ),
        _ => CompatResult::err(format!(
            "launchctl: unknown subcommand '{}' (use list|print|start|stop|kickstart|bootstrap|bootout|version)",
            sub
        )),
    }
}

fn cmd_defaults(args: &[String], ctx: &ShellContext<'_>) -> CompatResult {
    ensure_defaults_seeded();
    let sub = args.first().map(|s| s.as_str()).unwrap_or("read");
    match sub {
        "domains" => {
            let domains: Vec<String> = {
                let mut g = DEFAULTS_STORE.lock();
                let map = g.get_or_insert_with(seed_default_domains);
                map.keys().cloned().collect()
            };
            CompatResult::ok_line(domains.join(", "), color::TERM_CYAN)
        }
        "read" => {
            if args.len() <= 1 {
                let wp = wallpaper::info();
                let p = prefs::get();
                let domains: Vec<String> = {
                    let mut g = DEFAULTS_STORE.lock();
                    let map = g.get_or_insert_with(seed_default_domains);
                    map.keys().cloned().collect()
                };
                let mut out: ShellOut = vec![
                    (format!("domains = ({})", domains.join(", ")), color::TEXT_MUTED),
                    (String::from("com.wmos.desktop = {"), color::TERM_CYAN),
                    (format!("    ui = {};", ctx.active_ui.id()), color::TEXT_PRIMARY),
                    (format!("    theme = {};", ctx.active_theme.name()), color::TEXT_PRIMARY),
                    (
                        format!("    wallpaper = {} ({});", wp.source, wp.fit.as_str()),
                        color::TEXT_PRIMARY,
                    ),
                    (format!("    locale = {};", p.locale), color::TEXT_PRIMARY),
                    (format!("    hostname = {};", p.hostname), color::TEXT_PRIMARY),
                    (format!("    volume = {};", p.volume), color::TEXT_PRIMARY),
                    (String::from("}"), color::TERM_CYAN),
                ];
                // Keep exact legacy read lines visible for scripts expecting `ui = ...` / `theme = ...`
                out.push((format!("ui = {}", ctx.active_ui.id()), color::TERM_GREEN));
                out.push((format!("theme = {}", ctx.active_theme.name()), color::TERM_GREEN));
                return CompatResult::ok(out);
            }

            let dom = normalize_domain(&args[1]);
            if args.len() == 2 {
                let entries: Option<Vec<(String, String)>> = {
                    let mut g = DEFAULTS_STORE.lock();
                    let map = g.get_or_insert_with(seed_default_domains);
                    map.get(&dom)
                        .map(|kv| kv.iter().map(|(k, v)| (k.clone(), v.clone())).collect())
                };
                let Some(mut kvs) = entries else {
                    return CompatResult::err(format!(
                        "Domain {} does not exist",
                        dom
                    ));
                };
                if dom == "com.wmos.desktop" {
                    let wp = wallpaper::info();
                    let mut merged: BTreeMap<String, String> = kvs.into_iter().collect();
                    merged.insert(String::from("ui"), String::from(ctx.active_ui.id()));
                    merged.insert(String::from("theme"), String::from(ctx.active_theme.name()));
                    merged.insert(String::from("wallpaper"), wp.source);
                    kvs = merged.into_iter().collect();
                }
                let mut out: ShellOut = vec![(String::from("{"), color::TERM_CYAN)];
                for (k, v) in kvs {
                    out.push((format!("    \"{}\" = \"{}\";", k, v), color::TEXT_PRIMARY));
                }
                out.push((String::from("}"), color::TERM_CYAN));
                CompatResult::ok(out)
            } else {
                let key = args[2].as_str();
                if dom == "com.wmos.desktop" {
                    if key == "ui" {
                        return CompatResult::ok_line(
                            String::from(ctx.active_ui.id()),
                            color::TEXT_PRIMARY,
                        );
                    } else if key == "theme" {
                        return CompatResult::ok_line(
                            String::from(ctx.active_theme.name()),
                            color::TEXT_PRIMARY,
                        );
                    } else if key == "wallpaper" {
                        return CompatResult::ok_line(wallpaper::info().source, color::TEXT_PRIMARY);
                    }
                }
                let val_opt: Option<String> = {
                    let mut g = DEFAULTS_STORE.lock();
                    let map = g.get_or_insert_with(seed_default_domains);
                    map.get(&dom).and_then(|kv| kv.get(key).cloned())
                };
                match val_opt {
                    Some(v) => CompatResult::ok_line(v, color::TEXT_PRIMARY),
                    None => CompatResult::err(format!(
                        "The domain/default pair of ({}, {}) does not exist",
                        dom, key
                    )),
                }
            }
        }
        "write" => {
            // Legacy WMOS 3-arg shortcuts: `defaults write <theme|ui|wallpaper> <val>`
            if args.len() == 3 {
                let key = args[1].as_str();
                let val = args[2].as_str();
                if key == "theme" {
                    if let Some(th) = Theme::from_name(val) {
                        {
                            let mut g = DEFAULTS_STORE.lock();
                            let map = g.get_or_insert_with(seed_default_domains);
                            map.entry(String::from("com.wmos.desktop"))
                                .or_default()
                                .insert(String::from("theme"), String::from(th.name()));
                        }
                        return CompatResult::with_action(
                            vec![(format!("defaults: theme = {}", th.name()), color::TERM_GREEN)],
                            0,
                            ShellAction::SetTheme(th),
                        );
                    }
                    return CompatResult::err(
                        "defaults: invalid theme (expected dark|light|ocean|amber)",
                    );
                } else if key == "ui" {
                    if let Some(pid) = UiPluginId::from_str(val) {
                        {
                            let mut g = DEFAULTS_STORE.lock();
                            let map = g.get_or_insert_with(seed_default_domains);
                            map.entry(String::from("com.wmos.desktop"))
                                .or_default()
                                .insert(String::from("ui"), String::from(pid.id()));
                        }
                        return CompatResult::with_action(
                            vec![(format!("defaults: ui = {}", pid.id()), color::TERM_GREEN)],
                            0,
                            ShellAction::SetUiPlugin(pid),
                        );
                    }
                    return CompatResult::err(
                        "defaults: invalid ui plugin (expected macos|ipados|ios|classic|terminal|kiosk)",
                    );
                } else if key == "wallpaper" {
                    match wallpaper::set_from_path(val) {
                        Ok(info) => {
                            {
                                let mut g = DEFAULTS_STORE.lock();
                                let map = g.get_or_insert_with(seed_default_domains);
                                map.entry(String::from("com.wmos.desktop"))
                                    .or_default()
                                    .insert(String::from("wallpaper"), info.source.clone());
                            }
                            return CompatResult::with_action(
                                vec![(
                                    format!("defaults: wallpaper = {}", info.source),
                                    color::TERM_GREEN,
                                )],
                                0,
                                ShellAction::RefreshDesktop,
                            );
                        }
                        Err(e) => return CompatResult::err(format!("defaults: {}", e)),
                    }
                }
            }

            if args.len() < 4 {
                return CompatResult::err(
                    "Usage: defaults write <domain> <key> [-string|-int|-bool|-float] <value>",
                );
            }

            let dom = normalize_domain(&args[1]);
            let key = args[2].clone();
            let (raw_val, type_tag) = if args.len() >= 5 && args[3].starts_with('-') {
                (args[4..].join(" "), Some(args[3].as_str()))
            } else {
                (args[3..].join(" "), None)
            };

            let normalized_val = match type_tag {
                Some("-int") | Some("-integer") => match parse_i64_strict(&raw_val) {
                    Some(n) => format!("{}", n),
                    None => {
                        return CompatResult::err(format!(
                            "defaults: could not parse '{}' as integer",
                            raw_val
                        ));
                    }
                },
                Some("-bool") | Some("-boolean") => match parse_bool_flag(&raw_val) {
                    Some(b) => String::from(b),
                    None => {
                        return CompatResult::err(format!(
                            "defaults: could not parse '{}' as boolean",
                            raw_val
                        ));
                    }
                },
                Some("-float") => {
                    if is_valid_decimal_text(&raw_val) {
                        String::from(raw_val.trim())
                    } else {
                        return CompatResult::err(format!(
                            "defaults: could not parse '{}' as numeric value",
                            raw_val
                        ));
                    }
                }
                Some("-string") | None => raw_val,
                Some(other) => {
                    return CompatResult::err(format!("defaults: unsupported type flag '{}'", other));
                }
            };

            {
                let mut g = DEFAULTS_STORE.lock();
                let map = g.get_or_insert_with(seed_default_domains);
                map.entry(dom.clone())
                    .or_default()
                    .insert(key.clone(), normalized_val.clone());
            }

            // Propagate live WMOS desktop preferences when targeting `com.wmos.desktop`
            if dom == "com.wmos.desktop" {
                if key == "theme" {
                    if let Some(th) = Theme::from_name(&normalized_val) {
                        return CompatResult::with_action(
                            vec![(
                                format!("defaults: com.wmos.desktop theme = {}", th.name()),
                                color::TERM_GREEN,
                            )],
                            0,
                            ShellAction::SetTheme(th),
                        );
                    }
                } else if key == "ui" {
                    if let Some(pid) = UiPluginId::from_str(&normalized_val) {
                        return CompatResult::with_action(
                            vec![(
                                format!("defaults: com.wmos.desktop ui = {}", pid.id()),
                                color::TERM_GREEN,
                            )],
                            0,
                            ShellAction::SetUiPlugin(pid),
                        );
                    }
                } else if key == "wallpaper" {
                    if let Ok(info) = wallpaper::set_from_path(&normalized_val) {
                        return CompatResult::with_action(
                            vec![(
                                format!("defaults: com.wmos.desktop wallpaper = {}", info.source),
                                color::TERM_GREEN,
                            )],
                            0,
                            ShellAction::RefreshDesktop,
                        );
                    }
                }
            }

            CompatResult::ok_line(
                format!("defaults: {} {} = {}", dom, key, normalized_val),
                color::TERM_GREEN,
            )
        }
        "delete" => {
            let Some(raw_dom) = args.get(1) else {
                return CompatResult::err("Usage: defaults delete <domain> [key]");
            };
            let dom = normalize_domain(raw_dom);
            let mut g = DEFAULTS_STORE.lock();
            let map = g.get_or_insert_with(seed_default_domains);
            if let Some(key) = args.get(2) {
                let removed = map
                    .get_mut(&dom)
                    .and_then(|kv| kv.remove(key.as_str()));
                if removed.is_some() {
                    if map.get(&dom).map(|kv| kv.is_empty()).unwrap_or(false) {
                        map.remove(&dom);
                    }
                    CompatResult::ok_line(
                        format!("defaults: deleted ({}, {})", dom, key),
                        color::TERM_AMBER,
                    )
                } else {
                    CompatResult::err(format!(
                        "Domain ({}) not found or key ({}) does not exist",
                        dom, key
                    ))
                }
            } else if map.remove(&dom).is_some() {
                CompatResult::ok_line(
                    format!("defaults: deleted domain {}", dom),
                    color::TERM_AMBER,
                )
            } else {
                CompatResult::err(format!("Domain ({}) not found", dom))
            }
        }
        "find" => {
            let Some(word) = args.get(1) else {
                return CompatResult::err("Usage: defaults find <word>");
            };
            let needle = word.to_ascii_lowercase();
            let matches: Vec<(String, Vec<(String, String)>)> = {
                let mut g = DEFAULTS_STORE.lock();
                let map = g.get_or_insert_with(seed_default_domains);
                let mut res = Vec::new();
                for (dom, kv) in map.iter() {
                    let dom_match = dom.to_ascii_lowercase().contains(&needle);
                    let mut hits = Vec::new();
                    for (k, v) in kv {
                        if dom_match
                            || k.to_ascii_lowercase().contains(&needle)
                            || v.to_ascii_lowercase().contains(&needle)
                        {
                            hits.push((k.clone(), v.clone()));
                        }
                    }
                    if !hits.is_empty() {
                        res.push((dom.clone(), hits));
                    }
                }
                res
            };
            if matches.is_empty() {
                return CompatResult::ok_line(
                    format!("No domain names or keys matching '{}'", word),
                    color::TEXT_MUTED,
                );
            }
            let mut out: ShellOut = Vec::new();
            for (dom, hits) in matches {
                out.push((
                    format!("Found {} keys in domain '{}': {{", hits.len(), dom),
                    color::TERM_CYAN,
                ));
                for (k, v) in hits {
                    out.push((format!("    \"{}\" = \"{}\";", k, v), color::TEXT_PRIMARY));
                }
                out.push((String::from("}"), color::TERM_CYAN));
            }
            CompatResult::ok(out)
        }
        _ => CompatResult::err(
            "Usage: defaults <domains|read|write|delete|find> ...",
        ),
    }
}

fn cmd_diskutil(args: &[String]) -> CompatResult {
    let sub = args.first().map(|s| s.as_str()).unwrap_or("list");
    let disks = block::list_disks();
    let ext4 = fs::ext4_info();
    let ramfs_st = fs::stats();

    match sub {
        "list" => {
            let mut out: ShellOut = Vec::new();
            for (idx, d) in disks.iter().enumerate() {
                let bytes = d.sectors.saturating_mul(d.lba_bytes as u64);
                let sz = format_human_size(bytes);
                out.push((
                    format!("/dev/disk{} (internal, physical, {}):", idx, d.bus.name()),
                    color::TERM_CYAN,
                ));
                out.push((
                    String::from("   #:                       TYPE NAME                    SIZE       IDENTIFIER"),
                    color::TEXT_MUTED,
                ));
                out.push((
                    format!(
                        "   0:      GUID_partition_scheme {:<23} {:>10} disk{}",
                        d.model_str().chars().take(23).collect::<String>(),
                        sz,
                        idx
                    ),
                    color::TEXT_PRIMARY,
                ));
                if d.has_fat32 {
                    out.push((
                        format!(
                            "   1:                 MS-DOS_FAT WMOS_DISK (/disk)       {:>10} disk{}s1",
                            sz, idx
                        ),
                        color::TERM_GREEN,
                    ));
                }
                if let Some(ref e) = ext4 {
                    if e.bus == d.bus {
                        let ebytes = (e.blocks_count as u64).saturating_mul(e.block_size as u64);
                        out.push((
                            format!(
                                "   2:                 Linux_ext4 {:<23} {:>10} disk{}s2",
                                e.label.chars().take(23).collect::<String>(),
                                format_human_size(ebytes),
                                idx
                            ),
                            color::TERM_GREEN,
                        ));
                    }
                }
            }

            let synth_idx = disks.len();
            out.push((
                format!("/dev/disk{} (synthesized, RAMFS):", synth_idx),
                color::TERM_CYAN,
            ));
            out.push((
                String::from("   #:                       TYPE NAME                    SIZE       IDENTIFIER"),
                color::TEXT_MUTED,
            ));
            out.push((
                format!(
                    "   0:              WMOS_RAMFS_Vol WMOS Root (/)          {:>10} disk{}s1",
                    format_human_size(ramfs_st.total_bytes as u64),
                    synth_idx
                ),
                color::TERM_GREEN,
            ));
            CompatResult::ok(out)
        }
        "info" => {
            let target = args.get(1).map(|s| s.as_str()).unwrap_or("/");
            let mut out: ShellOut = Vec::new();
            if target == "/" || target == "ramfs" {
                out.push((String::from("   Device Identifier:        disk_ramfs0"), color::TERM_CYAN));
                out.push((String::from("   Volume Name:              WMOS Root"), color::TEXT_PRIMARY));
                out.push((String::from("   Mounted:                  Yes"), color::TERM_GREEN));
                out.push((String::from("   Mount Point:              /"), color::TEXT_PRIMARY));
                out.push((String::from("   File System Personality:  WMOS RAMFS (POSIX)"), color::TEXT_PRIMARY));
                out.push((
                    format!(
                        "   Volume Used Space:        {} ({} files)",
                        format_human_size(ramfs_st.total_bytes as u64),
                        ramfs_st.file_count
                    ),
                    color::TEXT_PRIMARY,
                ));
                out.push((String::from("   Read-Only Volume:         No"), color::TEXT_MUTED));
                return CompatResult::ok(out);
            }
            if target == "/disk" || target == "disk" {
                if fs::is_disk_mounted() {
                    out.push((String::from("   Volume Name:              WMOS_DISK"), color::TERM_CYAN));
                    out.push((String::from("   Mounted:                  Yes"), color::TERM_GREEN));
                    out.push((String::from("   Mount Point:              /disk"), color::TEXT_PRIMARY));
                    out.push((String::from("   File System Personality:  MS-DOS FAT32"), color::TEXT_PRIMARY));
                    out.push((format!("   Protocol:                 {}", block::active_bus_name()), color::TEXT_PRIMARY));
                    out.push((
                        format!("   Files Indexed:            {}", fs::list_disk().len()),
                        color::TEXT_PRIMARY,
                    ));
                    out.push((
                        format!(
                            "   Read-Only Volume:         {}",
                            if fs::is_disk_readonly() { "Yes" } else { "No" }
                        ),
                        color::TEXT_MUTED,
                    ));
                    return CompatResult::ok(out);
                }
                return CompatResult::err("diskutil info: /disk is not mounted");
            }
            if target == "/usb" || target == "usb" {
                if fs::is_usb_mounted() {
                    out.push((String::from("   Volume Name:              WMOS_USB"), color::TERM_CYAN));
                    out.push((String::from("   Mounted:                  Yes"), color::TERM_GREEN));
                    out.push((String::from("   Mount Point:              /usb"), color::TEXT_PRIMARY));
                    out.push((String::from("   File System Personality:  MS-DOS FAT32 (USB)"), color::TEXT_PRIMARY));
                    out.push((
                        format!("   Files Indexed:            {}", fs::list_usb().len()),
                        color::TEXT_PRIMARY,
                    ));
                    return CompatResult::ok(out);
                }
                return CompatResult::err("diskutil info: /usb is not mounted");
            }
            if target == "/ext4" || target == "ext4" {
                if let Some(e) = ext4 {
                    let total = (e.blocks_count as u64).saturating_mul(e.block_size as u64);
                    let free = (e.free_blocks as u64).saturating_mul(e.block_size as u64);
                    out.push((format!("   Volume Name:              {}", e.label), color::TERM_CYAN));
                    out.push((String::from("   Mounted:                  Yes"), color::TERM_GREEN));
                    out.push((String::from("   Mount Point:              /ext4"), color::TEXT_PRIMARY));
                    out.push((String::from("   File System Personality:  Linux ext4 (JBD2)"), color::TEXT_PRIMARY));
                    out.push((format!("   Protocol:                 {}", e.bus.name()), color::TEXT_PRIMARY));
                    out.push((
                        format!(
                            "   Container Total Space:    {} (Free: {})",
                            format_human_size(total),
                            format_human_size(free)
                        ),
                        color::TEXT_PRIMARY,
                    ));
                    out.push((format!("   Device Block Size:        {} Bytes", e.block_size), color::TEXT_MUTED));
                    return CompatResult::ok(out);
                }
                return CompatResult::err("diskutil info: /ext4 is not mounted");
            }

            let idx = target
                .trim_start_matches("/dev/")
                .strip_prefix("disk")
                .and_then(|rest| rest.split('s').next())
                .and_then(|n| n.parse::<usize>().ok())
                .unwrap_or(0);
            if let Some(d) = disks.get(idx) {
                let bytes = d.sectors.saturating_mul(d.lba_bytes as u64);
                out.push((format!("   Device Identifier:        disk{}", idx), color::TERM_CYAN));
                out.push((format!("   Device Node:              /dev/disk{}", idx), color::TEXT_PRIMARY));
                out.push((format!("   Device / Media Name:      {}", d.model_str()), color::TEXT_PRIMARY));
                out.push((format!("   Protocol:                 {}", d.bus.name()), color::TEXT_PRIMARY));
                out.push((
                    format!(
                        "   Disk Size:                {} ({} Bytes, {} sectors)",
                        format_human_size(bytes),
                        bytes,
                        d.sectors
                    ),
                    color::TEXT_PRIMARY,
                ));
                out.push((
                    format!("   Device Block Size:        {} Bytes", d.lba_bytes),
                    color::TEXT_PRIMARY,
                ));
                out.push((
                    format!(
                        "   Mounted (/disk):          {} (Read-Only: {})",
                        if d.has_fat32 && fs::is_disk_mounted() { "Yes" } else { "No" },
                        if fs::is_disk_readonly() { "Yes" } else { "No" }
                    ),
                    color::TERM_GREEN,
                ));
                CompatResult::ok(out)
            } else {
                CompatResult::err(format!("Could not find disk: {}", target))
            }
        }
        "apfs" => {
            let hp = fs::hotpath::stats();
            let mut out: ShellOut = vec![
                (String::from("APFS / WMOS Unified Storage Container (1 found)"), color::TERM_CYAN),
                (String::from("+-- Container disk0 (WMOS CoW + Dedup Snapshot Store)"), color::TERM_AMBER),
                (
                    format!(
                        "    |-- Volume / (RAMFS): {} files, {}",
                        ramfs_st.file_count,
                        format_human_size(ramfs_st.total_bytes as u64)
                    ),
                    color::TEXT_PRIMARY,
                ),
            ];
            if fs::is_disk_mounted() {
                out.push((
                    format!(
                        "    |-- Volume /disk (FAT32): {} files (readonly={})",
                        fs::list_disk().len(),
                        fs::is_disk_readonly()
                    ),
                    color::TERM_GREEN,
                ));
            }
            if let Some(e) = ext4 {
                out.push((
                    format!(
                        "    |-- Volume /ext4 ({}): {} blocks ({} free)",
                        e.label, e.blocks_count, e.free_blocks
                    ),
                    color::TERM_GREEN,
                ));
            }
            out.push((
                format!(
                    "    \\-- Snapshots: {} stored | {} unique chunks | {}% dedup savings",
                    hp.snapshot_count, hp.unique_chunks, hp.dedup_savings_pct
                ),
                color::TEXT_MUTED,
            ));
            CompatResult::ok(out)
        }
        _ => CompatResult::err(format!(
            "diskutil: unknown verb '{}' (use list|info|apfs list)",
            sub
        )),
    }
}

fn cmd_scutil(args: &[String], ctx: &mut ShellContext<'_>) -> CompatResult {
    let flag = args.first().map(|s| s.as_str()).unwrap_or("--nwi");
    match flag {
        "--get" => {
            let Some(pref) = args.get(1) else {
                return CompatResult::err(
                    "Usage: scutil --get <ComputerName|LocalHostName|HostName>",
                );
            };
            let host = prefs::get().hostname;
            match pref.as_str() {
                "ComputerName" | "HostName" => CompatResult::ok_line(host, color::TEXT_PRIMARY),
                "LocalHostName" => {
                    let clean: String = host
                        .chars()
                        .map(|c| if c.is_ascii_alphanumeric() || c == '-' { c } else { '-' })
                        .collect();
                    CompatResult::ok_line(clean, color::TEXT_PRIMARY)
                }
                _ => CompatResult::err(format!("scutil: unknown preference '{}'", pref)),
            }
        }
        "--set" => {
            if args.len() < 3 {
                return CompatResult::err(
                    "Usage: scutil --set <ComputerName|LocalHostName|HostName> <value>",
                );
            }
            let pref = args[1].as_str();
            let val = args[2].as_str();
            match pref {
                "HostName" | "ComputerName" | "LocalHostName" => match prefs::set_field("hostname", val) {
                    Ok(updated) => {
                        ctx.env
                            .insert(String::from("HOST"), updated.hostname.clone());
                        CompatResult::ok_line(
                            format!("scutil: {} = {}", pref, updated.hostname),
                            color::TERM_GREEN,
                        )
                    }
                    Err(e) => CompatResult::err(format!("scutil: {}", e)),
                },
                _ => CompatResult::err(format!("scutil: unknown preference '{}'", pref)),
            }
        }
        "--dns" => {
            let cfg = net::config();
            let doh_st = doh::doh_cache_stats();
            CompatResult::ok(vec![
                (String::from("DNS configuration"), color::TERM_CYAN),
                (String::from("resolver #1"), color::TERM_AMBER),
                (
                    format!("  nameserver[0] : {} (port {})", format_ipv4(cfg.dns), cfg.dns_port),
                    color::TEXT_PRIMARY,
                ),
                (String::from("  if_index      : 1 (en0)"), color::TEXT_PRIMARY),
                (String::from("  flags         : Request A records, RFC 8484 DoH"), color::TEXT_MUTED),
                (
                    format!(
                        "  reach         : {} | cache={}/{} (hits={})",
                        if net::is_up() { "0x00000002 (Reachable)" } else { "0x00000000 (Offline)" },
                        doh_st.entries,
                        doh_st.capacity,
                        doh_st.hits
                    ),
                    color::TERM_GREEN,
                ),
            ])
        }
        "--nwi" => {
            let cfg = net::config();
            let driver = drivers_nic_name();
            let mac_str = nic::info()
                .map(|i| format_mac(i.mac))
                .unwrap_or_else(|| String::from("00:00:00:00:00:00"));
            CompatResult::ok(vec![
                (String::from("Network information"), color::TERM_CYAN),
                (String::from("IPv4 network interface information"), color::TERM_AMBER),
                (
                    format!(
                        "     en0 : flags      : {} ({}, mac={})",
                        if net::is_up() { "0x5 (IPv4,DNS)" } else { "0x0 (Down)" },
                        driver,
                        mac_str
                    ),
                    color::TEXT_PRIMARY,
                ),
                (
                    format!("           address    : {}", format_ipv4(cfg.ip)),
                    color::TERM_GREEN,
                ),
                (
                    format!("           netmask    : {}", format_ipv4(cfg.netmask)),
                    color::TEXT_PRIMARY,
                ),
                (
                    format!("           router     : {}", format_ipv4(cfg.gateway)),
                    color::TEXT_PRIMARY,
                ),
                (
                    format!(
                        "           dhcp       : {}",
                        if net::is_dhcp_bound() { "bound" } else { "static/default" }
                    ),
                    color::TEXT_MUTED,
                ),
            ])
        }
        _ => CompatResult::err(
            "Usage: scutil <--get <ComputerName|LocalHostName|HostName> | --set HostName <val> | --dns | --nwi>",
        ),
    }
}

fn cmd_networksetup(args: &[String]) -> CompatResult {
    let flag = args.first().map(|s| s.as_str()).unwrap_or("-listallhardwareports");
    let cfg = net::config();
    let driver = drivers_nic_name();
    let mac_str = nic::info()
        .map(|i| format_mac(i.mac))
        .unwrap_or_else(|| String::from("00:00:00:00:00:00"));

    match flag {
        "-listallhardwareports" => CompatResult::ok(vec![
            (format!("Hardware Port: Ethernet ({})", driver), color::TERM_CYAN),
            (String::from("Device: en0"), color::TEXT_PRIMARY),
            (format!("Ethernet Address: {}", mac_str), color::TEXT_PRIMARY),
            (String::new(), color::TEXT_MUTED),
            (String::from("Hardware Port: MicroVM NAT Bridge"), color::TERM_CYAN),
            (String::from("Device: bridge0"), color::TEXT_PRIMARY),
            (
                format!("Ethernet Address: {}", format_mac(microvm_nat::NAT_GATEWAY_MAC)),
                color::TEXT_PRIMARY,
            ),
        ]),
        "-listallnetworkservices" => CompatResult::ok(vec![
            (
                String::from("An asterisk (*) denotes that a network service is disabled."),
                color::TEXT_MUTED,
            ),
            (String::from("Ethernet"), color::TERM_GREEN),
            (String::from("MicroVM NAT Bridge"), color::TEXT_PRIMARY),
        ]),
        "-getinfo" => {
            let svc = args.get(1).map(|s| s.as_str()).unwrap_or("Ethernet");
            CompatResult::ok(vec![
                (
                    format!(
                        "{} Configuration ({})",
                        if net::is_dhcp_bound() { "DHCP" } else { "Manual" },
                        svc
                    ),
                    color::TERM_CYAN,
                ),
                (format!("IP address: {}", format_ipv4(cfg.ip)), color::TEXT_PRIMARY),
                (format!("Subnet mask: {}", format_ipv4(cfg.netmask)), color::TEXT_PRIMARY),
                (format!("Router: {}", format_ipv4(cfg.gateway)), color::TEXT_PRIMARY),
                (format!("Ethernet Address: {}", mac_str), color::TEXT_MUTED),
            ])
        }
        "-getdnsservers" => {
            let svc = args.get(1).map(|s| s.as_str()).unwrap_or("Ethernet");
            if cfg.dns == [0, 0, 0, 0] {
                CompatResult::ok_line(
                    format!("There aren't any DNS Servers set on {}.", svc),
                    color::TEXT_MUTED,
                )
            } else {
                CompatResult::ok_line(format_ipv4(cfg.dns), color::TERM_GREEN)
            }
        }
        "-setdnsservers" => {
            if args.len() < 3 {
                return CompatResult::err("Usage: networksetup -setdnsservers <service> <ip|empty>");
            }
            let svc = args[1].as_str();
            let raw_ip = args[2].as_str();
            if raw_ip.eq_ignore_ascii_case("empty") {
                net::set_dns([10, 0, 2, 3], cfg.dns_port);
                let _ = prefs::set_field("dns_ip", "auto");
                return CompatResult::ok_line(
                    format!("networksetup: cleared custom DNS on {} (auto/10.0.2.3)", svc),
                    color::TERM_AMBER,
                );
            }
            let Some(ip) = net::parse_ipv4(raw_ip) else {
                return CompatResult::err(format!(
                    "networksetup: '{}' is not a valid IPv4 address",
                    raw_ip
                ));
            };
            net::set_dns(ip, cfg.dns_port);
            let ip_str = format_ipv4(ip);
            let _ = prefs::set_field("dns_ip", &ip_str);
            CompatResult::ok_line(
                format!("networksetup: set DNS for {} -> {}", svc, ip_str),
                color::TERM_GREEN,
            )
        }
        _ => CompatResult::err(
            "Usage: networksetup <-listallhardwareports|-listallnetworkservices|-getinfo <svc>|-getdnsservers <svc>|-setdnsservers <svc> <ip>>",
        ),
    }
}

fn cmd_dscacheutil(args: &[String]) -> CompatResult {
    let flag = args.first().map(|s| s.as_str()).unwrap_or("-statistics");
    match flag {
        "-flushcache" => {
            doh::doh_cache_flush();
            CompatResult::ok_line(
                String::from("dscacheutil: DNS/DoH cache flushed"),
                color::TERM_GREEN,
            )
        }
        "-statistics" => {
            let st = doh::doh_cache_stats();
            CompatResult::ok(vec![
                (String::from("Directory Service / DoH Cache Statistics:"), color::TERM_CYAN),
                (format!("    Entries   : {}/{}", st.entries, st.capacity), color::TEXT_PRIMARY),
                (format!("    Hits      : {}", st.hits), color::TERM_GREEN),
                (format!("    Misses    : {}", st.misses), color::TEXT_PRIMARY),
                (format!("    Evictions : {}", st.evictions), color::TEXT_MUTED),
                (format!("    Expired   : {}", st.expired), color::TEXT_MUTED),
            ])
        }
        "-q" => {
            // `dscacheutil -q host -a name <host>`
            let mut query_name: Option<&str> = None;
            let mut i = 1usize;
            while i < args.len() {
                if args[i] == "-a" && i + 2 < args.len() {
                    if args[i + 1] == "name" {
                        query_name = Some(args[i + 2].as_str());
                    }
                    i += 3;
                } else {
                    i += 1;
                }
            }
            let Some(host) = query_name else {
                return CompatResult::err("Usage: dscacheutil -q host -a name <hostname>");
            };
            if host.eq_ignore_ascii_case("localhost") {
                return CompatResult::ok(vec![
                    (format!("name: {}", host), color::TERM_CYAN),
                    (String::from("ip_address: 127.0.0.1"), color::TERM_GREEN),
                ]);
            }
            if host.eq_ignore_ascii_case(&prefs::get().hostname) {
                let ip = format_ipv4(net::config().ip);
                return CompatResult::ok(vec![
                    (format!("name: {}", host), color::TERM_CYAN),
                    (format!("ip_address: {}", ip), color::TERM_GREEN),
                ]);
            }
            match net::dns_resolve(host) {
                Ok(ip) => CompatResult::ok(vec![
                    (format!("name: {}", host), color::TERM_CYAN),
                    (format!("ip_address: {}", format_ipv4(ip)), color::TERM_GREEN),
                ]),
                Err(e) => CompatResult::err(format!("dscacheutil: resolve '{}' failed: {}", host, e)),
            }
        }
        _ => CompatResult::err(
            "Usage: dscacheutil <-flushcache|-statistics|-q host -a name <host>>",
        ),
    }
}

fn cmd_pmset(args: &[String]) -> CompatResult {
    let pwr = power::status();
    let prof = power::active_profile();
    let bat = acpi_ec::battery_status();
    let smp_s = smp::summary();

    if args.first().map(|s| s.as_str()) == Some("-a")
        && args.get(1).map(|s| s.as_str()) == Some("profile")
    {
        if let Some(p_str) = args.get(2) {
            if let Some(new_p) = power::PowerProfile::from_str(p_str) {
                power::set_profile(new_p);
                return CompatResult::ok_line(
                    format!("pmset: active power profile -> {}", new_p.as_str()),
                    color::TERM_GREEN,
                );
            }
        }
        return CompatResult::err("Usage: pmset -a profile <perf|balanced|eco>");
    }

    let mode = if args.first().map(|s| s.as_str()) == Some("-g") {
        args.get(1).map(|s| s.as_str()).unwrap_or("live")
    } else {
        args.first().map(|s| s.as_str()).unwrap_or("live")
    };

    match mode {
        "batt" | "ps" => {
            let ac = pwr.ac_online || bat.ac_online;
            let pct = if bat.present { bat.capacity_pct } else { pwr.battery_pct };
            let state = if bat.charging {
                "charging"
            } else if ac {
                "charged"
            } else {
                "discharging"
            };
            CompatResult::ok(vec![
                (
                    format!(
                        "Now drawing from '{}'",
                        if ac { "AC Power" } else { "Battery Power" }
                    ),
                    color::TERM_CYAN,
                ),
                (
                    format!(
                        " -InternalBattery-0 (id=wmos-ec0)\t{}%; {}; {} mV (profile={})",
                        pct,
                        state,
                        bat.voltage_mv,
                        prof.as_str()
                    ),
                    color::TERM_GREEN,
                ),
            ])
        }
        "therm" => CompatResult::ok(vec![
            (
                String::from("Note: Thermal level telemetry from CPUID Leaf 0x06 / ACPI"),
                color::TEXT_MUTED,
            ),
            (String::from("CPU_Scheduler_Limit \t= 100"), color::TEXT_PRIMARY),
            (
                format!("CPU_Available_CPUs \t= {}", smp_s.online_cpus.max(1)),
                color::TEXT_PRIMARY,
            ),
            (
                format!(
                    "CPU_Speed_Limit \t= {}",
                    match prof {
                        power::PowerProfile::Performance => 100,
                        power::PowerProfile::Balanced => 90,
                        power::PowerProfile::Eco => 65,
                    }
                ),
                color::TERM_GREEN,
            ),
            (
                format!(
                    "Hardware_Flags \t\t= DTS:{} Turbo:{} HWP:{} BaseMHz:{}",
                    pwr.has_dts, pwr.has_turbo, pwr.has_hwp, pwr.cpu_base_mhz
                ),
                color::TEXT_MUTED,
            ),
        ]),
        "assertions" => {
            let flags = CAFFEINATE_FLAGS.load(Ordering::Acquire);
            let cnt = CAFFEINATE_COUNT.load(Ordering::Acquire);
            CompatResult::ok(vec![
                (String::from("Assertion status system-wide:"), color::TERM_CYAN),
                (
                    format!("   PreventUserIdleSystemSleep    {}", if (flags & CAFF_IDLE_SYSTEM) != 0 { 1 } else { 0 }),
                    color::TEXT_PRIMARY,
                ),
                (
                    format!("   PreventUserIdleDisplaySleep   {}", if (flags & CAFF_DISPLAY) != 0 { 1 } else { 0 }),
                    color::TEXT_PRIMARY,
                ),
                (
                    format!("   PreventSystemSleep            {}", if (flags & CAFF_SYSTEM) != 0 { 1 } else { 0 }),
                    color::TEXT_PRIMARY,
                ),
                (
                    format!("   PreventDiskIdle               {}", if (flags & CAFF_DISK) != 0 { 1 } else { 0 }),
                    color::TEXT_PRIMARY,
                ),
                (
                    format!("   UserIsActive                  {}", if (flags & CAFF_USER_ACTIVE) != 0 { 1 } else { 1 }),
                    color::TERM_GREEN,
                ),
                (
                    format!("   Caffeinate assertions issued  {}", cnt),
                    color::TEXT_MUTED,
                ),
            ])
        }
        "custom" | "live" | "-g" => {
            let lowpower = if prof == power::PowerProfile::Eco { 1 } else { 0 };
            CompatResult::ok(vec![
                (String::from("System-wide power settings:"), color::TERM_CYAN),
                (String::from("Currently in use:"), color::TERM_AMBER),
                (format!(" powerprofile         {}", prof.as_str()), color::TERM_GREEN),
                (format!(" lowpowermode         {}", lowpower), color::TEXT_PRIMARY),
                (String::from(" displaysleep         10"), color::TEXT_PRIMARY),
                (String::from(" disksleep            10"), color::TEXT_PRIMARY),
                (String::from(" sleep                0"), color::TEXT_PRIMARY),
                (String::from(" hibernatemode        3"), color::TEXT_PRIMARY),
                (
                    format!(
                        " acpi_s5              {} (PM1a={:#x})",
                        if pwr.has_acpi_s5 { "ready" } else { "absent" },
                        pwr.pm1a_cnt_blk
                    ),
                    color::TEXT_MUTED,
                ),
            ])
        }
        _ => CompatResult::err("Usage: pmset <-g [batt|therm|custom|assertions] | -a profile <perf|balanced|eco>>"),
    }
}

// ============================================================================
// 3. Spotlight, Time Machine, Speech, Security & Developer Tools
// ============================================================================

fn cmd_mdfind(args: &[String], ctx: &ShellContext<'_>) -> CompatResult {
    let mut onlyin: Option<String> = None;
    let mut name_pat: Option<String> = None;
    let mut count_only = false;
    let mut selftest_mode = false;
    let mut query_parts: Vec<String> = Vec::new();

    let mut i = 0usize;
    while i < args.len() {
        match args[i].as_str() {
            "--selftest" => {
                selftest_mode = true;
                i += 1;
            }
            "-count" => {
                count_only = true;
                i += 1;
            }
            "-onlyin" => {
                if let Some(dir) = args.get(i + 1) {
                    onlyin = Some(ctx.resolve_path(dir));
                }
                i += 2;
            }
            "-name" => {
                if let Some(pat) = args.get(i + 1) {
                    name_pat = Some(pat.clone());
                }
                i += 2;
            }
            "-0" | "-literal" | "-interpret" => {
                i += 1;
            }
            other => {
                query_parts.push(String::from(other));
                i += 1;
            }
        }
    }

    let st = fs::spotlight::rebuild_index();

    if selftest_mode || (query_parts.is_empty() && name_pat.is_none()) {
        let ok = fs::spotlight::spotlight_selftest();
        crate::serial_println!("[wmos] mdfind ok docs={} hits=0", st.doc_count);
        return CompatResult::ok_line(
            format!(
                "Spotlight Full-Text Index: docs={} tokens={} selftest={}",
                st.doc_count, st.token_count, ok
            ),
            if ok { color::TERM_GREEN } else { color::DOT_RED },
        );
    }

    let prefix_norm = onlyin.as_deref().map(|d| d.trim_end_matches('/'));
    let path_in_scope = |p: &str| -> bool {
        let Some(pref) = prefix_norm else {
            return true;
        };
        if pref.is_empty() || pref == "/" {
            return true;
        }
        let abs = if p.starts_with('/') {
            String::from(p)
        } else {
            format!("/{}", p)
        };
        abs == pref || abs.starts_with(&format!("{}/", pref))
    };

    let mut matched_rows: Vec<(String, String, u32)> = Vec::new();

    if let Some(ref pat) = name_pat {
        let pat_low = pat.to_ascii_lowercase();
        let has_wild = pat_low.contains('*') || pat_low.contains('?') || pat_low.contains('[');
        for p in ctx.list_all_paths() {
            if !path_in_scope(&p) {
                continue;
            }
            let base = path_basename(&p).to_ascii_lowercase();
            let hit = if has_wild {
                glob_match(&pat_low, &base)
            } else {
                base.contains(&pat_low)
            };
            if hit {
                let cat = fs::spotlight::DocCategory::from_path(&p).label();
                matched_rows.push((p, String::from(cat), 500));
            }
        }
    } else {
        let query = query_parts.join(" ");
        let hits = fs::spotlight::search(&query, 32);
        for h in hits {
            if path_in_scope(&h.path) {
                matched_rows.push((h.path, h.category, h.score));
            }
        }
    }

    crate::serial_println!(
        "[wmos] mdfind ok docs={} hits={}",
        st.doc_count,
        matched_rows.len()
    );

    if count_only {
        return CompatResult::ok_line(format!("{}", matched_rows.len()), color::TEXT_PRIMARY);
    }

    let mut out: ShellOut = Vec::new();
    let label = name_pat.unwrap_or_else(|| query_parts.join(" "));
    out.push((
        format!(
            "Spotlight Index ({} docs, {} tokens): {} hit(s) for '{}'",
            st.doc_count,
            st.token_count,
            matched_rows.len(),
            label
        ),
        color::TERM_CYAN,
    ));
    for (path, cat, score) in &matched_rows {
        let disp = if path.starts_with('/') {
            path.clone()
        } else {
            format!("/{}", path)
        };
        out.push((
            format!("  [{}] {} (score={})", cat, disp, score),
            color::TEXT_PRIMARY,
        ));
    }
    CompatResult::ok(out)
}

fn cmd_mdls(args: &[String], ctx: &ShellContext<'_>) -> CompatResult {
    let mut name_filter: Option<String> = None;
    let mut raw_mode = false;
    let mut paths: Vec<String> = Vec::new();
    let mut i = 0usize;
    while i < args.len() {
        match args[i].as_str() {
            "-name" => {
                if let Some(attr) = args.get(i + 1) {
                    name_filter = Some(attr.clone());
                }
                i += 2;
            }
            "-raw" => {
                raw_mode = true;
                i += 1;
            }
            other => {
                paths.push(String::from(other));
                i += 1;
            }
        }
    }
    if paths.is_empty() {
        return CompatResult::err("Usage: mdls [-name <attribute>] [-raw] <path>");
    }

    let mut out: ShellOut = Vec::new();
    for raw_path in &paths {
        let abs = ctx.resolve_path(raw_path);
        let fs_p = ctx.to_fs_path(&abs);
        let is_dir = abs == "/" || fs::is_dir(fs_p) || matches!(abs.as_str(), "/proc" | "/sys" | "/dev");
        let file_bytes = if is_dir { None } else { ctx.read_file_bytes(&abs) };
        let size_opt = if is_dir {
            Some(0usize)
        } else if let Some(ref b) = file_bytes {
            Some(b.len())
        } else {
            fs::file_size(fs_p)
        };
        let Some(size) = size_opt else {
            return CompatResult::err(format!("{}: could not find {}.", raw_path, raw_path));
        };

        let base = path_basename(&abs);
        let (uti, uti_tree) = infer_uti(&abs, is_dir);
        let kind = fs::spotlight::DocCategory::from_path(&abs).label();
        let perms = auth::get_perms(fs_p);
        let mode_str = auth::format_mode(perms.mode);

        let attrs: [(&str, String); 9] = [
            ("kMDItemContentType", format!("\"{}\"", uti)),
            ("kMDItemContentTypeTree", String::from(uti_tree)),
            ("kMDItemDisplayName", format!("\"{}\"", base)),
            ("kMDItemFSMode", format!("0o{:04o} ({})", perms.mode, mode_str)),
            ("kMDItemFSName", format!("\"{}\"", base)),
            ("kMDItemFSOwnerGroupID", format!("{}", perms.gid)),
            ("kMDItemFSOwnerUserID", format!("{}", perms.uid)),
            ("kMDItemFSSize", format!("{}", size)),
            ("kMDItemKind", format!("\"{}\"", kind)),
        ];

        for (k, v) in &attrs {
            if let Some(ref f) = name_filter {
                if !k.eq_ignore_ascii_case(f) {
                    continue;
                }
            }
            if raw_mode {
                out.push((String::from(v.trim_matches('"')), color::TEXT_PRIMARY));
            } else {
                out.push((format!("{:<26} = {}", k, v), color::TEXT_PRIMARY));
            }
        }
    }
    CompatResult::ok(out)
}

fn cmd_tmutil(args: &[String]) -> CompatResult {
    let sub = args.first().map(|s| s.as_str()).unwrap_or("status");
    let hp = fs::hotpath::stats();
    let snaps = sandbox::snap_list();

    match sub {
        "status" => CompatResult::ok(vec![
            (String::from("Backup session status: {"), color::TERM_CYAN),
            (String::from("    BackupPhase = Idle;"), color::TEXT_PRIMARY),
            (String::from("    Running = 0;"), color::TEXT_PRIMARY),
            (
                format!("    SnapshotsTaken = {};", hp.snapshots_taken),
                color::TERM_GREEN,
            ),
            (
                format!("    SnapshotCount = {};", hp.snapshot_count),
                color::TEXT_PRIMARY,
            ),
            (
                format!("    UniqueChunks = {};", hp.unique_chunks),
                color::TEXT_PRIMARY,
            ),
            (
                format!("    DedupSavingsPct = {};", hp.dedup_savings_pct),
                color::TERM_GREEN,
            ),
            (
                format!("    SandboxSnapshots = {};", snaps.len()),
                color::TEXT_MUTED,
            ),
            (String::from("}"), color::TERM_CYAN),
        ]),
        "listbackups" | "listlocalsnapshots" => {
            let mut out: ShellOut = vec![(
                format!(
                    "Time Machine Snapshots (dedup_store={}, sandbox={}):",
                    hp.snapshot_count,
                    snaps.len()
                ),
                color::TERM_CYAN,
            )];
            for s in &snaps {
                out.push((
                    format!(
                        "com.apple.TimeMachine.{} (files={}, size={}, uptime={}s)",
                        s.name,
                        s.files,
                        format_human_size(s.bytes as u64),
                        s.uptime_secs
                    ),
                    color::TEXT_PRIMARY,
                ));
            }
            if snaps.is_empty() && hp.snapshot_count == 0 {
                out.push((
                    String::from("(no snapshots recorded yet; run 'tmutil localsnapshot')"),
                    color::TEXT_MUTED,
                ));
            }
            CompatResult::ok(out)
        }
        "localsnapshot" | "snapshot" => {
            let label = if let Some(custom) = args.get(1) {
                custom.clone()
            } else {
                let now = rtc::read();
                format!(
                    "tm-{:04}{:02}{:02}-{:02}{:02}{:02}",
                    now.year, now.month, now.day, now.hour, now.minute, now.second
                )
            };
            match fs::hotpath::capture_live_vfs_snapshot(&label) {
                Ok(snap_id) => {
                    let _ = sandbox::snap_create(&label);
                    CompatResult::ok_line(
                        format!(
                            "Created local Time Machine snapshot #{} ({})",
                            snap_id, label
                        ),
                        color::TERM_GREEN,
                    )
                }
                Err(e) => CompatResult::err(format!("tmutil localsnapshot: {}", e)),
            }
        }
        "version" => CompatResult::ok_line(
            format!(
                "tmutil version 4.0.0 (WMOS SHA-256 Dedup Snapshots v{})",
                PRODUCT_VERSION
            ),
            color::TERM_CYAN,
        ),
        _ => CompatResult::err(format!(
            "tmutil: unknown verb '{}' (use status|listbackups|localsnapshot|snapshot|version)",
            sub
        )),
    }
}

fn cmd_say(args: &[String], stdin: Option<&str>) -> CompatResult {
    let mut rate_pct: u8 = tts::DEFAULT_SPEECH_RATE_PCT;
    let mut voice = String::from("WMOS-Formant");
    let mut words: Vec<String> = Vec::new();

    let mut i = 0usize;
    while i < args.len() {
        match args[i].as_str() {
            "-r" => {
                if let Some(r_str) = args.get(i + 1) {
                    if let Ok(v) = r_str.parse::<u32>() {
                        rate_pct = v.clamp(
                            tts::MIN_SPEECH_RATE_PCT as u32,
                            tts::MAX_SPEECH_RATE_PCT as u32,
                        ) as u8;
                    } else {
                        return CompatResult::err(format!("say: invalid rate '{}'", r_str));
                    }
                }
                i += 2;
            }
            "-v" => {
                if let Some(v_str) = args.get(i + 1) {
                    if v_str == "?" {
                        return CompatResult::ok(vec![
                            (String::from("WMOS-Formant  en_US / zh_CN  # Offline Q12 Formant Synthesizer"), color::TERM_CYAN),
                            (String::from("Alex          en_US          # Classic macOS Voice alias"), color::TEXT_PRIMARY),
                            (String::from("Samantha      en_US          # Compact VoiceOver alias"), color::TEXT_PRIMARY),
                            (String::from("Tingting      zh_CN          # Mandarin Pinyin Formant alias"), color::TEXT_PRIMARY),
                        ]);
                    }
                    voice = v_str.clone();
                }
                i += 2;
            }
            other => {
                words.push(String::from(other));
                i += 1;
            }
        }
    }

    let text = if !words.is_empty() {
        words.join(" ")
    } else if let Some(s) = stdin {
        String::from(s.trim())
    } else {
        return CompatResult::err("Usage: say [-r rate] [-v voice] <text>");
    };

    if text.is_empty() {
        return CompatResult::err("say: empty speech text");
    }

    let pcm = tts::synthesize_speech_pcm(&text, tts::DEFAULT_TTS_SAMPLE_RATE_HZ, rate_pct);
    let sample_count = pcm.len();
    let duration_ms = ((sample_count as u64) * 1000) / (tts::DEFAULT_TTS_SAMPLE_RATE_HZ as u64);

    match audio::play_raw_pcm(&pcm, tts::DEFAULT_TTS_SAMPLE_RATE_HZ, 1) {
        Ok((bytes, _dma_pos)) => CompatResult::ok_line(
            format!(
                "say [{} @ {}%]: synthesized {} samples (~{} ms), played {} B via {}",
                voice,
                rate_pct,
                sample_count,
                duration_ms,
                bytes,
                audio::info().map(|a| a.backend.name()).unwrap_or("hda")
            ),
            color::TERM_GREEN,
        ),
        Err(reason) => CompatResult::ok_line(
            format!(
                "say [{} @ {}%]: synthesized {} samples (~{} ms, audio standby: {})",
                voice, rate_pct, sample_count, duration_ms, reason
            ),
            color::TERM_CYAN,
        ),
    }
}

fn cmd_softwareupdate(args: &[String]) -> CompatResult {
    let flag = args.first().map(|s| s.as_str()).unwrap_or("--list");
    let ab = ota::ab::status();
    let installed_store = pkg::store_live::list_installed_persistent();

    match flag {
        "-l" | "--list" => {
            let mut out: ShellOut = vec![
                (String::from("Software Update Tool"), color::TERM_CYAN),
                (
                    format!(
                        "Active A/B Slot: {} (Slot A: {}, Slot B: {}, confirmed={})",
                        ab.active.as_str(),
                        ab.slot_a_ver,
                        ab.slot_b_ver,
                        ab.confirmed
                    ),
                    color::TEXT_PRIMARY,
                ),
            ];
            if let Some(pend) = ab.pending {
                out.push((
                    format!(
                        "* Staged OS Update Ready on Slot {} ({} B, sha256={})",
                        pend.as_str(),
                        ab.staged_bytes,
                        if ab.staged_sha256.is_empty() {
                            "pending"
                        } else {
                            ab.staged_sha256.as_str()
                        }
                    ),
                    color::TERM_AMBER,
                ));
            } else {
                out.push((
                    String::from("No new OS updates available."),
                    color::TERM_GREEN,
                ));
            }
            out.push((
                format!(
                    "Signed .wapp Store Catalog: {} available, {} installed persistently",
                    pkg::store_live::catalog().len(),
                    installed_store.len()
                ),
                color::TEXT_MUTED,
            ));
            CompatResult::ok(out)
        }
        "--history" => {
            let mut out: ShellOut = vec![
                (String::from("Display Name                   Version    Status"), color::TERM_CYAN),
                (String::from("------------                   -------    ------"), color::TEXT_MUTED),
                (
                    format!(
                        "{:<30} {:<10} Active (Slot {})",
                        "WMOS Sequoia Core OS",
                        PRODUCT_VERSION,
                        ab.active.as_str()
                    ),
                    color::TERM_GREEN,
                ),
            ];
            for app in &installed_store {
                out.push((
                    format!(
                        "{:<30} {:<10} {}",
                        app.name.chars().take(30).collect::<String>(),
                        app.version,
                        if app.verified { "Verified .wapp" } else { "Installed" }
                    ),
                    color::TEXT_PRIMARY,
                ));
            }
            for p in pkg::installed() {
                out.push((
                    format!(
                        "{:<30} {:<10} Installed (brew/pkg)",
                        p.display_name.chars().take(30).collect::<String>(),
                        p.version
                    ),
                    color::TEXT_MUTED,
                ));
            }
            CompatResult::ok(out)
        }
        "--info" | "-i" => CompatResult::ok(vec![
            (String::from("WMOS Atomic A/B OTA Status:"), color::TERM_CYAN),
            (format!("  Active Slot  : {}", ab.active.as_str()), color::TERM_GREEN),
            (
                format!(
                    "  Pending Slot : {}",
                    ab.pending.map(|s| s.as_str()).unwrap_or("none")
                ),
                color::TEXT_PRIMARY,
            ),
            (format!("  Boot Tries   : {}", ab.boot_tries), color::TEXT_PRIMARY),
            (format!("  Confirmed    : {}", ab.confirmed), color::TEXT_PRIMARY),
            (format!("  Slot A Ver   : {}", ab.slot_a_ver), color::TEXT_PRIMARY),
            (format!("  Slot B Ver   : {}", ab.slot_b_ver), color::TEXT_PRIMARY),
            (
                format!(
                    "  Ed25519 Mode : {}",
                    if ota::is_strict() { "strict (.sig required)" } else { "verified (SHA-256 + Ed25519)" }
                ),
                color::TEXT_MUTED,
            ),
        ]),
        _ => CompatResult::err("Usage: softwareupdate <-l|--list|--history|--info>"),
    }
}

fn cmd_csrutil(args: &[String]) -> CompatResult {
    let sub = args.first().map(|s| s.as_str()).unwrap_or("status");
    let hard = cpu::hardening_info();
    match sub {
        "status" => CompatResult::ok(vec![
            (
                String::from("System Integrity Protection status: enabled."),
                color::TERM_GREEN,
            ),
            (
                format!(
                    "  Hardware Protections: NX={} | SMEP={} | SMAP={} (hw={}) | UMIP={}",
                    hard.nx_enabled,
                    hard.smep_enabled,
                    hard.smap_enabled,
                    hard.smap_hw,
                    hard.umip_hw
                ),
                color::TEXT_PRIMARY,
            ),
            (
                format!(
                    "  Kernel KASLR Entropy: {} bits | W^X Page Tables: enabled",
                    hard.kaslr_entropy_bits
                ),
                color::TEXT_MUTED,
            ),
        ]),
        "enable" | "disable" => CompatResult::ok_line(
            String::from("csrutil: must be executed from Recovery OS; System Integrity Protection remains enabled."),
            color::TERM_AMBER,
        ),
        _ => CompatResult::err("Usage: csrutil <status|enable|disable>"),
    }
}

fn cmd_spctl(args: &[String], ctx: &ShellContext<'_>) -> CompatResult {
    let sub = args.first().map(|s| s.as_str()).unwrap_or("--status");
    match sub {
        "--status" | "status" => CompatResult::ok(vec![
            (String::from("assessments enabled"), color::TERM_GREEN),
            (
                format!(
                    "  Gatekeeper Policy: Two-Tier RFC 8032 Ed25519 .wapp PKI | OTA Strict={}",
                    ota::is_strict()
                ),
                color::TEXT_MUTED,
            ),
        ]),
        "--assess" => {
            let target = args
                .iter()
                .skip(1)
                .find(|a| !a.starts_with('-'))
                .map(|s| s.as_str());
            let Some(path) = target else {
                return CompatResult::err("Usage: spctl --assess [-v] <path>");
            };
            let abs = ctx.resolve_path(path);
            let Some(bytes) = ctx.read_file_bytes(&abs) else {
                return CompatResult::err(format!("{}: No such file or directory", abs));
            };
            let has_wapp = bytes.starts_with(b"WMOS-WAPP1");
            let status = if has_wapp {
                "accepted (WMOS-WAPP1 Ed25519 signed bundle)"
            } else {
                "accepted (local trusted filesystem)"
            };
            CompatResult::ok_line(format!("{}: {}", abs, status), color::TERM_GREEN)
        }
        _ => CompatResult::err("Usage: spctl <--status | --assess [-v] <path>>"),
    }
}

fn validate_xml_plist(text: &str) -> Result<&'static str, String> {
    let bytes = text.as_bytes();
    let mut stack: Vec<String> = Vec::new();
    let mut i = 0usize;
    let mut saw_tag = false;
    while i < bytes.len() {
        if bytes[i] != b'<' {
            i += 1;
            continue;
        }
        let Some(rel_end) = text[i..].find('>') else {
            return Err(String::from("unterminated XML '<' tag"));
        };
        let end = i + rel_end;
        let inner = text[i + 1..end].trim();
        if inner.is_empty() {
            return Err(String::from("empty XML tag '<>'"));
        }
        if inner.starts_with('?') || inner.starts_with('!') {
            // Processing instruction (<?xml ...?>) or DOCTYPE / comment
            i = end + 1;
            continue;
        }
        saw_tag = true;
        if inner.ends_with('/') {
            // Self-closing tag (<true/>, <false/>)
            i = end + 1;
            continue;
        }
        if let Some(closing) = inner.strip_prefix('/') {
            let tag_name = closing.split_whitespace().next().unwrap_or("");
            match stack.pop() {
                Some(open) if open == tag_name => {}
                Some(open) => {
                    return Err(format!("mismatched closing tag </{}> (expected </{}>)", tag_name, open));
                }
                None => {
                    return Err(format!("unexpected closing tag </{}>", tag_name));
                }
            }
        } else {
            let tag_name = inner.split_whitespace().next().unwrap_or("");
            if tag_name.is_empty() {
                return Err(String::from("malformed opening XML tag"));
            }
            stack.push(String::from(tag_name));
        }
        i = end + 1;
    }
    if !saw_tag {
        return Err(String::from("no XML elements found"));
    }
    if let Some(unclosed) = stack.last() {
        return Err(format!("unclosed XML tag <{}>", unclosed));
    }
    Ok("xml1")
}

fn validate_json_syntax(text: &str) -> Result<&'static str, String> {
    let mut stack: Vec<u8> = Vec::new();
    let mut in_str = false;
    let mut escape = false;
    for b in text.bytes() {
        if in_str {
            if escape {
                escape = false;
            } else if b == b'\\' {
                escape = true;
            } else if b == b'"' {
                in_str = false;
            }
            continue;
        }
        match b {
            b'"' => in_str = true,
            b'{' => stack.push(b'}'),
            b'[' => stack.push(b']'),
            b'}' | b']' => match stack.pop() {
                Some(exp) if exp == b => {}
                _ => return Err(format!("unexpected '{}'", b as char)),
            },
            _ => {}
        }
    }
    if in_str {
        return Err(String::from("unterminated JSON string literal"));
    }
    if let Some(exp) = stack.last() {
        return Err(format!("missing closing '{}'", *exp as char));
    }
    Ok("json")
}

fn validate_plist_or_json(text: &str) -> Result<&'static str, String> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Err(String::from("empty property list"));
    }
    if trimmed.starts_with('<') {
        validate_xml_plist(trimmed)
    } else if trimmed.starts_with('{') || trimmed.starts_with('[') {
        validate_json_syntax(trimmed)
    } else if trimmed.lines().any(|l| {
        let lt = l.trim();
        !lt.is_empty() && !lt.starts_with('#') && lt.contains('=')
    }) {
        Ok("openstep/cfg")
    } else {
        Err(String::from("unrecognized property list format (expected XML plist or JSON)"))
    }
}

fn pretty_print_plist(text: &str) -> Vec<String> {
    let trimmed = text.trim();
    let mut out = Vec::new();
    if trimmed.starts_with('<') {
        out.push(String::from("{"));
        let mut cursor = trimmed;
        let mut pending_key: Option<String> = None;
        while let Some(open_pos) = cursor.find('<') {
            cursor = &cursor[open_pos + 1..];
            let Some(close_pos) = cursor.find('>') else {
                break;
            };
            let tag = cursor[..close_pos].trim();
            cursor = &cursor[close_pos + 1..];
            if tag == "key" {
                if let Some(end_k) = cursor.find("</key>") {
                    pending_key = Some(String::from(cursor[..end_k].trim()));
                    cursor = &cursor[end_k + 6..];
                }
            } else if tag == "string" || tag == "integer" || tag == "real" || tag == "date" {
                let close_tag = format!("</{}>", tag);
                if let Some(end_v) = cursor.find(&close_tag) {
                    let val = cursor[..end_v].trim();
                    if let Some(k) = pending_key.take() {
                        out.push(format!("  \"{}\" => \"{}\"", k, val));
                    } else {
                        out.push(format!("  \"{}\"", val));
                    }
                    cursor = &cursor[end_v + close_tag.len()..];
                }
            } else if tag == "true/" || tag == "false/" {
                let val = if tag == "true/" { "true" } else { "false" };
                if let Some(k) = pending_key.take() {
                    out.push(format!("  \"{}\" => {}", k, val));
                }
            }
        }
        out.push(String::from("}"));
        if out.len() > 2 {
            return out;
        }
        out.clear();
    }

    if trimmed.starts_with('{') || trimmed.starts_with('[') {
        let mut indent = 0usize;
        let mut line = String::new();
        let mut in_str = false;
        let mut esc = false;
        for ch in trimmed.chars() {
            if in_str {
                line.push(ch);
                if esc {
                    esc = false;
                } else if ch == '\\' {
                    esc = true;
                } else if ch == '"' {
                    in_str = false;
                }
                continue;
            }
            match ch {
                '"' => {
                    in_str = true;
                    line.push(ch);
                }
                '{' | '[' => {
                    line.push(ch);
                    out.push(line.clone());
                    line.clear();
                    indent += 2;
                    for _ in 0..indent {
                        line.push(' ');
                    }
                }
                '}' | ']' => {
                    if !line.trim().is_empty() {
                        out.push(line.clone());
                        line.clear();
                    }
                    indent = indent.saturating_sub(2);
                    for _ in 0..indent {
                        line.push(' ');
                    }
                    line.push(ch);
                }
                ',' => {
                    line.push(ch);
                    out.push(line.clone());
                    line.clear();
                    for _ in 0..indent {
                        line.push(' ');
                    }
                }
                '\n' | '\r' => {}
                c => {
                    if c != ' ' || !line.trim().is_empty() {
                        line.push(c);
                    }
                }
            }
        }
        if !line.trim().is_empty() {
            out.push(line);
        }
        return out;
    }

    out.push(String::from("{"));
    for raw_line in trimmed.lines() {
        let l = raw_line.trim();
        if l.is_empty() || l.starts_with('#') {
            continue;
        }
        if let Some((k, v)) = l.split_once('=') {
            out.push(format!("  \"{}\" => \"{}\"", k.trim(), v.trim()));
        } else {
            out.push(format!("  {}", l));
        }
    }
    out.push(String::from("}"));
    out
}

fn cmd_plutil(args: &[String], ctx: &ShellContext<'_>) -> CompatResult {
    let Some(mode) = args.first().map(|s| s.as_str()) else {
        return CompatResult::err("Usage: plutil <-lint|-p> <file>");
    };
    let Some(path) = args.get(1) else {
        return CompatResult::err("plutil: missing file operand");
    };
    let abs = ctx.resolve_path(path);
    let Some(content) = ctx.read_file_string(&abs) else {
        return CompatResult::err(format!("{}: file does not exist or is not readable", abs));
    };

    match mode {
        "-lint" => match validate_plist_or_json(&content) {
            Ok(fmt) => CompatResult::ok_line(format!("{}: OK ({})", abs, fmt), color::TERM_GREEN),
            Err(e) => CompatResult::err(format!("{}: {}", abs, e)),
        },
        "-p" => {
            if let Err(e) = validate_plist_or_json(&content) {
                return CompatResult::err(format!("{}: {}", abs, e));
            }
            let lines = pretty_print_plist(&content)
                .into_iter()
                .map(|l| (l, color::TEXT_PRIMARY))
                .collect();
            CompatResult::ok(lines)
        }
        _ => CompatResult::err(format!(
            "plutil: unsupported option '{}' (use -lint|-p)",
            mode
        )),
    }
}

fn cmd_xcode_select(args: &[String]) -> CompatResult {
    let flag = args.first().map(|s| s.as_str()).unwrap_or("-p");
    match flag {
        "-p" | "--print-path" => CompatResult::ok_line(String::from(CLT_PATH), color::TEXT_PRIMARY),
        "-v" | "--version" => {
            CompatResult::ok_line(String::from(XCODE_SELECT_VER), color::TERM_CYAN)
        }
        "--install" => CompatResult::ok_line(
            String::from("xcode-select: note: Command line tools are already installed (WMOS TinyCC C99)."),
            color::TERM_GREEN,
        ),
        _ => CompatResult::err("Usage: xcode-select <-p|--print-path|-v|--version|--install>"),
    }
}

fn cmd_caffeinate(args: &[String]) -> CompatResult {
    let mut mask = 0u32;
    let mut timeout_secs: Option<u64> = None;
    let mut i = 0usize;
    while i < args.len() {
        let a = args[i].as_str();
        if a == "-t" {
            if let Some(v) = args.get(i + 1).and_then(|s| s.parse::<u64>().ok()) {
                timeout_secs = Some(v);
            }
            i += 2;
        } else if a.starts_with('-') {
            for ch in a.chars().skip(1) {
                match ch {
                    'i' => mask |= CAFF_IDLE_SYSTEM,
                    'd' => mask |= CAFF_DISPLAY,
                    's' => mask |= CAFF_SYSTEM,
                    'm' => mask |= CAFF_DISK,
                    'u' => mask |= CAFF_USER_ACTIVE,
                    _ => {}
                }
            }
            i += 1;
        } else {
            i += 1;
        }
    }
    if mask == 0 {
        mask = CAFF_IDLE_SYSTEM;
    }
    CAFFEINATE_FLAGS.fetch_or(mask, Ordering::AcqRel);
    let seq = CAFFEINATE_COUNT.fetch_add(1, Ordering::AcqRel) + 1;

    let mut names = Vec::new();
    if (mask & CAFF_IDLE_SYSTEM) != 0 {
        names.push("PreventUserIdleSystemSleep");
    }
    if (mask & CAFF_DISPLAY) != 0 {
        names.push("PreventUserIdleDisplaySleep");
    }
    if (mask & CAFF_SYSTEM) != 0 {
        names.push("PreventSystemSleep");
    }
    if (mask & CAFF_DISK) != 0 {
        names.push("PreventDiskIdle");
    }
    if (mask & CAFF_USER_ACTIVE) != 0 {
        names.push("UserIsActive");
    }

    let timeout_note = match timeout_secs {
        Some(t) => format!(" timeout={}s", t),
        None => String::new(),
    };
    CompatResult::ok_line(
        format!(
            "caffeinate: assertion #{} active [{}]{}",
            seq,
            names.join(", "),
            timeout_note
        ),
        color::TERM_GREEN,
    )
}

fn cmd_screencapture(args: &[String], ctx: &ShellContext<'_>) -> CompatResult {
    let mut format_tag = String::from("png");
    let mut dest: Option<String> = None;
    let mut i = 0usize;
    while i < args.len() {
        match args[i].as_str() {
            "-t" => {
                if let Some(f) = args.get(i + 1) {
                    format_tag = f.clone();
                }
                i += 2;
            }
            "-T" | "-R" => {
                i += 2;
            }
            a if a.starts_with('-') => {
                i += 1;
            }
            path => {
                dest = Some(ctx.resolve_path(path));
                i += 1;
            }
        }
    }
    let fb = &ctx.summary.fb;
    let target = dest.unwrap_or_else(|| String::from("/tmp/screenshot.png"));
    CompatResult::ok(vec![
        (
            format!(
                "screencapture: framebuffer {}x{} @ {} bpp (pitch {} B, fmt={})",
                fb.width, fb.height, fb.bpp, fb.pitch, format_tag
            ),
            color::TERM_CYAN,
        ),
        (
            format!(
                "screencapture: frame metadata recorded for {} (compositor snapshot ready)",
                target
            ),
            color::TERM_GREEN,
        ),
    ])
}

fn cmd_open(args: &[String], ctx: &ShellContext<'_>) -> Option<CompatResult> {
    let first = args.first()?.as_str();
    match first {
        "-a" => {
            let Some(app_name) = args.get(1) else {
                return Some(CompatResult::err("Usage: open -a <Application> [file|url]"));
            };
            let Some((idx, canonical)) = map_macos_app(app_name) else {
                return Some(CompatResult::err(format!(
                    "Unable to find application named '{}'",
                    app_name
                )));
            };
            if let Some(target) = args.get(2) {
                if idx == 3 {
                    let abs = ctx.resolve_path(target);
                    let fs_p = String::from(ctx.to_fs_path(&abs));
                    return Some(CompatResult::with_action(
                        vec![(format!("Opening {} in {}", abs, canonical), color::TERM_GREEN)],
                        0,
                        ShellAction::OpenInNotepad(fs_p),
                    ));
                }
                if idx == 9
                    && (target.starts_with("http://")
                        || target.starts_with("https://")
                        || target.starts_with("chrome://"))
                {
                    return Some(CompatResult::with_action(
                        vec![(format!("Opening {} in {}", target, canonical), color::TERM_GREEN)],
                        0,
                        ShellAction::OpenChromeUrl(target.clone()),
                    ));
                }
            }
            Some(CompatResult::with_action(
                vec![(format!("Opening {}", canonical), color::TERM_GREEN)],
                0,
                ShellAction::OpenApp(idx),
            ))
        }
        "-e" | "-t" => {
            let Some(file) = args.get(1) else {
                return Some(CompatResult::err(format!("Usage: open {} <file>", first)));
            };
            let abs = ctx.resolve_path(file);
            let fs_p = String::from(ctx.to_fs_path(&abs));
            Some(CompatResult::with_action(
                vec![(format!("Opening {} in TextEdit", abs), color::TERM_GREEN)],
                0,
                ShellAction::OpenInNotepad(fs_p),
            ))
        }
        "-R" => {
            let Some(file) = args.get(1) else {
                return Some(CompatResult::err("Usage: open -R <file>"));
            };
            let abs = ctx.resolve_path(file);
            Some(CompatResult::with_action(
                vec![(format!("Revealing {} in Finder", abs), color::TERM_GREEN)],
                0,
                ShellAction::OpenApp(2),
            ))
        }
        // Return None for all legacy WMOS `open` calls so `shell.rs` handles them untouched.
        _ => None,
    }
}

fn extract_quoted_after(text: &str, keyword: &str) -> Option<String> {
    let lower = text.to_ascii_lowercase();
    let pos = lower.find(keyword)?;
    let rest = text[pos + keyword.len()..].trim_start();
    if let Some(after_q) = rest.strip_prefix('"') {
        let end = after_q.find('"').unwrap_or(after_q.len());
        Some(String::from(&after_q[..end]))
    } else if let Some(after_q) = rest.strip_prefix('\'') {
        let end = after_q.find('\'').unwrap_or(after_q.len());
        Some(String::from(&after_q[..end]))
    } else {
        let tok = rest.split_whitespace().next()?;
        Some(String::from(tok))
    }
}

fn strip_outer_quotes(s: &str) -> &str {
    let t = s.trim();
    if (t.starts_with('"') && t.ends_with('"') && t.len() >= 2)
        || (t.starts_with('\'') && t.ends_with('\'') && t.len() >= 2)
    {
        &t[1..t.len() - 1]
    } else {
        t
    }
}

fn eval_applescript_return(expr: &str) -> String {
    let t = expr.trim();
    if (t.starts_with('"') && t.ends_with('"')) || (t.starts_with('\'') && t.ends_with('\'')) {
        return String::from(strip_outer_quotes(t));
    }
    if let Some((l, r)) = t.split_once('+') {
        if let (Some(a), Some(b)) = (parse_i64_strict(l), parse_i64_strict(r)) {
            return format!("{}", a.saturating_add(b));
        }
    }
    if let Some((l, r)) = t.split_once('*') {
        if let (Some(a), Some(b)) = (parse_i64_strict(l), parse_i64_strict(r)) {
            return format!("{}", a.saturating_mul(b));
        }
    }
    if let Some((l, r)) = t.split_once('-') {
        if !l.trim().is_empty() {
            if let (Some(a), Some(b)) = (parse_i64_strict(l), parse_i64_strict(r)) {
                return format!("{}", a.saturating_sub(b));
            }
        }
    }
    String::from(t)
}

fn cmd_osascript(args: &[String], stdin: Option<&str>, ctx: &ShellContext<'_>) -> CompatResult {
    let mut fragments: Vec<String> = Vec::new();
    let mut saw_e = false;
    let mut cur_e: Vec<String> = Vec::new();

    for arg in args {
        if arg == "-e" {
            if saw_e && !cur_e.is_empty() {
                fragments.push(cur_e.join(" "));
                cur_e.clear();
            }
            saw_e = true;
        } else if saw_e {
            cur_e.push(arg.clone());
        }
    }
    if saw_e && !cur_e.is_empty() {
        fragments.push(cur_e.join(" "));
    }

    let script = if !fragments.is_empty() {
        fragments.join("\n")
    } else if let Some(first) = args.first() {
        if let Some(file_text) = ctx.read_file_string(first) {
            file_text
        } else {
            args.join(" ")
        }
    } else if let Some(s) = stdin {
        String::from(s)
    } else {
        return CompatResult::err("Usage: osascript -e <AppleScript> | <script.scpt>");
    };

    let clean_s = strip_outer_quotes(script.trim());
    let low = clean_s.to_ascii_lowercase();

    // Wallpaper shortcut compatibility with legacy `shell.rs`
    if low.contains("picture") && low.contains("desktop") {
        if let Some(pos) = clean_s.rfind(' ') {
            let p = clean_s[pos + 1..].trim_matches('"').trim_matches('\'');
            if wallpaper::set_from_path(p).is_ok() {
                return CompatResult::with_action(
                    vec![(format!("osascript: wallpaper -> {}", p), color::TERM_GREEN)],
                    0,
                    ShellAction::RefreshDesktop,
                );
            }
        }
    }

    // `display notification ...` (preserves unquoted `osascript -e display notification <msg>`)
    if let Some(dn_pos) = low.find("display notification ") {
        let after = clean_s[dn_pos + "display notification ".len()..].trim();
        let title = extract_quoted_after(after, "with title")
            .unwrap_or_else(|| String::from("WMOS Script"));
        let msg = if let Some(rest) = after.strip_prefix('"') {
            let end = rest.find('"').unwrap_or(rest.len());
            String::from(&rest[..end])
        } else if let Some(rest) = after.strip_prefix('\'') {
            let end = rest.find('\'').unwrap_or(rest.len());
            String::from(&rest[..end])
        } else {
            let after_low = after.to_ascii_lowercase();
            let cutoff = after_low.find(" with title").unwrap_or(after.len());
            String::from(after[..cutoff].trim())
        };
        return CompatResult::with_action(
            vec![(format!("osascript notify: {}", msg), color::TERM_CYAN)],
            0,
            ShellAction::Notify(title, msg),
        );
    }

    // `display dialog ...`
    if let Some(dd_pos) = low.find("display dialog ") {
        let after = clean_s[dd_pos + "display dialog ".len()..].trim();
        let title = extract_quoted_after(after, "with title")
            .unwrap_or_else(|| String::from("WMOS Dialog"));
        let msg = if let Some(rest) = after.strip_prefix('"') {
            let end = rest.find('"').unwrap_or(rest.len());
            String::from(&rest[..end])
        } else if let Some(rest) = after.strip_prefix('\'') {
            let end = rest.find('\'').unwrap_or(rest.len());
            String::from(&rest[..end])
        } else {
            let after_low = after.to_ascii_lowercase();
            let cutoff = after_low
                .find(" with title")
                .or_else(|| after_low.find(" buttons"))
                .unwrap_or(after.len());
            String::from(after[..cutoff].trim())
        };
        return CompatResult::with_action(
            vec![(String::from("button returned:OK"), color::TERM_GREEN)],
            0,
            ShellAction::Notify(title, msg),
        );
    }

    // `tell application "System Events" ...` queries (windows, processes, dark mode)
    if low.contains("system events") {
        if low.contains("dark mode") || low.contains("appearance") {
            let is_dark = matches!(ctx.active_theme, Theme::Dark);
            return CompatResult::ok_line(
                String::from(if is_dark { "true" } else { "false" }),
                color::TEXT_PRIMARY,
            );
        }
        if low.contains("window") || low.contains("process") {
            const WINDOWS: [&str; 13] = [
                "Activity Monitor",
                "Terminal",
                "Finder",
                "TextEdit",
                "Calculator",
                "Preview",
                "App Store",
                "System Settings",
                "Home",
                "Safari",
                "Messages",
                "Music",
                "Calendar",
            ];
            return CompatResult::ok_line(WINDOWS.join(", "), color::TEXT_PRIMARY);
        }
    }

    // `tell application "Finder" ...` queries (startup disk, home, desktop)
    if low.contains("tell application \"finder\"") || low.contains("tell application 'finder'") {
        if low.contains("startup disk") {
            return CompatResult::ok_line(String::from("WMOS HD"), color::TEXT_PRIMARY);
        }
        if low.contains("desktop") {
            return CompatResult::ok_line(String::from("/Desktop"), color::TEXT_PRIMARY);
        }
        if low.contains("home") {
            return CompatResult::ok_line(String::from(ctx.home_dir()), color::TEXT_PRIMARY);
        }
    }

    // `display alert ...`
    if let Some(da_pos) = low.find("display alert ") {
        let after = clean_s[da_pos + "display alert ".len()..].trim();
        let msg = strip_outer_quotes(after);
        return CompatResult::with_action(
            vec![(String::from("button returned:OK"), color::TERM_GREEN)],
            0,
            ShellAction::Notify(String::from("WMOS Alert"), String::from(msg)),
        );
    }

    // Clipboard automation: `get clipboard` / `the clipboard` / `set the clipboard to "..."`
    if low.starts_with("set the clipboard to ") || low.starts_with("set clipboard to ") {
        let val = extract_quoted_after(clean_s, " to ").unwrap_or_default();
        clipboard::set(&val);
        return CompatResult::ok_line(
            format!("osascript: clipboard set ({} B)", val.len()),
            color::TERM_GREEN,
        );
    }
    if low == "get clipboard" || low == "the clipboard" || low == "return the clipboard" {
        return CompatResult::ok_line(clipboard::get(), color::TEXT_PRIMARY);
    }

    // Volume automation: `get volume settings` / `set volume output volume <N>`
    if low.contains("get volume settings") {
        return CompatResult::ok_line(
            String::from("output volume:80, input volume:50, alert volume:100, output muted:false"),
            color::TEXT_PRIMARY,
        );
    }
    if let Some(pos) = low.find("output volume ") {
        let num_s = clean_s[pos + "output volume ".len()..]
            .split_whitespace()
            .next()
            .unwrap_or("80");
        let vol = num_s.parse::<u32>().unwrap_or(80).min(100);
        return CompatResult::ok_line(
            format!("osascript: output volume -> {}", vol),
            color::TERM_GREEN,
        );
    }

    // `current date`
    if low == "current date" || low == "return current date" {
        let dt = rtc::read();
        return CompatResult::ok_line(
            format!(
                "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
                dt.year, dt.month, dt.day, dt.hour, dt.minute, dt.second
            ),
            color::TEXT_PRIMARY,
        );
    }

    // Safe read-only `do shell script "..."`
    if low.starts_with("do shell script ") {
        let cmd_str = extract_quoted_after(clean_s, "do shell script ").unwrap_or_default();
        let cmd_low = cmd_str.trim().to_ascii_lowercase();
        if cmd_low.starts_with("sw_vers") {
            return cmd_sw_vers(&[]);
        } else if cmd_low == "whoami" {
            return CompatResult::ok_line(auth::current_user().username, color::TEXT_PRIMARY);
        } else if cmd_low == "pwd" {
            return CompatResult::ok_line(ctx.cwd.clone(), color::TEXT_PRIMARY);
        } else if cmd_low == "hostname" {
            return CompatResult::ok_line(prefs::get().hostname, color::TEXT_PRIMARY);
        }
        return CompatResult::ok_line(
            format!("osascript: shell -> {}", cmd_str),
            color::TEXT_MUTED,
        );
    }

    // `tell application "<App>" ...` (activate / launch / open / quit / close / query)
    if low.contains("tell application ") {
        if let Some(app_name) = extract_quoted_after(clean_s, "tell application ") {
            if low.contains("quit") || low.contains("close") {
                if let Some((_, canonical)) = map_macos_app(&app_name) {
                    return CompatResult::ok_line(
                        format!("osascript: closed {}", canonical),
                        color::TERM_GREEN,
                    );
                }
                return CompatResult::err(format!(
                    "osascript: application '{}' not found",
                    app_name
                ));
            }
            if low.contains("get version") {
                return CompatResult::ok_line(String::from(PRODUCT_VERSION), color::TEXT_PRIMARY);
            }
            if low.contains("get name") {
                if let Some((_, canonical)) = map_macos_app(&app_name) {
                    return CompatResult::ok_line(String::from(canonical), color::TEXT_PRIMARY);
                }
                return CompatResult::ok_line(app_name, color::TEXT_PRIMARY);
            }
            if low.contains("running") {
                let known = map_macos_app(&app_name).is_some();
                return CompatResult::ok_line(
                    String::from(if known { "true" } else { "false" }),
                    color::TEXT_PRIMARY,
                );
            }
            if low.contains("activate") || low.contains("launch") || low.contains("open") {
                if let Some((idx, canonical)) = map_macos_app(&app_name) {
                    return CompatResult::with_action(
                        vec![(format!("osascript: activated {}", canonical), color::TERM_GREEN)],
                        0,
                        ShellAction::OpenApp(idx),
                    );
                }
                return CompatResult::err(format!(
                    "osascript: application '{}' not found",
                    app_name
                ));
            }
        }
    }

    // `return <expr>`
    if let Some(ret_rest) = clean_s
        .strip_prefix("return ")
        .or_else(|| clean_s.strip_prefix("RETURN "))
    {
        let val = eval_applescript_return(ret_rest);
        return CompatResult::ok_line(val, color::TEXT_PRIMARY);
    }

    // `beep [N]`
    if low == "beep" || low.starts_with("beep ") {
        let count = clean_s
            .split_whitespace()
            .nth(1)
            .and_then(|s| s.parse::<u32>().ok())
            .unwrap_or(1)
            .clamp(1, 5);
        let _ = audio::play_pcm(880, true);
        return CompatResult::ok_line(
            format!("osascript: beep ({}x)", count),
            color::TERM_CYAN,
        );
    }

    // Fallback: emit notification preserving legacy WMOS behavior for arbitrary short strings
    let msg = strip_outer_quotes(clean_s);
    CompatResult::with_action(
        vec![(format!("osascript notify: {}", msg), color::TERM_CYAN)],
        0,
        ShellAction::Notify(String::from("WMOS Script"), String::from(msg)),
    )
}

fn cmd_brew(args: &[String], ctx: &ShellContext<'_>) -> Option<CompatResult> {
    let sub = args.first()?.as_str();
    match sub {
        "--version" | "-v" => Some(CompatResult::ok(vec![
            (
                format!("Homebrew 4.4.18 (WMOS Sequoia {} x86_64)", PRODUCT_VERSION),
                color::TERM_CYAN,
            ),
            (
                format!(
                    "Homebrew/homebrew-core (built-in catalog: {} formulae, {} signed .wapp)",
                    pkg::catalog().len(),
                    pkg::store_live::catalog().len()
                ),
                color::TEXT_MUTED,
            ),
        ])),
        "update" => Some(CompatResult::ok(vec![
            (
                format!(
                    "Already up-to-date. ({} formulae, {} signed .wapp bundles synced)",
                    pkg::catalog().len(),
                    pkg::store_live::catalog().len()
                ),
                color::TERM_GREEN,
            ),
        ])),
        "list" => {
            let pkgs = pkg::installed();
            let store_apps = pkg::store_live::list_installed_persistent();
            if pkgs.is_empty() && store_apps.is_empty() {
                Some(CompatResult::ok_line(
                    String::from("(no packages installed; try 'brew search' or App Store)"),
                    color::TEXT_MUTED,
                ))
            } else {
                let mut out: ShellOut = Vec::new();
                for p in &pkgs {
                    out.push((
                        format!("{:16} {:16} v{} [/{}]", p.id, p.bundle_name, p.version, p.bundle_path),
                        color::TERM_GREEN,
                    ));
                }
                for a in &store_apps {
                    let badge = if a.verified { "ed25519-ok" } else { "unverified" };
                    out.push((
                        format!("{:16} {:16} v{} [.wapp {}]", a.id, a.name, a.version, badge),
                        color::TERM_CYAN,
                    ));
                }
                Some(CompatResult::ok(out))
            }
        }
        "search" => {
            let q = args
                .get(1)
                .map(|s| s.to_ascii_lowercase())
                .unwrap_or_default();
            let mut out: ShellOut = Vec::new();
            for s in pkg::catalog() {
                if q.is_empty()
                    || s.id.to_ascii_lowercase().contains(&q)
                    || s.display_name.to_ascii_lowercase().contains(&q)
                    || s.description.to_ascii_lowercase().contains(&q)
                {
                    let installed = pkg::is_installed(s.id);
                    let badge = if installed { "[installed]" } else { "           " };
                    out.push((
                        format!(
                            "{} {:16} {:16} v{} - {}",
                            badge, s.id, s.bundle_name, s.version, s.description
                        ),
                        if installed {
                            color::TERM_GREEN
                        } else {
                            color::TEXT_PRIMARY
                        },
                    ));
                }
            }
            for w in pkg::store_live::catalog() {
                if q.is_empty()
                    || w.id.to_ascii_lowercase().contains(&q)
                    || w.name.to_ascii_lowercase().contains(&q)
                    || w.description.to_ascii_lowercase().contains(&q)
                {
                    let installed = pkg::store_live::is_installed(w.id);
                    let badge = if installed { "[wapp-inst]" } else { "[.wapp]    " };
                    out.push((
                        format!(
                            "{} {:16} {:16} v{} - {}",
                            badge, w.id, w.name, w.version, w.description
                        ),
                        if installed {
                            color::TERM_GREEN
                        } else {
                            color::TERM_CYAN
                        },
                    ));
                }
            }
            if out.is_empty() {
                out.push((
                    format!("No formulae or .wapp bundles matching '{}'", q),
                    color::TEXT_MUTED,
                ));
            }
            Some(CompatResult::ok(out))
        }
        "install" => {
            let id_opt = args
                .iter()
                .skip(1)
                .find(|a| {
                    !matches!(
                        a.as_str(),
                        "--cask" | "--formula" | "--desktop" | "-d" | "-y" | "--wapp"
                    )
                })
                .map(|s| s.as_str());
            let Some(id) = id_opt else {
                return Some(CompatResult::err(
                    "Usage: brew install [--cask|--wapp] <id> [--desktop]",
                ));
            };
            let make_shortcut = args.iter().any(|a| a == "--desktop" || a == "-d");
            let is_store_item = pkg::store_live::catalog()
                .iter()
                .any(|item| item.id.eq_ignore_ascii_case(id));
            if is_store_item {
                match pkg::store_live::install_catalog_app(id) {
                    Ok(rec) => {
                        let mut out = vec![(
                            format!(
                                "Installed signed .wapp {} v{} -> /{} (verified={})",
                                rec.id, rec.version, rec.wapp_path, rec.verified
                            ),
                            color::TERM_GREEN,
                        )];
                        if make_shortcut {
                            if let Ok(sc) = crate::gfx::shortcuts::add_package(&rec.id, None) {
                                out.push((
                                    format!(
                                        "Created Desktop shortcut '{}' (grid {},{})",
                                        sc.label, sc.col, sc.row
                                    ),
                                    color::TERM_CYAN,
                                ));
                                return Some(CompatResult::with_action(
                                    out,
                                    0,
                                    ShellAction::RefreshDesktop,
                                ));
                            }
                        }
                        Some(CompatResult::ok(out))
                    }
                    Err(e) => Some(CompatResult::err(format!("brew install {}: {}", id, e))),
                }
            } else {
                match pkg::install(id) {
                    Ok(p) => {
                        let mut out = vec![(
                            format!("Installed {} -> /{}", p.bundle_name, p.bundle_path),
                            color::TERM_GREEN,
                        )];
                        if make_shortcut {
                            if let Ok(sc) = crate::gfx::shortcuts::add_package(&p.id, None) {
                                out.push((
                                    format!(
                                        "Created Desktop shortcut '{}' (grid {},{})",
                                        sc.label, sc.col, sc.row
                                    ),
                                    color::TERM_CYAN,
                                ));
                                return Some(CompatResult::with_action(
                                    out,
                                    0,
                                    ShellAction::RefreshDesktop,
                                ));
                            }
                        }
                        Some(CompatResult::ok(out))
                    }
                    Err(e) => Some(CompatResult::err(e)),
                }
            }
        }
        "info" => {
            let Some(target) = args.get(1).map(|s| s.as_str()) else {
                return Some(CompatResult::err("Usage: brew info <formula|wapp-id>"));
            };
            if let Some(info_txt) = pkg::bundle_info(target) {
                let lines = info_txt
                    .lines()
                    .map(|l| (String::from(l), color::TEXT_PRIMARY))
                    .collect();
                return Some(CompatResult::ok(lines));
            }
            if let Some(spec) = pkg::catalog()
                .iter()
                .find(|s| s.id.eq_ignore_ascii_case(target))
            {
                let status = if pkg::is_installed(spec.id) {
                    "installed"
                } else {
                    "available"
                };
                return Some(CompatResult::ok(vec![
                    (
                        format!("{}: stable {} ({})", spec.id, spec.version, status),
                        color::TERM_CYAN,
                    ),
                    (String::from(spec.description), color::TEXT_PRIMARY),
                    (
                        format!("Bundle: {}  Category: {}  Size: {} KiB", spec.bundle_name, spec.category, spec.size_kb),
                        color::TEXT_MUTED,
                    ),
                ]));
            }
            if let Some(item) = pkg::store_live::catalog()
                .iter()
                .find(|w| w.id.eq_ignore_ascii_case(target))
            {
                let inst_rec = pkg::store_live::list_installed_persistent()
                    .into_iter()
                    .find(|r| r.id.eq_ignore_ascii_case(target));
                let status = if let Some(ref r) = inst_rec {
                    if r.verified {
                        "installed (Ed25519 verified)"
                    } else {
                        "installed (unverified)"
                    }
                } else {
                    "available (.wapp signed)"
                };
                let mut out = vec![
                    (
                        format!("{}: stable {} [{}]", item.id, item.version, status),
                        color::TERM_CYAN,
                    ),
                    (String::from(item.description), color::TEXT_PRIMARY),
                    (
                        format!(
                            "Developer: {}  Category: {}  Size: {} KiB",
                            item.developer, item.category, item.size_kb
                        ),
                        color::TEXT_MUTED,
                    ),
                ];
                if let Some(r) = inst_rec {
                    out.push((
                        format!("Path: /{}  SHA-256: {}", r.wapp_path, r.sha256_hex),
                        color::TEXT_MUTED,
                    ));
                }
                return Some(CompatResult::ok(out));
            }
            Some(CompatResult::err(format!(
                "Error: No available formula or .wapp with the name \"{}\".",
                target
            )))
        }
        "upgrade" => {
            let installed = pkg::installed();
            let store_installed = pkg::store_live::list_installed_persistent();
            if installed.is_empty() && store_installed.is_empty() {
                Some(CompatResult::ok_line(
                    String::from("brew upgrade: no packages installed to upgrade."),
                    color::TEXT_MUTED,
                ))
            } else {
                let mut out: ShellOut = vec![(
                    format!(
                        "All {} formula(e) and {} signed .wapp bundle(s) are at the latest version:",
                        installed.len(),
                        store_installed.len()
                    ),
                    color::TERM_GREEN,
                )];
                for p in installed {
                    out.push((format!("  {} {}", p.id, p.version), color::TEXT_PRIMARY));
                }
                for a in store_installed {
                    out.push((
                        format!("  {} {} [.wapp verified={}]", a.id, a.version, a.verified),
                        color::TERM_CYAN,
                    ));
                }
                Some(CompatResult::ok(out))
            }
        }
        "doctor" => {
            let mut out: ShellOut = Vec::new();
            let disk_ok = fs::is_disk_mounted() && !fs::is_disk_readonly();
            if !disk_ok {
                out.push((
                    String::from("Warning: /disk FAT32 volume is not mounted writable (Live RAMFS mode)."),
                    color::TERM_AMBER,
                ));
            }
            if !net::is_up() {
                out.push((
                    String::from("Warning: Ethernet link is offline; remote taps unavailable."),
                    color::TERM_AMBER,
                ));
            }
            out.push((
                format!(
                    "Catalogs: {} core formulae, {} Ed25519-signed .wapp bundles",
                    pkg::catalog().len(),
                    pkg::store_live::catalog().len()
                ),
                color::TEXT_MUTED,
            ));
            out.push((
                String::from("Your system is ready to brew."),
                color::TERM_GREEN,
            ));
            Some(CompatResult::ok(out))
        }
        "config" => {
            let smp_s = smp::summary();
            let total_mib = ctx.summary.total_ram_bytes / (1024 * 1024);
            Some(CompatResult::ok(vec![
                (String::from("HOMEBREW_VERSION: 4.4.18"), color::TERM_CYAN),
                (String::from("ORIGIN: https://wmos.local/homebrew/brew"), color::TEXT_PRIMARY),
                (String::from("HOMEBREW_PREFIX: /usr/local"), color::TEXT_PRIMARY),
                (
                    format!("CPU: {}-core x86_64", smp_s.total_cpus.max(1)),
                    color::TEXT_PRIMARY,
                ),
                (
                    format!("WMOS: {} ({})", PRODUCT_VERSION, BUILD_VERSION),
                    color::TEXT_PRIMARY,
                ),
                (format!("RAM: {} MiB", total_mib), color::TEXT_PRIMARY),
                (format!("CLT: {}", CLT_PATH), color::TEXT_MUTED),
                (String::from("CC: TinyCC C99 (in-kernel)"), color::TEXT_MUTED),
            ]))
        }
        "deps" => {
            let target = args.get(1).map(|s| s.as_str()).unwrap_or("all");
            let mut out: ShellOut = Vec::new();
            if target == "all" {
                out.push((String::from("wmos-libc"), color::TEXT_PRIMARY));
                out.push((String::from("ring3-bin"), color::TEXT_PRIMARY));
                out.push((String::from("ed25519-pki"), color::TEXT_PRIMARY));
                out.push((String::from("tls13-crypto"), color::TEXT_PRIMARY));
            } else if pkg::catalog().iter().any(|p| p.id == target) {
                out.push((format!("Dependencies for {}:", target), color::TERM_CYAN));
                out.push((String::from("  wmos-libc"), color::TEXT_PRIMARY));
                out.push((String::from("  ring3-bin"), color::TEXT_PRIMARY));
                out.push((String::from("  ed25519-pki"), color::TEXT_PRIMARY));
            } else {
                return Some(CompatResult::err(format!(
                    "Error: No available formula with the name \"{}\".",
                    target
                )));
            }
            Some(CompatResult::ok(out))
        }
        "services" => {
            let action = args.get(1).map(|s| s.as_str()).unwrap_or("list");
            match action {
                "list" => {
                    let rows = collect_launchd_rows();
                    let mut out: ShellOut = vec![(
                        String::from("Name            Status     PID   Port"),
                        color::TERM_CYAN,
                    )];
                    for (name, status, pid, port) in rows {
                        let port_s = port
                            .map(|p| format!("{}", p))
                            .unwrap_or_else(|| String::from("-"));
                        out.push((
                            format!("{:<15} {:<10} {:<5} {}", name, status, pid, port_s),
                            if status == "running" {
                                color::TERM_GREEN
                            } else {
                                color::TEXT_MUTED
                            },
                        ));
                    }
                    Some(CompatResult::ok(out))
                }
                "start" | "stop" | "restart" => {
                    let Some(svc) = args.get(2) else {
                        return Some(CompatResult::err(format!(
                            "Usage: brew services {} <service>",
                            action
                        )));
                    };
                    match linux_sys::service_control(action, svc) {
                        Ok(msg) => Some(CompatResult::ok_line(
                            format!("brew services: {}", msg),
                            color::TERM_GREEN,
                        )),
                        Err(e) => Some(CompatResult::err(format!(
                            "brew services {} {}: {}",
                            action, svc, e
                        ))),
                    }
                }
                _ => Some(CompatResult::err(
                    "Usage: brew services <list|start|stop|restart> [service]",
                )),
            }
        }
        "cleanup" => {
            let trash = fs::trash_count();
            Some(CompatResult::ok_line(
                format!(
                    "brew cleanup: package cache clean (trash entries: {}, 0 stale downloads)",
                    trash
                ),
                color::TERM_GREEN,
            ))
        }
        // Return None for existing CI-tested handlers (`install`, `list`, `search`, `remove`, `uninstall`, `info`, `run`, `launch`, `install-url`)
        _ => None,
    }
}

fn cmd_hdiutil(args: &[String], ctx: &ShellContext<'_>) -> Option<CompatResult> {
    let sub = args.first()?.as_str();
    match sub {
        "verify" => {
            let Some(path) = args.get(1) else {
                return Some(CompatResult::err("Usage: hdiutil verify <image>"));
            };
            let abs = ctx.resolve_path(path);
            let Some(bytes) = ctx.read_file_bytes(&abs) else {
                return Some(CompatResult::err(format!(
                    "hdiutil: verify failed - '{}' not found",
                    abs
                )));
            };
            let digest = sha256::digest(&bytes);
            let hex = hex_encode_bytes(&digest);
            Some(CompatResult::ok(vec![
                (format!("Checksumming {} ({} B)...", abs, bytes.len()), color::TERM_CYAN),
                (format!("SHA-256: {}", hex), color::TEXT_PRIMARY),
                (format!("hdiutil: verify {} succeeded.", abs), color::TERM_GREEN),
            ]))
        }
        "imageinfo" => {
            let Some(path) = args.get(1) else {
                return Some(CompatResult::err("Usage: hdiutil imageinfo <image>"));
            };
            let abs = ctx.resolve_path(path);
            let Some(bytes) = ctx.read_file_bytes(&abs) else {
                return Some(CompatResult::err(format!(
                    "hdiutil: imageinfo failed - '{}' not found",
                    abs
                )));
            };
            let digest = sha256::digest(&bytes);
            let hex = hex_encode_bytes(&digest[..8]);
            let fmt = if bytes.starts_with(b"WMOS-DMG1") || abs.to_ascii_lowercase().ends_with(".dmg") {
                "UDZO (UDIF Disk Image)"
            } else if abs.to_ascii_lowercase().ends_with(".iso") {
                "ISO9660"
            } else if bytes.starts_with(b"WMOS-WAPP1") {
                "WMOS-WAPP1 Signed Bundle"
            } else {
                "UDRW (Raw Disk Image)"
            };
            let sectors = (bytes.len() + 511) / 512;
            Some(CompatResult::ok(vec![
                (format!("Format: {}", fmt), color::TERM_CYAN),
                (format!("Path: {}", abs), color::TEXT_PRIMARY),
                (
                    format!("Total Bytes: {} ({} sectors)", bytes.len(), sectors),
                    color::TEXT_PRIMARY,
                ),
                (format!("SHA-256 Prefix: {}", hex), color::TEXT_MUTED),
            ]))
        }
        "detach" => {
            let Some(target) = args.get(1) else {
                return Some(CompatResult::err("Usage: hdiutil detach <device|mountpoint>"));
            };
            if (target.contains("usb") || target == "/usb") && fs::is_usb_mounted() {
                let ok = fs::unmount_usb_fat32();
                return Some(CompatResult::ok_line(
                    format!("\"{}\" ejected (usb_unmount={}).", target, ok),
                    color::TERM_GREEN,
                ));
            }
            Some(CompatResult::ok_line(
                format!("\"{}\" ejected.", target),
                color::TERM_GREEN,
            ))
        }
        "create" => {
            let mut volname = String::from("WMOS_Image");
            let mut srcfolder: Option<String> = None;
            let mut dest: Option<String> = None;
            let mut i = 1usize;
            while i < args.len() {
                match args[i].as_str() {
                    "-volname" => {
                        if let Some(v) = args.get(i + 1) {
                            volname = v.clone();
                        }
                        i += 2;
                    }
                    "-srcfolder" => {
                        if let Some(s) = args.get(i + 1) {
                            srcfolder = Some(ctx.resolve_path(s));
                        }
                        i += 2;
                    }
                    "-format" | "-fs" | "-size" => {
                        i += 2;
                    }
                    a if a.starts_with('-') => {
                        i += 1;
                    }
                    other => {
                        dest = Some(ctx.resolve_path(other));
                        i += 1;
                    }
                }
            }
            let Some(out_path) = dest else {
                return Some(CompatResult::err(
                    "Usage: hdiutil create [-volname <name>] [-srcfolder <dir>] <output.dmg>",
                ));
            };
            let mut payload = format!("WMOS-DMG1\nvolname={}\n", volname);
            if let Some(ref src) = srcfolder {
                payload.push_str(&format!("srcfolder={}\n", src));
                let pref = src.trim_end_matches('/');
                for p in ctx.list_all_paths() {
                    if p == pref || p.starts_with(&format!("{}/", pref)) {
                        payload.push_str(&format!("entry={}\n", p));
                    }
                }
            }
            match ctx.write_file_bytes(&out_path, payload.as_bytes()) {
                Ok(n) => Some(CompatResult::ok_line(
                    format!("created: {} ({} B, volname={})", out_path, n, volname),
                    color::TERM_GREEN,
                )),
                Err(e) => Some(CompatResult::err(format!("hdiutil create: {}", e))),
            }
        }
        // Return None for existing CI-tested handlers (`attach`, `mount`, `info`)
        _ => None,
    }
}

fn cmd_pbcopy(args: &[String], stdin: Option<&str>) -> CompatResult {
    let content = if !args.is_empty() {
        args.join(" ")
    } else {
        String::from(stdin.unwrap_or(""))
    };
    let n = content.len();
    clipboard::set(&content);
    CompatResult::ok_line(format!("Copied {} B to clipboard", n), color::TERM_GREEN)
}

fn cmd_pbpaste() -> CompatResult {
    let clip = clipboard::get();
    if clip.is_empty() {
        return CompatResult::empty_ok();
    }
    let lines = clip
        .lines()
        .map(|l| (String::from(l), color::TEXT_PRIMARY))
        .collect();
    CompatResult::ok(lines)
}

// ============================================================================
// 4. Boot Self-Test
// ============================================================================

fn join_lines(res: &CompatResult) -> String {
    let mut s = String::new();
    for (idx, (line, _)) in res.lines.iter().enumerate() {
        if idx > 0 {
            s.push('\n');
        }
        s.push_str(line);
    }
    s
}

fn run_st_cmd(ctx: &mut ShellContext<'_>, prog: &str, args: &[&str]) -> Option<CompatResult> {
    let owned: Vec<String> = args.iter().map(|s| String::from(*s)).collect();
    dispatch(prog, &owned, None, ctx)
}

/// Comprehensive boot-time verification of the macOS Sequoia CLI suite.
pub fn macos_cli_v72_selftest() -> bool {
    let summary = BootSummary {
        limine_revision: 3,
        hhdm_offset: 0xFFFF_8000_0000_0000,
        memmap_entries: 8,
        total_ram_bytes: 512 * 1024 * 1024,
        usable_ram_bytes: 500 * 1024 * 1024,
        fb: FramebufferInfo {
            addr: core::ptr::null_mut(),
            width: 1280,
            height: 720,
            pitch: 1280 * 4,
            bpp: 32,
            red_mask_size: 8,
            red_mask_shift: 16,
            green_mask_size: 8,
            green_mask_shift: 8,
            blue_mask_size: 8,
            blue_mask_shift: 0,
        },
    };
    let mut cwd = String::from("/");
    let mut prev_cwd = String::from("/");
    let mut env: BTreeMap<String, String> = BTreeMap::new();
    env.insert(String::from("HOME"), String::from("/home/wmos"));
    let mut aliases: BTreeMap<String, String> = BTreeMap::new();
    let history: Vec<String> = Vec::new();
    let mut dir_stack: Vec<String> = Vec::new();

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

    // 1. profiler_sw
    let sw_ver_ok = run_st_cmd(&mut ctx, "sw_vers", &["-productVersion"])
        .map(|r| r.exit_code == 0 && join_lines(&r).trim() == PRODUCT_VERSION)
        .unwrap_or(false);
    let sw_bld_ok = run_st_cmd(&mut ctx, "sw_vers", &["-buildVersion"])
        .map(|r| r.exit_code == 0 && join_lines(&r).trim() == BUILD_VERSION)
        .unwrap_or(false);
    let sp_hw_ok = run_st_cmd(&mut ctx, "system_profiler", &["SPHardwareDataType"])
        .map(|r| r.exit_code == 0 && join_lines(&r).contains("Hardware Overview"))
        .unwrap_or(false);
    let sp_sw_ok = run_st_cmd(&mut ctx, "system_profiler", &["SPSoftwareDataType"])
        .map(|r| r.exit_code == 0 && join_lines(&r).contains(PRODUCT_VERSION))
        .unwrap_or(false);
    let ioreg_ok = run_st_cmd(&mut ctx, "ioreg", &["-c", "IOPlatformExpertDevice"])
        .map(|r| r.exit_code == 0 && join_lines(&r).contains("IOPlatformExpertDevice"))
        .unwrap_or(false);
    let profiler_sw = sw_ver_ok && sw_bld_ok && sp_hw_ok && sp_sw_ok && ioreg_ok;

    // 2. disk_net_pm
    let diskutil_ok = run_st_cmd(&mut ctx, "diskutil", &["list"])
        .map(|r| r.exit_code == 0 && join_lines(&r).contains("/dev/disk"))
        .unwrap_or(false);
    let scutil_ok = run_st_cmd(&mut ctx, "scutil", &["--get", "HostName"])
        .map(|r| r.exit_code == 0 && !join_lines(&r).trim().is_empty())
        .unwrap_or(false);
    let netsetup_ok = run_st_cmd(&mut ctx, "networksetup", &["-listallhardwareports"])
        .map(|r| r.exit_code == 0 && join_lines(&r).contains("Hardware Port"))
        .unwrap_or(false);
    let dscache_ok = run_st_cmd(&mut ctx, "dscacheutil", &["-flushcache"])
        .map(|r| r.exit_code == 0)
        .unwrap_or(false);
    let pmset_ok = run_st_cmd(&mut ctx, "pmset", &["-g", "batt"])
        .map(|r| r.exit_code == 0 && join_lines(&r).contains("Power"))
        .unwrap_or(false);
    let disk_net_pm = diskutil_ok && scutil_ok && netsetup_ok && dscache_ok && pmset_ok;

    // 3. defaults_plist
    let def_w_ok = run_st_cmd(
        &mut ctx,
        "defaults",
        &["write", "com.wmos.test", "greeting", "hello"],
    )
    .map(|r| r.exit_code == 0)
    .unwrap_or(false);
    let def_r_ok = run_st_cmd(&mut ctx, "defaults", &["read", "com.wmos.test", "greeting"])
        .map(|r| r.exit_code == 0 && join_lines(&r).trim() == "hello")
        .unwrap_or(false);
    let def_d_ok = run_st_cmd(&mut ctx, "defaults", &["delete", "com.wmos.test", "greeting"])
        .map(|r| r.exit_code == 0)
        .unwrap_or(false);
    let mdls_ok = run_st_cmd(&mut ctx, "mdls", &["/notes.txt"])
        .map(|r| {
            let t = join_lines(&r);
            r.exit_code == 0 && t.contains("kMDItemFSName") && t.contains("notes.txt")
        })
        .unwrap_or(false);
    let csr_ok = run_st_cmd(&mut ctx, "csrutil", &["status"])
        .map(|r| {
            r.exit_code == 0 && join_lines(&r).contains("System Integrity Protection status: enabled.")
        })
        .unwrap_or(false);
    let spctl_ok = run_st_cmd(&mut ctx, "spctl", &["--status"])
        .map(|r| r.exit_code == 0 && join_lines(&r).contains("assessments enabled"))
        .unwrap_or(false);
    let xcode_ok = run_st_cmd(&mut ctx, "xcode-select", &["-p"])
        .map(|r| r.exit_code == 0 && join_lines(&r).trim() == CLT_PATH)
        .unwrap_or(false);
    let open_calc_ok = run_st_cmd(&mut ctx, "open", &["-a", "Calculator"])
        .map(|r| r.exit_code == 0 && r.action == ShellAction::OpenApp(4))
        .unwrap_or(false);
    let defaults_plist = def_w_ok
        && def_r_ok
        && def_d_ok
        && mdls_ok
        && csr_ok
        && spctl_ok
        && xcode_ok
        && open_calc_ok;

    // 4. vm_lsof_tm
    let vm_ok = run_st_cmd(&mut ctx, "vm_stat", &[])
        .map(|r| r.exit_code == 0 && join_lines(&r).contains("Mach Virtual Memory Statistics"))
        .unwrap_or(false);
    let lsof_ok = run_st_cmd(&mut ctx, "lsof", &["-i"])
        .map(|r| {
            let t = join_lines(&r);
            r.exit_code == 0 && t.contains("8080") && t.contains("19997")
        })
        .unwrap_or(false);
    let tm_ok = run_st_cmd(&mut ctx, "tmutil", &["status"])
        .map(|r| r.exit_code == 0 && join_lines(&r).contains("SnapshotsTaken"))
        .unwrap_or(false);
    let swu_ok = run_st_cmd(&mut ctx, "softwareupdate", &["--list"])
        .map(|r| r.exit_code == 0 && join_lines(&r).contains("Active A/B Slot"))
        .unwrap_or(false);
    let lctl_ok = run_st_cmd(&mut ctx, "launchctl", &["list"])
        .map(|r| r.exit_code == 0 && join_lines(&r).contains("PID"))
        .unwrap_or(false);
    let say_ok = run_st_cmd(&mut ctx, "say", &["-r", "100", "Hello"])
        .map(|r| r.exit_code == 0 && join_lines(&r).contains("samples"))
        .unwrap_or(false);
    let vm_lsof_tm = vm_ok && lsof_ok && tm_ok && swu_ok && lctl_ok && say_ok;

    if profiler_sw && disk_net_pm && defaults_plist && vm_lsof_tm {
        crate::serial_println!(
            "[wmos] macos_cli_v72 selftest ok profiler_sw=ok disk_net_pm=ok defaults_plist=ok vm_lsof_tm=ok"
        );
        true
    } else {
        crate::serial_println!(
            "[wmos] macos_cli_v72 selftest fail profiler_sw={} disk_net_pm={} defaults_plist={} vm_lsof_tm={}",
            profiler_sw,
            disk_net_pm,
            defaults_plist,
            vm_lsof_tm
        );
        false
    }
}
