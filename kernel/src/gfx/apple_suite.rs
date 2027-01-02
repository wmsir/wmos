//! Wave 1 (`v92.0.0`) Apple Daily-Driver Suite: Mail, Contacts, Weather, and Maps.
//!
//! Pure-integer `#![no_std]` Apple Liquid Glass Unified Workspace Window hosting four
//! deeply interactive desktop apps with zero floating-point arithmetic:
//! 1. WMOS Mail (`office_suite::MailBox` + RFC 5322 `.mbox` persistence).
//! 2. WMOS Contacts (persistent vCard 3.0 `/disk/contacts.vcf` + Mail/Chat cross-links).
//! 3. WMOS Weather (pure-integer sky gradients, SDF weather icons, thermal range bars, `drivers::location`).
//! 4. WMOS Maps (pure-integer clipped vector tile map, POIs, pulsing location dot, A->B routing).
#![allow(dead_code)]

use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use crate::arch::rtc;
use crate::boot_info::FramebufferInfo;
use crate::drivers::keyboard::KeyEvent;
use crate::drivers::location::{self, LocationFix, LocationSource};
use crate::fs;
use crate::gfx::color::{self, Color, Theme, ThemePalette};
use crate::gfx::fb::Framebuffer;
use crate::gfx::office_suite::{self, MailBox, MailFolder, MailMessage};
use crate::gfx::{icons, ttf};
use crate::serial_println;

const MAIL_DISK_PATH: &str = "/disk/mail.mbox";
const MAIL_RAM_PATH: &str = "/home/wmos/mail.mbox";
const CONTACTS_DISK_PATH: &str = "/disk/contacts.vcf";
const CONTACTS_RAM_PATH: &str = "/home/wmos/contacts.vcf";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AppleSuiteTab {
    Mail,
    Contacts,
    Weather,
    Maps,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AppleSuiteAction {
    None,
    Redraw,
    Close,
    Toast(String, String),
    OpenChat(String),
}

// ============================================================================
// Pure-Integer Geometry, Math, Clipping, Color & Persistence Helpers
// ============================================================================

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Rect {
    x: usize,
    y: usize,
    w: usize,
    h: usize,
}

impl Rect {
    const fn new(x: usize, y: usize, w: usize, h: usize) -> Self {
        Self { x, y, w, h }
    }

    #[inline]
    const fn contains(self, px: usize, py: usize) -> bool {
        px >= self.x
            && px < self.x.saturating_add(self.w)
            && py >= self.y
            && py < self.y.saturating_add(self.h)
    }

    #[inline]
    const fn right(self) -> usize {
        self.x.saturating_add(self.w)
    }

    #[inline]
    const fn bottom(self) -> usize {
        self.y.saturating_add(self.h)
    }
}

#[derive(Clone, Copy)]
struct WindowGeom {
    win: Rect,
    header_h: usize,
    body: Rect,
    seg_rect: Rect,
    close_cx: usize,
    close_cy: usize,
}

fn compute_window_geom(screen_w: usize, screen_h: usize) -> WindowGeom {
    let w = screen_w.saturating_sub(24).min(780).max(520.min(screen_w));
    let h = screen_h.saturating_sub(24).min(520).max(380.min(screen_h));
    let x = screen_w.saturating_sub(w) / 2;
    let y = screen_h.saturating_sub(h) / 2;
    let header_h = 50usize;
    let seg_w = w.saturating_sub(190).min(544).max(320.min(w.saturating_sub(90)));
    let seg_x = x + (w.saturating_sub(seg_w)) / 2 + 12;
    let seg_y = y + 9;
    let seg_h = 32usize;
    WindowGeom {
        win: Rect::new(x, y, w, h),
        header_h,
        body: Rect::new(x, y + header_h, w, h.saturating_sub(header_h)),
        seg_rect: Rect::new(seg_x, seg_y, seg_w, seg_h),
        close_cx: x + 20,
        close_cy: y + 25,
    }
}

#[derive(Clone, Copy)]
struct SuiteColors {
    dark: bool,
    glass_tint: Color,
    glass_alpha: u8,
    header_tint: Color,
    sidebar_tint: Color,
    card_bg: Color,
    card_alt: Color,
    input_bg: Color,
    border: Color,
    divider: Color,
    text: Color,
    muted: Color,
    accent: Color,
    accent_soft: Color,
    danger: Color,
    success: Color,
    amber: Color,
    pill_bg: Color,
    pill_active: Color,
}

impl SuiteColors {
    fn from_palette(pal: ThemePalette) -> Self {
        let luma = pal.win_bg.r as u16 + pal.win_bg.g as u16 + pal.win_bg.b as u16;
        let dark = luma < 384;
        if dark {
            Self {
                dark: true,
                glass_tint: Color::rgb(26, 28, 36),
                glass_alpha: 218,
                header_tint: Color::rgb(38, 42, 54),
                sidebar_tint: Color::rgb(22, 24, 32),
                card_bg: Color::rgb(38, 41, 52),
                card_alt: Color::rgb(46, 50, 62),
                input_bg: Color::rgb(24, 26, 34),
                border: Color::rgb(96, 102, 118),
                divider: Color::rgb(64, 68, 82),
                text: Color::rgb(245, 246, 250),
                muted: Color::rgb(156, 162, 176),
                accent: pal.accent,
                accent_soft: Color::rgb(32, 72, 128),
                danger: Color::rgb(255, 69, 58),
                success: Color::rgb(48, 209, 88),
                amber: Color::rgb(255, 179, 64),
                pill_bg: Color::rgb(48, 52, 66),
                pill_active: Color::rgb(68, 74, 92),
            }
        } else {
            Self {
                dark: false,
                glass_tint: Color::rgb(246, 248, 252),
                glass_alpha: 224,
                header_tint: Color::rgb(236, 240, 248),
                sidebar_tint: Color::rgb(234, 238, 246),
                card_bg: Color::rgb(255, 255, 255),
                card_alt: Color::rgb(241, 244, 250),
                input_bg: Color::rgb(255, 255, 255),
                border: Color::rgb(184, 192, 208),
                divider: Color::rgb(208, 214, 224),
                text: Color::rgb(24, 26, 32),
                muted: Color::rgb(104, 112, 128),
                accent: pal.accent,
                accent_soft: Color::rgb(212, 230, 255),
                danger: Color::rgb(224, 52, 44),
                success: Color::rgb(34, 178, 76),
                amber: Color::rgb(224, 140, 16),
                pill_bg: Color::rgb(224, 229, 238),
                pill_active: Color::rgb(255, 255, 255),
            }
        }
    }
}

/// Quarter-wave sine table scaled by 1024 for `0..=90` degrees (`step = 5` deg, 19 entries).
const SIN_5DEG_Q10: [i32; 19] = [
    0, 89, 178, 265, 350, 433, 512, 587, 658, 724, 784, 839, 887, 928, 962, 989, 1008, 1020, 1024,
];

/// Pure-integer sine in Q10 (`[-1024, 1024]`) for angle in degrees.
fn sin_deg_q10(deg: i32) -> i32 {
    let mut d = deg % 360;
    if d < 0 {
        d += 360;
    }
    let (sign, q) = if d <= 90 {
        (1, d)
    } else if d <= 180 {
        (1, 180 - d)
    } else if d <= 270 {
        (-1, d - 180)
    } else {
        (-1, 360 - d)
    };
    let idx = (q / 5) as usize;
    let rem = q % 5;
    let val = if idx >= 18 {
        1024
    } else {
        let a = SIN_5DEG_Q10[idx];
        let b = SIN_5DEG_Q10[idx + 1];
        a + ((b - a) * rem) / 5
    };
    sign * val
}

/// Pure-integer `(sin, cos)` in Q10 (`[-1024, 1024]`) where `0 deg` points North (`dx=0, dy=-1024`).
#[inline]
fn compass_vec_q10(bearing_deg: i32) -> (i32, i32) {
    (sin_deg_q10(bearing_deg), -sin_deg_q10(bearing_deg + 90))
}

/// Formats micro-degree coordinates (e.g. `37_334_600` -> `"37.33N"`) using pure integer math.
fn format_coord_e6(val_e6: i32, pos_ch: char, neg_ch: char) -> String {
    let hemi = if val_e6 < 0 { neg_ch } else { pos_ch };
    let abs_e6 = (val_e6 as i64).unsigned_abs();
    let whole = abs_e6 / 1_000_000;
    let hundredths = (abs_e6 % 1_000_000) / 10_000;
    format!("{}.{:02}{}", whole, hundredths, hemi)
}

fn contains_ci(haystack: &str, needle: &str) -> bool {
    let q = needle.trim();
    if q.is_empty() {
        return true;
    }
    let h = haystack.as_bytes();
    let n = q.as_bytes();
    if n.len() > h.len() {
        return false;
    }
    for win in h.windows(n.len()) {
        if win
            .iter()
            .zip(n.iter())
            .all(|(&a, &b)| a.to_ascii_lowercase() == b.to_ascii_lowercase())
        {
            return true;
        }
    }
    false
}

fn push_editable_key(buf: &mut String, ev: KeyEvent, max_len: usize, allow_newline: bool) -> bool {
    match ev {
        KeyEvent::Char(b) => {
            if b >= 0x20 && b <= 0x7E && buf.len() < max_len {
                buf.push(b as char);
                true
            } else {
                false
            }
        }
        KeyEvent::Backspace => buf.pop().is_some(),
        KeyEvent::Enter if allow_newline => {
            if buf.len() < max_len {
                buf.push('\n');
                true
            } else {
                false
            }
        }
        _ => false,
    }
}

fn wrap_text_lines(text: &str, max_px: usize, px_size: u16) -> Vec<String> {
    let mut lines = Vec::new();
    let eff_w = max_px.max(48);
    let approx_ascii_w = ((px_size as usize) * 6 / 10).max(6);
    let approx_cjk_w = (px_size as usize).max(10);

    for raw_line in text.split('\n') {
        if raw_line.is_empty() {
            lines.push(String::new());
            continue;
        }
        let mut cur = String::new();
        let mut cur_w = 0usize;
        for ch in raw_line.chars() {
            let cw = if (ch as u32) > 0x7E {
                approx_cjk_w
            } else {
                approx_ascii_w
            };
            if cur_w + cw > eff_w && !cur.is_empty() {
                lines.push(cur);
                cur = String::new();
                cur_w = 0;
            }
            cur.push(ch);
            cur_w += cw;
        }
        lines.push(cur);
    }
    if lines.is_empty() {
        lines.push(String::new());
    }
    lines
}

fn persist_read(disk_path: &str, ram_path: &str) -> Option<String> {
    if let Some(s) = fs::read_to_string(disk_path) {
        if !s.is_empty() {
            return Some(s);
        }
    }
    fs::read_to_string(ram_path)
}

fn persist_write(disk_path: &str, ram_path: &str, bytes: &[u8]) -> &'static str {
    if fs::is_disk_mounted() && !fs::is_disk_readonly() {
        if fs::write(disk_path, bytes).is_ok() {
            return "/disk";
        }
    }
    let _ = fs::write(ram_path, bytes);
    "RAMFS"
}

fn draw_button_pill(
    fb: &mut Framebuffer,
    r: Rect,
    label: &str,
    bg: Color,
    fg: Color,
    border: Option<Color>,
    px_size: u16,
) {
    let radius = (r.h / 2).min(9);
    fb.fill_rounded_rect_alpha(r.x, r.y, r.w, r.h, radius, bg, 236);
    if let Some(bc) = border {
        fb.draw_rounded_rect_outline_alpha(r.x, r.y, r.w, r.h, radius, bc, 140);
    }
    let tw = ttf::text_width_px(label, px_size).min(r.w.saturating_sub(8));
    let tx = r.x + r.w.saturating_sub(tw) / 2;
    let ty = r.y + r.h.saturating_sub(px_size as usize) / 2;
    ttf::draw_str(fb, tx, ty, label, px_size, fg, r.w.saturating_sub(6));
}

fn draw_text_input(
    fb: &mut Framebuffer,
    r: Rect,
    value: &str,
    placeholder: &str,
    focused: bool,
    blink_on: bool,
    sc: SuiteColors,
    px_size: u16,
) {
    fb.fill_rounded_rect_alpha(r.x, r.y, r.w, r.h, 7, sc.input_bg, 236);
    fb.draw_rounded_rect_outline_alpha(
        r.x,
        r.y,
        r.w,
        r.h,
        7,
        if focused { sc.accent } else { sc.border },
        if focused { 220 } else { 120 },
    );
    if focused {
        fb.draw_focus_ring_aa(r.x, r.y, r.w, r.h, 7, sc.accent);
    }
    let tx = r.x + 8;
    let ty = r.y + r.h.saturating_sub(px_size as usize) / 2;
    let max_w = r.w.saturating_sub(16);
    if value.is_empty() && !focused {
        ttf::draw_str(fb, tx, ty, placeholder, px_size, sc.muted, max_w);
    } else {
        let shown = if focused && blink_on {
            format!("{}|", value)
        } else {
            String::from(value)
        };
        ttf::draw_str(fb, tx, ty, &shown, px_size, sc.text, max_w);
    }
}

/// Exact pure-integer Cohen-Sutherland / Liang-Barsky clip of segment `(x0, y0)-(x1, y1)` against
/// rectangle `[rx0, rx1] x [ry0, ry1]`.
fn clip_segment_rect(
    mut x0: i64,
    mut y0: i64,
    mut x1: i64,
    mut y1: i64,
    rx0: i64,
    ry0: i64,
    rx1: i64,
    ry1: i64,
) -> Option<(i64, i64, i64, i64)> {
    let outcode = |x: i64, y: i64| -> u8 {
        let mut c = 0u8;
        if x < rx0 {
            c |= 1;
        } else if x > rx1 {
            c |= 2;
        }
        if y < ry0 {
            c |= 4;
        } else if y > ry1 {
            c |= 8;
        }
        c
    };

    let mut c0 = outcode(x0, y0);
    let mut c1 = outcode(x1, y1);
    for _ in 0..8 {
        if (c0 | c1) == 0 {
            return Some((x0, y0, x1, y1));
        }
        if (c0 & c1) != 0 {
            return None;
        }
        let out = if c0 != 0 { c0 } else { c1 };
        let dx = x1 - x0;
        let dy = y1 - y0;
        let (nx, ny) = if (out & 8) != 0 && dy != 0 {
            (x0 + dx * (ry1 - y0) / dy, ry1)
        } else if (out & 4) != 0 && dy != 0 {
            (x0 + dx * (ry0 - y0) / dy, ry0)
        } else if (out & 2) != 0 && dx != 0 {
            (rx1, y0 + dy * (rx1 - x0) / dx)
        } else if (out & 1) != 0 && dx != 0 {
            (rx0, y0 + dy * (rx0 - x0) / dx)
        } else {
            return None;
        };
        if out == c0 {
            x0 = nx;
            y0 = ny;
            c0 = outcode(x0, y0);
        } else {
            x1 = nx;
            y1 = ny;
            c1 = outcode(x1, y1);
        }
    }
    if (c0 | c1) == 0 {
        Some((x0, y0, x1, y1))
    } else {
        None
    }
}

/// Pure-integer scanline polygon fill strictly clipped to `clip`.
fn fill_polygon_clipped(fb: &mut Framebuffer, pts: &[(i64, i64)], clip: Rect, color: Color, alpha: u8) {
    if pts.len() < 3 || clip.w == 0 || clip.h == 0 || alpha == 0 {
        return;
    }
    let rx0 = clip.x as i64;
    let ry0 = clip.y as i64;
    let rx1 = clip.right().saturating_sub(1) as i64;
    let ry1 = clip.bottom().saturating_sub(1) as i64;

    let mut min_y = ry1;
    let mut max_y = ry0;
    for &(_, py) in pts {
        if py < min_y {
            min_y = py;
        }
        if py > max_y {
            max_y = py;
        }
    }
    let y_start = min_y.max(ry0);
    let y_end = max_y.min(ry1);
    if y_start > y_end {
        return;
    }

    let mut xs: Vec<i64> = Vec::with_capacity(pts.len());
    let n = pts.len();
    for y in y_start..=y_end {
        xs.clear();
        for i in 0..n {
            let (ax, ay) = pts[i];
            let (bx, by) = pts[(i + 1) % n];
            if (ay <= y && by > y) || (by <= y && ay > y) {
                let ix = ax + ((y - ay) * (bx - ax)) / (by - ay);
                xs.push(ix);
            }
        }
        xs.sort_unstable();
        let mut idx = 0usize;
        while idx + 1 < xs.len() {
            let sx0 = xs[idx].max(rx0);
            let sx1 = xs[idx + 1].min(rx1);
            if sx0 <= sx1 {
                let span_w = (sx1 - sx0 + 1) as usize;
                if alpha == 255 {
                    fb.fill_rect(sx0 as usize, y as usize, span_w, 1, color);
                } else {
                    fb.fill_rect_alpha(sx0 as usize, y as usize, span_w, 1, color, alpha);
                }
            }
            idx += 2;
        }
    }
}

/// Draws a colorful gradient circular monogram avatar at `(cx, cy)` with radius `r`.
fn draw_monogram_avatar(
    fb: &mut Framebuffer,
    cx: usize,
    cy: usize,
    r: usize,
    name: &str,
    palette_idx: u8,
) {
    const GRADS: [(Color, Color); 6] = [
        (Color::rgb(64, 168, 255), Color::rgb(18, 92, 224)),
        (Color::rgb(191, 90, 242), Color::rgb(122, 48, 204)),
        (Color::rgb(48, 209, 128), Color::rgb(16, 138, 86)),
        (Color::rgb(255, 159, 42), Color::rgb(224, 78, 36)),
        (Color::rgb(255, 92, 138), Color::rgb(204, 38, 92)),
        (Color::rgb(52, 199, 214), Color::rgb(22, 118, 168)),
    ];
    let (top_c, bot_c) = GRADS[(palette_idx as usize) % GRADS.len()];
    fb.draw_circle_radial_aa(
        (cx as isize) * 2,
        (cy as isize) * 2,
        (r as isize) * 2,
        top_c,
        bot_c,
        255,
    );
    fb.draw_ring_aa(
        (cx as isize) * 2,
        (cy as isize) * 2,
        (r as isize) * 2,
        ((r.saturating_sub(1)) as isize) * 2,
        Color::rgb(255, 255, 255),
        70,
    );

    let mut initials = String::new();
    for word in name.split_whitespace().take(2) {
        if let Some(ch) = word.chars().next() {
            if ch.is_ascii_alphabetic() {
                initials.push(ch.to_ascii_uppercase());
            } else {
                initials.push(ch);
            }
        }
    }
    if initials.is_empty() {
        initials.push('?');
    }
    let px = ((r * 95) / 100).clamp(11, 24) as u16;
    let tw = ttf::text_width_px(&initials, px);
    let tx = cx.saturating_sub(tw / 2);
    let ty = cy.saturating_sub((px as usize) / 2);
    ttf::draw_str(fb, tx, ty, &initials, px, Color::rgb(255, 255, 255), r * 2);
}

fn name_color_hash(name: &str) -> u8 {
    let mut h = 0u32;
    for b in name.bytes() {
        h = h.wrapping_mul(31).wrapping_add(b as u32);
    }
    (h % 6) as u8
}

// ============================================================================
// 1. WMOS Mail — office_suite::MailBox + RFC 5322 + .mbox Persistence
// ============================================================================

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MailViewFolder {
    Inbox,
    Sent,
    Drafts,
    Vip,
    Trash,
}

impl MailViewFolder {
    const ALL: [MailViewFolder; 5] = [
        MailViewFolder::Inbox,
        MailViewFolder::Sent,
        MailViewFolder::Drafts,
        MailViewFolder::Vip,
        MailViewFolder::Trash,
    ];

    const fn label(self) -> &'static str {
        match self {
            Self::Inbox => "收件箱 Inbox",
            Self::Sent => "已发送 Sent",
            Self::Drafts => "草稿箱 Drafts",
            Self::Vip => "星标 VIP",
            Self::Trash => "废纸篓 Trash",
        }
    }

    const fn wire_tag(self) -> &'static str {
        match self {
            Self::Inbox => "Inbox",
            Self::Sent => "Sent",
            Self::Drafts => "Drafts",
            Self::Vip => "Inbox",
            Self::Trash => "Trash",
        }
    }
}

#[derive(Clone, Debug, Default)]
struct MailMeta {
    vip: bool,
    is_draft: bool,
    attachment: Option<String>,
}

#[derive(Clone, Debug, Default)]
struct MailComposeState {
    active: bool,
    focus: u8, // 0=To, 1=Subject, 2=Body
    to: String,
    subject: String,
    body: String,
    attachment: Option<String>,
    in_reply_to: Option<String>,
}

struct MailState {
    mailbox: MailBox,
    meta: BTreeMap<u64, MailMeta>,
    folder: MailViewFolder,
    selected_uid: Option<u64>,
    list_scroll: usize,
    body_scroll: usize,
    compose: MailComposeState,
    next_msg_seq: u64,
    loaded: bool,
    persist_enabled: bool,
    storage_label: &'static str,
}

impl MailState {
    fn new() -> Self {
        Self {
            mailbox: MailBox::new(),
            meta: BTreeMap::new(),
            folder: MailViewFolder::Inbox,
            selected_uid: None,
            list_scroll: 0,
            body_scroll: 0,
            compose: MailComposeState::default(),
            next_msg_seq: 200,
            loaded: false,
            persist_enabled: true,
            storage_label: "RAMFS",
        }
    }

    fn ensure_loaded(&mut self) {
        if self.loaded {
            return;
        }
        self.loaded = true;
        if let Some(raw_mbox) = persist_read(MAIL_DISK_PATH, MAIL_RAM_PATH) {
            if self.load_from_mbox(&raw_mbox) > 0 {
                self.storage_label = if fs::is_disk_mounted() { "/disk" } else { "RAMFS" };
                self.select_first_in_folder();
                return;
            }
        }
        self.seed_default_emails();
        self.save_mbox();
        self.select_first_in_folder();
    }

    fn seed_default_emails(&mut self) {
        self.mailbox = MailBox::new();
        self.meta.clear();

        let seed1 = "From: WMOS Design Team <design@wmos.dev>\r\n\
To: User <user@wmos.dev>\r\n\
Subject: Welcome to WMOS v74 Liquid Glass Suite\r\n\
Date: 09:41\r\n\
Message-ID: <wmos-welcome-001@wmos.dev>\r\n\
\r\n\
Welcome to the WMOS v74 Apple Daily-Driver Suite!\n\
\n\
Explore four native pure-integer apps right inside this floating Liquid Glass workspace:\n\
- Mail: RFC 5322 messaging with folders, replies, attachments & .mbox persistence.\n\
- Contacts: Persistent vCard 3.0 directory with instant Mail & Chat links.\n\
- Weather: Live CoreLocation sync, hourly strip, 7-day range bars & bento metrics.\n\
- Maps: Interactive clipped vector tiles, POIs, blue dot & A-to-B directions.";
        if let Ok(uid) = self.mailbox.ingest_raw(MailFolder::Inbox, seed1) {
            self.meta.insert(
                uid,
                MailMeta {
                    vip: true,
                    is_draft: false,
                    attachment: Some(String::from("/home/wmos/Documents/WMOS_v74_Notes.pdf")),
                },
            );
        }

        let seed2 = "From: System Telemetry <system@wmos.dev>\r\n\
To: User <user@wmos.dev>\r\n\
Subject: CoreLocation & Hardware Health Ready\r\n\
Date: 08:15\r\n\
Message-ID: <wmos-sys-002@wmos.dev>\r\n\
\r\n\
Kernel CoreLocation services initialized cleanly.\n\
NMEA-0183 GGA parsing, Q14 equirectangular distance math, and FAT32/RAMFS VFS sync are online.\n\
Switch to Weather or Maps to inspect live coordinate telemetry.";
        if let Ok(uid) = self.mailbox.ingest_raw(MailFolder::Inbox, seed2) {
            self.meta.insert(uid, MailMeta::default());
        }

        let seed3 = "From: Craig Federighi <craig@apple.example>\r\n\
To: User <user@wmos.dev>\r\n\
Subject: Spatial Clarity & Zero-Float Typography Review\r\n\
Date: Yesterday\r\n\
Message-ID: <wmos-design-003@apple.example>\r\n\
\r\n\
Great work on the 4x4 supersampled SDF corners and pure-integer Bezier TrueType rasterizer.\n\
The Liquid Glass focus rings and translucent panels look crisp across Dark and Light themes.";
        if let Ok(uid) = self.mailbox.ingest_raw(MailFolder::Inbox, seed3) {
            let _ = self.mailbox.mark_read(uid, true);
            self.meta.insert(
                uid,
                MailMeta {
                    vip: true,
                    is_draft: false,
                    attachment: Some(String::from("liquid_glass_spec.png")),
                },
            );
        }

        let seed4 = "From: User <user@wmos.dev>\r\n\
To: Lin Wei <lin.wei@wmos.dev>\r\n\
Subject: Re: v74 Wave 1 Build Checklist\r\n\
Date: Yesterday\r\n\
Message-ID: <wmos-sent-004@wmos.dev>\r\n\
In-Reply-To: <wmos-welcome-001@wmos.dev>\r\n\
\r\n\
Hi Lin,\n\
Mail, Contacts, Weather, and Maps are compiling cleanly on stable no_std with zero floats.\n\
Ready for final QEMU verification.";
        if let Ok(uid) = self.mailbox.ingest_raw(MailFolder::Sent, seed4) {
            let _ = self.mailbox.mark_read(uid, true);
            self.meta.insert(uid, MailMeta::default());
        }

        let seed5 = "From: User <user@wmos.dev>\r\n\
To: Team <team@wmos.dev>\r\n\
Subject: Release Notes Draft (v92.0.0)\r\n\
Date: Draft\r\n\
Message-ID: <wmos-draft-005@wmos.dev>\r\n\
\r\n\
Draft summary:\n\
1. Unified Mail/Contacts/Weather/Maps Liquid Glass suite.\n\
2. Full vCard 3.0 and RFC 5322 mbox persistence.";
        if let Ok(uid) = self.mailbox.ingest_raw(MailFolder::Archive, seed5) {
            let _ = self.mailbox.mark_read(uid, true);
            self.meta.insert(
                uid,
                MailMeta {
                    vip: false,
                    is_draft: true,
                    attachment: None,
                },
            );
        }
    }

    fn all_messages(&self) -> Vec<&MailMessage> {
        let mut all = Vec::new();
        for f in [
            MailFolder::Inbox,
            MailFolder::Sent,
            MailFolder::Archive,
            MailFolder::Trash,
        ] {
            all.extend(self.mailbox.list_folder(f));
        }
        all.sort_by_key(|m| m.uid);
        all
    }

    fn visible_messages(&self, folder: MailViewFolder) -> Vec<&MailMessage> {
        let mut list: Vec<&MailMessage> = match folder {
            MailViewFolder::Inbox => self.mailbox.list_folder(MailFolder::Inbox),
            MailViewFolder::Sent => self.mailbox.list_folder(MailFolder::Sent),
            MailViewFolder::Drafts => self
                .mailbox
                .list_folder(MailFolder::Archive)
                .into_iter()
                .filter(|m| self.meta.get(&m.uid).map_or(true, |mt| mt.is_draft))
                .collect(),
            MailViewFolder::Vip => self
                .all_messages()
                .into_iter()
                .filter(|m| {
                    m.folder != MailFolder::Trash
                        && self.meta.get(&m.uid).map_or(false, |mt| mt.vip)
                })
                .collect(),
            MailViewFolder::Trash => self.mailbox.list_folder(MailFolder::Trash),
        };
        list.sort_by(|a, b| b.uid.cmp(&a.uid));
        list
    }

    fn unread_in_view(&self, folder: MailViewFolder) -> usize {
        self.visible_messages(folder)
            .into_iter()
            .filter(|m| !m.read)
            .count()
    }

    fn select_first_in_folder(&mut self) {
        let list = self.visible_messages(self.folder);
        self.selected_uid = list.first().map(|m| m.uid);
        self.body_scroll = 0;
    }

    fn serialize_mbox(&self) -> String {
        let mut out = String::new();
        for msg in self.all_messages() {
            let meta = self.meta.get(&msg.uid).cloned().unwrap_or_default();
            let folder_tag = if msg.folder == MailFolder::Archive && meta.is_draft {
                "Drafts"
            } else {
                match msg.folder {
                    MailFolder::Inbox => "Inbox",
                    MailFolder::Sent => "Sent",
                    MailFolder::Archive => "Archive",
                    MailFolder::Trash => "Trash",
                }
            };
            let envelope_from = extract_email_addr(&msg.from);
            out.push_str(&format!(
                "From {} {}\r\n",
                if envelope_from.is_empty() {
                    "user@wmos.dev"
                } else {
                    envelope_from
                },
                if msg.date.is_empty() {
                    "09:41"
                } else {
                    msg.date.as_str()
                }
            ));
            out.push_str(&format!("From: {}\r\n", msg.from));
            out.push_str(&format!("To: {}\r\n", msg.to));
            out.push_str(&format!("Subject: {}\r\n", msg.subject));
            out.push_str(&format!("Date: {}\r\n", msg.date));
            if !msg.message_id.is_empty() {
                out.push_str(&format!("Message-ID: {}\r\n", msg.message_id));
            }
            if let Some(ref irt) = msg.in_reply_to {
                out.push_str(&format!("In-Reply-To: {}\r\n", irt));
            }
            out.push_str(&format!("X-WMOS-Folder: {}\r\n", folder_tag));
            out.push_str(&format!("X-WMOS-Read: {}\r\n", if msg.read { "1" } else { "0" }));
            if meta.vip {
                out.push_str("X-WMOS-VIP: 1\r\n");
            }
            if let Some(ref att) = meta.attachment {
                out.push_str(&format!("X-WMOS-Attachment: {}\r\n", att));
            }
            out.push_str("\r\n");
            for line in msg.body.split('\n') {
                if line.starts_with("From ") {
                    out.push('>');
                }
                out.push_str(line);
                out.push_str("\r\n");
            }
            out.push_str("\r\n");
        }
        out
    }

    fn load_from_mbox(&mut self, raw: &str) -> usize {
        self.mailbox = MailBox::new();
        self.meta.clear();
        let mut chunks: Vec<String> = Vec::new();
        let mut cur = String::new();
        for line in raw.split('\n') {
            let clean = line.trim_end_matches('\r');
            if clean.starts_with("From ") && clean.len() > 5 {
                if !cur.trim().is_empty() {
                    chunks.push(cur);
                    cur = String::new();
                }
                continue;
            }
            if !cur.is_empty() {
                cur.push_str("\r\n");
            }
            if let Some(unescaped) = clean.strip_prefix(">From ") {
                cur.push_str("From ");
                cur.push_str(unescaped);
            } else {
                cur.push_str(clean);
            }
        }
        if !cur.trim().is_empty() {
            chunks.push(cur);
        }

        let mut loaded = 0usize;
        for chunk in chunks {
            let trimmed = chunk.trim_end_matches(['\r', '\n']);
            if trimmed.is_empty() {
                continue;
            }
            // Extract X-WMOS-* metadata headers before passing standard RFC 5322 block to office_suite
            let mut folder = MailFolder::Inbox;
            let mut is_read = false;
            let mut meta = MailMeta::default();
            for line in trimmed.split('\n') {
                let l = line.trim_end_matches('\r');
                if l.is_empty() {
                    break;
                }
                if let Some((k, v)) = l.split_once(':') {
                    let key = k.trim().to_ascii_lowercase();
                    let val = v.trim();
                    match key.as_str() {
                        "x-wmos-folder" => match val {
                            "Sent" => folder = MailFolder::Sent,
                            "Drafts" => {
                                folder = MailFolder::Archive;
                                meta.is_draft = true;
                            }
                            "Archive" => folder = MailFolder::Archive,
                            "Trash" => folder = MailFolder::Trash,
                            _ => folder = MailFolder::Inbox,
                        },
                        "x-wmos-read" => is_read = val == "1" || val.eq_ignore_ascii_case("true"),
                        "x-wmos-vip" => meta.vip = val == "1" || val.eq_ignore_ascii_case("true"),
                        "x-wmos-attachment" if !val.is_empty() => {
                            meta.attachment = Some(String::from(val));
                        }
                        _ => {}
                    }
                }
            }
            if let Ok(mut parsed) = office_suite::parse_rfc5322(trimmed) {
                parsed.read = is_read;
                let uid = self.mailbox.add_message(folder, parsed);
                self.meta.insert(uid, meta);
                loaded += 1;
            }
        }
        loaded
    }

    fn save_mbox(&mut self) {
        if !self.persist_enabled {
            return;
        }
        let data = self.serialize_mbox();
        self.storage_label = persist_write(MAIL_DISK_PATH, MAIL_RAM_PATH, data.as_bytes());
    }

    fn open_compose(&mut self, to: &str, subject: &str, body: &str, attachment: Option<&str>, reply_to: Option<String>) {
        self.compose = MailComposeState {
            active: true,
            focus: if to.is_empty() { 0 } else if subject.is_empty() { 1 } else { 2 },
            to: String::from(to),
            subject: String::from(subject),
            body: String::from(body),
            attachment: attachment.map(String::from),
            in_reply_to: reply_to,
        };
    }

    fn commit_compose(&mut self, as_draft: bool) -> Result<(u64, String), &'static str> {
        let to = self.compose.to.trim();
        let subj = self.compose.subject.trim();
        if !as_draft && to.is_empty() {
            return Err("Recipient (To) is required");
        }
        let final_to = if to.is_empty() { "draft@wmos.dev" } else { to };
        let final_subj = if subj.is_empty() { "(No Subject)" } else { subj };

        let dt = rtc::read();
        let date_str = if as_draft {
            String::from("Draft")
        } else {
            format!("{:02}:{:02}", dt.hour % 24, dt.minute % 60)
        };
        self.next_msg_seq = self.next_msg_seq.saturating_add(1);
        let msg_id = format!("<wmos-msg-{}@wmos.dev>", self.next_msg_seq);

        let mut raw = format!(
            "From: User <user@wmos.dev>\r\nTo: {}\r\nSubject: {}\r\nDate: {}\r\nMessage-ID: {}\r\n",
            final_to, final_subj, date_str, msg_id
        );
        if let Some(ref irt) = self.compose.in_reply_to {
            raw.push_str(&format!("In-Reply-To: {}\r\n", irt));
        }
        raw.push_str("\r\n");
        raw.push_str(&self.compose.body);

