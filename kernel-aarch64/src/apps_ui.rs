//! Unified ARM64 Multi-Form-Factor Desktop / iPadOS Tablet / iOS Phone Interactive UI Engine.
//!
//! Pure `#![no_std]`, zero-alloc, pure-integer renderer targeting arbitrary `B8G8R8X8` (`0x00RRGGBB`)
//! linear framebuffers (`fb: &mut [u32]`, `w`, `h`). Adapts dynamically to three form factors:
//! - `Desktop`: macOS Sequoia menu bar + multi-pane frosted-glass workspace (sidebar + active app) + Dock
//! - `Tablet`: iPadOS Split View (Terminal + System Monitor / Files) + multitasking bar + iPadOS Dock
//! - `Phone`: iOS Dynamic Island + SpringBoard telemetry/app cards + 4-icon frosted Dock + Home Indicator

use core::cell::UnsafeCell;
use core::fmt::{self, Write};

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
    [0x66, 0x66, 0x66, 0x66, 0x66, 0x3C, 0x18, 0x00], // 'V'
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
    [0x00, 0x00, 0x66, 0x66, 0x66, 0x3C, 0x18, 0x00], // 'v'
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
const FALLBACK_GLYPH: [u8; 8] = [0x7E, 0x42, 0x42, 0x42, 0x42, 0x42, 0x7E, 0x00];

