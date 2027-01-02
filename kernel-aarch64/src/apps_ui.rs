//! Unified ARM64 Multi-Form-Factor Apple Liquid Glass Desktop / iPadOS Tablet / iOS Phone UI Engine.
//!
//! Pure `#![no_std]`, zero-alloc, pure-integer renderer targeting arbitrary `B8G8R8X8` (`0x00RRGGBB`)
//! linear framebuffers (`fb: &mut [u32]`, `w`, `h`). Adapts dynamically to three form factors:
//! - `Desktop`: Frosted macOS menu bar + multi-pane Liquid Glass workspace (clipped titlebar/sidebar) + squircle Dock
//! - `Tablet`: iPadOS Split View (borderless concentric Terminal + System Monitor / Files) + multitasking pills + Dock
//! - `Phone`: Titanium bezel with side buttons & display lip + borderless Dynamic Island + Live Activity cards + SpringBoard grid + Dock

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::cell::UnsafeCell;
use core::fmt::{self, Write};
use core::sync::atomic::{AtomicBool, AtomicU8, AtomicUsize, Ordering};

use crate::shell_ux::{draw_sf_glyph_slice, draw_top_specular_rim_slice, SfGlyph};
use crate::ui::{
    active_glass_palette, blend_pixel, draw_text_aa, draw_text_aa_shadow, glyph_for, lerp_color,
    rounded_rect_coverage,
};

#[allow(unused_imports)]
pub use wmos_core::unified_suite::{
    preview_writing_tool_transform, QuickLookCategory, QuickLookDescriptor, UnifiedAppCategory,
    UnifiedAppDescriptor, UnifiedAppId, UnifiedDrawCmd, UnifiedFormFactor, UnifiedRect,
    UnifiedSuiteState, WritingToolMode, WritingToolTransform, UNIFIED_APP_COUNT,
};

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
    Calculator,
    Calendar,
    Notes,
    Settings,
    Browser,
    MediaPlayer,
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

// ============================================================================
// Wave 2 (`v92.0.0`) Stateful App Engines (Pure-Integer, Zero-Float, `#![no_std]`)
// ============================================================================

#[inline]
fn copy_utf8_clamped(dst: &mut [u8], src: &str) -> usize {
    let mut n = src.len().min(dst.len());
    while n > 0 && !src.is_char_boundary(n) {
        n -= 1;
    }
    dst[..n].copy_from_slice(&src.as_bytes()[..n]);
    n
}

// --- 1. Calculator: Pure-Integer `i128` 4-Decimal Fixed-Point Engine + 8-Entry Tape ---

const CALC_SCALE: i128 = 10_000;
const CALC_HISTORY_CAP: usize = 8;
const CALC_EXPR_CAP: usize = 48;
const CALC_RES_CAP: usize = 36;

#[derive(Clone, Copy)]
struct CalcTapeEntry {
    expr: [u8; CALC_EXPR_CAP],
    expr_len: usize,
    res: [u8; CALC_RES_CAP],
    res_len: usize,
}

impl CalcTapeEntry {
    const fn empty() -> Self {
        Self {
            expr: [0u8; CALC_EXPR_CAP],
            expr_len: 0,
            res: [0u8; CALC_RES_CAP],
            res_len: 0,
        }
    }

    fn from_pair(expr: &str, res: &str) -> Self {
        let mut entry = Self::empty();
        entry.expr_len = copy_utf8_clamped(&mut entry.expr, expr);
        entry.res_len = copy_utf8_clamped(&mut entry.res, res);
        entry
    }

    fn expr_str(&self) -> &str {
        core::str::from_utf8(&self.expr[..self.expr_len.min(CALC_EXPR_CAP)]).unwrap_or("")
    }

    fn res_str(&self) -> &str {
        core::str::from_utf8(&self.res[..self.res_len.min(CALC_RES_CAP)]).unwrap_or("0")
    }
}

struct CalcState {
    history: [CalcTapeEntry; CALC_HISTORY_CAP],
    count: usize,
    active_expr: [u8; CALC_EXPR_CAP],
    active_expr_len: usize,
    active_res: [u8; CALC_RES_CAP],
    active_res_len: usize,
    initialized: bool,
}

impl CalcState {
    const fn new() -> Self {
        Self {
            history: [CalcTapeEntry::empty(); CALC_HISTORY_CAP],
            count: 0,
            active_expr: [0u8; CALC_EXPR_CAP],
            active_expr_len: 0,
            active_res: [0u8; CALC_RES_CAP],
            active_res_len: 0,
            initialized: false,
        }
    }

    fn push_entry(&mut self, expr: &str, res: &str) {
        let entry = CalcTapeEntry::from_pair(expr, res);
        if self.count < CALC_HISTORY_CAP {
            self.history[self.count] = entry;
            self.count += 1;
        } else {
            for i in 1..CALC_HISTORY_CAP {
                self.history[i - 1] = self.history[i];
            }
            self.history[CALC_HISTORY_CAP - 1] = entry;
        }
        self.active_expr_len = copy_utf8_clamped(&mut self.active_expr, expr);
        self.active_res_len = copy_utf8_clamped(&mut self.active_res, res);
    }

    fn ensure_initialized(&mut self) {
        if !self.initialized {
            self.initialized = true;
            self.push_entry("1024/16", "64");
            self.push_entry("365*24", "8760");
            self.push_entry("(12+8)*5", "100");
        }
    }

    fn active_expr_str(&self) -> &str {
        core::str::from_utf8(&self.active_expr[..self.active_expr_len.min(CALC_EXPR_CAP)])
            .unwrap_or("")
    }

    fn active_res_str(&self) -> &str {
        core::str::from_utf8(&self.active_res[..self.active_res_len.min(CALC_RES_CAP)])
            .unwrap_or("0")
    }
}

static CALC_LOCK: AtomicBool = AtomicBool::new(false);
static CALC_STATE: SelftestBufCell<CalcState> = SelftestBufCell::new(CalcState::new());

struct CalcGuard;

impl CalcGuard {
    fn acquire() -> Self {
        while CALC_LOCK
            .compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            core::hint::spin_loop();
        }
        Self
    }
}

impl Drop for CalcGuard {
    fn drop(&mut self) {
        CALC_LOCK.store(false, Ordering::Release);
    }
}

struct CalcParser<'a> {
    src: &'a [u8],
    pos: usize,
    depth: usize,
}

impl<'a> CalcParser<'a> {
    fn new(expr: &'a str) -> Self {
        Self {
            src: expr.as_bytes(),
            pos: 0,
            depth: 0,
        }
    }

    fn skip_ws(&mut self) {
        while self.pos < self.src.len() && self.src[self.pos].is_ascii_whitespace() {
            self.pos += 1;
        }
    }

    fn peek(&mut self) -> Option<u8> {
        self.skip_ws();
        self.src.get(self.pos).copied()
    }

    /// Consumes a Unicode operator (`×`, `÷`, `−`) if present at `self.pos`.
    fn consume_unicode_op(&mut self) -> Option<u8> {
        self.skip_ws();
        let rest = self.src.get(self.pos..)?;
        if rest.starts_with(&[0xC3, 0x97]) {
            self.pos += 2;
            Some(b'*')
        } else if rest.starts_with(&[0xC3, 0xB7]) {
            self.pos += 2;
            Some(b'/')
        } else if rest.starts_with(&[0xE2, 0x88, 0x92]) {
            self.pos += 3;
            Some(b'-')
        } else {
            None
        }
    }

    fn peek_op(&mut self) -> Option<u8> {
        self.skip_ws();
        let rest = self.src.get(self.pos..)?;
        if rest.starts_with(&[0xC3, 0x97]) {
            return Some(b'*');
        }
        if rest.starts_with(&[0xC3, 0xB7]) {
            return Some(b'/');
        }
        if rest.starts_with(&[0xE2, 0x88, 0x92]) {
            return Some(b'-');
        }
        rest.first().copied()
    }

    fn consume_op(&mut self) -> Option<u8> {
        if let Some(u) = self.consume_unicode_op() {
            return Some(u);
        }
        let b = *self.src.get(self.pos)?;
        self.pos += 1;
        Some(b)
    }

    fn parse_expr(&mut self) -> Result<i128, &'static str> {
        let mut lhs = self.parse_term()?;
        loop {
            match self.peek_op() {
                Some(b'+') => {
                    let _ = self.consume_op();
                    let rhs = self.parse_term()?;
                    lhs = lhs.checked_add(rhs).ok_or("Err: overflow")?;
                }
                Some(b'-') => {
                    let _ = self.consume_op();
                    let rhs = self.parse_term()?;
                    lhs = lhs.checked_sub(rhs).ok_or("Err: overflow")?;
                }
                _ => break,
            }
        }
        Ok(lhs)
    }

    fn parse_term(&mut self) -> Result<i128, &'static str> {
        let mut lhs = self.parse_unary()?;
        loop {
            match self.peek_op() {
                Some(b'*') => {
                    let _ = self.consume_op();
                    let rhs = self.parse_unary()?;
                    lhs = fixed_mul_i128(lhs, rhs)?;
                }
                Some(b'/') => {
                    let _ = self.consume_op();
                    let rhs = self.parse_unary()?;
                    lhs = fixed_div_i128(lhs, rhs)?;
                }
                Some(b'%') => {
                    let _ = self.consume_op();
                    let rhs = self.parse_unary()?;
                    if rhs == 0 {
                        return Err("Err: div/0");
                    }
                    lhs %= rhs;
                }
                _ => break,
            }
        }
        Ok(lhs)
    }

    fn parse_unary(&mut self) -> Result<i128, &'static str> {
        match self.peek_op() {
            Some(b'+') => {
                let _ = self.consume_op();
                self.parse_unary()
            }
            Some(b'-') => {
                let _ = self.consume_op();
                let v = self.parse_unary()?;
                v.checked_neg().ok_or("Err: overflow")
            }
            _ => self.parse_primary(),
        }
    }

    fn parse_primary(&mut self) -> Result<i128, &'static str> {
        match self.peek() {
            Some(b'(') => {
                if self.depth >= 32 {
                    return Err("Err: depth");
                }
                self.pos += 1;
                self.depth += 1;
                let v = self.parse_expr()?;
                self.depth -= 1;
                if self.peek() != Some(b')') {
                    return Err("Err: syntax");
                }
                self.pos += 1;
                Ok(v)
            }
            Some(b'0'..=b'9') | Some(b'.') => self.parse_number(),
            _ => Err("Err: syntax"),
        }
    }

    fn parse_number(&mut self) -> Result<i128, &'static str> {
        self.skip_ws();
        let mut int_part: i128 = 0;
        let mut has_digit = false;
        while self.pos < self.src.len() && self.src[self.pos].is_ascii_digit() {
            let d = (self.src[self.pos] - b'0') as i128;
            int_part = int_part
                .checked_mul(10)
                .and_then(|v| v.checked_add(d))
                .ok_or("Err: overflow")?;
            self.pos += 1;
            has_digit = true;
        }
        let mut frac_part: i128 = 0;
        let mut frac_weight: i128 = 1_000;
        if self.pos < self.src.len() && self.src[self.pos] == b'.' {
            self.pos += 1;
            while self.pos < self.src.len() && self.src[self.pos].is_ascii_digit() {
                let d = (self.src[self.pos] - b'0') as i128;
                if frac_weight > 0 {
                    frac_part += d * frac_weight;
                    frac_weight /= 10;
                }
                self.pos += 1;
                has_digit = true;
            }
        }
        if !has_digit {
            return Err("Err: syntax");
        }
        int_part
            .checked_mul(CALC_SCALE)
            .and_then(|v| v.checked_add(frac_part))
            .ok_or("Err: overflow")
    }
}

fn fixed_mul_i128(a: i128, b: i128) -> Result<i128, &'static str> {
    if let Some(prod) = a.checked_mul(b) {
        return Ok(prod / CALC_SCALE);
    }
    let qa = a / CALC_SCALE;
    let ra = a % CALC_SCALE;
    let t1 = qa.checked_mul(b).ok_or("Err: overflow")?;
    let t2 = ra
        .checked_mul(b)
        .ok_or("Err: overflow")?
        / CALC_SCALE;
    t1.checked_add(t2).ok_or("Err: overflow")
}

fn fixed_div_i128(a: i128, b: i128) -> Result<i128, &'static str> {
    if b == 0 {
        return Err("Err: div/0");
    }
    if let Some(scaled) = a.checked_mul(CALC_SCALE) {
        return Ok(scaled / b);
    }
    let q = a / b;
    let r = a % b;
    let t1 = q.checked_mul(CALC_SCALE).ok_or("Err: overflow")?;
    let t2 = r
        .checked_mul(CALC_SCALE)
        .ok_or("Err: overflow")?
        / b;
    t1.checked_add(t2).ok_or("Err: overflow")
}

fn format_fixed_i128(val: i128) -> String {
    let neg = val < 0;
    let abs = val.unsigned_abs();
    let int_part = abs / (CALC_SCALE as u128);
    let frac_part = (abs % (CALC_SCALE as u128)) as u32;
    let mut out = String::new();
    if neg && abs != 0 {
        out.push('-');
    }
    let _ = write!(out, "{}", int_part);
    if frac_part != 0 {
        let mut frac_buf = FixedBuf::<8>::new();
        let _ = write!(frac_buf, "{:04}", frac_part);
        let trimmed = frac_buf.as_str().trim_end_matches('0');
        if !trimmed.is_empty() {
            out.push('.');
            out.push_str(trimmed);
        }
    }
    out
}

/// Evaluates an arithmetic expression using pure-integer `i128` 4-decimal fixed-point math
/// (`+`, `-`, `*`, `/`, `%`, parentheses) and appends the entry to the 8-item persistent history tape.
pub fn app_eval_calc(expr: &str) -> String {
    let trimmed = expr.trim();
    let result = if trimmed.is_empty() {
        String::from("0")
    } else {
        let mut parser = CalcParser::new(trimmed);
        match parser.parse_expr() {
            Ok(v) => {
                parser.skip_ws();
                if parser.pos < parser.src.len() {
                    String::from("Err: syntax")
                } else {
                    format_fixed_i128(v)
                }
            }
            Err(msg) => String::from(msg),
        }
    };
    let _guard = CalcGuard::acquire();
    let st = unsafe { &mut *CALC_STATE.as_ptr() };
    st.ensure_initialized();
    if !trimmed.is_empty() {
        st.push_entry(trimmed, &result);
    }
    result
}

// --- 2. Calendar & World Clock: Pure-Integer Sakamoto Grid + Reminders ---

const CAL_DEFAULT_YEAR: i32 = 2026;
const CAL_DEFAULT_MONTH: u32 = 5;
const CAL_DEFAULT_TODAY: u8 = 15;
const CAL_EVENTS_CAP: usize = 16;
const CAL_TITLE_CAP: usize = 44;

/// Pure-integer Sakamoto day-of-week (`0 = Sun`, `1 = Mon`, ..., `6 = Sat`).
fn sakamoto_dow(year: i32, month: u32, day: u32) -> usize {
    const T: [i32; 12] = [0, 3, 2, 5, 0, 3, 5, 1, 4, 6, 2, 4];
    let mut y = year;
    let m = month.clamp(1, 12) as usize;
    if m < 3 {
        y -= 1;
    }
    let dow = (y + y / 4 - y / 100 + y / 400 + T[m - 1] + day as i32) % 7;
    ((dow + 7) % 7) as usize
}

fn is_leap_year(year: i32) -> bool {
    (year % 4 == 0 && year % 100 != 0) || (year % 400 == 0)
}

fn days_in_month(year: i32, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if is_leap_year(year) {
                29
            } else {
                28
            }
        }
        _ => 30,
    }
}

#[derive(Clone, Copy)]
struct CalendarEvent {
    day: u8,
    color_idx: u8,
    done: bool,
    title: [u8; CAL_TITLE_CAP],
    title_len: usize,
}

impl CalendarEvent {
    const fn empty() -> Self {
        Self {
            day: 1,
            color_idx: 0,
            done: false,
            title: [0u8; CAL_TITLE_CAP],
            title_len: 0,
        }
    }

    fn new(day: u8, color_idx: u8, done: bool, title: &str) -> Self {
        let mut ev = Self::empty();
        ev.day = day;
        ev.color_idx = color_idx;
        ev.done = done;
        ev.title_len = copy_utf8_clamped(&mut ev.title, title);
        ev
    }

    fn title_str(&self) -> &str {
        core::str::from_utf8(&self.title[..self.title_len.min(CAL_TITLE_CAP)]).unwrap_or("")
    }
}

struct CalendarState {
    year: i32,
    month: u32,
    today: u8,
    events: [CalendarEvent; CAL_EVENTS_CAP],
    count: usize,
    initialized: bool,
}

impl CalendarState {
    const fn new() -> Self {
        Self {
            year: CAL_DEFAULT_YEAR,
            month: CAL_DEFAULT_MONTH,
            today: CAL_DEFAULT_TODAY,
            events: [CalendarEvent::empty(); CAL_EVENTS_CAP],
            count: 0,
            initialized: false,
        }
    }

    fn push_event(&mut self, day: u8, color_idx: u8, done: bool, title: &str) {
        let ev = CalendarEvent::new(day, color_idx, done, title);
        if self.count < CAL_EVENTS_CAP {
            self.events[self.count] = ev;
            self.count += 1;
        } else {
            for i in 1..CAL_EVENTS_CAP {
                self.events[i - 1] = self.events[i];
            }
            self.events[CAL_EVENTS_CAP - 1] = ev;
        }
    }

    fn ensure_initialized(&mut self) {
        if !self.initialized {
            self.initialized = true;
            self.push_event(8, 0, true, "Kernel EL1 Release");
            self.push_event(CAL_DEFAULT_TODAY, 1, false, "Liquid Glass Sync");
            self.push_event(22, 2, false, "VirtIO-Net Bench");
        }
    }
}

static CALENDAR_LOCK: AtomicBool = AtomicBool::new(false);
static CALENDAR_STATE: SelftestBufCell<CalendarState> = SelftestBufCell::new(CalendarState::new());

struct CalendarGuard;

impl CalendarGuard {
    fn acquire() -> Self {
        while CALENDAR_LOCK
            .compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            core::hint::spin_loop();
        }
        Self
    }
}

impl Drop for CalendarGuard {
    fn drop(&mut self) {
        CALENDAR_LOCK.store(false, Ordering::Release);
    }
}

/// Adds a reminder/event to the ARM64 Calendar app and returns the updated total event count.
pub fn app_calendar_add_event(title: &str) -> usize {
    let trimmed = title.trim();
    let _guard = CalendarGuard::acquire();
    let st = unsafe { &mut *CALENDAR_STATE.as_ptr() };
    st.ensure_initialized();
    if !trimmed.is_empty() {
        let color_idx = (st.count % 4) as u8;
        let day = st.today;
        st.push_event(day, color_idx, false, trimmed);
    }
    st.count
}

// --- 3. Notes: Multi-Note Markdown Store + Live VFS Persistence ---

const NOTES_CAP: usize = 12;
const NOTE_TITLE_CAP: usize = 36;
const NOTE_BODY_CAP: usize = 512;
const NOTE_PATH_CAP: usize = 64;

#[derive(Clone, Copy)]
struct NoteEntry {
    title: [u8; NOTE_TITLE_CAP],
    title_len: usize,
    body: [u8; NOTE_BODY_CAP],
    body_len: usize,
    vfs_path: [u8; NOTE_PATH_CAP],
    vfs_path_len: usize,
}

impl NoteEntry {
    const fn empty() -> Self {
        Self {
            title: [0u8; NOTE_TITLE_CAP],
            title_len: 0,
            body: [0u8; NOTE_BODY_CAP],
            body_len: 0,
            vfs_path: [0u8; NOTE_PATH_CAP],
            vfs_path_len: 0,
        }
    }

    fn new(title: &str, body: &str, vfs_path: &str) -> Self {
        let mut n = Self::empty();
        n.title_len = copy_utf8_clamped(&mut n.title, title);
        n.body_len = copy_utf8_clamped(&mut n.body, body);
        n.vfs_path_len = copy_utf8_clamped(&mut n.vfs_path, vfs_path);
        n
    }

    fn title_str(&self) -> &str {
        core::str::from_utf8(&self.title[..self.title_len.min(NOTE_TITLE_CAP)]).unwrap_or("")
    }

    fn body_str(&self) -> &str {
        core::str::from_utf8(&self.body[..self.body_len.min(NOTE_BODY_CAP)]).unwrap_or("")
    }

    fn vfs_path_str(&self) -> &str {
        core::str::from_utf8(&self.vfs_path[..self.vfs_path_len.min(NOTE_PATH_CAP)]).unwrap_or("")
    }
}

struct NotesState {
    items: [NoteEntry; NOTES_CAP],
    count: usize,
    active_idx: usize,
    initialized: bool,
}

impl NotesState {
    const fn new() -> Self {
        Self {
            items: [NoteEntry::empty(); NOTES_CAP],
            count: 0,
            active_idx: 0,
            initialized: false,
        }
    }

    fn ensure_initialized(&mut self) {
        if !self.initialized {
            self.initialized = true;
            self.items[0] = NoteEntry::new(
                "WMOS v75 Roadmap",
                "# WMOS v75 ARM64\n- [x] Liquid Glass 10-App Suite\n- [x] Sakamoto Calendar & Clock\n- [x] Safari HTML & Music PCM\n- [ ] Cloud Sync Preview",
                "/home/wmos/Documents/notes.txt",
            );
            self.items[1] = NoteEntry::new(
                "Silicon Telemetry",
                "# ARM64 EL1 Core\n- [x] VBAR_EL1 + GICv2 IRQ\n- [x] VirtIO-GPU 2D Scanout\n- [x] Pure-Integer AA Fonts",
                "/home/wmos/Documents/note_silicon.md",
            );
            self.items[2] = NoteEntry::new(
                "Quick Checklist",
                "# Daily Tasks\n- [x] Verify VFS Persistence\n- [ ] Review CJK Pinyin IME\n- Ready for field deploy",
                "/home/wmos/Documents/note_quick.md",
            );
            self.count = 3;
            self.active_idx = 0;
        }
    }
}

static NOTES_LOCK: AtomicBool = AtomicBool::new(false);
static NOTES_STATE: SelftestBufCell<NotesState> = SelftestBufCell::new(NotesState::new());

struct NotesGuard;

impl NotesGuard {
    fn acquire() -> Self {
        while NOTES_LOCK
            .compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            core::hint::spin_loop();
        }
        Self
    }
}

impl Drop for NotesGuard {
    fn drop(&mut self) {
        NOTES_LOCK.store(false, Ordering::Release);
    }
}

fn make_note_slug(title: &str) -> FixedBuf<24> {
    let mut slug = FixedBuf::<24>::new();
    for b in title.bytes() {
        if slug.len >= 20 {
            break;
        }
        if b.is_ascii_alphanumeric() {
            let _ = slug.write_char((b.to_ascii_lowercase()) as char);
        } else if (b == b' ' || b == b'-' || b == b'_') && slug.len > 0 {
            if slug.buf[slug.len - 1] != b'_' {
                let _ = slug.write_char('_');
            }
        }
    }
    if slug.len == 0 {
        let _ = slug.write_str("note");
    }
    slug
}

/// Saves or updates a Markdown note in the ARM64 Notes store and persists it live to VFS.
pub fn app_notes_save(title: &str, body: &str) -> bool {
    let clean_title = title.trim();
    if clean_title.is_empty() {
        return false;
    }
    let slug = make_note_slug(clean_title);
    let primary_path = format!("/home/wmos/Documents/note_{}.md", slug.as_str());
    let fallback_path = format!("/tmp/note_{}.md", slug.as_str());
    let payload = format!("# {}\n\n{}\n", clean_title, body);

    let saved_path = if crate::vfs::write(&primary_path, payload.as_bytes()).is_ok() {
        primary_path
    } else if crate::vfs::write(&fallback_path, payload.as_bytes()).is_ok() {
        fallback_path
    } else {
        return false;
    };

    let _guard = NotesGuard::acquire();
    let st = unsafe { &mut *NOTES_STATE.as_ptr() };
    st.ensure_initialized();
    for i in 0..st.count {
        if st.items[i].title_str() == clean_title {
            st.items[i] = NoteEntry::new(clean_title, body, &saved_path);
            st.active_idx = i;
            return true;
        }
    }
    let entry = NoteEntry::new(clean_title, body, &saved_path);
    if st.count < NOTES_CAP {
        let idx = st.count;
        st.items[idx] = entry;
        st.count += 1;
        st.active_idx = idx;
    } else {
        for i in 1..NOTES_CAP {
            st.items[i - 1] = st.items[i];
        }
        st.items[NOTES_CAP - 1] = entry;
        st.active_idx = NOTES_CAP - 1;
    }
    true
}

/// Returns the current count of notes stored in the ARM64 Notes app.
pub fn app_notes_count() -> usize {
    let _guard = NotesGuard::acquire();
    let st = unsafe { &mut *NOTES_STATE.as_ptr() };
    st.ensure_initialized();
    st.count
}

// --- 4. Settings: Live Display / Appearance / Language / HiDPI State ---

static SETTINGS_ACTIVE_CAT: AtomicU8 = AtomicU8::new(0);

// --- 5. Browser: Safari Liquid Glass Engine Wired to `crate::net_audio::http_fetch` ---

const BROWSER_URL_CAP: usize = 96;
const BROWSER_TITLE_CAP: usize = 64;
const BROWSER_BODY_CAP: usize = 2048;
const BROWSER_HIST_CAP: usize = 8;

const DEFAULT_BROWSER_URL: &str = "http://wmos.local/";
const DEFAULT_BROWSER_HTML: &str = "<h1>WMOS ARM64 Portal</h1><p>Apple Liquid Glass native AArch64 microkernel browser over VirtIO-Net.</p><div class=\"card\"><h2>System Services</h2><p>GICv2 · MMU TTBR0 · EL0 W^X · 48kHz PCM Audio</p></div><a href=\"http://wmos.local/status\">Live Status</a> <a href=\"http://wmos.local/docs\">Kernel Docs</a>";

struct BrowserState {
    url: [u8; BROWSER_URL_CAP],
    url_len: usize,
    title: [u8; BROWSER_TITLE_CAP],
    title_len: usize,
    body: [u8; BROWSER_BODY_CAP],
    body_len: usize,
    status_code: u16,
    elapsed_ms: u32,
    history_count: usize,
    initialized: bool,
}

impl BrowserState {
    const fn new() -> Self {
        Self {
            url: [0u8; BROWSER_URL_CAP],
            url_len: 0,
            title: [0u8; BROWSER_TITLE_CAP],
            title_len: 0,
            body: [0u8; BROWSER_BODY_CAP],
            body_len: 0,
            status_code: 200,
            elapsed_ms: 1,
            history_count: 1,
            initialized: false,
        }
    }

    fn ensure_initialized(&mut self) {
        if !self.initialized {
            self.initialized = true;
            self.url_len = copy_utf8_clamped(&mut self.url, DEFAULT_BROWSER_URL);
            self.title_len = copy_utf8_clamped(&mut self.title, "WMOS ARM64 Portal");
            self.body_len = copy_utf8_clamped(&mut self.body, DEFAULT_BROWSER_HTML);
            self.status_code = 200;
            self.elapsed_ms = 1;
            self.history_count = 1;
        }
    }

    fn url_str(&self) -> &str {
        core::str::from_utf8(&self.url[..self.url_len.min(BROWSER_URL_CAP)])
            .unwrap_or(DEFAULT_BROWSER_URL)
    }

    fn title_str(&self) -> &str {
        core::str::from_utf8(&self.title[..self.title_len.min(BROWSER_TITLE_CAP)])
            .unwrap_or("WMOS ARM64")
    }

    fn body_str(&self) -> &str {
        core::str::from_utf8(&self.body[..self.body_len.min(BROWSER_BODY_CAP)]).unwrap_or("")
    }
}

static BROWSER_LOCK: AtomicBool = AtomicBool::new(false);
static BROWSER_STATE: SelftestBufCell<BrowserState> = SelftestBufCell::new(BrowserState::new());

struct BrowserGuard;

impl BrowserGuard {
    fn acquire() -> Self {
        while BROWSER_LOCK
            .compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            core::hint::spin_loop();
        }
        Self
    }
}

impl Drop for BrowserGuard {
    fn drop(&mut self) {
        BROWSER_LOCK.store(false, Ordering::Release);
    }
}

