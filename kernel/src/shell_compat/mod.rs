//! Full macOS & Linux POSIX/GNU/BSD Command Line Compatibility Suite (`shell_compat`).
//!
//! Pure `#![no_std]` (`alloc`), 100% Stable Rust, pure integer arithmetic.
//! Submodules are strictly disjoint so parser, text/stream/archive utilities, filesystem tools,
//! Linux system/network/package commands, and macOS Sequoia CLI commands stay modular and clean.

#![allow(dead_code)]

pub mod fs_utils;
pub mod linux_sys;
pub mod macos_cli;
pub mod parser;
pub mod text_utils;

use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use crate::boot_info::BootSummary;
use crate::fs;
use crate::gfx::color::{self, Color, Theme};
use crate::gfx::plugin::UiPluginId;
use crate::shell::ShellAction;

/// Styled output lines produced by any shell command.
pub type ShellOut = Vec<(String, Color)>;

/// Result of executing a command in `shell_compat`.
pub struct CompatResult {
    pub lines: ShellOut,
    pub exit_code: i32,
    pub action: ShellAction,
}

impl CompatResult {
    pub fn ok(lines: ShellOut) -> Self {
        Self {
            lines,
            exit_code: 0,
            action: ShellAction::None,
        }
    }

    pub fn ok_line(text: String, col: Color) -> Self {
        Self {
            lines: vec![(text, col)],
            exit_code: 0,
            action: ShellAction::None,
        }
    }

    pub fn empty_ok() -> Self {
        Self {
            lines: Vec::new(),
            exit_code: 0,
            action: ShellAction::None,
        }
    }

    pub fn err(msg: impl Into<String>) -> Self {
        Self {
            lines: vec![(msg.into(), color::DOT_RED)],
            exit_code: 1,
            action: ShellAction::None,
        }
    }

    pub fn err_code(msg: impl Into<String>, code: i32) -> Self {
        Self {
            lines: vec![(msg.into(), color::DOT_RED)],
            exit_code: code,
            action: ShellAction::None,
        }
    }

    pub fn with_action(lines: ShellOut, exit_code: i32, action: ShellAction) -> Self {
        Self {
            lines,
            exit_code,
            action,
        }
    }
}

/// Live mutable shell context borrowed from `TerminalState` during command dispatch.
pub struct ShellContext<'a> {
    pub cwd: &'a mut String,
    pub prev_cwd: &'a mut String,
    pub env: &'a mut BTreeMap<String, String>,
    pub aliases: &'a mut BTreeMap<String, String>,
    pub history: &'a [String],
    pub dir_stack: &'a mut Vec<String>,
    pub last_exit_code: i32,
    pub active_ui: UiPluginId,
    pub active_theme: Theme,
    pub summary: &'a BootSummary,
}

impl<'a> ShellContext<'a> {
    /// Returns `$HOME` (default `/home/wmos`).
    pub fn home_dir(&self) -> &str {
        self.env
            .get("HOME")
            .map(|s| s.as_str())
            .filter(|s| !s.is_empty())
            .unwrap_or("/home/wmos")
    }

    /// Resolves `~`, relative paths, `.`, and `..` into a clean leading-`/` path.
    pub fn resolve_path(&self, raw: &str) -> String {
        let trimmed = raw.trim();
        let home = self.home_dir();
        let combined = if trimmed.is_empty() || trimmed == "~" {
            String::from(home)
        } else if let Some(rest) = trimmed.strip_prefix("~/") {
            format!("{}/{}", home.trim_end_matches('/'), rest)
        } else if trimmed.starts_with('/') {
            String::from(trimmed)
        } else if self.cwd == "/" {
            format!("/{}", trimmed)
        } else {
            format!("{}/{}", self.cwd.trim_end_matches('/'), trimmed)
        };

        let mut parts: Vec<&str> = Vec::new();
        for seg in combined.split('/') {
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

    /// Strips leading `/` for WMOS internal `fs::*` calls.
    pub fn to_fs_path<'b>(&self, abs: &'b str) -> &'b str {
        abs.trim_start_matches('/')
    }

