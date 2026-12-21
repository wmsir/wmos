use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};

use crate::fs;
use crate::gfx::color::Color;
use crate::gfx::fb::Framebuffer;
use crate::gfx::{gif, jpeg, png};
use crate::mem::heap;
use crate::net::tcp;
use crate::serial_println;

/// Maximum accepted source photo dimensions (full 4K UHD `3840x2160` & DCI 4K `4096x2160`).
pub const MAX_SRC_W: usize = 4096;
pub const MAX_SRC_H: usize = 4096;
/// Default decoded wallpaper cap on standard displays; scales up to 4K `3840x2160` on 4K displays.
pub const MAX_IMG_W: usize = 1920;
pub const MAX_IMG_H: usize = 1080;
/// Studio-grade embedded Baseline SOF0 JPEGs (available even on 0-disk Live ISO boots).
pub static STUDIO_SEQUOIA_4K_JPG: &[u8] = include_bytes!("../../assets/sequoia_4k.jpg");
pub static STUDIO_IOS18_SILK_JPG: &[u8] = include_bytes!("../../assets/ios18_silk.jpg");
pub static STUDIO_SONOMA_JPG: &[u8] = include_bytes!("../../assets/sonoma_horizon.jpg");
pub static STUDIO_AURORA_JPG: &[u8] = include_bytes!("../../assets/aurora_borealis.jpg");

pub const PRESET_W: usize = 320;
pub const PRESET_H: usize = 200;

pub const PRESETS: [&str; 8] = [
    "sequoia",
    "sonoma",
    "aurora",
    "ocean",
    "cupertino",
    "alpine",
    "4k",
    "gradient",
];

static ACTIVE_FB_W: AtomicUsize = AtomicUsize::new(1280);
static ACTIVE_FB_H: AtomicUsize = AtomicUsize::new(800);
static WALL_GEN: AtomicU64 = AtomicU64::new(1);

/// Returns the monotonically increasing wallpaper generation counter (bumped on wallpaper or fit changes).
#[allow(dead_code)]
pub fn generation() -> u64 {
    WALL_GEN.load(Ordering::Acquire)
}

/// Informs the photo decoder of the active display resolution so 4K screens preserve full 4K pixels.
pub fn set_display_dims(w: usize, h: usize) {
    if w > 0 && h > 0 {
        ACTIVE_FB_W.store(w, Ordering::Relaxed);
        ACTIVE_FB_H.store(h, Ordering::Relaxed);
    }
}

/// Computes memory-safe decoded output dimensions for a photo up to 4K (`4096x4096`).
/// On 4K displays (`>= 2560px` wide) with sufficient heap, preserves native 4K UHD (`3840x2160`).
pub fn target_dims_for(src_w: usize, src_h: usize) -> (usize, usize) {
    let fb_w = ACTIVE_FB_W.load(Ordering::Relaxed);
    let fb_h = ACTIVE_FB_H.load(Ordering::Relaxed);
    let free = heap::stats().free_bytes;
    let (cap_w, cap_h) = if (fb_w >= 2560 || fb_h >= 1440) && free >= 48 * 1024 * 1024 {
        (3840usize, 2160usize)
    } else if free >= 24 * 1024 * 1024 {
        (MAX_IMG_W, MAX_IMG_H)
    } else {
        (1280usize, 800usize)
    };
    if src_w <= cap_w && src_h <= cap_h {
        return (src_w.max(1), src_h.max(1));
    }
    // Preserve exact aspect ratio within `(cap_w, cap_h)` using pure integer math
    if (src_w as u64) * (cap_h as u64) >= (cap_w as u64) * (src_h as u64) {
        let out_w = cap_w.max(1);
        let out_h = (((src_h as u64) * (out_w as u64)) / (src_w as u64).max(1)).max(1) as usize;
        (out_w, out_h.min(cap_h))
    } else {
        let out_h = cap_h.max(1);
        let out_w = (((src_w as u64) * (out_h as u64)) / (src_h as u64).max(1)).max(1) as usize;
        (out_w.min(cap_w), out_h)
    }
}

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
    pub src_width: usize,
    pub src_height: usize,
    pub format: &'static str,
    pub pixels: Vec<Color>,
}

