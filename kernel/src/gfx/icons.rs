//! Pure-integer Apple macOS Sequoia / iOS 18 analytical SDF squircle icons, desktop artwork,
//! and silky-smooth menu bar & media micro-glyphs (`#![no_std]`, zero floats).

use crate::boot_info::FramebufferInfo;
use crate::gfx::color::{self, Color};
use crate::gfx::fb::{self, Framebuffer};
use crate::gfx::shortcuts::{DesktopShortcut, ShortcutTarget};
use crate::gfx::wallpaper;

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
/// cleanly into a subtle dark bottom inner bevel) over multi-layer squircle compositions.
fn draw_squircle_specular_overlay(
    fb: &mut Framebuffer,
    x: usize,
    y: usize,
    size: usize,
    rim_alpha: u8,
) {
    if size < 6 || rim_alpha == 0 {
        return;
    }
    let r = squircle_radius(size);
    let inner_r = r.saturating_sub(1);
    let denom = size.saturating_sub(1);
    let rim_top_end = (size * 68 / 100).max(1);
    let bot_start = (size * 72 / 100).min(denom);
    let bot_span = denom.saturating_sub(bot_start).max(1);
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
                    let sub_lip = rim_alpha / 3;
                    if sub_lip > 0 {
                        fb.blend_pixel(px, py, color::WHITE, sub_lip);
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
                    fb.blend_pixel(px, py, color::WHITE, eff);
                }
            }
            if ry >= bot_start {
                let bevel_a = ((34u32 * ((ry - bot_start) as u32)) / (bot_span as u32)) as u8;
                let eff = mul_alpha(bevel_a, rim_weight);
                if eff > 0 {
                    fb.blend_pixel(px, py, Color::rgb(0, 0, 0), eff);
                }
            }
        }
    }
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

/// Renders one of the 13 built-in macOS Sequoia / iOS 18 glossy squircle application icons.
pub fn draw_dock_icon(fb: &mut Framebuffer, x: usize, y: usize, size: usize, app_idx: usize) {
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
                Color::rgb(30, 38, 54),
                Color::rgb(10, 14, 24),
                74,
                34,
            );
            if size < 14 {
                return;
            }
            let cx_q4 = pm_q4(x, 500, size);
            let cy_q4 = pm_q4(y, 500, size);
            let dial_r2 = q4_to_half(pm_len_q4(405, size)).max(4);
            fb.draw_circle_shaded_aa(
                q4_to_half(cx_q4),
                q4_to_half(cy_q4),
                dial_r2,
                Color::rgb(255, 255, 255),
                Color::rgb(246, 249, 253),
                Color::rgb(212, 222, 236),
                255,
            );
            // 12 crisp radial hour tick marks (cardinal 12/3/6/9 slightly bolder & longer)
            let r_out = pm_len_q4(366, size);
            let r_card = pm_len_q4(294, size);
            let r_hour = pm_len_q4(324, size);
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
                        Color::rgb(18, 24, 36)
                    } else {
                        Color::rgb(96, 108, 128)
                    },
                    if is_card { 244 } else { 205 },
                );
            }
            // Apple 10:09 hour & minute hands + signature crimson-orange second hand
            let h_len = pm_len_q4(206, size);
            let h_hw = pm_len_q4(23, size).max(8);
            fb.draw_capsule_seg_aa(
                cx_q4,
                cy_q4,
                cx_q4 + ((h_len * cos_q14(215)) >> 14),
                cy_q4 + ((h_len * sin_q14(215)) >> 14),
                h_hw,
                Color::rgb(18, 24, 36),
                255,
            );
            let m_len = pm_len_q4(308, size);
            let m_hw = pm_len_q4(17, size).max(7);
            fb.draw_capsule_seg_aa(
                cx_q4,
                cy_q4,
                cx_q4 + ((m_len * cos_q14(324)) >> 14),
                cy_q4 + ((m_len * sin_q14(324)) >> 14),
                m_hw,
                Color::rgb(18, 24, 36),
                255,
            );
            let s_fwd = pm_len_q4(328, size);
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
        }
        "sysbench" => {
            fb.fill_squircle_apple_base(
                x,
                y,
                size,
                Color::rgb(14, 116, 144),
                Color::rgb(12, 22, 42),
                72,
                34,
            );
            if size < 14 {
                return;
            }
            let cx_q4 = pm_q4(x, 500, size);
            let cy_q4 = pm_q4(y, 540, size);
            let gauge_r = pm_len_q4(320, size);
            let track_hw = pm_len_q4(42, size).max(10);
            // 240-degree recessed speedometer gauge arc track
            fb.draw_arc_aa(
                cx_q4,
                cy_q4,
                gauge_r,
                track_hw,
                (-222, 128),
                (222, 128),
                true,
                Color::rgb(15, 36, 58),
                215,
            );
            // Active luminous cyan-emerald sweep from 150 deg clockwise to 315 deg
            fb.draw_arc_aa(
                cx_q4,
                cy_q4,
                gauge_r,
                (track_hw * 78) / 100,
                (-222, 128),
                (181, -181),
                false,
                Color::rgb(56, 218, 248),
                245,
            );
            // Glowing SDF speedometer needle pointing into high-perf zone
            let tip_x = cx_q4 + pm_len_q4(215, size);
            let tip_y = cy_q4 - pm_len_q4(205, size);
            let needle_hw = pm_len_q4(24, size).max(8);
            fb.draw_capsule_seg_aa(
                cx_q4,
                cy_q4,
                tip_x,
                tip_y,
                needle_hw + 10,
                Color::rgb(52, 211, 153),
                96,
            );
            fb.draw_capsule_seg_aa(
                cx_q4,
                cy_q4,
                tip_x,
                tip_y,
                needle_hw,
                Color::rgb(209, 250, 229),
                255,
            );
            // Shaded metallic center hub & lower telemetry bar
            fb.draw_circle_shaded_aa(
                q4_to_half(cx_q4),
                q4_to_half(cy_q4),
                q4_to_half(pm_len_q4(72, size)).max(3),
                Color::rgb(255, 255, 255),
                Color::rgb(203, 213, 225),
                Color::rgb(100, 116, 139),
                255,
            );
            fb.draw_capsule_seg_aa(
                pm_q4(x, 280, size),
                pm_q4(y, 795, size),
                pm_q4(x, 720, size),
                pm_q4(y, 795, size),
                pm_len_q4(26, size).max(7),
                Color::rgb(56, 189, 248),
                235,
            );
        }
        "weather" => {
            draw_squircle_base(
                fb,
                x,
                y,
                size,
                Color::rgb(56, 189, 248),
                Color::rgb(24, 102, 224),
                true,
            );
            if size < 14 {
                return;
            }
            // Radial solar glow + 3D shaded sun orb
            let sx_q4 = pm_q4(x, 620, size);
            let sy_q4 = pm_q4(y, 355, size);
            let sx2 = q4_to_half(sx_q4);
            let sy2 = q4_to_half(sy_q4);
            fb.draw_circle_radial_aa(
                sx2,
                sy2,
                q4_to_half(pm_len_q4(275, size)).max(5),
                Color::rgb(255, 244, 168),
                Color::rgb(250, 204, 21),
                82,
            );
            fb.draw_circle_shaded_aa(
                sx2,
                sy2,
                q4_to_half(pm_len_q4(175, size)).max(4),
                Color::rgb(255, 251, 200),
                Color::rgb(253, 224, 71),
                Color::rgb(245, 158, 11),
                255,
            );
            // Soft cast shadow beneath cumulus cloud
            fb.fill_ellipse_aa(
                pm_q4(x, 475, size),
                pm_q4(y, 685, size),
                pm_len_q4(295, size),
                pm_len_q4(95, size),
                Color::rgb(14, 56, 138),
                64,
            );
            // Soft shaded multi-ellipse translucent Apple Weather cumulus cloud
            fb.draw_circle_shaded_aa(
                q4_to_half(pm_q4(x, 345, size)),
                q4_to_half(pm_q4(y, 585, size)),
                q4_to_half(pm_len_q4(142, size)).max(4),
                Color::rgb(255, 255, 255),
                Color::rgb(244, 248, 255),
                Color::rgb(212, 226, 246),
                244,
            );
            fb.draw_circle_shaded_aa(
                q4_to_half(pm_q4(x, 515, size)),
                q4_to_half(pm_q4(y, 515, size)),
                q4_to_half(pm_len_q4(175, size)).max(5),
                Color::rgb(255, 255, 255),
                Color::rgb(248, 251, 255),
                Color::rgb(218, 232, 248),
                248,
            );
            fb.draw_circle_shaded_aa(
                q4_to_half(pm_q4(x, 660, size)),
                q4_to_half(pm_q4(y, 600, size)),
                q4_to_half(pm_len_q4(130, size)).max(4),
                Color::rgb(252, 254, 255),
                Color::rgb(236, 244, 255),
                Color::rgb(202, 218, 242),
                242,
            );
            fb.draw_capsule_seg_grad_aa(
                pm_q4(x, 325, size),
                pm_q4(y, 625, size),
                pm_q4(x, 665, size),
                pm_q4(y, 625, size),
                pm_len_q4(108, size).max(16),
                Color::rgb(252, 254, 255),
                Color::rgb(216, 230, 248),
                244,
            );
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
        }
    }
}

