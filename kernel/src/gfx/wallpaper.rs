use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::arch::asm;
use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicBool, Ordering};

use crate::arch::cpu;
use crate::fs;
use crate::gfx::color::Color;
use crate::gfx::fb::Framebuffer;
use crate::gfx::png;
use crate::net::tcp;
use crate::serial_println;

pub const MAX_IMG_W: usize = 512;
pub const MAX_IMG_H: usize = 384;
pub const PRESET_W: usize = 240;
pub const PRESET_H: usize = 150;

pub const PRESETS: [&str; 6] = ["sequoia", "sonoma", "aurora", "ocean", "cupertino", "gradient"];

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum WallpaperFit {
    Cover,
    Stretch,
    Tile,
}

impl WallpaperFit {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Cover => "cover",
            Self::Stretch => "stretch",
            Self::Tile => "tile",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Cover => "Cover",
            Self::Stretch => "Stretch",
            Self::Tile => "Tile",
        }
    }

    pub const fn as_u8(self) -> u8 {
        match self {
            Self::Cover => 0,
            Self::Stretch => 1,
            Self::Tile => 2,
        }
    }

    pub const fn next(self) -> Self {
        match self {
            Self::Cover => Self::Stretch,
            Self::Stretch => Self::Tile,
            Self::Tile => Self::Cover,
        }
    }

    pub fn from_str(s: &str) -> Option<Self> {
        match s.trim() {
            "cover" | "fill" => Some(Self::Cover),
            "stretch" => Some(Self::Stretch),
            "tile" | "repeat" => Some(Self::Tile),
            _ => None,
        }
    }
}

#[derive(Clone)]
pub struct WallpaperImage {
    pub width: usize,
    pub height: usize,
    pub pixels: Vec<Color>,
}

#[derive(Clone)]
pub struct WallpaperInfo {
    pub source: String,
    pub is_image: bool,
    pub width: usize,
    pub height: usize,
    pub fit: WallpaperFit,
}

struct ScreenCache {
    w: usize,
    h: usize,
    fit: WallpaperFit,
    bpp: u16,
    r_shift: u8,
    g_shift: u8,
    b_shift: u8,
    pixels: Vec<u32>,
}

struct WallpaperInner {
    image: Option<WallpaperImage>,
    source: String,
    fit: WallpaperFit,
    cache: Option<ScreenCache>,
}

struct WallLock {
    locked: AtomicBool,
    inner: UnsafeCell<Option<WallpaperInner>>,
}

unsafe impl Sync for WallLock {}

static WALL: WallLock = WallLock {
    locked: AtomicBool::new(false),
    inner: UnsafeCell::new(None),
};

struct IrqGuard<'a> {
    lock: &'a WallLock,
    saved_if: bool,
}