#[derive(Clone)]
pub struct WallpaperInfo {
    pub source: String,
    pub is_image: bool,
    pub width: usize,
    pub height: usize,
    pub src_width: usize,
    pub src_height: usize,
    pub format: &'static str,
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

// Wallpaper operations only run on the main desktop/shell task (never in ISRs),
// so keeping hardware IRQs enabled avoids masking PS/2 keyboard/mouse interrupts
// during 4K decode and full-screen bilinear blits.
struct IrqGuard<'a> {
    lock: &'a WallLock,
}

impl<'a> IrqGuard<'a> {
    fn acquire(lock: &'a WallLock) -> Self {
        while lock
            .locked
            .compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            core::hint::spin_loop();
        }
        Self { lock }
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
fn hermite_smooth_q12(t_q12: i64) -> i64 {
    let t = t_q12.clamp(0, 4096);
    (t * t * (3 * 4096 - 2 * t)) / (4096 * 4096)
}

#[inline]
fn hash_1d(i: i64, seed: u32) -> i64 {
    let mut h = (i as u32).wrapping_mul(374_761_393).wrapping_add(seed.wrapping_mul(668_265_263));
    h = (h ^ (h >> 13)).wrapping_mul(1_274_126_177);
    h ^= h >> 16;
    (h & 0x0FFF) as i64
}

#[inline]
fn smooth_ridge(x: usize, base: usize, p1: usize, ph1: usize, a1: usize, p2: usize, ph2: usize, a2: usize) -> usize {
    let sample_wave = |period: usize, phase: usize, amp: usize, seed: u32| -> usize {
        let span = (period / 2).max(4) as i64;
        let u = (x + phase) as i64;
        let cell = u / span;
        let frac_q12 = ((u % span) * 4096) / span;
        let s = hermite_smooth_q12(frac_q12);
        let v0 = hash_1d(cell, seed);
        let v1 = hash_1d(cell + 1, seed);
        let v = v0 + ((v1 - v0) * s) / 4096;
        ((v * amp as i64) / 4095) as usize
    };
    base + sample_wave(p1, ph1, a1, 17) + sample_wave(p2, ph2, a2, 53)
}

#[inline]
fn bayer4_dither(c: Color, x: usize, y: usize) -> Color {
    const BAYER4: [i16; 16] = [
        -8, 0, -6, 2,
        4, -4, 6, -2,
        -5, 3, -7, 1,
        7, -1, 5, -3,
    ];
    let d = (BAYER4[(y & 3) * 4 + (x & 3)] / 2) as i16;
    Color::rgb(
        (c.r as i16 + d).clamp(0, 255) as u8,
        (c.g as i16 + d).clamp(0, 255) as u8,
        (c.b as i16 + d).clamp(0, 255) as u8,
    )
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
            pixels.push(bayer4_dither(c, x, y));
        }
    }
    WallpaperImage { width: w, height: h, src_width: w, src_height: h, format: "BMP", pixels }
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
            pixels.push(bayer4_dither(c, x, y));
        }
    }
    WallpaperImage { width: w, height: h, src_width: w, src_height: h, format: "BMP", pixels }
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
            pixels.push(bayer4_dither(c, x, y));
        }
    }
    WallpaperImage { width: w, height: h, src_width: w, src_height: h, format: "BMP", pixels }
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
    WallpaperImage { width: w, height: h, src_width: w, src_height: h, format: "BMP", pixels }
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
            pixels.push(bayer4_dither(c, x, y));
        }
    }
    WallpaperImage { width: w, height: h, src_width: w, src_height: h, format: "PNG", pixels }
}

