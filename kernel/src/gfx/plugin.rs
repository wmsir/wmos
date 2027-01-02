use alloc::vec::Vec;
use core::fmt::Write;
use core::sync::atomic::{AtomicBool, AtomicU8, AtomicU16, AtomicU32, Ordering};

use crate::arch::rtc;
use crate::gfx::color::{self, Color, Theme, ThemePalette};
use crate::gfx::fb::Framebuffer;
use crate::gfx::ui::{self, StackBuf};
use crate::gfx::wallpaper;
use crate::gfx::{font, i18n, icons, ttf};
use crate::net::{self, httpd};
use crate::serial_println;

const DOCK_NO_IDX: u8 = u8::MAX;
static DOCK_PRESSED: AtomicU8 = AtomicU8::new(DOCK_NO_IDX);
static DOCK_BOUNCE_IDX: AtomicU8 = AtomicU8::new(DOCK_NO_IDX);
static DOCK_BOUNCE_PHASE: AtomicU8 = AtomicU8::new(0);
static TRAY_FOCUS_DND: AtomicBool = AtomicBool::new(false);
static TRAY_NIGHT_SHIFT: AtomicBool = AtomicBool::new(false);
static TRAY_AIRDROP_ON: AtomicBool = AtomicBool::new(false);
static TRAY_RECORDING_ON: AtomicBool = AtomicBool::new(false);
// Default all 13 dock apps pinned (`0x1FFF`).
static DOCK_PINNED_MASK: AtomicU16 = AtomicU16::new((1u16 << APP_COUNT) - 1);
// iOS 18 icon appearance mode: 0 = Default, 1 = Dark, 2 = Tinted(rgb in ICON_TINT_RGB).
static ICON_APPEARANCE_TAG: AtomicU8 = AtomicU8::new(0);
static ICON_TINT_RGB: AtomicU32 = AtomicU32::new(0x0038_BDF8);
// Dynamic Island AirDrop Live Activity progress (active flag + 0..=100%).
static ISLAND_AIRDROP_ACTIVE: AtomicBool = AtomicBool::new(false);
static ISLAND_AIRDROP_PCT: AtomicU8 = AtomicU8::new(0);

/// Pure-integer Q12 unity scale (`1.0x`).
pub const DOCK_MAG_Q12_ONE: u32 = 4096;
/// Pure-integer Q12 peak Dock magnification scale (`~1.38x`).
pub const DOCK_MAG_Q12_MAX: u32 = 5652;

const DOCK_BOUNCE_CURVE: [usize; 6] = [0, 7, 11, 8, 3, 1];

#[inline]
fn read_dock_feedback() -> (Option<usize>, Option<usize>, u8) {
    let p = DOCK_PRESSED.load(Ordering::Relaxed);
    let b = DOCK_BOUNCE_IDX.load(Ordering::Relaxed);
    let phase = DOCK_BOUNCE_PHASE.load(Ordering::Relaxed).min(5);
    (
        if (p as usize) < DOCK_SLOT_COUNT {
            Some(p as usize)
        } else {
            None
        },
        if (b as usize) < DOCK_SLOT_COUNT {
            Some(b as usize)
        } else {
            None
        },
        phase,
    )
}

#[inline]
fn read_tray_indicators() -> (bool, bool) {
    (
        TRAY_FOCUS_DND.load(Ordering::Relaxed),
        TRAY_NIGHT_SHIFT.load(Ordering::Relaxed),
    )
}

#[inline]
fn read_tray_suite_indicators() -> (bool, bool) {
    (
        TRAY_AIRDROP_ON.load(Ordering::Relaxed),
        TRAY_RECORDING_ON.load(Ordering::Relaxed),
    )
}

pub const APP_COUNT: usize = 13;
pub const TAB_LABELS: [&str; APP_COUNT] = [
    "Monitor", "Term", "Finder", "TextEdit", "Calc", "Paint", "Store", "Settings", "IoT", "Chrome",
    "QQ", "Media", "Calendar",
];

pub const MACOS_MENU_BAR_H: usize = 26;
pub const MACOS_DOCK_AREA_H: usize = 68;
pub const IPADOS_STATUS_H: usize = 26;
pub const IPADOS_DOCK_AREA_H: usize = 88;
pub const IPADOS_STAGE_W: usize = 108;
const IPADOS_STAGE_LABEL_Y: usize = IPADOS_STATUS_H + 14;
const IPADOS_STAGE_START_Y: usize = IPADOS_STATUS_H + 30;
pub const IOS_STATUS_H: usize = 42;
pub const IOS_APP_HEADER_H: usize = 30;
pub const IOS_HOME_BAR_H: usize = 22;
pub const CLASSIC_TASKBAR_H: usize = 36;
pub const TERMINAL_BAR_H: usize = 22;

const IOS_DOCK_APPS: [usize; 4] = [9, 10, 11, 1]; // Chrome, QQ, Media, Terminal
const IOS_HOME_GRID_COUNT: usize = APP_COUNT - IOS_DOCK_APPS.len(); // 9 unique apps -> symmetrical 3x3 grid
const IOS_BATTERY_PCT: usize = 96;

pub fn short_app_label(idx: usize) -> &'static str {
    if i18n::is_zh() {
        match idx {
            0 => "监视器",
            1 => "终端",
            2 => "访达",
            3 => "文本编辑器",
            4 => "计算器",
            5 => "画板",
            6 => "商店",
            7 => "设置",
            8 => "物联",
            9 => "浏览器",
            10 => "企鹅聊",
            11 => "影音",
            _ => "日历",
        }
    } else {
        TAB_LABELS.get(idx).copied().unwrap_or("App")
    }
}

/// iOS-authentic app label (App #2 renders as "Files" / "文件" instead of macOS "Finder" / "访达").
fn ios_app_label(idx: usize) -> &'static str {
    if idx == 2 {
        i18n::tr("Files", "文件")
    } else {
        short_app_label(idx)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum UiPluginId {
    MacOs,
    IpadOs,
    Ios,
    Classic,
    Terminal,
    Kiosk,
}

impl UiPluginId {
    pub const ALL: [UiPluginId; 6] = [
        Self::MacOs,
        Self::IpadOs,
        Self::Ios,
        Self::Classic,
        Self::Terminal,
        Self::Kiosk,
    ];

    pub const fn id(self) -> &'static str {
        match self {
            Self::MacOs => "macos",
            Self::IpadOs => "ipados",
            Self::Ios => "ios",
            Self::Classic => "classic",
            Self::Terminal => "terminal",
            Self::Kiosk => "kiosk",
        }
    }

    pub const fn name(self) -> &'static str {
        match self {
            Self::MacOs => "macOS Sequoia",
            Self::IpadOs => "iPadOS 18",
            Self::Ios => "iOS 18",
            Self::Classic => "Classic Taskbar",
            Self::Terminal => "TTY Console",
            Self::Kiosk => "Kiosk Signage",
        }
    }

    pub const fn description(self) -> &'static str {
        match self {
            Self::MacOs => "Top Menu Bar + Floating Dock + Traffic-Light Windows",
            Self::IpadOs => "Stage Manager Rail + Split View + Touch Dock + Home Bar",
            Self::Ios => "Dynamic Island + SpringBoard Widgets + App Switcher",
            Self::Classic => "Bottom Taskbar + Start Menu + Window Tabs",
            Self::Terminal => "Full-Screen Distraction-Free POSIX Shell",
            Self::Kiosk => "Full-Screen Fleet Digital Signage Display",
        }
    }

    pub const fn form_factor_name(self) -> &'static str {
        match self {
            Self::Ios => "phone",
            Self::IpadOs => "tablet",
            Self::Kiosk => "signage",
            Self::MacOs | Self::Classic | Self::Terminal => "desktop",
        }
    }

    /// Automatically chooses the optimal Apple OS shell for the physical display dimensions.
    /// Portrait or narrow mobile screens (h > w || w <= 640) boot directly into iOS 18.
    pub const fn detect_for_display(w: usize, h: usize) -> Self {
        if h > w || w <= 640 {
            Self::Ios
        } else if w <= 960 {
            Self::IpadOs
        } else {
            Self::MacOs
        }
    }

    pub fn from_str(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "macos" | "mac" | "aqua" | "desktop" => Some(Self::MacOs),
            "ipados" | "ipad" | "tablet" => Some(Self::IpadOs),
            "ios" | "iphone" | "phone" | "mobile" => Some(Self::Ios),
            "classic" | "win" | "taskbar" => Some(Self::Classic),
            "terminal" | "tty" | "cli" => Some(Self::Terminal),
            "kiosk" | "signage" => Some(Self::Kiosk),
            _ => None,
        }
    }

    pub const fn next_desktop(self) -> Self {
        match self {
            Self::MacOs => Self::IpadOs,
            Self::IpadOs => Self::Ios,
            Self::Ios => Self::Classic,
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
    pub z_order: [usize; APP_COUNT],
    pub menu_open: Option<usize>,
    pub spotlight_open: bool,
    pub control_center_open: bool,
    pub notif_center_open: bool,
    pub superdev_open: bool,
    pub mission_control_open: bool,
    pub active_space: usize,
    pub vkb_open: bool,
    pub ime_enabled: bool,
    pub ios_home_active: bool,
    pub ios_page: u8,
    pub ios_widget_page: u8,
    pub ios_edit_mode: bool,
    pub ios_edit_selected: Option<usize>,
    pub ios_order: [usize; APP_COUNT],
    pub superdev_peers: usize,
    pub dynamic_island_expanded: bool,
    pub ios_switcher_open: bool,
    pub ipados_split_active: bool,
    pub ipados_split_ratio_wide: bool,
    pub ipados_split_pct: u8,
    pub ipados_split_pair: Option<(usize, usize)>,
    pub notif_count: usize,
    pub island_alert_title: &'a str,
    pub now_playing_active: bool,
    pub now_playing_playing: bool,
    pub now_playing_title: &'a str,
    pub now_playing_sub: &'a str,
    pub now_playing_pct: usize,
    #[allow(dead_code)]
    pub cpu_cores: usize,
    #[allow(dead_code)]
    pub mem_used_pct: usize,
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
    NotifCenterToggle,
    SuperDeviceToggle,
    MissionControlToggle,
    VkbToggle,
    ImeToggle,
    LocaleToggle,
    ThemeCycle,
    UiCycle,
    DockOrTab(usize),
    DockTrash,
    HomeIndicator,
    DynamicIslandToggle,
    DynamicIslandPlayPause,
    DynamicIslandOpenMedia,
    IosSwitcherToggle,
    IosPageSelect(u8),
    IosWidgetCycle,
    IosEditToggle,
    SpringBoardEditSlot(usize),
    IpadSplitView,
    IpadSplitDivider,
    StageApp(usize),
    SwitchPlugin(UiPluginId),
    SpringBoardApp(usize),
    SpringBoardMusic,
    IosMusicPlayPause,
    IosMusicNext,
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
static IPADOS_PLUGIN: IpadOsPlugin = IpadOsPlugin;
static IOS_PLUGIN: IosPlugin = IosPlugin;
static CLASSIC_PLUGIN: ClassicPlugin = ClassicPlugin;
static TERMINAL_PLUGIN: TerminalPlugin = TerminalPlugin;
static KIOSK_PLUGIN: KioskPlugin = KioskPlugin;

/// Returns the active pluggable UI shell implementation for `id`.
pub fn get_plugin(id: UiPluginId) -> &'static dyn UiShellPlugin {
    match id {
        UiPluginId::MacOs => &MACOS_PLUGIN,
        UiPluginId::IpadOs => &IPADOS_PLUGIN,
        UiPluginId::Ios => &IOS_PLUGIN,
        UiPluginId::Classic => &CLASSIC_PLUGIN,
        UiPluginId::Terminal => &TERMINAL_PLUGIN,
        UiPluginId::Kiosk => &KIOSK_PLUGIN,
    }
}

pub struct MacOsPlugin;
pub struct IpadOsPlugin;
pub struct IosPlugin;
pub struct ClassicPlugin;
pub struct TerminalPlugin;
pub struct KioskPlugin;

/// Authentic macOS Sequoia / iPadOS 18 Apple HIG Dock order (Finder first on far left).
pub const DOCK_APP_ORDER: [usize; APP_COUNT] = [
    2,  // Finder
    9,  // Chrome
    10, // Messages / QQ
    11, // Media
    12, // Calendar
    3,  // Notes / TextEdit
    5,  // Paint
    4,  // Calculator
    6,  // App Store
    8,  // Home / IoT
    0,  // Activity Monitor
    1,  // Terminal
    7,  // Settings
];
pub const DOCK_SLOT_COUNT: usize = APP_COUNT + 1;
pub const DOCK_TRASH_SLOT: usize = APP_COUNT;

const DOCK_SEP_AFTER: usize = APP_COUNT - 1; // Divider between Settings (slot 12) and Sequoia Trash (slot 13)
const DOCK_SEP_W: usize = 12;

/// True when the framebuffer is naturally a portrait or compact smartphone screen.
#[inline]
pub const fn ios_is_native_portrait(w: usize, h: usize) -> bool {
    h > w || w <= 640
}

/// Computes the active iPhone viewport `(vx, vy, vw, vh)`:
/// - Full-bleed `(0, 0, w, h)` on native portrait/mobile displays (e.g. 544x960 on Android/QEMU).
/// - Centered iPhone 16 Pro frame (`430x764`) when previewing iOS on a wide desktop monitor.
pub fn ios_viewport(w: usize, h: usize) -> (usize, usize, usize, usize) {
    if ios_is_native_portrait(w, h) {
        (0, 0, w, h)
    } else {
        let vh = h.saturating_sub(36).clamp(520, 764);
        let vw = ((vh * 9) / 16).clamp(396, 444);
        let vx = w.saturating_sub(vw) / 2;
        let vy = h.saturating_sub(vh) / 2;
        (vx, vy, vw, vh)
    }
}

/// Computes the full-screen single-app window rectangle inside the active iOS viewport.
pub fn ios_app_rect(w: usize, h: usize) -> (usize, usize, usize, usize) {
    let (vx, vy, vw, vh) = ios_viewport(w, h);
    let top = vy + IOS_STATUS_H + IOS_APP_HEADER_H;
    let bot = vy + vh.saturating_sub(IOS_HOME_BAR_H);
    (
        vx + 4,
        top,
        vw.saturating_sub(8).max(200),
        bot.saturating_sub(top).max(160),
    )
}

pub(crate) fn draw_battery_icon(fb: &mut Framebuffer, x: usize, y: usize, pct: usize, fg: Color) {
    icons::draw_battery_icon_aa(fb, x, y, pct.min(100) as u8, fg);
}

/// Draws a miniature Apple vector keyboard outline glyph (rounded 16x10 frame with keycap dots).
pub(crate) fn draw_mini_keyboard_icon(fb: &mut Framebuffer, x: usize, y: usize, fg: Color) {
    icons::draw_mini_keyboard_icon_aa(fb, x, y, fg);
}

pub(crate) fn draw_signal_bars(fb: &mut Framebuffer, x: usize, y: usize, bars: u8, fg: Color) {
    icons::draw_signal_bars_aa(fb, x, y, bars, fg);
}

fn fit_str_px(s: &str, max_px: usize) -> StackBuf<48> {
    let mut out = StackBuf::<48>::new();
    let mut px = 0usize;
    for ch in s.chars() {
        let cw = if (ch as u32) <= 0x7E { 8 } else { 12 };
        if px + cw > max_px {
            break;
        }
        let _ = out.write_char(ch);
        px += cw;
    }
    out
}

/// Returns contextual macOS top menu bar titles (`6` app-specific menus after the Apple & App
/// menus) keyed by `active_idx` (`0=Monitor, 1=Terminal, 2=Finder, 3=TextEdit, 5=Paint,
/// 9=Browser/Chrome, 11=Media, ...`).
#[allow(dead_code)]
pub fn active_app_menu_labels(active_idx: usize) -> [&'static str; 6] {
    match active_idx {
        1 => [
            i18n::tr("Shell", "终端"),
            i18n::tr("Edit", "编辑"),
            i18n::tr("View", "显示"),
            i18n::tr("Profiles", "描述文件"),
            i18n::tr("Window", "窗口"),
            i18n::tr("Help", "帮助"),
        ],
        2 => [
            i18n::tr("File", "文件"),
            i18n::tr("Edit", "编辑"),
            i18n::tr("View", "显示"),
            i18n::tr("Go", "前往"),
            i18n::tr("Window", "窗口"),
            i18n::tr("Help", "帮助"),
        ],
        3 => [
            i18n::tr("File", "文件"),
            i18n::tr("Edit", "编辑"),
            i18n::tr("Format", "格式"),
            i18n::tr("View", "显示"),
            i18n::tr("Window", "窗口"),
            i18n::tr("Help", "帮助"),
        ],
        5 => [
            i18n::tr("File", "文件"),
            i18n::tr("Edit", "编辑"),
            i18n::tr("Tools", "工具"),
            i18n::tr("Color", "颜色"),
            i18n::tr("Window", "窗口"),
            i18n::tr("Help", "帮助"),
        ],
        9 => [
            i18n::tr("File", "文件"),
            i18n::tr("Edit", "编辑"),
            i18n::tr("View", "显示"),
            i18n::tr("History", "历史"),
            i18n::tr("Bookmarks", "书签"),
            i18n::tr("Window", "窗口"),
        ],
        11 => [
            i18n::tr("File", "文件"),
            i18n::tr("Edit", "编辑"),
            i18n::tr("Controls", "控制"),
            i18n::tr("View", "显示"),
            i18n::tr("Window", "窗口"),
            i18n::tr("Help", "帮助"),
        ],
        _ => [
            i18n::tr("File", "文件"),
            i18n::tr("Edit", "编辑"),
            i18n::tr("View", "显示"),
            i18n::tr("Go", "前往"),
            i18n::tr("Window", "窗口"),
            i18n::tr("Help", "帮助"),
        ],
    }
}

/// Computes dynamic pixel `(x, width)` slots for the full contextual macOS menu bar
/// (`[Apple, ActiveApp, menu0..menu5]`) using `active_app_menu_labels(active_idx)`.
#[allow(dead_code)]
pub fn macos_menu_layout_for_app(active_app_title: &str, active_idx: usize) -> [(usize, usize); 8] {
    let measure = |s: &str| -> usize { ttf::text_width_px(s, 13) };
    let labels = active_app_menu_labels(active_idx);
    let mut out = [(0usize, 0usize); 8];
    let x0 = 8usize;
    let w0 = 28usize;
    let x1 = x0 + w0 + 6;
    let w1 = (measure(active_app_title) + 18).clamp(64, 152);
    out[0] = (x0, w0);
    out[1] = (x1, w1);
    let mut cur_x = x1 + w1 + 4;
    for i in 0..6 {
        let w = (measure(labels[i]) + 16).max(38);
        out[i + 2] = (cur_x, w);
        cur_x += w + 2;
    }
    out
}

/// Computes dynamic pixel `(x, width)` slots for the 7 macOS Sequoia top menu bar items
/// (`Apple | ActiveApp | File | Edit | View | Window | UI`) using TrueType metrics when loaded.
#[allow(dead_code)]
pub fn macos_menu_layout_7(active_app_title: &str) -> [(usize, usize); 7] {
    let measure = |s: &str| -> usize { ttf::text_width_px(s, 13) };
    let x0 = 8usize;
    let w0 = 28usize;
    let x1 = x0 + w0 + 6;
    let w1 = (measure(active_app_title) + 18).clamp(64, 152);
    let x2 = x1 + w1 + 4;
    let w2 = (measure(i18n::tr("File", "文件")) + 16).max(38);
    let x3 = x2 + w2 + 2;
    let w3 = (measure(i18n::tr("Edit", "编辑")) + 16).max(38);
    let x4 = x3 + w3 + 2;
    let w4 = (measure(i18n::tr("View", "显示")) + 16).max(38);
    let x5 = x4 + w4 + 2;
    let w5 = (measure(i18n::tr("Window", "窗口")) + 16).max(46);
    let x6 = x5 + w5 + 2;
    let w6 = (measure(i18n::tr("UI", "界面")) + 16).max(36);
    [(x0, w0), (x1, w1), (x2, w2), (x3, w3), (x4, w4), (x5, w5), (x6, w6)]
}

/// Computes dynamic pixel `(x, width)` slots for the 5 macOS top menu bar items (zero CJK clipping).
#[allow(dead_code)]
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
    clock_w: usize,
    cc_x: usize,
    cc_w: usize,
    find_x: usize,
    find_w: usize,
    dt_x: usize,
    dt_w: usize,
    lang_x: usize,
    lang_w: usize,
    wifi_x: usize,
    ns_x: Option<usize>,
    dnd_x: Option<usize>,
    left_edge: usize,
    space_x: usize,
    space_w: usize,
}

fn macos_tray_layout(w: usize, focus_dnd: bool, night_shift: bool) -> TrayLayout {
    let clock_w = 46usize;
    let clock_x = w.saturating_sub(clock_w + 12);
    let cc_w = 24usize;
    let cc_x = clock_x.saturating_sub(cc_w + 8);
    let find_w = 24usize;
    let find_x = cc_x.saturating_sub(find_w + 6);
    let dt_w = 24usize;
    let dt_x = find_x.saturating_sub(dt_w + 6);
    let lang_w = 28usize;
    let lang_x = dt_x.saturating_sub(lang_w + 6);
    let wifi_x = lang_x.saturating_sub(24);
    let mut left_cur = wifi_x.saturating_sub(3);
    let ns_x = if night_shift {
        left_cur = left_cur.saturating_sub(22);
        Some(left_cur)
    } else {
        None
    };
    let dnd_x = if focus_dnd {
        left_cur = left_cur.saturating_sub(22);
        Some(left_cur)
    } else {
        None
    };
    let space_w = 32usize;
    let space_x = left_cur.saturating_sub(space_w + 6);
    TrayLayout {
        clock_x,
        clock_w,
        cc_x,
        cc_w,
        find_x,
        find_w,
        dt_x,
        dt_w,
        lang_x,
        lang_w,
        wifi_x,
        ns_x,
        dnd_x,
        left_edge: left_cur,
        space_x,
        space_w,
    }
}

#[inline]
const fn dock_sep_extra(gap: usize) -> usize {
    // Guarantees `gap + sep_extra` is always even so the vertical translucent glass divider
    // has strictly equal horizontal padding on both sides (Main Apps <-> Sequoia Trash).
    if gap % 2 == 0 {
        DOCK_SEP_W
    } else {
        DOCK_SEP_W + 1
    }
}

fn macos_dock_geom(w: usize, h: usize) -> (usize, usize, usize, usize, usize, usize) {
    let tile = if w >= 2560 {
        52usize
    } else if w >= 800 {
        42usize
    } else {
        ((w.saturating_sub(92)) / DOCK_SLOT_COUNT).clamp(24, 38)
    };
    let gap = if w >= 2560 {
        10usize
    } else if w >= 800 {
        7usize
    } else {
        4usize
    };
    let pad = 12usize;
    let sep_extra = dock_sep_extra(gap);
    let dock_w = DOCK_SLOT_COUNT * tile + (DOCK_SLOT_COUNT - 1) * gap + sep_extra + pad * 2;
    let dock_h = tile + 18;
    let dock_x = w.saturating_sub(dock_w) / 2;
    let dock_y = h.saturating_sub(dock_h + 6);
    (dock_x, dock_y, dock_w, dock_h, tile, gap)
}