impl<'a> IrqGuard<'a> {
    fn acquire(lock: &'a WallLock) -> Self {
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
    fn state_mut(&mut self) -> &mut WallpaperInner {
        unsafe {
            let slot = &mut *self.lock.inner.get();
            slot.get_or_insert_with(|| WallpaperInner {
                image: None,
                source: String::from("gradient"),
                fit: WallpaperFit::Cover,
                cache: None,
            })
        }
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

#[inline]
fn lerp_col(a: Color, b: Color, num: usize, den: usize) -> Color {
    if den == 0 {
        return a;
    }
    let ch = |c0: u8, c1: u8| -> u8 {
        let a64 = c0 as i64;
        let b64 = c1 as i64;
        (a64 + ((b64 - a64) * (num as i64)) / (den as i64)).clamp(0, 255) as u8
    };
    Color::rgb(ch(a.r, b.r), ch(a.g, b.g), ch(a.b, b.b))
}

#[inline]
fn triangle_wave(x: usize, period: usize) -> usize {
    if period == 0 {
        return 0;
    }
    let half = (period / 2).max(1);
    let m = x % period;
    if m < half {
        m
    } else {
        period - m
    }
}

#[inline]
fn smooth_ridge(x: usize, base: usize, p1: usize, ph1: usize, a1: usize, p2: usize, ph2: usize, a2: usize) -> usize {
    let w1 = (triangle_wave(x + ph1, p1) * a1) / (p1 / 2).max(1);
    let w2 = (triangle_wave(x + ph2, p2) * a2) / (p2 / 2).max(1);
    base + w1 + w2
}

fn generate_sequoia_image() -> WallpaperImage {
    let w = PRESET_W;
    let h = PRESET_H;
    let mut pixels = Vec::with_capacity(w * h);
    let sun_x = (w * 64) / 100;
    let sun_y = (h * 41) / 100;

    for y in 0..h {
        for x in 0..w {
            // Rich 4-stop macOS Sequoia twilight sky
            let sky = if y < 44 {
                lerp_col(Color::rgb(20, 24, 62), Color::rgb(82, 46, 108), y, 44)
            } else if y < 80 {
                lerp_col(Color::rgb(82, 46, 108), Color::rgb(186, 86, 104), y - 44, 36)
            } else if y < 112 {
                lerp_col(Color::rgb(186, 86, 104), Color::rgb(244, 152, 84), y - 80, 32)
            } else {
                lerp_col(Color::rgb(244, 152, 84), Color::rgb(252, 206, 128), y - 112, h - 112)
            };

            // Warm atmospheric solar glow
            let dx = x.abs_diff(sun_x);
            let dy = y.abs_diff(sun_y);
            let dist2 = dx * dx + dy * dy * 2;
            let mut c = if dist2 < 420 {
                lerp_col(Color::rgb(255, 242, 194), Color::rgb(255, 214, 134), dist2, 420)
            } else if dist2 < 4800 {
                lerp_col(Color::rgb(252, 174, 102), sky, dist2 - 420, 4380)
            } else {
                sky
            };

            // Subtle high wispy dusk clouds
            let cloud_band = y.abs_diff(32 + triangle_wave(x + 18, 92) / 5);
            if cloud_band < 8 && x > 24 && x < w - 20 {
                let cw = ((8 - cloud_band) * 52) / 8;
                c = Color::rgb(242, 178, 168).blend(c, cw as u8);
            }

            // 4 layered Sierra mountain ridges with atmospheric haze
            let r_dist = smooth_ridge(x, 70, 128, 18, 16, 61, 7, 6);
            let r_far = smooth_ridge(x, 84, 104, 48, 18, 49, 21, 7);
            let r_mid = smooth_ridge(x, 100, 86, 12, 16, 43, 33, 6);
            let r_near = smooth_ridge(x, 118, 72, 29, 13, 37, 11, 5);

            if y >= r_near {
                c = lerp_col(Color::rgb(24, 18, 38), Color::rgb(10, 10, 20), y - r_near, (h - r_near).max(1));
            } else if y >= r_mid {
                let d = y - r_mid;
                let base = lerp_col(Color::rgb(46, 30, 66), Color::rgb(26, 20, 44), d, (h - r_mid).max(1));
                let mist = if d < 9 { ((9 - d) * 44) / 9 } else { 0 };
                c = Color::rgb(188, 116, 128).blend(base, mist as u8);
            } else if y >= r_far {
                let d = y - r_far;
                let base = lerp_col(Color::rgb(82, 48, 92), Color::rgb(48, 32, 68), d, (h - r_far).max(1));
                let mist = if d < 10 { ((10 - d) * 56) / 10 } else { 0 };
                c = Color::rgb(226, 142, 124).blend(base, mist as u8);
            } else if y >= r_dist {
                let d = y - r_dist;
                let base = lerp_col(Color::rgb(122, 72, 112), Color::rgb(84, 52, 92), d, (h - r_dist).max(1));
                c = base.blend(c, 220);
            }
            pixels.push(c);
        }
    }
    WallpaperImage { width: w, height: h, pixels }
}

fn generate_sonoma_image() -> WallpaperImage {
    let w = PRESET_W;
    let h = PRESET_H;
    let mut pixels = Vec::with_capacity(w * h);
    for y in 0..h {
        for x in 0..w {
            let sky = if y < 68 {
                lerp_col(Color::rgb(16, 62, 108), Color::rgb(78, 166, 196), y, 68)
            } else {
                lerp_col(Color::rgb(78, 166, 196), Color::rgb(244, 204, 138), y - 68, h - 68)
            };
            let h1 = smooth_ridge(x, 66, 160, 26, 16, 78, 14, 5);
            let h2 = smooth_ridge(x, 86, 136, 84, 18, 64, 32, 6);
            let h3 = smooth_ridge(x, 108, 116, 14, 16, 54, 9, 5);
            let h4 = smooth_ridge(x, 126, 98, 52, 12, 46, 22, 4);

            let c = if y >= h4 {
                lerp_col(Color::rgb(12, 62, 54), Color::rgb(6, 32, 30), y - h4, (h - h4).max(1))
            } else if y >= h3 {
                lerp_col(Color::rgb(22, 92, 74), Color::rgb(12, 56, 48), y - h3, (h - h3).max(1))
            } else if y >= h2 {
                let d = y - h2;
                let base = lerp_col(Color::rgb(42, 128, 98), Color::rgb(24, 88, 70), d, (h - h2).max(1));
                let mist = if d < 9 { ((9 - d) * 52) / 9 } else { 0 };
                Color::rgb(186, 224, 206).blend(base, mist as u8)
            } else if y >= h1 {
                lerp_col(Color::rgb(74, 158, 128), Color::rgb(46, 118, 98), y - h1, (h - h1).max(1))
            } else {
                sky
            };
            pixels.push(c);
        }
    }
    WallpaperImage { width: w, height: h, pixels }
}

fn generate_aurora_image() -> WallpaperImage {
    let w = PRESET_W;
    let h = PRESET_H;
    let mut pixels = Vec::with_capacity(w * h);
    for y in 0..h {
        for x in 0..w {
            let mut c = lerp_col(Color::rgb(6, 10, 24), Color::rgb(16, 30, 58), y, h);

            // Crisp stars in upper night sky
            if y < 92 {
                let hash = ((x as u32).wrapping_mul(374_761_393)
                    ^ (y as u32).wrapping_mul(668_265_263))
                .wrapping_mul(1_274_126_177);
                if (hash & 0x1FF) == 0x7A {
                    c = Color::rgb(230, 242, 255);
                }
            }

            // Dual glowing northern aurora curtains
            let band1 = 36 + triangle_wave(x + y / 2, 112) / 3;
            let dist1 = y.abs_diff(band1);
            if dist1 < 26 {
                let ribbon = lerp_col(Color::rgb(44, 248, 188), Color::rgb(124, 92, 250), x, w);
                let alpha = (((26 - dist1) * 180) / 26) as u8;
                c = ribbon.blend(c, alpha);
            }
            let band2 = 58 + triangle_wave(x + 48 + y / 3, 98) / 3;
            let dist2 = y.abs_diff(band2);
            if dist2 < 18 {
                let ribbon2 = lerp_col(Color::rgb(56, 189, 248), Color::rgb(192, 132, 252), x, w);
                let alpha = (((18 - dist2) * 120) / 18) as u8;
                c = ribbon2.blend(c, alpha);
            }

            // Snow-dusted alpine peaks
            let peak = smooth_ridge(x, 102, 92, 21, 22, 45, 11, 8);
            if y >= peak {
                let d = y - peak;
                c = if d < 4 {
                    lerp_col(Color::rgb(176, 206, 232), Color::rgb(62, 82, 116), d, 4)
                } else {
                    lerp_col(Color::rgb(18, 26, 46), Color::rgb(8, 12, 22), d, (h - peak).max(1))
                };
            }
            pixels.push(c);
        }
    }
    WallpaperImage { width: w, height: h, pixels }
}

fn generate_ocean_image() -> WallpaperImage {
    let w = PRESET_W;
    let h = PRESET_H;
    let mut pixels = Vec::with_capacity(w * h);
    let horizon = 68;
    for y in 0..h {
        for x in 0..w {
            let mut c = if y < horizon {
                lerp_col(Color::rgb(14, 54, 104), Color::rgb(126, 204, 234), y, horizon)
            } else {
                lerp_col(Color::rgb(14, 128, 162), Color::rgb(6, 30, 66), y - horizon, h - horizon)
            };
            if y >= horizon {
                let depth = y - horizon;
                let wave_phase = triangle_wave(x + depth * 3, 62);
                if wave_phase < 5 && (depth % 6 == 0 || depth % 6 == 1) {
                    let a = (((5 - wave_phase) * 120) / 5) as u8;
                    c = Color::rgb(192, 240, 255).blend(c, a);
                }
            }
            pixels.push(c);
        }
    }
    WallpaperImage { width: w, height: h, pixels }
}

fn generate_cupertino_image() -> WallpaperImage {
    let w = PRESET_W;
    let h = PRESET_H;
    let mut pixels = Vec::with_capacity(w * h);
    let sun_x = (w * 72) / 100;
    let sun_y = (h * 30) / 100;

    for y in 0..h {
        for x in 0..w {
            // Iconic macOS Monterey/Cupertino alpine blue-teal to warm sunset gold sky
            let sky = if y < 56 {
                lerp_col(Color::rgb(14, 42, 82), Color::rgb(38, 128, 168), y, 56)
            } else if y < 92 {
                lerp_col(Color::rgb(38, 128, 168), Color::rgb(132, 184, 186), y - 56, 36)
            } else {
                lerp_col(Color::rgb(132, 184, 186), Color::rgb(246, 198, 134), y - 92, h - 92)
            };

            let sun_dx = x.abs_diff(sun_x);
            let sun_dy = y.abs_diff(sun_y);
            let d2 = sun_dx * sun_dx + sun_dy * sun_dy;
            let mut c = if d2 < 240 {
                lerp_col(Color::rgb(255, 246, 206), Color::rgb(255, 224, 152), d2, 240)
            } else if d2 < 3600 {
                lerp_col(Color::rgb(252, 206, 136), sky, d2 - 240, 3360)
            } else {
                sky
            };

            // Soft horizon glow ribbon
            let ridge0 = smooth_ridge(x, 68, 148, 30, 14, 72, 9, 5);
            let ridge1 = smooth_ridge(x, 82, 120, 16, 16, 58, 24, 6);
            let ridge2 = smooth_ridge(x, 100, 96, 44, 18, 48, 13, 6);
            let ridge3 = smooth_ridge(x, 118, 82, 9, 14, 40, 29, 5);

            if y >= ridge3 {
                c = lerp_col(Color::rgb(12, 54, 52), Color::rgb(6, 24, 30), y - ridge3, (h - ridge3).max(1));
            } else if y >= ridge2 {
                let d = y - ridge2;
                let base = lerp_col(Color::rgb(22, 88, 86), Color::rgb(12, 52, 56), d, (h - ridge2).max(1));
                let mist = if d < 9 { ((9 - d) * 48) / 9 } else { 0 };
                c = Color::rgb(176, 220, 212).blend(base, mist as u8);
            } else if y >= ridge1 {
                let d = y - ridge1;
                let base = lerp_col(Color::rgb(42, 126, 118), Color::rgb(24, 82, 84), d, (h - ridge1).max(1));
                let mist = if d < 10 { ((10 - d) * 58) / 10 } else { 0 };
                c = Color::rgb(232, 216, 182).blend(base, mist as u8);
            } else if y >= ridge0 {
                let d = y - ridge0;
                let base = lerp_col(Color::rgb(78, 152, 148), Color::rgb(48, 112, 116), d, (h - ridge0).max(1));
                c = base.blend(c, 210);
            }
            pixels.push(c);
        }
    }
    WallpaperImage { width: w, height: h, pixels }
}

/// Encodes RGB `Color` pixels into a standard uncompressed 24-bit Windows BMP buffer.
pub fn encode_bmp_24(w: usize, h: usize, pixels: &[Color]) -> Vec<u8> {
    let row_raw = w * 3;
    let pad = (4 - (row_raw % 4)) % 4;
    let row_stride = row_raw + pad;
    let pixel_bytes = row_stride * h;
    let file_size = 54 + pixel_bytes;

    let mut out = Vec::with_capacity(file_size);
    // BITMAPFILEHEADER (14 bytes)
    out.extend_from_slice(b"BM");
    out.extend_from_slice(&(file_size as u32).to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&54u32.to_le_bytes());
    // BITMAPINFOHEADER (40 bytes)
    out.extend_from_slice(&40u32.to_le_bytes());
    out.extend_from_slice(&(w as i32).to_le_bytes());
    out.extend_from_slice(&(h as i32).to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&24u16.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&(pixel_bytes as u32).to_le_bytes());
    out.extend_from_slice(&2835i32.to_le_bytes());
    out.extend_from_slice(&2835i32.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());

    for y in (0..h).rev() {
        let base = y * w;
        for x in 0..w {
            let c = pixels[base + x];
            out.push(c.b);
            out.push(c.g);
            out.push(c.r);
        }
        for _ in 0..pad {
            out.push(0);
        }
    }
    out
}

#[inline]
fn read_u16_le(b: &[u8], off: usize) -> u16 {
    u16::from_le_bytes([b[off], b[off + 1]])
}

#[inline]
fn read_u32_le(b: &[u8], off: usize) -> u32 {
    u32::from_le_bytes([b[off], b[off + 1], b[off + 2], b[off + 3]])
}

#[inline]
fn read_i32_le(b: &[u8], off: usize) -> i32 {
    i32::from_le_bytes([b[off], b[off + 1], b[off + 2], b[off + 3]])
}

fn decode_bmp(bytes: &[u8]) -> Result<WallpaperImage, &'static str> {
    if bytes.len() < 54 || &bytes[0..2] != b"BM" {
        return Err("Invalid BMP header");
    }
    let data_off = read_u32_le(bytes, 10) as usize;
    let info_size = read_u32_le(bytes, 14) as usize;
    if info_size < 40 || data_off < 14 || data_off >= bytes.len() {
        return Err("Unsupported BMP header");
    }
    let raw_w = read_i32_le(bytes, 18);
    let raw_h = read_i32_le(bytes, 22);
    let planes = read_u16_le(bytes, 26);
    let bpp = read_u16_le(bytes, 28);
    let comp = read_u32_le(bytes, 30);

    if raw_w <= 0 || raw_h == 0 || planes != 1 || (bpp != 24 && bpp != 32) || comp != 0 {
        return Err("BMP must be uncompressed 24-bit or 32-bit RGB");
    }
    let src_w = raw_w as usize;
    let top_down = raw_h < 0;
    let src_h = raw_h.unsigned_abs() as usize;
    if src_w > 4096 || src_h > 4096 {
        return Err("BMP dimensions exceed 4096px limit");
    }

    let bytes_pp = (bpp / 8) as usize;
    let stride = if bpp == 24 {
        (src_w * 3 + 3) & !3
    } else {
        src_w * 4
    };
    let needed = data_off
        .checked_add(stride.checked_mul(src_h).ok_or("BMP size overflow")?)
        .ok_or("BMP offset overflow")?;
    if bytes.len() < needed {
        return Err("Truncated BMP pixel payload");
    }

    let step_x = ((src_w + MAX_IMG_W - 1) / MAX_IMG_W).max(1);
    let step_y = ((src_h + MAX_IMG_H - 1) / MAX_IMG_H).max(1);
    let step = step_x.max(step_y);
    let out_w = (src_w / step).max(1);
    let out_h = (src_h / step).max(1);

    let mut pixels = Vec::with_capacity(out_w * out_h);
    for oy in 0..out_h {
        let sy = (oy * step).min(src_h - 1);
        let file_row = if top_down { sy } else { src_h - 1 - sy };
        let row_off = data_off + file_row * stride;
        for ox in 0..out_w {
            let sx = (ox * step).min(src_w - 1);
            let px_off = row_off + sx * bytes_pp;
            let b = bytes[px_off];
            let g = bytes[px_off + 1];
            let r = bytes[px_off + 2];
            pixels.push(Color::rgb(r, g, b));
        }
    }

    Ok(WallpaperImage {
        width: out_w,
        height: out_h,
        pixels,
    })
}

fn decode_ppm(bytes: &[u8]) -> Result<WallpaperImage, &'static str> {
    let mut pos = 0usize;
    let n = bytes.len();

    let next_token = |p: &mut usize| -> Option<&str> {
        while *p < n {
            let b = bytes[*p];
            if matches!(b, b' ' | b'\t' | b'\r' | b'\n') {
                *p += 1;
            } else if b == b'#' {
                while *p < n && bytes[*p] != b'\n' {
                    *p += 1;
                }
            } else {
                break;
            }
        }
        let start = *p;
        while *p < n && !matches!(bytes[*p], b' ' | b'\t' | b'\r' | b'\n' | b'#') {
            *p += 1;
        }
        if start == *p {
            None
        } else {
            core::str::from_utf8(&bytes[start..*p]).ok()
        }
    };

    if next_token(&mut pos) != Some("P6") {
        return Err("Only binary P6 PPM images are supported");
    }
    let src_w = next_token(&mut pos)
        .and_then(|s| s.parse::<usize>().ok())
        .ok_or("Invalid PPM width")?;
    let src_h = next_token(&mut pos)
        .and_then(|s| s.parse::<usize>().ok())
        .ok_or("Invalid PPM height")?;
    let maxval = next_token(&mut pos)
        .and_then(|s| s.parse::<usize>().ok())
        .ok_or("Invalid PPM maxval")?;

    if pos < n && matches!(bytes[pos], b' ' | b'\t' | b'\r' | b'\n') {
        pos += 1;
    }
    if src_w == 0 || src_h == 0 || src_w > 4096 || src_h > 4096 || maxval == 0 || maxval > 255 {
        return Err("Unsupported PPM geometry or maxval > 255");
    }

    let needed = pos
        .checked_add(
            src_w
                .checked_mul(src_h)
                .ok_or("PPM size overflow")?
                .checked_mul(3)
                .ok_or("PPM size overflow")?,
        )
        .ok_or("PPM size overflow")?;
    if bytes.len() < needed {
        return Err("Truncated PPM pixel payload");
    }

    let step = ((src_w + MAX_IMG_W - 1) / MAX_IMG_W)
        .max((src_h + MAX_IMG_H - 1) / MAX_IMG_H)
        .max(1);
    let out_w = (src_w / step).max(1);
    let out_h = (src_h / step).max(1);

    let mut pixels = Vec::with_capacity(out_w * out_h);
    for oy in 0..out_h {
        let sy = (oy * step).min(src_h - 1);
        for ox in 0..out_w {
            let sx = (ox * step).min(src_w - 1);
            let p = pos + (sy * src_w + sx) * 3;
            let scale = |v: u8| -> u8 {
                if maxval == 255 {
                    v
                } else {
                    (((v as usize) * 255) / maxval).min(255) as u8
                }
            };
            pixels.push(Color::rgb(scale(bytes[p]), scale(bytes[p + 1]), scale(bytes[p + 2])));
        }
    }

    Ok(WallpaperImage {
        width: out_w,
        height: out_h,
        pixels,
    })
}

/// Decodes an uncompressed 24/32-bit BMP, binary P6 PPM, or 8-bit PNG image buffer.
pub fn decode_image(bytes: &[u8]) -> Result<WallpaperImage, &'static str> {
    if bytes.len() >= 8 && &bytes[0..8] == b"\x89PNG\r\n\x1a\n" {
        png::decode_png(bytes)
    } else if bytes.len() >= 2 && &bytes[0..2] == b"BM" {
        decode_bmp(bytes)
    } else if bytes.len() >= 2 && &bytes[0..2] == b"P6" {
        decode_ppm(bytes)
    } else {
        Err("Unsupported image format (use PNG, 24/32-bit BMP, or P6 PPM)")
    }
}

