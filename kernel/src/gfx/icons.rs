//! Pure-integer Apple macOS Sequoia / iOS 18 analytical SDF squircle icons, desktop artwork,
//! and silky-smooth menu bar & media micro-glyphs (`#![no_std]`, zero floats).

use alloc::vec::Vec;
use core::sync::atomic::{AtomicU64, Ordering};

use crate::arch::sync::{TicketSpinLock, LOCK_LEVEL_SUBSYSTEM};
use crate::boot_info::FramebufferInfo;
use crate::gfx::color::{self, Color};
use crate::gfx::fb::{self, Framebuffer};
use crate::gfx::shortcuts::{DesktopShortcut, ShortcutTarget};
use crate::gfx::wallpaper;

const MAX_ICON_CACHE_SLOTS: usize = 48;
const MAX_ICON_CACHE_SIZE: usize = 68;

static ICON_CACHE_HITS: AtomicU64 = AtomicU64::new(0);
static ICON_CACHE_MISSES: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Copy, PartialEq, Eq)]
struct IconCacheKey {
    app_idx: u8,
    size: u16,
    day_key: u16,
}

struct IconCacheSlot {
    key: Option<IconCacheKey>,
    pad_x: u16,
    pad_top: u16,
    w: u16,
    h: u16,
    pixels: Vec<u32>,
}

impl IconCacheSlot {
    const fn empty() -> Self {
        Self {
            key: None,
            pad_x: 0,
            pad_top: 0,
            w: 0,
            h: 0,
            pixels: Vec::new(),
        }
    }
}

struct IconSpriteCache {
    slots: [IconCacheSlot; MAX_ICON_CACHE_SLOTS],
    next_slot: usize,
}

impl IconSpriteCache {
    const fn new() -> Self {
        Self {
            slots: [const { IconCacheSlot::empty() }; MAX_ICON_CACHE_SLOTS],
            next_slot: 0,
        }
    }

    fn find(&self, key: &IconCacheKey) -> Option<usize> {
        for (i, slot) in self.slots.iter().enumerate() {
            if slot.key.as_ref() == Some(key) {
                return Some(i);
            }
        }
        None
    }

    /// Inserts a pre-rasterized sprite and returns any displaced buffer so deallocation happens
    /// strictly outside the spinlock (`lockstats viol=0`).
    fn insert(
        &mut self,
        key: IconCacheKey,
        pad_x: u16,
        pad_top: u16,
        w: u16,
        h: u16,
        pixels: Vec<u32>,
    ) -> Vec<u32> {
        if let Some(existing) = self.find(&key) {
            let slot = &mut self.slots[existing];
            slot.pad_x = pad_x;
            slot.pad_top = pad_top;
            slot.w = w;
            slot.h = h;
            return core::mem::replace(&mut slot.pixels, pixels);
        }
        let idx = self.next_slot;
        self.next_slot = (idx + 1) % MAX_ICON_CACHE_SLOTS;
        let slot = &mut self.slots[idx];
        slot.key = Some(key);
        slot.pad_x = pad_x;
        slot.pad_top = pad_top;
        slot.w = w;
        slot.h = h;
        core::mem::replace(&mut slot.pixels, pixels)
    }

    fn invalidate(&mut self, key: &IconCacheKey) -> Vec<u32> {
        if let Some(idx) = self.find(key) {
            self.slots[idx].key = None;
            return core::mem::take(&mut self.slots[idx].pixels);
        }
        Vec::new()
    }
}

static ICON_CACHE: TicketSpinLock<IconSpriteCache> = TicketSpinLock::with_level(
    IconSpriteCache::new(),
    LOCK_LEVEL_SUBSYSTEM,
    "icon_sprite_cache",
);

/// Returns `(hits, misses)` accumulated by the premultiplied dock icon sprite cache.
#[allow(dead_code)]
pub fn icon_cache_stats() -> (u64, u64) {
    (
        ICON_CACHE_HITS.load(Ordering::Relaxed),
        ICON_CACHE_MISSES.load(Ordering::Relaxed),
    )
}

#[allow(clippy::too_many_arguments)]
fn blit_premul_sprite(
    fb: &mut Framebuffer,
    dst_x: usize,
    dst_y: usize,
    pad_x: usize,
    pad_top: usize,
    w: usize,
    h: usize,
    pixels: &[u32],
) {
    if w == 0 || h == 0 || pixels.len() < w.saturating_mul(h) {
        return;
    }
    let fb_w = fb.width() as isize;
    let fb_h = fb.height() as isize;
    if fb_w <= 0 || fb_h <= 0 {
        return;
    }
    let ox = (dst_x as isize) - (pad_x as isize);
    let oy = (dst_y as isize) - (pad_top as isize);

    let sx0 = (-ox).max(0) as usize;
    let sy0 = (-oy).max(0) as usize;
    let sx1 = (fb_w - ox).clamp(0, w as isize) as usize;
    let sy1 = (fb_h - oy).clamp(0, h as isize) as usize;
    if sx0 >= sx1 || sy0 >= sy1 {
        return;
    }

    for sy in sy0..sy1 {
        let py = (oy + sy as isize) as usize;
        let row_off = sy * w;
        for sx in sx0..sx1 {
            let packed = pixels[row_off + sx];
            let a = (packed >> 24) as u8;
            if a == 0 {
                continue;
            }
            let px = (ox + sx as isize) as usize;
            let pr = ((packed >> 16) & 0xFF) as u8;
            let pg = ((packed >> 8) & 0xFF) as u8;
            let pb = (packed & 0xFF) as u8;
            if a == 255 {
                fb.put_pixel(px, py, Color::rgb(pr, pg, pb));
            } else {
                let dst = fb.get_pixel(px, py);
                let inv = (255 - a) as u16;
                let r = (pr as u16 + ((dst.r as u16) * inv + 127) / 255).min(255) as u8;
                let g = (pg as u16 + ((dst.g as u16) * inv + 127) / 255).min(255) as u8;
                let b = (pb as u16 + ((dst.b as u16) * inv + 127) / 255).min(255) as u8;
                fb.put_pixel(px, py, Color::rgb(r, g, b));
            }
        }
    }
}

/// Rasterizes a dock app icon into dual black/white offscreen canvases strictly outside any lock
/// and recovers exact premultiplied ARGB (`(a << 24) | (pr << 16) | (pg << 8) | pb`) pixels so
/// shadow falloff and squircle corner AA composite cleanly over arbitrary wallpapers & Dock tints.
fn rasterize_dock_icon_sprite(app_idx: usize, size: usize) -> (u16, u16, u16, u16, Vec<u32>) {
    let spread = (size / 14).clamp(1, 4);
    let dy = (size / 18).clamp(1, 3);
    let pad_x = spread + 1;
    let pad_top = 1usize;
    let pad_bot = dy + (spread * 3) / 2 + 2;
    let cw = size + pad_x * 2;
    let ch = size + pad_top + pad_bot;

    let mut vram_b = alloc::vec![0u32; cw * ch];
    let mut vram_w = alloc::vec![0u32; cw * ch];
    let info_b = FramebufferInfo {
        addr: vram_b.as_mut_ptr() as *mut u8,
        width: cw,
        height: ch,
        pitch: cw * 4,
        bpp: 32,
        red_mask_size: 8,
        red_mask_shift: 16,
        green_mask_size: 8,
        green_mask_shift: 8,
        blue_mask_size: 8,
        blue_mask_shift: 0,
    };
    let info_w = FramebufferInfo {
        addr: vram_w.as_mut_ptr() as *mut u8,
        width: cw,
        height: ch,
        pitch: cw * 4,
        bpp: 32,
        red_mask_size: 8,
        red_mask_shift: 16,
        green_mask_size: 8,
        green_mask_shift: 8,
        blue_mask_size: 8,
        blue_mask_shift: 0,
    };

    let mut fb_b = Framebuffer::new(info_b);
    let mut fb_w = Framebuffer::new(info_w);
    fb_b.clear(Color::rgb(0, 0, 0));
    fb_w.clear(Color::rgb(255, 255, 255));
    draw_dock_icon_uncached(&mut fb_b, pad_x, pad_top, size, app_idx);
    draw_dock_icon_uncached(&mut fb_w, pad_x, pad_top, size, app_idx);

    let mut pixels = Vec::with_capacity(cw * ch);
    for py in 0..ch {
        for px in 0..cw {
            let cb = fb_b.get_pixel(px, py);
            let cw_c = fb_w.get_pixel(px, py);
            let dr = cw_c.r.saturating_sub(cb.r) as u32;
            let dg = cw_c.g.saturating_sub(cb.g) as u32;
            let db = cw_c.b.saturating_sub(cb.b) as u32;
            let inv_a = (dr + dg + db + 1) / 3;
            let a = 255u32.saturating_sub(inv_a) as u8;
            if a == 0 {
                pixels.push(0);
            } else {
                let pr = cb.r.min(a);
                let pg = cb.g.min(a);
                let pb = cb.b.min(a);
                let packed = ((a as u32) << 24)
                    | ((pr as u32) << 16)
                    | ((pg as u32) << 8)
                    | (pb as u32);
                pixels.push(packed);
            }
        }
    }
    (pad_x as u16, pad_top as u16, cw as u16, ch as u16, pixels)
}

/// Exact Q14 (`16384 = 1.0`) sine lookup table for `0..=90` integer degrees.
const SIN_Q14: [i32; 91] = [
    0, 286, 572, 857, 1143, 1428, 1713, 1997, 2280, 2563, 2845, 3126, 3406, 3686, 3964, 4240,
    4516, 4790, 5063, 5334, 5604, 5872, 6138, 6402, 6664, 6924, 7182, 7438, 7692, 7943, 8192,
    8438, 8682, 8923, 9162, 9397, 9630, 9860, 10087, 10311, 10531, 10749, 10963, 11174, 11381,
    11585, 11786, 11982, 12176, 12365, 12551, 12733, 12911, 13085, 13255, 13421, 13583, 13741,
    13894, 14044, 14189, 14330, 14466, 14598, 14726, 14849, 14968, 15082, 15191, 15296, 15396,
    15491, 15582, 15668, 15749, 15826, 15897, 15964, 16026, 16083, 16135, 16182, 16225, 16262,
    16294, 16322, 16344, 16362, 16374, 16382, 16384,
];

#[inline]
fn sin_q14(deg: i32) -> i64 {
    let mut a = deg % 360;
    if a < 0 {
        a += 360;
    }
    let v = if a <= 90 {
        SIN_Q14[a as usize]
    } else if a <= 180 {
        SIN_Q14[(180 - a) as usize]
    } else if a <= 270 {
        -SIN_Q14[(a - 180) as usize]
    } else {
        -SIN_Q14[(360 - a) as usize]
    };
    v as i64
}

#[inline]
fn cos_q14(deg: i32) -> i64 {
    sin_q14(deg + 90)
}

#[inline]
fn sc(v: usize, size: usize) -> usize {
    (v * size + 21) / 42
}

/// Scales a 42px design-grid value into Q4 (`1/16` px) subpixel coordinates smoothly across
/// all icon tiers (`18px` Toast -> `28px` Stage Manager -> `42px` Dock -> `68px` SpringBoard).
#[inline]
fn sc_q4(v_42: i64, size: usize) -> i64 {
    let num = v_42 * (size as i64) * 16;
    if num >= 0 {
        (num + 21) / 42
    } else {
        (num - 21) / 42
    }
}

/// Anchors a 42px design-grid coordinate at `origin` in Q4 subpixel units.
#[inline]
fn pt42_q4(origin: usize, v_42: i64, size: usize) -> i64 {
    (origin as i64) * 16 + sc_q4(v_42, size)
}

/// Scales a permille (`0..=1000`) offset into Q4 subpixel units anchored at `origin`.
#[inline]
fn pm_q4(origin: usize, permille: i64, size: usize) -> i64 {
    (origin as i64) * 16 + pm_len_q4(permille, size)
}

/// Scales a permille (`0..=1000`) dimension into Q4 subpixel units.
#[inline]
fn pm_len_q4(permille: i64, size: usize) -> i64 {
    let num = permille * (size as i64) * 16;
    if num >= 0 {
        (num + 500) / 1000
    } else {
        (num - 500) / 1000
    }
}

/// Converts a Q4 coordinate (`1/16` px) to nearest half-pixel (`1/2` px) coordinate.
#[inline]
fn q4_to_half(v_q4: i64) -> isize {
    if v_q4 >= 0 {
        ((v_q4 + 4) / 8) as isize
    } else {
        ((v_q4 - 4) / 8) as isize
    }
}

#[inline]
fn color_luma(c: Color) -> u8 {
    (((c.r as u32) * 77 + (c.g as u32) * 150 + (c.b as u32) * 29) >> 8) as u8
}

#[inline]
fn sdf_cov_q4(sd_q4: i64) -> u8 {
    if sd_q4 <= -12 {
        255
    } else if sd_q4 >= 12 {
        0
    } else {
        (((12 - sd_q4) * 255 + 12) / 24) as u8
    }
}

#[inline]
fn mul_alpha(a: u8, b: u8) -> u8 {
    if a == 0 || b == 0 {
        0
    } else if a == 255 {
        b
    } else if b == 255 {
        a
    } else {
        (((a as u16) * (b as u16) + 127) / 255) as u8
    }
}

#[inline]
fn point_seg_dist2_q4(px: i64, py: i64, ax: i64, ay: i64, bx: i64, by: i64) -> u64 {
    let vx = bx - ax;
    let vy = by - ay;
    let qx = px - ax;
    let qy = py - ay;
    let len2 = vx * vx + vy * vy;
    let (dx, dy) = if len2 == 0 {
        (qx, qy)
    } else {
        let t_num = (qx * vx + qy * vy).clamp(0, len2);
        let cx = (vx * t_num) / len2;
        let cy = (vy * t_num) / len2;
        (qx - cx, qy - cy)
    };
    (dx * dx + dy * dy) as u64
}

/// Single-pass min-distance analytical SDF polyline bloom (zero double-blended knots at vertices
/// when compositing translucent outer glow halos beneath opaque SDF strokes).
fn draw_polyline_glow_sdf_aa(
    fb: &mut Framebuffer,
    pts: &[(i64, i64)],
    radius_q4: i64,
    color: Color,
    alpha: u8,
) {
    if pts.len() < 2 || radius_q4 <= 0 || alpha == 0 {
        return;
    }
    let mut min_xq = pts[0].0;
    let mut max_xq = pts[0].0;
    let mut min_yq = pts[0].1;
    let mut max_yq = pts[0].1;
    for &(px, py) in &pts[1..] {
        min_xq = min_xq.min(px);
        max_xq = max_xq.max(px);
        min_yq = min_yq.min(py);
        max_yq = max_yq.max(py);
    }
    let pad = (radius_q4 + 24) / 16 + 1;
    let fb_w = fb.width();
    let fb_h = fb.height();
    if fb_w == 0 || fb_h == 0 {
        return;
    }
    let min_x = (min_xq.div_euclid(16) - pad).max(0) as usize;
    let min_y = (min_yq.div_euclid(16) - pad).max(0) as usize;
    let max_x = ((max_xq.div_euclid(16) + pad + 1).max(0) as usize).min(fb_w);
    let max_y = ((max_yq.div_euclid(16) + pad + 1).max(0) as usize).min(fb_h);

    for py in min_y..max_y {
        let qy = (py as i64) * 16 + 8;
        for px in min_x..max_x {
            let qx = (px as i64) * 16 + 8;
            let mut min_d2 = u64::MAX;
            for seg in pts.windows(2) {
                let d2 = point_seg_dist2_q4(qx, qy, seg[0].0, seg[0].1, seg[1].0, seg[1].1);
                if d2 < min_d2 {
                    min_d2 = d2;
                }
            }
            let dist = fb::isqrt_u64(min_d2) as i64;
            let cov = sdf_cov_q4(dist - radius_q4);
            let eff = mul_alpha(cov, alpha);
            if eff > 0 {
                fb.blend_pixel(px, py, color, eff);
            }
        }
    }
}

/// True continuous Apple G2 superellipse signed distance in Q4 (`1/16` px) subpixel units
/// (`|x/a|^(9/2) + |y/b|^(9/2) <= 1`, gradient-normalized in pure integer Q12 arithmetic).
/// Smooth continuous curvature across the entire perimeter (zero corner-box discontinuity).
#[inline]
fn squircle_g2_sdf_q4(dx_q4: i64, dy_q4: i64, half_q4: i64) -> i64 {
    if half_q4 <= 0 {
        return 1024;
    }
    let ax = dx_q4.abs();
    let ay = dy_q4.abs();
    let lim = (half_q4 * 3) / 2;
    if ax > lim || ay > lim {
        return (ax - half_q4).max(ay - half_q4);
    }
    let u = ((ax * 4096) / half_q4) as u64;
    let v = ((ay * 4096) / half_q4) as u64;

    let u2 = (u * u) >> 12;
    let u3 = (u2 * u) >> 12;
    let u4 = (u2 * u2) >> 12;
    let su = fb::isqrt_u64(u << 12);
    let u35 = (u3 * su + 2048) >> 12;
    let u45 = (u4 * su + 2048) >> 12;

    let v2 = (v * v) >> 12;
    let v3 = (v2 * v) >> 12;
    let v4 = (v2 * v2) >> 12;
    let sv = fb::isqrt_u64(v << 12);
    let v35 = (v3 * sv + 2048) >> 12;
    let v45 = (v4 * sv + 2048) >> 12;

    let f_q12 = (u45 + v45) as i64 - 4096;
    let grad_mag = fb::isqrt_u64(u35 * u35 + v35 * v35) as i64;
    let grad_q12 = (grad_mag * 9) / 2;
    if grad_q12 < 64 {
        return -half_q4;
    }
    let sd = (((f_q12 as i128) * (half_q4 as i128)) / (grad_q12 as i128)) as i64;
    sd.max(-half_q4)
}

/// Crisp 1px-band subpixel AA coverage (`-8..=+8` Q4 -> `255..=0`) for G2 squircle edges.
#[inline]
fn squircle_cov_q4(sd_q4: i64) -> u8 {
    if sd_q4 <= -8 {
        255
    } else if sd_q4 >= 8 {
        0
    } else {
        (((8 - sd_q4) * 255 + 8) / 16) as u8
    }
}

/// Draws a soft downward ambient contact shadow (`1..3px` below the bottom edge, low-alpha
/// smooth quadratic falloff) beneath a G2 superellipse squircle at `(x, y, size)`.
/// Never paints above `y + size * 35 / 100` so upper corners stay 100% clean.
fn draw_squircle_shadow_g2(fb: &mut Framebuffer, x: usize, y: usize, size: usize) {
    if size < 6 {
        return;
    }
    let fb_w = fb.width();
    let fb_h = fb.height();
    if fb_w == 0 || fb_h == 0 {
        return;
    }
    let dy_px = (size / 18).clamp(1, 3) as i64;
    let spread_px = (size / 14).clamp(1, 4) as i64;
    let half_q4 = (size as i64) * 8;
    let cx_q4 = (x as i64) * 16 + half_q4;
    let cy_q4 = (y as i64) * 16 + half_q4;

    let amb_cy_q4 = cy_q4 + dy_px * 16;
    let amb_half_q4 = half_q4 - (half_q4 / 24);
    let amb_spread_q4 = (spread_px * 16 + 10).max(22);

    let con_cy_q4 = cy_q4 + 16;
    let con_half_q4 = half_q4 - (half_q4 / 36);
    let con_spread_q4 = (spread_px * 8 + 12).max(16);

    let min_x = (x as i64 - spread_px).max(0) as usize;
    let max_x = ((x as i64 + size as i64 + spread_px).min(fb_w as i64)).max(0) as usize;
    let start_ry = (size * 35) / 100;
    let min_y = y.saturating_add(start_ry).min(fb_h);
    let max_y = ((y as i64 + size as i64 + dy_px + spread_px + 1).min(fb_h as i64)).max(0) as usize;
    let black = Color::rgb(0, 0, 0);

    for py in min_y..max_y {
        let qy = (py as i64) * 16 + 8;
        let dy_amb = qy - amb_cy_q4;
        let dy_con = qy - con_cy_q4;
        let v_rel = py.saturating_sub(y);
        let v_fade: u8 = if v_rel < (size * 60) / 100 {
            let span = ((size * 25) / 100).max(1);
            (((v_rel.saturating_sub(start_ry) * 255) / span).min(255)) as u8
        } else {
            255
        };

        for px in min_x..max_x {
            let qx = (px as i64) * 16 + 8;
            let dx = qx - cx_q4;

            let sd_amb = squircle_g2_sdf_q4(dx, dy_amb, amb_half_q4);
            let a_amb = if sd_amb <= 0 {
                44u8
            } else if sd_amb < amb_spread_q4 {
                let rem = amb_spread_q4 - sd_amb;
                ((rem * rem * 44) / (amb_spread_q4 * amb_spread_q4)) as u8
            } else {
                0u8
            };

            let sd_con = squircle_g2_sdf_q4(dx, dy_con, con_half_q4);
            let a_con = if sd_con <= 0 {
                52u8
            } else if sd_con < con_spread_q4 {
                let rem = con_spread_q4 - sd_con;
                ((rem * rem * 52) / (con_spread_q4 * con_spread_q4)) as u8
            } else {
                0u8
            };

            let raw_a = a_amb.saturating_add(a_con).min(84);
            let eff_a = mul_alpha(raw_a, v_fade);
            if eff_a > 0 {
                fb.blend_pixel(px, py, black, eff_a);
            }
        }
    }
}

/// Renders a macOS Sequoia / iOS 18 continuous G2 superellipse squircle (`n = 4.5` integer SDF)
/// with optional downward ambient contact shadow, vertical gradient, soft top glass dome sheen,
/// 1px white inner specular top-rim highlight fading down the upper shoulders, and subtle ~10%
/// dark inner bottom bevel for tactile pillowed depth.
#[allow(clippy::too_many_arguments)]
fn fill_squircle_g2_base(
    fb: &mut Framebuffer,
    x: usize,
    y: usize,
    size: usize,
    top: Color,
    bottom: Color,
    with_shadow: bool,
    rim_alpha_override: Option<u8>,
    gloss_alpha: u8,
) {
    if size == 0 {
        return;
    }
    let fb_w = fb.width();
    let fb_h = fb.height();
    if fb_w == 0 || fb_h == 0 {
        return;
    }
    if with_shadow {
        draw_squircle_shadow_g2(fb, x, y, size);
    }

    let half_q4 = (size as i64) * 8;
    let denom = size.saturating_sub(1).max(1);
    let gloss_h = (size * 44 / 100).max(1);
    let gloss_h_sq = (gloss_h * gloss_h) as u32;
    let cx2 = (size as i64) - 1;
    let cx2_sq = (cx2 * cx2).max(1);
    let rim_top_end = (size * 58 / 100).max(1);
    let bot_start = (size * 66 / 100).min(denom);
    let bot_span = denom.saturating_sub(bot_start).max(1);

    let avg_luma = ((color_luma(top) as u16) + (color_luma(bottom) as u16)) / 2;
    let dark_tile = avg_luma < 84;
    let light_tile = avg_luma >= 218;
    let top_rim_alpha: u8 = rim_alpha_override.unwrap_or(if dark_tile {
        58
    } else if light_tile {
        56
    } else {
        52
    });
    let spec_col = if dark_tile {
        Color::rgb(238, 244, 255)
    } else {
        color::WHITE
    };
    let pearl_col = Color::rgb(156, 170, 190);
    let black = Color::rgb(0, 0, 0);

    for ry in 0..size {
        let py = y.saturating_add(ry);
        if py >= fb_h {
            break;
        }
        let dy_q4 = (ry as i64) * 16 + 8 - half_q4;
        let t_v = ((ry * 255) / denom) as u8;
        let row_col = top.lerp(bottom, t_v);
        let v_factor = if gloss_alpha > 0 && ry < gloss_h {
            let v_rem = (gloss_h - ry) as u32;
            (v_rem * v_rem * 255) / gloss_h_sq
        } else {
            0
        };

        for rx in 0..size {
            let px = x.saturating_add(rx);
            if px >= fb_w {
                break;
            }
            let dx_q4 = (rx as i64) * 16 + 8 - half_q4;
            let sd_q4 = squircle_g2_sdf_q4(dx_q4, dy_q4, half_q4);
            let cov = squircle_cov_q4(sd_q4);
            if cov == 0 {
                continue;
            }

            let mut col = row_col;

            // Subtle upper dome glass sheen clipped cleanly inside the G2 superellipse
            if v_factor > 0 {
                let dx2 = ((rx as i64) * 2 - cx2).abs();
                let h_sq = ((dx2 * dx2 * 255) / cx2_sq) as u32;
                let h_factor = 255u32.saturating_sub((h_sq * 124) / 255);
                let ga = (((gloss_alpha as u32) * v_factor * h_factor + 32_512) / (255 * 255))
                    as u8;
                if ga > 0 {
                    col = color::WHITE.blend(col, ga);
                }
            }

            // 1px continuous G2 inner contour band (`cov - cov_inset_1px`)
            let cov_in = squircle_cov_q4(sd_q4 + 16);
            if cov > cov_in {
                let rim_w = ((((cov - cov_in) as u32) * 255) / (cov as u32)).min(255) as u8;
                if top_rim_alpha > 0 && ry < rim_top_end {
                    let rem = (rim_top_end - ry) as u32;
                    let span = rim_top_end as u32;
                    let spec_a = (((top_rim_alpha as u32) * rem * (rem + span))
                        / (2 * span * span).max(1)) as u8;
                    let eff = mul_alpha(spec_a, rim_w);
                    if eff > 0 {
                        col = spec_col.blend(col, eff);
                    }
                } else if dark_tile && ry < denom {
                    let lift = mul_alpha(16, rim_w);
                    if lift > 0 {
                        col = spec_col.blend(col, lift);
                    }
                }
                if light_tile && ry > 0 {
                    let pearl_a = (12u32 + ((18u32 * (ry as u32)) / denom as u32)) as u8;
                    let eff = mul_alpha(pearl_a, rim_w);
                    if eff > 0 {
                        col = pearl_col.blend(col, eff);
                    }
                } else if ry >= bot_start && size >= 6 {
                    let max_bevel = if dark_tile { 28u32 } else { 26u32 };
                    let bevel_a = ((max_bevel * ((ry - bot_start) as u32)) / (bot_span as u32)) as u8;
                    let eff = mul_alpha(bevel_a, rim_w);
                    if eff > 0 {
                        col = black.blend(col, eff);
                    }
                }
            }

            if cov == 255 {
                fb.put_pixel(px, py, col);
            } else {
                fb.blend_pixel(px, py, col, cov);
            }
        }
    }
}

/// Luminous multiply-style translucent blend for overlapping stained-glass petals (Apple Photos).
#[inline]
fn blend_luminous_multiply(dst: Color, src: Color, alpha: u8) -> Color {
    if alpha == 0 {
        return dst;
    }
    let mr = ((dst.r as u32) * (src.r as u32) + 127) / 255;
    let mg = ((dst.g as u32) * (src.g as u32) + 127) / 255;
    let mb = ((dst.b as u32) * (src.b as u32) + 127) / 255;
    let target = Color::rgb(
        ((mr * 84 + (src.r as u32) * 16 + 50) / 100).min(255) as u8,
        ((mg * 84 + (src.g as u32) * 16 + 50) / 100).min(255) as u8,
        ((mb * 84 + (src.b as u32) * 16 + 50) / 100).min(255) as u8,
    );
    target.blend(dst, alpha)
}

/// Analytical SDF rounded capsule segment composited with luminous multiply-style jewel overlap.
#[allow(clippy::too_many_arguments)]
fn draw_capsule_seg_multiply_aa(
    fb: &mut Framebuffer,
    x0_q4: i64,
    y0_q4: i64,
    x1_q4: i64,
    y1_q4: i64,
    radius_q4: i64,
    color: Color,
    alpha: u8,
) {
    if radius_q4 <= 0 || alpha == 0 {
        return;
    }
    let fb_w = fb.width();
    let fb_h = fb.height();
    if fb_w == 0 || fb_h == 0 {
        return;
    }
    let pad = (radius_q4 + 24) / 16 + 1;
    let min_x = (x0_q4.min(x1_q4).div_euclid(16) - pad).max(0) as usize;
    let min_y = (y0_q4.min(y1_q4).div_euclid(16) - pad).max(0) as usize;
    let max_x = ((x0_q4.max(x1_q4).div_euclid(16) + pad + 1).max(0) as usize).min(fb_w);
    let max_y = ((y0_q4.max(y1_q4).div_euclid(16) + pad + 1).max(0) as usize).min(fb_h);

    for py in min_y..max_y {
        let qy = (py as i64) * 16 + 8;
        for px in min_x..max_x {
            let qx = (px as i64) * 16 + 8;
            let d2 = point_seg_dist2_q4(qx, qy, x0_q4, y0_q4, x1_q4, y1_q4);
            let dist = fb::isqrt_u64(d2) as i64;
            let cov = sdf_cov_q4(dist - radius_q4);
            let eff = mul_alpha(cov, alpha);
            if eff > 0 {
                let dst = fb.get_pixel(px, py);
                fb.put_pixel(px, py, blend_luminous_multiply(dst, color, eff));
            }
        }
    }
}

/// Re-applies Apple's directional curved 1px inner specular rim (subtle ~18-22% white top
/// highlight tapering smoothly down the upper G2 shoulders + subtle ~10% dark bottom inner edge)
/// over multi-layer squircle compositions.
fn draw_squircle_specular_overlay_mode(
    fb: &mut Framebuffer,
    x: usize,
    y: usize,
    size: usize,
    rim_alpha: u8,
    light_tile: bool,
) {
    if size < 6 || rim_alpha == 0 {
        return;
    }
    let half_q4 = (size as i64) * 8;
    let denom = size.saturating_sub(1).max(1);
    let rim_top_end = (size * 58 / 100).max(1);
    let bot_start = (size * 66 / 100).min(denom);
    let bot_span = denom.saturating_sub(bot_start).max(1);
    let dark_rim = !light_tile && rim_alpha >= 64;
    let eff_top = rim_alpha.clamp(46, 68);
    let spec_col = if dark_rim {
        Color::rgb(238, 244, 255)
    } else {
        color::WHITE
    };
    let pearl_col = Color::rgb(156, 170, 190);
    let fb_w = fb.width();
    let fb_h = fb.height();

    for ry in 0..size {
        let py = y.saturating_add(ry);
        if py >= fb_h {
            break;
        }
        let dy_q4 = (ry as i64) * 16 + 8 - half_q4;
        for rx in 0..size {
            let px = x.saturating_add(rx);
            if px >= fb_w {
                break;
            }
            // Fast interior skip away from G2 contour band
            let edge_dist = rx.min(denom - rx).min(ry).min(denom - ry);
            let corner_band = (size * 30 / 100).max(4);
            if edge_dist >= 2 && (rx >= corner_band && rx + corner_band < size || ry >= corner_band && ry + corner_band < size) {
                continue;
            }
            let dx_q4 = (rx as i64) * 16 + 8 - half_q4;
            let sd_q4 = squircle_g2_sdf_q4(dx_q4, dy_q4, half_q4);
            if sd_q4 <= -24 || sd_q4 >= 8 {
                continue;
            }
            let c_out = squircle_cov_q4(sd_q4);
            if c_out == 0 {
                continue;
            }
            let c_in = squircle_cov_q4(sd_q4 + 16);
            let rim_weight = c_out.saturating_sub(c_in);
            if rim_weight == 0 {
                continue;
            }
            if ry < rim_top_end {
                let rem = (rim_top_end - ry) as u32;
                let span = rim_top_end as u32;
                let spec_a = (((eff_top as u32) * rem * (rem + span))
                    / (2 * span * span).max(1)) as u8;
                let eff = mul_alpha(spec_a, rim_weight);
                if eff > 0 {
                    fb.blend_pixel(px, py, spec_col, eff);
                }
            } else if dark_rim && ry < denom {
                let side_eff = mul_alpha(16, rim_weight);
                if side_eff > 0 {
                    fb.blend_pixel(px, py, spec_col, side_eff);
                }
            }
            if light_tile {
                if ry > 0 {
                    let pearl_a = (12u32 + ((18u32 * (ry as u32)) / denom as u32)) as u8;
                    let eff = mul_alpha(pearl_a, rim_weight);
                    if eff > 0 {
                        fb.blend_pixel(px, py, pearl_col, eff);
                    }
                }
            } else if ry >= bot_start {
                let bevel_a = ((26u32 * ((ry - bot_start) as u32)) / (bot_span as u32)) as u8;
                let eff = mul_alpha(bevel_a, rim_weight);
                if eff > 0 {
                    fb.blend_pixel(px, py, Color::rgb(0, 0, 0), eff);
                }
            }
        }
    }
}

fn draw_squircle_specular_overlay(
    fb: &mut Framebuffer,
    x: usize,
    y: usize,
    size: usize,
    rim_alpha: u8,
) {
    draw_squircle_specular_overlay_mode(fb, x, y, size, rim_alpha, false);
}

fn draw_squircle_specular_overlay_light(
    fb: &mut Framebuffer,
    x: usize,
    y: usize,
    size: usize,
    rim_alpha: u8,
) {
    draw_squircle_specular_overlay_mode(fb, x, y, size, rim_alpha, true);
}

/// Draws an analytical SDF tilted ellipse shaded smoothly from `top_col` to `bot_col`
/// (pure-integer Q14 rotation, used for Apple Music noteheads & subtle sculpted shapes).
#[allow(clippy::too_many_arguments)]
fn fill_tilted_ellipse_grad_aa(
    fb: &mut Framebuffer,
    cx_q4: i64,
    cy_q4: i64,
    rx_q4: i64,
    ry_q4: i64,
    angle_deg: i32,
    top_col: Color,
    bot_col: Color,
    alpha: u8,
) {
    if rx_q4 <= 0 || ry_q4 <= 0 || alpha == 0 {
        return;
    }
    let fb_w = fb.width();
    let fb_h = fb.height();
    if fb_w == 0 || fb_h == 0 {
        return;
    }
    let reach = rx_q4.max(ry_q4) + 24;
    let min_x = ((cx_q4 - reach).div_euclid(16)).max(0) as usize;
    let min_y = ((cy_q4 - reach).div_euclid(16)).max(0) as usize;
    let max_x = (((cx_q4 + reach).div_euclid(16) + 1).max(0) as usize).min(fb_w);
    let max_y = (((cy_q4 + reach).div_euclid(16) + 1).max(0) as usize).min(fb_h);

    let ca = cos_q14(angle_deg);
    let sa = sin_q14(angle_deg);
    let a = rx_q4.max(1) as i128;
    let b = ry_q4.max(1) as i128;
    let ab = a * b;
    let min_r = rx_q4.min(ry_q4);
    let y_span = (reach * 2).max(1);

    for py in min_y..max_y {
        let qy = (py as i64) * 16 + 8;
        let dy = qy - cy_q4;
        let t = (((dy + reach) * 255) / y_span).clamp(0, 255) as u8;
        let col = top_col.lerp(bot_col, t);
        for px in min_x..max_x {
            let qx = (px as i64) * 16 + 8;
            let dx = qx - cx_q4;
            let lx = ((dx * ca + dy * sa) >> 14).abs() as i128;
            let ly = ((-dx * sa + dy * ca) >> 14).abs() as i128;
            let sd_q4 = if lx == 0 && ly == 0 {
                -min_r
            } else {
                let xb = lx * b;
                let ya = ly * a;
                let n0_sq = (xb * xb + ya * ya) as u128;
                let n0 = if n0_sq <= u64::MAX as u128 {
                    fb::isqrt_u64(n0_sq as u64) as i128
                } else {
                    (fb::isqrt_u64((n0_sq >> 16) as u64) as i128) << 8
                };
                let xbb = xb * b;
                let yaa = ya * a;
                let n1_sq = (xbb * xbb + yaa * yaa) as u128;
                let n1 = if n1_sq <= u64::MAX as u128 {
                    fb::isqrt_u64(n1_sq as u64).max(1) as i128
                } else {
                    ((fb::isqrt_u64((n1_sq >> 16) as u64) as i128) << 8).max(1)
                };
                let d = ((n0 * (n0 - ab)) / n1) as i64;
                d.max(-min_r)
            };
            let cov = sdf_cov_q4(sd_q4);
            let eff = mul_alpha(cov, alpha);
            if eff > 0 {
                fb.blend_pixel(px, py, col, eff);
            }
        }
    }
}

/// Draws a crisp Apple red notification count badge anchored to the top-right corner of an app icon.
#[allow(dead_code)]
pub fn draw_badge_count(
    fb: &mut Framebuffer,
    icon_x: usize,
    icon_y: usize,
    icon_sz: usize,
    count: usize,
) {
    if count == 0 || icon_sz < 16 {
        return;
    }
    let mut num_buf = [0u8; 4];
    let label: &str = if count > 99 {
        "99+"
    } else if count >= 10 {
        num_buf[0] = b'0' + (count / 10) as u8;
        num_buf[1] = b'0' + (count % 10) as u8;
        core::str::from_utf8(&num_buf[..2]).unwrap_or("99")
    } else {
        num_buf[0] = b'0' + count as u8;
        core::str::from_utf8(&num_buf[..1]).unwrap_or("1")
    };

    let bh = (icon_sz * 34 / 100).clamp(14, 20);
    let bw = match label.len() {
        1 => bh,
        2 => bh + 6,
        _ => bh + 12,
    };
    let anchor_x = icon_x.saturating_add(icon_sz.saturating_sub(3));
    let anchor_y = icon_y.saturating_add(2);
    let bx = anchor_x
        .saturating_sub(bw / 2)
        .min(fb.width().saturating_sub(bw + 1));
    let by = anchor_y.saturating_sub(bh / 3);
    let rad = bh / 2;

    fb.fill_rounded_rect_alpha(bx, by + 2, bw, bh, rad, Color::rgb(0, 0, 0), 96);
    if bw == bh {
        let cx2 = (bx * 2 + bw) as isize;
        let cy2 = (by * 2 + bh) as isize;
        fb.draw_circle_shaded_aa(
            cx2,
            cy2,
            bh as isize,
            Color::rgb(255, 114, 106),
            Color::rgb(255, 59, 48),
            Color::rgb(206, 26, 22),
            255,
        );
        fb.draw_ring_aa(cx2, cy2, bh as isize, (bh as isize - 2).max(2), color::WHITE, 68);
    } else {
        fb.fill_rounded_gradient_v(
            bx,
            by,
            bw,
            bh,
            rad,
            Color::rgb(255, 82, 72),
            Color::rgb(220, 32, 26),
        );
        fb.draw_rounded_rect_outline_alpha(bx, by, bw, bh, rad, color::WHITE, 72);
    }

    let has_ttf = crate::gfx::ttf::info().is_some() || crate::gfx::ttf::has_cjk_ttf();
    let px_sz = (bh.saturating_sub(4)).clamp(10, 13) as u16;
    let tw = crate::gfx::ttf::text_width_px(label, px_sz).min(bw.saturating_sub(2));
    let tx = bx + bw.saturating_sub(tw) / 2;
    let ty = by
        + if has_ttf {
            bh.saturating_sub(px_sz as usize) / 2
        } else {
            bh.saturating_sub(8) / 2
        };
    crate::gfx::ttf::draw_str(fb, tx, ty, label, px_sz, color::WHITE, bw);
}

/// Draws a macOS Sequoia / iOS 18 continuous G2 superellipse squircle icon base
/// (soft downward ambient contact shadow, vertical gradient, subtle upper glass dome sheen,
/// 1px white specular top-rim highlight, and ~10% dark inner bottom edge) with adaptive contrast.
pub fn draw_squircle_base(
    fb: &mut Framebuffer,
    x: usize,
    y: usize,
    size: usize,
    top: Color,
    bottom: Color,
    with_shadow: bool,
) {
    if size == 0 {
        return;
    }
    fill_squircle_g2_base(fb, x, y, size, top, bottom, with_shadow, None, 28);
}

fn draw_dock_icon_uncached(
    fb: &mut Framebuffer,
    x: usize,
    y: usize,
    size: usize,
    app_idx: usize,
) {
    match app_idx {
        0 => draw_icon_monitor(fb, x, y, size),
        1 => draw_icon_terminal(fb, x, y, size),
        2 => draw_icon_finder(fb, x, y, size),
        3 => draw_icon_notes(fb, x, y, size),
        4 => draw_icon_calculator(fb, x, y, size),
        5 => draw_icon_paint(fb, x, y, size),
        6 => draw_icon_appstore(fb, x, y, size),
        7 => draw_icon_settings(fb, x, y, size),
        8 => draw_icon_iot(fb, x, y, size),
        9 => draw_icon_chrome(fb, x, y, size),
        10 => draw_icon_qq(fb, x, y, size),
        11 => draw_icon_media(fb, x, y, size),
        _ => draw_icon_calendar(fb, x, y, size),
    }
}

/// Renders one of the 13 built-in macOS Sequoia / iOS 18 glossy squircle application icons,
/// accelerated by a lock-safe premultiplied ARGB sprite cache for `14..=68` px sizes.
pub fn draw_dock_icon(fb: &mut Framebuffer, x: usize, y: usize, size: usize, app_idx: usize) {
    let norm_idx = app_idx.min(12);
    if size < 14 || size > MAX_ICON_CACHE_SIZE {
        draw_dock_icon_uncached(fb, x, y, size, norm_idx);
        return;
    }

    // Compute dynamic Calendar key (RTC month/day + TrueType availability) strictly outside lock.
    let day_key: u16 = if norm_idx == 12 {
        let dt = crate::arch::rtc::read();
        let ttf_bit =
            u16::from(crate::gfx::ttf::info().is_some() || crate::gfx::ttf::has_cjk_ttf());
        ((dt.month as u16) << 8) | ((dt.day as u16) & 0x7F) | (ttf_bit << 7)
    } else {
        0
    };
    let key = IconCacheKey {
        app_idx: norm_idx as u8,
        size: size as u16,
        day_key,
    };

    {
        let cache = ICON_CACHE.lock();
        if let Some(slot_idx) = cache.find(&key) {
            ICON_CACHE_HITS.fetch_add(1, Ordering::Relaxed);
            let slot = &cache.slots[slot_idx];
            blit_premul_sprite(
                fb,
                x,
                y,
                slot.pad_x as usize,
                slot.pad_top as usize,
                slot.w as usize,
                slot.h as usize,
                &slot.pixels,
            );
            return;
        }
        ICON_CACHE_MISSES.fetch_add(1, Ordering::Relaxed);
    }

    // Rasterize completely outside lock (zero nested locks, zero heap alloc under lock).
    let (pad_x, pad_top, cw, ch, pixels) = rasterize_dock_icon_sprite(norm_idx, size);
    blit_premul_sprite(
        fb,
        x,
        y,
        pad_x as usize,
        pad_top as usize,
        cw as usize,
        ch as usize,
        &pixels,
    );

    let displaced = {
        let mut cache = ICON_CACHE.lock();
        cache.insert(key, pad_x, pad_top, cw, ch, pixels)
    };
    drop(displaced);
}

/// Renders an icon for an installable App Store / `.app` / `.deb` / `.dmg` / `.exe` package.
pub fn draw_pkg_icon(fb: &mut Framebuffer, x: usize, y: usize, size: usize, pkg_id: &str) {
    match pkg_id {
        "google-chrome" | "chrome" => draw_icon_chrome(fb, x, y, size),
        "wmos-qq" | "qq" | "chat" => draw_icon_qq(fb, x, y, size),
        "wmos-media" | "media" | "player" | "codec-ffmpeg" | "ffmpeg-universal" => {
            draw_icon_media(fb, x, y, size)
        }
        "wmos-calendar" | "calendar" | "cal" => draw_icon_calendar(fb, x, y, size),
        "worldclock" => {
            fill_squircle_g2_base(
                fb,
                x,
                y,
                size,
                Color::rgb(34, 38, 48),
                Color::rgb(14, 16, 22),
                true,
                Some(62),
                24,
            );
            if size < 14 {
                return;
            }
            let cx_q4 = pm_q4(x, 500, size);
            let cy_q4 = pm_q4(y, 500, size);
            let r_dial_q4 = pm_len_q4(398, size).max(40);
            let r_bezel_q4 = pm_len_q4(420, size).max(r_dial_q4 + 12);
            let r_dial_q8 = r_dial_q4 * 16;
            let r_bezel_q8 = r_bezel_q4 * 16;
            let r_sh_q8 = r_bezel_q8 + 128;

            // Single-pass pure-integer Q8 analytical SDF brushed bezel + luminous porcelain dial
            // (256-level smooth AA circumference — zero diagonal stair-stepping at 1x/2x/3x)
            let reach = r_bezel_q4 + 32;
            let fb_w = fb.width();
            let fb_h = fb.height();
            let min_x = ((cx_q4 - reach).div_euclid(16)).max(0) as usize;
            let max_x = (((cx_q4 + reach).div_euclid(16) + 1).max(0) as usize).min(fb_w);
            let min_y = ((cy_q4 - reach).div_euclid(16)).max(0) as usize;
            let max_y = (((cy_q4 + reach + 16).div_euclid(16) + 1).max(0) as usize).min(fb_h);
            let lx_q4 = cx_q4 - r_dial_q4 / 3;
            let ly_q4 = cy_q4 - r_dial_q4 / 3;
            let max_ldist = ((r_dial_q4 * 147) / 100).max(1);
            let bezel_span = (r_bezel_q4 * 2).max(1);

            let cov_q8 = |sd_q8: i64| -> u8 {
                if sd_q8 <= -192 {
                    255
                } else if sd_q8 >= 192 {
                    0
                } else {
                    (((192 - sd_q8) * 255 + 192) / 384) as u8
                }
            };

            for py in min_y..max_y {
                let qy = (py as i64) * 16 + 8;
                let dy = qy - cy_q4;
                let dy_sh = dy - 16;
                let dy2 = dy * dy;
                let dy_sh2 = dy_sh * dy_sh;
                let ldy = qy - ly_q4;
                let ldy2 = ldy * ldy;
                let bt = (((dy + r_bezel_q4).clamp(0, bezel_span) * 255) / bezel_span) as u8;
                let bezel_col = Color::rgb(220, 227, 238).lerp(Color::rgb(154, 165, 186), bt);

                for px in min_x..max_x {
                    let qx = (px as i64) * 16 + 8;
                    let dx = qx - cx_q4;
                    let dx2 = dx * dx;

                    // Soft grounded bezel drop shadow
                    let sh_dist_q8 = fb::isqrt_u64(((dx2 + dy_sh2) as u64) << 8) as i64;
                    if sh_dist_q8 < r_sh_q8 + 192 {
                        let sh_cov = cov_q8(sh_dist_q8 - r_sh_q8);
                        let sh_a = mul_alpha(sh_cov, 64);
                        if sh_a > 0 {
                            fb.blend_pixel(px, py, Color::rgb(0, 0, 0), sh_a);
                        }
                    }

                    let dist_q8 = fb::isqrt_u64(((dx2 + dy2) as u64) << 8) as i64;
                    if dist_q8 >= r_bezel_q8 + 192 {
                        continue;
                    }
                    let cov_bezel = cov_q8(dist_q8 - r_bezel_q8);
                    if cov_bezel > 0 {
                        fb.blend_pixel(px, py, bezel_col, mul_alpha(cov_bezel, 188));
                    }

                    let cov_dial = cov_q8(dist_q8 - r_dial_q8);
                    if cov_dial > 0 {
                        let ldx = qx - lx_q4;
                        let ldist = fb::isqrt_u64((ldx * ldx + ldy2) as u64) as i64;
                        let u = ((ldist * 255) / max_ldist).clamp(0, 255) as u8;
                        let mut dial_col = if u <= 128 {
                            Color::rgb(255, 255, 255)
                                .lerp(Color::rgb(248, 250, 253), u.saturating_mul(2))
                        } else {
                            Color::rgb(248, 250, 253)
                                .lerp(Color::rgb(224, 230, 240), (u - 128).saturating_mul(2))
                        };
                        // Delicate recessed inner-bezel micro-rim shadow at top of porcelain face
                        if dist_q8 > r_dial_q8 - 320 && dy < 0 {
                            let rim_t = ((dist_q8 - (r_dial_q8 - 320)).clamp(0, 320) * 32) / 320;
                            dial_col = Color::rgb(162, 172, 190).blend(dial_col, rim_t as u8);
                        }
                        if cov_dial == 255 {
                            fb.put_pixel(px, py, dial_col);
                        } else {
                            fb.blend_pixel(px, py, dial_col, cov_dial);
                        }
                    }
                }
            }

            // 12 crisp evenly-spaced radial hour ticks cleanly inset from bezel & shortened so
            // hour/minute/second hands never collide with or crowd against ticks
            let r_out = pm_len_q4(352, size);
            let r_card = pm_len_q4(296, size);
            let r_hour = pm_len_q4(318, size);
            let card_hw = pm_len_q4(12, size).max(5);
            let hour_hw = pm_len_q4(8, size).max(4);
            for h_idx in 0..12i32 {
                let deg = h_idx * 30;
                let is_card = h_idx % 3 == 0;
                let r_in = if is_card { r_card } else { r_hour };
                let ca = cos_q14(deg);
                let sa = sin_q14(deg);
                fb.draw_capsule_seg_aa(
                    cx_q4 + ((r_in * ca) >> 14),
                    cy_q4 + ((r_in * sa) >> 14),
                    cx_q4 + ((r_out * ca) >> 14),
                    cy_q4 + ((r_out * sa) >> 14),
                    if is_card { card_hw } else { hour_hw },
                    if is_card {
                        Color::rgb(20, 24, 34)
                    } else {
                        Color::rgb(112, 120, 134)
                    },
                    if is_card { 248 } else { 208 },
                );
            }
            // Refined Apple 10:09 hour & minute hands (generous clearance from ticks)
            let h_len = pm_len_q4(190, size);
            let h_hw = pm_len_q4(19, size).max(7);
            let h_ex = cx_q4 + ((h_len * cos_q14(212)) >> 14);
            let h_ey = cy_q4 + ((h_len * sin_q14(212)) >> 14);
            fb.draw_capsule_seg_aa(cx_q4, cy_q4 + 8, h_ex, h_ey + 8, h_hw, Color::rgb(42, 50, 66), 44);
            fb.draw_capsule_seg_aa(cx_q4, cy_q4, h_ex, h_ey, h_hw, Color::rgb(20, 24, 32), 255);
            let m_len = pm_len_q4(264, size);
            let m_hw = pm_len_q4(14, size).max(6);
            let m_ex = cx_q4 + ((m_len * cos_q14(326)) >> 14);
            let m_ey = cy_q4 + ((m_len * sin_q14(326)) >> 14);
            fb.draw_capsule_seg_aa(cx_q4, cy_q4 + 8, m_ex, m_ey + 8, m_hw, Color::rgb(42, 50, 66), 42);
            fb.draw_capsule_seg_aa(cx_q4, cy_q4, m_ex, m_ey, m_hw, Color::rgb(20, 24, 32), 255);

            // Classic Apple `#FF9F0A` orange sweep second hand with unmistakable counterweight tail
            let s_fwd = pm_len_q4(306, size);
            let s_tail = pm_len_q4(124, size);
            let s_hw = pm_len_q4(10, size).max(5);
            let s_tail_hw = pm_len_q4(13, size).max(6);
            let sca = cos_q14(64);
            let ssa = sin_q14(64);
            let orange = Color::rgb(255, 159, 10);
            let sx_tail = cx_q4 - ((s_tail * sca) >> 14);
            let sy_tail = cy_q4 - ((s_tail * ssa) >> 14);
            let sx_tip = cx_q4 + ((s_fwd * sca) >> 14);
            let sy_tip = cy_q4 + ((s_fwd * ssa) >> 14);
            // Subtle shadow + main orange sweep needle + balanced counterweight tail opposite tip
            fb.draw_capsule_seg_aa(
                sx_tail,
                sy_tail + 6,
                sx_tip,
                sy_tip + 6,
                s_hw,
                Color::rgb(64, 42, 18),
                36,
            );
            fb.draw_capsule_seg_aa(cx_q4, cy_q4, sx_tip, sy_tip, s_hw, orange, 255);
            fb.draw_capsule_seg_aa(cx_q4, cy_q4, sx_tail, sy_tail, s_tail_hw, orange, 255);
            fb.fill_ellipse_aa(
                cx_q4,
                cy_q4,
                pm_len_q4(36, size).max(9),
                pm_len_q4(36, size).max(9),
                Color::rgb(20, 24, 32),
                255,
            );
            fb.fill_ellipse_aa(
                cx_q4,
                cy_q4,
                pm_len_q4(20, size).max(6),
                pm_len_q4(20, size).max(6),
                orange,
                255,
            );
            draw_squircle_specular_overlay(fb, x, y, size, 62);
        }
        "sysbench" => {
            fill_squircle_g2_base(
                fb,
                x,
                y,
                size,
                Color::rgb(30, 44, 66),
                Color::rgb(13, 20, 34),
                true,
                Some(64),
                24,
            );
            if size < 14 {
                return;
            }
            let cx_q4 = pm_q4(x, 500, size);
            let cy_q4 = pm_q4(y, 540, size);
            let gauge_r = pm_len_q4(326, size);
            let track_hw = pm_len_q4(42, size).max(10);
            // Smooth AA 240-degree recessed gauge track
            fb.draw_arc_aa(
                cx_q4,
                cy_q4,
                gauge_r,
                track_hw + 5,
                (-222, 128),
                (222, 128),
                true,
                Color::rgb(6, 12, 22),
                134,
            );
            fb.draw_arc_aa(
                cx_q4,
                cy_q4,
                gauge_r,
                track_hw,
                (-222, 128),
                (222, 128),
                true,
                Color::rgb(38, 52, 74),
                224,
            );
            // Smooth color-coded performance sweep (emerald -> amber -> redline)
            fb.draw_arc_aa(
                cx_q4,
                cy_q4,
                gauge_r,
                (track_hw * 78) / 100,
                (-222, 128),
                (0, -256),
                false,
                Color::rgb(48, 209, 88),
                242,
            );
            fb.draw_arc_aa(
                cx_q4,
                cy_q4,
                gauge_r,
                (track_hw * 78) / 100,
                (0, -256),
                (181, -181),
                false,
                Color::rgb(255, 180, 24),
                245,
            );
            fb.draw_arc_aa(
                cx_q4,
                cy_q4,
                gauge_r,
                (track_hw * 78) / 100,
                (181, -181),
                (222, 128),
                false,
                Color::rgb(255, 69, 58),
                245,
            );
            // Crisp Apple crimson-red gauge needle pointing into high-performance zone
            let tip_x = cx_q4 + pm_len_q4(220, size);
            let tip_y = cy_q4 - pm_len_q4(198, size);
            let tail_x = cx_q4 - pm_len_q4(52, size);
            let tail_y = cy_q4 + pm_len_q4(46, size);
            let needle_hw = pm_len_q4(20, size).max(7);
            fb.draw_capsule_seg_aa(
                tail_x,
                tail_y + 10,
                tip_x,
                tip_y + 10,
                needle_hw + 4,
                Color::rgb(0, 0, 0),
                74,
            );
            fb.draw_capsule_seg_grad_aa(
                tail_x,
                tail_y,
                tip_x,
                tip_y,
                needle_hw,
                Color::rgb(255, 92, 82),
                Color::rgb(224, 34, 30),
                255,
            );
            // Machined metallic center hub & lower telemetry accent bar
            fb.draw_circle_shaded_aa(
                q4_to_half(cx_q4),
                q4_to_half(cy_q4),
                q4_to_half(pm_len_q4(68, size)).max(3),
                Color::rgb(255, 255, 255),
                Color::rgb(200, 210, 224),
                Color::rgb(90, 102, 122),
                255,
            );
            fb.draw_capsule_seg_aa(
                pm_q4(x, 300, size),
                pm_q4(y, 792, size),
                pm_q4(x, 700, size),
                pm_q4(y, 792, size),
                pm_len_q4(20, size).max(6),
                Color::rgb(138, 168, 206),
                172,
            );
            draw_squircle_specular_overlay(fb, x, y, size, 64);
        }
        "weather" => {
            draw_suite_weather(fb, x, y, size);
        }
        "hello-cli" => {
            draw_squircle_base(
                fb,
                x,
                y,
                size,
                Color::rgb(16, 185, 129),
                Color::rgb(6, 95, 70),
                true,
            );
            let inset = sc(8, size).max(2);
            let box_s = size.saturating_sub(inset * 2);
            let br = (box_s / 5).max(3);
            fb.fill_rounded_gradient_v(
                x + inset,
                y + inset,
                box_s,
                box_s,
                br,
                Color::rgb(16, 40, 34),
                Color::rgb(8, 22, 18),
            );
            fb.draw_rounded_rect_outline_alpha(
                x + inset,
                y + inset,
                box_s,
                box_s,
                br,
                Color::rgb(167, 243, 208),
                185,
            );
            let hw = pm_len_q4(32, size).max(9);
            let x0 = pm_q4(x, 315, size);
            let x1 = pm_q4(x, 455, size);
            let yt = pm_q4(y, 385, size);
            let ym = pm_q4(y, 500, size);
            let yb = pm_q4(y, 615, size);
            fb.draw_capsule_seg_aa(x0, yt, x1, ym, hw, Color::rgb(110, 231, 183), 255);
            fb.draw_capsule_seg_aa(x0, yb, x1, ym, hw, Color::rgb(110, 231, 183), 255);
            fb.draw_capsule_seg_aa(
                pm_q4(x, 535, size),
                yb,
                pm_q4(x, 695, size),
                yb,
                hw,
                color::WHITE,
                255,
            );
            draw_squircle_specular_overlay(fb, x, y, size, 62);
        }
        "marknote" => {
            draw_squircle_base(
                fb,
                x,
                y,
                size,
                Color::rgb(251, 191, 36),
                Color::rgb(217, 119, 6),
                true,
            );
            let px = x + sc(9, size);
            let py = y + sc(7, size);
            let pw = sc(24, size);
            let ph = sc(28, size);
            let pr = (size / 12).max(2);
            fb.fill_rounded_rect_alpha(px, py + 2, pw, ph, pr, Color::rgb(96, 48, 0), 64);
            fb.fill_rounded_gradient_v(
                px,
                py,
                pw,
                ph,
                pr,
                Color::rgb(255, 254, 250),
                Color::rgb(242, 238, 230),
            );
            // Crisp crimson bookmark ribbon with folded V-notch
            let rx0 = pm_q4(x, 560, size);
            let rx1 = pm_q4(x, 680, size);
            let rxm = (rx0 + rx1) / 2;
            let ry0 = pm_q4(y, 165, size);
            let ry1 = pm_q4(y, 415, size);
            let rym = pm_q4(y, 350, size);
            fb.fill_quad_aa(
                [(rx0, ry0), (rx1, ry0), (rx1, rym), (rx0, rym)],
                Color::rgb(255, 76, 82),
                Color::rgb(218, 34, 42),
                255,
            );
            fb.fill_triangle_aa((rx0, rym), (rxm, rym), (rx0, ry1), Color::rgb(218, 34, 42), 255);
            fb.fill_triangle_aa((rxm, rym), (rx1, rym), (rx1, ry1), Color::rgb(202, 26, 36), 255);
            let lh = pm_len_q4(18, size).max(6);
            for i in 0..3i64 {
                let ly = pm_q4(y, 495 + i * 115, size);
                let lx1 = if i == 2 {
                    pm_q4(x, 595, size)
                } else {
                    pm_q4(x, 705, size)
                };
                fb.draw_capsule_seg_aa(
                    pm_q4(x, 295, size),
                    ly,
                    lx1,
                    ly,
                    lh,
                    Color::rgb(148, 160, 178),
                    215,
                );
            }
            draw_squircle_specular_overlay(fb, x, y, size, 54);
        }
        "devtools" => {
            draw_squircle_base(
                fb,
                x,
                y,
                size,
                Color::rgb(139, 92, 246),
                Color::rgb(76, 29, 149),
                true,
            );
            let cy_q4 = pm_q4(y, 500, size);
            let d = pm_len_q4(135, size);
            let hw = pm_len_q4(32, size).max(9);
            let lx = pm_q4(x, 225, size);
            let rx = pm_q4(x, 775, size);
            fb.draw_capsule_seg_aa(lx + d, cy_q4 - d, lx, cy_q4, hw, color::WHITE, 255);
            fb.draw_capsule_seg_aa(lx, cy_q4, lx + d, cy_q4 + d, hw, color::WHITE, 255);
            fb.draw_capsule_seg_aa(rx - d, cy_q4 - d, rx, cy_q4, hw, color::WHITE, 255);
            fb.draw_capsule_seg_aa(rx, cy_q4, rx - d, cy_q4 + d, hw, color::WHITE, 255);
            fb.draw_capsule_seg_aa(
                pm_q4(x, 555, size),
                cy_q4 - pm_len_q4(175, size),
                pm_q4(x, 445, size),
                cy_q4 + pm_len_q4(175, size),
                hw,
                Color::rgb(216, 180, 254),
                255,
            );
            draw_squircle_specular_overlay(fb, x, y, size, 66);
        }
        "homedash" => {
            draw_squircle_base(
                fb,
                x,
                y,
                size,
                Color::rgb(20, 184, 166),
                Color::rgb(15, 118, 110),
                true,
            );
            let base_y = pm_q4(y, 745, size);
            let bw_r = pm_len_q4(58, size).max(12);
            let tops = [535i64, 315, 425];
            let xs = [295i64, 500, 705];
            for i in 0..3usize {
                let bx = pm_q4(x, xs[i], size);
                let ty = pm_q4(y, tops[i], size);
                fb.draw_capsule_seg_aa(
                    bx,
                    ty + pm_len_q4(24, size),
                    bx,
                    base_y + pm_len_q4(24, size),
                    bw_r,
                    Color::rgb(8, 64, 62),
                    64,
                );
                fb.draw_capsule_seg_grad_aa(
                    bx,
                    ty,
                    bx,
                    base_y,
                    bw_r,
                    Color::rgb(255, 255, 255),
                    Color::rgb(204, 251, 241),
                    255,
                );
            }
            draw_squircle_specular_overlay(fb, x, y, size, 60);
        }
        _ => {
            draw_squircle_base(
                fb,
                x,
                y,
                size,
                Color::rgb(99, 102, 241),
                Color::rgb(55, 48, 163),
                true,
            );
            let px = x + sc(10, size);
            let py = y + sc(10, size);
            let ps = sc(22, size);
            let pr = (ps / 5).max(3);
            fb.fill_rounded_rect_alpha(px, py + 2, ps, ps, pr, Color::rgb(24, 18, 86), 72);
            fb.fill_rounded_gradient_v(
                px,
                py,
                ps,
                ps,
                pr,
                Color::rgb(238, 242, 255),
                Color::rgb(199, 210, 254),
            );
            let rw = pm_len_q4(26, size).max(8);
            fb.draw_capsule_seg_aa(
                pm_q4(x, 260, size),
                pm_q4(y, 500, size),
                pm_q4(x, 740, size),
                pm_q4(y, 500, size),
                rw,
                Color::rgb(79, 70, 229),
                240,
            );
            fb.draw_capsule_seg_aa(
                pm_q4(x, 500, size),
                pm_q4(y, 260, size),
                pm_q4(x, 500, size),
                pm_q4(y, 740, size),
                rw,
                Color::rgb(79, 70, 229),
                240,
            );
            draw_squircle_specular_overlay(fb, x, y, size, 64);
        }
    }
}

/// Draws an authentic iOS 18 `Files` G2 squircle icon: crisp pearl-white squircle tile enclosing
/// a smooth Apple sky-blue (`#5AC8FA -> #007AFF`) layered folder with rounded top tab crease,
/// clean white peeking document sheet, subtle flap shadow, and top-edge specular highlight.
#[allow(dead_code)]
pub fn draw_ios_files_icon(fb: &mut Framebuffer, x: usize, y: usize, size: usize) {
    fill_squircle_g2_base(
        fb,
        x,
        y,
        size,
        Color::rgb(255, 255, 255),
        Color::rgb(236, 241, 248),
        true,
        Some(54),
        20,
    );
    if size < 14 {
        return;
    }

    let fx = x + (size * 14) / 100;
    let fw = (size * 72) / 100;
    let back_y = y + (size * 21) / 100;
    let back_h = (size * 58) / 100;
    let front_y = y + (size * 37) / 100;
    let front_h = (back_y + back_h).saturating_sub(front_y);
    let fr = (size / 10).clamp(2, 6);
    if fw < 8 || back_h < 8 || front_h < 5 {
        return;
    }

    // Soft dual-layer flap shadow cast onto the pearl-white tile
    fb.fill_rounded_rect_alpha(
        fx + 1,
        front_y + 3,
        fw.saturating_sub(2),
        front_h + 1,
        fr,
        Color::rgb(10, 48, 118),
        34,
    );
    fb.fill_rounded_rect_alpha(
        fx,
        front_y + 1,
        fw,
        front_h + 1,
        fr,
        Color::rgb(8, 42, 108),
        46,
    );

    // Back folder body + rounded left tab + smooth sloped shoulder (`#48B4FF -> #006EE6`)
    let tab_drop = (size * 8 / 100).max(2);
    let tab_w = (fw * 38) / 100;
    let tab_r = (fr * 7 / 10).max(2);
    let back_top_col = Color::rgb(72, 180, 255);
    let back_mid_col = Color::rgb(24, 134, 248);
    let back_bot_col = Color::rgb(0, 102, 224);
    fb.fill_rounded_gradient_v(
        fx,
        back_y,
        tab_w.max(tab_r * 2 + 1),
        tab_drop + fr + 2,
        tab_r,
        back_top_col,
        back_mid_col,
    );
    let shoulder_x0 = (fx + tab_w.saturating_sub(tab_r / 2)) as i64 * 16;
    let shoulder_x1 = (fx + tab_w + (fw * 15 / 100).max(3)) as i64 * 16;
    let shoulder_y0 = (back_y as i64) * 16 + 4;
    let shoulder_y1 = ((back_y + tab_drop) as i64) * 16 + 4;
    let shoulder_bot = ((back_y + tab_drop + fr + 2) as i64) * 16;
    fb.fill_quad_aa(
        [
            (shoulder_x0, shoulder_y0),
            (shoulder_x1, shoulder_y1),
            (shoulder_x1, shoulder_bot),
            (shoulder_x0, shoulder_bot),
        ],
        back_top_col,
        back_mid_col,
        255,
    );
    let lower_back_y = back_y + tab_drop;
    let lower_back_h = back_h.saturating_sub(tab_drop);
    fb.fill_rounded_gradient_v(
        fx,
        lower_back_y,
        fw,
        lower_back_h,
        fr,
        back_mid_col,
        back_bot_col,
    );

    // Subtle recessed top tab crease shadow inside folder throat
    let throat_h = front_y.saturating_sub(lower_back_y).max(2);
    fb.fill_rect_alpha(
        fx + 2,
        lower_back_y + throat_h / 2,
        fw.saturating_sub(4),
        (throat_h / 2).max(2),
        Color::rgb(0, 56, 148),
        78,
    );

    // Crisp white peeking document sheet tucked inside pocket
    let paper_inset = (fw * 7 / 100).max(2);
    let paper_x = fx + paper_inset;
    let paper_w = fw.saturating_sub(paper_inset * 2);
    let paper_y = front_y.saturating_sub((size * 5 / 100).max(2));
    let paper_h = (front_y.saturating_sub(paper_y)) + 4;
    if paper_w >= 4 && paper_h >= 2 {
        fb.fill_rounded_rect(paper_x, paper_y, paper_w, paper_h, 2, Color::rgb(252, 254, 255));
        fb.fill_rect_alpha(
            paper_x,
            front_y.saturating_sub(1),
            paper_w,
            1,
            Color::rgb(0, 60, 156),
            68,
        );
    }

    // Smooth Apple sky-blue sculpted front flap (`#5AC8FA -> #007AFF`)
    let sky_top = Color::rgb(90, 200, 250);
    let sky_bot = Color::rgb(0, 122, 255);
    fb.fill_rounded_gradient_v(fx, front_y, fw, front_h, fr, sky_top, sky_bot);

    // Crisp rounded top crease highlight + subtle bottom bevel
    if fw > fr * 2 {
        fb.fill_rect_alpha(
            fx + fr,
            front_y,
            fw.saturating_sub(fr * 2),
            1,
            Color::rgb(230, 248, 255),
            205,
        );
        fb.fill_rect_alpha(
            fx + fr,
            front_y + 1,
            fw.saturating_sub(fr * 2),
            1,
            color::WHITE,
            84,
        );
        fb.fill_rect_alpha(
            fx + fr,
            front_y + front_h.saturating_sub(1),
            fw.saturating_sub(fr * 2),
            1,
            Color::rgb(0, 52, 146),
            84,
        );
    }
    fb.draw_rounded_rect_outline_alpha(fx, front_y, fw, front_h, fr, color::WHITE, 46);
    draw_squircle_specular_overlay_light(fb, x, y, size, 52);
}

/// Renders a rich desktop icon (Macintosh HD, Pictures gallery, Wire-Mesh Trash, Aqua Folder, or App).
pub fn draw_desktop_icon(
    fb: &mut Framebuffer,
    x: usize,
    y: usize,
    size: usize,
    sc_item: &DesktopShortcut,
    trash_count: usize,
) {
    if sc_item.id == "disk" {
        draw_icon_disk(fb, x, y, size);
        return;
    }
    if sc_item.id == "trash" {
        draw_dock_trash_icon(fb, x, y, size, trash_count);
        return;
    }
    match &sc_item.target {
        ShortcutTarget::BuiltinApp(idx) => draw_dock_icon(fb, x, y, size, *idx),
        ShortcutTarget::Package(id) => draw_pkg_icon(fb, x, y, size, id),
        ShortcutTarget::Dir(path) => {
            if path == "disk" {
                draw_icon_disk(fb, x, y, size);
            } else if path == ".Trash" {
                draw_dock_trash_icon(fb, x, y, size, trash_count);
            } else if path.ends_with("Pictures") {
                draw_icon_pictures(fb, x, y, size);
            } else {
                draw_icon_folder(fb, x, y, size);
            }
        }
        ShortcutTarget::File(path) => {
            if wallpaper::is_image_path(path) {
                draw_icon_pictures(fb, x, y, size);
            } else if path.ends_with(".elf") {
                draw_pkg_icon(fb, x, y, size, "hello-cli");
            } else {
                draw_icon_document_typed(fb, x, y, size, path);
            }
        }
    }
}

/// Extension-aware miniature `28x24` icon for Finder Grid & Quick Look views, rendering distinct
/// crisp SDF micro-accents for Code, Audio/Video, Archive, Config/JSON, and Markdown/Text files.
#[allow(clippy::too_many_arguments)]
#[allow(dead_code)]
pub fn draw_finder_item_icon_for_name(
    fb: &mut Framebuffer,
    x: usize,
    y: usize,
    name: &str,
    is_app: bool,
    is_img: bool,
    is_lnk: bool,
    is_dir: bool,
    is_disk: bool,
) {
    if is_disk && is_dir {
        draw_icon_disk(fb, x, y, 26);
    } else if is_app {
        draw_icon_appstore(fb, x + 1, y, 24);
    } else if is_img {
        draw_icon_pictures(fb, x + 1, y, 24);
    } else if is_dir {
        draw_icon_folder(fb, x, y, 26);
    } else if is_lnk {
        draw_icon_document_typed(fb, x + 2, y, 24, name);
        draw_alias_arrow_aa(fb, x + 2, y + 14, 10);
    } else {
        draw_icon_document_typed(fb, x + 2, y, 24, name);
    }
}

/// Draws a miniature `28x24` icon for Finder Grid view (preserves 8-argument caller signature).
#[allow(clippy::too_many_arguments)]
pub fn draw_finder_item_icon(
    fb: &mut Framebuffer,
    x: usize,
    y: usize,
    is_app: bool,
    is_img: bool,
    is_lnk: bool,
    is_dir: bool,
    is_disk: bool,
) {
    draw_finder_item_icon_for_name(fb, x, y, "", is_app, is_img, is_lnk, is_dir, is_disk);
}

// ============================================================================
// All 13 Built-In macOS Sequoia / iOS 18 App Icons
// ============================================================================

/// App 0: Activity Monitor — refined dark obsidian-graphite G2 squircle, ultra-subtle hairline
/// grid, smooth anti-aliased Apple emerald (`#30D158`) ECG pulse trace with soft luminous glow.
fn draw_icon_monitor(fb: &mut Framebuffer, x: usize, y: usize, size: usize) {
    fill_squircle_g2_base(
        fb,
        x,
        y,
        size,
        Color::rgb(36, 41, 48),
        Color::rgb(16, 19, 24),
        true,
        Some(62),
        20,
    );
    if size < 14 {
        return;
    }

    // Ultra-subtle 4x4 hairline oscilloscope grid clipped strictly inside the G2 squircle
    let half_q4 = (size as i64) * 8;
    let g1 = size / 4;
    let g2 = size / 2;
    let g3 = (size * 3) / 4;
    let grid_col = Color::rgb(48, 209, 88);
    let fb_w = fb.width();
    let fb_h = fb.height();
    for ry in 2..size.saturating_sub(2) {
        let is_h = ry == g1 || ry == g2 || ry == g3;
        let py = y + ry;
        if py >= fb_h {
            break;
        }
        let dy_q4 = (ry as i64) * 16 + 8 - half_q4;
        for rx in 2..size.saturating_sub(2) {
            let is_v = rx == g1 || rx == g2 || rx == g3;
            if !is_h && !is_v {
                continue;
            }
            let px = x + rx;
            if px >= fb_w {
                break;
            }
            let dx_q4 = (rx as i64) * 16 + 8 - half_q4;
            let cov = squircle_cov_q4(squircle_g2_sdf_q4(dx_q4, dy_q4, half_q4));
            if cov > 0 {
                let a = mul_alpha(18, cov);
                fb.blend_pixel(px, py, grid_col, a);
            }
        }
    }

    // 9-point authentic P-QRS-T ECG pulse polyline with exact shared Q4 vertices
    let wave: [(i64, i64); 9] = [
        (pt42_q4(x, 5, size), pt42_q4(y, 24, size)),
        (pt42_q4(x, 11, size), pt42_q4(y, 24, size)),
        (pt42_q4(x, 14, size), pt42_q4(y, 20, size)),
        (pt42_q4(x, 16, size), pt42_q4(y, 26, size)),
        (pt42_q4(x, 20, size), pt42_q4(y, 11, size)),
        (pt42_q4(x, 24, size), pt42_q4(y, 32, size)),
        (pt42_q4(x, 27, size), pt42_q4(y, 20, size)),
        (pt42_q4(x, 30, size), pt42_q4(y, 24, size)),
        (pt42_q4(x, 37, size), pt42_q4(y, 24, size)),
    ];

    // Soft restrained luminous emerald glow behind R-wave peak (never harsh neon)
    let (peak_x, peak_y) = wave[4];
    fb.draw_circle_radial_aa(
        q4_to_half(peak_x),
        q4_to_half(peak_y + pm_len_q4(60, size)),
        q4_to_half(pm_len_q4(240, size)).max(5),
        Color::rgb(48, 209, 88),
        Color::rgb(16, 48, 30),
        44,
    );

    let glow_r = pm_len_q4(54, size).max(14);
    let core_r = pm_len_q4(28, size).max(9);
    let hi_r = pm_len_q4(12, size).max(4);

    // Single-pass soft luminous halo + crisp Apple emerald `#30D158` core + refined highlight
    draw_polyline_glow_sdf_aa(fb, &wave, glow_r, Color::rgb(48, 209, 88), 54);
    for seg in wave.windows(2) {
        fb.draw_capsule_seg_aa(
            seg[0].0,
            seg[0].1,
            seg[1].0,
            seg[1].1,
            core_r,
            Color::rgb(48, 209, 88),
            252,
        );
    }
    for seg in wave.windows(2) {
        fb.draw_capsule_seg_aa(
            seg[0].0,
            seg[0].1,
            seg[1].0,
            seg[1].1,
            hi_r,
            Color::rgb(154, 242, 176),
            195,
        );
    }

    // Subtle luminous emerald pulse dot at R-wave apex
    let px2 = q4_to_half(peak_x);
    let py2 = q4_to_half(peak_y);
    fb.draw_circle_radial_aa(
        px2,
        py2,
        q4_to_half(pm_len_q4(86, size)).max(3),
        Color::rgb(122, 238, 152),
        Color::rgb(48, 209, 88),
        78,
    );
    fb.draw_circle_shaded_aa(
        px2,
        py2,
        q4_to_half(pm_len_q4(44, size)).max(2),
        Color::rgb(236, 255, 242),
        Color::rgb(82, 224, 118),
        Color::rgb(30, 168, 68),
        255,
    );
    draw_squircle_specular_overlay(fb, x, y, size, 62);
}

/// App 1: Terminal — macOS Sequoia sleek dark-graphite anodized outer bevel (`#3C3F47 -> #1E2026`)
/// enclosing a velvety deep-black screen (`#0D0F14 -> #181B22`) with subtle top-left glass
/// reflection and crisp monochrome pure-white anti-aliased `>` chevron + clean white `_` cursor.
fn draw_icon_terminal(fb: &mut Framebuffer, x: usize, y: usize, size: usize) {
    fill_squircle_g2_base(
        fb,
        x,
        y,
        size,
        Color::rgb(60, 63, 71),
        Color::rgb(30, 32, 38),
        true,
        Some(64),
        18,
    );
    if size < 14 {
        return;
    }

    // Thin dark-graphite machined bevel (~2px at 42px) enclosing a recessed G2 deep-black screen
    let bezel = ((size * 52) / 1000).clamp(1, 3);
    let in_x = x + bezel;
    let in_y = y + bezel;
    let in_sz = size.saturating_sub(bezel * 2);
    if in_sz < 8 {
        return;
    }
    let in_half_q4 = (in_sz as i64) * 8;
    let den = in_sz.saturating_sub(1).max(1);
    let top_scr = Color::rgb(13, 15, 20);
    let bot_scr = Color::rgb(24, 27, 34);
    let fb_w = fb.width();
    let fb_h = fb.height();

    for ry in 0..in_sz {
        let py = in_y + ry;
        if py >= fb_h {
            break;
        }
        let dy_q4 = (ry as i64) * 16 + 8 - in_half_q4;
        let t = ((ry * 255) / den) as u8;
        let row_col = top_scr.lerp(bot_scr, t);

        for rx in 0..in_sz {
            let px = in_x + rx;
            if px >= fb_w {
                break;
            }
            let dx_q4 = (rx as i64) * 16 + 8 - in_half_q4;
            let sd_q4 = squircle_g2_sdf_q4(dx_q4, dy_q4, in_half_q4);
            let cov = squircle_cov_q4(sd_q4);
            if cov == 0 {
                continue;
            }
            let mut col = row_col;

            // Subtle diagonal top-left optical glass reflection across upper-left screen
            let diag_lim = (in_sz * 62) / 100;
            if rx + ry < diag_lim {
                let sheen = (((diag_lim - (rx + ry)) * 16) / diag_lim.max(1)) as u8;
                col = Color::rgb(220, 232, 248).blend(col, sheen);
            }

            // Delicate recessed 1px inner screen edge shadow (top groove + subtle bottom lift)
            let cov_in = squircle_cov_q4(sd_q4 + 16);
            if cov > cov_in {
                let groove = ((((cov - cov_in) as u32) * 255) / (cov as u32)).min(255) as u8;
                if ry < (in_sz * 58) / 100 {
                    col = Color::rgb(0, 0, 0).blend(col, mul_alpha(160, groove));
                } else {
                    col = Color::rgb(96, 102, 116).blend(col, mul_alpha(44, groove));
                }
            }

            if cov == 255 {
                fb.put_pixel(px, py, col);
            } else {
                fb.blend_pixel(px, py, col, cov);
            }
        }
    }

    // Crisp monochrome pure-white anti-aliased `>` chevron + clean monochrome white `_` cursor
    let hw = pm_len_q4(34, size).max(9);
    let chev: [(i64, i64); 3] = [
        (pm_q4(x, 224, size), pm_q4(y, 296, size)),
        (pm_q4(x, 404, size), pm_q4(y, 446, size)),
        (pm_q4(x, 224, size), pm_q4(y, 596, size)),
    ];
    let ux0 = pm_q4(x, 456, size);
    let ux1 = pm_q4(x, 692, size);
    let uy = pm_q4(y, 596, size);

    // Subtle dark drop shadow beneath pure-white prompt strokes
    let sh_y = pm_len_q4(16, size).max(5);
    fb.draw_capsule_seg_aa(chev[0].0, chev[0].1 + sh_y, chev[1].0, chev[1].1 + sh_y, hw, Color::rgb(0, 0, 0), 96);
    fb.draw_capsule_seg_aa(chev[1].0, chev[1].1 + sh_y, chev[2].0, chev[2].1 + sh_y, hw, Color::rgb(0, 0, 0), 96);
    fb.draw_capsule_seg_aa(ux0, uy + sh_y, ux1, uy + sh_y, hw, Color::rgb(0, 0, 0), 96);

    fb.draw_capsule_seg_aa(chev[0].0, chev[0].1, chev[1].0, chev[1].1, hw, color::WHITE, 255);
    fb.draw_capsule_seg_aa(chev[1].0, chev[1].1, chev[2].0, chev[2].1, hw, color::WHITE, 255);
    fb.draw_capsule_seg_aa(ux0, uy, ux1, uy, hw, color::WHITE, 255);

    draw_squircle_specular_overlay(fb, x, y, size, 64);
}

/// App 2: Finder — macOS Sequoia smooth continuous S-curve center divide (zero sharp zig-zag),
/// rich pillowed sky-blue (`#38B6FF -> #0066E6`) left half vs luminous pearl-white
/// (`#FFFFFF -> #DEE6F0`) right half, refined subtle oval pill eyes, and smooth round-capped
/// smile arc with soft inner shading.
fn draw_icon_finder(fb: &mut Framebuffer, x: usize, y: usize, size: usize) {
    if size < 14 {
        draw_squircle_base(
            fb,
            x,
            y,
            size,
            Color::rgb(56, 182, 255),
            Color::rgb(0, 102, 230),
            true,
        );
        return;
    }

    draw_squircle_shadow_g2(fb, x, y, size);

    let half_q4 = (size as i64) * 8;
    let s_q4 = (size as i64) * 16;
    let den = size.saturating_sub(1).max(1);
    let left_top = Color::rgb(56, 182, 255);
    let left_bot = Color::rgb(0, 102, 230);
    let right_top = Color::rgb(255, 255, 255);
    let right_bot = Color::rgb(222, 230, 240);
    let sh_w_q4 = pm_len_q4(84, size).max(32);
    let dome_h = (size * 42 / 100).max(1);
    let fb_w = fb.width();
    let fb_h = fb.height();

    // Smooth continuous C1 cubic Hermite S-curve for Finder's nose bridge (no sharp zig-zag!):
    // sweeps gracefully from upper forehead (562) -> gentle nose curve (446) -> smooth inflection
    // across mid-lower face -> soft chin center (508).
    let split_norm_at = |yn: i64| -> i64 {
        if yn <= 510 {
            // Smooth upper sweep from (0, 562) to (510, 446)
            let t = (yn * 1000) / 510;
            let h = (t * t * (3000 - 2 * t)) / 1_000_000;
            562 - (116 * h) / 1000
        } else if yn <= 620 {
            // Smooth organic S-curve bend across nose bridge from (510, 446) to (620, 536)
            let t = ((yn - 510) * 1000) / 110;
            let h = (t * t * (3000 - 2 * t)) / 1_000_000;
            446 + (90 * h) / 1000
        } else {
            // Graceful taper down chin from (620, 536) to (1000, 504)
            let t = ((yn - 620) * 1000) / 380;
            let h = (t * t * (3000 - 2 * t)) / 1_000_000;
            536 - (32 * h) / 1000
        }
    };

    for ry in 0..size {
        let py = y + ry;
        if py >= fb_h {
            break;
        }
        let py_q4 = (ry as i64) * 16 + 8;
        let dy_q4 = py_q4 - half_q4;
        let yn = (py_q4 * 1000) / s_q4;
        let t_v = ((ry * 255) / den) as u8;
        let col_blue_row = left_top.lerp(left_bot, t_v);
        let col_pearl = right_top.lerp(right_bot, t_v);
        let split_q4 = (s_q4 * split_norm_at(yn)) / 1000;

        for rx in 0..size {
            let px = x + rx;
            if px >= fb_w {
                break;
            }
            let px_q4 = (rx as i64) * 16 + 8;
            let dx_q4 = px_q4 - half_q4;
            let sd_q4 = squircle_g2_sdf_q4(dx_q4, dy_q4, half_q4);
            let cov = squircle_cov_q4(sd_q4);
            if cov == 0 {
                continue;
            }

            // Subtle pillowed radial highlight on sky-blue left face
            let pdx = (rx as i64) * 1000 / (size as i64) - 260;
            let pdy = yn - 260;
            let pd2 = pdx * pdx + pdy * pdy;
            let col_blue = if pd2 < 140_000 {
                let lift = (((140_000 - pd2) * 38) / 140_000) as u8;
                Color::rgb(132, 220, 255).blend(col_blue_row, lift)
            } else {
                col_blue_row
            };

            let diff = px_q4 - split_q4;
            let right_w = (((diff + 10) * 255) / 20).clamp(0, 255) as u8;
            let mut col = col_pearl.blend(col_blue, right_w);

            // Soft sky-blue-gray depth shadow cast gently onto right pearl-white face
            if diff > 0 && diff < sh_w_q4 {
                let rem = sh_w_q4 - diff;
                let sh_a = ((rem * rem * 58) / (sh_w_q4 * sh_w_q4).max(1)).clamp(0, 58) as u8;
                col = Color::rgb(42, 86, 152).blend(col, sh_a);
            }

            // Gentle upper dome glass sheen across both faces
            if ry < dome_h {
                let sheen = (((dome_h - ry) * 18) / dome_h) as u8;
                col = color::WHITE.blend(col, sheen);
            }

            if cov == 255 {
                fb.put_pixel(px, py, col);
            } else {
                fb.blend_pixel(px, py, col, cov);
            }
        }
    }

    // Refined subtle oval pill eyes (`#162640`) — compact elegant ovals, never tall blocky bars
    let navy = Color::rgb(22, 38, 64);
    let eye_rx = pm_len_q4(27, size).max(8);
    let eye_ry = pm_len_q4(54, size).max(13);
    let ey = pm_q4(y, 366, size);
    let elx = pm_q4(x, 286, size);
    let erx = pm_q4(x, 714, size);
    fb.fill_ellipse_aa(elx, ey + pm_len_q4(8, size), eye_rx, eye_ry, Color::rgb(12, 46, 108), 38);
    fb.fill_ellipse_aa(erx, ey + pm_len_q4(8, size), eye_rx, eye_ry, Color::rgb(142, 162, 192), 48);
    fb.fill_ellipse_aa(elx, ey, eye_rx, eye_ry, navy, 252);
    fb.fill_ellipse_aa(erx, ey, eye_rx, eye_ry, navy, 252);
    if size >= 28 {
        let cr = pm_len_q4(9, size).max(4);
        fb.fill_ellipse_aa(elx - eye_rx / 4, ey - eye_ry / 3, cr, cr, color::WHITE, 118);
        fb.fill_ellipse_aa(erx - eye_rx / 4, ey - eye_ry / 3, cr, cr, color::WHITE, 118);
    }

    // Smooth round-capped smile arc with soft inner depth shading
    let smile_hw = pm_len_q4(23, size).max(8);
    let s_cx = pm_q4(x, 500, size);
    let s_cy = pm_q4(y, 505, size);
    let s_rad = pm_len_q4(312, size);
    // Soft inner shadow halo hugging the smile groove
    fb.draw_arc_aa(
        s_cx,
        s_cy + pm_len_q4(12, size),
        s_rad,
        smile_hw + pm_len_q4(8, size),
        (214, 140),
        (-214, 140),
        false,
        Color::rgb(28, 68, 128),
        52,
    );
    fb.draw_arc_aa(
        s_cx,
        s_cy,
        s_rad,
        smile_hw,
        (214, 140),
        (-214, 140),
        false,
        navy,
        250,
    );
    // Subtle inner top highlight along the concave lip of the smile
    fb.draw_arc_aa(
        s_cx,
        s_cy - pm_len_q4(6, size),
        s_rad.saturating_sub(smile_hw / 2),
        (smile_hw / 3).max(4),
        (196, 164),
        (-196, 164),
        false,
        Color::rgb(82, 116, 168),
        76,
    );

    draw_squircle_specular_overlay(fb, x, y, size, 56);
}

/// App 3: Notes — authentic macOS Sequoia / iOS 18 Notes pad (ZERO clip-art pencil!):
/// warm golden-amber textured top bar (`#FFD43B -> #F59E0B`), subtle warm shadow under header,
/// crisp subtle perforated dot divider, clean warm-cream ruled paper body (`#FFFDF8 -> #F4F0E6`),
/// and crisp subtle light-gray horizontal ruled lines.
fn draw_icon_notes(fb: &mut Framebuffer, x: usize, y: usize, size: usize) {
    if size < 14 {
        draw_squircle_base(
            fb,
            x,
            y,
            size,
            Color::rgb(255, 212, 59),
            Color::rgb(244, 240, 230),
            true,
        );
        return;
    }

    draw_squircle_shadow_g2(fb, x, y, size);

    let half_q4 = (size as i64) * 8;
    let hdr_h = ((size * 28) / 100).max(5);
    let hdr_den = hdr_h.saturating_sub(1).max(1);
    let body_h = size.saturating_sub(hdr_h).max(1);
    let body_den = body_h.saturating_sub(1).max(1);
    let hdr_top = Color::rgb(255, 214, 68);
    let hdr_bot = Color::rgb(245, 158, 11);
    let paper_top = Color::rgb(255, 253, 248);
    let paper_bot = Color::rgb(244, 240, 230);
    let hdr_gloss_h = ((hdr_h * 56) / 100).max(2);
    let gloss_h = (size * 38 / 100).max(1);
    let fb_w = fb.width();
    let fb_h = fb.height();

    for ry in 0..size {
        let py = y + ry;
        if py >= fb_h {
            break;
        }
        let dy_q4 = (ry as i64) * 16 + 8 - half_q4;
        let mut row_col = if ry < hdr_h {
            let mut c = hdr_top.lerp(hdr_bot, ((ry * 255) / hdr_den) as u8);
            // Subtle soft micro-gloss along upper crown of silky golden-amber header
            if ry < hdr_gloss_h {
                let top_sheen = (((hdr_gloss_h - ry) * 26) / hdr_gloss_h) as u8;
                c = color::WHITE.blend(c, top_sheen);
            }
            // Subtle warm bronze lower bevel lip transitioning cleanly into seam
            if ry + 1 == hdr_h {
                c = Color::rgb(206, 122, 12).blend(c, 92);
            }
            c
        } else {
            paper_top.lerp(paper_bot, (((ry - hdr_h) * 255) / body_den) as u8)
        };

        // Crisp 1px warm bronze bottom seam + smooth descending contact shadow onto paper
        if ry == hdr_h {
            row_col = Color::rgb(168, 98, 14).blend(row_col, 178);
        } else if ry == hdr_h + 1 {
            row_col = Color::rgb(138, 86, 20).blend(row_col, 62);
        } else if ry == hdr_h + 2 {
            row_col = Color::rgb(156, 114, 58).blend(row_col, 24);
        }

        if ry >= hdr_h && ry < gloss_h {
            let sheen = (((gloss_h - ry) * 12) / gloss_h) as u8;
            row_col = color::WHITE.blend(row_col, sheen);
        }

        for rx in 0..size {
            let px = x + rx;
            if px >= fb_w {
                break;
            }
            let dx_q4 = (rx as i64) * 16 + 8 - half_q4;
            let sd_q4 = squircle_g2_sdf_q4(dx_q4, dy_q4, half_q4);
            let cov = squircle_cov_q4(sd_q4);
            if cov == 0 {
                continue;
            }
            if cov == 255 {
                fb.put_pixel(px, py, row_col);
            } else {
                fb.blend_pixel(px, py, row_col, cov);
            }
        }
    }

    // Clean subtle perforated dot divider tucked neatly under the warm bronze seam
    let perf_y_q4 = ((y + hdr_h) as i64) * 16 + pm_len_q4(64, size).max(24);
    let dot_r = pm_len_q4(12, size).max(5);
    let dot_col = Color::rgb(178, 166, 144);
    let n_dots = if size >= 40 { 11usize } else if size >= 26 { 8 } else { 5 };
    let pad_pm = 115i64;
    let span_pm = 1000 - pad_pm * 2;
    for i in 0..n_dots {
        let pm_x = if n_dots > 1 {
            pad_pm + (span_pm * (i as i64)) / ((n_dots - 1) as i64)
        } else {
            500
        };
        fb.fill_ellipse_aa(pm_q4(x, pm_x, size), perf_y_q4, dot_r, dot_r, dot_col, 176);
    }

    // Clean crisp subtle light-gray horizontal ruled lines across the warm-cream paper body
    let body_top = y + hdr_h + (size * 15 / 100).max(4);
    let body_bot = y + size.saturating_sub((size * 11 / 100).max(3));
    let span_y = body_bot.saturating_sub(body_top);
    let lx_pad = (size * 10 / 100).max(3);
    let line_w = size.saturating_sub(lx_pad * 2);
    let rule_col = Color::rgb(192, 188, 178);
    for i in 0..4usize {
        let ly = body_top + (span_y * i) / 3;
        if ly < y + size.saturating_sub(2) && line_w > 2 {
            fb.fill_rect_alpha(x + lx_pad, ly, line_w, 1, rule_col, 155);
        }
    }

    draw_squircle_specular_overlay_light(fb, x, y, size, 54);
}

/// App 4: Calculator — sleek dark graphite G2 squircle, dark graphite top screen with crisp
/// legible right-aligned `0`, evenly sized circular keys (silver `#A5A5A7` top-row functions,
/// dark charcoal `#3A3A3C` numbers, rich Apple orange `#FF9F0A` operator column + wide
/// horizontal orange `=` pill).
fn draw_icon_calculator(fb: &mut Framebuffer, x: usize, y: usize, size: usize) {
    fill_squircle_g2_base(
        fb,
        x,
        y,
        size,
        Color::rgb(46, 46, 50),
        Color::rgb(26, 26, 29),
        true,
        Some(64),
        22,
    );
    if size < 14 {
        return;
    }

    // Dark graphite recessed top screen (`#161618 -> #202024`) with subtle top-lit rim
    let disp_x = x + (size * 10) / 100;
    let disp_y = y + (size * 9) / 100;
    let disp_w = size.saturating_sub((size * 20) / 100);
    let disp_h = ((size * 24) / 100).max(5);
    let disp_r = (disp_h / 3).max(2);
    fb.fill_rounded_gradient_v(
        disp_x,
        disp_y,
        disp_w,
        disp_h,
        disp_r,
        Color::rgb(18, 18, 21),
        Color::rgb(30, 30, 34),
    );
    fb.draw_rounded_rect_outline_alpha(
        disp_x,
        disp_y,
        disp_w,
        disp_h,
        disp_r,
        Color::rgb(220, 224, 232),
        34,
    );

    // Crisp legible right-aligned pure-white `0` shifted comfortably down-left with clean
    // breathing room from the top-right bezel
    let z_cx = ((disp_x + disp_w) as i64) * 16 - pm_len_q4(154, size).max(42);
    let z_cy = (disp_y as i64) * 16 + ((disp_h as i64) * 9);
    let z_ry = (((disp_h as i64) * 16 * 31) / 100).max(14);
    let z_rx = ((z_ry * 66) / 100).max(10);
    fb.fill_ellipse_aa(z_cx, z_cy, z_rx, z_ry, Color::rgb(252, 253, 255), 255);
    fb.fill_ellipse_aa(
        z_cx,
        z_cy,
        (z_rx * 48) / 100,
        (z_ry * 56) / 100,
        Color::rgb(22, 22, 26),
        255,
    );

    // Evenly filled 4x4 bottom circular keypad grid + wide horizontal orange `=` pill (cols 2..3)
    let col_pm: [i64; 4] = [202, 400, 598, 796];
    let row_pm: [i64; 4] = [414, 556, 698, 840];
    let key_r_q4 = pm_len_q4(66, size).max(13);
    let key_r2 = q4_to_half(key_r_q4).max(2);
    let sh_off_q4 = pm_len_q4(13, size).max(5);

    for (r_i, &ry_pm) in row_pm.iter().enumerate() {
        let cy_q4 = pm_q4(y, ry_pm, size);
        let cy2 = q4_to_half(cy_q4);

        if r_i == 3 {
            // Row 4: Col 0 & Col 1 dark charcoal `#3A3A3C` circles
            for c_i in 0..2usize {
                let cx_q4 = pm_q4(x, col_pm[c_i], size);
                let cx2 = q4_to_half(cx_q4);
                fb.draw_circle_aa_alpha(cx2, cy2 + 1, key_r2, Color::rgb(0, 0, 0), 62);
                fb.draw_circle_shaded_aa(
                    cx2,
                    cy2,
                    key_r2,
                    Color::rgb(82, 82, 86),
                    Color::rgb(58, 58, 60),
                    Color::rgb(42, 42, 45),
                    255,
                );
            }
            // Col 2 + Col 3: Wide horizontal rich Apple orange (`#FF9F0A`) `=` pill
            let x0_q4 = pm_q4(x, col_pm[2], size);
            let x1_q4 = pm_q4(x, col_pm[3], size);
            fb.draw_capsule_seg_aa(
                x0_q4,
                cy_q4 + sh_off_q4,
                x1_q4,
                cy_q4 + sh_off_q4,
                key_r_q4,
                Color::rgb(0, 0, 0),
                64,
            );
            fb.draw_capsule_seg_grad_aa(
                x0_q4,
                cy_q4,
                x1_q4,
                cy_q4,
                key_r_q4,
                Color::rgb(255, 184, 58),
                Color::rgb(228, 128, 0),
                255,
            );
            // Subtle crisp white `=` bar accent centered inside wide orange pill at `size >= 36`
            if size >= 36 {
                let eq_cx = (x0_q4 + x1_q4) / 2;
                let eq_hw = pm_len_q4(58, size);
                let eq_dy = pm_len_q4(18, size).max(6);
                let eq_r = pm_len_q4(10, size).max(4);
                fb.draw_capsule_seg_aa(eq_cx - eq_hw, cy_q4 - eq_dy, eq_cx + eq_hw, cy_q4 - eq_dy, eq_r, color::WHITE, 232);
                fb.draw_capsule_seg_aa(eq_cx - eq_hw, cy_q4 + eq_dy, eq_cx + eq_hw, cy_q4 + eq_dy, eq_r, color::WHITE, 232);
            }
            continue;
        }

        for (c_i, &cx_pm) in col_pm.iter().enumerate() {
            let cx_q4 = pm_q4(x, cx_pm, size);
            let cx2 = q4_to_half(cx_q4);
            let (l_col, m_col, r_col) = if c_i == 3 {
                // Rich Apple orange `#FF9F0A` operator column
                (
                    Color::rgb(255, 198, 86),
                    Color::rgb(255, 159, 10),
                    Color::rgb(214, 118, 0),
                )
            } else if r_i == 0 {
                // Top-row silver `#A5A5A7` function circles
                (
                    Color::rgb(206, 206, 210),
                    Color::rgb(165, 165, 167),
                    Color::rgb(126, 126, 130),
                )
            } else {
                // Dark charcoal `#3A3A3C` number circles
                (
                    Color::rgb(82, 82, 86),
                    Color::rgb(58, 58, 60),
                    Color::rgb(42, 42, 45),
                )
            };
            fb.draw_circle_aa_alpha(cx2, cy2 + 1, key_r2, Color::rgb(0, 0, 0), 62);
            fb.draw_circle_shaded_aa(cx2, cy2, key_r2, l_col, m_col, r_col, 255);
        }
    }

    draw_squircle_specular_overlay(fb, x, y, size, 64);
}

/// App 5: Paint / Creative Studio — rich berry-indigo G2 squircle, sculpted ivory artist
/// palette with thumb cutout, 5 balanced glossy 3D paint dabs, and diagonal studio brush with
/// smooth AA brushed-silver metallic ferrule and tapered bristle tip.
fn draw_icon_paint(fb: &mut Framebuffer, x: usize, y: usize, size: usize) {
    fill_squircle_g2_base(
        fb,
        x,
        y,
        size,
        Color::rgb(255, 92, 158),
        Color::rgb(94, 92, 230),
        true,
        Some(54),
        26,
    );
    if size < 14 {
        return;
    }

    // Soft cast shadow beneath artist palette
    fb.fill_ellipse_aa(
        pm_q4(x, 490, size),
        pm_q4(y, 572, size),
        pm_len_q4(352, size),
        pm_len_q4(292, size),
        Color::rgb(32, 14, 72),
        64,
    );

    let pcx = pm_q4(x, 485, size);
    let pcy = pm_q4(y, 535, size);
    let prx = pm_len_q4(358, size).max(32);
    let pry = pm_len_q4(300, size).max(28);
    let bite_x = pm_q4(x, 850, size);
    let bite_y = pm_q4(y, 704, size);
    let bite_r = pm_len_q4(130, size);
    let hole_x = pm_q4(x, 606, size);
    let hole_y = pm_q4(y, 686, size);
    let hole_rx = pm_len_q4(50, size).max(10);
    let hole_ry = pm_len_q4(40, size).max(8);

    let min_x = x.saturating_add(1).min(fb.width());
    let max_x = x.saturating_add(size.saturating_sub(1)).min(fb.width());
    let min_y = y.saturating_add(1).min(fb.height());
    let max_y = y.saturating_add(size.saturating_sub(1)).min(fb.height());
    let ivory_top = Color::rgb(255, 252, 246);
    let ivory_bot = Color::rgb(232, 224, 212);
    let y_span = (pry * 2).max(1);

    let bite_fillet = pm_len_q4(36, size).max(10);
    let inv_rx = (65_536i64) / prx;
    let inv_ry = (65_536i64) / pry;

    for py in min_y..max_y {
        let qy = (py as i64) * 16 + 8;
        let dy = qy - pcy;
        let t_v = (((dy + pry) * 255) / y_span).clamp(0, 255) as u8;
        let row_ivory = ivory_top.lerp(ivory_bot, t_v);
        let bdy = qy - bite_y;
        let hdy = qy - hole_y;
        // Exact gradient-normalized ellipse Y terms (Q12 normalized)
        let ey = (dy * 4096) / pry;
        let ey2 = ey * ey;
        let gy = (ey * inv_ry) >> 12;
        let gy2 = gy * gy;

        for px in min_x..max_x {
            let qx = (px as i64) * 16 + 8;
            let dx = qx - pcx;
            let ex = (dx * 4096) / prx;
            let nr = fb::isqrt_u64((ex * ex + ey2) as u64) as i64;
            let gx = (ex * inv_rx) >> 12;
            let grad_q12 = fb::isqrt_u64((gx * gx + gy2) as u64).max(1) as i64;
            let d_oval = if nr <= 16 {
                -pry
            } else {
                (((nr - 4096) * 16) / grad_q12).clamp(-pry, prx)
            };

            let bdx = qx - bite_x;
            let d_bite = fb::isqrt_u64((bdx * bdx + bdy * bdy) as u64) as i64 - bite_r;

            let hdx = qx - hole_x;
            let hnx = (hdx * 256) / hole_rx;
            let hny = (hdy * 256) / hole_ry;
            let hnr = fb::isqrt_u64((hnx * hnx + hny * hny) as u64) as i64;
            let d_hole = ((hnr - 256) * hole_ry) / 256;

            // Smooth corner fillet where the bite cutout meets the palette contour
            let d_body = -sdf_smin_q4(-d_oval, d_bite, bite_fillet);
            let sd = d_body.max(-d_hole);
            let cov = squircle_cov_q4(sd);
            if cov == 0 {
                continue;
            }
            let mut col = row_ivory;
            if sd > -24 {
                let rim_t = (24 + sd).clamp(0, 24);
                if dy < 0 {
                    let w_hi = ((rim_t * 96) / 24) as u8;
                    col = color::WHITE.blend(col, w_hi);
                } else {
                    let w_sh = ((rim_t * 62) / 24) as u8;
                    col = Color::rgb(154, 136, 126).blend(col, w_sh);
                }
            }
            if d_hole < 24 && d_hole > -6 {
                let h_t = (24 - d_hole).clamp(0, 24);
                col = Color::rgb(122, 102, 92).blend(col, ((h_t * 74) / 24) as u8);
            }
            if cov == 255 {
                fb.put_pixel(px, py, col);
            } else {
                fb.blend_pixel(px, py, col, cov);
            }
        }
    }

    // 5 balanced glossy 3D color dabs arranged around the palette rim
    let dot_r2 = q4_to_half(pm_len_q4(54, size)).max(2);
    let domes: [(i64, i64, Color, Color, Color); 5] = [
        (232, 540, Color::rgb(255, 146, 152), Color::rgb(240, 42, 58), Color::rgb(154, 18, 34)),
        (278, 392, Color::rgb(255, 240, 134), Color::rgb(255, 178, 0), Color::rgb(186, 106, 0)),
        (406, 318, Color::rgb(138, 248, 180), Color::rgb(42, 202, 96), Color::rgb(16, 122, 56)),
        (554, 332, Color::rgb(136, 222, 255), Color::rgb(14, 160, 240), Color::rgb(8, 90, 156)),
        (338, 688, Color::rgb(224, 186, 255), Color::rgb(140, 92, 248), Color::rgb(82, 40, 178)),
    ];
    for &(dx_pm, dy_pm, l_c, m_c, r_c) in &domes {
        let cx2 = q4_to_half(pm_q4(x, dx_pm, size));
        let cy2 = q4_to_half(pm_q4(y, dy_pm, size));
        fb.draw_circle_aa_alpha(cx2, cy2 + 1, dot_r2, Color::rgb(64, 48, 38), 58);
        fb.draw_circle_shaded_aa(cx2, cy2, dot_r2, l_c, m_c, r_c, 255);
    }

    // Refined diagonal studio paintbrush with high-contrast brushed-silver metallic ferrule
    let br_tip = (pm_q4(x, 472, size), pm_q4(y, 562, size));
    let br_fer0 = (pm_q4(x, 578, size), pm_q4(y, 496, size));
    let br_fer1 = (pm_q4(x, 668, size), pm_q4(y, 440, size));
    let br_end = (pm_q4(x, 876, size), pm_q4(y, 308, size));
    let br_r = pm_len_q4(33, size).max(9);
    let br_shx = pm_len_q4(16, size).max(5);
    let br_shy = pm_len_q4(32, size).max(9);

    fb.draw_capsule_seg_aa(
        br_fer0.0 + br_shx,
        br_fer0.1 + br_shy,
        br_end.0 + br_shx,
        br_end.1 + br_shy,
        br_r,
        Color::rgb(34, 18, 56),
        62,
    );
    fb.draw_capsule_seg_grad_aa(
        br_fer1.0,
        br_fer1.1,
        br_end.0,
        br_end.1,
        br_r,
        Color::rgb(184, 118, 68),
        Color::rgb(92, 50, 24),
        255,
    );
    // Crisp dark machined collar halo beneath the brushed-silver ferrule so it separates cleanly
    // against the blue paint dab & ivory palette
    fb.draw_capsule_seg_aa(
        br_fer0.0,
        br_fer0.1,
        br_fer1.0,
        br_fer1.1,
        (br_r * 124) / 100,
        Color::rgb(34, 42, 62),
        164,
    );
    fb.draw_capsule_seg_grad_aa(
        br_fer0.0,
        br_fer0.1,
        br_fer1.0,
        br_fer1.1,
        (br_r * 108) / 100,
        Color::rgb(232, 240, 250),
        Color::rgb(112, 124, 146),
        255,
    );
    // Gleaming pure-white cylindrical specular highlight streak along upper-left ridge of ferrule
    let hi_nx = -((br_r * 36) / 100);
    let hi_ny = -((br_r * 58) / 100);
    fb.draw_capsule_seg_aa(
        br_fer0.0 + hi_nx,
        br_fer0.1 + hi_ny,
        br_fer1.0 + hi_nx,
        br_fer1.1 + hi_ny,
        (br_r * 34 / 100).max(5),
        color::WHITE,
        244,
    );
    // Twin crisp machined crimp grooves across the brushed-silver ferrule
    let crimp_a = ((br_fer0.0 * 2 + br_fer1.0) / 3, (br_fer0.1 * 2 + br_fer1.1) / 3);
    let crimp_b = ((br_fer0.0 + br_fer1.0 * 2) / 3, (br_fer0.1 + br_fer1.1 * 2) / 3);
    let cr_dx = (br_r * 38) / 100;
    let cr_dy = (br_r * 62) / 100;
    let cr_r = (br_r / 5).max(4);
    for &(cx_c, cy_c) in &[crimp_a, crimp_b] {
        fb.draw_capsule_seg_aa(
            cx_c - cr_dx,
            cy_c - cr_dy,
            cx_c + cr_dx,
            cy_c + cr_dy,
            cr_r,
            Color::rgb(46, 54, 72),
            192,
        );
    }
    // Smoothly tapered cyan-dipped bristle tip
    let p_dx = (br_r * 52) / 100;
    let p_dy = (br_r * 85) / 100;
    fb.fill_ellipse_aa(
        (br_tip.0 + br_fer0.0 * 2) / 3,
        (br_tip.1 + br_fer0.1 * 2) / 3,
        (br_r * 112) / 100,
        (br_r * 112) / 100,
        Color::rgb(18, 186, 228),
        255,
    );
    fb.fill_triangle_aa(
        br_tip,
        (br_fer0.0 - p_dx, br_fer0.1 - p_dy),
        (br_fer0.0 + p_dx, br_fer0.1 + p_dy),
        Color::rgb(24, 196, 236),
        255,
    );
    fb.fill_triangle_aa(
        br_tip,
        (br_fer0.0 - p_dx, br_fer0.1 - p_dy),
        br_fer0,
        Color::rgb(138, 240, 255),
        178,
    );

    draw_squircle_specular_overlay(fb, x, y, size, 54);
}

/// App 6: App Store — vibrant Apple ocean-blue G2 gradient (`#1FB6FF -> #0062E3`) with 3
/// overlapping rounded-cylinder white bars forming `A` and subtle dark crossing shadows at
/// the bar intersections.
fn draw_icon_appstore(fb: &mut Framebuffer, x: usize, y: usize, size: usize) {
    fill_squircle_g2_base(
        fb,
        x,
        y,
        size,
        Color::rgb(31, 182, 255),
        Color::rgb(0, 98, 227),
        true,
        Some(54),
        28,
    );
    if size < 14 {
        return;
    }

    let hw = pm_len_q4(42, size).max(10);
    let sh_dx = pm_len_q4(12, size).max(4);
    let sh_dy = pm_len_q4(24, size).max(7);
    let shadow_col = Color::rgb(0, 38, 126);
    let top_white = Color::rgb(255, 255, 255);
    let bot_white = Color::rgb(232, 244, 255);

    let h_l0 = (pm_q4(x, 196, size), pm_q4(y, 636, size));
    let h_l1 = (pm_q4(x, 578, size), pm_q4(y, 636, size));
    let h_r0 = (pm_q4(x, 774, size), pm_q4(y, 636, size));
    let h_r1 = (pm_q4(x, 810, size), pm_q4(y, 636, size));

    let l_top = (pm_q4(x, 546, size), pm_q4(y, 208, size));
    let l_bot = (pm_q4(x, 256, size), pm_q4(y, 750, size));

    let r_top = (pm_q4(x, 454, size), pm_q4(y, 208, size));
    let r_bot = (pm_q4(x, 744, size), pm_q4(y, 750, size));

    // Soft downward drop shadows beneath the 3 cylindrical bars
    fb.draw_capsule_seg_aa(h_l0.0 + sh_dx, h_l0.1 + sh_dy, h_l1.0 + sh_dx, h_l1.1 + sh_dy, hw, shadow_col, 56);
    fb.draw_capsule_seg_aa(h_r0.0 + sh_dx, h_r0.1 + sh_dy, h_r1.0 + sh_dx, h_r1.1 + sh_dy, hw, shadow_col, 56);
    fb.draw_capsule_seg_aa(l_top.0 + sh_dx, l_top.1 + sh_dy, l_bot.0 + sh_dx, l_bot.1 + sh_dy, hw, shadow_col, 56);
    fb.draw_capsule_seg_aa(r_top.0 + sh_dx, r_top.1 + sh_dy, r_bot.0 + sh_dx, r_bot.1 + sh_dy, hw, shadow_col, 56);

    // 1. Horizontal crossbar (with iconic Apple gap before right-leg cross-over)
    fb.draw_capsule_seg_grad_aa(h_l0.0, h_l0.1, h_l1.0, h_l1.1, hw, top_white, bot_white, 255);
    fb.draw_capsule_seg_grad_aa(h_r0.0, h_r0.1, h_r1.0, h_r1.1, hw, top_white, bot_white, 255);

    // 2. Left leg `/` crossing OVER horizontal bar with subtle dark crossing shadow at intersection
    fb.draw_capsule_seg_aa(
        pm_q4(x, 356, size),
        pm_q4(y, 564, size),
        pm_q4(x, 294, size),
        pm_q4(y, 682, size),
        (hw * 134) / 100,
        Color::rgb(0, 42, 138),
        118,
    );
    fb.draw_capsule_seg_grad_aa(l_top.0, l_top.1, l_bot.0, l_bot.1, hw, top_white, bot_white, 255);

    // 3. Right leg `\` crossing OVER left leg at apex with subtle dark crossing shadow
    fb.draw_capsule_seg_aa(
        pm_q4(x, 470, size),
        pm_q4(y, 242, size),
        pm_q4(x, 548, size),
        pm_q4(y, 386, size),
        (hw * 132) / 100,
        Color::rgb(0, 42, 138),
        122,
    );
    fb.draw_capsule_seg_grad_aa(r_top.0, r_top.1, r_bot.0, r_bot.1, hw, top_white, bot_white, 255);

    draw_squircle_specular_overlay(fb, x, y, size, 56);
}

/// Pure-integer quadratic smooth-minimum (`smin`) for organic SDF blending in Q4 units.
#[inline]
fn sdf_smin_q4(a: i64, b: i64, k: i64) -> i64 {
    let diff = (a - b).abs();
    if k <= 0 || diff >= k {
        a.min(b)
    } else {
        let h = k - diff;
        a.min(b) - (h * h) / (4 * k)
    }
}

/// App 7: Settings — macOS Sequoia / iOS 18 machined concentric metallic gears: brushed anodized
/// silver G2 squircle (`#E4E7EE -> #989FA9`), clean subtle recessed slate ring (`#6E7480 -> #8A919E`)
/// with tight drop shadow, 4x4 supersampled AA gunmetal 12-tooth outer precision gear (zero diagonal
/// stair-stepping), counter-shaded inner 6-spoke wheel, and chrome center hub ring.
fn draw_icon_settings(fb: &mut Framebuffer, x: usize, y: usize, size: usize) {
    fill_squircle_g2_base(
        fb,
        x,
        y,
        size,
        Color::rgb(232, 236, 242),
        Color::rgb(160, 167, 178),
        true,
        Some(58),
        24,
    );
    if size < 14 {
        return;
    }

    let s_q4 = (size as i64) * 16;
    let cx_q4 = (x as i64) * 16 + s_q4 / 2;
    let cy_q4 = (y as i64) * 16 + s_q4 / 2;
    let cx2 = q4_to_half(cx_q4);
    let cy2 = q4_to_half(cy_q4);

    // Concentric machined radii in Q4 subpixels
    let r_ring_out = (s_q4 * 422) / 1000;
    let r_ring_in = (s_q4 * 400) / 1000;
    let r_tip = (s_q4 * 378) / 1000;
    let r_root = (s_q4 * 304) / 1000;
    let r_body = (s_q4 * 316) / 1000;
    let r_outer_in = (s_q4 * 246) / 1000;
    let r_wheel_out = (s_q4 * 240) / 1000;
    let r_wheel_in = (s_q4 * 190) / 1000;
    let r_hub_out = (s_q4 * 128) / 1000;
    let r_bore = (s_q4 * 58) / 1000;
    let w_root = (s_q4 * 43) / 1000;
    let w_tip = (s_q4 * 24) / 1000;
    let spoke_hw = (s_q4 * 23 / 1000).max(8);
    let tooth_span = (r_tip - r_root).max(1);
    let sh_dy = pm_len_q4(22, size).max(12);

    // Clean recessed inner slate well (`#6E7480 -> #8A919E`) strictly inside the gear core
    // so every outer tooth silhouettes cleanly against the brushed anodized silver tile
    let inner_well_r2 = q4_to_half(r_outer_in + 8).max(3);
    fb.draw_circle_shaded_aa(
        cx2,
        cy2,
        inner_well_r2,
        Color::rgb(102, 108, 120),
        Color::rgb(110, 116, 128),
        Color::rgb(138, 145, 158),
        255,
    );

    // Quadrant-I folded axes (0, 30, 60, 90 deg) span all 12 fine outer teeth symmetrically
    const TOOTH_AXES: [(i64, i64); 4] = [
        (16_384, 0),
        (14_189, 8_192),
        (8_192, 14_189),
        (0, 16_384),
    ];
    // 3 full diameter lines (0/180, 60/240, 120/300 deg) form 6 crisp symmetric inner spokes
    const SPOKE_LINES_6: [(i64, i64); 3] = [
        (16_384, 0),
        (8_192, 14_189),
        (-8_192, 14_189),
    ];

    let in_outer_gear = |dx: i64, dy: i64| -> bool {
        let rp = fb::isqrt_u64((dx * dx + dy * dy) as u64) as i64;
        if rp > r_tip || rp < r_outer_in {
            return false;
        }
        if rp <= r_body {
            return true;
        }
        let ax = dx.abs();
        let ay = dy.abs();
        let mut best_proj = -1i64;
        let mut best_u = TOOTH_AXES[0];
        for &axis in &TOOTH_AXES {
            let p = ax * axis.0 + ay * axis.1;
            if p > best_proj {
                best_proj = p;
                best_u = axis;
            }
        }
        let rx = best_proj >> 14;
        if rx < r_root || rx > r_tip {
            return false;
        }
        let ry = (ax * best_u.1 - ay * best_u.0).abs() >> 14;
        let t_tooth = rx - r_root;
        // Smooth involute-tapered tooth half-width with subtly rounded tip corners
        let hw = w_root - ((w_root - w_tip) * t_tooth) / tooth_span;
        let tip_chamfer = ((r_tip - rx) * 3) / 2;
        ry <= hw && ry <= (w_tip - (w_tip / 5) + tip_chamfer)
    };

    let in_inner_wheel = |dx: i64, dy: i64| -> bool {
        let rp = fb::isqrt_u64((dx * dx + dy * dy) as u64) as i64;
        if rp > r_wheel_out || rp < r_bore {
            return false;
        }
        if rp <= r_hub_out || rp >= r_wheel_in {
            return true;
        }
        for &(sx, sy) in &SPOKE_LINES_6 {
            let perp = (dx * sy - dy * sx).abs() >> 14;
            if perp <= spoke_hw {
                return true;
            }
        }
        false
    };

    let reach = r_ring_out + 24;
    let fb_w = fb.width();
    let fb_h = fb.height();
    let min_x = ((cx_q4 - reach).div_euclid(16)).max(0) as usize;
    let min_y = ((cy_q4 - reach).div_euclid(16)).max(0) as usize;
    let max_x = (((cx_q4 + reach).div_euclid(16) + 1).max(0) as usize).min(fb_w);
    let max_y = (((cy_q4 + reach + sh_dy).div_euclid(16) + 1).max(0) as usize).min(fb_h);
    let shade_den = (r_tip * 2).max(1);
    let ring_den = (r_ring_out * 2).max(1);

    for py in min_y..max_y {
        let py_q4 = (py as i64) * 16;
        let dy_c = py_q4 + 8 - cy_q4;
        let grad_t = (((dy_c + r_tip).clamp(0, shade_den) * 255) / shade_den) as u8;
        let ring_t = (((dy_c + r_ring_out).clamp(0, ring_den) * 255) / ring_den) as u8;

        // Clean subtle recessed slate ring (`#6E7480 -> #8A919E`) framing the silver tile
        let slate_ring_col = Color::rgb(110, 116, 128).lerp(Color::rgb(138, 145, 158), ring_t);

        // Layer 1 (Gunmetal outer 12-tooth precision gear): crisp dark anodized gunmetal
        let gunmetal_base = if grad_t <= 128 {
            Color::rgb(118, 126, 140).lerp(Color::rgb(80, 87, 100), grad_t.saturating_mul(2))
        } else {
            Color::rgb(80, 87, 100)
                .lerp(Color::rgb(52, 57, 68), (grad_t - 128).saturating_mul(2))
        };
        // Layer 2 (Counter-shaded inner 6-spoke machined wheel): bright brushed titanium-silver
        let wheel_base = if grad_t <= 128 {
            Color::rgb(248, 250, 255).lerp(Color::rgb(204, 212, 224), grad_t.saturating_mul(2))
        } else {
            Color::rgb(204, 212, 224)
                .lerp(Color::rgb(144, 154, 170), (grad_t - 128).saturating_mul(2))
        };

        for px in min_x..max_x {
            let px_q4 = (px as i64) * 16;
            let dx_c = px_q4 + 8 - cx_q4;
            let rp_c = fb::isqrt_u64((dx_c * dx_c + dy_c * dy_c) as u64) as i64;
            if rp_c > r_ring_out + 24 && (rp_c - sh_dy) > r_tip + 24 {
                continue;
            }

            // 4x4 supersampled AA (16 subpixel samples) for silky-smooth diagonal involute teeth,
            // tight downward gear shadow, subtle recessed slate outer ring, and inner 6-spoke wheel
            let mut hits_ring = 0u16;
            let mut hits_sh = 0u16;
            let mut hits_out = 0u16;
            let mut hits_in = 0u16;

            for sy in 0..4i64 {
                let dy = py_q4 + sy * 4 + 2 - cy_q4;
                let dy_s = dy - sh_dy;
                let dy2 = dy * dy;
                for sx in 0..4i64 {
                    let dx = px_q4 + sx * 4 + 2 - cx_q4;
                    let rp = fb::isqrt_u64((dx * dx + dy2) as u64) as i64;
                    if rp <= r_ring_out && rp >= r_ring_in {
                        hits_ring += 1;
                    }
                    if in_outer_gear(dx, dy_s) {
                        hits_sh += 1;
                    }
                    if in_outer_gear(dx, dy) {
                        hits_out += 1;
                    }
                    if in_inner_wheel(dx, dy) {
                        hits_in += 1;
                    }
                }
            }

            if hits_ring > 0 {
                let cov_r = ((hits_ring * 255 + 8) / 16) as u8;
                let r_col = if dy_c > 0 {
                    color::WHITE.blend(slate_ring_col, 42)
                } else {
                    slate_ring_col
                };
                fb.blend_pixel(px, py, r_col, mul_alpha(cov_r, 118));
            }

            if hits_sh > 0 && hits_out < 16 {
                let cov_s = ((hits_sh * 255 + 8) / 16) as u8;
                fb.blend_pixel(px, py, Color::rgb(34, 38, 48), mul_alpha(cov_s, 68));
            }

            if hits_out > 0 {
                let cov_out = ((hits_out * 255 + 8) / 16) as u8;
                let mut col = gunmetal_base;
                if rp_c > 8 {
                    let norm_r = ((rp_c * 142) / 100).max(1);
                    let d_main = ((dx_c + dy_c).abs() * 255) / norm_r;
                    let sheen = (255 - d_main.clamp(0, 255)) as u8;
                    col = color::WHITE.blend(col, (sheen as u16 * 54 / 255) as u8);
                }
                if (rp_c - r_root).abs() < 10 {
                    col = Color::rgb(36, 42, 52).blend(col, 56);
                }
                if hits_out < 16 && dy_c < 0 {
                    col = color::WHITE.blend(col, 68);
                }
                fb.blend_pixel(px, py, col, cov_out);
            }

            if hits_in > 0 {
                let cov_in = ((hits_in * 255 + 8) / 16) as u8;
                let mut col = wheel_base;
                if rp_c > 8 {
                    let norm_r = ((rp_c * 142) / 100).max(1);
                    let d_counter = ((dx_c - dy_c).abs() * 255) / norm_r;
                    let d_main = ((dx_c + dy_c).abs() * 255) / norm_r;
                    let sheen = (255 - d_counter.clamp(0, 255)) as u8;
                    let shade = (255 - d_main.clamp(0, 255)) as u8;
                    col = color::WHITE.blend(col, (sheen as u16 * 58 / 255) as u8);
                    col = Color::rgb(78, 88, 104).blend(col, (shade as u16 * 28 / 255) as u8);
                }
                if rp_c > r_wheel_out - 20 {
                    col = Color::rgb(42, 48, 60).blend(col, 58);
                }
                if rp_c <= r_hub_out && rp_c >= r_bore {
                    let hub_col = if dy_c < 0 {
                        Color::rgb(252, 254, 255)
                    } else {
                        Color::rgb(176, 186, 202)
                    };
                    col = hub_col.blend(col, 134);
                }
                if hits_in < 16 && dy_c < 0 {
                    col = color::WHITE.blend(col, 72);
                }
                fb.blend_pixel(px, py, col, cov_in);
            }
        }
    }

    // Chrome center hub ring specular highlight arc + crisp recessed inner axle bore
    let hub_mid_r = (r_hub_out + r_bore) / 2;
    fb.draw_arc_aa(
        cx_q4,
        cy_q4,
        hub_mid_r,
        pm_len_q4(12, size).max(4),
        (-220, -130),
        (130, -220),
        false,
        color::WHITE,
        214,
    );
    let bore_r2 = q4_to_half(r_bore).max(2);
    fb.draw_circle_shaded_aa(
        cx2,
        cy2,
        bore_r2,
        Color::rgb(42, 46, 56),
        Color::rgb(64, 70, 82),
        Color::rgb(96, 104, 118),
        255,
    );
    fb.draw_ring_aa(
        cx2,
        cy2,
        bore_r2 + 1,
        bore_r2.saturating_sub(1),
        Color::rgb(212, 220, 232),
        128,
    );

    draw_squircle_specular_overlay(fb, x, y, size, 60);
}

/// Renders a rounded gabled HomeKit house silhouette (wall box U gabled roof U optional right-slope
/// chimney) in a single pure-integer analytical SDF pass with vertical golden-coral shading.
#[allow(clippy::too_many_arguments)]
fn draw_homekit_house_sdf(
    fb: &mut Framebuffer,
    cx_q4: i64,
    base_y_q4: i64,
    half_w_q4: i64,
    wall_h_q4: i64,
    roof_h_q4: i64,
    corner_r_q4: i64,
    has_chimney: bool,
    top_col: Color,
    bot_col: Color,
    alpha: u8,
) {
    if half_w_q4 <= 0 || wall_h_q4 <= 0 || roof_h_q4 <= 0 || alpha == 0 {
        return;
    }
    let fb_w = fb.width();
    let fb_h = fb.height();
    if fb_w == 0 || fb_h == 0 {
        return;
    }

    let eave_y = base_y_q4 - wall_h_q4;
    let peak_y = eave_y - roof_h_q4;
    let eave_hw = (half_w_q4 * 110) / 100;
    let cr = corner_r_q4.max(8);

    let min_x = ((cx_q4 - eave_hw - cr - 24).div_euclid(16)).max(0) as usize;
    let max_x = (((cx_q4 + eave_hw + cr + 24).div_euclid(16) + 1).max(0) as usize).min(fb_w);
    let min_y = ((peak_y - cr - 24).div_euclid(16)).max(0) as usize;
    let max_y = (((base_y_q4 + 24).div_euclid(16) + 1).max(0) as usize).min(fb_h);

    let box_cy = (eave_y + base_y_q4) / 2;
    let box_hx = (half_w_q4 - cr).max(4);
    let box_hy = (wall_h_q4 / 2 - cr).max(4);

    let r_cr = (cr * 70) / 100;
    let t_top = (cx_q4, peak_y + r_cr);
    let t_left = (cx_q4 - eave_hw + r_cr, eave_y + r_cr / 2);
    let t_right = (cx_q4 + eave_hw - r_cr, eave_y + r_cr / 2);

    let slope_dx = t_right.0 - t_top.0;
    let slope_dy = t_right.1 - t_top.1;
    let slope_len = fb::isqrt_u64((slope_dx * slope_dx + slope_dy * slope_dy) as u64).max(1) as i64;

    let chim_cx = cx_q4 + (half_w_q4 * 52) / 100;
    let chim_cy = peak_y + (roof_h_q4 * 46) / 100;
    let chim_hx = (half_w_q4 * 14 / 100).max(8);
    let chim_hy = (roof_h_q4 * 30 / 100).max(10);
    let chim_r = (cr * 45) / 100;

    let y_span = (base_y_q4 - peak_y).max(1);

    for py in min_y..max_y {
        let qy = (py as i64) * 16 + 8;
        let t_v = (((qy - peak_y) * 255) / y_span).clamp(0, 255) as u8;
        let col = top_col.lerp(bot_col, t_v);
        for px in min_x..max_x {
            let qx = (px as i64) * 16 + 8;

            let bdx = (qx - cx_q4).abs() - box_hx;
            let bdy = (qy - box_cy).abs() - box_hy;
            let d_box = if bdx > 0 && bdy > 0 {
                fb::isqrt_u64((bdx * bdx + bdy * bdy) as u64) as i64 - cr
            } else {
                bdx.max(bdy) - cr
            };

            let fx = (qx - cx_q4).abs();
            let fy = qy - t_top.1;
            let d_slope_line = (fx * slope_dy - fy * slope_dx) / slope_len;
            let d_base_line = qy - t_right.1;
            let inside_roof = d_slope_line <= 0 && d_base_line <= 0 && qy >= t_top.1;
            let d_roof = if inside_roof {
                d_slope_line.max(d_base_line) - r_cr
            } else {
                let d2_s = point_seg_dist2_q4(
                    cx_q4 + fx,
                    qy,
                    t_top.0,
                    t_top.1,
                    t_right.0,
                    t_right.1,
                );
                let d2_b = point_seg_dist2_q4(
                    qx,
                    qy,
                    t_left.0,
                    t_left.1,
                    t_right.0,
                    t_right.1,
                );
                (fb::isqrt_u64(d2_s.min(d2_b)) as i64) - r_cr
            };

            let mut sd = d_box.min(d_roof);

            if has_chimney {
                let cdx = (qx - chim_cx).abs() - (chim_hx - chim_r).max(2);
                let cdy = (qy - chim_cy).abs() - (chim_hy - chim_r).max(2);
                let d_chim = if cdx > 0 && cdy > 0 {
                    fb::isqrt_u64((cdx * cdx + cdy * cdy) as u64) as i64 - chim_r
                } else {
                    cdx.max(cdy) - chim_r
                };
                sd = sd.min(d_chim);
            }

            let cov = sdf_cov_q4(sd);
            let eff = mul_alpha(cov, alpha);
            if eff > 0 {
                fb.blend_pixel(px, py, col, eff);
            }
        }
    }
}

/// App 8: Home / IoT — Authentic Apple HomeKit: soft pearlescent-warm G2 squircle
/// (`#FFFFFF -> #F2EFEA`) with 3 nested translucent layered warm-amber-to-coral house silhouettes
/// (smooth SDF rounded roofs + soft alpha-blended overlap depth, zero flat capsule door).
fn draw_icon_iot(fb: &mut Framebuffer, x: usize, y: usize, size: usize) {
    fill_squircle_g2_base(
        fb,
        x,
        y,
        size,
        Color::rgb(255, 255, 255),
        Color::rgb(242, 239, 234),
        true,
        Some(54),
        18,
    );
    if size < 14 {
        return;
    }

    let cx_q4 = pm_q4(x, 500, size);
    let base_y = pm_q4(y, 796, size);

    // Gentle warm ambient glow cast softly onto the pearlescent-warm tile
    fb.draw_circle_radial_aa(
        q4_to_half(cx_q4),
        q4_to_half(pm_q4(y, 560, size)),
        q4_to_half(pm_len_q4(370, size)).max(6),
        Color::rgb(255, 224, 146),
        Color::rgb(255, 196, 108),
        34,
    );

    // Soft grounded shadow beneath the outermost house silhouette
    draw_homekit_house_sdf(
        fb,
        cx_q4,
        base_y + pm_len_q4(26, size),
        pm_len_q4(338, size),
        pm_len_q4(316, size),
        pm_len_q4(250, size),
        pm_len_q4(48, size),
        true,
        Color::rgb(156, 72, 14),
        Color::rgb(122, 52, 10),
        48,
    );

    // Layer 1 (Outer rich warm golden-amber `#F59E0B -> #FB923C` house with right-slope chimney
    // — high contrast against the pearlescent tile)
    draw_homekit_house_sdf(
        fb,
        cx_q4,
        base_y,
        pm_len_q4(338, size),
        pm_len_q4(316, size),
        pm_len_q4(250, size),
        pm_len_q4(48, size),
        true,
        Color::rgb(245, 158, 11),
        Color::rgb(251, 146, 60),
        204,
    );

    // Soft inner shadow separating Layer 2 tangerine roof from Layer 1 amber house
    draw_homekit_house_sdf(
        fb,
        cx_q4,
        base_y + pm_len_q4(14, size),
        pm_len_q4(246, size),
        pm_len_q4(230, size),
        pm_len_q4(184, size),
        pm_len_q4(38, size),
        false,
        Color::rgb(154, 52, 12),
        Color::rgb(132, 42, 10),
        46,
    );

    // Layer 2 (Middle nested translucent vibrant tangerine `#F97316 -> #EA580C` roof house)
    draw_homekit_house_sdf(
        fb,
        cx_q4,
        base_y,
        pm_len_q4(246, size),
        pm_len_q4(230, size),
        pm_len_q4(184, size),
        pm_len_q4(38, size),
        false,
        Color::rgb(249, 115, 22),
        Color::rgb(234, 88, 12),
        202,
    );

    // Soft inner shadow separating Layer 3 deep vermilion hearth from Layer 2 tangerine roof
    draw_homekit_house_sdf(
        fb,
        cx_q4,
        base_y + pm_len_q4(12, size),
        pm_len_q4(156, size),
        pm_len_q4(144, size),
        pm_len_q4(116, size),
        pm_len_q4(28, size),
        false,
        Color::rgb(124, 34, 10),
        Color::rgb(104, 28, 8),
        48,
    );

    // Layer 3 (Innermost deep warm vermilion-orange `#EA580C -> #C2410C` hearth silhouette)
    draw_homekit_house_sdf(
        fb,
        cx_q4,
        base_y,
        pm_len_q4(156, size),
        pm_len_q4(144, size),
        pm_len_q4(116, size),
        pm_len_q4(28, size),
        false,
        Color::rgb(234, 88, 12),
        Color::rgb(194, 65, 12),
        228,
    );

    // Delicate warm-gold eaves specular glints defining the 3 translucent roof ridges cleanly
    let ridge_r = pm_len_q4(9, size).max(4);
    for &(hw_pm, wh_pm, rh_pm, a) in &[
        (322i64, 304i64, 238i64, 54u8),
        (232, 220, 174, 62),
        (144, 136, 108, 68),
    ] {
        let pk_y = base_y - pm_len_q4(wh_pm + rh_pm, size);
        let ev_y = base_y - pm_len_q4(wh_pm, size);
        let hw = pm_len_q4(hw_pm, size);
        fb.draw_capsule_seg_aa(cx_q4, pk_y, cx_q4 - hw, ev_y, ridge_r, Color::rgb(253, 230, 138), a);
        fb.draw_capsule_seg_aa(cx_q4, pk_y, cx_q4 + hw, ev_y, ridge_r, Color::rgb(253, 214, 122), (a * 3) / 4);
    }

    draw_squircle_specular_overlay_light(fb, x, y, size, 52);
}

/// App 9: Browser / Chrome — soft cool-pearl G2 gradient tile (`#F7F9FC -> #E3E8F0`) with subtle
/// 1px inner rim (NOT stark harsh `#FFFFFF`), crisp 4x4 supersampled 3-color outer ring
/// (`#EA4335`/`#FBBC04`/`#34A853`) with smooth radial AA and crisp white-ringed blue center orb
/// (`#4285F4 -> #1A73E8`).
pub fn draw_icon_chrome(fb: &mut Framebuffer, x: usize, y: usize, size: usize) {
    fill_squircle_g2_base(
        fb,
        x,
        y,
        size,
        Color::rgb(247, 249, 252),
        Color::rgb(227, 232, 240),
        true,
        Some(52),
        20,
    );
    if size < 10 {
        return;
    }

    let cx8 = ((x * 2 + size) as i64) * 4;
    let cy8 = ((y * 2 + size) as i64) * 4;
    let r_out8 = (((size as i64) * 386 * 8) / 1000).max(24);
    let r_white8 = (r_out8 * 47) / 100;
    let r_blue8 = (r_out8 * 37) / 100;

    // Subtle grounded soft shadow under the Chrome wheel
    let cx2 = (x * 2 + size) as isize;
    let cy2 = (y * 2 + size) as isize;
    let r_out2 = ((size as isize) * 77 + 50) / 100;
    fb.draw_circle_aa_alpha(cx2, cy2 + 2, r_out2, Color::rgb(24, 38, 66), 44);

    let r_out_sq = r_out8 * r_out8;
    let r_white_sq = r_white8 * r_white8;
    let r_w_1000 = 1000 * r_white8;
    let seam_w = (r_out8 * 76).max(6400);

    // Authentic Chrome palette (`#EA4335`, `#FBBC04`, `#34A853`) with subtle vertical tonal richness
    let red_top = Color::rgb(238, 72, 58);
    let red_bot = Color::rgb(224, 56, 44);
    let yel_top = Color::rgb(252, 194, 16);
    let yel_bot = Color::rgb(244, 174, 0);
    let grn_top = Color::rgb(58, 176, 90);
    let grn_bot = Color::rgb(42, 154, 72);
    let col_white = Color::rgb(255, 255, 255);

    let fb_w = fb.width();
    let fb_h = fb.height();
    let pad = (size / 14).max(1);
    let min_x = x.saturating_add(pad).min(fb_w);
    let max_x = x.saturating_add(size.saturating_sub(pad)).min(fb_w);
    let min_y = y.saturating_add(pad).min(fb_h);
    let max_y = y.saturating_add(size.saturating_sub(pad)).min(fb_h);
    let span_y = (r_out8 * 2).max(1);

    for py in min_y..max_y {
        let py8 = (py as i64) * 8;
        let t_v = (((py8 + 4 - cy8 + r_out8) * 255) / span_y).clamp(0, 255) as u8;
        let col_red = red_top.lerp(red_bot, t_v);
        let col_yel = yel_top.lerp(yel_bot, t_v);
        let col_grn = grn_top.lerp(grn_bot, t_v);

        for px in min_x..max_x {
            let px8 = (px as i64) * 8;
            let mut sum_r = 0u32;
            let mut sum_g = 0u32;
            let mut sum_b = 0u32;
            let mut hits = 0u32;

            for sy in 0..4i64 {
                let dy = py8 + sy * 2 + 1 - cy8;
                let dy2 = dy * dy;
                for sx in 0..4i64 {
                    let dx = px8 + sx * 2 + 1 - cx8;
                    let d2 = dx * dx + dy2;
                    if d2 > r_out_sq {
                        continue;
                    }
                    hits += 1;
                    let c = if d2 <= r_white_sq {
                        col_white
                    } else {
                        let c1 = dx;
                        let c2 = -500 * dx + 866 * dy;
                        let c3 = -500 * dx - 866 * dy;
                        if c1 >= 0 && c2 < 0 {
                            let s1 = -1000 * dy - r_w_1000;
                            if s1 > 0 {
                                col_red
                            } else if -s1 < seam_w {
                                let sh = (((seam_w + s1) * 34) / seam_w) as u8;
                                Color::rgb(142, 88, 0).blend(col_yel, sh)
                            } else {
                                col_yel
                            }
                        } else if c2 >= 0 && c3 < 0 {
                            let s2 = 866 * dx + 500 * dy - r_w_1000;
                            if s2 > 0 {
                                col_yel
                            } else if -s2 < seam_w {
                                let sh = (((seam_w + s2) * 34) / seam_w) as u8;
                                Color::rgb(18, 92, 42).blend(col_grn, sh)
                            } else {
                                col_grn
                            }
                        } else {
                            let s3 = -866 * dx + 500 * dy - r_w_1000;
                            if s3 > 0 {
                                col_grn
                            } else if -s3 < seam_w {
                                let sh = (((seam_w + s3) * 34) / seam_w) as u8;
                                Color::rgb(144, 24, 20).blend(col_red, sh)
                            } else {
                                col_red
                            }
                        }
                    };
                    sum_r += c.r as u32;
                    sum_g += c.g as u32;
                    sum_b += c.b as u32;
                }
            }

            if hits > 0 {
                let avg = Color::rgb(
                    ((sum_r + hits / 2) / hits) as u8,
                    ((sum_g + hits / 2) / hits) as u8,
                    ((sum_b + hits / 2) / hits) as u8,
                );
                if hits == 16 {
                    fb.put_pixel(px, py, avg);
                } else {
                    let alpha = ((hits * 255 + 8) / 16) as u8;
                    fb.blend_pixel(px, py, avg, alpha);
                }
            }
        }
    }

    // Crisp white-ringed blue center orb (`#4285F4 -> #1A73E8`)
    let r_blue2 = ((r_blue8 + 2) / 4).max(3) as isize;
    fb.draw_circle_shaded_aa(
        cx2,
        cy2,
        r_blue2,
        Color::rgb(106, 168, 255),
        Color::rgb(66, 133, 244),
        Color::rgb(26, 115, 232),
        255,
    );
    draw_squircle_specular_overlay_light(fb, x, y, size, 52);
}

/// Computes exact horizontal pixel width of `draw_vector_digits_aa(text, digit_h)`.
fn vector_digits_width(text: &str, digit_h: usize) -> usize {
    if text.is_empty() {
        return 0;
    }
    let h = digit_h.max(7);
    let w = (h * 64 / 100).max(5);
    let gap = (h * 18 / 100).max(2);
    let mut total = 0usize;
    let mut first = true;
    for ch in text.chars() {
        if !first {
            total += gap;
        }
        first = false;
        if ch == ':' {
            total += (h / 4).max(3);
        } else if ch.is_ascii_digit() {
            total += w;
        } else {
            total += w / 2;
        }
    }
    total
}

/// Draws crisp bold SF Pro Display-weight analytical SDF rounded-stroke vector digits
/// (`'0'..='9'` and `':'`) using pure integer Q4 capsule segments (`draw_capsule_seg_aa`).
/// Scales cleanly from `7px` to `48px+`.
pub fn draw_vector_digits_aa(
    fb: &mut Framebuffer,
    x: usize,
    y: usize,
    text: &str,
    digit_h: usize,
    color: Color,
) {
    let h = digit_h.max(7) as i64;
    let w = ((h * 64) / 100).max(5);
    let gap = ((h * 18) / 100).max(2);
    let r_q4 = ((h * 16) * 125 / 1000).clamp(12, 42);
    let h_q4 = h * 16;
    let w_q4 = w * 16;
    let inset_q4 = r_q4.min(w_q4 / 4).max(8);

    let mut cx_q4 = (x as i64) * 16 + 8;
    let cy0 = (y as i64) * 16 + inset_q4;
    let cy2 = (y as i64) * 16 + h_q4 - inset_q4;
    let cy1 = (cy0 + cy2) / 2;

    for ch in text.chars() {
        if ch == ':' {
            let col_w = (h / 4).max(3);
            let dx = cx_q4 + (col_w * 16) / 2;
            let dr = (r_q4 * 116) / 100;
            fb.fill_ellipse_aa(dx, (cy0 + cy1) / 2, dr, dr, color, 255);
            fb.fill_ellipse_aa(dx, (cy1 + cy2) / 2, dr, dr, color, 255);
            cx_q4 += (col_w + gap) * 16;
            continue;
        }
        let lx = cx_q4 + inset_q4;
        let rx = cx_q4 + w_q4 - inset_q4;

        // Custom bold SF Pro Display glyphs for `'1'` (centered stem + crisp top serif flag)
        // and `'3'` (indented mid-bar so `31` reads bold and unmistakably Apple Calendar)
        if ch == '1' {
            let mx = cx_q4 + (w_q4 * 56) / 100;
            let flag_x = (mx - (w_q4 * 26) / 100).max(lx);
            let flag_y = cy0 + ((cy1 - cy0) * 34) / 100;
            fb.draw_capsule_seg_aa(mx, cy0, mx, cy2, r_q4, color, 255);
            fb.draw_capsule_seg_aa(flag_x, flag_y, mx, cy0, (r_q4 * 92) / 100, color, 255);
            cx_q4 += (w + gap) * 16;
            continue;
        }
        if ch == '3' {
            let mid_lx = lx + (rx - lx) / 5;
            fb.draw_capsule_seg_aa(lx, cy0, rx, cy0, r_q4, color, 255);
            fb.draw_capsule_seg_aa(rx, cy0, rx, cy1, r_q4, color, 255);
            fb.draw_capsule_seg_aa(mid_lx, cy1, rx, cy1, r_q4, color, 255);
            fb.draw_capsule_seg_aa(rx, cy1, rx, cy2, r_q4, color, 255);
            fb.draw_capsule_seg_aa(lx, cy2, rx, cy2, r_q4, color, 255);
            cx_q4 += (w + gap) * 16;
            continue;
        }

        let segs: u8 = match ch {
            '0' => 0b0111_111,
            '2' => 0b1011_011,
            '4' => 0b1100_110,
            '5' => 0b1101_101,
            '6' => 0b1111_101,
            '7' => 0b0000_111,
            '8' => 0b1111_111,
            '9' => 0b1101_111,
            _ => {
                cx_q4 += (w / 2 + gap) * 16;
                continue;
            }
        };
        if (segs & 0b0000_001) != 0 {
            fb.draw_capsule_seg_aa(lx, cy0, rx, cy0, r_q4, color, 255);
        }
        if (segs & 0b0000_010) != 0 {
            fb.draw_capsule_seg_aa(rx, cy0, rx, cy1, r_q4, color, 255);
        }
        if (segs & 0b0000_100) != 0 {
            fb.draw_capsule_seg_aa(rx, cy1, rx, cy2, r_q4, color, 255);
        }
        if (segs & 0b0001_000) != 0 {
            fb.draw_capsule_seg_aa(lx, cy2, rx, cy2, r_q4, color, 255);
        }
        if (segs & 0b0010_000) != 0 {
            fb.draw_capsule_seg_aa(lx, cy1, lx, cy2, r_q4, color, 255);
        }
        if (segs & 0b0100_000) != 0 {
            fb.draw_capsule_seg_aa(lx, cy0, lx, cy1, r_q4, color, 255);
        }
        if (segs & 0b1000_000) != 0 {
            fb.draw_capsule_seg_aa(lx, cy1, rx, cy1, r_q4, color, 255);
        }
        cx_q4 += (w + gap) * 16;
    }
}

/// App 10: Messages (export kept as `draw_icon_qq` for caller compatibility) — Refined Apple
/// green G2 gradient (`#5BF675 -> #18C938`), plump organic smooth-oval white speech bubble with
/// elongated gracefully curving pointed bottom-left crescent tail and subtle soft shadow.
pub fn draw_icon_qq(fb: &mut Framebuffer, x: usize, y: usize, size: usize) {
    fill_squircle_g2_base(
        fb,
        x,
        y,
        size,
        Color::rgb(91, 246, 117),
        Color::rgb(24, 201, 56),
        true,
        Some(54),
        28,
    );
    if size < 14 {
        return;
    }

    let cx_q4 = pm_q4(x, 500, size);
    let cy_q4 = pm_q4(y, 456, size);
    let rx_q4 = pm_len_q4(344, size).max(32);
    let ry_q4 = pm_len_q4(264, size).max(26);

    // Elongated graceful curved bottom-left crescent tail (`C1 \ Scoop`, clipped strictly below
    // `tail_cut_y` inside the main oval; Scoop fully covers left side of C1 so zero stray edge)
    let tail_c1x = pm_q4(x, 232, size);
    let tail_c1y = pm_q4(y, 514, size);
    let tail_r1 = pm_len_q4(292, size).max(24);
    let scoop_x = pm_q4(x, 68, size);
    let scoop_y = pm_q4(y, 654, size);
    let scoop_r = pm_len_q4(204, size).max(16);
    let tail_cut_y = pm_q4(y, 560, size);
    let smin_k = pm_len_q4(36, size).max(12);
    let sh_dy = pm_len_q4(32, size).max(9);

    let fb_w = fb.width();
    let fb_h = fb.height();
    let min_x = x.saturating_add(1).min(fb_w);
    let max_x = x.saturating_add(size.saturating_sub(1)).min(fb_w);
    let min_y = y.saturating_add(1).min(fb_h);
    let max_y = y.saturating_add(size.saturating_sub(1)).min(fb_h);
    let y_top = cy_q4 - ry_q4;
    let y_span = (pm_q4(y, 825, size) - y_top).max(1);
    let top_col = Color::rgb(255, 255, 255);
    let bot_col = Color::rgb(236, 246, 239);
    let sh_col = Color::rgb(6, 94, 28);

    // Single-pass analytical SDF: soft downward shadow + plump speech bubble & elongated curved tail
    for py in min_y..max_y {
        let qy = (py as i64) * 16 + 8;
        let dy = qy - cy_q4;
        let t_v = (((qy - y_top) * 255) / y_span).clamp(0, 255) as u8;
        let row_col = top_col.lerp(bot_col, t_v);
        let c1dy = qy - tail_c1y;
        let sdy = qy - scoop_y;
        let d_upper = tail_cut_y - qy;

        // Shadow-shifted y offsets
        let s_qy = qy - sh_dy;
        let s_dy = s_qy - cy_q4;
        let s_c1dy = s_qy - tail_c1y;
        let s_sdy = s_qy - scoop_y;
        let s_upper = tail_cut_y - s_qy;

        for px in min_x..max_x {
            let qx = (px as i64) * 16 + 8;
            let dx = qx - cx_q4;

            // Main plump oval SDF
            let nx = (dx * 256) / rx_q4;
            let ny = (dy * 256) / ry_q4;
            let nr = fb::isqrt_u64((nx * nx + ny * ny) as u64) as i64;
            let d_oval = ((nr - 256) * ry_q4) / 256;

            // Elongated silky curved crescent tail SDF (`(C1 \ Scoop) cap {y >= tail_cut_y}`)
            let c1dx = qx - tail_c1x;
            let d_c1 = fb::isqrt_u64((c1dx * c1dx + c1dy * c1dy) as u64) as i64 - tail_r1;
            let sdx = qx - scoop_x;
            let d_scoop = fb::isqrt_u64((sdx * sdx + sdy * sdy) as u64) as i64 - scoop_r;
            let d_tail = d_c1.max(-d_scoop).max(d_upper);
            let sd = sdf_smin_q4(d_oval, d_tail, smin_k);

            // Subtle soft shadow behind bubble & curved tail
            let snx = (dx * 256) / rx_q4;
            let sny = (s_dy * 256) / ry_q4;
            let snr = fb::isqrt_u64((snx * snx + sny * sny) as u64) as i64;
            let s_oval = ((snr - 256) * ry_q4) / 256;
            let s_c1 = fb::isqrt_u64((c1dx * c1dx + s_c1dy * s_c1dy) as u64) as i64 - tail_r1;
            let s_sc = fb::isqrt_u64((sdx * sdx + s_sdy * s_sdy) as u64) as i64 - scoop_r;
            let s_sd = sdf_smin_q4(s_oval, s_c1.max(-s_sc).max(s_upper), smin_k);
            if s_sd < 28 && sd > -8 {
                let sh_a = if s_sd <= 0 {
                    52u8
                } else {
                    (((28 - s_sd) * 52) / 28) as u8
                };
                if sh_a > 0 {
                    fb.blend_pixel(px, py, sh_col, sh_a);
                }
            }

            let cov = squircle_cov_q4(sd);
            if cov > 0 {
                let mut col = row_col;
                if sd > -26 && dy > (ry_q4 / 5) {
                    let lip_w = ((26 + sd).clamp(0, 26) * 64) / 26;
                    col = Color::rgb(174, 214, 188).blend(col, lip_w as u8);
                } else if sd > -18 && dy < -(ry_q4 / 5) {
                    col = color::WHITE.blend(col, 82);
                }
                fb.blend_pixel(px, py, col, cov);
            }
        }
    }

    draw_squircle_specular_overlay(fb, x, y, size, 56);
}

/// App 11: Media / Music — Authentic Apple Music: 3-stop coral-crimson G2 gradient
/// (`#FF5D7D -> #FA233B -> #D1123B`), optically balanced crisp white beamed double eighth-note
/// (`♫`) with smooth elliptical note heads and subtle drop shadow.
pub fn draw_icon_media(fb: &mut Framebuffer, x: usize, y: usize, size: usize) {
    if size < 14 {
        draw_squircle_base(
            fb,
            x,
            y,
            size,
            Color::rgb(255, 93, 125),
            Color::rgb(209, 18, 59),
            true,
        );
        return;
    }

    // 3-stop Apple Music coral-crimson G2 squircle (`#FF5D7D -> #FA233B -> #D1123B`)
    draw_squircle_shadow_g2(fb, x, y, size);
    let half_q4 = (size as i64) * 8;
    let den = size.saturating_sub(1).max(1);
    let mid_row = (size * 46 / 100).max(1);
    let c_top = Color::rgb(255, 93, 125);
    let c_mid = Color::rgb(250, 35, 59);
    let c_bot = Color::rgb(209, 18, 59);
    let gloss_h = (size * 42 / 100).max(1);
    let fb_w = fb.width();
    let fb_h = fb.height();

    for ry in 0..size {
        let py = y + ry;
        if py >= fb_h {
            break;
        }
        let dy_q4 = (ry as i64) * 16 + 8 - half_q4;
        let mut row_col = if ry <= mid_row {
            c_top.lerp(c_mid, ((ry * 255) / mid_row) as u8)
        } else {
            let rem = den.saturating_sub(mid_row).max(1);
            c_mid.lerp(c_bot, (((ry - mid_row) * 255) / rem) as u8)
        };
        if ry < gloss_h {
            let sheen = (((gloss_h - ry) * 20) / gloss_h) as u8;
            row_col = color::WHITE.blend(row_col, sheen);
        }
        for rx in 0..size {
            let px = x + rx;
            if px >= fb_w {
                break;
            }
            let dx_q4 = (rx as i64) * 16 + 8 - half_q4;
            let cov = squircle_cov_q4(squircle_g2_sdf_q4(dx_q4, dy_q4, half_q4));
            if cov == 255 {
                fb.put_pixel(px, py, row_col);
            } else if cov > 0 {
                fb.blend_pixel(px, py, row_col, cov);
            }
        }
    }

    // Optically balanced white beamed double eighth-note (`♫`)
    let ln_cx = pm_q4(x, 306, size);
    let ln_cy = pm_q4(y, 720, size);
    let rn_cx = pm_q4(x, 636, size);
    let rn_cy = pm_q4(y, 650, size);
    let head_rx = pm_len_q4(104, size).max(16);
    let head_ry = pm_len_q4(76, size).max(12);

    let stem_r = pm_len_q4(27, size).max(8);
    let ls_x = pm_q4(x, 384, size);
    let ls_bot = pm_q4(y, 706, size);
    let ls_top = pm_q4(y, 294, size);
    let rs_x = pm_q4(x, 714, size);
    let rs_bot = pm_q4(y, 636, size);
    let rs_top = pm_q4(y, 224, size);

    let beam_tl = (ls_x - stem_r, pm_q4(y, 272, size));
    let beam_tr = (rs_x + stem_r, pm_q4(y, 200, size));
    let beam_br = (rs_x + stem_r, pm_q4(y, 298, size));
    let beam_bl = (ls_x - stem_r, pm_q4(y, 370, size));

    // Subtle soft crimson drop shadow beneath beamed eighth-note
    let sh_dx = pm_len_q4(14, size).max(4);
    let sh_dy = pm_len_q4(30, size).max(8);
    let sh_col = Color::rgb(112, 8, 36);
    fill_tilted_ellipse_grad_aa(fb, ln_cx + sh_dx, ln_cy + sh_dy, head_rx, head_ry, -16, sh_col, sh_col, 64);
    fill_tilted_ellipse_grad_aa(fb, rn_cx + sh_dx, rn_cy + sh_dy, head_rx, head_ry, -16, sh_col, sh_col, 64);
    fb.draw_capsule_seg_aa(ls_x + sh_dx, ls_top + sh_dy, ls_x + sh_dx, ls_bot + sh_dy, stem_r, sh_col, 54);
    fb.draw_capsule_seg_aa(rs_x + sh_dx, rs_top + sh_dy, rs_x + sh_dx, rs_bot + sh_dy, stem_r, sh_col, 54);
    fb.fill_quad_aa(
        [
            (beam_tl.0 + sh_dx, beam_tl.1 + sh_dy),
            (beam_tr.0 + sh_dx, beam_tr.1 + sh_dy),
            (beam_br.0 + sh_dx, beam_br.1 + sh_dy),
            (beam_bl.0 + sh_dx, beam_bl.1 + sh_dy),
        ],
        sh_col,
        sh_col,
        58,
    );

    // Crisp pure-white beamed double eighth-note
    let note_top = Color::rgb(255, 255, 255);
    let note_bot = Color::rgb(252, 236, 240);
    fb.draw_capsule_seg_grad_aa(ls_x, ls_top, ls_x, ls_bot, stem_r, note_top, note_bot, 255);
    fb.draw_capsule_seg_grad_aa(rs_x, rs_top, rs_x, rs_bot, stem_r, note_top, note_bot, 255);

    fb.fill_quad_aa([beam_tl, beam_tr, beam_br, beam_bl], note_top, note_bot, 255);
    let cap_r = pm_len_q4(17, size).max(6);
    fb.draw_capsule_seg_aa(
        beam_tl.0 + cap_r,
        beam_tl.1 + cap_r / 2,
        beam_tr.0 - cap_r,
        beam_tr.1 + cap_r / 2,
        cap_r,
        note_top,
        255,
    );
    fb.draw_capsule_seg_aa(
        beam_bl.0 + cap_r,
        beam_bl.1 - cap_r / 2,
        beam_br.0 - cap_r,
        beam_br.1 - cap_r / 2,
        cap_r,
        note_bot,
        255,
    );

    fill_tilted_ellipse_grad_aa(fb, ln_cx, ln_cy, head_rx, head_ry, -16, note_top, note_bot, 255);
    fill_tilted_ellipse_grad_aa(fb, rn_cx, rn_cy, head_rx, head_ry, -16, note_top, note_bot, 255);

    draw_squircle_specular_overlay(fb, x, y, size, 58);
}

/// App 12: Calendar — continuous G2 superellipse squircle rendered in a single fringe-free pass
/// (rich crimson header `#FF453A -> #D9261C`, tightened `DEC` tracking, subtle 1px warm shadow
/// crease beneath header, warm pearlescent white card, and optically centered crisp date).
pub fn draw_icon_calendar(fb: &mut Framebuffer, x: usize, y: usize, size: usize) {
    if size < 14 {
        draw_squircle_base(
            fb,
            x,
            y,
            size,
            Color::rgb(255, 69, 58),
            Color::rgb(242, 244, 248),
            true,
        );
        return;
    }

    draw_squircle_shadow_g2(fb, x, y, size);

    let half_q4 = (size as i64) * 8;
    let hdr_h = ((size * 32) / 100).max(6);
    let hdr_den = hdr_h.saturating_sub(1).max(1);
    let card_h = size.saturating_sub(hdr_h).max(1);
    let card_den = card_h.saturating_sub(1).max(1);
    let hdr_top = Color::rgb(255, 69, 58);
    let hdr_bot = Color::rgb(217, 38, 28);
    let card_top = Color::rgb(255, 254, 252);
    let card_bot = Color::rgb(240, 242, 247);
    let gloss_h = (size * 38 / 100).max(1);
    let fb_w = fb.width();
    let fb_h = fb.height();

    for ry in 0..size {
        let py = y + ry;
        if py >= fb_h {
            break;
        }
        let dy_q4 = (ry as i64) * 16 + 8 - half_q4;
        let mut row_col = if ry < hdr_h {
            hdr_top.lerp(hdr_bot, ((ry * 255) / hdr_den) as u8)
        } else {
            card_top.lerp(card_bot, (((ry - hdr_h) * 255) / card_den) as u8)
        };
        // Subtle 1px warm shadow crease directly beneath the crimson header
        if ry == hdr_h {
            row_col = Color::rgb(154, 34, 26).blend(row_col, 118);
        } else if ry == hdr_h + 1 {
            row_col = Color::rgb(112, 68, 56).blend(row_col, 38);
        }
        if ry < gloss_h {
            let sheen = (((gloss_h - ry) * 18) / gloss_h) as u8;
            row_col = color::WHITE.blend(row_col, sheen);
        }

        for rx in 0..size {
            let px = x + rx;
            if px >= fb_w {
                break;
            }
            let dx_q4 = (rx as i64) * 16 + 8 - half_q4;
            let cov = squircle_cov_q4(squircle_g2_sdf_q4(dx_q4, dy_q4, half_q4));
            if cov == 255 {
                fb.put_pixel(px, py, row_col);
            } else if cov > 0 {
                fb.blend_pixel(px, py, row_col, cov);
            }
        }
    }

    // Live CMOS RTC month & day
    let dt = crate::arch::rtc::read();
    let d = dt.day.clamp(1, 31);
    let mut buf = [0u8; 2];
    let day_str = if d >= 10 {
        buf[0] = b'0' + (d / 10);
        buf[1] = b'0' + (d % 10);
        core::str::from_utf8(&buf).unwrap_or("31")
    } else {
        buf[0] = b'0' + d;
        core::str::from_utf8(&buf[..1]).unwrap_or("1")
    };

    let has_ttf = crate::gfx::ttf::info().is_some() || crate::gfx::ttf::has_cjk_ttf();
    if size >= 28 && has_ttf {
        const MONTHS: [&str; 12] = [
            "JAN", "FEB", "MAR", "APR", "MAY", "JUN", "JUL", "AUG", "SEP", "OCT", "NOV", "DEC",
        ];
        let mon = MONTHS[(dt.month.clamp(1, 12) - 1) as usize];
        let mon_px = ((hdr_h * 64) / 100).clamp(8, 12) as u16;
        // Tightened character tracking (`-1px` between adjacent uppercase letters) for crisp `DEC`
        let mb = mon.as_bytes();
        let mut ch_w = [0usize; 3];
        let mut tight_w = 0usize;
        for (i, &b) in mb.iter().take(3).enumerate() {
            let s_arr = [b];
            let s = core::str::from_utf8(&s_arr).unwrap_or("A");
            let cw = crate::gfx::ttf::text_width_px(s, mon_px).max(3);
            ch_w[i] = cw;
            tight_w += cw;
        }
        let tighten = if size >= 34 { 1usize } else { 0usize };
        let total_w = tight_w.saturating_sub(tighten * 2);
        if total_w + 4 < size {
            let mut cx_t = x + size.saturating_sub(total_w) / 2;
            // Optical downward shift (+1..2px) so uppercase `DEC` sits vertically centered
            // inside the crimson header band rather than hugging the top edge
            let opt_down = if hdr_h >= 12 { 2usize } else { 1usize };
            let my = (y + hdr_h.saturating_sub(mon_px as usize) / 2 + opt_down)
                .min(y + hdr_h.saturating_sub((mon_px as usize).saturating_sub(1)));
            for (i, &b) in mb.iter().take(3).enumerate() {
                let s_arr = [b];
                let s = core::str::from_utf8(&s_arr).unwrap_or("A");
                crate::gfx::ttf::draw_str(fb, cx_t, my + 1, s, mon_px, Color::rgb(136, 18, 18), size);
                crate::gfx::ttf::draw_str(fb, cx_t, my, s, mon_px, color::WHITE, size);
                cx_t = cx_t.saturating_add(ch_w[i].saturating_sub(tighten));
            }
        }
    }

    let body_y = y + hdr_h + 2;
    let body_h = size.saturating_sub(hdr_h + 4);
    let fg = Color::rgb(26, 28, 34);

    if size >= 30 && has_ttf {
        let max_fit_h = ((body_h * 90) / 100).max(14);
        let px_s = ((size * 52) / 100).clamp(16, 36).min(max_fit_h) as u16;
        let tw = crate::gfx::ttf::text_width_px(day_str, px_s);
        let tx = x + size.saturating_sub(tw + 1) / 2;
        let ty = body_y + body_h.saturating_sub(px_s as usize) / 2;
        // Bold SF Pro Display numeral weight (2x horizontal + subtle vertical pass on large icons)
        crate::gfx::ttf::draw_str(fb, tx, ty, day_str, px_s, fg, size);
        crate::gfx::ttf::draw_str(fb, tx.saturating_add(1), ty, day_str, px_s, fg, size);
        if px_s >= 20 {
            crate::gfx::ttf::draw_str(fb, tx, ty.saturating_add(1), day_str, px_s, fg, size);
        }
    } else {
        let dh = ((body_h * 76) / 100).clamp(7, 26);
        let tw = vector_digits_width(day_str, dh);
        let tx = x + size.saturating_sub(tw) / 2;
        let ty = body_y + body_h.saturating_sub(dh) / 2;
        draw_vector_digits_aa(fb, tx, ty, day_str, dh, fg);
    }

    draw_squircle_specular_overlay_light(fb, x, y, size, 52);
}

// ============================================================================
// Desktop, Finder & Storage Icons
// ============================================================================

/// Desktop `Macintosh HD` — sleek isometric / 3D perspective brushed-aluminum Apple SSD chassis
/// spanning ~44px inside a 48px tile (matching neighboring squircle visual weight), with angled
/// brushed-metal sheen, bright chamfered front bevel, softened bottom-front corner transition
/// into the grounded shadow, and tiny delicate status indicator glow.
fn draw_icon_disk(fb: &mut Framebuffer, x: usize, y: usize, size: usize) {
    if size < 12 {
        return;
    }

    // Multi-layer soft grounded ambient contact shadow smoothly feathering under full ~44px width
    let cx_q4 = pm_q4(x, 500, size);
    fb.fill_ellipse_aa(
        cx_q4,
        pm_q4(y, 826, size),
        pm_len_q4(472, size),
        pm_len_q4(114, size),
        Color::rgb(0, 0, 0),
        34,
    );
    fb.fill_ellipse_aa(
        cx_q4,
        pm_q4(y, 808, size),
        pm_len_q4(440, size),
        pm_len_q4(80, size),
        Color::rgb(0, 0, 0),
        56,
    );
    fb.fill_ellipse_aa(
        cx_q4,
        pm_q4(y, 796, size),
        pm_len_q4(408, size),
        pm_len_q4(54, size),
        Color::rgb(0, 0, 0),
        74,
    );

    // Full-weight lower aluminum chassis (`~44px` inside `48px` tile) with softly rounded
    // bottom-front corners melting cleanly into the ground contact shadow
    let fx = x + (size * 4) / 100;
    let fw = size.saturating_sub((size * 8) / 100).max(10);
    let fy = y + (size * 59) / 100;
    let fh = ((size * 22) / 100).max(5);
    let fr = ((fh * 55) / 100).clamp(3, 6);
    fb.fill_rounded_gradient_v(
        fx,
        fy,
        fw,
        fh,
        fr,
        Color::rgb(184, 192, 204),
        Color::rgb(112, 122, 138),
    );
    // Soft bottom-edge ambient occlusion feathering the lower front corners into shadow
    if fh >= 5 && fw > fr * 2 {
        fb.fill_rounded_rect_alpha(
            fx + 1,
            fy + fh.saturating_sub(3),
            fw.saturating_sub(2),
            3,
            fr.min(3),
            Color::rgb(26, 32, 44),
            54,
        );
    }
    // Subtle deeper silver-gray right-side perspective depth shading
    let side_w = (fw * 26 / 100).max(3);
    fb.fill_rounded_rect_alpha(
        fx + fw.saturating_sub(side_w),
        fy,
        side_w,
        fh,
        fr,
        Color::rgb(68, 76, 90),
        44,
    );
    fb.draw_rounded_rect_outline_alpha(fx, fy, fw, fh, fr, Color::rgb(92, 102, 118), 46);

    // Sleek angled isometric brushed-aluminum top deck (`#F3F6FA -> #CCD5E2`, ~44px front width)
    let tl = (pm_q4(x, 134, size), pm_q4(y, 178, size));
    let tr = (pm_q4(x, 866, size), pm_q4(y, 178, size));
    let br = (pm_q4(x, 956, size), pm_q4(y, 610, size));
    let bl = (pm_q4(x, 44, size), pm_q4(y, 610, size));
    fb.fill_quad_aa(
        [tl, tr, br, bl],
        Color::rgb(245, 248, 252),
        Color::rgb(202, 211, 224),
        255,
    );

    // Angled diagonal brushed-aluminum anisotropic specular sheen across top deck
    fb.fill_quad_aa(
        [
            (pm_q4(x, 200, size), pm_q4(y, 186, size)),
            (pm_q4(x, 514, size), pm_q4(y, 186, size)),
            (pm_q4(x, 336, size), pm_q4(y, 604, size)),
            (pm_q4(x, 102, size), pm_q4(y, 604, size)),
        ],
        color::WHITE,
        Color::rgb(244, 248, 255),
        66,
    );
    // Subtle dark brushed shading toward right angled shoulder for isometric depth
    fb.fill_quad_aa(
        [
            (pm_q4(x, 734, size), pm_q4(y, 186, size)),
            (pm_q4(x, 860, size), pm_q4(y, 186, size)),
            (pm_q4(x, 946, size), pm_q4(y, 604, size)),
            (pm_q4(x, 796, size), pm_q4(y, 604, size)),
        ],
        Color::rgb(138, 148, 164),
        Color::rgb(104, 114, 130),
        44,
    );
    // Delicate machined platter ring deboss hint on the brushed-aluminum top deck
    fb.draw_arc_aa(
        cx_q4,
        pm_q4(y, 392, size),
        pm_len_q4(134, size),
        pm_len_q4(10, size).max(4),
        (256, 0),
        (256, 0),
        true,
        Color::rgb(142, 152, 168),
        52,
    );
    fb.fill_ellipse_aa(
        cx_q4,
        pm_q4(y, 392, size),
        pm_len_q4(30, size).max(5),
        pm_len_q4(17, size).max(4),
        Color::rgb(148, 158, 174),
        64,
    );

    // Crisp rear top edge highlight & softened chamfered front bevel (inset softly at corners)
    fb.draw_capsule_seg_aa(
        pm_q4(x, 154, size),
        pm_q4(y, 184, size),
        pm_q4(x, 846, size),
        pm_q4(y, 184, size),
        pm_len_q4(9, size).max(4),
        color::WHITE,
        158,
    );
    fb.draw_capsule_seg_aa(
        pm_q4(x, 66, size),
        pm_q4(y, 610, size),
        pm_q4(x, 934, size),
        pm_q4(y, 610, size),
        pm_len_q4(11, size).max(5),
        Color::rgb(255, 255, 255),
        242,
    );
    fb.draw_capsule_seg_aa(
        pm_q4(x, 76, size),
        pm_q4(y, 628, size),
        pm_q4(x, 924, size),
        pm_q4(y, 628, size),
        pm_len_q4(8, size).max(4),
        Color::rgb(96, 104, 118),
        82,
    );

    // Ultra-sleek precision micro-seam accent on left + tiny delicate status indicator glow on right
    let led_y = pm_q4(y, 708, size);
    fb.draw_capsule_seg_aa(
        pm_q4(x, 146, size),
        led_y,
        pm_q4(x, 294, size),
        led_y,
        pm_len_q4(9, size).max(4),
        Color::rgb(68, 76, 90),
        128,
    );
    let led_x2 = q4_to_half(pm_q4(x, 832, size));
    let led_y2 = q4_to_half(led_y);
    let led_r2 = q4_to_half(pm_len_q4(24, size)).max(2);
    fb.draw_circle_radial_aa(
        led_x2,
        led_y2,
        led_r2 + 2,
        Color::rgb(92, 232, 152),
        Color::rgb(48, 209, 88),
        74,
    );
    fb.draw_circle_shaded_aa(
        led_x2,
        led_y2,
        led_r2,
        Color::rgb(242, 255, 248),
        Color::rgb(72, 224, 122),
        Color::rgb(28, 156, 72),
        255,
    );
}

/// Desktop / Finder `Pictures` — Soft pearlescent G2 squircle (`#FFFFFF -> #F0F4F8`) with 8
/// translucent rounded capsule petals composited with authentic multiply-style color mixing
/// where adjacent petals overlap + gentle center luminosity (Apple Photos).
fn draw_icon_pictures(fb: &mut Framebuffer, x: usize, y: usize, size: usize) {
    fill_squircle_g2_base(
        fb,
        x,
        y,
        size,
        Color::rgb(255, 255, 255),
        Color::rgb(240, 244, 248),
        true,
        Some(54),
        20,
    );
    if size < 14 {
        return;
    }

    let cx_q4 = pm_q4(x, 500, size);
    let cy_q4 = pm_q4(y, 500, size);
    let r_in = pm_len_q4(126, size);
    let r_out = pm_len_q4(278, size);
    let pw = pm_len_q4(104, size).max(11);

    const PETALS: [(i32, Color); 8] = [
        (270, Color::rgb(255, 149, 0)),   // Top: Warm Apple Orange
        (315, Color::rgb(255, 214, 10)),  // NE: Sunlit Yellow
        (0, Color::rgb(52, 199, 89)),     // East: Apple Green
        (45, Color::rgb(48, 176, 199)),   // SE: Aqua Teal
        (90, Color::rgb(0, 122, 255)),    // South: Apple Blue
        (135, Color::rgb(88, 86, 214)),   // SW: Apple Indigo
        (180, Color::rgb(175, 82, 222)),  // West: Apple Purple
        (225, Color::rgb(255, 59, 82)),   // NW: Coral Crimson
    ];

    for &(deg, col) in &PETALS {
        let ca = cos_q14(deg);
        let sa = sin_q14(deg);
        let x0 = cx_q4 + ((r_in * ca) >> 14);
        let y0 = cy_q4 + ((r_in * sa) >> 14);
        let x1 = cx_q4 + ((r_out * ca) >> 14);
        let y1 = cy_q4 + ((r_out * sa) >> 14);
        draw_capsule_seg_multiply_aa(fb, x0, y0, x1, y1, pw, col, 222);
    }

    // Gentle radial center luminosity + luminous pearl flower core
    fb.draw_circle_radial_aa(
        q4_to_half(cx_q4),
        q4_to_half(cy_q4),
        q4_to_half(pm_len_q4(150, size)).max(4),
        color::WHITE,
        Color::rgb(248, 250, 254),
        118,
    );
    let eye_r = pm_len_q4(54, size).max(8);
    fb.fill_ellipse_aa(cx_q4, cy_q4, eye_r, eye_r, color::WHITE, 236);
    draw_squircle_specular_overlay_light(fb, x, y, size, 52);
}

/// Aqua sky-blue desktop & Finder folder with smooth SDF angled tab shoulder (`fill_quad_aa`),
/// soft inner crease shadow, and luminous top-lip specular edge.
fn draw_icon_folder(fb: &mut Framebuffer, x: usize, y: usize, size: usize) {
    if size < 12 {
        return;
    }
    let fy = y + (size * 15) / 100;
    let fw = size;
    let fh = (size * 72) / 100;
    let fr = (size / 8).clamp(3, 6);
    let tab_drop = (size * 11 / 100).max(3);
    let tab_w = (fw * 38) / 100;
    let front_y = fy + tab_drop + (size * 4 / 100).max(2);
    let front_h = (fy + fh).saturating_sub(front_y).max(6);

    // Grounded soft shadow beneath folder
    fb.fill_rounded_rect_alpha(x + 1, front_y + 3, fw.saturating_sub(2), front_h, fr, Color::rgb(0, 0, 0), 72);
    fb.fill_rounded_rect_alpha(x, front_y + 1, fw, front_h, fr, Color::rgb(8, 36, 86), 54);

    // Back Aqua flap + raised left tab + smooth angled SDF shoulder (`fill_quad_aa`)
    let tab_r = (fr * 7 / 10).max(2);
    let back_top = Color::rgb(46, 152, 238);
    let back_mid = Color::rgb(34, 138, 228);
    fb.fill_rounded_gradient_v(x, fy, tab_w.max(tab_r * 2 + 1), tab_drop + fr + 2, tab_r, back_top, back_mid);
    let sx0 = (x + tab_w.saturating_sub(tab_r / 2)) as i64 * 16;
    let sx1 = (x + tab_w + (fw * 14 / 100).max(3)) as i64 * 16;
    let sy0 = (fy as i64) * 16 + 4;
    let sy1 = ((fy + tab_drop) as i64) * 16 + 4;
    let sbot = ((fy + tab_drop + fr + 2) as i64) * 16;
    fb.fill_quad_aa([(sx0, sy0), (sx1, sy1), (sx1, sbot), (sx0, sbot)], back_top, back_mid, 255);
    fb.fill_rounded_gradient_v(
        x,
        fy + tab_drop,
        fw,
        fh.saturating_sub(tab_drop),
        fr,
        back_mid,
        Color::rgb(22, 114, 212),
    );

    // Soft inner crease shadow directly above front flap
    if fw > fr * 2 {
        fb.fill_rect_alpha(
            x + 2,
            front_y.saturating_sub(1),
            fw.saturating_sub(4),
            2,
            Color::rgb(12, 62, 144),
            72,
        );
    }

    // Front luminous Aqua gradient flap with crisp top specular lip
    fb.fill_rounded_gradient_v(
        x,
        front_y,
        fw,
        front_h,
        fr,
        Color::rgb(112, 208, 255),
        Color::rgb(24, 130, 245),
    );
    if fw > fr * 2 {
        fb.fill_rect_alpha(
            x + fr,
            front_y,
            fw.saturating_sub(fr * 2),
            1,
            Color::rgb(224, 246, 255),
            175,
        );
        fb.fill_rect_alpha(
            x + fr,
            front_y + 1,
            fw.saturating_sub(fr * 2),
            1,
            color::WHITE,
            74,
        );
    }
    fb.draw_rounded_rect_outline_alpha(x, front_y, fw, front_h, fr, color::WHITE, 46);
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum FileDocKind {
    Code,
    Media,
    Archive,
    Config,
    Markdown,
    Plain,
}

fn ends_with_ascii_ci(name: &str, suffix: &str) -> bool {
    let nb = name.as_bytes();
    let sb = suffix.as_bytes();
    if nb.len() < sb.len() {
        return false;
    }
    let tail = &nb[nb.len() - sb.len()..];
    for i in 0..sb.len() {
        if tail[i].to_ascii_lowercase() != sb[i].to_ascii_lowercase() {
            return false;
        }
    }
    true
}

fn classify_file_doc_kind(name: &str) -> FileDocKind {
    if ends_with_ascii_ci(name, ".rs")
        || ends_with_ascii_ci(name, ".c")
        || ends_with_ascii_ci(name, ".h")
        || ends_with_ascii_ci(name, ".py")
        || ends_with_ascii_ci(name, ".js")
        || ends_with_ascii_ci(name, ".ts")
        || ends_with_ascii_ci(name, ".sh")
    {
        FileDocKind::Code
    } else if ends_with_ascii_ci(name, ".mp3")
        || ends_with_ascii_ci(name, ".mp4")
        || ends_with_ascii_ci(name, ".wav")
        || ends_with_ascii_ci(name, ".ogg")
    {
        FileDocKind::Media
    } else if ends_with_ascii_ci(name, ".tar")
        || ends_with_ascii_ci(name, ".gz")
        || ends_with_ascii_ci(name, ".zip")
    {
        FileDocKind::Archive
    } else if ends_with_ascii_ci(name, ".json")
        || ends_with_ascii_ci(name, ".cfg")
        || ends_with_ascii_ci(name, ".toml")
        || ends_with_ascii_ci(name, ".conf")
    {
        FileDocKind::Config
    } else if ends_with_ascii_ci(name, ".md") {
        FileDocKind::Markdown
    } else {
        FileDocKind::Plain
    }
}

/// Crisp pearlescent document icon with AA folded diagonal triangular dog-ear (`fill_triangle_aa`),
/// soft dog-ear cast shadow, and extension-aware crisp SDF micro-accents for Code, Audio/Video,
/// Archive, Config/JSON, and Markdown/Text files.
#[allow(dead_code)]
pub fn draw_icon_document_typed(
    fb: &mut Framebuffer,
    x: usize,
    y: usize,
    size: usize,
    name: &str,
) {
    if size < 12 {
        return;
    }
    let kind = classify_file_doc_kind(name);
    let px = x + sc(5, size);
    let py = y + sc(3, size);
    let pw = sc(32, size).max(8);
    let ph = sc(36, size).max(10);
    let fold = sc(9, size).max(5).min(pw / 2).min(ph / 2);
    let r = (size / 10).clamp(2, 5);

    // Grounded soft drop shadow beneath page
    fb.fill_rounded_rect_alpha(px, py + 2, pw, ph, r, Color::rgb(0, 0, 0), 74);

    // Page silhouette clipped cleanly along the 45-degree folded top-right corner
    let top_col = Color::rgb(254, 254, 255);
    let bot_col = Color::rgb(226, 232, 242);
    let den = ph.saturating_sub(1).max(1);
    let fold_x0 = pw.saturating_sub(fold);
    let fb_w = fb.width();
    let fb_h = fb.height();

    for ry in 0..ph {
        let sy = py + ry;
        if sy >= fb_h {
            break;
        }
        let col = top_col.lerp(bot_col, ((ry * 255) / den) as u8);
        let max_rx = if ry < fold { fold_x0 + ry } else { pw };
        for rx in 0..max_rx {
            let sx = px + rx;
            if sx >= fb_w {
                break;
            }
            let in_top = ry < r && rx < r;
            let in_bl = ry + r >= ph && rx < r;
            let in_br = ry + r >= ph && rx + r >= pw;
            let cov = if in_top || in_bl || in_br {
                let lx = if rx < r { rx } else { pw - 1 - rx };
                let ly = if ry < r { ry } else { ph - 1 - ry };
                fb::squircle_corner_cov_4x4(r, lx, ly)
            } else {
                255
            };
            if cov == 255 {
                fb.put_pixel(sx, sy, col);
            } else if cov > 0 {
                fb.blend_pixel(sx, sy, col, cov);
            }
        }
    }

    // Soft triangular shadow cast beneath folded dog-ear onto the page
    let fx0 = ((px + fold_x0) as i64) * 16;
    let fx1 = ((px + pw) as i64) * 16;
    let fy0 = (py as i64) * 16;
    let fy1 = ((py + fold) as i64) * 16;
    fb.fill_triangle_aa(
        (fx0, fy1),
        (fx1, fy1),
        (fx1, fy1 + (fold as i64) * 4),
        Color::rgb(64, 78, 102),
        56,
    );

    // AA folded diagonal triangular dog-ear (`fill_triangle_aa`)
    fb.fill_triangle_aa(
        (fx0, fy0),
        (fx0, fy1),
        (fx1, fy1),
        Color::rgb(212, 220, 232),
        255,
    );
    fb.draw_capsule_seg_aa(fx0, fy0, fx1, fy1, 7, Color::rgb(172, 184, 202), 185);

    let lr = pm_len_q4(16, size).max(6);
    let lx0 = ((px + sc(5, size).max(2)) as i64) * 16;
    let full_lx1 = ((px + pw.saturating_sub(sc(5, size).max(2))) as i64) * 16;

    match kind {
        FileDocKind::Code => {
            // Subtle top syntax line + vibrant blue-violet `</>` SDF badge pill
            let top_ly = ((py + sc(10, size)) as i64) * 16;
            fb.draw_capsule_seg_aa(
                lx0,
                top_ly,
                (fx0 - 16).min(full_lx1).max(lx0 + 20),
                top_ly,
                lr,
                Color::rgb(99, 102, 241),
                172,
            );
            let bx = px + sc(3, size).max(1);
            let bw = pw.saturating_sub(sc(6, size).max(2)).max(6);
            let bh = sc(15, size).max(8);
            let by = py + ph.saturating_sub(bh + sc(4, size).max(2));
            let br = (bh / 4).max(2);
            fb.fill_rounded_gradient_v(
                bx,
                by,
                bw,
                bh,
                br,
                Color::rgb(99, 102, 241),
                Color::rgb(124, 58, 237),
            );
            let bcy = ((by as i64) * 16) + ((bh as i64) * 8);
            let bcx = ((bx as i64) * 16) + ((bw as i64) * 8);
            let dx = ((bw as i64) * 16 * 16) / 100;
            let dy = ((bh as i64) * 16 * 26) / 100;
            let sw = pm_len_q4(18, size).max(6);
            let l_tip = bcx - ((bw as i64) * 16 * 32) / 100;
            let r_tip = bcx + ((bw as i64) * 16 * 32) / 100;
            fb.draw_capsule_seg_aa(l_tip + dx, bcy - dy, l_tip, bcy, sw, color::WHITE, 250);
            fb.draw_capsule_seg_aa(l_tip, bcy, l_tip + dx, bcy + dy, sw, color::WHITE, 250);
            fb.draw_capsule_seg_aa(r_tip - dx, bcy - dy, r_tip, bcy, sw, color::WHITE, 250);
            fb.draw_capsule_seg_aa(r_tip, bcy, r_tip - dx, bcy + dy, sw, color::WHITE, 250);
            fb.draw_capsule_seg_aa(
                bcx + dx / 2,
                bcy - dy - 4,
                bcx - dx / 2,
                bcy + dy + 4,
                sw,
                Color::rgb(221, 214, 254),
                250,
            );
        }
        FileDocKind::Media => {
            // Vibrant Apple coral audio/video badge with crisp white rounded play/note glyph
            let bx = px + sc(3, size).max(1);
            let bw = pw.saturating_sub(sc(6, size).max(2)).max(6);
            let bh = sc(16, size).max(8);
            let by = py + ph.saturating_sub(bh + sc(4, size).max(2));
            let br = (bh / 3).max(2);
            fb.fill_rounded_gradient_v(
                bx,
                by,
                bw,
                bh,
                br,
                Color::rgb(255, 86, 108),
                Color::rgb(225, 29, 72),
            );
            let mcx = bx + bw / 2;
            let mcy = by + bh / 2;
            let hh = (bh * 32 / 100).max(2);
            draw_play_tri_aa(fb, mcx, mcy, hh, color::WHITE);
        }
        FileDocKind::Archive => {
            // Warm golden-amber archive zipper box band with alternating SDF zipper teeth
            let bx = px + sc(2, size).max(1);
            let bw = pw.saturating_sub(sc(4, size).max(2)).max(6);
            let bh = sc(14, size).max(7);
            let by = py + ph.saturating_sub(bh + sc(4, size).max(2));
            let br = (bh / 4).max(2);
            fb.fill_rounded_gradient_v(
                bx,
                by,
                bw,
                bh,
                br,
                Color::rgb(251, 191, 36),
                Color::rgb(217, 119, 6),
            );
            // Vertical zipper track from top into amber clasp band
            let zcx = ((px as i64) * 16) + ((pw as i64) * 8);
            let tooth_r = pm_len_q4(14, size).max(5);
            let tooth_dx = pm_len_q4(24, size).max(10);
            for step in 0..3i64 {
                let zy = ((py + sc(9 + (step as usize) * 5, size)) as i64) * 16;
                let off = if step % 2 == 0 { -tooth_dx } else { tooth_dx };
                fb.draw_capsule_seg_aa(zcx, zy, zcx + off, zy, tooth_r, Color::rgb(180, 96, 8), 225);
            }
            let clasp_y = ((by as i64) * 16) + ((bh as i64) * 8);
            fb.draw_capsule_seg_aa(
                zcx - tooth_dx * 2,
                clasp_y,
                zcx + tooth_dx * 2,
                clasp_y,
                pm_len_q4(22, size).max(7),
                Color::rgb(255, 250, 232),
                248,
            );
        }
        FileDocKind::Config => {
            // Ocean-teal config/JSON badge with crisp white analytical SDF `{}` braces & center dot
            let bx = px + sc(3, size).max(1);
            let bw = pw.saturating_sub(sc(6, size).max(2)).max(6);
            let bh = sc(15, size).max(8);
            let by = py + ph.saturating_sub(bh + sc(4, size).max(2));
            let br = (bh / 4).max(2);
            fb.fill_rounded_gradient_v(
                bx,
                by,
                bw,
                bh,
                br,
                Color::rgb(20, 184, 166),
                Color::rgb(15, 118, 110),
            );
            let bcy = ((by as i64) * 16) + ((bh as i64) * 8);
            let bcx = ((bx as i64) * 16) + ((bw as i64) * 8);
            let r_arc = ((bh as i64) * 16 * 30) / 100;
            let sw = pm_len_q4(16, size).max(6);
            // Left & right stylized brace curves + center gear dot
            fb.draw_quad_bezier_aa(
                (bcx - r_arc, bcy - r_arc),
                (bcx - (r_arc * 165) / 100, bcy),
                (bcx - r_arc, bcy + r_arc),
                sw,
                color::WHITE,
                248,
            );
            fb.draw_quad_bezier_aa(
                (bcx + r_arc, bcy - r_arc),
                (bcx + (r_arc * 165) / 100, bcy),
                (bcx + r_arc, bcy + r_arc),
                sw,
                color::WHITE,
                248,
            );
            fb.fill_ellipse_aa(bcx, bcy, sw + 4, sw + 4, Color::rgb(204, 251, 241), 248);
        }
        FileDocKind::Markdown | FileDocKind::Plain => {
            // 4 crisp analytical SDF ruled text strokes (Markdown adds a vivid blue header bar)
            for i in 0..4usize {
                let ly = ((py + sc(12 + i * 6, size)) as i64) * 16;
                if ly + 24 < ((py + ph) as i64) * 16 {
                    let lx1 = if i == 0 {
                        (fx0 - 16).min(full_lx1).max(lx0 + 24)
                    } else if i == 3 {
                        lx0 + ((full_lx1 - lx0) * 58) / 100
                    } else {
                        full_lx1
                    };
                    let line_col = if kind == FileDocKind::Markdown && i == 0 {
                        Color::rgb(10, 132, 255)
                    } else {
                        Color::rgb(148, 160, 180)
                    };
                    fb.draw_capsule_seg_aa(lx0, ly, lx1, ly, lr, line_col, 222);
                }
            }
        }
    }
}

#[allow(dead_code)]
fn draw_icon_document(fb: &mut Framebuffer, x: usize, y: usize, size: usize) {
    draw_icon_document_typed(fb, x, y, size, "");
}

// ============================================================================
// Silky-Smooth System Micro-Glyphs (Menu Bar, Control Center & Media Controls)
// ============================================================================

/// Silky-smooth full-height `14x16` 8-bit antialiased Apple silhouette alpha-mask (`0..=255`)
/// for the macOS menu bar & Kiosk: clean 2px separation between tilted upper-right leaf and
/// symmetric smooth rounded top shoulders, crisp circular right bite, and balanced twin lower lobes.
pub fn draw_wmos_emblem(fb: &mut Framebuffer, x: usize, y: usize, col: Color) {
    const MASK_14X16: [[u8; 14]; 16] = [
        [0, 0, 0, 0, 0, 0, 0, 0, 64, 224, 132, 0, 0, 0],
        [0, 0, 0, 0, 0, 0, 0, 148, 255, 220, 28, 0, 0, 0],
        [0, 0, 0, 0, 0, 0, 92, 232, 112, 0, 0, 0, 0, 0],
        [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
        [0, 0, 36, 176, 236, 162, 0, 0, 162, 236, 176, 36, 0, 0],
        [0, 56, 226, 255, 255, 255, 164, 164, 255, 255, 255, 212, 32, 0],
        [0, 178, 255, 255, 255, 255, 255, 255, 255, 255, 238, 86, 0, 0],
        [12, 236, 255, 255, 255, 255, 255, 255, 255, 232, 54, 0, 0, 0],
        [18, 248, 255, 255, 255, 255, 255, 255, 255, 208, 24, 0, 0, 0],
        [8, 232, 255, 255, 255, 255, 255, 255, 255, 238, 68, 0, 0, 0],
        [0, 176, 255, 255, 255, 255, 255, 255, 255, 255, 232, 112, 0, 0],
        [0, 96, 246, 255, 255, 255, 255, 255, 255, 255, 255, 214, 24, 0],
        [0, 22, 186, 255, 255, 255, 255, 255, 255, 255, 248, 138, 0, 0],
        [0, 0, 84, 242, 255, 255, 255, 255, 255, 255, 218, 42, 0, 0],
        [0, 0, 12, 148, 252, 255, 206, 206, 255, 252, 148, 12, 0, 0],
        [0, 0, 0, 24, 152, 218, 52, 52, 218, 152, 24, 0, 0, 0],
    ];
    let ox = x.saturating_sub(1);
    let oy = y.saturating_sub(1);
    let bright = (col.r as u16 + col.g as u16 + col.b as u16) > 380;

    if bright {
        for (row, r_mask) in MASK_14X16.iter().enumerate() {
            let py = oy + row + 1;
            for (c, &a) in r_mask.iter().enumerate() {
                if a > 0 {
                    let sh = ((a as u16) * 58 / 255) as u8;
                    fb.blend_pixel(ox + c, py, Color::rgb(0, 0, 0), sh);
                }
            }
        }
    }
    for (row, r_mask) in MASK_14X16.iter().enumerate() {
        let py = oy + row;
        for (c, &a) in r_mask.iter().enumerate() {
            if a > 0 {
                fb.blend_pixel(ox + c, py, col, a);
            }
        }
    }
}

/// Authentic macOS Control Center double toggle-slider micro-icon (`14x12`, consistent smooth AA).
pub fn draw_cc_icon(fb: &mut Framebuffer, x: usize, y: usize, col: Color) {
    fb.draw_rounded_rect_outline_alpha(x, y + 1, 14, 5, 2, col, 224);
    fb.fill_ellipse_aa(
        ((x + 3) as i64) * 16 + 6,
        ((y + 3) as i64) * 16 + 8,
        22,
        22,
        col,
        248,
    );
    fb.draw_rounded_rect_outline_alpha(x, y + 7, 14, 5, 2, col, 224);
    fb.fill_ellipse_aa(
        ((x + 10) as i64) * 16 + 10,
        ((y + 9) as i64) * 16 + 8,
        22,
        22,
        col,
        248,
    );
}

/// Authentic macOS Spotlight magnifying glass micro-icon (`12x12`, balanced ~3/2 px stroke weight).
pub fn draw_search_icon(fb: &mut Framebuffer, x: usize, y: usize, col: Color) {
    let cx_q4 = ((x + 4) as i64) * 16 + 12;
    let cy_q4 = ((y + 4) as i64) * 16 + 12;
    let bright = (col.r as u16 + col.g as u16 + col.b as u16) > 380;
    if bright {
        fb.draw_arc_aa(cx_q4, cy_q4 + 16, 56, 11, (256, 0), (256, 0), true, Color::rgb(0, 0, 0), 58);
        fb.draw_capsule_seg_aa(
            cx_q4 + 44,
            cy_q4 + 60,
            ((x + 11) as i64) * 16 + 4,
            ((y + 12) as i64) * 16 + 4,
            12,
            Color::rgb(0, 0, 0),
            58,
        );
    }
    fb.draw_arc_aa(cx_q4, cy_q4, 56, 11, (256, 0), (256, 0), true, col, 246);
    fb.draw_capsule_seg_aa(
        cx_q4 + 44,
        cy_q4 + 44,
        ((x + 11) as i64) * 16 + 4,
        ((y + 11) as i64) * 16 + 4,
        12,
        col,
        248,
    );
}

/// Sleek mini desktop monitor micro-icon (`14x11`, consistent optical stroke weight & SDF stand).
pub fn draw_desktop_mini_icon(fb: &mut Framebuffer, x: usize, y: usize, col: Color) {
    fb.draw_rounded_rect_outline_alpha(x, y, 14, 9, 2, col, 234);
    fb.fill_rounded_rect_alpha(x + 2, y + 2, 10, 5, 1, col, 52);
    let mid_x = ((x + 7) as i64) * 16;
    fb.draw_capsule_seg_aa(mid_x, ((y + 8) as i64) * 16 + 8, mid_x, ((y + 10) as i64) * 16 + 6, 10, col, 236);
    fb.draw_capsule_seg_aa(
        ((x + 4) as i64) * 16 + 8,
        ((y + 10) as i64) * 16 + 8,
        ((x + 9) as i64) * 16 + 8,
        ((y + 10) as i64) * 16 + 8,
        9,
        col,
        242,
    );
}

/// Authentic 3-arc rounded-cap analytical SDF Wi-Fi signal micro-icon (`13x10`) with clean optical
/// spacing between every concentric arc and crisp center dot (never blurs together at 12-16px).
pub fn draw_wifi_icon(fb: &mut Framebuffer, x: usize, y: usize, active: bool, col: Color) {
    let alpha = if active { 246u8 } else { 96u8 };
    let cx_q4 = ((x + 6) as i64) * 16 + 8;
    let cy_q4 = ((y + 9) as i64) * 16 + 4;

    // 3 cleanly separated 88-degree upward concentric arcs (`gap = 40 Q4` between centerlines)
    fb.draw_arc_aa(cx_q4, cy_q4, 126, 8, (-178, -184), (178, -184), false, col, alpha);
    fb.draw_arc_aa(cx_q4, cy_q4, 86, 8, (-178, -184), (178, -184), false, col, alpha);
    fb.draw_arc_aa(cx_q4, cy_q4, 46, 8, (-178, -184), (178, -184), false, col, alpha);
    fb.fill_ellipse_aa(cx_q4, cy_q4, 15, 15, col, alpha);
}

/// Miniature window tiling diagram (`14x10`, crisp AA rounded interior panes) for Control Center.
pub fn draw_tile_mini_icon(fb: &mut Framebuffer, x: usize, y: usize, mode: u8, col: Color) {
    fb.draw_rounded_rect_outline_alpha(x, y, 14, 10, 2, col, 196);
    match mode {
        0 => fb.fill_rounded_rect_alpha(x + 2, y + 2, 5, 6, 1, col, 238),
        1 => fb.fill_rounded_rect_alpha(x + 7, y + 2, 5, 6, 1, col, 238),
        _ => fb.fill_rounded_rect_alpha(x + 2, y + 2, 10, 6, 1, col, 238),
    }
}

/// Crisp `24x11` AA rounded battery shell with clean inner air-gap between outer shell and
/// rounded charge fill bar, plus crisp smooth rounded positive terminal nub on the right.
#[allow(dead_code)]
pub fn draw_battery_icon_aa(fb: &mut Framebuffer, x: usize, y: usize, pct: u8, col: Color) {
    // Rounded outer shell (`21x11`, r=3) + very faint interior glass trough
    fb.fill_rounded_rect_alpha(x + 1, y + 1, 19, 9, 2, col, 18);
    fb.draw_rounded_rect_outline_alpha(x, y, 21, 11, 3, col, 228);

    // Crisp smooth rounded positive terminal nub protruding cleanly on the right (`x + 22..24`)
    let nub_cx = ((x + 22) as i64) * 16 + 4;
    let nub_y0 = ((y + 3) as i64) * 16 + 14;
    let nub_y1 = ((y + 7) as i64) * 16 + 2;
    let nub_r = 11i64;
    let fb_w = fb.width();
    let fb_h = fb.height();
    for py in (y + 2)..(y + 9).min(fb_h) {
        let qy = (py as i64) * 16 + 8;
        for px in (x + 22)..(x + 24).min(fb_w) {
            let qx = (px as i64) * 16 + 8;
            let d2 = point_seg_dist2_q4(qx, qy, nub_cx, nub_y0, nub_cx, nub_y1);
            let sd = (fb::isqrt_u64(d2) as i64) - nub_r;
            let cov = sdf_cov_q4(sd);
            let eff = mul_alpha(cov, 218);
            if eff > 0 {
                fb.blend_pixel(px, py, col, eff);
            }
        }
    }

    // Proportional charge fill bar inset cleanly inside shell (`x+2.5..x+18.5`, `y+2.5..y+8.5`)
    // leaving a crisp untouched inner air gap all the way around between shell and charge bar.
    let clamped = pct.min(100) as usize;
    if clamped > 0 {
        let fill_col = if clamped <= 20 {
            Color::rgb(255, 59, 48)
        } else if clamped <= 40 {
            Color::rgb(255, 204, 0)
        } else if clamped >= 80 {
            Color::rgb(52, 199, 89)
        } else {
            col
        };
        let fill_x0 = ((x + 2) as i64) * 16 + 8;
        let max_len_q4 = 16i64 * 16; // 16px max span inside 21px shell (`2.5px` margin each side)
        let len_q4 = ((max_len_q4 * (clamped as i64) + 50) / 100).clamp(32, max_len_q4);
        let fill_x1 = fill_x0 + len_q4;
        let fill_y0 = ((y + 2) as i64) * 16 + 8;
        let fill_y1 = ((y + 8) as i64) * 16 + 8;
        let cr = 20i64;
        let cx = (fill_x0 + fill_x1) / 2;
        let cy = (fill_y0 + fill_y1) / 2;
        let hx = ((fill_x1 - fill_x0) / 2 - cr).max(2);
        let hy = ((fill_y1 - fill_y0) / 2 - cr).max(2);

        for py in (y + 2)..(y + 9).min(fb_h) {
            let qy = (py as i64) * 16 + 8;
            let bdy = (qy - cy).abs() - hy;
            for px in (x + 2)..(x + 19).min(fb_w) {
                let qx = (px as i64) * 16 + 8;
                let bdx = (qx - cx).abs() - hx;
                let sd = if bdx > 0 && bdy > 0 {
                    fb::isqrt_u64((bdx * bdx + bdy * bdy) as u64) as i64 - cr
                } else {
                    bdx.max(bdy) - cr
                };
                let cov = squircle_cov_q4(sd);
                let eff = mul_alpha(cov, 248);
                if eff > 0 {
                    let c = if py == y + 3 {
                        color::WHITE.blend(fill_col, 38)
                    } else {
                        fill_col
                    };
                    fb.blend_pixel(px, py, c, eff);
                }
            }
        }
    }
}

/// 4 graduated AA rounded-top cellular signal bars (`14x10` footprint; `bars` in `0..=4`).
#[allow(dead_code)]
pub fn draw_signal_bars_aa(fb: &mut Framebuffer, x: usize, y: usize, bars: u8, col: Color) {
    let active = bars.min(4) as usize;
    let heights: [i64; 4] = [3, 5, 7, 10];
    let bot_q4 = ((y + 9) as i64) * 16 + 6;

    for (i, &h_px) in heights.iter().enumerate() {
        let bx_q4 = ((x + 1 + i * 3) as i64) * 16 + 12;
        let top_q4 = (bot_q4 - (h_px - 2) * 16).min(bot_q4);
        let alpha = if i < active { 244u8 } else { 76u8 };
        fb.draw_capsule_seg_aa(bx_q4, top_q4, bx_q4, bot_q4, 14, col, alpha);
    }
}

/// Crisp `16x10` AA rounded mini keyboard micro-icon with uniform key dots and spacebar capsule.
#[allow(dead_code)]
pub fn draw_mini_keyboard_icon_aa(fb: &mut Framebuffer, x: usize, y: usize, col: Color) {
    fb.fill_rounded_rect_alpha(x + 1, y + 1, 14, 8, 2, col, 22);
    fb.draw_rounded_rect_outline_alpha(x, y, 16, 10, 2, col, 232);

    let r1_y = ((y + 3) as i64) * 16;
    for i in 0..5usize {
        let kx = ((x + 3 + i * 2) as i64) * 16 + (i as i64) * 8;
        fb.fill_ellipse_aa(kx, r1_y, 10, 10, col, 218);
    }
    let r2_y = ((y + 5) as i64) * 16 + 4;
    for i in 0..4usize {
        let kx = ((x + 4 + i * 2) as i64) * 16 + (i as i64) * 8;
        fb.fill_ellipse_aa(kx, r2_y, 10, 10, col, 218);
    }
    let sp_y = ((y + 7) as i64) * 16 + 10;
    fb.draw_capsule_seg_aa(
        ((x + 5) as i64) * 16,
        sp_y,
        ((x + 11) as i64) * 16,
        sp_y,
        9,
        col,
        232,
    );
}

/// Optically right-nudged analytical SDF rounded-corner play triangle (`fill_rounded_triangle_aa`).
#[allow(dead_code)]
pub fn draw_play_tri_aa(fb: &mut Framebuffer, cx: usize, cy: usize, half_h: usize, col: Color) {
    let hh = half_h.max(2) as i64;
    // Optical right nudge (+20 Q4) balances the visual center of mass of a right-pointing triangle
    let ocx = (cx as i64) * 16 + 24;
    let ocy = (cy as i64) * 16 + 8;
    let cr = ((hh * 16 * 18) / 100).max(7);
    let p0 = (ocx - hh * 12 + cr, ocy - hh * 14 + cr);
    let p1 = (ocx + hh * 13 - cr, ocy);
    let p2 = (ocx - hh * 12 + cr, ocy + hh * 14 - cr);
    fb.fill_rounded_triangle_aa(p0, p1, p2, cr, col, 252);
}

/// Two sleek slimmer refined analytical SDF rounded vertical pause bars (`||`).
#[allow(dead_code)]
pub fn draw_pause_bars_aa(fb: &mut Framebuffer, cx: usize, cy: usize, half_h: usize, col: Color) {
    let hh = half_h.max(2) as i64;
    let cx_q4 = (cx as i64) * 16 + 8;
    let cy_q4 = (cy as i64) * 16 + 8;
    let r_q4 = ((hh * 16 * 19) / 100).max(9);
    let dx = ((r_q4 * 225) / 100).max(22);
    let span = (hh * 16 - r_q4).max(8);
    fb.draw_capsule_seg_aa(cx_q4 - dx, cy_q4 - span, cx_q4 - dx, cy_q4 + span, r_q4, col, 252);
    fb.draw_capsule_seg_aa(cx_q4 + dx, cy_q4 - span, cx_q4 + dx, cy_q4 + span, r_q4, col, 252);
}

/// Crisp analytical SDF double play-triangles (`>>`) using `fill_rounded_triangle_aa`.
#[allow(dead_code)]
pub fn draw_next_glyph_aa(fb: &mut Framebuffer, cx: usize, cy: usize, half_h: usize, col: Color) {
    let hh = half_h.max(2) as i64;
    let cx_q4 = (cx as i64) * 16 + 8;
    let cy_q4 = (cy as i64) * 16 + 8;
    let cr = ((hh * 16 * 16) / 100).max(6);
    let tri_w = (hh * 17).max(28);
    let tri_hh = (hh * 12).max(20);

    for offset in [-tri_w / 2, tri_w / 2] {
        let bx = cx_q4 + offset;
        let p0 = (bx - tri_w / 2 + cr, cy_q4 - tri_hh + cr);
        let p1 = (bx + tri_w / 2 - cr, cy_q4);
        let p2 = (bx - tri_w / 2 + cr, cy_q4 + tri_hh - cr);
        fb.fill_rounded_triangle_aa(p0, p1, p2, cr, col, 252);
    }
}

/// Crisp smooth curved macOS alias arrow centered inside a translucent frosted-white rounded
/// square badge with generous internal margin so the arrow NEVER clips against its border.
#[allow(dead_code)]
pub fn draw_alias_arrow_aa(fb: &mut Framebuffer, x: usize, y: usize, size: usize) {
    let sz = size.clamp(10, 14);
    let bx = x;
    let by = y.saturating_add(size.saturating_sub(sz));
    let r = (sz / 3).clamp(3, 4);

    // Consistent soft 1px drop shadow halo around all 4 edges (including top edge so the
    // white badge separates cleanly over bright icons like Weather and Benchmark)
    let sh_x = bx.saturating_sub(1);
    let sh_y = by.saturating_sub(1);
    let sh_w = sz + usize::from(bx > 0) + 1;
    let sh_h = sz + usize::from(by > 0) + 1;
    fb.fill_rounded_rect_alpha(sh_x, sh_y, sh_w, sh_h, r + 1, Color::rgb(0, 0, 0), 54);
    fb.fill_rounded_rect_alpha(bx, by + 1, sz, sz, r, Color::rgb(0, 0, 0), 46);
    fb.fill_rounded_rect_alpha(bx, by, sz, sz, r, Color::rgb(252, 253, 255), 238);
    fb.draw_rounded_rect_outline_alpha(bx, by, sz, sz, r, Color::rgb(255, 255, 255), 186);
    fb.draw_rounded_rect_outline_alpha(bx, by, sz, sz, r, Color::rgb(126, 138, 158), 112);

    // Sweeping dark ink alias arrow with sharp crisp arrowhead well clear of badge border
    let arrow_col = Color::rgb(18, 22, 32);
    let stroke_r = pm_len_q4(54, sz).max(7);
    let p0 = (pm_q4(bx, 240, sz), pm_q4(by, 760, sz));
    let p1 = (pm_q4(bx, 265, sz), pm_q4(by, 420, sz));
    let p2 = (pm_q4(bx, 560, sz), pm_q4(by, 395, sz));
    fb.draw_quad_bezier_aa(p0, p1, p2, stroke_r, arrow_col, 252);

    let tip = (pm_q4(bx, 815, sz), pm_q4(by, 395, sz));
    let wing_top = (pm_q4(bx, 530, sz), pm_q4(by, 205, sz));
    let wing_bot = (pm_q4(bx, 530, sz), pm_q4(by, 585, sz));
    fb.fill_triangle_aa(tip, wing_top, wing_bot, arrow_col, 255);
}

/// Crisp analytical SDF `x` close glyph using two `draw_capsule_seg_aa` strokes.
#[allow(dead_code)]
pub fn draw_close_x_aa(fb: &mut Framebuffer, cx: usize, cy: usize, half: usize, col: Color) {
    let h = half.max(2) as i64;
    let cx_q4 = (cx as i64) * 16 + 8;
    let cy_q4 = (cy as i64) * 16 + 8;
    let d_q4 = h * 16;
    let r_q4 = ((d_q4 * 20) / 100).max(10);
    fb.draw_capsule_seg_aa(cx_q4 - d_q4, cy_q4 - d_q4, cx_q4 + d_q4, cy_q4 + d_q4, r_q4, col, 248);
    fb.draw_capsule_seg_aa(cx_q4 - d_q4, cy_q4 + d_q4, cx_q4 + d_q4, cy_q4 - d_q4, r_q4, col, 248);
}

/// macOS Sequoia Dock & Desktop Trash icon: translucent frosted-mesh tapered glass cylinder
/// basket with crisp curved translucent glass lip, subtle vertical translucent glass ribs,
/// clearly-shaped folded paper sheets peeking cleanly inside the frosted rim when
/// `item_count > 0`, and soft bottom ambient shadow.
#[allow(dead_code)]
pub fn draw_dock_trash_icon(
    fb: &mut Framebuffer,
    x: usize,
    y: usize,
    size: usize,
    item_count: usize,
) {
    if size < 14 {
        return;
    }

    let cx_q4 = pm_q4(x, 500, size);
    let top_y = pm_q4(y, 206, size);
    let bot_y = pm_q4(y, 874, size);
    let top_hw = pm_len_q4(338, size);
    let bot_hw = pm_len_q4(228, size);
    let rim_ry = pm_len_q4(72, size).max(15);
    let tl = (cx_q4 - top_hw, top_y);
    let tr = (cx_q4 + top_hw, top_y);
    let br = (cx_q4 + bot_hw, bot_y);
    let bl = (cx_q4 - bot_hw, bot_y);
    let rim_r = pm_len_q4(18, size).max(7);

    // Soft bottom ambient elliptical contact shadow
    fb.fill_ellipse_aa(
        cx_q4,
        bot_y + pm_len_q4(30, size),
        (bot_hw * 140) / 100,
        pm_len_q4(84, size),
        Color::rgb(0, 0, 0),
        40,
    );
    fb.fill_ellipse_aa(
        cx_q4,
        bot_y + pm_len_q4(14, size),
        (bot_hw * 114) / 100,
        pm_len_q4(54, size),
        Color::rgb(0, 0, 0),
        68,
    );

    // Subtle frosted cool-slate recessed interior opening cavity + back translucent glass rim arc
    fb.fill_ellipse_aa(cx_q4, top_y, top_hw, rim_ry, Color::rgb(96, 108, 126), 182);
    fb.fill_ellipse_aa(
        cx_q4,
        top_y + rim_ry / 6,
        (top_hw * 86) / 100,
        (rim_ry * 72) / 100,
        Color::rgb(52, 60, 74),
        196,
    );
    fb.draw_quad_bezier_aa(
        tl,
        (cx_q4, top_y - (rim_ry * 116) / 100),
        tr,
        (rim_r * 78) / 100,
        Color::rgb(208, 218, 232),
        216,
    );

    // Subtle clearly-shaped folded paper sheets peeking cleanly inside the frosted rim
    if item_count > 0 {
        let fold_r = pm_len_q4(16, size).max(5);
        // Back-center folded document sheet when multiple items are trashed
        if item_count >= 2 {
            fb.fill_quad_aa(
                [
                    (pm_q4(x, 424, size), pm_q4(y, 122, size)),
                    (pm_q4(x, 578, size), pm_q4(y, 108, size)),
                    (pm_q4(x, 606, size), pm_q4(y, 244, size)),
                    (pm_q4(x, 410, size), pm_q4(y, 244, size)),
                ],
                Color::rgb(246, 250, 255),
                Color::rgb(212, 222, 236),
                246,
            );
            fb.draw_capsule_seg_aa(
                pm_q4(x, 434, size),
                pm_q4(y, 124, size),
                pm_q4(x, 570, size),
                pm_q4(y, 112, size),
                pm_len_q4(7, size).max(3),
                color::WHITE,
                210,
            );
        }
        // Left folded pearl-white sheet nestled inside the rim with crisp angled crease shadow
        fb.fill_quad_aa(
            [
                (pm_q4(x, 266, size), pm_q4(y, 152, size)),
                (pm_q4(x, 444, size), pm_q4(y, 124, size)),
                (pm_q4(x, 518, size), pm_q4(y, 244, size)),
                (pm_q4(x, 252, size), pm_q4(y, 236, size)),
            ],
            Color::rgb(254, 255, 255),
            Color::rgb(228, 236, 246),
            252,
        );
        fb.fill_rounded_triangle_aa(
            (pm_q4(x, 444, size), pm_q4(y, 124, size)),
            (pm_q4(x, 408, size), pm_q4(y, 236, size)),
            (pm_q4(x, 524, size), pm_q4(y, 242, size)),
            fold_r,
            Color::rgb(196, 208, 226),
            218,
        );
        fb.draw_capsule_seg_aa(
            pm_q4(x, 278, size),
            pm_q4(y, 152, size),
            pm_q4(x, 438, size),
            pm_q4(y, 128, size),
            pm_len_q4(7, size).max(3),
            color::WHITE,
            224,
        );
        // Right folded ivory sheet overlapping softly inside right half of rim
        fb.fill_quad_aa(
            [
                (pm_q4(x, 502, size), pm_q4(y, 146, size)),
                (pm_q4(x, 718, size), pm_q4(y, 134, size)),
                (pm_q4(x, 742, size), pm_q4(y, 234, size)),
                (pm_q4(x, 488, size), pm_q4(y, 244, size)),
            ],
            Color::rgb(252, 250, 246),
            Color::rgb(218, 224, 236),
            250,
        );
        fb.fill_rounded_triangle_aa(
            (pm_q4(x, 718, size), pm_q4(y, 134, size)),
            (pm_q4(x, 620, size), pm_q4(y, 238, size)),
            (pm_q4(x, 742, size), pm_q4(y, 234, size)),
            fold_r,
            Color::rgb(190, 202, 220),
            214,
        );
        // Soft crumpled paper volume glowing faintly inside the translucent frosted cylinder
        fb.fill_ellipse_aa(
            pm_q4(x, 496, size),
            pm_q4(y, if item_count >= 2 { 446 } else { 374 }, size),
            pm_len_q4(if item_count >= 2 { 176 } else { 158 }, size),
            pm_len_q4(if item_count >= 2 { 142 } else { 104 }, size),
            Color::rgb(244, 248, 255),
            if item_count >= 2 { 126 } else { 106 },
        );
    }

    // Translucent frosted-glass tapered cylinder body with gentle interior depth shading
    fb.fill_quad_aa(
        [tl, tr, br, bl],
        Color::rgb(234, 242, 252),
        Color::rgb(174, 186, 206),
        156,
    );
    // Gentle vertical interior depth core darkening slightly toward lower center
    fb.fill_quad_aa(
        [
            (cx_q4 - (top_hw * 54) / 100, top_y + rim_ry / 2),
            (cx_q4 + (top_hw * 54) / 100, top_y + rim_ry / 2),
            (cx_q4 + (bot_hw * 58) / 100, bot_y),
            (cx_q4 - (bot_hw * 58) / 100, bot_y),
        ],
        Color::rgb(82, 94, 114),
        Color::rgb(52, 62, 80),
        58,
    );
    // Cylindrical frosted-glass vertical specular sheen bands (left broad gleam + right rim bounce)
    fb.fill_quad_aa(
        [
            (cx_q4 - (top_hw * 82) / 100, top_y + rim_ry / 2),
            (cx_q4 - (top_hw * 42) / 100, top_y + rim_ry / 2),
            (cx_q4 - (bot_hw * 42) / 100, bot_y),
            (cx_q4 - (bot_hw * 82) / 100, bot_y),
        ],
        color::WHITE,
        Color::rgb(234, 242, 252),
        88,
    );
    fb.fill_quad_aa(
        [
            (cx_q4 + (top_hw * 58) / 100, top_y + rim_ry / 2),
            (cx_q4 + (top_hw * 84) / 100, top_y + rim_ry / 2),
            (cx_q4 + (bot_hw * 84) / 100, bot_y),
            (cx_q4 + (bot_hw * 58) / 100, bot_y),
        ],
        color::WHITE,
        Color::rgb(220, 232, 248),
        58,
    );

    // Subtle vertical translucent glass ribs converging cleanly along the tapered cylinder
    let rib_r = pm_len_q4(8, size).max(4);
    for step in [-72i64, -48, -24, 0, 24, 48, 72] {
        let tx = cx_q4 + (top_hw * step) / 100;
        let bx = cx_q4 + (bot_hw * step) / 100;
        let ty = top_y + ((rim_ry * (100 - step.abs())) / 120);
        fb.draw_capsule_seg_aa(tx, ty, bx, bot_y, rib_r, Color::rgb(92, 104, 124), 98);
        fb.draw_capsule_seg_aa(
            tx + rib_r,
            ty,
            bx + rib_r,
            bot_y,
            (rib_r * 75) / 100,
            Color::rgb(248, 252, 255),
            92,
        );
    }
    // Delicate translucent horizontal frosted-mesh curvature rings
    for row_frac in [34i64, 58, 80] {
        let ry_q4 = top_y + ((bot_y - top_y) * row_frac) / 100;
        let hw_row = top_hw - ((top_hw - bot_hw) * row_frac) / 100;
        let sag = (rim_ry * 62) / 100;
        fb.draw_quad_bezier_aa(
            (cx_q4 - hw_row, ry_q4),
            (cx_q4, ry_q4 + sag),
            (cx_q4 + hw_row, ry_q4),
            rib_r,
            Color::rgb(104, 116, 136),
            74,
        );
    }

    // Crisp tapered frosted-glass side contour edges
    let side_r = pm_len_q4(12, size).max(5);
    fb.draw_capsule_seg_aa(tl.0, tl.1, bl.0, bl.1, side_r, Color::rgb(242, 246, 252), 214);
    fb.draw_capsule_seg_aa(tr.0, tr.1, br.0, br.1, side_r, Color::rgb(164, 174, 190), 208);

    // Smooth brushed-aluminum bottom base ring
    fb.fill_ellipse_aa(
        cx_q4,
        bot_y,
        bot_hw,
        (rim_ry * 46) / 100,
        Color::rgb(186, 196, 210),
        228,
    );
    fb.draw_quad_bezier_aa(
        bl,
        (cx_q4, bot_y + (rim_ry * 52) / 100),
        br,
        pm_len_q4(11, size).max(4),
        Color::rgb(236, 242, 250),
        172,
    );

    // Crisp curved translucent glass front rim lip over the lower base of any peeking papers
    fb.draw_quad_bezier_aa(
        tl,
        (cx_q4, top_y + (rim_ry * 116) / 100),
        tr,
        rim_r,
        Color::rgb(228, 236, 248),
        218,
    );
    // Razor-crisp gleaming glass top specular edge curve
    fb.draw_quad_bezier_aa(
        (tl.0 + rim_r / 2, tl.1 - rim_r / 3),
        (cx_q4, top_y + (rim_ry * 112) / 100 - rim_r / 3),
        (tr.0 - rim_r / 2, tr.1 - rim_r / 3),
        (rim_r * 38) / 100,
        color::WHITE,
        242,
    );
    // Delicate refracted glass lip underside shadow curve
    fb.draw_quad_bezier_aa(
        (tl.0 + rim_r / 3, tl.1 + rim_r / 2),
        (cx_q4, top_y + (rim_ry * 122) / 100 + rim_r / 2),
        (tr.0 - rim_r / 3, tr.1 + rim_r / 2),
        (rim_r * 42) / 100,
        Color::rgb(104, 118, 140),
        136,
    );
}

/// Legacy boolean wrapper delegating to `draw_dock_trash_icon` so desktop & Dock share identical
/// macOS Sequoia frosted-mesh glass cylinder Trash artwork.
#[allow(dead_code)]
pub fn draw_icon_trash_state(
    fb: &mut Framebuffer,
    x: usize,
    y: usize,
    size: usize,
    has_items: bool,
) {
    draw_dock_trash_icon(fb, x, y, size, usize::from(has_items));
}

// ============================================================================
// Boot Self-Test (`icons_v71_selftest`)
// ============================================================================

fn measure_region_stats(
    fb: &Framebuffer,
    x: usize,
    y: usize,
    w: usize,
    h: usize,
    bg: Color,
) -> (u64, usize, u8, usize) {
    let mut hash: u64 = 0xCBF2_9CE4_8422_2325;
    let mut min_l = 255u8;
    let mut max_l = 0u8;
    let mut changed = 0usize;
    let mut buckets = [0u64; 4];

    for py in y..(y + h).min(fb.height()) {
        for px in x..(x + w).min(fb.width()) {
            let c = fb.get_pixel(px, py);
            if c != bg {
                changed += 1;
            }
            let packed = ((c.r as u64) << 16) | ((c.g as u64) << 8) | (c.b as u64);
            hash ^= packed;
            hash = hash.wrapping_mul(0x0000_0100_0000_01B3);
            let l = color_luma(c);
            if l < min_l {
                min_l = l;
            }
            if l > max_l {
                max_l = l;
            }
            buckets[(l as usize) >> 6] |= 1u64 << ((l as usize) & 63);
        }
    }
    let distinct_luma = (buckets[0].count_ones()
        + buckets[1].count_ones()
        + buckets[2].count_ones()
        + buckets[3].count_ones()) as usize;
    (hash, distinct_luma, max_l.saturating_sub(min_l), changed)
}

/// Smoke-renders all 13 built-in app icons across 4 UI tiers (`18`, `28`, `42`, `56` px),
/// desktop/iOS icons, Trash empty vs full states, and system micro-glyphs into an offscreen
/// `Framebuffer`, verifying pixel variance, squircle corner transparency, pairwise app icon
/// uniqueness, and Trash visual delta.
#[allow(dead_code)]
pub fn icons_v71_selftest() -> bool {
    let w = 72usize;
    let h = 72usize;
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

    // 1. Verify all 13 built-in app icons across 18px, 28px, 42px, and 56px UI tiers
    const SIZES: [usize; 4] = [18, 28, 42, 56];
    let mut hashes_42 = [0u64; 13];
    for app_idx in 0..13usize {
        for &sz in &SIZES {
            fb.clear(bg);
            let ox = (w - sz) / 2;
            let oy = (h - sz) / 2;
            draw_dock_icon(&mut fb, ox, oy, sz, app_idx);

            let (hash, distinct, span, changed) = measure_region_stats(&fb, ox, oy, sz, sz, bg);
            if changed < (sz * sz) / 2 || distinct < 6 || span < 40 {
                return false;
            }
            // Squircle corner transparency check: (ox, oy) stays untouched for r >= 6 (sz >= 28),
            // and stays dark/unclipped at 18px (where 1/16 subpixel touches r=5 corner).
            let corner = fb.get_pixel(ox, oy);
            if sz >= 28 {
                if corner != bg {
                    return false;
                }
            } else if corner.r.abs_diff(bg.r) > 48
                || corner.g.abs_diff(bg.g) > 48
                || corner.b.abs_diff(bg.b) > 48
            {
                return false;
            }
            if sz == 42 {
                hashes_42[app_idx] = hash;
            }
        }
    }

    // All 13 app icons at 42px must produce pairwise distinct visual signatures
    for i in 0..13usize {
        for j in (i + 1)..13usize {
            if hashes_42[i] == hashes_42[j] {
                return false;
            }
        }
    }

    // 2. Verify iOS Files, Macintosh HD Disk, Apple Photos Pictures, and Trash empty vs full
    fb.clear(bg);
    draw_ios_files_icon(&mut fb, 15, 15, 42);
    let (_, d_files, s_files, c_files) = measure_region_stats(&fb, 15, 15, 42, 42, bg);
    if c_files < 800 || d_files < 8 || s_files < 50 || fb.get_pixel(15, 15) != bg {
        return false;
    }

    fb.clear(bg);
    draw_icon_disk(&mut fb, 15, 15, 42);
    let (_, d_disk, s_disk, c_disk) = measure_region_stats(&fb, 15, 15, 42, 42, bg);
    if c_disk < 400 || d_disk < 8 || s_disk < 60 {
        return false;
    }

    fb.clear(bg);
    draw_icon_pictures(&mut fb, 15, 15, 42);
    let (_, d_pic, s_pic, c_pic) = measure_region_stats(&fb, 15, 15, 42, 42, bg);
    if c_pic < 800 || d_pic < 10 || s_pic < 60 || fb.get_pixel(15, 15) != bg {
        return false;
    }

    fb.clear(bg);
    draw_icon_trash_state(&mut fb, 15, 15, 42, false);
    let (h_trash_empty, d_te, s_te, c_te) = measure_region_stats(&fb, 15, 15, 42, 42, bg);
    if c_te < 350 || d_te < 8 || s_te < 50 {
        return false;
    }

    fb.clear(bg);
    draw_icon_trash_state(&mut fb, 15, 15, 42, true);
    let (h_trash_full, d_tf, s_tf, c_tf) = measure_region_stats(&fb, 15, 15, 42, 42, bg);
    if c_tf < 380 || d_tf < 8 || s_tf < 60 || h_trash_empty == h_trash_full {
        return false;
    }

    // 3. Verify silky-smooth system micro-glyphs produce non-blank anti-aliased variance
    let mut verify_micro = |draw: &dyn Fn(&mut Framebuffer)| -> bool {
        fb.clear(bg);
        draw(&mut fb);
        let (_, distinct, span, changed) = measure_region_stats(&fb, 0, 0, w, h, bg);
        changed >= 10 && distinct >= 3 && span >= 60
    };

    if !verify_micro(&|f| draw_wmos_emblem(f, 20, 20, color::WHITE)) {
        return false;
    }
    if !verify_micro(&|f| draw_wifi_icon(f, 20, 20, true, color::WHITE)) {
        return false;
    }
    if !verify_micro(&|f| draw_battery_icon_aa(f, 20, 20, 82, color::WHITE)) {
        return false;
    }
    if !verify_micro(&|f| draw_play_tri_aa(f, 32, 32, 7, color::WHITE)) {
        return false;
    }
    if !verify_micro(&|f| draw_alias_arrow_aa(f, 20, 20, 14)) {
        return false;
    }
    if !verify_micro(&|f| draw_signal_bars_aa(f, 20, 20, 4, color::WHITE)) {
        return false;
    }
    if !verify_micro(&|f| draw_mini_keyboard_icon_aa(f, 20, 20, color::WHITE)) {
        return false;
    }
    if !verify_micro(&|f| draw_pause_bars_aa(f, 32, 32, 7, color::WHITE)) {
        return false;
    }
    if !verify_micro(&|f| draw_next_glyph_aa(f, 32, 32, 7, color::WHITE)) {
        return false;
    }
    if !verify_micro(&|f| draw_close_x_aa(f, 32, 32, 6, color::WHITE)) {
        return false;
    }

    crate::serial_println!(
        "[wmos] icons_v71 selftest ok apps13=ok desktop=ok micro=ok sizes=ok"
    );
    true
}

// ============================================================================
// v90.0.0 Apple SF-Style Analytical SDF Micro-Glyphs & Self-Test
// ============================================================================

/// SF-style crescent moon glyph (Focus / Do Not Disturb) via single-pass two-disc SDF subtraction
/// tuned for razor-sharp crescent horn tips and consistent optical stroke balance.
#[allow(dead_code)]
pub fn draw_moon_icon_aa(fb: &mut Framebuffer, x: usize, y: usize, size: usize, col: Color) {
    let sz = size.max(8);
    let fb_w = fb.width();
    let fb_h = fb.height();
    if fb_w == 0 || fb_h == 0 {
        return;
    }
    let cx = pm_q4(x, 470, sz);
    let cy = pm_q4(y, 520, sz);
    let r_out = pm_len_q4(405, sz).max(28);
    let cut_x = pm_q4(x, 636, sz);
    let cut_y = pm_q4(y, 358, sz);
    let r_cut = pm_len_q4(356, sz).max(24);

    let min_x = x.min(fb_w);
    let max_x = x.saturating_add(sz).min(fb_w);
    let min_y = y.min(fb_h);
    let max_y = y.saturating_add(sz).min(fb_h);

    for py in min_y..max_y {
        let qy = (py as i64) * 16 + 8;
        let dy0 = qy - cy;
        let dy1 = qy - cut_y;
        let dy0_sq = dy0 * dy0;
        let dy1_sq = dy1 * dy1;
        for px in min_x..max_x {
            let qx = (px as i64) * 16 + 8;
            let dx0 = qx - cx;
            let dx1 = qx - cut_x;
            let d_out = fb::isqrt_u64((dx0 * dx0 + dy0_sq) as u64) as i64 - r_out;
            let d_cut = fb::isqrt_u64((dx1 * dx1 + dy1_sq) as u64) as i64 - r_cut;
            let sd = d_out.max(-d_cut);
            let cov = squircle_cov_q4(sd);
            if cov > 0 {
                let eff = mul_alpha(cov, 250);
                fb.blend_pixel(px, py, col, eff);
            }
        }
    }
}

/// SF-style Night Shift micro-glyph: 8 balanced radial SDF sun rays wrapping a crisp crescent core.
#[allow(dead_code)]
pub fn draw_nightshift_icon_aa(fb: &mut Framebuffer, x: usize, y: usize, size: usize, col: Color) {
    let sz = size.max(10);
    let fb_w = fb.width();
    let fb_h = fb.height();
    if fb_w == 0 || fb_h == 0 {
        return;
    }
    let cx = pm_q4(x, 500, sz);
    let cy = pm_q4(y, 500, sz);

    let r_in = pm_len_q4(340, sz);
    let r_out = pm_len_q4(448, sz);
    let ray_hw = pm_len_q4(38, sz).max(7);
    for i in 0..8i32 {
        let deg = i * 45;
        let ca = cos_q14(deg);
        let sa = sin_q14(deg);
        fb.draw_capsule_seg_aa(
            cx + ((r_in * ca) >> 14),
            cy + ((r_in * sa) >> 14),
            cx + ((r_out * ca) >> 14),
            cy + ((r_out * sa) >> 14),
            ray_hw,
            col,
            242,
        );
    }

    let core_r = pm_len_q4(248, sz).max(20);
    let ring_hw = pm_len_q4(34, sz).max(6);
    fb.draw_arc_aa(cx, cy, core_r, ring_hw, (256, 0), (256, 0), true, col, 228);

    let cut_x = cx + pm_len_q4(96, sz);
    let cut_y = cy - pm_len_q4(58, sz);
    let cut_r = pm_len_q4(206, sz).max(16);
    let reach = core_r + 20;
    let min_x = ((cx - reach).div_euclid(16)).max(0) as usize;
    let max_x = (((cx + reach).div_euclid(16) + 1).max(0) as usize).min(fb_w);
    let min_y = ((cy - reach).div_euclid(16)).max(0) as usize;
    let max_y = (((cy + reach).div_euclid(16) + 1).max(0) as usize).min(fb_h);

    for py in min_y..max_y {
        let qy = (py as i64) * 16 + 8;
        let dy0 = qy - cy;
        let dy1 = qy - cut_y;
        let dy0_sq = dy0 * dy0;
        let dy1_sq = dy1 * dy1;
        for px in min_x..max_x {
            let qx = (px as i64) * 16 + 8;
            let dx0 = qx - cx;
            let dx1 = qx - cut_x;
            let d_core = fb::isqrt_u64((dx0 * dx0 + dy0_sq) as u64) as i64 - core_r;
            let d_cut = fb::isqrt_u64((dx1 * dx1 + dy1_sq) as u64) as i64 - cut_r;
            let sd = d_core.max(-d_cut);
            let cov = squircle_cov_q4(sd);
            if cov > 0 {
                fb.blend_pixel(px, py, col, mul_alpha(cov, 250));
            }
        }
    }
}

/// Crisp SF-style analytical SDF rounded checkmark (single-pass min-distance 2-segment polyline).
#[allow(dead_code)]
pub fn draw_check_icon_aa(fb: &mut Framebuffer, x: usize, y: usize, size: usize, col: Color) {
    let sz = size.max(8);
    let pts: [(i64, i64); 3] = [
        (pm_q4(x, 190, sz), pm_q4(y, 540, sz)),
        (pm_q4(x, 415, sz), pm_q4(y, 765, sz)),
        (pm_q4(x, 825, sz), pm_q4(y, 255, sz)),
    ];
    let hw = pm_len_q4(72, sz).max(10);
    draw_polyline_glow_sdf_aa(fb, &pts, hw, col, 250);
}

/// Crisp SF-style Spotlight Math `=` badge (rounded pill frame + twin analytical SDF equals bars).
#[allow(dead_code)]
pub fn draw_math_icon_aa(fb: &mut Framebuffer, x: usize, y: usize, size: usize, col: Color) {
    let sz = size.max(10);
    let r = (sz * 24 / 100).max(2);
    fb.fill_rounded_rect_alpha(x, y, sz, sz, r, col, 36);
    fb.draw_rounded_rect_outline_alpha(x, y, sz, sz, r, col, 224);

    let hw = pm_len_q4(58, sz).max(9);
    let lx = pm_q4(x, 265, sz);
    let rx = pm_q4(x, 735, sz);
    let ty = pm_q4(y, 385, sz);
    let by = pm_q4(y, 615, sz);
    fb.draw_capsule_seg_aa(lx, ty, rx, ty, hw, col, 250);
    fb.draw_capsule_seg_aa(lx, by, rx, by, hw, col, 250);
}

/// Crisp SF-style padlock glyph (open U-shackle arc + crisp rounded lock body, keyhole at >= 18px).
#[allow(dead_code)]
pub fn draw_lock_icon_aa(fb: &mut Framebuffer, x: usize, y: usize, size: usize, col: Color) {
    let sz = size.max(10);
    let fb_w = fb.width();
    let fb_h = fb.height();
    if fb_w == 0 || fb_h == 0 {
        return;
    }

    // Open semicircular U-shackle + vertical legs meeting cleanly at the lock body top edge
    let cx = pm_q4(x, 500, sz);
    let sh_cy = pm_q4(y, 340, sz);
    let sh_r = pm_len_q4(192, sz).max(20);
    let sh_hw = pm_len_q4(56, sz).clamp(9, 26);
    fb.draw_arc_aa(cx, sh_cy, sh_r, sh_hw, (-256, 0), (256, 0), false, col, 250);
    let leg_bot = pm_q4(y, 475, sz);
    fb.draw_capsule_seg_aa(cx - sh_r, sh_cy, cx - sh_r, leg_bot, sh_hw, col, 250);
    fb.draw_capsule_seg_aa(cx + sh_r, sh_cy, cx + sh_r, leg_bot, sh_hw, col, 250);

    // Single-pass crisp SDF rounded lock body (`10..16px` solid `lock.fill`; `>= 18px` crisp keyhole)
    let body_cy = pm_q4(y, 685, sz);
    let body_hx = pm_len_q4(325, sz).max(30);
    let body_hy = pm_len_q4(210, sz).max(22);
    let body_r = pm_len_q4(82, sz).max(12);
    let inner_hx = (body_hx - body_r).max(4);
    let inner_hy = (body_hy - body_r).max(4);
    let key_cy = pm_q4(y, 660, sz);
    let key_r = pm_len_q4(54, sz).max(9);
    let slot_bot = pm_q4(y, 765, sz);
    let slot_hw = pm_len_q4(24, sz).max(5);
    let cut_keyhole = sz >= 18;

    let min_x = x.min(fb_w);
    let max_x = x.saturating_add(sz).min(fb_w);
    let min_y = ((body_cy - body_hy - 16).div_euclid(16)).max(0) as usize;
    let max_y = (((body_cy + body_hy + 16).div_euclid(16) + 1).max(0) as usize).min(fb_h);

    for py in min_y..max_y {
        let qy = (py as i64) * 16 + 8;
        let bdy = (qy - body_cy).abs() - inner_hy;
        for px in min_x..max_x {
            let qx = (px as i64) * 16 + 8;
            let bdx = (qx - cx).abs() - inner_hx;
            let d_body = if bdx > 0 && bdy > 0 {
                fb::isqrt_u64((bdx * bdx + bdy * bdy) as u64) as i64 - body_r
            } else {
                bdx.max(bdy) - body_r
            };
            let sd = if cut_keyhole {
                let kdx = qx - cx;
                let kdy = qy - key_cy;
                let d_circ = fb::isqrt_u64((kdx * kdx + kdy * kdy) as u64) as i64 - key_r;
                let d_slot = fb::isqrt_u64(point_seg_dist2_q4(qx, qy, cx, key_cy, cx, slot_bot)) as i64 - slot_hw;
                d_body.max(-d_circ.min(d_slot))
            } else {
                d_body
            };
            let cov = squircle_cov_q4(sd);
            if cov > 0 {
                fb.blend_pixel(px, py, col, mul_alpha(cov, 252));
            }
        }
    }
}

/// Self-test for WMOS v90.0.0 Apple Release-Grade icon craft:
/// 1. `cache`: verifies premultiplied sprite cache miss->hit and consistent blending across backgrounds;
/// 2. `sf_micro`: verifies all 5 new SF micro-glyphs (`moon`, `nightshift`, `check`, `math`, `lock`);
/// 3. `file_types`: verifies extension-aware Finder document icons produce 5 pairwise distinct hashes;
/// 4. `focus_ring`: verifies 3-layer `fb.draw_focus_ring_aa(...)` paints outer halo without clobbering inner rect.
#[allow(dead_code)]
pub fn icons_v73_selftest() -> bool {
    let w = 80usize;
    let h = 80usize;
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
    let bg_dark = Color::rgb(18, 28, 46);
    let bg_light = Color::rgb(234, 240, 248);

    // 1. Sprite cache miss -> hit + consistent premultiplied compositing across different backgrounds
    let ox = 19usize;
    let oy = 18usize;
    let sz_probe = 40usize; // distinct from v71 sizes [18,28,42,56] to verify fresh miss -> hit
    let probe_key = IconCacheKey {
        app_idx: 2,
        size: sz_probe as u16,
        day_key: 0,
    };
    let evicted_probe = {
        let mut cache = ICON_CACHE.lock();
        cache.invalidate(&probe_key)
    };
    drop(evicted_probe);

    let (h0, m0) = icon_cache_stats();
    fb.clear(bg_dark);
    draw_dock_icon(&mut fb, ox, oy, sz_probe, 2);
    let (h1, m1) = icon_cache_stats();
    if m1 != m0 + 1 || h1 != h0 {
        return false;
    }
    let dark_center = fb.get_pixel(ox + sz_probe / 2, oy + sz_probe / 2);
    let dark_corner = fb.get_pixel(ox, oy);
    let dark_shadow = fb.get_pixel(ox + sz_probe / 2, oy + sz_probe + 1);

    fb.clear(bg_light);
    draw_dock_icon(&mut fb, ox, oy, sz_probe, 2);
    let (h2, m2) = icon_cache_stats();
    if h2 != h1 + 1 || m2 != m1 {
        return false;
    }
    let light_center = fb.get_pixel(ox + sz_probe / 2, oy + sz_probe / 2);
    let light_corner = fb.get_pixel(ox, oy);
    let light_shadow = fb.get_pixel(ox + sz_probe / 2, oy + sz_probe + 1);

    // Also verify calling 42px Finder twice hits cache on the second draw
    fb.clear(bg_dark);
    draw_dock_icon(&mut fb, 19, 18, 42, 2);
    let (h3, m3) = icon_cache_stats();
    fb.clear(bg_light);
    draw_dock_icon(&mut fb, 19, 18, 42, 2);
    let (h4, m4) = icon_cache_stats();
    let cache_ok = dark_center == light_center
        && dark_corner == bg_dark
        && light_corner == bg_light
        && dark_shadow.b < bg_dark.b
        && light_shadow.b < bg_light.b
        && h4 == h3 + 1
        && m4 == m3;
    if !cache_ok {
        return false;
    }

    // 2. All 5 pre-locked SF-style micro-glyphs must render crisp non-blank anti-aliased variance
    let verify_sf = |f: &mut Framebuffer, draw: &dyn Fn(&mut Framebuffer)| -> bool {
        f.clear(bg_dark);
        draw(f);
        let (_, distinct, span, changed) = measure_region_stats(f, 0, 0, w, h, bg_dark);
        changed >= 10 && distinct >= 3 && span >= 60
    };
    let sf_ok = verify_sf(&mut fb, &|f| draw_moon_icon_aa(f, 24, 24, 20, color::WHITE))
        && verify_sf(&mut fb, &|f| draw_nightshift_icon_aa(f, 24, 24, 22, Color::rgb(255, 196, 48)))
        && verify_sf(&mut fb, &|f| draw_check_icon_aa(f, 24, 24, 18, Color::rgb(52, 199, 89)))
        && verify_sf(&mut fb, &|f| draw_math_icon_aa(f, 24, 24, 20, Color::rgb(96, 186, 255)))
        && verify_sf(&mut fb, &|f| draw_lock_icon_aa(f, 24, 24, 22, color::WHITE));
    if !sf_ok {
        return false;
    }

    // 3. File-type SDF icons for .rs, .mp3, .tar, .json, .txt must be pairwise distinct
    const SAMPLES: [&str; 5] = [
        "kernel.rs",
        "track.mp3",
        "backup.tar",
        "config.json",
        "readme.txt",
    ];
    let mut ft_hashes = [0u64; 5];
    for (idx, &fname) in SAMPLES.iter().enumerate() {
        fb.clear(bg_dark);
        draw_finder_item_icon_for_name(&mut fb, 24, 24, fname, false, false, false, false, false);
        let (hash, distinct, span, changed) = measure_region_stats(&fb, 20, 20, 36, 36, bg_dark);
        if changed < 120 || distinct < 6 || span < 50 {
            return false;
        }
        ft_hashes[idx] = hash;
    }
    for i in 0..SAMPLES.len() {
        for j in (i + 1)..SAMPLES.len() {
            if ft_hashes[i] == ft_hashes[j] {
                return false;
            }
        }
    }
    // Verify legacy 8-arg entry point remains intact
    fb.clear(bg_dark);
    draw_finder_item_icon(&mut fb, 24, 24, false, false, false, false, false);
    let (_, _, _, base_changed) = measure_region_stats(&fb, 20, 20, 36, 36, bg_dark);
    if base_changed < 120 {
        return false;
    }

    // 4. Translucent 3-layer outer focus ring paints monotonic outer halo without clobbering inner rect
    let inner_col = Color::rgb(42, 48, 60);
    let accent = Color::rgb(10, 132, 255);
    let rx = 20usize;
    let ry = 24usize;
    let rw = 40usize;
    let rh = 24usize;
    fb.clear(bg_dark);
    fb.fill_rect(rx, ry, rw, rh, inner_col);
    fb.draw_focus_ring_aa(rx, ry, rw, rh, 6, accent);

    // Inner straight body & center must stay 100% untouched
    for py in (ry + 1)..(ry + rh - 1) {
        for px in (rx + 6)..(rx + rw - 6) {
            if fb.get_pixel(px, py) != inner_col {
                return false;
            }
        }
    }
    // Top outer halo at d=1,2,3 must show monotonically decreasing accent intensity
    let mid_x = rx + rw / 2;
    let h_in = fb.get_pixel(mid_x, ry - 1).b;
    let h_mid = fb.get_pixel(mid_x, ry - 2).b;
    let h_out = fb.get_pixel(mid_x, ry - 3).b;
    let h_far = fb.get_pixel(mid_x, ry - 5);
    if !(h_in > h_mid && h_mid > h_out && h_out > bg_dark.b && h_far == bg_dark) {
        return false;
    }
    // Edge-clipping safety at screen origin `(0, 0)`: must clip cleanly without shifting inward
    fb.clear(bg_dark);
    fb.fill_rect(0, 0, 16, 12, inner_col);
    fb.draw_focus_ring_aa(0, 0, 16, 12, 4, accent);
    if fb.get_pixel(8, 6) != inner_col || fb.get_pixel(16, 6).b <= bg_dark.b {
        return false;
    }

    crate::serial_println!(
        "[wmos] icons_v73 selftest ok cache=ok sf_micro=ok file_types=ok focus_ring=ok"
    );
    true
}

fn draw_suite_mail(fb: &mut Framebuffer, x: usize, y: usize, sz: usize) {
    fill_squircle_g2_base(
        fb,
        x,
        y,
        sz,
        Color::rgb(68, 184, 255),
        Color::rgb(20, 102, 232),
        true,
        Some(54),
        26,
    );
    if sz < 12 {
        return;
    }

    let ex = x + (sz * 16) / 100;
    let ey = y + (sz * 27) / 100;
    let ew = sz.saturating_sub((sz * 32) / 100).max(6);
    let eh = ((sz * 47) / 100).max(5);
    let er = (sz / 13).clamp(2, 5);

    // Soft cast shadow beneath sealed white envelope
    fb.fill_rounded_rect_alpha(ex, ey + (sz / 20).max(1), ew, eh, er, Color::rgb(10, 44, 128), 76);
    // Crisp white envelope body with subtle cool lower tint
    fb.fill_rounded_gradient_v(
        ex,
        ey,
        ew,
        eh,
        er,
        Color::rgb(255, 255, 255),
        Color::rgb(232, 241, 254),
    );

    let tl = (pm_q4(x, 185, sz), pm_q4(y, 295, sz));
    let tr = (pm_q4(x, 815, sz), pm_q4(y, 295, sz));
    let bl = (pm_q4(x, 185, sz), pm_q4(y, 715, sz));
    let br = (pm_q4(x, 815, sz), pm_q4(y, 715, sz));
    let mid = (pm_q4(x, 500, sz), pm_q4(y, 545, sz));

    // Lower envelope diagonal fold creases & subtle lower triangle tone
    fb.fill_triangle_aa(bl, br, (mid.0, mid.1 - pm_len_q4(24, sz)), Color::rgb(212, 226, 246), 118);
    let crease_hw = pm_len_q4(14, sz).max(5);
    fb.draw_capsule_seg_aa(bl.0, bl.1, pm_q4(x, 420, sz), pm_q4(y, 505, sz), crease_hw, Color::rgb(154, 186, 228), 165);
    fb.draw_capsule_seg_aa(br.0, br.1, pm_q4(x, 580, sz), pm_q4(y, 505, sz), crease_hw, Color::rgb(154, 186, 228), 165);

    // Shaded V-flap shadow + crisp upper V-flap + sky-blue crisp fold outline
    let sh_dy = pm_len_q4(30, sz);
    fb.fill_triangle_aa(
        (tl.0, tl.1 + sh_dy),
        (tr.0, tr.1 + sh_dy),
        (mid.0, mid.1 + sh_dy),
        Color::rgb(52, 118, 214),
        62,
    );
    fb.fill_triangle_aa(tl, tr, mid, Color::rgb(255, 255, 255), 255);
    let v_hw = pm_len_q4(18, sz).max(6);
    fb.draw_capsule_seg_aa(tl.0, tl.1, mid.0, mid.1, v_hw, Color::rgb(48, 134, 240), 215);
    fb.draw_capsule_seg_aa(tr.0, tr.1, mid.0, mid.1, v_hw, Color::rgb(48, 134, 240), 215);

    fb.draw_rounded_rect_outline_alpha(ex, ey, ew, eh, er, color::WHITE, 140);
    draw_squircle_specular_overlay(fb, x, y, sz, 56);
}

fn draw_suite_contacts(fb: &mut Framebuffer, x: usize, y: usize, sz: usize) {
    fill_squircle_g2_base(
        fb,
        x,
        y,
        sz,
        Color::rgb(174, 148, 130),
        Color::rgb(116, 92, 76),
        true,
        Some(54),
        24,
    );
    if sz < 12 {
        return;
    }

    // Left leather binding strip & warm brass seam
    let sp_x = x + (sz * 13) / 100;
    let sp_y = y + (sz * 15) / 100;
    let sp_w = ((sz * 10) / 100).max(3);
    let sp_h = sz.saturating_sub((sz * 30) / 100).max(6);
    fb.fill_rounded_gradient_v(
        sp_x,
        sp_y,
        sp_w,
        sp_h,
        (sz / 16).max(2),
        Color::rgb(118, 88, 68),
        Color::rgb(78, 56, 42),
    );

    // Right colorful Apple address index tabs (4 stacked vertical color tabs)
    let tab_x = x + (sz * 74) / 100;
    let tab_w = ((sz * 13) / 100).max(3);
    let tab_h = ((sp_h.saturating_sub(6)) / 4).max(3);
    const TAB_COLS: [(Color, Color); 4] = [
        (Color::rgb(64, 162, 255), Color::rgb(28, 118, 228)),
        (Color::rgb(72, 212, 108), Color::rgb(34, 168, 72)),
        (Color::rgb(255, 178, 36), Color::rgb(228, 132, 12)),
        (Color::rgb(255, 92, 82), Color::rgb(218, 42, 46)),
    ];
    for (i, &(tc, bc)) in TAB_COLS.iter().enumerate() {
        let ty = sp_y + 2 + i * (tab_h + 1);
        if ty + tab_h <= sp_y + sp_h + 2 {
            fb.fill_rounded_gradient_v(tab_x, ty, tab_w, tab_h, (tab_h / 3).max(1), tc, bc);
        }
    }

    // Cream index card body with grounded cast shadow
    let cx = x + (sz * 21) / 100;
    let cw = ((sz * 55) / 100).max(6);
    let cr = (sz / 14).clamp(2, 5);
    fb.fill_rounded_rect_alpha(cx, sp_y + 2, cw, sp_h, cr, Color::rgb(52, 36, 26), 72);
    fb.fill_rounded_gradient_v(
        cx,
        sp_y,
        cw,
        sp_h,
        cr,
        Color::rgb(254, 250, 242),
        Color::rgb(236, 228, 214),
    );
    fb.draw_rounded_rect_outline_alpha(cx, sp_y, cw, sp_h, cr, Color::rgb(176, 162, 146), 120);

    // Classic Apple warm-taupe silhouette bust centered on cream index card
    let bust_x = pm_q4(x, 485, sz);
    let head_y = pm_q4(y, 405, sz);
    let head_r2 = q4_to_half(pm_len_q4(114, sz)).max(3);
    fb.draw_circle_shaded_aa(
        q4_to_half(bust_x),
        q4_to_half(head_y),
        head_r2,
        Color::rgb(162, 152, 144),
        Color::rgb(122, 112, 104),
        Color::rgb(86, 78, 72),
        245,
    );
    fb.fill_ellipse_aa(
        bust_x,
        pm_q4(y, 668, sz),
        pm_len_q4(194, sz),
        pm_len_q4(104, sz),
        Color::rgb(118, 108, 100),
        240,
    );
    fb.fill_ellipse_aa(
        bust_x,
        pm_q4(y, 646, sz),
        pm_len_q4(160, sz),
        pm_len_q4(64, sz),
        Color::rgb(148, 138, 130),
        120,
    );

    draw_squircle_specular_overlay(fb, x, y, sz, 56);
}

fn draw_suite_weather(fb: &mut Framebuffer, x: usize, y: usize, sz: usize) {
    fill_squircle_g2_base(
        fb,
        x,
        y,
        sz,
        Color::rgb(78, 198, 255),
        Color::rgb(16, 92, 224),
        true,
        Some(54),
        26,
    );
    if sz < 12 {
        return;
    }

    // Warm radiant solar halo + smooth 3D shaded golden sun orb
    let sx2 = q4_to_half(pm_q4(x, 626, sz));
    let sy2 = q4_to_half(pm_q4(y, 354, sz));
    fb.draw_circle_radial_aa(
        sx2,
        sy2,
        q4_to_half(pm_len_q4(310, sz)).max(5),
        Color::rgb(255, 248, 186),
        Color::rgb(255, 206, 36),
        104,
    );
    fb.draw_circle_shaded_aa(
        sx2,
        sy2,
        q4_to_half(pm_len_q4(182, sz)).max(4),
        Color::rgb(255, 254, 214),
        Color::rgb(255, 218, 56),
        Color::rgb(245, 146, 12),
        255,
    );

    // Soft cast shadow beneath multi-lobe cumulus cloud
    fb.fill_ellipse_aa(
        pm_q4(x, 492, sz),
        pm_q4(y, 706, sz),
        pm_len_q4(300, sz),
        pm_len_q4(92, sz),
        Color::rgb(10, 46, 126),
        70,
    );
    // Smooth sculpted multi-lobe Apple Weather cumulus cloud
    fb.draw_circle_shaded_aa(
        q4_to_half(pm_q4(x, 342, sz)),
        q4_to_half(pm_q4(y, 586, sz)),
        q4_to_half(pm_len_q4(148, sz)).max(4),
        Color::rgb(255, 255, 255),
        Color::rgb(244, 248, 255),
        Color::rgb(202, 220, 244),
        252,
    );
    fb.draw_circle_shaded_aa(
        q4_to_half(pm_q4(x, 514, sz)),
        q4_to_half(pm_q4(y, 510, sz)),
        q4_to_half(pm_len_q4(182, sz)).max(5),
        Color::rgb(255, 255, 255),
        Color::rgb(248, 252, 255),
        Color::rgb(208, 226, 248),
        255,
    );
    fb.draw_circle_shaded_aa(
        q4_to_half(pm_q4(x, 664, sz)),
        q4_to_half(pm_q4(y, 598, sz)),
        q4_to_half(pm_len_q4(136, sz)).max(4),
        Color::rgb(254, 255, 255),
        Color::rgb(236, 244, 254),
        Color::rgb(192, 212, 238),
        250,
    );
    fb.draw_capsule_seg_grad_aa(
        pm_q4(x, 324, sz),
        pm_q4(y, 628, sz),
        pm_q4(x, 668, sz),
        pm_q4(y, 628, sz),
        pm_len_q4(108, sz).max(14),
        Color::rgb(252, 254, 255),
        Color::rgb(198, 218, 242),
        252,
    );
    fb.draw_capsule_seg_aa(
        pm_q4(x, 316, sz),
        pm_q4(y, 696, sz),
        pm_q4(x, 676, sz),
        pm_q4(y, 696, sz),
        pm_len_q4(24, sz).max(6),
        Color::rgb(156, 186, 226),
        88,
    );

    draw_squircle_specular_overlay(fb, x, y, sz, 56);
}

fn draw_suite_maps(fb: &mut Framebuffer, x: usize, y: usize, sz: usize) {
    fill_squircle_g2_base(
        fb,
        x,
        y,
        sz,
        Color::rgb(248, 246, 238),
        Color::rgb(228, 224, 212),
        true,
        Some(52),
        20,
    );
    if sz < 12 {
        return;
    }

    // Lush emerald park patch (upper-left quadrant)
    let park_x = x + (sz * 12) / 100;
    let park_y = y + (sz * 12) / 100;
    let park_w = ((sz * 40) / 100).max(5);
    let park_h = ((sz * 38) / 100).max(5);
    fb.fill_rounded_gradient_v(
        park_x,
        park_y,
        park_w,
        park_h,
        (sz / 8).max(3),
        Color::rgb(82, 214, 122),
        Color::rgb(46, 178, 92),
    );

    // Subtle azure bay water accent (bottom-left)
    fb.fill_ellipse_aa(
        pm_q4(x, 240, sz),
        pm_q4(y, 760, sz),
        pm_len_q4(150, sz),
        pm_len_q4(104, sz),
        Color::rgb(112, 198, 255),
        215,
    );

    // Crossing golden boulevard & cobalt interstate highway ribbons
    let road_hw = pm_len_q4(54, sz).max(10);
    let hwy_hw = pm_len_q4(60, sz).max(11);
    fb.draw_capsule_seg_aa(
        pm_q4(x, 120, sz),
        pm_q4(y, 625, sz),
        pm_q4(x, 880, sz),
        pm_q4(y, 445, sz),
        road_hw + pm_len_q4(16, sz).max(4),
        color::WHITE,
        220,
    );
    fb.draw_capsule_seg_aa(
        pm_q4(x, 120, sz),
        pm_q4(y, 625, sz),
        pm_q4(x, 880, sz),
        pm_q4(y, 445, sz),
        road_hw,
        Color::rgb(255, 204, 48),
        255,
    );
    fb.draw_capsule_seg_aa(
        pm_q4(x, 380, sz),
        pm_q4(y, 135, sz),
        pm_q4(x, 380, sz),
        pm_q4(y, 865, sz),
        hwy_hw + pm_len_q4(16, sz).max(4),
        color::WHITE,
        225,
    );
    fb.draw_capsule_seg_aa(
        pm_q4(x, 380, sz),
        pm_q4(y, 135, sz),
        pm_q4(x, 380, sz),
        pm_q4(y, 865, sz),
        hwy_hw,
        Color::rgb(42, 136, 255),
        255,
    );

    // Interstate blue-yellow highway shield emblem along highway
    let sh_x = x + (sz * 27) / 100;
    let sh_y = y + (sz * 25) / 100;
    let sh_w = ((sz * 22) / 100).max(5);
    let sh_h = ((sz * 22) / 100).max(5);
    fb.fill_rounded_rect(sh_x, sh_y, sh_w, sh_h, (sh_w / 3).max(2), Color::rgb(26, 98, 224));
    fb.fill_rect(sh_x + 1, sh_y + 1, sh_w.saturating_sub(2), (sh_h / 3).max(2), Color::rgb(255, 196, 36));
    fb.draw_rounded_rect_outline_alpha(sh_x, sh_y, sh_w, sh_h, (sh_w / 3).max(2), color::WHITE, 230);

    // Glossy crimson-red / cobalt-blue directional navigation pin (right center)
    let pin_cx = pm_q4(x, 678, sz);
    let pin_cy = pm_q4(y, 468, sz);
    let pin_tip = (pin_cx, pm_q4(y, 760, sz));
    fb.fill_ellipse_aa(
        pin_cx,
        pm_q4(y, 766, sz),
        pm_len_q4(104, sz),
        pm_len_q4(38, sz),
        Color::rgb(32, 42, 62),
        82,
    );
    fb.fill_triangle_aa(
        (pin_cx - pm_len_q4(140, sz), pin_cy + pm_len_q4(48, sz)),
        (pin_cx + pm_len_q4(140, sz), pin_cy + pm_len_q4(48, sz)),
        pin_tip,
        Color::rgb(220, 34, 42),
        255,
    );
    fb.draw_circle_shaded_aa(
        q4_to_half(pin_cx),
        q4_to_half(pin_cy),
        q4_to_half(pm_len_q4(164, sz)).max(4),
        Color::rgb(255, 128, 118),
        Color::rgb(255, 59, 48),
        Color::rgb(192, 22, 32),
        255,
    );
    fb.draw_circle_shaded_aa(
        q4_to_half(pin_cx),
        q4_to_half(pin_cy),
        q4_to_half(pm_len_q4(102, sz)).max(3),
        Color::rgb(102, 192, 255),
        Color::rgb(10, 132, 255),
        Color::rgb(12, 74, 194),
        255,
    );
    // Crisp white directional navigation arrow inside pin
    fb.fill_triangle_aa(
        (pin_cx, pin_cy - pm_len_q4(64, sz)),
        (pin_cx - pm_len_q4(50, sz), pin_cy + pm_len_q4(44, sz)),
        (pin_cx + pm_len_q4(50, sz), pin_cy + pm_len_q4(44, sz)),
        color::WHITE,
        250,
    );

    draw_squircle_specular_overlay_light(fb, x, y, sz, 52);
}

fn draw_suite_photos(fb: &mut Framebuffer, x: usize, y: usize, sz: usize) {
    draw_icon_pictures(fb, x, y, sz);
}

fn draw_suite_preview(fb: &mut Framebuffer, x: usize, y: usize, sz: usize) {
    fill_squircle_g2_base(
        fb,
        x,
        y,
        sz,
        Color::rgb(46, 134, 248),
        Color::rgb(16, 62, 168),
        true,
        Some(58),
        26,
    );
    if sz < 12 {
        return;
    }

    // Crisp angled white PDF document page with soft drop shadow
    let p_tl = (pm_q4(x, 205, sz), pm_q4(y, 205, sz));
    let p_tr = (pm_q4(x, 685, sz), pm_q4(y, 155, sz));
    let p_br = (pm_q4(x, 755, sz), pm_q4(y, 775, sz));
    let p_bl = (pm_q4(x, 275, sz), pm_q4(y, 825, sz));
    let sdy = pm_len_q4(36, sz);
    fb.fill_quad_aa(
        [
            (p_tl.0, p_tl.1 + sdy),
            (p_tr.0, p_tr.1 + sdy),
            (p_br.0, p_br.1 + sdy),
            (p_bl.0, p_bl.1 + sdy),
        ],
        Color::rgb(8, 28, 86),
        Color::rgb(6, 20, 68),
        92,
    );
    fb.fill_quad_aa(
        [p_tl, p_tr, p_br, p_bl],
        Color::rgb(255, 255, 255),
        Color::rgb(232, 240, 252),
        255,
    );

    // Vibrant PDF crimson ribbon banner angled parallel to page
    fb.fill_quad_aa(
        [
            (pm_q4(x, 218, sz), pm_q4(y, 310, sz)),
            (pm_q4(x, 702, sz), pm_q4(y, 260, sz)),
            (pm_q4(x, 718, sz), pm_q4(y, 412, sz)),
            (pm_q4(x, 234, sz), pm_q4(y, 462, sz)),
        ],
        Color::rgb(255, 68, 62),
        Color::rgb(208, 24, 34),
        255,
    );
    // Crisp white micro-bar on PDF ribbon + subtle document lines
    let line_hw = pm_len_q4(16, sz).max(5);
    fb.draw_capsule_seg_aa(
        pm_q4(x, 315, sz),
        pm_q4(y, 376, sz),
        pm_q4(x, 540, sz),
        pm_q4(y, 352, sz),
        line_hw,
        color::WHITE,
        240,
    );
    fb.draw_capsule_seg_aa(
        pm_q4(x, 300, sz),
        pm_q4(y, 555, sz),
        pm_q4(x, 565, sz),
        pm_q4(y, 528, sz),
        line_hw,
        Color::rgb(148, 164, 188),
        200,
    );
    fb.draw_capsule_seg_aa(
        pm_q4(x, 312, sz),
        pm_q4(y, 650, sz),
        pm_q4(x, 520, sz),
        pm_q4(y, 628, sz),
        line_hw,
        Color::rgb(148, 164, 188),
        180,
    );

    // Magnifying loupe resting over bottom-right corner
    let lcx = pm_q4(x, 622, sz);
    let lcy = pm_q4(y, 608, sz);
    let lr = pm_len_q4(168, sz);
    let handle_hw = pm_len_q4(42, sz).max(9);
    fb.draw_capsule_seg_aa(
        pm_q4(x, 735, sz),
        pm_q4(y, 720, sz),
        pm_q4(x, 855, sz),
        pm_q4(y, 842, sz),
        handle_hw,
        Color::rgb(34, 42, 58),
        255,
    );
    fb.draw_capsule_seg_aa(
        pm_q4(x, 735, sz),
        pm_q4(y, 712, sz),
        pm_q4(x, 845, sz),
        pm_q4(y, 824, sz),
        (handle_hw / 3).max(4),
        Color::rgb(184, 198, 222),
        150,
    );
    // Tinted glass lens + specular catchlight + brushed metallic rim
    fb.fill_ellipse_aa(lcx, lcy, lr, lr, Color::rgb(182, 228, 255), 140);
    fb.fill_ellipse_aa(
        lcx - pm_len_q4(48, sz),
        lcy - pm_len_q4(48, sz),
        pm_len_q4(56, sz),
        pm_len_q4(32, sz),
        color::WHITE,
        165,
    );
    let rim_hw = pm_len_q4(32, sz).max(8);
    fb.draw_arc_aa(lcx, lcy + pm_len_q4(14, sz), lr, rim_hw, (256, 0), (256, 0), true, Color::rgb(12, 26, 62), 96);
    fb.draw_arc_aa(lcx, lcy, lr, rim_hw, (256, 0), (256, 0), true, Color::rgb(228, 236, 248), 255);
    fb.draw_arc_aa(lcx, lcy, lr, (rim_hw / 2).max(4), (-181, -181), (181, -181), false, color::WHITE, 210);

    draw_squircle_specular_overlay(fb, x, y, sz, 62);
}

fn draw_suite_voice_memos(fb: &mut Framebuffer, x: usize, y: usize, sz: usize) {
    fill_squircle_g2_base(
        fb,
        x,
        y,
        sz,
        Color::rgb(40, 44, 54),
        Color::rgb(14, 16, 22),
        true,
        Some(64),
        22,
    );
    if sz < 12 {
        return;
    }

    let cy = pm_q4(y, 500, sz);
    // Subtle studio center reference axis
    fb.draw_capsule_seg_aa(
        pm_q4(x, 125, sz),
        cy,
        pm_q4(x, 875, sz),
        cy,
        pm_len_q4(12, sz).max(4),
        Color::rgb(112, 122, 142),
        138,
    );

    // 11 symmetric vibrant Apple-red audio waveform peaks
    const PEAKS: [i64; 11] = [68, 148, 236, 128, 306, 358, 306, 128, 236, 148, 68];
    let bar_hw = pm_len_q4(22, sz).max(7);
    for (i, &amp) in PEAKS.iter().enumerate() {
        let bx = pm_q4(x, 165 + (i as i64) * 67, sz);
        let dy = pm_len_q4(amp, sz);
        if amp >= 230 {
            fb.draw_capsule_seg_aa(
                bx,
                cy - dy,
                bx,
                cy + dy,
                bar_hw + pm_len_q4(16, sz).max(4),
                Color::rgb(255, 59, 48),
                56,
            );
        }
        fb.draw_capsule_seg_grad_aa(
            bx,
            cy - dy,
            bx,
            cy + dy,
            bar_hw,
            Color::rgb(255, 108, 96),
            Color::rgb(228, 28, 38),
            255,
        );
    }

    draw_squircle_specular_overlay(fb, x, y, sz, 88);
}

fn draw_suite_disk_utility(fb: &mut Framebuffer, x: usize, y: usize, sz: usize) {
    fill_squircle_g2_base(
        fb,
        x,
        y,
        sz,
        Color::rgb(232, 238, 246),
        Color::rgb(164, 174, 190),
        true,
        Some(54),
        24,
    );
    if sz < 12 {
        return;
    }

    // 3D aluminum hard-drive platter centered slightly upper-left
    let pcx = pm_q4(x, 465, sz);
    let pcy = pm_q4(y, 465, sz);
    let pr2 = q4_to_half(pm_len_q4(312, sz)).max(5);
    fb.fill_ellipse_aa(
        pcx,
        pcy + pm_len_q4(26, sz),
        pm_len_q4(314, sz),
        pm_len_q4(314, sz),
        Color::rgb(46, 56, 74),
        74,
    );
    fb.draw_circle_shaded_aa(
        q4_to_half(pcx),
        q4_to_half(pcy),
        pr2,
        Color::rgb(252, 254, 255),
        Color::rgb(206, 216, 232),
        Color::rgb(124, 136, 156),
        255,
    );
    // Concentric platter groove + dark titanium precision spindle hub
    fb.draw_arc_aa(
        pcx,
        pcy,
        pm_len_q4(210, sz),
        pm_len_q4(12, sz).max(4),
        (256, 0),
        (256, 0),
        true,
        color::WHITE,
        136,
    );
    fb.draw_circle_shaded_aa(
        q4_to_half(pcx),
        q4_to_half(pcy),
        q4_to_half(pm_len_q4(86, sz)).max(3),
        Color::rgb(112, 124, 144),
        Color::rgb(58, 66, 82),
        Color::rgb(26, 32, 42),
        255,
    );
    fb.fill_ellipse_aa(
        pcx,
        pcy,
        pm_len_q4(28, sz).max(5),
        pm_len_q4(28, sz).max(5),
        Color::rgb(232, 238, 248),
        245,
    );
    // Sleek actuator read/write arm
    fb.fill_triangle_aa(
        (pm_q4(x, 220, sz), pm_q4(y, 765, sz)),
        (pm_q4(x, 315, sz), pm_q4(y, 790, sz)),
        (pm_q4(x, 398, sz), pm_q4(y, 565, sz)),
        Color::rgb(74, 84, 102),
        240,
    );

    // Cobalt-blue stethoscope tubing arc + chrome acoustic chest piece (lower right)
    let tube_hw = pm_len_q4(36, sz).max(8);
    let scx = pm_q4(x, 608, sz);
    let scy = pm_q4(y, 576, sz);
    let sr = pm_len_q4(192, sz);
    fb.draw_arc_aa(
        scx,
        scy + pm_len_q4(14, sz),
        sr,
        tube_hw,
        (230, -110),
        (-128, 222),
        false,
        Color::rgb(12, 34, 82),
        84,
    );
    fb.draw_arc_aa(
        scx,
        scy,
        sr,
        tube_hw,
        (230, -110),
        (-128, 222),
        false,
        Color::rgb(22, 112, 245),
        255,
    );
    fb.draw_arc_aa(
        scx,
        scy,
        sr,
        (tube_hw / 3).max(4),
        (230, -110),
        (-128, 222),
        false,
        Color::rgb(122, 198, 255),
        180,
    );
    let dcx = pm_q4(x, 738, sz);
    let dcy = pm_q4(y, 706, sz);
    fb.draw_circle_shaded_aa(
        q4_to_half(dcx),
        q4_to_half(dcy),
        q4_to_half(pm_len_q4(114, sz)).max(4),
        Color::rgb(255, 255, 255),
        Color::rgb(212, 222, 238),
        Color::rgb(112, 126, 148),
        255,
    );
    fb.draw_circle_shaded_aa(
        q4_to_half(dcx),
        q4_to_half(dcy),
        q4_to_half(pm_len_q4(66, sz)).max(3),
        Color::rgb(96, 184, 255),
        Color::rgb(22, 112, 245),
        Color::rgb(14, 62, 178),
        255,
    );

    draw_squircle_specular_overlay_light(fb, x, y, sz, 56);
}

fn draw_suite_time_machine(fb: &mut Framebuffer, x: usize, y: usize, sz: usize) {
    fill_squircle_g2_base(
        fb,
        x,
        y,
        sz,
        Color::rgb(44, 212, 166),
        Color::rgb(12, 134, 120),
        true,
        Some(56),
        26,
    );
    if sz < 12 {
        return;
    }

    let cx = pm_q4(x, 512, sz);
    let cy = pm_q4(y, 500, sz);
    let arc_r = pm_len_q4(318, sz);
    let arc_hw = pm_len_q4(38, sz).max(8);

    // Subtle translucent white clock dial disc
    fb.fill_ellipse_aa(
        cx,
        cy,
        pm_len_q4(248, sz),
        pm_len_q4(248, sz),
        color::WHITE,
        42,
    );

    // Counter-clockwise rewind circular arrow arc (sweeping ~285 deg from 11:00 CW to 8:40)
    fb.draw_arc_aa(
        cx,
        cy + pm_len_q4(14, sz),
        arc_r,
        arc_hw,
        (-128, -222),
        (-244, 78),
        true,
        Color::rgb(6, 72, 66),
        74,
    );
    fb.draw_arc_aa(
        cx,
        cy,
        arc_r,
        arc_hw,
        (-128, -222),
        (-244, 78),
        true,
        color::WHITE,
        255,
    );

    // Bold counter-clockwise rewind arrowhead at upper-left pointing down-left
    fb.fill_triangle_aa(
        (pm_q4(x, 224, sz), pm_q4(y, 340, sz)),
        (pm_q4(x, 428, sz), pm_q4(y, 268, sz)),
        (pm_q4(x, 294, sz), pm_q4(y, 168, sz)),
        color::WHITE,
        255,
    );

    // Crisp clock hands (10:15) + center hub + cardinal dial dots
    let hand_hw = pm_len_q4(26, sz).max(7);
    fb.draw_capsule_seg_aa(
        cx,
        cy,
        cx,
        cy - pm_len_q4(172, sz),
        hand_hw,
        color::WHITE,
        255,
    );
    fb.draw_capsule_seg_aa(
        cx,
        cy,
        cx + pm_len_q4(154, sz),
        cy + pm_len_q4(88, sz),
        hand_hw,
        Color::rgb(228, 255, 246),
        250,
    );
    fb.fill_ellipse_aa(
        cx,
        cy,
        pm_len_q4(44, sz).max(8),
        pm_len_q4(44, sz).max(8),
        color::WHITE,
        255,
    );

    draw_squircle_specular_overlay(fb, x, y, sz, 60);
}

fn draw_suite_screenshot(fb: &mut Framebuffer, x: usize, y: usize, sz: usize) {
    fill_squircle_g2_base(
        fb,
        x,
        y,
        sz,
        Color::rgb(82, 98, 124),
        Color::rgb(34, 44, 64),
        true,
        Some(62),
        24,
    );
    if sz < 12 {
        return;
    }

    // Crisp white dashed viewfinder reticle (4 corner L-brackets + 4 center side dashes)
    let hw = pm_len_q4(22, sz).max(6);
    let x0 = pm_q4(x, 200, sz);
    let x1 = pm_q4(x, 800, sz);
    let y0 = pm_q4(y, 210, sz);
    let y1 = pm_q4(y, 790, sz);
    let arm = pm_len_q4(130, sz);
    let dash = pm_len_q4(68, sz);
    let mx = pm_q4(x, 500, sz);
    let my = pm_q4(y, 500, sz);

    // 4 L-shaped corners
    fb.draw_capsule_seg_aa(x0, y0, x0 + arm, y0, hw, color::WHITE, 245);
    fb.draw_capsule_seg_aa(x0, y0, x0, y0 + arm, hw, color::WHITE, 245);
    fb.draw_capsule_seg_aa(x1, y0, x1 - arm, y0, hw, color::WHITE, 245);
    fb.draw_capsule_seg_aa(x1, y0, x1, y0 + arm, hw, color::WHITE, 245);
    fb.draw_capsule_seg_aa(x0, y1, x0 + arm, y1, hw, color::WHITE, 245);
    fb.draw_capsule_seg_aa(x0, y1, x0, y1 - arm, hw, color::WHITE, 245);
    fb.draw_capsule_seg_aa(x1, y1, x1 - arm, y1, hw, color::WHITE, 245);
    fb.draw_capsule_seg_aa(x1, y1, x1, y1 - arm, hw, color::WHITE, 245);
    // 4 subtle mid-side dashes
    fb.draw_capsule_seg_aa(mx - dash, y0, mx + dash, y0, hw, color::WHITE, 205);
    fb.draw_capsule_seg_aa(mx - dash, y1, mx + dash, y1, hw, color::WHITE, 205);
    fb.draw_capsule_seg_aa(x0, my - dash, x0, my + dash, hw, color::WHITE, 205);
    fb.draw_capsule_seg_aa(x1, my - dash, x1, my + dash, hw, color::WHITE, 205);

    // Central multi-coated camera shutter lens
    let cx2 = q4_to_half(mx);
    let cy2 = q4_to_half(my);
    fb.draw_circle_shaded_aa(
        cx2,
        cy2,
        q4_to_half(pm_len_q4(192, sz)).max(4),
        Color::rgb(212, 224, 242),
        Color::rgb(112, 128, 152),
        Color::rgb(42, 50, 68),
        255,
    );
    fb.draw_circle_shaded_aa(
        cx2,
        cy2,
        q4_to_half(pm_len_q4(142, sz)).max(3),
        Color::rgb(98, 186, 255),
        Color::rgb(32, 92, 196),
        Color::rgb(14, 28, 66),
        255,
    );
    fb.fill_ellipse_aa(
        mx - pm_len_q4(46, sz),
        my - pm_len_q4(46, sz),
        pm_len_q4(42, sz),
        pm_len_q4(26, sz),
        color::WHITE,
        190,
    );
    fb.fill_ellipse_aa(
        pm_q4(x, 690, sz),
        pm_q4(y, 315, sz),
        pm_len_q4(32, sz).max(5),
        pm_len_q4(32, sz).max(5),
        Color::rgb(255, 69, 58),
        238,
    );

    draw_squircle_specular_overlay(fb, x, y, sz, 76);
}

fn draw_suite_airdrop(fb: &mut Framebuffer, x: usize, y: usize, sz: usize) {
    fill_squircle_g2_base(
        fb,
        x,
        y,
        sz,
        Color::rgb(252, 254, 255),
        Color::rgb(220, 234, 248),
        true,
        Some(52),
        20,
    );
    if sz < 12 {
        return;
    }

    let cx = pm_q4(x, 500, sz);
    let cy = pm_q4(y, 526, sz);
    let hw = pm_len_q4(30, sz).max(7);

    // 3 iconic concentric Apple-blue radio wave major arcs (open V-wedge at bottom)
    fb.draw_arc_aa(
        cx,
        cy,
        pm_len_q4(334, sz),
        hw,
        (-170, 192),
        (170, 192),
        true,
        Color::rgb(0, 122, 255),
        245,
    );
    fb.draw_arc_aa(
        cx,
        cy,
        pm_len_q4(232, sz),
        hw,
        (-170, 192),
        (170, 192),
        true,
        Color::rgb(24, 146, 255),
        248,
    );
    fb.draw_arc_aa(
        cx,
        cy,
        pm_len_q4(132, sz),
        hw,
        (-170, 192),
        (170, 192),
        true,
        Color::rgb(52, 170, 255),
        252,
    );

    // Base transmission wedge + central beacon emitter orb
    fb.fill_triangle_aa(
        (cx, cy + pm_len_q4(48, sz)),
        (pm_q4(x, 386, sz), pm_q4(y, 822, sz)),
        (pm_q4(x, 614, sz), pm_q4(y, 822, sz)),
        Color::rgb(10, 132, 255),
        196,
    );
    fb.draw_circle_shaded_aa(
        q4_to_half(cx),
        q4_to_half(cy),
        q4_to_half(pm_len_q4(58, sz)).max(3),
        Color::rgb(138, 212, 255),
        Color::rgb(0, 122, 255),
        Color::rgb(0, 78, 196),
        255,
    );

    draw_squircle_specular_overlay_light(fb, x, y, sz, 52);
}

fn draw_suite_emoji(fb: &mut Framebuffer, x: usize, y: usize, sz: usize) {
    let cx = pm_q4(x, 500, sz);
    let cy = pm_q4(y, 500, sz);
    let cx2 = q4_to_half(cx);
    let cy2 = q4_to_half(cy);
    let r2 = q4_to_half(pm_len_q4(442, sz)).max(4);

    // Subtle grounded contact shadow beneath golden face
    fb.fill_ellipse_aa(
        cx,
        pm_q4(y, 906, sz),
        pm_len_q4(320, sz),
        pm_len_q4(68, sz),
        Color::rgb(0, 0, 0),
        68,
    );
    // Warm golden 3D shaded gradient circle face
    fb.draw_circle_shaded_aa(
        cx2,
        cy2,
        r2,
        Color::rgb(255, 248, 156),
        Color::rgb(255, 206, 36),
        Color::rgb(236, 144, 8),
        255,
    );
    fb.draw_ring_aa(cx2, cy2, r2, r2.saturating_sub(2).max(1), Color::rgb(212, 124, 6), 110);

    if sz < 12 {
        return;
    }

    // Glossy upper glass dome specular highlight
    fb.fill_ellipse_aa(
        cx,
        pm_q4(y, 268, sz),
        pm_len_q4(258, sz),
        pm_len_q4(122, sz),
        color::WHITE,
        108,
    );
    // Warm rosy cheeks
    fb.fill_ellipse_aa(
        pm_q4(x, 272, sz),
        pm_q4(y, 586, sz),
        pm_len_q4(76, sz),
        pm_len_q4(48, sz),
        Color::rgb(255, 112, 86),
        84,
    );
    fb.fill_ellipse_aa(
        pm_q4(x, 728, sz),
        pm_q4(y, 586, sz),
        pm_len_q4(76, sz),
        pm_len_q4(48, sz),
        Color::rgb(255, 112, 86),
        84,
    );
    // Expressive dark espresso eyes + tiny bright catchlights
    let eye_rx = pm_len_q4(54, sz).max(8);
    let eye_ry = pm_len_q4(72, sz).max(10);
    let lx = pm_q4(x, 366, sz);
    let rx = pm_q4(x, 634, sz);
    let ey = pm_q4(y, 422, sz);
    let eye_col = Color::rgb(68, 40, 14);
    fb.fill_ellipse_aa(lx, ey, eye_rx, eye_ry, eye_col, 255);
    fb.fill_ellipse_aa(rx, ey, eye_rx, eye_ry, eye_col, 255);
    let gl_r = pm_len_q4(18, sz).max(4);
    fb.fill_ellipse_aa(lx - pm_len_q4(16, sz), ey - pm_len_q4(22, sz), gl_r, gl_r, color::WHITE, 210);
    fb.fill_ellipse_aa(rx - pm_len_q4(16, sz), ey - pm_len_q4(22, sz), gl_r, gl_r, color::WHITE, 210);

    // Expressive curved smile arc across lower face
    fb.draw_arc_aa(
        cx,
        pm_q4(y, 520, sz),
        pm_len_q4(214, sz),
        pm_len_q4(32, sz).max(7),
        (196, 164),
        (-196, 164),
        false,
        eye_col,
        252,
    );
}

/// Renders crisp SDF Apple-grade icon for v74 extended suite & system overlays:
/// `0=Mail, 1=Contacts, 2=Weather, 3=Maps, 4=Photos, 5=Preview, 6=VoiceMemos,
///  7=DiskUtil, 8=TimeMachine, 9=Screenshot, 10=AirDrop, 11=Emoji`.
#[allow(dead_code)]
pub fn draw_suite_icon_aa(fb: &mut Framebuffer, x: usize, y: usize, sz: usize, kind: u8) {
    if sz < 8 {
        return;
    }
    match kind {
        0 => draw_suite_mail(fb, x, y, sz),
        1 => draw_suite_contacts(fb, x, y, sz),
        2 => draw_suite_weather(fb, x, y, sz),
        3 => draw_suite_maps(fb, x, y, sz),
        4 => draw_suite_photos(fb, x, y, sz),
        5 => draw_suite_preview(fb, x, y, sz),
        6 => draw_suite_voice_memos(fb, x, y, sz),
        7 => draw_suite_disk_utility(fb, x, y, sz),
        8 => draw_suite_time_machine(fb, x, y, sz),
        9 => draw_suite_screenshot(fb, x, y, sz),
        10 => draw_suite_airdrop(fb, x, y, sz),
        11 => draw_suite_emoji(fb, x, y, sz),
        _ => draw_suite_mail(fb, x, y, sz),
    }
}

// ============================================================================
// v90.0.0 Unified Apple SF Symbols API (`SfSymbolKind` + `draw_sf_symbol`)
// ============================================================================

/// Unified system SF Symbol catalog for macOS Sequoia / iOS 18 UI surfaces
/// (`desktop.rs`, `player.rs`, `browser.rs`, `kiosk.rs`, Control Center, toolbars).
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SfSymbolKind {
    AirPlay,
    SpeakerWave,
    LockShield,
    CubeTransparent,
    ArrowRefresh,
    CpuChip,
    ClockDial,
    NetworkNodes,
    AntennaWaves,
    HeartEcg,
    GridLaunchpad,
    Padlock,
    Globe,
    Bell,
    Keyboard,
    HomeOutline,
    StarOutline,
    Sliders,
    Checkmark,
    SunMax,
    ContrastHalf,
    Sparkles,
}

/// Helper: renders a concave 4-point Apple SF `sparkles` star centered at `(cx_q4, cy_q4)`
/// with outer point radius `r_q4` using pure-integer quadrant-folded circle subtraction SDF.
fn draw_four_point_star_sdf_aa(
    fb: &mut Framebuffer,
    cx_q4: i64,
    cy_q4: i64,
    r_q4: i64,
    col: Color,
    alpha: u8,
) {
    if r_q4 <= 4 || alpha == 0 {
        return;
    }
    let fb_w = fb.width();
    let fb_h = fb.height();
    if fb_w == 0 || fb_h == 0 {
        return;
    }
    let reach = r_q4 + 20;
    let min_x = ((cx_q4 - reach).div_euclid(16)).max(0) as usize;
    let max_x = (((cx_q4 + reach).div_euclid(16) + 1).max(0) as usize).min(fb_w);
    let min_y = ((cy_q4 - reach).div_euclid(16)).max(0) as usize;
    let max_y = (((cy_q4 + reach).div_euclid(16) + 1).max(0) as usize).min(fb_h);
    let pinch = (r_q4 * 12 / 100).max(5);
    let cut_r = (r_q4 - pinch).max(4);

    for py in min_y..max_y {
        let ay = ((py as i64) * 16 + 8 - cy_q4).abs();
        let dy = ay - r_q4;
        let dy2 = dy * dy;
        for px in min_x..max_x {
            let ax = ((px as i64) * 16 + 8 - cx_q4).abs();
            let d_box = (ax - r_q4).max(ay - r_q4);
            if d_box > 16 {
                continue;
            }
            let dx = ax - r_q4;
            let d_circ = fb::isqrt_u64((dx * dx + dy2) as u64) as i64 - cut_r;
            let sd = d_box.max(-d_circ);
            let cov = squircle_cov_q4(sd);
            let eff = mul_alpha(cov, alpha);
            if eff > 0 {
                fb.blend_pixel(px, py, col, eff);
            }
        }
    }
}

/// Renders a crisp pure-integer analytical SDF Apple SF Symbol cleanly centered inside
/// `(x, y, size, size)` across `10px..=48px` with consistent optical stroke weight.
#[allow(dead_code)]
pub fn draw_sf_symbol(
    fb: &mut Framebuffer,
    x: usize,
    y: usize,
    size: usize,
    kind: SfSymbolKind,
    col: Color,
) {
    let sz = size.max(10);
    // Consistent optical stroke half-width (~3/4 px at 14px, scaling cleanly up to 48px)
    let hw = pm_len_q4(48, sz).clamp(8, 28);
    let thin_hw = pm_len_q4(36, sz).clamp(7, 20);
    let cx = pm_q4(x, 500, sz);
    let cy = pm_q4(y, 500, sz);

    match kind {
        SfSymbolKind::AirPlay => {
            // Wide single-pass SDF rounded screen rectangle with cleanly broken bottom edge
            // + distinct centered solid upward triangle below
            let fb_w = fb.width();
            let fb_h = fb.height();
            if fb_w == 0 || fb_h == 0 {
                return;
            }
            let x0 = pm_q4(x, 85, sz);
            let x1 = pm_q4(x, 915, sz);
            let y0 = pm_q4(y, 140, sz);
            let y1 = pm_q4(y, 655, sz);
            let rcx = (x0 + x1) / 2;
            let rcy = (y0 + y1) / 2;
            let rhx = (x1 - x0) / 2;
            let rhy = (y1 - y0) / 2;
            let rcr = pm_len_q4(88, sz).clamp(12, rhy / 2);
            let ihx = (rhx - rcr).max(4);
            let ihy = (rhy - rcr).max(4);
            let scr_hw = pm_len_q4(48, sz).clamp(9, 26);
            let gap_half = pm_len_q4(225, sz);
            let stub_l = rcx - gap_half;
            let stub_r = rcx + gap_half;

            let min_x = x.min(fb_w);
            let max_x = x.saturating_add(sz).min(fb_w);
            let min_y = y.min(fb_h);
            let max_y = y.saturating_add(sz).min(fb_h);
            for py in min_y..max_y {
                let qy = (py as i64) * 16 + 8;
                let ady = (qy - rcy).abs();
                let bdy = ady - ihy;
                let dy_bot = qy - y1;
                let dy_bot2 = dy_bot * dy_bot;
                for px in min_x..max_x {
                    let qx = (px as i64) * 16 + 8;
                    let adx = (qx - rcx).abs();
                    let sd = if qy > rcy && adx < gap_half {
                        let dxl = qx - stub_l;
                        let dxr = qx - stub_r;
                        let d2 = ((dxl * dxl + dy_bot2) as u64).min((dxr * dxr + dy_bot2) as u64);
                        fb::isqrt_u64(d2) as i64 - scr_hw
                    } else {
                        let bdx = adx - ihx;
                        let d_box = if bdx > 0 && bdy > 0 {
                            fb::isqrt_u64((bdx * bdx + bdy * bdy) as u64) as i64 - rcr
                        } else {
                            bdx.max(bdy) - rcr
                        };
                        d_box.abs() - scr_hw
                    };
                    let cov = squircle_cov_q4(sd);
                    if cov > 0 {
                        fb.blend_pixel(px, py, col, mul_alpha(cov, 248));
                    }
                }
            }
            fb.fill_triangle_aa(
                (cx, pm_q4(y, 580, sz)),
                (pm_q4(x, 285, sz), pm_q4(y, 885, sz)),
                (pm_q4(x, 715, sz), pm_q4(y, 885, sz)),
                col,
                255,
            );
        }
        SfSymbolKind::SpeakerWave => {
            // Speaker cabinet + flared horn cone on left + 2 concentric sound arcs on right
            let d_l = pm_q4(x, 130, sz);
            let d_r = pm_q4(x, 280, sz);
            let h_r = pm_q4(x, 470, sz);
            fb.fill_quad_aa(
                [
                    (d_l, pm_q4(y, 395, sz)),
                    (d_r, pm_q4(y, 395, sz)),
                    (d_r, pm_q4(y, 605, sz)),
                    (d_l, pm_q4(y, 605, sz)),
                ],
                col,
                col,
                248,
            );
            fb.fill_quad_aa(
                [
                    (d_r, pm_q4(y, 395, sz)),
                    (h_r, pm_q4(y, 240, sz)),
                    (h_r, pm_q4(y, 760, sz)),
                    (d_r, pm_q4(y, 605, sz)),
                ],
                col,
                col,
                250,
            );
            let wave_cx = pm_q4(x, 495, sz);
            fb.draw_arc_aa(
                wave_cx,
                cy,
                pm_len_q4(175, sz),
                hw,
                (181, -181),
                (181, 181),
                false,
                col,
                242,
            );
            fb.draw_arc_aa(
                wave_cx,
                cy,
                pm_len_q4(330, sz),
                hw,
                (181, -181),
                (181, 181),
                false,
                col,
                238,
            );
        }
        SfSymbolKind::LockShield => {
            // Apple security shield silhouette + centered miniature lock emblem
            let top = (cx, pm_q4(y, 120, sz));
            let tl = (pm_q4(x, 190, sz), pm_q4(y, 245, sz));
            let tr = (pm_q4(x, 810, sz), pm_q4(y, 245, sz));
            let ml = (pm_q4(x, 190, sz), pm_q4(y, 495, sz));
            let mr = (pm_q4(x, 810, sz), pm_q4(y, 495, sz));
            let bot = (cx, pm_q4(y, 880, sz));
            fb.draw_capsule_seg_aa(top.0, top.1, tl.0, tl.1, hw, col, 246);
            fb.draw_capsule_seg_aa(top.0, top.1, tr.0, tr.1, hw, col, 246);
            fb.draw_capsule_seg_aa(tl.0, tl.1, ml.0, ml.1, hw, col, 246);
            fb.draw_capsule_seg_aa(tr.0, tr.1, mr.0, mr.1, hw, col, 246);
            fb.draw_quad_bezier_aa(ml, (pm_q4(x, 210, sz), pm_q4(y, 735, sz)), bot, hw, col, 246);
            fb.draw_quad_bezier_aa(mr, (pm_q4(x, 790, sz), pm_q4(y, 735, sz)), bot, hw, col, 246);
            // Miniature lock shackle + body centered inside shield
            let sh_r = pm_len_q4(84, sz).max(10);
            let sh_y = pm_q4(y, 440, sz);
            fb.draw_arc_aa(cx, sh_y, sh_r, thin_hw, (-256, 0), (256, 0), false, col, 242);
            fb.draw_capsule_seg_aa(cx - sh_r, sh_y, cx - sh_r, pm_q4(y, 500, sz), thin_hw, col, 242);
            fb.draw_capsule_seg_aa(cx + sh_r, sh_y, cx + sh_r, pm_q4(y, 500, sz), thin_hw, col, 242);
            let lb_x = x + (sz * 37) / 100;
            let lb_y = y + (sz * 49) / 100;
            let lb_w = ((sz * 26) / 100).max(4);
            let lb_h = ((sz * 19) / 100).max(3);
            fb.fill_rounded_rect_alpha(lb_x, lb_y, lb_w, lb_h, (lb_h / 3).max(1), col, 248);
        }
        SfSymbolKind::CubeTransparent => {
            // Isometric wireframe 3D cube (outer hexagon + front Y + translucent rear Y)
            let p_top = (cx, pm_q4(y, 120, sz));
            let p_tr = (pm_q4(x, 830, sz), pm_q4(y, 310, sz));
            let p_br = (pm_q4(x, 830, sz), pm_q4(y, 690, sz));
            let p_bot = (cx, pm_q4(y, 880, sz));
            let p_bl = (pm_q4(x, 170, sz), pm_q4(y, 690, sz));
            let p_tl = (pm_q4(x, 170, sz), pm_q4(y, 310, sz));
            // Subtle rear internal depth axes
            fb.draw_capsule_seg_aa(p_top.0, p_top.1, cx, cy, thin_hw, col, 94);
            fb.draw_capsule_seg_aa(cx, cy, p_bl.0, p_bl.1, thin_hw, col, 94);
            fb.draw_capsule_seg_aa(cx, cy, p_br.0, p_br.1, thin_hw, col, 94);
            // Outer hexagon perimeter
            let ring = [p_top, p_tr, p_br, p_bot, p_bl, p_tl, p_top];
            for e in ring.windows(2) {
                fb.draw_capsule_seg_aa(e[0].0, e[0].1, e[1].0, e[1].1, hw, col, 246);
            }
            // Front interior cube ridges meeting at center vertex
            fb.draw_capsule_seg_aa(p_tl.0, p_tl.1, cx, cy, hw, col, 238);
            fb.draw_capsule_seg_aa(p_tr.0, p_tr.1, cx, cy, hw, col, 238);
            fb.draw_capsule_seg_aa(cx, cy, p_bot.0, p_bot.1, hw, col, 238);
        }
        SfSymbolKind::ArrowRefresh => {
            // Crisp 270-degree clockwise circular arc ending at upper-right (~42 deg above
            // horizontal) + bold sharp filled triangular arrowhead (~38% of size) tangent CW
            let acx = pm_q4(x, 465, sz);
            let acy = pm_q4(y, 525, sz);
            let r_arc = pm_len_q4(330, sz);
            let arc_hw = pm_len_q4(56, sz).clamp(10, 30);
            // Sweep CW from +44 deg (lower-right) through bottom/left/top to -48 deg (into head)
            fb.draw_arc_aa(
                acx,
                acy,
                r_arc,
                arc_hw,
                (184, 178),
                (172, -190),
                true,
                col,
                252,
            );
            // Bold sharp filled triangular arrowhead pointing clockwise along tangent at upper-right
            let tip = (pm_q4(x, 885, sz), pm_q4(y, 515, sz));
            let w_out = (pm_q4(x, 890, sz), pm_q4(y, 155, sz));
            let w_in = (pm_q4(x, 555, sz), pm_q4(y, 445, sz));
            fb.fill_triangle_aa(tip, w_out, w_in, col, 255);
        }
        SfSymbolKind::CpuChip => {
            // Rounded square IC package + inner silicon die + 3 symmetric pins per side
            let o_x = x + (sz * 24) / 100;
            let o_y = y + (sz * 24) / 100;
            let o_s = sz.saturating_sub((sz * 48) / 100).max(5);
            let o_r = (o_s / 5).max(2);
            fb.draw_rounded_rect_outline_alpha(o_x, o_y, o_s, o_s, o_r, col, 246);
            let i_x = x + (sz * 37) / 100;
            let i_y = y + (sz * 37) / 100;
            let i_s = sz.saturating_sub((sz * 74) / 100).max(3);
            fb.fill_rounded_rect_alpha(i_x, i_y, i_s, i_s, (i_s / 4).max(1), col, 82);
            fb.draw_rounded_rect_outline_alpha(i_x, i_y, i_s, i_s, (i_s / 4).max(1), col, 232);
            for &pos in &[350i64, 500, 650] {
                let p_x = pm_q4(x, pos, sz);
                let p_y = pm_q4(y, pos, sz);
                // Top & bottom pins
                fb.draw_capsule_seg_aa(p_x, pm_q4(y, 115, sz), p_x, pm_q4(y, 235, sz), thin_hw, col, 242);
                fb.draw_capsule_seg_aa(p_x, pm_q4(y, 765, sz), p_x, pm_q4(y, 885, sz), thin_hw, col, 242);
                // Left & right pins
                fb.draw_capsule_seg_aa(pm_q4(x, 115, sz), p_y, pm_q4(x, 235, sz), p_y, thin_hw, col, 242);
                fb.draw_capsule_seg_aa(pm_q4(x, 765, sz), p_y, pm_q4(x, 885, sz), p_y, thin_hw, col, 242);
            }
        }
        SfSymbolKind::ClockDial => {
            // Crisp circular clock ring + 12:00 minute hand & 4:00 hour hand + center dot
            fb.draw_arc_aa(cx, cy, pm_len_q4(385, sz), hw, (256, 0), (256, 0), true, col, 248);
            fb.draw_capsule_seg_aa(cx, cy, cx, pm_q4(y, 245, sz), hw, col, 250);
            fb.draw_capsule_seg_aa(cx, cy, pm_q4(x, 685, sz), pm_q4(y, 600, sz), hw, col, 250);
            fb.fill_ellipse_aa(cx, cy, (hw * 135) / 100, (hw * 135) / 100, col, 252);
        }
        SfSymbolKind::NetworkNodes => {
            // 3 symmetric circular hub nodes connected cleanly in an equilateral triangle
            let n0 = (cx, pm_q4(y, 225, sz));
            let n1 = (pm_q4(x, 225, sz), pm_q4(y, 755, sz));
            let n2 = (pm_q4(x, 775, sz), pm_q4(y, 755, sz));
            let nr = pm_len_q4(104, sz).max(12);
            // Connecting links trimmed cleanly at node perimeters
            let draw_trimmed = |fb_ref: &mut Framebuffer, a: (i64, i64), b: (i64, i64)| {
                let dx = b.0 - a.0;
                let dy = b.1 - a.1;
                let len = fb::isqrt_u64((dx * dx + dy * dy) as u64).max(1) as i64;
                let trim = nr + thin_hw / 2;
                if len > trim * 2 {
                    let sx = a.0 + (dx * trim) / len;
                    let sy = a.1 + (dy * trim) / len;
                    let ex = b.0 - (dx * trim) / len;
                    let ey = b.1 - (dy * trim) / len;
                    fb_ref.draw_capsule_seg_aa(sx, sy, ex, ey, thin_hw, col, 232);
                }
            };
            draw_trimmed(fb, n0, n1);
            draw_trimmed(fb, n0, n2);
            draw_trimmed(fb, n1, n2);
            for &(nx, ny) in &[n0, n1, n2] {
                fb.fill_ellipse_aa(nx, ny, nr - thin_hw / 2, nr - thin_hw / 2, col, 72);
                fb.draw_arc_aa(nx, ny, nr, thin_hw, (256, 0), (256, 0), true, col, 248);
            }
        }
        SfSymbolKind::AntennaWaves => {
            // Central radio mast + emitter orb + 2 symmetric left/right broadcast wave pairs
            let em_y = pm_q4(y, 415, sz);
            fb.draw_capsule_seg_aa(cx, em_y + pm_len_q4(48, sz), cx, pm_q4(y, 865, sz), hw, col, 248);
            fb.draw_capsule_seg_aa(
                pm_q4(x, 385, sz),
                pm_q4(y, 865, sz),
                pm_q4(x, 615, sz),
                pm_q4(y, 865, sz),
                thin_hw,
                col,
                238,
            );
            fb.fill_ellipse_aa(cx, em_y, pm_len_q4(68, sz).max(10), pm_len_q4(68, sz).max(10), col, 252);
            for &r_pm in &[190i64, 335] {
                let rad = pm_len_q4(r_pm, sz);
                fb.draw_arc_aa(cx, em_y, rad, thin_hw, (181, -181), (181, 181), false, col, 242);
                fb.draw_arc_aa(cx, em_y, rad, thin_hw, (-181, 181), (-181, -181), false, col, 242);
            }
        }
        SfSymbolKind::HeartEcg => {
            // Symmetrical Apple heart outline (twin lobes meeting cleanly at center cleft) + ECG
            let lobe_r = pm_len_q4(155, sz).max(16);
            let ly = pm_q4(y, 355, sz);
            let lx = pm_q4(x, 345, sz);
            let rx = pm_q4(x, 655, sz);
            let bot = (cx, pm_q4(y, 845, sz));
            fb.draw_arc_aa(lx, ly, lobe_r, hw, (-210, 147), (256, 0), true, col, 244);
            fb.draw_arc_aa(rx, ly, lobe_r, hw, (-256, 0), (210, 147), true, col, 244);
            fb.draw_quad_bezier_aa(
                (lx - pm_len_q4(127, sz), ly + pm_len_q4(89, sz)),
                (pm_q4(x, 265, sz), pm_q4(y, 675, sz)),
                bot,
                hw,
                col,
                244,
            );
            fb.draw_quad_bezier_aa(
                (rx + pm_len_q4(127, sz), ly + pm_len_q4(89, sz)),
                (pm_q4(x, 735, sz), pm_q4(y, 675, sz)),
                bot,
                hw,
                col,
                244,
            );
            let ecg: [(i64, i64); 7] = [
                (pm_q4(x, 185, sz), pm_q4(y, 515, sz)),
                (pm_q4(x, 355, sz), pm_q4(y, 515, sz)),
                (pm_q4(x, 430, sz), pm_q4(y, 385, sz)),
                (pm_q4(x, 515, sz), pm_q4(y, 645, sz)),
                (pm_q4(x, 585, sz), pm_q4(y, 470, sz)),
                (pm_q4(x, 645, sz), pm_q4(y, 515, sz)),
                (pm_q4(x, 815, sz), pm_q4(y, 515, sz)),
            ];
            draw_polyline_glow_sdf_aa(fb, &ecg, thin_hw, col, 250);
        }
        SfSymbolKind::GridLaunchpad => {
            // 3x3 symmetrical grid of 9 crisp Q4 analytical SDF rounded-square Launchpad tiles
            let fb_w = fb.width();
            let fb_h = fb.height();
            if fb_w == 0 || fb_h == 0 {
                return;
            }
            let half_t = pm_len_q4(96, sz).max(12);
            let cr = pm_len_q4(32, sz).clamp(4, half_t - 2);
            let inner = (half_t - cr).max(2);
            let centers: [i64; 3] = [215, 500, 785];
            let min_x = x.min(fb_w);
            let max_x = x.saturating_add(sz).min(fb_w);
            let min_y = y.min(fb_h);
            let max_y = y.saturating_add(sz).min(fb_h);

            for &ry_pm in &centers {
                let tcy = pm_q4(y, ry_pm, sz);
                for &rx_pm in &centers {
                    let tcx = pm_q4(x, rx_pm, sz);
                    let reach = half_t + 16;
                    let x0 = ((tcx - reach).div_euclid(16)).max(min_x as i64) as usize;
                    let x1 = (((tcx + reach).div_euclid(16) + 1).min(max_x as i64)).max(0) as usize;
                    let y0 = ((tcy - reach).div_euclid(16)).max(min_y as i64) as usize;
                    let y1 = (((tcy + reach).div_euclid(16) + 1).min(max_y as i64)).max(0) as usize;
                    for py in y0..y1 {
                        let bdy = ((py as i64) * 16 + 8 - tcy).abs() - inner;
                        for px in x0..x1 {
                            let bdx = ((px as i64) * 16 + 8 - tcx).abs() - inner;
                            let sd = if bdx > 0 && bdy > 0 {
                                fb::isqrt_u64((bdx * bdx + bdy * bdy) as u64) as i64 - cr
                            } else {
                                bdx.max(bdy) - cr
                            };
                            let cov = squircle_cov_q4(sd);
                            if cov > 0 {
                                fb.blend_pixel(px, py, col, mul_alpha(cov, 248));
                            }
                        }
                    }
                }
            }
        }
        SfSymbolKind::Padlock => {
            draw_lock_icon_aa(fb, x, y, sz, col);
        }
        SfSymbolKind::Globe => {
            // Smooth circular globe ring + equator + single-pass analytical SDF elliptical
            // meridian arcs (clean & airy at 12..16px; full latitudes + central meridian at >= 22px)
            let r = pm_len_q4(390, sz);
            let ring_hw = pm_len_q4(50, sz).clamp(9, 28);
            let mer_hw = pm_len_q4(38, sz).clamp(8, 22);
            fb.draw_arc_aa(cx, cy, r, ring_hw, (256, 0), (256, 0), true, col, 250);
            fb.draw_capsule_seg_aa(
                cx - r + ring_hw / 2,
                cy,
                cx + r - ring_hw / 2,
                cy,
                mer_hw,
                col,
                232,
            );

            // Smooth gradient-normalized elliptical longitude meridian loop `(rx = 192, ry = r)`
            let fb_w = fb.width();
            let fb_h = fb.height();
            let m_rx = pm_len_q4(192, sz).max(20);
            let m_ry = r.max(24);
            let inv_rx = 65_536i64 / m_rx;
            let inv_ry = 65_536i64 / m_ry;
            let reach_x = m_rx + mer_hw + 16;
            let reach_y = m_ry + mer_hw + 16;
            let min_x = ((cx - reach_x).div_euclid(16)).max(0) as usize;
            let max_x = (((cx + reach_x).div_euclid(16) + 1).max(0) as usize).min(fb_w);
            let min_y = ((cy - reach_y).div_euclid(16)).max(0) as usize;
            let max_y = (((cy + reach_y).div_euclid(16) + 1).max(0) as usize).min(fb_h);
            for py in min_y..max_y {
                let dy = (py as i64) * 16 + 8 - cy;
                let ey = (dy * 4096) / m_ry;
                let ey2 = ey * ey;
                let gy = (ey * inv_ry) >> 12;
                let gy2 = gy * gy;
                for px in min_x..max_x {
                    let dx = (px as i64) * 16 + 8 - cx;
                    let ex = (dx * 4096) / m_rx;
                    let nr = fb::isqrt_u64((ex * ex + ey2) as u64) as i64;
                    let gx = (ex * inv_rx) >> 12;
                    let grad_q12 = fb::isqrt_u64((gx * gx + gy2) as u64).max(1) as i64;
                    let d_ell = if nr <= 16 {
                        -m_rx
                    } else {
                        ((nr - 4096) * 16) / grad_q12
                    };
                    let cov = squircle_cov_q4(d_ell.abs() - mer_hw);
                    if cov > 0 {
                        fb.blend_pixel(px, py, col, mul_alpha(cov, 236));
                    }
                }
            }

            if sz >= 22 {
                let lat_dy = pm_len_q4(192, sz);
                let lat_hw = pm_len_q4(332, sz);
                fb.draw_capsule_seg_aa(cx - lat_hw, cy - lat_dy, cx + lat_hw, cy - lat_dy, mer_hw, col, 206);
                fb.draw_capsule_seg_aa(cx - lat_hw, cy + lat_dy, cx + lat_hw, cy + lat_dy, mer_hw, col, 206);
                fb.draw_capsule_seg_aa(cx, cy - r + ring_hw / 2, cx, cy + r - ring_hw / 2, mer_hw, col, 212);
            }
        }
        SfSymbolKind::Bell => {
            // Crisp Apple notification bell tuned for 10..14px clarity & 28..48px poise:
            // rounded crown nub, domed body, flared skirt, wide brim, and separated clapper ball
            let bell_hw = pm_len_q4(54, sz).clamp(9, 28);
            let dome_r = pm_len_q4(212, sz);
            let dome_y = pm_q4(y, 400, sz);
            let brim_y = pm_q4(y, 712, sz);

            // Subtle translucent interior body tint at small sizes so silhouette reads instantly
            fb.fill_ellipse_aa(cx, dome_y + pm_len_q4(48, sz), (dome_r * 92) / 100, (dome_r * 98) / 100, col, 64);
            fb.fill_quad_aa(
                [
                    (cx - dome_r, dome_y + pm_len_q4(16, sz)),
                    (cx + dome_r, dome_y + pm_len_q4(16, sz)),
                    (pm_q4(x, 810, sz), brim_y),
                    (pm_q4(x, 190, sz), brim_y),
                ],
                col,
                col,
                64,
            );

            // Top handle nub, domed crown, symmetric flared skirt, crisp brim & distinct clapper
            fb.fill_ellipse_aa(cx, pm_q4(y, 152, sz), bell_hw, bell_hw, col, 250);
            fb.draw_arc_aa(cx, dome_y, dome_r, bell_hw, (-256, 0), (256, 0), false, col, 252);
            fb.draw_quad_bezier_aa(
                (cx - dome_r, dome_y),
                (pm_q4(x, 268, sz), pm_q4(y, 608, sz)),
                (pm_q4(x, 174, sz), brim_y),
                bell_hw,
                col,
                252,
            );
            fb.draw_quad_bezier_aa(
                (cx + dome_r, dome_y),
                (pm_q4(x, 732, sz), pm_q4(y, 608, sz)),
                (pm_q4(x, 826, sz), brim_y),
                bell_hw,
                col,
                252,
            );
            fb.draw_capsule_seg_aa(pm_q4(x, 168, sz), brim_y, pm_q4(x, 832, sz), brim_y, bell_hw, col, 254);
            let clap_r = pm_len_q4(76, sz).max(12);
            fb.fill_ellipse_aa(cx, pm_q4(y, 845, sz), clap_r, (clap_r * 86) / 100, col, 252);
        }
        SfSymbolKind::Keyboard => {
            // Scaled rounded keyboard frame + two crisp key rows + centered spacebar
            let kx = x + (sz * 10) / 100;
            let ky = y + (sz * 24) / 100;
            let kw = sz.saturating_sub((sz * 20) / 100).max(8);
            let kh = ((sz * 52) / 100).max(6);
            let kr = (sz / 10).max(2);
            fb.fill_rounded_rect_alpha(kx + 1, ky + 1, kw.saturating_sub(2), kh.saturating_sub(2), kr, col, 24);
            fb.draw_rounded_rect_outline_alpha(kx, ky, kw, kh, kr, col, 246);
            let dot_r = pm_len_q4(32, sz).clamp(7, 16);
            let r1_y = pm_q4(y, 395, sz);
            for i in 0..5i64 {
                fb.fill_ellipse_aa(pm_q4(x, 240 + i * 130, sz), r1_y, dot_r, dot_r, col, 232);
            }
            let r2_y = pm_q4(y, 515, sz);
            for i in 0..4i64 {
                fb.fill_ellipse_aa(pm_q4(x, 305 + i * 130, sz), r2_y, dot_r, dot_r, col, 232);
            }
            let sp_y = pm_q4(y, 635, sz);
            fb.draw_capsule_seg_aa(pm_q4(x, 315, sz), sp_y, pm_q4(x, 685, sz), sp_y, thin_hw, col, 244);
        }
        SfSymbolKind::HomeOutline => {
            // Hollow Apple `house` SF Symbol: peaked gabled roof + U walls + neat doorway
            let peak = (cx, pm_q4(y, 170, sz));
            let el = (pm_q4(x, 140, sz), pm_q4(y, 485, sz));
            let er = (pm_q4(x, 860, sz), pm_q4(y, 485, sz));
            fb.draw_capsule_seg_aa(el.0, el.1, peak.0, peak.1, hw, col, 250);
            fb.draw_capsule_seg_aa(peak.0, peak.1, er.0, er.1, hw, col, 250);
            let wl = pm_q4(x, 245, sz);
            let wr = pm_q4(x, 755, sz);
            let wt = pm_q4(y, 415, sz);
            let wb = pm_q4(y, 835, sz);
            fb.draw_capsule_seg_aa(wl, wt, wl, wb, hw, col, 248);
            fb.draw_capsule_seg_aa(wr, wt, wr, wb, hw, col, 248);
            fb.draw_capsule_seg_aa(wl, wb, wr, wb, hw, col, 248);
            // Clean central doorway frame
            let dl = pm_q4(x, 425, sz);
            let dr = pm_q4(x, 575, sz);
            let dt = pm_q4(y, 595, sz);
            fb.draw_capsule_seg_aa(dl, wb, dl, dt, thin_hw, col, 236);
            fb.draw_capsule_seg_aa(dl, dt, dr, dt, thin_hw, col, 236);
            fb.draw_capsule_seg_aa(dr, dt, dr, wb, thin_hw, col, 236);
        }
        SfSymbolKind::StarOutline => {
            // Crisp high-clarity 5-pointed geometric star outline (exact alignment with filled
            // bookmark star, crisp 1px AA coverage band & boosted stroke opacity)
            let fb_w = fb.width();
            let fb_h = fb.height();
            if fb_w == 0 || fb_h == 0 {
                return;
            }
            let scy = pm_q4(y, 515, sz);
            let r_out = pm_len_q4(395, sz);
            let r_in = pm_len_q4(165, sz);
            let star_hw = pm_len_q4(58, sz).clamp(10, 32);
            let mut pts = [(0i64, 0i64); 11];
            for i in 0..10usize {
                let deg = -90 + (i as i32) * 36;
                let r = if i % 2 == 0 { r_out } else { r_in };
                pts[i] = (
                    cx + ((r * cos_q14(deg)) >> 14),
                    scy + ((r * sin_q14(deg)) >> 14),
                );
            }
            pts[10] = pts[0];
            let min_x = x.min(fb_w);
            let max_x = x.saturating_add(sz).min(fb_w);
            let min_y = y.min(fb_h);
            let max_y = y.saturating_add(sz).min(fb_h);
            for py in min_y..max_y {
                let qy = (py as i64) * 16 + 8;
                for px in min_x..max_x {
                    let qx = (px as i64) * 16 + 8;
                    let mut min_d2 = u64::MAX;
                    for seg in pts.windows(2) {
                        let d2 = point_seg_dist2_q4(qx, qy, seg[0].0, seg[0].1, seg[1].0, seg[1].1);
                        if d2 < min_d2 {
                            min_d2 = d2;
                        }
                    }
                    let dist = fb::isqrt_u64(min_d2) as i64;
                    let cov = squircle_cov_q4(dist - star_hw);
                    if cov > 0 {
                        fb.blend_pixel(px, py, col, cov);
                    }
                }
            }
        }
        SfSymbolKind::Sliders => {
            // Crisp Apple 2-bar horizontal sliders with bright prominent circular knobs
            let x0 = pm_q4(x, 120, sz);
            let x1 = pm_q4(x, 880, sz);
            let bar_hw = pm_len_q4(48, sz).clamp(9, 24);
            let knob_r = pm_len_q4(118, sz).max(16);
            let gap = pm_len_q4(24, sz).max(4);
            let rows: [(i64, i64); 2] = [(325, 340), (675, 660)];
            for &(ry_pm, kx_pm) in &rows {
                let ry = pm_q4(y, ry_pm, sz);
                let kx = pm_q4(x, kx_pm, sz);
                if kx - knob_r - gap > x0 {
                    fb.draw_capsule_seg_aa(x0, ry, kx - knob_r - gap, ry, bar_hw, col, 224);
                }
                if kx + knob_r + gap < x1 {
                    fb.draw_capsule_seg_aa(kx + knob_r + gap, ry, x1, ry, bar_hw, col, 224);
                }
                fb.fill_ellipse_aa(kx, ry, knob_r, knob_r, col, 255);
            }
        }
        SfSymbolKind::Checkmark => {
            draw_check_icon_aa(fb, x, y, sz, col);
        }
        SfSymbolKind::SunMax => {
            // Single-pass analytical SDF: clean centered hollow circular ring + 8 evenly-spaced
            // short rounded capsule rays (uniform cardinal/diagonal brightness, never spiky)
            let fb_w = fb.width();
            let fb_h = fb.height();
            if fb_w == 0 || fb_h == 0 {
                return;
            }
            let core_r = pm_len_q4(184, sz).max(20);
            let ring_hw = pm_len_q4(52, sz).clamp(10, 26);
            let r_in = pm_len_q4(324, sz);
            let r_out = pm_len_q4(422, sz);
            let ray_hw = pm_len_q4(52, sz).clamp(10, 24);
            let mut rays = [((0i64, 0i64), (0i64, 0i64)); 8];
            for (idx, slot) in rays.iter_mut().enumerate() {
                let deg = (idx as i32) * 45;
                let ca = cos_q14(deg);
                let sa = sin_q14(deg);
                let x0 = cx + ((r_in * ca + 8192) >> 14);
                let y0 = cy + ((r_in * sa + 8192) >> 14);
                let x1 = cx + ((r_out * ca + 8192) >> 14);
                let y1 = cy + ((r_out * sa + 8192) >> 14);
                *slot = ((x0, y0), (x1, y1));
            }
            let min_x = x.min(fb_w);
            let max_x = x.saturating_add(sz).min(fb_w);
            let min_y = y.min(fb_h);
            let max_y = y.saturating_add(sz).min(fb_h);
            for py in min_y..max_y {
                let qy = (py as i64) * 16 + 8;
                let dy = qy - cy;
                let dy2 = dy * dy;
                for px in min_x..max_x {
                    let qx = (px as i64) * 16 + 8;
                    let dx = qx - cx;
                    let dist_c = fb::isqrt_u64((dx * dx + dy2) as u64) as i64;
                    let mut sd = (dist_c - core_r).abs() - ring_hw;
                    for &((ax, ay), (bx, by)) in &rays {
                        let d_ray = fb::isqrt_u64(point_seg_dist2_q4(qx, qy, ax, ay, bx, by)) as i64 - ray_hw;
                        if d_ray < sd {
                            sd = d_ray;
                        }
                    }
                    let cov = squircle_cov_q4(sd);
                    if cov > 0 {
                        fb.blend_pixel(px, py, col, mul_alpha(cov, 252));
                    }
                }
            }
        }
        SfSymbolKind::ContrastHalf => {
            // Circular ring with exact right half solidly filled (`circle.righthalf.filled`)
            let rad = pm_len_q4(378, sz).max(24);
            fb.draw_arc_aa(cx, cy, rad, hw, (256, 0), (256, 0), true, col, 248);
            let fill_r = rad.saturating_sub(hw / 3);
            let fb_w = fb.width();
            let fb_h = fb.height();
            let min_x = (cx.div_euclid(16)).max(0) as usize;
            let max_x = (((cx + fill_r + 20).div_euclid(16) + 1).max(0) as usize).min(fb_w);
            let min_y = ((cy - fill_r - 20).div_euclid(16)).max(0) as usize;
            let max_y = (((cy + fill_r + 20).div_euclid(16) + 1).max(0) as usize).min(fb_h);
            for py in min_y..max_y {
                let dy = (py as i64) * 16 + 8 - cy;
                let dy2 = dy * dy;
                for px in min_x..max_x {
                    let dx = (px as i64) * 16 + 8 - cx;
                    let d_disc = fb::isqrt_u64((dx * dx + dy2) as u64) as i64 - fill_r;
                    let sd = d_disc.max(-dx);
                    let cov = squircle_cov_q4(sd);
                    if cov > 0 {
                        fb.blend_pixel(px, py, col, mul_alpha(cov, 248));
                    }
                }
            }
        }
        SfSymbolKind::Sparkles => {
            // Iconic Apple Intelligence / SF `sparkles` trio of concave 4-point stars
            draw_four_point_star_sdf_aa(
                fb,
                pm_q4(x, 425, sz),
                pm_q4(y, 555, sz),
                pm_len_q4(332, sz),
                col,
                252,
            );
            draw_four_point_star_sdf_aa(
                fb,
                pm_q4(x, 760, sz),
                pm_q4(y, 255, sz),
                pm_len_q4(160, sz),
                col,
                244,
            );
            draw_four_point_star_sdf_aa(
                fb,
                pm_q4(x, 792, sz),
                pm_q4(y, 728, sz),
                pm_len_q4(122, sz),
                col,
                238,
            );
        }
    }
}

/// Deterministic self-test for WMOS v90.0.0 Flagship Sequoia / iOS 18 Icon & SF Symbol Overhaul:
/// verifies `draw_squircle_base`, all `draw_dock_icon(0..15)`, `draw_dock_trash_icon(0 and 3)`,
/// `draw_desktop_icon`, smooth 8-bit AA `draw_wmos_emblem`, inner-gap `draw_battery_icon_aa`,
/// and ALL 22 `SfSymbolKind` variants across `[12, 16, 28, 48]`.
#[allow(dead_code)]
pub fn icons_v90_selftest() -> bool {
    use alloc::string::String;

    let w = 72usize;
    let h = 72usize;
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
    let bg = Color::rgb(20, 30, 48);
    const TIERS: [usize; 4] = [12, 16, 28, 48];

    // 1. Verify G2 superellipse `draw_squircle_base` across [12, 16, 28, 48]
    for &sz in &TIERS {
        fb.clear(bg);
        let ox = (w - sz) / 2;
        let oy = (h - sz) / 2;
        draw_squircle_base(
            &mut fb,
            ox,
            oy,
            sz,
            Color::rgb(56, 182, 255),
            Color::rgb(0, 102, 230),
            true,
        );
        let (_, distinct, span, changed) = measure_region_stats(&fb, ox, oy, sz, sz, bg);
        if changed < (sz * sz) / 2 || distinct < 4 || span < 40 {
            return false;
        }
        if sz >= 28 && fb.get_pixel(ox, oy) != bg {
            return false;
        }
        // Ambient downward contact shadow below bottom edge at 28px & 48px
        if sz >= 28 && fb.get_pixel(ox + sz / 2, oy + sz + 1).b >= bg.b {
            return false;
        }
    }

    // 2. Verify all `draw_dock_icon(0..15)` across sizes + pairwise distinctness for 0..13
    let mut dock_hashes = [0u64; 13];
    for app_idx in 0..15usize {
        for &sz in &TIERS {
            fb.clear(bg);
            let ox = (w - sz) / 2;
            let oy = (h - sz) / 2;
            draw_dock_icon(&mut fb, ox, oy, sz, app_idx);
            let (hash, distinct, span, changed) = measure_region_stats(&fb, ox, oy, sz, sz, bg);
            if changed < (sz * sz) / 2 || distinct < 4 || span < 35 {
                return false;
            }
            if sz == 48 && app_idx < 13 {
                dock_hashes[app_idx] = hash;
            }
        }
    }
    for i in 0..13usize {
        for j in (i + 1)..13usize {
            if dock_hashes[i] == dock_hashes[j] {
                return false;
            }
        }
    }

    // 3. Verify `draw_dock_trash_icon(0 and 3)` across sizes + empty vs filled visual delta
    let mut trash0_48 = 0u64;
    let mut trash3_48 = 0u64;
    for &sz in &TIERS {
        let ox = (w - sz) / 2;
        let oy = (h - sz) / 2;
        fb.clear(bg);
        draw_dock_trash_icon(&mut fb, ox, oy, sz, 0);
        let (h0, d0, s0, c0) = measure_region_stats(&fb, ox, oy, sz, sz, bg);
        fb.clear(bg);
        draw_dock_trash_icon(&mut fb, ox, oy, sz, 3);
        let (h3, d3, s3, c3) = measure_region_stats(&fb, ox, oy, sz, sz, bg);
        if sz >= 16 && (c0 < (sz * sz) / 5 || d0 < 5 || s0 < 40 || c3 < (sz * sz) / 5 || d3 < 5 || s3 < 40) {
            return false;
        }
        if sz == 48 {
            trash0_48 = h0;
            trash3_48 = h3;
        }
    }
    if trash0_48 == trash3_48 {
        return false;
    }

    // 4. Verify `draw_desktop_icon` across disk, trash, package, dir, builtin app, and file
    let samples = [
        ("disk", ShortcutTarget::Dir(String::from("disk"))),
        ("trash", ShortcutTarget::Dir(String::from(".Trash"))),
        ("clock", ShortcutTarget::Package(String::from("worldclock"))),
        ("weather", ShortcutTarget::Package(String::from("weather"))),
        ("bench", ShortcutTarget::Package(String::from("sysbench"))),
        ("pics", ShortcutTarget::Dir(String::from("/home/Pictures"))),
        ("notes", ShortcutTarget::BuiltinApp(3)),
        ("doc", ShortcutTarget::File(String::from("notes.md"))),
    ];
    for (id, target) in samples {
        let item = DesktopShortcut {
            id: String::from(id),
            label: String::from(id),
            glyph: String::new(),
            color: color::WHITE,
            target,
            is_builtin: true,
            col: 0,
            row: 0,
        };
        fb.clear(bg);
        draw_desktop_icon(&mut fb, 12, 12, 48, &item, 2);
        let (_, distinct, span, changed) = measure_region_stats(&fb, 12, 12, 48, 48, bg);
        if changed < 320 || distinct < 6 || span < 45 {
            return false;
        }
    }

    // 5. Verify smooth 8-bit AA `draw_wmos_emblem` and clean inner-gap `draw_battery_icon_aa`
    fb.clear(bg);
    draw_wmos_emblem(&mut fb, 24, 24, color::WHITE);
    let (_, emb_distinct, emb_span, emb_changed) = measure_region_stats(&fb, 20, 20, 24, 24, bg);
    if emb_changed < 45 || emb_distinct < 5 || emb_span < 160 {
        return false;
    }

    fb.clear(bg);
    draw_battery_icon_aa(&mut fb, 20, 28, 86, color::WHITE);
    let (_, bat_distinct, bat_span, bat_changed) = measure_region_stats(&fb, 18, 26, 28, 16, bg);
    // Row `y + 1` (`py = 29`) inside battery center (`px = 26`) must remain clear air gap (not bright green fill)
    let gap_px = fb.get_pixel(26, 29);
    let fill_px = fb.get_pixel(26, 33);
    if bat_changed < 40 || bat_distinct < 4 || bat_span < 100 || fill_px.g <= fill_px.r + 40 || gap_px.g >= fill_px.g.saturating_sub(40) {
        return false;
    }

    // 6. Verify ALL 22 `SfSymbolKind` variants across [12, 16, 28, 48] + 22-way uniqueness at 28px
    const ALL_SYMBOLS: [SfSymbolKind; 22] = [
        SfSymbolKind::AirPlay,
        SfSymbolKind::SpeakerWave,
        SfSymbolKind::LockShield,
        SfSymbolKind::CubeTransparent,
        SfSymbolKind::ArrowRefresh,
        SfSymbolKind::CpuChip,
        SfSymbolKind::ClockDial,
        SfSymbolKind::NetworkNodes,
        SfSymbolKind::AntennaWaves,
        SfSymbolKind::HeartEcg,
        SfSymbolKind::GridLaunchpad,
        SfSymbolKind::Padlock,
        SfSymbolKind::Globe,
        SfSymbolKind::Bell,
        SfSymbolKind::Keyboard,
        SfSymbolKind::HomeOutline,
        SfSymbolKind::StarOutline,
        SfSymbolKind::Sliders,
        SfSymbolKind::Checkmark,
        SfSymbolKind::SunMax,
        SfSymbolKind::ContrastHalf,
        SfSymbolKind::Sparkles,
    ];
    let mut sym_hashes = [0u64; 22];
    for (idx, &kind) in ALL_SYMBOLS.iter().enumerate() {
        for &sz in &TIERS {
            fb.clear(bg);
            let ox = (w - sz) / 2;
            let oy = (h - sz) / 2;
            draw_sf_symbol(&mut fb, ox, oy, sz, kind, color::WHITE);
            let (hash, distinct, span, changed) = measure_region_stats(&fb, ox, oy, sz, sz, bg);
            if changed < 8 || distinct < 3 || span < 80 {
                return false;
            }
            if sz == 28 {
                sym_hashes[idx] = hash;
            }
        }
    }
    for i in 0..22usize {
        for j in (i + 1)..22usize {
            if sym_hashes[i] == sym_hashes[j] {
                return false;
            }
        }
    }

    crate::serial_println!(
        "[wmos] icons_v90 selftest ok squircle_g2=ok apps15=ok trash=ok desktop=ok sf22=ok"
    );
    true
}
