//! Native ARM64 Graphical Desktop Renderer (`640x480` `B8G8R8X8`, `#![no_std]`, zero-float, zero-alloc).
//!
//! Renders an Apple Sequoia / iPadOS-inspired desktop directly into the static `.bss` framebuffer:
//! - Multi-stop twilight gradient wallpaper (deep indigo -> royal violet -> warm coral horizon) with glowing orbs
//! - Top translucent status bar (`h=26`) with Dynamic Island live status pill
//! - Frosted-glass hero telemetry window (`520x310`) with traffic lights, live ARM64 telemetry cards,
//!   system capability badges, and CPU/memory bar widgets
//! - Bottom floating frosted-glass Dock (`340x52`) with 6 colorful geometric app icons

use core::cell::UnsafeCell;
use core::fmt::{self, Write};
use core::sync::atomic::{AtomicBool, Ordering};

pub const FB_W: usize = 640;
pub const FB_H: usize = 480;

#[derive(Clone, Copy)]
pub struct DesktopTelemetry {
    pub el: u64,
    pub midr: u64,
    pub timer_mhz: u64,
    pub virtio_active: usize,
    pub gpu_res: (u32, u32),
    pub gpu_ver: u32,
    pub sha256_ok: bool,
    pub uptime_ms: u64,
    pub heap_used_kib: usize,
    pub heap_total_kib: usize,
    pub vfs_files: usize,
    pub mmu_enabled: bool,
}

#[repr(transparent)]
struct WallCacheCell<T>(UnsafeCell<T>);

unsafe impl<T> Sync for WallCacheCell<T> {}

impl<T> WallCacheCell<T> {
    const fn new(v: T) -> Self {
        Self(UnsafeCell::new(v))
    }

    #[inline]
    fn as_ptr(&self) -> *mut T {
        self.0.get()
    }
}

/// Static `.bss` decoded 640x480 studio wallpaper cache (decoded once, shared across UI engines).
static CACHED_WALL_FB: WallCacheCell<[u32; FB_W * FB_H]> =
    WallCacheCell::new([0u32; FB_W * FB_H]);
static CACHED_WALL_READY: AtomicBool = AtomicBool::new(false);

/// Decodes the ARM64 CPU short name directly from `MIDR_EL1[15:4]` (`PartNum`).
pub(crate) fn cpu_short_name(midr: u64) -> &'static str {
    match (midr >> 4) & 0xFFF {
        0xD08 => "A72",
        0xD03 => "A53",
        0xD05 => "A55",
        0xD0B => "A76",
        0xD40 => "N1",
        _ => "ARMv8",
    }
}

fn cpu_full_name(midr: u64) -> &'static str {
    match (midr >> 4) & 0xFFF {
        0xD08 => "Cortex-A72",
        0xD03 => "Cortex-A53",
        0xD05 => "Cortex-A55",
        0xD0B => "Cortex-A76",
        0xD40 => "Neoverse-N1",
        _ => "ARMv8-A",
    }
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