/// Returns `true` when `path` ends with `.png`, `.bmp`, or `.ppm` (case-insensitive).
pub fn is_image_path(path: &str) -> bool {
    let lower = path.trim().to_ascii_lowercase();
    lower.ends_with(".png") || lower.ends_with(".bmp") || lower.ends_with(".ppm")
}

fn resolve_preset_or_path(raw: &str) -> Option<String> {
    let mut t = raw.trim();
    t = t.strip_prefix('\'').unwrap_or(t);
    t = t.strip_suffix('\'').unwrap_or(t);
    t = t.strip_prefix('"').unwrap_or(t);
    t = t.strip_suffix('"').unwrap_or(t);
    t = t.strip_prefix("file://").unwrap_or(t);
    if t.is_empty() {
        return None;
    }
    let low = t.to_ascii_lowercase();
    match low.as_str() {
        "gradient" | "none" | "off" => Some(String::from("gradient")),
        "sequoia" => Some(String::from("home/wmos/Pictures/sequoia.bmp")),
        "sonoma" => Some(String::from("home/wmos/Pictures/sonoma.bmp")),
        "aurora" => Some(String::from("home/wmos/Pictures/aurora.bmp")),
        "ocean" => Some(String::from("home/wmos/Pictures/ocean.bmp")),
        "cupertino" => Some(String::from("home/wmos/Pictures/cupertino.png")),
        "paint" => Some(String::from("home/wmos/Pictures/paint.bmp")),
        "paint.png" => Some(String::from("home/wmos/Pictures/paint.png")),
        _ => Some(String::from(t.trim_start_matches('/'))),
    }
}