        let folder = if as_draft {
            MailFolder::Archive
        } else {
            MailFolder::Sent
        };
        let uid = self.mailbox.ingest_raw(folder, &raw)?;
        let _ = self.mailbox.mark_read(uid, true);
        self.meta.insert(
            uid,
            MailMeta {
                vip: false,
                is_draft: as_draft,
                attachment: self.compose.attachment.clone(),
            },
        );
        let recipient_copy = String::from(final_to);
        self.compose.active = false;
        self.folder = if as_draft {
            MailViewFolder::Drafts
        } else {
            MailViewFolder::Sent
        };
        self.selected_uid = Some(uid);
        self.body_scroll = 0;
        self.save_mbox();
        Ok((uid, recipient_copy))
    }

    fn start_reply_selected(&mut self) -> bool {
        let Some(uid) = self.selected_uid else {
            return false;
        };
        let Some(msg) = self.mailbox.get(uid).cloned() else {
            return false;
        };
        let reply_to = extract_email_addr(&msg.from);
        let target = if reply_to.is_empty() {
            msg.from.clone()
        } else {
            String::from(reply_to)
        };
        let subj = if msg.subject.starts_with("Re:") || msg.subject.starts_with("RE:") {
            msg.subject.clone()
        } else {
            format!("Re: {}", msg.subject)
        };
        let quoted = format!("\n\n--- On {}, {} wrote ---\n{}", msg.date, msg.from, msg.body);
        self.open_compose(
            &target,
            &subj,
            &quoted,
            None,
            if msg.message_id.is_empty() {
                None
            } else {
                Some(msg.message_id)
            },
        );
        self.compose.focus = 2;
        true
    }

    fn delete_selected(&mut self) -> bool {
        let Some(uid) = self.selected_uid else {
            return false;
        };
        let in_trash = self
            .mailbox
            .get(uid)
            .map_or(false, |m| m.folder == MailFolder::Trash);
        let changed = if in_trash {
            self.meta.remove(&uid);
            self.mailbox.delete_permanently(uid)
        } else {
            self.mailbox.move_to_folder(uid, MailFolder::Trash)
        };
        if changed {
            self.save_mbox();
            self.select_first_in_folder();
        }
        changed
    }

    fn toggle_read_selected(&mut self) -> Option<bool> {
        let uid = self.selected_uid?;
        let cur_read = self.mailbox.get(uid)?.read;
        let next_read = !cur_read;
        if self.mailbox.mark_read(uid, next_read) {
            self.save_mbox();
            Some(next_read)
        } else {
            None
        }
    }

    fn toggle_vip_selected(&mut self) -> Option<bool> {
        let uid = self.selected_uid?;
        let entry = self.meta.entry(uid).or_default();
        entry.vip = !entry.vip;
        let next = entry.vip;
        self.save_mbox();
        Some(next)
    }
}

fn extract_email_addr(from: &str) -> &str {
    if let (Some(a), Some(b)) = (from.find('<'), from.find('>')) {
        if b > a + 1 {
            return from[a + 1..b].trim();
        }
    }
    from.trim()
}

fn sender_display_name(from: &str) -> &str {
    if let Some(a) = from.find('<') {
        let name = from[..a].trim().trim_matches('"');
        if !name.is_empty() {
            return name;
        }
    }
    from.trim()
}

struct MailLayout {
    sidebar: Rect,
    new_btn: Rect,
    folder_rows: [Rect; 5],
    list_pane: Rect,
    read_pane: Rect,
    btn_reply: Rect,
    btn_unread: Rect,
    btn_vip: Rect,
    btn_delete: Rect,
    compose_card: Rect,
    comp_to: Rect,
    comp_subj: Rect,
    comp_body: Rect,
    comp_send: Rect,
    comp_draft: Rect,
    comp_cancel: Rect,
    comp_att_clear: Rect,
}

fn mail_layout(body: Rect) -> MailLayout {
    let sb_w = 148usize.min(body.w / 4);
    let list_w = 224usize.min(body.w / 3);
    let read_w = body.w.saturating_sub(sb_w + list_w);

    let sidebar = Rect::new(body.x, body.y, sb_w, body.h);
    let list_pane = Rect::new(body.x + sb_w, body.y, list_w, body.h);
    let read_pane = Rect::new(body.x + sb_w + list_w, body.y, read_w, body.h);

    let new_btn = Rect::new(sidebar.x + 10, sidebar.y + 12, sidebar.w.saturating_sub(20), 30);
    let mut folder_rows = [Rect::new(0, 0, 0, 0); 5];
    for i in 0..5 {
        folder_rows[i] = Rect::new(
            sidebar.x + 8,
            sidebar.y + 52 + i * 34,
            sidebar.w.saturating_sub(16),
            30,
        );
    }

    let tb_y = read_pane.y + 10;
    let btn_reply = Rect::new(read_pane.x + 12, tb_y, 76, 26);
    let btn_unread = Rect::new(btn_reply.right() + 6, tb_y, 102, 26);
    let btn_vip = Rect::new(btn_unread.right() + 6, tb_y, 56, 26);
    let btn_delete = Rect::new(read_pane.right().saturating_sub(82), tb_y, 70, 26);

    let cw = body.w.saturating_sub(96).min(520);
    let ch = body.h.saturating_sub(44).min(388);
    let cx = body.x + (body.w.saturating_sub(cw)) / 2;
    let cy = body.y + (body.h.saturating_sub(ch)) / 2;
    let compose_card = Rect::new(cx, cy, cw, ch);
    let comp_to = Rect::new(cx + 68, cy + 44, cw.saturating_sub(84), 28);
    let comp_subj = Rect::new(cx + 68, cy + 80, cw.saturating_sub(84), 28);
    let comp_body = Rect::new(cx + 16, cy + 120, cw.saturating_sub(32), ch.saturating_sub(204));
    let comp_send = Rect::new(cx + cw.saturating_sub(106), cy + ch.saturating_sub(42), 90, 28);
    let comp_draft = Rect::new(comp_send.x.saturating_sub(104), cy + ch.saturating_sub(42), 96, 28);
    let comp_cancel = Rect::new(cx + 16, cy + ch.saturating_sub(42), 78, 28);
    let comp_att_clear = Rect::new(cx + cw.saturating_sub(44), comp_body.bottom() + 8, 26, 22);

    MailLayout {
        sidebar,
        new_btn,
        folder_rows,
        list_pane,
        read_pane,
        btn_reply,
        btn_unread,
        btn_vip,
        btn_delete,
        compose_card,
        comp_to,
        comp_subj,
        comp_body,
        comp_send,
        comp_draft,
        comp_cancel,
        comp_att_clear,
    }
}

fn draw_paperclip_glyph(fb: &mut Framebuffer, x: usize, y: usize, col: Color) {
    let x0 = (x as i64) * 16;
    let y0 = (y as i64) * 16;
    fb.draw_capsule_seg_aa(x0 + 48, y0 + 24, x0 + 48, y0 + 136, 12, col, 220);
    fb.draw_capsule_seg_aa(x0 + 48, y0 + 136, x0 + 112, y0 + 136, 12, col, 220);
    fb.draw_capsule_seg_aa(x0 + 112, y0 + 136, x0 + 112, y0 + 40, 12, col, 220);
    fb.draw_capsule_seg_aa(x0 + 112, y0 + 40, x0 + 76, y0 + 40, 12, col, 220);
    fb.draw_capsule_seg_aa(x0 + 76, y0 + 40, x0 + 76, y0 + 108, 12, col, 220);
}

fn draw_mail(
    mail: &mut MailState,
    fb: &mut Framebuffer,
    body: Rect,
    sc: SuiteColors,
    blink_on: bool,
) {
    mail.ensure_loaded();
    let ly = mail_layout(body);

    // 1. Left Folder Sidebar
    fb.fill_rect_alpha(ly.sidebar.x, ly.sidebar.y, ly.sidebar.w, ly.sidebar.h, sc.sidebar_tint, 196);
    fb.draw_vline(ly.sidebar.right(), ly.sidebar.y, ly.sidebar.h, sc.divider);

    draw_button_pill(
        fb,
        ly.new_btn,
        "+ 新建邮件 New",
        sc.accent,
        Color::rgb(255, 255, 255),
        None,
        12,
    );

    for (i, &folder) in MailViewFolder::ALL.iter().enumerate() {
        let r = ly.folder_rows[i];
        let active = mail.folder == folder;
        if active {
            fb.fill_rounded_rect_alpha(r.x, r.y, r.w, r.h, 8, sc.accent, 52);
            fb.draw_rounded_rect_outline_alpha(r.x, r.y, r.w, r.h, 8, sc.accent, 140);
        }
        let dot_col = match folder {
            MailViewFolder::Inbox => sc.accent,
            MailViewFolder::Sent => sc.success,
            MailViewFolder::Drafts => sc.muted,
            MailViewFolder::Vip => sc.amber,
            MailViewFolder::Trash => sc.danger,
        };
        fb.draw_circle_aa(
            ((r.x + 12) as isize) * 2,
            ((r.y + r.h / 2) as isize) * 2,
            8,
            dot_col,
        );
        ttf::draw_str(
            fb,
            r.x + 24,
            r.y + 8,
            folder.label(),
            12,
            if active { sc.text } else { sc.muted },
            r.w.saturating_sub(48),
        );
        let unread = mail.unread_in_view(folder);
        if unread > 0 {
            let badge = format!("{}", unread);
            let bw = (ttf::text_width_px(&badge, 11) + 10).max(18);
            let bx = r.right().saturating_sub(bw + 4);
            let by = r.y + 6;
            fb.draw_capsule_aa(bx, by, bw, 18, sc.accent, 220);
            ttf::draw_str(fb, bx + 5, by + 3, &badge, 11, Color::rgb(255, 255, 255), bw);
        }
    }

    let sync_note = format!("mbox: {} ({})", mail.storage_label, mail.mailbox.total_count());
    ttf::draw_str(
        fb,
        ly.sidebar.x + 10,
        ly.sidebar.bottom().saturating_sub(24),
        &sync_note,
        11,
        sc.muted,
        ly.sidebar.w.saturating_sub(18),
    );

    // 2. Middle Message List
    fb.draw_vline(ly.list_pane.right(), ly.list_pane.y, ly.list_pane.h, sc.divider);
    let row_h = 66usize;
    let list_top = ly.list_pane.y + 42;
    let max_rows = ly.list_pane.h.saturating_sub(48) / row_h;
    let visible_len = mail.visible_messages(mail.folder).len();
    let max_scroll = visible_len.saturating_sub(max_rows);
    if mail.list_scroll > max_scroll {
        mail.list_scroll = max_scroll;
    }

    let visible = mail.visible_messages(mail.folder);
    let hdr = format!("{} ({})", mail.folder.label(), visible.len());
    ttf::draw_str(
        fb,
        ly.list_pane.x + 12,
        ly.list_pane.y + 12,
        &hdr,
        13,
        sc.text,
        ly.list_pane.w.saturating_sub(24),
    );
    fb.draw_hline(ly.list_pane.x + 8, ly.list_pane.y + 36, ly.list_pane.w.saturating_sub(16), sc.divider);

    if visible.is_empty() {
        ttf::draw_str(
            fb,
            ly.list_pane.x + 24,
            list_top + 24,
            "暂无邮件 No Messages",
            12,
            sc.muted,
            ly.list_pane.w.saturating_sub(32),
        );
    } else {
        for (slot, msg) in visible.iter().skip(mail.list_scroll).take(max_rows).enumerate() {
            let ry = list_top + slot * row_h;
            let row_rect = Rect::new(ly.list_pane.x + 6, ry, ly.list_pane.w.saturating_sub(12), row_h - 4);
            let selected = mail.selected_uid == Some(msg.uid);
            if selected {
                fb.fill_rounded_rect_alpha(row_rect.x, row_rect.y, row_rect.w, row_rect.h, 9, sc.accent, 54);
                fb.draw_rounded_rect_outline_alpha(row_rect.x, row_rect.y, row_rect.w, row_rect.h, 9, sc.accent, 140);
            } else {
                fb.fill_rounded_rect_alpha(row_rect.x, row_rect.y, row_rect.w, row_rect.h, 9, sc.card_bg, 110);
            }
            if !msg.read {
                fb.draw_circle_aa(
                    ((row_rect.x + 10) as isize) * 2,
                    ((row_rect.y + 15) as isize) * 2,
                    8,
                    sc.accent,
                );
            }
            let meta = mail.meta.get(&msg.uid);
            if meta.map_or(false, |m| m.vip) {
                fb.draw_circle_aa(
                    ((row_rect.x + 10) as isize) * 2,
                    ((row_rect.y + 31) as isize) * 2,
                    6,
                    sc.amber,
                );
            }
            let sender = sender_display_name(&msg.from);
            let date_w = ttf::text_width_px(&msg.date, 11).min(64);
            ttf::draw_str(
                fb,
                row_rect.x + 20,
                row_rect.y + 7,
                sender,
                12,
                sc.text,
                row_rect.w.saturating_sub(date_w + 30),
            );
            ttf::draw_str(
                fb,
                row_rect.right().saturating_sub(date_w + 8),
                row_rect.y + 8,
                &msg.date,
                11,
                sc.muted,
                date_w + 4,
            );
            let has_att = meta.and_then(|m| m.attachment.as_ref()).is_some();
            if has_att {
                draw_paperclip_glyph(fb, row_rect.right().saturating_sub(18), row_rect.y + 24, sc.accent);
            }
            ttf::draw_str(
                fb,
                row_rect.x + 20,
                row_rect.y + 25,
                &msg.subject,
                12,
                sc.text,
                row_rect.w.saturating_sub(if has_att { 42 } else { 26 }),
            );
            let snippet = msg.body.lines().next().unwrap_or("");
            ttf::draw_str(
                fb,
                row_rect.x + 20,
                row_rect.y + 42,
                snippet,
                11,
                sc.muted,
                row_rect.w.saturating_sub(26),
            );
        }
    }

    // 3. Right Reading Pane
    draw_button_pill(fb, ly.btn_reply, "回复 Reply", sc.pill_bg, sc.text, Some(sc.border), 11);
    let sel_msg = mail.selected_uid.and_then(|u| mail.mailbox.get(u)).cloned();
    let unread_lbl = match sel_msg.as_ref() {
        Some(m) if !m.read => "标记已读 Read",
        _ => "标记未读 Unread",
    };
    draw_button_pill(fb, ly.btn_unread, unread_lbl, sc.pill_bg, sc.text, Some(sc.border), 11);
    let is_vip = mail
        .selected_uid
        .and_then(|u| mail.meta.get(&u))
        .map_or(false, |mt| mt.vip);
    draw_button_pill(
        fb,
        ly.btn_vip,
        if is_vip { "★ VIP" } else { "☆ VIP" },
        if is_vip { sc.amber } else { sc.pill_bg },
        if is_vip { Color::rgb(24, 24, 28) } else { sc.text },
        Some(sc.border),
        11,
    );
    draw_button_pill(
        fb,
        ly.btn_delete,
        "删除 Del",
        sc.danger,
        Color::rgb(255, 255, 255),
        None,
        11,
    );
    fb.draw_hline(ly.read_pane.x + 10, ly.read_pane.y + 44, ly.read_pane.w.saturating_sub(20), sc.divider);

    if let Some(msg) = sel_msg {
        let sender = sender_display_name(&msg.from);
        draw_monogram_avatar(
            fb,
            ly.read_pane.x + 30,
            ly.read_pane.y + 72,
            18,
            sender,
            name_color_hash(sender),
        );
        ttf::draw_str(
            fb,
            ly.read_pane.x + 56,
            ly.read_pane.y + 54,
            &msg.subject,
            15,
            sc.text,
            ly.read_pane.w.saturating_sub(68),
        );
        let from_line = format!("From: {}", msg.from);
        ttf::draw_str(
            fb,
            ly.read_pane.x + 56,
            ly.read_pane.y + 74,
            &from_line,
            11,
            sc.muted,
            ly.read_pane.w.saturating_sub(68),
        );
        let to_line = format!("To: {}  |  {}", msg.to, msg.date);
        ttf::draw_str(
            fb,
            ly.read_pane.x + 56,
            ly.read_pane.y + 90,
            &to_line,
            11,
            sc.muted,
            ly.read_pane.w.saturating_sub(68),
        );

        let mut body_top = ly.read_pane.y + 112;
        if let Some(att) = mail
            .meta
            .get(&msg.uid)
            .and_then(|mt| mt.attachment.as_ref())
        {
            let chip_w = (ttf::text_width_px(att, 11) + 34).min(ly.read_pane.w.saturating_sub(24));
            let chip = Rect::new(ly.read_pane.x + 14, body_top, chip_w, 24);
            fb.fill_rounded_rect_alpha(chip.x, chip.y, chip.w, chip.h, 12, sc.accent_soft, 210);
            fb.draw_rounded_rect_outline_alpha(chip.x, chip.y, chip.w, chip.h, 12, sc.accent, 160);
            draw_paperclip_glyph(fb, chip.x + 6, chip.y + 6, sc.accent);
            ttf::draw_str(fb, chip.x + 22, chip.y + 6, att, 11, sc.text, chip.w.saturating_sub(28));
            body_top += 32;
        }

        fb.draw_hline(ly.read_pane.x + 14, body_top, ly.read_pane.w.saturating_sub(28), sc.divider);
        body_top += 10;

        let lines = wrap_text_lines(&msg.body, ly.read_pane.w.saturating_sub(32), 13);
        let line_h = 19usize;
        let max_vis = ly.read_pane.bottom().saturating_sub(body_top + 12) / line_h;
        let max_bscroll = lines.len().saturating_sub(max_vis);
        if mail.body_scroll > max_bscroll {
            mail.body_scroll = max_bscroll;
        }
        for (idx, line) in lines.iter().skip(mail.body_scroll).take(max_vis).enumerate() {
            ttf::draw_str(
                fb,
                ly.read_pane.x + 16,
                body_top + idx * line_h,
                line,
                13,
                sc.text,
                ly.read_pane.w.saturating_sub(32),
            );
        }
    } else {
        ttf::draw_str(
            fb,
            ly.read_pane.x + 28,
            ly.read_pane.y + 90,
            "请选择一封邮件阅读 Select a message to read",
            13,
            sc.muted,
            ly.read_pane.w.saturating_sub(40),
        );
    }

    // 4. Interactive Compose Sheet Modal
    if mail.compose.active {
        fb.fill_rect_alpha(body.x, body.y, body.w, body.h, Color::rgb(0, 0, 0), 112);
        let c = ly.compose_card;
        fb.draw_soft_shadow(c.x, c.y, c.w, c.h, 14, 16, 8, 96);
        fb.draw_glass_panel(c.x, c.y, c.w, c.h, 14, sc.card_bg, 236, sc.border, 190, true);

        ttf::draw_str(fb, c.x + 16, c.y + 13, "撰写新邮件 New Message", 14, sc.text, c.w - 32);
        fb.draw_hline(c.x + 12, c.y + 36, c.w.saturating_sub(24), sc.divider);

        ttf::draw_str(fb, c.x + 16, ly.comp_to.y + 7, "To:", 12, sc.muted, 48);
        draw_text_input(
            fb,
            ly.comp_to,
            &mail.compose.to,
            "recipient@wmos.dev",
            mail.compose.focus == 0,
            blink_on,
            sc,
            12,
        );

        ttf::draw_str(fb, c.x + 16, ly.comp_subj.y + 7, "Subj:", 12, sc.muted, 48);
        draw_text_input(
            fb,
            ly.comp_subj,
            &mail.compose.subject,
            "Subject line",
            mail.compose.focus == 1,
            blink_on,
            sc,
            12,
        );

        // Multi-line Body editor
        let br = ly.comp_body;
        fb.fill_rounded_rect_alpha(br.x, br.y, br.w, br.h, 8, sc.input_bg, 240);
        fb.draw_rounded_rect_outline_alpha(
            br.x,
            br.y,
            br.w,
            br.h,
            8,
            if mail.compose.focus == 2 { sc.accent } else { sc.border },
            if mail.compose.focus == 2 { 220 } else { 120 },
        );
        if mail.compose.focus == 2 {
            fb.draw_focus_ring_aa(br.x, br.y, br.w, br.h, 8, sc.accent);
        }
        let body_display = if mail.compose.focus == 2 && blink_on {
            format!("{}|", mail.compose.body)
        } else {
            mail.compose.body.clone()
        };
        if mail.compose.body.is_empty() && mail.compose.focus != 2 {
            ttf::draw_str(fb, br.x + 10, br.y + 10, "Write your message...", 12, sc.muted, br.w - 20);
        } else {
            let blines = wrap_text_lines(&body_display, br.w.saturating_sub(20), 12);
            let max_bl = br.h.saturating_sub(14) / 18;
            let skip = blines.len().saturating_sub(max_bl);
            for (i, ln) in blines.iter().skip(skip).take(max_bl).enumerate() {
                ttf::draw_str(fb, br.x + 10, br.y + 8 + i * 18, ln, 12, sc.text, br.w.saturating_sub(20));
            }
        }

        // Attachment chip inside Compose Sheet
        if let Some(ref att) = mail.compose.attachment {
            let chip_y = br.bottom() + 7;
            let chip_w = c.w.saturating_sub(72);
            fb.fill_rounded_rect_alpha(c.x + 16, chip_y, chip_w, 24, 12, sc.accent_soft, 210);
            draw_paperclip_glyph(fb, c.x + 22, chip_y + 6, sc.accent);
            ttf::draw_str(fb, c.x + 38, chip_y + 6, att, 11, sc.text, chip_w.saturating_sub(26));
            draw_button_pill(fb, ly.comp_att_clear, "x", sc.pill_bg, sc.text, Some(sc.border), 11);
        }

        draw_button_pill(fb, ly.comp_cancel, "取消 Cancel", sc.pill_bg, sc.text, Some(sc.border), 12);
        draw_button_pill(fb, ly.comp_draft, "存草稿 Draft", sc.pill_bg, sc.text, Some(sc.border), 12);
        draw_button_pill(fb, ly.comp_send, "发送 Send", sc.accent, Color::rgb(255, 255, 255), None, 12);
    }
}

fn click_mail(mail: &mut MailState, mx: usize, my: usize, body: Rect) -> AppleSuiteAction {
    mail.ensure_loaded();
    let ly = mail_layout(body);

    if mail.compose.active {
        if ly.comp_to.contains(mx, my) {
            mail.compose.focus = 0;
            return AppleSuiteAction::Redraw;
        }
        if ly.comp_subj.contains(mx, my) {
            mail.compose.focus = 1;
            return AppleSuiteAction::Redraw;
        }
        if ly.comp_body.contains(mx, my) {
            mail.compose.focus = 2;
            return AppleSuiteAction::Redraw;
        }
        if mail.compose.attachment.is_some() && ly.comp_att_clear.contains(mx, my) {
            mail.compose.attachment = None;
            return AppleSuiteAction::Redraw;
        }
        if ly.comp_cancel.contains(mx, my) {
            mail.compose.active = false;
            return AppleSuiteAction::Redraw;
        }
        if ly.comp_draft.contains(mx, my) {
            return match mail.commit_compose(true) {
                Ok(_) => AppleSuiteAction::Toast(
                    String::from("WMOS Mail"),
                    format!("Draft saved ({})", mail.storage_label),
                ),
                Err(e) => AppleSuiteAction::Toast(String::from("WMOS Mail"), String::from(e)),
            };
        }
        if ly.comp_send.contains(mx, my) {
            return match mail.commit_compose(false) {
                Ok((_, to)) => AppleSuiteAction::Toast(
                    String::from("Mail Sent"),
                    format!("Sent to {} ({})", to, mail.storage_label),
                ),
                Err(e) => AppleSuiteAction::Toast(String::from("WMOS Mail"), String::from(e)),
            };
        }
        return AppleSuiteAction::Redraw;
    }

    if ly.new_btn.contains(mx, my) {
        mail.open_compose("", "", "", None, None);
        return AppleSuiteAction::Redraw;
    }

    for (i, &folder) in MailViewFolder::ALL.iter().enumerate() {
        if ly.folder_rows[i].contains(mx, my) {
            mail.folder = folder;
            mail.list_scroll = 0;
            mail.select_first_in_folder();
            return AppleSuiteAction::Redraw;
        }
    }

    // Message list selection
    if ly.list_pane.contains(mx, my) {
        let list_top = ly.list_pane.y + 42;
        if my >= list_top {
            let row_idx = (my - list_top) / 66 + mail.list_scroll;
            let uid = mail.visible_messages(mail.folder).get(row_idx).map(|m| m.uid);
            if let Some(u) = uid {
                mail.selected_uid = Some(u);
                mail.body_scroll = 0;
                if mail.mailbox.get(u).map_or(false, |m| !m.read) {
                    let _ = mail.mailbox.mark_read(u, true);
                    mail.save_mbox();
                }
                return AppleSuiteAction::Redraw;
            }
        }
    }

    // Reading pane action buttons
    if ly.btn_reply.contains(mx, my) && mail.start_reply_selected() {
        return AppleSuiteAction::Redraw;
    }
    if ly.btn_unread.contains(mx, my) {
        if let Some(now_read) = mail.toggle_read_selected() {
            return AppleSuiteAction::Toast(
                String::from("WMOS Mail"),
                String::from(if now_read { "Marked as Read" } else { "Marked as Unread" }),
            );
        }
    }
    if ly.btn_vip.contains(mx, my) {
        if let Some(vip) = mail.toggle_vip_selected() {
            return AppleSuiteAction::Toast(
                String::from("WMOS Mail"),
                String::from(if vip { "Added to VIP" } else { "Removed from VIP" }),
            );
        }
    }
    if ly.btn_delete.contains(mx, my) && mail.delete_selected() {
        return AppleSuiteAction::Toast(String::from("WMOS Mail"), String::from("Message moved to Trash"));
    }

    AppleSuiteAction::None
}

fn key_mail(mail: &mut MailState, ev: KeyEvent) -> AppleSuiteAction {
    mail.ensure_loaded();
    if mail.compose.active {
        match ev {
            KeyEvent::Escape => {
                mail.compose.active = false;
                return AppleSuiteAction::Redraw;
            }
            KeyEvent::Tab => {
                mail.compose.focus = (mail.compose.focus + 1) % 3;
                return AppleSuiteAction::Redraw;
            }
            KeyEvent::Ctrl(b's') => {
                return match mail.commit_compose(false) {
                    Ok((_, to)) => AppleSuiteAction::Toast(
                        String::from("Mail Sent"),
                        format!("Sent to {}", to),
                    ),
                    Err(e) => AppleSuiteAction::Toast(String::from("WMOS Mail"), String::from(e)),
                };
            }
            other => {
                let changed = match mail.compose.focus {
                    0 => push_editable_key(&mut mail.compose.to, other, 96, false),
                    1 => push_editable_key(&mut mail.compose.subject, other, 120, false),
                    _ => push_editable_key(&mut mail.compose.body, other, 1024, true),
                };
                return if changed {
                    AppleSuiteAction::Redraw
                } else {
                    AppleSuiteAction::None
                };
            }
        }
    }

    match ev {
        KeyEvent::Char(b'n') | KeyEvent::Ctrl(b'n') => {
            mail.open_compose("", "", "", None, None);
            AppleSuiteAction::Redraw
        }
        KeyEvent::Char(b'r') => {
            if mail.start_reply_selected() {
                AppleSuiteAction::Redraw
            } else {
                AppleSuiteAction::None
            }
        }
        KeyEvent::Delete => {
            if mail.delete_selected() {
                AppleSuiteAction::Toast(String::from("WMOS Mail"), String::from("Message deleted"))
            } else {
                AppleSuiteAction::None
            }
        }
        KeyEvent::Up | KeyEvent::Down => {
            let uids: Vec<u64> = mail.visible_messages(mail.folder).into_iter().map(|m| m.uid).collect();
            if uids.is_empty() {
                return AppleSuiteAction::None;
            }
            let pos = mail
                .selected_uid
                .and_then(|u| uids.iter().position(|&x| x == u))
                .unwrap_or(0);
            let next_pos = if ev == KeyEvent::Up {
                pos.saturating_sub(1)
            } else {
                (pos + 1).min(uids.len() - 1)
            };
            mail.selected_uid = Some(uids[next_pos]);
            mail.body_scroll = 0;
            AppleSuiteAction::Redraw
        }
        _ => AppleSuiteAction::None,
    }
}

// ============================================================================
// 2. WMOS Contacts — Persistent vCard 3.0 Directory (`/disk/contacts.vcf`)
// ============================================================================

#[derive(Clone, Debug, PartialEq, Eq)]
struct ContactRecord {
    id: u32,
    full_name: String,
    role: String,
    company: String,
    phone: String,
    email: String,
    address: String,
    notes: String,
    color_idx: u8,
}

#[derive(Clone, Debug, Default)]
struct ContactForm {
    active: bool,
    editing_id: Option<u32>,
    focus: u8, // 0..=6
    fields: [String; 7],
}

struct ContactsState {
    contacts: Vec<ContactRecord>,
    selected_id: Option<u32>,
    search: String,
    search_focused: bool,
    list_scroll: usize,
    form: ContactForm,
    next_id: u32,
    loaded: bool,
    persist_enabled: bool,
    storage_label: &'static str,
}

fn vcard_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            ';' => out.push_str("\\;"),
            ',' => out.push_str("\\,"),
            '\n' => out.push_str("\\n"),
            '\r' => {}
            c => out.push(c),
        }
    }
    out
}

fn vcard_unescape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            match chars.next() {
                Some('n') | Some('N') => out.push('\n'),
                Some(';') => out.push(';'),
                Some(',') => out.push(','),
                Some('\\') => out.push('\\'),
                Some(other) => out.push(other),
                None => break,
            }
        } else {
            out.push(ch);
        }
    }
    out
}

fn serialize_vcards(contacts: &[ContactRecord]) -> String {
    let mut out = String::new();
    for c in contacts {
        let mut parts = c.full_name.split_whitespace();
        let first = parts.next().unwrap_or("");
        let last = parts.next().unwrap_or("");
        out.push_str("BEGIN:VCARD\r\n");
        out.push_str("VERSION:3.0\r\n");
        out.push_str(&format!("FN:{}\r\n", vcard_escape(&c.full_name)));
        out.push_str(&format!("N:{};{};;;\r\n", vcard_escape(last), vcard_escape(first)));
        if !c.company.is_empty() {
            out.push_str(&format!("ORG:{}\r\n", vcard_escape(&c.company)));
        }
        if !c.role.is_empty() {
            out.push_str(&format!("TITLE:{}\r\n", vcard_escape(&c.role)));
        }
        if !c.phone.is_empty() {
            out.push_str(&format!("TEL;TYPE=CELL:{}\r\n", vcard_escape(&c.phone)));
        }
        if !c.email.is_empty() {
            out.push_str(&format!("EMAIL;TYPE=INTERNET:{}\r\n", vcard_escape(&c.email)));
        }
        if !c.address.is_empty() {
            out.push_str(&format!("ADR;TYPE=HOME:;;{};;;;\r\n", vcard_escape(&c.address)));
        }
        if !c.notes.is_empty() {
            out.push_str(&format!("NOTE:{}\r\n", vcard_escape(&c.notes)));
        }
        out.push_str("END:VCARD\r\n");
    }
    out
}

fn parse_vcards(raw: &str) -> Vec<ContactRecord> {
    let mut out = Vec::new();
    let mut in_card = false;
    let mut next_id = 1u32;
    let mut cur = ContactRecord {
        id: 0,
        full_name: String::new(),
        role: String::new(),
        company: String::new(),
        phone: String::new(),
        email: String::new(),
        address: String::new(),
        notes: String::new(),
        color_idx: 0,
    };

    for raw_line in raw.split('\n') {
        let line = raw_line.trim_end_matches('\r').trim();
        if line.eq_ignore_ascii_case("BEGIN:VCARD") {
            in_card = true;
            cur = ContactRecord {
                id: next_id,
                full_name: String::new(),
                role: String::new(),
                company: String::new(),
                phone: String::new(),
                email: String::new(),
                address: String::new(),
                notes: String::new(),
                color_idx: 0,
            };
            continue;
        }
        if line.eq_ignore_ascii_case("END:VCARD") {
            if in_card && !cur.full_name.is_empty() {
                cur.color_idx = name_color_hash(&cur.full_name);
                out.push(cur.clone());
                next_id = next_id.saturating_add(1);
            }
            in_card = false;
            continue;
        }
        if !in_card {
            continue;
        }
        let Some((lhs, rhs)) = line.split_once(':') else {
            continue;
        };
        let prop = lhs.split(';').next().unwrap_or("").trim().to_ascii_uppercase();
        let val = rhs.trim();
        match prop.as_str() {
            "FN" => cur.full_name = vcard_unescape(val),
            "TITLE" => cur.role = vcard_unescape(val),
            "ORG" => cur.company = vcard_unescape(val),
            "TEL" => cur.phone = vcard_unescape(val),
            "EMAIL" => cur.email = vcard_unescape(val),
            "NOTE" => cur.notes = vcard_unescape(val),
            "ADR" => {
                // Standard vCard ADR: pobox;ext;street;city;region;postal;country
                let mut joined = String::new();
                for part in val.split(';') {
                    let p = vcard_unescape(part.trim());
                    if !p.is_empty() {
                        if !joined.is_empty() {
                            joined.push_str(", ");
                        }
                        joined.push_str(&p);
                    }
                }
                cur.address = joined;
            }
            _ => {}
        }
    }
    out
}

impl ContactsState {
    fn new() -> Self {
        Self {
            contacts: Vec::new(),
            selected_id: None,
            search: String::new(),
            search_focused: false,
            list_scroll: 0,
            form: ContactForm::default(),
            next_id: 1,
            loaded: false,
            persist_enabled: true,
            storage_label: "RAMFS",
        }
    }

