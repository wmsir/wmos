//! Wave 2 (`v92.0.0`) Native ARM64 Multi-Touch Gestures, Control Center, Spotlight Calculator,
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
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU8, Ordering};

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
// Locked Public Contract Types (`v92.0.0`)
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
    ("/etc/os-release", "WMOS v92.0.0 Release Info"),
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
static AIRDROP_ON: AtomicBool = AtomicBool::new(true);

pub fn active_switcher_app() -> usize {
    (ACTIVE_SWITCHER_APP.load(Ordering::Acquire) as usize) % ARM64_APP_COUNT
}

pub fn set_active_switcher_app(idx: usize) {
    ACTIVE_SWITCHER_APP.store((idx % ARM64_APP_COUNT) as u8, Ordering::Release);
}

pub fn split_view_ratio_pct() -> u8 {
    SPLIT_VIEW_RATIO_PCT.load(Ordering::Acquire).clamp(30, 70)
}

pub fn airdrop_enabled() -> bool {
    AIRDROP_ON.load(Ordering::Acquire)
}

pub fn set_airdrop_enabled(on: bool) {
    AIRDROP_ON.store(on, Ordering::Release);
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
        if in_rect(x, y, ix + iw.saturating_sub(62), py + 6, 62, 18) {
            let next = match cjk_ime::current_locale() {
                ArmLocale::En => ArmLocale::Zh,
                ArmLocale::Zh => ArmLocale::En,
            };
            cjk_ime::set_locale(next);
            return true;
        }

        // 3x2 Connectivity & Mode toggles (Wi-Fi, Bluetooth, AirDrop, Focus, Night Shift, Dark Mode)
        if in_rect(x, y, ix, py + 28, half_w, 28) {
            self.wifi_on = !self.wifi_on;
            return true;
        }
        if in_rect(x, y, rx, py + 28, half_w, 28) {
            self.bt_on = !self.bt_on;
            return true;
        }
        if in_rect(x, y, ix, py + 60, half_w, 28) {
            set_airdrop_enabled(!airdrop_enabled());
            return true;
        }
        if in_rect(x, y, rx, py + 60, half_w, 28) {
            self.focus_dnd = !self.focus_dnd;
            return true;
        }
        if in_rect(x, y, ix, py + 92, half_w, 28) {
            self.night_shift = !self.night_shift;
            return true;
        }
        if in_rect(x, y, rx, py + 92, half_w, 28) {
            let next = if current_glass_theme() == ArmGlassTheme::Light {
                "dark"
            } else {
                "light"
            };
            let _ = ui::set_glass_theme(next);
            return true;
        }

        // Brightness & Volume Sequoia thick capsule pill sliders
        let (br_rect, vol_rect) = control_center_slider_rects(fb_w, fb_h);
        if in_rect(x, y, ix, py + 125, iw, 38) && br_rect.2 > 0 {
            let rel = x.saturating_sub(br_rect.0).min(br_rect.2);
            let pct = ((rel.saturating_mul(100)) / br_rect.2).clamp(10, 100) as u8;
            self.brightness_pct = pct;
            return true;
        }
        if in_rect(x, y, ix, py + 168, iw, 38) && vol_rect.2 > 0 {
            let rel = x.saturating_sub(vol_rect.0).min(vol_rect.2);
            let pct = ((rel.saturating_mul(100)) / vol_rect.2).clamp(0, 100) as u8;
            self.volume_pct = pct;
            return true;
        }

        // Wallpaper 3-swatch picker (left bottom card)
        if in_rect(x, y, ix, py + 211, half_w, 54) && half_w >= 3 {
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
        if in_rect(x, y, rx, py + 211, half_w, 54) && half_w >= 3 {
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
    // Overlay 1: Control Center (Top-Right 256x274 Sequoia Frosted Glass Panel)
    // ------------------------------------------------------------------------

    fn draw_control_center(&self, fb: &mut [u32], stride: usize, eff_h: usize) {
        let pal = active_glass_palette();
        let (px, py, pw, ph) = control_center_rect(stride, eff_h);
        if pw < 120 || ph < 120 {
            return;
        }
        const RAD: usize = 18;

        draw_outer_shadow_slice(fb, stride, eff_h, px, py, pw, ph, RAD, false, 12, 6, 108);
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
            pal.window_alpha.saturating_add(16),
            true,
            pal.border_alpha.max(46),
        );
        // Crisp 1px top specular glass border along the Control Center panel ceiling
        draw_top_specular_rim_slice(
            fb,
            stride,
            eff_h,
            px,
            py,
            pw,
            RAD,
            if pal.is_light { 165 } else { 96 },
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
            py + 10,
            iw.saturating_sub(66),
            title,
            pal.fg_primary,
            true,
        );

        let loc_w = 58usize.min(iw / 2);
        let loc_x = ix + iw.saturating_sub(loc_w);
        let loc_y = py + 7;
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
            if is_zh { 205 } else { pal.pill_bg_alpha.saturating_add(18) },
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

        // 3x2 Sequoia Bento Toggle Tiles: Wi-Fi, Bluetooth, AirDrop, Focus, Night Shift, Dark Mode
        let ad_on = airdrop_enabled();
        let dark_on = !pal.is_light;
        draw_cc_toggle_tile(
            fb,
            stride,
            eff_h,
            ix,
            py + 28,
            half_w,
            28,
            &pal,
            self.wifi_on,
            0x0A84FF,
            SfGlyph::Wifi,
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
            py + 28,
            half_w,
            28,
            &pal,
            self.bt_on,
            0x2563EB,
            SfGlyph::Bluetooth,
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
            py + 60,
            half_w,
            28,
            &pal,
            ad_on,
            0x38BDF8,
            SfGlyph::AirDrop,
            cjk_ime::tr("AirDrop", "隔空投送"),
            if ad_on {
                cjk_ime::tr("Everyone", "所有人")
            } else {
                cjk_ime::tr("Off", "已关闭")
            },
        );
        draw_cc_toggle_tile(
            fb,
            stride,
            eff_h,
            rx,
            py + 60,
            half_w,
            28,
            &pal,
            self.focus_dnd,
            0x8B5CF6,
            SfGlyph::Moon,
            cjk_ime::tr("Focus", "勿扰"),
            if self.focus_dnd {
                cjk_ime::tr("DND On", "已启用")
            } else {
                cjk_ime::tr("Off", "关闭")
            },
        );
        draw_cc_toggle_tile(
            fb,
            stride,
            eff_h,
            ix,
            py + 92,
            half_w,
            28,
            &pal,
            self.night_shift,
            0xFF9500,
            SfGlyph::NightShift,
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
            py + 92,
            half_w,
            28,
            &pal,
            dark_on,
            0x5E5CE6,
            SfGlyph::ContrastHalf,
            cjk_ime::tr("Dark Mode", "深色模式"),
            if dark_on {
                cjk_ime::tr("On", "已开启")
            } else {
                cjk_ime::tr("Light", "浅色")
            },
        );

        // macOS Sequoia Thick Rounded Capsule Pill Sliders (h = 22px, concentric 2px inner margin at 100%)
        let (br_rect, vol_rect) = control_center_slider_rects(stride, eff_h);
        if py + 163 <= py + ph {
            let br_val = format!("{}%", self.brightness_pct.min(100));
            draw_cc_sequoia_slider_card(
                fb,
                stride,
                eff_h,
                ix,
                py + 125,
                iw,
                38,
                br_rect,
                &pal,
                self.brightness_pct.min(100),
                SfGlyph::SunMax,
                false,
                cjk_ime::tr("Display", "亮度"),
                &br_val,
            );
        }

        if py + 206 <= py + ph {
            let vol_pct = self.volume_pct.min(100);
            let vol_val = if vol_pct == 0 {
                String::from("MUTE")
            } else {
                format!("{}%", vol_pct)
            };
            draw_cc_sequoia_slider_card(
                fb,
                stride,
                eff_h,
                ix,
                py + 168,
                iw,
                38,
                vol_rect,
                &pal,
                vol_pct,
                SfGlyph::SpeakerWave,
                vol_pct == 0,
                cjk_ime::tr("Sound", "音量"),
                &vol_val,
            );
        }

        // Bottom 3-Swatch Wallpaper Quick-Picker & 3-Swatch Glass Theme Switcher
        if py + 265 <= py + ph {
            draw_wallpaper_picker_card(fb, stride, eff_h, ix, py + 211, half_w, 54, &pal);
            draw_theme_picker_card(fb, stride, eff_h, rx, py + 211, half_w, 54, &pal);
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

        draw_outer_shadow_slice(fb, stride, eff_h, px, py, pw, ph, RAD, false, 14, 7, 118);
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
            pal.window_alpha.saturating_add(16),
            true,
            pal.border_alpha.max(46),
        );
        // Crisp 1px top specular glass rim on Spotlight modal
        draw_top_specular_rim_slice(
            fb,
            stride,
            eff_h,
            px,
            py,
            pw,
            RAD,
            if pal.is_light { 165 } else { 96 },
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

        // Search input pill with subtle Apple focus rim & crisp SDF magnifying glass
        fill_rounded_rect_slice(
            fb,
            stride,
            eff_h,
            ix,
            py + 10,
            iw,
            32,
            10,
            pal.card_tint,
            pal.card_alpha.saturating_add(20),
        );
        stroke_rounded_rect_slice(
            fb,
            stride,
            eff_h,
            ix.saturating_sub(1),
            py + 9,
            iw + 2,
            34,
            11,
            0x0A84FF,
            92,
        );
        stroke_rounded_rect_slice(
            fb,
            stride,
            eff_h,
            ix,
            py + 10,
            iw,
            32,
            10,
            pal.border_col,
            pal.border_alpha.min(60),
        );

        draw_sf_glyph_slice(
            fb,
            stride,
            eff_h,
            ix + 8,
            py + 19,
            14,
            SfGlyph::MagnifyingGlass,
            if pal.is_light { pal.accent_blue } else { 0xE8EEF6 },
        );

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
                0x0A84FF,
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
                    // Highlighted Instant Calculator Card with Sequoia rounded blue pill (r = 6)
                    fill_rounded_rect_slice(
                        fb,
                        stride,
                        eff_h,
                        ix,
                        cur_y,
                        iw,
                        32,
                        6,
                        0x0A84FF,
                        if pal.is_light { 214 } else { 226 },
                    );
                    draw_top_specular_rim_slice(fb, stride, eff_h, ix, cur_y, iw, 6, 62);
                    stroke_rounded_rect_slice(
                        fb,
                        stride,
                        eff_h,
                        ix,
                        cur_y,
                        iw,
                        32,
                        6,
                        0x93C5FD,
                        108,
                    );
                    // Amber calculator emblem with crisp SDF `=` glyph
                    fill_rounded_rect_slice(
                        fb,
                        stride,
                        eff_h,
                        ix + 7,
                        cur_y + 6,
                        20,
                        20,
                        5,
                        0xFF9F0A,
                        250,
                    );
                    draw_sf_glyph_slice(
                        fb,
                        stride,
                        eff_h,
                        ix + 10,
                        cur_y + 9,
                        14,
                        SfGlyph::MathEquals,
                        0xFFFFFF,
                    );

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
                        0xE0F2FE,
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
                        0xFFFFFF,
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
                        // Sequoia rounded blue pill (r = 6) active-result highlight
                        fill_rounded_rect_slice(
                            fb,
                            stride,
                            eff_h,
                            ix,
                            cur_y,
                            iw,
                            23,
                            6,
                            0x0A84FF,
                            if pal.is_light { 224 } else { 232 },
                        );
                        draw_top_specular_rim_slice(fb, stride, eff_h, ix, cur_y, iw, 6, 54);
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
                        if selected { 0xFFFFFF } else { pal.fg_primary },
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
                            if selected { 0xE0F2FE } else { pal.fg_muted },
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
                        6,
                        if selected { 0xFFFFFF } else { pal.pill_bg },
                        if selected { 48 } else { pal.pill_bg_alpha.saturating_add(14) },
                    );
                    draw_text_mixed(
                        fb,
                        stride,
                        eff_h,
                        tag_x + 6,
                        cur_y + 8,
                        tag_w.saturating_sub(8),
                        tag,
                        if selected { 0xFFFFFF } else { pal.fg_secondary },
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
                        // Sequoia rounded blue pill (r = 6) active-result highlight
                        fill_rounded_rect_slice(
                            fb,
                            stride,
                            eff_h,
                            ix,
                            cur_y,
                            iw,
                            23,
                            6,
                            0x0A84FF,
                            if pal.is_light { 224 } else { 232 },
                        );
                        draw_top_specular_rim_slice(fb, stride, eff_h, ix, cur_y, iw, 6, 54);
                    }
                    // Miniature VFS file badge with crisp SDF glyph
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
                        16,
                        16,
                        4,
                        badge_col,
                        232,
                    );
                    draw_sf_glyph_slice(
                        fb,
                        stride,
                        eff_h,
                        ix + 9,
                        cur_y + 6,
                        12,
                        if is_proc { SfGlyph::CpuChip } else { SfGlyph::Document },
                        0xFFFFFF,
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
                        if selected { 0xFFFFFF } else { pal.fg_primary },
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
                        6,
                        if selected { 0xFFFFFF } else { badge_col },
                        if selected { 48 } else { 54 },
                    );
                    draw_text_aa(
                        fb,
                        stride,
                        eff_h,
                        tag_x + 6,
                        cur_y + 8,
                        tag_w.saturating_sub(8),
                        tag,
                        if selected { 0xFFFFFF } else { badge_col },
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

        // Top translucent header capsule with subtle 1px top specular sheen & SDF Bell glyph
        draw_outer_shadow_slice(fb, stride, eff_h, px, py, pw, 30, 14, false, 8, 4, 84);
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
            pal.window_alpha.saturating_add(12),
            true,
            pal.border_alpha.max(40),
        );
        draw_top_specular_rim_slice(
            fb,
            stride,
            eff_h,
            px,
            py,
            pw,
            14,
            if pal.is_light { 155 } else { 86 },
        );

        draw_sf_glyph_slice(
            fb,
            stride,
            eff_h,
            px + 10,
            py + 9,
            12,
            if self.focus_dnd { SfGlyph::Moon } else { SfGlyph::Bell },
            if self.focus_dnd { pal.accent_purple } else { pal.accent_cyan },
        );

        let hdr_title = cjk_ime::tr("Notification Center", "通知中心");
        draw_text_mixed(
            fb,
            stride,
            eff_h,
            px + 26,
            py + 11,
            pw.saturating_sub(124),
            hdr_title,
            pal.fg_primary,
            true,
        );

        // Live alert count badge next to title
        let title_w = cjk_ime::text_width_mixed(hdr_title, true);
        let cnt_txt = format!("{}", self.notifications.len());
        let badge_w = (font_aa::text_width(&cnt_txt, true) + 10).max(18);
        let badge_x = px + 32 + title_w;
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
                224,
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
                    pal.card_alpha.saturating_add(10),
                    true,
                    pal.border_alpha.max(36),
                );
                draw_top_specular_rim_slice(
                    fb,
                    stride,
                    eff_h,
                    px,
                    cy,
                    pw,
                    RAD,
                    if pal.is_light { 145 } else { 78 },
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

        // Stacked frosted cards (newest first, up to 4 visible) with 1px top specular sheen & SDF glyphs
        let card_h = 46usize;
        let visible = self.notifications.len().min(4);
        let seq = NOTIF_EVENT_SEQ.load(Ordering::Relaxed);
        for slot in 0..visible {
            if cy + card_h > eff_h.saturating_sub(8) {
                break;
            }
            let notif_idx = self.notifications.len() - 1 - slot;
            let (ref title, ref body) = self.notifications[notif_idx];
            draw_outer_shadow_slice(fb, stride, eff_h, px, cy, pw, card_h, 14, false, 9, 4, 88);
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
                pal.card_alpha.saturating_add(16),
                true,
                pal.border_alpha.max(40),
            );
            // Subtle 1px top specular sheen on each notification card
            draw_top_specular_rim_slice(
                fb,
                stride,
                eff_h,
                px,
                cy,
                pw,
                14,
                if pal.is_light { 148 } else { 82 },
            );

            // Categorized alert icon badge on left with crisp pure-integer SDF SF Symbol
            let (accent, glyph) = notification_badge_style(title, &pal);
            fill_rounded_rect_slice(fb, stride, eff_h, px + 10, cy + 10, 26, 26, 7, accent, 236);
            draw_top_specular_rim_slice(fb, stride, eff_h, px + 10, cy + 10, 26, 7, 74);
            stroke_rounded_rect_slice(fb, stride, eff_h, px + 10, cy + 10, 26, 26, 7, 0xFFFFFF, 54);
            draw_sf_glyph_slice(fb, stride, eff_h, px + 15, cy + 15, 16, glyph, 0xFFFFFF);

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
    let ph = 274usize.min(eff_h.saturating_sub(12));
    let px = stride.saturating_sub(pw + 10);
    let py = if eff_h >= ph + 34 { 28 } else { eff_h.saturating_sub(ph) / 2 };
    (px, py, pw, ph)
}

/// Returns `(brightness_pill_rect, volume_pill_rect)` as `(x, y, w, h)` for the two Sequoia
/// `22px` thick rounded capsule sliders inside Control Center.
fn control_center_slider_rects(
    stride: usize,
    eff_h: usize,
) -> ((usize, usize, usize, usize), (usize, usize, usize, usize)) {
    let (px, py, pw, _ph) = control_center_rect(stride, eff_h);
    let ix = px + 10;
    let iw = pw.saturating_sub(20);
    let pill_x = ix + 4;
    let pill_w = iw.saturating_sub(8);
    const PILL_H: usize = 22;
    ((pill_x, py + 138, pill_w, PILL_H), (pill_x, py + 181, pill_w, PILL_H))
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

fn notification_badge_style(title: &str, pal: &GlassPalette) -> (u32, SfGlyph) {
    let lower: String = title.chars().map(|c| c.to_ascii_lowercase()).collect();
    if lower.contains("wi-fi") || lower.contains("net") || lower.contains("airdrop") {
        (0x0A84FF, SfGlyph::Wifi)
    } else if lower.contains("bat") || lower.contains("power") || lower.contains("night") {
        (0xFF9500, SfGlyph::SunMax)
    } else if lower.contains("music") || lower.contains("audio") {
        (0xFA233B, SfGlyph::MusicNote)
    } else if lower.contains("sec") || lower.contains("sha") || lower.contains("warn") {
        (0xEF4444, SfGlyph::LockShield)
    } else if lower.contains("mail") || lower.contains("msg") || lower.contains("chat") {
        (0x30D158, SfGlyph::Envelope)
    } else {
        (pal.accent_blue, SfGlyph::Bell)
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

// ============================================================================
// Pure-Integer Sequoia SDF SF Symbols & Specular Primitives (`v92.0.0`)
// ============================================================================

/// High-contrast inactive SF Symbol ink (`Color::rgb(232, 238, 246)`) on Sequoia dark/light circles.
pub(crate) const SF_INACTIVE_ICON: u32 = 0xE8EEF6;
const SF_ACTIVE_ICON: u32 = 0xFFFFFF;
const CC_INACTIVE_CIRCLE_DARK: u32 = 0x444C5E;
const CC_INACTIVE_CIRCLE_LIGHT: u32 = 0x626C7E;

/// Unified pure-integer analytical SDF SF Symbol catalog shared across ARM64 overlays & apps.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SfGlyph {
    Wifi,
    Bluetooth,
    AirDrop,
    SunMax,
    NightShift,
    Moon,
    ContrastHalf,
    SpeakerWave,
    MagnifyingGlass,
    Padlock,
    ArrowRefresh,
    Globe,
    Bell,
    LockShield,
    MusicNote,
    Envelope,
    CpuChip,
    InfoCircle,
    ChevronLeft,
    ChevronRight,
    MathEquals,
    Document,
}

#[inline]
fn pm_q4(origin: usize, permille: i64, size: usize) -> i64 {
    (origin as i64) * 16 + ((size as i64) * 16 * permille + 500) / 1000
}

#[inline]
fn pm_len_q4(permille: i64, size: usize) -> i64 {
    ((size as i64) * 16 * permille + 500) / 1000
}

#[inline]
fn mul_alpha_u8(a: u8, b: u8) -> u8 {
    (((a as u32) * (b as u32) + 127) / 255) as u8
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

/// Crisp 1px top specular glass rim along `y + 1` inset cleanly inside rounded corner radius `rad`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn draw_top_specular_rim_slice(
    fb: &mut [u32],
    stride: usize,
    eff_h: usize,
    x: usize,
    y: usize,
    w: usize,
    rad: usize,
    alpha: u8,
) {
    if alpha == 0 || w <= rad.saturating_mul(2) + 2 || y + 1 >= eff_h {
        return;
    }
    let sx = x.saturating_add(rad);
    let sw = w.saturating_sub(rad.saturating_mul(2));
    blend_rect_slice(fb, stride, eff_h, sx, y + 1, sw, 1, 0xFFFFFF, alpha);
}

/// Single-pass Q4 analytical SDF circular ring with smooth anti-aliasing.
#[allow(clippy::too_many_arguments)]
pub(crate) fn draw_ring_aa_slice(
    fb: &mut [u32],
    stride: usize,
    eff_h: usize,
    cx_q4: i64,
    cy_q4: i64,
    r_q4: i64,
    half_w_q4: i64,
    color: u32,
    alpha: u8,
) {
    if eff_h == 0 || r_q4 <= 0 || half_w_q4 <= 0 || alpha == 0 {
        return;
    }
    let reach = r_q4 + half_w_q4 + 20;
    let min_x = ((cx_q4 - reach) / 16).max(0) as usize;
    let min_y = ((cy_q4 - reach) / 16).max(0) as usize;
    let max_x = (((cx_q4 + reach + 15) / 16).max(0) as usize).min(stride);
    let max_y = (((cy_q4 + reach + 15) / 16).max(0) as usize).min(eff_h);

    for py in min_y..max_y {
        let dy = (py as i64) * 16 + 8 - cy_q4;
        let dy2 = dy * dy;
        let row = py * stride;
        for px in min_x..max_x {
            let dx = (px as i64) * 16 + 8 - cx_q4;
            let dist = isqrt_u64((dx * dx + dy2) as u64) as i64;
            let cov = icons::sdf_cov_q4((dist - r_q4).abs() - half_w_q4);
            if cov > 0 {
                let eff = mul_alpha_u8(cov, alpha);
                let idx = row + px;
                if idx < fb.len() {
                    fb[idx] = blend_pixel(fb[idx], color, eff);
                }
            }
        }
    }
}

/// Single-pass min-distance Q4 SDF polyline with clean rounded joins (zero vertex over-blend).
#[allow(clippy::too_many_arguments)]
fn draw_polyline_sdf_slice(
    fb: &mut [u32],
    stride: usize,
    eff_h: usize,
    pts: &[(i64, i64)],
    half_w_q4: i64,
    color: u32,
    alpha: u8,
) {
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
    let x1 = (((max_px / 16) + pad + 1).max(0) as usize).min(stride);
    let y1 = (((max_py / 16) + pad + 1).max(0) as usize).min(eff_h);

    for py in y0..y1 {
        let qy = (py as i64) * 16 + 8;
        let row = py * stride;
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
            let cov = icons::sdf_cov_q4(dist - half_w_q4);
            if cov > 0 {
                let eff = mul_alpha_u8(cov, alpha);
                let idx = row + px;
                if idx < fb.len() {
                    fb[idx] = blend_pixel(fb[idx], color, eff);
                }
            }
        }
    }
}

/// Single-pass analytical SDF filled convex quad (clockwise or CCW winding, seam-free).
#[allow(clippy::too_many_arguments)]
fn fill_quad_aa_slice(
    fb: &mut [u32],
    stride: usize,
    eff_h: usize,
    pts: [(i64, i64); 4],
    color: u32,
    alpha: u8,
) {
    if eff_h == 0 || alpha == 0 {
        return;
    }
    let area2 = (pts[1].0 - pts[0].0) * (pts[2].1 - pts[0].1)
        - (pts[1].1 - pts[0].1) * (pts[2].0 - pts[0].0);
    let sign = if area2 >= 0 { 1i64 } else { -1i64 };

    let min_px = pts[0].0.min(pts[1].0).min(pts[2].0).min(pts[3].0);
    let max_px = pts[0].0.max(pts[1].0).max(pts[2].0).max(pts[3].0);
    let min_py = pts[0].1.min(pts[1].1).min(pts[2].1).min(pts[3].1);
    let max_py = pts[0].1.max(pts[1].1).max(pts[2].1).max(pts[3].1);
    let x0 = ((min_px / 16) - 2).max(0) as usize;
    let y0 = ((min_py / 16) - 2).max(0) as usize;
    let x1 = (((max_px / 16) + 3).max(0) as usize).min(stride);
    let y1 = (((max_py / 16) + 3).max(0) as usize).min(eff_h);

    let edges = [
        (pts[0], pts[1]),
        (pts[1], pts[2]),
        (pts[2], pts[3]),
        (pts[3], pts[0]),
    ];

    for py in y0..y1 {
        let qy = (py as i64) * 16 + 8;
        let row = py * stride;
        for px in x0..x1 {
            let qx = (px as i64) * 16 + 8;
            let mut inside = true;
            let mut min_d2 = u64::MAX;
            for &(a, b) in &edges {
                let cross = ((b.0 - a.0) * (qy - a.1) - (b.1 - a.1) * (qx - a.0)) * sign;
                if cross < 0 {
                    inside = false;
                }
                let d2 = point_seg_dist2_q4(qx, qy, a.0, a.1, b.0, b.1);
                if d2 < min_d2 {
                    min_d2 = d2;
                }
            }
            let dist = isqrt_u64(min_d2) as i64;
            let sd = if inside { -dist } else { dist };
            let cov = icons::sdf_cov_q4(sd);
            if cov > 0 {
                let eff = mul_alpha_u8(cov, alpha);
                let idx = row + px;
                if idx < fb.len() {
                    fb[idx] = blend_pixel(fb[idx], color, eff);
                }
            }
        }
    }
}

/// Renders a crisp pure-integer analytical SDF SF Symbol cleanly inside `(x, y, size, size)`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn draw_sf_glyph_slice(
    fb: &mut [u32],
    stride: usize,
    fb_h: usize,
    x: usize,
    y: usize,
    size: usize,
    glyph: SfGlyph,
    color: u32,
) {
    let eff_h = effective_height(fb.len(), stride, fb_h);
    if eff_h == 0 || size < 8 || x >= stride || y >= eff_h {
        return;
    }
    let sz = size.max(10);
    let hw = pm_len_q4(52, sz).clamp(8, 26);
    let thin_hw = pm_len_q4(40, sz).clamp(7, 20);
    let cx = pm_q4(x, 500, sz);
    let cy = pm_q4(y, 500, sz);

    match glyph {
        SfGlyph::Wifi => {
            let oy = pm_q4(y, 790, sz);
            let arc_hw = pm_len_q4(54, sz).clamp(8, 22);
            icons::draw_arc_aa_slice(fb, stride, eff_h, cx, oy, pm_len_q4(560, sz), 226, 314, arc_hw, color, 250);
            icons::draw_arc_aa_slice(fb, stride, eff_h, cx, oy, pm_len_q4(380, sz), 226, 314, arc_hw, color, 250);
            icons::draw_arc_aa_slice(fb, stride, eff_h, cx, oy, pm_len_q4(205, sz), 226, 314, arc_hw, color, 250);
            fill_circle_aa_slice(fb, stride, eff_h, cx, oy, pm_len_q4(72, sz).max(12), color, 255);
        }
        SfGlyph::Bluetooth => {
            let pts: [(i64, i64); 6] = [
                (pm_q4(x, 265, sz), pm_q4(y, 315, sz)),
                (pm_q4(x, 735, sz), pm_q4(y, 685, sz)),
                (cx, pm_q4(y, 885, sz)),
                (cx, pm_q4(y, 115, sz)),
                (pm_q4(x, 735, sz), pm_q4(y, 315, sz)),
                (pm_q4(x, 265, sz), pm_q4(y, 685, sz)),
            ];
            draw_polyline_sdf_slice(fb, stride, eff_h, &pts, hw, color, 252);
        }
        SfGlyph::AirDrop => {
            let acy = pm_q4(y, 520, sz);
            let arc_hw = pm_len_q4(48, sz).clamp(8, 20);
            icons::draw_arc_aa_slice(fb, stride, eff_h, cx, acy, pm_len_q4(400, sz), 130, 410, arc_hw, color, 248);
            icons::draw_arc_aa_slice(fb, stride, eff_h, cx, acy, pm_len_q4(275, sz), 132, 408, arc_hw, color, 248);
            icons::draw_arc_aa_slice(fb, stride, eff_h, cx, acy, pm_len_q4(155, sz), 135, 405, arc_hw, color, 248);
            fill_circle_aa_slice(fb, stride, eff_h, cx, acy, pm_len_q4(58, sz).max(10), color, 255);
            // Bottom receiving triangle cue
            icons::fill_triangle_aa_slice(
                fb,
                stride,
                eff_h,
                cx,
                pm_q4(y, 650, sz),
                pm_q4(x, 345, sz),
                pm_q4(y, 885, sz),
                pm_q4(x, 655, sz),
                pm_q4(y, 885, sz),
                color,
                250,
            );
        }
        SfGlyph::SunMax => {
            // Single-pass analytical SDF hollow circular ring + 8 evenly-spaced short rounded rays
            const DIR8_Q14: [(i64, i64); 8] = [
                (16384, 0),
                (11585, 11585),
                (0, 16384),
                (-11585, 11585),
                (-16384, 0),
                (-11585, -11585),
                (0, -16384),
                (11585, -11585),
            ];
            let core_r = pm_len_q4(184, sz).max(18);
            let ring_hw = pm_len_q4(52, sz).clamp(9, 24);
            let r_in = pm_len_q4(324, sz);
            let r_out = pm_len_q4(426, sz);
            let ray_hw = pm_len_q4(50, sz).clamp(9, 22);
            let mut rays = [((0i64, 0i64), (0i64, 0i64)); 8];
            for (idx, &(ca, sa)) in DIR8_Q14.iter().enumerate() {
                rays[idx] = (
                    (cx + ((r_in * ca + 8192) >> 14), cy + ((r_in * sa + 8192) >> 14)),
                    (cx + ((r_out * ca + 8192) >> 14), cy + ((r_out * sa + 8192) >> 14)),
                );
            }
            let min_x = x.min(stride);
            let max_x = x.saturating_add(sz).min(stride);
            let min_y = y.min(eff_h);
            let max_y = y.saturating_add(sz).min(eff_h);
            for py in min_y..max_y {
                let qy = (py as i64) * 16 + 8;
                let dy = qy - cy;
                let dy2 = dy * dy;
                let row = py * stride;
                for px in min_x..max_x {
                    let qx = (px as i64) * 16 + 8;
                    let dx = qx - cx;
                    let dist_c = isqrt_u64((dx * dx + dy2) as u64) as i64;
                    let mut sd = (dist_c - core_r).abs() - ring_hw;
                    for &((ax, ay), (bx, by)) in &rays {
                        let d_ray = isqrt_u64(point_seg_dist2_q4(qx, qy, ax, ay, bx, by)) as i64 - ray_hw;
                        if d_ray < sd {
                            sd = d_ray;
                        }
                    }
                    let cov = icons::sdf_cov_q4(sd);
                    if cov > 0 {
                        let idx = row + px;
                        if idx < fb.len() {
                            fb[idx] = blend_pixel(fb[idx], color, mul_alpha_u8(cov, 252));
                        }
                    }
                }
            }
        }
        SfGlyph::NightShift => {
            // 8 short radial rays wrapping a single-pass analytical SDF crescent core
            const DIR8_Q14: [(i64, i64); 8] = [
                (16384, 0),
                (11585, 11585),
                (0, 16384),
                (-11585, 11585),
                (-16384, 0),
                (-11585, -11585),
                (0, -16384),
                (11585, -11585),
            ];
            let r_in = pm_len_q4(340, sz);
            let r_out = pm_len_q4(445, sz);
            let ray_hw = pm_len_q4(40, sz).max(7);
            for &(ca, sa) in &DIR8_Q14 {
                icons::draw_capsule_seg_slice(
                    fb,
                    stride,
                    eff_h,
                    cx + ((r_in * ca + 8192) >> 14),
                    cy + ((r_in * sa + 8192) >> 14),
                    cx + ((r_out * ca + 8192) >> 14),
                    cy + ((r_out * sa + 8192) >> 14),
                    ray_hw,
                    color,
                    244,
                );
            }
            let core_r = pm_len_q4(248, sz).max(20);
            draw_ring_aa_slice(fb, stride, eff_h, cx, cy, core_r, pm_len_q4(34, sz).max(6), color, 224);
            let cut_x = cx + pm_len_q4(96, sz);
            let cut_y = cy - pm_len_q4(58, sz);
            let cut_r = pm_len_q4(206, sz).max(16);
            let min_x = x.min(stride);
            let max_x = x.saturating_add(sz).min(stride);
            let min_y = y.min(eff_h);
            let max_y = y.saturating_add(sz).min(eff_h);
            for py in min_y..max_y {
                let qy = (py as i64) * 16 + 8;
                let dy0 = qy - cy;
                let dy1 = qy - cut_y;
                let dy0_sq = dy0 * dy0;
                let dy1_sq = dy1 * dy1;
                let row = py * stride;
                for px in min_x..max_x {
                    let qx = (px as i64) * 16 + 8;
                    let dx0 = qx - cx;
                    let dx1 = qx - cut_x;
                    let d_core = isqrt_u64((dx0 * dx0 + dy0_sq) as u64) as i64 - core_r;
                    let d_cut = isqrt_u64((dx1 * dx1 + dy1_sq) as u64) as i64 - cut_r;
                    let cov = icons::sdf_cov_q4(d_core.max(-d_cut));
                    if cov > 0 {
                        let idx = row + px;
                        if idx < fb.len() {
                            fb[idx] = blend_pixel(fb[idx], color, mul_alpha_u8(cov, 250));
                        }
                    }
                }
            }
        }
        SfGlyph::Moon => {
            // Single-pass analytical SDF boolean crescent (`d_out.max(-d_cut)`), transparent background!
            let mcx = pm_q4(x, 470, sz);
            let mcy = pm_q4(y, 520, sz);
            let r_out = pm_len_q4(405, sz).max(26);
            let cut_x = pm_q4(x, 636, sz);
            let cut_y = pm_q4(y, 358, sz);
            let r_cut = pm_len_q4(356, sz).max(22);
            let min_x = x.min(stride);
            let max_x = x.saturating_add(sz).min(stride);
            let min_y = y.min(eff_h);
            let max_y = y.saturating_add(sz).min(eff_h);
            for py in min_y..max_y {
                let qy = (py as i64) * 16 + 8;
                let dy0 = qy - mcy;
                let dy1 = qy - cut_y;
                let dy0_sq = dy0 * dy0;
                let dy1_sq = dy1 * dy1;
                let row = py * stride;
                for px in min_x..max_x {
                    let qx = (px as i64) * 16 + 8;
                    let dx0 = qx - mcx;
                    let dx1 = qx - cut_x;
                    let d_out = isqrt_u64((dx0 * dx0 + dy0_sq) as u64) as i64 - r_out;
                    let d_cut = isqrt_u64((dx1 * dx1 + dy1_sq) as u64) as i64 - r_cut;
                    let cov = icons::sdf_cov_q4(d_out.max(-d_cut));
                    if cov > 0 {
                        let idx = row + px;
                        if idx < fb.len() {
                            fb[idx] = blend_pixel(fb[idx], color, mul_alpha_u8(cov, 252));
                        }
                    }
                }
            }
        }
        SfGlyph::ContrastHalf => {
            // Apple `circle.righthalf.filled` SDF SF Symbol (Dark Mode / Appearance)
            let rad = pm_len_q4(378, sz).max(22);
            draw_ring_aa_slice(fb, stride, eff_h, cx, cy, rad, hw, color, 250);
            let fill_r = rad.saturating_sub(hw / 3);
            let min_x = (cx / 16).max(0) as usize;
            let max_x = (((cx + fill_r + 20) / 16 + 1).max(0) as usize).min(stride);
            let min_y = ((cy - fill_r - 20) / 16).max(0) as usize;
            let max_y = (((cy + fill_r + 20) / 16 + 1).max(0) as usize).min(eff_h);
            for py in min_y..max_y {
                let dy = (py as i64) * 16 + 8 - cy;
                let dy2 = dy * dy;
                let row = py * stride;
                for px in min_x..max_x {
                    let dx = (px as i64) * 16 + 8 - cx;
                    let d_disc = isqrt_u64((dx * dx + dy2) as u64) as i64 - fill_r;
                    let cov = icons::sdf_cov_q4(d_disc.max(-dx));
                    if cov > 0 {
                        let idx = row + px;
                        if idx < fb.len() {
                            fb[idx] = blend_pixel(fb[idx], color, mul_alpha_u8(cov, 250));
                        }
                    }
                }
            }
        }
        SfGlyph::SpeakerWave => {
            // Flared SDF speaker cabinet + horn cone + 2 concentric rounded-cap sound arcs
            let d_l = pm_q4(x, 125, sz);
            let d_r = pm_q4(x, 285, sz);
            let h_r = pm_q4(x, 475, sz);
            fill_quad_aa_slice(
                fb,
                stride,
                eff_h,
                [
                    (d_l, pm_q4(y, 385, sz)),
                    (d_r, pm_q4(y, 385, sz)),
                    (d_r, pm_q4(y, 615, sz)),
                    (d_l, pm_q4(y, 615, sz)),
                ],
                color,
                250,
            );
            fill_quad_aa_slice(
                fb,
                stride,
                eff_h,
                [
                    (d_r, pm_q4(y, 385, sz)),
                    (h_r, pm_q4(y, 235, sz)),
                    (h_r, pm_q4(y, 765, sz)),
                    (d_r, pm_q4(y, 615, sz)),
                ],
                color,
                252,
            );
            let wave_cx = pm_q4(x, 495, sz);
            icons::draw_arc_aa_slice(fb, stride, eff_h, wave_cx, cy, pm_len_q4(175, sz), -44, 44, hw, color, 246);
            icons::draw_arc_aa_slice(fb, stride, eff_h, wave_cx, cy, pm_len_q4(330, sz), -45, 45, hw, color, 236);
        }
        SfGlyph::MagnifyingGlass => {
            let lcx = pm_q4(x, 420, sz);
            let lcy = pm_q4(y, 420, sz);
            let lr = pm_len_q4(270, sz).max(20);
            draw_ring_aa_slice(fb, stride, eff_h, lcx, lcy, lr, hw, color, 250);
            let diag = (lr * 71) / 100;
            icons::draw_capsule_seg_slice(
                fb,
                stride,
                eff_h,
                lcx + diag,
                lcy + diag,
                pm_q4(x, 865, sz),
                pm_q4(y, 865, sz),
                (hw * 115) / 100,
                color,
                252,
            );
        }
        SfGlyph::Padlock => {
            // Open semicircular U-shackle + vertical legs + single-pass SDF rounded lock body
            let sh_cy = pm_q4(y, 345, sz);
            let sh_r = pm_len_q4(188, sz).max(16);
            let sh_hw = pm_len_q4(56, sz).clamp(8, 24);
            icons::draw_arc_aa_slice(fb, stride, eff_h, cx, sh_cy, sh_r, 180, 360, sh_hw, color, 250);
            let leg_bot = pm_q4(y, 480, sz);
            icons::draw_capsule_seg_slice(fb, stride, eff_h, cx - sh_r, sh_cy, cx - sh_r, leg_bot, sh_hw, color, 250);
            icons::draw_capsule_seg_slice(fb, stride, eff_h, cx + sh_r, sh_cy, cx + sh_r, leg_bot, sh_hw, color, 250);

            let body_cy = pm_q4(y, 685, sz);
            let body_hx = pm_len_q4(320, sz).max(26);
            let body_hy = pm_len_q4(210, sz).max(20);
            let body_r = pm_len_q4(80, sz).max(10);
            let inner_hx = (body_hx - body_r).max(4);
            let inner_hy = (body_hy - body_r).max(4);
            let min_x = x.min(stride);
            let max_x = x.saturating_add(sz).min(stride);
            let min_y = ((body_cy - body_hy - 16) / 16).max(0) as usize;
            let max_y = (((body_cy + body_hy + 16) / 16 + 1).max(0) as usize).min(eff_h);
            for py in min_y..max_y {
                let qy = (py as i64) * 16 + 8;
                let bdy = (qy - body_cy).abs() - inner_hy;
                let row = py * stride;
                for px in min_x..max_x {
                    let qx = (px as i64) * 16 + 8;
                    let bdx = (qx - cx).abs() - inner_hx;
                    let d_body = if bdx > 0 && bdy > 0 {
                        isqrt_u64((bdx * bdx + bdy * bdy) as u64) as i64 - body_r
                    } else {
                        bdx.max(bdy) - body_r
                    };
                    let cov = icons::sdf_cov_q4(d_body);
                    if cov > 0 {
                        let idx = row + px;
                        if idx < fb.len() {
                            fb[idx] = blend_pixel(fb[idx], color, mul_alpha_u8(cov, 252));
                        }
                    }
                }
            }
        }
        SfGlyph::ArrowRefresh => {
            // Crisp 270-deg clockwise circular arc + sharp filled triangular arrowhead
            let acx = pm_q4(x, 470, sz);
            let acy = pm_q4(y, 520, sz);
            let r_arc = pm_len_q4(325, sz).max(20);
            let arc_hw = pm_len_q4(58, sz).clamp(9, 26);
            icons::draw_arc_aa_slice(fb, stride, eff_h, acx, acy, r_arc, 44, 312, arc_hw, color, 252);
            icons::fill_triangle_aa_slice(
                fb,
                stride,
                eff_h,
                pm_q4(x, 885, sz),
                pm_q4(y, 515, sz),
                pm_q4(x, 890, sz),
                pm_q4(y, 165, sz),
                pm_q4(x, 560, sz),
                pm_q4(y, 440, sz),
                color,
                255,
            );
        }
        SfGlyph::Globe => {
            // Circular SDF ring + equator + gradient-normalized elliptical longitude meridian
            let r = pm_len_q4(390, sz).max(22);
            let ring_hw = pm_len_q4(50, sz).clamp(8, 24);
            let mer_hw = pm_len_q4(38, sz).clamp(7, 20);
            draw_ring_aa_slice(fb, stride, eff_h, cx, cy, r, ring_hw, color, 250);
            icons::draw_capsule_seg_slice(
                fb,
                stride,
                eff_h,
                cx - r + ring_hw / 2,
                cy,
                cx + r - ring_hw / 2,
                cy,
                mer_hw,
                color,
                235,
            );
            let m_rx = pm_len_q4(192, sz).max(16);
            let m_ry = r.max(20);
            let inv_rx = 65_536i64 / m_rx;
            let inv_ry = 65_536i64 / m_ry;
            let reach_x = m_rx + mer_hw + 16;
            let reach_y = m_ry + mer_hw + 16;
            let min_x = ((cx - reach_x) / 16).max(0) as usize;
            let max_x = (((cx + reach_x) / 16 + 1).max(0) as usize).min(stride);
            let min_y = ((cy - reach_y) / 16).max(0) as usize;
            let max_y = (((cy + reach_y) / 16 + 1).max(0) as usize).min(eff_h);
            for py in min_y..max_y {
                let dy = (py as i64) * 16 + 8 - cy;
                let ey = (dy * 4096) / m_ry;
                let ey2 = ey * ey;
                let gy = (ey * inv_ry) >> 12;
                let gy2 = gy * gy;
                let row = py * stride;
                for px in min_x..max_x {
                    let dx = (px as i64) * 16 + 8 - cx;
                    let ex = (dx * 4096) / m_rx;
                    let nr = isqrt_u64((ex * ex + ey2) as u64) as i64;
                    let gx = (ex * inv_rx) >> 12;
                    let grad_q12 = isqrt_u64((gx * gx + gy2) as u64).max(1) as i64;
                    let d_ell = if nr <= 16 {
                        -m_rx
                    } else {
                        ((nr - 4096) * 16) / grad_q12
                    };
                    let cov = icons::sdf_cov_q4(d_ell.abs() - mer_hw);
                    if cov > 0 {
                        let idx = row + px;
                        if idx < fb.len() {
                            fb[idx] = blend_pixel(fb[idx], color, mul_alpha_u8(cov, 238));
                        }
                    }
                }
            }
        }
        SfGlyph::Bell => {
            let bell_hw = pm_len_q4(54, sz).clamp(8, 24);
            let dome_r = pm_len_q4(212, sz).max(16);
            let dome_y = pm_q4(y, 400, sz);
            let brim_y = pm_q4(y, 712, sz);
            fill_circle_aa_slice(fb, stride, eff_h, cx, dome_y + pm_len_q4(38, sz), (dome_r * 90) / 100, color, 72);
            fill_quad_aa_slice(
                fb,
                stride,
                eff_h,
                [
                    (cx - dome_r, dome_y + pm_len_q4(16, sz)),
                    (cx + dome_r, dome_y + pm_len_q4(16, sz)),
                    (pm_q4(x, 810, sz), brim_y),
                    (pm_q4(x, 190, sz), brim_y),
                ],
                color,
                72,
            );
            fill_circle_aa_slice(fb, stride, eff_h, cx, pm_q4(y, 158, sz), bell_hw, color, 250);
            icons::draw_arc_aa_slice(fb, stride, eff_h, cx, dome_y, dome_r, 180, 360, bell_hw, color, 252);
            icons::draw_quad_bezier_slice(
                fb,
                stride,
                eff_h,
                cx - dome_r,
                dome_y,
                pm_q4(x, 268, sz),
                pm_q4(y, 608, sz),
                pm_q4(x, 174, sz),
                brim_y,
                bell_hw,
                color,
                252,
            );
            icons::draw_quad_bezier_slice(
                fb,
                stride,
                eff_h,
                cx + dome_r,
                dome_y,
                pm_q4(x, 732, sz),
                pm_q4(y, 608, sz),
                pm_q4(x, 826, sz),
                brim_y,
                bell_hw,
                color,
                252,
            );
            icons::draw_capsule_seg_slice(fb, stride, eff_h, pm_q4(x, 168, sz), brim_y, pm_q4(x, 832, sz), brim_y, bell_hw, color, 254);
            fill_circle_aa_slice(fb, stride, eff_h, cx, pm_q4(y, 845, sz), pm_len_q4(74, sz).max(11), color, 252);
        }
        SfGlyph::LockShield => {
            let top = (cx, pm_q4(y, 130, sz));
            let tl = (pm_q4(x, 200, sz), pm_q4(y, 255, sz));
            let tr = (pm_q4(x, 800, sz), pm_q4(y, 255, sz));
            let ml = (pm_q4(x, 200, sz), pm_q4(y, 505, sz));
            let mr = (pm_q4(x, 800, sz), pm_q4(y, 505, sz));
            let bot = (cx, pm_q4(y, 880, sz));
            icons::draw_capsule_seg_slice(fb, stride, eff_h, top.0, top.1, tl.0, tl.1, hw, color, 248);
            icons::draw_capsule_seg_slice(fb, stride, eff_h, top.0, top.1, tr.0, tr.1, hw, color, 248);
            icons::draw_capsule_seg_slice(fb, stride, eff_h, tl.0, tl.1, ml.0, ml.1, hw, color, 248);
            icons::draw_capsule_seg_slice(fb, stride, eff_h, tr.0, tr.1, mr.0, mr.1, hw, color, 248);
            icons::draw_quad_bezier_slice(fb, stride, eff_h, ml.0, ml.1, pm_q4(x, 220, sz), pm_q4(y, 735, sz), bot.0, bot.1, hw, color, 248);
            icons::draw_quad_bezier_slice(fb, stride, eff_h, mr.0, mr.1, pm_q4(x, 780, sz), pm_q4(y, 735, sz), bot.0, bot.1, hw, color, 248);
            let sh_r = pm_len_q4(84, sz).max(10);
            let sh_y = pm_q4(y, 445, sz);
            icons::draw_arc_aa_slice(fb, stride, eff_h, cx, sh_y, sh_r, 180, 360, thin_hw, color, 245);
            let lb_x = x + (sz * 37) / 100;
            let lb_y = y + (sz * 49) / 100;
            let lb_w = ((sz * 26) / 100).max(4);
            let lb_h = ((sz * 20) / 100).max(3);
            fill_rounded_rect_slice(fb, stride, eff_h, lb_x, lb_y, lb_w, lb_h, 1, color, 248);
        }
        SfGlyph::MusicNote => {
            let x1 = pm_q4(x, 355, sz);
            let x2 = pm_q4(x, 715, sz);
            let yt1 = pm_q4(y, 260, sz);
            let yt2 = pm_q4(y, 185, sz);
            let yb1 = pm_q4(y, 715, sz);
            let yb2 = pm_q4(y, 645, sz);
            icons::draw_capsule_seg_slice(fb, stride, eff_h, x1, yt1, x2, yt2, hw + 2, color, 250);
            icons::draw_capsule_seg_slice(fb, stride, eff_h, x1, yt1, x1, yb1, hw, color, 250);
            icons::draw_capsule_seg_slice(fb, stride, eff_h, x2, yt2, x2, yb2, hw, color, 250);
            let nr = pm_len_q4(115, sz).max(14);
            fill_circle_aa_slice(fb, stride, eff_h, x1 - nr / 2, yb1, nr, color, 255);
            fill_circle_aa_slice(fb, stride, eff_h, x2 - nr / 2, yb2, nr, color, 255);
        }
        SfGlyph::Envelope => {
            let bx = x + (sz * 12) / 100;
            let by = y + (sz * 24) / 100;
            let bw = sz.saturating_sub((sz * 24) / 100).max(6);
            let bh = ((sz * 52) / 100).max(5);
            stroke_rounded_rect_slice(fb, stride, eff_h, bx, by, bw, bh, 2, color, 250);
            let flap: [(i64, i64); 3] = [
                (pm_q4(x, 165, sz), pm_q4(y, 315, sz)),
                (cx, pm_q4(y, 565, sz)),
                (pm_q4(x, 835, sz), pm_q4(y, 315, sz)),
            ];
            draw_polyline_sdf_slice(fb, stride, eff_h, &flap, thin_hw, color, 248);
        }
        SfGlyph::CpuChip => {
            let ox = x + (sz * 24) / 100;
            let oy = y + (sz * 24) / 100;
            let os = sz.saturating_sub((sz * 48) / 100).max(5);
            stroke_rounded_rect_slice(fb, stride, eff_h, ox, oy, os, os, 2, color, 250);
            let ix0 = x + (sz * 38) / 100;
            let iy0 = y + (sz * 38) / 100;
            let isz = sz.saturating_sub((sz * 76) / 100).max(3);
            fill_rounded_rect_slice(fb, stride, eff_h, ix0, iy0, isz, isz, 1, color, 160);
            for &pos in &[360i64, 640] {
                let px_q = pm_q4(x, pos, sz);
                let py_q = pm_q4(y, pos, sz);
                icons::draw_capsule_seg_slice(fb, stride, eff_h, px_q, pm_q4(y, 110, sz), px_q, pm_q4(y, 235, sz), thin_hw, color, 242);
                icons::draw_capsule_seg_slice(fb, stride, eff_h, px_q, pm_q4(y, 765, sz), px_q, pm_q4(y, 890, sz), thin_hw, color, 242);
                icons::draw_capsule_seg_slice(fb, stride, eff_h, pm_q4(x, 110, sz), py_q, pm_q4(x, 235, sz), py_q, thin_hw, color, 242);
                icons::draw_capsule_seg_slice(fb, stride, eff_h, pm_q4(x, 765, sz), py_q, pm_q4(x, 890, sz), py_q, thin_hw, color, 242);
            }
        }
        SfGlyph::InfoCircle => {
            draw_ring_aa_slice(fb, stride, eff_h, cx, cy, pm_len_q4(385, sz).max(20), hw, color, 248);
            fill_circle_aa_slice(fb, stride, eff_h, cx, pm_q4(y, 325, sz), pm_len_q4(60, sz).max(10), color, 255);
            icons::draw_capsule_seg_slice(fb, stride, eff_h, cx, pm_q4(y, 465, sz), cx, pm_q4(y, 705, sz), hw, color, 252);
        }
        SfGlyph::ChevronLeft => {
            let pts: [(i64, i64); 3] = [
                (pm_q4(x, 640, sz), pm_q4(y, 210, sz)),
                (pm_q4(x, 340, sz), cy),
                (pm_q4(x, 640, sz), pm_q4(y, 790, sz)),
            ];
            draw_polyline_sdf_slice(fb, stride, eff_h, &pts, hw, color, 250);
        }
        SfGlyph::ChevronRight => {
            let pts: [(i64, i64); 3] = [
                (pm_q4(x, 360, sz), pm_q4(y, 210, sz)),
                (pm_q4(x, 660, sz), cy),
                (pm_q4(x, 360, sz), pm_q4(y, 790, sz)),
            ];
            draw_polyline_sdf_slice(fb, stride, eff_h, &pts, hw, color, 250);
        }
        SfGlyph::MathEquals => {
            let lx = pm_q4(x, 220, sz);
            let rx = pm_q4(x, 780, sz);
            icons::draw_capsule_seg_slice(fb, stride, eff_h, lx, pm_q4(y, 365, sz), rx, pm_q4(y, 365, sz), hw, color, 252);
            icons::draw_capsule_seg_slice(fb, stride, eff_h, lx, pm_q4(y, 635, sz), rx, pm_q4(y, 635, sz), hw, color, 252);
        }
        SfGlyph::Document => {
            let bx = x + (sz * 20) / 100;
            let by = y + (sz * 12) / 100;
            let bw = sz.saturating_sub((sz * 40) / 100).max(5);
            let bh = sz.saturating_sub((sz * 24) / 100).max(6);
            stroke_rounded_rect_slice(fb, stride, eff_h, bx, by, bw, bh, 2, color, 248);
            icons::draw_capsule_seg_slice(fb, stride, eff_h, pm_q4(x, 340, sz), pm_q4(y, 400, sz), pm_q4(x, 660, sz), pm_q4(y, 400, sz), thin_hw, color, 236);
            icons::draw_capsule_seg_slice(fb, stride, eff_h, pm_q4(x, 340, sz), pm_q4(y, 590, sz), pm_q4(x, 600, sz), pm_q4(y, 590, sz), thin_hw, color, 236);
        }
    }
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
    glyph: SfGlyph,
    title: &str,
    subtitle: &str,
) {
    fill_rounded_rect_slice(fb, stride, eff_h, x, y, w, h, 10, pal.card_tint, pal.card_alpha.saturating_add(12));
    draw_top_specular_rim_slice(fb, stride, eff_h, x, y, w, 10, if pal.is_light { 128 } else { 54 });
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
        if active { 136 } else { pal.border_alpha.min(48) },
    );

    // High-contrast circular Apple SF badge (WHITE active on accent circle / 0xE8EEF6 inactive)
    let bcx = x + 15;
    let bcy = y + h / 2;
    let badge_bg = if active {
        accent
    } else if pal.is_light {
        CC_INACTIVE_CIRCLE_LIGHT
    } else {
        CC_INACTIVE_CIRCLE_DARK
    };
    let bcx_q4 = (bcx as i64) * 16 + 8;
    let bcy_q4 = (bcy as i64) * 16 + 8;
    fill_circle_aa_slice(fb, stride, eff_h, bcx_q4, bcy_q4, 152, badge_bg, 248);
    draw_ring_aa_slice(fb, stride, eff_h, bcx_q4, bcy_q4, 148, 8, 0xFFFFFF, if active { 72 } else { 54 });

    let fg_icon = if active { SF_ACTIVE_ICON } else { SF_INACTIVE_ICON };
    draw_sf_glyph_slice(
        fb,
        stride,
        eff_h,
        bcx.saturating_sub(6),
        bcy.saturating_sub(6),
        12,
        glyph,
        fg_icon,
    );

    let tx = x + 29;
    let max_tw = w.saturating_sub(33);
    draw_text_mixed(fb, stride, eff_h, tx, y + 4, max_tw, title, pal.fg_primary, true);
    draw_text_mixed(
        fb,
        stride,
        eff_h,
        tx,
        y + 16,
        max_tw,
        subtitle,
        if active { accent } else { pal.fg_muted },
        false,
    );
}