/// 8x8 bitmap font covering all 95 printable ASCII characters (`0x20..=0x7E`).
/// Each glyph is 8 rows top-to-bottom, with bit 7 (`0x80`) as the leftmost pixel.
const FONT_8X8: [[u8; 8]; 95] = [
    // 0x20 ' '
    [0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00],
    // 0x21 '!'
    [0x18, 0x18, 0x18, 0x18, 0x18, 0x00, 0x18, 0x00],
    // 0x22 '"'
    [0x6C, 0x6C, 0x48, 0x00, 0x00, 0x00, 0x00, 0x00],
    // 0x23 '#'
    [0x36, 0x36, 0x7F, 0x36, 0x7F, 0x36, 0x36, 0x00],
    // 0x24 '$'
    [0x18, 0x3E, 0x60, 0x3C, 0x06, 0x7C, 0x18, 0x00],
    // 0x25 '%'
    [0x62, 0x64, 0x08, 0x10, 0x26, 0x46, 0x00, 0x00],
    // 0x26 '&'
    [0x38, 0x44, 0x38, 0x54, 0x4A, 0x44, 0x3A, 0x00],
    // 0x27 '\''
    [0x18, 0x18, 0x10, 0x00, 0x00, 0x00, 0x00, 0x00],
    // 0x28 '('
    [0x0C, 0x18, 0x30, 0x30, 0x30, 0x18, 0x0C, 0x00],
    // 0x29 ')'
    [0x30, 0x18, 0x0C, 0x0C, 0x0C, 0x18, 0x30, 0x00],
    // 0x2A '*'
    [0x00, 0x66, 0x3C, 0xFF, 0x3C, 0x66, 0x00, 0x00],
    // 0x2B '+'
    [0x00, 0x18, 0x18, 0x7E, 0x18, 0x18, 0x00, 0x00],
    // 0x2C ','
    [0x00, 0x00, 0x00, 0x00, 0x00, 0x18, 0x18, 0x30],
    // 0x2D '-'
    [0x00, 0x00, 0x00, 0x7E, 0x00, 0x00, 0x00, 0x00],
    // 0x2E '.'
    [0x00, 0x00, 0x00, 0x00, 0x00, 0x18, 0x18, 0x00],
    // 0x2F '/'
    [0x06, 0x0C, 0x18, 0x30, 0x60, 0xC0, 0x80, 0x00],
    // 0x30 '0'
    [0x3C, 0x66, 0x6E, 0x76, 0x66, 0x66, 0x3C, 0x00],
    // 0x31 '1'
    [0x18, 0x38, 0x18, 0x18, 0x18, 0x18, 0x7E, 0x00],
    // 0x32 '2'
    [0x3C, 0x66, 0x06, 0x1C, 0x30, 0x60, 0x7E, 0x00],
    // 0x33 '3'
    [0x3C, 0x66, 0x06, 0x1C, 0x06, 0x66, 0x3C, 0x00],
    // 0x34 '4'
    [0x0C, 0x1C, 0x3C, 0x6C, 0x7E, 0x0C, 0x0C, 0x00],
    // 0x35 '5'
    [0x7E, 0x60, 0x7C, 0x06, 0x06, 0x66, 0x3C, 0x00],
    // 0x36 '6'
    [0x3C, 0x60, 0x7C, 0x66, 0x66, 0x66, 0x3C, 0x00],
    // 0x37 '7'
    [0x7E, 0x06, 0x0C, 0x18, 0x30, 0x30, 0x30, 0x00],
    // 0x38 '8'
    [0x3C, 0x66, 0x66, 0x3C, 0x66, 0x66, 0x3C, 0x00],
    // 0x39 '9'
    [0x3C, 0x66, 0x66, 0x3E, 0x06, 0x0C, 0x38, 0x00],
    // 0x3A ':'
    [0x00, 0x18, 0x18, 0x00, 0x18, 0x18, 0x00, 0x00],
    // 0x3B ';'
    [0x00, 0x18, 0x18, 0x00, 0x18, 0x18, 0x30, 0x00],
    // 0x3C '<'
    [0x0C, 0x18, 0x30, 0x60, 0x30, 0x18, 0x0C, 0x00],
    // 0x3D '='
    [0x00, 0x00, 0x7E, 0x00, 0x7E, 0x00, 0x00, 0x00],
    // 0x3E '>'
    [0x30, 0x18, 0x0C, 0x06, 0x0C, 0x18, 0x30, 0x00],
    // 0x3F '?'
    [0x3C, 0x66, 0x06, 0x0C, 0x18, 0x00, 0x18, 0x00],
    // 0x40 '@'
    [0x3C, 0x66, 0x6E, 0x6E, 0x6C, 0x60, 0x3E, 0x00],
    // 0x41 'A'
    [0x18, 0x3C, 0x66, 0x66, 0x7E, 0x66, 0x66, 0x00],
    // 0x42 'B'
    [0x7C, 0x66, 0x66, 0x7C, 0x66, 0x66, 0x7C, 0x00],
    // 0x43 'C'
    [0x3C, 0x66, 0x60, 0x60, 0x60, 0x66, 0x3C, 0x00],
    // 0x44 'D'
    [0x78, 0x6C, 0x66, 0x66, 0x66, 0x6C, 0x78, 0x00],
    // 0x45 'E'
    [0x7E, 0x60, 0x60, 0x78, 0x60, 0x60, 0x7E, 0x00],
    // 0x46 'F'
    [0x7E, 0x60, 0x60, 0x78, 0x60, 0x60, 0x60, 0x00],
    // 0x47 'G'
    [0x3C, 0x66, 0x60, 0x6E, 0x66, 0x66, 0x3E, 0x00],
    // 0x48 'H'
    [0x66, 0x66, 0x66, 0x7E, 0x66, 0x66, 0x66, 0x00],
    // 0x49 'I'
    [0x3C, 0x18, 0x18, 0x18, 0x18, 0x18, 0x3C, 0x00],
    // 0x4A 'J'
    [0x1E, 0x0C, 0x0C, 0x0C, 0x6C, 0x6C, 0x38, 0x00],
    // 0x4B 'K'
    [0x66, 0x6C, 0x78, 0x70, 0x78, 0x6C, 0x66, 0x00],
    // 0x4C 'L'
    [0x60, 0x60, 0x60, 0x60, 0x60, 0x60, 0x7E, 0x00],
    // 0x4D 'M'
    [0xC6, 0xEE, 0xFE, 0xD6, 0xC6, 0xC6, 0xC6, 0x00],
    // 0x4E 'N'
    [0x66, 0x76, 0x7E, 0x7E, 0x6E, 0x66, 0x66, 0x00],
    // 0x4F 'O'
    [0x3C, 0x66, 0x66, 0x66, 0x66, 0x66, 0x3C, 0x00],
    // 0x50 'P'
    [0x7C, 0x66, 0x66, 0x7C, 0x60, 0x60, 0x60, 0x00],
    // 0x51 'Q'
    [0x3C, 0x66, 0x66, 0x66, 0x6A, 0x6C, 0x36, 0x00],
    // 0x52 'R'
    [0x7C, 0x66, 0x66, 0x7C, 0x6C, 0x66, 0x66, 0x00],
    // 0x53 'S'
    [0x3C, 0x66, 0x60, 0x3C, 0x06, 0x66, 0x3C, 0x00],
    // 0x54 'T'
    [0x7E, 0x18, 0x18, 0x18, 0x18, 0x18, 0x18, 0x00],
    // 0x55 'U'
    [0x66, 0x66, 0x66, 0x66, 0x66, 0x66, 0x3C, 0x00],
    // 0x56 'V'
    [0x66, 0x66, 0x66, 0x66, 0x66, 0x3C, 0x18, 0x00],
    // 0x57 'W'
    [0xC6, 0xC6, 0xC6, 0xD6, 0xFE, 0xEE, 0xC6, 0x00],
    // 0x58 'X'
    [0x66, 0x66, 0x3C, 0x18, 0x3C, 0x66, 0x66, 0x00],
    // 0x59 'Y'
    [0x66, 0x66, 0x66, 0x3C, 0x18, 0x18, 0x18, 0x00],
    // 0x5A 'Z'
    [0x7E, 0x06, 0x0C, 0x18, 0x30, 0x60, 0x7E, 0x00],
    // 0x5B '['
    [0x3C, 0x30, 0x30, 0x30, 0x30, 0x30, 0x3C, 0x00],
    // 0x5C '\\'
    [0xC0, 0x60, 0x30, 0x18, 0x0C, 0x06, 0x02, 0x00],
    // 0x5D ']'
    [0x3C, 0x0C, 0x0C, 0x0C, 0x0C, 0x0C, 0x3C, 0x00],
    // 0x5E '^'
    [0x18, 0x3C, 0x66, 0x00, 0x00, 0x00, 0x00, 0x00],
    // 0x5F '_'
    [0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0xFF],
    // 0x60 '`'
    [0x30, 0x18, 0x0C, 0x00, 0x00, 0x00, 0x00, 0x00],
    // 0x61 'a'
    [0x00, 0x00, 0x3C, 0x06, 0x3E, 0x66, 0x3E, 0x00],
    // 0x62 'b'
    [0x60, 0x60, 0x7C, 0x66, 0x66, 0x66, 0x7C, 0x00],
    // 0x63 'c'
    [0x00, 0x00, 0x3C, 0x60, 0x60, 0x60, 0x3C, 0x00],
    // 0x64 'd'
    [0x06, 0x06, 0x3E, 0x66, 0x66, 0x66, 0x3E, 0x00],
    // 0x65 'e'
    [0x00, 0x00, 0x3C, 0x66, 0x7E, 0x60, 0x3C, 0x00],
    // 0x66 'f'
    [0x1C, 0x30, 0x7C, 0x30, 0x30, 0x30, 0x30, 0x00],
    // 0x67 'g'
    [0x00, 0x00, 0x3E, 0x66, 0x66, 0x3E, 0x06, 0x3C],
    // 0x68 'h'
    [0x60, 0x60, 0x7C, 0x66, 0x66, 0x66, 0x66, 0x00],
    // 0x69 'i'
    [0x18, 0x00, 0x38, 0x18, 0x18, 0x18, 0x3C, 0x00],
    // 0x6A 'j'
    [0x0C, 0x00, 0x1C, 0x0C, 0x0C, 0x6C, 0x6C, 0x38],
    // 0x6B 'k'
    [0x60, 0x60, 0x66, 0x6C, 0x78, 0x6C, 0x66, 0x00],
    // 0x6C 'l'
    [0x38, 0x18, 0x18, 0x18, 0x18, 0x18, 0x3C, 0x00],
    // 0x6D 'm'
    [0x00, 0x00, 0xEC, 0xFE, 0xD6, 0xC6, 0xC6, 0x00],
    // 0x6E 'n'
    [0x00, 0x00, 0x7C, 0x66, 0x66, 0x66, 0x66, 0x00],
    // 0x6F 'o'
    [0x00, 0x00, 0x3C, 0x66, 0x66, 0x66, 0x3C, 0x00],
    // 0x70 'p'
    [0x00, 0x00, 0x7C, 0x66, 0x66, 0x7C, 0x60, 0x60],
    // 0x71 'q'
    [0x00, 0x00, 0x3E, 0x66, 0x66, 0x3E, 0x06, 0x06],
    // 0x72 'r'
    [0x00, 0x00, 0x5C, 0x66, 0x60, 0x60, 0x60, 0x00],
    // 0x73 's'
    [0x00, 0x00, 0x3E, 0x60, 0x3C, 0x06, 0x7C, 0x00],
    // 0x74 't'
    [0x30, 0x30, 0x7C, 0x30, 0x30, 0x34, 0x18, 0x00],
    // 0x75 'u'
    [0x00, 0x00, 0x66, 0x66, 0x66, 0x66, 0x3E, 0x00],
    // 0x76 'v'
    [0x00, 0x00, 0x66, 0x66, 0x66, 0x3C, 0x18, 0x00],
    // 0x77 'w'
    [0x00, 0x00, 0xC6, 0xC6, 0xD6, 0xFE, 0x6C, 0x00],
    // 0x78 'x'
    [0x00, 0x00, 0x66, 0x3C, 0x18, 0x3C, 0x66, 0x00],
    // 0x79 'y'
    [0x00, 0x00, 0x66, 0x66, 0x66, 0x3E, 0x06, 0x3C],
    // 0x7A 'z'
    [0x00, 0x00, 0x7E, 0x0C, 0x18, 0x30, 0x7E, 0x00],
    // 0x7B '{'
    [0x1C, 0x30, 0x30, 0x60, 0x30, 0x30, 0x1C, 0x00],
    // 0x7C '|'
    [0x18, 0x18, 0x18, 0x18, 0x18, 0x18, 0x18, 0x00],
    // 0x7D '}'
    [0x38, 0x0C, 0x0C, 0x06, 0x0C, 0x0C, 0x38, 0x00],
    // 0x7E '~'
    [0x32, 0x4C, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00],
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

#[inline]
fn put_px(fb: &mut [u32; FB_W * FB_H], x: usize, y: usize, color: u32) {
    if x < FB_W && y < FB_H {
        fb[y * FB_W + x] = color & 0x00FF_FFFF;
    }
}

#[inline]
fn blend_px(fb: &mut [u32; FB_W * FB_H], x: usize, y: usize, color: u32, alpha: u8) {
    if x < FB_W && y < FB_H {
        let idx = y * FB_W + x;
        fb[idx] = blend_pixel(fb[idx], color, alpha);
    }
}

pub fn fill_rect(fb: &mut [u32; FB_W * FB_H], x: usize, y: usize, w: usize, h: usize, color: u32) {
    let x1 = x.saturating_add(w).min(FB_W);
    let y1 = y.saturating_add(h).min(FB_H);
    let c = color & 0x00FF_FFFF;
    for py in y..y1 {
        let row = py * FB_W;
        for px in x..x1 {
            fb[row + px] = c;
        }
    }
}

pub fn blend_rect(
    fb: &mut [u32; FB_W * FB_H],
    x: usize,
    y: usize,
    w: usize,
    h: usize,
    color: u32,
    alpha: u8,
) {
    let x1 = x.saturating_add(w).min(FB_W);
    let y1 = y.saturating_add(h).min(FB_H);
    for py in y..y1 {
        let row = py * FB_W;
        for px in x..x1 {
            let idx = row + px;
            fb[idx] = blend_pixel(fb[idx], color, alpha);
        }
    }
}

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
    } else if d2 <= r_out {
        128
    } else {
        0
    }
}