/// Draws an authentic iOS 18 `Files` squircle icon: pearlescent cool-white squircle, sculpted
/// sky-blue Apple folder with smooth angled SDF tab shoulder, crisp white peeking paper sheet,
/// luminous top-lip specular edge, and soft downward cast shadow.
#[allow(dead_code)]
pub fn draw_ios_files_icon(fb: &mut Framebuffer, x: usize, y: usize, size: usize) {
    fb.fill_squircle_apple_base(
        x,
        y,
        size,
        Color::rgb(255, 255, 255),
        Color::rgb(230, 236, 245),
        48,
        28,
    );
    if size < 14 {
        return;
    }

    let fx = x + (size * 15) / 100;
    let fw = (size * 70) / 100;
    let back_y = y + (size * 22) / 100;
    let back_h = (size * 56) / 100;
    let front_y = y + (size * 37) / 100;
    let front_h = (back_y + back_h).saturating_sub(front_y);
    let fr = (size / 10).clamp(2, 6);
    if fw < 8 || back_h < 8 || front_h < 5 {
        return;
    }

    // Soft grounded downward cast shadow onto the pearlescent squircle
    fb.fill_rounded_rect_alpha(
        fx + 1,
        front_y + 2,
        fw.saturating_sub(2),
        front_h + 1,
        fr,
        Color::rgb(18, 54, 116),
        42,
    );
    fb.fill_rounded_rect_alpha(
        fx,
        front_y + 1,
        fw,
        front_h,
        fr,
        Color::rgb(14, 46, 102),
        48,
    );

    // Back folder body + raised left tab + smooth angled SDF tab shoulder (`fill_quad_aa`)
    let tab_drop = (size * 8 / 100).max(2);
    let tab_w = (fw * 38) / 100;
    let tab_r = (fr * 7 / 10).max(2);
    let back_top_col = Color::rgb(32, 144, 248);
    let back_bot_col = Color::rgb(14, 102, 214);
    fb.fill_rounded_gradient_v(
        fx,
        back_y,
        tab_w.max(tab_r * 2 + 1),
        tab_drop + fr + 2,
        tab_r,
        back_top_col,
        Color::rgb(24, 128, 236),
    );
    let shoulder_x0 = (fx + tab_w.saturating_sub(tab_r / 2)) as i64 * 16;
    let shoulder_x1 = (fx + tab_w + (fw * 14 / 100).max(2)) as i64 * 16;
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
        Color::rgb(22, 124, 232),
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
        Color::rgb(26, 132, 240),
        back_bot_col,
    );

    // Crisp white peeking paper sheet tucked cleanly inside the folder pocket
    let paper_inset = (fw * 8 / 100).max(2);
    let paper_x = fx + paper_inset;
    let paper_w = fw.saturating_sub(paper_inset * 2);
    let paper_y = front_y.saturating_sub((size * 5 / 100).max(2));
    let paper_h = (front_y.saturating_sub(paper_y)) + 4;
    if paper_w >= 4 && paper_h >= 2 {
        fb.fill_rounded_rect(paper_x, paper_y, paper_w, paper_h, 2, color::WHITE);
        fb.fill_rect_alpha(
            paper_x,
            front_y.saturating_sub(1),
            paper_w,
            1,
            Color::rgb(18, 72, 168),
            56,
        );
    }

    // Front sculpted Apple sky-blue flap (`#4EB8FF -> #1682F5`) with bright top-lip specular edge
    fb.fill_rounded_gradient_v(
        fx,
        front_y,
        fw,
        front_h,
        fr,
        Color::rgb(78, 184, 255),
        Color::rgb(22, 130, 245),
    );
    if fw > fr * 2 {
        fb.fill_rect_alpha(
            fx + fr,
            front_y,
            fw.saturating_sub(fr * 2),
            1,
            Color::rgb(224, 246, 255),
            185,
        );
        fb.fill_rect_alpha(
            fx + fr,
            front_y + 1,
            fw.saturating_sub(fr * 2),
            1,
            color::WHITE,
            78,
        );
        fb.fill_rect_alpha(
            fx + fr,
            front_y + front_h.saturating_sub(1),
            fw.saturating_sub(fr * 2),
            1,
            Color::rgb(8, 56, 136),
            76,
        );
    }
    fb.draw_rounded_rect_outline_alpha(fx, front_y, fw, front_h, fr, color::WHITE, 42);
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
                draw_icon_document(fb, x, y, size);
            }
        }
    }
}

/// Draws a miniature `28x24` icon for Finder Grid view.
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
    if is_disk && is_dir {
        draw_icon_disk(fb, x, y, 26);
    } else if is_app {
        draw_icon_appstore(fb, x + 1, y, 24);
    } else if is_img {
        draw_icon_pictures(fb, x + 1, y, 24);
    } else if is_dir {
        draw_icon_folder(fb, x, y, 26);
    } else if is_lnk {
        draw_icon_document(fb, x + 2, y, 24);
        draw_alias_arrow_aa(fb, x + 2, y + 12, 12);
    } else {
        draw_icon_document(fb, x + 2, y, 24);
    }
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
        Color::rgb(20, 36, 44),
        Color::rgb(11, 20, 26),
        76,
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
    draw_squircle_specular_overlay(fb, x, y, size, 76);
}

