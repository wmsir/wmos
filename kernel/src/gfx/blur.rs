//! Pure-integer `#![no_std]` Liquid Glass backdrop blur & soft shadow compositor (`gfx/blur.rs`).
//!
//! Provides cache-friendly `O(W*H)` sliding-window separable box blur, 3-pass Gaussian blur
//! approximation, Apple Liquid Glass frosted translucent panel compositing with specular glass
//! rim highlights, and smooth Euclidean elevation drop shadows on `XRGB8888` (`&mut [u32]`)
//! buffers using strictly integer arithmetic (zero floating-point operations).

use alloc::vec;
use alloc::vec::Vec;

const MAX_BLUR_RADIUS: usize = 256;

#[inline]
fn clamp_region(
    buf_len: usize,
    stride: usize,
    x: usize,
    y: usize,
    w: usize,
    h: usize,
) -> Option<(usize, usize)> {
    if stride == 0 || w == 0 || h == 0 || buf_len == 0 {
        return None;
    }
    let buf_h = buf_len / stride;
    if x >= stride || y >= buf_h {
        return None;
    }
    let rw = w.min(stride - x);
    let rh = h.min(buf_h - y);
    if rw == 0 || rh == 0 {
        return None;
    }
    Some((rw, rh))
}

#[inline]
fn blend_xrgb(dst: u32, src_rgb: u32, alpha: u8) -> u32 {
    if alpha == 0 {
        return dst;
    }
    let top = dst & 0xFF00_0000;
    if alpha == 255 {
        return top | (src_rgb & 0x00FF_FFFF);
    }
    let a = alpha as u32;
    let inv = 255 - a;
    let sr = (src_rgb >> 16) & 0xFF;
    let sg = (src_rgb >> 8) & 0xFF;
    let sb = src_rgb & 0xFF;
    let dr = (dst >> 16) & 0xFF;
    let dg = (dst >> 8) & 0xFF;
    let db = dst & 0xFF;
    let r = (sr * a + dr * inv + 127) / 255;
    let g = (sg * a + dg * inv + 127) / 255;
    let b = (sb * a + db * inv + 127) / 255;
    top | (r << 16) | (g << 8) | b
}

#[inline]
fn darken_xrgb(dst: u32, alpha: u8) -> u32 {
    if alpha == 0 {
        return dst;
    }
    let top = dst & 0xFF00_0000;
    if alpha == 255 {
        return top;
    }
    let keep = (255 - alpha) as u32;
    let r = (((dst >> 16) & 0xFF) * keep + 127) / 255;
    let g = (((dst >> 8) & 0xFF) * keep + 127) / 255;
    let b = ((dst & 0xFF) * keep + 127) / 255;
    top | (r << 16) | (g << 8) | b
}

#[inline]
fn isqrt_u64(n: u64) -> u64 {
    if n < 2 {
        return n;
    }
    let mut x = 1u64 << ((65 - n.leading_zeros()) >> 1);
    loop {
        let next = (x + n / x) >> 1;
        if next >= x {
            return x;
        }
        x = next;
    }
}

