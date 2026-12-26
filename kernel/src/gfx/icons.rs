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
fn squircle_radius(size: usize) -> usize {
    (size * 24 / 100).max(5).min(size / 2).max(1)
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
        ((mr * 78 + (src.r as u32) * 22 + 50) / 100).min(255) as u8,
        ((mg * 78 + (src.g as u32) * 22 + 50) / 100).min(255) as u8,
        ((mb * 78 + (src.b as u32) * 22 + 50) / 100).min(255) as u8,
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

/// Re-applies Apple's directional curved 1px inner specular rim (white top highlight tapering
/// cleanly into a subtle bottom inner bevel) over multi-layer squircle compositions.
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
    let r = squircle_radius(size);
    let inner_r = r.saturating_sub(1);
    let denom = size.saturating_sub(1);
    let rim_top_end = (size * 70 / 100).max(1);
    let bot_start = (size * 74 / 100).min(denom);
    let bot_span = denom.saturating_sub(bot_start).max(1);
    let dark_rim = !light_tile && rim_alpha >= 86;
    let spec_col = if dark_rim {
        Color::rgb(242, 248, 255)
    } else {
        color::WHITE
    };
    let pearl_col = Color::rgb(154, 172, 196);
    let fb_w = fb.width();
    let fb_h = fb.height();

    for ry in 0..size {
        let py = y.saturating_add(ry);
        if py >= fb_h {
            break;
        }
        let in_top = ry < r;
        let in_bot = ry + r >= size;
        let ly = if in_top {
            ry
        } else if in_bot {
            size - 1 - ry
        } else {
            r
        };

        for rx in 0..size {
            let px = x.saturating_add(rx);
            if px >= fb_w {
                break;
            }
            let in_left = rx < r;
            let in_right = rx + r >= size;
            let in_corner = (in_top || in_bot) && (in_left || in_right);
            if !in_corner {
                if ry == 1 && !in_left && !in_right {
                    let sub_lip = if dark_rim {
                        (rim_alpha * 2) / 5
                    } else {
                        rim_alpha / 3
                    };
                    if sub_lip > 0 {
                        fb.blend_pixel(px, py, spec_col, sub_lip);
                    }
                    continue;
                }
                if ry != 0 && ry != denom && rx != 0 && rx != denom {
                    continue;
                }
            }
            let rim_weight = if in_corner {
                let lx = if in_left { rx } else { size - 1 - rx };
                let c_out = fb::squircle_corner_cov_4x4(r, lx, ly);
                if c_out == 0 {
                    continue;
                }
                let c_in = if inner_r > 0 && lx >= 1 && ly >= 1 {
                    fb::squircle_corner_cov_4x4(inner_r, lx - 1, ly - 1)
                } else {
                    0
                };
                c_out.saturating_sub(c_in)
            } else {
                255u8
            };
            if rim_weight == 0 {
                continue;
            }
            if ry < rim_top_end {
                let spec_a = (((rim_alpha as u32) * ((rim_top_end - ry) as u32))
                    / (rim_top_end as u32)) as u8;
                let eff = mul_alpha(spec_a, rim_weight);
                if eff > 0 {
                    fb.blend_pixel(px, py, spec_col, eff);
                }
            } else if dark_rim && ry < denom {
                let side_eff = mul_alpha(20, rim_weight);
                if side_eff > 0 {
                    fb.blend_pixel(px, py, spec_col, side_eff);
                }
            }
            if light_tile {
                if ry > 0 {
                    let pearl_a = (14u32 + ((20u32 * (ry as u32)) / denom.max(1) as u32)) as u8;
                    let eff = mul_alpha(pearl_a, rim_weight);
                    if eff > 0 {
                        fb.blend_pixel(px, py, pearl_col, eff);
                    }
                }
            } else if ry >= bot_start {
                let bevel_a = ((18u32 * ((ry - bot_start) as u32)) / (bot_span as u32)) as u8;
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

/// Draws a macOS Sequoia / iOS 18 3-layer Apple `n=4` superellipse squircle icon base
/// (grounded soft drop shadow, vertical gradient, curved glass dome sheen, directional 1px
/// specular top rim, and dark bottom inner bevel) with adaptive contrast for dark vs light tiles.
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
    let avg_luma = ((color_luma(top) as u16) + (color_luma(bottom) as u16)) / 2;
    let rim_alpha: u8 = if avg_luma < 118 { 68 } else { 48 };
    let gloss_alpha: u8 = 34;

    if with_shadow {
        fb.fill_squircle_apple_base(x, y, size, top, bottom, rim_alpha, gloss_alpha);
    } else {
        let r = squircle_radius(size);
        fb.fill_squircle_gradient_v(x, y, size, size, r, top, bottom);
        draw_squircle_specular_overlay(fb, x, y, size, rim_alpha);
    }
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
            fb.fill_squircle_apple_base(
                x,
                y,
                size,
                Color::rgb(32, 40, 58),
                Color::rgb(11, 15, 25),
                92,
                34,
            );
            if size < 14 {
                return;
            }
            let cx_q4 = pm_q4(x, 500, size);
            let cy_q4 = pm_q4(y, 500, size);
            let cx2 = q4_to_half(cx_q4);
            let cy2 = q4_to_half(cy_q4);
            let dial_r2 = q4_to_half(pm_len_q4(402, size)).max(4);
            // Recessed metallic bezel surround & luminous porcelain clock face
            fb.draw_circle_aa_alpha(cx2, cy2 + 1, dial_r2 + 2, Color::rgb(0, 0, 0), 78);
            fb.draw_ring_aa(cx2, cy2, dial_r2 + 1, dial_r2.saturating_sub(1), Color::rgb(186, 200, 224), 108);
            fb.draw_circle_shaded_aa(
                cx2,
                cy2,
                dial_r2,
                Color::rgb(255, 255, 255),
                Color::rgb(245, 248, 253),
                Color::rgb(208, 218, 234),
                255,
            );
            // 12 crisp radial hour tick marks (cardinal 12/3/6/9 slightly bolder & longer)
            let r_out = pm_len_q4(362, size);
            let r_card = pm_len_q4(288, size);
            let r_hour = pm_len_q4(322, size);
            let card_hw = pm_len_q4(14, size).max(5);
            let hour_hw = pm_len_q4(9, size).max(4);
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
                        Color::rgb(16, 22, 34)
                    } else {
                        Color::rgb(96, 108, 128)
                    },
                    if is_card { 248 } else { 208 },
                );
            }
            // Apple 10:09 hour & minute hands + subtle shadow + signature crimson-orange second hand
            let h_len = pm_len_q4(204, size);
            let h_hw = pm_len_q4(22, size).max(8);
            let h_ex = cx_q4 + ((h_len * cos_q14(215)) >> 14);
            let h_ey = cy_q4 + ((h_len * sin_q14(215)) >> 14);
            fb.draw_capsule_seg_aa(cx_q4, cy_q4 + 10, h_ex, h_ey + 10, h_hw, Color::rgb(42, 54, 74), 48);
            fb.draw_capsule_seg_aa(cx_q4, cy_q4, h_ex, h_ey, h_hw, Color::rgb(18, 24, 36), 255);
            let m_len = pm_len_q4(304, size);
            let m_hw = pm_len_q4(16, size).max(7);
            let m_ex = cx_q4 + ((m_len * cos_q14(324)) >> 14);
            let m_ey = cy_q4 + ((m_len * sin_q14(324)) >> 14);
            fb.draw_capsule_seg_aa(cx_q4, cy_q4 + 10, m_ex, m_ey + 10, m_hw, Color::rgb(42, 54, 74), 46);
            fb.draw_capsule_seg_aa(cx_q4, cy_q4, m_ex, m_ey, m_hw, Color::rgb(18, 24, 36), 255);
            let s_fwd = pm_len_q4(326, size);
            let s_tail = pm_len_q4(86, size);
            let s_hw = pm_len_q4(10, size).max(5);
            let sca = cos_q14(72);
            let ssa = sin_q14(72);
            fb.draw_capsule_seg_aa(
                cx_q4 - ((s_tail * sca) >> 14),
                cy_q4 - ((s_tail * ssa) >> 14),
                cx_q4 + ((s_fwd * sca) >> 14),
                cy_q4 + ((s_fwd * ssa) >> 14),
                s_hw,
                Color::rgb(255, 59, 48),
                255,
            );
            fb.fill_ellipse_aa(
                cx_q4,
                cy_q4,
                pm_len_q4(42, size).max(10),
                pm_len_q4(42, size).max(10),
                Color::rgb(18, 24, 36),
                255,
            );
            fb.fill_ellipse_aa(
                cx_q4,
                cy_q4,
                pm_len_q4(22, size).max(6),
                pm_len_q4(22, size).max(6),
                Color::rgb(255, 59, 48),
                255,
            );
            draw_squircle_specular_overlay(fb, x, y, size, 92);
        }
        "sysbench" => {
            fb.fill_squircle_apple_base(
                x,
                y,
                size,
                Color::rgb(14, 118, 148),
                Color::rgb(11, 21, 40),
                90,
                34,
            );
            if size < 14 {
                return;
            }
            let cx_q4 = pm_q4(x, 500, size);
            let cy_q4 = pm_q4(y, 536, size);
            let gauge_r = pm_len_q4(320, size);
            let track_hw = pm_len_q4(44, size).max(10);
            // 240-degree recessed speedometer gauge arc track + subtle outer halo
            fb.draw_arc_aa(
                cx_q4,
                cy_q4,
                gauge_r,
                track_hw + 6,
                (-222, 128),
                (222, 128),
                true,
                Color::rgb(6, 18, 34),
                128,
            );
            fb.draw_arc_aa(
                cx_q4,
                cy_q4,
                gauge_r,
                track_hw,
                (-222, 128),
                (222, 128),
                true,
                Color::rgb(14, 38, 62),
                224,
            );
            // Active luminous cyan-to-emerald sweep from 150 deg clockwise to 315 deg
            fb.draw_arc_aa(
                cx_q4,
                cy_q4,
                gauge_r,
                (track_hw * 80) / 100,
                (-222, 128),
                (0, -256),
                false,
                Color::rgb(46, 208, 250),
                242,
            );
            fb.draw_arc_aa(
                cx_q4,
                cy_q4,
                gauge_r,
                (track_hw * 80) / 100,
                (0, -256),
                (181, -181),
                false,
                Color::rgb(52, 232, 178),
                248,
            );
            // Glowing SDF speedometer needle pointing into high-perf zone
            let tip_x = cx_q4 + pm_len_q4(212, size);
            let tip_y = cy_q4 - pm_len_q4(202, size);
            let needle_hw = pm_len_q4(22, size).max(8);
            fb.draw_capsule_seg_aa(
                cx_q4,
                cy_q4,
                tip_x,
                tip_y,
                needle_hw + 12,
                Color::rgb(52, 211, 153),
                102,
            );
            fb.draw_capsule_seg_aa(
                cx_q4,
                cy_q4,
                tip_x,
                tip_y,
                needle_hw,
                Color::rgb(226, 252, 240),
                255,
            );
            // Shaded metallic center hub & lower telemetry pill bar
            fb.draw_circle_shaded_aa(
                q4_to_half(cx_q4),
                q4_to_half(cy_q4),
                q4_to_half(pm_len_q4(72, size)).max(3),
                Color::rgb(255, 255, 255),
                Color::rgb(203, 213, 225),
                Color::rgb(96, 112, 134),
                255,
            );
            fb.draw_capsule_seg_aa(
                pm_q4(x, 285, size),
                pm_q4(y, 792, size),
                pm_q4(x, 715, size),
                pm_q4(y, 792, size),
                pm_len_q4(24, size).max(7),
                Color::rgb(56, 198, 252),
                238,
            );
            draw_squircle_specular_overlay(fb, x, y, size, 88);
        }
        "weather" => {
            draw_squircle_base(
                fb,
                x,
                y,
                size,
                Color::rgb(56, 189, 248),
                Color::rgb(22, 98, 222),
                true,
            );
            if size < 14 {
                return;
            }
            // Radial solar halo + 3D shaded warm golden sun orb
            let sx_q4 = pm_q4(x, 624, size);
            let sy_q4 = pm_q4(y, 352, size);
            let sx2 = q4_to_half(sx_q4);
            let sy2 = q4_to_half(sy_q4);
            fb.draw_circle_radial_aa(
                sx2,
                sy2,
                q4_to_half(pm_len_q4(295, size)).max(5),
                Color::rgb(255, 246, 178),
                Color::rgb(252, 206, 28),
                96,
            );
            fb.draw_circle_shaded_aa(
                sx2,
                sy2,
                q4_to_half(pm_len_q4(178, size)).max(4),
                Color::rgb(255, 253, 208),
                Color::rgb(254, 220, 62),
                Color::rgb(245, 148, 8),
                255,
            );
            // Soft cast shadow beneath cumulus cloud onto sky backdrop
            fb.fill_ellipse_aa(
                pm_q4(x, 488, size),
                pm_q4(y, 704, size),
                pm_len_q4(300, size),
                pm_len_q4(96, size),
                Color::rgb(12, 48, 128),
                74,
            );
            // Sculpted multi-lobe Apple Weather cumulus cloud with warm sunlit crowns & cool-blue underside
            fb.draw_circle_shaded_aa(
                q4_to_half(pm_q4(x, 344, size)),
                q4_to_half(pm_q4(y, 584, size)),
                q4_to_half(pm_len_q4(146, size)).max(4),
                Color::rgb(255, 255, 255),
                Color::rgb(242, 247, 255),
                Color::rgb(198, 216, 242),
                250,
            );
            fb.draw_circle_shaded_aa(
                q4_to_half(pm_q4(x, 514, size)),
                q4_to_half(pm_q4(y, 512, size)),
                q4_to_half(pm_len_q4(178, size)).max(5),
                Color::rgb(255, 255, 255),
                Color::rgb(248, 251, 255),
                Color::rgb(206, 224, 246),
                252,
            );
            fb.draw_circle_shaded_aa(
                q4_to_half(pm_q4(x, 662, size)),
                q4_to_half(pm_q4(y, 598, size)),
                q4_to_half(pm_len_q4(134, size)).max(4),
                Color::rgb(254, 255, 255),
                Color::rgb(234, 243, 254),
                Color::rgb(188, 208, 236),
                248,
            );
            fb.draw_capsule_seg_grad_aa(
                pm_q4(x, 326, size),
                pm_q4(y, 626, size),
                pm_q4(x, 666, size),
                pm_q4(y, 626, size),
                pm_len_q4(108, size).max(16),
                Color::rgb(252, 254, 255),
                Color::rgb(194, 214, 240),
                250,
            );
            // Soft cool-blue underside contour shading along lower cloud belly
            fb.draw_capsule_seg_aa(
                pm_q4(x, 316, size),
                pm_q4(y, 694, size),
                pm_q4(x, 676, size),
                pm_q4(y, 694, size),
                pm_len_q4(26, size).max(7),
                Color::rgb(154, 184, 224),
                96,
            );
            draw_squircle_specular_overlay(fb, x, y, size, 58);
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

/// Draws an authentic iOS 18 `Files` squircle icon: cool-pearlescent squircle tile, sculpted
/// 3D layered Apple sky-blue gradient folder (`#5AC8FA -> #0A84FF -> #0060DF`), recessed back-tab
/// shadow, crisp peeking white sheet, soft top crease highlight, and 1px specular front-flap rim.
#[allow(dead_code)]
pub fn draw_ios_files_icon(fb: &mut Framebuffer, x: usize, y: usize, size: usize) {
    fb.fill_squircle_apple_base(
        x,
        y,
        size,
        Color::rgb(252, 253, 255),
        Color::rgb(225, 232, 243),
        48,
        26,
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

    // Dual-layer realistic soft drop shadow cast onto the pearlescent white tile
    fb.fill_rounded_rect_alpha(
        fx + 1,
        front_y + 3,
        fw.saturating_sub(2),
        front_h + 1,
        fr,
        Color::rgb(12, 48, 114),
        38,
    );
    fb.fill_rounded_rect_alpha(
        fx,
        front_y + 1,
        fw,
        front_h + 1,
        fr,
        Color::rgb(10, 42, 102),
        52,
    );

    // Back folder body + raised left tab + smooth angled SDF tab shoulder (`#32A4FF -> #0A6CE0`)
    let tab_drop = (size * 8 / 100).max(2);
    let tab_w = (fw * 38) / 100;
    let tab_r = (fr * 7 / 10).max(2);
    let back_top_col = Color::rgb(52, 166, 255);
    let back_mid_col = Color::rgb(18, 124, 242);
    let back_bot_col = Color::rgb(8, 86, 206);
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

    // Realistic recessed back-tab shadow tucked inside the folder throat
    let throat_h = front_y.saturating_sub(lower_back_y).max(2);
    fb.fill_rect_alpha(
        fx + 2,
        lower_back_y + throat_h / 2,
        fw.saturating_sub(4),
        (throat_h / 2).max(2),
        Color::rgb(4, 48, 132),
        84,
    );

    // Crisp white peeking document sheet tucked cleanly inside the folder pocket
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
            Color::rgb(8, 56, 148),
            76,
        );
    }

    // True 3-stop Apple sky-blue sculpted front flap (`#5AC8FA -> #0A84FF -> #0060DF`)
    let split_h = (front_h * 44 / 100).max(2);
    let sky_top = Color::rgb(90, 200, 250);
    let sky_mid = Color::rgb(10, 132, 255);
    let sky_bot = Color::rgb(0, 96, 223);
    let front_den = front_h.saturating_sub(1).max(1);
    let fb_w = fb.width();
    let fb_h = fb.height();
    for ry in 0..front_h {
        let py = front_y + ry;
        if py >= fb_h {
            break;
        }
        let col = if ry <= split_h {
            let t = ((ry * 255) / split_h.max(1)) as u8;
            sky_top.lerp(sky_mid, t)
        } else {
            let rem = front_den.saturating_sub(split_h).max(1);
            let t = (((ry - split_h) * 255) / rem) as u8;
            sky_mid.lerp(sky_bot, t)
        };
        let in_top = ry < fr;
        let in_bot = ry + fr >= front_h;
        let ly = if in_top { ry } else { front_h - 1 - ry };
        for rx in 0..fw {
            let px = fx + rx;
            if px >= fb_w {
                break;
            }
            let cov = if (in_top || in_bot) && (rx < fr || rx + fr >= fw) {
                let lx = if rx < fr { rx } else { fw - 1 - rx };
                fb::squircle_corner_cov_4x4(fr, lx, ly)
            } else {
                255
            };
            if cov == 255 {
                fb.put_pixel(px, py, col);
            } else if cov > 0 {
                fb.blend_pixel(px, py, col, cov);
            }
        }
    }

    // Soft top crease highlight + crisp 1px specular front-flap rim + subtle bottom bevel
    if fw > fr * 2 {
        fb.fill_rect_alpha(
            fx + fr,
            front_y,
            fw.saturating_sub(fr * 2),
            1,
            Color::rgb(228, 248, 255),
            210,
        );
        fb.fill_rect_alpha(
            fx + fr,
            front_y + 1,
            fw.saturating_sub(fr * 2),
            1,
            color::WHITE,
            92,
        );
        fb.fill_rect_alpha(
            fx + fr,
            front_y + front_h.saturating_sub(1),
            fw.saturating_sub(fr * 2),
            1,
            Color::rgb(0, 42, 128),
            92,
        );
    }
    fb.draw_rounded_rect_outline_alpha(fx, front_y, fw, front_h, fr, color::WHITE, 54);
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
        draw_icon_trash(fb, x, y, size, trash_count > 0);
        return;
    }
    match &sc_item.target {
        ShortcutTarget::BuiltinApp(idx) => draw_dock_icon(fb, x, y, size, *idx),
        ShortcutTarget::Package(id) => draw_pkg_icon(fb, x, y, size, id),
        ShortcutTarget::Dir(path) => {
            if path == "disk" {
                draw_icon_disk(fb, x, y, size);
            } else if path == ".Trash" {
                draw_icon_trash(fb, x, y, size, trash_count > 0);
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

/// App 0: Activity Monitor — obsidian-emerald rim-lit glass squircle, clipped 4x4 hairline grid,
/// soft green radial glow behind R-wave peak, seamless Q4 SDF neon mint ECG waveform, and peak dot.
fn draw_icon_monitor(fb: &mut Framebuffer, x: usize, y: usize, size: usize) {
    fb.fill_squircle_apple_base(
        x,
        y,
        size,
        Color::rgb(20, 38, 46),
        Color::rgb(10, 19, 25),
        94,
        34,
    );
    if size < 14 {
        return;
    }

    // Subtle 4x4 hairline oscilloscope grid clipped strictly inside the squircle
    let r = squircle_radius(size);
    let g1 = size / 4;
    let g2 = size / 2;
    let g3 = (size * 3) / 4;
    let grid_col = Color::rgb(24, 185, 132);
    for ry in 2..size.saturating_sub(2) {
        let is_h = ry == g1 || ry == g2 || ry == g3;
        let py = y + ry;
        let in_y = ry < r || ry + r >= size;
        let ly = if ry < r { ry } else { size - 1 - ry };
        for rx in 2..size.saturating_sub(2) {
            let is_v = rx == g1 || rx == g2 || rx == g3;
            if !is_h && !is_v {
                continue;
            }
            let cov = if in_y && (rx < r || rx + r >= size) {
                let lx = if rx < r { rx } else { size - 1 - rx };
                fb::squircle_corner_cov_4x4(r, lx, ly)
            } else {
                255
            };
            if cov > 0 {
                let a = mul_alpha(30, cov);
                fb.blend_pixel(x + rx, py, grid_col, a);
            }
        }
    }

    // 9-point authentic P-QRS-T cardiac/CPU ECG polyline with exact shared Q4 vertices
    let wave: [(i64, i64); 9] = [
        (pt42_q4(x, 5, size), pt42_q4(y, 24, size)),
        (pt42_q4(x, 11, size), pt42_q4(y, 24, size)),
        (pt42_q4(x, 14, size), pt42_q4(y, 20, size)),
        (pt42_q4(x, 16, size), pt42_q4(y, 26, size)),
        (pt42_q4(x, 20, size), pt42_q4(y, 10, size)),
        (pt42_q4(x, 24, size), pt42_q4(y, 32, size)),
        (pt42_q4(x, 27, size), pt42_q4(y, 20, size)),
        (pt42_q4(x, 30, size), pt42_q4(y, 24, size)),
        (pt42_q4(x, 37, size), pt42_q4(y, 24, size)),
    ];

    // Soft radial emerald ambient glow behind the R-wave peak
    let (peak_x, peak_y) = wave[4];
    fb.draw_circle_radial_aa(
        q4_to_half(peak_x),
        q4_to_half(peak_y + pm_len_q4(70, size)),
        q4_to_half(pm_len_q4(270, size)).max(6),
        Color::rgb(16, 212, 144),
        Color::rgb(10, 44, 38),
        62,
    );

    let glow_r = pm_len_q4(62, size).max(16);
    let core_r = pm_len_q4(32, size).max(10);
    let hot_r = pm_len_q4(14, size).max(5);

    // Single-pass translucent bloom (zero double-blended knots at vertices)
    draw_polyline_glow_sdf_aa(fb, &wave, glow_r, Color::rgb(16, 185, 129), 86);

    // Seamless opaque neon mint ECG waveform connected at exact shared Q4 vertices
    for seg in wave.windows(2) {
        fb.draw_capsule_seg_aa(
            seg[0].0,
            seg[0].1,
            seg[1].0,
            seg[1].1,
            core_r,
            Color::rgb(52, 245, 168),
            255,
        );
    }
    for seg in wave.windows(2) {
        fb.draw_capsule_seg_aa(
            seg[0].0,
            seg[0].1,
            seg[1].0,
            seg[1].1,
            hot_r,
            Color::rgb(214, 255, 238),
            255,
        );
    }

    // Glowing white-core mint pulse dot at R-wave peak
    let px2 = q4_to_half(peak_x);
    let py2 = q4_to_half(peak_y);
    fb.draw_circle_radial_aa(
        px2,
        py2,
        q4_to_half(pm_len_q4(104, size)).max(4),
        Color::rgb(110, 255, 200),
        Color::rgb(16, 185, 129),
        118,
    );
    fb.draw_circle_shaded_aa(
        px2,
        py2,
        q4_to_half(pm_len_q4(54, size)).max(2),
        Color::rgb(255, 255, 255),
        Color::rgb(218, 255, 240),
        Color::rgb(52, 245, 168),
        255,
    );
    draw_squircle_specular_overlay(fb, x, y, size, 94);
}

/// App 1: Terminal — sleek thin (~2px) anodized brushed titanium rim framing a recessed obsidian
/// glass screen with subtle inner shadow groove and optically balanced analytical SDF `>_`.
fn draw_icon_terminal(fb: &mut Framebuffer, x: usize, y: usize, size: usize) {
    // Sleek anodized brushed titanium outer casing (`#C4CCD8 -> #747E90`)
    fb.fill_squircle_apple_base(
        x,
        y,
        size,
        Color::rgb(196, 204, 216),
        Color::rgb(116, 126, 144),
        84,
        34,
    );
    if size < 14 {
        return;
    }

    let r = squircle_radius(size);
    // Thin machined titanium rim (~2px at 42px, 3px at 56-68px, 1px at 18-28px)
    let bezel = ((size * 48) / 1000).clamp(1, 3);
    let in_x = x + bezel;
    let in_y = y + bezel;
    let in_sz = size.saturating_sub(bezel * 2);
    let in_r = r.saturating_sub(bezel).max(2);
    let inner_rim_r = in_r.saturating_sub(1);
    if in_sz < 8 {
        return;
    }

    // Recessed obsidian glass display (`#181C24 -> #0B0D12`) with crisp inner shadow groove
    let top_scr = Color::rgb(24, 28, 36);
    let bot_scr = Color::rgb(11, 13, 18);
    let den = in_sz.saturating_sub(1).max(1);
    let fb_w = fb.width();
    let fb_h = fb.height();

    for ry in 0..in_sz {
        let py = in_y + ry;
        if py >= fb_h {
            break;
        }
        let t = ((ry * 255) / den) as u8;
        let row_col = top_scr.lerp(bot_scr, t);
        let in_top = ry < in_r;
        let in_bot = ry + in_r >= in_sz;
        let ly = if in_top { ry } else { in_sz - 1 - ry };

        for rx in 0..in_sz {
            let px = in_x + rx;
            if px >= fb_w {
                break;
            }
            let in_left = rx < in_r;
            let in_right = rx + in_r >= in_sz;
            let in_corner = (in_top || in_bot) && (in_left || in_right);
            let (cov, groove) = if in_corner {
                let lx = if in_left { rx } else { in_sz - 1 - rx };
                let c_out = fb::squircle_corner_cov_4x4(in_r, lx, ly);
                if c_out == 0 {
                    continue;
                }
                let c_in = if inner_rim_r > 0 && lx >= 1 && ly >= 1 {
                    fb::squircle_corner_cov_4x4(inner_rim_r, lx - 1, ly - 1)
                } else {
                    0
                };
                (c_out, c_out.saturating_sub(c_in))
            } else {
                let on_edge = ry == 0 || ry == den || rx == 0 || rx == den;
                (255u8, if on_edge { 255u8 } else { 0u8 })
            };

            let mut col = row_col;
            // Subtle anti-reflective diagonal glass sheen across upper-left quadrant
            let diag_lim = (in_sz * 64) / 100;
            if rx + ry < diag_lim {
                let sheen = (((diag_lim - (rx + ry)) * 18) / in_sz.max(1)) as u8;
                col = Color::rgb(206, 228, 255).blend(col, sheen);
            }
            // Crisp recessed inner groove shadow (deep top/sides, subtle titanium bounce bottom)
            if groove > 0 {
                if ry < (in_sz * 60) / 100 {
                    col = Color::rgb(0, 0, 0).blend(col, mul_alpha(178, groove));
                } else {
                    col = Color::rgb(176, 190, 212).blend(col, mul_alpha(52, groove));
                }
            }
            if cov == 255 {
                fb.put_pixel(px, py, col);
            } else {
                fb.blend_pixel(px, py, col, cov);
            }
        }
    }

    // Optically balanced razor-sharp analytical SDF `>` chevron + luminous mint-white `_` cursor
    let hw = pm_len_q4(36, size).max(10);
    let chev: [(i64, i64); 3] = [
        (pm_q4(x, 245, size), pm_q4(y, 325, size)),
        (pm_q4(x, 425, size), pm_q4(y, 485, size)),
        (pm_q4(x, 245, size), pm_q4(y, 645, size)),
    ];
    draw_polyline_glow_sdf_aa(fb, &chev, hw + 10, Color::rgb(92, 198, 255), 52);
    fb.draw_capsule_seg_aa(chev[0].0, chev[0].1, chev[1].0, chev[1].1, hw, Color::rgb(248, 252, 255), 255);
    fb.draw_capsule_seg_aa(chev[1].0, chev[1].1, chev[2].0, chev[2].1, hw, Color::rgb(248, 252, 255), 255);

    let ux0 = pm_q4(x, 495, size);
    let ux1 = pm_q4(x, 745, size);
    let uy = pm_q4(y, 645, size);
    fb.draw_capsule_seg_aa(ux0, uy, ux1, uy, hw + 14, Color::rgb(22, 196, 178), 94);
    fb.draw_capsule_seg_aa(ux0, uy, ux1, uy, hw, Color::rgb(138, 252, 232), 255);

    draw_squircle_specular_overlay(fb, x, y, size, 88);
}

/// App 2: Finder — sky-blue left face & pearlescent porcelain right face separated by a
/// subpixel-antialiased 3-stage Hermite S-bridge nose casting an authentic soft blue-gray shadow
/// onto the RIGHT porcelain face, richer tapered smiling eyes, and graceful SDF Bezier grin.
fn draw_icon_finder(fb: &mut Framebuffer, x: usize, y: usize, size: usize) {
    fb.fill_squircle_apple_base(
        x,
        y,
        size,
        Color::rgb(69, 174, 255),
        Color::rgb(18, 116, 238),
        56,
        34,
    );
    if size < 14 {
        return;
    }

    let r = squircle_radius(size);
    let s_q4 = (size as i64) * 16;
    let den = size.saturating_sub(1).max(1);
    let left_top = Color::rgb(68, 176, 255);
    let left_bot = Color::rgb(16, 114, 238);
    let right_top = Color::rgb(250, 252, 255);
    let right_bot = Color::rgb(222, 232, 246);
    let nose_y_norm = 572i64;
    let shelf_end_norm = 604i64;
    let sh_w_q4 = pm_len_q4(92, size).max(36); // authentic Apple Finder soft blue-gray cast shadow
    let fb_w = fb.width();
    let fb_h = fb.height();

    for ry in 0..size {
        let py = y + ry;
        if py >= fb_h {
            break;
        }
        let py_q4 = (ry as i64) * 16 + 8;
        let yn = (py_q4 * 1000) / s_q4;
        let t_v = ((ry * 255) / den) as u8;
        let col_blue = left_top.lerp(left_bot, t_v);
        let col_pearl = right_top.lerp(right_bot, t_v);

        // Smooth 3-stage Hermite S-bridge curve: sweeps gracefully left to the nose tip, steps
        // cleanly right across the nose underside shelf, then flows gently down to the chin.
        let split_norm = if yn <= nose_y_norm {
            let t = (yn * 1000) / nose_y_norm;
            let h = (t * t * (3000 - 2 * t)) / 1_000_000;
            564 - (140 * h) / 1000
        } else if yn <= shelf_end_norm {
            let t = ((yn - nose_y_norm) * 1000) / (shelf_end_norm - nose_y_norm).max(1);
            let h = (t * t * (3000 - 2 * t)) / 1_000_000;
            424 + (118 * h) / 1000
        } else {
            let t = ((yn - shelf_end_norm) * 1000) / (1000 - shelf_end_norm).max(1);
            let h = (t * t * (3000 - 2 * t)) / 1_000_000;
            542 - (44 * h) / 1000
        };
        let split_q4 = (s_q4 * split_norm) / 1000;
        let in_y = ry < r || ry + r >= size;
        let ly = if ry < r { ry } else { size - 1 - ry };

        for rx in 0..size {
            let px = x + rx;
            if px >= fb_w {
                break;
            }
            let cov = if in_y && (rx < r || rx + r >= size) {
                let lx = if rx < r { rx } else { size - 1 - rx };
                fb::squircle_corner_cov_4x4(r, lx, ly)
            } else {
                255
            };
            if cov == 0 {
                continue;
            }
            let px_q4 = (rx as i64) * 16 + 8;
            let diff = px_q4 - split_q4;
            let right_w = (((diff + 8) * 255) / 16).clamp(0, 255) as u8;
            let mut col = col_pearl.blend(col_blue, right_w);

            // Authentic soft blue-gray cast shadow falling smoothly onto the RIGHT porcelain face
            if diff > 0 && diff < sh_w_q4 {
                let rem = sh_w_q4 - diff;
                let sh_quad = (rem * rem * 88) / (sh_w_q4 * sh_w_q4).max(1);
                let sh_a = sh_quad.clamp(0, 88) as u8;
                col = Color::rgb(44, 84, 148).blend(col, sh_a);
            }
            // Nose underside shelf cast shadow falling onto porcelain cheek & upper lip
            if yn > shelf_end_norm
                && yn < shelf_end_norm + 74
                && px_q4 >= (s_q4 * 424) / 1000
                && px_q4 <= split_q4 + (sh_w_q4 * 70) / 100
            {
                let d_sh = yn - shelf_end_norm;
                let rem = 74 - d_sh;
                let sh_a = ((rem * rem * 68) / (74 * 74)).clamp(0, 68) as u8;
                col = Color::rgb(32, 72, 134).blend(col, sh_a);
            }
            // Subtle curved top glass dome sheen across both faces
            let dome_h = (size * 42 / 100).max(1);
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

    // Refined nose bridge contour & underside crease accent
    let nose_r = pm_len_q4(14, size).max(5);
    fb.draw_quad_bezier_aa(
        (pm_q4(x, 538, size), pm_q4(y, 224, size)),
        (pm_q4(x, 466, size), pm_q4(y, 434, size)),
        (pm_q4(x, 424, size), pm_q4(y, 574, size)),
        nose_r,
        Color::rgb(20, 74, 154),
        142,
    );
    fb.draw_capsule_seg_aa(
        pm_q4(x, 424, size),
        pm_q4(y, 578, size),
        pm_q4(x, 542, size),
        pm_q4(y, 584, size),
        nose_r,
        Color::rgb(20, 74, 154),
        156,
    );

    // Richer tapered vertical rounded pill eyes (`#142034`) with subtle specular catchlight
    let navy = Color::rgb(20, 32, 52);
    let eye_r = pm_len_q4(35, size).max(9);
    let ey0 = pm_q4(y, 294, size);
    let ey1 = pm_q4(y, 418, size);
    let elx = pm_q4(x, 286, size);
    let erx = pm_q4(x, 714, size);
    fb.draw_capsule_seg_aa(elx, ey0, elx, ey1, eye_r, navy, 252);
    fb.draw_capsule_seg_aa(erx, ey0, erx, ey1, eye_r, navy, 252);
    if size >= 28 {
        let cr = pm_len_q4(12, size).max(4);
        fb.fill_ellipse_aa(elx - 4, ey0 + 4, cr, cr, color::WHITE, 138);
        fb.fill_ellipse_aa(erx - 4, ey0 + 4, cr, cr, color::WHITE, 138);
    }

    // Graceful tapered smiling SDF Bezier curve (fuller center stroke + delicate tapered smile tips)
    let smile_tip_r = pm_len_q4(20, size).max(7);
    let smile_core_r = pm_len_q4(28, size).max(9);
    fb.draw_quad_bezier_aa(
        (pm_q4(x, 224, size), pm_q4(y, 672, size)),
        (pm_q4(x, 500, size), pm_q4(y, 876, size)),
        (pm_q4(x, 776, size), pm_q4(y, 672, size)),
        smile_tip_r,
        navy,
        248,
    );
    fb.draw_quad_bezier_aa(
        (pm_q4(x, 294, size), pm_q4(y, 724, size)),
        (pm_q4(x, 500, size), pm_q4(y, 856, size)),
        (pm_q4(x, 706, size), pm_q4(y, 724, size)),
        smile_core_r,
        navy,
        248,
    );

    draw_squircle_specular_overlay(fb, x, y, size, 58);
}

/// App 3: TextEdit / Notes — single-pass clean two-zone pearl-white ruled paper squircle (zero
/// top-corner fringe), warm golden-amber header with crisp perforated shadow seam, 4 translucent
/// ruled lines, and sculpted diagonal pencil with realistic cast shadow onto the paper.
fn draw_icon_notes(fb: &mut Framebuffer, x: usize, y: usize, size: usize) {
    if size < 14 {
        draw_squircle_base(
            fb,
            x,
            y,
            size,
            Color::rgb(255, 212, 59),
            Color::rgb(238, 242, 248),
            true,
        );
        return;
    }

    let r = squircle_radius(size);
    let shadow_dy = (size / 18).clamp(1, 3);
    let shadow_spread = (size / 14).clamp(1, 4);
    fb.draw_squircle_shadow_aa(x, y, size, size, r, shadow_dy, shadow_spread, 78);

    let hdr_h = ((size * 27) / 100).max(5);
    let hdr_den = hdr_h.saturating_sub(1).max(1);
    let body_h = size.saturating_sub(hdr_h).max(1);
    let body_den = body_h.saturating_sub(1).max(1);
    let hdr_top = Color::rgb(255, 214, 62);
    let hdr_bot = Color::rgb(244, 162, 0);
    let paper_top = Color::rgb(255, 254, 252);
    let paper_bot = Color::rgb(235, 240, 248);
    let gloss_h = (size * 42 / 100).max(1);
    let fb_w = fb.width();
    let fb_h = fb.height();

    for ry in 0..size {
        let py = y + ry;
        if py >= fb_h {
            break;
        }
        let mut row_col = if ry < hdr_h {
            hdr_top.lerp(hdr_bot, ((ry * 255) / hdr_den) as u8)
        } else {
            paper_top.lerp(paper_bot, (((ry - hdr_h) * 255) / body_den) as u8)
        };
        if ry == hdr_h {
            row_col = Color::rgb(198, 128, 6).blend(row_col, 164);
        } else if ry == hdr_h + 1 {
            row_col = Color::rgb(122, 82, 18).blend(row_col, 52);
        } else if ry == hdr_h + 2 {
            row_col = Color::rgb(138, 108, 56).blend(row_col, 22);
        }
        if ry < gloss_h {
            let sheen = (((gloss_h - ry) * 20) / gloss_h) as u8;
            row_col = color::WHITE.blend(row_col, sheen);
        }
        let in_y = ry < r || ry + r >= size;
        let ly = if ry < r { ry } else { size - 1 - ry };
        for rx in 0..size {
            let px = x + rx;
            if px >= fb_w {
                break;
            }
            let cov = if in_y && (rx < r || rx + r >= size) {
                let lx = if rx < r { rx } else { size - 1 - rx };
                fb::squircle_corner_cov_4x4(r, lx, ly)
            } else {
                255
            };
            if cov == 0 {
                continue;
            }
            let mut col = row_col;
            if ry == hdr_h + 1 && rx >= 3 && rx + 3 < size && (rx % 3) == 0 {
                col = Color::rgb(168, 122, 38).blend(col, 108);
            }
            if cov == 255 {
                fb.put_pixel(px, py, col);
            } else {
                fb.blend_pixel(px, py, col, cov);
            }
        }
    }

    // 4 crisp translucent gray ruled lines across the paper sheet
    let body_top = y + hdr_h + (size * 11 / 100).max(3);
    let body_bot = y + size.saturating_sub((size * 10 / 100).max(3));
    let span_y = body_bot.saturating_sub(body_top);
    let lx_pad = (size * 12 / 100).max(3);
    let line_w = size.saturating_sub(lx_pad * 2);
    for i in 0..4usize {
        let ly = body_top + (span_y * i) / 3;
        if ly < body_bot && line_w > 2 {
            fb.fill_rect_alpha(x + lx_pad, ly, line_w, 1, Color::rgb(154, 166, 184), 116);
        }
    }

    // Sculpted multi-part SDF diagonal pencil casting a soft grounded shadow onto the paper
    let hw = pm_len_q4(48, size).max(11);
    let perp = (hw * 707) / 1000;
    let tip = (pm_q4(x, 382, size), pm_q4(y, 822, size));
    let cone = (pm_q4(x, 476, size), pm_q4(y, 728, size));
    let bar_end = (pm_q4(x, 700, size), pm_q4(y, 504, size));
    let fer_end = (pm_q4(x, 752, size), pm_q4(y, 452, size));
    let era_end = (pm_q4(x, 804, size), pm_q4(y, 400, size));

    // Dual-layer soft downward paper shadow beneath pencil body & cone
    let sh_dx = pm_len_q4(22, size).max(7);
    let sh_dy = pm_len_q4(46, size).max(13);
    fb.draw_capsule_seg_aa(
        cone.0 + sh_dx,
        cone.1 + sh_dy,
        era_end.0 + sh_dx,
        era_end.1 + sh_dy,
        (hw * 112) / 100,
        Color::rgb(26, 36, 54),
        44,
    );
    fb.draw_capsule_seg_aa(
        cone.0 + sh_dx / 2,
        cone.1 + sh_dy / 2,
        era_end.0 + sh_dx / 2,
        era_end.1 + sh_dy / 2,
        hw,
        Color::rgb(26, 36, 54),
        68,
    );
    fb.fill_triangle_aa(
        (tip.0 + sh_dx, tip.1 + sh_dy),
        (cone.0 - perp + sh_dx, cone.1 - perp + sh_dy),
        (cone.0 + perp + sh_dx, cone.1 + perp + sh_dy),
        Color::rgb(26, 36, 54),
        58,
    );

    // 1. Coral eraser cap (`#FF7A85`)
    fb.draw_capsule_seg_grad_aa(
        fer_end.0,
        fer_end.1,
        era_end.0,
        era_end.1,
        hw,
        Color::rgb(255, 150, 160),
        Color::rgb(242, 92, 108),
        255,
    );
    // 2. Metallic silver ferrule (`#D0D8E4`)
    fb.draw_capsule_seg_grad_aa(
        bar_end.0,
        bar_end.1,
        fer_end.0,
        fer_end.1,
        hw,
        Color::rgb(240, 245, 252),
        Color::rgb(148, 160, 178),
        255,
    );
    // 3. Shaded amber-gold barrel with upper sunlit facet highlight
    fb.draw_capsule_seg_grad_aa(
        cone.0,
        cone.1,
        bar_end.0,
        bar_end.1,
        hw,
        Color::rgb(255, 208, 56),
        Color::rgb(224, 134, 6),
        255,
    );
    fb.draw_capsule_seg_aa(
        cone.0 - perp / 3,
        cone.1 - perp / 3,
        bar_end.0 - perp / 3,
        bar_end.1 - perp / 3,
        (hw * 40) / 100,
        Color::rgb(255, 238, 152),
        185,
    );
    // 4. Warm tan wood cone with subtle shaded underside facet
    fb.fill_triangle_aa(
        tip,
        (cone.0 - perp, cone.1 - perp),
        (cone.0 + perp, cone.1 + perp),
        Color::rgb(248, 218, 164),
        255,
    );
    fb.fill_triangle_aa(
        tip,
        cone,
        (cone.0 + perp, cone.1 + perp),
        Color::rgb(208, 156, 102),
        196,
    );
    // 5. Sharp dark graphite tip
    let nib_base = (
        tip.0 + ((cone.0 - tip.0) * 42) / 100,
        tip.1 + ((cone.1 - tip.1) * 42) / 100,
    );
    let nib_p = (perp * 42) / 100;
    fb.fill_triangle_aa(
        tip,
        (nib_base.0 - nib_p, nib_base.1 - nib_p),
        (nib_base.0 + nib_p, nib_base.1 + nib_p),
        Color::rgb(26, 32, 44),
        255,
    );

    draw_squircle_specular_overlay_light(fb, x, y, size, 52);
}

/// App 4: Calculator — sleek obsidian squircle with bright top-lit metallic specular rim
/// (`rim_alpha >= 92`) that pops cleanly off dark Docks, enlarged crisp right-aligned LCD `0`,
/// and precisely aligned Apple 4x4 shaded circular keypad buttons with wide bottom-left pill `0`.
fn draw_icon_calculator(fb: &mut Framebuffer, x: usize, y: usize, size: usize) {
    fb.fill_squircle_apple_base(
        x,
        y,
        size,
        Color::rgb(46, 51, 62),
        Color::rgb(20, 23, 30),
        98,
        36,
    );
    if size < 14 {
        return;
    }

    // Deep obsidian recessed glass LCD readout bar with subtle top recess & bottom lip
    let disp_x = x + (size * 11) / 100;
    let disp_y = y + (size * 10) / 100;
    let disp_w = size.saturating_sub((size * 22) / 100);
    let disp_h = ((size * 22) / 100).max(5);
    let disp_r = (disp_h / 3).max(2);
    fb.fill_rounded_gradient_v(
        disp_x,
        disp_y,
        disp_w,
        disp_h,
        disp_r,
        Color::rgb(9, 11, 16),
        Color::rgb(22, 26, 35),
    );
    fb.draw_rounded_rect_outline_alpha(
        disp_x,
        disp_y,
        disp_w,
        disp_h,
        disp_r,
        Color::rgb(228, 238, 255),
        42,
    );

    // Enlarged crisp analytical SDF stadium `0` right-aligned inside the LCD display
    let z_cx = ((disp_x + disp_w) as i64) * 16 - pm_len_q4(104, size).max(34);
    let z_cy = (disp_y as i64) * 16 + ((disp_h as i64) * 8);
    let inner_half_q4 = ((disp_h as i64).saturating_sub(3).max(2)) * 8;
    let z_ry = ((inner_half_q4 * 94) / 100).min((disp_h as i64) * 6).max(16);
    let z_rx = ((z_ry * 68) / 100).max(11);
    fb.fill_ellipse_aa(z_cx, z_cy, z_rx, z_ry, Color::rgb(246, 250, 255), 252);
    fb.fill_ellipse_aa(
        z_cx,
        z_cy,
        (z_rx * 46) / 100,
        (z_ry * 54) / 100,
        Color::rgb(14, 17, 24),
        255,
    );

    // Precisely aligned Apple 4x4 shaded circular keypad buttons + bottom-left capsule `0`
    let col_pm: [i64; 4] = [212, 404, 596, 788];
    let row_pm: [i64; 4] = [416, 554, 692, 830];
    let key_r_q4 = pm_len_q4(61, size).max(12);
    let key_r2 = q4_to_half(key_r_q4).max(2);
    let sh_off_q4 = pm_len_q4(14, size).max(6);

    for (r_i, &ry_pm) in row_pm.iter().enumerate() {
        let cy_q4 = pm_q4(y, ry_pm, size);
        let cy2 = q4_to_half(cy_q4);

        if r_i == 3 {
            // Row 4: cleanly aligned bottom-left capsule `0` matching exact circular key center & radius
            let x0_q4 = pm_q4(x, col_pm[0], size);
            let x1_q4 = pm_q4(x, col_pm[1], size);
            fb.draw_capsule_seg_aa(
                x0_q4,
                cy_q4 + sh_off_q4,
                x1_q4,
                cy_q4 + sh_off_q4,
                key_r_q4,
                Color::rgb(0, 0, 0),
                68,
            );
            fb.draw_capsule_seg_grad_aa(
                x0_q4,
                cy_q4,
                x1_q4,
                cy_q4,
                key_r_q4,
                Color::rgb(112, 118, 132),
                Color::rgb(54, 58, 68),
                255,
            );
            fb.draw_capsule_seg_aa(
                x0_q4 + key_r_q4 / 5,
                cy_q4 - (key_r_q4 * 46) / 100,
                x1_q4 - key_r_q4 / 5,
                cy_q4 - (key_r_q4 * 46) / 100,
                (key_r_q4 / 4).max(4),
                color::WHITE,
                42,
            );
            // Col 2: charcoal `.` key; Col 3: vibrant Apple orange `=` key
            for c_i in 2..4usize {
                let cx_q4 = pm_q4(x, col_pm[c_i], size);
                let cx2 = q4_to_half(cx_q4);
                let (l_col, m_col, r_col) = if c_i == 3 {
                    (
                        Color::rgb(255, 202, 102),
                        Color::rgb(255, 149, 0),
                        Color::rgb(206, 104, 0),
                    )
                } else {
                    (
                        Color::rgb(120, 126, 140),
                        Color::rgb(78, 84, 96),
                        Color::rgb(46, 50, 58),
                    )
                };
                fb.draw_circle_aa_alpha(cx2, cy2 + 1, key_r2, Color::rgb(0, 0, 0), 66);
                fb.draw_circle_shaded_aa(cx2, cy2, key_r2, l_col, m_col, r_col, 255);
            }
            continue;
        }

        for (c_i, &cx_pm) in col_pm.iter().enumerate() {
            let cx_q4 = pm_q4(x, cx_pm, size);
            let cx2 = q4_to_half(cx_q4);
            let (l_col, m_col, r_col) = if c_i == 3 {
                // Vivid Apple orange operators (`÷`, `×`, `−`)
                (
                    Color::rgb(255, 202, 102),
                    Color::rgb(255, 149, 0),
                    Color::rgb(206, 104, 0),
                )
            } else if r_i == 0 {
                // Row 1: brushed silver-platinum function keys (`AC`, `±`, `%`)
                (
                    Color::rgb(222, 228, 238),
                    Color::rgb(168, 174, 186),
                    Color::rgb(116, 122, 134),
                )
            } else {
                // Rows 2-3: tactile charcoal digit keys
                (
                    Color::rgb(120, 126, 140),
                    Color::rgb(78, 84, 96),
                    Color::rgb(46, 50, 58),
                )
            };
            fb.draw_circle_aa_alpha(cx2, cy2 + 1, key_r2, Color::rgb(0, 0, 0), 66);
            fb.draw_circle_shaded_aa(cx2, cy2, key_r2, l_col, m_col, r_col, 255);
        }
    }

    draw_squircle_specular_overlay(fb, x, y, size, 96);
}

/// App 5: Paint / Creative Studio — rich studio berry-indigo gradient squircle, sculpted
/// kidney-shaped ivory artist palette with thumb cutout, 5 glossy 3D shaded paint domes,
/// and a sculpted diagonal studio paintbrush casting soft shadow onto the palette.
fn draw_icon_paint(fb: &mut Framebuffer, x: usize, y: usize, size: usize) {
    fb.fill_squircle_apple_base(
        x,
        y,
        size,
        Color::rgb(255, 93, 158),
        Color::rgb(94, 92, 230),
        56,
        34,
    );
    if size < 14 {
        return;
    }

    // Soft cast shadow beneath artist palette
    fb.fill_ellipse_aa(
        pm_q4(x, 490, size),
        pm_q4(y, 575, size),
        pm_len_q4(355, size),
        pm_len_q4(295, size),
        Color::rgb(32, 14, 72),
        68,
    );

    // Sculpted kidney-shaped ivory artist palette (single-pass pure-integer analytical SDF:
    // main oval minus gentle kidney indent bite at lower-right minus thumb hole cutout)
    let pcx = pm_q4(x, 485, size);
    let pcy = pm_q4(y, 535, size);
    let prx = pm_len_q4(362, size).max(32);
    let pry = pm_len_q4(304, size).max(28);
    let bite_x = pm_q4(x, 852, size);
    let bite_y = pm_q4(y, 706, size);
    let bite_r = pm_len_q4(132, size);
    let hole_x = pm_q4(x, 606, size);
    let hole_y = pm_q4(y, 686, size);
    let hole_rx = pm_len_q4(52, size).max(10);
    let hole_ry = pm_len_q4(42, size).max(8);

    let min_x = x.saturating_add(1).min(fb.width());
    let max_x = x.saturating_add(size.saturating_sub(1)).min(fb.width());
    let min_y = y.saturating_add(1).min(fb.height());
    let max_y = y.saturating_add(size.saturating_sub(1)).min(fb.height());
    let ivory_top = Color::rgb(255, 252, 245);
    let ivory_bot = Color::rgb(230, 222, 210);
    let y_span = (pry * 2).max(1);

    for py in min_y..max_y {
        let qy = (py as i64) * 16 + 8;
        let dy = qy - pcy;
        let t_v = (((dy + pry) * 255) / y_span).clamp(0, 255) as u8;
        let row_ivory = ivory_top.lerp(ivory_bot, t_v);
        let bdy = qy - bite_y;
        let hdy = qy - hole_y;
        for px in min_x..max_x {
            let qx = (px as i64) * 16 + 8;
            let dx = qx - pcx;
            // Normalized ellipse SDF approximation scaled back to Q4 pixels
            let nx = (dx * 256) / prx;
            let ny = (dy * 256) / pry;
            let nr = fb::isqrt_u64((nx * nx + ny * ny) as u64) as i64;
            let d_oval = ((nr - 256) * prx.min(pry)) / 256;

            // Smooth lower-right kidney indent bite
            let bdx = qx - bite_x;
            let d_bite = fb::isqrt_u64((bdx * bdx + bdy * bdy) as u64) as i64 - bite_r;

            // Smooth oval thumb hole cutout
            let hdx = qx - hole_x;
            let hnx = (hdx * 256) / hole_rx;
            let hny = (hdy * 256) / hole_ry;
            let hnr = fb::isqrt_u64((hnx * hnx + hny * hny) as u64) as i64;
            let d_hole = ((hnr - 256) * hole_ry) / 256;

            let sd = d_oval.max(-d_bite).max(-d_hole);
            let cov = sdf_cov_q4(sd);
            if cov == 0 {
                continue;
            }
            let mut col = row_ivory;
            // Deeper 3D sculpted ivory palette bevel (crisp sunlit top rim + warm lower underside + thumb-hole rim)
            if sd > -18 && dy < 0 {
                col = color::WHITE.blend(col, 112);
            } else if sd > -20 && dy > 0 {
                col = Color::rgb(164, 146, 132).blend(col, 72);
            } else if d_hole < 24 && d_hole > -8 {
                col = Color::rgb(122, 102, 92).blend(col, 88);
            }
            fb.blend_pixel(px, py, col, cov);
        }
    }

    // 5 glossy evenly-spaced 3D shaded paint domes: crimson, marigold, emerald, azure, violet
    let dot_r2 = q4_to_half(pm_len_q4(56, size)).max(2);
    let domes: [(i64, i64, Color, Color, Color); 5] = [
        (
            234,
            542,
            Color::rgb(255, 150, 156),
            Color::rgb(240, 40, 56),
            Color::rgb(150, 16, 32),
        ),
        (
            280,
            396,
            Color::rgb(255, 240, 134),
            Color::rgb(255, 174, 0),
            Color::rgb(184, 104, 0),
        ),
        (
            406,
            322,
            Color::rgb(138, 248, 180),
            Color::rgb(32, 198, 92),
            Color::rgb(14, 118, 54),
        ),
        (
            552,
            334,
            Color::rgb(136, 222, 255),
            Color::rgb(12, 162, 236),
            Color::rgb(6, 90, 154),
        ),
        (
            338,
            688,
            Color::rgb(224, 186, 255),
            Color::rgb(138, 90, 248),
            Color::rgb(80, 38, 176),
        ),
    ];
    for &(dx_pm, dy_pm, l_c, m_c, r_c) in &domes {
        let cx2 = q4_to_half(pm_q4(x, dx_pm, size));
        let cy2 = q4_to_half(pm_q4(y, dy_pm, size));
        fb.draw_circle_aa_alpha(cx2, cy2 + 1, dot_r2, Color::rgb(64, 48, 38), 62);
        fb.draw_circle_shaded_aa(cx2, cy2, dot_r2, l_c, m_c, r_c, 255);
    }

    // Sculpted diagonal studio paintbrush casting soft shadow onto open center-right ivory bay
    let br_tip = (pm_q4(x, 476, size), pm_q4(y, 558, size));
    let br_fer0 = (pm_q4(x, 580, size), pm_q4(y, 494, size));
    let br_fer1 = (pm_q4(x, 658, size), pm_q4(y, 444, size));
    let br_end = (pm_q4(x, 884, size), pm_q4(y, 304, size));
    let br_r = pm_len_q4(34, size).max(9);
    let br_shx = pm_len_q4(18, size).max(5);
    let br_shy = pm_len_q4(34, size).max(10);

    // 1. Soft brush shadow on palette
    fb.draw_capsule_seg_aa(
        br_fer0.0 + br_shx,
        br_fer0.1 + br_shy,
        br_end.0 + br_shx,
        br_end.1 + br_shy,
        br_r,
        Color::rgb(34, 18, 56),
        62,
    );
    // 2. Polished walnut wood handle
    fb.draw_capsule_seg_grad_aa(
        br_fer1.0,
        br_fer1.1,
        br_end.0,
        br_end.1,
        br_r,
        Color::rgb(176, 110, 62),
        Color::rgb(88, 46, 22),
        255,
    );
    // 3. Crisp brushed-silver metallic ferrule with dark machined crimp collar
    fb.draw_capsule_seg_grad_aa(
        br_fer0.0,
        br_fer0.1,
        br_fer1.0,
        br_fer1.1,
        (br_r * 110) / 100,
        Color::rgb(248, 251, 255),
        Color::rgb(126, 138, 158),
        255,
    );
    let crimp_mid = ((br_fer0.0 + br_fer1.0) / 2, (br_fer0.1 + br_fer1.1) / 2);
    fb.draw_capsule_seg_aa(
        crimp_mid.0 - (br_r * 35) / 100,
        crimp_mid.1 - (br_r * 58) / 100,
        crimp_mid.0 + (br_r * 35) / 100,
        crimp_mid.1 + (br_r * 58) / 100,
        (br_r / 4).max(4),
        Color::rgb(78, 88, 106),
        148,
    );
    // 4. Tapered cyan-dipped bristle tip (`fill_triangle_aa` + rounded belly, normal `(0.52, 0.85)`)
    let p_dx = (br_r * 52) / 100;
    let p_dy = (br_r * 85) / 100;
    fb.fill_ellipse_aa(
        (br_tip.0 + br_fer0.0 * 2) / 3,
        (br_tip.1 + br_fer0.1 * 2) / 3,
        (br_r * 115) / 100,
        (br_r * 115) / 100,
        Color::rgb(18, 188, 228),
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
        Color::rgb(132, 238, 255),
        185,
    );

    draw_squircle_specular_overlay(fb, x, y, size, 56);
}

/// App 6: App Store — luminous Apple royal-cyan to deep cobalt gradient squircle with the
/// iconic 3 distinct overlapping SDF rounded sticks forming `'A'` (authentic cross-over drop
/// shadows + crisp break gap at intersections).
fn draw_icon_appstore(fb: &mut Framebuffer, x: usize, y: usize, size: usize) {
    fb.fill_squircle_apple_base(
        x,
        y,
        size,
        Color::rgb(32, 186, 255),
        Color::rgb(0, 102, 245),
        54,
        36,
    );
    if size < 14 {
        return;
    }

    let hw = pm_len_q4(42, size).max(10);
    let sh_dx = pm_len_q4(14, size).max(4);
    let sh_dy = pm_len_q4(28, size).max(8);
    let shadow_col = Color::rgb(4, 38, 128);
    let top_white = Color::rgb(255, 255, 255);
    let bot_white = Color::rgb(232, 245, 255);

    // Stick endpoints in Q4 subpixels
    let h_l0 = (pm_q4(x, 194, size), pm_q4(y, 636, size));
    let h_l1 = (pm_q4(x, 578, size), pm_q4(y, 636, size));
    let h_r0 = (pm_q4(x, 774, size), pm_q4(y, 636, size));
    let h_r1 = (pm_q4(x, 812, size), pm_q4(y, 636, size));

    let l_top = (pm_q4(x, 548, size), pm_q4(y, 206, size));
    let l_bot = (pm_q4(x, 254, size), pm_q4(y, 750, size));

    let r_top = (pm_q4(x, 452, size), pm_q4(y, 206, size));
    let r_bot = (pm_q4(x, 746, size), pm_q4(y, 750, size));

    // Soft downward ambient shadows beneath all 3 sticks
    fb.draw_capsule_seg_aa(h_l0.0 + sh_dx, h_l0.1 + sh_dy, h_l1.0 + sh_dx, h_l1.1 + sh_dy, hw, shadow_col, 62);
    fb.draw_capsule_seg_aa(h_r0.0 + sh_dx, h_r0.1 + sh_dy, h_r1.0 + sh_dx, h_r1.1 + sh_dy, hw, shadow_col, 62);
    fb.draw_capsule_seg_aa(l_top.0 + sh_dx, l_top.1 + sh_dy, l_bot.0 + sh_dx, l_bot.1 + sh_dy, hw, shadow_col, 62);
    fb.draw_capsule_seg_aa(r_top.0 + sh_dx, r_top.1 + sh_dy, r_bot.0 + sh_dx, r_bot.1 + sh_dy, hw, shadow_col, 62);

    // 1. Horizontal crossbar with iconic Apple break gap before right-leg cross-over
    fb.draw_capsule_seg_grad_aa(h_l0.0, h_l0.1, h_l1.0, h_l1.1, hw, top_white, bot_white, 255);
    fb.draw_capsule_seg_grad_aa(h_r0.0, h_r0.1, h_r1.0, h_r1.1, hw, top_white, bot_white, 255);

    // 2. Left leg `/` crossing OVER horizontal bar with crisp dark-cobalt overlap shadow seam
    fb.draw_capsule_seg_aa(
        pm_q4(x, 360, size),
        pm_q4(y, 558, size),
        pm_q4(x, 286, size),
        pm_q4(y, 692, size),
        (hw * 138) / 100,
        Color::rgb(4, 48, 156),
        118,
    );
    fb.draw_capsule_seg_grad_aa(l_top.0, l_top.1, l_bot.0, l_bot.1, hw, top_white, bot_white, 255);

    // 3. Right leg `\` crossing OVER left leg at apex with soft cross-over shadow seam
    fb.draw_capsule_seg_aa(
        pm_q4(x, 468, size),
        pm_q4(y, 236, size),
        pm_q4(x, 554, size),
        pm_q4(y, 392, size),
        (hw * 136) / 100,
        Color::rgb(4, 48, 156),
        122,
    );
    fb.draw_capsule_seg_grad_aa(r_top.0, r_top.1, r_bot.0, r_bot.1, hw, top_white, bot_white, 255);

    // Crisp luminous sheen along the top edge of the horizontal bar + unified specular overlay
    fb.draw_capsule_seg_aa(
        pm_q4(x, 210, size),
        pm_q4(y, 622, size),
        pm_q4(x, 560, size),
        pm_q4(y, 622, size),
        (hw * 26) / 100,
        Color::rgb(255, 255, 255),
        62,
    );
    draw_squircle_specular_overlay(fb, x, y, size, 60);
}

/// App 7: Settings — brushed-aluminum silver metallic squircle, deeper recessed dark circular
/// well, fine-toothed anodized concentric gear rings with anisotropic brushed-metal radial sheen,
/// 3-spoke cutouts, and deeply recessed inner axle shadow.
fn draw_icon_settings(fb: &mut Framebuffer, x: usize, y: usize, size: usize) {
    fb.fill_squircle_apple_base(
        x,
        y,
        size,
        Color::rgb(218, 224, 235),
        Color::rgb(138, 148, 166),
        72,
        36,
    );
    if size < 14 {
        return;
    }

    let s_q4 = (size as i64) * 16;
    let cx_q4 = (x as i64) * 16 + s_q4 / 2;
    let cy_q4 = (y as i64) * 16 + s_q4 / 2;
    let well_r = (s_q4 * 402) / 1000;

    // Deeper recessed dark circular well (`#181C24 -> #323946`) with crisp lower specular chamfer
    let cx2 = q4_to_half(cx_q4);
    let cy2 = q4_to_half(cy_q4);
    let well_r2 = q4_to_half(well_r).max(4);
    fb.draw_circle_aa_alpha(cx2, cy2 + 1, well_r2 + 1, color::WHITE, 86);
    fb.draw_circle_shaded_aa(
        cx2,
        cy2,
        well_r2,
        Color::rgb(16, 20, 28),
        Color::rgb(30, 35, 44),
        Color::rgb(54, 62, 74),
        252,
    );

    // Fine-toothed anodized 12-tooth SDF machined concentric gear + secondary recessed inner ring
    let r_tip = (s_q4 * 362) / 1000;
    let r_root = (s_q4 * 260) / 1000;
    let r_body = (s_q4 * 282) / 1000;
    let r_groove = (s_q4 * 244) / 1000;
    let r_rim_in = (s_q4 * 212) / 1000;
    let r_hub_out = (s_q4 * 144) / 1000;
    let r_hub_collar = (s_q4 * 102) / 1000;
    let r_bore = (s_q4 * 62) / 1000;
    let w_root = (s_q4 * 42) / 1000;
    let w_tip = (s_q4 * 22) / 1000;
    let spoke_hw = (s_q4 * 29 / 1000).max(9);
    let tooth_span = (r_tip - r_root).max(1);

    // Quadrant-I folded axes (0, 30, 60, 90 deg) span all 12 fine teeth symmetrically
    const TOOTH_AXES: [(i64, i64); 4] = [
        (16_384, 0),
        (14_189, 8_192),
        (8_192, 14_189),
        (0, 16_384),
    ];
    // 3 symmetric Y-spokes at 90, 210, 330 deg
    const SPOKE_AXES: [(i64, i64); 3] = [
        (0, 16_384),
        (-14_189, -8_192),
        (14_189, -8_192),
    ];

    let reach = r_tip + 24;
    let fb_w = fb.width();
    let fb_h = fb.height();
    let min_x = ((cx_q4 - reach).div_euclid(16)).max(0) as usize;
    let min_y = ((cy_q4 - reach).div_euclid(16)).max(0) as usize;
    let max_x = (((cx_q4 + reach).div_euclid(16) + 1).max(0) as usize).min(fb_w);
    let max_y = (((cy_q4 + reach).div_euclid(16) + 1).max(0) as usize).min(fb_h);
    let shade_den = (r_tip * 2).max(1);

    for py in min_y..max_y {
        let dy = (py as i64) * 16 + 8 - cy_q4;
        let ay = dy.abs();
        let dy2 = dy * dy;
        let grad_t = (((dy + r_tip).clamp(0, shade_den) * 255) / shade_den) as u8;
        let metal_base = if grad_t <= 128 {
            Color::rgb(248, 250, 254).lerp(Color::rgb(198, 208, 222), grad_t.saturating_mul(2))
        } else {
            Color::rgb(198, 208, 222)
                .lerp(Color::rgb(118, 132, 152), (grad_t - 128).saturating_mul(2))
        };

        for px in min_x..max_x {
            let dx = (px as i64) * 16 + 8 - cx_q4;
            let ax = dx.abs();
            let rp = fb::isqrt_u64((dx * dx + dy2) as u64) as i64;
            if rp > r_tip + 20 {
                continue;
            }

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
            let ry = (ax * best_u.1 - ay * best_u.0).abs() >> 14;

            let t_tooth = (rx - r_root).clamp(0, tooth_span);
            let hw = w_root - ((w_root - w_tip) * t_tooth) / tooth_span;
            let d_side = ry - hw;
            let d_tip = rx - r_tip;
            let d_root = r_root - rx;
            let d_tooth = if d_side > 0 && d_tip > 0 {
                fb::isqrt_u64((d_side * d_side + d_tip * d_tip) as u64) as i64
            } else {
                d_side.max(d_tip).max(d_root)
            };

            let d_outer = (rp - r_body).min(d_tooth);
            let d_annulus = (r_hub_out - rp).max(rp - r_rim_in);
            let mut d_spoke = i64::MAX;
            for &(sx, sy) in &SPOKE_AXES {
                let proj = (dx * sx + dy * sy) >> 14;
                let perp = (dx * sy - dy * sx).abs() >> 14;
                let ds = if proj >= 0 {
                    perp - spoke_hw
                } else {
                    fb::isqrt_u64((proj * proj + perp * perp) as u64) as i64 - spoke_hw
                };
                if ds < d_spoke {
                    d_spoke = ds;
                }
            }
            let d_cutout = d_annulus.max(-d_spoke);
            let d_bore = r_bore - rp;
            let sd = d_outer.max(-d_cutout).max(d_bore);

            let cov = sdf_cov_q4(sd);
            if cov == 0 {
                continue;
            }

            // Dual-lobe anisotropic brushed-metal radial sheen + concentric anodized rings
            let mut col = metal_base;
            if rp > 8 {
                let norm_r = ((rp * 142) / 100).max(1);
                let d_main = ((dx + dy).abs() * 255) / norm_r;
                let d_cross = ((dx - dy).abs() * 255) / norm_r;
                let sheen = (255 - d_main.clamp(0, 255)) as u8;
                let shadow_wedge = (255 - d_cross.clamp(0, 255)) as u8;
                col = color::WHITE.blend(col, (sheen as u16 * 54 / 255) as u8);
                col = Color::rgb(64, 76, 94).blend(col, (shadow_wedge as u16 * 32 / 255) as u8);
            }
            // Concentric machined outer groove & recessed inner axle collar
            if (rp - r_groove).abs() < 11 {
                col = Color::rgb(78, 90, 108).blend(col, 62);
            } else if rp > r_hub_collar && rp < r_hub_out - 4 {
                col = color::WHITE.blend(col, 52);
            } else if rp > r_bore + 6 && rp <= r_hub_collar {
                col = Color::rgb(68, 80, 98).blend(col, 54);
            }
            if (rp - r_rim_in).abs() < 11 || (rp - r_hub_out).abs() < 10 {
                col = Color::rgb(52, 64, 82).blend(col, 64);
            }
            if sd > -16 && dy < 0 {
                col = color::WHITE.blend(col, 82);
            }
            fb.blend_pixel(px, py, col, cov);
        }
    }

    // Deeper recessed inner axle shadow + crisp machined inner ring
    let bore_r2 = q4_to_half(r_bore).max(2);
    fb.draw_circle_shaded_aa(
        cx2,
        cy2,
        bore_r2,
        Color::rgb(8, 10, 16),
        Color::rgb(16, 20, 28),
        Color::rgb(36, 44, 56),
        250,
    );
    fb.draw_ring_aa(
        cx2,
        cy2,
        bore_r2 + 1,
        bore_r2.saturating_sub(1),
        Color::rgb(162, 176, 198),
        96,
    );

    draw_squircle_specular_overlay(fb, x, y, size, 74);
}

/// Renders a rounded gabled HomeKit house silhouette (wall box U gabled roof U optional right-slope
/// chimney) in a single pure-integer analytical SDF pass with vertical golden gradient shading.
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

    // Wall box center & half-extents (inset by cr for rounded corners)
    let box_cy = (eave_y + base_y_q4) / 2;
    let box_hx = (half_w_q4 - cr).max(4);
    let box_hy = (wall_h_q4 / 2 - cr).max(4);

    // Gabled roof triangle vertices (inset slightly by cr/2 for smooth rounded peak & eaves)
    let r_cr = (cr * 65) / 100;
    let t_top = (cx_q4, peak_y + r_cr);
    let t_left = (cx_q4 - eave_hw + r_cr, eave_y + r_cr / 2);
    let t_right = (cx_q4 + eave_hw - r_cr, eave_y + r_cr / 2);

    // Roof edge vectors for signed distance to symmetric roof triangle
    let slope_dx = t_right.0 - t_top.0;
    let slope_dy = t_right.1 - t_top.1;
    let slope_len = fb::isqrt_u64((slope_dx * slope_dx + slope_dy * slope_dy) as u64).max(1) as i64;

    // Optional right-slope HomeKit chimney box
    let chim_cx = cx_q4 + (half_w_q4 * 52) / 100;
    let chim_cy = peak_y + (roof_h_q4 * 46) / 100;
    let chim_hx = (half_w_q4 * 14 / 100).max(8);
    let chim_hy = (roof_h_q4 * 32 / 100).max(10);
    let chim_r = (cr * 45) / 100;

    let y_span = (base_y_q4 - peak_y).max(1);

    for py in min_y..max_y {
        let qy = (py as i64) * 16 + 8;
        let t_v = (((qy - peak_y) * 255) / y_span).clamp(0, 255) as u8;
        let col = top_col.lerp(bot_col, t_v);
        for px in min_x..max_x {
            let qx = (px as i64) * 16 + 8;

            // 1. Rounded house wall box SDF
            let bdx = (qx - cx_q4).abs() - box_hx;
            let bdy = (qy - box_cy).abs() - box_hy;
            let d_box = if bdx > 0 && bdy > 0 {
                fb::isqrt_u64((bdx * bdx + bdy * bdy) as u64) as i64 - cr
            } else {
                bdx.max(bdy) - cr
            };

            // 2. Symmetric gabled roof triangle SDF (folded across cx_q4)
            let fx = (qx - cx_q4).abs();
            let fy = qy - t_top.1;
            // Signed perpendicular distance to right slope line from (0, 0) to (slope_dx, slope_dy)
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

            // 3. Optional right-slope HomeKit chimney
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

/// App 8: Home / IoT — High-contrast Apple HomeKit: crisp cool-pearlescent squircle tile,
/// deep golden-amber to rich sunset-orange layered gabled house, warm-white architectural eaves
/// highlight, and clearly contrasted recessed doorway arch.
fn draw_icon_iot(fb: &mut Framebuffer, x: usize, y: usize, size: usize) {
    fb.fill_squircle_apple_base(
        x,
        y,
        size,
        Color::rgb(252, 254, 255),
        Color::rgb(228, 234, 244),
        48,
        26,
    );
    if size < 14 {
        return;
    }

    let cx_q4 = pm_q4(x, 500, size);
    let base_y = pm_q4(y, 810, size);

    // Subtle warm sunlit ambient aura behind house
    fb.draw_circle_radial_aa(
        q4_to_half(cx_q4),
        q4_to_half(pm_q4(y, 580, size)),
        q4_to_half(pm_len_q4(375, size)).max(6),
        Color::rgb(255, 214, 118),
        Color::rgb(255, 168, 48),
        44,
    );

    // Rich grounded cast shadow beneath outer HomeKit silhouette
    draw_homekit_house_sdf(
        fb,
        cx_q4,
        base_y + pm_len_q4(30, size),
        pm_len_q4(324, size),
        pm_len_q4(332, size),
        pm_len_q4(260, size),
        pm_len_q4(48, size),
        true,
        Color::rgb(140, 56, 0),
        Color::rgb(112, 42, 0),
        62,
    );

    // Layer 1 (Outer House): High-contrast golden-amber to rich sunset-orange with chimney
    draw_homekit_house_sdf(
        fb,
        cx_q4,
        base_y,
        pm_len_q4(324, size),
        pm_len_q4(332, size),
        pm_len_q4(260, size),
        pm_len_q4(48, size),
        true,
        Color::rgb(255, 178, 20),
        Color::rgb(232, 92, 0),
        252,
    );

    // Layer 2 (Middle Layered Roof/Wall Plane): Rich deep tangerine-sunset orange for crisp depth
    draw_homekit_house_sdf(
        fb,
        cx_q4,
        base_y,
        pm_len_q4(236, size),
        pm_len_q4(248, size),
        pm_len_q4(194, size),
        pm_len_q4(38, size),
        false,
        Color::rgb(255, 138, 0),
        Color::rgb(212, 68, 0),
        236,
    );

    // Crisp warm-white architectural eaves highlight along the outer gabled roof slopes
    let peak_x = cx_q4;
    let peak_y = base_y - pm_len_q4(332 + 252, size);
    let eave_y = base_y - pm_len_q4(322, size);
    let eave_hw = pm_len_q4(328, size);
    let eave_r = pm_len_q4(17, size).max(6);
    fb.draw_capsule_seg_aa(
        peak_x,
        peak_y,
        peak_x - eave_hw,
        eave_y,
        eave_r,
        Color::rgb(255, 248, 220),
        196,
    );
    fb.draw_capsule_seg_aa(
        peak_x,
        peak_y,
        peak_x + eave_hw,
        eave_y,
        eave_r,
        Color::rgb(255, 242, 204),
        175,
    );

    // Clearly contrasted recessed doorway arch (burnt-sienna recess frame + luminous warm-gold arch)
    let arch_w_r = pm_len_q4(84, size).max(16);
    let arch_top_y = pm_q4(y, 586, size);
    let arch_bot_y = base_y - pm_len_q4(14, size);
    fb.draw_capsule_seg_aa(
        cx_q4,
        arch_top_y,
        cx_q4,
        arch_bot_y,
        arch_w_r + pm_len_q4(22, size).max(6),
        Color::rgb(154, 48, 0),
        215,
    );
    fb.draw_capsule_seg_grad_aa(
        cx_q4,
        arch_top_y + pm_len_q4(10, size),
        cx_q4,
        arch_bot_y,
        arch_w_r,
        Color::rgb(255, 244, 178),
        Color::rgb(255, 198, 46),
        252,
    );

    draw_squircle_specular_overlay_light(fb, x, y, size, 52);
}

/// App 9: Browser / Chrome — pearlescent cool-white squircle, grounded wheel shadow,
/// refined 4x4 SSAA 3-wedge tangent aperture with razor-clean color seams, crisp white ring,
/// 3D off-center shaded blue center sphere, and unified pearlescent specular overlay.
pub fn draw_icon_chrome(fb: &mut Framebuffer, x: usize, y: usize, size: usize) {
    fb.fill_squircle_apple_base(
        x,
        y,
        size,
        Color::rgb(252, 253, 255),
        Color::rgb(225, 232, 243),
        48,
        26,
    );
    if size < 10 {
        return;
    }

    let cx8 = ((x * 2 + size) as i64) * 4;
    let cy8 = ((y * 2 + size) as i64) * 4;
    let r_out8 = (((size as i64) * 388 * 8) / 1000).max(24);
    let r_white8 = (r_out8 * 48) / 100;
    let r_blue8 = (r_out8 * 38) / 100;

    // Subtle grounded soft shadow under the Chrome wheel
    let cx2 = (x * 2 + size) as isize;
    let cy2 = (y * 2 + size) as isize;
    let r_out2 = ((size as isize) * 78 + 50) / 100;
    fb.draw_circle_aa_alpha(cx2, cy2 + 2, r_out2, Color::rgb(26, 40, 68), 48);

    let r_out_sq = r_out8 * r_out8;
    let r_white_sq = r_white8 * r_white8;
    let r_w_1000 = 1000 * r_white8;
    let seam_w = (r_out8 * 84).max(7000); // crisp subtle tangent fold shadow

    let red_top = Color::rgb(246, 76, 62);
    let red_bot = Color::rgb(216, 46, 34);
    let yel_top = Color::rgb(255, 206, 34);
    let yel_bot = Color::rgb(242, 166, 0);
    let grn_top = Color::rgb(60, 188, 92);
    let grn_bot = Color::rgb(38, 148, 68);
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
                                let sh = (((seam_w + s1) * 42) / seam_w) as u8;
                                Color::rgb(138, 84, 0).blend(col_yel, sh)
                            } else {
                                col_yel
                            }
                        } else if c2 >= 0 && c3 < 0 {
                            let s2 = 866 * dx + 500 * dy - r_w_1000;
                            if s2 > 0 {
                                col_yel
                            } else if -s2 < seam_w {
                                let sh = (((seam_w + s2) * 42) / seam_w) as u8;
                                Color::rgb(16, 86, 36).blend(col_grn, sh)
                            } else {
                                col_grn
                            }
                        } else {
                            let s3 = -866 * dx + 500 * dy - r_w_1000;
                            if s3 > 0 {
                                col_grn
                            } else if -s3 < seam_w {
                                let sh = (((seam_w + s3) * 42) / seam_w) as u8;
                                Color::rgb(136, 22, 18).blend(col_red, sh)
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

    // 3D off-center shaded blue center sphere + crisp white ring separation
    let r_blue2 = ((r_blue8 + 2) / 4).max(3) as isize;
    fb.draw_circle_shaded_aa(
        cx2,
        cy2,
        r_blue2,
        Color::rgb(126, 192, 255),
        Color::rgb(44, 130, 248),
        Color::rgb(18, 84, 206),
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
    let w = (h * 58 / 100).max(4);
    let gap = (h / 5).max(2);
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

/// Draws crisp analytical SDF rounded-stroke vector digits (`'0'..='9'` and `':'`) using pure
/// integer Q4 capsule segments (`draw_capsule_seg_aa`). Scales cleanly from `7px` to `48px+`.
pub fn draw_vector_digits_aa(
    fb: &mut Framebuffer,
    x: usize,
    y: usize,
    text: &str,
    digit_h: usize,
    color: Color,
) {
    let h = digit_h.max(7) as i64;
    let w = ((h * 58) / 100).max(4);
    let gap = (h / 5).max(2);
    let r_q4 = ((h * 16) * 10 / 100).clamp(10, 32);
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
            let dr = (r_q4 * 120) / 100;
            fb.fill_ellipse_aa(dx, (cy0 + cy1) / 2, dr, dr, color, 255);
            fb.fill_ellipse_aa(dx, (cy1 + cy2) / 2, dr, dr, color, 255);
            cx_q4 += (col_w + gap) * 16;
            continue;
        }
        let segs: u8 = match ch {
            '0' => 0b0111_111,
            '1' => 0b0000_110,
            '2' => 0b1011_011,
            '3' => 0b1001_111,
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
        let lx = cx_q4 + inset_q4;
        let rx = cx_q4 + w_q4 - inset_q4;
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

/// App 10: Messages (export kept as `draw_icon_qq` for caller compatibility) — Authentic Apple
/// Messages: vibrant emerald-green gradient squircle (`#5BF06F -> #17B83C`), soft downward cast
/// shadow, and sculpted glossy white SDF speech bubble with curved lower-left tail & ivory shading.
pub fn draw_icon_qq(fb: &mut Framebuffer, x: usize, y: usize, size: usize) {
    fb.fill_squircle_apple_base(
        x,
        y,
        size,
        Color::rgb(91, 240, 111),
        Color::rgb(23, 184, 60),
        56,
        36,
    );
    if size < 14 {
        return;
    }

    let cx_q4 = pm_q4(x, 500, size);
    let cy_q4 = pm_q4(y, 466, size);
    let rx_q4 = pm_len_q4(344, size).max(32);
    let ry_q4 = pm_len_q4(278, size).max(26);

    // Soft downward emerald-dark cast shadow beneath speech bubble & tail
    let sh_dy = pm_len_q4(38, size).max(10);
    fb.fill_ellipse_aa(cx_q4, cy_q4 + sh_dy, rx_q4, ry_q4, Color::rgb(6, 86, 26), 68);
    fb.fill_triangle_aa(
        (pm_q4(x, 212, size), pm_q4(y, 768, size) + sh_dy / 2),
        (pm_q4(x, 314, size), pm_q4(y, 622, size) + sh_dy / 2),
        (pm_q4(x, 456, size), pm_q4(y, 706, size) + sh_dy / 2),
        Color::rgb(6, 86, 26),
        56,
    );

    // Single-pass analytical SDF glossy white speech bubble (plump oval U smooth curved lower-left
    // speech tail carved softly on its outer flank for classic iOS 18 Messages silhouette)
    let tail_tip = (pm_q4(x, 206, size), pm_q4(y, 764, size));
    let tail_up = (pm_q4(x, 308, size), pm_q4(y, 588, size));
    let tail_rt = (pm_q4(x, 458, size), pm_q4(y, 704, size));
    let tail_r = pm_len_q4(18, size).max(6);
    // Subtle outer scoop circle carving the iconic curved lower-left Apple Messages tail sweep
    let scoop_x = pm_q4(x, 168, size);
    let scoop_y = pm_q4(y, 650, size);
    let scoop_r = pm_len_q4(114, size);

    let e0 = (tail_rt.0 - tail_tip.0, tail_rt.1 - tail_tip.1);
    let e1 = (tail_up.0 - tail_rt.0, tail_up.1 - tail_rt.1);
    let e2 = (tail_tip.0 - tail_up.0, tail_tip.1 - tail_up.1);
    let area2 = (e0.0 as i128) * ((tail_up.1 - tail_tip.1) as i128)
        - (e0.1 as i128) * ((tail_up.0 - tail_tip.0) as i128);
    let w_sign: i128 = if area2 >= 0 { 1 } else { -1 };

    let fb_w = fb.width();
    let fb_h = fb.height();
    let min_x = x.saturating_add(1).min(fb_w);
    let max_x = x.saturating_add(size.saturating_sub(1)).min(fb_w);
    let min_y = y.saturating_add(1).min(fb_h);
    let max_y = y.saturating_add(size.saturating_sub(1)).min(fb_h);
    let y_top = cy_q4 - ry_q4;
    let y_span = (tail_tip.1 - y_top).max(1);
    let top_col = Color::rgb(255, 255, 255);
    let bot_col = Color::rgb(232, 242, 236);

    for py in min_y..max_y {
        let qy = (py as i64) * 16 + 8;
        let dy = qy - cy_q4;
        let t_v = (((qy - y_top) * 255) / y_span).clamp(0, 255) as u8;
        let row_col = top_col.lerp(bot_col, t_v);
        let sdy = qy - scoop_y;
        for px in min_x..max_x {
            let qx = (px as i64) * 16 + 8;
            let dx = qx - cx_q4;

            // Main oval SDF
            let nx = (dx * 256) / rx_q4;
            let ny = (dy * 256) / ry_q4;
            let nr = fb::isqrt_u64((nx * nx + ny * ny) as u64) as i64;
            let d_oval = ((nr - 256) * ry_q4) / 256;

            // Curved lower-left speech tail SDF
            let c0 = ((e0.0 as i128) * ((qy - tail_tip.1) as i128)
                - (e0.1 as i128) * ((qx - tail_tip.0) as i128))
                * w_sign;
            let c1 = ((e1.0 as i128) * ((qy - tail_rt.1) as i128)
                - (e1.1 as i128) * ((qx - tail_rt.0) as i128))
                * w_sign;
            let c2 = ((e2.0 as i128) * ((qy - tail_up.1) as i128)
                - (e2.1 as i128) * ((qx - tail_up.0) as i128))
                * w_sign;
            let d2_0 = point_seg_dist2_q4(qx, qy, tail_tip.0, tail_tip.1, tail_rt.0, tail_rt.1);
            let d2_1 = point_seg_dist2_q4(qx, qy, tail_rt.0, tail_rt.1, tail_up.0, tail_up.1);
            let d2_2 = point_seg_dist2_q4(qx, qy, tail_up.0, tail_up.1, tail_tip.0, tail_tip.1);
            let dist_tri = fb::isqrt_u64(d2_0.min(d2_1).min(d2_2)) as i64;
            let d_tri = if c0 >= 0 && c1 >= 0 && c2 >= 0 {
                -dist_tri - tail_r
            } else {
                dist_tri - tail_r
            };
            let sdx = qx - scoop_x;
            let d_scoop = fb::isqrt_u64((sdx * sdx + sdy * sdy) as u64) as i64 - scoop_r;
            let d_tail = d_tri.max(-d_scoop);

            let sd = d_oval.min(d_tail);
            let cov = sdf_cov_q4(sd);
            if cov > 0 {
                let mut col = row_col;
                // Soft subtle 3D bottom-lip shading along the lower contour of the white speech bubble
                if sd > -28 && dy > (ry_q4 / 5) {
                    let lip_w = ((28 + sd).clamp(0, 28) * 76) / 28;
                    col = Color::rgb(168, 208, 184).blend(col, lip_w as u8);
                } else if sd > -20 && dy < -(ry_q4 / 5) {
                    col = color::WHITE.blend(col, 88);
                }
                fb.blend_pixel(px, py, col, cov);
            }
        }
    }

    // Subtle pearlescent upper dome highlight inside the white bubble + unified specular overlay
    fb.fill_ellipse_aa(
        cx_q4,
        cy_q4 - (ry_q4 * 34) / 100,
        (rx_q4 * 62) / 100,
        (ry_q4 * 30) / 100,
        color::WHITE,
        92,
    );
    draw_squircle_specular_overlay(fb, x, y, size, 60);
}

/// App 11: Media / Music — Authentic Apple Music: vivid coral-red to rose-magenta gradient
/// squircle (`#FF4E6B -> #FA233B -> #D81B60`), soft downward cast shadow, and sculpted white
/// SDF tilted beamed eighth-note (`♫`) with crisp balanced stem & beam weight.
pub fn draw_icon_media(fb: &mut Framebuffer, x: usize, y: usize, size: usize) {
    fb.fill_squircle_apple_base(
        x,
        y,
        size,
        Color::rgb(255, 78, 107),
        Color::rgb(216, 27, 96),
        60,
        36,
    );
    if size < 14 {
        return;
    }

    // Vibrant Apple Music `#FA233B` mid-glow warmth
    fb.draw_circle_radial_aa(
        q4_to_half(pm_q4(x, 500, size)),
        q4_to_half(pm_q4(y, 440, size)),
        q4_to_half(pm_len_q4(390, size)).max(6),
        Color::rgb(250, 35, 59),
        Color::rgb(232, 28, 86),
        74,
    );

    // Notehead, stem & top beam geometry in Q4 subpixel units (balanced stem/beam weight)
    let ln_cx = pm_q4(x, 314, size);
    let ln_cy = pm_q4(y, 718, size);
    let rn_cx = pm_q4(x, 638, size);
    let rn_cy = pm_q4(y, 650, size);
    let head_rx = pm_len_q4(106, size).max(16);
    let head_ry = pm_len_q4(78, size).max(12);

    let stem_r = pm_len_q4(28, size).max(8);
    let ls_x = pm_q4(x, 392, size);
    let ls_bot = pm_q4(y, 704, size);
    let ls_top = pm_q4(y, 296, size);
    let rs_x = pm_q4(x, 716, size);
    let rs_bot = pm_q4(y, 636, size);
    let rs_top = pm_q4(y, 228, size);

    // Angled sleek top beam corners flush with outer stem edges
    let beam_tl = (ls_x - stem_r, pm_q4(y, 274, size));
    let beam_tr = (rs_x + stem_r, pm_q4(y, 204, size));
    let beam_br = (rs_x + stem_r, pm_q4(y, 304, size));
    let beam_bl = (ls_x - stem_r, pm_q4(y, 374, size));

    // Soft downward cast shadow beneath entire beamed eighth-note
    let sh_dx = pm_len_q4(16, size).max(5);
    let sh_dy = pm_len_q4(34, size).max(9);
    let sh_col = Color::rgb(118, 10, 42);
    fill_tilted_ellipse_grad_aa(fb, ln_cx + sh_dx, ln_cy + sh_dy, head_rx, head_ry, -16, sh_col, sh_col, 72);
    fill_tilted_ellipse_grad_aa(fb, rn_cx + sh_dx, rn_cy + sh_dy, head_rx, head_ry, -16, sh_col, sh_col, 72);
    fb.draw_capsule_seg_aa(ls_x + sh_dx, ls_top + sh_dy, ls_x + sh_dx, ls_bot + sh_dy, stem_r, sh_col, 62);
    fb.draw_capsule_seg_aa(rs_x + sh_dx, rs_top + sh_dy, rs_x + sh_dx, rs_bot + sh_dy, stem_r, sh_col, 62);
    fb.fill_quad_aa(
        [
            (beam_tl.0 + sh_dx, beam_tl.1 + sh_dy),
            (beam_tr.0 + sh_dx, beam_tr.1 + sh_dy),
            (beam_br.0 + sh_dx, beam_br.1 + sh_dy),
            (beam_bl.0 + sh_dx, beam_bl.1 + sh_dy),
        ],
        sh_col,
        sh_col,
        66,
    );

    // Sculpted white tilted beamed eighth-note (`♫`)
    let note_top = Color::rgb(255, 255, 255);
    let note_bot = Color::rgb(252, 232, 238);
    fb.draw_capsule_seg_grad_aa(ls_x, ls_top, ls_x, ls_bot, stem_r, note_top, note_bot, 255);
    fb.draw_capsule_seg_grad_aa(rs_x, rs_top, rs_x, rs_bot, stem_r, note_top, note_bot, 255);

    // Angled balanced top beam with sleek rounded upper/lower corners
    fb.fill_quad_aa([beam_tl, beam_tr, beam_br, beam_bl], note_top, note_bot, 255);
    let cap_r = pm_len_q4(18, size).max(6);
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

    // Two tilted elliptical noteheads with soft vertical ivory-rose shading
    fill_tilted_ellipse_grad_aa(fb, ln_cx, ln_cy, head_rx, head_ry, -16, note_top, note_bot, 255);
    fill_tilted_ellipse_grad_aa(fb, rn_cx, rn_cy, head_rx, head_ry, -16, note_top, note_bot, 255);

    draw_squircle_specular_overlay(fb, x, y, size, 60);
}

/// App 12: Calendar — exact 24% sibling superellipse squircle rendered in a single fringe-free
/// pass (vibrant coral-red header with generous `"DEC"` breathing room + soft drop shadow seam
/// onto warm pearlescent white card, zero heavy bottom lip, and optically centered bold date).
pub fn draw_icon_calendar(fb: &mut Framebuffer, x: usize, y: usize, size: usize) {
    if size < 14 {
        draw_squircle_base(
            fb,
            x,
            y,
            size,
            Color::rgb(255, 82, 72),
            Color::rgb(240, 243, 248),
            true,
        );
        return;
    }

    let r = squircle_radius(size);
    let shadow_dy = (size / 18).clamp(1, 3);
    let shadow_spread = (size / 14).clamp(1, 4);
    fb.draw_squircle_shadow_aa(x, y, size, size, r, shadow_dy, shadow_spread, 76);

    let hdr_h = ((size * 33) / 100).max(6);
    let hdr_den = hdr_h.saturating_sub(1).max(1);
    let card_h = size.saturating_sub(hdr_h).max(1);
    let card_den = card_h.saturating_sub(1).max(1);
    let hdr_top = Color::rgb(255, 88, 76);
    let hdr_bot = Color::rgb(224, 38, 36);
    let card_top = Color::rgb(255, 254, 252);
    let card_bot = Color::rgb(236, 240, 247);
    let gloss_h = (size * 42 / 100).max(1);
    let fb_w = fb.width();
    let fb_h = fb.height();

    for ry in 0..size {
        let py = y + ry;
        if py >= fb_h {
            break;
        }
        let mut row_col = if ry < hdr_h {
            hdr_top.lerp(hdr_bot, ((ry * 255) / hdr_den) as u8)
        } else {
            card_top.lerp(card_bot, (((ry - hdr_h) * 255) / card_den) as u8)
        };
        // Crisp crimson seam + soft drop shadow falling onto the warm white card
        if ry == hdr_h {
            row_col = Color::rgb(176, 30, 30).blend(row_col, 128);
        } else if ry == hdr_h + 1 {
            row_col = Color::rgb(78, 56, 62).blend(row_col, 42);
        } else if ry == hdr_h + 2 {
            row_col = Color::rgb(96, 86, 98).blend(row_col, 16);
        }
        if ry < gloss_h {
            let sheen = (((gloss_h - ry) * 22) / gloss_h) as u8;
            row_col = color::WHITE.blend(row_col, sheen);
        }

        let in_y = ry < r || ry + r >= size;
        let ly = if ry < r { ry } else { size - 1 - ry };
        for rx in 0..size {
            let px = x + rx;
            if px >= fb_w {
                break;
            }
            let cov = if in_y && (rx < r || rx + r >= size) {
                let lx = if rx < r { rx } else { size - 1 - rx };
                fb::squircle_corner_cov_4x4(r, lx, ly)
            } else {
                255
            };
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
        core::str::from_utf8(&buf).unwrap_or("25")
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
        // Generous vertical breathing room inside vibrant coral-red header
        let mon_px = ((hdr_h * 62) / 100).clamp(8, 12) as u16;
        let mw = crate::gfx::ttf::text_width_px(mon, mon_px);
        if mw + 6 < size {
            let mx = x + size.saturating_sub(mw) / 2;
            let my = y + hdr_h.saturating_sub(mon_px as usize) / 2;
            crate::gfx::ttf::draw_str(fb, mx, my + 1, mon, mon_px, Color::rgb(138, 18, 22), size);
            crate::gfx::ttf::draw_str(fb, mx, my, mon, mon_px, color::WHITE, size);
        }
    }

    let body_y = y + hdr_h + 2;
    let body_h = size.saturating_sub(hdr_h + 4);
    let fg = Color::rgb(26, 30, 38);

    if size >= 30 && has_ttf {
        // Optically centered crisp bold date digits with balanced top & bottom margin
        let max_fit_h = ((body_h * 88) / 100).max(14);
        let px_s = ((size * 48) / 100).clamp(15, 34).min(max_fit_h) as u16;
        let tw = crate::gfx::ttf::text_width_px(day_str, px_s);
        let tx = x + size.saturating_sub(tw + 1) / 2;
        let ty = body_y + body_h.saturating_sub(px_s as usize) / 2;
        crate::gfx::ttf::draw_str(fb, tx, ty, day_str, px_s, fg, size);
        crate::gfx::ttf::draw_str(fb, tx.saturating_add(1), ty, day_str, px_s, fg, size);
    } else {
        // Crisp analytical SDF vector digits at compact sizes (< 30px) or when TTF is absent
        let dh = ((body_h * 74) / 100).clamp(7, 24);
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

/// Desktop `Macintosh HD` — 3D perspective brushed-aluminum drive enclosure with angled top deck,
/// bright 1px chamfered front bevel, dark brushed front face, recessed slot, and glowing emerald LED.
fn draw_icon_disk(fb: &mut Framebuffer, x: usize, y: usize, size: usize) {
    if size < 12 {
        return;
    }

    // Soft grounded desktop drop shadow beneath drive footprint
    let sh_y = y + (size * 68) / 100;
    let sh_h = ((size * 22) / 100).max(4);
    fb.draw_squircle_shadow_aa(
        x + (size * 6) / 100,
        sh_y,
        size.saturating_sub((size * 12) / 100),
        sh_h,
        (size / 10).max(3),
        (size / 18).max(1),
        (size / 12).max(2),
        84,
    );

    // 3D perspective angled silver aluminum top casing (`fill_quad_aa`: `#F0F4FA -> #C2CCD9`)
    let tl = (pm_q4(x, 148, size), pm_q4(y, 206, size));
    let tr = (pm_q4(x, 852, size), pm_q4(y, 206, size));
    let br = (pm_q4(x, 948, size), pm_q4(y, 624, size));
    let bl = (pm_q4(x, 52, size), pm_q4(y, 624, size));
    fb.fill_quad_aa(
        [tl, tr, br, bl],
        Color::rgb(240, 244, 250),
        Color::rgb(194, 204, 217),
        255,
    );

    // Sleek brushed diagonal aluminum specular sheen across top deck
    fb.fill_quad_aa(
        [
            (pm_q4(x, 210, size), pm_q4(y, 216, size)),
            (pm_q4(x, 495, size), pm_q4(y, 216, size)),
            (pm_q4(x, 345, size), pm_q4(y, 616, size)),
            (pm_q4(x, 114, size), pm_q4(y, 616, size)),
        ],
        color::WHITE,
        Color::rgb(242, 247, 254),
        58,
    );
    // Crisp top rear chamfer highlight
    fb.draw_capsule_seg_aa(
        pm_q4(x, 168, size),
        pm_q4(y, 212, size),
        pm_q4(x, 832, size),
        pm_q4(y, 212, size),
        pm_len_q4(10, size).max(4),
        color::WHITE,
        160,
    );

    // Dark brushed anodized aluminum front face (`#8A94A4 -> #606A7A`)
    let fx = x + (size * 5) / 100;
    let fw = size.saturating_sub((size * 10) / 100).max(8);
    let fy = y + (size * 62) / 100;
    let fh = ((size * 23) / 100).max(6);
    let fr = (fh / 3).clamp(2, 5);
    fb.fill_rounded_gradient_v(
        fx,
        fy,
        fw,
        fh,
        fr,
        Color::rgb(138, 148, 164),
        Color::rgb(96, 106, 122),
    );
    fb.draw_rounded_rect_outline_alpha(fx, fy, fw, fh, fr, Color::rgb(40, 48, 60), 92);

    // Razor-crisp metallic chamfered front bevel separating top deck from front face
    fb.draw_capsule_seg_aa(
        pm_q4(x, 76, size),
        pm_q4(y, 622, size),
        pm_q4(x, 924, size),
        pm_q4(y, 622, size),
        pm_len_q4(12, size).max(5),
        Color::rgb(254, 255, 255),
        238,
    );
    fb.draw_capsule_seg_aa(
        pm_q4(x, 84, size),
        pm_q4(y, 638, size),
        pm_q4(x, 916, size),
        pm_q4(y, 638, size),
        pm_len_q4(8, size).max(4),
        Color::rgb(64, 72, 86),
        104,
    );

    // Dark recessed drive slot on left-center of front face
    let slot_y = pm_q4(y, 738, size);
    let slot_r = pm_len_q4(20, size).max(6);
    fb.draw_capsule_seg_aa(
        pm_q4(x, 168, size),
        slot_y + 8,
        pm_q4(x, 646, size),
        slot_y + 8,
        slot_r,
        Color::rgb(196, 206, 222),
        74,
    );
    fb.draw_capsule_seg_aa(
        pm_q4(x, 168, size),
        slot_y,
        pm_q4(x, 646, size),
        slot_y,
        slot_r,
        Color::rgb(22, 26, 34),
        248,
    );

    // Refined subtle emerald activity LED with tight lens halo
    let led_x2 = q4_to_half(pm_q4(x, 822, size));
    let led_y2 = q4_to_half(slot_y);
    let led_r2 = q4_to_half(pm_len_q4(32, size)).max(2);
    fb.draw_circle_radial_aa(
        led_x2,
        led_y2,
        led_r2 + 2,
        Color::rgb(52, 238, 160),
        Color::rgb(16, 185, 129),
        82,
    );
    fb.draw_circle_shaded_aa(
        led_x2,
        led_y2,
        led_r2,
        Color::rgb(228, 255, 244),
        Color::rgb(56, 228, 156),
        Color::rgb(12, 138, 88),
        255,
    );
}

/// Desktop / Finder `Pictures` — Pearlescent squircle with 8 elongated translucent capsule petals
/// rotated in 8 pure-integer directions with multiply-style overlapping jewel hues (Apple Photos).
fn draw_icon_pictures(fb: &mut Framebuffer, x: usize, y: usize, size: usize) {
    fb.fill_squircle_apple_base(
        x,
        y,
        size,
        Color::rgb(252, 254, 255),
        Color::rgb(228, 235, 245),
        48,
        26,
    );
    if size < 14 {
        return;
    }

    let cx_q4 = pm_q4(x, 500, size);
    let cy_q4 = pm_q4(y, 500, size);
    let r_in = pm_len_q4(142, size);
    let r_out = pm_len_q4(274, size);
    let pw = pm_len_q4(100, size).max(11);

    const PETALS: [(i32, Color); 8] = [
        (270, Color::rgb(255, 138, 0)),   // Top: Warm Orange
        (315, Color::rgb(255, 212, 0)),   // NE: Apple Yellow
        (0, Color::rgb(76, 217, 100)),    // East: Fresh Green
        (45, Color::rgb(42, 201, 222)),   // SE: Aqua Teal
        (90, Color::rgb(22, 139, 255)),   // South: Azure Blue
        (135, Color::rgb(110, 92, 230)),  // SW: Vivid Indigo
        (180, Color::rgb(198, 68, 252)),  // West: Orchid Purple
        (225, Color::rgb(255, 59, 92)),   // NW: Coral Red
    ];

    for &(deg, col) in &PETALS {
        let ca = cos_q14(deg);
        let sa = sin_q14(deg);
        let x0 = cx_q4 + ((r_in * ca) >> 14);
        let y0 = cy_q4 + ((r_in * sa) >> 14);
        let x1 = cx_q4 + ((r_out * ca) >> 14);
        let y1 = cy_q4 + ((r_out * sa) >> 14);
        draw_capsule_seg_multiply_aa(fb, x0, y0, x1, y1, pw, col, 224);
    }

    // Crisp luminous white center eyelet
    let eye_r = pm_len_q4(52, size).max(8);
    fb.fill_ellipse_aa(cx_q4, cy_q4, eye_r, eye_r, color::WHITE, 232);
    draw_squircle_specular_overlay_light(fb, x, y, size, 52);
}

fn draw_icon_trash(fb: &mut Framebuffer, x: usize, y: usize, size: usize, filled: bool) {
    draw_icon_trash_state(fb, x, y, size, filled);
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

/// Silky-smooth `14x16` 8-bit antialiased Apple silhouette alpha-mask for the macOS menu bar
/// (refined tapered leaf separation, ultra-clean bite curve, symmetric lower lobes, zero jaggies).
pub fn draw_wmos_emblem(fb: &mut Framebuffer, x: usize, y: usize, col: Color) {
    const MASK_14X16: [[u8; 14]; 16] = [
        [0, 0, 0, 0, 0, 0, 0, 0, 72, 198, 42, 0, 0, 0],
        [0, 0, 0, 0, 0, 0, 18, 196, 255, 178, 12, 0, 0, 0],
        [0, 0, 0, 0, 0, 0, 136, 254, 192, 24, 0, 0, 0, 0],
        [0, 0, 0, 0, 0, 0, 148, 72, 0, 0, 0, 0, 0, 0],
        [0, 0, 44, 182, 240, 206, 122, 126, 210, 242, 176, 38, 0, 0],
        [0, 88, 242, 255, 255, 255, 246, 246, 255, 255, 255, 224, 58, 0],
        [28, 224, 255, 255, 255, 255, 255, 255, 255, 255, 232, 108, 4, 0],
        [78, 252, 255, 255, 255, 255, 255, 255, 255, 242, 108, 0, 0, 0],
        [94, 255, 255, 255, 255, 255, 255, 255, 255, 230, 82, 0, 0, 0],
        [74, 252, 255, 255, 255, 255, 255, 255, 255, 248, 138, 10, 0, 0],
        [28, 224, 255, 255, 255, 255, 255, 255, 255, 255, 252, 196, 36, 0],
        [0, 138, 254, 255, 255, 255, 255, 255, 255, 255, 255, 242, 70, 0],
        [0, 44, 222, 255, 255, 255, 255, 255, 255, 255, 255, 212, 28, 0],
        [0, 0, 102, 248, 255, 255, 255, 255, 255, 255, 242, 92, 0, 0],
        [0, 0, 14, 146, 248, 252, 192, 192, 252, 248, 142, 12, 0, 0],
        [0, 0, 0, 18, 104, 140, 32, 32, 140, 104, 16, 0, 0, 0],
    ];
    let ox = x.saturating_sub(1);
    let oy = y.saturating_sub(1);
    let bright = (col.r as u16 + col.g as u16 + col.b as u16) > 380;

    if bright {
        for (row, r_mask) in MASK_14X16.iter().enumerate() {
            let py = oy + row + 1;
            for (c, &a) in r_mask.iter().enumerate() {
                if a > 0 {
                    let sh = ((a as u16) * 64 / 255) as u8;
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

/// Authentic macOS Control Center double toggle-slider micro-icon (`14x12`, crisp AA).
pub fn draw_cc_icon(fb: &mut Framebuffer, x: usize, y: usize, col: Color) {
    fb.draw_rounded_rect_outline_alpha(x, y + 1, 14, 5, 2, col, 228);
    fb.fill_ellipse_aa(
        ((x + 3) as i64) * 16 + 4,
        ((y + 3) as i64) * 16 + 8,
        24,
        24,
        col,
        245,
    );
    fb.draw_rounded_rect_outline_alpha(x, y + 7, 14, 5, 2, col, 228);
    fb.fill_ellipse_aa(
        ((x + 10) as i64) * 16 + 12,
        ((y + 9) as i64) * 16 + 8,
        24,
        24,
        col,
        245,
    );
}

/// Authentic macOS Spotlight magnifying glass micro-icon (`12x12`, analytical SDF ring + handle).
pub fn draw_search_icon(fb: &mut Framebuffer, x: usize, y: usize, col: Color) {
    let cx_q4 = ((x + 4) as i64) * 16 + 12;
    let cy_q4 = ((y + 4) as i64) * 16 + 12;
    let bright = (col.r as u16 + col.g as u16 + col.b as u16) > 380;
    if bright {
        fb.draw_arc_aa(cx_q4, cy_q4 + 16, 54, 10, (256, 0), (256, 0), true, Color::rgb(0, 0, 0), 64);
        fb.draw_capsule_seg_aa(
            cx_q4 + 42,
            cy_q4 + 58,
            ((x + 11) as i64) * 16 + 4,
            ((y + 12) as i64) * 16 + 4,
            11,
            Color::rgb(0, 0, 0),
            64,
        );
    }
    fb.draw_arc_aa(cx_q4, cy_q4, 54, 10, (256, 0), (256, 0), true, col, 242);
    fb.draw_capsule_seg_aa(
        cx_q4 + 42,
        cy_q4 + 42,
        ((x + 11) as i64) * 16 + 4,
        ((y + 11) as i64) * 16 + 4,
        11,
        col,
        245,
    );
}

/// Sleek mini desktop monitor micro-icon (`14x11`, crisp AA bezel + SDF stand stem & foot).
pub fn draw_desktop_mini_icon(fb: &mut Framebuffer, x: usize, y: usize, col: Color) {
    fb.draw_rounded_rect_outline_alpha(x, y, 14, 9, 2, col, 226);
    fb.fill_rounded_rect_alpha(x + 2, y + 2, 10, 5, 1, col, 64);
    let mid_x = ((x + 7) as i64) * 16;
    fb.draw_capsule_seg_aa(mid_x, ((y + 8) as i64) * 16 + 8, mid_x, ((y + 10) as i64) * 16 + 6, 9, col, 228);
    fb.draw_capsule_seg_aa(
        ((x + 4) as i64) * 16 + 8,
        ((y + 10) as i64) * 16 + 8,
        ((x + 9) as i64) * 16 + 8,
        ((y + 10) as i64) * 16 + 8,
        8,
        col,
        238,
    );
}

/// Authentic 3-arc rounded-cap analytical SDF Wi-Fi signal micro-icon (`13x10`) + AA center dot.
pub fn draw_wifi_icon(fb: &mut Framebuffer, x: usize, y: usize, active: bool, col: Color) {
    let alpha = if active { 242u8 } else { 96u8 };
    let cx_q4 = ((x + 6) as i64) * 16 + 8;
    let cy_q4 = ((y + 8) as i64) * 16 + 8;

    // 3 concentric 90-degree upward arcs with exact rounded endcaps
    fb.draw_arc_aa(cx_q4, cy_q4, 124, 10, (-181, -181), (181, -181), false, col, alpha);
    fb.draw_arc_aa(cx_q4, cy_q4, 86, 10, (-181, -181), (181, -181), false, col, alpha);
    fb.draw_arc_aa(cx_q4, cy_q4, 48, 10, (-181, -181), (181, -181), false, col, alpha);
    fb.fill_ellipse_aa(cx_q4, cy_q4, 17, 17, col, alpha);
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

/// Crisp `24x11` AA rounded battery shell, smooth terminal nub, and proportional charge fill
/// (Apple red `<= 20%`, amber `<= 40%`, monochrome `41..=79%`, emerald green `>= 80%`).
#[allow(dead_code)]
pub fn draw_battery_icon_aa(fb: &mut Framebuffer, x: usize, y: usize, pct: u8, col: Color) {
    // Outer translucent shell (`21x11`, r=3) + subtle interior trough
    fb.fill_rounded_rect_alpha(x + 1, y + 1, 19, 9, 2, col, 24);
    fb.draw_rounded_rect_outline_alpha(x, y, 21, 11, 3, col, 222);

    // Smooth AA positive terminal nub on the right edge (`x + 22..24`)
    fb.draw_capsule_seg_aa(
        ((x + 22) as i64) * 16 + 6,
        ((y + 3) as i64) * 16 + 12,
        ((x + 22) as i64) * 16 + 6,
        ((y + 7) as i64) * 16 + 4,
        11,
        col,
        208,
    );

    let clamped = pct.min(100) as usize;
    if clamped > 0 {
        let fill_w = ((17 * clamped + 50) / 100).clamp(2, 17);
        let fill_col = if clamped <= 20 {
            Color::rgb(255, 59, 48)
        } else if clamped <= 40 {
            Color::rgb(255, 196, 12)
        } else if clamped >= 80 {
            Color::rgb(52, 199, 89)
        } else {
            col
        };
        fb.fill_rounded_rect_alpha(x + 2, y + 2, fill_w, 7, 2, fill_col, 248);
        if fill_w >= 5 {
            fb.fill_rect_alpha(x + 3, y + 2, fill_w - 2, 1, color::WHITE, 64);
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
        let alpha = if i < active { 242u8 } else { 76u8 };
        fb.draw_capsule_seg_aa(bx_q4, top_q4, bx_q4, bot_q4, 15, col, alpha);
    }
}

/// Crisp `16x10` AA rounded mini keyboard micro-icon with subtle key dots and spacebar capsule.
#[allow(dead_code)]
pub fn draw_mini_keyboard_icon_aa(fb: &mut Framebuffer, x: usize, y: usize, col: Color) {
    fb.fill_rounded_rect_alpha(x + 1, y + 1, 14, 8, 2, col, 26);
    fb.draw_rounded_rect_outline_alpha(x, y, 16, 10, 2, col, 228);

    // Upper keycap row (5 crisp subtle dots)
    let r1_y = ((y + 3) as i64) * 16;
    for i in 0..5usize {
        let kx = ((x + 3 + i * 2) as i64) * 16 + (i as i64) * 8;
        fb.fill_ellipse_aa(kx, r1_y, 11, 10, col, 210);
    }
    // Middle keycap row (4 crisp subtle dots)
    let r2_y = ((y + 5) as i64) * 16 + 4;
    for i in 0..4usize {
        let kx = ((x + 4 + i * 2) as i64) * 16 + (i as i64) * 8;
        fb.fill_ellipse_aa(kx, r2_y, 11, 10, col, 210);
    }
    // Smooth AA spacebar capsule
    let sp_y = ((y + 7) as i64) * 16 + 10;
    fb.draw_capsule_seg_aa(
        ((x + 5) as i64) * 16,
        sp_y,
        ((x + 11) as i64) * 16,
        sp_y,
        9,
        col,
        228,
    );
}

/// Optically centered (`cx + 1`) analytical SDF rounded-corner play triangle (`fill_rounded_triangle_aa`).
#[allow(dead_code)]
pub fn draw_play_tri_aa(fb: &mut Framebuffer, cx: usize, cy: usize, half_h: usize, col: Color) {
    let hh = half_h.max(2) as i64;
    let ocx = ((cx.saturating_add(1)) as i64) * 16 + 8;
    let ocy = (cy as i64) * 16 + 8;
    let cr = ((hh * 16 * 22) / 100).max(8);
    let p0 = (ocx - hh * 12 + cr, ocy - hh * 14 + cr);
    let p1 = (ocx + hh * 13 - cr, ocy);
    let p2 = (ocx - hh * 12 + cr, ocy + hh * 14 - cr);
    fb.fill_rounded_triangle_aa(p0, p1, p2, cr, col, 250);
}

/// Two crisp analytical SDF rounded vertical pause bars (`draw_capsule_seg_aa`).
#[allow(dead_code)]
pub fn draw_pause_bars_aa(fb: &mut Framebuffer, cx: usize, cy: usize, half_h: usize, col: Color) {
    let hh = half_h.max(2) as i64;
    let cx_q4 = (cx as i64) * 16 + 8;
    let cy_q4 = (cy as i64) * 16 + 8;
    let r_q4 = ((hh * 16 * 26) / 100).max(11);
    let dx = ((r_q4 * 185) / 100).max(20);
    let span = (hh * 16 - r_q4).max(8);
    fb.draw_capsule_seg_aa(cx_q4 - dx, cy_q4 - span, cx_q4 - dx, cy_q4 + span, r_q4, col, 250);
    fb.draw_capsule_seg_aa(cx_q4 + dx, cy_q4 - span, cx_q4 + dx, cy_q4 + span, r_q4, col, 250);
}

/// Crisp analytical SDF double play-triangles (`>>`) using `fill_rounded_triangle_aa`.
#[allow(dead_code)]
pub fn draw_next_glyph_aa(fb: &mut Framebuffer, cx: usize, cy: usize, half_h: usize, col: Color) {
    let hh = half_h.max(2) as i64;
    let cx_q4 = (cx as i64) * 16 + 8;
    let cy_q4 = (cy as i64) * 16 + 8;
    let cr = ((hh * 16 * 18) / 100).max(7);
    let tri_w = (hh * 17).max(28);
    let tri_hh = (hh * 12).max(20);

    for offset in [-tri_w / 2, tri_w / 2] {
        let bx = cx_q4 + offset;
        let p0 = (bx - tri_w / 2 + cr, cy_q4 - tri_hh + cr);
        let p1 = (bx + tri_w / 2 - cr, cy_q4);
        let p2 = (bx - tri_w / 2 + cr, cy_q4 + tri_hh - cr);
        fb.fill_rounded_triangle_aa(p0, p1, p2, cr, col, 250);
    }
}

/// Sleek compact `10x10` translucent frosted macOS curved alias badge (`alpha=215`, subtle
/// light pearlescent border, crisp dark arrow), anchored cleanly to the lower-left of `(x, y, size)`
/// so desktop shortcut artwork (clock dials, weather clouds, gauges) stays unobstructed.
#[allow(dead_code)]
pub fn draw_alias_arrow_aa(fb: &mut Framebuffer, x: usize, y: usize, size: usize) {
    let sz = size.clamp(9, 10);
    let bx = x;
    let by = y.saturating_add(size.saturating_sub(sz));
    let r = 3usize;

    // Subtle soft shadow + translucent frosted rounded badge (`alpha=215`) + light border
    fb.fill_rounded_rect_alpha(bx, by + 1, sz, sz, r, Color::rgb(0, 0, 0), 46);
    fb.fill_rounded_rect_alpha(bx, by, sz, sz, r, Color::rgb(248, 250, 255), 215);
    fb.draw_rounded_rect_outline_alpha(bx, by, sz, sz, r, Color::rgb(255, 255, 255), 165);
    fb.draw_rounded_rect_outline_alpha(bx, by, sz, sz, r, Color::rgb(154, 166, 186), 92);

    // Crisp dark curved macOS alias arrow sweeping cleanly from lower-left to upper-right
    let arrow_col = Color::rgb(24, 30, 42);
    let stroke_r = pm_len_q4(68, sz).max(8);
    let p0 = (pm_q4(bx, 250, sz), pm_q4(by, 760, sz));
    let p1 = (pm_q4(bx, 295, sz), pm_q4(by, 385, sz));
    let p2 = (pm_q4(bx, 645, sz), pm_q4(by, 360, sz));
    fb.draw_quad_bezier_aa(p0, p1, p2, stroke_r, arrow_col, 248);

    // Crisp right-pointing triangular arrowhead anchored at upper-right end of curve
    let tip = (pm_q4(bx, 830, sz), pm_q4(by, 355, sz));
    let wing_top = (pm_q4(bx, 545, sz), pm_q4(by, 175, sz));
    let wing_bot = (pm_q4(bx, 555, sz), pm_q4(by, 545, sz));
    fb.fill_triangle_aa(tip, wing_top, wing_bot, arrow_col, 255);
}

/// Crisp analytical SDF `x` close glyph using two `draw_capsule_seg_aa` strokes.
#[allow(dead_code)]
pub fn draw_close_x_aa(fb: &mut Framebuffer, cx: usize, cy: usize, half: usize, col: Color) {
    let h = half.max(2) as i64;
    let cx_q4 = (cx as i64) * 16 + 8;
    let cy_q4 = (cy as i64) * 16 + 8;
    let d_q4 = h * 16;
    let r_q4 = ((d_q4 * 22) / 100).max(11);
    fb.draw_capsule_seg_aa(cx_q4 - d_q4, cy_q4 - d_q4, cx_q4 + d_q4, cy_q4 + d_q4, r_q4, col, 248);
    fb.draw_capsule_seg_aa(cx_q4 - d_q4, cy_q4 + d_q4, cx_q4 + d_q4, cy_q4 - d_q4, r_q4, col, 248);
}

/// Authentic macOS Sequoia tapered translucent metallic wire-mesh wastebasket (`has_items`: when
/// true, 2 subtle folded crisp white paper corners peek cleanly out of the dark interior cavity).
#[allow(dead_code)]
pub fn draw_icon_trash_state(
    fb: &mut Framebuffer,
    x: usize,
    y: usize,
    size: usize,
    has_items: bool,
) {
    if size < 14 {
        return;
    }

    let cx_q4 = pm_q4(x, 500, size);
    let top_y = pm_q4(y, 200, size);
    let bot_y = pm_q4(y, 872, size);
    let top_hw = pm_len_q4(334, size);
    let bot_hw = pm_len_q4(232, size);
    let rim_ry = pm_len_q4(76, size).max(16);

    // Grounded soft elliptical desktop drop shadow
    fb.fill_ellipse_aa(
        cx_q4,
        bot_y + pm_len_q4(26, size),
        (bot_hw * 136) / 100,
        pm_len_q4(82, size),
        Color::rgb(0, 0, 0),
        44,
    );
    fb.fill_ellipse_aa(
        cx_q4,
        bot_y + pm_len_q4(12, size),
        (bot_hw * 112) / 100,
        pm_len_q4(54, size),
        Color::rgb(0, 0, 0),
        72,
    );

    // Dark recessed elliptical interior cavity at top of basket
    fb.fill_ellipse_aa(cx_q4, top_y, top_hw, rim_ry, Color::rgb(58, 66, 80), 220);
    fb.fill_ellipse_aa(
        cx_q4,
        top_y + rim_ry / 6,
        (top_hw * 86) / 100,
        (rim_ry * 72) / 100,
        Color::rgb(30, 36, 46),
        205,
    );

    // When `has_items == true`, sculpted curled crisp white/ivory paper scraps peek cleanly out
    if has_items {
        // Left curled white paper scrap with crisp fold shading
        fb.fill_triangle_aa(
            (pm_q4(x, 258, size), pm_q4(y, 218, size)),
            (pm_q4(x, 372, size), pm_q4(y, 70, size)),
            (pm_q4(x, 534, size), pm_q4(y, 224, size)),
            Color::rgb(254, 255, 255),
            255,
        );
        fb.fill_triangle_aa(
            (pm_q4(x, 372, size), pm_q4(y, 70, size)),
            (pm_q4(x, 440, size), pm_q4(y, 222, size)),
            (pm_q4(x, 534, size), pm_q4(y, 224, size)),
            Color::rgb(206, 218, 234),
            232,
        );
        // Center curled paper fold tucked between outer scraps
        fb.fill_triangle_aa(
            (pm_q4(x, 424, size), pm_q4(y, 226, size)),
            (pm_q4(x, 508, size), pm_q4(y, 126, size)),
            (pm_q4(x, 608, size), pm_q4(y, 226, size)),
            Color::rgb(240, 245, 252),
            244,
        );
        // Right folded cream-white paper scrap
        fb.fill_triangle_aa(
            (pm_q4(x, 466, size), pm_q4(y, 228, size)),
            (pm_q4(x, 634, size), pm_q4(y, 96, size)),
            (pm_q4(x, 742, size), pm_q4(y, 218, size)),
            Color::rgb(250, 248, 242),
            252,
        );
        fb.fill_triangle_aa(
            (pm_q4(x, 634, size), pm_q4(y, 96, size)),
            (pm_q4(x, 592, size), pm_q4(y, 224, size)),
            (pm_q4(x, 742, size), pm_q4(y, 218, size)),
            Color::rgb(202, 212, 226),
            222,
        );
        // Crumpled paper volume visible softly behind translucent upper wire mesh
        fb.fill_ellipse_aa(
            pm_q4(x, 495, size),
            pm_q4(y, 358, size),
            pm_len_q4(182, size),
            pm_len_q4(114, size),
            Color::rgb(246, 248, 252),
            138,
        );
    }

    // Sculpted AA tapered translucent metallic body (`fill_quad_aa`)
    let tl = (cx_q4 - top_hw, top_y);
    let tr = (cx_q4 + top_hw, top_y);
    let br = (cx_q4 + bot_hw, bot_y);
    let bl = (cx_q4 - bot_hw, bot_y);
    fb.fill_quad_aa(
        [tl, tr, br, bl],
        Color::rgb(228, 234, 244),
        Color::rgb(154, 166, 184),
        166,
    );
    // Cylindrical left-side metallic light reflection highlight strip
    fb.fill_quad_aa(
        [
            (cx_q4 - (top_hw * 78) / 100, top_y + rim_ry / 2),
            (cx_q4 - (top_hw * 36) / 100, top_y + rim_ry / 2),
            (cx_q4 - (bot_hw * 36) / 100, bot_y),
            (cx_q4 - (bot_hw * 78) / 100, bot_y),
        ],
        color::WHITE,
        Color::rgb(230, 238, 250),
        74,
    );

    // Crisper AA tapered vertical wire-mesh ribs + dual-lit curved horizontal mesh hoops
    let rib_r = pm_len_q4(10, size).max(4);
    for step in [-68i64, -34, 0, 34, 68] {
        let tx = cx_q4 + (top_hw * step) / 100;
        let bx = cx_q4 + (bot_hw * step) / 100;
        let ty = top_y + ((rim_ry * (100 - step.abs())) / 120);
        fb.draw_capsule_seg_aa(tx, ty, bx, bot_y, rib_r, Color::rgb(70, 80, 98), 148);
        fb.draw_capsule_seg_aa(
            tx + rib_r,
            ty,
            bx + rib_r,
            bot_y,
            (rib_r * 72) / 100,
            Color::rgb(242, 248, 255),
            106,
        );
    }
    for row_frac in [32i64, 56, 78] {
        let ry_q4 = top_y + ((bot_y - top_y) * row_frac) / 100;
        let hw_row = top_hw - ((top_hw - bot_hw) * row_frac) / 100;
        let sag = (rim_ry * 65) / 100;
        fb.draw_quad_bezier_aa(
            (cx_q4 - hw_row, ry_q4),
            (cx_q4, ry_q4 + sag),
            (cx_q4 + hw_row, ry_q4),
            rib_r,
            Color::rgb(86, 98, 118),
            142,
        );
        fb.draw_quad_bezier_aa(
            (cx_q4 - hw_row, ry_q4 - rib_r / 2),
            (cx_q4, ry_q4 + sag - rib_r / 2),
            (cx_q4 + hw_row, ry_q4 - rib_r / 2),
            (rib_r * 65) / 100,
            Color::rgb(242, 248, 255),
            76,
        );
    }

    // Crisp metallic tapered side rails
    let side_r = pm_len_q4(14, size).max(5);
    fb.draw_capsule_seg_aa(tl.0, tl.1, bl.0, bl.1, side_r, Color::rgb(236, 242, 250), 215);
    fb.draw_capsule_seg_aa(tr.0, tr.1, br.0, br.1, side_r, Color::rgb(142, 152, 168), 215);

    // Smooth metallic bottom base ring & polished aluminum elliptical top rim
    let rim_r = pm_len_q4(20, size).max(7);
    fb.fill_ellipse_aa(cx_q4, bot_y, bot_hw, (rim_ry * 48) / 100, Color::rgb(176, 186, 202), 232);
    // Back upper rim arc
    fb.draw_quad_bezier_aa(
        tl,
        (cx_q4, top_y - (rim_ry * 115) / 100),
        tr,
        (rim_r * 78) / 100,
        Color::rgb(200, 210, 224),
        235,
    );
    // Front bright polished aluminum rim lip
    fb.draw_quad_bezier_aa(
        tl,
        (cx_q4, top_y + (rim_ry * 120) / 100),
        tr,
        rim_r,
        Color::rgb(246, 250, 255),
        252,
    );
    fb.draw_quad_bezier_aa(
        (tl.0, tl.1 + rim_r / 2),
        (cx_q4, top_y + (rim_ry * 124) / 100 + rim_r / 2),
        (tr.0, tr.1 + rim_r / 2),
        (rim_r * 45) / 100,
        Color::rgb(122, 134, 152),
        155,
    );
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
// v83.0.0 Apple SF-Style Analytical SDF Micro-Glyphs & Self-Test
// ============================================================================

/// SF-style crescent moon glyph (Focus / Do Not Disturb) via single-pass two-disc SDF subtraction.
#[allow(dead_code)]
pub fn draw_moon_icon_aa(fb: &mut Framebuffer, x: usize, y: usize, size: usize, col: Color) {
    let sz = size.max(8);
    let fb_w = fb.width();
    let fb_h = fb.height();
    if fb_w == 0 || fb_h == 0 {
        return;
    }
    let cx = pm_q4(x, 480, sz);
    let cy = pm_q4(y, 520, sz);
    let r_out = pm_len_q4(400, sz).max(28);
    let cut_x = pm_q4(x, 665, sz);
    let cut_y = pm_q4(y, 375, sz);
    let r_cut = pm_len_q4(345, sz).max(24);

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
            let cov = sdf_cov_q4(sd);
            if cov > 0 {
                let eff = mul_alpha(cov, 248);
                fb.blend_pixel(px, py, col, eff);
            }
        }
    }
}

/// SF-style Night Shift micro-glyph: 8 warm radial SDF sun rays wrapping a crisp crescent core.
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

    // 8 crisp radial SDF sun-ray capsules around the outer perimeter
    let r_in = pm_len_q4(335, sz);
    let r_out = pm_len_q4(445, sz);
    let ray_hw = pm_len_q4(42, sz).max(7);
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
            240,
        );
    }

    // Crisp circular outer halo ring enclosing a crescent moon core (authentic Night Shift symbol)
    let core_r = pm_len_q4(248, sz).max(20);
    let ring_hw = pm_len_q4(36, sz).max(6);
    fb.draw_arc_aa(cx, cy, core_r, ring_hw, (256, 0), (256, 0), true, col, 224);

    let cut_x = cx + pm_len_q4(102, sz);
    let cut_y = cy - pm_len_q4(54, sz);
    let cut_r = pm_len_q4(202, sz).max(16);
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
            let cov = sdf_cov_q4(sd);
            if cov > 0 {
                fb.blend_pixel(px, py, col, mul_alpha(cov, 248));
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

/// Crisp SF-style padlock glyph (smooth U-shackle arc + rounded lock body with keyhole cutout).
#[allow(dead_code)]
pub fn draw_lock_icon_aa(fb: &mut Framebuffer, x: usize, y: usize, size: usize, col: Color) {
    let sz = size.max(10);
    let fb_w = fb.width();
    let fb_h = fb.height();
    if fb_w == 0 || fb_h == 0 {
        return;
    }

    // Top semicircular U-shackle + vertical legs descending cleanly into the lock body
    let cx = pm_q4(x, 500, sz);
    let sh_cy = pm_q4(y, 355, sz);
    let sh_r = pm_len_q4(175, sz).max(18);
    let sh_hw = pm_len_q4(50, sz).max(8);
    fb.draw_arc_aa(cx, sh_cy, sh_r, sh_hw, (-256, 0), (256, 0), false, col, 246);
    let leg_bot = pm_q4(y, 480, sz);
    fb.draw_capsule_seg_aa(cx - sh_r, sh_cy, cx - sh_r, leg_bot, sh_hw, col, 246);
    fb.draw_capsule_seg_aa(cx + sh_r, sh_cy, cx + sh_r, leg_bot, sh_hw, col, 246);

    // Single-pass SDF rounded lock body with crisp center keyhole cutout at `size >= 14`
    let body_cy = pm_q4(y, 685, sz);
    let body_hx = pm_len_q4(310, sz).max(28);
    let body_hy = pm_len_q4(215, sz).max(22);
    let body_r = pm_len_q4(72, sz).max(12);
    let inner_hx = (body_hx - body_r).max(4);
    let inner_hy = (body_hy - body_r).max(4);
    let key_cy = pm_q4(y, 660, sz);
    let key_r = pm_len_q4(54, sz).max(8);
    let slot_bot = pm_q4(y, 765, sz);
    let slot_hw = pm_len_q4(24, sz).max(5);
    let cut_keyhole = sz >= 14;

    let min_x = x.min(fb_w);
    let max_x = x.saturating_add(sz).min(fb_w);
    let min_y = ((body_cy - body_hy - 20).div_euclid(16)).max(0) as usize;
    let max_y = (((body_cy + body_hy + 20).div_euclid(16) + 1).max(0) as usize).min(fb_h);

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
            let cov = sdf_cov_q4(sd);
            if cov > 0 {
                fb.blend_pixel(px, py, col, mul_alpha(cov, 250));
            }
        }
    }
}

/// Self-test for WMOS v83.0.0 Apple Release-Grade icon craft:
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
    fb.fill_squircle_apple_base(
        x,
        y,
        sz,
        Color::rgb(68, 184, 255),
        Color::rgb(20, 102, 232),
        56,
        34,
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
    fb.fill_squircle_apple_base(
        x,
        y,
        sz,
        Color::rgb(174, 148, 130),
        Color::rgb(116, 92, 76),
        56,
        30,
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
    fb.fill_squircle_apple_base(
        x,
        y,
        sz,
        Color::rgb(60, 192, 252),
        Color::rgb(20, 96, 224),
        54,
        34,
    );
    if sz < 12 {
        return;
    }

    // Glowing warm golden sun orb behind cloud
    let sx2 = q4_to_half(pm_q4(x, 626, sz));
    let sy2 = q4_to_half(pm_q4(y, 354, sz));
    fb.draw_circle_radial_aa(
        sx2,
        sy2,
        q4_to_half(pm_len_q4(295, sz)).max(5),
        Color::rgb(255, 246, 178),
        Color::rgb(252, 206, 28),
        98,
    );
    fb.draw_circle_shaded_aa(
        sx2,
        sy2,
        q4_to_half(pm_len_q4(180, sz)).max(4),
        Color::rgb(255, 253, 210),
        Color::rgb(255, 218, 56),
        Color::rgb(245, 146, 10),
        255,
    );

    // Grounded soft sky shadow beneath puffy cumulus cloud
    fb.fill_ellipse_aa(
        pm_q4(x, 492, sz),
        pm_q4(y, 706, sz),
        pm_len_q4(298, sz),
        pm_len_q4(94, sz),
        Color::rgb(12, 48, 128),
        74,
    );
    // Multi-lobe shaded white cumulus cloud
    fb.draw_circle_shaded_aa(
        q4_to_half(pm_q4(x, 344, sz)),
        q4_to_half(pm_q4(y, 586, sz)),
        q4_to_half(pm_len_q4(146, sz)).max(4),
        Color::rgb(255, 255, 255),
        Color::rgb(242, 247, 255),
        Color::rgb(198, 216, 242),
        252,
    );
    fb.draw_circle_shaded_aa(
        q4_to_half(pm_q4(x, 514, sz)),
        q4_to_half(pm_q4(y, 512, sz)),
        q4_to_half(pm_len_q4(180, sz)).max(5),
        Color::rgb(255, 255, 255),
        Color::rgb(248, 251, 255),
        Color::rgb(206, 224, 246),
        255,
    );
    fb.draw_circle_shaded_aa(
        q4_to_half(pm_q4(x, 662, sz)),
        q4_to_half(pm_q4(y, 598, sz)),
        q4_to_half(pm_len_q4(134, sz)).max(4),
        Color::rgb(254, 255, 255),
        Color::rgb(234, 243, 254),
        Color::rgb(188, 208, 236),
        250,
    );
    fb.draw_capsule_seg_grad_aa(
        pm_q4(x, 326, sz),
        pm_q4(y, 628, sz),
        pm_q4(x, 666, sz),
        pm_q4(y, 628, sz),
        pm_len_q4(108, sz).max(14),
        Color::rgb(252, 254, 255),
        Color::rgb(194, 214, 240),
        252,
    );
    fb.draw_capsule_seg_aa(
        pm_q4(x, 316, sz),
        pm_q4(y, 696, sz),
        pm_q4(x, 676, sz),
        pm_q4(y, 696, sz),
        pm_len_q4(24, sz).max(6),
        Color::rgb(154, 184, 224),
        96,
    );

    draw_squircle_specular_overlay(fb, x, y, sz, 58);
}

fn draw_suite_maps(fb: &mut Framebuffer, x: usize, y: usize, sz: usize) {
    fb.fill_squircle_apple_base(
        x,
        y,
        sz,
        Color::rgb(248, 246, 238),
        Color::rgb(228, 224, 212),
        48,
        24,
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
    fb.fill_squircle_apple_base(
        x,
        y,
        sz,
        Color::rgb(252, 254, 255),
        Color::rgb(228, 235, 245),
        48,
        26,
    );
    if sz < 12 {
        return;
    }

    let cx_q4 = pm_q4(x, 500, sz);
    let cy_q4 = pm_q4(y, 500, sz);
    let r_in = pm_len_q4(142, sz);
    let r_out = pm_len_q4(274, sz);
    let pw = pm_len_q4(100, sz).max(11);

    const PETALS: [(i32, Color); 8] = [
        (270, Color::rgb(255, 138, 0)),
        (315, Color::rgb(255, 212, 0)),
        (0, Color::rgb(76, 217, 100)),
        (45, Color::rgb(42, 201, 222)),
        (90, Color::rgb(22, 139, 255)),
        (135, Color::rgb(110, 92, 230)),
        (180, Color::rgb(198, 68, 252)),
        (225, Color::rgb(255, 59, 92)),
    ];

    for &(deg, col) in &PETALS {
        let ca = cos_q14(deg);
        let sa = sin_q14(deg);
        let x0 = cx_q4 + ((r_in * ca) >> 14);
        let y0 = cy_q4 + ((r_in * sa) >> 14);
        let x1 = cx_q4 + ((r_out * ca) >> 14);
        let y1 = cy_q4 + ((r_out * sa) >> 14);
        draw_capsule_seg_multiply_aa(fb, x0, y0, x1, y1, pw, col, 228);
    }

    let eye_r = pm_len_q4(52, sz).max(7);
    fb.fill_ellipse_aa(cx_q4, cy_q4, eye_r, eye_r, color::WHITE, 236);
    draw_squircle_specular_overlay_light(fb, x, y, sz, 52);
}

fn draw_suite_preview(fb: &mut Framebuffer, x: usize, y: usize, sz: usize) {
    fb.fill_squircle_apple_base(
        x,
        y,
        sz,
        Color::rgb(46, 134, 248),
        Color::rgb(16, 62, 168),
        64,
        34,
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
    fb.fill_squircle_apple_base(
        x,
        y,
        sz,
        Color::rgb(40, 44, 54),
        Color::rgb(14, 16, 22),
        88,
        32,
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
    fb.fill_squircle_apple_base(
        x,
        y,
        sz,
        Color::rgb(232, 238, 246),
        Color::rgb(164, 174, 190),
        54,
        34,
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
    fb.fill_squircle_apple_base(
        x,
        y,
        sz,
        Color::rgb(44, 212, 166),
        Color::rgb(12, 134, 120),
        58,
        34,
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
    fb.fill_squircle_apple_base(
        x,
        y,
        sz,
        Color::rgb(82, 98, 124),
        Color::rgb(34, 44, 64),
        76,
        34,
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
    fb.fill_squircle_apple_base(
        x,
        y,
        sz,
        Color::rgb(252, 254, 255),
        Color::rgb(220, 234, 248),
        52,
        28,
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