    fn ensure_loaded(&mut self) {
        if self.loaded {
            return;
        }
        self.loaded = true;
        if let Some(raw) = persist_read(CONTACTS_DISK_PATH, CONTACTS_RAM_PATH) {
            let parsed = parse_vcards(&raw);
            if !parsed.is_empty() {
                self.contacts = parsed;
                self.sort_az();
                self.next_id = self.contacts.iter().map(|c| c.id).max().unwrap_or(0) + 1;
                self.selected_id = self.contacts.first().map(|c| c.id);
                self.storage_label = if fs::is_disk_mounted() { "/disk" } else { "RAMFS" };
                return;
            }
        }
        self.seed_defaults();
        let _ = self.export_vcard();
    }

    fn seed_defaults(&mut self) {
        let seeds = [
            (
                "Alice Chen",
                "Principal Kernel Architect",
                "WMOS Systems",
                "+1 (408) 555-0142",
                "alice.chen@wmos.dev",
                "One Infinite Loop, Cupertino, CA",
                "Leads SMP scheduler & Liquid Glass compositor.",
            ),
            (
                "Craig Federighi",
                "SVP Software Engineering",
                "Apple Design Lab",
                "+1 (408) 555-0199",
                "craig@apple.example",
                "One Apple Park Way, Cupertino, CA",
                "Reviewing macOS Sequoia & iPadOS ergonomics.",
            ),
            (
                "David Park",
                "Graphics Pipeline Lead",
                "WMOS Studio",
                "+1 (415) 555-0188",
                "david.park@wmos.dev",
                "740 Market St, San Francisco, CA",
                "Pure-integer SDF & TrueType vector font owner.",
            ),
            (
                "Elena Rostova",
                "Location & Maps Engineer",
                "CoreGeo Labs",
                "+44 20 7946 0958",
                "elena.r@coregeo.dev",
                "22 Bishopsgate, London, UK",
                "NMEA-0183 GNSS and Q14 geodesic routing.",
            ),
            (
                "Lin Wei",
                "Release Director",
                "WMOS Commercial",
                "+86 10 8261 7400",
                "lin.wei@wmos.dev",
                "Zhongguancun, Haidian, Beijing",
                "Coordinates v74 Golden Master QA & ISO builds.",
            ),
            (
                "Sarah Jenkins",
                "Product Design Lead",
                "Cupertino Studio",
                "+1 (650) 555-0123",
                "sarah.j@wmos.dev",
                "200 Shoreline Blvd, Mountain View, CA",
                "Typography, weather thermal ramps & icon craft.",
            ),
        ];
        self.contacts.clear();
        self.next_id = 1;
        for (name, role, comp, phone, email, addr, notes) in seeds {
            let id = self.next_id;
            self.next_id += 1;
            self.contacts.push(ContactRecord {
                id,
                full_name: String::from(name),
                role: String::from(role),
                company: String::from(comp),
                phone: String::from(phone),
                email: String::from(email),
                address: String::from(addr),
                notes: String::from(notes),
                color_idx: name_color_hash(name),
            });
        }
        self.sort_az();
        self.selected_id = self.contacts.first().map(|c| c.id);
    }

    fn sort_az(&mut self) {
        self.contacts.sort_by(|a, b| {
            a.full_name
                .to_ascii_lowercase()
                .cmp(&b.full_name.to_ascii_lowercase())
        });
    }

    fn filtered(&self) -> Vec<&ContactRecord> {
        let q = self.search.trim();
        self.contacts
            .iter()
            .filter(|c| {
                q.is_empty()
                    || contains_ci(&c.full_name, q)
                    || contains_ci(&c.company, q)
                    || contains_ci(&c.role, q)
                    || contains_ci(&c.email, q)
                    || contains_ci(&c.phone, q)
            })
            .collect()
    }

    fn selected(&self) -> Option<&ContactRecord> {
        self.selected_id
            .and_then(|id| self.contacts.iter().find(|c| c.id == id))
    }

    fn export_vcard(&mut self) -> Result<usize, &'static str> {
        let vcf = serialize_vcards(&self.contacts);
        if !self.persist_enabled {
            let parsed = parse_vcards(&vcf);
            if parsed.len() != self.contacts.len() {
                return Err("vCard round-trip mismatch");
            }
            return Ok(parsed.len());
        }
        self.storage_label = persist_write(CONTACTS_DISK_PATH, CONTACTS_RAM_PATH, vcf.as_bytes());
        let read_back = persist_read(CONTACTS_DISK_PATH, CONTACTS_RAM_PATH)
            .ok_or("vCard read-back failed")?;
        let parsed = parse_vcards(&read_back);
        if parsed.len() != self.contacts.len() {
            return Err("vCard round-trip mismatch");
        }
        Ok(parsed.len())
    }

    fn open_add_form(&mut self) {
        self.search_focused = false;
        self.form = ContactForm {
            active: true,
            editing_id: None,
            focus: 0,
            fields: Default::default(),
        };
    }

    fn open_edit_form(&mut self) {
        if let Some(c) = self.selected().cloned() {
            self.search_focused = false;
            self.form = ContactForm {
                active: true,
                editing_id: Some(c.id),
                focus: 0,
                fields: [
                    c.full_name,
                    c.role,
                    c.company,
                    c.phone,
                    c.email,
                    c.address,
                    c.notes,
                ],
            };
        }
    }

    fn save_form(&mut self) -> Result<String, &'static str> {
        let name = self.form.fields[0].trim();
        if name.is_empty() {
            return Err("Full name is required");
        }
        let rec = ContactRecord {
            id: self.form.editing_id.unwrap_or_else(|| {
                let id = self.next_id;
                self.next_id = self.next_id.saturating_add(1);
                id
            }),
            full_name: String::from(name),
            role: String::from(self.form.fields[1].trim()),
            company: String::from(self.form.fields[2].trim()),
            phone: String::from(self.form.fields[3].trim()),
            email: String::from(self.form.fields[4].trim()),
            address: String::from(self.form.fields[5].trim()),
            notes: String::from(self.form.fields[6].trim()),
            color_idx: name_color_hash(name),
        };
        let saved_name = rec.full_name.clone();
        let saved_id = rec.id;
        if let Some(existing) = self.contacts.iter_mut().find(|c| c.id == saved_id) {
            *existing = rec;
        } else {
            self.contacts.push(rec);
        }
        self.sort_az();
        self.selected_id = Some(saved_id);
        self.form.active = false;
        let _ = self.export_vcard();
        Ok(saved_name)
    }

    fn delete_selected(&mut self) -> Option<String> {
        let id = self.selected_id?;
        let pos = self.contacts.iter().position(|c| c.id == id)?;
        let removed = self.contacts.remove(pos);
        self.selected_id = self.contacts.first().map(|c| c.id);
        let _ = self.export_vcard();
        Some(removed.full_name)
    }
}

struct ContactsLayout {
    left_pane: Rect,
    search_box: Rect,
    add_btn: Rect,
    right_pane: Rect,
    pill_msg: Rect,
    pill_mail: Rect,
    pill_edit: Rect,
    pill_export: Rect,
    btn_delete: Rect,
    form_fields: [Rect; 7],
    form_save: Rect,
    form_cancel: Rect,
}

fn contacts_layout(body: Rect) -> ContactsLayout {
    let left_w = 248usize.min(body.w * 35 / 100);
    let left_pane = Rect::new(body.x, body.y, left_w, body.h);
    let right_pane = Rect::new(body.x + left_w, body.y, body.w.saturating_sub(left_w), body.h);

    let search_box = Rect::new(left_pane.x + 10, left_pane.y + 12, left_pane.w.saturating_sub(54), 28);
    let add_btn = Rect::new(search_box.right() + 6, left_pane.y + 12, 28, 28);

    let py = right_pane.y + 102;
    let pw = ((right_pane.w.saturating_sub(54)) / 4).min(118);
    let pill_msg = Rect::new(right_pane.x + 18, py, pw, 30);
    let pill_mail = Rect::new(pill_msg.right() + 6, py, pw, 30);
    let pill_edit = Rect::new(pill_mail.right() + 6, py, pw, 30);
    let pill_export = Rect::new(pill_edit.right() + 6, py, pw, 30);
    let btn_delete = Rect::new(
        right_pane.right().saturating_sub(148),
        right_pane.bottom().saturating_sub(42),
        130,
        28,
    );

    let mut form_fields = [Rect::new(0, 0, 0, 0); 7];
    for i in 0..7 {
        form_fields[i] = Rect::new(
            right_pane.x + 96,
            right_pane.y + 52 + i * 44,
            right_pane.w.saturating_sub(116),
            30,
        );
    }
    let form_save = Rect::new(
        right_pane.right().saturating_sub(112),
        right_pane.bottom().saturating_sub(44),
        92,
        30,
    );
    let form_cancel = Rect::new(
        form_save.x.saturating_sub(102),
        right_pane.bottom().saturating_sub(44),
        92,
        30,
    );

    ContactsLayout {
        left_pane,
        search_box,
        add_btn,
        right_pane,
        pill_msg,
        pill_mail,
        pill_edit,
        pill_export,
        btn_delete,
        form_fields,
        form_save,
        form_cancel,
    }
}

fn draw_contacts(
    cs: &mut ContactsState,
    fb: &mut Framebuffer,
    body: Rect,
    sc: SuiteColors,
    blink_on: bool,
) {
    cs.ensure_loaded();
    let ly = contacts_layout(body);

    // Left directory rail
    fb.fill_rect_alpha(ly.left_pane.x, ly.left_pane.y, ly.left_pane.w, ly.left_pane.h, sc.sidebar_tint, 196);
    fb.draw_vline(ly.left_pane.right(), ly.left_pane.y, ly.left_pane.h, sc.divider);

    draw_text_input(
        fb,
        ly.search_box,
        &cs.search,
        "搜索联系人 Search...",
        cs.search_focused,
        blink_on,
        sc,
        12,
    );
    draw_button_pill(fb, ly.add_btn, "+", sc.accent, Color::rgb(255, 255, 255), None, 15);

    let list_top = ly.left_pane.y + 50;
    let row_h = 52usize;
    let max_rows = ly.left_pane.h.saturating_sub(74) / row_h;
    let filtered_len = cs.filtered().len();
    let max_scroll = filtered_len.saturating_sub(max_rows);
    if cs.list_scroll > max_scroll {
        cs.list_scroll = max_scroll;
    }
    let list = cs.filtered();

    let mut prev_letter = '\0';
    for (slot, c) in list.iter().skip(cs.list_scroll).take(max_rows).enumerate() {
        let ry = list_top + slot * row_h;
        let row = Rect::new(ly.left_pane.x + 8, ry, ly.left_pane.w.saturating_sub(16), row_h - 4);
        let selected = cs.selected_id == Some(c.id);
        if selected {
            fb.fill_rounded_rect_alpha(row.x, row.y, row.w, row.h, 10, sc.accent, 52);
            fb.draw_rounded_rect_outline_alpha(row.x, row.y, row.w, row.h, 10, sc.accent, 145);
        } else {
            fb.fill_rounded_rect_alpha(row.x, row.y, row.w, row.h, 10, sc.card_bg, 96);
        }
        draw_monogram_avatar(fb, row.x + 22, row.y + row.h / 2, 15, &c.full_name, c.color_idx);
        ttf::draw_str(
            fb,
            row.x + 44,
            row.y + 8,
            &c.full_name,
            13,
            sc.text,
            row.w.saturating_sub(64),
        );
        let sub = if !c.company.is_empty() {
            c.company.as_str()
        } else {
            c.role.as_str()
        };
        ttf::draw_str(fb, row.x + 44, row.y + 26, sub, 11, sc.muted, row.w.saturating_sub(52));

        let lead = c
            .full_name
            .chars()
            .next()
            .map(|ch| ch.to_ascii_uppercase())
            .unwrap_or('#');
        if lead != prev_letter {
            let tag = format!("{}", lead);
            ttf::draw_str(fb, row.right().saturating_sub(16), row.y + 8, &tag, 10, sc.accent, 14);
            prev_letter = lead;
        }
    }

    let foot = format!("{} 位联系人 | vCard 3.0 ({})", cs.contacts.len(), cs.storage_label);
    ttf::draw_str(
        fb,
        ly.left_pane.x + 12,
        ly.left_pane.bottom().saturating_sub(22),
        &foot,
        11,
        sc.muted,
        ly.left_pane.w.saturating_sub(20),
    );

    // Right Detail Card or Inline Add/Edit Form
    let rp = ly.right_pane;
    if cs.form.active {
        let title = if cs.form.editing_id.is_some() {
            "编辑联系人 Edit Contact"
        } else {
            "新建联系人 New Contact"
        };
        ttf::draw_str(fb, rp.x + 20, rp.y + 16, title, 15, sc.text, rp.w.saturating_sub(40));
        fb.draw_hline(rp.x + 18, rp.y + 40, rp.w.saturating_sub(36), sc.divider);

        const LABELS: [&str; 7] = [
            "Name", "Role", "Company", "Phone", "Email", "Address", "Notes",
        ];
        const HINTS: [&str; 7] = [
            "Full Name",
            "Job Title",
            "Organization",
            "+1 (408) 555-0100",
            "name@domain.com",
            "Street, City",
            "Personal notes",
        ];
        for i in 0..7 {
            let fr = ly.form_fields[i];
            ttf::draw_str(fb, rp.x + 20, fr.y + 8, LABELS[i], 12, sc.muted, 70);
            draw_text_input(
                fb,
                fr,
                &cs.form.fields[i],
                HINTS[i],
                cs.form.focus as usize == i,
                blink_on,
                sc,
                12,
            );
        }
        draw_button_pill(fb, ly.form_cancel, "取消 Cancel", sc.pill_bg, sc.text, Some(sc.border), 12);
        draw_button_pill(fb, ly.form_save, "保存 Save", sc.accent, Color::rgb(255, 255, 255), None, 12);
        return;
    }

    if let Some(c) = cs.selected() {
        draw_monogram_avatar(fb, rp.x + 54, rp.y + 52, 30, &c.full_name, c.color_idx);
        ttf::draw_str(fb, rp.x + 98, rp.y + 26, &c.full_name, 20, sc.text, rp.w.saturating_sub(116));
        let subtitle = if !c.role.is_empty() && !c.company.is_empty() {
            format!("{} @ {}", c.role, c.company)
        } else if !c.role.is_empty() {
            c.role.clone()
        } else {
            c.company.clone()
        };
        ttf::draw_str(fb, rp.x + 98, rp.y + 54, &subtitle, 13, sc.muted, rp.w.saturating_sub(116));

        draw_button_pill(fb, ly.pill_msg, "信息 Message", sc.accent, Color::rgb(255, 255, 255), None, 11);
        draw_button_pill(fb, ly.pill_mail, "邮件 Mail", sc.accent, Color::rgb(255, 255, 255), None, 11);
        draw_button_pill(fb, ly.pill_edit, "编辑 Edit", sc.pill_bg, sc.text, Some(sc.border), 11);
        draw_button_pill(fb, ly.pill_export, "导出 vCard", sc.pill_bg, sc.text, Some(sc.border), 11);

        let rows = [
            ("电话 Phone", c.phone.as_str()),
            ("邮箱 Email", c.email.as_str()),
            ("公司 Company", c.company.as_str()),
            ("地址 Address", c.address.as_str()),
            ("备注 Notes", c.notes.as_str()),
        ];
        let card_x = rp.x + 18;
        let card_w = rp.w.saturating_sub(36);
        let mut cy = rp.y + 148;
        for (lbl, val) in rows {
            let rh = 44usize;
            fb.fill_rounded_rect_alpha(card_x, cy, card_w, rh, 10, sc.card_bg, 210);
            fb.draw_rounded_rect_outline_alpha(card_x, cy, card_w, rh, 10, sc.border, 80);
            ttf::draw_str(fb, card_x + 14, cy + 7, lbl, 11, sc.muted, card_w - 28);
            let show = if val.is_empty() { "-" } else { val };
            ttf::draw_str(fb, card_x + 14, cy + 23, show, 13, sc.text, card_w - 28);
            cy += rh + 8;
        }

        draw_button_pill(
            fb,
            ly.btn_delete,
            "删除 Delete Contact",
            sc.danger,
            Color::rgb(255, 255, 255),
            None,
            11,
        );
    } else {
        ttf::draw_str(
            fb,
            rp.x + 28,
            rp.y + 80,
            "无匹配联系人 Click '+' to add a contact",
            13,
            sc.muted,
            rp.w.saturating_sub(40),
        );
    }
}

enum ContactsClickOutcome {
    Action(AppleSuiteAction),
    ComposeMailTo(String),
}

fn click_contacts(cs: &mut ContactsState, mx: usize, my: usize, body: Rect) -> ContactsClickOutcome {
    cs.ensure_loaded();
    let ly = contacts_layout(body);

    if ly.search_box.contains(mx, my) {
        cs.search_focused = true;
        return ContactsClickOutcome::Action(AppleSuiteAction::Redraw);
    }
    if ly.add_btn.contains(mx, my) {
        cs.open_add_form();
        return ContactsClickOutcome::Action(AppleSuiteAction::Redraw);
    }

    if ly.left_pane.contains(mx, my) {
        cs.search_focused = false;
        let list_top = ly.left_pane.y + 50;
        if my >= list_top {
            let idx = (my - list_top) / 52 + cs.list_scroll;
            let id = cs.filtered().get(idx).map(|c| c.id);
            if let Some(cid) = id {
                cs.selected_id = Some(cid);
                cs.form.active = false;
                return ContactsClickOutcome::Action(AppleSuiteAction::Redraw);
            }
        }
    }

    if cs.form.active {
        for i in 0..7 {
            if ly.form_fields[i].contains(mx, my) {
                cs.form.focus = i as u8;
                return ContactsClickOutcome::Action(AppleSuiteAction::Redraw);
            }
        }
        if ly.form_cancel.contains(mx, my) {
            cs.form.active = false;
            return ContactsClickOutcome::Action(AppleSuiteAction::Redraw);
        }
        if ly.form_save.contains(mx, my) {
            return match cs.save_form() {
                Ok(name) => ContactsClickOutcome::Action(AppleSuiteAction::Toast(
                    String::from("WMOS Contacts"),
                    format!("Saved {} to vCard 3.0", name),
                )),
                Err(e) => ContactsClickOutcome::Action(AppleSuiteAction::Toast(
                    String::from("WMOS Contacts"),
                    String::from(e),
                )),
            };
        }
        return ContactsClickOutcome::Action(AppleSuiteAction::Redraw);
    }

    if let Some(sel) = cs.selected().cloned() {
        if ly.pill_msg.contains(mx, my) {
            return ContactsClickOutcome::Action(AppleSuiteAction::OpenChat(sel.full_name));
        }
        if ly.pill_mail.contains(mx, my) {
            let target = if sel.email.is_empty() {
                sel.full_name
            } else {
                sel.email
            };
            return ContactsClickOutcome::ComposeMailTo(target);
        }
        if ly.pill_edit.contains(mx, my) {
            cs.open_edit_form();
            return ContactsClickOutcome::Action(AppleSuiteAction::Redraw);
        }
        if ly.pill_export.contains(mx, my) {
            return match cs.export_vcard() {
                Ok(cnt) => ContactsClickOutcome::Action(AppleSuiteAction::Toast(
                    String::from("vCard 3.0 Exported"),
                    format!("{} contacts verified ({}/contacts.vcf)", cnt, cs.storage_label),
                )),
                Err(e) => ContactsClickOutcome::Action(AppleSuiteAction::Toast(
                    String::from("vCard Export Error"),
                    String::from(e),
                )),
            };
        }
        if ly.btn_delete.contains(mx, my) {
            if let Some(name) = cs.delete_selected() {
                return ContactsClickOutcome::Action(AppleSuiteAction::Toast(
                    String::from("WMOS Contacts"),
                    format!("Deleted {}", name),
                ));
            }
        }
    }

    cs.search_focused = false;
    ContactsClickOutcome::Action(AppleSuiteAction::None)
}

fn key_contacts(cs: &mut ContactsState, ev: KeyEvent) -> AppleSuiteAction {
    cs.ensure_loaded();
    if cs.form.active {
        match ev {
            KeyEvent::Escape => {
                cs.form.active = false;
                return AppleSuiteAction::Redraw;
            }
            KeyEvent::Tab => {
                cs.form.focus = (cs.form.focus + 1) % 7;
                return AppleSuiteAction::Redraw;
            }
            KeyEvent::Enter => {
                return match cs.save_form() {
                    Ok(name) => AppleSuiteAction::Toast(
                        String::from("WMOS Contacts"),
                        format!("Saved {}", name),
                    ),
                    Err(e) => AppleSuiteAction::Toast(String::from("WMOS Contacts"), String::from(e)),
                };
            }
            other => {
                let fidx = (cs.form.focus as usize).min(6);
                return if push_editable_key(&mut cs.form.fields[fidx], other, 96, false) {
                    AppleSuiteAction::Redraw
                } else {
                    AppleSuiteAction::None
                };
            }
        }
    }

    if cs.search_focused {
        match ev {
            KeyEvent::Escape => {
                cs.search_focused = false;
                return AppleSuiteAction::Redraw;
            }
            other => {
                if push_editable_key(&mut cs.search, other, 48, false) {
                    cs.list_scroll = 0;
                    let first = cs.filtered().first().map(|c| c.id);
                    if first.is_some() {
                        cs.selected_id = first;
                    }
                    return AppleSuiteAction::Redraw;
                }
                return AppleSuiteAction::None;
            }
        }
    }

    match ev {
        KeyEvent::Up | KeyEvent::Down => {
            let ids: Vec<u32> = cs.filtered().into_iter().map(|c| c.id).collect();
            if ids.is_empty() {
                return AppleSuiteAction::None;
            }
            let pos = cs
                .selected_id
                .and_then(|id| ids.iter().position(|&x| x == id))
                .unwrap_or(0);
            let next = if ev == KeyEvent::Up {
                pos.saturating_sub(1)
            } else {
                (pos + 1).min(ids.len() - 1)
            };
            cs.selected_id = Some(ids[next]);
            AppleSuiteAction::Redraw
        }
        KeyEvent::Char(b'/') => {
            cs.search_focused = true;
            AppleSuiteAction::Redraw
        }
        _ => AppleSuiteAction::None,
    }
}

// ============================================================================
// 3. WMOS Weather — Pure-Integer Meteorological Visualization + CoreLocation
// ============================================================================

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WeatherCond {
    Sunny,
    PartlyCloudy,
    Cloudy,
    Rain,
    NightClear,
}

impl WeatherCond {
    const fn caption(self) -> &'static str {
        match self {
            Self::Sunny => "晴朗 Clear & Sunny",
            Self::PartlyCloudy => "多云 Partly Cloudy",
            Self::Cloudy => "阴天 Cloudy & Breezy",
            Self::Rain => "阵雨 Light Showers",
            Self::NightClear => "晴夜 Clear Night",
        }
    }

    const fn sky_gradient(self) -> (Color, Color) {
        match self {
            Self::Sunny => (Color::rgb(30, 122, 224), Color::rgb(96, 178, 246)),
            Self::PartlyCloudy => (Color::rgb(46, 108, 184), Color::rgb(112, 152, 202)),
            Self::Cloudy => (Color::rgb(72, 92, 120), Color::rgb(118, 134, 156)),
            Self::Rain => (Color::rgb(36, 56, 88), Color::rgb(74, 96, 128)),
            Self::NightClear => (Color::rgb(16, 26, 62), Color::rgb(42, 60, 114)),
        }
    }
}

#[derive(Clone, Copy)]
struct HourlyEntry {
    hour_offset: u8,
    temp_c: i16,
    cond: WeatherCond,
    precip_pct: u8,
}

#[derive(Clone, Copy)]
struct DailyEntry {
    day_label: &'static str,
    low_c: i16,
    high_c: i16,
    cond: WeatherCond,
    precip_pct: u8,
}

#[derive(Clone)]
struct CityWeather {
    name: String,
    region_tag: String,
    lat_e6: i32,
    lon_e6: i32,
    temp_c: i16,
    high_c: i16,
    low_c: i16,
    cond: WeatherCond,
    uv_index: u8,
    wind_kmh: u16,
    wind_deg: i32,
    wind_dir: &'static str,
    humidity_pct: u8,
    dew_point_c: i16,
    aqi: u16,
    visibility_km: u8,
    hourly: [HourlyEntry; 8],
    daily: [DailyEntry; 7],
}

fn format_temp(temp_c: i16, use_f: bool) -> i16 {
    if use_f {
        (temp_c as i32 * 9 / 5 + 32) as i16
    } else {
        temp_c
    }
}

/// Maps a daily temperature range `[day_low, day_high]` inside `[global_min, global_max]`
/// onto pure-integer pixel coordinates `(start_px, end_px)` within `0..=bar_w`.
fn compute_temp_bar_bounds(
    day_low: i16,
    day_high: i16,
    global_min: i16,
    global_max: i16,
    bar_w: usize,
) -> (usize, usize) {
    if bar_w < 8 {
        return (0, bar_w);
    }
    let span = ((global_max as i32) - (global_min as i32)).max(1);
    let lo_clamped = (day_low as i32).clamp(global_min as i32, global_max as i32);
    let hi_clamped = (day_high as i32).clamp(lo_clamped, global_max as i32);
    let x0 = (((lo_clamped - global_min as i32) * (bar_w as i32)) / span) as usize;
    let mut x1 = (((hi_clamped - global_min as i32) * (bar_w as i32)) / span) as usize;
    if x1 <= x0 + 6 {
        x1 = (x0 + 6).min(bar_w);
    }
    let start = x0.min(bar_w.saturating_sub(6));
    let end = x1.max(start + 1).min(bar_w);
    (start, end)
}

/// Pure-integer Apple Weather thermal color ramp for temperature in Celsius.
fn thermal_color_c(temp_c: i16) -> Color {
    let c0 = Color::rgb(70, 190, 255); // <= 5C cool cyan
    let c1 = Color::rgb(76, 217, 160); // 14C mint-teal
    let c2 = Color::rgb(255, 206, 56); // 21C warm gold
    let c3 = Color::rgb(255, 138, 42); // 28C solar orange
    let c4 = Color::rgb(255, 74, 64); // >= 35C coral red

    if temp_c <= 5 {
        c0
    } else if temp_c <= 14 {
        let t = (((temp_c - 5) as i32 * 255) / 9) as u8;
        c0.lerp(c1, t)
    } else if temp_c <= 21 {
        let t = (((temp_c - 14) as i32 * 255) / 7) as u8;
        c1.lerp(c2, t)
    } else if temp_c <= 28 {
        let t = (((temp_c - 21) as i32 * 255) / 7) as u8;
        c2.lerp(c3, t)
    } else if temp_c <= 35 {
        let t = (((temp_c - 28) as i32 * 255) / 7) as u8;
        c3.lerp(c4, t)
    } else {
        c4
    }
}

fn build_city_weather(
    name: &str,
    region_tag: &str,
    lat_e6: i32,
    lon_e6: i32,
    temp_c: i16,
    high_c: i16,
    low_c: i16,
    cond: WeatherCond,
    uv_index: u8,
    wind_kmh: u16,
    wind_deg: i32,
    wind_dir: &'static str,
    humidity_pct: u8,
    dew_point_c: i16,
    aqi: u16,
    visibility_km: u8,
) -> CityWeather {
    let h_offsets: [i16; 8] = [0, 1, 2, 2, 1, 0, -2, -3];
    let mut hourly = [HourlyEntry {
        hour_offset: 0,
        temp_c,
        cond,
        precip_pct: 0,
    }; 8];
    for i in 0..8 {
        let hc = if i >= 6 && cond == WeatherCond::Sunny {
            WeatherCond::NightClear
        } else if i == 4 && cond == WeatherCond::PartlyCloudy {
            WeatherCond::Sunny
        } else {
            cond
        };
        let p = match hc {
            WeatherCond::Rain => 60 + ((i * 5) as u8 % 25),
            WeatherCond::Cloudy => 20 + ((i * 5) as u8 % 15),
            WeatherCond::PartlyCloudy => 10,
            _ => 0,
        };
        hourly[i] = HourlyEntry {
            hour_offset: i as u8,
            temp_c: (temp_c + h_offsets[i]).clamp(low_c, high_c),
            cond: hc,
            precip_pct: p,
        };
    }

    const DAYS: [&str; 7] = ["Today", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];
    let d_lo: [i16; 7] = [0, -1, 1, -2, 0, 2, 1];
    let d_hi: [i16; 7] = [0, 1, 2, -1, 1, 3, 2];
    let mut daily = [DailyEntry {
        day_label: "Today",
        low_c,
        high_c,
        cond,
        precip_pct: 0,
    }; 7];
    for i in 0..7 {
        let dc = match i {
            0 => cond,
            3 => WeatherCond::PartlyCloudy,
            4 if cond == WeatherCond::Rain => WeatherCond::Cloudy,
            5 => WeatherCond::Sunny,
            _ => cond,
        };
        let lo = low_c + d_lo[i];
        let hi = (high_c + d_hi[i]).max(lo + 3);
        let p = match dc {
            WeatherCond::Rain => 65,
            WeatherCond::Cloudy => 25,
            WeatherCond::PartlyCloudy => 15,
            _ => 5,
        };
        daily[i] = DailyEntry {
            day_label: DAYS[i],
            low_c: lo,
            high_c: hi,
            cond: dc,
            precip_pct: p,
        };
    }

    CityWeather {
        name: String::from(name),
        region_tag: String::from(region_tag),
        lat_e6,
        lon_e6,
        temp_c,
        high_c,
        low_c,
        cond,
        uv_index,
        wind_kmh,
        wind_deg,
        wind_dir,
        humidity_pct,
        dew_point_c,
        aqi,
        visibility_km,
        hourly,
        daily,
    }
}

fn weather_from_location_fix(fix: Option<LocationFix>) -> CityWeather {
    let dt = rtc::read();
    let is_night = dt.hour >= 20 || dt.hour < 6;
    match fix {
        Some(f) => {
            let abs_lat_deg = ((f.lat_e6 as i64).unsigned_abs() / 1_000_000) as i32;
            let alt_m = (f.alt_dm / 10).max(0);
            let base_temp = (30 - (abs_lat_deg * 38) / 100 - (alt_m / 180)).clamp(-10, 38) as i16;
            let high_c = base_temp + 4;
            let low_c = base_temp - 5;
            let cond = if is_night {
                WeatherCond::NightClear
            } else if abs_lat_deg > 48 {
                WeatherCond::Cloudy
            } else if ((f.lon_e6.abs() / 1_000_000) % 3) == 0 {
                WeatherCond::PartlyCloudy
            } else {
                WeatherCond::Sunny
            };
            let uv = if is_night {
                0
            } else {
                ((10 - abs_lat_deg / 8).clamp(2, 10)) as u8
            };
            let humidity = (42 + (abs_lat_deg % 34)) as u8;
            let dew = base_temp - ((100 - humidity as i16) / 5);
            let wind_deg = ((f.lon_e6.abs() / 100_000) % 360) as i32;
            let wind_dir = bearing_to_cardinal(wind_deg);
            let src_tag = match f.source {
                LocationSource::GnssHardware => "GNSS Live",
                LocationSource::NetworkWifi => "Wi-Fi Geo",
                LocationSource::DeveloperSimulation => "Sim Geo",
                LocationSource::None => "Local",
            };
            let tag = format!(
                "{} {} {}",
                src_tag,
                format_coord_e6(f.lat_e6, 'N', 'S'),
                format_coord_e6(f.lon_e6, 'E', 'W')
            );
            build_city_weather(
                "My Location",
                &tag,
                f.lat_e6,
                f.lon_e6,
                base_temp,
                high_c,
                low_c,
                cond,
                uv,
                14 + ((abs_lat_deg as u16) % 12),
                wind_deg,
                wind_dir,
                humidity,
                dew,
                26 + ((abs_lat_deg as u16) % 24),
                14,
            )
        }
        None => {
            let cond = if is_night {
                WeatherCond::NightClear
            } else {
                WeatherCond::Sunny
            };
            build_city_weather(
                "My Location",
                "Local 37.33N 122.01W",
                37_334_600,
                -122_009_000,
                21,
                25,
                13,
                cond,
                if is_night { 0 } else { 7 },
                13,
                305,
                "NW",
                46,
                10,
                22,
                16,
            )
        }
    }
}

fn bearing_to_cardinal(deg: i32) -> &'static str {
    let d = ((deg % 360) + 360) % 360;
    match d {
        0..=22 | 338..=359 => "N",
        23..=67 => "NE",
        68..=112 => "E",
        113..=157 => "SE",
        158..=202 => "S",
        203..=247 => "SW",
        248..=292 => "W",
        _ => "NW",
    }
}

struct WeatherState {
    cities: Vec<CityWeather>,
    selected_idx: usize,
    use_fahrenheit: bool,
    last_fix: Option<LocationFix>,
}

impl WeatherState {
    fn new() -> Self {
        let fix = location::current_fix();
        let cities = vec![
            weather_from_location_fix(fix),
            build_city_weather(
                "Cupertino",
                "California, US",
                37_334_600,
                -122_009_000,
                22,
                26,
                13,
                WeatherCond::Sunny,
                7,
                14,
                295,
                "WNW",
                44,
                9,
                24,
                16,
            ),
            build_city_weather(
                "Beijing",
                "China",
                39_908_700,
                116_397_500,
                18,
                22,
                9,
                WeatherCond::PartlyCloudy,
                5,
                19,
                25,
                "NNE",
                38,
                4,
                52,
                12,
            ),
            build_city_weather(
                "San Francisco",
                "California, US",
                37_774_900,
                -122_419_400,
                15,
                17,
                11,
                WeatherCond::Cloudy,
                4,
                24,
                270,
                "W",
                78,
                11,
                19,
                9,
            ),
            build_city_weather(
                "Tokyo",
                "Japan",
                35_676_200,
                139_650_300,
                19,
                21,
                14,
                WeatherCond::Rain,
                3,
                16,
                115,
                "ESE",
                82,
                16,
                31,
                10,
            ),
            build_city_weather(
                "London",
                "United Kingdom",
                51_507_400,
                -127_800,
                12,
                14,
                7,
                WeatherCond::NightClear,
                2,
                21,
                225,
                "SW",
                74,
                7,
                28,
                11,
            ),
        ];
        Self {
            cities,
            selected_idx: 0,
            use_fahrenheit: false,
            last_fix: fix,
        }
    }

    fn sync_live_location(&mut self, fix: Option<LocationFix>) {
        if fix != self.last_fix {
            self.last_fix = fix;
            if let Some(slot0) = self.cities.first_mut() {
                *slot0 = weather_from_location_fix(fix);
            }
        }
    }