#[inline]
fn dock_tile_x_pad(dock_x: usize, pad: usize, tile: usize, gap: usize, slot: usize) -> usize {
    let sep_off = if slot > DOCK_SEP_AFTER {
        dock_sep_extra(gap)
    } else {
        0
    };
    dock_x + pad + slot * (tile + gap) + sep_off
}

/// Pure-integer continuous parabolic magnification wave for macOS Dock icons.
/// Influence radius `R = (26 * base_tile) / 10`; `mag_px = (MAX_MAG * (R - dx)^2) / R^2`.
#[inline]
fn dock_parabolic_mag(dx: usize, base_tile: usize) -> usize {
    let r = ((base_tile * 26) / 10).max(1);
    if dx >= r {
        return 0;
    }
    let max_mag = ((base_tile * 12 + 21) / 42).clamp(6, 16);
    let t = (r - dx) as u64;
    let r_sq = (r as u64) * (r as u64);
    ((max_mag as u64 * t * t + r_sq / 2) / r_sq) as usize
}

struct MacOsDockLayout {
    dock_x: usize,
    dock_y: usize,
    dock_w: usize,
    dock_h: usize,
    tile: usize,
    sep_x: usize,
    icon_x: [usize; DOCK_SLOT_COUNT],
    icon_sz: [usize; DOCK_SLOT_COUNT],
    icon_cx: [usize; DOCK_SLOT_COUNT],
    mags: [usize; DOCK_SLOT_COUNT],
    hovered_idx: Option<usize>,
}

fn compute_macos_dock_layout(w: usize, h: usize, mouse_pos: (usize, usize)) -> MacOsDockLayout {
    let (base_dock_x, dock_y, base_dock_w, dock_h, tile, gap) = macos_dock_geom(w, h);
    let pad = 12usize;
    let sep_extra = dock_sep_extra(gap);
    let (mx, my) = mouse_pos;
    let in_hover_zone = my >= dock_y.saturating_sub(18)
        && my < dock_y + dock_h + 4
        && mx >= base_dock_x.saturating_sub(24)
        && mx < base_dock_x + base_dock_w + 24;

    let mut mags = [0usize; DOCK_SLOT_COUNT];
    if in_hover_zone {
        for (slot, slot_mag) in mags.iter_mut().enumerate() {
            let base_cx = dock_tile_x_pad(base_dock_x, pad, tile, gap, slot) + tile / 2;
            *slot_mag = dock_parabolic_mag(mx.abs_diff(base_cx), tile);
        }
    }

    let raw_extra: usize = mags.iter().sum();
    let max_dock_w = w.saturating_sub(16).max(base_dock_w);
    let avail_extra = max_dock_w.saturating_sub(base_dock_w);
    if raw_extra > avail_extra && raw_extra > 0 {
        for slot_mag in mags.iter_mut() {
            *slot_mag = (*slot_mag * avail_extra) / raw_extra;
        }
    }

    let total_extra: usize = mags.iter().sum();
    let dock_w = base_dock_w + total_extra;
    let dock_x = w.saturating_sub(dock_w) / 2;

    let mut icon_x = [0usize; DOCK_SLOT_COUNT];
    let mut icon_sz = [tile; DOCK_SLOT_COUNT];
    let mut icon_cx = [0usize; DOCK_SLOT_COUNT];
    let mut cur_x = dock_x + pad;
    for slot in 0..DOCK_SLOT_COUNT {
        let sz = tile + mags[slot];
        icon_x[slot] = cur_x;
        icon_sz[slot] = sz;
        icon_cx[slot] = cur_x + sz / 2;
        cur_x += sz + gap;
        if slot == DOCK_SEP_AFTER {
            cur_x += sep_extra;
        }
    }

    let left_end = icon_x[DOCK_SEP_AFTER] + icon_sz[DOCK_SEP_AFTER];
    let right_start = icon_x[DOCK_SEP_AFTER + 1];
    let sep_x = left_end + right_start.saturating_sub(left_end).saturating_sub(2) / 2;

    let mut hovered_idx = None;
    if in_hover_zone && mx >= dock_x && mx < dock_x + dock_w {
        for slot in 0..DOCK_SLOT_COUNT {
            if mx >= icon_x[slot].saturating_sub(gap / 2)
                && mx < icon_x[slot] + icon_sz[slot] + (gap + 1) / 2
            {
                hovered_idx = Some(slot);
                break;
            }
        }
    }

    MacOsDockLayout {
        dock_x,
        dock_y,
        dock_w,
        dock_h,
        tile,
        sep_x,
        icon_x,
        icon_sz,
        icon_cx,
        mags,
        hovered_idx,
    }
}

/// Unified Apple crisp frosted-white circular 4px Dock running indicator dot (open apps only).
fn draw_dock_running_dot(
    fb: &mut Framebuffer,
    cx: usize,
    dot_cy: usize,
    active: bool,
    open: bool,
    is_light: bool,
) {
    if !open {
        return;
    }
    let dot_cx2 = cx as isize * 2;
    let dot_cy2 = dot_cy as isize * 2;
    if !is_light {
        fb.draw_circle_aa_alpha(dot_cx2, dot_cy2 + 2, 5, Color::rgb(0, 0, 0), 68);
    }
    if active {
        fb.draw_circle_aa_alpha(
            dot_cx2,
            dot_cy2,
            4,
            if is_light {
                Color::rgb(24, 28, 38)
            } else {
                Color::rgb(252, 254, 255)
            },
            if is_light { 246 } else { 252 },
        );
    } else {
        fb.draw_circle_aa_alpha(
            dot_cx2,
            dot_cy2,
            4,
            if is_light {
                Color::rgb(42, 48, 62)
            } else {
                Color::rgb(244, 248, 255)
            },
            if is_light { 222 } else { 236 },
        );
    }
}

fn draw_ttf_str_alpha(
    fb: &mut Framebuffer,
    x: usize,
    y: usize,
    text: &str,
    px_size: u16,
    color: Color,
    alpha: u8,
    max_w: usize,
) {
    if alpha == 0 || max_w == 0 {
        return;
    }
    let fb_w = fb.width() as i32;
    let fb_h = fb.height() as i32;
    let limit_x = (x + max_w) as i32;
    if ttf::info().is_some() || ttf::has_cjk_ttf() {
        let mut pen_x = x as i32;
        for ch in text.chars() {
            if pen_x >= limit_x {
                break;
            }
            if let Some(g) = ttf::get_glyph(ch, px_size) {
                if pen_x + g.advance > limit_x {
                    break;
                }
                let gx0 = pen_x + g.offset_x;
                let gy0 = (y as i32) + g.offset_y;
                for row in 0..g.height {
                    let dy = gy0 + row as i32;
                    if dy < 0 || dy >= fb_h {
                        continue;
                    }
                    for col in 0..g.width {
                        let a = g.alpha[row * g.width + col];
                        if a == 0 {
                            continue;
                        }
                        let eff = (((a as u16) * (alpha as u16) + 127) / 255) as u8;
                        if eff == 0 {
                            continue;
                        }
                        let dx = gx0 + col as i32;
                        if dx >= 0 && dx < fb_w && dx < limit_x {
                            fb.blend_pixel(dx as usize, dy as usize, color, eff);
                        }
                    }
                }
                pen_x += g.advance;
            } else {
                pen_x += font::char_width(ch) as i32;
            }
        }
        return;
    }
    let mut pen_x = x;
    let max_end = x + max_w;
    for ch in text.chars() {
        let cw = font::char_width(ch);
        if pen_x + cw > max_end {
            break;
        }
        if (ch as u32) <= 0x7E {
            let bits = font::glyph(ch);
            for (row, &mask) in bits.iter().enumerate() {
                for col in 0..8usize {
                    if (mask & (0x80 >> col)) != 0 {
                        fb.blend_pixel(pen_x + col, y + row, color, alpha);
                    }
                }
            }
        }
        pen_x += cw;
    }
}

fn draw_menubar_text(
    fb: &mut Framebuffer,
    x: usize,
    y: usize,
    text: &str,
    fg: Color,
    max_w: usize,
    is_light: bool,
    open: bool,
    bold: bool,
) {
    if is_light && !open {
        ttf::draw_str(fb, x, y, text, 13, fg, max_w);
    } else {
        ttf::draw_str_shadowed(fb, x, y, text, 13, fg, 120, max_w);
    }
    if bold {
        draw_ttf_str_alpha(fb, x + 1, y, text, 13, fg, 95, max_w.saturating_sub(1));
    }
}

/// Redraws ONLY the macOS frosted-glass top menu bar by restoring the pristine wallpaper strip
/// behind `(0, 0, w, MACOS_MENU_BAR_H)` first (prevents compounding blur on clock ticks).
pub fn draw_macos_menubar_only(fb: &mut Framebuffer, ctx: &UiChromeContext<'_>) {
    let w = ctx.screen_w;
    let h = ctx.screen_h;
    let pal = ctx.pal;
    let is_light = ctx.theme == Theme::Light;
    let (mx_ptr, my_ptr) = ctx.mouse_pos;
    let in_bar = my_ptr < MACOS_MENU_BAR_H;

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

    fb.draw_glass_panel(
        0,
        0,
        w,
        MACOS_MENU_BAR_H,
        0,
        pal.bar_bg,
        if is_light { 136 } else { 108 },
        pal.bar_border,
        0,
        false,
    );
    fb.fill_rect_alpha(
        0,
        MACOS_MENU_BAR_H - 1,
        w,
        1,
        if is_light {
            pal.bar_border
        } else {
            color::WHITE
        },
        if is_light { 48 } else { 34 },
    );

    let (focus_dnd, night_shift) = read_tray_indicators();
    let slots = macos_menu_layout_7(ctx.active_app_title);
    let tray = macos_tray_layout(w, focus_dnd, night_shift);
    let labels: [&str; 7] = [
        "",
        ctx.active_app_title,
        i18n::tr("File", "文件"),
        i18n::tr("Edit", "编辑"),
        i18n::tr("View", "显示"),
        i18n::tr("Window", "窗口"),
        i18n::tr("UI", "界面"),
    ];
    let text_col = if is_light {
        pal.text_primary
    } else {
        color::WHITE
    };
    let menu_col = if is_light {
        Color::rgb(42, 46, 56)
    } else {
        Color::rgb(236, 240, 248)
    };
    let hover_col = if is_light {
        Color::rgb(0, 0, 0)
    } else {
        color::WHITE
    };
    let hover_alpha = if is_light { 22u8 } else { 30u8 };
    let use_ttf = ttf::info().is_some() || ttf::has_cjk_ttf();
    let ly = if use_ttf { 7usize } else { 9usize };

    let mut min_left = slots[0].0 + slots[0].1 + 8;
    for (idx, &(mx, mw)) in slots.iter().enumerate() {
        if mx + mw >= tray.left_edge.saturating_sub(12) {
            continue;
        }
        min_left = mx + mw + 8;
        let open = ctx.menu_open == Some(idx);
        let hovered = in_bar && mx_ptr >= mx && mx_ptr < mx + mw;
        if open {
            fb.fill_rounded_rect_alpha(mx, 3, mw, MACOS_MENU_BAR_H - 6, 5, pal.accent, 228);
        } else if hovered {
            fb.fill_rounded_rect_alpha(mx, 3, mw, MACOS_MENU_BAR_H - 6, 5, hover_col, hover_alpha);
        }
        if idx == 0 {
            let em_col = if open { color::WHITE } else { text_col };
            // Optically center 16px emblem (`oy = y - 1` -> rows `5..21` inside 26px bar)
            icons::draw_wmos_emblem(fb, mx + (mw.saturating_sub(14)) / 2, 6, em_col);
        } else {
            let is_active_app = idx == 1;
            let fg = if open {
                color::WHITE
            } else if is_active_app {
                text_col
            } else {
                menu_col
            };
            draw_menubar_text(
                fb,
                mx + 8,
                ly,
                labels[idx],
                fg,
                mw.saturating_sub(12),
                is_light,
                open,
                is_active_app,
            );
        }
    }

    if tray.space_x > min_left {
        let (airdrop_on, rec_on) = read_tray_suite_indicators();
        let mut badge_x = tray.space_x;
        if rec_on && badge_x > min_left + 22 {
            badge_x = badge_x.saturating_sub(22);
            fb.fill_rounded_rect_alpha(
                badge_x,
                5,
                16,
                MACOS_MENU_BAR_H - 10,
                7,
                Color::rgb(255, 59, 48),
                215,
            );
            fb.draw_circle_aa(
                (badge_x + 8) as isize * 2,
                (MACOS_MENU_BAR_H / 2) as isize * 2,
                6,
                color::WHITE,
            );
        }
        if airdrop_on && badge_x > min_left + 22 {
            badge_x = badge_x.saturating_sub(22);
            fb.fill_rounded_rect_alpha(
                badge_x,
                4,
                18,
                MACOS_MENU_BAR_H - 8,
                5,
                Color::rgb(10, 132, 255),
                48,
            );
            icons::draw_suite_icon_aa(fb, badge_x + 3, 7, 12, 10);
        }

        let icon_col = if is_light {
            pal.text_primary
        } else {
            color::WHITE
        };
        let sp_hovered = in_bar && mx_ptr >= tray.space_x && mx_ptr < tray.space_x + tray.space_w;
        if ctx.mission_control_open {
            fb.fill_rounded_rect_alpha(
                tray.space_x,
                3,
                tray.space_w,
                MACOS_MENU_BAR_H - 6,
                5,
                pal.accent,
                225,
            );
        } else if sp_hovered {
            fb.fill_rounded_rect_alpha(
                tray.space_x,
                3,
                tray.space_w,
                MACOS_MENU_BAR_H - 6,
                5,
                hover_col,
                hover_alpha,
            );
        }
        let sp_lbl = match (i18n::is_zh(), ctx.active_space) {
            (true, 0) => "桌1",
            (true, 1) => "桌2",
            (true, 2) => "桌3",
            (true, _) => "桌4",
            (false, 0) => "S1",
            (false, 1) => "S2",
            (false, 2) => "S3",
            (false, _) => "S4",
        };
        let sp_tw = ttf::text_width_px(sp_lbl, 12);
        let sp_tx = tray.space_x + tray.space_w.saturating_sub(sp_tw) / 2;
        let sp_fg = if ctx.mission_control_open {
            color::WHITE
        } else {
            icon_col
        };
        let tray_ty = if use_ttf { 7usize } else { 9usize };
        if is_light && !ctx.mission_control_open {
            ttf::draw_str(fb, sp_tx, tray_ty, sp_lbl, 12, sp_fg, tray.space_w);
        } else {
            ttf::draw_str_shadowed(fb, sp_tx, tray_ty, sp_lbl, 12, sp_fg, 110, tray.space_w);
        }
    }

    if let Some(dx) = tray.dnd_x {
        if dx > min_left {
            let dnd_hov = in_bar && mx_ptr >= dx && mx_ptr < dx + 20;
            fb.fill_rounded_rect_alpha(
                dx,
                4,
                20,
                MACOS_MENU_BAR_H - 8,
                5,
                Color::rgb(99, 102, 241),
                if dnd_hov { 68 } else { 38 },
            );
            icons::draw_moon_icon_aa(
                fb,
                dx + 3,
                6,
                14,
                if is_light {
                    Color::rgb(88, 86, 214)
                } else {
                    Color::rgb(176, 174, 255)
                },
            );
        }
    }

    if let Some(nx) = tray.ns_x {
        if nx > min_left {
            let ns_hov = in_bar && mx_ptr >= nx && mx_ptr < nx + 20;
            fb.fill_rounded_rect_alpha(
                nx,
                4,
                20,
                MACOS_MENU_BAR_H - 8,
                5,
                Color::rgb(251, 146, 60),
                if ns_hov { 68 } else { 38 },
            );
            icons::draw_nightshift_icon_aa(
                fb,
                nx + 3,
                6,
                14,
                if is_light {
                    Color::rgb(217, 119, 6)
                } else {
                    Color::rgb(253, 186, 116)
                },
            );
        }
    }

    if tray.wifi_x > min_left {
        let icon_col = if is_light {
            pal.text_primary
        } else {
            color::WHITE
        };
        let wifi_box_x = tray.wifi_x.saturating_sub(3);
        let wifi_box_w = tray.lang_x.saturating_sub(wifi_box_x).min(22);
        let wifi_hovered = in_bar && mx_ptr >= wifi_box_x && mx_ptr < wifi_box_x + wifi_box_w;
        if wifi_hovered {
            fb.fill_rounded_rect_alpha(
                wifi_box_x,
                3,
                wifi_box_w,
                MACOS_MENU_BAR_H - 6,
                5,
                hover_col,
                hover_alpha,
            );
        }
        let net_active = net::is_up() || httpd::is_enabled();
        icons::draw_wifi_icon(fb, tray.wifi_x, 8, net_active, icon_col);

        let lang_hovered = in_bar && mx_ptr >= tray.lang_x && mx_ptr < tray.lang_x + tray.lang_w;
        let pill_x = tray.lang_x + 1;
        let pill_y = 4usize;
        let pill_w = tray.lang_w.saturating_sub(2);
        let pill_h = MACOS_MENU_BAR_H - 8;
        if ctx.ime_enabled {
            fb.fill_rounded_rect_alpha(
                pill_x,
                pill_y,
                pill_w,
                pill_h,
                5,
                Color::rgb(16, 185, 129),
                220,
            );
            fb.draw_rounded_rect_outline_alpha(pill_x, pill_y, pill_w, pill_h, 5, color::WHITE, 52);
        } else {
            let pill_fill_a = if lang_hovered {
                hover_alpha
            } else if is_light {
                12
            } else {
                16
            };
            fb.fill_rounded_rect_alpha(pill_x, pill_y, pill_w, pill_h, 5, hover_col, pill_fill_a);
            fb.draw_rounded_rect_outline_alpha(pill_x, pill_y, pill_w, pill_h, 5, hover_col, 42);
        }
        let lang_lbl = if ctx.ime_enabled {
            "拼"
        } else {
            i18n::current().short_tag()
        };
        let lang_tw = ttf::text_width_px(lang_lbl, 12);
        let lang_tx = pill_x + pill_w.saturating_sub(lang_tw) / 2;
        let lang_fg = if ctx.ime_enabled {
            color::WHITE
        } else {
            icon_col
        };
        let tray_ty = if use_ttf { pill_y + 3 } else { pill_y + 5 };
        if is_light && !ctx.ime_enabled {
            ttf::draw_str(fb, lang_tx, tray_ty, lang_lbl, 12, lang_fg, pill_w);
        } else {
            ttf::draw_str_shadowed(fb, lang_tx, tray_ty, lang_lbl, 12, lang_fg, 110, pill_w);
        }

        let dt_hovered = in_bar && mx_ptr >= tray.dt_x && mx_ptr < tray.dt_x + tray.dt_w;
        if dt_hovered {
            fb.fill_rounded_rect_alpha(
                tray.dt_x,
                3,
                tray.dt_w,
                MACOS_MENU_BAR_H - 6,
                5,
                hover_col,
                hover_alpha,
            );
        }
        icons::draw_desktop_mini_icon(fb, tray.dt_x + 5, 8, icon_col);

        let find_hovered = in_bar && mx_ptr >= tray.find_x && mx_ptr < tray.find_x + tray.find_w;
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
        } else if find_hovered {
            fb.fill_rounded_rect_alpha(
                tray.find_x,
                3,
                tray.find_w,
                MACOS_MENU_BAR_H - 6,
                5,
                hover_col,
                hover_alpha,
            );
        }
        icons::draw_search_icon(
            fb,
            tray.find_x + 6,
            7,
            if ctx.spotlight_open {
                color::WHITE
            } else {
                icon_col
            },
        );

        let cc_hovered = in_bar && mx_ptr >= tray.cc_x && mx_ptr < tray.cc_x + tray.cc_w;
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
        } else if cc_hovered {
            fb.fill_rounded_rect_alpha(
                tray.cc_x,
                3,
                tray.cc_w,
                MACOS_MENU_BAR_H - 6,
                5,
                hover_col,
                hover_alpha,
            );
        }
        icons::draw_cc_icon(
            fb,
            tray.cc_x + 5,
            7,
            if ctx.control_center_open {
                color::WHITE
            } else {
                icon_col
            },
        );
    }

    // Clean Apple HH:MM clock with comfortable 12px right-edge padding
    let dt = rtc::read();
    let mut clk = StackBuf::<16>::new();
    let _ = write!(clk, "{:02}:{:02}", dt.hour, dt.minute);
    if tray.clock_x > min_left {
        let clk_hovered = in_bar && mx_ptr >= tray.clock_x.saturating_sub(4);
        if ctx.notif_center_open {
            fb.fill_rounded_rect_alpha(
                tray.clock_x.saturating_sub(4),
                3,
                tray.clock_w + 8,
                MACOS_MENU_BAR_H - 6,
                5,
                pal.accent,
                225,
            );
        } else if clk_hovered {
            fb.fill_rounded_rect_alpha(
                tray.clock_x.saturating_sub(4),
                3,
                tray.clock_w + 8,
                MACOS_MENU_BAR_H - 6,
                5,
                hover_col,
                hover_alpha,
            );
        }
        let clk_tw = ttf::text_width_px(clk.as_str(), 13);
        let clk_draw_x = tray.clock_x + tray.clock_w.saturating_sub(clk_tw);
        if is_light && !ctx.notif_center_open {
            ttf::draw_str(fb, clk_draw_x, ly, clk.as_str(), 13, pal.text_primary, tray.clock_w);
        } else {
            ttf::draw_str_shadowed(fb, clk_draw_x, ly, clk.as_str(), 13, color::WHITE, 128, tray.clock_w);
        }
        if ctx.notif_count > 0 && !ctx.notif_center_open {
            fb.draw_circle_aa(
                (tray.clock_x + tray.clock_w + 4) as isize * 2,
                7 * 2,
                3,
                pal.accent_bright,
            );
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
        if !wallpaper::render_to(fb, 0, 0, ctx.screen_w, ctx.screen_h) {
            fb.fill_gradient_v(
                0,
                0,
                ctx.screen_w,
                ctx.screen_h,
                ctx.pal.desktop_top,
                ctx.pal.desktop_bottom,
            );
        }
        let is_light = ctx.theme == Theme::Light;
        wallpaper::draw_protective_scrim(
            fb,
            MACOS_MENU_BAR_H + 18,
            if is_light { 16 } else { 44 },
            MACOS_DOCK_AREA_H + 24,
            if is_light { 22 } else { 56 },
        );
    }

    fn draw_chrome(&self, fb: &mut Framebuffer, ctx: &UiChromeContext<'_>) {
        let w = ctx.screen_w;
        let h = ctx.screen_h;
        let pal = ctx.pal;
        let is_light = ctx.theme == Theme::Light;

        draw_macos_menubar_only(fb, ctx);

        let layout = compute_macos_dock_layout(w, h, ctx.mouse_pos);
        let (pressed_idx, bounce_idx, bounce_phase) = read_dock_feedback();
        let dock_x = layout.dock_x;
        let dock_y = layout.dock_y;
        let dock_w = layout.dock_w;
        let dock_h = layout.dock_h;

        fb.draw_soft_shadow(dock_x, dock_y, dock_w, dock_h, 18, 14, 6, 132);
        fb.draw_glass_panel(
            dock_x,
            dock_y,
            dock_w,
            dock_h,
            18,
            pal.dock_bg,
            if is_light { 126 } else { 96 },
            color::WHITE,
            if is_light { 92 } else { 38 },
            true,
        );

        // Crisp 1px vertical translucent glass divider (28% alpha) between Main Apps and Sequoia Trash
        fb.fill_rect_alpha(
            layout.sep_x,
            dock_y + 10,
            1,
            dock_h.saturating_sub(20),
            if is_light {
                Color::rgb(48, 54, 68)
            } else {
                color::WHITE
            },
            72,
        );

        let trash_count = crate::fs::trash_count();

        // Paint slots ordered by ascending magnification so higher-lifted icons layer cleanly last
        let mut draw_order: [usize; DOCK_SLOT_COUNT] =
            [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13];
        for i in 1..DOCK_SLOT_COUNT {
            let key = draw_order[i];
            let key_mag = layout.mags[key];
            let mut j = i;
            while j > 0 && layout.mags[draw_order[j - 1]] > key_mag {
                draw_order[j] = draw_order[j - 1];
                j -= 1;
            }
            draw_order[j] = key;
        }

        let mut hovered_tip: Option<(usize, usize, usize)> = None;
        for &slot in &draw_order {
            let mag = layout.mags[slot];
            let lift = (mag * 11) / 10;
            let hovered = layout.hovered_idx == Some(slot);
            let mut draw_sz = layout.icon_sz[slot];
            let mut draw_x = layout.icon_x[slot];
            let base_ty = dock_y + 5;
            let mut draw_y = base_ty.saturating_sub(lift);

            let is_trash = slot == DOCK_TRASH_SLOT;
            let feedback_id = if is_trash {
                DOCK_TRASH_SLOT
            } else {
                DOCK_APP_ORDER[slot]
            };

            if pressed_idx == Some(feedback_id) {
                draw_sz = draw_sz.saturating_sub(2).max(16);
                draw_x += 1;
                draw_y += 2;
            }
            if bounce_idx == Some(feedback_id) {
                let bounce_y = DOCK_BOUNCE_CURVE[(bounce_phase as usize).min(5)];
                draw_y = draw_y.saturating_sub(bounce_y);
            }

            let active = !is_trash
                && ctx.open_mask[DOCK_APP_ORDER[slot]]
                && ctx.active_idx == DOCK_APP_ORDER[slot];
            let r = (draw_sz * 24 / 100).max(5);

            if lift > 0 || bounce_idx == Some(feedback_id) {
                let eff_lift = lift.max(if bounce_idx == Some(feedback_id) { 6 } else { 0 });
                fb.draw_soft_shadow(
                    draw_x,
                    draw_y + 2,
                    draw_sz,
                    draw_sz,
                    r,
                    (6 + eff_lift).min(16),
                    3 + eff_lift / 3,
                    (56 + eff_lift * 5).min(116) as u8,
                );
            }
            if hovered {
                fb.fill_squircle_alpha(
                    draw_x.saturating_sub(2),
                    draw_y.saturating_sub(2),
                    draw_sz + 4,
                    draw_sz + 4,
                    r + 1,
                    color::WHITE,
                    36,
                );
                hovered_tip = Some((slot, layout.icon_cx[slot], draw_y));
            }
            if is_trash {
                icons::draw_dock_trash_icon(fb, draw_x, draw_y, draw_sz, trash_count);
            } else {
                let app_idx = DOCK_APP_ORDER[slot];
                icons::draw_dock_icon(fb, draw_x, draw_y, draw_sz, app_idx);
                if active && !hovered {
                    fb.draw_squircle_rim_aa(draw_x, draw_y, draw_sz, draw_sz, r, color::WHITE, 52);
                }
            }
        }

        // Unified Apple crisp frosted-white circular 4px running indicator dots (strictly open apps)
        let dot_cy = dock_y + layout.tile + 12;
        for slot in 0..APP_COUNT {
            let app_idx = DOCK_APP_ORDER[slot];
            let active = ctx.open_mask[app_idx] && ctx.active_idx == app_idx;
            draw_dock_running_dot(
                fb,
                layout.icon_cx[slot],
                dot_cy,
                active,
                ctx.open_mask[app_idx],
                is_light,
            );
        }

        // Authentic Apple frosted pill tooltip positioned cleanly above the elevated icon
        if let Some((slot, cx, icon_top_y)) = hovered_tip {
            let tip_bottom = icon_top_y.saturating_sub(6).min(dock_y.saturating_sub(6));
            let label = if slot == DOCK_TRASH_SLOT {
                i18n::tr("Trash", "废纸篓")
            } else {
                short_app_label(DOCK_APP_ORDER[slot])
            };
            fb.draw_apple_tooltip(cx, tip_bottom, label, !is_light);
        }
    }

    fn hit_test_chrome(&self, mx: usize, my: usize, ctx: &UiChromeContext<'_>) -> ChromeHit {
        let w = ctx.screen_w;
        let h = ctx.screen_h;
        if my < MACOS_MENU_BAR_H {
            let (focus_dnd, night_shift) = read_tray_indicators();
            let slots = macos_menu_layout_7(ctx.active_app_title);
            let tray = macos_tray_layout(w, focus_dnd, night_shift);
            let mut min_left = slots[0].0 + slots[0].1 + 8;
            for &(x0, mw) in &slots {
                if x0 + mw < tray.left_edge.saturating_sub(12) {
                    min_left = x0 + mw + 8;
                }
            }
            if tray.clock_x > min_left && mx >= tray.clock_x.saturating_sub(4) {
                return ChromeHit::NotifCenterToggle;
            }
            if tray.space_x > min_left && mx >= tray.space_x && mx < tray.space_x + tray.space_w {
                return ChromeHit::MissionControlToggle;
            }
            if let Some(dx) = tray.dnd_x {
                if dx > min_left && mx >= dx && mx < dx + 20 {
                    return ChromeHit::ControlCenterToggle;
                }
            }
            if let Some(nx) = tray.ns_x {
                if nx > min_left && mx >= nx && mx < nx + 20 {
                    return ChromeHit::ControlCenterToggle;
                }
            }
            if tray.wifi_x > min_left {
                if mx >= tray.wifi_x.saturating_sub(3) && mx < tray.lang_x {
                    return ChromeHit::ControlCenterToggle;
                }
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
                if x0 + mw >= tray.left_edge.saturating_sub(12) {
                    continue;
                }
                if mx >= x0 && mx < x0 + mw {
                    return ChromeHit::MenuToggle(idx);
                }
            }
            return ChromeHit::None;
        }

        let layout = compute_macos_dock_layout(w, h, ctx.mouse_pos);
        if mx >= layout.dock_x
            && mx < layout.dock_x + layout.dock_w
            && my >= layout.dock_y.saturating_sub(18)
            && my < layout.dock_y + layout.dock_h
        {
            for slot in 0..DOCK_SLOT_COUNT {
                if mx >= layout.icon_x[slot] && mx < layout.icon_x[slot] + layout.icon_sz[slot] {
                    let lift = (layout.mags[slot] * 11) / 10;
                    let top_hit = (layout.dock_y + 5).saturating_sub(lift + 2);
                    if my >= top_hit {
                        return if slot == DOCK_TRASH_SLOT {
                            ChromeHit::DockTrash
                        } else {
                            ChromeHit::DockOrTab(DOCK_APP_ORDER[slot])
                        };
                    }
                }
            }
        }
        ChromeHit::None
    }
}