/// Generates a rich macOS Mojave/Alpine golden-hour photo for Baseline `.jpg` encoding.
#[allow(dead_code)]
fn generate_alpine_jpg_image() -> WallpaperImage {
    let w = PRESET_W;
    let h = PRESET_H;
    let mut pixels = Vec::with_capacity(w * h);
    let sun_x = (w * 32) / 100;
    let sun_y = (h * 34) / 100;
    for y in 0..h {
        for x in 0..w {
            let sky = if y < 52 {
                lerp_col(Color::rgb(16, 26, 68), Color::rgb(64, 72, 142), y, 52)
            } else if y < 96 {
                lerp_col(Color::rgb(64, 72, 142), Color::rgb(218, 126, 118), y - 52, 44)
            } else {
                lerp_col(Color::rgb(218, 126, 118), Color::rgb(252, 202, 134), y - 96, h - 96)
            };
            let dx = x.abs_diff(sun_x);
            let dy = y.abs_diff(sun_y);
            let d2 = dx * dx + dy * dy;
            let mut c = if d2 < 260 {
                Color::rgb(255, 246, 208)
            } else if d2 < 3400 {
                lerp_col(Color::rgb(254, 198, 134), sky, d2 - 260, 3140)
            } else {
                sky
            };
            let r1 = smooth_ridge(x, 76, 134, 42, 18, 62, 12, 6);
            let r2 = smooth_ridge(x, 96, 108, 14, 18, 48, 28, 7);
            let r3 = smooth_ridge(x, 118, 86, 36, 15, 42, 7, 5);
            if y >= r3 {
                c = lerp_col(Color::rgb(18, 22, 44), Color::rgb(8, 12, 26), y - r3, (h - r3).max(1));
            } else if y >= r2 {
                let d = y - r2;
                let base = lerp_col(Color::rgb(46, 48, 88), Color::rgb(22, 28, 56), d, (h - r2).max(1));
                let mist = if d < 9 { ((9 - d) * 52) / 9 } else { 0 };
                c = Color::rgb(232, 168, 158).blend(base, mist as u8);
            } else if y >= r1 {
                let d = y - r1;
                let base = lerp_col(Color::rgb(96, 82, 126), Color::rgb(58, 56, 98), d, (h - r1).max(1));
                c = base.blend(c, 225);
            }
            pixels.push(c);
        }
    }
    WallpaperImage { width: w, height: h, src_width: w, src_height: h, format: "JPEG", pixels }
}

/// Generates a `480x270` macroblock painting encoded as a real `3840x2160` (4K UHD) `.jpg` wallpaper.
#[allow(dead_code)]
fn generate_sequoia_4k_grid() -> Vec<Color> {
    let gw = 480usize;
    let gh = 270usize;
    let mut grid = Vec::with_capacity(gw * gh);
    let sun_x = (gw * 68) / 100;
    let sun_y = (gh * 36) / 100;
    for y in 0..gh {
        for x in 0..gw {
            let sky = if y < 78 {
                lerp_col(Color::rgb(12, 22, 58), Color::rgb(52, 44, 108), y, 78)
            } else if y < 146 {
                lerp_col(Color::rgb(52, 44, 108), Color::rgb(196, 88, 114), y - 78, 68)
            } else if y < 204 {
                lerp_col(Color::rgb(196, 88, 114), Color::rgb(246, 156, 88), y - 146, 58)
            } else {
                lerp_col(Color::rgb(246, 156, 88), Color::rgb(252, 210, 138), y - 204, gh - 204)
            };
            let dx = x.abs_diff(sun_x);
            let dy = y.abs_diff(sun_y);
            let d2 = dx * dx + dy * dy * 2;
            let mut c = if d2 < 900 {
                Color::rgb(255, 244, 198)
            } else if d2 < 14_000 {
                lerp_col(Color::rgb(254, 184, 112), sky, d2 - 900, 13_100)
            } else {
                sky
            };
            let r0 = smooth_ridge(x, 122, 260, 44, 28, 118, 19, 10);
            let r1 = smooth_ridge(x, 152, 210, 96, 32, 96, 41, 12);
            let r2 = smooth_ridge(x, 184, 174, 24, 28, 82, 63, 10);
            let r3 = smooth_ridge(x, 214, 146, 58, 22, 70, 17, 9);
            if y >= r3 {
                c = lerp_col(Color::rgb(16, 18, 36), Color::rgb(6, 10, 22), y - r3, (gh - r3).max(1));
            } else if y >= r2 {
                let d = y - r2;
                let base = lerp_col(Color::rgb(38, 30, 68), Color::rgb(18, 20, 44), d, (gh - r2).max(1));
                let mist = if d < 16 { ((16 - d) * 52) / 16 } else { 0 };
                c = Color::rgb(206, 132, 146).blend(base, mist as u8);
            } else if y >= r1 {
                let d = y - r1;
                let base = lerp_col(Color::rgb(78, 52, 98), Color::rgb(42, 32, 70), d, (gh - r1).max(1));
                let mist = if d < 18 { ((18 - d) * 60) / 18 } else { 0 };
                c = Color::rgb(236, 156, 136).blend(base, mist as u8);
            } else if y >= r0 {
                let d = y - r0;
                let base = lerp_col(Color::rgb(118, 76, 120), Color::rgb(74, 52, 94), d, (gh - r0).max(1));
                c = base.blend(c, 220);
            }
            grid.push(c);
        }
    }
    grid
}

