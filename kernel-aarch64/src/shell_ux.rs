//! Wave 2 (`v90.0.0`) Native ARM64 Multi-Touch Gestures, Control Center, Spotlight Calculator,
//! Notification Center & App Switcher Overlay Engine.
//!
//! 100% Stable Rust `#![no_std]` pure-integer Apple Liquid Glass overlay compositor with
//! multi-touch velocity/zone gesture recognition, recursive-descent integer calculator,
//! ranked Spotlight search across all 10 ARM64 apps & VFS files, frosted Control Center,
//! stacked Notification Center cards, horizontal App Switcher carousel, Night Shift amber
//! glaze, and display brightness scaling.
#![allow(dead_code)]

use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU32, AtomicU8, Ordering};

use crate::cjk_ime::{self, ArmLocale};
use crate::font_aa;
use crate::icons;
use crate::ui::{
    self, active_glass_palette, blend_pixel, current_glass_theme, current_wallpaper,
    draw_aa_line_slice, draw_glass_panel_slice, draw_outer_shadow_slice, draw_text_aa,
    draw_text_aa_shadow, fill_circle_aa_slice, isqrt_u64, lerp_color, rounded_rect_coverage,
    ArmGlassTheme, ArmWallpaper, GlassPalette,
};

// ============================================================================
// Locked Public Contract Types (`v90.0.0`)
// ============================================================================

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ArmTouchGesture {
    None,
    Tap { x: usize, y: usize },
    LongPress { x: usize, y: usize },
    SwipeUpHome,
    SwipeUpSwitcher,
    SwipeDownControlCenter,
    SwipeDownNotifCenter,
    EdgeSwipeBack,
    PinchZoom { delta_pct: i32 },
    SplitViewDrag { ratio_pct: u8 },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ArmOverlayState {
    None,
    ControlCenter,
    Spotlight,
    NotificationCenter,
    AppSwitcher,
}

pub struct ArmShellUx {
    pub overlay: ArmOverlayState,
    pub brightness_pct: u8,
    pub volume_pct: u8,
    pub night_shift: bool,
    pub focus_dnd: bool,
    pub wifi_on: bool,
    pub bt_on: bool,
    pub spotlight_query: String,
    pub notifications: Vec<(String, String)>,
}

// ============================================================================
// Spotlight & App Switcher Metadata Registry (10 ARM64 Apps + VFS Catalog)
// ============================================================================

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ArmAppMeta {
    pub id: usize,
    pub name_en: &'static str,
    pub name_zh: &'static str,
    pub subtitle_en: &'static str,
    pub subtitle_zh: &'static str,
    pub keywords: &'static str,
    pub accent: u32,
}

pub const ARM64_APP_COUNT: usize = 10;

pub const ARM64_APPS: [ArmAppMeta; ARM64_APP_COUNT] = [
    ArmAppMeta {
        id: 0,
        name_en: "Overview",
        name_zh: "系统概览",
        subtitle_en: "Silicon & Hardware Dashboard",
        subtitle_zh: "芯片与硬件状态总览",
        keywords: "overview desktop home silicon dashboard info finder",
        accent: 0x38BDF8,
    },
    ArmAppMeta {
        id: 1,
        name_en: "Terminal",
        name_zh: "终端",
        subtitle_en: "ARM64 wsh Interactive Shell",
        subtitle_zh: "ARM64 交互式命令行终端",
        keywords: "terminal shell wsh console cli command",
        accent: 0x34D399,
    },
    ArmAppMeta {
        id: 2,
        name_en: "Files",
        name_zh: "文件管理",
        subtitle_en: "VFS & VirtIO Storage Browser",
        subtitle_zh: "虚拟文件系统与磁盘浏览",
        keywords: "files folder vfs storage disk browser finder",
        accent: 0x60A5FA,
    },
    ArmAppMeta {
        id: 3,
        name_en: "System Monitor",
        name_zh: "系统监视器",
        subtitle_en: "CPU, Heap, GICv2 & VirtIO",
        subtitle_zh: "处理器、堆内存与中断监控",
        keywords: "sysmon monitor activity cpu memory heap gic proc",
        accent: 0xA78BFA,
    },
    ArmAppMeta {
        id: 4,
        name_en: "Text Editor",
        name_zh: "文本编辑器",
        subtitle_en: "Code & Notes VFS Editor",
        subtitle_zh: "代码与笔记文本编辑器",
        keywords: "editor text notes code markdown write document",
        accent: 0xFBBF24,
    },
    ArmAppMeta {
        id: 5,
        name_en: "Browser",
        name_zh: "浏览器",
        subtitle_en: "HTTP/1.1 VirtIO-Net Client",
        subtitle_zh: "HTTP 网络浏览器",
        keywords: "browser safari web http internet network url",
        accent: 0x0EA5E9,
    },
    ArmAppMeta {
        id: 6,
        name_en: "Music",
        name_zh: "音乐播放器",
        subtitle_en: "48 kHz Pure-Integer Audio",
        subtitle_zh: "48kHz 音频合成与播放器",
        keywords: "music audio player sound pcm synth playlist",
        accent: 0xFB7185,
    },
    ArmAppMeta {
        id: 7,
        name_en: "Calculator",
        name_zh: "计算器",
        subtitle_en: "Instant Integer & Hex Math",
        subtitle_zh: "整数与十六进制计算器",
        keywords: "calculator calc math arithmetic hex expression",
        accent: 0xF97316,
    },
    ArmAppMeta {
        id: 8,
        name_en: "Photos",
        name_zh: "照片图库",
        subtitle_en: "Studio Sequoia & Silk Gallery",
        subtitle_zh: "高清壁纸与照片图库",
        keywords: "photos gallery image picture wallpaper sequoia silk",
        accent: 0xEC4899,
    },
    ArmAppMeta {
        id: 9,
        name_en: "Settings",
        name_zh: "系统设置",
        subtitle_en: "Theme, Display, Wi-Fi & Locale",
        subtitle_zh: "主题、显示、网络与语言设置",
        keywords: "settings preferences theme glass wallpaper locale wifi clock",
        accent: 0x94A3B8,
    },
];

pub const ARM64_VFS_CATALOG: [(&str, &str); 8] = [
    ("/etc/hostname", "Host Identity Configuration"),
    ("/etc/os-release", "WMOS v90.0.0 Release Info"),
    ("/home/wmos/README.txt", "ARM64 Quickstart Guide"),
    ("/home/wmos/Documents/notes.txt", "User Notes Document"),
    ("/proc/version", "Live ARM64 Kernel Version"),
    ("/proc/cpuinfo", "Live MIDR_EL1 Silicon Info"),
    ("/proc/meminfo", "Live Heap & MMU Memory Map"),
    ("/proc/uptime", "Live GICv2 Uptime Telemetry"),
];

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SpotlightKind {
    Calculator(i64),
    App(usize),
    VfsFile,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SpotlightMatch {
    pub title: String,
    pub subtitle: String,
    pub kind: SpotlightKind,
    pub score: u16,
}

const MAX_NOTIFICATIONS: usize = 16;

// Auxiliary runtime UX state kept outside `ArmShellUx` to preserve the exact locked struct layout.
static ACTIVE_SWITCHER_APP: AtomicU8 = AtomicU8::new(1);
static SPLIT_VIEW_RATIO_PCT: AtomicU8 = AtomicU8::new(50);
static NOTIF_EVENT_SEQ: AtomicU32 = AtomicU32::new(1);

pub fn active_switcher_app() -> usize {
    (ACTIVE_SWITCHER_APP.load(Ordering::Acquire) as usize) % ARM64_APP_COUNT
}

pub fn set_active_switcher_app(idx: usize) {
    ACTIVE_SWITCHER_APP.store((idx % ARM64_APP_COUNT) as u8, Ordering::Release);
}

pub fn split_view_ratio_pct() -> u8 {
    SPLIT_VIEW_RATIO_PCT.load(Ordering::Acquire).clamp(30, 70)
}

// ============================================================================
// Pure-Integer Recursive-Descent Math Evaluator (`+ - * / % ( ) unary- 0x`)
// ============================================================================

struct MathParser<'a> {
    bytes: &'a [u8],
    pos: usize,
    depth: u8,
}

impl<'a> MathParser<'a> {
    const MAX_DEPTH: u8 = 32;

    fn new(input: &'a str) -> Self {
        Self {
            bytes: input.as_bytes(),
            pos: 0,
            depth: 0,
        }
    }

    #[inline]
    fn skip_ws(&mut self) {
        while self.pos < self.bytes.len() && self.bytes[self.pos].is_ascii_whitespace() {
            self.pos += 1;
        }
    }

    #[inline]
    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn parse_expr(&mut self) -> Option<i64> {
        let mut lhs = self.parse_term()?;
        loop {
            self.skip_ws();
            match self.peek() {
                Some(b'+') => {
                    self.pos += 1;
                    let rhs = self.parse_term()?;
                    lhs = lhs.checked_add(rhs)?;
                }
                Some(b'-') => {
                    self.pos += 1;
                    let rhs = self.parse_term()?;
                    lhs = lhs.checked_sub(rhs)?;
                }
                _ => break,
            }
        }
        Some(lhs)
    }

    fn parse_term(&mut self) -> Option<i64> {
        let mut lhs = self.parse_unary()?;
        loop {
            self.skip_ws();
            match self.peek() {
                Some(b'*') => {
                    self.pos += 1;
                    let rhs = self.parse_unary()?;
                    lhs = lhs.checked_mul(rhs)?;
                }
                Some(b'/') => {
                    self.pos += 1;
                    let rhs = self.parse_unary()?;
                    lhs = lhs.checked_div(rhs)?;
                }
                Some(b'%') => {
                    self.pos += 1;
                    let rhs = self.parse_unary()?;
                    lhs = lhs.checked_rem(rhs)?;
                }
                _ => break,
            }
        }
        Some(lhs)
    }

    fn parse_unary(&mut self) -> Option<i64> {
        self.skip_ws();
        if self.depth >= Self::MAX_DEPTH {
            return None;
        }
        match self.peek() {
            Some(b'-') => {
                self.pos += 1;
                self.depth += 1;
                let v = self.parse_unary();
                self.depth -= 1;
                v?.checked_neg()
            }
            Some(b'+') => {
                self.pos += 1;
                self.depth += 1;
                let v = self.parse_unary();
                self.depth -= 1;
                v
            }
            _ => self.parse_primary(),
        }
    }

    fn parse_primary(&mut self) -> Option<i64> {
        self.skip_ws();
        match self.peek()? {
            b'(' => {
                if self.depth >= Self::MAX_DEPTH {
                    return None;
                }
                self.pos += 1;
                self.depth += 1;
                let val = self.parse_expr();
                self.depth -= 1;
                let val = val?;
                self.skip_ws();
                if self.peek() == Some(b')') {
                    self.pos += 1;
                    Some(val)
                } else {
                    None
                }
            }
            b'0'..=b'9' => self.parse_number(),
            _ => None,
        }
    }

    fn parse_number(&mut self) -> Option<i64> {
        self.skip_ws();
        if self.pos + 1 < self.bytes.len()
            && self.bytes[self.pos] == b'0'
            && (self.bytes[self.pos + 1] == b'x' || self.bytes[self.pos + 1] == b'X')
        {
            self.pos += 2;
            let mut acc: i64 = 0;
            let mut digits = 0usize;
            while let Some(b) = self.peek() {
                if b == b'_' {
                    self.pos += 1;
                    continue;
                }
                let d = match b {
                    b'0'..=b'9' => (b - b'0') as i64,
                    b'a'..=b'f' => (b - b'a' + 10) as i64,
                    b'A'..=b'F' => (b - b'A' + 10) as i64,
                    _ => break,
                };
                acc = acc.checked_mul(16)?.checked_add(d)?;
                digits += 1;
                self.pos += 1;
            }
            if digits == 0 {
                return None;
            }
            return Some(acc);
        }

        let mut acc: i64 = 0;
        let mut digits = 0usize;
        while let Some(b) = self.peek() {
            if b == b'_' {
                self.pos += 1;
                continue;
            }
            if !b.is_ascii_digit() {
                break;
            }
            let d = (b - b'0') as i64;
            acc = acc.checked_mul(10)?.checked_add(d)?;
            digits += 1;
            self.pos += 1;
        }
        if digits == 0 {
            None
        } else {
            Some(acc)
        }
    }
}

// ============================================================================
// Pure-Integer Gesture, Math, Search & Overlay Core Implementation
// ============================================================================

impl Default for ArmShellUx {
    fn default() -> Self {
        Self::new()
    }
}

impl ArmShellUx {
    pub fn new() -> Self {
        Self {
            overlay: ArmOverlayState::None,
            brightness_pct: 90,
            volume_pct: 75,
            night_shift: false,
            focus_dnd: false,
            wifi_on: true,
            bt_on: true,
            spotlight_query: String::new(),
            notifications: Vec::new(),
        }
    }

    /// Pure-integer recursive-descent evaluator supporting `+`, `-`, `*`, `/`, `%`,
    /// nested parentheses, unary `-`/`+`, and `0x`/`0X` hexadecimal literals.
    pub fn eval_spotlight_math(expr: &str) -> Option<i64> {
        let trimmed = expr.trim();
        if trimmed.is_empty() {
            return None;
        }
        let mut parser = MathParser::new(trimmed);
        let value = parser.parse_expr()?;
        parser.skip_ws();
        if parser.pos == parser.bytes.len() {
            Some(value)
        } else {
            None
        }
    }

    /// Pure-integer touch pointer velocity in pixels per second.
    pub fn touch_velocity_px_per_sec(
        x0: usize,
        y0: usize,
        x1: usize,
        y1: usize,
        duration_ms: u32,
    ) -> u32 {
        let dx = (x1 as i64 - x0 as i64).unsigned_abs();
        let dy = (y1 as i64 - y0 as i64).unsigned_abs();
        let dist = isqrt_u64(dx.saturating_mul(dx).saturating_add(dy.saturating_mul(dy)));
        let denom = (duration_ms.max(1)) as u64;
        let v = dist.saturating_mul(1000) / denom;
        v.min(u32::MAX as u64) as u32
    }

    /// Pure-integer single-finger touch velocity and edge-zone gesture classifier.
    #[allow(clippy::too_many_arguments)]
    pub fn recognize_gesture(
        &mut self,
        x0: usize,
        y0: usize,
        x1: usize,
        y1: usize,
        duration_ms: u32,
        fb_w: usize,
        fb_h: usize,
    ) -> ArmTouchGesture {
        if fb_w == 0 || fb_h == 0 {
            return ArmTouchGesture::None;
        }

        let dx = (x1 as i64) - (x0 as i64);
        let dy = (y1 as i64) - (y0 as i64);
        let abs_dx = dx.unsigned_abs();
        let abs_dy = dy.unsigned_abs();
        let dist_sq = abs_dx
            .saturating_mul(abs_dx)
            .saturating_add(abs_dy.saturating_mul(abs_dy));

        // 1. Stationary touch (< 12px Euclidean displacement) -> Tap or LongPress
        if dist_sq < 12 * 12 {
            let tx = x1.min(fb_w.saturating_sub(1));
            let ty = y1.min(fb_h.saturating_sub(1));
            if duration_ms < 350 {
                return ArmTouchGesture::Tap { x: tx, y: ty };
            }
            if duration_ms >= 450 {
                return ArmTouchGesture::LongPress { x: tx, y: ty };
            }
            return ArmTouchGesture::None;
        }

        // 2. Bottom 28px edge swipe up (dy <= -48) -> Home (fast <320ms) or Switcher (held >=320ms)
        let bottom_edge_start = fb_h.saturating_sub(28);
        if y0 >= bottom_edge_start && dy <= -48 && abs_dy >= abs_dx {
            if duration_ms < 320 {
                self.overlay = ArmOverlayState::None;
                return ArmTouchGesture::SwipeUpHome;
            }
            self.toggle_overlay(ArmOverlayState::AppSwitcher);
            return ArmTouchGesture::SwipeUpSwitcher;
        }

        // 3. Top 28px edge swipe down (dy >= 40) -> ControlCenter (right half) / NotifCenter (left half)
        if y0 < 28 && dy >= 40 && abs_dy >= abs_dx {
            if x0 >= fb_w / 2 {
                self.overlay = ArmOverlayState::ControlCenter;
                return ArmTouchGesture::SwipeDownControlCenter;
            }
            self.overlay = ArmOverlayState::NotificationCenter;
            return ArmTouchGesture::SwipeDownNotifCenter;
        }

        // 4. Left 18px edge swipe right (dx >= 48) -> EdgeSwipeBack
        if x0 < 18 && dx >= 48 && abs_dx > abs_dy {
            return ArmTouchGesture::EdgeSwipeBack;
        }

        // 5. Interior horizontal split-view divider drag -> SplitViewDrag { ratio_pct: 30..=70 }
        let in_interior_y = y0 >= 28 && y0 < bottom_edge_start;
        let x0_pct = (x0.saturating_mul(100)) / fb_w;
        if in_interior_y && x0 >= 18 && (20..=80).contains(&x0_pct) && abs_dx >= 24 && abs_dx > abs_dy
        {
            let clamped_x1 = x1.min(fb_w);
            let raw_pct = (clamped_x1.saturating_mul(100)) / fb_w;
            let ratio_pct = raw_pct.clamp(30, 70) as u8;
            SPLIT_VIEW_RATIO_PCT.store(ratio_pct, Ordering::Release);
            return ArmTouchGesture::SplitViewDrag { ratio_pct };
        }

        ArmTouchGesture::None
    }

    /// Pure-integer two-finger pinch zoom classifier using Q4 subpixel `crate::ui::isqrt_u64`.
    pub fn recognize_pinch(
        &self,
        a0: (usize, usize),
        b0: (usize, usize),
        a1: (usize, usize),
        b1: (usize, usize),
    ) -> ArmTouchGesture {
        let d0 = pair_distance_q4(a0, b0);
        if d0 < 64 {
            return ArmTouchGesture::None;
        }
        let d1 = pair_distance_q4(a1, b1);
        let diff = (d1 as i64) - (d0 as i64);
        let d0_i = d0 as i64;
        let scaled = diff.saturating_mul(100);
        let rounded = if scaled >= 0 {
            (scaled + d0_i / 2) / d0_i
        } else {
            (scaled - d0_i / 2) / d0_i
        };
        let delta_pct = rounded.clamp(-90, 300) as i32;
        if delta_pct.abs() < 4 {
            ArmTouchGesture::None
        } else {
            ArmTouchGesture::PinchZoom { delta_pct }
        }
    }

    pub fn toggle_overlay(&mut self, ov: ArmOverlayState) {
        if self.overlay == ov {
            self.overlay = ArmOverlayState::None;
        } else {
            self.overlay = ov;
        }
    }

    pub fn close_overlay(&mut self) {
        self.overlay = ArmOverlayState::None;
    }

    pub fn push_notification(&mut self, title: &str, body: &str) {
        if self.notifications.len() >= MAX_NOTIFICATIONS {
            self.notifications.remove(0);
        }
        let _ = NOTIF_EVENT_SEQ.fetch_add(1, Ordering::Relaxed);
        self.notifications
            .push((String::from(title), String::from(body)));
    }

    pub fn clear_notifications(&mut self) {
        self.notifications.clear();
    }

    pub fn set_spotlight_query(&mut self, query: &str) {
        self.spotlight_query.clear();
        self.spotlight_query.push_str(query);
    }

    /// Returns ranked Spotlight results covering instant math, all 10 ARM64 apps, and built-in VFS files.
    pub fn search_spotlight(&self) -> Vec<SpotlightMatch> {
        self.search_spotlight_with_files(&[])
    }

    /// Returns ranked Spotlight results including optional dynamic VFS file paths.
    pub fn search_spotlight_with_files(&self, extra_files: &[&str]) -> Vec<SpotlightMatch> {
        let q = self.spotlight_query.trim();
        let mut results: Vec<SpotlightMatch> = Vec::new();

        if let Some(val) = Self::eval_spotlight_math(q) {
            let sub = if q.contains("0x") || q.contains("0X") {
                format!("= {} ({:#X})", val, val)
            } else {
                format!("= {}", val)
            };
            results.push(SpotlightMatch {
                title: String::from(q),
                subtitle: sub,
                kind: SpotlightKind::Calculator(val),
                score: 1200,
            });
        }

        if q.is_empty() {
            for &idx in &[0usize, 1, 2, 5, 6, 9] {
                let app = &ARM64_APPS[idx];
                results.push(SpotlightMatch {
                    title: String::from(cjk_ime::tr(app.name_en, app.name_zh)),
                    subtitle: String::from(cjk_ime::tr(app.subtitle_en, app.subtitle_zh)),
                    kind: SpotlightKind::App(app.id),
                    score: (500 - idx * 10) as u16,
                });
            }
            return results;
        }

        for app in &ARM64_APPS {
            let s_en = fuzzy_rank_score(q, app.name_en);
            let s_zh = fuzzy_rank_score(q, app.name_zh);
            let s_kw = fuzzy_rank_score(q, app.keywords) / 2;
            let s_sub = fuzzy_rank_score(q, app.subtitle_en) / 2;
            let score = s_en.max(s_zh).max(s_kw).max(s_sub);
            if score > 0 {
                results.push(SpotlightMatch {
                    title: String::from(cjk_ime::tr(app.name_en, app.name_zh)),
                    subtitle: String::from(cjk_ime::tr(app.subtitle_en, app.subtitle_zh)),
                    kind: SpotlightKind::App(app.id),
                    score,
                });
            }
        }

        for &(path, desc) in &ARM64_VFS_CATALOG {
            let score = fuzzy_rank_score(q, path).max(fuzzy_rank_score(q, desc) / 2);
            if score > 0 {
                results.push(SpotlightMatch {
                    title: String::from(path),
                    subtitle: String::from(desc),
                    kind: SpotlightKind::VfsFile,
                    score,
                });
            }
        }

        for &path in extra_files {
            if ARM64_VFS_CATALOG.iter().any(|&(p, _)| p == path) {
                continue;
            }
            let score = fuzzy_rank_score(q, path);
            if score > 0 {
                results.push(SpotlightMatch {
                    title: String::from(path),
                    subtitle: String::from("VFS File"),
                    kind: SpotlightKind::VfsFile,
                    score,
                });
            }
        }

        results.sort_by(|a, b| b.score.cmp(&a.score));
        results
    }

    /// Handles touch/pointer tap inside the currently visible overlay panel.
    /// Returns `true` when the tap was consumed by an overlay control or dismissal.
    pub fn handle_overlay_tap(&mut self, x: usize, y: usize, fb_w: usize, fb_h: usize) -> bool {
        if fb_w == 0 || fb_h == 0 {
            return false;
        }
        match self.overlay {
            ArmOverlayState::None => false,
            ArmOverlayState::ControlCenter => self.handle_cc_tap(x, y, fb_w, fb_h),
            ArmOverlayState::Spotlight => {
                let (px, py, pw, ph) = spotlight_rect(fb_w, fb_h);
                if !in_rect(x, y, px, py, pw, ph) {
                    self.overlay = ArmOverlayState::None;
                }
                true
            }
            ArmOverlayState::NotificationCenter => {
                let (px, py, pw, ph) = notif_panel_rect(fb_w, fb_h, self.notifications.len());
                if !in_rect(x, y, px, py, pw, ph) {
                    self.overlay = ArmOverlayState::None;
                    return true;
                }
                // Clear button in top-right of Notification Center header
                let clr_x = px + pw.saturating_sub(58);
                if in_rect(x, y, clr_x, py + 6, 50, 20) {
                    self.clear_notifications();
                }
                true
            }
            ArmOverlayState::AppSwitcher => {
                let cx = fb_w / 2;
                let cw = 168usize.min(fb_w / 2).max(96.min(fb_w));
                let left_edge = cx.saturating_sub(cw / 2);
                let right_edge = cx.saturating_add(cw / 2);
                let cur = active_switcher_app();
                if x < left_edge {
                    set_active_switcher_app((cur + ARM64_APP_COUNT - 1) % ARM64_APP_COUNT);
                } else if x >= right_edge {
                    set_active_switcher_app((cur + 1) % ARM64_APP_COUNT);
                } else {
                    self.overlay = ArmOverlayState::None;
                }
                true
            }
        }
    }

    fn handle_cc_tap(&mut self, x: usize, y: usize, fb_w: usize, fb_h: usize) -> bool {
        let (px, py, pw, ph) = control_center_rect(fb_w, fb_h);
        if !in_rect(x, y, px, py, pw, ph) {
            self.overlay = ArmOverlayState::None;
            return true;
        }
        let ix = px + 10;
        let iw = pw.saturating_sub(20);
        let half_w = iw.saturating_sub(8) / 2;
        let rx = ix + half_w + 8;

        // Locale toggle pill (`EN/中文`) in top-right header
        if in_rect(x, y, ix + iw.saturating_sub(62), py + 6, 62, 20) {
            let next = match cjk_ime::current_locale() {
                ArmLocale::En => ArmLocale::Zh,
                ArmLocale::Zh => ArmLocale::En,
            };
            cjk_ime::set_locale(next);
            return true;
        }

        // 2x2 Connectivity & Mode toggles
        if in_rect(x, y, ix, py + 30, half_w, 32) {
            self.wifi_on = !self.wifi_on;
            return true;
        }
        if in_rect(x, y, rx, py + 30, half_w, 32) {
            self.bt_on = !self.bt_on;
            return true;
        }
        if in_rect(x, y, ix, py + 68, half_w, 32) {
            self.night_shift = !self.night_shift;
            return true;
        }
        if in_rect(x, y, rx, py + 68, half_w, 32) {
            self.focus_dnd = !self.focus_dnd;
            return true;
        }

        // Brightness & Volume horizontal capsule sliders
        if in_rect(x, y, ix, py + 106, iw, 26) && iw > 0 {
            let rel = x.saturating_sub(ix);
            let pct = ((rel.saturating_mul(100)) / iw).clamp(10, 100) as u8;
            self.brightness_pct = pct;
            return true;
        }
        if in_rect(x, y, ix, py + 138, iw, 26) && iw > 0 {
            let rel = x.saturating_sub(ix);
            let pct = ((rel.saturating_mul(100)) / iw).clamp(0, 100) as u8;
            self.volume_pct = pct;
            return true;
        }

        // Wallpaper 3-swatch picker (left bottom card)
        if in_rect(x, y, ix, py + 170, half_w, 56) && half_w >= 3 {
            let slot = ((x.saturating_sub(ix)) * 3) / half_w;
            let name = match slot {
                0 => "sequoia",
                1 => "silk",
                _ => "gradient",
            };
            let _ = ui::set_wallpaper_preset(name);
            return true;
        }

        // Glass Theme 3-swatch picker (right bottom card)
        if in_rect(x, y, rx, py + 170, half_w, 56) && half_w >= 3 {
            let slot = ((x.saturating_sub(rx)) * 3) / half_w;
            let name = match slot {
                0 => "dark",
                1 => "light",
                _ => "vibrant",
            };
            let _ = ui::set_glass_theme(name);
            return true;
        }

        true
    }

    /// Applies pure-integer Apple Night Shift warm amber glaze when `self.night_shift == true`.
    pub fn apply_night_shift_glaze(&self, fb: &mut [u32], stride: usize, fb_h: usize) {
        if !self.night_shift {
            return;
        }
        let eff_h = effective_height(fb.len(), stride, fb_h);
        if eff_h == 0 {
            return;
        }
        let total = eff_h.saturating_mul(stride).min(fb.len());
        for px in &mut fb[..total] {
            let c = *px;
            let r = (c >> 16) & 0xFF;
            let g = (c >> 8) & 0xFF;
            let b = c & 0xFF;
            // Warm color temperature shift: slight red boost (+3%), gentle green (-5%), blue attenuation (-24%)
            let nr = ((r.saturating_mul(264) + 128) >> 8).min(255);
            let ng = (g.saturating_mul(242) + 128) >> 8;
            let nb = (b.saturating_mul(194) + 128) >> 8;
            *px = (nr << 16) | (ng << 8) | nb;
        }
    }

    /// Applies pure-integer display brightness scaling (`0..=100%`) across the framebuffer.
    pub fn apply_brightness(&self, fb: &mut [u32], stride: usize, fb_h: usize) {
        if self.brightness_pct >= 100 {
            return;
        }
        let eff_h = effective_height(fb.len(), stride, fb_h);
        if eff_h == 0 {
            return;
        }
        let scale = ((self.brightness_pct as u32).saturating_mul(256) + 50) / 100;
        let total = eff_h.saturating_mul(stride).min(fb.len());
        for px in &mut fb[..total] {
            let c = *px;
            let r = (((c >> 16) & 0xFF).saturating_mul(scale) + 128) >> 8;
            let g = (((c >> 8) & 0xFF).saturating_mul(scale) + 128) >> 8;
            let b = ((c & 0xFF).saturating_mul(scale) + 128) >> 8;
            *px = (r.min(255) << 16) | (g.min(255) << 8) | b.min(255);
        }
    }

    /// Renders whichever Apple Liquid Glass overlay is currently active onto `fb`.
    pub fn draw_active_overlay(&self, fb: &mut [u32], stride: usize, fb_h: usize) {
        let eff_h = effective_height(fb.len(), stride, fb_h);
        if eff_h == 0 {
            return;
        }
        match self.overlay {
            ArmOverlayState::None => {}
            ArmOverlayState::ControlCenter => self.draw_control_center(fb, stride, eff_h),
            ArmOverlayState::Spotlight => self.draw_spotlight(fb, stride, eff_h),
            ArmOverlayState::NotificationCenter => self.draw_notification_center(fb, stride, eff_h),
            ArmOverlayState::AppSwitcher => self.draw_app_switcher(fb, stride, eff_h),
        }
    }

    // ------------------------------------------------------------------------
    // Overlay 1: Control Center (Top-Right 256x236 Frosted Rounded Glass Panel)
    // ------------------------------------------------------------------------

    fn draw_control_center(&self, fb: &mut [u32], stride: usize, eff_h: usize) {
        let pal = active_glass_palette();
        let (px, py, pw, ph) = control_center_rect(stride, eff_h);
        if pw < 120 || ph < 120 {
            return;
        }
        const RAD: usize = 18;

        draw_outer_shadow_slice(fb, stride, eff_h, px, py, pw, ph, RAD, false, 12, 6, 98);
        draw_glass_panel_slice(
            fb,
            stride,
            eff_h,
            px,
            py,
            pw,
            ph,
            RAD,
            pal.window_tint,
            pal.window_alpha,
            true,
            pal.border_alpha.max(36),
        );
        stroke_rounded_rect_slice(
            fb,
            stride,
            eff_h,
            px.saturating_sub(1),
            py.saturating_sub(1),
            pw + 2,
            ph + 2,
            RAD + 1,
            pal.outer_ring_col,
            pal.outer_ring_alpha,
        );

        let ix = px + 10;
        let iw = pw.saturating_sub(20);
        let half_w = iw.saturating_sub(8) / 2;
        let rx = ix + half_w + 8;

        // Header: Title + EN/中文 Locale Badge
        let title = cjk_ime::tr("Control Center", "控制中心");
        draw_text_mixed(
            fb,
            stride,
            eff_h,
            ix + 2,
            py + 12,
            iw.saturating_sub(66),
            title,
            pal.fg_primary,
            true,
        );

        let loc_w = 58usize.min(iw / 2);
        let loc_x = ix + iw.saturating_sub(loc_w);
        let loc_y = py + 8;
        let is_zh = cjk_ime::current_locale() == ArmLocale::Zh;
        fill_rounded_rect_slice(
            fb,
            stride,
            eff_h,
            loc_x,
            loc_y,
            loc_w,
            16,
            8,
            if is_zh { 0x0A84FF } else { pal.pill_bg },
            if is_zh { 196 } else { pal.pill_bg_alpha.saturating_add(18) },
        );
        stroke_rounded_rect_slice(
            fb,
            stride,
            eff_h,
            loc_x,
            loc_y,
            loc_w,
            16,
            8,
            pal.border_col,
            pal.pill_border_alpha,
        );
        let loc_label = "EN/\u{4E2D}\u{6587}";
        let loc_tw = cjk_ime::text_width_mixed(loc_label, false);
        let loc_tx = loc_x + loc_w.saturating_sub(loc_tw) / 2;
        draw_text_mixed(
            fb,
            stride,
            eff_h,
            loc_tx,
            loc_y + 4,
            loc_w.saturating_sub(4),
            loc_label,
            if is_zh { 0xFFFFFF } else { pal.fg_primary },
            false,
        );

        // 2x2 Connectivity & Quick Mode Grid
        draw_cc_toggle_tile(
            fb,
            stride,
            eff_h,
            ix,
            py + 30,
            half_w,
            32,
            &pal,
            self.wifi_on,
            0x0A84FF,
            CcIcon::Wifi,
            cjk_ime::tr("Wi-Fi", "无线网"),
            if self.wifi_on {
                cjk_ime::tr("WMOS-5G", "已连接")
            } else {
                cjk_ime::tr("Off", "已关闭")
            },
        );
        draw_cc_toggle_tile(
            fb,
            stride,
            eff_h,
            rx,
            py + 30,
            half_w,
            32,
            &pal,
            self.bt_on,
            0x2563EB,
            CcIcon::Bluetooth,
            cjk_ime::tr("Bluetooth", "蓝牙"),
            if self.bt_on {
                cjk_ime::tr("Ready", "已开启")
            } else {
                cjk_ime::tr("Off", "已关闭")
            },
        );
        draw_cc_toggle_tile(
            fb,
            stride,
            eff_h,
            ix,
            py + 68,
            half_w,
            32,
            &pal,
            self.night_shift,
            0xF59E0B,
            CcIcon::NightShift,
            cjk_ime::tr("Night Shift", "夜览"),
            if self.night_shift {
                cjk_ime::tr("Warm", "暖色")
            } else {
                cjk_ime::tr("Off", "关闭")
            },
        );
        draw_cc_toggle_tile(
            fb,
            stride,
            eff_h,
            rx,
            py + 68,
            half_w,
            32,
            &pal,
            self.focus_dnd,
            0x8B5CF6,
            CcIcon::FocusDnd,
            cjk_ime::tr("Focus", "勿扰"),
            if self.focus_dnd {
                cjk_ime::tr("DND On", "已启用")
            } else {
                cjk_ime::tr("Off", "关闭")
            },
        );

        // Smooth Capsule Sliders: Brightness & Volume
        let br_val = format!("{}%", self.brightness_pct.min(100));
        draw_cc_capsule_slider(
            fb,
            stride,
            eff_h,
            ix,
            py + 106,
            iw,
            26,
            &pal,
            self.brightness_pct.min(100),
            CcSliderIcon::Brightness,
            cjk_ime::tr("Display", "亮度"),
            &br_val,
            0xFDE68A,
            0xFFFFFF,
        );

        let vol_val = format!("{}%", self.volume_pct.min(100));
        draw_cc_capsule_slider(
            fb,
            stride,
            eff_h,
            ix,
            py + 138,
            iw,
            26,
            &pal,
            self.volume_pct.min(100),
            CcSliderIcon::Volume,
            cjk_ime::tr("Sound", "音量"),
            &vol_val,
            0x38BDF8,
            0xE0F2FE,
        );

        // Bottom 3-Swatch Wallpaper Quick-Picker & 3-Swatch Glass Theme Switcher
        if py + 226 <= py + ph {
            draw_wallpaper_picker_card(fb, stride, eff_h, ix, py + 170, half_w, 56, &pal);
            draw_theme_picker_card(fb, stride, eff_h, rx, py + 170, half_w, 56, &pal);
        }
    }

    // ------------------------------------------------------------------------
    // Overlay 2: Spotlight (Centered 380x210 Search + Instant Math + Ranked Hits)
    // ------------------------------------------------------------------------

    fn draw_spotlight(&self, fb: &mut [u32], stride: usize, eff_h: usize) {
        let pal = active_glass_palette();
        // Gentle backdrop scrim so the Spotlight glass modal floats cleanly
        blend_rect_slice(fb, stride, eff_h, 0, 0, stride, eff_h, 0x020612, 68);

        let (px, py, pw, ph) = spotlight_rect(stride, eff_h);
        if pw < 160 || ph < 120 {
            return;
        }
        const RAD: usize = 18;

        draw_outer_shadow_slice(fb, stride, eff_h, px, py, pw, ph, RAD, false, 14, 7, 116);
        draw_glass_panel_slice(
            fb,
            stride,
            eff_h,
            px,
            py,
            pw,
            ph,
            RAD,
            pal.window_tint,
            pal.window_alpha.saturating_add(12),
            true,
            pal.border_alpha.max(40),
        );
        stroke_rounded_rect_slice(
            fb,
            stride,
            eff_h,
            px.saturating_sub(1),
            py.saturating_sub(1),
            pw + 2,
            ph + 2,
            RAD + 1,
            pal.outer_ring_col,
            pal.outer_ring_alpha,
        );

        let ix = px + 12;
        let iw = pw.saturating_sub(24);

        // Search input pill with crisp SDF magnifying glass icon
        fill_rounded_rect_slice(
            fb,
            stride,
            eff_h,
            ix,
            py + 10,
            iw,
            32,
            11,
            pal.card_tint,
            pal.card_alpha.saturating_add(16),
        );
        stroke_rounded_rect_slice(
            fb,
            stride,
            eff_h,
            ix,
            py + 10,
            iw,
            32,
            11,
            pal.border_col,
            pal.border_alpha.min(54),
        );

        draw_magnifying_glass_icon(fb, stride, eff_h, ix + 15, py + 25, pal.accent_cyan);

        let query_x = ix + 30;
        let keycap_w = 34usize;
        let query_max_w = iw.saturating_sub(36 + keycap_w);
        if self.spotlight_query.is_empty() {
            let ph_text = cjk_ime::tr(
                "Spotlight · Apps, VFS, or Math",
                "聚焦搜索 · 应用、文件或计算",
            );
            draw_text_mixed(
                fb,
                stride,
                eff_h,
                query_x,
                py + 22,
                query_max_w,
                ph_text,
                pal.fg_muted,
                false,
            );
        } else {
            draw_text_mixed(
                fb,
                stride,
                eff_h,
                query_x,
                py + 22,
                query_max_w.saturating_sub(4),
                &self.spotlight_query,
                pal.fg_primary,
                true,
            );
            let qw = cjk_ime::text_width_mixed(&self.spotlight_query, true)
                .min(query_max_w.saturating_sub(4));
            fill_rounded_rect_slice(
                fb,
                stride,
                eff_h,
                query_x + qw + 2,
                py + 18,
                2,
                16,
                1,
                pal.accent_blue,
                245,
            );
        }

        // Right-aligned ESC keycap badge
        let esc_x = ix + iw.saturating_sub(keycap_w + 4);
        fill_rounded_rect_slice(
            fb,
            stride,
            eff_h,
            esc_x,
            py + 17,
            keycap_w,
            18,
            6,
            pal.pill_bg,
            pal.pill_bg_alpha.saturating_add(12),
        );
        draw_text_aa(
            fb,
            stride,
            eff_h,
            esc_x + 7,
            py + 22,
            keycap_w.saturating_sub(8),
            "ESC",
            pal.fg_muted,
            false,
        );

        // Subtle separator below search bar
        blend_rect_slice(
            fb,
            stride,
            eff_h,
            px + 12,
            py + 47,
            pw.saturating_sub(24),
            1,
            pal.divider_col,
            pal.divider_alpha,
        );

        let matches = self.search_spotlight();
        let mut cur_y = py + 53;
        let max_list_y = py + ph.saturating_sub(20);
        let mut shown = 0usize;

        for (idx, item) in matches.iter().enumerate() {
            match item.kind {
                SpotlightKind::Calculator(_) => {
                    if cur_y + 32 > max_list_y {
                        break;
                    }
                    // Highlighted Instant Calculator Card
                    fill_rounded_rect_slice(
                        fb,
                        stride,
                        eff_h,
                        ix,
                        cur_y,
                        iw,
                        32,
                        10,
                        0x1D4ED8,
                        if pal.is_light { 62 } else { 108 },
                    );
                    stroke_rounded_rect_slice(
                        fb,
                        stride,
                        eff_h,
                        ix,
                        cur_y,
                        iw,
                        32,
                        10,
                        pal.accent_cyan,
                        96,
                    );
                    // Amber calculator emblem
                    fill_rounded_rect_slice(
                        fb,
                        stride,
                        eff_h,
                        ix + 7,
                        cur_y + 6,
                        20,
                        20,
                        6,
                        0xF97316,
                        245,
                    );
                    draw_text_aa(fb, stride, eff_h, ix + 13, cur_y + 12, 12, "=", 0xFFFFFF, true);

                    let res_w = font_aa::text_width(&item.subtitle, true);
                    let expr_max = iw.saturating_sub(48 + res_w);
                    draw_text_mixed(
                        fb,
                        stride,
                        eff_h,
                        ix + 34,
                        cur_y + 12,
                        expr_max,
                        &item.title,
                        pal.fg_secondary,
                        false,
                    );
                    let res_x = ix + iw.saturating_sub(res_w + 10);
                    draw_text_aa(
                        fb,
                        stride,
                        eff_h,
                        res_x,
                        cur_y + 12,
                        res_w + 6,
                        &item.subtitle,
                        if pal.is_light { 0x0F172A } else { 0xFFFFFF },
                        true,
                    );
                    cur_y += 37;
                    shown += 1;
                }
                SpotlightKind::App(app_id) => {
                    if cur_y + 24 > max_list_y {
                        break;
                    }
                    let selected = idx == 0;
                    if selected {
                        fill_rounded_rect_slice(
                            fb,
                            stride,
                            eff_h,
                            ix,
                            cur_y,
                            iw,
                            23,
                            8,
                            0x2563EB,
                            if pal.is_light { 58 } else { 114 },
                        );
                    }
                    draw_arm_app_icon(fb, stride, eff_h, ix + 6, cur_y + 3, 17, app_id);
                    let tag = cjk_ime::tr("App", "应用");
                    let tag_w = cjk_ime::text_width_mixed(tag, false) + 12;
                    let sub_w = cjk_ime::text_width_mixed(&item.subtitle, false).min(iw / 2);
                    let name_max = iw.saturating_sub(36 + tag_w);
                    draw_text_mixed(
                        fb,
                        stride,
                        eff_h,
                        ix + 29,
                        cur_y + 8,
                        name_max,
                        &item.title,
                        if selected && !pal.is_light {
                            0xFFFFFF
                        } else {
                            pal.fg_primary
                        },
                        selected,
                    );
                    // Right-aligned subtitle + compact category pill
                    let tag_x = ix + iw.saturating_sub(tag_w + 4);
                    if sub_w > 0 && ix + 132 + sub_w < tag_x {
                        let sub_x = tag_x.saturating_sub(sub_w + 8);
                        draw_text_mixed(
                            fb,
                            stride,
                            eff_h,
                            sub_x,
                            cur_y + 8,
                            sub_w + 2,
                            &item.subtitle,
                            if selected && !pal.is_light {
                                0xE0F2FE
                            } else {
                                pal.fg_muted
                            },
                            false,
                        );
                    }
                    fill_rounded_rect_slice(
                        fb,
                        stride,
                        eff_h,
                        tag_x,
                        cur_y + 4,
                        tag_w,
                        15,
                        7,
                        pal.pill_bg,
                        pal.pill_bg_alpha.saturating_add(14),
                    );
                    draw_text_mixed(
                        fb,
                        stride,
                        eff_h,
                        tag_x + 6,
                        cur_y + 8,
                        tag_w.saturating_sub(8),
                        tag,
                        pal.fg_secondary,
                        false,
                    );
                    cur_y += 25;
                    shown += 1;
                }
                SpotlightKind::VfsFile => {
                    if cur_y + 24 > max_list_y {
                        break;
                    }
                    let selected = idx == 0;
                    if selected {
                        fill_rounded_rect_slice(
                            fb,
                            stride,
                            eff_h,
                            ix,
                            cur_y,
                            iw,
                            23,
                            8,
                            0x2563EB,
                            if pal.is_light { 58 } else { 114 },
                        );
                    }
                    // Miniature VFS file badge
                    let is_proc = item.title.starts_with("/proc/");
                    let badge_col = if is_proc {
                        pal.accent_purple
                    } else {
                        pal.accent_green
                    };
                    fill_rounded_rect_slice(
                        fb,
                        stride,
                        eff_h,
                        ix + 7,
                        cur_y + 4,
                        15,
                        15,
                        4,
                        badge_col,
                        215,
                    );
                    draw_text_aa(
                        fb,
                        stride,
                        eff_h,
                        ix + 11,
                        cur_y + 8,
                        10,
                        if is_proc { "P" } else { "F" },
                        0xFFFFFF,
                        true,
                    );

                    let tag = if is_proc { "PROC" } else { "VFS" };
                    let tag_w = font_aa::text_width(tag, false) + 12;
                    let tag_x = ix + iw.saturating_sub(tag_w + 4);
                    draw_text_mixed(
                        fb,
                        stride,
                        eff_h,
                        ix + 29,
                        cur_y + 8,
                        tag_x.saturating_sub(ix + 34),
                        &item.title,
                        pal.fg_primary,
                        selected,
                    );
                    fill_rounded_rect_slice(
                        fb,
                        stride,
                        eff_h,
                        tag_x,
                        cur_y + 4,
                        tag_w,
                        15,
                        7,
                        badge_col,
                        54,
                    );
                    draw_text_aa(
                        fb,
                        stride,
                        eff_h,
                        tag_x + 6,
                        cur_y + 8,
                        tag_w.saturating_sub(8),
                        tag,
                        badge_col,
                        false,
                    );
                    cur_y += 25;
                    shown += 1;
                }
            }
        }

        if shown == 0 {
            let empty_msg = cjk_ime::tr("No matches in Apps or VFS", "未找到匹配的应用或文件");
            let ew = cjk_ime::text_width_mixed(empty_msg, false);
            draw_text_mixed(
                fb,
                stride,
                eff_h,
                px + pw.saturating_sub(ew) / 2,
                py + 104,
                iw,
                empty_msg,
                pal.fg_muted,
                false,
            );
        }

        // Subtle footer metadata strip
        let footer = format!(
            "{} {} \u{00B7} {} VFS \u{00B7} Int Calc",
            ARM64_APP_COUNT,
            cjk_ime::tr("Apps", "应用"),
            ARM64_VFS_CATALOG.len()
        );
        let fw = cjk_ime::text_width_mixed(&footer, false);
        draw_text_mixed(
            fb,
            stride,
            eff_h,
            px + pw.saturating_sub(fw) / 2,
            py + ph.saturating_sub(14),
            iw,
            &footer,
            pal.fg_muted,
            false,
        );
    }

    // ------------------------------------------------------------------------
    // Overlay 3: Notification Center (Top-Center Frosted Stacked Alert Cards)
    // ------------------------------------------------------------------------

    fn draw_notification_center(&self, fb: &mut [u32], stride: usize, eff_h: usize) {
        let pal = active_glass_palette();
        let (px, py, pw, ph) = notif_panel_rect(stride, eff_h, self.notifications.len());
        if pw < 140 || ph < 70 {
            return;
        }
        const RAD: usize = 16;

        // Top translucent header capsule
        draw_outer_shadow_slice(fb, stride, eff_h, px, py, pw, 30, 14, false, 8, 4, 80);
        draw_glass_panel_slice(
            fb,
            stride,
            eff_h,
            px,
            py,
            pw,
            30,
            14,
            pal.window_tint,
            pal.window_alpha,
            true,
            pal.border_alpha.max(36),
        );

        let hdr_title = cjk_ime::tr("Notification Center", "通知中心");
        draw_text_mixed(
            fb,
            stride,
            eff_h,
            px + 12,
            py + 11,
            pw.saturating_sub(110),
            hdr_title,
            pal.fg_primary,
            true,
        );

        // Live alert count badge next to title
        let title_w = cjk_ime::text_width_mixed(hdr_title, true);
        let cnt_txt = format!("{}", self.notifications.len());
        let badge_w = (font_aa::text_width(&cnt_txt, true) + 10).max(18);
        let badge_x = px + 18 + title_w;
        if badge_x + badge_w + 56 < px + pw {
            let badge_col = if self.focus_dnd {
                pal.accent_purple
            } else if self.notifications.is_empty() {
                pal.fg_muted
            } else {
                0xEF4444
            };
            fill_rounded_rect_slice(
                fb,
                stride,
                eff_h,
                badge_x,
                py + 7,
                badge_w,
                16,
                8,
                badge_col,
                220,
            );
            let tx = badge_x + badge_w.saturating_sub(font_aa::text_width(&cnt_txt, true)) / 2;
            draw_text_aa(fb, stride, eff_h, tx, py + 11, badge_w, &cnt_txt, 0xFFFFFF, true);
        }

        // Right-aligned Clear pill
        let clr_lbl = cjk_ime::tr("Clear", "清除");
        let clr_w = (cjk_ime::text_width_mixed(clr_lbl, false) + 16).max(44);
        let clr_x = px + pw.saturating_sub(clr_w + 8);
        fill_rounded_rect_slice(
            fb,
            stride,
            eff_h,
            clr_x,
            py + 7,
            clr_w,
            16,
            8,
            pal.pill_bg,
            pal.pill_bg_alpha.saturating_add(16),
        );
        let clr_tx = clr_x + clr_w.saturating_sub(cjk_ime::text_width_mixed(clr_lbl, false)) / 2;
        draw_text_mixed(
            fb,
            stride,
            eff_h,
            clr_tx,
            py + 11,
            clr_w,
            clr_lbl,
            pal.fg_secondary,
            false,
        );

        let mut cy = py + 36;
        if self.notifications.is_empty() {
            let card_h = 54usize.min(eff_h.saturating_sub(cy + 8));
            if card_h >= 34 {
                draw_outer_shadow_slice(fb, stride, eff_h, px, cy, pw, card_h, RAD, false, 10, 5, 86);
                draw_glass_panel_slice(
                    fb,
                    stride,
                    eff_h,
                    px,
                    cy,
                    pw,
                    card_h,
                    RAD,
                    pal.card_tint,
                    pal.card_alpha,
                    true,
                    pal.border_alpha.max(32),
                );
                let empty = if self.focus_dnd {
                    cjk_ime::tr("Focus DND Active · Alerts Silenced", "勿扰模式已开启 · 通知已静音")
                } else {
                    cjk_ime::tr("No New Notifications", "暂无新通知")
                };
                let ew = cjk_ime::text_width_mixed(empty, false);
                draw_text_mixed(
                    fb,
                    stride,
                    eff_h,
                    px + pw.saturating_sub(ew) / 2,
                    cy + card_h / 2 - 4,
                    pw.saturating_sub(20),
                    empty,
                    pal.fg_muted,
                    false,
                );
            }
            return;
        }

        // Stacked frosted cards (newest first, up to 4 visible)
        let card_h = 46usize;
        let visible = self.notifications.len().min(4);
        let seq = NOTIF_EVENT_SEQ.load(Ordering::Relaxed);
        for slot in 0..visible {
            if cy + card_h > eff_h.saturating_sub(8) {
                break;
            }
            let notif_idx = self.notifications.len() - 1 - slot;
            let (ref title, ref body) = self.notifications[notif_idx];
            draw_outer_shadow_slice(fb, stride, eff_h, px, cy, pw, card_h, 14, false, 9, 4, 86);
            draw_glass_panel_slice(
                fb,
                stride,
                eff_h,
                px,
                cy,
                pw,
                card_h,
                14,
                pal.card_tint,
                pal.card_alpha.saturating_add(14),
                true,
                pal.border_alpha.max(36),
            );

            // Categorized alert icon badge on left
            let (accent, glyph) = notification_badge_style(title, &pal);
            fill_rounded_rect_slice(fb, stride, eff_h, px + 10, cy + 10, 26, 26, 8, accent, 224);
            draw_text_aa(fb, stride, eff_h, px + 19, cy + 19, 12, glyph, 0xFFFFFF, true);

            // Unread live indicator dot on badge corner
            fill_circle_aa_slice(
                fb,
                stride,
                eff_h,
                ((px + 34) as i64) * 16,
                ((cy + 12) as i64) * 16,
                48,
                if self.focus_dnd {
                    pal.accent_purple
                } else {
                    0x38BDF8
                },
                245,
            );

            // Live timestamp pill on top-right
            let ts = format_notif_timestamp(slot, seq);
            let ts_w = font_aa::text_width(&ts, false);
            let ts_x = px + pw.saturating_sub(ts_w + 12);
            draw_text_aa(fb, stride, eff_h, ts_x, cy + 11, ts_w + 4, &ts, pal.fg_muted, false);

            // Title & Body lines
            let text_x = px + 44;
            draw_text_mixed(
                fb,
                stride,
                eff_h,
                text_x,
                cy + 11,
                ts_x.saturating_sub(text_x + 8),
                title,
                pal.fg_primary,
                true,
            );
            draw_text_mixed(
                fb,
                stride,
                eff_h,
                text_x,
                cy + 27,
                pw.saturating_sub(56),
                body,
                pal.fg_secondary,
                false,
            );

            cy += card_h + 6;
        }

        // Stacked deck peek indicator when more than 4 notifications exist
        if self.notifications.len() > visible && cy + 14 <= eff_h.saturating_sub(4) {
            let more_w = pw.saturating_sub(24);
            let more_x = px + 12;
            fill_rounded_rect_slice(
                fb,
                stride,
                eff_h,
                more_x,
                cy,
                more_w,
                14,
                7,
                pal.card_tint,
                pal.card_alpha.saturating_sub(24),
            );
            let more_txt = format!("+{} more", self.notifications.len() - visible);
            let mw = font_aa::text_width(&more_txt, false);
            draw_text_aa(
                fb,
                stride,
                eff_h,
                more_x + more_w.saturating_sub(mw) / 2,
                cy + 3,
                more_w,
                &more_txt,
                pal.fg_muted,
                false,
            );
        }
    }

    // ------------------------------------------------------------------------
    // Overlay 4: App Switcher (Horizontal iOS/iPadOS Frosted Card Carousel)
    // ------------------------------------------------------------------------

    fn draw_app_switcher(&self, fb: &mut [u32], stride: usize, eff_h: usize) {
        let pal = active_glass_palette();
        // Translucent full-screen veil so open app cards pop cleanly
        blend_rect_slice(fb, stride, eff_h, 0, 0, stride, eff_h, 0x040814, 126);

        let active_idx = active_switcher_app();
        let prev_idx = (active_idx + ARM64_APP_COUNT - 1) % ARM64_APP_COUNT;
        let next_idx = (active_idx + 1) % ARM64_APP_COUNT;

        // Top centered Switcher title pill
        let hdr = format!(
            "{} \u{00B7} {}/{}",
            cjk_ime::tr("App Switcher", "应用切换器"),
            active_idx + 1,
            ARM64_APP_COUNT
        );
        let hdr_w = (cjk_ime::text_width_mixed(&hdr, true) + 26).min(stride.saturating_sub(20));
        let hdr_x = stride.saturating_sub(hdr_w) / 2;
        let hdr_y = 22usize.min(eff_h / 10);
        draw_glass_panel_slice(
            fb,
            stride,
            eff_h,
            hdr_x,
            hdr_y,
            hdr_w,
            22,
            11,
            pal.dock_tint,
            pal.dock_alpha.saturating_add(18),
            true,
            pal.border_alpha.max(36),
        );
        let hdr_tw = cjk_ime::text_width_mixed(&hdr, true);
        draw_text_mixed_shadow(
            fb,
            stride,
            eff_h,
            hdr_x + hdr_w.saturating_sub(hdr_tw) / 2,
            hdr_y + 7,
            hdr_w.saturating_sub(10),
            &hdr,
            pal.fg_primary,
            true,
            if pal.is_light { 0 } else { 96 },
        );

        // Card carousel geometry
        let cw = 168usize.min(stride / 2).max(110.min(stride.saturating_sub(16)));
        let ch = 152usize.min(eff_h.saturating_sub(116)).max(96.min(eff_h.saturating_sub(48)));
        let sw = (cw * 82) / 100;
        let sh = (ch * 84) / 100;
        let gap = 14usize.min(stride / 28).max(8);

        let cx = stride.saturating_sub(cw) / 2;
        let cy = (eff_h.saturating_sub(ch)) / 2;
        let side_y = cy + (ch.saturating_sub(sh)) / 2 + 6;

        // Left flanking card
        if cx > gap + 12 {
            let lx = cx.saturating_sub(gap + sw);
            let draw_w = sw.min(cx.saturating_sub(gap));
            draw_switcher_card(fb, stride, eff_h, lx, side_y, draw_w, sh, prev_idx, false, &pal);
        }

        // Right flanking card
        let rx = cx + cw + gap;
        if rx + 12 < stride {
            let draw_w = sw.min(stride.saturating_sub(rx + 4));
            draw_switcher_card(fb, stride, eff_h, rx, side_y, draw_w, sh, next_idx, false, &pal);
        }

        // Center elevated active card (drawn last so shadow overlaps flanks cleanly)
        draw_switcher_card(
            fb,
            stride,
            eff_h,
            cx,
            cy.saturating_sub(4),
            cw,
            ch,
            active_idx,
            true,
            &pal,
        );

        // Active Indicator Pill below center card
        let active_app = &ARM64_APPS[active_idx];
        let pill_txt = format!(
            "{} \u{00B7} {}",
            cjk_ime::tr("Active", "当前"),
            cjk_ime::tr(active_app.name_en, active_app.name_zh)
        );
        let pill_w = (cjk_ime::text_width_mixed(&pill_txt, true) + 30).min(stride.saturating_sub(24));
        let pill_x = stride.saturating_sub(pill_w) / 2;
        let pill_y = (cy + ch + 8).min(eff_h.saturating_sub(38));
        draw_glass_panel_slice(
            fb,
            stride,
            eff_h,
            pill_x,
            pill_y,
            pill_w,
            20,
            10,
            pal.dock_tint,
            pal.dock_alpha.saturating_add(24),
            true,
            pal.border_alpha.max(46),
        );
        fill_circle_aa_slice(
            fb,
            stride,
            eff_h,
            ((pill_x + 12) as i64) * 16,
            ((pill_y + 10) as i64) * 16,
            46,
            active_app.accent,
            255,
        );
        draw_text_mixed(
            fb,
            stride,
            eff_h,
            pill_x + 21,
            pill_y + 6,
            pill_w.saturating_sub(26),
            &pill_txt,
            pal.fg_primary,
            true,
        );

        // Horizontal carousel page indicator dots (active app expands into a luminous pill)
        let dots_y = (pill_y + 26).min(eff_h.saturating_sub(14));
        let total_dots_w = (ARM64_APP_COUNT - 1) * 10 + 18;
        let mut dx = stride.saturating_sub(total_dots_w) / 2;
        for i in 0..ARM64_APP_COUNT {
            if i == active_idx {
                fill_rounded_rect_slice(fb, stride, eff_h, dx, dots_y, 16, 4, 2, active_app.accent, 250);
                dx += 20;
            } else {
                fill_rounded_rect_slice(fb, stride, eff_h, dx, dots_y, 4, 4, 2, pal.fg_muted, 150);
                dx += 10;
            }
        }

        // Bottom iOS/iPadOS Home Indicator Capsule
        let bar_w = 108usize.min(stride / 3);
        let bar_x = stride.saturating_sub(bar_w) / 2;
        let bar_y = eff_h.saturating_sub(7);
        fill_rounded_rect_slice(fb, stride, eff_h, bar_x, bar_y, bar_w, 4, 2, 0xFFFFFF, 192);
    }
}

// ============================================================================
// Pure-Integer Helper Functions & Apple Micro-UI Primitives
// ============================================================================

#[inline]
fn effective_height(fb_len: usize, stride: usize, fb_h: usize) -> usize {
    if stride == 0 || fb_h == 0 || fb_len == 0 {
        0
    } else {
        fb_h.min(fb_len / stride)
    }
}

#[inline]
fn pair_distance_q4(a: (usize, usize), b: (usize, usize)) -> u64 {
    let dx = (a.0 as i64 - b.0 as i64).unsigned_abs().saturating_mul(16);
    let dy = (a.1 as i64 - b.1 as i64).unsigned_abs().saturating_mul(16);
    isqrt_u64(dx.saturating_mul(dx).saturating_add(dy.saturating_mul(dy)))
}

#[inline]
fn in_rect(px: usize, py: usize, x: usize, y: usize, w: usize, h: usize) -> bool {
    px >= x && px < x.saturating_add(w) && py >= y && py < y.saturating_add(h)
}

fn control_center_rect(stride: usize, eff_h: usize) -> (usize, usize, usize, usize) {
    let pw = 256usize.min(stride.saturating_sub(12));
    let ph = 236usize.min(eff_h.saturating_sub(12));
    let px = stride.saturating_sub(pw + 10);
    let py = if eff_h >= ph + 36 { 28 } else { eff_h.saturating_sub(ph) / 2 };
    (px, py, pw, ph)
}

fn spotlight_rect(stride: usize, eff_h: usize) -> (usize, usize, usize, usize) {
    let pw = 380usize.min(stride.saturating_sub(16));
    let ph = 210usize.min(eff_h.saturating_sub(16));
    let px = stride.saturating_sub(pw) / 2;
    let py = if eff_h >= ph + 64 {
        (eff_h - ph) / 2 - 16
    } else {
        eff_h.saturating_sub(ph) / 2
    };
    (px, py, pw, ph)
}

fn notif_panel_rect(stride: usize, eff_h: usize, count: usize) -> (usize, usize, usize, usize) {
    let pw = 316usize.min(stride.saturating_sub(16));
    let cards_h = if count == 0 {
        54
    } else {
        let vis = count.min(4);
        vis * 52 + if count > 4 { 18 } else { 0 }
    };
    let ph = (36 + cards_h).min(eff_h.saturating_sub(16));
    let px = stride.saturating_sub(pw) / 2;
    let py = if eff_h >= ph + 34 { 28 } else { 8 };
    (px, py, pw, ph)
}

fn fuzzy_rank_score(query: &str, candidate: &str) -> u16 {
    let q = query.trim();
    if q.is_empty() || candidate.is_empty() {
        return 0;
    }
    if candidate.eq_ignore_ascii_case(q) {
        return 1000;
    }
    let qb: Vec<u8> = q.bytes().map(|b| b.to_ascii_lowercase()).collect();
    let cb: Vec<u8> = candidate.bytes().map(|b| b.to_ascii_lowercase()).collect();
    if cb.len() >= qb.len() && cb[..qb.len()] == qb[..] {
        return 800;
    }
    if cb.len() >= qb.len() && cb.windows(qb.len()).any(|w| w == qb.as_slice()) {
        return 600;
    }
    // Ordered subsequence fuzzy match
    let mut qi = 0usize;
    for &b in &cb {
        if qi < qb.len() && b == qb[qi] {
            qi += 1;
        }
    }
    if qi == qb.len() {
        (200 + (qb.len().min(30) * 8)) as u16
    } else {
        0
    }
}

fn format_notif_timestamp(slot: usize, seq: u32) -> String {
    match slot {
        0 => String::from(cjk_ime::tr("now", "刚刚")),
        1 => format!("{}m", 1 + (seq % 2)),
        2 => format!("{}m", 4 + (seq % 3)),
        _ => format!("{}m", 9 + (seq % 5)),
    }
}

fn notification_badge_style(title: &str, pal: &GlassPalette) -> (u32, &'static str) {
    let lower: String = title.chars().map(|c| c.to_ascii_lowercase()).collect();
    if lower.contains("wi-fi") || lower.contains("net") || lower.contains("airdrop") {
        (0x0A84FF, "W")
    } else if lower.contains("bat") || lower.contains("power") || lower.contains("night") {
        (0xF59E0B, "P")
    } else if lower.contains("music") || lower.contains("audio") {
        (0xEC4899, "M")
    } else if lower.contains("sec") || lower.contains("sha") || lower.contains("warn") {
        (0xEF4444, "!")
    } else if lower.contains("mail") || lower.contains("msg") || lower.contains("chat") {
        (0x10B981, "@")
    } else {
        (pal.accent_blue, "i")
    }
}

#[inline]
fn blend_rect_slice(
    fb: &mut [u32],
    stride: usize,
    eff_h: usize,
    x: usize,
    y: usize,
    w: usize,
    h: usize,
    color: u32,
    alpha: u8,
) {
    if w == 0 || h == 0 || alpha == 0 || x >= stride || y >= eff_h {
        return;
    }
    let x1 = x.saturating_add(w).min(stride);
    let y1 = y.saturating_add(h).min(eff_h);
    for py in y..y1 {
        let row = py * stride;
        for px in x..x1 {
            let idx = row + px;
            if idx < fb.len() {
                fb[idx] = blend_pixel(fb[idx], color, alpha);
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn fill_rounded_rect_slice(
    fb: &mut [u32],
    stride: usize,
    eff_h: usize,
    x: usize,
    y: usize,
    w: usize,
    h: usize,
    r: usize,
    color: u32,
    alpha: u8,
) {
    if w == 0 || h == 0 || alpha == 0 || x >= stride || y >= eff_h {
        return;
    }
    let x1 = x.saturating_add(w).min(stride);
    let y1 = y.saturating_add(h).min(eff_h);
    for py in y..y1 {
        let ly = py - y;
        let row = py * stride;
        for px in x..x1 {
            let lx = px - x;
            let cov = rounded_rect_coverage(lx, ly, w, h, r);
            if cov == 0 {
                continue;
            }
            let eff_a = ((alpha as u32 * cov as u32 + 127) / 255) as u8;
            let idx = row + px;
            if idx < fb.len() {
                fb[idx] = blend_pixel(fb[idx], color, eff_a);
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn stroke_rounded_rect_slice(
    fb: &mut [u32],
    stride: usize,
    eff_h: usize,
    x: usize,
    y: usize,
    w: usize,
    h: usize,
    r: usize,
    color: u32,
    alpha: u8,
) {
    if w < 2 || h < 2 || alpha == 0 || x >= stride || y >= eff_h {
        return;
    }
    let x1 = x.saturating_add(w).min(stride);
    let y1 = y.saturating_add(h).min(eff_h);
    let inner_r = r.saturating_sub(1);
    for py in y..y1 {
        let ly = py - y;
        let row = py * stride;
        for px in x..x1 {
            let lx = px - x;
            let out_cov = rounded_rect_coverage(lx, ly, w, h, r);
            if out_cov == 0 {
                continue;
            }
            let in_cov = if lx >= 1 && ly >= 1 && lx + 1 < w && ly + 1 < h {
                rounded_rect_coverage(lx - 1, ly - 1, w - 2, h - 2, inner_r)
            } else {
                0
            };
            let rim = out_cov.saturating_sub(in_cov);
            if rim > 0 {
                let eff_a = ((alpha as u32 * rim as u32 + 127) / 255) as u8;
                let idx = row + px;
                if idx < fb.len() {
                    fb[idx] = blend_pixel(fb[idx], color, eff_a);
                }
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn fill_rounded_gradient_h_slice(
    fb: &mut [u32],
    stride: usize,
    eff_h: usize,
    x: usize,
    y: usize,
    w: usize,
    h: usize,
    r: usize,
    c0: u32,
    c1: u32,
    alpha: u8,
) {
    if w == 0 || h == 0 || alpha == 0 || x >= stride || y >= eff_h {
        return;
    }
    let x1 = x.saturating_add(w).min(stride);
    let y1 = y.saturating_add(h).min(eff_h);
    let den = w.saturating_sub(1).max(1);
    for py in y..y1 {
        let ly = py - y;
        let row = py * stride;
        for px in x..x1 {
            let lx = px - x;
            let cov = rounded_rect_coverage(lx, ly, w, h, r);
            if cov == 0 {
                continue;
            }
            let col = lerp_color(c0, c1, lx, den);
            let eff_a = ((alpha as u32 * cov as u32 + 127) / 255) as u8;
            let idx = row + px;
            if idx < fb.len() {
                fb[idx] = blend_pixel(fb[idx], col, eff_a);
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_text_mixed(
    fb: &mut [u32],
    stride: usize,
    eff_h: usize,
    x: usize,
    y: usize,
    max_w: usize,
    text: &str,
    color: u32,
    semibold: bool,
) {
    if max_w == 0 || x >= stride || y >= eff_h {
        return;
    }
    let max_x = x.saturating_add(max_w).min(stride);
    let mut cx = x;
    let mut seg_start: Option<usize> = None;

    for (byte_idx, ch) in text.char_indices() {
        if cx >= max_x {
            return;
        }
        if cjk_ime::is_cjk_char(ch) {
            if let Some(start) = seg_start.take() {
                let seg = &text[start..byte_idx];
                draw_text_aa(
                    fb,
                    stride,
                    eff_h,
                    cx,
                    y,
                    max_x.saturating_sub(cx),
                    seg,
                    color,
                    semibold,
                );
                cx = cx.saturating_add(font_aa::text_width(seg, semibold));
                if cx >= max_x {
                    return;
                }
            }
            let adv = cjk_ime::draw_cjk_glyph_aa(
                fb,
                stride,
                eff_h,
                cx,
                y.saturating_sub(2),
                max_x,
                ch,
                color,
                255,
            );
            cx = cx.saturating_add(adv);
        } else if seg_start.is_none() {
            seg_start = Some(byte_idx);
        }
    }
    if let Some(start) = seg_start {
        if cx < max_x {
            let seg = &text[start..];
            draw_text_aa(
                fb,
                stride,
                eff_h,
                cx,
                y,
                max_x.saturating_sub(cx),
                seg,
                color,
                semibold,
            );
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_text_mixed_shadow(
    fb: &mut [u32],
    stride: usize,
    eff_h: usize,
    x: usize,
    y: usize,
    max_w: usize,
    text: &str,
    color: u32,
    semibold: bool,
    shadow_alpha: u8,
) {
    if !text.chars().any(cjk_ime::is_cjk_char) {
        draw_text_aa_shadow(
            fb,
            stride,
            eff_h,
            x,
            y,
            max_w,
            text,
            color,
            semibold,
            shadow_alpha,
        );
        return;
    }
    if shadow_alpha > 0 && y + 1 < eff_h {
        draw_text_mixed(fb, stride, eff_h, x, y + 1, max_w, text, 0x020610, semibold);
    }
    draw_text_mixed(fb, stride, eff_h, x, y, max_w, text, color, semibold);
}

#[derive(Clone, Copy)]
enum CcIcon {
    Wifi,
    Bluetooth,
    NightShift,
    FocusDnd,
}

#[derive(Clone, Copy)]
enum CcSliderIcon {
    Brightness,
    Volume,
}

#[allow(clippy::too_many_arguments)]
fn draw_cc_toggle_tile(
    fb: &mut [u32],
    stride: usize,
    eff_h: usize,
    x: usize,
    y: usize,
    w: usize,
    h: usize,
    pal: &GlassPalette,
    active: bool,
    accent: u32,
    icon: CcIcon,
    title: &str,
    subtitle: &str,
) {
    fill_rounded_rect_slice(fb, stride, eff_h, x, y, w, h, 10, pal.card_tint, pal.card_alpha);
    stroke_rounded_rect_slice(
        fb,
        stride,
        eff_h,
        x,
        y,
        w,
        h,
        10,
        if active { accent } else { pal.border_col },
        if active { 96 } else { pal.border_alpha.min(44) },
    );

    // Circular Apple icon badge
    let bcx = x + 16;
    let bcy = y + h / 2;
    let badge_bg = if active { accent } else { pal.meter_track };
    fill_circle_aa_slice(
        fb,
        stride,
        eff_h,
        (bcx as i64) * 16 + 8,
        (bcy as i64) * 16 + 8,
        10 * 16,
        badge_bg,
        if active { 242 } else { 186 },
    );
    let fg_icon = if active { 0xFFFFFF } else { pal.fg_secondary };
    match icon {
        CcIcon::Wifi => {
            icons::draw_wifi_icon_slice(fb, stride, eff_h, bcx.saturating_sub(6), bcy.saturating_sub(4), fg_icon, active);
        }
        CcIcon::Bluetooth => {
            draw_bluetooth_glyph(fb, stride, eff_h, bcx, bcy, fg_icon);
        }
        CcIcon::NightShift => {
            draw_sun_glyph(fb, stride, eff_h, bcx, bcy, fg_icon);
        }
        CcIcon::FocusDnd => {
            draw_crescent_glyph(fb, stride, eff_h, bcx, bcy, fg_icon, badge_bg);
        }
    }

    let tx = x + 31;
    let max_tw = w.saturating_sub(36);
    draw_text_mixed(fb, stride, eff_h, tx, y + 6, max_tw, title, pal.fg_primary, true);
    draw_text_mixed(
        fb,
        stride,
        eff_h,
        tx,
        y + 18,
        max_tw,
        subtitle,
        if active { accent } else { pal.fg_muted },
        false,
    );
}

#[allow(clippy::too_many_arguments)]
fn draw_cc_capsule_slider(
    fb: &mut [u32],
    stride: usize,
    eff_h: usize,
    x: usize,
    y: usize,
    w: usize,
    h: usize,
    pal: &GlassPalette,
    pct: u8,
    icon: CcSliderIcon,
    label: &str,
    pct_str: &str,
    c0: u32,
    c1: u32,
) {
    let rad = h / 2;
    fill_rounded_rect_slice(fb, stride, eff_h, x, y, w, h, rad, pal.card_tint, pal.card_alpha.saturating_add(14));
    stroke_rounded_rect_slice(fb, stride, eff_h, x, y, w, h, rad, pal.border_col, pal.border_alpha.min(48));

    let fill_w = (((w.saturating_sub(2)) * (pct as usize)) / 100).max(if pct > 0 { h } else { 0 });
    if fill_w > 0 {
        fill_rounded_gradient_h_slice(
            fb,
            stride,
            eff_h,
            x + 1,
            y + 1,
            fill_w,
            h.saturating_sub(2),
            rad.saturating_sub(1),
            c0,
            c1,
            214,
        );
        // Glossy thumb knob at slider fill end
        let kx = x + fill_w.saturating_sub(rad).max(rad).min(w.saturating_sub(rad));
        let ky = y + h / 2;
        fill_circle_aa_slice(fb, stride, eff_h, (kx as i64) * 16 + 8, (ky as i64) * 16 + 16, 136, 0x020612, 72);
        fill_circle_aa_slice(fb, stride, eff_h, (kx as i64) * 16 + 8, (ky as i64) * 16 + 8, 128, 0xFFFFFF, 252);
    }

    let icon_col = if pct >= 30 { 0x0F172A } else { pal.fg_primary };
    match icon {
        CcSliderIcon::Brightness => draw_sun_glyph(fb, stride, eff_h, x + 13, y + h / 2, icon_col),
        CcSliderIcon::Volume => draw_speaker_glyph(fb, stride, eff_h, x + 13, y + h / 2, icon_col, pct > 0),
    }

    let lbl_col = if pct >= 48 { 0x0F172A } else { pal.fg_primary };
    draw_text_mixed(fb, stride, eff_h, x + 26, y + 9, w / 2, label, lbl_col, true);

    let pw = font_aa::text_width(pct_str, false);
    let val_col = if pct >= 88 { 0x0F172A } else { pal.fg_primary };
    draw_text_aa(
        fb,
        stride,
        eff_h,
        x + w.saturating_sub(pw + 10),
        y + 9,
        pw + 4,
        pct_str,
        val_col,
        false,
    );
}

#[allow(clippy::too_many_arguments)]
fn draw_wallpaper_picker_card(
    fb: &mut [u32],
    stride: usize,
    eff_h: usize,
    x: usize,
    y: usize,
    w: usize,
    h: usize,
    pal: &GlassPalette,
) {
    fill_rounded_rect_slice(fb, stride, eff_h, x, y, w, h, 11, pal.card_tint, pal.card_alpha);
    stroke_rounded_rect_slice(fb, stride, eff_h, x, y, w, h, 11, pal.border_col, pal.border_alpha.min(44));
    let active = current_wallpaper();
    draw_text_mixed(
        fb,
        stride,
        eff_h,
        x + 8,
        y + 6,
        w.saturating_sub(14),
        cjk_ime::tr("Wallpaper", "壁纸"),
        pal.fg_muted,
        false,
    );

    let swatches: [(ArmWallpaper, u32, u32); 3] = [
        (ArmWallpaper::Sequoia, 0x1D356A, 0xE88264),
        (ArmWallpaper::Silk, 0x7C3AED, 0xF472B6),
        (ArmWallpaper::Gradient, 0x0EA5E9, 0x34D399),
    ];
    let sw = (w.saturating_sub(28)) / 3;
    let sy = y + 22;
    let sh = 24usize;
    for (i, &(preset, c0, c1)) in swatches.iter().enumerate() {
        let sx = x + 8 + i * (sw + 6);
        fill_rounded_gradient_h_slice(fb, stride, eff_h, sx, sy, sw, sh, 6, c0, c1, 245);
        if preset == active {
            stroke_rounded_rect_slice(fb, stride, eff_h, sx.saturating_sub(1), sy.saturating_sub(1), sw + 2, sh + 2, 7, 0xFFFFFF, 245);
            fill_circle_aa_slice(
                fb,
                stride,
                eff_h,
                ((sx + sw / 2) as i64) * 16 + 8,
                ((sy + sh / 2) as i64) * 16 + 8,
                40,
                0xFFFFFF,
                235,
            );
        } else {
            stroke_rounded_rect_slice(fb, stride, eff_h, sx, sy, sw, sh, 6, pal.border_col, 64);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_theme_picker_card(
    fb: &mut [u32],
    stride: usize,
    eff_h: usize,
    x: usize,
    y: usize,
    w: usize,
    h: usize,
    pal: &GlassPalette,
) {
    fill_rounded_rect_slice(fb, stride, eff_h, x, y, w, h, 11, pal.card_tint, pal.card_alpha);
    stroke_rounded_rect_slice(fb, stride, eff_h, x, y, w, h, 11, pal.border_col, pal.border_alpha.min(44));
    let active = current_glass_theme();
    draw_text_mixed(
        fb,
        stride,
        eff_h,
        x + 8,
        y + 6,
        w.saturating_sub(14),
        cjk_ime::tr("Glass Theme", "玻璃主题"),
        pal.fg_muted,
        false,
    );

    let swatches: [(ArmGlassTheme, u32, u32, &str); 3] = [
        (ArmGlassTheme::Dark, 0x0C1324, 0x1E293B, "D"),
        (ArmGlassTheme::Light, 0xE2E8F0, 0xFFFFFF, "L"),
        (ArmGlassTheme::Vibrant, 0x1D4ED8, 0x38BDF8, "V"),
    ];
    let sw = (w.saturating_sub(28)) / 3;
    let sy = y + 22;
    let sh = 24usize;
    for (i, &(theme, c0, c1, tag)) in swatches.iter().enumerate() {
        let sx = x + 8 + i * (sw + 6);
        fill_rounded_gradient_h_slice(fb, stride, eff_h, sx, sy, sw, sh, 6, c0, c1, 245);
        let fg = if theme == ArmGlassTheme::Light {
            0x0F172A
        } else {
            0xF8FAFC
        };
        let tx = sx + sw.saturating_sub(font_aa::text_width(tag, true)) / 2;
        draw_text_aa(fb, stride, eff_h, tx, sy + 8, sw, tag, fg, true);
        if theme == active {
            stroke_rounded_rect_slice(fb, stride, eff_h, sx.saturating_sub(1), sy.saturating_sub(1), sw + 2, sh + 2, 7, pal.accent_cyan, 250);
        } else {
            stroke_rounded_rect_slice(fb, stride, eff_h, sx, sy, sw, sh, 6, pal.border_col, 64);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_switcher_card(
    fb: &mut [u32],
    stride: usize,
    eff_h: usize,
    x: usize,
    y: usize,
    w: usize,
    h: usize,
    app_idx: usize,
    is_active: bool,
    pal: &GlassPalette,
) {
    if w < 36 || h < 48 {
        return;
    }
    let app = &ARM64_APPS[app_idx % ARM64_APP_COUNT];
    const RAD: usize = 16;

    draw_outer_shadow_slice(
        fb,
        stride,
        eff_h,
        x,
        y,
        w,
        h,
        RAD,
        false,
        if is_active { 14 } else { 8 },
        if is_active { 7 } else { 4 },
        if is_active { 116 } else { 78 },
    );
    draw_glass_panel_slice(
        fb,
        stride,
        eff_h,
        x,
        y,
        w,
        h,
        RAD,
        pal.window_tint,
        if is_active {
            pal.window_alpha
        } else {
            pal.window_alpha.saturating_add(24)
        },
        true,
        if is_active { 74 } else { pal.border_alpha },
    );
    if is_active {
        stroke_rounded_rect_slice(fb, stride, eff_h, x, y, w, h, RAD, app.accent, 148);
    }

    // Card header row with mini squircle app icon + title
    draw_arm_app_icon(fb, stride, eff_h, x + 10, y + 8, 18, app.id);
    draw_text_mixed(
        fb,
        stride,
        eff_h,
        x + 33,
        y + 13,
        w.saturating_sub(48),
        cjk_ime::tr(app.name_en, app.name_zh),
        pal.fg_primary,
        is_active,
    );
    fill_circle_aa_slice(
        fb,
        stride,
        eff_h,
        ((x + w.saturating_sub(12)) as i64) * 16,
        ((y + 16) as i64) * 16,
        44,
        app.accent,
        if is_active { 235 } else { 130 },
    );

    // Stylized live miniature app viewport inside card
    let vx = x + 10;
    let vy = y + 32;
    let vw = w.saturating_sub(20);
    let vh = h.saturating_sub(44);
    if vw < 24 || vh < 24 {
        return;
    }
    fill_rounded_rect_slice(fb, stride, eff_h, vx, vy, vw, vh, 10, pal.card_tint, pal.card_alpha.saturating_add(20));

    // App-themed stylized miniature UI wireframe lines
    fill_rounded_gradient_h_slice(
        fb,
        stride,
        eff_h,
        vx + 8,
        vy + 8,
        vw.saturating_sub(16),
        14,
        5,
        app.accent,
        blend_pixel(app.accent, 0xFFFFFF, 72),
        if is_active { 176 } else { 112 },
    );
    let bar_count = ((vh.saturating_sub(30)) / 14).min(4);
    for b in 0..bar_count {
        let by = vy + 28 + b * 14;
        let bw = (vw.saturating_sub(16) * (88 - b * 14)) / 100;
        fill_rounded_rect_slice(
            fb,
            stride,
            eff_h,
            vx + 8,
            by,
            bw.max(12),
            7,
            3,
            if b == 0 { pal.fg_secondary } else { pal.fg_muted },
            if is_active { 96 } else { 64 },
        );
    }
}

/// Renders one of the 10 ARM64 application icons at arbitrary square size using the v90 G2 engine.
fn draw_arm_app_icon(
    fb: &mut [u32],
    stride: usize,
    eff_h: usize,
    x: usize,
    y: usize,
    size: usize,
    app_id: usize,
) {
    match app_id % ARM64_APP_COUNT {
        0 => ui::draw_arm64_icon_finder(fb, stride, eff_h, x, y, size),
        1 => ui::draw_arm64_icon_terminal(fb, stride, eff_h, x, y, size),
        2 => icons::draw_icon_files(fb, stride, eff_h, x, y, size),
        3 => ui::draw_arm64_icon_monitor(fb, stride, eff_h, x, y, size),
        4 => icons::draw_icon_editor(fb, stride, eff_h, x, y, size),
        5 => ui::draw_arm64_icon_safari(fb, stride, eff_h, x, y, size),
        6 => {
            // Music app G2 squircle: vibrant rose-crimson gradient + note emblem
            ui::fill_g2_squircle_base_slice(fb, stride, eff_h, x, y, size, 0xFB7185, 0xE11D48, 64, 36);
            let cx = ((x + size / 2) as i64) * 16;
            let cy = ((y + size / 2) as i64) * 16;
            fill_circle_aa_slice(fb, stride, eff_h, cx - 32, cy + 44, 34, 0xFFFFFF, 245);
            draw_aa_line_slice(fb, stride, eff_h, cx - 8, cy + 36, cx - 8, cy - 48, 14, 0xFFFFFF, 245);
            draw_aa_line_slice(fb, stride, eff_h, cx - 8, cy - 48, cx + 44, cy - 34, 16, 0xFFFFFF, 245);
        }
        7 => {
            // Calculator app G2 squircle: graphite glass + orange equals pill
            ui::fill_g2_squircle_base_slice(fb, stride, eff_h, x, y, size, 0x334155, 0x0F172A, 62, 40);
            let bx = x + size / 4;
            let by = y + size / 4;
            let bw = (size / 2).max(6);
            fill_rounded_rect_slice(fb, stride, eff_h, bx, by, bw, 3.max(size / 6), 2, 0x94A3B8, 220);
            fill_rounded_rect_slice(fb, stride, eff_h, bx, y + (size * 58) / 100, bw, 3.max(size / 5), 2, 0xF97316, 245);
        }
        8 => ui::draw_arm64_icon_photos(fb, stride, eff_h, x, y, size),
        _ => ui::draw_arm64_icon_settings(fb, stride, eff_h, x, y, size),
    }
}

fn draw_magnifying_glass_icon(fb: &mut [u32], stride: usize, eff_h: usize, cx: usize, cy: usize, color: u32) {
    let cx_q4 = (cx as i64) * 16 + 8;
    let cy_q4 = (cy as i64) * 16 + 8;
    icons::draw_arc_aa_slice(fb, stride, eff_h, cx_q4 - 16, cy_q4 - 16, 72, 0, 360, 14, color, 245);
    draw_aa_line_slice(fb, stride, eff_h, cx_q4 + 34, cy_q4 + 34, cx_q4 + 92, cy_q4 + 92, 16, color, 245);
}

fn draw_bluetooth_glyph(fb: &mut [u32], stride: usize, eff_h: usize, cx: usize, cy: usize, color: u32) {
    let x = (cx as i64) * 16 + 8;
    let y = (cy as i64) * 16 + 8;
    draw_aa_line_slice(fb, stride, eff_h, x, y - 76, x, y + 76, 11, color, 245);
    draw_aa_line_slice(fb, stride, eff_h, x, y - 76, x + 52, y - 36, 11, color, 245);
    draw_aa_line_slice(fb, stride, eff_h, x + 52, y - 36, x - 44, y + 36, 11, color, 245);
    draw_aa_line_slice(fb, stride, eff_h, x - 44, y - 36, x + 52, y + 36, 11, color, 245);
    draw_aa_line_slice(fb, stride, eff_h, x + 52, y + 36, x, y + 76, 11, color, 245);
}

fn draw_sun_glyph(fb: &mut [u32], stride: usize, eff_h: usize, cx: usize, cy: usize, color: u32) {
    let x = (cx as i64) * 16 + 8;
    let y = (cy as i64) * 16 + 8;
    fill_circle_aa_slice(fb, stride, eff_h, x, y, 42, color, 245);
    const RAYS: [(i64, i64); 8] = [
        (0, -1),
        (1, -1),
        (1, 0),
        (1, 1),
        (0, 1),
        (-1, 1),
        (-1, 0),
        (-1, -1),
    ];
    for &(dx, dy) in &RAYS {
        let diag = dx != 0 && dy != 0;
        let r0 = if diag { 46 } else { 62 };
        let r1 = if diag { 66 } else { 88 };
        draw_aa_line_slice(fb, stride, eff_h, x + dx * r0, y + dy * r0, x + dx * r1, y + dy * r1, 10, color, 235);
    }
}

fn draw_crescent_glyph(
    fb: &mut [u32],
    stride: usize,
    eff_h: usize,
    cx: usize,
    cy: usize,
    color: u32,
    cut_bg: u32,
) {
    let x = (cx as i64) * 16 + 8;
    let y = (cy as i64) * 16 + 8;
    fill_circle_aa_slice(fb, stride, eff_h, x - 8, y, 74, color, 245);
    fill_circle_aa_slice(fb, stride, eff_h, x + 36, y - 22, 62, cut_bg, 255);
}

fn draw_speaker_glyph(
    fb: &mut [u32],
    stride: usize,
    eff_h: usize,
    cx: usize,
    cy: usize,
    color: u32,
    active: bool,
) {
    let x = (cx as i64) * 16 + 8;
    let y = (cy as i64) * 16 + 8;
    fill_rounded_rect_slice(fb, stride, eff_h, cx.saturating_sub(5), cy.saturating_sub(2), 4, 5, 1, color, 245);
    draw_aa_line_slice(fb, stride, eff_h, x - 24, y - 24, x + 16, y - 58, 12, color, 245);
    draw_aa_line_slice(fb, stride, eff_h, x - 24, y + 24, x + 16, y + 58, 12, color, 245);
    draw_aa_line_slice(fb, stride, eff_h, x + 16, y - 58, x + 16, y + 58, 12, color, 245);
    if active {
        icons::draw_arc_aa_slice(fb, stride, eff_h, x + 16, y, 48, -42, 42, 10, color, 235);
        icons::draw_arc_aa_slice(fb, stride, eff_h, x + 16, y, 80, -45, 45, 10, color, 185);
    }
}

// ============================================================================
// Wave 2 (`v90.0.0`) End-to-End Self-Test
// ============================================================================

pub fn shell_ux_v75_selftest() -> bool {
    let mut ux = ArmShellUx::new();
    const W: usize = 480;
    const H: usize = 320;

    // 1. Verify ALL multi-touch gesture recognizer paths
    if ux.recognize_gesture(120, 140, 123, 142, 180, W, H) != (ArmTouchGesture::Tap { x: 123, y: 142 }) {
        return false;
    }
    if ux.recognize_gesture(200, 160, 202, 161, 520, W, H) != (ArmTouchGesture::LongPress { x: 202, y: 161 }) {
        return false;
    }
    if ux.recognize_gesture(200, 160, 201, 160, 400, W, H) != ArmTouchGesture::None {
        return false;
    }
    if ux.recognize_gesture(360, 10, 360, 80, 200, W, H) != ArmTouchGesture::SwipeDownControlCenter {
        return false;
    }
    if ux.overlay != ArmOverlayState::ControlCenter {
        return false;
    }
    if ux.recognize_gesture(80, 12, 82, 74, 210, W, H) != ArmTouchGesture::SwipeDownNotifCenter {
        return false;
    }
    if ux.overlay != ArmOverlayState::NotificationCenter {
        return false;
    }
    if ux.recognize_gesture(240, H - 10, 240, H - 90, 180, W, H) != ArmTouchGesture::SwipeUpHome {
        return false;
    }
    if ux.overlay != ArmOverlayState::None {
        return false;
    }
    if ux.recognize_gesture(240, H - 12, 240, H - 96, 420, W, H) != ArmTouchGesture::SwipeUpSwitcher {
        return false;
    }
    if ux.overlay != ArmOverlayState::AppSwitcher {
        return false;
    }
    if ux.recognize_gesture(240, H - 12, 240, H - 96, 420, W, H) != ArmTouchGesture::SwipeUpSwitcher {
        return false;
    }
    if ux.overlay != ArmOverlayState::None {
        return false;
    }
    if ux.recognize_gesture(8, 160, 96, 164, 170, W, H) != ArmTouchGesture::EdgeSwipeBack {
        return false;
    }
    match ux.recognize_pinch((100, 160), (200, 160), (75, 160), (225, 160)) {
        ArmTouchGesture::PinchZoom { delta_pct } if delta_pct == 50 => {}
        _ => return false,
    }
    match ux.recognize_pinch((100, 160), (200, 160), (120, 160), (180, 160)) {
        ArmTouchGesture::PinchZoom { delta_pct } if delta_pct == -40 => {}
        _ => return false,
    }
    if ux.recognize_gesture(240, 160, 312, 162, 160, W, H) != (ArmTouchGesture::SplitViewDrag { ratio_pct: 65 }) {
        return false;
    }
    if ux.recognize_gesture(240, 160, 460, 160, 160, W, H) != (ArmTouchGesture::SplitViewDrag { ratio_pct: 70 }) {
        return false;
    }
    if ux.recognize_gesture(240, 160, 20, 160, 160, W, H) != (ArmTouchGesture::SplitViewDrag { ratio_pct: 30 }) {
        return false;
    }

    // 2. Verify pure-integer recursive-descent Spotlight math evaluator
    if ArmShellUx::eval_spotlight_math("(24+16)*3") != Some(120) {
        return false;
    }
    if ArmShellUx::eval_spotlight_math("2 + 3 * 4 - 1") != Some(13) {
        return false;
    }
    if ArmShellUx::eval_spotlight_math("-(10 + 5) * 2") != Some(-30) {
        return false;
    }
    if ArmShellUx::eval_spotlight_math("0xFF + 1") != Some(256) {
        return false;
    }
    if ArmShellUx::eval_spotlight_math("0x10 * 0x10") != Some(256) {
        return false;
    }
    if ArmShellUx::eval_spotlight_math("17 % 5") != Some(2) {
        return false;
    }
    if ArmShellUx::eval_spotlight_math("100 / 0").is_some() {
        return false;
    }
    if ArmShellUx::eval_spotlight_math("100 % 0").is_some() {
        return false;
    }
    if ArmShellUx::eval_spotlight_math("(24+16").is_some() {
        return false;
    }
    if ArmShellUx::eval_spotlight_math("terminal").is_some() {
        return false;
    }

    // 3. Verify Spotlight search across apps & VFS files + notification lifecycle
    ux.set_spotlight_query("terminal");
    let app_hits = ux.search_spotlight();
    if !app_hits.iter().any(|m| m.kind == SpotlightKind::App(1)) {
        return false;
    }
    ux.set_spotlight_query("/etc/os-release");
    let vfs_hits = ux.search_spotlight();
    if !vfs_hits.iter().any(|m| m.kind == SpotlightKind::VfsFile) {
        return false;
    }
    ux.set_spotlight_query("(24+16)*3");

    ux.push_notification("Wi-Fi", "Connected to WMOS-5G");
    ux.push_notification("System", "ARM64 v90.0.0 ready");
    if ux.notifications.len() != 2 {
        return false;
    }

    // 4. Render all 4 overlays onto offscreen 480x320 Vec<u32> verifying non-zero pixels & clean None close
    let mut fb = vec![0u32; W * H];
    for &ov in &[
        ArmOverlayState::ControlCenter,
        ArmOverlayState::Spotlight,
        ArmOverlayState::NotificationCenter,
        ArmOverlayState::AppSwitcher,
    ] {
        fb.fill(0);
        ux.overlay = ov;
        ux.draw_active_overlay(&mut fb, W, H);
        let nonzero = fb.iter().filter(|&&p| p != 0).count();
        if nonzero < 1024 {
            return false;
        }
    }

    // Verify clean None close draws zero pixels
    ux.close_overlay();
    if ux.overlay != ArmOverlayState::None {
        return false;
    }
    fb.fill(0);
    ux.draw_active_overlay(&mut fb, W, H);
    if fb.iter().any(|&p| p != 0) {
        return false;
    }

    // 5. Verify Night Shift warm amber glaze & display brightness scaling
    let mut patch = vec![0x00C8_C8C8u32; 64];
    ux.night_shift = true;
    ux.apply_night_shift_glaze(&mut patch, 8, 8);
    let p_ns = patch[0];
    let r_ns = (p_ns >> 16) & 0xFF;
    let b_ns = p_ns & 0xFF;
    if r_ns <= b_ns {
        return false;
    }

    let mut br_patch = vec![0x00C8_C8C8u32; 64];
    ux.brightness_pct = 50;
    ux.apply_brightness(&mut br_patch, 8, 8);
    let r_br = (br_patch[0] >> 16) & 0xFF;
    if !(98..=102).contains(&r_br) {
        return false;
    }

    ux.clear_notifications();
    ux.notifications.is_empty()
}
