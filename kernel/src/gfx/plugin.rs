use core::fmt::Write;

use crate::arch::rtc;
use crate::gfx::color::{self, Color, Theme, ThemePalette};
use crate::gfx::fb::Framebuffer;
use crate::gfx::{font, i18n, icons};
use crate::gfx::ui::StackBuf;
use crate::gfx::wallpaper;
use crate::net::{self, httpd};

pub const APP_COUNT: usize = 12;
pub const TAB_LABELS: [&str; APP_COUNT] = [
    "Monitor", "Term", "Finder", "Notes", "Calc", "Paint", "Store", "Settings", "IoT", "Chrome",
    "QQ", "Media",
];

pub const MACOS_MENU_BAR_H: usize = 26;
pub const MACOS_DOCK_AREA_H: usize = 68;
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

const DOCK_SEP_AFTER: usize = 6; // Divider between App Store (6) and System Settings (7)
const DOCK_SEP_W: usize = 12;

/// Computes dynamic pixel `(x, width)` slots for the 5 macOS top menu bar items (zero CJK clipping).
pub fn macos_menu_layout(active_app_title: &str) -> [(usize, usize); 5] {
    let x0 = 8usize;
    let w0 = 28usize;
    let x1 = x0 + w0 + 6;
    let w1 = (font::text_width(active_app_title) + 16).clamp(64, 148);
    let x2 = x1 + w1 + 4;
    let w2 = (font::text_width(i18n::tr("File", "文件")) + 18).max(40);
    let x3 = x2 + w2 + 4;
    let w3 = (font::text_width(i18n::tr("View", "显示")) + 18).max(40);
    let x4 = x3 + w3 + 4;
    let w4 = (font::text_width(i18n::tr("UI", "界面")) + 18).max(40);
    [(x0, w0), (x1, w1), (x2, w2), (x3, w3), (x4, w4)]
}

struct TrayLayout {
    clock_x: usize,
    cc_x: usize,
    cc_w: usize,
    find_x: usize,
    find_w: usize,
    dt_x: usize,
    dt_w: usize,
    lang_x: usize,
    lang_w: usize,
    wifi_x: usize,
}

fn macos_tray_layout(w: usize) -> TrayLayout {
    let clock_w = 68usize;
    let clock_x = w.saturating_sub(clock_w + 10);
    let cc_w = 24usize;
    let cc_x = clock_x.saturating_sub(cc_w + 6);
    let find_w = 24usize;
    let find_x = cc_x.saturating_sub(find_w + 5);
    let dt_w = 24usize;
    let dt_x = find_x.saturating_sub(dt_w + 5);
    let lang_w = 26usize;
    let lang_x = dt_x.saturating_sub(lang_w + 5);
    let wifi_x = lang_x.saturating_sub(22);
    TrayLayout {
        clock_x,
        cc_x,
        cc_w,
        find_x,
        find_w,
        dt_x,
        dt_w,
        lang_x,
        lang_w,
        wifi_x,
    }
}

fn macos_dock_geom(w: usize, h: usize) -> (usize, usize, usize, usize, usize, usize) {
    let tile = if w >= 2560 {
        52usize
    } else if w >= 640 {
        42usize
    } else {
        ((w.saturating_sub(56)) / APP_COUNT).max(26)
    };
    let gap = if w >= 2560 {
        10usize
    } else if w >= 640 {
        7usize
    } else {
        4usize
    };
    let pad = 12usize;
    let dock_w = APP_COUNT * tile + (APP_COUNT - 1) * gap + DOCK_SEP_W + pad * 2;
    let dock_h = tile + 14;
    let dock_x = w.saturating_sub(dock_w) / 2;
    let dock_y = h.saturating_sub(dock_h + 6);
    (dock_x, dock_y, dock_w, dock_h, tile, gap)
}

#[inline]
fn dock_tile_x(dock_x: usize, tile: usize, gap: usize, idx: usize) -> usize {
    let sep_off = if idx > DOCK_SEP_AFTER { DOCK_SEP_W } else { 0 };
    dock_x + 12 + idx * (tile + gap) + sep_off
}