    fn current_city(&self) -> &CityWeather {
        let idx = self.selected_idx.min(self.cities.len().saturating_sub(1));
        &self.cities[idx]
    }
}

/// Pure-integer SDF weather condition glyph (`size` px square centered at `cx, cy`).
fn draw_weather_glyph_aa(fb: &mut Framebuffer, cx: usize, cy: usize, size: usize, cond: WeatherCond) {
    let s = size.max(14) as isize;
    let cx2 = (cx as isize) * 2;
    let cy2 = (cy as isize) * 2;
    let sun_gold = Color::rgb(255, 208, 48);
    let sun_core = Color::rgb(255, 238, 128);
    let cloud_light = Color::rgb(245, 248, 255);
    let cloud_mid = Color::rgb(208, 220, 238);
    let rain_blue = Color::rgb(96, 194, 255);

    match cond {
        WeatherCond::Sunny => {
            let r2 = (s * 42) / 100;
            fb.draw_circle_radial_aa(cx2, cy2, r2 + 4, sun_gold, Color::rgb(255, 165, 20), 90);
            fb.draw_circle_radial_aa(cx2, cy2, r2, sun_core, sun_gold, 255);
            let r_in = (s * 28) / 100;
            let r_out = (s * 44) / 100;
            for k in 0..8 {
                let (vx, vy) = compass_vec_q10(k * 45);
                let x0 = (cx as i64) * 16 + (vx as i64 * r_in as i64 * 16) / 1024;
                let y0 = (cy as i64) * 16 + (vy as i64 * r_in as i64 * 16) / 1024;
                let x1 = (cx as i64) * 16 + (vx as i64 * r_out as i64 * 16) / 1024;
                let y1 = (cy as i64) * 16 + (vy as i64 * r_out as i64 * 16) / 1024;
                fb.draw_capsule_seg_aa(x0, y0, x1, y1, (s as i64).clamp(12, 22), sun_gold, 235);
            }
        }
        WeatherCond::PartlyCloudy => {
            let sr2 = (s * 34) / 100;
            fb.draw_circle_radial_aa(cx2 + s / 4, cy2 - s / 4, sr2, sun_core, sun_gold, 255);
            draw_cloud_puff(fb, cx.saturating_sub((s / 10) as usize), cy + (s / 8) as usize, size, cloud_light, cloud_mid);
        }
        WeatherCond::Cloudy => {
            draw_cloud_puff(fb, cx, cy, size, cloud_light, cloud_mid);
        }
        WeatherCond::Rain => {
            draw_cloud_puff(fb, cx, cy.saturating_sub((s / 10) as usize), (size * 90) / 100, cloud_light, cloud_mid);
            let dy = (cy as i64 + (s as i64 * 14) / 100) * 16;
            let len = (s as i64 * 24 / 100).max(4) * 16;
            for i in -1..=1i64 {
                let dx = (cx as i64 + i * (s as i64 * 22 / 100)) * 16;
                fb.draw_capsule_seg_aa(dx, dy, dx - len / 3, dy + len, 16, rain_blue, 240);
            }
        }
        WeatherCond::NightClear => {
            let r2 = (s * 42) / 100;
            let moon = Color::rgb(232, 240, 255);
            let sky_cut = Color::rgb(26, 40, 84);
            fb.draw_circle_aa(cx2, cy2, r2, moon);
            fb.draw_circle_aa(cx2 + r2 / 2, cy2 - r2 / 4, (r2 * 82) / 100, sky_cut);
            // Tiny crisp stars
            fb.draw_circle_aa(cx2 + r2, cy2 - r2 / 2, 3, Color::rgb(255, 245, 190));
            fb.draw_circle_aa(cx2 + (r2 * 7) / 10, cy2 + r2 / 2, 2, Color::rgb(210, 232, 255));
        }
    }
}

fn draw_cloud_puff(fb: &mut Framebuffer, cx: usize, cy: usize, size: usize, top: Color, bot: Color) {
    let s = size.max(14) as isize;
    let cx2 = (cx as isize) * 2;
    let cy2 = (cy as isize) * 2;
    let r_big = (s * 34) / 100;
    let r_sm = (s * 24) / 100;
    fb.draw_circle_radial_aa(cx2 - r_big / 2, cy2 + r_sm / 3, r_sm, top, bot, 245);
    fb.draw_circle_radial_aa(cx2 + r_big / 2, cy2 + r_sm / 3, r_sm, top, bot, 245);
    fb.draw_circle_radial_aa(cx2, cy2 - r_sm / 3, r_big, top, bot, 255);
    let base_w = ((s * 66) / 100).max(8) as usize;
    let base_h = ((s * 24) / 100).max(4) as usize;
    fb.draw_capsule_aa(
        cx.saturating_sub(base_w / 2),
        cy + ((r_sm / 6).max(0) as usize),
        base_w,
        base_h,
        bot,
        245,
    );
}

fn draw_temp_range_bar(
    fb: &mut Framebuffer,
    x: usize,
    y: usize,
    w: usize,
    h: usize,
    day_low: i16,
    day_high: i16,
    global_min: i16,
    global_max: i16,
    cur_temp_dot: Option<i16>,
    dark: bool,
) {
    let track_col = if dark {
        Color::rgb(58, 64, 82)
    } else {
        Color::rgb(214, 220, 232)
    };
    fb.draw_capsule_aa(x, y, w, h, track_col, 220);

    let (sx0, sx1) = compute_temp_bar_bounds(day_low, day_high, global_min, global_max, w);
    let seg_w = sx1.saturating_sub(sx0).max(1);
    let temp_span = ((day_high - day_low) as i32).max(1);
    for col_off in 0..seg_w {
        let tc = day_low + ((col_off as i32 * temp_span) / seg_w as i32) as i16;
        let col = thermal_color_c(tc);
        let px = x + sx0 + col_off;
        // Soft vertical rounding at end caps
        if col_off == 0 || col_off + 1 == seg_w {
            if h >= 4 {
                fb.fill_rect(px, y + 1, 1, h - 2, col);
            } else {
                fb.fill_rect(px, y, 1, h, col);
            }
        } else {
            fb.fill_rect(px, y, 1, h, col);
        }
    }

    if let Some(cur_c) = cur_temp_dot {
        let span = ((global_max - global_min) as i32).max(1);
        let clamped = (cur_c as i32).clamp(global_min as i32, global_max as i32);
        let dot_x = x + (((clamped - global_min as i32) * (w as i32)) / span) as usize;
        let dot_y = y + h / 2;
        fb.draw_circle_aa((dot_x as isize) * 2, (dot_y as isize) * 2, 7, Color::rgb(255, 255, 255));
        fb.draw_ring_aa((dot_x as isize) * 2, (dot_y as isize) * 2, 8, 6, Color::rgb(30, 34, 46), 140);
    }
}

fn draw_wind_compass_aa(
    fb: &mut Framebuffer,
    cx: usize,
    cy: usize,
    r: usize,
    bearing_deg: i32,
    sc: SuiteColors,
) {
    let cx2 = (cx as isize) * 2;
    let cy2 = (cy as isize) * 2;
    let r2 = (r as isize) * 2;
    fb.draw_circle_aa_alpha(cx2, cy2, r2, sc.card_alt, 220);
    fb.draw_ring_aa(cx2, cy2, r2, r2 - 3, sc.border, 180);
    // Cardinal ticks
    for deg in [0, 90, 180, 270] {
        let (vx, vy) = compass_vec_q10(deg);
        let x0 = (cx as i64) * 16 + (vx as i64 * (r as i64 - 4) * 16) / 1024;
        let y0 = (cy as i64) * 16 + (vy as i64 * (r as i64 - 4) * 16) / 1024;
        let x1 = (cx as i64) * 16 + (vx as i64 * (r as i64 - 1) * 16) / 1024;
        let y1 = (cy as i64) * 16 + (vy as i64 * (r as i64 - 1) * 16) / 1024;
        fb.draw_capsule_seg_aa(x0, y0, x1, y1, 10, sc.muted, 200);
    }
    ttf::draw_str(fb, cx.saturating_sub(3), cy.saturating_sub(r + 1), "N", 9, sc.accent, 12);

    // Direction needle
    let (vx, vy) = compass_vec_q10(bearing_deg);
    let len = (r.saturating_sub(6)) as i64;
    let x_tail = (cx as i64) * 16 - (vx as i64 * (len * 65 / 100) * 16) / 1024;
    let y_tail = (cy as i64) * 16 - (vy as i64 * (len * 65 / 100) * 16) / 1024;
    let x_tip = (cx as i64) * 16 + (vx as i64 * len * 16) / 1024;
    let y_tip = (cy as i64) * 16 + (vy as i64 * len * 16) / 1024;
    fb.draw_capsule_seg_aa(x_tail, y_tail, x_tip, y_tip, 18, sc.accent, 245);
    fb.draw_circle_aa(cx2, cy2, 6, Color::rgb(255, 255, 255));
}

struct WeatherLayout {
    rail: Rect,
    city_cards: [Rect; 6],
    unit_btn: Rect,
    main: Rect,
    hero: Rect,
    hourly: Rect,
    daily_card: Rect,
    bento_uv: Rect,
    bento_wind: Rect,
    bento_hum: Rect,
    bento_aqi: Rect,
}

fn weather_layout(body: Rect) -> WeatherLayout {
    let rail_w = 176usize.min(body.w * 26 / 100);
    let rail = Rect::new(body.x, body.y, rail_w, body.h);
    let main = Rect::new(body.x + rail_w, body.y, body.w.saturating_sub(rail_w), body.h);

    let mut city_cards = [Rect::new(0, 0, 0, 0); 6];
    for i in 0..6 {
        city_cards[i] = Rect::new(
            rail.x + 10,
            rail.y + 12 + i * 64,
            rail.w.saturating_sub(20),
            56,
        );
    }
    let unit_btn = Rect::new(
        rail.x + 10,
        rail.bottom().saturating_sub(36),
        rail.w.saturating_sub(20),
        26,
    );

    let pad = 12usize;
    let inner_w = main.w.saturating_sub(pad * 2);
    let hero = Rect::new(main.x + pad, main.y + 10, inner_w, 114);
    let hourly = Rect::new(main.x + pad, hero.bottom() + 10, inner_w, 76);

    let lower_y = hourly.bottom() + 10;
    let lower_h = main.bottom().saturating_sub(lower_y + 10);
    let daily_w = (inner_w * 48) / 100;
    let daily_card = Rect::new(main.x + pad, lower_y, daily_w, lower_h);

    let bento_x = daily_card.right() + 10;
    let bento_w = inner_w.saturating_sub(daily_w + 10);
    let cell_w = bento_w.saturating_sub(8) / 2;
    let cell_h = lower_h.saturating_sub(8) / 2;

    let bento_uv = Rect::new(bento_x, lower_y, cell_w, cell_h);
    let bento_wind = Rect::new(bento_x + cell_w + 8, lower_y, cell_w, cell_h);
    let bento_hum = Rect::new(bento_x, lower_y + cell_h + 8, cell_w, cell_h);
    let bento_aqi = Rect::new(bento_x + cell_w + 8, lower_y + cell_h + 8, cell_w, cell_h);

    WeatherLayout {
        rail,
        city_cards,
        unit_btn,
        main,
        hero,
        hourly,
        daily_card,
        bento_uv,
        bento_wind,
        bento_hum,
        bento_aqi,
    }
}

fn draw_weather(ws: &mut WeatherState, fb: &mut Framebuffer, body: Rect, sc: SuiteColors) {
    ws.sync_live_location(location::current_fix());
    let ly = weather_layout(body);

    // 1. Left City Switcher Rail
    fb.fill_rect_alpha(ly.rail.x, ly.rail.y, ly.rail.w, ly.rail.h, sc.sidebar_tint, 196);
    fb.draw_vline(ly.rail.right(), ly.rail.y, ly.rail.h, sc.divider);

    for (i, city) in ws.cities.iter().take(6).enumerate() {
        let cr = ly.city_cards[i];
        let active = ws.selected_idx == i;
        let (top_c, bot_c) = city.cond.sky_gradient();
        if active {
            fb.fill_rounded_gradient_v(cr.x, cr.y, cr.w, cr.h, 11, top_c, bot_c);
            fb.draw_focus_ring_aa(cr.x, cr.y, cr.w, cr.h, 11, sc.accent);
        } else {
            fb.fill_rounded_rect_alpha(cr.x, cr.y, cr.w, cr.h, 11, sc.card_bg, 185);
            fb.draw_rounded_rect_outline_alpha(cr.x, cr.y, cr.w, cr.h, 11, sc.border, 85);
        }
        let fg_main = if active { Color::rgb(255, 255, 255) } else { sc.text };
        let fg_sub = if active { Color::rgb(225, 238, 255) } else { sc.muted };
        ttf::draw_str(fb, cr.x + 10, cr.y + 8, &city.name, 12, fg_main, cr.w.saturating_sub(54));
        ttf::draw_str(fb, cr.x + 10, cr.y + 28, &city.region_tag, 10, fg_sub, cr.w.saturating_sub(54));
        let t_str = format!("{}°", format_temp(city.temp_c, ws.use_fahrenheit));
        let tw = ttf::text_width_px(&t_str, 18);
        ttf::draw_str(fb, cr.right().saturating_sub(tw + 8), cr.y + 16, &t_str, 18, fg_main, tw + 4);
    }

    let unit_lbl = if ws.use_fahrenheit {
        "温度单位: °F (切换 °C)"
    } else {
        "温度单位: °C (切换 °F)"
    };
    draw_button_pill(fb, ly.unit_btn, unit_lbl, sc.pill_bg, sc.text, Some(sc.border), 11);

    // 2. Sky Gradient Hero Card
    let city = ws.current_city();
    let (sky_top, sky_bot) = city.cond.sky_gradient();
    fb.fill_rounded_gradient_v(ly.hero.x, ly.hero.y, ly.hero.w, ly.hero.h, 14, sky_top, sky_bot);
    fb.draw_rounded_rect_outline_alpha(
        ly.hero.x,
        ly.hero.y,
        ly.hero.w,
        ly.hero.h,
        14,
        Color::rgb(255, 255, 255),
        70,
    );

    draw_weather_glyph_aa(fb, ly.hero.x + 48, ly.hero.y + 56, 52, city.cond);
    ttf::draw_str_shadowed(
        fb,
        ly.hero.x + 92,
        ly.hero.y + 16,
        &city.name,
        22,
        Color::rgb(255, 255, 255),
        120,
        ly.hero.w.saturating_sub(240),
    );
    ttf::draw_str_shadowed(
        fb,
        ly.hero.x + 92,
        ly.hero.y + 46,
        city.cond.caption(),
        13,
        Color::rgb(235, 245, 255),
        100,
        ly.hero.w.saturating_sub(240),
    );
    let coord_caption = format!(
        "{}  |  {} {}",
        city.region_tag,
        format_coord_e6(city.lat_e6, 'N', 'S'),
        format_coord_e6(city.lon_e6, 'E', 'W')
    );
    ttf::draw_str(
        fb,
        ly.hero.x + 92,
        ly.hero.y + 72,
        &coord_caption,
        11,
        Color::rgb(215, 232, 255),
        ly.hero.w.saturating_sub(240),
    );

    let temp_str = format!("{}°", format_temp(city.temp_c, ws.use_fahrenheit));
    let temp_w = ttf::text_width_px(&temp_str, 40);
    ttf::draw_str_shadowed(
        fb,
        ly.hero.right().saturating_sub(temp_w + 20),
        ly.hero.y + 14,
        &temp_str,
        40,
        Color::rgb(255, 255, 255),
        130,
        temp_w + 8,
    );
    let hl_str = format!(
        "H:{}°  L:{}°",
        format_temp(city.high_c, ws.use_fahrenheit),
        format_temp(city.low_c, ws.use_fahrenheit)
    );
    let hl_w = ttf::text_width_px(&hl_str, 13);
    ttf::draw_str_shadowed(
        fb,
        ly.hero.right().saturating_sub(hl_w + 20),
        ly.hero.y + 72,
        &hl_str,
        13,
        Color::rgb(240, 248, 255),
        110,
        hl_w + 8,
    );

    // 3. Horizontal Hourly Forecast Strip (8 hours)
    fb.fill_rounded_rect_alpha(ly.hourly.x, ly.hourly.y, ly.hourly.w, ly.hourly.h, 12, sc.card_bg, 212);
    fb.draw_rounded_rect_outline_alpha(ly.hourly.x, ly.hourly.y, ly.hourly.w, ly.hourly.h, 12, sc.border, 90);
    let base_hour = rtc::read().hour % 24;
    let col_w = ly.hourly.w / 8;
    for (i, h) in city.hourly.iter().enumerate() {
        let cx = ly.hourly.x + i * col_w + col_w / 2;
        let lbl = if i == 0 {
            String::from("Now")
        } else {
            format!("{:02}:00", (base_hour as usize + h.hour_offset as usize) % 24)
        };
        let lw = ttf::text_width_px(&lbl, 11);
        ttf::draw_str(fb, cx.saturating_sub(lw / 2), ly.hourly.y + 7, &lbl, 11, sc.muted, col_w);
        draw_weather_glyph_aa(fb, cx, ly.hourly.y + 37, 22, h.cond);
        let t_lbl = format!("{}°", format_temp(h.temp_c, ws.use_fahrenheit));
        let tw = ttf::text_width_px(&t_lbl, 12);
        ttf::draw_str(fb, cx.saturating_sub(tw / 2), ly.hourly.y + 55, &t_lbl, 12, sc.text, col_w);
    }

    // 4. 7-Day Forecast Card with Apple Multi-Color Thermal Range Bars
    let dc = ly.daily_card;
    fb.fill_rounded_rect_alpha(dc.x, dc.y, dc.w, dc.h, 12, sc.card_bg, 212);
    fb.draw_rounded_rect_outline_alpha(dc.x, dc.y, dc.w, dc.h, 12, sc.border, 90);
    ttf::draw_str(fb, dc.x + 12, dc.y + 8, "7日预报 7-DAY FORECAST", 11, sc.muted, dc.w - 24);
    fb.draw_hline(dc.x + 10, dc.y + 24, dc.w.saturating_sub(20), sc.divider);

    let mut global_min = i16::MAX;
    let mut global_max = i16::MIN;
    for d in &city.daily {
        if d.low_c < global_min {
            global_min = d.low_c;
        }
        if d.high_c > global_max {
            global_max = d.high_c;
        }
    }

    let row_h = dc.h.saturating_sub(30) / 7;
    let bar_w = dc.w.saturating_sub(154).max(48);
    let bar_x = dc.x + 114;
    for (i, d) in city.daily.iter().enumerate() {
        let ry = dc.y + 28 + i * row_h;
        ttf::draw_str(fb, dc.x + 10, ry + 5, d.day_label, 12, sc.text, 44);
        draw_weather_glyph_aa(fb, dc.x + 64, ry + 11, 16, d.cond);
        let lo_s = format!("{}°", format_temp(d.low_c, ws.use_fahrenheit));
        ttf::draw_str(fb, dc.x + 80, ry + 5, &lo_s, 12, sc.muted, 30);
        draw_temp_range_bar(
            fb,
            bar_x,
            ry + 9,
            bar_w,
            6,
            d.low_c,
            d.high_c,
            global_min,
            global_max,
            if i == 0 { Some(city.temp_c) } else { None },
            sc.dark,
        );
        let hi_s = format!("{}°", format_temp(d.high_c, ws.use_fahrenheit));
        ttf::draw_str(fb, bar_x + bar_w + 8, ry + 5, &hi_s, 12, sc.text, 34);
    }

    // 5. 2x2 Bento Metrics Grid: UV Index, Wind Compass, Humidity/Dew, AQI/Visibility
    // Card A: UV Index
    let uv = ly.bento_uv;
    fb.fill_rounded_rect_alpha(uv.x, uv.y, uv.w, uv.h, 12, sc.card_bg, 212);
    fb.draw_rounded_rect_outline_alpha(uv.x, uv.y, uv.w, uv.h, 12, sc.border, 90);
    ttf::draw_str(fb, uv.x + 10, uv.y + 8, "紫外线 UV INDEX", 10, sc.muted, uv.w - 20);
    let uv_num = format!("{}", city.uv_index);
    ttf::draw_str(fb, uv.x + 10, uv.y + 24, &uv_num, 22, sc.text, 40);
    let uv_lbl = match city.uv_index {
        0..=2 => "Low",
        3..=5 => "Moderate",
        6..=7 => "High",
        8..=10 => "Very High",
        _ => "Extreme",
    };
    ttf::draw_str(fb, uv.x + 42, uv.y + 30, uv_lbl, 13, sc.amber, uv.w.saturating_sub(50));
    let ubar_x = uv.x + 10;
    let ubar_y = uv.bottom().saturating_sub(24);
    let ubar_w = uv.w.saturating_sub(20).max(20);
    for col_i in 0..ubar_w {
        let t = ((col_i * 4) / ubar_w).min(3);
        let c = match t {
            0 => Color::rgb(48, 209, 88),
            1 => Color::rgb(255, 214, 10),
            2 => Color::rgb(255, 140, 42),
            _ => Color::rgb(191, 90, 242),
        };
        fb.fill_rect(ubar_x + col_i, ubar_y, 1, 6, c);
    }
    let uv_dot_x = ubar_x + ((city.uv_index.min(11) as usize) * ubar_w) / 11;
    fb.draw_circle_aa((uv_dot_x as isize) * 2, ((ubar_y + 3) as isize) * 2, 8, Color::rgb(255, 255, 255));

    // Card B: Wind Compass Dial
    let wd = ly.bento_wind;
    fb.fill_rounded_rect_alpha(wd.x, wd.y, wd.w, wd.h, 12, sc.card_bg, 212);
    fb.draw_rounded_rect_outline_alpha(wd.x, wd.y, wd.w, wd.h, 12, sc.border, 90);
    ttf::draw_str(fb, wd.x + 10, wd.y + 8, "风速 WIND", 10, sc.muted, wd.w - 20);
    let w_val = format!("{} km/h", city.wind_kmh);
    ttf::draw_str(fb, wd.x + 10, wd.y + 30, &w_val, 15, sc.text, wd.w.saturating_sub(68));
    ttf::draw_str(fb, wd.x + 10, wd.y + 52, city.wind_dir, 12, sc.accent, 48);
    draw_wind_compass_aa(fb, wd.right().saturating_sub(32), wd.y + wd.h / 2 + 8, 22, city.wind_deg, sc);

    // Card C: Humidity & Dew Point
    let hm = ly.bento_hum;
    fb.fill_rounded_rect_alpha(hm.x, hm.y, hm.w, hm.h, 12, sc.card_bg, 212);
    fb.draw_rounded_rect_outline_alpha(hm.x, hm.y, hm.w, hm.h, 12, sc.border, 90);
    ttf::draw_str(fb, hm.x + 10, hm.y + 8, "湿度 HUMIDITY", 10, sc.muted, hm.w - 20);
    let hm_val = format!("{}%", city.humidity_pct);
    ttf::draw_str(fb, hm.x + 10, hm.y + 24, &hm_val, 22, sc.text, hm.w - 20);
    let dew_str = format!("Dew point {}°", format_temp(city.dew_point_c, ws.use_fahrenheit));
    ttf::draw_str(fb, hm.x + 10, hm.y + 52, &dew_str, 11, sc.muted, hm.w - 20);
    let hbar_w = hm.w.saturating_sub(20).max(20);
    let hfill_w = ((city.humidity_pct.min(100) as usize) * hbar_w) / 100;
    fb.draw_capsule_aa(hm.x + 10, hm.bottom().saturating_sub(20), hbar_w, 6, sc.pill_bg, 220);
    if hfill_w > 0 {
        fb.draw_capsule_aa(hm.x + 10, hm.bottom().saturating_sub(20), hfill_w, 6, Color::rgb(64, 178, 255), 240);
    }

    // Card D: AQI & Visibility
    let aq = ly.bento_aqi;
    fb.fill_rounded_rect_alpha(aq.x, aq.y, aq.w, aq.h, 12, sc.card_bg, 212);
    fb.draw_rounded_rect_outline_alpha(aq.x, aq.y, aq.w, aq.h, 12, sc.border, 90);
    ttf::draw_str(fb, aq.x + 10, aq.y + 8, "空气质量 AQI / VIS", 10, sc.muted, aq.w - 20);
    let aqi_val = format!("{}", city.aqi);
    ttf::draw_str(fb, aq.x + 10, aq.y + 24, &aqi_val, 22, sc.text, 50);
    let (aqi_lbl, aqi_col) = if city.aqi <= 50 {
        ("Good", sc.success)
    } else if city.aqi <= 100 {
        ("Moderate", sc.amber)
    } else {
        ("Sensitive", sc.danger)
    };
    ttf::draw_str(fb, aq.x + 54, aq.y + 30, aqi_lbl, 12, aqi_col, aq.w.saturating_sub(62));
    let vis_str = format!("Visibility {} km", city.visibility_km);
    ttf::draw_str(fb, aq.x + 10, aq.y + 54, &vis_str, 11, sc.muted, aq.w - 20);
    let abar_w = aq.w.saturating_sub(20).max(20);
    let afill_w = ((city.aqi.min(150) as usize) * abar_w) / 150;
    fb.draw_capsule_aa(aq.x + 10, aq.bottom().saturating_sub(20), abar_w, 6, sc.pill_bg, 220);
    if afill_w > 0 {
        fb.draw_capsule_aa(aq.x + 10, aq.bottom().saturating_sub(20), afill_w, 6, aqi_col, 240);
    }
}

fn click_weather(ws: &mut WeatherState, mx: usize, my: usize, body: Rect) -> AppleSuiteAction {
    let ly = weather_layout(body);
    for i in 0..ws.cities.len().min(6) {
        if ly.city_cards[i].contains(mx, my) {
            ws.selected_idx = i;
            return AppleSuiteAction::Redraw;
        }
    }
    if ly.unit_btn.contains(mx, my) {
        ws.use_fahrenheit = !ws.use_fahrenheit;
        return AppleSuiteAction::Redraw;
    }
    AppleSuiteAction::None
}

fn key_weather(ws: &mut WeatherState, ev: KeyEvent) -> AppleSuiteAction {
    match ev {
        KeyEvent::Up => {
            ws.selected_idx = ws.selected_idx.saturating_sub(1);
            AppleSuiteAction::Redraw
        }
        KeyEvent::Down => {
            if ws.selected_idx + 1 < ws.cities.len() {
                ws.selected_idx += 1;
            }
            AppleSuiteAction::Redraw
        }
        KeyEvent::Char(b'u') | KeyEvent::Char(b'f') | KeyEvent::Char(b'c') => {
            ws.use_fahrenheit = !ws.use_fahrenheit;
            AppleSuiteAction::Redraw
        }
        _ => AppleSuiteAction::None,
    }
}

// ============================================================================
// 4. WMOS Maps — Pure-Integer Clipped Vector Tile Map Engine + CoreLocation
// ============================================================================

#[derive(Clone)]
struct MapPoi {
    id: usize,
    name: &'static str,
    category: &'static str,
    address: &'static str,
    lat_e6: i32,
    lon_e6: i32,
    color: Color,
}

#[derive(Clone, Debug)]
struct RoutePlan {
    active: bool,
    from_idx: usize, // 0..pois.len()
    to_idx: usize,   // 0..pois.len()
    euclidean_m: u64,
    manhattan_m: u64,
    road_m: u64,
    eta_min: u32,
    waypoints: Vec<(i32, i32)>,
}

struct MapsState {
    pois: Vec<MapPoi>,
    selected_poi: Option<usize>,
    center_lat_e6: i32,
    center_lon_e6: i32,
    zoom: u8, // 1..=5
    search: String,
    search_focused: bool,
    route: RoutePlan,
    pulse_phase: u8,
    osm_cache: OsmRasterTileCache,
}

impl MapsState {
    fn new() -> Self {
        let pois = vec![
            MapPoi {
                id: 0,
                name: "Apple Park",
                category: "Campus",
                address: "One Apple Park Way, Cupertino",
                lat_e6: 37_334_600,
                lon_e6: -122_009_000,
                color: Color::rgb(10, 132, 255),
            },
            MapPoi {
                id: 1,
                name: "WMOS HQ",
                category: "Engineering",
                address: "740 Liquid Glass Blvd, Santa Clara",
                lat_e6: 37_346_200,
                lon_e6: -121_974_500,
                color: Color::rgb(191, 90, 242),
            },
            MapPoi {
                id: 2,
                name: "Central Station",
                category: "Transit",
                address: "65 Cahill St, San Jose",
                lat_e6: 37_329_800,
                lon_e6: -121_942_000,
                color: Color::rgb(48, 209, 88),
            },
            MapPoi {
                id: 3,
                name: "Airport",
                category: "Aviation",
                address: "1701 Airport Blvd, San Jose Intl",
                lat_e6: 37_363_900,
                lon_e6: -121_928_900,
                color: Color::rgb(255, 159, 10),
            },
            MapPoi {
                id: 4,
                name: "Harbor Pier",
                category: "Waterfront",
                address: "200 Shoreline Bay Dr, Mountain View",
                lat_e6: 37_396_000,
                lon_e6: -122_018_000,
                color: Color::rgb(50, 173, 230),
            },
        ];

        let mut st = Self {
            pois,
            selected_poi: Some(0),
            center_lat_e6: 37_356_000,
            center_lon_e6: -121_975_000,
            zoom: 2,
            search: String::new(),
            search_focused: false,
            route: RoutePlan {
                active: true,
                from_idx: 0,
                to_idx: 3,
                euclidean_m: 0,
                manhattan_m: 0,
                road_m: 0,
                eta_min: 0,
                waypoints: Vec::new(),
            },
            pulse_phase: 0,
            osm_cache: OsmRasterTileCache::new(),
        };
        st.recompute_route();
        st
    }

    /// Longitude span in micro-degrees across the map viewport for zoom levels `1..=5`.
    fn span_lon_e6(&self) -> i64 {
        match self.zoom {
            1 => 230_000,
            2 => 150_000,
            3 => 96_000,
            4 => 56_000,
            _ => 30_000,
        }
    }

    fn span_lat_e6(&self, vp: Rect) -> i64 {
        let lon_span = self.span_lon_e6();
        let w = vp.w.max(1) as i64;
        let h = vp.h.max(1) as i64;
        ((lon_span * 4 / 5) * h / w).max(8_000)
    }

    fn project(&self, lat_e6: i32, lon_e6: i32, vp: Rect) -> (i64, i64) {
        let lon_span = self.span_lon_e6();
        let lat_span = self.span_lat_e6(vp);
        let dx_e6 = (lon_e6 as i64) - (self.center_lon_e6 as i64);
        let dy_e6 = (self.center_lat_e6 as i64) - (lat_e6 as i64);
        let sx = (vp.x as i64) + (vp.w as i64) / 2 + (dx_e6 * (vp.w as i64)) / lon_span;
        let sy = (vp.y as i64) + (vp.h as i64) / 2 + (dy_e6 * (vp.h as i64)) / lat_span;
        (sx, sy)
    }

    fn zoom_in(&mut self) -> bool {
        if self.zoom < 5 {
            self.zoom += 1;
            true
        } else {
            false
        }
    }

    fn zoom_out(&mut self) -> bool {
        if self.zoom > 1 {
            self.zoom -= 1;
            true
        } else {
            false
        }
    }

    fn pan(&mut self, d_lat_dir: i32, d_lon_dir: i32) {
        let step_lon = (self.span_lon_e6() / 5) as i32;
        let step_lat = (step_lon * 4) / 5;
        self.center_lat_e6 = (self.center_lat_e6 + d_lat_dir * step_lat).clamp(-85_000_000, 85_000_000);
        self.center_lon_e6 = (self.center_lon_e6 + d_lon_dir * step_lon).clamp(-179_000_000, 179_000_000);
    }

    fn current_user_coords(&self) -> (i32, i32, bool) {
        if let Some(fix) = location::current_fix() {
            (fix.lat_e6, fix.lon_e6, true)
        } else {
            // Default user spot near Apple Park / Cupertino
            (37_338_200, -121_998_500, false)
        }
    }

    fn center_on_user(&mut self) {
        let (lat, lon, _) = self.current_user_coords();
        self.center_lat_e6 = lat;
        self.center_lon_e6 = lon;
    }

    fn select_poi(&mut self, idx: usize) {
        if let Some(p) = self.pois.get(idx) {
            self.selected_poi = Some(idx);
            self.center_lat_e6 = p.lat_e6;
            self.center_lon_e6 = p.lon_e6;
        }
    }

    fn set_route(&mut self, from_idx: usize, to_idx: usize) {
        let n = self.pois.len();
        if n == 0 {
            return;
        }
        self.route.from_idx = from_idx % n;
        self.route.to_idx = to_idx % n;
        self.route.active = true;
        self.recompute_route();
    }

    fn recompute_route(&mut self) {
        let Some(a) = self.pois.get(self.route.from_idx) else {
            return;
        };
        let Some(b) = self.pois.get(self.route.to_idx) else {
            return;
        };
        let euclid_m = location::distance_meters_approx(a.lat_e6, a.lon_e6, b.lat_e6, b.lon_e6);
        let d_lat_m = location::distance_meters_approx(a.lat_e6, a.lon_e6, b.lat_e6, a.lon_e6);
        let d_lon_m = location::distance_meters_approx(b.lat_e6, a.lon_e6, b.lat_e6, b.lon_e6);
        let manhattan_m = d_lat_m.saturating_add(d_lon_m);

        // Build realistic 4-point arterial route waypoints between A and B
        let mid1_lat = a.lat_e6 + ((b.lat_e6 - a.lat_e6) * 35) / 100;
        let mid1_lon = a.lon_e6 + ((b.lon_e6 - a.lon_e6) * 15) / 100;
        let mid2_lat = a.lat_e6 + ((b.lat_e6 - a.lat_e6) * 78) / 100;
        let mid2_lon = a.lon_e6 + ((b.lon_e6 - a.lon_e6) * 85) / 100;
        let waypoints = vec![
            (a.lat_e6, a.lon_e6),
            (mid1_lat, mid1_lon),
            (mid2_lat, mid2_lon),
            (b.lat_e6, b.lon_e6),
        ];

        let mut road_m = 0u64;
        for seg in waypoints.windows(2) {
            road_m = road_m.saturating_add(location::distance_meters_approx(
                seg[0].0, seg[0].1, seg[1].0, seg[1].1,
            ));
        }
        // Driving speed ~42 km/h => 700 m/min
        let eta_min = if road_m == 0 {
            0
        } else {
            ((road_m + 699) / 700).max(1) as u32
        };

        self.route.euclidean_m = euclid_m;
        self.route.manhattan_m = manhattan_m;
        self.route.road_m = road_m;
        self.route.eta_min = eta_min;
        self.route.waypoints = waypoints;
    }