#[inline]
fn glyph_for(ch: char) -> &'static [u8; 8] {
    match ch {
        '\u{2014}' | '\u{2013}' => &EM_DASH_GLYPH,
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

/// Pure-integer smooth anti-aliased coverage (`0..=255`) for a rounded rectangle pixel.
#[inline]
fn rounded_rect_coverage(lx: usize, ly: usize, w: usize, h: usize, r: usize) -> u8 {
    if r == 0 || w == 0 || h == 0 {
        return 255;
    }
    let rad = r.min(w / 2).min(h / 2);
    if rad == 0 {
        return 255;
    }
    let dx = if lx < rad {
        rad - 1 - lx
    } else if lx >= w - rad {
        lx - (w - rad)
    } else {
        0
    };
    let dy = if ly < rad {
        rad - 1 - ly
    } else if ly >= h - rad {
        ly - (h - rad)
    } else {
        0
    };
    if dx == 0 || dy == 0 {
        return 255;
    }
    let d2 = dx * dx + dy * dy;
    let r_out = rad * rad;
    let r_in = (rad - 1) * (rad - 1);
    if d2 <= r_in {
        255
    } else if d2 < r_out {
        let span = (r_out - r_in).max(1);
        (((r_out - d2) * 255) / span).min(255) as u8
    } else {
        0
    }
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
                let eff_a = ((alpha as u32 * cov as u32) / 255) as u8;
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
                let inside = lx >= 1
                    && ly >= 1
                    && lx < w - 1
                    && ly < h - 1
                    && rounded_rect_coverage(lx - 1, ly - 1, w - 2, h - 2, inner_r) == 255;
                if !inside {
                    let eff_a = ((alpha as u32 * out_cov as u32) / 255) as u8;
                    let idx = row + px;
                    self.fb[idx] = blend_pixel(self.fb[idx], color, eff_a);
                }
            }
        }
    }

    fn fill_circle(&mut self, cx: usize, cy: usize, r: usize, color: u32, alpha: u8) {
        if r == 0 || alpha == 0 || self.w == 0 || self.h == 0 {
            return;
        }
        let x0 = cx.saturating_sub(r);
        let y0 = cy.saturating_sub(r);
        let x1 = cx.saturating_add(r + 1).min(self.w);
        let y1 = cy.saturating_add(r + 1).min(self.h);
        let r2 = (r * r) as isize;
        let r_in2 = if r > 1 { ((r - 1) * (r - 1)) as isize } else { 0 };
        let span = (r2 - r_in2).max(1);
        for py in y0..y1 {
            let dy = py as isize - cy as isize;
            let row = py * self.stride;
            for px in x0..x1 {
                let dx = px as isize - cx as isize;
                let d2 = dx * dx + dy * dy;
                if d2 <= r_in2 {
                    let idx = row + px;
                    self.fb[idx] = blend_pixel(self.fb[idx], color, alpha);
                } else if d2 < r2 {
                    let cov = (((r2 - d2) * 255) / span).clamp(0, 255) as u32;
                    let eff_a = ((alpha as u32 * cov) / 255) as u8;
                    let idx = row + px;
                    self.fb[idx] = blend_pixel(self.fb[idx], color, eff_a);
                }
            }
        }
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
        self.fill_rounded_rect(x, y, w, h, r, 0x0B1224, 215);
        let fill_w = ((w * pct.min(100)) / 100).max(h).min(w);
        let den = fill_w.saturating_sub(1).max(1);
        for dx in 0..fill_w {
            let col = lerp_color(c0, c1, dx, den);
            for dy in 0..h {
                let cov = rounded_rect_coverage(dx, dy, fill_w, h, r);
                if cov > 0 {
                    self.blend_px(x + dx, y + dy, col, cov);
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

/// Draws one of the 4 unified geometric app icons (`Overview`, `Terminal`, `Files`, `SystemMonitor`).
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
    let rad = (size / 4).max(3);
    match app {
        ArmActiveApp::Overview => {
            c.fill_rounded_rect_vgrad(x, y, size, size, rad, 0x38BDF8, 0x1D4ED8);
            let cx = x + size / 2;
            let cy = y + size / 2;
            let ring_r = (size * 30 / 100).max(4);
            c.fill_circle(cx, cy, ring_r, 0xE0F2FE, 235);
            c.fill_circle(cx, cy, (ring_r / 2).max(2), 0x1D4ED8, 255);
            c.fill_circle(cx, cy, (ring_r / 4).max(1), 0xFFFFFF, 255);
        }
        ArmActiveApp::Terminal => {
            c.fill_rounded_rect_vgrad(x, y, size, size, rad, 0x26324A, 0x0B1120);
            c.stroke_rounded_rect(x, y, size, size, rad, 0x94A3B8, 115);
            let ty = y + size.saturating_sub(8) / 2;
            let tx = x + size.saturating_sub(16) / 2;
            c.draw_text_clipped(tx, ty, size.saturating_sub(4), ">_", 0x4ADE80, 1);
        }
        ArmActiveApp::Files => {
            c.fill_rounded_rect_vgrad(x, y, size, size, rad, 0x60A5FA, 0x2563EB);
            let fx = x + size / 5;
            let fy = y + (size * 28) / 100;
            let fw = (size * 60) / 100;
            let fh = (size * 44) / 100;
            c.fill_rounded_rect(fx, fy.saturating_sub(3), fw / 2, 4, 1, 0xBFDBFE, 240);
            c.fill_rounded_rect(fx, fy, fw, fh, 3, 0xEFF6FF, 245);
        }
        ArmActiveApp::SystemMonitor => {
            c.fill_rounded_rect_vgrad(x, y, size, size, rad, 0x34D399, 0x047857);
            let bw = (size / 7).max(2);
            let gap = (bw / 2).max(1);
            let base_y = y + (size * 76) / 100;
            let start_x = x + (size * 20) / 100;
            let heights = [size * 24 / 100, size * 46 / 100, size * 34 / 100, size * 54 / 100];
            for (i, &bh) in heights.iter().enumerate() {
                let bx = start_x + i * (bw + gap);
                if bx + bw < x + size {
                    c.fill_rounded_rect(bx, base_y.saturating_sub(bh), bw, bh.max(2), 1, 0xECFDF5, 245);
                }
            }
        }
    }

    if active {
        c.stroke_rounded_rect(x, y, size, size, rad, 0xFFFFFF, 84);
    } else {
        c.stroke_rounded_rect(x, y, size, size, rad, 0xFFFFFF, 34);
    }
}

fn draw_battery_icon(c: &mut Canvas<'_>, x: usize, y: usize) {
    c.stroke_rounded_rect(x, y, 16, 8, 2, 0xE2E8F0, 210);
    c.fill_rect(x + 2, y + 2, 11, 4, 0x4ADE80);
    c.fill_rect(x + 16, y + 2, 2, 4, 0xCBD5E1);
}

fn draw_signal_bars(c: &mut Canvas<'_>, x: usize, y: usize, connected: bool) {
    let col = if connected { 0x4ADE80 } else { 0x94A3B8 };
    for i in 0..4usize {
        let bh = 2 + i * 2;
        c.fill_rect(x + i * 3, y + 8usize.saturating_sub(bh), 2, bh, col);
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
    c.draw_text_clipped(x + pad, y + pad, inner_w, title.as_str(), 0xFFFFFF, 1);

    // 2-column telemetry cards
    let gap = 6usize;
    let card_h = if h >= 190 { 26 } else { 20 };
    let cols = if inner_w >= 200 { 2 } else { 1 };
    let card_w = if cols == 2 {
        (inner_w.saturating_sub(gap)) / 2
    } else {
        inner_w
    };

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

    let cards: [(&str, &str, u32); 6] = [
        ("CPU", el_s.as_str(), 0x38BDF8),
        ("MIDR", midr_s.as_str(), 0xC084FC),
        ("HEAP", heap_s.as_str(), 0xFBBF24),
        ("BLK", blk_s.as_str(), 0x34D399),
        ("NET", mac_s.as_str(), 0x60A5FA),
        ("IRQ", irq_s.as_str(), 0xFB7185),
    ];

    let mut cy = y + pad + 14;
    for (idx, &(lbl, val, col)) in cards.iter().enumerate() {
        let row = idx / cols;
        let col_idx = idx % cols;
        let rx = x + pad + col_idx * (card_w + gap);
        let ry = cy + row * (card_h + 5);
        if ry + card_h + 4 > y + h {
            break;
        }
        c.fill_rounded_rect(rx, ry, card_w, card_h, 6, 0x1A2648, 185);
        c.stroke_rounded_rect(rx, ry, card_w, card_h, 6, 0x94A3B8, 52);
        let ty = ry + card_h.saturating_sub(8) / 2;
        c.draw_text_clipped(rx + 6, ty, 36, lbl, 0x94A3B8, 1);
        let val_w = val.len() * 8;
        let vx = if card_w > val_w + 46 {
            rx + card_w - 6 - val_w
        } else {
            rx + 42
        };
        c.draw_text_clipped(vx, ty, (rx + card_w).saturating_sub(vx + 4), val, col, 1);
    }

    let rows_used = (cards.len() + cols - 1) / cols;
    cy = cy + rows_used * (card_h + 5) + 6;

    // Heap & VFS progress meters if room allows
    if cy + 34 <= y + h {
        let hp = heap_percent(view);
        let mut hlbl = FixedBuf::<32>::new();
        let _ = write!(hlbl, "Heap {}%  VFS {} files", hp, view.vfs_files);
        c.draw_text_clipped(x + pad, cy, inner_w, hlbl.as_str(), 0xCBD5E1, 1);
        c.draw_meter_bar(x + pad, cy + 12, inner_w, 8, hp.max(4), 0x38BDF8, 0x818CF8);
    }
    if cy + 56 <= y + h {
        let net_pct = if view.virtio_net_mac.is_some() { 100 } else { 15 };
        let blk_pct = if view.virtio_blk_sectors > 0 { 100 } else { 15 };
        let io_pct = (net_pct + blk_pct) / 2;
        c.draw_text_clipped(x + pad, cy + 26, inner_w, "VirtIO-MMIO Pipeline", 0xCBD5E1, 1);
        c.draw_meter_bar(x + pad, cy + 38, inner_w, 8, io_pct, 0x10B981, 0x34D399);
    }
}

fn draw_terminal_pane(c: &mut Canvas<'_>, x: usize, y: usize, w: usize, h: usize, view: &ArmShellView<'_>) {
    if w < 48 || h < 36 {
        return;
    }
    c.fill_rounded_rect(x, y, w, h, 8, 0x070D1A, 224);
    c.stroke_rounded_rect(x, y, w, h, 8, 0x38BDF8, 68);

    // Terminal sub-header
    let hdr_h = 18usize.min(h / 4).max(14);
    c.blend_rect(x + 1, y + 1, w.saturating_sub(2), hdr_h, 0x16223C, 190);
    c.draw_text_clipped(x + 8, y + (hdr_h.saturating_sub(8)) / 2, w.saturating_sub(16), "wsh-arm64", 0x7DD3FC, 1);

    let body_y = y + hdr_h + 6;
    let body_h = h.saturating_sub(hdr_h + 12);
    let line_h = 11usize;
    let max_lines = body_h / line_h;
    if max_lines == 0 {
        return;
    }

    let prompt_slots = 1usize;
    let content_slots = max_lines.saturating_sub(prompt_slots);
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
        c.draw_text_clipped(x + 8, ly, w.saturating_sub(16), line, col, 1);
        ly += line_h;
    }

    // Active prompt line + cursor block
    let prompt = "wmos-arm64> ";
    c.draw_text_clipped(x + 8, ly, w.saturating_sub(22), prompt, 0x38BDF8, 1);
    let cursor_x = x + 8 + prompt.len() * 8;
    if cursor_x + 7 < x + w {
        c.fill_rect(cursor_x, ly, 6, 8, 0x4ADE80);
    }
}

fn draw_files_pane(c: &mut Canvas<'_>, x: usize, y: usize, w: usize, h: usize, view: &ArmShellView<'_>) {
    if w < 56 || h < 44 {
        return;
    }
    let pad = 8usize;
    let inner_w = w.saturating_sub(pad * 2);

    let mut vfs_entries = [crate::vfs::VfsEntrySummary::empty(); 8];
    let vfs_count = crate::vfs::list_entries_copy(&mut vfs_entries);
    let live_files = crate::vfs::file_count();
    let display_count = if live_files > 0 { live_files } else { view.vfs_files };

    let mut hdr = FixedBuf::<40>::new();
    let _ = write!(hdr, "Storage & VFS ({} files)", display_count);
    c.draw_text_clipped(x + pad, y + pad, inner_w, hdr.as_str(), 0xFFFFFF, 1);

    let mut blk_line = FixedBuf::<36>::new();
    let _ = write!(
        blk_line,
        "/dev/vda  {} sec ({} KiB)",
        view.virtio_blk_sectors,
        view.virtio_blk_sectors / 2
    );

    let row_h = if h >= 160 { 22 } else { 17 };
    let max_y = (y + h).saturating_sub(4);
    let mut ry = y + pad + 16;

    // Row 0: Live VirtIO-Blk volume summary
    if ry + row_h <= max_y {
        let col = 0x34D399;
        c.fill_rounded_rect(x + pad, ry, inner_w, row_h, 5, 0x16223E, 180);
        c.stroke_rounded_rect(x + pad, ry, inner_w, row_h, 5, col, 64);
        let ty = ry + row_h.saturating_sub(8) / 2;
        c.fill_rounded_rect(x + pad + 4, ry + 3, 28, row_h.saturating_sub(6), 3, col, 55);
        c.draw_text_clipped(x + pad + 6, ty, 26, "VOL", col, 1);
        c.draw_text_clipped(x + pad + 38, ty, inner_w.saturating_sub(44), blk_line.as_str(), 0xE2E8F0, 1);
        ry += row_h + 4;
    }

    // Live VFS rows populated directly from `crate::vfs` (path + real byte size)
    for entry in &vfs_entries[..vfs_count] {
        if ry + row_h > max_y {
            break;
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

        c.fill_rounded_rect(x + pad, ry, inner_w, row_h, 5, 0x16223E, 180);
        c.stroke_rounded_rect(x + pad, ry, inner_w, row_h, 5, col, 64);
        let ty = ry + row_h.saturating_sub(8) / 2;
        c.fill_rounded_rect(x + pad + 4, ry + 3, 28, row_h.saturating_sub(6), 3, col, 55);
        c.draw_text_clipped(x + pad + 6, ty, 26, tag, col, 1);

        if inner_w > 54 + sz_w {
            let sz_x = x + pad + inner_w - 6 - sz_w;
            let path_w = sz_x.saturating_sub(x + pad + 42);
            c.draw_text_clipped(x + pad + 38, ty, path_w, path, 0xE2E8F0, 1);
            c.draw_text_clipped(sz_x, ty, sz_w + 4, sz_str, 0x94A3B8, 1);
        } else {
            c.draw_text_clipped(x + pad + 38, ty, inner_w.saturating_sub(44), path, 0xE2E8F0, 1);
        }
        ry += row_h + 4;
    }
}

fn draw_sysmon_pane(c: &mut Canvas<'_>, x: usize, y: usize, w: usize, h: usize, view: &ArmShellView<'_>) {
    if w < 56 || h < 44 {
        return;
    }
    let pad = 8usize;
    let inner_w = w.saturating_sub(pad * 2);

    let mut hdr = FixedBuf::<40>::new();
    let _ = write!(
        hdr,
        "SysMon EL{} {} {}MHz",
        view.el,
        crate::ui::cpu_short_name(view.midr),
        view.timer_mhz
    );
    c.draw_text_clipped(x + pad, y + pad, inner_w, hdr.as_str(), 0xFFFFFF, 1);

    let mut cy = y + pad + 15;
    let hp = heap_percent(view);
    let mut mem_lbl = FixedBuf::<36>::new();
    let _ = write!(mem_lbl, "Heap {}/{} KiB ({}%)", view.heap_used_kib, view.heap_total_kib, hp);
    if cy + 22 <= y + h {
        c.draw_text_clipped(x + pad, cy, inner_w, mem_lbl.as_str(), 0xCBD5E1, 1);
        c.draw_meter_bar(x + pad, cy + 11, inner_w, 8, hp.max(5), 0xA855F7, 0xF472B6);
        cy += 26;
    }

    let mut net_lbl = FixedBuf::<36>::new();
    let _ = write!(net_lbl, "NIC ");
    let mut mac_s = FixedBuf::<24>::new();
    format_mac(view.virtio_net_mac, &mut mac_s);
    let _ = write!(net_lbl, "{} | IRQ {}", mac_s.as_str(), view.irq_ticks);
    if cy + 14 <= y + h {
        c.draw_text_clipped(x + pad, cy, inner_w, net_lbl.as_str(), 0x7DD3FC, 1);
        cy += 16;
    }

    // Live deterministic IRQ / scheduler sparkline bars
    let chart_h = (y + h).saturating_sub(cy.saturating_add(pad));
    if chart_h >= 24 && inner_w >= 48 {
        c.fill_rounded_rect(x + pad, cy, inner_w, chart_h, 6, 0x0B1328, 200);
        c.stroke_rounded_rect(x + pad, cy, inner_w, chart_h, 6, 0x38BDF8, 54);
        let bars = (inner_w / 10).clamp(6, 20);
        let bw = (inner_w.saturating_sub(12) / bars).saturating_sub(2).max(2);
        let max_bh = chart_h.saturating_sub(10).max(4);
        let seed = view.irq_ticks.wrapping_add(view.uptime_ms / 17).wrapping_add(13);
        for i in 0..bars {
            let phase = (seed.wrapping_mul(31).wrapping_add((i as u64).wrapping_mul(17))) % 73;
            let pct = (20 + phase as usize).min(95);
            let bh = ((max_bh * pct) / 100).max(3);
            let bx = x + pad + 6 + i * (bw + 2);
            let by = cy + chart_h - 5 - bh;
            let col = lerp_color(0x38BDF8, 0x34D399, i, bars.saturating_sub(1).max(1));
            c.fill_rounded_rect(bx, by, bw, bh, 2, col, 235);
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
        ArmActiveApp::Terminal => draw_terminal_pane(c, x, y, w, h, view),
        ArmActiveApp::Files => draw_files_pane(c, x, y, w, h, view),
        ArmActiveApp::SystemMonitor => draw_sysmon_pane(c, x, y, w, h, view),
    }
}

fn render_desktop_layout(c: &mut Canvas<'_>, view: &ArmShellView<'_>) {
    let w = c.w;
    let h = c.h;

    // 1. Sequoia Top Menu Bar
    let bar_h = (h / 18).clamp(18, 26);
    c.blend_rect(0, 0, w, bar_h, 0x091024, 156);
    c.blend_rect(0, bar_h.saturating_sub(1), w, 1, 0xFFFFFF, 32);

    let cy = bar_h / 2;
    c.fill_circle(11, cy, 4, 0x38BDF8, 255);
    c.fill_circle(11, cy, 2, 0xE0F2FE, 255);

    let mut left_txt = FixedBuf::<40>::new();
    let _ = write!(left_txt, "WMOS {}  {}", view.version, app_name(view.active_app));
    c.draw_text_clipped(20, bar_h.saturating_sub(8) / 2, w / 2, left_txt.as_str(), 0xF8FAFC, 1);

    let mut up_s = FixedBuf::<16>::new();
    format_uptime(view.uptime_ms, &mut up_s);
    let mut right_txt = FixedBuf::<32>::new();
    let _ = write!(right_txt, "EL{} {}MHz {}", view.el, view.timer_mhz, up_s.as_str());
    let rw = right_txt.as_str().len() * 8;
    if w > rw + 36 {
        let rx = w - rw - 28;
        c.draw_text_clipped(rx, bar_h.saturating_sub(8) / 2, rw + 4, right_txt.as_str(), 0xE2E8F0, 1);
        draw_battery_icon(c, w - 22, bar_h.saturating_sub(8) / 2);
    }

    // 2. Floating Dock Geometry (reserve space at bottom)
    let dock_h = (h / 9).clamp(28, 48);
    let dock_margin = (h / 40).clamp(4, 10);
    let dock_y = h.saturating_sub(dock_h + dock_margin);

    // 3. Multi-Pane Frosted Glass Workspace Window
    let pad_x = (w / 24).clamp(6, 26);
    let win_x = pad_x;
    let win_y = bar_h + (h / 36).clamp(4, 14);
    let win_w = w.saturating_sub(pad_x * 2);
    let win_h = dock_y.saturating_sub(win_y + 8);

    if win_w >= 80 && win_h >= 60 {
        let wr = 12usize.min(win_w / 10).min(win_h / 10).max(4);
        c.fill_rounded_rect(win_x + 2, win_y + 6, win_w, win_h, wr, 0x03060E, 96);
        c.fill_rounded_rect(win_x, win_y, win_w, win_h, wr, 0x101830, 212);
        c.stroke_rounded_rect(win_x, win_y, win_w, win_h, wr, 0xFFFFFF, 36);

        // Title bar + traffic lights
        let tb_h = (win_h / 11).clamp(16, 26);
        c.blend_rect(win_x + 1, win_y + 1, win_w.saturating_sub(2), tb_h, 0x1D2B4E, 165);
        c.blend_rect(win_x + 1, win_y + tb_h, win_w.saturating_sub(2), 1, 0xFFFFFF, 34);
        let tcy = win_y + tb_h / 2;
        c.fill_circle(win_x + 12, tcy, 3, 0xFF5F56, 255);
        c.fill_circle(win_x + 23, tcy, 3, 0xFFBD2E, 255);
        c.fill_circle(win_x + 34, tcy, 3, 0x27C93F, 255);

        let mut wtitle = FixedBuf::<48>::new();
        let _ = write!(wtitle, "Sequoia Desktop \u{2014} {}", app_name(view.active_app));
        c.draw_text_clipped(
            win_x + 48,
            win_y + tb_h.saturating_sub(8) / 2,
            win_w.saturating_sub(56),
            wtitle.as_str(),
            0xF1F5F9,
            1,
        );

        let body_y = win_y + tb_h + 2;
        let body_h = win_h.saturating_sub(tb_h + 4);

        // Sidebar when width allows multi-pane layout
        if win_w >= 260 {
            let sb_w = (win_w * 26 / 100).clamp(84, 148);
            c.blend_rect(win_x + 1, body_y, sb_w, body_h, 0x0B1328, 128);
            c.blend_rect(win_x + 1 + sb_w, body_y, 1, body_h, 0xFFFFFF, 32);

            let nav_items = [
                (ArmActiveApp::Overview, "Overview"),
                (ArmActiveApp::Terminal, "Terminal"),
                (ArmActiveApp::Files, "Files"),
                (ArmActiveApp::SystemMonitor, "SysMon"),
            ];
            let mut ny = body_y + 8;
            for &(app, label) in &nav_items {
                if ny + 18 > body_y + body_h {
                    break;
                }
                let is_act = view.active_app == app;
                if is_act {
                    c.fill_rounded_rect(win_x + 6, ny, sb_w.saturating_sub(11), 18, 5, 0x2563EB, 190);
                    c.fill_rect(win_x + 6, ny + 3, 2, 12, 0x7DD3FC);
                }
                c.draw_text_clipped(
                    win_x + 14,
                    ny + 5,
                    sb_w.saturating_sub(20),
                    label,
                    if is_act { 0xFFFFFF } else { 0xCBD5E1 },
                    1,
                );
                ny += 22;
            }

            // Sidebar bottom hardware status badges
            if body_h >= 124 {
                let by = body_y + body_h - 32;
                let mut blk_tag = FixedBuf::<20>::new();
                let _ = write!(blk_tag, "BLK {}s", view.virtio_blk_sectors);
                c.draw_text_clipped(win_x + 10, by, sb_w.saturating_sub(14), blk_tag.as_str(), 0x34D399, 1);
                let net_tag = if view.virtio_net_mac.is_some() {
                    "NET UP"
                } else {
                    "NET OFF"
                };
                c.draw_text_clipped(win_x + 10, by + 13, sb_w.saturating_sub(14), net_tag, 0x60A5FA, 1);
            }

            let main_x = win_x + sb_w + 3;
            let main_w = win_w.saturating_sub(sb_w + 5);
            draw_active_app_content(c, main_x, body_y, main_w, body_h, view.active_app, view);
        } else {
            draw_active_app_content(c, win_x + 2, body_y, win_w.saturating_sub(4), body_h, view.active_app, view);
        }
    }

    // 4. Floating Bottom Sequoia Dock (4 primary apps)
    let apps = [
        ArmActiveApp::Overview,
        ArmActiveApp::Terminal,
        ArmActiveApp::Files,
        ArmActiveApp::SystemMonitor,
    ];
    let icon_sz = (dock_h.saturating_sub(10)).clamp(16, 36);
    let icon_gap = (icon_sz / 3).max(6);
    let dock_w = (apps.len() * icon_sz + (apps.len() - 1) * icon_gap + 24).min(w.saturating_sub(12));
    let dock_x = w.saturating_sub(dock_w) / 2;

    c.fill_rounded_rect(dock_x + 1, dock_y + 4, dock_w, dock_h, 14, 0x03060E, 68);
    c.fill_rounded_rect(dock_x, dock_y, dock_w, dock_h, 14, 0x17203C, 152);
    c.stroke_rounded_rect(dock_x, dock_y, dock_w, dock_h, 14, 0xFFFFFF, 38);

    let total_icons_w = apps.len() * icon_sz + (apps.len() - 1) * icon_gap;
    let ix0 = dock_x + dock_w.saturating_sub(total_icons_w) / 2;
    let iy = (dock_y + dock_h.saturating_sub(icon_sz) / 2).saturating_sub(1);
    for (i, &app) in apps.iter().enumerate() {
        let ix = ix0 + i * (icon_sz + icon_gap);
        let is_act = view.active_app == app;
        draw_app_icon(c, ix, iy, icon_sz, app, is_act);
        if is_act {
            c.fill_rect(ix + icon_sz / 2 - 2, dock_y + dock_h - 4, 4, 2, 0x4ADE80);
        }
    }
}

fn render_tablet_layout(c: &mut Canvas<'_>, view: &ArmShellView<'_>) {
    let w = c.w;
    let h = c.h;

    // 1. iPadOS Top Status Bar
    let bar_h = (h / 20).clamp(16, 22);
    c.blend_rect(0, 0, w, bar_h, 0x071024, 180);

    let mut up_s = FixedBuf::<16>::new();
    format_uptime(view.uptime_ms, &mut up_s);
    let mut left_s = FixedBuf::<32>::new();
    let _ = write!(left_s, "{}  iPadOS {}", up_s.as_str(), view.version);
    c.draw_text_clipped(10, bar_h.saturating_sub(8) / 2, w / 2, left_s.as_str(), 0xF8FAFC, 1);

    // Center iPadOS multitasking pill (three dots)
    let mcx = w / 2;
    let mcy = bar_h / 2;
    c.fill_rounded_rect(mcx.saturating_sub(15), bar_h.saturating_sub(10) / 2, 30, 10, 5, 0x1E293B, 210);
    c.fill_circle(mcx.saturating_sub(6), mcy, 1, 0xCBD5E1, 255);
    c.fill_circle(mcx, mcy, 1, 0xCBD5E1, 255);
    c.fill_circle(mcx + 6, mcy, 1, 0xCBD5E1, 255);

    if w > 120 {
        draw_signal_bars(c, w - 42, bar_h.saturating_sub(8) / 2, view.virtio_net_mac.is_some());
        draw_battery_icon(c, w - 24, bar_h.saturating_sub(8) / 2);
    }

    // 2. iPadOS Split View Workspace: Left Terminal + Center Handle + Right Monitor/Files
    let dock_h = (h / 10).clamp(26, 44);
    let home_h = 10usize;
    let pad = (w / 32).clamp(6, 14);
    let split_y = bar_h + 6;
    let split_h = h.saturating_sub(split_y + dock_h + home_h + 10);
    let split_gap = 10usize;

    if w >= 120 && split_h >= 48 {
        let usable_w = w.saturating_sub(pad * 2 + split_gap);
        let left_w = usable_w / 2;
        let right_w = usable_w.saturating_sub(left_w);
        let left_x = pad;
        let right_x = pad + left_w + split_gap;

        // Left Split Pane: Live Terminal
        c.fill_rounded_rect(left_x, split_y, left_w, split_h, 12, 0x0B1326, 218);
        c.stroke_rounded_rect(
            left_x,
            split_y,
            left_w,
            split_h,
            12,
            if view.active_app == ArmActiveApp::Terminal {
                0x38BDF8
            } else {
                0xFFFFFF
            },
            if view.active_app == ArmActiveApp::Terminal { 145 } else { 54 },
        );
        draw_terminal_pane(
            c,
            left_x + 4,
            split_y + 4,
            left_w.saturating_sub(8),
            split_h.saturating_sub(8),
            view,
        );

        // Center Split-View Drag Handle Pill
        let div_x = pad + left_w + (split_gap / 2).saturating_sub(2);
        let div_h = (split_h / 6).clamp(18, 42);
        let div_y = split_y + split_h.saturating_sub(div_h) / 2;
        c.fill_rounded_rect(div_x, div_y, 4, div_h, 2, 0xE2E8F0, 210);

        // Right Split Pane: Files / System Monitor / Overview
        let right_app = match view.active_app {
            ArmActiveApp::Files => ArmActiveApp::Files,
            ArmActiveApp::Overview => ArmActiveApp::Overview,
            ArmActiveApp::Terminal | ArmActiveApp::SystemMonitor => ArmActiveApp::SystemMonitor,
        };
        c.fill_rounded_rect(right_x, split_y, right_w, split_h, 12, 0x111C38, 212);
        c.stroke_rounded_rect(
            right_x,
            split_y,
            right_w,
            split_h,
            12,
            if view.active_app != ArmActiveApp::Terminal {
                0x38BDF8
            } else {
                0xFFFFFF
            },
            if view.active_app != ArmActiveApp::Terminal { 145 } else { 54 },
        );
        draw_active_app_content(
            c,
            right_x + 4,
            split_y + 4,
            right_w.saturating_sub(8),
            split_h.saturating_sub(8),
            right_app,
            view,
        );
    }

    // 3. Floating iPadOS Dock + Home Indicator
    let dock_y = h.saturating_sub(dock_h + home_h + 2);
    let apps = [
        ArmActiveApp::Overview,
        ArmActiveApp::Terminal,
        ArmActiveApp::Files,
        ArmActiveApp::SystemMonitor,
    ];
    let icon_sz = (dock_h.saturating_sub(8)).clamp(16, 34);
    let icon_gap = (icon_sz / 3).max(6);
    let dock_w = (apps.len() * icon_sz + (apps.len() - 1) * icon_gap + 28).min(w.saturating_sub(16));
    let dock_x = w.saturating_sub(dock_w) / 2;

    c.fill_rounded_rect(dock_x, dock_y, dock_w, dock_h, 14, 0x162242, 198);
    c.stroke_rounded_rect(dock_x, dock_y, dock_w, dock_h, 14, 0xFFFFFF, 78);

    let total_w = apps.len() * icon_sz + (apps.len() - 1) * icon_gap;
    let ix0 = dock_x + dock_w.saturating_sub(total_w) / 2;
    let iy = dock_y + dock_h.saturating_sub(icon_sz) / 2;
    for (i, &app) in apps.iter().enumerate() {
        draw_app_icon(c, ix0 + i * (icon_sz + icon_gap), iy, icon_sz, app, view.active_app == app);
    }

    let hi_w = (w / 4).clamp(48, 130);
    c.fill_rounded_rect(w.saturating_sub(hi_w) / 2, h.saturating_sub(6), hi_w, 3, 1, 0xF8FAFC, 220);
}

fn render_phone_layout(c: &mut Canvas<'_>, view: &ArmShellView<'_>) {
    let w = c.w;
    let h = c.h;

    // Determine phone screen rectangle:
    // - Portrait (w <= h): full-bleed edge-to-edge iOS viewport
    // - Landscape (w > h): centered sleek titanium iPhone bezel over twilight backdrop
    let (px, py, pw, ph, framed) = if w <= h {
        (0usize, 0usize, w, h, false)
    } else {
        let target_h = h.saturating_sub(14).max(h / 2).max(1);
        let max_w = w.saturating_sub(16).max(1);
        let min_w = 150usize.min(max_w);
        let target_w = ((target_h * 58) / 100).clamp(min_w, max_w);
        let ox = w.saturating_sub(target_w) / 2;
        let oy = h.saturating_sub(target_h) / 2;
        (ox, oy, target_w, target_h, true)
    };

    if framed {
        // Outer titanium bezel + drop shadow
        c.fill_rounded_rect(
            px.saturating_sub(2),
            py.saturating_add(4),
            pw.saturating_add(4),
            ph,
            24,
            0x02040A,
            96,
        );
        c.fill_rounded_rect(px, py, pw, ph, 22, 0x090F22, 232);
        c.stroke_rounded_rect(px, py, pw, ph, 22, 0xCBD5E1, 145);

        // Ambient side form-factor hint on wide landscape scanouts
        if px >= 96 {
            c.draw_text_clipped(12, (h / 2).saturating_sub(12), px.saturating_sub(20), "WMOS iOS", 0xE2E8F0, 1);
            c.draw_text_clipped(12, h / 2 + 2, px.saturating_sub(20), "ARM64 Mode", 0x94A3B8, 1);
        }
    }

    let pad = (pw / 16).clamp(6, 12);
    let inner_w = pw.saturating_sub(pad * 2);

    // 1. iOS Status Bar + Dynamic Island
    let status_y = py + 6;
    let island_w = (pw * 34 / 100).clamp(44, 96).min(pw.saturating_sub(16));
    let island_h = (ph / 24).clamp(12, 18);
    let island_x = px + pw.saturating_sub(island_w) / 2;

    c.fill_rounded_rect(island_x, status_y, island_w, island_h, island_h / 2, 0x020409, 252);
    c.stroke_rounded_rect(island_x, status_y, island_w, island_h, island_h / 2, 0x64748B, 96);
    // Live green indicator dot + front camera ring inside Dynamic Island
    let idot_y = status_y + island_h / 2;
    c.fill_circle(island_x + 9, idot_y, 2, 0x4ADE80, 255);
    c.fill_circle(island_x + island_w.saturating_sub(9), idot_y, 3, 0x1E293B, 255);
    c.fill_circle(island_x + island_w.saturating_sub(9), idot_y, 1, 0x38BDF8, 220);

    let mut up_s = FixedBuf::<16>::new();
    format_uptime(view.uptime_ms, &mut up_s);
    if island_x > px + pad + 24 {
        c.draw_text_clipped(
            px + pad,
            status_y + island_h.saturating_sub(8) / 2,
            island_x.saturating_sub(px + pad + 2),
            up_s.as_str(),
            0xF8FAFC,
            1,
        );
    }
    if px + pw > island_x + island_w + pad + 20 {
        draw_battery_icon(c, px + pw - pad - 18, status_y + island_h.saturating_sub(8) / 2);
    }

    // 2. Reserve bottom 4-icon Dock + Home Indicator
    let home_h = 10usize;
    let dock_h = (ph / 8).clamp(30, 50);
    let dock_y = py + ph.saturating_sub(dock_h + home_h + 4);
    let content_y = status_y + island_h + 8;
    let content_h = dock_y.saturating_sub(content_y + 8);

    // 3. SpringBoard Cards Stack
    if inner_w >= 80 && content_h >= 60 {
        // Card 1: Hero ARM64 Status Widget
        let c1_h = (content_h * 34 / 100).clamp(38, 76);
        c.fill_rounded_rect(px + pad, content_y, inner_w, c1_h, 12, 0x142040, 205);
        c.stroke_rounded_rect(px + pad, content_y, inner_w, c1_h, 12, 0xFFFFFF, 64);

        let mut h_line = FixedBuf::<32>::new();
        let _ = write!(h_line, "WMOS {} EL{}", view.version, view.el);
        c.draw_text_clipped(px + pad + 8, content_y + 8, inner_w.saturating_sub(16), h_line.as_str(), 0xFFFFFF, 1);

        let mut sub_line = FixedBuf::<32>::new();
        let _ = write!(sub_line, "{}MHz  IRQ {}", view.timer_mhz, view.irq_ticks);
        if c1_h >= 34 {
            c.draw_text_clipped(px + pad + 8, content_y + 21, inner_w.saturating_sub(16), sub_line.as_str(), 0x7DD3FC, 1);
        }
        if c1_h >= 48 {
            c.draw_meter_bar(
                px + pad + 8,
                content_y + c1_h.saturating_sub(14),
                inner_w.saturating_sub(16),
                6,
                heap_percent(view).max(8),
                0x38BDF8,
                0xA855F7,
            );
        }

        // Card 2: Compact Dual Storage/Net SpringBoard Tiles
        let c2_y = content_y + c1_h + 6;
        let rem_h = dock_y.saturating_sub(c2_y + 8);
        if rem_h >= 38 {
            let c2_h = (rem_h * 44 / 100).clamp(34, 62).min(rem_h);
            let tile_gap = 6usize;
            let tile_w = (inner_w.saturating_sub(tile_gap)) / 2;

            // Left tile: VirtIO-Blk & VFS
            c.fill_rounded_rect(px + pad, c2_y, tile_w, c2_h, 10, 0x12263A, 200);
            c.stroke_rounded_rect(px + pad, c2_y, tile_w, c2_h, 10, 0x34D399, 78);
            c.draw_text_clipped(px + pad + 6, c2_y + 7, tile_w.saturating_sub(12), "BLK", 0x34D399, 1);
            let mut blk_v = FixedBuf::<16>::new();
            let _ = write!(blk_v, "{}s", view.virtio_blk_sectors);
            c.draw_text_clipped(px + pad + 6, c2_y + 19, tile_w.saturating_sub(12), blk_v.as_str(), 0xF8FAFC, 1);

            // Right tile: VirtIO-Net
            let tx2 = px + pad + tile_w + tile_gap;
            c.fill_rounded_rect(tx2, c2_y, tile_w, c2_h, 10, 0x1E1B42, 200);
            c.stroke_rounded_rect(tx2, c2_y, tile_w, c2_h, 10, 0x60A5FA, 78);
            c.draw_text_clipped(tx2 + 6, c2_y + 7, tile_w.saturating_sub(12), "NET", 0x60A5FA, 1);
            let net_v = if view.virtio_net_mac.is_some() { "LINK" } else { "OFF" };
            c.draw_text_clipped(tx2 + 6, c2_y + 19, tile_w.saturating_sub(12), net_v, 0xF8FAFC, 1);

            // Card 3: Active App Card (Terminal / Files / SysMon / Overview)
            let c3_y = c2_y + c2_h + 6;
            let c3_h = dock_y.saturating_sub(c3_y + 8);
            if c3_h >= 34 {
                c.fill_rounded_rect(px + pad, c3_y, inner_w, c3_h, 10, 0x0B1328, 212);
                c.stroke_rounded_rect(px + pad, c3_y, inner_w, c3_h, 10, 0x94A3B8, 60);
                let mut a_hdr = FixedBuf::<28>::new();
                let _ = write!(a_hdr, "App: {}", app_name(view.active_app));
                c.draw_text_clipped(px + pad + 8, c3_y + 6, inner_w.saturating_sub(16), a_hdr.as_str(), 0xE2E8F0, 1);
                let detail = match view.active_app {
                    ArmActiveApp::Terminal => view.terminal_lines.last().copied().unwrap_or("wsh ready"),
                    ArmActiveApp::Files => "/dev/vda + ramfs",
                    ArmActiveApp::SystemMonitor => "ARM64 live telemetry",
                    ArmActiveApp::Overview => "SpringBoard active",
                };
                if c3_h >= 28 {
                    c.draw_text_clipped(px + pad + 8, c3_y + 19, inner_w.saturating_sub(16), detail, 0x4ADE80, 1);
                }
            }
        }
    }

    // 4. iOS 4-Icon Frosted Dock
    let apps = [
        ArmActiveApp::Overview,
        ArmActiveApp::Terminal,
        ArmActiveApp::Files,
        ArmActiveApp::SystemMonitor,
    ];
    let dock_x = px + pad;
    let dock_w = inner_w;
    c.fill_rounded_rect(dock_x, dock_y, dock_w, dock_h, 14, 0x1A2546, 200);
    c.stroke_rounded_rect(dock_x, dock_y, dock_w, dock_h, 14, 0xFFFFFF, 74);

    let max_icon = dock_w.saturating_sub(24) / 4;
    let icon_sz = dock_h.saturating_sub(10).min(max_icon).clamp(14, 34);
    let icon_gap = if dock_w > apps.len() * icon_sz + 12 {
        (dock_w - apps.len() * icon_sz - 12) / (apps.len() - 1)
    } else {
        3
    }
    .min(14);
    let total_w = apps.len() * icon_sz + (apps.len() - 1) * icon_gap;
    let ix0 = dock_x + dock_w.saturating_sub(total_w) / 2;
    let iy = dock_y + dock_h.saturating_sub(icon_sz) / 2;
    for (i, &app) in apps.iter().enumerate() {
        draw_app_icon(c, ix0 + i * (icon_sz + icon_gap), iy, icon_sz, app, view.active_app == app);
    }

    // 5. iOS Home Indicator Pill
    let hi_w = (pw * 38 / 100).clamp(36, 110);
    c.fill_rounded_rect(
        px + pw.saturating_sub(hi_w) / 2,
        py + ph.saturating_sub(7),
        hi_w,
        3,
        1,
        0xF8FAFC,
        228,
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

/// Renders Desktop, Tablet, and Phone (both portrait and landscape) across all active apps into a
/// static `.bss` test buffer, asserting non-blank luminance variance, distinct form-factor outputs,
/// and panic-free bounds handling on degenerate/truncated framebuffers.
pub fn apps_ui_selftest() -> bool {
    let lines: [&str; 4] = [
        "[wmos-arm64] boot ok (v66.0.0)",
        "[wmos-arm64] virtio-blk ok sectors=2048",
        "[wmos-arm64] virtio-net ok mac=52:54:00:12:34:56",
        "ready for unified multi-form UI",
    ];
    let mut view = ArmShellView {
        version: "v66.0.0",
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

    let fb = unsafe { &mut *SELFTEST_FB.as_ptr() };

    // 1. Desktop (320x240) across all 4 active apps
    let mut desktop_hash = 0u64;
    for &app in &[
        ArmActiveApp::Overview,
        ArmActiveApp::Terminal,
        ArmActiveApp::Files,
        ArmActiveApp::SystemMonitor,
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
        } else if h == desktop_hash {
            return false;
        }
    }

    // 2. Tablet Split View (320x240)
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

    // 3. Phone Portrait (180x320 = 57,600 <= 76,800 pixels)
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

    // 4. Phone Landscape Framed Mode (320x240)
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

    // 5. Degenerate, tiny, & truncated slice boundary safety checks (must never panic)
    render_unified_ui(&mut [], 0, 0, &view);
    render_unified_ui(&mut [], 640, 480, &view);
    render_unified_ui(&mut fb[..256], 16, 16, &view);
    render_unified_ui(&mut fb[..64 * 48], 64, 48, &view);
    render_unified_ui(&mut fb[..100], 640, 480, &view);

    true
}