/// Performs one separable sliding-window horizontal + vertical box blur pass using caller-provided
/// scratch buffers so multi-pass blurs avoid repeated heap allocations.
fn box_blur_pass_scratch(
    buf: &mut [u32],
    stride: usize,
    x: usize,
    y: usize,
    rw: usize,
    rh: usize,
    radius: usize,
    tmp: &mut [u32],
    col_r: &mut [u64],
    col_g: &mut [u64],
    col_b: &mut [u64],
) {
    let r = radius.min(MAX_BLUR_RADIUS);
    if r == 0 {
        return;
    }
    let diam = (2 * r + 1) as u64;
    // Exact Q32 reciprocal: since `diam` is always odd and <= 513,
    // `((sum * recip + (1 << 31)) >> 32)` is bit-exact with `(sum + diam / 2) / diam`.
    let recip = ((1u64 << 32) + (diam >> 1)) / diam;
    let round_bias = 1u64 << 31;

    // 1. Horizontal sliding-window pass (`buf` -> `tmp`, linear row access).
    let last_x = rw - 1;
    let right_init_end = r.min(last_x);
    let right_tail_count = (r - right_init_end) as u64;
    let left_init_count = (r + 1) as u64;

    for ry in 0..rh {
        let src_base = (y + ry) * stride + x;
        let dst_base = ry * rw;
        let first = buf[src_base];
        let mut sr = ((first >> 16) & 0xFF) as u64 * left_init_count;
        let mut sg = ((first >> 8) & 0xFF) as u64 * left_init_count;
        let mut sb = (first & 0xFF) as u64 * left_init_count;

        for i in 1..=right_init_end {
            let p = buf[src_base + i];
            sr += ((p >> 16) & 0xFF) as u64;
            sg += ((p >> 8) & 0xFF) as u64;
            sb += (p & 0xFF) as u64;
        }
        if right_tail_count > 0 {
            let last = buf[src_base + last_x];
            sr += ((last >> 16) & 0xFF) as u64 * right_tail_count;
            sg += ((last >> 8) & 0xFF) as u64 * right_tail_count;
            sb += (last & 0xFF) as u64 * right_tail_count;
        }

        for rx in 0..rw {
            let out_r = ((sr * recip + round_bias) >> 32).min(255) as u32;
            let out_g = ((sg * recip + round_bias) >> 32).min(255) as u32;
            let out_b = ((sb * recip + round_bias) >> 32).min(255) as u32;
            let top = buf[src_base + rx] & 0xFF00_0000;
            tmp[dst_base + rx] = top | (out_r << 16) | (out_g << 8) | out_b;

            let out_p = buf[src_base + rx.saturating_sub(r)];
            let in_p = buf[src_base + (rx + r + 1).min(last_x)];
            sr = sr + (((in_p >> 16) & 0xFF) as u64) - (((out_p >> 16) & 0xFF) as u64);
            sg = sg + (((in_p >> 8) & 0xFF) as u64) - (((out_p >> 8) & 0xFF) as u64);
            sb = sb + ((in_p & 0xFF) as u64) - ((out_p & 0xFF) as u64);
        }
    }

    // 2. Vertical sliding-window pass (`tmp` -> `buf`, row-major sequential access).
    let last_y = rh - 1;
    let bot_init_end = r.min(last_y);
    let bot_tail_count = (r - bot_init_end) as u64;

    for rx in 0..rw {
        let p0 = tmp[rx];
        col_r[rx] = ((p0 >> 16) & 0xFF) as u64 * left_init_count;
        col_g[rx] = ((p0 >> 8) & 0xFF) as u64 * left_init_count;
        col_b[rx] = (p0 & 0xFF) as u64 * left_init_count;
    }
    for row in 1..=bot_init_end {
        let off = row * rw;
        for rx in 0..rw {
            let p = tmp[off + rx];
            col_r[rx] += ((p >> 16) & 0xFF) as u64;
            col_g[rx] += ((p >> 8) & 0xFF) as u64;
            col_b[rx] += (p & 0xFF) as u64;
        }
    }
    if bot_tail_count > 0 {
        let off = last_y * rw;
        for rx in 0..rw {
            let p = tmp[off + rx];
            col_r[rx] += ((p >> 16) & 0xFF) as u64 * bot_tail_count;
            col_g[rx] += ((p >> 8) & 0xFF) as u64 * bot_tail_count;
            col_b[rx] += (p & 0xFF) as u64 * bot_tail_count;
        }
    }

    for ry in 0..rh {
        let dst_base = (y + ry) * stride + x;
        let out_off = ry.saturating_sub(r) * rw;
        let in_off = (ry + r + 1).min(last_y) * rw;
        for rx in 0..rw {
            let out_r = ((col_r[rx] * recip + round_bias) >> 32).min(255) as u32;
            let out_g = ((col_g[rx] * recip + round_bias) >> 32).min(255) as u32;
            let out_b = ((col_b[rx] * recip + round_bias) >> 32).min(255) as u32;
            let top = buf[dst_base + rx] & 0xFF00_0000;
            buf[dst_base + rx] = top | (out_r << 16) | (out_g << 8) | out_b;

            let out_p = tmp[out_off + rx];
            let in_p = tmp[in_off + rx];
            col_r[rx] = col_r[rx] + (((in_p >> 16) & 0xFF) as u64) - (((out_p >> 16) & 0xFF) as u64);
            col_g[rx] = col_g[rx] + (((in_p >> 8) & 0xFF) as u64) - (((out_p >> 8) & 0xFF) as u64);
            col_b[rx] = col_b[rx] + ((in_p & 0xFF) as u64) - ((out_p & 0xFF) as u64);
        }
    }
}