/// App 1: Terminal — authentic 3-4px brushed-aluminum outer bezel framing a recessed dark obsidian
/// glass screen with inner bezel shadow, razor-sharp Q4 SDF `>` chevron, and glowing mint `_`.
fn draw_icon_terminal(fb: &mut Framebuffer, x: usize, y: usize, size: usize) {
    // Outer brushed-aluminum silver squircle casing
    fb.fill_squircle_apple_base(
        x,
        y,
        size,
        Color::rgb(214, 220, 230),
        Color::rgb(142, 152, 168),
        68,
        38,
    );
    if size < 14 {
        return;
    }

    let r = squircle_radius(size);
    let bezel = ((size * 85) / 1000).clamp(1, 5);
    let in_x = x + bezel;
    let in_y = y + bezel;
    let in_sz = size.saturating_sub(bezel * 2);
    let in_r = r.saturating_sub(bezel).max(2);
    let inner_rim_r = in_r.saturating_sub(1);
    if in_sz < 8 {
        return;
    }

    // Recessed obsidian glass display (`#161920 -> #0A0C10`) with subtle diagonal glass sheen
    // and inner machined bezel shadow (dark recessed top/sides, soft silver bottom bounce lip)
    let top_scr = Color::rgb(22, 25, 32);
    let bot_scr = Color::rgb(10, 12, 16);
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
            // Subtle diagonal anti-reflective glass reflection across upper-left corner
            let diag_lim = (in_sz * 68) / 100;
            if rx + ry < diag_lim {
                let sheen = (((diag_lim - (rx + ry)) * 16) / in_sz.max(1)) as u8;
                col = Color::rgb(196, 222, 255).blend(col, sheen);
            }
            if groove > 0 {
                if ry < in_sz / 2 {
                    col = Color::rgb(0, 0, 0).blend(col, mul_alpha(158, groove));
                } else {
                    col = Color::rgb(184, 198, 218).blend(col, mul_alpha(64, groove));
                }
            }
            if cov == 255 {
                fb.put_pixel(px, py, col);
            } else {
                fb.blend_pixel(px, py, col, cov);
            }
        }
    }

    // Razor-sharp Q4 SDF `>` chevron + glowing mint-cyan rounded `_` cursor
    let hw = pm_len_q4(38, size).max(10);
    let chev: [(i64, i64); 3] = [
        (pt42_q4(x, 11, size), pt42_q4(y, 14, size)),
        (pt42_q4(x, 18, size), pt42_q4(y, 21, size)),
        (pt42_q4(x, 11, size), pt42_q4(y, 28, size)),
    ];
    draw_polyline_glow_sdf_aa(fb, &chev, hw + 9, Color::rgb(86, 194, 255), 48);
    fb.draw_capsule_seg_aa(chev[0].0, chev[0].1, chev[1].0, chev[1].1, hw, color::WHITE, 255);
    fb.draw_capsule_seg_aa(chev[1].0, chev[1].1, chev[2].0, chev[2].1, hw, color::WHITE, 255);

    let ux0 = pt42_q4(x, 21, size);
    let ux1 = pt42_q4(x, 31, size);
    let uy = pt42_q4(y, 28, size);
    fb.draw_capsule_seg_aa(ux0, uy, ux1, uy, hw + 14, Color::rgb(20, 192, 174), 96);
    fb.draw_capsule_seg_aa(ux0, uy, ux1, uy, hw, Color::rgb(112, 248, 226), 255);
}

/// App 2: Finder — sky-blue left face & pearlescent porcelain right face separated by a
/// subpixel-antialiased smooth Hermite S-bridge nose casting a soft 2px drop shadow onto the
/// porcelain side, proportional rounded pill eyes, and graceful thin curved SDF Bezier smile.
fn draw_icon_finder(fb: &mut Framebuffer, x: usize, y: usize, size: usize) {
    fb.fill_squircle_apple_base(
        x,
        y,
        size,
        Color::rgb(69, 174, 255),
        Color::rgb(18, 116, 238),
        52,
        34,
    );
    if size < 14 {
        return;
    }

    let r = squircle_radius(size);
    let s_q4 = (size as i64) * 16;
    let den = size.saturating_sub(1).max(1);
    let left_top = Color::rgb(69, 174, 255);
    let left_bot = Color::rgb(18, 116, 238);
    let right_top = Color::rgb(250, 252, 255);
    let right_bot = Color::rgb(220, 230, 244);
    let nose_y_norm = 572i64;
    let shelf_end_norm = 602i64;
    let sh_w_q4 = pm_len_q4(56, size).max(24); // ~2-2.5px cast shadow onto porcelain side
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

        // Smooth Hermite S-bridge curve: sweeps gracefully left to the nose tip, steps smoothly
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

            // Soft 2px drop shadow cast by the curved nose ridge onto the porcelain right half
            if diff > 0 && diff < sh_w_q4 {
                let sh_a = (((sh_w_q4 - diff) * 66) / sh_w_q4) as u8;
                col = Color::rgb(26, 74, 146).blend(col, sh_a);
            }
            // Subtle nose underside shelf shadow
            if yn > shelf_end_norm
                && yn < shelf_end_norm + 52
                && px_q4 >= (s_q4 * 428) / 1000
                && px_q4 <= split_q4 + sh_w_q4 / 2
            {
                let d_sh = yn - shelf_end_norm;
                let sh_a = (((52 - d_sh) * 48) / 52) as u8;
                col = Color::rgb(14, 52, 114).blend(col, sh_a);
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

    // Delicate nose bridge contour & underside shelf accent
    let nose_r = pm_len_q4(15, size).max(5);
    fb.draw_quad_bezier_aa(
        (pm_q4(x, 535, size), pm_q4(y, 235, size)),
        (pm_q4(x, 466, size), pm_q4(y, 435, size)),
        (pm_q4(x, 428, size), pm_q4(y, 574, size)),
        nose_r,
        Color::rgb(18, 72, 152),
        135,
    );
    fb.draw_capsule_seg_aa(
        pm_q4(x, 428, size),
        pm_q4(y, 576, size),
        pm_q4(x, 540, size),
        pm_q4(y, 582, size),
        nose_r,
        Color::rgb(18, 72, 152),
        148,
    );

    // Proportional vertical rounded pill eyes (`#182438`)
    let navy = Color::rgb(24, 36, 56);
    let eye_r = pm_len_q4(33, size).max(9);
    let ey0 = pm_q4(y, 300, size);
    let ey1 = pm_q4(y, 412, size);
    let elx = pm_q4(x, 290, size);
    let erx = pm_q4(x, 710, size);
    fb.draw_capsule_seg_aa(elx, ey0, elx, ey1, eye_r, navy, 250);
    fb.draw_capsule_seg_aa(erx, ey0, erx, ey1, eye_r, navy, 250);
    if size >= 28 {
        let cr = pm_len_q4(11, size).max(4);
        fb.fill_ellipse_aa(elx - 4, ey0 + 4, cr, cr, color::WHITE, 125);
        fb.fill_ellipse_aa(erx - 4, ey0 + 4, cr, cr, color::WHITE, 125);
    }

    // Graceful thin curved SDF quadratic Bezier smile
    let smile_r = pm_len_q4(25, size).max(8);
    fb.draw_quad_bezier_aa(
        (pm_q4(x, 235, size), pm_q4(y, 678, size)),
        (pm_q4(x, 500, size), pm_q4(y, 868, size)),
        (pm_q4(x, 765, size), pm_q4(y, 678, size)),
        smile_r,
        navy,
        245,
    );

    draw_squircle_specular_overlay(fb, x, y, size, 52);
}

/// App 3: TextEdit / Notes — pearl-white ruled paper squircle, warm golden-amber header with
/// 1px drop-shadow lip + clean seam, 4 crisp translucent gray ruled lines, and a sculpted
/// multi-part SDF diagonal pencil casting a soft downward shadow onto the paper.
fn draw_icon_notes(fb: &mut Framebuffer, x: usize, y: usize, size: usize) {
    fb.fill_squircle_apple_base(
        x,
        y,
        size,
        Color::rgb(255, 255, 255),
        Color::rgb(234, 239, 246),
        48,
        28,
    );
    if size < 14 {
        return;
    }

    let r = squircle_radius(size);
    let hdr_h = ((size * 27) / 100).max(5);
    fb.fill_top_squircle_gradient_v(
        x,
        y,
        size,
        hdr_h,
        r,
        Color::rgb(255, 212, 59),
        Color::rgb(245, 166, 0),
    );

    // 1px dark-amber seam + soft drop-shadow lip + delicate dashed perforation onto white paper
    if hdr_h + 1 < size {
        fb.fill_rect_alpha(
            x + 1,
            y + hdr_h,
            size.saturating_sub(2),
            1,
            Color::rgb(204, 134, 6),
            155,
        );
    }
    if hdr_h + 2 < size {
        fb.fill_rect_alpha(
            x + 1,
            y + hdr_h + 1,
            size.saturating_sub(2),
            1,
            Color::rgb(126, 86, 20),
            44,
        );
        let mut dx = 3usize;
        while dx + 2 < size.saturating_sub(3) {
            fb.blend_pixel(x + dx, y + hdr_h + 1, Color::rgb(176, 136, 56), 92);
            dx += 3;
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
            fb.fill_rect_alpha(x + lx_pad, ly, line_w, 1, Color::rgb(154, 164, 180), 112);
        }
    }

    // Sculpted multi-part SDF diagonal pencil casting a soft downward shadow onto the paper
    let hw = pm_len_q4(48, size).max(11);
    let perp = (hw * 707) / 1000;
    let tip = (pm_q4(x, 385, size), pm_q4(y, 820, size));
    let cone = (pm_q4(x, 478, size), pm_q4(y, 727, size));
    let bar_end = (pm_q4(x, 700, size), pm_q4(y, 505, size));
    let fer_end = (pm_q4(x, 752, size), pm_q4(y, 453, size));
    let era_end = (pm_q4(x, 804, size), pm_q4(y, 401, size));

    // Soft downward paper shadow beneath pencil body & cone
    let sh_dx = pm_len_q4(20, size).max(6);
    let sh_dy = pm_len_q4(42, size).max(12);
    fb.draw_capsule_seg_aa(
        cone.0 + sh_dx,
        cone.1 + sh_dy,
        era_end.0 + sh_dx,
        era_end.1 + sh_dy,
        hw,
        Color::rgb(28, 38, 54),
        62,
    );
    fb.fill_triangle_aa(
        (tip.0 + sh_dx, tip.1 + sh_dy),
        (cone.0 - perp + sh_dx, cone.1 - perp + sh_dy),
        (cone.0 + perp + sh_dx, cone.1 + perp + sh_dy),
        Color::rgb(28, 38, 54),
        52,
    );

    // 1. Coral eraser cap (`#FF7A85`)
    fb.draw_capsule_seg_grad_aa(
        fer_end.0,
        fer_end.1,
        era_end.0,
        era_end.1,
        hw,
        Color::rgb(255, 148, 158),
        Color::rgb(245, 96, 112),
        255,
    );
    // 2. Metallic silver ferrule (`#D0D8E4`)
    fb.draw_capsule_seg_grad_aa(
        bar_end.0,
        bar_end.1,
        fer_end.0,
        fer_end.1,
        hw,
        Color::rgb(236, 242, 250),
        Color::rgb(154, 166, 184),
        255,
    );
    // 3. Shaded amber-gold barrel (`draw_capsule_seg_grad_aa` + upper sunlit facet highlight)
    fb.draw_capsule_seg_grad_aa(
        cone.0,
        cone.1,
        bar_end.0,
        bar_end.1,
        hw,
        Color::rgb(255, 206, 56),
        Color::rgb(226, 138, 8),
        255,
    );
    fb.draw_capsule_seg_aa(
        cone.0 - perp / 3,
        cone.1 - perp / 3,
        bar_end.0 - perp / 3,
        bar_end.1 - perp / 3,
        (hw * 42) / 100,
        Color::rgb(255, 236, 146),
        175,
    );
    // 4. Warm tan wood cone (`fill_triangle_aa` with subtle shaded underside facet)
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
        Color::rgb(212, 162, 108),
        190,
    );
    // 5. Sharp dark graphite tip (`fill_triangle_aa`)
    let nib_base = (
        tip.0 + ((cone.0 - tip.0) * 42) / 100,
        tip.1 + ((cone.1 - tip.1) * 42) / 100,
    );
    let nib_p = (perp * 42) / 100;
    fb.fill_triangle_aa(
        tip,
        (nib_base.0 - nib_p, nib_base.1 - nib_p),
        (nib_base.0 + nib_p, nib_base.1 + nib_p),
        Color::rgb(30, 36, 48),
        255,
    );

    draw_squircle_specular_overlay(fb, x, y, size, 48);
}

