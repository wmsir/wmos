//! Unified ARM64 Multi-Form-Factor Apple Liquid Glass Desktop / iPadOS Tablet / iOS Phone UI Engine.
//!
//! Pure `#![no_std]`, zero-alloc, pure-integer renderer targeting arbitrary `B8G8R8X8` (`0x00RRGGBB`)
//! linear framebuffers (`fb: &mut [u32]`, `w`, `h`). Adapts dynamically to three form factors:
//! - `Desktop`: Frosted macOS menu bar + multi-pane Liquid Glass workspace (clipped titlebar/sidebar) + squircle Dock
//! - `Tablet`: iPadOS Split View (borderless concentric Terminal + System Monitor / Files) + multitasking pills + Dock
//! - `Phone`: Titanium bezel with side buttons & display lip + borderless Dynamic Island + Live Activity cards + SpringBoard grid + Dock

use core::cell::UnsafeCell;
use core::fmt::{self, Write};
use core::sync::atomic::{AtomicBool, Ordering};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ArmFormFactor {
    Desktop,
    Tablet,
    Phone,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ArmActiveApp {
    Overview,
    Terminal,
    Files,
    SystemMonitor,
    TextEditor,
}

#[derive(Clone, Copy)]
pub struct ArmShellView<'a> {
    pub version: &'a str,
    pub form_factor: ArmFormFactor,
    pub active_app: ArmActiveApp,
    pub el: u64,
    pub midr: u64,
    pub timer_mhz: u64,
    pub uptime_ms: u64,
    pub irq_ticks: u64,
    pub heap_used_kib: usize,
    pub heap_total_kib: usize,
    pub vfs_files: usize,
    pub virtio_blk_sectors: u64,
    pub virtio_net_mac: Option<[u8; 6]>,
    pub terminal_lines: &'a [&'a str],
}

struct FixedBuf<const N: usize> {
    buf: [u8; N],
    len: usize,
}

impl<const N: usize> FixedBuf<N> {
    const fn new() -> Self {
        Self {
            buf: [0u8; N],
            len: 0,
        }
    }

    fn as_str(&self) -> &str {
        core::str::from_utf8(&self.buf[..self.len]).unwrap_or("")
    }
}

impl<const N: usize> Write for FixedBuf<N> {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        for b in s.bytes() {
            if self.len < N {
                self.buf[self.len] = b;
                self.len += 1;
            }
        }
        Ok(())
    }
}

#[repr(transparent)]
struct SelftestBufCell<T>(UnsafeCell<T>);

unsafe impl<T> Sync for SelftestBufCell<T> {}

impl<T> SelftestBufCell<T> {
    const fn new(v: T) -> Self {
        Self(UnsafeCell::new(v))
    }

    #[inline]
    fn as_ptr(&self) -> *mut T {
        self.0.get()
    }
}

const SELFTEST_PIXELS: usize = 320 * 240;
static SELFTEST_FB: SelftestBufCell<[u32; SELFTEST_PIXELS]> =
    SelftestBufCell::new([0u32; SELFTEST_PIXELS]);

const EDITOR_PATH_CAP: usize = 64;
const EDITOR_BUF_CAP: usize = 4096;

const DEFAULT_EDITOR_PATH: &str = "README.md";
const DEFAULT_EDITOR_TEXT: &str = "# WMOS ARM64 Text Editor Pro\n// Apple Liquid Glass no_std VFS Editor\n\narch=aarch64-el1\nkernel=wmos-arm64\nvfs=/etc/os-release\n#status: ready\nType `edit <path>` or `edit write <path> <text>`\n";

struct ArmEditorState {
    path: [u8; EDITOR_PATH_CAP],
    path_len: usize,
    buf: [u8; EDITOR_BUF_CAP],
    len: usize,
    cursor_line: usize,
    dirty: bool,
    initialized: bool,
}

impl ArmEditorState {
    const fn new() -> Self {
        Self {
            path: [0u8; EDITOR_PATH_CAP],
            path_len: 0,
            buf: [0u8; EDITOR_BUF_CAP],
            len: 0,
            cursor_line: 1,
            dirty: false,
            initialized: false,
        }
    }

    fn set_path(&mut self, raw_path: &str) {
        let src = if raw_path.is_empty() {
            "untitled.txt"
        } else {
            raw_path
        };
        let mut n = src.len().min(EDITOR_PATH_CAP);
        while n > 0 && !src.is_char_boundary(n) {
            n -= 1;
        }
        self.path[..n].copy_from_slice(&src.as_bytes()[..n]);
        self.path_len = n;
    }

    fn load_bytes(&mut self, path: &str, data: &[u8]) {
        self.set_path(path);
        let max_n = data.len().min(EDITOR_BUF_CAP);
        if let Ok(valid) = core::str::from_utf8(&data[..max_n]) {
            let n = valid.len();
            self.buf[..n].copy_from_slice(valid.as_bytes());
            self.len = n;
        } else {
            // Check if prefix is valid UTF-8 truncated mid-sequence, else sanitize binary bytes.
            let mut cut = max_n;
            let mut prefix_ok = false;
            let floor = max_n.saturating_sub(4);
            while cut > floor {
                if core::str::from_utf8(&data[..cut]).is_ok() {
                    prefix_ok = true;
                    break;
                }
                cut -= 1;
            }
            if prefix_ok {
                self.buf[..cut].copy_from_slice(&data[..cut]);
                self.len = cut;
            } else {
                let mut out = 0usize;
                for &b in &data[..max_n] {
                    self.buf[out] = match b {
                        b'\n' | b'\r' | b'\t' | 0x20..=0x7E => b,
                        _ => b'?',
                    };
                    out += 1;
                }
                self.len = out;
            }
        }
        self.cursor_line = 1;
        self.dirty = false;
        self.initialized = true;
    }

    fn ensure_initialized(&mut self) {
        if !self.initialized {
            self.load_bytes(DEFAULT_EDITOR_PATH, DEFAULT_EDITOR_TEXT.as_bytes());
        }
    }

    fn path_str(&self) -> &str {
        let n = self.path_len.min(EDITOR_PATH_CAP);
        core::str::from_utf8(&self.path[..n]).unwrap_or(DEFAULT_EDITOR_PATH)
    }

    fn text_str(&self) -> &str {
        let n = self.len.min(EDITOR_BUF_CAP);
        core::str::from_utf8(&self.buf[..n]).unwrap_or("")
    }

    fn line_count(&self) -> usize {
        self.text_str().lines().count().max(1)
    }
}

static EDITOR_LOCK: AtomicBool = AtomicBool::new(false);
static EDITOR_STATE: SelftestBufCell<ArmEditorState> =
    SelftestBufCell::new(ArmEditorState::new());
static EDITOR_SELFTEST_VFS_OK: AtomicBool = AtomicBool::new(false);
static EDITOR_SELFTEST_RENDER_OK: AtomicBool = AtomicBool::new(false);

struct EditorGuard;

impl EditorGuard {
    fn acquire() -> Self {
        while EDITOR_LOCK
            .compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            core::hint::spin_loop();
        }
        Self
    }
}

impl Drop for EditorGuard {
    fn drop(&mut self) {
        EDITOR_LOCK.store(false, Ordering::Release);
    }
}

/// Loads raw file bytes into the static zero-alloc ARM64 text editor buffer.
pub fn editor_open_bytes(path: &str, data: &[u8]) {
    let _guard = EditorGuard::acquire();
    let st = unsafe { &mut *EDITOR_STATE.as_ptr() };
    st.load_bytes(path, data);
}

/// Loads UTF-8 text into the static zero-alloc ARM64 text editor buffer.
pub fn editor_set_text(path: &str, text: &str) {
    editor_open_bytes(path, text.as_bytes());
}

/// Appends one line to the static zero-alloc ARM64 text editor buffer, marking it dirty.
pub fn editor_append_line(line: &str) -> bool {
    let _guard = EditorGuard::acquire();
    let st = unsafe { &mut *EDITOR_STATE.as_ptr() };
    st.ensure_initialized();
    let needs_prefix_nl = st.len > 0 && st.buf[st.len - 1] != b'\n';
    let needs_suffix_nl = !line.ends_with('\n');
    let add_len = (if needs_prefix_nl { 1usize } else { 0usize })
        .saturating_add(line.len())
        .saturating_add(if needs_suffix_nl { 1usize } else { 0usize });
    if st.len.saturating_add(add_len) > EDITOR_BUF_CAP {
        return false;
    }
    if needs_prefix_nl {
        st.buf[st.len] = b'\n';
        st.len += 1;
    }
    let bytes = line.as_bytes();
    st.buf[st.len..st.len + bytes.len()].copy_from_slice(bytes);
    st.len += bytes.len();
    if needs_suffix_nl {
        st.buf[st.len] = b'\n';
        st.len += 1;
    }
    st.cursor_line = st.line_count();
    st.dirty = true;
    true
}

/// Returns a zero-alloc static snapshot `(path, text, dirty)` of the active ARM64 editor buffer.
pub fn editor_snapshot() -> (&'static str, &'static str, bool) {
    let (path_ptr, path_len, buf_ptr, buf_len, dirty) = {
        let _guard = EditorGuard::acquire();
        let st = unsafe { &mut *EDITOR_STATE.as_ptr() };
        st.ensure_initialized();
        (
            st.path.as_ptr(),
            st.path_len.min(EDITOR_PATH_CAP),
            st.buf.as_ptr(),
            st.len.min(EDITOR_BUF_CAP),
            st.dirty,
        )
    };
    let path = unsafe { core::slice::from_raw_parts(path_ptr, path_len) };
    let text = unsafe { core::slice::from_raw_parts(buf_ptr, buf_len) };
    (
        core::str::from_utf8(path).unwrap_or(DEFAULT_EDITOR_PATH),
        core::str::from_utf8(text).unwrap_or(""),
        dirty,
    )
}

/// Clears the modified indicator after the buffer is persisted to VFS.
pub fn editor_mark_saved() {
    let _guard = EditorGuard::acquire();
    let st = unsafe { &mut *EDITOR_STATE.as_ptr() };
    st.ensure_initialized();
    st.dirty = false;
}

/// Returns the `(vfs_edit_ok, render_ok)` result recorded by the latest `apps_ui_selftest()` run.
pub fn editor_v70_selftest_status() -> (bool, bool) {
    (
        EDITOR_SELFTEST_VFS_OK.load(Ordering::Relaxed),
        EDITOR_SELFTEST_RENDER_OK.load(Ordering::Relaxed),
    )
}

/// 8x8 bitmap font covering all 95 printable ASCII characters (`0x20..=0x7E`).
const FONT_8X8: [[u8; 8]; 95] = [
    [0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00], // ' '
    [0x18, 0x18, 0x18, 0x18, 0x18, 0x00, 0x18, 0x00], // '!'
    [0x6C, 0x6C, 0x48, 0x00, 0x00, 0x00, 0x00, 0x00], // '"'
    [0x36, 0x36, 0x7F, 0x36, 0x7F, 0x36, 0x36, 0x00], // '#'
    [0x18, 0x3E, 0x60, 0x3C, 0x06, 0x7C, 0x18, 0x00], // '$'
    [0x62, 0x64, 0x08, 0x10, 0x26, 0x46, 0x00, 0x00], // '%'
    [0x38, 0x44, 0x38, 0x54, 0x4A, 0x44, 0x3A, 0x00], // '&'
    [0x18, 0x18, 0x10, 0x00, 0x00, 0x00, 0x00, 0x00], // '\''
    [0x0C, 0x18, 0x30, 0x30, 0x30, 0x18, 0x0C, 0x00], // '('
    [0x30, 0x18, 0x0C, 0x0C, 0x0C, 0x18, 0x30, 0x00], // ')'
    [0x00, 0x66, 0x3C, 0xFF, 0x3C, 0x66, 0x00, 0x00], // '*'
    [0x00, 0x18, 0x18, 0x7E, 0x18, 0x18, 0x00, 0x00], // '+'
    [0x00, 0x00, 0x00, 0x00, 0x00, 0x18, 0x18, 0x30], // ','
    [0x00, 0x00, 0x00, 0x7E, 0x00, 0x00, 0x00, 0x00], // '-'
    [0x00, 0x00, 0x00, 0x00, 0x00, 0x18, 0x18, 0x00], // '.'
    [0x06, 0x0C, 0x18, 0x30, 0x60, 0xC0, 0x80, 0x00], // '/'
    [0x3C, 0x66, 0x6E, 0x76, 0x66, 0x66, 0x3C, 0x00], // '0'
    [0x18, 0x38, 0x18, 0x18, 0x18, 0x18, 0x7E, 0x00], // '1'
    [0x3C, 0x66, 0x06, 0x1C, 0x30, 0x60, 0x7E, 0x00], // '2'
    [0x3C, 0x66, 0x06, 0x1C, 0x06, 0x66, 0x3C, 0x00], // '3'
    [0x0C, 0x1C, 0x3C, 0x6C, 0x7E, 0x0C, 0x0C, 0x00], // '4'
    [0x7E, 0x60, 0x7C, 0x06, 0x06, 0x66, 0x3C, 0x00], // '5'
    [0x3C, 0x60, 0x7C, 0x66, 0x66, 0x66, 0x3C, 0x00], // '6'
    [0x7E, 0x06, 0x0C, 0x18, 0x30, 0x30, 0x30, 0x00], // '7'
    [0x3C, 0x66, 0x66, 0x3C, 0x66, 0x66, 0x3C, 0x00], // '8'
    [0x3C, 0x66, 0x66, 0x3E, 0x06, 0x0C, 0x38, 0x00], // '9'
    [0x00, 0x18, 0x18, 0x00, 0x18, 0x18, 0x00, 0x00], // ':'
    [0x00, 0x18, 0x18, 0x00, 0x18, 0x18, 0x30, 0x00], // ';'
    [0x0C, 0x18, 0x30, 0x60, 0x30, 0x18, 0x0C, 0x00], // '<'
    [0x00, 0x00, 0x7E, 0x00, 0x7E, 0x00, 0x00, 0x00], // '='
    [0x30, 0x18, 0x0C, 0x06, 0x0C, 0x18, 0x30, 0x00], // '>'
    [0x3C, 0x66, 0x06, 0x0C, 0x18, 0x00, 0x18, 0x00], // '?'
    [0x3C, 0x66, 0x6E, 0x6E, 0x6C, 0x60, 0x3E, 0x00], // '@'
    [0x18, 0x3C, 0x66, 0x66, 0x7E, 0x66, 0x66, 0x00], // 'A'
    [0x7C, 0x66, 0x66, 0x7C, 0x66, 0x66, 0x7C, 0x00], // 'B'
    [0x3C, 0x66, 0x60, 0x60, 0x60, 0x66, 0x3C, 0x00], // 'C'
    [0x78, 0x6C, 0x66, 0x66, 0x66, 0x6C, 0x78, 0x00], // 'D'
    [0x7E, 0x60, 0x60, 0x78, 0x60, 0x60, 0x7E, 0x00], // 'E'
    [0x7E, 0x60, 0x60, 0x78, 0x60, 0x60, 0x60, 0x00], // 'F'
    [0x3C, 0x66, 0x60, 0x6E, 0x66, 0x66, 0x3E, 0x00], // 'G'
    [0x66, 0x66, 0x66, 0x7E, 0x66, 0x66, 0x66, 0x00], // 'H'
    [0x3C, 0x18, 0x18, 0x18, 0x18, 0x18, 0x3C, 0x00], // 'I'
    [0x1E, 0x0C, 0x0C, 0x0C, 0x6C, 0x6C, 0x38, 0x00], // 'J'
    [0x66, 0x6C, 0x78, 0x70, 0x78, 0x6C, 0x66, 0x00], // 'K'
    [0x60, 0x60, 0x60, 0x60, 0x60, 0x60, 0x7E, 0x00], // 'L'
    [0xC6, 0xEE, 0xFE, 0xD6, 0xC6, 0xC6, 0xC6, 0x00], // 'M'
    [0x66, 0x76, 0x7E, 0x7E, 0x6E, 0x66, 0x66, 0x00], // 'N'
    [0x3C, 0x66, 0x66, 0x66, 0x66, 0x66, 0x3C, 0x00], // 'O'
    [0x7C, 0x66, 0x66, 0x7C, 0x60, 0x60, 0x60, 0x00], // 'P'
    [0x3C, 0x66, 0x66, 0x66, 0x6A, 0x6C, 0x36, 0x00], // 'Q'
    [0x7C, 0x66, 0x66, 0x7C, 0x6C, 0x66, 0x66, 0x00], // 'R'
    [0x3C, 0x66, 0x60, 0x3C, 0x06, 0x66, 0x3C, 0x00], // 'S'
    [0x7E, 0x18, 0x18, 0x18, 0x18, 0x18, 0x18, 0x00], // 'T'
    [0x66, 0x66, 0x66, 0x66, 0x66, 0x66, 0x3C, 0x00], // 'U'
    [0xC3, 0xC3, 0x66, 0x66, 0x3C, 0x3C, 0x18, 0x00], // 'V'
    [0xC6, 0xC6, 0xC6, 0xD6, 0xFE, 0xEE, 0xC6, 0x00], // 'W'
    [0x66, 0x66, 0x3C, 0x18, 0x3C, 0x66, 0x66, 0x00], // 'X'
    [0x66, 0x66, 0x66, 0x3C, 0x18, 0x18, 0x18, 0x00], // 'Y'
    [0x7E, 0x06, 0x0C, 0x18, 0x30, 0x60, 0x7E, 0x00], // 'Z'
    [0x3C, 0x30, 0x30, 0x30, 0x30, 0x30, 0x3C, 0x00], // '['
    [0xC0, 0x60, 0x30, 0x18, 0x0C, 0x06, 0x02, 0x00], // '\\'
    [0x3C, 0x0C, 0x0C, 0x0C, 0x0C, 0x0C, 0x3C, 0x00], // ']'
    [0x18, 0x3C, 0x66, 0x00, 0x00, 0x00, 0x00, 0x00], // '^'
    [0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0xFF], // '_'
    [0x30, 0x18, 0x0C, 0x00, 0x00, 0x00, 0x00, 0x00], // '`'
    [0x00, 0x00, 0x3C, 0x06, 0x3E, 0x66, 0x3E, 0x00], // 'a'
    [0x60, 0x60, 0x7C, 0x66, 0x66, 0x66, 0x7C, 0x00], // 'b'
    [0x00, 0x00, 0x3C, 0x60, 0x60, 0x60, 0x3C, 0x00], // 'c'
    [0x06, 0x06, 0x3E, 0x66, 0x66, 0x66, 0x3E, 0x00], // 'd'
    [0x00, 0x00, 0x3C, 0x66, 0x7E, 0x60, 0x3C, 0x00], // 'e'
    [0x1C, 0x30, 0x7C, 0x30, 0x30, 0x30, 0x30, 0x00], // 'f'
    [0x00, 0x00, 0x3E, 0x66, 0x66, 0x3E, 0x06, 0x3C], // 'g'
    [0x60, 0x60, 0x7C, 0x66, 0x66, 0x66, 0x66, 0x00], // 'h'
    [0x18, 0x00, 0x38, 0x18, 0x18, 0x18, 0x3C, 0x00], // 'i'
    [0x0C, 0x00, 0x1C, 0x0C, 0x0C, 0x6C, 0x6C, 0x38], // 'j'
    [0x60, 0x60, 0x66, 0x6C, 0x78, 0x6C, 0x66, 0x00], // 'k'
    [0x38, 0x18, 0x18, 0x18, 0x18, 0x18, 0x3C, 0x00], // 'l'
    [0x00, 0x00, 0xEC, 0xFE, 0xD6, 0xC6, 0xC6, 0x00], // 'm'
    [0x00, 0x00, 0x7C, 0x66, 0x66, 0x66, 0x66, 0x00], // 'n'
    [0x00, 0x00, 0x3C, 0x66, 0x66, 0x66, 0x3C, 0x00], // 'o'
    [0x00, 0x00, 0x7C, 0x66, 0x66, 0x7C, 0x60, 0x60], // 'p'
    [0x00, 0x00, 0x3E, 0x66, 0x66, 0x3E, 0x06, 0x06], // 'q'
    [0x00, 0x00, 0x5C, 0x66, 0x60, 0x60, 0x60, 0x00], // 'r'
    [0x00, 0x00, 0x3E, 0x60, 0x3C, 0x06, 0x7C, 0x00], // 's'
    [0x30, 0x30, 0x7C, 0x30, 0x30, 0x34, 0x18, 0x00], // 't'
    [0x00, 0x00, 0x66, 0x66, 0x66, 0x66, 0x3E, 0x00], // 'u'
    [0x00, 0x00, 0xC3, 0x66, 0x66, 0x3C, 0x18, 0x00], // 'v'
    [0x00, 0x00, 0xC6, 0xC6, 0xD6, 0xFE, 0x6C, 0x00], // 'w'
    [0x00, 0x00, 0x66, 0x3C, 0x18, 0x3C, 0x66, 0x00], // 'x'
    [0x00, 0x00, 0x66, 0x66, 0x66, 0x3E, 0x06, 0x3C], // 'y'
    [0x00, 0x00, 0x7E, 0x0C, 0x18, 0x30, 0x7E, 0x00], // 'z'
    [0x1C, 0x30, 0x30, 0x60, 0x30, 0x30, 0x1C, 0x00], // '{'
    [0x18, 0x18, 0x18, 0x18, 0x18, 0x18, 0x18, 0x00], // '|'
    [0x38, 0x0C, 0x0C, 0x06, 0x0C, 0x0C, 0x38, 0x00], // '}'
    [0x32, 0x4C, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00], // '~'
];