/// Generates a compact 16-color ocean sunset GIF89a sample (`120x75`).
fn generate_ocean_gif() -> Vec<u8> {
    let w = 120usize;
    let h = 75usize;
    let pal: [Color; 16] = [
        Color::rgb(12, 34, 72),
        Color::rgb(22, 58, 108),
        Color::rgb(38, 92, 148),
        Color::rgb(64, 134, 184),
        Color::rgb(108, 174, 212),
        Color::rgb(172, 206, 222),
        Color::rgb(246, 198, 138),
        Color::rgb(254, 228, 168),
        Color::rgb(18, 98, 134),
        Color::rgb(14, 78, 114),
        Color::rgb(10, 58, 92),
        Color::rgb(8, 42, 74),
        Color::rgb(6, 28, 56),
        Color::rgb(148, 218, 238),
        Color::rgb(214, 240, 250),
        Color::rgb(255, 248, 214),
    ];
    let mut idx = Vec::with_capacity(w * h);
    let horizon = 38usize;
    for y in 0..h {
        for x in 0..w {
            let v = if y < horizon {
                let dx = x.abs_diff(76);
                let dy = y.abs_diff(24);
                if dx * dx + dy * dy < 36 {
                    15u8
                } else {
                    ((y * 7) / horizon).min(7) as u8
                }
            } else {
                let d = y - horizon;
                if (x + d * 2) % 19 < 2 && d % 4 == 0 {
                    13u8
                } else {
                    (8 + ((d * 4) / (h - horizon).max(1)).min(4)) as u8
                }
            };
            idx.push(v);
        }
    }
    gif::encode_gif_16(w, h, &pal, &idx)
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
    if src_w > MAX_SRC_W || src_h > MAX_SRC_H {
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

    let (out_w, out_h) = target_dims_for(src_w, src_h);
    let mut pixels = Vec::with_capacity(out_w * out_h);
    for oy in 0..out_h {
        let sy = (((oy as u64 * src_h as u64) / out_h as u64) as usize).min(src_h - 1);
        let file_row = if top_down { sy } else { src_h - 1 - sy };
        let row_off = data_off + file_row * stride;
        for ox in 0..out_w {
            let sx = (((ox as u64 * src_w as u64) / out_w as u64) as usize).min(src_w - 1);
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
        src_width: src_w,
        src_height: src_h,
        format: "BMP",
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

    let (out_w, out_h) = target_dims_for(src_w, src_h);
    let mut pixels = Vec::with_capacity(out_w * out_h);
    for oy in 0..out_h {
        let sy = (((oy as u64 * src_h as u64) / out_h as u64) as usize).min(src_h - 1);
        for ox in 0..out_w {
            let sx = (((ox as u64 * src_w as u64) / out_w as u64) as usize).min(src_w - 1);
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
        src_width: src_w,
        src_height: src_h,
        format: "PPM",
        pixels,
    })
}

/// Decodes uncompressed (type 2) or RLE-compressed (type 10) 24/32-bit Truecolor TGA photos up to 4K.
fn decode_tga(bytes: &[u8]) -> Result<WallpaperImage, &'static str> {
    if bytes.len() < 18 {
        return Err("Truncated TGA header");
    }
    let id_len = bytes[0] as usize;
    let cmap_type = bytes[1];
    let img_type = bytes[2];
    let src_w = read_u16_le(bytes, 12) as usize;
    let src_h = read_u16_le(bytes, 14) as usize;
    let bpp = bytes[16];
    let desc = bytes[17];
    if cmap_type != 0 || (img_type != 2 && img_type != 10) || (bpp != 24 && bpp != 32) {
        return Err("TGA must be 24/32-bit Truecolor (uncompressed or RLE)");
    }
    if src_w == 0 || src_h == 0 || src_w > MAX_SRC_W || src_h > MAX_SRC_H {
        return Err("Unsupported TGA dimensions (max 4096x4096)");
    }
    let bpp_bytes = (bpp / 8) as usize;
    let top_down = (desc & 0x20) != 0;
    let mut pos = 18 + id_len;
    if pos >= bytes.len() {
        return Err("Truncated TGA image data");
    }

    let (out_w, out_h) = target_dims_for(src_w, src_h);
    let mut pixels = alloc::vec![Color::rgb(0, 0, 0); out_w * out_h];

    if img_type == 2 {
        let needed = pos.saturating_add(src_w.saturating_mul(src_h).saturating_mul(bpp_bytes));
        if bytes.len() < needed {
            return Err("Truncated uncompressed TGA payload");
        }
        for oy in 0..out_h {
            let sy = (((oy as u64 * src_h as u64) / out_h as u64) as usize).min(src_h - 1);
            let row = if top_down { sy } else { src_h - 1 - sy };
            let row_off = pos + row * src_w * bpp_bytes;
            for ox in 0..out_w {
                let sx = (((ox as u64 * src_w as u64) / out_w as u64) as usize).min(src_w - 1);
                let p = row_off + sx * bpp_bytes;
                pixels[oy * out_w + ox] = Color::rgb(bytes[p + 2], bytes[p + 1], bytes[p]);
            }
        }
    } else {
        let total = src_w * src_h;
        let mut idx = 0usize;
        let mut ox_for_sx = Vec::with_capacity(out_w);
        for ox in 0..out_w {
            ox_for_sx.push((((ox as u64 * src_w as u64) / out_w as u64) as usize).min(src_w - 1));
        }
        let mut oy_for_sy = Vec::with_capacity(out_h);
        for oy in 0..out_h {
            oy_for_sy.push((((oy as u64 * src_h as u64) / out_h as u64) as usize).min(src_h - 1));
        }
        let mut row_buf = alloc::vec![Color::rgb(0, 0, 0); src_w];
        let mut cur_y = 0usize;
        let mut cur_x = 0usize;

        let flush_row = |sy_raw: usize, rb: &[Color], dst: &mut [Color]| {
            let sy = if top_down { sy_raw } else { src_h - 1 - sy_raw };
            let oy0 = oy_for_sy.partition_point(|&v| v < sy);
            let oy1 = oy_for_sy.partition_point(|&v| v <= sy);
            for oy in oy0..oy1 {
                let doff = oy * out_w;
                for ox in 0..out_w {
                    dst[doff + ox] = rb[ox_for_sx[ox]];
                }
            }
        };

        while idx < total && pos < bytes.len() {
            let hdr = bytes[pos];
            pos += 1;
            let count = ((hdr & 0x7F) as usize) + 1;
            if (hdr & 0x80) != 0 {
                if pos + bpp_bytes > bytes.len() {
                    break;
                }
                let col = Color::rgb(bytes[pos + 2], bytes[pos + 1], bytes[pos]);
                pos += bpp_bytes;
                for _ in 0..count {
                    if idx >= total {
                        break;
                    }
                    row_buf[cur_x] = col;
                    cur_x += 1;
                    idx += 1;
                    if cur_x == src_w {
                        flush_row(cur_y, &row_buf, &mut pixels);
                        cur_x = 0;
                        cur_y += 1;
                    }
                }
            } else {
                for _ in 0..count {
                    if idx >= total || pos + bpp_bytes > bytes.len() {
                        break;
                    }
                    let col = Color::rgb(bytes[pos + 2], bytes[pos + 1], bytes[pos]);
                    pos += bpp_bytes;
                    row_buf[cur_x] = col;
                    cur_x += 1;
                    idx += 1;
                    if cur_x == src_w {
                        flush_row(cur_y, &row_buf, &mut pixels);
                        cur_x = 0;
                        cur_y += 1;
                    }
                }
            }
        }
    }

    Ok(WallpaperImage {
        width: out_w,
        height: out_h,
        src_width: src_w,
        src_height: src_h,
        format: "TGA",
        pixels,
    })
}

/// Decodes common photo formats up to 4K UHD (`4096x4096`): JPEG, PNG, GIF, BMP, TGA, and P6 PPM.
pub fn decode_image(bytes: &[u8]) -> Result<WallpaperImage, &'static str> {
    if bytes.len() >= 3 && bytes[0] == 0xFF && bytes[1] == 0xD8 && bytes[2] == 0xFF {
        jpeg::decode_jpeg(bytes)
    } else if bytes.len() >= 8 && &bytes[0..8] == b"\x89PNG\r\n\x1a\n" {
        png::decode_png(bytes)
    } else if bytes.len() >= 6 && (&bytes[0..6] == b"GIF87a" || &bytes[0..6] == b"GIF89a") {
        gif::decode_gif(bytes)
    } else if bytes.len() >= 2 && &bytes[0..2] == b"BM" {
        decode_bmp(bytes)
    } else if bytes.len() >= 2 && &bytes[0..2] == b"P6" {
        decode_ppm(bytes)
    } else if bytes.len() >= 18 && bytes[1] == 0 && (bytes[2] == 2 || bytes[2] == 10) {
        decode_tga(bytes)
    } else {
        Err("Unsupported photo format (supported: JPG/JPEG, PNG, GIF, BMP, TGA, PPM up to 4K)")
    }
}

/// Returns `true` when `path` ends with `.jpg`, `.jpeg`, `.png`, `.gif`, `.bmp`, `.tga`, or `.ppm`.
pub fn is_image_path(path: &str) -> bool {
    let lower = path.trim().to_ascii_lowercase();
    lower.ends_with(".jpg")
        || lower.ends_with(".jpeg")
        || lower.ends_with(".png")
        || lower.ends_with(".gif")
        || lower.ends_with(".bmp")
        || lower.ends_with(".tga")
        || lower.ends_with(".ppm")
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
        "alpine" | "jpg" | "jpeg" => Some(String::from("home/wmos/Pictures/alpine_sunset.jpg")),
        "silk" | "ios18" | "ios" => Some(String::from("home/wmos/Pictures/ios18_silk.jpg")),
        "aurora_hd" | "aurorahd" | "fjord" => Some(String::from("home/wmos/Pictures/aurora_hd.jpg")),
        "4k" | "uhd" | "sequoia4k" | "sequoia_4k" => Some(String::from("home/wmos/Pictures/sequoia_4k.jpg")),
        "gif" | "wave" => Some(String::from("home/wmos/Pictures/ocean_wave.gif")),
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
            WALL_GEN.fetch_add(1, Ordering::Release);
            WallpaperInfo {
                source: st.source.clone(),
                is_image: false,
                width: 0,
                height: 0,
                src_width: 0,
                src_height: 0,
                format: "GRAD",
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
    let sw = img.src_width;
    let sh = img.src_height;
    let fmt = img.format;
    let info = {
        let mut g = IrqGuard::acquire(&WALL);
        let st = g.state_mut();
        st.image = Some(img);
        st.cache = None;
        st.source = String::from(resolved);
        WALL_GEN.fetch_add(1, Ordering::Release);
        WallpaperInfo {
            source: st.source.clone(),
            is_image: true,
            width: w,
            height: h,
            src_width: sw,
            src_height: sh,
            format: fmt,
            fit: st.fit,
        }
    };
    if persist {
        save_wall_cfg(&info.source, info.fit);
    }
    Ok(info)
}

/// Seeds built-in multi-format wallpapers (`.bmp`, `.png`, `.jpg`, `3840x2160` 4K `.jpg`, `.gif`) and restores `/disk/wall.cfg`.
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

    // Seed studio photorealistic Baseline SOF0 JPEG wallpapers directly (works even on 0-disk Live ISO boots).
    let _ = fs::write("home/wmos/Pictures/alpine_sunset.jpg", STUDIO_SONOMA_JPG);
    let _ = fs::write("home/wmos/Pictures/ios18_silk.jpg", STUDIO_IOS18_SILK_JPG);
    let _ = fs::write("home/wmos/Pictures/aurora_hd.jpg", STUDIO_AURORA_JPG);
    let _ = fs::write("home/wmos/Pictures/sequoia_4k.jpg", STUDIO_SEQUOIA_4K_JPG);
    let _ = fs::write("System/Library/Desktop Pictures/Sequoia4K.jpg", STUDIO_SEQUOIA_4K_JPG);

    let wave_gif = generate_ocean_gif();
    let _ = fs::write("home/wmos/Pictures/ocean_wave.gif", &wave_gif);

    let mut cfg_src = String::from("home/wmos/Pictures/sequoia_4k.jpg");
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
        let _ = apply_resolved("home/wmos/Pictures/sequoia_4k.jpg", false);
    }

    let cur = info();
    if cur.is_image {
        serial_println!(
            "[wmos] wallpaper ok source={} ({}x{} src={}x{} {})",
            cur.source,
            cur.width,
            cur.height,
            cur.src_width,
            cur.src_height,
            cur.format
        );
    } else {
        serial_println!("[wmos] wallpaper ok source=gradient");
    }
}

