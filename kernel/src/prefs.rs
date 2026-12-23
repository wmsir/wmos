//! Persistent WMOS System Preferences Engine (`/disk/wmos-prefs.cfg`).
//!
//! Stores user-configurable desktop, locale, audio, network, and MicroVM settings
//! in a resilient `key=value` text format backed by the mounted FAT32 `/disk/` volume.
//! Safe on 0-disk Live ISO boots: in-memory updates still succeed without I/O errors.

use alloc::format;
use alloc::string::String;

use crate::arch::sync::{LOCK_LEVEL_SUBSYSTEM, TicketSpinLock};
use crate::fs;
use crate::serial_println;

/// Canonical on-disk configuration path when a writable `/disk/` volume is mounted.
pub const PREFS_PATH: &str = "/disk/wmos-prefs.cfg";

/// Minimum allowed MicroVM guest RAM allocation in MiB.
pub const MIN_MICROVM_RAM_MIB: u32 = 64;

/// Maximum allowed MicroVM guest RAM allocation in MiB.
pub const MAX_MICROVM_RAM_MIB: u32 = 2048;

/// Persistent system preferences shared across desktop, shell, audio, and MicroVM subsystems.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SystemPrefs {
    pub theme: String,
    pub wallpaper: String,
    pub locale: String,
    pub ui_plugin: String,
    pub volume: u8,
    pub hostname: String,
    pub dns_ip: [u8; 4],
    pub dns_port: u16,
    pub auto_dhcp: bool,
    pub oobe_done: bool,
    pub microvm_ram_mib: u32,
}

impl Default for SystemPrefs {
    fn default() -> Self {
        Self {
            theme: String::from("dark"),
            wallpaper: String::from("sequoia_4k"),
            locale: String::from("zh-CN"),
            ui_plugin: String::from("auto"),
            volume: 75,
            hostname: String::from("wmos-mac"),
            dns_ip: [0, 0, 0, 0],
            dns_port: 53,
            auto_dhcp: true,
            oobe_done: false,
            microvm_ram_mib: 512,
        }
    }
}

static PREFS: TicketSpinLock<Option<SystemPrefs>> =
    TicketSpinLock::with_level(None, LOCK_LEVEL_SUBSYSTEM, "system_prefs");

fn parse_u32_strict(raw: &str) -> Result<u32, &'static str> {
    let s = raw.trim();
    if s.is_empty() {
        return Err("Empty integer value");
    }
    let mut acc: u32 = 0;
    for b in s.bytes() {
        if !b.is_ascii_digit() {
            return Err("Invalid integer value");
        }
        acc = acc
            .checked_mul(10)
            .and_then(|v| v.checked_add((b - b'0') as u32))
            .ok_or("Integer overflow")?;
    }
    Ok(acc)
}

fn parse_bool_strict(raw: &str) -> Result<bool, &'static str> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "true" | "1" | "yes" | "on" => Ok(true),
        "false" | "0" | "no" | "off" => Ok(false),
        _ => Err("Invalid boolean (expected true/false)"),
    }
}

fn parse_ipv4_strict(raw: &str) -> Result<[u8; 4], &'static str> {
    let s = raw.trim();
    if s.eq_ignore_ascii_case("auto") || s.eq_ignore_ascii_case("dhcp") {
        return Ok([0, 0, 0, 0]);
    }
    let mut out = [0u8; 4];
    let mut count = 0usize;
    for part in s.split('.') {
        if count >= 4 {
            return Err("Invalid IPv4 address");
        }
        let val = parse_u32_strict(part).map_err(|_| "Invalid IPv4 octet")?;
        if val > 255 {
            return Err("IPv4 octet out of range");
        }
        out[count] = val as u8;
        count += 1;
    }
    if count != 4 {
        return Err("Invalid IPv4 address");
    }
    Ok(out)
}