    /// Reads file bytes through symlink resolution, `/proc`/`/sys`/`/dev`, and `fs::read`.
    pub fn read_file_bytes(&self, raw: &str) -> Option<Vec<u8>> {
        let abs = self.resolve_path(raw);
        let resolved = fs_utils::resolve_symlink_path(&abs);
        if fs::procfs::is_virtual_path(&resolved) {
            if let Some(bytes) = fs::procfs::read_virtual(&resolved) {
                return Some(bytes);
            }
        }
        fs::read(self.to_fs_path(&resolved))
    }

    /// Reads UTF-8 (lossy) text from a path.
    pub fn read_file_string(&self, raw: &str) -> Option<String> {
        let bytes = self.read_file_bytes(raw)?;
        Some(String::from(String::from_utf8_lossy(&bytes)))
    }

    /// Writes bytes to a resolved path (following symlinks if target exists).
    pub fn write_file_bytes(&self, raw: &str, data: &[u8]) -> Result<usize, &'static str> {
        let abs = self.resolve_path(raw);
        let resolved = fs_utils::resolve_symlink_path(&abs);
        if resolved == "/dev/null" {
            return Ok(data.len());
        }
        fs::write(self.to_fs_path(&resolved), data)
    }

    /// Appends bytes to a resolved path.
    pub fn append_file_bytes(&self, raw: &str, data: &[u8]) -> Result<usize, &'static str> {
        let abs = self.resolve_path(raw);
        let resolved = fs_utils::resolve_symlink_path(&abs);
        if resolved == "/dev/null" {
            return Ok(data.len());
        }
        fs::append(self.to_fs_path(&resolved), data)
    }

    /// Loads UTF-8 text from an explicit file argument (or `"-"` / `None` -> piped stdin).
    pub fn load_text_or_stdin(
        &self,
        arg: Option<&str>,
        stdin: Option<&str>,
    ) -> Result<String, &'static str> {
        match arg {
            Some("-") | None => {
                if let Some(s) = stdin {
                    Ok(String::from(s))
                } else {
                    Err("missing file operand")
                }
            }
            Some(path) => self.read_file_string(path).ok_or("No such file or directory"),
        }
    }

    /// Loads raw bytes from an explicit file argument (or `"-"` / `None` -> piped stdin).
    pub fn load_bytes_or_stdin(
        &self,
        arg: Option<&str>,
        stdin: Option<&str>,
    ) -> Result<Vec<u8>, &'static str> {
        match arg {
            Some("-") | None => {
                if let Some(s) = stdin {
                    Ok(s.as_bytes().to_vec())
                } else {
                    Err("missing file operand")
                }
            }
            Some(path) => self.read_file_bytes(path).ok_or("No such file or directory"),
        }
    }

    /// Lists all visible absolute paths across RAMFS, FAT32 `/disk`, `/usb`, `/ext4`, and virtual trees.
    pub fn list_all_paths(&self) -> Vec<String> {
        let mut out = Vec::new();
        for d in fs::list_dirs() {
            let p = if d.starts_with('/') { d } else { format!("/{}", d) };
            if !out.contains(&p) {
                out.push(p);
            }
        }
        for e in fs::list() {
            let p = format!("/{}", e.name.trim_start_matches('/'));
            if !out.contains(&p) {
                out.push(p);
            }
        }
        if fs::is_disk_mounted() {
            if !out.iter().any(|x| x == "/disk") {
                out.push(String::from("/disk"));
            }
            for e in fs::list_disk() {
                let p = format!("/{}", e.name.trim_start_matches('/'));
                if !out.contains(&p) {
                    out.push(p);
                }
            }
        }
        if fs::is_usb_mounted() {
            if !out.iter().any(|x| x == "/usb") {
                out.push(String::from("/usb"));
            }
            for e in fs::list_usb() {
                let p = format!("/{}", e.name.trim_start_matches('/'));
                if !out.contains(&p) {
                    out.push(p);
                }
            }
        }
        if fs::is_ext4_mounted() {
            if !out.iter().any(|x| x == "/ext4") {
                out.push(String::from("/ext4"));
            }
            for e in fs::list_ext4() {
                let p = format!("/{}", e.name.trim_start_matches('/'));
                if !out.contains(&p) {
                    out.push(p);
                }
            }
        }
        for vdir in ["/proc", "/sys", "/dev"] {
            if !out.iter().any(|x| x == vdir) {
                out.push(String::from(vdir));
            }
            if let Some(entries) = fs::procfs::list_dir(vdir) {
                for ent in entries {
                    let clean = ent.trim_end_matches('/');
                    let p = format!("{}/{}", vdir, clean);
                    if !out.contains(&p) {
                        out.push(p);
                    }
                }
            }
        }
        out
    }
}