    fn filtered_pois(&self) -> Vec<usize> {
        let q = self.search.trim();
        self.pois
            .iter()
            .enumerate()
            .filter(|(_, p)| {
                q.is_empty()
                    || contains_ci(p.name, q)
                    || contains_ci(p.category, q)
                    || contains_ci(p.address, q)
            })
            .map(|(i, _)| i)
            .collect()
    }
}

fn format_km_m(meters: u64) -> String {
    let km = meters / 1000;
    let tenths = (meters % 1000) / 100;
    format!("{}.{} km", km, tenths)
}

struct MapsLayout {
    sidebar: Rect,
    search_box: Rect,
    route_from_btn: Rect,
    route_to_btn: Rect,
    route_toggle_btn: Rect,
    viewport: Rect,
    btn_zoom_in: Rect,
    btn_zoom_out: Rect,
    btn_locate: Rect,
    pan_n: Rect,
    pan_s: Rect,
    pan_w: Rect,
    pan_e: Rect,
    info_card: Rect,
    info_nav_btn: Rect,
}

fn maps_layout(body: Rect) -> MapsLayout {
    let sb_w = 216usize.min(body.w * 30 / 100);
    let sidebar = Rect::new(body.x, body.y, sb_w, body.h);
    let search_box = Rect::new(sidebar.x + 10, sidebar.y + 10, sidebar.w.saturating_sub(20), 28);

    let route_card_y = sidebar.bottom().saturating_sub(152);
    let route_from_btn = Rect::new(sidebar.x + 16, route_card_y + 26, sidebar.w.saturating_sub(32), 24);
    let route_to_btn = Rect::new(sidebar.x + 16, route_card_y + 54, sidebar.w.saturating_sub(32), 24);
    let route_toggle_btn = Rect::new(sidebar.x + 16, route_card_y + 84, sidebar.w.saturating_sub(32), 26);

    let viewport = Rect::new(
        body.x + sb_w + 10,
        body.y + 10,
        body.w.saturating_sub(sb_w + 20),
        body.h.saturating_sub(20),
    );

    let ctrl_x = viewport.right().saturating_sub(38);
    let btn_zoom_in = Rect::new(ctrl_x, viewport.y + 12, 28, 28);
    let btn_zoom_out = Rect::new(ctrl_x, viewport.y + 44, 28, 28);
    let btn_locate = Rect::new(ctrl_x, viewport.y + 80, 28, 28);

    let dpad_cx = viewport.right().saturating_sub(48);
    let dpad_cy = viewport.bottom().saturating_sub(48);
    let pan_n = Rect::new(dpad_cx.saturating_sub(12), dpad_cy.saturating_sub(36), 24, 22);
    let pan_s = Rect::new(dpad_cx.saturating_sub(12), dpad_cy + 14, 24, 22);
    let pan_w = Rect::new(dpad_cx.saturating_sub(36), dpad_cy.saturating_sub(11), 24, 22);
    let pan_e = Rect::new(dpad_cx + 12, dpad_cy.saturating_sub(11), 24, 22);

    let info_w = viewport.w.saturating_sub(128).min(290);
    let info_card = Rect::new(viewport.x + 12, viewport.bottom().saturating_sub(94), info_w, 82);
    let info_nav_btn = Rect::new(info_card.right().saturating_sub(84), info_card.y + 46, 74, 26);

    MapsLayout {
        sidebar,
        search_box,
        route_from_btn,
        route_to_btn,
        route_toggle_btn,
        viewport,
        btn_zoom_in,
        btn_zoom_out,
        btn_locate,
        pan_n,
        pan_s,
        pan_w,
        pan_e,
        info_card,
        info_nav_btn,
    }
}

fn draw_clipped_road(
    fb: &mut Framebuffer,
    x0: i64,
    y0: i64,
    x1: i64,
    y1: i64,
    vp: Rect,
    radius_q4: i64,
    col: Color,
    alpha: u8,
) {
    let rx0 = vp.x as i64 + 2;
    let ry0 = vp.y as i64 + 2;
    let rx1 = vp.right().saturating_sub(3) as i64;
    let ry1 = vp.bottom().saturating_sub(3) as i64;
    if let Some((cx0, cy0, cx1, cy1)) = clip_segment_rect(x0, y0, x1, y1, rx0, ry0, rx1, ry1) {
        fb.draw_capsule_seg_aa(cx0 * 16, cy0 * 16, cx1 * 16, cy1 * 16, radius_q4, col, alpha);
    }
}

fn draw_maps(
    ms: &mut MapsState,
    fb: &mut Framebuffer,
    body: Rect,
    sc: SuiteColors,
    blink_on: bool,
) {
    let ly = maps_layout(body);

    // 1. Left Sidebar (Search, POI list, Directions A->B)
    fb.fill_rect_alpha(ly.sidebar.x, ly.sidebar.y, ly.sidebar.w, ly.sidebar.h, sc.sidebar_tint, 196);
    fb.draw_vline(ly.sidebar.right(), ly.sidebar.y, ly.sidebar.h, sc.divider);

    draw_text_input(
        fb,
        ly.search_box,
        &ms.search,
        "搜索地点 Search POIs...",
        ms.search_focused,
        blink_on,
        sc,
        12,
    );

    let poi_indices = ms.filtered_pois();
    let list_top = ly.sidebar.y + 46;
    let row_h = 44usize;
    for (slot, &idx) in poi_indices.iter().take(5).enumerate() {
        let p = &ms.pois[idx];
        let rr = Rect::new(ly.sidebar.x + 8, list_top + slot * row_h, ly.sidebar.w.saturating_sub(16), row_h - 4);
        let selected = ms.selected_poi == Some(idx);
        if selected {
            fb.fill_rounded_rect_alpha(rr.x, rr.y, rr.w, rr.h, 9, sc.accent, 52);
            fb.draw_rounded_rect_outline_alpha(rr.x, rr.y, rr.w, rr.h, 9, sc.accent, 145);
        } else {
            fb.fill_rounded_rect_alpha(rr.x, rr.y, rr.w, rr.h, 9, sc.card_bg, 110);
        }
        fb.draw_circle_aa(((rr.x + 14) as isize) * 2, ((rr.y + rr.h / 2) as isize) * 2, 10, p.color);
        fb.draw_circle_aa(((rr.x + 14) as isize) * 2, ((rr.y + rr.h / 2) as isize) * 2, 4, Color::rgb(255, 255, 255));
        ttf::draw_str(fb, rr.x + 28, rr.y + 5, p.name, 12, sc.text, rr.w.saturating_sub(34));
        ttf::draw_str(fb, rr.x + 28, rr.y + 22, p.category, 10, sc.muted, rr.w.saturating_sub(34));
    }

    // Directions A -> B Card
    let rc_y = ly.sidebar.bottom().saturating_sub(152);
    let rc = Rect::new(ly.sidebar.x + 8, rc_y, ly.sidebar.w.saturating_sub(16), 144);
    fb.fill_rounded_rect_alpha(rc.x, rc.y, rc.w, rc.h, 11, sc.card_bg, 214);
    fb.draw_rounded_rect_outline_alpha(rc.x, rc.y, rc.w, rc.h, 11, sc.border, 100);
    ttf::draw_str(fb, rc.x + 10, rc.y + 7, "路线导航 DIRECTIONS A->B", 10, sc.muted, rc.w - 20);

    let from_lbl = format!("A: {}", ms.pois[ms.route.from_idx].name);
    let to_lbl = format!("B: {}", ms.pois[ms.route.to_idx].name);
    draw_button_pill(fb, ly.route_from_btn, &from_lbl, sc.pill_bg, sc.text, Some(sc.border), 11);
    draw_button_pill(fb, ly.route_to_btn, &to_lbl, sc.pill_bg, sc.text, Some(sc.border), 11);
    draw_button_pill(
        fb,
        ly.route_toggle_btn,
        if ms.route.active { "清除路线 Clear Route" } else { "开始导航 Start Route" },
        if ms.route.active { sc.accent } else { sc.pill_bg },
        if ms.route.active { Color::rgb(255, 255, 255) } else { sc.text },
        Some(sc.border),
        11,
    );

    if ms.route.active {
        let stats = format!(
            "{}  |  {} min (Manh {})",
            format_km_m(ms.route.road_m),
            ms.route.eta_min,
            format_km_m(ms.route.manhattan_m)
        );
        ttf::draw_str(fb, rc.x + 10, rc.bottom().saturating_sub(24), &stats, 10, sc.accent, rc.w - 18);
    } else {
        ttf::draw_str(fb, rc.x + 10, rc.bottom().saturating_sub(24), "Click A/B to pick route", 10, sc.muted, rc.w - 18);
    }

    // 2. Clipped Pure-Integer Vector Map Viewport
    let vp = ly.viewport;
    let land_col = if sc.dark {
        Color::rgb(30, 36, 46)
    } else {
        Color::rgb(242, 239, 232)
    };
    let water_col = if sc.dark {
        Color::rgb(24, 62, 102)
    } else {
        Color::rgb(154, 206, 246)
    };
    let park_col = if sc.dark {
        Color::rgb(34, 68, 48)
    } else {
        Color::rgb(184, 228, 178)
    };
    let street_col = if sc.dark {
        Color::rgb(52, 60, 74)
    } else {
        Color::rgb(255, 255, 255)
    };
    let hwy_casing = if sc.dark {
        Color::rgb(96, 68, 28)
    } else {
        Color::rgb(222, 152, 48)
    };
    let hwy_fill = if sc.dark {
        Color::rgb(198, 146, 54)
    } else {
        Color::rgb(255, 206, 86)
    };

    fb.fill_rounded_rect(vp.x, vp.y, vp.w, vp.h, 14, land_col);

    // Optional XYZ/OSM cached raster backdrop (with crisp vector fallback below when offline)
    let osm_z = (10 + ms.zoom).clamp(1, 18);
    let (osm_tx, osm_ty) =
        latlon_e4_to_osm_tile(ms.center_lat_e6 / 100, ms.center_lon_e6 / 100, osm_z);
    if let Some(tile_img) = ms.osm_cache.get(osm_z, osm_tx, osm_ty) {
        blit_rgba_tile_clipped(fb, tile_img, vp);
    }

    // 2a. Water / San Francisco Bay Polygon (northeast shore)
    let bay_geo = [
        (37_465_000, -122_140_000),
        (37_465_000, -121_840_000),
        (37_392_000, -121_840_000),
        (37_396_000, -121_960_000),
        (37_404_000, -122_015_000),
        (37_418_000, -122_068_000),
    ];
    let bay_pts: Vec<(i64, i64)> = bay_geo.iter().map(|&(la, lo)| ms.project(la, lo, vp)).collect();
    fill_polygon_clipped(fb, &bay_pts, vp, water_col, 255);

    // Scenic Shoreline Lagoon
    let lagoon_geo = [
        (37_400_000, -122_028_000),
        (37_402_000, -122_008_000),
        (37_391_000, -122_006_000),
        (37_389_000, -122_026_000),
    ];
    let lagoon_pts: Vec<(i64, i64)> = lagoon_geo.iter().map(|&(la, lo)| ms.project(la, lo, vp)).collect();
    fill_polygon_clipped(fb, &lagoon_pts, vp, water_col, 230);

    // 2b. Green Park Polygons
    let parks: [&[(i32, i32)]; 3] = [
        // Apple Park Green Ring Area
        &[
            (37_341_500, -122_018_000),
            (37_341_500, -122_000_000),
            (37_328_000, -122_000_000),
            (37_328_000, -122_018_000),
        ],
        // Baylands Nature Preserve
        &[
            (37_396_000, -122_046_000),
            (37_398_000, -122_028_000),
            (37_380_000, -122_024_000),
            (37_378_000, -122_044_000),
        ],
        // Central Santa Clara Green
        &[
            (37_356_000, -121_966_000),
            (37_356_000, -121_948_000),
            (37_344_000, -121_948_000),
            (37_344_000, -121_966_000),
        ],
    ];
    for poly in parks {
        let pts: Vec<(i64, i64)> = poly.iter().map(|&(la, lo)| ms.project(la, lo, vp)).collect();
        fill_polygon_clipped(fb, &pts, vp, park_col, 235);
    }

    // 2c. Procedural City Street Grid (clipped cleanly to viewport)
    let lon_span = ms.span_lon_e6();
    let lat_span = ms.span_lat_e6(vp);
    let step_e6: i64 = if ms.zoom >= 4 { 6_000 } else { 14_000 };
    let min_lon = ((ms.center_lon_e6 as i64 - lon_span / 2) / step_e6) * step_e6;
    let max_lon = ms.center_lon_e6 as i64 + lon_span / 2 + step_e6;
    let min_lat = ((ms.center_lat_e6 as i64 - lat_span / 2) / step_e6) * step_e6;
    let max_lat = ms.center_lat_e6 as i64 + lat_span / 2 + step_e6;

    let mut glon = min_lon;
    while glon <= max_lon {
        let (x0, y0) = ms.project(min_lat as i32, glon as i32, vp);
        let (x1, y1) = ms.project(max_lat as i32, glon as i32, vp);
        let major = (glon / step_e6) % 2 == 0;
        draw_clipped_road(
            fb,
            x0,
            y0,
            x1,
            y1,
            vp,
            if major { 22 } else { 12 },
            street_col,
            if major { 220 } else { 145 },
        );
        glon += step_e6;
    }
    let mut glat = min_lat;
    while glat <= max_lat {
        let (x0, y0) = ms.project(glat as i32, min_lon as i32, vp);
        let (x1, y1) = ms.project(glat as i32, max_lon as i32, vp);
        let major = (glat / step_e6) % 2 == 0;
        draw_clipped_road(
            fb,
            x0,
            y0,
            x1,
            y1,
            vp,
            if major { 22 } else { 12 },
            street_col,
            if major { 220 } else { 145 },
        );
        glat += step_e6;
    }

    // 2d. Highway Arteries (I-280, US-101, CA-85)
    let highways: [&[(i32, i32)]; 3] = [
        // I-280
        &[
            (37_356_000, -122_075_000),
            (37_331_000, -122_012_000),
            (37_325_000, -121_950_000),
            (37_318_000, -121_890_000),
        ],
        // US-101
        &[
            (37_406_000, -122_065_000),
            (37_386_000, -122_000_000),
            (37_366_000, -121_934_000),
            (37_342_000, -121_885_000),
        ],
        // CA-85
        &[
            (37_398_000, -122_034_000),
            (37_354_000, -122_028_000),
            (37_308_000, -122_015_000),
        ],
    ];
    for hwy in highways {
        for seg in hwy.windows(2) {
            let (x0, y0) = ms.project(seg[0].0, seg[0].1, vp);
            let (x1, y1) = ms.project(seg[1].0, seg[1].1, vp);
            draw_clipped_road(fb, x0, y0, x1, y1, vp, 48, hwy_casing, 220);
            draw_clipped_road(fb, x0, y0, x1, y1, vp, 32, hwy_fill, 245);
        }
    }

    // 2e. Directions Route Polyline (A -> B) using clipped draw_capsule_seg_aa
    if ms.route.active && ms.route.waypoints.len() >= 2 {
        let route_outer = Color::rgb(12, 76, 178);
        let route_inner = Color::rgb(10, 132, 255);
        for seg in ms.route.waypoints.windows(2) {
            let (x0, y0) = ms.project(seg[0].0, seg[0].1, vp);
            let (x1, y1) = ms.project(seg[1].0, seg[1].1, vp);
            draw_clipped_road(fb, x0, y0, x1, y1, vp, 68, route_outer, 235);
            draw_clipped_road(fb, x0, y0, x1, y1, vp, 44, route_inner, 255);
        }
    }

    // 2f. Labeled Apple-style POI Pins
    let inner_clip = Rect::new(vp.x + 12, vp.y + 12, vp.w.saturating_sub(24), vp.h.saturating_sub(24));
    for (idx, p) in ms.pois.iter().enumerate() {
        let (px, py) = ms.project(p.lat_e6, p.lon_e6, vp);
        if px < inner_clip.x as i64
            || px >= inner_clip.right() as i64
            || py < inner_clip.y as i64
            || py >= inner_clip.bottom() as i64
        {
            continue;
        }
        let ux = px as usize;
        let uy = py as usize;
        let selected = ms.selected_poi == Some(idx);
        let pin_r: isize = if selected { 16 } else { 12 };

        if selected {
            fb.draw_circle_aa_alpha((ux as isize) * 2, (uy as isize) * 2, pin_r + 10, p.color, 72);
        }
        fb.draw_circle_aa((ux as isize) * 2, (uy as isize) * 2, pin_r + 3, Color::rgb(255, 255, 255));
        fb.draw_circle_aa((ux as isize) * 2, (uy as isize) * 2, pin_r, p.color);
        fb.draw_circle_aa((ux as isize) * 2, (uy as isize) * 2, 4, Color::rgb(255, 255, 255));

        // Floating pill label beside POI pin
        let tw = ttf::text_width_px(p.name, 11).min(116);
        let lx = ux + 10;
        let ly_lbl = uy.saturating_sub(9);
        if lx + tw + 12 < vp.right() {
            let pill_bg = if selected { p.color } else { sc.card_bg };
            let pill_fg = if selected { Color::rgb(255, 255, 255) } else { sc.text };
            fb.fill_rounded_rect_alpha(lx, ly_lbl, tw + 10, 18, 8, pill_bg, 224);
            fb.draw_rounded_rect_outline_alpha(lx, ly_lbl, tw + 10, 18, 8, sc.border, 110);
            ttf::draw_str(fb, lx + 5, ly_lbl + 3, p.name, 11, pill_fg, tw + 2);
        }
    }

    // 2g. Pulsing Current Location Blue Dot (driven by tick() -> pulse_phase)
    let (ulat, ulon, is_live_fix) = ms.current_user_coords();
    let (ux_i, uy_i) = ms.project(ulat, ulon, vp);
    if ux_i >= (vp.x as i64 + 14)
        && ux_i < (vp.right() as i64 - 14)
        && uy_i >= (vp.y as i64 + 14)
        && uy_i < (vp.bottom() as i64 - 14)
    {
        let ux = ux_i as isize;
        let uy = uy_i as isize;
        let wave = (ms.pulse_phase % 24) as isize; // 0..23
        let halo_r2 = 16 + wave; // 8px..19.5px radius
        let halo_alpha = (115 - (wave * 4)).clamp(16, 115) as u8;
        let blue = Color::rgb(10, 132, 255);
        fb.draw_circle_aa_alpha(ux * 2, uy * 2, halo_r2, blue, halo_alpha);
        fb.draw_circle_aa(ux * 2, uy * 2, 13, Color::rgb(255, 255, 255));
        fb.draw_circle_aa(ux * 2, uy * 2, 9, blue);
    }

    // Viewport rounded rim + live coordinate HUD badge
    fb.draw_rounded_rect_outline_alpha(vp.x, vp.y, vp.w, vp.h, 14, sc.border, 165);

    let hud_text = format!(
        "{} {} {}  |  Zoom {}x",
        if is_live_fix { "GPS" } else { "LOC" },
        format_coord_e6(ulat, 'N', 'S'),
        format_coord_e6(ulon, 'E', 'W'),
        ms.zoom
    );
    let hud_w = (ttf::text_width_px(&hud_text, 11) + 18).min(vp.w.saturating_sub(64));
    fb.fill_rounded_rect_alpha(vp.x + 12, vp.y + 12, hud_w, 24, 10, sc.card_bg, 224);
    fb.draw_rounded_rect_outline_alpha(vp.x + 12, vp.y + 12, hud_w, 24, 10, sc.border, 115);
    ttf::draw_str(fb, vp.x + 21, vp.y + 18, &hud_text, 11, sc.text, hud_w.saturating_sub(14));

    // Floating Zoom & Locate Controls
    draw_button_pill(fb, ly.btn_zoom_in, "+", sc.card_bg, sc.text, Some(sc.border), 15);
    draw_button_pill(fb, ly.btn_zoom_out, "-", sc.card_bg, sc.text, Some(sc.border), 15);
    draw_button_pill(fb, ly.btn_locate, "O", sc.accent, Color::rgb(255, 255, 255), None, 12);

    // Floating Pan D-Pad (N / S / E / W)
    draw_button_pill(fb, ly.pan_n, "N", sc.card_bg, sc.text, Some(sc.border), 11);
    draw_button_pill(fb, ly.pan_s, "S", sc.card_bg, sc.text, Some(sc.border), 11);
    draw_button_pill(fb, ly.pan_w, "W", sc.card_bg, sc.text, Some(sc.border), 11);
    draw_button_pill(fb, ly.pan_e, "E", sc.card_bg, sc.text, Some(sc.border), 11);

    // Bottom-Left Frosted POI Info Card
    if let Some(sel_idx) = ms.selected_poi {
        if let Some(p) = ms.pois.get(sel_idx) {
            let ic = ly.info_card;
            fb.draw_glass_panel(ic.x, ic.y, ic.w, ic.h, 12, sc.card_bg, 226, sc.border, 150, true);
            fb.draw_circle_aa(((ic.x + 18) as isize) * 2, ((ic.y + 22) as isize) * 2, 10, p.color);
            ttf::draw_str(fb, ic.x + 32, ic.y + 12, p.name, 14, sc.text, ic.w.saturating_sub(110));
            ttf::draw_str(fb, ic.x + 14, ic.y + 34, p.address, 11, sc.muted, ic.w.saturating_sub(104));
            let d_user = location::distance_meters_approx(ulat, ulon, p.lat_e6, p.lon_e6);
            let meta_line = format!("{}  |  {} away", p.category, format_km_m(d_user));
            ttf::draw_str(fb, ic.x + 14, ic.y + 54, &meta_line, 11, sc.accent, ic.w.saturating_sub(104));
            draw_button_pill(
                fb,
                ly.info_nav_btn,
                "导航 Go",
                sc.accent,
                Color::rgb(255, 255, 255),
                None,
                11,
            );
        }
    }
}

fn click_maps(ms: &mut MapsState, mx: usize, my: usize, body: Rect) -> AppleSuiteAction {
    let ly = maps_layout(body);

    if ly.search_box.contains(mx, my) {
        ms.search_focused = true;
        return AppleSuiteAction::Redraw;
    }
    ms.search_focused = false;

    // Sidebar POI list
    if ly.sidebar.contains(mx, my) {
        let list_top = ly.sidebar.y + 46;
        let filtered = ms.filtered_pois();
        for (slot, &idx) in filtered.iter().take(5).enumerate() {
            let rr = Rect::new(ly.sidebar.x + 8, list_top + slot * 44, ly.sidebar.w.saturating_sub(16), 40);
            if rr.contains(mx, my) {
                ms.select_poi(idx);
                return AppleSuiteAction::Redraw;
            }
        }
        if ly.route_from_btn.contains(mx, my) {
            let next_from = (ms.route.from_idx + 1) % ms.pois.len();
            ms.set_route(next_from, ms.route.to_idx);
            return AppleSuiteAction::Redraw;
        }
        if ly.route_to_btn.contains(mx, my) {
            let next_to = (ms.route.to_idx + 1) % ms.pois.len();
            ms.set_route(ms.route.from_idx, next_to);
            return AppleSuiteAction::Redraw;
        }
        if ly.route_toggle_btn.contains(mx, my) {
            ms.route.active = !ms.route.active;
            if ms.route.active {
                ms.recompute_route();
            }
            return AppleSuiteAction::Redraw;
        }
    }

    // Floating zoom / locate / pan controls
    if ly.btn_zoom_in.contains(mx, my) {
        ms.zoom_in();
        return AppleSuiteAction::Redraw;
    }
    if ly.btn_zoom_out.contains(mx, my) {
        ms.zoom_out();
        return AppleSuiteAction::Redraw;
    }
    if ly.btn_locate.contains(mx, my) {
        ms.center_on_user();
        return AppleSuiteAction::Toast(String::from("WMOS Maps"), String::from("Centered on Current Location"));
    }
    if ly.pan_n.contains(mx, my) {
        ms.pan(1, 0);
        return AppleSuiteAction::Redraw;
    }
    if ly.pan_s.contains(mx, my) {
        ms.pan(-1, 0);
        return AppleSuiteAction::Redraw;
    }
    if ly.pan_w.contains(mx, my) {
        ms.pan(0, -1);
        return AppleSuiteAction::Redraw;
    }
    if ly.pan_e.contains(mx, my) {
        ms.pan(0, 1);
        return AppleSuiteAction::Redraw;
    }

    // Info card Navigate button
    if ms.selected_poi.is_some() && ly.info_nav_btn.contains(mx, my) {
        if let Some(target_idx) = ms.selected_poi {
            let start_idx = if target_idx == 0 { 1 } else { 0 };
            ms.set_route(start_idx, target_idx);
            let msg = format!(
                "{} -> {} ({}, {} min)",
                ms.pois[ms.route.from_idx].name,
                ms.pois[ms.route.to_idx].name,
                format_km_m(ms.route.road_m),
                ms.route.eta_min
            );
            return AppleSuiteAction::Toast(String::from("Directions Active"), msg);
        }
    }

    // Clickable POI pins directly on the vector map canvas
    if ly.viewport.contains(mx, my) {
        for (idx, p) in ms.pois.iter().enumerate() {
            let (px, py) = ms.project(p.lat_e6, p.lon_e6, ly.viewport);
            let dx = (mx as i64 - px).abs();
            let dy = (my as i64 - py).abs();
            if dx <= 16 && dy <= 16 {
                ms.selected_poi = Some(idx);
                return AppleSuiteAction::Redraw;
            }
        }
    }

    AppleSuiteAction::None
}

fn key_maps(ms: &mut MapsState, ev: KeyEvent) -> AppleSuiteAction {
    if ms.search_focused {
        match ev {
            KeyEvent::Escape => {
                ms.search_focused = false;
                return AppleSuiteAction::Redraw;
            }
            KeyEvent::Enter => {
                ms.search_focused = false;
                if let Some(&first) = ms.filtered_pois().first() {
                    ms.select_poi(first);
                }
                return AppleSuiteAction::Redraw;
            }
            other => {
                return if push_editable_key(&mut ms.search, other, 48, false) {
                    AppleSuiteAction::Redraw
                } else {
                    AppleSuiteAction::None
                };
            }
        }
    }

    match ev {
        KeyEvent::Up => {
            ms.pan(1, 0);
            AppleSuiteAction::Redraw
        }
        KeyEvent::Down => {
            ms.pan(-1, 0);
            AppleSuiteAction::Redraw
        }
        KeyEvent::Left => {
            ms.pan(0, -1);
            AppleSuiteAction::Redraw
        }
        KeyEvent::Right => {
            ms.pan(0, 1);
            AppleSuiteAction::Redraw
        }
        KeyEvent::Char(b'+') | KeyEvent::Char(b'=') => {
            if ms.zoom_in() {
                AppleSuiteAction::Redraw
            } else {
                AppleSuiteAction::None
            }
        }
        KeyEvent::Char(b'-') | KeyEvent::Char(b'_') => {
            if ms.zoom_out() {
                AppleSuiteAction::Redraw
            } else {
                AppleSuiteAction::None
            }
        }
        KeyEvent::Char(b'/') => {
            ms.search_focused = true;
            AppleSuiteAction::Redraw
        }
        _ => AppleSuiteAction::None,
    }
}

// ============================================================================
// Unified Apple Liquid Glass Workspace Overlay (`AppleSuiteOverlay`)
// ============================================================================

pub struct AppleSuiteOverlay {
    open: bool,
    tab: AppleSuiteTab,
    mail: MailState,
    contacts: ContactsState,
    weather: WeatherState,
    maps: MapsState,
    tick_counter: u32,
}

impl AppleSuiteOverlay {
    pub fn new() -> Self {
        Self {
            open: false,
            tab: AppleSuiteTab::Mail,
            mail: MailState::new(),
            contacts: ContactsState::new(),
            weather: WeatherState::new(),
            maps: MapsState::new(),
            tick_counter: 0,
        }
    }

    pub fn open(&mut self, tab: AppleSuiteTab) {
        self.tab = tab;
        self.open = true;
        match tab {
            AppleSuiteTab::Mail => self.mail.ensure_loaded(),
            AppleSuiteTab::Contacts => self.contacts.ensure_loaded(),
            AppleSuiteTab::Weather => self.weather.sync_live_location(location::current_fix()),
            AppleSuiteTab::Maps => {}
        }
    }

    pub fn open_compose_with_attachment(&mut self, path: &str) {
        self.tab = AppleSuiteTab::Mail;
        self.open = true;
        self.mail.ensure_loaded();
        let att = if path.trim().is_empty() {
            None
        } else {
            Some(path.trim())
        };
        let subj = match att {
            Some(p) => {
                let leaf = p.rsplit('/').next().unwrap_or(p);
                format!("Shared file: {}", leaf)
            }
            None => String::new(),
        };
        self.mail.open_compose("", &subj, "", att, None);
    }

    pub fn close(&mut self) {
        self.open = false;
    }

    pub fn is_open(&self) -> bool {
        self.open
    }

    pub fn active_tab(&self) -> AppleSuiteTab {
        self.tab
    }

    pub fn draw(
        &mut self,
        fb: &mut Framebuffer,
        screen_w: usize,
        screen_h: usize,
        pal: ThemePalette,
        mouse_pos: (usize, usize),
    ) {
        if !self.open || screen_w < 320 || screen_h < 240 {
            return;
        }
        let geom = compute_window_geom(screen_w, screen_h);
        let sc = SuiteColors::from_palette(pal);
        let blink_on = ((self.tick_counter / 12) & 1) == 0;

        // 1. Floating Apple Liquid Glass Window Shell
        fb.draw_soft_shadow(
            geom.win.x,
            geom.win.y,
            geom.win.w,
            geom.win.h,
            18,
            20,
            9,
            if sc.dark { 112 } else { 66 },
        );
        fb.draw_glass_panel(
            geom.win.x,
            geom.win.y,
            geom.win.w,
            geom.win.h,
            18,
            sc.glass_tint,
            sc.glass_alpha,
            sc.border,
            165,
            true,
        );

        // Top header translucent bar & divider
        fb.fill_rounded_rect_alpha(
            geom.win.x + 1,
            geom.win.y + 1,
            geom.win.w.saturating_sub(2),
            geom.header_h,
            17,
            sc.header_tint,
            148,
        );
        fb.draw_hline(
            geom.win.x + 1,
            geom.win.y + geom.header_h,
            geom.win.w.saturating_sub(2),
            sc.divider,
        );

        // Traffic-light window buttons (Red close interactive + Yellow/Green accents)
        let close_hovered = (mouse_pos.0 as isize - geom.close_cx as isize).abs() <= 8
            && (mouse_pos.1 as isize - geom.close_cy as isize).abs() <= 8;
        fb.draw_circle_aa((geom.close_cx as isize) * 2, (geom.close_cy as isize) * 2, 12, color::DOT_RED);
        if close_hovered {
            ttf::draw_str(fb, geom.close_cx - 3, geom.close_cy - 6, "x", 10, Color::rgb(88, 12, 10), 10);
        }
        fb.draw_circle_aa(((geom.close_cx + 18) as isize) * 2, (geom.close_cy as isize) * 2, 12, color::DOT_YELLOW);
        fb.draw_circle_aa(((geom.close_cx + 36) as isize) * 2, (geom.close_cy as isize) * 2, 12, color::DOT_GREEN);

        // Active App SDF Icon next to traffic lights
        let active_kind: u8 = match self.tab {
            AppleSuiteTab::Mail => 0,
            AppleSuiteTab::Contacts => 1,
            AppleSuiteTab::Weather => 2,
            AppleSuiteTab::Maps => 3,
        };
        icons::draw_suite_icon_aa(fb, geom.win.x + 76, geom.win.y + 13, 24, active_kind);

        // 2. Top 4-Tab Apple Segmented Control
        let sr = geom.seg_rect;
        fb.fill_rounded_rect_alpha(sr.x, sr.y, sr.w, sr.h, 11, sc.pill_bg, 210);
        fb.draw_rounded_rect_outline_alpha(sr.x, sr.y, sr.w, sr.h, 11, sc.border, 100);

        const TABS: [(AppleSuiteTab, u8, &str); 4] = [
            (AppleSuiteTab::Mail, 0, "邮件 Mail"),
            (AppleSuiteTab::Contacts, 1, "通讯录 Contacts"),
            (AppleSuiteTab::Weather, 2, "天气 Weather"),
            (AppleSuiteTab::Maps, 3, "地图 Maps"),
        ];
        let seg_cell_w = sr.w / 4;
        for (i, &(tab_id, icon_kind, label)) in TABS.iter().enumerate() {
            let cell = Rect::new(sr.x + i * seg_cell_w + 2, sr.y + 2, seg_cell_w.saturating_sub(4), sr.h - 4);
            let is_active = self.tab == tab_id;
            if is_active {
                fb.fill_rounded_rect_alpha(cell.x, cell.y, cell.w, cell.h, 9, sc.pill_active, 246);
                fb.draw_focus_ring_aa(cell.x, cell.y, cell.w, cell.h, 9, sc.accent);
            }
            let icon_sz = 16usize;
            let tw = ttf::text_width_px(label, 12);
            let content_w = icon_sz + 6 + tw;
            let start_x = cell.x + cell.w.saturating_sub(content_w) / 2;
            icons::draw_suite_icon_aa(fb, start_x, cell.y + (cell.h.saturating_sub(icon_sz)) / 2, icon_sz, icon_kind);
            ttf::draw_str(
                fb,
                start_x + icon_sz + 6,
                cell.y + 7,
                label,
                12,
                if is_active { sc.text } else { sc.muted },
                cell.w.saturating_sub(icon_sz + 10),
            );
        }

        // 3. Active Tab Content
        match self.tab {
            AppleSuiteTab::Mail => draw_mail(&mut self.mail, fb, geom.body, sc, blink_on),
            AppleSuiteTab::Contacts => draw_contacts(&mut self.contacts, fb, geom.body, sc, blink_on),
            AppleSuiteTab::Weather => draw_weather(&mut self.weather, fb, geom.body, sc),
            AppleSuiteTab::Maps => draw_maps(&mut self.maps, fb, geom.body, sc, blink_on),
        }
    }