/// App 4: Calculator — sleek charcoal rim-lit squircle, dark recessed glass top readout bar with
/// crisp right-aligned `0`, and authentic Apple 4x4 tactile keycap grid including wide pill `0`.
fn draw_icon_calculator(fb: &mut Framebuffer, x: usize, y: usize, size: usize) {
    fb.fill_squircle_apple_base(
        x,
        y,
        size,
        Color::rgb(42, 46, 55),
        Color::rgb(20, 23, 29),
        74,
        34,
    );
    if size < 14 {
        return;
    }

    // Dark recessed glass top readout bar
    let disp_x = x + (size * 12) / 100;
    let disp_y = y + (size * 11) / 100;
    let disp_w = size.saturating_sub((size * 24) / 100);
    let disp_h = ((size * 18) / 100).max(4);
    let disp_r = (disp_h / 3).max(2);
    fb.fill_rounded_gradient_v(
        disp_x,
        disp_y,
        disp_w,
        disp_h,
        disp_r,
        Color::rgb(10, 12, 16),
        Color::rgb(22, 26, 34),
    );
    fb.draw_rounded_rect_outline_alpha(
        disp_x,
        disp_y,
        disp_w,
        disp_h,
        disp_r,
        color::WHITE,
        28,
    );

    // Crisp subtle right-aligned `0` numeral inside readout bar
    let has_ttf = crate::gfx::ttf::info().is_some() || crate::gfx::ttf::has_cjk_ttf();
    if size >= 40 && has_ttf && disp_h >= 7 {
        let px_s = ((disp_h * 90) / 100).clamp(7, 13) as u16;
        let tw = crate::gfx::ttf::text_width_px("0", px_s);
        let tx = disp_x + disp_w.saturating_sub(tw + 3);
        let ty = disp_y + disp_h.saturating_sub(px_s as usize) / 2;
        crate::gfx::ttf::draw_str(fb, tx, ty, "0", px_s, Color::rgb(236, 242, 250), disp_w);
    } else {
        // Subpixel analytical SDF oval `0` right-aligned inside readout bar
        let z_cx = ((disp_x + disp_w) as i64) * 16 - pm_len_q4(85, size).max(28);
        let z_cy = (disp_y as i64) * 16 + ((disp_h as i64) * 8);
        let z_ry = ((disp_h as i64) * 5).max(16);
        let z_rx = ((z_ry * 68) / 100).max(12);
        fb.fill_ellipse_aa(z_cx, z_cy, z_rx, z_ry, Color::rgb(236, 242, 250), 235);
        fb.fill_ellipse_aa(
            z_cx,
            z_cy,
            (z_rx * 46) / 100,
            (z_ry * 52) / 100,
            Color::rgb(16, 19, 25),
            255,
        );
    }

    // Authentic Apple 4x4 tactile keycap grid with generous bottom margin inside the squircle
    let col_pm: [i64; 4] = [215, 405, 595, 785];
    let row_pm: [i64; 4] = [398, 542, 686, 830];
    let key_r_q4 = pm_len_q4(62, size).max(12);
    let key_r2 = q4_to_half(key_r_q4).max(2);
    let sh_off_q4 = pm_len_q4(14, size).max(6);

    for (r_i, &ry_pm) in row_pm.iter().enumerate() {
        let cy_q4 = pm_q4(y, ry_pm, size);
        let cy2 = q4_to_half(cy_q4);

        if r_i == 3 {
            // Row 4: wide horizontal pill `0` key spanning columns 0..=1
            let x0_q4 = pm_q4(x, col_pm[0], size);
            let x1_q4 = pm_q4(x, col_pm[1], size);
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
                Color::rgb(102, 108, 120),
                Color::rgb(52, 56, 66),
                255,
            );
            fb.draw_capsule_seg_aa(
                x0_q4 + key_r_q4 / 4,
                cy_q4 - (key_r_q4 * 45) / 100,
                x1_q4 - key_r_q4 / 4,
                cy_q4 - (key_r_q4 * 45) / 100,
                (key_r_q4 / 4).max(4),
                color::WHITE,
                34,
            );
            // Col 2: charcoal `.` key; Col 3: vivid Apple orange `=` key
            for c_i in 2..4usize {
                let cx_q4 = pm_q4(x, col_pm[c_i], size);
                let cx2 = q4_to_half(cx_q4);
                let (l_col, m_col, r_col) = if c_i == 3 {
                    (
                        Color::rgb(255, 196, 94),
                        Color::rgb(255, 149, 0),
                        Color::rgb(202, 104, 0),
                    )
                } else {
                    (
                        Color::rgb(112, 118, 130),
                        Color::rgb(74, 79, 90),
                        Color::rgb(46, 50, 58),
                    )
                };
                fb.draw_circle_aa_alpha(cx2, cy2 + 1, key_r2, Color::rgb(0, 0, 0), 62);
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
                    Color::rgb(255, 196, 94),
                    Color::rgb(255, 149, 0),
                    Color::rgb(202, 104, 0),
                )
            } else if r_i == 0 {
                // Row 1: brushed silver-gray function keys (`AC`, `±`, `%`)
                (
                    Color::rgb(212, 218, 228),
                    Color::rgb(160, 166, 178),
                    Color::rgb(110, 116, 128),
                )
            } else {
                // Rows 2-3: dark charcoal digit keys
                (
                    Color::rgb(112, 118, 130),
                    Color::rgb(74, 79, 90),
                    Color::rgb(46, 50, 58),
                )
            };
            fb.draw_circle_aa_alpha(cx2, cy2 + 1, key_r2, Color::rgb(0, 0, 0), 62);
            fb.draw_circle_shaded_aa(cx2, cy2, key_r2, l_col, m_col, r_col, 255);
        }
    }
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
    let prx = pm_len_q4(356, size).max(32);
    let pry = pm_len_q4(298, size).max(28);
    let bite_x = pm_q4(x, 765, size);
    let bite_y = pm_q4(y, 690, size);
    let bite_r = pm_len_q4(148, size);
    let hole_x = pm_q4(x, 612, size);
    let hole_y = pm_q4(y, 636, size);
    let hole_rx = pm_len_q4(70, size).max(12);
    let hole_ry = pm_len_q4(56, size).max(10);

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
            // Crisp warm inner edge shading along top highlight & thumb-hole bevel
            if sd > -16 && dy < 0 {
                col = color::WHITE.blend(col, 92);
            } else if d_hole < 22 && d_hole > -6 {
                col = Color::rgb(138, 118, 104).blend(col, 68);
            }
            fb.blend_pixel(px, py, col, cov);
        }
    }

    // 5 glossy 3D shaded paint domes (`draw_circle_shaded_aa`): crimson, marigold, emerald, azure, violet
    let dot_r2 = q4_to_half(pm_len_q4(64, size)).max(2);
    let domes: [(i64, i64, Color, Color, Color); 5] = [
        (
            278,
            515,
            Color::rgb(255, 146, 152),
            Color::rgb(238, 42, 58),
            Color::rgb(154, 18, 34),
        ),
        (
            352,
            365,
            Color::rgb(255, 238, 128),
            Color::rgb(255, 174, 0),
            Color::rgb(186, 108, 0),
        ),
        (
            518,
            325,
            Color::rgb(134, 245, 176),
            Color::rgb(34, 197, 94),
            Color::rgb(16, 120, 56),
        ),
        (
            672,
            408,
            Color::rgb(132, 218, 255),
            Color::rgb(14, 165, 233),
            Color::rgb(8, 92, 154),
        ),
        (
            365,
            665,
            Color::rgb(220, 182, 255),
            Color::rgb(139, 92, 246),
            Color::rgb(82, 40, 176),
        ),
    ];
    for &(dx_pm, dy_pm, l_c, m_c, r_c) in &domes {
        let cx2 = q4_to_half(pm_q4(x, dx_pm, size));
        let cy2 = q4_to_half(pm_q4(y, dy_pm, size));
        fb.draw_circle_aa_alpha(cx2, cy2 + 1, dot_r2, Color::rgb(68, 52, 42), 54);
        fb.draw_circle_shaded_aa(cx2, cy2, dot_r2, l_c, m_c, r_c, 255);
    }

    // Sculpted diagonal studio paintbrush casting soft shadow onto palette
    let br_tip = (pm_q4(x, 472, size), pm_q4(y, 738, size));
    let br_fer0 = (pm_q4(x, 548, size), pm_q4(y, 636, size));
    let br_fer1 = (pm_q4(x, 602, size), pm_q4(y, 562, size));
    let br_end = (pm_q4(x, 848, size), pm_q4(y, 224, size));
    let br_r = pm_len_q4(36, size).max(9);
    let br_shx = pm_len_q4(20, size).max(6);
    let br_shy = pm_len_q4(36, size).max(10);

    // 1. Soft brush shadow on palette
    fb.draw_capsule_seg_aa(
        br_fer0.0 + br_shx,
        br_fer0.1 + br_shy,
        br_end.0 + br_shx,
        br_end.1 + br_shy,
        br_r,
        Color::rgb(34, 18, 56),
        58,
    );
    // 2. Polished walnut wood handle
    fb.draw_capsule_seg_grad_aa(
        br_fer1.0,
        br_fer1.1,
        br_end.0,
        br_end.1,
        br_r,
        Color::rgb(172, 108, 62),
        Color::rgb(92, 50, 24),
        255,
    );
    // 3. Brushed-silver metallic ferrule
    fb.draw_capsule_seg_grad_aa(
        br_fer0.0,
        br_fer0.1,
        br_fer1.0,
        br_fer1.1,
        (br_r * 108) / 100,
        Color::rgb(240, 245, 252),
        Color::rgb(138, 150, 168),
        255,
    );
    // 4. Tapered cyan-dipped bristle tip (`fill_triangle_aa` + rounded belly)
    let p_dx = (br_r * 82) / 100;
    let p_dy = (br_r * 58) / 100;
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
        pm_q4(x, 355, size),
        pm_q4(y, 565, size),
        pm_q4(x, 290, size),
        pm_q4(y, 685, size),
        (hw * 132) / 100,
        Color::rgb(6, 56, 168),
        96,
    );
    fb.draw_capsule_seg_grad_aa(l_top.0, l_top.1, l_bot.0, l_bot.1, hw, top_white, bot_white, 255);

    // 3. Right leg `\` crossing OVER left leg at apex with soft cross-over shadow seam
    fb.draw_capsule_seg_aa(
        pm_q4(x, 472, size),
        pm_q4(y, 242, size),
        pm_q4(x, 548, size),
        pm_q4(y, 384, size),
        (hw * 130) / 100,
        Color::rgb(6, 56, 168),
        104,
    );
    fb.draw_capsule_seg_grad_aa(r_top.0, r_top.1, r_bot.0, r_bot.1, hw, top_white, bot_white, 255);

    // Subtle crisp blue separator break at lower-left stick foot for iconic Apple weave
    fb.draw_capsule_seg_aa(
        pm_q4(x, 355, size),
        pm_q4(y, 636, size),
        pm_q4(x, 392, size),
        pm_q4(y, 636, size),
        (hw * 32) / 100,
        Color::rgb(255, 255, 255),
        48,
    );
}

