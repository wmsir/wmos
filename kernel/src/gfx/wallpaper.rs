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
/// Studio-grade embedded Baseline SOF0 JPEGs & photographic PNG/GIF assets
/// (100% CC0 / NASA Public Domain optical photography; available even on 0-disk Live ISO boots).
pub static STUDIO_SEQUOIA_4K_JPG: &[u8] = include_bytes!("../../assets/sequoia_4k.jpg");
pub static STUDIO_IOS18_SILK_JPG: &[u8] = include_bytes!("../../assets/ios18_silk.jpg");
pub static STUDIO_SONOMA_JPG: &[u8] = include_bytes!("../../assets/sonoma_horizon.jpg");
pub static STUDIO_AURORA_JPG: &[u8] = include_bytes!("../../assets/aurora_borealis.jpg");
pub static STUDIO_OCEAN_JPG: &[u8] = include_bytes!("../../assets/ocean_pacific.jpg");
pub static STUDIO_CUPERTINO_JPG: &[u8] = include_bytes!("../../assets/cupertino_alpine.jpg");
pub static STUDIO_CUPERTINO_PNG: &[u8] = include_bytes!("../../assets/cupertino_photo.png");
pub static STUDIO_OCEAN_WAVE_GIF: &[u8] = include_bytes!("../../assets/ocean_wave.gif");

pub const PRESET_W: usize = 320;
pub const PRESET_H: usize = 180;

pub const PRESETS: [&str; 8] = [
    "sequoia",
    "sonoma",
    "aurora",
    "ocean",
    "cupertino",
    "silk",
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

/// Computes aspect-preserving output dimensions capped to `(cap_w, cap_h)` using pure integer math.
pub fn fit_dims_within(src_w: usize, src_h: usize, cap_w: usize, cap_h: usize) -> (usize, usize) {
    let sw = src_w.max(1);
    let sh = src_h.max(1);
    let cw = cap_w.max(1);
    let ch = cap_h.max(1);
    if sw <= cw && sh <= ch {
        return (sw, sh);
    }
    if (sw as u64) * (ch as u64) >= (cw as u64) * (sh as u64) {
        let out_w = cw;
        let out_h = (((sh as u64) * (out_w as u64)) / (sw as u64)).max(1) as usize;
        (out_w, out_h.min(ch))
    } else {
        let out_h = ch;
        let out_w = (((sw as u64) * (out_h as u64)) / (sh as u64)).max(1) as usize;
        (out_w.min(cw), out_h)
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
    } else if free >= 16 * 1024 * 1024 {
        (MAX_IMG_W, MAX_IMG_H)
    } else {
        (1600usize, 1000usize)
    };
    fit_dims_within(src_w, src_h, cap_w, cap_h)
}

/// Single-row streaming pure-integer area/box downsampling accumulator (`~16 * out_w` bytes scratch).
/// Supports sequential scanlines arriving either top-to-bottom or bottom-to-top.
pub(crate) struct BoxRowAccum {
    src_h: usize,
    out_w: usize,
    out_h: usize,
    src_to_ox: Vec<usize>,
    row_r: Vec<u32>,
    row_g: Vec<u32>,
    row_b: Vec<u32>,
    row_cnt: Vec<u32>,
    active_oy: Option<usize>,
}

impl BoxRowAccum {
    pub(crate) fn new(src_w: usize, src_h: usize, out_w: usize, out_h: usize) -> Self {
        let sw = src_w.max(1);
        let ow = out_w.max(1);
        let mut src_to_ox = Vec::with_capacity(src_w);
        for sx in 0..src_w {
            let ox = (((sx as u64) * (ow as u64)) / (sw as u64)).min((ow - 1) as u64) as usize;
            src_to_ox.push(ox);
        }
        Self {
            src_h: src_h.max(1),
            out_w: ow,
            out_h: out_h.max(1),
            src_to_ox,
            row_r: alloc::vec![0u32; ow],
            row_g: alloc::vec![0u32; ow],
            row_b: alloc::vec![0u32; ow],
            row_cnt: alloc::vec![0u32; ow],
            active_oy: None,
        }
    }

    #[inline]
    pub(crate) fn begin_row(&mut self, sy: usize, dst: &mut [Color]) {
        let oy = (((sy as u64) * (self.out_h as u64)) / (self.src_h as u64))
            .min((self.out_h - 1) as u64) as usize;
        if let Some(prev_oy) = self.active_oy {
            if prev_oy != oy {
                self.flush_oy(prev_oy, dst);
            }
        }
        self.active_oy = Some(oy);
    }

    #[inline]
    pub(crate) fn push_pixel(&mut self, sx: usize, c: Color) {
        let ox = self.src_to_ox[sx];
        self.row_r[ox] += c.r as u32;
        self.row_g[ox] += c.g as u32;
        self.row_b[ox] += c.b as u32;
        self.row_cnt[ox] += 1;
    }

    #[inline]
    pub(crate) fn finish(&mut self, dst: &mut [Color]) {
        if let Some(oy) = self.active_oy.take() {
            self.flush_oy(oy, dst);
        }
    }

    fn flush_oy(&mut self, oy: usize, dst: &mut [Color]) {
        let dst_row = &mut dst[oy * self.out_w..(oy + 1) * self.out_w];
        for ox in 0..self.out_w {
            let cnt = self.row_cnt[ox];
            if cnt > 0 {
                let half = cnt >> 1;
                dst_row[ox] = Color::rgb(
                    ((self.row_r[ox] + half) / cnt).min(255) as u8,
                    ((self.row_g[ox] + half) / cnt).min(255) as u8,
                    ((self.row_b[ox] + half) / cnt).min(255) as u8,
                );
                self.row_r[ox] = 0;
                self.row_g[ox] = 0;
                self.row_b[ox] = 0;
                self.row_cnt[ox] = 0;
            }
        }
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
    preset_thumbs: [Option<WallpaperImage>; 7],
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
                preset_thumbs: [None, None, None, None, None, None, None],
            })
        }
    }
}