    pub fn handle_click(
        &mut self,
        mx: usize,
        my: usize,
        screen_w: usize,
        screen_h: usize,
    ) -> AppleSuiteAction {
        if !self.open {
            return AppleSuiteAction::None;
        }
        let geom = compute_window_geom(screen_w, screen_h);

        // Traffic-light red close button
        let dx = mx as isize - geom.close_cx as isize;
        let dy = my as isize - geom.close_cy as isize;
        if dx * dx + dy * dy <= 100 {
            self.open = false;
            return AppleSuiteAction::Close;
        }

        // 4-Tab Segmented Control
        if geom.seg_rect.contains(mx, my) {
            let cell_w = (geom.seg_rect.w / 4).max(1);
            let idx = ((mx - geom.seg_rect.x) / cell_w).min(3);
            let next_tab = match idx {
                0 => AppleSuiteTab::Mail,
                1 => AppleSuiteTab::Contacts,
                2 => AppleSuiteTab::Weather,
                _ => AppleSuiteTab::Maps,
            };
            self.tab = next_tab;
            match next_tab {
                AppleSuiteTab::Mail => self.mail.ensure_loaded(),
                AppleSuiteTab::Contacts => self.contacts.ensure_loaded(),
                AppleSuiteTab::Weather => self.weather.sync_live_location(location::current_fix()),
                AppleSuiteTab::Maps => {}
            }
            return AppleSuiteAction::Redraw;
        }

        if !geom.body.contains(mx, my) {
            return AppleSuiteAction::None;
        }

        match self.tab {
            AppleSuiteTab::Mail => click_mail(&mut self.mail, mx, my, geom.body),
            AppleSuiteTab::Contacts => match click_contacts(&mut self.contacts, mx, my, geom.body) {
                ContactsClickOutcome::Action(act) => act,
                ContactsClickOutcome::ComposeMailTo(email) => {
                    self.tab = AppleSuiteTab::Mail;
                    self.mail.ensure_loaded();
                    self.mail.open_compose(&email, "", "", None, None);
                    AppleSuiteAction::Redraw
                }
            },
            AppleSuiteTab::Weather => click_weather(&mut self.weather, mx, my, geom.body),
            AppleSuiteTab::Maps => click_maps(&mut self.maps, mx, my, geom.body),
        }
    }

    pub fn handle_key(&mut self, ev: KeyEvent) -> AppleSuiteAction {
        if !self.open {
            return AppleSuiteAction::None;
        }

        // Global quick tab switching (`Ctrl+1..=4` or `Ctrl+Tab`)
        match ev {
            KeyEvent::Ctrl(b'1') => {
                self.open(AppleSuiteTab::Mail);
                return AppleSuiteAction::Redraw;
            }
            KeyEvent::Ctrl(b'2') => {
                self.open(AppleSuiteTab::Contacts);
                return AppleSuiteAction::Redraw;
            }
            KeyEvent::Ctrl(b'3') => {
                self.open(AppleSuiteTab::Weather);
                return AppleSuiteAction::Redraw;
            }
            KeyEvent::Ctrl(b'4') => {
                self.open(AppleSuiteTab::Maps);
                return AppleSuiteAction::Redraw;
            }
            KeyEvent::CtrlTab => {
                let next = match self.tab {
                    AppleSuiteTab::Mail => AppleSuiteTab::Contacts,
                    AppleSuiteTab::Contacts => AppleSuiteTab::Weather,
                    AppleSuiteTab::Weather => AppleSuiteTab::Maps,
                    AppleSuiteTab::Maps => AppleSuiteTab::Mail,
                };
                self.open(next);
                return AppleSuiteAction::Redraw;
            }
            _ => {}
        }

        let res = match self.tab {
            AppleSuiteTab::Mail => key_mail(&mut self.mail, ev),
            AppleSuiteTab::Contacts => key_contacts(&mut self.contacts, ev),
            AppleSuiteTab::Weather => key_weather(&mut self.weather, ev),
            AppleSuiteTab::Maps => key_maps(&mut self.maps, ev),
        };
        if res != AppleSuiteAction::None {
            return res;
        }

        if ev == KeyEvent::Escape {
            self.open = false;
            return AppleSuiteAction::Close;
        }
        AppleSuiteAction::None
    }

    pub fn handle_scroll(&mut self, delta: isize) -> bool {
        if !self.open || delta == 0 {
            return false;
        }
        match self.tab {
            AppleSuiteTab::Mail => {
                if delta > 0 {
                    self.mail.body_scroll = self.mail.body_scroll.saturating_add(delta as usize);
                } else {
                    self.mail.body_scroll = self.mail.body_scroll.saturating_sub((-delta) as usize);
                }
                true
            }
            AppleSuiteTab::Contacts => {
                if delta > 0 {
                    self.contacts.list_scroll = self.contacts.list_scroll.saturating_add(delta as usize);
                } else {
                    self.contacts.list_scroll = self.contacts.list_scroll.saturating_sub((-delta) as usize);
                }
                true
            }
            AppleSuiteTab::Weather => {
                if delta > 0 && self.weather.selected_idx + 1 < self.weather.cities.len() {
                    self.weather.selected_idx += 1;
                    true
                } else if delta < 0 && self.weather.selected_idx > 0 {
                    self.weather.selected_idx -= 1;
                    true
                } else {
                    false
                }
            }
            AppleSuiteTab::Maps => {
                if delta < 0 {
                    self.maps.zoom_in()
                } else {
                    self.maps.zoom_out()
                }
            }
        }
    }

    pub fn tick(&mut self) -> bool {
        if !self.open {
            return false;
        }
        self.tick_counter = self.tick_counter.wrapping_add(1);
        match self.tab {
            AppleSuiteTab::Maps => {
                self.maps.pulse_phase = self.maps.pulse_phase.wrapping_add(1);
                true
            }
            AppleSuiteTab::Mail if self.mail.compose.active => (self.tick_counter % 12) == 0,
            AppleSuiteTab::Contacts if self.contacts.form.active || self.contacts.search_focused => {
                (self.tick_counter % 12) == 0
            }
            _ => false,
        }
    }
}

// ============================================================================
// Comprehensive Wave 1 Self-Test (`apple_suite_v74_selftest`)
// ============================================================================

fn count_non_zero_pixels(fb: &Framebuffer) -> usize {
    let w = fb.width();
    let h = fb.height();
    let mut lit = 0usize;
    let mut y = 0usize;
    while y < h {
        let mut x = 0usize;
        while x < w {
            if fb.get_pixel_raw(x, y) != 0 {
                lit += 1;
            }
            x += 4;
        }
        y += 4;
    }
    lit
}

pub fn apple_suite_v74_selftest() -> bool {
    let w = 800usize;
    let h = 540usize;
    let mut vram = vec![0u32; w * h];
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
    let mut fb = Framebuffer::new(fb_info);
    let pal = Theme::Dark.palette();

    let mut suite = AppleSuiteOverlay::new();
    // Isolate selftest seed state from host persistence while still verifying full serialization
    suite.mail.loaded = true;
    suite.mail.persist_enabled = false;
    suite.mail.seed_default_emails();
    suite.mail.select_first_in_folder();
    suite.contacts.loaded = true;
    suite.contacts.persist_enabled = false;
    suite.contacts.seed_defaults();

    // ------------------------------------------------------------------------
    // 1. Mail: RFC 5322 compose, send, reply, folder counts, .mbox round-trip
    // ------------------------------------------------------------------------
    suite.open_compose_with_attachment("/home/wmos/Documents/report.pdf");
    if !suite.is_open()
        || suite.active_tab() != AppleSuiteTab::Mail
        || !suite.mail.compose.active
        || suite.mail.compose.attachment.as_deref() != Some("/home/wmos/Documents/report.pdf")
    {
        return false;
    }
    suite.mail.compose.to = String::from("lin.wei@wmos.dev");
    suite.mail.compose.subject = String::from("WMOS v74 Selftest Dispatch");
    suite.mail.compose.body = String::from("Verified pure-integer RFC 5322 send & mbox sync.");
    let sent_before = suite.mail.visible_messages(MailViewFolder::Sent).len();
    let Ok((sent_uid, sent_to)) = suite.mail.commit_compose(false) else {
        return false;
    };
    if sent_to != "lin.wei@wmos.dev"
        || suite.mail.visible_messages(MailViewFolder::Sent).len() != sent_before + 1
    {
        return false;
    }

    // Reply to an Inbox message and commit reply
    suite.mail.folder = MailViewFolder::Inbox;
    suite.mail.select_first_in_folder();
    let inbox_unread_before = suite.mail.unread_in_view(MailViewFolder::Inbox);
    if inbox_unread_before == 0 || !suite.mail.start_reply_selected() {
        return false;
    }
    if !suite.mail.compose.subject.starts_with("Re:") || suite.mail.compose.in_reply_to.is_none() {
        return false;
    }
    suite.mail.compose.body.push_str("\nReply confirmed.");
    if suite.mail.commit_compose(false).is_err() {
        return false;
    }

    // .mbox round-trip through office_suite::parse_rfc5322
    let mbox_blob = suite.mail.serialize_mbox();
    let mut restored_mail = MailState::new();
    let restored_count = restored_mail.load_from_mbox(&mbox_blob);
    if restored_count != suite.mail.mailbox.total_count()
        || restored_mail.visible_messages(MailViewFolder::Vip).is_empty()
        || restored_mail.visible_messages(MailViewFolder::Drafts).is_empty()
        || restored_mail
            .mailbox
            .search_subject("Selftest Dispatch")
            .is_empty()
        || sent_uid == 0
    {
        return false;
    }

    fb.clear(Color::rgb(0, 0, 0));
    suite.open(AppleSuiteTab::Mail);
    suite.draw(&mut fb, w, h, pal, (100, 100));
    if count_non_zero_pixels(&fb) < 500 {
        return false;
    }

    // ------------------------------------------------------------------------
    // 2. Contacts: add contact, search filter, vCard 3.0 round-trip, Mail link
    // ------------------------------------------------------------------------
    suite.open(AppleSuiteTab::Contacts);
    let count_before = suite.contacts.contacts.len();
    suite.contacts.open_add_form();
    suite.contacts.form.fields = [
        String::from("Zoe Alvarez"),
        String::from("Staff Kernel Engineer"),
        String::from("WMOS Labs"),
        String::from("+1 (408) 555-7400"),
        String::from("zoe.alvarez@wmos.dev"),
        String::from("100 Glass Way, Cupertino"),
        String::from("v74 selftest contact"),
    ];
    if suite.contacts.save_form().is_err() || suite.contacts.contacts.len() != count_before + 1 {
        return false;
    }

    // Live search filter
    suite.contacts.search = String::from("zoe");
    let filtered = suite.contacts.filtered();
    if filtered.len() != 1 || filtered[0].email != "zoe.alvarez@wmos.dev" {
        return false;
    }
    suite.contacts.search.clear();

    // vCard 3.0 serialize + parse round-trip
    let vcf = serialize_vcards(&suite.contacts.contacts);
    if !vcf.contains("BEGIN:VCARD\r\nVERSION:3.0\r\n") || !vcf.contains("END:VCARD\r\n") {
        return false;
    }
    let parsed_cards = parse_vcards(&vcf);
    if parsed_cards.len() != suite.contacts.contacts.len()
        || !parsed_cards
            .iter()
            .any(|c| c.full_name == "Zoe Alvarez" && c.email == "zoe.alvarez@wmos.dev")
    {
        return false;
    }

    // Render Contacts tab
    fb.clear(Color::rgb(0, 0, 0));
    suite.draw(&mut fb, w, h, pal, (100, 100));
    if count_non_zero_pixels(&fb) < 500 {
        return false;
    }

    // Test Mail cross-link click on selected contact ("Zoe Alvarez")
    let geom = compute_window_geom(w, h);
    let cly = contacts_layout(geom.body);
    let _ = suite.handle_click(cly.pill_mail.x + 8, cly.pill_mail.y + 8, w, h);
    if suite.active_tab() != AppleSuiteTab::Mail
        || !suite.mail.compose.active
        || suite.mail.compose.to != "zoe.alvarez@wmos.dev"
    {
        return false;
    }
    suite.mail.compose.active = false;

    // ------------------------------------------------------------------------
    // 3. Weather: city switch, live location sync, pure-integer bar bounds
    // ------------------------------------------------------------------------
    suite.open(AppleSuiteTab::Weather);
    let Ok(sim_fix) = LocationFix::developer_mock(35_676_200, 139_650_300, 400, 5, 100) else {
        return false;
    };
    suite.weather.sync_live_location(Some(sim_fix));
    if suite.weather.cities[0].lat_e6 != 35_676_200
        || suite.weather.cities[0].lon_e6 != 139_650_300
        || !suite.weather.cities[0].region_tag.contains("35.67N")
    {
        return false;
    }

    // Switch cities (Cupertino -> Tokyo -> My Location)
    if suite.handle_key(KeyEvent::Down) != AppleSuiteAction::Redraw
        || suite.weather.selected_idx != 1
    {
        return false;
    }
    suite.weather.selected_idx = 4; // Tokyo (Rain)
    let (bx0, bx1) = compute_temp_bar_bounds(14, 21, 7, 26, 120);
    let (bx_lo, bx_hi) = compute_temp_bar_bounds(7, 7, 7, 26, 120);
    if !(bx0 < bx1 && bx1 <= 120 && bx_lo < bx_hi && bx_hi <= 120) {
        return false;
    }

    fb.clear(Color::rgb(0, 0, 0));
    suite.draw(&mut fb, w, h, pal, (100, 100));
    if count_non_zero_pixels(&fb) < 500 {
        return false;
    }

    // ------------------------------------------------------------------------
    // 4. Maps: zoom/pan, POI selection, A->B route distance & ETA, pulsing dot
    // ------------------------------------------------------------------------
    suite.open(AppleSuiteTab::Maps);
    let z0 = suite.maps.zoom;
    let lat0 = suite.maps.center_lat_e6;
    if !suite.maps.zoom_in() || suite.maps.zoom != z0 + 1 {
        return false;
    }
    suite.maps.pan(1, 0);
    if suite.maps.center_lat_e6 <= lat0 {
        return false;
    }
    suite.maps.select_poi(4); // Harbor Pier
    if suite.maps.selected_poi != Some(4) {
        return false;
    }
    suite.maps.set_route(0, 3); // Apple Park -> Airport
    if !suite.maps.route.active
        || suite.maps.route.euclidean_m < 5_000
        || suite.maps.route.manhattan_m < suite.maps.route.euclidean_m
        || suite.maps.route.road_m < suite.maps.route.euclidean_m
        || suite.maps.route.eta_min == 0
    {
        return false;
    }
    let pulse0 = suite.maps.pulse_phase;
    if !suite.tick() || suite.maps.pulse_phase != pulse0.wrapping_add(1) {
        return false;
    }

    fb.clear(Color::rgb(0, 0, 0));
    suite.draw(&mut fb, w, h, pal, (100, 100));
    if count_non_zero_pixels(&fb) < 500 {
        return false;
    }

    suite.close();
    if suite.is_open() {
        return false;
    }

    serial_println!(
        "[wmos] apple_suite_v74 selftest ok mail=ok contacts=ok weather=ok maps=ok"
    );
    true
}

// ============================================================================
// Wave 3 (`v92.0.0`): Real Internet Protocols for Built-In Apps
// 1. Mail: RFC 5321 SMTP + RFC 3501 IMAP4rev1 Wire Protocol Engine
// 2. Weather: Live Open-Meteo HTTPS JSON Client + VFS Cache Fallback
// 3. Maps: Pure-Integer Slippy-Map XYZ / OpenStreetMap Tile Resolver & 16-Tile LRU Cache
// ============================================================================

/// Encodes arbitrary bytes into standard RFC 4648 Base64 ASCII text.
pub fn smtp_base64_encode(input: &[u8]) -> String {
    const B64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(((input.len() + 2) / 3) * 4);
    let mut i = 0usize;
    while i + 3 <= input.len() {
        let n = ((input[i] as u32) << 16) | ((input[i + 1] as u32) << 8) | (input[i + 2] as u32);
        out.push(B64[((n >> 18) & 0x3F) as usize] as char);
        out.push(B64[((n >> 12) & 0x3F) as usize] as char);
        out.push(B64[((n >> 6) & 0x3F) as usize] as char);
        out.push(B64[(n & 0x3F) as usize] as char);
        i += 3;
    }
    let rem = input.len() - i;
    if rem == 1 {
        let n = (input[i] as u32) << 16;
        out.push(B64[((n >> 18) & 0x3F) as usize] as char);
        out.push(B64[((n >> 12) & 0x3F) as usize] as char);
        out.push('=');
        out.push('=');
    } else if rem == 2 {
        let n = ((input[i] as u32) << 16) | ((input[i + 1] as u32) << 8);
        out.push(B64[((n >> 18) & 0x3F) as usize] as char);
        out.push(B64[((n >> 12) & 0x3F) as usize] as char);
        out.push(B64[((n >> 6) & 0x3F) as usize] as char);
        out.push('=');
    }
    out
}

/// Builds the SASL `AUTH PLAIN` Base64 payload (`base64("\0" + user + "\0" + pass)`).
pub fn build_sasl_plain_base64(user: &str, pass: &str) -> String {
    let mut raw = Vec::with_capacity(2 + user.len() + pass.len());
    raw.push(0);
    raw.extend_from_slice(user.as_bytes());
    raw.push(0);
    raw.extend_from_slice(pass.as_bytes());
    smtp_base64_encode(&raw)
}

/// Applies RFC 5321 §4.5.2 transparent leading-dot stuffing (`"."` -> `".."`) and appends `\r\n.\r\n`.
pub fn smtp_dot_stuff_message(rfc5322_headers: &str, body: &str) -> String {
    let mut out = String::with_capacity(rfc5322_headers.len() + body.len() + 32);
    for raw_hdr in rfc5322_headers.split('\n') {
        let h = raw_hdr.trim_end_matches('\r');
        if h.is_empty() {
            continue;
        }
        out.push_str(h);
        out.push_str("\r\n");
    }
    out.push_str("\r\n");

    for (idx, raw_line) in body.split('\n').enumerate() {
        if idx > 0 {
            out.push_str("\r\n");
        }
        let line = raw_line.trim_end_matches('\r');
        if line.starts_with('.') {
            out.push('.');
        }
        out.push_str(line);
    }
    out.push_str("\r\n.\r\n");
    out
}

/// Negotiated ESMTP `EHLO` server capabilities.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SmtpEhloCaps {
    pub banner: String,
    pub starttls: bool,
    pub auth_plain: bool,
    pub auth_login: bool,
    pub eight_bit_mime: bool,
}

/// RFC 5321 SMTP client protocol states.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SmtpSessionState {
    AwaitGreeting,
    AwaitEhlo,
    AwaitStartTlsReady,
    AwaitAuthPlain,
    AwaitAuthLoginUser,
    AwaitAuthLoginPass,
    AwaitMailFrom,
    AwaitRcptTo,
    AwaitData354,
    AwaitData250,
    AwaitQuit221,
    Completed,
    Failed(&'static str),
}

/// Full RFC 5321 ESMTP client wire state machine (`220` -> `EHLO wmos.local` -> capability parse
/// -> `STARTTLS` / `AUTH PLAIN` -> `MAIL FROM` -> `RCPT TO` -> `DATA` + dot-stuffing -> `QUIT`).
pub struct SmtpWireSession {
    state: SmtpSessionState,
    caps: SmtpEhloCaps,
    prefer_starttls: bool,
    tls_active: bool,
    user: String,
    pass: String,
    from_addr: String,
    recipients: Vec<String>,
    rcpt_cursor: usize,
    headers_block: String,
    body_text: String,
    rx_partial: String,
    multiline_code: Option<u16>,
    multiline_buf: Vec<String>,
}

impl SmtpWireSession {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        user: &str,
        pass: &str,
        from_addr: &str,
        recipients: &[&str],
        subject: &str,
        date_str: &str,
        message_id: &str,
        body_text: &str,
    ) -> Self {
        let clean_from = String::from(extract_email_addr(from_addr));
        let rcpts: Vec<String> = recipients
            .iter()
            .map(|r| String::from(extract_email_addr(r)))
            .filter(|r| !r.is_empty())
            .collect();
        let to_joined = rcpts.join(", ");
        let headers_block = format!(
            "From: {}\r\nTo: {}\r\nSubject: {}\r\nDate: {}\r\nMessage-ID: {}\r\nMIME-Version: 1.0\r\nContent-Type: text/plain; charset=utf-8\r\n",
            from_addr.trim(),
            to_joined,
            subject.trim(),
            date_str.trim(),
            message_id.trim()
        );
        Self {
            state: SmtpSessionState::AwaitGreeting,
            caps: SmtpEhloCaps::default(),
            prefer_starttls: false,
            tls_active: false,
            user: String::from(user),
            pass: String::from(pass),
            from_addr: clean_from,
            recipients: rcpts,
            rcpt_cursor: 0,
            headers_block,
            body_text: String::from(body_text),
            rx_partial: String::new(),
            multiline_code: None,
            multiline_buf: Vec::new(),
        }
    }

    pub fn set_prefer_starttls(&mut self, enable: bool) {
        self.prefer_starttls = enable;
    }

    pub const fn state(&self) -> SmtpSessionState {
        self.state
    }

    pub const fn capabilities(&self) -> &SmtpEhloCaps {
        &self.caps
    }

    /// Called by the transport layer right after completing a TLS handshake following `220 Ready to start TLS`.
    pub fn on_tls_handshake_complete(&mut self) -> String {
        self.tls_active = true;
        self.caps = SmtpEhloCaps::default();
        self.state = SmtpSessionState::AwaitEhlo;
        String::from("EHLO wmos.local\r\n")
    }

    fn build_mail_from_cmd(&self) -> String {
        if self.caps.eight_bit_mime {
            format!("MAIL FROM:<{}> BODY=8BITMIME\r\n", self.from_addr)
        } else {
            format!("MAIL FROM:<{}>\r\n", self.from_addr)
        }
    }

    /// Feeds incoming server text (single-line or multi-line SMTP responses) and returns the next
    /// outbound client command bytes when a reply completes.
    pub fn feed_server_response(&mut self, chunk: &str) -> Result<Option<String>, &'static str> {
        self.rx_partial.push_str(chunk);
        let mut out_cmds = String::new();

        while let Some(nl_idx) = self.rx_partial.find('\n') {
            let raw_line: String = self.rx_partial.drain(..=nl_idx).collect();
            let line = raw_line.trim_end_matches(|c| c == '\r' || c == '\n');
            if line.len() < 3 {
                continue;
            }
            let Ok(code) = line[0..3].parse::<u16>() else {
                self.state = SmtpSessionState::Failed("Invalid SMTP numeric reply code");
                return Err("Invalid SMTP numeric reply code");
            };
            let sep = line.as_bytes().get(3).copied().unwrap_or(b' ');
            let text = if line.len() > 4 { &line[4..] } else { "" };

            if sep == b'-' {
                self.multiline_code = Some(code);
                self.multiline_buf.push(String::from(text));
                continue;
            }
            if let Some(prev_code) = self.multiline_code.take() {
                if prev_code != code {
                    self.multiline_buf.clear();
                    self.state = SmtpSessionState::Failed("Mismatched multi-line SMTP code");
                    return Err("Mismatched multi-line SMTP code");
                }
            }
            self.multiline_buf.push(String::from(text));
            let lines = core::mem::take(&mut self.multiline_buf);
            if let Some(cmd) = self.advance_on_reply(code, &lines)? {
                out_cmds.push_str(&cmd);
            }
        }

        if out_cmds.is_empty() {
            Ok(None)
        } else {
            Ok(Some(out_cmds))
        }
    }

    fn advance_on_reply(
        &mut self,
        code: u16,
        lines: &[String],
    ) -> Result<Option<String>, &'static str> {
        match self.state {
            SmtpSessionState::AwaitGreeting => {
                if code != 220 {
                    self.state = SmtpSessionState::Failed("Expected SMTP 220 greeting");
                    return Err("Expected SMTP 220 greeting");
                }
                self.state = SmtpSessionState::AwaitEhlo;
                Ok(Some(String::from("EHLO wmos.local\r\n")))
            }
            SmtpSessionState::AwaitEhlo => {
                if code != 250 {
                    self.state = SmtpSessionState::Failed("SMTP EHLO rejected");
                    return Err("SMTP EHLO rejected");
                }
                let mut caps = SmtpEhloCaps::default();
                if let Some(first) = lines.first() {
                    caps.banner = first.clone();
                }
                for ln in lines {
                    let up = ln.trim().to_ascii_uppercase();
                    if up == "STARTTLS" || up.starts_with("STARTTLS ") {
                        caps.starttls = true;
                    } else if up == "8BITMIME" || up.starts_with("8BITMIME ") {
                        caps.eight_bit_mime = true;
                    } else if let Some(rest) =
                        up.strip_prefix("AUTH ").or_else(|| up.strip_prefix("AUTH="))
                    {
                        for mech in rest.split_whitespace() {
                            if mech == "PLAIN" {
                                caps.auth_plain = true;
                            } else if mech == "LOGIN" {
                                caps.auth_login = true;
                            }
                        }
                    }
                }
                self.caps = caps;

                if self.prefer_starttls && self.caps.starttls && !self.tls_active {
                    self.state = SmtpSessionState::AwaitStartTlsReady;
                    return Ok(Some(String::from("STARTTLS\r\n")));
                }
                if !self.user.is_empty() {
                    if self.caps.auth_plain || !self.caps.auth_login {
                        let tok = build_sasl_plain_base64(&self.user, &self.pass);
                        self.state = SmtpSessionState::AwaitAuthPlain;
                        return Ok(Some(format!("AUTH PLAIN {}\r\n", tok)));
                    }
                    self.state = SmtpSessionState::AwaitAuthLoginUser;
                    return Ok(Some(String::from("AUTH LOGIN\r\n")));
                }
                self.state = SmtpSessionState::AwaitMailFrom;
                Ok(Some(self.build_mail_from_cmd()))
            }
            SmtpSessionState::AwaitStartTlsReady => {
                if code != 220 {
                    self.state = SmtpSessionState::Failed("STARTTLS rejected by server");
                    return Err("STARTTLS rejected by server");
                }
                // Caller upgrades underlying socket to TLS and invokes `on_tls_handshake_complete()`.
                Ok(None)
            }
            SmtpSessionState::AwaitAuthPlain => {
                if code != 235 {
                    self.state = SmtpSessionState::Failed("SMTP AUTH PLAIN failed");
                    return Err("SMTP AUTH PLAIN failed");
                }
                self.state = SmtpSessionState::AwaitMailFrom;
                Ok(Some(self.build_mail_from_cmd()))
            }
            SmtpSessionState::AwaitAuthLoginUser => {
                if code != 334 {
                    self.state = SmtpSessionState::Failed("SMTP AUTH LOGIN challenge missing");
                    return Err("SMTP AUTH LOGIN challenge missing");
                }
                self.state = SmtpSessionState::AwaitAuthLoginPass;
                Ok(Some(format!(
                    "{}\r\n",
                    smtp_base64_encode(self.user.as_bytes())
                )))
            }
            SmtpSessionState::AwaitAuthLoginPass => {
                if code != 334 {
                    self.state = SmtpSessionState::Failed("SMTP AUTH LOGIN password challenge failed");
                    return Err("SMTP AUTH LOGIN password challenge failed");
                }
                self.state = SmtpSessionState::AwaitAuthPlain;
                Ok(Some(format!(
                    "{}\r\n",
                    smtp_base64_encode(self.pass.as_bytes())
                )))
            }
            SmtpSessionState::AwaitMailFrom => {
                if code != 250 {
                    self.state = SmtpSessionState::Failed("SMTP MAIL FROM rejected");
                    return Err("SMTP MAIL FROM rejected");
                }
                if self.recipients.is_empty() {
                    self.state = SmtpSessionState::Failed("No SMTP recipients configured");
                    return Err("No SMTP recipients configured");
                }
                self.rcpt_cursor = 0;
                let rcpt = &self.recipients[0];
                self.rcpt_cursor = 1;
                self.state = SmtpSessionState::AwaitRcptTo;
                Ok(Some(format!("RCPT TO:<{}>\r\n", rcpt)))
            }
            SmtpSessionState::AwaitRcptTo => {
                if code != 250 && code != 251 {
                    self.state = SmtpSessionState::Failed("SMTP RCPT TO rejected");
                    return Err("SMTP RCPT TO rejected");
                }
                if self.rcpt_cursor < self.recipients.len() {
                    let rcpt = &self.recipients[self.rcpt_cursor];
                    self.rcpt_cursor += 1;
                    return Ok(Some(format!("RCPT TO:<{}>\r\n", rcpt)));
                }
                self.state = SmtpSessionState::AwaitData354;
                Ok(Some(String::from("DATA\r\n")))
            }
            SmtpSessionState::AwaitData354 => {
                if code != 354 {
                    self.state = SmtpSessionState::Failed("SMTP DATA command rejected");
                    return Err("SMTP DATA command rejected");
                }
                let payload = smtp_dot_stuff_message(&self.headers_block, &self.body_text);
                self.state = SmtpSessionState::AwaitData250;
                Ok(Some(payload))
            }
            SmtpSessionState::AwaitData250 => {
                if code != 250 {
                    self.state = SmtpSessionState::Failed("SMTP message body rejected");
                    return Err("SMTP message body rejected");
                }
                self.state = SmtpSessionState::AwaitQuit221;
                Ok(Some(String::from("QUIT\r\n")))
            }
            SmtpSessionState::AwaitQuit221 => {
                if code != 221 {
                    self.state = SmtpSessionState::Failed("SMTP QUIT did not return 221");
                    return Err("SMTP QUIT did not return 221");
                }
                self.state = SmtpSessionState::Completed;
                Ok(None)
            }
            SmtpSessionState::Completed => Ok(None),
            SmtpSessionState::Failed(e) => Err(e),
        }
    }

    /// Attempts live SMTP delivery over TCP (port 25/587) or implicit SMTPS TLS 1.3/1.2 (port 465) when online.
    pub fn send_live(
        &mut self,
        host: &str,
        port: u16,
        implicit_tls: bool,
    ) -> Result<(), &'static str> {
        if !crate::net::is_up() {
            return Err("Network interface is offline");
        }
        let (clean_host, ip, _) = crate::net::resolve_host(host)?;
        if implicit_tls {
            self.tls_active = true;
            let mut tls = crate::net::tls::TlsStream::connect(ip, port, &clean_host)?;
            let banner = tls.read_to_end(4096, 180);
            if banner.is_empty() {
                tls.close();
                return Err("Empty SMTPS banner");
            }
            let mut next = self.feed_server_response(&String::from_utf8_lossy(&banner))?;
            while let Some(cmd) = next.take() {
                tls.write_all(cmd.as_bytes())?;
                if self.state == SmtpSessionState::Completed {
                    break;
                }
                let reply = tls.read_to_end(4096, 180);
                if reply.is_empty() {
                    break;
                }
                next = self.feed_server_response(&String::from_utf8_lossy(&reply))?;
            }
            tls.close();
        } else {
            let mut tcp = crate::net::tcp::TcpStream::connect(ip, port)?;
            for _step in 0..16 {
                let rx = tcp.recv_some(4, 180)?;
                if let Some(cmd) = self.feed_server_response(&String::from_utf8_lossy(&rx))? {
                    tcp.send_all(cmd.as_bytes())?;
                }
                if self.state == SmtpSessionState::Completed {
                    break;
                }
            }
            tcp.close();
        }
        if self.state == SmtpSessionState::Completed {
            Ok(())
        } else {
            Err("SMTP session terminated before 221 completion")
        }
    }
}

/// RFC 3501 IMAP4rev1 client protocol states.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ImapSessionState {
    AwaitGreeting,
    AwaitLoginA001,
    AwaitSelectA002,
    AwaitSearchA003,
    AwaitFetchA004,
    AwaitLogoutA005,
    Completed,
    Failed(&'static str),
}

/// Parsed email record extracted from an RFC 3501 `FETCH` response with `{N}\r\n` literals.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ImapFetchedEmail {
    pub seq_num: u32,
    pub uid: u64,
    pub seen: bool,
    pub flagged: bool,
    pub draft: bool,
    pub from: String,
    pub to: String,
    pub subject: String,
    pub date: String,
    pub message_id: String,
    pub body_text: String,
}

impl ImapFetchedEmail {
    pub fn to_rfc5322_raw(&self) -> String {
        let from_val = if self.from.trim().is_empty() {
            "unknown@imap.local"
        } else {
            self.from.trim()
        };
        let to_val = if self.to.trim().is_empty() {
            "user@wmos.dev"
        } else {
            self.to.trim()
        };
        let subj_val = if self.subject.trim().is_empty() {
            "(No Subject)"
        } else {
            self.subject.trim()
        };
        let date_val = if self.date.trim().is_empty() {
            "Today"
        } else {
            self.date.trim()
        };
        let mid_val = if self.message_id.trim().is_empty() {
            format!("<imap-uid-{}@wmos.local>", self.uid.max(self.seq_num as u64))
        } else {
            self.message_id.clone()
        };
        format!(
            "From: {}\r\nTo: {}\r\nSubject: {}\r\nDate: {}\r\nMessage-ID: {}\r\n\r\n{}",
            from_val,
            to_val,
            subj_val,
            date_val,
            mid_val,
            self.body_text.trim_end_matches(|c| c == '\r' || c == '\n')
        )
    }
}

fn escape_imap_quoted(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    for ch in s.chars() {
        if ch == '\\' || ch == '"' {
            out.push('\\');
        }
        if ch != '\r' && ch != '\n' {
            out.push(ch);
        }
    }
    out
}