/// Fetches a URL via `crate::net_audio::http_fetch(url)`, stores the parsed response in the
/// Safari-style ARM64 Browser state, and returns a readable status + content summary.
pub fn app_browser_open(url: &str) -> String {
    let target = if url.trim().is_empty() {
        DEFAULT_BROWSER_URL
    } else {
        url.trim()
    };
    let resp = crate::net_audio::http_fetch(target);
    let title = if resp.title.trim().is_empty() {
        "WMOS ARM64"
    } else {
        resp.title.trim()
    };
    let effective_body = if resp.body.trim().is_empty() {
        DEFAULT_BROWSER_HTML
    } else {
        resp.body.as_str()
    };

    {
        let _guard = BrowserGuard::acquire();
        let st = unsafe { &mut *BROWSER_STATE.as_ptr() };
        st.initialized = true;
        st.url_len = copy_utf8_clamped(&mut st.url, target);
        st.title_len = copy_utf8_clamped(&mut st.title, title);
        st.body_len = copy_utf8_clamped(&mut st.body, effective_body);
        st.status_code = resp.status_code;
        st.elapsed_ms = resp.elapsed_ms;
        st.history_count = st.history_count.saturating_add(1).min(BROWSER_HIST_CAP);
    }

    if resp.body.trim().is_empty() {
        format!(
            "[HTTP {} · {}ms] {} — {}",
            resp.status_code, resp.elapsed_ms, title, target
        )
    } else {
        let mut preview = String::new();
        let mut in_tag = false;
        for ch in resp.body.chars() {
            if ch == '<' {
                in_tag = true;
            } else if ch == '>' {
                in_tag = false;
                if !preview.ends_with(' ') && !preview.is_empty() {
                    preview.push(' ');
                }
            } else if !in_tag {
                let c = if ch == '\n' || ch == '\r' || ch == '\t' {
                    ' '
                } else {
                    ch
                };
                if c != ' ' || !preview.ends_with(' ') {
                    preview.push(c);
                }
                if preview.len() >= 120 {
                    break;
                }
            }
        }
        format!(
            "[HTTP {} · {}ms] {} — {} | {}",
            resp.status_code,
            resp.elapsed_ms,
            title,
            target,
            preview.trim()
        )
    }
}

// --- 6. MediaPlayer: Apple Music Engine Wired to `crate::net_audio` ---

const FALLBACK_PLAYLIST: [crate::net_audio::ArmAudioTrack; 4] = [
    crate::net_audio::ArmAudioTrack {
        title: "Sequoia Dawn",
        artist: "WMOS Synth Lab",
        duration_sec: 214,
        bpm: 118,
    },
    crate::net_audio::ArmAudioTrack {
        title: "Liquid Glass Nocturne",
        artist: "ARM64 PCM Engine",
        duration_sec: 196,
        bpm: 96,
    },
    crate::net_audio::ArmAudioTrack {
        title: "Silicon Horizon",
        artist: "Cupertino Waves",
        duration_sec: 242,
        bpm: 124,
    },
    crate::net_audio::ArmAudioTrack {
        title: "VirtIO Pulse 48k",
        artist: "WMOS Kernel Audio",
        duration_sec: 185,
        bpm: 128,
    },
];

static MEDIA_TRACK_IDX: AtomicUsize = AtomicUsize::new(0);
static MEDIA_PLAYING: AtomicBool = AtomicBool::new(true);

fn active_playlist() -> &'static [crate::net_audio::ArmAudioTrack] {
    let pl = crate::net_audio::playlist();
    if pl.is_empty() {
        &FALLBACK_PLAYLIST
    } else {
        pl
    }
}