/// Sets the active desktop wallpaper from a preset alias or photo path and persists `/disk/wall.cfg`.
pub fn set_from_path(path_or_preset: &str) -> Result<WallpaperInfo, &'static str> {
    let resolved = resolve_preset_or_path(path_or_preset).ok_or("Missing wallpaper path")?;
    let cur = apply_resolved(&resolved, true)?;
    if cur.is_image {
        serial_println!(
            "[wmos] wallpaper set {} ({}x{} src={}x{} {})",
            cur.source,
            cur.width,
            cur.height,
            cur.src_width,
            cur.src_height,
            cur.format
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
        WALL_GEN.fetch_add(1, Ordering::Release);
        st.source.clone()
    };
    save_wall_cfg(&source, fit);
    serial_println!("[wmos] wallpaper fit={}", fit.as_str());
}

/// Cycles to the next built-in wallpaper preset (`sequoia`..`4k`..`gradient`).
pub fn cycle_preset() -> WallpaperInfo {
    let cur = info();
    let idx = if !cur.is_image || cur.source == "gradient" {
        7usize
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
    } else if cur.source.ends_with("alpine_sunset.jpg") {
        5
    } else if cur.source.ends_with("sequoia_4k.jpg") {
        6
    } else {
        7
    };
    let next_name = PRESETS[(idx + 1) % PRESETS.len()];
    set_from_path(next_name).unwrap_or(cur)
}