fn save_wall_cfg(source: &str, fit: WallpaperFit) {
    if !fs::is_disk_mounted() || fs::is_disk_readonly() {
        return;
    }
    let payload = format!("{}\n{}\n", source, fit.as_str());
    let _ = fs::write("/disk/wall.cfg", payload.as_bytes());
}

fn apply_resolved(resolved: &str, persist: bool) -> Result<WallpaperInfo, &'static str> {
    if resolved == "gradient" {
        let info = {
            let mut g = IrqGuard::acquire(&WALL);
            let st = g.state_mut();
            st.image = None;
            st.cache = None;
            st.source = String::from("gradient");
            WallpaperInfo {
                source: st.source.clone(),
                is_image: false,
                width: 0,
                height: 0,
                fit: st.fit,
            }
        };
        if persist {
            save_wall_cfg(&info.source, info.fit);
        }
        return Ok(info);
    }

    let bytes = fs::read(resolved).ok_or("Wallpaper file not found")?;
    let img = decode_image(&bytes)?;
    let w = img.width;
    let h = img.height;
    let info = {
        let mut g = IrqGuard::acquire(&WALL);
        let st = g.state_mut();
        st.image = Some(img);
        st.cache = None;
        st.source = String::from(resolved);
        WallpaperInfo {
            source: st.source.clone(),
            is_image: true,
            width: w,
            height: h,
            fit: st.fit,
        }
    };
    if persist {
        save_wall_cfg(&info.source, info.fit);
    }
    Ok(info)
}