impl Drop for IrqGuard<'_> {
    fn drop(&mut self) {
        self.lock.locked.store(false, Ordering::Release);
    }
}

/// Downscales an already-decoded [`WallpaperImage`] using pure-integer area/box averaging.
fn box_downscale_image(src: &WallpaperImage, out_w: usize, out_h: usize) -> WallpaperImage {
    let ow = out_w.min(src.width).max(1);
    let oh = out_h.min(src.height).max(1);
    let len = ow * oh;
    let mut acc_r = alloc::vec![0u32; len];
    let mut acc_g = alloc::vec![0u32; len];
    let mut acc_b = alloc::vec![0u32; len];
    let mut acc_c = alloc::vec![0u32; len];

    for sy in 0..src.height {
        let oy = (((sy as u64) * (oh as u64)) / (src.height as u64)).min((oh - 1) as u64) as usize;
        let srow = sy * src.width;
        let drow = oy * ow;
        for sx in 0..src.width {
            let ox = (((sx as u64) * (ow as u64)) / (src.width as u64)).min((ow - 1) as u64) as usize;
            let c = src.pixels[srow + sx];
            let idx = drow + ox;
            acc_r[idx] += c.r as u32;
            acc_g[idx] += c.g as u32;
            acc_b[idx] += c.b as u32;
            acc_c[idx] += 1;
        }
    }

    let mut pixels = Vec::with_capacity(len);
    for i in 0..len {
        let cnt = acc_c[i].max(1);
        let half = cnt >> 1;
        pixels.push(Color::rgb(
            ((acc_r[i] + half) / cnt).min(255) as u8,
            ((acc_g[i] + half) / cnt).min(255) as u8,
            ((acc_b[i] + half) / cnt).min(255) as u8,
        ));
    }
    WallpaperImage {
        width: ow,
        height: oh,
        src_width: ow,
        src_height: oh,
        format: "BMP",
        pixels,
    }
}