const EM_DASH_GLYPH: [u8; 8] = [0x00, 0x00, 0x00, 0xFF, 0x00, 0x00, 0x00, 0x00];
const MIDDOT_GLYPH: [u8; 8] = [0x00, 0x00, 0x00, 0x18, 0x18, 0x00, 0x00, 0x00];
const FALLBACK_GLYPH: [u8; 8] = [0x7E, 0x42, 0x42, 0x42, 0x42, 0x42, 0x7E, 0x00];

#[inline]
fn text_width(s: &str) -> usize {
    s.chars().count() * 8
}

#[inline]
fn glyph_for(ch: char) -> &'static [u8; 8] {
    match ch {
        '\u{2014}' | '\u{2013}' => &EM_DASH_GLYPH,
        '\u{00B7}' | '\u{2022}' => &MIDDOT_GLYPH,
        _ => {
            let code = ch as u32;
            if (0x20..=0x7E).contains(&code) {
                &FONT_8X8[(code - 0x20) as usize]
            } else {
                &FALLBACK_GLYPH
            }
        }
    }
}

#[inline]
fn rgb(r: u8, g: u8, b: u8) -> u32 {
    ((r as u32) << 16) | ((g as u32) << 8) | (b as u32)
}

#[inline]
fn lerp_u8(a: u8, b: u8, num: usize, den: usize) -> u8 {
    if den == 0 {
        return a;
    }
    let clamped = num.min(den);
    let av = a as i32;
    let bv = b as i32;
    let res = av + ((bv - av) * (clamped as i32)) / (den as i32);
    res.clamp(0, 255) as u8
}

#[inline]
fn lerp_color(c0: u32, c1: u32, num: usize, den: usize) -> u32 {
    let r = lerp_u8(((c0 >> 16) & 0xFF) as u8, ((c1 >> 16) & 0xFF) as u8, num, den);
    let g = lerp_u8(((c0 >> 8) & 0xFF) as u8, ((c1 >> 8) & 0xFF) as u8, num, den);
    let b = lerp_u8((c0 & 0xFF) as u8, (c1 & 0xFF) as u8, num, den);
    rgb(r, g, b)
}

#[inline]
fn blend_pixel(dst: u32, src: u32, alpha: u8) -> u32 {
    if alpha == 0 {
        return dst;
    }
    if alpha == 255 {
        return src & 0x00FF_FFFF;
    }
    let a = alpha as u32;
    let inv = 255 - a;
    let sr = (src >> 16) & 0xFF;
    let sg = (src >> 8) & 0xFF;
    let sb = src & 0xFF;
    let dr = (dst >> 16) & 0xFF;
    let dg = (dst >> 8) & 0xFF;
    let db = dst & 0xFF;
    let r = (sr * a + dr * inv + 127) / 255;
    let g = (sg * a + dg * inv + 127) / 255;
    let b = (sb * a + db * inv + 127) / 255;
    (r << 16) | (g << 8) | b
}

#[inline]
fn rounded_rect_coverage(lx: usize, ly: usize, w: usize, h: usize, r: usize) -> u8 {
    crate::ui::rounded_rect_coverage(lx, ly, w, h, r)
}

#[inline]
fn squircle_rect_coverage(lx: usize, ly: usize, w: usize, h: usize, r: usize) -> u8 {
    crate::ui::squircle_rect_coverage(lx, ly, w, h, r)
}

struct Canvas<'a> {
    fb: &'a mut [u32],
    stride: usize,
    w: usize,
    h: usize,
}

impl<'a> Canvas<'a> {
    fn new(fb: &'a mut [u32], w: usize, h: usize) -> Self {
        if w == 0 || h == 0 || fb.is_empty() {
            return Self {
                fb,
                stride: 0,
                w: 0,
                h: 0,
            };
        }
        let max_rows = fb.len() / w;
        let eff_h = h.min(max_rows);
        Self {
            fb,
            stride: w,
            w,
            h: eff_h,
        }
    }

    #[inline]
    fn put_px(&mut self, x: usize, y: usize, color: u32) {
        if x < self.w && y < self.h {
            self.fb[y * self.stride + x] = color & 0x00FF_FFFF;
        }
    }

    #[inline]
    fn blend_px(&mut self, x: usize, y: usize, color: u32, alpha: u8) {
        if x < self.w && y < self.h {
            let idx = y * self.stride + x;
            self.fb[idx] = blend_pixel(self.fb[idx], color, alpha);
        }
    }

    fn fill_rect(&mut self, x: usize, y: usize, w: usize, h: usize, color: u32) {
        if w == 0 || h == 0 || x >= self.w || y >= self.h {
            return;
        }
        let x1 = x.saturating_add(w).min(self.w);
        let y1 = y.saturating_add(h).min(self.h);
        let c = color & 0x00FF_FFFF;
        for py in y..y1 {
            let row = py * self.stride;
            for px in x..x1 {
                self.fb[row + px] = c;
            }
        }
    }