/// Fast `O(W*H)` pure-integer separable sliding-window box blur on an `XRGB8888` rectangular region.
#[allow(dead_code)]
pub fn box_blur_region(
    buf: &mut [u32],
    stride: usize,
    x: usize,
    y: usize,
    w: usize,
    h: usize,
    radius: usize,
) {
    if radius == 0 {
        return;
    }
    let (rw, rh) = match clamp_region(buf.len(), stride, x, y, w, h) {
        Some(dims) => dims,
        None => return,
    };
    let total = match rw.checked_mul(rh) {
        Some(n) => n,
        None => return,
    };
    let mut tmp = vec![0u32; total];
    let mut col_r = vec![0u64; rw];
    let mut col_g = vec![0u64; rw];
    let mut col_b = vec![0u64; rw];
    box_blur_pass_scratch(
        buf, stride, x, y, rw, rh, radius, &mut tmp, &mut col_r, &mut col_g, &mut col_b,
    );
}

/// Fast `O(W*H)` 3-pass separable box blur approximating a true Gaussian kernel on an `XRGB8888` region.
#[allow(dead_code)]
pub fn gaussian_blur_3pass(
    buf: &mut [u32],
    stride: usize,
    x: usize,
    y: usize,
    w: usize,
    h: usize,
    radius: usize,
) {
    if radius == 0 {
        return;
    }
    let (rw, rh) = match clamp_region(buf.len(), stride, x, y, w, h) {
        Some(dims) => dims,
        None => return,
    };
    let total = match rw.checked_mul(rh) {
        Some(n) => n,
        None => return,
    };
    let mut tmp = vec![0u32; total];
    let mut col_r = vec![0u64; rw];
    let mut col_g = vec![0u64; rw];
    let mut col_b = vec![0u64; rw];
    for _ in 0..3 {
        box_blur_pass_scratch(
            buf, stride, x, y, rw, rh, radius, &mut tmp, &mut col_r, &mut col_g, &mut col_b,
        );
    }
}

/// Apple Liquid Glass frosted translucent panel compositor: applies 3-pass Gaussian backdrop blur,
/// composites translucent glass tint (`tint_rgb`, `tint_alpha`), and optionally adds a specular
/// glass top sheen + refractive border highlight.
#[allow(dead_code)]
#[allow(clippy::too_many_arguments)]
pub fn apply_liquid_glass(
    buf: &mut [u32],
    stride: usize,
    x: usize,
    y: usize,
    w: usize,
    h: usize,
    radius: usize,
    tint_rgb: u32,
    tint_alpha: u8,
    border_highlight: bool,
) {
    let (rw, rh) = match clamp_region(buf.len(), stride, x, y, w, h) {
        Some(dims) => dims,
        None => return,
    };
    if radius > 0 {
        gaussian_blur_3pass(buf, stride, x, y, rw, rh, radius);
    }

    let tint = tint_rgb & 0x00FF_FFFF;
    for ry in 0..rh {
        let row_base = (y + ry) * stride + x;
        for rx in 0..rw {
            let mut px = blend_xrgb(buf[row_base + rx], tint, tint_alpha);
            if border_highlight && rw >= 3 && rh >= 3 {
                if ry == 0 {
                    // Crisp top specular glass bevel highlight.
                    px = blend_xrgb(px, 0x00FF_FFFF, 112);
                } else if ry == 1 && rx > 0 && rx + 1 < rw {
                    // Soft secondary inner top refraction sheen.
                    px = blend_xrgb(px, 0x00FF_FFFF, 36);
                } else if ry + 1 == rh {
                    // Subtle lower refractive glass rim.
                    px = blend_xrgb(px, 0x00FF_FFFF, 32);
                } else if rx == 0 || rx + 1 == rw {
                    // Luminous side edge rim.
                    px = blend_xrgb(px, 0x00FF_FFFF, 56);
                }
            }
            buf[row_base + rx] = px;
        }
    }
}