/// Pure-integer POSIX wildcard glob matcher supporting `*`, `?`, `[abc]`, `[a-z]`, `[!a-z]`.
pub fn glob_match(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    glob_match_slice(&p, &t, 0)
}

fn glob_match_slice(p: &[char], t: &[char], depth: usize) -> bool {
    if depth > 64 {
        return false;
    }
    let (mut pi, mut ti) = (0usize, 0usize);
    while pi < p.len() {
        match p[pi] {
            '*' => {
                while pi < p.len() && p[pi] == '*' {
                    pi += 1;
                }
                if pi == p.len() {
                    return true;
                }
                for skip in ti..=t.len() {
                    if glob_match_slice(&p[pi..], &t[skip..], depth + 1) {
                        return true;
                    }
                }
                return false;
            }
            '?' => {
                if ti >= t.len() {
                    return false;
                }
                pi += 1;
                ti += 1;
            }
            '[' => {
                if ti >= t.len() {
                    return false;
                }
                let mut end = pi + 1;
                if end < p.len() && (p[end] == '!' || p[end] == '^') {
                    end += 1;
                }
                if end < p.len() && p[end] == ']' {
                    end += 1;
                }
                while end < p.len() && p[end] != ']' {
                    end += 1;
                }
                if end >= p.len() {
                    if p[pi] != t[ti] {
                        return false;
                    }
                    pi += 1;
                    ti += 1;
                } else {
                    let neg = pi + 1 < end && (p[pi + 1] == '!' || p[pi + 1] == '^');
                    let mut idx = pi + if neg { 2 } else { 1 };
                    let ch = t[ti];
                    let mut matched = false;
                    while idx < end {
                        if idx + 2 < end && p[idx + 1] == '-' {
                            if ch >= p[idx] && ch <= p[idx + 2] {
                                matched = true;
                            }
                            idx += 3;
                        } else {
                            if ch == p[idx] {
                                matched = true;
                            }
                            idx += 1;
                        }
                    }
                    if neg {
                        matched = !matched;
                    }
                    if !matched {
                        return false;
                    }
                    pi = end + 1;
                    ti += 1;
                }
            }
            '\\' if pi + 1 < p.len() => {
                pi += 1;
                if ti >= t.len() || p[pi] != t[ti] {
                    return false;
                }
                pi += 1;
                ti += 1;
            }
            c => {
                if ti >= t.len() || c != t[ti] {
                    return false;
                }
                pi += 1;
                ti += 1;
            }
        }
    }
    ti == t.len()
}

/// Pure-integer human-readable size formatter (`128B`, `4.2K`, `16.5M`, `1.2G`).
pub fn format_human_size(bytes: u64) -> String {
    if bytes < 1024 {
        format!("{}B", bytes)
    } else if bytes < 1024 * 1024 {
        let whole = bytes / 1024;
        let tenth = ((bytes % 1024) * 10) / 1024;
        if whole >= 10 || tenth == 0 {
            format!("{}K", whole)
        } else {
            format!("{}.{}K", whole, tenth)
        }
    } else if bytes < 1024 * 1024 * 1024 {
        let m = 1024 * 1024;
        let whole = bytes / m;
        let tenth = ((bytes % m) * 10) / m;
        if whole >= 10 || tenth == 0 {
            format!("{}M", whole)
        } else {
            format!("{}.{}M", whole, tenth)
        }
    } else {
        let g = 1024 * 1024 * 1024;
        let whole = bytes / g;
        let tenth = ((bytes % g) * 10) / g;
        format!("{}.{}G", whole, tenth)
    }
}

