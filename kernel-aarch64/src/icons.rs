//! Unified Zero-Alloc Apple-Grade UI Icon & System Micro-Glyph Renderer (`#![no_std]`, pure integer).
//!
//! Single source of truth shared by both `ui.rs` (6-icon macOS Dock & menu bar) and `apps_ui.rs`
//! (Desktop/Tablet/Phone Docks, status bars, and iOS SpringBoard). All primitives operate on
//! arbitrary `B8G8R8X8` (`0x00RRGGBB`) framebuffer slices using Q4 (`1/16` px) analytical signed
//! distance fields (SDF) with 256-level anti-aliasing, zero heap allocation, and zero panics on
//! degenerate or truncated slices.

use core::cell::UnsafeCell;

use crate::ui::{
    blend_pixel, draw_aa_line_slice, draw_outer_shadow_slice, fill_circle_aa_slice, isqrt_u64,
    lerp_color, lerp_u8, rounded_rect_coverage, squircle_rect_coverage,
};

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
fn q14_mul(v: i64, trig_q14: i64) -> i64 {
    let prod = v * trig_q14;
    if prod >= 0 {
        (prod + 8_192) / 16_384
    } else {
        (prod - 8_192) / 16_384
    }
}

/// Smooth 1.5px (`[-12..+12]` Q4) analytical SDF anti-aliasing coverage (`0..=255`).
#[inline]
pub(crate) fn sdf_cov_q4(sd_q4: i64) -> u8 {
    if sd_q4 <= -12 {
        255
    } else if sd_q4 >= 12 {
        0
    } else {
        (((12 - sd_q4) * 255 + 12) / 24) as u8
    }
}

#[inline]
fn effective_height(fb_len: usize, fb_w: usize, fb_h: usize) -> usize {
    if fb_w == 0 || fb_h == 0 || fb_len == 0 {
        0
    } else {
        fb_h.min(fb_len / fb_w)
    }
}

#[inline]
pub(crate) fn squircle_radius(size: usize) -> usize {
    ((size * 24) / 100).max(5).min(size / 2).max(1)
}

#[inline]
fn blend_px_slice(
    fb: &mut [u32],
    stride: usize,
    eff_h: usize,
    x: usize,
    y: usize,
    color: u32,
    alpha: u8,
) {
    if alpha == 0 || x >= stride || y >= eff_h {
        return;
    }
    let idx = y * stride + x;
    if idx < fb.len() {
        fb[idx] = blend_pixel(fb[idx], color, alpha);
    }
}