pub fn fill_rounded_rect(
    fb: &mut [u32; FB_W * FB_H],
    x: usize,
    y: usize,
    w: usize,
    h: usize,
    r: usize,
    color: u32,
    alpha: u8,
) {
    if w == 0 || h == 0 || alpha == 0 {
        return;
    }
    let x1 = x.saturating_add(w).min(FB_W);
    let y1 = y.saturating_add(h).min(FB_H);
    for py in y..y1 {
        let ly = py - y;
        let row = py * FB_W;
        for px in x..x1 {
            let lx = px - x;
            let cov = rounded_rect_coverage(lx, ly, w, h, r);
            if cov == 0 {
                continue;
            }
            let eff_a = ((alpha as u32 * cov as u32) / 255) as u8;
            let idx = row + px;
            fb[idx] = blend_pixel(fb[idx], color, eff_a);
        }
    }
}

fn fill_rounded_rect_vgrad(
    fb: &mut [u32; FB_W * FB_H],
    x: usize,
    y: usize,
    w: usize,
    h: usize,
    r: usize,
    top_color: u32,
    bot_color: u32,
) {
    if w == 0 || h == 0 {
        return;
    }
    let x1 = x.saturating_add(w).min(FB_W);
    let y1 = y.saturating_add(h).min(FB_H);
    let den = h.saturating_sub(1).max(1);
    for py in y..y1 {
        let ly = py - y;
        let col = lerp_color(top_color, bot_color, ly, den);
        let row = py * FB_W;
        for px in x..x1 {
            let lx = px - x;
            let cov = rounded_rect_coverage(lx, ly, w, h, r);
            if cov == 0 {
                continue;
            }
            let idx = row + px;
            fb[idx] = blend_pixel(fb[idx], col, cov);
        }
    }
}

fn stroke_rounded_rect(
    fb: &mut [u32; FB_W * FB_H],
    x: usize,
    y: usize,
    w: usize,
    h: usize,
    r: usize,
    color: u32,
    alpha: u8,
) {
    if w < 2 || h < 2 || alpha == 0 {
        return;
    }
    let x1 = x.saturating_add(w).min(FB_W);
    let y1 = y.saturating_add(h).min(FB_H);
    let inner_r = r.saturating_sub(1);
    for py in y..y1 {
        let ly = py - y;
        let row = py * FB_W;
        for px in x..x1 {
            let lx = px - x;
            let out_cov = rounded_rect_coverage(lx, ly, w, h, r);
            if out_cov == 0 {
                continue;
            }
            let in_inside = lx >= 1
                && ly >= 1
                && lx < w - 1
                && ly < h - 1
                && rounded_rect_coverage(lx - 1, ly - 1, w - 2, h - 2, inner_r) == 255;
            if !in_inside {
                let eff_a = ((alpha as u32 * out_cov as u32) / 255) as u8;
                let idx = row + px;
                fb[idx] = blend_pixel(fb[idx], color, eff_a);
            }
        }
    }
}

fn fill_circle(
    fb: &mut [u32; FB_W * FB_H],
    cx: usize,
    cy: usize,
    r: usize,
    color: u32,
    alpha: u8,
) {
    if r == 0 || alpha == 0 {
        return;
    }
    let x0 = cx.saturating_sub(r);
    let y0 = cy.saturating_sub(r);
    let x1 = cx.saturating_add(r + 1).min(FB_W);
    let y1 = cy.saturating_add(r + 1).min(FB_H);
    let r2 = (r * r) as isize;
    let r_in2 = if r > 1 { ((r - 1) * (r - 1)) as isize } else { 0 };
    for py in y0..y1 {
        let dy = py as isize - cy as isize;
        let row = py * FB_W;
        for px in x0..x1 {
            let dx = px as isize - cx as isize;
            let d2 = dx * dx + dy * dy;
            if d2 <= r_in2 {
                let idx = row + px;
                fb[idx] = blend_pixel(fb[idx], color, alpha);
            } else if d2 <= r2 {
                let idx = row + px;
                fb[idx] = blend_pixel(fb[idx], color, alpha / 2);
            }
        }
    }
}

pub fn draw_text(
    fb: &mut [u32; FB_W * FB_H],
    x: usize,
    y: usize,
    text: &str,
    color: u32,
    scale: usize,
) {
    let sc = scale.max(1);
    let mut cx = x;
    for ch in text.chars() {
        let g = glyph_for(ch);
        for (row_idx, &bits) in g.iter().enumerate() {
            for col_idx in 0..8usize {
                if (bits & (0x80 >> col_idx)) != 0 {
                    let px = cx + col_idx * sc;
                    let py = y + row_idx * sc;
                    if sc == 1 {
                        put_px(fb, px, py, color);
                    } else {
                        fill_rect(fb, px, py, sc, sc, color);
                    }
                }
            }
        }
        cx = cx.saturating_add(8 * sc);
        if cx >= FB_W {
            break;
        }
    }
}

/// Embedded 640x480 Baseline SOF0 studio photograph (CC0 36MP Milky Way Lake master).
static ARM64_STUDIO_WALLPAPER_JPG: &[u8] = include_bytes!("../../kernel/assets/arm64_sequoia_640x480.jpg");

const JPEG_ZIGZAG: [usize; 64] = [
    0, 1, 8, 16, 9, 2, 3, 10, 17, 24, 32, 25, 18, 11, 4, 5, 12, 19, 26, 33, 40, 48, 41, 34, 27, 20,
    13, 6, 7, 14, 21, 28, 35, 42, 49, 56, 57, 50, 43, 36, 29, 22, 15, 23, 30, 37, 44, 51, 58, 59,
    52, 45, 38, 31, 39, 46, 53, 60, 61, 54, 47, 55, 62, 63,
];

const JPEG_DCT_BASIS: [[i32; 8]; 8] = [
    [1448, 1448, 1448, 1448, 1448, 1448, 1448, 1448],
    [2009, 1703, 1138, 400, -400, -1138, -1703, -2009],
    [1892, 784, -784, -1892, -1892, -784, 784, 1892],
    [1703, -400, -2009, -1138, 1138, 2009, 400, -1703],
    [1448, -1448, -1448, 1448, 1448, -1448, -1448, 1448],
    [1138, -2009, 400, 1703, -1703, -400, 2009, -1138],
    [784, -1892, 1892, -784, -784, 1892, -1892, 784],
    [400, -1138, 1703, -2009, 2009, -1703, 1138, -400],
];

#[derive(Clone, Copy)]
struct Arm64JpegHuff {
    valid: bool,
    counts: [u16; 16],
    vals: [u8; 256],
    val_len: usize,
}

impl Arm64JpegHuff {
    const fn empty() -> Self {
        Self {
            valid: false,
            counts: [0; 16],
            vals: [0; 256],
            val_len: 0,
        }
    }

    fn decode(&self, br: &mut Arm64BitReader<'_>) -> Option<u8> {
        if !self.valid {
            return None;
        }
        let mut code: i32 = 0;
        let mut first: i32 = 0;
        let mut idx: i32 = 0;
        for bits in 0..16usize {
            let b = br.read_bit()? as i32;
            code = (code << 1) | b;
            let cnt = self.counts[bits] as i32;
            if code - cnt < first {
                let slot = (idx + (code - first)) as usize;
                return if slot < self.val_len { Some(self.vals[slot]) } else { None };
            }
            idx += cnt;
            first = (first + cnt) << 1;
        }
        None
    }
}

struct Arm64BitReader<'a> {
    data: &'a [u8],
    pos: usize,
    bit_buf: u32,
    bit_cnt: u8,
}

impl<'a> Arm64BitReader<'a> {
    fn new(data: &'a [u8], pos: usize) -> Self {
        Self { data, pos, bit_buf: 0, bit_cnt: 0 }
    }

    #[inline]
    fn fill_byte(&mut self) {
        if self.pos >= self.data.len() {
            self.bit_buf <<= 8;
            self.bit_cnt += 8;
            return;
        }
        let b = self.data[self.pos];
        self.pos += 1;
        if b == 0xFF {
            if self.pos < self.data.len() && self.data[self.pos] == 0x00 {
                self.pos += 1;
            } else {
                self.pos = self.pos.saturating_sub(1);
                self.bit_buf <<= 8;
                self.bit_cnt += 8;
                return;
            }
        }
        self.bit_buf = (self.bit_buf << 8) | (b as u32);
        self.bit_cnt += 8;
    }