// ============================================================================
// iPadOS 18 Tablet Shell (Stage Manager + Split View + Touch Dock + Home Bar)
// ============================================================================

fn ipados_stage_apps(ctx: &UiChromeContext<'_>) -> [usize; 4] {
    let mut out = [9usize, 6, 2, 10];
    let mut n = 0usize;
    // Prefer off-stage (minimized/shelved) apps first so Stage Manager never duplicates on-stage Split View apps
    for &idx in ctx.z_order.iter().rev() {
        if !ctx.open_mask[idx] && ctx.min_mask[idx] {
            out[n] = idx;
            n += 1;
            if n == 4 {
                return out;
            }
        }
    }
    const FALLBACK: [usize; 8] = [9, 6, 2, 10, 11, 1, 7, 0];
    for &cand in &FALLBACK {
        if ctx.open_mask[cand] || out[..n].contains(&cand) {
            continue;
        }
        out[n] = cand;
        n += 1;
        if n == 4 {
            break;
        }
    }
    out
}

struct IpadStatusLayout {
    bat_x: usize,
    pct_x: usize,
    cc_x: usize,
    find_x: usize,
    lang_x: usize,
    kb_x: usize,
    wifi_x: usize,
    split_x: usize,
    split_w: usize,
    split_lbl: &'static str,
}

fn ipados_status_layout(w: usize) -> IpadStatusLayout {
    let bat_x = w.saturating_sub(36);
    let pct_x = bat_x.saturating_sub(36);
    let cc_x = pct_x.saturating_sub(28);
    let find_x = cc_x.saturating_sub(26);
    let lang_x = find_x.saturating_sub(28);
    let kb_x = lang_x.saturating_sub(26);
    let wifi_x = kb_x.saturating_sub(22);
    let split_lbl = i18n::tr("Split", "分屏");
    let lbl_w = ttf::text_width_px(split_lbl, 12);
    let split_w = (lbl_w + 30).max(60);
    let split_x = wifi_x.saturating_sub(split_w + 10);
    IpadStatusLayout {
        bat_x,
        pct_x,
        cc_x,
        find_x,
        lang_x,
        kb_x,
        wifi_x,
        split_x,
        split_w,
        split_lbl,
    }
}

#[inline]
fn ipados_split_divider_x(work_x: usize, work_w: usize, ctx: &UiChromeContext<'_>) -> usize {
    let pad = 6usize;
    let gap = 8usize;
    let inner = work_w.saturating_sub(pad * 2 + gap);
    let pct = if ctx.ipados_split_pct >= 30 && ctx.ipados_split_pct <= 70 {
        ctx.ipados_split_pct as usize
    } else if ctx.ipados_split_ratio_wide {
        65
    } else {
        50
    };
    let left_w = (inner * pct) / 100;
    work_x + pad + left_w + gap / 2
}

const IPADOS_DOCK_PAD: usize = 16;

fn ipados_dock_geom(w: usize, h: usize) -> (usize, usize, usize, usize, usize, usize) {
    let tile = if w >= 2560 {
        52usize
    } else if w >= 1024 {
        42usize
    } else {
        ((w.saturating_sub(112)) / DOCK_SLOT_COUNT).clamp(26, 40)
    };
    let gap = if w >= 1024 { 8usize } else { 5usize };
    let sep_extra = dock_sep_extra(gap);
    let dock_w = DOCK_SLOT_COUNT * tile + (DOCK_SLOT_COUNT - 1) * gap + sep_extra + IPADOS_DOCK_PAD * 2;
    let dock_h = tile + 16;
    let dock_x = w.saturating_sub(dock_w) / 2;
    // Home Indicator sits at h - 8 (height 4): dock bottom at h - 27 gives 19px breathing clearance
    // while staying cleanly below Split View windows (which end at h - IPADOS_DOCK_AREA_H - 6).
    let dock_y = h.saturating_sub(dock_h + 27);
    (dock_x, dock_y, dock_w, dock_h, tile, gap)
}

/// Redraws ONLY the iPadOS 18 top status bar cleanly on timer tick.
pub fn draw_ipados_statusbar_only(fb: &mut Framebuffer, ctx: &UiChromeContext<'_>) {
    let w = ctx.screen_w;
    let h = ctx.screen_h;
    let pal = ctx.pal;
    let is_light = ctx.theme == Theme::Light;
    let (mx_ptr, my_ptr) = ctx.mouse_pos;
    let in_bar = my_ptr < IPADOS_STATUS_H;

    if !wallpaper::render_subrect(fb, w, h, 0, 0, w, IPADOS_STATUS_H) {
        fb.fill_gradient_v_region(
            0,
            0,
            w,
            IPADOS_STATUS_H,
            h,
            pal.desktop_top,
            pal.desktop_bottom,
        );
    }

    fb.draw_glass_panel(
        0,
        0,
        w,
        IPADOS_STATUS_H,
        0,
        pal.bar_bg,
        if is_light { 132 } else { 104 },
        pal.bar_border,
        0,
        false,
    );
    fb.fill_rect_alpha(
        0,
        IPADOS_STATUS_H - 1,
        w,
        1,
        if is_light { pal.bar_border } else { color::WHITE },
        if is_light { 96 } else { 24 },
    );

    let fg = if is_light {
        pal.text_primary
    } else {
        color::WHITE
    };
    let hover_col = if is_light {
        Color::rgb(0, 0, 0)
    } else {
        color::WHITE
    };
    let hover_alpha = if is_light { 22u8 } else { 30u8 };

    // Left: Clean authentic iPadOS HH:MM + Date (no loud blue OS badge!)
    let dt = rtc::read();
    let mut left_txt = StackBuf::<36>::new();
    let _ = write!(
        left_txt,
        "{:02}:{:02}  {:04}-{:02}-{:02}",
        dt.hour, dt.minute, dt.year, dt.month, dt.day
    );
    if ctx.notif_center_open {
        fb.fill_rounded_rect_alpha(8, 3, 162, 20, 6, pal.accent, 220);
    } else if in_bar && mx_ptr < 174 {
        fb.fill_rounded_rect_alpha(8, 3, 162, 20, 6, hover_col, hover_alpha);
    }
    let use_ttf = ttf::info().is_some() || ttf::has_cjk_ttf();
    let st_y = if use_ttf { 7 } else { 9 };
    if is_light && !ctx.notif_center_open {
        ttf::draw_str(fb, 14, st_y, left_txt.as_str(), 13, fg, 180);
    } else {
        ttf::draw_str_shadowed(
            fb,
            14,
            st_y,
            left_txt.as_str(),
            13,
            if ctx.notif_center_open { color::WHITE } else { fg },
            120,
            180,
        );
    }
    if ctx.notif_count > 0 && !ctx.notif_center_open {
        fb.draw_circle_aa(168 * 2, 13 * 2, 3, pal.accent_bright);
    }

    // Right status cluster: refined translucent Apple frost Split-View pill + Wi-Fi + KB + Lang + Spotlight + CC + Battery
    let lay = ipados_status_layout(w);
    if lay.split_x > 184 {
        let sp_hovered = in_bar && mx_ptr >= lay.split_x && mx_ptr < lay.split_x + lay.split_w;
        let (pill_col, pill_alpha, rim_alpha) = if ctx.ipados_split_active {
            let frost_tint = if is_light {
                pal.accent.blend(pal.bar_bg, 26)
            } else {
                color::WHITE.blend(Color::rgb(36, 44, 62), 24)
            };
            (frost_tint, 118u8, if is_light { 76u8 } else { 48u8 })
        } else {
            let frost_bg = if is_light {
                Color::rgb(232, 236, 246)
            } else {
                Color::rgb(34, 40, 56)
            };
            (
                frost_bg,
                if sp_hovered { 155u8 } else { 112u8 },
                if is_light { 62u8 } else { 28u8 },
            )
        };
        fb.fill_rounded_rect_alpha(
            lay.split_x,
            4,
            lay.split_w,
            18,
            9,
            pill_col,
            pill_alpha,
        );
        fb.draw_rounded_rect_outline_alpha(
            lay.split_x,
            4,
            lay.split_w,
            18,
            9,
            color::WHITE,
            rim_alpha,
        );
        // Crisp Apple iPadOS 2-pane split-view display frame glyph (`14x10`)
        let gx = lay.split_x + 8;
        let gy = 8usize;
        let glyph_col = if ctx.ipados_split_active {
            if is_light {
                pal.accent
            } else {
                Color::rgb(176, 214, 255)
            }
        } else {
            fg
        };
        fb.draw_rounded_rect_outline_alpha(gx, gy, 14, 10, 2, glyph_col, 224);
        fb.fill_rect_alpha(gx + 7, gy + 1, 1, 8, glyph_col, 205);
        fb.fill_rounded_rect_alpha(
            gx + 2,
            gy + 2,
            4,
            6,
            1,
            glyph_col,
            if ctx.ipados_split_active { 236 } else { 184 },
        );
        fb.fill_rounded_rect_alpha(
            gx + 9,
            gy + 2,
            3,
            6,
            1,
            glyph_col,
            if ctx.ipados_split_active { 176 } else { 96 },
        );
        let txt_x = gx + 18;
        let txt_max = lay.split_w.saturating_sub(24);
        if is_light {
            ttf::draw_str(fb, txt_x, if use_ttf { 7 } else { 9 }, lay.split_lbl, 12, fg, txt_max);
        } else {
            ttf::draw_str_shadowed(fb, txt_x, if use_ttf { 7 } else { 9 }, lay.split_lbl, 12, fg, 100, txt_max);
        }
    }

    icons::draw_wifi_icon(fb, lay.wifi_x, 8, net::is_up() || httpd::is_enabled(), fg);

    let kb_hovered = in_bar && mx_ptr >= lay.kb_x && mx_ptr < lay.kb_x + 24;
    if ctx.vkb_open {
        fb.fill_rounded_rect_alpha(lay.kb_x, 4, 24, 18, 5, pal.accent, 215);
    } else if kb_hovered {
        fb.fill_rounded_rect_alpha(lay.kb_x, 4, 24, 18, 5, hover_col, hover_alpha);
    }
    icons::draw_mini_keyboard_icon_aa(
        fb,
        lay.kb_x + 4,
        8,
        if ctx.vkb_open { color::WHITE } else { fg },
    );

    let lang_hovered = in_bar && mx_ptr >= lay.lang_x && mx_ptr < lay.lang_x + 24;
    if lang_hovered {
        fb.fill_rounded_rect_alpha(lay.lang_x, 4, 24, 18, 5, hover_col, hover_alpha);
    }
    let ltag = i18n::current().short_tag();
    let ltw = ttf::text_width_px(ltag, 12);
    let ltx = lay.lang_x + 24usize.saturating_sub(ltw) / 2;
    if is_light {
        ttf::draw_str(fb, ltx, if use_ttf { 7 } else { 9 }, ltag, 12, fg, 24);
    } else {
        ttf::draw_str_shadowed(fb, ltx, if use_ttf { 7 } else { 9 }, ltag, 12, fg, 100, 24);
    }

    let find_hovered = in_bar && mx_ptr >= lay.find_x && mx_ptr < lay.find_x + 24;
    if ctx.spotlight_open {
        fb.fill_rounded_rect_alpha(lay.find_x, 3, 24, 20, 6, pal.accent, 220);
    } else if find_hovered {
        fb.fill_rounded_rect_alpha(lay.find_x, 3, 24, 20, 6, hover_col, hover_alpha);
    }
    icons::draw_search_icon(
        fb,
        lay.find_x + 6,
        7,
        if ctx.spotlight_open { color::WHITE } else { fg },
    );

    let cc_hovered = in_bar && mx_ptr >= lay.cc_x && mx_ptr < lay.cc_x + 24;
    if ctx.control_center_open {
        fb.fill_rounded_rect_alpha(lay.cc_x, 3, 24, 20, 6, pal.accent, 220);
    } else if cc_hovered {
        fb.fill_rounded_rect_alpha(lay.cc_x, 3, 24, 20, 6, hover_col, hover_alpha);
    }
    icons::draw_cc_icon(
        fb,
        lay.cc_x + 5,
        7,
        if ctx.control_center_open { color::WHITE } else { fg },
    );

    if is_light {
        ttf::draw_str(fb, lay.pct_x, if use_ttf { 7 } else { 9 }, "100%", 12, fg, 36);
    } else {
        ttf::draw_str_shadowed(fb, lay.pct_x, if use_ttf { 7 } else { 9 }, "100%", 12, fg, 100, 36);
    }
    icons::draw_battery_icon_aa(fb, lay.bat_x, 8, 100, fg);
}

impl UiShellPlugin for IpadOsPlugin {
    fn id(&self) -> UiPluginId {
        UiPluginId::IpadOs
    }

    fn is_macos_style(&self) -> bool {
        true
    }

    fn work_area(&self, w: usize, h: usize) -> (usize, usize, usize, usize) {
        let left = if w >= 860 { IPADOS_STAGE_W + 6 } else { 4 };
        let top = IPADOS_STATUS_H + 38;
        let bottom = h.saturating_sub(IPADOS_DOCK_AREA_H);
        (
            left,
            top,
            w.saturating_sub(left + 4),
            bottom.saturating_sub(top),
        )
    }

    fn draw_background(&self, fb: &mut Framebuffer, ctx: &UiChromeContext<'_>) {
        if !wallpaper::render_to(fb, 0, 0, ctx.screen_w, ctx.screen_h) {
            fb.fill_gradient_v(
                0,
                0,
                ctx.screen_w,
                ctx.screen_h,
                ctx.pal.desktop_top,
                ctx.pal.desktop_bottom,
            );
        }
        let is_light = ctx.theme == Theme::Light;
        wallpaper::draw_protective_scrim(
            fb,
            IPADOS_STATUS_H + 16,
            if is_light { 16 } else { 42 },
            IPADOS_DOCK_AREA_H + 20,
            if is_light { 22 } else { 54 },
        );
    }