fn validate_hostname(raw: &str) -> Result<String, &'static str> {
    let s = raw.trim();
    if s.is_empty() || s.len() > 63 {
        return Err("Hostname must be 1..=63 characters");
    }
    let bytes = s.as_bytes();
    if matches!(bytes[0], b'-' | b'.') || matches!(bytes[bytes.len() - 1], b'-' | b'.') {
        return Err("Hostname cannot start or end with '-' or '.'");
    }
    for &b in bytes {
        if !(b.is_ascii_alphanumeric() || b == b'-' || b == b'_' || b == b'.') {
            return Err("Hostname contains invalid characters");
        }
    }
    Ok(String::from(s))
}

fn validate_wallpaper(raw: &str) -> Result<String, &'static str> {
    let s = raw.trim();
    if s.is_empty() || s.len() > 128 {
        return Err("Wallpaper path must be 1..=128 bytes");
    }
    if s.contains("..") || s.bytes().any(|b| b < 0x20 || b == 0x7F) {
        return Err("Invalid wallpaper path");
    }
    Ok(String::from(s))
}

impl SystemPrefs {
    /// Serializes preferences into canonical LF-delimited `key=value\n` text.
    pub fn to_cfg_text(&self) -> String {
        format!(
            "theme={}\nwallpaper={}\nlocale={}\nui_plugin={}\nvolume={}\nhostname={}\ndns_ip={}.{}.{}.{}\ndns_port={}\nauto_dhcp={}\noobe_done={}\nmicrovm_ram_mib={}\n",
            self.theme,
            self.wallpaper,
            self.locale,
            self.ui_plugin,
            self.volume,
            self.hostname,
            self.dns_ip[0],
            self.dns_ip[1],
            self.dns_ip[2],
            self.dns_ip[3],
            self.dns_port,
            self.auto_dhcp,
            self.oobe_done,
            self.microvm_ram_mib
        )
    }

    /// Parses `key=value` configuration text (LF or CRLF), ignoring unknown or corrupted lines
    /// and clamping numeric ranges cleanly.
    pub fn from_cfg_text(text: &str) -> Self {
        let mut prefs = Self::default();
        for raw_line in text.split('\n') {
            let line = raw_line.trim_end_matches('\r').trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let Some((k, v)) = line.split_once('=') else {
                continue;
            };
            let _ = prefs.apply_field(k.trim(), v.trim());
        }
        prefs
    }

    /// Validates, normalizes, and applies a single `key=value` field update in place.
    pub fn apply_field(&mut self, key: &str, value: &str) -> Result<String, &'static str> {
        let k = key.trim().to_ascii_lowercase();
        let v = value.trim();
        match k.as_str() {
            "theme" => {
                let norm = match v.to_ascii_lowercase().as_str() {
                    "dark" => "dark",
                    "light" => "light",
                    "ocean" => "ocean",
                    "amber" => "amber",
                    _ => return Err("Invalid theme (expected dark/light/ocean/amber)"),
                };
                self.theme = String::from(norm);
                Ok(self.theme.clone())
            }
            "wallpaper" => {
                let clean = validate_wallpaper(v)?;
                self.wallpaper = clean.clone();
                Ok(clean)
            }
            "locale" => {
                let norm = match v.to_ascii_lowercase().as_str() {
                    "zh-cn" | "zh_cn" | "zh" | "zh_cn.utf-8" | "zh-cn.utf-8" | "cn" => "zh-CN",
                    "en-us" | "en_us" | "en" | "en_us.utf-8" | "en-us.utf-8" | "us" => "en-US",
                    _ => return Err("Invalid locale (expected zh-CN or en-US)"),
                };
                self.locale = String::from(norm);
                Ok(self.locale.clone())
            }
            "ui_plugin" => {
                let norm = match v.to_ascii_lowercase().as_str() {
                    "auto" => "auto",
                    "macos" => "macos",
                    "ipados" => "ipados",
                    "ios" => "ios",
                    "classic" => "classic",
                    _ => return Err("Invalid ui_plugin (expected auto/macos/ipados/ios/classic)"),
                };
                self.ui_plugin = String::from(norm);
                Ok(self.ui_plugin.clone())
            }
            "volume" => {
                let raw = parse_u32_strict(v)?;
                let clamped = raw.min(100) as u8;
                self.volume = clamped;
                Ok(format!("{}", clamped))
            }
            "hostname" => {
                let clean = validate_hostname(v)?;
                self.hostname = clean.clone();
                Ok(clean)
            }
            "dns_ip" => {
                let ip = parse_ipv4_strict(v)?;
                self.dns_ip = ip;
                Ok(format!("{}.{}.{}.{}", ip[0], ip[1], ip[2], ip[3]))
            }
            "dns_port" => {
                let raw = parse_u32_strict(v)?;
                if raw == 0 || raw > 65535 {
                    return Err("DNS port must be 1..=65535");
                }
                self.dns_port = raw as u16;
                Ok(format!("{}", self.dns_port))
            }
            "auto_dhcp" => {
                let b = parse_bool_strict(v)?;
                self.auto_dhcp = b;
                Ok(String::from(if b { "true" } else { "false" }))
            }
            "oobe_done" => {
                let b = parse_bool_strict(v)?;
                self.oobe_done = b;
                Ok(String::from(if b { "true" } else { "false" }))
            }
            "microvm_ram_mib" => {
                let raw = parse_u32_strict(v)?;
                let clamped = raw.clamp(MIN_MICROVM_RAM_MIB, MAX_MICROVM_RAM_MIB);
                self.microvm_ram_mib = clamped;
                Ok(format!("{}", clamped))
            }
            _ => Err("Unknown preference key"),
        }
    }
}