/// Renders a smooth elevation drop shadow around panel rectangle `(x, y, w, h)` with quadratic
/// Euclidean distance falloff up to `spread` pixels and peak opacity `max_alpha`.
/// Only modifies pixels outside `(x, y, w, h)` so translucent Liquid Glass panels remain unmuddied.
#[allow(dead_code)]
#[allow(clippy::too_many_arguments)]
pub fn draw_soft_shadow(
    buf: &mut [u32],
    stride: usize,
    x: usize,
    y: usize,
    w: usize,
    h: usize,
    spread: usize,
    max_alpha: u8,
) {
    if stride == 0 || w == 0 || h == 0 || spread == 0 || max_alpha == 0 || buf.is_empty() {
        return;
    }
    let buf_h = buf.len() / stride;
    if buf_h == 0 {
        return;
    }

    let y_off = (spread / 4).min(6);
    let min_x = x.saturating_sub(spread);
    let min_y = y.saturating_sub(spread);
    let max_x = x.saturating_add(w).saturating_add(spread).min(stride);
    let max_y = y
        .saturating_add(h)
        .saturating_add(spread)
        .saturating_add(y_off)
        .min(buf_h);
    if min_x >= max_x || min_y >= max_y {
        return;
    }

    let panel_x1 = x.saturating_add(w);
    let panel_y1 = y.saturating_add(h);
    let caster_x0 = x as i64;
    let caster_x1 = (panel_x1.saturating_sub(1)) as i64;
    let caster_y0 = (y.saturating_add(y_off)) as i64;
    let caster_y1 = (panel_y1.saturating_sub(1).saturating_add(y_off)) as i64;

    // Q8 fixed-point distance (`256` = 1 pixel), fade to zero at `spread + 1` pixels.
    let spread_fp = ((spread as i64) + 1) * 256;

    for py in min_y..max_y {
        let py_i = py as i64;
        let dy = if py_i < caster_y0 {
            caster_y0 - py_i
        } else if py_i > caster_y1 {
            py_i - caster_y1
        } else {
            0
        };
        let dy2_fp = (dy as u64).saturating_mul(dy as u64).saturating_mul(65536);
        let row_base = py * stride;

        for px in min_x..max_x {
            // Keep interior of the elevated panel untouched (supports Liquid Glass cutout).
            if px >= x && px < panel_x1 && py >= y && py < panel_y1 {
                continue;
            }
            let px_i = px as i64;
            let dx = if px_i < caster_x0 {
                caster_x0 - px_i
            } else if px_i > caster_x1 {
                px_i - caster_x1
            } else {
                0
            };
            let dist_fp = if dx == 0 {
                dy * 256
            } else if dy == 0 {
                dx * 256
            } else {
                let d2 = (dx as u64)
                    .saturating_mul(dx as u64)
                    .saturating_mul(65536)
                    .saturating_add(dy2_fp);
                isqrt_u64(d2) as i64
            };
            if dist_fp >= spread_fp {
                continue;
            }
            // Quadratic falloff `((spread_fp - dist_fp) / spread_fp)^2` in integer math.
            let t = ((spread_fp - dist_fp) * 256) / spread_fp;
            let weight = (t * t) >> 8; // 0..=256
            let alpha = ((max_alpha as i64 * weight + 128) >> 8).clamp(0, 255) as u8;
            if alpha > 0 {
                buf[row_base + px] = darken_xrgb(buf[row_base + px], alpha);
            }
        }
    }
}

/// Computes pure-integer Rec.601 luma (`0..=255`) of an `XRGB8888` pixel.
#[inline]
fn luma_xrgb(px: u32) -> u64 {
    let r = ((px >> 16) & 0xFF) as u64;
    let g = ((px >> 8) & 0xFF) as u64;
    let b = (px & 0xFF) as u64;
    (r * 77 + g * 150 + b * 29 + 128) >> 8
}

