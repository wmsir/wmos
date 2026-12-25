use alloc::format;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};

use crate::arch::sync::{TicketSpinLock, LOCK_LEVEL_SUBSYSTEM};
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
/// Studio-grade embedded Baseline SOF0 JPEG optical photography (4K UHD & 1080p FHD;
/// 100% CC0 / NASA Public Domain; available even on 0-disk Live ISO boots).
pub static STUDIO_SEQUOIA_4K_JPG: &[u8] = include_bytes!("../../assets/sequoia_4k.jpg");
pub static STUDIO_IOS18_SILK_JPG: &[u8] = include_bytes!("../../assets/ios18_silk.jpg");
pub static STUDIO_SONOMA_JPG: &[u8] = include_bytes!("../../assets/sonoma_horizon.jpg");
pub static STUDIO_AURORA_JPG: &[u8] = include_bytes!("../../assets/aurora_borealis.jpg");
pub static STUDIO_OCEAN_JPG: &[u8] = include_bytes!("../../assets/ocean_pacific.jpg");
pub static STUDIO_CUPERTINO_JPG: &[u8] = include_bytes!("../../assets/cupertino_alpine.jpg");
pub static STUDIO_ALBUM_ART_JPG: &[u8] = include_bytes!("../../assets/album_sequoia_nocturne.jpg");

static ALBUM_THUMB_CACHE: TicketSpinLock<Option<Arc<WallpaperImage>>> =
    TicketSpinLock::with_level(None, LOCK_LEVEL_SUBSYSTEM, "album_art_thumb");

const BAYER4: [[i32; 4]; 4] = [
    [0, 8, 2, 10],
    [12, 4, 14, 6],
    [3, 11, 1, 9],
    [15, 7, 13, 5],
];

const PROTECTIVE_SCRIM_COLOR: Color = Color::rgb(8, 13, 28);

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