    #[inline]
    fn read_bit(&mut self) -> Option<u32> {
        if self.bit_cnt == 0 {
            self.fill_byte();
        }
        self.bit_cnt -= 1;
        Some((self.bit_buf >> self.bit_cnt) & 1)
    }

    #[inline]
    fn read_bits(&mut self, n: u8) -> Option<u32> {
        let mut out = 0u32;
        for _ in 0..n {
            out = (out << 1) | self.read_bit()?;
        }
        Some(out)
    }

    fn consume_restart(&mut self) {
        self.bit_buf = 0;
        self.bit_cnt = 0;
        while self.pos + 1 < self.data.len() {
            if self.data[self.pos] == 0xFF {
                let m = self.data[self.pos + 1];
                if (0xD0..=0xD7).contains(&m) {
                    self.pos += 2;
                    return;
                }
                if m == 0xFF {
                    self.pos += 1;
                    continue;
                }
                return;
            }
            self.pos += 1;
        }
    }
}

#[inline]
fn arm64_extend_sign(val: u32, bits: u8) -> i32 {
    if bits == 0 {
        return 0;
    }
    let threshold = 1u32 << (bits - 1);
    if val < threshold {
        (val as i32) - ((1i32 << bits) - 1)
    } else {
        val as i32
    }
}

fn arm64_idct_8x8(block: &[i32; 64], has_ac: bool, out: &mut [u8; 64]) {
    if !has_ac {
        let v = (((block[0] + 4) >> 3) + 128).clamp(0, 255) as u8;
        for px in out.iter_mut() {
            *px = v;
        }
        return;
    }
    let mut tmp = [0i32; 64];
    for y in 0..8usize {
        let row = y * 8;
        for x in 0..8usize {
            let mut sum = 0i32;
            for u in 0..8usize {
                let c = block[row + u];
                if c != 0 {
                    sum += c * JPEG_DCT_BASIS[u][x];
                }
            }
            tmp[row + x] = (sum + 256) >> 9;
        }
    }
    for x in 0..8usize {
        for y in 0..8usize {
            let mut sum = 0i32;
            for v in 0..8usize {
                let c = tmp[v * 8 + x];
                if c != 0 {
                    sum += c * JPEG_DCT_BASIS[v][y];
                }
            }
            out[y * 8 + x] = (((sum + 16_384) >> 15) + 128).clamp(0, 255) as u8;
        }
    }
}

#[inline]
fn arm64_ycbcr_to_u32(y: u8, cb: u8, cr: u8) -> u32 {
    let yi = y as i32;
    let cbi = cb as i32 - 128;
    let cri = cr as i32 - 128;
    let r = (yi + ((359 * cri + 128) >> 8)).clamp(0, 255) as u32;
    let g = (yi - ((88 * cbi + 183 * cri + 128) >> 8)).clamp(0, 255) as u32;
    let b = (yi + ((454 * cbi + 128) >> 8)).clamp(0, 255) as u32;
    (r << 16) | (g << 8) | b
}

/// Zero-allocation pure-integer Baseline SOF0 JPEG decoder writing directly into the `640x480` ARM64 framebuffer.
fn decode_jpeg_wallpaper_640x480(bytes: &[u8], fb: &mut [u32; FB_W * FB_H]) -> bool {
    if bytes.len() < 32 || bytes[0] != 0xFF || bytes[1] != 0xD8 {
        return false;
    }
    let mut quants = [[16u16; 64]; 4];
    let mut dc_huffs = [Arm64JpegHuff::empty(); 4];
    let mut ac_huffs = [Arm64JpegHuff::empty(); 4];
    let mut width = 0usize;
    let mut height = 0usize;
    let mut ncomp = 0usize;
    let mut comp_id = [0u8; 3];
    let mut h_samp = [1usize; 3];
    let mut v_samp = [1usize; 3];
    let mut q_idx = [0usize; 3];
    let mut dc_tbl = [0usize; 3];
    let mut ac_tbl = [0usize; 3];
    let mut dc_pred = [0i32; 3];
    let mut restart_interval = 0usize;
    let mut pos = 2usize;
    let mut scan_start = None;

    while pos + 1 < bytes.len() {
        while pos < bytes.len() && bytes[pos] != 0xFF {
            pos += 1;
        }
        while pos < bytes.len() && bytes[pos] == 0xFF {
            pos += 1;
        }
        if pos >= bytes.len() {
            break;
        }
        let marker = bytes[pos];
        pos += 1;
        if marker == 0xD9 {
            break;
        }
        if marker == 0xD8 || (0xD0..=0xD7).contains(&marker) || marker == 0x01 {
            continue;
        }
        if pos + 2 > bytes.len() {
            return false;
        }
        let seg_len = u16::from_be_bytes([bytes[pos], bytes[pos + 1]]) as usize;
        if seg_len < 2 || pos + seg_len > bytes.len() {
            return false;
        }
        let seg = &bytes[pos + 2..pos + seg_len];
        pos += seg_len;

        match marker {
            0xDB => {
                let mut p = 0usize;
                while p < seg.len() {
                    let pq_tq = seg[p];
                    p += 1;
                    let prec = (pq_tq >> 4) & 0x0F;
                    let tq = (pq_tq & 0x0F) as usize;
                    if tq >= 4 || prec != 0 || p + 64 > seg.len() {
                        return false;
                    }
                    for i in 0..64usize {
                        quants[tq][JPEG_ZIGZAG[i]] = (seg[p + i] as u16).max(1);
                    }
                    p += 64;
                }
            }
            0xC0 => {
                if seg.len() < 6 || seg[0] != 8 {
                    return false;
                }
                height = u16::from_be_bytes([seg[1], seg[2]]) as usize;
                width = u16::from_be_bytes([seg[3], seg[4]]) as usize;
                ncomp = seg[5] as usize;
                if width != FB_W || height != FB_H || (ncomp != 1 && ncomp != 3) || seg.len() < 6 + ncomp * 3 {
                    return false;
                }
                for c in 0..ncomp {
                    let base = 6 + c * 3;
                    comp_id[c] = seg[base];
                    let hv = seg[base + 1];
                    h_samp[c] = ((hv >> 4) as usize).clamp(1, 2);
                    v_samp[c] = ((hv & 0x0F) as usize).clamp(1, 2);
                    q_idx[c] = (seg[base + 2] as usize).min(3);
                }
            }
            0xC4 => {
                let mut p = 0usize;
                while p + 17 <= seg.len() {
                    let tc_th = seg[p];
                    p += 1;
                    let tc = (tc_th >> 4) & 0x0F;
                    let th = (tc_th & 0x0F) as usize;
                    if th >= 4 || tc > 1 {
                        return false;
                    }
                    let mut tbl = Arm64JpegHuff::empty();
                    let mut total = 0usize;
                    for i in 0..16usize {
                        let c = seg[p + i] as usize;
                        tbl.counts[i] = c as u16;
                        total += c;
                    }
                    p += 16;
                    if total > 256 || p + total > seg.len() {
                        return false;
                    }
                    tbl.vals[..total].copy_from_slice(&seg[p..p + total]);
                    tbl.val_len = total;
                    tbl.valid = true;
                    p += total;
                    if tc == 0 {
                        dc_huffs[th] = tbl;
                    } else {
                        ac_huffs[th] = tbl;
                    }
                }
            }
            0xDD => {
                if seg.len() >= 2 {
                    restart_interval = u16::from_be_bytes([seg[0], seg[1]]) as usize;
                }
            }
            0xDA => {
                if seg.is_empty() {
                    return false;
                }
                let ns = seg[0] as usize;
                if seg.len() < 1 + ns * 2 {
                    return false;
                }
                for s in 0..ns {
                    let cid = seg[1 + s * 2];
                    let td_ta = seg[2 + s * 2];
                    for c in 0..ncomp {
                        if comp_id[c] == cid {
                            dc_tbl[c] = ((td_ta >> 4) as usize).min(3);
                            ac_tbl[c] = ((td_ta & 0x0F) as usize).min(3);
                        }
                    }
                }
                scan_start = Some(pos);
                break;
            }
            _ => {}
        }
    }

    let Some(scan_off) = scan_start else {
        return false;
    };
    if width != FB_W || height != FB_H || ncomp == 0 {
        return false;
    }

    let mut max_h = 1usize;
    let mut max_v = 1usize;
    for c in 0..ncomp {
        if h_samp[c] > max_h {
            max_h = h_samp[c];
        }
        if v_samp[c] > max_v {
            max_v = v_samp[c];
        }
    }
    let mcu_w = max_h * 8;
    let mcu_h = max_v * 8;
    let mcus_x = (width + mcu_w - 1) / mcu_w;
    let mcus_y = (height + mcu_h - 1) / mcu_h;

    let mut br = Arm64BitReader::new(bytes, scan_off);
    let mut mcu_count = 0usize;
    let mut comp_buf = [[128u8; 256]; 3];

    for my in 0..mcus_y {
        let y_base = my * mcu_h;
        let y_end = (y_base + mcu_h).min(height);
        for mx in 0..mcus_x {
            if restart_interval > 0 && mcu_count > 0 && (mcu_count % restart_interval) == 0 {
                br.consume_restart();
                dc_pred = [0; 3];
            }
            mcu_count += 1;

            for ci in 0..ncomp {
                let hs = h_samp[ci];
                let vs = v_samp[ci];
                let qi = q_idx[ci];
                let dt = dc_tbl[ci];
                let at = ac_tbl[ci];
                let pw = hs * 8;

                for bv in 0..vs {
                    for bh in 0..hs {
                        let mut coeff = [0i32; 64];
                        let Some(dc_cat) = dc_huffs[dt].decode(&mut br) else {
                            return false;
                        };
                        if dc_cat > 11 {
                            return false;
                        }
                        let dc_diff = if dc_cat > 0 {
                            let Some(bits) = br.read_bits(dc_cat) else {
                                return false;
                            };
                            arm64_extend_sign(bits, dc_cat)
                        } else {
                            0
                        };
                        dc_pred[ci] += dc_diff;
                        coeff[0] = dc_pred[ci] * (quants[qi][0] as i32);

                        let mut k = 1usize;
                        let mut has_ac = false;
                        while k < 64 {
                            let Some(sym) = ac_huffs[at].decode(&mut br) else {
                                return false;
                            };
                            if sym == 0x00 {
                                break;
                            }
                            let run = (sym >> 4) as usize;
                            let size = sym & 0x0F;
                            if sym == 0xF0 {
                                k += 16;
                                continue;
                            }
                            k += run;
                            if k >= 64 {
                                break;
                            }
                            let val = if size > 0 {
                                let Some(bits) = br.read_bits(size) else {
                                    return false;
                                };
                                arm64_extend_sign(bits, size)
                            } else {
                                0
                            };
                            if val != 0 {
                                let zz = JPEG_ZIGZAG[k];
                                coeff[zz] = val * (quants[qi][zz] as i32);
                                has_ac = true;
                            }
                            k += 1;
                        }

                        let mut block_px = [0u8; 64];
                        arm64_idct_8x8(&coeff, has_ac, &mut block_px);
                        for py in 0..8usize {
                            let dst_row = (bv * 8 + py) * pw + bh * 8;
                            let src_row = py * 8;
                            comp_buf[ci][dst_row..dst_row + 8]
                                .copy_from_slice(&block_px[src_row..src_row + 8]);
                        }
                    }
                }
            }

            let x_base = mx * mcu_w;
            let x_end = (x_base + mcu_w).min(width);
            for sy in y_base..y_end {
                let ly = sy - y_base;
                let row0 = ((ly * v_samp[0]) / max_v) * (h_samp[0] * 8);
                let row1 = if ncomp == 3 { ((ly * v_samp[1]) / max_v) * (h_samp[1] * 8) } else { 0 };
                let row2 = if ncomp == 3 { ((ly * v_samp[2]) / max_v) * (h_samp[2] * 8) } else { 0 };
                let fb_row = sy * FB_W;
                for sx in x_base..x_end {
                    let lx = sx - x_base;
                    let yv = comp_buf[0][row0 + (lx * h_samp[0]) / max_h];
                    fb[fb_row + sx] = if ncomp == 1 {
                        let g = yv as u32;
                        (g << 16) | (g << 8) | g
                    } else {
                        let cb = comp_buf[1][row1 + (lx * h_samp[1]) / max_h];
                        let cr = comp_buf[2][row2 + (lx * h_samp[2]) / max_h];
                        arm64_ycbcr_to_u32(yv, cb, cr)
                    };
                }
            }
        }
    }
    true
}