/// App 7: Settings — brushed-aluminum silver metallic squircle, dark recessed circular well,
/// and single-pass machined 12-tooth SDF trapezoidal metallic gear with brushed radial sheen,
/// 3-spoke inner cutouts, and concentric machined center ring & hub (zero stair-stepping).
fn draw_icon_settings(fb: &mut Framebuffer, x: usize, y: usize, size: usize) {
    fb.fill_squircle_apple_base(
        x,
        y,
        size,
        Color::rgb(220, 226, 236),
        Color::rgb(142, 152, 168),
        64,
        36,
    );
    if size < 14 {
        return;
    }

    let s_q4 = (size as i64) * 16;
    let cx_q4 = (x as i64) * 16 + s_q4 / 2;
    let cy_q4 = (y as i64) * 16 + s_q4 / 2;
    let well_r = (s_q4 * 396) / 1000;

    // Dark recessed circular well (`#262B34`) with subtle lower specular chamfer
    let cx2 = q4_to_half(cx_q4);
    let cy2 = q4_to_half(cy_q4);
    let well_r2 = q4_to_half(well_r).max(4);
    fb.draw_circle_aa_alpha(cx2, cy2 + 1, well_r2 + 1, color::WHITE, 74);
    fb.draw_circle_shaded_aa(
        cx2,
        cy2,
        well_r2,
        Color::rgb(22, 26, 34),
        Color::rgb(38, 43, 52),
        Color::rgb(58, 66, 78),
        250,
    );

    // Single-pass machined 12-tooth SDF trapezoidal gear + 3 Y-spoke cutouts + center hub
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

    // Quadrant-I folded axes (0, 30, 60, 90 deg) span all 12 teeth symmetrically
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
            Color::rgb(248, 250, 253).lerp(Color::rgb(204, 214, 226), grad_t.saturating_mul(2))
        } else {
            Color::rgb(204, 214, 226)
                .lerp(Color::rgb(130, 144, 164), (grad_t - 128).saturating_mul(2))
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

            // Anisotropic brushed radial metallic sheen + concentric machined hub rings
            let mut col = metal_base;
            if rp > 8 {
                let diag = ((dx + dy).abs() * 255) / ((rp * 142) / 100).max(1);
                let brushed = (255 - diag.clamp(0, 255)) as u8;
                col = color::WHITE.blend(col, brushed / 7);
            }
            if rp > r_bore + 8 && rp < r_hub_out - 6 {
                col = color::WHITE.blend(col, 44);
            } else if (rp - r_rim_in).abs() < 12 || (rp - r_hub_out).abs() < 10 {
                col = Color::rgb(70, 82, 100).blend(col, 48);
            }
            if sd > -16 && dy < 0 {
                col = color::WHITE.blend(col, 72);
            }
            fb.blend_pixel(px, py, col, cov);
        }
    }

    draw_squircle_specular_overlay(fb, x, y, size, 64);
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