/// Seeds built-in macOS-inspired `.bmp`/`.png` wallpapers (plus Linux/macOS standard paths) and restores `/disk/wall.cfg`.
pub fn init() {
    let presets: [(&str, fn() -> WallpaperImage); 4] = [
        ("home/wmos/Pictures/sequoia.bmp", generate_sequoia_image),
        ("home/wmos/Pictures/sonoma.bmp", generate_sonoma_image),
        ("home/wmos/Pictures/aurora.bmp", generate_aurora_image),
        ("home/wmos/Pictures/ocean.bmp", generate_ocean_image),
    ];
    for (path, gen_fn) in presets {
        let img = gen_fn();
        let bmp = encode_bmp_24(img.width, img.height, &img.pixels);
        let _ = fs::write(path, &bmp);
    }

    let cup = generate_cupertino_image();
    let cup_png = png::encode_png_rgb(cup.width, cup.height, &cup.pixels);
    let _ = fs::write("home/wmos/Pictures/cupertino.png", &cup_png);
    let _ = fs::write("System/Library/Desktop Pictures/Sequoia.png", &cup_png);
    let _ = fs::write("usr/share/backgrounds/wmos-linux.png", &cup_png);

    let mut cfg_src = String::from("home/wmos/Pictures/sequoia.bmp");
    let mut cfg_fit = WallpaperFit::Cover;
    if let Some(cfg) = fs::read_to_string("/disk/wall.cfg") {
        let mut lines = cfg.lines();
        if let Some(l1) = lines.next() {
            if let Some(res) = resolve_preset_or_path(l1) {
                cfg_src = res;
            }
        }
        if let Some(l2) = lines.next() {
            if let Some(f) = WallpaperFit::from_str(l2) {
                cfg_fit = f;
            }
        }
    }

    {
        let mut g = IrqGuard::acquire(&WALL);
        g.state_mut().fit = cfg_fit;
    }

    if apply_resolved(&cfg_src, false).is_err() {
        let _ = apply_resolved("home/wmos/Pictures/sequoia.bmp", false);
    }

    let cur = info();
    if cur.is_image {
        serial_println!(
            "[wmos] wallpaper ok source={} ({}x{})",
            cur.source,
            cur.width,
            cur.height
        );
    } else {
        serial_println!("[wmos] wallpaper ok source=gradient");
    }
}

