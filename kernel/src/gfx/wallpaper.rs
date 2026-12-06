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
pub const PRESET_W: usize = 160;
pub const PRESET_H: usize = 100;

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

struct WallpaperInner {
    image: Option<WallpaperImage>,
    source: String,
    fit: WallpaperFit,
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

fn generate_sequoia_image() -> WallpaperImage {
    let w = PRESET_W;
    let h = PRESET_H;
    let mut pixels = Vec::with_capacity(w * h);
    let sun_x = (w * 64) / 100;
    let sun_y = (h * 42) / 100;

    for y in 0..h {
        for x in 0..w {
            // 3-stop warm twilight sky
            let sky = if y < 44 {
                lerp_col(Color::rgb(26, 29, 72), Color::rgb(132, 62, 114), y, 44)
            } else if y < 74 {
                lerp_col(Color::rgb(132, 62, 114), Color::rgb(232, 134, 72), y - 44, 30)
            } else {
                lerp_col(Color::rgb(232, 134, 72), Color::rgb(245, 190, 108), y - 74, h - 74)
            };

            // Warm glow around low sun
            let dx = x.abs_diff(sun_x);
            let dy = y.abs_diff(sun_y);
            let dist2 = dx * dx + dy * dy * 2;
            let mut c = if dist2 < 260 {
                Color::rgb(255, 224, 152)
            } else if dist2 < 1400 {
                lerp_col(Color::rgb(252, 178, 96), sky, dist2 - 260, 1140)
            } else {
                sky
            };

            // Far purple ridge + mid indigo forest ridge + dark redwood foreground
            let r_far = 50 + triangle_wave(x + 12, 74) / 3 + triangle_wave(x * 2, 41) / 5;
            let r_mid = 64 + triangle_wave(x + 35, 58) / 2;
            let r_near = 78 + triangle_wave(x * 3 + 9, 44) / 3;

            if y >= r_near {
                c = lerp_col(Color::rgb(24, 18, 36), Color::rgb(12, 10, 22), y - r_near, h - r_near);
            } else if y >= r_mid {
                c = lerp_col(Color::rgb(52, 32, 68), Color::rgb(30, 22, 46), y - r_mid, h - r_mid);
            } else if y >= r_far {
                c = lerp_col(Color::rgb(96, 54, 92), Color::rgb(58, 36, 72), y - r_far, h - r_far);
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
            let sky = if y < 50 {
                lerp_col(Color::rgb(18, 58, 94), Color::rgb(68, 152, 176), y, 50)
            } else {
                lerp_col(Color::rgb(68, 152, 176), Color::rgb(236, 188, 120), y - 50, h - 50)
            };
            let h1 = 44 + (triangle_wave(x + 20, 120) * 14) / 60;
            let h2 = 60 + (triangle_wave(x + 80, 100) * 16) / 50;
            let h3 = 76 + (triangle_wave(x + 5, 90) * 12) / 45;
            let c = if y >= h3 {
                lerp_col(Color::rgb(16, 74, 62), Color::rgb(10, 44, 40), y - h3, h - h3)
            } else if y >= h2 {
                lerp_col(Color::rgb(34, 118, 92), Color::rgb(18, 82, 66), y - h2, h - h2)
            } else if y >= h1 {
                lerp_col(Color::rgb(62, 146, 118), Color::rgb(36, 108, 92), y - h1, h - h1)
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
            let mut c = lerp_col(Color::rgb(6, 10, 24), Color::rgb(16, 28, 56), y, h);

            // Crisp stars in upper night sky
            if y < 62 {
                let hash = ((x as u32).wrapping_mul(374_761_393)
                    ^ (y as u32).wrapping_mul(668_265_263))
                .wrapping_mul(1_274_126_177);
                if (hash & 0xFF) == 0x7A {
                    c = Color::rgb(225, 238, 255);
                }
            }

            // Diagonal aurora ribbons
            let band_center = 26 + triangle_wave(x + y / 2, 76) / 2;
            let band_dist = y.abs_diff(band_center);
            if band_dist < 18 {
                let ribbon_col = lerp_col(
                    Color::rgb(52, 245, 186),
                    Color::rgb(124, 92, 246),
                    x,
                    w,
                );
                c = lerp_col(ribbon_col, c, band_dist, 18);
            }

            // Dark arctic peaks
            let peak = 68 + triangle_wave(x * 2 + 17, 64) / 2;
            if y >= peak {
                let snow = y.saturating_sub(peak) < 3;
                c = if snow {
                    Color::rgb(148, 178, 206)
                } else {
                    lerp_col(Color::rgb(18, 26, 44), Color::rgb(8, 12, 22), y - peak, h - peak)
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
    for y in 0..h {
        for x in 0..w {
            let horizon = 46;
            let mut c = if y < horizon {
                lerp_col(Color::rgb(18, 62, 114), Color::rgb(112, 194, 226), y, horizon)
            } else {
                lerp_col(Color::rgb(14, 122, 152), Color::rgb(8, 36, 74), y - horizon, h - horizon)
            };
            if y >= horizon {
                let wave_phase = triangle_wave(x + (y - horizon) * 3, 46);
                if wave_phase < 4 && (y % 5 == 0) {
                    c = lerp_col(Color::rgb(176, 234, 248), c, wave_phase, 4);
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
    for y in 0..h {
        for x in 0..w {
            let sky = if y < 48 {
                lerp_col(Color::rgb(14, 52, 84), Color::rgb(46, 152, 174), y, 48)
            } else {
                lerp_col(Color::rgb(46, 152, 174), Color::rgb(244, 198, 128), y - 48, h - 48)
            };
            let sun_dx = x.abs_diff(116);
            let sun_dy = y.abs_diff(30);
            let d2 = sun_dx * sun_dx + sun_dy * sun_dy;
            let mut c = if d2 < 120 {
                Color::rgb(255, 236, 178)
            } else if d2 < 900 {
                lerp_col(Color::rgb(252, 204, 124), sky, d2 - 120, 780)
            } else {
                sky
            };
            let ridge1 = 52 + triangle_wave(x * 2 + 11, 88) / 4;
            let ridge2 = 66 + triangle_wave(x * 3 + 29, 72) / 3;
            let ridge3 = 80 + triangle_wave(x + 7, 54) / 3;
            if y >= ridge3 {
                c = lerp_col(Color::rgb(14, 62, 54), Color::rgb(8, 30, 32), y - ridge3, h - ridge3);
            } else if y >= ridge2 {
                c = lerp_col(Color::rgb(24, 98, 88), Color::rgb(14, 58, 56), y - ridge2, h - ridge2);
            } else if y >= ridge1 {
                c = lerp_col(Color::rgb(42, 134, 118), Color::rgb(24, 86, 84), y - ridge1, h - ridge1);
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

/// Draws the active wallpaper image into `(x, y, w, h)` if set, returning `false` in gradient mode.
pub fn render_to(fb: &mut Framebuffer, x: usize, y: usize, w: usize, h: usize) -> bool {
    let mut g = IrqGuard::acquire(&WALL);
    let st = g.state_mut();
    let Some(ref img) = st.image else {
        return false;
    };
    fb.blit_rgb_image(
        x,
        y,
        w,
        h,
        img.width,
        img.height,
        &img.pixels,
        st.fit.as_u8(),
    );
    true
}