/// Selects and starts playing track `idx` from the ARM64 MediaPlayer playlist, returning its title.
pub fn app_media_play(idx: usize) -> &'static str {
    let pl = active_playlist();
    let sel = idx % pl.len();
    MEDIA_TRACK_IDX.store(sel, Ordering::Release);
    MEDIA_PLAYING.store(true, Ordering::Release);
    pl[sel].title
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

    /// Blends rectangle `(rx, ry, rw, rh)` clipped cleanly against rounded container `(cx, cy, cw, ch, cr)`
    /// so zero square pixels ever bleed past rounded card corners.
    #[allow(clippy::too_many_arguments)]
    fn blend_rect_clipped_rounded(
        &mut self,
        cx: usize,
        cy: usize,
        cw: usize,
        ch: usize,
        cr: usize,
        rx: usize,
        ry: usize,
        rw: usize,
        rh: usize,
        color: u32,
        alpha: u8,
    ) {
        if rw == 0 || rh == 0 || cw == 0 || ch == 0 || alpha == 0 {
            return;
        }
        let x0 = rx.max(cx);
        let y0 = ry.max(cy);
        let x1 = rx.saturating_add(rw).min(cx.saturating_add(cw)).min(self.w);
        let y1 = ry.saturating_add(rh).min(cy.saturating_add(ch)).min(self.h);
        if x0 >= x1 || y0 >= y1 {
            return;
        }
        for py in y0..y1 {
            let ly = py - cy;
            let row = py * self.stride;
            for px in x0..x1 {
                let lx = px - cx;
                let cov = rounded_rect_coverage(lx, ly, cw, ch, cr);
                if cov == 0 {
                    continue;
                }
                let eff_a = ((alpha as u32 * cov as u32 + 127) / 255) as u8;
                if eff_a > 0 {
                    let idx = row + px;
                    self.fb[idx] = blend_pixel(self.fb[idx], color, eff_a);
                }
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

    #[allow(clippy::too_many_arguments)]
    fn draw_text_mixed(
        &mut self,
        x: usize,
        y: usize,
        max_w: usize,
        text: &str,
        color: u32,
        semibold: bool,
        shadow_alpha: u8,
    ) {
        if max_w == 0 || x >= self.w || y >= self.h || text.is_empty() {
            return;
        }
        if !text.chars().any(crate::cjk_ime::is_cjk_char) {
            if shadow_alpha > 0 {
                draw_text_aa_shadow(
                    self.fb,
                    self.stride,
                    self.h,
                    x,
                    y,
                    max_w,
                    text,
                    color,
                    semibold,
                    shadow_alpha,
                );
            } else {
                draw_text_aa(
                    self.fb,
                    self.stride,
                    self.h,
                    x,
                    y,
                    max_w,
                    text,
                    color,
                    semibold,
                );
            }
            return;
        }
        let max_x = x.saturating_add(max_w).min(self.w);
        let mut cx = x;
        let mut run_start: Option<usize> = None;
        for (idx, ch) in text.char_indices() {
            if crate::cjk_ime::is_cjk_char(ch) {
                if let Some(rs) = run_start.take() {
                    let seg = &text[rs..idx];
                    let rem = max_x.saturating_sub(cx);
                    if rem == 0 {
                        return;
                    }
                    if shadow_alpha > 0 {
                        draw_text_aa_shadow(
                            self.fb,
                            self.stride,
                            self.h,
                            cx,
                            y,
                            rem,
                            seg,
                            color,
                            semibold,
                            shadow_alpha,
                        );
                    } else {
                        draw_text_aa(
                            self.fb,
                            self.stride,
                            self.h,
                            cx,
                            y,
                            rem,
                            seg,
                            color,
                            semibold,
                        );
                    }
                    cx = cx.saturating_add(crate::font_aa::text_width(seg, semibold));
                }
                if cx >= max_x {
                    return;
                }
                let base_y = y.saturating_sub(2);
                if shadow_alpha > 0 {
                    let _ = crate::cjk_ime::draw_cjk_glyph_aa(
                        self.fb,
                        self.stride,
                        self.h,
                        cx,
                        base_y.saturating_add(1),
                        max_x,
                        ch,
                        0x020610,
                        shadow_alpha,
                    );
                }
                let adv = crate::cjk_ime::draw_cjk_glyph_aa(
                    self.fb,
                    self.stride,
                    self.h,
                    cx,
                    base_y,
                    max_x,
                    ch,
                    color,
                    255,
                );
                if adv == 0 {
                    break;
                }
                cx = cx.saturating_add(adv);
            } else if run_start.is_none() {
                run_start = Some(idx);
            }
        }
        if let Some(rs) = run_start {
            let seg = &text[rs..];
            let rem = max_x.saturating_sub(cx);
            if rem > 0 {
                if shadow_alpha > 0 {
                    draw_text_aa_shadow(
                        self.fb,
                        self.stride,
                        self.h,
                        cx,
                        y,
                        rem,
                        seg,
                        color,
                        semibold,
                        shadow_alpha,
                    );
                } else {
                    draw_text_aa(
                        self.fb,
                        self.stride,
                        self.h,
                        cx,
                        y,
                        rem,
                        seg,
                        color,
                        semibold,
                    );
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
        if sc == 1 {
            self.draw_text_mixed(x, y, max_w, text, color, false, 0);
            return;
        }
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
                        self.fill_rect(px, py, sc, sc, color);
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
        self.draw_text_mixed(x, y, max_w, text, color, true, 0);
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_text_shadow_clipped(
        &mut self,
        x: usize,
        y: usize,
        max_w: usize,
        text: &str,
        color: u32,
        semibold: bool,
        shadow_alpha: u8,
    ) {
        self.draw_text_mixed(x, y, max_w, text, color, semibold, shadow_alpha);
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
        let pal = active_glass_palette();
        let r = h / 2;
        self.fill_rounded_rect(x, y, w, h, r, pal.meter_track, pal.meter_track_alpha);
        self.stroke_rounded_rect(x, y, w, h, r, pal.border_col, pal.border_alpha.min(36));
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

#[inline]
fn text_width(s: &str) -> usize {
    crate::cjk_ime::text_width_mixed(s, false)
}

fn app_name(app: ArmActiveApp) -> &'static str {
    match app {
        ArmActiveApp::Overview => crate::cjk_ime::tr("Overview", "概览"),
        ArmActiveApp::Terminal => crate::cjk_ime::tr("Terminal", "终端"),
        ArmActiveApp::Files => crate::cjk_ime::tr("Files", "访达"),
        ArmActiveApp::SystemMonitor => crate::cjk_ime::tr("SysMon", "活动监视"),
        ArmActiveApp::TextEditor => crate::cjk_ime::tr("Editor", "编辑器"),
        ArmActiveApp::Calculator => crate::cjk_ime::tr("Calculator", "计算器"),
        ArmActiveApp::Calendar => crate::cjk_ime::tr("Calendar", "日历"),
        ArmActiveApp::Notes => crate::cjk_ime::tr("Notes", "备忘录"),
        ArmActiveApp::Settings => crate::cjk_ime::tr("Settings", "设置"),
        ArmActiveApp::Browser => crate::cjk_ime::tr("Safari", "浏览器"),
        ArmActiveApp::MediaPlayer => crate::cjk_ime::tr("Music", "音乐"),
    }
}

const ALL_ARM_APPS: [ArmActiveApp; 11] = [
    ArmActiveApp::Overview,
    ArmActiveApp::Terminal,
    ArmActiveApp::Files,
    ArmActiveApp::SystemMonitor,
    ArmActiveApp::TextEditor,
    ArmActiveApp::Calculator,
    ArmActiveApp::Calendar,
    ArmActiveApp::Notes,
    ArmActiveApp::Settings,
    ArmActiveApp::Browser,
    ArmActiveApp::MediaPlayer,
];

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

    // Genuine studio photography / gradient preset from shared `.bss` cache with Cover-fit scaling.
    if crate::ui::blit_studio_wallpaper(c.fb, w, h) {
        let pal = active_glass_palette();
        if !pal.is_light {
            let (tint, alpha) = match form {
                ArmFormFactor::Desktop => (0x0A1024, 6u8),
                ArmFormFactor::Tablet => (0x0C2244, 12u8),
                ArmFormFactor::Phone => (0x0B0F26, 16u8),
            };
            c.blend_rect(0, 0, w, h, tint, alpha);
        }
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

fn draw_icon_calculator(c: &mut Canvas<'_>, x: usize, y: usize, size: usize) {
    crate::ui::fill_g2_squircle_base_slice(
        c.fb, c.stride, c.h, x, y, size, 0x334155, 0x1E293B, 64, 42,
    );
    let pad = (size * 18 / 100).max(2);
    let inner = size.saturating_sub(pad * 2);
    if inner < 6 {
        return;
    }
    // Top mini LCD strip
    let lcd_h = (inner * 28 / 100).max(2);
    c.fill_rounded_rect(x + pad, y + pad, inner, lcd_h, 2, 0x0F172A, 220);
    // 2x2 Apple keypad dots (dark slate + signature Apple orange operator pills)
    let grid_y = y + pad + lcd_h + 2;
    let grid_h = inner.saturating_sub(lcd_h + 2);
    if grid_h >= 4 {
        let cell = (inner.saturating_sub(2) / 2).max(2);
        let ch = (grid_h.saturating_sub(2) / 2).max(2);
        let r = (cell.min(ch) / 2).max(1);
        c.fill_rounded_rect(x + pad, grid_y, cell, ch, r, 0x64748B, 235);
        c.fill_rounded_rect(x + pad + cell + 2, grid_y, cell, ch, r, 0xFF9F0A, 255);
        c.fill_rounded_rect(x + pad, grid_y + ch + 2, cell, ch, r, 0x475569, 235);
        c.fill_rounded_rect(x + pad + cell + 2, grid_y + ch + 2, cell, ch, r, 0xFF9F0A, 255);
    }
}

fn draw_icon_calendar(c: &mut Canvas<'_>, x: usize, y: usize, size: usize) {
    crate::ui::fill_g2_squircle_base_slice(
        c.fb, c.stride, c.h, x, y, size, 0xFFFFFF, 0xE2E8F0, 58, 32,
    );
    let rad = ((size * 24) / 100).max(5).min(size / 2);
    let hdr_h = (size * 34 / 100).max(4);
    c.blend_rect_clipped_rounded(x, y, size, size, rad, x, y, size, hdr_h, 0xEF4444, 245);
    let body_y = y + hdr_h + 1;
    let body_h = size.saturating_sub(hdr_h + 3);
    if size >= 24 && body_h >= 10 {
        let dh = body_h.min(14).max(12);
        let dw = crate::icons::vector_digits_width(dh, "15");
        let dx = x + size.saturating_sub(dw) / 2;
        let dy = body_y + body_h.saturating_sub(dh) / 2;
        crate::icons::draw_vector_digits_aa(c.fb, c.stride, c.h, dx, dy, dh, "15", 0x0F172A, 255);
    } else if body_h >= 4 {
        let bw = (size * 44 / 100).max(4);
        c.fill_rounded_rect(
            x + size.saturating_sub(bw) / 2,
            body_y + body_h / 3,
            bw,
            2,
            1,
            0x1E293B,
            235,
        );
    }
}

fn draw_icon_notes(c: &mut Canvas<'_>, x: usize, y: usize, size: usize) {
    crate::ui::fill_g2_squircle_base_slice(
        c.fb, c.stride, c.h, x, y, size, 0xFFFBEB, 0xF1F5F9, 58, 32,
    );
    let rad = ((size * 24) / 100).max(5).min(size / 2);
    let hdr_h = (size * 30 / 100).max(4);
    c.blend_rect_clipped_rounded(x, y, size, size, rad, x, y, size, hdr_h, 0xF59E0B, 242);
    let pad = (size * 20 / 100).max(3);
    let lw = size.saturating_sub(pad * 2);
    if lw >= 4 {
        let y0 = y + hdr_h + (size / 8).max(2);
        let step = (size / 6).max(3);
        for i in 0..3usize {
            let ly = y0 + i * step;
            if ly + 2 >= y + size.saturating_sub(2) {
                break;
            }
            let w_i = if i == 2 { (lw * 65) / 100 } else { lw };
            c.fill_rounded_rect(x + pad, ly, w_i.max(3), 1, 0, 0x64748B, 190);
        }
    }
}

fn draw_icon_music(c: &mut Canvas<'_>, x: usize, y: usize, size: usize) {
    crate::ui::fill_g2_squircle_base_slice(
        c.fb, c.stride, c.h, x, y, size, 0xFB5C74, 0xE11D48, 64, 36,
    );
    let s_q4 = (size as i64) * 16;
    let ox_q4 = (x as i64) * 16;
    let oy_q4 = (y as i64) * 16;
    let hw_q4 = ((s_q4 * 52) / 1000).clamp(10, 26);
    // Double eighth-note silhouette
    let x1 = ox_q4 + (s_q4 * 38) / 100;
    let x2 = ox_q4 + (s_q4 * 68) / 100;
    let yt1 = oy_q4 + (s_q4 * 30) / 100;
    let yt2 = oy_q4 + (s_q4 * 23) / 100;
    let yb1 = oy_q4 + (s_q4 * 68) / 100;
    let yb2 = oy_q4 + (s_q4 * 62) / 100;
    crate::icons::draw_capsule_seg_slice(c.fb, c.stride, c.h, x1, yt1, x2, yt2, hw_q4 + 4, 0xFFFFFF, 250);
    crate::icons::draw_capsule_seg_slice(c.fb, c.stride, c.h, x1, yt1, x1, yb1, hw_q4, 0xFFFFFF, 250);
    crate::icons::draw_capsule_seg_slice(c.fb, c.stride, c.h, x2, yt2, x2, yb2, hw_q4, 0xFFFFFF, 250);
    let nr_q4 = ((s_q4 * 11) / 100).max(20);
    c.fill_circle_aa(x1 - nr_q4 / 2, yb1, nr_q4, 0xFFFFFF, 255);
    c.fill_circle_aa(x2 - nr_q4 / 2, yb2, nr_q4, 0xFFFFFF, 255);
}

/// Dispatches unified Apple G2 superellipse squircle app icons to the v90 supersampled engine in `crate::ui`.
fn draw_app_icon(
    c: &mut Canvas<'_>,
    x: usize,
    y: usize,
    size: usize,
    app: ArmActiveApp,
    active: bool,
) {
    match app {
        ArmActiveApp::Overview => crate::ui::draw_arm64_icon_finder(c.fb, c.stride, c.h, x, y, size),
        ArmActiveApp::Terminal => crate::ui::draw_arm64_icon_terminal(c.fb, c.stride, c.h, x, y, size),
        ArmActiveApp::Files => crate::icons::draw_icon_files(c.fb, c.stride, c.h, x, y, size),
        ArmActiveApp::SystemMonitor => crate::ui::draw_arm64_icon_monitor(c.fb, c.stride, c.h, x, y, size),
        ArmActiveApp::TextEditor => crate::icons::draw_icon_editor(c.fb, c.stride, c.h, x, y, size),
        ArmActiveApp::Calculator => draw_icon_calculator(c, x, y, size),
        ArmActiveApp::Calendar => draw_icon_calendar(c, x, y, size),
        ArmActiveApp::Notes => draw_icon_notes(c, x, y, size),
        ArmActiveApp::Settings => crate::ui::draw_arm64_icon_settings(c.fb, c.stride, c.h, x, y, size),
        ArmActiveApp::Browser => crate::ui::draw_arm64_icon_safari(c.fb, c.stride, c.h, x, y, size),
        ArmActiveApp::MediaPlayer => draw_icon_music(c, x, y, size),
    }
    if active {
        crate::ui::stroke_g2_squircle_rim_slice(c.fb, c.stride, c.h, x, y, size, 96, 36);
    }
}

/// Dispatches iOS SpringBoard consumer icons (Calculator, Calendar, Notes, Settings) using v90 G2 icons.
fn draw_springboard_icon(c: &mut Canvas<'_>, x: usize, y: usize, size: usize, kind: usize) {
    match kind {
        0 => draw_icon_calculator(c, x, y, size),
        1 => draw_icon_calendar(c, x, y, size),
        2 => draw_icon_notes(c, x, y, size),
        _ => crate::ui::draw_arm64_icon_settings(c.fb, c.stride, c.h, x, y, size),
    }
}

fn draw_overview_pane(c: &mut Canvas<'_>, x: usize, y: usize, w: usize, h: usize, view: &ArmShellView<'_>) {
    if w < 64 || h < 48 {
        return;
    }
    let pal = active_glass_palette();
    let pad = 10usize.min(w / 14).max(6);
    let inner_w = w.saturating_sub(pad * 2);

    // Header
    let mut title = FixedBuf::<40>::new();
    let _ = write!(title, "WMOS ARM64 {}", view.version);
    c.draw_text_semibold_clipped(x + pad, y + pad, inner_w, title.as_str(), pal.fg_primary);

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
                ("CPU", el_s.as_str(), pal.accent_cyan),
                ("HEAP", heap_s.as_str(), pal.accent_amber),
                ("NET", mac_s.as_str(), pal.accent_blue),
            ];
            let right_rows: [(&str, &str, u32); 3] = [
                ("MIDR", midr_s.as_str(), pal.accent_purple),
                ("BLK", blk_s.as_str(), pal.accent_green),
                ("IRQ", irq_s.as_str(), pal.accent_red),
            ];
            for (gi, rows) in [&left_rows, &right_rows].iter().enumerate() {
                let gx = x + pad + gi * (group_w + gap);
                c.fill_rounded_rect(gx, cy0, group_w, group_h, 9, pal.card_tint, pal.card_alpha);
                c.stroke_rounded_rect(gx, cy0, group_w, group_h, 9, pal.border_col, pal.border_alpha.min(44));
                let rh = group_h / 3;
                for (ri, &(lbl, val, col)) in rows.iter().enumerate() {
                    let ry = cy0 + ri * rh;
                    let ty = ry + rh.saturating_sub(8) / 2;
                    c.draw_text_clipped(gx + 9, ty, 38, lbl, pal.fg_muted, 1);
                    let val_w = text_width(val);
                    let vx = if group_w > val_w + 52 {
                        gx + group_w - 9 - val_w
                    } else {
                        gx + 46
                    };
                    c.draw_text_clipped(vx, ty, (gx + group_w).saturating_sub(vx + 6), val, col, 1);
                    if ri < 2 {
                        c.blend_rect(gx + 9, ry + rh, group_w.saturating_sub(18), 1, pal.divider_col, pal.divider_alpha);
                    }
                }
            }
        }
        let cy = cy0 + group_h + 10;
        if cy + 32 <= y + h {
            let hp = heap_percent(view);
            let mut hlbl = FixedBuf::<32>::new();
            let _ = write!(hlbl, "Heap {}% \u{00B7} VFS {} files", hp, view.vfs_files);
            c.draw_text_clipped(x + pad, cy, inner_w, hlbl.as_str(), pal.fg_secondary, 1);
            c.draw_meter_bar(x + pad, cy + 12, inner_w, 8, hp.max(1), 0x38BDF8, 0x818CF8);
        }
        if cy + 58 <= y + h {
            let net_pct = if view.virtio_net_mac.is_some() { 100 } else { 15 };
            let blk_pct = if view.virtio_blk_sectors > 0 { 100 } else { 15 };
            let io_pct = (net_pct + blk_pct) / 2;
            c.draw_text_clipped(x + pad, cy + 28, inner_w, "VirtIO-MMIO Pipeline", pal.fg_secondary, 1);
            c.draw_meter_bar(x + pad, cy + 40, inner_w, 8, io_pct, 0x10B981, 0x34D399);
        }
        // Lower Apple Inset Grouped kernel capability summary when ample vertical room exists
        let cap_y = cy + 62;
        let cap_h = (y + h).saturating_sub(cap_y + pad);
        if cap_h >= 66 {
            let box_h = cap_h.min(82);
            c.fill_rounded_rect(x + pad, cap_y, inner_w, box_h, 9, pal.card_tint, pal.card_alpha);
            c.stroke_rounded_rect(x + pad, cap_y, inner_w, box_h, 9, pal.border_col, pal.border_alpha.min(44));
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
                ("Architecture", arch_v.as_str(), pal.accent_cyan),
                ("VirtIO Bus", bus_v.as_str(), pal.accent_green),
                ("Root VFS", vfs_v.as_str(), pal.accent_amber),
            ];
            for (ri, &(lbl, val, col)) in cap_rows.iter().enumerate() {
                let ry = cap_y + ri * rh;
                let ty = ry + rh.saturating_sub(8) / 2;
                c.draw_text_clipped(x + pad + 10, ty, 110, lbl, pal.fg_muted, 1);
                let vw = text_width(val);
                let vx = (x + pad + inner_w).saturating_sub(10 + vw);
                c.draw_text_clipped(vx, ty, vw + 4, val, col, 1);
                if ri < 2 {
                    c.blend_rect(x + pad + 10, ry + rh, inner_w.saturating_sub(20), 1, pal.divider_col, pal.divider_alpha);
                }
            }
        }
    } else {
        let cards: [(&str, &str, u32); 6] = [
            ("CPU", el_s.as_str(), pal.accent_cyan),
            ("MIDR", midr_s.as_str(), pal.accent_purple),
            ("HEAP", heap_s.as_str(), pal.accent_amber),
            ("BLK", blk_s.as_str(), pal.accent_green),
            ("NET", mac_s.as_str(), pal.accent_blue),
            ("IRQ", irq_s.as_str(), pal.accent_red),
        ];
        let avail_h = (y + h).saturating_sub(cy0 + 6);
        let vis_rows = (avail_h / row_h).clamp(1, cards.len());
        let group_h = vis_rows * row_h;
        c.fill_rounded_rect(x + pad, cy0, inner_w, group_h, 9, pal.card_tint, pal.card_alpha);
        c.stroke_rounded_rect(x + pad, cy0, inner_w, group_h, 9, pal.border_col, pal.border_alpha.min(44));
        for (ri, &(lbl, val, col)) in cards[..vis_rows].iter().enumerate() {
            let ry = cy0 + ri * row_h;
            let ty = ry + row_h.saturating_sub(8) / 2;
            c.draw_text_clipped(x + pad + 8, ty, 38, lbl, pal.fg_muted, 1);
            let val_w = text_width(val);
            let vx = if inner_w > val_w + 52 {
                x + pad + inner_w - 8 - val_w
            } else {
                x + pad + 44
            };
            c.draw_text_clipped(vx, ty, (x + pad + inner_w).saturating_sub(vx + 6), val, col, 1);
            if ri + 1 < vis_rows {
                c.blend_rect(x + pad + 8, ry + row_h, inner_w.saturating_sub(16), 1, pal.divider_col, pal.divider_alpha);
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
    let pal = active_glass_palette();
    if framed {
        c.fill_rounded_rect(x, y, w, h, 9, pal.terminal_tint, pal.terminal_alpha);
        c.stroke_rounded_rect(x, y, w, h, 9, pal.border_col, pal.border_alpha.min(44));
    }

    // Subtle terminal sub-header (no harsh nested cyan frame)
    let hdr_h = 18usize.min(h / 4).max(14);
    let hdr_y = if framed { y + 2 } else { y };
    c.blend_rect(x + 8, hdr_y + hdr_h, w.saturating_sub(16), 1, 0xFFFFFF, 22);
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
        } else if line.starts_with('>') {
            0x7DD3FC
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
    let pal = active_glass_palette();
    let pad = 10usize.min(w / 14).max(6);
    let inner_w = w.saturating_sub(pad * 2);

    let mut vfs_entries = [crate::vfs::VfsEntrySummary::empty(); 8];
    let vfs_count = crate::vfs::list_entries_copy(&mut vfs_entries);
    let live_files = crate::vfs::file_count();
    let display_count = if live_files > 0 { live_files } else { view.vfs_files };

    let mut hdr = FixedBuf::<40>::new();
    let _ = write!(hdr, "Storage & VFS ({} files)", display_count);
    c.draw_text_semibold_clipped(x + pad, y + pad, inner_w, hdr.as_str(), pal.fg_primary);

    let mut blk_name = FixedBuf::<28>::new();
    let _ = write!(blk_name, "/dev/vda ({}s)", view.virtio_blk_sectors);
    let mut blk_sz = FixedBuf::<14>::new();
    let _ = write!(blk_sz, "{} KiB", view.virtio_blk_sectors / 2);

    let row_h = if h >= 170 { 22 } else { 17 };
    let list_x = x + pad;
    let list_y = y + pad + 16;
    let avail_h = (y + h).saturating_sub(list_y + 6);
    let col_hdr_h = if avail_h >= row_h + 18 { 16usize } else { 0usize };
    let body_avail = avail_h.saturating_sub(col_hdr_h);
    let max_rows = (body_avail / row_h).min(1 + vfs_count);
    if max_rows == 0 {
        return;
    }

    // Single Apple Inset Grouped translucent file list (`r=9`) with clipped column header & zebra rows
    const LIST_R: usize = 9;
    let list_h = col_hdr_h + max_rows * row_h;
    c.fill_rounded_rect(list_x, list_y, inner_w, list_h, LIST_R, pal.card_tint, pal.card_alpha);

    // Clean column header bar (`KIND / NAME / SIZE`) clipped strictly inside `r=9` rounded corners
    if col_hdr_h > 0 {
        c.blend_rect_clipped_rounded(
            list_x,
            list_y,
            inner_w,
            list_h,
            LIST_R,
            list_x + 1,
            list_y + 1,
            inner_w.saturating_sub(2),
            col_hdr_h.saturating_sub(1),
            pal.editor_bar_tint,
            pal.editor_bar_alpha,
        );
        c.blend_rect_clipped_rounded(
            list_x,
            list_y,
            inner_w,
            list_h,
            LIST_R,
            list_x + 1,
            list_y + col_hdr_h,
            inner_w.saturating_sub(2),
            1,
            pal.divider_col,
            pal.divider_alpha.saturating_add(4),
        );
        let hty = list_y + col_hdr_h.saturating_sub(8) / 2;
        if inner_w >= 140 {
            c.draw_text_clipped(list_x + 8, hty, 28, "KIND", pal.fg_muted, 1);
            c.draw_text_clipped(list_x + 40, hty, inner_w.saturating_sub(88), "NAME", pal.fg_secondary, 1);
            let sz_hdr_x = list_x + inner_w.saturating_sub(40);
            c.draw_text_clipped(sz_hdr_x, hty, 36, "SIZE", pal.fg_secondary, 1);
        } else {
            c.draw_text_clipped(list_x + 8, hty, inner_w.saturating_sub(52), "NAME", pal.fg_secondary, 1);
            let sz_hdr_x = list_x + inner_w.saturating_sub(40);
            c.draw_text_clipped(sz_hdr_x, hty, 36, "SIZE", pal.fg_secondary, 1);
        }
    }

    let rows_y0 = list_y + col_hdr_h;

    // Row 0: Live VirtIO-Blk volume summary with crisp Sequoia rounded-pill active highlight (`r = 6`)
    let ty0 = rows_y0 + row_h.saturating_sub(8) / 2;
    let act_h = row_h.saturating_sub(2).max(12);
    c.fill_rounded_rect(list_x + 4, rows_y0 + 1, inner_w.saturating_sub(8), act_h, 6, 0x0A84FF, 208);
    draw_top_specular_rim_slice(
        c.fb,
        c.stride,
        c.h,
        list_x + 4,
        rows_y0 + 1,
        inner_w.saturating_sub(8),
        6,
        54,
    );
    c.fill_rounded_rect(list_x + 8, rows_y0 + 3, 28, row_h.saturating_sub(6), 4, 0xFFFFFF, 52);
    c.draw_text_clipped(list_x + 10, ty0, 26, "VOL", 0xFFFFFF, 1);
    let blk_sz_str = blk_sz.as_str();
    let blk_sz_w = blk_sz_str.len() * 8;
    if inner_w > 60 + blk_sz_w {
        let sz_x = list_x + inner_w - 10 - blk_sz_w;
        let name_w = sz_x.saturating_sub(list_x + 46);
        c.draw_text_semibold_clipped(list_x + 42, ty0, name_w, blk_name.as_str(), 0xFFFFFF);
        c.draw_text_clipped(sz_x, ty0, blk_sz_w + 4, blk_sz_str, 0xE0F2FE, 1);
    } else {
        c.draw_text_semibold_clipped(list_x + 42, ty0, inner_w.saturating_sub(50), blk_name.as_str(), 0xFFFFFF);
    }
    if max_rows > 1 {
        c.blend_rect(list_x + 8, rows_y0 + row_h, inner_w.saturating_sub(16), 1, pal.divider_col, pal.divider_alpha);
    }

    // Live VFS rows populated directly from `crate::vfs` with corner-clipped zebra shading
    let zebra_col = if pal.is_light { 0x0F172A } else { 0xFFFFFF };
    let zebra_a = if pal.is_light { 12u8 } else { 11u8 };
    for (idx, entry) in vfs_entries[..vfs_count].iter().enumerate() {
        let row_idx = idx + 1;
        if row_idx >= max_rows {
            break;
        }
        let ry = rows_y0 + row_idx * row_h;
        if row_idx % 2 == 1 {
            c.blend_rect_clipped_rounded(
                list_x,
                list_y,
                inner_w,
                list_h,
                LIST_R,
                list_x + 1,
                ry,
                inner_w.saturating_sub(2),
                row_h,
                zebra_col,
                zebra_a,
            );
        }

        let path = entry.path_str();
        let (tag, col) = if entry.is_proc {
            ("PRC", pal.accent_purple)
        } else if path.starts_with("/etc/") {
            ("CFG", pal.accent_amber)
        } else if path.starts_with("/tmp/") {
            ("TMP", pal.accent_cyan)
        } else {
            ("TXT", pal.accent_blue)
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
        c.fill_rounded_rect(list_x + 6, ry + 3, 28, row_h.saturating_sub(6), 4, col, 46);
        c.draw_text_clipped(list_x + 8, ty, 26, tag, col, 1);

        if inner_w > 58 + sz_w {
            let sz_x = list_x + inner_w - 8 - sz_w;
            let path_w = sz_x.saturating_sub(list_x + 44);
            c.draw_text_clipped(list_x + 40, ty, path_w, path, pal.fg_primary, 1);
            c.draw_text_clipped(sz_x, ty, sz_w + 4, sz_str, pal.fg_muted, 1);
        } else {
            c.draw_text_clipped(list_x + 40, ty, inner_w.saturating_sub(48), path, pal.fg_primary, 1);
        }

        if row_idx + 1 < max_rows {
            c.blend_rect(list_x + 8, ry + row_h, inner_w.saturating_sub(16), 1, pal.divider_col, pal.divider_alpha);
        }
    }

    c.stroke_rounded_rect(list_x, list_y, inner_w, list_h, LIST_R, pal.border_col, pal.border_alpha.min(44));
}

fn draw_sysmon_pane(c: &mut Canvas<'_>, x: usize, y: usize, w: usize, h: usize, view: &ArmShellView<'_>) {
    if w < 56 || h < 44 {
        return;
    }
    let pal = active_glass_palette();
    let pad = 10usize.min(w / 14).max(6);
    let inner_w = w.saturating_sub(pad * 2);
    let y_limit = y + h.saturating_sub(pad);

    // 1. Crisp Apple-style Segmented Mini-Header (`CPU · MEM · BUS`) with zero overlap
    let mut cy = y + pad;
    let inline_seg = inner_w >= 216;
    let seg_bg = if pal.is_light { 0xE2E8F0 } else { 0x0B1426 };
    if inline_seg {
        let seg_w = 114usize;
        let seg_x = x + pad + inner_w.saturating_sub(seg_w);
        let title_max = seg_x.saturating_sub(x + pad + 8);
        let mut hdr = FixedBuf::<32>::new();
        let _ = write!(hdr, "Activity \u{00B7} EL{}", view.el);
        c.draw_text_semibold_clipped(x + pad, cy + 4, title_max, hdr.as_str(), pal.fg_primary);

        c.fill_rounded_rect(seg_x, cy, seg_w, 16, 6, seg_bg, 196);
        c.stroke_rounded_rect(seg_x, cy, seg_w, 16, 6, pal.border_col, pal.border_alpha.min(44));
        let sw = seg_w / 3;
        c.fill_rounded_rect(seg_x + 2, cy + 2, sw.saturating_sub(3), 12, 4, 0x2563EB, 210);
        c.draw_text_clipped(seg_x + 7, cy + 4, sw.saturating_sub(6), "CPU", 0xFFFFFF, 1);
        c.draw_text_clipped(seg_x + sw + 7, cy + 4, sw.saturating_sub(6), "MEM", pal.fg_secondary, 1);
        c.draw_text_clipped(seg_x + sw * 2 + 7, cy + 4, sw.saturating_sub(6), "BUS", pal.fg_secondary, 1);
        cy += 21;
    } else {
        let mut hdr = FixedBuf::<28>::new();
        let _ = write!(hdr, "SysMon \u{00B7} EL{}", view.el);
        c.draw_text_semibold_clipped(x + pad, cy, inner_w, hdr.as_str(), pal.fg_primary);
        cy += 12;
        if cy + 15 <= y_limit {
            let seg_w = inner_w.min(120);
            c.fill_rounded_rect(x + pad, cy, seg_w, 14, 5, seg_bg, 192);
            c.stroke_rounded_rect(x + pad, cy, seg_w, 14, 5, pal.border_col, pal.border_alpha.min(40));
            let sw = seg_w / 3;
            c.fill_rounded_rect(x + pad + 2, cy + 2, sw.saturating_sub(3), 10, 3, 0x2563EB, 205);
            c.draw_text_clipped(x + pad + 5, cy + 3, sw.saturating_sub(4), "CPU", 0xFFFFFF, 1);
            c.draw_text_clipped(x + pad + sw + 5, cy + 3, sw.saturating_sub(4), "MEM", pal.fg_secondary, 1);
            c.draw_text_clipped(x + pad + sw * 2 + 5, cy + 3, sw.saturating_sub(4), "BUS", pal.fg_secondary, 1);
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
        c.fill_rounded_rect(x + pad, cy, inner_w, card_h, 9, pal.card_tint, pal.card_alpha);

        let rows: [(&str, u32, &str, &str); 3] = [
            ("CPU", pal.accent_cyan, cpu_v.as_str(), irq_v.as_str()),
            ("MEM", pal.accent_purple, mem_v.as_str(), ""),
            ("BUS", pal.accent_green, bus_v.as_str(), vfs_v.as_str()),
        ];

        let zebra_col = if pal.is_light { 0x0F172A } else { 0xFFFFFF };
        for (ri, &(tag, col, val, right_val)) in rows[..show_rows].iter().enumerate() {
            let ry = cy + ri * row_h;
            if ri % 2 == 1 {
                c.blend_rect_clipped_rounded(
                    x + pad,
                    cy,
                    inner_w,
                    card_h,
                    9,
                    x + pad + 1,
                    ry,
                    inner_w.saturating_sub(2),
                    row_h,
                    zebra_col,
                    10,
                );
            }
            let ty = ry + row_h.saturating_sub(8) / 2;
            c.fill_rounded_rect(x + pad + 6, ry + 3, 28, row_h.saturating_sub(6), 4, col, 46);
            c.draw_text_clipped(x + pad + 8, ty, 26, tag, col, 1);

            if ri == 1 && inner_w >= 196 {
                let bar_w = (inner_w / 3).clamp(48, 96);
                let bx = x + pad + inner_w.saturating_sub(bar_w + 8);
                let val_w = bx.saturating_sub(x + pad + 44);
                c.draw_text_clipped(x + pad + 40, ty, val_w, val, pal.fg_primary, 1);
                c.draw_meter_bar(bx, ry + row_h.saturating_sub(6) / 2, bar_w, 6, hp.max(1), 0xA855F7, 0xF472B6);
            } else if !right_val.is_empty() && inner_w >= 176 {
                let rw = text_width(right_val);
                let rx = x + pad + inner_w.saturating_sub(rw + 8);
                let val_w = rx.saturating_sub(x + pad + 44);
                c.draw_text_clipped(x + pad + 40, ty, val_w, val, pal.fg_primary, 1);
                c.draw_text_clipped(rx, ty, rw + 4, right_val, pal.fg_muted, 1);
            } else {
                c.draw_text_clipped(x + pad + 40, ty, inner_w.saturating_sub(48), val, pal.fg_primary, 1);
            }

            if ri + 1 < show_rows {
                c.blend_rect(x + pad + 8, ry + row_h, inner_w.saturating_sub(16), 1, pal.divider_col, pal.divider_alpha);
            }
        }
        c.stroke_rounded_rect(x + pad, cy, inner_w, card_h, 9, pal.border_col, pal.border_alpha.min(44));
        cy += card_h + 7;
    }

    // 3. Live Rolling Activity Bars Chart (header + quartile gridlines + gradient bars + top caps)
    let chart_h = y_limit.saturating_sub(cy);
    if chart_h >= 22 && inner_w >= 48 {
        c.fill_rounded_rect(x + pad, cy, inner_w, chart_h, 9, pal.card_tint, pal.card_alpha.saturating_add(10));
        c.stroke_rounded_rect(x + pad, cy, inner_w, chart_h, 9, pal.border_col, pal.border_alpha.min(44));

        let top_pad = if chart_h >= 66 {
            c.draw_text_clipped(
                x + pad + 10,
                cy + 7,
                inner_w.saturating_sub(20),
                "LIVE ACTIVITY \u{00B7} CPU & IRQ",
                pal.fg_muted,
                1,
            );
            c.blend_rect(x + pad + 10, cy + 18, inner_w.saturating_sub(20), 1, pal.divider_col, pal.divider_alpha);
            23usize
        } else {
            5usize
        };
        let plot_y = cy + top_pad;
        let plot_h = chart_h.saturating_sub(top_pad + 6).max(8);

        if plot_h >= 42 {
            for q in 1..=3usize {
                let gy = plot_y + (plot_h * q) / 4;
                c.blend_rect(x + pad + 8, gy, inner_w.saturating_sub(16), 1, pal.divider_col, 14);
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
    let pal = active_glass_palette();
    let comment_col = if pal.is_light { 0x059669 } else { 0x4ADE80 };
    let heading_col = if pal.is_light { 0x2563EB } else { 0x60A5FA };
    let key_col = pal.accent_cyan;
    let str_col = if pal.is_light { 0xB45309 } else { 0xFDE68A };
    let code_col = pal.fg_primary;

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
        c.draw_text_clipped(x, y, max_w, s, comment_col, 1);
        return rendered_w;
    }
    let is_md_heading = trimmed.starts_with("# ")
        || trimmed.starts_with("## ")
        || trimmed.starts_with("### ")
        || trimmed.starts_with("#### ");
    if is_md_heading && !is_hash_comment_path(path) {
        c.draw_text_semibold_clipped(x, y, max_w, s, heading_col);
        return rendered_w;
    }
    if trimmed.starts_with('#') {
        c.draw_text_clipped(x, y, max_w, s, comment_col, 1);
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
            c.draw_text_clipped(x, y, max_w, key_part, key_col, 1);
            let kw = text_width(key_part);
            if kw < max_w {
                c.draw_text_clipped(x + kw, y, max_w.saturating_sub(kw), "=", pal.fg_muted, 1);
            }
            let eq_end = kw + 8;
            if eq_end < max_w {
                let val_col = if val_part.starts_with('"') || val_part.starts_with('\'') {
                    str_col
                } else {
                    code_col
                };
                c.draw_text_clipped(x + eq_end, y, max_w.saturating_sub(eq_end), val_part, val_col, 1);
            }
            return rendered_w;
        }
    }

    c.draw_text_clipped(x, y, max_w, s, code_col, 1);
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
    let pal = active_glass_palette();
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

    const ED_R: usize = 9;
    // Translucent Apple Liquid Glass editor surface (`r=9`)
    c.fill_rounded_rect(ix, iy, iw, ih, ED_R, pal.editor_tint, pal.editor_alpha);

    // 1. Top Liquid Glass Toolbar clipped strictly inside `r=9` rounded corners (zero bleed!)
    let tb_h = if ih >= 160 { 24usize } else { 19usize };
    c.blend_rect_clipped_rounded(
        ix,
        iy,
        iw,
        ih,
        ED_R,
        ix + 1,
        iy + 1,
        iw.saturating_sub(2),
        tb_h.saturating_sub(1),
        pal.editor_bar_tint,
        pal.editor_bar_alpha,
    );
    c.blend_rect_clipped_rounded(
        ix,
        iy,
        iw,
        ih,
        ED_R,
        ix + 1,
        iy + tb_h,
        iw.saturating_sub(2),
        1,
        pal.divider_col,
        pal.divider_alpha.saturating_add(2),
    );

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
        } else if pal.is_light {
            (0xFFFFFF, 180u8, 0x94A3B8, 0x334155)
        } else {
            (0x0F172A, 168u8, 0xFFFFFF, 0xCBD5E1)
        };
        c.fill_rounded_rect(save_x, badge_y, save_w, badge_h, 5, save_bg, save_bg_a);
        c.stroke_rounded_rect(save_x, badge_y, save_w, badge_h, 5, save_bd, if dirty { 76 } else { 42 });
        c.draw_text_clipped(save_x + 5, badge_ty, save_w.saturating_sub(8), "Save", save_fg, 1);

        // [LN] mini badge
        let (ln_bg, ln_fg) = if pal.is_light {
            (0xDBEAFE, 0x1D4ED8)
        } else {
            (0x1D4ED8, 0xBFDBFE)
        };
        c.fill_rounded_rect(ln_x, badge_y, ln_w, badge_h, 5, ln_bg, if pal.is_light { 210 } else { 118 });
        c.stroke_rounded_rect(ln_x, badge_y, ln_w, badge_h, 5, 0x60A5FA, 64);
        c.draw_text_clipped(ln_x + 6, badge_ty, ln_w.saturating_sub(8), "LN", ln_fg, 1);

        ln_x.saturating_sub(ix + 11)
    } else if iw >= 112 {
        let ln_w = 26usize;
        let ln_x = ix + iw - 6 - ln_w;
        let (ln_bg, ln_fg) = if pal.is_light {
            (0xDBEAFE, 0x1D4ED8)
        } else {
            (0x1D4ED8, 0xBFDBFE)
        };
        c.fill_rounded_rect(ln_x, badge_y, ln_w, badge_h, 5, ln_bg, if pal.is_light { 210 } else { 118 });
        c.stroke_rounded_rect(ln_x, badge_y, ln_w, badge_h, 5, 0x60A5FA, 64);
        c.draw_text_clipped(ln_x + 5, badge_ty, ln_w.saturating_sub(8), "LN", ln_fg, 1);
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
        let fp_bg = if pal.is_light { 0xFFFFFF } else { 0x0B1528 };
        c.fill_rounded_rect(ix + 6, badge_y, pill_w, badge_h, badge_h / 2, fp_bg, 196);
        c.stroke_rounded_rect(ix + 6, badge_y, pill_w, badge_h, badge_h / 2, pal.border_col, pal.pill_border_alpha);
        let mut name_x = ix + 13;
        if dirty && pill_w >= 28 {
            let dot_cx = ((ix + 13) as i64) * 16 + 8;
            let dot_cy = ((badge_y as i64) * 16) + ((badge_h as i64) * 8);
            c.fill_circle_aa(dot_cx, dot_cy, 52, 0xF59E0B, 92);
            c.fill_circle_aa(dot_cx, dot_cy, 34, 0xFBBF24, 255);
            name_x = ix + 21;
        }
        let name_max = (ix + 6 + pill_w).saturating_sub(name_x + 5);
        c.draw_text_semibold_clipped(name_x, badge_ty, name_max, display_name, pal.fg_primary);
    }

    // 2. Bottom Status Bar clipped strictly inside `r=9` rounded corners (zero bleed!)
    let sb_h = if ih >= 112 { 18usize } else { 14usize };
    let sb_y = iy + ih.saturating_sub(sb_h);
    c.blend_rect_clipped_rounded(
        ix,
        iy,
        iw,
        ih,
        ED_R,
        ix + 1,
        sb_y,
        iw.saturating_sub(2),
        1,
        pal.divider_col,
        pal.divider_alpha,
    );
    c.blend_rect_clipped_rounded(
        ix,
        iy,
        iw,
        ih,
        ED_R,
        ix + 1,
        sb_y + 1,
        iw.saturating_sub(2),
        sb_h.saturating_sub(2),
        pal.editor_bar_tint,
        pal.editor_bar_alpha.saturating_add(14),
    );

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
    c.draw_text_clipped(ix + 8, sb_ty, avail_status_w, status_str, pal.fg_muted, 1);

    // 3. Left Line-Number Gutter clipped strictly inside `r=9` rounded corners + Syntax Editor Body
    let body_y = iy + tb_h + 1;
    let body_h = sb_y.saturating_sub(body_y);
    if body_h < 14 {
        c.stroke_rounded_rect(ix, iy, iw, ih, ED_R, pal.border_col, pal.border_alpha.min(44));
        return;
    }

    let gutter_w = if iw >= 148 { 30usize } else { 24usize };
    c.blend_rect_clipped_rounded(
        ix,
        iy,
        iw,
        ih,
        ED_R,
        ix + 1,
        body_y,
        gutter_w,
        body_h,
        pal.editor_gutter_tint,
        pal.editor_gutter_alpha,
    );
    c.blend_rect_clipped_rounded(
        ix,
        iy,
        iw,
        ih,
        ED_R,
        ix + 1 + gutter_w,
        body_y,
        1,
        body_h,
        pal.divider_col,
        pal.divider_alpha,
    );

    let line_h = if body_h >= 140 { 13usize } else { 11usize };
    let top_pad = 4usize;
    let max_vis = body_h.saturating_sub(top_pad + 2) / line_h;
    if max_vis == 0 {
        c.stroke_rounded_rect(ix, iy, iw, ih, ED_R, pal.border_col, pal.border_alpha.min(44));
        return;
    }
    let scroll_top = active_line.saturating_sub(max_vis);
    let text_x = ix + 1 + gutter_w + 7;
    let text_w = (ix + iw).saturating_sub(text_x + 6);
    let active_ln_col = if pal.is_light { 0x1D4ED8 } else { 0x93C5FD };

    if text.is_empty() {
        let ry = body_y + top_pad;
        let ty = ry + line_h.saturating_sub(8) / 2;
        c.blend_rect_clipped_rounded(ix, iy, iw, ih, ED_R, ix + 1, ry, iw.saturating_sub(2), line_h, 0x3B82F6, 36);
        c.blend_rect_clipped_rounded(ix, iy, iw, ih, ED_R, ix + 1, ry + 1, 2, line_h.saturating_sub(2), 0x60A5FA, 255);
        c.draw_text_clipped(ix + 6, ty, gutter_w.saturating_sub(6), "01", active_ln_col, 1);
        c.fill_rounded_rect(text_x, ty, 2, 8, 1, pal.accent_cyan, 240);
        c.draw_text_clipped(text_x + 6, ty, text_w.saturating_sub(6), "// Empty buffer", pal.fg_muted, 1);
        c.stroke_rounded_rect(ix, iy, iw, ih, ED_R, pal.border_col, pal.border_alpha.min(44));
        return;
    }

    for (slot, line_text) in text.lines().skip(scroll_top).take(max_vis).enumerate() {
        let line_no = scroll_top + slot + 1;
        let ry = body_y + top_pad + slot * line_h;
        let ty = ry + line_h.saturating_sub(8) / 2;
        let is_active = line_no == active_line;

        if is_active {
            c.blend_rect_clipped_rounded(ix, iy, iw, ih, ED_R, ix + 1, ry, iw.saturating_sub(2), line_h, 0x3B82F6, 36);
            c.blend_rect_clipped_rounded(ix, iy, iw, ih, ED_R, ix + 1, ry + 1, 2, line_h.saturating_sub(2), 0x60A5FA, 255);
        }

        let mut ln_buf = FixedBuf::<8>::new();
        let _ = write!(ln_buf, "{:02}", line_no);
        let ln_col = if is_active { active_ln_col } else { pal.fg_muted };
        c.draw_text_clipped(ix + 6, ty, gutter_w.saturating_sub(6), ln_buf.as_str(), ln_col, 1);

        let drawn_w = draw_syntax_line(c, text_x, ty, text_w, line_text, path);
        if is_active {
            let caret_x = text_x + drawn_w + 1;
            if caret_x + 2 < ix + iw.saturating_sub(3) {
                c.fill_rounded_rect(caret_x, ty, 2, 8, 1, pal.accent_cyan, 240);
            }
        }
    }

    c.stroke_rounded_rect(ix, iy, iw, ih, ED_R, pal.border_col, pal.border_alpha.min(44));
}

// ============================================================================
// Wave 2 (`v92.0.0`) 6 New Apple Liquid Glass App Renderers
// ============================================================================

fn draw_calculator_pane(
    c: &mut Canvas<'_>,
    x: usize,
    y: usize,
    w: usize,
    h: usize,
    _view: &ArmShellView<'_>,
) {
    if w < 64 || h < 52 {
        return;
    }
    let pal = active_glass_palette();
    let pad = 8usize.min(w / 16).max(4);
    let ix = x + pad;
    let iy = y + pad;
    let iw = w.saturating_sub(pad * 2);
    let ih = h.saturating_sub(pad * 2);
    if iw < 52 || ih < 44 {
        return;
    }

    // Snapshot calculator state without holding the spinlock while rasterizing
    let mut active_expr = FixedBuf::<CALC_EXPR_CAP>::new();
    let mut active_res = FixedBuf::<CALC_RES_CAP>::new();
    let mut tape = [CalcTapeEntry::empty(); CALC_HISTORY_CAP];
    let tape_count;
    {
        let _guard = CalcGuard::acquire();
        let st = unsafe { &mut *CALC_STATE.as_ptr() };
        st.ensure_initialized();
        let _ = active_expr.write_str(st.active_expr_str());
        let _ = active_res.write_str(st.active_res_str());
        tape_count = st.count.min(CALC_HISTORY_CAP);
        tape[..tape_count].copy_from_slice(&st.history[..tape_count]);
    }

    const CARD_R: usize = 9;
    c.fill_rounded_rect(ix, iy, iw, ih, CARD_R, pal.card_tint, pal.card_alpha.saturating_add(16));

    // Wide desktop splits a frosted 8-entry History Tape sidebar on the left
    let show_tape = iw >= 276 && ih >= 110;
    let tape_w = if show_tape {
        (iw * 36 / 100).clamp(96, 152)
    } else {
        0
    };

    if show_tape {
        c.blend_rect_clipped_rounded(
            ix,
            iy,
            iw,
            ih,
            CARD_R,
            ix + 1,
            iy + 1,
            tape_w,
            ih.saturating_sub(2),
            pal.sidebar_tint,
            pal.sidebar_alpha.saturating_add(18),
        );
        c.blend_rect_clipped_rounded(
            ix,
            iy,
            iw,
            ih,
            CARD_R,
            ix + 1 + tape_w,
            iy + 1,
            1,
            ih.saturating_sub(2),
            pal.divider_col,
            pal.divider_alpha,
        );
        c.draw_text_semibold_clipped(
            ix + 8,
            iy + 8,
            tape_w.saturating_sub(14),
            crate::cjk_ime::tr("History Tape", "计算记录"),
            pal.fg_secondary,
        );
        c.blend_rect(
            ix + 8,
            iy + 21,
            tape_w.saturating_sub(14),
            1,
            pal.divider_col,
            pal.divider_alpha,
        );
        let row_h = if ih >= 220 { 24usize } else { 18usize };
        let mut ry = iy + 25;
        let max_y = iy + ih.saturating_sub(6);
        for idx in (0..tape_count).rev() {
            if ry + 12 > max_y {
                break;
            }
            let entry = &tape[idx];
            let mut row_s = FixedBuf::<48>::new();
            let _ = write!(row_s, "{} = {}", entry.expr_str(), entry.res_str());
            let is_latest = idx + 1 == tape_count;
            if is_latest {
                c.fill_rounded_rect(
                    ix + 6,
                    ry.saturating_sub(2),
                    tape_w.saturating_sub(10),
                    row_h.saturating_sub(2),
                    5,
                    0xFF9F0A,
                    38,
                );
            }
            c.draw_text_clipped(
                ix + 9,
                ry + 2,
                tape_w.saturating_sub(16),
                row_s.as_str(),
                if is_latest { pal.fg_primary } else { pal.fg_muted },
                1,
            );
            ry += row_h;
        }
    }

    let calc_x = ix + if show_tape { tape_w + 4 } else { 2 };
    let calc_w = iw.saturating_sub(if show_tape { tape_w + 6 } else { 4 });
    if calc_w < 44 {
        c.stroke_rounded_rect(ix, iy, iw, ih, CARD_R, pal.border_col, pal.border_alpha.min(48));
        return;
    }

    // 1. Top LCD Readout + Mini History Strip (clipped cleanly inside top CARD_R)
    let lcd_h = (ih * 27 / 100).clamp(26, 62);
    let lcd_tint = if pal.is_light { 0xE2E8F0 } else { 0x050A15 };
    c.blend_rect_clipped_rounded(
        ix,
        iy,
        iw,
        ih,
        CARD_R,
        calc_x,
        iy + 1,
        calc_w,
        lcd_h,
        lcd_tint,
        if pal.is_light { 164 } else { 196 },
    );
    c.blend_rect_clipped_rounded(
        ix,
        iy,
        iw,
        ih,
        CARD_R,
        calc_x,
        iy + 1 + lcd_h,
        calc_w,
        1,
        pal.divider_col,
        pal.divider_alpha,
    );

    // Subtle history strip inside top of LCD
    let mut expr_line = FixedBuf::<52>::new();
    let _ = write!(expr_line, "{} =", active_expr.as_str());
    let expr_str = expr_line.as_str();
    let expr_w = text_width(expr_str);
    let expr_x = (calc_x + calc_w).saturating_sub(expr_w + 8).max(calc_x + 6);
    c.draw_text_clipped(
        expr_x,
        iy + 5,
        (calc_x + calc_w).saturating_sub(expr_x + 4),
        expr_str,
        pal.fg_muted,
        1,
    );

    // Main numeric LCD readout (uses SDF vector digits when pure digits & tall enough)
    let res_str = active_res.as_str();
    let pure_digits = !res_str.is_empty() && res_str.bytes().all(|b| b.is_ascii_digit());
    let res_y_area = iy + 16;
    let res_h_avail = (iy + lcd_h).saturating_sub(res_y_area + 2);
    if pure_digits && res_h_avail >= 16 {
        let dh = res_h_avail.clamp(14, 24);
        let vw = crate::icons::vector_digits_width(dh, res_str);
        if vw + 14 <= calc_w {
            let vx = (calc_x + calc_w).saturating_sub(vw + 8);
            let vy = res_y_area + res_h_avail.saturating_sub(dh) / 2;
            crate::icons::draw_vector_digits_aa(
                c.fb,
                c.stride,
                c.h,
                vx,
                vy,
                dh,
                res_str,
                pal.fg_primary,
                255,
            );
        } else {
            let tw = text_width(res_str);
            let tx = (calc_x + calc_w).saturating_sub(tw + 8).max(calc_x + 6);
            c.draw_text_semibold_clipped(
                tx,
                res_y_area + res_h_avail.saturating_sub(8) / 2,
                calc_w.saturating_sub(12),
                res_str,
                pal.fg_primary,
            );
        }
    } else {
        let tw = text_width(res_str);
        let tx = (calc_x + calc_w).saturating_sub(tw + 8).max(calc_x + 6);
        let ty = res_y_area + res_h_avail.saturating_sub(8) / 2;
        c.draw_text_semibold_clipped(tx, ty, calc_w.saturating_sub(12), res_str, pal.fg_primary);
    }

    // 2. 4x5 Apple Liquid Glass Keypad Grid (dark-slate digits + bright-orange right operators)
    let grid_x = calc_x + 5;
    let grid_y = iy + lcd_h + 6;
    let grid_w = calc_w.saturating_sub(10);
    let grid_h = (iy + ih).saturating_sub(grid_y + 5);
    if grid_w < 36 || grid_h < 30 {
        c.stroke_rounded_rect(ix, iy, iw, ih, CARD_R, pal.border_col, pal.border_alpha.min(48));
        return;
    }

    let gap_x = if grid_w >= 160 { 6usize } else { 3usize };
    let gap_y = if grid_h >= 120 { 5usize } else { 3usize };
    let btn_w = grid_w.saturating_sub(gap_x * 3) / 4;
    let btn_h = grid_h.saturating_sub(gap_y * 4) / 5;
    if btn_w < 6 || btn_h < 6 {
        c.stroke_rounded_rect(ix, iy, iw, ih, CARD_R, pal.border_col, pal.border_alpha.min(48));
        return;
    }
    let btn_r = (btn_h / 2).min(btn_w / 2).clamp(3, 12);

    let (util_bg, util_fg) = if pal.is_light {
        (0xCBD5E1, 0x0F172A)
    } else {
        (0x64748B, 0xF8FAFC)
    };
    let (digit_bg, digit_fg) = if pal.is_light {
        (0xE2E8F0, 0x0F172A)
    } else {
        (0x334155, 0xF8FAFC)
    };
    let op_bg = 0xFF9F0A;
    let op_fg = 0xFFFFFF;

    let rows: [[&str; 4]; 4] = [
        ["AC", "+/-", "%", "/"],
        ["7", "8", "9", "*"],
        ["4", "5", "6", "-"],
        ["1", "2", "3", "+"],
    ];

    for (r_idx, row_labels) in rows.iter().enumerate() {
        let by = grid_y + r_idx * (btn_h + gap_y);
        for (c_idx, &lbl) in row_labels.iter().enumerate() {
            let bx = grid_x + c_idx * (btn_w + gap_x);
            let (bg, bg_a, fg) = if c_idx == 3 {
                (op_bg, 240u8, op_fg)
            } else if r_idx == 0 {
                (util_bg, 215u8, util_fg)
            } else {
                (digit_bg, 215u8, digit_fg)
            };
            c.fill_rounded_rect(bx, by, btn_w, btn_h, btn_r, bg, bg_a);
            c.stroke_rounded_rect(bx, by, btn_w, btn_h, btn_r, 0xFFFFFF, if c_idx == 3 { 72 } else { 36 });
            if btn_h >= 10 {
                let lw = text_width(lbl);
                let lx = bx + btn_w.saturating_sub(lw) / 2;
                let ly = by + btn_h.saturating_sub(8) / 2;
                c.draw_text_semibold_clipped(lx, ly, btn_w.saturating_sub(2), lbl, fg);
            }
        }
    }

    // Row 4: Wide `0` pill (2 cols) + `.` + bright-orange `=` pill
    let by4 = grid_y + 4 * (btn_h + gap_y);
    let zero_w = btn_w * 2 + gap_x;
    c.fill_rounded_rect(grid_x, by4, zero_w, btn_h, btn_r, digit_bg, 215);
    c.stroke_rounded_rect(grid_x, by4, zero_w, btn_h, btn_r, 0xFFFFFF, 36);
    if btn_h >= 10 {
        let ly = by4 + btn_h.saturating_sub(8) / 2;
        c.draw_text_semibold_clipped(grid_x + btn_w / 2, ly, zero_w.saturating_sub(4), "0", digit_fg);
    }

    let dot_x = grid_x + 2 * (btn_w + gap_x);
    c.fill_rounded_rect(dot_x, by4, btn_w, btn_h, btn_r, digit_bg, 215);
    c.stroke_rounded_rect(dot_x, by4, btn_w, btn_h, btn_r, 0xFFFFFF, 36);
    if btn_h >= 10 {
        let lw = text_width(".");
        c.draw_text_semibold_clipped(
            dot_x + btn_w.saturating_sub(lw) / 2,
            by4 + btn_h.saturating_sub(8) / 2,
            btn_w.saturating_sub(2),
            ".",
            digit_fg,
        );
    }

    let eq_x = grid_x + 3 * (btn_w + gap_x);
    c.fill_rounded_rect(eq_x, by4, btn_w, btn_h, btn_r, op_bg, 245);
    c.stroke_rounded_rect(eq_x, by4, btn_w, btn_h, btn_r, 0xFFFFFF, 82);
    if btn_h >= 10 {
        let lw = text_width("=");
        c.draw_text_semibold_clipped(
            eq_x + btn_w.saturating_sub(lw) / 2,
            by4 + btn_h.saturating_sub(8) / 2,
            btn_w.saturating_sub(2),
            "=",
            op_fg,
        );
    }

    c.stroke_rounded_rect(ix, iy, iw, ih, CARD_R, pal.border_col, pal.border_alpha.min(48));
}

fn draw_calendar_pane(
    c: &mut Canvas<'_>,
    x: usize,
    y: usize,
    w: usize,
    h: usize,
    view: &ArmShellView<'_>,
) {
    if w < 64 || h < 52 {
        return;
    }
    let pal = active_glass_palette();
    let pad = 8usize.min(w / 16).max(4);
    let ix = x + pad;
    let iy = y + pad;
    let iw = w.saturating_sub(pad * 2);
    let ih = h.saturating_sub(pad * 2);
    if iw < 52 || ih < 44 {
        return;
    }

    let year;
    let month;
    let today;
    let mut events = [CalendarEvent::empty(); CAL_EVENTS_CAP];
    let ev_count;
    {
        let _guard = CalendarGuard::acquire();
        let st = unsafe { &mut *CALENDAR_STATE.as_ptr() };
        st.ensure_initialized();
        year = st.year;
        month = st.month;
        today = st.today;
        ev_count = st.count.min(CAL_EVENTS_CAP);
        events[..ev_count].copy_from_slice(&st.events[..ev_count]);
    }

    const CARD_R: usize = 9;
    c.fill_rounded_rect(ix, iy, iw, ih, CARD_R, pal.card_tint, pal.card_alpha.saturating_add(12));

    // 1. Top Month/Year Header clipped inside `r=9`
    let hdr_h = if ih >= 160 { 24usize } else { 19usize };
    c.blend_rect_clipped_rounded(
        ix,
        iy,
        iw,
        ih,
        CARD_R,
        ix + 1,
        iy + 1,
        iw.saturating_sub(2),
        hdr_h.saturating_sub(1),
        pal.editor_bar_tint,
        pal.editor_bar_alpha,
    );
    c.blend_rect_clipped_rounded(
        ix,
        iy,
        iw,
        ih,
        CARD_R,
        ix + 1,
        iy + hdr_h,
        iw.saturating_sub(2),
        1,
        pal.divider_col,
        pal.divider_alpha,
    );
    let hdr_ty = iy + hdr_h.saturating_sub(8) / 2;
    let month_lbl = crate::cjk_ime::tr("May 2026", "2026年5月");
    c.draw_text_semibold_clipped(ix + 10, hdr_ty, iw.saturating_sub(80), month_lbl, pal.fg_primary);

    let mut ev_badge = FixedBuf::<20>::new();
    let _ = write!(ev_badge, "{} {}", ev_count, crate::cjk_ime::tr("events", "日程"));
    let bw = text_width(ev_badge.as_str()) + 12;
    if iw > bw + 72 {
        let bx = ix + iw - bw - 6;
        let bh = hdr_h.saturating_sub(6).clamp(11, 16);
        let by = iy + hdr_h.saturating_sub(bh) / 2;
        c.fill_rounded_rect(bx, by, bw, bh, bh / 2, 0xEF4444, 58);
        c.stroke_rounded_rect(bx, by, bw, bh, bh / 2, 0xF87171, 84);
        c.draw_text_clipped(bx + 6, by + bh.saturating_sub(8) / 2, bw.saturating_sub(8), ev_badge.as_str(), pal.fg_primary, 1);
    }

    // 2. Bottom 4-City World Clock Strip clipped inside bottom `r=9`
    let wc_h = if ih >= 150 { 32usize } else if ih >= 100 { 24usize } else { 0usize };
    let wc_y = iy + ih.saturating_sub(wc_h);
    if wc_h > 0 {
        c.blend_rect_clipped_rounded(
            ix,
            iy,
            iw,
            ih,
            CARD_R,
            ix + 1,
            wc_y,
            iw.saturating_sub(2),
            1,
            pal.divider_col,
            pal.divider_alpha,
        );
        c.blend_rect_clipped_rounded(
            ix,
            iy,
            iw,
            ih,
            CARD_R,
            ix + 1,
            wc_y + 1,
            iw.saturating_sub(2),
            wc_h.saturating_sub(2),
            pal.editor_bar_tint,
            pal.editor_bar_alpha.saturating_add(12),
        );

        let elapsed_mins = (view.uptime_ms / 60_000) as i32;
        let base_utc_mins: i32 = 16 * 60 + 41 + elapsed_mins;
        let cities: [(&str, &str, i32, u32); 4] = [
            ("Cupertino", "库比蒂诺", -7 * 60, pal.accent_cyan),
            ("Beijing", "北京", 8 * 60, pal.accent_amber),
            ("Tokyo", "东京", 9 * 60, pal.accent_red),
            ("London", "伦敦", 0, pal.accent_green),
        ];
        let slot_w = iw.saturating_sub(8) / 4;
        for (ci, &(en, zh, off_m, col)) in cities.iter().enumerate() {
            let cx = ix + 4 + ci * slot_w;
            let local_m = ((base_utc_mins + off_m) % 1440 + 1440) % 1440;
            let hh = local_m / 60;
            let mm = local_m % 60;
            let mut t_buf = FixedBuf::<8>::new();
            let _ = write!(t_buf, "{:02}:{:02}", hh, mm);
            if wc_h >= 28 {
                let city_name = if slot_w >= 54 {
                    crate::cjk_ime::tr(en, zh)
                } else {
                    match ci {
                        0 => "CUP",
                        1 => "BJS",
                        2 => "TYO",
                        _ => "LON",
                    }
                };
                c.draw_text_clipped(cx + 4, wc_y + 5, slot_w.saturating_sub(6), city_name, pal.fg_muted, 1);
                c.draw_text_semibold_clipped(cx + 4, wc_y + 17, slot_w.saturating_sub(6), t_buf.as_str(), col);
            } else {
                let tag = match ci {
                    0 => "CU",
                    1 => "BJ",
                    2 => "TY",
                    _ => "LN",
                };
                let mut compact = FixedBuf::<12>::new();
                let _ = write!(compact, "{} {}", tag, t_buf.as_str());
                c.draw_text_clipped(cx + 2, wc_y + wc_h.saturating_sub(8) / 2, slot_w.saturating_sub(3), compact.as_str(), col, 1);
            }
            if ci < 3 {
                c.blend_rect(cx + slot_w, wc_y + 5, 1, wc_h.saturating_sub(10), pal.divider_col, pal.divider_alpha);
            }
        }
    }

    // 3. Sakamoto Month Grid (+ Right Reminders Pane on wider Desktop)
    let body_y = iy + hdr_h + 4;
    let body_h = wc_y.saturating_sub(body_y + 4);
    if body_h < 28 {
        c.stroke_rounded_rect(ix, iy, iw, ih, CARD_R, pal.border_col, pal.border_alpha.min(48));
        return;
    }

    let split_rem = iw >= 252;
    let cal_w = if split_rem { (iw * 56) / 100 } else { iw.saturating_sub(8) };
    let cal_x = ix + 4;
    let col_w = (cal_w / 7).max(8);

    // Weekday headers (`Su Mo Tu We Th Fr Sa`)
    let dow_labels = if col_w >= 20 {
        ["Su", "Mo", "Tu", "We", "Th", "Fr", "Sa"]
    } else {
        ["S", "M", "T", "W", "T", "F", "S"]
    };
    for (di, &dl) in dow_labels.iter().enumerate() {
        let dx = cal_x + di * col_w;
        let lx = dx + col_w.saturating_sub(text_width(dl)) / 2;
        let col = if di == 0 || di == 6 { pal.accent_red } else { pal.fg_muted };
        c.draw_text_clipped(lx, body_y, col_w, dl, col, 1);
    }

    let first_dow = sakamoto_dow(year, month, 1);
    let total_days = days_in_month(year, month) as usize;
    let total_cells = first_dow + total_days;
    let num_rows = total_cells.div_ceil(7).clamp(4, 6);
    let grid_y0 = body_y + 12;
    let grid_h = body_h.saturating_sub(14);
    let row_h = (grid_h / num_rows).max(10);
    let dot_colors = [pal.accent_cyan, pal.accent_green, pal.accent_amber, pal.accent_purple];

    for day in 1..=total_days {
        let cell = first_dow + (day - 1);
        let row = cell / 7;
        let col = cell % 7;
        let cx = cal_x + col * col_w;
        let cy = grid_y0 + row * row_h;
        if cy + 8 > body_y + body_h {
            break;
        }
        let is_today = day as u8 == today;
        let mut d_buf = FixedBuf::<4>::new();
        let _ = write!(d_buf, "{}", day);
        let ds = d_buf.as_str();
        let tw = text_width(ds);

        if is_today {
            let badge_r = (row_h.min(col_w) / 2).clamp(6, 10);
            let bcx_q4 = ((cx + col_w / 2) as i64) * 16;
            let bcy_q4 = ((cy + row_h / 2) as i64) * 16;
            c.fill_circle_aa(bcx_q4, bcy_q4, (badge_r as i64) * 16, 0xFF3B30, 245);
        }

        let tx = cx + col_w.saturating_sub(tw) / 2;
        let ty = cy + row_h.saturating_sub(8) / 2;
        let fg = if is_today {
            0xFFFFFF
        } else if col == 0 || col == 6 {
            pal.fg_muted
        } else {
            pal.fg_primary
        };
        c.draw_text_clipped(tx, ty, col_w, ds, fg, 1);

        // Event indicator dot beneath days that have reminders
        let mut ev_col_idx: Option<u8> = None;
        for ev in &events[..ev_count] {
            if ev.day == day as u8 {
                ev_col_idx = Some(ev.color_idx);
                break;
            }
        }
        if let Some(ci) = ev_col_idx {
            if row_h >= 13 {
                let dcx = ((cx + col_w / 2) as i64) * 16;
                let dcy = ((cy + row_h.saturating_sub(2)) as i64) * 16;
                let dot_c = if is_today {
                    0xFFFFFF
                } else {
                    dot_colors[(ci as usize) % dot_colors.len()]
                };
                c.fill_circle_aa(dcx, dcy, 24, dot_c, 240);
            }
        }
    }

    // Right Reminders List Pane when wide enough
    if split_rem {
        let rem_x = cal_x + cal_w + 6;
        let rem_w = (ix + iw).saturating_sub(rem_x + 6);
        if rem_w >= 64 {
            c.fill_rounded_rect(rem_x, body_y, rem_w, body_h, 8, pal.sidebar_tint, pal.sidebar_alpha.saturating_add(36));
            c.stroke_rounded_rect(rem_x, body_y, rem_w, body_h, 8, pal.border_col, pal.border_alpha.min(40));
            c.draw_text_semibold_clipped(
                rem_x + 8,
                body_y + 6,
                rem_w.saturating_sub(14),
                crate::cjk_ime::tr("Reminders", "提醒事项"),
                pal.accent_amber,
            );
            c.blend_rect(rem_x + 8, body_y + 18, rem_w.saturating_sub(16), 1, pal.divider_col, pal.divider_alpha);

            let item_h = if body_h >= 130 { 22usize } else { 17usize };
            let mut ry = body_y + 22;
            for ev in &events[..ev_count] {
                if ry + 11 > body_y + body_h.saturating_sub(4) {
                    break;
                }
                let col = dot_colors[(ev.color_idx as usize) % dot_colors.len()];
                let dcx = ((rem_x + 11) as i64) * 16;
                let dcy = ((ry + 5) as i64) * 16;
                c.fill_circle_aa(dcx, dcy, 38, col, if ev.done { 235 } else { 150 });
                if !ev.done {
                    c.fill_circle_aa(dcx, dcy, 20, pal.card_tint, 240);
                }
                let mut line = FixedBuf::<52>::new();
                let _ = write!(line, "D{:02} {}", ev.day, ev.title_str());
                c.draw_text_clipped(
                    rem_x + 19,
                    ry + 1,
                    rem_w.saturating_sub(24),
                    line.as_str(),
                    if ev.done { pal.fg_muted } else { pal.fg_primary },
                    1,
                );
                ry += item_h;
            }
        }
    }

    c.stroke_rounded_rect(ix, iy, iw, ih, CARD_R, pal.border_col, pal.border_alpha.min(48));
}

fn draw_notes_pane(
    c: &mut Canvas<'_>,
    x: usize,
    y: usize,
    w: usize,
    h: usize,
    _view: &ArmShellView<'_>,
) {
    if w < 64 || h < 52 {
        return;
    }
    let pal = active_glass_palette();
    let pad = 8usize.min(w / 16).max(4);
    let ix = x + pad;
    let iy = y + pad;
    let iw = w.saturating_sub(pad * 2);
    let ih = h.saturating_sub(pad * 2);
    if iw < 52 || ih < 44 {
        return;
    }

    let mut notes = [NoteEntry::empty(); NOTES_CAP];
    let count;
    let active_idx;
    {
        let _guard = NotesGuard::acquire();
        let st = unsafe { &mut *NOTES_STATE.as_ptr() };
        st.ensure_initialized();
        count = st.count.min(NOTES_CAP);
        active_idx = st.active_idx.min(count.saturating_sub(1));
        notes[..count].copy_from_slice(&st.items[..count]);
    }

    const CARD_R: usize = 9;
    c.fill_rounded_rect(ix, iy, iw, ih, CARD_R, pal.editor_tint, pal.editor_alpha);

    // 1. Apple Notes Amber-Accented Top Toolbar clipped inside `r=9`
    let tb_h = if ih >= 160 { 24usize } else { 19usize };
    c.blend_rect_clipped_rounded(
        ix,
        iy,
        iw,
        ih,
        CARD_R,
        ix + 1,
        iy + 1,
        iw.saturating_sub(2),
        tb_h.saturating_sub(1),
        pal.editor_bar_tint,
        pal.editor_bar_alpha,
    );
    c.blend_rect_clipped_rounded(
        ix,
        iy,
        iw,
        ih,
        CARD_R,
        ix + 1,
        iy + 1,
        iw.saturating_sub(2),
        3,
        0xF59E0B,
        215,
    );
    c.blend_rect_clipped_rounded(
        ix,
        iy,
        iw,
        ih,
        CARD_R,
        ix + 1,
        iy + tb_h,
        iw.saturating_sub(2),
        1,
        pal.divider_col,
        pal.divider_alpha,
    );

    let tb_ty = iy + tb_h.saturating_sub(8) / 2 + 1;
    let mut hdr = FixedBuf::<32>::new();
    let _ = write!(hdr, "{} ({})", crate::cjk_ime::tr("Notes", "备忘录"), count);
    c.draw_text_semibold_clipped(ix + 10, tb_ty, iw.saturating_sub(72), hdr.as_str(), pal.accent_amber);

    // Live VFS Synced pill
    let vfs_lbl = "VFS";
    let vw = text_width(vfs_lbl) + 14;
    if iw > vw + 72 {
        let vx = ix + iw - vw - 6;
        let vh = tb_h.saturating_sub(7).clamp(10, 15);
        let vy = iy + tb_h.saturating_sub(vh) / 2 + 1;
        c.fill_rounded_rect(vx, vy, vw, vh, vh / 2, 0x10B981, 64);
        c.stroke_rounded_rect(vx, vy, vw, vh, vh / 2, 0x34D399, 96);
        c.draw_text_clipped(vx + 7, vy + vh.saturating_sub(8) / 2, vw.saturating_sub(8), vfs_lbl, pal.accent_green, 1);
    }

    // 2. Bottom VFS Persistence Status Bar clipped inside bottom `r=9`
    let sb_h = if ih >= 112 { 17usize } else { 13usize };
    let sb_y = iy + ih.saturating_sub(sb_h);
    c.blend_rect_clipped_rounded(
        ix,
        iy,
        iw,
        ih,
        CARD_R,
        ix + 1,
        sb_y,
        iw.saturating_sub(2),
        1,
        pal.divider_col,
        pal.divider_alpha,
    );
    c.blend_rect_clipped_rounded(
        ix,
        iy,
        iw,
        ih,
        CARD_R,
        ix + 1,
        sb_y + 1,
        iw.saturating_sub(2),
        sb_h.saturating_sub(2),
        pal.editor_bar_tint,
        pal.editor_bar_alpha.saturating_add(12),
    );
    let active_note = if count > 0 { &notes[active_idx] } else { &notes[0] };
    let mut sb_txt = FixedBuf::<72>::new();
    let _ = write!(
        sb_txt,
        "{} \u{00B7} {} B",
        active_note.vfs_path_str(),
        active_note.body_len
    );
    c.draw_text_clipped(ix + 8, sb_y + sb_h.saturating_sub(8) / 2, iw.saturating_sub(16), sb_txt.as_str(), pal.fg_muted, 1);

    // 3. Multi-Note Sidebar + Markdown Checklist/Heading Body
    let body_y = iy + tb_h + 1;
    let body_h = sb_y.saturating_sub(body_y);
    if body_h < 18 {
        c.stroke_rounded_rect(ix, iy, iw, ih, CARD_R, pal.border_col, pal.border_alpha.min(48));
        return;
    }

    let show_sb = iw >= 184;
    let sb_w = if show_sb { (iw * 34 / 100).clamp(68, 128) } else { 0 };
    if show_sb {
        c.blend_rect_clipped_rounded(
            ix,
            iy,
            iw,
            ih,
            CARD_R,
            ix + 1,
            body_y,
            sb_w,
            body_h,
            pal.sidebar_tint,
            pal.sidebar_alpha.saturating_add(16),
        );
        c.blend_rect_clipped_rounded(
            ix,
            iy,
            iw,
            ih,
            CARD_R,
            ix + 1 + sb_w,
            body_y,
            1,
            body_h,
            pal.divider_col,
            pal.divider_alpha,
        );
        let item_h = if body_h >= 120 { 22usize } else { 17usize };
        let mut ny = body_y + 4;
        for (ni, note) in notes[..count].iter().enumerate() {
            if ny + item_h > body_y + body_h {
                break;
            }
            let is_sel = ni == active_idx;
            if is_sel {
                c.fill_rounded_rect(ix + 5, ny, sb_w.saturating_sub(8), item_h.saturating_sub(2), 6, 0xF59E0B, 198);
                draw_top_specular_rim_slice(c.fb, c.stride, c.h, ix + 5, ny, sb_w.saturating_sub(8), 6, 56);
            }
            c.draw_text_clipped(
                ix + 9,
                ny + item_h.saturating_sub(10) / 2,
                sb_w.saturating_sub(14),
                note.title_str(),
                if is_sel { 0x0F172A } else { pal.fg_secondary },
                1,
            );
            ny += item_h;
        }
    }

    let ed_x = ix + if show_sb { sb_w + 9 } else { 9 };
    let ed_w = (ix + iw).saturating_sub(ed_x + 8);
    if ed_w < 24 {
        c.stroke_rounded_rect(ix, iy, iw, ih, CARD_R, pal.border_col, pal.border_alpha.min(48));
        return;
    }

    let mut ly = body_y + 6;
    let line_h = if body_h >= 130 { 15usize } else { 12usize };
    let y_max = body_y + body_h.saturating_sub(4);

    // Note title header
    c.draw_text_semibold_clipped(ed_x, ly, ed_w, active_note.title_str(), pal.fg_primary);
    ly += line_h;
    if ly < y_max {
        c.blend_rect(ed_x, ly.saturating_sub(2), ed_w, 1, pal.divider_col, pal.divider_alpha);
        ly += 3;
    }

    // Markdown renderer: headings (`#`), checked (`- [x]`), unchecked (`- [ ]`), bullets (`- `)
    for raw_line in active_note.body_str().lines() {
        if ly + 8 > y_max {
            break;
        }
        let t = raw_line.trim_start();
        if t.is_empty() {
            ly += line_h / 2;
            continue;
        }
        if let Some(rest) = t.strip_prefix("## ").or_else(|| t.strip_prefix("# ")) {
            c.draw_text_semibold_clipped(ed_x, ly, ed_w, rest, pal.accent_amber);
        } else if let Some(rest) = t
            .strip_prefix("- [x] ")
            .or_else(|| t.strip_prefix("- [X] "))
            .or_else(|| t.strip_prefix("* [x] "))
        {
            let cx = ((ed_x + 4) as i64) * 16;
            let cy = ((ly + 4) as i64) * 16;
            c.fill_circle_aa(cx, cy, 56, 0x10B981, 245);
            c.fill_circle_aa(cx, cy, 22, 0xFFFFFF, 245);
            c.draw_text_clipped(ed_x + 13, ly, ed_w.saturating_sub(13), rest, pal.fg_muted, 1);
        } else if let Some(rest) = t.strip_prefix("- [ ] ").or_else(|| t.strip_prefix("* [ ] ")) {
            let cx = ((ed_x + 4) as i64) * 16;
            let cy = ((ly + 4) as i64) * 16;
            c.fill_circle_aa(cx, cy, 56, 0xF59E0B, 220);
            c.fill_circle_aa(cx, cy, 34, pal.editor_tint, 245);
            c.draw_text_clipped(ed_x + 13, ly, ed_w.saturating_sub(13), rest, pal.fg_primary, 1);
        } else if let Some(rest) = t.strip_prefix("- ").or_else(|| t.strip_prefix("* ")) {
            let cx = ((ed_x + 4) as i64) * 16;
            let cy = ((ly + 4) as i64) * 16;
            c.fill_circle_aa(cx, cy, 26, pal.accent_amber, 235);
            c.draw_text_clipped(ed_x + 11, ly, ed_w.saturating_sub(11), rest, pal.fg_secondary, 1);
        } else {
            c.draw_text_clipped(ed_x, ly, ed_w, t, pal.fg_secondary, 1);
        }
        ly += line_h;
    }

    c.stroke_rounded_rect(ix, iy, iw, ih, CARD_R, pal.border_col, pal.border_alpha.min(48));
}

fn draw_settings_pane(
    c: &mut Canvas<'_>,
    x: usize,
    y: usize,
    w: usize,
    h: usize,
    view: &ArmShellView<'_>,
) {
    if w < 64 || h < 52 {
        return;
    }
    let pal = active_glass_palette();
    let pad = 8usize.min(w / 16).max(4);
    let ix = x + pad;
    let iy = y + pad;
    let iw = w.saturating_sub(pad * 2);
    let ih = h.saturating_sub(pad * 2);
    if iw < 52 || ih < 44 {
        return;
    }

    const CARD_R: usize = 9;
    c.fill_rounded_rect(ix, iy, iw, ih, CARD_R, pal.card_tint, pal.card_alpha.saturating_add(10));

    let active_cat = (SETTINGS_ACTIVE_CAT.load(Ordering::Relaxed) as usize) % 6;
    let scale_x100 = crate::gpu::active_hidpi_scale_x100();
    let pwr = crate::soc::power_telemetry();
    let wp_name = crate::ui::current_wallpaper_name();
    let th_name = crate::ui::current_glass_theme_name();
    let loc_name = match crate::cjk_ime::current_locale() {
        crate::cjk_ime::ArmLocale::En => "EN",
        crate::cjk_ime::ArmLocale::Zh => "ZH",
    };

    let show_sb = iw >= 196;
    let sb_w = if show_sb { (iw * 36 / 100).clamp(84, 136) } else { 0 };
    if show_sb {
        c.blend_rect_clipped_rounded(
            ix,
            iy,
            iw,
            ih,
            CARD_R,
            ix + 1,
            iy + 1,
            sb_w,
            ih.saturating_sub(2),
            pal.sidebar_tint,
            pal.sidebar_alpha.saturating_add(20),
        );
        c.blend_rect_clipped_rounded(
            ix,
            iy,
            iw,
            ih,
            CARD_R,
            ix + 1 + sb_w,
            iy + 1,
            1,
            ih.saturating_sub(2),
            pal.divider_col,
            pal.divider_alpha,
        );

        let cats: [(&str, &str, u32, SfGlyph); 6] = [
            ("Display", "显示", 0x0A84FF, SfGlyph::SunMax),
            ("Appearance", "外观", 0xBF5AF2, SfGlyph::ContrastHalf),
            ("Language", "语言", 0x32ADE6, SfGlyph::Globe),
            ("Network", "网络", 0x30D158, SfGlyph::Wifi),
            ("Battery & SoC", "电池芯片", 0xFF9F0A, SfGlyph::CpuChip),
            ("About", "关于本机", 0x64748B, SfGlyph::InfoCircle),
        ];
        let item_h = ((ih.saturating_sub(10)) / 6).clamp(16, 26);
        let badge_sz = if item_h >= 18 {
            16usize
        } else {
            item_h.saturating_sub(2).max(12)
        };
        let badge_r = if badge_sz >= 16 { 4usize } else { (badge_sz / 4).max(2) };
        let mut cy = iy + 6;
        for (ci, &(en, zh, col, glyph)) in cats.iter().enumerate() {
            if cy + item_h > iy + ih.saturating_sub(3) {
                break;
            }
            let is_sel = ci == active_cat;
            let pill_h = item_h.saturating_sub(2);
            if is_sel {
                // Crisp Sequoia rounded-pill active highlight (`r = 6`)
                c.fill_rounded_rect(ix + 5, cy, sb_w.saturating_sub(8), pill_h, 6, 0x0A84FF, 224);
                draw_top_specular_rim_slice(c.fb, c.stride, c.h, ix + 5, cy, sb_w.saturating_sub(8), 6, 56);
                c.stroke_rounded_rect(ix + 5, cy, sb_w.saturating_sub(8), pill_h, 6, 0x93C5FD, 68);
            }
            // macOS Sequoia 16x16 colored rounded-square (`r = 4`) SDF badge
            let bx = ix + 8;
            let by = cy + pill_h.saturating_sub(badge_sz) / 2;
            let badge_top = blend_pixel(col, 0xFFFFFF, 34);
            c.fill_rounded_rect_vgrad(bx, by, badge_sz, badge_sz, badge_r, badge_top, col);
            draw_top_specular_rim_slice(c.fb, c.stride, c.h, bx, by, badge_sz, badge_r, 76);
            c.stroke_rounded_rect(bx, by, badge_sz, badge_sz, badge_r, 0xFFFFFF, 58);
            let sym_sz = badge_sz.saturating_sub(4).max(10);
            let sym_off = badge_sz.saturating_sub(sym_sz) / 2;
            draw_sf_glyph_slice(c.fb, c.stride, c.h, bx + sym_off, by + sym_off, sym_sz, glyph, 0xFFFFFF);

            let tx = bx + badge_sz + 5;
            let ty = cy + pill_h.saturating_sub(8) / 2;
            let tmax = (ix + sb_w).saturating_sub(tx + 4);
            if is_sel {
                c.draw_text_semibold_clipped(tx, ty, tmax, crate::cjk_ime::tr(en, zh), 0xFFFFFF);
            } else {
                c.draw_text_clipped(tx, ty, tmax, crate::cjk_ime::tr(en, zh), pal.fg_secondary, 1);
            }
            cy += item_h;
        }
    }

    // Right Apple Inset Grouped Settings Surface
    let gx = ix + if show_sb { sb_w + 8 } else { 8 };
    let gw = (ix + iw).saturating_sub(gx + 8);
    if gw < 44 {
        c.stroke_rounded_rect(ix, iy, iw, ih, CARD_R, pal.border_col, pal.border_alpha.min(48));
        return;
    }

    let mut ry = iy + 7;
    let y_lim = iy + ih.saturating_sub(6);
    c.draw_text_semibold_clipped(
        gx,
        ry,
        gw,
        crate::cjk_ime::tr("System Settings", "系统设置"),
        pal.fg_primary,
    );
    ry += 14;

    let mut hidpi_s = FixedBuf::<16>::new();
    if scale_x100 % 100 == 0 {
        let _ = write!(
            hidpi_s,
            "{}x{}",
            scale_x100 / 100,
            if scale_x100 >= 200 { " Retina" } else { "" }
        );
    } else {
        let _ = write!(hidpi_s, "{}.{}x", scale_x100 / 100, (scale_x100 % 100) / 10);
    }

    let mut mac_s = FixedBuf::<24>::new();
    format_mac(view.virtio_net_mac, &mut mac_s);

    let mut cpu_s = FixedBuf::<28>::new();
    let _ = write!(
        cpu_s,
        "{} EL{} {}MHz",
        crate::ui::cpu_short_name(view.midr),
        view.el,
        view.timer_mhz
    );

    let mut mmu_s = FixedBuf::<32>::new();
    let _ = write!(mmu_s, "MMU 4K \u{00B7} EL0 \u{00B7} {}%", pwr.battery_pct);

    // Inset Group 1: Display, Appearance, Language & HiDPI
    let rem_h = y_lim.saturating_sub(ry);
    let row_h = if rem_h >= 164 { 20usize } else { 15usize };
    let g1_rows: [(&str, &str, u32); 4] = [
        (crate::cjk_ime::tr("Wallpaper", "壁纸"), wp_name, pal.accent_purple),
        (crate::cjk_ime::tr("Glass", "玻璃主题"), th_name, pal.accent_blue),
        (crate::cjk_ime::tr("Locale", "语言"), loc_name, pal.accent_cyan),
        (crate::cjk_ime::tr("HiDPI", "缩放"), hidpi_s.as_str(), pal.accent_amber),
    ];
    let vis_g1 = (rem_h / row_h).clamp(1, 4);
    let g1_h = vis_g1 * row_h;
    let group_bg = if pal.is_light { 0xFFFFFF } else { 0x060C1A };
    c.fill_rounded_rect(gx, ry, gw, g1_h, 8, group_bg, if pal.is_light { 165 } else { 152 });
    c.stroke_rounded_rect(gx, ry, gw, g1_h, 8, pal.border_col, pal.border_alpha.min(44));
    for (ri, &(lbl, val, col)) in g1_rows[..vis_g1].iter().enumerate() {
        let r_top = ry + ri * row_h;
        let ty = r_top + row_h.saturating_sub(8) / 2;
        c.draw_text_clipped(gx + 8, ty, gw / 2, lbl, pal.fg_muted, 1);
        let vw = text_width(val);
        let vx = (gx + gw).saturating_sub(vw + 8).max(gx + gw / 2);
        c.draw_text_semibold_clipped(vx, ty, (gx + gw).saturating_sub(vx + 4), val, col);
        if ri + 1 < vis_g1 {
            c.blend_rect(gx + 8, r_top + row_h, gw.saturating_sub(16), 1, pal.divider_col, pal.divider_alpha);
        }
    }
    ry += g1_h + 7;

    // Inset Group 2: Network MAC & ARM64 CPU/MMU/EL0 Telemetry
    let rem_h2 = y_lim.saturating_sub(ry);
    if rem_h2 >= row_h {
        let g2_rows: [(&str, &str, u32); 3] = [
            (crate::cjk_ime::tr("Net MAC", "网卡"), mac_s.as_str(), pal.accent_green),
            (crate::cjk_ime::tr("Silicon", "芯片"), cpu_s.as_str(), pal.accent_cyan),
            (crate::cjk_ime::tr("MMU/EL0", "内存保护"), mmu_s.as_str(), pal.accent_amber),
        ];
        let vis_g2 = (rem_h2 / row_h).clamp(1, 3);
        let g2_h = vis_g2 * row_h;
        c.fill_rounded_rect(gx, ry, gw, g2_h, 8, group_bg, if pal.is_light { 165 } else { 152 });
        c.stroke_rounded_rect(gx, ry, gw, g2_h, 8, pal.border_col, pal.border_alpha.min(44));
        for (ri, &(lbl, val, col)) in g2_rows[..vis_g2].iter().enumerate() {
            let r_top = ry + ri * row_h;
            let ty = r_top + row_h.saturating_sub(8) / 2;
            c.draw_text_clipped(gx + 8, ty, gw / 2, lbl, pal.fg_muted, 1);
            let vw = text_width(val);
            let vx = (gx + gw).saturating_sub(vw + 8).max(gx + 52);
            c.draw_text_clipped(vx, ty, (gx + gw).saturating_sub(vx + 4), val, col, 1);
            if ri + 1 < vis_g2 {
                c.blend_rect(gx + 8, r_top + row_h, gw.saturating_sub(16), 1, pal.divider_col, pal.divider_alpha);
            }
        }
    }

    c.stroke_rounded_rect(ix, iy, iw, ih, CARD_R, pal.border_col, pal.border_alpha.min(48));
}

/// Decodes common HTML entities into a fixed stack buffer without heap allocation.
fn decode_html_text(raw: &str, out: &mut FixedBuf<160>) {
    let bytes = raw.as_bytes();
    let mut i = 0usize;
    let mut prev_sp = false;
    while i < bytes.len() && out.len < 156 {
        let b = bytes[i];
        if b == b'&' {
            let rest = &raw[i..];
            let (rep, adv) = if rest.starts_with("&amp;") {
                ("&", 5)
            } else if rest.starts_with("&lt;") {
                ("<", 4)
            } else if rest.starts_with("&gt;") {
                (">", 4)
            } else if rest.starts_with("&quot;") {
                ("\"", 6)
            } else if rest.starts_with("&nbsp;") {
                (" ", 6)
            } else if rest.starts_with("&#39;") {
                ("'", 5)
            } else if rest.starts_with("&middot;") {
                ("\u{00B7}", 8)
            } else {
                ("&", 1)
            };
            let _ = out.write_str(rep);
            prev_sp = rep == " ";
            i += adv;
        } else if b == b'\n' || b == b'\r' || b == b'\t' || b == b' ' {
            if !prev_sp && out.len > 0 {
                let _ = out.write_char(' ');
                prev_sp = true;
            }
            i += 1;
        } else {
            let ch = raw[i..].chars().next().unwrap_or(' ');
            let _ = out.write_char(ch);
            prev_sp = false;
            i += ch.len_utf8();
        }
    }
}

fn draw_browser_pane(
    c: &mut Canvas<'_>,
    x: usize,
    y: usize,
    w: usize,
    h: usize,
    _view: &ArmShellView<'_>,
) {
    if w < 64 || h < 52 {
        return;
    }
    let pal = active_glass_palette();
    let pad = 8usize.min(w / 16).max(4);
    let ix = x + pad;
    let iy = y + pad;
    let iw = w.saturating_sub(pad * 2);
    let ih = h.saturating_sub(pad * 2);
    if iw < 52 || ih < 44 {
        return;
    }

    let mut url_buf = FixedBuf::<BROWSER_URL_CAP>::new();
    let mut title_buf = FixedBuf::<BROWSER_TITLE_CAP>::new();
    let mut body_buf = FixedBuf::<BROWSER_BODY_CAP>::new();
    let status_code;
    {
        let _guard = BrowserGuard::acquire();
        let st = unsafe { &mut *BROWSER_STATE.as_ptr() };
        st.ensure_initialized();
        let _ = url_buf.write_str(st.url_str());
        let _ = title_buf.write_str(st.title_str());
        let _ = body_buf.write_str(st.body_str());
        status_code = st.status_code;
    }

    const CARD_R: usize = 9;
    c.fill_rounded_rect(ix, iy, iw, ih, CARD_R, pal.card_tint, pal.card_alpha.saturating_add(16));

    // 1. Safari-Style Liquid Glass Toolbar (Back/Forward/Reload + Centered URL Pill)
    let tb_h = if ih >= 150 { 26usize } else { 20usize };
    c.blend_rect_clipped_rounded(
        ix,
        iy,
        iw,
        ih,
        CARD_R,
        ix + 1,
        iy + 1,
        iw.saturating_sub(2),
        tb_h.saturating_sub(1),
        pal.editor_bar_tint,
        pal.editor_bar_alpha,
    );

    let btn_h = tb_h.saturating_sub(8).clamp(12, 16);
    let btn_y = iy + tb_h.saturating_sub(btn_h) / 2;
    let btn_bg = if pal.is_light { 0xFFFFFF } else { 0x0F172A };

    let mut url_left = ix + 8;
    if iw >= 148 {
        let nav_w = 18usize;
        let nav_glyphs: [(SfGlyph, u32); 3] = [
            (SfGlyph::ChevronLeft, pal.fg_primary),
            (SfGlyph::ChevronRight, pal.fg_muted),
            (SfGlyph::ArrowRefresh, pal.fg_primary),
        ];
        for (ni, &(glyph, fg)) in nav_glyphs.iter().enumerate() {
            let bx = ix + 6 + ni * (nav_w + 3);
            c.fill_rounded_rect(bx, btn_y, nav_w, btn_h, 5, btn_bg, 195);
            c.stroke_rounded_rect(bx, btn_y, nav_w, btn_h, 5, pal.border_col, pal.pill_border_alpha);
            let g_sz = btn_h.saturating_sub(2).clamp(10, 12);
            draw_sf_glyph_slice(
                c.fb,
                c.stride,
                c.h,
                bx + nav_w.saturating_sub(g_sz) / 2,
                btn_y + btn_h.saturating_sub(g_sz) / 2,
                g_sz,
                glyph,
                fg,
            );
        }
        url_left = ix + 6 + 3 * (nav_w + 3) + 4;
    }

    // Right-aligned Safari Globe web-overview pill button (SDF Globe icon)
    let show_globe_btn = iw >= 176;
    let right_reserve = if show_globe_btn { 26usize } else { 8usize };
    if show_globe_btn {
        let gx = ix + iw - 24;
        c.fill_rounded_rect(gx, btn_y, 18, btn_h, 5, btn_bg, 195);
        c.stroke_rounded_rect(gx, btn_y, 18, btn_h, 5, pal.border_col, pal.pill_border_alpha);
        let g_sz = btn_h.saturating_sub(2).clamp(10, 12);
        draw_sf_glyph_slice(
            c.fb,
            c.stride,
            c.h,
            gx + 18usize.saturating_sub(g_sz) / 2,
            btn_y + btn_h.saturating_sub(g_sz) / 2,
            g_sz,
            SfGlyph::Globe,
            pal.accent_cyan,
        );
    }

    // Centered Translucent URL Pill with crisp SDF Padlock / Globe security indicator
    let url_avail = (ix + iw).saturating_sub(url_left + right_reserve);
    if url_avail >= 36 {
        let pill_w = url_avail.min(260);
        let pill_x = url_left + url_avail.saturating_sub(pill_w) / 2;
        c.fill_rounded_rect(pill_x, btn_y, pill_w, btn_h, btn_h / 2, btn_bg, 212);
        c.stroke_rounded_rect(pill_x, btn_y, pill_w, btn_h, btn_h / 2, pal.border_col, pal.pill_border_alpha);

        let is_secure = (200..300).contains(&status_code) || url_buf.as_str().starts_with("https://");
        let st_col = if is_secure { pal.accent_green } else { pal.accent_amber };
        let lock_sz = btn_h.saturating_sub(2).clamp(10, 12);
        draw_sf_glyph_slice(
            c.fb,
            c.stride,
            c.h,
            pill_x + 5,
            btn_y + btn_h.saturating_sub(lock_sz) / 2,
            lock_sz,
            if is_secure { SfGlyph::Padlock } else { SfGlyph::Globe },
            st_col,
        );

        let mut st_str = FixedBuf::<8>::new();
        let _ = write!(st_str, "{}", status_code);
        let st_w = text_width(st_str.as_str());
        let url_text_x = pill_x + 5 + lock_sz + 3;
        let url_text_w = if pill_w > st_w + lock_sz + 24 {
            let sx = pill_x + pill_w - st_w - 7;
            c.draw_text_clipped(sx, btn_y + btn_h.saturating_sub(8) / 2, st_w + 2, st_str.as_str(), st_col, 1);
            sx.saturating_sub(url_text_x + 3)
        } else {
            (pill_x + pill_w).saturating_sub(url_text_x + 4)
        };
        c.draw_text_clipped(
            url_text_x,
            btn_y + btn_h.saturating_sub(8) / 2,
            url_text_w,
            url_buf.as_str(),
            pal.fg_primary,
            1,
        );
    }

    // 2. Bookmark Chips Strip (clipped inside `r=9`, with crisp miniature SDF favicons)
    let mut vp_y = iy + tb_h;
    if ih >= 118 {
        let bm_h = 18usize;
        c.blend_rect_clipped_rounded(
            ix,
            iy,
            iw,
            ih,
            CARD_R,
            ix + 1,
            vp_y,
            iw.saturating_sub(2),
            bm_h,
            pal.sidebar_tint,
            pal.sidebar_alpha.saturating_add(12),
        );
        let chips: [(&str, u32, SfGlyph); 4] = [
            ("wmos.local", pal.accent_blue, SfGlyph::Globe),
            ("docs", pal.accent_cyan, SfGlyph::Document),
            ("status", pal.accent_green, SfGlyph::LockShield),
            ("notes", pal.accent_amber, SfGlyph::CpuChip),
        ];
        let mut cx = ix + 8;
        let cy = vp_y + 2;
        for &(label, col, glyph) in &chips {
            let cw = text_width(label) + 20;
            if cx + cw > ix + iw.saturating_sub(6) {
                break;
            }
            c.fill_rounded_rect(cx, cy, cw, 14, 6, pal.pill_bg, pal.pill_bg_alpha.saturating_add(10));
            draw_sf_glyph_slice(c.fb, c.stride, c.h, cx + 3, cy + 2, 10, glyph, col);
            c.draw_text_clipped(cx + 15, cy + 3, cw.saturating_sub(17), label, pal.fg_secondary, 1);
            cx += cw + 5;
        }
        vp_y += bm_h;
    }

    c.blend_rect_clipped_rounded(
        ix,
        iy,
        iw,
        ih,
        CARD_R,
        ix + 1,
        vp_y,
        iw.saturating_sub(2),
        1,
        pal.divider_col,
        pal.divider_alpha,
    );
    vp_y += 5;

    // 3. Clipped Structured HTML Viewport (headings, paragraphs, cards, links)
    let vp_x = ix + 9;
    let vp_w = iw.saturating_sub(18);
    let vp_bottom = iy + ih.saturating_sub(6);
    if vp_w < 32 || vp_y + 12 >= vp_bottom {
        c.stroke_rounded_rect(ix, iy, iw, ih, CARD_R, pal.border_col, pal.border_alpha.min(48));
        return;
    }

    let body = body_buf.as_str();
    let mut cur_y = vp_y;
    let mut link_x = vp_x;
    let mut has_links_row = false;
    let mut in_card = false;
    let mut skip_depth = 0usize;
    let mut cursor = 0usize;
    let mut rendered_any = false;
    let mut tag_kind: u8 = 0; // 0=text, 1=h1, 2=h2/h3, 3=p, 4=li, 5=a

    while cursor < body.len() && cur_y + 9 <= vp_bottom {
        let rest = &body[cursor..];
        if let Some(lt) = rest.find('<') {
            if lt > 0 && skip_depth == 0 {
                let raw_seg = &rest[..lt];
                let mut decoded = FixedBuf::<160>::new();
                decode_html_text(raw_seg, &mut decoded);
                let txt = decoded.as_str().trim();
                if !txt.is_empty() {
                    rendered_any = true;
                    match tag_kind {
                        1 => {
                            if has_links_row {
                                cur_y += 18;
                                has_links_row = false;
                                link_x = vp_x;
                            }
                            c.draw_text_semibold_clipped(vp_x, cur_y, vp_w, txt, pal.fg_primary);
                            cur_y += 12;
                            if cur_y < vp_bottom {
                                c.blend_rect(vp_x, cur_y, vp_w, 1, pal.accent_blue, 96);
                                cur_y += 4;
                            }
                        }
                        2 => {
                            if has_links_row {
                                cur_y += 18;
                                has_links_row = false;
                                link_x = vp_x;
                            }
                            let tx = if in_card { vp_x + 8 } else { vp_x };
                            let tw = if in_card { vp_w.saturating_sub(16) } else { vp_w };
                            c.draw_text_semibold_clipped(tx, cur_y, tw, txt, pal.accent_cyan);
                            cur_y += 12;
                        }
                        5 => {
                            let chip_w = (text_width(txt) + 14).min(vp_w);
                            if has_links_row && link_x + chip_w > vp_x + vp_w {
                                cur_y += 18;
                                link_x = vp_x;
                            }
                            if cur_y + 15 <= vp_bottom {
                                c.fill_rounded_rect(link_x, cur_y, chip_w, 15, 7, 0x2563EB, 72);
                                c.stroke_rounded_rect(link_x, cur_y, chip_w, 15, 7, pal.accent_blue, 120);
                                c.draw_text_clipped(link_x + 7, cur_y + 4, chip_w.saturating_sub(10), txt, pal.accent_blue, 1);
                                link_x += chip_w + 6;
                                has_links_row = true;
                            }
                        }
                        _ => {
                            if has_links_row {
                                cur_y += 18;
                                has_links_row = false;
                                link_x = vp_x;
                            }
                            let pad_l = if in_card { 8usize } else if tag_kind == 4 { 10usize } else { 0usize };
                            let tx = vp_x + pad_l;
                            let tw = vp_w.saturating_sub(pad_l * 2);
                            if tag_kind == 4 {
                                c.fill_circle_aa(((vp_x + 4) as i64) * 16, ((cur_y + 4) as i64) * 16, 24, pal.accent_cyan, 230);
                            }
                            // Word-aware single-pass wrap across up to 3 lines inside viewport
                            let max_chars = (tw / 7).max(8);
                            let mut pos = 0usize;
                            let mut lines_drawn = 0usize;
                            while pos < txt.len() && lines_drawn < 3 && cur_y + 9 <= vp_bottom {
                                let rem = &txt[pos..];
                                let mut take = rem.len().min(max_chars);
                                while take > 0 && !rem.is_char_boundary(take) {
                                    take -= 1;
                                }
                                if take < rem.len() {
                                    if let Some(sp) = rem[..take].rfind(' ') {
                                        if sp > 0 {
                                            take = sp;
                                        }
                                    }
                                }
                                if take == 0 {
                                    break;
                                }
                                let seg = rem[..take].trim();
                                if !seg.is_empty() {
                                    c.draw_text_clipped(tx, cur_y, tw, seg, pal.fg_secondary, 1);
                                    cur_y += 11;
                                    lines_drawn += 1;
                                }
                                pos += take;
                                while pos < txt.len() && txt.as_bytes()[pos] == b' ' {
                                    pos += 1;
                                }
                            }
                            cur_y += 2;
                        }
                    }
                }
            }
            cursor += lt;
            let tag_rest = &body[cursor..];
            if let Some(gt) = tag_rest.find('>') {
                let tag_inner = tag_rest[1..gt].trim();
                let is_close = tag_inner.starts_with('/');
                let name_raw = if is_close {
                    tag_inner[1..].trim()
                } else {
                    tag_inner
                };
                let tag_name = name_raw
                    .split(|ch: char| ch.is_ascii_whitespace() || ch == '/')
                    .next()
                    .unwrap_or("");
                if tag_name.eq_ignore_ascii_case("script")
                    || tag_name.eq_ignore_ascii_case("style")
                    || tag_name.eq_ignore_ascii_case("head")
                {
                    if is_close {
                        skip_depth = skip_depth.saturating_sub(1);
                    } else {
                        skip_depth += 1;
                    }
                } else if !is_close {
                    if tag_name.eq_ignore_ascii_case("h1") {
                        tag_kind = 1;
                    } else if tag_name.eq_ignore_ascii_case("h2")
                        || tag_name.eq_ignore_ascii_case("h3")
                    {
                        tag_kind = 2;
                    } else if tag_name.eq_ignore_ascii_case("p") {
                        tag_kind = 3;
                    } else if tag_name.eq_ignore_ascii_case("li") {
                        tag_kind = 4;
                    } else if tag_name.eq_ignore_ascii_case("a") {
                        tag_kind = 5;
                    } else if tag_name.eq_ignore_ascii_case("div")
                        || tag_name.eq_ignore_ascii_case("section")
                        || tag_name.eq_ignore_ascii_case("article")
                    {
                        if !in_card && cur_y + 34 <= vp_bottom {
                            let card_h = (vp_bottom.saturating_sub(cur_y)).min(42);
                            let card_bg = if pal.is_light { 0xFFFFFF } else { 0x0B152B };
                            c.fill_rounded_rect(vp_x, cur_y, vp_w, card_h, 7, card_bg, 155);
                            c.stroke_rounded_rect(vp_x, cur_y, vp_w, card_h, 7, pal.border_col, pal.border_alpha.min(44));
                            cur_y += 5;
                            in_card = true;
                        }
                        tag_kind = 3;
                    }
                } else {
                    if tag_name.eq_ignore_ascii_case("div")
                        || tag_name.eq_ignore_ascii_case("section")
                        || tag_name.eq_ignore_ascii_case("article")
                    {
                        if in_card {
                            cur_y += 6;
                            in_card = false;
                        }
                    }
                    tag_kind = 0;
                }
                cursor += gt + 1;
            } else {
                break;
            }
        } else {
            let mut decoded = FixedBuf::<160>::new();
            decode_html_text(rest, &mut decoded);
            let txt = decoded.as_str().trim();
            if !txt.is_empty() && cur_y + 9 <= vp_bottom {
                c.draw_text_clipped(vp_x, cur_y, vp_w, txt, pal.fg_secondary, 1);
                rendered_any = true;
            }
            break;
        }
    }

    if !rendered_any && cur_y + 10 <= vp_bottom {
        c.draw_text_semibold_clipped(vp_x, cur_y, vp_w, title_buf.as_str(), pal.fg_primary);
    }

    c.stroke_rounded_rect(ix, iy, iw, ih, CARD_R, pal.border_col, pal.border_alpha.min(48));
}

fn draw_media_player_pane(
    c: &mut Canvas<'_>,
    x: usize,
    y: usize,
    w: usize,
    h: usize,
    view: &ArmShellView<'_>,
) {
    if w < 64 || h < 52 {
        return;
    }
    let pal = active_glass_palette();
    let pad = 8usize.min(w / 16).max(4);
    let ix = x + pad;
    let iy = y + pad;
    let iw = w.saturating_sub(pad * 2);
    let ih = h.saturating_sub(pad * 2);
    if iw < 52 || ih < 44 {
        return;
    }

    let pl = active_playlist();
    let track_idx = MEDIA_TRACK_IDX.load(Ordering::Acquire) % pl.len();
    let playing = MEDIA_PLAYING.load(Ordering::Acquire);
    let track = pl[track_idx];
    let tick = view.irq_ticks.wrapping_add(view.uptime_ms / 25);
    let spec = crate::net_audio::sample_spectrum_bars(track_idx, tick);

    const CARD_R: usize = 9;
    c.fill_rounded_rect(ix, iy, iw, ih, CARD_R, pal.card_tint, pal.card_alpha.saturating_add(16));

    // Rotating Apple Music vibrant gradient art palette per track
    let (art_top, art_bot) = match track_idx % 4 {
        0 => (0xFA233B, 0x7C3AED),
        1 => (0x2563EB, 0x06B6D4),
        2 => (0xF97316, 0xEC4899),
        _ => (0x10B981, 0x0284C7),
    };

    let wide = iw >= 272;
    let player_w = if wide { (iw * 56) / 100 } else { iw.saturating_sub(8) };
    let px = ix + 8;
    let py = iy + 8;
    let inner_pw = player_w.saturating_sub(8);

    // 1. Gradient Album Art Card + Track Metadata
    let art_sz = if ih >= 180 { 52usize } else if ih >= 120 { 36usize } else { 26usize };
    let art_sz = art_sz.min(inner_pw / 3).max(20);
    c.draw_outer_shadow(px, py, art_sz, art_sz, 8, false, 4, 2, 72);
    c.fill_rounded_rect_vgrad(px, py, art_sz, art_sz, 8, art_top, art_bot);
    c.stroke_rounded_rect(px, py, art_sz, art_sz, 8, 0xFFFFFF, 78);

    // Musical eighth-note emblem centered in album art card
    let s_q4 = (art_sz as i64) * 16;
    let ox_q4 = (px as i64) * 16;
    let oy_q4 = (py as i64) * 16;
    let hw_q4 = ((s_q4 * 48) / 1000).clamp(10, 22);
    let nx1 = ox_q4 + (s_q4 * 38) / 100;
    let nx2 = ox_q4 + (s_q4 * 68) / 100;
    let nyt1 = oy_q4 + (s_q4 * 32) / 100;
    let nyt2 = oy_q4 + (s_q4 * 25) / 100;
    let nyb1 = oy_q4 + (s_q4 * 68) / 100;
    let nyb2 = oy_q4 + (s_q4 * 62) / 100;
    crate::icons::draw_capsule_seg_slice(c.fb, c.stride, c.h, nx1, nyt1, nx2, nyt2, hw_q4 + 3, 0xFFFFFF, 245);
    crate::icons::draw_capsule_seg_slice(c.fb, c.stride, c.h, nx1, nyt1, nx1, nyb1, hw_q4, 0xFFFFFF, 245);
    crate::icons::draw_capsule_seg_slice(c.fb, c.stride, c.h, nx2, nyt2, nx2, nyb2, hw_q4, 0xFFFFFF, 245);
    let nr_q4 = ((s_q4 * 10) / 100).max(18);
    c.fill_circle_aa(nx1 - nr_q4 / 2, nyb1, nr_q4, 0xFFFFFF, 255);
    c.fill_circle_aa(nx2 - nr_q4 / 2, nyb2, nr_q4, 0xFFFFFF, 255);

    let meta_x = px + art_sz + 10;
    let meta_w = (px + inner_pw).saturating_sub(meta_x);
    c.draw_text_semibold_clipped(meta_x, py + 2, meta_w, track.title, pal.fg_primary);
    c.draw_text_clipped(meta_x, py + 15, meta_w, track.artist, pal.fg_secondary, 1);
    if art_sz >= 32 {
        let mut bpm_s = FixedBuf::<28>::new();
        let _ = write!(
            bpm_s,
            "{} BPM \u{00B7} 48kHz {}",
            track.bpm,
            if playing {
                crate::cjk_ime::tr("Playing", "播放中")
            } else {
                crate::cjk_ime::tr("Paused", "已暂停")
            }
        );
        c.draw_text_clipped(meta_x, py + 27, meta_w, bpm_s.as_str(), pal.accent_red, 1);
    }

    // 2. Animated 16-Bar Spectrum Visualizer (`crate::net_audio::sample_spectrum_bars`)
    let mut cy = py + art_sz + 8;
    let controls_reserve = if ih >= 150 { 44usize } else { 32usize };
    let spec_h = (iy + ih)
        .saturating_sub(cy + controls_reserve + 6)
        .clamp(16, 56);
    if spec_h >= 16 && inner_pw >= 48 {
        let spec_bg = if pal.is_light { 0xE2E8F0 } else { 0x060C1A };
        c.fill_rounded_rect(px, cy, inner_pw, spec_h, 7, spec_bg, 165);
        c.stroke_rounded_rect(px, cy, inner_pw, spec_h, 7, pal.border_col, pal.border_alpha.min(40));

        let mut max_raw = 0u8;
        for &b in &spec {
            if b > max_raw {
                max_raw = b;
            }
        }
        let scale_den: usize = if max_raw <= 100 { 100 } else { 255 };
        let bar_gap = if inner_pw >= 160 { 3usize } else { 2usize };
        let plot_w = inner_pw.saturating_sub(12);
        let bw = (plot_w.saturating_sub(bar_gap * 15) / 16).max(2);
        let total_w = 16 * bw + 15 * bar_gap;
        let bx0 = px + inner_pw.saturating_sub(total_w) / 2;
        let plot_h = spec_h.saturating_sub(8).max(6);

        for (bi, &val) in spec.iter().enumerate() {
            let pct = ((val as usize) * 100 / scale_den).clamp(10, 100);
            let bh = ((plot_h * pct) / 100).max(3);
            let bx = bx0 + bi * (bw + bar_gap);
            let by = cy + spec_h.saturating_sub(4 + bh);
            let top_c = lerp_color(0xFA233B, 0x38BDF8, bi, 15);
            let bot_c = lerp_color(0x7C3AED, 0x1D4ED8, bi, 15);
            c.fill_rounded_rect_vgrad(bx, by, bw, bh, 1, top_c, bot_c);
        }
        cy += spec_h + 7;
    }

    // 3. Progress Bar + Pure-Integer MM:SS Elapsed/Duration
    let dur = track.duration_sec.max(1);
    let elapsed = ((view.uptime_ms / 1000) as u32) % dur;
    let pct = ((elapsed as usize) * 100 / (dur as usize)).clamp(2, 100);
    if cy + 16 <= iy + ih {
        c.draw_meter_bar(px, cy, inner_pw, 6, pct, 0xFA233B, 0xFB7185);
        let mut el_s = FixedBuf::<8>::new();
        let _ = write!(el_s, "{:02}:{:02}", elapsed / 60, elapsed % 60);
        let mut du_s = FixedBuf::<8>::new();
        let _ = write!(du_s, "{:02}:{:02}", dur / 60, dur % 60);
        c.draw_text_clipped(px, cy + 8, 42, el_s.as_str(), pal.fg_muted, 1);
        let dw = text_width(du_s.as_str());
        c.draw_text_clipped(
            (px + inner_pw).saturating_sub(dw),
            cy + 8,
            dw + 4,
            du_s.as_str(),
            pal.fg_muted,
            1,
        );
        cy += 19;
    }

    // 4. Apple Music Pure-Integer SDF Transport Controls Row (`<<`, `▶`/`||`, `>>`, `Speaker`)
    let ctrl_y = cy + 2;
    if ctrl_y + 18 <= iy + ih.saturating_sub(3) {
        let mid_x = px + inner_pw / 2;
        let btn_cy_q4 = ((ctrl_y + 9) as i64) * 16 + 8;
        let mid_q4 = (mid_x as i64) * 16 + 8;

        // Center circular Apple Music Play/Pause pill with specular rim
        c.fill_circle_aa(mid_q4, btn_cy_q4, 158, 0xFA233B, 250);
        crate::shell_ux::draw_ring_aa_slice(c.fb, c.stride, c.h, mid_q4, btn_cy_q4, 152, 8, 0xFFFFFF, 74);
        if playing {
            // Smooth analytical SDF rounded-cap Pause (`||`) bars
            crate::icons::draw_capsule_seg_slice(
                c.fb,
                c.stride,
                c.h,
                mid_q4 - 38,
                btn_cy_q4 - 56,
                mid_q4 - 38,
                btn_cy_q4 + 56,
                18,
                0xFFFFFF,
                255,
            );
            crate::icons::draw_capsule_seg_slice(
                c.fb,
                c.stride,
                c.h,
                mid_q4 + 38,
                btn_cy_q4 - 56,
                mid_q4 + 38,
                btn_cy_q4 + 56,
                18,
                0xFFFFFF,
                255,
            );
        } else {
            // Smooth analytical SDF optically centered Play (`▶`) triangle
            crate::icons::fill_triangle_aa_slice(
                c.fb,
                c.stride,
                c.h,
                mid_q4 - 44,
                btn_cy_q4 - 66,
                mid_q4 - 44,
                btn_cy_q4 + 66,
                mid_q4 + 74,
                btn_cy_q4,
                0xFFFFFF,
                255,
            );
        }

        // Prev (`<<`) & Next (`>>`) authentic double-triangle SDF glyphs inside frosted pills
        let prev_cx = mid_x.saturating_sub(28);
        let prev_q4 = (prev_cx as i64) * 16 + 8;
        c.fill_circle_aa(prev_q4, btn_cy_q4, 132, pal.pill_bg, pal.pill_bg_alpha.saturating_add(16));
        crate::icons::fill_triangle_aa_slice(
            c.fb,
            c.stride,
            c.h,
            prev_q4 + 4,
            btn_cy_q4 - 50,
            prev_q4 + 4,
            btn_cy_q4 + 50,
            prev_q4 - 72,
            btn_cy_q4,
            pal.fg_primary,
            245,
        );
        crate::icons::fill_triangle_aa_slice(
            c.fb,
            c.stride,
            c.h,
            prev_q4 + 72,
            btn_cy_q4 - 50,
            prev_q4 + 72,
            btn_cy_q4 + 50,
            prev_q4 - 4,
            btn_cy_q4,
            pal.fg_primary,
            245,
        );

        let next_cx = mid_x + 28;
        let next_q4 = (next_cx as i64) * 16 + 8;
        c.fill_circle_aa(next_q4, btn_cy_q4, 132, pal.pill_bg, pal.pill_bg_alpha.saturating_add(16));
        crate::icons::fill_triangle_aa_slice(
            c.fb,
            c.stride,
            c.h,
            next_q4 - 72,
            btn_cy_q4 - 50,
            next_q4 - 72,
            btn_cy_q4 + 50,
            next_q4 + 4,
            btn_cy_q4,
            pal.fg_primary,
            245,
        );
        crate::icons::fill_triangle_aa_slice(
            c.fb,
            c.stride,
            c.h,
            next_q4 - 4,
            btn_cy_q4 - 50,
            next_q4 - 4,
            btn_cy_q4 + 50,
            next_q4 + 72,
            btn_cy_q4,
            pal.fg_primary,
            245,
        );

        // Right-aligned pure-integer SDF SpeakerWave icon (+ compact volume capsule when wide)
        if inner_pw >= 112 {
            let show_mini_vol = inner_pw >= 164;
            let spk_x = if show_mini_vol {
                (px + inner_pw).saturating_sub(48)
            } else {
                (px + inner_pw).saturating_sub(16)
            };
            if spk_x > next_cx + 12 {
                draw_sf_glyph_slice(
                    c.fb,
                    c.stride,
                    c.h,
                    spk_x,
                    ctrl_y + 2,
                    14,
                    SfGlyph::SpeakerWave,
                    pal.fg_secondary,
                );
                if show_mini_vol {
                    c.draw_meter_bar(spk_x + 17, ctrl_y + 7, 28, 5, 75, 0xFA233B, 0xFB7185);
                }
            }
        }
    }

    // 5. Right Track List Sidebar (Wide Desktop)
    if wide {
        let list_x = px + inner_pw + 8;
        let list_w = (ix + iw).saturating_sub(list_x + 6);
        let list_h = ih.saturating_sub(14);
        if list_w >= 72 && list_h >= 48 {
            c.fill_rounded_rect(list_x, iy + 7, list_w, list_h, 8, pal.sidebar_tint, pal.sidebar_alpha.saturating_add(28));
            c.stroke_rounded_rect(list_x, iy + 7, list_w, list_h, 8, pal.border_col, pal.border_alpha.min(40));
            c.draw_text_semibold_clipped(
                list_x + 8,
                iy + 13,
                list_w.saturating_sub(14),
                crate::cjk_ime::tr("Up Next", "播放列表"),
                pal.accent_red,
            );
            c.blend_rect(list_x + 8, iy + 25, list_w.saturating_sub(16), 1, pal.divider_col, pal.divider_alpha);

            let row_h = if list_h >= 140 { 26usize } else { 19usize };
            let mut ty = iy + 29;
            for (ti, trk) in pl.iter().enumerate() {
                if ty + row_h > iy + 7 + list_h.saturating_sub(4) {
                    break;
                }
                let is_cur = ti == track_idx;
                if is_cur {
                    // Crisp Sequoia rounded-pill active highlight (`r = 6`)
                    c.fill_rounded_rect(list_x + 5, ty, list_w.saturating_sub(10), row_h.saturating_sub(3), 6, 0xFA233B, 212);
                    draw_top_specular_rim_slice(c.fb, c.stride, c.h, list_x + 5, ty, list_w.saturating_sub(10), 6, 56);
                }
                let mut d_s = FixedBuf::<8>::new();
                let _ = write!(d_s, "{:02}:{:02}", trk.duration_sec / 60, trk.duration_sec % 60);
                let dw = text_width(d_s.as_str());
                let title_max = list_w.saturating_sub(dw + 22);
                if is_cur {
                    c.draw_text_semibold_clipped(list_x + 9, ty + 3, title_max, trk.title, 0xFFFFFF);
                } else {
                    c.draw_text_clipped(list_x + 9, ty + 3, title_max, trk.title, pal.fg_secondary, 1);
                }
                c.draw_text_clipped(
                    (list_x + list_w).saturating_sub(dw + 8),
                    ty + 3,
                    dw + 4,
                    d_s.as_str(),
                    if is_cur { 0xFFE4E6 } else { pal.fg_muted },
                    1,
                );
                if row_h >= 24 {
                    c.draw_text_clipped(
                        list_x + 9,
                        ty + 13,
                        list_w.saturating_sub(18),
                        trk.artist,
                        if is_cur { 0xFFE4E6 } else { pal.fg_muted },
                        1,
                    );
                }
                ty += row_h;
            }
        }
    }

    c.stroke_rounded_rect(ix, iy, iw, ih, CARD_R, pal.border_col, pal.border_alpha.min(48));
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
        ArmActiveApp::Calculator => draw_calculator_pane(c, x, y, w, h, view),
        ArmActiveApp::Calendar => draw_calendar_pane(c, x, y, w, h, view),
        ArmActiveApp::Notes => draw_notes_pane(c, x, y, w, h, view),
        ArmActiveApp::Settings => draw_settings_pane(c, x, y, w, h, view),
        ArmActiveApp::Browser => draw_browser_pane(c, x, y, w, h, view),
        ArmActiveApp::MediaPlayer => draw_media_player_pane(c, x, y, w, h, view),
    }
}

fn render_desktop_layout(c: &mut Canvas<'_>, view: &ArmShellView<'_>) {
    let w = c.w;
    let h = c.h;
    let pal = active_glass_palette();
    let bar_sh = if pal.is_light { 0 } else { 108 };

    // 1. Frosted Liquid Glass macOS Top Menu Bar honoring active glass theme
    let bar_h = (h / 19).clamp(18, 24);
    c.draw_glass_panel(0, 0, w, bar_h, 0, pal.menu_tint, pal.menu_alpha, false, 0);
    c.blend_rect(0, bar_h.saturating_sub(1), w, 1, pal.divider_col, pal.divider_alpha.saturating_add(6));

    if bar_h >= 20 {
        crate::ui::draw_apple_glyph_slice(
            c.fb,
            c.stride,
            c.h,
            10,
            bar_h.saturating_sub(14) / 2,
            pal.fg_primary,
        );
    } else {
        c.fill_circle_aa(11 * 16 + 8, (bar_h as i64) * 8, 48, pal.fg_primary, 240);
    }

    let mut left_txt = FixedBuf::<40>::new();
    let _ = write!(left_txt, "WMOS {}", view.version);
    let left_y = bar_h.saturating_sub(8) / 2;
    c.draw_text_shadow_clipped(27, left_y, w / 2, left_txt.as_str(), pal.fg_primary, true, bar_sh);
    let app_x = 27 + text_width(left_txt.as_str()) + 14;
    if app_x + 48 < w / 2 + 40 {
        c.draw_text_shadow_clipped(app_x, left_y, w / 2, app_name(view.active_app), pal.fg_secondary, false, bar_sh);
    }

    let mut up_s = FixedBuf::<16>::new();
    format_uptime(view.uptime_ms, &mut up_s);
    let mut right_txt = FixedBuf::<32>::new();
    let _ = write!(right_txt, "EL{} {}MHz \u{00B7} {}", view.el, view.timer_mhz, up_s.as_str());
    let rw = text_width(right_txt.as_str());
    if w > rw + 66 {
        let rx = w - rw - 55;
        c.draw_text_shadow_clipped(rx, left_y, rw + 4, right_txt.as_str(), pal.fg_primary, false, bar_sh);
        crate::icons::draw_wifi_icon_slice(
            c.fb,
            c.stride,
            c.h,
            w - 47,
            bar_h.saturating_sub(10) / 2,
            pal.fg_primary,
            view.virtio_net_mac.is_some(),
        );
        crate::ui::draw_arm64_battery_glyph_slice(
            c.fb,
            c.stride,
            c.h,
            w - 28,
            bar_h.saturating_sub(10) / 2,
            86,
            pal.is_light,
        );
    } else if w > rw + 44 {
        let rx = w - rw - 35;
        c.draw_text_shadow_clipped(rx, left_y, rw + 4, right_txt.as_str(), pal.fg_primary, false, bar_sh);
        crate::ui::draw_arm64_battery_glyph_slice(
            c.fb,
            c.stride,
            c.h,
            w - 28,
            bar_h.saturating_sub(10) / 2,
            86,
            pal.is_light,
        );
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
        c.draw_glass_panel(
            win_x,
            win_y,
            win_w,
            win_h,
            wr,
            pal.window_tint,
            pal.window_alpha,
            true,
            pal.border_alpha,
        );
        if win_x > 0 && win_y > 0 {
            c.stroke_rounded_rect(
                win_x - 1,
                win_y - 1,
                win_w + 2,
                win_h + 2,
                wr + 1,
                pal.outer_ring_col,
                pal.outer_ring_alpha,
            );
        }

        // Clipped titlebar wash strictly inside WR rounded corners (zero corner bleed)
        let tb_h = (win_h / 11).clamp(18, 28);
        c.blend_rect_clipped_rounded(
            win_x,
            win_y,
            win_w,
            win_h,
            wr,
            win_x + 1,
            win_y + 1,
            win_w.saturating_sub(2),
            tb_h.saturating_sub(1),
            pal.title_wash_col,
            pal.title_wash_alpha,
        );
        c.blend_rect(win_x + 1, win_y + tb_h, win_w.saturating_sub(2), 1, pal.divider_col, pal.divider_alpha);

        // Glossy rimmed traffic lights (r=4 on full Desktop, r=3 on compact selftest)
        let tl_r = if win_w >= 400 { 4 } else { 3 };
        let tl_step = if win_w >= 400 { 15 } else { 11 };
        let tl_x = win_x + if win_w >= 400 { 16 } else { 12 };
        let tcy = win_y + tb_h / 2;
        crate::ui::draw_traffic_lights_slice(c.fb, c.stride, c.h, tl_x, tcy, tl_step, tl_r);

        let mut wtitle = FixedBuf::<48>::new();
        if let Some(uapp) = active_unified_app() {
            let d = uapp.descriptor();
            let _ = write!(
                wtitle,
                "WMOS Desktop \u{2014} {}",
                crate::cjk_ime::tr(d.title_en, d.title_zh)
            );
        } else {
            let _ = write!(wtitle, "WMOS Desktop \u{2014} {}", app_name(view.active_app));
        }
        let title_str = wtitle.as_str();
        let min_title_x = tl_x + tl_step * 2 + tl_r + 12;
        let centered_x = win_x + win_w.saturating_sub(text_width(title_str)) / 2;
        let title_x = centered_x.max(min_title_x);
        c.draw_text_semibold_clipped(
            title_x,
            win_y + tb_h.saturating_sub(8) / 2,
            (win_x + win_w).saturating_sub(title_x + 10),
            title_str,
            pal.fg_primary,
        );

        let body_y = win_y + tb_h + 1;
        let body_h = win_h.saturating_sub(tb_h + 2);

        // Sidebar clipped strictly inside bottom-left WR rounded corner + 14px mini app icons
        if win_w >= 260 {
            let sb_w = (win_w * 25 / 100).clamp(84, 144);
            c.blend_rect_clipped_rounded(
                win_x,
                win_y,
                win_w,
                win_h,
                wr,
                win_x + 1,
                body_y,
                sb_w,
                body_h,
                pal.sidebar_tint,
                pal.sidebar_alpha,
            );
            c.blend_rect(win_x + 1 + sb_w, body_y, 1, body_h, pal.divider_col, pal.divider_alpha);

            let show_hw_footer = body_h >= 290;
            let (item_h, item_step, nav_start_pad) = if body_h >= 280 {
                (20usize, 22usize, 6usize)
            } else if body_h >= 190 {
                (16usize, 18usize, 5usize)
            } else {
                (16usize, 18usize, 4usize)
            };
            let nav_limit = if show_hw_footer {
                body_y + body_h.saturating_sub(36)
            } else {
                body_y + body_h.saturating_sub(4)
            };
            let vis_slots = nav_limit
                .saturating_sub(body_y + nav_start_pad)
                .checked_div(item_step)
                .unwrap_or(1)
                .max(1);
            let active_pos = ALL_ARM_APPS
                .iter()
                .position(|&a| a == view.active_app)
                .unwrap_or(0);
            let scroll_start = if vis_slots >= ALL_ARM_APPS.len() {
                0
            } else if active_pos + 1 > vis_slots {
                (active_pos + 1 - vis_slots).min(ALL_ARM_APPS.len() - vis_slots)
            } else {
                0
            };
            let mut ny = body_y + nav_start_pad;
            for &app in ALL_ARM_APPS.iter().skip(scroll_start).take(vis_slots) {
                if ny + item_h > nav_limit {
                    break;
                }
                let is_act = view.active_app == app;
                if is_act {
                    c.fill_rounded_rect(win_x + 7, ny, sb_w.saturating_sub(12), item_h, 6, 0x0A84FF, 218);
                    draw_top_specular_rim_slice(c.fb, c.stride, c.h, win_x + 7, ny, sb_w.saturating_sub(12), 6, 56);
                    c.stroke_rounded_rect(win_x + 7, ny, sb_w.saturating_sub(12), item_h, 6, 0x93C5FD, 66);
                }
                // Crisp 14px mini app icon beside each Desktop sidebar navigation item
                let mini_sz = 14usize;
                let mini_x = win_x + 11;
                let mini_y = ny + item_h.saturating_sub(mini_sz) / 2;
                draw_app_icon(c, mini_x, mini_y, mini_sz, app, false);
                c.draw_text_clipped(
                    mini_x + mini_sz + 5,
                    ny + item_h.saturating_sub(8) / 2,
                    sb_w.saturating_sub(mini_sz + 22),
                    app_name(app),
                    if is_act { 0xFFFFFF } else { pal.fg_secondary },
                    1,
                );
                ny += item_step;
            }

            // Sidebar bottom subtle hardware status indicators
            if show_hw_footer {
                let by = body_y + body_h - 32;
                let mut blk_tag = FixedBuf::<20>::new();
                let _ = write!(blk_tag, "BLK {}s", view.virtio_blk_sectors);
                c.fill_circle_aa(((win_x + 13) as i64) * 16 + 8, ((by + 4) as i64) * 16, 32, pal.accent_green, 255);
                c.draw_text_clipped(win_x + 20, by, sb_w.saturating_sub(24), blk_tag.as_str(), pal.fg_secondary, 1);
                let (net_col, net_tag) = if view.virtio_net_mac.is_some() {
                    (pal.accent_cyan, "NET UP")
                } else {
                    (pal.fg_muted, "NET OFF")
                };
                c.fill_circle_aa(((win_x + 13) as i64) * 16 + 8, ((by + 17) as i64) * 16, 32, net_col, 255);
                c.draw_text_clipped(win_x + 20, by + 13, sb_w.saturating_sub(24), net_tag, pal.fg_secondary, 1);
            }

            let main_x = win_x + sb_w + 3;
            let main_w = win_w.saturating_sub(sb_w + 5);
            if let Some(uapp) = active_unified_app() {
                render_unified_app_scene_canvas(
                    c,
                    UnifiedRect::new(main_x, body_y, main_w, body_h),
                    uapp,
                    ArmFormFactor::Desktop,
                );
            } else {
                draw_active_app_content(c, main_x, body_y, main_w, body_h, view.active_app, view);
            }
        } else if let Some(uapp) = active_unified_app() {
            render_unified_app_scene_canvas(
                c,
                UnifiedRect::new(win_x + 2, body_y, win_w.saturating_sub(4), body_h),
                uapp,
                ArmFormFactor::Desktop,
            );
        } else {
            draw_active_app_content(c, win_x + 2, body_y, win_w.saturating_sub(4), body_h, view.active_app, view);
        }
    }

    // 4. Floating Bottom Liquid Glass Dock (G2 squircle app icons + Sequoia Trash divider on Desktop)
    let compact_dock_apps: [ArmActiveApp; 5] = [
        ArmActiveApp::Overview,
        ArmActiveApp::Terminal,
        ArmActiveApp::Files,
        ArmActiveApp::SystemMonitor,
        if matches!(
            view.active_app,
            ArmActiveApp::Overview
                | ArmActiveApp::Terminal
                | ArmActiveApp::Files
                | ArmActiveApp::SystemMonitor
        ) {
            ArmActiveApp::TextEditor
        } else {
            view.active_app
        },
    ];
    let apps: &[ArmActiveApp] = if w >= 220 {
        &ALL_ARM_APPS
    } else {
        &compact_dock_apps
    };
    let show_trash = w >= 480;
    let extra_trash_slots = if show_trash { 1usize } else { 0usize };
    let div_extra_w = if show_trash { 14usize } else { 0usize };
    let total_slots = apps.len() + extra_trash_slots;
    let max_dock_w = w.saturating_sub(12);
    let per_slot = max_dock_w.saturating_sub(24 + div_extra_w) / total_slots.max(1);
    let icon_sz = dock_h
        .saturating_sub(14)
        .min(per_slot.saturating_sub(3))
        .clamp(14, 34);
    let icon_gap = if max_dock_w > total_slots * icon_sz + 24 + div_extra_w && total_slots > 1 {
        ((max_dock_w - total_slots * icon_sz - 24 - div_extra_w) / (total_slots - 1)).clamp(3, 10)
    } else {
        3
    };
    let main_w = apps.len() * icon_sz + (apps.len().saturating_sub(1)) * icon_gap;
    let content_w = main_w + if show_trash { div_extra_w + icon_sz } else { 0 };
    let dock_w = (content_w + 24).min(max_dock_w);
    let dock_x = w.saturating_sub(dock_w) / 2;
    let dock_r = (dock_h / 3).clamp(10, 18);

    if dock_w >= 40 {
        c.draw_outer_shadow(dock_x, dock_y, dock_w, dock_h, dock_r, false, 8, 4, 82);
        c.draw_glass_panel(dock_x, dock_y, dock_w, dock_h, dock_r, pal.dock_tint, pal.dock_alpha, true, pal.border_alpha);

        let ix0 = dock_x + dock_w.saturating_sub(content_w) / 2;
        let iy = dock_y + (dock_h.saturating_sub(icon_sz + 8)) / 2;
        let dot_cy_q4 = ((dock_y + dock_h.saturating_sub(6)) as i64) * 16 + 8;
        for (i, &app) in apps.iter().enumerate() {
            let ix = ix0 + i * (icon_sz + icon_gap);
            let is_act = view.active_app == app;
            draw_app_icon(c, ix, iy, icon_sz, app, is_act);
            if is_act {
                let cx_q4 = ((ix + icon_sz / 2) as i64) * 16;
                crate::icons::fill_circle_shaded_slice(c.fb, c.stride, c.h, cx_q4, dot_cy_q4, 42, pal.dot_col, pal.dot_col, pal.dot_col, 56);
                crate::icons::fill_circle_shaded_slice(c.fb, c.stride, c.h, cx_q4, dot_cy_q4, 30, pal.dot_col, pal.dot_col, pal.fg_secondary, 238);
            }
        }
        if show_trash {
            let div_x = ix0 + main_w + 6;
            c.blend_rect(div_x, iy + 4, 1, icon_sz.saturating_sub(8), pal.divider_col, 72);
            c.blend_rect(div_x + 1, iy + 4, 1, icon_sz.saturating_sub(8), 0x020612, 42);
            let trash_x = ix0 + main_w + div_extra_w;
            crate::ui::draw_arm64_icon_trash(c.fb, c.stride, c.h, trash_x, iy, icon_sz);
        }
    }
}

fn draw_multitask_dots(c: &mut Canvas<'_>, cx: usize, cy: usize, col: u32) {
    for &dx in &[-5isize, 0isize, 5isize] {
        let px = (cx as isize + dx).max(0) as i64;
        c.fill_circle_aa(px * 16 + 8, (cy as i64) * 16 + 8, 22, col, 185);
    }
}

fn render_tablet_layout(c: &mut Canvas<'_>, view: &ArmShellView<'_>) {
    let w = c.w;
    let h = c.h;
    let pal = active_glass_palette();
    let bar_sh = if pal.is_light { 0 } else { 108 };

    // 1. iPadOS Frosted Top Status Bar honoring active glass theme
    let bar_h = (h / 20).clamp(16, 22);
    c.draw_glass_panel(0, 0, w, bar_h, 0, pal.menu_tint, pal.menu_alpha, false, 0);
    c.blend_rect(0, bar_h.saturating_sub(1), w, 1, pal.divider_col, pal.divider_alpha.saturating_add(6));

    let mut up_s = FixedBuf::<16>::new();
    format_uptime(view.uptime_ms, &mut up_s);
    let mut left_s = FixedBuf::<32>::new();
    let _ = write!(left_s, "{} \u{00B7} iPadOS {}", up_s.as_str(), view.version);
    c.draw_text_shadow_clipped(12, bar_h.saturating_sub(8) / 2, w / 2, left_s.as_str(), pal.fg_primary, true, bar_sh);

    if w > 144 {
        let net_up = view.virtio_net_mac.is_some();
        crate::icons::draw_signal_bars_slice(
            c.fb,
            c.stride,
            c.h,
            w - 63,
            bar_h.saturating_sub(9) / 2,
            if net_up { 4 } else { 1 },
        );
        crate::icons::draw_wifi_icon_slice(
            c.fb,
            c.stride,
            c.h,
            w - 46,
            bar_h.saturating_sub(10) / 2,
            pal.fg_primary,
            net_up,
        );
        crate::ui::draw_arm64_battery_glyph_slice(
            c.fb,
            c.stride,
            c.h,
            w - 29,
            bar_h.saturating_sub(10) / 2,
            86,
            pal.is_light,
        );
    } else if w > 124 {
        let net_up = view.virtio_net_mac.is_some();
        crate::icons::draw_signal_bars_slice(
            c.fb,
            c.stride,
            c.h,
            w - 47,
            bar_h.saturating_sub(9) / 2,
            if net_up { 4 } else { 1 },
        );
        crate::ui::draw_arm64_battery_glyph_slice(
            c.fb,
            c.stride,
            c.h,
            w - 29,
            bar_h.saturating_sub(10) / 2,
            86,
            pal.is_light,
        );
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

        // Left Split Pane: borderless concentric Liquid Glass Terminal
        c.draw_outer_shadow(left_x, split_y, left_w, split_h, pane_r, false, 8, 4, 86);
        c.draw_glass_panel(left_x, split_y, left_w, split_h, pane_r, pal.terminal_tint, pal.terminal_alpha.min(182), true, pal.border_alpha);
        draw_multitask_dots(c, left_x + left_w / 2, split_y + 7, 0xE2E8F0);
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

        // Right Split Pane: matching concentric Liquid Glass active app (all 10 apps supported)
        let right_app = match view.active_app {
            ArmActiveApp::Terminal | ArmActiveApp::SystemMonitor => ArmActiveApp::SystemMonitor,
            other => other,
        };
        c.draw_outer_shadow(right_x, split_y, right_w, split_h, pane_r, false, 8, 4, 86);
        c.draw_glass_panel(right_x, split_y, right_w, split_h, pane_r, pal.window_tint, pal.window_alpha, true, pal.border_alpha);
        draw_multitask_dots(c, right_x + right_w / 2, split_y + 7, pal.fg_secondary);
        if let Some(uapp) = active_unified_app() {
            render_unified_app_scene_canvas(
                c,
                UnifiedRect::new(
                    right_x + 4,
                    split_y + 13,
                    right_w.saturating_sub(8),
                    split_h.saturating_sub(17),
                ),
                uapp,
                ArmFormFactor::Tablet,
            );
        } else {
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
    }

    // 3. Floating Frosted iPadOS Dock + active indicator + clear Home Indicator separation
    let dock_y = h.saturating_sub(dock_h + home_h + 4);
    let compact_tablet_apps: [ArmActiveApp; 5] = [
        ArmActiveApp::Overview,
        ArmActiveApp::Terminal,
        ArmActiveApp::Files,
        ArmActiveApp::SystemMonitor,
        if matches!(
            view.active_app,
            ArmActiveApp::Overview
                | ArmActiveApp::Terminal
                | ArmActiveApp::Files
                | ArmActiveApp::SystemMonitor
        ) {
            ArmActiveApp::TextEditor
        } else {
            view.active_app
        },
    ];
    let apps: &[ArmActiveApp] = if w >= 220 {
        &ALL_ARM_APPS
    } else {
        &compact_tablet_apps
    };
    let max_dock_w = w.saturating_sub(16);
    let per_slot = max_dock_w.saturating_sub(24) / apps.len().max(1);
    let icon_sz = dock_h
        .saturating_sub(14)
        .min(per_slot.saturating_sub(3))
        .clamp(14, 32);
    let icon_gap = if max_dock_w > apps.len() * icon_sz + 24 && apps.len() > 1 {
        ((max_dock_w - apps.len() * icon_sz - 24) / (apps.len() - 1)).clamp(3, 10)
    } else {
        3
    };
    let dock_w = (apps.len() * icon_sz + (apps.len().saturating_sub(1)) * icon_gap + 24).min(max_dock_w);
    let dock_x = w.saturating_sub(dock_w) / 2;
    let dock_r = (dock_h / 3).clamp(10, 16);

    if dock_w >= 40 {
        c.draw_outer_shadow(dock_x, dock_y, dock_w, dock_h, dock_r, false, 8, 4, 80);
        c.draw_glass_panel(dock_x, dock_y, dock_w, dock_h, dock_r, pal.dock_tint, pal.dock_alpha, true, pal.border_alpha);

        let total_w = apps.len() * icon_sz + (apps.len().saturating_sub(1)) * icon_gap;
        let ix0 = dock_x + dock_w.saturating_sub(total_w) / 2;
        let iy = dock_y + (dock_h.saturating_sub(icon_sz + 8)) / 2;
        let dot_cy_q4 = ((dock_y + dock_h.saturating_sub(6)) as i64) * 16 + 8;
        for (i, &app) in apps.iter().enumerate() {
            let ix = ix0 + i * (icon_sz + icon_gap);
            let is_act = view.active_app == app;
            draw_app_icon(c, ix, iy, icon_sz, app, is_act);
            if is_act {
                let cx_q4 = ((ix + icon_sz / 2) as i64) * 16;
                crate::icons::fill_circle_shaded_slice(c.fb, c.stride, c.h, cx_q4, dot_cy_q4, 40, pal.dot_col, pal.dot_col, pal.dot_col, 56);
                crate::icons::fill_circle_shaded_slice(c.fb, c.stride, c.h, cx_q4, dot_cy_q4, 28, pal.dot_col, pal.dot_col, pal.fg_secondary, 238);
            }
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
    if sx + sw > island_x + island_w + pad + 23 {
        crate::ui::draw_arm64_battery_glyph_slice(
            c.fb,
            c.stride,
            c.h,
            sx + sw - pad - 21,
            status_y + island_h.saturating_sub(10) / 2,
            86,
            false,
        );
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

    // 3. Consumer-Grade Vector Clock/Status & Live Activity Liquid Glass Cards
    let pal = active_glass_palette();
    if let Some(uapp) = active_unified_app() {
        if inner_w >= 48 && content_h >= 40 {
            render_unified_app_scene_canvas(
                c,
                UnifiedRect::new(sx + pad, content_y, inner_w, content_h),
                uapp,
                ArmFormFactor::Phone,
            );
        }
    } else if inner_w >= 80 && content_h >= 56 {
        // Card 1: Frosted Glass Clock & Silicon Status Widget (SF-Rounded SDF vector digits!)
        let c1_h = (content_h * 44 / 100).clamp(44, 86).min(content_h);
        c.draw_outer_shadow(sx + pad, content_y, inner_w, c1_h, 14, false, 6, 3, 70);
        c.draw_glass_panel(sx + pad, content_y, inner_w, c1_h, 14, pal.window_tint, pal.window_alpha, true, pal.border_alpha);

        let mut h_line = FixedBuf::<28>::new();
        let _ = write!(h_line, "WMOS {}", view.version);
        if c1_h >= 68 && inner_w >= 140 {
            let digit_h = 20usize;
            let clk_x = sx + pad + 11;
            let clk_y = content_y + 8;
            if !pal.is_light {
                crate::icons::draw_vector_digits_aa(
                    c.fb,
                    c.stride,
                    c.h,
                    clk_x,
                    clk_y + 1,
                    digit_h,
                    up_s.as_str(),
                    0x020610,
                    92,
                );
            }
            crate::icons::draw_vector_digits_aa(
                c.fb,
                c.stride,
                c.h,
                clk_x,
                clk_y,
                digit_h,
                up_s.as_str(),
                pal.fg_primary,
                255,
            );
            c.draw_text_semibold_clipped(
                sx + pad + 10,
                content_y + 33,
                inner_w.saturating_sub(20),
                h_line.as_str(),
                pal.fg_secondary,
            );
            let mut sub_line = FixedBuf::<28>::new();
            let _ = write!(sub_line, "EL{} \u{00B7} {} MHz \u{00B7} {} irq", view.el, view.timer_mhz, view.irq_ticks);
            c.draw_text_clipped(sx + pad + 10, content_y + 47, inner_w.saturating_sub(20), sub_line.as_str(), pal.accent_cyan, 1);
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
            c.draw_text_semibold_clipped(sx + pad + 8, content_y + 8, inner_w.saturating_sub(16), compact_h.as_str(), pal.fg_primary);
            let mut sub_line = FixedBuf::<28>::new();
            let _ = write!(sub_line, "{}MHz \u{00B7} IRQ {}", view.timer_mhz, view.irq_ticks);
            if c1_h >= 34 {
                c.draw_text_clipped(sx + pad + 8, content_y + 21, inner_w.saturating_sub(16), sub_line.as_str(), pal.accent_cyan, 1);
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
            c.draw_glass_panel(sx + pad, c2_y, tile_w, c2_h, 12, pal.window_tint, pal.window_alpha, true, pal.border_alpha);
            c.fill_circle_aa(((sx + pad + 10) as i64) * 16 + 8, ((c2_y + 11) as i64) * 16, 30, pal.accent_green, 255);
            c.draw_text_clipped(sx + pad + 17, c2_y + 7, tile_w.saturating_sub(22), "Storage", pal.fg_muted, 1);
            let mut blk_v = FixedBuf::<16>::new();
            let _ = write!(blk_v, "{}s", view.virtio_blk_sectors);
            c.draw_text_semibold_clipped(sx + pad + 8, c2_y + 21, tile_w.saturating_sub(14), blk_v.as_str(), pal.fg_primary);
            if c2_h >= 46 {
                let mut blk_sub = FixedBuf::<16>::new();
                let _ = write!(blk_sub, "{}K \u{00B7} {}f", view.virtio_blk_sectors / 2, view.vfs_files);
                c.draw_text_clipped(sx + pad + 8, c2_y + 35, tile_w.saturating_sub(14), blk_sub.as_str(), pal.fg_muted, 1);
            }

            // Right Live Activity tile: Network
            let tx2 = sx + pad + tile_w + tile_gap;
            c.draw_glass_panel(tx2, c2_y, tile_w, c2_h, 12, pal.window_tint, pal.window_alpha, true, pal.border_alpha);
            let (nc, nv, nsub) = if view.virtio_net_mac.is_some() {
                (pal.accent_cyan, "LINK UP", "VirtIO-Net")
            } else {
                (pal.fg_muted, "OFFLINE", "No Link")
            };
            c.fill_circle_aa(((tx2 + 10) as i64) * 16 + 8, ((c2_y + 11) as i64) * 16, 30, nc, 255);
            c.draw_text_clipped(tx2 + 17, c2_y + 7, tile_w.saturating_sub(22), "Net", pal.fg_muted, 1);
            c.draw_text_semibold_clipped(tx2 + 8, c2_y + 21, tile_w.saturating_sub(14), nv, pal.fg_primary);
            if c2_h >= 46 {
                c.draw_text_clipped(tx2 + 8, c2_y + 35, tile_w.saturating_sub(14), nsub, pal.fg_muted, 1);
            }

            // Card 3: Active App Live Activity Card when vertical room allows
            let c3_y = c2_y + c2_h + 8;
            let c3_h = cards_bottom.saturating_sub(c3_y);
            if c3_h >= 34 {
                c.draw_glass_panel(sx + pad, c3_y, inner_w, c3_h, 12, pal.window_tint, pal.window_alpha, true, pal.border_alpha);
                let mut a_hdr = FixedBuf::<28>::new();
                let _ = write!(a_hdr, "Live \u{00B7} {}", app_name(view.active_app));
                c.fill_circle_aa(((sx + pad + 11) as i64) * 16 + 8, ((c3_y + 11) as i64) * 16, 30, pal.accent_green, 255);
                c.draw_text_semibold_clipped(sx + pad + 19, c3_y + 7, inner_w.saturating_sub(26), a_hdr.as_str(), pal.fg_primary);
                if c3_h >= 48 {
                    c.blend_rect(sx + pad + 10, c3_y + 19, inner_w.saturating_sub(20), 1, pal.divider_col, pal.divider_alpha);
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
                            let col = if line.starts_with("[wmos") { pal.accent_green } else { pal.fg_secondary };
                            c.draw_text_clipped(sx + pad + 10, ly, inner_w.saturating_sub(20), line, col, 1);
                            ly += 12;
                        }
                        if ly + 10 <= c3_y + c3_h {
                            c.draw_text_clipped(sx + pad + 10, ly, inner_w.saturating_sub(26), "wmos-arm64> ", pal.accent_cyan, 1);
                            let cx = sx + pad + 10 + 12 * 8;
                            if cx + 6 < sx + pad + inner_w - 6 {
                                c.fill_rounded_rect(cx, ly, 5, 8, 1, pal.accent_green, 235);
                            }
                        }
                    }
                    ArmActiveApp::Files => {
                        c.draw_text_clipped(sx + pad + 10, line_y0, inner_w.saturating_sub(20), "/dev/vda + ramfs", pal.accent_cyan, 1);
                        if line_y0 + 20 <= c3_y + c3_h {
                            c.draw_text_clipped(sx + pad + 10, line_y0 + 13, inner_w.saturating_sub(20), "/proc telemetry live", pal.fg_muted, 1);
                        }
                    }
                    ArmActiveApp::SystemMonitor => {
                        c.draw_text_clipped(sx + pad + 10, line_y0, inner_w.saturating_sub(20), "ARM64 live telemetry", pal.accent_green, 1);
                        if line_y0 + 20 <= c3_y + c3_h {
                            let mut t_s = FixedBuf::<28>::new();
                            let _ = write!(t_s, "Heap {}/{}K", view.heap_used_kib, view.heap_total_kib);
                            c.draw_text_clipped(sx + pad + 10, line_y0 + 13, inner_w.saturating_sub(20), t_s.as_str(), pal.fg_secondary, 1);
                        }
                    }
                    ArmActiveApp::Overview => {
                        c.draw_text_clipped(sx + pad + 10, line_y0, inner_w.saturating_sub(20), "SpringBoard active", pal.accent_cyan, 1);
                        if line_y0 + 20 <= c3_y + c3_h {
                            c.draw_text_clipped(sx + pad + 10, line_y0 + 13, inner_w.saturating_sub(20), "AArch64 Liquid Glass", pal.fg_muted, 1);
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
                            if ed_dirty { pal.accent_amber } else { pal.accent_cyan },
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
                                pal.fg_secondary,
                                1,
                            );
                        }
                    }
                    ArmActiveApp::Calculator => {
                        let mut expr_s = FixedBuf::<32>::new();
                        let mut res_s = FixedBuf::<28>::new();
                        {
                            let _g = CalcGuard::acquire();
                            let st = unsafe { &mut *CALC_STATE.as_ptr() };
                            st.ensure_initialized();
                            let _ = expr_s.write_str(st.active_expr_str());
                            let _ = res_s.write_str(st.active_res_str());
                        }
                        let mut eq_l = FixedBuf::<44>::new();
                        let _ = write!(eq_l, "{} = {}", expr_s.as_str(), res_s.as_str());
                        c.draw_text_semibold_clipped(sx + pad + 10, line_y0, inner_w.saturating_sub(20), eq_l.as_str(), 0xFF9F0A);
                        if line_y0 + 20 <= c3_y + c3_h {
                            c.draw_text_clipped(sx + pad + 10, line_y0 + 13, inner_w.saturating_sub(20), "i128 fixed-pt · 8 tape", pal.fg_muted, 1);
                        }
                    }
                    ArmActiveApp::Calendar => {
                        let ev_cnt = {
                            let _g = CalendarGuard::acquire();
                            let st = unsafe { &mut *CALENDAR_STATE.as_ptr() };
                            st.ensure_initialized();
                            st.count
                        };
                        let mut cal_l = FixedBuf::<36>::new();
                        let _ = write!(cal_l, "May 15 · {} events", ev_cnt);
                        c.draw_text_semibold_clipped(sx + pad + 10, line_y0, inner_w.saturating_sub(20), cal_l.as_str(), pal.accent_red);
                        if line_y0 + 20 <= c3_y + c3_h {
                            c.draw_text_clipped(sx + pad + 10, line_y0 + 13, inner_w.saturating_sub(20), "CUP · BJS · TYO · LON", pal.fg_secondary, 1);
                        }
                    }
                    ArmActiveApp::Notes => {
                        let mut title_s = FixedBuf::<36>::new();
                        let n_cnt;
                        {
                            let _g = NotesGuard::acquire();
                            let st = unsafe { &mut *NOTES_STATE.as_ptr() };
                            st.ensure_initialized();
                            n_cnt = st.count;
                            if n_cnt > 0 {
                                let _ = title_s.write_str(st.items[st.active_idx.min(n_cnt - 1)].title_str());
                            }
                        }
                        c.draw_text_semibold_clipped(sx + pad + 10, line_y0, inner_w.saturating_sub(20), title_s.as_str(), pal.accent_amber);
                        if line_y0 + 20 <= c3_y + c3_h {
                            let mut meta = FixedBuf::<28>::new();
                            let _ = write!(meta, "{} notes · VFS synced", n_cnt);
                            c.draw_text_clipped(sx + pad + 10, line_y0 + 13, inner_w.saturating_sub(20), meta.as_str(), pal.fg_secondary, 1);
                        }
                    }
                    ArmActiveApp::Settings => {
                        let sc = crate::gpu::active_hidpi_scale_x100();
                        let mut s1 = FixedBuf::<36>::new();
                        let _ = write!(
                            s1,
                            "{} · {} · {}x",
                            crate::ui::current_wallpaper_name(),
                            crate::ui::current_glass_theme_name(),
                            (sc / 100).max(1)
                        );
                        c.draw_text_semibold_clipped(sx + pad + 10, line_y0, inner_w.saturating_sub(20), s1.as_str(), pal.accent_purple);
                        if line_y0 + 20 <= c3_y + c3_h {
                            c.draw_text_clipped(sx + pad + 10, line_y0 + 13, inner_w.saturating_sub(20), "ARM64 EL1 · MMU · EL0", pal.fg_secondary, 1);
                        }
                    }
                    ArmActiveApp::Browser => {
                        let mut url_s = FixedBuf::<44>::new();
                        let code;
                        {
                            let _g = BrowserGuard::acquire();
                            let st = unsafe { &mut *BROWSER_STATE.as_ptr() };
                            st.ensure_initialized();
                            let _ = url_s.write_str(st.url_str());
                            code = st.status_code;
                        }
                        c.draw_text_semibold_clipped(sx + pad + 10, line_y0, inner_w.saturating_sub(20), url_s.as_str(), pal.accent_blue);
                        if line_y0 + 20 <= c3_y + c3_h {
                            let mut st_l = FixedBuf::<28>::new();
                            let _ = write!(st_l, "HTTP {} · Safari HTML", code);
                            c.draw_text_clipped(sx + pad + 10, line_y0 + 13, inner_w.saturating_sub(20), st_l.as_str(), pal.accent_green, 1);
                        }
                    }
                    ArmActiveApp::MediaPlayer => {
                        let pl = active_playlist();
                        let tidx = MEDIA_TRACK_IDX.load(Ordering::Acquire) % pl.len();
                        let trk = pl[tidx];
                        c.draw_text_semibold_clipped(sx + pad + 10, line_y0, inner_w.saturating_sub(20), trk.title, pal.accent_red);
                        if line_y0 + 20 <= c3_y + c3_h {
                            let mut ms = FixedBuf::<32>::new();
                            let _ = write!(ms, "{} · {} BPM", trk.artist, trk.bpm);
                            c.draw_text_clipped(sx + pad + 10, line_y0 + 13, inner_w.saturating_sub(20), ms.as_str(), pal.fg_secondary, 1);
                        }
                    }
                }
            }
        }
    }

    // 4. Sleek 4-Icon SpringBoard App Grid Row above the Frosted Dock with soft shadowed labels
    if show_springboard {
        let sb_labels = [
            crate::cjk_ime::tr("Calc", "计算"),
            crate::cjk_ime::tr("Cal", "日历"),
            crate::cjk_ime::tr("Notes", "笔记"),
            crate::cjk_ime::tr("Prefs", "设置"),
        ];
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
                let lw = text_width(lbl);
                let lx = ix + sb_icon_sz / 2;
                let tx = lx.saturating_sub(lw / 2);
                c.draw_text_shadow_clipped(tx, sb_y + sb_icon_sz + 4, lw + 4, lbl, 0xF8FAFC, false, 168);
            }
        }
    }

    // 5. Frosted Liquid Glass iOS 5-Icon Dock honoring active glass theme
    let dock_slot4 = if matches!(
        view.active_app,
        ArmActiveApp::Overview
            | ArmActiveApp::Terminal
            | ArmActiveApp::Files
            | ArmActiveApp::SystemMonitor
    ) {
        ArmActiveApp::TextEditor
    } else {
        view.active_app
    };
    let apps = [
        ArmActiveApp::Overview,
        ArmActiveApp::Terminal,
        ArmActiveApp::Files,
        ArmActiveApp::SystemMonitor,
        dock_slot4,
    ];
    let dock_x = sx + pad;
    let dock_w = inner_w;
    let dock_r = (dock_h / 3).clamp(12, 18);
    c.draw_outer_shadow(dock_x, dock_y, dock_w, dock_h, dock_r, false, 6, 3, 72);
    c.draw_glass_panel(dock_x, dock_y, dock_w, dock_h, dock_r, pal.dock_tint, pal.dock_alpha, true, pal.border_alpha);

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
            crate::icons::fill_circle_shaded_slice(c.fb, c.stride, c.h, cx_q4, dot_cy_q4, 28, pal.dot_col, pal.dot_col, pal.fg_secondary, 238);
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
        "[wmos-arm64] boot ok (v92.0.0)",
        "[wmos-arm64] virtio-blk ok sectors=2048",
        "[wmos-arm64] virtio-net ok mac=52:54:00:12:34:56",
        "ready for unified multi-form UI",
    ];
    let mut view = ArmShellView {
        version: "v92.0.0",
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

/// Verifies rounded-corner (`r=9`) clipping on both TextEditor (toolbar, status bar, gutter)
/// and Files (column header, zebra rows) using a sentinel backdrop in static `.bss` `SELFTEST_FB`.
pub fn verify_rounded_corner_clip_selftest() -> bool {
    const SENTINEL: u32 = 0xD02090;
    const W: usize = 320;
    const H: usize = 240;

    let lines: [&str; 2] = ["[wmos-arm64] clip check", "ready"];
    let view = ArmShellView {
        version: "v92.0.0",
        form_factor: ArmFormFactor::Desktop,
        active_app: ArmActiveApp::TextEditor,
        el: 1,
        midr: 0x410F_D083,
        timer_mhz: 62,
        uptime_ms: 12_000,
        irq_ticks: 100,
        heap_used_kib: 128,
        heap_total_kib: 1024,
        vfs_files: 6,
        virtio_blk_sectors: 2048,
        virtio_net_mac: None,
        terminal_lines: &lines,
    };

    let fb = unsafe { &mut *SELFTEST_FB.as_ptr() };

    // 1. TextEditor rounded card `(ix=28, iy=28, iw=264, ih=184, r=9)` inside `(20, 20, 280, 200)`
    for px in fb.iter_mut() {
        *px = SENTINEL;
    }
    {
        let mut c = Canvas::new(fb, W, H);
        draw_editor_pane(&mut c, 20, 20, 280, 200, &view);
    }
    let ed_corners = [
        (28usize, 28usize),
        (28 + 263, 28),
        (28, 28 + 183),
        (28 + 263, 28 + 183),
    ];
    for &(cx, cy) in &ed_corners {
        if (fb[cy * W + cx] & 0x00FF_FFFF) != SENTINEL {
            return false;
        }
    }
    if (fb[36 * W + 40] & 0x00FF_FFFF) == SENTINEL || (fb[202 * W + 60] & 0x00FF_FFFF) == SENTINEL {
        return false;
    }

    // 2. Files rounded card (`list_x=30, list_y=46, inner_w=260, r=9`) inside `(20, 20, 280, 200)`
    for px in fb.iter_mut() {
        *px = SENTINEL;
    }
    {
        let mut c = Canvas::new(fb, W, H);
        draw_files_pane(&mut c, 20, 20, 280, 200, &view);
    }
    let file_top_corners = [(30usize, 46usize), (30 + 259, 46)];
    for &(cx, cy) in &file_top_corners {
        if (fb[cy * W + cx] & 0x00FF_FFFF) != SENTINEL {
            return false;
        }
    }
    if (fb[52 * W + 48] & 0x00FF_FFFF) == SENTINEL {
        return false;
    }

    true
}

/// Verifies `Dark` -> `Light` -> `Vibrant` -> `Dark` Liquid Glass theme switching renders valid,
/// pairwise distinct frames into static `.bss` `SELFTEST_FB`.
pub fn verify_glass_themes_selftest() -> bool {
    let lines: [&str; 2] = ["[wmos-arm64] theme check", "Liquid Glass v73"];
    let view = ArmShellView {
        version: "v92.0.0",
        form_factor: ArmFormFactor::Desktop,
        active_app: ArmActiveApp::Overview,
        el: 1,
        midr: 0x410F_D083,
        timer_mhz: 62,
        uptime_ms: 15_000,
        irq_ticks: 240,
        heap_used_kib: 160,
        heap_total_kib: 1024,
        vfs_files: 8,
        virtio_blk_sectors: 2048,
        virtio_net_mac: Some([0x52, 0x54, 0x00, 0x12, 0x34, 0x56]),
        terminal_lines: &lines,
    };

    let fb = unsafe { &mut *SELFTEST_FB.as_ptr() };
    let presets = ["dark", "light", "vibrant"];
    let mut hashes = [0u64; 3];

    for (idx, &name) in presets.iter().enumerate() {
        if crate::ui::set_glass_theme(name) != Ok(name) {
            let _ = crate::ui::set_glass_theme("dark");
            return false;
        }
        if crate::ui::current_glass_theme_name() != name {
            let _ = crate::ui::set_glass_theme("dark");
            return false;
        }
        for px in fb.iter_mut() {
            *px = 0;
        }
        render_unified_ui(fb, 320, 240, &view);
        let (h, distinct, span) = measure_frame_stats(fb, 320, 240);
        if distinct < 24 || span < 100 {
            let _ = crate::ui::set_glass_theme("dark");
            return false;
        }
        hashes[idx] = h;
    }

    let restored = crate::ui::set_glass_theme("dark") == Ok("dark")
        && crate::ui::current_glass_theme_name() == "dark";
    restored && hashes[0] != hashes[1] && hashes[1] != hashes[2] && hashes[0] != hashes[2]
}

/// Wave 2 (`v92.0.0`) Self-Test: verifies all 6 new interactive Apple Liquid Glass apps
/// (`Calculator`, `Calendar`, `Notes`, `Settings`, `Browser`, `MediaPlayer`) across logic APIs
/// and multi-form-factor rendering on static `.bss` `SELFTEST_FB` (`320x240`), asserting non-zero
/// luminance variance, distinct rendered frames, rounded-corner clipping, and zero panics.
pub fn apps_v75_selftest() -> bool {
    // 1. Calculator pure-integer `i128` fixed-point math & 8-entry tape verification
    if app_eval_calc("(12+8)*5") != "100" {
        return false;
    }
    if app_eval_calc("10/4") != "2.5" {
        return false;
    }
    if app_eval_calc("1/3") != "0.3333" {
        return false;
    }
    if app_eval_calc("-(7+3)*2 + 17%5") != "-18" {
        return false;
    }
    if !app_eval_calc("1/0").starts_with("Err:") {
        return false;
    }
    // Leave `(12+8)*5 = 100` active for crisp Calculator LCD render
    if app_eval_calc("(12+8)*5") != "100" {
        return false;
    }

    // 2. Calendar pure-integer Sakamoto verification + event add API
    if sakamoto_dow(2026, 5, 1) != 5 || days_in_month(2026, 2) != 28 || days_in_month(2024, 2) != 29 {
        return false;
    }
    let cal_cnt = app_calendar_add_event("v75 ARM64 Launch");
    if cal_cnt < 4 {
        return false;
    }

    // 3. Notes Markdown store + live VFS persistence verification
    let before_notes = app_notes_count();
    if !app_notes_save(
        "WMOS v75 Check",
        "# Verification\n- [x] Pure Integer Math\n- [x] VFS Live Save\n- [ ] Ship v75",
    ) {
        return false;
    }
    if app_notes_count() < before_notes {
        return false;
    }

    // 4. Browser wired to `crate::net_audio::http_fetch`
    let browser_res = app_browser_open("http://wmos.local/");
    if browser_res.is_empty() || !browser_res.contains("200") {
        return false;
    }

    // 5. MediaPlayer wired to `crate::net_audio::playlist` + `sample_spectrum_bars`
    let track_title = app_media_play(0);
    if track_title.is_empty() {
        return false;
    }

    // 6. Render ALL 6 new apps onto static `SELFTEST_FB` (`320x240`) & check pixel stats + uniqueness
    let lines: [&str; 3] = [
        "[wmos-arm64] boot ok (v92.0.0)",
        "[wmos-arm64] 10-app Liquid Glass suite ready",
        "wmos-arm64> apps_v75_selftest",
    ];
    let mut view = ArmShellView {
        version: "v92.0.0",
        form_factor: ArmFormFactor::Desktop,
        active_app: ArmActiveApp::Calculator,
        el: 1,
        midr: 0x410F_D083,
        timer_mhz: 62,
        uptime_ms: 95_000,
        irq_ticks: 2_048,
        heap_used_kib: 256,
        heap_total_kib: 1024,
        vfs_files: 14,
        virtio_blk_sectors: 2048,
        virtio_net_mac: Some([0x52, 0x54, 0x00, 0x12, 0x34, 0x56]),
        terminal_lines: &lines,
    };

    let new_apps = [
        ArmActiveApp::Calculator,
        ArmActiveApp::Calendar,
        ArmActiveApp::Notes,
        ArmActiveApp::Settings,
        ArmActiveApp::Browser,
        ArmActiveApp::MediaPlayer,
    ];

    let fb = unsafe { &mut *SELFTEST_FB.as_ptr() };
    let mut hashes = [0u64; 6];

    for (idx, &app) in new_apps.iter().enumerate() {
        view.form_factor = ArmFormFactor::Desktop;
        view.active_app = app;
        for px in fb.iter_mut() {
            *px = 0;
        }
        render_unified_ui(fb, 320, 240, &view);
        let non_zero = fb.iter().any(|&p| (p & 0x00FF_FFFF) != 0);
        let (h, distinct, span) = measure_frame_stats(fb, 320, 240);
        if !non_zero || distinct < 24 || span < 100 {
            return false;
        }
        hashes[idx] = h;
    }

    // Ensure every new app renders a visually distinct frame
    for i in 0..hashes.len() {
        for j in (i + 1)..hashes.len() {
            if hashes[i] == hashes[j] {
                return false;
            }
        }
    }

    // 7. Verify Tablet Split View & Phone Portrait render cleanly for new apps
    for &app in &[ArmActiveApp::Browser, ArmActiveApp::MediaPlayer, ArmActiveApp::Settings] {
        view.form_factor = ArmFormFactor::Tablet;
        view.active_app = app;
        for px in fb.iter_mut() {
            *px = 0;
        }
        render_unified_ui(fb, 320, 240, &view);
        let (_, distinct, span) = measure_frame_stats(fb, 320, 240);
        if distinct < 24 || span < 100 {
            return false;
        }

        view.form_factor = ArmFormFactor::Phone;
        let portrait_n = 180 * 320;
        for px in fb[..portrait_n].iter_mut() {
            *px = 0;
        }
        render_unified_ui(&mut fb[..portrait_n], 180, 320, &view);
        let (_, p_dist, p_span) = measure_frame_stats(&fb[..portrait_n], 180, 320);
        if p_dist < 24 || p_span < 100 {
            return false;
        }
    }

    // 8. Verify rounded-corner clipping on Browser & Calculator panes (zero corner bleed)
    const SENTINEL: u32 = 0xD02090;
    for px in fb.iter_mut() {
        *px = SENTINEL;
    }
    {
        let mut c = Canvas::new(fb, 320, 240);
        draw_browser_pane(&mut c, 20, 20, 280, 200, &view);
    }
    for &(cx, cy) in &[(28usize, 28usize), (28 + 263, 28), (28, 28 + 183), (28 + 263, 28 + 183)] {
        if (fb[cy * 320 + cx] & 0x00FF_FFFF) != SENTINEL {
            return false;
        }
    }

    // 9. Degenerate/truncated slice safety checks across new apps
    view.form_factor = ArmFormFactor::Desktop;
    for &app in &new_apps {
        view.active_app = app;
        render_unified_ui(&mut [], 0, 0, &view);
        render_unified_ui(&mut fb[..256], 16, 16, &view);
        render_unified_ui(&mut fb[..100], 640, 480, &view);
    }

    true
}

// ============================================================================
// Wave 3 (`v92.0.0`) Dual-Arch 24-App Commercial Suite Integration (`wmos-core`)
// ============================================================================

static UNIFIED_SUITE_LOCK: AtomicBool = AtomicBool::new(false);
static UNIFIED_SUITE_STATE: SelftestBufCell<Option<UnifiedSuiteState>> =
    SelftestBufCell::new(None);
/// `0` = `None` (preserve default `ArmActiveApp` / `Overview` rendering),
/// `1..=24` = `Some(UnifiedAppId::ALL[slot - 1])`.
static ACTIVE_UNIFIED_APP_SLOT: AtomicU8 = AtomicU8::new(0);

struct UnifiedSuiteGuard;

impl UnifiedSuiteGuard {
    fn acquire() -> Self {
        while UNIFIED_SUITE_LOCK
            .compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            core::hint::spin_loop();
        }
        Self
    }
}

impl Drop for UnifiedSuiteGuard {
    fn drop(&mut self) {
        UNIFIED_SUITE_LOCK.store(false, Ordering::Release);
    }
}

fn with_unified_suite_mut<R>(f: impl FnOnce(&mut UnifiedSuiteState) -> R) -> R {
    let _guard = UnifiedSuiteGuard::acquire();
    let slot = unsafe { &mut *UNIFIED_SUITE_STATE.as_ptr() };
    let suite = slot.get_or_insert_with(UnifiedSuiteState::new);
    f(suite)
}

/// Sets or clears the active 24-app `UnifiedAppId` override on ARM64.
/// When `None`, `render_unified_ui` renders the legacy `ArmActiveApp` / `Overview` desktop unchanged.
#[allow(dead_code)]
pub fn set_active_unified_app(app: Option<UnifiedAppId>) {
    match app {
        Some(id) => {
            with_unified_suite_mut(|suite| suite.open_app(id));
            ACTIVE_UNIFIED_APP_SLOT.store((id.index() as u8) + 1, Ordering::Release);
        }
        None => {
            ACTIVE_UNIFIED_APP_SLOT.store(0, Ordering::Release);
        }
    }
}

/// Returns the currently selected `UnifiedAppId` override, if active.
#[allow(dead_code)]
pub fn active_unified_app() -> Option<UnifiedAppId> {
    let raw = ACTIVE_UNIFIED_APP_SLOT.load(Ordering::Acquire) as usize;
    if raw == 0 || raw > UNIFIED_APP_COUNT {
        None
    } else {
        Some(UnifiedAppId::ALL[raw - 1])
    }
}

/// Opens one of the 24 unified commercial applications by canonical slug or CLI alias.
#[allow(dead_code)]
pub fn open_unified_app_by_slug(slug: &str) -> bool {
    if let Some(app) = UnifiedAppId::from_slug(slug) {
        set_active_unified_app(Some(app));
        true
    } else {
        false
    }
}

/// Dispatches an interactive domain command into the shared 24-app `UnifiedSuiteState` singleton.
#[allow(dead_code)]
pub fn dispatch_unified_suite_cmd(cmd: &str) -> Result<String, &'static str> {
    let (res, new_active, touched_open) = with_unified_suite_mut(|suite| {
        let before = suite.active_app;
        let out = suite.dispatch_command(cmd);
        let head = cmd.trim().split_whitespace().next().unwrap_or("");
        let explicit_open = head.eq_ignore_ascii_case("open") || head.eq_ignore_ascii_case("app");
        (out, suite.active_app, explicit_open || suite.active_app != before)
    });
    if res.is_ok() && touched_open && ACTIVE_UNIFIED_APP_SLOT.load(Ordering::Acquire) != 0 {
        ACTIVE_UNIFIED_APP_SLOT.store((new_active.index() as u8) + 1, Ordering::Release);
    }
    res
}

/// Returns the total catalog count (`24`) of unified cross-architecture commercial apps.
#[allow(dead_code)]
pub const fn unified_app_catalog_count() -> usize {
    UNIFIED_APP_COUNT
}

#[inline]
const fn arm_to_unified_form(form: ArmFormFactor) -> UnifiedFormFactor {
    match form {
        ArmFormFactor::Desktop => UnifiedFormFactor::Desktop,
        ArmFormFactor::Tablet => UnifiedFormFactor::Tablet,
        ArmFormFactor::Phone => UnifiedFormFactor::Phone,
    }
}

fn render_unified_app_scene_canvas(
    c: &mut Canvas<'_>,
    rect: UnifiedRect,
    app: UnifiedAppId,
    form: ArmFormFactor,
) {
    if c.w == 0 || c.h == 0 || rect.is_empty() {
        return;
    }
    let Some(vp) = rect.intersect(UnifiedRect::new(0, 0, c.w, c.h)) else {
        return;
    };
    let pal = active_glass_palette();
    let dark_mode = !pal.is_light;
    let uform = arm_to_unified_form(form);
    let cmds = with_unified_suite_mut(|suite| suite.emit_app_scene(app, uform, vp, dark_mode));

    for cmd in &cmds {
        match cmd {
            UnifiedDrawCmd::RoundedPanel {
                rect: r,
                radius,
                fill_argb,
                border_argb,
            } => {
                let fa = ((*fill_argb >> 24) & 0xFF) as u8;
                let fc = *fill_argb & 0x00FF_FFFF;
                if fa > 0 {
                    c.fill_rounded_rect(r.x, r.y, r.w, r.h, *radius, fc, fa);
                    if r.w >= 12 && r.h >= 12 && *radius >= 3 {
                        // Subtle top Liquid Glass specular highlight strictly inside rounded corners
                        c.blend_rect_clipped_rounded(
                            r.x,
                            r.y,
                            r.w,
                            r.h,
                            *radius,
                            r.x + 2,
                            r.y + 1,
                            r.w.saturating_sub(4),
                            1,
                            0xFFFFFF,
                            if dark_mode { 36 } else { 64 },
                        );
                    }
                }
                let ba = ((*border_argb >> 24) & 0xFF) as u8;
                let bc = *border_argb & 0x00FF_FFFF;
                if ba > 0 {
                    c.stroke_rounded_rect(r.x, r.y, r.w, r.h, *radius, bc, ba);
                }
            }
            UnifiedDrawCmd::AccentPill {
                rect: r,
                fill_argb,
                label,
            } => {
                let rad = (r.h / 2).clamp(2, 6);
                let fa = ((*fill_argb >> 24) & 0xFF) as u8;
                let fc = *fill_argb & 0x00FF_FFFF;
                c.fill_rounded_rect(r.x, r.y, r.w, r.h, rad, fc, fa.max(176));
                draw_top_specular_rim_slice(c.fb, c.stride, c.h, r.x, r.y, r.w, rad, 56);
                c.stroke_rounded_rect(r.x, r.y, r.w, r.h, rad, 0xFFFFFF, 60);
                let tw = text_width(label.as_str());
                let tx = r.x + r.w.saturating_sub(tw) / 2;
                let ty = r.y + r.h.saturating_sub(8) / 2;
                let max_w = r.right().saturating_sub(tx).min(vp.right().saturating_sub(tx));
                if max_w > 0 && !label.is_empty() {
                    if !label.chars().any(crate::cjk_ime::is_cjk_char) {
                        draw_text_aa(
                            c.fb,
                            c.stride,
                            c.h,
                            tx,
                            ty,
                            max_w,
                            label.as_str(),
                            0xFFFFFF,
                            true,
                        );
                    } else {
                        c.draw_text_semibold_clipped(tx, ty, max_w, label.as_str(), 0xFFFFFF);
                    }
                }
            }
            UnifiedDrawCmd::TextRun {
                x,
                y,
                color_argb,
                bold,
                text,
            } => {
                let rgb = *color_argb & 0x00FF_FFFF;
                let max_w = vp.right().saturating_sub(*x);
                if max_w > 0 && *y < vp.bottom() {
                    if !text.chars().any(crate::cjk_ime::is_cjk_char) {
                        draw_text_aa(
                            c.fb,
                            c.stride,
                            c.h,
                            *x,
                            *y,
                            max_w,
                            text.as_str(),
                            rgb,
                            *bold,
                        );
                    } else {
                        c.draw_text_mixed(*x, *y, max_w, text.as_str(), rgb, *bold, 0);
                    }
                }
            }
            UnifiedDrawCmd::MetricBar {
                rect: r,
                ratio_permille,
                fill_argb,
                track_argb,
            } => {
                let rad = (r.h / 2).max(1);
                let ta = ((*track_argb >> 24) & 0xFF) as u8;
                let tc = *track_argb & 0x00FF_FFFF;
                c.fill_rounded_rect(r.x, r.y, r.w, r.h, rad, tc, ta.max(140));
                let perm = (*ratio_permille).min(1000) as usize;
                if perm > 0 && r.w >= 4 {
                    let fw = ((r.w * perm) / 1000).max(rad * 2).min(r.w);
                    let fc = *fill_argb & 0x00FF_FFFF;
                    for dy in 0..r.h {
                        let py = r.y + dy;
                        if py >= c.h {
                            break;
                        }
                        let row = py * c.stride;
                        for dx in 0..fw {
                            let px = r.x + dx;
                            if px >= c.w {
                                break;
                            }
                            let cov = rounded_rect_coverage(dx, dy, fw, r.h, rad);
                            if cov > 0 {
                                let shade = if dy == 0 && r.h >= 4 {
                                    blend_pixel(fc, 0xFFFFFF, 44)
                                } else {
                                    fc
                                };
                                c.fb[row + px] = blend_pixel(c.fb[row + px], shade, cov);
                            }
                        }
                    }
                }
            }
            UnifiedDrawCmd::Divider {
                x,
                y,
                len,
                horizontal,
                color_argb,
            } => {
                let a = ((*color_argb >> 24) & 0xFF) as u8;
                let col = *color_argb & 0x00FF_FFFF;
                if *horizontal {
                    c.blend_rect(*x, *y, *len, 1, col, a.max(24));
                } else {
                    c.blend_rect(*x, *y, 1, *len, col, a.max(24));
                }
            }
            UnifiedDrawCmd::ColorSwatch {
                rect: r,
                color_argb,
            } => {
                let rad = (r.w.min(r.h) / 4).clamp(2, 6);
                let a = ((*color_argb >> 24) & 0xFF) as u8;
                let col = *color_argb & 0x00FF_FFFF;
                c.fill_rounded_rect(r.x, r.y, r.w, r.h, rad, col, a.max(220));
                c.stroke_rounded_rect(r.x, r.y, r.w, r.h, rad, 0xFFFFFF, 64);
            }
        }
    }
}

/// Rasterizes any of the 24 cross-architecture `UnifiedAppId` Liquid Glass scenes into `fb`
/// inside `rect` across `Desktop`, `Tablet`, or `Phone` form factors.
#[allow(dead_code)]
pub fn render_unified_app_scene(
    fb: &mut [u32],
    w: usize,
    h: usize,
    rect: UnifiedRect,
    app: UnifiedAppId,
    form: ArmFormFactor,
) {
    let mut canvas = Canvas::new(fb, w, h);
    render_unified_app_scene_canvas(&mut canvas, rect, app, form);
}

/// Wave 3 (`v92.0.0`) Self-Test: verifies `wmos_core::unified_suite::unified_suite_core_selftest()`,
/// dispatches live interactive commands across Mail, HomeIoT, Chat, and AppStore, and rasterizes
/// all 24 `UnifiedAppId::ALL` apps across Desktop, Tablet, and Phone into `SELFTEST_FB` (`320x240`),
/// verifying non-zero distinct rendered pixel checksums for every app and form factor.
#[allow(dead_code)]
pub fn unified_24apps_v83_selftest() -> bool {
    if unified_app_catalog_count() != 24 {
        return false;
    }
    if !wmos_core::unified_suite::unified_suite_core_selftest() {
        return false;
    }

    // Verify slug resolution & interactive command mutations
    for &app in &UnifiedAppId::ALL {
        if !open_unified_app_by_slug(app.descriptor().slug) {
            set_active_unified_app(None);
            return false;
        }
        if active_unified_app() != Some(app) {
            set_active_unified_app(None);
            return false;
        }
    }

    for cmd in [
        "mail send arm64@wmos.io Dual_Arch_v83_Ready",
        "home toggle 0",
        "chat send Liquid_Glass_24Apps_Synced",
        "store install org.wmos.xcode",
    ] {
        if dispatch_unified_suite_cmd(cmd).is_err() {
            set_active_unified_app(None);
            return false;
        }
    }

    let fb = unsafe { &mut *SELFTEST_FB.as_ptr() };
    let vp = UnifiedRect::new(8, 10, 304, 220);
    let forms = [
        ArmFormFactor::Desktop,
        ArmFormFactor::Tablet,
        ArmFormFactor::Phone,
    ];
    let mut hashes = [[0u64; UNIFIED_APP_COUNT]; 3];

    for (fi, &form) in forms.iter().enumerate() {
        for (ai, &app) in UnifiedAppId::ALL.iter().enumerate() {
            for px in fb.iter_mut() {
                *px = 0x050914;
            }
            render_unified_app_scene(fb, 320, 240, vp, app, form);
            let (hash, distinct_luma, span) = measure_frame_stats(fb, 320, 240);
            if hash == 0 || distinct_luma < 8 || span < 80 {
                set_active_unified_app(None);
                return false;
            }
            hashes[fi][ai] = hash;
        }
        // Every app within the same form factor must render a unique pixel checksum
        for i in 0..UNIFIED_APP_COUNT {
            for j in (i + 1)..UNIFIED_APP_COUNT {
                if hashes[fi][i] == hashes[fi][j] {
                    set_active_unified_app(None);
                    return false;
                }
            }
        }
    }

    // Every app must render distinct pixel checksums across Desktop, Tablet, and Phone
    for ai in 0..UNIFIED_APP_COUNT {
        if hashes[0][ai] == hashes[1][ai]
            || hashes[1][ai] == hashes[2][ai]
            || hashes[0][ai] == hashes[2][ai]
        {
            set_active_unified_app(None);
            return false;
        }
    }

    // Also verify full-shell `render_unified_ui` integration when an override app is active,
    // then restore `None` so default Overview / legacy `ArmActiveApp` rendering is untouched.
    let lines: [&str; 2] = ["[wmos-arm64] unified 24-app suite ok", "ready"];
    let view = ArmShellView {
        version: "v92.0.0",
        form_factor: ArmFormFactor::Desktop,
        active_app: ArmActiveApp::Overview,
        el: 1,
        midr: 0x410F_D083,
        timer_mhz: 62,
        uptime_ms: 64_000,
        irq_ticks: 1_600,
        heap_used_kib: 224,
        heap_total_kib: 1024,
        vfs_files: 16,
        virtio_blk_sectors: 2048,
        virtio_net_mac: Some([0x52, 0x54, 0x00, 0x12, 0x34, 0x56]),
        terminal_lines: &lines,
    };
    set_active_unified_app(Some(UnifiedAppId::Mail));
    for px in fb.iter_mut() {
        *px = 0;
    }
    render_unified_ui(fb, 320, 240, &view);
    let (mail_shell_hash, mail_distinct, mail_span) = measure_frame_stats(fb, 320, 240);

    set_active_unified_app(None);
    for px in fb.iter_mut() {
        *px = 0;
    }
    render_unified_ui(fb, 320, 240, &view);
    let (default_shell_hash, _, _) = measure_frame_stats(fb, 320, 240);

    mail_distinct >= 20 && mail_span >= 100 && mail_shell_hash != default_shell_hash
}

// ============================================================================
// WMOS v92.0.0 Sequoia Snap Tiling, Multi-Window Manager, Quick Look & Writing Tools
// ============================================================================

/// Sequoia snap-tiling window placement zones.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ArmSnapZone {
    Left,
    Right,
    Fill,
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
}

impl ArmSnapZone {
    pub const ALL: [Self; 7] = [
        Self::Left,
        Self::Right,
        Self::Fill,
        Self::TopLeft,
        Self::TopRight,
        Self::BottomLeft,
        Self::BottomRight,
    ];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Left => "Tile Left",
            Self::Right => "Tile Right",
            Self::Fill => "Fill Screen",
            Self::TopLeft => "Top Left",
            Self::TopRight => "Top Right",
            Self::BottomLeft => "Bottom Left",
            Self::BottomRight => "Bottom Right",
        }
    }

    /// Computes clipped tile geometry inside the usable desktop area between menu bar and Dock.
    pub const fn compute_rect(
        self,
        scr_w: usize,
        scr_h: usize,
        menu_h: usize,
        dock_h: usize,
    ) -> UnifiedRect {
        const PAD: usize = 8;
        const GAP: usize = 6;
        let top = if menu_h + PAD < scr_h { menu_h + PAD } else { 0 };
        let bottom_reserve = dock_h + PAD;
        let usable_h = if scr_h > top + bottom_reserve {
            scr_h - top - bottom_reserve
        } else {
            scr_h.saturating_sub(top)
        };
        let usable_w = if scr_w > PAD * 2 {
            scr_w - PAD * 2
        } else {
            scr_w
        };
        let half_w = usable_w.saturating_sub(GAP) / 2;
        let half_h = usable_h.saturating_sub(GAP) / 2;
        let right_x = PAD + half_w + GAP;
        let bottom_y = top + half_h + GAP;

        match self {
            Self::Fill => UnifiedRect::new(PAD, top, usable_w, usable_h),
            Self::Left => UnifiedRect::new(PAD, top, half_w, usable_h),
            Self::Right => UnifiedRect::new(right_x, top, usable_w.saturating_sub(half_w + GAP), usable_h),
            Self::TopLeft => UnifiedRect::new(PAD, top, half_w, half_h),
            Self::TopRight => UnifiedRect::new(right_x, top, usable_w.saturating_sub(half_w + GAP), half_h),
            Self::BottomLeft => UnifiedRect::new(PAD, bottom_y, half_w, usable_h.saturating_sub(half_h + GAP)),
            Self::BottomRight => UnifiedRect::new(
                right_x,
                bottom_y,
                usable_w.saturating_sub(half_w + GAP),
                usable_h.saturating_sub(half_h + GAP),
            ),
        }
    }
}

/// Bounds and focus descriptor for a floating Sequoia desktop window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ArmFloatingWindow {
    pub id: u32,
    pub app: UnifiedAppId,
    pub rect: UnifiedRect,
    pub snap_zone: Option<ArmSnapZone>,
    pub focused: bool,
    pub minimized: bool,
}

/// Floating multi-window bounds and snap-tiling preview state manager.
pub struct ArmWindowManager {
    pub windows: Vec<ArmFloatingWindow>,
    pub next_id: u32,
    pub active_snap_preview: Option<ArmSnapZone>,
}

impl Default for ArmWindowManager {
    fn default() -> Self {
        Self::new()
    }
}

impl ArmWindowManager {
    pub fn new() -> Self {
        Self {
            windows: Vec::new(),
            next_id: 1,
            active_snap_preview: None,
        }
    }

    pub fn open_window(&mut self, app: UnifiedAppId, rect: UnifiedRect) -> u32 {
        let id = self.next_id;
        self.next_id = self.next_id.saturating_add(1);
        for w in &mut self.windows {
            w.focused = false;
        }
        self.windows.push(ArmFloatingWindow {
            id,
            app,
            rect,
            snap_zone: None,
            focused: true,
            minimized: false,
        });
        id
    }

    pub fn focus_window(&mut self, id: u32) -> bool {
        let mut found = false;
        for w in &mut self.windows {
            let is_target = w.id == id;
            w.focused = is_target;
            if is_target {
                w.minimized = false;
                found = true;
            }
        }
        found
    }

    pub fn snap_window(
        &mut self,
        id: u32,
        zone: ArmSnapZone,
        scr_w: usize,
        scr_h: usize,
    ) -> bool {
        let target_rect = zone.compute_rect(scr_w, scr_h, 24, 58);
        for w in &mut self.windows {
            if w.id == id {
                w.rect = target_rect;
                w.snap_zone = Some(zone);
                w.minimized = false;
                self.active_snap_preview = None;
                return true;
            }
        }
        false
    }

    pub fn set_snap_preview(&mut self, zone: Option<ArmSnapZone>) {
        self.active_snap_preview = zone;
    }

    pub fn focused_window(&self) -> Option<&ArmFloatingWindow> {
        self.windows.iter().find(|w| w.focused)
    }

    pub fn close_window(&mut self, id: u32) -> bool {
        if let Some(pos) = self.windows.iter().position(|w| w.id == id) {
            self.windows.remove(pos);
            if let Some(last) = self.windows.last_mut() {
                last.focused = true;
            }
            true
        } else {
            false
        }
    }
}

/// Renders a frosted Sequoia snap-tiling preview overlay inside `zone`.
pub fn render_snap_preview_overlay(fb: &mut [u32], w: usize, h: usize, zone: ArmSnapZone) {
    if w == 0 || h == 0 || fb.len() < w.saturating_mul(h) {
        return;
    }
    let rect = zone.compute_rect(w, h, 24, 58);
    if rect.w < 16 || rect.h < 16 {
        return;
    }
    let pal = active_glass_palette();
    let mut c = Canvas::new(fb, w, h);
    let rad = 14usize.min(rect.w / 3).min(rect.h / 3);
    c.fill_rounded_rect(rect.x, rect.y, rect.w, rect.h, rad, pal.accent_blue, 46);
    c.stroke_rounded_rect(rect.x, rect.y, rect.w, rect.h, rad, pal.accent_cyan, 210);
    c.stroke_rounded_rect(
        rect.x + 1,
        rect.y + 1,
        rect.w.saturating_sub(2),
        rect.h.saturating_sub(2),
        rad.saturating_sub(1),
        0xFFFFFF,
        72,
    );
    let label = zone.label();
    let lw = label.len() * 6;
    let tx = rect.x + rect.w.saturating_sub(lw) / 2;
    let ty = rect.y + rect.h.saturating_sub(10) / 2;
    draw_text_aa_shadow(
        c.fb,
        c.w,
        c.h,
        tx,
        ty,
        rect.w.saturating_sub(12),
        label,
        pal.fg_primary,
        true,
        120,
    );
}

/// Renders a centered Liquid Glass Quick Look modal driven by `wmos_core::unified_suite::QuickLookDescriptor`.
pub fn render_quick_look_modal(
    fb: &mut [u32],
    w: usize,
    h: usize,
    path: &str,
    size_bytes: u64,
    line_or_page_count: u32,
    preview_lines: &[&str],
) {
    if w < 120 || h < 96 || fb.len() < w.saturating_mul(h) {
        return;
    }
    let desc = QuickLookDescriptor::from_file(path, size_bytes, line_or_page_count);
    let (scaled_sz, unit) = desc.formatted_size_unit();
    let pal = active_glass_palette();

    let mw = (w * 64 / 100).clamp(180, 560).min(w.saturating_sub(24));
    let mh = (h * 60 / 100).clamp(120, 360).min(h.saturating_sub(40));
    let mx = (w - mw) / 2;
    let my = (h - mh) / 2;

    let mut c = Canvas::new(fb, w, h);
    c.fill_rounded_rect(mx, my, mw, mh, 14, pal.window_tint, 218);
    c.stroke_rounded_rect(mx, my, mw, mh, 14, pal.border_col, 88);
    draw_top_specular_rim_slice(c.fb, c.w, c.h, mx, my, mw, 14, 120);

    // Header bar with category accent pill
    let badge_w = (desc.badge.len() * 6 + 16).min(mw.saturating_sub(24));
    c.fill_rounded_rect(mx + 14, my + 12, badge_w, 18, 6, desc.accent_rgb, 210);
    draw_text_aa(
        c.fb,
        c.w,
        c.h,
        mx + 22,
        my + 17,
        badge_w.saturating_sub(8),
        desc.badge,
        0xFFFFFF,
        true,
    );
    let title_x = mx + 22 + badge_w;
    draw_text_aa(
        c.fb,
        c.w,
        c.h,
        title_x,
        my + 17,
        mw.saturating_sub(badge_w + 36),
        path,
        pal.fg_primary,
        true,
    );

    let meta = format!("{} {}  |  {} items/lines", scaled_sz, unit, desc.line_or_page_count);
    draw_text_aa(
        c.fb,
        c.w,
        c.h,
        mx + 14,
        my + 38,
        mw.saturating_sub(28),
        &meta,
        pal.fg_muted,
        false,
    );
    c.blend_rect(mx + 14, my + 52, mw.saturating_sub(28), 1, pal.divider_col, 44);

    let mut ly = my + 60;
    for line in preview_lines {
        if ly + 12 > my + mh.saturating_sub(12) {
            break;
        }
        draw_text_aa(
            c.fb,
            c.w,
            c.h,
            mx + 16,
            ly,
            mw.saturating_sub(32),
            line,
            pal.fg_secondary,
            false,
        );
        ly += 13;
    }
}

/// Renders an Apple Intelligence Writing Tools popover driven by `wmos_core::unified_suite::WritingToolMode`.
pub fn render_writing_tools_popover(
    fb: &mut [u32],
    w: usize,
    h: usize,
    mode: WritingToolMode,
    input: &str,
) {
    if w < 140 || h < 100 || fb.len() < w.saturating_mul(h) {
        return;
    }
    let tr = preview_writing_tool_transform(mode, input);
    let pal = active_glass_palette();

    let pw = (w * 56 / 100).clamp(200, 440).min(w.saturating_sub(24));
    let ph = (h * 46 / 100).clamp(116, 240).min(h.saturating_sub(36));
    let px = (w - pw) / 2;
    let py = (h - ph) / 2;

    let mut c = Canvas::new(fb, w, h);
    c.fill_rounded_rect(px, py, pw, ph, 14, pal.card_tint, 224);
    c.stroke_rounded_rect(px, py, pw, ph, 14, mode.accent_rgb(), 196);
    draw_top_specular_rim_slice(c.fb, c.w, c.h, px, py, pw, 14, 140);

    draw_text_aa_shadow(
        c.fb,
        c.w,
        c.h,
        px + 14,
        py + 12,
        pw.saturating_sub(28),
        "Writing Tools",
        pal.fg_primary,
        true,
        128,
    );
    let stats = format!(
        "Mode: {}  |  {} words / {} chars",
        mode.label_en(),
        tr.input_words,
        tr.input_chars
    );
    draw_text_aa(
        c.fb,
        c.w,
        c.h,
        px + 14,
        py + 28,
        pw.saturating_sub(28),
        &stats,
        mode.accent_rgb(),
        false,
    );

    // Compact row of mode selector pills
    let mut pill_x = px + 14;
    let pill_y = py + 44;
    for &m in WritingToolMode::ALL.iter().take(4) {
        let label = m.label_en();
        let pill_w = (label.len() * 6 + 10).min(88);
        if pill_x + pill_w + 10 > px + pw {
            break;
        }
        let bg = if m == mode { m.accent_rgb() } else { pal.pill_bg };
        let alpha = if m == mode { 220 } else { 42 };
        c.fill_rounded_rect(pill_x, pill_y, pill_w, 16, 6, bg, alpha);
        draw_text_aa(
            c.fb,
            c.w,
            c.h,
            pill_x + 5,
            pill_y + 4,
            pill_w.saturating_sub(8),
            label,
            pal.fg_primary,
            m == mode,
        );
        pill_x += pill_w + 6;
    }

    c.blend_rect(px + 14, py + 68, pw.saturating_sub(28), 1, pal.divider_col, 44);
    draw_text_aa(
        c.fb,
        c.w,
        c.h,
        px + 14,
        py + 78,
        pw.saturating_sub(28),
        &tr.output_preview,
        pal.fg_secondary,
        false,
    );
}