    fn draw_chrome(&self, fb: &mut Framebuffer, ctx: &UiChromeContext<'_>) {
        let w = ctx.screen_w;
        let h = ctx.screen_h;
        let pal = ctx.pal;
        let is_light = ctx.theme == Theme::Light;
        let (mx, my) = ctx.mouse_pos;

        draw_ipados_statusbar_only(fb, ctx);

        // 1. Left Stage Manager Recent-Apps Rail (sleek frosted mini-window preview cards, NO fake traffic lights)
        if w >= 860 {
            let apps = ipados_stage_apps(ctx);
            let card_x = 10usize;
            let card_w = IPADOS_STAGE_W.saturating_sub(16);
            let card_h = 82usize;
            let gap = 12usize;
            let start_y = IPADOS_STAGE_START_Y;

            fb.draw_str_centered_shadowed(
                card_x,
                IPADOS_STAGE_LABEL_Y,
                card_w,
                i18n::tr("Stage", "台前调度"),
                Color::rgb(228, 236, 250),
            );

            let shimmer_col = if is_light {
                Color::rgb(64, 72, 92)
            } else {
                color::WHITE
            };
            for (slot, &app_idx) in apps.iter().enumerate() {
                let cy = start_y + slot * (card_h + gap);
                if cy + card_h + 16 >= h.saturating_sub(IPADOS_DOCK_AREA_H) {
                    break;
                }
                let is_open = ctx.open_mask[app_idx] || ctx.min_mask[app_idx];
                let hovered = mx >= card_x && mx < card_x + card_w && my >= cy && my < cy + card_h;
                if hovered {
                    fb.fill_rounded_rect_alpha(
                        card_x.saturating_sub(2),
                        cy.saturating_sub(2),
                        card_w + 4,
                        card_h + 4,
                        14,
                        color::WHITE,
                        32,
                    );
                }
                fb.draw_soft_shadow(card_x, cy, card_w, card_h, 12, 10, 4, if hovered { 128 } else { 96 });
                fb.draw_glass_panel(
                    card_x,
                    cy,
                    card_w,
                    card_h,
                    12,
                    pal.dock_bg,
                    if is_light { 138 } else { 104 },
                    if hovered { color::WHITE } else { pal.accent_bright },
                    if hovered { 92 } else { 0 },
                    true,
                );
                // Subtle translucent mini-window header bar (zero fake traffic lights)
                fb.fill_rounded_rect_alpha(
                    card_x + 6,
                    cy + 6,
                    card_w - 12,
                    8,
                    4,
                    shimmer_col,
                    if is_light { 22 } else { 28 },
                );
                // Softly scaled app icon + muted mock content shimmer lines
                let icon_s = 28usize;
                let ix = card_x + 9;
                let iy = cy + 20;
                icons::draw_dock_icon(fb, ix, iy, icon_s, app_idx);

                let sx = ix + icon_s + 7;
                let sw = (card_x + card_w).saturating_sub(sx + 8);
                if sw >= 14 {
                    fb.fill_rounded_rect_alpha(
                        sx,
                        iy + 3,
                        sw,
                        4,
                        2,
                        if is_open { pal.accent_bright } else { shimmer_col },
                        if is_open { 140 } else { 44 },
                    );
                    fb.fill_rounded_rect_alpha(
                        sx,
                        iy + 11,
                        (sw * 75) / 100,
                        4,
                        2,
                        shimmer_col,
                        30,
                    );
                    fb.fill_rounded_rect_alpha(
                        sx,
                        iy + 19,
                        (sw * 55) / 100,
                        4,
                        2,
                        shimmer_col,
                        22,
                    );
                }
                // Crisp app label near card bottom
                let lbl = short_app_label(app_idx);
                let lw = ttf::text_width_px(lbl, 11).min(card_w.saturating_sub(10));
                let lx = card_x + card_w.saturating_sub(lw) / 2;
                let lbl_fg = if is_light { pal.text_primary } else { color::WHITE };
                if is_light {
                    ttf::draw_str(fb, lx, cy + 58, lbl, 11, lbl_fg, card_w.saturating_sub(10));
                } else {
                    ttf::draw_str_shadowed(fb, lx, cy + 58, lbl, 11, lbl_fg, 130, card_w.saturating_sub(10));
                }
            }
        }

        // 1b. Interactive iPadOS Split View Center Divider Grabber Pill (4x44 white pill with hover glow)
        if ctx.ipados_split_active {
            let (wx, wy, ww, wh) = self.work_area(w, h);
            let div_x = ipados_split_divider_x(wx, ww, ctx);
            let hovered = my >= wy && my < wy + wh && mx >= div_x.saturating_sub(8) && mx <= div_x + 8;
            let gx = div_x.saturating_sub(2);
            let gy = wy + wh.saturating_sub(44) / 2;
            if hovered {
                fb.fill_rect_alpha(
                    div_x.saturating_sub(1),
                    wy + 12,
                    2,
                    wh.saturating_sub(24),
                    color::WHITE,
                    38,
                );
                fb.fill_rounded_rect_alpha(
                    gx.saturating_sub(2),
                    gy.saturating_sub(2),
                    8,
                    48,
                    4,
                    color::WHITE,
                    72,
                );
            }
            fb.draw_soft_shadow(gx, gy, 4, 44, 2, 4, 2, 92);
            fb.fill_rounded_rect_alpha(gx, gy, 4, 44, 2, color::WHITE, if hovered { 250 } else { 215 });
        }

        // 2. Touch-Sized iPadOS 18 Floating Frosted Glass Dock (>= 12px clearance above Home Indicator)
        let (dock_x, dock_y, dock_w, dock_h, tile, gap) = ipados_dock_geom(w, h);
        fb.draw_soft_shadow(dock_x, dock_y, dock_w, dock_h, 20, 10, 4, 118);
        fb.draw_glass_panel(
            dock_x,
            dock_y,
            dock_w,
            dock_h,
            20,
            pal.dock_bg,
            if is_light { 126 } else { 96 },
            color::WHITE,
            if is_light { 92 } else { 36 },
            true,
        );

        // Crisp 1px vertical translucent glass divider (28% alpha) between Main Apps and Sequoia Trash
        let sep_left = dock_tile_x_pad(dock_x, IPADOS_DOCK_PAD, tile, gap, DOCK_SEP_AFTER) + tile;
        let sep_right = dock_tile_x_pad(dock_x, IPADOS_DOCK_PAD, tile, gap, DOCK_SEP_AFTER + 1);
        let sep_x = sep_left + sep_right.saturating_sub(sep_left).saturating_sub(2) / 2;
        fb.fill_rect_alpha(
            sep_x,
            dock_y + 10,
            1,
            dock_h.saturating_sub(20),
            if is_light {
                Color::rgb(48, 54, 68)
            } else {
                color::WHITE
            },
            72,
        );

        let trash_count = crate::fs::trash_count();
        let in_dock_y = my >= dock_y.saturating_sub(8) && my < dock_y + dock_h;
        let mut hovered_slot: Option<usize> = None;
        if in_dock_y && mx >= dock_x && mx < dock_x + dock_w {
            for slot in 0..DOCK_SLOT_COUNT {
                let tx = dock_tile_x_pad(dock_x, IPADOS_DOCK_PAD, tile, gap, slot);
                if mx >= tx && mx < tx + tile {
                    hovered_slot = Some(slot);
                    break;
                }
            }
        }
        let mut hovered_tip: Option<(usize, usize)> = None;

        // Pass 0: non-hovered icons; Pass 1: hovered icon lifted (-4px Y, +3px size) cleanly on top
        for pass in 0..2u8 {
            for slot in 0..DOCK_SLOT_COUNT {
                let hovered = hovered_slot == Some(slot);
                if (pass == 0 && hovered) || (pass == 1 && !hovered) {
                    continue;
                }
                let tx = dock_tile_x_pad(dock_x, IPADOS_DOCK_PAD, tile, gap, slot);
                let draw_sz = if hovered { tile + 3 } else { tile };
                let draw_x = if hovered { tx.saturating_sub(1) } else { tx };
                let draw_y = if hovered {
                    (dock_y + 4).saturating_sub(4)
                } else {
                    dock_y + 4
                };
                let is_trash = slot == DOCK_TRASH_SLOT;
                let active = if is_trash {
                    false
                } else {
                    let app_idx = DOCK_APP_ORDER[slot];
                    let in_split = ctx.ipados_split_active
                        && ctx
                            .ipados_split_pair
                            .map_or(false, |(l, r)| app_idx == l || app_idx == r);
                    (ctx.open_mask[app_idx] || in_split) && (ctx.active_idx == app_idx || in_split)
                };
                let r = (draw_sz * 24 / 100).max(6);
                if hovered {
                    fb.draw_soft_shadow(draw_x, draw_y + 2, draw_sz, draw_sz, r, 9, 4, 96);
                    fb.fill_squircle_alpha(
                        draw_x.saturating_sub(2),
                        draw_y.saturating_sub(2),
                        draw_sz + 4,
                        draw_sz + 4,
                        r + 1,
                        color::WHITE,
                        38,
                    );
                    hovered_tip = Some((slot, tx + tile / 2));
                }
                if is_trash {
                    icons::draw_dock_trash_icon(fb, draw_x, draw_y, draw_sz, trash_count);
                } else {
                    let app_idx = DOCK_APP_ORDER[slot];
                    icons::draw_dock_icon(fb, draw_x, draw_y, draw_sz, app_idx);
                    if active && !hovered {
                        fb.draw_squircle_rim_aa(draw_x, draw_y, draw_sz, draw_sz, r, color::WHITE, 52);
                    }
                }
            }
        }

        // Unified Apple crisp frosted-white circular 4px running indicator dots (open & Split View panes only)
        let dot_cy = dock_y + tile + 11;
        for slot in 0..APP_COUNT {
            let app_idx = DOCK_APP_ORDER[slot];
            let tx = dock_tile_x_pad(dock_x, IPADOS_DOCK_PAD, tile, gap, slot);
            let in_split = ctx.ipados_split_active
                && ctx
                    .ipados_split_pair
                    .map_or(false, |(l, r)| app_idx == l || app_idx == r);
            let is_open = ctx.open_mask[app_idx] || in_split;
            let active = is_open && (ctx.active_idx == app_idx || in_split);
            draw_dock_running_dot(
                fb,
                tx + tile / 2,
                dot_cy,
                active,
                is_open,
                is_light,
            );
        }

        if let Some((slot, cx)) = hovered_tip {
            let label = if slot == DOCK_TRASH_SLOT {
                i18n::tr("Trash", "废纸篓")
            } else {
                short_app_label(DOCK_APP_ORDER[slot])
            };
            fb.draw_apple_tooltip(cx, dock_y.saturating_sub(8), label, !is_light);
        }

        // 3. Bottom iPadOS Home Indicator Bar (19px below Dock bottom)
        let bar_w = 148usize.min(w.saturating_sub(40));
        let bar_x = w.saturating_sub(bar_w) / 2;
        let bar_y = h.saturating_sub(8);
        fb.fill_rounded_rect_alpha(bar_x, bar_y, bar_w, 4, 2, color::WHITE, 195);
    }

    fn hit_test_chrome(&self, mx: usize, my: usize, ctx: &UiChromeContext<'_>) -> ChromeHit {
        let w = ctx.screen_w;
        let h = ctx.screen_h;

        // Top status bar
        if my < IPADOS_STATUS_H {
            if mx < 174 {
                return ChromeHit::NotifCenterToggle;
            }
            let lay = ipados_status_layout(w);
            if lay.split_x > 184 && mx >= lay.split_x && mx < lay.split_x + lay.split_w {
                return ChromeHit::IpadSplitView;
            }
            if mx >= lay.cc_x {
                return ChromeHit::ControlCenterToggle;
            }
            if mx >= lay.find_x && mx < lay.find_x + 24 {
                return ChromeHit::SpotlightToggle;
            }
            if mx >= lay.lang_x && mx < lay.lang_x + 24 {
                return ChromeHit::LocaleToggle;
            }
            if mx >= lay.kb_x && mx < lay.kb_x + 24 {
                return ChromeHit::VkbToggle;
            }
            return ChromeHit::None;
        }

        // Bottom Home Indicator bar
        if my >= h.saturating_sub(12) {
            return ChromeHit::HomeIndicator;
        }

        // Interactive Split View Center Divider 16px grab band (div_x - 8 ..= div_x + 8)
        if ctx.ipados_split_active {
            let (wx, wy, ww, wh) = self.work_area(w, h);
            let div_x = ipados_split_divider_x(wx, ww, ctx);
            if my >= wy && my < wy + wh && mx >= div_x.saturating_sub(8) && mx <= div_x + 8 {
                return ChromeHit::IpadSplitDivider;
            }
        }

        // Stage Manager left rail
        if w >= 860 && mx < IPADOS_STAGE_W {
            let apps = ipados_stage_apps(ctx);
            let card_x = 10usize;
            let card_w = IPADOS_STAGE_W.saturating_sub(16);
            let card_h = 82usize;
            let gap = 12usize;
            let start_y = IPADOS_STAGE_START_Y;
            for (slot, &app_idx) in apps.iter().enumerate() {
                let cy = start_y + slot * (card_h + gap);
                if cy + card_h + 16 >= h.saturating_sub(IPADOS_DOCK_AREA_H) {
                    break;
                }
                if mx >= card_x && mx < card_x + card_w && my >= cy && my < cy + card_h {
                    return ChromeHit::StageApp(app_idx);
                }
            }
        }

        // Floating Dock (Apple HIG order + far-right Sequoia Frosted-Mesh Trash)
        let (dock_x, dock_y, dock_w, dock_h, tile, gap) = ipados_dock_geom(w, h);
        if mx >= dock_x && mx < dock_x + dock_w && my >= dock_y.saturating_sub(8) && my < dock_y + dock_h {
            for slot in 0..DOCK_SLOT_COUNT {
                let tx = dock_tile_x_pad(dock_x, IPADOS_DOCK_PAD, tile, gap, slot);
                if mx >= tx && mx < tx + tile {
                    return if slot == DOCK_TRASH_SLOT {
                        ChromeHit::DockTrash
                    } else {
                        ChromeHit::DockOrTab(DOCK_APP_ORDER[slot])
                    };
                }
            }
        }
        ChromeHit::None
    }
}

// ============================================================================
// iOS 18 Smartphone Shell (Dynamic Island + SpringBoard Widgets + App Switcher)
// ============================================================================

/// Returns the 9 non-Dock apps from `ios_order` (preserving user reorder) for Page 0 SpringBoard's
/// symmetrical 3x3 grid, paired with each entry's original `ios_order` slot index for Edit Mode.
fn ios_home_grid_apps(ios_order: &[usize; APP_COUNT]) -> [(usize, usize); IOS_HOME_GRID_COUNT] {
    let mut out = [(0usize, 0usize); IOS_HOME_GRID_COUNT];
    let mut n = 0usize;
    for (orig_slot, &raw_idx) in ios_order.iter().enumerate() {
        let app_idx = raw_idx.min(APP_COUNT - 1);
        if IOS_DOCK_APPS.contains(&app_idx) {
            continue;
        }
        if n < IOS_HOME_GRID_COUNT {
            out[n] = (orig_slot, app_idx);
            n += 1;
        }
    }
    out
}

/// Draws an app icon on iOS SpringBoard using the authentic iOS Blue Folder icon for Files (`idx == 2`).
#[inline]
fn draw_ios_app_icon(fb: &mut Framebuffer, x: usize, y: usize, sz: usize, idx: usize) {
    if idx == 2 {
        icons::draw_ios_files_icon(fb, x, y, sz);
    } else {
        icons::draw_dock_icon(fb, x, y, sz, idx);
    }
    let mode = icon_appearance_mode();
    if mode != IconAppearanceMode::Default {
        let r = (sz * 24 / 100).max(5);
        match mode {
            IconAppearanceMode::Default => {}
            IconAppearanceMode::Dark => {
                fb.fill_squircle_alpha(x, y, sz, sz, r, Color::rgb(12, 16, 26), 118);
                fb.draw_squircle_rim_aa(x, y, sz, sz, r, Color::rgb(148, 163, 184), 64);
            }
            IconAppearanceMode::Tinted(rgb) => {
                let tint = Color::rgb(
                    ((rgb >> 16) & 0xFF) as u8,
                    ((rgb >> 8) & 0xFF) as u8,
                    (rgb & 0xFF) as u8,
                );
                fb.fill_squircle_alpha(x, y, sz, sz, r, Color::rgb(14, 18, 28), 112);
                fb.fill_squircle_alpha(x, y, sz, sz, r, tint, 96);
                fb.draw_squircle_rim_aa(x, y, sz, sz, r, tint.lighten(48), 92);
            }
        }
    }
}

struct IosSpringBoardGeom {
    pad: usize,
    widget_y: usize,
    widget_w: usize,
    widget_h: usize,
    widget_gap: usize,
    grid_y: usize,
    cell_w: usize,
    cell_h: usize,
    icon_sz: usize,
    dots_y: usize,
    spot_x: usize,
    spot_y: usize,
    spot_w: usize,
    spot_h: usize,
    dock_x: usize,
    dock_y: usize,
    dock_w: usize,
    dock_h: usize,
    dock_icon: usize,
}

fn ios_springboard_geom(vw: usize, vh: usize) -> IosSpringBoardGeom {
    let pad = if vw >= 580 {
        26usize
    } else if vw >= 500 {
        20usize
    } else {
        14usize
    };
    let widget_gap = if vw >= 580 { 16usize } else { 12usize };
    let widget_w = (vw.saturating_sub(pad * 2 + widget_gap)) / 2;
    let widget_h = if vh >= 900 {
        148usize
    } else if vh >= 840 {
        134usize
    } else if vh >= 680 {
        118usize
    } else {
        102usize
    };
    let widget_y = IOS_STATUS_H + 10;

    let dock_h = if vh >= 900 {
        88usize
    } else if vh >= 840 {
        82usize
    } else if vh >= 680 {
        72usize
    } else {
        64usize
    };
    // Home Indicator sits at vh - 10 (height 5): dock bottom at vh - 26 gives 16px (>= 14px) clearance.
    let dock_y = vh.saturating_sub(dock_h + 26);
    let dock_w = vw.saturating_sub(pad * 2);
    let dock_x = pad;
    let dock_icon = if vw >= 580 {
        60usize
    } else if vw >= 500 {
        56usize
    } else {
        48usize
    }
    .min(dock_h.saturating_sub(14));

    let spot_lbl = i18n::tr("Search", "搜索");
    let spot_content_w = 12 + 6 + ttf::text_width_px(spot_lbl, 12);
    let spot_w = (spot_content_w + 30).max(84);
    let spot_h = 26usize;
    let spot_x = vw.saturating_sub(spot_w) / 2;
    let spot_gap = if vh >= 840 { 18usize } else { 14usize };
    let spot_y = dock_y.saturating_sub(spot_h + spot_gap);

    // Page indicator pill (12px tall, bottom at dots_y + 8) floats cleanly above [Search] pill.
    let dots_y = spot_y.saturating_sub(24);

    // Symmetrical 3-column x 3-row Apple grid for the 9 unique non-Dock apps with balanced
    // top/inter-row/bottom rhythm between widgets, Row 3, Page Dots, Search pill, and Dock.
    let top_gap = if vh >= 900 {
        30usize
    } else if vh >= 740 {
        20usize
    } else {
        14usize
    };
    let bot_gap = if vh >= 900 {
        20usize
    } else if vh >= 740 {
        16usize
    } else {
        12usize
    };
    let base_grid_y = widget_y + widget_h + top_gap;
    let avail_h = dots_y.saturating_sub(base_grid_y + bot_gap);
    let rows = 3usize;
    let cell_h = (avail_h / rows).clamp(56, 168);
    let grid_total_h = cell_h * rows;
    let grid_y = base_grid_y + avail_h.saturating_sub(grid_total_h) / 2;
    let cell_w = (vw.saturating_sub(pad * 2)) / 3;
    let max_icon_by_h = cell_h.saturating_sub(22).max(34);
    let icon_sz = if vw >= 580 {
        70usize
    } else if vw >= 500 {
        66usize
    } else {
        54usize
    }
    .min(cell_w.saturating_sub(24))
    .min(max_icon_by_h);

    IosSpringBoardGeom {
        pad,
        widget_y,
        widget_w,
        widget_h,
        widget_gap,
        grid_y,
        cell_w,
        cell_h,
        icon_sz,
        dots_y,
        spot_x,
        spot_y,
        spot_w,
        spot_h,
        dock_x,
        dock_y,
        dock_w,
        dock_h,
        dock_icon,
    }
}

/// Top-right frosted "Done" / "完成" pill rectangle when iOS SpringBoard Edit Mode is active.
fn ios_done_pill_rect(vx: usize, vy: usize, vw: usize) -> (usize, usize, usize, usize) {
    let lbl = i18n::tr("Done", "完成");
    let pw = (ttf::text_width_px(lbl, 12) + 20).max(48);
    let ph = 22usize;
    (vx + vw.saturating_sub(pw + 14), vy + 10, pw, ph)
}

/// Computes exact `(play_rect, next_rect)` in viewport-relative `(rx, ry, rw, rh)` coordinates
/// inside the iOS Right Apple Music widget so rendering and hit-testing are 100% locked together.
fn ios_music_widget_buttons(
    wx1: usize,
    wy0: usize,
    ww: usize,
    wh: usize,
) -> ((usize, usize, usize, usize), (usize, usize, usize, usize)) {
    let btn_h = if wh >= 130 { 26usize } else { 22usize };
    let play_w = 34usize;
    let next_w = 30usize;
    let gap = 10usize;
    let total_w = play_w + gap + next_w;
    let bx = wx1 + ww.saturating_sub(total_w) / 2;
    let by = wy0 + wh.saturating_sub(btn_h + 10);
    ((bx, by, play_w, btn_h), (bx + play_w + gap, by, next_w, btn_h))
}

pub(crate) fn draw_vector_play_tri(
    fb: &mut Framebuffer,
    cx: usize,
    cy: usize,
    half_h: usize,
    col: Color,
) {
    icons::draw_play_tri_aa(fb, cx, cy, half_h, col);
}

pub(crate) fn draw_vector_pause_bars(
    fb: &mut Framebuffer,
    cx: usize,
    cy: usize,
    half_h: usize,
    col: Color,
) {
    icons::draw_pause_bars_aa(fb, cx, cy, half_h, col);
}

pub(crate) fn draw_vector_next_glyph(
    fb: &mut Framebuffer,
    cx: usize,
    cy: usize,
    half_h: usize,
    col: Color,
) {
    icons::draw_next_glyph_aa(fb, cx, cy, half_h, col);
}

fn ios_island_rect(vx: usize, vy: usize, vw: usize, expanded: bool) -> (usize, usize, usize, usize) {
    if expanded {
        let iw = vw.saturating_sub(24).min(380);
        let ih = 84usize;
        (vx + vw.saturating_sub(iw) / 2, vy + 7, iw, ih)
    } else {
        let iw = ((vw * 32) / 100).clamp(112, 168);
        let ih = 28usize;
        (vx + vw.saturating_sub(iw) / 2, vy + 7, iw, ih)
    }
}

/// Pure-integer Sakamoto weekday lookup (`0 = Sun .. 6 = Sat`) for iOS Clock widget subtitles.
fn ios_weekday_short(year: u16, month: u8, day: u8) -> &'static str {
    const OFF: [i32; 12] = [0, 3, 2, 5, 0, 3, 5, 1, 4, 6, 2, 4];
    let m = (month as usize).clamp(1, 12);
    let d = (day as i32).clamp(1, 31);
    let mut y = year as i32;
    if m < 3 {
        y -= 1;
    }
    let wd = (y + y / 4 - y / 100 + y / 400 + OFF[m - 1] + d).rem_euclid(7) as usize;
    if i18n::is_zh() {
        match wd {
            0 => "周日",
            1 => "周一",
            2 => "周二",
            3 => "周三",
            4 => "周四",
            5 => "周五",
            _ => "周六",
        }
    } else {
        match wd {
            0 => "Sun",
            1 => "Mon",
            2 => "Tue",
            3 => "Wed",
            4 => "Thu",
            5 => "Fri",
            _ => "Sat",
        }
    }
}

