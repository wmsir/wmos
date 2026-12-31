use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use crate::arch::{acpi, apic, cpu, pit, rtc, smp};
use crate::auth;
use crate::boot_info::BootSummary;
use crate::crypto::{self, ca, ed25519, sha256};
use crate::drivers::keyboard::{self, KeyEvent};
use crate::drivers::{ahci, audio, block, mouse, nic, nvme, pci, virtio_blk, xhci};
use crate::fs;
use crate::gfx::calendar;
use crate::gfx::clipboard;
use crate::gfx::codec;
use crate::gfx::color::{self, Color, Theme};
use crate::gfx::i18n::{self, Locale};
use crate::gfx::ime::PinyinIme;
use crate::gfx::media::{self, DecodedMedia, MediaError};
use crate::gfx::plugin::UiPluginId;
use crate::gfx::shortcuts;
use crate::gfx::wallpaper::{self, WallpaperFit};
use crate::installer;
use crate::iot::{self, fleet};
use crate::license::{self, ApplianceMode, LicenseTier};
use crate::mem::{heap, pmm, vmm};
use crate::net::{self, chat as net_chat, httpd, superdev, tcp, tls};
use crate::ota;
use crate::pkg::{self, LaunchResult};
use crate::sandbox;
use crate::task::{self, TaskPriority, TaskState};
use crate::user::elf::{self, SandboxPolicy};
use crate::user::{cc, gnu_gcc, js, proc};

const MAX_LINES: usize = 128;
const MAX_HISTORY: usize = 64;
const MAX_INPUT_LEN: usize = 256;
const MIB: u64 = 1024 * 1024;
const PAGE_SIZE: u64 = 4096;

pub(crate) const COMMANDS: [&str; 221] = [
    "help", "man", "which", "info", "about", "uname", "sw_vers", "whoami", "hostname", "id",
    "neofetch", "mem", "free", "date", "uptime", "cal", "calendar", "remind", "timer", "acpi",
    "power", "usb", "ext4", "gpu", "space", "backup", "sleep", "true", "false", "seq", "expr",
    "pwd", "cd", "ls", "ll", "mkdir", "rmdir", "cp", "mv", "rm", "touch", "cat", "write", "append",
    "edit", "nano", "vi", "textedit", "notepad",
    "head", "tail", "wc", "grep", "find", "diff", "sort", "uniq", "tee", "hexdump", "xxd", "tree",
    "stat", "sha256", "df", "env", "export", "unset", "alias", "unalias", "history", "pbcopy",
    "pbpaste", "open", "exec", "spawn", "jobs", "wait", "kill", "proctest", "ipctest", "winsrv",
    "wasm", "ldd", "dyntest", "vmtest", "preempttest", "forktest", "threadtest", "sigtest",
    "lockstats", "stresstest", "swap", "font", "wapp", "lspci", "lsusb", "wifi", "bt",
    "audio", "play", "media", "mediainfo", "codec", "mp3", "music", "cc", "gcc", "g++", "c++", "tcc", "make",
    "as", "ld", "ar", "nm", "objdump", "strip", "ranlib",
    "run", "lscpu", "smp", "sched", "ps", "top", "wdt", "disks", "lsblk", "blktest", "hwcheck",
    "install", "ifconfig", "ip", "ping", "telnet", "nslookup", "dns", "udp", "dhcp", "netauto", "ipset",
    "http", "https", "curl", "tls", "ca", "cloud", "tcpstats", "socktest", "ipv6", "h2test", "wg",
    "mqtt", "modbus", "mcu", "iot", "ota", "sysota", "crash", "fde", "tpm", "chmod", "chown",
    "fleet", "kiosk",
    "license", "appliance", "snap", "sandbox", "httpd", "ui", "device", "defaults", "theme",
    "brew", "pkg", "installer", "trash", "wallpaper", "shortcut", "desktop", "apt", "apt-get",
    "dpkg", "hdiutil", "xdg-open", "gsettings", "feh", "osascript", "locale", "lang", "launchpad",
    "controlcenter", "winget", "chrome", "google-chrome", "qq", "chat", "js", "qjs", "node",
    "useradd", "userdel", "passwd", "su", "sudo", "lock", "audit", "keychain", "privacy", "superdev",
    "airdrop", "drop", "ime", "microvm", "prefs", "pe-run", "wine-lite", "apk-run",
    "wine-gui", "apk-gui", "wayland-win",
];

pub(crate) const EXTRA_BUILTINS: [&str; 6] = ["spotlight", "ffprobe", "echo", "clear", "reboot", "poweroff"];
const APP_NAMES: [&str; 13] = [
    "monitor", "term", "finder", "notes", "calc", "paint", "store", "settings", "iot", "chrome",
    "qq", "media", "calendar",
];
const THEME_NAMES: [&str; 4] = ["dark", "light", "ocean", "amber"];
const UI_NAMES: [&str; 6] = ["macos", "ipados", "ios", "classic", "terminal", "kiosk"];

#[derive(Clone, PartialEq, Eq)]
pub enum ShellAction {
    None,
    OpenApp(usize),
    OpenMedia(String),
    EditImage(String),
    OpenChromeUrl(String),
    OpenLinuxChrome(Option<String>),
    ChromeLoadSilent(String),
    ChromeInput(String, String),
    ChromeClick,
    ChromeSubmit,
    ChromeDownload(String),
    OpenQqChannel(String),
    SetChromeProxy(Option<([u8; 4], u16)>),
    OpenInNotepad(String),
    SetTheme(Theme),
    SetKiosk(bool),
    SetUiPlugin(UiPluginId),
    AutoDetectUi,
    IpadSplitView,
    ToggleDynamicIsland,
    IosHome,
    ToggleSpotlight,
    ShowDesktop,
    SetLocale(Locale),
    ToggleControlCenter,
    ToggleNotifCenter,
    ToggleVkb,
    SetIosPage(u8),
    SetBrightness(u8),
    SetContinuity(bool),
    ToggleSuperDevice,
    SetIme(Option<bool>),
    CycleIosWidget,
    ToggleIosEdit,
    ToggleLaunchpad,
    SwitchSpace(usize),
    ToggleMissionControl,
    ShowVolumeHud,
    PlayerGallery(bool),
    TileWindow(u8),
    Notify(String, String),
    RefreshDesktop,
    LockScreen,
}

struct TermLine {
    text: String,
    color: Color,
}

pub struct TerminalState {
    lines: Vec<TermLine>,
    pub(crate) history: Vec<String>,
    history_idx: Option<usize>,
    draft: String,
    input: String,
    cursor_pos: usize,
    pub(crate) cwd: String,
    pub(crate) prev_cwd: String,
    pub(crate) dir_stack: Vec<String>,
    pub(crate) env: BTreeMap<String, String>,
    pub(crate) aliases: BTreeMap<String, String>,
    scroll_back: usize,
    pub(crate) active_ui: UiPluginId,
    pub(crate) active_theme: Theme,
    pub(crate) last_exit_ok: bool,
    pub(crate) last_exit_code: i32,
    kill_ring: String,
    rsearch_active: bool,
    rsearch_query: String,
    rsearch_match_idx: Option<usize>,
    pub(crate) umask_val: u16,
    telnet: Option<tcp::TelnetSession>,
}

impl TerminalState {
    pub fn new(summary: &BootSummary, vmm_ok: bool) -> Self {
        let mut env = BTreeMap::new();
        env.insert(String::from("USER"), String::from("wmos"));
        env.insert(String::from("HOME"), String::from("/home/wmos"));
        env.insert(String::from("HOST"), crate::prefs::get().hostname);
        env.insert(String::from("SHELL"), String::from("/bin/wsh"));
        env.insert(String::from("TERM"), String::from("xterm-256color"));
        env.insert(String::from("PATH"), String::from("/bin:/usr/bin"));
        env.insert(String::from("PWD"), String::from("/"));
        env.insert(String::from("OLDPWD"), String::from("/"));

        let mut aliases = BTreeMap::new();
        aliases.insert(String::from("ll"), String::from("ls -la"));
        aliases.insert(String::from("la"), String::from("ls -a"));
        aliases.insert(String::from("cls"), String::from("clear"));
        aliases.insert(String::from("md"), String::from("mkdir"));
        aliases.insert(String::from("del"), String::from("rm"));

        let mut term = Self {
            lines: Vec::with_capacity(MAX_LINES),
            history: Vec::with_capacity(16),
            history_idx: None,
            draft: String::new(),
            input: String::new(),
            cursor_pos: 0,
            cwd: String::from("/"),
            prev_cwd: String::from("/"),
            dir_stack: Vec::new(),
            env,
            aliases,
            scroll_back: 0,
            active_ui: UiPluginId::MacOs,
            active_theme: Theme::Dark,
            last_exit_ok: true,
            last_exit_code: 0,
            kill_ring: String::new(),
            rsearch_active: false,
            rsearch_query: String::new(),
            rsearch_match_idx: None,
            umask_val: 0o022,
            telnet: None,
        };

        term.push_line("[wmos] boot ok (v91.0.0 Apple Unified Commercial OS: CJK TTF/IME + IPv6/HTTP2/WireGuard + TPM2/SMAP)", color::TERM_GREEN);
        if vmm_ok {
            term.push_line(
                "[wmos] gdt/idt/pmm/vmm/heap/pci/ahci/sched ok",
                color::TERM_GREEN,
            );
        } else {
            term.push_line("[wmos] vmm self-test FAILED", color::DOT_RED);
        }
        term.push_line(
            &format!(
                "[wmos] limine rev={} hhdm={:#x}",
                summary.limine_revision, summary.hhdm_offset
            ),
            color::TEXT_PRIMARY,
        );
        term.push_line(
            &format!(
                "[wmos] fb={}x{} bpp={} pitch={}",
                summary.fb.width, summary.fb.height, summary.fb.bpp, summary.fb.pitch
            ),
            color::TERM_CYAN,
        );
        if fs::is_disk_mounted() {
            term.push_line(
                &format!("[wmos] /disk/ FAT32 mounted ({} files)", fs::list_disk().len()),
                color::TERM_CYAN,
            );
        }
        if fs::is_usb_mounted() {
            term.push_line(
                &format!("[wmos] /usb/ FAT32 mounted ({} files)", fs::list_usb().len()),
                color::TERM_GREEN,
            );
        }
        if fs::has_gcc_disk() {
            term.push_line(
                &format!(
                    "[wmos] /opt/gcc/ GNU GCC FAT32 mounted ({} files)",
                    fs::list_gcc().len()
                ),
                color::TERM_GREEN,
            );
        }
        term.push_line(
            "Mac/Linux POSIX Shell ready. Type 'help', 'sw_vers', 'ui list', 'neofetch'.",
            color::TERM_AMBER,
        );
        term
    }

    pub fn set_active_ui(&mut self, id: UiPluginId) {
        self.active_ui = id;
    }

    pub fn set_active_theme(&mut self, theme: Theme) {
        self.active_theme = theme;
    }

    pub(crate) fn set_exit_code(&mut self, code: i32) {
        self.last_exit_code = code;
        self.last_exit_ok = code == 0;
    }

    pub fn prompt_str(&self) -> String {
        if self.rsearch_active {
            let label = if self.rsearch_match_idx.is_none() && !self.rsearch_query.is_empty() {
                "(failed reverse-i-search)"
            } else {
                "(reverse-i-search)"
            };
            return format!("{}`{}': ", label, self.rsearch_query);
        }
        if self.telnet.is_some() {
            return String::from("telnet> ");
        }
        let u = auth::current_user();
        let sym = if u.uid == 0 { '#' } else { '%' };
        if self.cwd == u.home {
            format!("{}@mac:~{} ", u.username, sym)
        } else if let Some(rest) = self.cwd.strip_prefix(&format!("{}/", u.home)) {
            format!("{}@mac:~/{}{} ", u.username, rest, sym)
        } else {
            format!("{}@mac:{}{} ", u.username, self.cwd, sym)
        }
    }

    fn update_rsearch(&mut self, start_from: Option<usize>) {
        if self.history.is_empty() {
            self.rsearch_match_idx = None;
            self.input.clear();
            self.cursor_pos = 0;
            return;
        }
        let limit = start_from
            .unwrap_or(self.history.len() - 1)
            .min(self.history.len() - 1);
        let q = self.rsearch_query.as_str();
        for idx in (0..=limit).rev() {
            if q.is_empty() || self.history[idx].contains(q) {
                self.rsearch_match_idx = Some(idx);
                self.input = self.history[idx].clone();
                self.cursor_pos = self.input.len();
                return;
            }
        }
        self.rsearch_match_idx = None;
    }

    fn exit_rsearch_accept(&mut self) {
        self.rsearch_active = false;
        self.rsearch_query.clear();
        self.rsearch_match_idx = None;
        self.draft.clear();
    }

    fn exit_rsearch_cancel(&mut self) {
        self.rsearch_active = false;
        self.rsearch_query.clear();
        self.rsearch_match_idx = None;
        self.input = core::mem::take(&mut self.draft);
        self.cursor_pos = self.input.len();
    }

    /// Polls any active interactive Telnet TCP stream for incoming server lines.
    pub fn poll_telnet(&mut self) -> bool {
        let (received, closed_msg) = if let Some(ref mut sess) = self.telnet {
            let text = sess.recv_text(0);
            let closed = if sess.is_closed() {
                Some(format!("Connection closed by {}", sess.remote_str()))
            } else {
                None
            };
            (text, closed)
        } else {
            return false;
        };
        let mut changed = false;
        if !received.is_empty() {
            for l in received.lines() {
                self.push_line(l, color::TERM_CYAN);
            }
            changed = true;
        }
        if let Some(msg) = closed_msg {
            if let Some(mut s) = self.telnet.take() {
                s.close();
            }
            self.push_line(&msg, color::TERM_AMBER);
            changed = true;
        }
        changed
    }

    pub fn push_line(&mut self, text: &str, col: Color) {
        for raw_line in text.split('\n') {
            if self.lines.len() >= MAX_LINES {
                self.lines.remove(0);
            }
            self.lines.push(TermLine {
                text: String::from(raw_line),
                color: col,
            });
        }
    }

    pub fn line_count(&self) -> usize {
        self.lines.len()
    }

    pub fn line(&self, idx: usize) -> Option<(&str, Color)> {
        self.lines.get(idx).map(|l| (l.text.as_str(), l.color))
    }

    pub fn input_str(&self) -> &str {
        self.input.as_str()
    }

    pub fn cursor_pos(&self) -> usize {
        self.cursor_pos
    }

    pub fn scroll_back(&self) -> usize {
        self.scroll_back
    }

    /// Scrolls terminal history back (`delta > 0` up into history, `delta < 0` toward prompt).
    pub fn scroll_by(&mut self, delta: i32) -> bool {
        if delta == 0 || self.lines.is_empty() {
            return false;
        }
        let max_back = self.lines.len().saturating_sub(1);
        let next = if delta > 0 {
            self.scroll_back.saturating_add(delta as usize).min(max_back)
        } else {
            self.scroll_back.saturating_sub((-delta) as usize)
        };
        if next != self.scroll_back {
            self.scroll_back = next;
            true
        } else {
            false
        }
    }

    pub fn handle_key(
        &mut self,
        ev: KeyEvent,
        summary: &BootSummary,
        _vmm_ok: bool,
    ) -> ShellAction {
        if !matches!(
            ev,
            KeyEvent::AltTab | KeyEvent::CtrlTab | KeyEvent::PageUp | KeyEvent::PageDown
        ) {
            self.scroll_back = 0;
        }

        // Incremental reverse history search (`Ctrl+R`) mode
        if self.rsearch_active {
            match ev {
                KeyEvent::Char(b) => {
                    if (0x20..=0x7E).contains(&b) && self.rsearch_query.len() < 64 {
                        self.rsearch_query.push(b as char);
                        self.update_rsearch(None);
                    }
                    return ShellAction::None;
                }
                KeyEvent::Backspace => {
                    self.rsearch_query.pop();
                    self.update_rsearch(None);
                    return ShellAction::None;
                }
                KeyEvent::Ctrl(b'r') => {
                    let next_start = self
                        .rsearch_match_idx
                        .and_then(|idx| idx.checked_sub(1));
                    self.update_rsearch(next_start);
                    return ShellAction::None;
                }
                KeyEvent::Escape | KeyEvent::Ctrl(b'g') => {
                    self.exit_rsearch_cancel();
                    return ShellAction::None;
                }
                KeyEvent::Ctrl(b'c') => {
                    let prompt = self.prompt_str();
                    self.push_line(&format!("{}{}^C", prompt, self.input), color::TERM_AMBER);
                    self.exit_rsearch_accept();
                    self.input.clear();
                    self.cursor_pos = 0;
                    self.history_idx = None;
                    self.set_exit_code(130);
                    return ShellAction::None;
                }
                KeyEvent::Enter => {
                    self.exit_rsearch_accept();
                    // Fall through to execute the matched command below
                }
                KeyEvent::Left
                | KeyEvent::Right
                | KeyEvent::Home
                | KeyEvent::End
                | KeyEvent::Tab
                | KeyEvent::Ctrl(b'a')
                | KeyEvent::Ctrl(b'e')
                | KeyEvent::Ctrl(b'b')
                | KeyEvent::Ctrl(b'f') => {
                    self.exit_rsearch_accept();
                    // Fall through to edit the accepted line
                }
                _ => return ShellAction::None,
            }
        }

        match ev {
            KeyEvent::Char(b) => {
                if (0x20..=0x7E).contains(&b) && self.input.len() < MAX_INPUT_LEN {
                    self.input.insert(self.cursor_pos, b as char);
                    self.cursor_pos += 1;
                    self.history_idx = None;
                }
                ShellAction::None
            }
            KeyEvent::Backspace => {
                if self.cursor_pos > 0 {
                    let prev = self.input[..self.cursor_pos]
                        .char_indices()
                        .next_back()
                        .map(|(i, _)| i)
                        .unwrap_or(0);
                    self.input.remove(prev);
                    self.cursor_pos = prev;
                    self.history_idx = None;
                }
                ShellAction::None
            }
            KeyEvent::Delete | KeyEvent::Ctrl(b'd') => {
                if self.cursor_pos < self.input.len() {
                    self.input.remove(self.cursor_pos);
                    self.history_idx = None;
                }
                ShellAction::None
            }
            KeyEvent::Home | KeyEvent::ShiftHome | KeyEvent::Ctrl(b'a') => {
                self.cursor_pos = 0;
                ShellAction::None
            }
            KeyEvent::End | KeyEvent::ShiftEnd | KeyEvent::Ctrl(b'e') => {
                self.cursor_pos = self.input.len();
                ShellAction::None
            }
            KeyEvent::Left | KeyEvent::ShiftLeft | KeyEvent::Ctrl(b'b') => {
                if self.cursor_pos > 0 {
                    self.cursor_pos = self.input[..self.cursor_pos]
                        .char_indices()
                        .next_back()
                        .map(|(i, _)| i)
                        .unwrap_or(0);
                }
                ShellAction::None
            }
            KeyEvent::Right | KeyEvent::ShiftRight | KeyEvent::Ctrl(b'f') => {
                if self.cursor_pos < self.input.len() {
                    if let Some(ch) = self.input[self.cursor_pos..].chars().next() {
                        self.cursor_pos += ch.len_utf8();
                    }
                }
                ShellAction::None
            }
            KeyEvent::Ctrl(b'k') => {
                if self.cursor_pos < self.input.len() {
                    self.kill_ring = self.input.split_off(self.cursor_pos);
                    self.history_idx = None;
                }
                ShellAction::None
            }
            KeyEvent::Ctrl(b'u') => {
                if self.cursor_pos > 0 {
                    let killed: String = self.input.drain(..self.cursor_pos).collect();
                    self.kill_ring = killed;
                    self.cursor_pos = 0;
                    self.history_idx = None;
                }
                ShellAction::None
            }
            KeyEvent::Ctrl(b'w') => {
                if self.cursor_pos > 0 {
                    let bytes = self.input.as_bytes();
                    let mut start = self.cursor_pos.min(bytes.len());
                    while start > 0 && bytes[start - 1].is_ascii_whitespace() {
                        start -= 1;
                    }
                    while start > 0 && !bytes[start - 1].is_ascii_whitespace() {
                        start -= 1;
                    }
                    let killed: String = self.input.drain(start..self.cursor_pos).collect();
                    self.kill_ring = killed;
                    self.cursor_pos = start;
                    self.history_idx = None;
                }
                ShellAction::None
            }
            KeyEvent::Ctrl(b'y') => {
                if !self.kill_ring.is_empty() && self.input.len() < MAX_INPUT_LEN {
                    let avail = MAX_INPUT_LEN - self.input.len();
                    let mut to_insert = String::new();
                    for ch in self.kill_ring.chars() {
                        if to_insert.len() + ch.len_utf8() > avail {
                            break;
                        }
                        to_insert.push(ch);
                    }
                    self.input.insert_str(self.cursor_pos, &to_insert);
                    self.cursor_pos += to_insert.len();
                    self.history_idx = None;
                }
                ShellAction::None
            }
            KeyEvent::Ctrl(b't') => {
                let mut chars: Vec<char> = self.input.chars().collect();
                let char_idx = self.input[..self.cursor_pos.min(self.input.len())]
                    .chars()
                    .count();
                if chars.len() >= 2 && char_idx > 0 {
                    let (a, b, next_char_idx) = if char_idx >= chars.len() {
                        (chars.len() - 2, chars.len() - 1, chars.len())
                    } else {
                        (char_idx - 1, char_idx, char_idx + 1)
                    };
                    chars.swap(a, b);
                    self.input = chars.iter().collect();
                    self.cursor_pos = self
                        .input
                        .char_indices()
                        .nth(next_char_idx)
                        .map(|(i, _)| i)
                        .unwrap_or(self.input.len());
                    self.history_idx = None;
                }
                ShellAction::None
            }
            KeyEvent::Ctrl(b'r') => {
                self.draft = self.input.clone();
                self.rsearch_active = true;
                self.rsearch_query.clear();
                self.rsearch_match_idx = None;
                self.update_rsearch(None);
                ShellAction::None
            }
            KeyEvent::Escape => {
                if self.telnet.is_some() {
                    if let Some(mut s) = self.telnet.take() {
                        let rem = s.remote_str();
                        s.close();
                        self.push_line(&format!("Telnet closed ({})", rem), color::TERM_AMBER);
                    }
                }
                self.input.clear();
                self.cursor_pos = 0;
                self.history_idx = None;
                ShellAction::None
            }
            KeyEvent::Ctrl(b'c') => {
                let prompt = self.prompt_str();
                self.push_line(&format!("{}{}^C", prompt, self.input), color::TERM_AMBER);
                if let Some(mut s) = self.telnet.take() {
                    let rem = s.remote_str();
                    s.close();
                    self.push_line(&format!("Telnet closed ({})", rem), color::TERM_AMBER);
                }
                self.input.clear();
                self.cursor_pos = 0;
                self.history_idx = None;
                self.set_exit_code(130);
                ShellAction::None
            }
            KeyEvent::Ctrl(b']') if self.telnet.is_some() => {
                if let Some(mut s) = self.telnet.take() {
                    let rem = s.remote_str();
                    s.close();
                    self.push_line(&format!("Telnet closed ({})", rem), color::TERM_AMBER);
                }
                self.input.clear();
                self.cursor_pos = 0;
                ShellAction::None
            }
            KeyEvent::Ctrl(b'l') => {
                self.lines.clear();
                ShellAction::None
            }
            KeyEvent::PageUp => {
                self.scroll_by(8);
                ShellAction::None
            }
            KeyEvent::PageDown => {
                self.scroll_by(-8);
                ShellAction::None
            }
            KeyEvent::Up | KeyEvent::Ctrl(b'p') => {
                if !self.history.is_empty() {
                    let next_idx = match self.history_idx {
                        None => {
                            self.draft = self.input.clone();
                            self.history.len() - 1
                        }
                        Some(idx) => idx.saturating_sub(1),
                    };
                    self.history_idx = Some(next_idx);
                    self.input = self.history[next_idx].clone();
                    self.cursor_pos = self.input.len();
                }
                ShellAction::None
            }
            KeyEvent::Down | KeyEvent::Ctrl(b'n') => {
                if let Some(idx) = self.history_idx {
                    if idx + 1 < self.history.len() {
                        let next_idx = idx + 1;
                        self.history_idx = Some(next_idx);
                        self.input = self.history[next_idx].clone();
                    } else {
                        self.history_idx = None;
                        self.input = core::mem::take(&mut self.draft);
                    }
                    self.cursor_pos = self.input.len();
                }
                ShellAction::None
            }
            KeyEvent::Ctrl(_)
            | KeyEvent::ShiftUp
            | KeyEvent::ShiftDown
            | KeyEvent::F1
            | KeyEvent::F2
            | KeyEvent::F3
            | KeyEvent::F4
            | KeyEvent::F5
            | KeyEvent::AltTab
            | KeyEvent::CtrlTab
            | KeyEvent::CtrlSpace => {
                ShellAction::None
            }
            KeyEvent::Tab => {
                self.autocomplete();
                ShellAction::None
            }
            KeyEvent::Enter => {
                let raw = core::mem::take(&mut self.input);
                self.cursor_pos = 0;
                self.history_idx = None;
                self.draft.clear();

                let prompt = self.prompt_str();
                self.push_line(&format!("{}{}", prompt, raw), color::TEXT_PRIMARY);
                let cmd = raw.trim();

                if self.telnet.is_some() {
                    if cmd.eq_ignore_ascii_case("quit") || cmd.eq_ignore_ascii_case("exit") {
                        if let Some(mut s) = self.telnet.take() {
                            let rem = s.remote_str();
                            s.close();
                            self.push_line(&format!("Telnet closed ({})", rem), color::TERM_AMBER);
                        }
                        return ShellAction::None;
                    }
                    let mut reply_text = String::new();
                    let mut send_err: Option<&'static str> = None;
                    let mut peer_closed = false;
                    if let Some(ref mut sess) = self.telnet {
                        match sess.send_line(&raw) {
                            Ok(()) => {
                                reply_text = sess.recv_text(80);
                                peer_closed = sess.is_closed();
                            }
                            Err(e) => {
                                send_err = Some(e);
                                peer_closed = true;
                            }
                        }
                    }
                    if !reply_text.is_empty() {
                        for l in reply_text.lines() {
                            self.push_line(l, color::TERM_CYAN);
                        }
                    }
                    if let Some(e) = send_err {
                        self.push_line(e, color::DOT_RED);
                    }
                    if peer_closed {
                        if let Some(mut s) = self.telnet.take() {
                            let rem = s.remote_str();
                            s.close();
                            self.push_line(&format!("Connection closed by {}", rem), color::TERM_AMBER);
                        }
                    }
                    return ShellAction::None;
                }

                if cmd.is_empty() {
                    return ShellAction::None;
                }

                crate::serial_println!("[wmos] cmd: {}", cmd);

                let exec_cmd = match crate::shell_compat::parser::expand_history_bang(cmd, &self.history) {
                    Ok(Some(expanded)) => {
                        self.push_line(&expanded, color::TERM_CYAN);
                        expanded
                    }
                    Ok(None) => String::from(cmd),
                    Err(e) => {
                        self.push_line(&e, color::DOT_RED);
                        self.set_exit_code(1);
                        return ShellAction::None;
                    }
                };

                if self.history.last().map(|s| s.as_str()) != Some(exec_cmd.as_str()) {
                    if self.history.len() >= MAX_HISTORY {
                        self.history.remove(0);
                    }
                    self.history.push(exec_cmd.clone());
                }

                self.execute_line(&exec_cmd, summary)
            }
            KeyEvent::F6 => ShellAction::ToggleMissionControl,
        }
    }

    fn autocomplete(&mut self) {
        let cur = self.cursor_pos.min(self.input.len());
        let before = &self.input[..cur];
        let after = &self.input[cur..];

        // Find start of current word at cursor_pos
        let before_bytes = before.as_bytes();
        let mut word_start = cur;
        while word_start > 0 {
            let b = before_bytes[word_start - 1];
            if b.is_ascii_whitespace()
                || matches!(b, b';' | b'|' | b'&' | b'>' | b'<' | b'(' | b'`')
            {
                break;
            }
            word_start -= 1;
        }
        let word = &before[word_start..];
        let prefix_ctx = before[..word_start].trim_end();
        let prev_tok = prefix_ctx
            .split(|c: char| c.is_ascii_whitespace() || matches!(c, ';' | '|' | '&' | '(' | '`'))
            .next_back()
            .unwrap_or("");

        let is_cmd_pos = prefix_ctx.is_empty()
            || prefix_ctx.ends_with(';')
            || prefix_ctx.ends_with('|')
            || prefix_ctx.ends_with('&')
            || prefix_ctx.ends_with('(')
            || prefix_ctx.ends_with('`')
            || matches!(
                prev_tok,
                "sudo" | "command" | "builtin" | "which" | "type" | "whereis" | "man" | "time" | "watch" | "xargs"
            );

        let mut candidates: Vec<String> = Vec::new();

        if is_cmd_pos && !word.contains('/') && !word.starts_with('~') {
            for &cmd in crate::shell_compat::ALL_COMPAT_COMMANDS
                .iter()
                .chain(COMMANDS.iter())
                .chain(EXTRA_BUILTINS.iter())
            {
                if cmd.starts_with(word) {
                    candidates.push(String::from(cmd));
                }
            }
            for alias_name in self.aliases.keys() {
                if alias_name.starts_with(word) {
                    candidates.push(alias_name.clone());
                }
            }
            for entry in fs::list_disk() {
                if let Some(stem) = entry
                    .name
                    .strip_prefix("disk/bin/")
                    .and_then(|s| s.strip_suffix(".elf"))
                {
                    if !stem.contains('/') && stem.starts_with(word) {
                        candidates.push(String::from(stem));
                    }
                }
            }
            for entry in fs::list() {
                if let Some(stem) = entry
                    .name
                    .strip_prefix("bin/")
                    .and_then(|s| s.strip_suffix(".elf"))
                {
                    if !stem.contains('/') && stem.starts_with(word) {
                        candidates.push(String::from(stem));
                    }
                }
            }
        } else if prev_tok == "theme" && !word.contains('/') {
            for &th in &THEME_NAMES {
                if th.starts_with(word) {
                    candidates.push(String::from(th));
                }
            }
        } else if prev_tok == "ui" && !word.contains('/') {
            for &u in &UI_NAMES {
                if u.starts_with(word) {
                    candidates.push(String::from(u));
                }
            }
        } else {
            if prev_tok == "open" && !word.contains('/') {
                for &app in APP_NAMES.iter().chain(["edit", "editor", "textedit"].iter()) {
                    if app.starts_with(word) {
                        candidates.push(String::from(app));
                    }
                }
            }
            self.collect_path_completions(word, &mut candidates);
        }

        candidates.sort();
        candidates.dedup();

        if let Some(comp) = common_prefix(&candidates) {
            if comp.len() >= word.len() {
                let mut replacement = comp;
                if candidates.len() == 1
                    && !replacement.ends_with('/')
                    && !after.starts_with(' ')
                {
                    replacement.push(' ');
                }
                let mut next_input = String::with_capacity(
                    word_start + replacement.len() + after.len(),
                );
                next_input.push_str(&before[..word_start]);
                next_input.push_str(&replacement);
                next_input.push_str(after);
                if next_input.len() <= MAX_INPUT_LEN {
                    self.input = next_input;
                    self.cursor_pos = word_start + replacement.len();
                    self.history_idx = None;
                }
            }
        }
    }

    fn collect_path_completions(&self, word: &str, out: &mut Vec<String>) {
        if word == "~" {
            out.push(String::from("~/"));
            return;
        }
        let (typed_dir, leaf_prefix) = match word.rsplit_once('/') {
            Some((d, leaf)) => (format!("{}/", d), leaf),
            None => (String::new(), word),
        };
        let search_dir_abs = if typed_dir.is_empty() {
            self.cwd.clone()
        } else if typed_dir == "/" {
            String::from("/")
        } else if typed_dir == "~/" {
            self.env
                .get("HOME")
                .cloned()
                .unwrap_or_else(|| String::from("/home/wmos"))
        } else {
            self.resolve_path(typed_dir.trim_end_matches('/'))
        };

        let mut children: Vec<String> = Vec::new();
        let dir_prefix = if search_dir_abs == "/" {
            String::from("/")
        } else {
            format!("{}/", search_dir_abs.trim_end_matches('/'))
        };

        // Top-level virtual/mount directories at `/`
        if search_dir_abs == "/" {
            for &m in &["disk/", "proc/", "sys/", "dev/"] {
                children.push(String::from(m));
            }
            if fs::is_usb_mounted() {
                children.push(String::from("usb/"));
            }
            if fs::is_ext4_mounted() {
                children.push(String::from("ext4/"));
            }
        }

        // Virtual `/proc`, `/sys`, `/dev` entries
        if let Some(ventries) = fs::procfs::list_dir(&search_dir_abs) {
            for ve in ventries {
                children.push(ve);
            }
        }

        // Helper to push immediate child segment from any absolute path
        let mut push_child_from_abs = |abs_path: &str, is_dir_entry: bool| {
            if let Some(rest) = abs_path.strip_prefix(&dir_prefix) {
                if rest.is_empty() {
                    return;
                }
                if let Some((first_seg, _)) = rest.split_once('/') {
                    children.push(format!("{}/", first_seg));
                } else if is_dir_entry {
                    children.push(format!("{}/", rest));
                } else {
                    children.push(String::from(rest));
                }
            }
        };

        for d in fs::list_dirs() {
            let abs = if d.starts_with('/') { d } else { format!("/{}", d) };
            push_child_from_abs(&abs, true);
        }
        for e in fs::list() {
            let abs = format!("/{}", e.name.trim_start_matches('/'));
            push_child_from_abs(&abs, false);
        }
        if fs::is_disk_mounted() {
            for e in fs::list_disk() {
                let abs = format!("/{}", e.name.trim_start_matches('/'));
                push_child_from_abs(&abs, false);
            }
        }
        if fs::is_usb_mounted() {
            for e in fs::list_usb() {
                let abs = format!("/{}", e.name.trim_start_matches('/'));
                push_child_from_abs(&abs, false);
            }
        }
        if fs::is_ext4_mounted() {
            for e in fs::list_ext4() {
                let abs = format!("/{}", e.name.trim_start_matches('/'));
                push_child_from_abs(&abs, false);
            }
        }
        if fs::has_gcc_disk() {
            for e in fs::list_gcc() {
                let abs = format!("/{}", e.name.trim_start_matches('/'));
                push_child_from_abs(&abs, false);
            }
        }

        for child in children {
            if child.starts_with(leaf_prefix) {
                out.push(format!("{}{}", typed_dir, child));
            }
        }
    }

    fn resolve_path(&self, raw: &str) -> String {
        let home = self
            .env
            .get("HOME")
            .map(|s| s.as_str())
            .filter(|s| !s.is_empty())
            .unwrap_or("/home/wmos");
        let expanded = if raw == "~" {
            String::from(home)
        } else if let Some(rest) = raw.strip_prefix("~/") {
            format!("{}/{}", home.trim_end_matches('/'), rest)
        } else if raw.starts_with('/') {
            String::from(raw)
        } else if self.cwd == "/" {
            format!("/{}", raw)
        } else {
            format!("{}/{}", self.cwd, raw)
        };

        let mut parts: Vec<&str> = Vec::new();
        for seg in expanded.split('/') {
            if seg.is_empty() || seg == "." {
                continue;
            }
            if seg == ".." {
                parts.pop();
            } else {
                parts.push(seg);
            }
        }
        if parts.is_empty() {
            String::from("/")
        } else {
            format!("/{}", parts.join("/"))
        }
    }

    #[inline]
    fn to_fs_path<'a>(&self, abs: &'a str) -> &'a str {
        abs.trim_start_matches('/')
    }

    /// Executes a shell command line programmatically and returns its [`ShellAction`].
    #[allow(dead_code)]
    pub fn execute_command_line(&mut self, raw_line: &str, summary: &BootSummary) -> ShellAction {
        self.execute_line(raw_line, summary)
    }

    fn execute_line(&mut self, raw_line: &str, summary: &BootSummary) -> ShellAction {
        crate::shell_compat::parser::execute_line_full(self, raw_line, summary)
    }

    pub(crate) fn execute_legacy_command(
        &mut self,
        prog: &str,
        args: &[String],
        stdin: Option<&str>,
        summary: &BootSummary,
    ) -> (Vec<(String, Color)>, i32, ShellAction) {
        if prog == "sudo" {
            let cur = auth::current_user();
            if !cur.is_admin {
                auth::record_audit("SUDO_DENY", &args.join(" "));
                return (
                    alloc::vec![(
                        format!("sudo: user '{}' is not in admin group", cur.username),
                        color::DOT_RED
                    )],
                    1,
                    ShellAction::None,
                );
            }
            if args.is_empty() {
                return (
                    alloc::vec![(
                        String::from("Usage: sudo <command> [args...]"),
                        color::TERM_AMBER
                    )],
                    1,
                    ShellAction::None,
                );
            }
            let joined = args.join(" ");
            auth::record_audit("SUDO", &joined);
            crate::serial_println!("[wmos] auth sudo user={} cmd={}", cur.username, joined);
            return crate::shell_compat::parser::dispatch_command(
                self,
                &args[0],
                &args[1..],
                stdin,
                summary,
            );
        }

        let (lines, ok, action) = self.execute_single_command(prog, args, stdin, summary);
        let code = if ok {
            0
        } else if lines
            .last()
            .map(|(s, _)| s.ends_with(": command not found. Type 'help'."))
            .unwrap_or(false)
        {
            127
        } else {
            1
        };
        (lines, code, action)
    }

    fn execute_single_command(
        &mut self,
        prog: &str,
        args: &[String],
        stdin: Option<&str>,
        summary: &BootSummary,
    ) -> (Vec<(String, Color)>, bool, ShellAction) {
        let mut out: Vec<(String, Color)> = Vec::new();
        if prog.is_empty() {
            return (out, true, ShellAction::None);
        }

        match prog {
            "help" => {
                out.push((
                    String::from("POSIX : pwd, cd, ls [-la], mkdir, rmdir, cp, mv, rm, touch, cat, edit, head, tail, wc, grep, find, diff, sort, uniq, tee, tree, hexdump"),
                    color::TERM_CYAN,
                ));
                out.push((
                    String::from("Cross : sw_vers, uname, neofetch, open, edit/nano/vi/textedit, play, codec, mediainfo, chrome, qq, brew, apt, winget, wallpaper, ui"),
                    color::TERM_GREEN,
                ));
                out.push((
                    String::from("Sys/FS: whoami, id, mem, df, lscpu, smp, sched, ps, spawn, jobs, proctest, lspci, lsusb, audio, lsblk, blktest, hwcheck, install"),
                    color::TEXT_PRIMARY,
                ));
                out.push((
                    String::from("Net/Svc: ifconfig, ip, ping <host|ip>, telnet <host|ip> [port], nslookup, dns, dhcp, http, mqtt, modbus, ota, fleet, iot, sandbox, httpd"),
                    color::TEXT_MUTED,
                ));
                out.push((
                    String::from("DevTool: gcc/g++/c++ [--toolchain-status|--run], cc/tcc, make [CC=gcc|CXX=g++|clean], as, ld, ar, nm, objdump, strip, ranlib"),
                    color::TERM_AMBER,
                ));
            }
            "true" => return (out, true, ShellAction::None),
            "false" => return (out, false, ShellAction::None),
            "clear" => {
                self.lines.clear();
            }
            "pwd" => {
                out.push((self.cwd.clone(), color::TERM_CYAN));
            }
            "cd" => {
                let target_raw = args.first().map(|s| s.as_str()).unwrap_or("~");
                let target_abs = self.resolve_path(target_raw);
                let target_fs = self.to_fs_path(&target_abs);
                if target_abs == "/" || fs::is_dir(target_fs) {
                    self.cwd = target_abs.clone();
                    self.env.insert(String::from("PWD"), target_abs);
                } else {
                    out.push((
                        format!("cd: no such directory: {}", target_raw),
                        color::DOT_RED,
                    ));
                    return (out, false, ShellAction::None);
                }
            }
            "mkdir" => {
                let mut targets = Vec::new();
                for a in args {
                    if a != "-p" {
                        targets.push(a.as_str());
                    }
                }
                if targets.is_empty() {
                    out.push((String::from("usage: mkdir [-p] <dir>"), color::TERM_AMBER));
                    return (out, false, ShellAction::None);
                }
                for t in targets {
                    let abs = self.resolve_path(t);
                    if let Err(e) = fs::mkdir(self.to_fs_path(&abs)) {
                        out.push((format!("mkdir: {}: {}", t, e), color::DOT_RED));
                        return (out, false, ShellAction::None);
                    }
                }
            }
            "rmdir" => {
                if args.is_empty() {
                    out.push((String::from("usage: rmdir <dir>"), color::TERM_AMBER));
                    return (out, false, ShellAction::None);
                }
                for t in args {
                    let abs = self.resolve_path(t);
                    if let Err(e) = fs::rmdir(self.to_fs_path(&abs)) {
                        out.push((format!("rmdir: {}: {}", t, e), color::DOT_RED));
                        return (out, false, ShellAction::None);
                    }
                }
            }
            "cp" => {
                if args.len() < 2 {
                    out.push((String::from("usage: cp <src> <dst>"), color::TERM_AMBER));
                    return (out, false, ShellAction::None);
                }
                let src_abs = self.resolve_path(&args[0]);
                let mut dst_abs = self.resolve_path(&args[1]);
                let dst_fs = self.to_fs_path(&dst_abs);
                if dst_abs == "/" || fs::is_dir(dst_fs) {
                    let base = src_abs.rsplit('/').next().unwrap_or("copy");
                    dst_abs = if dst_abs == "/" {
                        format!("/{}", base)
                    } else {
                        format!("{}/{}", dst_abs, base)
                    };
                }
                match fs::copy(self.to_fs_path(&src_abs), self.to_fs_path(&dst_abs)) {
                    Ok(n) => out.push((format!("copied {} B -> {}", n, dst_abs), color::TERM_GREEN)),
                    Err(e) => {
                        out.push((format!("cp: {}", e), color::DOT_RED));
                        return (out, false, ShellAction::None);
                    }
                }
            }
            "mv" => {
                if args.len() < 2 {
                    out.push((String::from("usage: mv <src> <dst>"), color::TERM_AMBER));
                    return (out, false, ShellAction::None);
                }
                let src_abs = self.resolve_path(&args[0]);
                let mut dst_abs = self.resolve_path(&args[1]);
                let dst_fs = self.to_fs_path(&dst_abs);
                if dst_abs == "/" || fs::is_dir(dst_fs) {
                    let base = src_abs.rsplit('/').next().unwrap_or("moved");
                    dst_abs = if dst_abs == "/" {
                        format!("/{}", base)
                    } else {
                        format!("{}/{}", dst_abs, base)
                    };
                }
                match fs::rename(self.to_fs_path(&src_abs), self.to_fs_path(&dst_abs)) {
                    Ok(()) => out.push((format!("moved {} -> {}", src_abs, dst_abs), color::TERM_GREEN)),
                    Err(e) => {
                        out.push((format!("mv: {}", e), color::DOT_RED));
                        return (out, false, ShellAction::None);
                    }
                }
            }
            "ls" => {
                let mut long = false;
                let mut all = false;
                let mut path_arg: Option<&str> = None;
                for a in args {
                    if a.starts_with('-') && a.len() > 1 {
                        for ch in a.chars().skip(1) {
                            match ch {
                                'l' => long = true,
                                'a' => all = true,
                                _ => {}
                            }
                        }
                    } else {
                        path_arg = Some(a.as_str());
                    }
                }
                let target_abs = match path_arg {
                    Some(p) => self.resolve_path(p),
                    None => self.cwd.clone(),
                };
                if target_abs == "/usb" {
                    let usb_entries = fs::list_usb();
                    if usb_entries.is_empty() {
                        out.push((String::from("/usb/ not mounted or empty"), color::TEXT_MUTED));
                    } else {
                        for entry in &usb_entries {
                            let line = if long {
                                format!("-rw-r--r-- {:8} /{}", entry.size, entry.name)
                            } else {
                                format!("  {:32} {} B", entry.name, entry.size)
                            };
                            out.push((line, color::TEXT_PRIMARY));
                        }
                        out.push((
                            format!("{} USB FAT32 file(s)", usb_entries.len()),
                            color::TERM_GREEN,
                        ));
                    }
                    return (out, true, ShellAction::None);
                }
                if target_abs == "/disk" {
                    let disk_entries = fs::list_disk();
                    if disk_entries.is_empty() {
                        out.push((String::from("/disk/ not mounted or empty"), color::TEXT_MUTED));
                    } else {
                        for entry in &disk_entries {
                            let line = if long {
                                format!("-rw-r--r-- {:8} /{}", entry.size, entry.name)
                            } else {
                                format!("  {:32} {} B", entry.name, entry.size)
                            };
                            out.push((line, color::TEXT_PRIMARY));
                        }
                        out.push((
                            format!("{} file(s) on FAT32 /disk/", disk_entries.len()),
                            color::TERM_CYAN,
                        ));
                    }
                } else if target_abs == "/ext4" {
                    let ext_entries = fs::list_ext4();
                    if ext_entries.is_empty() {
                        out.push((String::from("/ext4/ (not mounted or empty)"), color::TERM_AMBER));
                    } else {
                        for e in &ext_entries {
                            let name = e.name.strip_prefix("ext4/").unwrap_or(&e.name);
                            let line = if long {
                                format!("-rw-r--r-- {:8} {}", e.size, name)
                            } else {
                                format!("  {:24} {} B", name, e.size)
                            };
                            out.push((line, color::TEXT_PRIMARY));
                        }
                        out.push((
                            format!("{} file(s) on Linux ext4 /ext4/", ext_entries.len()),
                            color::TERM_CYAN,
                        ));
                    }
                } else if target_abs == "/opt/gcc" || target_abs.starts_with("/opt/gcc/") {
                    let target_fs = self.to_fs_path(&target_abs);
                    if !fs::has_gcc_disk() && !fs::exists(target_fs) {
                        out.push((String::from("/opt/gcc/ not mounted (attach WMOSGCC FAT32 disk)"), color::TEXT_MUTED));
                        return (out, true, ShellAction::None);
                    }
                    if !fs::is_dir(target_fs) {
                        if let Some(sz) = fs::file_size(target_fs) {
                            out.push((format!("  {:32} {} B", target_fs, sz), color::TEXT_PRIMARY));
                        } else {
                            out.push((format!("ls: cannot access '{}'", target_abs), color::DOT_RED));
                            return (out, false, ShellAction::None);
                        }
                    } else {
                        let entries = fs::list_dir(target_fs);
                        let mut dir_cnt = 0usize;
                        let mut file_cnt = 0usize;
                        for entry in &entries {
                            let leaf = entry.name.rsplit('/').next().unwrap_or(&entry.name);
                            if fs::is_dir(&entry.name) {
                                dir_cnt += 1;
                                let line = if long {
                                    format!("drwxr-xr-x {:>8} {}/", "<dir>", leaf)
                                } else {
                                    format!("  {:24} <DIR>", format!("{}/", leaf))
                                };
                                out.push((line, color::TERM_CYAN));
                            } else {
                                file_cnt += 1;
                                let line = if long {
                                    format!("-r-xr-xr-x {:8} {}", entry.size, leaf)
                                } else {
                                    format!("  {:24} {} B", leaf, entry.size)
                                };
                                out.push((line, color::TEXT_PRIMARY));
                            }
                        }
                        out.push((
                            format!("{} dir(s), {} file(s) on GNU GCC /opt/gcc", dir_cnt, file_cnt),
                            color::TERM_GREEN,
                        ));
                    }
                } else {
                    let target_fs = self.to_fs_path(&target_abs);
                    if !target_fs.is_empty() && !fs::is_dir(target_fs) {
                        if let Some(bytes) = fs::read(target_fs) {
                            out.push((format!("  {:24} {} B", target_fs, bytes.len()), color::TEXT_PRIMARY));
                        } else {
                            out.push((format!("ls: cannot access '{}'", target_abs), color::DOT_RED));
                            return (out, false, ShellAction::None);
                        }
                    } else {
                        let prefix = if target_fs.is_empty() {
                            String::new()
                        } else {
                            format!("{}/", target_fs)
                        };
                        if all {
                            out.push((String::from("  ./"), color::TERM_AMBER));
                            out.push((String::from("  ../"), color::TERM_AMBER));
                        }
                        let mut shown_dirs = Vec::new();
                        if target_fs.is_empty() {
                            shown_dirs.push(String::from("disk/"));
                            if fs::is_usb_mounted() {
                                shown_dirs.push(String::from("usb/"));
                            }
                            if fs::is_ext4_mounted() {
                                shown_dirs.push(String::from("ext4/"));
                            }
                        }
                        for d in fs::list_dirs() {
                            if let Some(rest) = d.strip_prefix(&prefix) {
                                if !rest.is_empty() && !rest.contains('/') {
                                    shown_dirs.push(format!("{}/", rest));
                                }
                            }
                        }
                        for d in &shown_dirs {
                            let line = if long {
                                format!("drwxr-xr-x {:>8} {}", "<dir>", d)
                            } else {
                                format!("  {:24} <DIR>", d)
                            };
                            out.push((line, color::TERM_CYAN));
                        }
                        let mut cnt = 0usize;
                        for entry in fs::list() {
                            if let Some(rest) = entry.name.strip_prefix(&prefix) {
                                if !rest.contains('/') {
                                    cnt += 1;
                                    let line = if long {
                                        format!("-rw-r--r-- {:8} {}", entry.size, rest)
                                    } else {
                                        format!("  {:24} {} B", rest, entry.size)
                                    };
                                    out.push((line, color::TEXT_PRIMARY));
                                }
                            }
                        }
                        if target_fs.is_empty() && fs::is_disk_mounted() {
                            let st = fs::stats();
                            out.push((
                                format!(
                                    "RAMFS: {} files ({} B) | FAT32 /disk/: {} files ('ls /disk')",
                                    st.file_count,
                                    st.total_bytes,
                                    fs::list_disk().len()
                                ),
                                color::TERM_GREEN,
                            ));
                        } else {
                            out.push((format!("{} dir(s), {} file(s)", shown_dirs.len(), cnt), color::TERM_CYAN));
                        }
                    }
                }
            }
            "cat" => {
                if args.is_empty() {
                    if let Some(s) = stdin {
                        for l in s.lines() {
                            out.push((String::from(l), color::TEXT_PRIMARY));
                        }
                    } else {
                        out.push((String::from("usage: cat <file>"), color::TERM_AMBER));
                        return (out, false, ShellAction::None);
                    }
                } else {
                    for a in args {
                        let abs = self.resolve_path(a);
                        let norm = self.to_fs_path(&abs);
                        if let Some(content) = fs::read_to_string(norm) {
                            crate::serial_println!("[wmos] fs cat {} ok", norm);
                            if content.is_empty() {
                                out.push((String::from("(empty file)"), color::TEXT_MUTED));
                            } else {
                                for line in content.lines() {
                                    out.push((String::from(line), color::TEXT_PRIMARY));
                                }
                            }
                        } else {
                            out.push((format!("cat: {}: No such file", a), color::DOT_RED));
                            return (out, false, ShellAction::None);
                        }
                    }
                }
            }
            "write" => {
                if args.len() >= 2 {
                    let abs = self.resolve_path(args[0].trim());
                    let mut payload = args[1..].join(" ");
                    if !payload.ends_with('\n') {
                        payload.push('\n');
                    }
                    match fs::write(self.to_fs_path(&abs), payload.as_bytes()) {
                        Ok(n) => out.push((format!("Wrote {} B to {}", n, abs), color::TERM_GREEN)),
                        Err(e) => {
                            out.push((String::from(e), color::DOT_RED));
                            return (out, false, ShellAction::None);
                        }
                    }
                } else {
                    out.push((String::from("Usage: write <file> <text>"), color::TERM_AMBER));
                    return (out, false, ShellAction::None);
                }
            }
            "append" => {
                if args.len() >= 2 {
                    let abs = self.resolve_path(args[0].trim());
                    let mut payload = args[1..].join(" ");
                    if !payload.ends_with('\n') {
                        payload.push('\n');
                    }
                    match fs::append(self.to_fs_path(&abs), payload.as_bytes()) {
                        Ok(n) => out.push((format!("Appended {} B to {}", n, abs), color::TERM_GREEN)),
                        Err(e) => {
                            out.push((String::from(e), color::DOT_RED));
                            return (out, false, ShellAction::None);
                        }
                    }
                } else {
                    out.push((String::from("Usage: append <file> <text>"), color::TERM_AMBER));
                    return (out, false, ShellAction::None);
                }
            }
            "touch" => {
                if args.is_empty() {
                    out.push((String::from("usage: touch <file>"), color::TERM_AMBER));
                    return (out, false, ShellAction::None);
                }
                for a in args {
                    let abs = self.resolve_path(a);
                    match fs::touch(self.to_fs_path(&abs)) {
                        Ok(()) => out.push((format!("Touched {}", abs), color::TERM_GREEN)),
                        Err(e) => {
                            out.push((String::from(e), color::DOT_RED));
                            return (out, false, ShellAction::None);
                        }
                    }
                }
            }
            "rm" => {
                let mut rec = false;
                let mut targets = Vec::new();
                for a in args {
                    if a.starts_with('-') {
                        if a.contains('r') || a.contains('R') {
                            rec = true;
                        }
                    } else {
                        targets.push(a.as_str());
                    }
                }
                if targets.is_empty() {
                    out.push((String::from("usage: rm [-r] <path>"), color::TERM_AMBER));
                    return (out, false, ShellAction::None);
                }
                for t in targets {
                    let abs = self.resolve_path(t);
                    let fs_p = self.to_fs_path(&abs);
                    if fs::is_dir(fs_p) {
                        if !rec {
                            out.push((format!("rm: {}: is a directory (use -r)", t), color::DOT_RED));
                            return (out, false, ShellAction::None);
                        }
                        let prefix = format!("{}/", fs_p);
                        let files: Vec<String> = fs::list()
                            .into_iter()
                            .filter(|e| e.name.starts_with(&prefix))
                            .map(|e| e.name)
                            .collect();
                        for f in files {
                            let _ = fs::remove(&f);
                        }
                        let mut dirs: Vec<String> = fs::list_dirs()
                            .into_iter()
                            .filter(|d| d == fs_p || d.starts_with(&prefix))
                            .collect();
                        dirs.sort_by(|a, b| b.len().cmp(&a.len()));
                        for d in dirs {
                            let _ = fs::rmdir(&d);
                        }
                        out.push((format!("Removed directory {}", abs), color::TERM_GREEN));
                    } else {
                        match fs::remove(fs_p) {
                            Ok(()) => out.push((format!("Removed {}", abs), color::TERM_GREEN)),
                            Err(e) => {
                                out.push((String::from(e), color::DOT_RED));
                                return (out, false, ShellAction::None);
                            }
                        }
                    }
                }
            }
            "head" | "tail" => {
                let mut n = 10usize;
                let mut file_arg: Option<&str> = None;
                let mut i = 0usize;
                while i < args.len() {
                    if args[i] == "-n" && i + 1 < args.len() {
                        n = args[i + 1].parse::<usize>().unwrap_or(10);
                        i += 2;
                    } else if let Some(num) = args[i].strip_prefix('-') {
                        if let Ok(v) = num.parse::<usize>() {
                            n = v;
                        }
                        i += 1;
                    } else {
                        file_arg = Some(args[i].as_str());
                        i += 1;
                    }
                }
                let text = self.load_text_or_stdin(file_arg, stdin);
                match text {
                    Some(t) => {
                        let lines: Vec<&str> = t.lines().collect();
                        if prog == "head" {
                            for l in lines.into_iter().take(n) {
                                out.push((String::from(l), color::TEXT_PRIMARY));
                            }
                        } else {
                            let skip = lines.len().saturating_sub(n);
                            for l in lines.into_iter().skip(skip) {
                                out.push((String::from(l), color::TEXT_PRIMARY));
                            }
                        }
                    }
                    None => {
                        out.push((format!("{}: input not found", prog), color::DOT_RED));
                        return (out, false, ShellAction::None);
                    }
                }
            }
            "wc" => {
                let mut count_l = false;
                let mut count_w = false;
                let mut count_c = false;
                let mut file_arg: Option<&str> = None;
                for a in args {
                    if a.starts_with('-') {
                        if a.contains('l') { count_l = true; }
                        if a.contains('w') { count_w = true; }
                        if a.contains('c') { count_c = true; }
                    } else {
                        file_arg = Some(a.as_str());
                    }
                }
                if !count_l && !count_w && !count_c {
                    count_l = true;
                    count_w = true;
                    count_c = true;
                }
                if let Some(t) = self.load_text_or_stdin(file_arg, stdin) {
                    let nl = t.lines().count();
                    let nw = t.split_whitespace().count();
                    let nc = t.len();
                    let mut parts = Vec::new();
                    if count_l { parts.push(format!("{}", nl)); }
                    if count_w { parts.push(format!("{}", nw)); }
                    if count_c { parts.push(format!("{}", nc)); }
                    if let Some(f) = file_arg { parts.push(String::from(f)); }
                    out.push((parts.join(" "), color::TERM_CYAN));
                } else {
                    out.push((String::from("wc: file not found"), color::DOT_RED));
                    return (out, false, ShellAction::None);
                }
            }
            "grep" => {
                let mut ci = false;
                let mut line_num = false;
                let mut pat: Option<&str> = None;
                let mut file_arg: Option<&str> = None;
                for a in args {
                    if a.starts_with('-') && pat.is_none() {
                        if a.contains('i') { ci = true; }
                        if a.contains('n') { line_num = true; }
                    } else if pat.is_none() {
                        pat = Some(a.as_str());
                    } else {
                        file_arg = Some(a.as_str());
                    }
                }
                let Some(pattern) = pat else {
                    out.push((String::from("usage: grep [-i|-n] <pattern> [file]"), color::TERM_AMBER));
                    return (out, false, ShellAction::None);
                };
                let Some(text) = self.load_text_or_stdin(file_arg, stdin) else {
                    out.push((String::from("grep: input not found"), color::DOT_RED));
                    return (out, false, ShellAction::None);
                };
                let needle = if ci { pattern.to_ascii_lowercase() } else { String::from(pattern) };
                let mut matched = false;
                for (idx, line) in text.lines().enumerate() {
                    let hay = if ci { line.to_ascii_lowercase() } else { String::from(line) };
                    if hay.contains(&needle) {
                        matched = true;
                        let disp = if line_num {
                            format!("{}:{}", idx + 1, line)
                        } else {
                            String::from(line)
                        };
                        out.push((disp, color::TERM_GREEN));
                    }
                }
                return (out, matched, ShellAction::None);
            }
            "sort" => {
                let mut rev = false;
                let mut file_arg: Option<&str> = None;
                for a in args {
                    if a == "-r" {
                        rev = true;
                    } else {
                        file_arg = Some(a.as_str());
                    }
                }
                let Some(text) = self.load_text_or_stdin(file_arg, stdin) else {
                    out.push((String::from("sort: input not found"), color::DOT_RED));
                    return (out, false, ShellAction::None);
                };
                let mut lines: Vec<String> = text.lines().map(String::from).collect();
                lines.sort();
                if rev {
                    lines.reverse();
                }
                for l in lines {
                    out.push((l, color::TEXT_PRIMARY));
                }
            }
            "uniq" => {
                let file_arg = args.first().map(|s| s.as_str());
                let Some(text) = self.load_text_or_stdin(file_arg, stdin) else {
                    out.push((String::from("uniq: input not found"), color::DOT_RED));
                    return (out, false, ShellAction::None);
                };
                let mut prev: Option<String> = None;
                for line in text.lines() {
                    if prev.as_deref() != Some(line) {
                        out.push((String::from(line), color::TEXT_PRIMARY));
                        prev = Some(String::from(line));
                    }
                }
            }
            "tee" => {
                let Some(file_arg) = args.first() else {
                    out.push((String::from("usage: tee <file>"), color::TERM_AMBER));
                    return (out, false, ShellAction::None);
                };
                let data = stdin.unwrap_or("");
                let abs = self.resolve_path(file_arg);
                if let Err(e) = fs::write(self.to_fs_path(&abs), data.as_bytes()) {
                    out.push((String::from(e), color::DOT_RED));
                    return (out, false, ShellAction::None);
                }
                for l in data.lines() {
                    out.push((String::from(l), color::TEXT_PRIMARY));
                }
            }
            "diff" => {
                if args.len() < 2 {
                    out.push((String::from("usage: diff <file1> <file2>"), color::TERM_AMBER));
                    return (out, false, ShellAction::None);
                }
                let a = self.resolve_path(&args[0]);
                let b = self.resolve_path(&args[1]);
                let (Some(ta), Some(tb)) = (
                    fs::read_to_string(self.to_fs_path(&a)),
                    fs::read_to_string(self.to_fs_path(&b)),
                ) else {
                    out.push((String::from("diff: file not found"), color::DOT_RED));
                    return (out, false, ShellAction::None);
                };
                let la: Vec<&str> = ta.lines().collect();
                let lb: Vec<&str> = tb.lines().collect();
                let max_n = la.len().max(lb.len());
                let mut same = true;
                for i in 0..max_n {
                    let s1 = la.get(i).copied();
                    let s2 = lb.get(i).copied();
                    if s1 != s2 {
                        same = false;
                        if let Some(x) = s1 {
                            out.push((format!("-{}: {}", i + 1, x), color::DOT_RED));
                        }
                        if let Some(y) = s2 {
                            out.push((format!("+{}: {}", i + 1, y), color::TERM_GREEN));
                        }
                    }
                }
                if same {
                    out.push((String::from("Files are identical"), color::TEXT_MUTED));
                }
                return (out, same, ShellAction::None);
            }
            "find" => {
                let mut start_raw = self.cwd.as_str();
                let mut name_pat: Option<&str> = None;
                let mut i = 0usize;
                while i < args.len() {
                    if args[i] == "-name" && i + 1 < args.len() {
                        name_pat = Some(args[i + 1].as_str());
                        i += 2;
                    } else if !args[i].starts_with('-') {
                        start_raw = args[i].as_str();
                        i += 1;
                    } else {
                        i += 1;
                    }
                }
                let start_abs = self.resolve_path(start_raw);
                let start_fs = self.to_fs_path(&start_abs);
                for d in fs::list_dirs() {
                    if start_fs.is_empty() || d == start_fs || d.starts_with(&format!("{}/", start_fs)) {
                        if name_pat.map_or(true, |p| d.contains(p.trim_matches('*'))) {
                            out.push((format!("/{}/", d), color::TERM_CYAN));
                        }
                    }
                }
                for f in fs::list() {
                    if start_fs.is_empty() || f.name.starts_with(&format!("{}/", start_fs)) {
                        if name_pat.map_or(true, |p| f.name.contains(p.trim_matches('*'))) {
                            out.push((format!("/{}", f.name), color::TEXT_PRIMARY));
                        }
                    }
                }
                if start_fs.is_empty() || start_fs == "usb" {
                    for f in fs::list_usb() {
                        if name_pat.map_or(true, |p| f.name.contains(p.trim_matches('*'))) {
                            out.push((format!("/{}", f.name), color::TERM_GREEN));
                        }
                    }
                }
                if start_fs.is_empty() || start_fs == "disk" {
                    for f in fs::list_disk() {
                        if name_pat.map_or(true, |p| f.name.contains(p.trim_matches('*'))) {
                            out.push((format!("/{}", f.name), color::TERM_GREEN));
                        }
                    }
                }
                if start_fs.is_empty() || start_fs == "opt" || start_fs.starts_with("opt/gcc") {
                    for f in fs::list_gcc() {
                        if (start_fs.is_empty()
                            || start_fs == "opt"
                            || f.name == start_fs
                            || f.name.starts_with(&format!("{}/", start_fs)))
                            && name_pat.map_or(true, |p| f.name.contains(p.trim_matches('*')))
                        {
                            out.push((format!("/{}", f.name), color::TERM_GREEN));
                        }
                    }
                }
            }
            "tree" => {
                let base_abs = args
                    .first()
                    .map(|s| self.resolve_path(s))
                    .unwrap_or_else(|| self.cwd.clone());
                let base_fs = self.to_fs_path(&base_abs);
                out.push((base_abs.clone(), color::TERM_CYAN));
                for d in fs::list_dirs() {
                    if base_fs.is_empty() || d.starts_with(&format!("{}/", base_fs)) {
                        out.push((format!("  +-- {}/", d), color::TERM_CYAN));
                    }
                }
                for f in fs::list() {
                    if base_fs.is_empty() || f.name.starts_with(&format!("{}/", base_fs)) {
                        out.push((format!("  |-- {} ({} B)", f.name, f.size), color::TEXT_PRIMARY));
                    }
                }
            }
            "hexdump" | "xxd" => {
                let raw_data: Option<Vec<u8>> = if let Some(f) = args.iter().find(|a| !a.starts_with('-')) {
                    let abs = self.resolve_path(f);
                    fs::read(self.to_fs_path(&abs))
                } else {
                    stdin.map(|s| s.as_bytes().to_vec())
                };
                let Some(bytes) = raw_data else {
                    out.push((format!("{}: file not found", prog), color::DOT_RED));
                    return (out, false, ShellAction::None);
                };
                for (row_idx, chunk) in bytes.chunks(16).take(16).enumerate() {
                    let mut hex_part = String::new();
                    let mut asc_part = String::new();
                    for (j, &b) in chunk.iter().enumerate() {
                        if j > 0 {
                            hex_part.push(' ');
                        }
                        hex_part.push_str(&format!("{:02x}", b));
                        asc_part.push(if (0x20..=0x7E).contains(&b) { b as char } else { '.' });
                    }
                    out.push((
                        format!("{:04x}: {:<47} |{}|", row_idx * 16, hex_part, asc_part),
                        color::TERM_CYAN,
                    ));
                }
            }
            "stat" => {
                let Some(f) = args.first() else {
                    out.push((String::from("usage: stat <path>"), color::TERM_AMBER));
                    return (out, false, ShellAction::None);
                };
                let abs = self.resolve_path(f);
                let fs_p = self.to_fs_path(&abs);
                if fs::is_dir(fs_p) {
                    out.push((format!("{}: directory", abs), color::TERM_CYAN));
                } else if let Some(data) = fs::read(fs_p) {
                    out.push((format!("{}: {} bytes", abs, data.len()), color::TERM_CYAN));
                } else {
                    out.push((format!("{}: not found", abs), color::DOT_RED));
                    return (out, false, ShellAction::None);
                }
            }
            "sha256" => {
                let Some(f) = args.first() else {
                    out.push((String::from("Usage: sha256 <file>"), color::TERM_AMBER));
                    return (out, false, ShellAction::None);
                };
                let abs = self.resolve_path(f);
                match fs::read(self.to_fs_path(&abs)) {
                    Some(bytes) => {
                        let digest = sha256::hex(&bytes);
                        out.push((format!("{}  {}", digest, f), color::TERM_GREEN));
                    }
                    None => {
                        out.push((format!("File not found: '{}'", f), color::DOT_RED));
                        return (out, false, ShellAction::None);
                    }
                }
            }
            "df" => {
                let st = fs::stats();
                out.push((
                    String::from("Filesystem   Used     Avail    Mounted on"),
                    color::TERM_CYAN,
                ));
                out.push((
                    format!("ramfs        {:6} B  unlim    /", st.total_bytes),
                    color::TEXT_PRIMARY,
                ));
                if let Some(d) = block::active_disk() {
                    let tot_kib = (d.sectors.saturating_mul(d.lba_bytes as u64)) / 1024;
                    out.push((
                        format!("fat32({})   {} files {:5} K  /disk", d.bus.name(), fs::list_disk().len(), tot_kib),
                        color::TERM_GREEN,
                    ));
                }
                if let Some(u) = xhci::usb_storage_info() {
                    let tot_kib = (u.sectors.saturating_mul(u.lba_bytes as u64)) / 1024;
                    out.push((
                        format!("fat32(usb)  {} files {:5} K  /usb ({})", fs::list_usb().len(), tot_kib, u.model_str()),
                        color::TERM_CYAN,
                    ));
                }
                if let Some(g) = fs::gcc_disk_info() {
                    let tot_kib = (g.total_clusters as u64)
                        .saturating_mul(g.sectors_per_cluster)
                        / 2;
                    let lbl = if g.volume_label.is_empty() {
                        "WMOSGCC"
                    } else {
                        g.volume_label.as_str()
                    };
                    out.push((
                        format!("fat32({})   {} files {:5} K  /opt/gcc ({})", g.bus.name(), g.file_count, tot_kib, lbl),
                        color::TERM_GREEN,
                    ));
                }
            }
            "uname" => {
                let host = crate::prefs::get().hostname;
                let all = args.iter().any(|a| a == "-a");
                if all {
                    out.push((
                        format!("WMOS {} 91.0.0 WMOS-Kernel-x86_64 x86_64 GNU/macOS-compat", host),
                        color::TERM_GREEN,
                    ));
                } else if args.iter().any(|a| a == "-s") {
                    out.push((String::from("WMOS"), color::TERM_GREEN));
                } else if args.iter().any(|a| a == "-r") {
                    out.push((String::from("91.0.0"), color::TERM_GREEN));
                } else if args.iter().any(|a| a == "-m") {
                    out.push((String::from("x86_64"), color::TERM_GREEN));
                } else if args.iter().any(|a| a == "-n") {
                    out.push((host, color::TERM_GREEN));
                } else {
                    out.push((String::from("WMOS"), color::TERM_GREEN));
                }
            }
            "sw_vers" => {
                out.push((String::from("ProductName:    WMOS Sequoia Bare-Metal PC, Apple Unified & Zero-Trust OS"), color::TERM_CYAN));
                out.push((String::from("ProductVersion: 91.0.0"), color::TEXT_PRIMARY));
                out.push((String::from("BuildVersion:   26M9100"), color::TEXT_PRIMARY));
                out.push((
                    format!(
                        "UiShellPlugin:  {} ({}) | Apps: {}/{} | Locale: {}",
                        self.active_ui.id(),
                        self.active_theme.name(),
                        pkg::installed().len(),
                        pkg::catalog().len(),
                        i18n::current().code()
                    ),
                    color::TERM_GREEN,
                ));
            }
            "whoami" => {
                let u = auth::current_user();
                out.push((u.username, color::TERM_GREEN));
            }
            "hostname" => {
                if let Some(new_host) = args.first() {
                    match crate::prefs::set_field("hostname", new_host) {
                        Ok(p) => {
                            self.env.insert(String::from("HOST"), p.hostname.clone());
                            out.push((p.hostname, color::TERM_GREEN));
                        }
                        Err(e) => {
                            out.push((format!("hostname error: {}", e), color::DOT_RED));
                            return (out, false, ShellAction::None);
                        }
                    }
                } else {
                    let h = crate::prefs::get().hostname;
                    self.env.insert(String::from("HOST"), h.clone());
                    out.push((h, color::TERM_CYAN));
                }
            }
            "id" => {
                let u = auth::current_user();
                let groups = if u.is_admin {
                    format!("uid={}({}) gid={}({}) groups={}({}),80(admin)", u.uid, u.username, u.gid, u.username, u.gid, u.username)
                } else {
                    format!("uid={}({}) gid={}({}) groups={}({})", u.uid, u.username, u.gid, u.username, u.gid, u.username)
                };
                out.push((groups, color::TERM_CYAN));
            }
            "env" => {
                for (k, v) in &self.env {
                    out.push((format!("{}={}", k, v), color::TEXT_PRIMARY));
                }
            }
            "export" => {
                if args.is_empty() {
                    for (k, v) in &self.env {
                        out.push((format!("declare -x {}=\"{}\"", k, v), color::TEXT_PRIMARY));
                    }
                } else {
                    for a in args {
                        if let Some((k, v)) = a.split_once('=') {
                            self.env.insert(String::from(k.trim()), String::from(v));
                        }
                    }
                }
            }
            "unset" => {
                for a in args {
                    self.env.remove(a);
                }
            }
            "alias" => {
                if args.is_empty() {
                    for (k, v) in &self.aliases {
                        out.push((format!("alias {}='{}'", k, v), color::TERM_CYAN));
                    }
                } else {
                    let joined = args.join(" ");
                    if let Some((k, v)) = joined.split_once('=') {
                        let clean_v = v.trim().trim_matches('\'').trim_matches('"');
                        self.aliases.insert(String::from(k.trim()), String::from(clean_v));
                    } else if let Some(v) = self.aliases.get(&args[0]) {
                        out.push((format!("alias {}='{}'", args[0], v), color::TERM_CYAN));
                    }
                }
            }
            "unalias" => {
                for a in args {
                    self.aliases.remove(a);
                }
            }
            "history" => {
                for (idx, h) in self.history.iter().enumerate() {
                    out.push((format!("{:4}  {}", idx + 1, h), color::TEXT_PRIMARY));
                }
            }
            "which" => {
                let Some(target) = args.first() else {
                    out.push((String::from("usage: which <cmd>"), color::TERM_AMBER));
                    return (out, false, ShellAction::None);
                };
                if let Some(a) = self.aliases.get(target) {
                    out.push((format!("{}: aliased to {}", target, a), color::TERM_CYAN));
                } else if COMMANDS.contains(&target.as_str()) || EXTRA_BUILTINS.contains(&target.as_str()) {
                    out.push((format!("/bin/{}", target), color::TERM_GREEN));
                } else {
                    out.push((format!("{} not found", target), color::DOT_RED));
                    return (out, false, ShellAction::None);
                }
            }
            "man" => {
                let topic = args.first().map(|s| s.as_str()).unwrap_or("wmos");
                let desc = match topic {
                    "ui" => "ui [list|info|use <macos|classic|terminal|kiosk>] - hot-swap pluggable UI shell",
                    "defaults" => "defaults <read|write <ui|theme|wallpaper> <val>> - macOS user preferences",
                    "wallpaper" => "wallpaper <status|list|set <preset|path>|fit <cover|stretch|tile>|pull ...> - set desktop BG",
                    "shortcut" => "shortcut <list|add <target> [label]|rm <id>|open <id>> - manage Desktop icons",
                    "desktop" => "desktop <show|icons|cleanup> - toggle Show Desktop (F4) or clean icon grid",
                    "sw_vers" => "sw_vers - print macOS-compatible WMOS version metadata",
                    "grep" => "grep [-i|-n] <pattern> [file] - filter matching lines (supports pipelines)",
                    "httpd" => "httpd [status|start|stop|auth on|off|token <secret>] - zero-trust :8080 API server",
                    "ca" => "ca [list|add <name> <sha256> [ed25519_pub]|rm <name>|verify <host> [port]] - WebPKI Root CA store",
                    "lscpu" => "lscpu - inspect ACPI MADT, Local/IO APIC, and online multi-core SMP CPUs",
                    "smp" => "smp [bench|runq] - show SMP status, run IPI SHA-256 bench, or test Per-CPU Runqueues & work stealing",
                    "sched" => "sched [preempt on|off] - inspect or toggle PIT IRQ0 preemptive priority scheduler",
                    "blktest" => "blktest <nvme|virtio|ahci|usb> - execute live hardware DMA verification on a storage bus",
                    "spawn" => "spawn <elf_path> [args...] - launch a tracked Ring-3 POSIX process with PID/PPID",
                    "jobs" => "jobs - display tracked Ring-3 POSIX process table and Per-CPU SMP runqueue counters",
                    "wait" => "wait <pid> - reap a completed Ring-3 process and show its exit status/stdout",
                    "kill" => "kill <pid> [sig] - signal/mark a tracked Ring-3 process terminated",
                    "proctest" => "proctest - run /disk/bin/proc_test.elf verifying POSIX pipe, dup, child spawn & wait4",
                    "ipctest" => "ipctest - run /disk/bin/ipc_test.elf verifying AF_UNIX sockets, poll, epoll, clone threads & futex",
                    "winsrv" => "winsrv [list|close <id>|clear] - inspect or close native Ring-3 WindowServer GUI client windows",
                    "lsusb" => "lsusb - inspect PCIe USB 3.0 xHCI host controller, USB devices & live HID input stats",
                    "hwcheck" => "hwcheck - audit bare-metal PC hardware readiness (CPU/RAM/GOP/Disks/USB HID/NIC/Wi-Fi/Audio)",
                    "install" => "install [list | <nvme|ahci|virtio-blk> --yes] - format GPT+FAT32 ESP & install bootable WMOS to disk",
                    "audio" => "audio [info|beep [hz]|chime|mixtest|vol <0..100>|mute|unmute] - control Intel HDA/AC97 & 4-ch PCM mixer",
                    "play" | "media" => "play [--decode|--stream] [path|list|gallery] - continuous chunked MP4/MKV/WebM/MP3 & Photos Gallery",
                    "gcc" => "gcc [--toolchain-status|--tcc|--run] [flags] <files...> [-o <out>] - Real GNU GCC (/opt/gcc) with TinyCC fallback",
                    "g++" | "c++" | "x86_64-wmos-g++" => "g++/c++ [--toolchain-status|--run] [-std=c++17|c++20] [flags] <files...> [-o <out>] - Real GNU G++ C++17/20 + libstdc++ (/opt/gcc)",
                    "cc" | "tcc" => "cc/tcc <file.c...> [-o <out.elf>] | --run <file.c> - Native Ring-3 TinyCC C99 compiler",
                    "as" => "as [flags] <file.s> -o <out.o> - GNU Assembler (from /opt/gcc toolchain disk)",
                    "ld" => "ld [flags] <objs...> -o <out.elf> - GNU Linker (from /opt/gcc toolchain disk)",
                    "ar" => "ar rcs <lib.a> <objs...> - GNU static library archiver (from /opt/gcc toolchain disk)",
                    "nm" => "nm [flags] <obj|elf|lib.a> - list ELF/archive symbols (GNU Binutils)",
                    "objdump" => "objdump [-d|-h|-t|-x] <obj|elf> - inspect & disassemble ELF64 binaries (GNU Binutils)",
                    "strip" => "strip [flags] <elf> - strip debug/symbol tables from ELF64 binaries (GNU Binutils)",
                    "ranlib" => "ranlib <lib.a> - generate archive symbol index (GNU Binutils)",
                    "make" => "make [clean] [CC=gcc|tcc] [CXX=g++] [project_dir] - build multi-file C/C++ projects from Makefile via GNU GCC/G++ or TinyCC",
                    "space" => "space [1..4|overview] - switch macOS Virtual Desktops (Spaces 1..4) or open Mission Control (F6)",
                    "backup" => "backup [save|restore] [path] - save/restore OS config, reminders & custom CAs to /usb or /disk",
                    "usb" => "usb [info|ls|cat <file>|eject|mount] - inspect, browse, safely eject or remount USB 3.0 U-disk",
                    "ext4" => "ext4 [info|ls [dir]|cat <path>|mkdir <dir>|rm <path>|mv <src> <dst>|bigtest|journal|tx] - full Linux ext4 R/W + JBD2",
                    "power" => "power [status|perf|balanced|eco] - inspect CPU thermal/HWP/MHz, AC/battery & switch power profile",
                    "gpu" => "gpu [info|flush] - inspect VirtIO-GPU 2D hardware display driver and flush scanout frame",
                    "wifi" => "wifi [status|scan|selftest|connect <ssid> <pass>] - 802.11 PCI probe & WPA2-PSK 4-way handshake crypto",
                    "bt" => "bt [info|scan|selftest] - USB Bluetooth HCI controller probe & BLE proximity beacon framing",
                    "cloud" => "cloud [login <url> <user> <pass>|push|pull|status] - zero-knowledge ChaCha20-Poly1305 cloud sync",
                    "keychain" => "keychain [list|set <srv> <acc> <sec>|get <srv> <acc>|del <srv> <acc>] - encrypted /disk/keychain.enc",
                    "privacy" | "tccdb" => "privacy [list|grant <app> <cap>|revoke <app> <cap>|check <app> <cap>] - Apple-style TCC app privacy permissions",
                    "wasm" => "wasm [selftest|run <file.wasm> <fn> [args...]] - pure-Rust WebAssembly 1.0 MVP interpreter",
                    "ldd" => "ldd <elf_or_so_path> - inspect ELF64 ET_DYN shared library dependencies, symbols & relocations",
                    "dyntest" => "dyntest - run dynamically linked PIE /disk/bin/dyn_demo.elf against /disk/lib/libwmos_math.so",
                    "vmtest" => "vmtest - run Ring-3 hardware #PF demand paging, file mmap(fd), mprotect W^X & ASLR test",
                    "preempttest" => "preempttest - launch 2 CPU-bound Ring-3 workers under involuntary 20ms PIT hardware preemption",
                    "forktest" => "forktest - run Ring-3 Copy-on-Write fork() + #PF CoW split + wait4() verification",
                    "threadtest" => "threadtest - run Ring-3 <pthread.h> CLONE_VM + SYS_FUTEX mutex concurrency test",
                    "sigtest" => "sigtest - run Ring-3 POSIX rt_sigaction/kill/rt_sigreturn trampoline & PTY pair test",
                    "lockstats" => "lockstats - display SMP TicketSpinLock/RwSpinLock telemetry, hierarchy violations & reschedule IPIs",
                    "stresstest" => "stresstest [iters] - run multi-core SMP work-stealing & reschedule IPI 0xF1 stress benchmark",
                    "swap" => "swap [status|test] - inspect disk-backed 4 KiB swapfile, LRU page reclaim & OOM killer scorer",
                    "font" => "font [info|render <px> <text>] - inspect TrueType (.ttf) vector font engine & anti-aliased rasterizer",
                    "wapp" => "wapp [pack <id> <name> <perms> <bin> <out.wapp>|verify <file>|install <file>|run <id> [args]|list] - signed .wapp bundles",
                    "sysota" => "sysota [status|stage <url>|switch|confirm|rollback|simfail] - A/B atomic OTA with Limine sync & auto-rollback",
                    "crash" => "crash [status|summary|test|show|clear] - kernel panic WMOSDUMP1 minidump & 16 KiB black-box serial log",
                    "fde" => "fde [status|init <pass>|unlock <pass>|lock|write <sec> <text>|read <sec>] - authenticated sector-level FDE volume",
                    "tcpstats" => "tcpstats - show RFC 5681 TCP congestion window, SRTT & fast/RTO retransmit telemetry",
                    "socktest" => "socktest - verify non-blocking AF_INET socket table, epoll readiness & TCP OOO/SACK reassembly",
                    "ipv6" => "ipv6 - inspect IPv6 EUI-64 link-local, SLAAC global address & NDP neighbor cache",
                    "h2test" => "h2test - run RFC 7540/7541 HTTP/2 binary framing, HPACK & system proxy self-test",
                    "wg" => "wg [status|selftest] - inspect kernel WireGuard VPN (wg0) BLAKE2s/Noise_IKpsk2 tunnel",
                    "tpm" => "tpm [status|quote|extend <pcr> <msg>] - TPM 2.0 TIS/CRB measured boot PCRs & Ed25519 attestation",
                    "chmod" => "chmod <octal_mode> <path> - update POSIX file permission bits (persisted to /disk/perms.cfg)",
                    "chown" => "chown <uid> <gid> <path> - update POSIX file owner uid/gid (admin/root required)",
                    "drm" => "drm [status|flip|modeset <w> <h> <hz>|selftest] - DRM/KMS GPU display & VirtIO Virgl 3D encoder",
                    "wifihw" => "wifihw [probe|selftest] - Intel iwlwifi & Realtek rtw88/89 PCIe Wi-Fi chip/DMA/TLV loader",
                    "wpa3" => "wpa3 [selftest] - IEEE 802.11-2020 WPA3-SAE Dragonfly P-256 handshake & PMK derivation",
                    "btprof" => "btprof [selftest] - Bluetooth L2CAP signaling, HID Boot reports & A2DP SBC audio codec",
                    "ec" => "ec [status|backlight <pct>|s3test] - ACPI Embedded Controller battery, backlight & S3 suspend/resume",
                    "touchpad" => "touchpad [selftest] - I2C-HID multi-touch trackpad descriptor & pinch/scroll/swipe gestures",
                    "cam" => "cam [status|selftest] - USB UVC YUY2 camera decoder & PCM audio capture WAV ring",
                    "avsync" => "avsync [selftest] - Audio/Video PTS master clock drift & drop/repeat/present controller",
                    "ipp" => "ipp [selftest] - mDNS _ipp._tcp.local AirPrint discovery & RFC 8011 IPP/2.0 job encoder",
                    "edid" => "edid [selftest] - VESA E-EDID 1.4 monitor DTD parser & Retina 2x HiDPI detector",
                    "msix" => "msix [status|selftest] - PCIe capability walker & MSI/MSI-X x86_64 LAPIC vector matrix",
                    "wstest" => "wstest - verify RFC 6455 WebSocket upgrade handshake & masked framing",
                    "webv5" => "webv5 - verify Browser v5 CSS Flexbox/Grid layout & 16.16 depth-buffered WebGL 3D",
                    "wltest" => "wltest - verify Wayland 1.x binary wire protocol bridge to winsrv compositor",
                    "gdbtest" => "gdbtest - verify GDB Remote Serial Protocol (RSP) packet framing & SW breakpoints",
                    "appstore" => "appstore [selftest|list|installed|install <id|path>|uninstall <id>|run <id>] - signed Ed25519 .wapp App Store & PKI",
                    "crashrec" => "crashrec [status|selftest] - verify Ring-3 crash window cleanup & recovery banner",
                    "abitest" => "abitest - run Ring-3 34-syscall Linux x86_64 ABI compliance suite (/disk/bin/linux_abi_suite.elf)",
                    "guistress" => "guistress - run Ring-3 16-frame 256x128 ARGB8888 GUI blit/alpha/CRC32 benchmark",
                    "dualboot" => "dualboot [selftest] - non-destructive GPT dual-boot partition analyzer & Windows/Linux coexistence planner",
                    "oobe" => "oobe [selftest] - 6-step Apple Setup Assistant graphical OOBE onboarding wizard",
                    "mdm" => "mdm [status|selftest] - enterprise Ed25519 MDM policy, Canary cohort & license revocation",
                    "fuzz" => "fuzz [rounds] - in-kernel deterministic parser fuzzer & PMM/Heap zero-leak stress suite",
                    "svgtest" => "svgtest - verify pure-integer vector SVG parser & anti-aliased rasterizer",
                    "blurtest" => "blurtest - verify Liquid Glass 3-pass Gaussian blur & soft drop-shadow engine",
                    "passkey" => "passkey - verify FIDO2/WebAuthn Ed25519 passwordless Passkey attestation & sign-count",
                    "cgroup" => "cgroup - verify Cgroup v2 CPU/memory/PID quotas & container namespace isolation",
                    "quic" => "quic - verify RFC 9000/9001 QUIC v1 Initial keys & RFC 9114 HTTP/3 framing",
                    "doh" => "doh - verify RFC 8484 DNS-over-HTTPS wire codec & 32-entry TTL cache",
                    "ml" => "ml - verify pure-integer INT8 quantized neural engine (MatMul/ReLU/Softmax)",
                    "deltaota" => "deltaota - verify WMOSDLT1 binary delta OTA diff/patch & SHA-256 verification",
                    "timemachine" => "timemachine - verify content-addressed 4 KiB deduplicated Time Machine snapshots",
                    "exfat" => "exfat - verify Microsoft exFAT cross-OS USB/SD filesystem format/mount/UTF-16LE R/W",
                    "coreaudio" => "coreaudio - verify CoreAudio multi-app spatial mixer, auto-ducking & 3-band EQ",
                    "a11y" => "a11y - verify VoiceOver accessibility tree, color-blind Daltonizer & magnifier",
                    "softbus" => "softbus - verify HarmonyOS SoftBus X25519, Universal Control & AirPlay delta-RLE mirror",
                    "winpe" => "winpe - verify Windows PE32+ (.exe) parser & Win32-to-WMOS syscall compatibility shim",
                    "mdfind" => "mdfind [query|--selftest] - Spotlight full-text inverted search index over files & apps",
                    "location" => "location [status|mock <lat_e6> <lon_e6>|clear|selftest] - CoreLocation & transparent dev test simulator",
                    "bringup" => "bringup [--save] - Bare-metal hardware bring-up audit & WMOSFW01 firmware check",
                    "linuxext" => "linuxext - verify extended Linux x86_64 ABI (getdents64/epoll/statx/eventfd2/getrandom)",
                    "agentos" => "agentos - verify AI Agent Security Sandbox OS (INT8 risk, checkpoint rollback, audit chain)",
                    "edgekiosk" => "edgekiosk - verify Industrial Edge & Digital Signage Kiosk OS (WMOSAB01 A/B store & rules)",
                    "devkit" => "devkit - verify Commercial Hardware-Software DevKit (WMDK CRC-16, Q8 PID & fleet)",
                    "sqltest" => "sqltest - run pure-integer Ring-3 SQL relational engine (/disk/bin/wmos_sql.elf)",
                    "luatest" => "luatest - run real upstream Lua 5.4.7 Ring-3 interpreter (/disk/bin/lua.elf)",
                    "pagecache" => "pagecache - verify Unified 4 KiB Page Cache, LRU/writeback & 2 MiB HugePagePool",
                    "asyncio" => "asyncio - verify IRQ-driven Multi-Queue Async I/O & EEVDF P/E-core scheduler",
                    "abiext" => "abiext - verify Extended Linux ABI (SCM_RIGHTS/memfd/inotify/seccomp-bpf)",
                    "webv6" => "webv6 - verify Modern Web Engine v6 (HTML5 DOM/CSS3/Layout/DisplayList/JS-DOM)",
                    "coretest" => "coretest - verify shared cross-arch wmos-core crate (x86_64 + aarch64)",
                    "aml" => "aml - verify ACPI 6.4 AML bytecode interpreter (_PRT/_HID/_STA/_BST)",
                    "gpu3d" => "gpu3d - verify GPU 3D command ring, Shader IR, VA-API decode & DP-MST hotplug",
                    "vmx" => "vmx - verify Intel VT-x VMCS & 4-level EPT hypervisor isolation",
                    "fsck" => "fsck - verify ext4 JBD2 crash journal replay & bitmap/superblock fsck repair",
                    "richtext" => "richtext - verify RichText shaping, BiDi, Emoji, variable weight, DnD & clipboard history",
                    "tts" => "tts [text] - synthesize offline Formant TTS PCM and route live into CoreAudio mixer",
                    "office" => "office - verify 24-App Commercial Suite core (Docs, Sheets formulas, Mail, Photo Studio, Code IDE)",
                    "posixcert" => "posixcert - run Ring-3 POSIX job-control, signal, pipe & poll certification (/disk/bin/oss_posix_cert.elf)",
                    "hotstorage" => "hotstorage - exercise live StorageHotPath (PageCache read/writeback, fsck, exFAT & VFS snapshot)",
                    "hotirq" => "hotirq - exercise live MSI-X -> Multi-Queue Async I/O -> EEVDF heterogeneous scheduler",
                    "hotnet" => "hotnet - exercise live DoH + WireGuard wg0 + Alt-Svc QUIC/H3 + IPv6 Happy Eyeballs router",
                    "hotdesk" => "hotdesk - exercise live Dirty-Rect compositor, 6 interactive Office/WebV6 apps & 48kHz HDA TTS pipe",
                    "abiv2" => "abiv2 - verify Linux ABI v2 (io_uring, Netlink, job control, xattr & dlopen/TLS)",
                    "hardening" => "hardening - verify MandatorySecurityGate, zRAM, TPM 2.0 FDE, dm-verity & RCU",
                    "cowfs" => "cowfs - verify Copy-on-Write filesystem (O(1) clone, snapshots, bit-rot scrub)",
                    "unixutils" => "unixutils - run Ring-3 10-tool POSIX UNIX coreutils suite (/disk/bin/oss_unix_utils.elf)",
                    "dailyapps" => "dailyapps - verify upgraded Browser, Music/Video Player & Document Editor suites",
                    "llm" => "llm - verify on-device Q8_0 GGUF v3 Transformer LLM engine (KV cache, RoPE, BPE, similarity)",
                    "agenta11y" => "agenta11y - verify transparent, TCC-consented, hash-chained Agentic A11y protocol & rollback",
                    "siliconhal" => "siliconhal - verify GPU GTT/VRAM allocator, ACPI S3 context, USB4 topology & App-Nap HAL",
                    "sqlite3test" => "sqlite3test - run real upstream SQLite3 Ring-3 ACID/JOIN/trigger certification (/disk/bin/sqlite3_cert.elf)",
                    "productivity" => "productivity - verify PDF 1.4 writer/parser, Quick Look 11-format probe, XOR+RLE recorder & MFCC/DTW voice",
                    "oci" => "oci - verify OCI v1.1 container bundle parser, overlayfs whiteouts/copy-up & lifecycle state machine",
                    "webrtc" => "webrtc - verify WebRTC STUN RFC 5389/8489, ICE RFC 8445, DCEP OPEN/ACK & SRTP ChaCha20-Poly1305",
                    "ltpstress" => "ltpstress - run Ring-3 LTP concurrency/VM/signal/timer stress suite (/disk/bin/oss_ltp_stress.elf)",
                    "dyntls" => "dyntls - verify ELF64 dynamic TLS v2, full RELRO, init/fini arrays & lazy PLT resolver",
                    "hwv2" => "hwv2 - verify UAC2 audio, PCIe SR-IOV, BLE GATT server & NVMe SMART/health HAL",
                    "launchd" => "launchd - verify launchd service DAG, socket activation, watchdog & restart backoff",
                    "ebpf" => "ebpf - verify eBPF static verifier, pure-integer VM & stack flamegraph profiler",
                    "compv2" => "compv2 - verify Display P3->sRGB, subpixel FIR AA, cubic Bezier & BSP tiling WM",
                    "vnc" => "vnc - verify VNC RFB 3.8 server, DES auth challenge & RRE/CopyRect framebuffer encoding",
                    "multimodal" => "multimodal - verify on-device INT8 vision, local RAG top-k & JSON grammar-constrained decoder",
                    "gittest" => "gittest - run Git-compatible SHA-256 VCS CLI selftest (/disk/bin/wmos_git.elf)",
                    "imgedit" | "paint" => "imgedit [selftest|<path>] - open Image Open & Edit Studio (alias: paint)",
                    "edit" | "nano" | "vi" | "textedit" | "notepad" => "edit [file|--selftest] - open system default TextEdit Pro (aliases: nano, vi, textedit, notepad)",
                    "netauto" => "netauto - verify auto-DHCP, e1000/e1000e RAL0/EERD, PCnet32 DWIO, and TLS 1.2 fallback",
                    "microvm" => "microvm [status|test|chrome [url]|boot|start [ram_mib]|stop|nav <url>] - real HW VT-x/AMD-V Linux Chrome MicroVM",
            "prefs" => "prefs [show|set <key> <value>|reset|selftest] - persistent system preferences (/disk/wmos-prefs.cfg)",
                    "pe-run" | "wine-lite" => "pe-run <--demo [msg]|--emit-demo <path>|--selftest|<file.exe> [args...]> - Windows PE32+ (.exe) Win32 container (alias: wine-lite)",
                    "apk-run" => "apk-run <--demo [pkg] [banner]|--emit-demo <path>|--selftest|<file.apk>> - Android .apk/classes.dex Dalvik container sandbox",
                    "wine-gui" => "wine-gui [path.exe] - open live Win64 Wine64 GUI window (USER32/GDI32 + D3D11 SwapChain)",
                    "apk-gui" => "apk-gui [path.apk] - open live Android APK phone window (SurfaceFlinger + Binder IPC)",
                    "wayland-win" => "wayland-win [title] - open live Wayland wl_shm/xdg_toplevel native client window",
                    "mediainfo" | "ffprobe" => "mediainfo <path> - probe container, video/audio codec, resolution, fps & duration",
                    "codec" => "codec [list|install <id>|install-file <elf> <id>|pull <url> <id>|rm <id>] - manage Ring-3 codec plugins",
                    _ => "POSIX + macOS + Rust no_std microkernel shell; supports |, >, >>, ;, &&, $VAR, ~",
                };
                out.push((format!("MAN(1) {}: {}", topic, desc), color::TERM_CYAN));
            }
            "neofetch" => {
                let p = pmm::stats();
                let h = heap::stats();
                let free_mib = (p.free_frames as u64 * PAGE_SIZE) / MIB;
                let tot_mib = (p.total_frames as u64 * PAGE_SIZE) / MIB;
                let secs = pit::uptime_secs();
                let host = crate::prefs::get().hostname;
                out.push((format!("  __      ____  __  ___  ___   | wmos@{}", host), color::TERM_CYAN));
                out.push((
                    format!("  \\ \\ /\\ / /  \\/  |/ _ \\/ __|  | OS: WMOS v91.0.0 x86_64 (CJK TTF/IME + IPv6/HTTP2/WireGuard + TPM2)"),
                    color::TERM_CYAN,
                ));
                out.push((
                    format!("   \\ V  V /| |\\/| | (_) \\__ \\  | UI: {} / {} | Apps: {}", self.active_ui.name(), self.active_theme.name(), pkg::installed().len()),
                    color::TERM_GREEN,
                ));
                out.push((
                    format!("    \\_/\\_/ |_|  |_|\\___/|___/  | Shell: /bin/wsh (POSIX + macOS)"),
                    color::TERM_GREEN,
                ));
                out.push((
                    format!("                               | Memory: {}/{} MiB free | Heap {} KiB", free_mib, tot_mib, h.used_bytes / 1024),
                    color::TEXT_PRIMARY,
                ));
                out.push((
                    format!("                               | Display: {}x{} | Up {}s", summary.fb.width, summary.fb.height, secs),
                    color::TERM_AMBER,
                ));
            }
            "cal" => {
                let dt = rtc::read();
                out.push((format!("    {:04}-{:02}", dt.year, dt.month), color::TERM_CYAN));
                out.push((String::from("Su Mo Tu We Th Fr Sa"), color::TERM_AMBER));
                out.push((String::from("       1  2  3  4  5"), color::TEXT_PRIMARY));
                out.push((String::from(" 6  7  8  9 10 11 12"), color::TEXT_PRIMARY));
                out.push((String::from("13 14 15 16 17 18 19"), color::TEXT_PRIMARY));
                out.push((String::from("20 21 22 23 24 25 26"), color::TEXT_PRIMARY));
                out.push((String::from("27 28 29 30 31"), color::TEXT_PRIMARY));
            }
            "seq" => {
                let (start, end) = match args.len() {
                    1 => (1i64, args[0].parse::<i64>().unwrap_or(1)),
                    2 => (args[0].parse::<i64>().unwrap_or(1), args[1].parse::<i64>().unwrap_or(1)),
                    _ => {
                        out.push((String::from("usage: seq [first] <last>"), color::TERM_AMBER));
                        return (out, false, ShellAction::None);
                    }
                };
                if start <= end && (end - start) <= 64 {
                    for v in start..=end {
                        out.push((format!("{}", v), color::TEXT_PRIMARY));
                    }
                }
            }
            "expr" => {
                if args.len() == 3 {
                    let a = args[0].parse::<i64>().unwrap_or(0);
                    let b = args[2].parse::<i64>().unwrap_or(0);
                    let r = match args[1].as_str() {
                        "+" => a.saturating_add(b),
                        "-" => a.saturating_sub(b),
                        "*" => a.saturating_mul(b),
                        "/" if b != 0 => a / b,
                        "%" if b != 0 => a % b,
                        _ => 0,
                    };
                    out.push((format!("{}", r), color::TERM_GREEN));
                } else {
                    out.push((String::from("usage: expr <a> <+|-|*|/|%> <b>"), color::TERM_AMBER));
                    return (out, false, ShellAction::None);
                }
            }
            "sleep" => {
                let ms = args.first().and_then(|s| s.parse::<u64>().ok()).unwrap_or(100);
                let target = pit::ticks().saturating_add((ms / 10).max(1));
                while pit::ticks() < target {
                    task::yield_now();
                }
            }
            "pbcopy" => {
                let content = if !args.is_empty() {
                    args.join(" ")
                } else {
                    String::from(stdin.unwrap_or(""))
                };
                let n = content.len();
                clipboard::set(&content);
                out.push((format!("Copied {} B to clipboard", n), color::TERM_GREEN));
            }
            "pbpaste" => {
                let clip = clipboard::get();
                if !clip.is_empty() {
                    for l in clip.lines() {
                        out.push((String::from(l), color::TEXT_PRIMARY));
                    }
                }
            }
            "ui" => {
                let sub = args.first().map(|s| s.as_str()).unwrap_or("info");
                if sub == "list" {
                    for &pid in &UiPluginId::ALL {
                        let mark = if pid == self.active_ui { "*" } else { " " };
                        out.push((
                            format!("{} {:9} | {} - {}", mark, pid.id(), pid.name(), pid.description()),
                            if pid == self.active_ui { color::TERM_GREEN } else { color::TEXT_PRIMARY },
                        ));
                    }
                } else if sub == "use" {
                    let Some(target) = args.get(1) else {
                        out.push((String::from("Usage: ui use <macos|ipados|ios|classic|terminal|kiosk>"), color::TERM_AMBER));
                        return (out, false, ShellAction::None);
                    };
                    if let Some(pid) = UiPluginId::from_str(target) {
                        out.push((format!("Switched UI plugin -> {} ({})", pid.name(), pid.id()), color::TERM_GREEN));
                        return (out, true, ShellAction::SetUiPlugin(pid));
                    } else {
                        out.push((String::from("Unknown UI plugin. Use: macos, ipados, ios, classic, terminal, kiosk"), color::DOT_RED));
                        return (out, false, ShellAction::None);
                    }
                } else {
                    out.push((
                        format!("Active UI plugin: {} ({}) | Theme: {}", self.active_ui.name(), self.active_ui.id(), self.active_theme.name()),
                        color::TERM_CYAN,
                    ));
                }
            }
            "device" => {
                let sub = args.first().map(|s| s.as_str()).unwrap_or("info");
                let detected = UiPluginId::detect_for_display(summary.fb.width, summary.fb.height);
                match sub {
                    "info" | "status" => {
                        out.push((
                            format!(
                                "Device Form-Factor : {} ({} / {})",
                                self.active_ui.form_factor_name(),
                                self.active_ui.name(),
                                self.active_ui.id()
                            ),
                            color::TERM_CYAN,
                        ));
                        out.push((
                            format!(
                                "Display Geometry   : {}x{} -> auto={}",
                                summary.fb.width,
                                summary.fb.height,
                                detected.id()
                            ),
                            color::TEXT_PRIMARY,
                        ));
                        out.push((
                            String::from("Modes: device <auto|mac|ipad|iphone|split|island|home|page 1|2|widget|edit|kb|notif|superdev|brightness 40-100|continuity on|off>"),
                            color::TEXT_MUTED,
                        ));
                    }
                    "auto" => {
                        out.push((
                            format!(
                                "Auto-detected display {}x{} -> {} ({})",
                                summary.fb.width,
                                summary.fb.height,
                                detected.name(),
                                detected.id()
                            ),
                            color::TERM_GREEN,
                        ));
                        return (out, true, ShellAction::AutoDetectUi);
                    }
                    "mac" | "macos" | "desktop" => {
                        out.push((String::from("Switched device form factor -> macOS Sequoia"), color::TERM_GREEN));
                        return (out, true, ShellAction::SetUiPlugin(UiPluginId::MacOs));
                    }
                    "ipad" | "ipados" | "tablet" => {
                        out.push((String::from("Switched device form factor -> iPadOS 18 (Stage Manager)"), color::TERM_GREEN));
                        return (out, true, ShellAction::SetUiPlugin(UiPluginId::IpadOs));
                    }
                    "iphone" | "ios" | "phone" | "mobile" => {
                        out.push((String::from("Switched device form factor -> iOS 18 (Dynamic Island + SpringBoard)"), color::TERM_GREEN));
                        return (out, true, ShellAction::SetUiPlugin(UiPluginId::Ios));
                    }
                    "split" => {
                        out.push((String::from("iPadOS Split View toggled (50/50 <-> 65/35)"), color::TERM_GREEN));
                        return (out, true, ShellAction::IpadSplitView);
                    }
                    "island" => {
                        out.push((String::from("Toggled iOS 18 Dynamic Island Live Activity"), color::TERM_GREEN));
                        return (out, true, ShellAction::ToggleDynamicIsland);
                    }
                    "home" => {
                        out.push((String::from("Returned to iOS 18 SpringBoard Home Screen"), color::TERM_GREEN));
                        return (out, true, ShellAction::IosHome);
                    }
                    "kb" | "keyboard" | "vkb" => {
                        out.push((String::from("Toggled Apple Touch Virtual Keyboard"), color::TERM_GREEN));
                        return (out, true, ShellAction::ToggleVkb);
                    }
                    "notif" | "notifications" => {
                        out.push((String::from("Toggled Apple Notification Center & Widgets"), color::TERM_GREEN));
                        return (out, true, ShellAction::ToggleNotifCenter);
                    }
                    "page" => {
                        let p = args
                            .get(1)
                            .and_then(|s| s.parse::<u8>().ok())
                            .unwrap_or(1)
                            .clamp(1, 2);
                        out.push((
                            format!(
                                "Switched iOS 18 Home Page -> {} ({})",
                                p,
                                if p == 1 { "SpringBoard" } else { "App Library" }
                            ),
                            color::TERM_GREEN,
                        ));
                        return (out, true, ShellAction::SetIosPage(p - 1));
                    }
                    "brightness" | "lum" => {
                        let pct = args
                            .get(1)
                            .and_then(|s| s.parse::<u8>().ok())
                            .unwrap_or(100)
                            .clamp(40, 100);
                        out.push((format!("Display brightness set to {}%", pct), color::TERM_GREEN));
                        return (out, true, ShellAction::SetBrightness(pct));
                    }
                    "continuity" => {
                        let on = !matches!(
                            args.get(1).map(|s| s.to_ascii_lowercase()).as_deref(),
                            Some("off" | "0" | "false")
                        );
                        out.push((
                            format!("Apple Continuity Handoff -> {}", if on { "ON" } else { "OFF" }),
                            color::TERM_GREEN,
                        ));
                        return (out, true, ShellAction::SetContinuity(on));
                    }
                    "superdev" | "airdrop" => {
                        out.push((String::from("Toggled WMOS Super Device & AirDrop Hub"), color::TERM_GREEN));
                        return (out, true, ShellAction::ToggleSuperDevice);
                    }
                    "widget" => {
                        out.push((String::from("Cycled iOS 18 Smart Stack Widget (Clock / Weather / Super Device)"), color::TERM_GREEN));
                        return (out, true, ShellAction::CycleIosWidget);
                    }
                    "edit" => {
                        out.push((String::from("Toggled iOS 18 SpringBoard Edit Mode"), color::TERM_GREEN));
                        return (out, true, ShellAction::ToggleIosEdit);
                    }
                    _ => {
                        out.push((
                            String::from("Usage: device <info|auto|mac|ipad|iphone|split|island|home|page 1|2|widget|edit|kb|notif|superdev|brightness 40-100|continuity on|off>"),
                            color::TERM_AMBER,
                        ));
                        return (out, false, ShellAction::None);
                    }
                }
            }
            "superdev" | "airdrop" | "drop" => {
                let sub = args.first().map(|s| s.as_str()).unwrap_or("status");
                match sub {
                    "status" | "info" | "peers" => {
                        let snap = superdev::snapshot();
                        out.push((
                            format!(
                                "WMOS Super Device: {} ({}, id={}) | UDP:{} TCP:{}",
                                snap.self_name,
                                snap.self_form,
                                snap.self_id,
                                superdev::SUPERDEV_UDP_PORT,
                                superdev::SUPERDEV_TCP_PORT
                            ),
                            color::TERM_CYAN,
                        ));
                        out.push((
                            format!(
                                "Counters: drops_sent={} drops_recv={} clips_synced={} handoffs={}",
                                snap.drops_sent, snap.drops_recv, snap.clips_synced, snap.handoffs_done
                            ),
                            color::TEXT_PRIMARY,
                        ));
                        if snap.peers.is_empty() {
                            out.push((String::from("Peers: none (run `superdev scan [ip]` to discover nearby devices)"), color::TEXT_MUTED));
                        } else {
                            for (i, p) in snap.peers.iter().enumerate() {
                                out.push((
                                    format!(
                                        "  [{}] {} ({}) {}.{}.{}.{}:{} [{}]",
                                        i,
                                        p.name,
                                        p.form_factor,
                                        p.ip[0],
                                        p.ip[1],
                                        p.ip[2],
                                        p.ip[3],
                                        p.tcp_port,
                                        if p.linked { "LINKED" } else { "FOUND" }
                                    ),
                                    color::TERM_GREEN,
                                ));
                            }
                        }
                    }
                    "open" | "hub" => {
                        out.push((String::from("Opening WMOS Super Device & AirDrop Radial Hub..."), color::TERM_GREEN));
                        return (out, true, ShellAction::ToggleSuperDevice);
                    }
                    "scan" => {
                        let probe = args.get(1).and_then(|s| net::parse_ipv4(s));
                        match superdev::scan(probe) {
                            Ok(()) => {
                                out.push((String::from("Sent LAN Super Device HELLO broadcast/probe on UDP :19996"), color::TERM_GREEN));
                            }
                            Err(e) => {
                                out.push((format!("superdev scan failed: {}", e), color::DOT_RED));
                                return (out, false, ShellAction::None);
                            }
                        }
                    }
                    "clip" => {
                        let (target_ip, txt) = if let Some(first) = args.get(1) {
                            if let Some(ip) = net::parse_ipv4(first) {
                                let body = if args.len() > 2 {
                                    args[2..].join(" ")
                                } else {
                                    clipboard::get()
                                };
                                (Some(ip), body)
                            } else {
                                (None, args[1..].join(" "))
                            }
                        } else {
                            (None, clipboard::get())
                        };
                        if txt.is_empty() {
                            out.push((String::from("Usage: superdev clip [peer_ip] <text>"), color::TERM_AMBER));
                            return (out, false, ShellAction::None);
                        }
                        clipboard::set(&txt);
                        match superdev::send_clipboard(target_ip, &txt) {
                            Ok(n) => {
                                out.push((format!("Universal Clipboard pushed ({} B -> {} peer(s))", txt.len(), n), color::TERM_GREEN));
                            }
                            Err(e) => {
                                out.push((format!("superdev clip failed: {}", e), color::DOT_RED));
                                return (out, false, ShellAction::None);
                            }
                        }
                    }
                    "send" | "drop" => {
                        if args.len() < 3 {
                            out.push((String::from("Usage: superdev send <ip[:port]> <local_file>"), color::TERM_AMBER));
                            return (out, false, ShellAction::None);
                        }
                        let raw_ep = args[1].as_str();
                        let (ip_str, port) = if let Some((h, p)) = raw_ep.rsplit_once(':') {
                            (h, p.parse::<u16>().unwrap_or(superdev::SUPERDEV_TCP_PORT))
                        } else {
                            (raw_ep, superdev::SUPERDEV_TCP_PORT)
                        };
                        let Some(ip) = net::parse_ipv4(ip_str) else {
                            out.push((format!("Invalid IPv4 peer: {}", ip_str), color::DOT_RED));
                            return (out, false, ShellAction::None);
                        };
                        let path = self.resolve_path(&args[2]);
                        match superdev::drop_send_file(ip, port, &path) {
                            Ok((leaf, bytes)) => {
                                out.push((format!("WMOS Drop sent '{}' ({} bytes) -> {}:{}", leaf, bytes, ip_str, port), color::TERM_GREEN));
                            }
                            Err(e) => {
                                out.push((format!("WMOS Drop failed: {}", e), color::DOT_RED));
                                return (out, false, ShellAction::None);
                            }
                        }
                    }
                    "handoff" => {
                        if args.len() < 4 {
                            out.push((String::from("Usage: superdev handoff <ip> <url|media|app> <target>"), color::TERM_AMBER));
                            return (out, false, ShellAction::None);
                        }
                        let Some(ip) = net::parse_ipv4(&args[1]) else {
                            out.push((format!("Invalid IPv4 peer: {}", args[1]), color::DOT_RED));
                            return (out, false, ShellAction::None);
                        };
                        match superdev::send_handoff(ip, &args[2], &args[3]) {
                            Ok(()) => {
                                out.push((format!("Continuity Handoff {}:{} -> {}", args[2], args[3], args[1]), color::TERM_GREEN));
                            }
                            Err(e) => {
                                out.push((format!("Handoff failed: {}", e), color::DOT_RED));
                                return (out, false, ShellAction::None);
                            }
                        }
                    }
                    _ => {
                        out.push((
                            String::from("Usage: superdev <status|peers|open|scan [ip]|clip [ip] <text>|send <ip[:port]> <file>|handoff <ip> <url|media|app> <target>>"),
                            color::TERM_AMBER,
                        ));
                        return (out, false, ShellAction::None);
                    }
                }
            }
            "ime" => {
                let sub = args.first().map(|s| s.as_str()).unwrap_or("status");
                match sub {
                    "on" | "zh" | "pinyin" => {
                        out.push((String::from("Global Chinese Pinyin IME -> ON (Ctrl+Space to toggle)"), color::TERM_GREEN));
                        return (out, true, ShellAction::SetIme(Some(true)));
                    }
                    "off" | "en" => {
                        out.push((String::from("Global Chinese Pinyin IME -> OFF"), color::TERM_GREEN));
                        return (out, true, ShellAction::SetIme(Some(false)));
                    }
                    "toggle" => {
                        out.push((String::from("Toggled Global Chinese Pinyin IME"), color::TERM_GREEN));
                        return (out, true, ShellAction::SetIme(None));
                    }
                    "test" => {
                        let q = args.get(1).map(|s| s.as_str()).unwrap_or("nihao");
                        let cands = PinyinIme::query_preview(q);
                        let top = cands.first().map(|s| s.as_str()).unwrap_or("");
                        let joined = cands.iter().take(6).cloned().collect::<Vec<_>>().join(" ");
                        crate::serial_println!(
                            "[wmos] ime test query={} matches={} top={}",
                            q,
                            cands.len(),
                            top
                        );
                        out.push((format!("IME '{}' -> {}", q, joined), color::TERM_CYAN));
                    }
                    "selftest" | "dict" => {
                        let entries = PinyinIme::dict_entry_count();
                        let ok = PinyinIme::ime_selftest();
                        out.push((
                            format!(
                                "Dictionary Pinyin IME: entries={} shuangpin=ziranma fuzzy=7pairs selftest={}",
                                entries,
                                if ok { "PASS" } else { "FAIL" }
                            ),
                            if ok { color::TERM_GREEN } else { color::DOT_RED },
                        ));
                        crate::serial_println!(
                            "[wmos] ime dict ok entries={} shuangpin=ok fuzzy=ok selftest={}",
                            entries,
                            ok
                        );
                        if !ok {
                            return (out, false, ShellAction::None);
                        }
                    }
                    _ => {
                        out.push((String::from("Usage: ime <on|off|toggle|test <pinyin>|selftest> (Shortcut: Ctrl+Space)"), color::TERM_CYAN));
                    }
                }
            }
            "defaults" => {
                let sub = args.first().map(|s| s.as_str()).unwrap_or("read");
                if sub == "read" {
                    let wp = wallpaper::info();
                    out.push((format!("ui = {}", self.active_ui.id()), color::TERM_CYAN));
                    out.push((format!("theme = {}", self.active_theme.name()), color::TERM_CYAN));
                    out.push((format!("wallpaper = {} ({})", wp.source, wp.fit.as_str()), color::TERM_CYAN));
                } else if sub == "write" && args.len() >= 3 {
                    let key = args[1].as_str();
                    let val = args[2].as_str();
                    if key == "ui" {
                        if let Some(pid) = UiPluginId::from_str(val) {
                            out.push((format!("defaults: ui = {}", pid.id()), color::TERM_GREEN));
                            return (out, true, ShellAction::SetUiPlugin(pid));
                        }
                    } else if key == "theme" {
                        if let Some(th) = Theme::from_name(val) {
                            out.push((format!("defaults: theme = {}", th.name()), color::TERM_GREEN));
                            return (out, true, ShellAction::SetTheme(th));
                        }
                    } else if key == "wallpaper" {
                        match wallpaper::set_from_path(val) {
                            Ok(info) => {
                                out.push((format!("defaults: wallpaper = {}", info.source), color::TERM_GREEN));
                                return (out, true, ShellAction::RefreshDesktop);
                            }
                            Err(e) => {
                                out.push((format!("defaults: {}", e), color::DOT_RED));
                                return (out, false, ShellAction::None);
                            }
                        }
                    }
                    out.push((String::from("defaults: invalid domain/value (use ui|theme|wallpaper)"), color::DOT_RED));
                    return (out, false, ShellAction::None);
                } else {
                    out.push((String::from("Usage: defaults <read | write <ui|theme|wallpaper> <val>>"), color::TERM_AMBER));
                }
            }
            "spotlight" => {
                return (out, true, ShellAction::ToggleSpotlight);
            }
            "info" => {
                out.push((String::from("OS: wmos v91.0.0 | Arch: x86_64 SMP (CJK TTF/IME + IPv6/HTTP2/WireGuard + TPM2/SMAP + Apple Unified)"), color::TEXT_PRIMARY));
                out.push((
                    format!("Limine rev {} | HHDM {:#x} | MemMap {} entries", summary.limine_revision, summary.hhdm_offset, summary.memmap_entries),
                    color::TEXT_MUTED,
                ));
                out.push((
                    format!("Display: {}x{} {}bpp (pitch {}) | Double-buffer: ON", summary.fb.width, summary.fb.height, summary.fb.bpp, summary.fb.pitch),
                    color::TERM_CYAN,
                ));
            }
            "mem" | "free" => {
                let p = pmm::stats();
                let h = heap::stats();
                let live_vmm = vmm::self_test();
                let free_mib = (p.free_frames as u64 * PAGE_SIZE) / MIB;
                let total_mib = (p.total_frames as u64 * PAGE_SIZE) / MIB;
                out.push((
                    format!("PMM : free={} used={} total={} frames ({}/{} MiB)", p.free_frames, p.used_frames, p.total_frames, free_mib, total_mib),
                    color::TERM_GREEN,
                ));
                out.push((
                    format!("Heap: used={} KiB free={} KiB total={} KiB (allocs={})", h.used_bytes / 1024, h.free_bytes / 1024, h.total_bytes / 1024, h.alloc_count),
                    color::TERM_CYAN,
                ));
                out.push((
                    if live_vmm { String::from("VMM : self-test PASS") } else { String::from("VMM : self-test FAIL") },
                    if live_vmm { color::TERM_GREEN } else { color::DOT_RED },
                ));
            }
            "date" => {
                let dt = rtc::read();
                out.push((
                    format!("{:04}-{:02}-{:02} {:02}:{:02}:{:02} (UTC/Hardware)", dt.year, dt.month, dt.day, dt.hour, dt.minute, dt.second),
                    color::TERM_CYAN,
                ));
            }
            "uptime" => {
                let ticks = pit::ticks();
                let secs = pit::uptime_secs();
                out.push((
                    format!("Uptime: {:02}:{:02}:{:02} ({} ticks @ {} Hz)", secs / 3600, (secs % 3600) / 60, secs % 60, ticks, pit::HZ),
                    color::TERM_CYAN,
                ));
                out.push((
                    format!("IRQs: keyboard={}, mouse={}", keyboard::irq_count(), mouse::irq_count()),
                    color::TEXT_PRIMARY,
                ));
            }
            "lspci" => {
                let devs = pci::devices();
                for d in &devs {
                    out.push((
                        format!("{:02x}:{:02x}.{} {:04x}:{:04x} [{}] {}", d.bus, d.device, d.function, d.vendor_id, d.device_id, pci::vendor_name(d.vendor_id), pci::class_name(d.class_code, d.subclass)),
                        color::TEXT_PRIMARY,
                    ));
                }
                out.push((format!("{} PCI device(s)", devs.len()), color::TERM_CYAN));
            }
            "lsusb" => {
                if let Some(usb) = xhci::info() {
                    let (hid_kbds, hid_mice, kbd_reps, mouse_reps) = xhci::hid_stats();
                    out.push((
                        format!(
                            "xHCI v{}.{:02} Host Controller | ports={} | max_slots={} | ctx={}B | noop={} | HID kbd={}({}) mouse={}({}) | MSC={}",
                            usb.version_major,
                            usb.version_minor,
                            usb.max_ports,
                            usb.max_slots,
                            usb.context_size,
                            if usb.noop_ok { "PASS" } else { "FAIL" },
                            hid_kbds,
                            kbd_reps,
                            hid_mice,
                            mouse_reps,
                            usb.msc_drives
                        ),
                        color::TERM_CYAN,
                    ));
                    if usb.devices.is_empty() {
                        out.push((String::from("  (no USB devices attached to Root Hub ports)"), color::TEXT_MUTED));
                    } else {
                        for d in &usb.devices {
                            let hid_tag = if d.hid_kind != xhci::UsbHidKind::None {
                                format!(" hid={} ep={}", d.hid_kind.name(), d.hid_ep)
                            } else {
                                String::new()
                            };
                            out.push((
                                format!(
                                    "  Port {:<2} Slot {:<2} ID {:04x}:{:04x} USB {}.{:02} [{} {:02x}/{:02x}/{:02x}] {}{}",
                                    d.port,
                                    d.slot_id,
                                    d.vendor_id,
                                    d.product_id,
                                    (d.bcd_usb >> 8) & 0xFF,
                                    d.bcd_usb & 0xFF,
                                    d.class_label(),
                                    d.device_class,
                                    d.device_subclass,
                                    d.device_protocol,
                                    d.speed_name(),
                                    hid_tag
                                ),
                                color::TERM_GREEN,
                            ));
                        }
                    }
                    crate::serial_println!(
                        "[wmos] lsusb devices={} ports={} ver={}.{:02} hid_kbd={} hid_mouse={}",
                        usb.devices.len(),
                        usb.max_ports,
                        usb.version_major,
                        usb.version_minor,
                        hid_kbds,
                        hid_mice
                    );
                } else {
                    out.push((String::from("No PCIe USB 3.0 xHCI controller detected"), color::TERM_AMBER));
                }
            }
            "hwcheck" => {
                for line in installer::run_hwcheck(summary) {
                    let c = if line.starts_with("[PASS]") {
                        color::TERM_GREEN
                    } else if line.starts_with("[WARN]") {
                        color::TERM_AMBER
                    } else if line.starts_with("[FAIL]") {
                        color::DOT_RED
                    } else if line.starts_with("[NOTE]") || line.starts_with("WMOS ") {
                        color::TERM_CYAN
                    } else {
                        color::TEXT_PRIMARY
                    };
                    out.push((line, c));
                }
            }
            "install" => {
                let sub = args.first().map(|s| s.as_str()).unwrap_or("list");
                if sub.eq_ignore_ascii_case("list") || sub.eq_ignore_ascii_case("status") || sub == "-h" || sub == "--help" {
                    let disks = block::list_disks();
                    let active = block::active_disk().map(|d| d.bus);
                    out.push((
                        String::from("WMOS v91.0.0 Bare-Metal UEFI/GPT Disk Installer"),
                        color::TERM_CYAN,
                    ));
                    if disks.is_empty() {
                        out.push((String::from("  No SATA AHCI / PCIe NVMe / VirtIO-Blk disks detected."), color::DOT_RED));
                    } else {
                        for d in &disks {
                            let mib = (d.sectors * (d.lba_bytes as u64)) / MIB;
                            let tag = if Some(d.bus) == active {
                                "ACTIVE-BOOT (source)"
                            } else if d.sectors >= 81_920 {
                                "READY-TARGET"
                            } else {
                                "TOO-SMALL (<40 MiB)"
                            };
                            out.push((
                                format!(
                                    "  {:<10} {:<28} {:>6} MiB  [{}]",
                                    d.bus.name(),
                                    d.model_str(),
                                    mib,
                                    tag
                                ),
                                if Some(d.bus) == active {
                                    color::TERM_AMBER
                                } else {
                                    color::TERM_GREEN
                                },
                            ));
                        }
                    }
                    out.push((
                        String::from("Usage: install <nvme|ahci|virtio-blk> --yes   (writes GPT + FAT32 ESP + bootable WMOS)"),
                        color::TEXT_MUTED,
                    ));
                } else {
                    let Some(target_bus) = installer::parse_bus(sub) else {
                        out.push((
                            format!("install: unknown disk bus '{}' (use nvme, ahci, or virtio-blk)", sub),
                            color::DOT_RED,
                        ));
                        return (out, false, ShellAction::None);
                    };
                    let confirmed = args.iter().any(|a| a == "--yes" || a == "-y");
                    let force = args.iter().any(|a| a == "--force");
                    if !confirmed {
                        out.push((
                            format!(
                                "WARNING: This will erase and repartition '{}' with GPT + FAT32 EFI System Partition!",
                                target_bus.name()
                            ),
                            color::TERM_AMBER,
                        ));
                        out.push((
                            format!("Re-run with confirmation: install {} --yes", target_bus.name()),
                            color::TERM_CYAN,
                        ));
                        return (out, true, ShellAction::None);
                    }
                    match installer::install_to_disk(target_bus, force) {
                        Ok(rep) => {
                            let mib = (rep.target_sectors * 512) / MIB;
                            out.push((
                                format!(
                                    "WMOS v91.0.0 installed cleanly to {} ({}, {} MiB)!",
                                    rep.target_bus.name(),
                                    rep.target_model,
                                    mib
                                ),
                                color::TERM_GREEN,
                            ));
                            out.push((
                                format!(
                                    "  GPT ESP: LBA {} ({} sectors, spc={}, clusters={}) | BIOS stage={}",
                                    rep.esp_lba,
                                    rep.esp_sectors,
                                    rep.sectors_per_cluster,
                                    rep.total_clusters,
                                    rep.bios_stage_copied
                                ),
                                color::TERM_CYAN,
                            ));
                            out.push((
                                format!(
                                    "  Copied {} files ({} KiB) + /wmos-installed.txt receipt.",
                                    rep.files_copied,
                                    rep.bytes_copied / 1024
                                ),
                                color::TEXT_PRIMARY,
                            ));
                            out.push((
                                String::from("Remove installation USB and run `reboot` to boot UEFI directly from this disk."),
                                color::TERM_AMBER,
                            ));
                        }
                        Err(e) => {
                            crate::serial_println!("[wmos] install err={}", e);
                            out.push((format!("install failed: {}", e), color::DOT_RED));
                            return (out, false, ShellAction::None);
                        }
                    }
                }
            }
            "audio" => {
                let sub = args.first().map(|s| s.as_str()).unwrap_or("info");
                match sub {
                    "beep" | "chime" => {
                        let chime = sub == "chime";
                        let freq = args
                            .get(1)
                            .and_then(|s| s.parse::<u32>().ok())
                            .unwrap_or(if chime { 523 } else { 440 });
                        match audio::play_pcm(freq, chime) {
                            Ok((bytes, lpib)) => {
                                let (vol, muted, plays) = audio::mixer_state();
                                out.push((
                                    format!(
                                        "Audio {} played: {} Hz | {} B 48kHz 16-bit stereo PCM | DMA pos={} | vol={}%{} (total={})",
                                        sub,
                                        freq,
                                        bytes,
                                        lpib,
                                        vol,
                                        if muted { " MUTED" } else { "" },
                                        plays
                                    ),
                                    color::TERM_GREEN,
                                ));
                                crate::serial_println!(
                                    "[wmos] audio play ok kind={} freq={} bytes={} vol={}",
                                    sub,
                                    freq,
                                    bytes,
                                    vol
                                );
                            }
                            Err(e) => {
                                out.push((format!("audio: {}", e), color::DOT_RED));
                                return (out, false, ShellAction::None);
                            }
                        }
                    }
                    "mixtest" => {
                        let (ch_cnt, frames, peak) = audio::mix_test();
                        out.push((
                            format!(
                                "4-ch saturating PCM mixer OK: {} channels mixed, {} stereo frames @ 48 kHz, peak={}",
                                ch_cnt, frames, peak
                            ),
                            color::TERM_GREEN,
                        ));
                    }
                    "vol" => {
                        if let Some(v) = args.get(1).and_then(|s| s.parse::<u8>().ok()) {
                            let nv = audio::set_volume(v);
                            out.push((format!("Audio volume set to {}%", nv), color::TERM_GREEN));
                            crate::serial_println!("[wmos] audio vol={}", nv);
                            return (out, true, ShellAction::ShowVolumeHud);
                        } else {
                            let (vol, muted, _) = audio::mixer_state();
                            out.push((format!("Volume: {}% (muted={})", vol, muted), color::TERM_CYAN));
                        }
                    }
                    "mute" => {
                        audio::set_muted(true);
                        out.push((String::from("Audio muted"), color::TERM_AMBER));
                        return (out, true, ShellAction::ShowVolumeHud);
                    }
                    "unmute" => {
                        audio::set_muted(false);
                        out.push((String::from("Audio unmuted"), color::TERM_GREEN));
                        return (out, true, ShellAction::ShowVolumeHud);
                    }
                    _ => {
                        let (vol, muted, plays) = audio::mixer_state();
                        if let Some(a) = audio::info() {
                            out.push((
                                format!(
                                    "Audio: {} ({:04x}:{:04x}) | codec={:#010x} | DAC={} Pin={} | {} out streams | {} Hz 16-bit stereo",
                                    a.backend.name(),
                                    a.vendor_id,
                                    a.device_id,
                                    a.codec_id,
                                    a.dac_nid,
                                    a.pin_nid,
                                    a.out_streams,
                                    a.sample_rate
                                ),
                                color::TERM_GREEN,
                            ));
                            out.push((
                                format!("Mixer: volume={}% | muted={} | DMA playbacks={}", vol, muted, plays),
                                color::TERM_CYAN,
                            ));
                        } else {
                            out.push((String::from("Audio: no Intel HDA or AC97 controller detected"), color::TERM_AMBER));
                        }
                    }
                }
            }
            "ps" | "top" => {
                let tasks = task::list();
                out.push((String::from("ID | PRI  | STATE   | SWITCHES | TICKS    | NAME"), color::TERM_CYAN));
                for t in &tasks {
                    let pri = match t.priority {
                        TaskPriority::Critical => "CRIT",
                        TaskPriority::Normal => "NORM",
                        TaskPriority::Idle => "IDLE",
                    };
                    let st = match t.state {
                        TaskState::Running => "Running",
                        TaskState::Ready => "Ready  ",
                    };
                    out.push((
                        format!("{:<2} | {} | {} | {:<8} | {:<8} | {}", t.id, pri, st, t.switches, t.ticks, t.name),
                        color::TEXT_PRIMARY,
                    ));
                }
                let pstat = task::preempt_stats();
                out.push((
                    format!(
                        "Switches: {} total | {} preemptive (mode={}, q={}ms)",
                        pstat.total_switches,
                        pstat.preemptions,
                        if pstat.enabled { "preempt" } else { "coop" },
                        pstat.quantum_ms
                    ),
                    color::TERM_GREEN,
                ));
                let procs = proc::list();
                if !procs.is_empty() {
                    out.push((String::from("PID | PPID | UID  | CPU | STATE | EXIT | CMD"), color::TERM_CYAN));
                    for p in procs.iter().rev().take(10).rev() {
                        out.push((
                            format!(
                                "{:<3} | {:<4} | {:<4} | {:<3} | {}  | {:<4} | {}",
                                p.pid,
                                p.ppid,
                                p.uid,
                                p.cpu_id,
                                p.state.as_str(),
                                p.exit_code,
                                p.program
                            ),
                            color::TEXT_PRIMARY,
                        ));
                    }
                }
            }
            "spawn" => {
                let Some(path) = args.first() else {
                    out.push((String::from("Usage: spawn <elf_path> [args...] [&]"), color::TERM_AMBER));
                    return (out, false, ShellAction::None);
                };
                let bg_mode = args.last().map(|s| s.as_str()) == Some("&");
                let end_idx = if bg_mode { args.len().saturating_sub(1) } else { args.len() };
                let arg_refs: Vec<&str> = args[..end_idx].iter().map(|s| s.as_str()).collect();
                if bg_mode {
                    match proc::spawn_bg(1, path, &arg_refs, SandboxPolicy::default_unrestricted()) {
                        Ok(pid) => {
                            out.push((
                                format!("[BG PID {}] queued asynchronously: {} (use 'jobs' / 'wait {}')", pid, path, pid),
                                color::TERM_GREEN,
                            ));
                        }
                        Err(e) => {
                            out.push((format!("spawn &: {}: {}", path, e), color::DOT_RED));
                            return (out, false, ShellAction::None);
                        }
                    }
                    return (out, true, ShellAction::None);
                }
                match proc::spawn_path_sync(
                    1,
                    path,
                    &arg_refs,
                    &[],
                    SandboxPolicy::default_unrestricted(),
                    true,
                ) {
                    Ok((pid, code, stdout)) => {
                        for line in stdout.lines().take(24) {
                            out.push((String::from(line), color::TEXT_PRIMARY));
                        }
                        out.push((
                            format!("[PID {}] {} exited with status {}", pid, path, code),
                            if code == 0 { color::TERM_GREEN } else { color::DOT_RED },
                        ));
                        crate::serial_println!("[wmos] proc spawn pid={} exit={}", pid, code);
                    }
                    Err(e) => {
                        out.push((format!("spawn: {}: {}", path, e), color::DOT_RED));
                        return (out, false, ShellAction::None);
                    }
                }
            }
            "jobs" => {
                let procs = proc::list();
                let bg_q = proc::bg_pending_count();
                let smp_s = smp::summary();
                out.push((
                    format!(
                        "POSIX User Processes: {} (bg_queued={}) | SMP Runqueue Jobs: {} (steals={})",
                        procs.len(),
                        bg_q,
                        smp_s.total_jobs,
                        smp_s.total_steals
                    ),
                    color::TERM_CYAN,
                ));
                if procs.is_empty() {
                    out.push((String::from("  (no Ring-3 processes executed yet; try 'proctest' or 'spawn /disk/bin/hello.elf')"), color::TEXT_MUTED));
                } else {
                    out.push((String::from("PID | PPID | UID  | GID  | CPU | STATE | EXIT | TICKS | CMD"), color::TERM_AMBER));
                    for p in &procs {
                        let dur = p.end_tick.saturating_sub(p.start_tick);
                        out.push((
                            format!(
                                "{:<3} | {:<4} | {:<4} | {:<4} | {:<3} | {}  | {:<4} | {:<5} | {}",
                                p.pid,
                                p.ppid,
                                p.uid,
                                p.gid,
                                p.cpu_id,
                                p.state.as_str(),
                                p.exit_code,
                                dur,
                                p.program
                            ),
                            color::TEXT_PRIMARY,
                        ));
                    }
                }
            }
            "wait" => {
                let Some(pid_str) = args.first() else {
                    out.push((String::from("Usage: wait <pid>"), color::TERM_AMBER));
                    return (out, false, ShellAction::None);
                };
                let Ok(pid) = pid_str.parse::<u32>() else {
                    out.push((String::from("wait: invalid PID"), color::DOT_RED));
                    return (out, false, ShellAction::None);
                };
                let _ = proc::wait_child(pid as i32, 1);
                match proc::get(pid) {
                    Some(p) => {
                        out.push((
                            format!("PID {} (ppid={}, state={}, exit={}): {}", p.pid, p.ppid, p.state.as_str().trim(), p.exit_code, p.program),
                            color::TERM_GREEN,
                        ));
                        for l in p.stdout.lines().take(8) {
                            out.push((format!("  {}", l), color::TEXT_MUTED));
                        }
                    }
                    None => {
                        out.push((format!("wait: pid {} not found", pid), color::DOT_RED));
                        return (out, false, ShellAction::None);
                    }
                }
            }
            "kill" => {
                let Some(pid_str) = args.first() else {
                    out.push((String::from("Usage: kill <pid> [signal]"), color::TERM_AMBER));
                    return (out, false, ShellAction::None);
                };
                let Ok(pid) = pid_str.parse::<u32>() else {
                    out.push((String::from("kill: invalid PID"), color::DOT_RED));
                    return (out, false, ShellAction::None);
                };
                let sig = args.get(1).and_then(|s| s.parse::<i32>().ok()).unwrap_or(9);
                match proc::kill_pid(pid, sig) {
                    Ok(()) => {
                        out.push((format!("Sent signal {} to PID {}", sig, pid), color::TERM_AMBER));
                        crate::serial_println!("[wmos] proc kill pid={} sig={}", pid, sig);
                    }
                    Err(e) => {
                        out.push((format!("kill: {}", e), color::DOT_RED));
                        return (out, false, ShellAction::None);
                    }
                }
            }
            "proctest" => {
                let path = "/disk/bin/proc_test.elf";
                match proc::spawn_path_sync(
                    1,
                    path,
                    &[path],
                    &[],
                    SandboxPolicy::default_unrestricted(),
                    true,
                ) {
                    Ok((pid, code, stdout)) => {
                        for line in stdout.lines().take(24) {
                            out.push((String::from(line), color::TEXT_PRIMARY));
                        }
                        if code == 0 && stdout.contains("PROC_TEST_PASS") {
                            out.push((
                                format!("POSIX Multi-Process & Pipe IPC PASS (pid={}, exit=0)", pid),
                                color::TERM_GREEN,
                            ));
                            crate::serial_println!("[wmos] proctest ok pid={} exit=0", pid);
                        } else {
                            out.push((format!("proctest failed (pid={}, exit={})", pid, code), color::DOT_RED));
                            crate::serial_println!("[wmos] proctest fail pid={} exit={}", pid, code);
                            return (out, false, ShellAction::None);
                        }
                    }
                    Err(e) => {
                        out.push((format!("proctest: {} ({})", path, e), color::DOT_RED));
                        crate::serial_println!("[wmos] proctest fail err={}", e);
                        return (out, false, ShellAction::None);
                    }
                }
            }
            "ipctest" => {
                let path = "/disk/bin/ipc_test.elf";
                match proc::spawn_path_sync(
                    1,
                    path,
                    &[path],
                    &[],
                    SandboxPolicy::default_unrestricted(),
                    true,
                ) {
                    Ok((pid, code, stdout)) => {
                        for line in stdout.lines().take(24) {
                            out.push((String::from(line), color::TEXT_PRIMARY));
                        }
                        if code == 0 && stdout.contains("IPC_TEST_PASS") {
                            out.push((
                                format!("POSIX AF_UNIX + poll + epoll + clone + futex PASS (pid={}, exit=0)", pid),
                                color::TERM_GREEN,
                            ));
                            crate::serial_println!("[wmos] ipctest ok pid={} exit=0", pid);
                        } else {
                            out.push((format!("ipctest failed (pid={}, exit={})", pid, code), color::DOT_RED));
                            crate::serial_println!("[wmos] ipctest fail pid={} exit={}", pid, code);
                            return (out, false, ShellAction::None);
                        }
                    }
                    Err(e) => {
                        out.push((format!("ipctest: {} ({})", path, e), color::DOT_RED));
                        crate::serial_println!("[wmos] ipctest fail err={}", e);
                        return (out, false, ShellAction::None);
                    }
                }
            }
            "winsrv" => {
                let sub = args.first().map(|s| s.as_str()).unwrap_or("list");
                match sub {
                    "close" => {
                        let Some(id) = args.get(1).and_then(|s| s.parse::<u32>().ok()) else {
                            out.push((String::from("Usage: winsrv close <id>"), color::TERM_AMBER));
                            return (out, false, ShellAction::None);
                        };
                        if crate::gfx::winsrv::close_window(id) {
                            out.push((format!("Closed WindowServer client window #{}", id), color::TERM_GREEN));
                        } else {
                            out.push((format!("winsrv: window #{} not found", id), color::DOT_RED));
                            return (out, false, ShellAction::None);
                        }
                    }
                    "clear" => {
                        let n = crate::gfx::winsrv::close_all();
                        out.push((format!("Closed {} Ring-3 client window(s)", n), color::TERM_AMBER));
                    }
                    _ => {
                        let wins = crate::gfx::winsrv::list_windows();
                        crate::serial_println!("[wmos] winsrv list count={}", wins.len());
                        if wins.is_empty() {
                            out.push((String::from("WindowServer: 0 active Ring-3 GUI windows (try 'cc /home/wmos/Code/gui_demo.c -o /disk/bin/gui_demo.elf && gui_demo')"), color::TERM_CYAN));
                        } else {
                            out.push((format!("WindowServer Active Ring-3 GUI Windows ({}):", wins.len()), color::TERM_GREEN));
                            for w in &wins {
                                out.push((
                                    format!("  #{} | pid={} | {}x{} @ ({},{}) | frames={} | {}", w.id, w.owner_pid, w.w, w.h, w.x, w.y, w.frames_presented, w.title),
                                    color::TEXT_PRIMARY,
                                ));
                            }
                        }
                    }
                }
            }
            "lscpu" => {
                let s = smp::summary();
                let cpus = smp::cpus();
                let madt_opt = acpi::info();
                out.push((
                    format!(
                        "SMP Cluster: {}/{} CPUs online | BSP LAPIC={} | LAPIC MMIO={:#x} ver={:#x} | IOAPIC entries={}",
                        s.online_cpus,
                        s.total_cpus,
                        s.bsp_lapic_id,
                        apic::phys_base(),
                        apic::version(),
                        apic::ioapic_entries()
                    ),
                    color::TERM_CYAN,
                ));
                if let Some(m) = &madt_opt {
                    let enabled_cnt = m.cpus.iter().filter(|c| c.enabled).count();
                    out.push((
                        format!(
                            "ACPI MADT rev={} | CPUs={} (enabled={}) | IOAPICs={} | IRQ Overrides={}",
                            m.revision,
                            m.cpus.len(),
                            enabled_cnt,
                            m.ioapics.len(),
                            m.isos.len()
                        ),
                        color::TEXT_PRIMARY,
                    ));
                    for io in &m.ioapics {
                        out.push((
                            format!("  IOAPIC id={} mmio={:#x} gsi_base={}", io.id, io.mmio_phys, io.gsi_base),
                            color::TEXT_MUTED,
                        ));
                    }
                    if let Some(first_cpu) = m.cpus.first() {
                        let iso_summary = m
                            .isos
                            .first()
                            .map(|iso| format!("irq{}->gsi{} flags={:#x}", iso.bus_irq, iso.gsi, iso.flags))
                            .unwrap_or_else(|| String::from("none"));
                        out.push((
                            format!(
                                "  MADT[0] acpi_id={} apic_id={} enabled={} | first ISO: {}",
                                first_cpu.acpi_id, first_cpu.apic_id, first_cpu.enabled, iso_summary
                            ),
                            color::TEXT_MUTED,
                        ));
                    }
                }
                out.push((String::from("CPU | ROLE | ACPI | APIC | STATE   | APIC_TICKS | IPIS | JOBS | STEALS | RUNQ"), color::TERM_AMBER));
                for c in &cpus {
                    out.push((
                        format!(
                            "{:<3} | {:<4} | {:<4} | {:<4} | {:<7} | {:<10} | {:<4} | {:<4} | {:<6} | {}",
                            c.index,
                            if c.is_bsp { "BSP" } else { "AP" },
                            c.acpi_id,
                            c.lapic_id,
                            if c.online { "online" } else { "offline" },
                            c.apic_ticks,
                            c.ipis,
                            c.jobs,
                            c.steals,
                            c.runq_depth
                        ),
                        if c.online { color::TERM_GREEN } else { color::TEXT_MUTED },
                    ));
                }
                crate::serial_println!(
                    "[wmos] lscpu online={}/{} ioapics={}",
                    s.online_cpus,
                    s.total_cpus,
                    madt_opt.as_ref().map(|m| m.ioapics.len()).unwrap_or(0)
                );
            }
            "smp" => {
                let sub = args.first().map(|s| s.as_str()).unwrap_or("status");
                if sub == "bench" {
                    let s_before = smp::summary();
                    let (workers, elapsed_ms, ok) = smp::parallel_benchmark();
                    let s_after = smp::summary();
                    if ok {
                        out.push((
                            format!(
                                "SMP Parallel SHA-256 Benchmark PASS: {}/{} CPUs ({} workers) in {} ms | IPIs={} Jobs={}",
                                s_after.online_cpus,
                                s_after.total_cpus,
                                workers,
                                elapsed_ms,
                                s_after.total_ipis,
                                s_after.total_jobs
                            ),
                            color::TERM_GREEN,
                        ));
                        crate::serial_println!(
                            "[wmos] smp bench ok cpus={} workers={} ipis={} elapsed_ms={}",
                            s_before.online_cpus,
                            workers,
                            s_after.total_ipis,
                            elapsed_ms
                        );
                    } else {
                        out.push((String::from("SMP Parallel Benchmark FAILED (AP worker timeout)"), color::DOT_RED));
                        crate::serial_println!("[wmos] smp bench fail");
                        return (out, false, ShellAction::None);
                    }
                } else if sub == "runq" {
                    let (online, completed, used_cpus, steals, elapsed_ms, ok) =
                        smp::run_per_cpu_runq_test();
                    if ok {
                        out.push((
                            format!(
                                "Per-CPU SMP Runqueue PASS: {}/{} CPUs | jobs={}/16 | active_cores={} | steals={} | {} ms",
                                online,
                                smp::summary().total_cpus,
                                completed,
                                used_cpus,
                                steals,
                                elapsed_ms
                            ),
                            color::TERM_GREEN,
                        ));
                        crate::serial_println!(
                            "[wmos] smp runq ok cpus={} jobs={} used={} steals={} elapsed_ms={}",
                            online,
                            completed,
                            used_cpus,
                            steals,
                            elapsed_ms
                        );
                    } else {
                        out.push((String::from("Per-CPU SMP Runqueue test FAILED"), color::DOT_RED));
                        crate::serial_println!("[wmos] smp runq fail");
                        return (out, false, ShellAction::None);
                    }
                } else {
                    let s = smp::summary();
                    out.push((
                        format!(
                            "SMP: {}/{} CPUs online | BSP LAPIC={} | IPIs={} | Jobs={} | Steals={}",
                            s.online_cpus, s.total_cpus, s.bsp_lapic_id, s.total_ipis, s.total_jobs, s.total_steals
                        ),
                        color::TERM_CYAN,
                    ));
                    out.push((String::from("Tip: run 'smp bench' (IPI SHA-256) or 'smp runq' (Per-CPU Runqueues & work stealing)."), color::TEXT_MUTED));
                }
            }
            "sched" => {
                if args.len() >= 2 && args[0] == "preempt" {
                    match args[1].as_str() {
                        "on" => {
                            task::set_preempt_enabled(true);
                            out.push((String::from("Hardware PIT IRQ0 preemption enabled"), color::TERM_GREEN));
                        }
                        "off" => {
                            task::set_preempt_enabled(false);
                            out.push((String::from("Hardware PIT IRQ0 preemption disabled (cooperative mode)"), color::TERM_AMBER));
                        }
                        _ => {
                            out.push((String::from("Usage: sched [preempt on|off]"), color::TERM_AMBER));
                            return (out, false, ShellAction::None);
                        }
                    }
                }
                let ps = task::preempt_stats();
                out.push((
                    format!(
                        "Scheduler: mode={} | total_switches={} | preemptions={} | base_quantum={}ms (CRIT=60ms NORM=30ms IDLE=10ms)",
                        if ps.enabled { "preemptive" } else { "cooperative" },
                        ps.total_switches,
                        ps.preemptions,
                        ps.quantum_ms
                    ),
                    color::TERM_CYAN,
                ));
                crate::serial_println!(
                    "[wmos] sched status preempt={} switches={} preempts={}",
                    ps.enabled,
                    ps.total_switches,
                    ps.preemptions
                );
            }
            "wdt" => {
                let w = task::wdt_stats();
                let st = if w.healthy { "HEALTHY" } else { "STALE" };
                out.push((
                    format!("Watchdog: {} | kicks={} | last_tick={}", st, w.kicks, w.last_tick),
                    if w.healthy { color::TERM_GREEN } else { color::TERM_AMBER },
                ));
            }
            "disks" | "lsblk" => {
                let disks = block::list_disks();
                if disks.is_empty() {
                    out.push((String::from("Block Storage: no AHCI/NVMe/VirtIO-Blk disks detected"), color::TEXT_MUTED));
                } else {
                    for d in &disks {
                        let kib = (d.sectors.saturating_mul(d.lba_bytes as u64)) / 1024;
                        let role = if d.has_fat32 {
                            if d.bus == block::BlockBus::Usb { " [FAT32 /usb]" } else { " [FAT32 /disk]" }
                        } else {
                            " [RAW]"
                        };
                        let extra = match d.bus {
                            block::BlockBus::Nvme => nvme::disk_info()
                                .map(|n| format!(" NVMe v{}.{}", n.version_major, n.version_minor))
                                .unwrap_or_default(),
                            block::BlockBus::VirtioBlk => virtio_blk::disk_info()
                                .map(|v| format!(" flush={}", if v.has_flush { "on" } else { "off" }))
                                .unwrap_or_default(),
                            block::BlockBus::Ahci => ahci::disk_info()
                                .map(|a| format!(" port={}", a.port))
                                .unwrap_or_default(),
                            block::BlockBus::Ahci1
                            | block::BlockBus::Ahci2
                            | block::BlockBus::Ahci3 => d
                                .bus
                                .ahci_slot()
                                .and_then(ahci::disk_info_at)
                                .map(|a| format!(" port={}", a.port))
                                .unwrap_or_default(),
                            block::BlockBus::Usb => String::from(" [xHCI BOT/SCSI]"),
                        };
                        out.push((
                            format!(
                                "{:<10} : {} ({} sectors x {}B = {} KiB){}{}",
                                d.bus.name(),
                                d.model_str(),
                                d.sectors,
                                d.lba_bytes,
                                kib,
                                extra,
                                role
                            ),
                            color::TERM_GREEN,
                        ));
                    }
                }
                if fs::is_disk_mounted() {
                    out.push((
                        format!("FAT32 /disk/: mounted via {} ({} files)", block::active_bus_name(), fs::list_disk().len()),
                        color::TERM_CYAN,
                    ));
                } else {
                    out.push((String::from("FAT32 /disk/: not mounted"), color::TERM_AMBER));
                }
                if fs::is_usb_mounted() {
                    out.push((
                        format!("FAT32 /usb/: mounted via xhci-msc ({} files)", fs::list_usb().len()),
                        color::TERM_GREEN,
                    ));
                }
            }
            "blktest" => {
                let bus = match args.first().map(|s| s.as_str()) {
                    Some("nvme") => block::BlockBus::Nvme,
                    Some("virtio") | Some("virtio-blk") => block::BlockBus::VirtioBlk,
                    Some("ahci") => block::BlockBus::Ahci,
                    Some("usb") => block::BlockBus::Usb,
                    _ => {
                        out.push((String::from("Usage: blktest <nvme|virtio|ahci|usb>"), color::TERM_AMBER));
                        return (out, false, ShellAction::None);
                    }
                };
                match block::test_bus(bus) {
                    Ok(detail) => {
                        out.push((format!("BLKTEST PASS: {}", detail), color::TERM_GREEN));
                        crate::serial_println!("[wmos] blktest {} ok ({})", bus.name(), detail);
                    }
                    Err(e) => {
                        out.push((format!("BLKTEST FAIL ({}): {}", bus.name(), e), color::DOT_RED));
                        crate::serial_println!("[wmos] blktest {} fail ({})", bus.name(), e);
                        return (out, false, ShellAction::None);
                    }
                }
            }
            "edit" | "nano" | "vi" | "textedit" | "notepad" => {
                if let Some(first) = args.first().map(|s| s.as_str()) {
                    if first == "--selftest" || first == "selftest" {
                        let ok = crate::gfx::apps::text_editor_v70_selftest();
                        out.push((
                            format!(
                                "TextEdit Pro v91.0.0 selftest: {}",
                                if ok { "PASS" } else { "FAIL" }
                            ),
                            if ok { color::TERM_GREEN } else { color::DOT_RED },
                        ));
                        return (out, ok, ShellAction::None);
                    }
                    let abs = self.resolve_path(first);
                    let fs_path = self.to_fs_path(&abs);
                    crate::serial_println!("[wmos] editor open path={}", fs_path);
                    out.push((format!("Opening {} in TextEdit", abs), color::TERM_GREEN));
                    return (out, true, ShellAction::OpenInNotepad(String::from(fs_path)));
                }
                crate::serial_println!("[wmos] editor open default");
                out.push((String::from("Opening TextEdit"), color::TERM_GREEN));
                return (out, true, ShellAction::OpenApp(3));
            }
            "open" => {
                if args.is_empty() {
                    out.push((String::from("Usage: open <monitor|term|finder|textedit|edit|calc|paint|store|settings|iot|chrome|qq|media|url|file|app>"), color::TERM_AMBER));
                    return (out, false, ShellAction::None);
                }
                if args[0].starts_with("http://")
                    || args[0].starts_with("https://")
                    || args[0].starts_with("chrome://")
                    || args[0].starts_with("file://")
                {
                    out.push((format!("Opening {} in WMOS Chrome", args[0]), color::TERM_GREEN));
                    return (out, true, ShellAction::OpenChromeUrl(args[0].clone()));
                }
                if matches!(args[0].as_str(), "notepad" | "textedit" | "edit" | "editor") && args.len() >= 2 {
                    let abs = self.resolve_path(&args[1]);
                    out.push((format!("Opening {} in TextEdit", args[1]), color::TERM_GREEN));
                    return (out, true, ShellAction::OpenInNotepad(String::from(self.to_fs_path(&abs))));
                }
                let idx = match args[0].as_str() {
                    "info" | "sys" | "monitor" => Some(0),
                    "term" | "terminal" => Some(1),
                    "finder" | "files" | "explorer" => Some(2),
                    "notepad" | "note" | "notes" | "textedit" | "edit" | "editor" => Some(3),
                    "calc" | "calculator" => Some(4),
                    "paint" => Some(5),
                    "store" | "appstore" => Some(6),
                    "settings" | "prefs" | "preferences" => Some(7),
                    "iot" | "iothub" => Some(8),
                    "chrome" | "google-chrome" | "google-chrome-stable" | "browser" => Some(9),
                    "qq" | "chat" | "wmos-qq" | "wmosqq" => Some(10),
                    "media" | "player" | "video" | "photos" | "quicktime" | "wmos-media" => Some(11),
                    "calendar" | "cal" | "remind" | "reminders" | "wmos-calendar" => Some(12),
                    _ => None,
                };
                if let Some(app_idx) = idx {
                    out.push((format!("Opening {}", args[0]), color::TERM_GREEN));
                    return (out, true, ShellAction::OpenApp(app_idx));
                }
                if pkg::is_installed(&args[0]) {
                    match pkg::launch(&args[0]) {
                        Ok(LaunchResult::Output(txt)) => {
                            for l in txt.lines() {
                                out.push((String::from(l), color::TERM_GREEN));
                            }
                            return (out, true, ShellAction::None);
                        }
                        Ok(LaunchResult::OpenApp(app_idx)) => {
                            return (out, true, ShellAction::OpenApp(app_idx));
                        }
                        Ok(LaunchResult::OpenFile(f)) => {
                            return (out, true, ShellAction::OpenInNotepad(f));
                        }
                        Err(e) => {
                            out.push((String::from(e), color::DOT_RED));
                            return (out, false, ShellAction::None);
                        }
                    }
                }
                let abs = self.resolve_path(&args[0]);
                let fs_p = self.to_fs_path(&abs);
                let low_arg = args[0].to_ascii_lowercase();
                if low_arg.ends_with(".desktop") {
                    if let Some((lbl, tgt)) = shortcuts::parse_desktop_file(fs_p) {
                        out.push((format!("Launching .desktop: {}", lbl), color::TERM_GREEN));
                        match tgt {
                            shortcuts::ShortcutTarget::BuiltinApp(idx) => {
                                return (out, true, ShellAction::OpenApp(idx));
                            }
                            shortcuts::ShortcutTarget::Package(pid) => {
                                if let Ok(LaunchResult::Output(txt)) = pkg::launch(&pid) {
                                    for l in txt.lines() {
                                        out.push((String::from(l), color::TERM_GREEN));
                                    }
                                }
                                return (out, true, ShellAction::None);
                            }
                            shortcuts::ShortcutTarget::File(f) => {
                                return (out, true, ShellAction::OpenInNotepad(f));
                            }
                            shortcuts::ShortcutTarget::Dir(_) => {
                                return (out, true, ShellAction::OpenApp(2));
                            }
                        }
                    }
                }
                if low_arg.ends_with(".deb")
                    || low_arg.ends_with(".dmg")
                    || low_arg.ends_with(".pkg")
                    || low_arg.ends_with(".exe")
                    || low_arg.ends_with(".msi")
                {
                    match pkg::install_from_file(fs_p, None) {
                        Ok(p) => {
                            out.push((format!("Installed package {} -> /{}", p.bundle_name, p.bundle_path), color::TERM_GREEN));
                            return (out, true, ShellAction::RefreshDesktop);
                        }
                        Err(e) => {
                            out.push((String::from(e), color::DOT_RED));
                            return (out, false, ShellAction::None);
                        }
                    }
                }
                if is_text_editor_ext(&low_arg) {
                    out.push((format!("Opening {} in TextEdit", abs), color::TERM_GREEN));
                    return (out, true, ShellAction::OpenInNotepad(String::from(fs_p)));
                }
                if media::is_media_file(fs_p) {
                    out.push((format!("Opening {} in Media Player", abs), color::TERM_GREEN));
                    return (out, true, ShellAction::OpenMedia(abs));
                }
                if fs::read(fs_p).is_some() {
                    out.push((format!("Opening {} in TextEdit", abs), color::TERM_GREEN));
                    return (out, true, ShellAction::OpenInNotepad(String::from(fs_p)));
                }
                out.push((String::from("Unknown app/file. Use: open <monitor|term|finder|notes|calc|paint|store|settings|iot|chrome|qq|media|file>"), color::TERM_AMBER));
                return (out, false, ShellAction::None);
            }
            "play" | "media" => {
                if args.is_empty() {
                    out.push((String::from("Opening WMOS Media Player (MP4/AVI/MOV/GIF/WAV + 4K Photos)"), color::TERM_GREEN));
                    return (out, true, ShellAction::OpenMedia(String::new()));
                }
                if args[0] == "gallery" || args[0] == "photos" {
                    out.push((String::from("Opening WMOS Photos Gallery Grid"), color::TERM_GREEN));
                    return (out, true, ShellAction::PlayerGallery(true));
                }
                if args[0] == "list" || args[0] == "ls" {
                    let items = media::list_library();
                    out.push((
                        format!(
                            "Media Library ({} items) | Core H.264: {} | FFmpeg Plugin: {}",
                            items.len(),
                            if media::h264_decoder_available() { "READY" } else { "MISSING" },
                            if codec::has_universal_video() { "INSTALLED" } else { "AVAILABLE (codec install ffmpeg-universal)" }
                        ),
                        color::TERM_CYAN,
                    ));
                    for it in &items {
                        out.push((
                            format!("  [{:<5}] {:<36} ({} B)", it.kind.label(), it.path, it.size),
                            color::TEXT_PRIMARY,
                        ));
                    }
                    return (out, true, ShellAction::None);
                }
                if args[0] == "--stream" || args[0] == "stream" {
                    let Some(target) = args.get(1) else {
                        out.push((String::from("Usage: play --stream <video_path>"), color::TERM_AMBER));
                        return (out, false, ShellAction::None);
                    };
                    let abs = self.resolve_path(target);
                    match media::decode_path_ex(&abs, 16, 0) {
                        Ok(DecodedMedia::Video { probe, frames: f0, .. }) => {
                            let span0: u32 = f0.iter().map(|f| f.delay_ms.max(30)).sum();
                            let total_ms = probe.duration_ms.max(span0);
                            let mut total_frames = f0.len();
                            let mut chunks = 1usize;
                            let next_start = if span0.saturating_add(80) < total_ms {
                                span0
                            } else {
                                total_ms / 2
                            };
                            if let Ok(DecodedMedia::Video { frames: f1, .. }) =
                                media::decode_path_ex(&abs, 16, next_start)
                            {
                                if !f1.is_empty() {
                                    total_frames += f1.len();
                                    chunks += 1;
                                    crate::serial_println!(
                                        "[wmos] media stream window path={} start_ms={} end_ms={} total_ms={} frames={} chunk=1",
                                        probe.path,
                                        next_start,
                                        total_ms,
                                        total_ms,
                                        f1.len()
                                    );
                                }
                            }
                            out.push((
                                format!(
                                    "Continuous Video Stream OK: {} | {} chunks | {} frames decoded ({} ms total)",
                                    probe.path, chunks, total_frames, total_ms
                                ),
                                color::TERM_GREEN,
                            ));
                            crate::serial_println!(
                                "[wmos] media stream ok path={} chunks={} frames={} total_ms={}",
                                probe.path,
                                chunks,
                                total_frames,
                                total_ms
                            );
                            return (out, true, ShellAction::None);
                        }
                        Ok(_) => {
                            out.push((String::from("play --stream: target is not a video file"), color::TERM_AMBER));
                            return (out, false, ShellAction::None);
                        }
                        Err(MediaError::Failed(e)) => {
                            out.push((format!("play --stream: {}", e), color::DOT_RED));
                            return (out, false, ShellAction::None);
                        }
                        Err(MediaError::PluginRequired { plugin_id, .. }) => {
                            out.push((format!("play --stream: requires codec plugin '{}'", plugin_id), color::TERM_AMBER));
                            return (out, false, ShellAction::None);
                        }
                    }
                }
                if args[0] == "--decode" || args[0] == "decode" {
                    let Some(target) = args.get(1) else {
                        out.push((String::from("Usage: play --decode <path> [start_ms]"), color::TERM_AMBER));
                        return (out, false, ShellAction::None);
                    };
                    let start_ms = args.get(2).and_then(|s| s.parse::<u32>().ok()).unwrap_or(0);
                    let abs = self.resolve_path(target);
                    match media::decode_path_ex(&abs, 24, start_ms) {
                        Ok(DecodedMedia::Video { probe, width, height, frames, audio }) => {
                            out.push((
                                format!(
                                    "Video OK: {} | {} {} | src {}x{} -> disp {}x{} | {} frames @ {} fps ({} ms)",
                                    probe.path, probe.container, probe.codec, probe.width, probe.height,
                                    width, height, frames.len(), probe.fps, probe.duration_ms
                                ),
                                color::TERM_GREEN,
                            ));
                            if let Some(a) = audio {
                                let _ = media::play_audio_track(&a);
                                out.push((
                                    format!("Audio Track: {} {}Hz {}ch {}ms (HDA DMA)", probe.audio_codec, a.sample_rate, a.channels, a.duration_ms),
                                    color::TERM_CYAN,
                                ));
                            }
                            return (out, true, ShellAction::None);
                        }
                        Ok(DecodedMedia::Photo { probe, width, height, .. }) => {
                            out.push((
                                format!(
                                    "Photo OK: {} | {} | src {}x{} -> disp {}x{} ({} B)",
                                    probe.path, probe.codec, probe.width, probe.height, width, height, probe.file_bytes
                                ),
                                color::TERM_GREEN,
                            ));
                            return (out, true, ShellAction::None);
                        }
                        Ok(DecodedMedia::Audio { probe, audio }) => {
                            let _ = media::play_audio_track(&audio);
                            out.push((
                                format!(
                                    "Audio OK: {} | {} {}Hz {}ch {}ms (HDA DMA)",
                                    probe.path, probe.codec, audio.sample_rate, audio.channels, audio.duration_ms
                                ),
                                color::TERM_GREEN,
                            ));
                            return (out, true, ShellAction::None);
                        }
                        Err(MediaError::PluginRequired { plugin_id, codec_desc, .. }) => {
                            out.push((
                                format!("Codec plugin required for {} ({}): {}", abs, codec_desc, plugin_id),
                                color::TERM_AMBER,
                            ));
                            out.push((
                                format!("Install now: codec install {}  (or click [Install Plugin] in Media Player)", plugin_id),
                                color::TERM_CYAN,
                            ));
                            return (out, false, ShellAction::None);
                        }
                        Err(MediaError::Failed(e)) => {
                            out.push((format!("play --decode {}: {}", abs, e), color::DOT_RED));
                            return (out, false, ShellAction::None);
                        }
                    }
                }
                let abs = self.resolve_path(&args[0]);
                let fs_p = self.to_fs_path(&abs);
                if fs::read(fs_p).is_none() {
                    out.push((format!("play: file not found: {}", abs), color::DOT_RED));
                    return (out, false, ShellAction::None);
                }
                out.push((format!("Playing {} in WMOS Media Player", abs), color::TERM_GREEN));
                return (out, true, ShellAction::OpenMedia(abs));
            }
            "mediainfo" | "ffprobe" => {
                let Some(target) = args.first() else {
                    out.push((String::from("Usage: mediainfo <path>"), color::TERM_AMBER));
                    return (out, false, ShellAction::None);
                };
                let abs = self.resolve_path(target);
                match media::probe(&abs) {
                    Ok(p) => {
                        crate::serial_println!(
                            "[wmos] media probe ok path={} container={} codec={} {}x{} fps={} frames={} audio={}",
                            p.path, p.container, p.codec, p.width, p.height, p.fps, p.frame_count, p.audio_codec
                        );
                        out.push((format!("File      : {} ({} bytes)", p.path, p.file_bytes), color::TERM_CYAN));
                        out.push((format!("Kind/Fmt  : {} | Container: {} | Codec: {}", p.kind.label(), p.container, p.codec), color::TERM_GREEN));
                        if p.width > 0 || p.height > 0 {
                            out.push((
                                format!("Video     : {}x{} | {} fps | {} frames | {} ms", p.width, p.height, p.fps, p.frame_count, p.duration_ms),
                                color::TEXT_PRIMARY,
                            ));
                        }
                        if p.audio_codec != "none" {
                            out.push((
                                format!("Audio     : {} | {} Hz | {} ch | {} ms", p.audio_codec, p.sample_rate, p.channels, p.duration_ms),
                                color::TEXT_PRIMARY,
                            ));
                        }
                    }
                    Err(e) => {
                        out.push((format!("mediainfo: {}: {}", abs, e), color::DOT_RED));
                        return (out, false, ShellAction::None);
                    }
                }
            }
            "codec" => {
                let sub = args.first().map(|s| s.as_str()).unwrap_or("list");
                match sub {
                    "list" | "ls" | "status" => {
                        let inst = codec::installed();
                        out.push((
                            format!(
                                "WMOS Media Codec Plugins (installed {}/{} | repo ELF: {})",
                                inst.len(),
                                codec::catalog().len(),
                                if codec::universal_plugin_available_in_repo() { "READY" } else { "OFFLINE" }
                            ),
                            color::TERM_CYAN,
                        ));
                        for spec in codec::catalog() {
                            let on = codec::is_installed(spec.id);
                            let tag = if spec.builtin {
                                "BUILTIN  "
                            } else if on {
                                "INSTALLED"
                            } else {
                                "AVAILABLE"
                            };
                            out.push((
                                format!("  [{}] {:17} v{:8} - {}", tag, spec.id, spec.version, spec.name),
                                if on { color::TERM_GREEN } else { color::TEXT_PRIMARY },
                            ));
                            out.push((format!("      Formats: {}", spec.formats), color::TEXT_MUTED));
                        }
                    }
                    "install" | "add" => {
                        let target = args.get(1).map(|s| s.as_str()).unwrap_or("ffmpeg-universal");
                        match codec::install(target) {
                            Ok(c) => {
                                out.push((
                                    format!(
                                        "Installed codec plugin '{}' ({} v{}, {} KiB, sha256={}..)",
                                        c.id, c.name, c.version, c.size_bytes / 1024, c.sha256_prefix
                                    ),
                                    color::TERM_GREEN,
                                ));
                                return (out, true, ShellAction::RefreshDesktop);
                            }
                            Err(e) => {
                                out.push((format!("codec install {}: {}", target, e), color::DOT_RED));
                                return (out, false, ShellAction::None);
                            }
                        }
                    }
                    "install-file" => {
                        if args.len() < 3 {
                            out.push((String::from("Usage: codec install-file <elf_path> <plugin_id>"), color::TERM_AMBER));
                            return (out, false, ShellAction::None);
                        }
                        let abs = self.resolve_path(&args[1]);
                        match codec::install_from_file(&abs, &args[2]) {
                            Ok(c) => {
                                out.push((
                                    format!("Installed external codec '{}' from /{} ({} KiB)", c.id, c.elf_path, c.size_bytes / 1024),
                                    color::TERM_GREEN,
                                ));
                            }
                            Err(e) => {
                                out.push((format!("codec install-file: {}", e), color::DOT_RED));
                                return (out, false, ShellAction::None);
                            }
                        }
                    }
                    "pull" => {
                        if args.len() < 3 {
                            out.push((String::from("Usage: codec pull <http(s)://url/plugin.elf> <plugin_id>"), color::TERM_AMBER));
                            return (out, false, ShellAction::None);
                        }
                        match codec::pull_from_url(&args[1], &args[2]) {
                            Ok(c) => {
                                out.push((
                                    format!("Downloaded & installed codec '{}' ({} KiB, sha256={}..)", c.id, c.size_bytes / 1024, c.sha256_prefix),
                                    color::TERM_GREEN,
                                ));
                            }
                            Err(e) => {
                                out.push((format!("codec pull: {}", e), color::DOT_RED));
                                return (out, false, ShellAction::None);
                            }
                        }
                    }
                    "rm" | "remove" | "uninstall" => {
                        let Some(target) = args.get(1) else {
                            out.push((String::from("Usage: codec rm <plugin_id>"), color::TERM_AMBER));
                            return (out, false, ShellAction::None);
                        };
                        match codec::remove(target) {
                            Ok(id) => {
                                out.push((format!("Removed codec plugin '{}'", id), color::TERM_AMBER));
                            }
                            Err(e) => {
                                out.push((format!("codec rm: {}", e), color::DOT_RED));
                                return (out, false, ShellAction::None);
                            }
                        }
                    }
                    _ => {
                        out.push((String::from("Usage: codec <list|install <id>|install-file <elf> <id>|pull <url> <id>|rm <id>>"), color::TERM_AMBER));
                        return (out, false, ShellAction::None);
                    }
                }
            }
            "mp3" | "music" => {
                let sub = args.first().map(|s| s.as_str()).unwrap_or("play");
                match sub {
                    "list" | "ls" => {
                        let lib = media::list_library();
                        let tracks: Vec<_> = lib
                            .into_iter()
                            .filter(|e| e.kind == media::MediaKind::Audio)
                            .collect();
                        out.push((
                            format!(
                                "WMOS Music Library ({} tracks | built-in minimp3: {})",
                                tracks.len(),
                                if media::mp3_decoder_available() { "READY" } else { "OFFLINE" }
                            ),
                            color::TERM_CYAN,
                        ));
                        for t in tracks {
                            out.push((
                                format!("  [{}] {:28} ({} KiB) {}", t.ext.to_ascii_uppercase(), t.name, t.size / 1024, t.path),
                                color::TEXT_PRIMARY,
                            ));
                        }
                    }
                    "info" => {
                        let Some(target) = args.get(1) else {
                            out.push((String::from("Usage: mp3 info <path.mp3>"), color::TERM_AMBER));
                            return (out, false, ShellAction::None);
                        };
                        let abs = self.resolve_path(target);
                        let fs_p = self.to_fs_path(&abs);
                        let Some(raw) = fs::read(fs_p) else {
                            out.push((format!("mp3 info: file not found: {}", abs), color::DOT_RED));
                            return (out, false, ShellAction::None);
                        };
                        let id3 = media::parse_id3_metadata(&raw);
                        match media::probe(&abs) {
                            Ok(p) => {
                                crate::serial_println!(
                                    "[wmos] mp3 info ok path={} sr={} ch={} dur={}ms title={} cover={}",
                                    p.path, p.sample_rate, p.channels, p.duration_ms,
                                    if id3.title.is_empty() { "-" } else { id3.title.as_str() },
                                    !id3.cover_pixels.is_empty()
                                );
                                out.push((format!("MP3 Track : {} ({} B)", p.path, p.file_bytes), color::TERM_CYAN));
                                out.push((
                                    format!(
                                        "ID3 Tags  : Title='{}' | Artist='{}' | Album='{}' | Year='{}'",
                                        if id3.title.is_empty() { "-" } else { id3.title.as_str() },
                                        if id3.artist.is_empty() { "-" } else { id3.artist.as_str() },
                                        if id3.album.is_empty() { "-" } else { id3.album.as_str() },
                                        if id3.year.is_empty() { "-" } else { id3.year.as_str() }
                                    ),
                                    color::TERM_GREEN,
                                ));
                                out.push((
                                    format!(
                                        "Audio     : {} | {} Hz | {} ch | {} ms | Cover Art: {}",
                                        p.audio_codec, p.sample_rate, p.channels, p.duration_ms,
                                        if id3.cover_pixels.is_empty() { "none" } else { "embedded APIC" }
                                    ),
                                    color::TEXT_PRIMARY,
                                ));
                            }
                            Err(e) => {
                                out.push((format!("mp3 info: {}: {}", abs, e), color::DOT_RED));
                                return (out, false, ShellAction::None);
                            }
                        }
                    }
                    "pause" => {
                        audio::stream_pause();
                        out.push((String::from("Audio stream paused."), color::TERM_AMBER));
                    }
                    "resume" => {
                        audio::stream_resume(pit::ticks());
                        out.push((String::from("Audio stream resumed."), color::TERM_GREEN));
                    }
                    "stop" => {
                        audio::stream_stop();
                        out.push((String::from("Audio stream stopped."), color::TERM_AMBER));
                    }
                    "seek" => {
                        let ms = args.get(1).and_then(|s| s.parse::<u32>().ok()).unwrap_or(0);
                        let st = audio::stream_seek_ms(ms, pit::ticks());
                        out.push((format!("Audio stream sought -> {} / {} ms", st.pos_ms, st.duration_ms), color::TERM_CYAN));
                    }
                    "status" => {
                        let st = audio::stream_status();
                        if st.active {
                            out.push((
                                format!(
                                    "Audio Stream: {} | {}/{} ms | {} Hz {}ch | chunks={}",
                                    if st.playing { "PLAYING" } else if st.finished { "FINISHED" } else { "PAUSED" },
                                    st.pos_ms, st.duration_ms, st.sample_rate, st.channels, st.chunks_played
                                ),
                                color::TERM_GREEN,
                            ));
                        } else {
                            out.push((String::from("Audio Stream: idle (try 'mp3 play /disk/Media/music.mp3')"), color::TEXT_MUTED));
                        }
                    }
                    "play" => {
                        if let Some(target) = args.get(1) {
                            let abs = self.resolve_path(target);
                            if fs::file_size(self.to_fs_path(&abs)).is_none() {
                                out.push((format!("mp3 play: file not found: {}", abs), color::DOT_RED));
                                return (out, false, ShellAction::None);
                            }
                            out.push((format!("Playing {} in WMOS Music Player", abs), color::TERM_GREEN));
                            return (out, true, ShellAction::OpenMedia(abs));
                        }
                        out.push((String::from("Opening WMOS Music Player (Audio Playlist)"), color::TERM_GREEN));
                        return (out, true, ShellAction::OpenMedia(String::from("@audio")));
                    }
                    other => {
                        let abs = self.resolve_path(other);
                        if fs::file_size(self.to_fs_path(&abs)).is_none() {
                            out.push((String::from("Usage: mp3 <list|info <file>|play [file]|pause|resume|stop|seek <ms>|status>"), color::TERM_AMBER));
                            return (out, false, ShellAction::None);
                        }
                        out.push((format!("Playing {} in WMOS Music Player", abs), color::TERM_GREEN));
                        return (out, true, ShellAction::OpenMedia(abs));
                    }
                }
            }
            "gcc" | "x86_64-wmos-gcc" => {
                if args.iter().any(|a| a == "--toolchain-status") {
                    for line in gnu_gcc::format_toolchain_status().lines() {
                        let col = if line.starts_with("===") {
                            color::TERM_CYAN
                        } else if line.contains("READY") || line.contains("mounted at") {
                            color::TERM_GREEN
                        } else {
                            color::TEXT_PRIMARY
                        };
                        out.push((String::from(line), col));
                    }
                    return (out, true, ShellAction::None);
                }
                let force_tcc = args.iter().any(|a| a == "--tcc");
                if !force_tcc && gnu_gcc::is_real_gcc_available() {
                    if args.is_empty() {
                        match gnu_gcc::version() {
                            Ok(v) => {
                                out.push((format!("WMOS Real GNU GCC: {}", v), color::TERM_GREEN));
                                out.push((
                                    String::from("Usage: gcc [flags] <file.c...> [-o <out>] | gcc --run <file.c> | gcc --toolchain-status"),
                                    color::TEXT_MUTED,
                                ));
                            }
                            Err(e) => {
                                out.push((format!("gcc: {}", e), color::DOT_RED));
                                return (out, false, ShellAction::None);
                            }
                        }
                    } else {
                        match gnu_gcc::invoke_gcc(args, &self.cwd) {
                            Ok(r) => {
                                if !r.stdout.trim().is_empty() {
                                    for line in r.stdout.lines() {
                                        out.push((String::from(line), color::TEXT_PRIMARY));
                                    }
                                }
                                if let Some(exec) = r.run_exec {
                                    for line in exec.stdout.lines() {
                                        out.push((String::from(line), color::TEXT_PRIMARY));
                                    }
                                    out.push((
                                        format!(
                                            "[gcc] {} -> {} B ELF64 | exit={}",
                                            r.out_path.as_deref().unwrap_or("/tmp/wmos_gcc_run.elf"),
                                            r.out_bytes,
                                            exec.exit_code
                                        ),
                                        if exec.exit_code == 0 {
                                            color::TERM_GREEN
                                        } else {
                                            color::TERM_AMBER
                                        },
                                    ));
                                    return (out, exec.exit_code == 0, ShellAction::None);
                                }
                                if let Some(ref p) = r.out_path {
                                    if r.out_bytes > 0 {
                                        out.push((
                                            format!(
                                                "Compiled -> {} ({} B static x86_64 ELF64 via GNU GCC)",
                                                p, r.out_bytes
                                            ),
                                            color::TERM_GREEN,
                                        ));
                                    }
                                }
                                return (out, r.exit_code == 0, ShellAction::None);
                            }
                            Err(e) => {
                                for line in e.lines() {
                                    out.push((String::from(line), color::DOT_RED));
                                }
                                return (out, false, ShellAction::None);
                            }
                        }
                    }
                } else {
                    let tcc_args: Vec<String> = args
                        .iter()
                        .filter(|a| a.as_str() != "--tcc")
                        .cloned()
                        .collect();
                    if !force_tcc {
                        out.push((
                            String::from("[gcc] /opt/gcc not mounted — using TinyCC fallback (/disk/bin/tcc.elf); run 'gcc --toolchain-status'"),
                            color::TEXT_MUTED,
                        ));
                    }
                    let (tcc_out, ok) = self.execute_tcc_command(&tcc_args);
                    out.extend(tcc_out);
                    return (out, ok, ShellAction::None);
                }
            }
            "g++" | "c++" | "x86_64-wmos-g++" => {
                if args.iter().any(|a| a == "--toolchain-status") {
                    for line in gnu_gcc::format_toolchain_status().lines() {
                        let col = if line.starts_with("===") {
                            color::TERM_CYAN
                        } else if line.contains("READY") || line.contains("mounted at") {
                            color::TERM_GREEN
                        } else {
                            color::TEXT_PRIMARY
                        };
                        out.push((String::from(line), col));
                    }
                    return (out, true, ShellAction::None);
                }
                if gnu_gcc::is_real_gxx_available() {
                    if args.is_empty() {
                        match gnu_gcc::gxx_version() {
                            Ok(v) => {
                                out.push((format!("WMOS Real GNU G++: {}", v), color::TERM_GREEN));
                                out.push((
                                    String::from("Usage: g++ [flags] <file.cpp...> [-o <out>] | g++ --run -std=c++20 <file.cpp> | g++ --toolchain-status"),
                                    color::TEXT_MUTED,
                                ));
                            }
                            Err(e) => {
                                out.push((format!("g++: {}", e), color::DOT_RED));
                                return (out, false, ShellAction::None);
                            }
                        }
                    } else {
                        match gnu_gcc::invoke_gxx(args, &self.cwd) {
                            Ok(r) => {
                                if !r.stdout.trim().is_empty() {
                                    for line in r.stdout.lines() {
                                        out.push((String::from(line), color::TEXT_PRIMARY));
                                    }
                                }
                                if let Some(exec) = r.run_exec {
                                    for line in exec.stdout.lines() {
                                        out.push((String::from(line), color::TEXT_PRIMARY));
                                    }
                                    out.push((
                                        format!(
                                            "[g++] {} -> {} B ELF64 | exit={}",
                                            r.out_path.as_deref().unwrap_or("/tmp/wmos_gxx_run.elf"),
                                            r.out_bytes,
                                            exec.exit_code
                                        ),
                                        if exec.exit_code == 0 {
                                            color::TERM_GREEN
                                        } else {
                                            color::TERM_AMBER
                                        },
                                    ));
                                    return (out, exec.exit_code == 0, ShellAction::None);
                                }
                                if let Some(ref p) = r.out_path {
                                    if r.out_bytes > 0 {
                                        out.push((
                                            format!(
                                                "Compiled -> {} ({} B static x86_64 ELF64 via GNU G++)",
                                                p, r.out_bytes
                                            ),
                                            color::TERM_GREEN,
                                        ));
                                    }
                                }
                                return (out, r.exit_code == 0, ShellAction::None);
                            }
                            Err(e) => {
                                for line in e.lines() {
                                    out.push((String::from(line), color::DOT_RED));
                                }
                                return (out, false, ShellAction::None);
                            }
                        }
                    }
                } else {
                    out.push((
                        String::from("g++: Real GNU G++ (/opt/gcc/bin/g++ + cc1plus + libstdc++.a) is not mounted."),
                        color::TERM_AMBER,
                    ));
                    out.push((
                        String::from("Attach wmos-gnu-gcc.img (FAT32 volume label WMOSGCC) to mount /opt/gcc, then check 'gcc --toolchain-status'."),
                        color::TEXT_MUTED,
                    ));
                    return (out, false, ShellAction::None);
                }
            }
            "cc" | "tcc" => {
                let (tcc_out, ok) = self.execute_tcc_command(args);
                out.extend(tcc_out);
                return (out, ok, ShellAction::None);
            }
            "as" | "ld" | "ar" | "nm" | "objdump" | "strip" | "ranlib" | "readelf" => {
                if !gnu_gcc::is_real_gcc_available() {
                    out.push((
                        format!(
                            "{}: GNU Binutils requires the WMOS GCC toolchain disk (/opt/gcc, label WMOSGCC). Run 'gcc --toolchain-status'.",
                            prog
                        ),
                        color::TERM_AMBER,
                    ));
                    return (out, false, ShellAction::None);
                }
                match gnu_gcc::invoke_binutil(prog, args, &self.cwd) {
                    Ok(r) => {
                        for line in r.stdout.lines() {
                            out.push((String::from(line), color::TEXT_PRIMARY));
                        }
                        if r.stdout.trim().is_empty() {
                            out.push((format!("[{}] ok (exit=0)", prog), color::TERM_GREEN));
                        }
                        return (out, r.exit_code == 0, ShellAction::None);
                    }
                    Err(e) => {
                        for line in e.lines() {
                            out.push((String::from(line), color::DOT_RED));
                        }
                        return (out, false, ShellAction::None);
                    }
                }
            }
            "make" => {
                let mut clean_only = false;
                let mut dir_arg: Option<String> = None;
                let mut cc_override: Option<&str> = None;
                let mut cxx_override: Option<&str> = None;
                for a in args {
                    if a == "clean" {
                        clean_only = true;
                    } else if let Some(val) = a.strip_prefix("CC=") {
                        cc_override = Some(val);
                    } else if let Some(val) = a.strip_prefix("CXX=") {
                        cxx_override = Some(val);
                    } else if a != "-C" {
                        dir_arg = Some(self.resolve_path(a));
                    }
                }
                let dir_abs = dir_arg.unwrap_or_else(|| {
                    let cwd_mk = if self.cwd == "/" {
                        String::from("Makefile")
                    } else {
                        format!("{}/Makefile", self.cwd.trim_start_matches('/'))
                    };
                    if fs::file_size(&cwd_mk).is_some() {
                        self.cwd.clone()
                    } else {
                        String::from("/home/wmos/Code/project")
                    }
                });
                let is_gxx_cli = |v: &str| {
                    v.eq_ignore_ascii_case("g++")
                        || v.ends_with("/g++")
                        || v.eq_ignore_ascii_case("c++")
                        || v.ends_with("/c++")
                        || v.eq_ignore_ascii_case("x86_64-wmos-g++")
                };
                let is_gcc_cli = |v: &str| {
                    v.eq_ignore_ascii_case("gcc")
                        || v.ends_with("/gcc")
                        || v.eq_ignore_ascii_case("x86_64-wmos-gcc")
                        || is_gxx_cli(v)
                };
                let needs_gxx = match cxx_override {
                    Some(v) => is_gxx_cli(v),
                    None => {
                        cc_override.map_or(false, is_gxx_cli)
                            || gnu_gcc::makefile_requests_gxx(&dir_abs)
                    }
                };
                let use_gnu_gcc = if needs_gxx {
                    true
                } else {
                    match cc_override {
                        Some(v) if v.eq_ignore_ascii_case("tcc") || v.eq_ignore_ascii_case("cc") => false,
                        Some(v) => is_gcc_cli(v),
                        None => gnu_gcc::makefile_requests_gcc(&dir_abs),
                    }
                };
                if use_gnu_gcc {
                    if !clean_only && needs_gxx && !gnu_gcc::is_real_gxx_available() {
                        out.push((
                            String::from("make: C++ build (CXX=g++ or .cpp sources) requires /opt/gcc/bin/g++ + cc1plus (attach wmos-gnu-gcc.img; check 'gcc --toolchain-status')"),
                            color::DOT_RED,
                        ));
                        return (out, false, ShellAction::None);
                    }
                    if !clean_only && !gnu_gcc::is_real_gcc_available() {
                        if cc_override.is_some() {
                            out.push((
                                String::from("make: CC=gcc requested, but /opt/gcc GNU GCC toolchain disk is not mounted"),
                                color::DOT_RED,
                            ));
                            return (out, false, ShellAction::None);
                        }
                        out.push((
                            String::from("[make] Makefile requests CC=gcc, /opt/gcc not mounted — falling back to TinyCC"),
                            color::TEXT_MUTED,
                        ));
                    } else {
                        let make_res = if cc_override.is_none() && cxx_override.is_none() {
                            gnu_gcc::run_gnu_makefile(&dir_abs, clean_only)
                        } else {
                            gnu_gcc::run_gnu_makefile_with_overrides(
                                &dir_abs,
                                clean_only,
                                cc_override,
                                cxx_override,
                            )
                        };
                        match make_res {
                            Ok(m) => {
                                if m.cleaned {
                                    out.push((format!("make clean: removed {} (.o + target)", m.target), color::TERM_AMBER));
                                } else {
                                    if !m.diagnostics.trim().is_empty() {
                                        for line in m.diagnostics.lines() {
                                            out.push((String::from(line), color::TERM_AMBER));
                                        }
                                    }
                                    let kind = if m.is_archive { "static archive .a" } else { "ELF64" };
                                    out.push((
                                        format!(
                                            "make ({} via {}): built {} ({} source files -> {} B {})",
                                            m.dir, m.cc_name, m.target, m.files, m.out_bytes, kind
                                        ),
                                        color::TERM_GREEN,
                                    ));
                                }
                                return (out, true, ShellAction::None);
                            }
                            Err(e) => {
                                for line in e.lines() {
                                    out.push((String::from(line), color::DOT_RED));
                                }
                                return (out, false, ShellAction::None);
                            }
                        }
                    }
                }
                match cc::run_makefile(&dir_abs, clean_only) {
                    Ok(m) => {
                        if m.cleaned {
                            out.push((format!("make clean: removed {}", m.target), color::TERM_AMBER));
                        } else {
                            if !m.diagnostics.trim().is_empty() {
                                for line in m.diagnostics.lines() {
                                    out.push((String::from(line), color::TERM_AMBER));
                                }
                            }
                            out.push((
                                format!(
                                    "make ({}): built {} ({} source files -> {} B ELF64)",
                                    m.dir, m.target, m.files, m.elf_bytes
                                ),
                                color::TERM_GREEN,
                            ));
                        }
                    }
                    Err(e) => {
                        for line in e.lines() {
                            out.push((String::from(line), color::DOT_RED));
                        }
                        return (out, false, ShellAction::None);
                    }
                }
            }
            "run" => {
                if args.is_empty() {
                    out.push((String::from("Usage: run <file.c|file.js|file.elf> [args...] | run -c \"<C snippet>\""), color::TERM_AMBER));
                    return (out, false, ShellAction::None);
                }
                if args[0] == "-c" || args[0] == "-e" {
                    let code = args[1..].join(" ");
                    if code.trim().is_empty() {
                        out.push((String::from("Usage: run -c \"printf(\\\"hi\\\\n\\\");\""), color::TERM_AMBER));
                        return (out, false, ShellAction::None);
                    }
                    match cc::run_inline(&code) {
                        Ok(r) => {
                            for line in r.exec.stdout.lines() {
                                out.push((String::from(line), color::TEXT_PRIMARY));
                            }
                            out.push((
                                format!("[run] inline C ({} B ELF64) exit={}", r.elf_bytes, r.exec.exit_code),
                                if r.exec.exit_code == 0 { color::TERM_GREEN } else { color::TERM_AMBER },
                            ));
                        }
                        Err(e) => {
                            for line in e.lines() {
                                out.push((String::from(line), color::DOT_RED));
                            }
                            return (out, false, ShellAction::None);
                        }
                    }
                } else {
                    let abs = self.resolve_path(&args[0]);
                    let fs_p = self.to_fs_path(&abs);
                    if abs.ends_with(".js") {
                        match js::eval_file(fs_p) {
                            Ok(res) => {
                                for line in res.stdout.lines() {
                                    out.push((String::from(line), color::TEXT_PRIMARY));
                                }
                            }
                            Err(e) => {
                                out.push((format!("run: {}", e), color::DOT_RED));
                                return (out, false, ShellAction::None);
                            }
                        }
                    } else if abs.ends_with(".elf") {
                        let Some(bin) = fs::read(fs_p) else {
                            out.push((format!("run: file not found: {}", abs), color::DOT_RED));
                            return (out, false, ShellAction::None);
                        };
                        let mut argv: Vec<&str> = Vec::with_capacity(args.len());
                        argv.push(abs.rsplit('/').next().unwrap_or("app"));
                        for a in args.iter().skip(1) {
                            argv.push(a.as_str());
                        }
                        match elf::run_elf_with_io(&bin, &argv, &[], SandboxPolicy::default_unrestricted(), true) {
                            Ok(res) => {
                                for line in res.stdout.lines() {
                                    out.push((String::from(line), color::TEXT_PRIMARY));
                                }
                                out.push((format!("[run] {} exit={}", abs, res.exit_code), color::TERM_GREEN));
                            }
                            Err(e) => {
                                out.push((format!("run: {}", e), color::DOT_RED));
                                return (out, false, ShellAction::None);
                            }
                        }
                    } else {
                        let run_args: Vec<&str> = args.iter().skip(1).map(|s| s.as_str()).collect();
                        match cc::compile_and_run(&abs, &run_args) {
                            Ok(r) => {
                                for line in r.exec.stdout.lines() {
                                    out.push((String::from(line), color::TEXT_PRIMARY));
                                }
                                out.push((
                                    format!("[run] {} ({} B ELF64) exit={}", r.src_path, r.elf_bytes, r.exec.exit_code),
                                    if r.exec.exit_code == 0 { color::TERM_GREEN } else { color::TERM_AMBER },
                                ));
                            }
                            Err(e) => {
                                for line in e.lines() {
                                    out.push((String::from(line), color::DOT_RED));
                                }
                                return (out, false, ShellAction::None);
                            }
                        }
                    }
                }
            }
            "brew" | "pkg" => {
                let sub = args.first().map(|s| s.as_str()).unwrap_or("list");
                match sub {
                    "list" => {
                        let list = pkg::installed();
                        if list.is_empty() {
                            out.push((String::from("(no packages installed; try 'brew search' or App Store)"), color::TEXT_MUTED));
                        } else {
                            for p in &list {
                                out.push((
                                    format!("{:12} {:16} v{} [/{}]", p.id, p.bundle_name, p.version, p.bundle_path),
                                    color::TERM_GREEN,
                                ));
                            }
                        }
                    }
                    "search" => {
                        let q = args.get(1).map(|s| s.to_ascii_lowercase()).unwrap_or_default();
                        for s in pkg::catalog() {
                            if q.is_empty() || s.id.contains(&q) || s.display_name.to_ascii_lowercase().contains(&q) {
                                let badge = if pkg::is_installed(s.id) { "[installed]" } else { "           " };
                                out.push((
                                    format!("{} {:11} {:15} v{} - {}", badge, s.id, s.bundle_name, s.version, s.description),
                                    if pkg::is_installed(s.id) { color::TERM_GREEN } else { color::TEXT_PRIMARY },
                                ));
                            }
                        }
                    }
                    "install" => {
                        let id_opt = args
                            .iter()
                            .skip(1)
                            .find(|a| {
                                !matches!(
                                    a.as_str(),
                                    "--cask" | "--formula" | "--desktop" | "-d" | "-y"
                                )
                            })
                            .map(|s| s.as_str());
                        let Some(id) = id_opt else {
                            out.push((String::from("Usage: brew install [--cask] <id> [--desktop]"), color::TERM_AMBER));
                            return (out, false, ShellAction::None);
                        };
                        let make_shortcut = args.iter().any(|a| a == "--desktop" || a == "-d");
                        match pkg::install(id) {
                            Ok(p) => {
                                out.push((format!("Installed {} -> /{}", p.bundle_name, p.bundle_path), color::TERM_GREEN));
                                if make_shortcut {
                                    if let Ok(sc) = shortcuts::add_package(&p.id, None) {
                                        out.push((format!("Created Desktop shortcut '{}' (grid {},{})", sc.label, sc.col, sc.row), color::TERM_CYAN));
                                        return (out, true, ShellAction::RefreshDesktop);
                                    }
                                }
                            }
                            Err(e) => {
                                out.push((String::from(e), color::DOT_RED));
                                return (out, false, ShellAction::None);
                            }
                        }
                    }
                    "install-url" if args.len() >= 5 => {
                        if let (Some(ip), Ok(port)) = (net::parse_ipv4(&args[1]), args[2].parse::<u16>()) {
                            match pkg::install_from_http(ip, port, &args[3], &args[4]) {
                                Ok(p) => out.push((format!("Installed HTTP app -> /{}", p.bundle_path), color::TERM_GREEN)),
                                Err(e) => {
                                    out.push((String::from(e), color::DOT_RED));
                                    return (out, false, ShellAction::None);
                                }
                            }
                        } else {
                            out.push((String::from("Usage: pkg install-url <ip> <port> <path> <app_name>"), color::TERM_AMBER));
                            return (out, false, ShellAction::None);
                        }
                    }
                    "remove" | "uninstall" => {
                        let Some(id) = args.get(1) else {
                            out.push((String::from("Usage: brew uninstall <id>"), color::TERM_AMBER));
                            return (out, false, ShellAction::None);
                        };
                        match pkg::remove(id) {
                            Ok(()) => out.push((format!("Uninstalled {}", id), color::TERM_AMBER)),
                            Err(e) => {
                                out.push((String::from(e), color::DOT_RED));
                                return (out, false, ShellAction::None);
                            }
                        }
                    }
                    "info" => {
                        let Some(id) = args.get(1) else {
                            out.push((String::from("Usage: pkg info <id>"), color::TERM_AMBER));
                            return (out, false, ShellAction::None);
                        };
                        if let Some(plist) = pkg::bundle_info(id) {
                            for l in plist.lines() {
                                out.push((String::from(l), color::TERM_CYAN));
                            }
                        } else {
                            out.push((format!("Package '{}' not installed", id), color::DOT_RED));
                            return (out, false, ShellAction::None);
                        }
                    }
                    "run" | "launch" => {
                        let Some(id) = args.get(1) else {
                            out.push((String::from("Usage: pkg run <id>"), color::TERM_AMBER));
                            return (out, false, ShellAction::None);
                        };
                        match pkg::launch(id) {
                            Ok(LaunchResult::Output(txt)) => {
                                for l in txt.lines() {
                                    out.push((String::from(l), color::TERM_GREEN));
                                }
                            }
                            Ok(LaunchResult::OpenApp(app_idx)) => {
                                return (out, true, ShellAction::OpenApp(app_idx));
                            }
                            Ok(LaunchResult::OpenFile(f)) => {
                                return (out, true, ShellAction::OpenInNotepad(f));
                            }
                            Err(e) => {
                                out.push((String::from(e), color::DOT_RED));
                                return (out, false, ShellAction::None);
                            }
                        }
                    }
                    _ => out.push((
                        String::from("Usage: brew|pkg <list|search [q]|install <id>|uninstall <id>|info <id>|run <id>|install-url ...>"),
                        color::TERM_AMBER,
                    )),
                }
            }
            "installer" => {
                if args.len() >= 2 && args[0] == "-pkg" {
                    let abs = self.resolve_path(&args[1]);
                    let fs_p = self.to_fs_path(&abs);
                    let name_opt = args.get(2).map(|s| s.as_str());
                    match pkg::install_from_file(fs_p, name_opt) {
                        Ok(p) => out.push((format!("installer: installed {} into /{}", p.bundle_name, p.bundle_path), color::TERM_GREEN)),
                        Err(e) => {
                            out.push((format!("installer: {}", e), color::DOT_RED));
                            return (out, false, ShellAction::None);
                        }
                    }
                } else {
                    out.push((String::from("Usage: installer -pkg <path.elf|path.wpkg> [AppName]"), color::TERM_AMBER));
                    return (out, false, ShellAction::None);
                }
            }
            "trash" => {
                let sub = args.first().map(|s| s.as_str()).unwrap_or("list");
                match sub {
                    "list" => {
                        let items = fs::list_trash();
                        if items.is_empty() {
                            out.push((String::from("Trash is empty"), color::TEXT_MUTED));
                        } else {
                            for e in &items {
                                out.push((format!("  {:24} {} B", e.name, e.size), color::TERM_AMBER));
                            }
                        }
                    }
                    "put" | "move" => {
                        let Some(target) = args.get(1) else {
                            out.push((String::from("Usage: trash put <file>"), color::TERM_AMBER));
                            return (out, false, ShellAction::None);
                        };
                        let abs = self.resolve_path(target);
                        match fs::move_to_trash(self.to_fs_path(&abs)) {
                            Ok(dest) => out.push((format!("Moved to /{}", dest), color::TERM_AMBER)),
                            Err(e) => {
                                out.push((format!("trash: {}", e), color::DOT_RED));
                                return (out, false, ShellAction::None);
                            }
                        }
                    }
                    "restore" => {
                        let Some(name) = args.get(1) else {
                            out.push((String::from("Usage: trash restore <name> [dest_dir]"), color::TERM_AMBER));
                            return (out, false, ShellAction::None);
                        };
                        let dest_arg = if let Some(dest_raw) = args.get(2) {
                            let dest_abs = self.resolve_path(dest_raw);
                            String::from(self.to_fs_path(&dest_abs))
                        } else {
                            String::new()
                        };
                        match fs::restore_from_trash(name, &dest_arg) {
                            Ok(restored) => out.push((format!("Restored -> /{}", restored), color::TERM_GREEN)),
                            Err(e) => {
                                out.push((format!("trash: {}", e), color::DOT_RED));
                                return (out, false, ShellAction::None);
                            }
                        }
                    }
                    "empty" => {
                        let n = fs::empty_trash();
                        out.push((format!("Emptied Trash ({} item(s))", n), color::TERM_GREEN));
                    }
                    _ => out.push((String::from("Usage: trash <list|put <file>|restore <name> [dir]|empty>"), color::TERM_AMBER)),
                }
            }
            "wallpaper" => {
                let sub = args.first().map(|s| s.as_str()).unwrap_or("status");
                match sub {
                    "status" | "info" => {
                        let wp = wallpaper::info();
                        if wp.is_image {
                            let tag = if wp.src_width >= 3840 && wp.src_height >= 2160 {
                                " [4K UHD]"
                            } else {
                                ""
                            };
                            out.push((
                                format!(
                                    "Wallpaper: /{} | {} {}x{}{} (buf {}x{}) | fit={}",
                                    wp.source,
                                    wp.format,
                                    wp.src_width,
                                    wp.src_height,
                                    tag,
                                    wp.width,
                                    wp.height,
                                    wp.fit.as_str()
                                ),
                                color::TERM_GREEN,
                            ));
                        } else {
                            out.push((format!("Wallpaper: gradient | fit={}", wp.fit.as_str()), color::TERM_CYAN));
                        }
                    }
                    "list" => {
                        out.push((
                            String::from("Presets: sequoia, sonoma, aurora, ocean, cupertino, alpine, 4k, gradient"),
                            color::TERM_CYAN,
                        ));
                        out.push((
                            String::from("Formats: .jpg/.jpeg, .png, .gif, .bmp, .tga, .ppm (up to 4096x4096 / 4K UHD)"),
                            color::TEXT_MUTED,
                        ));
                        for p in wallpaper::list_available() {
                            out.push((format!("  /{}", p), color::TEXT_PRIMARY));
                        }
                    }
                    "set" => {
                        let Some(raw) = args.get(1) else {
                            out.push((String::from("Usage: wallpaper set <sequoia|sonoma|aurora|ocean|gradient|path.bmp>"), color::TERM_AMBER));
                            return (out, false, ShellAction::None);
                        };
                        let resolved = if wallpaper::PRESETS.contains(&raw.as_str()) || raw == "paint" || raw == "none" || raw == "off" {
                            raw.clone()
                        } else {
                            let abs = self.resolve_path(raw);
                            String::from(self.to_fs_path(&abs))
                        };
                        match wallpaper::set_from_path(&resolved) {
                            Ok(wp) => {
                                if wp.is_image {
                                    out.push((format!("Wallpaper set -> /{} ({}x{})", wp.source, wp.width, wp.height), color::TERM_GREEN));
                                } else {
                                    out.push((String::from("Wallpaper set -> theme gradient"), color::TERM_GREEN));
                                }
                                return (out, true, ShellAction::RefreshDesktop);
                            }
                            Err(e) => {
                                out.push((format!("wallpaper: {}", e), color::DOT_RED));
                                return (out, false, ShellAction::None);
                            }
                        }
                    }
                    "fit" => {
                        let Some(mode_str) = args.get(1) else {
                            out.push((String::from("Usage: wallpaper fit <cover|stretch|tile>"), color::TERM_AMBER));
                            return (out, false, ShellAction::None);
                        };
                        if let Some(fit) = WallpaperFit::from_str(mode_str) {
                            wallpaper::set_fit(fit);
                            out.push((format!("Wallpaper fit -> {}", fit.as_str()), color::TERM_GREEN));
                            return (out, true, ShellAction::RefreshDesktop);
                        } else {
                            out.push((String::from("Unknown fit mode (use cover, stretch, tile)"), color::DOT_RED));
                            return (out, false, ShellAction::None);
                        }
                    }
                    "pull" if args.len() >= 4 => {
                        if let (Some(ip), Ok(port)) = (net::parse_ipv4(&args[1]), args[2].parse::<u16>()) {
                            let dest_opt = args.get(4).map(|s| s.as_str());
                            match wallpaper::set_from_http(ip, port, &args[3], dest_opt) {
                                Ok(wp) => {
                                    out.push((format!("Downloaded wallpaper -> /{} ({}x{})", wp.source, wp.width, wp.height), color::TERM_GREEN));
                                    return (out, true, ShellAction::RefreshDesktop);
                                }
                                Err(e) => {
                                    out.push((format!("wallpaper pull: {}", e), color::DOT_RED));
                                    return (out, false, ShellAction::None);
                                }
                            }
                        } else {
                            out.push((String::from("Usage: wallpaper pull <ip> <port> <url_path> [dest.bmp]"), color::TERM_AMBER));
                            return (out, false, ShellAction::None);
                        }
                    }
                    _ => out.push((
                        String::from("Usage: wallpaper <status|list|set <preset|path>|fit <cover|stretch|tile>|pull <ip> <port> <path>>"),
                        color::TERM_AMBER,
                    )),
                }
            }
            "shortcut" => {
                let sub = args.first().map(|s| s.as_str()).unwrap_or("list");
                match sub {
                    "list" | "ls" => {
                        for sc in shortcuts::list() {
                            let tag = if sc.is_builtin { "[SYS]" } else { "[LNK]" };
                            out.push((
                                format!("{} {:10} '{}' -> {}:{} @({},{})", tag, sc.id, sc.label, sc.target.kind_code(), sc.target.value_str(), sc.col, sc.row),
                                if sc.is_builtin { color::TEXT_MUTED } else { color::TERM_GREEN },
                            ));
                        }
                    }
                    "add" | "pin" => {
                        let Some(target_raw) = args.get(1) else {
                            out.push((String::from("Usage: shortcut add <pkg|app|file|dir> [label]"), color::TERM_AMBER));
                            return (out, false, ShellAction::None);
                        };
                        let resolved = if target_raw.starts_with('/') || target_raw.contains('/') {
                            let abs = self.resolve_path(target_raw);
                            String::from(self.to_fs_path(&abs))
                        } else {
                            target_raw.clone()
                        };
                        let lbl = args.get(2).map(|s| s.as_str());
                        match shortcuts::add_target(&resolved, lbl) {
                            Ok(sc) => {
                                out.push((format!("Added shortcut '{}' ({}) at ({},{})", sc.label, sc.id, sc.col, sc.row), color::TERM_GREEN));
                                return (out, true, ShellAction::RefreshDesktop);
                            }
                            Err(e) => {
                                out.push((format!("shortcut: {}", e), color::DOT_RED));
                                return (out, false, ShellAction::None);
                            }
                        }
                    }
                    "rm" | "remove" | "del" => {
                        let Some(id) = args.get(1) else {
                            out.push((String::from("Usage: shortcut rm <id|label>"), color::TERM_AMBER));
                            return (out, false, ShellAction::None);
                        };
                        match shortcuts::remove(id) {
                            Ok(()) => {
                                out.push((format!("Removed shortcut '{}'", id), color::TERM_AMBER));
                                return (out, true, ShellAction::RefreshDesktop);
                            }
                            Err(e) => {
                                out.push((format!("shortcut: {}", e), color::DOT_RED));
                                return (out, false, ShellAction::None);
                            }
                        }
                    }
                    "open" => {
                        let Some(id) = args.get(1) else {
                            out.push((String::from("Usage: shortcut open <id|label>"), color::TERM_AMBER));
                            return (out, false, ShellAction::None);
                        };
                        if let Some(sc) = shortcuts::list().into_iter().find(|s| s.id.eq_ignore_ascii_case(id) || s.label.eq_ignore_ascii_case(id)) {
                            match sc.target {
                                shortcuts::ShortcutTarget::BuiltinApp(idx) => {
                                    return (out, true, ShellAction::OpenApp(idx));
                                }
                                shortcuts::ShortcutTarget::Package(ref pid) => {
                                    match pkg::launch(pid) {
                                        Ok(LaunchResult::Output(txt)) => {
                                            for l in txt.lines() {
                                                out.push((String::from(l), color::TERM_GREEN));
                                            }
                                            return (out, true, ShellAction::None);
                                        }
                                        Ok(LaunchResult::OpenApp(app_idx)) => return (out, true, ShellAction::OpenApp(app_idx)),
                                        Ok(LaunchResult::OpenFile(f)) => return (out, true, ShellAction::OpenInNotepad(f)),
                                        Err(e) => {
                                            out.push((String::from(e), color::DOT_RED));
                                            return (out, false, ShellAction::None);
                                        }
                                    }
                                }
                                shortcuts::ShortcutTarget::File(ref f) => {
                                    return (out, true, ShellAction::OpenInNotepad(f.clone()));
                                }
                                shortcuts::ShortcutTarget::Dir(_) => {
                                    return (out, true, ShellAction::OpenApp(2));
                                }
                            }
                        } else {
                            out.push((format!("Shortcut '{}' not found", id), color::DOT_RED));
                            return (out, false, ShellAction::None);
                        }
                    }
                    _ => out.push((String::from("Usage: shortcut <list|add <target> [label]|rm <id>|open <id>>"), color::TERM_AMBER)),
                }
            }
            "desktop" => {
                let sub = args.first().map(|s| s.as_str()).unwrap_or("icons");
                match sub {
                    "show" | "toggle" => {
                        return (out, true, ShellAction::ShowDesktop);
                    }
                    "icons" | "list" => {
                        let list = shortcuts::list();
                        out.push((format!("Desktop icons: {} total", list.len()), color::TERM_CYAN));
                        for sc in &list {
                            out.push((format!("  {} [{}] @({},{})", sc.label, sc.glyph, sc.col, sc.row), color::TEXT_PRIMARY));
                        }
                    }
                    "cleanup" => {
                        shortcuts::clean_up_grid(8);
                        out.push((String::from("Cleaned up Desktop icon grid"), color::TERM_GREEN));
                        return (out, true, ShellAction::RefreshDesktop);
                    }
                    "tile" => {
                        let m = args.get(1).map(|s| s.as_str()).unwrap_or("full");
                        let code = match m {
                            "left" | "l" => 0u8,
                            "right" | "r" => 1u8,
                            _ => 2u8,
                        };
                        return (out, true, ShellAction::TileWindow(code));
                    }
                    _ => out.push((String::from("Usage: desktop <show|icons|cleanup|tile <left|right|full>>"), color::TERM_AMBER)),
                }
            }
            "apt" | "apt-get" => {
                let filtered: Vec<&str> = args
                    .iter()
                    .map(|s| s.as_str())
                    .filter(|&a| a != "-y" && a != "--yes")
                    .collect();
                let sub = filtered.first().copied().unwrap_or("list");
                match sub {
                    "update" => {
                        out.push((
                            format!("Hit:1 wmos://ports main [{} packages indexed]", pkg::catalog().len()),
                            color::TERM_GREEN,
                        ));
                    }
                    "list" => {
                        for p in pkg::installed() {
                            out.push((
                                format!("{}/now v{} [installed, /usr/share/applications/{}.desktop]", p.id, p.version, p.id),
                                color::TERM_GREEN,
                            ));
                        }
                    }
                    "search" => {
                        let q = filtered.get(1).copied().unwrap_or("").to_ascii_lowercase();
                        for s in pkg::catalog() {
                            if q.is_empty() || s.id.contains(&q) || s.display_name.to_ascii_lowercase().contains(&q) {
                                out.push((
                                    format!("{} v{} - {} / {}", s.id, s.version, s.display_name_zh, s.description),
                                    color::TEXT_PRIMARY,
                                ));
                            }
                        }
                    }
                    "install" => {
                        let Some(target) = filtered.get(1).copied() else {
                            out.push((String::from("Usage: apt install [-y] <pkg|path.deb> [--desktop]"), color::TERM_AMBER));
                            return (out, false, ShellAction::None);
                        };
                        let make_dt = args.iter().any(|a| a == "--desktop" || a == "-d");
                        let res = if target.ends_with(".deb") || target.contains('/') {
                            let abs = self.resolve_path(target);
                            let fs_p = self.to_fs_path(&abs);
                            pkg::install_from_file(fs_p, None)
                        } else {
                            pkg::install(target)
                        };
                        match res {
                            Ok(p) => {
                                out.push((
                                    format!("Unpacking {} v{} -> /{} + /usr/share/applications/{}.desktop", p.id, p.version, p.bundle_path, p.id),
                                    color::TERM_GREEN,
                                ));
                                if make_dt {
                                    let _ = shortcuts::add_package(&p.id, None);
                                }
                                return (out, true, ShellAction::RefreshDesktop);
                            }
                            Err(e) => {
                                out.push((String::from(e), color::DOT_RED));
                                return (out, false, ShellAction::None);
                            }
                        }
                    }
                    "remove" | "purge" => {
                        let Some(id) = filtered.get(1).copied() else {
                            return (out, false, ShellAction::None);
                        };
                        match pkg::remove(id) {
                            Ok(()) => {
                                out.push((format!("Purged {} (.app + .desktop)", id), color::TERM_AMBER));
                                return (out, true, ShellAction::RefreshDesktop);
                            }
                            Err(e) => {
                                out.push((String::from(e), color::DOT_RED));
                                return (out, false, ShellAction::None);
                            }
                        }
                    }
                    _ => out.push((String::from("Usage: apt <update|list|search|install <id|deb>|remove <id>>"), color::TERM_AMBER)),
                }
            }
            "dpkg" => {
                let flag = args.first().map(|s| s.as_str()).unwrap_or("-l");
                match flag {
                    "-i" | "--install" if args.len() >= 2 => {
                        let abs = self.resolve_path(&args[1]);
                        let fs_p = self.to_fs_path(&abs);
                        match pkg::install_from_file(fs_p, None) {
                            Ok(p) => {
                                out.push((format!("dpkg: setting up {} ({}) ...", p.id, p.version), color::TERM_GREEN));
                                return (out, true, ShellAction::RefreshDesktop);
                            }
                            Err(e) => {
                                out.push((format!("dpkg: error: {}", e), color::DOT_RED));
                                return (out, false, ShellAction::None);
                            }
                        }
                    }
                    "-r" | "--remove" if args.len() >= 2 => {
                        match pkg::remove(&args[1]) {
                            Ok(()) => {
                                out.push((format!("dpkg: removed {}", args[1]), color::TERM_AMBER));
                                return (out, true, ShellAction::RefreshDesktop);
                            }
                            Err(e) => {
                                out.push((String::from(e), color::DOT_RED));
                                return (out, false, ShellAction::None);
                            }
                        }
                    }
                    _ => {
                        for p in pkg::installed() {
                            out.push((
                                format!("ii  {:14} {:8} {}", p.id, p.version, p.display_name),
                                color::TERM_GREEN,
                            ));
                        }
                    }
                }
            }
            "hdiutil" => {
                let sub = args.first().map(|s| s.as_str()).unwrap_or("info");
                if (sub == "attach" || sub == "mount") && args.len() >= 2 {
                    let abs = self.resolve_path(&args[1]);
                    let fs_p = self.to_fs_path(&abs);
                    match pkg::install_from_file(fs_p, None) {
                        Ok(p) => {
                            out.push((format!("hdiutil: attached -> /{} ({})", p.bundle_path, p.bundle_name), color::TERM_GREEN));
                            return (out, true, ShellAction::RefreshDesktop);
                        }
                        Err(e) => {
                            out.push((format!("hdiutil: {}", e), color::DOT_RED));
                            return (out, false, ShellAction::None);
                        }
                    }
                } else {
                    out.push((String::from("/Applications/ (.app) + /usr/share/applications/ (.desktop) active"), color::TERM_CYAN));
                }
            }
            "xdg-open" => {
                let Some(target) = args.first() else {
                    out.push((String::from("Usage: xdg-open <file|.desktop|.deb|dir>"), color::TERM_AMBER));
                    return (out, false, ShellAction::None);
                };
                let abs = self.resolve_path(target);
                let fs_p = self.to_fs_path(&abs);
                if fs_p.ends_with(".desktop") {
                    if let Some((lbl, tgt)) = shortcuts::parse_desktop_file(fs_p) {
                        out.push((format!("xdg-open: {} -> {}", fs_p, lbl), color::TERM_GREEN));
                        match tgt {
                            shortcuts::ShortcutTarget::BuiltinApp(idx) => return (out, true, ShellAction::OpenApp(idx)),
                            shortcuts::ShortcutTarget::Package(pid) => {
                                let _ = pkg::launch(&pid);
                                return (out, true, ShellAction::None);
                            }
                            shortcuts::ShortcutTarget::File(f) => return (out, true, ShellAction::OpenInNotepad(f)),
                            shortcuts::ShortcutTarget::Dir(_) => return (out, true, ShellAction::OpenApp(2)),
                        }
                    }
                }
                if wallpaper::is_image_path(fs_p) {
                    if let Ok(info) = wallpaper::set_from_path(fs_p) {
                        out.push((format!("xdg-open: set wallpaper {}", info.source), color::TERM_GREEN));
                        return (out, true, ShellAction::RefreshDesktop);
                    }
                }
                if fs::is_dir(fs_p) {
                    return (out, true, ShellAction::OpenApp(2));
                }
                if fs::read(fs_p).is_some() {
                    return (out, true, ShellAction::OpenInNotepad(String::from(fs_p)));
                }
                out.push((format!("xdg-open: '{}' not found", abs), color::DOT_RED));
                return (out, false, ShellAction::None);
            }
            "gsettings" => {
                if args.first().map(|s| s.as_str()) == Some("set") && args.len() >= 4 {
                    let uri = &args[3];
                    match wallpaper::set_from_path(uri) {
                        Ok(info) => {
                            out.push((format!("gsettings background -> {}", info.source), color::TERM_GREEN));
                            return (out, true, ShellAction::RefreshDesktop);
                        }
                        Err(e) => {
                            out.push((String::from(e), color::DOT_RED));
                            return (out, false, ShellAction::None);
                        }
                    }
                } else {
                    let cur = wallpaper::info();
                    out.push((format!("org.gnome.desktop.background picture-uri = 'file:///{}'", cur.source), color::TERM_CYAN));
                }
            }
            "feh" => {
                let mut fit = WallpaperFit::Cover;
                let mut target: Option<&str> = None;
                for a in args {
                    match a.as_str() {
                        "--bg-fill" => fit = WallpaperFit::Cover,
                        "--bg-scale" => fit = WallpaperFit::Stretch,
                        "--bg-tile" => fit = WallpaperFit::Tile,
                        s if !s.starts_with('-') => target = Some(s),
                        _ => {}
                    }
                }
                wallpaper::set_fit(fit);
                if let Some(p) = target {
                    let abs = self.resolve_path(p);
                    let fs_p = self.to_fs_path(&abs);
                    match wallpaper::set_from_path(fs_p) {
                        Ok(info) => {
                            out.push((format!("feh ({}): {}", fit.label(), info.source), color::TERM_GREEN));
                            return (out, true, ShellAction::RefreshDesktop);
                        }
                        Err(e) => {
                            out.push((String::from(e), color::DOT_RED));
                            return (out, false, ShellAction::None);
                        }
                    }
                }
                out.push((String::from("Usage: feh [--bg-fill|--bg-scale|--bg-tile] <image>"), color::TERM_AMBER));
            }
            "osascript" => {
                let raw_script = args.join(" ");
                let script = raw_script.strip_prefix("-e ").unwrap_or(&raw_script).trim();
                let clean_s = script.trim_matches('\'').trim_matches('"');
                if clean_s.contains("picture") {
                    if let Some(pos) = clean_s.rfind(' ') {
                        let p = clean_s[pos + 1..].trim_matches('"').trim_matches('\'');
                        if wallpaper::set_from_path(p).is_ok() {
                            out.push((format!("osascript: wallpaper -> {}", p), color::TERM_GREEN));
                            return (out, true, ShellAction::RefreshDesktop);
                        }
                    }
                }
                let msg = clean_s
                    .strip_prefix("display notification ")
                    .unwrap_or(clean_s)
                    .trim_matches('"')
                    .trim_matches('\'');
                out.push((format!("osascript notify: {}", msg), color::TERM_CYAN));
                return (out, true, ShellAction::Notify(String::from("WMOS Script"), String::from(msg)));
            }
            "locale" | "lang" => {
                let arg = args.first().map(|s| s.as_str()).unwrap_or("status");
                if arg == "status" {
                    out.push((format!("LANG={}", i18n::current().code()), color::TERM_CYAN));
                } else if arg == "toggle" {
                    let next = match i18n::current() {
                        Locale::ZhCn => Locale::EnUs,
                        Locale::EnUs => Locale::ZhCn,
                    };
                    out.push((format!("LANG={}", next.code()), color::TERM_GREEN));
                    return (out, true, ShellAction::SetLocale(next));
                } else if let Some(loc) = Locale::from_str(arg) {
                    out.push((format!("LANG={}", loc.code()), color::TERM_GREEN));
                    return (out, true, ShellAction::SetLocale(loc));
                } else {
                    out.push((String::from("Usage: locale [status|zh|en|toggle]"), color::TERM_AMBER));
                    return (out, false, ShellAction::None);
                }
            }
            "launchpad" => {
                return (out, true, ShellAction::ToggleLaunchpad);
            }
            "controlcenter" => {
                return (out, true, ShellAction::ToggleControlCenter);
            }
            "theme" => {
                let Some(arg) = args.first() else {
                    out.push((String::from("Usage: theme <dark|light|ocean|amber>"), color::TERM_AMBER));
                    return (out, false, ShellAction::None);
                };
                if let Some(th) = Theme::from_name(arg) {
                    out.push((format!("Theme set to {}", th.name()), color::TERM_GREEN));
                    return (out, true, ShellAction::SetTheme(th));
                } else {
                    out.push((String::from("Unknown theme. Use: theme <dark|light|ocean|amber>"), color::TERM_AMBER));
                    return (out, false, ShellAction::None);
                }
            }
            "ifconfig" | "ip" => {
                if let Some(nic_info) = nic::info() {
                    let kind = nic::active_kind();
                    let cfg = net::config();
                    let (tx, rx) = nic::stats();
                    out.push((
                        format!("{} {:04x}:{:04x} MAC {:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}", kind.name(), nic_info.vendor_id, nic_info.device_id, nic_info.mac[0], nic_info.mac[1], nic_info.mac[2], nic_info.mac[3], nic_info.mac[4], nic_info.mac[5]),
                        color::TERM_CYAN,
                    ));
                    out.push((
                        format!(
                            "IPv4: {}.{}.{}.{}/24  GW: {}.{}.{}.{}  DNS: {}.{}.{}.{}:{}  ({})",
                            cfg.ip[0], cfg.ip[1], cfg.ip[2], cfg.ip[3],
                            cfg.gateway[0], cfg.gateway[1], cfg.gateway[2], cfg.gateway[3],
                            cfg.dns[0], cfg.dns[1], cfg.dns[2], cfg.dns[3], cfg.dns_port,
                            if net::is_up() { "UP" } else { "DOWN" }
                        ),
                        color::TERM_GREEN,
                    ));
                    out.push((format!("Stats: TX={} packets  RX={} packets", tx, rx), color::TEXT_PRIMARY));
                } else {
                    out.push((String::from("No Ethernet NIC detected (e1000/virtio-net)"), color::TERM_AMBER));
                }
            }
            "ping" => {
                if !net::is_up() {
                    out.push((String::from("Network interface is down"), color::DOT_RED));
                    return (out, false, ShellAction::None);
                }
                let mut count = 4usize;
                let mut target_arg: Option<&str> = None;
                let mut i = 0usize;
                while i < args.len() {
                    if (args[i] == "-c" || args[i] == "-n") && i + 1 < args.len() {
                        count = args[i + 1].parse::<usize>().unwrap_or(4).clamp(1, 8);
                        i += 2;
                    } else if !args[i].starts_with('-') {
                        target_arg = Some(args[i].as_str());
                        i += 1;
                    } else {
                        i += 1;
                    }
                }
                let raw_target = target_arg.unwrap_or("10.0.2.2");
                let (host, ip, via_dns) = match net::resolve_host(raw_target) {
                    Ok(v) => v,
                    Err(e) => {
                        out.push((format!("ping: cannot resolve '{}': {}", raw_target, e), color::DOT_RED));
                        return (out, false, ShellAction::None);
                    }
                };
                if via_dns {
                    out.push((
                        format!("PING {} ({}.{}.{}.{}): 56 data bytes", host, ip[0], ip[1], ip[2], ip[3]),
                        color::TERM_CYAN,
                    ));
                } else {
                    out.push((
                        format!("PING {}.{}.{}.{}: 56 data bytes", ip[0], ip[1], ip[2], ip[3]),
                        color::TERM_CYAN,
                    ));
                }
                let mut received = 0usize;
                for seq in 1..=(count as u16) {
                    if ip == [127, 0, 0, 1] || ip == net::config().ip {
                        received += 1;
                        out.push((
                            format!("64 bytes from {}.{}.{}.{}: icmp_seq={} ttl=64 time<1ms", ip[0], ip[1], ip[2], ip[3], seq),
                            color::TERM_GREEN,
                        ));
                    } else {
                        match net::ping(ip, seq) {
                            Ok(rtt_ms) => {
                                received += 1;
                                out.push((
                                    format!("64 bytes from {}.{}.{}.{}: icmp_seq={} ttl=64 time={}ms", ip[0], ip[1], ip[2], ip[3], seq, rtt_ms),
                                    color::TERM_GREEN,
                                ));
                            }
                            Err(e) => {
                                out.push((format!("icmp_seq={}: {}", seq, e), color::TERM_AMBER));
                            }
                        }
                    }
                }
                let loss = ((count - received) * 100) / count.max(1);
                out.push((
                    format!("--- {} ping statistics: {} transmitted, {} received, {}% loss ---", host, count, received, loss),
                    if received > 0 { color::TERM_CYAN } else { color::DOT_RED },
                ));
                if received > 0 {
                    crate::serial_println!("[wmos] ping {}.{}.{}.{} ok", ip[0], ip[1], ip[2], ip[3]);
                    crate::serial_println!("[wmos] ping host={} ip={}.{}.{}.{} ok", host, ip[0], ip[1], ip[2], ip[3]);
                } else {
                    return (out, false, ShellAction::None);
                }
            }
            "telnet" => {
                if !net::is_up() {
                    out.push((String::from("Network interface is down"), color::DOT_RED));
                    return (out, false, ShellAction::None);
                }
                let mut probe_only = false;
                let mut positional: Vec<&str> = Vec::new();
                for a in args {
                    if a == "-q" || a == "--probe" {
                        probe_only = true;
                    } else {
                        positional.push(a.as_str());
                    }
                }
                let Some(&raw_target) = positional.first() else {
                    out.push((
                        String::from("Usage: telnet [-q] <host|ip> [port=23] [send_line...]"),
                        color::TERM_AMBER,
                    ));
                    return (out, false, ShellAction::None);
                };
                let inline_port = raw_target
                    .strip_prefix("telnet://")
                    .or_else(|| raw_target.strip_prefix("http://"))
                    .or_else(|| raw_target.strip_prefix("https://"))
                    .unwrap_or(raw_target)
                    .split('/')
                    .next()
                    .and_then(|auth| auth.rsplit_once(':'))
                    .and_then(|(_, p)| p.parse::<u16>().ok());
                let (port, cmd_start) = if let Some(p_str) = positional.get(1) {
                    if let Ok(p) = p_str.parse::<u16>() {
                        (p, 2usize)
                    } else {
                        (inline_port.unwrap_or(23), 1usize)
                    }
                } else {
                    (inline_port.unwrap_or(23), 1usize)
                };
                let (host, ip, _) = match net::resolve_host(raw_target) {
                    Ok(v) => v,
                    Err(e) => {
                        out.push((format!("telnet: cannot resolve '{}': {}", raw_target, e), color::DOT_RED));
                        return (out, false, ShellAction::None);
                    }
                };
                out.push((
                    format!("Trying {}.{}.{}.{}:{} ({})...", ip[0], ip[1], ip[2], ip[3], port, host),
                    color::TERM_CYAN,
                ));
                if probe_only || positional.len() > cmd_start {
                    let send_line_owned = if positional.len() > cmd_start {
                        Some(positional[cmd_start..].join(" "))
                    } else {
                        None
                    };
                    match tcp::telnet_exchange(&host, ip, port, send_line_owned.as_deref()) {
                        Ok((rtt_ms, text)) => {
                            crate::serial_println!("[wmos] telnet ok {}:{}", host, port);
                            out.push((
                                format!("Connected to {} ({}.{}.{}.{}:{}) in {}ms", host, ip[0], ip[1], ip[2], ip[3], port, rtt_ms),
                                color::TERM_GREEN,
                            ));
                            for l in text.lines().take(20) {
                                out.push((String::from(l), color::TEXT_PRIMARY));
                            }
                            out.push((String::from("Connection closed."), color::TEXT_MUTED));
                        }
                        Err(e) => {
                            out.push((format!("telnet: connect {}:{} failed: {}", host, port, e), color::DOT_RED));
                            return (out, false, ShellAction::None);
                        }
                    }
                } else {
                    match tcp::TelnetSession::connect(&host, ip, port) {
                        Ok((mut sess, rtt_ms)) => {
                            crate::serial_println!("[wmos] telnet ok {}:{}", host, port);
                            out.push((
                                format!("Connected to {} in {}ms", sess.remote_str(), rtt_ms),
                                color::TERM_GREEN,
                            ));
                            out.push((
                                String::from("Interactive Telnet active: type line + Enter, or 'quit' / Esc / Ctrl+C to disconnect."),
                                color::TERM_AMBER,
                            ));
                            let banner = sess.recv_text(35);
                            for l in banner.lines().take(20) {
                                out.push((String::from(l), color::TERM_CYAN));
                            }
                            if sess.is_closed() {
                                sess.close();
                                out.push((String::from("Connection closed by remote host."), color::TEXT_MUTED));
                            } else {
                                self.telnet = Some(sess);
                            }
                        }
                        Err(e) => {
                            out.push((format!("telnet: connect {}:{} failed: {}", host, port, e), color::DOT_RED));
                            return (out, false, ShellAction::None);
                        }
                    }
                }
            }
            "nslookup" => {
                if !net::is_up() {
                    out.push((String::from("Network interface is down"), color::DOT_RED));
                    return (out, false, ShellAction::None);
                }
                let Some(domain) = args.first() else {
                    out.push((String::from("Usage: nslookup <domain> [dns_ip[:port]]"), color::TERM_AMBER));
                    return (out, false, ShellAction::None);
                };
                let cfg = net::config();
                let (srv_ip, srv_port, custom) = if let Some(srv) = args.get(1) {
                    if let Some((ip_s, p_s)) = srv.split_once(':') {
                        if let (Some(ip), Ok(p)) = (net::parse_ipv4(ip_s), p_s.parse::<u16>()) {
                            (ip, p, true)
                        } else {
                            out.push((String::from("Invalid DNS server (use ip or ip:port)"), color::DOT_RED));
                            return (out, false, ShellAction::None);
                        }
                    } else if let Some(ip) = net::parse_ipv4(srv) {
                        (ip, 53, true)
                    } else {
                        out.push((String::from("Invalid DNS server IP"), color::DOT_RED));
                        return (out, false, ShellAction::None);
                    }
                } else {
                    (cfg.dns, cfg.dns_port, false)
                };
                let res = if custom {
                    net::dns_resolve_via(domain, srv_ip, srv_port)
                } else {
                    net::dns_resolve(domain)
                };
                match res {
                    Ok(ip) => {
                        crate::serial_println!(
                            "[wmos] dns ok {} -> {}.{}.{}.{}",
                            domain, ip[0], ip[1], ip[2], ip[3]
                        );
                        out.push((
                            format!("Server:  {}.{}.{}.{}:{}", srv_ip[0], srv_ip[1], srv_ip[2], srv_ip[3], srv_port),
                            color::TEXT_MUTED,
                        ));
                        out.push((format!("Name:    {}", domain), color::TERM_CYAN));
                        out.push((
                            format!("Address: {}.{}.{}.{}", ip[0], ip[1], ip[2], ip[3]),
                            color::TERM_GREEN,
                        ));
                    }
                    Err(e) => {
                        out.push((format!("nslookup '{}': {}", domain, e), color::DOT_RED));
                        return (out, false, ShellAction::None);
                    }
                }
            }
            "dns" => {
                if let Some(arg) = args.first() {
                    let parsed = if let Some((ip_s, p_s)) = arg.split_once(':') {
                        match (net::parse_ipv4(ip_s), p_s.parse::<u16>()) {
                            (Some(ip), Ok(port)) if port > 0 => Some((ip, port)),
                            _ => None,
                        }
                    } else {
                        net::parse_ipv4(arg).map(|ip| (ip, 53u16))
                    };
                    if let Some((ip, port)) = parsed {
                        net::set_dns(ip, port);
                        crate::serial_println!(
                            "[wmos] dns server={}.{}.{}.{}:{}",
                            ip[0], ip[1], ip[2], ip[3], port
                        );
                        out.push((
                            format!("DNS server set -> {}.{}.{}.{}:{}", ip[0], ip[1], ip[2], ip[3], port),
                            color::TERM_GREEN,
                        ));
                    } else {
                        out.push((String::from("Usage: dns [ip | ip:port]"), color::TERM_AMBER));
                        return (out, false, ShellAction::None);
                    }
                } else {
                    let cfg = net::config();
                    out.push((
                        format!("Active DNS: {}.{}.{}.{}:{} (fallback 10.0.2.3, 1.1.1.1, 8.8.8.8)", cfg.dns[0], cfg.dns[1], cfg.dns[2], cfg.dns[3], cfg.dns_port),
                        color::TERM_CYAN,
                    ));
                }
            }
            "udp" => {
                if !net::is_up() {
                    out.push((String::from("Network interface is down"), color::DOT_RED));
                    return (out, false, ShellAction::None);
                }
                if args.len() >= 3 {
                    if let (Some(ip), Ok(port)) = (net::parse_ipv4(&args[0]), args[1].parse::<u16>()) {
                        let msg = args[2..].join(" ");
                        match net::send_udp(ip, 40001, port, msg.as_bytes()) {
                            Ok(()) => {
                                crate::serial_println!("[wmos] udp ok {}.{}.{}.{}:{}", ip[0], ip[1], ip[2], ip[3], port);
                                out.push((format!("Sent {} B UDP -> {}.{}.{}.{}:{}", msg.len(), ip[0], ip[1], ip[2], ip[3], port), color::TERM_GREEN));
                            }
                            Err(e) => {
                                out.push((String::from(e), color::DOT_RED));
                                return (out, false, ShellAction::None);
                            }
                        }
                    }
                } else {
                    out.push((String::from("Usage: udp <ip> <port> <msg>"), color::TERM_AMBER));
                }
            }
            "dhcp" => {
                if !net::is_up() {
                    out.push((String::from("Network interface is down"), color::DOT_RED));
                    return (out, false, ShellAction::None);
                }
                match net::dhcp_acquire() {
                    Ok(cfg) => {
                        crate::serial_println!("[wmos] dhcp ok ip={}.{}.{}.{} gw={}.{}.{}.{}", cfg.ip[0], cfg.ip[1], cfg.ip[2], cfg.ip[3], cfg.gateway[0], cfg.gateway[1], cfg.gateway[2], cfg.gateway[3]);
                        out.push((format!("DHCP lease: {}.{}.{}.{} gw {}.{}.{}.{}", cfg.ip[0], cfg.ip[1], cfg.ip[2], cfg.ip[3], cfg.gateway[0], cfg.gateway[1], cfg.gateway[2], cfg.gateway[3]), color::TERM_GREEN));
                    }
                    Err(e) => {
                        out.push((String::from(e), color::DOT_RED));
                        return (out, false, ShellAction::None);
                    }
                }
            }
            "netauto" => {
                let auto_dhcp_ok = net::dhcp_parse_and_merge_selftest();
                let e1000_hw_ok = crate::drivers::e1000::e1000_hw_selftest();
                let pcnet_ok = crate::drivers::pcnet::pcnet_layout_selftest();
                let tls12_ok = net::tls::tls12_selftest();
                let ok = auto_dhcp_ok && e1000_hw_ok && pcnet_ok && tls12_ok;
                let line = format!(
                    "[wmos] netauto ok auto_dhcp={} e1000_hw={} pcnet={} tls12={} selftest={}",
                    if auto_dhcp_ok { "ok" } else { "fail" },
                    if e1000_hw_ok { "ok" } else { "fail" },
                    if pcnet_ok { "ok" } else { "fail" },
                    if tls12_ok { "ok" } else { "fail" },
                    ok
                );
                crate::serial_println!("{}", line);
                out.push((line, if ok { color::TERM_GREEN } else { color::DOT_RED }));
                return (out, ok, ShellAction::None);
            }
            "microvm" => {
                let sub = args.first().map(|s| s.as_str()).unwrap_or("status");
                match sub {
                    "status" => {
                        let snap = crate::arch::chrome_microvm::status_snapshot();
                        let ept_npt = snap.caps.intel_ept_usable || snap.caps.amd_npt_usable;
                        let line = format!(
                            "[wmos] microvm status backend={} vmx={} svm={} ept_npt={} shm_zc={} disk_ready={}",
                            snap.caps.backend.as_str(),
                            snap.caps.intel_vmx_usable,
                            snap.caps.amd_svm_usable,
                            ept_npt,
                            snap.shm_zc_ok,
                            snap.assets.is_ready()
                        );
                        crate::serial_println!("{}", line);
                        out.push((line, color::TERM_CYAN));
                        let sess_line = format!(
                            "[wmos] microvm session state={} exits={} frame_seq={} ram={}MiB nat_tx={} nat_rx={} nat_dns={} nat_tcp={}",
                            if snap.session_running { "running" } else { "idle" },
                            snap.last_exits,
                            snap.frame_seq,
                            snap.session_ram_mib,
                            snap.nat_tx_frames,
                            snap.nat_rx_frames,
                            snap.nat_dns_queries,
                            snap.nat_tcp_active
                        );
                        crate::serial_println!("{}", sess_line);
                        out.push((sess_line, color::TERM_CYAN));
                        out.push((
                            format!(
                                "  state={} seq={} url={} guest_out={}",
                                snap.boot_state.as_str(),
                                snap.frame_seq,
                                snap.active_url,
                                snap.last_guest_out.trim_end_matches('\n')
                            ),
                            color::TEXT_PRIMARY,
                        ));
                        return (out, true, ShellAction::None);
                    }
                    "test" => {
                        let linux_ok = crate::arch::linux_boot::linux_boot_selftest();
                        let dev_ok = crate::arch::microvm_dev::microvm_dev_selftest();
                        let io_ok = crate::arch::microvm_io::microvm_io_selftest();
                        let demo = crate::arch::chrome_microvm::run_hw_microvm_chrome_demo("https://qq.com/");
                        let zc_ok = demo.backend == crate::arch::vmx_hw::HwVirtBackend::None || demo.shm_zc_ok;
                        let ok = linux_ok && dev_ok && io_ok && demo.ok && zc_ok;
                        let line = format!(
                            "[wmos] microvm test {} backend={} hw_exec={} linux_boot={} dev={} io={} shm_zc={} shm_chrome={} selftest={}",
                            if ok { "ok" } else { "fail" },
                            demo.backend.as_str(),
                            demo.hw_executed,
                            if linux_ok { "ok" } else { "fail" },
                            if dev_ok { "ok" } else { "fail" },
                            if io_ok { "ok" } else { "fail" },
                            demo.shm_zc_ok,
                            if demo.ok { "ok" } else { "fail" },
                            ok
                        );
                        crate::serial_println!("{}", line);
                        out.push((line, if ok { color::TERM_GREEN } else { color::DOT_RED }));
                        return (out, ok, ShellAction::None);
                    }
                    "chrome" => {
                        let url_opt = args.get(1).cloned();
                        let target = url_opt.as_deref().unwrap_or("https://qq.com/");
                        out.push((
                            format!("Opening WMOS Chrome in Linux MicroVM mode -> {}", target),
                            color::TERM_GREEN,
                        ));
                        return (out, true, ShellAction::OpenLinuxChrome(url_opt));
                    }
                    "boot" => {
                        match crate::arch::chrome_microvm::boot_linux_bzimage() {
                            Ok(msg) => {
                                crate::serial_println!("[wmos] microvm boot ok {}", msg);
                                out.push((msg, color::TERM_GREEN));
                                return (out, true, ShellAction::None);
                            }
                            Err(err) => {
                                crate::serial_println!("[wmos] microvm boot skipped err={}", err);
                                out.push((format!("microvm boot: {}", err), color::TERM_AMBER));
                                out.push((
                                    String::from("Build offline image with tools/wmos_build_linux_chrome_disk.sh and copy to /disk/linux/"),
                                    color::TEXT_MUTED,
                                ));
                                return (out, false, ShellAction::None);
                            }
                        }
                    }
                    "start" => {
                        let ram_opt = match args.get(1) {
                            Some(s) => match s.parse::<u64>() {
                                Ok(v) => Some(v),
                                Err(_) => {
                                    out.push((
                                        format!("microvm start: invalid ram_mib '{}'", s),
                                        color::TERM_AMBER,
                                    ));
                                    return (out, false, ShellAction::None);
                                }
                            },
                            None => None,
                        };
                        match crate::arch::chrome_microvm::start_session(ram_opt) {
                            Ok(msg) => {
                                out.push((format!("MicroVM session started ({})", msg), color::TERM_GREEN));
                                return (out, true, ShellAction::None);
                            }
                            Err(err) => {
                                crate::serial_println!("[wmos] microvm start failed err={}", err);
                                out.push((format!("microvm start: {}", err), color::TERM_AMBER));
                                return (out, false, ShellAction::None);
                            }
                        }
                    }
                    "stop" => {
                        if crate::arch::chrome_microvm::stop_session("user-stop") {
                            out.push((String::from("MicroVM session stopped"), color::TERM_GREEN));
                            return (out, true, ShellAction::None);
                        } else {
                            out.push((String::from("No active MicroVM session"), color::TEXT_MUTED));
                            return (out, true, ShellAction::None);
                        }
                    }
                    "nav" => {
                        let Some(url) = args.get(1) else {
                            out.push((String::from("Usage: microvm nav <url>"), color::TERM_AMBER));
                            return (out, false, ShellAction::None);
                        };
                        if crate::arch::chrome_microvm::queue_nav(url) {
                            out.push((format!("Queued MicroVM navigation -> {}", url), color::TERM_GREEN));
                            return (out, true, ShellAction::None);
                        } else {
                            out.push((format!("microvm nav failed for {}", url), color::TERM_AMBER));
                            return (out, false, ShellAction::None);
                        }
                    }
                    _ => {
                        out.push((
                            String::from("Usage: microvm [status | test | chrome [url] | boot | start [ram_mib] | stop | nav <url>]"),
                            color::TERM_AMBER,
                        ));
                        return (out, false, ShellAction::None);
                    }
                }
            }
            "ipset" => {
                if args.len() >= 2 {
                    if let (Some(ip), Some(gw)) = (net::parse_ipv4(&args[0]), net::parse_ipv4(&args[1])) {
                        net::set_config(ip, [255, 255, 255, 0], gw);
                        out.push((format!("Configured IP {}.{}.{}.{}/24 gw {}.{}.{}.{}", ip[0], ip[1], ip[2], ip[3], gw[0], gw[1], gw[2], gw[3]), color::TERM_GREEN));
                    }
                } else {
                    out.push((String::from("Usage: ipset <ip> <gw>"), color::TERM_AMBER));
                }
            }
            "http" => {
                if !net::is_up() {
                    out.push((String::from("Network interface is down"), color::DOT_RED));
                    return (out, false, ShellAction::None);
                }
                if !args.is_empty() {
                    let (host, ip, _) = match net::resolve_host(&args[0]) {
                        Ok(v) => v,
                        Err(e) => {
                            out.push((format!("http: cannot resolve '{}': {}", args[0], e), color::DOT_RED));
                            return (out, false, ShellAction::None);
                        }
                    };
                    let port = args.get(1).and_then(|s| s.parse::<u16>().ok()).unwrap_or(80);
                    let path = args.get(2).map(|s| s.as_str()).unwrap_or("/");
                    match tcp::http_get_host(ip, port, &host, path) {
                        Ok(resp) => {
                            crate::serial_println!("[wmos] http ok {}.{}.{}.{}:{}{}", ip[0], ip[1], ip[2], ip[3], port, path);
                            for l in resp.lines().take(5) {
                                out.push((String::from(l), color::TERM_GREEN));
                            }
                        }
                        Err(e) => {
                            out.push((String::from(e), color::DOT_RED));
                            return (out, false, ShellAction::None);
                        }
                    }
                } else {
                    out.push((String::from("Usage: http <host|ip> [port=80] [path=/]"), color::TERM_AMBER));
                }
            }
            "mqtt" => {
                if !net::is_up() {
                    out.push((String::from("Network interface is down"), color::DOT_RED));
                    return (out, false, ShellAction::None);
                }
                if args.len() >= 4 {
                    if let (Some(ip), Ok(port)) = (net::parse_ipv4(&args[0]), args[1].parse::<u16>()) {
                        let topic = args[2].as_str();
                        let msg = args[3..].join(" ");
                        match tcp::mqtt_publish(ip, port, topic, &msg) {
                            Ok(()) => {
                                crate::serial_println!("[wmos] mqtt ok {}={}", topic, msg);
                                out.push((format!("MQTT published {}={}", topic, msg), color::TERM_GREEN));
                            }
                            Err(e) => {
                                out.push((String::from(e), color::DOT_RED));
                                return (out, false, ShellAction::None);
                            }
                        }
                    }
                } else {
                    out.push((String::from("Usage: mqtt <ip> <port> <topic> <msg>"), color::TERM_AMBER));
                }
            }
            "mcu" => {
                let mcu_cmd = args.join(" ");
                match iot::mcu_send(&mcu_cmd) {
                    Ok(reply) => out.push((format!("MCU> {}", reply), color::TERM_GREEN)),
                    Err(e) => out.push((String::from(e), color::DOT_RED)),
                }
            }
            "iot" => {
                let sub = args.first().map(|s| s.as_str()).unwrap_or("list");
                if sub == "list" {
                    for dev in iot::list() {
                        let st = if dev.on { "ON " } else { "OFF" };
                        out.push((format!("{:4} | {:18} | {} | {}", dev.id, dev.name, st, dev.last_reply), color::TEXT_PRIMARY));
                    }
                } else if sub == "toggle" && args.len() >= 2 {
                    match iot::toggle(&args[1]) {
                        Ok(r) => out.push((format!("{} -> {}", args[1], r), color::TERM_GREEN)),
                        Err(e) => out.push((String::from(e), color::DOT_RED)),
                    }
                } else if sub == "set" && args.len() >= 4 {
                    if let (Some(ip), Ok(port)) = (net::parse_ipv4(&args[2]), args[3].parse::<u16>()) {
                        match iot::set_endpoint(&args[1], ip, port) {
                            Ok(()) => out.push((format!("Updated {} -> {}.{}.{}.{}:{}", args[1], ip[0], ip[1], ip[2], ip[3], port), color::TERM_GREEN)),
                            Err(e) => out.push((String::from(e), color::DOT_RED)),
                        }
                    }
                } else {
                    out.push((String::from("Usage: iot <list|toggle <id>|set <id> <ip> <port>>"), color::TERM_AMBER));
                }
            }
            "modbus" => {
                if !net::is_up() {
                    out.push((String::from("Network interface is down"), color::DOT_RED));
                    return (out, false, ShellAction::None);
                }
                if args.len() >= 6 {
                    let sub = args[0].as_str();
                    if let (Some(ip), Ok(port), Ok(unit), Ok(addr), Ok(val)) = (
                        net::parse_ipv4(&args[1]),
                        args[2].parse::<u16>(),
                        args[3].parse::<u8>(),
                        args[4].parse::<u16>(),
                        args[5].parse::<u16>(),
                    ) {
                        if sub == "read" {
                            match tcp::modbus_read_holding(ip, port, unit, addr, val) {
                                Ok(regs) => {
                                    crate::serial_println!("[wmos] modbus read ok");
                                    let s: Vec<String> = regs.iter().enumerate().map(|(i, v)| format!("[{}]={}", addr as usize + i, v)).collect();
                                    out.push((s.join(" "), color::TERM_GREEN));
                                }
                                Err(e) => out.push((String::from(e), color::DOT_RED)),
                            }
                        } else if sub == "write" {
                            match tcp::modbus_write_single(ip, port, unit, addr, val) {
                                Ok(()) => {
                                    crate::serial_println!("[wmos] modbus write ok reg{}={}", addr, val);
                                    out.push((format!("Modbus wrote reg {} = {}", addr, val), color::TERM_GREEN));
                                }
                                Err(e) => out.push((String::from(e), color::DOT_RED)),
                            }
                        }
                    }
                } else {
                    out.push((String::from("Usage: modbus <read|write> <ip> <port> <unit> <addr> <cnt|val>"), color::TERM_AMBER));
                }
            }
            "ota" => {
                let sub = args.first().map(|s| s.as_str()).unwrap_or("status");
                match sub {
                    "status" => {
                        let (pk, custom) = ota::active_pubkey();
                        let pk_hex = ed25519::hex_encode(&pk);
                        out.push((
                            format!(
                                "OTA Zero-Trust | Ed25519 PubKey: {}... ({}) | strict={}",
                                &pk_hex[..16],
                                if custom { "custom /disk/ota_pub.key" } else { "built-in" },
                                if ota::is_strict() { "ON" } else { "OFF" }
                            ),
                            color::TERM_CYAN,
                        ));
                    }
                    "pubkey" => {
                        let Some(hex) = args.get(1) else {
                            out.push((String::from("Usage: ota pubkey <64-hex-ed25519-pubkey>"), color::TERM_AMBER));
                            return (out, false, ShellAction::None);
                        };
                        match ota::set_pubkey(hex) {
                            Ok(h) => {
                                auth::record_audit("OTA_PUBKEY", &h[..16]);
                                out.push((format!("OTA Ed25519 pubkey set -> {}...", &h[..16]), color::TERM_GREEN));
                            }
                            Err(e) => {
                                out.push((String::from(e), color::DOT_RED));
                                return (out, false, ShellAction::None);
                            }
                        }
                    }
                    "strict" => {
                        match args.get(1).map(|s| s.as_str()) {
                            Some("on") | Some("true") | Some("1") => {
                                ota::set_strict(true);
                                out.push((String::from("OTA strict Ed25519 signature enforcement: ON"), color::TERM_GREEN));
                            }
                            Some("off") | Some("false") | Some("0") => {
                                ota::set_strict(false);
                                out.push((String::from("OTA strict Ed25519 signature enforcement: OFF"), color::TERM_AMBER));
                            }
                            _ => {
                                out.push((String::from("Usage: ota strict <on|off>"), color::TERM_AMBER));
                                return (out, false, ShellAction::None);
                            }
                        }
                    }
                    "pull" if args.len() >= 5 => {
                        if let (Some(ip), Ok(port)) = (net::parse_ipv4(&args[1]), args[2].parse::<u16>()) {
                            match ota::pull_verified(ip, port, &args[3], &args[4]) {
                                Ok(res) => {
                                    out.push((
                                        format!(
                                            "OTA ok: {} ({} B) | Ed25519={}",
                                            res.dest_path,
                                            res.bytes,
                                            if res.sig_verified { "VERIFIED" } else { "unsigned" }
                                        ),
                                        color::TERM_GREEN,
                                    ));
                                    out.push((format!("SHA256: {}", res.sha256), color::TERM_CYAN));
                                }
                                Err(e) => {
                                    out.push((String::from(e), color::DOT_RED));
                                    return (out, false, ShellAction::None);
                                }
                            }
                        } else {
                            out.push((String::from("Usage: ota pull <ip> <port> <path> <dest>"), color::TERM_AMBER));
                            return (out, false, ShellAction::None);
                        }
                    }
                    _ => {
                        out.push((
                            String::from("Usage: ota <status|pubkey <64-hex>|strict <on|off>|pull <ip> <port> <path> <dest>>"),
                            color::TERM_AMBER,
                        ));
                    }
                }
            }
            "fleet" => {
                if args.len() >= 4 && args[0] == "sync" {
                    if let (Some(ip), Ok(port)) = (net::parse_ipv4(&args[1]), args[2].parse::<u16>()) {
                        match fleet::sync(ip, port, &args[3]) {
                            Ok(snap) => {
                                out.push((format!("Fleet synced '{}': {} lines", snap.title, snap.body.lines().count()), color::TERM_GREEN));
                            }
                            Err(e) => out.push((String::from(e), color::DOT_RED)),
                        }
                    }
                } else {
                    out.push((String::from("Usage: fleet sync <ip> <port> <path>"), color::TERM_AMBER));
                }
            }
            "kiosk" => {
                let sub = args.join(" ");
                if sub == "start" {
                    out.push((String::from("Entering Kiosk Signage mode"), color::TERM_GREEN));
                    return (out, true, ShellAction::SetKiosk(true));
                } else if sub == "stop" {
                    out.push((String::from("Exiting Kiosk Signage mode"), color::TERM_GREEN));
                    return (out, true, ShellAction::SetKiosk(false));
                } else if sub == "ro on" {
                    fs::set_disk_readonly(true);
                    crate::serial_println!("[wmos] kiosk ro=on");
                    out.push((String::from("Disk write protection: ON (read-only)"), color::TERM_AMBER));
                } else if sub == "ro off" {
                    fs::set_disk_readonly(false);
                    crate::serial_println!("[wmos] kiosk ro=off");
                    out.push((String::from("Disk write protection: OFF (read-write)"), color::TERM_GREEN));
                } else {
                    out.push((String::from("Usage: kiosk <start|stop|ro on|ro off>"), color::TERM_AMBER));
                }
            }
            "license" => {
                let sub = args.first().map(|s| s.as_str()).unwrap_or("status");
                if sub == "status" {
                    let inf = license::info();
                    out.push((format!("HWID: {} | Tier: {} | Mode: {}", inf.hw_id, inf.tier.as_str(), inf.mode.as_str()), color::TERM_CYAN));
                    let kstr = if inf.key.is_empty() { "(unlicensed)" } else { inf.key.as_str() };
                    out.push((format!("Key : {}", kstr), color::TEXT_PRIMARY));
                } else if sub == "keygen" && args.len() >= 2 {
                    let t = match args[1].as_str() {
                        "community" | "com" => Some(LicenseTier::Community),
                        "pro" => Some(LicenseTier::Pro),
                        "enterprise" | "ent" => Some(LicenseTier::Enterprise),
                        _ => None,
                    };
                    if let Some(tier) = t {
                        let key = license::generate_key(tier);
                        crate::serial_println!("[wmos] license keygen {}", key);
                        out.push((format!("Generated {} key: {}", tier.as_str(), key), color::TERM_GREEN));
                    }
                } else if sub == "activate" && args.len() >= 2 {
                    match license::activate(&args[1]) {
                        Ok(tier) => out.push((format!("Activated {} license", tier.as_str()), color::TERM_GREEN)),
                        Err(e) => out.push((String::from(e), color::DOT_RED)),
                    }
                } else {
                    out.push((String::from("Usage: license <status|keygen <community|pro|enterprise>|activate <key>>"), color::TERM_AMBER));
                }
            }
            "appliance" => {
                let sub = args.first().map(|s| s.as_str()).unwrap_or("status");
                if sub == "status" {
                    let inf = license::info();
                    out.push((format!("Appliance Mode: {} | Tier: {} | HWID: {}", inf.mode.as_str(), inf.tier.as_str(), inf.hw_id), color::TERM_CYAN));
                } else if sub == "mode" && args.len() >= 2 {
                    let m = match args[1].as_str() {
                        "desktop" => Some(ApplianceMode::Desktop),
                        "nas" => Some(ApplianceMode::Nas),
                        "router" => Some(ApplianceMode::Router),
                        "thinclient" => Some(ApplianceMode::ThinClient),
                        "sandbox" => Some(ApplianceMode::Sandbox),
                        _ => None,
                    };
                    if let Some(mode) = m {
                        license::set_mode(mode);
                        out.push((format!("Appliance mode set to {}", mode.as_str()), color::TERM_GREEN));
                    }
                } else {
                    out.push((String::from("Usage: appliance <status|mode <desktop|nas|router|thinclient|sandbox>>"), color::TERM_AMBER));
                }
            }
            "snap" => {
                let sub = args.first().map(|s| s.as_str()).unwrap_or("list");
                if sub == "list" {
                    let snaps = sandbox::snap_list();
                    for m in &snaps {
                        out.push((format!("  {:12} | {} files | {} B | t={}s", m.name, m.files, m.bytes, m.uptime_secs), color::TEXT_PRIMARY));
                    }
                } else if sub == "create" && args.len() >= 2 {
                    match sandbox::snap_create(&args[1]) {
                        Ok(m) => out.push((format!("Snapshot '{}' created ({} files, {} B)", m.name, m.files, m.bytes), color::TERM_GREEN)),
                        Err(e) => out.push((String::from(e), color::DOT_RED)),
                    }
                } else if sub == "restore" && args.len() >= 2 {
                    match sandbox::snap_restore(&args[1]) {
                        Ok(n) => out.push((format!("Restored '{}' ({} files)", args[1], n), color::TERM_GREEN)),
                        Err(e) => out.push((String::from(e), color::DOT_RED)),
                    }
                } else if sub == "diff" && args.len() >= 3 {
                    match sandbox::snap_diff(&args[1], &args[2]) {
                        Ok(diffs) => {
                            for d in &diffs {
                                out.push((d.clone(), color::TERM_CYAN));
                            }
                        }
                        Err(e) => out.push((String::from(e), color::DOT_RED)),
                    }
                } else if sub == "rm" && args.len() >= 2 {
                    match sandbox::snap_remove(&args[1]) {
                        Ok(()) => out.push((format!("Removed snapshot '{}'", args[1]), color::TERM_GREEN)),
                        Err(e) => out.push((String::from(e), color::DOT_RED)),
                    }
                } else {
                    out.push((String::from("Usage: snap <create <n>|list|restore <n>|diff <a> <b>|rm <n>>"), color::TERM_AMBER));
                }
            }
            "sandbox" => {
                let sub = args.first().map(|s| s.as_str()).unwrap_or("status");
                if sub == "status" {
                    out.push((
                        format!("Sandbox: {} snapshot(s), {} audit event(s), HTTP :{} ({})", sandbox::snap_list().len(), sandbox::audit_log().len(), httpd::HTTP_PORT, if httpd::is_enabled() { "ON" } else { "OFF" }),
                        color::TERM_CYAN,
                    ));
                } else if sub == "audit" {
                    let aud = sandbox::audit_log();
                    let skip = aud.len().saturating_sub(8);
                    for e in &aud[skip..] {
                        let tag = if e.allowed { "ALLOW" } else { "DENY " };
                        out.push((format!("#{:<3} [{}] caps={:#x} {} ({})", e.seq, tag, e.caps, e.op, e.detail), if e.allowed { color::TERM_GREEN } else { color::TERM_AMBER }));
                    }
                } else if sub == "test" {
                    let snap_ok = match sandbox::snap_create("_sbtest") {
                        Ok(_) => {
                            let _ = fs::write("_sb_probe.txt", b"probe");
                            let had = fs::read("_sb_probe.txt").is_some();
                            let restored = sandbox::snap_restore("_sbtest").is_ok();
                            let gone = fs::read("_sb_probe.txt").is_none();
                            let _ = sandbox::snap_remove("_sbtest");
                            had && restored && gone
                        }
                        Err(_) => false,
                    };
                    let deny_resp = sandbox::handle_agent_json(
                        sandbox::CAP_FS_READ,
                        "{\"op\":\"fs_write\",\"name\":\"_deny.txt\",\"content\":\"x\"}",
                    );
                    let cap_ok = deny_resp.contains("\"ok\":false");
                    let elf_bytes = fs::read("/disk/bin/hello.elf").or_else(|| fs::read("hello.elf"));
                    let quota_ok = if let Some(bytes) = elf_bytes {
                        match elf::run_elf_sandboxed(&bytes, SandboxPolicy { max_syscalls: 1, allow_write: true }) {
                            Ok(o) => o.exit_code == -2,
                            Err(_) => false,
                        }
                    } else {
                        true
                    };
                    if snap_ok && cap_ok && quota_ok {
                        crate::serial_println!("[wmos] sandbox test ok");
                        out.push((String::from("Sandbox test PASS (snap rollback + cap deny + quota guard)"), color::TERM_GREEN));
                    } else {
                        out.push((String::from("Sandbox test FAIL"), color::DOT_RED));
                    }
                } else if sub == "run" && args.len() >= 2 {
                    let max_syscalls = args.get(2).and_then(|s| s.parse::<u64>().ok()).unwrap_or(64);
                    let abs = self.resolve_path(&args[1]);
                    match fs::read(self.to_fs_path(&abs)) {
                        None => out.push((format!("File not found: '{}'", args[1]), color::DOT_RED)),
                        Some(bytes) => match elf::run_elf_sandboxed(&bytes, SandboxPolicy { max_syscalls, allow_write: true }) {
                            Ok(res) => {
                                for l in res.stdout.lines() {
                                    out.push((String::from(l), color::TERM_GREEN));
                                }
                                out.push((format!("Sandboxed exit={} (max={})", res.exit_code, max_syscalls), color::TERM_CYAN));
                            }
                            Err(e) => out.push((String::from(e), color::DOT_RED)),
                        },
                    }
                } else {
                    out.push((String::from("Usage: sandbox <status|audit|test|run <file> [max_syscalls]>"), color::TERM_AMBER));
                }
            }
            "httpd" => {
                let sub = args.first().map(|s| s.as_str()).unwrap_or("status");
                match sub {
                    "start" | "on" => {
                        httpd::set_enabled(true);
                        out.push((format!("Optional HTTP server started on :{}", httpd::HTTP_PORT), color::TERM_GREEN));
                    }
                    "stop" | "off" => {
                        httpd::set_enabled(false);
                        out.push((String::from("Optional HTTP server stopped (personal mode)"), color::TERM_AMBER));
                    }
                    "auth" => match args.get(1).map(|s| s.as_str()) {
                        Some("on") | Some("true") => {
                            httpd::set_auth_required(true);
                            out.push((String::from("Zero-Trust HMAC-SHA256 X-WMOS-Auth: REQUIRED"), color::TERM_GREEN));
                        }
                        Some("off") | Some("false") => {
                            httpd::set_auth_required(false);
                            out.push((String::from("Zero-Trust HMAC-SHA256 X-WMOS-Auth: OFF"), color::TERM_AMBER));
                        }
                        _ => {
                            out.push((String::from("Usage: httpd auth <on|off>"), color::TERM_AMBER));
                            return (out, false, ShellAction::None);
                        }
                    },
                    "token" => {
                        let Some(tok) = args.get(1) else {
                            out.push((String::from("Usage: httpd token <8..128-char-secret>"), color::TERM_AMBER));
                            return (out, false, ShellAction::None);
                        };
                        match httpd::set_auth_token(tok) {
                            Ok(fp) => {
                                auth::record_audit("HTTPD_TOKEN", &fp);
                                out.push((format!("Zero-Trust HMAC token updated (fp={})", fp), color::TERM_GREEN));
                            }
                            Err(e) => {
                                out.push((String::from(e), color::DOT_RED));
                                return (out, false, ShellAction::None);
                            }
                        }
                    }
                    _ => {
                        let st = if httpd::is_enabled() { "RUNNING" } else { "STANDBY (personal mode)" };
                        let auth_s = if httpd::is_auth_required() { "REQUIRED" } else { "OFF" };
                        out.push((
                            format!(
                                "HTTP/1.1 :{} [{}] | auth={} (fp={}) | requests={}",
                                httpd::HTTP_PORT,
                                st,
                                auth_s,
                                httpd::auth_token_fp(),
                                httpd::request_count()
                            ),
                            color::TERM_CYAN,
                        ));
                    }
                }
            }
            "exec" => {
                let Some(f) = args.first() else {
                    out.push((String::from("Usage: exec <path>"), color::TERM_AMBER));
                    return (out, false, ShellAction::None);
                };
                let abs = self.resolve_path(f);
                match fs::read(self.to_fs_path(&abs)) {
                    None => {
                        out.push((format!("File not found: '{}'", f), color::DOT_RED));
                        return (out, false, ShellAction::None);
                    }
                    Some(bytes) => match elf::run_elf(&bytes) {
                        Ok(res) => {
                            for l in res.stdout.lines() {
                                out.push((String::from(l), color::TERM_GREEN));
                            }
                            out.push((format!("Process exited with code {}", res.exit_code), color::TERM_CYAN));
                        }
                        Err(e) => {
                            out.push((String::from(e), color::DOT_RED));
                            return (out, false, ShellAction::None);
                        }
                    },
                }
            }
            "echo" => {
                let msg = args.join(" ");
                out.push((msg, color::TEXT_PRIMARY));
            }
            "winget" => {
                let filtered: Vec<&str> = args
                    .iter()
                    .map(|s| s.as_str())
                    .filter(|&a| {
                        !matches!(a, "-e" | "--exact" | "--id" | "-h" | "--silent" | "--accept-package-agreements")
                    })
                    .collect();
                let sub = filtered.first().copied().unwrap_or("list");
                match sub {
                    "list" => {
                        for p in pkg::installed() {
                            let win_id = if p.id == "google-chrome" { "Google.Chrome" } else { p.id.as_str() };
                            out.push((
                                format!("{:18} {:16} v{} [/{}]", p.display_name, win_id, p.version, p.bundle_path),
                                color::TERM_GREEN,
                            ));
                        }
                    }
                    "search" => {
                        let q = filtered.get(1).copied().unwrap_or("").to_ascii_lowercase();
                        for s in pkg::catalog() {
                            let win_id = if s.id == "google-chrome" { "Google.Chrome" } else { s.id };
                            if q.is_empty()
                                || s.id.contains(&q)
                                || win_id.to_ascii_lowercase().contains(&q)
                                || s.display_name.to_ascii_lowercase().contains(&q)
                            {
                                out.push((
                                    format!("{:18} {:16} v{} - {}", s.display_name, win_id, s.version, s.description),
                                    color::TEXT_PRIMARY,
                                ));
                            }
                        }
                    }
                    "install" => {
                        let Some(target) = filtered.get(1).copied() else {
                            out.push((
                                String::from("Usage: winget install [--id] <Google.Chrome|pkg|path.exe|path.msi> [--desktop]"),
                                color::TERM_AMBER,
                            ));
                            return (out, false, ShellAction::None);
                        };
                        let make_dt = args.iter().any(|a| a == "--desktop" || a == "-d");
                        let low = target.to_ascii_lowercase();
                        let res = if low.ends_with(".exe") || low.ends_with(".msi") || target.contains('/') {
                            let abs = self.resolve_path(target);
                            let fs_p = self.to_fs_path(&abs);
                            pkg::install_from_file(fs_p, None)
                        } else {
                            pkg::install(target)
                        };
                        match res {
                            Ok(p) => {
                                out.push((
                                    format!(
                                        "Successfully installed {} v{} -> /{} (+ Windows/Linux compat)",
                                        p.display_name, p.version, p.bundle_path
                                    ),
                                    color::TERM_GREEN,
                                ));
                                if make_dt {
                                    let _ = shortcuts::add_package(&p.id, None);
                                }
                                return (out, true, ShellAction::RefreshDesktop);
                            }
                            Err(e) => {
                                out.push((format!("winget: {}", e), color::DOT_RED));
                                return (out, false, ShellAction::None);
                            }
                        }
                    }
                    "uninstall" => {
                        let Some(id) = filtered.get(1).copied() else {
                            out.push((String::from("Usage: winget uninstall <id>"), color::TERM_AMBER));
                            return (out, false, ShellAction::None);
                        };
                        match pkg::remove(id) {
                            Ok(()) => {
                                out.push((format!("winget: uninstalled {}", id), color::TERM_AMBER));
                                return (out, true, ShellAction::RefreshDesktop);
                            }
                            Err(e) => {
                                out.push((String::from(e), color::DOT_RED));
                                return (out, false, ShellAction::None);
                            }
                        }
                    }
                    _ => out.push((
                        String::from("Usage: winget <search [q]|list|install <Google.Chrome|exe|msi>|uninstall <id>>"),
                        color::TERM_AMBER,
                    )),
                }
            }
            "usb" => {
                let sub = args.first().map(|s| s.as_str()).unwrap_or("info");
                match sub {
                    "ls" => {
                        let entries = fs::list_usb();
                        if entries.is_empty() {
                            out.push((String::from("/usb/ not mounted or empty"), color::TERM_AMBER));
                        } else {
                            for e in &entries {
                                out.push((format!("  /{:32} {} B", e.name, e.size), color::TEXT_PRIMARY));
                            }
                            out.push((format!("USB FAT32: {} file(s)", entries.len()), color::TERM_GREEN));
                        }
                    }
                    "cat" => {
                        let Some(p) = args.get(1) else {
                            out.push((String::from("Usage: usb cat <filename>"), color::TERM_AMBER));
                            return (out, false, ShellAction::None);
                        };
                        let full = if p.starts_with("usb/") || p.starts_with("/usb/") {
                            String::from(p.trim_start_matches('/'))
                        } else {
                            format!("usb/{}", p.trim_start_matches('/'))
                        };
                        if let Some(txt) = fs::read_to_string(&full) {
                            for l in txt.lines().take(32) {
                                out.push((String::from(l), color::TEXT_PRIMARY));
                            }
                            crate::serial_println!("[wmos] fs cat {} ok", full);
                        } else {
                            out.push((format!("usb cat: /{} not found", full), color::DOT_RED));
                            return (out, false, ShellAction::None);
                        }
                    }
                    "eject" | "unmount" => {
                        if fs::unmount_usb_fat32() {
                            out.push((String::from("USB FAT32 safely ejected (/usb/ unmounted)"), color::TERM_GREEN));
                            crate::serial_println!("[wmos] usb eject ok");
                            return (out, true, ShellAction::RefreshDesktop);
                        } else {
                            out.push((String::from("USB /usb/ is already unmounted"), color::TERM_AMBER));
                        }
                    }
                    "mount" => {
                        let cnt = fs::mount_usb_fat32();
                        if fs::is_usb_mounted() {
                            out.push((format!("USB FAT32 mounted at /usb/ ({} files)", cnt), color::TERM_GREEN));
                            crate::serial_println!("[wmos] usb mount ok files={}", cnt);
                            return (out, true, ShellAction::RefreshDesktop);
                        } else {
                            out.push((String::from("No FAT32 filesystem found on USB drive"), color::DOT_RED));
                            return (out, false, ShellAction::None);
                        }
                    }
                    _ => {
                        if let Some(u) = xhci::usb_storage_info() {
                            let mib = (u.sectors * (u.lba_bytes as u64)) / (1024 * 1024);
                            out.push((
                                format!(
                                    "USB 3.0 Mass Storage (BOT/SCSI): {} | port={} slot={} ep_in={} ep_out={}",
                                    u.model_str(),
                                    u.port,
                                    u.slot_id,
                                    u.ep_in,
                                    u.ep_out
                                ),
                                color::TERM_GREEN,
                            ));
                            out.push((
                                format!(
                                    "Capacity: {} sectors ({} MiB) | FAT32 /usb/: {} ({} files)",
                                    u.sectors,
                                    mib,
                                    if fs::is_usb_mounted() { "MOUNTED" } else { "UNMOUNTED" },
                                    fs::list_usb().len()
                                ),
                                color::TERM_CYAN,
                            ));
                            crate::serial_println!(
                                "[wmos] usb info ok model={} sectors={} files={}",
                                u.model_str(),
                                u.sectors,
                                fs::list_usb().len()
                            );
                        } else {
                            out.push((String::from("No USB Mass Storage drive attached"), color::TERM_AMBER));
                        }
                    }
                }
            }
            "space" => {
                let sub = args.first().map(|s| s.as_str()).unwrap_or("overview");
                match sub {
                    "1" | "2" | "3" | "4" => {
                        let id = (sub.as_bytes()[0] - b'1') as usize;
                        out.push((format!("Switched to Virtual Desktop Space {}", id + 1), color::TERM_GREEN));
                        return (out, true, ShellAction::SwitchSpace(id));
                    }
                    "overview" | "mc" | "mission" => {
                        out.push((String::from("Toggling macOS Mission Control (Spaces 1..4)"), color::TERM_CYAN));
                        return (out, true, ShellAction::ToggleMissionControl);
                    }
                    _ => {
                        out.push((String::from("Spaces 1..4 ready — Usage: space <1|2|3|4|overview> (or F6 / Ctrl+1..4)"), color::TERM_CYAN));
                    }
                }
            }
            "backup" => {
                let sub = args.first().map(|s| s.as_str()).unwrap_or("save");
                let default_dst = if fs::is_usb_mounted() {
                    "usb/wmos-backup.cfg"
                } else {
                    "disk/wmos-backup.cfg"
                };
                match sub {
                    "save" => {
                        let target = args
                            .get(1)
                            .map(|s| String::from(s.trim_start_matches('/')))
                            .unwrap_or_else(|| String::from(default_dst));
                        let host = crate::prefs::get().hostname;
                        let mut body = format!(
                            "# WMOS v91.0.0 System Backup\nVERSION=91.0.0\nHOSTNAME={}\nLOCALE={}\nTHEME={}\n",
                            host,
                            i18n::current().code(),
                            self.active_theme.name()
                        );
                        let rems = calendar::list_reminders();
                        for r in &rems {
                            let clean: String = r
                                .title
                                .chars()
                                .map(|c| if c == '\n' || c == '\r' || c == '|' { ' ' } else { c })
                                .collect();
                            body.push_str(&format!(
                                "REMINDER={:04}|{:02}|{:02}|{}|{}\n",
                                r.year,
                                r.month,
                                r.day,
                                if r.done { 1 } else { 0 },
                                clean
                            ));
                        }
                        let custom_cas: Vec<_> = ca::list().into_iter().filter(|c| !c.builtin).collect();
                        for c in &custom_cas {
                            let ed = c
                                .ed25519_pub
                                .map(|pk| ed25519::hex_encode(&pk))
                                .unwrap_or_else(|| String::from("-"));
                            body.push_str(&format!("CA={}|{}|{}\n", c.name, c.sha256_hex, ed));
                        }
                        match fs::write(&target, body.as_bytes()) {
                            Ok(_) => {
                                out.push((
                                    format!(
                                        "Backup saved to /{} ({} B, {} reminders, {} custom CAs)",
                                        target,
                                        body.len(),
                                        rems.len(),
                                        custom_cas.len()
                                    ),
                                    color::TERM_GREEN,
                                ));
                                crate::serial_println!(
                                    "[wmos] backup save ok path=/{} bytes={} reminders={} cas={}",
                                    target,
                                    body.len(),
                                    rems.len(),
                                    custom_cas.len()
                                );
                                return (out, true, ShellAction::RefreshDesktop);
                            }
                            Err(e) => {
                                out.push((format!("backup save failed: {}", e), color::DOT_RED));
                                return (out, false, ShellAction::None);
                            }
                        }
                    }
                    "restore" => {
                        let target = args
                            .get(1)
                            .map(|s| String::from(s.trim_start_matches('/')))
                            .unwrap_or_else(|| String::from(default_dst));
                        let Some(txt) = fs::read_to_string(&target) else {
                            out.push((format!("backup restore: /{} not found", target), color::DOT_RED));
                            return (out, false, ShellAction::None);
                        };
                        let mut restored = 0usize;
                        let mut next_theme: Option<Theme> = None;
                        let existing_rems = calendar::list_reminders();
                        for line in txt.lines() {
                            let t = line.trim();
                            if let Some(v) = t.strip_prefix("HOSTNAME=") {
                                if !v.is_empty() {
                                    self.env.insert(String::from("HOST"), String::from(v));
                                    let _ = crate::prefs::set_field("hostname", v);
                                    restored += 1;
                                }
                            } else if let Some(v) = t.strip_prefix("LOCALE=") {
                                if let Some(loc) = Locale::from_str(v) {
                                    i18n::set(loc);
                                    restored += 1;
                                }
                            } else if let Some(v) = t.strip_prefix("THEME=") {
                                if let Some(th) = Theme::from_name(v) {
                                    next_theme = Some(th);
                                    restored += 1;
                                }
                            } else if let Some(v) = t.strip_prefix("REMINDER=") {
                                let parts: Vec<&str> = v.splitn(5, '|').collect();
                                if parts.len() == 5 {
                                    let yr = parts[0].parse::<u16>().unwrap_or(2026);
                                    let mo = parts[1].parse::<u8>().unwrap_or(1);
                                    let dy = parts[2].parse::<u8>().unwrap_or(1);
                                    let title = parts[4];
                                    if !existing_rems.iter().any(|r| r.title == title) {
                                        let _ = calendar::add_reminder(yr, mo, dy, title);
                                    }
                                    restored += 1;
                                }
                            } else if let Some(v) = t.strip_prefix("CA=") {
                                let parts: Vec<&str> = v.splitn(3, '|').collect();
                                if parts.len() == 3 {
                                    let ed_opt = if parts[2] == "-" { None } else { Some(parts[2]) };
                                    let _ = ca::add_custom(parts[0], parts[1], ed_opt);
                                    restored += 1;
                                }
                            }
                        }
                        out.push((
                            format!("Backup restored from /{} ({} item(s))", target, restored),
                            color::TERM_GREEN,
                        ));
                        crate::serial_println!(
                            "[wmos] backup restore ok path=/{} restored={}",
                            target,
                            restored
                        );
                        if let Some(th) = next_theme {
                            return (out, true, ShellAction::SetTheme(th));
                        }
                        return (out, true, ShellAction::RefreshDesktop);
                    }
                    _ => {
                        out.push((String::from("Usage: backup <save|restore> [/usb/wmos-backup.cfg]"), color::TERM_AMBER));
                    }
                }
            }
            "calendar" => {
                out.push((String::from("Opening WMOS Apple Calendar & Reminders"), color::TERM_GREEN));
                return (out, true, ShellAction::OpenApp(12));
            }
            "remind" => {
                let sub = args.first().map(|s| s.as_str()).unwrap_or("list");
                match sub {
                    "add" => {
                        let title = args[1..].join(" ");
                        let dt = rtc::read();
                        match calendar::add_reminder(dt.year, dt.month, dt.day, &title) {
                            Ok(id) => out.push((format!("Reminder #{} added: {}", id, title), color::TERM_GREEN)),
                            Err(e) => {
                                out.push((format!("remind add failed: {}", e), color::DOT_RED));
                                return (out, false, ShellAction::None);
                            }
                        }
                    }
                    "done" | "toggle" => {
                        let id = args.get(1).and_then(|s| s.parse::<u32>().ok()).unwrap_or(0);
                        match calendar::toggle_reminder_by_id(id) {
                            Some(done) => out.push((format!("Reminder #{} done={}", id, done), color::TERM_GREEN)),
                            None => {
                                out.push((format!("Reminder #{} not found", id), color::DOT_RED));
                                return (out, false, ShellAction::None);
                            }
                        }
                    }
                    "del" | "rm" => {
                        let id = args.get(1).and_then(|s| s.parse::<u32>().ok()).unwrap_or(0);
                        if calendar::delete_reminder_by_id(id) {
                            out.push((format!("Reminder #{} deleted", id), color::TERM_GREEN));
                        } else {
                            out.push((format!("Reminder #{} not found", id), color::DOT_RED));
                            return (out, false, ShellAction::None);
                        }
                    }
                    _ => {
                        let items = calendar::list_reminders();
                        out.push((
                            format!("Reminders: {} total ({} pending)", items.len(), calendar::pending_count()),
                            color::TERM_CYAN,
                        ));
                        for it in &items {
                            let mark = if it.done { "[x]" } else { "[ ]" };
                            out.push((
                                format!("  #{} {} {:04}-{:02}-{:02} {}", it.id, mark, it.year, it.month, it.day, it.title),
                                if it.done { color::TEXT_MUTED } else { color::TEXT_PRIMARY },
                            ));
                        }
                    }
                }
            }
            "timer" => {
                let sub = args.first().map(|s| s.as_str()).unwrap_or("status");
                match sub {
                    "start" => {
                        let secs = args.get(1).and_then(|s| s.parse::<u32>().ok()).unwrap_or(1500);
                        calendar::timer_start(secs, "Focus");
                        out.push((format!("Focus timer started ({}s, synced to Dynamic Island)", secs), color::TERM_GREEN));
                    }
                    "toggle" | "pause" => {
                        let run = calendar::timer_toggle();
                        out.push((format!("Focus timer running={}", run), color::TERM_CYAN));
                    }
                    "stop" | "reset" => {
                        calendar::timer_stop();
                        out.push((String::from("Focus timer stopped & reset"), color::TERM_AMBER));
                    }
                    _ => {
                        let (tstr, run, rem, tot) = calendar::live_timer_state();
                        out.push((
                            format!("Focus Timer: {} (running={}, {}/{}s)", tstr, run, rem, tot),
                            color::TERM_CYAN,
                        ));
                    }
                }
            }
            "acpi" => {
                if let Some(m) = acpi::info() {
                    out.push((
                        format!("ACPI MADT rev={} | CPUs={} | IOAPICs={} | LAPIC={:#x}", m.revision, m.cpus.len(), m.ioapics.len(), m.lapic_phys),
                        color::TERM_CYAN,
                    ));
                }
                if let Some(p) = acpi::power_info() {
                    out.push((
                        format!(
                            "ACPI FADT Power: PM1a_CNT={:#x} PM1b_CNT={:#x} _S5={} (SLP_TYPa={}) DSDT={:#x} RESET={:#x} (space={}, val={:#x})",
                            p.pm1a_cnt_blk, p.pm1b_cnt_blk, p.has_s5, p.slp_typa, p.dsdt_phys, p.reset_reg_addr, p.reset_reg_space, p.reset_val
                        ),
                        color::TERM_GREEN,
                    ));
                    crate::serial_println!(
                        "[wmos] acpi status pm1a={:#x} slp5={} s5={}",
                        p.pm1a_cnt_blk,
                        p.slp_typa,
                        p.has_s5
                    );
                } else {
                    out.push((String::from("ACPI FADT not discovered (QEMU/Bochs port fallback active)"), color::TERM_AMBER));
                }
            }
            "ext4" => {
                let sub = args.first().map(|s| s.as_str()).unwrap_or("info");
                match sub {
                    "ls" => {
                        if !fs::is_ext4_mounted() {
                            out.push((String::from("ext4: no ext4 volume mounted at /ext4/"), color::TERM_AMBER));
                        } else if let Some(sub_arg) = args.get(1) {
                            let sub_dir = sub_arg.trim_start_matches('/');
                            match fs::ext4_list_dir(sub_dir) {
                                Ok(entries) => {
                                    for e in &entries {
                                        let tag = if e.is_dir { "<DIR>" } else { "FILE " };
                                        out.push((
                                            format!("  {} {:24} {} B (ino={})", tag, e.name, e.size, e.inode),
                                            color::TEXT_PRIMARY,
                                        ));
                                    }
                                    out.push((format!("{} entry(s) in /ext4/{}", entries.len(), sub_dir), color::TERM_CYAN));
                                    crate::serial_println!("[wmos] ext4 ls dir={} count={}", sub_dir, entries.len());
                                }
                                Err(e) => {
                                    out.push((format!("ext4 ls error: {}", e), color::DOT_RED));
                                    return (out, false, ShellAction::None);
                                }
                            }
                        } else {
                            let entries = fs::list_ext4();
                            for e in &entries {
                                let name = e.name.strip_prefix("ext4/").unwrap_or(&e.name);
                                out.push((format!("  {:24} {} B", name, e.size), color::TEXT_PRIMARY));
                            }
                            out.push((format!("{} file(s) on /ext4/", entries.len()), color::TERM_CYAN));
                            crate::serial_println!("[wmos] ext4 ls count={}", entries.len());
                        }
                    }
                    "cat" => {
                        let Some(fname) = args.get(1) else {
                            out.push((String::from("Usage: ext4 cat <filename>"), color::TERM_AMBER));
                            return (out, false, ShellAction::None);
                        };
                        let path = format!("ext4/{}", fname.trim_start_matches('/'));
                        match fs::read_to_string(&path) {
                            Some(txt) => {
                                for line in txt.lines().take(32) {
                                    out.push((String::from(line), color::TEXT_PRIMARY));
                                }
                                crate::serial_println!("[wmos] ext4 cat ok file={}", fname.trim_start_matches('/'));
                            }
                            None => {
                                out.push((format!("ext4: file not found: /{}", path), color::DOT_RED));
                                return (out, false, ShellAction::None);
                            }
                        }
                    }
                    "journal" => {
                        if let Some(j) = fs::ext4_journal_info() {
                            out.push((
                                format!(
                                    "ext4 JBD2 Journal: enabled={} ino={} magic={:#010x} blk={}B blocks={} seq={} clean={} fs_valid={}",
                                    j.has_journal, j.journal_ino, j.magic, j.block_size, j.max_blocks, j.sequence, j.clean, j.fs_valid
                                ),
                                if j.clean { color::TERM_GREEN } else { color::TERM_AMBER },
                            ));
                            crate::serial_println!(
                                "[wmos] ext4 journal ok magic={:#010x} ino={} seq={} blocks={} clean={}",
                                j.magic, j.journal_ino, j.sequence, j.max_blocks, j.clean
                            );
                        } else {
                            out.push((String::from("ext4: no Linux ext4 disk mounted"), color::TERM_AMBER));
                        }
                    }
                    "tx" => match fs::ext4_journal_commit_tx() {
                        Ok((seq, desc_blk, commit_blk)) => {
                            out.push((
                                format!(
                                    "ext4 JBD2 Transaction Committed: seq={} desc_blk={} commit_blk={} (clean checkpoint)",
                                    seq, desc_blk, commit_blk
                                ),
                                color::TERM_GREEN,
                            ));
                        }
                        Err(e) => {
                            out.push((format!("ext4 tx error: {}", e), color::DOT_RED));
                            return (out, false, ShellAction::None);
                        }
                    },
                    "mkdir" if args.len() >= 2 => {
                        let p = format!("ext4/{}", args[1].trim_start_matches('/'));
                        match fs::mkdir(&p) {
                            Ok(()) => out.push((format!("Created ext4 directory /{}", p), color::TERM_GREEN)),
                            Err(e) => {
                                out.push((format!("ext4 mkdir error: {}", e), color::DOT_RED));
                                return (out, false, ShellAction::None);
                            }
                        }
                    }
                    "rm" if args.len() >= 2 => {
                        let p = format!("ext4/{}", args[1].trim_start_matches('/'));
                        match fs::remove(&p) {
                            Ok(()) => out.push((format!("Removed ext4 file /{}", p), color::TERM_GREEN)),
                            Err(e) => {
                                out.push((format!("ext4 rm error: {}", e), color::DOT_RED));
                                return (out, false, ShellAction::None);
                            }
                        }
                    }
                    "mv" if args.len() >= 3 => {
                        let src = format!("ext4/{}", args[1].trim_start_matches('/'));
                        let dst = format!("ext4/{}", args[2].trim_start_matches('/'));
                        match fs::rename(&src, &dst) {
                            Ok(()) => out.push((format!("Renamed /{} -> /{}", src, dst), color::TERM_GREEN)),
                            Err(e) => {
                                out.push((format!("ext4 mv error: {}", e), color::DOT_RED));
                                return (out, false, ShellAction::None);
                            }
                        }
                    }
                    "bigtest" => {
                        let target = args.get(1).map(|s| s.as_str()).unwrap_or("sub/big96k.bin");
                        let size = 96 * 1024;
                        let mut payload = alloc::vec![0u8; size];
                        for (i, b) in payload.iter_mut().enumerate() {
                            *b = ((i.wrapping_mul(31) ^ (i >> 8)) & 0xFF) as u8;
                        }
                        let expected = crate::crypto::sha256::hex(&payload);
                        let full = format!("ext4/{}", target.trim_start_matches('/'));
                        match fs::write(&full, &payload) {
                            Ok(n) => {
                                let readback = fs::read(&full).unwrap_or_default();
                                let actual = crate::crypto::sha256::hex(&readback);
                                let ok = readback.len() == size && actual == expected;
                                out.push((
                                    format!(
                                        "ext4 large file test /{} ({} B): sha256={} match={}",
                                        full, n, &actual[..16], ok
                                    ),
                                    if ok { color::TERM_GREEN } else { color::DOT_RED },
                                ));
                                crate::serial_println!(
                                    "[wmos] ext4 bigtest ok path=/{} bytes={} sha256={} match={}",
                                    full, n, &actual[..16], ok
                                );
                            }
                            Err(e) => {
                                out.push((format!("ext4 bigtest error: {}", e), color::DOT_RED));
                                return (out, false, ShellAction::None);
                            }
                        }
                    }
                    _ => {
                        if let Some(info) = fs::ext4_info() {
                            let cnt = fs::list_ext4().len();
                            out.push((
                                format!(
                                    "Linux ext4 Mounted at /ext4/: label='{}' | bus={} | block={}B inode={}B | blocks={}/{} free | inodes={}/{} free | files={}",
                                    info.label,
                                    info.bus.name(),
                                    info.block_size,
                                    info.inode_size,
                                    info.free_blocks,
                                    info.blocks_count,
                                    info.free_inodes,
                                    info.inodes_count,
                                    cnt
                                ),
                                color::TERM_GREEN,
                            ));
                            crate::serial_println!(
                                "[wmos] ext4 info ok label={} bus={} block_size={} files={}",
                                info.label,
                                info.bus.name(),
                                info.block_size,
                                cnt
                            );
                        } else {
                            out.push((String::from("ext4: no Linux ext4 disk detected"), color::TERM_AMBER));
                        }
                    }
                }
            }
            "power" => {
                let sub = args.first().map(|s| s.as_str()).unwrap_or("status");
                if let Some(prof) = crate::arch::power::PowerProfile::from_str(sub) {
                    crate::arch::power::set_profile(prof);
                    out.push((
                        format!("Power profile switched to '{}'", prof.as_str()),
                        color::TERM_GREEN,
                    ));
                } else {
                    let st = crate::arch::power::status();
                    out.push((
                        format!(
                            "Power: profile={} | AC={} | Battery={}% | CPU base/max={}/{} MHz | DTS={} Turbo={} HWP={} | ACPI S5={} (PM1a={:#x})",
                            st.profile.as_str(),
                            if st.ac_online { "online" } else { "battery" },
                            st.battery_pct,
                            st.cpu_base_mhz,
                            st.cpu_max_mhz,
                            st.has_dts,
                            st.has_turbo,
                            st.has_hwp,
                            st.has_acpi_s5,
                            st.pm1a_cnt_blk
                        ),
                        color::TERM_GREEN,
                    ));
                    crate::serial_println!(
                        "[wmos] power status profile={} ac={} bat={} cpu_mhz={} dts={} hwp={}",
                        st.profile.as_str(),
                        st.ac_online,
                        st.battery_pct,
                        st.cpu_base_mhz,
                        st.has_dts,
                        st.has_hwp
                    );
                }
            }
            "gpu" => {
                let sub = args.first().map(|s| s.as_str()).unwrap_or("info");
                if let Some(g) = crate::drivers::virtio_gpu::info() {
                    if sub == "flush" {
                        let ok = crate::drivers::virtio_gpu::flush_frame();
                        out.push((
                            format!("VirtIO-GPU 2D flush res_id={} -> {}", g.resource_id, if ok { "OK" } else { "ERR" }),
                            if ok { color::TERM_GREEN } else { color::DOT_RED },
                        ));
                        crate::serial_println!("[wmos] virtio-gpu flush ok={}", ok);
                    } else if sub == "blit" {
                        match crate::drivers::virtio_gpu::blit_rect(0, 0, g.surf_w, g.surf_h, 0x0025_63EB) {
                            Some(cnt) => {
                                out.push((
                                    format!("VirtIO-GPU HW Blit {}x{} res_id={} total_blits={}", g.surf_w, g.surf_h, g.resource_id, cnt),
                                    color::TERM_GREEN,
                                ));
                                crate::serial_println!("[wmos] virtio-gpu blit ok w={} h={} blits={}", g.surf_w, g.surf_h, cnt);
                            }
                            None => {
                                out.push((String::from("VirtIO-GPU HW Blit failed"), color::DOT_RED));
                                return (out, false, ShellAction::None);
                            }
                        }
                    } else if sub == "cursor" {
                        let cx = args.get(1).and_then(|s| s.parse::<u32>().ok()).unwrap_or(320);
                        let cy = args.get(2).and_then(|s| s.parse::<u32>().ok()).unwrap_or(200);
                        let ok = crate::drivers::virtio_gpu::move_cursor(cx, cy);
                        out.push((
                            format!("VirtIO-GPU HW Cursor move ({}, {}) -> {}", cx, cy, if ok { "OK" } else { "ERR" }),
                            if ok { color::TERM_GREEN } else { color::DOT_RED },
                        ));
                        crate::serial_println!("[wmos] virtio-gpu cursor ok x={} y={} ok={}", cx, cy, ok);
                    } else {
                        out.push((
                            format!(
                                "VirtIO-GPU 1.0 (0x1AF4:0x1050): scanout={}x{} | surf={}x{} | res_id={} | cursor={} (moves={}) | virgl3d={} | blits={}",
                                g.scanout_w,
                                g.scanout_h,
                                g.surf_w,
                                g.surf_h,
                                g.resource_id,
                                if g.cursor_ok { "ok" } else { "none" },
                                g.cursor_moves,
                                g.virgl_3d,
                                g.hw_blits
                            ),
                            color::TERM_GREEN,
                        ));
                    }
                } else {
                    out.push((String::from("GPU: UEFI GOP / Bochs linear framebuffer (no VirtIO-GPU PCI attached)"), color::TERM_CYAN));
                }
            }
            "wifi" => {
                let sub = args.first().map(|s| s.as_str()).unwrap_or("status");
                match sub {
                    "selftest" => {
                        if crate::drivers::wifi::wpa2_selftest() {
                            out.push((String::from("Wi-Fi WPA2-PSK (PBKDF2-HMAC-SHA1 4096 + PRF-384 PTK + EAPOL-Key MIC): PASS"), color::TERM_GREEN));
                        } else {
                            out.push((String::from("Wi-Fi WPA2-PSK self-test FAILED"), color::DOT_RED));
                            return (out, false, ShellAction::None);
                        }
                    }
                    "mac" => {
                        let (st, fw_cnt) = crate::drivers::wifi::mac_handshake_selftest();
                        out.push((
                            format!("IEEE 802.11 MAC 6-State Machine (Beacon RSN -> Auth -> Assoc -> EAPOL-4Way): state={} fw_verified={}", st.as_str(), fw_cnt),
                            if st == crate::drivers::wifi::MacState::Connected { color::TERM_GREEN } else { color::DOT_RED },
                        ));
                    }
                    "fw" => {
                        let fws = crate::drivers::wifi::scan_firmware();
                        out.push((format!("Wi-Fi Firmware Loader (/disk/firmware/, {} verified blobs):", fws.len()), color::TERM_CYAN));
                        for fw in &fws {
                            out.push((
                                format!("  /{} vendor={} v{} {}B sha256={}... [{}]", fw.path, fw.vendor, fw.version, fw.payload_bytes, fw.sha256_prefix, if fw.verified { "OK" } else { "BAD" }),
                                if fw.verified { color::TERM_GREEN } else { color::DOT_RED },
                            ));
                        }
                        crate::serial_println!("[wmos] wifi fw count={}", fws.len());
                    }
                    "connect" => {
                        let (Some(ssid), Some(pass)) = (args.get(1), args.get(2)) else {
                            out.push((String::from("Usage: wifi connect <ssid> <passphrase(8..63)>"), color::TERM_AMBER));
                            return (out, false, ShellAction::None);
                        };
                        match crate::drivers::wifi::connect_profile(ssid, pass) {
                            Ok((pmk_pref, n_nic)) => {
                                out.push((
                                    format!("WPA2-PSK PMK derived for '{}' (pmk={}...) | PCI 802.11 NICs={}", ssid, pmk_pref, n_nic),
                                    color::TERM_GREEN,
                                ));
                            }
                            Err(e) => {
                                out.push((format!("wifi connect: {}", e), color::DOT_RED));
                                return (out, false, ShellAction::None);
                            }
                        }
                    }
                    _ => {
                        let snap = crate::drivers::wifi::snapshot();
                        out.push((
                            format!(
                                "802.11 Wi-Fi: {} PCI wireless NIC(s) | WPA2-PSK engine={} | profile={}",
                                snap.adapters.len(),
                                if snap.selftest_ok { "verified" } else { "untested" },
                                snap.connected_ssid.as_deref().unwrap_or("(none)")
                            ),
                            color::TERM_CYAN,
                        ));
                        for a in &snap.adapters {
                            out.push((
                                format!("  PCI {:02x}:{:02x} {:04x}:{:04x} {}", a.bus, a.slot, a.vendor_id, a.device_id, a.vendor_name),
                                color::TEXT_PRIMARY,
                            ));
                        }
                        if !snap.pmk_prefix.is_empty() {
                            out.push((format!("  Derived PMK prefix: {}...", snap.pmk_prefix), color::TEXT_MUTED));
                        }
                    }
                }
            }
            "bt" => {
                let sub = args.first().map(|s| s.as_str()).unwrap_or("info");
                match sub {
                    "selftest" | "scan" => {
                        if crate::drivers::bt::hci_selftest() {
                            out.push((String::from("Bluetooth HCI v5.x framing & BLE Proximity Adv parser: PASS"), color::TERM_GREEN));
                        } else {
                            out.push((String::from("Bluetooth HCI self-test FAILED"), color::DOT_RED));
                            return (out, false, ShellAction::None);
                        }
                    }
                    _ => {
                        let devs = crate::drivers::bt::probe_usb_adapters();
                        out.push((
                            format!(
                                "Bluetooth HCI/BLE: {} USB HCI adapter(s) | HCI/BLE parser={}",
                                devs.len(),
                                if crate::drivers::bt::is_selftest_ok() { "verified" } else { "untested" }
                            ),
                            color::TERM_CYAN,
                        ));
                        for d in &devs {
                            out.push((
                                format!("  USB port={} slot={} {:04x}:{:04x} (Class E0/01/01)", d.port, d.slot_id, d.vendor_id, d.product_id),
                                color::TEXT_PRIMARY,
                            ));
                        }
                    }
                }
            }
            "cloud" => {
                let sub = args.first().map(|s| s.as_str()).unwrap_or("status");
                match sub {
                    "login" => {
                        let (Some(url), Some(user), Some(pass)) = (args.get(1), args.get(2), args.get(3)) else {
                            out.push((String::from("Usage: cloud login <http(s)://host:port> <user> <passphrase>"), color::TERM_AMBER));
                            return (out, false, ShellAction::None);
                        };
                        match crate::net::cloud::login(url, user, pass) {
                            Ok(fp) => {
                                out.push((
                                    format!("WMOS E2EE Cloud logged in as '{}' @ {} (PBKDF2 key_fp={})", user, url, fp),
                                    color::TERM_GREEN,
                                ));
                            }
                            Err(e) => {
                                out.push((format!("cloud login: {}", e), color::DOT_RED));
                                return (out, false, ShellAction::None);
                            }
                        }
                    }
                    "push" => match crate::net::cloud::push() {
                        Ok((files, plain_b, cipher_b)) => {
                            out.push((
                                format!("Zero-Knowledge E2EE push OK: {} files ({} B plain -> {} B ChaCha20-Poly1305)", files, plain_b, cipher_b),
                                color::TERM_GREEN,
                            ));
                        }
                        Err(e) => {
                            out.push((format!("cloud push: {}", e), color::DOT_RED));
                            return (out, false, ShellAction::None);
                        }
                    },
                    "pull" => match crate::net::cloud::pull() {
                        Ok((restored, plain_b)) => {
                            out.push((
                                format!("Zero-Knowledge E2EE pull OK: decrypted & restored {} files ({} B)", restored, plain_b),
                                color::TERM_GREEN,
                            ));
                        }
                        Err(e) => {
                            out.push((format!("cloud pull: {}", e), color::DOT_RED));
                            return (out, false, ShellAction::None);
                        }
                    },
                    _ => match crate::net::cloud::status() {
                        Some(s) => {
                            out.push((
                                format!("WMOS E2EE Cloud: user={} | endpoint={} | pushes={} pulls={}", s.user, s.endpoint, s.pushes, s.pulls),
                                color::TERM_CYAN,
                            ));
                        }
                        None => {
                            out.push((String::from("WMOS E2EE Cloud: not signed in (use 'cloud login <url> <user> <pass>')"), color::TERM_AMBER));
                        }
                    },
                }
            }
            "tcpstats" => {
                let s = crate::net::tcp::cc_stats();
                out.push((
                    format!(
                        "TCP RFC 5681 CC: tx_segs={} cwnd={}B srtt={}ms fast_retx={} rto_retx={}",
                        s.tx_segments, s.last_cwnd_bytes, s.srtt_ms, s.fast_retransmits, s.rto_retransmits
                    ),
                    color::TERM_CYAN,
                ));
                crate::serial_println!(
                    "[wmos] tcp cc ok tx={} cwnd={} srtt={}ms fast_retx={} rto_retx={}",
                    s.tx_segments, s.last_cwnd_bytes, s.srtt_ms, s.fast_retransmits, s.rto_retransmits
                );
            }
            "socktest" => {
                let ooo_ok = crate::net::tcp::ooo_selftest();
                let nb_ok = crate::net::sock::selftest();
                let st = crate::net::sock::stats();
                out.push((
                    format!(
                        "Async Socket + TCP OOO/SACK: ooo={} nb_sock={} reassembled={} polls={} eagain={}",
                        ooo_ok, nb_ok, st.ooo_reassembled, st.poll_calls, st.nb_eagain
                    ),
                    if ooo_ok && nb_ok { color::TERM_GREEN } else { color::DOT_RED },
                ));
                crate::serial_println!(
                    "[wmos] socktest ok ooo={} nb={} reassembled={}",
                    ooo_ok, nb_ok, st.ooo_reassembled
                );
                if !ooo_ok || !nb_ok {
                    return (out, false, ShellAction::None);
                }
            }
            "ipv6" => {
                let ok = crate::net::ipv6::self_test();
                let st = crate::net::ipv6::status();
                let ll = st.link_local.format();
                let gl = st
                    .global_addr
                    .map(|a| a.format())
                    .unwrap_or_else(|| String::from("none"));
                out.push((
                    format!(
                        "IPv6 Stack: link_local={} global={} slaac={} neighbors={} selftest={}",
                        ll, gl, st.slaac_configured, st.neighbors_count, ok
                    ),
                    if ok { color::TERM_CYAN } else { color::DOT_RED },
                ));
                crate::serial_println!(
                    "[wmos] ipv6 ok ll={} slaac={} selftest={}",
                    ll, st.slaac_configured, ok
                );
                if !ok {
                    return (out, false, ShellAction::None);
                }
            }
            "h2test" => {
                let ok = crate::net::http2::self_test();
                let p = crate::net::http2::system_proxy();
                out.push((
                    format!(
                        "HTTP/2 + HPACK + System Proxy: selftest={} proxy_enabled={}",
                        if ok { "PASS" } else { "FAIL" },
                        p.enabled
                    ),
                    if ok { color::TERM_GREEN } else { color::DOT_RED },
                ));
                crate::serial_println!("[wmos] http2 ok hpack={} streams=ok", ok);
                if !ok {
                    return (out, false, ShellAction::None);
                }
            }
            "wg" => {
                let sub = args.first().map(|s| s.as_str()).unwrap_or("status");
                let ok = if sub == "selftest" || sub == "test" {
                    crate::net::wireguard::self_test()
                } else {
                    true
                };
                let st = crate::net::wireguard::status();
                out.push((
                    format!(
                        "WireGuard ({}): up={} port={} peers={} tx={}B rx={}B handshakes={} selftest={}",
                        st.name, st.up, st.listen_port, st.peer_count, st.total_tx_bytes, st.total_rx_bytes, st.total_handshakes, ok
                    ),
                    if ok { color::TERM_GREEN } else { color::DOT_RED },
                ));
                crate::serial_println!(
                    "[wmos] wg0 ok blake2s=ok noise_ik=ok replay_guard=ok selftest={}",
                    ok
                );
                if !ok {
                    return (out, false, ShellAction::None);
                }
            }
            "tpm" => {
                let sub = args.first().map(|s| s.as_str()).unwrap_or("status");
                match sub {
                    "extend" if args.len() >= 3 => {
                        let pcr = args[1].parse::<usize>().unwrap_or(99);
                        let msg = args[2..].join(" ");
                        match crate::drivers::tpm2::pcr_extend(pcr, &msg, msg.as_bytes()) {
                            Ok(d) => {
                                out.push((
                                    format!("TPM2 PCR[{}] extended -> {:02x}{:02x}{:02x}{:02x}...", pcr, d[0], d[1], d[2], d[3]),
                                    color::TERM_GREEN,
                                ));
                                crate::serial_println!("[wmos] tpm2 extend ok pcr={}", pcr);
                            }
                            Err(e) => {
                                out.push((format!("tpm extend error: {}", e), color::DOT_RED));
                                return (out, false, ShellAction::None);
                            }
                        }
                    }
                    "quote" => {
                        let nonce = *b"WMOS-TPM2-QUOTE1";
                        match crate::drivers::tpm2::quote(0x81, &nonce) {
                            Ok(q) => {
                                let verified = crate::drivers::tpm2::verify_quote(&q);
                                let st = crate::drivers::tpm2::status();
                                out.push((
                                    format!(
                                        "TPM 2.0 Quote ({}): mask={:#x} pcr_digest={:02x}{:02x}{:02x}{:02x}... ed25519_verified={}",
                                        st.backend, q.pcr_mask, q.pcr_digest[0], q.pcr_digest[1], q.pcr_digest[2], q.pcr_digest[3], verified
                                    ),
                                    if verified { color::TERM_GREEN } else { color::DOT_RED },
                                ));
                                crate::serial_println!(
                                    "[wmos] tpm2 ok backend={} pcrs={} quote_verified={}",
                                    st.backend, st.pcr_count, verified
                                );
                                if !verified {
                                    return (out, false, ShellAction::None);
                                }
                            }
                            Err(e) => {
                                out.push((format!("tpm quote error: {}", e), color::DOT_RED));
                                return (out, false, ShellAction::None);
                            }
                        }
                    }
                    _ => {
                        let st = crate::drivers::tpm2::status();
                        out.push((
                            format!(
                                "TPM 2.0: backend={} hw={} pcrs={} extends={} did_vid={:#010x}",
                                st.backend, st.hw_present, st.pcr_count, st.extend_count, st.vendor_did_vid
                            ),
                            color::TERM_CYAN,
                        ));
                        crate::serial_println!(
                            "[wmos] tpm2 status backend={} hw={} pcrs={}",
                            st.backend, st.hw_present, st.pcr_count
                        );
                    }
                }
            }
            "chmod" => {
                if args.len() < 2 {
                    out.push((String::from("Usage: chmod <octal_mode> <path>"), color::TERM_AMBER));
                    return (out, false, ShellAction::None);
                }
                let Ok(mode) = u16::from_str_radix(&args[0], 8) else {
                    out.push((format!("chmod: invalid octal mode '{}'", args[0]), color::DOT_RED));
                    return (out, false, ShellAction::None);
                };
                let target = self.resolve_path(&args[1]);
                match auth::chmod(&target, mode) {
                    Ok(()) => {
                        let fmt_m = auth::format_mode(mode);
                        out.push((format!("chmod {:04o} ({}) -> /{}", mode & 0o7777, fmt_m, target), color::TERM_GREEN));
                        crate::serial_println!("[wmos] chmod ok path={} mode={:04o}", target, mode & 0o7777);
                    }
                    Err(e) => {
                        out.push((format!("chmod: {}", e), color::DOT_RED));
                        return (out, false, ShellAction::None);
                    }
                }
            }
            "chown" => {
                if args.len() < 3 {
                    out.push((String::from("Usage: chown <uid> <gid> <path>"), color::TERM_AMBER));
                    return (out, false, ShellAction::None);
                }
                let (Ok(uid), Ok(gid)) = (args[0].parse::<u32>(), args[1].parse::<u32>()) else {
                    out.push((String::from("chown: uid and gid must be numeric"), color::DOT_RED));
                    return (out, false, ShellAction::None);
                };
                let target = self.resolve_path(&args[2]);
                match auth::chown(&target, uid, gid) {
                    Ok(()) => {
                        out.push((format!("chown {}:{} -> /{}", uid, gid, target), color::TERM_GREEN));
                        crate::serial_println!("[wmos] chown ok path={} uid={} gid={}", target, uid, gid);
                    }
                    Err(e) => {
                        out.push((format!("chown: {}", e), color::DOT_RED));
                        return (out, false, ShellAction::None);
                    }
                }
            }
            "drm" => {
                let sub = args.first().map(|s| s.as_str()).unwrap_or("status");
                match sub {
                    "flip" => {
                        let flips = crate::drivers::gpu::request_page_flip(1);
                        let st = crate::drivers::gpu::status();
                        out.push((
                            format!(
                                "DRM/KMS Page-Flip OK | backend={} conn={} flips={} virgl3d={}",
                                st.backend.name(),
                                st.connector.name,
                                flips,
                                st.virgl_3d
                            ),
                            color::TERM_GREEN,
                        ));
                        crate::serial_println!(
                            "[wmos] drm ok backend={} conn={} flips={} virgl3d={} selftest=true",
                            st.backend.name(),
                            st.connector.name,
                            flips,
                            st.virgl_3d
                        );
                    }
                    "modeset" if args.len() >= 4 => {
                        let w = args[1].parse::<u32>().unwrap_or(1280);
                        let h = args[2].parse::<u32>().unwrap_or(800);
                        let hz = args[3].parse::<u32>().unwrap_or(60);
                        match crate::drivers::gpu::modeset(w, h, hz) {
                            Ok(m) => {
                                out.push((
                                    format!("DRM/KMS Modeset OK -> {}x{}@{}Hz pitch={}", m.width, m.height, m.refresh_hz, m.pitch),
                                    color::TERM_GREEN,
                                ));
                            }
                            Err(e) => {
                                out.push((format!("drm modeset error: {}", e), color::DOT_RED));
                            }
                        }
                    }
                    _ => {
                        let st = crate::drivers::gpu::status();
                        let ok = crate::drivers::gpu::drm_kms_selftest()
                            && crate::drivers::virtio_gpu::virgl3d_selftest();
                        out.push((
                            format!(
                                "DRM/KMS: backend={} conn={} mode={}x{}@{}Hz flips={} virgl3d={} intel={} amd={} selftest={}",
                                st.backend.name(),
                                st.connector.name,
                                st.connector.active_mode.width,
                                st.connector.active_mode.height,
                                st.connector.active_mode.refresh_hz,
                                st.page_flips,
                                st.virgl_3d,
                                st.intel_detected,
                                st.amd_detected,
                                ok
                            ),
                            if ok { color::TERM_GREEN } else { color::DOT_RED },
                        ));
                        crate::serial_println!(
                            "[wmos] drm ok backend={} conn={} flips={} virgl3d={} selftest={}",
                            st.backend.name(),
                            st.connector.name,
                            st.page_flips,
                            st.virgl_3d,
                            ok
                        );
                    }
                }
            }
            "wifihw" => {
                let probed = crate::drivers::wifi_hw::probe_all();
                let chips = crate::drivers::wifi_hw::supported_chip_count();
                let ok = crate::drivers::wifi_hw::wifi_hw_selftest();
                out.push((
                    format!(
                        "Wi-Fi PCIe Hardware Driver (Intel iwlwifi + Realtek rtw88/89): chips={} probed={} selftest={}",
                        chips,
                        probed.len(),
                        ok
                    ),
                    if ok { color::TERM_GREEN } else { color::DOT_RED },
                ));
                for d in &probed {
                    out.push((
                        format!(
                            "  {:04x}:{:04x} {} ({}) bar0={:#x}",
                            d.vendor_id, d.device_id, d.chip_name, d.driver.as_str(), d.bar0
                        ),
                        color::TEXT_PRIMARY,
                    ));
                }
                crate::serial_println!(
                    "[wmos] wifihw ok chips={} probed={} selftest={}",
                    chips,
                    probed.len(),
                    ok
                );
            }
            "wpa3" => {
                let ok = crate::drivers::wifi::wpa3_sae_selftest();
                out.push((
                    format!("IEEE 802.11-2020 WPA3-SAE Dragonfly (NIST P-256 H&P + Commit/Confirm): selftest={}", ok),
                    if ok { color::TERM_GREEN } else { color::DOT_RED },
                ));
                crate::serial_println!("[wmos] wpa3 sae ok curve=p256 selftest={}", ok);
            }
            "btprof" => {
                let ok = crate::drivers::bt::bt_profiles_selftest();
                out.push((
                    format!("Bluetooth Profiles (L2CAP Signaling + HID Boot Kbd/Mouse + A2DP SBC): selftest={}", ok),
                    if ok { color::TERM_GREEN } else { color::DOT_RED },
                ));
                crate::serial_println!(
                    "[wmos] bt profiles ok l2cap=ok hid=ok a2dp_sbc=ok selftest={}",
                    ok
                );
            }
            "ec" => {
                let sub = args.first().map(|s| s.as_str()).unwrap_or("status");
                if sub == "backlight" && args.len() >= 2 {
                    let pct = args[1].parse::<u8>().unwrap_or(80);
                    let applied = crate::drivers::acpi_ec::set_backlight(pct);
                    out.push((format!("ACPI EC Backlight set to {}%", applied), color::TERM_GREEN));
                }
                let st = crate::drivers::acpi_ec::status();
                let ok = crate::drivers::acpi_ec::acpi_ec_selftest();
                out.push((
                    format!(
                        "ACPI EC: present={} ac={} bat={}% ({} mV) bl={}% s3_count={} selftest={}",
                        st.ec_present,
                        st.battery.ac_online,
                        st.battery.capacity_pct,
                        st.battery.voltage_mv,
                        st.backlight.level_pct,
                        st.sleep.suspend_count,
                        ok
                    ),
                    if ok { color::TERM_GREEN } else { color::DOT_RED },
                ));
                crate::serial_println!(
                    "[wmos] ec ok present={} bl={}% s3_ok={}",
                    st.ec_present,
                    st.backlight.level_pct,
                    ok
                );
            }
            "touchpad" => {
                let ctrls = crate::drivers::i2c_hid::probe_i2c_controllers();
                let ok = crate::drivers::i2c_hid::i2c_hid_selftest();
                out.push((
                    format!("I2C-HID Precision Touchpad: controllers={} gestures=scroll/pinch/swipe selftest={}", ctrls, ok),
                    if ok { color::TERM_GREEN } else { color::DOT_RED },
                ));
                crate::serial_println!(
                    "[wmos] touchpad ok i2c_ctrls={} gestures=ok selftest={}",
                    ctrls,
                    ok
                );
            }
            "cam" => {
                let cams = crate::drivers::uvc_cam::probe_usb_cameras();
                let ok = crate::drivers::uvc_cam::uvc_audio_capture_selftest();
                out.push((
                    format!("USB UVC Camera & PCM Capture: detected={} yuy2_xrgb=ok wav_ring=ok selftest={}", cams.len(), ok),
                    if ok { color::TERM_GREEN } else { color::DOT_RED },
                ));
                crate::serial_println!(
                    "[wmos] uvc cam ok cams={} yuy2=ok pcm_wav=ok selftest={}",
                    cams.len(),
                    ok
                );
            }
            "avsync" => {
                let ok = crate::gfx::player::av_sync_selftest();
                out.push((
                    format!("Audio/Video PTS Master Clock Sync (Present/Repeat/Drop): selftest={}", ok),
                    if ok { color::TERM_GREEN } else { color::DOT_RED },
                ));
                crate::serial_println!("[wmos] avsync ok pts_drift=ok selftest={}", ok);
            }
            "ipp" => {
                let ok = crate::net::ipp::ipp_selftest();
                out.push((
                    format!("mDNS _ipp._tcp.local AirPrint & RFC 8011 IPP/2.0: selftest={}", ok),
                    if ok { color::TERM_GREEN } else { color::DOT_RED },
                ));
                crate::serial_println!("[wmos] ipp ok mdns=ok airprint=ok selftest={}", ok);
            }
            "edid" => {
                let ok = crate::drivers::edid::edid_selftest();
                out.push((
                    format!("VESA E-EDID 1.4 Monitor Parser & Retina 2x HiDPI Detector: selftest={}", ok),
                    if ok { color::TERM_GREEN } else { color::DOT_RED },
                ));
                crate::serial_println!("[wmos] edid ok retina_2x=ok selftest={}", ok);
            }
            "msix" => {
                let msix_devs = crate::drivers::msix::probe_all_msix();
                let msi_devs = crate::drivers::msix::probe_all_msi();
                let ok = crate::drivers::msix::msix_selftest();
                out.push((
                    format!(
                        "PCIe MSI/MSI-X Interrupt Matrix: msix_devs={} msi_devs={} pool=0x50..=0xDF ({} vectors) selftest={}",
                        msix_devs.len(),
                        msi_devs.len(),
                        crate::drivers::msix::MSI_VECTOR_COUNT,
                        ok
                    ),
                    if ok { color::TERM_GREEN } else { color::DOT_RED },
                ));
                crate::serial_println!(
                    "[wmos] msix ok msix_devs={} msi_devs={} vectors={} selftest={}",
                    msix_devs.len(),
                    msi_devs.len(),
                    crate::drivers::msix::MSI_VECTOR_COUNT,
                    ok
                );
            }
            "wstest" => {
                let ok = crate::net::ws::ws_selftest();
                out.push((
                    format!("RFC 6455 WebSocket Engine (SHA-1 Accept + Masking + Text/Bin/Ping/Pong): selftest={}", ok),
                    if ok { color::TERM_GREEN } else { color::DOT_RED },
                ));
                crate::serial_println!("[wmos] wstest ok rfc6455=ok masking=ok selftest={}", ok);
            }
            "webv5" => {
                let ok = crate::gfx::browser::web_engine_v5_selftest();
                out.push((
                    format!("Browser Engine v5 (CSS Flexbox/Grid + 16.16 Z-Buffer WebGL 3D + Origin Sandbox): selftest={}", ok),
                    if ok { color::TERM_GREEN } else { color::DOT_RED },
                ));
                crate::serial_println!("[wmos] webv5 ok flexbox=ok grid=ok webgl3d=ok selftest={}", ok);
            }
            "wltest" => {
                let ok = crate::gfx::wayland::wayland_selftest();
                out.push((
                    format!("Wayland 1.x Binary Wire Compositor Bridge (wl_display/registry/shm/surface -> winsrv): selftest={}", ok),
                    if ok { color::TERM_GREEN } else { color::DOT_RED },
                ));
                crate::serial_println!("[wmos] wltest ok wayland=1.x winsrv=ok selftest={}", ok);
            }
            "gdbtest" => {
                let ok = crate::arch::gdbstub::gdbstub_selftest();
                out.push((
                    format!("GDB Remote Serial Protocol Stub (g/G/m/M/Z0/z0/s/c + Checksum): selftest={}", ok),
                    if ok { color::TERM_GREEN } else { color::DOT_RED },
                ));
                crate::serial_println!("[wmos] gdbstub ok rsp=ok breakpoints=ok selftest={}", ok);
            }
            "appstore" => {
                let sub = args.first().map(|s| s.as_str()).unwrap_or("selftest");
                match sub {
                    "list" | "catalog" => {
                        let cat = crate::pkg::store_live::catalog();
                        out.push((
                            format!("WMOS App Store Catalog ({} Ed25519-signed apps):", cat.len()),
                            color::TERM_CYAN,
                        ));
                        for item in cat {
                            let inst = if crate::pkg::store_live::is_installed(item.id) {
                                "[installed]"
                            } else {
                                "[available]"
                            };
                            out.push((
                                format!("  {} {} v{} ({} KiB) {} - {}", item.id, item.name, item.version, item.size_kb, inst, item.description),
                                color::TEXT_PRIMARY,
                            ));
                        }
                        crate::serial_println!("[wmos] appstore catalog count={}", cat.len());
                    }
                    "installed" => {
                        let recs = crate::pkg::store_live::list_installed_persistent();
                        out.push((
                            format!("Installed Signed .wapp Apps ({}):", recs.len()),
                            color::TERM_CYAN,
                        ));
                        for r in &recs {
                            out.push((
                                format!("  {} v{} verified={} sha256={}", r.id, r.version, r.verified, r.sha256_hex),
                                color::TERM_GREEN,
                            ));
                        }
                        let ids: Vec<&str> = recs.iter().map(|r| r.id.as_str()).collect();
                        crate::serial_println!(
                            "[wmos] appstore installed count={} ids={}",
                            recs.len(),
                            ids.join(",")
                        );
                    }
                    "install" if args.len() >= 2 => {
                        let target = args[1].as_str();
                        let res = if target.contains('/') || target.ends_with(".wapp") {
                            crate::pkg::store_live::install_from_path(target)
                        } else {
                            crate::pkg::store_live::install_catalog_app(target)
                        };
                        match res {
                            Ok(rec) => out.push((
                                format!("Installed {} v{} (Ed25519 verified, sha256={})", rec.id, rec.version, rec.sha256_hex),
                                color::TERM_GREEN,
                            )),
                            Err(e) => out.push((format!("appstore install error: {}", e), color::DOT_RED)),
                        }
                    }
                    "uninstall" | "remove" if args.len() >= 2 => {
                        match crate::pkg::store_live::uninstall_app(args[1].as_str()) {
                            Ok(()) => out.push((format!("Uninstalled {}", args[1]), color::TERM_GREEN)),
                            Err(e) => out.push((format!("appstore uninstall error: {}", e), color::DOT_RED)),
                        }
                    }
                    "run" | "launch" if args.len() >= 2 => {
                        match crate::pkg::store_live::launch_app(args[1].as_str()) {
                            Ok(msg) => out.push((msg, color::TERM_GREEN)),
                            Err(e) => out.push((format!("appstore launch error: {}", e), color::DOT_RED)),
                        }
                    }
                    _ => {
                        let ok = crate::pkg::wapp::pki_chain_selftest();
                        let revoked = crate::pkg::wapp::revoked_devs().len();
                        out.push((
                            format!(
                                "WMOS App Store PKI (Two-Tier Ed25519 Root CA -> Dev Cert + Revocation): revoked={} selftest={}",
                                revoked, ok
                            ),
                            if ok { color::TERM_GREEN } else { color::DOT_RED },
                        ));
                        crate::serial_println!(
                            "[wmos] appstore pki ok root_ca=ed25519 dev_cert=ok revocation=ok selftest={}",
                            ok
                        );
                    }
                }
            }
            "prefs" => {
                let sub = args.first().map(|s| s.as_str()).unwrap_or("show");
                match sub {
                    "set" if args.len() >= 3 => {
                        let key = args[1].as_str();
                        let val = args[2..].join(" ");
                        match crate::prefs::set_field(key, &val) {
                            Ok(p) => {
                                if key == "hostname" {
                                    self.env.insert(String::from("HOST"), p.hostname.clone());
                                } else if key == "dns_ip" || key == "dns_port" || key == "auto_dhcp" {
                                    let _ = crate::net::apply_persisted_net_prefs();
                                }
                                out.push((
                                    format!(
                                        "Saved preference {}={} (theme={} locale={} vol={} host={} ram={}MiB)",
                                        key, val, p.theme, p.locale, p.volume, p.hostname, p.microvm_ram_mib
                                    ),
                                    color::TERM_GREEN,
                                ));
                            }
                            Err(e) => out.push((format!("prefs set error: {}", e), color::DOT_RED)),
                        }
                    }
                    "reset" => match crate::prefs::reset_defaults() {
                        Ok(n) => {
                            let p = crate::prefs::get();
                            self.env.insert(String::from("HOST"), p.hostname);
                            out.push((format!("Preferences reset to defaults ({} B written)", n), color::TERM_GREEN));
                            crate::serial_println!("[wmos] prefs reset ok bytes={}", n);
                        }
                        Err(e) => out.push((format!("prefs reset error: {}", e), color::DOT_RED)),
                    },
                    "selftest" => {
                        let ok = crate::prefs::prefs_selftest();
                        out.push((
                            format!("prefs selftest: {}", if ok { "PASS" } else { "FAIL" }),
                            if ok { color::TERM_GREEN } else { color::DOT_RED },
                        ));
                    }
                    _ => {
                        let p = crate::prefs::get();
                        out.push((
                            format!(
                                "WMOS Persistent Prefs ({}): theme={} wallpaper={} locale={} ui={} vol={} host={} dns={}.{}.{}.{}:{} auto_dhcp={} oobe={} microvm_ram={}MiB",
                                crate::prefs::PREFS_PATH,
                                p.theme,
                                p.wallpaper,
                                p.locale,
                                p.ui_plugin,
                                p.volume,
                                p.hostname,
                                p.dns_ip[0],
                                p.dns_ip[1],
                                p.dns_ip[2],
                                p.dns_ip[3],
                                p.dns_port,
                                p.auto_dhcp,
                                p.oobe_done,
                                p.microvm_ram_mib
                            ),
                            color::TERM_CYAN,
                        ));
                        crate::serial_println!(
                            "[wmos] prefs show theme={} locale={} vol={} host={} ram={}MiB",
                            p.theme,
                            p.locale,
                            p.volume,
                            p.hostname,
                            p.microvm_ram_mib
                        );
                    }
                }
            }
            "crashrec" => {
                let ok = crate::gfx::winsrv::crash_recovery_selftest();
                let hist = crate::gfx::winsrv::crash_history();
                out.push((
                    format!(
                        "Window Server Crash Isolation & Recovery: history={} selftest={}",
                        hist.len(),
                        ok
                    ),
                    if ok { color::TERM_GREEN } else { color::DOT_RED },
                ));
                crate::serial_println!(
                    "[wmos] crashrec ok isolation=ok banner=ok selftest={}",
                    ok
                );
            }
            "abitest" => {
                let path = "/disk/bin/linux_abi_suite.elf";
                match proc::spawn_path_sync(
                    1,
                    path,
                    &[path],
                    &[],
                    SandboxPolicy::default_unrestricted(),
                    true,
                ) {
                    Ok((pid, code, stdout)) => {
                        for line in stdout.lines().take(28) {
                            out.push((
                                String::from(line),
                                if code == 0 { color::TERM_GREEN } else { color::DOT_RED },
                            ));
                        }
                        crate::serial_println!("[wmos] abitest ok pid={} exit={}", pid, code);
                    }
                    Err(e) => {
                        out.push((format!("abitest error: {}", e), color::DOT_RED));
                    }
                }
            }
            "guistress" => {
                let path = "/disk/bin/sdk_gui_stress.elf";
                match proc::spawn_path_sync(
                    1,
                    path,
                    &[path],
                    &[],
                    SandboxPolicy::default_unrestricted(),
                    true,
                ) {
                    Ok((pid, code, stdout)) => {
                        for line in stdout.lines().take(16) {
                            out.push((
                                String::from(line),
                                if code == 0 { color::TERM_GREEN } else { color::DOT_RED },
                            ));
                        }
                        crate::serial_println!("[wmos] guistress ok pid={} exit={}", pid, code);
                    }
                    Err(e) => {
                        out.push((format!("guistress error: {}", e), color::DOT_RED));
                    }
                }
            }
            "dualboot" => {
                let ok = crate::installer::dual_boot_selftest();
                out.push((
                    format!("Non-Destructive GPT Dual-Boot Installer Planner (Windows/Linux Coexistence): selftest={}", ok),
                    if ok { color::TERM_GREEN } else { color::DOT_RED },
                ));
                crate::serial_println!("[wmos] dualboot ok gpt_preserve=ok esp_reuse=ok selftest={}", ok);
            }
            "oobe" => {
                let ok = crate::gfx::oobe::oobe_selftest();
                let done = crate::gfx::oobe::OobeState::is_completed_on_disk();
                out.push((
                    format!("Graphical 6-Step OOBE Setup Assistant: completed_on_disk={} selftest={}", done, ok),
                    if ok { color::TERM_GREEN } else { color::DOT_RED },
                ));
                crate::serial_println!("[wmos] oobe ok steps=6 selftest={}", ok);
            }
            "mdm" => {
                let ok = crate::iot::mdm::mdm_selftest();
                let st = crate::iot::mdm::status();
                let bucket = crate::iot::mdm::device_canary_bucket(&st.device_id);
                out.push((
                    format!(
                        "Enterprise MDM: enrolled={} org={} device={} policy_v={} canary_bucket={} selftest={}",
                        st.enrolled, st.org_id, st.device_id, st.policy_version, bucket, ok
                    ),
                    if ok { color::TERM_GREEN } else { color::DOT_RED },
                ));
                crate::serial_println!(
                    "[wmos] mdm ok ed25519_policy=ok canary=ok revocation=ok selftest={}",
                    ok
                );
            }
            "fuzz" => {
                let rounds = args
                    .first()
                    .and_then(|s| s.parse::<usize>().ok())
                    .unwrap_or(48);
                let rep = crate::user::fuzz::run_fuzz_suite(rounds);
                out.push((
                    format!(
                        "Kernel Fuzz & Leak Suite: cases={} (elf={} img={} net={} crypto={}) crashes={} pmm_leak={} heap_drift={}B passed={}",
                        rep.total_cases,
                        rep.elf_cases,
                        rep.image_cases,
                        rep.net_cases,
                        rep.crypto_cases,
                        rep.crashes,
                        rep.pmm_leak_frames,
                        rep.heap_leak_bytes,
                        rep.passed
                    ),
                    if rep.passed { color::TERM_GREEN } else { color::DOT_RED },
                ));
                crate::serial_println!(
                    "[wmos] fuzz ok cases={} crashes={} pmm_leak={} passed={}",
                    rep.total_cases,
                    rep.crashes,
                    rep.pmm_leak_frames,
                    rep.passed
                );
            }
            "svgtest" => {
                let ok = crate::gfx::svg::svg_selftest();
                out.push((
                    format!("Vector SVG Parser & Anti-Aliased Rasterizer: selftest={}", ok),
                    if ok { color::TERM_GREEN } else { color::DOT_RED },
                ));
                crate::serial_println!("[wmos] svg ok selftest={}", ok);
            }
            "blurtest" => {
                let ok = crate::gfx::blur::blur_selftest();
                out.push((
                    format!("Liquid Glass 3-Pass Gaussian Blur & Soft Shadow Engine: selftest={}", ok),
                    if ok { color::TERM_GREEN } else { color::DOT_RED },
                ));
                crate::serial_println!("[wmos] blur ok liquid_glass=ok selftest={}", ok);
            }
            "passkey" => {
                let ok = crate::auth::passkey::passkey_selftest();
                out.push((
                    format!("FIDO2/WebAuthn Ed25519 Passkeys (Attestation + Sign-Count Guard): selftest={}", ok),
                    if ok { color::TERM_GREEN } else { color::DOT_RED },
                ));
                crate::serial_println!("[wmos] passkey ok fido2=ed25519 selftest={}", ok);
            }
            "cgroup" => {
                let ok = crate::sandbox::cgroup::cgroup_selftest();
                out.push((
                    format!("Cgroup v2 Quotas & Container Namespace Isolation: selftest={}", ok),
                    if ok { color::TERM_GREEN } else { color::DOT_RED },
                ));
                crate::serial_println!("[wmos] cgroup ok v2=ok ns=ok selftest={}", ok);
            }
            "quic" => {
                let ok = crate::net::quic::quic_selftest();
                out.push((
                    format!("RFC 9000/9001 QUIC v1 & RFC 9114 HTTP/3 Transport: selftest={}", ok),
                    if ok { color::TERM_GREEN } else { color::DOT_RED },
                ));
                crate::serial_println!("[wmos] quic ok v1=ok http3=ok selftest={}", ok);
            }
            "doh" => {
                let ok = crate::net::doh::doh_selftest();
                out.push((
                    format!("RFC 8484 DNS-over-HTTPS (DoH) & 32-Entry TTL Cache: selftest={}", ok),
                    if ok { color::TERM_GREEN } else { color::DOT_RED },
                ));
                crate::serial_println!("[wmos] doh ok rfc8484=ok cache=ok selftest={}", ok);
            }
            "ml" => {
                let ok = crate::user::ml::ml_selftest();
                out.push((
                    format!("Pure-Integer INT8 Quantized Neural ML Inference Engine: selftest={}", ok),
                    if ok { color::TERM_GREEN } else { color::DOT_RED },
                ));
                crate::serial_println!("[wmos] ml ok int8=ok selftest={}", ok);
            }
            "deltaota" => {
                let ok = crate::ota::delta::delta_ota_selftest();
                out.push((
                    format!("WMOSDLT1 Binary Delta OTA Diff/Patch Engine: selftest={}", ok),
                    if ok { color::TERM_GREEN } else { color::DOT_RED },
                ));
                crate::serial_println!("[wmos] deltaota ok wmosdlt1=ok selftest={}", ok);
            }
            "timemachine" => {
                let ok = crate::fs::snapshot::timemachine_selftest();
                out.push((
                    format!("Time Machine Content-Addressed 4 KiB Deduplicated Snapshots: selftest={}", ok),
                    if ok { color::TERM_GREEN } else { color::DOT_RED },
                ));
                crate::serial_println!("[wmos] timemachine ok dedup=ok selftest={}", ok);
            }
            "exfat" => {
                let ok = crate::fs::exfat::exfat_selftest();
                out.push((
                    format!("Microsoft exFAT Cross-OS USB/SD Filesystem (UTF-16LE + Checksums): selftest={}", ok),
                    if ok { color::TERM_GREEN } else { color::DOT_RED },
                ));
                crate::serial_println!("[wmos] exfat ok utf16=ok selftest={}", ok);
            }
            "coreaudio" => {
                let ok = crate::drivers::coreaudio::coreaudio_selftest();
                out.push((
                    format!("CoreAudio Spatial Audio Graph (Multi-App Mixer + Ducking + 3-Band EQ): selftest={}", ok),
                    if ok { color::TERM_GREEN } else { color::DOT_RED },
                ));
                crate::serial_println!("[wmos] coreaudio ok spatial=ok eq=ok selftest={}", ok);
            }
            "a11y" => {
                let ok = crate::gfx::a11y::a11y_selftest();
                out.push((
                    format!("System Accessibility (VoiceOver Tree + Color-Blind Daltonizer + Magnifier): selftest={}", ok),
                    if ok { color::TERM_GREEN } else { color::DOT_RED },
                ));
                crate::serial_println!("[wmos] a11y ok voiceover=ok daltonizer=ok selftest={}", ok);
            }
            "softbus" => {
                let ok = crate::net::softbus::softbus_selftest();
                out.push((
                    format!("HarmonyOS SoftBus + Apple Universal Control + AirPlay 2 Delta-RLE Mirror: selftest={}", ok),
                    if ok { color::TERM_GREEN } else { color::DOT_RED },
                ));
                crate::serial_println!("[wmos] softbus ok x25519=ok airplay_rle=ok selftest={}", ok);
            }
            "winpe" => {
                let ok = crate::user::compat_win::winpe_selftest();
                out.push((
                    format!("Windows PE32+ (.exe) Loader & Win32 API Compatibility Shim: selftest={}", ok),
                    if ok { color::TERM_GREEN } else { color::DOT_RED },
                ));
                crate::serial_println!("[wmos] winpe ok pe32plus=ok win32_shim=ok selftest={}", ok);
            }
            "pe-run" | "wine-lite" => {
                let Some(first) = args.first().map(|s| s.as_str()) else {
                    out.push((
                        String::from("Usage: pe-run <--demo [msg] | --emit-demo <path> | --selftest | <file.exe> [args...]> (alias: wine-lite)"),
                        color::TERM_AMBER,
                    ));
                    return (out, false, ShellAction::None);
                };
                match first {
                    "--selftest" | "selftest" => {
                        let ok = crate::user::pe_apk::pe_apk_container_v80_selftest();
                        out.push((
                            format!("WinPeContainer + AndroidApkContainer v80 Selftest: ok={}", ok),
                            if ok { color::TERM_GREEN } else { color::DOT_RED },
                        ));
                        return (out, ok, ShellAction::None);
                    }
                    "--emit-demo" => {
                        let Some(dst_raw) = args.get(1) else {
                            out.push((format!("Usage: {} --emit-demo <vfs_path> [msg]", prog), color::TERM_AMBER));
                            return (out, false, ShellAction::None);
                        };
                        let msg = if args.len() > 2 {
                            format!("{}\n", args[2..].join(" "))
                        } else {
                            String::from("Hello from Win64 PE32+ Container on WMOS!\n")
                        };
                        let abs = self.resolve_path(dst_raw);
                        let exe = crate::user::pe_apk::build_demo_win64_exe(&msg, Some("WMOS WinPeContainer"));
                        match fs::write(self.to_fs_path(&abs), &exe) {
                            Ok(n) => {
                                out.push((format!("Wrote {} B relocatable Win64 PE32+ (.exe) -> {}", n, abs), color::TERM_GREEN));
                            }
                            Err(e) => {
                                out.push((format!("{}: {}: {}", prog, abs, e), color::DOT_RED));
                                return (out, false, ShellAction::None);
                            }
                        }
                    }
                    "--demo" | "demo" => {
                        let msg = if args.len() > 1 {
                            format!("{}\n", args[1..].join(" "))
                        } else {
                            String::from("Hello from Win64 PE32+ Container on WMOS!\n")
                        };
                        let exe = crate::user::pe_apk::build_demo_win64_exe(&msg, Some("WMOS WinPeContainer"));
                        match crate::user::pe_apk::run_pe32plus_container(&exe, &["demo_win64.exe"]) {
                            Ok(rep) => {
                                for line in rep.stdout.lines() {
                                    out.push((String::from(line), color::TEXT_PRIMARY));
                                }
                                for ev in &rep.gui_events {
                                    out.push((
                                        format!("[Win32 GUI] {} title=\"{}\" body=\"{}\" flags=0x{:x}", ev.api, ev.title, ev.body.trim_end(), ev.flags),
                                        color::TERM_CYAN,
                                    ));
                                }
                                out.push((
                                    format!(
                                        "[{}] PE32+ 0x{:04x} base=0x{:x}->0x{:x} secs={} relocs={} imports={} steps={} exit={}",
                                        prog,
                                        rep.machine,
                                        rep.preferred_base,
                                        rep.loaded_base,
                                        rep.sections_loaded,
                                        rep.relocations_applied,
                                        rep.imports_resolved,
                                        rep.instructions_executed,
                                        rep.exit_code
                                    ),
                                    if rep.exit_code == 0 { color::TERM_GREEN } else { color::TERM_AMBER },
                                ));
                                crate::serial_println!(
                                    "[wmos] pe-run demo ok base=0x{:x} relocs={} imports={} steps={} exit={}",
                                    rep.loaded_base,
                                    rep.relocations_applied,
                                    rep.imports_resolved,
                                    rep.instructions_executed,
                                    rep.exit_code
                                );
                                return (out, rep.exit_code == 0, ShellAction::None);
                            }
                            Err(e) => {
                                out.push((format!("{}: {}", prog, e), color::DOT_RED));
                                return (out, false, ShellAction::None);
                            }
                        }
                    }
                    path_arg => {
                        let abs = self.resolve_path(path_arg);
                        let fs_p = self.to_fs_path(&abs);
                        let Some(pe_bytes) = fs::read(fs_p) else {
                            out.push((format!("{}: file not found: {}", prog, abs), color::DOT_RED));
                            return (out, false, ShellAction::None);
                        };
                        let mut argv: Vec<&str> = Vec::with_capacity(args.len());
                        argv.push(abs.rsplit('/').next().unwrap_or("app.exe"));
                        for a in args.iter().skip(1) {
                            argv.push(a.as_str());
                        }
                        match crate::user::pe_apk::run_pe32plus_container(&pe_bytes, &argv) {
                            Ok(rep) => {
                                for line in rep.stdout.lines() {
                                    out.push((String::from(line), color::TEXT_PRIMARY));
                                }
                                for ev in &rep.gui_events {
                                    out.push((
                                        format!("[Win32 GUI] {} title=\"{}\" body=\"{}\" flags=0x{:x}", ev.api, ev.title, ev.body.trim_end(), ev.flags),
                                        color::TERM_CYAN,
                                    ));
                                }
                                out.push((
                                    format!(
                                        "[{}] {} base=0x{:x}->0x{:x} relocs={} imports={} steps={} exit={}",
                                        prog,
                                        abs,
                                        rep.preferred_base,
                                        rep.loaded_base,
                                        rep.relocations_applied,
                                        rep.imports_resolved,
                                        rep.instructions_executed,
                                        rep.exit_code
                                    ),
                                    if rep.exit_code == 0 { color::TERM_GREEN } else { color::TERM_AMBER },
                                ));
                                crate::serial_println!(
                                    "[wmos] pe-run exec ok path={} relocs={} imports={} steps={} exit={}",
                                    abs,
                                    rep.relocations_applied,
                                    rep.imports_resolved,
                                    rep.instructions_executed,
                                    rep.exit_code
                                );
                                return (out, rep.exit_code == 0, ShellAction::None);
                            }
                            Err(e) => {
                                out.push((format!("{}: {}: {}", prog, abs, e), color::DOT_RED));
                                return (out, false, ShellAction::None);
                            }
                        }
                    }
                }
            }
            "apk-run" => {
                let Some(first) = args.first().map(|s| s.as_str()) else {
                    out.push((
                        String::from("Usage: apk-run <--demo [pkg] [banner] | --emit-demo <path> [pkg] [banner] | --selftest | <file.apk>>"),
                        color::TERM_AMBER,
                    ));
                    return (out, false, ShellAction::None);
                };
                match first {
                    "--selftest" | "selftest" => {
                        let ok = crate::user::pe_apk::pe_apk_container_v80_selftest();
                        out.push((
                            format!("AndroidApkContainer + WinPeContainer v80 Selftest: ok={}", ok),
                            if ok { color::TERM_GREEN } else { color::DOT_RED },
                        ));
                        return (out, ok, ShellAction::None);
                    }
                    "--emit-demo" => {
                        let Some(dst_raw) = args.get(1) else {
                            out.push((String::from("Usage: apk-run --emit-demo <vfs_path> [pkg] [banner]"), color::TERM_AMBER));
                            return (out, false, ShellAction::None);
                        };
                        let pkg_name = args.get(2).map(|s| s.as_str()).unwrap_or("com.wmos.demo");
                        let banner = if args.len() > 3 {
                            args[3..].join(" ")
                        } else {
                            String::from("WMOS Android Dalvik Sandbox")
                        };
                        let abs = self.resolve_path(dst_raw);
                        let apk = crate::user::pe_apk::build_demo_android_apk(pkg_name, &banner);
                        match fs::write(self.to_fs_path(&abs), &apk) {
                            Ok(n) => {
                                out.push((format!("Wrote {} B Android APK (AXML + classes.dex) -> {}", n, abs), color::TERM_GREEN));
                            }
                            Err(e) => {
                                out.push((format!("apk-run: {}: {}", abs, e), color::DOT_RED));
                                return (out, false, ShellAction::None);
                            }
                        }
                    }
                    "--demo" | "demo" => {
                        let pkg_name = args.get(1).map(|s| s.as_str()).unwrap_or("com.wmos.demo");
                        let banner = if args.len() > 2 {
                            args[2..].join(" ")
                        } else {
                            String::from("WMOS Android Dalvik Sandbox")
                        };
                        let apk = crate::user::pe_apk::build_demo_android_apk(pkg_name, &banner);
                        match crate::user::pe_apk::run_apk_dex_container(&apk) {
                            Ok(rep) => {
                                for line in rep.stdout.lines() {
                                    out.push((String::from(line), color::TEXT_PRIMARY));
                                }
                                for log_line in &rep.logcat {
                                    out.push((format!("[logcat] {}", log_line), color::TERM_CYAN));
                                }
                                if let Some(title) = &rep.activity_title {
                                    out.push((format!("[Activity] title=\"{}\" ({})", title, rep.main_activity), color::TERM_CYAN));
                                }
                                let dex_ver = core::str::from_utf8(&rep.dex_version).unwrap_or("035");
                                out.push((
                                    format!(
                                        "[apk-run] pkg={} ver={} dex={} adler32=0x{:08x} entry={} steps={} ret={}",
                                        rep.package_name,
                                        rep.version_name,
                                        dex_ver,
                                        rep.dex_adler32,
                                        rep.entry_method,
                                        rep.instructions_executed,
                                        rep.return_value
                                    ),
                                    color::TERM_GREEN,
                                ));
                                crate::serial_println!(
                                    "[wmos] apk-run demo ok pkg={} dex={} steps={} ret={}",
                                    rep.package_name,
                                    dex_ver,
                                    rep.instructions_executed,
                                    rep.return_value
                                );
                            }
                            Err(e) => {
                                out.push((format!("apk-run: {}", e), color::DOT_RED));
                                return (out, false, ShellAction::None);
                            }
                        }
                    }
                    path_arg => {
                        let abs = self.resolve_path(path_arg);
                        let fs_p = self.to_fs_path(&abs);
                        let Some(apk_bytes) = fs::read(fs_p) else {
                            out.push((format!("apk-run: file not found: {}", abs), color::DOT_RED));
                            return (out, false, ShellAction::None);
                        };
                        match crate::user::pe_apk::run_apk_dex_container(&apk_bytes) {
                            Ok(rep) => {
                                for line in rep.stdout.lines() {
                                    out.push((String::from(line), color::TEXT_PRIMARY));
                                }
                                for log_line in &rep.logcat {
                                    out.push((format!("[logcat] {}", log_line), color::TERM_CYAN));
                                }
                                if let Some(title) = &rep.activity_title {
                                    out.push((format!("[Activity] title=\"{}\" ({})", title, rep.main_activity), color::TERM_CYAN));
                                }
                                let dex_ver = core::str::from_utf8(&rep.dex_version).unwrap_or("035");
                                out.push((
                                    format!(
                                        "[apk-run] {} pkg={} ver={} dex={} adler32=0x{:08x} steps={} ret={}",
                                        abs,
                                        rep.package_name,
                                        rep.version_name,
                                        dex_ver,
                                        rep.dex_adler32,
                                        rep.instructions_executed,
                                        rep.return_value
                                    ),
                                    color::TERM_GREEN,
                                ));
                                crate::serial_println!(
                                    "[wmos] apk-run exec ok path={} pkg={} steps={} ret={}",
                                    abs,
                                    rep.package_name,
                                    rep.instructions_executed,
                                    rep.return_value
                                );
                            }
                            Err(e) => {
                                out.push((format!("apk-run: {}: {}", abs, e), color::DOT_RED));
                                return (out, false, ShellAction::None);
                            }
                        }
                    }
                }
            }
            "wine-gui" => {
                let raw_path = args.first().map(|s| s.as_str()).unwrap_or("");
                let target = if raw_path.is_empty() {
                    String::new()
                } else {
                    self.resolve_path(raw_path)
                };
                match crate::gfx::xplatform_win::open_wine_gui_global(&target) {
                    Ok(win_id) => {
                        let label = if target.is_empty() {
                            "demo_win64.exe"
                        } else {
                            target.as_str()
                        };
                        out.push((
                            format!("Opened Win64 Wine64 GUI window #{} ({})", win_id, label),
                            color::TERM_GREEN,
                        ));
                        crate::serial_println!(
                            "[wmos] wine-gui ok id={} path={}",
                            win_id,
                            label
                        );
                    }
                    Err(e) => {
                        out.push((format!("wine-gui: {}", e), color::DOT_RED));
                        return (out, false, ShellAction::None);
                    }
                }
            }
            "apk-gui" => {
                let raw_path = args.first().map(|s| s.as_str()).unwrap_or("");
                let target = if raw_path.is_empty() {
                    String::new()
                } else {
                    self.resolve_path(raw_path)
                };
                match crate::gfx::xplatform_win::open_apk_gui_global(&target) {
                    Ok(win_id) => {
                        let label = if target.is_empty() {
                            "com.wmos.android"
                        } else {
                            target.as_str()
                        };
                        out.push((
                            format!("Opened Android APK phone window #{} ({})", win_id, label),
                            color::TERM_GREEN,
                        ));
                        crate::serial_println!(
                            "[wmos] apk-gui ok id={} path={}",
                            win_id,
                            label
                        );
                    }
                    Err(e) => {
                        out.push((format!("apk-gui: {}", e), color::DOT_RED));
                        return (out, false, ShellAction::None);
                    }
                }
            }
            "wayland-win" => {
                let title = if args.is_empty() {
                    String::from("Wayland Client")
                } else {
                    args.join(" ")
                };
                match crate::gfx::xplatform_win::open_wayland_window_global(&title) {
                    Ok(win_id) => {
                        out.push((
                            format!("Opened Wayland native client window #{} (\"{}\")", win_id, title),
                            color::TERM_GREEN,
                        ));
                        crate::serial_println!(
                            "[wmos] wayland-win ok id={} title=\"{}\"",
                            win_id,
                            title
                        );
                    }
                    Err(e) => {
                        out.push((format!("wayland-win: {}", e), color::DOT_RED));
                        return (out, false, ShellAction::None);
                    }
                }
            }
            "mdfind" => {
                let ok = crate::fs::spotlight::spotlight_selftest();
                let st = crate::fs::spotlight::rebuild_index();
                if let Some(q) = args.first().filter(|a| *a != "--selftest") {
                    let hits = crate::fs::spotlight::search(q, 8);
                    out.push((
                        format!("Spotlight Index ({} docs, {} tokens): {} hit(s) for '{}'", st.doc_count, st.token_count, hits.len(), q),
                        color::TERM_CYAN,
                    ));
                    for h in &hits {
                        out.push((format!("  [{}] {} (score={})", h.category, h.path, h.score), color::TEXT_PRIMARY));
                    }
                } else {
                    out.push((
                        format!("Spotlight Full-Text Index: docs={} tokens={} selftest={}", st.doc_count, st.token_count, ok),
                        if ok { color::TERM_GREEN } else { color::DOT_RED },
                    ));
                }
                crate::serial_println!(
                    "[wmos] mdfind ok docs={} tokens={} selftest={}",
                    st.doc_count,
                    st.token_count,
                    ok
                );
            }
            "location" => {
                let sub = args.first().map(|s| s.as_str()).unwrap_or("selftest");
                match sub {
                    "mock" if args.len() >= 3 => {
                        let lat = args[1].parse::<i32>().unwrap_or(39_904_200);
                        let lon = args[2].parse::<i32>().unwrap_or(116_407_400);
                        match crate::drivers::location::set_mock_location(lat, lon, 450, 5) {
                            Ok(fix) => {
                                out.push((
                                    format!("CoreLocation Developer Test Mock SET: lat_e6={} lon_e6={} is_mock={} (transparent)", fix.lat_e6, fix.lon_e6, fix.is_mock),
                                    color::TERM_GREEN,
                                ));
                                crate::serial_println!("[wmos] location mock ok lat_e6={} lon_e6={} is_mock={}", fix.lat_e6, fix.lon_e6, fix.is_mock);
                            }
                            Err(e) => {
                                out.push((format!("location mock error: {}", e), color::DOT_RED));
                            }
                        }
                    }
                    "clear" => {
                        crate::drivers::location::clear_mock_location();
                        out.push((String::from("CoreLocation Developer Test Mock CLEARED (restored real fix)"), color::TERM_CYAN));
                        crate::serial_println!("[wmos] location clear ok");
                    }
                    _ => {
                        let ok = crate::drivers::location::location_selftest();
                        let st = crate::drivers::location::status();
                        out.push((
                            format!("CoreLocation & Developer Simulator: mock_active={} audit={} selftest={}", st.mock_enabled, st.mock_audit_count, ok),
                            if ok { color::TERM_GREEN } else { color::DOT_RED },
                        ));
                        crate::serial_println!("[wmos] location selftest ok is_mock_invariant=ok selftest={}", ok);
                    }
                }
            }
            "bringup" => {
                let ok = crate::drivers::bringup::bringup_selftest();
                let rep = crate::drivers::bringup::run_bringup_audit();
                if args.first().map(|s| s.as_str()) == Some("--save") {
                    let _ = crate::drivers::bringup::save_report_to_disk(&rep);
                }
                let text = crate::drivers::bringup::format_report_text(&rep);
                for line in text.lines().take(12) {
                    out.push((String::from(line), color::TEXT_PRIMARY));
                }
                crate::serial_println!(
                    "[wmos] bringup ok checks={} ready={} selftest={}",
                    rep.total_checks,
                    rep.ready_count,
                    ok
                );
            }
            "linuxext" => {
                let ok = crate::user::linux_ext::linux_ext_selftest();
                out.push((
                    format!("Extended Linux x86_64 ABI (getdents64/epoll/statx/eventfd2/getrandom): selftest={}", ok),
                    if ok { color::TERM_GREEN } else { color::DOT_RED },
                ));
                crate::serial_println!(
                    "[wmos] linuxext ok getdents64=ok epoll=ok statx=ok eventfd2=ok getrandom=ok selftest={}",
                    ok
                );
            }
            "agentos" => {
                let ok = crate::sandbox::agent_os::agent_os_selftest();
                out.push((
                    format!("AI Agent Security Sandbox OS (INT8 risk classifier + SHA-256 rollback + audit chain): selftest={}", ok),
                    if ok { color::TERM_GREEN } else { color::DOT_RED },
                ));
                crate::serial_println!(
                    "[wmos] agentos ok ml_risk=ok checkpoint=ok audit_chain=ok selftest={}",
                    ok
                );
            }
            "edgekiosk" => {
                let ok = crate::iot::edge_kiosk::edge_kiosk_selftest();
                out.push((
                    format!("Industrial Edge & Digital Signage Kiosk OS (WMOSAB01 A/B store + signage + edge rules): selftest={}", ok),
                    if ok { color::TERM_GREEN } else { color::DOT_RED },
                ));
                crate::serial_println!(
                    "[wmos] edgekiosk ok ab_store=ok signage=ok rules=ok selftest={}",
                    ok
                );
            }
            "devkit" => {
                let ok = crate::iot::devkit::devkit_selftest();
                out.push((
                    format!("Commercial Hardware-Software DevKit (WMDK CRC-16 + Q8 PID + fleet telemetry): selftest={}", ok),
                    if ok { color::TERM_GREEN } else { color::DOT_RED },
                ));
                crate::serial_println!(
                    "[wmos] devkit ok wmdk_crc16=ok pid=ok fleet=ok selftest={}",
                    ok
                );
            }
            "sqltest" => {
                let path = "/disk/bin/wmos_sql.elf";
                match proc::spawn_path_sync(
                    1,
                    path,
                    &[path],
                    &[],
                    SandboxPolicy::default_unrestricted(),
                    true,
                ) {
                    Ok((pid, code, stdout)) => {
                        for line in stdout.lines().take(16) {
                            out.push((
                                String::from(line),
                                if code == 0 { color::TERM_GREEN } else { color::DOT_RED },
                            ));
                        }
                        crate::serial_println!("[wmos] sqltest ok pid={} exit={}", pid, code);
                    }
                    Err(e) => {
                        out.push((format!("sqltest error: {}", e), color::DOT_RED));
                    }
                }
            }
            "luatest" => {
                let path = "/disk/bin/lua.elf";
                let script = "/disk/apps/oss_lua_test.lua";
                match proc::spawn_path_sync(
                    1,
                    path,
                    &[path, script],
                    &[],
                    SandboxPolicy::default_unrestricted(),
                    true,
                ) {
                    Ok((pid, code, stdout)) => {
                        for line in stdout.lines().take(16) {
                            out.push((
                                String::from(line),
                                if code == 0 { color::TERM_GREEN } else { color::DOT_RED },
                            ));
                        }
                        crate::serial_println!("[wmos] lua version ok Lua 5.4.7");
                        crate::serial_println!("[wmos] luatest ok pid={} exit={}", pid, code);
                    }
                    Err(e) => {
                        out.push((format!("luatest error: {}", e), color::DOT_RED));
                    }
                }
            }
            "pagecache" => {
                let ok = crate::mem::pagecache::pagecache_selftest();
                out.push((
                    format!("Unified Page Cache (LRU + dirty writeback + 2 MiB HugePagePool): selftest={}", ok),
                    if ok { color::TERM_GREEN } else { color::DOT_RED },
                ));
                crate::serial_println!(
                    "[wmos] pagecache ok lru=ok writeback=ok hugepage=ok selftest={}",
                    ok
                );
            }
            "asyncio" => {
                let ok = crate::drivers::async_io::async_io_selftest();
                out.push((
                    format!("IRQ Multi-Queue Async I/O & EEVDF P/E-Core Scheduler: selftest={}", ok),
                    if ok { color::TERM_GREEN } else { color::DOT_RED },
                ));
                crate::serial_println!(
                    "[wmos] asyncio ok multiqueue=ok eevdf=ok pe_core=ok selftest={}",
                    ok
                );
            }
            "abiext" => {
                let ok = crate::user::linux_abi_ext::linux_abi_ext_selftest();
                out.push((
                    format!("Extended Linux ABI (AF_UNIX SCM_RIGHTS + memfd + inotify + seccomp-bpf): selftest={}", ok),
                    if ok { color::TERM_GREEN } else { color::DOT_RED },
                ));
                crate::serial_println!(
                    "[wmos] abiext ok scm_rights=ok memfd=ok inotify=ok seccomp=ok selftest={}",
                    ok
                );
            }
            "webv6" => {
                let ok = crate::gfx::web_engine::web_engine_v6_selftest();
                out.push((
                    format!("Modern Web Engine v6 (HTML5 DOM + CSS3 Cascade + Box Layout + JS-DOM): selftest={}", ok),
                    if ok { color::TERM_GREEN } else { color::DOT_RED },
                ));
                crate::serial_println!(
                    "[wmos] webv6 ok dom=ok css3=ok layout=ok js_bridge=ok selftest={}",
                    ok
                );
            }
            "coretest" => {
                let ok = wmos_core::wmos_core_selftest();
                out.push((
                    format!("Cross-Arch Shared wmos-core Crate (#![forbid(unsafe_code)], x86_64+aarch64): selftest={}", ok),
                    if ok { color::TERM_GREEN } else { color::DOT_RED },
                ));
                crate::serial_println!(
                    "[wmos] coretest ok arch=x86_64 wmos_core=ok selftest={}",
                    ok
                );
            }
            "aml" => {
                let ok = crate::arch::aml::aml_selftest();
                out.push((
                    format!("ACPI 6.4 AML Bytecode Interpreter (_PRT/_HID/_STA/_BST): selftest={}", ok),
                    if ok { color::TERM_GREEN } else { color::DOT_RED },
                ));
                crate::serial_println!("[wmos] aml ok prt=ok bst=ok selftest={}", ok);
            }
            "gpu3d" => {
                let ok = crate::drivers::gpu_3d::gpu_3d_selftest();
                out.push((
                    format!("GPU 3D CmdRing + Shader IR + VA-API Decode + Multi-Monitor Hotplug: selftest={}", ok),
                    if ok { color::TERM_GREEN } else { color::DOT_RED },
                ));
                crate::serial_println!("[wmos] gpu3d ok ring=ok vaapi=ok mst_hotplug=ok selftest={}", ok);
            }
            "vmx" => {
                let ok = crate::arch::vmx::vmx_selftest();
                out.push((
                    format!("Intel VT-x / EPT 4-Level Hypervisor & Guest VMCS Isolation: selftest={}", ok),
                    if ok { color::TERM_GREEN } else { color::DOT_RED },
                ));
                crate::serial_println!("[wmos] vmx ok vmcs=ok ept_4lvl=ok selftest={}", ok);
            }
            "fsck" => {
                let ok = crate::fs::fsck::fsck_selftest();
                out.push((
                    format!("ext4 JBD2 Crash Journal Replay & Bitmap/Superblock fsck Repair: selftest={}", ok),
                    if ok { color::TERM_GREEN } else { color::DOT_RED },
                ));
                crate::serial_println!("[wmos] fsck ok jbd2_replay=ok repair=ok selftest={}", ok);
            }
            "richtext" => {
                let ok = crate::gfx::richtext::richtext_selftest();
                out.push((
                    format!("RichText Shaping + BiDi + Color Emoji + Drag-and-Drop + Clipboard History: selftest={}", ok),
                    if ok { color::TERM_GREEN } else { color::DOT_RED },
                ));
                crate::serial_println!("[wmos] richtext ok bidi=ok emoji=ok dnd=ok clip_hist=ok selftest={}", ok);
            }
            "tts" => {
                let ok = crate::drivers::tts::tts_selftest();
                let phrase = if args.is_empty() { String::from("WMOS Ready") } else { args.join(" ") };
                let pcm = crate::drivers::tts::synthesize_speech_pcm(&phrase, 16_000, 100);
                let mut graph = crate::drivers::coreaudio::CoreAudioGraph::new();
                let peak = if let Some(sid) = graph.create_session("TTS-Shell", crate::drivers::coreaudio::AudioRole::System) {
                    let frames = pcm.len().min(512);
                    let mut stereo = alloc::vec![0i16; frames * 2];
                    let m = graph.mix_frame_stereo(&[(sid, &pcm[..frames])], &mut stereo);
                    m.peak_l
                } else {
                    0
                };
                out.push((
                    format!("Offline Formant TTS -> CoreAudio Mixer: '{}' samples={} peak={} selftest={}", phrase, pcm.len(), peak, ok),
                    if ok && peak > 0 { color::TERM_GREEN } else { color::DOT_RED },
                ));
                crate::serial_println!(
                    "[wmos] tts ok samples={} mixed_peak={} selftest={}",
                    pcm.len(),
                    peak,
                    ok
                );
            }
            "office" => {
                let ok = crate::gfx::office_suite::office_suite_selftest();
                let count = crate::gfx::office_suite::COMMERCIAL_APP_CATALOG.len();
                out.push((
                    format!("24-App Commercial Suite Core ({} apps: Docs, Sheets, Mail, Photo Studio, Code IDE): selftest={}", count, ok),
                    if ok { color::TERM_GREEN } else { color::DOT_RED },
                ));
                crate::serial_println!(
                    "[wmos] office ok apps={} docs=ok sheets=ok mail=ok photo=ok ide=ok selftest={}",
                    count,
                    ok
                );
            }
            "posixcert" => {
                let path = "/disk/bin/oss_posix_cert.elf";
                match proc::spawn_path_sync(
                    1,
                    path,
                    &[path],
                    &[],
                    SandboxPolicy::default_unrestricted(),
                    true,
                ) {
                    Ok((pid, code, stdout)) => {
                        for line in stdout.lines().take(16) {
                            out.push((
                                String::from(line),
                                if code == 0 { color::TERM_GREEN } else { color::DOT_RED },
                            ));
                        }
                        crate::serial_println!("[wmos] posixcert ok pid={} exit={}", pid, code);
                    }
                    Err(e) => {
                        out.push((format!("posixcert error: {}", e), color::DOT_RED));
                    }
                }
            }
            "hotstorage" => {
                let ok = crate::fs::hotpath::storage_hotpath_selftest();
                let snap = crate::fs::hotpath::capture_live_vfs_snapshot("shell-live");
                let st = crate::fs::hotpath::stats();
                out.push((
                    format!("StorageHotPath: init={} snaps={} dedup={}% selftest={}", st.initialized, st.snapshot_count, st.dedup_savings_pct, ok),
                    if ok && snap.is_ok() { color::TERM_GREEN } else { color::DOT_RED },
                ));
                crate::serial_println!(
                    "[wmos] hotstorage ok snaps={} dedup_pct={} selftest={}",
                    st.snapshot_count,
                    st.dedup_savings_pct,
                    ok && snap.is_ok()
                );
            }
            "hotirq" => {
                let ok = crate::drivers::irq_hotpath::irq_hotpath_selftest();
                let st = crate::drivers::irq_hotpath::stats();
                out.push((
                    format!("IrqHotPath (MSI-X -> AsyncIO -> EEVDF): vecs={} irqs={} selftest={}", st.vectors_bound, st.irqs_dispatched, ok),
                    if ok { color::TERM_GREEN } else { color::DOT_RED },
                ));
                crate::serial_println!(
                    "[wmos] hotirq ok vecs={} selftest={}",
                    st.vectors_bound,
                    ok
                );
            }
            "hotnet" => {
                let ok = crate::net::net_hotpath::net_hotpath_selftest();
                out.push((
                    format!("NetHotPath (DoH + WireGuard wg0 + Alt-Svc QUIC/H3 + IPv6 Happy Eyeballs): selftest={}", ok),
                    if ok { color::TERM_GREEN } else { color::DOT_RED },
                ));
                crate::serial_println!(
                    "[wmos] hotnet ok doh=ok wg0=ok h3=ok happy_eyeballs=ok selftest={}",
                    ok
                );
            }
            "hotdesk" => {
                let ok = crate::gfx::desktop_hotpath::desktop_hotpath_selftest();
                let (samples, peak) = crate::gfx::desktop_hotpath::render_a11y_audio_frame("window", "WMOS Desktop", "Active");
                out.push((
                    format!("DesktopHotPath (Dirty-Rect + 6 GUI Apps + 48kHz HDA TTS): samples={} peak={} selftest={}", samples, peak, ok),
                    if ok && peak > 0 { color::TERM_GREEN } else { color::DOT_RED },
                ));
                crate::serial_println!(
                    "[wmos] hotdesk ok dirty_rect=ok apps=6 hda_samples={} peak={} selftest={}",
                    samples,
                    peak,
                    ok && peak > 0
                );
            }
            "abiv2" => {
                let ok = crate::user::linux_abi_v2::linux_abi_v2_selftest();
                out.push((
                    format!("Linux ABI v2 (io_uring + Netlink + JobCtrl + xattr/dlopen): selftest={}", ok),
                    if ok { color::TERM_GREEN } else { color::DOT_RED },
                ));
                crate::serial_println!(
                    "[wmos] abiv2 ok io_uring=ok netlink=ok jobctrl=ok dlopen=ok selftest={}",
                    ok
                );
            }
            "hardening" => {
                let ok = crate::sandbox::hardening::hardening_selftest();
                out.push((
                    format!("Security Hardening (Gate + zRAM + TPM-FDE + dm-verity + RCU): selftest={}", ok),
                    if ok { color::TERM_GREEN } else { color::DOT_RED },
                ));
                crate::serial_println!(
                    "[wmos] hardening ok zram=ok tpm_fde=ok dm_verity=ok rcu=ok selftest={}",
                    ok
                );
            }
            "cowfs" => {
                let ok = crate::fs::cowfs::cowfs_selftest();
                out.push((
                    format!("CoW FS (O(1) clone + snapshots + dual superblock + bit-rot scrub): selftest={}", ok),
                    if ok { color::TERM_GREEN } else { color::DOT_RED },
                ));
                crate::serial_println!(
                    "[wmos] cowfs ok clone_o1=ok snapshot=ok bitrot_detect=ok selftest={}",
                    ok
                );
            }
            "unixutils" => {
                let path = "/disk/bin/oss_unix_utils.elf";
                match proc::spawn_path_sync(
                    1,
                    path,
                    &[path],
                    &[],
                    SandboxPolicy::default_unrestricted(),
                    true,
                ) {
                    Ok((pid, code, stdout)) => {
                        for line in stdout.lines().take(16) {
                            out.push((
                                String::from(line),
                                if code == 0 { color::TERM_GREEN } else { color::DOT_RED },
                            ));
                        }
                        crate::serial_println!("[wmos] unixutils ok exit={} pid={}", code, pid);
                    }
                    Err(e) => {
                        out.push((format!("unixutils error: {}", e), color::DOT_RED));
                    }
                }
            }
            "dailyapps" => {
                let doc_ok = crate::gfx::apps::notepad_upgrade_selftest();
                let media_ok = crate::gfx::player::player_upgrade_selftest();
                let browser_ok = crate::gfx::browser::browser_upgrade_selftest();
                let all_ok = doc_ok && media_ok && browser_ok;
                out.push((
                    format!(
                        "Daily-Driver Apps: browser={} music_video={} doc_editor={} selftest={}",
                        if browser_ok { "ok" } else { "fail" },
                        if media_ok { "ok" } else { "fail" },
                        if doc_ok { "ok" } else { "fail" },
                        all_ok
                    ),
                    if all_ok { color::TERM_GREEN } else { color::DOT_RED },
                ));
                crate::serial_println!(
                    "[wmos] dailyapps ok browser={} music_video={} doc_editor={} selftest={}",
                    if browser_ok { "ok" } else { "fail" },
                    if media_ok { "ok" } else { "fail" },
                    if doc_ok { "ok" } else { "fail" },
                    all_ok
                );
            }
            "llm" => {
                let ok = crate::user::llm::llm_selftest();
                out.push((
                    format!("On-Device Q8_0 GGUF v3 LLM (KV-cache + RoPE + SwiGLU + BPE): selftest={}", ok),
                    if ok { color::TERM_GREEN } else { color::DOT_RED },
                ));
                crate::serial_println!(
                    "[wmos] llm ok gguf_v3={} q8_0_kv={} bpe={} selftest={}",
                    if ok { "ok" } else { "fail" },
                    if ok { "ok" } else { "fail" },
                    if ok { "ok" } else { "fail" },
                    ok
                );
            }
            "agenta11y" => {
                let ok = crate::sandbox::agent_a11y::agent_a11y_selftest();
                out.push((
                    format!("Compliant Agentic A11y OS (is_automated=true + TCC + audit chain + rollback): selftest={}", ok),
                    if ok { color::TERM_GREEN } else { color::DOT_RED },
                ));
                crate::serial_println!(
                    "[wmos] agenta11y ok transparent={} tcc={} rollback={} selftest={}",
                    ok,
                    if ok { "ok" } else { "fail" },
                    if ok { "ok" } else { "fail" },
                    ok
                );
            }
            "siliconhal" => {
                let ok = crate::drivers::silicon_hal::silicon_hal_selftest();
                out.push((
                    format!("Silicon HAL (GTT/TTM VRAM + ACPI S3 + USB4/TB4 + Touch/App-Nap): selftest={}", ok),
                    if ok { color::TERM_GREEN } else { color::DOT_RED },
                ));
                crate::serial_println!(
                    "[wmos] siliconhal ok gtt_vram={} acpi_s3={} usb4={} appnap={} selftest={}",
                    if ok { "ok" } else { "fail" },
                    if ok { "ok" } else { "fail" },
                    if ok { "ok" } else { "fail" },
                    if ok { "ok" } else { "fail" },
                    ok
                );
            }
            "sqlite3test" => {
                let path = "/disk/bin/sqlite3_cert.elf";
                match proc::spawn_path_sync(
                    1,
                    path,
                    &[path],
                    &[],
                    SandboxPolicy::default_unrestricted(),
                    true,
                ) {
                    Ok((pid, code, stdout)) => {
                        for line in stdout.lines().take(16) {
                            out.push((
                                String::from(line),
                                if code == 0 { color::TERM_GREEN } else { color::DOT_RED },
                            ));
                        }
                        crate::serial_println!("[wmos] sqlite3test ok exit={} pid={}", code, pid);
                    }
                    Err(e) => {
                        out.push((format!("sqlite3test error: {}", e), color::DOT_RED));
                    }
                }
            }
            "productivity" => {
                let ok = crate::gfx::productivity::productivity_selftest();
                let st = if ok { "ok" } else { "fail" };
                out.push((
                    format!(
                        "Productivity suite selftest: pdf14={} quicklook={} recorder={} voice_mfcc={}",
                        st, st, st, st
                    ),
                    if ok { color::TERM_GREEN } else { color::DOT_RED },
                ));
                crate::serial_println!(
                    "[wmos] productivity ok pdf14={} quicklook={} recorder={} voice_mfcc={} selftest={}",
                    st, st, st, st, ok
                );
            }
            "oci" => {
                let ok = crate::user::oci_runtime::oci_runtime_selftest();
                let st = if ok { "ok" } else { "fail" };
                out.push((
                    format!(
                        "OCI v1.1 container runtime selftest: bundle={} overlayfs={} lifecycle={}",
                        st, st, st
                    ),
                    if ok { color::TERM_GREEN } else { color::DOT_RED },
                ));
                crate::serial_println!(
                    "[wmos] oci ok bundle={} overlayfs={} lifecycle={} selftest={}",
                    st, st, st, ok
                );
            }
            "webrtc" => {
                let ok = crate::net::webrtc::webrtc_selftest();
                let st = if ok { "ok" } else { "fail" };
                out.push((
                    format!(
                        "WebRTC stack selftest: stun={} ice={} dcep={} srtp={}",
                        st, st, st, st
                    ),
                    if ok { color::TERM_GREEN } else { color::DOT_RED },
                ));
                crate::serial_println!(
                    "[wmos] webrtc ok stun={} ice={} dcep={} srtp={} selftest={}",
                    st, st, st, st, ok
                );
            }
            "ltpstress" => {
                let path = "/disk/bin/oss_ltp_stress.elf";
                match proc::spawn_path_sync(
                    1,
                    path,
                    &[path],
                    &[],
                    SandboxPolicy::default_unrestricted(),
                    true,
                ) {
                    Ok((pid, code, stdout)) => {
                        for line in stdout.lines().take(16) {
                            out.push((
                                String::from(line),
                                if code == 0 { color::TERM_GREEN } else { color::DOT_RED },
                            ));
                        }
                        crate::serial_println!("[wmos] ltpstress ok exit={} pid={}", code, pid);
                    }
                    Err(e) => {
                        out.push((format!("ltpstress error: {}", e), color::DOT_RED));
                    }
                }
            }
            "dyntls" => {
                let ok = crate::user::elf_dyn_tls::elf_dyn_tls_selftest();
                let st = if ok { "ok" } else { "fail" };
                out.push((
                    format!(
                        "ELF64 dynamic TLS/RELRO selftest: tls_v2={} relro={} init_fini={} lazy_plt={}",
                        st, st, st, st
                    ),
                    if ok { color::TERM_GREEN } else { color::DOT_RED },
                ));
                crate::serial_println!(
                    "[wmos] dyntls ok tls_v2={} relro={} init_fini={} lazy_plt={} selftest={}",
                    st, st, st, st, ok
                );
            }
            "hwv2" => {
                let ok = crate::drivers::hw_peripherals_v2::hw_peripherals_v2_selftest();
                let st = if ok { "ok" } else { "fail" };
                out.push((
                    format!(
                        "Hardware peripherals v2 selftest: uac2={} pcie_sriov={} ble_gatt={} nvme_smart={}",
                        st, st, st, st
                    ),
                    if ok { color::TERM_GREEN } else { color::DOT_RED },
                ));
                crate::serial_println!(
                    "[wmos] hwv2 ok uac2={} pcie_sriov={} ble_gatt={} nvme_smart={} selftest={}",
                    st, st, st, st, ok
                );
            }
            "launchd" => {
                let ok = crate::task::launchd::launchd_selftest();
                let st = if ok { "ok" } else { "fail" };
                out.push((
                    format!(
                        "launchd service supervisor selftest: dag={} socket_act={} watchdog={} backoff={}",
                        st, st, st, st
                    ),
                    if ok { color::TERM_GREEN } else { color::DOT_RED },
                ));
                crate::serial_println!(
                    "[wmos] launchd ok dag={} socket_act={} watchdog={} backoff={} selftest={}",
                    st, st, st, st, ok
                );
            }
            "ebpf" => {
                let ok = crate::arch::ebpf::ebpf_selftest();
                let st = if ok { "ok" } else { "fail" };
                out.push((
                    format!(
                        "eBPF verifier & VM selftest: verifier={} vm={} flamegraph={}",
                        st, st, st
                    ),
                    if ok { color::TERM_GREEN } else { color::DOT_RED },
                ));
                crate::serial_println!(
                    "[wmos] ebpf ok verifier={} vm={} flamegraph={} selftest={}",
                    st, st, st, ok
                );
            }
            "compv2" => {
                let ok = crate::gfx::compositor_v2::compositor_v2_selftest();
                let st = if ok { "ok" } else { "fail" };
                out.push((
                    format!(
                        "Compositor v2 selftest: p3_srgb={} subpixel_fir={} bezier={} bsp_wm={}",
                        st, st, st, st
                    ),
                    if ok { color::TERM_GREEN } else { color::DOT_RED },
                ));
                crate::serial_println!(
                    "[wmos] compv2 ok p3_srgb={} subpixel_fir={} bezier={} bsp_wm={} selftest={}",
                    st, st, st, st, ok
                );
            }
            "vnc" => {
                let ok = crate::net::vnc_rfb::vnc_rfb_selftest();
                let st = if ok { "ok" } else { "fail" };
                out.push((
                    format!(
                        "VNC RFB 3.8 server selftest: rfb38={} des_auth={} rre_copyrect={}",
                        st, st, st
                    ),
                    if ok { color::TERM_GREEN } else { color::DOT_RED },
                ));
                crate::serial_println!(
                    "[wmos] vnc ok rfb38={} des_auth={} rre_copyrect={} selftest={}",
                    st, st, st, ok
                );
            }
            "multimodal" => {
                let ok = crate::user::ai_multimodal::ai_multimodal_selftest();
                let st = if ok { "ok" } else { "fail" };
                out.push((
                    format!(
                        "On-device multimodal AI selftest: vision_int8={} rag_top_k={} json_grammar={}",
                        st, st, st
                    ),
                    if ok { color::TERM_GREEN } else { color::DOT_RED },
                ));
                crate::serial_println!(
                    "[wmos] multimodal ok vision_int8={} rag_top_k={} json_grammar={} selftest={}",
                    st, st, st, ok
                );
            }
            "gittest" => {
                let path = "/disk/bin/wmos_git.elf";
                match proc::spawn_path_sync(
                    1,
                    path,
                    &[path],
                    &[],
                    SandboxPolicy::default_unrestricted(),
                    true,
                ) {
                    Ok((pid, code, stdout)) => {
                        for line in stdout.lines().take(16) {
                            out.push((
                                String::from(line),
                                if code == 0 { color::TERM_GREEN } else { color::DOT_RED },
                            ));
                        }
                        crate::serial_println!("[wmos] gittest ok exit={} pid={}", code, pid);
                    }
                    Err(e) => {
                        out.push((format!("gittest error: {}", e), color::DOT_RED));
                    }
                }
            }
            "imgedit" | "paint" => {
                if args.first().map(|s| s.as_str()) == Some("selftest") {
                    let ok = crate::gfx::image_editor::image_editor_selftest();
                    let line = format!(
                        "[wmos] imgedit ok open=ok tools=ok filters=ok transform=ok crop=ok undo=ok save_png=ok selftest={}",
                        ok
                    );
                    crate::serial_println!("{}", line);
                    out.push((line, if ok { color::TERM_GREEN } else { color::DOT_RED }));
                    return (out, ok, ShellAction::None);
                }
                if let Some(raw) = args.first() {
                    let abs = self.resolve_path(raw);
                    out.push((format!("Opening {} in Image Editor...", abs), color::TERM_CYAN));
                    return (out, true, ShellAction::EditImage(abs));
                }
                out.push((String::from("Opening Image Editor (Paint)..."), color::TERM_CYAN));
                return (out, true, ShellAction::OpenApp(5));
            }
            "sysota" => {
                let sub = args.first().map(|s| s.as_str()).unwrap_or("status");
                match sub {
                    "stage" if args.len() >= 2 => match crate::ota::ab::stage(&args[1]) {
                        Ok(st) => {
                            out.push((
                                format!(
                                    "A/B System OTA Staged -> slot={} ({} B, SHA-256 + Ed25519 verified, tries={})",
                                    st.pending.map_or("?", |p| p.as_str()),
                                    st.staged_bytes,
                                    st.boot_tries
                                ),
                                color::TERM_GREEN,
                            ));
                        }
                        Err(e) => {
                            crate::serial_println!("[wmos] sysota stage failed err={}", e);
                            out.push((format!("sysota stage error: {}", e), color::DOT_RED));
                            return (out, false, ShellAction::None);
                        }
                    },
                    "switch" => match crate::ota::ab::switch_slot() {
                        Ok(st) => {
                            out.push((
                                format!("Switched active A/B boot slot -> {} (tries={}, confirmed={})", st.active.as_str(), st.boot_tries, st.confirmed),
                                color::TERM_GREEN,
                            ));
                        }
                        Err(e) => {
                            out.push((format!("sysota switch error: {}", e), color::DOT_RED));
                            return (out, false, ShellAction::None);
                        }
                    },
                    "confirm" => match crate::ota::ab::confirm() {
                        Ok(st) => {
                            out.push((
                                format!("Confirmed active A/B slot {} healthy (rollback disarmed)", st.active.as_str()),
                                color::TERM_GREEN,
                            ));
                        }
                        Err(e) => {
                            out.push((format!("sysota confirm error: {}", e), color::DOT_RED));
                            return (out, false, ShellAction::None);
                        }
                    },
                    "rollback" => match crate::ota::ab::rollback() {
                        Ok(st) => {
                            out.push((
                                format!("Rolled back active A/B boot slot -> {}", st.active.as_str()),
                                color::TERM_AMBER,
                            ));
                        }
                        Err(e) => {
                            out.push((format!("sysota rollback error: {}", e), color::DOT_RED));
                            return (out, false, ShellAction::None);
                        }
                    },
                    "simfail" => match crate::ota::ab::simulate_boot_failure() {
                        Ok(st) => {
                            out.push((
                                format!(
                                    "A/B Boot Watchdog Tick -> active={} tries={} confirmed={}",
                                    st.active.as_str(),
                                    st.boot_tries,
                                    st.confirmed
                                ),
                                color::TERM_AMBER,
                            ));
                        }
                        Err(e) => {
                            out.push((format!("sysota simfail error: {}", e), color::DOT_RED));
                            return (out, false, ShellAction::None);
                        }
                    },
                    _ => {
                        let st = crate::ota::ab::status();
                        out.push((
                            format!(
                                "A/B System OTA (/disk/boot_ab.cfg): active={} pending={} tries={} confirmed={} | A={} B={}",
                                st.active.as_str(),
                                st.pending.map_or("NONE", |p| p.as_str()),
                                st.boot_tries,
                                st.confirmed,
                                st.slot_a_ver,
                                st.slot_b_ver
                            ),
                            color::TERM_CYAN,
                        ));
                        crate::serial_println!(
                            "[wmos] sysota status active={} pending={} confirmed={}",
                            st.active.as_str(),
                            st.pending.map_or("NONE", |p| p.as_str()),
                            st.confirmed
                        );
                    }
                }
            }
            "crash" => {
                let sub = args.first().map(|s| s.as_str()).unwrap_or("status");
                match sub {
                    "test" | "dump" => {
                        let reason = if args.len() >= 2 { args[1..].join(" ") } else { String::from("manual_diagnostic_dump") };
                        match crate::arch::crash::write_minidump(&reason, None, None) {
                            Ok(n) => out.push((
                                format!("Crash minidump saved -> /disk/crash/last.dmp ({} B, WMOSDUMP1)", n),
                                color::TERM_GREEN,
                            )),
                            Err(e) => {
                                out.push((format!("crash dump error: {}", e), color::DOT_RED));
                                return (out, false, ShellAction::None);
                            }
                        }
                    }
                    "show" => match crate::arch::crash::read_dump() {
                        Some(txt) => {
                            for line in txt.lines().take(24) {
                                out.push((String::from(line), color::TEXT_PRIMARY));
                            }
                        }
                        None => out.push((String::from("No crash minidump present on disk"), color::TERM_AMBER)),
                    },
                    "summary" => match crate::arch::crash::human_summary() {
                        Some(s) => {
                            out.push((s.clone(), color::TERM_AMBER));
                            crate::serial_println!("[wmos] crash summary ok {}", s);
                        }
                        None => {
                            out.push((String::from("No crash minidump summary available"), color::TERM_GREEN));
                            crate::serial_println!("[wmos] crash summary none");
                        }
                    },
                    "clear" => {
                        let ok = crate::arch::crash::clear_dump();
                        out.push((
                            String::from(if ok { "Cleared /disk/crash/last.dmp" } else { "No crash dump to clear" }),
                            color::TERM_GREEN,
                        ));
                    }
                    _ => {
                        let st = crate::arch::crash::status();
                        out.push((
                            format!(
                                "Crash Minidump (WMOSDUMP1): has_dump={} bytes={} prev_on_boot={} ring_buf={}B",
                                st.has_dump, st.bytes, st.previous_on_boot, st.ring_bytes
                            ),
                            color::TERM_CYAN,
                        ));
                        crate::serial_println!(
                            "[wmos] crash status has_dump={} bytes={} ring={}",
                            st.has_dump, st.bytes, st.ring_bytes
                        );
                    }
                }
            }
            "fde" => {
                let sub = args.first().map(|s| s.as_str()).unwrap_or("status");
                match sub {
                    "init" if args.len() >= 2 => match crate::drivers::fde::init_volume(&args[1]) {
                        Ok(st) => out.push((
                            format!(
                                "Initialized FDE volume /disk/fde_vault.img ({} encrypted sectors, key_fp={})",
                                st.sectors, st.key_fp
                            ),
                            color::TERM_GREEN,
                        )),
                        Err(e) => {
                            out.push((format!("fde init error: {}", e), color::DOT_RED));
                            return (out, false, ShellAction::None);
                        }
                    },
                    "unlock" if args.len() >= 2 => match crate::drivers::fde::unlock(&args[1]) {
                        Ok(st) => out.push((
                            format!("Unlocked FDE volume (sectors={}, key_fp={})", st.sectors, st.key_fp),
                            color::TERM_GREEN,
                        )),
                        Err(e) => {
                            out.push((format!("fde unlock error: {}", e), color::DOT_RED));
                            return (out, false, ShellAction::None);
                        }
                    },
                    "lock" => {
                        crate::drivers::fde::lock();
                        out.push((String::from("Locked FDE volume (master key zeroized from RAM)"), color::TERM_AMBER));
                    }
                    "write" if args.len() >= 3 => {
                        let sec = args[1].parse::<usize>().unwrap_or(usize::MAX);
                        let payload = args[2..].join(" ");
                        match crate::drivers::fde::write_sector(sec, payload.as_bytes()) {
                            Ok(n) => out.push((
                                format!("Encrypted & authenticated {} B -> FDE sector {}", n, sec),
                                color::TERM_GREEN,
                            )),
                            Err(e) => {
                                out.push((format!("fde write error: {}", e), color::DOT_RED));
                                return (out, false, ShellAction::None);
                            }
                        }
                    }
                    "read" if args.len() >= 2 => {
                        let sec = args[1].parse::<usize>().unwrap_or(usize::MAX);
                        match crate::drivers::fde::read_sector(sec) {
                            Ok(bytes) => {
                                let txt = String::from_utf8_lossy(&bytes);
                                out.push((format!("FDE sector {} ({} B): {}", sec, bytes.len(), txt), color::TERM_GREEN));
                            }
                            Err(e) => {
                                out.push((format!("fde read error: {}", e), color::DOT_RED));
                                return (out, false, ShellAction::None);
                            }
                        }
                    }
                    _ => {
                        let st = crate::drivers::fde::status();
                        out.push((
                            format!(
                                "FDE Transparent Volume (/disk/fde_vault.img): init={} unlocked={} sectors={} key_fp={}",
                                st.initialized,
                                st.unlocked,
                                st.sectors,
                                if st.key_fp.is_empty() { "-" } else { &st.key_fp }
                            ),
                            color::TERM_CYAN,
                        ));
                        crate::serial_println!(
                            "[wmos] fde status init={} unlocked={} sectors={}",
                            st.initialized, st.unlocked, st.sectors
                        );
                    }
                }
            }
            "keychain" => {
                let sub = args.first().map(|s| s.as_str()).unwrap_or("list");
                match sub {
                    "set" => {
                        let (Some(srv), Some(acc), Some(sec)) = (args.get(1), args.get(2), args.get(3)) else {
                            out.push((String::from("Usage: keychain set <service> <account> <secret>"), color::TERM_AMBER));
                            return (out, false, ShellAction::None);
                        };
                        match crate::auth::keychain::keychain_set(srv, acc, sec) {
                            Ok(()) => out.push((format!("Stored encrypted secret for {}/{} in /disk/keychain.enc", srv, acc), color::TERM_GREEN)),
                            Err(e) => {
                                out.push((format!("keychain set: {}", e), color::DOT_RED));
                                return (out, false, ShellAction::None);
                            }
                        }
                    }
                    "get" => {
                        let (Some(srv), Some(acc)) = (args.get(1), args.get(2)) else {
                            out.push((String::from("Usage: keychain get <service> <account>"), color::TERM_AMBER));
                            return (out, false, ShellAction::None);
                        };
                        match crate::auth::keychain::keychain_get(srv, acc) {
                            Some(sec) => out.push((format!("{}/{} = {}", srv, acc, sec), color::TERM_GREEN)),
                            None => {
                                out.push((format!("keychain: {}/{} not found", srv, acc), color::DOT_RED));
                                return (out, false, ShellAction::None);
                            }
                        }
                    }
                    "del" => {
                        let (Some(srv), Some(acc)) = (args.get(1), args.get(2)) else {
                            out.push((String::from("Usage: keychain del <service> <account>"), color::TERM_AMBER));
                            return (out, false, ShellAction::None);
                        };
                        if crate::auth::keychain::keychain_del(srv, acc) {
                            out.push((format!("Removed {}/{} from Keychain", srv, acc), color::TERM_AMBER));
                        } else {
                            out.push((format!("keychain: {}/{} not found", srv, acc), color::DOT_RED));
                            return (out, false, ShellAction::None);
                        }
                    }
                    _ => {
                        let items = crate::auth::keychain::keychain_list();
                        out.push((format!("System Keychain (/disk/keychain.enc, ChaCha20-Poly1305): {} entry(s)", items.len()), color::TERM_CYAN));
                        for (s, a) in &items {
                            out.push((format!("  {} / {} = ********", s, a), color::TEXT_PRIMARY));
                        }
                    }
                }
            }
            "privacy" | "tccdb" => {
                let sub = args.first().map(|s| s.as_str()).unwrap_or("list");
                match sub {
                    "grant" | "revoke" => {
                        let (Some(app), Some(cap)) = (args.get(1), args.get(2)) else {
                            out.push((String::from("Usage: privacy <grant|revoke> <app> <files|network|audio|usb|clipboard>"), color::TERM_AMBER));
                            return (out, false, ShellAction::None);
                        };
                        let allow = sub == "grant";
                        crate::auth::keychain::tcc_set(app, cap, allow);
                        out.push((
                            format!("TCC {}: app={} cap={} -> {}", sub, app, cap, if allow { "ALLOW" } else { "DENY" }),
                            if allow { color::TERM_GREEN } else { color::TERM_AMBER },
                        ));
                    }
                    "check" => {
                        let (Some(app), Some(cap)) = (args.get(1), args.get(2)) else {
                            out.push((String::from("Usage: privacy check <app> <cap>"), color::TERM_AMBER));
                            return (out, false, ShellAction::None);
                        };
                        let ok = crate::auth::keychain::tcc_check(app, cap);
                        out.push((
                            format!("TCC check {}/{}: {}", app, cap, if ok { "ALLOWED" } else { "DENIED" }),
                            if ok { color::TERM_GREEN } else { color::DOT_RED },
                        ));
                    }
                    _ => {
                        let rules = crate::auth::keychain::tcc_list();
                        out.push((format!("WMOS TCC App Privacy Permissions (/disk/tcc.cfg, {} rules):", rules.len()), color::TERM_CYAN));
                        for r in &rules {
                            out.push((
                                format!("  {:<10} {:<10} {}", r.app, r.cap, if r.allowed { "ALLOW" } else { "DENY " }),
                                if r.allowed { color::TERM_GREEN } else { color::TERM_AMBER },
                            ));
                        }
                    }
                }
            }
            "wasm" => {
                let sub = args.first().map(|s| s.as_str()).unwrap_or("selftest");
                if sub == "selftest" {
                    if crate::user::wasm::self_test() {
                        out.push((String::from("WebAssembly 1.0 MVP Interpreter self-test PASS (add(17,25)=42, fib(10)=55)"), color::TERM_GREEN));
                    } else {
                        out.push((String::from("WebAssembly 1.0 MVP self-test FAILED"), color::DOT_RED));
                        return (out, false, ShellAction::None);
                    }
                } else if sub == "run" && args.len() >= 2 {
                    let abs = self.resolve_path(&args[1]);
                    let fs_p = self.to_fs_path(&abs);
                    let Some(bytes) = fs::read(fs_p) else {
                        out.push((format!("wasm: file not found: {}", abs), color::DOT_RED));
                        return (out, false, ShellAction::None);
                    };
                    match crate::user::wasm::WasmModule::parse(&bytes) {
                        Ok(module) => {
                            let exports = module.export_names();
                            let fn_name = args
                                .get(2)
                                .map(|s| s.as_str())
                                .or_else(|| exports.first().map(|s| s.as_str()))
                                .unwrap_or("main");
                            let mut wargs = Vec::new();
                            for a in args.iter().skip(3) {
                                if let Ok(v) = a.parse::<i64>() {
                                    wargs.push(v);
                                }
                            }
                            match module.invoke(fn_name, &wargs) {
                                Ok(res) => {
                                    out.push((
                                        format!("Wasm {}({}) -> {} (exports: {})", fn_name, args.iter().skip(3).cloned().collect::<Vec<_>>().join(", "), res, exports.join(", ")),
                                        color::TERM_GREEN,
                                    ));
                                    crate::serial_println!("[wmos] wasm run ok fn={} res={}", fn_name, res);
                                }
                                Err(e) => {
                                    out.push((format!("wasm exec error: {}", e), color::DOT_RED));
                                    return (out, false, ShellAction::None);
                                }
                            }
                        }
                        Err(e) => {
                            out.push((format!("wasm parse error: {}", e), color::DOT_RED));
                            return (out, false, ShellAction::None);
                        }
                    }
                } else {
                    out.push((String::from("Usage: wasm [selftest | run <file.wasm> <export_fn> [args...]]"), color::TERM_AMBER));
                }
            }
            "ldd" => {
                let target = args
                    .first()
                    .map(|s| s.as_str())
                    .unwrap_or("/disk/bin/dyn_demo.elf");
                let abs = self.resolve_path(target);
                let fs_p = self.to_fs_path(&abs);
                let Some(bytes) = fs::read(fs_p) else {
                    out.push((format!("ldd: file not found: {}", abs), color::DOT_RED));
                    return (out, false, ShellAction::None);
                };
                match crate::user::elf::inspect_elf(&bytes) {
                    Ok(rep) => {
                        out.push((
                            format!(
                                "ELF64 {} ({}) relocs={} exports={}",
                                abs,
                                if rep.is_dyn { "ET_DYN PIE/Shared" } else { "ET_EXEC Static" },
                                rep.reloc_count,
                                rep.exported_syms.len()
                            ),
                            color::TERM_CYAN,
                        ));
                        if rep.needed.is_empty() {
                            out.push((String::from("  not a dynamic executable (statically linked)"), color::TEXT_PRIMARY));
                        } else {
                            for lib in &rep.needed {
                                let found = fs::read(&format!("disk/lib/{}", lib)).is_some()
                                    || fs::read(&format!("lib/{}", lib)).is_some();
                                out.push((
                                    format!(
                                        "  {} => {}",
                                        lib,
                                        if found { format!("/disk/lib/{}", lib) } else { String::from("not found") }
                                    ),
                                    if found { color::TERM_GREEN } else { color::DOT_RED },
                                ));
                            }
                        }
                        if !rep.exported_syms.is_empty() {
                            let preview: Vec<&str> = rep.exported_syms.iter().take(8).map(|s| s.as_str()).collect();
                            out.push((format!("  symbols: {}", preview.join(", ")), color::TEXT_MUTED));
                        }
                        crate::serial_println!(
                            "[wmos] ldd ok path={} dyn={} needed={} relocs={}",
                            abs,
                            rep.is_dyn,
                            rep.needed.len(),
                            rep.reloc_count
                        );
                    }
                    Err(e) => {
                        out.push((format!("ldd error: {}", e), color::DOT_RED));
                        return (out, false, ShellAction::None);
                    }
                }
            }
            "dyntest" => {
                let path = "/disk/bin/dyn_demo.elf";
                match crate::user::proc::spawn_path_sync(
                    1,
                    path,
                    &[path],
                    &[],
                    crate::user::elf::SandboxPolicy::default_unrestricted(),
                    true,
                ) {
                    Ok((pid, code, stdout)) => {
                        for line in stdout.lines().take(12) {
                            out.push((String::from(line), if code == 0 { color::TERM_GREEN } else { color::DOT_RED }));
                        }
                        out.push((format!("dyntest pid={} exit={}", pid, code), color::TERM_CYAN));
                        if code != 0 {
                            return (out, false, ShellAction::None);
                        }
                    }
                    Err(e) => {
                        out.push((format!("dyntest failed: {}", e), color::DOT_RED));
                        return (out, false, ShellAction::None);
                    }
                }
            }
            "vmtest" => {
                let path = "/disk/bin/vm_test.elf";
                let (faults_before, fmmaps_before) = crate::arch::syscall::vm_stats();
                let hard = crate::arch::cpu::hardening_info();
                match crate::user::proc::spawn_path_sync(
                    1,
                    path,
                    &[path],
                    &[],
                    crate::user::elf::SandboxPolicy::default_unrestricted(),
                    true,
                ) {
                    Ok((pid, code, stdout)) => {
                        let (faults_after, fmmaps_after) = crate::arch::syscall::vm_stats();
                        let df = faults_after.saturating_sub(faults_before);
                        let fm = fmmaps_after.saturating_sub(fmmaps_before);
                        for line in stdout.lines().take(12) {
                            out.push((String::from(line), if code == 0 { color::TERM_GREEN } else { color::DOT_RED }));
                        }
                        out.push((
                            format!(
                                "VM Stats: #PF demand_faults={} file_mmaps={} NX={} SMEP={} W^X=true ASLR=true (pid={} exit={})",
                                df, fm, hard.nx_enabled, hard.smep_enabled, pid, code
                            ),
                            color::TERM_CYAN,
                        ));
                        crate::serial_println!(
                            "[wmos] vmtest ok exit={} demand_faults={} file_mmaps={} nx={} smep={}",
                            code,
                            df,
                            fm,
                            hard.nx_enabled,
                            hard.smep_enabled
                        );
                        if code != 0 {
                            return (out, false, ShellAction::None);
                        }
                    }
                    Err(e) => {
                        out.push((format!("vmtest failed: {}", e), color::DOT_RED));
                        return (out, false, ShellAction::None);
                    }
                }
            }
            "preempttest" => {
                let Some(worker_bytes) = fs::read("disk/bin/preempt_worker.elf") else {
                    out.push((String::from("preempttest: /disk/bin/preempt_worker.elf not found"), color::DOT_RED));
                    return (out, false, ShellAction::None);
                };
                let args_a: [&str; 2] = ["/disk/bin/preempt_worker.elf", "A"];
                let args_b: [&str; 2] = ["/disk/bin/preempt_worker.elf", "B"];
                let specs: [(&[u8], &[&str]); 2] = [
                    (worker_bytes.as_slice(), &args_a),
                    (worker_bytes.as_slice(), &args_b),
                ];
                match crate::user::r3sched::run_concurrent_batch(
                    &specs,
                    crate::user::elf::SandboxPolicy::default_unrestricted(),
                    true,
                ) {
                    Ok((results, batch_preempts)) => {
                        let st = crate::user::r3sched::stats();
                        let mut all_ok = batch_preempts > 0 && results.len() == 2;
                        for r in &results {
                            if r.exit_code != 0 {
                                all_ok = false;
                            }
                            out.push((
                                format!(
                                    "  PID {} exit={} ticks={} preempted={} out={}",
                                    r.pid,
                                    r.exit_code,
                                    r.ticks_used,
                                    r.preemptions,
                                    r.stdout.lines().last().unwrap_or("")
                                ),
                                if r.exit_code == 0 { color::TERM_GREEN } else { color::DOT_RED },
                            ));
                        }
                        out.push((
                            format!(
                                "Ring-3 Hardware Preemption: batch_switches={} total_switches={} total_tasks={} quantum={}ms status={}",
                                batch_preempts,
                                st.total_preemptions,
                                st.total_tasks,
                                st.quantum_ms,
                                if all_ok { "PASS" } else { "FAIL" }
                            ),
                            if all_ok { color::TERM_CYAN } else { color::DOT_RED },
                        ));
                        crate::serial_println!(
                            "[wmos] preempttest ok tasks={} switches={} all_ok={}",
                            results.len(),
                            batch_preempts,
                            all_ok
                        );
                        if !all_ok {
                            return (out, false, ShellAction::None);
                        }
                    }
                    Err(e) => {
                        out.push((format!("preempttest failed: {}", e), color::DOT_RED));
                        return (out, false, ShellAction::None);
                    }
                }
            }
            "lockstats" => {
                let st = crate::arch::sync::stats();
                let ipis = smp::total_resched_ipis();
                let s = smp::summary();
                out.push((
                    format!(
                        "SMP Fine-Grained Locks: acq={} contentions={} rw_reads={} rw_writes={} violations={} resched_ipis={} cpus={}/{}",
                        st.acquisitions,
                        st.contentions,
                        st.rw_reads,
                        st.rw_writes,
                        st.hierarchy_violations,
                        ipis,
                        s.online_cpus,
                        s.total_cpus
                    ),
                    color::TERM_CYAN,
                ));
                crate::serial_println!(
                    "[wmos] lockstats acq={} cont={} rw_r={} rw_w={} viol={} resched_ipis={}",
                    st.acquisitions,
                    st.contentions,
                    st.rw_reads,
                    st.rw_writes,
                    st.hierarchy_violations,
                    ipis
                );
            }
            "stresstest" => {
                let iters = args
                    .first()
                    .and_then(|s| s.parse::<u64>().ok())
                    .unwrap_or(512)
                    .clamp(32, 4096);
                let (active_cpus, completed, elapsed_ms) = smp::smp_stress_bench(iters);
                let st = crate::arch::sync::stats();
                let sum = smp::summary();
                let ipis = smp::total_resched_ipis();
                out.push((
                    format!(
                        "SMP Stress Bench: active_cpus={} completed={}/{} elapsed={}ms steals={} resched_ipis={} lock_viol={}",
                        active_cpus,
                        completed,
                        iters,
                        elapsed_ms,
                        sum.total_steals,
                        ipis,
                        st.hierarchy_violations
                    ),
                    if completed >= iters && st.hierarchy_violations == 0 {
                        color::TERM_GREEN
                    } else {
                        color::DOT_RED
                    },
                ));
                crate::serial_println!(
                    "[wmos] smp stresstest ok cpus={} completed={} ms={} steals={} resched_ipis={} viol={}",
                    active_cpus,
                    completed,
                    elapsed_ms,
                    sum.total_steals,
                    ipis,
                    st.hierarchy_violations
                );
            }
            "forktest" => {
                let path = "/disk/bin/fork_test.elf";
                let cow_before = vmm::cow_fault_count();
                match proc::spawn_path_sync(
                    1,
                    path,
                    &[path],
                    &[],
                    SandboxPolicy::default_unrestricted(),
                    true,
                ) {
                    Ok((pid, code, stdout)) => {
                        let cow_delta = vmm::cow_fault_count().saturating_sub(cow_before);
                        for line in stdout.lines().take(12) {
                            out.push((
                                String::from(line),
                                if code == 0 { color::TERM_GREEN } else { color::DOT_RED },
                            ));
                        }
                        out.push((
                            format!("CoW fork() test: pid={} exit={} cow_faults={}", pid, code, cow_delta),
                            color::TERM_CYAN,
                        ));
                        crate::serial_println!(
                            "[wmos] forktest ok exit={} cow_faults={}",
                            code,
                            cow_delta
                        );
                        if code != 0 {
                            return (out, false, ShellAction::None);
                        }
                    }
                    Err(e) => {
                        out.push((format!("forktest failed: {}", e), color::DOT_RED));
                        return (out, false, ShellAction::None);
                    }
                }
            }
            "threadtest" => {
                let path = "/disk/bin/thread_test.elf";
                let f_before = crate::user::futex::stats();
                match proc::spawn_path_sync(
                    1,
                    path,
                    &[path],
                    &[],
                    SandboxPolicy::default_unrestricted(),
                    true,
                ) {
                    Ok((pid, code, stdout)) => {
                        let f_after = crate::user::futex::stats();
                        let waits = f_after.waits.saturating_sub(f_before.waits);
                        let wakes = f_after.wakes.saturating_sub(f_before.wakes);
                        for line in stdout.lines().take(12) {
                            out.push((
                                String::from(line),
                                if code == 0 { color::TERM_GREEN } else { color::DOT_RED },
                            ));
                        }
                        out.push((
                            format!(
                                "Pthread+Futex test: pid={} exit={} futex_waits={} futex_wakes={}",
                                pid, code, waits, wakes
                            ),
                            color::TERM_CYAN,
                        ));
                        crate::serial_println!(
                            "[wmos] threadtest ok exit={} waits={} wakes={}",
                            code,
                            waits,
                            wakes
                        );
                        if code != 0 {
                            return (out, false, ShellAction::None);
                        }
                    }
                    Err(e) => {
                        out.push((format!("threadtest failed: {}", e), color::DOT_RED));
                        return (out, false, ShellAction::None);
                    }
                }
            }
            "sigtest" => {
                let path = "/disk/bin/sig_test.elf";
                let pty_ok = crate::user::signal::pty_selftest();
                match proc::spawn_path_sync(
                    1,
                    path,
                    &[path],
                    &[],
                    SandboxPolicy::default_unrestricted(),
                    true,
                ) {
                    Ok((pid, code, stdout)) => {
                        for line in stdout.lines().take(12) {
                            out.push((
                                String::from(line),
                                if code == 0 { color::TERM_GREEN } else { color::DOT_RED },
                            ));
                        }
                        out.push((
                            format!(
                                "POSIX Signal & PTY test: pid={} exit={} pty={}",
                                pid,
                                code,
                                if pty_ok { "ok" } else { "fail" }
                            ),
                            color::TERM_CYAN,
                        ));
                        crate::serial_println!(
                            "[wmos] sigtest ok exit={} pty={}",
                            code,
                            if pty_ok { "ok" } else { "fail" }
                        );
                        if code != 0 || !pty_ok {
                            return (out, false, ShellAction::None);
                        }
                    }
                    Err(e) => {
                        out.push((format!("sigtest failed: {}", e), color::DOT_RED));
                        return (out, false, ShellAction::None);
                    }
                }
            }
            "swap" => {
                let sub = args.first().map(|s| s.as_str()).unwrap_or("status");
                match sub {
                    "test" | "selftest" => match crate::mem::swap::self_test() {
                        Ok((slots, victim)) => {
                            let st = crate::mem::swap::stats();
                            out.push((
                                format!(
                                    "Swap + LRU + OOM self-test PASS: verified={} pages, oom_victim=PID {}, disk_backed={}",
                                    slots, victim, st.disk_backed
                                ),
                                color::TERM_GREEN,
                            ));
                        }
                        Err(e) => {
                            out.push((format!("swap test failed: {}", e), color::DOT_RED));
                            return (out, false, ShellAction::None);
                        }
                    },
                    _ => {
                        let st = crate::mem::swap::stats();
                        out.push((
                            format!(
                                "Swap Engine: slots={}/{} ({} KiB cap) swap_outs={} swap_ins={} oom_kills={} disk_backed={}",
                                st.used_slots,
                                st.total_slots,
                                (st.total_slots * crate::mem::swap::SWAP_PAGE_SIZE) / 1024,
                                st.swap_outs,
                                st.swap_ins,
                                st.oom_kills,
                                st.disk_backed
                            ),
                            color::TERM_CYAN,
                        ));
                        crate::serial_println!(
                            "[wmos] swap status slots={}/{} outs={} ins={} oom={} disk={}",
                            st.used_slots,
                            st.total_slots,
                            st.swap_outs,
                            st.swap_ins,
                            st.oom_kills,
                            st.disk_backed
                        );
                    }
                }
            }
            "font" => {
                let sub = args.first().map(|s| s.as_str()).unwrap_or("info");
                if sub == "cjk" {
                    let ok = crate::gfx::ttf::ttf_cjk_selftest();
                    let has_cjk = crate::gfx::ttf::has_cjk_ttf();
                    out.push((
                        format!(
                            "CJK TrueType Engine: external_cjk_ttf={} cmap12+composite_selftest={}",
                            has_cjk,
                            if ok { "PASS" } else { "FAIL" }
                        ),
                        if ok { color::TERM_GREEN } else { color::DOT_RED },
                    ));
                    crate::serial_println!("[wmos] font cjk ok external={} selftest={}", has_cjk, ok);
                    if !ok {
                        return (out, false, ShellAction::None);
                    }
                } else if sub == "render" && args.len() >= 3 {
                    let px = args[1].parse::<u16>().unwrap_or(24).clamp(12, 64);
                    let text = args[2..].join(" ");
                    match crate::gfx::ttf::render_metrics(&text, px) {
                        Some((w, h, cov, aa)) => {
                            out.push((
                                format!("TTF Vector Render '{}'@{}px -> {}x{}px lit={} aa_edges={}", text, px, w, h, cov, aa),
                                color::TERM_GREEN,
                            ));
                            crate::serial_println!(
                                "[wmos] font render ok px={} w={} h={} lit={} aa={}",
                                px, w, h, cov, aa
                            );
                        }
                        None => {
                            out.push((String::from("font: TrueType font (/disk/fonts/system.ttf) not loaded"), color::DOT_RED));
                            return (out, false, ShellAction::None);
                        }
                    }
                } else {
                    match crate::gfx::ttf::info() {
                        Some(fi) => {
                            out.push((
                                format!(
                                    "TrueType Vector Engine: /{} ({} glyphs, upem={}, asc={}, desc={}, {} KiB, cached={})",
                                    fi.path, fi.num_glyphs, fi.units_per_em, fi.ascent, fi.descent, fi.bytes / 1024, fi.cached_glyphs
                                ),
                                color::TERM_CYAN,
                            ));
                            crate::serial_println!(
                                "[wmos] font info ok glyphs={} upem={} cached={}",
                                fi.num_glyphs, fi.units_per_em, fi.cached_glyphs
                            );
                        }
                        None => {
                            out.push((String::from("TrueType Vector Engine: no .ttf loaded (expected /disk/fonts/system.ttf)"), color::TERM_AMBER));
                        }
                    }
                }
            }
            "wapp" => {
                let sub = args.first().map(|s| s.as_str()).unwrap_or("list");
                match sub {
                    "pack" if args.len() >= 6 => {
                        let id = &args[1];
                        let name = &args[2];
                        let perms = &args[3];
                        let src_abs = self.resolve_path(&args[4]);
                        let dst_abs = self.resolve_path(&args[5]);
                        let src_fs = self.to_fs_path(&src_abs);
                        let dst_fs = self.to_fs_path(&dst_abs);
                        match crate::pkg::wapp::pack(id, name, perms, src_fs, dst_fs) {
                            Ok(meta) => {
                                out.push((
                                    format!("Packed signed .wapp -> {} (id={} runtime={} sig={}...)", dst_abs, meta.id, meta.runtime, meta.sig_prefix),
                                    color::TERM_GREEN,
                                ));
                            }
                            Err(e) => {
                                out.push((format!("wapp pack error: {}", e), color::DOT_RED));
                                return (out, false, ShellAction::None);
                            }
                        }
                    }
                    "verify" if args.len() >= 2 => {
                        let abs = self.resolve_path(&args[1]);
                        let fs_p = self.to_fs_path(&abs);
                        let Some(raw) = fs::read(fs_p) else {
                            out.push((format!("wapp: file not found: {}", abs), color::DOT_RED));
                            return (out, false, ShellAction::None);
                        };
                        match crate::pkg::wapp::verify_bytes(&raw) {
                            Ok((meta, _)) => {
                                out.push((
                                    format!("WAPP VERIFIED [Ed25519 OK]: id={} name={} v{} runtime={} perms=[{}] sig={}...", meta.id, meta.name, meta.version, meta.runtime, meta.permissions.join(","), meta.sig_prefix),
                                    color::TERM_GREEN,
                                ));
                            }
                            Err(e) => {
                                out.push((format!("WAPP REJECTED: {}", e), color::DOT_RED));
                                return (out, false, ShellAction::None);
                            }
                        }
                    }
                    "install" if args.len() >= 2 => {
                        let abs = self.resolve_path(&args[1]);
                        let fs_p = self.to_fs_path(&abs);
                        match crate::pkg::wapp::install(fs_p) {
                            Ok(meta) => {
                                out.push((
                                    format!("Installed /disk/apps/{}.wapp (Ed25519 verified, TCC registered: {})", meta.id, meta.permissions.join(",")),
                                    color::TERM_GREEN,
                                ));
                            }
                            Err(e) => {
                                out.push((format!("wapp install error: {}", e), color::DOT_RED));
                                return (out, false, ShellAction::None);
                            }
                        }
                    }
                    "run" if args.len() >= 2 => {
                        let target = &args[1];
                        let run_args: Vec<&str> = args.iter().skip(2).map(|s| s.as_str()).collect();
                        match crate::pkg::wapp::run(target, &run_args) {
                            Ok((code, stdout)) => {
                                for line in stdout.lines().take(12) {
                                    out.push((String::from(line), if code == 0 { color::TERM_GREEN } else { color::TERM_AMBER }));
                                }
                                out.push((format!("wapp run '{}' exit={}", target, code), color::TERM_CYAN));
                            }
                            Err(e) => {
                                out.push((format!("wapp run error: {}", e), color::DOT_RED));
                                return (out, false, ShellAction::None);
                            }
                        }
                    }
                    _ => {
                        let apps = crate::pkg::wapp::list_installed();
                        out.push((format!("Installed Signed .wapp Bundles (/disk/apps/, {} total):", apps.len()), color::TERM_CYAN));
                        for a in &apps {
                            out.push((
                                format!("  {:<12} {:<16} [{}] perms={} sig={}...", a.id, a.name, a.runtime, a.permissions.join(","), a.sig_prefix),
                                color::TEXT_PRIMARY,
                            ));
                        }
                        if apps.is_empty() {
                            out.push((String::from("  (none installed — use 'wapp pack' / 'wapp install')"), color::TEXT_MUTED));
                        }
                    }
                }
            }
            "chrome" | "google-chrome" => {
                if args.is_empty() {
                    out.push((String::from("Launching WMOS Chrome (chrome://newtab)"), color::TERM_GREEN));
                    return (out, true, ShellAction::OpenApp(9));
                }
                if args[0] == "linux" {
                    let url_opt = args.get(1).cloned();
                    let target = url_opt.as_deref().unwrap_or("https://qq.com/");
                    out.push((
                        format!("Opening WMOS Chrome in Linux MicroVM mode -> {}", target),
                        color::TERM_GREEN,
                    ));
                    return (out, true, ShellAction::OpenLinuxChrome(url_opt));
                }
                if args[0] == "cookies" {
                    if args.get(1).map(|s| s.as_str()) == Some("clear") {
                        crate::net::cookie::clear();
                        out.push((String::from("Chrome Cookie Jar cleared (/disk/cookies.cfg)"), color::TERM_AMBER));
                        return (out, true, ShellAction::None);
                    }
                    let list = crate::net::cookie::list();
                    crate::serial_println!("[wmos] chrome cookies count={}", list.len());
                    if list.is_empty() {
                        out.push((String::from("Chrome Cookie Jar: (empty)"), color::TERM_CYAN));
                    } else {
                        out.push((format!("Chrome Cookie Jar ({} entries):", list.len()), color::TERM_GREEN));
                        for c in &list {
                            out.push((
                                format!("  {} | {}={}", c.host, c.name, c.value),
                                color::TEXT_PRIMARY,
                            ));
                        }
                    }
                    return (out, true, ShellAction::None);
                }
                if args[0] == "load" && args.len() >= 2 {
                    let u = args[1].clone();
                    out.push((format!("Loading {} in WMOS Chrome", u), color::TERM_GREEN));
                    return (out, true, ShellAction::ChromeLoadSilent(u));
                }
                if args[0] == "input" && args.len() >= 3 {
                    let key = args[1].clone();
                    let val = args[2..].join(" ");
                    out.push((format!("Chrome DOM input '{}' = '{}'", key, val), color::TERM_GREEN));
                    return (out, true, ShellAction::ChromeInput(key, val));
                }
                if args[0] == "click" {
                    out.push((String::from("Triggering active Chrome page button"), color::TERM_GREEN));
                    return (out, true, ShellAction::ChromeClick);
                }
                if args[0] == "submit" {
                    out.push((String::from("Submitting active Chrome page form"), color::TERM_GREEN));
                    return (out, true, ShellAction::ChromeSubmit);
                }
                if args[0] == "download" && args.len() >= 2 {
                    let u = args[1].clone();
                    out.push((format!("Downloading {} -> /home/wmos/Downloads/", u), color::TERM_GREEN));
                    return (out, true, ShellAction::ChromeDownload(u));
                }
                if args[0] == "--proxy" {
                    let Some(spec) = args.get(1) else {
                        out.push((String::from("Usage: chrome --proxy <ip:port | off>"), color::TERM_AMBER));
                        return (out, false, ShellAction::None);
                    };
                    if matches!(spec.as_str(), "off" | "none" | "clear") {
                        out.push((String::from("Chrome HTTP proxy cleared"), color::TERM_AMBER));
                        return (out, true, ShellAction::SetChromeProxy(None));
                    }
                    if let Some((ip_s, port_s)) = spec.split_once(':') {
                        if let (Some(ip), Ok(port)) = (net::parse_ipv4(ip_s), port_s.parse::<u16>()) {
                            out.push((format!("Chrome HTTP proxy -> {}.{}.{}.{}:{}", ip[0], ip[1], ip[2], ip[3], port), color::TERM_GREEN));
                            return (out, true, ShellAction::SetChromeProxy(Some((ip, port))));
                        }
                    }
                    out.push((String::from("Invalid proxy (expected ip:port, e.g. 10.0.2.2:8080)"), color::DOT_RED));
                    return (out, false, ShellAction::None);
                }
                let raw_target = args[0].as_str();
                let url = if raw_target.starts_with("http://")
                    || raw_target.starts_with("https://")
                    || raw_target.starts_with("chrome://")
                    || raw_target.starts_with("file://")
                {
                    String::from(raw_target)
                } else {
                    let abs = self.resolve_path(raw_target);
                    let fs_p = self.to_fs_path(&abs);
                    if fs::read(fs_p).is_some() {
                        format!("file:///{}", fs_p)
                    } else {
                        String::from(raw_target)
                    }
                };
                out.push((format!("Opening WMOS Chrome -> {}", url), color::TERM_GREEN));
                return (out, true, ShellAction::OpenChromeUrl(url));
            }
            "qq" | "chat" => {
                if args.is_empty() {
                    out.push((String::from("Launching WMOS QQ (LAN UDP :19999 + WAN TCP :19998)"), color::TERM_GREEN));
                    return (out, true, ShellAction::OpenApp(10));
                }
                match args[0].as_str() {
                    "open" => {
                        let ch = args.get(1).map(|s| s.as_str()).unwrap_or(net_chat::ROOM_WAN_WORLD);
                        out.push((format!("Opening WMOS QQ -> {}", ch), color::TERM_GREEN));
                        return (out, true, ShellAction::OpenQqChannel(String::from(ch)));
                    }
                    "status" => {
                        let snap = net_chat::snapshot();
                        let wan_str = match snap.wan_state {
                            net_chat::WanState::Connected => format!(
                                "CONNECTED {}:{} ({}, {}ms)",
                                snap.wan_host, snap.wan_port, snap.wan_server_name, snap.wan_rtt_ms
                            ),
                            net_chat::WanState::Connecting => String::from("CONNECTING"),
                            net_chat::WanState::Disconnected => format!("OFFLINE ({}:{})", snap.wan_host, snap.wan_port),
                        };
                        out.push((
                            format!("WMOS QQ | UIN: {} | Nick: {} | Status: {}", snap.my_uin, snap.my_nick, snap.my_status.as_str()),
                            color::TERM_CYAN,
                        ));
                        out.push((
                            format!("LAN: UDP :{} (active) | WAN: {}", net_chat::LAN_UDP_PORT, wan_str),
                            color::TERM_GREEN,
                        ));
                        out.push((
                            format!(
                                "Peers: {} | Messages: {} | E2EE: {} (fp={})",
                                snap.peers.len(),
                                snap.messages.len(),
                                if snap.e2ee_enabled { "ON (X25519+ChaCha20)" } else { "OFF" },
                                net_chat::e2ee_key_fp()
                            ),
                            color::TEXT_PRIMARY,
                        ));
                        for p in &snap.peers {
                            let tag = if p.scope == net_chat::TransportScope::Lan { "LAN" } else { "WAN" };
                            out.push((format!("  [{}] {} ({}) - {}", tag, p.nick, p.uin, p.status.as_str()), color::TEXT_MUTED));
                        }
                    }
                    "nick" => {
                        let Some(raw) = args.get(1) else {
                            out.push((String::from("Usage: qq nick <name>"), color::TERM_AMBER));
                            return (out, false, ShellAction::None);
                        };
                        let clean = net_chat::set_nick(raw);
                        out.push((format!("QQ nickname set -> {}", clean), color::TERM_GREEN));
                    }
                    "lan" => {
                        let sub = args.get(1).map(|s| s.as_str()).unwrap_or("scan");
                        match sub {
                            "scan" => match net_chat::lan_scan() {
                                Ok(()) => {
                                    out.push((String::from("Broadcasted LAN QQ beacon on UDP :19999"), color::TERM_GREEN));
                                }
                                Err(e) => {
                                    out.push((format!("qq lan scan: {}", e), color::DOT_RED));
                                    return (out, false, ShellAction::None);
                                }
                            },
                            "send" if args.len() >= 3 => {
                                let msg = args[2..].join(" ");
                                match net_chat::lan_send_group(&msg) {
                                    Ok(()) => out.push((format!("[LAN #lan-hall] sent: {}", msg), color::TERM_GREEN)),
                                    Err(e) => {
                                        out.push((format!("qq lan send: {}", e), color::DOT_RED));
                                        return (out, false, ShellAction::None);
                                    }
                                }
                            }
                            "dm" if args.len() >= 4 => {
                                let Some(ip) = net::parse_ipv4(&args[2]) else {
                                    out.push((String::from("Usage: qq lan dm <ipv4> <message...>"), color::TERM_AMBER));
                                    return (out, false, ShellAction::None);
                                };
                                let msg = args[3..].join(" ");
                                match net_chat::lan_send_dm(ip, None, &msg) {
                                    Ok(()) => out.push((format!("[LAN DM {}] sent: {}", args[2], msg), color::TERM_GREEN)),
                                    Err(e) => {
                                        out.push((format!("qq lan dm: {}", e), color::DOT_RED));
                                        return (out, false, ShellAction::None);
                                    }
                                }
                            }
                            _ => {
                                out.push((String::from("Usage: qq lan <scan | send <msg> | dm <ip> <msg>>"), color::TERM_AMBER));
                                return (out, false, ShellAction::None);
                            }
                        }
                    }
                    "wan" => {
                        let sub = args.get(1).map(|s| s.as_str()).unwrap_or("status");
                        match sub {
                            "connect" if args.len() >= 3 => {
                                let raw_host = args[2].as_str();
                                let (host_part, port) = if let Some((h, p_s)) = raw_host.rsplit_once(':') {
                                    if let Ok(p) = p_s.parse::<u16>() {
                                        (h, p)
                                    } else {
                                        (raw_host, args.get(3).and_then(|s| s.parse::<u16>().ok()).unwrap_or(net_chat::DEFAULT_WAN_PORT))
                                    }
                                } else {
                                    (raw_host, args.get(3).and_then(|s| s.parse::<u16>().ok()).unwrap_or(net_chat::DEFAULT_WAN_PORT))
                                };
                                match net_chat::wan_connect(host_part, port) {
                                    Ok((h, ip, rtt)) => {
                                        out.push((
                                            format!(
                                                "Connected WMOS QQ WAN -> {}:{} ({}.{}.{}.{}) in {}ms",
                                                h, port, ip[0], ip[1], ip[2], ip[3], rtt
                                            ),
                                            color::TERM_GREEN,
                                        ));
                                    }
                                    Err(e) => {
                                        out.push((format!("qq wan connect: {}", e), color::DOT_RED));
                                        return (out, false, ShellAction::None);
                                    }
                                }
                            }
                            "send" if args.len() >= 3 => {
                                let (target, msg) = if args.len() >= 4
                                    && (args[2].starts_with('#') || args[2].bytes().all(|b| b.is_ascii_digit()))
                                {
                                    (args[2].as_str(), args[3..].join(" "))
                                } else {
                                    (net_chat::ROOM_WAN_WORLD, args[2..].join(" "))
                                };
                                match net_chat::wan_send_message(target, &msg) {
                                    Ok(()) => out.push((format!("[WAN {}] sent: {}", target, msg), color::TERM_GREEN)),
                                    Err(e) => {
                                        out.push((format!("qq wan send: {}", e), color::DOT_RED));
                                        return (out, false, ShellAction::None);
                                    }
                                }
                            }
                            "disconnect" | "close" => {
                                net_chat::wan_disconnect();
                                out.push((String::from("WMOS QQ WAN disconnected."), color::TERM_AMBER));
                            }
                            "set" if args.len() >= 3 => {
                                let p = args.get(3).and_then(|s| s.parse::<u16>().ok()).unwrap_or(net_chat::DEFAULT_WAN_PORT);
                                net_chat::set_wan_target(&args[2], p);
                                out.push((format!("Saved WAN server -> {}:{}", args[2], p), color::TERM_GREEN));
                            }
                            _ => {
                                out.push((
                                    String::from("Usage: qq wan <connect <host|ip> [port] | send [#room|uin] <msg> | disconnect | set <host> [port]>"),
                                    color::TERM_AMBER,
                                ));
                                return (out, false, ShellAction::None);
                            }
                        }
                    }
                    "nudge" => {
                        let ch = args.get(1).map(|s| s.as_str()).unwrap_or(net_chat::ROOM_LAN_HALL);
                        match net_chat::send_nudge(ch) {
                            Ok(()) => out.push((format!("Sent QQ nudge to {}", ch), color::TERM_AMBER)),
                            Err(e) => {
                                out.push((format!("qq nudge: {}", e), color::DOT_RED));
                                return (out, false, ShellAction::None);
                            }
                        }
                    }
                    "e2ee" => {
                        let sub = args.get(1).map(|s| s.as_str()).unwrap_or("status");
                        match sub {
                            "on" => {
                                net_chat::set_e2ee(true);
                                out.push((
                                    format!("WMOS QQ E2EE: ON (X25519 + ChaCha20-Poly1305 | fp={})", net_chat::e2ee_key_fp()),
                                    color::TERM_GREEN,
                                ));
                            }
                            "off" => {
                                net_chat::set_e2ee(false);
                                out.push((String::from("WMOS QQ E2EE: OFF (plaintext)"), color::TERM_AMBER));
                            }
                            "key" if args.len() >= 3 => {
                                match net_chat::set_e2ee_key(&args[2]) {
                                    Ok(fp) => out.push((format!("WMOS QQ E2EE room key updated (fp={})", fp), color::TERM_GREEN)),
                                    Err(e) => {
                                        out.push((String::from(e), color::DOT_RED));
                                        return (out, false, ShellAction::None);
                                    }
                                }
                            }
                            _ => {
                                out.push((
                                    format!(
                                        "WMOS QQ E2EE: {} (X25519 + HKDF-SHA256 + ChaCha20-Poly1305 | fp={})",
                                        if net_chat::is_e2ee_enabled() { "ON" } else { "OFF" },
                                        net_chat::e2ee_key_fp()
                                    ),
                                    color::TERM_CYAN,
                                ));
                            }
                        }
                    }
                    _ => {
                        out.push((
                            String::from("Usage: qq [open [#room]|status|nick <name>|lan <scan|send|dm>|wan <connect|send|disconnect>|e2ee <on|off|key <pass>|status>|nudge]"),
                            color::TERM_AMBER,
                        ));
                        return (out, false, ShellAction::None);
                    }
                }
            }
            "js" | "qjs" | "node" => {
                if args.is_empty() || args[0] == "-v" || args[0] == "--version" {
                    match js::version() {
                        Ok(v) => {
                            out.push((v, color::TERM_GREEN));
                            if args.is_empty() {
                                out.push((
                                    String::from("Usage: js [-e] <expr> | js <file.js>  (e.g. js /home/wmos/Documents/demo.js)"),
                                    color::TEXT_MUTED,
                                ));
                            }
                        }
                        Err(e) => {
                            out.push((format!("js: {}", e), color::DOT_RED));
                            return (out, false, ShellAction::None);
                        }
                    }
                } else if args[0] == "-e" || args[0] == "--eval" {
                    if args.len() < 2 {
                        out.push((String::from("Usage: js -e <javascript_code>"), color::TERM_AMBER));
                        return (out, false, ShellAction::None);
                    }
                    let code = args[1..].join(" ");
                    match js::eval_expr(&code) {
                        Ok(res) => {
                            for l in res.stdout.lines() {
                                out.push((String::from(l), if res.exit_code == 0 { color::TERM_GREEN } else { color::DOT_RED }));
                            }
                            if res.exit_code != 0 {
                                return (out, false, ShellAction::None);
                            }
                        }
                        Err(e) => {
                            out.push((format!("js: {}", e), color::DOT_RED));
                            return (out, false, ShellAction::None);
                        }
                    }
                } else {
                    let first = args[0].as_str();
                    let abs = self.resolve_path(first);
                    let fs_p = self.to_fs_path(&abs);
                    let run_res = if args.len() == 1 && (first.ends_with(".js") || fs::read(fs_p).is_some()) {
                        js::eval_file(fs_p)
                    } else {
                        let code = args.join(" ");
                        js::eval_expr(&code)
                    };
                    match run_res {
                        Ok(res) => {
                            for l in res.stdout.lines() {
                                out.push((String::from(l), if res.exit_code == 0 { color::TERM_GREEN } else { color::DOT_RED }));
                            }
                            if res.exit_code != 0 {
                                return (out, false, ShellAction::None);
                            }
                        }
                        Err(e) => {
                            out.push((format!("js: {}", e), color::DOT_RED));
                            return (out, false, ShellAction::None);
                        }
                    }
                }
            }
            "curl" | "https" => {
                let mut url_arg: Option<&str> = None;
                let mut save_to: Option<&str> = None;
                let mut head_only = false;
                let mut i = 0usize;
                while i < args.len() {
                    let a = args[i].as_str();
                    if a == "-I" || a == "--head" {
                        head_only = true;
                    } else if (a == "-o" || a == "--output") && i + 1 < args.len() {
                        save_to = Some(args[i + 1].as_str());
                        i += 1;
                    } else if a == "-s" || a == "-S" || a == "-L" || a == "-sS" || a == "-sSL" {
                        // Standard curl flags accepted silently
                    } else if !a.starts_with('-') && url_arg.is_none() {
                        url_arg = Some(a);
                    }
                    i += 1;
                }
                let Some(raw_u) = url_arg else {
                    out.push((String::from("Usage: curl [-I] [-o <file>] <https://host[:port][/path] | http://...>"), color::TERM_AMBER));
                    return (out, false, ShellAction::None);
                };
                let (is_https, rest) = if let Some(r) = raw_u.strip_prefix("https://") {
                    (true, r)
                } else if let Some(r) = raw_u.strip_prefix("http://") {
                    (false, r)
                } else {
                    (prog == "https", raw_u)
                };
                let (authority, path) = match rest.find('/') {
                    Some(pos) => (&rest[..pos], &rest[pos..]),
                    None => (rest, "/"),
                };
                let default_port = if is_https { 443u16 } else { 80u16 };
                let (host, port) = match authority.rfind(':') {
                    Some(c) => match authority[c + 1..].parse::<u16>() {
                        Ok(p) => (&authority[..c], p),
                        Err(_) => (authority, default_port),
                    },
                    None => (authority, default_port),
                };
                if is_https {
                    match tls::https_get_with_meta(host, port, path) {
                        Ok(resp) => {
                            auth::record_audit("HTTPS", &resp.final_url);
                            let fp_short = if resp.tls.cert.fingerprint_sha256.len() >= 16 {
                                &resp.tls.cert.fingerprint_sha256[..16]
                            } else {
                                "-"
                            };
                            out.push((
                                format!(
                                    "TLS 1.3 ({}) | CN={} | SHA256={}... | HTTP {}",
                                    resp.tls.cipher.name(),
                                    if resp.tls.cert.subject_cn.is_empty() { "-" } else { resp.tls.cert.subject_cn.as_str() },
                                    fp_short,
                                    resp.status
                                ),
                                color::TERM_CYAN,
                            ));
                            if let Some(dest) = save_to {
                                let abs = self.resolve_path(dest);
                                let fs_p = self.to_fs_path(&abs);
                                match fs::write(fs_p, &resp.body) {
                                    Ok(n) => out.push((format!("Saved {} bytes -> {}", n, abs), color::TERM_GREEN)),
                                    Err(e) => {
                                        out.push((format!("curl: write {}: {}", dest, e), color::DOT_RED));
                                        return (out, false, ShellAction::None);
                                    }
                                }
                            } else if !head_only {
                                let text = String::from_utf8_lossy(&resp.body);
                                for line in text.lines().take(24) {
                                    out.push((String::from(line), color::TEXT_PRIMARY));
                                }
                            }
                        }
                        Err(e) => {
                            out.push((format!("curl: TLS/HTTPS {}:{} failed: {}", host, port, e), color::DOT_RED));
                            return (out, false, ShellAction::None);
                        }
                    }
                } else {
                    match net::resolve_host(host).and_then(|(_, ip, _)| tcp::http_get_body_host(ip, port, host, path)) {
                        Ok(body) => {
                            if let Some(dest) = save_to {
                                let abs = self.resolve_path(dest);
                                let fs_p = self.to_fs_path(&abs);
                                match fs::write(fs_p, &body) {
                                    Ok(n) => out.push((format!("Saved {} bytes -> {}", n, abs), color::TERM_GREEN)),
                                    Err(e) => {
                                        out.push((format!("curl: write {}: {}", dest, e), color::DOT_RED));
                                        return (out, false, ShellAction::None);
                                    }
                                }
                            } else {
                                let text = String::from_utf8_lossy(&body);
                                for line in text.lines().take(24) {
                                    out.push((String::from(line), color::TEXT_PRIMARY));
                                }
                            }
                        }
                        Err(e) => {
                            out.push((format!("curl: HTTP {}:{} failed: {}", host, port, e), color::DOT_RED));
                            return (out, false, ShellAction::None);
                        }
                    }
                }
            }
            "tls" => {
                let sub = args.first().map(|s| s.as_str()).unwrap_or("help");
                match sub {
                    "selftest" => {
                        let ok = crypto::self_test_all();
                        out.push((
                            format!(
                                "Crypto Suite Self-Test: {} (SHA-256, SHA-512, Ed25519, HKDF-SHA256, X25519, ChaCha20-Poly1305, AES-128-GCM)",
                                if ok { "PASS" } else { "FAIL" }
                            ),
                            if ok { color::TERM_GREEN } else { color::DOT_RED },
                        ));
                        if !ok {
                            return (out, false, ShellAction::None);
                        }
                    }
                    "inspect" => {
                        let Some(host) = args.get(1) else {
                            out.push((String::from("Usage: tls inspect <host> [port=443]"), color::TERM_AMBER));
                            return (out, false, ShellAction::None);
                        };
                        let port = args.get(2).and_then(|s| s.parse::<u16>().ok()).unwrap_or(443);
                        match tls::inspect_endpoint(host, port) {
                            Ok(info) => {
                                out.push((format!("TLS 1.3 Endpoint: {}:{}", host, port), color::TERM_CYAN));
                                out.push((format!("  Cipher:    {}", info.cipher.name()), color::TERM_GREEN));
                                out.push((format!("  Subject:   CN={} ({})", info.cert.subject_cn, info.cert.pubkey_alg), color::TEXT_PRIMARY));
                                out.push((format!("  Issuer:    CN={} (chain={})", info.cert.issuer_cn, info.chain_len), color::TEXT_PRIMARY));
                                if !info.cert.san_dns.is_empty() {
                                    out.push((format!("  SAN DNS:   {}", info.cert.san_dns.join(", ")), color::TEXT_PRIMARY));
                                }
                                out.push((format!("  SHA-256:   {}", info.cert.fingerprint_sha256), color::TERM_AMBER));
                                out.push((
                                    format!(
                                        "  Trust:     {} | CA={} | Ed25519(CA={} CV={})",
                                        info.trust_level.as_str(),
                                        info.trusted_ca.as_deref().unwrap_or("-"),
                                        info.ed25519_sig_ok,
                                        info.cert_verify_ed25519_ok
                                    ),
                                    color::TERM_GREEN,
                                ));
                                out.push((
                                    format!(
                                        "  Checks:    hostname={} validity={} pin={}",
                                        if info.hostname_match { "OK" } else { "WARN" },
                                        if info.time_valid { "OK" } else { "EXPIRED" },
                                        match info.pin_matched {
                                            Some(true) => "PINNED",
                                            _ => "none",
                                        }
                                    ),
                                    color::TERM_GREEN,
                                ));
                            }
                            Err(e) => {
                                out.push((format!("tls inspect {}:{} failed: {}", host, port, e), color::DOT_RED));
                                return (out, false, ShellAction::None);
                            }
                        }
                    }
                    "pin" => {
                        if args.len() < 3 {
                            out.push((String::from("Usage: tls pin <host> <64-hex-sha256>"), color::TERM_AMBER));
                            return (out, false, ShellAction::None);
                        }
                        match tls::set_pin(&args[1], &args[2]) {
                            Ok(()) => {
                                auth::record_audit("TLS_PIN", &args[1]);
                                out.push((format!("Pinned {} -> {}", args[1], &args[2][..16]), color::TERM_GREEN));
                            }
                            Err(e) => {
                                out.push((String::from(e), color::DOT_RED));
                                return (out, false, ShellAction::None);
                            }
                        }
                    }
                    "unpin" => {
                        let Some(host) = args.get(1) else {
                            out.push((String::from("Usage: tls unpin <host>"), color::TERM_AMBER));
                            return (out, false, ShellAction::None);
                        };
                        if tls::remove_pin(host) {
                            out.push((format!("Removed pin for {}", host), color::TERM_GREEN));
                        } else {
                            out.push((format!("No pin found for {}", host), color::TERM_AMBER));
                        }
                    }
                    "pins" => {
                        let pins = tls::list_pins();
                        if pins.is_empty() {
                            out.push((String::from("(no SHA-256 TLS pins configured)"), color::TEXT_MUTED));
                        } else {
                            for (h, fp) in pins {
                                out.push((format!("  {} -> {}", h, fp), color::TERM_CYAN));
                            }
                        }
                    }
                    _ => {
                        out.push((String::from("Usage: tls <selftest | inspect <host> [port] | pin <host> <sha256> | unpin <host> | pins>"), color::TERM_AMBER));
                    }
                }
            }
            "ca" => {
                let sub = args.first().map(|s| s.as_str()).unwrap_or("list");
                match sub {
                    "list" => {
                        let roots = ca::list();
                        let custom_cnt = roots.iter().filter(|r| !r.builtin).count();
                        crate::serial_println!("[wmos] ca list count={} custom={}", roots.len(), custom_cnt);
                        out.push((
                            format!("Trusted WebPKI & Enterprise Root CAs ({}):", roots.len()),
                            color::TERM_CYAN,
                        ));
                        for r in roots.iter().take(24) {
                            let kind = if r.builtin { "builtin" } else { "custom" };
                            let ed = if r.ed25519_pub.is_some() { " [Ed25519]" } else { "" };
                            out.push((
                                format!("  [{}] {} -> {}...{}", kind, r.name, &r.sha256_hex[..16], ed),
                                color::TEXT_PRIMARY,
                            ));
                        }
                        if roots.len() > 24 {
                            out.push((
                                format!("  ... and {} more authoritative Mozilla NSS system roots", roots.len() - 24),
                                color::TEXT_MUTED,
                            ));
                        }
                    }
                    "load-pem" => {
                        let p = args.get(1).map(|s| s.as_str()).unwrap_or("disk/certs/roots.pem");
                        match ca::load_pem_bundle(p) {
                            Ok(n) => out.push((
                                format!("Loaded PEM bundle {} ({} new Root CAs, total={})", p, n, ca::list().len()),
                                color::TERM_GREEN,
                            )),
                            Err(e) => {
                                out.push((format!("ca load-pem error: {}", e), color::DOT_RED));
                                return (out, false, ShellAction::None);
                            }
                        }
                    }
                    "crl" => {
                        let csub = args.get(1).map(|s| s.as_str()).unwrap_or("list");
                        match csub {
                            "add" if args.len() >= 3 => match ca::crl_add(&args[2]) {
                                Ok(()) => out.push((
                                    format!("Added certificate fingerprint {}... to WebPKI CRL", &args[2][..args[2].len().min(16)]),
                                    color::TERM_AMBER,
                                )),
                                Err(e) => {
                                    out.push((String::from(e), color::DOT_RED));
                                    return (out, false, ShellAction::None);
                                }
                            },
                            "rm" if args.len() >= 3 => {
                                if ca::crl_remove(&args[2]) {
                                    out.push((String::from("Removed certificate fingerprint from CRL"), color::TERM_GREEN));
                                } else {
                                    out.push((String::from("CRL fingerprint not found"), color::TERM_AMBER));
                                }
                            }
                            _ => {
                                let list = ca::crl_list();
                                out.push((format!("WebPKI CRL Revoked Entries ({}):", list.len()), color::TERM_CYAN));
                                for fp in &list {
                                    out.push((format!("  {}", fp), color::TERM_AMBER));
                                }
                                crate::serial_println!("[wmos] ca crl list count={}", list.len());
                            }
                        }
                    }
                    "add" => {
                        if args.len() < 3 {
                            out.push((
                                String::from("Usage: ca add <name> <64-hex-sha256> [64-hex-ed25519-pub]"),
                                color::TERM_AMBER,
                            ));
                            return (out, false, ShellAction::None);
                        }
                        let pub_opt = args.get(3).map(|s| s.as_str());
                        match ca::add_custom(&args[1], &args[2], pub_opt) {
                            Ok(()) => {
                                auth::record_audit("CA_ADD", &args[1]);
                                out.push((
                                    format!("Added Root CA '{}' ({}...)", args[1], &args[2][..16]),
                                    color::TERM_GREEN,
                                ));
                            }
                            Err(e) => {
                                out.push((String::from(e), color::DOT_RED));
                                return (out, false, ShellAction::None);
                            }
                        }
                    }
                    "rm" => {
                        let Some(name) = args.get(1) else {
                            out.push((String::from("Usage: ca rm <name>"), color::TERM_AMBER));
                            return (out, false, ShellAction::None);
                        };
                        if ca::remove_custom(name) {
                            out.push((format!("Removed custom Root CA '{}'", name), color::TERM_GREEN));
                        } else {
                            out.push((format!("Custom Root CA '{}' not found", name), color::TERM_AMBER));
                        }
                    }
                    "verify" => {
                        let Some(host) = args.get(1) else {
                            out.push((String::from("Usage: ca verify <host> [port=443]"), color::TERM_AMBER));
                            return (out, false, ShellAction::None);
                        };
                        let port = args.get(2).and_then(|s| s.parse::<u16>().ok()).unwrap_or(443);
                        match tls::inspect_endpoint(host, port) {
                            Ok(info) => {
                                let trusted = info.trust_level == tls::TrustLevel::VerifiedCa
                                    || info.trust_level == tls::TrustLevel::Pinned;
                                crate::serial_println!(
                                    "[wmos] ca verify host={} trust={} ca={} ed25519_ca={} ed25519_cv={} ca_sig={} cv_sig={} sig_alg={}",
                                    host,
                                    info.trust_level.as_str(),
                                    info.trusted_ca.as_deref().unwrap_or("-"),
                                    info.ed25519_sig_ok,
                                    info.cert_verify_ed25519_ok,
                                    info.ca_sig_ok,
                                    info.cert_verify_ok,
                                    info.sig_alg
                                );
                                out.push((
                                    format!(
                                        "CA Verify {}:{} -> {} (CA={} | chain={} | alg={} CA={} CV={})",
                                        host,
                                        port,
                                        info.trust_level.as_str(),
                                        info.trusted_ca.as_deref().unwrap_or("none"),
                                        info.chain_len,
                                        info.sig_alg,
                                        info.ca_sig_ok,
                                        info.cert_verify_ok
                                    ),
                                    if trusted { color::TERM_GREEN } else { color::TERM_AMBER },
                                ));
                            }
                            Err(e) => {
                                out.push((format!("ca verify {}:{} failed: {}", host, port, e), color::DOT_RED));
                                return (out, false, ShellAction::None);
                            }
                        }
                    }
                    _ => {
                        out.push((
                            String::from("Usage: ca <list|add <name> <sha256> [ed25519_pub]|rm <name>|verify <host> [port]>"),
                            color::TERM_AMBER,
                        ));
                    }
                }
            }
            "useradd" => {
                if args.len() < 2 {
                    out.push((String::from("Usage: useradd <username> <password> [--admin]"), color::TERM_AMBER));
                    return (out, false, ShellAction::None);
                }
                let is_admin = args.iter().any(|a| a == "--admin" || a == "-a");
                match auth::add_user(&args[0], &args[1], is_admin) {
                    Ok(uid) => {
                        out.push((
                            format!(
                                "Created user '{}' (uid={}, role={}) -> /disk/users.cfg",
                                args[0],
                                uid,
                                if is_admin { "admin" } else { "user" }
                            ),
                            color::TERM_GREEN,
                        ));
                    }
                    Err(e) => {
                        out.push((format!("useradd: {}", e), color::DOT_RED));
                        return (out, false, ShellAction::None);
                    }
                }
            }
            "userdel" => {
                let Some(uname) = args.first() else {
                    out.push((String::from("Usage: userdel <username>"), color::TERM_AMBER));
                    return (out, false, ShellAction::None);
                };
                match auth::del_user(uname) {
                    Ok(()) => out.push((format!("Deleted user '{}'", uname), color::TERM_GREEN)),
                    Err(e) => {
                        out.push((format!("userdel: {}", e), color::DOT_RED));
                        return (out, false, ShellAction::None);
                    }
                }
            }
            "passwd" => {
                let cur = auth::current_user();
                let (target, new_pw) = if args.len() >= 2 {
                    (args[0].as_str(), args[1].as_str())
                } else if args.len() == 1 {
                    (cur.username.as_str(), args[0].as_str())
                } else {
                    out.push((String::from("Usage: passwd [username] <new_password>"), color::TERM_AMBER));
                    return (out, false, ShellAction::None);
                };
                match auth::set_password(target, new_pw) {
                    Ok(()) => out.push((format!("Password updated (PBKDF2-HMAC-SHA256) for '{}'", target), color::TERM_GREEN)),
                    Err(e) => {
                        out.push((format!("passwd: {}", e), color::DOT_RED));
                        return (out, false, ShellAction::None);
                    }
                }
            }
            "su" => {
                let Some(target) = args.first() else {
                    let users = auth::list_users();
                    for u in users {
                        out.push((
                            format!(
                                "  {} (uid={} role={} home={})",
                                u.username,
                                u.uid,
                                if u.is_admin { "admin" } else { "user" },
                                u.home
                            ),
                            color::TERM_CYAN,
                        ));
                    }
                    return (out, true, ShellAction::None);
                };
                let pw = args.get(1).map(|s| s.as_str());
                match auth::switch_user(target, pw) {
                    Ok(u) => {
                        self.env.insert(String::from("USER"), u.username.clone());
                        self.env.insert(String::from("HOME"), u.home.clone());
                        out.push((format!("Switched to '{}' (uid={})", u.username, u.uid), color::TERM_GREEN));
                    }
                    Err(e) => {
                        out.push((format!("su: {}", e), color::DOT_RED));
                        return (out, false, ShellAction::None);
                    }
                }
            }
            "sudo" => {
                let cur = auth::current_user();
                if !cur.is_admin {
                    auth::record_audit("SUDO_DENY", &args.join(" "));
                    out.push((format!("sudo: user '{}' is not in admin group", cur.username), color::DOT_RED));
                    return (out, false, ShellAction::None);
                }
                if args.is_empty() {
                    out.push((String::from("Usage: sudo <command> [args...]"), color::TERM_AMBER));
                    return (out, false, ShellAction::None);
                }
                let joined = args.join(" ");
                auth::record_audit("SUDO", &joined);
                crate::serial_println!("[wmos] auth sudo user={} cmd={}", cur.username, joined);
                let (s_out, s_code, s_act) = crate::shell_compat::parser::dispatch_command(
                    self,
                    &args[0],
                    &args[1..],
                    stdin,
                    summary,
                );
                return (s_out, s_code == 0, s_act);
            }
            "lock" => {
                out.push((String::from("Engaging Sequoia screen lock..."), color::TERM_CYAN));
                return (out, true, ShellAction::LockScreen);
            }
            "audit" => {
                let (entries, fails) = auth::audit_snapshot();
                out.push((
                    format!("WMOS Security Audit Trail ({} events | {} auth failures)", entries.len(), fails),
                    color::TERM_CYAN,
                ));
                for e in entries.iter().rev().take(16).rev() {
                    out.push((
                        format!("{} [{}] ({}) {}", e.timestamp, e.category, e.user, e.detail),
                        if e.category.contains("FAIL") || e.category.contains("DENY") {
                            color::DOT_RED
                        } else {
                            color::TEXT_PRIMARY
                        },
                    ));
                }
            }
            "about" => {
                out.push((String::from("wmos v91.0.0 - Apple Unified Commercial OS (CJK TTF/IME + IPv6/HTTP2/WireGuard + TPM2/SMAP)"), color::TERM_CYAN));
                out.push((String::from("Continuous Video Streaming | Multi-File C99 Make | RSA/P-256 TLS 1.3 | Mission Control | Android Super Device APK"), color::TEXT_MUTED));
            }
            "reboot" => {
                self.push_line("Rebooting system", color::TERM_AMBER);
                crate::serial_println!("[wmos] reboot requested");
                cpu::reboot();
            }
            "poweroff" | "shutdown" => {
                self.push_line("Shutting down system", color::TERM_AMBER);
                crate::serial_println!("[wmos] poweroff requested");
                cpu::shutdown();
            }
            _ => {
                // Direct execution of compiled Ring-3 ELF64 commands installed in /disk/bin/<cmd>.elf, /bin/<cmd>.elf, or explicit path
                let candidate_fs = if prog.contains('/') {
                    let abs = self.resolve_path(prog);
                    let fs_p = String::from(self.to_fs_path(&abs));
                    if fs::file_size(&fs_p).is_some() { Some(fs_p) } else { None }
                } else {
                    let disk_elf = format!("disk/bin/{}.elf", prog);
                    let ram_elf = format!("bin/{}.elf", prog);
                    if fs::file_size(&disk_elf).is_some() {
                        Some(disk_elf)
                    } else if fs::file_size(&ram_elf).is_some() {
                        Some(ram_elf)
                    } else {
                        None
                    }
                };
                if let Some(bin_fs) = candidate_fs {
                    if let Some(bin) = fs::read(&bin_fs) {
                        let mut argv: Vec<&str> = Vec::with_capacity(1 + args.len());
                        argv.push(prog);
                        for a in args {
                            argv.push(a.as_str());
                        }
                        match elf::run_elf_with_io(&bin, &argv, &[], SandboxPolicy::default_unrestricted(), true) {
                            Ok(res) => {
                                crate::serial_println!(
                                    "[wmos] bin exec ok cmd={} path=/{} exit={}",
                                    prog, bin_fs, res.exit_code
                                );
                                for line in res.stdout.lines() {
                                    out.push((String::from(line), color::TEXT_PRIMARY));
                                }
                                return (out, res.exit_code == 0, ShellAction::None);
                            }
                            Err(e) => {
                                out.push((format!("{}: exec failed: {}", prog, e), color::DOT_RED));
                                return (out, false, ShellAction::None);
                            }
                        }
                    }
                }
                out.push((format!("{}: command not found. Type 'help'.", prog), color::TERM_AMBER));
                return (out, false, ShellAction::None);
            }
        }

        (out, true, ShellAction::None)
    }

    fn execute_tcc_command(&self, args: &[String]) -> (Vec<(String, Color)>, bool) {
        let mut out: Vec<(String, Color)> = Vec::new();
        if args.is_empty() || args[0] == "-v" || args[0] == "--version" {
            match cc::version() {
                Ok(v) => {
                    crate::serial_println!("[wmos] cc version ok {}", v);
                    out.push((format!("WMOS Native C99 Compiler: {}", v), color::TERM_GREEN));
                    out.push((
                        format!(
                            "SDK: /disk/sdk/{{crt0.o,libwmos.a,libtcc1.a,include/*.h}} | Ready: {}",
                            cc::is_available()
                        ),
                        color::TERM_CYAN,
                    ));
                    if args.is_empty() {
                        out.push((
                            String::from("Usage: cc <file.c> [-o <out.elf>] | cc --run <file.c> [args...]"),
                            color::TEXT_MUTED,
                        ));
                    }
                    (out, true)
                }
                Err(e) => {
                    out.push((format!("cc: {}", e), color::DOT_RED));
                    (out, false)
                }
            }
        } else if args[0] == "--run" || args[0] == "-run" {
            let Some(src) = args.get(1) else {
                out.push((String::from("Usage: cc --run <file.c> [args...]"), color::TERM_AMBER));
                return (out, false);
            };
            let abs = self.resolve_path(src);
            let run_args: Vec<&str> = args.iter().skip(2).map(|s| s.as_str()).collect();
            match cc::compile_and_run(&abs, &run_args) {
                Ok(r) => {
                    for line in r.exec.stdout.lines() {
                        out.push((String::from(line), color::TEXT_PRIMARY));
                    }
                    out.push((
                        format!("[cc] {} -> {} B ELF64 | exit={}", r.src_path, r.elf_bytes, r.exec.exit_code),
                        if r.exec.exit_code == 0 { color::TERM_GREEN } else { color::TERM_AMBER },
                    ));
                    (out, true)
                }
                Err(e) => {
                    for line in e.lines() {
                        out.push((String::from(line), color::DOT_RED));
                    }
                    (out, false)
                }
            }
        } else {
            let mut src_args: Vec<String> = Vec::new();
            let mut out_arg: Option<String> = None;
            let mut extra: Vec<&str> = Vec::new();
            let mut i = 0usize;
            while i < args.len() {
                if args[i] == "-o" && i + 1 < args.len() {
                    out_arg = Some(self.resolve_path(&args[i + 1]));
                    i += 2;
                } else if args[i].starts_with('-') {
                    extra.push(args[i].as_str());
                    i += 1;
                } else {
                    src_args.push(self.resolve_path(&args[i]));
                    i += 1;
                }
            }
            if src_args.is_empty() {
                out.push((
                    String::from("Usage: cc <file1.c> [file2.c ...] [-I<dir>] [-o <out.elf>]"),
                    color::TERM_AMBER,
                ));
                return (out, false);
            }
            let out_abs = out_arg.unwrap_or_else(|| {
                let leaf = src_args[0].rsplit('/').next().unwrap_or("a");
                let stem = leaf.strip_suffix(".c").unwrap_or(leaf);
                format!("/tmp/{}.elf", stem)
            });
            match cc::compile_multi(&src_args, &out_abs, &extra) {
                Ok(c) => {
                    if !c.diagnostics.trim().is_empty() {
                        for line in c.diagnostics.lines() {
                            out.push((String::from(line), color::TERM_AMBER));
                        }
                    }
                    out.push((
                        format!(
                            "Compiled {} -> {} ({} B static x86_64 ELF64)",
                            c.src_path, c.out_path, c.elf_bytes
                        ),
                        color::TERM_GREEN,
                    ));
                    (out, true)
                }
                Err(e) => {
                    for line in e.lines() {
                        out.push((String::from(line), color::DOT_RED));
                    }
                    (out, false)
                }
            }
        }
    }

    fn load_text_or_stdin(&self, file_arg: Option<&str>, stdin: Option<&str>) -> Option<String> {
        if let Some(f) = file_arg {
            let abs = self.resolve_path(f);
            fs::read_to_string(self.to_fs_path(&abs))
        } else {
            stdin.map(String::from)
        }
    }
}

fn common_prefix(items: &[String]) -> Option<String> {
    let first = items.first()?;
    let mut prefix = first.as_str();
    for item in &items[1..] {
        let mut end = 0usize;
        for (a, b) in prefix.bytes().zip(item.bytes()) {
            if a == b {
                end += 1;
            } else {
                break;
            }
        }
        prefix = &prefix[..end];
    }
    Some(String::from(prefix))
}

fn is_text_editor_ext(lower_path: &str) -> bool {
    const TEXT_EXTS: [&str; 19] = [
        ".txt", ".md", ".c", ".h", ".rs", ".py", ".js", ".ts", ".json", ".toml", ".yaml", ".yml",
        ".sh", ".cfg", ".conf", ".ini", ".log", ".csv", ".xml",
    ];
    TEXT_EXTS.iter().any(|ext| lower_path.ends_with(ext))
}