fn ensure_wallpaper_cached() -> Option<&'static [u32; FB_W * FB_H]> {
    if CACHED_WALL_READY.load(Ordering::Acquire) {
        // SAFETY: `CACHED_WALL_FB` is populated once before `CACHED_WALL_READY` transitions to true.
        return Some(unsafe { &*CACHED_WALL_FB.as_ptr() });
    }
    // SAFETY: Single-threaded EL1 rendering path initializes `CACHED_WALL_FB` once before publishing.
    let cache = unsafe { &mut *CACHED_WALL_FB.as_ptr() };
    if decode_jpeg_wallpaper_640x480(ARM64_STUDIO_WALLPAPER_JPG, cache) {
        CACHED_WALL_READY.store(true, Ordering::Release);
        Some(unsafe { &*CACHED_WALL_FB.as_ptr() })
    } else {
        None
    }
}

/// Returns whether the studio wallpaper JPEG has been decoded into `.bss` cache.
pub(crate) fn is_wallpaper_cached() -> bool {
    CACHED_WALL_READY.load(Ordering::Acquire)
}

/// Blits the cached 640x480 studio photograph into `dst[0..dw*dh]` using a fast slice copy
/// when dimensions match or pure-integer Q16 center-crop Cover-fit bilinear scaling otherwise.
pub(crate) fn blit_studio_wallpaper(dst: &mut [u32], dw: usize, dh: usize) -> bool {
    if dw == 0 || dh == 0 {
        return false;
    }
    let Some(total) = dw.checked_mul(dh) else {
        return false;
    };
    if dst.len() < total {
        return false;
    }
    let Some(src) = ensure_wallpaper_cached() else {
        return false;
    };

    if dw == FB_W && dh == FB_H {
        dst[..FB_W * FB_H].copy_from_slice(src);
        return true;
    }

    // Center-crop Cover fit preserving aspect ratio without distortion.
    let lhs = (FB_W as u64).saturating_mul(dh as u64);
    let rhs = (dw as u64).saturating_mul(FB_H as u64);
    let (crop_x, crop_y, crop_w, crop_h) = if lhs > rhs {
        let cw = ((FB_H as u64).saturating_mul(dw as u64) / (dh as u64)).clamp(1, FB_W as u64) as usize;
        ((FB_W - cw) / 2, 0usize, cw, FB_H)
    } else {
        let ch = ((FB_W as u64).saturating_mul(dh as u64) / (dw as u64)).clamp(1, FB_H as u64) as usize;
        (0usize, (FB_H - ch) / 2, FB_W, ch)
    };

    let step_x = ((crop_w as u64) << 16) / (dw as u64);
    let step_y = ((crop_h as u64) << 16) / (dh as u64);
    let min_sx = (crop_x as u64) << 16;
    let max_sx = ((crop_x + crop_w - 1) as u64) << 16;
    let min_sy = (crop_y as u64) << 16;
    let max_sy = ((crop_y + crop_h - 1) as u64) << 16;
    let base_sx = min_sx.saturating_add(step_x >> 1);
    let base_sy = min_sy.saturating_add(step_y >> 1);

    for dy in 0..dh {
        let sy_q16 = base_sy
            .saturating_add((dy as u64).saturating_mul(step_y))
            .saturating_sub(1 << 15)
            .clamp(min_sy, max_sy);
        let y0 = (sy_q16 >> 16) as usize;
        let y1 = (y0 + 1).min(FB_H - 1);
        let wy = ((sy_q16 >> 8) & 0xFF) as u32;
        let inv_wy = 256 - wy;
        let row0 = y0 * FB_W;
        let row1 = y1 * FB_W;
        let dst_row = dy * dw;

        let mut raw_sx = base_sx;
        for dx in 0..dw {
            let sx_q16 = raw_sx.saturating_sub(1 << 15).clamp(min_sx, max_sx);
            raw_sx = raw_sx.saturating_add(step_x);

            let x0 = (sx_q16 >> 16) as usize;
            let x1 = (x0 + 1).min(FB_W - 1);
            let wx = ((sx_q16 >> 8) & 0xFF) as u32;
            let inv_wx = 256 - wx;

            let p00 = src[row0 + x0];
            let p10 = src[row0 + x1];
            let p01 = src[row1 + x0];
            let p11 = src[row1 + x1];

            let w00 = inv_wx * inv_wy;
            let w10 = wx * inv_wy;
            let w01 = inv_wx * wy;
            let w11 = wx * wy;

            let r = (((p00 >> 16) & 0xFF) * w00
                + ((p10 >> 16) & 0xFF) * w10
                + ((p01 >> 16) & 0xFF) * w01
                + ((p11 >> 16) & 0xFF) * w11
                + 32_768)
                >> 16;
            let g = (((p00 >> 8) & 0xFF) * w00
                + ((p10 >> 8) & 0xFF) * w10
                + ((p01 >> 8) & 0xFF) * w01
                + ((p11 >> 8) & 0xFF) * w11
                + 32_768)
                >> 16;
            let b = ((p00 & 0xFF) * w00
                + (p10 & 0xFF) * w10
                + (p01 & 0xFF) * w01
                + (p11 & 0xFF) * w11
                + 32_768)
                >> 16;

            dst[dst_row + dx] = (r << 16) | (g << 8) | b;
        }
    }

    true
}