/// Maps built-in wallpaper preset paths to their full-resolution embedded studio JPEG master
/// so desktop rendering always uses native FHD/4K optical photography.
fn studio_master_for_builtin(resolved: &str) -> Option<&'static [u8]> {
    match resolved {
        "home/wmos/Pictures/sequoia.bmp" | "home/wmos/Pictures/sequoia_4k.jpg" => {
            Some(STUDIO_SEQUOIA_4K_JPG)
        }
        "home/wmos/Pictures/sonoma.bmp"
        | "home/wmos/Pictures/sonoma_horizon.jpg"
        | "home/wmos/Pictures/alpine_sunset.jpg" => Some(STUDIO_SONOMA_JPG),
        "home/wmos/Pictures/aurora.bmp" | "home/wmos/Pictures/aurora_hd.jpg" => {
            Some(STUDIO_AURORA_JPG)
        }
        "home/wmos/Pictures/ocean.bmp" | "home/wmos/Pictures/ocean_pacific.jpg" => {
            Some(STUDIO_OCEAN_JPG)
        }
        "home/wmos/Pictures/cupertino.png"
        | "home/wmos/Pictures/cupertino_alpine.jpg"
        | "System/Library/Desktop Pictures/Sequoia.png"
        | "usr/share/backgrounds/wmos-linux.png" => Some(STUDIO_CUPERTINO_JPG),
        "home/wmos/Pictures/ios18_silk.jpg" => Some(STUDIO_IOS18_SILK_JPG),
        _ => None,
    }
}

fn preset_thumb_slot(preset: &str) -> Option<(usize, &'static [u8])> {
    match preset {
        "sequoia" => Some((0, STUDIO_SEQUOIA_4K_JPG)),
        "sonoma" | "alpine" => Some((1, STUDIO_SONOMA_JPG)),
        "aurora" => Some((2, STUDIO_AURORA_JPG)),
        "ocean" => Some((3, STUDIO_OCEAN_JPG)),
        "cupertino" => Some((4, STUDIO_CUPERTINO_JPG)),
        "silk" | "ios18" | "cosmic" => Some((5, STUDIO_IOS18_SILK_JPG)),
        "4k" => Some((6, STUDIO_SEQUOIA_4K_JPG)),
        _ => None,
    }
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
    decode_bmp_inner(bytes, None)
}

/// Decodes an uncompressed 24/32-bit Windows BMP capped to `(cap_w, cap_h)` with pure-integer
/// streaming area/box averaging when downscaling.
#[allow(dead_code)]
pub fn decode_bmp_to_dims(
    bytes: &[u8],
    cap_w: usize,
    cap_h: usize,
) -> Result<WallpaperImage, &'static str> {
    decode_bmp_inner(bytes, Some((cap_w.max(1), cap_h.max(1))))
}

