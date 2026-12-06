use core::fmt::Write;

use crate::arch::rtc;
use crate::gfx::color::{self, Color, Theme, ThemePalette};
use crate::gfx::fb::Framebuffer;
use crate::gfx::{font, i18n};
use crate::gfx::ui::StackBuf;
use crate::gfx::wallpaper;
use crate::net::{self, httpd};

pub const APP_COUNT: usize = 9;
pub const TAB_LABELS: [&str; APP_COUNT] = [
    "Monitor", "Term", "Finder", "Notes", "Calc", "Paint", "Store", "Settings", "IoT",
];

pub const MACOS_MENU_BAR_H: usize = 24;
pub const MACOS_DOCK_AREA_H: usize = 58;
pub const CLASSIC_TASKBAR_H: usize = 36;
pub const TERMINAL_BAR_H: usize = 22;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum UiPluginId {
    MacOs,
    Classic,
    Terminal,
    Kiosk,
}

impl UiPluginId {
    pub const ALL: [UiPluginId; 4] = [Self::MacOs, Self::Classic, Self::Terminal, Self::Kiosk];

    pub const fn id(self) -> &'static str {
        match self {
            Self::MacOs => "macos",
            Self::Classic => "classic",
            Self::Terminal => "terminal",
            Self::Kiosk => "kiosk",
        }
    }

    pub const fn name(self) -> &'static str {
        match self {
            Self::MacOs => "macOS Desktop",
            Self::Classic => "Classic Taskbar",
            Self::Terminal => "TTY Console",
            Self::Kiosk => "Kiosk Signage",
        }
    }

    pub const fn description(self) -> &'static str {
        match self {
            Self::MacOs => "Top Menu Bar + Floating Dock + Traffic-Light Windows",
            Self::Classic => "Bottom Taskbar + Start Menu + Window Tabs",
            Self::Terminal => "Full-Screen Distraction-Free POSIX Shell",
            Self::Kiosk => "Full-Screen Fleet Digital Signage Display",
        }
    }

    pub fn from_str(s: &str) -> Option<Self> {
        match s.trim() {
            "macos" | "mac" | "aqua" => Some(Self::MacOs),
            "classic" | "win" | "taskbar" => Some(Self::Classic),
            "terminal" | "tty" | "cli" => Some(Self::Terminal),
            "kiosk" | "signage" => Some(Self::Kiosk),
            _ => None,
        }
    }

    pub const fn next_desktop(self) -> Self {
        match self {
            Self::MacOs => Self::Classic,
            Self::Classic => Self::Terminal,
            Self::Terminal | Self::Kiosk => Self::MacOs,
        }
    }
}

pub struct UiChromeContext<'a> {
    pub screen_w: usize,
    pub screen_h: usize,
    pub theme: Theme,
    pub pal: ThemePalette,
    pub active_app_title: &'a str,
    pub active_idx: usize,
    pub open_mask: [bool; APP_COUNT],
    pub min_mask: [bool; APP_COUNT],
    pub menu_open: Option<usize>,
    pub spotlight_open: bool,
    pub control_center_open: bool,
    pub mouse_pos: (usize, usize),
}

#[derive(Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)]
pub enum ChromeHit {
    None,
    MenuToggle(usize),
    SpotlightToggle,
    ShowDesktop,
    ControlCenterToggle,
    LocaleToggle,
    ThemeCycle,
    UiCycle,
    DockOrTab(usize),
}