/// Returns `(mean_luma, variance_luma)` for rectangular region `(x, y, w, h)` in pure integer math.
fn region_luma_stats(buf: &[u32], stride: usize, x: usize, y: usize, w: usize, h: usize) -> (u64, u64) {
    let count = (w * h) as u64;
    if count == 0 {
        return (0, 0);
    }
    let mut sum = 0u64;
    for ry in 0..h {
        let base = (y + ry) * stride + x;
        for rx in 0..w {
            sum += luma_xrgb(buf[base + rx]);
        }
    }
    let mean = sum / count;
    let mut var_sum = 0u64;
    for ry in 0..h {
        let base = (y + ry) * stride + x;
        for rx in 0..w {
            let diff = luma_xrgb(buf[base + rx]).abs_diff(mean);
            var_sum += diff * diff;
        }
    }
    (mean, var_sum / count)
}

/// Pure-integer rectangular dirty region for incremental backdrop blur updates.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DirtyRect {
    pub x: usize,
    pub y: usize,
    pub w: usize,
    pub h: usize,
}

impl DirtyRect {
    #[inline]
    pub const fn new(x: usize, y: usize, w: usize, h: usize) -> Self {
        Self { x, y, w, h }
    }

    #[inline]
    pub const fn is_empty(self) -> bool {
        self.w == 0 || self.h == 0
    }

    #[inline]
    pub fn clamp_to(self, buf_w: usize, buf_h: usize) -> Option<Self> {
        if self.is_empty() || self.x >= buf_w || self.y >= buf_h {
            return None;
        }
        let rw = self.w.min(buf_w - self.x);
        let rh = self.h.min(buf_h - self.y);
        if rw == 0 || rh == 0 {
            None
        } else {
            Some(Self::new(self.x, self.y, rw, rh))
        }
    }

    #[inline]
    #[allow(dead_code)]
    pub fn union(self, other: Self) -> Self {
        if self.is_empty() {
            return other;
        }
        if other.is_empty() {
            return self;
        }
        let x0 = self.x.min(other.x);
        let y0 = self.y.min(other.y);
        let x1 = self.x.saturating_add(self.w).max(other.x.saturating_add(other.w));
        let y1 = self.y.saturating_add(self.h).max(other.y.saturating_add(other.h));
        Self::new(x0, y0, x1.saturating_sub(x0), y1.saturating_sub(y0))
    }
}

/// Integer HiDPI UI scale factor (`100%`, `150%`, or `200%`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum HidpiScale {
    #[default]
    Scale100,
    Scale150,
    Scale200,
}

impl HidpiScale {
    #[inline]
    #[allow(dead_code)]
    pub const fn pct(self) -> usize {
        match self {
            Self::Scale100 => 100,
            Self::Scale150 => 150,
            Self::Scale200 => 200,
        }
    }

    #[inline]
    #[allow(dead_code)]
    pub const fn from_pct(pct: usize) -> Option<Self> {
        match pct {
            100 => Some(Self::Scale100),
            150 => Some(Self::Scale150),
            200 => Some(Self::Scale200),
            _ => None,
        }
    }

    #[inline]
    pub const fn scale_px(self, logical_px: usize) -> usize {
        match self {
            Self::Scale100 => logical_px,
            Self::Scale150 => (logical_px * 3 + 1) / 2,
            Self::Scale200 => logical_px * 2,
        }
    }

    #[inline]
    pub const fn unscale_px(self, physical_px: usize) -> usize {
        match self {
            Self::Scale100 => physical_px,
            Self::Scale150 => (physical_px * 2 + 1) / 3,
            Self::Scale200 => physical_px / 2,
        }
    }
}