/// Maps built-in wallpaper preset paths (and legacy aliases) to their full-resolution
/// embedded studio JPEG master so desktop rendering always uses native FHD/4K optical photography.
fn studio_master_for_builtin(resolved: &str) -> Option<&'static [u8]> {
    match resolved {
        "home/wmos/Pictures/sequoia.bmp"
        | "home/wmos/Pictures/sequoia_4k.jpg"
        | "System/Library/Desktop Pictures/Sequoia4K.jpg" => Some(STUDIO_SEQUOIA_4K_JPG),
        "home/wmos/Pictures/sonoma.bmp"
        | "home/wmos/Pictures/sonoma_horizon.jpg"
        | "home/wmos/Pictures/alpine_sunset.jpg" => Some(STUDIO_SONOMA_JPG),
        "home/wmos/Pictures/aurora.bmp" | "home/wmos/Pictures/aurora_hd.jpg" => {
            Some(STUDIO_AURORA_JPG)
        }
        "home/wmos/Pictures/ocean.bmp"
        | "home/wmos/Pictures/ocean_pacific.jpg"
        | "home/wmos/Pictures/ocean_wave.gif" => Some(STUDIO_OCEAN_JPG),
        "home/wmos/Pictures/cupertino.png"
        | "home/wmos/Pictures/cupertino.bmp"
        | "home/wmos/Pictures/cupertino_alpine.jpg"
        | "System/Library/Desktop Pictures/Sequoia.png"
        | "usr/share/backgrounds/wmos-linux.png"
        | "usr/share/backgrounds/wmos-linux.jpg" => Some(STUDIO_CUPERTINO_JPG),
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
    let norm = t.trim_start_matches('/');
    let low = norm.to_ascii_lowercase();
    match low.as_str() {
        "gradient" | "none" | "off" => Some(String::from("gradient")),
        "sequoia"
        | "4k"
        | "uhd"
        | "sequoia4k"
        | "sequoia_4k"
        | "home/wmos/pictures/sequoia.bmp"
        | "home/wmos/pictures/sequoia_4k.jpg"
        | "system/library/desktop pictures/sequoia4k.jpg" => {
            Some(String::from("home/wmos/Pictures/sequoia_4k.jpg"))
        }
        "sonoma"
        | "alpine"
        | "jpg"
        | "jpeg"
        | "home/wmos/pictures/sonoma.bmp"
        | "home/wmos/pictures/alpine_sunset.jpg"
        | "home/wmos/pictures/sonoma_horizon.jpg" => {
            Some(String::from("home/wmos/Pictures/sonoma_horizon.jpg"))
        }
        "aurora"
        | "aurora_hd"
        | "aurorahd"
        | "fjord"
        | "home/wmos/pictures/aurora.bmp"
        | "home/wmos/pictures/aurora_hd.jpg" => {
            Some(String::from("home/wmos/Pictures/aurora_hd.jpg"))
        }
        "ocean"
        | "pacific"
        | "coast"
        | "gif"
        | "wave"
        | "home/wmos/pictures/ocean.bmp"
        | "home/wmos/pictures/ocean_wave.gif"
        | "home/wmos/pictures/ocean_pacific.jpg" => {
            Some(String::from("home/wmos/Pictures/ocean_pacific.jpg"))
        }
        "cupertino"
        | "dolomites"
        | "tekapo"
        | "home/wmos/pictures/cupertino.png"
        | "home/wmos/pictures/cupertino.bmp"
        | "home/wmos/pictures/cupertino_alpine.jpg"
        | "system/library/desktop pictures/sequoia.png"
        | "usr/share/backgrounds/wmos-linux.png"
        | "usr/share/backgrounds/wmos-linux.jpg" => {
            Some(String::from("home/wmos/Pictures/cupertino_alpine.jpg"))
        }
        "silk"
        | "ios18"
        | "ios"
        | "cosmic"
        | "nebula"
        | "home/wmos/pictures/ios18_silk.jpg" => {
            Some(String::from("home/wmos/Pictures/ios18_silk.jpg"))
        }
        "paint" | "paint.png" | "home/wmos/pictures/paint.bmp" => {
            Some(String::from("home/wmos/Pictures/paint.png"))
        }
        _ => Some(String::from(norm)),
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

/// Seeds ONLY the 6 crisp full-resolution (4K UHD / 1080p FHD) studio photography masters
/// into `/home/wmos/Pictures/` plus system desktop background paths, and restores `/disk/wall.cfg`.
/// Zero crude downscaled BMPs, dithered PNGs, posterized GIFs, or synthetic pictures.
pub fn init() {
    // 1. Seed the 6 native 4K UHD & Full HD Baseline SOF0 studio photographs (0-disk Live ISO safe)
    let _ = fs::write("home/wmos/Pictures/sequoia_4k.jpg", STUDIO_SEQUOIA_4K_JPG);
    let _ = fs::write("home/wmos/Pictures/sonoma_horizon.jpg", STUDIO_SONOMA_JPG);
    let _ = fs::write("home/wmos/Pictures/cupertino_alpine.jpg", STUDIO_CUPERTINO_JPG);
    let _ = fs::write("home/wmos/Pictures/ocean_pacific.jpg", STUDIO_OCEAN_JPG);
    let _ = fs::write("home/wmos/Pictures/aurora_hd.jpg", STUDIO_AURORA_JPG);
    let _ = fs::write("home/wmos/Pictures/ios18_silk.jpg", STUDIO_IOS18_SILK_JPG);

    // 2. System desktop background links (full-resolution studio JPEGs only)
    let _ = fs::write("System/Library/Desktop Pictures/Sequoia4K.jpg", STUDIO_SEQUOIA_4K_JPG);
    let _ = fs::write("usr/share/backgrounds/wmos-linux.jpg", STUDIO_CUPERTINO_JPG);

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

/// Cycles to the next built-in studio wallpaper preset (`sequoia`..`silk`..`gradient`).
pub fn cycle_preset() -> WallpaperInfo {
    const CYCLE_ORDER: [&str; 7] = [
        "sequoia",
        "sonoma",
        "aurora",
        "ocean",
        "cupertino",
        "silk",
        "gradient",
    ];
    let cur = info();
    let idx = if !cur.is_image || cur.source == "gradient" {
        6usize
    } else if cur.source.ends_with("sequoia_4k.jpg")
        || cur.source.ends_with("Sequoia4K.jpg")
        || cur.source.ends_with("sequoia.bmp")
    {
        0
    } else if cur.source.ends_with("sonoma_horizon.jpg")
        || cur.source.ends_with("sonoma.bmp")
        || cur.source.ends_with("alpine_sunset.jpg")
    {
        1
    } else if cur.source.ends_with("aurora_hd.jpg") || cur.source.ends_with("aurora.bmp") {
        2
    } else if cur.source.ends_with("ocean_pacific.jpg")
        || cur.source.ends_with("ocean.bmp")
        || cur.source.ends_with("ocean_wave.gif")
    {
        3
    } else if cur.source.ends_with("cupertino_alpine.jpg")
        || cur.source.ends_with("wmos-linux.jpg")
        || cur.source.ends_with("cupertino.png")
        || cur.source.ends_with("cupertino.bmp")
    {
        4
    } else if cur.source.ends_with("ios18_silk.jpg") {
        5
    } else {
        6
    };
    let next_name = CYCLE_ORDER[(idx + 1) % CYCLE_ORDER.len()];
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

#[inline]
fn corner_cov_4x4(r: usize, lx: usize, ly: usize) -> u8 {
    if r == 0 || lx >= r || ly >= r {
        return 255;
    }
    let r8 = (r as i64) * 8;
    let r8_sq = r8 * r8;
    let mut inside = 0u32;
    for sy in 0..4i64 {
        let py = (ly as i64) * 8 + sy * 2 + 1;
        let dy = r8 - py;
        let dy2 = dy * dy;
        for sx in 0..4i64 {
            let px = (lx as i64) * 8 + sx * 2 + 1;
            let dx = r8 - px;
            if dx * dx + dy2 <= r8_sq {
                inside += 1;
            }
        }
    }
    ((inside * 255 + 8) / 16) as u8
}

#[inline]
fn sequoia_aurora_vertical_16(v: i32) -> (i32, i32, i32) {
    // 4-stop Apple Sequoia twilight aurora ramp in <<4 fixed-point precision:
    // midnight sapphire -> luminous cobalt -> violet-indigo -> serene twilight slate.
    const STOPS: [(i32, i32, i32, i32); 4] = [
        (0, 9, 18, 44),
        (88, 18, 52, 108),
        (176, 38, 46, 106),
        (255, 15, 22, 42),
    ];
    let vc = v.clamp(0, 255);
    let (s0, s1) = if vc <= STOPS[1].0 {
        (STOPS[0], STOPS[1])
    } else if vc <= STOPS[2].0 {
        (STOPS[1], STOPS[2])
    } else {
        (STOPS[2], STOPS[3])
    };
    let span = (s1.0 - s0.0).max(1);
    let dt = vc - s0.0;
    let r16 = s0.1 * 16 + ((s1.1 - s0.1) * 16 * dt) / span;
    let g16 = s0.2 * 16 + ((s1.2 - s0.2) * 16 * dt) / span;
    let b16 = s0.3 * 16 + ((s1.3 - s0.3) * 16 * dt) / span;
    (r16, g16, b16)
}

#[inline]
fn mesh_bloom_weight(du: i32, dv: i32, rad_sq: i32) -> i32 {
    let d2 = du * du + dv * dv;
    if d2 >= rad_sq {
        return 0;
    }
    let t = ((rad_sq - d2) * 255) / rad_sq;
    (t * t) >> 8
}

#[inline]
fn sequoia_aurora_pixel(px: usize, py: usize, u: i32, v: i32, base: (i32, i32, i32)) -> Color {
    let w_cobalt = mesh_bloom_weight(u - 74, v - 94, 126 * 126);
    let w_violet = mesh_bloom_weight(u - 188, v - 134, 124 * 124);
    let w_teal = mesh_bloom_weight(u - 136, v - 66, 94 * 94);

    let r16 = base.0 + ((w_cobalt * 18 + w_violet * 84 + w_teal * 12) >> 4);
    let g16 = base.1 + ((w_cobalt * 68 + w_violet * 34 + w_teal * 62) >> 4);
    let b16 = base.2 + ((w_cobalt * 132 + w_violet * 126 + w_teal * 82) >> 4);

    let dither = BAYER4[py & 3][px & 3];
    Color::rgb(
        ((r16 + dither) >> 4).clamp(0, 255) as u8,
        ((g16 + dither) >> 4).clamp(0, 255) as u8,
        ((b16 + dither) >> 4).clamp(0, 255) as u8,
    )
}

fn pack_sequoia_aurora_cache(fb: &Framebuffer, w: usize, h: usize) -> Vec<u32> {
    let fi = fb.info();
    let total = w.saturating_mul(h);
    let mut pixels = Vec::with_capacity(total);
    let w_den = w.saturating_sub(1).max(1);
    let h_den = h.saturating_sub(1).max(1);
    let mut u_lut = Vec::with_capacity(w);
    for px in 0..w {
        u_lut.push(((px * 255) / w_den) as i32);
    }
    for py in 0..h {
        let v = ((py * 255) / h_den) as i32;
        let base = sequoia_aurora_vertical_16(v);
        for (px, &u) in u_lut.iter().enumerate() {
            let col = sequoia_aurora_pixel(px, py, u, v, base);
            pixels.push(col.pack(&fi));
        }
    }
    pixels
}

fn draw_sequoia_aurora_rect(
    fb: &mut Framebuffer,
    x: usize,
    y: usize,
    w: usize,
    h: usize,
    radius: usize,
) {
    if w == 0 || h == 0 {
        return;
    }
    let r = radius.min(w / 2).min(h / 2).min(48);
    let w_den = w.saturating_sub(1).max(1);
    let h_den = h.saturating_sub(1).max(1);
    for row in 0..h {
        let v = ((row * 255) / h_den) as i32;
        let base = sequoia_aurora_vertical_16(v);
        let py = y + row;
        let in_corner_y = r > 0 && (row < r || row + r >= h);
        let ly = if row < r { row } else { h.saturating_sub(1 + row) };
        for col_i in 0..w {
            let u = ((col_i * 255) / w_den) as i32;
            let px = x + col_i;
            let color = sequoia_aurora_pixel(px, py, u, v, base);
            if in_corner_y && (col_i < r || col_i + r >= w) {
                let lx = if col_i < r { col_i } else { w.saturating_sub(1 + col_i) };
                let cov = corner_cov_4x4(r, lx, ly);
                if cov == 255 {
                    fb.put_pixel(px, py, color);
                } else if cov > 0 {
                    fb.blend_pixel(px, py, color, cov);
                }
            } else {
                fb.put_pixel(px, py, color);
            }
        }
    }
}

/// Builds a distinct dramatic twilight-gold detail crop for the `"4k"` preset swatch
/// so it never looks duplicated next to `"sequoia"` in the Settings Gallery.
fn build_4k_detail_thumb(jpg_bytes: &[u8]) -> Option<WallpaperImage> {
    let hi = jpeg::decode_jpeg_to_dims(jpg_bytes, 160, 90).ok()?;
    if hi.width < 96 || hi.height < 54 {
        return Some(hi);
    }
    let crop_w = 96usize;
    let crop_h = 54usize;
    let x0 = (hi.width.saturating_sub(crop_w) * 3) / 5;
    let y0 = hi.height.saturating_sub(crop_h) / 4;
    let mut pixels = Vec::with_capacity(crop_w * crop_h);
    for dy in 0..crop_h {
        let srow = (y0 + dy) * hi.width + x0;
        for dx in 0..crop_w {
            let c = hi.pixels[srow + dx];
            // Subtle warm golden-hour UHD contrast lift so 4K swatch reads immediately distinct.
            let r = ((((c.r as i32 - 128) * 112) / 100) + 138).clamp(0, 255) as u8;
            let g = ((((c.g as i32 - 128) * 110) / 100) + 132).clamp(0, 255) as u8;
            let b = ((((c.b as i32 - 128) * 108) / 100) + 122).clamp(0, 255) as u8;
            pixels.push(Color::rgb(r, g, b));
        }
    }
    Some(WallpaperImage {
        width: crop_w,
        height: crop_h,
        src_width: hi.src_width,
        src_height: hi.src_height,
        format: hi.format,
        pixels,
    })
}

fn draw_4k_swatch_badge(fb: &mut Framebuffer, x: usize, y: usize, w: usize, h: usize) {
    if w < 26 || h < 14 {
        return;
    }
    let bw = 18usize;
    let bh = 10usize;
    let bx = x + w.saturating_sub(bw + 3);
    let by = y + 2;
    fb.fill_rounded_rect_alpha(bx, by, bw, bh, 3, Color::rgb(10, 14, 24), 192);
    fb.draw_rounded_rect_outline_alpha(bx, by, bw, bh, 3, Color::rgb(255, 224, 138), 118);

    // Crisp 3x5 '4' + 4x5 'K' micro-glyphs centered inside the badge pill
    const GLYPH_4: [u8; 5] = [0b101, 0b101, 0b111, 0b001, 0b001];
    const GLYPH_K: [u8; 5] = [0b1001, 0b1010, 0b1100, 0b1010, 0b1001];
    let fg = Color::rgb(255, 238, 178);
    let gx4 = bx + 4;
    let gxk = bx + 9;
    let gy0 = by + 2;
    for row in 0..5usize {
        for col in 0..3usize {
            if (GLYPH_4[row] & (1 << (2 - col))) != 0 {
                fb.put_pixel(gx4 + col, gy0 + row, fg);
            }
        }
        for col in 0..4usize {
            if (GLYPH_K[row] & (1 << (3 - col))) != 0 {
                fb.put_pixel(gxk + col, gy0 + row, fg);
            }
        }
    }
}

/// Draws a crisp lazily-cached real photographic miniature thumbnail for a built-in wallpaper card.
pub fn render_preset_swatch(fb: &mut Framebuffer, preset: &str, x: usize, y: usize, w: usize, h: usize) {
    if let Some((slot, jpg_bytes)) = preset_thumb_slot(preset) {
        let cached = {
            let mut g = IrqGuard::acquire(&WALL);
            g.state_mut().preset_thumbs[slot].clone()
        };
        let thumb_opt = if cached.is_some() {
            cached
        } else {
            let decoded = if slot == 6 {
                build_4k_detail_thumb(jpg_bytes)
            } else {
                jpeg::decode_jpeg_to_dims(jpg_bytes, 96, 54).ok()
            };
            if let Some(ref im) = decoded {
                let mut g = IrqGuard::acquire(&WALL);
                g.state_mut().preset_thumbs[slot] = Some(im.clone());
            }
            decoded
        };
        if let Some(ref thumb) = thumb_opt {
            fb.blit_rgb_thumbnail(x, y, w, h, thumb.width, thumb.height, &thumb.pixels);
            if slot == 6 {
                draw_4k_swatch_badge(fb, x, y, w, h);
            }
            return;
        }
    }
    // Lush Bayer-dithered Sequoia Mesh Aurora gradient swatch (for "gradient" preset or fallback)
    draw_sequoia_aurora_rect(fb, x, y, w, h, 5);
}

/// Self-test verifying `v78.0.0` studio photographic preset thumbnail decode & caching.
pub fn gallery_thumb_selftest() -> bool {
    match jpeg::decode_jpeg_to_dims(STUDIO_OCEAN_JPG, 96, 54) {
        Ok(im) => im.width == 96 && im.height == 54 && im.pixels.len() == 96 * 54,
        Err(_) => false,
    }
}

/// Self-test verifying `v78.0.0` pure-integer area/box downsampling in PNG, GIF, and BMP decoders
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
        let pixels = if let Some(ref img) = st.image {
            fb.pack_bilinear_rgb_image(
                w,
                h,
                img.width,
                img.height,
                &img.pixels,
                st.fit.as_u8(),
            )
        } else if st.source == "gradient" {
            pack_sequoia_aurora_cache(fb, w, h)
        } else {
            return None;
        };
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
    if let Some(ref img) = st.image {
        fb.blit_rgb_thumbnail(dx, dy, dw, dh, img.width, img.height, &img.pixels);
        return true;
    }
    if st.source == "gradient" {
        drop(g);
        draw_sequoia_aurora_rect(fb, dx, dy, dw, dh, 4);
        return true;
    }
    false
}

/// Draws a smooth pure-integer quadratic-falloff twilight-indigo protective scrim across
/// the top (`0..top_h`) and bottom (`(fb_h - bot_h)..fb_h`) edges for menu bar, status bar,
/// Dynamic Island, and Dock legibility over any photographic wallpaper.
#[allow(dead_code)]
pub fn draw_protective_scrim(
    fb: &mut Framebuffer,
    top_h: usize,
    top_alpha: u8,
    bot_h: usize,
    bot_alpha: u8,
) {
    let fb_w = fb.width();
    let fb_h = fb.height();
    if fb_w == 0 || fb_h == 0 {
        return;
    }

    if top_h > 0 && top_alpha > 0 {
        let th = top_h.min(fb_h);
        let den = (th as u64).saturating_mul(th as u64);
        let half = den >> 1;
        for y in 0..th {
            let rem = (th - y) as u64;
            let a = (((top_alpha as u64) * rem * rem + half) / den).min(255) as u8;
            if a > 0 {
                fb.fill_rect_alpha(0, y, fb_w, 1, PROTECTIVE_SCRIM_COLOR, a);
            }
        }
    }

    if bot_h > 0 && bot_alpha > 0 {
        let bh = bot_h.min(fb_h);
        let bot_start = fb_h - bh;
        let den = (bh as u64).saturating_mul(bh as u64);
        let half = den >> 1;
        for row in 0..bh {
            let t = (row + 1) as u64;
            let a = (((bot_alpha as u64) * t * t + half) / den).min(255) as u8;
            if a > 0 {
                fb.fill_rect_alpha(0, bot_start + row, fb_w, 1, PROTECTIVE_SCRIM_COLOR, a);
            }
        }
    }
}

fn cached_album_art_thumb() -> Option<Arc<WallpaperImage>> {
    {
        let guard = ALBUM_THUMB_CACHE.lock();
        if let Some(ref img) = *guard {
            return Some(Arc::clone(img));
        }
    }
    // Decode outside all spinlocks, then publish into the subsystem cache.
    let decoded = jpeg::decode_jpeg_to_dims(STUDIO_ALBUM_ART_JPG, 64, 64).ok()?;
    let arc = Arc::new(decoded);
    let mut guard = ALBUM_THUMB_CACHE.lock();
    if let Some(ref existing) = *guard {
        return Some(Arc::clone(existing));
    }
    *guard = Some(Arc::clone(&arc));
    Some(arc)
}

#[inline]
fn sample_bilinear_rgb(img: &WallpaperImage, sx_fp8: usize, sy_fp8: usize) -> Color {
    let x0 = (sx_fp8 >> 8).min(img.width.saturating_sub(1));
    let y0 = (sy_fp8 >> 8).min(img.height.saturating_sub(1));
    let x1 = (x0 + 1).min(img.width.saturating_sub(1));
    let y1 = (y0 + 1).min(img.height.saturating_sub(1));
    let fx = (sx_fp8 & 0xFF) as u32;
    let fy = (sy_fp8 & 0xFF) as u32;
    let inv_x = 256 - fx;
    let inv_y = 256 - fy;

    let c00 = img.pixels[y0 * img.width + x0];
    let c10 = img.pixels[y0 * img.width + x1];
    let c01 = img.pixels[y1 * img.width + x0];
    let c11 = img.pixels[y1 * img.width + x1];

    let w00 = inv_x * inv_y;
    let w10 = fx * inv_y;
    let w01 = inv_x * fy;
    let w11 = fx * fy;

    let r = ((c00.r as u32 * w00 + c10.r as u32 * w10 + c01.r as u32 * w01 + c11.r as u32 * w11 + 32_768) >> 16) as u8;
    let g = ((c00.g as u32 * w00 + c10.g as u32 * w10 + c01.g as u32 * w01 + c11.g as u32 * w11 + 32_768) >> 16) as u8;
    let b = ((c00.b as u32 * w00 + c10.b as u32 * w10 + c01.b as u32 * w01 + c11.b as u32 * w11 + 32_768) >> 16) as u8;
    Color::rgb(r, g, b)
}

/// Lazily decodes `album_sequoia_nocturne.jpg` once into a cached `64x64` RGB thumbnail and
/// blits it bilinear-scaled with anti-aliased rounded clipping and a subtle `1px` specular rim.
#[allow(dead_code)]
pub fn draw_album_art_thumb(
    fb: &mut Framebuffer,
    x: usize,
    y: usize,
    w: usize,
    h: usize,
    radius: usize,
) -> bool {
    if w == 0 || h == 0 {
        return false;
    }
    let Some(thumb) = cached_album_art_thumb() else {
        return false;
    };
    if thumb.width == 0 || thumb.height == 0 || thumb.pixels.len() < thumb.width * thumb.height {
        return false;
    }

    // Cover-fit source rectangle inside thumb so non-square destinations never distort art.
    let (crop_x, crop_y, crop_w, crop_h) = if thumb.width * h >= thumb.height * w {
        let cw = ((thumb.height * w) / h).clamp(1, thumb.width);
        ((thumb.width - cw) / 2, 0usize, cw, thumb.height)
    } else {
        let ch = ((thumb.width * h) / w).clamp(1, thumb.height);
        (0usize, (thumb.height - ch) / 2, thumb.width, ch)
    };

    let r = radius.min(w / 2).min(h / 2).min(48);
    let max_sx_span = crop_w.saturating_sub(1).saturating_mul(256);
    let max_sy_span = crop_h.saturating_sub(1).saturating_mul(256);
    let dw_den = w.saturating_sub(1).max(1);
    let dh_den = h.saturating_sub(1).max(1);

    for row in 0..h {
        let sy_fp8 = (crop_y << 8) + (row * max_sy_span) / dh_den;
        let py = y + row;
        let in_corner_y = r > 0 && (row < r || row + r >= h);
        let ly = if row < r { row } else { h.saturating_sub(1 + row) };
        for col_i in 0..w {
            let px = x + col_i;
            let cov = if in_corner_y && (col_i < r || col_i + r >= w) {
                let lx = if col_i < r { col_i } else { w.saturating_sub(1 + col_i) };
                corner_cov_4x4(r, lx, ly)
            } else {
                255
            };
            if cov == 0 {
                continue;
            }
            let sx_fp8 = (crop_x << 8) + (col_i * max_sx_span) / dw_den;
            let c = sample_bilinear_rgb(&thumb, sx_fp8, sy_fp8);
            if cov == 255 {
                fb.put_pixel(px, py, c);
            } else {
                fb.blend_pixel(px, py, c, cov);
            }
        }
    }

    fb.draw_rounded_rect_outline_alpha(x, y, w, h, r, Color::rgb(255, 255, 255), 38);
    if w > r * 2 + 4 && h > 4 {
        fb.fill_rect_alpha(x + r, y + 1, w - r * 2, 1, Color::rgb(255, 255, 255), 28);
    }
    true
}

/// Self-test verifying `v78.0.0` protective scrim, cached album-art thumbnail, Kiosk luxury
/// layout & luminance uniformity, and Media Player segmented control / Unicode ellipsis polish.
#[allow(dead_code)]
pub fn wallpaper_kiosk_v73_selftest() -> bool {
    use crate::boot_info::FramebufferInfo;

    // 1. Protective scrim check: darkens top & bottom edges smoothly, leaves middle untouched
    let scrim_ok = {
        let w = 160usize;
        let h = 120usize;
        let mut vram = alloc::vec![0u32; w * h];
        let info = FramebufferInfo {
            addr: vram.as_mut_ptr() as *mut u8,
            width: w,
            height: h,
            pitch: w * 4,
            bpp: 32,
            red_mask_size: 8,
            red_mask_shift: 16,
            green_mask_size: 8,
            green_mask_shift: 8,
            blue_mask_size: 8,
            blue_mask_shift: 0,
        };
        let mut fb = Framebuffer::new(info);
        let bg = Color::rgb(184, 196, 214);
        fb.clear(bg);
        draw_protective_scrim(&mut fb, 32, 150, 32, 150);

        let luma = |c: Color| -> u32 {
            (c.r as u32 * 77 + c.g as u32 * 150 + c.b as u32 * 29) >> 8
        };
        let top0 = luma(fb.get_pixel(80, 0));
        let top16 = luma(fb.get_pixel(80, 16));
        let mid_px = fb.get_pixel(80, 60);
        let mid = luma(mid_px);
        let bot16 = luma(fb.get_pixel(80, 103));
        let bot0 = luma(fb.get_pixel(80, 119));

        mid_px == bg
            && top0 < top16
            && top16 < mid
            && bot0 < bot16
            && bot16 < mid
    };

    // 2. Cached album art thumbnail check: decodes & renders colorful rounded artwork with transparent corners
    let album_art_ok = {
        let w = 64usize;
        let h = 64usize;
        let mut vram = alloc::vec![0u32; w * h];
        let info = FramebufferInfo {
            addr: vram.as_mut_ptr() as *mut u8,
            width: w,
            height: h,
            pitch: w * 4,
            bpp: 32,
            red_mask_size: 8,
            red_mask_shift: 16,
            green_mask_size: 8,
            green_mask_shift: 8,
            blue_mask_size: 8,
            blue_mask_shift: 0,
        };
        let mut fb = Framebuffer::new(info);
        let bg = Color::rgb(18, 28, 46);
        fb.clear(bg);

        let drawn = draw_album_art_thumb(&mut fb, 12, 12, 40, 40, 8);
        let corners_clear = fb.get_pixel(12, 12) == bg
            && fb.get_pixel(51, 12) == bg
            && fb.get_pixel(12, 51) == bg
            && fb.get_pixel(51, 51) == bg;

        let mut min_l = 255u32;
        let mut max_l = 0u32;
        let mut colorful = 0usize;
        let mut distinct = Vec::new();
        for py in 16..48usize {
            for px in 16..48usize {
                let c = fb.get_pixel(px, py);
                let l = (c.r as u32 * 77 + c.g as u32 * 150 + c.b as u32 * 29) >> 8;
                min_l = min_l.min(l);
                max_l = max_l.max(l);
                let chroma = c.r.abs_diff(c.g) as u32 + c.r.abs_diff(c.b) as u32 + c.g.abs_diff(c.b) as u32;
                if chroma >= 24 {
                    colorful += 1;
                }
                let q = ((c.r >> 4) as u16) << 8 | ((c.g >> 4) as u16) << 4 | (c.b >> 4) as u16;
                if distinct.len() < 48 && !distinct.contains(&q) {
                    distinct.push(q);
                }
            }
        }
        drawn && corners_clear && distinct.len() >= 12 && max_l.saturating_sub(min_l) >= 32 && colorful >= 64
    };

    // 3. Kiosk clean render & uniform left-column contrast check
    let kiosk_clean_ok = crate::gfx::kiosk::kiosk_v73_selftest();

    // 4. Media Player segmented control & Unicode ellipsis check
    let player_ui_ok = crate::gfx::player::player_v73_ui_selftest();

    if scrim_ok && album_art_ok && kiosk_clean_ok && player_ui_ok {
        serial_println!(
            "[wmos] wallpaper_kiosk_v73 selftest ok scrim=ok album_art=ok kiosk_clean=ok player_ui=ok"
        );
        true
    } else {
        serial_println!(
            "[wmos] wallpaper_kiosk_v73 selftest fail scrim={} album_art={} kiosk_clean={} player_ui={}",
            scrim_ok,
            album_art_ok,
            kiosk_clean_ok,
            player_ui_ok
        );
        false
    }
}

/// Parses a Baseline SOF0 JPEG header cleanly without decoding full pixel buffers.
/// Returns `Some((width, height))` only for valid Baseline SOF0 JPEGs (`0xFF 0xD8 0xFF`, non-progressive).
fn parse_jpeg_sof0_dims(bytes: &[u8]) -> Option<(u16, u16)> {
    if bytes.len() < 32 || bytes[0] != 0xFF || bytes[1] != 0xD8 || bytes[2] != 0xFF {
        return None;
    }
    let mut i = 2usize;
    let mut dims = None;
    while i + 1 < bytes.len() {
        if bytes[i] != 0xFF {
            i += 1;
            continue;
        }
        while i < bytes.len() && bytes[i] == 0xFF {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let marker = bytes[i];
        i += 1;
        if marker == 0xD8 || marker == 0xD9 || (0xD0..=0xD7).contains(&marker) || marker == 0x01 {
            continue;
        }
        if marker == 0xDA || i + 2 > bytes.len() {
            break;
        }
        let seg_len = u16::from_be_bytes([bytes[i], bytes[i + 1]]) as usize;
        if seg_len < 2 || i + seg_len > bytes.len() {
            return None;
        }
        if marker == 0xC2 {
            return None;
        }
        if marker == 0xC0 && seg_len >= 7 {
            let h = u16::from_be_bytes([bytes[i + 3], bytes[i + 4]]);
            let w = u16::from_be_bytes([bytes[i + 5], bytes[i + 6]]);
            dims = Some((w, h));
        }
        i = i.saturating_add(seg_len);
    }
    dims
}

/// Self-test verifying `v78.0.0` Clean Studio Photo System:
/// - Zero crude/dithered/low-res/duplicate pictures exist in `home/wmos/Pictures/`
/// - All 6 crisp Full-HD / 4K UHD Baseline SOF0 studio `.jpg` masters exist and are `>= 1920px` wide
#[allow(dead_code)]
pub fn clean_assets_v77_selftest() -> bool {
    const CRUDE_FORBIDDEN: [&str; 8] = [
        "home/wmos/Pictures/sequoia.bmp",
        "home/wmos/Pictures/sonoma.bmp",
        "home/wmos/Pictures/aurora.bmp",
        "home/wmos/Pictures/ocean.bmp",
        "home/wmos/Pictures/cupertino.png",
        "home/wmos/Pictures/ocean_wave.gif",
        "home/wmos/Pictures/alpine_sunset.jpg",
        "home/wmos/Pictures/paint.bmp",
    ];
    const STUDIO_REQUIRED: [&str; 6] = [
        "home/wmos/Pictures/sequoia_4k.jpg",
        "home/wmos/Pictures/sonoma_horizon.jpg",
        "home/wmos/Pictures/cupertino_alpine.jpg",
        "home/wmos/Pictures/ocean_pacific.jpg",
        "home/wmos/Pictures/aurora_hd.jpg",
        "home/wmos/Pictures/ios18_silk.jpg",
    ];

    let mut zero_crude = true;
    for &path in &CRUDE_FORBIDDEN {
        if fs::read(path).is_some() {
            zero_crude = false;
            break;
        }
    }

    let mut studio_6_ok = true;
    for &path in &STUDIO_REQUIRED {
        let ok = match fs::read(path) {
            Some(bytes) => match parse_jpeg_sof0_dims(&bytes) {
                Some((w, h)) => w >= 1920 && h >= 1080,
                None => false,
            },
            None => false,
        };
        if !ok {
            studio_6_ok = false;
            break;
        }
    }

    if zero_crude && studio_6_ok {
        serial_println!(
            "[wmos] clean_assets_v77 selftest ok zero_crude_pics=ok studio_6_fhd4k=ok"
        );
        true
    } else {
        serial_println!(
            "[wmos] clean_assets_v77 selftest fail zero_crude_pics={} studio_6_fhd4k={}",
            zero_crude,
            studio_6_ok
        );
        false
    }
}