/// Renders the iPhone 16 Pro pitch-black `#000000` Dynamic Island capsule with an ultra-subtle
/// `rgba(255,255,255,0.08)` outer glass rim and realistic dark-sapphire front camera lens ring.
fn draw_ios_dynamic_island(
    fb: &mut Framebuffer,
    ctx: &UiChromeContext<'_>,
    vx: usize,
    vy: usize,
    vw: usize,
) {
    let dt = rtc::read();
    let (ix, iy, iw, ih) = ios_island_rect(vx, vy, vw, ctx.dynamic_island_expanded);
    let rad = if ctx.dynamic_island_expanded { 24 } else { 14 };
    fb.draw_soft_shadow(ix, iy, iw, ih, rad, 8, 4, 108);
    fb.fill_rounded_rect(ix, iy, iw, ih, rad, Color::rgb(0, 0, 0));
    // Ultra-subtle ~8% white glass rim (alpha = 20) — zero harsh gray outline
    fb.draw_rounded_rect_outline_alpha(ix, iy, iw, ih, rad, color::WHITE, 20);

    if ctx.dynamic_island_expanded {
        if !ctx.island_alert_title.is_empty() {
            // Expanded Alert / Continuity Live Activity Card (not forced Media-only!)
            fb.fill_rounded_rect(ix + 14, iy + 18, 40, 40, 12, Color::rgb(14, 116, 224));
            fb.draw_circle_aa((ix + 34) as isize * 2, (iy + 38) as isize * 2, 12, color::WHITE);
            fb.draw_circle_aa((ix + 34) as isize * 2, (iy + 38) as isize * 2, 6, Color::rgb(14, 116, 224));

            let title_x = ix + 64;
            let text_w = iw.saturating_sub(80);
            let t_fit = fit_str_px(ctx.island_alert_title, text_w);
            ttf::draw_str(fb, title_x, iy + 20, t_fit.as_str(), 13, color::WHITE, text_w);
            let sub_lbl = i18n::tr("Live Activity · Continuity", "实时活动 · 接力通知");
            ttf::draw_str(fb, title_x, iy + 40, sub_lbl, 11, Color::rgb(148, 174, 212), text_w);
            fb.fill_rounded_rect(ix + 14, iy + ih - 12, iw.saturating_sub(28), 3, 1, Color::rgb(36, 46, 66));
            fb.fill_rounded_rect(ix + 14, iy + ih - 12, iw.saturating_sub(28) / 2, 3, 1, Color::rgb(56, 189, 248));
        } else {
            // Expanded Sleek Now Playing Card
            if !wallpaper::draw_album_art_thumb(fb, ix + 14, iy + 16, 40, 40, 10) {
                icons::draw_dock_icon(fb, ix + 14, iy + 16, 40, 11);
            }
            let title_x = ix + 64;
            let btn_area = 104usize;
            let text_w = iw.saturating_sub(64 + btn_area + 10);
            let title_str = if ctx.now_playing_active && !ctx.now_playing_title.is_empty() {
                ctx.now_playing_title
            } else {
                "Sequoia Nocturne"
            };
            let sub_str = if ctx.now_playing_active && !ctx.now_playing_sub.is_empty() {
                ctx.now_playing_sub
            } else {
                "WMOS Studio · MP3"
            };
            let t_fit = fit_str_px(title_str, text_w);
            let s_fit = fit_str_px(sub_str, text_w);
            ttf::draw_str(fb, title_x, iy + 16, t_fit.as_str(), 13, color::WHITE, text_w);
            ttf::draw_str(fb, title_x, iy + 35, s_fit.as_str(), 11, Color::rgb(162, 176, 202), text_w);

            // Progress bar
            let bar_w = iw.saturating_sub(28);
            let bar_x = ix + 14;
            let bar_y = iy + ih - 14;
            fb.fill_rounded_rect(bar_x, bar_y, bar_w, 4, 2, Color::rgb(42, 48, 62));
            let pct = if ctx.now_playing_active {
                ctx.now_playing_pct.min(100)
            } else {
                32
            };
            let fill_w = ((bar_w * pct) / 100).max(8);
            fb.fill_rounded_rect(bar_x, bar_y, fill_w, 4, 2, Color::rgb(255, 72, 108));

            // Interactive Play/Pause + Open Media pills
            let play_x = ix + iw.saturating_sub(106);
            let play_y = iy + 20;
            fb.fill_rounded_rect(play_x, play_y, 46, 26, 13, Color::rgb(255, 69, 98));
            if ctx.now_playing_active && ctx.now_playing_playing {
                draw_vector_pause_bars(fb, play_x + 23, play_y + 13, 5, color::WHITE);
            } else {
                draw_vector_play_tri(fb, play_x + 23, play_y + 13, 5, color::WHITE);
            }
            let open_x = play_x + 52;
            fb.fill_rounded_rect(open_x, play_y, 44, 26, 13, Color::rgb(42, 48, 64));
            fb.draw_str_centered(open_x, play_y + 9, 44, i18n::tr("App", "影音"), color::WHITE, None);
        }
    } else if !ctx.island_alert_title.is_empty() {
        // Compact Dynamic Island: Live Continuity Handoff / System Notification Morph
        fb.draw_circle_aa((ix + 16) as isize * 2, (iy + 14) as isize * 2, 7, Color::rgb(56, 189, 248));
        let max_t = iw.saturating_sub(36);
        let t_fit = fit_str_px(ctx.island_alert_title, max_t);
        fb.draw_str_clipped(ix + 28, iy + 10, max_t, t_fit.as_str(), color::WHITE, None);
    } else if get_island_airdrop_progress().0 {
        // Compact Dynamic Island: AirDrop Live Activity progress ring
        let (_, pct) = get_island_airdrop_progress();
        let rcx2 = (ix + 16) as isize * 2;
        let rcy2 = (iy + 14) as isize * 2;
        fb.draw_ring_aa(rcx2, rcy2, 14, 9, Color::rgb(38, 60, 96), 220);
        let fill_col = if pct >= 100 {
            Color::rgb(52, 211, 153)
        } else {
            Color::rgb(56, 189, 248)
        };
        if pct >= 100 {
            fb.draw_ring_aa(rcx2, rcy2, 14, 9, fill_col, 250);
        } else if pct > 0 {
            let end_dir = progress_dir_q8(pct);
            fb.draw_arc_aa(
                (ix + 16) as i64 * 16,
                (iy + 14) as i64 * 16,
                92,
                20,
                (0, -256),
                end_dir,
                pct > 50,
                fill_col,
                250,
            );
        }
        fb.draw_str_clipped(
            ix + 28,
            iy + 10,
            iw.saturating_sub(72),
            "AirDrop",
            color::WHITE,
            None,
        );
        let mut pbuf = StackBuf::<8>::new();
        let _ = write!(pbuf, "{}%", pct.min(100));
        fb.draw_str(ix + iw.saturating_sub(38), iy + 10, pbuf.as_str(), fill_col, None);
    } else if {
        let (_, t_run, _, _) = crate::gfx::calendar::live_timer_state();
        t_run
    } {
        // Compact Dynamic Island: Live Focus Countdown Timer Activity
        let (t_str, _, _, _) = crate::gfx::calendar::live_timer_state();
        fb.draw_circle_aa((ix + 16) as isize * 2, (iy + 14) as isize * 2, 10, Color::rgb(255, 159, 10));
        fb.draw_str_clipped(
            ix + 28,
            iy + 10,
            iw.saturating_sub(74),
            i18n::tr("Focus", "专注"),
            Color::rgb(255, 224, 178),
            None,
        );
        fb.draw_str(
            ix + iw.saturating_sub(44),
            iy + 10,
            &t_str,
            Color::rgb(255, 188, 66),
            None,
        );
    } else if ctx.now_playing_active {
        // Compact Dynamic Island: Mini album color dot + 3 animated emerald/white equalizer bars
        fb.fill_rounded_rect(ix + 9, iy + 7, 14, 14, 4, Color::rgb(232, 54, 96));
        fb.draw_circle_aa((ix + 16) as isize * 2, (iy + 14) as isize * 2, 4, Color::rgb(255, 206, 220));

        let max_t = iw.saturating_sub(56);
        let t_fit = fit_str_px(ctx.now_playing_title, max_t);
        fb.draw_str_clipped(ix + 28, iy + 10, max_t, t_fit.as_str(), Color::rgb(245, 248, 255), None);

        let eq_x = ix + iw.saturating_sub(22);
        let phase = (dt.second as usize) % 4;
        let bars = [
            if ctx.now_playing_playing { 6 + ((phase * 3) % 8) } else { 4 },
            if ctx.now_playing_playing { 10 + ((phase * 5) % 6) } else { 6 },
            if ctx.now_playing_playing { 7 + ((phase * 7) % 7) } else { 4 },
        ];
        for (bi, &bh) in bars.iter().enumerate() {
            let col = if bi == 1 {
                color::WHITE
            } else {
                Color::rgb(52, 211, 153)
            };
            fb.fill_rounded_rect(eq_x + bi * 5, iy + 21 - bh, 3, bh, 1, col);
        }
    } else {
        // Realistic dark-sapphire front camera lens ring (#0C1830 with soft #1E3A6E inner glint)
        let cam_cx2 = (ix + iw.saturating_sub(18)) as isize * 2;
        let cam_cy2 = (iy + 14) as isize * 2;
        fb.draw_circle_aa(cam_cx2, cam_cy2, 10, Color::rgb(12, 24, 48));
        fb.draw_circle_aa(cam_cx2, cam_cy2, 7, Color::rgb(5, 9, 18));
        fb.draw_circle_aa(cam_cx2, cam_cy2, 4, Color::rgb(12, 24, 48));
        fb.draw_circle_aa_alpha(cam_cx2 - 2, cam_cy2 - 2, 2, Color::rgb(30, 58, 110), 175);
    }
}

/// Redraws ONLY the iOS 18 top status bar + Dynamic Island pill cleanly on tick.
pub fn draw_ios_statusbar_only(fb: &mut Framebuffer, ctx: &UiChromeContext<'_>) {
    let (vx, vy, vw, vh) = ios_viewport(ctx.screen_w, ctx.screen_h);
    let pal = ctx.pal;
    let bar_h = if ctx.dynamic_island_expanded {
        98usize
    } else {
        IOS_STATUS_H
    };

    // Restore wallpaper strip inside the phone status area so Dynamic Island never smudges
    if !wallpaper::render_subrect(fb, ctx.screen_w, ctx.screen_h, vx, vy, vw, bar_h.min(vh)) {
        fb.fill_gradient_v_region(
            vx,
            vy,
            vw,
            bar_h.min(vh),
            ctx.screen_h,
            pal.desktop_top,
            pal.desktop_bottom,
        );
    }

    // Subtle dark scrim at top when app is open for razor-sharp status legibility
    if !ctx.ios_home_active {
        fb.fill_rect_alpha(vx, vy, vw, IOS_STATUS_H, Color::rgb(10, 14, 24), 195);
    }

    // Left: bold iOS RTC clock (HH:MM)
    let dt = rtc::read();
    let mut clk = StackBuf::<16>::new();
    let _ = write!(clk, "{:02}:{:02}", dt.hour, dt.minute);
    let use_ttf = ttf::info().is_some() || ttf::has_cjk_ttf();
    ttf::draw_str_shadowed(
        fb,
        vx + 22,
        vy + if use_ttf { 14 } else { 16 },
        clk.as_str(),
        13,
        color::WHITE,
        128,
        56,
    );

    // Right: Authentic frosted "Done" pill in Edit Mode, otherwise Signal + Wi-Fi + Battery
    if ctx.ios_edit_mode && ctx.ios_home_active {
        let (dx, dy, dw, dh) = ios_done_pill_rect(vx, vy, vw);
        let done_lbl = i18n::tr("Done", "完成");
        fb.draw_glass_panel(
            dx,
            dy,
            dw,
            dh,
            11,
            Color::rgb(245, 248, 255),
            165,
            color::WHITE,
            0,
            true,
        );
        let tw = ttf::text_width_px(done_lbl, 12);
        let tx = dx + dw.saturating_sub(tw) / 2;
        ttf::draw_str(fb, tx, dy + if use_ttf { 5 } else { 7 }, done_lbl, 12, Color::rgb(18, 22, 32), dw);
    } else {
        let bat_x = vx + vw.saturating_sub(44);
        draw_battery_icon(fb, bat_x, vy + 15, IOS_BATTERY_PCT, color::WHITE);
        let wifi_x = bat_x.saturating_sub(20);
        icons::draw_wifi_icon(fb, wifi_x, vy + 16, net::is_up() || httpd::is_enabled(), color::WHITE);
        let sig_x = wifi_x.saturating_sub(20);
        draw_signal_bars(fb, sig_x, vy + 15, 4, color::WHITE);
    }

    // Center: Authentic pitch-black #000000 Dynamic Island with crisp hardware specular rim
    draw_ios_dynamic_island(fb, ctx, vx, vy, vw);
}