    fn blend_rect(&mut self, x: usize, y: usize, w: usize, h: usize, color: u32, alpha: u8) {
        if w == 0 || h == 0 || alpha == 0 || x >= self.w || y >= self.h {
            return;
        }
        let x1 = x.saturating_add(w).min(self.w);
        let y1 = y.saturating_add(h).min(self.h);
        for py in y..y1 {
            let row = py * self.stride;
            for px in x..x1 {
                let idx = row + px;
                self.fb[idx] = blend_pixel(self.fb[idx], color, alpha);
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn fill_rounded_rect(
        &mut self,
        x: usize,
        y: usize,
        w: usize,
        h: usize,
        r: usize,
        color: u32,
        alpha: u8,
    ) {
        if w == 0 || h == 0 || alpha == 0 || x >= self.w || y >= self.h {
            return;
        }
        let x1 = x.saturating_add(w).min(self.w);
        let y1 = y.saturating_add(h).min(self.h);
        for py in y..y1 {
            let ly = py - y;
            let row = py * self.stride;
            for px in x..x1 {
                let lx = px - x;
                let cov = rounded_rect_coverage(lx, ly, w, h, r);
                if cov == 0 {
                    continue;
                }
                let eff_a = ((alpha as u32 * cov as u32 + 127) / 255) as u8;
                let idx = row + px;
                self.fb[idx] = blend_pixel(self.fb[idx], color, eff_a);
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn fill_rounded_rect_vgrad(
        &mut self,
        x: usize,
        y: usize,
        w: usize,
        h: usize,
        r: usize,
        top_color: u32,
        bot_color: u32,
    ) {
        if w == 0 || h == 0 || x >= self.w || y >= self.h {
            return;
        }
        let x1 = x.saturating_add(w).min(self.w);
        let y1 = y.saturating_add(h).min(self.h);
        let den = h.saturating_sub(1).max(1);
        for py in y..y1 {
            let ly = py - y;
            let col = lerp_color(top_color, bot_color, ly, den);
            let row = py * self.stride;
            for px in x..x1 {
                let lx = px - x;
                let cov = rounded_rect_coverage(lx, ly, w, h, r);
                if cov == 0 {
                    continue;
                }
                let idx = row + px;
                self.fb[idx] = blend_pixel(self.fb[idx], col, cov);
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn fill_squircle_vgrad(
        &mut self,
        x: usize,
        y: usize,
        w: usize,
        h: usize,
        r: usize,
        top_color: u32,
        bot_color: u32,
    ) {
        if w == 0 || h == 0 || x >= self.w || y >= self.h {
            return;
        }
        let x1 = x.saturating_add(w).min(self.w);
        let y1 = y.saturating_add(h).min(self.h);
        let den = h.saturating_sub(1).max(1);
        for py in y..y1 {
            let ly = py - y;
            let col = lerp_color(top_color, bot_color, ly, den);
            let row = py * self.stride;
            for px in x..x1 {
                let lx = px - x;
                let cov = squircle_rect_coverage(lx, ly, w, h, r);
                if cov == 0 {
                    continue;
                }
                let idx = row + px;
                self.fb[idx] = blend_pixel(self.fb[idx], col, cov);
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn stroke_squircle_specular(
        &mut self,
        x: usize,
        y: usize,
        w: usize,
        h: usize,
        r: usize,
        top_alpha: u8,
        side_alpha: u8,
    ) {
        if w < 3 || h < 3 || x >= self.w || y >= self.h {
            return;
        }
        let x1 = x.saturating_add(w).min(self.w);
        let y1 = y.saturating_add(h).min(self.h);
        let ir = r.saturating_sub(1);
        for py in y..y1 {
            let ly = py - y;
            let row = py * self.stride;
            let a_base = if ly <= r {
                lerp_u8(top_alpha, side_alpha, ly, r.max(1))
            } else if ly + 2 >= h {
                side_alpha / 2
            } else {
                side_alpha
            };
            for px in x..x1 {
                let lx = px - x;
                let out_cov = squircle_rect_coverage(lx, ly, w, h, r);
                if out_cov == 0 {
                    continue;
                }
                let in_cov = if lx >= 1 && ly >= 1 && lx + 1 < w && ly + 1 < h {
                    squircle_rect_coverage(lx - 1, ly - 1, w - 2, h - 2, ir)
                } else {
                    0
                };
                let rim = out_cov.saturating_sub(in_cov);
                if rim > 0 {
                    let eff = ((a_base as u32 * rim as u32 + 127) / 255) as u8;
                    let idx = row + px;
                    self.fb[idx] = blend_pixel(self.fb[idx], 0xFFFFFF, eff);
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn stroke_rounded_rect(
        &mut self,
        x: usize,
        y: usize,
        w: usize,
        h: usize,
        r: usize,
        color: u32,
        alpha: u8,
    ) {
        if w < 2 || h < 2 || alpha == 0 || x >= self.w || y >= self.h {
            return;
        }
        let x1 = x.saturating_add(w).min(self.w);
        let y1 = y.saturating_add(h).min(self.h);
        let inner_r = r.saturating_sub(1);
        for py in y..y1 {
            let ly = py - y;
            let row = py * self.stride;
            for px in x..x1 {
                let lx = px - x;
                let out_cov = rounded_rect_coverage(lx, ly, w, h, r);
                if out_cov == 0 {
                    continue;
                }
                let in_cov = if lx >= 1 && ly >= 1 && lx + 1 < w && ly + 1 < h {
                    rounded_rect_coverage(lx - 1, ly - 1, w - 2, h - 2, inner_r)
                } else {
                    0
                };
                let rim = out_cov.saturating_sub(in_cov);
                if rim > 0 {
                    let eff_a = ((alpha as u32 * rim as u32 + 127) / 255) as u8;
                    let idx = row + px;
                    self.fb[idx] = blend_pixel(self.fb[idx], color, eff_a);
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_outer_shadow(
        &mut self,
        x: usize,
        y: usize,
        w: usize,
        h: usize,
        r: usize,
        is_squircle: bool,
        spread: usize,
        dy: usize,
        max_alpha: u8,
    ) {
        crate::ui::draw_outer_shadow_slice(
            self.fb,
            self.stride,
            self.h,
            x,
            y,
            w,
            h,
            r,
            is_squircle,
            spread,
            dy,
            max_alpha,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_glass_panel(
        &mut self,
        x: usize,
        y: usize,
        w: usize,
        h: usize,
        r: usize,
        tint: u32,
        tint_alpha: u8,
        specular_top: bool,
        border_alpha: u8,
    ) {
        crate::ui::draw_glass_panel_slice(
            self.fb,
            self.stride,
            self.h,
            x,
            y,
            w,
            h,
            r,
            tint,
            tint_alpha,
            specular_top,
            border_alpha,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn fill_circle_aa(&mut self, cx_q4: i64, cy_q4: i64, r_q4: i64, color: u32, alpha: u8) {
        crate::ui::fill_circle_aa_slice(
            self.fb,
            self.stride,
            self.h,
            cx_q4,
            cy_q4,
            r_q4,
            color,
            alpha,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_aa_line(
        &mut self,
        x0_q4: i64,
        y0_q4: i64,
        x1_q4: i64,
        y1_q4: i64,
        half_w_q4: i64,
        color: u32,
        alpha: u8,
    ) {
        crate::ui::draw_aa_line_slice(
            self.fb,
            self.stride,
            self.h,
            x0_q4,
            y0_q4,
            x1_q4,
            y1_q4,
            half_w_q4,
            color,
            alpha,
        );
    }

    fn draw_glow_orb(&mut self, cx: usize, cy: usize, radius: usize, color: u32, peak_alpha: u8) {
        if radius == 0 || peak_alpha == 0 || self.w == 0 || self.h == 0 {
            return;
        }
        let x0 = cx.saturating_sub(radius);
        let y0 = cy.saturating_sub(radius);
        let x1 = cx.saturating_add(radius).min(self.w);
        let y1 = cy.saturating_add(radius).min(self.h);
        let r2 = (radius as u64).saturating_mul(radius as u64);
        if r2 == 0 {
            return;
        }
        for py in y0..y1 {
            let dy = (py as isize - cy as isize) as i64;
            let dy2 = (dy * dy) as u64;
            let row = py * self.stride;
            for px in x0..x1 {
                let dx = (px as isize - cx as isize) as i64;
                let d2 = (dx * dx) as u64 + dy2;
                if d2 >= r2 {
                    continue;
                }
                let rem = r2 - d2;
                let frac = (rem * 255) / r2;
                let quad = (frac * frac) / 255;
                let a = ((quad * (peak_alpha as u64)) / 255) as u8;
                if a > 0 {
                    let idx = row + px;
                    self.fb[idx] = blend_pixel(self.fb[idx], color, a);
                }
            }
        }
    }

    fn draw_text_clipped(
        &mut self,
        x: usize,
        y: usize,
        max_w: usize,
        text: &str,
        color: u32,
        scale: usize,
    ) {
        if max_w == 0 || x >= self.w || y >= self.h {
            return;
        }
        let sc = scale.max(1);
        let step = 8 * sc;
        let max_x = x.saturating_add(max_w).min(self.w);
        let mut cx = x;
        for ch in text.chars() {
            if cx.saturating_add(step) > max_x {
                break;
            }
            let g = glyph_for(ch);
            for (row_idx, &bits) in g.iter().enumerate() {
                for col_idx in 0..8usize {
                    if (bits & (0x80 >> col_idx)) != 0 {
                        let px = cx + col_idx * sc;
                        let py = y + row_idx * sc;
                        if sc == 1 {
                            self.put_px(px, py, color);
                        } else {
                            self.fill_rect(px, py, sc, sc, color);
                        }
                    }
                }
            }
            cx = cx.saturating_add(step);
        }
    }

    fn draw_text_semibold_clipped(
        &mut self,
        x: usize,
        y: usize,
        max_w: usize,
        text: &str,
        color: u32,
    ) {
        if max_w == 0 || x >= self.w || y >= self.h {
            return;
        }
        let max_x = x.saturating_add(max_w).min(self.w);
        let mut cx = x;
        for ch in text.chars() {
            if cx.saturating_add(8) > max_x {
                break;
            }
            let g = glyph_for(ch);
            for (row_idx, &bits) in g.iter().enumerate() {
                for col_idx in 0..8usize {
                    if (bits & (0x80 >> col_idx)) != 0 {
                        let px = cx + col_idx;
                        let py = y + row_idx;
                        self.put_px(px, py, color);
                        if col_idx + 1 < 8 && (bits & (0x80 >> (col_idx + 1))) == 0 {
                            self.blend_px(px + 1, py, color, 88);
                        }
                    }
                }
            }
            cx = cx.saturating_add(8);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_meter_bar(
        &mut self,
        x: usize,
        y: usize,
        w: usize,
        h: usize,
        pct: usize,
        c0: u32,
        c1: u32,
    ) {
        if w < 4 || h < 3 {
            return;
        }
        let r = h / 2;
        // Clearly visible full-width rounded dark translucent track over dark card surfaces
        self.fill_rounded_rect(x, y, w, h, r, 0x334155, 196);
        self.stroke_rounded_rect(x, y, w, h, r, 0xFFFFFF, 26);
        if pct > 0 {
            let inner_x = x + 1;
            let inner_y = y + 1;
            let inner_w = w - 2;
            let inner_h = h.saturating_sub(2).max(1);
            let inner_r = inner_h / 2;
            let min_cap = (inner_h + 4).min(inner_w);
            let fill_w = ((inner_w * pct.min(100)) / 100).max(min_cap).min(inner_w);
            let den = fill_w.saturating_sub(1).max(1);
            for dx in 0..fill_w {
                let col = lerp_color(c0, c1, dx, den);
                for dy in 0..inner_h {
                    let cov = rounded_rect_coverage(dx, dy, fill_w, inner_h, inner_r);
                    if cov > 0 {
                        let shade = if inner_h >= 4 && dy == 1 && dx > 1 && dx + 2 < fill_w {
                            blend_pixel(col, 0xFFFFFF, 40)
                        } else {
                            col
                        };
                        self.blend_px(inner_x + dx, inner_y + dy, shade, cov);
                    }
                }
            }
        }
    }
}

fn app_name(app: ArmActiveApp) -> &'static str {
    match app {
        ArmActiveApp::Overview => "Overview",
        ArmActiveApp::Terminal => "Terminal",
        ArmActiveApp::Files => "Files",
        ArmActiveApp::SystemMonitor => "SysMon",
        ArmActiveApp::TextEditor => "Editor",
    }
}

fn format_mac(mac: Option<[u8; 6]>, out: &mut FixedBuf<24>) {
    if let Some(m) = mac {
        let _ = write!(
            out,
            "{:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}",
            m[0], m[1], m[2], m[3], m[4], m[5]
        );
    } else {
        let _ = write!(out, "offline");
    }
}

fn format_uptime(ms: u64, out: &mut FixedBuf<16>) {
    let total_s = ms / 1000;
    let mins = (total_s / 60) % 100;
    let secs = total_s % 60;
    let _ = write!(out, "{:02}:{:02}", mins, secs);
}

fn heap_percent(view: &ArmShellView<'_>) -> usize {
    if view.heap_total_kib == 0 {
        return 0;
    }
    ((view.heap_used_kib.saturating_mul(100)) / view.heap_total_kib).min(100)
}

fn draw_wallpaper(c: &mut Canvas<'_>, form: ArmFormFactor) {
    let w = c.w;
    let h = c.h;
    if w == 0 || h == 0 {
        return;
    }

    // Genuine studio photography from shared `.bss` decoded JPEG cache with Cover-fit bilinear scaling.
    if crate::ui::blit_studio_wallpaper(c.fb, w, h) {
        let (tint, alpha) = match form {
            ArmFormFactor::Desktop => (0x0A1024, 14u8),
            ArmFormFactor::Tablet => (0x0C2244, 24u8),
            ArmFormFactor::Phone => (0x0B0F26, 28u8),
        };
        c.blend_rect(0, 0, w, h, tint, alpha);
        return;
    }

    let (top_l, top_r, mid_l, mid_r, hor_l, hor_r, bot_l, bot_r, orb_a, orb_b) = match form {
        ArmFormFactor::Desktop => (
            0x0E1234, 0x1A2152, 0x3D2074, 0x6A308C, 0xC65476, 0xF28B60, 0x2B1538, 0x4A2246,
            0xFFB070, 0x58B4FF,
        ),
        ArmFormFactor::Tablet => (
            0x091A3A, 0x0E2F5A, 0x1E3A7A, 0x4B2E83, 0x7E4898, 0xEC729C, 0x1A183B, 0x322252,
            0x38BDF8, 0xF472B6,
        ),
        ArmFormFactor::Phone => (
            0x070B1E, 0x121C42, 0x1D2B64, 0x3B2D7A, 0x9B4B86, 0xF08A72, 0x140E29, 0x29183F,
            0x60A5FA, 0xFB7185,
        ),
    };

    let y_mid = (h * 42) / 100;
    let y_hor = (h * 76) / 100;
    let den_x = w.saturating_sub(1).max(1);

    for y in 0..h {
        let (lc, rc) = if y < y_mid {
            let d = y_mid.max(1);
            (lerp_color(top_l, mid_l, y, d), lerp_color(top_r, mid_r, y, d))
        } else if y < y_hor {
            let t = y - y_mid;
            let d = (y_hor - y_mid).max(1);
            (lerp_color(mid_l, hor_l, t, d), lerp_color(mid_r, hor_r, t, d))
        } else {
            let t = y - y_hor;
            let d = (h - y_hor).max(1);
            (lerp_color(hor_l, bot_l, t, d), lerp_color(hor_r, bot_r, t, d))
        };
        let row = y * c.stride;
        for x in 0..w {
            let base_c = lerp_color(lc, rc, x, den_x);
            const BAYER4: [i16; 16] = [
                -8, 0, -6, 2,
                4, -4, 6, -2,
                -5, 3, -7, 1,
                7, -1, 5, -3,
            ];
            let d = (BAYER4[(y & 3) * 4 + (x & 3)] / 2) as i16;
            let r = (((base_c >> 16) & 0xFF) as i16 + d).clamp(0, 255) as u32;
            let g = (((base_c >> 8) & 0xFF) as i16 + d).clamp(0, 255) as u32;
            let b = ((base_c & 0xFF) as i16 + d).clamp(0, 255) as u32;
            c.fb[row + x] = (r << 16) | (g << 8) | b;
        }
    }

    let orb_r1 = (w.min(h) * 34 / 100).max(18);
    let orb_r2 = (w.min(h) * 30 / 100).max(16);
    c.draw_glow_orb((w * 77) / 100, (h * 58) / 100, orb_r1, orb_a, 92);
    c.draw_glow_orb((w * 20) / 100, (h * 26) / 100, orb_r2, orb_b, 72);

    // Layered Sequoia horizon ridge silhouettes scaled to (w, h)
    let far_base = (h * 78) / 100;
    let near_base = (h * 86) / 100;
    let peak1 = (w * 27) / 100;
    let peak2 = (w * 73) / 100;
    let span = (w / 3).max(1);
    for x in 0..w {
        let d1 = (x as isize - peak1 as isize).unsigned_abs();
        let d2 = (x as isize - peak2 as isize).unsigned_abs();
        let lift1 = span.saturating_sub(d1) * (h / 16) / span;
        let lift2 = span.saturating_sub(d2) * (h / 14) / span;
        let ridge_far = far_base.saturating_sub(lift2).saturating_add(lift1 / 3);
        let ridge_near = near_base.saturating_sub(lift1 / 2).saturating_sub(lift2 / 3);
        for y in ridge_far.min(h)..h {
            let idx = y * c.stride + x;
            c.fb[idx] = blend_pixel(c.fb[idx], 0x20153A, 138);
        }
        for y in ridge_near.min(h)..h {
            let idx = y * c.stride + x;
            c.fb[idx] = blend_pixel(c.fb[idx], 0x0F0D24, 168);
        }
    }
}

/// Draws an authentic Apple Notes / TextEdit `n=4` squircle icon with golden header band,
/// ruled ivory paper lines, and a crisp anti-aliased stylus accent.
fn draw_icon_editor(c: &mut Canvas<'_>, x: usize, y: usize, size: usize, rad: usize) {
    c.fill_squircle_vgrad(x, y, size, size, rad, 0xFFFDF5, 0xE2DFD3);
    let hdr_h = ((size * 28) / 100).max(4);
    for ly in 0..hdr_h {
        let col = lerp_color(0xFACC15, 0xEA9E08, ly, hdr_h.saturating_sub(1).max(1));
        for lx in 0..size {
            let cov = squircle_rect_coverage(lx, ly, size, size, rad);
            if cov > 0 {
                c.blend_px(x + lx, y + ly, col, cov);
            }
        }
    }
    // Perforated separator hairline beneath header band
    if hdr_h + 1 < size {
        let mut dx = 3usize;
        while dx + 2 < size.saturating_sub(2) {
            c.blend_rect(x + dx, y + hdr_h, 2, 1, 0xB45309, 125);
            dx += 4;
        }
    }
    // Crisp ruled paper lines
    let body_top = y + hdr_h + 3;
    let body_h = size.saturating_sub(hdr_h + 6);
    let step = (body_h / 3).max(3);
    for li in 0..3usize {
        let ly = body_top + li * step;
        if ly + 1 < y + size.saturating_sub(3) {
            let line_w = if li == 2 {
                size.saturating_sub(10) / 2
            } else {
                size.saturating_sub(8)
            };
            c.blend_rect(x + 4, ly, line_w, 1, 0x94A3B8, 138);
        }
    }
    // Crisp diagonal stylus pen stroke in lower-right quadrant
    let s_q4 = (size as i64) * 16;
    let hw = (s_q4 / 26).max(11);
    let px0 = (x as i64) * 16 + (s_q4 * 52) / 100;
    let py0 = (y as i64) * 16 + (s_q4 * 78) / 100;
    let px1 = (x as i64) * 16 + (s_q4 * 78) / 100;
    let py1 = (y as i64) * 16 + (s_q4 * 50) / 100;
    c.draw_aa_line(px0, py0, px1, py1, hw, 0x2563EB, 245);
    c.draw_aa_line(
        px0 - (s_q4 * 5) / 100,
        py0 + (s_q4 * 5) / 100,
        px0,
        py0,
        (hw * 7) / 10,
        0x1E293B,
        245,
    );
}

/// Draws one of the 5 unified `n=4` squircle app icons (`Overview`, `Terminal`, `Files`,
/// `SystemMonitor`, `TextEditor`) with soft outer drop shadows and curved top specular rim highlights.
fn draw_app_icon(
    c: &mut Canvas<'_>,
    x: usize,
    y: usize,
    size: usize,
    app: ArmActiveApp,
    active: bool,
) {
    if size < 14 {
        return;
    }
    let rad = ((size * 28) / 100).max(4);
    c.draw_outer_shadow(x, y, size, size, rad, true, 3, 2, 72);

    let cx_q4 = ((x as i64) * 16) + ((size as i64) * 8);
    let cy_q4 = ((y as i64) * 16) + ((size as i64) * 8);
    let s_q4 = (size as i64) * 16;

    match app {
        ArmActiveApp::Overview => {
            c.fill_squircle_vgrad(x, y, size, size, rad, 0x4FC3FF, 0x1A68E8);
            c.fill_circle_aa(cx_q4, cy_q4, (s_q4 * 34) / 100, 0xE0F2FE, 240);
            c.fill_circle_aa(cx_q4, cy_q4, (s_q4 * 26) / 100, 0x0A6CE0, 255);
            // Smooth compass dial needle
            let arm = (s_q4 * 18) / 100;
            let hw = (s_q4 / 24).max(10);
            c.draw_aa_line(cx_q4, cy_q4, cx_q4 + arm, cy_q4 - arm, hw, 0xFF3B30, 255);
            c.draw_aa_line(cx_q4, cy_q4, cx_q4 - arm, cy_q4 + arm, hw, 0xFFFFFF, 255);
            c.fill_circle_aa(cx_q4, cy_q4, (s_q4 * 6) / 100, 0xFFFFFF, 255);
        }
        ArmActiveApp::Terminal => {
            c.fill_squircle_vgrad(x, y, size, size, rad, 0xCBD5E1, 0x64748B);
            let inset = if size >= 24 { 2 } else { 1 };
            c.fill_squircle_vgrad(
                x + inset,
                y + inset,
                size.saturating_sub(inset * 2),
                size.saturating_sub(inset * 2),
                rad.saturating_sub(inset),
                0x1E2534,
                0x0A0E17,
            );
            let hw = (s_q4 / 36).max(10);
            let lx0 = (x as i64) * 16 + (s_q4 * 26) / 100;
            let lx1 = (x as i64) * 16 + (s_q4 * 44) / 100;
            let ly0 = (y as i64) * 16 + (s_q4 * 35) / 100;
            let ly_mid = (y as i64) * 16 + (s_q4 * 50) / 100;
            let ly1 = (y as i64) * 16 + (s_q4 * 65) / 100;
            c.draw_aa_line(lx0, ly0, lx1, ly_mid, hw, 0x4ADE80, 255);
            c.draw_aa_line(lx1, ly_mid, lx0, ly1, hw, 0x4ADE80, 255);
            let ux0 = (x as i64) * 16 + (s_q4 * 52) / 100;
            let ux1 = (x as i64) * 16 + (s_q4 * 74) / 100;
            c.draw_aa_line(ux0, ly1, ux1, ly1, hw, 0xE2E8F0, 245);
        }
        ArmActiveApp::Files => {
            c.fill_squircle_vgrad(x, y, size, size, rad, 0x60A5FA, 0x2563EB);
            let fx = x + (size * 19) / 100;
            let fy = y + (size * 31) / 100;
            let fw = (size * 62) / 100;
            let fh = (size * 44) / 100;
            let tab_h = (size / 9).max(3);
            c.fill_rounded_rect(fx, fy.saturating_sub(tab_h), (fw * 45) / 100, tab_h + 2, 2, 0xBAE6FD, 245);
            c.fill_rounded_rect(fx, fy, fw, fh, 3, 0xEFF6FF, 248);
            c.blend_rect(fx + 2, fy + 3, fw.saturating_sub(4), 1, 0x93C5FD, 150);
        }
        ArmActiveApp::SystemMonitor => {
            c.fill_squircle_vgrad(x, y, size, size, rad, 0x1E293B, 0x0A101E);
            c.blend_rect(x + 4, y + size / 3, size.saturating_sub(8), 1, 0x10B981, 34);
            c.blend_rect(x + 4, y + (size * 2) / 3, size.saturating_sub(8), 1, 0x10B981, 34);
            let hw = (s_q4 / 38).max(9);
            let pts: [(i64, i64); 6] = [
                ((x as i64) * 16 + (s_q4 * 16) / 100, (y as i64) * 16 + (s_q4 * 54) / 100),
                ((x as i64) * 16 + (s_q4 * 32) / 100, (y as i64) * 16 + (s_q4 * 54) / 100),
                ((x as i64) * 16 + (s_q4 * 42) / 100, (y as i64) * 16 + (s_q4 * 26) / 100),
                ((x as i64) * 16 + (s_q4 * 54) / 100, (y as i64) * 16 + (s_q4 * 72) / 100),
                ((x as i64) * 16 + (s_q4 * 66) / 100, (y as i64) * 16 + (s_q4 * 44) / 100),
                ((x as i64) * 16 + (s_q4 * 84) / 100, (y as i64) * 16 + (s_q4 * 54) / 100),
            ];
            for seg in pts.windows(2) {
                c.draw_aa_line(seg[0].0, seg[0].1, seg[1].0, seg[1].1, hw + 8, 0x10B981, 78);
            }
            for seg in pts.windows(2) {
                c.draw_aa_line(seg[0].0, seg[0].1, seg[1].0, seg[1].1, hw, 0x34D399, 255);
            }
        }
        ArmActiveApp::TextEditor => {
            draw_icon_editor(c, x, y, size, rad);
        }
    }

    c.stroke_squircle_specular(x, y, size, size, rad, if active { 128 } else { 96 }, if active { 48 } else { 26 });
}

/// Draws sleek Apple iOS SpringBoard consumer icons (Photos, Safari, Activity, Settings) for Phone home grid.
fn draw_springboard_icon(c: &mut Canvas<'_>, x: usize, y: usize, size: usize, kind: usize) {
    if size < 14 {
        return;
    }
    let rad = ((size * 28) / 100).max(4);
    c.draw_outer_shadow(x, y, size, size, rad, true, 3, 2, 68);
    let cx_q4 = ((x as i64) * 16) + ((size as i64) * 8);
    let cy_q4 = ((y as i64) * 16) + ((size as i64) * 8);
    let s_q4 = (size as i64) * 16;

    match kind {
        0 => {
            // Photos pearlescent squircle + colorful rosette
            c.fill_squircle_vgrad(x, y, size, size, rad, 0xFFFFFF, 0xE8EEF6);
            let r_out = (s_q4 * 26) / 100;
            let r_in = (s_q4 * 10) / 100;
            let d_out = (r_out * 71) / 100;
            let d_in = (r_in * 71) / 100;
            let pw = (s_q4 * 8) / 100;
            let petals: [(i64, i64, i64, i64, u32); 8] = [
                (0, -r_out, 0, -r_in, 0xFF9500),
                (d_out, -d_out, d_in, -d_in, 0xFFCC00),
                (r_out, 0, r_in, 0, 0x34C759),
                (d_out, d_out, d_in, d_in, 0x32ADE6),
                (0, r_out, 0, r_in, 0x007AFF),
                (-d_out, d_out, -d_in, d_in, 0x5856D6),
                (-r_out, 0, -r_in, 0, 0xAF52DE),
                (-d_out, -d_out, -d_in, -d_in, 0xFF3B30),
            ];
            for &(ox0, oy0, ox1, oy1, col) in &petals {
                c.draw_aa_line(cx_q4 + ox0, cy_q4 + oy0, cx_q4 + ox1, cy_q4 + oy1, pw.max(10), col, 210);
            }
            c.fill_circle_aa(cx_q4, cy_q4, (s_q4 * 7) / 100, 0xFFFFFF, 245);
        }
        1 => {
            // Clock minimalist dark squircle with crisp hands
            c.fill_squircle_vgrad(x, y, size, size, rad, 0x1E293B, 0x090D18);
            c.fill_circle_aa(cx_q4, cy_q4, (s_q4 * 38) / 100, 0xF8FAFC, 245);
            let hw = (s_q4 / 40).max(8);
            c.draw_aa_line(cx_q4, cy_q4, cx_q4 - (s_q4 * 16) / 100, cy_q4 - (s_q4 * 12) / 100, hw, 0x0F172A, 255);
            c.draw_aa_line(cx_q4, cy_q4, cx_q4 + (s_q4 * 22) / 100, cy_q4 - (s_q4 * 18) / 100, hw, 0x0F172A, 255);
            c.draw_aa_line(cx_q4, cy_q4, cx_q4, cy_q4 + (s_q4 * 24) / 100, (hw * 7) / 10, 0xFF9500, 255);
            c.fill_circle_aa(cx_q4, cy_q4, (s_q4 * 5) / 100, 0xFF9500, 255);
        }
        2 => {
            // Notes warm yellow-top paper squircle
            c.fill_squircle_vgrad(x, y, size, size, rad, 0xF8FAFC, 0xE2E8F0);
            let hdr_h = (size * 28) / 100;
            for ly in 0..hdr_h {
                let col = lerp_color(0xFACC15, 0xEAB308, ly, hdr_h.max(1));
                for lx in 0..size {
                    let cov = squircle_rect_coverage(lx, ly, size, size, rad);
                    if cov > 0 {
                        c.blend_px(x + lx, y + ly, col, cov);
                    }
                }
            }
            for line_i in 0..3usize {
                let ly = y + hdr_h + 4 + line_i * ((size - hdr_h) / 4).max(3);
                if ly + 1 < y + size - 3 {
                    c.blend_rect(x + 4, ly, size.saturating_sub(8), 1, 0x94A3B8, 125);
                }
            }
        }
        _ => {
            // Settings brushed graphite squircle with precision gear
            c.fill_squircle_vgrad(x, y, size, size, rad, 0x7A8799, 0x3D4859);
            c.fill_circle_aa(cx_q4, cy_q4, (s_q4 * 34) / 100, 0x242D3B, 220);
            let r_t = (s_q4 * 31) / 100;
            let d_t = (r_t * 71) / 100;
            let tw = (s_q4 * 5) / 100;
            for &(tx, ty) in &[
                (0, -r_t), (d_t, -d_t), (r_t, 0), (d_t, d_t),
                (0, r_t), (-d_t, d_t), (-r_t, 0), (-d_t, -d_t),
            ] {
                c.draw_aa_line(cx_q4, cy_q4, cx_q4 + tx, cy_q4 + ty, tw.max(9), 0xCBD5E1, 255);
            }
            c.fill_circle_aa(cx_q4, cy_q4, (s_q4 * 24) / 100, 0xD8E1EC, 255);
            c.fill_circle_aa(cx_q4, cy_q4, (s_q4 * 12) / 100, 0x1E293B, 255);
        }
    }

    c.stroke_squircle_specular(x, y, size, size, rad, 102, 26);
}

fn draw_battery_icon(c: &mut Canvas<'_>, x: usize, y: usize) {
    c.stroke_rounded_rect(x, y, 16, 8, 2, 0xE2E8F0, 200);
    c.fill_rounded_rect(x + 2, y + 2, 11, 4, 1, 0x4ADE80, 255);
    c.fill_rect(x + 16, y + 2, 2, 4, 0xCBD5E1);
}

fn draw_signal_bars(c: &mut Canvas<'_>, x: usize, y: usize, connected: bool) {
    let col = if connected { 0x4ADE80 } else { 0x94A3B8 };
    for i in 0..4usize {
        let bh = 2 + i * 2;
        c.fill_rounded_rect(x + i * 3, y + 8usize.saturating_sub(bh), 2, bh, 1, col, 240);
    }
}

fn draw_overview_pane(c: &mut Canvas<'_>, x: usize, y: usize, w: usize, h: usize, view: &ArmShellView<'_>) {
    if w < 64 || h < 48 {
        return;
    }
    let pad = 10usize.min(w / 14).max(6);
    let inner_w = w.saturating_sub(pad * 2);

    // Header
    let mut title = FixedBuf::<40>::new();
    let _ = write!(title, "WMOS ARM64 {}", view.version);
    c.draw_text_semibold_clipped(x + pad, y + pad, inner_w, title.as_str(), 0xFFFFFF);

    let mut el_s = FixedBuf::<20>::new();
    let _ = write!(el_s, "EL{} {}MHz", view.el, view.timer_mhz);

    let mut midr_s = FixedBuf::<20>::new();
    let _ = write!(midr_s, "{:#010x}", view.midr);

    let mut heap_s = FixedBuf::<20>::new();
    let _ = write!(heap_s, "{}/{}K", view.heap_used_kib, view.heap_total_kib);

    let mut blk_s = FixedBuf::<20>::new();
    let blk_kib = view.virtio_blk_sectors / 2;
    let _ = write!(blk_s, "{}s ({}K)", view.virtio_blk_sectors, blk_kib);

    let mut mac_s = FixedBuf::<24>::new();
    format_mac(view.virtio_net_mac, &mut mac_s);

    let mut irq_s = FixedBuf::<20>::new();
    let _ = write!(irq_s, "{} irq", view.irq_ticks);

    // Apple Inset Grouped translucent card containers (2 side-by-side or single stack, hairline dividers)
    let gap = 8usize;
    let row_h = if h >= 200 { 26 } else { 20 };
    let cols = if inner_w >= 210 { 2 } else { 1 };
    let cy0 = y + pad + 16;

    if cols == 2 {
        let group_w = inner_w.saturating_sub(gap) / 2;
        let group_h = (row_h * 3).min((y + h).saturating_sub(cy0 + 6));
        if group_h >= 42 {
            let left_rows: [(&str, &str, u32); 3] = [
                ("CPU", el_s.as_str(), 0x38BDF8),
                ("HEAP", heap_s.as_str(), 0xFBBF24),
                ("NET", mac_s.as_str(), 0x60A5FA),
            ];
            let right_rows: [(&str, &str, u32); 3] = [
                ("MIDR", midr_s.as_str(), 0xC084FC),
                ("BLK", blk_s.as_str(), 0x34D399),
                ("IRQ", irq_s.as_str(), 0xFB7185),
            ];
            for (gi, rows) in [&left_rows, &right_rows].iter().enumerate() {
                let gx = x + pad + gi * (group_w + gap);
                c.fill_rounded_rect(gx, cy0, group_w, group_h, 9, 0x080F20, 150);
                c.stroke_rounded_rect(gx, cy0, group_w, group_h, 9, 0xFFFFFF, 18);
                let rh = group_h / 3;
                for (ri, &(lbl, val, col)) in rows.iter().enumerate() {
                    let ry = cy0 + ri * rh;
                    let ty = ry + rh.saturating_sub(8) / 2;
                    c.draw_text_clipped(gx + 9, ty, 38, lbl, 0x94A3B8, 1);
                    let val_w = text_width(val);
                    let vx = if group_w > val_w + 52 {
                        gx + group_w - 9 - val_w
                    } else {
                        gx + 46
                    };
                    c.draw_text_clipped(vx, ty, (gx + group_w).saturating_sub(vx + 6), val, col, 1);
                    if ri < 2 {
                        c.blend_rect(gx + 9, ry + rh, group_w.saturating_sub(18), 1, 0xFFFFFF, 20);
                    }
                }
            }
        }
        let cy = cy0 + group_h + 10;
        if cy + 32 <= y + h {
            let hp = heap_percent(view);
            let mut hlbl = FixedBuf::<32>::new();
            let _ = write!(hlbl, "Heap {}% \u{00B7} VFS {} files", hp, view.vfs_files);
            c.draw_text_clipped(x + pad, cy, inner_w, hlbl.as_str(), 0xCBD5E1, 1);
            c.draw_meter_bar(x + pad, cy + 12, inner_w, 8, hp.max(1), 0x38BDF8, 0x818CF8);
        }
        if cy + 58 <= y + h {
            let net_pct = if view.virtio_net_mac.is_some() { 100 } else { 15 };
            let blk_pct = if view.virtio_blk_sectors > 0 { 100 } else { 15 };
            let io_pct = (net_pct + blk_pct) / 2;
            c.draw_text_clipped(x + pad, cy + 28, inner_w, "VirtIO-MMIO Pipeline", 0xCBD5E1, 1);
            c.draw_meter_bar(x + pad, cy + 40, inner_w, 8, io_pct, 0x10B981, 0x34D399);
        }
        // Lower Apple Inset Grouped kernel capability summary when ample vertical room exists
        let cap_y = cy + 62;
        let cap_h = (y + h).saturating_sub(cap_y + pad);
        if cap_h >= 66 {
            let box_h = cap_h.min(82);
            c.fill_rounded_rect(x + pad, cap_y, inner_w, box_h, 9, 0x080F20, 146);
            c.stroke_rounded_rect(x + pad, cap_y, inner_w, box_h, 9, 0xFFFFFF, 18);
            let rh = box_h / 3;
            let mut arch_v = FixedBuf::<28>::new();
            let _ = write!(
                arch_v,
                "AArch64 EL{} \u{00B7} {}",
                view.el,
                crate::ui::cpu_short_name(view.midr)
            );
            let mut bus_v = FixedBuf::<28>::new();
            let _ = write!(
                bus_v,
                "GPU 2D \u{00B7} {}s Blk \u{00B7} {}",
                view.virtio_blk_sectors,
                if view.virtio_net_mac.is_some() { "Net" } else { "Off" }
            );
            let mut vfs_v = FixedBuf::<24>::new();
            let _ = write!(vfs_v, "{} entries mounted", view.vfs_files);
            let cap_rows: [(&str, &str, u32); 3] = [
                ("Architecture", arch_v.as_str(), 0x7DD3FC),
                ("VirtIO Bus", bus_v.as_str(), 0x34D399),
                ("Root VFS", vfs_v.as_str(), 0xFBBF24),
            ];
            for (ri, &(lbl, val, col)) in cap_rows.iter().enumerate() {
                let ry = cap_y + ri * rh;
                let ty = ry + rh.saturating_sub(8) / 2;
                c.draw_text_clipped(x + pad + 10, ty, 110, lbl, 0x94A3B8, 1);
                let vw = text_width(val);
                let vx = (x + pad + inner_w).saturating_sub(10 + vw);
                c.draw_text_clipped(vx, ty, vw + 4, val, col, 1);
                if ri < 2 {
                    c.blend_rect(x + pad + 10, ry + rh, inner_w.saturating_sub(20), 1, 0xFFFFFF, 20);
                }
            }
        }
    } else {
        let cards: [(&str, &str, u32); 6] = [
            ("CPU", el_s.as_str(), 0x38BDF8),
            ("MIDR", midr_s.as_str(), 0xC084FC),
            ("HEAP", heap_s.as_str(), 0xFBBF24),
            ("BLK", blk_s.as_str(), 0x34D399),
            ("NET", mac_s.as_str(), 0x60A5FA),
            ("IRQ", irq_s.as_str(), 0xFB7185),
        ];
        let avail_h = (y + h).saturating_sub(cy0 + 6);
        let vis_rows = (avail_h / row_h).clamp(1, cards.len());
        let group_h = vis_rows * row_h;
        c.fill_rounded_rect(x + pad, cy0, inner_w, group_h, 9, 0x080F20, 150);
        c.stroke_rounded_rect(x + pad, cy0, inner_w, group_h, 9, 0xFFFFFF, 18);
        for (ri, &(lbl, val, col)) in cards[..vis_rows].iter().enumerate() {
            let ry = cy0 + ri * row_h;
            let ty = ry + row_h.saturating_sub(8) / 2;
            c.draw_text_clipped(x + pad + 8, ty, 38, lbl, 0x94A3B8, 1);
            let val_w = text_width(val);
            let vx = if inner_w > val_w + 52 {
                x + pad + inner_w - 8 - val_w
            } else {
                x + pad + 44
            };
            c.draw_text_clipped(vx, ty, (x + pad + inner_w).saturating_sub(vx + 6), val, col, 1);
            if ri + 1 < vis_rows {
                c.blend_rect(x + pad + 8, ry + row_h, inner_w.saturating_sub(16), 1, 0xFFFFFF, 20);
            }
        }
    }
}

fn draw_terminal_pane(
    c: &mut Canvas<'_>,
    x: usize,
    y: usize,
    w: usize,
    h: usize,
    view: &ArmShellView<'_>,
    framed: bool,
) {
    if w < 48 || h < 36 {
        return;
    }
    if framed {
        c.fill_rounded_rect(x, y, w, h, 9, 0x060B16, 212);
        c.stroke_rounded_rect(x, y, w, h, 9, 0xFFFFFF, 22);
    }

    // Subtle terminal sub-header (no harsh nested cyan frame!)
    let hdr_h = 18usize.min(h / 4).max(14);
    let hdr_y = if framed { y + 2 } else { y };
    if framed {
        c.blend_rect(x + 8, hdr_y + hdr_h, w.saturating_sub(16), 1, 0xFFFFFF, 20);
    } else {
        c.blend_rect(x + 8, hdr_y + hdr_h, w.saturating_sub(16), 1, 0xFFFFFF, 22);
    }
    c.draw_text_semibold_clipped(
        x + 10,
        hdr_y + (hdr_h.saturating_sub(8)) / 2,
        w.saturating_sub(20),
        "wsh-arm64",
        0x7DD3FC,
    );

    let body_y = hdr_y + hdr_h + 6;
    let body_h = (y + h).saturating_sub(body_y + 6);
    let line_h = 11usize;
    let max_lines = body_h / line_h;
    if max_lines == 0 {
        return;
    }

    let content_slots = max_lines.saturating_sub(1);
    let total = view.terminal_lines.len();
    let start = total.saturating_sub(content_slots);
    let mut ly = body_y;
    for &line in &view.terminal_lines[start..] {
        let col = if line.starts_with("[wmos") {
            0x4ADE80
        } else if line.starts_with("ERR") || line.starts_with("WARN") {
            0xFB7185
        } else {
            0xE2E8F0
        };
        c.draw_text_clipped(x + 10, ly, w.saturating_sub(20), line, col, 1);
        ly += line_h;
    }

    // Active prompt line + sleek rounded cursor block
    let prompt = "wmos-arm64> ";
    c.draw_text_clipped(x + 10, ly, w.saturating_sub(24), prompt, 0x38BDF8, 1);
    let cursor_x = x + 10 + prompt.len() * 8;
    if cursor_x + 7 < x + w {
        c.fill_rounded_rect(cursor_x, ly, 6, 8, 1, 0x4ADE80, 235);
    }
}

fn draw_files_pane(c: &mut Canvas<'_>, x: usize, y: usize, w: usize, h: usize, view: &ArmShellView<'_>) {
    if w < 56 || h < 44 {
        return;
    }
    let pad = 10usize.min(w / 14).max(6);
    let inner_w = w.saturating_sub(pad * 2);

    let mut vfs_entries = [crate::vfs::VfsEntrySummary::empty(); 8];
    let vfs_count = crate::vfs::list_entries_copy(&mut vfs_entries);
    let live_files = crate::vfs::file_count();
    let display_count = if live_files > 0 { live_files } else { view.vfs_files };

    let mut hdr = FixedBuf::<40>::new();
    let _ = write!(hdr, "Storage & VFS ({} files)", display_count);
    c.draw_text_semibold_clipped(x + pad, y + pad, inner_w, hdr.as_str(), 0xFFFFFF);

    let mut blk_name = FixedBuf::<28>::new();
    let _ = write!(blk_name, "/dev/vda ({}s)", view.virtio_blk_sectors);
    let mut blk_sz = FixedBuf::<14>::new();
    let _ = write!(blk_sz, "{} KiB", view.virtio_blk_sectors / 2);

    let row_h = if h >= 170 { 22 } else { 17 };
    let list_y = y + pad + 16;
    let avail_h = (y + h).saturating_sub(list_y + 6);
    let col_hdr_h = if avail_h >= row_h + 18 { 16usize } else { 0usize };
    let body_avail = avail_h.saturating_sub(col_hdr_h);
    let max_rows = (body_avail / row_h).min(1 + vfs_count);
    if max_rows == 0 {
        return;
    }

    // Single Apple Inset Grouped translucent file list with Sequoia column header & zebra shading
    let list_h = col_hdr_h + max_rows * row_h;
    c.fill_rounded_rect(x + pad, list_y, inner_w, list_h, 9, 0x080F20, 152);
    c.stroke_rounded_rect(x + pad, list_y, inner_w, list_h, 9, 0xFFFFFF, 18);

    // Clean column header bar (NAME / SIZE) matching x86_64 Sequoia Finder
    if col_hdr_h > 0 {
        c.blend_rect(x + pad + 2, list_y + 1, inner_w.saturating_sub(4), col_hdr_h - 1, 0x1E293B, 130);
        c.blend_rect(x + pad + 2, list_y + col_hdr_h, inner_w.saturating_sub(4), 1, 0xFFFFFF, 26);
        let hty = list_y + col_hdr_h.saturating_sub(8) / 2;
        if inner_w >= 140 {
            c.draw_text_clipped(x + pad + 8, hty, 28, "KIND", 0x64748B, 1);
            c.draw_text_clipped(x + pad + 40, hty, inner_w.saturating_sub(88), "NAME", 0x94A3B8, 1);
            let sz_hdr_x = x + pad + inner_w.saturating_sub(40);
            c.draw_text_clipped(sz_hdr_x, hty, 36, "SIZE", 0x94A3B8, 1);
        } else {
            c.draw_text_clipped(x + pad + 8, hty, inner_w.saturating_sub(52), "NAME", 0x94A3B8, 1);
            let sz_hdr_x = x + pad + inner_w.saturating_sub(40);
            c.draw_text_clipped(sz_hdr_x, hty, 36, "SIZE", 0x94A3B8, 1);
        }
    }

    let rows_y0 = list_y + col_hdr_h;

    // Row 0: Live VirtIO-Blk volume summary
    let ty0 = rows_y0 + row_h.saturating_sub(8) / 2;
    c.fill_rounded_rect(x + pad + 6, rows_y0 + 3, 28, row_h.saturating_sub(6), 4, 0x34D399, 52);
    c.draw_text_clipped(x + pad + 8, ty0, 26, "VOL", 0x34D399, 1);
    let blk_sz_str = blk_sz.as_str();
    let blk_sz_w = blk_sz_str.len() * 8;
    if inner_w > 58 + blk_sz_w {
        let sz_x = x + pad + inner_w - 8 - blk_sz_w;
        let name_w = sz_x.saturating_sub(x + pad + 44);
        c.draw_text_clipped(x + pad + 40, ty0, name_w, blk_name.as_str(), 0xE2E8F0, 1);
        c.draw_text_clipped(sz_x, ty0, blk_sz_w + 4, blk_sz_str, 0x94A3B8, 1);
    } else {
        c.draw_text_clipped(x + pad + 40, ty0, inner_w.saturating_sub(48), blk_name.as_str(), 0xE2E8F0, 1);
    }
    if max_rows > 1 {
        c.blend_rect(x + pad + 8, rows_y0 + row_h, inner_w.saturating_sub(16), 1, 0xFFFFFF, 18);
    }

    // Live VFS rows populated directly from `crate::vfs` with alternating inset shading
    for (idx, entry) in vfs_entries[..vfs_count].iter().enumerate() {
        let row_idx = idx + 1;
        if row_idx >= max_rows {
            break;
        }
        let ry = rows_y0 + row_idx * row_h;
        if row_idx % 2 == 1 {
            let shade_h = if row_idx + 1 == max_rows {
                row_h.saturating_sub(2)
            } else {
                row_h
            };
            c.blend_rect(x + pad + 2, ry, inner_w.saturating_sub(4), shade_h, 0xFFFFFF, 11);
        }

        let path = entry.path_str();
        let (tag, col) = if entry.is_proc {
            ("PRC", 0xC084FC)
        } else if path.starts_with("/etc/") {
            ("CFG", 0xFBBF24)
        } else if path.starts_with("/tmp/") {
            ("TMP", 0x38BDF8)
        } else {
            ("TXT", 0x60A5FA)
        };

        let mut sz_buf = FixedBuf::<12>::new();
        if entry.size >= 1024 {
            let _ = write!(sz_buf, "{} KiB", entry.size / 1024);
        } else {
            let _ = write!(sz_buf, "{} B", entry.size);
        }
        let sz_str = sz_buf.as_str();
        let sz_w = sz_str.len() * 8;

        let ty = ry + row_h.saturating_sub(8) / 2;
        c.fill_rounded_rect(x + pad + 6, ry + 3, 28, row_h.saturating_sub(6), 4, col, 50);
        c.draw_text_clipped(x + pad + 8, ty, 26, tag, col, 1);

        if inner_w > 58 + sz_w {
            let sz_x = x + pad + inner_w - 8 - sz_w;
            let path_w = sz_x.saturating_sub(x + pad + 44);
            c.draw_text_clipped(x + pad + 40, ty, path_w, path, 0xE2E8F0, 1);
            c.draw_text_clipped(sz_x, ty, sz_w + 4, sz_str, 0x94A3B8, 1);
        } else {
            c.draw_text_clipped(x + pad + 40, ty, inner_w.saturating_sub(48), path, 0xE2E8F0, 1);
        }

        if row_idx + 1 < max_rows {
            c.blend_rect(x + pad + 8, ry + row_h, inner_w.saturating_sub(16), 1, 0xFFFFFF, 18);
        }
    }
}

fn draw_sysmon_pane(c: &mut Canvas<'_>, x: usize, y: usize, w: usize, h: usize, view: &ArmShellView<'_>) {
    if w < 56 || h < 44 {
        return;
    }
    let pad = 10usize.min(w / 14).max(6);
    let inner_w = w.saturating_sub(pad * 2);
    let y_limit = y + h.saturating_sub(pad);

    // 1. Crisp Apple-style Segmented Mini-Header (`CPU · MEM · BUS`) with zero overlap
    let mut cy = y + pad;
    let inline_seg = inner_w >= 216;
    if inline_seg {
        let seg_w = 114usize;
        let seg_x = x + pad + inner_w.saturating_sub(seg_w);
        let title_max = seg_x.saturating_sub(x + pad + 8);
        let mut hdr = FixedBuf::<32>::new();
        let _ = write!(hdr, "Activity \u{00B7} EL{}", view.el);
        c.draw_text_semibold_clipped(x + pad, cy + 4, title_max, hdr.as_str(), 0xFFFFFF);

        c.fill_rounded_rect(seg_x, cy, seg_w, 16, 6, 0x0B1426, 200);
        c.stroke_rounded_rect(seg_x, cy, seg_w, 16, 6, 0xFFFFFF, 26);
        let sw = seg_w / 3;
        c.fill_rounded_rect(seg_x + 2, cy + 2, sw.saturating_sub(3), 12, 4, 0x2563EB, 210);
        c.draw_text_clipped(seg_x + 7, cy + 4, sw.saturating_sub(6), "CPU", 0xFFFFFF, 1);
        c.draw_text_clipped(seg_x + sw + 7, cy + 4, sw.saturating_sub(6), "MEM", 0xCBD5E1, 1);
        c.draw_text_clipped(seg_x + sw * 2 + 7, cy + 4, sw.saturating_sub(6), "BUS", 0xCBD5E1, 1);
        cy += 21;
    } else {
        let mut hdr = FixedBuf::<28>::new();
        let _ = write!(hdr, "SysMon \u{00B7} EL{}", view.el);
        c.draw_text_semibold_clipped(x + pad, cy, inner_w, hdr.as_str(), 0xFFFFFF);
        cy += 12;
        if cy + 15 <= y_limit {
            let seg_w = inner_w.min(120);
            c.fill_rounded_rect(x + pad, cy, seg_w, 14, 5, 0x0B1426, 195);
            c.stroke_rounded_rect(x + pad, cy, seg_w, 14, 5, 0xFFFFFF, 24);
            let sw = seg_w / 3;
            c.fill_rounded_rect(x + pad + 2, cy + 2, sw.saturating_sub(3), 10, 3, 0x2563EB, 205);
            c.draw_text_clipped(x + pad + 5, cy + 3, sw.saturating_sub(4), "CPU", 0xFFFFFF, 1);
            c.draw_text_clipped(x + pad + sw + 5, cy + 3, sw.saturating_sub(4), "MEM", 0xCBD5E1, 1);
            c.draw_text_clipped(x + pad + sw * 2 + 5, cy + 3, sw.saturating_sub(4), "BUS", 0xCBD5E1, 1);
            cy += 18;
        }
    }

    // 2. Real Kernel Task / Memory / VirtIO Telemetry Inset Grouped Card
    let hp = heap_percent(view);
    let mut mac_s = FixedBuf::<24>::new();
    format_mac(view.virtio_net_mac, &mut mac_s);

    let mut cpu_v = FixedBuf::<32>::new();
    let _ = write!(
        cpu_v,
        "{} {}MHz",
        crate::ui::cpu_short_name(view.midr),
        view.timer_mhz
    );
    let mut irq_v = FixedBuf::<16>::new();
    let _ = write!(irq_v, "{} irq", view.irq_ticks);

    let mut mem_v = FixedBuf::<28>::new();
    let _ = write!(mem_v, "{}/{}K ({}%)", view.heap_used_kib, view.heap_total_kib, hp);

    let mut bus_v = FixedBuf::<32>::new();
    if inner_w >= 230 {
        let _ = write!(
            bus_v,
            "BLK {}s \u{00B7} NET {}",
            view.virtio_blk_sectors,
            mac_s.as_str()
        );
    } else {
        let _ = write!(
            bus_v,
            "BLK {}s \u{00B7} {}",
            view.virtio_blk_sectors,
            if view.virtio_net_mac.is_some() { "NET UP" } else { "NET OFF" }
        );
    }
    let mut vfs_v = FixedBuf::<14>::new();
    let _ = write!(vfs_v, "{} files", view.vfs_files);

    let rem_total = y_limit.saturating_sub(cy);
    let row_h = if rem_total >= 136 { 22usize } else { 16usize };
    let show_rows = if rem_total >= row_h * 3 + 34 {
        3usize
    } else if rem_total >= row_h * 2 + 28 {
        2usize
    } else if rem_total >= row_h + 6 {
        1usize
    } else {
        0usize
    };

    if show_rows > 0 {
        let card_h = show_rows * row_h;
        c.fill_rounded_rect(x + pad, cy, inner_w, card_h, 9, 0x080F20, 154);
        c.stroke_rounded_rect(x + pad, cy, inner_w, card_h, 9, 0xFFFFFF, 18);

        let rows: [(&str, u32, &str, &str); 3] = [
            ("CPU", 0x38BDF8, cpu_v.as_str(), irq_v.as_str()),
            ("MEM", 0xA855F7, mem_v.as_str(), ""),
            ("BUS", 0x34D399, bus_v.as_str(), vfs_v.as_str()),
        ];

        for (ri, &(tag, col, val, right_val)) in rows[..show_rows].iter().enumerate() {
            let ry = cy + ri * row_h;
            if ri % 2 == 1 {
                let sh = if ri + 1 == show_rows { row_h.saturating_sub(2) } else { row_h };
                c.blend_rect(x + pad + 2, ry, inner_w.saturating_sub(4), sh, 0xFFFFFF, 9);
            }
            let ty = ry + row_h.saturating_sub(8) / 2;
            c.fill_rounded_rect(x + pad + 6, ry + 3, 28, row_h.saturating_sub(6), 4, col, 48);
            c.draw_text_clipped(x + pad + 8, ty, 26, tag, col, 1);

            if ri == 1 && inner_w >= 196 {
                let bar_w = (inner_w / 3).clamp(48, 96);
                let bx = x + pad + inner_w.saturating_sub(bar_w + 8);
                let val_w = bx.saturating_sub(x + pad + 44);
                c.draw_text_clipped(x + pad + 40, ty, val_w, val, 0xE2E8F0, 1);
                c.draw_meter_bar(bx, ry + row_h.saturating_sub(6) / 2, bar_w, 6, hp.max(1), 0xA855F7, 0xF472B6);
            } else if !right_val.is_empty() && inner_w >= 176 {
                let rw = text_width(right_val);
                let rx = x + pad + inner_w.saturating_sub(rw + 8);
                let val_w = rx.saturating_sub(x + pad + 44);
                c.draw_text_clipped(x + pad + 40, ty, val_w, val, 0xE2E8F0, 1);
                c.draw_text_clipped(rx, ty, rw + 4, right_val, 0x94A3B8, 1);
            } else {
                c.draw_text_clipped(x + pad + 40, ty, inner_w.saturating_sub(48), val, 0xE2E8F0, 1);
            }

            if ri + 1 < show_rows {
                c.blend_rect(x + pad + 8, ry + row_h, inner_w.saturating_sub(16), 1, 0xFFFFFF, 18);
            }
        }
        cy += card_h + 7;
    }

    // 3. Live Rolling Activity Bars Chart (header + quartile gridlines + gradient bars + top caps)
    let chart_h = y_limit.saturating_sub(cy);
    if chart_h >= 22 && inner_w >= 48 {
        c.fill_rounded_rect(x + pad, cy, inner_w, chart_h, 9, 0x080F20, 165);
        c.stroke_rounded_rect(x + pad, cy, inner_w, chart_h, 9, 0xFFFFFF, 18);

        let top_pad = if chart_h >= 66 {
            c.draw_text_clipped(
                x + pad + 10,
                cy + 7,
                inner_w.saturating_sub(20),
                "LIVE ACTIVITY \u{00B7} CPU & IRQ",
                0x94A3B8,
                1,
            );
            c.blend_rect(x + pad + 10, cy + 18, inner_w.saturating_sub(20), 1, 0xFFFFFF, 18);
            23usize
        } else {
            5usize
        };
        let plot_y = cy + top_pad;
        let plot_h = chart_h.saturating_sub(top_pad + 6).max(8);

        if plot_h >= 42 {
            for q in 1..=3usize {
                let gy = plot_y + (plot_h * q) / 4;
                c.blend_rect(x + pad + 8, gy, inner_w.saturating_sub(16), 1, 0xFFFFFF, 14);
            }
        }

        let bars = (inner_w / 10).clamp(6, 24);
        let bw = (inner_w.saturating_sub(18) / bars).saturating_sub(3).max(2);
        let step_x = bw + 3;
        let total_bars_w = bars * bw + (bars.saturating_sub(1)) * 3;
        let start_x = x + pad + inner_w.saturating_sub(total_bars_w) / 2;
        let seed = view
            .irq_ticks
            .wrapping_add(view.uptime_ms / 17)
            .wrapping_add((hp as u64).wrapping_mul(3))
            .wrapping_add(13);
        for i in 0..bars {
            let phase = (seed.wrapping_mul(31).wrapping_add((i as u64).wrapping_mul(17))) % 71;
            let pct = (18 + phase as usize).min(94);
            let bh = ((plot_h * pct) / 100).max(4);
            let bx = start_x + i * step_x;
            let by = plot_y + plot_h - bh;
            let top_col = lerp_color(0x38BDF8, 0x34D399, i, bars.saturating_sub(1).max(1));
            let bot_col = lerp_color(0x0C4A6E, 0x065F46, i, bars.saturating_sub(1).max(1));
            c.fill_rounded_rect_vgrad(bx, by, bw, bh, 2, top_col, bot_col);
            if bh >= 6 {
                c.blend_rect(bx, by, bw, 2, 0xFFFFFF, 72);
            }
        }
    }
}

fn is_hash_comment_path(path: &str) -> bool {
    path.starts_with("/etc/")
        || path.ends_with(".conf")
        || path.ends_with(".sh")
        || path.ends_with(".ini")
        || path.ends_with(".toml")
        || path.ends_with(".py")
}

fn path_basename(path: &str) -> &str {
    match path.rfind('/') {
        Some(idx) if idx + 1 < path.len() => &path[idx + 1..],
        _ => path,
    }
}

fn draw_syntax_line(
    c: &mut Canvas<'_>,
    x: usize,
    y: usize,
    max_w: usize,
    raw_line: &str,
    path: &str,
) -> usize {
    if max_w < 8 {
        return 0;
    }
    let mut clean = FixedBuf::<96>::new();
    for ch in raw_line.chars() {
        if ch == '\r' {
            continue;
        }
        if ch == '\t' {
            let _ = clean.write_str("  ");
        } else {
            let _ = clean.write_char(ch);
        }
    }
    let s = clean.as_str();
    let trimmed = s.trim_start();
    let rendered_w = text_width(s).min(max_w);

    if trimmed.starts_with("//") {
        c.draw_text_clipped(x, y, max_w, s, 0x4ADE80, 1);
        return rendered_w;
    }
    let is_md_heading = trimmed.starts_with("# ")
        || trimmed.starts_with("## ")
        || trimmed.starts_with("### ")
        || trimmed.starts_with("#### ");
    if is_md_heading && !is_hash_comment_path(path) {
        c.draw_text_semibold_clipped(x, y, max_w, s, 0x60A5FA);
        return rendered_w;
    }
    if trimmed.starts_with('#') {
        c.draw_text_clipped(x, y, max_w, s, 0x4ADE80, 1);
        return rendered_w;
    }

    if let Some(eq_pos) = s.find('=') {
        let key_part = &s[..eq_pos];
        let key_trim = key_part.trim();
        let valid_key = !key_trim.is_empty()
            && !key_trim.contains(' ')
            && key_trim
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-' || b == b'.');
        if valid_key {
            let val_part = &s[eq_pos + 1..];
            c.draw_text_clipped(x, y, max_w, key_part, 0x38BDF8, 1);
            let kw = text_width(key_part);
            if kw < max_w {
                c.draw_text_clipped(x + kw, y, max_w.saturating_sub(kw), "=", 0x94A3B8, 1);
            }
            let eq_end = kw + 8;
            if eq_end < max_w {
                let val_col = if val_part.starts_with('"') || val_part.starts_with('\'') {
                    0xFDE68A
                } else {
                    0xF1F5F9
                };
                c.draw_text_clipped(x + eq_end, y, max_w.saturating_sub(eq_end), val_part, val_col, 1);
            }
            return rendered_w;
        }
    }

    c.draw_text_clipped(x, y, max_w, s, 0xF1F5F9, 1);
    rendered_w
}

fn draw_editor_pane(
    c: &mut Canvas<'_>,
    x: usize,
    y: usize,
    w: usize,
    h: usize,
    _view: &ArmShellView<'_>,
) {
    if w < 56 || h < 44 {
        return;
    }
    let pad = 8usize.min(w / 16).max(4);
    let ix = x + pad;
    let iy = y + pad;
    let iw = w.saturating_sub(pad * 2);
    let ih = h.saturating_sub(pad * 2);
    if iw < 44 || ih < 36 {
        return;
    }

    let _guard = EditorGuard::acquire();
    let st = unsafe { &mut *EDITOR_STATE.as_ptr() };
    st.ensure_initialized();
    let path = st.path_str();
    let text = st.text_str();
    let dirty = st.dirty;
    let total_lines = st.line_count();
    let active_line = st.cursor_line.clamp(1, total_lines);
    let byte_len = st.len;

    // Translucent Apple Liquid Glass editor surface
    c.fill_rounded_rect(ix, iy, iw, ih, 9, 0x070D1B, 188);
    c.stroke_rounded_rect(ix, iy, iw, ih, 9, 0xFFFFFF, 22);

    // 1. Top Liquid Glass Toolbar: filename pill + dirty dot + [LN] / [Save] badges
    let tb_h = if ih >= 160 { 24usize } else { 19usize };
    c.blend_rect(ix + 1, iy + 1, iw.saturating_sub(2), tb_h.saturating_sub(1), 0x1E293B, 132);
    c.blend_rect(ix + 1, iy + tb_h, iw.saturating_sub(2), 1, 0xFFFFFF, 24);

    let badge_h = tb_h.saturating_sub(6).clamp(11, 16);
    let badge_y = iy + tb_h.saturating_sub(badge_h) / 2;
    let badge_ty = badge_y + badge_h.saturating_sub(8) / 2;

    let pill_max_w = if iw >= 184 {
        let save_w = 42usize;
        let ln_w = 28usize;
        let save_x = ix + iw - 6 - save_w;
        let ln_x = save_x - 5 - ln_w;
        // [Save] mini badge
        let (save_bg, save_bg_a, save_bd, save_fg) = if dirty {
            (0x2563EB, 195u8, 0x93C5FD, 0xFFFFFF)
        } else {
            (0x0F172A, 168u8, 0xFFFFFF, 0xCBD5E1)
        };
        c.fill_rounded_rect(save_x, badge_y, save_w, badge_h, 5, save_bg, save_bg_a);
        c.stroke_rounded_rect(save_x, badge_y, save_w, badge_h, 5, save_bd, if dirty { 76 } else { 32 });
        c.draw_text_clipped(save_x + 5, badge_ty, save_w.saturating_sub(8), "Save", save_fg, 1);

        // [LN] mini badge
        c.fill_rounded_rect(ln_x, badge_y, ln_w, badge_h, 5, 0x1D4ED8, 118);
        c.stroke_rounded_rect(ln_x, badge_y, ln_w, badge_h, 5, 0x93C5FD, 54);
        c.draw_text_clipped(ln_x + 6, badge_ty, ln_w.saturating_sub(8), "LN", 0xBFDBFE, 1);

        ln_x.saturating_sub(ix + 11)
    } else if iw >= 112 {
        let ln_w = 26usize;
        let ln_x = ix + iw - 6 - ln_w;
        c.fill_rounded_rect(ln_x, badge_y, ln_w, badge_h, 5, 0x1D4ED8, 118);
        c.stroke_rounded_rect(ln_x, badge_y, ln_w, badge_h, 5, 0x93C5FD, 54);
        c.draw_text_clipped(ln_x + 5, badge_ty, ln_w.saturating_sub(8), "LN", 0xBFDBFE, 1);
        ln_x.saturating_sub(ix + 10)
    } else {
        iw.saturating_sub(12)
    };

    if pill_max_w >= 24 {
        let dot_w = if dirty { 11usize } else { 0usize };
        let display_name = if text_width(path) + 14 + dot_w <= pill_max_w {
            path
        } else {
            path_basename(path)
        };
        let pill_w = (text_width(display_name) + 14 + dot_w).min(pill_max_w).max(24);
        c.fill_rounded_rect(ix + 6, badge_y, pill_w, badge_h, badge_h / 2, 0x0B1528, 200);
        c.stroke_rounded_rect(ix + 6, badge_y, pill_w, badge_h, badge_h / 2, 0xFFFFFF, 32);
        let mut name_x = ix + 13;
        if dirty && pill_w >= 28 {
            let dot_cx = ((ix + 13) as i64) * 16 + 8;
            let dot_cy = ((badge_y as i64) * 16) + ((badge_h as i64) * 8);
            c.fill_circle_aa(dot_cx, dot_cy, 52, 0xF59E0B, 92);
            c.fill_circle_aa(dot_cx, dot_cy, 34, 0xFBBF24, 255);
            name_x = ix + 21;
        }
        let name_max = (ix + 6 + pill_w).saturating_sub(name_x + 5);
        c.draw_text_semibold_clipped(name_x, badge_ty, name_max, display_name, 0xF8FAFC);
    }

    // 2. Bottom Status Bar: `Ln X · Y lines · Z bytes · UTF-8 · LF`
    let sb_h = if ih >= 112 { 18usize } else { 14usize };
    let sb_y = iy + ih.saturating_sub(sb_h);
    c.blend_rect(ix + 1, sb_y, iw.saturating_sub(2), 1, 0xFFFFFF, 22);
    c.blend_rect(ix + 1, sb_y + 1, iw.saturating_sub(2), sb_h.saturating_sub(2), 0x0B1325, 168);

    let mut status_full = FixedBuf::<64>::new();
    let _ = write!(
        status_full,
        "Ln {} \u{00B7} {} lines \u{00B7} {} bytes \u{00B7} UTF-8 \u{00B7} LF",
        active_line, total_lines, byte_len
    );
    let mut status_mid = FixedBuf::<48>::new();
    let _ = write!(
        status_mid,
        "Ln {} \u{00B7} {}L \u{00B7} {}B \u{00B7} UTF-8 \u{00B7} LF",
        active_line, total_lines, byte_len
    );
    let mut status_min = FixedBuf::<32>::new();
    let _ = write!(status_min, "Ln {} \u{00B7} {}L \u{00B7} {}B", active_line, total_lines, byte_len);

    let avail_status_w = iw.saturating_sub(14);
    let status_str = if text_width(status_full.as_str()) <= avail_status_w {
        status_full.as_str()
    } else if text_width(status_mid.as_str()) <= avail_status_w {
        status_mid.as_str()
    } else {
        status_min.as_str()
    };
    let sb_ty = sb_y + sb_h.saturating_sub(8) / 2;
    c.draw_text_clipped(ix + 8, sb_ty, avail_status_w, status_str, 0x94A3B8, 1);

    // 3. Line-Number Gutter + Syntax-Colored Editor Body
    let body_y = iy + tb_h + 1;
    let body_h = sb_y.saturating_sub(body_y);
    if body_h < 14 {
        return;
    }

    let gutter_w = if iw >= 148 { 30usize } else { 24usize };
    c.blend_rect(ix + 1, body_y, gutter_w, body_h, 0x040812, 122);
    c.blend_rect(ix + 1 + gutter_w, body_y, 1, body_h, 0xFFFFFF, 18);

    let line_h = if body_h >= 140 { 13usize } else { 11usize };
    let top_pad = 4usize;
    let max_vis = body_h.saturating_sub(top_pad + 2) / line_h;
    if max_vis == 0 {
        return;
    }
    let scroll_top = active_line.saturating_sub(max_vis);
    let text_x = ix + 1 + gutter_w + 7;
    let text_w = (ix + iw).saturating_sub(text_x + 6);

    if text.is_empty() {
        let ry = body_y + top_pad;
        let ty = ry + line_h.saturating_sub(8) / 2;
        c.blend_rect(ix + 1, ry, iw.saturating_sub(2), line_h, 0x3B82F6, 36);
        c.fill_rect(ix + 1, ry + 1, 2, line_h.saturating_sub(2), 0x60A5FA);
        c.draw_text_clipped(ix + 6, ty, gutter_w.saturating_sub(6), "01", 0x93C5FD, 1);
        c.fill_rounded_rect(text_x, ty, 2, 8, 1, 0x38BDF8, 240);
        c.draw_text_clipped(text_x + 6, ty, text_w.saturating_sub(6), "// Empty buffer", 0x64748B, 1);
        return;
    }

    for (slot, line_text) in text.lines().skip(scroll_top).take(max_vis).enumerate() {
        let line_no = scroll_top + slot + 1;
        let ry = body_y + top_pad + slot * line_h;
        let ty = ry + line_h.saturating_sub(8) / 2;
        let is_active = line_no == active_line;

        if is_active {
            c.blend_rect(ix + 1, ry, iw.saturating_sub(2), line_h, 0x3B82F6, 36);
            c.fill_rect(ix + 1, ry + 1, 2, line_h.saturating_sub(2), 0x60A5FA);
        }

        let mut ln_buf = FixedBuf::<8>::new();
        let _ = write!(ln_buf, "{:02}", line_no);
        let ln_col = if is_active { 0x93C5FD } else { 0x64748B };
        c.draw_text_clipped(ix + 6, ty, gutter_w.saturating_sub(6), ln_buf.as_str(), ln_col, 1);

        let drawn_w = draw_syntax_line(c, text_x, ty, text_w, line_text, path);
        if is_active {
            let caret_x = text_x + drawn_w + 1;
            if caret_x + 2 < ix + iw.saturating_sub(3) {
                c.fill_rounded_rect(caret_x, ty, 2, 8, 1, 0x38BDF8, 240);
            }
        }
    }
}

fn draw_active_app_content(
    c: &mut Canvas<'_>,
    x: usize,
    y: usize,
    w: usize,
    h: usize,
    app: ArmActiveApp,
    view: &ArmShellView<'_>,
) {
    match app {
        ArmActiveApp::Overview => draw_overview_pane(c, x, y, w, h, view),
        ArmActiveApp::Terminal => draw_terminal_pane(c, x, y, w, h, view, true),
        ArmActiveApp::Files => draw_files_pane(c, x, y, w, h, view),
        ArmActiveApp::SystemMonitor => draw_sysmon_pane(c, x, y, w, h, view),
        ArmActiveApp::TextEditor => draw_editor_pane(c, x, y, w, h, view),
    }
}

fn render_desktop_layout(c: &mut Canvas<'_>, view: &ArmShellView<'_>) {
    let w = c.w;
    let h = c.h;

    // 1. Frosted Liquid Glass macOS Top Menu Bar (deepened tint for crisp star-free contrast)
    let bar_h = (h / 19).clamp(18, 24);
    c.draw_glass_panel(0, 0, w, bar_h, 0, 0x080F1E, 180, false, 0);
    c.blend_rect(0, bar_h.saturating_sub(1), w, 1, 0xFFFFFF, 28);

    if bar_h >= 20 {
        crate::ui::draw_apple_glyph_slice(c.fb, c.stride, c.h, 10, bar_h.saturating_sub(10) / 2, 0xF8FAFC);
    } else {
        c.fill_circle_aa(11 * 16 + 8, (bar_h as i64) * 8, 48, 0xF8FAFC, 240);
    }

    let mut left_txt = FixedBuf::<40>::new();
    let _ = write!(left_txt, "WMOS {}", view.version);
    let left_y = bar_h.saturating_sub(8) / 2;
    c.draw_text_semibold_clipped(24, left_y, w / 2, left_txt.as_str(), 0xFFFFFF);
    let app_x = 24 + text_width(left_txt.as_str()) + 14;
    if app_x + 48 < w / 2 + 40 {
        c.draw_text_clipped(app_x, left_y, w / 2, app_name(view.active_app), 0xCBD5E1, 1);
    }

    let mut up_s = FixedBuf::<16>::new();
    format_uptime(view.uptime_ms, &mut up_s);
    let mut right_txt = FixedBuf::<32>::new();
    let _ = write!(right_txt, "EL{} {}MHz \u{00B7} {}", view.el, view.timer_mhz, up_s.as_str());
    let rw = text_width(right_txt.as_str());
    if w > rw + 40 {
        let rx = w - rw - 32;
        c.draw_text_clipped(rx, left_y, rw + 4, right_txt.as_str(), 0xE2E8F0, 1);
        draw_battery_icon(c, w - 24, left_y);
    }

    // 2. Floating Dock Geometry (reserve space at bottom)
    let dock_h = (h / 9).clamp(30, 52);
    let dock_margin = (h / 42).clamp(4, 10);
    let dock_y = h.saturating_sub(dock_h + dock_margin);

    // 3. Multi-Pane Frosted Liquid Glass Workspace Window
    let pad_x = (w / 24).clamp(6, 26);
    let win_x = pad_x;
    let win_y = bar_h + (h / 34).clamp(4, 14);
    let win_w = w.saturating_sub(pad_x * 2);
    let win_h = dock_y.saturating_sub(win_y + 10);

    if win_w >= 80 && win_h >= 60 {
        let wr = 14usize.min(win_w / 10).min(win_h / 10).max(4);
        let shadow_sp = if win_w >= 400 { 12 } else { 6 };
        c.draw_outer_shadow(win_x, win_y, win_w, win_h, wr, false, shadow_sp, 5, 98);
        c.draw_glass_panel(win_x, win_y, win_w, win_h, wr, 0x0C1324, 174, true, 22);
        if win_x > 0 && win_y > 0 {
            c.stroke_rounded_rect(win_x - 1, win_y - 1, win_w + 2, win_h + 2, wr + 1, 0x02050C, 110);
        }

        // Clipped titlebar wash strictly inside WR rounded corners (FIXES corner-bleed bug!)
        let tb_h = (win_h / 11).clamp(18, 28);
        for ly in 1..tb_h {
            let py = win_y + ly;
            if py >= c.h {
                break;
            }
            for lx in 1..win_w.saturating_sub(1) {
                let cov = if ly < wr {
                    rounded_rect_coverage(lx, ly, win_w, win_h, wr)
                } else {
                    255
                };
                if cov > 0 {
                    let eff_a = ((16u32 * cov as u32 + 127) / 255) as u8;
                    c.blend_px(win_x + lx, py, 0xFFFFFF, eff_a);
                }
            }
        }
        c.blend_rect(win_x + 1, win_y + tb_h, win_w.saturating_sub(2), 1, 0xFFFFFF, 24);

        // Glossy rimmed traffic lights (r=4 on full Desktop, r=3 on compact selftest)
        let tl_r = if win_w >= 400 { 4 } else { 3 };
        let tl_step = if win_w >= 400 { 15 } else { 11 };
        let tl_x = win_x + if win_w >= 400 { 16 } else { 12 };
        let tcy = win_y + tb_h / 2;
        crate::ui::draw_traffic_lights_slice(c.fb, c.stride, c.h, tl_x, tcy, tl_step, tl_r);

        let mut wtitle = FixedBuf::<48>::new();
        let _ = write!(wtitle, "WMOS Desktop \u{2014} {}", app_name(view.active_app));
        let title_str = wtitle.as_str();
        let min_title_x = tl_x + tl_step * 2 + tl_r + 12;
        let centered_x = win_x + win_w.saturating_sub(text_width(title_str)) / 2;
        let title_x = centered_x.max(min_title_x);
        c.draw_text_semibold_clipped(
            title_x,
            win_y + tb_h.saturating_sub(8) / 2,
            (win_x + win_w).saturating_sub(title_x + 10),
            title_str,
            0xF8FAFC,
        );

        let body_y = win_y + tb_h + 1;
        let body_h = win_h.saturating_sub(tb_h + 2);

        // Sidebar clipped strictly inside bottom-left WR rounded corner (zero corner bleed)
        if win_w >= 260 {
            let sb_w = (win_w * 25 / 100).clamp(84, 144);
            for sy in 0..body_h {
                let ly = tb_h + 1 + sy;
                let py = win_y + ly;
                if py >= c.h {
                    break;
                }
                for sx in 1..=sb_w {
                    let cov = if ly + wr >= win_h {
                        rounded_rect_coverage(sx, ly, win_w, win_h, wr)
                    } else {
                        255
                    };
                    if cov > 0 {
                        let eff_a = ((92u32 * cov as u32 + 127) / 255) as u8;
                        c.blend_px(win_x + sx, py, 0x060B18, eff_a);
                    }
                }
            }
            c.blend_rect(win_x + 1 + sb_w, body_y, 1, body_h, 0xFFFFFF, 22);

            let nav_items = [
                (ArmActiveApp::Overview, "Overview"),
                (ArmActiveApp::Terminal, "Terminal"),
                (ArmActiveApp::Files, "Files"),
                (ArmActiveApp::SystemMonitor, "SysMon"),
                (ArmActiveApp::TextEditor, "Editor"),
            ];
            let show_hw_footer = body_h >= 140;
            let (item_h, item_step, nav_start_pad) = if body_h >= 184 {
                (20usize, 24usize, 8usize)
            } else {
                (17usize, 20usize, 6usize)
            };
            let nav_limit = if show_hw_footer {
                body_y + body_h.saturating_sub(36)
            } else {
                body_y + body_h
            };
            let mut ny = body_y + nav_start_pad;
            for &(app, label) in &nav_items {
                if ny + item_h > nav_limit {
                    break;
                }
                let is_act = view.active_app == app;
                if is_act {
                    c.fill_rounded_rect(win_x + 8, ny, sb_w.saturating_sub(14), item_h, 6, 0x2563EB, 185);
                    c.stroke_rounded_rect(win_x + 8, ny, sb_w.saturating_sub(14), item_h, 6, 0x93C5FD, 56);
                }
                c.draw_text_clipped(
                    win_x + 16,
                    ny + item_h.saturating_sub(8) / 2,
                    sb_w.saturating_sub(24),
                    label,
                    if is_act { 0xFFFFFF } else { 0xCBD5E1 },
                    1,
                );
                ny += item_step;
            }

            // Sidebar bottom subtle hardware status indicators
            if show_hw_footer {
                let by = body_y + body_h - 32;
                let mut blk_tag = FixedBuf::<20>::new();
                let _ = write!(blk_tag, "BLK {}s", view.virtio_blk_sectors);
                c.fill_circle_aa(((win_x + 13) as i64) * 16 + 8, ((by + 4) as i64) * 16, 32, 0x34D399, 255);
                c.draw_text_clipped(win_x + 20, by, sb_w.saturating_sub(24), blk_tag.as_str(), 0xCBD5E1, 1);
                let (net_col, net_tag) = if view.virtio_net_mac.is_some() {
                    (0x38BDF8, "NET UP")
                } else {
                    (0x94A3B8, "NET OFF")
                };
                c.fill_circle_aa(((win_x + 13) as i64) * 16 + 8, ((by + 17) as i64) * 16, 32, net_col, 255);
                c.draw_text_clipped(win_x + 20, by + 13, sb_w.saturating_sub(24), net_tag, 0xCBD5E1, 1);
            }

            let main_x = win_x + sb_w + 3;
            let main_w = win_w.saturating_sub(sb_w + 5);
            draw_active_app_content(c, main_x, body_y, main_w, body_h, view.active_app, view);
        } else {
            draw_active_app_content(c, win_x + 2, body_y, win_w.saturating_sub(4), body_h, view.active_app, view);
        }
    }

    // 4. Floating Bottom Liquid Glass Dock (5 `n=4` squircle icons + glowing active dot)
    let apps = [
        ArmActiveApp::Overview,
        ArmActiveApp::Terminal,
        ArmActiveApp::Files,
        ArmActiveApp::SystemMonitor,
        ArmActiveApp::TextEditor,
    ];
    let icon_sz = (dock_h.saturating_sub(14)).clamp(16, 36);
    let icon_gap = (icon_sz / 3).max(8);
    let dock_w = (apps.len() * icon_sz + (apps.len() - 1) * icon_gap + 28).min(w.saturating_sub(12));
    let dock_x = w.saturating_sub(dock_w) / 2;
    let dock_r = (dock_h / 3).clamp(10, 18);

    c.draw_outer_shadow(dock_x, dock_y, dock_w, dock_h, dock_r, false, 8, 4, 82);
    c.draw_glass_panel(dock_x, dock_y, dock_w, dock_h, dock_r, 0x121A30, 134, true, 24);

    let total_icons_w = apps.len() * icon_sz + (apps.len() - 1) * icon_gap;
    let ix0 = dock_x + dock_w.saturating_sub(total_icons_w) / 2;
    let iy = dock_y + (dock_h.saturating_sub(icon_sz + 8)) / 2;
    let dot_cy_q4 = ((dock_y + dock_h.saturating_sub(6)) as i64) * 16 + 8;
    for (i, &app) in apps.iter().enumerate() {
        let ix = ix0 + i * (icon_sz + icon_gap);
        let is_act = view.active_app == app;
        draw_app_icon(c, ix, iy, icon_sz, app, is_act);
        if is_act {
            let cx_q4 = ((ix + icon_sz / 2) as i64) * 16;
            c.fill_circle_aa(cx_q4, dot_cy_q4, 36, 0xFFFFFF, 72);
            c.fill_circle_aa(cx_q4, dot_cy_q4, 22, 0xFFFFFF, 245);
        }
    }
}

fn draw_multitask_dots(c: &mut Canvas<'_>, cx: usize, cy: usize) {
    for &dx in &[-5isize, 0isize, 5isize] {
        let px = (cx as isize + dx).max(0) as i64;
        c.fill_circle_aa(px * 16 + 8, (cy as i64) * 16 + 8, 22, 0xE2E8F0, 185);
    }
}

fn render_tablet_layout(c: &mut Canvas<'_>, view: &ArmShellView<'_>) {
    let w = c.w;
    let h = c.h;

    // 1. iPadOS Frosted Top Status Bar (deepened tint for crisp star-free contrast) + subtle hairline
    let bar_h = (h / 20).clamp(16, 22);
    c.draw_glass_panel(0, 0, w, bar_h, 0, 0x070E1F, 180, false, 0);
    c.blend_rect(0, bar_h.saturating_sub(1), w, 1, 0xFFFFFF, 28);

    let mut up_s = FixedBuf::<16>::new();
    format_uptime(view.uptime_ms, &mut up_s);
    let mut left_s = FixedBuf::<32>::new();
    let _ = write!(left_s, "{} \u{00B7} iPadOS {}", up_s.as_str(), view.version);
    c.draw_text_semibold_clipped(12, bar_h.saturating_sub(8) / 2, w / 2, left_s.as_str(), 0xF8FAFC);

    if w > 120 {
        draw_signal_bars(c, w - 44, bar_h.saturating_sub(8) / 2, view.virtio_net_mac.is_some());
        draw_battery_icon(c, w - 26, bar_h.saturating_sub(8) / 2);
    }

    // 2. iPadOS Split View Workspace: borderless concentric frosted panes + multitasking pills
    let dock_h = (h / 9).clamp(30, 50);
    let home_h = 12usize;
    let pad = (w / 36).clamp(6, 14);
    let split_y = bar_h + 8;
    let split_h = h.saturating_sub(split_y + dock_h + home_h + 14);
    let split_gap = 12usize;

    if w >= 120 && split_h >= 48 {
        let usable_w = w.saturating_sub(pad * 2 + split_gap);
        let left_w = usable_w / 2;
        let right_w = usable_w.saturating_sub(left_w);
        let left_x = pad;
        let right_x = pad + left_w + split_gap;
        let pane_r = if w >= 420 { 14 } else { 10 };

        // Left Split Pane: borderless concentric Liquid Glass Terminal (zero nested cyan frame!)
        c.draw_outer_shadow(left_x, split_y, left_w, split_h, pane_r, false, 8, 4, 86);
        c.draw_glass_panel(left_x, split_y, left_w, split_h, pane_r, 0x080E1C, 198, true, 20);
        draw_multitask_dots(c, left_x + left_w / 2, split_y + 7);
        draw_terminal_pane(
            c,
            left_x + 4,
            split_y + 13,
            left_w.saturating_sub(8),
            split_h.saturating_sub(17),
            view,
            false,
        );

        // Center Split-View Drag Handle Pill
        let div_x = pad + left_w + (split_gap / 2).saturating_sub(2);
        let div_h = (split_h / 6).clamp(18, 42);
        let div_y = split_y + split_h.saturating_sub(div_h) / 2;
        c.fill_rounded_rect(div_x, div_y, 4, div_h, 2, 0xE2E8F0, 195);

        // Right Split Pane: matching concentric Liquid Glass Files / SysMon / Overview / Editor
        let right_app = match view.active_app {
            ArmActiveApp::Files => ArmActiveApp::Files,
            ArmActiveApp::Overview => ArmActiveApp::Overview,
            ArmActiveApp::TextEditor => ArmActiveApp::TextEditor,
            ArmActiveApp::Terminal | ArmActiveApp::SystemMonitor => ArmActiveApp::SystemMonitor,
        };
        c.draw_outer_shadow(right_x, split_y, right_w, split_h, pane_r, false, 8, 4, 86);
        c.draw_glass_panel(right_x, split_y, right_w, split_h, pane_r, 0x0C152A, 180, true, 20);
        draw_multitask_dots(c, right_x + right_w / 2, split_y + 7);
        draw_active_app_content(
            c,
            right_x + 4,
            split_y + 13,
            right_w.saturating_sub(8),
            split_h.saturating_sub(17),
            right_app,
            view,
        );
    }

    // 3. Floating Frosted iPadOS Dock + active indicator + clear Home Indicator separation
    let dock_y = h.saturating_sub(dock_h + home_h + 4);
    let apps = [
        ArmActiveApp::Overview,
        ArmActiveApp::Terminal,
        ArmActiveApp::Files,
        ArmActiveApp::SystemMonitor,
        ArmActiveApp::TextEditor,
    ];
    let icon_sz = (dock_h.saturating_sub(14)).clamp(16, 34);
    let icon_gap = (icon_sz / 3).max(8);
    let dock_w = (apps.len() * icon_sz + (apps.len() - 1) * icon_gap + 30).min(w.saturating_sub(16));
    let dock_x = w.saturating_sub(dock_w) / 2;
    let dock_r = (dock_h / 3).clamp(10, 16);

    c.draw_outer_shadow(dock_x, dock_y, dock_w, dock_h, dock_r, false, 8, 4, 80);
    c.draw_glass_panel(dock_x, dock_y, dock_w, dock_h, dock_r, 0x121C34, 140, true, 24);

    let total_w = apps.len() * icon_sz + (apps.len() - 1) * icon_gap;
    let ix0 = dock_x + dock_w.saturating_sub(total_w) / 2;
    let iy = dock_y + (dock_h.saturating_sub(icon_sz + 8)) / 2;
    let dot_cy_q4 = ((dock_y + dock_h.saturating_sub(6)) as i64) * 16 + 8;
    for (i, &app) in apps.iter().enumerate() {
        let ix = ix0 + i * (icon_sz + icon_gap);
        let is_act = view.active_app == app;
        draw_app_icon(c, ix, iy, icon_sz, app, is_act);
        if is_act {
            let cx_q4 = ((ix + icon_sz / 2) as i64) * 16;
            c.fill_circle_aa(cx_q4, dot_cy_q4, 36, 0xFFFFFF, 72);
            c.fill_circle_aa(cx_q4, dot_cy_q4, 22, 0xFFFFFF, 245);
        }
    }

    let hi_w = (w / 4).clamp(52, 136);
    c.fill_rounded_rect(w.saturating_sub(hi_w) / 2, h.saturating_sub(7), hi_w, 3, 1, 0xF8FAFC, 225);
}

fn render_phone_layout(c: &mut Canvas<'_>, view: &ArmShellView<'_>) {
    let w = c.w;
    let h = c.h;

    // Determine phone screen rectangle:
    // - Portrait (w <= h): full-bleed edge-to-edge iOS OLED viewport
    // - Landscape (w > h): centered sleek Titanium iPhone chassis with side buttons & inner display lip
    let (px, py, pw, ph, framed) = if w <= h {
        (0usize, 0usize, w, h, false)
    } else {
        let target_h = h.saturating_sub(14).max(h / 2).max(1);
        let max_w = w.saturating_sub(24).max(1);
        let min_w = 152usize.min(max_w);
        let target_w = ((target_h * 56) / 100).clamp(min_w, max_w);
        let ox = w.saturating_sub(target_w) / 2;
        let oy = h.saturating_sub(target_h) / 2;
        (ox, oy, target_w, target_h, true)
    };

    let (sx, sy, sw, sh) = if framed {
        let outer_r = (pw / 8).clamp(16, 28);
        let bezel = if pw >= 210 { 6 } else { 4 };
        let lip = if pw >= 210 { 3 } else { 2 };

        // Side Titanium hardware buttons (Action + Volume Up/Down on left, Power on right) with machined metallic edge
        let btn_w = 3usize;
        if px >= btn_w + 1 && px + pw + btn_w < w {
            let act_y = py + (ph * 17) / 100;
            let act_h = (ph * 4 / 100).max(8);
            let vol1_y = py + (ph * 25) / 100;
            let vol2_y = py + (ph * 36) / 100;
            let vol_h = (ph * 8 / 100).max(14);
            let pwr_y = py + (ph * 28) / 100;
            let pwr_h = (ph * 12 / 100).max(20);

            c.fill_rounded_rect(px - btn_w, act_y, btn_w + 1, act_h, 1, 0x64748B, 255);
            c.blend_rect(px - btn_w, act_y + 1, 1, act_h.saturating_sub(2), 0xE2E8F0, 145);

            c.fill_rounded_rect(px - btn_w, vol1_y, btn_w + 1, vol_h, 1, 0x7A8799, 255);
            c.blend_rect(px - btn_w, vol1_y + 1, 1, vol_h.saturating_sub(2), 0xE2E8F0, 160);

            c.fill_rounded_rect(px - btn_w, vol2_y, btn_w + 1, vol_h, 1, 0x64748B, 255);
            c.blend_rect(px - btn_w, vol2_y + 1, 1, vol_h.saturating_sub(2), 0xE2E8F0, 145);

            c.fill_rounded_rect(px + pw - 1, pwr_y, btn_w + 1, pwr_h, 1, 0x7A8799, 255);
            c.blend_rect(px + pw + btn_w - 1, pwr_y + 1, 1, pwr_h.saturating_sub(2), 0xE2E8F0, 160);
        }

        // Soft multi-layer outer shadow behind Titanium chassis
        c.draw_outer_shadow(px, py, pw, ph, outer_r, false, 14, 7, 118);

        // Hollow brushed Titanium bezel + crisp pitch-black #000000 inner display lip
        // Preserves the live Milky Way studio wallpaper inside the rounded OLED viewport!
        let ix = px + bezel;
        let iy = py + bezel;
        let iw = pw.saturating_sub(bezel * 2);
        let ih = ph.saturating_sub(bezel * 2);
        let ir = outer_r.saturating_sub(bezel).max(10);
        let lip_off = bezel.saturating_sub(lip);
        let lip_w = pw.saturating_sub(lip_off * 2);
        let lip_h = ph.saturating_sub(lip_off * 2);
        let lip_r = outer_r.saturating_sub(lip_off).max(12);
        let den_h = ph.saturating_sub(1).max(1);
        let y_end = py.saturating_add(ph).min(c.h);
        let x_end = px.saturating_add(pw).min(c.w);

        for fy in py..y_end {
            let ly = fy - py;
            let frame_col = lerp_color(0x94A3B8, 0x3D4859, ly, den_h);
            for fx in px..x_end {
                let lx = fx - px;
                let out_cov = rounded_rect_coverage(lx, ly, pw, ph, outer_r);
                if out_cov == 0 {
                    continue;
                }
                let screen_cov = if lx >= bezel && ly >= bezel && lx < bezel + iw && ly < bezel + ih {
                    rounded_rect_coverage(lx - bezel, ly - bezel, iw, ih, ir)
                } else {
                    0
                };
                if screen_cov == 255 {
                    continue;
                }
                let lip_cov = if lx >= lip_off && ly >= lip_off && lx < lip_off + lip_w && ly < lip_off + lip_h {
                    rounded_rect_coverage(lx - lip_off, ly - lip_off, lip_w, lip_h, lip_r)
                } else {
                    0
                };
                let shell_col = blend_pixel(frame_col, 0x000000, lip_cov);
                let shell_a = ((out_cov as u32 * (255 - screen_cov as u32) + 127) / 255) as u8;
                c.blend_px(fx, fy, shell_col, shell_a);
            }
        }
        c.stroke_rounded_rect(px, py, pw, ph, outer_r, 0xE2E8F0, 68);
        // Subtle OLED depth tint over interior studio wallpaper for iOS contrast
        c.fill_rounded_rect(ix, iy, iw, ih, ir, 0x091026, 48);

        // Subtle ambient side label on wide landscape scanouts
        if px >= 104 {
            c.draw_text_semibold_clipped(16, (h / 2).saturating_sub(14), px.saturating_sub(24), "WMOS iOS", 0xF1F5F9);
            c.draw_text_clipped(16, h / 2 + 2, px.saturating_sub(24), "ARM64 Mode", 0x94A3B8, 1);
        }

        (ix, iy, iw, ih)
    } else {
        (px, py, pw, ph)
    };

    let pad = (sw / 16).clamp(6, 12);
    let inner_w = sw.saturating_sub(pad * 2);

    // 1. iOS Status Bar + Borderless Pitch-Black #000000 Dynamic Island (zero grey border!)
    let status_y = sy + 7;
    let island_w = (sw * 38 / 100).clamp(52, 100).min(sw.saturating_sub(16));
    let island_h = (sh / 24).clamp(13, 18);
    let island_x = sx + sw.saturating_sub(island_w) / 2;

    c.fill_rounded_rect(island_x, status_y, island_w, island_h, island_h / 2, 0x000000, 255);
    let idot_y_q4 = ((status_y as i64) * 16) + ((island_h as i64) * 8);
    // Subtle live activity indicator dot + 3-bar mini waveform on left of Dynamic Island
    c.fill_circle_aa(((island_x + 8) as i64) * 16 + 8, idot_y_q4, 30, 0x34D399, 255);
    if island_w >= 64 {
        let wy_mid = status_y + island_h / 2;
        for (bi, &bh) in [4usize, 7, 5].iter().enumerate() {
            c.fill_rounded_rect(
                island_x + 15 + bi * 3,
                wy_mid.saturating_sub(bh / 2),
                2,
                bh,
                1,
                0x38BDF8,
                220,
            );
        }
    }
    // Optical TrueDepth front camera lens reflection on right inside Dynamic Island
    let cam_x_q4 = ((island_x + island_w.saturating_sub(9)) as i64) * 16 + 8;
    c.fill_circle_aa(cam_x_q4, idot_y_q4, 42, 0x111827, 255);
    c.fill_circle_aa(cam_x_q4 - 8, idot_y_q4 - 8, 16, 0x38BDF8, 170);

    let mut up_s = FixedBuf::<16>::new();
    format_uptime(view.uptime_ms, &mut up_s);
    if island_x > sx + pad + 26 {
        c.draw_text_semibold_clipped(
            sx + pad,
            status_y + island_h.saturating_sub(8) / 2,
            island_x.saturating_sub(sx + pad + 2),
            up_s.as_str(),
            0xF8FAFC,
        );
    }
    if sx + sw > island_x + island_w + pad + 20 {
        draw_battery_icon(c, sx + sw - pad - 18, status_y + island_h.saturating_sub(8) / 2);
    }

    // 2. Reserve bottom 4-icon Frosted iOS Dock + Home Indicator
    let home_h = 11usize;
    let dock_h = (sh / 8).clamp(32, 50);
    let dock_y = sy + sh.saturating_sub(dock_h + home_h + 4);

    // Reserve sleek 4-icon SpringBoard app grid row above the frosted Dock when height permits
    let show_springboard = sh >= 240 && inner_w >= 110;
    let sb_icon_sz = (inner_w.saturating_sub(30) / 4).clamp(18, 36);
    let sb_row_h = if show_springboard {
        sb_icon_sz + if sh >= 340 { 16 } else { 6 }
    } else {
        0
    };
    let sb_y = dock_y.saturating_sub(sb_row_h + if show_springboard { 10 } else { 0 });

    let content_y = status_y + island_h + 10;
    let cards_bottom = if show_springboard { sb_y.saturating_sub(8) } else { dock_y.saturating_sub(8) };
    let content_h = cards_bottom.saturating_sub(content_y);

    // 3. Consumer-Grade Clock/Status & Live Activity Liquid Glass Cards
    if inner_w >= 80 && content_h >= 56 {
        // Card 1: Frosted Glass Clock & Silicon Status Widget
        let c1_h = (content_h * 44 / 100).clamp(44, 86).min(content_h);
        c.draw_outer_shadow(sx + pad, content_y, inner_w, c1_h, 14, false, 6, 3, 70);
        c.draw_glass_panel(sx + pad, content_y, inner_w, c1_h, 14, 0x101A34, 152, true, 24);

        let mut h_line = FixedBuf::<28>::new();
        let _ = write!(h_line, "WMOS {}", view.version);
        if c1_h >= 68 && inner_w >= 140 {
            c.draw_text_clipped(sx + pad + 10, content_y + 10, inner_w.saturating_sub(20), up_s.as_str(), 0xFFFFFF, 2);
            c.draw_text_semibold_clipped(
                sx + pad + 10,
                content_y + 32,
                inner_w.saturating_sub(20),
                h_line.as_str(),
                0xE2E8F0,
            );
            let mut sub_line = FixedBuf::<28>::new();
            let _ = write!(sub_line, "EL{} \u{00B7} {} MHz \u{00B7} {} irq", view.el, view.timer_mhz, view.irq_ticks);
            c.draw_text_clipped(sx + pad + 10, content_y + 46, inner_w.saturating_sub(20), sub_line.as_str(), 0x7DD3FC, 1);
            c.draw_meter_bar(
                sx + pad + 10,
                content_y + c1_h.saturating_sub(14),
                inner_w.saturating_sub(20),
                6,
                heap_percent(view).max(1),
                0x38BDF8,
                0xA855F7,
            );
        } else {
            let mut compact_h = FixedBuf::<28>::new();
            let _ = write!(compact_h, "WMOS {} EL{}", view.version, view.el);
            c.draw_text_semibold_clipped(sx + pad + 8, content_y + 8, inner_w.saturating_sub(16), compact_h.as_str(), 0xFFFFFF);
            let mut sub_line = FixedBuf::<28>::new();
            let _ = write!(sub_line, "{}MHz \u{00B7} IRQ {}", view.timer_mhz, view.irq_ticks);
            if c1_h >= 34 {
                c.draw_text_clipped(sx + pad + 8, content_y + 21, inner_w.saturating_sub(16), sub_line.as_str(), 0x7DD3FC, 1);
            }
            if c1_h >= 46 {
                c.draw_meter_bar(
                    sx + pad + 8,
                    content_y + c1_h.saturating_sub(12),
                    inner_w.saturating_sub(16),
                    6,
                    heap_percent(view).max(1),
                    0x38BDF8,
                    0xA855F7,
                );
            }
        }

        // Card 2: Dual Frosted Live Activity Tiles (Storage & Network)
        let c2_y = content_y + c1_h + 8;
        let rem_h = cards_bottom.saturating_sub(c2_y);
        if rem_h >= 36 {
            let c2_h = (rem_h * 48 / 100).clamp(36, 62).min(rem_h);
            let tile_gap = 8usize;
            let tile_w = inner_w.saturating_sub(tile_gap) / 2;

            // Left Live Activity tile: Storage
            c.draw_glass_panel(sx + pad, c2_y, tile_w, c2_h, 12, 0x0E1F34, 154, true, 22);
            c.fill_circle_aa(((sx + pad + 10) as i64) * 16 + 8, ((c2_y + 11) as i64) * 16, 30, 0x34D399, 255);
            c.draw_text_clipped(sx + pad + 17, c2_y + 7, tile_w.saturating_sub(22), "Storage", 0x94A3B8, 1);
            let mut blk_v = FixedBuf::<16>::new();
            let _ = write!(blk_v, "{}s", view.virtio_blk_sectors);
            c.draw_text_semibold_clipped(sx + pad + 8, c2_y + 21, tile_w.saturating_sub(14), blk_v.as_str(), 0xF8FAFC);
            if c2_h >= 46 {
                let mut blk_sub = FixedBuf::<16>::new();
                let _ = write!(blk_sub, "{}K \u{00B7} {}f", view.virtio_blk_sectors / 2, view.vfs_files);
                c.draw_text_clipped(sx + pad + 8, c2_y + 35, tile_w.saturating_sub(14), blk_sub.as_str(), 0x94A3B8, 1);
            }

            // Right Live Activity tile: Network
            let tx2 = sx + pad + tile_w + tile_gap;
            c.draw_glass_panel(tx2, c2_y, tile_w, c2_h, 12, 0x161838, 154, true, 22);
            let (nc, nv, nsub) = if view.virtio_net_mac.is_some() {
                (0x38BDF8, "LINK UP", "VirtIO-Net")
            } else {
                (0x94A3B8, "OFFLINE", "No Link")
            };
            c.fill_circle_aa(((tx2 + 10) as i64) * 16 + 8, ((c2_y + 11) as i64) * 16, 30, nc, 255);
            c.draw_text_clipped(tx2 + 17, c2_y + 7, tile_w.saturating_sub(22), "Net", 0x94A3B8, 1);
            c.draw_text_semibold_clipped(tx2 + 8, c2_y + 21, tile_w.saturating_sub(14), nv, 0xF8FAFC);
            if c2_h >= 46 {
                c.draw_text_clipped(tx2 + 8, c2_y + 35, tile_w.saturating_sub(14), nsub, 0x94A3B8, 1);
            }

            // Card 3: Active App Live Activity Card when vertical room allows
            let c3_y = c2_y + c2_h + 8;
            let c3_h = cards_bottom.saturating_sub(c3_y);
            if c3_h >= 34 {
                c.draw_glass_panel(sx + pad, c3_y, inner_w, c3_h, 12, 0x0B1328, 162, true, 22);
                let mut a_hdr = FixedBuf::<28>::new();
                let _ = write!(a_hdr, "Live \u{00B7} {}", app_name(view.active_app));
                c.fill_circle_aa(((sx + pad + 11) as i64) * 16 + 8, ((c3_y + 11) as i64) * 16, 30, 0x4ADE80, 255);
                c.draw_text_semibold_clipped(sx + pad + 19, c3_y + 7, inner_w.saturating_sub(26), a_hdr.as_str(), 0xF1F5F9);
                if c3_h >= 48 {
                    c.blend_rect(sx + pad + 10, c3_y + 19, inner_w.saturating_sub(20), 1, 0xFFFFFF, 20);
                }

                let line_y0 = if c3_h >= 48 { c3_y + 25 } else { c3_y + 19 };
                match view.active_app {
                    ArmActiveApp::Terminal => {
                        let avail_l = (c3_y + c3_h).saturating_sub(line_y0 + 6) / 12;
                        let show_n = avail_l.saturating_sub(1).min(view.terminal_lines.len()).max(1);
                        let start = view.terminal_lines.len().saturating_sub(show_n);
                        let mut ly = line_y0;
                        for &line in &view.terminal_lines[start..] {
                            if ly + 9 > c3_y + c3_h {
                                break;
                            }
                            let col = if line.starts_with("[wmos") { 0x4ADE80 } else { 0xCBD5E1 };
                            c.draw_text_clipped(sx + pad + 10, ly, inner_w.saturating_sub(20), line, col, 1);
                            ly += 12;
                        }
                        if ly + 10 <= c3_y + c3_h {
                            c.draw_text_clipped(sx + pad + 10, ly, inner_w.saturating_sub(26), "wmos-arm64> ", 0x38BDF8, 1);
                            let cx = sx + pad + 10 + 12 * 8;
                            if cx + 6 < sx + pad + inner_w - 6 {
                                c.fill_rounded_rect(cx, ly, 5, 8, 1, 0x4ADE80, 235);
                            }
                        }
                    }
                    ArmActiveApp::Files => {
                        c.draw_text_clipped(sx + pad + 10, line_y0, inner_w.saturating_sub(20), "/dev/vda + ramfs", 0x7DD3FC, 1);
                        if line_y0 + 20 <= c3_y + c3_h {
                            c.draw_text_clipped(sx + pad + 10, line_y0 + 13, inner_w.saturating_sub(20), "/proc telemetry live", 0x94A3B8, 1);
                        }
                    }
                    ArmActiveApp::SystemMonitor => {
                        c.draw_text_clipped(sx + pad + 10, line_y0, inner_w.saturating_sub(20), "ARM64 live telemetry", 0x34D399, 1);
                        if line_y0 + 20 <= c3_y + c3_h {
                            let mut t_s = FixedBuf::<28>::new();
                            let _ = write!(t_s, "Heap {}/{}K", view.heap_used_kib, view.heap_total_kib);
                            c.draw_text_clipped(sx + pad + 10, line_y0 + 13, inner_w.saturating_sub(20), t_s.as_str(), 0xCBD5E1, 1);
                        }
                    }
                    ArmActiveApp::Overview => {
                        c.draw_text_clipped(sx + pad + 10, line_y0, inner_w.saturating_sub(20), "SpringBoard active", 0x7DD3FC, 1);
                        if line_y0 + 20 <= c3_y + c3_h {
                            c.draw_text_clipped(sx + pad + 10, line_y0 + 13, inner_w.saturating_sub(20), "AArch64 Liquid Glass", 0x94A3B8, 1);
                        }
                    }
                    ArmActiveApp::TextEditor => {
                        let (ed_path, ed_text, ed_dirty) = editor_snapshot();
                        let mut p_hdr = FixedBuf::<40>::new();
                        let _ = write!(
                            p_hdr,
                            "{}{}",
                            path_basename(ed_path),
                            if ed_dirty { " *" } else { "" }
                        );
                        c.draw_text_clipped(
                            sx + pad + 10,
                            line_y0,
                            inner_w.saturating_sub(20),
                            p_hdr.as_str(),
                            if ed_dirty { 0xFBBF24 } else { 0x7DD3FC },
                            1,
                        );
                        if line_y0 + 20 <= c3_y + c3_h {
                            let mut meta = FixedBuf::<36>::new();
                            let ln_cnt = ed_text.lines().count().max(1);
                            let _ = write!(meta, "{} ln \u{00B7} {} B \u{00B7} UTF-8", ln_cnt, ed_text.len());
                            c.draw_text_clipped(
                                sx + pad + 10,
                                line_y0 + 13,
                                inner_w.saturating_sub(20),
                                meta.as_str(),
                                0xCBD5E1,
                                1,
                            );
                        }
                    }
                }
            }
        }
    }

    // 4. Sleek 4-Icon SpringBoard App Grid Row above the Frosted Dock
    if show_springboard {
        let sb_labels = ["Photos", "Clock", "Notes", "Prefs"];
        let sb_gap = if inner_w > 4 * sb_icon_sz + 8 {
            (inner_w - 4 * sb_icon_sz) / 3
        } else {
            4
        }
        .min(18);
        let sb_total_w = 4 * sb_icon_sz + 3 * sb_gap;
        let sbx0 = sx + pad + inner_w.saturating_sub(sb_total_w) / 2;
        for (i, &lbl) in sb_labels.iter().enumerate() {
            let ix = sbx0 + i * (sb_icon_sz + sb_gap);
            draw_springboard_icon(c, ix, sb_y, sb_icon_sz, i);
            if sh >= 340 {
                let lw = lbl.len() * 8;
                let lx = ix + sb_icon_sz / 2;
                let tx = lx.saturating_sub(lw / 2);
                c.draw_text_clipped(tx, sb_y + sb_icon_sz + 4, lw + 4, lbl, 0xE2E8F0, 1);
            }
        }
    }

    // 5. Frosted Liquid Glass iOS 5-Icon Dock
    let apps = [
        ArmActiveApp::Overview,
        ArmActiveApp::Terminal,
        ArmActiveApp::Files,
        ArmActiveApp::SystemMonitor,
        ArmActiveApp::TextEditor,
    ];
    let dock_x = sx + pad;
    let dock_w = inner_w;
    let dock_r = (dock_h / 3).clamp(12, 18);
    c.draw_outer_shadow(dock_x, dock_y, dock_w, dock_h, dock_r, false, 6, 3, 72);
    c.draw_glass_panel(dock_x, dock_y, dock_w, dock_h, dock_r, 0x162242, 138, true, 24);

    let max_icon = dock_w.saturating_sub(20) / apps.len();
    let icon_sz = dock_h.saturating_sub(14).min(max_icon).clamp(14, 34);
    let icon_gap = if dock_w > apps.len() * icon_sz + 12 {
        (dock_w - apps.len() * icon_sz - 12) / (apps.len() - 1)
    } else {
        2
    }
    .min(14);
    let total_w = apps.len() * icon_sz + (apps.len() - 1) * icon_gap;
    let ix0 = dock_x + dock_w.saturating_sub(total_w) / 2;
    let iy = dock_y + (dock_h.saturating_sub(icon_sz + 8)) / 2;
    let dot_cy_q4 = ((dock_y + dock_h.saturating_sub(6)) as i64) * 16 + 8;
    for (i, &app) in apps.iter().enumerate() {
        let ix = ix0 + i * (icon_sz + icon_gap);
        let is_act = view.active_app == app;
        draw_app_icon(c, ix, iy, icon_sz, app, is_act);
        if is_act {
            let cx_q4 = ((ix + icon_sz / 2) as i64) * 16;
            c.fill_circle_aa(cx_q4, dot_cy_q4, 24, 0xFFFFFF, 235);
        }
    }

    // 6. Crisp iOS Home Indicator Pill
    let hi_w = (sw * 38 / 100).clamp(38, 108);
    c.fill_rounded_rect(
        sx + sw.saturating_sub(hi_w) / 2,
        sy + sh.saturating_sub(7),
        hi_w,
        3,
        1,
        0xF8FAFC,
        232,
    );
}

/// Renders the unified multi-form-factor ARM64 UI into an arbitrary `w x h` `B8G8R8X8` buffer.
pub fn render_unified_ui(fb: &mut [u32], w: usize, h: usize, view: &ArmShellView<'_>) {
    let mut canvas = Canvas::new(fb, w, h);
    if canvas.w == 0 || canvas.h == 0 {
        return;
    }
    draw_wallpaper(&mut canvas, view.form_factor);
    match view.form_factor {
        ArmFormFactor::Desktop => render_desktop_layout(&mut canvas, view),
        ArmFormFactor::Tablet => render_tablet_layout(&mut canvas, view),
        ArmFormFactor::Phone => render_phone_layout(&mut canvas, view),
    }
}

fn measure_frame_stats(fb: &[u32], w: usize, h: usize) -> (u64, usize, u32) {
    let total = w.saturating_mul(h).min(fb.len());
    if total == 0 {
        return (0, 0, 0);
    }
    let mut hash: u64 = 0xCBF2_9CE4_8422_2325;
    let mut min_luma = 255u32;
    let mut max_luma = 0u32;
    let mut buckets = [0u64; 4]; // 256-bit luminance histogram bitmap

    let mut i = 0usize;
    while i < total {
        let px = fb[i] & 0x00FF_FFFF;
        hash ^= px as u64;
        hash = hash.wrapping_mul(0x0000_0100_0000_01B3);
        let r = (px >> 16) & 0xFF;
        let g = (px >> 8) & 0xFF;
        let b = px & 0xFF;
        let luma = (r * 77 + g * 150 + b * 29) >> 8;
        if luma < min_luma {
            min_luma = luma;
        }
        if luma > max_luma {
            max_luma = luma;
        }
        let bidx = (luma as usize) >> 6;
        let bit = (luma as usize) & 63;
        buckets[bidx] |= 1u64 << bit;
        i += 1;
    }
    let distinct_luma = (buckets[0].count_ones()
        + buckets[1].count_ones()
        + buckets[2].count_ones()
        + buckets[3].count_ones()) as usize;
    (hash, distinct_luma, max_luma.saturating_sub(min_luma))
}

/// Renders Desktop, Tablet, and Phone (both portrait and landscape) across all active apps
/// (including `ArmActiveApp::TextEditor` with live `.bss` buffer ops) into a static `.bss` test
/// buffer, asserting non-blank luminance variance, distinct form-factor outputs, and panic-free
/// bounds handling on degenerate/truncated framebuffers.
pub fn apps_ui_selftest() -> bool {
    EDITOR_SELFTEST_VFS_OK.store(false, Ordering::Relaxed);
    EDITOR_SELFTEST_RENDER_OK.store(false, Ordering::Relaxed);

    let lines: [&str; 4] = [
        "[wmos-arm64] boot ok (v70.0.0)",
        "[wmos-arm64] virtio-blk ok sectors=2048",
        "[wmos-arm64] virtio-net ok mac=52:54:00:12:34:56",
        "ready for unified multi-form UI",
    ];
    let mut view = ArmShellView {
        version: "v70.0.0",
        form_factor: ArmFormFactor::Desktop,
        active_app: ArmActiveApp::Overview,
        el: 1,
        midr: 0x410F_D083,
        timer_mhz: 62,
        uptime_ms: 42_500,
        irq_ticks: 1_280,
        heap_used_kib: 192,
        heap_total_kib: 1024,
        vfs_files: 12,
        virtio_blk_sectors: 2048,
        virtio_net_mac: Some([0x52, 0x54, 0x00, 0x12, 0x34, 0x56]),
        terminal_lines: &lines,
    };

    // 0. Zero-alloc `.bss` TextEditor buffer lifecycle verification
    editor_open_bytes("/etc/os-release", b"NAME=\"WMOS ARM64\"\nARCH=aarch64\n");
    let (p0, t0, d0) = editor_snapshot();
    if p0 != "/etc/os-release" || !t0.contains("ARCH=aarch64") || d0 {
        return false;
    }
    editor_set_text(
        "README.md",
        "# WMOS ARM64 Text Editor Pro\n// Liquid Glass zero-alloc buffer\narch=aarch64",
    );
    let (p1, t1, d1) = editor_snapshot();
    if p1 != "README.md" || !t1.contains("Text Editor Pro") || d1 {
        return false;
    }
    if !editor_append_line("status=selftest_ok") {
        return false;
    }
    let (p2, t2, d2) = editor_snapshot();
    if p2 != "README.md" || !t2.contains("status=selftest_ok") || !d2 {
        return false;
    }
    editor_mark_saved();
    if editor_snapshot().2 {
        return false;
    }
    // Leave dirty indicator active during render check so dirty dot & [Save] highlight are exercised
    if !editor_append_line("// appended line for v70 render verification") {
        return false;
    }
    EDITOR_SELFTEST_VFS_OK.store(true, Ordering::Relaxed);

    let fb = unsafe { &mut *SELFTEST_FB.as_ptr() };

    // 1. Desktop (320x240) across all 5 active apps (including TextEditor)
    let mut desktop_hash = 0u64;
    let mut desktop_editor_hash = 0u64;
    for &app in &[
        ArmActiveApp::Overview,
        ArmActiveApp::Terminal,
        ArmActiveApp::Files,
        ArmActiveApp::SystemMonitor,
        ArmActiveApp::TextEditor,
    ] {
        view.form_factor = ArmFormFactor::Desktop;
        view.active_app = app;
        for px in fb.iter_mut() {
            *px = 0;
        }
        render_unified_ui(fb, 320, 240, &view);
        if !crate::ui::is_wallpaper_cached() {
            return false;
        }
        let (h, distinct, span) = measure_frame_stats(fb, 320, 240);
        if distinct < 24 || span < 120 {
            return false;
        }
        if app == ArmActiveApp::Overview {
            desktop_hash = h;
        } else {
            if h == desktop_hash {
                return false;
            }
            if app == ArmActiveApp::TextEditor {
                desktop_editor_hash = h;
            }
        }
    }

    // 2. Tablet Split View (320x240) with Files & TextEditor
    view.form_factor = ArmFormFactor::Tablet;
    view.active_app = ArmActiveApp::Files;
    for px in fb.iter_mut() {
        *px = 0;
    }
    render_unified_ui(fb, 320, 240, &view);
    let (tablet_hash, tablet_distinct, tablet_span) = measure_frame_stats(fb, 320, 240);
    if tablet_distinct < 24 || tablet_span < 120 || tablet_hash == desktop_hash {
        return false;
    }

    view.form_factor = ArmFormFactor::Tablet;
    view.active_app = ArmActiveApp::TextEditor;
    for px in fb.iter_mut() {
        *px = 0;
    }
    render_unified_ui(fb, 320, 240, &view);
    let (tablet_ed_hash, tablet_ed_distinct, tablet_ed_span) = measure_frame_stats(fb, 320, 240);
    if tablet_ed_distinct < 24
        || tablet_ed_span < 120
        || tablet_ed_hash == tablet_hash
        || tablet_ed_hash == desktop_editor_hash
    {
        return false;
    }

    // 3. Phone Portrait (180x320 = 57,600 <= 76,800 pixels) with Terminal & TextEditor
    view.form_factor = ArmFormFactor::Phone;
    view.active_app = ArmActiveApp::Terminal;
    let portrait_n = 180 * 320;
    for px in fb[..portrait_n].iter_mut() {
        *px = 0;
    }
    render_unified_ui(&mut fb[..portrait_n], 180, 320, &view);
    let (phone_port_hash, phone_port_distinct, phone_port_span) =
        measure_frame_stats(&fb[..portrait_n], 180, 320);
    if phone_port_distinct < 24 || phone_port_span < 120 || phone_port_hash == 0 {
        return false;
    }

    view.form_factor = ArmFormFactor::Phone;
    view.active_app = ArmActiveApp::TextEditor;
    for px in fb[..portrait_n].iter_mut() {
        *px = 0;
    }
    render_unified_ui(&mut fb[..portrait_n], 180, 320, &view);
    let (phone_ed_hash, phone_ed_distinct, phone_ed_span) =
        measure_frame_stats(&fb[..portrait_n], 180, 320);
    if phone_ed_distinct < 24 || phone_ed_span < 120 || phone_ed_hash == phone_port_hash {
        return false;
    }

    // 4. Phone Landscape Framed Mode (320x240) with SystemMonitor & TextEditor
    view.form_factor = ArmFormFactor::Phone;
    view.active_app = ArmActiveApp::SystemMonitor;
    view.virtio_net_mac = None;
    for px in fb.iter_mut() {
        *px = 0;
    }
    render_unified_ui(fb, 320, 240, &view);
    let (phone_land_hash, phone_land_distinct, phone_land_span) = measure_frame_stats(fb, 320, 240);
    if phone_land_distinct < 24
        || phone_land_span < 120
        || phone_land_hash == desktop_hash
        || phone_land_hash == tablet_hash
    {
        return false;
    }

    view.form_factor = ArmFormFactor::Phone;
    view.active_app = ArmActiveApp::TextEditor;
    for px in fb.iter_mut() {
        *px = 0;
    }
    render_unified_ui(fb, 320, 240, &view);
    let (phone_land_ed_hash, phone_land_ed_distinct, phone_land_ed_span) =
        measure_frame_stats(fb, 320, 240);
    if phone_land_ed_distinct < 24
        || phone_land_ed_span < 120
        || phone_land_ed_hash == phone_land_hash
    {
        return false;
    }

    // 5. Degenerate, tiny, & truncated slice boundary safety checks (must never panic)
    render_unified_ui(&mut [], 0, 0, &view);
    render_unified_ui(&mut [], 640, 480, &view);
    render_unified_ui(&mut fb[..256], 16, 16, &view);
    render_unified_ui(&mut fb[..64 * 48], 64, 48, &view);
    render_unified_ui(&mut fb[..100], 640, 480, &view);

    // Restore clean default buffer state after selftest
    editor_set_text(DEFAULT_EDITOR_PATH, DEFAULT_EDITOR_TEXT);
    EDITOR_SELFTEST_RENDER_OK.store(true, Ordering::Relaxed);
    true
}