fn draw_wallpaper(fb: &mut [u32; FB_W * FB_H]) {
    if blit_studio_wallpaper(fb, FB_W, FB_H) {
        return;
    }

    // Fallback smooth twilight sky gradient (zero horizontal staircase quantization)
    const TOP_L: u32 = 0x0E1234;
    const TOP_R: u32 = 0x1A2152;
    const MID_L: u32 = 0x3D2074;
    const MID_R: u32 = 0x6A308C;
    const HOR_L: u32 = 0xC65476;
    const HOR_R: u32 = 0xF28B60;
    const BOT_L: u32 = 0x341942;
    const BOT_R: u32 = 0x54264E;

    for y in 0..FB_H {
        let (left_c, right_c) = if y < 200 {
            (lerp_color(TOP_L, MID_L, y, 200), lerp_color(TOP_R, MID_R, y, 200))
        } else if y < 370 {
            let t = y - 200;
            (lerp_color(MID_L, HOR_L, t, 170), lerp_color(MID_R, HOR_R, t, 170))
        } else {
            let t = y - 370;
            (lerp_color(HOR_L, BOT_L, t, FB_H - 370), lerp_color(HOR_R, BOT_R, t, FB_H - 370))
        };
        let row = y * FB_W;
        for x in 0..FB_W {
            fb[row + x] = lerp_color(left_c, right_c, x, FB_W - 1);
        }
    }

    draw_glow_orb(fb, 495, 290, 185, 0xFFB070, 96);
    draw_glow_orb(fb, 125, 125, 175, 0x58B4FF, 70);

    // Per-pixel high-precision Q10 mountain ridges (zero horizontal staircase)
    for x in 0..FB_W {
        let tx = (x as i64 * 1024) / FB_W as i64;
        let d28 = (tx - 287).abs();
        let d55 = (tx - 563).abs();
        let d78 = (tx - 799).abs();
        let ridge_far = (368i64
            - ((d28 * d28) / 6710).min(24)
            + (if tx < 563 { (d55 * d55) / 10066 } else { (d55 * d55) / 14680 })
            - ((1024 - d78 * 2).max(0) * 18 / 1024))
            .clamp(315, 430) as usize;
        let d18 = (tx - 184).abs();
        let d84 = (tx - 860).abs();
        let d50 = (tx - 512).abs();
        let ridge_near = (408i64
            - ((461 - d18 * 2).max(0) * 28 / 461)
            - ((492 - d84 * 2).max(0) * 32 / 492)
            + (d50 * 6 / 512))
            .clamp(355, 455) as usize;

        for y in ridge_far.min(FB_H)..FB_H {
            let idx = y * FB_W + x;
            let depth = (y - ridge_far).min(24);
            let haze = (76 + (depth * 76) / 24) as u8;
            fb[idx] = blend_pixel(fb[idx], 0x281B4A, haze);
        }
        for y in ridge_near.min(FB_H)..FB_H {
            let idx = y * FB_W + x;
            fb[idx] = blend_pixel(fb[idx], 0x100D24, 184);
        }
    }
}

fn draw_glow_orb(
    fb: &mut [u32; FB_W * FB_H],
    cx: usize,
    cy: usize,
    radius: usize,
    color: u32,
    peak_alpha: u8,
) {
    let x0 = cx.saturating_sub(radius);
    let y0 = cy.saturating_sub(radius);
    let x1 = cx.saturating_add(radius).min(FB_W);
    let y1 = cy.saturating_add(radius).min(FB_H);
    let r2 = (radius * radius) as u64;
    if r2 == 0 {
        return;
    }
    for py in y0..y1 {
        let dy = (py as isize - cy as isize) as i64;
        let dy2 = (dy * dy) as u64;
        let row = py * FB_W;
        for px in x0..x1 {
            let dx = (px as isize - cx as isize) as i64;
            let d2 = (dx * dx) as u64 + dy2;
            if d2 >= r2 {
                continue;
            }
            let rem = r2 - d2;
            // Quadratic falloff: ((r^2 - d^2) / r^2)^2 in pure integer arithmetic
            let frac = (rem * 255) / r2;
            let quad = (frac * frac) / 255;
            let a = ((quad * (peak_alpha as u64)) / 255) as u8;
            if a > 0 {
                let idx = row + px;
                fb[idx] = blend_pixel(fb[idx], color, a);
            }
        }
    }
}

fn draw_status_bar(fb: &mut [u32; FB_W * FB_H], info: &DesktopTelemetry) {
    // Top translucent macOS/iPadOS status bar (h=26)
    blend_rect(fb, 0, 0, FB_W, 26, 0x0A1022, 192);
    blend_rect(fb, 0, 25, FB_W, 1, 0xFFFFFF, 42);

    // Left brand mark + title
    fill_circle(fb, 14, 13, 4, 0x38BDF8, 255);
    fill_circle(fb, 14, 13, 2, 0xE0F2FE, 255);
    draw_text(fb, 24, 9, "WMOS ARM64", 0xF8FAFC, 1);

    // Centered Dynamic Island pill (w=120, h=18, r=9) with live green status dot
    let pill_x = (FB_W - 120) / 2;
    let pill_y = 4;
    fill_rounded_rect(fb, pill_x, pill_y, 120, 18, 9, 0x04070F, 248);
    stroke_rounded_rect(fb, pill_x, pill_y, 120, 18, 9, 0x64748B, 115);
    fill_circle(fb, pill_x + 14, pill_y + 9, 4, 0x22C55E, 95);
    fill_circle(fb, pill_x + 14, pill_y + 9, 3, 0x4ADE80, 255);
    draw_text(fb, pill_x + 25, pill_y + 5, "AVF LIVE", 0xE2E8F0, 1);

    // Right status telemetry: real CPU part name + live MMU status + uptime
    let total_s = info.uptime_ms / 1000;
    let mins = (total_s / 60).min(99);
    let secs = total_s % 60;
    let mmu_tag = if info.mmu_enabled { "MMU ON" } else { "EL1" };
    let mut right = FixedBuf::<32>::new();
    let _ = write!(
        right,
        "EL{} {} {} {:02}:{:02}",
        info.el,
        cpu_short_name(info.midr),
        mmu_tag,
        mins,
        secs
    );
    let rtxt = right.as_str();
    let rx = FB_W.saturating_sub(12 + rtxt.len() * 8);
    draw_text(fb, rx, 9, rtxt, 0xE2E8F0, 1);
}

fn draw_telemetry_card(
    fb: &mut [u32; FB_W * FB_H],
    x: usize,
    y: usize,
    w: usize,
    h: usize,
    label: &str,
    value: &str,
    val_color: u32,
) {
    fill_rounded_rect(fb, x, y, w, h, 7, 0x1A2544, 178);
    stroke_rounded_rect(fb, x, y, w, h, 7, 0x94A3B8, 48);
    draw_text(fb, x + 10, y + 10, label, 0x94A3B8, 1);
    let vx = x + w.saturating_sub(10 + value.len() * 8);
    draw_text(fb, vx, y + 10, value, val_color, 1);
}

fn draw_badge(
    fb: &mut [u32; FB_W * FB_H],
    x: usize,
    y: usize,
    w: usize,
    h: usize,
    text: &str,
    bg: u32,
    fg: u32,
) {
    fill_rounded_rect(fb, x, y, w, h, 11, bg, 165);
    stroke_rounded_rect(fb, x, y, w, h, 11, fg, 120);
    let tw = text.len() * 8;
    let tx = x + w.saturating_sub(tw) / 2;
    let ty = y + h.saturating_sub(8) / 2;
    draw_text(fb, tx, ty, text, fg, 1);
}