/// Complete registry of Mac & Linux commands provided or enhanced by `shell_compat`.
pub const ALL_COMPAT_COMMANDS: &[&str] = &[
    // POSIX / Bash / Zsh builtins
    "test", "[", "[[", "source", ".", "sh", "bash", "zsh", "pushd", "popd", "dirs", "type",
    "whereis", "set", "printenv", "eval", "command", "builtin", "umask", "ulimit", "exit",
    "return",
    // Text / Stream / Math / Hash / JSON / Archive
    "sed", "awk", "cut", "tr", "sort", "uniq", "grep", "egrep", "fgrep", "diff", "cmp", "comm",
    "paste", "xargs", "tee", "printf", "echo", "cat", "head", "tail", "wc", "tac", "rev", "nl",
    "fold", "column", "yes", "seq", "shuf", "strings", "hexdump", "xxd", "od", "base64", "md5sum",
    "md5", "sha1sum", "sha256sum", "sha512sum", "shasum", "cksum", "expr", "bc", "factor", "jq",
    "tar", "gzip", "gunzip", "zcat", "zip", "unzip", "dd",
    // Filesystem / Path / VFS
    "ls", "ll", "la", "dir", "find", "du", "df", "stat", "file", "basename", "dirname", "realpath",
    "readlink", "ln", "mktemp", "tree", "cp", "mv", "rm", "mkdir", "rmdir", "touch", "chmod",
    "chown", "mount", "umount", "sync", "xattr", "chflags", "ditto",
    // Linux System / Proc / Net / Distro Pkg
    "uname", "nproc", "arch", "getconf", "dmesg", "lsb_release", "hostnamectl", "timedatectl",
    "date", "cal", "sleep", "time", "timeout", "watch", "free", "vmstat", "lsblk", "blkid",
    "fdisk", "lsmod", "id", "who", "w", "users", "groups", "logname", "ps", "pgrep", "pkill",
    "killall", "kill", "top", "htop", "sysctl", "systemctl", "service", "journalctl", "ip", "ss",
    "netstat", "route", "arp", "dig", "host", "traceroute", "tracepath", "wget", "nc", "netcat",
    "curl", "nmcli", "iwconfig", "apt", "apt-get", "dpkg", "pacman", "dnf", "yum", "apk",
    // macOS Sequoia / Darwin / BSD
    "sw_vers", "system_profiler", "launchctl", "defaults", "diskutil", "scutil", "networksetup",
    "dscacheutil", "pmset", "tmutil", "mdfind", "mdls", "say", "vm_stat", "lsof", "ioreg",
    "softwareupdate", "csrutil", "spctl", "plutil", "xcode-select", "caffeinate", "screencapture",
    "open", "brew", "osascript", "hdiutil", "pbcopy", "pbpaste",
];

pub fn is_compat_command(name: &str) -> bool {
    ALL_COMPAT_COMMANDS.iter().any(|&c| c == name)
}

/// Dispatches a parsed command `(prog, args)` through the 4 modular compatibility suites.
/// Returns `None` if `shell.rs` should handle it directly (e.g., WMOS-specific commands or ELF64 fallback).
pub fn dispatch(
    prog: &str,
    args: &[String],
    stdin: Option<&str>,
    ctx: &mut ShellContext<'_>,
) -> Option<CompatResult> {
    if let Some(res) = text_utils::dispatch(prog, args, stdin, ctx) {
        return Some(res);
    }
    if let Some(res) = fs_utils::dispatch(prog, args, stdin, ctx) {
        return Some(res);
    }
    if let Some(res) = linux_sys::dispatch(prog, args, stdin, ctx) {
        return Some(res);
    }
    if let Some(res) = macos_cli::dispatch(prog, args, stdin, ctx) {
        return Some(res);
    }
    None
}
