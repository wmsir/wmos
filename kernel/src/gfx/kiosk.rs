use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use crate::arch::{pit, rtc};
use crate::boot_info::BootSummary;
use crate::fs;
use crate::gfx::color::{self, Color};
use crate::gfx::fb::Framebuffer;
use crate::iot::{self, fleet};
use crate::license::{self, ApplianceMode};
use crate::net::{self, httpd};
use crate::sandbox;
use crate::task;

const TOP_BAR_H: usize = 42;
const BOTTOM_BAR_H: usize = 36;

/// Renders the full-screen Kiosk / Digital Signage display into the double-buffered framebuffer.
pub fn render(fb: &mut Framebuffer, summary: &BootSummary) {
    let w = fb.width();
    let h = fb.height();
    if w < 160 || h < 160 {
        return;
    }

    fb.fill_gradient_v(0, 0, w, h, Color::rgb(12, 16, 28), Color::rgb(22, 28, 48));

    let lic = license::info();

    // Top translucent Apple-style obsidian bar
    fb.fill_gradient_v(0, 0, w, TOP_BAR_H, Color::rgb(34, 38, 52), Color::rgb(24, 27, 38));
    fb.fill_rect_alpha(0, TOP_BAR_H, w, 1, Color::rgb(10, 132, 255), 220);

    let title_str = if w >= 600 {
        "WMOS v33.0.0 // APPLE UNIFIED COMMERCIAL OS — VIDEO STREAM, C99 MAKE, WEBPKI & ZERO-TRUST KIOSK"
    } else {
        "WMOS KIOSK v33.0.0"
    };
    fb.draw_str(18, 17, title_str, color::TEXT_PRIMARY, None);

    let ro = fs::is_disk_readonly();
    let (badge_txt, badge_bg) = if ro {
        ("DISK RO", color::TERM_AMBER)
    } else {
        ("DISK RW", color::TERM_GREEN)
    };
    let badge_w = 78usize;
    let badge_x = w.saturating_sub(badge_w + 16);
    fb.fill_rounded_gradient_v(badge_x, 9, badge_w, 24, 12, badge_bg.lighten(16), badge_bg);
    fb.draw_str_centered(badge_x, 17, badge_w, badge_txt, Color::rgb(16, 18, 24), None);

    // Live Clock & Date rounded glass card
    let pad_x = 28usize.min(w / 16);
    let card_w = w.saturating_sub(pad_x * 2);
    let clock_y = TOP_BAR_H + 18;
    let clock_h = 86usize;
    fb.draw_soft_shadow(pad_x, clock_y, card_w, clock_h, 12, 10, 5, 110);
    fb.fill_rounded_rect(pad_x, clock_y, card_w, clock_h, 12, Color::rgb(28, 30, 38));
    fb.draw_rounded_rect_outline_alpha(pad_x, clock_y, card_w, clock_h, 12, color::WHITE, 52);

    let dt = rtc::read();
    let clock_str = format!("{:02}:{:02}:{:02}", dt.hour, dt.minute, dt.second);
    let clock_scale = if w >= 640 { 2 } else { 1 };
    fb.draw_str_scaled(
        pad_x + 22,
        clock_y + 20,
        clock_str.as_str(),
        color::TERM_CYAN,
        None,
        clock_scale,
    );

    let date_str = format!(
        "{:04}-{:02}-{:02} | MODE: {} | LIC: {}",
        dt.year,
        dt.month,
        dt.day,
        lic.mode.as_str(),
        lic.tier.code()
    );
    fb.draw_str(pad_x + 22, clock_y + 58, date_str.as_str(), color::TEXT_MUTED, None);

    let secs = pit::uptime_secs();
    let mode_desc = match lic.mode {
        ApplianceMode::Desktop => "Full GUI",
        ApplianceMode::Nas => "FAT32 NAS",
        ApplianceMode::Router => "Net Router",
        ApplianceMode::ThinClient => "Ring-3 Thin",
        ApplianceMode::Sandbox => "AI Sandbox",
    };
    let res_str = format!(
        "{} | {}x{} | UP {:02}:{:02}:{:02}",
        mode_desc,
        summary.fb.width,
        summary.fb.height,
        secs / 3600,
        (secs % 3600) / 60,
        secs % 60
    );
    let res_w = res_str.len() * 8;
    if card_w > res_w + 220 {
        fb.draw_str(
            pad_x + card_w - res_w - 20,
            clock_y + 38,
            res_str.as_str(),
            color::TEXT_PRIMARY,
            None,
        );
    }

    // Fleet Announcement card
    let fleet_y = clock_y + clock_h + 16;
    let bottom_y = h.saturating_sub(BOTTOM_BAR_H);
    let fleet_h = bottom_y.saturating_sub(fleet_y + 16);
    if fleet_h >= 64 {
        fb.draw_soft_shadow(pad_x, fleet_y, card_w, fleet_h, 12, 10, 5, 110);
        fb.fill_rounded_rect(pad_x, fleet_y, card_w, fleet_h, 12, Color::rgb(20, 22, 30));
        fb.fill_top_rounded_gradient_v(
            pad_x + 1,
            fleet_y + 1,
            card_w.saturating_sub(2),
            32,
            11,
            Color::rgb(42, 46, 58),
            Color::rgb(30, 33, 44),
        );
        fb.fill_rect_alpha(pad_x + 1, fleet_y + 33, card_w.saturating_sub(2), 1, color::WHITE, 28);
        fb.draw_rounded_rect_outline_alpha(pad_x, fleet_y, card_w, fleet_h, 12, color::WHITE, 52);
        fb.draw_str(pad_x + 16, fleet_y + 13, "FLEET SIGNAGE", Color::rgb(64, 156, 255), None);

        let snap = fleet::snapshot();
        let sync_info = format!(
            "Syncs: {} | Last: {}s",
            snap.sync_count, snap.last_sync_secs
        );
        let sw = sync_info.len() * 8;
        if card_w > sw + 160 {
            fb.draw_str(
                pad_x + card_w - sw - 14,
                fleet_y + 12,
                sync_info.as_str(),
                color::TEXT_MUTED,
                None,
            );
        }

        let inner_x = pad_x + 20;
        let inner_w = card_w.saturating_sub(40);
        let mut cy = fleet_y + 48;
        let max_y = fleet_y + fleet_h.saturating_sub(12);

        let title_scale = if w >= 780 && snap.title.len() * 16 <= inner_w {
            2
        } else {
            1
        };
        let max_title_chars = inner_w / (8 * title_scale);
        let clipped_title: String = snap.title.chars().take(max_title_chars).collect();
        fb.draw_str_scaled(
            inner_x,
            cy,
            clipped_title.as_str(),
            color::TERM_GREEN,
            None,
            title_scale,
        );
        cy += 8 * title_scale + 16;

        let max_cols = inner_w / 8;
        if max_cols > 0 {
            let mut wrapped: Vec<String> = Vec::new();
            for raw_line in snap.body.lines() {
                if raw_line.is_empty() {
                    wrapped.push(String::new());
                    continue;
                }
                let mut cur = String::new();
                for ch_val in raw_line.chars() {
                    if cur.len() >= max_cols {
                        wrapped.push(cur);
                        cur = String::new();
                    }
                    cur.push(ch_val);
                }
                wrapped.push(cur);
            }
            for line in &wrapped {
                if cy + 8 > max_y {
                    break;
                }
                fb.draw_str(inner_x, cy, line.as_str(), color::TEXT_PRIMARY, None);
                cy += 18;
            }
        }
    }

    // Bottom status bar
    fb.fill_rect(0, bottom_y, w, BOTTOM_BAR_H, color::TASKBAR_BG);
    fb.draw_hline(0, bottom_y, w, color::TASKBAR_BORDER);

    let net_str = if net::is_up() {
        let cfg = net::config();
        format!("{}.{}.{}.{}", cfg.ip[0], cfg.ip[1], cfg.ip[2], cfg.ip[3])
    } else {
        String::from("OFFLINE")
    };
    let wdt = task::wdt_stats();
    let wdt_str = if wdt.healthy { "OK" } else { "WARN" };
    let dev_cnt = iot::list().len();
    let snap_cnt = sandbox::snap_list().len();
    let aud_cnt = sandbox::audit_log().len();

    let status = format!(
        "NET {} | HTTP :{} ({}) | SB {}/{} | WDT {} | IOT {} | ESC",
        net_str,
        httpd::HTTP_PORT,
        httpd::request_count(),
        snap_cnt,
        aud_cnt,
        wdt_str,
        dev_cnt
    );
    let max_status_chars = w.saturating_sub(24) / 8;
    let clipped_status: String = status.chars().take(max_status_chars).collect();
    fb.draw_str(12, bottom_y + 14, clipped_status.as_str(), color::TERM_CYAN, None);
}