fn draw_meter_bar(
    fb: &mut [u32; FB_W * FB_H],
    x: usize,
    y: usize,
    w: usize,
    label: &str,
    pct_text: &str,
    pct: usize,
    c0: u32,
    c1: u32,
) {
    draw_text(fb, x, y, label, 0xCBD5E1, 1);
    let px = x + w.saturating_sub(pct_text.len() * 8);
    draw_text(fb, px, y, pct_text, 0xF8FAFC, 1);

    let bar_y = y + 12;
    fill_rounded_rect(fb, x, bar_y, w, 8, 4, 0x0B1224, 210);
    if pct > 0 {
        let fill_w = ((w * pct.min(100)) / 100).max(8).min(w);
        for dx in 0..fill_w {
            let col = lerp_color(c0, c1, dx, fill_w.saturating_sub(1).max(1));
            for dy in 0..8usize {
                let cov = rounded_rect_coverage(dx, dy, fill_w, 8, 4);
                if cov > 0 {
                    blend_px(fb, x + dx, bar_y + dy, col, cov);
                }
            }
        }
    }
}

fn draw_hero_window(fb: &mut [u32; FB_W * FB_H], info: &DesktopTelemetry) {
    const WX: usize = 60;
    const WY: usize = 56;
    const WW: usize = 520;
    const WH: usize = 310;
    const WR: usize = 14;

    // Soft layered drop shadow
    fill_rounded_rect(fb, WX + 2, WY + 10, WW, WH, WR + 2, 0x040712, 52);
    fill_rounded_rect(fb, WX + 1, WY + 6, WW, WH, WR + 1, 0x040712, 42);

    // Main frosted-glass window body
    fill_rounded_rect(fb, WX, WY, WW, WH, WR, 0x101830, 212);
    stroke_rounded_rect(fb, WX, WY, WW, WH, WR, 0xFFFFFF, 64);

    // Window title bar band (rounded top corners, flush bottom against divider, single-pass blend)
    for ly in 0..29usize {
        let py = WY + 1 + ly;
        let row = py * FB_W;
        for lx in 0..(WW - 2) {
            let cov = if ly < WR - 1 {
                rounded_rect_coverage(lx, ly, WW - 2, WH - 2, WR - 1)
            } else {
                255
            };
            if cov > 0 {
                let eff_a = ((150u32 * cov as u32) / 255) as u8;
                let idx = row + WX + 1 + lx;
                fb[idx] = blend_pixel(fb[idx], 0x1E2A4A, eff_a);
            }
        }
    }
    blend_rect(fb, WX + 1, WY + 30, WW - 2, 1, 0xFFFFFF, 34);

    // macOS traffic light buttons
    fill_circle(fb, WX + 18, WY + 15, 5, 0xFF5F56, 255);
    fill_circle(fb, WX + 35, WY + 15, 5, 0xFFBD2E, 255);
    fill_circle(fb, WX + 52, WY + 15, 5, 0x27C93F, 255);

    // Window title with live MIDR_EL1 CPU name
    let cpu_name = cpu_full_name(info.midr);
    let mut wtitle = FixedBuf::<52>::new();
    let _ = write!(wtitle, "WMOS Native ARM64 Desktop \u{2014} {} / AVF", cpu_name);
    draw_text(fb, WX + 76, WY + 12, wtitle.as_str(), 0xF1F5F9, 1);

    // Hero headline + active resolution pill
    draw_text(fb, WX + 18, WY + 41, "ARM64 Silicon Shell", 0xFFFFFF, 2);

    let mut res_pill = FixedBuf::<24>::new();
    let _ = write!(res_pill, "{}x{} v{}", info.gpu_res.0, info.gpu_res.1, info.gpu_ver);
    draw_badge(
        fb,
        WX + 388,
        WY + 40,
        114,
        20,
        res_pill.as_str(),
        0x0C4A6E,
        0x7DD3FC,
    );

    // 2x3 Live ARM64 Hardware Telemetry Cards
    let mut el_val = FixedBuf::<20>::new();
    let _ = write!(el_val, "EL{} {}", info.el, cpu_short_name(info.midr));

    let mut midr_val = FixedBuf::<20>::new();
    let _ = write!(midr_val, "{:#010x}", info.midr);

    let mut timer_val = FixedBuf::<20>::new();
    let _ = write!(timer_val, "{} MHz", info.timer_mhz);

    let mut virtio_val = FixedBuf::<20>::new();
    let _ = write!(virtio_val, "{} active", info.virtio_active);

    let mut gpu_val = FixedBuf::<20>::new();
    let _ = write!(gpu_val, "{}x{} 2D", info.gpu_res.0, info.gpu_res.1);

    let sha_val = if info.sha256_ok { "FIPS PASS" } else { "FAILED" };
    let sha_col = if info.sha256_ok { 0x4ADE80 } else { 0xFB7185 };

    draw_telemetry_card(fb, WX + 18, WY + 74, 236, 28, "EXEC LEVEL", el_val.as_str(), 0x38BDF8);
    draw_telemetry_card(fb, WX + 266, WY + 74, 236, 28, "CPU MIDR", midr_val.as_str(), 0xC084FC);
    draw_telemetry_card(fb, WX + 18, WY + 108, 236, 28, "ARM TIMER", timer_val.as_str(), 0xFBBF24);
    draw_telemetry_card(fb, WX + 266, WY + 108, 236, 28, "VIRTIO BUS", virtio_val.as_str(), 0x34D399);
    draw_telemetry_card(fb, WX + 18, WY + 142, 236, 28, "GPU SCANOUT", gpu_val.as_str(), 0x60A5FA);
    draw_telemetry_card(fb, WX + 266, WY + 142, 236, 28, "SHA-256", sha_val, sha_col);

    // 4 System Capability Badges (live MMU ON / EL1 badge)
    let mut mmu_badge = FixedBuf::<16>::new();
    if info.mmu_enabled {
        let _ = write!(mmu_badge, "[MMU ON EL{}]", info.el);
    } else {
        let _ = write!(mmu_badge, "[ARM64 EL{}]", info.el);
    }

    draw_badge(fb, WX + 18, WY + 182, 132, 22, "[VirtIO-GPU 2D]", 0x0C3C5E, 0x7DD3FC);
    draw_badge(
        fb,
        WX + 156,
        WY + 182,
        112,
        22,
        mmu_badge.as_str(),
        if info.mmu_enabled { 0x134E4A } else { 0x2E1D5B },
        if info.mmu_enabled { 0x5EEAD4 } else { 0xC4B5FD },
    );
    draw_badge(
        fb,
        WX + 274,
        WY + 182,
        112,
        22,
        if info.sha256_ok { "[SHA-256 OK]" } else { "[SHA-256 ER]" },
        if info.sha256_ok { 0x0B3D2E } else { 0x4C1124 },
        if info.sha256_ok { 0x6EE7B7 } else { 0xFDA4AF },
    );
    draw_badge(fb, WX + 392, WY + 182, 110, 22, "[PSCI Power]", 0x452A0B, 0xFCD34D);

    // Live Hardware, Heap & VFS Bar Widgets (y = WY+216..WY+294)
    let heap_pct = if info.heap_total_kib > 0 {
        let raw = (info.heap_used_kib.saturating_mul(100)) / info.heap_total_kib;
        if info.heap_used_kib > 0 && raw == 0 {
            1
        } else {
            raw.min(100)
        }
    } else {
        0
    };
    let virtio_pct = ((info.virtio_active.saturating_mul(100)) / 4).min(100);
    let vfs_pct = ((info.vfs_files.saturating_mul(100)) / 16).min(100);
    let mmu_gpu_pct = (if info.mmu_enabled { 50 } else { 0 })
        + (if info.gpu_res.0 > 0 && info.gpu_res.1 > 0 { 50 } else { 0 });

    let mut virtio_bar_txt = FixedBuf::<16>::new();
    let _ = write!(virtio_bar_txt, "{}/4 {}%", info.virtio_active, virtio_pct);

    let mut heap_lbl = FixedBuf::<20>::new();
    let _ = write!(heap_lbl, "Heap {}/{}K", info.heap_used_kib, info.heap_total_kib);
    let mut heap_pct_txt = FixedBuf::<8>::new();
    let _ = write!(heap_pct_txt, "{}%", heap_pct);

    let mut vfs_pct_txt = FixedBuf::<16>::new();
    let _ = write!(vfs_pct_txt, "{} ({}%)", info.vfs_files, vfs_pct);

    fill_rounded_rect(fb, WX + 18, WY + 216, 236, 78, 10, 0x16213D, 185);
    stroke_rounded_rect(fb, WX + 18, WY + 216, 236, 78, 10, 0xFFFFFF, 38);
    draw_text(fb, WX + 28, WY + 225, "SILICON & VIRTIO BUS", 0x94A3B8, 1);
    draw_meter_bar(
        fb,
        WX + 28,
        WY + 240,
        216,
        cpu_name,
        if info.mmu_enabled { "MMU+2D" } else { "EL1+2D" },
        mmu_gpu_pct,
        0x38BDF8,
        0x6366F1,
    );
    draw_meter_bar(
        fb,
        WX + 28,
        WY + 266,
        216,
        "VirtIO Dev",
        virtio_bar_txt.as_str(),
        virtio_pct,
        0x10B981,
        0x34D399,
    );

    fill_rounded_rect(fb, WX + 266, WY + 216, 236, 78, 10, 0x16213D, 185);
    stroke_rounded_rect(fb, WX + 266, WY + 216, 236, 78, 10, 0xFFFFFF, 38);
    draw_text(fb, WX + 276, WY + 225, "LIVE HEAP & VFS", 0x94A3B8, 1);
    draw_meter_bar(
        fb,
        WX + 276,
        WY + 240,
        216,
        heap_lbl.as_str(),
        heap_pct_txt.as_str(),
        heap_pct,
        0xA855F7,
        0xF472B6,
    );
    draw_meter_bar(
        fb,
        WX + 276,
        WY + 266,
        216,
        "VFS Files",
        vfs_pct_txt.as_str(),
        vfs_pct,
        0xF59E0B,
        0xFBBF24,
    );
}