/// Redraws ONLY the macOS frosted-glass top menu bar by restoring the pristine wallpaper strip
/// behind `(0, 0, w, MACOS_MENU_BAR_H)` first (prevents compounding blur on clock ticks).
pub fn draw_macos_menubar_only(fb: &mut Framebuffer, ctx: &UiChromeContext<'_>) {
    let w = ctx.screen_w;
    let h = ctx.screen_h;
    let pal = ctx.pal;
    let is_light = ctx.theme == Theme::Light;

    // 1. Restore clean wallpaper/gradient strip behind the translucent menu bar
    if !wallpaper::render_subrect(fb, w, h, 0, 0, w, MACOS_MENU_BAR_H) {
        fb.fill_gradient_v_region(
            0,
            0,
            w,
            MACOS_MENU_BAR_H,
            h,
            pal.desktop_top,
            pal.desktop_bottom,
        );
    }

    // 2. Frosted glass vibrancy blur + subtle bottom hairline
    fb.draw_glass_panel(
        0,
        0,
        w,
        MACOS_MENU_BAR_H,
        0,
        pal.bar_bg,
        if is_light { 168 } else { 148 },
        pal.bar_border,
        0,
        false,
    );
    fb.fill_rect_alpha(
        0,
        MACOS_MENU_BAR_H - 1,
        w,
        1,
        if is_light { pal.bar_border } else { Color::rgb(0, 0, 0) },
        if is_light { 160 } else { 95 },
    );

    // 3. Left menus: Apple-style emblem + dynamic-width app & action menus
    let slots = macos_menu_layout(ctx.active_app_title);
    let tray = macos_tray_layout(w);
    let labels: [&str; 5] = [
        "",
        ctx.active_app_title,
        i18n::tr("File", "文件"),
        i18n::tr("View", "显示"),
        i18n::tr("UI", "界面"),
    ];
    let text_col = if is_light { pal.text_primary } else { color::WHITE };
    for (idx, &(mx, mw)) in slots.iter().enumerate() {
        if mx + mw >= tray.wifi_x.saturating_sub(12) {
            continue;
        }
        let open = ctx.menu_open == Some(idx);
        if open {
            fb.fill_rounded_rect_alpha(mx, 3, mw, MACOS_MENU_BAR_H - 6, 5, pal.accent, 230);
        }
        if idx == 0 {
            let em_col = if open { color::WHITE } else { text_col };
            icons::draw_wmos_emblem(fb, mx + (mw.saturating_sub(12)) / 2, 6, em_col);
        } else {
            let fg = if open {
                color::WHITE
            } else if idx == 1 {
                if is_light { pal.text_primary } else { color::WHITE }
            } else {
                text_col
            };
            if is_light && !open {
                fb.draw_str_clipped(mx + 8, 9, mw.saturating_sub(12), labels[idx], fg, None);
            } else {
                fb.draw_str_shadowed(mx + 8, 9, mw.saturating_sub(12), labels[idx], fg);
            }
        }
    }

    // 4. Right status tray: Wi-Fi + [中/EN] + Desktop + Spotlight + Control Center + Clock
    let min_left = slots[4].0 + slots[4].1 + 8;
    if tray.wifi_x > min_left {
        let icon_col = if is_light { pal.text_primary } else { color::WHITE };
        let net_active = net::is_up() || httpd::is_enabled();
        icons::draw_wifi_icon(fb, tray.wifi_x, 8, net_active, icon_col);

        // Language toggle badge
        fb.fill_rounded_rect_alpha(
            tray.lang_x,
            4,
            tray.lang_w,
            MACOS_MENU_BAR_H - 8,
            5,
            if is_light { Color::rgb(0, 0, 0) } else { color::WHITE },
            if is_light { 24 } else { 32 },
        );
        fb.draw_str_centered(
            tray.lang_x,
            9,
            tray.lang_w,
            i18n::current().short_tag(),
            icon_col,
            None,
        );

        // Show Desktop mini icon
        icons::draw_desktop_mini_icon(fb, tray.dt_x + 5, 8, icon_col);

        // Spotlight magnifying glass
        if ctx.spotlight_open {
            fb.fill_rounded_rect_alpha(
                tray.find_x,
                3,
                tray.find_w,
                MACOS_MENU_BAR_H - 6,
                5,
                pal.accent,
                225,
            );
        }
        icons::draw_search_icon(
            fb,
            tray.find_x + 6,
            7,
            if ctx.spotlight_open { color::WHITE } else { icon_col },
        );

        // Control Center toggle sliders
        if ctx.control_center_open {
            fb.fill_rounded_rect_alpha(
                tray.cc_x,
                3,
                tray.cc_w,
                MACOS_MENU_BAR_H - 6,
                5,
                pal.accent,
                225,
            );
        }
        icons::draw_cc_icon(
            fb,
            tray.cc_x + 5,
            7,
            if ctx.control_center_open { color::WHITE } else { icon_col },
        );
    }

    let dt = rtc::read();
    let mut clk = StackBuf::<16>::new();
    let _ = write!(clk, "{:02}:{:02}:{:02}", dt.hour, dt.minute, dt.second);
    if tray.clock_x > min_left {
        if is_light {
            fb.draw_str(tray.clock_x, 9, clk.as_str(), pal.text_primary, None);
        } else {
            fb.draw_str_shadowed(tray.clock_x, 9, 68, clk.as_str(), color::WHITE);
        }
    }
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
        // Full-bleed wallpaper from y=0 so the frosted-glass menu bar genuinely blurs the sky behind it!
        if wallpaper::render_to(fb, 0, 0, ctx.screen_w, ctx.screen_h) {
            return;
        }
        fb.fill_gradient_v(
            0,
            0,
            ctx.screen_w,
            ctx.screen_h,
            ctx.pal.desktop_top,
            ctx.pal.desktop_bottom,
        );
        if ctx.screen_w >= 640 && ctx.screen_h >= 460 {
            let brand = "WMOS v25.0.0 Native MP3, C99 & Zero-Trust Desktop // F1 Find | F2 UI | F3 Theme | F4 Desktop | F5 Launchpad";
            let bw = font::text_width(brand);
            let bx = ctx.screen_w.saturating_sub(bw) / 2;
            fb.draw_str_shadowed(bx, MACOS_MENU_BAR_H + 8, bw, brand, ctx.pal.text_muted);
        }
    }

    fn draw_chrome(&self, fb: &mut Framebuffer, ctx: &UiChromeContext<'_>) {
        let w = ctx.screen_w;
        let h = ctx.screen_h;
        let pal = ctx.pal;
        let is_light = ctx.theme == Theme::Light;

        // 1. Frosted-glass top menu bar
        draw_macos_menubar_only(fb, ctx);

        // 2. Bottom centered floating macOS frosted-glass Dock with real glossy squircle icons
        let (dock_x, dock_y, dock_w, dock_h, tile, gap) = macos_dock_geom(w, h);
        fb.draw_soft_shadow(dock_x, dock_y, dock_w, dock_h, 16, 10, 4, 112);
        fb.draw_glass_panel(
            dock_x,
            dock_y,
            dock_w,
            dock_h,
            16,
            pal.dock_bg,
            if is_light { 160 } else { 132 },
            color::WHITE,
            if is_light { 130 } else { 68 },
            true,
        );

        // Subtle glass divider separating apps from Settings & IoT Hub
        let sep_x = dock_tile_x(dock_x, tile, gap, DOCK_SEP_AFTER) + tile + gap / 2 + DOCK_SEP_W / 2;
        fb.fill_rect_alpha(
            sep_x,
            dock_y + 10,
            1,
            dock_h.saturating_sub(20),
            if is_light { Color::rgb(60, 66, 80) } else { color::WHITE },
            72,
        );

        for i in 0..APP_COUNT {
            let tx = dock_tile_x(dock_x, tile, gap, i);
            let ty = dock_y + 5;
            let active = ctx.open_mask[i] && ctx.active_idx == i;

            icons::draw_dock_icon(fb, tx, ty, tile, i);
            if active {
                let r = (tile * 22 / 100).max(5);
                fb.draw_rounded_rect_outline_alpha(tx, ty, tile, tile, r, color::WHITE, 145);
            }

            // Smooth anti-aliased running indicator dot underneath Dock squircle
            if ctx.open_mask[i] || ctx.min_mask[i] {
                let dot_col = if active {
                    if is_light { Color::rgb(28, 30, 36) } else { color::WHITE }
                } else if ctx.min_mask[i] {
                    color::TERM_AMBER
                } else {
                    pal.accent_bright
                };
                fb.draw_circle_aa(
                    (tx + tile / 2) as isize * 2,
                    (ty + tile + 5) as isize * 2,
                    4,
                    dot_col,
                );
            }
        }
    }

    fn hit_test_chrome(&self, mx: usize, my: usize, ctx: &UiChromeContext<'_>) -> ChromeHit {
        let w = ctx.screen_w;
        let h = ctx.screen_h;
        if my < MACOS_MENU_BAR_H {
            let slots = macos_menu_layout(ctx.active_app_title);
            let tray = macos_tray_layout(w);
            let min_left = slots[4].0 + slots[4].1 + 8;
            if tray.wifi_x > min_left {
                if mx >= tray.lang_x && mx < tray.lang_x + tray.lang_w {
                    return ChromeHit::LocaleToggle;
                }
                if mx >= tray.dt_x && mx < tray.dt_x + tray.dt_w {
                    return ChromeHit::ShowDesktop;
                }
                if mx >= tray.find_x && mx < tray.find_x + tray.find_w {
                    return ChromeHit::SpotlightToggle;
                }
                if mx >= tray.cc_x && mx < tray.cc_x + tray.cc_w {
                    return ChromeHit::ControlCenterToggle;
                }
            }
            for (idx, &(x0, mw)) in slots.iter().enumerate() {
                if mx >= x0 && mx < x0 + mw {
                    return ChromeHit::MenuToggle(idx);
                }
            }
            return ChromeHit::None;
        }

        let (dock_x, dock_y, dock_w, dock_h, tile, gap) = macos_dock_geom(w, h);
        if mx >= dock_x && mx < dock_x + dock_w && my >= dock_y && my < dock_y + dock_h {
            for i in 0..APP_COUNT {
                let tx = dock_tile_x(dock_x, tile, gap, i);
                if mx >= tx && mx < tx + tile {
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
                "WMOS v25.0.0 // Classic Pluggable UI | F2 Switch UI | F1 Spotlight | F4 Desktop",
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
            "WMOS v25.0.0 TTY | F2: Switch UI (macOS/Classic) | cmd: ui use macos",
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