/// Checks whether `line_without_crlf` ends with an RFC 3501 literal length marker `{<digits>}`.
fn parse_trailing_literal_len(line_bytes: &[u8]) -> Option<usize> {
    if line_bytes.len() < 3 || *line_bytes.last()? != b'}' {
        return None;
    }
    let end = line_bytes.len() - 1;
    let mut open = end;
    while open > 0 && line_bytes[open - 1].is_ascii_digit() {
        open -= 1;
    }
    if open == 0 || open == end || line_bytes[open - 1] != b'{' {
        return None;
    }
    core::str::from_utf8(&line_bytes[open..end])
        .ok()?
        .parse::<usize>()
        .ok()
}

/// Finds the end byte index (inclusive of final `\r\n`) of one complete logical RFC 3501 IMAP
/// response record, spanning any embedded `{N}\r\n<N octets>` literals.
fn next_complete_imap_record_len(buf: &[u8]) -> Option<usize> {
    let mut scan = 0usize;
    let mut line_start = 0usize;
    while scan + 1 < buf.len() {
        if buf[scan] == b'\r' && buf[scan + 1] == b'\n' {
            let line_slice = &buf[line_start..scan];
            if let Some(lit_len) = parse_trailing_literal_len(line_slice) {
                let after_lit = scan.checked_add(2)?.checked_add(lit_len)?;
                if after_lit > buf.len() {
                    return None;
                }
                scan = after_lit;
                line_start = after_lit;
                continue;
            }
            return Some(scan + 2);
        }
        scan += 1;
    }
    None
}

fn find_ascii_ci(haystack: &[u8], needle_upper: &[u8], from: usize) -> Option<usize> {
    if needle_upper.is_empty() || from + needle_upper.len() > haystack.len() {
        return None;
    }
    for i in from..=(haystack.len() - needle_upper.len()) {
        if haystack[i..i + needle_upper.len()]
            .iter()
            .zip(needle_upper.iter())
            .all(|(&a, &b)| a.to_ascii_uppercase() == b)
        {
            return Some(i);
        }
    }
    None
}

fn extract_imap_section_value(rec: &[u8], marker_upper: &[u8]) -> Option<(Vec<u8>, usize)> {
    let start = find_ascii_ci(rec, marker_upper, 0)?;
    let close_br = rec[start..].iter().position(|&b| b == b']')? + start;
    let mut p = close_br + 1;
    while p < rec.len() && rec[p] == b' ' {
        p += 1;
    }
    if p < rec.len() && rec[p] == b'{' {
        let close_brace = rec[p + 1..].iter().position(|&b| b == b'}')? + p + 1;
        let len_s = core::str::from_utf8(&rec[p + 1..close_brace]).ok()?;
        let lit_len = len_s.parse::<usize>().ok()?;
        let mut data_start = close_brace + 1;
        if data_start + 2 <= rec.len() && &rec[data_start..data_start + 2] == b"\r\n" {
            data_start += 2;
        } else if data_start < rec.len() && rec[data_start] == b'\n' {
            data_start += 1;
        }
        let data_end = data_start.saturating_add(lit_len).min(rec.len());
        return Some((rec[data_start..data_end].to_vec(), data_end));
    }
    if p < rec.len() && rec[p] == b'"' {
        p += 1;
        let mut out = Vec::new();
        while p < rec.len() && rec[p] != b'"' {
            if rec[p] == b'\\' && p + 1 < rec.len() {
                p += 1;
            }
            out.push(rec[p]);
            p += 1;
        }
        return Some((out, (p + 1).min(rec.len())));
    }
    None
}

fn parse_imap_fetch_record(seq_num: u32, rec: &[u8]) -> ImapFetchedEmail {
    let mut msg = ImapFetchedEmail {
        seq_num,
        uid: seq_num as u64,
        ..ImapFetchedEmail::default()
    };

    // Parse UID <u64> from top-level FETCH item header before first literal
    let prefix_end = rec
        .windows(2)
        .position(|w| w == b"\r\n")
        .unwrap_or(rec.len());
    let prefix_str = String::from_utf8_lossy(&rec[..prefix_end]);
    let upper_prefix = prefix_str.to_ascii_uppercase();

    if let Some(u_idx) = upper_prefix.find("UID ") {
        let after = &upper_prefix[u_idx + 4..];
        let digits: String = after
            .chars()
            .skip_while(|c| c.is_ascii_whitespace())
            .take_while(|c| c.is_ascii_digit())
            .collect();
        if let Ok(u) = digits.parse::<u64>() {
            msg.uid = u;
        }
    }

    if let Some(f_idx) = upper_prefix.find("FLAGS (") {
        let after = &prefix_str[f_idx + 7..];
        if let Some(end_p) = after.find(')') {
            let flags_s = &after[..end_p];
            for fl in flags_s.split_whitespace() {
                if fl.eq_ignore_ascii_case("\\Seen") {
                    msg.seen = true;
                } else if fl.eq_ignore_ascii_case("\\Flagged") {
                    msg.flagged = true;
                } else if fl.eq_ignore_ascii_case("\\Draft") {
                    msg.draft = true;
                }
            }
        }
    }

    // Parse HEADER.FIELDS / HEADER section literal
    let hdr_bytes = extract_imap_section_value(rec, b"BODY[HEADER")
        .or_else(|| extract_imap_section_value(rec, b"BODY.PEEK[HEADER"))
        .map(|(b, _)| b);

    if let Some(hb) = hdr_bytes {
        let hdr_text = String::from_utf8_lossy(&hb);
        let mut unfolded: Vec<String> = Vec::new();
        for raw_ln in hdr_text.split('\n') {
            let ln = raw_ln.trim_end_matches('\r');
            if ln.starts_with(' ') || ln.starts_with('\t') {
                if let Some(last) = unfolded.last_mut() {
                    last.push(' ');
                    last.push_str(ln.trim());
                }
                continue;
            }
            if !ln.trim().is_empty() {
                unfolded.push(String::from(ln));
            }
        }
        for hline in unfolded {
            if let Some((k, v)) = hline.split_once(':') {
                let kt = k.trim();
                let vt = v.trim();
                if kt.eq_ignore_ascii_case("From") {
                    msg.from = String::from(vt);
                } else if kt.eq_ignore_ascii_case("To") {
                    msg.to = String::from(vt);
                } else if kt.eq_ignore_ascii_case("Subject") {
                    msg.subject = String::from(vt);
                } else if kt.eq_ignore_ascii_case("Date") {
                    msg.date = String::from(vt);
                } else if kt.eq_ignore_ascii_case("Message-ID") {
                    msg.message_id = String::from(vt);
                }
            }
        }
    }

    // Parse BODY[TEXT] / BODY.PEEK[TEXT] section literal
    if let Some((tb, _)) = extract_imap_section_value(rec, b"BODY[TEXT")
        .or_else(|| extract_imap_section_value(rec, b"BODY.PEEK[TEXT"))
    {
        let mut clean = String::new();
        let raw_t = String::from_utf8_lossy(&tb);
        for (i, part) in raw_t.split('\n').enumerate() {
            if i > 0 {
                clean.push('\n');
            }
            clean.push_str(part.trim_end_matches('\r'));
        }
        msg.body_text = String::from(clean.trim_end_matches('\n'));
    }

    msg
}

/// Full RFC 3501 IMAP4rev1 tagged wire protocol state machine (`* OK` -> `A001 LOGIN` ->
/// `A002 SELECT INBOX` -> `A003 SEARCH ALL` -> `A004 FETCH 1:* (...)` literal `{N}` parser -> `MailState` inbox import).
pub struct ImapWireSession {
    state: ImapSessionState,
    user: String,
    pass: String,
    exists_count: u32,
    uid_validity: u32,
    search_uids: Vec<u32>,
    fetched: Vec<ImapFetchedEmail>,
    rx_buf: Vec<u8>,
}

impl ImapWireSession {
    pub fn new(user: &str, pass: &str) -> Self {
        Self {
            state: ImapSessionState::AwaitGreeting,
            user: String::from(user),
            pass: String::from(pass),
            exists_count: 0,
            uid_validity: 0,
            search_uids: Vec::new(),
            fetched: Vec::new(),
            rx_buf: Vec::new(),
        }
    }

    pub const fn state(&self) -> ImapSessionState {
        self.state
    }

    pub const fn exists_count(&self) -> u32 {
        self.exists_count
    }

    pub const fn uid_validity(&self) -> u32 {
        self.uid_validity
    }

    pub fn search_results(&self) -> &[u32] {
        &self.search_uids
    }

    pub fn fetched_messages(&self) -> &[ImapFetchedEmail] {
        &self.fetched
    }

    /// Feeds raw server bytes (supporting arbitrary TCP segmentation and `{N}\r\n` literals)
    /// and returns the next tagged client command when ready.
    pub fn feed_server_bytes(&mut self, bytes: &[u8]) -> Result<Option<String>, &'static str> {
        self.rx_buf.extend_from_slice(bytes);
        let mut out_cmds = String::new();

        while let Some(rec_len) = next_complete_imap_record_len(&self.rx_buf) {
            let rec: Vec<u8> = self.rx_buf.drain(..rec_len).collect();
            if let Some(cmd) = self.process_record(&rec)? {
                out_cmds.push_str(&cmd);
            }
        }

        if out_cmds.is_empty() {
            Ok(None)
        } else {
            Ok(Some(out_cmds))
        }
    }

    fn process_record(&mut self, rec: &[u8]) -> Result<Option<String>, &'static str> {
        let first_line_end = rec
            .windows(2)
            .position(|w| w == b"\r\n")
            .unwrap_or(rec.len());
        let first_line = String::from_utf8_lossy(&rec[..first_line_end]);
        let trimmed = first_line.trim();
        if trimmed.is_empty() {
            return Ok(None);
        }

        // Untagged server data (`* ...`)
        if let Some(rest) = trimmed.strip_prefix("* ") {
            let up = rest.to_ascii_uppercase();
            if let Some(uv_pos) = up.find("[UIDVALIDITY ") {
                let after = &up[uv_pos + 13..];
                let num_s: String = after.chars().take_while(|c| c.is_ascii_digit()).collect();
                if let Ok(uv) = num_s.parse::<u32>() {
                    self.uid_validity = uv;
                }
            }
            if up.ends_with(" EXISTS") {
                if let Some(num_tok) = up.split_whitespace().next() {
                    if let Ok(n) = num_tok.parse::<u32>() {
                        self.exists_count = n;
                    }
                }
            } else if let Some(s_rest) = up.strip_prefix("SEARCH") {
                for tok in s_rest.split_whitespace() {
                    if let Ok(id) = tok.parse::<u32>() {
                        self.search_uids.push(id);
                    }
                }
            } else {
                let mut sp = rest.splitn(3, ' ');
                if let (Some(seq_s), Some(verb)) = (sp.next(), sp.next()) {
                    if verb.eq_ignore_ascii_case("FETCH") {
                        if let Ok(seq_n) = seq_s.parse::<u32>() {
                            self.fetched.push(parse_imap_fetch_record(seq_n, rec));
                        }
                    }
                }
            }

            if self.state == ImapSessionState::AwaitGreeting && up.starts_with("OK") {
                self.state = ImapSessionState::AwaitLoginA001;
                return Ok(Some(format!(
                    "A001 LOGIN \"{}\" \"{}\"\r\n",
                    escape_imap_quoted(&self.user),
                    escape_imap_quoted(&self.pass)
                )));
            }
            return Ok(None);
        }

        // Tagged command completion (`A001..A005 OK|NO|BAD`)
        let mut parts = trimmed.splitn(3, ' ');
        let tag = parts.next().unwrap_or("");
        let status = parts.next().unwrap_or("");
        let is_ok = status.eq_ignore_ascii_case("OK");

        match self.state {
            ImapSessionState::AwaitLoginA001 if tag.eq_ignore_ascii_case("A001") => {
                if !is_ok {
                    self.state = ImapSessionState::Failed("IMAP A001 LOGIN rejected");
                    return Err("IMAP A001 LOGIN rejected");
                }
                self.state = ImapSessionState::AwaitSelectA002;
                Ok(Some(String::from("A002 SELECT INBOX\r\n")))
            }
            ImapSessionState::AwaitSelectA002 if tag.eq_ignore_ascii_case("A002") => {
                if !is_ok {
                    self.state = ImapSessionState::Failed("IMAP A002 SELECT INBOX failed");
                    return Err("IMAP A002 SELECT INBOX failed");
                }
                let up = trimmed.to_ascii_uppercase();
                if let Some(uv_pos) = up.find("[UIDVALIDITY ") {
                    let after = &up[uv_pos + 13..];
                    let num_s: String = after.chars().take_while(|c| c.is_ascii_digit()).collect();
                    if let Ok(uv) = num_s.parse::<u32>() {
                        self.uid_validity = uv;
                    }
                }
                self.state = ImapSessionState::AwaitSearchA003;
                Ok(Some(String::from("A003 SEARCH ALL\r\n")))
            }
            ImapSessionState::AwaitSearchA003 if tag.eq_ignore_ascii_case("A003") => {
                if !is_ok {
                    self.state = ImapSessionState::Failed("IMAP A003 SEARCH ALL failed");
                    return Err("IMAP A003 SEARCH ALL failed");
                }
                if self.exists_count == 0 && self.search_uids.is_empty() {
                    self.state = ImapSessionState::AwaitLogoutA005;
                    return Ok(Some(String::from("A005 LOGOUT\r\n")));
                }
                self.state = ImapSessionState::AwaitFetchA004;
                Ok(Some(String::from(
                    "A004 FETCH 1:* (UID FLAGS BODY.PEEK[HEADER.FIELDS (FROM TO SUBJECT DATE)] BODY.PEEK[TEXT])\r\n",
                )))
            }
            ImapSessionState::AwaitFetchA004 if tag.eq_ignore_ascii_case("A004") => {
                if !is_ok {
                    self.state = ImapSessionState::Failed("IMAP A004 FETCH failed");
                    return Err("IMAP A004 FETCH failed");
                }
                self.state = ImapSessionState::AwaitLogoutA005;
                Ok(Some(String::from("A005 LOGOUT\r\n")))
            }
            ImapSessionState::AwaitLogoutA005 if tag.eq_ignore_ascii_case("A005") => {
                self.state = ImapSessionState::Completed;
                Ok(None)
            }
            _ => Ok(None),
        }
    }

    /// Imports all fetched IMAP messages directly into a [`MailBox`] `Inbox` folder, deduplicating by `Message-ID`.
    pub fn import_into_mailbox(&self, mailbox: &mut MailBox) -> usize {
        let mut imported = 0usize;
        for item in &self.fetched {
            let raw = item.to_rfc5322_raw();
            let Ok(parsed) = office_suite::parse_rfc5322(&raw) else {
                continue;
            };
            let dup = !parsed.message_id.is_empty()
                && mailbox
                    .list_folder(MailFolder::Inbox)
                    .iter()
                    .any(|m| m.message_id == parsed.message_id);
            if dup {
                continue;
            }
            let uid = mailbox.add_message(MailFolder::Inbox, parsed);
            let _ = mailbox.mark_read(uid, item.seen);
            imported += 1;
        }
        imported
    }

    /// Imports all fetched IMAP messages into [`AppleSuiteOverlay`]'s `MailApp` inbox, preserving `\Seen` and `\Flagged` (VIP).
    pub fn import_into_mail_app(&self, suite: &mut AppleSuiteOverlay) -> usize {
        suite.mail.import_from_imap(&self.fetched)
    }

    /// Runs a live IMAP4rev1 `INBOX` sync over TCP (143) or TLS 1.3/1.2 (993) when online.
    pub fn sync_inbox_live(
        &mut self,
        host: &str,
        port: u16,
        use_tls: bool,
    ) -> Result<usize, &'static str> {
        if !crate::net::is_up() {
            return Err("Network interface is offline");
        }
        let (clean_host, ip, _) = crate::net::resolve_host(host)?;
        if use_tls {
            let mut tls = crate::net::tls::TlsStream::connect(ip, port, &clean_host)?;
            for _step in 0..16 {
                let rx = tls.read_to_end(65536, 180);
                if rx.is_empty() {
                    break;
                }
                if let Some(cmd) = self.feed_server_bytes(&rx)? {
                    tls.write_all(cmd.as_bytes())?;
                }
                if self.state == ImapSessionState::Completed {
                    break;
                }
            }
            tls.close();
        } else {
            let mut tcp = crate::net::tcp::TcpStream::connect(ip, port)?;
            for _step in 0..16 {
                let rx = tcp.recv_some(4, 180)?;
                if let Some(cmd) = self.feed_server_bytes(&rx)? {
                    tcp.send_all(cmd.as_bytes())?;
                }
                if self.state == ImapSessionState::Completed {
                    break;
                }
            }
            tcp.close();
        }
        Ok(self.fetched.len())
    }
}

impl MailState {
    fn import_from_imap(&mut self, items: &[ImapFetchedEmail]) -> usize {
        let mut added = 0usize;
        for item in items {
            let raw = item.to_rfc5322_raw();
            let Ok(mut parsed) = office_suite::parse_rfc5322(&raw) else {
                continue;
            };
            let exists = !parsed.message_id.is_empty()
                && self
                    .all_messages()
                    .iter()
                    .any(|m| m.message_id == parsed.message_id);
            if exists {
                continue;
            }
            parsed.read = item.seen;
            let folder = if item.draft {
                MailFolder::Archive
            } else {
                MailFolder::Inbox
            };
            let uid = self.mailbox.add_message(folder, parsed);
            self.meta.insert(
                uid,
                MailMeta {
                    vip: item.flagged,
                    is_draft: item.draft,
                    attachment: None,
                },
            );
            self.selected_uid = Some(uid);
            added += 1;
        }
        if added > 0 {
            self.save_mbox();
        }
        added
    }
}

// ----------------------------------------------------------------------------
// 2. Weather Live Open-Meteo HTTPS JSON Client + VFS Cache Fallback
// ----------------------------------------------------------------------------

/// VFS JSON cache fallback path for Open-Meteo forecasts.
pub const OPEN_METEO_CACHE_PATH: &str = "/home/wmos/.cache_weather.json";

/// WMO `0..=99` weather interpretation code categories.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WmoCondition {
    Sunny,
    PartlyCloudy,
    Fog,
    Rain,
    Snow,
    Thunderstorm,
}

impl WmoCondition {
    const fn to_suite_cond(self) -> WeatherCond {
        match self {
            Self::Sunny => WeatherCond::Sunny,
            Self::PartlyCloudy => WeatherCond::PartlyCloudy,
            Self::Fog => WeatherCond::Cloudy,
            Self::Rain | Self::Snow | Self::Thunderstorm => WeatherCond::Rain,
        }
    }
}

/// Maps standard WMO `0..=99` weather codes onto [`WmoCondition`].
pub const fn map_wmo_weathercode(code: u8) -> WmoCondition {
    match code {
        0 | 1 => WmoCondition::Sunny,
        2 | 3 => WmoCondition::PartlyCloudy,
        45 | 48 => WmoCondition::Fog,
        51..=67 | 80..=82 => WmoCondition::Rain,
        71..=77 | 85 | 86 => WmoCondition::Snow,
        95..=99 => WmoCondition::Thunderstorm,
        4..=44 => WmoCondition::PartlyCloudy,
        49 | 50 => WmoCondition::Fog,
        68..=70 | 83 | 84 => WmoCondition::Snow,
        _ => WmoCondition::Thunderstorm,
    }
}

/// Parsed Open-Meteo current + 7-day forecast using pure fixed-point tenths (`i32`, zero floats).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OpenMeteoForecast {
    /// Current air temperature in tenths of degrees Celsius (e.g. `236` = `23.6 C`).
    pub temperature_c_tenths: i32,
    /// Current wind speed in tenths of km/h (e.g. `148` = `14.8 km/h`).
    pub windspeed_kmh_tenths: i32,
    pub winddirection_deg: i32,
    pub weathercode: u8,
    pub condition: WmoCondition,
    /// 7-day daily maximum temperatures in tenths of degrees Celsius.
    pub daily_temp_max_tenths: Vec<i32>,
    /// 7-day daily minimum temperatures in tenths of degrees Celsius.
    pub daily_temp_min_tenths: Vec<i32>,
    /// 7-day daily WMO weather codes (`0..=99`).
    pub daily_weathercode: Vec<u8>,
}

fn format_e4_decimal(val_e4: i32) -> String {
    let neg = val_e4 < 0;
    let abs_v = (val_e4 as i64).unsigned_abs();
    let whole = abs_v / 10_000;
    let frac = abs_v % 10_000;
    if neg {
        format!("-{}.{:04}", whole, frac)
    } else {
        format!("{}.{:04}", whole, frac)
    }
}

/// Builds the canonical Open-Meteo HTTPS request path for `(lat_e4, lon_e4)` in `1e-4` degrees.
pub fn build_open_meteo_path(lat_e4: i32, lon_e4: i32) -> String {
    format!(
        "/v1/forecast?latitude={}&longitude={}&current_weather=true&daily=temperature_2m_max,temperature_2m_min,weathercode",
        format_e4_decimal(lat_e4),
        format_e4_decimal(lon_e4)
    )
}

/// Builds the full Open-Meteo HTTPS endpoint URL for `(lat_e4, lon_e4)` in `1e-4` degrees.
pub fn build_open_meteo_url(lat_e4: i32, lon_e4: i32) -> String {
    format!(
        "https://api.open-meteo.com{}",
        build_open_meteo_path(lat_e4, lon_e4)
    )
}

/// Parses an ASCII decimal number (e.g. `"23.6"`, `"-4.25"`, `"18"`) directly into fixed-point tenths (`i32`).
pub fn parse_ascii_fixed_tenths(raw: &str) -> Result<i32, &'static str> {
    let mut s = raw.trim().trim_matches('"');
    if s.is_empty() {
        return Err("Empty numeric token");
    }
    let mut neg = false;
    if let Some(rest) = s.strip_prefix('-') {
        neg = true;
        s = rest;
    } else if let Some(rest) = s.strip_prefix('+') {
        s = rest;
    }
    if s.is_empty() {
        return Err("Missing digits after sign");
    }

    let (int_part, frac_part) = match s.split_once('.') {
        Some((a, b)) => (a, Some(b)),
        None => (s, None),
    };
    if int_part.is_empty() && frac_part.map_or(true, str::is_empty) {
        return Err("Malformed decimal literal");
    }

    let mut whole: i64 = 0;
    for b in int_part.bytes() {
        if !b.is_ascii_digit() {
            return Err("Invalid integer digit in JSON number");
        }
        whole = whole
            .saturating_mul(10)
            .saturating_add((b - b'0') as i64);
    }

    let mut tenths_digit: i64 = 0;
    let mut round_up: i64 = 0;
    if let Some(fp) = frac_part {
        for (idx, b) in fp.bytes().enumerate() {
            if !b.is_ascii_digit() {
                break;
            }
            if idx == 0 {
                tenths_digit = (b - b'0') as i64;
            } else if idx == 1 && (b - b'0') >= 5 {
                round_up = 1;
            }
        }
    }

    let mag = whole
        .saturating_mul(10)
        .saturating_add(tenths_digit)
        .saturating_add(round_up);
    let signed = if neg { -mag } else { mag };
    Ok(signed.clamp(i32::MIN as i64, i32::MAX as i64) as i32)
}

fn find_json_key_value<'a>(src: &'a str, key: &str) -> Option<&'a str> {
    let pat = format!("\"{}\"", key);
    let mut search_from = 0usize;
    while let Some(rel) = src[search_from..].find(&pat) {
        let after_key = search_from + rel + pat.len();
        let rest = src[after_key..].trim_start();
        if let Some(after_colon) = rest.strip_prefix(':') {
            return Some(after_colon.trim_start());
        }
        search_from = after_key;
    }
    None
}

fn extract_json_object_slice<'a>(src: &'a str, key: &str) -> Option<&'a str> {
    let val = find_json_key_value(src, key)?;
    if !val.starts_with('{') {
        return None;
    }
    let mut depth = 0usize;
    let mut in_str = false;
    let mut esc = false;
    for (idx, ch) in val.char_indices() {
        if in_str {
            if esc {
                esc = false;
            } else if ch == '\\' {
                esc = true;
            } else if ch == '"' {
                in_str = false;
            }
            continue;
        }
        if ch == '"' {
            in_str = true;
        } else if ch == '{' {
            depth += 1;
        } else if ch == '}' {
            depth = depth.saturating_sub(1);
            if depth == 0 {
                return Some(&val[..=idx]);
            }
        }
    }
    None
}

fn extract_json_array_slice<'a>(src: &'a str, key: &str) -> Option<&'a str> {
    let val = find_json_key_value(src, key)?;
    if !val.starts_with('[') {
        return None;
    }
    let end = val.find(']')?;
    Some(&val[1..end])
}

fn extract_json_scalar_token<'a>(src: &'a str, key: &str) -> Option<&'a str> {
    let val = find_json_key_value(src, key)?;
    let end = val
        .find(|c: char| c == ',' || c == '}' || c == ']' || c.is_ascii_whitespace())
        .unwrap_or(val.len());
    let tok = val[..end].trim();
    if tok.is_empty() {
        None
    } else {
        Some(tok)
    }
}

/// Parses an Open-Meteo `/v1/forecast` JSON payload into [`OpenMeteoForecast`] with zero floats.
pub fn parse_open_meteo_json(json: &str) -> Result<OpenMeteoForecast, &'static str> {
    let cw_obj = extract_json_object_slice(json, "current_weather")
        .or_else(|| extract_json_object_slice(json, "current"))
        .ok_or("Missing current_weather object in Open-Meteo JSON")?;

    let temp_tok = extract_json_scalar_token(cw_obj, "temperature")
        .or_else(|| extract_json_scalar_token(cw_obj, "temperature_2m"))
        .ok_or("Missing current_weather.temperature")?;
    let temperature_c_tenths = parse_ascii_fixed_tenths(temp_tok)?;

    let wind_tok = extract_json_scalar_token(cw_obj, "windspeed")
        .or_else(|| extract_json_scalar_token(cw_obj, "wind_speed_10m"))
        .ok_or("Missing current_weather.windspeed")?;
    let windspeed_kmh_tenths = parse_ascii_fixed_tenths(wind_tok)?;

    let winddirection_deg = extract_json_scalar_token(cw_obj, "winddirection")
        .or_else(|| extract_json_scalar_token(cw_obj, "wind_direction_10m"))
        .and_then(|t| parse_ascii_fixed_tenths(t).ok())
        .map_or(0, |tenths| (tenths / 10).rem_euclid(360));

    let wc_tok = extract_json_scalar_token(cw_obj, "weathercode")
        .or_else(|| extract_json_scalar_token(cw_obj, "weather_code"))
        .ok_or("Missing current_weather.weathercode")?;
    let weathercode = (parse_ascii_fixed_tenths(wc_tok)? / 10).clamp(0, 99) as u8;
    let condition = map_wmo_weathercode(weathercode);

    let daily_obj =
        extract_json_object_slice(json, "daily").ok_or("Missing daily object in Open-Meteo JSON")?;
    let max_arr = extract_json_array_slice(daily_obj, "temperature_2m_max")
        .ok_or("Missing daily.temperature_2m_max array")?;
    let min_arr = extract_json_array_slice(daily_obj, "temperature_2m_min")
        .ok_or("Missing daily.temperature_2m_min array")?;

    let mut daily_temp_max_tenths = Vec::with_capacity(7);
    for item in max_arr.split(',').take(7) {
        let t = item.trim();
        if !t.is_empty() {
            daily_temp_max_tenths.push(parse_ascii_fixed_tenths(t)?);
        }
    }
    let mut daily_temp_min_tenths = Vec::with_capacity(7);
    for item in min_arr.split(',').take(7) {
        let t = item.trim();
        if !t.is_empty() {
            daily_temp_min_tenths.push(parse_ascii_fixed_tenths(t)?);
        }
    }
    if daily_temp_max_tenths.is_empty() || daily_temp_min_tenths.is_empty() {
        return Err("Empty daily temperature arrays in Open-Meteo JSON");
    }

    let mut daily_weathercode = Vec::with_capacity(7);
    if let Some(wc_arr) = extract_json_array_slice(daily_obj, "weathercode")
        .or_else(|| extract_json_array_slice(daily_obj, "weather_code"))
    {
        for item in wc_arr.split(',').take(7) {
            let t = item.trim();
            if !t.is_empty() {
                let c = (parse_ascii_fixed_tenths(t)? / 10).clamp(0, 99) as u8;
                daily_weathercode.push(c);
            }
        }
    }
    while daily_weathercode.len() < daily_temp_max_tenths.len() {
        daily_weathercode.push(weathercode);
    }

    Ok(OpenMeteoForecast {
        temperature_c_tenths,
        windspeed_kmh_tenths,
        winddirection_deg,
        weathercode,
        condition,
        daily_temp_max_tenths,
        daily_temp_min_tenths,
        daily_weathercode,
    })
}

/// Fetches a live Open-Meteo HTTPS forecast when online (caching raw JSON into `/home/wmos/.cache_weather.json`),
/// or falls back to the VFS cached JSON when offline. Returns `(forecast, from_live_https)`.
pub fn fetch_open_meteo_with_cache(
    lat_e4: i32,
    lon_e4: i32,
) -> Result<(OpenMeteoForecast, bool), &'static str> {
    if crate::net::is_up() {
        let path = build_open_meteo_path(lat_e4, lon_e4);
        if let Ok(resp) = crate::net::tls::https_get_with_meta("api.open-meteo.com", 443, &path) {
            if resp.status == 200 {
                let body_str = String::from_utf8_lossy(&resp.body);
                if let Ok(parsed) = parse_open_meteo_json(&body_str) {
                    let _ = fs::write(OPEN_METEO_CACHE_PATH, resp.body.as_slice());
                    return Ok((parsed, true));
                }
            }
        }
    }

    let cached = fs::read_to_string(OPEN_METEO_CACHE_PATH)
        .ok_or("Open-Meteo HTTPS offline and /home/wmos/.cache_weather.json missing")?;
    let parsed = parse_open_meteo_json(&cached)?;
    Ok((parsed, false))
}

impl WeatherState {
    fn apply_open_meteo(&mut self, city_idx: usize, fc: &OpenMeteoForecast) {
        let Some(city) = self.cities.get_mut(city_idx) else {
            return;
        };
        let round_c = |tenths: i32| -> i16 {
            if tenths >= 0 {
                ((tenths + 5) / 10) as i16
            } else {
                ((tenths - 5) / 10) as i16
            }
        };
        city.temp_c = round_c(fc.temperature_c_tenths);
        city.wind_kmh = ((fc.windspeed_kmh_tenths.max(0) + 5) / 10) as u16;
        city.wind_deg = fc.winddirection_deg;
        city.wind_dir = bearing_to_cardinal(fc.winddirection_deg);
        city.cond = fc.condition.to_suite_cond();
        if let Some(&hi0) = fc.daily_temp_max_tenths.first() {
            city.high_c = round_c(hi0);
        }
        if let Some(&lo0) = fc.daily_temp_min_tenths.first() {
            city.low_c = round_c(lo0);
        }
        for i in 0..city.daily.len() {
            if let (Some(&hi), Some(&lo)) = (
                fc.daily_temp_max_tenths.get(i),
                fc.daily_temp_min_tenths.get(i),
            ) {
                city.daily[i].high_c = round_c(hi);
                city.daily[i].low_c = round_c(lo);
                if let Some(&wc) = fc.daily_weathercode.get(i) {
                    city.daily[i].cond = map_wmo_weathercode(wc).to_suite_cond();
                }
            }
        }
    }
}

// ----------------------------------------------------------------------------
// 3. Maps Slippy-Map XYZ / OpenStreetMap Tile Resolver & 16-Tile LRU Cache
// ----------------------------------------------------------------------------

/// Fixed 16-tile capacity for [`OsmRasterTileCache`].
pub const OSM_LRU_CACHE_CAP: usize = 16;

/// Pure-integer Q30 (`2^30 = 1_073_741_824`) lookup table of `ln(tan(pi/4 + phi/2)) / pi`
/// sampled every `0.5` degrees (`5_000` units of `1e-4` deg) across `0.0..=85.5` degrees (`172` entries).
const MERCATOR_HALF_DEG_Q30: [i64; 172] = [
    0, 2982654, 5965535, 8948871, 11932888, 14917815,
    17903880, 20891310, 23880336, 26871186, 29864091, 32859281,
    35856990, 38857450, 41860894, 44867559, 47877679, 50891494,
    53909242, 56931164, 59957503, 62988502, 66024407, 69065466,
    72111930, 75164050, 78222081, 81286278, 84356903, 87434216,
    90518482, 93609969, 96708946, 99815688, 102930472, 106053576,
    109185287, 112325889, 115475676, 118634942, 121803985, 124983111,
    128172627, 131372845, 134584083, 137806664, 141040914, 144287168,
    147545762, 150817043, 154101360, 157399069, 160710533, 164036122,
    167376212, 170731188, 174101439, 177487366, 180889374, 184307878,
    187743303, 191196081, 194666653, 198155472, 201662999, 205189704,
    208736072, 212302595, 215889778, 219498140, 223128208, 226780527,
    230455651, 234154152, 237876613, 241623635, 245395832, 249193836,
    253018297, 256869881, 260749273, 264657177, 268594318, 272561440,
    276559310, 280588719, 284650479, 288745428, 292874431, 297038379,
    301238189, 305474812, 309749227, 314062444, 318415511, 322809507,
    327245551, 331724799, 336248450, 340817744, 345433966, 350098450,
    354812578, 359577786, 364395562, 369267455, 374195074, 379180093,
    384224254, 389329370, 394497330, 399730106, 405029751, 410398412,
    415838329, 421351845, 426941410, 432609590, 438359071, 444192670,
    450113344, 456124195, 462228486, 468429646, 474731288, 481137218,
    487651451, 494278223, 501022017, 507887570, 514879903, 522004339,
    529266531, 536672485, 544228595, 551941677, 559819003, 567868348,
    576098033, 584516980, 593134772, 601961718, 611008929, 620288405,
    629813132, 639597191, 649655889, 660005900, 670665440, 681654457,
    692994861, 704710792, 716828928, 729378860, 742393529, 755909750,
    769968851, 784617435, 799908322, 815901708, 832666603, 850282639,
    868842375, 888454251, 909246446, 931371975, 955015560, 980403037,
    1007814546, 1037603470, 1070224429, 1106276068,
];