/// App 8: Home / IoT — Authentic Apple HomeKit: warm pearl-ivory squircle, soft warm golden
/// ground glow, and 3 nested translucent layered rounded SDF house silhouettes with gables & chimney.
fn draw_icon_iot(fb: &mut Framebuffer, x: usize, y: usize, size: usize) {
    fb.fill_squircle_apple_base(
        x,
        y,
        size,
        Color::rgb(255, 253, 248),
        Color::rgb(244, 236, 224),
        46,
        26,
    );
    if size < 14 {
        return;
    }

    let cx_q4 = pm_q4(x, 500, size);
    let base_y = pm_q4(y, 804, size);

    // Soft warm sunlit golden ambient glow behind the nested houses
    fb.draw_circle_radial_aa(
        q4_to_half(cx_q4),
        q4_to_half(pm_q4(y, 600, size)),
        q4_to_half(pm_len_q4(375, size)).max(6),
        Color::rgb(255, 224, 118),
        Color::rgb(255, 196, 78),
        52,
    );

    // Soft warm amber-brown drop shadow beneath outer HomeKit house
    draw_homekit_house_sdf(
        fb,
        cx_q4,
        base_y + pm_len_q4(28, size),
        pm_len_q4(318, size),
        pm_len_q4(328, size),
        pm_len_q4(258, size),
        pm_len_q4(48, size),
        true,
        Color::rgb(168, 92, 0),
        Color::rgb(142, 74, 0),
        46,
    );

    // Layer 1 (Outer House): Warm amber with iconic HomeKit chimney
    draw_homekit_house_sdf(
        fb,
        cx_q4,
        base_y,
        pm_len_q4(318, size),
        pm_len_q4(328, size),
        pm_len_q4(258, size),
        pm_len_q4(48, size),
        true,
        Color::rgb(255, 196, 36),
        Color::rgb(255, 148, 0),
        226,
    );

    // Layer 2 (Middle Nested House): Translucent rich golden orange creating layered depth
    draw_homekit_house_sdf(
        fb,
        cx_q4,
        base_y,
        pm_len_q4(222, size),
        pm_len_q4(236, size),
        pm_len_q4(186, size),
        pm_len_q4(38, size),
        false,
        Color::rgb(255, 162, 0),
        Color::rgb(245, 114, 0),
        192,
    );

    // Layer 3 (Inner Sunlit Core House): Luminous sunlit gold hearth glow
    draw_homekit_house_sdf(
        fb,
        cx_q4,
        base_y,
        pm_len_q4(132, size),
        pm_len_q4(146, size),
        pm_len_q4(114, size),
        pm_len_q4(26, size),
        false,
        Color::rgb(255, 228, 108),
        Color::rgb(255, 182, 16),
        228,
    );

    draw_squircle_specular_overlay(fb, x, y, size, 46);
}

/// App 9: Browser / Chrome — pearlescent cool-white squircle, grounded wheel shadow,
/// refined 4x4 SSAA 3-wedge tangent aperture with subtle tangent-edge shadow seams,
/// crisp white ring, and 3D off-center shaded blue center sphere.
pub fn draw_icon_chrome(fb: &mut Framebuffer, x: usize, y: usize, size: usize) {
    fb.fill_squircle_apple_base(
        x,
        y,
        size,
        Color::rgb(255, 255, 255),
        Color::rgb(230, 236, 246),
        48,
        28,
    );
    if size < 10 {
        return;
    }

    let cx8 = ((x * 2 + size) as i64) * 4;
    let cy8 = ((y * 2 + size) as i64) * 4;
    let r_out8 = (((size as i64) * 385 * 8) / 1000).max(24);
    let r_white8 = (r_out8 * 48) / 100;
    let r_blue8 = (r_out8 * 38) / 100;

    // Subtle grounded soft shadow under the Chrome wheel
    let cx2 = (x * 2 + size) as isize;
    let cy2 = (y * 2 + size) as isize;
    let r_out2 = ((size as isize) * 77 + 50) / 100;
    fb.draw_circle_aa_alpha(cx2, cy2 + 2, r_out2, Color::rgb(28, 42, 68), 46);

    let r_out_sq = r_out8 * r_out8;
    let r_white_sq = r_white8 * r_white8;
    let r_w_1000 = 1000 * r_white8;
    let seam_w = (r_out8 * 95).max(8000); // ~1.5-2px subtle tangent fold shadow

    let red_top = Color::rgb(244, 78, 64);
    let red_bot = Color::rgb(218, 48, 36);
    let yel_top = Color::rgb(255, 204, 34);
    let yel_bot = Color::rgb(242, 166, 0);
    let grn_top = Color::rgb(62, 186, 94);
    let grn_bot = Color::rgb(40, 148, 70);
    let col_white = Color::rgb(255, 255, 255);

    let fb_w = fb.width();
    let fb_h = fb.height();
    let pad = (size / 12).max(1);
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
                                let sh = (((seam_w + s1) * 44) / seam_w) as u8;
                                Color::rgb(138, 86, 0).blend(col_yel, sh)
                            } else {
                                col_yel
                            }
                        } else if c2 >= 0 && c3 < 0 {
                            let s2 = 866 * dx + 500 * dy - r_w_1000;
                            if s2 > 0 {
                                col_yel
                            } else if -s2 < seam_w {
                                let sh = (((seam_w + s2) * 44) / seam_w) as u8;
                                Color::rgb(16, 86, 36).blend(col_grn, sh)
                            } else {
                                col_grn
                            }
                        } else {
                            let s3 = -866 * dx + 500 * dy - r_w_1000;
                            if s3 > 0 {
                                col_grn
                            } else if -s3 < seam_w {
                                let sh = (((seam_w + s3) * 44) / seam_w) as u8;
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

    // 3D off-center shaded blue center sphere (`draw_circle_shaded_aa`)
    let r_blue2 = ((r_blue8 + 2) / 4).max(3) as isize;
    fb.draw_circle_shaded_aa(
        cx2,
        cy2,
        r_blue2,
        Color::rgb(122, 188, 255),
        Color::rgb(46, 130, 246),
        Color::rgb(20, 88, 208),
        255,
    );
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
                fb.blend_pixel(px, py, row_col, cov);
            }
        }
    }

    // Subtle pearlescent upper dome highlight inside the white bubble
    fb.fill_ellipse_aa(
        cx_q4,
        cy_q4 - (ry_q4 * 34) / 100,
        (rx_q4 * 62) / 100,
        (ry_q4 * 30) / 100,
        color::WHITE,
        84,
    );
}