/// Luminous multiply-style translucent blend for overlapping stained-glass petals (Apple Photos).
#[inline]
fn blend_pixel_luminous_multiply(dst: u32, src: u32, alpha: u8) -> u32 {
    if alpha == 0 {
        return dst;
    }
    let dr = (dst >> 16) & 0xFF;
    let dg = (dst >> 8) & 0xFF;
    let db = dst & 0xFF;
    let sr = (src >> 16) & 0xFF;
    let sg = (src >> 8) & 0xFF;
    let sb = src & 0xFF;

    let mr = (dr * sr + 127) / 255;
    let mg = (dg * sg + 127) / 255;
    let mb = (db * sb + 127) / 255;

    // 78% pure multiply + 22% vibrant source so overlaps glow like jewel-toned glass
    let tr = (mr * 78 + sr * 22 + 50) / 100;
    let tg = (mg * 78 + sg * 22 + 50) / 100;
    let tb = (mb * 78 + sb * 22 + 50) / 100;
    let target = (tr << 16) | (tg << 8) | tb;
    blend_pixel(dst, target, alpha)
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

/// Directional curved 1px inner specular rim (smooth `0..68%` top specular taper, subtle `ly=1`
/// top sub-lip highlight, and `72..100%` dark bottom inner bevel) matching Apple Sequoia geometry.
#[allow(clippy::too_many_arguments)]
pub fn stroke_squircle_apple_rim_slice(
    fb: &mut [u32],
    fb_w: usize,
    fb_h: usize,
    x: usize,
    y: usize,
    size: usize,
    rim_top_alpha: u8,
    rim_side_alpha: u8,
) {
    let eff_h = effective_height(fb.len(), fb_w, fb_h);
    if eff_h == 0 || size < 6 || x >= fb_w || y >= eff_h {
        return;
    }
    let rad = squircle_radius(size);
    let ir = rad.saturating_sub(1);
    let x1 = x.saturating_add(size).min(fb_w);
    let y1 = y.saturating_add(size).min(eff_h);
    let denom = size.saturating_sub(1);
    let rim_top_end = ((size * 68) / 100).max(1);
    let rim_mid = ((size * 34) / 100).max(1);
    let bot_start = ((size * 72) / 100).min(denom);
    let bot_span = denom.saturating_sub(bot_start).max(1);

    for py in y..y1 {
        let ly = py - y;
        let row = py * fb_w;
        let spec_a = if ly < rim_top_end {
            if ly <= rim_mid {
                lerp_u8(rim_top_alpha, rim_side_alpha, ly, rim_mid)
            } else {
                lerp_u8(
                    rim_side_alpha,
                    0,
                    ly - rim_mid,
                    rim_top_end.saturating_sub(rim_mid).max(1),
                )
            }
        } else {
            0
        };
        let bevel_a = if ly >= bot_start {
            lerp_u8(0, 42, ly - bot_start, bot_span)
        } else {
            0
        };

        for px in x..x1 {
            let lx = px - x;
            let out_cov = squircle_rect_coverage(lx, ly, size, size, rad);
            if out_cov == 0 {
                continue;
            }
            let in_cov = if lx >= 1 && ly >= 1 && lx + 1 < size && ly + 1 < size {
                squircle_rect_coverage(lx - 1, ly - 1, size - 2, size - 2, ir)
            } else {
                0
            };
            let rim = out_cov.saturating_sub(in_cov);
            let idx = row + px;
            if rim > 0 {
                if spec_a > 0 {
                    let eff = ((spec_a as u32 * rim as u32 + 127) / 255) as u8;
                    if eff > 0 {
                        fb[idx] = blend_pixel(fb[idx], 0xFFFFFF, eff);
                    }
                }
                if bevel_a > 0 {
                    let eff = ((bevel_a as u32 * rim as u32 + 127) / 255) as u8;
                    if eff > 0 {
                        fb[idx] = blend_pixel(fb[idx], 0x020610, eff);
                    }
                }
            } else if ly == 1 && lx >= rad && lx + rad < size && rim_top_alpha > 0 {
                let sub_lip = rim_top_alpha / 4;
                if sub_lip > 0 {
                    fb[idx] = blend_pixel(fb[idx], 0xFFFFFF, sub_lip);
                }
            }
        }
    }
}

/// Renders an Apple macOS `n=4` superellipse squircle icon base (`24%` radius) with grounded soft
/// drop shadow, smooth vertical gradient, quadratic radial crystal dome gloss (`alpha=28..34`),
/// and smooth `0..68%` top specular rim taper + `72..100%` bottom bevel.
#[allow(clippy::too_many_arguments)]
pub fn fill_squircle_apple_base_slice(
    fb: &mut [u32],
    fb_w: usize,
    fb_h: usize,
    x: usize,
    y: usize,
    size: usize,
    top_color: u32,
    bot_color: u32,
    rim_top_alpha: u8,
    rim_side_alpha: u8,
) {
    let eff_h = effective_height(fb.len(), fb_w, fb_h);
    if eff_h == 0 || size < 8 || x >= fb_w || y >= eff_h {
        return;
    }
    let rad = squircle_radius(size);
    let spread = (size / 9).clamp(2, 4);
    let dy = (size / 18).clamp(1, 2);
    draw_outer_shadow_slice(fb, fb_w, eff_h, x, y, size, size, rad, true, spread, dy, 84);

    let x1 = x.saturating_add(size).min(fb_w);
    let y1 = y.saturating_add(size).min(eff_h);
    let den = size.saturating_sub(1).max(1);
    let gloss_h = ((size * 45) / 100).max(1);
    let gloss_h_sq = (gloss_h * gloss_h) as u32;
    let cx2 = size as i64 - 1;
    let cx2_sq = (cx2 * cx2).max(1);
    let avg_luma = (pixel_luma(top_color) + pixel_luma(bot_color)) / 2;
    let gloss_alpha: u32 = if avg_luma < 120 { 34 } else { 28 };

    for py in y..y1 {
        let ly = py - y;
        let grad_col = lerp_color(top_color, bot_color, ly, den);
        let v_factor = if ly < gloss_h {
            let v_rem = (gloss_h - ly) as u32;
            (v_rem * v_rem * 255) / gloss_h_sq
        } else {
            0
        };
        let row = py * fb_w;
        for px in x..x1 {
            let lx = px - x;
            let cov = squircle_rect_coverage(lx, ly, size, size, rad);
            if cov == 0 {
                continue;
            }
            let col = if v_factor > 0 {
                let dx2 = ((lx as i64) * 2 - cx2).abs();
                let h_sq = ((dx2 * dx2 * 255) / cx2_sq) as u32;
                let h_factor = 255u32.saturating_sub((h_sq * 128) / 255);
                let ga = ((gloss_alpha * v_factor * h_factor + 32_512) / (255 * 255)) as u8;
                if ga > 0 {
                    blend_pixel(grad_col, 0xFFFFFF, ga)
                } else {
                    grad_col
                }
            } else {
                grad_col
            };
            let idx = row + px;
            fb[idx] = blend_pixel(fb[idx], col, cov);
        }
    }

    stroke_squircle_apple_rim_slice(fb, fb_w, eff_h, x, y, size, rim_top_alpha, rim_side_alpha);
}

/// Q4 (`1/16` px) analytical SDF rounded capsule segment with smooth 256-level anti-aliasing.
#[allow(clippy::too_many_arguments)]
pub fn draw_capsule_seg_slice(
    fb: &mut [u32],
    fb_w: usize,
    fb_h: usize,
    x0_q4: i64,
    y0_q4: i64,
    x1_q4: i64,
    y1_q4: i64,
    half_w_q4: i64,
    color: u32,
    alpha: u8,
) {
    let eff_h = effective_height(fb.len(), fb_w, fb_h);
    if eff_h == 0 || half_w_q4 <= 0 || alpha == 0 {
        return;
    }
    draw_aa_line_slice(fb, fb_w, eff_h, x0_q4, y0_q4, x1_q4, y1_q4, half_w_q4, color, alpha);
}

/// Analytical SDF rounded capsule segment composited with luminous multiply-style overlap.
#[allow(clippy::too_many_arguments)]
fn draw_capsule_seg_multiply_slice(
    fb: &mut [u32],
    fb_w: usize,
    fb_h: usize,
    x0_q4: i64,
    y0_q4: i64,
    x1_q4: i64,
    y1_q4: i64,
    half_w_q4: i64,
    color: u32,
    alpha: u8,
) {
    let eff_h = effective_height(fb.len(), fb_w, fb_h);
    if eff_h == 0 || half_w_q4 <= 0 || alpha == 0 {
        return;
    }
    let pad = (half_w_q4 + 24) / 16 + 1;
    let min_x = ((x0_q4.min(x1_q4) / 16) - pad).max(0) as usize;
    let min_y = ((y0_q4.min(y1_q4) / 16) - pad).max(0) as usize;
    let max_x = (((x0_q4.max(x1_q4) / 16) + pad + 1).max(0) as usize).min(fb_w);
    let max_y = (((y0_q4.max(y1_q4) / 16) + pad + 1).max(0) as usize).min(eff_h);

    for py in min_y..max_y {
        let qy = (py as i64) * 16 + 8;
        let row = py * fb_w;
        for px in min_x..max_x {
            let qx = (px as i64) * 16 + 8;
            let d2 = point_seg_dist2_q4(qx, qy, x0_q4, y0_q4, x1_q4, y1_q4);
            let dist = isqrt_u64(d2) as i64;
            let cov = sdf_cov_q4(dist - half_w_q4) as u32;
            if cov > 0 {
                let eff = ((alpha as u32 * cov + 127) / 255) as u8;
                let idx = row + px;
                fb[idx] = blend_pixel_luminous_multiply(fb[idx], color, eff);
            }
        }
    }
}

/// Q4 analytical SDF circular arc with exact rounded endcaps (`0 deg = +X`, `90 deg = +Y`).
#[allow(clippy::too_many_arguments)]
pub fn draw_arc_aa_slice(
    fb: &mut [u32],
    fb_w: usize,
    fb_h: usize,
    cx_q4: i64,
    cy_q4: i64,
    radius_q4: i64,
    start_deg: i32,
    end_deg: i32,
    half_w_q4: i64,
    color: u32,
    alpha: u8,
) {
    let eff_h = effective_height(fb.len(), fb_w, fb_h);
    if eff_h == 0 || radius_q4 < 0 || half_w_q4 <= 0 || alpha == 0 {
        return;
    }
    let span = (end_deg - start_deg).abs().min(360);
    let mid_deg = (start_deg + end_deg) / 2;
    let half_span = (span / 2).clamp(0, 180);

    let ux = cos_q14(mid_deg);
    let uy = sin_q14(mid_deg);
    let cos_a = cos_q14(half_span);
    let sin_a = sin_q14(half_span);
    let end_x = (radius_q4 * cos_a) >> 14;
    let end_y = (radius_q4 * sin_a) >> 14;

    let reach = radius_q4 + half_w_q4 + 24;
    let min_x = ((cx_q4 - reach) / 16).max(0) as usize;
    let min_y = ((cy_q4 - reach) / 16).max(0) as usize;
    let max_x = (((cx_q4 + reach + 15) / 16).max(0) as usize).min(fb_w);
    let max_y = (((cy_q4 + reach + 15) / 16).max(0) as usize).min(eff_h);

    for py in min_y..max_y {
        let dy = (py as i64) * 16 + 8 - cy_q4;
        let row = py * fb_w;
        for px in min_x..max_x {
            let dx = (px as i64) * 16 + 8 - cx_q4;
            let lx = (dx * ux + dy * uy) >> 14;
            let ly = (dy * ux - dx * uy).abs() >> 14;
            let rp = isqrt_u64((dx * dx + dy * dy) as u64) as i64;

            let dist = if lx * 16_384 >= rp * cos_a {
                (rp - radius_q4).abs()
            } else {
                let ex = lx - end_x;
                let ey = ly - end_y;
                isqrt_u64((ex * ex + ey * ey) as u64) as i64
            };

            let cov = sdf_cov_q4(dist - half_w_q4) as u32;
            if cov > 0 {
                let eff = ((alpha as u32 * cov + 127) / 255) as u8;
                let idx = row + px;
                fb[idx] = blend_pixel(fb[idx], color, eff);
            }
        }
    }
}

/// Soft quadratic-falloff radial glow orb in Q4 precision (for luminous icon halos & reflections).
#[allow(clippy::too_many_arguments)]
fn fill_circle_radial_slice(
    fb: &mut [u32],
    fb_w: usize,
    fb_h: usize,
    cx_q4: i64,
    cy_q4: i64,
    r_q4: i64,
    inner_color: u32,
    outer_color: u32,
    peak_alpha: u8,
) {
    let eff_h = effective_height(fb.len(), fb_w, fb_h);
    if eff_h == 0 || r_q4 <= 0 || peak_alpha == 0 {
        return;
    }
    let min_x = ((cx_q4 - r_q4 - 16) / 16).max(0) as usize;
    let min_y = ((cy_q4 - r_q4 - 16) / 16).max(0) as usize;
    let max_x = (((cx_q4 + r_q4 + 31) / 16).max(0) as usize).min(fb_w);
    let max_y = (((cy_q4 + r_q4 + 31) / 16).max(0) as usize).min(eff_h);
    let r_den = r_q4.max(1);

    for py in min_y..max_y {
        let dy = (py as i64) * 16 + 8 - cy_q4;
        let dy2 = dy * dy;
        let row = py * fb_w;
        for px in min_x..max_x {
            let dx = (px as i64) * 16 + 8 - cx_q4;
            let dist = isqrt_u64((dx * dx + dy2) as u64) as i64;
            if dist >= r_q4 {
                continue;
            }
            let rem = (r_q4 - dist) as u64;
            let frac = (rem * 255) / (r_den as u64);
            let quad = (frac * frac) / 255;
            let eff = ((quad * (peak_alpha as u64)) / 255) as u8;
            if eff > 0 {
                let col = lerp_color(inner_color, outer_color, dist as usize, r_den as usize);
                let idx = row + px;
                fb[idx] = blend_pixel(fb[idx], col, eff);
            }
        }
    }
}

/// Off-center top-left 3D specular radial shaded sphere with analytical SDF anti-aliasing.
#[allow(clippy::too_many_arguments)]
pub fn fill_circle_shaded_slice(
    fb: &mut [u32],
    fb_w: usize,
    fb_h: usize,
    cx_q4: i64,
    cy_q4: i64,
    r_q4: i64,
    highlight_color: u32,
    base_color: u32,
    shadow_color: u32,
    alpha: u8,
) {
    let eff_h = effective_height(fb.len(), fb_w, fb_h);
    if eff_h == 0 || r_q4 <= 0 || alpha == 0 {
        return;
    }
    let min_x = ((cx_q4 - r_q4 - 24) / 16).max(0) as usize;
    let min_y = ((cy_q4 - r_q4 - 24) / 16).max(0) as usize;
    let max_x = (((cx_q4 + r_q4 + 31) / 16).max(0) as usize).min(fb_w);
    let max_y = (((cy_q4 + r_q4 + 31) / 16).max(0) as usize).min(eff_h);

    let hx = cx_q4 - (r_q4 * 28) / 100;
    let hy = cy_q4 - (r_q4 * 34) / 100;
    let shade_span = ((r_q4 * 145) / 100).max(1);

    for py in min_y..max_y {
        let qy = (py as i64) * 16 + 8;
        let dy = qy - cy_q4;
        let dy2 = dy * dy;
        let dhy = qy - hy;
        let dhy2 = dhy * dhy;
        let row = py * fb_w;
        for px in min_x..max_x {
            let qx = (px as i64) * 16 + 8;
            let dx = qx - cx_q4;
            let dist = isqrt_u64((dx * dx + dy2) as u64) as i64;
            let cov = sdf_cov_q4(dist - r_q4) as u32;
            if cov == 0 {
                continue;
            }
            let dhx = qx - hx;
            let d_hl = isqrt_u64((dhx * dhx + dhy2) as u64) as i64;
            let t = ((d_hl * 255) / shade_span).clamp(0, 255) as usize;
            let col = if t <= 115 {
                lerp_color(highlight_color, base_color, t, 115)
            } else {
                lerp_color(base_color, shadow_color, t - 115, 140)
            };
            let eff = ((alpha as u32 * cov + 127) / 255) as u8;
            let idx = row + px;
            fb[idx] = blend_pixel(fb[idx], col, eff);
        }
    }
}

/// Analytical SDF filled triangle with exact Euclidean edge & vertex anti-aliasing.
#[allow(clippy::too_many_arguments)]
pub fn fill_triangle_aa_slice(
    fb: &mut [u32],
    fb_w: usize,
    fb_h: usize,
    x0_q4: i64,
    y0_q4: i64,
    x1_q4: i64,
    y1_q4: i64,
    x2_q4: i64,
    y2_q4: i64,
    color: u32,
    alpha: u8,
) {
    let eff_h = effective_height(fb.len(), fb_w, fb_h);
    if eff_h == 0 || alpha == 0 {
        return;
    }
    let area2 = (x1_q4 - x0_q4) * (y2_q4 - y0_q4) - (y1_q4 - y0_q4) * (x2_q4 - x0_q4);
    if area2 == 0 {
        return;
    }
    let sign = if area2 > 0 { 1i64 } else { -1i64 };

    let min_x = ((x0_q4.min(x1_q4).min(x2_q4) / 16) - 2).max(0) as usize;
    let min_y = ((y0_q4.min(y1_q4).min(y2_q4) / 16) - 2).max(0) as usize;
    let max_x = (((x0_q4.max(x1_q4).max(x2_q4) / 16) + 3).max(0) as usize).min(fb_w);
    let max_y = (((y0_q4.max(y1_q4).max(y2_q4) / 16) + 3).max(0) as usize).min(eff_h);

    let e0x = x1_q4 - x0_q4;
    let e0y = y1_q4 - y0_q4;
    let e1x = x2_q4 - x1_q4;
    let e1y = y2_q4 - y1_q4;
    let e2x = x0_q4 - x2_q4;
    let e2y = y0_q4 - y2_q4;

    for py in min_y..max_y {
        let qy = (py as i64) * 16 + 8;
        let row = py * fb_w;
        for px in min_x..max_x {
            let qx = (px as i64) * 16 + 8;
            let c0 = (e0x * (qy - y0_q4) - e0y * (qx - x0_q4)) * sign;
            let c1 = (e1x * (qy - y1_q4) - e1y * (qx - x1_q4)) * sign;
            let c2 = (e2x * (qy - y2_q4) - e2y * (qx - x2_q4)) * sign;
            let inside = c0 >= 0 && c1 >= 0 && c2 >= 0;

            let d2_0 = point_seg_dist2_q4(qx, qy, x0_q4, y0_q4, x1_q4, y1_q4);
            let d2_1 = point_seg_dist2_q4(qx, qy, x1_q4, y1_q4, x2_q4, y2_q4);
            let d2_2 = point_seg_dist2_q4(qx, qy, x2_q4, y2_q4, x0_q4, y0_q4);
            let dist = isqrt_u64(d2_0.min(d2_1).min(d2_2)) as i64;
            let sd = if inside { -dist } else { dist };
            let cov = sdf_cov_q4(sd) as u32;
            if cov > 0 {
                let eff = ((alpha as u32 * cov + 127) / 255) as u8;
                let idx = row + px;
                fb[idx] = blend_pixel(fb[idx], color, eff);
            }
        }
    }
}

/// Single-pass min-distance analytical SDF polyline with perfectly smooth rounded joins
/// (zero double-blended knots at vertices even with translucent glow strokes).
#[allow(clippy::too_many_arguments)]
fn draw_polyline_sdf_slice(
    fb: &mut [u32],
    fb_w: usize,
    fb_h: usize,
    pts: &[(i64, i64)],
    half_w_q4: i64,
    color: u32,
    alpha: u8,
) {
    let eff_h = effective_height(fb.len(), fb_w, fb_h);
    if eff_h == 0 || pts.len() < 2 || half_w_q4 <= 0 || alpha == 0 {
        return;
    }
    let mut min_px = pts[0].0;
    let mut max_px = pts[0].0;
    let mut min_py = pts[0].1;
    let mut max_py = pts[0].1;
    for &(px, py) in &pts[1..] {
        min_px = min_px.min(px);
        max_px = max_px.max(px);
        min_py = min_py.min(py);
        max_py = max_py.max(py);
    }

    let pad = (half_w_q4 + 24) / 16 + 1;
    let x0 = ((min_px / 16) - pad).max(0) as usize;
    let y0 = ((min_py / 16) - pad).max(0) as usize;
    let x1 = (((max_px / 16) + pad + 1).max(0) as usize).min(fb_w);
    let y1 = (((max_py / 16) + pad + 1).max(0) as usize).min(eff_h);

    for py in y0..y1 {
        let qy = (py as i64) * 16 + 8;
        let row = py * fb_w;
        for px in x0..x1 {
            let qx = (px as i64) * 16 + 8;
            let mut min_d2 = u64::MAX;
            for seg in pts.windows(2) {
                let d2 = point_seg_dist2_q4(qx, qy, seg[0].0, seg[0].1, seg[1].0, seg[1].1);
                if d2 < min_d2 {
                    min_d2 = d2;
                }
            }
            let dist = isqrt_u64(min_d2) as i64;
            let cov = sdf_cov_q4(dist - half_w_q4) as u32;
            if cov > 0 {
                let eff = ((alpha as u32 * cov + 127) / 255) as u8;
                let idx = row + px;
                fb[idx] = blend_pixel(fb[idx], color, eff);
            }
        }
    }
}

/// Single-pass min-distance analytical SDF smooth quadratic Bezier curve (zero overlap knots).
#[allow(clippy::too_many_arguments)]
pub fn draw_quad_bezier_slice(
    fb: &mut [u32],
    fb_w: usize,
    fb_h: usize,
    x0_q4: i64,
    y0_q4: i64,
    cx_q4: i64,
    cy_q4: i64,
    x1_q4: i64,
    y1_q4: i64,
    half_w_q4: i64,
    color: u32,
    alpha: u8,
) {
    const N: i64 = 16;
    const DEN: i64 = N * N;
    let mut pts = [(0i64, 0i64); 17];
    for (i, slot) in pts.iter_mut().enumerate() {
        let t = i as i64;
        let u = N - t;
        let w0 = u * u;
        let w1 = 2 * u * t;
        let w2 = t * t;
        slot.0 = (w0 * x0_q4 + w1 * cx_q4 + w2 * x1_q4 + DEN / 2) / DEN;
        slot.1 = (w0 * y0_q4 + w1 * cy_q4 + w2 * y1_q4 + DEN / 2) / DEN;
    }
    draw_polyline_sdf_slice(fb, fb_w, fb_h, &pts, half_w_q4, color, alpha);
}

#[allow(clippy::too_many_arguments)]
fn fill_rounded_rect_slice(
    fb: &mut [u32],
    fb_w: usize,
    eff_h: usize,
    x: usize,
    y: usize,
    w: usize,
    h: usize,
    r: usize,
    color: u32,
    alpha: u8,
) {
    if w == 0 || h == 0 || alpha == 0 || x >= fb_w || y >= eff_h {
        return;
    }
    let x1 = x.saturating_add(w).min(fb_w);
    let y1 = y.saturating_add(h).min(eff_h);
    for py in y..y1 {
        let ly = py - y;
        let row = py * fb_w;
        for px in x..x1 {
            let lx = px - x;
            let cov = rounded_rect_coverage(lx, ly, w, h, r);
            if cov == 0 {
                continue;
            }
            let eff = ((alpha as u32 * cov as u32 + 127) / 255) as u8;
            let idx = row + px;
            fb[idx] = blend_pixel(fb[idx], color, eff);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn stroke_rounded_rect_slice(
    fb: &mut [u32],
    fb_w: usize,
    eff_h: usize,
    x: usize,
    y: usize,
    w: usize,
    h: usize,
    r: usize,
    color: u32,
    alpha: u8,
) {
    if w < 2 || h < 2 || alpha == 0 || x >= fb_w || y >= eff_h {
        return;
    }
    let x1 = x.saturating_add(w).min(fb_w);
    let y1 = y.saturating_add(h).min(eff_h);
    let ir = r.saturating_sub(1);
    for py in y..y1 {
        let ly = py - y;
        let row = py * fb_w;
        for px in x..x1 {
            let lx = px - x;
            let out_cov = rounded_rect_coverage(lx, ly, w, h, r);
            if out_cov == 0 {
                continue;
            }
            let in_cov = if lx >= 1 && ly >= 1 && lx + 1 < w && ly + 1 < h {
                rounded_rect_coverage(lx - 1, ly - 1, w - 2, h - 2, ir)
            } else {
                0
            };
            let rim = out_cov.saturating_sub(in_cov);
            if rim > 0 {
                let eff = ((alpha as u32 * rim as u32 + 127) / 255) as u8;
                let idx = row + px;
                fb[idx] = blend_pixel(fb[idx], color, eff);
            }
        }
    }
}

// ============================================================================
// Unified Apple App Icons (parametric for `size = 14..=48px`)
// ============================================================================

/// macOS Sequoia Finder: sky-blue left face & pearlescent porcelain right face separated by a
/// smooth 3-stage Hermite S-bridge nose casting a soft blue-gray shadow onto the RIGHT porcelain
/// face, quadratic crystal dome gloss, refined vertical pill eyes, and graceful thin Bezier smile.
pub fn draw_icon_finder(
    fb: &mut [u32],
    fb_w: usize,
    fb_h: usize,
    x: usize,
    y: usize,
    size: usize,
) {
    let eff_h = effective_height(fb.len(), fb_w, fb_h);
    if eff_h == 0 || size < 14 || x >= fb_w || y >= eff_h {
        return;
    }
    let rad = squircle_radius(size);
    let spread = (size / 9).clamp(2, 4);
    let dy = (size / 18).clamp(1, 2);
    draw_outer_shadow_slice(fb, fb_w, eff_h, x, y, size, size, rad, true, spread, dy, 84);

    let s_q4 = (size as i64) * 16;
    let ox_q4 = (x as i64) * 16;
    let oy_q4 = (y as i64) * 16;
    let x1 = x.saturating_add(size).min(fb_w);
    let y1 = y.saturating_add(size).min(eff_h);
    let den = size.saturating_sub(1).max(1);
    let nose_y_norm = 572i64;
    let shelf_end_norm = 602i64;
    let sh_w_q4 = ((s_q4 * 56) / 1000).max(24);
    let gloss_h = ((size * 44) / 100).max(1);
    let gloss_h_sq = (gloss_h * gloss_h) as u32;
    let cx2 = size as i64 - 1;
    let cx2_sq = (cx2 * cx2).max(1);

    for py in y..y1 {
        let ly = py - y;
        let py_q4 = (ly as i64) * 16 + 8;
        let yn = (py_q4 * 1000) / s_q4;
        let left_blue = lerp_color(0x45AEFF, 0x1274EE, ly, den);
        let right_pearl = lerp_color(0xFAFCFF, 0xDCE6F4, ly, den);

        // 3-stage Hermite S-bridge curve: sweeps gracefully left to the nose tip, steps smoothly
        // right across the nose underside shelf, then flows gently down to the chin.
        let split_norm = if yn <= nose_y_norm {
            let t = (yn * 1000) / nose_y_norm;
            let h = (t * t * (3000 - 2 * t)) / 1_000_000;
            562 - (136 * h) / 1000
        } else if yn <= shelf_end_norm {
            let t = ((yn - nose_y_norm) * 1000) / (shelf_end_norm - nose_y_norm).max(1);
            let h = (t * t * (3000 - 2 * t)) / 1_000_000;
            426 + (116 * h) / 1000
        } else {
            let t = ((yn - shelf_end_norm) * 1000) / (1000 - shelf_end_norm).max(1);
            let h = (t * t * (3000 - 2 * t)) / 1_000_000;
            542 - (44 * h) / 1000
        };
        let split_q4 = (s_q4 * split_norm) / 1000;
        let v_factor = if ly < gloss_h {
            let v_rem = (gloss_h - ly) as u32;
            (v_rem * v_rem * 255) / gloss_h_sq
        } else {
            0
        };
        let row = py * fb_w;

        for px in x..x1 {
            let lx = px - x;
            let cov = squircle_rect_coverage(lx, ly, size, size, rad);
            if cov == 0 {
                continue;
            }
            let px_q4 = (lx as i64) * 16 + 8;
            let diff = px_q4 - split_q4;

            // Smooth 1.5px subpixel anti-aliased boundary between sky-blue & porcelain faces
            let right_w = (((diff + 12) * 255 + 12) / 24).clamp(0, 255) as u8;
            let mut col = blend_pixel(left_blue, right_pearl, right_w);

            // Soft 2px blue-gray drop shadow cast by curved nose ridge onto the RIGHT porcelain face
            if diff > 0 && diff < sh_w_q4 {
                let sh_a = (((sh_w_q4 - diff) * 66) / sh_w_q4) as u8;
                col = blend_pixel(col, 0x1A4A92, sh_a);
            }
            // Subtle nose underside shelf shadow
            if yn > shelf_end_norm
                && yn < shelf_end_norm + 52
                && px_q4 >= (s_q4 * 428) / 1000
                && px_q4 <= split_q4 + sh_w_q4 / 2
            {
                let d_sh = yn - shelf_end_norm;
                let sh_a = (((52 - d_sh) * 48) / 52) as u8;
                col = blend_pixel(col, 0x0E3472, sh_a);
            }

            // Quadratic radial crystal dome illumination across upper face
            if v_factor > 0 {
                let dx2 = ((lx as i64) * 2 - cx2).abs();
                let h_sq = ((dx2 * dx2 * 255) / cx2_sq) as u32;
                let h_factor = 255u32.saturating_sub((h_sq * 128) / 255);
                let ga = ((30u32 * v_factor * h_factor + 32_512) / (255 * 255)) as u8;
                if ga > 0 {
                    col = blend_pixel(col, 0xFFFFFF, ga);
                }
            }

            let idx = row + px;
            fb[idx] = blend_pixel(fb[idx], col, cov);
        }
    }

    // Delicate nose bridge contour & underside shelf accent
    let nose_hw = (s_q4 * 15 / 1000).max(5);
    draw_quad_bezier_slice(
        fb,
        fb_w,
        eff_h,
        ox_q4 + (s_q4 * 535) / 1000,
        oy_q4 + (s_q4 * 235) / 1000,
        ox_q4 + (s_q4 * 466) / 1000,
        oy_q4 + (s_q4 * 435) / 1000,
        ox_q4 + (s_q4 * 428) / 1000,
        oy_q4 + (s_q4 * 574) / 1000,
        nose_hw,
        0x124898,
        135,
    );
    draw_capsule_seg_slice(
        fb,
        fb_w,
        eff_h,
        ox_q4 + (s_q4 * 428) / 1000,
        oy_q4 + (s_q4 * 576) / 1000,
        ox_q4 + (s_q4 * 540) / 1000,
        oy_q4 + (s_q4 * 582) / 1000,
        nose_hw,
        0x124898,
        148,
    );

    // Proportional vertical rounded-pill eyes (`#182438`)
    let eye_hw = (s_q4 * 33 / 1000).max(9);
    let eye_y0 = oy_q4 + (s_q4 * 300) / 1000;
    let eye_y1 = oy_q4 + (s_q4 * 412) / 1000;
    let eye_lx = ox_q4 + (s_q4 * 290) / 1000;
    let eye_rx = ox_q4 + (s_q4 * 710) / 1000;
    draw_capsule_seg_slice(fb, fb_w, eff_h, eye_lx, eye_y0, eye_lx, eye_y1, eye_hw, 0x182438, 250);
    draw_capsule_seg_slice(fb, fb_w, eff_h, eye_rx, eye_y0, eye_rx, eye_y1, eye_hw, 0x182438, 250);
    if size >= 28 {
        let catch_r = (s_q4 * 11 / 1000).max(4);
        fill_circle_aa_slice(fb, fb_w, eff_h, eye_lx - 4, eye_y0 + 5, catch_r, 0xFFFFFF, 128);
        fill_circle_aa_slice(fb, fb_w, eff_h, eye_rx - 4, eye_y0 + 5, catch_r, 0xFFFFFF, 128);
    }

    // Graceful thin single-pass quadratic Bezier smile
    let smile_hw = (s_q4 * 25 / 1000).max(8);
    draw_quad_bezier_slice(
        fb,
        fb_w,
        eff_h,
        ox_q4 + (s_q4 * 235) / 1000,
        oy_q4 + (s_q4 * 678) / 1000,
        ox_q4 + (s_q4 * 500) / 1000,
        oy_q4 + (s_q4 * 868) / 1000,
        ox_q4 + (s_q4 * 765) / 1000,
        oy_q4 + (s_q4 * 678) / 1000,
        smile_hw,
        0x182438,
        245,
    );

    stroke_squircle_apple_rim_slice(fb, fb_w, eff_h, x, y, size, 64, 22);
}

/// macOS Terminal: sleek anodized titanium outer rim (`2px` at dock size) framing a recessed dark
/// obsidian glass screen with subtle diagonal reflection, crisp SDF `>` chevron, and glowing mint `_`.
pub fn draw_icon_terminal(
    fb: &mut [u32],
    fb_w: usize,
    fb_h: usize,
    x: usize,
    y: usize,
    size: usize,
) {
    let eff_h = effective_height(fb.len(), fb_w, fb_h);
    if eff_h == 0 || size < 14 || x >= fb_w || y >= eff_h {
        return;
    }
    // Sleek anodized titanium outer squircle housing (refined from bulky bright silver)
    fill_squircle_apple_base_slice(fb, fb_w, eff_h, x, y, size, 0xB8C2D0, 0x626E7F, 82, 28);

    let bezel = if size >= 44 {
        3
    } else if size >= 20 {
        2
    } else {
        1
    };
    let in_x = x + bezel;
    let in_y = y + bezel;
    let in_sz = size.saturating_sub(bezel * 2);
    let in_rad = squircle_radius(size).saturating_sub(bezel).max(2);
    if in_sz < 8 {
        return;
    }

    // Recessed obsidian glass display (`#161920 -> #0A0C10`) + diagonal reflection + inner bevel
    let ix1 = in_x.saturating_add(in_sz).min(fb_w);
    let iy1 = in_y.saturating_add(in_sz).min(eff_h);
    let den = in_sz.saturating_sub(1).max(1);
    let inner_r_rim = in_rad.saturating_sub(1);

    for py in in_y..iy1 {
        let ly = py - in_y;
        let screen_col = lerp_color(0x161920, 0x0A0C10, ly, den);
        let row = py * fb_w;
        for px in in_x..ix1 {
            let lx = px - in_x;
            let cov = squircle_rect_coverage(lx, ly, in_sz, in_sz, in_rad);
            if cov == 0 {
                continue;
            }
            let mut col = screen_col;
            let diag_lim = (in_sz * 68) / 100;
            if lx + ly < diag_lim {
                let sheen = (((diag_lim - (lx + ly)) * 16) / in_sz.max(1)) as u8;
                col = blend_pixel(col, 0xC4DEFF, sheen);
            }
            // Recessed 1px machined bezel groove (dark shadow on top, soft titanium glint on bottom)
            let in_cov = if lx >= 1 && ly >= 1 && lx + 1 < in_sz && ly + 1 < in_sz {
                squircle_rect_coverage(lx - 1, ly - 1, in_sz - 2, in_sz - 2, inner_r_rim)
            } else {
                0
            };
            let groove = cov.saturating_sub(in_cov);
            if groove > 0 {
                if ly < in_sz / 2 {
                    col = blend_pixel(col, 0x000000, ((158u32 * groove as u32) / 255) as u8);
                } else {
                    col = blend_pixel(col, 0xB8C6DA, ((58u32 * groove as u32) / 255) as u8);
                }
            }
            let idx = row + px;
            fb[idx] = blend_pixel(fb[idx], col, cov);
        }
    }

    let s_q4 = (size as i64) * 16;
    let ox_q4 = (x as i64) * 16;
    let oy_q4 = (y as i64) * 16;
    let hw = (s_q4 * 37 / 1000).max(9);

    // Crisp single-pass analytical SDF `>` chevron (zero apex knot)
    let chev: [(i64, i64); 3] = [
        (ox_q4 + (s_q4 * 265) / 1000, oy_q4 + (s_q4 * 335) / 1000),
        (ox_q4 + (s_q4 * 432) / 1000, oy_q4 + (s_q4 * 498) / 1000),
        (ox_q4 + (s_q4 * 265) / 1000, oy_q4 + (s_q4 * 662) / 1000),
    ];
    draw_polyline_sdf_slice(fb, fb_w, eff_h, &chev, hw + 9, 0x56C2FF, 50);
    draw_polyline_sdf_slice(fb, fb_w, eff_h, &chev, hw, 0xFFFFFF, 255);

    // Glowing mint-cyan `_` cursor
    let ux0 = ox_q4 + (s_q4 * 505) / 1000;
    let ux1 = ox_q4 + (s_q4 * 735) / 1000;
    let uy = oy_q4 + (s_q4 * 662) / 1000;
    draw_capsule_seg_slice(fb, fb_w, eff_h, ux0, uy, ux1, uy, hw + 13, 0x14C0AE, 98);
    draw_capsule_seg_slice(fb, fb_w, eff_h, ux0, uy, ux1, uy, hw, 0x70F8E2, 255);
}

/// Apple Photos: pearlescent cool-white squircle with 8 elongated translucent capsule petals
/// composited via luminous multiply-style color overlap around a crisp glowing flower center.
pub fn draw_icon_photos(
    fb: &mut [u32],
    fb_w: usize,
    fb_h: usize,
    x: usize,
    y: usize,
    size: usize,
) {
    let eff_h = effective_height(fb.len(), fb_w, fb_h);
    if eff_h == 0 || size < 14 || x >= fb_w || y >= eff_h {
        return;
    }
    fill_squircle_apple_base_slice(fb, fb_w, eff_h, x, y, size, 0xFFFFFF, 0xE8EFF7, 64, 22);

    let s_q4 = (size as i64) * 16;
    let cx_q4 = (x as i64) * 16 + s_q4 / 2;
    let cy_q4 = (y as i64) * 16 + s_q4 / 2;
    let r_in = (s_q4 * 142) / 1000;
    let r_out = (s_q4 * 274) / 1000;
    let pw = (s_q4 * 100 / 1000).max(11);

    const PETALS: [(i32, u32); 8] = [
        (270, 0xFF8A00), // Top: Warm Orange
        (315, 0xFFD400), // NE: Apple Yellow
        (0, 0x4CD964),   // East: Fresh Green
        (45, 0x2AC9DE),  // SE: Aqua Teal
        (90, 0x168BFF),  // South: Azure Blue
        (135, 0x6E5CE6), // SW: Vivid Indigo
        (180, 0xC644FC), // West: Orchid Purple
        (225, 0xFF3B5C), // NW: Coral Red
    ];

    for &(deg, col) in &PETALS {
        let ca = cos_q14(deg);
        let sa = sin_q14(deg);
        let x0 = cx_q4 + q14_mul(r_in, ca);
        let y0 = cy_q4 + q14_mul(r_in, sa);
        let x1 = cx_q4 + q14_mul(r_out, ca);
        let y1 = cy_q4 + q14_mul(r_out, sa);
        draw_capsule_seg_multiply_slice(fb, fb_w, eff_h, x0, y0, x1, y1, pw, col, 224);
    }

    // Luminous white center eyelet
    fill_circle_aa_slice(fb, fb_w, eff_h, cx_q4, cy_q4, (s_q4 * 52) / 1000, 0xFFFFFF, 232);
    stroke_squircle_apple_rim_slice(fb, fb_w, eff_h, x, y, size, 64, 22);
}

/// Apple Safari: crisp pearl squircle, supersampled 3D royal-to-cyan blue compass dial with
/// convex crystal reflection, symmetrically spaced 24 radial ticks via rounded Q14 trig, smooth
/// two-facet crimson/white diamond compass needle, and 3D shaded silver center pivot.
pub fn draw_icon_safari(
    fb: &mut [u32],
    fb_w: usize,
    fb_h: usize,
    x: usize,
    y: usize,
    size: usize,
) {
    let eff_h = effective_height(fb.len(), fb_w, fb_h);
    if eff_h == 0 || size < 14 || x >= fb_w || y >= eff_h {
        return;
    }
    fill_squircle_apple_base_slice(fb, fb_w, eff_h, x, y, size, 0xFFFFFF, 0xE3ECF5, 64, 22);

    let s_q4 = (size as i64) * 16;
    let cx_q4 = (x as i64) * 16 + s_q4 / 2;
    let cy_q4 = (y as i64) * 16 + s_q4 / 2;

    // Smooth metallic outer bezel groove + supersampled 3D shaded royal-to-cyan compass dial
    fill_circle_shaded_slice(
        fb,
        fb_w,
        eff_h,
        cx_q4,
        cy_q4,
        (s_q4 * 422) / 1000,
        0xE2E8F0,
        0xCBD5E1,
        0x94A3B8,
        215,
    );
    fill_circle_shaded_slice(
        fb,
        fb_w,
        eff_h,
        cx_q4,
        cy_q4,
        (s_q4 * 398) / 1000,
        0x48D8FF,
        0x1284F8,
        0x0648BF,
        255,
    );
    // Subtle convex top-left glass reflection over the blue compass face
    fill_circle_radial_slice(
        fb,
        fb_w,
        eff_h,
        cx_q4 - (s_q4 * 60) / 1000,
        cy_q4 - (s_q4 * 125) / 1000,
        (s_q4 * 255) / 1000,
        0xB8F0FF,
        0x38BDF8,
        46,
    );

    // 24 symmetrically spaced radial perimeter degree ticks (rounded Q14 trig, zero quadrant bias)
    let r_tick_out = (s_q4 * 366) / 1000;
    let r_major_in = (s_q4 * 292) / 1000;
    let r_minor_in = (s_q4 * 326) / 1000;
    let major_hw = (s_q4 * 13 / 1000).max(5);
    let minor_hw = (s_q4 * 9 / 1000).max(4);

    for i in 0..24i32 {
        let deg = i * 15;
        let is_major = i % 3 == 0;
        let r_in = if is_major { r_major_in } else { r_minor_in };
        let ca = cos_q14(deg);
        let sa = sin_q14(deg);
        let x0 = cx_q4 + q14_mul(r_in, ca);
        let y0 = cy_q4 + q14_mul(r_in, sa);
        let x1 = cx_q4 + q14_mul(r_tick_out, ca);
        let y1 = cy_q4 + q14_mul(r_tick_out, sa);
        draw_capsule_seg_slice(
            fb,
            fb_w,
            eff_h,
            x0,
            y0,
            x1,
            y1,
            if is_major { major_hw } else { minor_hw },
            if is_major { 0xF8FCFF } else { 0xBAE6FD },
            if is_major { 238 } else { 180 },
        );
    }

    // Faceted diamond compass needle geometry (pointing NE / SW)
    let tip = (s_q4 * 268) / 1000;
    let waist = (s_q4 * 72) / 1000;
    let ne_x = cx_q4 + tip;
    let ne_y = cy_q4 - tip;
    let sw_x = cx_q4 - tip;
    let sw_y = cy_q4 + tip;
    let nw_x = cx_q4 - waist;
    let nw_y = cy_q4 - waist;
    let se_x = cx_q4 + waist;
    let se_y = cy_q4 + waist;

    // Soft cast drop shadow beneath compass needle
    let sh_dx = (s_q4 * 24 / 1000).max(8);
    let sh_dy = (s_q4 * 38 / 1000).max(12);
    fill_triangle_aa_slice(
        fb,
        fb_w,
        eff_h,
        nw_x + sh_dx,
        nw_y + sh_dy,
        ne_x + sh_dx,
        ne_y + sh_dy,
        se_x + sh_dx,
        se_y + sh_dy,
        0x031842,
        88,
    );
    fill_triangle_aa_slice(
        fb,
        fb_w,
        eff_h,
        nw_x + sh_dx,
        nw_y + sh_dy,
        sw_x + sh_dx,
        sw_y + sh_dy,
        se_x + sh_dx,
        se_y + sh_dy,
        0x031842,
        88,
    );

    // 3D two-facet crimson North-East needle half
    fill_triangle_aa_slice(fb, fb_w, eff_h, cx_q4, cy_q4, nw_x, nw_y, ne_x, ne_y, 0xFF4A3D, 255);
    fill_triangle_aa_slice(fb, fb_w, eff_h, cx_q4, cy_q4, ne_x, ne_y, se_x, se_y, 0xD41B17, 255);

    // 3D two-facet snow-white South-West needle half
    fill_triangle_aa_slice(fb, fb_w, eff_h, cx_q4, cy_q4, nw_x, nw_y, sw_x, sw_y, 0xFFFFFF, 255);
    fill_triangle_aa_slice(fb, fb_w, eff_h, cx_q4, cy_q4, sw_x, sw_y, se_x, se_y, 0xCBD5E1, 255);

    // Subtle recessed shadow halo + 3D machined silver center pivot pin
    fill_circle_radial_slice(
        fb,
        fb_w,
        eff_h,
        cx_q4 + 4,
        cy_q4 + 8,
        (s_q4 * 88 / 1000).max(18),
        0x06204A,
        0x06204A,
        74,
    );
    fill_circle_shaded_slice(
        fb,
        fb_w,
        eff_h,
        cx_q4,
        cy_q4,
        (s_q4 * 64 / 1000).max(14),
        0xFFFFFF,
        0xD4DCE8,
        0x64748B,
        255,
    );
    fill_circle_shaded_slice(
        fb,
        fb_w,
        eff_h,
        cx_q4,
        cy_q4,
        (s_q4 * 26 / 1000).max(6),
        0x475569,
        0x64748B,
        0xCBD5E1,
        225,
    );

    stroke_squircle_apple_rim_slice(fb, fb_w, eff_h, x, y, size, 64, 22);
}

/// Activity Monitor: rim-lit obsidian-emerald glass squircle, fine clipped telemetry grid,
/// soft radial emerald ambient glow behind the R-wave peak, seamless SDF ECG waveform, and
/// 3D shaded luminous peak sphere.
pub fn draw_icon_activity(
    fb: &mut [u32],
    fb_w: usize,
    fb_h: usize,
    x: usize,
    y: usize,
    size: usize,
) {
    let eff_h = effective_height(fb.len(), fb_w, fb_h);
    if eff_h == 0 || size < 14 || x >= fb_w || y >= eff_h {
        return;
    }
    fill_squircle_apple_base_slice(fb, fb_w, eff_h, x, y, size, 0x14242C, 0x0B141A, 86, 32);

    // Clipped fine emerald telemetry grid strictly inside squircle interior
    let rad = squircle_radius(size);
    let x1 = x.saturating_add(size).min(fb_w);
    let y1 = y.saturating_add(size).min(eff_h);
    let g1 = size / 4;
    let g2 = size / 2;
    let g3 = (size * 3) / 4;
    for py in y..y1 {
        let ly = py - y;
        let is_h_line = ly == g1 || ly == g2 || ly == g3;
        let row = py * fb_w;
        for px in x..x1 {
            let lx = px - x;
            let is_v_line = lx == g1 || lx == g2 || lx == g3;
            if !is_h_line && !is_v_line {
                continue;
            }
            if lx < 2 || ly < 2 || lx + 2 >= size || ly + 2 >= size {
                continue;
            }
            let cov = squircle_rect_coverage(lx, ly, size, size, rad);
            if cov > 0 {
                let a = ((32u32 * cov as u32) / 255) as u8;
                let idx = row + px;
                fb[idx] = blend_pixel(fb[idx], 0x18B984, a);
            }
        }
    }

    let s_q4 = (size as i64) * 16;
    let ox_q4 = (x as i64) * 16;
    let oy_q4 = (y as i64) * 16;
    let wave: [(i64, i64); 9] = [
        (ox_q4 + (s_q4 * 125) / 1000, oy_q4 + (s_q4 * 565) / 1000),
        (ox_q4 + (s_q4 * 255) / 1000, oy_q4 + (s_q4 * 565) / 1000),
        (ox_q4 + (s_q4 * 325) / 1000, oy_q4 + (s_q4 * 455) / 1000),
        (ox_q4 + (s_q4 * 385) / 1000, oy_q4 + (s_q4 * 600) / 1000),
        (ox_q4 + (s_q4 * 470) / 1000, oy_q4 + (s_q4 * 245) / 1000),
        (ox_q4 + (s_q4 * 560) / 1000, oy_q4 + (s_q4 * 755) / 1000),
        (ox_q4 + (s_q4 * 635) / 1000, oy_q4 + (s_q4 * 470) / 1000),
        (ox_q4 + (s_q4 * 710) / 1000, oy_q4 + (s_q4 * 565) / 1000),
        (ox_q4 + (s_q4 * 875) / 1000, oy_q4 + (s_q4 * 565) / 1000),
    ];

    // Soft radial emerald ambient glow behind the R-wave peak
    let (peak_x, peak_y) = wave[4];
    fill_circle_radial_slice(
        fb,
        fb_w,
        eff_h,
        peak_x,
        peak_y + (s_q4 * 70) / 1000,
        (s_q4 * 270) / 1000,
        0x10D490,
        0x0A2C26,
        68,
    );

    let core_hw = (s_q4 * 32 / 1000).max(9);
    let glow_hw = (s_q4 * 64 / 1000).max(17);
    let hot_hw = (s_q4 * 14 / 1000).max(5);

    // Single-pass SDF bloom + vibrant neon mint core + specular white-mint filament
    draw_polyline_sdf_slice(fb, fb_w, eff_h, &wave, glow_hw, 0x10B981, 88);
    draw_polyline_sdf_slice(fb, fb_w, eff_h, &wave, core_hw, 0x34F5A8, 255);
    draw_polyline_sdf_slice(fb, fb_w, eff_h, &wave, hot_hw, 0xD6FFEE, 210);

    // Soft emerald pulse halo + 3D shaded luminous peak sphere at R-wave apex
    fill_circle_radial_slice(
        fb,
        fb_w,
        eff_h,
        peak_x,
        peak_y,
        (s_q4 * 108 / 1000).max(20),
        0x6EFFC8,
        0x10B981,
        120,
    );
    fill_circle_shaded_slice(
        fb,
        fb_w,
        eff_h,
        peak_x,
        peak_y,
        (s_q4 * 54 / 1000).max(12),
        0xFFFFFF,
        0xDAFFF0,
        0x34F5A8,
        255,
    );

    stroke_squircle_apple_rim_slice(fb, fb_w, eff_h, x, y, size, 86, 32);
}

/// System Settings: brushed silver metallic squircle, recessed dark circular well, and a single-pass
/// machined 12-tooth SDF trapezoidal metallic gear with anisotropic brushed-metal radial sheen,
/// 3-spoke cutouts, and deeper recessed inner axle shadow.
pub fn draw_icon_settings(
    fb: &mut [u32],
    fb_w: usize,
    fb_h: usize,
    x: usize,
    y: usize,
    size: usize,
) {
    let eff_h = effective_height(fb.len(), fb_w, fb_h);
    if eff_h == 0 || size < 14 || x >= fb_w || y >= eff_h {
        return;
    }
    fill_squircle_apple_base_slice(fb, fb_w, eff_h, x, y, size, 0xDCE2EC, 0x8E98A8, 84, 30);

    let s_q4 = (size as i64) * 16;
    let cx_q4 = (x as i64) * 16 + s_q4 / 2;
    let cy_q4 = (y as i64) * 16 + s_q4 / 2;

    // Recessed dark milled circular well with subtle lower-right chamfer reflection
    let well_r = (s_q4 * 396) / 1000;
    fill_circle_aa_slice(fb, fb_w, eff_h, cx_q4, cy_q4 + 8, well_r + 6, 0xF8FAFC, 74);
    fill_circle_shaded_slice(
        fb,
        fb_w,
        eff_h,
        cx_q4,
        cy_q4,
        well_r,
        0x0C111B,
        0x1A212E,
        0x313C4E,
        250,
    );

    // Single-pass analytical SDF for 12-tooth trapezoidal machined gear + 3 Y-spokes + center hub
    let r_tip = (s_q4 * 358) / 1000;
    let r_root = (s_q4 * 248) / 1000;
    let r_body = (s_q4 * 276) / 1000;
    let r_rim_in = (s_q4 * 212) / 1000;
    let r_hub_out = (s_q4 * 136) / 1000;
    let r_bore = (s_q4 * 66) / 1000;
    let w_root = (s_q4 * 48) / 1000;
    let w_tip = (s_q4 * 26) / 1000;
    let spoke_hw = (s_q4 * 31 / 1000).max(9);
    let tooth_span = (r_tip - r_root).max(1);

    // Deeper recessed inner axle shadow inside the central bore well
    fill_circle_shaded_slice(
        fb,
        fb_w,
        eff_h,
        cx_q4,
        cy_q4,
        r_bore + 14,
        0x04070D,
        0x080D16,
        0x161E2C,
        255,
    );

    // Quadrant-folded tooth unit axes: 0, 30, 60, 90 degrees cover all 12 teeth symmetrically
    const TOOTH_AXES: [(i64, i64); 4] = [
        (16_384, 0),
        (14_189, 8_192),
        (8_192, 14_189),
        (0, 16_384),
    ];
    // Three Y-spokes at 90 deg, 210 deg, 330 deg
    const SPOKE_AXES: [(i64, i64); 3] = [
        (0, 16_384),
        (-14_189, -8_192),
        (14_189, -8_192),
    ];

    let reach = r_tip + 24;
    let min_x = ((cx_q4 - reach) / 16).max(0) as usize;
    let min_y = ((cy_q4 - reach) / 16).max(0) as usize;
    let max_x = (((cx_q4 + reach + 15) / 16).max(0) as usize).min(fb_w);
    let max_y = (((cy_q4 + reach + 15) / 16).max(0) as usize).min(eff_h);
    let shade_den = (r_tip * 2).max(1);

    for py in min_y..max_y {
        let dy = (py as i64) * 16 + 8 - cy_q4;
        let ay = dy.abs();
        let dy2 = dy * dy;
        let grad_t = ((dy + r_tip).clamp(0, shade_den) * 255 / shade_den) as usize;
        let metal_base = if grad_t <= 128 {
            lerp_color(0xF8FAFD, 0xCCD6E2, grad_t, 128)
        } else {
            lerp_color(0xCCD6E2, 0x8290A4, grad_t - 128, 127)
        };
        let row = py * fb_w;

        for px in min_x..max_x {
            let dx = (px as i64) * 16 + 8 - cx_q4;
            let ax = dx.abs();
            let rp = isqrt_u64((dx * dx + dy2) as u64) as i64;
            if rp > r_tip + 20 {
                continue;
            }

            // Pick closest tooth axis among the 4 quadrant-I directions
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

            // Analytical SDF of tapered trapezoidal tooth
            let t_tooth = (rx - r_root).clamp(0, tooth_span);
            let hw = w_root - ((w_root - w_tip) * t_tooth) / tooth_span;
            let d_side = ry - hw;
            let d_tip = rx - r_tip;
            let d_root = r_root - rx;
            let d_tooth = if d_side > 0 && d_tip > 0 {
                isqrt_u64((d_side * d_side + d_tip * d_tip) as u64) as i64
            } else {
                d_side.max(d_tip).max(d_root)
            };

            // Outer gear union (body ring U 12 trapezoidal teeth)
            let d_outer = (rp - r_body).min(d_tooth);

            // Annular 3-spoke cutout windows between r_hub_out and r_rim_in
            let d_annulus = (r_hub_out - rp).max(rp - r_rim_in);
            let mut d_spoke = i64::MAX;
            for &(sx, sy) in &SPOKE_AXES {
                let proj = (dx * sx + dy * sy) >> 14;
                let perp = (dx * sy - dy * sx).abs() >> 14;
                let ds = if proj >= 0 {
                    perp - spoke_hw
                } else {
                    isqrt_u64((proj * proj + perp * perp) as u64) as i64 - spoke_hw
                };
                if ds < d_spoke {
                    d_spoke = ds;
                }
            }
            // Cutout region = inside annulus AND outside spokes; subtract from gear
            let d_cutout = d_annulus.max(-d_spoke);
            let d_bore = r_bore - rp;
            let sd = d_outer.max(-d_cutout).max(d_bore);

            let cov = sdf_cov_q4(sd);
            if cov == 0 {
                continue;
            }

            // Anisotropic brushed-metal radial sheen + recessed inner axle chamfer + hub rings
            let mut col = metal_base;
            if rp > 8 {
                let diag = ((dx + dy).abs() * 255) / ((rp * 142) / 100).max(1);
                let brushed = (255 - diag.clamp(0, 255)) as u8;
                col = blend_pixel(col, 0xFFFFFF, brushed / 7);
            }
            if rp < r_bore + 18 {
                let axle_sh = (((r_bore + 18 - rp).clamp(0, 18) * 112) / 18) as u8;
                col = blend_pixel(col, 0x0C1320, axle_sh);
            } else if rp < r_hub_out - 6 {
                col = blend_pixel(col, 0xFFFFFF, 46);
            } else if (rp - r_rim_in).abs() < 12 || (rp - r_hub_out).abs() < 10 {
                col = blend_pixel(col, 0x334155, 58);
            }
            if sd > -16 && dy < 0 {
                col = blend_pixel(col, 0xFFFFFF, 74);
            }

            let idx = row + px;
            fb[idx] = blend_pixel(fb[idx], col, cov);
        }
    }

    stroke_squircle_apple_rim_slice(fb, fb_w, eff_h, x, y, size, 84, 30);
}

/// Apple Files: pearlescent cool-white squircle with layered 3D sky-blue gradient folder,
/// smooth sloped tab shoulder, peeking white paper sheet with crease shadow, and crisp 1px
/// front-flap specular rim.
pub fn draw_icon_files(
    fb: &mut [u32],
    fb_w: usize,
    fb_h: usize,
    x: usize,
    y: usize,
    size: usize,
) {
    let eff_h = effective_height(fb.len(), fb_w, fb_h);
    if eff_h == 0 || size < 14 || x >= fb_w || y >= eff_h {
        return;
    }
    fill_squircle_apple_base_slice(fb, fb_w, eff_h, x, y, size, 0xFFFFFF, 0xE6ECF5, 64, 22);

    let fx = x + (size * 15) / 100;
    let fw = (size * 70) / 100;
    let back_y = y + (size * 22) / 100;
    let back_h = (size * 56) / 100;
    let front_y = y + (size * 35) / 100;
    let front_h = (back_y + back_h).saturating_sub(front_y);
    let fr = (size / 10).clamp(2, 6);
    if fw < 8 || back_h < 8 || front_h < 6 {
        return;
    }

    // Layered soft grounded shadow beneath folder
    fill_rounded_rect_slice(
        fb,
        fb_w,
        eff_h,
        fx + 1,
        front_y + 2,
        fw.saturating_sub(2),
        front_h + 1,
        fr,
        0x123674,
        44,
    );
    fill_rounded_rect_slice(
        fb,
        fb_w,
        eff_h,
        fx,
        front_y + 1,
        fw,
        front_h,
        fr,
        0x0E2E66,
        52,
    );

    // Sculpted back folder silhouette with smooth 1.5px SDF sloped tab shoulder
    let tab_w = (fw * 38) / 100;
    let slope_w = (fw * 14 / 100).max(2);
    let tab_drop = (size * 9 / 100).max(2);
    let bx1 = fx.saturating_add(fw).min(fb_w);
    let by1 = back_y.saturating_add(back_h).min(eff_h);
    let back_den = back_h.saturating_sub(1).max(1);

    for py in back_y..by1 {
        let ly = py - back_y;
        let col = lerp_color(0x2090F8, 0x0E66D6, ly, back_den);
        let row = py * fb_w;
        for px in fx..bx1 {
            let lx = px - fx;
            let top_edge_q4 = if lx <= tab_w {
                0i64
            } else if lx < tab_w + slope_w {
                (((lx - tab_w) as i64) * (tab_drop as i64) * 16) / (slope_w as i64)
            } else {
                (tab_drop as i64) * 16
            };
            let py_local_q4 = (ly as i64) * 16 + 8;
            let top_cov = sdf_cov_q4(top_edge_q4 - py_local_q4) as u32;
            if top_cov == 0 {
                continue;
            }
            let base_cov = rounded_rect_coverage(lx, ly, fw, back_h, fr) as u32;
            let cov = ((top_cov * base_cov + 127) / 255) as u8;
            if cov > 0 {
                let idx = row + px;
                fb[idx] = blend_pixel(fb[idx], col, cov);
            }
        }
    }

    // Peeking crisp white paper sheet tucked behind front flap + inner pocket crease shadow
    let paper_inset = (fw * 8 / 100).max(2);
    let paper_x = fx + paper_inset;
    let paper_w = fw.saturating_sub(paper_inset * 2);
    let paper_y = front_y.saturating_sub((size * 5 / 100).max(2));
    let paper_h = (front_y - paper_y) + 4;
    if paper_w >= 4 && paper_h >= 2 {
        fill_rounded_rect_slice(fb, fb_w, eff_h, paper_x, paper_y, paper_w, paper_h, 2, 0xFFFFFF, 250);
        fill_rounded_rect_slice(
            fb,
            fb_w,
            eff_h,
            fx + 2,
            front_y.saturating_sub(1),
            fw.saturating_sub(4),
            2,
            1,
            0x0C3E90,
            68,
        );
    }

    // Layered 3D sky-blue front folder flap with radial upper sheen, crisp 1px front-flap specular
    // rim, and subtle bottom bevel
    let fx1 = fx.saturating_add(fw).min(fb_w);
    let fy1 = front_y.saturating_add(front_h).min(eff_h);
    let front_den = front_h.saturating_sub(1).max(1);
    let front_ir = fr.saturating_sub(1);
    let f_half_w = (fw / 2).max(1);

    for py in front_y..fy1 {
        let ly = py - front_y;
        let base_col = lerp_color(0x70D0FF, 0x1882F5, ly, front_den);
        let row = py * fb_w;
        for px in fx..fx1 {
            let lx = px - fx;
            let cov = rounded_rect_coverage(lx, ly, fw, front_h, fr);
            if cov == 0 {
                continue;
            }
            let in_cov = if lx >= 1 && ly >= 1 && lx + 1 < fw && ly + 1 < front_h {
                rounded_rect_coverage(lx - 1, ly - 1, fw - 2, front_h - 2, front_ir)
            } else {
                0
            };
            let rim = cov.saturating_sub(in_cov);

            // Subtle top-center 3D dome lift across front flap
            let mut col = if ly < front_h / 2 {
                let v = ((front_h / 2 - ly) * 20) / (front_h / 2).max(1);
                let h = f_half_w.saturating_sub(lx.abs_diff(f_half_w));
                let lift = ((v * (f_half_w + h)) / (f_half_w * 2)) as u8;
                blend_pixel(base_col, 0xE0F6FF, lift)
            } else {
                base_col
            };

            if rim > 0 {
                if ly < front_h / 3 {
                    let top_a = ((196u32 * rim as u32 + 127) / 255) as u8;
                    col = blend_pixel(col, 0xE0F6FF, top_a);
                } else if ly + 2 >= front_h {
                    let bot_a = ((96u32 * rim as u32 + 127) / 255) as u8;
                    col = blend_pixel(col, 0x0A3D91, bot_a);
                } else {
                    let side_a = ((52u32 * rim as u32 + 127) / 255) as u8;
                    col = blend_pixel(col, 0xFFFFFF, side_a);
                }
            } else if ly == 1 && lx >= fr && lx + fr < fw {
                col = blend_pixel(col, 0xFFFFFF, 76);
            }

            let idx = row + px;
            fb[idx] = blend_pixel(fb[idx], col, cov);
        }
    }

    stroke_squircle_apple_rim_slice(fb, fb_w, eff_h, x, y, size, 64, 22);
}

/// Apple Notes / TextEdit Pro: warm golden-amber header with soft drop-shadow seam onto ruled
/// pearl paper and a sculpted SDF multi-part diagonal pencil (coral eraser, silver ferrule,
/// faceted amber barrel, tapered cedar cone + graphite nib with paper cast shadow).
pub fn draw_icon_editor(
    fb: &mut [u32],
    fb_w: usize,
    fb_h: usize,
    x: usize,
    y: usize,
    size: usize,
) {
    let eff_h = effective_height(fb.len(), fb_w, fb_h);
    if eff_h == 0 || size < 14 || x >= fb_w || y >= eff_h {
        return;
    }
    fill_squircle_apple_base_slice(fb, fb_w, eff_h, x, y, size, 0xFFFDF8, 0xEAE4D7, 64, 22);

    let rad = squircle_radius(size);
    let hdr_h = ((size * 27) / 100).max(4);
    let x1 = x.saturating_add(size).min(fb_w);
    let hdr_y1 = y.saturating_add(hdr_h).min(eff_h);
    let hdr_den = hdr_h.saturating_sub(1).max(1);

    // Warm golden-amber header band clipped strictly inside squircle
    for py in y..hdr_y1 {
        let ly = py - y;
        let col = lerp_color(0xFCD34D, 0xE5960A, ly, hdr_den);
        let row = py * fb_w;
        for px in x..x1 {
            let lx = px - x;
            let cov = squircle_rect_coverage(lx, ly, size, size, rad);
            if cov > 0 {
                let idx = row + px;
                fb[idx] = blend_pixel(fb[idx], col, cov);
            }
        }
    }

    // Soft drop-shadow seam + delicate dotted perforation onto ruled paper
    for sh_dy in 0..2usize {
        let py = y + hdr_h + sh_dy;
        if py >= eff_h {
            break;
        }
        let a_sh = if sh_dy == 0 { 68u8 } else { 26u8 };
        for lx in 1..size.saturating_sub(1) {
            let cov = squircle_rect_coverage(lx, hdr_h + sh_dy, size, size, rad);
            if cov > 0 {
                let eff = ((a_sh as u32 * cov as u32) / 255) as u8;
                blend_px_slice(fb, fb_w, eff_h, x + lx, py, 0x92400E, eff);
            }
        }
    }
    if hdr_h + 1 < size {
        let mut dx = 3usize;
        while dx + 2 < size.saturating_sub(2) {
            blend_px_slice(fb, fb_w, eff_h, x + dx, y + hdr_h, 0xB45309, 130);
            dx += 3;
        }
    }

    // Clean ruled paper lines
    let body_top = y + hdr_h + 4;
    let body_h = size.saturating_sub(hdr_h + 7);
    let step = (body_h / 3).max(3);
    for li in 0..3usize {
        let ly = body_top + li * step;
        if ly + 1 < y + size.saturating_sub(3) {
            let line_w = if li == 2 {
                (size * 44) / 100
            } else {
                size.saturating_sub(8)
            };
            for dx in 0..line_w {
                blend_px_slice(fb, fb_w, eff_h, x + 4 + dx, ly, 0x94A3B8, 128);
            }
        }
    }

    // Sculpted multi-part diagonal pencil (angled -45 deg across lower-right paper)
    let s_q4 = (size as i64) * 16;
    let ox_q4 = (x as i64) * 16;
    let oy_q4 = (y as i64) * 16;
    let hw = (s_q4 * 46 / 1000).max(11);

    let tip_x = ox_q4 + (s_q4 * 415) / 1000;
    let tip_y = oy_q4 + (s_q4 * 805) / 1000;
    let cone_x = ox_q4 + (s_q4 * 495) / 1000;
    let cone_y = oy_q4 + (s_q4 * 725) / 1000;
    let bar_end_x = ox_q4 + (s_q4 * 710) / 1000;
    let bar_end_y = oy_q4 + (s_q4 * 510) / 1000;
    let fer_end_x = ox_q4 + (s_q4 * 755) / 1000;
    let fer_end_y = oy_q4 + (s_q4 * 465) / 1000;
    let era_end_x = ox_q4 + (s_q4 * 800) / 1000;
    let era_end_y = oy_q4 + (s_q4 * 420) / 1000;

    // Perpendicular offset for 3D faceted barrel + tapered cone base (`(-1, -1) / sqrt(2)`)
    let perp = (hw * 71) / 100;

    // 1. Soft paper cast shadow beneath pencil
    let sh_dx = (s_q4 * 24 / 1000).max(8);
    let sh_dy = (s_q4 * 36 / 1000).max(11);
    draw_capsule_seg_slice(
        fb,
        fb_w,
        eff_h,
        tip_x + sh_dx,
        tip_y + sh_dy,
        era_end_x + sh_dx,
        era_end_y + sh_dy,
        hw,
        0x334155,
        64,
    );

    // 2. Coral eraser cap
    draw_capsule_seg_slice(fb, fb_w, eff_h, fer_end_x, fer_end_y, era_end_x, era_end_y, hw, 0xFB7185, 255);
    draw_capsule_seg_slice(
        fb,
        fb_w,
        eff_h,
        fer_end_x - perp / 2,
        fer_end_y - perp / 2,
        era_end_x - perp / 2,
        era_end_y - perp / 2,
        (hw * 42) / 100,
        0xFDA4AF,
        200,
    );

    // 3. Brushed silver metallic ferrule
    draw_capsule_seg_slice(fb, fb_w, eff_h, bar_end_x, bar_end_y, fer_end_x, fer_end_y, hw, 0x94A3B8, 255);
    draw_capsule_seg_slice(
        fb,
        fb_w,
        eff_h,
        bar_end_x - perp / 3,
        bar_end_y - perp / 3,
        fer_end_x - perp / 3,
        fer_end_y - perp / 3,
        (hw * 55) / 100,
        0xE2E8F0,
        235,
    );

    // 4. Faceted amber-gold wooden barrel (shaded lower + lit upper highlight ridge)
    draw_capsule_seg_slice(fb, fb_w, eff_h, cone_x, cone_y, bar_end_x, bar_end_y, hw, 0xD97706, 255);
    draw_capsule_seg_slice(
        fb,
        fb_w,
        eff_h,
        cone_x - perp / 3,
        cone_y - perp / 3,
        bar_end_x - perp / 3,
        bar_end_y - perp / 3,
        (hw * 56) / 100,
        0xFBBF24,
        245,
    );

    // 5. Tapered cedar wooden tip + sharp graphite nib
    fill_triangle_aa_slice(
        fb,
        fb_w,
        eff_h,
        tip_x,
        tip_y,
        cone_x - perp,
        cone_y - perp,
        cone_x + perp,
        cone_y + perp,
        0xFDE68A,
        255,
    );
    fill_triangle_aa_slice(
        fb,
        fb_w,
        eff_h,
        tip_x,
        tip_y,
        cone_x,
        cone_y,
        cone_x + perp,
        cone_y + perp,
        0xD4A373,
        215,
    );
    let nib_x = tip_x + ((cone_x - tip_x) * 42) / 100;
    let nib_y = tip_y + ((cone_y - tip_y) * 42) / 100;
    let nib_p = (perp * 42) / 100;
    fill_triangle_aa_slice(
        fb,
        fb_w,
        eff_h,
        tip_x,
        tip_y,
        nib_x - nib_p,
        nib_y - nib_p,
        nib_x + nib_p,
        nib_y + nib_p,
        0x1E293B,
        255,
    );

    stroke_squircle_apple_rim_slice(fb, fb_w, eff_h, x, y, size, 64, 22);
}

/// Apple Clock: dark rim-lit squircle, crisp luminous white dial, 12 radial hour tick marks,
/// and analytical SDF hour, minute, and signature crimson-orange second hands.
pub fn draw_icon_clock(
    fb: &mut [u32],
    fb_w: usize,
    fb_h: usize,
    x: usize,
    y: usize,
    size: usize,
) {
    let eff_h = effective_height(fb.len(), fb_w, fb_h);
    if eff_h == 0 || size < 14 || x >= fb_w || y >= eff_h {
        return;
    }
    fill_squircle_apple_base_slice(fb, fb_w, eff_h, x, y, size, 0x1E2636, 0x090D16, 84, 30);

    let s_q4 = (size as i64) * 16;
    let cx_q4 = (x as i64) * 16 + s_q4 / 2;
    let cy_q4 = (y as i64) * 16 + s_q4 / 2;

    // Crisp luminous watch dial
    fill_circle_shaded_slice(
        fb,
        fb_w,
        eff_h,
        cx_q4,
        cy_q4,
        (s_q4 * 408) / 1000,
        0xFFFFFF,
        0xF8FAFC,
        0xDCE4EE,
        255,
    );

    // 12 radial hour tick marks (cardinal 12/3/6/9 accented, symmetric rounded Q14 trig)
    let r_out = (s_q4 * 366) / 1000;
    let r_card = (s_q4 * 298) / 1000;
    let r_hour = (s_q4 * 324) / 1000;
    let card_hw = (s_q4 * 15 / 1000).max(5);
    let hour_hw = (s_q4 * 10 / 1000).max(4);
    for h_idx in 0..12i32 {
        let deg = h_idx * 30;
        let is_card = h_idx % 3 == 0;
        let r_in = if is_card { r_card } else { r_hour };
        let ca = cos_q14(deg);
        let sa = sin_q14(deg);
        draw_capsule_seg_slice(
            fb,
            fb_w,
            eff_h,
            cx_q4 + q14_mul(r_in, ca),
            cy_q4 + q14_mul(r_in, sa),
            cx_q4 + q14_mul(r_out, ca),
            cy_q4 + q14_mul(r_out, sa),
            if is_card { card_hw } else { hour_hw },
            if is_card { 0x0F172A } else { 0x475569 },
            if is_card { 242 } else { 205 },
        );
    }

    // Hour hand (~10:09 -> 215 deg)
    let h_len = (s_q4 * 205) / 1000;
    let h_hw = (s_q4 * 24 / 1000).max(8);
    draw_capsule_seg_slice(
        fb,
        fb_w,
        eff_h,
        cx_q4,
        cy_q4,
        cx_q4 + q14_mul(h_len, cos_q14(215)),
        cy_q4 + q14_mul(h_len, sin_q14(215)),
        h_hw,
        0x0F172A,
        255,
    );

    // Minute hand (~9 min -> 324 deg)
    let m_len = (s_q4 * 305) / 1000;
    let m_hw = (s_q4 * 18 / 1000).max(7);
    draw_capsule_seg_slice(
        fb,
        fb_w,
        eff_h,
        cx_q4,
        cy_q4,
        cx_q4 + q14_mul(m_len, cos_q14(324)),
        cy_q4 + q14_mul(m_len, sin_q14(324)),
        m_hw,
        0x0F172A,
        255,
    );

    // Signature Apple red-orange second hand with delicate counter-tail (75 deg)
    let s_fwd = (s_q4 * 328) / 1000;
    let s_tail = (s_q4 * 85) / 1000;
    let s_hw = (s_q4 * 10 / 1000).max(5);
    let sca = cos_q14(75);
    let ssa = sin_q14(75);
    draw_capsule_seg_slice(
        fb,
        fb_w,
        eff_h,
        cx_q4 - q14_mul(s_tail, sca),
        cy_q4 - q14_mul(s_tail, ssa),
        cx_q4 + q14_mul(s_fwd, sca),
        cy_q4 + q14_mul(s_fwd, ssa),
        s_hw,
        0xFF3B30,
        255,
    );

    // Concentric center pivot cap
    fill_circle_aa_slice(fb, fb_w, eff_h, cx_q4, cy_q4, (s_q4 * 46 / 1000).max(11), 0x0F172A, 255);
    fill_circle_aa_slice(fb, fb_w, eff_h, cx_q4, cy_q4, (s_q4 * 24 / 1000).max(6), 0xFF3B30, 255);

    stroke_squircle_apple_rim_slice(fb, fb_w, eff_h, x, y, size, 84, 30);
}

// ============================================================================
// Silky-Smooth System Micro-Glyphs (Menu Bar & Status Indicators)
// ============================================================================

/// Silky-smooth `14x16` 8-bit antialiased Apple silhouette alpha-mask matching x86_64 Sequoia
/// (graceful curved leaf, balanced right bite curve, symmetric bottom lobes, subtle bright shadow).
pub fn draw_apple_logo_slice(
    fb: &mut [u32],
    fb_w: usize,
    fb_h: usize,
    x: usize,
    y: usize,
    color: u32,
) {
    const MASK_14X16: [[u8; 14]; 16] = [
        [0, 0, 0, 0, 0, 0, 0, 0, 96, 184, 34, 0, 0, 0],
        [0, 0, 0, 0, 0, 0, 32, 204, 252, 172, 14, 0, 0, 0],
        [0, 0, 0, 0, 0, 0, 154, 252, 198, 28, 0, 0, 0, 0],
        [0, 0, 0, 0, 0, 26, 192, 122, 0, 0, 0, 0, 0, 0],
        [0, 0, 38, 172, 234, 208, 130, 136, 214, 238, 166, 36, 0, 0],
        [0, 78, 236, 255, 255, 255, 248, 248, 255, 255, 255, 226, 64, 0],
        [24, 214, 255, 255, 255, 255, 255, 255, 255, 255, 248, 150, 10, 0],
        [70, 250, 255, 255, 255, 255, 255, 255, 255, 255, 166, 8, 0, 0],
        [86, 255, 255, 255, 255, 255, 255, 255, 255, 246, 118, 0, 0, 0],
        [66, 250, 255, 255, 255, 255, 255, 255, 255, 255, 178, 18, 0, 0],
        [24, 216, 255, 255, 255, 255, 255, 255, 255, 255, 255, 218, 48, 0],
        [0, 130, 252, 255, 255, 255, 255, 255, 255, 255, 255, 244, 74, 0],
        [0, 40, 216, 255, 255, 255, 255, 255, 255, 255, 255, 208, 28, 0],
        [0, 0, 94, 244, 255, 255, 255, 255, 255, 255, 238, 84, 0, 0],
        [0, 0, 10, 138, 246, 250, 198, 198, 250, 244, 130, 8, 0, 0],
        [0, 0, 0, 16, 98, 134, 36, 36, 134, 98, 14, 0, 0, 0],
    ];
    let eff_h = effective_height(fb.len(), fb_w, fb_h);
    if eff_h == 0 || x >= fb_w || y >= eff_h {
        return;
    }
    let ox = x.saturating_sub(1);
    let oy = y.saturating_sub(1);
    let bright = (((color >> 16) & 0xFF) + ((color >> 8) & 0xFF) + (color & 0xFF)) > 380;

    if bright {
        for (dy, row_mask) in MASK_14X16.iter().enumerate() {
            let py = oy + dy + 1;
            if py >= eff_h {
                break;
            }
            let row = py * fb_w;
            for (dx, &a) in row_mask.iter().enumerate() {
                if a == 0 {
                    continue;
                }
                let px = ox + dx;
                if px < fb_w {
                    let sh = ((a as u16 * 64) / 255) as u8;
                    let idx = row + px;
                    fb[idx] = blend_pixel(fb[idx], 0x020610, sh);
                }
            }
        }
    }

    for (dy, row_mask) in MASK_14X16.iter().enumerate() {
        let py = oy + dy;
        if py >= eff_h {
            break;
        }
        let row = py * fb_w;
        for (dx, &a) in row_mask.iter().enumerate() {
            if a == 0 {
                continue;
            }
            let px = ox + dx;
            if px < fb_w {
                let idx = row + px;
                fb[idx] = blend_pixel(fb[idx], color, a);
            }
        }
    }
}

// ============================================================================
// Pure-Integer SF-Rounded Vector Clock Digits (`0..9` + `:`)
// ============================================================================

/// Returns the pixel width of `text` rendered with `draw_vector_digits_aa(..., digit_h, ...)`.
pub fn vector_digits_width(digit_h: usize, text: &str) -> usize {
    let h = digit_h.max(12);
    let dw = ((h * 58) / 100).max(8);
    let cw = ((h * 26) / 100).max(4);
    let gap = ((h * 14) / 100).max(2);
    let mut total = 0usize;
    let mut count = 0usize;
    for ch in text.chars() {
        let adv = match ch {
            ':' => cw,
            ' ' => cw,
            _ => dw,
        };
        if count > 0 {
            total = total.saturating_add(gap);
        }
        total = total.saturating_add(adv);
        count += 1;
    }
    total
}

#[allow(clippy::too_many_arguments)]
fn stroke_rounded_oval_sdf(
    fb: &mut [u32],
    fb_w: usize,
    eff_h: usize,
    cx_q4: i64,
    cy_q4: i64,
    rx_q4: i64,
    ry_q4: i64,
    half_w_q4: i64,
    color: u32,
    alpha: u8,
) {
    if eff_h == 0 || rx_q4 <= 0 || ry_q4 <= 0 || half_w_q4 <= 0 || alpha == 0 {
        return;
    }
    let rad_q4 = rx_q4.min(ry_q4);
    let hx_q4 = (rx_q4 - rad_q4).max(0);
    let hy_q4 = (ry_q4 - rad_q4).max(0);
    let reach_x = rx_q4 + half_w_q4 + 24;
    let reach_y = ry_q4 + half_w_q4 + 24;
    let min_x = ((cx_q4 - reach_x) / 16).max(0) as usize;
    let min_y = ((cy_q4 - reach_y) / 16).max(0) as usize;
    let max_x = (((cx_q4 + reach_x + 15) / 16).max(0) as usize).min(fb_w);
    let max_y = (((cy_q4 + reach_y + 15) / 16).max(0) as usize).min(eff_h);

    for py in min_y..max_y {
        let ay = ((py as i64) * 16 + 8 - cy_q4).abs();
        let qy = ay - hy_q4;
        let row = py * fb_w;
        for px in min_x..max_x {
            let ax = ((px as i64) * 16 + 8 - cx_q4).abs();
            let qx = ax - hx_q4;
            let sd_shape = if qx > 0 && qy > 0 {
                isqrt_u64((qx * qx + qy * qy) as u64) as i64 - rad_q4
            } else {
                qx.max(qy) - rad_q4
            };
            let cov = sdf_cov_q4(sd_shape.abs() - half_w_q4) as u32;
            if cov > 0 {
                let eff = ((alpha as u32 * cov + 127) / 255) as u8;
                let idx = row + px;
                fb[idx] = blend_pixel(fb[idx], color, eff);
            }
        }
    }
}

/// Renders smooth anti-aliased rounded-stroke vector clock digits (`0..9` and `:`) in pure integer
/// Q4 SDF arithmetic (zero-alloc, zero floating-point) for Apple-grade iOS Phone & widget clocks.
#[allow(clippy::too_many_arguments)]
pub fn draw_vector_digits_aa(
    fb: &mut [u32],
    fb_w: usize,
    fb_h: usize,
    x: usize,
    y: usize,
    digit_h: usize,
    text: &str,
    color: u32,
    alpha: u8,
) {
    let eff_h = effective_height(fb.len(), fb_w, fb_h);
    if eff_h == 0 || alpha == 0 || x >= fb_w || y >= eff_h {
        return;
    }
    let h = digit_h.max(12);
    let dw = ((h * 58) / 100).max(8);
    let cw = ((h * 26) / 100).max(4);
    let gap = ((h * 14) / 100).max(2);
    let w_q4 = (dw as i64) * 16;
    let h_q4 = (h as i64) * 16;
    let hw_q4 = ((h_q4 * 62) / 1000).clamp(11, 32);
    let oy_q4 = (y as i64) * 16;

    let mut cur_x = x;
    for ch in text.chars() {
        let ox_q4 = (cur_x as i64) * 16;
        let pt = |nx: i64, ny: i64| -> (i64, i64) {
            (ox_q4 + (w_q4 * nx) / 1000, oy_q4 + (h_q4 * ny) / 1000)
        };
        let adv = match ch {
            '0' => {
                stroke_rounded_oval_sdf(
                    fb,
                    fb_w,
                    eff_h,
                    ox_q4 + w_q4 / 2,
                    oy_q4 + h_q4 / 2,
                    (w_q4 * 380) / 1000,
                    (h_q4 * 410) / 1000,
                    hw_q4,
                    color,
                    alpha,
                );
                dw
            }
            '1' => {
                let pts = [pt(240, 235), pt(540, 100), pt(540, 900)];
                draw_polyline_sdf_slice(fb, fb_w, eff_h, &pts, hw_q4, color, alpha);
                dw
            }
            '2' => {
                let p0 = pt(175, 290);
                let p1 = pt(500, 60);
                let p2 = pt(825, 285);
                let p3 = pt(810, 490);
                let p4 = pt(165, 900);
                let p5 = pt(855, 900);
                let mut poly = [(0i64, 0i64); 19];
                for i in 0..=8i64 {
                    let u = 8 - i;
                    let w0 = u * u;
                    let w1 = 2 * u * i;
                    let w2 = i * i;
                    poly[i as usize] = (
                        (w0 * p0.0 + w1 * p1.0 + w2 * p2.0 + 32) / 64,
                        (w0 * p0.1 + w1 * p1.1 + w2 * p2.1 + 32) / 64,
                    );
                }
                for i in 1..=8i64 {
                    let u = 8 - i;
                    let w0 = u * u;
                    let w1 = 2 * u * i;
                    let w2 = i * i;
                    poly[(8 + i) as usize] = (
                        (w0 * p2.0 + w1 * p3.0 + w2 * p4.0 + 32) / 64,
                        (w0 * p2.1 + w1 * p3.1 + w2 * p4.1 + 32) / 64,
                    );
                }
                poly[17] = p4;
                poly[18] = p5;
                draw_polyline_sdf_slice(fb, fb_w, eff_h, &poly, hw_q4, color, alpha);
                dw
            }
            '3' => {
                let mut poly = [(0i64, 0i64); 25];
                let a0 = pt(190, 225);
                let a1 = pt(520, 50);
                let a2 = pt(805, 275);
                let a3 = pt(790, 480);
                let a4 = pt(430, 495);
                let b1 = pt(860, 515);
                let b2 = pt(840, 760);
                let b3 = pt(520, 955);
                let b4 = pt(165, 780);
                for i in 0..=6i64 {
                    let u = 6 - i;
                    poly[i as usize] = (
                        (u * u * a0.0 + 2 * u * i * a1.0 + i * i * a2.0 + 18) / 36,
                        (u * u * a0.1 + 2 * u * i * a1.1 + i * i * a2.1 + 18) / 36,
                    );
                }
                for i in 1..=6i64 {
                    let u = 6 - i;
                    poly[(6 + i) as usize] = (
                        (u * u * a2.0 + 2 * u * i * a3.0 + i * i * a4.0 + 18) / 36,
                        (u * u * a2.1 + 2 * u * i * a3.1 + i * i * a4.1 + 18) / 36,
                    );
                }
                for i in 1..=6i64 {
                    let u = 6 - i;
                    poly[(12 + i) as usize] = (
                        (u * u * a4.0 + 2 * u * i * b1.0 + i * i * b2.0 + 18) / 36,
                        (u * u * a4.1 + 2 * u * i * b1.1 + i * i * b2.1 + 18) / 36,
                    );
                }
                for i in 1..=6i64 {
                    let u = 6 - i;
                    poly[(18 + i) as usize] = (
                        (u * u * b2.0 + 2 * u * i * b3.0 + i * i * b4.0 + 18) / 36,
                        (u * u * b2.1 + 2 * u * i * b3.1 + i * i * b4.1 + 18) / 36,
                    );
                }
                draw_polyline_sdf_slice(fb, fb_w, eff_h, &poly, hw_q4, color, alpha);
                dw
            }
            '4' => {
                let diag = [pt(665, 110), pt(145, 650), pt(865, 650)];
                draw_polyline_sdf_slice(fb, fb_w, eff_h, &diag, hw_q4, color, alpha);
                let s0 = pt(665, 110);
                let s1 = pt(665, 900);
                draw_capsule_seg_slice(fb, fb_w, eff_h, s0.0, s0.1, s1.0, s1.1, hw_q4, color, alpha);
                dw
            }
            '5' => {
                let mut poly = [(0i64, 0i64); 19];
                poly[0] = pt(810, 105);
                poly[1] = pt(235, 105);
                poly[2] = pt(195, 455);
                let c0 = pt(195, 455);
                let c1 = pt(560, 315);
                let c2 = pt(840, 620);
                let c3 = pt(825, 920);
                let c4 = pt(495, 915);
                let c5 = pt(235, 910);
                let c6 = pt(170, 775);
                for i in 1..=8i64 {
                    let u = 8 - i;
                    poly[(2 + i) as usize] = (
                        (u * u * c0.0 + 2 * u * i * c1.0 + i * i * c2.0 + 32) / 64,
                        (u * u * c0.1 + 2 * u * i * c1.1 + i * i * c2.1 + 32) / 64,
                    );
                }
                for i in 1..=4i64 {
                    let u = 4 - i;
                    poly[(10 + i) as usize] = (
                        (u * u * c2.0 + 2 * u * i * c3.0 + i * i * c4.0 + 8) / 16,
                        (u * u * c2.1 + 2 * u * i * c3.1 + i * i * c4.1 + 8) / 16,
                    );
                }
                for i in 1..=4i64 {
                    let u = 4 - i;
                    poly[(14 + i) as usize] = (
                        (u * u * c4.0 + 2 * u * i * c5.0 + i * i * c6.0 + 8) / 16,
                        (u * u * c4.1 + 2 * u * i * c5.1 + i * i * c6.1 + 8) / 16,
                    );
                }
                draw_polyline_sdf_slice(fb, fb_w, eff_h, &poly, hw_q4, color, alpha);
                dw
            }
            '6' => {
                stroke_rounded_oval_sdf(
                    fb,
                    fb_w,
                    eff_h,
                    ox_q4 + w_q4 / 2,
                    oy_q4 + (h_q4 * 675) / 1000,
                    (w_q4 * 365) / 1000,
                    (h_q4 * 240) / 1000,
                    hw_q4,
                    color,
                    alpha,
                );
                let p0 = pt(145, 650);
                let p1 = pt(140, 120);
                let p2 = pt(740, 130);
                draw_quad_bezier_slice(
                    fb,
                    fb_w,
                    eff_h,
                    p0.0,
                    p0.1,
                    p1.0,
                    p1.1,
                    p2.0,
                    p2.1,
                    hw_q4,
                    color,
                    alpha,
                );
                dw
            }
            '7' => {
                let mut poly = [(0i64, 0i64); 10];
                poly[0] = pt(165, 105);
                poly[1] = pt(840, 105);
                let p0 = pt(840, 105);
                let p1 = pt(565, 480);
                let p2 = pt(390, 900);
                for i in 1..=8i64 {
                    let u = 8 - i;
                    poly[(1 + i) as usize] = (
                        (u * u * p0.0 + 2 * u * i * p1.0 + i * i * p2.0 + 32) / 64,
                        (u * u * p0.1 + 2 * u * i * p1.1 + i * i * p2.1 + 32) / 64,
                    );
                }
                draw_polyline_sdf_slice(fb, fb_w, eff_h, &poly, hw_q4, color, alpha);
                dw
            }
            '8' => {
                stroke_rounded_oval_sdf(
                    fb,
                    fb_w,
                    eff_h,
                    ox_q4 + w_q4 / 2,
                    oy_q4 + (h_q4 * 285) / 1000,
                    (w_q4 * 320) / 1000,
                    (h_q4 * 190) / 1000,
                    hw_q4,
                    color,
                    alpha,
                );
                stroke_rounded_oval_sdf(
                    fb,
                    fb_w,
                    eff_h,
                    ox_q4 + w_q4 / 2,
                    oy_q4 + (h_q4 * 695) / 1000,
                    (w_q4 * 375) / 1000,
                    (h_q4 * 220) / 1000,
                    hw_q4,
                    color,
                    alpha,
                );
                dw
            }
            '9' => {
                stroke_rounded_oval_sdf(
                    fb,
                    fb_w,
                    eff_h,
                    ox_q4 + w_q4 / 2,
                    oy_q4 + (h_q4 * 325) / 1000,
                    (w_q4 * 365) / 1000,
                    (h_q4 * 235) / 1000,
                    hw_q4,
                    color,
                    alpha,
                );
                let p0 = pt(855, 355);
                let p1 = pt(860, 880);
                let p2 = pt(260, 875);
                draw_quad_bezier_slice(
                    fb,
                    fb_w,
                    eff_h,
                    p0.0,
                    p0.1,
                    p1.0,
                    p1.1,
                    p2.0,
                    p2.1,
                    hw_q4,
                    color,
                    alpha,
                );
                dw
            }
            ':' => {
                let cx = ox_q4 + (cw as i64) * 8;
                let dot_r = (hw_q4 * 128) / 100;
                fill_circle_shaded_slice(
                    fb,
                    fb_w,
                    eff_h,
                    cx,
                    oy_q4 + (h_q4 * 340) / 1000,
                    dot_r,
                    color,
                    color,
                    color,
                    alpha,
                );
                fill_circle_shaded_slice(
                    fb,
                    fb_w,
                    eff_h,
                    cx,
                    oy_q4 + (h_q4 * 680) / 1000,
                    dot_r,
                    color,
                    color,
                    color,
                    alpha,
                );
                cw
            }
            ' ' => cw,
            _ => dw,
        };
        cur_x = cur_x.saturating_add(adv + gap);
        if cur_x >= fb_w {
            break;
        }
    }
}

/// 3-arc rounded-cap analytical SDF Wi-Fi indicator plus origin dot (`~13x10` footprint).
#[allow(clippy::too_many_arguments)]
pub fn draw_wifi_icon_slice(
    fb: &mut [u32],
    fb_w: usize,
    fb_h: usize,
    x: usize,
    y: usize,
    color: u32,
    active: bool,
) {
    let eff_h = effective_height(fb.len(), fb_w, fb_h);
    if eff_h == 0 || x >= fb_w || y >= eff_h {
        return;
    }
    let cx_q4 = ((x + 6) as i64) * 16 + 8;
    let cy_q4 = ((y + 8) as i64) * 16 + 4;
    let base_a = if active { 242u8 } else { 96u8 };

    draw_arc_aa_slice(fb, fb_w, eff_h, cx_q4, cy_q4, 126, 228, 312, 9, color, base_a);
    draw_arc_aa_slice(fb, fb_w, eff_h, cx_q4, cy_q4, 88, 228, 312, 9, color, base_a);
    draw_arc_aa_slice(fb, fb_w, eff_h, cx_q4, cy_q4, 50, 228, 312, 9, color, base_a);
    fill_circle_aa_slice(fb, fb_w, eff_h, cx_q4, cy_q4, 17, color, base_a);
}

/// Crisp anti-aliased rounded battery shell, smooth terminal nub, and proportional charge fill (`18x9`).
pub fn draw_battery_icon_slice(
    fb: &mut [u32],
    fb_w: usize,
    fb_h: usize,
    x: usize,
    y: usize,
    pct: u8,
) {
    let eff_h = effective_height(fb.len(), fb_w, fb_h);
    if eff_h == 0 || x >= fb_w || y >= eff_h {
        return;
    }
    // Outer translucent shell + smooth rounded right terminal nub
    stroke_rounded_rect_slice(fb, fb_w, eff_h, x, y, 16, 9, 2, 0xE2E8F0, 215);
    fill_rounded_rect_slice(fb, fb_w, eff_h, x + 16, y + 2, 2, 5, 1, 0xCBD5E1, 205);

    let clamped = pct.min(100) as usize;
    if clamped > 0 {
        let fill_w = ((12 * clamped) / 100).max(2).min(12);
        let fill_col = if clamped <= 20 {
            0xFB7185
        } else if clamped <= 45 {
            0xFBBF24
        } else {
            0x4ADE80
        };
        fill_rounded_rect_slice(fb, fb_w, eff_h, x + 2, y + 2, fill_w, 5, 1, fill_col, 255);
        // Subtle top gloss line across charge bar
        if fill_w >= 4 {
            fill_rounded_rect_slice(fb, fb_w, eff_h, x + 3, y + 2, fill_w - 2, 1, 0, 0xFFFFFF, 72);
        }
    }
}

/// 4 graduated rounded-top cellular signal bars (`12x9` footprint; `bars` in `0..=4`).
pub fn draw_signal_bars_slice(
    fb: &mut [u32],
    fb_w: usize,
    fb_h: usize,
    x: usize,
    y: usize,
    bars: u8,
) {
    let eff_h = effective_height(fb.len(), fb_w, fb_h);
    if eff_h == 0 || x >= fb_w || y >= eff_h {
        return;
    }
    let active_bars = bars.min(4) as usize;
    for i in 0..4usize {
        let bh = 3 + i * 2;
        let bx = x + i * 3;
        let by = y + 9usize.saturating_sub(bh);
        let (col, alpha) = if i < active_bars {
            (0x4ADE80u32, 245u8)
        } else {
            (0x94A3B8u32, 108u8)
        };
        fill_rounded_rect_slice(fb, fb_w, eff_h, bx, by, 2, bh, 1, col, alpha);
    }
}

/// Crisp anti-aliased Apple Silicon chip micro-glyph (`10x10` footprint).
pub fn draw_chip_icon_slice(
    fb: &mut [u32],
    fb_w: usize,
    fb_h: usize,
    x: usize,
    y: usize,
    color: u32,
) {
    let eff_h = effective_height(fb.len(), fb_w, fb_h);
    if eff_h == 0 || x >= fb_w || y >= eff_h {
        return;
    }
    let ox = (x as i64) * 16;
    let oy = (y as i64) * 16;

    // 8 machined outer silicon pins (2 per side)
    let pins: [(i64, i64, i64, i64); 8] = [
        (ox + 56, oy + 8, ox + 56, oy + 30),
        (ox + 104, oy + 8, ox + 104, oy + 30),
        (ox + 56, oy + 130, ox + 56, oy + 152),
        (ox + 104, oy + 130, ox + 104, oy + 152),
        (ox + 8, oy + 56, ox + 30, oy + 56),
        (ox + 8, oy + 104, ox + 30, oy + 104),
        (ox + 130, oy + 56, ox + 152, oy + 56),
        (ox + 130, oy + 104, ox + 152, oy + 104),
    ];
    for &(px0, py0, px1, py1) in &pins {
        draw_capsule_seg_slice(fb, fb_w, eff_h, px0, py0, px1, py1, 7, color, 215);
    }

    // Rounded silicon die package + dark recessed core + tiny specular die glint
    fill_rounded_rect_slice(fb, fb_w, eff_h, x + 2, y + 2, 6, 6, 2, color, 240);
    fill_rounded_rect_slice(fb, fb_w, eff_h, x + 3, y + 3, 4, 4, 1, 0x0B1224, 235);
    fill_rounded_rect_slice(fb, fb_w, eff_h, x + 4, y + 4, 2, 2, 0, color, 175);
}

// ============================================================================
// Zero-Alloc Boot Self-Test (`icons_v71_selftest`)
// ============================================================================

#[repr(transparent)]
struct IconTestCell<T>(UnsafeCell<T>);

unsafe impl<T> Sync for IconTestCell<T> {}

impl<T> IconTestCell<T> {
    const fn new(v: T) -> Self {
        Self(UnsafeCell::new(v))
    }

    #[inline]
    fn as_ptr(&self) -> *mut T {
        self.0.get()
    }
}

const TEST_DIM: usize = 64;
static ICON_TEST_FB: IconTestCell<[u32; TEST_DIM * TEST_DIM]> =
    IconTestCell::new([0u32; TEST_DIM * TEST_DIM]);

#[inline]
fn pixel_luma(px: u32) -> u32 {
    let r = (px >> 16) & 0xFF;
    let g = (px >> 8) & 0xFF;
    let b = px & 0xFF;
    (r * 77 + g * 150 + b * 29) >> 8
}

fn measure_box_stats(fb: &[u32], stride: usize, x: usize, y: usize, w: usize, h: usize) -> (u64, usize, u32) {
    let mut hash: u64 = 0xCBF2_9CE4_8422_2325;
    let mut min_l = 255u32;
    let mut max_l = 0u32;
    let mut buckets = [0u64; 4];

    for py in y..(y + h) {
        let row = py * stride;
        for px in x..(x + w) {
            let c = fb[row + px] & 0x00FF_FFFF;
            hash ^= c as u64;
            hash = hash.wrapping_mul(0x0000_0100_0000_01B3);
            let l = pixel_luma(c);
            if l < min_l {
                min_l = l;
            }
            if l > max_l {
                max_l = l;
            }
            buckets[(l as usize) >> 6] |= 1u64 << ((l as usize) & 63);
        }
    }
    let distinct = (buckets[0].count_ones()
        + buckets[1].count_ones()
        + buckets[2].count_ones()
        + buckets[3].count_ones()) as usize;
    (hash, distinct, max_l.saturating_sub(min_l))
}

/// Verifies all 9 unified Apple app icons (at `16px` and `36px`), all 5 system micro-glyphs,
/// squircle corner transparency, pairwise icon distinctness, and panic-free degenerate/truncated
/// slice bounds safety using a zero-alloc `.bss` buffer.
pub fn icons_v71_selftest() -> bool {
    const BG: u32 = 0x141B2D;
    let fb = unsafe { &mut *ICON_TEST_FB.as_ptr() };

    type IconFn = fn(&mut [u32], usize, usize, usize, usize, usize);
    let icon_fns: [IconFn; 9] = [
        draw_icon_finder,
        draw_icon_terminal,
        draw_icon_photos,
        draw_icon_safari,
        draw_icon_activity,
        draw_icon_settings,
        draw_icon_files,
        draw_icon_editor,
        draw_icon_clock,
    ];

    // 1. Verify squircle corner transparency & rich luminance variance across all 9 icons at 36px and 16px
    let mut hashes_36 = [0u64; 9];
    for (idx, &draw_fn) in icon_fns.iter().enumerate() {
        for px in fb.iter_mut() {
            *px = BG;
        }
        let ox = 14usize;
        let oy = 14usize;
        draw_fn(fb, TEST_DIM, TEST_DIM, ox, oy, 36);

        let (h36, distinct36, span36) = measure_box_stats(fb, TEST_DIM, ox, oy, 36, 36);
        if distinct36 < 12 || span36 < 75 {
            return false;
        }
        // Extreme outer corner `(ox, oy)` lies outside n=4 squircle (`cov == 0`), so it must stay dark
        // backdrop/shadow and never be overwritten by bright icon interior pixels.
        let corner_luma = pixel_luma(fb[oy * TEST_DIM + ox]);
        if squircle_rect_coverage(0, 0, 36, 36, squircle_radius(36)) != 0 || corner_luma > 42 {
            return false;
        }
        hashes_36[idx] = h36;

        // Compact 16px verification
        for px in fb.iter_mut() {
            *px = BG;
        }
        draw_fn(fb, TEST_DIM, TEST_DIM, 20, 20, 16);
        let (_, distinct16, span16) = measure_box_stats(fb, TEST_DIM, 20, 20, 16, 16);
        if distinct16 < 6 || span16 < 55 {
            return false;
        }
    }

    // Every app icon must render a unique visual signature at 36px
    for i in 0..hashes_36.len() {
        for j in (i + 1)..hashes_36.len() {
            if hashes_36[i] == hashes_36[j] {
                return false;
            }
        }
    }

    // 2. Verify all 5 silky-smooth system micro-glyphs produce anti-aliased non-blank output
    let mut check_micro = |draw: &dyn Fn(&mut [u32])| -> bool {
        for px in fb.iter_mut() {
            *px = 0x080F1E;
        }
        draw(fb);
        let mut changed = 0usize;
        let mut max_l = 0u32;
        for &px in fb.iter() {
            if (px & 0x00FF_FFFF) != 0x080F1E {
                changed += 1;
                let l = pixel_luma(px);
                if l > max_l {
                    max_l = l;
                }
            }
        }
        changed >= 12 && max_l >= 120
    };

    if !check_micro(&|buf| draw_apple_logo_slice(buf, TEST_DIM, TEST_DIM, 10, 10, 0xF8FAFC)) {
        return false;
    }
    if !check_micro(&|buf| draw_wifi_icon_slice(buf, TEST_DIM, TEST_DIM, 10, 10, 0xF8FAFC, true)) {
        return false;
    }
    if !check_micro(&|buf| draw_battery_icon_slice(buf, TEST_DIM, TEST_DIM, 10, 10, 82)) {
        return false;
    }
    if !check_micro(&|buf| draw_signal_bars_slice(buf, TEST_DIM, TEST_DIM, 10, 10, 4)) {
        return false;
    }
    if !check_micro(&|buf| draw_chip_icon_slice(buf, TEST_DIM, TEST_DIM, 10, 10, 0x7DD3FC)) {
        return false;
    }

    // 3. Degenerate, tiny, and truncated slice safety checks (must never panic)
    for &draw_fn in &icon_fns {
        draw_fn(&mut [], 0, 0, 0, 0, 36);
        draw_fn(&mut [], 640, 480, 10, 10, 36);
        draw_fn(&mut fb[..16 * 16], 16, 16, 0, 0, 16);
        draw_fn(&mut fb[..16 * 16], 16, 16, 12, 12, 36);
        draw_fn(&mut fb[..100], 640, 480, 0, 0, 36);
        draw_fn(fb, TEST_DIM, TEST_DIM, 8, 8, 0);
        draw_fn(fb, TEST_DIM, TEST_DIM, 8, 8, 8);
        draw_fn(fb, TEST_DIM, TEST_DIM, 4, 4, 48);
    }
    draw_apple_logo_slice(&mut [], 640, 480, 0, 0, 0xFFFFFF);
    draw_apple_logo_slice(&mut fb[..100], 640, 480, 0, 0, 0xFFFFFF);
    draw_wifi_icon_slice(&mut [], 0, 0, 0, 0, 0xFFFFFF, true);
    draw_wifi_icon_slice(&mut fb[..100], 640, 480, 0, 0, 0xFFFFFF, false);
    draw_battery_icon_slice(&mut [], 640, 480, 0, 0, 50);
    draw_battery_icon_slice(&mut fb[..100], 640, 480, 0, 0, 15);
    draw_signal_bars_slice(&mut [], 640, 480, 0, 0, 3);
    draw_signal_bars_slice(&mut fb[..100], 640, 480, 0, 0, 0);
    draw_chip_icon_slice(&mut [], 640, 480, 0, 0, 0x7DD3FC);
    draw_chip_icon_slice(&mut fb[..100], 640, 480, 0, 0, 0x7DD3FC);

    true
}

/// Verifies v73 Apple Silicon SDF upgrades: 24% squircle geometry, 1.5px (`[-12..+12]`) SDF
/// smoothstep coverage, pairwise distinct vector clock digits (`0..9` + `:`), and smooth AA text.
pub fn icons_v73_aa_selftest() -> bool {
    if squircle_radius(36) != 8 || sdf_cov_q4(-12) != 255 || sdf_cov_q4(12) != 0 {
        return false;
    }
    let mid_cov = sdf_cov_q4(0);
    if !(120..=136).contains(&mid_cov) {
        return false;
    }
    let fb = unsafe { &mut *ICON_TEST_FB.as_ptr() };

    // 1. Verify all 10 vector clock digits render distinct smooth anti-aliased silhouettes
    let digits = ["0", "1", "2", "3", "4", "5", "6", "7", "8", "9"];
    let mut hashes = [0u64; 10];
    for (idx, &d) in digits.iter().enumerate() {
        for px in fb.iter_mut() {
            *px = 0x0A1020;
        }
        draw_vector_digits_aa(fb, TEST_DIM, TEST_DIM, 20, 16, 26, d, 0xFFFFFF, 255);
        let (h, distinct, span) = measure_box_stats(fb, TEST_DIM, 16, 12, 24, 34);
        if distinct < 5 || span < 140 {
            return false;
        }
        hashes[idx] = h;
    }
    for i in 0..hashes.len() {
        for j in (i + 1)..hashes.len() {
            if hashes[i] == hashes[j] {
                return false;
            }
        }
    }

    // 2. Verify full clock string `09:41` + width measurement + degenerate slice safety
    if vector_digits_width(22, "09:41") < 40 {
        return false;
    }
    for px in fb.iter_mut() {
        *px = 0x0A1020;
    }
    draw_vector_digits_aa(fb, TEST_DIM, TEST_DIM, 2, 16, 22, "09:41", 0xF8FAFC, 255);
    let (_, clock_dist, clock_span) = measure_box_stats(fb, TEST_DIM, 0, 12, TEST_DIM, 30);
    if clock_dist < 6 || clock_span < 140 {
        return false;
    }
    draw_vector_digits_aa(&mut [], 0, 0, 0, 0, 22, "09:41", 0xFFFFFF, 255);
    draw_vector_digits_aa(&mut fb[..64], 640, 480, 0, 0, 22, "09:41", 0xFFFFFF, 255);

    // 3. Verify smooth AA text + shadow rendering on `.bss` test canvas
    for px in fb.iter_mut() {
        *px = 0x10182B;
    }
    crate::ui::draw_text_aa(fb, TEST_DIM, TEST_DIM, 4, 10, 56, "WMOS 09", 0xFFFFFF, true);
    crate::ui::draw_text_aa_shadow(fb, TEST_DIM, TEST_DIM, 4, 26, 56, "Sequoia", 0xF8FAFC, false, 140);
    let (_, txt_dist, txt_span) = measure_box_stats(fb, TEST_DIM, 2, 8, 60, 30);
    if txt_dist < 6 || txt_span < 120 {
        return false;
    }

    true
}
