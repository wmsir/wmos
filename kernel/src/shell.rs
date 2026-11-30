use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use crate::arch::{cpu, pit, rtc};
use crate::boot_info::BootSummary;
use crate::crypto::sha256;
use crate::drivers::keyboard::{self, KeyEvent};
use crate::drivers::{ahci, e1000, mouse, pci};
use crate::fs;
use crate::gfx::color::{self, Color, Theme};
use crate::iot::{self, fleet};
use crate::license::{self, ApplianceMode, LicenseTier};
use crate::mem::{heap, pmm, vmm};
use crate::net::{self, httpd, tcp};
use crate::ota;
use crate::sandbox;
use crate::task::{self, TaskPriority, TaskState};
use crate::user::elf::{self, SandboxPolicy};

const MAX_LINES: usize = 64;
const MAX_HISTORY: usize = 64;
const MAX_INPUT_LEN: usize = 96;
const MIB: u64 = 1024 * 1024;
const PAGE_SIZE: u64 = 4096;

const COMMANDS: [&str; 43] = [
    "help", "info", "mem", "date", "uptime", "ls", "cat", "write", "append", "touch", "rm",
    "stat", "sha256", "open", "exec", "lspci", "ps", "wdt", "disks", "ifconfig", "ping", "udp",
    "dhcp", "ipset", "http", "mqtt", "modbus", "mcu", "iot", "ota", "fleet", "kiosk", "license",
    "appliance", "snap", "sandbox", "httpd", "theme", "echo", "clear", "about", "reboot",
    "poweroff",
];

const APP_NAMES: [&str; 6] = ["info", "term", "paint", "notepad", "files", "iot"];
const THEME_NAMES: [&str; 3] = ["dark", "ocean", "amber"];

#[derive(Clone, PartialEq, Eq)]
pub enum ShellAction {
    None,
    OpenApp(usize),
    OpenInNotepad(String),
    SetTheme(Theme),
    SetKiosk(bool),
}

struct TermLine {
    text: String,
    color: Color,
}

pub struct TerminalState {
    lines: Vec<TermLine>,
    history: Vec<String>,
    history_idx: Option<usize>,
    draft: String,
    input: String,
    cursor_pos: usize,
}

impl TerminalState {
    pub fn new(summary: &BootSummary, vmm_ok: bool) -> Self {
        let mut term = Self {
            lines: Vec::with_capacity(MAX_LINES),
            history: Vec::with_capacity(16),
            history_idx: None,
            draft: String::new(),
            input: String::new(),
            cursor_pos: 0,
        };

        term.push_line("[wmos] boot ok", color::TERM_GREEN);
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
        term.push_line("Type 'help' for commands.", color::TERM_AMBER);
        term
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
        self.lines
            .get(idx)
            .map(|l| (l.text.as_str(), l.color))
    }

    pub fn input_str(&self) -> &str {
        self.input.as_str()
    }

    pub fn cursor_pos(&self) -> usize {
        self.cursor_pos
    }