fn draw_ios_springboard(fb: &mut Framebuffer, ctx: &UiChromeContext<'_>, vx: usize, vy: usize, vw: usize, vh: usize) {
    let g = ios_springboard_geom(vw, vh);
    let pal = ctx.pal;
    let is_light = ctx.theme == Theme::Light;
    let dt = rtc::read();
    let use_ttf = ttf::info().is_some() || ttf::has_cjk_ttf();

    // 1. Row 1: Two Side-by-Side Consumer-Grade Apple Liquid Glass Widgets (r=22, ZERO 1px grey borders!)
    let wx0 = vx + g.pad;
    let wy0 = vy + g.widget_y;

    // Left Widget: Clock & Status (Page 0) / Weather (Page 1) / Super Device (Page 2)
    fb.draw_soft_shadow(wx0, wy0, g.widget_w, g.widget_h, 22, 12, 5, 96);
    match ctx.ios_widget_page % 3 {
        1 => {
            fb.fill_rounded_gradient_v(
                wx0,
                wy0,
                g.widget_w,
                g.widget_h,
                22,
                Color::rgb(28, 126, 232),
                Color::rgb(24, 62, 148),
            );
            fb.fill_rect_alpha(wx0 + 22, wy0 + 1, g.widget_w.saturating_sub(44), 1, color::WHITE, 54);
            ttf::draw_str_shadowed(
                fb,
                wx0 + 14,
                wy0 + 13,
                i18n::tr("Weather", "天气"),
                12,
                Color::rgb(224, 240, 255),
                90,
                g.widget_w.saturating_sub(48),
            );
            fb.draw_circle_aa(
                (wx0 + g.widget_w.saturating_sub(24)) as isize * 2,
                (wy0 + 24) as isize * 2,
                18,
                Color::rgb(253, 224, 71),
            );
            ttf::draw_str_shadowed(fb, wx0 + 14, wy0 + 34, "22°", 28, color::WHITE, 100, g.widget_w.saturating_sub(24));
            ttf::draw_str(
                fb,
                wx0 + 14,
                wy0 + 68,
                i18n::tr("Clear · AQI 24", "晴朗 · 空气优"),
                12,
                Color::rgb(220, 238, 255),
                g.widget_w.saturating_sub(24),
            );
            let badge_y = wy0 + g.widget_h.saturating_sub(26);
            if let Some(rem) = crate::gfx::calendar::next_upcoming_summary() {
                let fit = fit_str_px(&rem, g.widget_w.saturating_sub(28));
                ttf::draw_str(fb, wx0 + 14, badge_y, fit.as_str(), 11, Color::rgb(235, 244, 255), g.widget_w.saturating_sub(28));
            } else {
                let mut cal_s = StackBuf::<24>::new();
                let _ = write!(cal_s, "{:04}-{:02}-{:02}", dt.year, dt.month, dt.day);
                ttf::draw_str(fb, wx0 + 14, badge_y, cal_s.as_str(), 11, Color::rgb(235, 244, 255), g.widget_w.saturating_sub(28));
            }
        }
        2 => {
            fb.fill_rounded_gradient_v(
                wx0,
                wy0,
                g.widget_w,
                g.widget_h,
                22,
                Color::rgb(18, 94, 118),
                Color::rgb(18, 36, 78),
            );
            fb.fill_rect_alpha(wx0 + 22, wy0 + 1, g.widget_w.saturating_sub(44), 1, color::WHITE, 52);
            ttf::draw_str_shadowed(
                fb,
                wx0 + 14,
                wy0 + 14,
                i18n::tr("Continuity", "接力互联"),
                12,
                Color::rgb(167, 243, 208),
                90,
                g.widget_w.saturating_sub(28),
            );
            let mut peer_s = StackBuf::<24>::new();
            let _ = write!(peer_s, "{} Devices", ctx.superdev_peers.max(1));
            ttf::draw_str_shadowed(fb, wx0 + 14, wy0 + 38, peer_s.as_str(), 18, color::WHITE, 90, g.widget_w.saturating_sub(28));
            ttf::draw_str(
                fb,
                wx0 + 14,
                wy0 + 66,
                i18n::tr("AirDrop & Handoff", "隔空投送与接力"),
                11,
                Color::rgb(198, 246, 224),
                g.widget_w.saturating_sub(28),
            );
            let badge_y = wy0 + g.widget_h.saturating_sub(24);
            ttf::draw_str(
                fb,
                wx0 + 14,
                badge_y,
                i18n::tr("Nearby Ready", "附近设备就绪"),
                11,
                Color::rgb(110, 231, 183),
                g.widget_w.saturating_sub(28),
            );
        }
        _ => {
            // Borderless Frosted Liquid Glass r=22 Clock & Continuity Widget (balanced vertical rhythm)
            fb.draw_glass_panel(
                wx0,
                wy0,
                g.widget_w,
                g.widget_h,
                22,
                if is_light {
                    Color::rgb(245, 248, 255)
                } else {
                    Color::rgb(20, 28, 48)
                },
                if is_light { 154 } else { 118 },
                color::WHITE,
                0,
                true,
            );

            let clock_fg = if is_light {
                pal.text_primary
            } else {
                color::WHITE
            };
            let sub_fg = if is_light {
                pal.text_muted
            } else {
                Color::rgb(198, 212, 238)
            };
            let wd = ios_weekday_short(dt.year, dt.month, dt.day);
            let mut date_s = StackBuf::<28>::new();
            let _ = write!(date_s, "{:04}-{:02}-{:02} · {}", dt.year, dt.month, dt.day, wd);
            let date_fg = if is_light {
                pal.accent
            } else {
                Color::rgb(162, 204, 255)
            };
            ttf::draw_str(
                fb,
                wx0 + 14,
                wy0 + 13,
                date_s.as_str(),
                11,
                date_fg,
                g.widget_w.saturating_sub(24),
            );

            let mut time_s = StackBuf::<16>::new();
            let _ = write!(time_s, "{:02}:{:02}", dt.hour, dt.minute);
            let clock_px: u16 = if g.widget_h >= 134 { 34 } else if g.widget_h >= 118 { 28 } else { 24 };
            let clock_y = wy0 + if g.widget_h >= 134 { 32 } else { 28 };
            if use_ttf {
                ttf::draw_str_shadowed(
                    fb,
                    wx0 + 14,
                    clock_y,
                    time_s.as_str(),
                    clock_px,
                    clock_fg,
                    110,
                    g.widget_w.saturating_sub(24),
                );
            } else {
                icons::draw_vector_digits_aa(fb, wx0 + 14, clock_y + 2, time_s.as_str(), 24, clock_fg);
            }

            // Balanced Continuity Sync subtitle + subtle frosted divider above live footer
            let div_y = wy0 + g.widget_h.saturating_sub(if g.widget_h >= 134 { 40 } else { 34 });
            if g.widget_h >= 118 {
                let sync_y = div_y.saturating_sub(if g.widget_h >= 134 { 20 } else { 16 });
                let mut sync_s = StackBuf::<36>::new();
                let peers = ctx.superdev_peers.max(1);
                if i18n::is_zh() {
                    let _ = write!(sync_s, "接力就绪 · {} 台设备", peers);
                } else {
                    let _ = write!(sync_s, "Continuity · {} Peer", peers);
                }
                ttf::draw_str(
                    fb,
                    wx0 + 14,
                    sync_y,
                    sync_s.as_str(),
                    11,
                    sub_fg,
                    g.widget_w.saturating_sub(24),
                );
            }
            if div_y > wy0 + 54 {
                fb.fill_rect_alpha(
                    wx0 + 14,
                    div_y,
                    g.widget_w.saturating_sub(28),
                    1,
                    if is_light { Color::rgb(0, 0, 0) } else { color::WHITE },
                    if is_light { 18 } else { 28 },
                );
            }

            // Quiet Apple status footer: emerald online dot + Online/Ready + right-aligned 96% battery
            let row_y = wy0 + g.widget_h.saturating_sub(26);
            let net_up = net::is_up() || httpd::is_enabled();
            let dot_col = if net_up {
                Color::rgb(52, 211, 102)
            } else {
                Color::rgb(110, 231, 183)
            };
            fb.draw_circle_aa((wx0 + 18) as isize * 2, (row_y + 6) as isize * 2, 7, dot_col);
            let net_lbl = if net_up {
                i18n::tr("Online", "在线")
            } else {
                i18n::tr("Ready", "就绪")
            };
            ttf::draw_str(fb, wx0 + 27, row_y, net_lbl, 11, clock_fg, g.widget_w.saturating_sub(88));

            let bat_w = 26usize;
            let bat_x = wx0 + g.widget_w.saturating_sub(bat_w + 12);
            draw_battery_icon(fb, bat_x, row_y + 1, IOS_BATTERY_PCT, clock_fg);
            let mut pct_s = StackBuf::<8>::new();
            let _ = write!(pct_s, "{}%", IOS_BATTERY_PCT);
            let pct_w = ttf::text_width_px(pct_s.as_str(), 11);
            let pct_x = bat_x.saturating_sub(pct_w + 5);
            if pct_x > wx0 + 62 {
                ttf::draw_str(fb, pct_x, row_y, pct_s.as_str(), 11, sub_fg, pct_w + 2);
            }
        }
    }

    // Right Widget: Borderless Frosted Liquid Glass r=22 Apple Music Widget with Real Album Cover Art
    let wx1 = wx0 + g.widget_w + g.widget_gap;
    fb.draw_soft_shadow(wx1, wy0, g.widget_w, g.widget_h, 22, 12, 5, 104);
    fb.draw_glass_panel(
        wx1,
        wy0,
        g.widget_w,
        g.widget_h,
        22,
        Color::rgb(112, 28, 66),
        166,
        color::WHITE,
        0,
        true,
    );

    let art_sz = if g.widget_h >= 134 {
        42usize
    } else if g.widget_h >= 118 {
        36usize
    } else {
        30usize
    };
    let art_x = wx1 + 12;
    let art_y = wy0 + 12;
    if !wallpaper::draw_album_art_thumb(fb, art_x, art_y, art_sz, art_sz, 10) {
        icons::draw_dock_icon(fb, art_x, art_y, art_sz, 11);
    }
    fb.draw_rounded_rect_outline_alpha(art_x, art_y, art_sz, art_sz, 10, color::WHITE, 46);

    let m_title = if ctx.now_playing_active && !ctx.now_playing_title.is_empty() {
        ctx.now_playing_title
    } else {
        "Sequoia Nocturne"
    };
    let m_sub = if ctx.now_playing_active && !ctx.now_playing_sub.is_empty() {
        ctx.now_playing_sub
    } else {
        "WMOS Studio · MP3"
    };
    let text_x = art_x + art_sz + 9;
    let text_w = (wx1 + g.widget_w).saturating_sub(text_x + 10);
    let mt_fit = fit_str_px(m_title, text_w);
    let ms_fit = fit_str_px(m_sub, text_w);
    ttf::draw_str_shadowed(fb, text_x, art_y + 3, mt_fit.as_str(), 12, color::WHITE, 110, text_w);
    ttf::draw_str(fb, text_x, art_y + 21, ms_fit.as_str(), 11, Color::rgb(242, 206, 224), text_w);

    // Interactive Play/Pause & Next (>>) transport pills (exact locked geometry)
    let ((r_px, r_py, p_w, p_h), (r_nx, r_ny, n_w, n_h)) =
        ios_music_widget_buttons(g.pad + g.widget_w + g.widget_gap, g.widget_y, g.widget_w, g.widget_h);
    let (px, py) = (vx + r_px, vy + r_py);
    let (nx, ny) = (vx + r_nx, vy + r_ny);

    // Balanced rounded progress track + timestamps positioned cleanly between cover art and buttons
    let art_bot = art_y + art_sz;
    let mid_space = py.saturating_sub(art_bot);
    let pbar_y = art_bot + mid_space.saturating_sub(20) / 2;
    let pbar_w = g.widget_w.saturating_sub(24);
    fb.fill_rounded_rect_alpha(wx1 + 12, pbar_y, pbar_w, 4, 2, color::WHITE, 56);
    let st = crate::drivers::audio::stream_status();
    let pct = if ctx.now_playing_active {
        ctx.now_playing_pct.min(100)
    } else if st.active && st.duration_ms > 0 {
        ((st.pos_ms as usize * 100) / st.duration_ms as usize).min(100)
    } else {
        0
    };
    let fill_w = if pct == 0 {
        0
    } else {
        ((pbar_w * pct) / 100).max(6)
    };
    if fill_w > 0 {
        fb.fill_rounded_rect(wx1 + 12, pbar_y, fill_w, 4, 2, color::WHITE);
    }

    let mut t_left = StackBuf::<12>::new();
    let mut t_right = StackBuf::<16>::new();
    if st.active && st.duration_ms > 0 {
        let cur_s = (st.pos_ms / 1000) as usize;
        let tot_s = (st.duration_ms / 1000).max(1) as usize;
        let _ = write!(t_left, "{:02}:{:02}", cur_s / 60, cur_s % 60);
        let _ = write!(t_right, "{:02}:{:02}", tot_s / 60, tot_s % 60);
    } else if ctx.now_playing_active {
        let _ = write!(t_left, "{:02}%", pct);
        let _ = write!(t_right, "MP3");
    } else {
        let _ = write!(t_left, "00:00");
        let _ = write!(t_right, "{}", i18n::tr("Ready", "待播"));
    }
    let ts_y = pbar_y + 7;
    ttf::draw_str(fb, wx1 + 12, ts_y, t_left.as_str(), 10, Color::rgb(232, 204, 222), 44);
    let tr_w = ttf::text_width_px(t_right.as_str(), 10);
    ttf::draw_str(
        fb,
        wx1 + g.widget_w.saturating_sub(tr_w + 12),
        ts_y,
        t_right.as_str(),
        10,
        Color::rgb(212, 184, 204),
        48,
    );

    let (mx_ptr, my_ptr) = ctx.mouse_pos;
    let p_hov = mx_ptr >= px && mx_ptr < px + p_w && my_ptr >= py && my_ptr < py + p_h;
    let n_hov = mx_ptr >= nx && mx_ptr < nx + n_w && my_ptr >= ny && my_ptr < ny + n_h;

    fb.fill_rounded_rect_alpha(px, py, p_w, p_h, p_h / 2, color::WHITE, if p_hov { 242 } else { 220 });
    if ctx.now_playing_active && ctx.now_playing_playing {
        icons::draw_pause_bars_aa(fb, px + p_w / 2, py + p_h / 2, 5, Color::rgb(96, 22, 56));
    } else {
        icons::draw_play_tri_aa(fb, px + p_w / 2, py + p_h / 2, 5, Color::rgb(96, 22, 56));
    }

    fb.fill_rounded_rect_alpha(nx, ny, n_w, n_h, n_h / 2, color::WHITE, if n_hov { 82 } else { 52 });
    icons::draw_next_glyph_aa(fb, nx + n_w / 2, ny + n_h / 2, 4, color::WHITE);

    // 2. Rows 2-4: Page 0 = Symmetrical 3x3 SpringBoard Grid of the 9 unique non-Dock apps (zero Dock duplicates!)
    if ctx.ios_page == 0 {
        let grid_apps = ios_home_grid_apps(&ctx.ios_order);
        for (grid_slot, &(orig_slot, idx)) in grid_apps.iter().enumerate() {
            let col = grid_slot % 3;
            let row = grid_slot / 3;
            let cx = vx + g.pad + col * g.cell_w;
            let cy = vy + g.grid_y + row * g.cell_h;
            let ix = cx + g.cell_w.saturating_sub(g.icon_sz) / 2;
            let iy = cy + 2;

            draw_ios_app_icon(fb, ix, iy, g.icon_sz, idx);

            if ctx.ios_edit_mode {
                let is_sel = ctx.ios_edit_selected == Some(orig_slot);
                if is_sel {
                    let r = (g.icon_sz * 24 / 100).max(8);
                    fb.draw_squircle_rim_aa(
                        ix.saturating_sub(2),
                        iy.saturating_sub(2),
                        g.icon_sz + 4,
                        g.icon_sz + 4,
                        r + 1,
                        Color::rgb(250, 204, 21),
                        230,
                    );
                }
                // Sleek soft translucent circular minus badge (zero raw ASCII boxes!)
                let bcx2 = (ix + 3) as isize * 2;
                let bcy2 = (iy + 3) as isize * 2;
                fb.draw_circle_aa_alpha(
                    bcx2,
                    bcy2 + 2,
                    17,
                    Color::rgb(0, 0, 0),
                    72,
                );
                fb.draw_circle_aa_alpha(
                    bcx2,
                    bcy2,
                    16,
                    if is_sel {
                        Color::rgb(250, 204, 21)
                    } else {
                        Color::rgb(236, 240, 248)
                    },
                    220,
                );
                fb.fill_rounded_rect(
                    ix.saturating_sub(1),
                    iy + 2,
                    8,
                    2,
                    1,
                    Color::rgb(34, 40, 52),
                );
            }

            // Subtle dark scrim pill behind floating iOS 18 SpringBoard label so text never fights bright wallpaper highlights
            let lbl = ios_app_label(idx);
            let ly = iy + g.icon_sz + 6;
            let max_lw = g.cell_w.saturating_sub(6);
            let lw = ttf::text_width_px(lbl, 11).min(max_lw);
            let lx = cx + g.cell_w.saturating_sub(lw) / 2;
            let pill_w = (lw + 10).min(g.cell_w.saturating_sub(2));
            let pill_x = cx + g.cell_w.saturating_sub(pill_w) / 2;
            fb.fill_rounded_rect_alpha(
                pill_x,
                ly.saturating_sub(1),
                pill_w,
                14,
                7,
                Color::rgb(8, 12, 22),
                74,
            );
            ttf::draw_str_shadowed(fb, lx, ly, lbl, 11, color::WHITE, 210, max_lw);
        }
    } else {
        // Page 1: iOS 18 App Library Categorized Folders + Multi-Device Continuity Card
        let cats: [(&str, [usize; 4]); 3] = [
            (i18n::tr("Media & Web", "影音与互联"), [9, 10, 11, 6]),
            (i18n::tr("Productivity", "效率与日历"), [12, 2, 3, 5]),
            (i18n::tr("System & Dev", "系统与开发"), [1, 0, 7, 8]),
        ];
        let f_gap = 12usize;
        let f_w = (vw.saturating_sub(g.pad * 2 + f_gap)) / 2;
        let f_h = 136usize.min((g.dots_y.saturating_sub(g.grid_y + 20)) / 2);
        for (ci, &(cname, apps)) in cats.iter().enumerate() {
            let col = ci % 2;
            let row = ci / 2;
            let fx = vx + g.pad + col * (f_w + f_gap);
            let fy = vy + g.grid_y + row * (f_h + f_gap);
            fb.draw_soft_shadow(fx, fy, f_w, f_h, 22, 8, 4, 90);
            fb.draw_glass_panel(
                fx,
                fy,
                f_w,
                f_h,
                22,
                pal.dock_bg,
                if is_light { 176 } else { 154 },
                color::WHITE,
                0,
                true,
            );
            let sub_sz = ((f_h.saturating_sub(36)) / 2).clamp(28, 44);
            let sgap = 10usize;
            let grid_w = sub_sz * 2 + sgap;
            let gx0 = fx + f_w.saturating_sub(grid_w) / 2;
            let gy0 = fy + 10;
            for (ai, &app_idx) in apps.iter().enumerate() {
                let ax = gx0 + (ai % 2) * (sub_sz + sgap);
                let ay = gy0 + (ai / 2) * (sub_sz + 8);
                draw_ios_app_icon(fb, ax, ay, sub_sz, app_idx);
            }
            let clw = ttf::text_width_px(cname, 11).min(f_w.saturating_sub(10));
            let clx = fx + f_w.saturating_sub(clw) / 2;
            ttf::draw_str_shadowed(
                fb,
                clx,
                fy + f_h.saturating_sub(18),
                cname,
                11,
                color::WHITE,
                200,
                f_w.saturating_sub(10),
            );
        }
        // Bottom-Right Folder Slot: Apple Continuity Form-Factor Switcher Card
        let fx = vx + g.pad + f_w + f_gap;
        let fy = vy + g.grid_y + f_h + f_gap;
        fb.draw_soft_shadow(fx, fy, f_w, f_h, 22, 8, 4, 90);
        fb.draw_glass_panel(
            fx,
            fy,
            f_w,
            f_h,
            22,
            Color::rgb(20, 32, 58),
            175,
            color::WHITE,
            0,
            true,
        );
        fb.draw_str_centered(
            fx + 4,
            fy + 12,
            f_w - 8,
            i18n::tr("Continuity", "多端切换"),
            Color::rgb(148, 210, 255),
            None,
        );
        let btns = [
            ("macOS PC", pal.accent),
            ("iPadOS 18", Color::rgb(99, 102, 241)),
            (
                i18n::tr("Super Device", "超级终端"),
                if ctx.superdev_open {
                    Color::rgb(52, 211, 153)
                } else {
                    Color::rgb(16, 185, 129)
                },
            ),
        ];
        let bh = ((f_h.saturating_sub(42)) / 3).clamp(22, 28);
        for (bi, &(blbl, bcol)) in btns.iter().enumerate() {
            let by = fy + 30 + bi * (bh + 5);
            fb.fill_rounded_rect(fx + 14, by, f_w.saturating_sub(28), bh, 8, bcol);
            fb.draw_str_centered(fx + 14, by + bh.saturating_sub(8) / 2, f_w.saturating_sub(28), blbl, color::WHITE, None);
        }
    }

    // 2b. Page Indicator Dots (Page 1 Home / Page 2 App Library — 18px clearance above [Search])
    let dots_y = vy + g.dots_y;
    let dots_cx = vx + vw / 2;
    fb.fill_rounded_rect_alpha(dots_cx.saturating_sub(20), dots_y.saturating_sub(4), 40, 12, 6, Color::rgb(12, 16, 28), 96);
    for p in 0..2u8 {
        let dx = dots_cx.saturating_sub(7) + (p as usize) * 14;
        let col = if ctx.ios_page == p {
            color::WHITE
        } else {
            Color::rgb(138, 150, 174)
        };
        fb.draw_circle_aa(dx as isize * 2, (dots_y + 2) as isize * 2, if ctx.ios_page == p { 5 } else { 4 }, col);
    }

    // 3. Spotlight Search Pill (borderless frosted capsule)
    let sx = vx + g.spot_x;
    let sy = vy + g.spot_y;
    let spot_lbl = i18n::tr("Search", "搜索");
    let spot_cw = 12 + 6 + ttf::text_width_px(spot_lbl, 12);
    let spot_cx = sx + g.spot_w.saturating_sub(spot_cw) / 2;
    fb.fill_rounded_rect_alpha(sx, sy, g.spot_w, g.spot_h, 13, Color::rgb(22, 28, 44), 116);
    icons::draw_search_icon(fb, spot_cx, sy + 7, color::WHITE);
    ttf::draw_str_shadowed(
        fb,
        spot_cx + 18,
        sy + if use_ttf { 7 } else { 8 },
        spot_lbl,
        12,
        color::WHITE,
        110,
        g.spot_w.saturating_sub(22),
    );

    // 4. Floating Borderless iOS 18 Frosted Glass Dock (r=24, ZERO bright grey border, >= 14px above Home Indicator)
    let dx = vx + g.dock_x;
    let dy = vy + g.dock_y;
    fb.draw_soft_shadow(dx, dy, g.dock_w, g.dock_h, 24, 14, 6, 126);
    fb.draw_glass_panel(
        dx,
        dy,
        g.dock_w,
        g.dock_h,
        24,
        pal.dock_bg,
        if is_light { 128 } else { 98 },
        color::WHITE,
        0,
        true,
    );
    let slot_w = g.dock_w / IOS_DOCK_APPS.len();
    for (slot, &app_idx) in IOS_DOCK_APPS.iter().enumerate() {
        let tx = dx + slot * slot_w + slot_w.saturating_sub(g.dock_icon) / 2;
        let ty = dy + g.dock_h.saturating_sub(g.dock_icon) / 2;
        draw_ios_app_icon(fb, tx, ty, g.dock_icon, app_idx);
    }
}

fn draw_ios_landscape_bezel(fb: &mut Framebuffer, ctx: &UiChromeContext<'_>, vx: usize, vy: usize, vw: usize, vh: usize) {
    // Dimmed desktop backdrop + subtle Titanium iPhone 16 Pro frame
    fb.fill_rect_alpha(0, 0, ctx.screen_w, ctx.screen_h, Color::rgb(6, 10, 18), 148);

    // Quick form-factor switcher pill in top-left of desktop surround
    let bar_x = 16usize;
    let bar_y = 14usize;
    fb.draw_glass_panel(bar_x, bar_y, 224, 30, 15, Color::rgb(20, 26, 40), 186, color::WHITE, 72, true);
    let pills = [
        ("Mac", false),
        ("iPad", false),
        ("iPhone", true),
    ];
    for (i, &(lbl, active)) in pills.iter().enumerate() {
        let px = bar_x + 6 + i * 71;
        if active {
            fb.fill_rounded_rect(px, bar_y + 4, 68, 22, 11, ctx.pal.accent);
        }
        fb.draw_str_centered(px, bar_y + 11, 68, lbl, color::WHITE, None);
    }

    // Outer Titanium iPhone 16 Pro Bezel + side hardware buttons
    let bx = vx.saturating_sub(10);
    let by = vy.saturating_sub(10);
    let bw = vw + 20;
    let bh = vh + 20;
    fb.draw_soft_shadow(bx, by, bw, bh, 34, 18, 8, 165);
    fb.fill_rounded_rect(bx, by, bw, bh, 34, Color::rgb(52, 56, 66));
    fb.draw_rounded_rect_outline_alpha(bx, by, bw, bh, 34, Color::rgb(172, 180, 198), 150);
    fb.fill_rounded_rect(vx.saturating_sub(4), vy.saturating_sub(4), vw + 8, vh + 8, 28, Color::rgb(8, 10, 14));
    // Side power & volume rockers
    fb.fill_rect(bx.saturating_sub(3), by + 110, 3, 28, Color::rgb(96, 102, 116));
    fb.fill_rect(bx.saturating_sub(3), by + 150, 3, 46, Color::rgb(96, 102, 116));
    fb.fill_rect(bx + bw, by + 136, 3, 62, Color::rgb(96, 102, 116));
}

impl UiShellPlugin for IosPlugin {
    fn id(&self) -> UiPluginId {
        UiPluginId::Ios
    }

    fn is_macos_style(&self) -> bool {
        true
    }

    fn work_area(&self, w: usize, h: usize) -> (usize, usize, usize, usize) {
        ios_app_rect(w, h)
    }

    fn draw_background(&self, fb: &mut Framebuffer, ctx: &UiChromeContext<'_>) {
        if !wallpaper::render_to(fb, 0, 0, ctx.screen_w, ctx.screen_h) {
            fb.fill_gradient_v(
                0,
                0,
                ctx.screen_w,
                ctx.screen_h,
                ctx.pal.desktop_top,
                ctx.pal.desktop_bottom,
            );
        }
        let (vx, vy, vw, vh) = ios_viewport(ctx.screen_w, ctx.screen_h);
        if !ios_is_native_portrait(ctx.screen_w, ctx.screen_h) {
            draw_ios_landscape_bezel(fb, ctx, vx, vy, vw, vh);
            // Render crisp wallpaper inside phone viewport
            if !wallpaper::render_subrect(fb, ctx.screen_w, ctx.screen_h, vx, vy, vw, vh) {
                fb.fill_gradient_v_region(
                    vx,
                    vy,
                    vw,
                    vh,
                    ctx.screen_h,
                    ctx.pal.desktop_top,
                    ctx.pal.desktop_bottom,
                );
            }
            // Local protective top/bottom scrim inside landscape phone preview viewport
            fb.fill_rect_alpha(vx, vy, vw, IOS_STATUS_H + 18, Color::rgb(6, 10, 20), 40);
            let bot_h = 112usize.min(vh / 3);
            fb.fill_rect_alpha(vx, vy + vh.saturating_sub(bot_h), vw, bot_h, Color::rgb(6, 10, 20), 50);
        } else {
            wallpaper::draw_protective_scrim(fb, IOS_STATUS_H + 22, 48, 136, 66);
        }
        if ctx.ios_home_active {
            draw_ios_springboard(fb, ctx, vx, vy, vw, vh);
        }
    }

    fn draw_chrome(&self, fb: &mut Framebuffer, ctx: &UiChromeContext<'_>) {
        let (vx, vy, vw, vh) = ios_viewport(ctx.screen_w, ctx.screen_h);

        // 1. Single-App iOS Navigation Header (when an app is foregrounded)
        if !ctx.ios_home_active {
            let hy = vy + IOS_STATUS_H;
            fb.fill_rect(vx, hy, vw, IOS_APP_HEADER_H, Color::rgb(18, 22, 34));
            fb.draw_hline(vx, hy + IOS_APP_HEADER_H - 1, vw, Color::rgb(46, 54, 72));

            // Back to SpringBoard pill
            fb.fill_rounded_rect(vx + 8, hy + 4, 74, 22, 11, Color::rgb(40, 48, 68));
            fb.draw_str_centered(
                vx + 8,
                hy + 11,
                74,
                i18n::tr("< Home", "< 主屏幕"),
                Color::rgb(138, 198, 255),
                None,
            );

            // Centered App Title (leaving space for [KB] and [Apps] pills on the right)
            let title_w = vw.saturating_sub(220);
            let t_fit = fit_str_px(ctx.active_app_title, title_w);
            fb.draw_str_centered(vx + 86, hy + 11, title_w, t_fit.as_str(), color::WHITE, None);

            // On-Screen Touch Keyboard pill
            let sw_x = vx + vw.saturating_sub(76);
            let kb_x = sw_x.saturating_sub(48);
            fb.fill_rounded_rect(
                kb_x,
                hy + 4,
                42,
                22,
                11,
                if ctx.vkb_open {
                    ctx.pal.accent
                } else {
                    Color::rgb(40, 48, 68)
                },
            );
            fb.draw_str_centered(
                kb_x,
                hy + 11,
                42,
                i18n::tr("KB", "键盘"),
                color::WHITE,
                None,
            );

            // App Switcher pill
            fb.fill_rounded_rect(
                sw_x,
                hy + 4,
                68,
                22,
                11,
                if ctx.ios_switcher_open {
                    ctx.pal.accent
                } else {
                    Color::rgb(40, 48, 68)
                },
            );
            fb.draw_str_centered(
                sw_x,
                hy + 11,
                68,
                i18n::tr("Apps", "多任务"),
                color::WHITE,
                None,
            );
        }

        // 2. Top Status Bar + Dynamic Island (drawn last so Expanded Island sits above app header)
        draw_ios_statusbar_only(fb, ctx);

        // 3. Bottom iOS Home Indicator Bar
        let bar_w = 132usize.min(vw.saturating_sub(40));
        let bar_x = vx + vw.saturating_sub(bar_w) / 2;
        let bar_y = vy + vh.saturating_sub(10);
        fb.fill_rounded_rect_alpha(bar_x, bar_y, bar_w, 5, 2, color::WHITE, 225);
    }