/// Sets the active desktop wallpaper from a preset alias or file path and persists `/disk/wall.cfg`.
pub fn set_from_path(path_or_preset: &str) -> Result<WallpaperInfo, &'static str> {
    let resolved = resolve_preset_or_path(path_or_preset).ok_or("Missing wallpaper path")?;
    let cur = apply_resolved(&resolved, true)?;
    if cur.is_image {
        serial_println!(
            "[wmos] wallpaper set {} ({}x{})",
            cur.source,
            cur.width,
            cur.height
        );
    } else {
        serial_println!("[wmos] wallpaper set gradient");
    }
    Ok(cur)
}

/// Downloads a `.bmp` or `.ppm` wallpaper over HTTP, saves it locally, and sets it as desktop background.
pub fn set_from_http(
    ip: [u8; 4],
    port: u16,
    url_path: &str,
    dest_opt: Option<&str>,
) -> Result<WallpaperInfo, &'static str> {
    let bytes = tcp::http_get_body(ip, port, url_path)?;
    let _ = decode_image(&bytes)?;
    let dest = dest_opt
        .map(|s| s.trim().trim_start_matches('/'))
        .filter(|s| !s.is_empty())
        .unwrap_or("home/wmos/Pictures/webwall.bmp");
    fs::write(dest, &bytes)?;
    set_from_path(dest)
}