    pub fn handle_key(
        &mut self,
        ev: KeyEvent,
        summary: &BootSummary,
        _vmm_ok: bool,
    ) -> ShellAction {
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
                    self.cursor_pos -= 1;
                    self.input.remove(self.cursor_pos);
                    self.history_idx = None;
                }
                ShellAction::None
            }
            KeyEvent::Left => {
                if self.cursor_pos > 0 {
                    self.cursor_pos -= 1;
                }
                ShellAction::None
            }
            KeyEvent::Right => {
                if self.cursor_pos < self.input.len() {
                    self.cursor_pos += 1;
                }
                ShellAction::None
            }
            KeyEvent::Escape => {
                self.input.clear();
                self.cursor_pos = 0;
                self.history_idx = None;
                ShellAction::None
            }
            KeyEvent::Up => {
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
            KeyEvent::Down => {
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
            KeyEvent::Tab => {
                self.autocomplete();
                ShellAction::None
            }
            KeyEvent::Enter => {
                let raw = core::mem::take(&mut self.input);
                self.cursor_pos = 0;
                self.history_idx = None;
                self.draft.clear();

                self.push_line(&format!("wmos@kernel:~$ {}", raw), color::TEXT_PRIMARY);
                let cmd = raw.trim();
                if cmd.is_empty() {
                    return ShellAction::None;
                }

                if self.history.last().map(|s| s.as_str()) != Some(cmd) {
                    if self.history.len() >= MAX_HISTORY {
                        self.history.remove(0);
                    }
                    self.history.push(String::from(cmd));
                }

                crate::serial_println!("[wmos] cmd: {}", cmd);
                self.execute_command(cmd, summary)
            }
        }
    }

    fn autocomplete(&mut self) {
        let trimmed = self.input.trim_start();
        if let Some((first, rest)) = trimmed.split_once(' ') {
            if !rest.contains(' ') {
                let prefix = rest;
                let has_leading_slash = prefix.starts_with('/');
                let clean_prefix = prefix.trim_start_matches('/');
                let mut candidates: Vec<String> = Vec::new();
                if first == "open" {
                    for &app in &APP_NAMES {
                        if app.starts_with(prefix) {
                            candidates.push(String::from(app));
                        }
                    }
                } else if first == "theme" {
                    for &th in &THEME_NAMES {
                        if th.starts_with(prefix) {
                            candidates.push(String::from(th));
                        }
                    }
                } else {
                    for entry in fs::list() {
                        if entry.name.starts_with(clean_prefix) {
                            candidates.push(entry.name);
                        }
                    }
                    for entry in fs::list_disk() {
                        if entry.name.starts_with(clean_prefix) {
                            if has_leading_slash {
                                candidates.push(format!("/{}", entry.name));
                            } else {
                                candidates.push(entry.name);
                            }
                        }
                    }
                }
                if let Some(comp) = common_prefix(&candidates) {
                    if comp.len() > prefix.len() {
                        self.input = format!("{} {}", first, comp);
                        if candidates.len() == 1 {
                            self.input.push(' ');
                        }
                        self.cursor_pos = self.input.len();
                    }
                }
            }
        } else {
            let mut candidates: Vec<String> = Vec::new();
            for &cmd in &COMMANDS {
                if cmd.starts_with(trimmed) {
                    candidates.push(String::from(cmd));
                }
            }
            if let Some(comp) = common_prefix(&candidates) {
                if comp.len() >= trimmed.len() {
                    self.input = comp;
                    if candidates.len() == 1 {
                        self.input.push(' ');
                    }
                    self.cursor_pos = self.input.len();
                }
            }
        }
    }

    fn execute_command(&mut self, cmd: &str, summary: &BootSummary) -> ShellAction {
        if cmd == "help" {
            self.push_line(
                "Sys : help, info, mem, date, uptime, lspci, ps, wdt, disks, license, appliance",
                color::TERM_CYAN,
            );
            self.push_line(
                "Net : ifconfig, dhcp, ipset, ping, udp, http, mqtt, modbus, ota, fleet, httpd",
                color::TERM_CYAN,
            );
            self.push_line(
                "FS  : ls [/disk], cat/write/append/touch/rm/stat/sha256, snap, sandbox, mcu, iot",
                color::TERM_GREEN,
            );
            self.push_line(
                "Apps: open <info|term|paint|notepad|files|iot>, exec <p>, kiosk, theme, reboot",
                color::TEXT_MUTED,
            );
        } else if cmd == "info" {
            self.push_line(
                "OS: wmos v7.0.0 | Arch: x86_64 (Rust no_std)",
                color::TEXT_PRIMARY,
            );
            self.push_line(
                &format!(
                    "Limine rev {} | HHDM {:#x} | MemMap {} entries",
                    summary.limine_revision, summary.hhdm_offset, summary.memmap_entries
                ),
                color::TEXT_MUTED,
            );
            self.push_line(
                &format!(
                    "Display: {}x{} {}bpp (pitch {}) | Double-buffer: ON",
                    summary.fb.width, summary.fb.height, summary.fb.bpp, summary.fb.pitch
                ),
                color::TERM_CYAN,
            );
        } else if cmd == "mem" {
            let p = pmm::stats();
            let h = heap::stats();
            let live_vmm = vmm::self_test();
            let free_mib = (p.free_frames as u64 * PAGE_SIZE) / MIB;
            let total_mib = (p.total_frames as u64 * PAGE_SIZE) / MIB;

            self.push_line(
                &format!(
                    "PMM : free={} used={} total={} frames ({}/{} MiB)",
                    p.free_frames, p.used_frames, p.total_frames, free_mib, total_mib
                ),
                color::TERM_GREEN,
            );
            self.push_line(
                &format!(
                    "Heap: used={} KiB free={} KiB total={} KiB (allocs={})",
                    h.used_bytes / 1024,
                    h.free_bytes / 1024,
                    h.total_bytes / 1024,
                    h.alloc_count
                ),
                color::TERM_CYAN,
            );
            let (vmm_msg, vmm_col) = if live_vmm {
                ("VMM : self-test PASS", color::TERM_GREEN)
            } else {
                ("VMM : self-test FAIL", color::DOT_RED)
            };
            self.push_line(vmm_msg, vmm_col);
        } else if cmd == "date" {
            let dt = rtc::read();
            self.push_line(
                &format!(
                    "{:04}-{:02}-{:02} {:02}:{:02}:{:02} (UTC/Hardware)",
                    dt.year, dt.month, dt.day, dt.hour, dt.minute, dt.second
                ),
                color::TERM_CYAN,
            );
        } else if cmd == "uptime" {
            let ticks = pit::ticks();
            let secs = pit::uptime_secs();
            self.push_line(
                &format!(
                    "Uptime: {:02}:{:02}:{:02} ({} ticks @ {} Hz)",
                    secs / 3600,
                    (secs % 3600) / 60,
                    secs % 60,
                    ticks,
                    pit::HZ
                ),
                color::TERM_CYAN,
            );
            self.push_line(
                &format!(
                    "IRQs: keyboard={}, mouse={}",
                    keyboard::irq_count(),
                    mouse::irq_count()
                ),
                color::TEXT_PRIMARY,
            );
        } else if cmd == "lspci" {
            let devs = pci::devices();
            if devs.is_empty() {
                self.push_line("No PCI devices detected", color::TEXT_MUTED);
            } else {
                for d in &devs {
                    self.push_line(
                        &format!(
                            "{:02x}:{:02x}.{} {:04x}:{:04x} [{}] {}",
                            d.bus,
                            d.device,
                            d.function,
                            d.vendor_id,
                            d.device_id,
                            pci::vendor_name(d.vendor_id),
                            pci::class_name(d.class_code, d.subclass)
                        ),
                        color::TEXT_PRIMARY,
                    );
                }
                self.push_line(&format!("{} PCI device(s)", devs.len()), color::TERM_CYAN);
            }
        } else if cmd == "ps" {
            let tasks = task::list();
            self.push_line(
                "ID | PRI  | STATE   | SWITCHES | TICKS    | NAME",
                color::TERM_CYAN,
            );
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
                self.push_line(
                    &format!(
                        "{:<2} | {} | {} | {:<8} | {:<8} | {}",
                        t.id, pri, st, t.switches, t.ticks, t.name
                    ),
                    color::TEXT_PRIMARY,
                );
            }
            self.push_line(
                &format!("Total context switches: {}", task::total_switches()),
                color::TERM_GREEN,
            );
        } else if cmd == "wdt" {
            let w = task::wdt_stats();
            let st = if w.healthy { "HEALTHY" } else { "STALE" };
            let col = if w.healthy {
                color::TERM_GREEN
            } else {
                color::TERM_AMBER
            };
            self.push_line(
                &format!(
                    "Watchdog: {} | kicks={} | last_tick={}",
                    st, w.kicks, w.last_tick
                ),
                col,
            );
        } else if cmd == "disks" {
            match ahci::disk_info() {
                Some(d) => {
                    let kib = (d.sectors.saturating_mul(512)) / 1024;
                    self.push_line(
                        &format!(
                            "AHCI Port {}: {} ({} sectors, {} KiB)",
                            d.port,
                            d.model_str(),
                            d.sectors,
                            kib
                        ),
                        color::TERM_GREEN,
                    );
                }
                None => {
                    self.push_line("AHCI Disk: none detected", color::TEXT_MUTED);
                }
            }
            if fs::is_disk_mounted() {
                self.push_line(
                    &format!("FAT32 /disk/: mounted ({} files)", fs::list_disk().len()),
                    color::TERM_CYAN,
                );
            } else {
                self.push_line("FAT32 /disk/: not mounted", color::TERM_AMBER);
            }
        } else if cmd == "ls" || cmd == "ls /disk" || cmd == "ls disk" || cmd == "ls /disk/" {
            if cmd != "ls" {
                let disk_entries = fs::list_disk();
                if disk_entries.is_empty() {
                    self.push_line("/disk/ not mounted or empty", color::TEXT_MUTED);
                } else {
                    for entry in &disk_entries {
                        self.push_line(
                            &format!("  {:32} {} B", entry.name, entry.size),
                            color::TEXT_PRIMARY,
                        );
                    }
                    self.push_line(
                        &format!("{} file(s) on FAT32 /disk/", disk_entries.len()),
                        color::TERM_CYAN,
                    );
                }
            } else {
                let entries = fs::list();
                let st = fs::stats();
                for entry in entries {
                    self.push_line(
                        &format!("  {:18} {} B", entry.name, entry.size),
                        color::TEXT_PRIMARY,
                    );
                }
                if fs::is_disk_mounted() {
                    self.push_line(
                        &format!(
                            "RAMFS: {} files ({} B) | FAT32 /disk/: {} files ('ls /disk')",
                            st.file_count,
                            st.total_bytes,
                            fs::list_disk().len()
                        ),
                        color::TERM_CYAN,
                    );
                } else {
                    self.push_line(
                        &format!("{} files, {} bytes total", st.file_count, st.total_bytes),
                        color::TERM_CYAN,
                    );
                }
            }
        } else if let Some(arg) = cmd.strip_prefix("cat ") {
            let raw_name = arg.trim();
            let norm = raw_name.trim_start_matches('/');
            if let Some(content) = fs::read_to_string(raw_name) {
                crate::serial_println!("[wmos] fs cat {} ok", norm);
                if content.is_empty() {
                    self.push_line("(empty file)", color::TEXT_MUTED);
                } else {
                    for line in content.lines() {
                        self.push_line(line, color::TEXT_PRIMARY);
                    }
                }
            } else {
                self.push_line(&format!("File not found: {}", raw_name), color::DOT_RED);
            }
        } else if let Some(rest) = cmd.strip_prefix("write ") {
            if let Some((raw_name, text)) = rest.trim_start().split_once(' ') {
                let name = raw_name.trim();
                let mut payload = String::from(text);
                if !payload.ends_with('\n') {
                    payload.push('\n');
                }
                match fs::write(name, payload.as_bytes()) {
                    Ok(n) => self.push_line(&format!("Wrote {} B to {}", n, name), color::TERM_GREEN),
                    Err(e) => self.push_line(e, color::DOT_RED),
                }
            } else {
                self.push_line("Usage: write <file> <text>", color::TERM_AMBER);
            }
        } else if let Some(rest) = cmd.strip_prefix("append ") {
            if let Some((raw_name, text)) = rest.trim_start().split_once(' ') {
                let name = raw_name.trim();
                let mut payload = String::from(text);
                if !payload.ends_with('\n') {
                    payload.push('\n');
                }
                match fs::append(name, payload.as_bytes()) {
                    Ok(n) => {
                        self.push_line(&format!("Appended {} B to {}", n, name), color::TERM_GREEN)
                    }
                    Err(e) => self.push_line(e, color::DOT_RED),
                }
            } else {
                self.push_line("Usage: append <file> <text>", color::TERM_AMBER);
            }
        } else if let Some(arg) = cmd.strip_prefix("touch ") {
            let name = arg.trim();
            match fs::touch(name) {
                Ok(()) => self.push_line(&format!("Touched {}", name), color::TERM_GREEN),
                Err(e) => self.push_line(e, color::DOT_RED),
            }
        } else if let Some(arg) = cmd.strip_prefix("rm ") {
            let name = arg.trim();
            match fs::remove(name) {
                Ok(()) => self.push_line(&format!("Removed {}", name), color::TERM_GREEN),
                Err(e) => self.push_line(e, color::DOT_RED),
            }
        } else if let Some(arg) = cmd.strip_prefix("stat ") {
            let name = arg.trim();
            if let Some(data) = fs::read(name) {
                self.push_line(&format!("{}: {} bytes", name, data.len()), color::TERM_CYAN);
            } else {
                self.push_line(&format!("{}: not found", name), color::DOT_RED);
            }
        } else if let Some(arg) = cmd.strip_prefix("open ") {
            let target = arg.trim();
            if let Some(file_arg) = target.strip_prefix("notepad ") {
                let f = file_arg.trim();
                if !f.is_empty() {
                    self.push_line(&format!("Opening {} in Notepad", f), color::TERM_GREEN);
                    return ShellAction::OpenInNotepad(String::from(f));
                }
            }
            let idx = match target {
                "info" | "sys" => Some(0),
                "term" | "terminal" => Some(1),
                "paint" => Some(2),
                "notepad" | "note" => Some(3),
                "files" | "explorer" => Some(4),
                "iot" | "iothub" => Some(5),
                _ => None,
            };
            if let Some(app_idx) = idx {
                self.push_line(&format!("Opening {}", target), color::TERM_GREEN);
                return ShellAction::OpenApp(app_idx);
            } else {
                self.push_line(
                    "Unknown app. Use: open <info|term|paint|notepad|files|iot>",
                    color::TERM_AMBER,
                );
            }
        } else if cmd == "theme" {
            self.push_line("Usage: theme <dark|ocean|amber>", color::TERM_AMBER);
        } else if let Some(arg) = cmd.strip_prefix("theme ") {
            let t = arg.trim();
            let chosen = match t {
                "dark" => Some(Theme::Dark),
                "ocean" => Some(Theme::Ocean),
                "amber" => Some(Theme::Amber),
                _ => None,
            };
            if let Some(theme) = chosen {
                self.push_line(&format!("Theme set to {}", theme.name()), color::TERM_GREEN);
                return ShellAction::SetTheme(theme);
            } else {
                self.push_line("Unknown theme. Use: theme <dark|ocean|amber>", color::TERM_AMBER);
            }
        } else if cmd == "ifconfig" {
            if let Some(nic) = e1000::info() {
                let cfg = net::config();
                let (tx, rx) = e1000::stats();
                self.push_line(
                    &format!(
                        "e1000 {:04x}:{:04x} MAC {:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}",
                        nic.vendor_id,
                        nic.device_id,
                        nic.mac[0],
                        nic.mac[1],
                        nic.mac[2],
                        nic.mac[3],
                        nic.mac[4],
                        nic.mac[5]
                    ),
                    color::TERM_CYAN,
                );
                self.push_line(
                    &format!(
                        "IPv4: {}.{}.{}.{}/24  GW: {}.{}.{}.{}  ({})",
                        cfg.ip[0],
                        cfg.ip[1],
                        cfg.ip[2],
                        cfg.ip[3],
                        cfg.gateway[0],
                        cfg.gateway[1],
                        cfg.gateway[2],
                        cfg.gateway[3],
                        if net::is_up() { "UP" } else { "DOWN" }
                    ),
                    color::TERM_GREEN,
                );
                self.push_line(&format!("Stats: TX={} packets  RX={} packets", tx, rx), color::TEXT_PRIMARY);
            } else {
                self.push_line("No e1000 NIC detected", color::TERM_AMBER);
            }
        } else if cmd == "ping" || cmd.starts_with("ping ") {
            if !net::is_up() {
                self.push_line("Network interface is down", color::DOT_RED);
            } else {
                let target = if cmd == "ping" {
                    Some([10, 0, 2, 2])
                } else {
                    cmd.strip_prefix("ping ").and_then(|s| net::parse_ipv4(s.trim()))
                };
                match target {
                    Some(ip) => {
                        let mut logged = false;
                        for seq in 1u16..=3 {
                            match net::ping(ip, seq) {
                                Ok(rtt_ms) => {
                                    if !logged {
                                        logged = true;
                                        crate::serial_println!(
                                            "[wmos] ping {}.{}.{}.{} ok rtt={}ms",
                                            ip[0],
                                            ip[1],
                                            ip[2],
                                            ip[3],
                                            rtt_ms
                                        );
                                    }
                                    self.push_line(
                                        &format!(
                                            "Reply from {}.{}.{}.{}: seq={} time={}ms",
                                            ip[0], ip[1], ip[2], ip[3], seq, rtt_ms
                                        ),
                                        color::TERM_GREEN,
                                    );
                                }
                                Err(err) => {
                                    self.push_line(
                                        &format!("Probe seq={}: {}", seq, err),
                                        color::TERM_AMBER,
                                    );
                                }
                            }
                        }
                    }
                    None => {
                        self.push_line("Invalid IPv4 address. Usage: ping [ip]", color::DOT_RED);
                    }
                }
            }
        } else if cmd == "udp" {
            self.push_line("Usage: udp <ip> <port> <msg>", color::TERM_AMBER);
        } else if let Some(rest) = cmd.strip_prefix("udp ") {
            if !net::is_up() {
                self.push_line("Network interface is down", color::DOT_RED);
            } else {
                let trimmed = rest.trim_start();
                let mut parsed = None;
                if let Some((ip_s, after_ip)) = trimmed.split_once(' ') {
                    let after_ip = after_ip.trim_start();
                    if let Some((port_s, msg)) = after_ip.split_once(' ') {
                        if let (Some(ip), Ok(port)) =
                            (net::parse_ipv4(ip_s.trim()), port_s.trim().parse::<u16>())
                        {
                            parsed = Some((ip, port, msg.trim_start()));
                        }
                    }
                }
                match parsed {
                    Some((ip, port, msg)) => match net::send_udp(ip, 40000, port, msg.as_bytes()) {
                        Ok(()) => {
                            crate::serial_println!(
                                "[wmos] udp sent {}.{}.{}.{}:{}",
                                ip[0],
                                ip[1],
                                ip[2],
                                ip[3],
                                port
                            );
                            self.push_line(
                                &format!(
                                    "Sent {} B UDP -> {}.{}.{}.{}:{}",
                                    msg.len(),
                                    ip[0],
                                    ip[1],
                                    ip[2],
                                    ip[3],
                                    port
                                ),
                                color::TERM_GREEN,
                            );
                        }
                        Err(e) => self.push_line(e, color::DOT_RED),
                    },
                    None => {
                        self.push_line("Usage: udp <ip> <port> <msg>", color::TERM_AMBER);
                    }
                }
            }
        } else if cmd == "dhcp" {
            if !net::is_up() {
                self.push_line("Network interface is down", color::DOT_RED);
            } else {
                match net::dhcp_acquire() {
                    Ok(cfg) => {
                        crate::serial_println!(
                            "[wmos] dhcp ok ip={}.{}.{}.{} gw={}.{}.{}.{}",
                            cfg.ip[0],
                            cfg.ip[1],
                            cfg.ip[2],
                            cfg.ip[3],
                            cfg.gateway[0],
                            cfg.gateway[1],
                            cfg.gateway[2],
                            cfg.gateway[3]
                        );
                        self.push_line(
                            &format!(
                                "DHCP lease: {}.{}.{}.{} mask {}.{}.{}.{} gw {}.{}.{}.{}",
                                cfg.ip[0],
                                cfg.ip[1],
                                cfg.ip[2],
                                cfg.ip[3],
                                cfg.netmask[0],
                                cfg.netmask[1],
                                cfg.netmask[2],
                                cfg.netmask[3],
                                cfg.gateway[0],
                                cfg.gateway[1],
                                cfg.gateway[2],
                                cfg.gateway[3]
                            ),
                            color::TERM_GREEN,
                        );
                    }
                    Err(e) => self.push_line(e, color::DOT_RED),
                }
            }
        } else if cmd == "ipset" {
            self.push_line("Usage: ipset <ip> <gw>", color::TERM_AMBER);
        } else if let Some(rest) = cmd.strip_prefix("ipset ") {
            if let Some((ip_s, gw_s)) = rest.trim().split_once(' ') {
                if let (Some(ip), Some(gw)) =
                    (net::parse_ipv4(ip_s.trim()), net::parse_ipv4(gw_s.trim()))
                {
                    net::set_config(ip, [255, 255, 255, 0], gw);
                    self.push_line(
                        &format!(
                            "Configured IP {}.{}.{}.{}/24 gw {}.{}.{}.{}",
                            ip[0], ip[1], ip[2], ip[3], gw[0], gw[1], gw[2], gw[3]
                        ),
                        color::TERM_GREEN,
                    );
                } else {
                    self.push_line("Invalid IPv4. Usage: ipset <ip> <gw>", color::DOT_RED);
                }
            } else {
                self.push_line("Usage: ipset <ip> <gw>", color::TERM_AMBER);
            }
        } else if cmd == "http" {
            self.push_line("Usage: http <ip> <port> <path>", color::TERM_AMBER);
        } else if let Some(rest) = cmd.strip_prefix("http ") {
            if !net::is_up() {
                self.push_line("Network interface is down", color::DOT_RED);
            } else {
                let mut parts = rest.split_whitespace();
                let ip_opt = parts.next().and_then(net::parse_ipv4);
                let port_opt = parts.next().and_then(|s| s.parse::<u16>().ok());
                let path = parts.next().unwrap_or("/");
                if let (Some(ip), Some(port)) = (ip_opt, port_opt) {
                    match tcp::http_get(ip, port, path) {
                        Ok(resp) => {
                            crate::serial_println!(
                                "[wmos] http ok {}.{}.{}.{}:{}{}",
                                ip[0],
                                ip[1],
                                ip[2],
                                ip[3],
                                port,
                                path
                            );
                            for line in resp.lines().take(3) {
                                self.push_line(line, color::TERM_GREEN);
                            }
                        }
                        Err(e) => self.push_line(e, color::DOT_RED),
                    }
                } else {
                    self.push_line("Usage: http <ip> <port> <path>", color::TERM_AMBER);
                }
            }
        } else if cmd == "mqtt" {
            self.push_line("Usage: mqtt <ip> <port> <topic> <msg>", color::TERM_AMBER);
        } else if let Some(rest) = cmd.strip_prefix("mqtt ") {
            if !net::is_up() {
                self.push_line("Network interface is down", color::DOT_RED);
            } else {
                let trimmed = rest.trim_start();
                let mut parsed = None;
                if let Some((ip_s, a1)) = trimmed.split_once(' ') {
                    let a1 = a1.trim_start();
                    if let Some((port_s, a2)) = a1.split_once(' ') {
                        let a2 = a2.trim_start();
                        if let Some((topic, msg)) = a2.split_once(' ') {
                            if let (Some(ip), Ok(port)) =
                                (net::parse_ipv4(ip_s.trim()), port_s.trim().parse::<u16>())
                            {
                                parsed = Some((ip, port, topic.trim(), msg.trim_start()));
                            }
                        }
                    }
                }
                match parsed {
                    Some((ip, port, topic, msg)) => {
                        match tcp::mqtt_publish(ip, port, topic, msg) {
                            Ok(()) => {
                                crate::serial_println!("[wmos] mqtt ok {}={}", topic, msg);
                                self.push_line(
                                    &format!(
                                        "MQTT published {}={} -> {}.{}.{}.{}:{}",
                                        topic, msg, ip[0], ip[1], ip[2], ip[3], port
                                    ),
                                    color::TERM_GREEN,
                                );
                            }
                            Err(e) => self.push_line(e, color::DOT_RED),
                        }
                    }
                    None => {
                        self.push_line("Usage: mqtt <ip> <port> <topic> <msg>", color::TERM_AMBER);
                    }
                }
            }
        } else if cmd == "mcu" {
            self.push_line("Usage: mcu <cmd>", color::TERM_AMBER);
        } else if let Some(arg) = cmd.strip_prefix("mcu ") {
            let mcu_cmd = arg.trim();
            match iot::mcu_send(mcu_cmd) {
                Ok(reply) => self.push_line(&format!("MCU> {}", reply), color::TERM_GREEN),
                Err(e) => self.push_line(e, color::DOT_RED),
            }
        } else if cmd == "iot" || cmd == "iot list" {
            for dev in iot::list() {
                let st = if dev.on { "ON " } else { "OFF" };
                self.push_line(
                    &format!(
                        "{:4} | {:18} | {} | {}",
                        dev.id, dev.name, st, dev.last_reply
                    ),
                    color::TEXT_PRIMARY,
                );
            }
        } else if let Some(rest) = cmd.strip_prefix("iot ") {
            let sub = rest.trim();
            if let Some(id) = sub.strip_prefix("toggle ") {
                match iot::toggle(id.trim()) {
                    Ok(reply) => {
                        self.push_line(&format!("{} -> {}", id.trim(), reply), color::TERM_GREEN)
                    }
                    Err(e) => self.push_line(e, color::DOT_RED),
                }
            } else if let Some(set_args) = sub.strip_prefix("set ") {
                let mut parts = set_args.split_whitespace();
                let id_opt = parts.next();
                let ip_opt = parts.next().and_then(net::parse_ipv4);
                let port_opt = parts.next().and_then(|s| s.parse::<u16>().ok());
                if let (Some(id), Some(ip), Some(port)) = (id_opt, ip_opt, port_opt) {
                    match iot::set_endpoint(id, ip, port) {
                        Ok(()) => self.push_line(
                            &format!(
                                "Updated {} -> {}.{}.{}.{}:{}",
                                id, ip[0], ip[1], ip[2], ip[3], port
                            ),
                            color::TERM_GREEN,
                        ),
                        Err(e) => self.push_line(e, color::DOT_RED),
                    }
                } else {
                    self.push_line("Usage: iot set <id> <ip> <port>", color::TERM_AMBER);
                }
            } else {
                self.push_line("Usage: iot <list|toggle <id>|set <id> <ip> <port>>", color::TERM_AMBER);
            }
        } else if cmd == "sha256" {
            self.push_line("Usage: sha256 <file>", color::TERM_AMBER);
        } else if let Some(arg) = cmd.strip_prefix("sha256 ") {
            let path = arg.trim();
            match fs::read(path) {
                Some(bytes) => {
                    let digest = sha256::hex(&bytes);
                    self.push_line(&format!("{}  {}", digest, path), color::TERM_GREEN);
                }
                None => self.push_line(&format!("File not found: '{}'", path), color::DOT_RED),
            }
        } else if cmd == "modbus" {
            self.push_line(
                "Usage: modbus <read <ip> <port> <unit> <addr> <cnt>|write <ip> <port> <unit> <addr> <val>>",
                color::TERM_AMBER,
            );
        } else if let Some(rest) = cmd.strip_prefix("modbus ") {
            if !net::is_up() {
                self.push_line("Network interface is down", color::DOT_RED);
            } else {
                let mut parts = rest.split_whitespace();
                let sub = parts.next().unwrap_or("");
                let ip_opt = parts.next().and_then(net::parse_ipv4);
                let port_opt = parts.next().and_then(|s| s.parse::<u16>().ok());
                let unit_opt = parts.next().and_then(|s| s.parse::<u8>().ok());
                let addr_opt = parts.next().and_then(|s| s.parse::<u16>().ok());
                let val_opt = parts.next().and_then(|s| s.parse::<u16>().ok());
                if sub == "read" {
                    if let (Some(ip), Some(port), Some(unit), Some(addr), Some(cnt)) =
                        (ip_opt, port_opt, unit_opt, addr_opt, val_opt)
                    {
                        match tcp::modbus_read_holding(ip, port, unit, addr, cnt) {
                            Ok(regs) => {
                                crate::serial_println!("[wmos] modbus read ok");
                                let mut out = String::new();
                                for (idx, &val) in regs.iter().enumerate() {
                                    if idx > 0 {
                                        out.push(' ');
                                    }
                                    out.push_str(&format!("[{}]={}", addr as usize + idx, val));
                                }
                                self.push_line(&out, color::TERM_GREEN);
                            }
                            Err(e) => self.push_line(e, color::DOT_RED),
                        }
                    } else {
                        self.push_line(
                            "Usage: modbus read <ip> <port> <unit> <addr> <count>",
                            color::TERM_AMBER,
                        );
                    }
                } else if sub == "write" {
                    if let (Some(ip), Some(port), Some(unit), Some(addr), Some(val)) =
                        (ip_opt, port_opt, unit_opt, addr_opt, val_opt)
                    {
                        match tcp::modbus_write_single(ip, port, unit, addr, val) {
                            Ok(()) => {
                                crate::serial_println!(
                                    "[wmos] modbus write ok reg{}={}",
                                    addr,
                                    val
                                );
                                self.push_line(
                                    &format!("Modbus wrote reg {} = {}", addr, val),
                                    color::TERM_GREEN,
                                );
                            }
                            Err(e) => self.push_line(e, color::DOT_RED),
                        }
                    } else {
                        self.push_line(
                            "Usage: modbus write <ip> <port> <unit> <addr> <val>",
                            color::TERM_AMBER,
                        );
                    }
                } else {
                    self.push_line(
                        "Usage: modbus <read|write> <ip> <port> <unit> <addr> <cnt|val>",
                        color::TERM_AMBER,
                    );
                }
            }
        } else if cmd == "ota" {
            self.push_line("Usage: ota pull <ip> <port> <path> <dest>", color::TERM_AMBER);
        } else if let Some(rest) = cmd.strip_prefix("ota ") {
            if !net::is_up() {
                self.push_line("Network interface is down", color::DOT_RED);
            } else {
                let mut parts = rest.split_whitespace();
                let sub = parts.next().unwrap_or("");
                let ip_opt = parts.next().and_then(net::parse_ipv4);
                let port_opt = parts.next().and_then(|s| s.parse::<u16>().ok());
                let path_opt = parts.next();
                let dest_opt = parts.next();
                if sub == "pull" {
                    if let (Some(ip), Some(port), Some(path), Some(dest)) =
                        (ip_opt, port_opt, path_opt, dest_opt)
                    {
                        match ota::pull_verified(ip, port, path, dest) {
                            Ok(res) => {
                                self.push_line(
                                    &format!("OTA ok: {} ({} B)", res.dest_path, res.bytes),
                                    color::TERM_GREEN,
                                );
                                self.push_line(
                                    &format!("SHA256: {}", res.sha256),
                                    color::TERM_CYAN,
                                );
                            }
                            Err(e) => self.push_line(e, color::DOT_RED),
                        }
                    } else {
                        self.push_line(
                            "Usage: ota pull <ip> <port> <path> <dest>",
                            color::TERM_AMBER,
                        );
                    }
                } else {
                    self.push_line("Usage: ota pull <ip> <port> <path> <dest>", color::TERM_AMBER);
                }
            }
        } else if cmd == "fleet" {
            self.push_line("Usage: fleet sync <ip> <port> <path>", color::TERM_AMBER);
        } else if let Some(rest) = cmd.strip_prefix("fleet ") {
            if !net::is_up() {
                self.push_line("Network interface is down", color::DOT_RED);
            } else {
                let mut parts = rest.split_whitespace();
                let sub = parts.next().unwrap_or("");
                let ip_opt = parts.next().and_then(net::parse_ipv4);
                let port_opt = parts.next().and_then(|s| s.parse::<u16>().ok());
                let path_opt = parts.next();
                if sub == "sync" {
                    if let (Some(ip), Some(port), Some(path)) = (ip_opt, port_opt, path_opt) {
                        match fleet::sync(ip, port, path) {
                            Ok(snap) => {
                                let lines = snap.body.lines().count();
                                self.push_line(
                                    &format!("Fleet synced '{}': {} lines", snap.title, lines),
                                    color::TERM_GREEN,
                                );
                            }
                            Err(e) => self.push_line(e, color::DOT_RED),
                        }
                    } else {
                        self.push_line(
                            "Usage: fleet sync <ip> <port> <path>",
                            color::TERM_AMBER,
                        );
                    }
                } else {
                    self.push_line("Usage: fleet sync <ip> <port> <path>", color::TERM_AMBER);
                }
            }
        } else if cmd == "kiosk" {
            self.push_line("Usage: kiosk <start|stop|ro on|ro off>", color::TERM_AMBER);
        } else if let Some(rest) = cmd.strip_prefix("kiosk ") {
            let sub = rest.trim();
            if sub == "start" {
                self.push_line("Entering Kiosk Signage mode", color::TERM_GREEN);
                return ShellAction::SetKiosk(true);
            } else if sub == "stop" {
                self.push_line("Exiting Kiosk Signage mode", color::TERM_GREEN);
                return ShellAction::SetKiosk(false);
            } else if sub == "ro on" {
                fs::set_disk_readonly(true);
                crate::serial_println!("[wmos] kiosk ro=on");
                self.push_line("Disk write protection: ON (read-only)", color::TERM_AMBER);
            } else if sub == "ro off" {
                fs::set_disk_readonly(false);
                crate::serial_println!("[wmos] kiosk ro=off");
                self.push_line("Disk write protection: OFF (read-write)", color::TERM_GREEN);
            } else {
                self.push_line("Usage: kiosk <start|stop|ro on|ro off>", color::TERM_AMBER);
            }
        } else if cmd == "license" || cmd == "license status" {
            let inf = license::info();
            self.push_line(
                &format!(
                    "HWID: {} | Tier: {} | Mode: {}",
                    inf.hw_id,
                    inf.tier.as_str(),
                    inf.mode.as_str()
                ),
                color::TERM_CYAN,
            );
            let kstr = if inf.key.is_empty() {
                "(unlicensed)"
            } else {
                inf.key.as_str()
            };
            self.push_line(&format!("Key : {}", kstr), color::TEXT_PRIMARY);
        } else if let Some(rest) = cmd.strip_prefix("license ") {
            let sub = rest.trim();
            if let Some(tier_s) = sub.strip_prefix("keygen ") {
                let t = match tier_s.trim() {
                    "community" | "com" => Some(LicenseTier::Community),
                    "pro" => Some(LicenseTier::Pro),
                    "enterprise" | "ent" => Some(LicenseTier::Enterprise),
                    _ => None,
                };
                if let Some(tier) = t {
                    let key = license::generate_key(tier);
                    crate::serial_println!("[wmos] license keygen {}", key);
                    self.push_line(
                        &format!("Generated {} key: {}", tier.as_str(), key),
                        color::TERM_GREEN,
                    );
                } else {
                    self.push_line(
                        "Usage: license keygen <community|pro|enterprise>",
                        color::TERM_AMBER,
                    );
                }
            } else if let Some(key_s) = sub.strip_prefix("activate ") {
                match license::activate(key_s.trim()) {
                    Ok(tier) => self.push_line(
                        &format!("Activated {} license", tier.as_str()),
                        color::TERM_GREEN,
                    ),
                    Err(e) => self.push_line(e, color::DOT_RED),
                }
            } else {
                self.push_line(
                    "Usage: license <status|keygen <community|pro|enterprise>|activate <key>>",
                    color::TERM_AMBER,
                );
            }
        } else if cmd == "appliance" || cmd == "appliance status" {
            let inf = license::info();
            self.push_line(
                &format!(
                    "Appliance Mode: {} | Tier: {} | HWID: {}",
                    inf.mode.as_str(),
                    inf.tier.as_str(),
                    inf.hw_id
                ),
                color::TERM_CYAN,
            );
        } else if let Some(rest) = cmd.strip_prefix("appliance ") {
            let sub = rest.trim();
            if let Some(mode_s) = sub.strip_prefix("mode ") {
                let m = match mode_s.trim() {
                    "desktop" => Some(ApplianceMode::Desktop),
                    "nas" => Some(ApplianceMode::Nas),
                    "router" => Some(ApplianceMode::Router),
                    "thinclient" => Some(ApplianceMode::ThinClient),
                    "sandbox" => Some(ApplianceMode::Sandbox),
                    _ => None,
                };
                if let Some(mode) = m {
                    license::set_mode(mode);
                    self.push_line(
                        &format!("Appliance mode set to {}", mode.as_str()),
                        color::TERM_GREEN,
                    );
                } else {
                    self.push_line(
                        "Usage: appliance mode <desktop|nas|router|thinclient|sandbox>",
                        color::TERM_AMBER,
                    );
                }
            } else {
                self.push_line(
                    "Usage: appliance <status|mode <desktop|nas|router|thinclient|sandbox>>",
                    color::TERM_AMBER,
                );
            }
        } else if cmd == "snap" || cmd == "snap list" {
            let snaps = sandbox::snap_list();
            if snaps.is_empty() {
                self.push_line("(no snapshots)", color::TEXT_MUTED);
            } else {
                for m in &snaps {
                    self.push_line(
                        &format!(
                            "  {:12} | {} files | {} B | t={}s",
                            m.name, m.files, m.bytes, m.uptime_secs
                        ),
                        color::TEXT_PRIMARY,
                    );
                }
            }
        } else if let Some(rest) = cmd.strip_prefix("snap ") {
            let sub = rest.trim();
            if let Some(name) = sub.strip_prefix("create ") {
                match sandbox::snap_create(name.trim()) {
                    Ok(m) => self.push_line(
                        &format!(
                            "Snapshot '{}' created ({} files, {} B)",
                            m.name, m.files, m.bytes
                        ),
                        color::TERM_GREEN,
                    ),
                    Err(e) => self.push_line(e, color::DOT_RED),
                }
            } else if let Some(name) = sub.strip_prefix("restore ") {
                match sandbox::snap_restore(name.trim()) {
                    Ok(n) => self.push_line(
                        &format!("Restored '{}' ({} files)", name.trim(), n),
                        color::TERM_GREEN,
                    ),
                    Err(e) => self.push_line(e, color::DOT_RED),
                }
            } else if let Some(pair) = sub.strip_prefix("diff ") {
                if let Some((a, b)) = pair.trim().split_once(' ') {
                    match sandbox::snap_diff(a.trim(), b.trim()) {
                        Ok(diffs) => {
                            if diffs.is_empty() {
                                self.push_line("No differences", color::TEXT_MUTED);
                            } else {
                                for d in &diffs {
                                    self.push_line(d, color::TERM_CYAN);
                                }
                            }
                        }
                        Err(e) => self.push_line(e, color::DOT_RED),
                    }
                } else {
                    self.push_line("Usage: snap diff <a> <b>", color::TERM_AMBER);
                }
            } else if let Some(name) = sub.strip_prefix("rm ") {
                match sandbox::snap_remove(name.trim()) {
                    Ok(()) => self.push_line(
                        &format!("Removed snapshot '{}'", name.trim()),
                        color::TERM_GREEN,
                    ),
                    Err(e) => self.push_line(e, color::DOT_RED),
                }
            } else {
                self.push_line(
                    "Usage: snap <create <n>|list|restore <n>|diff <a> <b>|rm <n>>",
                    color::TERM_AMBER,
                );
            }
        } else if cmd == "sandbox" || cmd == "sandbox status" {
            let snaps = sandbox::snap_list();
            let aud = sandbox::audit_log();
            self.push_line(
                &format!(
                    "Sandbox: {} snapshot(s), {} audit event(s), HTTP :{}",
                    snaps.len(),
                    aud.len(),
                    httpd::HTTP_PORT
                ),
                color::TERM_CYAN,
            );
        } else if let Some(rest) = cmd.strip_prefix("sandbox ") {
            let sub = rest.trim();
            if sub == "audit" {
                let aud = sandbox::audit_log();
                if aud.is_empty() {
                    self.push_line("(audit log empty)", color::TEXT_MUTED);
                } else {
                    let skip = aud.len().saturating_sub(8);
                    for e in &aud[skip..] {
                        let tag = if e.allowed { "ALLOW" } else { "DENY " };
                        let col = if e.allowed {
                            color::TERM_GREEN
                        } else {
                            color::TERM_AMBER
                        };
                        self.push_line(
                            &format!("#{:<3} [{}] caps={:#x} {} ({})", e.seq, tag, e.caps, e.op, e.detail),
                            col,
                        );
                    }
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
                    match elf::run_elf_sandboxed(
                        &bytes,
                        SandboxPolicy {
                            max_syscalls: 1,
                            allow_write: true,
                        },
                    ) {
                        Ok(out) => out.exit_code == -2,
                        Err(_) => false,
                    }
                } else {
                    true
                };
                if snap_ok && cap_ok && quota_ok {
                    crate::serial_println!("[wmos] sandbox test ok");
                    self.push_line(
                        "Sandbox test PASS (snap rollback + cap deny + quota guard)",
                        color::TERM_GREEN,
                    );
                } else {
                    self.push_line("Sandbox test FAIL", color::DOT_RED);
                }
            } else if let Some(run_args) = sub.strip_prefix("run ") {
                let mut parts = run_args.split_whitespace();
                let path = parts.next().unwrap_or("");
                let max_syscalls = parts
                    .next()
                    .and_then(|s| s.parse::<u64>().ok())
                    .unwrap_or(64);
                match fs::read(path) {
                    None => {
                        self.push_line(&format!("File not found: '{}'", path), color::DOT_RED);
                    }
                    Some(bytes) => {
                        match elf::run_elf_sandboxed(
                            &bytes,
                            SandboxPolicy {
                                max_syscalls,
                                allow_write: true,
                            },
                        ) {
                            Ok(out) => {
                                for line in out.stdout.lines() {
                                    self.push_line(line, color::TERM_GREEN);
                                }
                                self.push_line(
                                    &format!("Sandboxed exit={} (max={})", out.exit_code, max_syscalls),
                                    color::TERM_CYAN,
                                );
                            }
                            Err(e) => self.push_line(e, color::DOT_RED),
                        }
                    }
                }
            } else {
                self.push_line(
                    "Usage: sandbox <status|audit|test|run <file> [max_syscalls]>",
                    color::TERM_AMBER,
                );
            }
        } else if cmd == "httpd" || cmd == "httpd status" {
            self.push_line(
                &format!(
                    "HTTP/1.1 :{} | requests={} | routes: /, /api/status, /api/files, /api/audit, /api/agent",
                    httpd::HTTP_PORT,
                    httpd::request_count()
                ),
                color::TERM_CYAN,
            );
        } else if cmd == "exec" {
            self.push_line("Usage: exec <path>", color::TERM_AMBER);
        } else if let Some(arg) = cmd.strip_prefix("exec ") {
            let path = arg.trim();
            match fs::read(path) {
                None => {
                    self.push_line(&format!("File not found: '{}'", path), color::DOT_RED);
                }
                Some(bytes) => match elf::run_elf(&bytes) {
                    Ok(out) => {
                        for line in out.stdout.lines() {
                            self.push_line(line, color::TERM_GREEN);
                        }
                        self.push_line(
                            &format!("Process exited with code {}", out.exit_code),
                            color::TERM_CYAN,
                        );
                    }
                    Err(msg) => {
                        self.push_line(msg, color::DOT_RED);
                    }
                },
            }
        } else if cmd == "echo" {
            self.push_line("", color::TEXT_PRIMARY);
        } else if let Some(rest) = cmd.strip_prefix("echo ") {
            self.push_line(rest, color::TEXT_PRIMARY);
        } else if cmd == "clear" {
            self.lines.clear();
        } else if cmd == "about" {
            self.push_line(
                "wmos v7.0.0 - Minimal x86_64 Rust no_std OS",
                color::TERM_CYAN,
            );
            self.push_line(
                "Appliance OS + SHA-256 License + AI Sandbox (:8080) + RTOS/IoT/Ring-3",
                color::TEXT_MUTED,
            );
        } else if cmd == "reboot" {
            self.push_line("Rebooting system", color::TERM_AMBER);
            crate::serial_println!("[wmos] reboot requested");
            cpu::reboot();
        } else if cmd == "poweroff" {
            self.push_line("Shutting down system", color::TERM_AMBER);
            crate::serial_println!("[wmos] poweroff requested");
            cpu::shutdown();
        } else {
            self.push_line(
                &format!("Unknown command: '{}'. Type 'help'.", cmd),
                color::TERM_AMBER,
            );
        }

        ShellAction::None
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