    fn hit_test_chrome(&self, mx: usize, my: usize, ctx: &UiChromeContext<'_>) -> ChromeHit {
        let (vx, vy, vw, vh) = ios_viewport(ctx.screen_w, ctx.screen_h);

        // Landscape desktop form-factor switcher pill (top-left outside phone frame)
        if !ios_is_native_portrait(ctx.screen_w, ctx.screen_h)
            && my >= 14
            && my < 44
            && mx >= 16
            && mx < 240
        {
            if mx < 90 {
                return ChromeHit::SwitchPlugin(UiPluginId::MacOs);
            }
            if mx < 161 {
                return ChromeHit::SwitchPlugin(UiPluginId::IpadOs);
            }
            return ChromeHit::None;
        }

        if mx < vx || mx >= vx + vw || my < vy || my >= vy + vh {
            return ChromeHit::None;
        }

        // 1. Dynamic Island (Compact or Expanded)
        let (ix, iy, iw, ih) = ios_island_rect(vx, vy, vw, ctx.dynamic_island_expanded);
        if mx >= ix && mx < ix + iw && my >= iy && my < iy + ih {
            if ctx.dynamic_island_expanded && ctx.island_alert_title.is_empty() {
                let play_x = ix + iw.saturating_sub(106);
                let play_y = iy + 20;
                if my >= play_y && my < play_y + 26 {
                    if mx >= play_x && mx < play_x + 46 {
                        return ChromeHit::DynamicIslandPlayPause;
                    }
                    if mx >= play_x + 52 && mx < play_x + 96 {
                        return ChromeHit::DynamicIslandOpenMedia;
                    }
                }
            }
            return ChromeHit::DynamicIslandToggle;
        }

        // 2. Top-Left Clock -> Notification Center | Edit-Mode "Done" pill -> IosEditToggle | Top-Right -> Control Center
        if my < vy + IOS_STATUS_H {
            if ctx.ios_edit_mode && ctx.ios_home_active {
                let (dx, dy, dw, dh) = ios_done_pill_rect(vx, vy, vw);
                if mx >= dx && mx < dx + dw && my >= dy && my < dy + dh {
                    return ChromeHit::IosEditToggle;
                }
            }
            if mx < vx + 84 {
                return ChromeHit::NotifCenterToggle;
            }
            if mx >= vx + vw.saturating_sub(110) {
                return ChromeHit::ControlCenterToggle;
            }
        }

        // 3. Bottom Home Indicator bar
        if my >= vy + vh.saturating_sub(IOS_HOME_BAR_H) {
            return ChromeHit::HomeIndicator;
        }

        // 4. Single-App iOS Header Bar
        if !ctx.ios_home_active {
            let hy = vy + IOS_STATUS_H;
            if my >= hy && my < hy + IOS_APP_HEADER_H {
                let sw_x = vx + vw.saturating_sub(76);
                let kb_x = sw_x.saturating_sub(48);
                if mx < vx + 86 {
                    return ChromeHit::HomeIndicator;
                }
                if mx >= kb_x && mx < kb_x + 42 {
                    return ChromeHit::VkbToggle;
                }
                if mx >= sw_x {
                    return ChromeHit::IosSwitcherToggle;
                }
            }
            return ChromeHit::None;
        }

        // 5. SpringBoard Home Screen hit targets
        let g = ios_springboard_geom(vw, vh);
        let rx = mx - vx;
        let ry = my - vy;

        // Smart Widgets (Left = Interactive 3-Card Smart Stack, Right = Apple Music with Play/Pause & Next)
        if ry >= g.widget_y && ry < g.widget_y + g.widget_h {
            if rx >= g.pad && rx < g.pad + g.widget_w {
                return ChromeHit::IosWidgetCycle;
            }
            let wx1 = g.pad + g.widget_w + g.widget_gap;
            if rx >= wx1 && rx < wx1 + g.widget_w {
                let ((px, py, pw, ph), (nx, ny, nw, nh)) =
                    ios_music_widget_buttons(wx1, g.widget_y, g.widget_w, g.widget_h);
                if rx >= px && rx < px + pw && ry >= py && ry < py + ph {
                    return ChromeHit::IosMusicPlayPause;
                }
                if rx >= nx && rx < nx + nw && ry >= ny && ry < ny + nh {
                    return ChromeHit::IosMusicNext;
                }
                return ChromeHit::SpringBoardMusic;
            }
        }

        // Spotlight Search pill
        if rx >= g.spot_x
            && rx < g.spot_x + g.spot_w
            && ry >= g.spot_y
            && ry < g.spot_y + g.spot_h
        {
            return ChromeHit::SpotlightToggle;
        }

        // Page Indicator Dots (toggle Page 0 Home <-> Page 1 App Library)
        let dots_ry = g.dots_y;
        let dots_rcx = vw / 2;
        if ry >= dots_ry.saturating_sub(6)
            && ry < dots_ry + 12
            && rx >= dots_rcx.saturating_sub(24)
            && rx < dots_rcx + 24
        {
            return ChromeHit::IosPageSelect(if rx < dots_rcx { 0 } else { 1 });
        }

        // Floating iOS Dock (4 core apps)
        if rx >= g.dock_x
            && rx < g.dock_x + g.dock_w
            && ry >= g.dock_y
            && ry < g.dock_y + g.dock_h
        {
            let slot_w = (g.dock_w / IOS_DOCK_APPS.len()).max(1);
            let slot = ((rx - g.dock_x) / slot_w).min(IOS_DOCK_APPS.len() - 1);
            return ChromeHit::SpringBoardApp(IOS_DOCK_APPS[slot]);
        }

        if ctx.ios_page == 0 {
            // Symmetrical 3-Column x 3-Row SpringBoard Grid (9 unique non-Dock apps — matches draw_ios_springboard 1:1)
            let rows = 3usize;
            if ry >= g.grid_y
                && ry < g.grid_y + rows * g.cell_h
                && rx >= g.pad
                && rx < g.pad + 3 * g.cell_w
            {
                let col = ((rx - g.pad) / g.cell_w).min(2);
                let row = ((ry - g.grid_y) / g.cell_h).min(2);
                let grid_slot = row * 3 + col;
                let grid_apps = ios_home_grid_apps(&ctx.ios_order);
                if grid_slot < IOS_HOME_GRID_COUNT {
                    let (orig_slot, app_idx) = grid_apps[grid_slot];
                    if ctx.ios_edit_mode {
                        return ChromeHit::SpringBoardEditSlot(orig_slot);
                    }
                    return ChromeHit::SpringBoardApp(app_idx);
                }
            }
        } else {
            // Page 1: App Library Folder Mini-Icons & Continuity Device Switcher Card
            let cats: [[usize; 4]; 3] = [[9, 10, 11, 6], [12, 2, 3, 5], [1, 0, 7, 8]];
            let f_gap = 12usize;
            let f_w = (vw.saturating_sub(g.pad * 2 + f_gap)) / 2;
            let f_h = 136usize.min((g.dots_y.saturating_sub(g.grid_y + 20)) / 2);
            for (ci, apps) in cats.iter().enumerate() {
                let col = ci % 2;
                let row = ci / 2;
                let fx = g.pad + col * (f_w + f_gap);
                let fy = g.grid_y + row * (f_h + f_gap);
                if rx >= fx && rx < fx + f_w && ry >= fy && ry < fy + f_h {
                    let sub_col = if rx < fx + f_w / 2 { 0 } else { 1 };
                    let sub_row = if ry < fy + f_h / 2 { 0 } else { 1 };
                    return ChromeHit::SpringBoardApp(apps[sub_row * 2 + sub_col]);
                }
            }
            // Bottom-Right Continuity Card buttons (Mac / iPad / Super Device)
            let fx = g.pad + f_w + f_gap;
            let fy = g.grid_y + f_h + f_gap;
            if rx >= fx && rx < fx + f_w && ry >= fy + 26 && ry < fy + f_h {
                let bh = ((f_h.saturating_sub(42)) / 3).clamp(22, 28);
                let rel_y = ry.saturating_sub(fy + 30);
                let bi = rel_y / (bh + 5);
                return match bi {
                    0 => ChromeHit::SwitchPlugin(UiPluginId::MacOs),
                    1 => ChromeHit::SwitchPlugin(UiPluginId::IpadOs),
                    _ => ChromeHit::SuperDeviceToggle,
                };
            }
        }

        ChromeHit::None
    }
}

// ============================================================================
// Classic Taskbar, TTY Terminal & Kiosk Shells
// ============================================================================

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
                "WMOS v92.0.0 // Classic Pluggable UI | F2 Switch UI | F1 Spotlight | F4 Desktop | F6 Spaces",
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
            let bg = if active { pal.surface_alt } else { pal.win_bg };
            let border = if active {
                pal.accent_bright
            } else {
                pal.win_border
            };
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
            "WMOS v92.0.0 TTY | F2: Switch UI (macOS/iPadOS/iOS/Classic) | cmd: make / play --stream / space / backup / ca",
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

/// Self-test verifying WMOS v67 Apple Sequoia 7-slot menu bar geometry, iPadOS 18 interactive
/// Split View divider hit-testing, and iOS 18 Apple Music / Edit Mode HIG hit targets.
#[allow(dead_code)]
pub fn plugin_apple_v67_selftest() -> bool {
    let dummy_order: [usize; APP_COUNT] = [12, 1, 2, 3, 4, 6, 7, 8, 9, 10, 11, 0, 5];
    let dummy_z: [usize; APP_COUNT] = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12];
    let mut ctx = UiChromeContext {
        screen_w: 1280,
        screen_h: 800,
        theme: Theme::Dark,
        pal: Theme::Dark.palette(),
        active_app_title: "Finder",
        active_idx: 2,
        open_mask: [false; APP_COUNT],
        min_mask: [false; APP_COUNT],
        z_order: dummy_z,
        menu_open: None,
        spotlight_open: false,
        control_center_open: false,
        notif_center_open: false,
        superdev_open: false,
        mission_control_open: false,
        active_space: 0,
        vkb_open: false,
        ime_enabled: false,
        ios_home_active: true,
        ios_page: 0,
        ios_widget_page: 0,
        ios_edit_mode: false,
        ios_edit_selected: None,
        ios_order: dummy_order,
        superdev_peers: 1,
        dynamic_island_expanded: false,
        ios_switcher_open: false,
        ipados_split_active: true,
        ipados_split_ratio_wide: false,
        ipados_split_pct: 60,
        ipados_split_pair: None,
        notif_count: 0,
        island_alert_title: "",
        now_playing_active: true,
        now_playing_playing: true,
        now_playing_title: "Sequoia Nocturne",
        now_playing_sub: "Ambient · Studio",
        now_playing_pct: 32,
        cpu_cores: 2,
        mem_used_pct: 42,
        mouse_pos: (0, 0),
    };

    // 1. Verify macos_menu_layout_7 produces 7 strictly increasing, non-overlapping slots
    let slots = macos_menu_layout_7(ctx.active_app_title);
    for i in 0..7 {
        if slots[i].1 == 0 {
            return false;
        }
        if i + 1 < 7 && slots[i].0 + slots[i].1 >= slots[i + 1].0 {
            return false;
        }
        let cx = slots[i].0 + slots[i].1 / 2;
        if MACOS_PLUGIN.hit_test_chrome(cx, MACOS_MENU_BAR_H / 2, &ctx) != ChromeHit::MenuToggle(i) {
            return false;
        }
    }

    // 2. Verify IpadOsPlugin::hit_test_chrome detects ChromeHit::IpadSplitDivider at divider x
    let (wx, wy, ww, wh) = IPADOS_PLUGIN.work_area(ctx.screen_w, ctx.screen_h);
    let div_x_60 = ipados_split_divider_x(wx, ww, &ctx);
    let mid_y = wy + wh / 2;
    if IPADOS_PLUGIN.hit_test_chrome(div_x_60, mid_y, &ctx) != ChromeHit::IpadSplitDivider
        || IPADOS_PLUGIN.hit_test_chrome(div_x_60.saturating_sub(6), mid_y, &ctx)
            != ChromeHit::IpadSplitDivider
        || IPADOS_PLUGIN.hit_test_chrome(div_x_60 + 6, mid_y, &ctx) != ChromeHit::IpadSplitDivider
        || IPADOS_PLUGIN.hit_test_chrome(div_x_60 + 36, mid_y, &ctx) == ChromeHit::IpadSplitDivider
    {
        return false;
    }
    ctx.ipados_split_pct = 0; // fallback to ipados_split_ratio_wide (50%)
    let div_x_50 = ipados_split_divider_x(wx, ww, &ctx);
    if div_x_50 >= div_x_60
        || IPADOS_PLUGIN.hit_test_chrome(div_x_50, mid_y, &ctx) != ChromeHit::IpadSplitDivider
    {
        return false;
    }

    // 3. Verify IosPlugin::hit_test_chrome detects IosMusicPlayPause, IosMusicNext, and Edit Done
    ctx.screen_w = 544;
    ctx.screen_h = 960;
    let (vx, vy, vw, vh) = ios_viewport(ctx.screen_w, ctx.screen_h);
    let g = ios_springboard_geom(vw, vh);
    let wx1 = g.pad + g.widget_w + g.widget_gap;
    let ((px, py, pw, ph), (nx, ny, nw, nh)) =
        ios_music_widget_buttons(wx1, g.widget_y, g.widget_w, g.widget_h);
    if IOS_PLUGIN.hit_test_chrome(vx + px + pw / 2, vy + py + ph / 2, &ctx)
        != ChromeHit::IosMusicPlayPause
    {
        return false;
    }
    if IOS_PLUGIN.hit_test_chrome(vx + nx + nw / 2, vy + ny + nh / 2, &ctx)
        != ChromeHit::IosMusicNext
    {
        return false;
    }
    ctx.ios_edit_mode = true;
    let (dx, dy, dw, dh) = ios_done_pill_rect(vx, vy, vw);
    if IOS_PLUGIN.hit_test_chrome(dx + dw / 2, dy + dh / 2, &ctx) != ChromeHit::IosEditToggle {
        return false;
    }

    // 4. Verify iOS Page 0 3x3 grid excludes all 4 Dock apps (zero duplicates) and hit-tests 1:1
    ctx.ios_edit_mode = false;
    ctx.ios_page = 0;
    let grid_apps = ios_home_grid_apps(&ctx.ios_order);
    let mut seen = [false; APP_COUNT];
    for &d_app in &IOS_DOCK_APPS {
        seen[d_app] = true;
    }
    for (g_slot, &(_, app_idx)) in grid_apps.iter().enumerate() {
        if seen[app_idx] {
            return false;
        }
        seen[app_idx] = true;
        let col = g_slot % 3;
        let row = g_slot / 3;
        let gx = vx + g.pad + col * g.cell_w + g.cell_w / 2;
        let gy = vy + g.grid_y + row * g.cell_h + g.cell_h / 2;
        if IOS_PLUGIN.hit_test_chrome(gx, gy, &ctx) != ChromeHit::SpringBoardApp(app_idx) {
            return false;
        }
    }
    if !seen.iter().all(|&b| b) {
        return false;
    }

    serial_println!("[wmos] plugin_apple_v67 selftest ok menubar=ok ipad_split=ok ios_hig=ok");
    true
}

/// Updates atomic Dock click compression and 6-frame parabolic launch bounce feedback.
#[allow(dead_code)]
pub fn set_dock_feedback(pressed: Option<usize>, bounce_idx: Option<usize>, bounce_phase: u8) {
    let p_val = match pressed {
        Some(i) if i < DOCK_SLOT_COUNT => i as u8,
        _ => DOCK_NO_IDX,
    };
    let b_val = match bounce_idx {
        Some(i) if i < DOCK_SLOT_COUNT => i as u8,
        _ => DOCK_NO_IDX,
    };
    DOCK_PRESSED.store(p_val, Ordering::Relaxed);
    DOCK_BOUNCE_IDX.store(b_val, Ordering::Relaxed);
    DOCK_BOUNCE_PHASE.store(bounce_phase.min(5), Ordering::Relaxed);
}

/// Updates atomic macOS menu bar Focus / Do Not Disturb and Night Shift micro-indicator flags.
#[allow(dead_code)]
pub fn set_tray_indicators(focus_dnd: bool, night_shift: bool) {
    TRAY_FOCUS_DND.store(focus_dnd, Ordering::Relaxed);
    TRAY_NIGHT_SHIFT.store(night_shift, Ordering::Relaxed);
}

/// Updates atomic macOS menu bar Control Center hooks for AirDrop availability & screen recording.
#[allow(dead_code)]
pub fn set_tray_suite_indicators(airdrop_on: bool, recording: bool) {
    TRAY_AIRDROP_ON.store(airdrop_on, Ordering::Relaxed);
    TRAY_RECORDING_ON.store(recording, Ordering::Relaxed);
}

/// Pure-integer parabolic Q12 Dock magnification curve (`4096` = `1.0x`, peaks at `5652` = `~1.38x`).
/// Returns strictly `DOCK_MAG_Q12_ONE` when `!hovering` or `dx >= radius`.
#[inline]
pub fn dock_magnification_q12(dx: usize, radius: usize, hovering: bool) -> u32 {
    if !hovering || radius == 0 || dx >= radius {
        return DOCK_MAG_Q12_ONE;
    }
    let span = (DOCK_MAG_Q12_MAX - DOCK_MAG_Q12_ONE) as u64;
    let t = (radius - dx) as u64;
    let r2 = (radius as u64) * (radius as u64);
    let delta = (span * t * t + r2 / 2) / r2;
    DOCK_MAG_Q12_ONE + (delta as u32).min(DOCK_MAG_Q12_MAX - DOCK_MAG_Q12_ONE)
}

/// Converts a logical base Dock tile size and Q12 magnification scale into integer pixel size.
#[inline]
pub const fn dock_magnified_size(base_tile: usize, q12_scale: u32) -> usize {
    ((base_tile as u64 * q12_scale as u64 + (DOCK_MAG_Q12_ONE as u64 / 2))
        / DOCK_MAG_Q12_ONE as u64) as usize
}

/// Bitmask state tracking which apps are pinned ("Keep in Dock").
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DockPinState {
    pub pinned_mask: u16,
}

impl DockPinState {
    #[inline]
    pub const fn is_pinned(self, app_idx: usize) -> bool {
        if app_idx >= APP_COUNT {
            return false;
        }
        (self.pinned_mask & (1u16 << app_idx)) != 0
    }

    #[inline]
    #[allow(dead_code)]
    pub fn set_pinned(&mut self, app_idx: usize, pinned: bool) {
        if app_idx >= APP_COUNT {
            return;
        }
        let bit = 1u16 << app_idx;
        if pinned {
            self.pinned_mask |= bit;
        } else {
            self.pinned_mask &= !bit;
        }
    }

    #[inline]
    #[allow(dead_code)]
    pub fn toggle_pin(&mut self, app_idx: usize) -> bool {
        let next = !self.is_pinned(app_idx);
        self.set_pinned(app_idx, next);
        next
    }
}

/// Returns the current global Dock pin / keep-in-dock bitmask state.
#[allow(dead_code)]
pub fn dock_pin_state() -> DockPinState {
    DockPinState {
        pinned_mask: DOCK_PINNED_MASK.load(Ordering::Relaxed),
    }
}

/// Sets the pinned ("Keep in Dock") state for `app_idx` and returns the new value.
#[allow(dead_code)]
pub fn set_dock_app_pinned(app_idx: usize, pinned: bool) -> bool {
    if app_idx >= APP_COUNT {
        return false;
    }
    let bit = 1u16 << app_idx;
    if pinned {
        DOCK_PINNED_MASK.fetch_or(bit, Ordering::Relaxed);
    } else {
        DOCK_PINNED_MASK.fetch_and(!bit, Ordering::Relaxed);
    }
    pinned
}

/// Returns whether `app_idx` is pinned in the Dock.
#[allow(dead_code)]
pub fn is_dock_app_pinned(app_idx: usize) -> bool {
    dock_pin_state().is_pinned(app_idx)
}

/// Layout metadata for a minimized window thumbnail slot anchored beside the Dock Trash.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MinimizedSlotMeta {
    pub app_idx: usize,
    pub title: &'static str,
    pub thumb_w: usize,
    pub thumb_h: usize,
    pub slot_x: usize,
    pub slot_y: usize,
}

/// Computes non-overlapping thumbnail slot metadata for all currently minimized windows.
#[allow(dead_code)]
pub fn compute_minimized_dock_slots(
    screen_w: usize,
    screen_h: usize,
    min_mask: [bool; APP_COUNT],
) -> Vec<MinimizedSlotMeta> {
    let (dock_x, dock_y, dock_w, dock_h, _tile, _gap) = macos_dock_geom(screen_w, screen_h);
    let thumb_w = 42usize;
    let thumb_h = 30usize;
    let gap = 6usize;
    let slot_y = dock_y + dock_h.saturating_sub(thumb_h) / 2;
    let mut cur_x = dock_x.saturating_add(dock_w).saturating_add(10);
    let mut out = Vec::new();
    for (app_idx, &is_min) in min_mask.iter().enumerate() {
        if !is_min {
            continue;
        }
        if cur_x + thumb_w > screen_w.saturating_sub(8) {
            break;
        }
        out.push(MinimizedSlotMeta {
            app_idx,
            title: short_app_label(app_idx),
            thumb_w,
            thumb_h,
            slot_x: cur_x,
            slot_y,
        });
        cur_x += thumb_w + gap;
    }
    out
}

/// iOS 18 Home Screen icon appearance customization mode.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum IconAppearanceMode {
    #[default]
    Default,
    Dark,
    Tinted(u32),
}

/// Returns the active iOS 18 icon appearance mode (`Default` on boot).
#[allow(dead_code)]
pub fn icon_appearance_mode() -> IconAppearanceMode {
    match ICON_APPEARANCE_TAG.load(Ordering::Relaxed) {
        1 => IconAppearanceMode::Dark,
        2 => IconAppearanceMode::Tinted(ICON_TINT_RGB.load(Ordering::Relaxed) & 0x00FF_FFFF),
        _ => IconAppearanceMode::Default,
    }
}

/// Updates the active iOS 18 icon appearance mode.
#[allow(dead_code)]
pub fn set_icon_appearance_mode(mode: IconAppearanceMode) {
    match mode {
        IconAppearanceMode::Default => ICON_APPEARANCE_TAG.store(0, Ordering::Relaxed),
        IconAppearanceMode::Dark => ICON_APPEARANCE_TAG.store(1, Ordering::Relaxed),
        IconAppearanceMode::Tinted(rgb) => {
            ICON_TINT_RGB.store(rgb & 0x00FF_FFFF, Ordering::Relaxed);
            ICON_APPEARANCE_TAG.store(2, Ordering::Relaxed);
        }
    }
}

/// Applies pure-integer Dark or Tinted color transformation for iOS 18 icon palettes.
#[inline]
pub fn transform_icon_color(col: Color, mode: IconAppearanceMode) -> Color {
    match mode {
        IconAppearanceMode::Default => col,
        IconAppearanceMode::Dark => {
            let luma = ((col.r as u32 * 77 + col.g as u32 * 150 + col.b as u32 * 29 + 128) >> 8) as u8;
            let r = ((col.r as u32 * 3 + luma as u32) / 10).min(255) as u8;
            let g = ((col.g as u32 * 3 + luma as u32) / 10).min(255) as u8;
            let b = ((col.b as u32 * 3 + luma as u32) / 10 + 14).min(255) as u8;
            Color::rgb(r, g, b)
        }
        IconAppearanceMode::Tinted(rgb) => {
            let tr = (rgb >> 16) & 0xFF;
            let tg = (rgb >> 8) & 0xFF;
            let tb = rgb & 0xFF;
            let luma = (col.r as u32 * 77 + col.g as u32 * 150 + col.b as u32 * 29 + 128) >> 8;
            let gain = 64 + (luma * 191) / 255;
            Color::rgb(
                ((tr * gain + 127) / 255).min(255) as u8,
                ((tg * gain + 127) / 255).min(255) as u8,
                ((tb * gain + 127) / 255).min(255) as u8,
            )
        }
    }
}

/// Active iOS 18 Dynamic Island Live Activity payload variants.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(dead_code)]
pub enum LiveActivityKind {
    None,
    NowPlaying { pct: u8, playing: bool },
    CountdownTimer { remaining_sec: u32, total_sec: u32 },
    AirDropTransfer { progress_pct: u8, peer_hash: u16 },
}

/// Updates the atomic AirDrop Live Activity progress displayed in the Dynamic Island.
#[allow(dead_code)]
pub fn set_island_airdrop_progress(active: bool, pct: u8) {
    ISLAND_AIRDROP_PCT.store(pct.min(100), Ordering::Relaxed);
    ISLAND_AIRDROP_ACTIVE.store(active, Ordering::Relaxed);
}

/// Returns `(active, progress_pct)` for the Dynamic Island AirDrop Live Activity.
#[allow(dead_code)]
pub fn get_island_airdrop_progress() -> (bool, u8) {
    (
        ISLAND_AIRDROP_ACTIVE.load(Ordering::Relaxed),
        ISLAND_AIRDROP_PCT.load(Ordering::Relaxed).min(100),
    )
}

/// Pure-integer clockwise unit direction vector in Q8 starting at 12 o'clock (`(0, -256)`).
fn progress_dir_q8(pct: u8) -> (i64, i64) {
    // 16-entry quarter-circle Q8 sine table (0..=90 deg in 6-deg increments).
    const SIN_Q8: [i64; 16] = [
        0, 27, 53, 79, 104, 128, 150, 171, 190, 207, 222, 234, 244, 250, 254, 256,
    ];
    let deg = ((pct.min(100) as usize) * 360) / 100;
    let quad = (deg / 90) % 4;
    let rem = deg % 90;
    let idx = (rem / 6).min(15);
    let s = SIN_Q8[idx];
    let c = SIN_Q8[15 - idx];
    match quad {
        0 => (s, -c),
        1 => (c, s),
        2 => (-s, c),
        _ => (-c, -s),
    }
}