/// Changes wallpaper scaling mode (`Cover` / `Stretch` / `Tile`) and persists `/disk/wall.cfg`.
pub fn set_fit(fit: WallpaperFit) {
    let source = {
        let mut g = IrqGuard::acquire(&WALL);
        let st = g.state_mut();
        st.fit = fit;
        st.cache = None;
        st.source.clone()
    };
    save_wall_cfg(&source, fit);
    serial_println!("[wmos] wallpaper fit={}", fit.as_str());
}

/// Cycles to the next built-in wallpaper preset (`sequoia` -> `sonoma` -> `aurora` -> `ocean` -> `cupertino` -> `gradient`).
pub fn cycle_preset() -> WallpaperInfo {
    let cur = info();
    let idx = if !cur.is_image || cur.source == "gradient" {
        5usize
    } else if cur.source.ends_with("sequoia.bmp") {
        0
    } else if cur.source.ends_with("sonoma.bmp") {
        1
    } else if cur.source.ends_with("aurora.bmp") {
        2
    } else if cur.source.ends_with("ocean.bmp") {
        3
    } else if cur.source.ends_with("cupertino.png") {
        4
    } else {
        5
    };
    let next_name = PRESETS[(idx + 1) % PRESETS.len()];
    set_from_path(next_name).unwrap_or(cur)
}

