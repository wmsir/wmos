use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use crate::arch::{pit, rtc};
use crate::boot_info::BootSummary;
use crate::fs;
use crate::gfx::color::{self, Color};
use crate::gfx::fb::Framebuffer;
use crate::gfx::{icons, ttf, wallpaper};
use crate::iot::{self, fleet};
use crate::license::{self, ApplianceMode};
use crate::net::{self, httpd, superdev};
use crate::sandbox;
use crate::task;

const TOP_BAR_H: usize = 44;
const BOTTOM_AREA_H: usize = 56;
const FOOTER_PILL_H: usize = 34;

/// Renders the full-screen Apple Liquid Glass Commercial Kiosk / Digital Signage display.
pub fn render(fb: &mut Framebuffer, summary: &BootSummary) {
    let w = fb.width();
    let h = fb.height();
    if w < 160 || h < 160 {
        return;
    }

    // 1. Studio photographic wallpaper backdrop with refined dark ambient scrim
    if wallpaper::render_to(fb, 0, 0, w, h) {
        fb.fill_rect_alpha(0, 0, w, h, Color::rgb(8, 12, 24), 118);
    } else {
        fb.fill_gradient_v(0, 0, w, h, Color::rgb(14, 22, 44), Color::rgb(26, 20, 52));
        // Subtle ambient studio depth blooms so Liquid Glass panels refract rich color
        fb.draw_circle_radial_aa(
            (w / 4) as isize * 2,
            (h / 3) as isize * 2,
            ((w.min(h) * 3) / 5) as isize,
            Color::rgb(34, 122, 245),
            Color::rgb(14, 22, 44),
            56,
        );
        fb.draw_circle_radial_aa(
            ((w * 3) / 4) as isize * 2,
            ((h * 2) / 3) as isize * 2,
            ((w.min(h) * 3) / 5) as isize,
            Color::rgb(138, 76, 232),
            Color::rgb(26, 20, 52),
            48,
        );
    }

    let lic = license::info();
    let dt = rtc::read();
    let secs = pit::uptime_secs();
    let ro = fs::is_disk_readonly();
    let net_up = net::is_up();
    let net_str = if net_up {
        let cfg = net::config();
        format!("{}.{}.{}.{}", cfg.ip[0], cfg.ip[1], cfg.ip[2], cfg.ip[3])
    } else {
        String::from("Offline")
    };
    let peer_cnt = superdev::peer_count();
    let dev_cnt = iot::list().len();
    let wdt = task::wdt_stats();
    let snap_cnt = sandbox::snap_list().len();
    let aud_cnt = sandbox::audit_log().len();
    let http_reqs = httpd::request_count();
    let has_ttf = ttf::info().is_some() || ttf::has_cjk_ttf();

    // 2. Top Frosted Glass Header (44px)
    fb.draw_glass_panel(
        0,
        0,
        w,
        TOP_BAR_H,
        0,
        color::TASKBAR_BG,
        172,
        color::TASKBAR_BORDER.lighten(90),
        44,
        false,
    );
    fb.fill_rect_alpha(0, TOP_BAR_H, w, 1, color::WHITE, 28);

    icons::draw_wmos_emblem(fb, 18, 15, color::WHITE);
    let header_title = if w >= 520 {
        "WMOS Commercial Kiosk"
    } else {
        "WMOS Kiosk"
    };
    let title_y = if has_ttf { 14 } else { 18 };
    let title_w = ttf::draw_str_shadowed(
        fb,
        38,
        title_y,
        header_title,
        15,
        Color::rgb(248, 250, 255),
        90,
        w.saturating_sub(240),
    );

    // Subtle frosted version badge
    let ver_str = "v67.0.0";
    let ver_tw = ttf::text_width_px(ver_str, 11);
    let ver_w = ver_tw + 16;
    let ver_x = 38 + title_w + 12;
    if ver_x + ver_w + 210 < w {
        fb.fill_rounded_rect_alpha(ver_x, 12, ver_w, 20, 10, color::WHITE, 24);
        fb.draw_rounded_rect_outline_alpha(ver_x, 12, ver_w, 20, 10, color::WHITE, 52);
        let vy = if has_ttf { 16 } else { 18 };
        ttf::draw_str(
            fb,
            ver_x + (ver_w.saturating_sub(ver_tw)) / 2,
            vy,
            ver_str,
            11,
            Color::rgb(218, 228, 244),
            ver_w,
        );
    }

    // Quiet frosted status pill on right (Protected · Read-Only in soft amber-emerald glass)
    let (pill_txt, dot_col, pill_tint, pill_border, pill_fg) = if ro {
        (
            if w >= 680 {
                "Protected \u{00B7} Read-Only"
            } else {
                "Protected \u{00B7} RO"
            },
            Color::rgb(255, 196, 64),
            Color::rgb(46, 38, 20),
            Color::rgb(255, 210, 112),
            Color::rgb(252, 236, 190),
        )
    } else {
        (
            if w >= 680 {
                "Live \u{00B7} Read-Write"
            } else {
                "Live \u{00B7} RW"
            },
            Color::rgb(52, 199, 89),
            Color::rgb(18, 46, 30),
            Color::rgb(82, 224, 128),
            Color::rgb(206, 250, 220),
        )
    };
    let p_tw = ttf::text_width_px(pill_txt, 12);
    let p_w = (p_tw + 32).min(w.saturating_sub(180));
    let p_x = w.saturating_sub(p_w + 18);
    fb.fill_rounded_rect_alpha(p_x, 10, p_w, 24, 12, pill_tint, 168);
    fb.draw_rounded_rect_outline_alpha(p_x, 10, p_w, 24, 12, pill_border, 96);
    fb.draw_circle_aa((p_x + 12) as isize * 2, 22 * 2, 6, dot_col);
    let p_ty = if has_ttf { 15 } else { 18 };
    ttf::draw_str(fb, p_x + 22, p_ty, pill_txt, 12, pill_fg, p_w.saturating_sub(28));

    // 3. Structured 2-Column Balanced Viewport Layout
    let pad_x = 24usize.min(w / 20).max(10);
    let content_y = TOP_BAR_H + 18;
    let content_h = h.saturating_sub(content_y + BOTTOM_AREA_H);
    let content_w = w.saturating_sub(pad_x * 2);

    let mode_desc = match lic.mode {
        ApplianceMode::Desktop => "Full GUI",
        ApplianceMode::Nas => "FAT32 NAS",
        ApplianceMode::Router => "Net Router",
        ApplianceMode::ThinClient => "Ring-3 Thin",
        ApplianceMode::Sandbox => "AI Sandbox",
    };

    if content_h >= 120 && content_w >= 280 {
        let two_col = w >= 680;
        let col_gap = 18usize;
        let left_w = if two_col {
            (content_w.saturating_sub(col_gap) * 36) / 100
        } else {
            content_w
        };
        let left_x = pad_x;
        let right_x = if two_col {
            left_x + left_w + col_gap
        } else {
            pad_x
        };
        let right_w = if two_col {
            content_w.saturating_sub(left_w + col_gap)
        } else {
            content_w
        };

        // --- Left Column: Frosted Hero Clock Card + 2x2 System & Fleet Bento Grid ---
        let clock_h = if two_col {
            (content_h * 45 / 100).clamp(136, 232)
        } else {
            (content_h * 38 / 100).clamp(96, 132)
        };
        fb.draw_soft_shadow(left_x, content_y, left_w, clock_h, 18, 16, 8, 126);
        fb.draw_glass_panel(
            left_x,
            content_y,
            left_w,
            clock_h,
            18,
            Color::rgb(20, 26, 42),
            144,
            Color::rgb(255, 255, 255),
            58,
            true,
        );

        let cp = 20usize;
        let cx0 = left_x + cp;
        let c_inner_w = left_w.saturating_sub(cp * 2);
        ttf::draw_str(
            fb,
            cx0,
            content_y + 16,
            "LOCAL TIME",
            11,
            Color::rgb(156, 174, 204),
            c_inner_w,
        );

        let clock_str = format!("{:02}:{:02}:{:02}", dt.hour, dt.minute, dt.second);
        let clock_y = content_y + 38;
        if has_ttf {
            let clk_px: u16 = if left_w >= 390 {
                44
            } else if left_w >= 300 {
                36
            } else {
                28
            };
            ttf::draw_str_shadowed(
                fb,
                cx0,
                clock_y,
                clock_str.as_str(),
                clk_px,
                Color::rgb(248, 251, 255),
                110,
                c_inner_w,
            );
        } else {
            let dh = if left_w >= 340 { 34 } else { 24 };
            icons::draw_vector_digits_aa(
                fb,
                cx0,
                clock_y + 2,
                clock_str.as_str(),
                dh,
                Color::rgb(248, 251, 255),
            );
        }

        let date_str = format!(
            "{:04}-{:02}-{:02} \u{00B7} {} \u{00B7} {}",
            dt.year,
            dt.month,
            dt.day,
            lic.mode.as_str(),
            lic.tier.code()
        );
        let date_y = content_y + clock_h.saturating_sub(62);
        ttf::draw_str(
            fb,
            cx0,
            date_y,
            date_str.as_str(),
            13,
            Color::rgb(206, 218, 238),
            c_inner_w,
        );

        // Quiet frosted uptime & resolution pill inside clock card
        let up_str = format!(
            "UP {:02}:{:02}:{:02} \u{00B7} {}x{}",
            secs / 3600,
            (secs % 3600) / 60,
            secs % 60,
            summary.fb.width,
            summary.fb.height
        );
        let up_tw = ttf::text_width_px(up_str.as_str(), 11);
        let up_w = (up_tw + 20).min(c_inner_w);
        let up_y = content_y + clock_h.saturating_sub(34);
        fb.fill_rounded_rect_alpha(cx0, up_y, up_w, 22, 11, color::WHITE, 20);
        fb.draw_rounded_rect_outline_alpha(cx0, up_y, up_w, 22, 11, color::WHITE, 42);
        ttf::draw_str(
            fb,
            cx0 + 10,
            up_y + if has_ttf { 5 } else { 7 },
            up_str.as_str(),
            11,
            Color::rgb(220, 232, 248),
            up_w.saturating_sub(14),
        );

        // 2x2 System & Fleet Bento Grid (only when in 2-column layout with sufficient height)
        let bento_gap = 12usize;
        let bento_y = content_y + clock_h + 16;
        let bento_h = (content_y + content_h).saturating_sub(bento_y);
        if two_col && bento_h >= 120 {
            let tile_w = left_w.saturating_sub(bento_gap) / 2;
            let tile_h = bento_h.saturating_sub(bento_gap) / 2;

            let peer_val = format!("{} Peers", peer_cnt);
            let iot_val = format!("{} Online", dev_cnt);
            let wdt_val = if wdt.healthy { "Healthy" } else { "Warning" };
            let sb_sub = format!("SB {}/{}", snap_cnt, aud_cnt);
            let http_sub = format!("HTTP :{}", httpd::HTTP_PORT);

            let tiles: [(&str, &str, &str, Color); 4] = [
                (
                    "NETWORK",
                    net_str.as_str(),
                    http_sub.as_str(),
                    if net_up {
                        Color::rgb(52, 199, 89)
                    } else {
                        Color::rgb(152, 158, 172)
                    },
                ),
                (
                    "SOFTBUS",
                    peer_val.as_str(),
                    "Continuity Mesh",
                    Color::rgb(56, 189, 248),
                ),
                (
                    "IOT FLEET",
                    iot_val.as_str(),
                    "Active Nodes",
                    Color::rgb(45, 212, 191),
                ),
                (
                    "WATCHDOG",
                    wdt_val,
                    sb_sub.as_str(),
                    if wdt.healthy {
                        Color::rgb(52, 199, 89)
                    } else {
                        Color::rgb(255, 184, 56)
                    },
                ),
            ];

            for (idx, &(label, val, sub, dot)) in tiles.iter().enumerate() {
                let col_i = idx % 2;
                let row_i = idx / 2;
                let tx = left_x + col_i * (tile_w + bento_gap);
                let ty = bento_y + row_i * (tile_h + bento_gap);
                draw_bento_tile(fb, tx, ty, tile_w, tile_h, label, val, sub, dot, has_ttf);
            }
        }

        // --- Right Column: Primary Fleet Signage Hero Card ---
        let hero_y = if two_col {
            content_y
        } else {
            content_y + clock_h + 14
        };
        let hero_h = (content_y + content_h).saturating_sub(hero_y);
        if hero_h >= 96 {
            fb.draw_soft_shadow(right_x, hero_y, right_w, hero_h, 18, 18, 9, 134);
            fb.draw_glass_panel(
                right_x,
                hero_y,
                right_w,
                hero_h,
                18,
                Color::rgb(18, 24, 40),
                142,
                Color::rgb(255, 255, 255),
                60,
                true,
            );

            // Subtle ambient visual accent ribbon along top of hero card
            let bar_w = right_w.saturating_sub(56).min(180);
            if bar_w >= 24 {
                fb.fill_rounded_rect_alpha(
                    right_x + 28,
                    hero_y + 12,
                    bar_w,
                    3,
                    2,
                    Color::rgb(64, 168, 255),
                    170,
                );
            }

            let pad_h = 28usize.min(right_w / 12);
            let inner_x = right_x + pad_h;
            let inner_w = right_w.saturating_sub(pad_h * 2);

            // Eyebrow pill ("FLEET SIGNAGE") + right-aligned sync telemetry
            let eye_y = hero_y + 26;
            let eye_txt = "FLEET SIGNAGE";
            let eye_tw = ttf::text_width_px(eye_txt, 11);
            let eye_w = eye_tw + 20;
            fb.fill_rounded_rect_alpha(inner_x, eye_y, eye_w, 22, 11, Color::rgb(10, 132, 255), 52);
            fb.draw_rounded_rect_outline_alpha(
                inner_x,
                eye_y,
                eye_w,
                22,
                11,
                Color::rgb(112, 188, 255),
                118,
            );
            ttf::draw_str(
                fb,
                inner_x + 10,
                eye_y + if has_ttf { 5 } else { 7 },
                eye_txt,
                11,
                Color::rgb(148, 208, 255),
                eye_w,
            );

            let snap = fleet::snapshot();
            let sync_info = format!(
                "Syncs: {} \u{00B7} Last: {}s",
                snap.sync_count, snap.last_sync_secs
            );
            let sw = ttf::text_width_px(sync_info.as_str(), 12);
            if inner_w > eye_w + sw + 18 {
                ttf::draw_str(
                    fb,
                    inner_x + inner_w - sw,
                    eye_y + if has_ttf { 5 } else { 7 },
                    sync_info.as_str(),
                    12,
                    Color::rgb(164, 178, 202),
                    sw + 4,
                );
            }

            // Large crisp TrueType headline (wrapped cleanly up to 2 lines)
            let mut cy = eye_y + 38;
            let strip_h = if hero_h >= 240 { 68usize } else { 0usize };
            let body_max_y = hero_y + hero_h.saturating_sub(strip_h + 22);

            let head_px: u16 = if right_w >= 540 { 28 } else { 22 };
            let head_lines = wrap_text_px(snap.title.as_str(), head_px, inner_w, 2);
            for line in &head_lines {
                if cy + head_px as usize > body_max_y {
                    break;
                }
                ttf::draw_str_shadowed(
                    fb,
                    inner_x,
                    cy,
                    line.as_str(),
                    head_px,
                    Color::rgb(248, 251, 255),
                    96,
                    inner_w,
                );
                cy += if has_ttf {
                    head_px as usize + 8
                } else {
                    18
                };
            }

            // Delicate translucent hairline divider between headline and body
            cy += 6;
            if cy + 4 < body_max_y {
                fb.fill_rect_alpha(inner_x, cy, inner_w, 1, color::WHITE, 28);
                cy += 16;
            }

            // Clean word-wrapped message body
            let body_px: u16 = if right_w >= 500 { 16 } else { 13 };
            let line_step = if has_ttf {
                body_px as usize + 10
            } else {
                18
            };
            let body_lines = wrap_text_px(snap.body.as_str(), body_px, inner_w, 14);
            for line in &body_lines {
                if cy + (body_px as usize).min(16) > body_max_y {
                    break;
                }
                ttf::draw_str(
                    fb,
                    inner_x,
                    cy,
                    line.as_str(),
                    body_px,
                    Color::rgb(218, 228, 242),
                    inner_w,
                );
                cy += line_step;
            }

            // Live Device Status Summary Strip anchored at bottom inside the Hero Card
            if strip_h > 0 {
                let sy = hero_y + hero_h - strip_h - 18;
                fb.fill_rounded_rect_alpha(inner_x, sy, inner_w, strip_h, 14, color::WHITE, 16);
                fb.draw_rounded_rect_outline_alpha(
                    inner_x,
                    sy,
                    inner_w,
                    strip_h,
                    14,
                    color::WHITE,
                    36,
                );
                // Ambient vertical accent indicator bar on left side of strip
                fb.fill_rounded_gradient_v(
                    inner_x + 12,
                    sy + 14,
                    4,
                    strip_h.saturating_sub(28),
                    2,
                    Color::rgb(56, 189, 248),
                    Color::rgb(99, 102, 241),
                );

                let metric_x0 = inner_x + 28;
                let metric_w = inner_w.saturating_sub(40) / 3;
                let req_str = format!("{} served", http_reqs);
                let sb_str = format!("{} snaps \u{00B7} {} logs", snap_cnt, aud_cnt);
                let items: [(&str, &str); 3] = [
                    ("APPLIANCE MODE", mode_desc),
                    ("HTTP TELEMETRY", req_str.as_str()),
                    ("SANDBOX AUDIT", sb_str.as_str()),
                ];
                for (i, &(k, v)) in items.iter().enumerate() {
                    let mx = metric_x0 + i * metric_w;
                    if i > 0 {
                        fb.fill_rect_alpha(mx.saturating_sub(10), sy + 14, 1, strip_h - 28, color::WHITE, 26);
                    }
                    ttf::draw_str(
                        fb,
                        mx,
                        sy + 14,
                        k,
                        10,
                        Color::rgb(154, 170, 198),
                        metric_w.saturating_sub(12),
                    );
                    ttf::draw_str(
                        fb,
                        mx,
                        sy + if has_ttf { 34 } else { 36 },
                        v,
                        14,
                        Color::rgb(242, 247, 255),
                        metric_w.saturating_sub(12),
                    );
                }
            }
        }
    }

    // 4. Bottom Floating Frosted Glass Status Pill Bar
    let wdt_short = if wdt.healthy { "OK" } else { "WARN" };
    let left_status = format!(
        "Network {}  \u{00B7}  HTTP :{} ({})  \u{00B7}  Watchdog {}",
        net_str,
        httpd::HTTP_PORT,
        http_reqs,
        wdt_short
    );
    let hint_txt = "Press ESC for Admin";
    let status_tw = ttf::text_width_px(left_status.as_str(), 12);
    let hint_tw = ttf::text_width_px(hint_txt, 12);
    let desired_w = status_tw + hint_tw + 76;
    let pill_w = desired_w.min(w.saturating_sub(32)).max(240.min(w));
    let pill_x = w.saturating_sub(pill_w) / 2;
    let pill_y = h.saturating_sub(FOOTER_PILL_H + 12);
    let pill_r = FOOTER_PILL_H / 2;

    fb.draw_soft_shadow(pill_x, pill_y, pill_w, FOOTER_PILL_H, pill_r, 12, 5, 118);
    fb.draw_glass_panel(
        pill_x,
        pill_y,
        pill_w,
        FOOTER_PILL_H,
        pill_r,
        color::TASKBAR_BG,
        172,
        color::WHITE,
        52,
        true,
    );

    let status_dot = if net_up && wdt.healthy {
        Color::rgb(52, 199, 89)
    } else {
        Color::rgb(255, 184, 56)
    };
    fb.draw_circle_aa(
        (pill_x + 16) as isize * 2,
        (pill_y + FOOTER_PILL_H / 2) as isize * 2,
        6,
        status_dot,
    );

    let ty = pill_y + if has_ttf { 10 } else { 13 };
    let show_hint = pill_w > hint_tw + 140;
    let max_left_w = if show_hint {
        pill_w.saturating_sub(hint_tw + 52)
    } else {
        pill_w.saturating_sub(34)
    };
    ttf::draw_str(
        fb,
        pill_x + 28,
        ty,
        left_status.as_str(),
        12,
        Color::rgb(218, 228, 244),
        max_left_w,
    );
    if show_hint {
        let hx = pill_x + pill_w.saturating_sub(hint_tw + 18);
        fb.fill_rect_alpha(hx.saturating_sub(12), pill_y + 9, 1, FOOTER_PILL_H - 18, color::WHITE, 34);
        ttf::draw_str(
            fb,
            hx,
            ty,
            hint_txt,
            12,
            Color::rgb(164, 182, 210),
            hint_tw + 4,
        );
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_bento_tile(
    fb: &mut Framebuffer,
    x: usize,
    y: usize,
    w: usize,
    h: usize,
    label: &str,
    value: &str,
    sub: &str,
    dot_col: Color,
    has_ttf: bool,
) {
    if w < 48 || h < 48 {
        return;
    }
    fb.draw_soft_shadow(x, y, w, h, 16, 12, 6, 110);
    fb.draw_glass_panel(
        x,
        y,
        w,
        h,
        16,
        Color::rgb(22, 28, 44),
        142,
        Color::rgb(255, 255, 255),
        52,
        true,
    );

    let px = 14usize;
    let inner_w = w.saturating_sub(px * 2);
    fb.draw_circle_aa((x + px + 3) as isize * 2, (y + 18) as isize * 2, 5, dot_col);
    ttf::draw_str(
        fb,
        x + px + 12,
        y + if has_ttf { 13 } else { 14 },
        label,
        10,
        Color::rgb(156, 174, 204),
        inner_w.saturating_sub(12),
    );

    let val_px: u16 = if w >= 170 { 18 } else { 14 };
    let val_y = y + h / 2 - if has_ttf { 8 } else { 4 };
    ttf::draw_str_shadowed(
        fb,
        x + px,
        val_y,
        value,
        val_px,
        Color::rgb(246, 250, 255),
        84,
        inner_w,
    );

    if h >= 76 {
        ttf::draw_str(
            fb,
            x + px,
            y + h.saturating_sub(24),
            sub,
            11,
            Color::rgb(164, 178, 204),
            inner_w,
        );
    }
}

/// Pure-integer word wrapper using TrueType pixel metrics (with bitmap fallback).
fn wrap_text_px(text: &str, px_size: u16, max_w: usize, max_lines: usize) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    if max_w < 16 || max_lines == 0 {
        return lines;
    }
    for raw_line in text.lines() {
        if lines.len() >= max_lines {
            break;
        }
        if raw_line.is_empty() {
            lines.push(String::new());
            continue;
        }
        let mut cur = String::new();
        for word in raw_line.split_whitespace() {
            if lines.len() >= max_lines {
                break;
            }
            let cand = if cur.is_empty() {
                String::from(word)
            } else {
                format!("{} {}", cur, word)
            };
            if ttf::text_width_px(cand.as_str(), px_size) <= max_w {
                cur = cand;
            } else {
                if !cur.is_empty() {
                    lines.push(cur);
                    cur = String::new();
                    if lines.len() >= max_lines {
                        break;
                    }
                }
                if ttf::text_width_px(word, px_size) <= max_w {
                    cur = String::from(word);
                } else {
                    for ch in word.chars() {
                        let mut next = cur.clone();
                        next.push(ch);
                        if !cur.is_empty() && ttf::text_width_px(next.as_str(), px_size) > max_w {
                            lines.push(cur);
                            cur = String::new();
                            if lines.len() >= max_lines {
                                break;
                            }
                        }
                        cur.push(ch);
                    }
                }
            }
        }
        if !cur.is_empty() && lines.len() < max_lines {
            lines.push(cur);
        }
    }
    lines
}