fn draw_dock_icon_finder(fb: &mut [u32; FB_W * FB_H], x: usize, y: usize) {
    fill_rounded_rect_vgrad(fb, x, y, 38, 38, 10, 0x38BDF8, 0x1D4ED8);
    // Right half light blue panel
    blend_rect(fb, x + 19, y + 4, 15, 30, 0xDBEAFE, 110);
    // Eyes
    fill_rect(fb, x + 11, y + 12, 3, 6, 0x0F172A);
    fill_rect(fb, x + 24, y + 12, 3, 6, 0x0F172A);
    // Nose bridge
    fill_rect(fb, x + 18, y + 10, 2, 12, 0x0F172A);
    fill_rect(fb, x + 16, y + 20, 4, 2, 0x0F172A);
    // Smile arc
    fill_rect(fb, x + 10, y + 26, 3, 2, 0x0F172A);
    fill_rect(fb, x + 13, y + 28, 12, 2, 0x0F172A);
    fill_rect(fb, x + 25, y + 26, 3, 2, 0x0F172A);
}

fn draw_dock_icon_terminal(fb: &mut [u32; FB_W * FB_H], x: usize, y: usize) {
    fill_rounded_rect_vgrad(fb, x, y, 38, 38, 10, 0x26324A, 0x0B1120);
    stroke_rounded_rect(fb, x, y, 38, 38, 10, 0x94A3B8, 110);
    // Crisp ">_" prompt glyph centered inside 38x38 icon
    draw_text(fb, x + 3, y + 11, ">_", 0x4ADE80, 2);
}

fn draw_dock_icon_safari(fb: &mut [u32; FB_W * FB_H], x: usize, y: usize) {
    fill_rounded_rect_vgrad(fb, x, y, 38, 38, 10, 0x22D3EE, 0x0284C7);
    let cx = x + 19;
    let cy = y + 19;
    fill_circle(fb, cx, cy, 13, 0xFFFFFF, 235);
    fill_circle(fb, cx, cy, 11, 0x0369A1, 255);
    // Compass diagonal needle (red NE tip, white SW tail)
    for i in 0..8usize {
        fill_rect(fb, cx + i, cy.saturating_sub(i + 1), 2, 2, 0xEF4444);
        fill_rect(fb, cx.saturating_sub(i + 1), cy + i, 2, 2, 0xF8FAFC);
    }
    fill_circle(fb, cx, cy, 2, 0xFFFFFF, 255);
}

fn draw_dock_icon_photos(fb: &mut [u32; FB_W * FB_H], x: usize, y: usize) {
    fill_rounded_rect_vgrad(fb, x, y, 38, 38, 10, 0xFBBF24, 0xEA580C);
    let cx = x + 19;
    let cy = y + 19;
    // 4-petal aperture emblem
    fill_circle(fb, cx, cy - 7, 5, 0xFEF08A, 240);
    fill_circle(fb, cx + 7, cy, 5, 0xFB7185, 240);
    fill_circle(fb, cx, cy + 7, 5, 0x38BDF8, 240);
    fill_circle(fb, cx - 7, cy, 5, 0x4ADE80, 240);
    fill_circle(fb, cx, cy, 4, 0xFFFFFF, 255);
}

fn draw_dock_icon_music(fb: &mut [u32; FB_W * FB_H], x: usize, y: usize) {
    fill_rounded_rect_vgrad(fb, x, y, 38, 38, 10, 0xFB7185, 0xBE123C);
    // Slanted top beam
    for dx in 0..14usize {
        let by = y + 11 - (dx / 5);
        fill_rect(fb, x + 14 + dx, by, 2, 4, 0xFFFFFF);
    }
    // Two stems
    fill_rect(fb, x + 14, y + 11, 3, 15, 0xFFFFFF);
    fill_rect(fb, x + 25, y + 9, 3, 15, 0xFFFFFF);
    // Two note heads
    fill_circle(fb, x + 13, y + 26, 4, 0xFFFFFF, 255);
    fill_circle(fb, x + 24, y + 24, 4, 0xFFFFFF, 255);
}

fn draw_dock_icon_settings(fb: &mut [u32; FB_W * FB_H], x: usize, y: usize) {
    fill_rounded_rect_vgrad(fb, x, y, 38, 38, 10, 0x94A3B8, 0x334155);
    let cx = x + 19;
    let cy = y + 19;
    // Gear teeth (N, S, E, W + diagonals)
    fill_rect(fb, cx - 2, cy - 13, 4, 26, 0xE2E8F0);
    fill_rect(fb, cx - 13, cy - 2, 26, 4, 0xE2E8F0);
    for d in -9isize..=9 {
        put_px(fb, (cx as isize + d) as usize, (cy as isize + d) as usize, 0xE2E8F0);
        put_px(fb, (cx as isize + d + 1) as usize, (cy as isize + d) as usize, 0xE2E8F0);
        put_px(fb, (cx as isize + d) as usize, (cy as isize - d) as usize, 0xE2E8F0);
        put_px(fb, (cx as isize + d + 1) as usize, (cy as isize - d) as usize, 0xE2E8F0);
    }
    fill_circle(fb, cx, cy, 9, 0xE2E8F0, 255);
    fill_circle(fb, cx, cy, 4, 0x334155, 255);
}

fn draw_dock(fb: &mut [u32; FB_W * FB_H]) {
    const DW: usize = 340;
    const DH: usize = 52;
    const DX: usize = (FB_W - DW) / 2; // 150
    const DY: usize = FB_H - DH - 14; // 414

    // Softer frosted glass dock pill with subtle hairline rim
    fill_rounded_rect(fb, DX + 1, DY + 5, DW, DH, 18, 0x03060E, 78);
    fill_rounded_rect(fb, DX, DY, DW, DH, 18, 0x17203C, 152);
    stroke_rounded_rect(fb, DX, DY, DW, DH, 18, 0xFFFFFF, 42);

    let ix0 = DX + 21; // 171 -> 6 icons * 38 + 5 * 14 = 298px centered in 340px
    let iy = DY + 6; // 420

    draw_dock_icon_finder(fb, ix0, iy);
    draw_dock_icon_terminal(fb, ix0 + 52, iy);
    draw_dock_icon_safari(fb, ix0 + 104, iy);
    draw_dock_icon_photos(fb, ix0 + 156, iy);
    draw_dock_icon_music(fb, ix0 + 208, iy);
    draw_dock_icon_settings(fb, ix0 + 260, iy);

    // Running-app indicator pills cleanly inside dock bottom margin
    fill_rect(fb, ix0 + 17, DY + DH - 5, 4, 2, 0xE2E8F0);
    fill_rect(fb, ix0 + 52 + 17, DY + DH - 5, 4, 2, 0x4ADE80);
}

/// Renders the complete Sequoia/iPadOS ARM64 graphical desktop into `fb` (`640x480` `B8G8R8X8`).
pub fn render_desktop(fb: &mut [u32; 640 * 480], info: &DesktopTelemetry) {
    draw_wallpaper(fb);
    draw_status_bar(fb, info);
    draw_hero_window(fb, info);
    draw_dock(fb);
}