/// Applies separable sliding-window box blur strictly over non-empty dirty rectangles,
/// reusing a single scratch allocation across all rectangles. Returns total pixels processed.
#[allow(dead_code)]
pub fn box_blur_dirty_rects(
    buf: &mut [u32],
    stride: usize,
    dirty: &[DirtyRect],
    radius: usize,
) -> usize {
    if radius == 0 || stride == 0 || buf.is_empty() || dirty.is_empty() {
        return 0;
    }
    let buf_h = buf.len() / stride;
    if buf_h == 0 {
        return 0;
    }

    let mut max_pixels = 0usize;
    let mut max_w = 0usize;
    for rect in dirty {
        if let Some(c) = rect.clamp_to(stride, buf_h) {
            if let Some(area) = c.w.checked_mul(c.h) {
                max_pixels = max_pixels.max(area);
                max_w = max_w.max(c.w);
            }
        }
    }
    if max_pixels == 0 || max_w == 0 {
        return 0;
    }

    let mut tmp = vec![0u32; max_pixels];
    let mut col_r = vec![0u64; max_w];
    let mut col_g = vec![0u64; max_w];
    let mut col_b = vec![0u64; max_w];
    let mut processed = 0usize;

    for rect in dirty {
        if let Some(c) = rect.clamp_to(stride, buf_h) {
            if let Some(area) = c.w.checked_mul(c.h) {
                box_blur_pass_scratch(
                    buf,
                    stride,
                    c.x,
                    c.y,
                    c.w,
                    c.h,
                    radius,
                    &mut tmp[..area],
                    &mut col_r[..c.w],
                    &mut col_g[..c.w],
                    &mut col_b[..c.w],
                );
                processed = processed.saturating_add(area);
            }
        }
    }
    processed
}

/// Computes pure-integer Rec.601 mean luminance (`0..=255`) for a clamped region.
#[allow(dead_code)]
pub fn region_mean_luma(buf: &[u32], stride: usize, x: usize, y: usize, w: usize, h: usize) -> u8 {
    let Some((rw, rh)) = clamp_region(buf.len(), stride, x, y, w, h) else {
        return 0;
    };
    let (mean, _) = region_luma_stats(buf, stride, x, y, rw, rh);
    mean.min(255) as u8
}

/// Chooses a high-legibility Vibrancy foreground text RGB (`0xRRGGBB`) for a glass backdrop luma.
#[inline]
pub const fn vibrancy_text_color(bg_luma: u8, high_contrast: bool) -> u32 {
    if bg_luma >= 140 {
        if high_contrast {
            0x000B_0F17
        } else {
            0x0018_202C
        }
    } else if high_contrast {
        0x00FF_FFFF
    } else {
        0x00F1_F5F9
    }
}

/// Applies dirty-rect backdrop blur + Liquid Glass tint + specular rim and returns the
/// contrast-matched Vibrancy foreground text RGB (`0xRRGGBB`).
#[allow(dead_code)]
pub fn apply_vibrancy_backdrop(
    buf: &mut [u32],
    stride: usize,
    rect: DirtyRect,
    radius: usize,
    tint_rgb: u32,
    tint_alpha: u8,
) -> u32 {
    if rect.is_empty() || stride == 0 || buf.is_empty() {
        return vibrancy_text_color(0, true);
    }
    apply_liquid_glass(
        buf,
        stride,
        rect.x,
        rect.y,
        rect.w,
        rect.h,
        radius,
        tint_rgb,
        tint_alpha,
        true,
    );
    let mean = region_mean_luma(buf, stride, rect.x, rect.y, rect.w, rect.h);
    vibrancy_text_color(mean, false)
}