/// Renders a macOS Sequoia thick rounded capsule pill slider (`h = 20..22px`) inside its frosted
/// Bento card, with a concentric `2px` inner margin at `100%` (`inner_r = r - 2`), bright white
/// capsule fill bar, subtle right-edge tactile circular cap rim, and embedded SDF SF Symbol
/// (`SunMax` / `SpeakerWave`) neatly inside the left end of the pill.
#[allow(clippy::too_many_arguments)]
fn draw_cc_sequoia_slider_card(
    fb: &mut [u32],
    stride: usize,
    eff_h: usize,
    card_x: usize,
    card_y: usize,
    card_w: usize,
    card_h: usize,
    pill_rect: (usize, usize, usize, usize),
    pal: &GlassPalette,
    pct: u8,
    icon_glyph: SfGlyph,
    muted: bool,
    label: &str,
    pct_str: &str,
) {
    // Frosted Bento card container with 1px top specular glass rim
    fill_rounded_rect_slice(
        fb,
        stride,
        eff_h,
        card_x,
        card_y,
        card_w,
        card_h,
        10,
        pal.card_tint,
        pal.card_alpha.saturating_add(14),
    );
    draw_top_specular_rim_slice(
        fb,
        stride,
        eff_h,
        card_x,
        card_y,
        card_w,
        10,
        if pal.is_light { 128 } else { 54 },
    );
    stroke_rounded_rect_slice(
        fb,
        stride,
        eff_h,
        card_x,
        card_y,
        card_w,
        card_h,
        10,
        pal.border_col,
        pal.border_alpha.min(48),
    );

    // Compact card header label & right-aligned percentage
    draw_text_mixed(
        fb,
        stride,
        eff_h,
        card_x + 8,
        card_y + 3,
        card_w / 2,
        label,
        pal.fg_secondary,
        true,
    );
    let pw = font_aa::text_width(pct_str, false);
    draw_text_aa(
        fb,
        stride,
        eff_h,
        card_x + card_w.saturating_sub(pw + 8),
        card_y + 3,
        pw + 4,
        pct_str,
        pal.fg_muted,
        false,
    );

    // Thick macOS Sequoia rounded capsule pill trough (h = 22px, r = 11px)
    let (x, y, w, h) = pill_rect;
    if w < h || h < 18 {
        return;
    }
    let rad = h / 2;
    let trough_col = if pal.is_light { 0x687080 } else { 0x0C101A };
    let trough_alpha = if pal.is_light { 102u8 } else { 156u8 };
    fill_rounded_rect_slice(fb, stride, eff_h, x, y, w, h, rad, trough_col, trough_alpha);
    stroke_rounded_rect_slice(
        fb,
        stride,
        eff_h,
        x,
        y,
        w,
        h,
        rad,
        if pal.is_light { 0x000000 } else { 0xFFFFFF },
        if pal.is_light { 38 } else { 52 },
    );

    // Concentric 2px inner margin at 100% (`inner_x = x + 2`, `inner_h = h - 4`, `inner_r = rad - 2`)
    const INSET: usize = 2;
    let eff_pct = if muted { 0u8 } else { pct.min(100) };
    let has_white_pill = eff_pct >= 5;
    let inner_x = x + INSET;
    let inner_y = y + INSET;
    let inner_w = w.saturating_sub(INSET * 2);
    let inner_h = h.saturating_sub(INSET * 2);
    let inner_r = inner_h / 2;
    if has_white_pill && inner_w >= inner_h && inner_r >= 4 {
        let min_fill = (inner_h + 4).min(inner_w);
        let raw_fill = (inner_w.saturating_mul(eff_pct as usize)) / 100;
        let fill_w = raw_fill.max(min_fill).min(inner_w);
        fill_rounded_rect_slice(
            fb,
            stride,
            eff_h,
            inner_x,
            inner_y,
            fill_w,
            inner_h,
            inner_r,
            0xFCFDFF,
            252,
        );
        // Subtle tactile circular thumb cap ring strictly concentric inside the 2px margin
        let cap_cx_q4 = ((inner_x + fill_w.saturating_sub(inner_r)) as i64) * 16;
        let cap_cy_q4 = ((inner_y + inner_r) as i64) * 16;
        draw_ring_aa_slice(
            fb,
            stride,
            eff_h,
            cap_cx_q4,
            cap_cy_q4,
            ((inner_r as i64) * 16).saturating_sub(24),
            7,
            0x788092,
            52,
        );
    }

    // Embedded pure-integer SDF SF Symbol (SunMax / SpeakerWave) cleanly inside left end of pill
    let icon_sz = 14usize;
    let icon_x = x + 6;
    let icon_y = y + h.saturating_sub(icon_sz) / 2;
    let icon_col = if has_white_pill { 0x2A303C } else { 0xFFFFFF };
    draw_sf_glyph_slice(fb, stride, eff_h, icon_x, icon_y, icon_sz, icon_glyph, icon_col);
    if muted {
        let x0 = ((icon_x + 2) as i64) * 16 + 8;
        let y0 = ((icon_y + 2) as i64) * 16 + 8;
        let x1 = ((icon_x + icon_sz - 2) as i64) * 16 + 8;
        let y1 = ((icon_y + icon_sz - 2) as i64) * 16 + 8;
        icons::draw_capsule_seg_slice(fb, stride, eff_h, x0, y0, x1, y1, 11, 0xFF453A, 246);
    }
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

#[inline]
fn overlay_pixel_luma(px: u32) -> u32 {
    let r = (px >> 16) & 0xFF;
    let g = (px >> 8) & 0xFF;
    let b = px & 0xFF;
    (r * 77 + g * 150 + b * 29) >> 8
}

fn measure_overlay_region(
    fb: &[u32],
    stride: usize,
    x: usize,
    y: usize,
    w: usize,
    h: usize,
) -> (u64, usize, u32, u32) {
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
            let l = overlay_pixel_luma(c);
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
    (hash, distinct, min_l, max_l)
}

/// Deterministic `v92.0.0` Self-Test for Native ARM64 Sequoia Overlays:
/// renders Control Center (at 100% brightness & 100% volume verifying `2px` concentric inner
/// capsule slider margin, `22px` height, embedded SDF Sun/SpeakerWave AA glyphs, and `1px` top
/// specular border), Spotlight (SDF magnifying glass & Sequoia `r=6` blue active pill),
/// Notification Center (`1px` specular sheen & SDF app/status glyphs), and App Switcher onto
/// an offscreen scratch slice, asserting non-zero distinct AA rendering and zero panics.
pub fn arm64_overlays_v91_selftest() -> bool {
    const W: usize = 420;
    const H: usize = 320;
    const BG: u32 = 0x0012_1C30;

    let saved_theme = current_glass_theme().as_str();
    let saved_airdrop = airdrop_enabled();
    let saved_switcher = active_switcher_app();
    let _ = ui::set_glass_theme("dark");
    set_airdrop_enabled(true);

    let mut fb = vec![BG; W * H];
    let mut ux = ArmShellUx::new();
    ux.brightness_pct = 100;
    ux.volume_pct = 100;
    ux.wifi_on = true;
    ux.bt_on = false;
    ux.night_shift = true;
    ux.focus_dnd = false;

    // 1. Control Center at 100% brightness & 100% volume
    ux.overlay = ArmOverlayState::ControlCenter;
    ux.draw_active_overlay(&mut fb, W, H);
    let (cc_hash, cc_dist, cc_min, cc_max) = measure_overlay_region(&fb, W, 0, 0, W, H);
    if cc_dist < 20 || cc_max.saturating_sub(cc_min) < 140 {
        let _ = ui::set_glass_theme(saved_theme);
        set_airdrop_enabled(saved_airdrop);
        set_active_switcher_app(saved_switcher);
        return false;
    }

    // Verify 1px top specular border on Control Center panel
    let (ccx, ccy, ccw, _cch) = control_center_rect(W, H);
    let top_spec_luma = overlay_pixel_luma(fb[(ccy + 1) * W + (ccx + ccw / 2)]);
    if top_spec_luma <= overlay_pixel_luma(BG) + 20 {
        let _ = ui::set_glass_theme(saved_theme);
        set_airdrop_enabled(saved_airdrop);
        set_active_switcher_app(saved_switcher);
        return false;
    }

    // Verify BOTH Brightness & Volume thick capsule pill sliders (`h = 20..=22`, concentric `2px` margin at 100%)
    let (br_rect, vol_rect) = control_center_slider_rects(W, H);
    for &(sx, sy, sw, sh) in &[br_rect, vol_rect] {
        if !(20..=22).contains(&sh) || sw < 80 {
            let _ = ui::set_glass_theme(saved_theme);
            set_airdrop_enabled(saved_airdrop);
            set_active_switcher_app(saved_switcher);
            return false;
        }
        // Check 2px concentric outer trough margin on top, bottom, left, and right at 100%
        let margin_pts = [
            (sx + sw / 2, sy),
            (sx + sw / 2, sy + 1),
            (sx + sw / 2, sy + sh - 1),
            (sx + sw / 2, sy + sh - 2),
            (sx, sy + sh / 2),
            (sx + 1, sy + sh / 2),
            (sx + sw - 1, sy + sh / 2),
            (sx + sw - 2, sy + sh / 2),
        ];
        let interior_luma = overlay_pixel_luma(fb[(sy + sh / 2) * W + (sx + sw / 2)]);
        let right_inner_luma = overlay_pixel_luma(fb[(sy + sh / 2) * W + (sx + sw - 5)]);
        if interior_luma < 200 || right_inner_luma < 190 {
            let _ = ui::set_glass_theme(saved_theme);
            set_airdrop_enabled(saved_airdrop);
            set_active_switcher_app(saved_switcher);
            return false;
        }
        for &(mx, my) in &margin_pts {
            let ml = overlay_pixel_luma(fb[my * W + mx]);
            if ml >= interior_luma.saturating_sub(70) {
                let _ = ui::set_glass_theme(saved_theme);
                set_airdrop_enabled(saved_airdrop);
                set_active_switcher_app(saved_switcher);
                return false;
            }
        }
        // Verify embedded SDF Sun / SpeakerWave AA contrast inside the left end of the pill
        let (_, ic_dist, ic_min, ic_max) =
            measure_overlay_region(&fb, W, sx + 5, sy + 3, 16, sh.saturating_sub(6));
        if ic_dist < 4 || ic_min >= 140 || ic_max < 200 {
            let _ = ui::set_glass_theme(saved_theme);
            set_airdrop_enabled(saved_airdrop);
            set_active_switcher_app(saved_switcher);
            return false;
        }
    }

    // Verify 0% muted volume renders distinct frame from 100%
    fb.fill(BG);
    ux.volume_pct = 0;
    ux.draw_active_overlay(&mut fb, W, H);
    let (cc_muted_hash, _, _, _) = measure_overlay_region(&fb, W, 0, 0, W, H);
    if cc_muted_hash == cc_hash {
        let _ = ui::set_glass_theme(saved_theme);
        set_airdrop_enabled(saved_airdrop);
        set_active_switcher_app(saved_switcher);
        return false;
    }

    // 2. Spotlight (App search with Sequoia rounded blue r=6 highlight + instant math delta)
    fb.fill(BG);
    ux.set_spotlight_query("terminal");
    ux.overlay = ArmOverlayState::Spotlight;
    ux.draw_active_overlay(&mut fb, W, H);
    let (sp_hash, sp_dist, sp_min, sp_max) = measure_overlay_region(&fb, W, 0, 0, W, H);
    let (spx, spy, spw, _sph) = spotlight_rect(W, H);
    // Sample inside row 0 Sequoia rounded blue pill (r = 6) above the text baseline
    let hl_px = fb[(spy + 55) * W + (spx + spw / 2)];
    let hl_r = (hl_px >> 16) & 0xFF;
    let hl_b = hl_px & 0xFF;
    if sp_dist < 16 || sp_max.saturating_sub(sp_min) < 120 || hl_b <= hl_r + 30 {
        let _ = ui::set_glass_theme(saved_theme);
        set_airdrop_enabled(saved_airdrop);
        set_active_switcher_app(saved_switcher);
        return false;
    }

    fb.fill(BG);
    ux.set_spotlight_query("(12+8)*4");
    ux.draw_active_overlay(&mut fb, W, H);
    let (sp_math_hash, _, _, _) = measure_overlay_region(&fb, W, 0, 0, W, H);
    if sp_math_hash == sp_hash {
        let _ = ui::set_glass_theme(saved_theme);
        set_airdrop_enabled(saved_airdrop);
        set_active_switcher_app(saved_switcher);
        return false;
    }

    // 3. Notification Center (3 diverse SDF app/status glyphs + 1px specular sheen)
    fb.fill(BG);
    ux.clear_notifications();
    ux.push_notification("Wi-Fi", "Connected to WMOS-5G");
    ux.push_notification("Security", "ARM64 SHA-256 verified");
    ux.push_notification("Music", "Now Playing Studio Mix");
    ux.overlay = ArmOverlayState::NotificationCenter;
    ux.draw_active_overlay(&mut fb, W, H);
    let (nc_hash, nc_dist, nc_min, nc_max) = measure_overlay_region(&fb, W, 0, 0, W, H);
    if nc_dist < 16 || nc_max.saturating_sub(nc_min) < 120 {
        let _ = ui::set_glass_theme(saved_theme);
        set_airdrop_enabled(saved_airdrop);
        set_active_switcher_app(saved_switcher);
        return false;
    }

    // 4. App Switcher
    fb.fill(BG);
    ux.overlay = ArmOverlayState::AppSwitcher;
    ux.draw_active_overlay(&mut fb, W, H);
    let (sw_hash, sw_dist, sw_min, sw_max) = measure_overlay_region(&fb, W, 0, 0, W, H);
    if sw_dist < 16 || sw_max.saturating_sub(sw_min) < 120 {
        let _ = ui::set_glass_theme(saved_theme);
        set_airdrop_enabled(saved_airdrop);
        set_active_switcher_app(saved_switcher);
        return false;
    }

    // Verify all 4 overlays render pairwise distinct pixel checksums
    let hashes = [cc_hash, sp_hash, nc_hash, sw_hash];
    for i in 0..hashes.len() {
        for j in (i + 1)..hashes.len() {
            if hashes[i] == hashes[j] {
                let _ = ui::set_glass_theme(saved_theme);
                set_airdrop_enabled(saved_airdrop);
                set_active_switcher_app(saved_switcher);
                return false;
            }
        }
    }

    // 5. Degenerate & truncated slice panic safety checks
    for &ov in &[
        ArmOverlayState::ControlCenter,
        ArmOverlayState::Spotlight,
        ArmOverlayState::NotificationCenter,
        ArmOverlayState::AppSwitcher,
    ] {
        ux.overlay = ov;
        ux.draw_active_overlay(&mut [], 0, 0);
        ux.draw_active_overlay(&mut fb[..256], 16, 16);
        ux.draw_active_overlay(&mut fb[..4096], 64, 64);
        ux.draw_active_overlay(&mut fb[..128], W, H);
    }

    let _ = ui::set_glass_theme(saved_theme);
    set_airdrop_enabled(saved_airdrop);
    set_active_switcher_app(saved_switcher);
    true
}

// ============================================================================
// Wave 2 (`v92.0.0`) End-to-End Self-Test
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
    ux.push_notification("System", "ARM64 v92.0.0 ready");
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

/// Deterministic `v92.0.0` Self-Test for ARM64 Apple Parity:
/// exercises dynamic `1280x800` HD VirtIO-GPU switching, Sequoia snap-tiling preview overlays,
/// floating multi-window bounds manager, Quick Look modal, Writing Tools popover, Q12 parabolic
/// Dock magnification (idle strictly `1.0x`), `wmos_core` shared Sequoia descriptors, and
/// `el0_live::el0_posix_net_v92_selftest()`.
///
/// Always restores VirtIO-GPU resolution back to `640x480` before returning.
pub fn arm64_apple_parity_v92_selftest() -> bool {
    use crate::apps_ui::{
        render_quick_look_modal, render_snap_preview_overlay, render_writing_tools_popover,
        ArmSnapZone, ArmWindowManager, UnifiedAppId, UnifiedRect, WritingToolMode,
    };
    use crate::gpu;
    use wmos_core::unified_suite::{
        analyze_math_note, preview_writing_tool_transform, QuickLookCategory, QuickLookDescriptor,
        TotpEntryMeta, TOTP_PERIOD_SECS,
    };

    let saved_scale = gpu::active_hidpi_scale_x100();
    let saved_theme = current_glass_theme().as_str();
    let _ = ui::set_glass_theme("dark");

    let ok = (|| {
        // 1. Dynamic 1280x800 HD VirtIO-GPU resize + invalid resolution rejection
        if gpu::active_resolution() != (640, 480) {
            return false;
        }
        if gpu::set_resolution(999, 777) {
            return false;
        }
        if !gpu::set_resolution(1280, 800) {
            return false;
        }
        if gpu::active_resolution() != (1280, 800) || gpu::active_hidpi_scale_x100() != 200 {
            return false;
        }

        // 2. Render adaptive HD desktop, snap previews, Quick Look & Writing Tools into active 1280x800 buffer
        let (hd_fb, hd_w, hd_h) = gpu::active_framebuffer_mut();
        if hd_w != gpu::HD_FB_W || hd_h != gpu::HD_FB_H || hd_fb.len() < gpu::HD_FB_PIXELS {
            return false;
        }
        let telem = ui::DesktopTelemetry {
            el: 1,
            midr: 0x410F_D080,
            timer_mhz: 62,
            virtio_active: 3,
            gpu_res: (hd_w as u32, hd_h as u32),
            gpu_ver: 2,
            sha256_ok: true,
            uptime_ms: 1200,
            heap_used_kib: 512,
            heap_total_kib: 4096,
            vfs_files: 12,
            mmu_enabled: true,
        };
        ui::render_desktop_dynamic(hd_fb, hd_w, hd_h, &telem);
        ui::render_desktop_dynamic_with_hover(hd_fb, hd_w, hd_h, &telem, Some(3));
        let (base_hash, base_dist, _, _) = measure_overlay_region(hd_fb, hd_w, 0, 0, 320, 200);
        if base_dist < 4 {
            return false;
        }

        // 3. Verify all 7 Sequoia snap-tiling zones & floating window manager
        let mut wm = ArmWindowManager::new();
        let win_id = wm.open_window(UnifiedAppId::Mail, UnifiedRect::new(40, 40, 480, 320));
        let win2_id = wm.open_window(UnifiedAppId::Finder, UnifiedRect::new(80, 80, 400, 280));
        if wm.focused_window().map(|w| w.id) != Some(win2_id) || !wm.focus_window(win_id) {
            return false;
        }
        if wm.focused_window().map(|w| w.id) != Some(win_id) {
            return false;
        }
        for &zone in &ArmSnapZone::ALL {
            wm.set_snap_preview(Some(zone));
            if !wm.snap_window(win_id, zone, hd_w, hd_h) {
                return false;
            }
            let r = zone.compute_rect(hd_w, hd_h, 24, 58);
            if r.w == 0 || r.h == 0 || r.right() > hd_w || r.bottom() > hd_h {
                return false;
            }
        }
        if !wm.close_window(win2_id) || !wm.close_window(win_id) {
            return false;
        }
        render_snap_preview_overlay(hd_fb, hd_w, hd_h, ArmSnapZone::Left);
        let (snap_hash, _, _, _) = measure_overlay_region(hd_fb, hd_w, 0, 0, 320, 200);
        if snap_hash == base_hash {
            return false;
        }

        // 4. Quick Look modal & Writing Tools popover
        render_quick_look_modal(
            hd_fb,
            hd_w,
            hd_h,
            "/home/wmos/README.txt",
            4096,
            42,
            &["WMOS v92.0.0 Apple Parity", "ARM64 HD 1280x800 Ready"],
        );
        render_writing_tools_popover(
            hd_fb,
            hd_w,
            hd_h,
            WritingToolMode::Rewrite,
            "WMOS Sequoia dual arch parity",
        );

        // 5. Q12 parabolic Dock magnification: idle strictly 1.0x (4096), symmetric peak on hover
        let max_q12 = ui::DOCK_MAG_Q12_ONE + 2048; // 1.5x
        for i in 0..7 {
            if ui::dock_magnify_q12(i, None, max_q12) != ui::DOCK_MAG_Q12_ONE {
                return false;
            }
        }
        let peak = ui::dock_magnify_q12(3, Some(3), max_q12);
        let n1_l = ui::dock_magnify_q12(2, Some(3), max_q12);
        let n1_r = ui::dock_magnify_q12(4, Some(3), max_q12);
        let n2 = ui::dock_magnify_q12(1, Some(3), max_q12);
        let far = ui::dock_magnify_q12(0, Some(3), max_q12);
        if peak != max_q12
            || n1_l != n1_r
            || !(peak > n1_l && n1_l > n2 && n2 > far && far == ui::DOCK_MAG_Q12_ONE)
        {
            return false;
        }

        // 6. Cross-arch wmos_core shared Sequoia helpers
        if QuickLookCategory::from_path("test.elf") != QuickLookCategory::ElfBinary {
            return false;
        }
        let ql = QuickLookDescriptor::from_file("test.elf", 8192, 1);
        if ql.formatted_size_unit() != (8, "KiB") {
            return false;
        }
        let (_toks, mn) = analyze_math_note("x = (40 + 2) * 3");
        if !mn.expr_ok || mn.value != 126 {
            return false;
        }
        let totp = TotpEntryMeta::from_epoch("WMOS", "user", 0x55, 89, 6);
        if totp.period_secs != TOTP_PERIOD_SECS || totp.remaining_secs != 1 || !totp.is_expiring_soon() {
            return false;
        }
        let wt = preview_writing_tool_transform(WritingToolMode::Summarize, "one two three");
        if wt.input_words != 3 || wt.output_preview.is_empty() {
            return false;
        }

        // 7. EL0 POSIX threads, statx, AF_INET loopback socket & epoll parity
        crate::el0_live::el0_posix_net_v92_selftest()
    })();

    // Always restore boot resolution back to 640x480 & prior theme/scale.
    let restored = gpu::set_resolution(640, 480) && gpu::active_resolution() == (640, 480);
    let _ = gpu::set_hidpi_scale_x100(saved_scale);
    let _ = ui::set_glass_theme(saved_theme);
    ok && restored
}