pub trait UiShellPlugin {
    #[allow(dead_code)]
    fn id(&self) -> UiPluginId;
    fn is_macos_style(&self) -> bool;
    fn work_area(&self, w: usize, h: usize) -> (usize, usize, usize, usize);
    fn draw_background(&self, fb: &mut Framebuffer, ctx: &UiChromeContext<'_>);
    fn draw_chrome(&self, fb: &mut Framebuffer, ctx: &UiChromeContext<'_>);
    fn hit_test_chrome(&self, mx: usize, my: usize, ctx: &UiChromeContext<'_>) -> ChromeHit;
}

static MACOS_PLUGIN: MacOsPlugin = MacOsPlugin;
static CLASSIC_PLUGIN: ClassicPlugin = ClassicPlugin;
static TERMINAL_PLUGIN: TerminalPlugin = TerminalPlugin;
static KIOSK_PLUGIN: KioskPlugin = KioskPlugin;

/// Returns the active pluggable UI shell implementation for `id`.
pub fn get_plugin(id: UiPluginId) -> &'static dyn UiShellPlugin {
    match id {
        UiPluginId::MacOs => &MACOS_PLUGIN,
        UiPluginId::Classic => &CLASSIC_PLUGIN,
        UiPluginId::Terminal => &TERMINAL_PLUGIN,
        UiPluginId::Kiosk => &KIOSK_PLUGIN,
    }
}

pub struct MacOsPlugin;
pub struct ClassicPlugin;
pub struct TerminalPlugin;
pub struct KioskPlugin;

const DOCK_TILE_COLORS: [Color; APP_COUNT] = [
    Color::rgb(34, 197, 94),  // Monitor
    Color::rgb(30, 41, 59),   // Term
    Color::rgb(59, 130, 246), // Finder
    Color::rgb(234, 179, 8),  // Notes
    Color::rgb(249, 115, 22), // Calc
    Color::rgb(236, 72, 153), // Paint
    Color::rgb(37, 99, 235),  // Store
    Color::rgb(100, 116, 139),// Settings
    Color::rgb(14, 165, 233), // IoT
];

const DOCK_GLYPHS: [&str; APP_COUNT] = [
    "MON", ">_", "DIR", "TXT", "+-=", "ART", "APP", "CFG", "IOT",
];

fn macos_dock_geom(w: usize, h: usize) -> (usize, usize, usize, usize, usize, usize) {
    let tile_w = if w >= 520 { 46 } else { ((w.saturating_sub(40)) / APP_COUNT).max(28) };
    let gap = if w >= 520 { 6 } else { 3 };
    let pad = 10usize;
    let dock_w = APP_COUNT * tile_w + (APP_COUNT - 1) * gap + pad * 2;
    let dock_h = 46usize;
    let dock_x = w.saturating_sub(dock_w) / 2;
    let dock_y = h.saturating_sub(dock_h + 6);
    (dock_x, dock_y, dock_w, dock_h, tile_w, gap)
}

impl UiShellPlugin for MacOsPlugin {
    fn id(&self) -> UiPluginId {
        UiPluginId::MacOs
    }

    fn is_macos_style(&self) -> bool {
        true
    }

    fn work_area(&self, w: usize, h: usize) -> (usize, usize, usize, usize) {
        let top = MACOS_MENU_BAR_H + 4;
        let bottom = h.saturating_sub(MACOS_DOCK_AREA_H);
        (0, top, w, bottom.saturating_sub(top))
    }

    fn draw_background(&self, fb: &mut Framebuffer, ctx: &UiChromeContext<'_>) {
        let bg_h = ctx.screen_h.saturating_sub(MACOS_MENU_BAR_H);
        if wallpaper::render_to(fb, 0, MACOS_MENU_BAR_H, ctx.screen_w, bg_h) {
            return;
        }
        fb.fill_gradient_v(
            0,
            MACOS_MENU_BAR_H,
            ctx.screen_w,
            bg_h,
            ctx.pal.desktop_top,
            ctx.pal.desktop_bottom,
        );
        if ctx.screen_w >= 640 && ctx.screen_h >= 460 {
            let brand = "WMOS v12.0.0 Sequoia Desktop // F1 Find | F2 UI | F3 Theme | F4 Desktop | F5 Launchpad";
            let bw = font::text_width(brand);
            let bx = ctx.screen_w.saturating_sub(bw) / 2;
            fb.draw_str(bx, MACOS_MENU_BAR_H + 8, brand, ctx.pal.text_muted, None);
        }
    }

    fn draw_chrome(&self, fb: &mut Framebuffer, ctx: &UiChromeContext<'_>) {
        let w = ctx.screen_w;
        let h = ctx.screen_h;
        let pal = ctx.pal;

        // Top macOS menu bar
        fb.fill_rect(0, 0, w, MACOS_MENU_BAR_H, pal.bar_bg);
        fb.draw_hline(0, MACOS_MENU_BAR_H - 1, w, pal.bar_border);

        let menus: [(&str, usize, usize, bool); 5] = [
            ("WM", 8, 36, false),
            (ctx.active_app_title, 48, 144, true),
            (i18n::tr("File", "文件"), 196, 44, false),
            (i18n::tr("View", "显示"), 244, 44, false),
            (i18n::tr("UI", "界面"), 292, 34, false),
        ];
        for (idx, &(label, mx, mw, is_app)) in menus.iter().enumerate() {
            if mx + mw >= w.saturating_sub(240) {
                continue;
            }
            if ctx.menu_open == Some(idx) {
                fb.fill_rounded_rect(mx, 2, mw, MACOS_MENU_BAR_H - 5, 4, pal.accent);
            }
            let fg = if ctx.menu_open == Some(idx) {
                color::WHITE
            } else if is_app {
                pal.accent_bright
            } else {
                pal.text_primary
            };
            fb.draw_str_clipped(mx + 6, 8, mw.saturating_sub(10), label, fg, None);
        }

        // Right-side status tray: [中/EN] + [CC] + [DT] + [Find] + Clock
        let find_w = 46usize;
        let find_x = w.saturating_sub(find_w + 8);
        let dt_w = 28usize;
        let dt_x = find_x.saturating_sub(dt_w + 5);
        let cc_w = 28usize;
        let cc_x = dt_x.saturating_sub(cc_w + 5);
        let lang_w = 28usize;
        let lang_x = cc_x.saturating_sub(lang_w + 5);

        let find_bg = if ctx.spotlight_open { pal.accent } else { pal.surface_alt };
        let cc_bg = if ctx.control_center_open { pal.accent } else { pal.surface_alt };
        if lang_x > 332 {
            fb.fill_rounded_rect(lang_x, 3, lang_w, MACOS_MENU_BAR_H - 7, 4, pal.surface_alt);
            fb.draw_rounded_rect_outline(lang_x, 3, lang_w, MACOS_MENU_BAR_H - 7, 4, pal.bar_border);
            fb.draw_str_centered(
                lang_x,
                8,
                lang_w,
                i18n::current().short_tag(),
                pal.accent_bright,
                None,
            );

            fb.fill_rounded_rect(cc_x, 3, cc_w, MACOS_MENU_BAR_H - 7, 4, cc_bg);
            fb.draw_rounded_rect_outline(cc_x, 3, cc_w, MACOS_MENU_BAR_H - 7, 4, pal.bar_border);
            let cc_fg = if ctx.control_center_open { color::WHITE } else { pal.text_primary };
            fb.draw_str_centered(cc_x, 8, cc_w, "CC", cc_fg, None);

            fb.fill_rounded_rect(dt_x, 3, dt_w, MACOS_MENU_BAR_H - 7, 4, pal.surface_alt);
            fb.draw_rounded_rect_outline(dt_x, 3, dt_w, MACOS_MENU_BAR_H - 7, 4, pal.bar_border);
            fb.draw_str_centered(dt_x, 8, dt_w, "DT", pal.text_primary, None);

            fb.fill_rounded_rect(find_x, 3, find_w, MACOS_MENU_BAR_H - 7, 4, find_bg);
            fb.draw_rounded_rect_outline(find_x, 3, find_w, MACOS_MENU_BAR_H - 7, 4, pal.bar_border);
            let fg = if ctx.spotlight_open { color::WHITE } else { pal.text_primary };
            fb.draw_str_centered(find_x, 8, find_w, i18n::tr("Find", "搜索"), fg, None);
        }

        let dt = rtc::read();
        let mut tray = StackBuf::<40>::new();
        let net_tag = if httpd::is_enabled() {
            "API"
        } else if net::is_up() {
            "NET"
        } else {
            "LOC"
        };
        if w >= 720 {
            let _ = write!(
                tray,
                "{} | {} | {:02}:{:02}:{:02}",
                net_tag,
                ctx.theme.name(),
                dt.hour,
                dt.minute,
                dt.second
            );
        } else {
            let _ = write!(tray, "{:02}:{:02}:{:02}", dt.hour, dt.minute, dt.second);
        }
        let tray_w = font::text_width(tray.as_str());
        let tray_x = lang_x.saturating_sub(tray_w + 10);
        if tray_x > 332 {
            fb.draw_str(tray_x, 8, tray.as_str(), pal.text_muted, None);
        }

        // Bottom centered macOS Dock
        let (dock_x, dock_y, dock_w, dock_h, tile_w, gap) = macos_dock_geom(w, h);
        fb.fill_rounded_rect(dock_x + 3, dock_y + 3, dock_w, dock_h, 10, pal.shadow);
        fb.fill_rounded_rect(dock_x, dock_y, dock_w, dock_h, 10, pal.dock_bg);
        fb.draw_rounded_rect_outline(dock_x, dock_y, dock_w, dock_h, 10, pal.dock_border);

        const DOCK_ZH: [&str; APP_COUNT] = [
            "监控", "终端", "访达", "记事", "计算", "画板", "商店", "设置", "物联",
        ];
        for i in 0..APP_COUNT {
            let tx = dock_x + 10 + i * (tile_w + gap);
            let ty = dock_y + 5;
            let th = 31usize;
            let active = ctx.open_mask[i] && ctx.active_idx == i;
            let tile_col = DOCK_TILE_COLORS[i];

            fb.fill_rounded_rect(tx, ty, tile_w, th, 6, tile_col);
            if active {
                fb.draw_rounded_rect_outline(tx, ty, tile_w, th, 6, color::WHITE);
            } else {
                fb.draw_rounded_rect_outline(tx, ty, tile_w, th, 6, pal.dock_border);
            }

            let glyph = DOCK_GLYPHS[i];
            let gx = tx + tile_w.saturating_sub(glyph.len() * 8) / 2;
            fb.draw_str(gx, ty + 6, glyph, color::WHITE, None);

            if i18n::is_zh() {
                fb.draw_str_centered(tx, ty + 19, tile_w, DOCK_ZH[i], color::WHITE, None);
            } else {
                let lbl = TAB_LABELS[i];
                let max_c = tile_w.saturating_sub(2) / 8;
                let show_c = lbl.len().min(max_c).min(4);
                let lx = tx + tile_w.saturating_sub(show_c * 8) / 2;
                for (ci, ch) in lbl.chars().take(show_c).enumerate() {
                    fb.draw_char(lx + ci * 8, ty + 19, ch, color::WHITE, None);
                }
            }

            // Running indicator dot underneath Dock tile
            if ctx.open_mask[i] || ctx.min_mask[i] {
                let dot_col = if active {
                    color::WHITE
                } else if ctx.min_mask[i] {
                    color::TERM_AMBER
                } else {
                    pal.accent_bright
                };
                fb.fill_rect(tx + tile_w / 2 - 2, ty + th + 3, 4, 3, dot_col);
            }
        }
    }

    fn hit_test_chrome(&self, mx: usize, my: usize, ctx: &UiChromeContext<'_>) -> ChromeHit {
        let w = ctx.screen_w;
        let h = ctx.screen_h;
        if my < MACOS_MENU_BAR_H {
            let find_w = 46usize;
            let find_x = w.saturating_sub(find_w + 8);
            let dt_w = 28usize;
            let dt_x = find_x.saturating_sub(dt_w + 5);
            let cc_w = 28usize;
            let cc_x = dt_x.saturating_sub(cc_w + 5);
            let lang_w = 28usize;
            let lang_x = cc_x.saturating_sub(lang_w + 5);
            if lang_x > 332 {
                if mx >= lang_x && mx < lang_x + lang_w {
                    return ChromeHit::LocaleToggle;
                }
                if mx >= cc_x && mx < cc_x + cc_w {
                    return ChromeHit::ControlCenterToggle;
                }
                if mx >= dt_x && mx < dt_x + dt_w {
                    return ChromeHit::ShowDesktop;
                }
                if mx >= find_x && mx < find_x + find_w {
                    return ChromeHit::SpotlightToggle;
                }
            }
            let menus: [(usize, usize, usize); 5] = [
                (0, 8, 36),
                (1, 48, 144),
                (2, 196, 44),
                (3, 244, 44),
                (4, 292, 32),
            ];
            for &(idx, x0, mw) in &menus {
                if mx >= x0 && mx < x0 + mw {
                    return ChromeHit::MenuToggle(idx);
                }
            }
            return ChromeHit::None;
        }

        let (dock_x, dock_y, dock_w, dock_h, tile_w, gap) = macos_dock_geom(w, h);
        if mx >= dock_x && mx < dock_x + dock_w && my >= dock_y && my < dock_y + dock_h {
            for i in 0..APP_COUNT {
                let tx = dock_x + 10 + i * (tile_w + gap);
                if mx >= tx && mx < tx + tile_w {
                    return ChromeHit::DockOrTab(i);
                }
            }
        }
        ChromeHit::None
    }
}

fn classic_tab_geom(w: usize, open_or_min: &[bool; APP_COUNT]) -> (usize, usize, usize) {
    let count = open_or_min.iter().filter(|&&b| b).count().max(1);
    let tray_w = if w >= 760 { 252 } else { 152 };
    let avail = w.saturating_sub(tray_w + 12 + 80);
    let gap = 4usize;
    let tab_w = (avail / count).saturating_sub(gap).clamp(44, 84);
    (80, tab_w, gap)
}

impl UiShellPlugin for ClassicPlugin {
    fn id(&self) -> UiPluginId {
        UiPluginId::Classic
    }

    fn is_macos_style(&self) -> bool {
        false
    }

    fn work_area(&self, w: usize, h: usize) -> (usize, usize, usize, usize) {
        (0, 0, w, h.saturating_sub(CLASSIC_TASKBAR_H))
    }

    fn draw_background(&self, fb: &mut Framebuffer, ctx: &UiChromeContext<'_>) {
        let work_h = ctx.screen_h.saturating_sub(CLASSIC_TASKBAR_H);
        if wallpaper::render_to(fb, 0, 0, ctx.screen_w, work_h) {
            return;
        }
        fb.fill_gradient_v(
            0,
            0,
            ctx.screen_w,
            work_h,
            ctx.pal.desktop_top,
            ctx.pal.desktop_bottom,
        );
        if ctx.screen_w >= 640 && work_h >= 460 {
            fb.draw_str(
                24,
                14,
                "WMOS v12.0.0 // Classic Pluggable UI | F2 Switch UI | F1 Spotlight | F4 Desktop",
                ctx.pal.text_muted,
                None,
            );
        }
    }

    fn draw_chrome(&self, fb: &mut Framebuffer, ctx: &UiChromeContext<'_>) {
        let w = ctx.screen_w;
        let h = ctx.screen_h;
        if h < CLASSIC_TASKBAR_H {
            return;
        }
        let ty = h - CLASSIC_TASKBAR_H;
        let pal = ctx.pal;

        fb.fill_rect(0, ty, w, CLASSIC_TASKBAR_H, pal.bar_bg);
        fb.draw_hline(0, ty, w, pal.bar_border);

        let pill_y = ty + 5;
        let pill_h = 26usize;
        let pill_bg = if ctx.menu_open.is_some() {
            pal.accent_bright
        } else {
            pal.accent
        };
        fb.fill_rect(8, pill_y, 64, pill_h, pill_bg);
        fb.draw_rect_outline(8, pill_y, 64, pill_h, 1, pal.accent_bright);
        fb.draw_str(24, pill_y + 9, "WMOS", color::WHITE, None);

        let mut shown = [false; APP_COUNT];
        for i in 0..APP_COUNT {
            shown[i] = ctx.open_mask[i] || ctx.min_mask[i];
        }
        let (mut tx, tab_w, gap) = classic_tab_geom(w, &shown);
        let tray_w = if w >= 760 { 252 } else { 152 };
        let tray_limit = w.saturating_sub(tray_w + 12);

        for idx in 0..APP_COUNT {
            if !shown[idx] {
                continue;
            }
            if tx + tab_w > tray_limit {
                break;
            }
            let active = ctx.open_mask[idx] && ctx.active_idx == idx;
            let minimized = ctx.min_mask[idx];
            let bg = if active {
                pal.surface_alt
            } else {
                pal.win_bg
            };
            let border = if active { pal.accent_bright } else { pal.win_border };
            let fg = if active {
                pal.text_primary
            } else if minimized {
                color::TERM_AMBER
            } else {
                pal.text_muted
            };
            fb.fill_rect(tx, pill_y, tab_w, pill_h, bg);
            fb.draw_rect_outline(tx, pill_y, tab_w, pill_h, 1, border);
            if active {
                fb.draw_hline(tx + 1, pill_y + pill_h - 2, tab_w - 2, pal.accent_bright);
            }
            let label = TAB_LABELS[idx];
            let max_c = tab_w.saturating_sub(4) / 8;
            let show_c = label.len().min(max_c);
            let lx = tx + tab_w.saturating_sub(show_c * 8) / 2;
            for (ci, ch) in label.chars().take(show_c).enumerate() {
                fb.draw_char(lx + ci * 8, pill_y + 9, ch, fg, None);
            }
            tx += tab_w + gap;
        }

        let dt = rtc::read();
        let mut tray = StackBuf::<44>::new();
        if w >= 760 {
            let _ = write!(
                tray,
                "{:04}-{:02}-{:02} {:02}:{:02}:{:02} | ({},{})",
                dt.year,
                dt.month,
                dt.day,
                dt.hour,
                dt.minute,
                dt.second,
                ctx.mouse_pos.0,
                ctx.mouse_pos.1
            );
        } else {
            let _ = write!(
                tray,
                "{:02}:{:02}:{:02} ({},{})",
                dt.hour, dt.minute, dt.second, ctx.mouse_pos.0, ctx.mouse_pos.1
            );
        }
        let text_w = tray.as_str().len() * 8;
        let draw_x = w.saturating_sub(text_w + 10).max(tray_limit);
        fb.draw_str(draw_x, pill_y + 9, tray.as_str(), color::TERM_CYAN, None);
    }

    fn hit_test_chrome(&self, mx: usize, my: usize, ctx: &UiChromeContext<'_>) -> ChromeHit {
        let work_h = ctx.screen_h.saturating_sub(CLASSIC_TASKBAR_H);
        let pill_y = work_h + 5;
        let pill_h = 26usize;
        if my < pill_y || my >= pill_y + pill_h {
            return ChromeHit::None;
        }
        if mx >= 8 && mx < 72 {
            return ChromeHit::MenuToggle(0);
        }
        let mut shown = [false; APP_COUNT];
        for i in 0..APP_COUNT {
            shown[i] = ctx.open_mask[i] || ctx.min_mask[i];
        }
        let (mut tx, tab_w, gap) = classic_tab_geom(ctx.screen_w, &shown);
        let tray_w = if ctx.screen_w >= 760 { 252 } else { 152 };
        let tray_limit = ctx.screen_w.saturating_sub(tray_w + 12);
        for idx in 0..APP_COUNT {
            if !shown[idx] {
                continue;
            }
            if tx + tab_w > tray_limit {
                break;
            }
            if mx >= tx && mx < tx + tab_w {
                return ChromeHit::DockOrTab(idx);
            }
            tx += tab_w + gap;
        }
        ChromeHit::None
    }
}

impl UiShellPlugin for TerminalPlugin {
    fn id(&self) -> UiPluginId {
        UiPluginId::Terminal
    }

    fn is_macos_style(&self) -> bool {
        false
    }

    fn work_area(&self, w: usize, h: usize) -> (usize, usize, usize, usize) {
        (0, 0, w, h.saturating_sub(TERMINAL_BAR_H))
    }

    fn draw_background(&self, fb: &mut Framebuffer, ctx: &UiChromeContext<'_>) {
        fb.fill_rect(0, 0, ctx.screen_w, ctx.screen_h, ctx.pal.term_bg);
    }

    fn draw_chrome(&self, fb: &mut Framebuffer, ctx: &UiChromeContext<'_>) {
        let w = ctx.screen_w;
        let h = ctx.screen_h;
        if h < TERMINAL_BAR_H {
            return;
        }
        let by = h - TERMINAL_BAR_H;
        fb.fill_rect(0, by, w, TERMINAL_BAR_H, ctx.pal.bar_bg);
        fb.draw_hline(0, by, w, ctx.pal.bar_border);
        fb.draw_str(
            10,
            by + 7,
            "WMOS v11.0.0 TTY | F2: Switch UI (macOS/Classic) | cmd: ui use macos",
            ctx.pal.text_muted,
            None,
        );
        let dt = rtc::read();
        let mut clk = StackBuf::<16>::new();
        let _ = write!(clk, "{:02}:{:02}:{:02}", dt.hour, dt.minute, dt.second);
        let cw = clk.as_str().len() * 8;
        if w > cw + 20 {
            fb.draw_str(w - cw - 10, by + 7, clk.as_str(), ctx.pal.accent_bright, None);
        }
    }

    fn hit_test_chrome(&self, _mx: usize, my: usize, ctx: &UiChromeContext<'_>) -> ChromeHit {
        if my >= ctx.screen_h.saturating_sub(TERMINAL_BAR_H) {
            ChromeHit::UiCycle
        } else {
            ChromeHit::None
        }
    }
}

impl UiShellPlugin for KioskPlugin {
    fn id(&self) -> UiPluginId {
        UiPluginId::Kiosk
    }

    fn is_macos_style(&self) -> bool {
        false
    }

    fn work_area(&self, w: usize, h: usize) -> (usize, usize, usize, usize) {
        (0, 0, w, h)
    }

    fn draw_background(&self, _fb: &mut Framebuffer, _ctx: &UiChromeContext<'_>) {}

    fn draw_chrome(&self, _fb: &mut Framebuffer, _ctx: &UiChromeContext<'_>) {}

    fn hit_test_chrome(&self, _mx: usize, _my: usize, _ctx: &UiChromeContext<'_>) -> ChromeHit {
        ChromeHit::None
    }
}
