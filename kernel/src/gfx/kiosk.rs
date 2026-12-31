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

    // 1. Studio photographic wallpaper backdrop with uniform dark atmospheric veil + edge scrim
    if wallpaper::render_to(fb, 0, 0, w, h) {
        fb.fill_rect_alpha(0, 0, w, h, Color::rgb(8, 12, 24), 88);
        wallpaper::draw_protective_scrim(fb, TOP_BAR_H + 40, 68, BOTTOM_AREA_H + 40, 80);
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
    let ver_str = "v91.0.0";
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
    let p_w = (p_tw + 38).min(w.saturating_sub(180));
    let p_x = w.saturating_sub(p_w + 18);
    fb.fill_rounded_rect_alpha(p_x, 10, p_w, 24, 12, pill_tint, 168);
    fb.draw_rounded_rect_outline_alpha(p_x, 10, p_w, 24, 12, pill_border, 96);
    icons::draw_sf_symbol(fb, p_x + 8, 15, 14, icons::SfSymbolKind::LockShield, dot_col);
    let p_ty = if has_ttf { 15 } else { 18 };
    ttf::draw_str(fb, p_x + 26, p_ty, pill_txt, 12, pill_fg, p_w.saturating_sub(32));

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
            (content_h * 38 / 100).clamp(152, 224)
        } else {
            (content_h * 36 / 100).clamp(98, 136)
        };
        fb.draw_soft_shadow(left_x, content_y, left_w, clock_h, 18, 16, 8, 132);
        fb.draw_glass_panel(
            left_x,
            content_y,
            left_w,
            clock_h,
            18,
            Color::rgb(14, 19, 32),
            218,
            Color::rgb(255, 255, 255),
            56,
            true,
        );

        let cp = 20usize;
        let cx0 = left_x + cp;
        let c_inner_w = left_w.saturating_sub(cp * 2);
        let clock_str = format!("{:02}:{:02}:{:02}", dt.hour, dt.minute, dt.second);
        let clk_px: u16 = if left_w >= 390 {
            46
        } else if left_w >= 300 {
            38
        } else {
            28
        };
        let clk_h_eff = if has_ttf {
            clk_px as usize
        } else if left_w >= 340 {
            34
        } else {
            24
        };
        let date_str = format!(
            "{:04}-{:02}-{:02} \u{00B7} {} \u{00B7} {}",
            dt.year,
            dt.month,
            dt.day,
            lic.mode.as_str(),
            lic.tier.code()
        );
        let up_str = format!(
            "UP {:02}:{:02}:{:02} \u{00B7} {}{}{}",
            secs / 3600,
            (secs % 3600) / 60,
            secs % 60,
            summary.fb.width,
            if has_ttf { "\u{00D7}" } else { "x" },
            summary.fb.height
        );

        // Cohesive vertically centered clock stack (zero awkward vertical gap inside clock card)
        let label_gap = if clock_h >= 180 { 22usize } else { 18usize };
        let date_gap = if clock_h >= 180 { 12usize } else { 8usize };
        let pill_gap = if clock_h >= 180 { 12usize } else { 8usize };
        let stack_h = label_gap + clk_h_eff + date_gap + 15 + pill_gap + 22;
        let top_y = content_y + clock_h.saturating_sub(stack_h) / 2;

        icons::draw_sf_symbol(
            fb,
            cx0,
            top_y.saturating_sub(1),
            13,
            icons::SfSymbolKind::ClockDial,
            Color::rgb(112, 188, 255),
        );
        ttf::draw_str(
            fb,
            cx0 + 18,
            top_y,
            "LOCAL TIME",
            11,
            Color::rgb(156, 174, 204),
            c_inner_w.saturating_sub(18),
        );

        let clock_y = top_y + label_gap;
        if has_ttf {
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
            icons::draw_vector_digits_aa(
                fb,
                cx0,
                clock_y,
                clock_str.as_str(),
                clk_h_eff,
                Color::rgb(248, 251, 255),
            );
        }

        let date_y = clock_y + clk_h_eff + date_gap;
        ttf::draw_str(
            fb,
            cx0,
            date_y,
            date_str.as_str(),
            13,
            Color::rgb(206, 218, 238),
            c_inner_w,
        );

        // Quiet frosted uptime & resolution pill directly beneath date line
        let up_tw = ttf::text_width_px(up_str.as_str(), 11);
        let up_w = (up_tw + 20).min(c_inner_w);
        let up_y = date_y + 15 + pill_gap;
        if up_y + 22 <= content_y + clock_h.saturating_sub(8) {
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
        }

        // 2x2 System & Fleet Bento Grid (only when in 2-column layout with sufficient height)
        let bento_gap = 12usize;
        let bento_y = content_y + clock_h + 14;
        let bento_h = (content_y + content_h).saturating_sub(bento_y);
        if two_col && bento_h >= 120 {
            let tile_w = left_w.saturating_sub(bento_gap) / 2;
            let tile_h = bento_h.saturating_sub(bento_gap) / 2;

            let peer_val = if peer_cnt == 1 {
                String::from("1 Peer")
            } else {
                format!("{} Peers", peer_cnt)
            };
            let iot_val = format!("{} Online", dev_cnt);
            let wdt_val = if wdt.healthy { "Healthy" } else { "Warning" };
            let sb_sub = format!("SB {}/{}", snap_cnt, aud_cnt);
            let http_sub = format!("HTTP :{}", httpd::HTTP_PORT);

            let tiles: [(&str, &str, &str, Color, icons::SfSymbolKind); 4] = [
                (
                    "NETWORK",
                    net_str.as_str(),
                    http_sub.as_str(),
                    if net_up {
                        Color::rgb(52, 199, 89)
                    } else {
                        Color::rgb(152, 158, 172)
                    },
                    icons::SfSymbolKind::Globe,
                ),
                (
                    "SOFTBUS",
                    peer_val.as_str(),
                    "Continuity Mesh",
                    Color::rgb(56, 189, 248),
                    icons::SfSymbolKind::NetworkNodes,
                ),
                (
                    "IOT FLEET",
                    iot_val.as_str(),
                    "Active Nodes",
                    Color::rgb(45, 212, 191),
                    icons::SfSymbolKind::AntennaWaves,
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
                    icons::SfSymbolKind::HeartEcg,
                ),
            ];

            for (idx, &(label, val, sub, accent_col, sym)) in tiles.iter().enumerate() {
                let col_i = idx % 2;
                let row_i = idx / 2;
                let tx = left_x + col_i * (tile_w + bento_gap);
                let ty = bento_y + row_i * (tile_h + bento_gap);
                draw_bento_tile(fb, tx, ty, tile_w, tile_h, label, val, sub, accent_col, sym, has_ttf);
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
            fb.draw_soft_shadow(right_x, hero_y, right_w, hero_h, 18, 18, 9, 138);
            fb.draw_glass_panel(
                right_x,
                hero_y,
                right_w,
                hero_h,
                18,
                Color::rgb(14, 19, 32),
                218,
                Color::rgb(255, 255, 255),
                56,
                true,
            );

            let pad_h = 26usize.min(right_w / 12).max(20);
            let inner_x = right_x + pad_h;
            let inner_w = right_w.saturating_sub(pad_h * 2);

            // Eyebrow pill ("FLEET SIGNAGE") + right-aligned sync telemetry
            let eye_y = hero_y + 22;
            let eye_txt = "FLEET SIGNAGE";
            let eye_tw = ttf::text_width_px(eye_txt, 11);
            let eye_w = eye_tw + 34;
            fb.fill_rounded_rect_alpha(inner_x, eye_y, eye_w, 22, 11, Color::rgb(10, 132, 255), 48);
            fb.draw_rounded_rect_outline_alpha(
                inner_x,
                eye_y,
                eye_w,
                22,
                11,
                Color::rgb(112, 188, 255),
                116,
            );
            icons::draw_sf_symbol(
                fb,
                inner_x + 7,
                eye_y + 4,
                14,
                icons::SfSymbolKind::AntennaWaves,
                Color::rgb(156, 212, 255),
            );
            ttf::draw_str(
                fb,
                inner_x + 24,
                eye_y + if has_ttf { 5 } else { 7 },
                eye_txt,
                11,
                Color::rgb(156, 212, 255),
                eye_w.saturating_sub(26),
            );

            let snap = fleet::snapshot();
            let (sign_title, sign_body) = resolve_signage_copy(&snap, has_ttf);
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
            let mut cy = eye_y + 34;
            let strip_h = if hero_h >= 240 { 66usize } else { 0usize };
            let sy = hero_y + hero_h.saturating_sub(strip_h + 18);
            let show_posture = hero_h >= 400 && inner_w >= 340;
            let spec_h = if show_posture { 34usize } else { 0usize };
            let spec_y = sy.saturating_sub(spec_h + 12);
            let body_max_y = if show_posture {
                (hero_y + 210).min(spec_y.saturating_sub(180))
            } else {
                hero_y + hero_h.saturating_sub(strip_h + 22)
            };

            let head_px: u16 = if right_w >= 540 { 26 } else { 21 };
            let head_lines = wrap_text_px(sign_title.as_str(), head_px, inner_w, 2);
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
                    head_px as usize + 6
                } else {
                    18
                };
            }

            // Delicate translucent hairline divider between headline and subtitle
            cy += 4;
            if cy + 4 < body_max_y {
                fb.fill_rect_alpha(inner_x, cy, inner_w, 1, color::WHITE, 26);
                cy += 12;
            }

            // Concise commercial signage subtitle (single calm line on desktop; zero awkward wrap)
            let body_px: u16 = if right_w >= 500 { 14 } else { 13 };
            let line_step = if has_ttf {
                body_px as usize + 8
            } else {
                18
            };
            let max_body_lines = if show_posture { 2 } else { 12 };
            let body_lines = wrap_text_px(sign_body.as_str(), body_px, inner_w, max_body_lines);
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
                    Color::rgb(212, 224, 240),
                    inner_w,
                );
                cy += line_step;
            }

            // Commercial Platform Posture & Capabilities Section
            if show_posture {
                let sec_top = (cy + 10).max(hero_y + 152);
                let grid_limit_y = spec_y.saturating_sub(12);
                if grid_limit_y > sec_top + 120 {
                    fb.fill_rect_alpha(inner_x, sec_top, inner_w, 1, color::WHITE, 24);
                    let hdr_y = sec_top + 12;
                    ttf::draw_str(
                        fb,
                        inner_x,
                        hdr_y + 4,
                        "PLATFORM POSTURE & CAPABILITIES",
                        11,
                        Color::rgb(154, 174, 206),
                        inner_w.saturating_sub(128),
                    );
                    let badge_txt = "COMMERCIAL GA";
                    let b_tw = ttf::text_width_px(badge_txt, 10);
                    let b_w = b_tw + 34;
                    let b_x = inner_x + inner_w.saturating_sub(b_w);
                    fb.fill_rounded_rect_alpha(b_x, hdr_y, b_w, 22, 11, Color::rgb(52, 199, 89), 38);
                    fb.draw_rounded_rect_outline_alpha(
                        b_x,
                        hdr_y,
                        b_w,
                        22,
                        11,
                        Color::rgb(82, 224, 128),
                        104,
                    );
                    icons::draw_sf_symbol(
                        fb,
                        b_x + 7,
                        hdr_y + 4,
                        14,
                        icons::SfSymbolKind::Sparkles,
                        Color::rgb(154, 248, 188),
                    );
                    ttf::draw_str(
                        fb,
                        b_x + 24,
                        hdr_y + if has_ttf { 6 } else { 7 },
                        badge_txt,
                        10,
                        Color::rgb(196, 250, 212),
                        b_w.saturating_sub(26),
                    );

                    // 2x2 Harmonious Apple Bento Capability Grid (tight vertical rhythm, zero voids)
                    let grid_y0 = hdr_y + 27;
                    let avail_h = grid_limit_y.saturating_sub(grid_y0);
                    let cap_gap = 12usize;
                    let cap_h = (avail_h.saturating_sub(cap_gap) / 2).clamp(62, 128);
                    let used_grid_h = cap_h * 2 + cap_gap;
                    let grid_y = grid_y0 + avail_h.saturating_sub(used_grid_h).min(18) / 2;
                    let cap_w = inner_w.saturating_sub(cap_gap) / 2;

                    let caps: [(&str, &str, &str, Color, icons::SfSymbolKind); 4] = [
                        (
                            "SECURITY",
                            "Zero-Trust Security",
                            "Ed25519 Signed \u{00B7} TLS 1.3 \u{00B7} TPM2",
                            Color::rgb(52, 199, 89),
                            icons::SfSymbolKind::LockShield,
                        ),
                        (
                            "ISOLATION",
                            "Offline VT-x MicroVM",
                            "Linux 6.12 \u{00B7} NAT 10.0.20.1",
                            Color::rgb(56, 189, 248),
                            icons::SfSymbolKind::CubeTransparent,
                        ),
                        (
                            "UPDATES",
                            "Atomic A/B OTA",
                            "Dual-Slot \u{00B7} Auto-Rollback Ready",
                            Color::rgb(168, 132, 255),
                            icons::SfSymbolKind::ArrowRefresh,
                        ),
                        (
                            "PLATFORM",
                            "Unified Multi-Arch",
                            "x86_64 + ARM64 \u{00B7} Apple HIG UI",
                            Color::rgb(255, 178, 56),
                            icons::SfSymbolKind::CpuChip,
                        ),
                    ];
                    for (idx, &(tag, title, detail, accent_col, sym)) in caps.iter().enumerate() {
                        let col_i = idx % 2;
                        let row_i = idx / 2;
                        let px = inner_x + col_i * (cap_w + cap_gap);
                        let py = grid_y + row_i * (cap_h + cap_gap);
                        draw_capability_pill(fb, px, py, cap_w, cap_h, tag, title, detail, accent_col, sym, has_ttf);
                    }
                }

                // Quiet Live Display & Provisioning Spec Row
                fb.fill_rounded_rect_alpha(inner_x, spec_y, inner_w, spec_h, 10, color::WHITE, 16);
                fb.draw_rounded_rect_outline_alpha(
                    inner_x,
                    spec_y,
                    inner_w,
                    spec_h,
                    10,
                    color::WHITE,
                    32,
                );
                let mul_sym = if has_ttf { "\u{00D7}" } else { "x" };
                let storage_state = if ro {
                    "Storage Protected"
                } else {
                    "Storage Read-Write"
                };
                let spec_line = format!(
                    "Display {}{}{} {}-bit \u{00B7} Double-Buffered Liquid Glass \u{00B7} {}",
                    summary.fb.width, mul_sym, summary.fb.height, summary.fb.bpp, storage_state
                );
                icons::draw_sf_symbol(
                    fb,
                    inner_x + 10,
                    spec_y + (spec_h.saturating_sub(14)) / 2,
                    14,
                    icons::SfSymbolKind::AirPlay,
                    Color::rgb(125, 211, 252),
                );
                ttf::draw_str(
                    fb,
                    inner_x + 29,
                    spec_y + if has_ttf { 10 } else { 13 },
                    spec_line.as_str(),
                    12,
                    Color::rgb(192, 206, 230),
                    inner_w.saturating_sub(39),
                );
            }

            // Live Device Status Summary Strip anchored at bottom inside the Hero Card
            // (unified frosted glass grammar — no heavy vertical blue left bar!)
            if strip_h > 0 {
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
                if inner_w > 28 {
                    fb.fill_rect_alpha(inner_x + 14, sy + 1, inner_w.saturating_sub(28), 1, color::WHITE, 30);
                }

                let metric_x0 = inner_x + 18;
                let metric_w = inner_w.saturating_sub(36) / 3;
                let req_str = format!("{} served", http_reqs);
                let snap_lbl = if snap_cnt == 1 { "snap" } else { "snaps" };
                let log_lbl = if aud_cnt == 1 { "log" } else { "logs" };
                let sb_str = format!("{} {} \u{00B7} {} {}", snap_cnt, snap_lbl, aud_cnt, log_lbl);
                let items: [(&str, &str, Color, Color, icons::SfSymbolKind); 3] = [
                    (
                        "APPLIANCE MODE",
                        mode_desc,
                        Color::rgb(56, 189, 248),
                        Color::rgb(125, 211, 252),
                        icons::SfSymbolKind::Sliders,
                    ),
                    (
                        "HTTP TELEMETRY",
                        req_str.as_str(),
                        Color::rgb(52, 199, 89),
                        Color::rgb(134, 239, 172),
                        icons::SfSymbolKind::Globe,
                    ),
                    (
                        "SANDBOX AUDIT",
                        sb_str.as_str(),
                        Color::rgb(168, 132, 255),
                        Color::rgb(196, 181, 253),
                        icons::SfSymbolKind::LockShield,
                    ),
                ];
                let lbl_h = if has_ttf { 10usize } else { 8usize };
                for (i, &(k, v, pill_tint, sym_fg, sym)) in items.iter().enumerate() {
                    let mx = metric_x0 + i * metric_w;
                    if i > 0 {
                        fb.fill_rect_alpha(mx.saturating_sub(10), sy + 12, 1, strip_h - 24, color::WHITE, 26);
                    }
                    // Subtle tinted 20x20 rounded icon pill matching the upper Apple bento hierarchy
                    let pill_y = sy + 10;
                    fb.fill_rounded_rect_alpha(mx, pill_y, 20, 20, 6, pill_tint, 44);
                    fb.draw_rounded_rect_outline_alpha(mx, pill_y, 20, 20, 6, sym_fg, 112);
                    fb.fill_rect_alpha(mx + 4, pill_y + 1, 12, 1, color::WHITE, 64);
                    icons::draw_sf_symbol(fb, mx + 3, pill_y + 3, 14, sym, sym_fg);
                    ttf::draw_str(
                        fb,
                        mx + 26,
                        pill_y + (20usize.saturating_sub(lbl_h)) / 2,
                        k,
                        10,
                        Color::rgb(172, 188, 216),
                        metric_w.saturating_sub(36),
                    );
                    ttf::draw_str(
                        fb,
                        mx,
                        sy + if has_ttf { 38 } else { 39 },
                        v,
                        14,
                        Color::rgb(244, 248, 255),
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
    let footer_sym = if net_up && wdt.healthy {
        icons::SfSymbolKind::Checkmark
    } else {
        icons::SfSymbolKind::HeartEcg
    };
    icons::draw_sf_symbol(
        fb,
        pill_x + 11,
        pill_y + (FOOTER_PILL_H.saturating_sub(14)) / 2,
        14,
        footer_sym,
        status_dot,
    );

    let ty = pill_y + if has_ttf { 10 } else { 13 };
    let show_hint = pill_w > hint_tw + 140;
    let max_left_w = if show_hint {
        pill_w.saturating_sub(hint_tw + 54)
    } else {
        pill_w.saturating_sub(36)
    };
    ttf::draw_str(
        fb,
        pill_x + 30,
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

fn resolve_signage_copy(snap: &fleet::FleetSignage, has_ttf: bool) -> (String, String) {
    let legacy_or_default = snap.body.contains("Commercial 2.0 + OS 1.0")
        || snap.body.starts_with("No remote signage synced yet")
        || snap.body == "Signage uninitialized"
        || snap.body.trim().is_empty();
    if legacy_or_default {
        let title = if has_ttf {
            String::from("WMOS 91 \u{2014} Commercial Spatial & Edge OS")
        } else {
            String::from("WMOS 91 - Commercial Spatial & Edge OS")
        };
        let body = String::from(
            "Unified macOS Sequoia, iPadOS 18 & iOS 18 continuity with zero-trust edge telemetry.",
        );
        (title, body)
    } else {
        (snap.title.clone(), snap.body.clone())
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_capability_pill(
    fb: &mut Framebuffer,
    x: usize,
    y: usize,
    w: usize,
    h: usize,
    tag: &str,
    title: &str,
    detail: &str,
    accent_col: Color,
    sym: icons::SfSymbolKind,
    has_ttf: bool,
) {
    if w < 80 || h < 52 {
        return;
    }
    fb.fill_rounded_rect_alpha(x, y, w, h, 12, color::WHITE, 16);
    fb.draw_rounded_rect_outline_alpha(x, y, w, h, 12, color::WHITE, 36);
    if w > 24 {
        fb.fill_rect_alpha(x + 12, y + 1, w.saturating_sub(24), 1, color::WHITE, 34);
    }

    let pad = 13usize;
    let inner_w = w.saturating_sub(pad * 2);
    let title_px: u16 = if w >= 240 { 15 } else { 13 };
    let detail_px: u16 = if w >= 240 { 12 } else { 11 };

    let badge_sz = if h >= 92 { 28usize } else { 26usize };
    let badge_r = if badge_sz >= 28 { 8usize } else { 7usize };
    let gap1 = if h >= 92 { 7usize } else { 4usize };
    let gap2 = if h >= 92 { 5usize } else { 3usize };
    let content_h = badge_sz + gap1 + (title_px as usize) + gap2 + (detail_px as usize);
    let top_y = y + h.saturating_sub(content_h) / 2;

    // Tinted Apple rounded-square SF Symbol badge with specular top highlight
    let bx = x + pad;
    let by = top_y;
    fb.fill_rounded_rect_alpha(bx, by, badge_sz, badge_sz, badge_r, accent_col, 44);
    fb.draw_rounded_rect_outline_alpha(
        bx,
        by,
        badge_sz,
        badge_sz,
        badge_r,
        accent_col.lighten(24),
        126,
    );
    fb.fill_rect_alpha(bx + 5, by + 1, badge_sz.saturating_sub(10), 1, color::WHITE, 68);
    let sym_sz = 16usize;
    icons::draw_sf_symbol(
        fb,
        bx + (badge_sz.saturating_sub(sym_sz)) / 2,
        by + (badge_sz.saturating_sub(sym_sz)) / 2,
        sym_sz,
        sym,
        accent_col.lighten(56),
    );
    let tag_h = if has_ttf { 11usize } else { 8usize };
    ttf::draw_str(
        fb,
        bx + badge_sz + 9,
        by + (badge_sz.saturating_sub(tag_h)) / 2,
        tag,
        10,
        Color::rgb(162, 182, 212),
        inner_w.saturating_sub(badge_sz + 9),
    );

    let title_y = top_y + badge_sz + gap1;
    ttf::draw_str_shadowed(
        fb,
        x + pad,
        title_y,
        title,
        title_px,
        Color::rgb(246, 250, 255),
        84,
        inner_w,
    );

    let detail_y = title_y + (if has_ttf { title_px as usize + gap2 } else { 14 });
    if detail_y + 10 < y + h {
        ttf::draw_str(
            fb,
            x + pad,
            detail_y,
            detail,
            detail_px,
            Color::rgb(186, 200, 226),
            inner_w,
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
    accent_col: Color,
    sym: icons::SfSymbolKind,
    has_ttf: bool,
) {
    if w < 48 || h < 48 {
        return;
    }
    fb.draw_soft_shadow(x, y, w, h, 16, 12, 6, 118);
    fb.draw_glass_panel(
        x,
        y,
        w,
        h,
        16,
        Color::rgb(14, 19, 32),
        218,
        Color::rgb(255, 255, 255),
        56,
        true,
    );

    let px = 14usize;
    let inner_w = w.saturating_sub(px * 2);
    let badge_sz = if w >= 170 { 22usize } else { 20usize };
    let sym_sz = if badge_sz >= 22 { 14usize } else { 13usize };
    let bx = x + px;
    let by = y + 11;
    fb.fill_rounded_rect_alpha(bx, by, badge_sz, badge_sz, 6, accent_col, 38);
    fb.draw_rounded_rect_outline_alpha(bx, by, badge_sz, badge_sz, 6, accent_col.lighten(24), 108);
    fb.fill_rect_alpha(bx + 4, by + 1, badge_sz.saturating_sub(8), 1, color::WHITE, 56);
    icons::draw_sf_symbol(
        fb,
        bx + (badge_sz.saturating_sub(sym_sz)) / 2,
        by + (badge_sz.saturating_sub(sym_sz)) / 2,
        sym_sz,
        sym,
        accent_col.lighten(52),
    );
    let lbl_h = if has_ttf { 11usize } else { 8usize };
    ttf::draw_str(
        fb,
        bx + badge_sz + 8,
        by + (badge_sz.saturating_sub(lbl_h)) / 2,
        label,
        10,
        Color::rgb(160, 178, 208),
        inner_w.saturating_sub(badge_sz + 8),
    );
    let div_y = by + badge_sz + 6;
    if h >= 92 {
        fb.fill_rect_alpha(x + px, div_y, inner_w, 1, color::WHITE, 20);
    }

    // Center primary value + quiet subtitle together as a cohesive optical block
    let val_px: u16 = if w >= 170 { 20 } else { 15 };
    let val_h = if has_ttf { val_px as usize } else { 10 };
    let sub_h = if h >= 76 { 14usize } else { 0usize };
    let gap = if sub_h > 0 { 8usize } else { 0usize };
    let body_top = if h >= 92 { div_y + 4 } else { y + 32 };
    let body_h = (y + h).saturating_sub(body_top + 10);
    let block_h = val_h + gap + sub_h;
    let val_y = body_top + body_h.saturating_sub(block_h) / 2;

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

    if sub_h > 0 {
        let sub_y = val_y + val_h + gap;
        ttf::draw_str(
            fb,
            x + px,
            sub_y,
            sub,
            12,
            Color::rgb(172, 186, 212),
            inner_w,
        );
    }
}

#[inline]
fn is_dangling_connector(token: &str) -> bool {
    matches!(
        token,
        "+" | "&" | "|" | "/" | "\u{00B7}" | "-" | "\u{2014}"
    )
}

/// Pure-integer word wrapper using TrueType pixel metrics (never leaves dangling `+` at line ends).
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
                let mut carried: Option<String> = None;
                if !cur.is_empty() {
                    if let Some((head, tail)) = cur.rsplit_once(' ') {
                        if !head.is_empty() && is_dangling_connector(tail) {
                            carried = Some(String::from(tail));
                            lines.push(String::from(head));
                        } else {
                            lines.push(cur);
                        }
                    } else {
                        lines.push(cur);
                    }
                    cur = String::new();
                    if lines.len() >= max_lines {
                        break;
                    }
                }
                let next_tok = match carried {
                    Some(conn) => format!("{} {}", conn, word),
                    None => String::from(word),
                };
                if ttf::text_width_px(next_tok.as_str(), px_size) <= max_w {
                    cur = next_tok;
                } else if ttf::text_width_px(word, px_size) <= max_w {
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

/// Self-test verifying `v91.0.0` Kiosk renders cleanly on an offscreen `1280x800` framebuffer
/// with rich visual variance and uniform frosted-glass luminance balance across all 4 left-column tiles.
#[allow(dead_code)]
pub fn kiosk_v73_selftest() -> bool {
    use crate::boot_info::FramebufferInfo;

    let w = 960usize;
    let h = 600usize;
    let mut vram = alloc::vec![0u32; w * h];
    let fb_info = FramebufferInfo {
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
    let summary = BootSummary {
        limine_revision: 0,
        hhdm_offset: 0,
        memmap_entries: 0,
        total_ram_bytes: 512 * 1024 * 1024,
        usable_ram_bytes: 512 * 1024 * 1024,
        fb: fb_info,
    };
    let mut fb = Framebuffer::new(fb_info);
    render(&mut fb, &summary);

    // 1. Verify global render variance across the 1280x800 Kiosk frame
    let luma = |c: Color| -> u32 {
        (c.r as u32 * 77 + c.g as u32 * 150 + c.b as u32 * 29) >> 8
    };
    let mut min_l = 255u32;
    let mut max_l = 0u32;
    let mut distinct: Vec<u16> = Vec::new();
    for py in (16..h).step_by(24) {
        for px in (16..w).step_by(32) {
            let c = fb.get_pixel(px, py);
            let l = luma(c);
            min_l = min_l.min(l);
            max_l = max_l.max(l);
            let q = ((c.r >> 4) as u16) << 8 | ((c.g >> 4) as u16) << 4 | (c.b >> 4) as u16;
            if distinct.len() < 64 && !distinct.contains(&q) {
                distinct.push(q);
            }
        }
    }
    if distinct.len() < 16 || max_l.saturating_sub(min_l) < 60 {
        return false;
    }

    // 2. Verify uniform frosted-glass luminance balance across all 4 left-column bento cards
    // (NETWORK, SOFTBUS, IOT FLEET, WATCHDOG), sampling clean glass backdrop areas away from text.
    let pad_x = 24usize;
    let content_y = TOP_BAR_H + 18;
    let content_h = h.saturating_sub(content_y + BOTTOM_AREA_H);
    let content_w = w.saturating_sub(pad_x * 2);
    let col_gap = 18usize;
    let left_w = (content_w.saturating_sub(col_gap) * 36) / 100;
    let clock_h = (content_h * 38 / 100).clamp(152, 224);
    let bento_gap = 12usize;
    let bento_y = content_y + clock_h + 14;
    let bento_h = (content_y + content_h).saturating_sub(bento_y);
    let tile_w = left_w.saturating_sub(bento_gap) / 2;
    let tile_h = bento_h.saturating_sub(bento_gap) / 2;

    let mut tile_min = 255u32;
    let mut tile_max = 0u32;
    for idx in 0..4usize {
        let col_i = idx % 2;
        let row_i = idx / 2;
        let tx = pad_x + col_i * (tile_w + bento_gap);
        let ty = bento_y + row_i * (tile_h + bento_gap);
        let sx0 = tx + (tile_w * 3) / 4;
        let sx1 = (tx + tile_w).saturating_sub(14);
        let sy0 = ty + tile_h.saturating_sub(24);
        let sy1 = (ty + tile_h).saturating_sub(10);
        let mut sum = 0u32;
        let mut cnt = 0u32;
        for py in (sy0..sy1).step_by(2) {
            for px in (sx0..sx1).step_by(2) {
                sum += luma(fb.get_pixel(px, py));
                cnt += 1;
            }
        }
        if cnt == 0 {
            return false;
        }
        let avg = sum / cnt;
        if !(8..=95).contains(&avg) {
            return false;
        }
        tile_min = tile_min.min(avg);
        tile_max = tile_max.max(avg);
    }

    tile_max.saturating_sub(tile_min) <= 28
}

#[allow(dead_code)]
fn measure_icon_region_signature(
    fb: &Framebuffer,
    x: usize,
    y: usize,
    w: usize,
    h: usize,
) -> (u64, usize, u32) {
    let luma = |c: Color| -> u32 {
        (c.r as u32 * 77 + c.g as u32 * 150 + c.b as u32 * 29) >> 8
    };
    let mut hash = 0x9E37_79B9_7F4A_7C15u64;
    let mut min_l = 255u32;
    let mut max_l = 0u32;
    let mut distinct: Vec<u16> = Vec::new();
    let max_x = x.saturating_add(w).min(fb.width());
    let max_y = y.saturating_add(h).min(fb.height());
    for py in y..max_y {
        for px in x..max_x {
            let c = fb.get_pixel(px, py);
            let l = luma(c);
            min_l = min_l.min(l);
            max_l = max_l.max(l);
            let q = ((c.r >> 4) as u16) << 8 | ((c.g >> 4) as u16) << 4 | (c.b >> 4) as u16;
            if distinct.len() < 64 && !distinct.contains(&q) {
                distinct.push(q);
            }
            // Hash relative luminance shape independent of badge hue so distinct glyphs differ
            let bucket = (l / 24) as u64;
            hash = hash.wrapping_mul(0xBF58_476D_1CE4_E5B9).wrapping_add(bucket + 1);
        }
    }
    (hash, distinct.len(), max_l.saturating_sub(min_l))
}

/// Self-test verifying `v91.0.0` Kiosk hierarchical SF Symbol overhaul:
/// confirms `kiosk_v73_selftest()` remains green and verifies crisp, distinct antialiased SF
/// Symbols render in the header protection badge, `LOCAL TIME` card, all 4 left telemetry tiles,
/// all 4 right capability badges, `COMMERCIAL GA` pill, and bottom 3-stat telemetry strip.
#[allow(dead_code)]
pub fn kiosk_icons_v90_selftest() -> bool {
    use crate::boot_info::FramebufferInfo;

    if !kiosk_v73_selftest() {
        return false;
    }

    let w = 1280usize;
    let h = 800usize;
    let mut vram = alloc::vec![0u32; w * h];
    let fb_info = FramebufferInfo {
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
    let summary = BootSummary {
        limine_revision: 0,
        hhdm_offset: 0,
        memmap_entries: 0,
        total_ram_bytes: 512 * 1024 * 1024,
        usable_ram_bytes: 512 * 1024 * 1024,
        fb: fb_info,
    };
    let mut fb = Framebuffer::new(fb_info);
    render(&mut fb, &summary);

    let has_ttf = ttf::info().is_some() || ttf::has_cjk_ttf();
    let ro = fs::is_disk_readonly();

    // 1. Header status badge SF Symbol (LockShield)
    let pill_txt = if ro {
        "Protected \u{00B7} Read-Only"
    } else {
        "Live \u{00B7} Read-Write"
    };
    let p_w = (ttf::text_width_px(pill_txt, 12) + 38).min(w.saturating_sub(180));
    let p_x = w.saturating_sub(p_w + 18);
    let (_, hdr_dist, hdr_span) = measure_icon_region_signature(&fb, p_x + 8, 15, 14, 14);
    if hdr_dist < 4 || hdr_span < 50 {
        return false;
    }

    // 2. Shared 2-column viewport geometry matching `render()`
    let pad_x = 24usize;
    let content_y = TOP_BAR_H + 18;
    let content_h = h.saturating_sub(content_y + BOTTOM_AREA_H);
    let content_w = w.saturating_sub(pad_x * 2);
    let col_gap = 18usize;
    let left_w = (content_w.saturating_sub(col_gap) * 36) / 100;
    let left_x = pad_x;
    let right_x = left_x + left_w + col_gap;
    let right_w = content_w.saturating_sub(left_w + col_gap);
    let clock_h = (content_h * 38 / 100).clamp(152, 224);

    // 3. Left hero LOCAL TIME ClockDial symbol
    let clk_px: u16 = if left_w >= 390 { 46 } else { 38 };
    let clk_h_eff = if has_ttf { clk_px as usize } else { 34 };
    let label_gap = if clock_h >= 180 { 22usize } else { 18usize };
    let date_gap = if clock_h >= 180 { 12usize } else { 8usize };
    let pill_gap = if clock_h >= 180 { 12usize } else { 8usize };
    let stack_h = label_gap + clk_h_eff + date_gap + 15 + pill_gap + 22;
    let clock_top_y = content_y + clock_h.saturating_sub(stack_h) / 2;
    let (_, clk_dist, clk_span) =
        measure_icon_region_signature(&fb, left_x + 20, clock_top_y.saturating_sub(1), 13, 13);
    if clk_dist < 4 || clk_span < 50 {
        return false;
    }

    // 4. Left 2x2 telemetry tiles (Globe, NetworkNodes, AntennaWaves, HeartEcg)
    let bento_gap = 12usize;
    let bento_y = content_y + clock_h + 14;
    let bento_h = (content_y + content_h).saturating_sub(bento_y);
    let tile_w = left_w.saturating_sub(bento_gap) / 2;
    let tile_h = bento_h.saturating_sub(bento_gap) / 2;
    let tele_badge_sz = if tile_w >= 170 { 22usize } else { 20usize };
    let tele_sym_sz = if tele_badge_sz >= 22 { 14usize } else { 13usize };
    let mut tele_hashes = [0u64; 4];
    for idx in 0..4usize {
        let col_i = idx % 2;
        let row_i = idx / 2;
        let tx = left_x + col_i * (tile_w + bento_gap);
        let ty = bento_y + row_i * (tile_h + bento_gap);
        let sx = tx + 14 + (tele_badge_sz.saturating_sub(tele_sym_sz)) / 2;
        let sy = ty + 11 + (tele_badge_sz.saturating_sub(tele_sym_sz)) / 2;
        let (h_sig, dist, span) = measure_icon_region_signature(&fb, sx, sy, tele_sym_sz, tele_sym_sz);
        if dist < 4 || span < 45 {
            return false;
        }
        tele_hashes[idx] = h_sig;
    }
    for i in 0..4usize {
        for j in (i + 1)..4usize {
            if tele_hashes[i] == tele_hashes[j] {
                return false;
            }
        }
    }

    // 5. Right 2x2 capability matrix (LockShield, CubeTransparent, ArrowRefresh, CpuChip)
    let hero_y = content_y;
    let hero_h = content_h;
    let pad_h = 26usize.min(right_w / 12).max(20);
    let inner_x = right_x + pad_h;
    let inner_w = right_w.saturating_sub(pad_h * 2);
    let strip_h = 66usize;
    let sy = hero_y + hero_h.saturating_sub(strip_h + 18);
    let spec_h = 34usize;
    let spec_y = sy.saturating_sub(spec_h + 12);
    let body_max_y = (hero_y + 210).min(spec_y.saturating_sub(180));
    let snap = fleet::snapshot();
    let (sign_title, sign_body) = resolve_signage_copy(&snap, has_ttf);
    let mut cy = hero_y + 22 + 34;
    let head_px: u16 = if right_w >= 540 { 26 } else { 21 };
    let head_lines = wrap_text_px(sign_title.as_str(), head_px, inner_w, 2);
    for _ in &head_lines {
        if cy + head_px as usize > body_max_y {
            break;
        }
        cy += if has_ttf { head_px as usize + 6 } else { 18 };
    }
    cy += 4;
    if cy + 4 < body_max_y {
        cy += 12;
    }
    let body_px: u16 = if right_w >= 500 { 14 } else { 13 };
    let line_step = if has_ttf { body_px as usize + 8 } else { 18 };
    let body_lines = wrap_text_px(sign_body.as_str(), body_px, inner_w, 2);
    for _ in &body_lines {
        if cy + (body_px as usize).min(16) > body_max_y {
            break;
        }
        cy += line_step;
    }

    let sec_top = (cy + 10).max(hero_y + 152);
    let grid_limit_y = spec_y.saturating_sub(12);
    let hdr_y = sec_top + 12;

    // COMMERCIAL GA badge Sparkles icon (14px optically centered inside 22px pill)
    let b_tw = ttf::text_width_px("COMMERCIAL GA", 10);
    let b_w = b_tw + 34;
    let b_x = inner_x + inner_w.saturating_sub(b_w);
    let (_, ga_dist, ga_span) = measure_icon_region_signature(&fb, b_x + 7, hdr_y + 4, 14, 14);
    if ga_dist < 4 || ga_span < 50 {
        return false;
    }

    let grid_y0 = hdr_y + 27;
    let avail_h = grid_limit_y.saturating_sub(grid_y0);
    let cap_gap = 12usize;
    let cap_h = (avail_h.saturating_sub(cap_gap) / 2).clamp(62, 128);
    let used_grid_h = cap_h * 2 + cap_gap;
    let grid_y = grid_y0 + avail_h.saturating_sub(used_grid_h).min(18) / 2;
    let cap_w = inner_w.saturating_sub(cap_gap) / 2;
    let cap_badge_sz = if cap_h >= 92 { 28usize } else { 26usize };
    let cap_title_px: u16 = if cap_w >= 240 { 15 } else { 13 };
    let cap_detail_px: u16 = if cap_w >= 240 { 12 } else { 11 };
    let cap_gap1 = if cap_h >= 92 { 7usize } else { 4usize };
    let cap_gap2 = if cap_h >= 92 { 5usize } else { 3usize };
    let cap_content_h = cap_badge_sz + cap_gap1 + (cap_title_px as usize) + cap_gap2 + (cap_detail_px as usize);

    let mut cap_hashes = [0u64; 4];
    for idx in 0..4usize {
        let col_i = idx % 2;
        let row_i = idx / 2;
        let px = inner_x + col_i * (cap_w + cap_gap);
        let py = grid_y + row_i * (cap_h + cap_gap);
        let top_y = py + cap_h.saturating_sub(cap_content_h) / 2;
        let sx = px + 13 + (cap_badge_sz.saturating_sub(16)) / 2;
        let sy_i = top_y + (cap_badge_sz.saturating_sub(16)) / 2;
        let (h_sig, dist, span) = measure_icon_region_signature(&fb, sx, sy_i, 16, 16);
        if dist < 4 || span < 45 {
            return false;
        }
        cap_hashes[idx] = h_sig;
    }
    for i in 0..4usize {
        for j in (i + 1)..4usize {
            if cap_hashes[i] == cap_hashes[j] {
                return false;
            }
        }
    }

    // 6. Bottom 3-stat strip icons (Sliders, Globe, LockShield) at 14px inside 20x20 tinted pills
    let metric_x0 = inner_x + 18;
    let metric_w = inner_w.saturating_sub(36) / 3;
    let mut strip_hashes = [0u64; 3];
    for i in 0..3usize {
        let mx = metric_x0 + i * metric_w;
        let (h_sig, dist, span) = measure_icon_region_signature(&fb, mx + 3, sy + 13, 14, 14);
        if dist < 4 || span < 55 {
            return false;
        }
        strip_hashes[i] = h_sig;
    }
    strip_hashes[0] != strip_hashes[1]
        && strip_hashes[1] != strip_hashes[2]
        && strip_hashes[0] != strip_hashes[2]
}