/// App 11: Media / Music — Authentic Apple Music: vivid coral-red to rose-magenta gradient
/// squircle (`#FF4E6B -> #FA233B -> #D81B60`), soft downward cast shadow, and sculpted white
/// SDF tilted beamed eighth-note (`♫`).
pub fn draw_icon_media(fb: &mut Framebuffer, x: usize, y: usize, size: usize) {
    fb.fill_squircle_apple_base(
        x,
        y,
        size,
        Color::rgb(255, 78, 107),
        Color::rgb(216, 27, 96),
        58,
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

    // Notehead, stem & top beam geometry in Q4 subpixel units
    let ln_cx = pm_q4(x, 314, size);
    let ln_cy = pm_q4(y, 718, size);
    let rn_cx = pm_q4(x, 636, size);
    let rn_cy = pm_q4(y, 650, size);
    let head_rx = pm_len_q4(108, size).max(16);
    let head_ry = pm_len_q4(80, size).max(12);

    let stem_r = pm_len_q4(30, size).max(8);
    let ls_x = pm_q4(x, 392, size);
    let ls_bot = pm_q4(y, 704, size);
    let ls_top = pm_q4(y, 300, size);
    let rs_x = pm_q4(x, 714, size);
    let rs_bot = pm_q4(y, 636, size);
    let rs_top = pm_q4(y, 232, size);

    // Angled thick top beam corners flush with outer stem edges
    let beam_tl = (ls_x - stem_r, pm_q4(y, 268, size));
    let beam_tr = (rs_x + stem_r, pm_q4(y, 198, size));
    let beam_br = (rs_x + stem_r, pm_q4(y, 310, size));
    let beam_bl = (ls_x - stem_r, pm_q4(y, 380, size));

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

    // Angled thick rounded top beam (`fill_quad_aa` + rounded top edge capsule for sleek Apple corners)
    fb.fill_quad_aa([beam_tl, beam_tr, beam_br, beam_bl], note_top, note_bot, 255);
    let cap_r = pm_len_q4(22, size).max(6);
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

    draw_squircle_specular_overlay(fb, x, y, size, 58);
}

/// App 12: Calendar — pearl-white paper squircle, vibrant Apple crimson gradient top header
/// with 1px subtle shadow lip, live CMOS RTC month (`DEC`), and large bold day numeral (`24`)
/// rendered via bold TTF at `size >= 30` and analytical SDF vector digits at compact sizes
/// (never falling back to raw 8x8 bitmap text).
pub fn draw_icon_calendar(fb: &mut Framebuffer, x: usize, y: usize, size: usize) {
    fb.fill_squircle_apple_base(
        x,
        y,
        size,
        Color::rgb(255, 255, 255),
        Color::rgb(233, 238, 245),
        48,
        28,
    );
    if size < 14 {
        return;
    }

    let r = squircle_radius(size);
    let hdr_h = ((size * 30) / 100).max(5);
    fb.fill_top_squircle_gradient_v(
        x,
        y,
        size,
        hdr_h,
        r,
        Color::rgb(255, 75, 66),
        Color::rgb(217, 35, 35),
    );
    // 1px crisp crimson edge + subtle soft shadow lip onto white paper
    if hdr_h < size {
        fb.fill_rect_alpha(
            x + 1,
            y + hdr_h,
            size.saturating_sub(2),
            1,
            Color::rgb(178, 30, 28),
            116,
        );
    }
    if hdr_h + 1 < size {
        fb.fill_rect_alpha(
            x + 1,
            y + hdr_h + 1,
            size.saturating_sub(2),
            1,
            Color::rgb(0, 0, 0),
            28,
        );
    }

    // Live CMOS RTC month & day
    let dt = crate::arch::rtc::read();
    let d = dt.day.clamp(1, 31);
    let mut buf = [0u8; 2];
    let day_str = if d >= 10 {
        buf[0] = b'0' + (d / 10);
        buf[1] = b'0' + (d % 10);
        core::str::from_utf8(&buf).unwrap_or("24")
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
        let mon_px = ((hdr_h * 66) / 100).clamp(8, 12) as u16;
        let mw = crate::gfx::ttf::text_width_px(mon, mon_px);
        if mw + 4 < size {
            let mx = x + size.saturating_sub(mw) / 2;
            let my = y + hdr_h.saturating_sub(mon_px as usize) / 2;
            crate::gfx::ttf::draw_str(fb, mx, my, mon, mon_px, color::WHITE, size);
        }
    }

    let body_y = y + hdr_h + 1;
    let body_h = size.saturating_sub(hdr_h + 2);
    let fg = Color::rgb(24, 28, 36);

    if size >= 30 && has_ttf {
        // Large & bold Apple Calendar day numeral (~52% of icon size, bold-doubled at 1px offset)
        let max_fit_h = ((body_h * 92) / 100).max(14);
        let px_s = ((size * 52) / 100).clamp(16, 36).min(max_fit_h) as u16;
        let tw = crate::gfx::ttf::text_width_px(day_str, px_s);
        let tx = x + size.saturating_sub(tw + 1) / 2;
        let ty = body_y + body_h.saturating_sub(px_s as usize) / 2;
        crate::gfx::ttf::draw_str(fb, tx, ty, day_str, px_s, fg, size);
        crate::gfx::ttf::draw_str(fb, tx.saturating_add(1), ty, day_str, px_s, fg, size);
    } else {
        // Crisp analytical SDF vector digits at compact sizes (< 30px) or when TTF is absent
        let dh = ((body_h * 76) / 100).clamp(7, 26);
        let tw = vector_digits_width(day_str, dh);
        let tx = x + size.saturating_sub(tw) / 2;
        let ty = body_y + body_h.saturating_sub(dh) / 2;
        draw_vector_digits_aa(fb, tx, ty, day_str, dh, fg);
    }

    draw_squircle_specular_overlay(fb, x, y, size, 48);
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

    // 3D perspective angled silver aluminum top casing (`fill_quad_aa`: `#EEF2F8 -> #C6D0DC`)
    let tl = (pm_q4(x, 152, size), pm_q4(y, 198, size));
    let tr = (pm_q4(x, 848, size), pm_q4(y, 198, size));
    let br = (pm_q4(x, 945, size), pm_q4(y, 628, size));
    let bl = (pm_q4(x, 55, size), pm_q4(y, 628, size));
    fb.fill_quad_aa(
        [tl, tr, br, bl],
        Color::rgb(238, 242, 248),
        Color::rgb(198, 208, 220),
        255,
    );

    // Subtle brushed diagonal aluminum specular sheen across top deck
    fb.fill_quad_aa(
        [
            (pm_q4(x, 220, size), pm_q4(y, 212, size)),
            (pm_q4(x, 510, size), pm_q4(y, 212, size)),
            (pm_q4(x, 360, size), pm_q4(y, 616, size)),
            (pm_q4(x, 120, size), pm_q4(y, 616, size)),
        ],
        color::WHITE,
        Color::rgb(240, 245, 252),
        46,
    );

    // Dark brushed anodized aluminum front face (`#8F99A8 -> #687282`)
    let fx = x + (size * 5) / 100;
    let fw = size.saturating_sub((size * 10) / 100).max(8);
    let fy = y + (size * 62) / 100;
    let fh = ((size * 24) / 100).max(6);
    let fr = (fh / 3).clamp(2, 5);
    fb.fill_rounded_gradient_v(
        fx,
        fy,
        fw,
        fh,
        fr,
        Color::rgb(143, 153, 168),
        Color::rgb(104, 114, 130),
    );
    fb.draw_rounded_rect_outline_alpha(fx, fy, fw, fh, fr, Color::rgb(46, 54, 66), 86);

    // Bright 1px chamfered specular front bevel separating top deck from front face
    fb.draw_capsule_seg_aa(
        pm_q4(x, 78, size),
        pm_q4(y, 624, size),
        pm_q4(x, 922, size),
        pm_q4(y, 624, size),
        pm_len_q4(12, size).max(5),
        Color::rgb(252, 254, 255),
        220,
    );

    // Dark recessed optical/drive slot on left-center of front face
    let slot_y = pm_q4(y, 742, size);
    let slot_r = pm_len_q4(22, size).max(6);
    fb.draw_capsule_seg_aa(
        pm_q4(x, 168, size),
        slot_y + 8,
        pm_q4(x, 650, size),
        slot_y + 8,
        slot_r,
        Color::rgb(192, 202, 218),
        68,
    );
    fb.draw_capsule_seg_aa(
        pm_q4(x, 168, size),
        slot_y,
        pm_q4(x, 650, size),
        slot_y,
        slot_r,
        Color::rgb(24, 28, 36),
        245,
    );

    // Subtle glowing emerald power LED (`draw_circle_shaded_aa`)
    let led_x2 = q4_to_half(pm_q4(x, 815, size));
    let led_y2 = q4_to_half(slot_y);
    let led_r2 = q4_to_half(pm_len_q4(38, size)).max(2);
    fb.draw_circle_radial_aa(
        led_x2,
        led_y2,
        led_r2 + 2,
        Color::rgb(52, 240, 162),
        Color::rgb(16, 185, 129),
        96,
    );
    fb.draw_circle_shaded_aa(
        led_x2,
        led_y2,
        led_r2,
        Color::rgb(218, 255, 240),
        Color::rgb(52, 224, 152),
        Color::rgb(12, 134, 86),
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
        Color::rgb(255, 255, 255),
        Color::rgb(232, 239, 247),
        48,
        28,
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
    draw_squircle_specular_overlay(fb, x, y, size, 48);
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

/// Crisp pearlescent document icon with AA folded diagonal triangular dog-ear (`fill_triangle_aa`),
/// soft dog-ear cast shadow, and smooth SDF text lines (`draw_capsule_seg_aa`).
fn draw_icon_document(fb: &mut Framebuffer, x: usize, y: usize, size: usize) {
    if size < 12 {
        return;
    }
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

    // 4 crisp analytical SDF text line strokes
    let lr = pm_len_q4(16, size).max(6);
    let lx0 = ((px + sc(5, size).max(2)) as i64) * 16;
    let full_lx1 = ((px + pw.saturating_sub(sc(5, size).max(2))) as i64) * 16;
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
            fb.draw_capsule_seg_aa(lx0, ly, lx1, ly, lr, Color::rgb(148, 160, 180), 218);
        }
    }
}

// ============================================================================
// Silky-Smooth System Micro-Glyphs (Menu Bar, Control Center & Media Controls)
// ============================================================================

/// Silky-smooth `14x16` 8-bit antialiased Apple silhouette alpha-mask for the macOS menu bar
/// (graceful curved leaf, smooth right bite curve, symmetric curved bottom lobes, zero jaggies).
pub fn draw_wmos_emblem(fb: &mut Framebuffer, x: usize, y: usize, col: Color) {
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

/// Crisp macOS curved alias arrow (`draw_quad_bezier_aa` + `fill_triangle_aa` head) inside a
/// subtle frosted white rounded mini-badge.
#[allow(dead_code)]
pub fn draw_alias_arrow_aa(fb: &mut Framebuffer, x: usize, y: usize, size: usize) {
    let sz = size.max(10);
    let r = (sz / 4).clamp(2, 4);

    // Frosted white mini-badge with soft drop shadow & subtle border
    fb.fill_rounded_rect_alpha(x, y + 1, sz, sz, r, Color::rgb(0, 0, 0), 68);
    fb.fill_rounded_rect_alpha(x, y, sz, sz, r, color::WHITE, 236);
    fb.draw_rounded_rect_outline_alpha(x, y, sz, sz, r, Color::rgb(138, 150, 168), 165);

    // Curved charcoal macOS alias arrow sweeping from lower-left up to upper-right
    let arrow_col = Color::rgb(24, 28, 36);
    let stroke_r = pm_len_q4(64, sz).max(9);
    let p0 = (pm_q4(x, 260, sz), pm_q4(y, 750, sz));
    let p1 = (pm_q4(x, 310, sz), pm_q4(y, 385, sz));
    let p2 = (pm_q4(x, 650, sz), pm_q4(y, 360, sz));
    fb.draw_quad_bezier_aa(p0, p1, p2, stroke_r, arrow_col, 250);

    // Crisp right-pointing triangular arrowhead anchored at upper-right end of curve
    let tip = (pm_q4(x, 815, sz), pm_q4(y, 355, sz));
    let wing_top = (pm_q4(x, 555, sz), pm_q4(y, 175, sz));
    let wing_bot = (pm_q4(x, 565, sz), pm_q4(y, 545, sz));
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

    // When `has_items == true`, 2 subtle folded crisp white paper corners peek out of cavity
    if has_items {
        // Left folded white paper corner
        fb.fill_triangle_aa(
            (pm_q4(x, 265, size), pm_q4(y, 218, size)),
            (pm_q4(x, 378, size), pm_q4(y, 76, size)),
            (pm_q4(x, 535, size), pm_q4(y, 224, size)),
            Color::rgb(252, 253, 255),
            252,
        );
        fb.fill_triangle_aa(
            (pm_q4(x, 378, size), pm_q4(y, 76, size)),
            (pm_q4(x, 444, size), pm_q4(y, 222, size)),
            (pm_q4(x, 535, size), pm_q4(y, 224, size)),
            Color::rgb(212, 222, 236),
            225,
        );
        // Right folded cream-white paper corner
        fb.fill_triangle_aa(
            (pm_q4(x, 458, size), pm_q4(y, 228, size)),
            (pm_q4(x, 628, size), pm_q4(y, 102, size)),
            (pm_q4(x, 738, size), pm_q4(y, 218, size)),
            Color::rgb(248, 246, 240),
            248,
        );
        fb.fill_triangle_aa(
            (pm_q4(x, 628, size), pm_q4(y, 102, size)),
            (pm_q4(x, 588, size), pm_q4(y, 224, size)),
            (pm_q4(x, 738, size), pm_q4(y, 218, size)),
            Color::rgb(206, 214, 226),
            215,
        );
        // Faint white crumpled paper visible softly behind translucent upper mesh
        fb.fill_ellipse_aa(
            pm_q4(x, 495, size),
            pm_q4(y, 355, size),
            pm_len_q4(178, size),
            pm_len_q4(110, size),
            Color::rgb(244, 246, 250),
            128,
        );
    }

    // Sculpted AA tapered translucent metallic body (`fill_quad_aa`)
    let tl = (cx_q4 - top_hw, top_y);
    let tr = (cx_q4 + top_hw, top_y);
    let br = (cx_q4 + bot_hw, bot_y);
    let bl = (cx_q4 - bot_hw, bot_y);
    fb.fill_quad_aa(
        [tl, tr, br, bl],
        Color::rgb(226, 232, 242),
        Color::rgb(156, 168, 184),
        164,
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
        Color::rgb(228, 236, 248),
        68,
    );

    // Delicate semi-transparent tapered vertical wire ribs + curved horizontal mesh hoops
    let rib_r = pm_len_q4(11, size).max(4);
    for step in [-66i64, -33, 0, 33, 66] {
        let tx = cx_q4 + (top_hw * step) / 100;
        let bx = cx_q4 + (bot_hw * step) / 100;
        let ty = top_y + ((rim_ry * (100 - step.abs())) / 120);
        fb.draw_capsule_seg_aa(tx, ty, bx, bot_y, rib_r, Color::rgb(78, 88, 106), 132);
        fb.draw_capsule_seg_aa(
            tx + rib_r,
            ty,
            bx + rib_r,
            bot_y,
            (rib_r * 70) / 100,
            Color::rgb(238, 244, 252),
            92,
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
            Color::rgb(96, 108, 126),
            128,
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