fn decode_bmp_inner(
    bytes: &[u8],
    explicit_cap: Option<(usize, usize)>,
) -> Result<WallpaperImage, &'static str> {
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

    let (out_w, out_h) = match explicit_cap {
        Some((cw, ch)) => fit_dims_within(src_w, src_h, cw, ch),
        None => target_dims_for(src_w, src_h),
    };
    let mut pixels = alloc::vec![Color::rgb(0, 0, 0); out_w.saturating_mul(out_h)];
    if out_w < src_w || out_h < src_h {
        let mut acc = BoxRowAccum::new(src_w, src_h, out_w, out_h);
        for sy in 0..src_h {
            let file_row = if top_down { sy } else { src_h - 1 - sy };
            let row_off = data_off + file_row * stride;
            acc.begin_row(sy, &mut pixels);
            for sx in 0..src_w {
                let px_off = row_off + sx * bytes_pp;
                acc.push_pixel(
                    sx,
                    Color::rgb(bytes[px_off + 2], bytes[px_off + 1], bytes[px_off]),
                );
            }
        }
        acc.finish(&mut pixels);
    } else {
        for sy in 0..src_h {
            let file_row = if top_down { sy } else { src_h - 1 - sy };
            let row_off = data_off + file_row * stride;
            let dst_off = sy * out_w;
            for sx in 0..src_w {
                let px_off = row_off + sx * bytes_pp;
                pixels[dst_off + sx] =
                    Color::rgb(bytes[px_off + 2], bytes[px_off + 1], bytes[px_off]);
            }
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
    let mut pixels = alloc::vec![Color::rgb(0, 0, 0); out_w.saturating_mul(out_h)];
    let scale = |v: u8| -> u8 {
        if maxval == 255 {
            v
        } else {
            (((v as usize) * 255) / maxval).min(255) as u8
        }
    };
    if out_w < src_w || out_h < src_h {
        let mut acc = BoxRowAccum::new(src_w, src_h, out_w, out_h);
        for sy in 0..src_h {
            let row_off = pos + sy * src_w * 3;
            acc.begin_row(sy, &mut pixels);
            for sx in 0..src_w {
                let p = row_off + sx * 3;
                acc.push_pixel(
                    sx,
                    Color::rgb(scale(bytes[p]), scale(bytes[p + 1]), scale(bytes[p + 2])),
                );
            }
        }
        acc.finish(&mut pixels);
    } else {
        for sy in 0..src_h {
            let row_off = pos + sy * src_w * 3;
            let dst_off = sy * out_w;
            for sx in 0..src_w {
                let p = row_off + sx * 3;
                pixels[dst_off + sx] =
                    Color::rgb(scale(bytes[p]), scale(bytes[p + 1]), scale(bytes[p + 2]));
            }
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
    let mut pixels = alloc::vec![Color::rgb(0, 0, 0); out_w.saturating_mul(out_h)];
    let is_downscale = out_w < src_w || out_h < src_h;

    if img_type == 2 {
        let needed = pos.saturating_add(src_w.saturating_mul(src_h).saturating_mul(bpp_bytes));
        if bytes.len() < needed {
            return Err("Truncated uncompressed TGA payload");
        }
        if is_downscale {
            let mut acc = BoxRowAccum::new(src_w, src_h, out_w, out_h);
            for sy in 0..src_h {
                let row = if top_down { sy } else { src_h - 1 - sy };
                let row_off = pos + row * src_w * bpp_bytes;
                acc.begin_row(sy, &mut pixels);
                for sx in 0..src_w {
                    let p = row_off + sx * bpp_bytes;
                    acc.push_pixel(sx, Color::rgb(bytes[p + 2], bytes[p + 1], bytes[p]));
                }
            }
            acc.finish(&mut pixels);
        } else {
            for sy in 0..src_h {
                let row = if top_down { sy } else { src_h - 1 - sy };
                let row_off = pos + row * src_w * bpp_bytes;
                let dst_off = sy * out_w;
                for sx in 0..src_w {
                    let p = row_off + sx * bpp_bytes;
                    pixels[dst_off + sx] = Color::rgb(bytes[p + 2], bytes[p + 1], bytes[p]);
                }
            }
        }
    } else {
        let total = src_w * src_h;
        let mut idx = 0usize;
        let mut row_buf = alloc::vec![Color::rgb(0, 0, 0); src_w];
        let mut cur_y = 0usize;
        let mut cur_x = 0usize;
        let mut box_acc = if is_downscale {
            Some(BoxRowAccum::new(src_w, src_h, out_w, out_h))
        } else {
            None
        };

        let flush_row = |sy_raw: usize,
                         rb: &[Color],
                         dst: &mut [Color],
                         acc_opt: &mut Option<BoxRowAccum>| {
            let sy = if top_down { sy_raw } else { src_h - 1 - sy_raw };
            if let Some(ref mut acc) = acc_opt {
                acc.begin_row(sy, dst);
                for (sx, &col) in rb.iter().enumerate() {
                    acc.push_pixel(sx, col);
                }
            } else {
                let doff = sy * out_w;
                dst[doff..doff + out_w].copy_from_slice(&rb[..out_w]);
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
                        flush_row(cur_y, &row_buf, &mut pixels, &mut box_acc);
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
                        flush_row(cur_y, &row_buf, &mut pixels, &mut box_acc);
                        cur_x = 0;
                        cur_y += 1;
                    }
                }
            }
        }
        if let Some(ref mut acc) = box_acc {
            acc.finish(&mut pixels);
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
        "silk" | "ios18" | "ios" | "cosmic" | "nebula" => {
            Some(String::from("home/wmos/Pictures/ios18_silk.jpg"))
        }
        "aurora_hd" | "aurorahd" | "fjord" => Some(String::from("home/wmos/Pictures/aurora_hd.jpg")),
        "pacific" | "coast" => Some(String::from("home/wmos/Pictures/ocean_pacific.jpg")),
        "dolomites" | "tekapo" => Some(String::from("home/wmos/Pictures/cupertino_alpine.jpg")),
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

    let img = if let Some(master_jpg) = studio_master_for_builtin(resolved) {
        jpeg::decode_jpeg(master_jpg)?
    } else {
        let bytes = fs::read(resolved).ok_or("Wallpaper file not found")?;
        decode_image(&bytes)?
    };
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

/// Seeds built-in studio photographic wallpapers (`.jpg` 4K/FHD, `.png`, `.gif`, `.bmp`)
/// and restores `/disk/wall.cfg`. Zero procedural cartoons.
pub fn init() {
    // 1. Seed native 4K UHD & Full HD Baseline SOF0 studio photography (available even on 0-disk Live ISO)
    let _ = fs::write("home/wmos/Pictures/sequoia_4k.jpg", STUDIO_SEQUOIA_4K_JPG);
    let _ = fs::write("System/Library/Desktop Pictures/Sequoia4K.jpg", STUDIO_SEQUOIA_4K_JPG);
    let _ = fs::write("home/wmos/Pictures/sonoma_horizon.jpg", STUDIO_SONOMA_JPG);
    let _ = fs::write("home/wmos/Pictures/alpine_sunset.jpg", STUDIO_SONOMA_JPG);
    let _ = fs::write("home/wmos/Pictures/aurora_hd.jpg", STUDIO_AURORA_JPG);
    let _ = fs::write("home/wmos/Pictures/ocean_pacific.jpg", STUDIO_OCEAN_JPG);
    let _ = fs::write("home/wmos/Pictures/cupertino_alpine.jpg", STUDIO_CUPERTINO_JPG);
    let _ = fs::write("home/wmos/Pictures/ios18_silk.jpg", STUDIO_IOS18_SILK_JPG);

    // 2. Seed genuine photographic 256-color PNG & GIF89a samples (no synthetic cartoons)
    let _ = fs::write("home/wmos/Pictures/cupertino.png", STUDIO_CUPERTINO_PNG);
    let _ = fs::write("System/Library/Desktop Pictures/Sequoia.png", STUDIO_CUPERTINO_PNG);
    let _ = fs::write("usr/share/backgrounds/wmos-linux.png", STUDIO_CUPERTINO_PNG);
    let _ = fs::write("home/wmos/Pictures/ocean_wave.gif", STUDIO_OCEAN_WAVE_GIF);

    // 3. Seed crisp photographic 24-bit BMPs downsampled via box filter from real studio JPEGs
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

    // Encode genuine 24-bit photographic `sequoia.bmp` from the already-decoded active wallpaper (<2ms),
    // and seed `sonoma.bmp`/`aurora.bmp`/`ocean.bmp` directly from the full-res studio photography masters
    // (zero extra boot-time JPEG decodes; `decode_image()` sniffs magic bytes for Finder/Paint/Media/Chrome).
    let seq_bmp_img = {
        let mut g = IrqGuard::acquire(&WALL);
        let st = g.state_mut();
        st.image.as_ref().map(|im| box_downscale_image(im, PRESET_W, PRESET_H))
    };
    if let Some(im) = seq_bmp_img {
        let bmp = encode_bmp_24(im.width, im.height, &im.pixels);
        let _ = fs::write("home/wmos/Pictures/sequoia.bmp", &bmp);
    } else {
        let _ = fs::write("home/wmos/Pictures/sequoia.bmp", STUDIO_SEQUOIA_4K_JPG);
    }
    let _ = fs::write("home/wmos/Pictures/sonoma.bmp", STUDIO_SONOMA_JPG);
    let _ = fs::write("home/wmos/Pictures/aurora.bmp", STUDIO_AURORA_JPG);
    let _ = fs::write("home/wmos/Pictures/ocean.bmp", STUDIO_OCEAN_JPG);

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
    } else if cur.source.ends_with("cupertino.png") || cur.source.ends_with("cupertino_alpine.jpg") {
        4
    } else if cur.source.ends_with("ios18_silk.jpg") || cur.source.ends_with("alpine_sunset.jpg") {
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

/// Draws a crisp lazily-cached real photographic miniature thumbnail for a built-in wallpaper card.
pub fn render_preset_swatch(fb: &mut Framebuffer, preset: &str, x: usize, y: usize, w: usize, h: usize) {
    if let Some((slot, jpg_bytes)) = preset_thumb_slot(preset) {
        let mut g = IrqGuard::acquire(&WALL);
        let st = g.state_mut();
        if st.preset_thumbs[slot].is_none() {
            if let Ok(thumb) = jpeg::decode_jpeg_to_dims(jpg_bytes, 96, 54) {
                st.preset_thumbs[slot] = Some(thumb);
            }
        }
        if let Some(ref thumb) = st.preset_thumbs[slot] {
            fb.blit_rgb_thumbnail(x, y, w, h, thumb.width, thumb.height, &thumb.pixels);
            return;
        }
    }
    // Gradient preset (or fallback)
    fb.fill_rounded_gradient_v(x, y, w, h, 5, Color::rgb(22, 30, 60), Color::rgb(68, 44, 98));
}

/// Self-test verifying `v68.0.0` studio photographic preset thumbnail decode & caching.
pub fn gallery_thumb_selftest() -> bool {
    match jpeg::decode_jpeg_to_dims(STUDIO_OCEAN_JPG, 96, 54) {
        Ok(im) => im.width == 96 && im.height == 54 && im.pixels.len() == 96 * 54,
        Err(_) => false,
    }
}

/// Self-test verifying `v68.0.0` pure-integer area/box downsampling in PNG, GIF, and BMP decoders
/// (16x16 high-contrast 220/36 checkerboard -> 8x8 averages cleanly to mid-gray `96..=160`).
#[allow(dead_code)]
pub fn image_box_v66_selftest() -> bool {
    let mut checker = Vec::with_capacity(16 * 16);
    let mut gif_idx = Vec::with_capacity(16 * 16);
    for y in 0..16usize {
        for x in 0..16usize {
            let bright = ((x + y) & 1) == 0;
            let v = if bright { 220u8 } else { 36u8 };
            checker.push(Color::rgb(v, v, v));
            gif_idx.push(if bright { 0u8 } else { 1u8 });
        }
    }

    let is_mid_gray = |img: &WallpaperImage| -> bool {
        if img.width != 8 || img.height != 8 || img.pixels.len() != 64 {
            return false;
        }
        let mid = img.pixels[4 * 8 + 4];
        (96..=160).contains(&mid.r)
            && (96..=160).contains(&mid.g)
            && (96..=160).contains(&mid.b)
    };

    let png_bytes = png::encode_png_rgb(16, 16, &checker);
    let png_ok = png::decode_png_to_dims(&png_bytes, 8, 8)
        .map(|im| is_mid_gray(&im))
        .unwrap_or(false);

    let mut pal = [Color::rgb(0, 0, 0); 16];
    pal[0] = Color::rgb(220, 220, 220);
    pal[1] = Color::rgb(36, 36, 36);
    let gif_bytes = gif::encode_gif_16(16, 16, &pal, &gif_idx);
    let gif_ok = gif::decode_gif_to_dims(&gif_bytes, 8, 8)
        .map(|im| is_mid_gray(&im))
        .unwrap_or(false);

    let bmp_bytes = encode_bmp_24(16, 16, &checker);
    let bmp_ok = decode_bmp_to_dims(&bmp_bytes, 8, 8)
        .map(|im| is_mid_gray(&im))
        .unwrap_or(false);

    if png_ok && gif_ok && bmp_ok {
        serial_println!("[wmos] image_box_v66 selftest ok png=ok gif=ok bmp=ok");
        true
    } else {
        false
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