/// Renders a tap-expandable iOS 18 Dynamic Island Live Activity card into `(x, y, w, h)`.
#[allow(dead_code)]
#[allow(clippy::too_many_arguments)]
pub fn draw_live_activity_card(
    fb: &mut Framebuffer,
    x: usize,
    y: usize,
    w: usize,
    h: usize,
    kind: LiveActivityKind,
    label: &str,
    phase: u32,
) {
    if w < 48 || h < 28 {
        return;
    }
    let rad = (h / 3).clamp(14, 26);
    fb.draw_soft_shadow(x, y, w, h, rad, 10, 4, 118);
    fb.fill_rounded_rect(x, y, w, h, rad, Color::rgb(0, 0, 0));
    fb.draw_rounded_rect_outline_alpha(x, y, w, h, rad, color::WHITE, 28);

    match kind {
        LiveActivityKind::None => {
            fb.draw_str_centered(x, y + h / 2 - 4, w, label, Color::rgb(160, 174, 198), None);
        }
        LiveActivityKind::NowPlaying { pct, playing } => {
            let art_sz = h.saturating_sub(24).clamp(24, 44);
            let ay = y + h.saturating_sub(art_sz) / 2;
            fb.fill_rounded_rect(x + 12, ay, art_sz, art_sz, 9, Color::rgb(232, 54, 96));
            let tx = x + 20 + art_sz;
            let tw = w.saturating_sub(art_sz + 84);
            ttf::draw_str(fb, tx, y + 14, label, 12, color::WHITE, tw);
            ttf::draw_str(
                fb,
                tx,
                y + 32,
                if playing {
                    i18n::tr("Playing", "正在播放")
                } else {
                    i18n::tr("Paused", "已暂停")
                },
                10,
                Color::rgb(162, 176, 202),
                tw,
            );
            // Animated integer waveform equalizer bars
            let wx = x + w.saturating_sub(54);
            let wy = y + h / 2 + 10;
            for bi in 0..5usize {
                let bh = if playing {
                    6 + (((phase as usize + bi * 3) * 7) % 16)
                } else {
                    5 + (bi % 2) * 3
                };
                let bcol = if bi == 2 {
                    color::WHITE
                } else {
                    Color::rgb(255, 72, 108)
                };
                fb.fill_rounded_rect(wx + bi * 8, wy.saturating_sub(bh), 4, bh, 2, bcol);
            }
            let bar_w = w.saturating_sub(24);
            let fill_w = (bar_w * (pct.min(100) as usize)) / 100;
            fb.fill_rounded_rect(x + 12, y + h - 9, bar_w, 3, 1, Color::rgb(38, 46, 62));
            fb.fill_rounded_rect(x + 12, y + h - 9, fill_w.max(4), 3, 1, Color::rgb(255, 72, 108));
        }
        LiveActivityKind::CountdownTimer {
            remaining_sec,
            total_sec,
        } => {
            let pct = if total_sec > 0 {
                (((total_sec.saturating_sub(remaining_sec)) as u64 * 100) / total_sec as u64)
                    .min(100) as u8
            } else {
                0
            };
            let cx = x + 28;
            let cy = y + h / 2;
            fb.draw_ring_aa(cx as isize * 2, cy as isize * 2, 26, 18, Color::rgb(64, 42, 16), 220);
            if pct >= 100 {
                fb.draw_ring_aa(cx as isize * 2, cy as isize * 2, 26, 18, Color::rgb(255, 159, 10), 250);
            } else if pct > 0 {
                fb.draw_arc_aa(
                    cx as i64 * 16,
                    cy as i64 * 16,
                    176,
                    28,
                    (0, -256),
                    progress_dir_q8(pct),
                    pct > 50,
                    Color::rgb(255, 159, 10),
                    250,
                );
            }
            let mins = remaining_sec / 60;
            let secs = remaining_sec % 60;
            let mut tbuf = StackBuf::<16>::new();
            let _ = write!(tbuf, "{:02}:{:02}", mins, secs);
            ttf::draw_str(fb, x + 56, y + 15, label, 12, Color::rgb(255, 224, 178), w.saturating_sub(124));
            ttf::draw_str(fb, x + w.saturating_sub(68), y + 18, tbuf.as_str(), 14, Color::rgb(255, 188, 66), 60);
            let bar_w = w.saturating_sub(72);
            let fill_w = (bar_w * (pct as usize)) / 100;
            fb.fill_rounded_rect(x + 56, y + h - 18, bar_w, 4, 2, Color::rgb(54, 42, 24));
            fb.fill_rounded_rect(x + 56, y + h - 18, fill_w.max(4), 4, 2, Color::rgb(255, 159, 10));
        }
        LiveActivityKind::AirDropTransfer {
            progress_pct,
            peer_hash,
        } => {
            let pct = progress_pct.min(100);
            let cx = x + 30;
            let cy = y + h / 2;
            let col = if pct >= 100 {
                Color::rgb(52, 211, 153)
            } else {
                Color::rgb(56, 189, 248)
            };
            fb.draw_ring_aa(cx as isize * 2, cy as isize * 2, 28, 20, Color::rgb(26, 46, 76), 230);
            if pct >= 100 {
                fb.draw_ring_aa(cx as isize * 2, cy as isize * 2, 28, 20, col, 252);
            } else if pct > 0 {
                fb.draw_arc_aa(
                    cx as i64 * 16,
                    cy as i64 * 16,
                    192,
                    30,
                    (0, -256),
                    progress_dir_q8(pct),
                    pct > 50,
                    col,
                    252,
                );
            }
            let mut pbuf = StackBuf::<16>::new();
            let _ = write!(pbuf, "{}%", pct);
            fb.draw_str_centered(cx.saturating_sub(14), cy.saturating_sub(4), 28, pbuf.as_str(), col, None);
            ttf::draw_str(fb, x + 60, y + 16, label, 12, color::WHITE, w.saturating_sub(74));
            let mut sub = StackBuf::<32>::new();
            let _ = write!(sub, "TLS 1.3 · #{:04X}", peer_hash);
            ttf::draw_str(fb, x + 60, y + 36, sub.as_str(), 10, Color::rgb(148, 198, 242), w.saturating_sub(74));
        }
    }
}

/// Self-test verifying WMOS v92.0.0 continuous parabolic macOS Dock magnification, atomic feedback
/// & tray indicator state round-trips, iOS 18 Dynamic Island specular rim + Music widget rendering,
/// and active vs inactive macOS window depth hierarchy.
#[allow(dead_code)]
pub fn plugin_dock_v73_selftest() -> bool {
    let make_info = |fw: usize, fh: usize, ptr: *mut u8| crate::boot_info::FramebufferInfo {
        addr: ptr,
        width: fw,
        height: fh,
        pitch: fw * 4,
        bpp: 32,
        red_mask_size: 8,
        red_mask_shift: 16,
        green_mask_size: 8,
        green_mask_shift: 8,
        blue_mask_size: 8,
        blue_mask_shift: 0,
    };

    // 1. Continuous parabolic magnification peaks smoothly at pointer center & expands Dock width
    let m0 = dock_parabolic_mag(0, 42);
    let m24 = dock_parabolic_mag(24, 42);
    let m60 = dock_parabolic_mag(60, 42);
    let m160 = dock_parabolic_mag(160, 42);
    let base_lay = compute_macos_dock_layout(1280, 800, (0, 0));
    let focus_idx = DOCK_SEP_AFTER;
    let mag_lay = compute_macos_dock_layout(
        1280,
        800,
        (base_lay.icon_cx[focus_idx], base_lay.dock_y + 10),
    );
    let base_sep_l = base_lay
        .sep_x
        .saturating_sub(base_lay.icon_x[DOCK_SEP_AFTER] + base_lay.icon_sz[DOCK_SEP_AFTER]);
    let base_sep_r = base_lay.icon_x[DOCK_SEP_AFTER + 1].saturating_sub(base_lay.sep_x + 2);
    let mag_sep_l = mag_lay
        .sep_x
        .saturating_sub(mag_lay.icon_x[DOCK_SEP_AFTER] + mag_lay.icon_sz[DOCK_SEP_AFTER]);
    let mag_sep_r = mag_lay.icon_x[DOCK_SEP_AFTER + 1].saturating_sub(mag_lay.sep_x + 2);
    let dock_mag_ok = m0 > m24
        && m24 > m60
        && m60 > m160
        && m160 == 0
        && mag_lay.dock_w > base_lay.dock_w
        && mag_lay.dock_x + mag_lay.dock_w <= 1280
        && mag_lay.hovered_idx == Some(focus_idx)
        && base_sep_l == base_sep_r
        && mag_sep_l == mag_sep_r;
    if !dock_mag_ok {
        return false;
    }

    // 2. Atomic Dock feedback & tray indicator round-trip + clean reset + clickable Wi-Fi/tray
    let dummy_order: [usize; APP_COUNT] = [12, 1, 2, 3, 4, 6, 7, 8, 9, 10, 11, 0, 5];
    let dummy_z: [usize; APP_COUNT] = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12];
    let mut ctx = UiChromeContext {
        screen_w: 1280,
        screen_h: 800,
        theme: Theme::Dark,
        pal: Theme::Dark.palette(),
        active_app_title: "Finder",
        active_idx: 2,
        open_mask: [false; APP_COUNT],
        min_mask: [false; APP_COUNT],
        z_order: dummy_z,
        menu_open: None,
        spotlight_open: false,
        control_center_open: false,
        notif_center_open: false,
        superdev_open: false,
        mission_control_open: false,
        active_space: 0,
        vkb_open: false,
        ime_enabled: false,
        ios_home_active: true,
        ios_page: 0,
        ios_widget_page: 0,
        ios_edit_mode: false,
        ios_edit_selected: None,
        ios_order: dummy_order,
        superdev_peers: 2,
        dynamic_island_expanded: false,
        ios_switcher_open: false,
        ipados_split_active: true,
        ipados_split_ratio_wide: false,
        ipados_split_pct: 50,
        ipados_split_pair: None,
        notif_count: 0,
        island_alert_title: "",
        now_playing_active: true,
        now_playing_playing: true,
        now_playing_title: "Sequoia Nocturne",
        now_playing_sub: "WMOS Studio · MP3",
        now_playing_pct: 42,
        cpu_cores: 2,
        mem_used_pct: 36,
        mouse_pos: (0, 0),
    };

    set_dock_feedback(Some(2), Some(3), 2);
    set_tray_indicators(true, true);
    let tray_on = macos_tray_layout(1280, true, true);
    let wifi_hit_ok = MACOS_PLUGIN.hit_test_chrome(tray_on.wifi_x + 4, MACOS_MENU_BAR_H / 2, &ctx)
        == ChromeHit::ControlCenterToggle;
    let feedback_set_ok = read_dock_feedback() == (Some(2), Some(3), 2)
        && read_tray_indicators() == (true, true)
        && tray_on.dnd_x.is_some()
        && tray_on.ns_x.is_some()
        && wifi_hit_ok;
    set_dock_feedback(None, None, 0);
    set_tray_indicators(false, false);
    let feedback_reset_ok =
        read_dock_feedback() == (None, None, 0) && read_tray_indicators() == (false, false);
    if !feedback_set_ok || !feedback_reset_ok {
        return false;
    }

    // 3. iOS 18 Dynamic Island crisp outer specular rim against pure black + Music widget render
    let ios_chrome_ok = {
        let fw = 360usize;
        let fh = 520usize;
        let mut vram = alloc::vec![0u32; fw * fh];
        let info = make_info(fw, fh, vram.as_mut_ptr() as *mut u8);
        let mut fb = Framebuffer::new(info);
        fb.clear(Color::rgb(0, 0, 0));
        ctx.screen_w = fw;
        ctx.screen_h = fh;
        ctx.now_playing_active = false;
        draw_ios_dynamic_island(&mut fb, &ctx, 0, 0, fw);
        let (ix, iy, iw, ih) = ios_island_rect(0, 0, fw, false);
        let top_rim = Color::unpack(fb.get_pixel_raw(ix + iw / 2, iy), &info);
        let bot_rim = Color::unpack(fb.get_pixel_raw(ix + iw / 2, iy + ih - 1), &info);
        let left_rim = Color::unpack(fb.get_pixel_raw(ix, iy + ih / 2), &info);
        let inner_px = Color::unpack(fb.get_pixel_raw(ix + iw / 2, iy + ih / 2), &info);
        let rim_ok = (top_rim.r > 0 || top_rim.g > 0 || top_rim.b > 0)
            && (bot_rim.r > 0 || bot_rim.g > 0 || bot_rim.b > 0)
            && (left_rim.r > 0 || left_rim.g > 0 || left_rim.b > 0)
            && inner_px == Color::rgb(0, 0, 0);

        ctx.now_playing_active = true;
        draw_ios_springboard(&mut fb, &ctx, 0, 0, fw, fh);
        let g = ios_springboard_geom(fw, fh);
        let wx1 = g.pad + g.widget_w + g.widget_gap;
        let wy0 = g.widget_y;
        let mut lit_music = 0usize;
        for py in (wy0 + 10)..(wy0 + g.widget_h.saturating_sub(10)) {
            for px in (wx1 + 10)..(wx1 + g.widget_w.saturating_sub(10)) {
                let c = Color::unpack(fb.get_pixel_raw(px, py), &info);
                if c.r > 16 || c.g > 16 || c.b > 16 {
                    lit_music += 1;
                }
            }
        }
        rim_ok && lit_music > 400
    };
    if !ios_chrome_ok {
        return false;
    }

    // 4. Active vs inactive macOS window depth hierarchy (brighter top highlight, deeper shadow, rim)
    let win_depth_ok = {
        let fw = 160usize;
        let fh = 120usize;
        let mut vram_a = alloc::vec![0u32; fw * fh];
        let mut vram_i = alloc::vec![0u32; fw * fh];
        let info_a = make_info(fw, fh, vram_a.as_mut_ptr() as *mut u8);
        let info_i = make_info(fw, fh, vram_i.as_mut_ptr() as *mut u8);
        let mut fb_a = Framebuffer::new(info_a);
        let mut fb_i = Framebuffer::new(info_i);
        let bg = Color::rgb(34, 42, 60);
        fb_a.clear(bg);
        fb_i.clear(bg);

        let pal = Theme::Dark.palette();
        let win_a = ui::Window {
            x: 24,
            y: 20,
            w: 112,
            h: 72,
            title: "Active",
            active: true,
        };
        let win_i = ui::Window {
            x: 24,
            y: 20,
            w: 112,
            h: 72,
            title: "Inactive",
            active: false,
        };
        win_a.draw_themed_ex(&mut fb_a, pal, true, false, false);
        win_i.draw_themed_ex(&mut fb_i, pal, true, false, false);

        let luma = |raw: u32, inf: &crate::boot_info::FramebufferInfo| -> u32 {
            let c = Color::unpack(raw, inf);
            (c.r as u32) * 77 + (c.g as u32) * 150 + (c.b as u32) * 29
        };
        let top_a = luma(fb_a.get_pixel_raw(win_a.x + win_a.w / 2, win_a.y + ui::BORDER_W), &info_a);
        let top_i = luma(fb_i.get_pixel_raw(win_i.x + win_i.w / 2, win_i.y + ui::BORDER_W), &info_i);
        let rim_a = luma(fb_a.get_pixel_raw(win_a.x, win_a.y + win_a.h / 2), &info_a);
        let rim_i = luma(fb_i.get_pixel_raw(win_i.x, win_i.y + win_i.h / 2), &info_i);
        let sh_a = luma(fb_a.get_pixel_raw(win_a.x + win_a.w / 2, win_a.y + win_a.h + 5), &info_a);
        let sh_i = luma(fb_i.get_pixel_raw(win_i.x + win_i.w / 2, win_i.y + win_i.h + 5), &info_i);
        let dot_a = Color::unpack(
            fb_a.get_pixel_raw(win_a.x + 16, win_a.y + ui::TITLE_BAR_H / 2),
            &info_a,
        );
        let dot_i = Color::unpack(
            fb_i.get_pixel_raw(win_i.x + 16, win_i.y + ui::TITLE_BAR_H / 2),
            &info_i,
        );
        let dot_ok = dot_a.r > 180 && dot_a.r > dot_a.g.saturating_add(80) && dot_i.r.abs_diff(dot_i.g) < 30;
        let hit_ok = win_a.traffic_cluster_hit_test(win_a.x + 16, win_a.y + 14) == Some(0)
            && win_a.traffic_cluster_hit_test(win_a.x + 66, win_a.y + 22) == Some(3)
            && win_a.resize_edge_hit_test(win_a.x + 2, win_a.y + 2) == Some(ui::ResizeEdge::TopLeft);

        top_a > top_i && rim_a > rim_i && sh_a < sh_i && dot_ok && hit_ok
    };
    if !win_depth_ok {
        return false;
    }

    serial_println!("[wmos] plugin_dock_v73 selftest ok dock_mag=ok feedback=ok ios_chrome=ok win_depth=ok");
    true
}

/// Self-test verifying WMOS v90 Apple HIG Dock order (Finder first + all 13 unique apps + far-right
/// Sequoia Frosted-Mesh Trash), macOS & iPadOS Dock hit-testing, and offscreen rendering.
#[allow(dead_code)]
pub fn dock_cc_icons_v90_selftest() -> bool {
    // 1. Verify Apple HIG Dock order: Finder (2) first, exact 13 unique app indices present
    let expected: [usize; APP_COUNT] = [2, 9, 10, 11, 12, 3, 5, 4, 6, 8, 0, 1, 7];
    if DOCK_APP_ORDER != expected || DOCK_APP_ORDER[0] != 2 || DOCK_SLOT_COUNT != APP_COUNT + 1 {
        return false;
    }
    let mut seen = [false; APP_COUNT];
    for &idx in &DOCK_APP_ORDER {
        if idx >= APP_COUNT || seen[idx] {
            return false;
        }
        seen[idx] = true;
    }
    if !seen.iter().all(|&b| b) {
        return false;
    }

    let dummy_order: [usize; APP_COUNT] = [12, 1, 2, 3, 4, 6, 7, 8, 9, 10, 11, 0, 5];
    let dummy_z: [usize; APP_COUNT] = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12];
    let mut ctx = UiChromeContext {
        screen_w: 1280,
        screen_h: 800,
        theme: Theme::Dark,
        pal: Theme::Dark.palette(),
        active_app_title: "Finder",
        active_idx: 2,
        open_mask: [false; APP_COUNT],
        min_mask: [false; APP_COUNT],
        z_order: dummy_z,
        menu_open: None,
        spotlight_open: false,
        control_center_open: false,
        notif_center_open: false,
        superdev_open: false,
        mission_control_open: false,
        active_space: 0,
        vkb_open: false,
        ime_enabled: false,
        ios_home_active: true,
        ios_page: 0,
        ios_widget_page: 0,
        ios_edit_mode: false,
        ios_edit_selected: None,
        ios_order: dummy_order,
        superdev_peers: 1,
        dynamic_island_expanded: false,
        ios_switcher_open: false,
        ipados_split_active: false,
        ipados_split_ratio_wide: false,
        ipados_split_pct: 50,
        ipados_split_pair: None,
        notif_count: 0,
        island_alert_title: "",
        now_playing_active: true,
        now_playing_playing: false,
        now_playing_title: "Sequoia Nocturne",
        now_playing_sub: "WMOS Studio",
        now_playing_pct: 25,
        cpu_cores: 2,
        mem_used_pct: 32,
        mouse_pos: (0, 0),
    };

    // 2. macOS Dock fits inside 1024px & 1280px and every slot + Trash hit-tests cleanly
    for &(sw, sh) in &[(1024usize, 768usize), (1280usize, 800usize)] {
        ctx.screen_w = sw;
        ctx.screen_h = sh;
        let lay = compute_macos_dock_layout(sw, sh, (0, 0));
        if lay.dock_x == 0 || lay.dock_x + lay.dock_w >= sw {
            return false;
        }
        let hit_y = lay.dock_y + 12;
        for slot in 0..APP_COUNT {
            if MACOS_PLUGIN.hit_test_chrome(lay.icon_cx[slot], hit_y, &ctx)
                != ChromeHit::DockOrTab(DOCK_APP_ORDER[slot])
            {
                return false;
            }
        }
        if MACOS_PLUGIN.hit_test_chrome(lay.icon_cx[DOCK_TRASH_SLOT], hit_y, &ctx)
            != ChromeHit::DockTrash
        {
            return false;
        }
    }

    // 3. iPadOS Dock fits inside 1280px, maintains >= 18px Home Indicator clearance, and hit-tests cleanly
    ctx.screen_w = 1280;
    ctx.screen_h = 800;
    let (id_x, id_y, id_w, id_h, id_tile, id_gap) = ipados_dock_geom(1280, 800);
    if id_x == 0
        || id_x + id_w >= 1280
        || id_y <= 800usize - IPADOS_DOCK_AREA_H
        || (800usize - 8).saturating_sub(id_y + id_h) < 18
    {
        return false;
    }
    for slot in 0..APP_COUNT {
        let cx = dock_tile_x_pad(id_x, IPADOS_DOCK_PAD, id_tile, id_gap, slot) + id_tile / 2;
        if IPADOS_PLUGIN.hit_test_chrome(cx, id_y + 14, &ctx)
            != ChromeHit::DockOrTab(DOCK_APP_ORDER[slot])
        {
            return false;
        }
    }
    let trash_cx =
        dock_tile_x_pad(id_x, IPADOS_DOCK_PAD, id_tile, id_gap, DOCK_TRASH_SLOT) + id_tile / 2;
    if IPADOS_PLUGIN.hit_test_chrome(trash_cx, id_y + 14, &ctx) != ChromeHit::DockTrash {
        return false;
    }

    // 4. Offscreen smoke render of macOS Sequoia Dock Trash icon + Dynamic Island
    let fw = 128usize;
    let fh = 96usize;
    let mut vram = alloc::vec![0u32; fw * fh];
    let info = crate::boot_info::FramebufferInfo {
        addr: vram.as_mut_ptr() as *mut u8,
        width: fw,
        height: fh,
        pitch: fw * 4,
        bpp: 32,
        red_mask_size: 8,
        red_mask_shift: 16,
        green_mask_size: 8,
        green_mask_shift: 8,
        blue_mask_size: 8,
        blue_mask_shift: 0,
    };
    let mut fb = Framebuffer::new(info);
    let bg = Color::rgb(12, 18, 30);
    fb.clear(bg);
    let bg_raw = bg.pack(&info);
    icons::draw_dock_trash_icon(&mut fb, 20, 20, 42, 0);
    icons::draw_dock_trash_icon(&mut fb, 72, 20, 42, 3);
    let mut painted = 0usize;
    for py in 20..64 {
        for px in 20..116 {
            if fb.get_pixel_raw(px, py) != bg_raw {
                painted += 1;
            }
        }
    }
    if painted < 300 {
        return false;
    }

    // 5. Dock running dot contract: closed/minimized (open=false) paints 0 pixels; open paints bright white
    fb.clear(bg);
    draw_dock_running_dot(&mut fb, 24, 80, false, false, false);
    if fb.get_pixel_raw(24, 80) != bg_raw {
        return false;
    }
    draw_dock_running_dot(&mut fb, 64, 80, true, true, false);
    draw_dock_running_dot(&mut fb, 96, 80, false, true, false);
    let act_dot = Color::unpack(fb.get_pixel_raw(64, 80), &info);
    let open_dot = Color::unpack(fb.get_pixel_raw(96, 80), &info);
    if act_dot.r < 220 || open_dot.r < 210 {
        return false;
    }

    serial_println!(
        "[wmos] dock_cc_icons_v90 selftest ok hig_order=ok macos_dock=ok ipados_dock=ok trash_hit=ok"
    );
    true
}