/// Returns a metadata snapshot of the current desktop wallpaper.
pub fn info() -> WallpaperInfo {
    let mut g = IrqGuard::acquire(&WALL);
    let st = g.state_mut();
    let (w, h, is_img) = match st.image {
        Some(ref img) => (img.width, img.height, true),
        None => (0, 0, false),
    };
    WallpaperInfo {
        source: st.source.clone(),
        is_image: is_img,
        width: w,
        height: h,
        fit: st.fit,
    }
}

/// Lists available `.bmp` and `.ppm` image files in RAMFS and mounted `/disk/`.
pub fn list_available() -> Vec<String> {
    let mut out = Vec::new();
    for e in fs::list() {
        if is_image_path(&e.name) {
            out.push(e.name);
        }
    }
    for e in fs::list_disk() {
        if is_image_path(&e.name) {
            out.push(e.name);
        }
    }
    out
}

fn ensure_screen_cache<'a>(
    st: &'a mut WallpaperInner,
    fb: &Framebuffer,
    w: usize,
    h: usize,
) -> Option<&'a ScreenCache> {
    let img = st.image.as_ref()?;
    let fi = fb.info();
    let valid = st.cache.as_ref().map_or(false, |c| {
        c.w == w
            && c.h == h
            && c.fit == st.fit
            && c.bpp == fi.bpp
            && c.r_shift == fi.red_mask_shift
            && c.g_shift == fi.green_mask_shift
            && c.b_shift == fi.blue_mask_shift
            && c.pixels.len() == w.saturating_mul(h)
    });
    if !valid {
        let pixels = fb.pack_bilinear_rgb_image(
            w,
            h,
            img.width,
            img.height,
            &img.pixels,
            st.fit.as_u8(),
        );
        st.cache = Some(ScreenCache {
            w,
            h,
            fit: st.fit,
            bpp: fi.bpp,
            r_shift: fi.red_mask_shift,
            g_shift: fi.green_mask_shift,
            b_shift: fi.blue_mask_shift,
            pixels,
        });
    }
    st.cache.as_ref()
}

/// Draws the active bilinear-upscaled wallpaper into `(x, y, w, h)` using the screen cache.
pub fn render_to(fb: &mut Framebuffer, x: usize, y: usize, w: usize, h: usize) -> bool {
    let mut g = IrqGuard::acquire(&WALL);
    let st = g.state_mut();
    let Some(cache) = ensure_screen_cache(st, fb, w, h) else {
        return false;
    };
    fb.blit_raw_rect(x, y, cache.w, cache.h, 0, 0, w, h, &cache.pixels);
    true
}

/// Restores a clean sub-rectangle `(rx, ry, rw, rh)` from the cached full-screen wallpaper.
pub fn render_subrect(
    fb: &mut Framebuffer,
    full_w: usize,
    full_h: usize,
    rx: usize,
    ry: usize,
    rw: usize,
    rh: usize,
) -> bool {
    let mut g = IrqGuard::acquire(&WALL);
    let st = g.state_mut();
    let Some(cache) = ensure_screen_cache(st, fb, full_w, full_h) else {
        return false;
    };
    fb.blit_raw_rect(rx, ry, cache.w, cache.h, rx, ry, rw, rh, &cache.pixels);
    true
}

/// Draws a miniature bilinear preview thumbnail of the active wallpaper into `(dx, dy, dw, dh)`.
pub fn render_thumbnail(fb: &mut Framebuffer, dx: usize, dy: usize, dw: usize, dh: usize) -> bool {
    let mut g = IrqGuard::acquire(&WALL);
    let st = g.state_mut();
    let Some(ref img) = st.image else {
        return false;
    };
    fb.blit_rgb_thumbnail(dx, dy, dw, dh, img.width, img.height, &img.pixels);
    true
}