/// Self-test verifying 3-pass Gaussian blur variance reduction on a high-contrast checkerboard,
/// Apple Liquid Glass tint luminance & specular rim bounds, and soft shadow monotonic falloff.
#[allow(dead_code)]
pub fn blur_selftest() -> bool {
    const W: usize = 64;
    const H: usize = 64;

    // 1. High-contrast 4x4 checkerboard (`0x00FFFFFF` / `0x00000000`).
    let mut checker: Vec<u32> = vec![0u32; W * H];
    for y in 0..H {
        for x in 0..W {
            checker[y * W + x] = if ((x / 4) + (y / 4)) & 1 == 0 {
                0x00FF_FFFF
            } else {
                0x0000_0000
            };
        }
    }
    let (pre_mean, pre_var) = region_luma_stats(&checker, W, 16, 16, 32, 32);
    if !(120..=135).contains(&pre_mean) || pre_var < 14_000 {
        return false;
    }

    // 2. 3-pass Gaussian blur on `(8, 8, 48, 48)` with radius 4.
    let mut blurred = checker.clone();
    let corner_before = blurred[0];
    gaussian_blur_3pass(&mut blurred, W, 8, 8, 48, 48, 4);
    // Region isolation: pixels outside `(8, 8, 48, 48)` must remain untouched.
    if blurred[0] != corner_before || blurred[(H - 1) * W + (W - 1)] != checker[(H - 1) * W + (W - 1)]
    {
        return false;
    }
    let (post_mean, post_var) = region_luma_stats(&blurred, W, 16, 16, 32, 32);
    // Energy conservation (~127) and >95% variance reduction.
    if !(115..=140).contains(&post_mean) || post_var > 400 || post_var * 30 >= pre_var {
        return false;
    }

    // 3. Liquid Glass frosted panel over high-contrast checkerboard.
    let mut glass = checker.clone();
    let tint_rgb = 0x00E8_F2FF; // bright frost tint (luma ~240)
    let tint_alpha = 140u8;
    apply_liquid_glass(&mut glass, W, 12, 12, 40, 40, 4, tint_rgb, tint_alpha, true);
    // Interior `(18, 18, 28, 28)` excludes specular rims and edge clamping.
    let (glass_mean, glass_var) = region_luma_stats(&glass, W, 18, 18, 28, 28);
    // Expected luma: `(240 * 140 + 127 * 115) / 255 ≈ 189`.
    if !(168..=212).contains(&glass_mean) || glass_var > 250 {
        return false;
    }
    // Top specular glass highlight row `(y = 12)` must be brighter than frosted interior.
    let (rim_mean, _) = region_luma_stats(&glass, W, 16, 12, 32, 1);
    if rim_mean <= glass_mean + 8 {
        return false;
    }

    // 4. Soft elevation drop shadow on a bright uniform surface.
    let bg = 0x00DC_E4EC;
    let mut shadow_buf = vec![bg; W * H];
    draw_soft_shadow(&mut shadow_buf, W, 16, 16, 32, 32, 6, 160);
    // Panel interior must stay untouched.
    if shadow_buf[24 * W + 24] != bg || shadow_buf[16 * W + 16] != bg {
        return false;
    }
    // Far outside spread must stay untouched.
    if shadow_buf[0] != bg || shadow_buf[63 * W + 63] != bg {
        return false;
    }
    // Monotonic shadow fade moving downward away from panel bottom (`y = 48`).
    let near_luma = luma_xrgb(shadow_buf[48 * W + 32]);
    let mid_luma = luma_xrgb(shadow_buf[51 * W + 32]);
    let far_luma = luma_xrgb(shadow_buf[58 * W + 32]);
    let bg_luma = luma_xrgb(bg);
    if !(near_luma < mid_luma && mid_luma < far_luma && far_luma == bg_luma && near_luma + 40 < bg_luma)
    {
        return false;
    }

    // 5. Solid-color exactness check for single-pass `box_blur_region` + degenerate safety checks.
    let mut solid = vec![0x004A_7BC2u32; 16 * 16];
    box_blur_region(&mut solid, 16, 2, 2, 12, 12, 3);
    if !solid.iter().all(|&px| px == 0x004A_7BC2) {
        return false;
    }

    let mut tiny = vec![0x0011_2233u32; 16];
    box_blur_region(&mut tiny, 4, 0, 0, 4, 4, 0);
    box_blur_region(&mut tiny, 4, 10, 10, 4, 4, 3);
    box_blur_region(&mut tiny, 0, 0, 0, 4, 4, 2);
    apply_liquid_glass(&mut tiny, 4, 0, 0, 4, 4, 8, 0x00FF_FFFF, 64, true);
    draw_soft_shadow(&mut tiny, 4, 1, 1, 2, 2, 2, 128);

    true
}