/// Returns a metadata snapshot of the current desktop wallpaper.
pub fn info() -> WallpaperInfo {
    let mut g = IrqGuard::acquire(&WALL);
    let st = g.state_mut();
    let (w, h, sw, sh, fmt, is_img) = match st.image {
        Some(ref img) => (img.width, img.height, img.src_width, img.src_height, img.format, true),
        None => (0, 0, 0, 0, "GRAD", false),
    };
    WallpaperInfo {
        source: st.source.clone(),
        is_image: is_img,
        width: w,
        height: h,
        src_width: sw,
        src_height: sh,
        format: fmt,
        fit: st.fit,
    }
}

/// Draws a fast miniature gradient-and-ridge preview swatch for a built-in wallpaper preset card.
pub fn render_preset_swatch(fb: &mut Framebuffer, preset: &str, x: usize, y: usize, w: usize, h: usize) {
    let (top, bot, ridge) = match preset {
        "sequoia" => (Color::rgb(32, 28, 72), Color::rgb(242, 146, 86), Color::rgb(26, 20, 44)),
        "sonoma" => (Color::rgb(20, 74, 120), Color::rgb(240, 198, 134), Color::rgb(20, 86, 68)),
        "aurora" => (Color::rgb(8, 16, 36), Color::rgb(52, 214, 184), Color::rgb(16, 26, 48)),
        "ocean" => (Color::rgb(18, 66, 120), Color::rgb(24, 148, 182), Color::rgb(8, 42, 82)),
        "cupertino" => (Color::rgb(18, 52, 92), Color::rgb(242, 196, 132), Color::rgb(18, 76, 74)),
        "alpine" => (Color::rgb(28, 38, 92), Color::rgb(248, 182, 132), Color::rgb(28, 34, 68)),
        "4k" => (Color::rgb(18, 28, 72), Color::rgb(248, 152, 92), Color::rgb(22, 18, 42)),
        _ => (Color::rgb(26, 34, 62), Color::rgb(64, 48, 96), Color::rgb(18, 22, 36)),
    };
    fb.fill_rounded_gradient_v(x, y, w, h, 5, top, bot);
    if preset != "gradient" && h >= 16 {
        let base_y = y + (h * 58) / 100;
        for px in 0..w {
            let off = triangle_wave(px + 9, (w / 2).max(12)) / 3;
            let ry = (base_y + off).min(y + h - 2);
            fb.fill_rect(x + px, ry, 1, (y + h).saturating_sub(ry + 1), ridge);
        }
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