fn mercator_q30_abs(abs_lat_e4: i64) -> i64 {
    let clamped = abs_lat_e4.clamp(0, 850_000);
    let idx = (clamped / 5_000) as usize;
    let rem = clamped % 5_000;
    if rem == 0 {
        return MERCATOR_HALF_DEG_Q30[idx];
    }
    if idx == 0 {
        let y0 = MERCATOR_HALF_DEG_Q30[0];
        let y1 = MERCATOR_HALF_DEG_Q30[1];
        let y2 = MERCATOR_HALF_DEG_Q30[2];
        let lin = (rem * (4 * y1 - 3 * y0 - y2)) / 10_000;
        let quad = (rem * rem * (y2 - 2 * y1 + y0)) / 50_000_000;
        return y0 + lin + quad;
    }
    let ym1 = MERCATOR_HALF_DEG_Q30[idx - 1];
    let y0 = MERCATOR_HALF_DEG_Q30[idx];
    let yp1 = MERCATOR_HALF_DEG_Q30[idx + 1];
    let lin = (rem * (yp1 - ym1)) / 10_000;
    let quad = (rem * rem * (yp1 - 2 * y0 + ym1)) / 50_000_000;
    y0 + lin + quad
}

/// Projects `(lat_e4, lon_e4)` in `1e-4` degrees (`-850_000..=850_000`, `-1_800_000..=1_800_000`)
/// to standard Slippy-Map / OpenStreetMap `(x, y)` tile indices at `zoom` (`0..=19`) with zero floats.
pub fn latlon_e4_to_osm_tile(lat_e4: i32, lon_e4: i32, zoom: u8) -> (u32, u32) {
    let z = zoom.min(19);
    let n: i64 = 1i64 << (z as u32);
    let lon_c = (lon_e4 as i64).clamp(-1_800_000, 1_800_000);
    let lat_c = (lat_e4 as i64).clamp(-850_000, 850_000);

    let tx = (((lon_c + 1_800_000) * n) / 3_600_000).clamp(0, n - 1) as u32;

    const ONE_Q30: i64 = 1i64 << 30;
    let m_q30 = mercator_q30_abs(lat_c.abs());
    let y_norm_q31 = if lat_c >= 0 {
        (ONE_Q30 - m_q30).max(0)
    } else {
        ONE_Q30 + m_q30
    };
    let ty = ((y_norm_q31 * n) >> 31).clamp(0, n - 1) as u32;
    (tx, ty)
}

/// Formats the canonical XYZ / OpenStreetMap tile HTTP URL for `(z, x, y)`.
pub fn format_osm_tile_url(z: u8, x: u32, y: u32) -> String {
    format!("http://tile.openstreetmap.org/{}/{}/{}.png", z, x, y)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct OsmTileCoord {
    z: u8,
    x: u32,
    y: u32,
}

struct OsmTileEntry {
    coord: OsmTileCoord,
    last_used_seq: u64,
    image: crate::gfx::png::RgbaImage,
}

/// 16-entry Least-Recently-Used (LRU) raster tile cache backed by [`crate::gfx::png::decode_png_rgba_to_dims`].
pub struct OsmRasterTileCache {
    entries: Vec<OsmTileEntry>,
    access_clock: u64,
    hits: u64,
    misses: u64,
    evictions: u64,
}

impl OsmRasterTileCache {
    pub const fn new() -> Self {
        Self {
            entries: Vec::new(),
            access_clock: 0,
            hits: 0,
            misses: 0,
            evictions: 0,
        }
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub const fn hits(&self) -> u64 {
        self.hits
    }

    pub const fn misses(&self) -> u64 {
        self.misses
    }

    pub const fn evictions(&self) -> u64 {
        self.evictions
    }

    /// Decodes a PNG raster tile via [`crate::gfx::png::decode_png_rgba_to_dims`] and inserts it into
    /// the 16-entry LRU cache, evicting the least-recently-used tile when full.
    pub fn insert_png_bytes(
        &mut self,
        z: u8,
        x: u32,
        y: u32,
        png_bytes: &[u8],
        cap_dim: usize,
    ) -> Result<(), &'static str> {
        let dim = cap_dim.clamp(1, 256);
        let decoded = crate::gfx::png::decode_png_rgba_to_dims(png_bytes, dim, dim)?;
        self.access_clock = self.access_clock.wrapping_add(1);
        let now = self.access_clock;
        let coord = OsmTileCoord { z, x, y };

        if let Some(existing) = self.entries.iter_mut().find(|e| e.coord == coord) {
            existing.image = decoded;
            existing.last_used_seq = now;
            return Ok(());
        }

        if self.entries.len() >= OSM_LRU_CACHE_CAP {
            let mut lru_idx = 0usize;
            let mut lru_seq = self.entries[0].last_used_seq;
            for (idx, e) in self.entries.iter().enumerate().skip(1) {
                if e.last_used_seq < lru_seq {
                    lru_seq = e.last_used_seq;
                    lru_idx = idx;
                }
            }
            self.entries.remove(lru_idx);
            self.evictions = self.evictions.saturating_add(1);
        }

        self.entries.push(OsmTileEntry {
            coord,
            last_used_seq: now,
            image: decoded,
        });
        Ok(())
    }

    /// Looks up tile `(z, x, y)`, updating its LRU recency timestamp on hit.
    pub fn get(&mut self, z: u8, x: u32, y: u32) -> Option<&crate::gfx::png::RgbaImage> {
        let coord = OsmTileCoord { z, x, y };
        if let Some(idx) = self.entries.iter().position(|e| e.coord == coord) {
            self.access_clock = self.access_clock.wrapping_add(1);
            self.entries[idx].last_used_seq = self.access_clock;
            self.hits = self.hits.saturating_add(1);
            Some(&self.entries[idx].image)
        } else {
            self.misses = self.misses.saturating_add(1);
            None
        }
    }

    /// Returns cached tile `(z, x, y)` or attempts a live HTTP fetch from `tile.openstreetmap.org`
    /// when `crate::net::is_up()` (returning `None` offline so `MapsState` renders its vector fallback).
    pub fn get_or_fetch_live(
        &mut self,
        z: u8,
        x: u32,
        y: u32,
    ) -> Option<&crate::gfx::png::RgbaImage> {
        let coord = OsmTileCoord { z, x, y };
        if self.entries.iter().any(|e| e.coord == coord) {
            return self.get(z, x, y);
        }
        if !crate::net::is_up() {
            self.misses = self.misses.saturating_add(1);
            return None;
        }
        let path = format!("/{}/{}/{}.png", z, x, y);
        if let Ok((_, ip, _)) = crate::net::resolve_host("tile.openstreetmap.org") {
            if let Ok(png_bytes) =
                crate::net::tcp::http_get_body_host(ip, 80, "tile.openstreetmap.org", &path)
            {
                if self.insert_png_bytes(z, x, y, &png_bytes, 256).is_ok() {
                    return self.get(z, x, y);
                }
            }
        }
        self.misses = self.misses.saturating_add(1);
        None
    }
}

fn blit_rgba_tile_clipped(fb: &mut Framebuffer, img: &crate::gfx::png::RgbaImage, vp: Rect) {
    if img.width == 0 || img.height == 0 || vp.w == 0 || vp.h == 0 {
        return;
    }
    let x_end = vp.right().min(fb.width());
    let y_end = vp.bottom().min(fb.height());
    for py in vp.y..y_end {
        let sy = (py - vp.y) % img.height;
        let row_off = sy * img.width;
        for px in vp.x..x_end {
            let sx = (px - vp.x) % img.width;
            let idx = row_off + sx;
            let a = img.alpha[idx];
            if a == 255 {
                fb.put_pixel(px, py, img.pixels[idx]);
            } else if a > 0 {
                fb.blend_pixel(px, py, img.pixels[idx], a);
            }
        }
    }
}

/// Wave 3 (`v92.0.0`) comprehensive protocol self-test covering:
/// 1. Mail RFC 5321 SMTP state machine + Base64 `AUTH PLAIN` + leading-dot stuffing (`..`)
///    and RFC 3501 IMAP4rev1 tagged literal `{N}` `FETCH` -> `MailApp` inbox message import.
/// 2. Calendar RFC 5545 `.ics` export/import + RFC 4791 CalDAV `REPORT`/`PUT`/`multistatus` UID dedup.
/// 3. Weather Open-Meteo URL + pure-integer JSON tenths parser + WMO `0..99` mapping + VFS cache fallback.
/// 4. Maps pure-integer Web Mercator XYZ/OSM tile projection + PNG 16-entry LRU cache hit & eviction.
/// 5. Chat multi-account HMAC session token + persistent VFS offline outbox FIFO retry + `ACK`/`SYNC_HIST` dedup.
pub fn live_net_apps_v80_selftest() -> bool {
    // ------------------------------------------------------------------------
    // 1. SMTP + IMAP4rev1 Wire Protocol Verification
    // ------------------------------------------------------------------------
    let mut smtp = SmtpWireSession::new(
        "alice@wmos.dev",
        "s3cr3t!",
        "Alice <alice@wmos.dev>",
        &["lin.wei@wmos.dev"],
        "Wave 3 Protocol Check",
        "Thu, 25 Dec 2026 12:00:00 +0000",
        "<smtp-v80-001@wmos.dev>",
        "Hello Wave 3!\n.dot_line_must_be_stuffed\n.\nNormal tail.",
    );
    let expected_auth = format!(
        "AUTH PLAIN {}\r\n",
        build_sasl_plain_base64("alice@wmos.dev", "s3cr3t!")
    );

    let c_ehlo = smtp
        .feed_server_response("220 smtp.wmos.dev ESMTP Postfix\r\n")
        .ok()
        .flatten();
    let c_auth = smtp
        .feed_server_response(
            "250-smtp.wmos.dev\r\n250-STARTTLS\r\n250-AUTH PLAIN LOGIN\r\n250 8BITMIME\r\n",
        )
        .ok()
        .flatten();
    let c_mfrom = smtp
        .feed_server_response("235 2.7.0 Authentication successful\r\n")
        .ok()
        .flatten();
    let c_rcpt = smtp
        .feed_server_response("250 2.1.0 Ok\r\n")
        .ok()
        .flatten();
    let c_data = smtp
        .feed_server_response("250 2.1.5 Ok\r\n")
        .ok()
        .flatten();
    let c_body = smtp
        .feed_server_response("354 End data with <CR><LF>.<CR><LF>\r\n")
        .ok()
        .flatten();
    let c_quit = smtp
        .feed_server_response("250 2.0.0 Ok: queued as V80AA1\r\n")
        .ok()
        .flatten();
    let c_done = smtp
        .feed_server_response("221 2.0.0 Bye\r\n")
        .ok()
        .flatten();

    let smtp_ok = c_ehlo.as_deref() == Some("EHLO wmos.local\r\n")
        && smtp.capabilities().starttls
        && smtp.capabilities().auth_plain
        && smtp.capabilities().auth_login
        && smtp.capabilities().eight_bit_mime
        && c_auth.as_deref() == Some(expected_auth.as_str())
        && c_mfrom.as_deref() == Some("MAIL FROM:<alice@wmos.dev> BODY=8BITMIME\r\n")
        && c_rcpt.as_deref() == Some("RCPT TO:<lin.wei@wmos.dev>\r\n")
        && c_data.as_deref() == Some("DATA\r\n")
        && c_body.as_ref().map_or(false, |b| {
            b.contains("Subject: Wave 3 Protocol Check\r\n")
                && b.contains("\r\n..dot_line_must_be_stuffed\r\n..\r\nNormal tail.\r\n.\r\n")
        })
        && c_quit.as_deref() == Some("QUIT\r\n")
        && c_done.is_none()
        && smtp.state() == SmtpSessionState::Completed;

    // IMAP4rev1 literal `{N}` FETCH -> MailApp inbox import
    let mut imap = ImapWireSession::new("user@wmos.dev", "imap_pass");
    let i_login = imap
        .feed_server_bytes(b"* OK [CAPABILITY IMAP4rev1] Dovecot ready.\r\n")
        .ok()
        .flatten();
    let i_select = imap
        .feed_server_bytes(b"A001 OK Logged in\r\n")
        .ok()
        .flatten();
    let i_search = imap
        .feed_server_bytes(
            b"* 2 EXISTS\r\n* 1 RECENT\r\n* OK [UIDVALIDITY 3857529045] UIDs valid\r\nA002 OK [READ-WRITE] Select completed\r\n",
        )
        .ok()
        .flatten();
    let i_fetch = imap
        .feed_server_bytes(b"* SEARCH 1 2\r\nA003 OK Search completed\r\n")
        .ok()
        .flatten();

    let hdr1 = b"From: Lin Wei <lin.wei@wmos.dev>\r\nTo: user@wmos.dev\r\nSubject: IMAP Literal Msg 1\r\nDate: 10:15\r\n\r\n";
    let txt1 = b"First IMAP4rev1 literal body payload.\r\n";
    let hdr2 = b"From: Zoe <zoe@wmos.dev>\r\nTo: user@wmos.dev\r\nSubject: IMAP VIP Alert\r\nDate: 11:30\r\n\r\n";
    let txt2 = b"Second unread flagged IMAP message!\r\n";

    let mut fetch_stream = Vec::new();
    fetch_stream.extend_from_slice(
        format!(
            "* 1 FETCH (UID 901 FLAGS (\\Seen) BODY[HEADER.FIELDS (FROM TO SUBJECT DATE)] {{{}}}\r\n",
            hdr1.len()
        )
        .as_bytes(),
    );
    fetch_stream.extend_from_slice(hdr1);
    fetch_stream.extend_from_slice(format!(" BODY[TEXT] {{{}}}\r\n", txt1.len()).as_bytes());
    fetch_stream.extend_from_slice(txt1);
    fetch_stream.extend_from_slice(b")\r\n");

    fetch_stream.extend_from_slice(
        format!(
            "* 2 FETCH (UID 902 FLAGS (\\Flagged) BODY[HEADER.FIELDS (FROM TO SUBJECT DATE)] {{{}}}\r\n",
            hdr2.len()
        )
        .as_bytes(),
    );
    fetch_stream.extend_from_slice(hdr2);
    fetch_stream.extend_from_slice(format!(" BODY[TEXT] {{{}}}\r\n", txt2.len()).as_bytes());
    fetch_stream.extend_from_slice(txt2);
    fetch_stream.extend_from_slice(b")\r\nA004 OK Fetch completed\r\n");

    // Feed in 2 split TCP chunks to prove streaming literal reassembly across packet boundaries
    let split_at = 64.min(fetch_stream.len());
    let part_a = imap.feed_server_bytes(&fetch_stream[..split_at]);
    let i_logout = imap
        .feed_server_bytes(&fetch_stream[split_at..])
        .ok()
        .flatten();
    let _ = imap.feed_server_bytes(b"* BYE IMAP4rev1 Server logging out\r\nA005 OK Logout completed\r\n");

    let mut test_suite = AppleSuiteOverlay::new();
    test_suite.mail.loaded = true;
    test_suite.mail.persist_enabled = false;
    let imported_cnt = imap.import_into_mail_app(&mut test_suite);
    let imported_dup = imap.import_into_mail_app(&mut test_suite);

    let imap_ok = part_a == Ok(None)
        && i_login.as_deref() == Some("A001 LOGIN \"user@wmos.dev\" \"imap_pass\"\r\n")
        && i_select.as_deref() == Some("A002 SELECT INBOX\r\n")
        && i_search.as_deref() == Some("A003 SEARCH ALL\r\n")
        && i_fetch.as_deref()
            == Some(
                "A004 FETCH 1:* (UID FLAGS BODY.PEEK[HEADER.FIELDS (FROM TO SUBJECT DATE)] BODY.PEEK[TEXT])\r\n",
            )
        && i_logout.as_deref() == Some("A005 LOGOUT\r\n")
        && imap.state() == ImapSessionState::Completed
        && imap.exists_count() == 2
        && imap.uid_validity() == 3_857_529_045
        && imap.search_results() == [1, 2]
        && imported_cnt == 2
        && imported_dup == 0
        && test_suite.mail.visible_messages(MailViewFolder::Inbox).len() == 2
        && test_suite.mail.visible_messages(MailViewFolder::Vip).len() == 1
        && test_suite.mail.unread_in_view(MailViewFolder::Inbox) == 1
        && !test_suite
            .mail
            .mailbox
            .search_subject("IMAP Literal Msg 1")
            .is_empty();

    let smtp_imap_ok = smtp_ok && imap_ok;

    // ------------------------------------------------------------------------
    // 2. Calendar RFC 5545 `.ics` & RFC 4791 CalDAV Two-Way Sync Verification
    // ------------------------------------------------------------------------
    let caldav_ics_ok = crate::gfx::calendar::caldav_ics_v80_selftest();

    // ------------------------------------------------------------------------
    // 3. Open-Meteo HTTPS JSON Client + XYZ/OSM Tile Projection & 16-LRU Cache
    // ------------------------------------------------------------------------
    let om_url = build_open_meteo_url(312_304, 1_214_737);
    let sample_meteo_json = "{\
        \"latitude\":31.2304,\
        \"longitude\":121.4737,\
        \"current_weather\":{\"temperature\":23.6,\"windspeed\":15.8,\"winddirection\":120.0,\"weathercode\":2,\"is_day\":1},\
        \"daily\":{\
            \"time\":[\"2026-12-25\",\"2026-12-26\",\"2026-12-27\",\"2026-12-28\",\"2026-12-29\",\"2026-12-30\",\"2026-12-31\"],\
            \"temperature_2m_max\":[24.5,22.0,19.3,16.8,14.2,17.9,21.4],\
            \"temperature_2m_min\":[15.2,13.8,10.1,4.0,-2.4,3.5,9.6],\
            \"weathercode\":[0,2,45,61,71,95,3]\
        }\
    }";

    let prev_weather_cache = fs::read(OPEN_METEO_CACHE_PATH);
    let _ = fs::write(OPEN_METEO_CACHE_PATH, sample_meteo_json.as_bytes());
    let parsed_meteo = parse_open_meteo_json(sample_meteo_json);
    let cached_meteo = fs::read_to_string(OPEN_METEO_CACHE_PATH)
        .and_then(|s| parse_open_meteo_json(&s).ok());
    match prev_weather_cache {
        Some(prev) => {
            let _ = fs::write(OPEN_METEO_CACHE_PATH, &prev);
        }
        None => {
            let _ = fs::remove(OPEN_METEO_CACHE_PATH);
        }
    }

    if let Ok(ref fc) = parsed_meteo {
        test_suite.weather.apply_open_meteo(1, fc);
    }

    let meteo_ok = om_url
        == "https://api.open-meteo.com/v1/forecast?latitude=31.2304&longitude=121.4737&current_weather=true&daily=temperature_2m_max,temperature_2m_min,weathercode"
        && build_open_meteo_url(515_074, -1_278)
            .contains("latitude=51.5074&longitude=-0.1278")
        && test_suite.weather.cities[1].temp_c == 24
        && test_suite.weather.cities[1].wind_kmh == 16
        && parsed_meteo.as_ref().map_or(false, |fc| {
            fc.temperature_c_tenths == 236
                && fc.windspeed_kmh_tenths == 158
                && fc.winddirection_deg == 120
                && fc.weathercode == 2
                && fc.condition == WmoCondition::PartlyCloudy
                && fc.daily_temp_max_tenths.len() == 7
                && fc.daily_temp_max_tenths[0] == 245
                && fc.daily_temp_min_tenths[4] == -24
                && map_wmo_weathercode(fc.daily_weathercode[0]) == WmoCondition::Sunny
                && map_wmo_weathercode(fc.daily_weathercode[2]) == WmoCondition::Fog
                && map_wmo_weathercode(fc.daily_weathercode[3]) == WmoCondition::Rain
                && map_wmo_weathercode(fc.daily_weathercode[4]) == WmoCondition::Snow
                && map_wmo_weathercode(fc.daily_weathercode[5]) == WmoCondition::Thunderstorm
        })
        && cached_meteo == parsed_meteo.ok();

    // OSM Slippy-Map projection + 16-tile PNG LRU cache hit & eviction
    let shanghai_z12 = latlon_e4_to_osm_tile(312_304, 1_214_737, 12);
    let cupertino_z12 = latlon_e4_to_osm_tile(373_346, -1_220_090, 12);
    let london_z10 = latlon_e4_to_osm_tile(515_074, -1_278, 10);
    let sydney_z11 = latlon_e4_to_osm_tile(-338_688, 1_512_093, 11);
    let north85_z10 = latlon_e4_to_osm_tile(850_000, 0, 10);
    let south85_z10 = latlon_e4_to_osm_tile(-850_000, 0, 10);
    let tile_url = format_osm_tile_url(12, shanghai_z12.0, shanghai_z12.1);

    let mut cache = OsmRasterTileCache::new();
    let mut insert_all_ok = true;
    for tx in 0..16u32 {
        let px_col = Color::rgb((tx as u8) * 15, 120, 210);
        let png_blob = crate::gfx::png::encode_png_rgb(4, 4, &[px_col; 16]);
        if cache.insert_png_bytes(12, tx, 1673, &png_blob, 64).is_err() {
            insert_all_ok = false;
            break;
        }
    }
    // Touch tile x=0 so tile x=1 becomes the oldest LRU entry, then insert tile x=16
    let hit0_first = cache
        .get(12, 0, 1673)
        .map_or(false, |img| img.width == 4 && img.pixels[0] == Color::rgb(0, 120, 210));
    let png_16 = crate::gfx::png::encode_png_rgb(4, 4, &[Color::rgb(250, 90, 40); 16]);
    let ins_16_ok = cache.insert_png_bytes(12, 16, 1673, &png_16, 64).is_ok();
    let tile0_retained = cache.get(12, 0, 1673).is_some();
    let tile1_evicted = cache.get(12, 1, 1673).is_none();
    let tile16_hit = cache
        .get(12, 16, 1673)
        .map_or(false, |img| img.pixels[0] == Color::rgb(250, 90, 40));

    let osm_ok = shanghai_z12 == (3430, 1673)
        && cupertino_z12 == (659, 1589)
        && london_z10 == (511, 340)
        && sydney_z11 == (1884, 1228)
        && north85_z10 == (512, 1)
        && south85_z10 == (512, 1022)
        && tile_url == "http://tile.openstreetmap.org/12/3430/1673.png"
        && insert_all_ok
        && cache.len() == OSM_LRU_CACHE_CAP
        && hit0_first
        && ins_16_ok
        && cache.evictions() == 1
        && tile0_retained
        && tile1_evicted
        && tile16_hit
        && cache.hits() == 3;

    let openmeteo_osm_ok = meteo_ok && osm_ok;

    // ------------------------------------------------------------------------
    // 4. Multi-Account Authenticated Chat + Persistent Offline Outbox & Sync
    // ------------------------------------------------------------------------
    let chat_sync_queue_ok = crate::gfx::chat::chat_sync_v80_selftest();

    let all_ok = smtp_imap_ok && caldav_ics_ok && openmeteo_osm_ok && chat_sync_queue_ok;
    if all_ok {
        serial_println!(
            "[wmos] live_net_apps_v80 selftest ok smtp_imap=ok caldav_ics=ok openmeteo_osm=ok chat_sync_queue=ok"
        );
    } else {
        serial_println!(
            "[wmos] live_net_apps_v80 selftest fail smtp_imap={} caldav_ics={} openmeteo_osm={} chat_sync_queue={}",
            smtp_imap_ok,
            caldav_ics_ok,
            openmeteo_osm_ok,
            chat_sync_queue_ok
        );
    }
    all_ok
}

// ============================================================================
// v92.0.0 Time Machine (`时间机器`) Layered Starfield Timeline UI
// ============================================================================

/// Snapshot summary row rendered in the receding Time Machine timeline stack.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TimeMachineSnapshotMeta {
    pub id: u32,
    pub label: String,
    pub timestamp_sec: u64,
    pub file_count: usize,
    pub logical_bytes: usize,
    pub added_count: usize,
    pub modified_count: usize,
    pub deleted_count: usize,
    pub sample_files: Vec<String>,
}

/// Layered receding starfield timeline view backed by `crate::fs::snapshot::TimeMachineStore`.
#[derive(Clone, Debug, Default)]
pub struct TimeMachineTimelineView {
    pub snapshots: Vec<TimeMachineSnapshotMeta>,
    /// Index into `snapshots` ordered newest-first (`0` = frontmost layer).
    pub selected_index: usize,
    pub pending_restore_request: Option<(u32, String)>,
}

impl TimeMachineTimelineView {
    /// Creates an empty Time Machine timeline view.
    pub fn new() -> Self {
        Self::default()
    }

    /// Populates timeline metadata & diff preview counts from a live `TimeMachineStore`.
    pub fn sync_from_store(&mut self, store: &crate::fs::snapshot::TimeMachineStore) {
        let recs = store.snapshots();
        self.snapshots.clear();
        // Store snapshots are chronological; display newest at index 0.
        for (rev_pos, rec) in recs.iter().rev().enumerate() {
            let chrono_idx = recs.len().saturating_sub(1 + rev_pos);
            let (added, modified, deleted) = if chrono_idx > 0 {
                let prev = &recs[chrono_idx - 1];
                let (a, m, d) = store.diff_snapshots(prev.id, rec.id);
                (a.len(), m.len(), d.len())
            } else {
                (rec.files.len(), 0, 0)
            };
            let sample_files = rec
                .files
                .iter()
                .take(4)
                .map(|f| f.path.clone())
                .collect();
            self.snapshots.push(TimeMachineSnapshotMeta {
                id: rec.id,
                label: rec.label.clone(),
                timestamp_sec: rec.timestamp_sec,
                file_count: rec.files.len(),
                logical_bytes: rec.logical_bytes,
                added_count: added,
                modified_count: modified,
                deleted_count: deleted,
                sample_files,
            });
        }
        if self.snapshots.is_empty() {
            self.selected_index = 0;
        } else if self.selected_index >= self.snapshots.len() {
            self.selected_index = self.snapshots.len() - 1;
        }
    }

    /// Selects a specific snapshot layer index (clamped to bounds).
    pub fn select_index(&mut self, idx: usize) {
        if !self.snapshots.is_empty() {
            self.selected_index = idx.min(self.snapshots.len() - 1);
        } else {
            self.selected_index = 0;
        }
    }

    /// Steps one snapshot deeper into history (older layer).
    pub fn step_older(&mut self) -> bool {
        if self.selected_index + 1 < self.snapshots.len() {
            self.selected_index += 1;
            true
        } else {
            false
        }
    }

    /// Steps one snapshot forward toward present (newer layer).
    pub fn step_newer(&mut self) -> bool {
        if self.selected_index > 0 {
            self.selected_index -= 1;
            true
        } else {
            false
        }
    }

    /// Returns the currently focused snapshot metadata entry.
    pub fn selected(&self) -> Option<&TimeMachineSnapshotMeta> {
        self.snapshots.get(self.selected_index)
    }

    /// Queues a single-file restore request against `snap_id`.
    pub fn request_restore_file(&mut self, snap_id: u32, path: &str) -> bool {
        let clean = path.trim();
        if clean.is_empty() {
            return false;
        }
        if !self.snapshots.iter().any(|s| s.id == snap_id) {
            return false;
        }
        self.pending_restore_request = Some((snap_id, String::from(clean)));
        true
    }

    /// Takes the pending restore request, if any.
    pub fn take_restore_request(&mut self) -> Option<(u32, String)> {
        self.pending_restore_request.take()
    }

    /// Executes the pending single-file restore request against `store` with SHA-256 verification.
    pub fn execute_restore_from_store(
        &mut self,
        store: &crate::fs::snapshot::TimeMachineStore,
    ) -> Option<(u32, String, Vec<u8>)> {
        let (snap_id, path) = self.pending_restore_request.take()?;
        let data = store.restore_file(snap_id, &path)?;
        Some((snap_id, path, data))
    }

    /// Computes receding perspective-stacked window geometry `(cx, cy, cw, ch)` for `layer_depth`.
    pub fn card_rect(
        &self,
        layer_depth: usize,
        x: usize,
        y: usize,
        w: usize,
        h: usize,
    ) -> Option<(usize, usize, usize, usize)> {
        if w < 180 || h < 120 || layer_depth >= 6 {
            return None;
        }
        let scrubber_w = 54usize;
        let usable_w = w.saturating_sub(scrubber_w + 24);
        let base_w = (usable_w * 82) / 100;
        let base_h = (h * 64) / 100;
        let shrink_w = layer_depth * ((base_w / 11).max(16));
        let shrink_h = layer_depth * ((base_h / 12).max(10));
        let cw = base_w.saturating_sub(shrink_w).max(120);
        let ch = base_h.saturating_sub(shrink_h).max(76);
        let cx = x + 16 + (usable_w.saturating_sub(cw)) / 2;
        let front_y = (y + h).saturating_sub(ch + 28);
        let cy = front_y.saturating_sub(layer_depth * 24).max(y + 12);
        Some((cx, cy, cw, ch))
    }

    /// Hit-tests the right-edge time scrubber rail, returning the matching snapshot index.
    pub fn scrubber_hit_test(
        &self,
        mx: usize,
        my: usize,
        x: usize,
        y: usize,
        w: usize,
        h: usize,
    ) -> Option<usize> {
        if self.snapshots.is_empty() || w < 180 || h < 120 {
            return None;
        }
        let rail_x = (x + w).saturating_sub(54);
        if mx < rail_x || mx >= x + w || my < y + 20 || my >= (y + h).saturating_sub(20) {
            return None;
        }
        let rail_h = h.saturating_sub(40).max(1);
        let rel = my.saturating_sub(y + 20);
        let idx = (rel * self.snapshots.len()) / rail_h;
        Some(idx.min(self.snapshots.len() - 1))
    }

    /// Renders the receding starfield Time Machine stack, diff preview badge, and right-edge scrubber.
    pub fn draw_starfield_timeline(
        &self,
        fb: &mut Framebuffer,
        x: usize,
        y: usize,
        w: usize,
        h: usize,
        _pal: ThemePalette,
    ) {
        if w < 180 || h < 120 {
            return;
        }
        // Deep cosmic starfield backdrop.
        fb.fill_gradient_v_region(
            x,
            y,
            w,
            h,
            h,
            Color::rgb(7, 10, 24),
            Color::rgb(22, 16, 48),
        );

        // Deterministic integer starfield points.
        let mut seed: u32 = 0x51A7_F1E1;
        for _ in 0..48usize {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let sx = x + ((seed as usize) % w);
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let sy = y + ((seed as usize) % h);
            let bright = 140 + ((seed >> 24) as u8 % 110);
            fb.put_pixel(sx, sy, Color::rgb(bright, bright, 255));
        }

        // Draw snapshot windows back-to-front relative to selected_index.
        let visible_layers = self
            .snapshots
            .len()
            .saturating_sub(self.selected_index)
            .min(5);
        for depth in (0..visible_layers).rev() {
            let snap_idx = self.selected_index + depth;
            let meta = &self.snapshots[snap_idx];
            let Some((cx, cy, cw, ch)) = self.card_rect(depth, x, y, w, h) else {
                continue;
            };
            let is_front = depth == 0;
            let alpha = 236u8.saturating_sub((depth as u8) * 34);
            let bg = if is_front {
                Color::rgb(26, 32, 52)
            } else {
                Color::rgb(18, 22, 38)
            };
            let border = if is_front {
                Color::rgb(125, 211, 252)
            } else {
                Color::rgb(100, 116, 139)
            };
            fb.fill_rounded_rect_alpha(cx, cy, cw, ch, 12, bg, alpha);
            fb.draw_rounded_rect_outline_alpha(cx, cy, cw, ch, 12, border, if is_front { 230 } else { 150 });
            fb.fill_rounded_rect_alpha(cx + 1, cy + 1, cw.saturating_sub(2), 26, 10, Color::rgb(36, 44, 72), alpha);

            let title = format!("#{} {}", meta.id, meta.label);
            fb.draw_str_clipped(
                cx + 12,
                cy + 7,
                cw.saturating_sub(130),
                &title,
                Color::rgb(241, 245, 249),
                None,
            );

            // Diff preview badge (+added ~modified -deleted).
            let badge = format!(
                "+{} ~{} -{}",
                meta.added_count, meta.modified_count, meta.deleted_count
            );
            let bw = (badge.len() * 8 + 12).min(cw.saturating_sub(12));
            let bx = (cx + cw).saturating_sub(bw + 8);
            fb.fill_rounded_rect_alpha(bx, cy + 5, bw, 18, 9, Color::rgb(14, 165, 233), 215);
            fb.draw_str_centered(bx, cy + 7, bw, &badge, Color::rgb(255, 255, 255), None);

            if is_front {
                let mut fy = cy + 36;
                for path in &meta.sample_files {
                    if fy + 16 > cy + ch.saturating_sub(28) {
                        break;
                    }
                    fb.draw_str_clipped(
                        cx + 14,
                        fy,
                        cw.saturating_sub(28),
                        path,
                        Color::rgb(203, 213, 225),
                        None,
                    );
                    fy += 18;
                }
                // Single-file Restore action button.
                let rbw = 96usize;
                let rbh = 22usize;
                let rbx = (cx + cw).saturating_sub(rbw + 12);
                let rby = (cy + ch).saturating_sub(rbh + 8);
                fb.fill_rounded_rect_alpha(rbx, rby, rbw, rbh, 11, Color::rgb(48, 209, 88), 235);
                fb.draw_str_centered(rbx, rby + 4, rbw, "Restore", Color::rgb(10, 18, 12), None);
            }
        }

        // Right-edge time scrubber rail & tick marks.
        let rail_x = (x + w).saturating_sub(50);
        let rail_w = 40usize;
        let rail_y = y + 20;
        let rail_h = h.saturating_sub(40);
        fb.fill_rounded_rect_alpha(rail_x, rail_y, rail_w, rail_h, 10, Color::rgb(15, 23, 42), 180);
        if !self.snapshots.is_empty() {
            for i in 0..self.snapshots.len() {
                let ty = rail_y + 10 + (i * rail_h.saturating_sub(20)) / self.snapshots.len().max(1);
                let selected = i == self.selected_index;
                let tick_col = if selected {
                    Color::rgb(56, 189, 248)
                } else {
                    Color::rgb(148, 163, 184)
                };
                let tw = if selected { 26 } else { 14 };
                let tx = rail_x + rail_w - tw - 6;
                fb.fill_rounded_rect_alpha(tx, ty, tw, if selected { 4 } else { 2 }, 2, tick_col, 240);
            }
        }
    }
}