/// Returns a cloned snapshot of the active system preferences.
pub fn get() -> SystemPrefs {
    let mut g = PREFS.lock();
    g.get_or_insert_with(SystemPrefs::default).clone()
}

/// Validates and updates a single preference field, persisting `/disk/wmos-prefs.cfg`
/// when a writable disk is mounted.
pub fn set_field(key: &str, value: &str) -> Result<SystemPrefs, &'static str> {
    let k = key.trim();
    let (updated, norm_val) = {
        let mut g = PREFS.lock();
        let cur = g.get_or_insert_with(SystemPrefs::default);
        let mut candidate = cur.clone();
        let norm_val = candidate.apply_field(k, value)?;
        *cur = candidate.clone();
        (candidate, norm_val)
    };
    if fs::is_disk_mounted() && !fs::is_disk_readonly() {
        let payload = updated.to_cfg_text();
        fs::write(PREFS_PATH, payload.as_bytes())?;
        serial_println!("[wmos] prefs saved key={} val={}", k, norm_val);
    }
    Ok(updated)
}

/// Loads `/disk/wmos-prefs.cfg` from the mounted disk into global preferences.
/// Returns `true` when the file existed and was loaded cleanly.
pub fn load_from_disk() -> bool {
    if !fs::is_disk_mounted() {
        return false;
    }
    let Some(raw) = fs::read_to_string(PREFS_PATH) else {
        return false;
    };
    let loaded = SystemPrefs::from_cfg_text(&raw);
    {
        let mut g = PREFS.lock();
        *g = Some(loaded.clone());
    }
    serial_println!(
        "[wmos] prefs loaded file=/disk/wmos-prefs.cfg theme={} locale={} vol={} host={}",
        loaded.theme,
        loaded.locale,
        loaded.volume,
        loaded.hostname
    );
    true
}

/// Writes the current global preferences to `/disk/wmos-prefs.cfg` when a writable disk is mounted.
#[allow(dead_code)]
pub fn save_to_disk() -> Result<usize, &'static str> {
    if !fs::is_disk_mounted() {
        return Err("No FAT32 disk mounted");
    }
    if fs::is_disk_readonly() {
        return Err("Disk mounted read-only");
    }
    let payload = get().to_cfg_text();
    fs::write(PREFS_PATH, payload.as_bytes())
}

/// Resets global preferences to built-in defaults and persists to disk if mounted and writable.
#[allow(dead_code)]
pub fn reset_defaults() -> Result<usize, &'static str> {
    let defaults = SystemPrefs::default();
    {
        let mut g = PREFS.lock();
        *g = Some(defaults.clone());
    }
    if fs::is_disk_mounted() && !fs::is_disk_readonly() {
        let payload = defaults.to_cfg_text();
        fs::write(PREFS_PATH, payload.as_bytes())
    } else {
        Ok(0)
    }
}

/// Self-test verifying serialization round-trip, CRLF/corrupt-line resilience, clamping bounds,
/// and invalid-input rejection without mutating global or on-disk state.
#[allow(dead_code)]
pub fn prefs_selftest() -> bool {
    let custom = SystemPrefs {
        theme: String::from("light"),
        wallpaper: String::from("sonoma"),
        locale: String::from("en-US"),
        ui_plugin: String::from("ipados"),
        volume: 88,
        hostname: String::from("wmos-pro"),
        dns_ip: [1, 1, 1, 1],
        dns_port: 5353,
        auto_dhcp: false,
        oobe_done: true,
        microvm_ram_mib: 1024,
    };

    let cfg = custom.to_cfg_text();
    let persist_fmt_ok = cfg.contains("theme=light\n")
        && cfg.contains("wallpaper=sonoma\n")
        && cfg.contains("locale=en-US\n")
        && cfg.contains("ui_plugin=ipados\n")
        && cfg.contains("volume=88\n")
        && cfg.contains("hostname=wmos-pro\n")
        && cfg.contains("dns_ip=1.1.1.1\n")
        && cfg.contains("dns_port=5353\n")
        && cfg.contains("auto_dhcp=false\n")
        && cfg.contains("oobe_done=true\n")
        && cfg.contains("microvm_ram_mib=1024\n")
        && !cfg.contains('\r');

    let parsed = SystemPrefs::from_cfg_text(&cfg);
    let noisy = format!(
        "# WMOS prefs test\r\nunknown_key=ignored\r\ncorrupt_line_no_eq\r\n{}\r\nvolume=bad_int\r\n",
        cfg.replace('\n', "\r\n")
    );
    let parsed_noisy = SystemPrefs::from_cfg_text(&noisy);
    let parse_ok = parsed == custom && parsed_noisy == custom;

    let low_clamped = SystemPrefs::from_cfg_text("volume=0\nmicrovm_ram_mib=16\n");
    let high_clamped = SystemPrefs::from_cfg_text("volume=250\nmicrovm_ram_mib=8192\n");
    let mut mut_probe = SystemPrefs::default();
    let mut_vol_ok = mut_probe.apply_field("volume", "140").is_ok() && mut_probe.volume == 100;
    let mut_ram_low_ok =
        mut_probe.apply_field("microvm_ram_mib", "32").is_ok() && mut_probe.microvm_ram_mib == 64;
    let mut_ram_hi_ok =
        mut_probe.apply_field("microvm_ram_mib", "4096").is_ok() && mut_probe.microvm_ram_mib == 2048;

    let reject_ok = mut_probe.apply_field("theme", "neon_bad").is_err()
        && mut_probe.apply_field("locale", "fr-FR").is_err()
        && mut_probe.apply_field("ui_plugin", "invalid_ui").is_err()
        && mut_probe.apply_field("volume", "abc").is_err()
        && mut_probe.apply_field("hostname", "-bad-").is_err()
        && mut_probe.apply_field("dns_ip", "999.1.2.3").is_err()
        && mut_probe.apply_field("dns_port", "0").is_err()
        && mut_probe.apply_field("auto_dhcp", "maybe").is_err()
        && mut_probe.apply_field("wallpaper", "../secret").is_err()
        && mut_probe.apply_field("does_not_exist", "1").is_err();

    let clamp_ok = low_clamped.volume == 0
        && low_clamped.microvm_ram_mib == MIN_MICROVM_RAM_MIB
        && high_clamped.volume == 100
        && high_clamped.microvm_ram_mib == MAX_MICROVM_RAM_MIB
        && mut_vol_ok
        && mut_ram_low_ok
        && mut_ram_hi_ok
        && reject_ok;

    if parse_ok && clamp_ok && persist_fmt_ok {
        serial_println!("[wmos] prefs selftest ok parse=ok clamp=ok persist_fmt=ok");
        true
    } else {
        false
    }
}
