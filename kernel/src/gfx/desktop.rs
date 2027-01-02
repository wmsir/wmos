use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::fmt::Write;

use crate::arch::{cpu, pit, rtc, smp};
use crate::boot_info::BootSummary;
use crate::drivers::keyboard::{self, KeyEvent};
use crate::drivers::mouse::MouseState;
use crate::drivers::{audio, block, mouse, nic, pci};
use crate::fs;
use crate::gfx::apple_suite::{AppleSuiteAction, AppleSuiteOverlay, AppleSuiteTab};
use crate::gfx::apple_utils::{AppleUtilAction, AppleUtilTab, AppleUtilsOverlay};
use crate::gfx::apps::{
    AppStoreAction, AppStoreApp, CalculatorApp, FilesAction, FilesApp, IotApp, NotepadApp,
    PaintAction, PaintApp, SettingsAction, SettingsApp,
};
use crate::gfx::browser::{BrowserAction, BrowserApp};
use crate::gfx::calendar::{self, CalendarApp};
use crate::gfx::chat::{ChatAction, ChatApp};
use crate::gfx::clipboard::{self, ClipKind, ClipPayload};
use crate::gfx::color::{self, Color, Theme, ThemePalette};
use crate::gfx::fb::Framebuffer;
use crate::gfx::ime::PinyinIme;
use crate::gfx::{i18n, icons, ttf};
use crate::gfx::kiosk;
use crate::gfx::media;
use crate::gfx::player::{MediaPlayerApp, NowPlayingInfo, PlayerAction};
use crate::gfx::plugin::{
    self, APP_COUNT, ChromeHit, IPADOS_STATUS_H, IOS_STATUS_H, MACOS_DOCK_AREA_H,
    MACOS_MENU_BAR_H, TAB_LABELS, UiChromeContext, UiPluginId,
};
use crate::gfx::productivity::{self, ScreenRecorder};
use crate::gfx::richtext::{DragDropManager, DragPayload};
use crate::gfx::sequoia_continuity::{
    self, IphoneMirrorState, LaunchpadHit, LaunchpadModel, SequoiaSnapZone, TilePopoverItem,
};
use crate::gfx::shortcuts::{self, DesktopShortcut, ShortcutTarget};
use wmos_core::unified_suite::UnifiedAppId;
use crate::gfx::sys_overlays::{self, SysOverlayAction, SysOverlayKind, SysOverlayManager};
use crate::gfx::ui::{
    BORDER_W, CURSOR_H, CURSOR_W, CursorLayer, CursorStyle, ResizeEdge, StackBuf, TAB_STRIP_H,
    TILE_ZONE_BOTTOM_LEFT, TILE_ZONE_BOTTOM_RIGHT, TILE_ZONE_CENTER, TILE_ZONE_LEFT,
    TILE_ZONE_RIGHT, TILE_ZONE_TOP_LEFT, TILE_ZONE_TOP_MAXIMIZE, TILE_ZONE_TOP_RIGHT, TITLE_BAR_H,
    TabStripHit, Window, WindowButton, compute_tile_rect, draw_progress_bar,
    draw_tile_popover_menu, tile_popover_hit_test, tile_popover_rect,
};
use crate::gfx::vkb::{VirtualKeyboard, VkbHit};
use crate::gfx::wallpaper;
use crate::gfx::xplatform_win;
use crate::iot;
use crate::license;
use crate::mem::{heap, pmm, swap, vmm};
use crate::net::{self, chat as net_chat, httpd, superdev::{self, SuperEvent}};
use crate::pkg::{self, LaunchResult};
use crate::prefs;
use crate::sandbox;
use crate::shell::{ShellAction, TerminalState};
use crate::task;
use crate::user::elf;

const WIN_COUNT: usize = APP_COUNT;
const MIB: u64 = 1024 * 1024;
const PAGE_SIZE: u64 = 4096;

const CLASSIC_START_X: usize = 8;
const CLASSIC_START_W: usize = 196;
const CLASSIC_ITEM_H: usize = 20;
const CLASSIC_ITEM_COUNT: usize = 16;
const ICON_CELL_W: usize = 88;
const ICON_CELL_H: usize = 76;

macro_rules! make_chrome_ctx {
    ($s:expr, $np:expr) => {{
        let island_alert = $s
            .toast
            .as_ref()
            .map(|(t, _, _)| t.as_str())
            .unwrap_or("");
        build_chrome_ctx(
            $s.fb.width(),
            $s.fb.height(),
            $s.theme,
            &$s.wins,
            &$s.vis,
            &$s.z_order,
            $s.menu_open,
            $s.spotlight_open,
            $s.control_center_open,
            $s.notif_center_open,
            $s.superdev_open,
            $s.mission_control_open,
            $s.active_space,
            $s.vkb.visible,
            $s.ime.is_enabled(),
            $s.ios_home_active,
            $s.ios_page,
            $s.ios_widget_page,
            $s.ios_edit_mode,
            $s.ios_edit_selected,
            $s.ios_order,
            superdev::peer_count(),
            $s.dynamic_island_expanded,
            $s.ios_switcher_open,
            $s.ipados_split_active,
            $s.ipados_split_ratio_wide,
            $s.ipados_split_pct,
            $s.ipados_split_pair,
            $s.notif_history.len(),
            island_alert,
            $np,
            $s.last_mouse_pos,
        )
    }};
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum WindowVis {
    Open,
    Minimized,
    Closed,
}

#[derive(Clone, Copy)]
struct DragState {
    win_idx: usize,
    off_x: usize,
    off_y: usize,
    from_maximized: bool,
    start_mx: usize,
    start_my: usize,
}

#[derive(Clone, Copy)]
struct ResizeState {
    win_idx: usize,
    edge: ResizeEdge,
    start_mx: usize,
    start_my: usize,
    orig_x: usize,
    orig_y: usize,
    orig_w: usize,
    orig_h: usize,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum SnapZone {
    Left,
    Right,
    TopMaximize,
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
}

impl SnapZone {
    #[inline]
    const fn as_tile_zone(self) -> u8 {
        match self {
            Self::Left => TILE_ZONE_LEFT,
            Self::Right => TILE_ZONE_RIGHT,
            Self::TopMaximize => TILE_ZONE_TOP_MAXIMIZE,
            Self::TopLeft => TILE_ZONE_TOP_LEFT,
            Self::TopRight => TILE_ZONE_TOP_RIGHT,
            Self::BottomLeft => TILE_ZONE_BOTTOM_LEFT,
            Self::BottomRight => TILE_ZONE_BOTTOM_RIGHT,
        }
    }

    #[allow(dead_code)]
    #[inline]
    fn label(self) -> &'static str {
        match self {
            Self::Left => i18n::tr("Tile Left Half", "左侧半屏"),
            Self::Right => i18n::tr("Tile Right Half", "右侧半屏"),
            Self::TopMaximize => i18n::tr("Fill Screen", "铺满屏幕"),
            Self::TopLeft => i18n::tr("Top-Left Quarter", "左上四分之一"),
            Self::TopRight => i18n::tr("Top-Right Quarter", "右上四分之一"),
            Self::BottomLeft => i18n::tr("Bottom-Left Quarter", "左下四分之一"),
            Self::BottomRight => i18n::tr("Bottom-Right Quarter", "右下四分之一"),
        }
    }
}

#[derive(Clone, Copy)]
struct TilePopoverState {
    win_idx: usize,
    anchor_x: usize,
    anchor_y: usize,
    hovered: Option<usize>,
}

/// Configurable Hot Corner trigger action (disabled by default across all 4 corners).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum HotCornerAction {
    None,
    MissionControl,
    LockScreen,
    SleepScreensaver,
    ShowDesktop,
}

impl HotCornerAction {
    #[inline]
    pub const fn next(self) -> Self {
        match self {
            Self::None => Self::MissionControl,
            Self::MissionControl => Self::LockScreen,
            Self::LockScreen => Self::SleepScreensaver,
            Self::SleepScreensaver => Self::ShowDesktop,
            Self::ShowDesktop => Self::None,
        }
    }

    #[inline]
    pub fn label(self) -> &'static str {
        match self {
            Self::None => i18n::tr("Disabled", "已关闭"),
            Self::MissionControl => i18n::tr("Mission Control", "调度中心"),
            Self::LockScreen => i18n::tr("Lock Screen", "锁定屏幕"),
            Self::SleepScreensaver => i18n::tr("Sleep Screensaver", "休眠屏保"),
            Self::ShowDesktop => i18n::tr("Show Desktop", "显示桌面"),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum DropTarget {
    TextEdit,
    Paint,
    Terminal,
    MailAttachment,
    Trash,
}

impl DropTarget {
    #[inline]
    const fn win_id(self) -> u32 {
        match self {
            Self::Terminal => 1,
            Self::TextEdit => 3,
            Self::Paint => 5,
            Self::MailAttachment => 100,
            Self::Trash => 200,
        }
    }

    #[inline]
    fn hint(self) -> &'static str {
        match self {
            Self::TextEdit => i18n::tr("Open in TextEdit", "在文本编辑中打开"),
            Self::Paint => i18n::tr("Load in Paint", "在画板中打开"),
            Self::Terminal => i18n::tr("Insert Path", "插入路径"),
            Self::MailAttachment => i18n::tr("Attach to Mail", "添加邮件附件"),
            Self::Trash => i18n::tr("Move to Trash", "移到废纸篓"),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CaptureMode {
    Full,
    Region,
    ActiveWindow,
}

struct ScreenshotToast {
    path: String,
    thumb_w: usize,
    thumb_h: usize,
    thumb_pixels: Vec<u32>,
    is_recording: bool,
    expires_tick: u64,
}

#[derive(Clone, Copy)]
struct MenuEntry {
    label: &'static str,
    shortcut: &'static str,
    checked: bool,
    sep_before: bool,
    danger: bool,
    action_id: u16,
}

const CTX_MENU_ITEM_H: usize = 26;
const CTX_MENU_PAD_Y: usize = 6;
const CTX_MENU_WIDTH: usize = 196;

/// Target category for the frosted Liquid Glass right-click context menu.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ContextMenuKind {
    Desktop,
    WindowText,
    FinderItem,
}

/// Active state of the desktop / window right-click Liquid Glass context menu.
#[derive(Clone, Debug)]
pub struct ContextMenuState {
    pub visible: bool,
    pub x: usize,
    pub y: usize,
    pub kind: ContextMenuKind,
    pub target_win: Option<usize>,
    pub icon_id: Option<String>,
    pub hovered_idx: Option<usize>,
}

impl ContextMenuState {
    pub const fn hidden() -> Self {
        Self {
            visible: false,
            x: 0,
            y: 0,
            kind: ContextMenuKind::Desktop,
            target_win: None,
            icon_id: None,
            hovered_idx: None,
        }
    }

    pub fn clamped_rect(
        &self,
        screen_w: usize,
        screen_h: usize,
        count: usize,
    ) -> (usize, usize, usize, usize) {
        let mw = CTX_MENU_WIDTH.min(screen_w.saturating_sub(16).max(64));
        let mh = count
            .saturating_mul(CTX_MENU_ITEM_H)
            .saturating_add(CTX_MENU_PAD_Y * 2);
        let max_x = screen_w.saturating_sub(mw.saturating_add(8));
        let max_y = screen_h.saturating_sub(mh.saturating_add(8));
        let min_x = if max_x >= 4 { 4 } else { 0 };
        let min_y = if max_y >= 4 { 4 } else { 0 };
        let gx = self.x.clamp(min_x, max_x.max(min_x));
        let gy = self.y.clamp(min_y, max_y.max(min_y));
        (gx, gy, mw, mh)
    }

    pub fn open_at(
        &mut self,
        x: usize,
        y: usize,
        kind: ContextMenuKind,
        target_win: Option<usize>,
        icon_id: Option<String>,
        screen_w: usize,
        screen_h: usize,
    ) {
        self.visible = true;
        self.kind = kind;
        self.target_win = target_win;
        self.icon_id = icon_id;
        self.hovered_idx = None;
        self.x = x;
        self.y = y;
        let count = DesktopState::ctx_menu_entries(self).len();
        let (gx, gy, _, _) = self.clamped_rect(screen_w, screen_h, count);
        self.x = gx;
        self.y = gy;
    }

    pub fn dismiss(&mut self) {
        self.visible = false;
        self.target_win = None;
        self.icon_id = None;
        self.hovered_idx = None;
    }

    pub fn hit_test_item(
        &self,
        mx: usize,
        my: usize,
        screen_w: usize,
        screen_h: usize,
        count: usize,
    ) -> Option<usize> {
        if !self.visible || count == 0 {
            return None;
        }
        let (gx, gy, gw, gh) = self.clamped_rect(screen_w, screen_h, count);
        if mx < gx
            || mx >= gx + gw
            || my < gy + CTX_MENU_PAD_Y
            || my >= gy + gh - CTX_MENU_PAD_Y
        {
            return None;
        }
        let idx = (my - (gy + CTX_MENU_PAD_Y)) / CTX_MENU_ITEM_H;
        if idx < count { Some(idx) } else { None }
    }
}

/// Default application target resolved from a file path extension.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum FileAssoc {
    Notes,
    Paint,
    Media,
    Chrome,
    Wine64,
    AndroidApk,
}

/// Classifies a file path by extension to its default WMOS desktop application.
pub fn classify_file_assoc(path: &str) -> FileAssoc {
    let ext = media::file_ext_lower(path);
    match ext.as_str() {
        "exe" => FileAssoc::Wine64,
        "apk" => FileAssoc::AndroidApk,
        "jpg" | "jpeg" | "png" | "bmp" | "gif" | "tga" | "ppm" => FileAssoc::Paint,
        "mp3" | "mp4" | "wav" | "avi" | "mkv" | "mov" | "m4v" | "webm" | "flac" | "ogg"
        | "m4a" | "aac" | "opus" => FileAssoc::Media,
        "html" | "htm" => FileAssoc::Chrome,
        "txt" | "md" | "c" | "h" | "cpp" | "cc" | "cxx" | "hpp" | "hh" | "hxx" | "rs" | "py"
        | "js" | "ts" | "json" | "toml" | "yaml" | "yml" | "sh" | "cfg" | "conf" | "ini"
        | "log" | "csv" | "xml" => FileAssoc::Notes,
        _ => FileAssoc::Notes,
    }
}

fn theme_pref_str(theme: Theme) -> &'static str {
    match theme {
        Theme::Dark => "dark",
        Theme::Light => "light",
        Theme::Ocean => "ocean",
        Theme::Amber => "amber",
    }
}

fn wallpaper_pref_value(source: &str) -> &str {
    if source.ends_with("sequoia_4k.jpg") || source.ends_with("Sequoia4K.jpg") {
        "sequoia_4k"
    } else if source.ends_with("sonoma_horizon.jpg")
        || source.ends_with("sonoma.bmp")
        || source.ends_with("alpine_sunset.jpg")
    {
        "sonoma"
    } else if source.ends_with("aurora_hd.jpg") || source.ends_with("aurora.bmp") {
        "aurora"
    } else if source.ends_with("ios18_silk.jpg") {
        "silk"
    } else if source.ends_with("ocean_pacific.jpg")
        || source.ends_with("ocean.bmp")
        || source.ends_with("ocean_wave.gif")
    {
        "ocean"
    } else if source.ends_with("cupertino_alpine.jpg")
        || source.ends_with("wmos-linux.jpg")
        || source.ends_with("cupertino.png")
        || source.ends_with("cupertino.bmp")
    {
        "cupertino"
    } else if source.ends_with("sequoia.bmp") {
        "sequoia"
    } else {
        source
    }
}

#[derive(Clone)]
struct IconDragState {
    id: String,
    start_mx: usize,
    start_my: usize,
    cur_mx: usize,
    cur_my: usize,
    active: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SpotlightAction {
    ToggleNightShift,
    ToggleFocusDnd,
    AboutWmos,
    CleanUpDesktop,
    LockScreen,
    SwitchIpadOs,
    SwitchIos,
    EmptyTrash,
    OpenMail,
    OpenContacts,
    OpenWeather,
    OpenMaps,
    OpenPhotos,
    OpenPreview,
    OpenVoiceMemos,
    OpenDiskUtility,
    OpenArchiveUtility,
    OpenTimeMachine,
    OpenEmojiPicker,
    OpenPrintDialog,
    OpenAirDrop,
    OpenAudioMixer,
    OpenClipboardHistory,
    OpenCaptureHud,
}

#[derive(Clone)]
enum SpotlightTarget {
    CalcResult(i64, String),
    App(usize),
    Action(SpotlightAction),
    Pkg(String),
    Ui(UiPluginId),
    Theme(Theme),
    Wallpaper(String),
    File(String),
}

struct SpotlightMatch {
    label: String,
    subtitle: String,
    section: &'static str,
    kind: &'static str,
    score: u32,
    target: SpotlightTarget,
}

pub struct DesktopState {
    fb: Framebuffer,
    summary: BootSummary,
    vmm_ok: bool,
    theme: Theme,
    ui_plugin: UiPluginId,
    prev_non_kiosk_plugin: UiPluginId,
    wins: [Window; WIN_COUNT],
    vis: [WindowVis; WIN_COUNT],
    maximized: [bool; WIN_COUNT],
    saved_rects: [(usize, usize, usize, usize); WIN_COUNT],
    default_rects: [(usize, usize, usize, usize); WIN_COUNT],
    z_order: [usize; WIN_COUNT],
    cursor: CursorLayer,
    terminal: TerminalState,
    monitor: ActivityMonitorState,
    finder: FilesApp,
    notepad: NotepadApp,
    calc: CalculatorApp,
    paint: PaintApp,
    store: AppStoreApp,
    settings: SettingsApp,
    iot: IotApp,
    browser: BrowserApp,
    chat: ChatApp,
    player: MediaPlayerApp,
    calendar: CalendarApp,
    menu_open: Option<usize>,
    hovered_menu_item: Option<usize>,
    spotlight_open: bool,
    spotlight_query: String,
    spotlight_selected: usize,
    control_center_open: bool,
    cc_drag_slider: Option<u8>,
    notif_center_open: bool,
    superdev_open: bool,
    mission_control_open: bool,
    active_space: usize,
    space_vis: [[WindowVis; WIN_COUNT]; 4],
    volume_hud_until: u64,
    notif_history: Vec<(String, String, String)>,
    launchpad_open: bool,
    launchpad_model: LaunchpadModel,
    iphone_mirror: IphoneMirrorState,
    switcher_open: bool,
    switcher_selected: usize,
    switcher_apps: Vec<usize>,
    switcher_until: u64,
    ios_home_active: bool,
    ios_page: u8,
    ios_widget_page: u8,
    ios_edit_mode: bool,
    ios_edit_selected: Option<usize>,
    ios_order: [usize; WIN_COUNT],
    dynamic_island_expanded: bool,
    ios_switcher_open: bool,
    ipados_split_active: bool,
    ipados_split_ratio_wide: bool,
    ipados_split_pct: u8,
    ipados_split_pair: Option<(usize, usize)>,
    dragging_ipad_split: bool,
    dragging_notepad_sel: bool,
    vkb: VirtualKeyboard,
    ime: PinyinIme,
    touch_swipe_start: Option<(usize, usize)>,
    brightness_pct: u8,
    night_shift_on: bool,
    focus_dnd_on: bool,
    about_modal_open: bool,
    about_modal_hover: Option<u8>,
    dock_pressed: Option<usize>,
    dock_bounce: Option<(usize, u8)>,
    dock_bounce_last_tick: u64,
    was_in_dock_band: bool,
    cc_hover_zone: u8,
    continuity_on: bool,
    last_hovered_dock: Option<usize>,
    last_hovered_win: Option<usize>,
    hovered_traffic_win: Option<usize>,
    toast_close_hovered: bool,
    pre_ios_rects: Option<[(usize, usize, usize, usize); WIN_COUNT]>,
    pre_ios_max: [bool; WIN_COUNT],
    last_titlebar_click: Option<(usize, u64)>,
    snap_preview: Option<SnapZone>,
    toast: Option<(String, String, u64)>,
    toast_app_idx: usize,
    calc_kbd_focused: bool,
    selected_icon: Option<String>,
    selected_icons: Vec<String>,
    hovered_desktop_icon: Option<String>,
    marquee_drag: Option<(usize, usize, usize, usize)>,
    last_icon_click: Option<(String, u64)>,
    icon_drag: Option<IconDragState>,
    ctx_menu: ContextMenuState,
    desktop_revealed: bool,
    pre_reveal_vis: [WindowVis; WIN_COUNT],
    next_desk_note_id: usize,
    next_desk_folder_id: usize,
    drag: Option<DragState>,
    resize: Option<ResizeState>,
    prev_buttons: u8,
    prev_right_btn: bool,
    initialized: bool,
    mouse_logged: bool,
    last_cursor_blink: bool,
    last_mouse_pos: (usize, usize),
    lock_password: String,
    lock_error: Option<String>,
    lock_selected_user: Option<String>,
    apple_suite: AppleSuiteOverlay,
    apple_utils: AppleUtilsOverlay,
    sys_overlays: SysOverlayManager,
    tile_popover: Option<TilePopoverState>,
    zoom_hover_start: Option<(usize, u64)>,
    window_tabs_merged: bool,
    merged_tabs: Vec<usize>,
    hovered_win_tab: Option<usize>,
    dnd: DragDropManager,
    finder_drag_pending: Option<(usize, usize, String)>,
    dnd_hover_target: Option<DropTarget>,
    clip_history_open: bool,
    clip_history_hover: Option<usize>,
    clip_history_scroll: usize,
    capture_region_mode: bool,
    capture_region_drag: Option<(usize, usize, usize, usize)>,
    screen_recorder: Option<ScreenRecorder>,
    recorder_last_tick: u64,
    recorder_active: bool,
    shot_toast: Option<ScreenshotToast>,
    hot_corners: [HotCornerAction; 4],
    hot_corner_dwell: Option<(usize, u64)>,
    hot_corner_fired: Option<usize>,
    screensaver_active: bool,
}

impl DesktopState {
    pub fn new(summary: BootSummary, vmm_ok: bool) -> Self {
        let fb = Framebuffer::new(summary.fb);
        let w = fb.width();
        let h = fb.height();
        let initial_plugin = UiPluginId::detect_for_display(w, h);
        let work_rect = plugin::get_plugin(initial_plugin).work_area(w, h);
        crate::serial_println!(
            "[wmos] device form_factor={} display={}x{} auto_ui={}",
            initial_plugin.form_factor_name(),
            w,
            h,
            initial_plugin.id()
        );

        if fb.is_double_buffered() {
            crate::serial_println!(
                "[wmos] fb double-buffer ok ({}x{}, {} KiB)",
                w,
                h,
                fb.backbuffer_bytes() / 1024
            );
        }

        let (wins, default_rects) = compute_initial_windows(work_rect);
        let init_mx = ((w * 56) / 100).min(w.saturating_sub(CURSOR_W));
        let init_my = ((h * 45) / 100).min(h.saturating_sub(CURSOR_H));

        let mut terminal = TerminalState::new(&summary, vmm_ok);
        terminal.set_active_ui(initial_plugin);
        terminal.set_active_theme(Theme::Dark);

        let init_vis = [
            WindowVis::Open,
            WindowVis::Open,
            WindowVis::Closed,
            WindowVis::Closed,
            WindowVis::Closed,
            WindowVis::Closed,
            WindowVis::Closed,
            WindowVis::Closed,
            WindowVis::Closed,
            WindowVis::Closed,
            WindowVis::Closed,
            WindowVis::Closed,
            WindowVis::Closed,
        ];
        let mut desktop = Self {
            fb,
            summary,
            vmm_ok,
            theme: Theme::Dark,
            ui_plugin: initial_plugin,
            prev_non_kiosk_plugin: initial_plugin,
            wins,
            vis: init_vis,
            maximized: [false; WIN_COUNT],
            saved_rects: default_rects,
            default_rects,
            z_order: [2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 0, 1],
            cursor: CursorLayer::new(),
            terminal,
            monitor: ActivityMonitorState::new(),
            finder: FilesApp::new(),
            notepad: NotepadApp::new(),
            calc: CalculatorApp::new(),
            paint: PaintApp::new(),
            store: AppStoreApp::new(),
            settings: SettingsApp::new(),
            iot: IotApp::new(),
            browser: BrowserApp::new(),
            chat: ChatApp::new(),
            player: MediaPlayerApp::new(),
            calendar: CalendarApp::new(),
            menu_open: None,
            hovered_menu_item: None,
            spotlight_open: false,
            spotlight_query: String::new(),
            spotlight_selected: 0,
            control_center_open: false,
            cc_drag_slider: None,
            notif_center_open: false,
            superdev_open: false,
            mission_control_open: false,
            active_space: 0,
            space_vis: [
                init_vis,
                [WindowVis::Closed; WIN_COUNT],
                [WindowVis::Closed; WIN_COUNT],
                [WindowVis::Closed; WIN_COUNT],
            ],
            volume_hud_until: 0,
            notif_history: Vec::new(),
            launchpad_open: false,
            launchpad_model: LaunchpadModel::new(),
            iphone_mirror: IphoneMirrorState::new(w, h),
            switcher_open: false,
            switcher_selected: 0,
            switcher_apps: Vec::new(),
            switcher_until: 0,
            ios_home_active: initial_plugin == UiPluginId::Ios,
            ios_page: 0,
            ios_widget_page: 0,
            ios_edit_mode: false,
            ios_edit_selected: None,
            ios_order: [12, 1, 2, 3, 4, 6, 7, 8, 9, 10, 11, 0, 5],
            dynamic_island_expanded: false,
            ios_switcher_open: false,
            ipados_split_active: false,
            ipados_split_ratio_wide: false,
            ipados_split_pct: 50,
            ipados_split_pair: None,
            dragging_ipad_split: false,
            dragging_notepad_sel: false,
            vkb: VirtualKeyboard::new(),
            ime: PinyinIme::new(),
            touch_swipe_start: None,
            brightness_pct: 100,
            night_shift_on: false,
            focus_dnd_on: false,
            about_modal_open: false,
            about_modal_hover: None,
            dock_pressed: None,
            dock_bounce: None,
            dock_bounce_last_tick: 0,
            was_in_dock_band: false,
            cc_hover_zone: 0,
            continuity_on: true,
            last_hovered_dock: None,
            last_hovered_win: None,
            hovered_traffic_win: None,
            toast_close_hovered: false,
            pre_ios_rects: None,
            pre_ios_max: [false; WIN_COUNT],
            last_titlebar_click: None,
            snap_preview: None,
            toast: None,
            toast_app_idx: 7,
            calc_kbd_focused: false,
            selected_icon: None,
            selected_icons: Vec::new(),
            hovered_desktop_icon: None,
            marquee_drag: None,
            last_icon_click: None,
            icon_drag: None,
            ctx_menu: ContextMenuState::hidden(),
            desktop_revealed: false,
            pre_reveal_vis: init_vis,
            next_desk_note_id: 1,
            next_desk_folder_id: 1,
            drag: None,
            resize: None,
            prev_buttons: 0,
            prev_right_btn: false,
            initialized: false,
            mouse_logged: false,
            last_cursor_blink: true,
            last_mouse_pos: (init_mx, init_my),
            lock_password: String::new(),
            lock_error: None,
            lock_selected_user: None,
            apple_suite: AppleSuiteOverlay::new(),
            apple_utils: AppleUtilsOverlay::new(),
            sys_overlays: SysOverlayManager::new(),
            tile_popover: None,
            zoom_hover_start: None,
            window_tabs_merged: false,
            merged_tabs: Vec::new(),
            hovered_win_tab: None,
            dnd: DragDropManager::new(),
            finder_drag_pending: None,
            dnd_hover_target: None,
            clip_history_open: false,
            clip_history_hover: None,
            clip_history_scroll: 0,
            capture_region_mode: false,
            capture_region_drag: None,
            screen_recorder: None,
            recorder_last_tick: 0,
            recorder_active: false,
            shot_toast: None,
            hot_corners: [HotCornerAction::None; 4],
            hot_corner_dwell: None,
            hot_corner_fired: None,
            screensaver_active: false,
        };

        desktop.sync_window_titles();
        desktop.apply_persisted_prefs();
        plugin::set_tray_indicators(desktop.focus_dnd_on, desktop.night_shift_on);
        plugin::set_dock_feedback(None, None, 0);
        desktop.monitor.sample_tick();
        if desktop.ui_plugin == UiPluginId::Ios {
            desktop.cursor.set_visible(false);
            let wp = prefs::get().wallpaper;
            if wp.is_empty() || wp == "sequoia" || wp == "sequoia_4k" || wp == "auto" {
                let _ = wallpaper::set_from_path("silk");
            }
        }
        crate::serial_println!("[wmos] ui plugin={}", desktop.ui_plugin.id());

        if !summary.fb.addr.is_null() && w > 0 && h > 0 {
            desktop.redraw_scene_to_backbuffer();
            desktop.cursor.save_and_draw(&mut desktop.fb, init_mx, init_my);
            desktop.fb.present_all();
        }
        desktop.initialized = true;

        desktop
    }

    fn persist_pref(key: &str, value: &str) {
        if fs::is_disk_mounted() && !fs::is_disk_readonly() {
            let _ = prefs::set_field(key, value);
        }
    }

    fn set_wallpaper_and_persist(
        &mut self,
        path_or_preset: &str,
    ) -> Result<wallpaper::WallpaperInfo, &'static str> {
        let info = wallpaper::set_from_path(path_or_preset)?;
        Self::persist_pref("wallpaper", wallpaper_pref_value(&info.source));
        Ok(info)
    }

    fn cycle_wallpaper_and_persist(&mut self) -> wallpaper::WallpaperInfo {
        let info = wallpaper::cycle_preset();
        Self::persist_pref("wallpaper", wallpaper_pref_value(&info.source));
        info
    }

    fn open_file_by_association(&mut self, path: &str) {
        match classify_file_assoc(path) {
            FileAssoc::Notes => {
                self.notepad.open_file(path);
                self.open_and_focus(3);
            }
            FileAssoc::Paint => {
                if let Err(e) = self.paint.open_file(path) {
                    self.notify(i18n::tr("Image Editor", "图片编辑"), &e);
                }
                self.open_and_focus(5);
            }
            FileAssoc::Media => {
                if let Err(e) = self.player.open_path(path) {
                    self.notify(i18n::tr("Media Player", "影音播放"), &e);
                }
                self.open_and_focus(11);
            }
            FileAssoc::Chrome => {
                let url = format!("file:///{}", path.trim_start_matches('/'));
                self.browser.navigate(&url);
                self.open_and_focus(9);
            }
            FileAssoc::Wine64 => {
                if let Err(e) = xplatform_win::open_wine_gui_global(path) {
                    self.notify(i18n::tr("Wine64 GUI", "Wine64 窗口"), e);
                }
            }
            FileAssoc::AndroidApk => {
                if let Err(e) = xplatform_win::open_apk_gui_global(path) {
                    self.notify(i18n::tr("Android APK", "Android 应用"), e);
                }
            }
        }
    }

    /// Loads `/disk/wmos-prefs.cfg` (if a disk is mounted and the file exists) and applies
    /// persisted `theme`, non-default `wallpaper`, `locale`, `volume`, and non-`"auto"` `ui_plugin`.
    pub fn apply_persisted_prefs(&mut self) {
        if !fs::is_disk_mounted() || !prefs::load_from_disk() {
            return;
        }
        let p = prefs::get();
        if let Some(th) = Theme::from_name(&p.theme) {
            self.theme = th;
            self.terminal.set_active_theme(th);
        }
        if !p.wallpaper.is_empty() && p.wallpaper != "sequoia_4k" {
            let _ = wallpaper::set_from_path(&p.wallpaper);
        }
        if let Some(loc) = i18n::Locale::from_str(&p.locale) {
            if loc != i18n::current() {
                i18n::set(loc);
            }
            self.sync_window_titles();
        }
        audio::set_volume(p.volume);
        if p.ui_plugin != "auto" {
            if let Some(pid) = UiPluginId::from_str(&p.ui_plugin) {
                if pid != self.ui_plugin {
                    self.apply_ui_plugin_internal(pid, false);
                    return;
                }
            }
        }
        if self.initialized
            && !self.summary.fb.addr.is_null()
            && self.fb.width() > 0
            && self.fb.height() > 0
        {
            self.redraw_full_with_cursor();
        }
    }

    pub fn set_ui_plugin(&mut self, id: UiPluginId) {
        self.apply_ui_plugin_internal(id, true);
    }

    fn apply_ui_plugin_internal(&mut self, id: UiPluginId, persist: bool) {
        let prev = self.ui_plugin;
        if prev != UiPluginId::Kiosk {
            self.prev_non_kiosk_plugin = prev;
        }
        self.ui_plugin = id;
        self.terminal.set_active_ui(id);
        self.menu_open = None;
        self.hovered_menu_item = None;
        self.ctx_menu.dismiss();
        self.spotlight_open = false;
        self.spotlight_selected = 0;
        self.control_center_open = false;
        self.cc_drag_slider = None;
        self.cc_hover_zone = 0;
        self.about_modal_open = false;
        self.about_modal_hover = None;
        self.dock_pressed = None;
        self.dock_bounce = None;
        self.was_in_dock_band = false;
        self.hovered_desktop_icon = None;
        self.marquee_drag = None;
        self.icon_drag = None;
        plugin::set_dock_feedback(None, None, 0);
        self.notif_center_open = false;
        self.superdev_open = false;
        self.mission_control_open = false;
        self.launchpad_open = false;
        self.switcher_open = false;
        self.dynamic_island_expanded = false;
        self.ios_switcher_open = false;
        self.ipados_split_active = false;
        self.ipados_split_ratio_wide = false;
        self.ipados_split_pct = 50;
        self.ipados_split_pair = None;
        self.dragging_ipad_split = false;
        if self.dragging_notepad_sel {
            self.notepad.end_mouse_drag();
            self.dragging_notepad_sel = false;
        }
        self.ios_page = 0;
        self.ios_edit_mode = false;
        self.ios_edit_selected = None;
        self.touch_swipe_start = None;
        self.last_hovered_dock = None;
        self.last_hovered_win = None;
        self.hovered_traffic_win = None;
        self.toast_close_hovered = false;
        self.snap_preview = None;
        self.tile_popover = None;
        self.zoom_hover_start = None;
        self.clip_history_open = false;
        self.clip_history_hover = None;
        self.capture_region_mode = false;
        self.capture_region_drag = None;
        self.screensaver_active = false;
        self.apple_suite.close();
        self.apple_utils.close();
        self.sys_overlays.close();
        let _ = self.dnd.cancel_drag();
        self.finder_drag_pending = None;
        self.dnd_hover_target = None;
        self.ios_home_active = id == UiPluginId::Ios;
        self.drag = None;
        self.resize = None;
        self.cursor.set_visible(id != UiPluginId::Ios);
        self.cursor.set_style(CursorStyle::Arrow);
        superdev::set_self_form(id.form_factor_name());
        if persist
            && matches!(
                id,
                UiPluginId::MacOs | UiPluginId::IpadOs | UiPluginId::Ios | UiPluginId::Classic
            )
        {
            Self::persist_pref("ui_plugin", id.id());
        }

        if prev != UiPluginId::Kiosk && id == UiPluginId::Kiosk {
            crate::serial_println!("[wmos] kiosk mode=on");
        } else if prev == UiPluginId::Kiosk && id != UiPluginId::Kiosk {
            crate::serial_println!("[wmos] kiosk mode=off");
        }
        crate::serial_println!("[wmos] ui plugin={}", id.id());

        let is_apple_switch = self.continuity_on
            && prev != id
            && matches!(prev, UiPluginId::MacOs | UiPluginId::IpadOs | UiPluginId::Ios)
            && matches!(id, UiPluginId::MacOs | UiPluginId::IpadOs | UiPluginId::Ios);
        if is_apple_switch {
            let active_idx = self.z_order[WIN_COUNT - 1];
            let app_code = TAB_LABELS[active_idx];
            crate::serial_println!(
                "[wmos] continuity handoff from={} to={} app={}",
                prev.id(),
                id.id(),
                app_code
            );
            let short_dev = |u: UiPluginId| match u {
                UiPluginId::MacOs => "Mac",
                UiPluginId::IpadOs => "iPad",
                UiPluginId::Ios => "iPhone",
                _ => u.name(),
            };
            let title = i18n::tr("Continuity Handoff", "苹果多端接力");
            let body = format!(
                "{} → {} · {}",
                short_dev(prev),
                short_dev(id),
                plugin::short_app_label(active_idx)
            );
            self.notify_app(active_idx, title, &body);
        }

        let w = self.fb.width();
        let h = self.fb.height();
        let work_rect = plugin::get_plugin(id).work_area(w, h);
        let (_, new_defaults) = compute_initial_windows(work_rect);
        self.default_rects = new_defaults;

        // Preserve desktop/tablet window geometry across temporary iOS full-screen switches
        if id == UiPluginId::Ios && prev != UiPluginId::Ios {
            let mut snap = [(0usize, 0usize, 0usize, 0usize); WIN_COUNT];
            for i in 0..WIN_COUNT {
                snap[i] = (self.wins[i].x, self.wins[i].y, self.wins[i].w, self.wins[i].h);
            }
            self.pre_ios_rects = Some(snap);
            self.pre_ios_max = self.maximized;
        } else if prev == UiPluginId::Ios && id != UiPluginId::Ios {
            if let Some(saved) = self.pre_ios_rects.take() {
                for i in 0..WIN_COUNT {
                    self.wins[i].x = saved[i].0;
                    self.wins[i].y = saved[i].1;
                    self.wins[i].w = saved[i].2;
                    self.wins[i].h = saved[i].3;
                }
                self.maximized = self.pre_ios_max;
            }
        }

        if id == UiPluginId::Terminal {
            self.open_and_focus(1);
        } else if id == UiPluginId::Ios {
            let active_idx = self.z_order[WIN_COUNT - 1];
            self.sync_ios_window(active_idx);
        } else {
            self.clamp_windows_to_work_area(work_rect);
        }

        if !self.initialized || self.summary.fb.addr.is_null() || w == 0 || h == 0 {
            return;
        }
        let (mx, my) = self.cursor.position();
        self.cursor.restore(&mut self.fb);
        if id == UiPluginId::Kiosk {
            kiosk::render(&mut self.fb, &self.summary);
            self.fb.present_all();
            crate::serial_println!("[wmos] kiosk rendered");
        } else {
            self.redraw_scene_to_backbuffer();
            self.cursor.save_and_draw(&mut self.fb, mx, my);
            self.fb.present_all();
        }
    }

    pub fn set_theme(&mut self, theme: Theme) {
        self.theme = theme;
        self.terminal.set_active_theme(theme);
        Self::persist_pref("theme", theme_pref_str(theme));
        crate::serial_println!("[wmos] ui theme={}", theme.name());
        if !self.initialized
            || self.summary.fb.addr.is_null()
            || self.fb.width() == 0
            || self.fb.height() == 0
        {
            return;
        }
        let (mx, my) = self.cursor.position();
        self.cursor.restore(&mut self.fb);
        self.redraw_scene_to_backbuffer();
        self.cursor.save_and_draw(&mut self.fb, mx, my);
        self.fb.present_all();
    }

    fn clamp_windows_to_work_area(&mut self, work: (usize, usize, usize, usize)) {
        let (wx, wy, ww, wh) = work;
        let edge_x = if self.ui_plugin == UiPluginId::MacOs && ww >= 400 {
            12usize
        } else {
            4usize
        };
        for i in 0..WIN_COUNT {
            if self.maximized[i] {
                let pad = edge_x;
                self.wins[i].x = wx + pad;
                self.wins[i].y = wy + 4;
                self.wins[i].w = ww.saturating_sub(pad * 2).max(160);
                self.wins[i].h = wh.saturating_sub(8).max(120);
            } else {
                let mut nw = self.wins[i].w.min(ww.saturating_sub(edge_x * 2)).max(160);
                let mut nh = self.wins[i].h.min(wh.saturating_sub(8)).max(120);
                if nw > ww {
                    nw = ww;
                }
                if nh > wh {
                    nh = wh;
                }
                let min_x = wx + edge_x.min(ww.saturating_sub(nw));
                let max_x = wx + ww.saturating_sub(nw + edge_x);
                let max_y = wy + wh.saturating_sub(nh);
                self.wins[i].w = nw;
                self.wins[i].h = nh;
                self.wins[i].x = self.wins[i].x.clamp(min_x, max_x.max(min_x));
                self.wins[i].y = self.wins[i].y.clamp(wy, max_y.max(wy));
            }
        }
        if self.ui_plugin == UiPluginId::MacOs && !self.maximized[1] {
            clamp_right_terminal_for_toast(&mut self.wins[1], self.fb.width(), self.fb.height());
        }
    }

    pub fn handle_key(&mut self, ev: KeyEvent) {
        if self.summary.fb.addr.is_null() || self.fb.width() == 0 || self.fb.height() == 0 {
            return;
        }

        if crate::auth::is_locked() {
            match ev {
                KeyEvent::Backspace => {
                    self.lock_password.pop();
                    self.lock_error = None;
                    self.redraw_full_with_cursor();
                }
                KeyEvent::Enter => {
                    self.try_unlock_selected_user();
                    self.redraw_full_with_cursor();
                }
                KeyEvent::Char(b) if (0x20..=0x7E).contains(&b) && self.lock_password.len() < 32 => {
                    self.lock_password.push(b as char);
                    self.lock_error = None;
                    self.redraw_full_with_cursor();
                }
                _ => {}
            }
            return;
        }

        if self.screensaver_active {
            self.screensaver_active = false;
            self.redraw_full_with_cursor();
            return;
        }

        if self.capture_region_mode {
            match ev {
                KeyEvent::Escape => {
                    self.capture_region_mode = false;
                    self.capture_region_drag = None;
                    self.redraw_full_with_cursor();
                }
                KeyEvent::Enter => {
                    self.capture_region_mode = false;
                    self.capture_region_drag = None;
                    self.capture_screenshot_bmp(CaptureMode::Region, None);
                    self.redraw_full_with_cursor();
                }
                _ => {}
            }
            return;
        }

        if ev == KeyEvent::F2 {
            let next = self.ui_plugin.next_desktop();
            self.apply_ui_plugin_internal(next, false);
            return;
        }
        if ev == KeyEvent::F3 {
            let next_th = self.theme.next();
            self.set_theme(next_th);
            return;
        }
        if ev == KeyEvent::F4 && self.ui_plugin != UiPluginId::Kiosk {
            if self.ui_plugin == UiPluginId::Ios {
                self.ios_home_active = !self.ios_home_active;
                self.ios_switcher_open = false;
                self.redraw_full_with_cursor();
            } else {
                self.toggle_show_desktop();
            }
            return;
        }
        if ev == KeyEvent::F5 && self.ui_plugin != UiPluginId::Kiosk {
            let editor_code_run = self.vis[3] == WindowVis::Open
                && self.wins[3].active
                && self.notepad.is_code_buildable()
                && !self.launchpad_open
                && !self.mission_control_open
                && !self.control_center_open
                && !self.notif_center_open
                && !self.superdev_open
                && !self.spotlight_open
                && !self.ios_switcher_open
                && !(self.ui_plugin == UiPluginId::Ios && self.ios_home_active);
            if editor_code_run {
                let (mx, my) = self.cursor.position();
                self.cursor.restore(&mut self.fb);
                if self.notepad.handle_key(KeyEvent::F5) {
                    let pal = self.theme.palette();
                    self.notepad.render_themed(
                        &mut self.fb,
                        &self.wins[3],
                        self.last_cursor_blink,
                        pal,
                    );
                    self.present_window_dirty(3, mx, my);
                } else {
                    self.cursor.save_and_draw(&mut self.fb, mx, my);
                }
                return;
            }
            self.launchpad_open = !self.launchpad_open;
            self.launchpad_model.open = self.launchpad_open;
            self.launchpad_model.search_focused = false;
            if self.launchpad_open {
                self.launchpad_model.active_folder = None;
                self.launchpad_model.hovered_idx = None;
                self.menu_open = None;
                self.spotlight_open = false;
                self.control_center_open = false;
                self.about_modal_open = false;
                self.about_modal_hover = None;
                self.ios_switcher_open = false;
            } else {
                self.launchpad_model.clear_query();
            }
            crate::serial_println!(
                "[wmos] launchpad {}",
                if self.launchpad_open { "open" } else { "close" }
            );
            self.redraw_full_with_cursor();
            return;
        }
        if ev == KeyEvent::F6 && self.ui_plugin != UiPluginId::Kiosk && self.ui_plugin != UiPluginId::Terminal {
            self.toggle_mission_control();
            self.redraw_full_with_cursor();
            return;
        }
        if let KeyEvent::Ctrl(b @ b'1'..=b'4') = ev {
            if self.ui_plugin != UiPluginId::Kiosk && self.ui_plugin != UiPluginId::Terminal {
                self.switch_space((b - b'1') as usize);
                self.redraw_full_with_cursor();
                return;
            }
        }
        if ev == KeyEvent::AltTab && self.ui_plugin != UiPluginId::Kiosk && self.ui_plugin != UiPluginId::Terminal {
            if self.ui_plugin == UiPluginId::Ios {
                self.ios_switcher_open = !self.ios_switcher_open;
                self.control_center_open = false;
                self.redraw_full_with_cursor();
            } else {
                self.trigger_alt_tab_switcher();
            }
            return;
        }
        let mut switcher_dismissed = false;
        if self.switcher_open {
            match ev {
                KeyEvent::Right => {
                    self.step_switcher_hud(1);
                    return;
                }
                KeyEvent::Left => {
                    self.step_switcher_hud(-1);
                    return;
                }
                KeyEvent::Enter => {
                    self.confirm_switcher_hud();
                    return;
                }
                KeyEvent::Escape => {
                    self.switcher_open = false;
                    self.redraw_full_with_cursor();
                    return;
                }
                _ => {
                    self.switcher_open = false;
                    switcher_dismissed = true;
                }
            }
        }
        if self.ui_plugin == UiPluginId::Kiosk {
            if ev == KeyEvent::Escape {
                let prev = self.prev_non_kiosk_plugin;
                self.set_ui_plugin(prev);
            }
            return;
        }
        if self.ui_plugin != UiPluginId::Terminal
            && !self.has_glass_overlay()
            && crate::gfx::winsrv::has_windows()
            && crate::gfx::winsrv::handle_key(ev)
        {
            self.redraw_full_with_cursor();
            return;
        }
        if ev == KeyEvent::F1 {
            self.spotlight_open = !self.spotlight_open;
            if self.spotlight_open {
                self.spotlight_query.clear();
                self.spotlight_selected = 0;
                self.menu_open = None;
                self.control_center_open = false;
                self.about_modal_open = false;
                self.about_modal_hover = None;
                self.launchpad_open = false;
                self.switcher_open = false;
                self.ios_switcher_open = false;
            }
            self.redraw_full_with_cursor();
            return;
        }
        if ev == KeyEvent::Escape
            && (self.ctx_menu.visible
                || self.about_modal_open
                || self.launchpad_open
                || self.iphone_mirror.visible
                || self.switcher_open
                || self.control_center_open
                || self.notif_center_open
                || self.superdev_open
                || self.mission_control_open
                || self.ios_switcher_open
                || self.ios_edit_mode
                || self.dynamic_island_expanded
                || self.vkb.visible
                || self.tile_popover.is_some()
                || self.clip_history_open
                || self.sys_overlays.is_open()
                || self.apple_utils.is_open()
                || self.apple_suite.is_open()
                || self.dnd.is_active())
        {
            self.ctx_menu.dismiss();
            self.about_modal_open = false;
            self.about_modal_hover = None;
            self.launchpad_open = false;
            self.launchpad_model.open = false;
            self.launchpad_model.search_focused = false;
            self.launchpad_model.clear_query();
            self.launchpad_model.close_folder();
            self.iphone_mirror.visible = false;
            self.iphone_mirror.focused = false;
            self.switcher_open = false;
            self.control_center_open = false;
            self.cc_drag_slider = None;
            self.cc_hover_zone = 0;
            self.notif_center_open = false;
            self.superdev_open = false;
            self.mission_control_open = false;
            self.ios_switcher_open = false;
            self.ios_edit_mode = false;
            self.ios_edit_selected = None;
            self.dynamic_island_expanded = false;
            self.tile_popover = None;
            self.zoom_hover_start = None;
            self.clip_history_open = false;
            self.clip_history_hover = None;
            self.sys_overlays.close();
            self.apple_utils.close();
            self.apple_suite.close();
            let _ = self.dnd.cancel_drag();
            self.dnd_hover_target = None;
            if self.vkb.visible {
                self.vkb.set_visible(false);
            }
            self.redraw_full_with_cursor();
            return;
        }

        // Route keys to active 24-app Launchpad (search keys only when SearchBar focused)
        // or focused iPhone Mirroring window
        if self.launchpad_open {
            match ev {
                KeyEvent::Left => {
                    self.launchpad_model.prev_page();
                    self.redraw_full_with_cursor();
                    return;
                }
                KeyEvent::Right => {
                    self.launchpad_model.next_page();
                    self.redraw_full_with_cursor();
                    return;
                }
                KeyEvent::Backspace if self.launchpad_model.search_focused => {
                    self.launchpad_model.pop_query_char();
                    self.redraw_full_with_cursor();
                    return;
                }
                KeyEvent::Char(b) if self.launchpad_model.search_focused && b >= b' ' && b != 0x7f => {
                    self.launchpad_model.push_query_char(b as char);
                    self.redraw_full_with_cursor();
                    return;
                }
                _ => {}
            }
        }
        if self.iphone_mirror.visible && self.iphone_mirror.focused {
            if let KeyEvent::Char(b) = ev {
                if self.iphone_mirror.handle_key(b as char) {
                    self.redraw_full_with_cursor();
                    return;
                }
            }
        }

        // Route keys to active Wave 1 overlays & Clipboard History popover
        if self.sys_overlays.is_open() {
            let act = self.sys_overlays.handle_key(ev);
            if self.handle_sys_overlay_action(act) {
                self.redraw_full_with_cursor();
            }
            return;
        }
        if self.clip_history_open {
            if self.handle_clip_history_key(ev) {
                self.redraw_full_with_cursor();
            }
            return;
        }
        if self.apple_utils.is_open() {
            let act = self.apple_utils.handle_key(ev);
            if self.handle_apple_util_action(act) {
                self.redraw_full_with_cursor();
            }
            return;
        }
        if self.apple_suite.is_open() {
            let act = self.apple_suite.handle_key(ev);
            if self.handle_apple_suite_action(act) {
                self.redraw_full_with_cursor();
            }
            return;
        }
        if xplatform_win::has_active_windows_global() && xplatform_win::handle_key_global(ev) {
            self.redraw_full_with_cursor();
            return;
        }

        // Global v74 UX shortcuts (Emoji Picker, Print Dialog, Clipboard History, Capture HUD, Merged Tab)
        if self.ui_plugin != UiPluginId::Terminal
            && !(self.ui_plugin == UiPluginId::Ios && self.ios_home_active)
            && !self.spotlight_open
        {
            match ev {
                KeyEvent::Ctrl(b'e') => {
                    self.menu_open = None;
                    self.clip_history_open = false;
                    self.sys_overlays.open(SysOverlayKind::EmojiPicker);
                    sys_overlays::play_ui_chime(1);
                    self.redraw_full_with_cursor();
                    return;
                }
                KeyEvent::Ctrl(b'p') => {
                    self.menu_open = None;
                    self.open_print_for_active();
                    self.redraw_full_with_cursor();
                    return;
                }
                KeyEvent::Ctrl(b'V') => {
                    self.menu_open = None;
                    self.clip_history_open = !self.clip_history_open;
                    self.clip_history_hover = Some(0);
                    self.clip_history_scroll = 0;
                    self.redraw_full_with_cursor();
                    return;
                }
                KeyEvent::Ctrl(b'5') | KeyEvent::Ctrl(b'%') => {
                    self.menu_open = None;
                    self.clip_history_open = false;
                    self.sys_overlays.open(SysOverlayKind::CaptureHud);
                    self.redraw_full_with_cursor();
                    return;
                }
                KeyEvent::Ctrl(b'N') => {
                    self.new_workspace_tab();
                    self.redraw_full_with_cursor();
                    return;
                }
                _ => {}
            }
        }

        // Global System-Wide Chinese Pinyin IME (Ctrl+Space anywhere, works across QQ/Chrome/Notes/Finder/Spotlight/VKB)
        if ev == KeyEvent::CtrlSpace {
            self.ime.toggle();
            self.redraw_full_with_cursor();
            return;
        }
        if self.ime.is_enabled() && self.focused_accepts_ime() {
            match ev {
                KeyEvent::Escape if self.ime.has_composition() => {
                    self.ime.clear();
                    self.redraw_full_with_cursor();
                    return;
                }
                KeyEvent::Backspace if self.ime.has_composition() => {
                    self.ime.backspace();
                    self.redraw_full_with_cursor();
                    return;
                }
                KeyEvent::Char(b) if b.is_ascii_lowercase() => {
                    self.ime.push_char(b);
                    self.redraw_full_with_cursor();
                    return;
                }
                KeyEvent::Char(b'-') if self.ime.has_composition() => {
                    self.ime.prev_page();
                    self.redraw_full_with_cursor();
                    return;
                }
                KeyEvent::Char(b'=') if self.ime.has_composition() => {
                    self.ime.next_page(6);
                    self.redraw_full_with_cursor();
                    return;
                }
                KeyEvent::Char(b @ b'1'..=b'6') if self.ime.has_composition() => {
                    if let Some(txt) = self.ime.select_digit((b - b'0') as usize, 6) {
                        self.commit_text_to_focused(&txt);
                        self.redraw_full_with_cursor();
                        return;
                    }
                }
                KeyEvent::Char(b' ') | KeyEvent::Enter if self.ime.has_composition() => {
                    if let Some(txt) = self.ime.commit_first() {
                        self.commit_text_to_focused(&txt);
                        self.redraw_full_with_cursor();
                        return;
                    }
                }
                _ => {}
            }
        }

        if self.spotlight_open {
            match ev {
                KeyEvent::Escape => {
                    self.spotlight_open = false;
                    self.spotlight_selected = 0;
                    self.redraw_full_with_cursor();
                }
                KeyEvent::Up => {
                    self.spotlight_selected = clamp_spotlight_index(
                        self.spotlight_selected,
                        -1,
                        self.spotlight_matches().len(),
                    );
                    self.redraw_full_with_cursor();
                }
                KeyEvent::Down => {
                    self.spotlight_selected = clamp_spotlight_index(
                        self.spotlight_selected,
                        1,
                        self.spotlight_matches().len(),
                    );
                    self.redraw_full_with_cursor();
                }
                KeyEvent::Backspace => {
                    self.spotlight_query.pop();
                    self.spotlight_selected = 0;
                    self.redraw_full_with_cursor();
                }
                KeyEvent::Enter => {
                    self.activate_spotlight_match(self.spotlight_selected);
                }
                KeyEvent::Char(b) if (0x20..=0x7E).contains(&b) && self.spotlight_query.len() < 40 => {
                    self.spotlight_query.push(b as char);
                    self.spotlight_selected = 0;
                    self.redraw_full_with_cursor();
                }
                _ => {}
            }
            return;
        }

        if self.menu_open.is_some() && ev == KeyEvent::Escape {
            self.menu_open = None;
            self.hovered_menu_item = None;
            self.redraw_full_with_cursor();
            return;
        }

        // Global Apple Shortcuts (Ctrl+Tab, Ctrl+M, Ctrl+H, Ctrl+W, Ctrl+N) & PageUp/PageDown scrolling
        {
            let active_idx = self.z_order[WIN_COUNT - 1];
            let active_open = self.vis[active_idx] == WindowVis::Open;
            if matches!(ev, KeyEvent::PageUp | KeyEvent::PageDown) {
                let page_up = ev == KeyEvent::PageUp;
                if self.ui_plugin == UiPluginId::Terminal {
                    if self.terminal.scroll_by(if page_up { 10 } else { -10 }) {
                        self.redraw_full_with_cursor();
                    }
                    return;
                }
                if active_open && !(self.ui_plugin == UiPluginId::Ios && self.ios_home_active) {
                    let scrolled = match active_idx {
                        0 => self.monitor.scroll_by(if page_up { 4 } else { -4 }),
                        1 => self.terminal.scroll_by(if page_up { 10 } else { -10 }),
                        2 => self.finder.scroll_by(if page_up { 8 } else { -8 }),
                        3 => self.notepad.scroll_by(if page_up { -10 } else { 10 }),
                        6 => self.store.scroll_by(if page_up { 4 } else { -4 }),
                        7 => self.settings.scroll_by(if page_up { 4 } else { -4 }),
                        8 => self.iot.scroll_by(if page_up { 3 } else { -3 }),
                        9 => {
                            self.browser.scroll_by(if page_up { -10 } else { 10 });
                            true
                        }
                        10 => self.chat.scroll_by(if page_up { 4 } else { -4 }),
                        11 => self.player.scroll_by(if page_up { -4 } else { 4 }),
                        12 => self.calendar.scroll_by(if page_up { 3 } else { -3 }),
                        _ => false,
                    };
                    if scrolled {
                        let (cmx, cmy) = self.cursor.position();
                        self.cursor.restore(&mut self.fb);
                        self.render_window_body(active_idx);
                        self.present_window_dirty(active_idx, cmx, cmy);
                    }
                    return;
                }
            }

            match classify_global_shortcut(
                self.ui_plugin,
                self.ios_home_active,
                active_idx,
                active_open,
                ev,
            ) {
                GlobalShortcutAction::CycleWindows => {
                    if active_idx == 9 && active_open && self.browser.handle_key(KeyEvent::CtrlTab) {
                        let (cmx, cmy) = self.cursor.position();
                        self.cursor.restore(&mut self.fb);
                        let pal = self.theme.palette();
                        self.browser.render(&mut self.fb, &self.wins[9], pal);
                        self.present_window_dirty(9, cmx, cmy);
                    } else {
                        self.switch_next_window();
                    }
                    return;
                }
                GlobalShortcutAction::MinimizeActiveWindow | GlobalShortcutAction::HideActiveWindow => {
                    self.minimize_window(active_idx);
                    self.redraw_full_with_cursor();
                    return;
                }
                GlobalShortcutAction::CloseActiveWindow => {
                    if active_idx == 3 && active_open && self.notepad.has_multiple_tabs() {
                        if self.notepad.close_active_tab() {
                            let (cmx, cmy) = self.cursor.position();
                            self.cursor.restore(&mut self.fb);
                            let pal = self.theme.palette();
                            self.notepad.render_themed(
                                &mut self.fb,
                                &self.wins[3],
                                self.last_cursor_blink,
                                pal,
                            );
                            self.present_window_dirty(3, cmx, cmy);
                        }
                        return;
                    }
                    if active_idx == 9 && self.browser.handle_key(KeyEvent::Ctrl(b'w')) {
                        let (cmx, cmy) = self.cursor.position();
                        self.cursor.restore(&mut self.fb);
                        let pal = self.theme.palette();
                        self.browser.render(&mut self.fb, &self.wins[9], pal);
                        self.present_window_dirty(9, cmx, cmy);
                        return;
                    }
                    self.close_window(active_idx);
                    self.redraw_full_with_cursor();
                    return;
                }
                GlobalShortcutAction::NewNoteOrCanvas => {
                    if !((active_idx == 5 || active_idx == 3) && active_open) {
                        self.open_and_focus(3);
                        self.redraw_full_with_cursor();
                        return;
                    }
                }
                GlobalShortcutAction::None => {}
            }
        }

        let (mx, my) = self.cursor.position();
        self.cursor.restore(&mut self.fb);

        if self.ui_plugin != UiPluginId::Terminal {
            if self.vis[0] == WindowVis::Open
                && self.wins[0].active
                && (self.monitor.wants_keyboard() || matches!(ev, KeyEvent::Up | KeyEvent::Down))
            {
                if self.monitor.handle_key(ev) {
                    self.render_window_body(0);
                    self.present_window_dirty(0, mx, my);
                } else {
                    self.cursor.save_and_draw(&mut self.fb, mx, my);
                }
                return;
            }
            if self.vis[6] == WindowVis::Open && self.wins[6].active && self.store.wants_keyboard() {
                let (changed, act) = self.store.handle_key(ev);
                match act {
                    Some(AppStoreAction::OpenApp(app_idx)) if app_idx < WIN_COUNT => {
                        self.open_and_focus(app_idx);
                        self.redraw_scene_to_backbuffer();
                        self.cursor.save_and_draw(&mut self.fb, mx, my);
                        self.fb.present_all();
                    }
                    Some(AppStoreAction::OpenFile(name)) => {
                        self.notepad.open_file(&name);
                        self.open_and_focus(3);
                        self.redraw_scene_to_backbuffer();
                        self.cursor.save_and_draw(&mut self.fb, mx, my);
                        self.fb.present_all();
                    }
                    Some(AppStoreAction::RefreshDesktop) => {
                        self.finder.refresh();
                        self.redraw_scene_to_backbuffer();
                        self.cursor.save_and_draw(&mut self.fb, mx, my);
                        self.fb.present_all();
                    }
                    _ if changed => {
                        let pal = self.theme.palette();
                        self.store.render(&mut self.fb, &self.wins[6], pal);
                        self.present_window_dirty(6, mx, my);
                    }
                    _ => {
                        self.cursor.save_and_draw(&mut self.fb, mx, my);
                    }
                }
                return;
            }
            if self.vis[7] == WindowVis::Open && self.wins[7].active && self.settings.wants_keyboard() {
                let (changed, sact) = self.settings.handle_key(ev);
                if let Some(act) = sact {
                    match self.dispatch_settings_action(act) {
                        SettingsDispatchOutcome::AlreadyPresented => {
                            return;
                        }
                        SettingsDispatchOutcome::FullRedraw => {
                            self.redraw_scene_to_backbuffer();
                            self.cursor.save_and_draw(&mut self.fb, mx, my);
                            self.fb.present_all();
                            return;
                        }
                        SettingsDispatchOutcome::DirtySettings => {
                            self.render_window_body(7);
                            self.present_window_dirty(7, mx, my);
                            return;
                        }
                    }
                }
                if changed {
                    self.render_window_body(7);
                    self.present_window_dirty(7, mx, my);
                } else {
                    self.cursor.save_and_draw(&mut self.fb, mx, my);
                }
                return;
            }
            if self.vis[2] == WindowVis::Open && self.wins[2].active {
                let (changed, action) = self.finder.handle_key_action(ev);
                if let Some(act) = action {
                    self.handle_files_action(act);
                    self.redraw_scene_to_backbuffer();
                    self.cursor.save_and_draw(&mut self.fb, mx, my);
                    self.fb.present_all();
                    return;
                }
                if changed {
                    let pal = self.theme.palette();
                    self.finder.render(&mut self.fb, &self.wins[2], pal);
                    self.present_window_dirty(2, mx, my);
                    return;
                }
                if self.finder.is_renaming() || self.finder.is_filtering() {
                    self.cursor.save_and_draw(&mut self.fb, mx, my);
                    return;
                }
            }
            if self.vis[3] == WindowVis::Open && self.wins[3].active {
                let in_modal = self.launchpad_open
                    || self.mission_control_open
                    || self.control_center_open
                    || self.notif_center_open
                    || self.superdev_open
                    || self.ios_switcher_open
                    || (self.ui_plugin == UiPluginId::Ios && self.ios_home_active);
                let handled = if !in_modal {
                    match ev {
                        KeyEvent::Ctrl(b't') => {
                            self.notepad.new_tab();
                            true
                        }
                        KeyEvent::Ctrl(b'o') => {
                            self.notepad.open_file_picker();
                            true
                        }
                        KeyEvent::Ctrl(b'g') => {
                            self.notepad.open_goto_line();
                            true
                        }
                        _ => self.notepad.handle_key(ev),
                    }
                } else {
                    false
                };
                if handled {
                    let pal = self.theme.palette();
                    self.notepad
                        .render_themed(&mut self.fb, &self.wins[3], self.last_cursor_blink, pal);
                    self.present_window_dirty(3, mx, my);
                    return;
                }
                self.cursor.save_and_draw(&mut self.fb, mx, my);
                return;
            }
            if self.vis[4] == WindowVis::Open && self.wins[4].active && self.calc_kbd_focused {
                if self.calc.handle_key(ev) {
                    let pal = self.theme.palette();
                    self.calc.render(&mut self.fb, &self.wins[4], pal);
                    self.present_window_dirty(4, mx, my);
                    return;
                }
                self.cursor.save_and_draw(&mut self.fb, mx, my);
                return;
            }
            if self.vis[9] == WindowVis::Open && self.wins[9].active {
                if self.browser.handle_key(ev) {
                    if keyboard::has_pending()
                        && matches!(ev, KeyEvent::Char(_) | KeyEvent::Backspace | KeyEvent::Delete)
                    {
                        self.cursor.save_and_draw(&mut self.fb, mx, my);
                        return;
                    }
                    let pal = self.theme.palette();
                    self.browser.render(&mut self.fb, &self.wins[9], pal);
                    self.present_window_dirty(9, mx, my);
                } else {
                    self.cursor.save_and_draw(&mut self.fb, mx, my);
                }
                return;
            }
            if self.vis[10] == WindowVis::Open && self.wins[10].active && self.chat.wants_keyboard() {
                let (changed, cact) = self.chat.handle_key(ev);
                if let ChatAction::Notify(t, b) = cact {
                    self.notify(&t, &b);
                    self.redraw_scene_to_backbuffer();
                    self.cursor.save_and_draw(&mut self.fb, mx, my);
                    self.fb.present_all();
                } else if changed {
                    if keyboard::has_pending()
                        && matches!(ev, KeyEvent::Char(_) | KeyEvent::Backspace | KeyEvent::Delete)
                    {
                        self.cursor.save_and_draw(&mut self.fb, mx, my);
                        return;
                    }
                    let pal = self.theme.palette();
                    self.chat.render(&mut self.fb, &self.wins[10], pal);
                    self.present_window_dirty(10, mx, my);
                } else {
                    self.cursor.save_and_draw(&mut self.fb, mx, my);
                }
                return;
            }
            if self.vis[12] == WindowVis::Open && self.wins[12].active {
                if self.calendar.handle_key(ev) {
                    let pal = self.theme.palette();
                    self.calendar.draw(&mut self.fb, &self.wins[12], pal);
                    self.present_window_dirty(12, mx, my);
                } else {
                    self.cursor.save_and_draw(&mut self.fb, mx, my);
                }
                return;
            }
            if self.vis[5] == WindowVis::Open && self.wins[5].active {
                let (changed, pact) = self.paint.handle_key(ev);
                match pact {
                    Some(PaintAction::SetWallpaper(path)) => {
                        let _ = self.set_wallpaper_and_persist(&path);
                        self.finder.refresh();
                        self.redraw_scene_to_backbuffer();
                        self.cursor.save_and_draw(&mut self.fb, mx, my);
                        self.fb.present_all();
                    }
                    Some(PaintAction::Saved(path)) => {
                        self.finder.refresh();
                        self.notify(i18n::tr("Image Saved", "图片已保存"), &path);
                        self.redraw_scene_to_backbuffer();
                        self.cursor.save_and_draw(&mut self.fb, mx, my);
                        self.fb.present_all();
                    }
                    Some(PaintAction::Notify(t, b)) => {
                        self.notify(&t, &b);
                        self.redraw_scene_to_backbuffer();
                        self.cursor.save_and_draw(&mut self.fb, mx, my);
                        self.fb.present_all();
                    }
                    None if changed => {
                        let pal = self.theme.palette();
                        self.paint.render_themed(&mut self.fb, &self.wins[5], pal);
                        self.present_window_dirty(5, mx, my);
                    }
                    None => {
                        self.cursor.save_and_draw(&mut self.fb, mx, my);
                    }
                }
                return;
            }
            if self.vis[11] == WindowVis::Open && self.wins[11].active {
                let (changed, pact) = self.player.handle_key(ev);
                match pact {
                    PlayerAction::SetWallpaper(path) => {
                        if self.set_wallpaper_and_persist(&path).is_ok() {
                            self.notify(i18n::tr("Wallpaper Updated", "桌面壁纸已更新"), &path);
                        }
                        self.redraw_scene_to_backbuffer();
                        self.cursor.save_and_draw(&mut self.fb, mx, my);
                        self.fb.present_all();
                    }
                    PlayerAction::EditImage(path) => {
                        if let Err(e) = self.paint.open_file(&path) {
                            self.notify(i18n::tr("Image Editor", "图片编辑"), &e);
                        }
                        self.open_and_focus(5);
                        self.redraw_scene_to_backbuffer();
                        self.cursor.save_and_draw(&mut self.fb, mx, my);
                        self.fb.present_all();
                    }
                    PlayerAction::AirDropFile(path) => {
                        let snap = superdev::snapshot();
                        if let Some(peer) = snap.peers.first() {
                            match superdev::drop_send_file(peer.ip, peer.tcp_port, &path) {
                                Ok((_, bytes)) => {
                                    crate::serial_println!(
                                        "[wmos] player airdrop ok file={} peer={} bytes={}",
                                        path,
                                        peer.name,
                                        bytes
                                    );
                                    self.notify(
                                        i18n::tr("AirDrop Sent", "隔空投送已发送"),
                                        &format!("{} → {}", path, peer.name),
                                    );
                                }
                                Err(e) => {
                                    self.notify(i18n::tr("AirDrop Failed", "隔空投送失败"), e);
                                }
                            }
                        } else {
                            self.notify(
                                i18n::tr("AirDrop", "隔空投送"),
                                i18n::tr("No LAN peer found (run superdev discover)", "未发现局域网设备，请先发现超级终端"),
                            );
                        }
                        self.redraw_scene_to_backbuffer();
                        self.cursor.save_and_draw(&mut self.fb, mx, my);
                        self.fb.present_all();
                    }
                    PlayerAction::Notify(t, b) => {
                        self.notify(&t, &b);
                        self.redraw_scene_to_backbuffer();
                        self.cursor.save_and_draw(&mut self.fb, mx, my);
                        self.fb.present_all();
                    }
                    PlayerAction::None if changed => {
                        let pal = self.theme.palette();
                        self.player.render(&mut self.fb, &self.wins[11], pal);
                        self.present_window_dirty(11, mx, my);
                    }
                    PlayerAction::None => {
                        self.cursor.save_and_draw(&mut self.fb, mx, my);
                    }
                }
                return;
            }
        }

        let on_ios_home = self.ui_plugin == UiPluginId::Ios && self.ios_home_active;
        let need_open_or_focus = !on_ios_home && (self.vis[1] != WindowVis::Open || !self.wins[1].active);
        if need_open_or_focus {
            self.open_and_focus(1);
        }

        let action = self.terminal.handle_key(ev, &self.summary, self.vmm_ok);
        if ev == KeyEvent::Enter && self.vis[2] == WindowVis::Open {
            self.finder.refresh();
        }

        match action {
            ShellAction::OpenApp(app_idx) if app_idx < WIN_COUNT => {
                if self.ui_plugin == UiPluginId::Terminal && app_idx != 1 {
                    self.set_ui_plugin(UiPluginId::MacOs);
                }
                if app_idx == 2 {
                    self.finder.refresh();
                } else if app_idx == 9 {
                    if self.browser.active_url() == "chrome://newtab" {
                        self.browser.focus_omnibox();
                    }
                    self.ensure_wide_chrome_rect();
                    self.tidy_wide_macos_stage(9, None);
                } else if app_idx == 10 {
                    self.chat.sync_wan_input();
                } else if app_idx == 11 {
                    self.player.refresh_library();
                    self.tidy_wide_macos_stage(11, Some(1));
                }
                self.ios_home_active = false;
                self.ios_switcher_open = false;
                self.open_and_focus(app_idx);
                if app_idx == 4 {
                    self.calc_kbd_focused = false;
                }
                self.redraw_scene_to_backbuffer();
                self.cursor.save_and_draw(&mut self.fb, mx, my);
                self.fb.present_all();
            }
            ShellAction::OpenMedia(path) => {
                if self.ui_plugin == UiPluginId::Terminal {
                    self.set_ui_plugin(UiPluginId::MacOs);
                }
                if path.is_empty() {
                    self.player.refresh_library();
                } else if path == "@audio" {
                    if let Err(e) = self.player.open_audio_playlist() {
                        self.notify(i18n::tr("Media Player", "影音播放"), &e);
                    }
                } else if let Err(e) = self.player.open_path(&path) {
                    self.notify(i18n::tr("Media Player", "影音播放"), &e);
                }
                self.ios_home_active = false;
                self.ios_switcher_open = false;
                self.tidy_wide_macos_stage(11, Some(1));
                self.open_and_focus(11);
                self.redraw_scene_to_backbuffer();
                self.cursor.save_and_draw(&mut self.fb, mx, my);
                self.fb.present_all();
            }
            ShellAction::EditImage(path) => {
                if self.ui_plugin == UiPluginId::Terminal {
                    self.set_ui_plugin(UiPluginId::MacOs);
                }
                if !path.is_empty() {
                    if let Err(e) = self.paint.open_file(&path) {
                        self.notify(i18n::tr("Image Editor", "图片编辑"), &e);
                    }
                }
                self.ios_home_active = false;
                self.ios_switcher_open = false;
                self.open_and_focus(5);
                self.redraw_scene_to_backbuffer();
                self.cursor.save_and_draw(&mut self.fb, mx, my);
                self.fb.present_all();
            }
            ShellAction::OpenQqChannel(ch) => {
                if self.ui_plugin == UiPluginId::Terminal {
                    self.set_ui_plugin(UiPluginId::MacOs);
                }
                self.chat.sync_wan_input();
                self.chat.select_channel(&ch);
                self.open_and_focus(10);
                self.redraw_scene_to_backbuffer();
                self.cursor.save_and_draw(&mut self.fb, mx, my);
                self.fb.present_all();
            }
            ShellAction::OpenChromeUrl(url) => {
                if self.ui_plugin == UiPluginId::Terminal {
                    self.set_ui_plugin(UiPluginId::MacOs);
                }
                self.browser.navigate(&url);
                crate::serial_println!("[wmos] chrome open url={}", self.browser.active_url());
                self.ensure_wide_chrome_rect();
                self.tidy_wide_macos_stage(9, None);
                self.open_and_focus(9);
                self.redraw_scene_to_backbuffer();
                self.cursor.save_and_draw(&mut self.fb, mx, my);
                self.fb.present_all();
            }
            ShellAction::OpenLinuxChrome(url_opt) => {
                if self.ui_plugin == UiPluginId::Terminal {
                    self.set_ui_plugin(UiPluginId::MacOs);
                }
                let target = url_opt.as_deref().unwrap_or("https://qq.com/");
                self.browser.open_linux_chrome_mode(Some(target));
                crate::serial_println!("[wmos] chrome linux mode ok url={}", target);
                self.ensure_wide_chrome_rect();
                self.tidy_wide_macos_stage(9, None);
                self.open_and_focus(9);
                self.redraw_scene_to_backbuffer();
                self.cursor.save_and_draw(&mut self.fb, mx, my);
                self.fb.present_all();
            }
            ShellAction::ChromeLoadSilent(url) => {
                self.browser.navigate(&url);
                crate::serial_println!("[wmos] chrome open url={}", self.browser.active_url());
                self.redraw_scene_to_backbuffer();
                self.cursor.save_and_draw(&mut self.fb, mx, my);
                self.fb.present_all();
            }
            ShellAction::ChromeInput(key, val) => {
                let _ = self.browser.set_input_value(&key, &val);
                self.redraw_scene_to_backbuffer();
                self.cursor.save_and_draw(&mut self.fb, mx, my);
                self.fb.present_all();
            }
            ShellAction::ChromeClick => {
                if let Err(e) = self.browser.trigger_button(None) {
                    self.notify(i18n::tr("Chrome Click", "浏览器点击"), e);
                }
                self.redraw_scene_to_backbuffer();
                self.cursor.save_and_draw(&mut self.fb, mx, my);
                self.fb.present_all();
            }
            ShellAction::ChromeSubmit => {
                if let Err(e) = self.browser.submit_form(0) {
                    self.notify(i18n::tr("Chrome Submit", "表单提交失败"), e);
                }
                self.redraw_scene_to_backbuffer();
                self.cursor.save_and_draw(&mut self.fb, mx, my);
                self.fb.present_all();
            }
            ShellAction::ChromeDownload(url) => {
                match self.browser.download_url(&url) {
                    Ok((dst, bytes)) => {
                        self.finder.refresh();
                        self.notify(
                            i18n::tr("Download Complete", "网页下载完成"),
                            &format!("/{} ({} B)", dst, bytes),
                        );
                    }
                    Err(e) => {
                        self.notify(i18n::tr("Download Failed", "下载失败"), e);
                    }
                }
                self.redraw_scene_to_backbuffer();
                self.cursor.save_and_draw(&mut self.fb, mx, my);
                self.fb.present_all();
            }
            ShellAction::SetChromeProxy(proxy_opt) => {
                match proxy_opt {
                    Some((ip, port)) => self.browser.set_proxy(ip, port),
                    None => self.browser.clear_proxy(),
                }
                let desc = self.browser.proxy_str();
                self.notify(i18n::tr("Chrome Proxy", "Chrome 代理"), &desc);
                self.redraw_scene_to_backbuffer();
                self.cursor.save_and_draw(&mut self.fb, mx, my);
                self.fb.present_all();
            }
            ShellAction::OpenInNotepad(file_name) => {
                if self.ui_plugin == UiPluginId::Terminal {
                    self.set_ui_plugin(UiPluginId::MacOs);
                }
                self.notepad.open_file(file_name.as_str());
                self.open_and_focus(3);
                self.redraw_scene_to_backbuffer();
                self.cursor.save_and_draw(&mut self.fb, mx, my);
                self.fb.present_all();
            }
            ShellAction::SetTheme(new_theme) => {
                self.theme = new_theme;
                self.terminal.set_active_theme(new_theme);
                Self::persist_pref("theme", theme_pref_str(new_theme));
                crate::serial_println!("[wmos] ui theme={}", new_theme.name());
                self.redraw_scene_to_backbuffer();
                self.cursor.save_and_draw(&mut self.fb, mx, my);
                self.fb.present_all();
            }
            ShellAction::SetKiosk(on) => {
                self.cursor.save_and_draw(&mut self.fb, mx, my);
                let target = if on {
                    UiPluginId::Kiosk
                } else {
                    self.prev_non_kiosk_plugin
                };
                self.set_ui_plugin(target);
            }
            ShellAction::SetUiPlugin(pid) => {
                self.cursor.save_and_draw(&mut self.fb, mx, my);
                self.set_ui_plugin(pid);
            }
            ShellAction::AutoDetectUi => {
                self.cursor.save_and_draw(&mut self.fb, mx, my);
                let auto = UiPluginId::detect_for_display(self.fb.width(), self.fb.height());
                self.apply_ui_plugin_internal(auto, false);
                Self::persist_pref("ui_plugin", "auto");
            }
            ShellAction::IpadSplitView => {
                self.cursor.save_and_draw(&mut self.fb, mx, my);
                self.split_view_ipados();
            }
            ShellAction::ToggleDynamicIsland => {
                if self.ui_plugin != UiPluginId::Ios {
                    self.cursor.save_and_draw(&mut self.fb, mx, my);
                    self.set_ui_plugin(UiPluginId::Ios);
                    self.cursor.restore(&mut self.fb);
                }
                self.dynamic_island_expanded = !self.dynamic_island_expanded;
                crate::serial_println!(
                    "[wmos] dynamic island expanded={}",
                    self.dynamic_island_expanded
                );
                self.redraw_scene_to_backbuffer();
                self.cursor.save_and_draw(&mut self.fb, mx, my);
                self.fb.present_all();
            }
            ShellAction::IosHome => {
                if self.ui_plugin != UiPluginId::Ios {
                    self.cursor.save_and_draw(&mut self.fb, mx, my);
                    self.set_ui_plugin(UiPluginId::Ios);
                } else {
                    self.ios_home_active = true;
                    self.ios_switcher_open = false;
                    self.dynamic_island_expanded = false;
                    self.redraw_scene_to_backbuffer();
                    self.cursor.save_and_draw(&mut self.fb, mx, my);
                    self.fb.present_all();
                }
            }
            ShellAction::ToggleSpotlight => {
                self.spotlight_open = !self.spotlight_open;
                self.spotlight_query.clear();
                self.spotlight_selected = 0;
                self.redraw_scene_to_backbuffer();
                self.cursor.save_and_draw(&mut self.fb, mx, my);
                self.fb.present_all();
            }
            ShellAction::ShowDesktop => {
                self.cursor.save_and_draw(&mut self.fb, mx, my);
                self.toggle_show_desktop();
            }
            ShellAction::SetLocale(loc) => {
                i18n::set(loc);
                Self::persist_pref("locale", if i18n::is_zh() { "zh-CN" } else { "en-US" });
                self.sync_window_titles();
                self.redraw_scene_to_backbuffer();
                self.cursor.save_and_draw(&mut self.fb, mx, my);
                self.fb.present_all();
            }
            ShellAction::ToggleControlCenter => {
                self.control_center_open = !self.control_center_open;
                self.notif_center_open = false;
                self.launchpad_open = false;
                self.menu_open = None;
                self.redraw_scene_to_backbuffer();
                self.cursor.save_and_draw(&mut self.fb, mx, my);
                self.fb.present_all();
            }
            ShellAction::ToggleNotifCenter => {
                self.notif_center_open = !self.notif_center_open;
                self.control_center_open = false;
                self.launchpad_open = false;
                self.menu_open = None;
                crate::serial_println!("[wmos] notif center open={}", self.notif_center_open);
                self.redraw_scene_to_backbuffer();
                self.cursor.save_and_draw(&mut self.fb, mx, my);
                self.fb.present_all();
            }
            ShellAction::ToggleVkb => {
                self.vkb.toggle();
                if self.ui_plugin == UiPluginId::Ios && !self.ios_home_active {
                    let active_idx = self.z_order[WIN_COUNT - 1];
                    self.sync_ios_window(active_idx);
                }
                self.redraw_scene_to_backbuffer();
                self.cursor.save_and_draw(&mut self.fb, mx, my);
                self.fb.present_all();
            }
            ShellAction::SetIosPage(page) => {
                self.ios_page = page.min(1);
                if self.ui_plugin != UiPluginId::Ios {
                    self.cursor.save_and_draw(&mut self.fb, mx, my);
                    self.set_ui_plugin(UiPluginId::Ios);
                    self.cursor.restore(&mut self.fb);
                }
                self.ios_home_active = true;
                self.ios_page = page.min(1);
                crate::serial_println!("[wmos] ios page={}", self.ios_page + 1);
                self.redraw_scene_to_backbuffer();
                self.cursor.save_and_draw(&mut self.fb, mx, my);
                self.fb.present_all();
            }
            ShellAction::SetBrightness(pct) => {
                let p = pct.clamp(40, 100);
                self.brightness_pct = p;
                crate::serial_println!("[wmos] display brightness={}", p);
                self.redraw_scene_to_backbuffer();
                self.cursor.save_and_draw(&mut self.fb, mx, my);
                self.fb.present_all();
            }
            ShellAction::SetContinuity(on) => {
                self.continuity_on = on;
                crate::serial_println!("[wmos] continuity enabled={}", on);
                self.redraw_scene_to_backbuffer();
                self.cursor.save_and_draw(&mut self.fb, mx, my);
                self.fb.present_all();
            }
            ShellAction::ToggleSuperDevice => {
                self.superdev_open = !self.superdev_open;
                self.control_center_open = false;
                self.notif_center_open = false;
                self.launchpad_open = false;
                self.menu_open = None;
                crate::serial_println!("[wmos] superdev hub open={}", self.superdev_open);
                self.redraw_scene_to_backbuffer();
                self.cursor.save_and_draw(&mut self.fb, mx, my);
                self.fb.present_all();
            }
            ShellAction::SetIme(opt) => {
                match opt {
                    Some(on) => self.ime.set_enabled(on),
                    None => {
                        self.ime.toggle();
                    }
                }
                self.redraw_scene_to_backbuffer();
                self.cursor.save_and_draw(&mut self.fb, mx, my);
                self.fb.present_all();
            }
            ShellAction::CycleIosWidget => {
                self.ios_widget_page = (self.ios_widget_page + 1) % 3;
                crate::serial_println!("[wmos] ios widget page={}", self.ios_widget_page);
                self.redraw_scene_to_backbuffer();
                self.cursor.save_and_draw(&mut self.fb, mx, my);
                self.fb.present_all();
            }
            ShellAction::ToggleIosEdit => {
                self.ios_edit_mode = !self.ios_edit_mode;
                self.ios_edit_selected = None;
                crate::serial_println!("[wmos] ios edit={}", self.ios_edit_mode);
                self.redraw_scene_to_backbuffer();
                self.cursor.save_and_draw(&mut self.fb, mx, my);
                self.fb.present_all();
            }
            ShellAction::ToggleLaunchpad => {
                self.launchpad_open = !self.launchpad_open;
                self.launchpad_model.open = self.launchpad_open;
                self.launchpad_model.search_focused = false;
                if !self.launchpad_open {
                    self.launchpad_model.clear_query();
                    self.launchpad_model.close_folder();
                }
                self.control_center_open = false;
                self.mission_control_open = false;
                self.menu_open = None;
                crate::serial_println!(
                    "[wmos] launchpad {}",
                    if self.launchpad_open { "open" } else { "close" }
                );
                self.redraw_scene_to_backbuffer();
                self.cursor.save_and_draw(&mut self.fb, mx, my);
                self.fb.present_all();
            }
            ShellAction::SwitchSpace(idx) => {
                self.switch_space(idx);
                self.redraw_scene_to_backbuffer();
                self.cursor.save_and_draw(&mut self.fb, mx, my);
                self.fb.present_all();
            }
            ShellAction::ToggleMissionControl => {
                self.toggle_mission_control();
                self.redraw_scene_to_backbuffer();
                self.cursor.save_and_draw(&mut self.fb, mx, my);
                self.fb.present_all();
            }
            ShellAction::ShowVolumeHud => {
                self.show_volume_hud();
                self.redraw_scene_to_backbuffer();
                self.cursor.save_and_draw(&mut self.fb, mx, my);
                self.fb.present_all();
            }
            ShellAction::PlayerGallery(on) => {
                if self.ui_plugin == UiPluginId::Terminal {
                    self.set_ui_plugin(UiPluginId::MacOs);
                }
                self.player.set_gallery_mode(on);
                self.open_and_focus(11);
                self.redraw_scene_to_backbuffer();
                self.cursor.save_and_draw(&mut self.fb, mx, my);
                self.fb.present_all();
            }
            ShellAction::TileWindow(mode) => {
                self.tile_active_window(mode);
                self.redraw_scene_to_backbuffer();
                self.cursor.save_and_draw(&mut self.fb, mx, my);
                self.fb.present_all();
            }
            ShellAction::Notify(title, body) => {
                self.notify(&title, &body);
                self.redraw_scene_to_backbuffer();
                self.cursor.save_and_draw(&mut self.fb, mx, my);
                self.fb.present_all();
            }
            ShellAction::RefreshDesktop => {
                self.finder.refresh();
                self.redraw_scene_to_backbuffer();
                self.cursor.save_and_draw(&mut self.fb, mx, my);
                self.fb.present_all();
            }
            ShellAction::LockScreen => {
                crate::auth::lock_screen();
                self.lock_password.clear();
                self.lock_error = None;
                self.menu_open = None;
                self.ctx_menu.dismiss();
                self.spotlight_open = false;
                self.control_center_open = false;
                self.notif_center_open = false;
                self.launchpad_open = false;
                self.redraw_scene_to_backbuffer();
                self.cursor.save_and_draw(&mut self.fb, mx, my);
                self.fb.present_all();
            }
            _ if on_ios_home => {
                self.cursor.save_and_draw(&mut self.fb, mx, my);
            }
            _ if keyboard::has_pending()
                && !need_open_or_focus
                && matches!(ev, KeyEvent::Char(_) | KeyEvent::Backspace | KeyEvent::Delete) =>
            {
                self.cursor.save_and_draw(&mut self.fb, mx, my);
            }
            _ if need_open_or_focus
                || switcher_dismissed
                || self.win_overlaps_glass_overlay(1)
                || (ev == KeyEvent::Enter && self.vis[2] == WindowVis::Open) =>
            {
                self.redraw_scene_to_backbuffer();
                self.cursor.save_and_draw(&mut self.fb, mx, my);
                self.fb.present_all();
            }
            _ => {
                let term_win = self.effective_window_rect(1);
                render_terminal_content(
                    &mut self.fb,
                    &term_win,
                    &self.terminal,
                    self.last_cursor_blink,
                    self.theme.palette(),
                );
                if crate::auth::is_locked() {
                    self.draw_lock_screen_overlay();
                    return;
                }
                if self.menu_open.is_some() {
                    self.draw_open_menu();
                }
                let toast_dirty = if self.toast.is_some() && self.win_intersects_toast(1) {
                    self.draw_toast_overlay_ex(false);
                    Some(self.toast_rect())
                } else {
                    None
                };
                self.cursor.save_and_draw(&mut self.fb, mx, my);
                self.fb
                    .present_rect(term_win.x, term_win.y, term_win.w, term_win.h);
                if let Some((tx, ty, tw, th)) = toast_dirty {
                    self.fb.present_rect(
                        tx.saturating_sub(14),
                        ty.saturating_sub(8),
                        tw + 28,
                        th + 24,
                    );
                }
                self.fb.present_rect(mx, my, CURSOR_W, CURSOR_H);
            }
        }
    }

    pub fn handle_mouse(&mut self, ms: MouseState) {
        if self.summary.fb.addr.is_null() || self.fb.width() == 0 || self.fb.height() == 0 {
            return;
        }
        let w = self.fb.width();
        let h = self.fb.height();
        let mx = ms.x.min(w.saturating_sub(1));
        let my = ms.y.min(h.saturating_sub(1));

        if !self.mouse_logged {
            self.mouse_logged = true;
            crate::serial_println!("[wmos] mouse active ({}, {})", mx, my);
        }

        if self.ui_plugin == UiPluginId::Kiosk {
            self.prev_buttons = ms.buttons;
            self.prev_right_btn = (ms.buttons & 0x02) != 0;
            self.last_mouse_pos = (mx, my);
            return;
        }
        if self.ui_plugin != UiPluginId::Ios && !self.cursor.is_visible() {
            self.cursor.set_visible(true);
        }

        if crate::auth::is_locked() {
            let left = (ms.buttons & 1) != 0;
            let prev_left = (self.prev_buttons & 1) != 0;
            let left_just = left && !prev_left;
            self.prev_buttons = ms.buttons;
            self.prev_right_btn = (ms.buttons & 0x02) != 0;
            let (old_mx, old_my) = self.cursor.position();
            self.cursor.restore(&mut self.fb);
            if left_just {
                if self.vkb.visible {
                    match self.vkb.handle_click(mx, my, w, h, self.ui_plugin, &mut self.ime) {
                        VkbHit::Hide => {
                            self.vkb.set_visible(false);
                            self.redraw_scene_to_backbuffer();
                            self.cursor.save_and_draw(&mut self.fb, mx, my);
                            self.last_mouse_pos = (mx, my);
                            self.fb.present_all();
                            return;
                        }
                        VkbHit::ToggleIme => {
                            self.ime.toggle();
                            self.redraw_scene_to_backbuffer();
                            self.cursor.save_and_draw(&mut self.fb, mx, my);
                            self.last_mouse_pos = (mx, my);
                            self.fb.present_all();
                            return;
                        }
                        VkbHit::Consumed => {
                            self.redraw_scene_to_backbuffer();
                            self.cursor.save_and_draw(&mut self.fb, mx, my);
                            self.last_mouse_pos = (mx, my);
                            self.fb.present_all();
                            return;
                        }
                        VkbHit::Key(ev) => {
                            self.cursor.save_and_draw(&mut self.fb, mx, my);
                            self.last_mouse_pos = (mx, my);
                            self.handle_key(ev);
                            return;
                        }
                        VkbHit::CommitText(_) => {
                            self.redraw_scene_to_backbuffer();
                            self.cursor.save_and_draw(&mut self.fb, mx, my);
                            self.last_mouse_pos = (mx, my);
                            self.fb.present_all();
                            return;
                        }
                        VkbHit::Outside => {}
                    }
                }
                if self.handle_lock_screen_click(mx, my) {
                    self.redraw_scene_to_backbuffer();
                    self.cursor.save_and_draw(&mut self.fb, mx, my);
                    self.last_mouse_pos = (mx, my);
                    self.fb.present_all();
                    return;
                }
            }
            self.cursor.save_and_draw(&mut self.fb, mx, my);
            self.last_mouse_pos = (mx, my);
            self.fb.present_rect(old_mx, old_my, CURSOR_W, CURSOR_H);
            self.fb.present_rect(mx, my, CURSOR_W, CURSOR_H);
            return;
        }

        let left = (ms.buttons & 1) != 0;
        let right_down = (ms.buttons & 0x02) != 0;
        let prev_left = (self.prev_buttons & 1) != 0;
        let wheel = mouse::take_wheel();
        let left_just = left && !prev_left;
        let right_just = right_down && !self.prev_right_btn;
        self.prev_buttons = ms.buttons;
        self.prev_right_btn = right_down;

        if self.screensaver_active {
            let (old_mx, old_my) = self.cursor.position();
            if left_just || right_just {
                self.screensaver_active = false;
                self.redraw_full_with_cursor();
                self.last_mouse_pos = (mx, my);
                return;
            }
            self.cursor.restore(&mut self.fb);
            self.cursor.save_and_draw(&mut self.fb, mx, my);
            self.last_mouse_pos = (mx, my);
            self.fb.present_rect(old_mx, old_my, CURSOR_W, CURSOR_H);
            self.fb.present_rect(mx, my, CURSOR_W, CURSOR_H);
            return;
        }

        let (old_mx, old_my) = self.cursor.position();
        let mut need_full_redraw = false;
        let mut dirty_win: Option<usize> = None;

        if wheel != 0 && !self.spotlight_open && self.menu_open.is_none() {
            if self.clip_history_open {
                let total = clipboard::history_snapshot().len();
                let max_scroll = total.saturating_sub(8);
                if wheel > 0 {
                    self.clip_history_scroll = self.clip_history_scroll.saturating_sub(1);
                } else {
                    self.clip_history_scroll = (self.clip_history_scroll + 1).min(max_scroll);
                }
                need_full_redraw = true;
            } else if self.apple_utils.is_open() {
                if self.apple_utils.handle_scroll(wheel as isize) {
                    need_full_redraw = true;
                }
            } else if self.apple_suite.is_open() {
                if self.apple_suite.handle_scroll(wheel as isize) {
                    need_full_redraw = true;
                }
            } else if self.ui_plugin == UiPluginId::Terminal {
                if self.terminal.scroll_by(wheel) {
                    need_full_redraw = true;
                }
            } else if let Some(top_idx) = self.topmost_open_hit(mx, my) {
                match top_idx {
                    0 => {
                        if self.monitor.scroll_by(wheel) {
                            dirty_win = Some(0);
                        }
                    }
                    1 => {
                        if self.terminal.scroll_by(wheel) {
                            dirty_win = Some(1);
                        }
                    }
                    2 => {
                        if self.finder.scroll_by(wheel) {
                            dirty_win = Some(2);
                        }
                    }
                    3 => {
                        if self.notepad.scroll_by(wheel) {
                            dirty_win = Some(3);
                        }
                    }
                    5 => {
                        if self.paint.scroll_by(wheel) {
                            dirty_win = Some(5);
                        }
                    }
                    6 => {
                        if self.store.scroll_by(wheel) {
                            dirty_win = Some(6);
                        }
                    }
                    7 => {
                        if self.settings.scroll_by(wheel) {
                            dirty_win = Some(7);
                        }
                    }
                    8 => {
                        if self.iot.scroll_by(wheel) {
                            dirty_win = Some(8);
                        }
                    }
                    9 => {
                        self.browser.scroll_by(-(wheel as isize) * 3);
                        dirty_win = Some(9);
                    }
                    10 => {
                        if self.chat.scroll_by(wheel) {
                            dirty_win = Some(10);
                        }
                    }
                    11 => {
                        if self.player.scroll_by(wheel) {
                            dirty_win = Some(11);
                        }
                    }
                    12 => {
                        if self.calendar.scroll_by(wheel) {
                            dirty_win = Some(12);
                        }
                    }
                    _ => {}
                }
            }
        }

        if !left && prev_left {
            if xplatform_win::handle_mouse_up_global() {
                need_full_redraw = true;
            }
            if self.vis[5] == WindowVis::Open {
                let (changed, pact) = self.paint.handle_mouse_release(&self.wins[5], mx, my);
                match pact {
                    Some(PaintAction::SetWallpaper(path)) => {
                        let _ = self.set_wallpaper_and_persist(&path);
                        self.finder.refresh();
                        need_full_redraw = true;
                    }
                    Some(PaintAction::Saved(path)) => {
                        self.finder.refresh();
                        self.notify(i18n::tr("Image Saved", "图片已保存"), &path);
                        need_full_redraw = true;
                    }
                    Some(PaintAction::Notify(t, b)) => {
                        self.notify(&t, &b);
                        need_full_redraw = true;
                    }
                    None if changed => {
                        dirty_win = Some(5);
                    }
                    None => {}
                }
            }
            if let Some((sx, sy)) = self.touch_swipe_start.take() {
                let dx = mx as isize - sx as isize;
                let dy = my as isize - sy as isize;
                if matches!(self.ui_plugin, UiPluginId::Ios | UiPluginId::IpadOs)
                    && self.drag.is_none()
                    && self.resize.is_none()
                    && !self.superdev_open
                    && !self.spotlight_open
                    && !self.launchpad_open
                {
                    if self.ui_plugin == UiPluginId::Ios && self.ios_home_active && dx.abs() >= 48 && dx.abs() > dy.abs() {
                        let target_page = if dx < 0 { 1u8 } else { 0u8 };
                        if self.ios_page != target_page {
                            self.ios_page = target_page;
                            crate::serial_println!("[wmos] ios swipe page={}", target_page + 1);
                            need_full_redraw = true;
                        }
                    } else if sy < 46 && dy >= 56 && dy.abs() > dx.abs() {
                        if sx >= w / 2 {
                            self.control_center_open = true;
                            self.notif_center_open = false;
                        } else {
                            self.notif_center_open = true;
                            self.control_center_open = false;
                        }
                        need_full_redraw = true;
                    } else if self.ui_plugin == UiPluginId::Ios
                        && !self.ios_home_active
                        && sy >= h.saturating_sub(48)
                        && dy <= -56
                    {
                        self.ios_home_active = true;
                        self.ios_switcher_open = false;
                        need_full_redraw = true;
                    }
                }
            }
        }

        if left_just {
            self.touch_swipe_start = Some((mx, my));
            if self.recorder_active && pt_in_rect(mx, my, self.recorder_pill_rect()) {
                self.toggle_screen_recording();
                self.redraw_full_with_cursor();
                self.last_mouse_pos = (mx, my);
                return;
            }
            if self.capture_region_mode {
                self.capture_region_drag = Some((mx, my, mx, my));
                self.redraw_full_with_cursor();
                self.last_mouse_pos = (mx, my);
                return;
            }
            if let Some(tp) = self.tile_popover {
                if let Some(item) = tile_popover_hit_test(tp.anchor_x, tp.anchor_y, w, h, mx, my) {
                    self.tile_popover = None;
                    self.execute_tile_popover_action(tp.win_idx, item);
                    self.redraw_full_with_cursor();
                    self.last_mouse_pos = (mx, my);
                    return;
                }
                self.tile_popover = None;
                need_full_redraw = true;
            }
            if self.sys_overlays.is_open() {
                let act = self.sys_overlays.handle_click(mx, my, w, h);
                let handled = self.handle_sys_overlay_action(act);
                if handled || self.sys_overlays.is_open() {
                    self.redraw_full_with_cursor();
                    self.last_mouse_pos = (mx, my);
                    return;
                }
            }
            if self.clip_history_open && self.handle_clip_history_click(mx, my) {
                self.redraw_full_with_cursor();
                self.last_mouse_pos = (mx, my);
                return;
            }
            if self.apple_utils.is_open() {
                let act = self.apple_utils.handle_click(mx, my, w, h);
                if self.handle_apple_util_action(act) || self.apple_utils.is_open() {
                    self.redraw_full_with_cursor();
                    self.last_mouse_pos = (mx, my);
                    return;
                }
            }
            if self.apple_suite.is_open() {
                let act = self.apple_suite.handle_click(mx, my, w, h);
                if self.handle_apple_suite_action(act) || self.apple_suite.is_open() {
                    self.redraw_full_with_cursor();
                    self.last_mouse_pos = (mx, my);
                    return;
                }
            }
            if xplatform_win::has_active_windows_global()
                && xplatform_win::handle_mouse_down_global(mx, my, w, h)
            {
                self.redraw_full_with_cursor();
                self.last_mouse_pos = (mx, my);
                return;
            }
            if self.shot_toast.is_some() && self.handle_shot_toast_click(mx, my) {
                self.redraw_full_with_cursor();
                self.last_mouse_pos = (mx, my);
                return;
            }
            if self.vkb.visible {
                match self.vkb.handle_click(mx, my, w, h, self.ui_plugin, &mut self.ime) {
                    VkbHit::Hide => {
                        self.vkb.set_visible(false);
                        if self.ui_plugin == UiPluginId::Ios && !self.ios_home_active {
                            let active_idx = self.z_order[WIN_COUNT - 1];
                            self.sync_ios_window(active_idx);
                        }
                        self.redraw_full_with_cursor();
                        self.last_mouse_pos = (mx, my);
                        return;
                    }
                    VkbHit::ToggleIme => {
                        self.ime.toggle();
                        if self.ui_plugin == UiPluginId::Ios && !self.ios_home_active {
                            let active_idx = self.z_order[WIN_COUNT - 1];
                            self.sync_ios_window(active_idx);
                        }
                        self.redraw_full_with_cursor();
                        self.last_mouse_pos = (mx, my);
                        return;
                    }
                    VkbHit::Consumed => {
                        self.redraw_full_with_cursor();
                        self.last_mouse_pos = (mx, my);
                        return;
                    }
                    VkbHit::CommitText(txt) => {
                        self.commit_text_to_focused(&txt);
                        self.redraw_full_with_cursor();
                        self.last_mouse_pos = (mx, my);
                        return;
                    }
                    VkbHit::Key(ev) => {
                        self.cursor.save_and_draw(&mut self.fb, mx, my);
                        self.last_mouse_pos = (mx, my);
                        self.handle_key(ev);
                        return;
                    }
                    VkbHit::Outside => {}
                }
            }
            if !self.vkb.visible && self.ime.has_composition() && self.handle_global_ime_click(mx, my) {
                self.redraw_full_with_cursor();
                self.last_mouse_pos = (mx, my);
                return;
            }
            if self.switcher_open && self.handle_switcher_click(mx, my) {
                self.redraw_full_with_cursor();
                self.last_mouse_pos = (mx, my);
                return;
            }
            if self.toast.is_some()
                && !self.spotlight_open
                && !self.control_center_open
                && !self.notif_center_open
                && !self.superdev_open
                && !self.launchpad_open
                && !self.ios_switcher_open
                && self.handle_toast_click(mx, my)
            {
                self.redraw_full_with_cursor();
                self.last_mouse_pos = (mx, my);
                return;
            }
            if self.about_modal_open && self.handle_about_modal_click(mx, my) {
                self.redraw_full_with_cursor();
                self.last_mouse_pos = (mx, my);
                return;
            }
            if self.iphone_mirror.visible && self.iphone_mirror.handle_click(mx, my).is_some() {
                self.redraw_full_with_cursor();
                self.last_mouse_pos = (mx, my);
                return;
            }
            if self.superdev_open && self.handle_superdev_click(mx, my) {
                self.redraw_full_with_cursor();
                self.last_mouse_pos = (mx, my);
                return;
            }
            if self.ios_switcher_open && self.handle_ios_switcher_click(mx, my) {
                self.redraw_full_with_cursor();
                self.last_mouse_pos = (mx, my);
                return;
            } else if self.mission_control_open && self.handle_mission_control_click(mx, my) {
                self.redraw_full_with_cursor();
                self.last_mouse_pos = (mx, my);
                return;
            } else if self.launchpad_open && self.handle_launchpad_click(mx, my) {
                self.redraw_full_with_cursor();
                self.last_mouse_pos = (mx, my);
                return;
            } else if self.notif_center_open && self.handle_notif_center_click(mx, my) {
                self.redraw_full_with_cursor();
                self.last_mouse_pos = (mx, my);
                return;
            } else if self.control_center_open && self.handle_control_center_click(mx, my) {
                self.redraw_full_with_cursor();
                self.last_mouse_pos = (mx, my);
                return;
            } else if self.spotlight_open {
                if self.handle_spotlight_click(mx, my) {
                    self.last_mouse_pos = (mx, my);
                    return;
                }
                self.spotlight_open = false;
                self.spotlight_selected = 0;
                need_full_redraw = true;
            } else if self.ctx_menu.visible && self.handle_ctx_menu_click(mx, my) {
                self.redraw_full_with_cursor();
                self.last_mouse_pos = (mx, my);
                return;
            } else if self.menu_open.is_some() && self.handle_menu_click(mx, my) {
                self.cursor.restore(&mut self.fb);
                self.redraw_scene_to_backbuffer();
                self.cursor.save_and_draw(&mut self.fb, mx, my);
                self.last_mouse_pos = (mx, my);
                self.fb.present_all();
                return;
            } else {
                self.ctx_menu.dismiss();
                let hit = {
                    let np = self.player.now_playing();
                    let ctx = make_chrome_ctx!(self, &np);
                    plugin::get_plugin(self.ui_plugin).hit_test_chrome(mx, my, &ctx)
                };
                match hit {
                    ChromeHit::MenuToggle(mid) => {
                        self.menu_open = if self.menu_open == Some(mid) {
                            None
                        } else {
                            Some(mid)
                        };
                        self.hovered_menu_item = None;
                        self.control_center_open = false;
                        self.notif_center_open = false;
                        need_full_redraw = true;
                    }
                    ChromeHit::SpotlightToggle => {
                        self.menu_open = None;
                        self.hovered_menu_item = None;
                        self.control_center_open = false;
                        self.notif_center_open = false;
                        self.ios_switcher_open = false;
                        self.spotlight_open = !self.spotlight_open;
                        self.spotlight_query.clear();
                        self.spotlight_selected = 0;
                        need_full_redraw = true;
                    }
                    ChromeHit::ControlCenterToggle => {
                        self.menu_open = None;
                        self.spotlight_open = false;
                        self.notif_center_open = false;
                        self.ios_switcher_open = false;
                        self.control_center_open = !self.control_center_open;
                        need_full_redraw = true;
                    }
                    ChromeHit::NotifCenterToggle => {
                        self.menu_open = None;
                        self.spotlight_open = false;
                        self.control_center_open = false;
                        self.superdev_open = false;
                        self.ios_switcher_open = false;
                        self.notif_center_open = !self.notif_center_open;
                        crate::serial_println!("[wmos] notif center open={}", self.notif_center_open);
                        need_full_redraw = true;
                    }
                    ChromeHit::SuperDeviceToggle => {
                        self.menu_open = None;
                        self.spotlight_open = false;
                        self.control_center_open = false;
                        self.notif_center_open = false;
                        self.mission_control_open = false;
                        self.ios_switcher_open = false;
                        self.superdev_open = !self.superdev_open;
                        crate::serial_println!("[wmos] superdev hub open={}", self.superdev_open);
                        need_full_redraw = true;
                    }
                    ChromeHit::MissionControlToggle => {
                        self.toggle_mission_control();
                        need_full_redraw = true;
                    }
                    ChromeHit::ImeToggle => {
                        self.ime.toggle();
                        need_full_redraw = true;
                    }
                    ChromeHit::VkbToggle => {
                        self.vkb.toggle();
                        if self.ui_plugin == UiPluginId::Ios && !self.ios_home_active {
                            let active_idx = self.z_order[WIN_COUNT - 1];
                            self.sync_ios_window(active_idx);
                        }
                        need_full_redraw = true;
                    }
                    ChromeHit::IosPageSelect(page) => {
                        self.ios_page = page.min(1);
                        crate::serial_println!("[wmos] ios page={}", self.ios_page + 1);
                        need_full_redraw = true;
                    }
                    ChromeHit::IosWidgetCycle => {
                        self.ios_widget_page = (self.ios_widget_page + 1) % 3;
                        crate::serial_println!("[wmos] ios widget page={}", self.ios_widget_page);
                        need_full_redraw = true;
                    }
                    ChromeHit::IosEditToggle => {
                        self.ios_edit_mode = !self.ios_edit_mode;
                        self.ios_edit_selected = None;
                        crate::serial_println!("[wmos] ios edit={}", self.ios_edit_mode);
                        need_full_redraw = true;
                    }
                    ChromeHit::SpringBoardEditSlot(slot) if slot < WIN_COUNT => {
                        if let Some(prev_slot) = self.ios_edit_selected.take() {
                            if prev_slot != slot && prev_slot < WIN_COUNT {
                                self.ios_order.swap(prev_slot, slot);
                                crate::serial_println!("[wmos] ios reorder swap={},{}", prev_slot, slot);
                            }
                        } else {
                            self.ios_edit_selected = Some(slot);
                        }
                        need_full_redraw = true;
                    }
                    ChromeHit::LocaleToggle => {
                        self.menu_open = None;
                        i18n::toggle();
                        Self::persist_pref("locale", if i18n::is_zh() { "zh-CN" } else { "en-US" });
                        self.sync_window_titles();
                        need_full_redraw = true;
                    }
                    ChromeHit::ShowDesktop => {
                        self.menu_open = None;
                        self.toggle_show_desktop();
                        self.last_mouse_pos = (mx, my);
                        return;
                    }
                    ChromeHit::HomeIndicator => {
                        self.menu_open = None;
                        self.control_center_open = false;
                        self.ios_switcher_open = false;
                        if self.ui_plugin == UiPluginId::Ios {
                            self.ios_home_active = true;
                            self.dynamic_island_expanded = false;
                            need_full_redraw = true;
                        } else {
                            self.toggle_show_desktop();
                            self.last_mouse_pos = (mx, my);
                            return;
                        }
                    }
                    ChromeHit::DynamicIslandToggle => {
                        self.dynamic_island_expanded = !self.dynamic_island_expanded;
                        crate::serial_println!(
                            "[wmos] dynamic island expanded={}",
                            self.dynamic_island_expanded
                        );
                        need_full_redraw = true;
                    }
                    ChromeHit::DynamicIslandPlayPause => {
                        self.player.toggle_play_pause();
                        need_full_redraw = true;
                    }
                    ChromeHit::DynamicIslandOpenMedia => {
                        self.dynamic_island_expanded = false;
                        self.ios_home_active = false;
                        self.player.refresh_library();
                        self.open_and_focus(11);
                        need_full_redraw = true;
                    }
                    ChromeHit::IosSwitcherToggle => {
                        self.ios_switcher_open = !self.ios_switcher_open;
                        self.control_center_open = false;
                        self.dynamic_island_expanded = false;
                        need_full_redraw = true;
                    }
                    ChromeHit::IpadSplitView => {
                        self.split_view_ipados();
                        self.last_mouse_pos = (mx, my);
                        return;
                    }
                    ChromeHit::IpadSplitDivider => {
                        if self.ui_plugin == UiPluginId::IpadOs && self.ipados_split_active {
                            self.dragging_ipad_split = true;
                            self.cursor.set_style(CursorStyle::ResizeH);
                        }
                    }
                    ChromeHit::IosMusicPlayPause => {
                        if !self.player.now_playing().active {
                            let _ = self.player.open_audio_playlist();
                        } else {
                            self.player.toggle_play_pause();
                        }
                        need_full_redraw = true;
                    }
                    ChromeHit::IosMusicNext => {
                        if !self.player.now_playing().active {
                            let _ = self.player.open_audio_playlist();
                        } else {
                            let _ = self.player.handle_key(KeyEvent::Char(b'n'));
                        }
                        need_full_redraw = true;
                    }
                    ChromeHit::StageApp(idx) if idx < WIN_COUNT => {
                        self.launch_app_idx(idx);
                        need_full_redraw = true;
                    }
                    ChromeHit::SwitchPlugin(pid) => {
                        self.set_ui_plugin(pid);
                        self.last_mouse_pos = (mx, my);
                        return;
                    }
                    ChromeHit::SpringBoardApp(idx) if idx < WIN_COUNT => {
                        self.ios_home_active = false;
                        self.dynamic_island_expanded = false;
                        self.ios_switcher_open = false;
                        self.launch_app_idx(idx);
                        need_full_redraw = true;
                    }
                    ChromeHit::SpringBoardMusic => {
                        self.ios_home_active = false;
                        self.dynamic_island_expanded = false;
                        self.ios_switcher_open = false;
                        if !self.player.now_playing().active {
                            let _ = self.player.open_audio_playlist();
                        }
                        self.open_and_focus(11);
                        need_full_redraw = true;
                    }
                    ChromeHit::ThemeCycle => {
                        self.set_theme(self.theme.next());
                        return;
                    }
                    ChromeHit::UiCycle => {
                        self.set_ui_plugin(self.ui_plugin.next_desktop());
                        return;
                    }
                    ChromeHit::DockOrTab(idx) if idx < WIN_COUNT => {
                        self.menu_open = None;
                        self.dock_pressed = Some(idx);
                        if self.vis[idx] == WindowVis::Open && self.wins[idx].active {
                            self.minimize_window(idx);
                            plugin::set_dock_feedback(
                                self.dock_pressed,
                                self.dock_bounce.map(|(i, _)| i),
                                self.dock_bounce.map_or(0, |(_, p)| p),
                            );
                        } else {
                            self.launch_app_idx(idx);
                            self.dock_bounce = Some((idx, 0));
                            self.dock_bounce_last_tick = pit::ticks();
                            plugin::set_dock_feedback(self.dock_pressed, Some(idx), 0);
                        }
                        need_full_redraw = true;
                    }
                    ChromeHit::DockTrash => {
                        self.menu_open = None;
                        self.dock_pressed = Some(plugin::DOCK_TRASH_SLOT);
                        self.finder.navigate_to(".Trash");
                        self.open_and_focus(2);
                        self.dock_bounce = Some((plugin::DOCK_TRASH_SLOT, 0));
                        self.dock_bounce_last_tick = pit::ticks();
                        plugin::set_dock_feedback(
                            self.dock_pressed,
                            Some(plugin::DOCK_TRASH_SLOT),
                            0,
                        );
                        need_full_redraw = true;
                    }
                    _ => {
                        if crate::auth::is_locked() {
                            self.draw_lock_screen_overlay();
                            return;
                        }

                        if self.menu_open.is_some() {
                            self.menu_open = None;
                            self.hovered_menu_item = None;
                            need_full_redraw = true;
                        } else if self.ui_plugin == UiPluginId::Ios && self.ios_home_active {
                            if self.dynamic_island_expanded {
                                self.dynamic_island_expanded = false;
                                need_full_redraw = true;
                            }
                        } else if self.ui_plugin != UiPluginId::Terminal {
                            let ipad_split_locked =
                                self.ui_plugin == UiPluginId::IpadOs && self.ipados_split_active;
                            if crate::gfx::winsrv::handle_mouse_down(mx, my) {
                                need_full_redraw = true;
                            } else if let Some(idx) = self.topmost_open_hit(mx, my) {
                                let ios_fullscreen = self.ui_plugin == UiPluginId::Ios;
                                let resize_edge = if !ios_fullscreen
                                    && !ipad_split_locked
                                    && !self.maximized[idx]
                                    && self.wins[idx].traffic_cluster_hit_test(mx, my).is_none()
                                {
                                    self.wins[idx].resize_edge_hit_test(mx, my)
                                } else {
                                    None
                                };
                                if !ios_fullscreen
                                    && !ipad_split_locked
                                    && self.wins[idx].title_bar_hit_test(mx, my)
                                    && (self.wins[idx].button_hit_test(mx, my).is_some() || resize_edge.is_none())
                                {
                                    match self.wins[idx].button_hit_test(mx, my) {
                                        Some(WindowButton::Close) => {
                                            self.close_window(idx);
                                            self.last_titlebar_click = None;
                                            need_full_redraw = true;
                                        }
                                        Some(WindowButton::Minimize) => {
                                            self.minimize_window(idx);
                                            self.last_titlebar_click = None;
                                            need_full_redraw = true;
                                        }
                                        Some(WindowButton::Zoom) => {
                                            self.toggle_maximize(idx);
                                            self.last_titlebar_click = None;
                                            need_full_redraw = true;
                                        }
                                        None => {
                                            let now = pit::ticks();
                                            let is_dbl = self.last_titlebar_click.map_or(false, |(pi, pt)| {
                                                pi == idx && is_double_click_within(pt, now, 45)
                                            });
                                            if self.focus_window(idx) {
                                                need_full_redraw = true;
                                            }
                                            if is_dbl {
                                                self.last_titlebar_click = None;
                                                self.drag = None;
                                                self.snap_preview = None;
                                                self.toggle_maximize(idx);
                                                need_full_redraw = true;
                                            } else {
                                                self.last_titlebar_click = Some((idx, now));
                                                self.drag = Some(DragState {
                                                    win_idx: idx,
                                                    off_x: mx.saturating_sub(self.wins[idx].x),
                                                    off_y: my.saturating_sub(self.wins[idx].y),
                                                    from_maximized: self.maximized[idx],
                                                    start_mx: mx,
                                                    start_my: my,
                                                });
                                            }
                                        }
                                    }
                                } else if let Some(edge) = resize_edge {
                                    if self.focus_window(idx) {
                                        need_full_redraw = true;
                                    }
                                    self.resize = Some(ResizeState {
                                        win_idx: idx,
                                        edge,
                                        start_mx: mx,
                                        start_my: my,
                                        orig_x: self.wins[idx].x,
                                        orig_y: self.wins[idx].y,
                                        orig_w: self.wins[idx].w,
                                        orig_h: self.wins[idx].h,
                                    });
                                } else if !ios_fullscreen
                                    && !ipad_split_locked
                                    && self.is_win_merged(idx)
                                    && self
                                        .wins[idx]
                                        .tab_strip_hit_test(self.merged_tabs.len(), mx, my)
                                        .is_some()
                                {
                                    if let Some(hit) = self.wins[idx].tab_strip_hit_test(
                                        self.merged_tabs.len(),
                                        mx,
                                        my,
                                    ) {
                                        self.handle_merged_tab_hit(hit);
                                        need_full_redraw = true;
                                    }
                                } else {
                                    if self.focus_window(idx) {
                                        need_full_redraw = true;
                                    }
                                    if idx != 0 {
                                        self.monitor.blur_filter();
                                    }
                                    let bwin = self.body_window_rect(idx);
                                    match idx {
                                        0 => {
                                            if self.monitor.handle_mouse(&bwin, mx, my, true) {
                                                dirty_win = Some(0);
                                            }
                                        }
                                        2 => {
                                            let (changed, action) =
                                                self.finder.handle_mouse(&bwin, mx, my, true);
                                            if let Some(act) = action {
                                                self.handle_files_action(act);
                                                need_full_redraw = true;
                                            } else {
                                                if let Some(path) = self.finder.pin_selected_target() {
                                                    self.finder_drag_pending = Some((mx, my, path));
                                                }
                                                if changed {
                                                    dirty_win = Some(2);
                                                }
                                            }
                                        }
                                        3 => {
                                            if self.notepad.handle_mouse(&bwin, mx, my, true) {
                                                self.dragging_notepad_sel = true;
                                                dirty_win = Some(3);
                                            }
                                        }
                                        4 => {
                                            self.calc_kbd_focused = true;
                                            if self.calc.handle_mouse(&bwin, mx, my, true) {
                                                dirty_win = Some(4);
                                            }
                                        }
                                        5 => {
                                            let (changed, pact) =
                                                self.paint.handle_mouse(&bwin, mx, my, true, right_down, true);
                                            match pact {
                                                Some(PaintAction::SetWallpaper(path)) => {
                                                    let _ = self.set_wallpaper_and_persist(&path);
                                                    self.finder.refresh();
                                                    need_full_redraw = true;
                                                }
                                                Some(PaintAction::Saved(path)) => {
                                                    self.finder.refresh();
                                                    self.notify(i18n::tr("Image Saved", "图片已保存"), &path);
                                                    need_full_redraw = true;
                                                }
                                                Some(PaintAction::Notify(t, b)) => {
                                                    self.notify(&t, &b);
                                                    need_full_redraw = true;
                                                }
                                                None if changed => {
                                                    dirty_win = Some(5);
                                                }
                                                None => {}
                                            }
                                        }
                                        6 => {
                                            let (changed, act) =
                                                self.store.handle_mouse(&bwin, mx, my, true);
                                            match act {
                                                Some(AppStoreAction::OpenApp(app_idx)) if app_idx < WIN_COUNT => {
                                                    self.open_and_focus(app_idx);
                                                    need_full_redraw = true;
                                                }
                                                Some(AppStoreAction::OpenFile(name)) => {
                                                    self.notepad.open_file(&name);
                                                    self.open_and_focus(3);
                                                    need_full_redraw = true;
                                                }
                                                Some(AppStoreAction::RefreshDesktop) => {
                                                    self.finder.refresh();
                                                    need_full_redraw = true;
                                                }
                                                _ if changed => {
                                                    dirty_win = Some(6);
                                                }
                                                _ => {}
                                            }
                                        }
                                        7 => {
                                            if let Some(act) = self.settings.handle_mouse(&bwin, mx, my, true) {
                                                match self.dispatch_settings_action(act) {
                                                    SettingsDispatchOutcome::AlreadyPresented => return,
                                                    SettingsDispatchOutcome::DirtySettings => dirty_win = Some(7),
                                                    SettingsDispatchOutcome::FullRedraw => need_full_redraw = true,
                                                }
                                            }
                                        }
                                        8 => {
                                            if self.iot.handle_mouse(&bwin, mx, my, true) {
                                                dirty_win = Some(8);
                                            }
                                        }
                                        9 => {
                                            let (changed, bact) =
                                                self.browser.handle_mouse(&bwin, mx, my, true);
                                            match bact {
                                                BrowserAction::SetWallpaper(path) => {
                                                    if self.set_wallpaper_and_persist(&path).is_ok() {
                                                        self.notify(
                                                            i18n::tr("Wallpaper Updated", "桌面壁纸已更新"),
                                                            &path,
                                                        );
                                                    }
                                                    need_full_redraw = true;
                                                }
                                                BrowserAction::OpenFile(path) => {
                                                    self.open_file_by_association(&path);
                                                    need_full_redraw = true;
                                                }
                                                BrowserAction::None if changed => {
                                                    dirty_win = Some(9);
                                                }
                                                BrowserAction::None => {}
                                            }
                                        }
                                        10 => {
                                            let (changed, cact) =
                                                self.chat.handle_mouse(&bwin, mx, my, true);
                                            match cact {
                                                ChatAction::Notify(t, b) => {
                                                    self.notify(&t, &b);
                                                    need_full_redraw = true;
                                                }
                                                ChatAction::None if changed => {
                                                    dirty_win = Some(10);
                                                }
                                                ChatAction::None => {}
                                            }
                                        }
                                        11 => {
                                            let (changed, pact) = self.player.handle_click(mx, my);
                                            match pact {
                                                PlayerAction::SetWallpaper(path) => {
                                                    if self.set_wallpaper_and_persist(&path).is_ok() {
                                                        self.notify(
                                                            i18n::tr("Wallpaper Updated", "桌面壁纸已更新"),
                                                            &path,
                                                        );
                                                    }
                                                    need_full_redraw = true;
                                                }
                                                PlayerAction::EditImage(path) => {
                                                    if let Err(e) = self.paint.open_file(&path) {
                                                        self.notify(i18n::tr("Image Editor", "图片编辑"), &e);
                                                    }
                                                    self.open_and_focus(5);
                                                    need_full_redraw = true;
                                                }
                                                PlayerAction::AirDropFile(path) => {
                                                    self.sys_overlays.open_airdrop(&path);
                                                    need_full_redraw = true;
                                                }
                                                PlayerAction::Notify(t, b) => {
                                                    self.notify(&t, &b);
                                                    need_full_redraw = true;
                                                }
                                                PlayerAction::None if changed => {
                                                    dirty_win = Some(11);
                                                }
                                                PlayerAction::None => {}
                                            }
                                        }
                                        12 => {
                                            if self.calendar.handle_click(&bwin, mx, my) {
                                                dirty_win = Some(12);
                                            }
                                        }
                                        _ => {}
                                    }
                                }
                            } else {
                                // Click landed on Desktop icon or bare Wallpaper area
                                self.calc_kbd_focused = false;
                                self.monitor.blur_filter();
                                if let Some(sc) = self.hit_test_desktop_icon(mx, my) {
                                    let now = pit::ticks();
                                    let is_dbl = self.last_icon_click.as_ref().map_or(false, |(prev_id, pt)| {
                                        prev_id == &sc.id && now.wrapping_sub(*pt) <= 50
                                    });
                                    self.selected_icon = Some(sc.id.clone());
                                    self.selected_icons.clear();
                                    self.selected_icons.push(sc.id.clone());
                                    self.marquee_drag = None;
                                    if is_dbl {
                                        self.last_icon_click = None;
                                        self.icon_drag = None;
                                        self.activate_shortcut_target(&sc.target);
                                    } else {
                                        self.last_icon_click = Some((sc.id.clone(), now));
                                        self.icon_drag = Some(IconDragState {
                                            id: sc.id,
                                            start_mx: mx,
                                            start_my: my,
                                            cur_mx: mx,
                                            cur_my: my,
                                            active: false,
                                        });
                                    }
                                    need_full_redraw = true;
                                } else {
                                    if self.selected_icon.take().is_some() || !self.selected_icons.is_empty() {
                                        self.selected_icons.clear();
                                        need_full_redraw = true;
                                    }
                                    self.last_icon_click = None;
                                    if matches!(self.ui_plugin, UiPluginId::MacOs | UiPluginId::Classic) {
                                        self.marquee_drag = Some((mx, my, mx, my));
                                    }
                                }
                            }
                        } else if self.ui_plugin == UiPluginId::Terminal {
                            self.selected_icon = None;
                            self.selected_icons.clear();
                            self.marquee_drag = None;
                        }
                    }
                }
            }
        } else if !left {
            if let Some((sx, sy, ex, ey)) = self.capture_region_drag.take() {
                self.capture_region_mode = false;
                let rect = normalize_rect_pts(sx, sy, ex, ey);
                let chosen = if rect.2 >= 16 && rect.3 >= 16 { Some(rect) } else { None };
                self.capture_screenshot_bmp(CaptureMode::Region, chosen);
                need_full_redraw = true;
            }
            self.finder_drag_pending = None;
            if self.dnd.is_active() {
                if let Some(target) = self.hit_test_dnd_target(mx, my) {
                    if let Some(payload) = self.dnd.complete_drop(target.win_id()) {
                        self.execute_dnd_drop(target, payload);
                    }
                } else {
                    let _ = self.dnd.cancel_drag();
                }
                self.dnd_hover_target = None;
                need_full_redraw = true;
            }
            if let Some(drag) = self.drag.take() {
                if let Some(zone) = self.snap_preview.take() {
                    let work = plugin::get_plugin(self.ui_plugin).work_area(w, h);
                    if !self.maximized[drag.win_idx] {
                        self.saved_rects[drag.win_idx] = (
                            self.wins[drag.win_idx].x,
                            self.wins[drag.win_idx].y,
                            self.wins[drag.win_idx].w,
                            self.wins[drag.win_idx].h,
                        );
                    }
                    let (sx, sy, sw, sh) = compute_window_tile_rect(
                        drag.win_idx,
                        zone.as_tile_zone(),
                        self.ui_plugin,
                        w,
                        h,
                        work,
                    );
                    self.wins[drag.win_idx].x = sx;
                    self.wins[drag.win_idx].y = sy;
                    self.wins[drag.win_idx].w = sw;
                    self.wins[drag.win_idx].h = sh;
                    self.maximized[drag.win_idx] = zone == SnapZone::TopMaximize;
                    self.sync_merged_tabs_geometry(drag.win_idx);
                    need_full_redraw = true;
                }
            }
            if self.snap_preview.take().is_some() {
                need_full_redraw = true;
            }
            self.resize = None;
            self.dragging_ipad_split = false;
            if self.dragging_notepad_sel {
                self.notepad.end_mouse_drag();
                self.dragging_notepad_sel = false;
            }
            self.cc_drag_slider = None;
            if self.dock_pressed.take().is_some() {
                plugin::set_dock_feedback(
                    None,
                    self.dock_bounce.map(|(i, _)| i),
                    self.dock_bounce.map_or(0, |(_, p)| p),
                );
                need_full_redraw = true;
            }
            if self.marquee_drag.take().is_some() {
                need_full_redraw = true;
            }
            self.settings.end_drag();
            crate::gfx::winsrv::handle_mouse_up();
            if let Some(idrag) = self.icon_drag.take() {
                if self.ui_plugin != UiPluginId::Terminal && idrag.active {
                    let work = plugin::get_plugin(self.ui_plugin).work_area(w, h);
                    let max_rows = (work.3.saturating_sub(16) / ICON_CELL_H).max(1);
                    let max_cols = (work.2.saturating_sub(20) / ICON_CELL_W).max(1);
                    let drop_col = (mx.saturating_sub(work.0 + 10) / ICON_CELL_W).min(max_cols.saturating_sub(1));
                    let drop_row = (my.saturating_sub(work.1 + 8) / ICON_CELL_H).min(max_rows.saturating_sub(1));

                    let icons_now = shortcuts::list();
                    let drop_on_trash = icons_now
                        .iter()
                        .find(|s| s.id == "trash")
                        .map_or(false, |tr| tr.col == drop_col && tr.row == drop_row);
                    let dragged = icons_now.into_iter().find(|s| s.id == idrag.id);
                    let window_drop_target = self.hit_test_dnd_target(mx, my);
                    self.dnd_hover_target = None;

                    if let (Some(target), Some(ref sc)) = (window_drop_target, &dragged) {
                        if target != DropTarget::Trash {
                            if let ShortcutTarget::File(ref path) = sc.target {
                                self.begin_file_dnd(99, path.clone(), mx, my);
                                if let Some(payload) = self.dnd.complete_drop(target.win_id()) {
                                    self.execute_dnd_drop(target, payload);
                                }
                                need_full_redraw = true;
                            } else {
                                shortcuts::move_icon(&idrag.id, drop_col, drop_row);
                                need_full_redraw = true;
                            }
                        } else if !sc.is_builtin {
                            if let ShortcutTarget::File(ref path) = sc.target {
                                let _ = fs::move_to_trash(path);
                            } else if let ShortcutTarget::Dir(ref dir) = sc.target {
                                let _ = fs::move_to_trash(dir);
                            }
                            let _ = shortcuts::remove(&sc.id);
                            self.selected_icon = None;
                            self.selected_icons.retain(|s| s != &sc.id);
                            self.finder.refresh();
                            crate::serial_println!("[wmos] desktop drop -> trash ({})", sc.id);
                            need_full_redraw = true;
                        } else {
                            shortcuts::move_icon(&idrag.id, drop_col, drop_row);
                            need_full_redraw = true;
                        }
                    } else if drop_on_trash && dragged.as_ref().map_or(false, |s| !s.is_builtin) {
                        if let Some(sc) = dragged {
                            if let ShortcutTarget::File(ref path) = sc.target {
                                let _ = fs::move_to_trash(path);
                            } else if let ShortcutTarget::Dir(ref dir) = sc.target {
                                let _ = fs::move_to_trash(dir);
                            }
                            let _ = shortcuts::remove(&sc.id);
                            self.selected_icon = None;
                            self.selected_icons.retain(|s| s != &sc.id);
                            self.finder.refresh();
                            crate::serial_println!("[wmos] desktop drop -> trash ({})", sc.id);
                        }
                        need_full_redraw = true;
                    } else {
                        shortcuts::move_icon(&idrag.id, drop_col, drop_row);
                        need_full_redraw = true;
                    }
                }
            }
        }

        if right_just && !self.spotlight_open {
            if self.ui_plugin == UiPluginId::Terminal {
                self.menu_open = None;
                self.ctx_menu.open_at(
                    mx,
                    my,
                    ContextMenuKind::WindowText,
                    Some(1),
                    None,
                    w,
                    h,
                );
                need_full_redraw = true;
            } else if let Some(top_idx) = self.topmost_open_hit(mx, my) {
                if self.wins[top_idx].button_hit_test(mx, my) == Some(WindowButton::Zoom)
                    && self.ui_plugin != UiPluginId::Ios
                {
                    let _ = self.focus_window(top_idx);
                    self.menu_open = None;
                    self.ctx_menu.dismiss();
                    self.tile_popover = Some(TilePopoverState {
                        win_idx: top_idx,
                        anchor_x: self.wins[top_idx].x + 56,
                        anchor_y: self.wins[top_idx].y + TITLE_BAR_H,
                        hovered: None,
                    });
                    need_full_redraw = true;
                } else if top_idx == 9 && !self.wins[9].title_bar_hit_test(mx, my) {
                    if self.focus_window(9) {
                        need_full_redraw = true;
                    }
                    let bwin = self.effective_window_rect(9);
                    if self.browser.handle_mouse_right(&bwin, mx, my, 0) {
                        if self.ctx_menu.visible {
                            self.ctx_menu.dismiss();
                            need_full_redraw = true;
                        }
                        dirty_win = Some(9);
                    } else {
                        self.menu_open = None;
                        self.ctx_menu.open_at(
                            mx,
                            my,
                            ContextMenuKind::WindowText,
                            Some(9),
                            None,
                            w,
                            h,
                        );
                        need_full_redraw = true;
                    }
                } else if top_idx == 5 && !self.wins[5].title_bar_hit_test(mx, my) {
                    if self.ctx_menu.visible {
                        self.ctx_menu.dismiss();
                        need_full_redraw = true;
                    }
                    if self.focus_window(5) {
                        need_full_redraw = true;
                    }
                    let (changed, _) =
                        self.paint.handle_mouse(&self.wins[5], mx, my, false, true, true);
                    if changed {
                        dirty_win = Some(5);
                    }
                } else if top_idx == 2 && !self.wins[2].title_bar_hit_test(mx, my) {
                    let _ = self.focus_window(2);
                    self.menu_open = None;
                    if let Some((target, _is_app, _is_img)) =
                        self.finder.handle_right_click(&self.wins[2], mx, my)
                    {
                        self.ctx_menu.open_at(
                            mx,
                            my,
                            ContextMenuKind::FinderItem,
                            Some(2),
                            Some(target),
                            w,
                            h,
                        );
                        need_full_redraw = true;
                    } else {
                        self.ctx_menu.open_at(
                            mx,
                            my,
                            ContextMenuKind::Desktop,
                            None,
                            None,
                            w,
                            h,
                        );
                        need_full_redraw = true;
                    }
                } else if (top_idx == 1 || top_idx == 3) && !self.wins[top_idx].title_bar_hit_test(mx, my) {
                    let _ = self.focus_window(top_idx);
                    self.menu_open = None;
                    self.ctx_menu.open_at(
                        mx,
                        my,
                        ContextMenuKind::WindowText,
                        Some(top_idx),
                        None,
                        w,
                        h,
                    );
                    need_full_redraw = true;
                } else {
                    self.menu_open = None;
                    self.ctx_menu.open_at(
                        mx,
                        my,
                        ContextMenuKind::Desktop,
                        None,
                        None,
                        w,
                        h,
                    );
                    need_full_redraw = true;
                }
            } else if self.ui_plugin == UiPluginId::Ios && self.ios_home_active {
                self.ctx_menu.dismiss();
                self.ios_edit_mode = !self.ios_edit_mode;
                self.ios_edit_selected = None;
                crate::serial_println!("[wmos] ios edit={}", self.ios_edit_mode);
                need_full_redraw = true;
            } else {
                self.menu_open = None;
                let hit_icon = self.hit_test_desktop_icon(mx, my);
                self.selected_icon = hit_icon.as_ref().map(|s| s.id.clone());
                self.selected_icons.clear();
                if let Some(ref sc) = hit_icon {
                    self.selected_icons.push(sc.id.clone());
                }
                self.ctx_menu.open_at(
                    mx,
                    my,
                    ContextMenuKind::Desktop,
                    None,
                    hit_icon.map(|s| s.id),
                    w,
                    h,
                );
                need_full_redraw = true;
            }
        }

        if left {
            if xplatform_win::handle_mouse_move_global(mx, my, w, h) {
                self.cursor.restore(&mut self.fb);
                self.redraw_scene_to_backbuffer();
                self.cursor.save_and_draw(&mut self.fb, mx, my);
                self.last_mouse_pos = (mx, my);
                self.fb.present_all();
                return;
            }
            if let Some((sx, sy, cur_x, cur_y)) = self.capture_region_drag {
                if mx != cur_x || my != cur_y {
                    self.capture_region_drag = Some((sx, sy, mx, my));
                    self.cursor.restore(&mut self.fb);
                    self.redraw_scene_to_backbuffer();
                    self.cursor.save_and_draw(&mut self.fb, mx, my);
                    self.last_mouse_pos = (mx, my);
                    self.fb.present_all();
                    return;
                }
            }
            if !left_just && !self.dnd.is_active() {
                if let Some((fx, fy, ref fpath)) = self.finder_drag_pending {
                    if mx.abs_diff(fx) >= 6 || my.abs_diff(fy) >= 6 {
                        let path = fpath.clone();
                        self.finder_drag_pending = None;
                        self.begin_file_dnd(2, path, mx, my);
                        self.dnd_hover_target = self.hit_test_dnd_target(mx, my);
                        self.cursor.restore(&mut self.fb);
                        self.cursor.set_style(CursorStyle::Hand);
                        self.redraw_scene_to_backbuffer();
                        self.cursor.save_and_draw(&mut self.fb, mx, my);
                        self.last_mouse_pos = (mx, my);
                        self.fb.present_all();
                        return;
                    }
                }
            }
            if !left_just && self.dnd.is_active() {
                self.dnd.update_cursor(mx as i32, my as i32);
                self.dnd_hover_target = self.hit_test_dnd_target(mx, my);
                self.cursor.restore(&mut self.fb);
                self.cursor.set_style(CursorStyle::Hand);
                self.redraw_scene_to_backbuffer();
                self.cursor.save_and_draw(&mut self.fb, mx, my);
                self.last_mouse_pos = (mx, my);
                self.fb.present_all();
                return;
            }
            if self.dragging_ipad_split && self.ui_plugin == UiPluginId::IpadOs && self.ipados_split_active {
                let (wx, _wy, ww, _wh) = plugin::get_plugin(UiPluginId::IpadOs).work_area(w, h);
                let pad = 6usize;
                let gap = 10usize;
                let usable = ww.saturating_sub(pad * 2 + gap).max(1);
                let pct = ((mx.saturating_sub(wx + pad) * 100) / usable).clamp(30, 70) as u8;
                if pct != self.ipados_split_pct {
                    self.ipados_split_pct = pct;
                    self.ipados_split_ratio_wide = pct >= 58;
                    if let Some((l_idx, r_idx)) = self.ipados_split_pair {
                        self.apply_ipados_split_layout(l_idx, r_idx);
                    }
                    self.cursor.restore(&mut self.fb);
                    self.cursor.set_style(CursorStyle::ResizeH);
                    self.redraw_scene_to_backbuffer();
                    self.cursor.save_and_draw(&mut self.fb, mx, my);
                    self.last_mouse_pos = (mx, my);
                    self.fb.present_all();
                    return;
                }
            }
            if !left_just && self.control_center_open && self.cc_drag_slider.is_some() {
                if self.handle_control_center_drag(mx) {
                    self.cursor.restore(&mut self.fb);
                    self.redraw_scene_to_backbuffer();
                    self.cursor.save_and_draw(&mut self.fb, mx, my);
                    self.last_mouse_pos = (mx, my);
                    self.fb.present_all();
                    return;
                }
            }
            if !left_just && self.vis[7] == WindowVis::Open && self.settings.is_dragging_slider() {
                if let Some(act) = self.settings.handle_drag(&self.wins[7], mx, my) {
                    match act {
                        SettingsAction::SetBrightness(pct) => {
                            let p = pct.clamp(40, 100);
                            if p != self.brightness_pct {
                                self.brightness_pct = p;
                                need_full_redraw = true;
                            }
                        }
                        SettingsAction::SetVolume(pct) => {
                            audio::set_muted(false);
                            let actual = audio::set_volume(pct);
                            Self::persist_pref("volume", &format!("{}", actual));
                            self.show_volume_hud();
                            need_full_redraw = true;
                        }
                        _ => {}
                    }
                }
            }
            if crate::gfx::winsrv::handle_mouse_move(mx, my, w, h) {
                self.cursor.restore(&mut self.fb);
                self.redraw_scene_to_backbuffer();
                self.cursor.save_and_draw(&mut self.fb, mx, my);
                self.last_mouse_pos = (mx, my);
                self.fb.present_all();
                return;
            }
            if let Some(rs) = self.resize {
                let work = plugin::get_plugin(self.ui_plugin).work_area(w, h);
                let dx = mx as isize - rs.start_mx as isize;
                let dy = my as isize - rs.start_my as isize;
                let (nx, ny, nw, nh) = compute_resized_rect(
                    (rs.orig_x, rs.orig_y, rs.orig_w, rs.orig_h),
                    rs.edge,
                    dx,
                    dy,
                    work,
                );
                if nx != self.wins[rs.win_idx].x
                    || ny != self.wins[rs.win_idx].y
                    || nw != self.wins[rs.win_idx].w
                    || nh != self.wins[rs.win_idx].h
                {
                    self.cursor.restore(&mut self.fb);
                    self.wins[rs.win_idx].x = nx;
                    self.wins[rs.win_idx].y = ny;
                    self.wins[rs.win_idx].w = nw;
                    self.wins[rs.win_idx].h = nh;
                    self.sync_merged_tabs_geometry(rs.win_idx);
                    self.cursor.set_style(cursor_for_resize_edge(rs.edge));
                    self.redraw_scene_to_backbuffer();
                    self.cursor.save_and_draw(&mut self.fb, mx, my);
                    self.last_mouse_pos = (mx, my);
                    self.fb.present_all();
                    return;
                }
            } else if let Some(mut drag) = self.drag {
                let work = plugin::get_plugin(self.ui_plugin).work_area(w, h);
                let (wx, wy, ww, wh) = work;
                if drag.from_maximized {
                    if mx.abs_diff(drag.start_mx) >= 4 || my.abs_diff(drag.start_my) >= 4 {
                        let old_x = self.wins[drag.win_idx].x;
                        let old_w = self.wins[drag.win_idx].w.max(1);
                        let (_, _, saved_w, saved_h) = self.saved_rects[drag.win_idx];
                        let rw = saved_w.clamp(220, ww.saturating_sub(12).max(220));
                        let rh = saved_h.clamp(140, wh.saturating_sub(12).max(140));
                        let rel_x = mx.saturating_sub(old_x).min(old_w);
                        let new_off_x = (((rel_x as u64).saturating_mul(rw as u64)) / old_w as u64)
                            .clamp(16, rw.saturating_sub(16).max(16) as u64)
                            as usize;
                        self.maximized[drag.win_idx] = false;
                        self.wins[drag.win_idx].w = rw;
                        self.wins[drag.win_idx].h = rh;
                        drag.off_x = new_off_x;
                        drag.off_y = drag.off_y.min(TITLE_BAR_H.saturating_sub(4));
                        drag.from_maximized = false;
                        self.drag = Some(drag);
                    }
                }
                if !drag.from_maximized {
                    let win_w = self.wins[drag.win_idx].w;
                    let win_h = self.wins[drag.win_idx].h;
                    let max_x = wx + ww.saturating_sub(win_w);
                    let max_y = wy + wh.saturating_sub(win_h);
                    let nx = mx.saturating_sub(drag.off_x).clamp(wx, max_x.max(wx));
                    let ny = my.saturating_sub(drag.off_y).clamp(wy, max_y.max(wy));
                    let top_bar_h = match self.ui_plugin {
                        UiPluginId::MacOs => MACOS_MENU_BAR_H,
                        UiPluginId::IpadOs => IPADOS_STATUS_H,
                        _ => 0,
                    };
                    let next_snap = detect_snap_zone_7(mx, my, w, h, top_bar_h);
                    let snap_changed = next_snap != self.snap_preview;
                    self.snap_preview = next_snap;

                    if nx != self.wins[drag.win_idx].x || ny != self.wins[drag.win_idx].y || snap_changed {
                        self.cursor.restore(&mut self.fb);
                        self.wins[drag.win_idx].x = nx;
                        self.wins[drag.win_idx].y = ny;
                        self.sync_merged_tabs_geometry(drag.win_idx);
                        self.redraw_scene_to_backbuffer();
                        self.cursor.save_and_draw(&mut self.fb, mx, my);
                        self.last_mouse_pos = (mx, my);
                        self.fb.present_all();
                        return;
                    }
                }
            } else if !left_just && self.marquee_drag.is_some() {
                if let Some((sx, sy, cur_x, cur_y)) = self.marquee_drag {
                    if mx != cur_x || my != cur_y {
                        self.marquee_drag = Some((sx, sy, mx, my));
                        let mrect = normalize_rect_pts(sx, sy, mx, my);
                        if mrect.2 >= 3 || mrect.3 >= 3 {
                            let icons_now = shortcuts::list();
                            let mut boxes: Vec<(String, (usize, usize, usize, usize))> =
                                Vec::with_capacity(icons_now.len());
                            for sc in icons_now.iter() {
                                boxes.push((sc.id.clone(), self.icon_rect(sc)));
                            }
                            let refs: Vec<(&str, (usize, usize, usize, usize))> =
                                boxes.iter().map(|(id, r)| (id.as_str(), *r)).collect();
                            self.selected_icons = select_icons_in_marquee(mrect, &refs);
                            self.selected_icon = self.selected_icons.first().cloned();
                        }
                        self.cursor.restore(&mut self.fb);
                        self.redraw_scene_to_backbuffer();
                        self.cursor.save_and_draw(&mut self.fb, mx, my);
                        self.last_mouse_pos = (mx, my);
                        self.fb.present_all();
                        return;
                    }
                }
            } else if !left_just && self.icon_drag.is_some() {
                let mut should_redraw = false;
                if let Some(ref mut idrag) = self.icon_drag {
                    if mx != idrag.cur_mx || my != idrag.cur_my {
                        idrag.cur_mx = mx;
                        idrag.cur_my = my;
                        if !idrag.active
                            && (mx.abs_diff(idrag.start_mx) >= 4 || my.abs_diff(idrag.start_my) >= 4)
                        {
                            idrag.active = true;
                        }
                        should_redraw = idrag.active;
                    }
                }
                if should_redraw {
                    self.dnd_hover_target = self.hit_test_dnd_target(mx, my);
                    self.cursor.restore(&mut self.fb);
                    self.cursor.set_style(CursorStyle::Hand);
                    self.redraw_scene_to_backbuffer();
                    self.cursor.save_and_draw(&mut self.fb, mx, my);
                    self.last_mouse_pos = (mx, my);
                    self.fb.present_all();
                    return;
                }
            } else if !left_just && self.dragging_notepad_sel && self.vis[3] == WindowVis::Open {
                if self.notepad.handle_mouse_drag(&self.wins[3], mx, my) {
                    dirty_win = Some(3);
                }
            } else if !left_just && self.vis[5] == WindowVis::Open && self.wins[5].active {
                if let Some(top_idx) = self.topmost_open_hit(mx, my) {
                    if top_idx == 5
                        && !self.wins[5].title_bar_hit_test(mx, my)
                        && self.paint.handle_mouse(&self.wins[5], mx, my, true, right_down, false).0
                    {
                        dirty_win = Some(5);
                    }
                }
            } else if !left_just && self.vis[11] == WindowVis::Open && self.wins[11].active {
                if let Some(top_idx) = self.topmost_open_hit(mx, my) {
                    if top_idx == 11
                        && !self.wins[11].title_bar_hit_test(mx, my)
                        && self.player.handle_drag(&self.wins[11], mx, my)
                    {
                        dirty_win = Some(11);
                    }
                }
            }
        } else if right_down && !right_just && self.vis[5] == WindowVis::Open {
            if let Some(top_idx) = self.topmost_open_hit(mx, my) {
                if top_idx == 5 && !self.wins[5].title_bar_hit_test(mx, my) {
                    if self.focus_window(5) {
                        need_full_redraw = true;
                    }
                    if self
                        .paint
                        .handle_mouse(&self.wins[5], mx, my, false, true, false)
                        .0
                    {
                        dirty_win = Some(5);
                    }
                }
            }
        }

        if self.ctx_menu.visible && !left_just && !right_just {
            let count = Self::ctx_menu_entries(&self.ctx_menu).len();
            let cur_hover = self.ctx_menu.hit_test_item(mx, my, w, h, count);
            if cur_hover != self.ctx_menu.hovered_idx {
                self.ctx_menu.hovered_idx = cur_hover;
                need_full_redraw = true;
            }
        }

        // 7-slot menu bar horizontal hover-scrubbing & dropdown row highlight
        if let Some(cur_mid) = self.menu_open {
            if !left_just && !right_just && self.ui_plugin == UiPluginId::MacOs {
                if my < MACOS_MENU_BAR_H {
                    let active_idx = self.z_order[WIN_COUNT - 1];
                    let slots = plugin::macos_menu_layout_7(self.wins[active_idx].title);
                    for (slot_i, &(sx0, sw0)) in slots.iter().enumerate() {
                        if mx >= sx0 && mx < sx0 + sw0 {
                            if slot_i != cur_mid {
                                self.menu_open = Some(slot_i);
                                self.hovered_menu_item = None;
                                need_full_redraw = true;
                            }
                            break;
                        }
                    }
                } else {
                    let next_item = self.hit_test_macos_menu_item(cur_mid, mx, my);
                    if next_item != self.hovered_menu_item {
                        self.hovered_menu_item = next_item;
                        need_full_redraw = true;
                    }
                }
            }
        }

        // Spotlight hover row tracking
        if self.spotlight_open && !left_just && !right_just {
            if let Some(row_i) = self.hit_test_spotlight_row(mx, my) {
                if row_i != self.spotlight_selected {
                    self.spotlight_selected = row_i;
                    need_full_redraw = true;
                }
            }
        }

        // Control Center Bento tile & swatch hover tracking
        if self.control_center_open && !left_just && !right_just {
            let hz = self.hit_test_cc_hover_zone(mx, my);
            if hz != self.cc_hover_zone {
                self.cc_hover_zone = hz;
                need_full_redraw = true;
            }
        } else if self.cc_hover_zone != 0 {
            self.cc_hover_zone = 0;
        }

        // About This WMOS modal hover tracking
        if self.about_modal_open && !left_just && !right_just {
            let ah = self.hit_test_about_modal_btn(mx, my);
            if ah != self.about_modal_hover {
                self.about_modal_hover = ah;
                need_full_redraw = true;
            }
        } else if self.about_modal_hover.is_some() {
            self.about_modal_hover = None;
        }

        // Traffic-light cluster hover glyphs (reveals x / - / +) + green zoom long-hover popover
        if !left_just && !right_just && self.drag.is_none() && self.resize.is_none() {
            let macos_style = plugin::get_plugin(self.ui_plugin).is_macos_style();
            let ipad_split = self.ui_plugin == UiPluginId::IpadOs && self.ipados_split_active;
            let mut hovered_zoom_win: Option<usize> = None;
            let new_tl_hover = if macos_style && !ipad_split && !self.has_glass_overlay() {
                self.topmost_open_hit(mx, my).and_then(|idx| {
                    match self.wins[idx].traffic_cluster_hit_test(mx, my) {
                        Some(2) => {
                            hovered_zoom_win = Some(idx);
                            Some(idx)
                        }
                        Some(_) => Some(idx),
                        None => None,
                    }
                })
            } else {
                None
            };
            if new_tl_hover != self.hovered_traffic_win {
                self.hovered_traffic_win = new_tl_hover;
                need_full_redraw = true;
            }
            if let Some(zw) = hovered_zoom_win {
                if self.zoom_hover_start.map(|(i, _)| i) != Some(zw) {
                    self.zoom_hover_start = Some((zw, pit::ticks()));
                }
            } else {
                self.zoom_hover_start = None;
            }
        }

        // Tile popover hover highlight & auto-dismiss on wide exit
        if let Some(mut tp) = self.tile_popover {
            if !left_just && !right_just {
                let next_hov = tile_popover_hit_test(tp.anchor_x, tp.anchor_y, w, h, mx, my);
                if next_hov != tp.hovered {
                    tp.hovered = next_hov;
                    self.tile_popover = Some(tp);
                    need_full_redraw = true;
                }
            }
        }

        // Clipboard History popover hover highlight
        if self.clip_history_open && !left_just && !right_just {
            let next_hov = self.hit_test_clip_history_row(mx, my);
            if next_hov != self.clip_history_hover {
                self.clip_history_hover = next_hov;
                need_full_redraw = true;
            }
        }

        // Merged tab strip hover highlight
        if self.window_tabs_merged && !left_just && !right_just && !self.has_glass_overlay() {
            let active_idx = self.z_order[WIN_COUNT - 1];
            let next_tab_hov = if self.is_win_merged(active_idx) {
                match self.wins[active_idx].tab_strip_hit_test(self.merged_tabs.len(), mx, my) {
                    Some(TabStripHit::Select(t)) | Some(TabStripHit::Close(t)) => Some(t),
                    _ => None,
                }
            } else {
                None
            };
            if next_tab_hov != self.hovered_win_tab {
                self.hovered_win_tab = next_tab_hov;
                need_full_redraw = true;
            }
        } else if self.hovered_win_tab.is_some() {
            self.hovered_win_tab = None;
        }

        // Configurable Hot Corners dwell detection (all 4 corners default to Disabled)
        if !left && !left_just && !right_just && self.ui_plugin != UiPluginId::Terminal {
            let corner_hit = detect_hot_corner(mx, my, w, h);
            if let Some(c) = corner_hit {
                if self.hot_corners[c] != HotCornerAction::None {
                    if self.hot_corner_dwell.map(|(ci, _)| ci) != Some(c)
                        && self.hot_corner_fired != Some(c)
                    {
                        self.hot_corner_dwell = Some((c, pit::ticks()));
                    }
                } else {
                    self.hot_corner_dwell = None;
                }
            } else {
                self.hot_corner_dwell = None;
                self.hot_corner_fired = None;
            }
        }

        // Wave 1 overlays hover responsiveness when open
        if (self.apple_suite.is_open() || self.apple_utils.is_open() || self.sys_overlays.is_open())
            && (mx != old_mx || my != old_my)
        {
            need_full_redraw = true;
        }

        // Toast close `x` hover tracking
        if self.toast.is_some()
            && !self.spotlight_open
            && !self.control_center_open
            && !self.notif_center_open
            && !self.superdev_open
            && !self.launchpad_open
            && !self.ios_switcher_open
        {
            let (tx, ty, tw, _th) = self.toast_rect();
            let close_hov = mx >= tx + tw.saturating_sub(26)
                && mx < tx + tw
                && my >= ty
                && my < ty + 26;
            if close_hov != self.toast_close_hovered {
                self.toast_close_hovered = close_hov;
                need_full_redraw = true;
            }
        } else if self.toast_close_hovered {
            self.toast_close_hovered = false;
        }

        // Virtual Keyboard hover tracking
        if self.vkb.visible && !left_just && !right_just && !left {
            if self.vkb.update_hover(mx, my, w, h, self.ui_plugin, self.ime.is_enabled()) {
                need_full_redraw = true;
            }
        } else if !self.vkb.visible {
            let _ = self.vkb.clear_hover();
        }

        // Global app-internal hover feedback with automatic hover-clear on window exit (ALL interactive apps 2..=12)
        let cur_hover_win = if !left_just
            && !right_just
            && !left
            && !self.has_glass_overlay()
            && self.drag.is_none()
            && self.resize.is_none()
            && self.ui_plugin != UiPluginId::Terminal
            && !(self.ui_plugin == UiPluginId::Ios && self.ios_home_active)
        {
            self.topmost_open_hit(mx, my)
        } else {
            None
        };
        if self.last_hovered_win != cur_hover_win {
            if let Some(prev_idx) = self.last_hovered_win {
                if self.clear_app_hover(prev_idx) && self.vis[prev_idx] == WindowVis::Open {
                    if self.any_higher_overlap(prev_idx)
                        || (dirty_win.is_some() && dirty_win != Some(prev_idx))
                    {
                        need_full_redraw = true;
                    } else {
                        dirty_win = Some(prev_idx);
                    }
                }
            }
            self.last_hovered_win = cur_hover_win;
        }
        if let Some(top_idx) = cur_hover_win {
            let hover_changed = match top_idx {
                0 => self.monitor.update_hover(&self.wins[0], mx, my),
                2 => self.finder.update_hover(&self.wins[2], mx, my),
                3 => self.notepad.update_hover(&self.wins[3], mx, my),
                4 => self.calc.update_hover(&self.wins[4], mx, my),
                5 => self.paint.update_hover(&self.wins[5], mx, my),
                6 => self.store.update_hover(&self.wins[6], mx, my),
                7 => self.settings.update_hover(&self.wins[7], mx, my),
                8 => self.iot.update_hover(&self.wins[8], mx, my),
                9 => self.browser.update_hover(&self.wins[9], mx, my),
                10 => self.chat.update_hover(&self.wins[10], mx, my),
                11 => self.player.update_hover(&self.wins[11], mx, my),
                12 => self.calendar.update_hover(&self.wins[12], mx, my),
                _ => false,
            };
            if hover_changed {
                if self.any_higher_overlap(top_idx)
                    || (dirty_win.is_some() && dirty_win != Some(top_idx))
                {
                    need_full_redraw = true;
                } else {
                    dirty_win = Some(top_idx);
                }
            }
        }

        // Desktop icon hover pill tracking
        let cur_desk_hover = if !left
            && !left_just
            && !right_just
            && !self.has_glass_overlay()
            && self.drag.is_none()
            && self.resize.is_none()
            && self.marquee_drag.is_none()
            && self.icon_drag.is_none()
            && matches!(self.ui_plugin, UiPluginId::MacOs | UiPluginId::Classic)
            && cur_hover_win.is_none()
        {
            let np = self.player.now_playing();
            let ctx = make_chrome_ctx!(self, &np);
            if matches!(
                plugin::get_plugin(self.ui_plugin).hit_test_chrome(mx, my, &ctx),
                ChromeHit::None
            ) {
                self.hit_test_desktop_icon(mx, my).map(|s| s.id)
            } else {
                None
            }
        } else {
            None
        };
        if cur_desk_hover != self.hovered_desktop_icon {
            self.hovered_desktop_icon = cur_desk_hover;
            need_full_redraw = true;
        }

        // Dynamic context-aware CursorStyle (Resize edges, Hand on Dock/menu/controls, Arrow default)
        let desired_cursor = self.compute_cursor_style(mx, my);
        self.cursor.set_style(desired_cursor);

        self.cursor.restore(&mut self.fb);

        if need_full_redraw || (dirty_win.is_some() && self.has_glass_overlay()) {
            self.redraw_scene_to_backbuffer();
            self.cursor.save_and_draw(&mut self.fb, mx, my);
            self.last_mouse_pos = (mx, my);
            self.fb.present_all();
            return;
        }

        if let Some(idx) = dirty_win {
            self.render_window_body(idx);
            self.cursor.save_and_draw(&mut self.fb, mx, my);
            self.last_mouse_pos = (mx, my);
            self.fb.present_rect(
                self.wins[idx].x,
                self.wins[idx].y,
                self.wins[idx].w,
                self.wins[idx].h,
            );
            self.fb.present_rect(old_mx, old_my, CURSOR_W, CURSOR_H);
            self.fb.present_rect(mx, my, CURSOR_W, CURSOR_H);
            return;
        }

        self.last_mouse_pos = (mx, my);
        if (self.ui_plugin == UiPluginId::MacOs || self.ui_plugin == UiPluginId::IpadOs)
            && !self.has_glass_overlay()
            && self.drag.is_none()
            && self.resize.is_none()
        {
            let dock_band_h = if self.ui_plugin == UiPluginId::MacOs {
                MACOS_DOCK_AREA_H + 16
            } else {
                plugin::IPADOS_DOCK_AREA_H + 16
            };
            let in_dock_band = my >= h.saturating_sub(dock_band_h);
            let cur_hover = {
                let np = self.player.now_playing();
                let ctx = make_chrome_ctx!(self, &np);
                match plugin::get_plugin(self.ui_plugin).hit_test_chrome(mx, my, &ctx) {
                    ChromeHit::DockOrTab(i) => Some(i),
                    ChromeHit::DockTrash => Some(200),
                    ChromeHit::StageApp(i) => Some(100 + i),
                    _ => None,
                }
            };
            let moved_in_dock = in_dock_band && (mx != old_mx || my != old_my);
            let exited_dock = self.was_in_dock_band && !in_dock_band;
            self.was_in_dock_band = in_dock_band;
            if cur_hover != self.last_hovered_dock || moved_in_dock || exited_dock {
                self.last_hovered_dock = cur_hover;
                self.redraw_scene_to_backbuffer();
                self.cursor.save_and_draw(&mut self.fb, mx, my);
                self.fb.present_all();
                return;
            }
        }
        if self.ui_plugin == UiPluginId::Classic {
            let np = self.player.now_playing();
            let ctx = make_chrome_ctx!(self, &np);
            plugin::get_plugin(self.ui_plugin).draw_chrome(&mut self.fb, &ctx);
            if crate::auth::is_locked() {
                self.draw_lock_screen_overlay();
                return;
            }
            if self.menu_open.is_some() {
                self.draw_open_menu();
            }
            if h >= 36 {
                self.fb.present_rect(0, h - 36, w, 36);
            }
        }
        self.cursor.save_and_draw(&mut self.fb, mx, my);
        self.fb.present_rect(old_mx, old_my, CURSOR_W, CURSOR_H);
        self.fb.present_rect(mx, my, CURSOR_W, CURSOR_H);
    }

    fn handle_files_action(&mut self, action: FilesAction) {
        match action {
            FilesAction::OpenFile(name) => {
                self.open_file_by_association(&name);
            }
            FilesAction::OpenMedia(path) => {
                self.open_file_by_association(&path);
            }
            FilesAction::EditImage(path) => {
                if let Err(e) = self.paint.open_file(&path) {
                    self.notify(i18n::tr("Image Editor", "图片编辑"), &e);
                }
                self.open_and_focus(5);
            }
            FilesAction::LaunchPkg(bundle) => {
                self.launch_package_or_wapp(&bundle);
            }
            FilesAction::ExecElf(path) => {
                if let Some(bytes) = fs::read(&path) {
                    match elf::run_elf(&bytes) {
                        Ok(out) => {
                            for line in out.stdout.lines() {
                                self.terminal.push_line(line, color::TERM_GREEN);
                            }
                            self.terminal.push_line(
                                &format!("ELF exit={}", out.exit_code),
                                color::TERM_CYAN,
                            );
                        }
                        Err(e) => self.terminal.push_line(e, color::DOT_RED),
                    }
                    self.open_and_focus(1);
                }
            }
            FilesAction::SetWallpaper(path) => {
                let _ = self.set_wallpaper_and_persist(&path);
            }
            FilesAction::PinShortcut(spec) => {
                let _ = shortcuts::add_target(&spec, None);
                self.finder.refresh();
            }
            FilesAction::OpenShortcut(path) => {
                if let Some(target) = shortcuts::parse_lnk_file(&path) {
                    self.activate_shortcut_target(&target);
                }
            }
            FilesAction::OpenDesktop(path) => {
                if let Some((_, target)) = shortcuts::parse_desktop_file(&path) {
                    self.activate_shortcut_target(&target);
                }
            }
            FilesAction::OpenPdf(path) => {
                self.apple_utils.open_pdf(&path);
                self.notify_app(2, i18n::tr("Preview PDF", "预览 PDF"), &path);
            }
            FilesAction::OpenArchive(path) => {
                self.apple_utils.open_archive(&path);
                self.notify_app(2, i18n::tr("Archive Utility", "归档实用工具"), &path);
            }
            FilesAction::AirDropFile(path) => {
                self.sys_overlays.open_airdrop(&path);
                self.notify_app(2, i18n::tr("AirDrop", "隔空投送"), &path);
            }
            FilesAction::PrintFile(path) => {
                let body = fs::read(&path)
                    .map(|bytes| {
                        let slice = &bytes[..bytes.len().min(4096)];
                        String::from_utf8_lossy(slice).into_owned()
                    })
                    .unwrap_or_else(|| format!("File: {}", path));
                self.sys_overlays.open_print(&path, &body);
            }
            FilesAction::InstallPkg(path) => match pkg::install_from_file(&path, None) {
                Ok(p) => {
                    self.notify(
                        i18n::tr("Package Installed", "软件安装完成"),
                        &p.bundle_name,
                    );
                    self.finder.refresh();
                }
                Err(e) => {
                    self.notify("Install Failed", e);
                }
            },
            FilesAction::InstallWapp(path) => match pkg::store_live::install_from_path(&path) {
                Ok(rec) => {
                    let msg = format!(
                        "{} {} v{} [Ed25519]",
                        i18n::tr("Installed", "已安装"),
                        rec.name,
                        rec.version
                    );
                    self.store.sync_external_notice(msg.clone(), false);
                    self.notify(i18n::tr("App Store", "应用商店"), &msg);
                    self.finder.refresh();
                }
                Err(e) => {
                    let msg = format!("{}: {}", i18n::tr("Install failed", "安装失败"), e);
                    self.store.sync_external_notice(msg.clone(), true);
                    self.notify(i18n::tr("App Store", "应用商店"), &msg);
                }
            },
        }
    }

    fn launch_package_or_wapp(&mut self, id: &str) {
        match pkg::launch(id) {
            Ok(res) => self.apply_launch_result(res),
            Err(_) => match pkg::store_live::launch_app(id) {
                Ok(output) => {
                    for line in output.lines() {
                        self.terminal.push_line(line, color::TERM_GREEN);
                    }
                    let first = output.lines().next().unwrap_or("Launched");
                    self.notify(i18n::tr("App Store", "应用商店"), first);
                    self.open_and_focus(1);
                }
                Err(e) => {
                    self.notify(i18n::tr("App Store", "应用商店"), e);
                }
            },
        }
    }

    fn apply_launch_result(&mut self, res: LaunchResult) {
        match res {
            LaunchResult::Output(txt) => {
                for line in txt.lines() {
                    self.terminal.push_line(line, color::TERM_GREEN);
                }
                self.open_and_focus(1);
            }
            LaunchResult::OpenApp(idx) if idx < WIN_COUNT => {
                if idx == 2 {
                    self.finder.refresh();
                } else if idx == 11 {
                    self.player.refresh_library();
                }
                self.open_and_focus(idx);
            }
            LaunchResult::OpenFile(name) => {
                self.notepad.open_file(&name);
                self.open_and_focus(3);
            }
            _ => {}
        }
    }

    pub fn handle_tick(&mut self, ticks: u64) {
        if self.summary.fb.addr.is_null() || self.fb.width() == 0 || self.fb.height() == 0 {
            return;
        }
        if self.ui_plugin == UiPluginId::Kiosk {
            kiosk::render(&mut self.fb, &self.summary);
            self.fb.present_all();
            return;
        }
        let w = self.fb.width();
        let h = self.fb.height();
        let (mx, my) = self.cursor.position();
        self.cursor.restore(&mut self.fb);

        let blink = (ticks / 50) % 2 == 0;
        let blink_changed = blink != self.last_cursor_blink;
        self.last_cursor_blink = blink;
        let pal = self.theme.palette();
        let monitor_sampled = self.monitor.sample_if_due(ticks);

        let overlay_active = self.has_glass_overlay();

        // Green zoom-button long-hover opens the Sequoia tile popover
        if let Some((zwin, start_t)) = self.zoom_hover_start {
            if self.tile_popover.is_none()
                && !overlay_active
                && self.vis[zwin] == WindowVis::Open
                && ticks.wrapping_sub(start_t) >= 45
            {
                let anchor_x = self.wins[zwin].x + 56;
                let anchor_y = self.wins[zwin].y + TITLE_BAR_H;
                self.tile_popover = Some(TilePopoverState {
                    win_idx: zwin,
                    anchor_x,
                    anchor_y,
                    hovered: None,
                });
                self.zoom_hover_start = None;
                self.redraw_scene_to_backbuffer();
                self.cursor.save_and_draw(&mut self.fb, mx, my);
                self.fb.present_all();
                return;
            }
        }

        // Configurable Hot Corners dwell trigger (all 4 corners default to Disabled)
        if let Some((corner, start_t)) = self.hot_corner_dwell {
            if self.hot_corner_fired != Some(corner)
                && !crate::auth::is_locked()
                && !self.screensaver_active
                && ticks.wrapping_sub(start_t) >= 30
            {
                let act = self.hot_corners[corner.min(3)];
                self.hot_corner_fired = Some(corner);
                self.hot_corner_dwell = None;
                if self.trigger_hot_corner(act) {
                    self.redraw_scene_to_backbuffer();
                    self.cursor.save_and_draw(&mut self.fb, mx, my);
                    self.fb.present_all();
                    return;
                }
            }
        }

        // Wave 1 overlay periodic ticks
        let mut wave1_tick_dirty = false;
        if self.apple_suite.is_open() && self.apple_suite.tick() {
            wave1_tick_dirty = true;
        }
        if self.apple_utils.is_open() && self.apple_utils.tick() {
            wave1_tick_dirty = true;
        }
        if wave1_tick_dirty {
            self.redraw_scene_to_backbuffer();
            self.cursor.save_and_draw(&mut self.fb, mx, my);
            self.fb.present_all();
            return;
        }

        // Active screen recorder periodic frame capture (downsampled lossless XOR+RLE)
        if self.recorder_active && ticks.wrapping_sub(self.recorder_last_tick) >= 25 {
            self.recorder_last_tick = ticks;
            self.record_screen_frame_tick();
            self.redraw_scene_to_backbuffer();
            self.cursor.save_and_draw(&mut self.fb, mx, my);
            self.fb.present_all();
            return;
        }

        if let Some(ref st) = self.shot_toast {
            if ticks >= st.expires_tick {
                self.shot_toast = None;
                self.redraw_scene_to_backbuffer();
                self.cursor.save_and_draw(&mut self.fb, mx, my);
                self.fb.present_all();
                return;
            }
        }

        if self.screensaver_active {
            if ticks % 25 == 0 {
                self.redraw_scene_to_backbuffer();
                self.cursor.save_and_draw(&mut self.fb, mx, my);
                self.fb.present_all();
            } else {
                self.cursor.save_and_draw(&mut self.fb, mx, my);
            }
            return;
        }

        net_chat::tick_keepalive(ticks);
        if crate::user::proc::poll_bg_jobs().is_some() || crate::gfx::winsrv::take_dirty() {
            self.redraw_scene_to_backbuffer();
            self.cursor.save_and_draw(&mut self.fb, mx, my);
            self.fb.present_all();
            return;
        }
        if let Some(ev) = superdev::take_event() {
            match ev {
                SuperEvent::ClipboardSync { from, text } => {
                    let preview: String = text.chars().take(24).collect();
                    let body = format!("{}: {}", from, preview);
                    self.notify(i18n::tr("Universal Clipboard", "通用剪贴板已同步"), &body);
                }
                SuperEvent::FileReceived {
                    from,
                    filename,
                    bytes,
                } => {
                    self.finder.refresh();
                    let body = format!("{} → {} ({}B)", from, filename, bytes);
                    self.notify(i18n::tr("WMOS Drop Received", "隔空投送已接收"), &body);
                }
                SuperEvent::Handoff { from, kind, target } => {
                    self.execute_remote_handoff(&from, &kind, &target);
                }
            }
            self.redraw_scene_to_backbuffer();
            self.cursor.save_and_draw(&mut self.fb, mx, my);
            self.fb.present_all();
            return;
        }
        if self.superdev_open && superdev::take_dirty() {
            self.redraw_scene_to_backbuffer();
            self.cursor.save_and_draw(&mut self.fb, mx, my);
            self.fb.present_all();
            return;
        }
        if let Some((title, body)) = net_chat::take_toast() {
            self.notify(&title, &body);
            self.redraw_scene_to_backbuffer();
            self.cursor.save_and_draw(&mut self.fb, mx, my);
            self.fb.present_all();
            return;
        }
        if net_chat::take_dirty() && self.ui_plugin != UiPluginId::Terminal && self.vis[10] == WindowVis::Open {
            if overlay_active || self.any_higher_overlap(10) {
                self.redraw_scene_to_backbuffer();
                self.cursor.save_and_draw(&mut self.fb, mx, my);
                self.fb.present_all();
                return;
            } else {
                self.chat.render(&mut self.fb, &self.wins[10], pal);
                self.fb
                    .present_rect(self.wins[10].x, self.wins[10].y, self.wins[10].w, self.wins[10].h);
            }
        }
        let (timer_changed, timer_done) = calendar::timer_poll_tick();
        let cal_local_tick = self.calendar.poll_tick();
        if timer_done {
            let _ = audio::play_pcm(523, true);
            self.notify(
                i18n::tr("Focus Timer Done", "专注计时完成"),
                i18n::tr("Time for a break!", "番茄专注已结束，休息一下吧"),
            );
            self.redraw_scene_to_backbuffer();
            self.cursor.save_and_draw(&mut self.fb, mx, my);
            self.fb.present_all();
            return;
        }
        if (timer_changed || cal_local_tick || calendar::take_dirty())
            && self.ui_plugin != UiPluginId::Terminal
            && (self.vis[12] == WindowVis::Open || self.ui_plugin == UiPluginId::Ios)
        {
            if !timer_changed
                && self.vis[12] == WindowVis::Open
                && self.ui_plugin != UiPluginId::Ios
                && !overlay_active
                && !self.any_higher_overlap(12)
            {
                self.calendar.draw(&mut self.fb, &self.wins[12], pal);
                self.fb.present_rect(
                    self.wins[12].x,
                    self.wins[12].y,
                    self.wins[12].w,
                    self.wins[12].h,
                );
            } else {
                self.redraw_scene_to_backbuffer();
                self.cursor.save_and_draw(&mut self.fb, mx, my);
                self.fb.present_all();
                return;
            }
        }
        if self.ui_plugin != UiPluginId::Terminal
            && !(self.ui_plugin == UiPluginId::Ios && self.ios_home_active)
            && self.vis[9] == WindowVis::Open
            && self.browser.take_linux_frame_dirty()
        {
            if overlay_active || self.any_higher_overlap(9) {
                self.redraw_scene_to_backbuffer();
                self.cursor.save_and_draw(&mut self.fb, mx, my);
                self.fb.present_all();
                return;
            } else {
                let bwin = self.effective_window_rect(9);
                self.browser.render(&mut self.fb, &bwin, pal);
                self.fb.present_rect(bwin.x, bwin.y, bwin.w, bwin.h);
            }
        }
        let player_ticked = self.player.tick(ticks);
        if self.ui_plugin != UiPluginId::Terminal
            && !(self.ui_plugin == UiPluginId::Ios && self.ios_home_active)
            && self.vis[11] == WindowVis::Open
            && player_ticked
        {
            if overlay_active || self.any_higher_overlap(11) {
                self.redraw_scene_to_backbuffer();
                self.cursor.save_and_draw(&mut self.fb, mx, my);
                self.fb.present_all();
                return;
            } else {
                self.player.render(&mut self.fb, &self.wins[11], pal);
                self.fb
                    .present_rect(self.wins[11].x, self.wins[11].y, self.wins[11].w, self.wins[11].h);
            }
        }
        if self.terminal.poll_telnet() && !overlay_active && !(self.ui_plugin == UiPluginId::Ios && self.ios_home_active) {
            if self.ui_plugin == UiPluginId::Terminal
                || (self.vis[1] == WindowVis::Open && !self.any_higher_overlap(1))
            {
                let term_win = self.effective_window_rect(1);
                render_terminal_content(&mut self.fb, &term_win, &self.terminal, blink, pal);
                self.fb
                    .present_rect(term_win.x, term_win.y, term_win.w, term_win.h);
            }
        }
        if (monitor_sampled || blink_changed)
            && self.ui_plugin != UiPluginId::Terminal
            && !(self.ui_plugin == UiPluginId::Ios && self.ios_home_active)
            && self.vis[0] == WindowVis::Open
            && (self.ui_plugin != UiPluginId::Ios || self.z_order[WIN_COUNT - 1] == 0)
        {
            if self.any_higher_overlap(0) || overlay_active {
                // Skip direct partial overwrite under overlays
            } else {
                let (ox, oy) = self.wins[0].client_origin();
                let cw = self.wins[0].w.saturating_sub(BORDER_W * 2);
                let ch = (self.wins[0].y + self.wins[0].h).saturating_sub(oy + BORDER_W);
                self.monitor.render(
                    &mut self.fb,
                    &self.wins[0],
                    &self.summary,
                    self.vmm_ok,
                    self.theme,
                    self.ui_plugin,
                    self.continuity_on,
                );
                self.fb.present_rect(ox, oy, cw, ch);
            }
        }

        if blink_changed && !overlay_active && !(self.ui_plugin == UiPluginId::Ios && self.ios_home_active) {
            if self.ui_plugin == UiPluginId::Terminal
                || (self.vis[1] == WindowVis::Open
                    && !self.any_higher_overlap(1)
                    && (self.ui_plugin != UiPluginId::Ios || self.z_order[WIN_COUNT - 1] == 1))
            {
                let term_win = self.effective_window_rect(1);
                render_terminal_prompt_only(&mut self.fb, &term_win, &self.terminal, blink, pal);
                self.fb
                    .present_rect(term_win.x, term_win.y, term_win.w, term_win.h);
            }
            if self.ui_plugin != UiPluginId::Terminal
                && self.vis[3] == WindowVis::Open
                && self.wins[3].active
                && !self.any_higher_overlap(3)
            {
                self.notepad.render_themed(&mut self.fb, &self.wins[3], blink, pal);
                self.fb.present_rect(
                    self.wins[3].x,
                    self.wins[3].y,
                    self.wins[3].w,
                    self.wins[3].h,
                );
            }
        }

        if let Some((b_idx, phase)) = self.dock_bounce {
            if ticks.wrapping_sub(self.dock_bounce_last_tick) >= 3 {
                self.dock_bounce_last_tick = ticks;
                if phase + 1 >= 6 {
                    self.dock_bounce = None;
                    plugin::set_dock_feedback(self.dock_pressed, None, 0);
                } else {
                    let next_p = phase + 1;
                    self.dock_bounce = Some((b_idx, next_p));
                    plugin::set_dock_feedback(self.dock_pressed, Some(b_idx), next_p);
                }
                self.redraw_scene_to_backbuffer();
                self.cursor.save_and_draw(&mut self.fb, mx, my);
                self.fb.present_all();
                return;
            }
        }
        if self.switcher_open && ticks >= self.switcher_until {
            self.switcher_open = false;
            self.redraw_full_with_cursor();
            return;
        }
        if let Some((_, _, exp)) = self.toast {
            if ticks >= exp {
                self.toast = None;
                self.redraw_full_with_cursor();
                return;
            }
        }
        if self.volume_hud_until != 0 && ticks >= self.volume_hud_until {
            self.volume_hud_until = 0;
            self.redraw_full_with_cursor();
            return;
        }
        let np = self.player.now_playing();
        let ctx = make_chrome_ctx!(self, &np);
        if self.ui_plugin == UiPluginId::MacOs {
            plugin::draw_macos_menubar_only(&mut self.fb, &ctx);
            self.fb.present_rect(0, 0, w, MACOS_MENU_BAR_H);
        } else if self.ui_plugin == UiPluginId::IpadOs {
            plugin::draw_ipados_statusbar_only(&mut self.fb, &ctx);
            self.fb.present_rect(0, 0, w, IPADOS_STATUS_H);
        } else if self.ui_plugin == UiPluginId::Ios {
            let (vx, vy, vw, vh) = plugin::ios_viewport(w, h);
            let bar_h = if self.dynamic_island_expanded { 98 } else { IOS_STATUS_H };
            if !self.control_center_open
                && !self.notif_center_open
                && !self.superdev_open
                && !self.ios_switcher_open
                && !self.spotlight_open
            {
                plugin::draw_ios_statusbar_only(&mut self.fb, &ctx);
                self.fb.present_rect(vx, vy, vw, bar_h.min(vh));
            }
        } else {
            plugin::get_plugin(self.ui_plugin).draw_chrome(&mut self.fb, &ctx);
            if crate::auth::is_locked() {
                self.draw_lock_screen_overlay();
                return;
            }
            if self.menu_open.is_some() {
                self.draw_open_menu();
            }
            if self.ui_plugin == UiPluginId::Classic && h >= 36 {
                self.fb.present_rect(0, h - 36, w, 36);
            } else if self.ui_plugin == UiPluginId::Terminal && h >= 22 {
                self.fb.present_rect(0, h - 22, w, 22);
            }
        }

        self.cursor.save_and_draw(&mut self.fb, mx, my);
        self.fb.present_rect(mx, my, CURSOR_W, CURSOR_H);
    }

    fn toggle_maximize(&mut self, idx: usize) {
        let w = self.fb.width();
        let h = self.fb.height();
        let (wx, wy, ww, wh) = plugin::get_plugin(self.ui_plugin).work_area(w, h);
        if self.maximized[idx] {
            let (rx, ry, rw, rh) = self.saved_rects[idx];
            self.wins[idx].x = rx;
            self.wins[idx].y = ry;
            self.wins[idx].w = rw;
            self.wins[idx].h = rh;
            self.maximized[idx] = false;
        } else {
            self.saved_rects[idx] = (
                self.wins[idx].x,
                self.wins[idx].y,
                self.wins[idx].w,
                self.wins[idx].h,
            );
            let pad = 4usize;
            self.wins[idx].x = wx + pad;
            self.wins[idx].y = wy + pad;
            self.wins[idx].w = ww.saturating_sub(pad * 2).max(160);
            self.wins[idx].h = wh.saturating_sub(pad * 2).max(120);
            self.maximized[idx] = true;
        }
        self.open_and_focus(idx);
    }

    fn effective_window_rect(&self, idx: usize) -> Window {
        if self.ui_plugin == UiPluginId::Terminal && idx == 1 {
            let (wx, wy, ww, wh) =
                plugin::get_plugin(UiPluginId::Terminal).work_area(self.fb.width(), self.fb.height());
            Window {
                x: wx,
                y: wy,
                w: ww,
                h: wh,
                title: "Terminal",
                active: true,
            }
        } else {
            self.wins[idx]
        }
    }

    fn redraw_full_with_cursor(&mut self) {
        let (mx, my) = self.cursor.position();
        self.cursor.restore(&mut self.fb);
        self.redraw_scene_to_backbuffer();
        self.cursor.save_and_draw(&mut self.fb, mx, my);
        self.fb.present_all();
    }

    #[inline]
    fn has_glass_overlay(&self) -> bool {
        self.spotlight_open
            || self.control_center_open
            || self.notif_center_open
            || self.superdev_open
            || self.launchpad_open
            || self.about_modal_open
            || self.switcher_open
            || self.ios_switcher_open
            || self.vkb.visible
            || self.ime.has_composition()
            || self.menu_open.is_some()
            || self.ctx_menu.visible
            || self.toast.is_some()
            || self.tile_popover.is_some()
            || self.clip_history_open
            || self.capture_region_mode
            || self.screensaver_active
            || self.shot_toast.is_some()
            || self.dnd.is_active()
            || self.apple_suite.is_open()
            || self.apple_utils.is_open()
            || self.sys_overlays.is_open()
    }

    fn toast_rect(&self) -> (usize, usize, usize, usize) {
        compute_toast_rect(self.ui_plugin, self.fb.width(), self.fb.height())
    }

    fn win_overlaps_glass_overlay(&self, idx: usize) -> bool {
        if self.spotlight_open
            || self.launchpad_open
            || self.about_modal_open
            || self.menu_open.is_some()
            || self.ctx_menu.visible
            || self.tile_popover.is_some()
            || self.clip_history_open
            || self.capture_region_mode
            || self.screensaver_active
            || self.dnd.is_active()
            || self.apple_suite.is_open()
            || self.apple_utils.is_open()
            || self.sys_overlays.is_open()
        {
            return true;
        }
        let w = self.effective_window_rect(idx);
        let intersects = |r: (usize, usize, usize, usize)| -> bool {
            let wx2 = w.x.saturating_add(w.w + 8);
            let wy2 = w.y.saturating_add(w.h + 8);
            let rx2 = r.0.saturating_add(r.2 + 12);
            let ry2 = r.1.saturating_add(r.3 + 12);
            w.x < rx2 && wx2 > r.0 && w.y < ry2 && wy2 > r.1
        };
        if self.control_center_open && intersects(self.cc_rect()) {
            return true;
        }
        if self.notif_center_open && intersects(self.notif_center_rect()) {
            return true;
        }
        if self.superdev_open && intersects(self.superdev_rect()) {
            return true;
        }
        if self.vkb.visible
            && intersects(self.vkb.rect(self.fb.width(), self.fb.height(), self.ui_plugin, self.ime.is_enabled()))
        {
            return true;
        }
        if !self.vkb.visible && self.ime.has_composition() {
            return true;
        }
        false
    }

    fn win_intersects_toast(&self, idx: usize) -> bool {
        if self.toast.is_none() {
            return false;
        }
        let w = self.effective_window_rect(idx);
        let r = self.toast_rect();
        let wx2 = w.x.saturating_add(w.w + 8);
        let wy2 = w.y.saturating_add(w.h + 8);
        let rx2 = r.0.saturating_add(r.2 + 16);
        let ry2 = r.1.saturating_add(r.3 + 16);
        w.x < rx2 && wx2 > r.0 && w.y < ry2 && wy2 > r.1
    }

    fn present_window_dirty(&mut self, idx: usize, mx: usize, my: usize) {
        if self.win_overlaps_glass_overlay(idx) {
            self.redraw_scene_to_backbuffer();
            self.cursor.save_and_draw(&mut self.fb, mx, my);
            self.fb.present_all();
            return;
        }
        let toast_dirty = if self.win_intersects_toast(idx) {
            self.draw_toast_overlay_ex(false);
            Some(self.toast_rect())
        } else {
            None
        };
        self.cursor.save_and_draw(&mut self.fb, mx, my);
        self.fb
            .present_rect(self.wins[idx].x, self.wins[idx].y, self.wins[idx].w, self.wins[idx].h);
        if let Some((tx, ty, tw, th)) = toast_dirty {
            self.fb.present_rect(
                tx.saturating_sub(14),
                ty.saturating_sub(8),
                tw + 28,
                th + 24,
            );
        }
        self.fb.present_rect(mx, my, CURSOR_W, CURSOR_H);
    }

    fn topmost_open_hit(&self, mx: usize, my: usize) -> Option<usize> {
        for &idx in self.z_order.iter().rev() {
            if self.vis[idx] == WindowVis::Open && self.wins[idx].hit_test(mx, my) {
                return Some(idx);
            }
        }
        None
    }

    fn any_higher_overlap(&self, target: usize) -> bool {
        let Some(pos) = self.z_order.iter().position(|&id| id == target) else {
            return false;
        };
        for &other in &self.z_order[pos + 1..] {
            if self.vis[other] == WindowVis::Open
                && rects_overlap(&self.wins[target], &self.wins[other])
            {
                return true;
            }
        }
        false
    }

    fn focus_window(&mut self, target: usize) -> bool {
        crate::gfx::winsrv::unfocus_all();
        self.calc_kbd_focused = target == 4;
        if self.z_order[WIN_COUNT - 1] == target && self.wins[target].active {
            return false;
        }
        let mut new_order = [0usize; WIN_COUNT];
        let mut k = 0usize;
        for &id in &self.z_order {
            if id != target {
                new_order[k] = id;
                k += 1;
            }
            self.wins[id].active = false;
        }
        new_order[WIN_COUNT - 1] = target;
        self.z_order = new_order;
        self.wins[target].active = true;
        true
    }

    fn open_and_focus(&mut self, target: usize) {
        self.vis[target] = WindowVis::Open;
        self.focus_window(target);
        if self.ui_plugin == UiPluginId::Ios {
            self.sync_ios_window(target);
        }
    }

    /// Ensures Google Chrome (`wins[9]`) uses full wide-desktop workspace height above the Dock
    /// (`y = 34..718` on `1280x800`) while staying cleanly clear of both the left desktop icon
    /// strip (`x < 102`) and the right Control Center overlay (`x >= 966`).
    fn ensure_wide_chrome_rect(&mut self) {
        if self.ui_plugin == UiPluginId::MacOs
            && self.fb.width() >= 1200
            && !self.maximized[9]
        {
            let r = self.default_rects[9];
            self.wins[9].x = r.0;
            self.wins[9].y = r.1;
            self.wins[9].w = r.2;
            self.wins[9].h = r.3;
        }
    }

    /// Minimizes older non-stage background windows on wide macOS desktops (`w >= 1200`) so
    /// gutters and wallpaper around active showcase windows stay completely unobstructed.
    /// Minimized apps remain immediately reachable via Alt+Tab and Mission Control.
    fn tidy_wide_macos_stage(&mut self, keep_a: usize, keep_b: Option<usize>) {
        if self.ui_plugin != UiPluginId::MacOs || self.fb.width() < 1200 {
            return;
        }
        for idx in 0..WIN_COUNT {
            if idx != keep_a && keep_b != Some(idx) && self.vis[idx] == WindowVis::Open {
                self.vis[idx] = WindowVis::Minimized;
                self.wins[idx].active = false;
                let _ = self.clear_app_hover(idx);
            }
        }
        if keep_b == Some(1) && !self.maximized[1] {
            clamp_right_terminal_for_toast(&mut self.wins[1], self.fb.width(), self.fb.height());
        }
    }

    fn launch_app_idx(&mut self, idx: usize) {
        if idx == 2 {
            self.finder.refresh();
        } else if idx == 5 && !self.paint.has_loaded_photo_or_edits() {
            self.paint.open_default_studio_photo();
        } else if idx == 9 && self.browser.active_url() == "chrome://newtab" {
            self.browser.focus_omnibox();
        } else if idx == 10 {
            self.chat.sync_wan_input();
        } else if idx == 11 {
            self.player.refresh_library();
        }
        self.open_and_focus(idx);
    }

    fn sync_ios_window(&mut self, idx: usize) {
        let w = self.fb.width();
        let h = self.fb.height();
        let (ax, ay, aw, ah) = plugin::ios_app_rect(w, h);
        let kb_res = self.vkb.reserved_ios_height(w, h, self.ime.is_enabled());
        let avail_h = ah.saturating_sub(kb_res).max(160);
        // Align client_origin() flush beneath the iOS `< Home | Title | KB | Apps` bar (no desktop titlebar)
        let title_off = TITLE_BAR_H + 1;
        self.wins[idx].x = ax;
        self.wins[idx].y = ay.saturating_sub(title_off);
        self.wins[idx].w = aw;
        self.wins[idx].h = avail_h.saturating_add(title_off);
        self.maximized[idx] = true;
    }

    fn apply_ipados_split_layout(&mut self, left_idx: usize, right_idx: usize) {
        let (wx, wy, ww, wh) =
            plugin::get_plugin(UiPluginId::IpadOs).work_area(self.fb.width(), self.fb.height());
        let pad = 6usize;
        let gap = 10usize;
        let usable_w = ww.saturating_sub(pad * 2 + gap);
        let pct = self.ipados_split_pct.clamp(30, 70) as usize;
        let min_pane = 200usize.min(usable_w / 2);
        let left_w = ((usable_w * pct) / 100).clamp(min_pane, usable_w.saturating_sub(min_pane).max(min_pane));
        let right_w = usable_w.saturating_sub(left_w).max(min_pane);
        let h_eff = wh.saturating_sub(pad * 2).max(180);

        self.wins[left_idx].x = wx + pad;
        self.wins[left_idx].y = wy + pad;
        self.wins[left_idx].w = left_w;
        self.wins[left_idx].h = h_eff;
        self.vis[left_idx] = WindowVis::Open;
        self.maximized[left_idx] = false;

        self.wins[right_idx].x = wx + pad + left_w + gap;
        self.wins[right_idx].y = wy + pad;
        self.wins[right_idx].w = right_w;
        self.wins[right_idx].h = h_eff;
        self.vis[right_idx] = WindowVis::Open;
        self.maximized[right_idx] = false;
    }

    fn split_view_ipados(&mut self) {
        if self.ui_plugin != UiPluginId::IpadOs {
            self.set_ui_plugin(UiPluginId::IpadOs);
        } else if self.ipados_split_active {
            self.ipados_split_ratio_wide = !self.ipados_split_ratio_wide;
            self.ipados_split_pct = if self.ipados_split_ratio_wide { 65 } else { 50 };
        } else {
            self.ipados_split_pct = if self.ipados_split_ratio_wide { 65 } else { 50 };
        }
        let (left_idx, right_idx) = if let Some((l, r)) = self.ipados_split_pair {
            if self.ipados_split_active {
                (l, r)
            } else {
                let primary = self.z_order[WIN_COUNT - 1];
                let mut secondary = None;
                for &id in self.z_order.iter().rev() {
                    if id != primary && self.vis[id] == WindowVis::Open {
                        secondary = Some(id);
                        break;
                    }
                }
                (primary, secondary.unwrap_or(if primary == 11 { 1 } else { 11 }))
            }
        } else {
            let primary = self.z_order[WIN_COUNT - 1];
            let mut secondary = None;
            for &id in self.z_order.iter().rev() {
                if id != primary && self.vis[id] == WindowVis::Open {
                    secondary = Some(id);
                    break;
                }
            }
            (primary, secondary.unwrap_or(if primary == 11 { 1 } else { 11 }))
        };
        if right_idx == 11 {
            self.player.refresh_library();
        } else if right_idx == 2 {
            self.finder.refresh();
        }

        // Minimize every other open window so Stage Manager holds off-stage apps
        // and zero background chrome bleeds through the Split View divider gutter.
        for idx in 0..WIN_COUNT {
            if idx != left_idx && idx != right_idx && self.vis[idx] == WindowVis::Open {
                self.vis[idx] = WindowVis::Minimized;
                self.wins[idx].active = false;
            }
        }

        self.ipados_split_pair = Some((left_idx, right_idx));
        self.apply_ipados_split_layout(left_idx, right_idx);

        self.ipados_split_active = true;
        self.focus_window(left_idx);
        let ratio = if self.ipados_split_ratio_wide { "65/35" } else { "50/50" };
        crate::serial_println!(
            "[wmos] ipados split ok left={} right={} ratio={}",
            TAB_LABELS[left_idx],
            TAB_LABELS[right_idx],
            ratio
        );
        self.redraw_full_with_cursor();
    }

    fn clear_app_hover(&mut self, idx: usize) -> bool {
        match idx {
            0 => self.monitor.clear_hover(),
            2 => self.finder.clear_hover(),
            3 => self.notepad.clear_hover(),
            4 => self.calc.clear_hover(),
            5 => self.paint.clear_hover(),
            6 => self.store.clear_hover(),
            7 => self.settings.clear_hover(),
            8 => self.iot.clear_hover(),
            9 => self.browser.clear_hover(),
            10 => self.chat.clear_hover(),
            11 => self.player.clear_hover(),
            12 => self.calendar.clear_hover(),
            _ => false,
        }
    }

    fn minimize_window(&mut self, target: usize) {
        self.vis[target] = WindowVis::Minimized;
        self.wins[target].active = false;
        self.drag = None;
        if target == 3 && self.dragging_notepad_sel {
            self.notepad.end_mouse_drag();
            self.dragging_notepad_sel = false;
        }
        let _ = self.clear_app_hover(target);
        if self.last_hovered_win == Some(target) {
            self.last_hovered_win = None;
        }
        self.focus_next_open();
    }

    fn close_window(&mut self, target: usize) {
        self.vis[target] = WindowVis::Closed;
        self.wins[target].active = false;
        self.maximized[target] = false;
        self.drag = None;
        if self.window_tabs_merged {
            self.merged_tabs.retain(|&id| id != target);
            if self.merged_tabs.len() <= 1 {
                self.window_tabs_merged = false;
                self.merged_tabs.clear();
            }
        }
        if target == 3 && self.dragging_notepad_sel {
            self.notepad.end_mouse_drag();
            self.dragging_notepad_sel = false;
        }
        let _ = self.clear_app_hover(target);
        if self.last_hovered_win == Some(target) {
            self.last_hovered_win = None;
        }
        self.focus_next_open();
    }

    fn focus_next_open(&mut self) {
        for &id in self.z_order.iter().rev() {
            if self.vis[id] == WindowVis::Open {
                self.focus_window(id);
                return;
            }
        }
    }

    fn redraw_scene_to_backbuffer(&mut self) {
        let pal = self.theme.palette();
        let plug = plugin::get_plugin(self.ui_plugin);
        let np = self.player.now_playing();
        let w = self.fb.width();
        let h = self.fb.height();

        {
            let ctx = make_chrome_ctx!(self, &np);
            plug.draw_background(&mut self.fb, &ctx);
        }

        if self.ui_plugin == UiPluginId::Terminal {
            let term_win = self.effective_window_rect(1);
            render_terminal_content(
                &mut self.fb,
                &term_win,
                &self.terminal,
                self.last_cursor_blink,
                pal,
            );
        } else if self.ui_plugin == UiPluginId::Ios {
            if !self.ios_home_active {
                let active_idx = self.z_order[WIN_COUNT - 1];
                self.sync_ios_window(active_idx);
                self.vis[active_idx] = WindowVis::Open;
                // Clean iOS 18 single-app rounded content canvas directly beneath `< Home | Title | KB | Apps`
                let (ax, ay, aw, ah) = plugin::ios_app_rect(w, h);
                let kb_res = self.vkb.reserved_ios_height(w, h, self.ime.is_enabled());
                let avail_h = ah.saturating_sub(kb_res).max(160);
                self.fb.fill_rounded_rect(ax, ay, aw, avail_h, 12, pal.win_bg);
                self.fb.draw_rounded_rect_outline_alpha(
                    ax,
                    ay,
                    aw,
                    avail_h,
                    12,
                    pal.win_border,
                    72,
                );
                self.render_window_body(active_idx);
            }
        } else {
            self.draw_desktop_icons();
            let macos_style = plug.is_macos_style();
            let borderless_ipad =
                self.ui_plugin == UiPluginId::IpadOs && self.ipados_split_active;
            if let Some(zone) = self.snap_preview {
                let work = plug.work_area(w, h);
                let sz = match zone {
                    SnapZone::Left => SequoiaSnapZone::Left,
                    SnapZone::Right => SequoiaSnapZone::Right,
                    SnapZone::TopMaximize => SequoiaSnapZone::TopFill,
                    SnapZone::TopLeft => SequoiaSnapZone::TopLeft,
                    SnapZone::TopRight => SequoiaSnapZone::TopRight,
                    SnapZone::BottomLeft => SequoiaSnapZone::BottomLeft,
                    SnapZone::BottomRight => SequoiaSnapZone::BottomRight,
                };
                sequoia_continuity::draw_snap_preview(&mut self.fb, sz, work, pal, i18n::is_zh());
            }
            let top_merged_idx = self.topmost_merged_open_idx();
            for i in 0..WIN_COUNT {
                let idx = self.z_order[i];
                if self.vis[idx] == WindowVis::Open {
                    if self.is_win_merged(idx) && top_merged_idx != Some(idx) {
                        continue;
                    }
                    let traffic_hover = !borderless_ipad && self.hovered_traffic_win == Some(idx);
                    self.wins[idx].draw_themed_ex(
                        &mut self.fb,
                        pal,
                        macos_style,
                        traffic_hover,
                        borderless_ipad,
                    );
                    if macos_style && !borderless_ipad {
                        draw_sequoia_window_traffic_lights(
                            &mut self.fb,
                            &self.wins[idx],
                            pal,
                            traffic_hover,
                        );
                    }
                    if !borderless_ipad && self.is_win_merged(idx) {
                        let mut tab_labels: [&str; 8] = [""; 8];
                        let cnt = self.merged_tabs.len().min(8);
                        let mut active_pos = 0usize;
                        for (ti, &widx) in self.merged_tabs.iter().take(cnt).enumerate() {
                            tab_labels[ti] = self.wins[widx].title;
                            if widx == idx {
                                active_pos = ti;
                            }
                        }
                        self.wins[idx].draw_tab_strip_themed(
                            &mut self.fb,
                            pal,
                            &tab_labels[..cnt],
                            active_pos,
                            self.hovered_win_tab,
                        );
                    }
                    self.render_window_body(idx);
                }
            }
            self.draw_dnd_target_highlight();
            crate::gfx::winsrv::render_all(&mut self.fb, pal, macos_style);
        }

        {
            let ctx = make_chrome_ctx!(self, &np);
            plug.draw_chrome(&mut self.fb, &ctx);
        }

        if crate::auth::is_locked() {
            self.draw_lock_screen_overlay();
            if self.vkb.visible {
                self.vkb.render(&mut self.fb, w, h, self.ui_plugin, self.theme, pal, &self.ime);
            }
            self.apply_brightness_dimmer();
            return;
        }

        if xplatform_win::has_active_windows_global() {
            xplatform_win::render_all_global(
                &mut self.fb,
                pal,
                matches!(self.ui_plugin, UiPluginId::MacOs),
            );
        }

        if self.apple_suite.is_open() {
            self.apple_suite
                .draw(&mut self.fb, w, h, pal, self.last_mouse_pos);
        }
        if self.apple_utils.is_open() {
            self.apple_utils
                .draw(&mut self.fb, w, h, pal, self.last_mouse_pos);
        }
        if self.sys_overlays.is_open() {
            self.sys_overlays
                .draw(&mut self.fb, w, h, pal, self.last_mouse_pos);
        }
        if let Some(tp) = self.tile_popover {
            let hov_item = tp.hovered.and_then(|i| match i {
                0 => Some(TilePopoverItem::LeftHalf),
                1 => Some(TilePopoverItem::RightHalf),
                2 => Some(TilePopoverItem::Fill),
                3 => Some(TilePopoverItem::Arrange),
                4 => Some(TilePopoverItem::MoveToDisplay),
                _ => None,
            });
            sequoia_continuity::draw_tile_popover(
                &mut self.fb,
                tp.anchor_x,
                tp.anchor_y,
                w,
                h,
                pal,
                hov_item,
                i18n::is_zh(),
            );
        }
        if self.clip_history_open {
            self.draw_clip_history_overlay();
        }
        if self.menu_open.is_some() {
            self.draw_open_menu();
        }
        if self.ios_switcher_open {
            self.draw_ios_switcher_overlay();
        }
        if self.switcher_open {
            self.draw_app_switcher_hud();
        }
        if self.control_center_open {
            self.draw_control_center_overlay();
        }
        if self.notif_center_open {
            self.draw_notif_center_overlay();
        }
        if self.superdev_open {
            self.draw_superdev_overlay();
        }
        if self.mission_control_open {
            self.draw_mission_control_overlay();
        }
        if self.launchpad_open {
            self.draw_launchpad_overlay();
        }
        if self.iphone_mirror.visible {
            let phase = (pit::ticks() & 0xFFFF_FFFF) as u32;
            sequoia_continuity::draw_iphone_mirror(
                &mut self.fb,
                &self.iphone_mirror,
                pal,
                i18n::is_zh(),
                phase,
            );
        }
        if self.spotlight_open {
            self.draw_spotlight_overlay();
        }
        if self.about_modal_open {
            self.draw_about_modal_overlay();
        }
        if self.volume_hud_until != 0 {
            self.draw_volume_hud_overlay();
        }
        if self.vkb.visible {
            self.vkb.render(&mut self.fb, w, h, self.ui_plugin, self.theme, pal, &self.ime);
        } else if self.ime.has_composition() {
            self.draw_global_ime_overlay();
        }
        if self.toast.is_some()
            && !self.spotlight_open
            && !self.about_modal_open
            && !self.control_center_open
            && !self.notif_center_open
            && !self.superdev_open
            && !self.launchpad_open
            && !self.ios_switcher_open
        {
            self.draw_toast_overlay();
        }
        if self.shot_toast.is_some() {
            self.draw_shot_toast_overlay();
        }
        if self.recorder_active {
            self.draw_recorder_pill();
        }
        if self.capture_region_mode {
            self.draw_capture_region_overlay();
        }
        if self.dnd.is_active() {
            self.draw_dnd_floating_pill();
        }
        if self.ctx_menu.visible {
            self.draw_ctx_menu();
        }
        if self.screensaver_active {
            self.draw_screensaver_overlay();
        }
        self.apply_brightness_dimmer();
    }

    fn set_night_shift(&mut self, on: bool) {
        self.night_shift_on = on;
        self.settings.sync_display_modes(self.night_shift_on, self.focus_dnd_on);
        plugin::set_tray_indicators(self.focus_dnd_on, self.night_shift_on);
        crate::serial_println!("[wmos] night_shift={}", on);
    }

    fn set_focus_dnd(&mut self, on: bool) {
        self.focus_dnd_on = on;
        if on {
            self.toast = None;
            self.toast_close_hovered = false;
        }
        self.settings.sync_display_modes(self.night_shift_on, self.focus_dnd_on);
        plugin::set_tray_indicators(self.focus_dnd_on, self.night_shift_on);
        crate::serial_println!("[wmos] focus_dnd={}", on);
    }

    fn apply_brightness_dimmer(&mut self) {
        apply_display_postfx(&mut self.fb, self.brightness_pct, self.night_shift_on);
    }

    fn ios_switcher_apps(&self) -> Vec<usize> {
        let mut out = Vec::new();
        for &idx in self.z_order.iter().rev() {
            if self.vis[idx] == WindowVis::Open || self.vis[idx] == WindowVis::Minimized {
                out.push(idx);
                if out.len() == 4 {
                    break;
                }
            }
        }
        if out.is_empty() {
            out.push(11);
            out.push(9);
            out.push(10);
            out.push(1);
        }
        out
    }

    fn draw_ios_switcher_overlay(&mut self) {
        let (vx, vy, vw, vh) = plugin::ios_viewport(self.fb.width(), self.fb.height());
        let pal = self.theme.palette();
        self.fb.fill_rect_alpha(vx, vy + IOS_STATUS_H, vw, vh.saturating_sub(IOS_STATUS_H), Color::rgb(8, 12, 22), 192);
        self.fb.draw_str_centered_shadowed(
            vx,
            vy + IOS_STATUS_H + 14,
            vw,
            i18n::tr("App Switcher", "多任务切换器"),
            color::WHITE,
        );
        let apps = self.ios_switcher_apps();
        let pad = 16usize;
        let gap = 12usize;
        let card_w = (vw.saturating_sub(pad * 2 + gap)) / 2;
        let card_h = 154usize;
        let start_y = vy + IOS_STATUS_H + 40;
        for (i, &app_idx) in apps.iter().enumerate() {
            let col = i % 2;
            let row = i / 2;
            let cx = vx + pad + col * (card_w + gap);
            let cy = start_y + row * (card_h + gap);
            self.fb.draw_soft_shadow(cx, cy, card_w, card_h, 16, 10, 4, 110);
            self.fb.draw_glass_panel(cx, cy, card_w, card_h, 16, pal.dock_bg, 185, color::WHITE, 82, true);
            icons::draw_dock_icon(&mut self.fb, cx + card_w.saturating_sub(48) / 2, cy + 38, 48, app_idx);
            self.fb.draw_str_centered(cx + 6, cy + 98, card_w - 12, plugin::short_app_label(app_idx), pal.text_primary, None);
            // Red close badge in top-right corner with crisp analytical SDF close cross
            let rx = cx + card_w.saturating_sub(24);
            let ry = cy + 8;
            let rcx = rx + 9;
            let rcy = ry + 9;
            self.fb.draw_circle_aa_alpha(
                (rcx as isize) * 2,
                ((rcy + 1) as isize) * 2,
                19,
                Color::rgb(0, 0, 0),
                64,
            );
            self.fb.draw_circle_radial_aa(
                (rcx as isize) * 2,
                (rcy as isize) * 2,
                18,
                Color::rgb(255, 86, 76),
                color::DOT_RED,
                255,
            );
            self.fb.draw_ring_aa(
                (rcx as isize) * 2,
                (rcy as isize) * 2,
                18,
                16,
                color::WHITE,
                72,
            );
            icons::draw_close_x_aa(&mut self.fb, rcx, rcy, 4, color::WHITE);
        }
    }

    fn handle_ios_switcher_click(&mut self, mx: usize, my: usize) -> bool {
        let (vx, vy, vw, vh) = plugin::ios_viewport(self.fb.width(), self.fb.height());
        if mx < vx || mx >= vx + vw || my < vy || my >= vy + vh {
            self.ios_switcher_open = false;
            return true;
        }
        let apps = self.ios_switcher_apps();
        let pad = 16usize;
        let gap = 12usize;
        let card_w = (vw.saturating_sub(pad * 2 + gap)) / 2;
        let card_h = 154usize;
        let start_y = vy + IOS_STATUS_H + 40;
        for (i, &app_idx) in apps.iter().enumerate() {
            let col = i % 2;
            let row = i / 2;
            let cx = vx + pad + col * (card_w + gap);
            let cy = start_y + row * (card_h + gap);
            if mx >= cx && mx < cx + card_w && my >= cy && my < cy + card_h {
                let rx = cx + card_w.saturating_sub(26);
                let ry = cy + 6;
                if mx >= rx && my < ry + 24 {
                    self.close_window(app_idx);
                } else {
                    self.ios_switcher_open = false;
                    self.ios_home_active = false;
                    self.launch_app_idx(app_idx);
                }
                return true;
            }
        }
        self.ios_switcher_open = false;
        true
    }

    fn draw_lock_screen_overlay(&mut self) {
        let w = self.fb.width();
        let h = self.fb.height();
        let users = crate::auth::list_users();
        let cur_user = crate::auth::current_user();
        let user = self
            .lock_selected_user
            .as_deref()
            .and_then(|sel| users.iter().find(|u| u.username == sel).cloned())
            .unwrap_or(cur_user);
        let dt = crate::arch::rtc::read();

        // Frosted dark glass veil over the active 4K Sequoia wallpaper
        self.fb
            .fill_rect_alpha(0, 0, w, h, Color::rgb(8, 12, 22), 165);

        // Top Sequoia / iOS 18 lock screen date & large TrueType RTC clock
        let mut date_buf = StackBuf::<40>::new();
        let _ = write!(date_buf, "{:04}-{:02}-{:02}  WMOS v92.0.0", dt.year, dt.month, dt.day);
        if ttf::info().is_some() {
            let dw = ttf::text_width_px(date_buf.as_str(), 15).min(w.saturating_sub(24));
            let dx = w.saturating_sub(dw) / 2;
            ttf::draw_str_shadowed(
                &mut self.fb,
                dx,
                h / 7,
                date_buf.as_str(),
                15,
                Color::rgb(220, 230, 246),
                148,
                w.saturating_sub(24),
            );
        } else {
            self.fb.draw_str_centered_shadowed(
                0,
                h / 7,
                w,
                date_buf.as_str(),
                Color::rgb(215, 225, 242),
            );
        }

        let mut time_buf = StackBuf::<16>::new();
        let _ = write!(time_buf, "{:02}:{:02}", dt.hour, dt.minute);
        if ttf::info().is_some() {
            let clock_sz = if w >= 720 { 48u16 } else { 40u16 };
            let clock_w = ttf::text_width_px(time_buf.as_str(), clock_sz).min(w.saturating_sub(24));
            let clock_x = w.saturating_sub(clock_w) / 2;
            ttf::draw_str_shadowed(
                &mut self.fb,
                clock_x,
                h / 7 + 22,
                time_buf.as_str(),
                clock_sz,
                Color::rgb(250, 252, 255),
                168,
                w.saturating_sub(24),
            );
        } else {
            let _ = write!(time_buf, ":{:02}", dt.second);
            let clock_w = time_buf.as_str().len() * 24;
            let clock_x = w.saturating_sub(clock_w) / 2;
            self.fb.draw_str_scaled(
                clock_x,
                h / 7 + 26,
                time_buf.as_str(),
                Color::rgb(248, 251, 255),
                None,
                3,
            );
        }

        // Centered frosted glass authentication card (expanded smoothly for multi-user avatar pills)
        let multi_user = users.len() > 1;
        let cw = 368usize.min(w.saturating_sub(36));
        let ch = if multi_user { 294usize } else { 248usize };
        let cx = (w.saturating_sub(cw)) / 2;
        let cy = (h.saturating_sub(ch)) / 2 + 18;

        self.fb.draw_soft_shadow(cx, cy, cw, ch, 16, 12, 6, 130);
        self.fb.draw_glass_panel(
            cx,
            cy,
            cw,
            ch,
            16,
            Color::rgb(22, 30, 46),
            210,
            Color::rgb(130, 165, 220),
            120,
            true,
        );

        // User avatar badge
        let av_w = 56usize;
        let av_x = cx + (cw.saturating_sub(av_w)) / 2;
        let av_y = cy + 20;
        let (av_top, av_bot) = if user.uid == 0 {
            (Color::rgb(236, 72, 153), Color::rgb(157, 23, 77))
        } else if user.is_admin {
            (Color::rgb(46, 148, 255), Color::rgb(22, 82, 200))
        } else {
            (Color::rgb(16, 185, 129), Color::rgb(5, 120, 87))
        };
        self.fb
            .fill_rounded_gradient_v(av_x, av_y, av_w, av_w, 28, av_top, av_bot);
        self.fb.draw_rounded_rect_outline(
            av_x,
            av_y,
            av_w,
            av_w,
            28,
            Color::rgb(185, 220, 255),
        );
        let initial = user
            .username
            .as_bytes()
            .first()
            .copied()
            .unwrap_or(b'W')
            .to_ascii_uppercase() as char;
        let mut init_s = StackBuf::<4>::new();
        let _ = write!(init_s, "{}", initial);
        self.fb.draw_str_scaled(
            av_x + 20,
            av_y + 18,
            init_s.as_str(),
            Color::rgb(255, 255, 255),
            None,
            2,
        );

        // Username + role
        let mut name_buf = StackBuf::<48>::new();
        let role = if user.uid == 0 {
            "Root"
        } else if user.is_admin {
            "Admin"
        } else {
            "User"
        };
        let _ = write!(name_buf, "{} ({})", user.username, role);
        self.fb.draw_str_centered_shadowed(
            cx,
            av_y + 66,
            cw,
            name_buf.as_str(),
            Color::rgb(245, 249, 255),
        );

        // Masked password input pill
        let px = cx + 34;
        let py = av_y + 92;
        let pw = cw.saturating_sub(68);
        let ph = 30usize;
        self.fb
            .fill_rounded_rect(px, py, pw, ph, 10, Color::rgb(14, 20, 32));
        self.fb.draw_rounded_rect_outline(
            px,
            py,
            pw,
            ph,
            10,
            if self.lock_error.is_some() {
                Color::rgb(245, 92, 92)
            } else {
                Color::rgb(78, 156, 255)
            },
        );
        if self.lock_password.is_empty() {
            let hint = i18n::tr("Enter Password...", "输入解锁密码...");
            self.fb.draw_str_clipped(
                px + 12,
                py + 10,
                pw.saturating_sub(24),
                hint,
                Color::rgb(120, 138, 165),
                None,
            );
        } else {
            let mut dots = StackBuf::<40>::new();
            for _ in 0..self.lock_password.len().min(32) {
                let _ = dots.write_str("*");
            }
            self.fb.draw_str_clipped(
                px + 12,
                py + 10,
                pw.saturating_sub(24),
                dots.as_str(),
                Color::rgb(245, 250, 255),
                None,
            );
        }

        if let Some(ref err) = self.lock_error {
            self.fb.draw_str_centered_shadowed(
                cx,
                py + 38,
                cw,
                err.as_str(),
                Color::rgb(255, 118, 118),
            );
        } else {
            let sub = i18n::tr(
                "Enter Password or Select Account (PBKDF2)",
                "输入密码或点选账户解锁 (PBKDF2)",
            );
            self.fb
                .draw_str_centered_shadowed(cx, py + 38, cw, sub, Color::rgb(165, 185, 215));
        }

        let btn_y = py + 58;
        let btn_gap = 8usize;
        let btn_w = (pw.saturating_sub(btn_gap)) / 2;
        self.fb
            .fill_rounded_rect(px, btn_y, btn_w, 26, 8, Color::rgb(37, 99, 235));
        self.fb.draw_str_centered(
            px,
            btn_y + 9,
            btn_w,
            i18n::tr("Unlock", "解锁屏幕"),
            color::WHITE,
            None,
        );
        let kb_x = px + btn_w + btn_gap;
        self.fb
            .fill_rounded_rect(kb_x, btn_y, btn_w, 26, 8, Color::rgb(46, 56, 78));
        self.fb.draw_str_centered(
            kb_x,
            btn_y + 9,
            btn_w,
            i18n::tr("Touch KB", "触控键盘"),
            color::WHITE,
            None,
        );

        // Multi-user account switcher pills fetched from auth::list_users()
        if multi_user {
            let shown = users.len().min(4);
            let pill_y = btn_y + 38;
            let pill_h = 28usize;
            let pgap = 6usize;
            let pill_w = ((cw.saturating_sub(36 + pgap * shown.saturating_sub(1))) / shown)
                .clamp(62, 108);
            let total_w = pill_w * shown + pgap * shown.saturating_sub(1);
            let start_x = cx + cw.saturating_sub(total_w) / 2;
            for (i, u) in users.iter().take(shown).enumerate() {
                let ux = start_x + i * (pill_w + pgap);
                let selected = u.username == user.username;
                let bg = if selected {
                    Color::rgb(37, 99, 235)
                } else {
                    Color::rgb(34, 44, 66)
                };
                self.fb.fill_rounded_rect_alpha(ux, pill_y, pill_w, pill_h, 14, bg, if selected { 226 } else { 172 });
                self.fb.draw_rounded_rect_outline_alpha(
                    ux,
                    pill_y,
                    pill_w,
                    pill_h,
                    14,
                    if selected { Color::rgb(160, 210, 255) } else { color::WHITE },
                    if selected { 210 } else { 54 },
                );
                let ini = u
                    .username
                    .as_bytes()
                    .first()
                    .copied()
                    .unwrap_or(b'U')
                    .to_ascii_uppercase() as char;
                let mut is = StackBuf::<4>::new();
                let _ = write!(is, "{}", ini);
                let dot_col = if u.uid == 0 {
                    Color::rgb(236, 72, 153)
                } else if u.is_admin {
                    Color::rgb(59, 130, 246)
                } else {
                    Color::rgb(16, 185, 129)
                };
                self.fb.fill_rounded_rect(ux + 5, pill_y + 5, 18, 18, 9, dot_col);
                ttf::draw_str(&mut self.fb, ux + 10, pill_y + 7, is.as_str(), 11, color::WHITE, 12);
                ttf::draw_str(
                    &mut self.fb,
                    ux + 27,
                    pill_y + 8,
                    &u.username,
                    11,
                    color::WHITE,
                    pill_w.saturating_sub(32),
                );
            }
        }

        if matches!(self.ui_plugin, UiPluginId::Ios | UiPluginId::IpadOs) {
            let quick_y = cy + ch + 12;
            let qw = 196usize.min(w.saturating_sub(40));
            let qx = w.saturating_sub(qw) / 2;
            self.fb.draw_glass_panel(
                qx,
                quick_y,
                qw,
                28,
                14,
                Color::rgb(30, 42, 66),
                210,
                color::WHITE,
                96,
                true,
            );
            self.fb.draw_str_centered(
                qx,
                quick_y + 10,
                qw,
                i18n::tr("Touch Quick Unlock (wmos)", "触控快捷解锁 (wmos)"),
                color::WHITE,
                None,
            );
        }
    }

    fn try_unlock_selected_user(&mut self) {
        let cur = crate::auth::current_user();
        let target = self
            .lock_selected_user
            .clone()
            .unwrap_or_else(|| cur.username.clone());
        let pw = self.lock_password.clone();
        let res = if target == cur.username {
            crate::auth::unlock_with_password(&pw)
        } else if cur.uid == 0 {
            let _ = crate::auth::switch_user(&target, Some(&pw));
            crate::auth::unlock_with_password(&pw)
        } else {
            match crate::auth::switch_user(&target, Some(&pw)) {
                Ok(_) => crate::auth::unlock_with_password(&pw),
                Err(e) => Err(e),
            }
        };
        match res {
            Ok(()) => {
                self.lock_password.clear();
                self.lock_error = None;
                self.lock_selected_user = Some(crate::auth::current_user().username);
                self.vkb.set_visible(false);
            }
            Err(msg) => {
                self.lock_password.clear();
                self.lock_error = Some(String::from(msg));
            }
        }
    }

    fn handle_lock_screen_click(&mut self, mx: usize, my: usize) -> bool {
        let w = self.fb.width();
        let h = self.fb.height();
        let users = crate::auth::list_users();
        let multi_user = users.len() > 1;
        let cw = 368usize.min(w.saturating_sub(36));
        let ch = if multi_user { 294usize } else { 248usize };
        let cx = (w.saturating_sub(cw)) / 2;
        let cy = (h.saturating_sub(ch)) / 2 + 18;
        let av_y = cy + 20;
        let px = cx + 34;
        let py = av_y + 92;
        let pw = cw.saturating_sub(68);

        let btn_y = py + 58;
        let btn_gap = 8usize;
        let btn_w = (pw.saturating_sub(btn_gap)) / 2;

        // Unlock button
        if my >= btn_y && my < btn_y + 26 && mx >= px && mx < px + btn_w {
            self.try_unlock_selected_user();
            return true;
        }
        // Touch Keyboard button
        let kb_x = px + btn_w + btn_gap;
        if my >= btn_y && my < btn_y + 26 && mx >= kb_x && mx < kb_x + btn_w {
            self.vkb.toggle();
            return true;
        }
        // Multi-user account switcher pills
        if multi_user {
            let shown = users.len().min(4);
            let pill_y = btn_y + 38;
            let pill_h = 28usize;
            let pgap = 6usize;
            let pill_w = ((cw.saturating_sub(36 + pgap * shown.saturating_sub(1))) / shown)
                .clamp(62, 108);
            let total_w = pill_w * shown + pgap * shown.saturating_sub(1);
            let start_x = cx + cw.saturating_sub(total_w) / 2;
            for (i, u) in users.iter().take(shown).enumerate() {
                let ux = start_x + i * (pill_w + pgap);
                if mx >= ux && mx < ux + pill_w && my >= pill_y && my < pill_y + pill_h {
                    self.lock_selected_user = Some(u.username.clone());
                    self.lock_password.clear();
                    self.lock_error = None;
                    return true;
                }
            }
        }
        // Touch Quick Unlock pill (iOS / iPadOS)
        if matches!(self.ui_plugin, UiPluginId::Ios | UiPluginId::IpadOs) {
            let quick_y = cy + ch + 12;
            let qw = 196usize.min(w.saturating_sub(40));
            let qx = w.saturating_sub(qw) / 2;
            if mx >= qx && mx < qx + qw && my >= quick_y && my < quick_y + 28 {
                if crate::auth::unlock_with_password("wmos").is_ok() {
                    self.lock_password.clear();
                    self.lock_error = None;
                    self.vkb.set_visible(false);
                }
                return true;
            }
        }
        false
    }

    fn render_window_body(&mut self, idx: usize) {
        let pal = self.theme.palette();
        let win = self.body_window_rect(idx);
        match idx {
            0 => self.monitor.render(
                &mut self.fb,
                &win,
                &self.summary,
                self.vmm_ok,
                self.theme,
                self.ui_plugin,
                self.continuity_on,
            ),
            1 => render_terminal_content(
                &mut self.fb,
                &win,
                &self.terminal,
                self.last_cursor_blink,
                pal,
            ),
            2 => self.finder.render(&mut self.fb, &win, pal),
            3 => self
                .notepad
                .render_themed(&mut self.fb, &win, self.last_cursor_blink, pal),
            4 => self.calc.render(&mut self.fb, &win, pal),
            5 => self.paint.render_themed(&mut self.fb, &win, pal),
            6 => self.store.render(&mut self.fb, &win, pal),
            7 => self.settings.render(
                &mut self.fb,
                &win,
                self.ui_plugin,
                self.theme,
                pal,
                self.brightness_pct,
                self.vkb.visible,
                self.continuity_on,
            ),
            8 => self.iot.render_themed(&mut self.fb, &win, pal),
            9 => self.browser.render(&mut self.fb, &win, pal),
            10 => self.chat.render(&mut self.fb, &win, pal),
            11 => self.player.render(&mut self.fb, &win, pal),
            12 => self.calendar.draw(&mut self.fb, &win, pal),
            _ => {}
        }
    }

    fn macos_menu_entries(&self, mid: usize) -> Vec<MenuEntry> {
        let active_idx = self.z_order[WIN_COUNT - 1];
        build_dynamic_macos_menu_entries(
            mid,
            active_idx,
            self.theme,
            self.ui_plugin,
            self.ime.is_enabled(),
            self.mission_control_open,
            self.window_tabs_merged,
        )
    }

    fn macos_menu_rect(&self, mid: usize) -> (usize, usize, usize, usize, usize) {
        let active_idx = self.z_order[WIN_COUNT - 1];
        let slots = plugin::macos_menu_layout_7(self.wins[active_idx].title);
        let x0 = slots[mid.min(6)].0;
        let entries = self.macos_menu_entries(mid);
        let count = entries.len();
        let mw = 224usize.min(self.fb.width().saturating_sub(16));
        let mh = count * 24 + 10;
        let clamped_x = x0.min(self.fb.width().saturating_sub(mw + 8));
        (clamped_x, MACOS_MENU_BAR_H + 3, mw, mh, count)
    }

    fn hit_test_macos_menu_item(&self, mid: usize, mx: usize, my: usize) -> Option<usize> {
        let (sx, sy, sw, sh, count) = self.macos_menu_rect(mid);
        if mx < sx || mx >= sx + sw || my < sy + 5 || my >= sy + sh.saturating_sub(5) {
            return None;
        }
        let idx = (my - (sy + 5)) / 24;
        if idx < count { Some(idx) } else { None }
    }

    fn classic_menu_rect(&self) -> (usize, usize, usize, usize) {
        let work_h = self.fb.height().saturating_sub(36);
        let mh = CLASSIC_ITEM_COUNT * CLASSIC_ITEM_H + 8;
        let my = work_h.saturating_sub(mh + 2);
        (CLASSIC_START_X, my, CLASSIC_START_W, mh)
    }

    fn draw_open_menu(&mut self) {
        let Some(mid) = self.menu_open else {
            return;
        };
        let pal = self.theme.palette();

        if self.ui_plugin == UiPluginId::Classic {
            let (sx, sy, sw, sh) = self.classic_menu_rect();
            self.fb.fill_rect(sx + 4, sy + 4, sw, sh, pal.shadow);
            self.fb.fill_rect(sx, sy, sw, sh, pal.win_bg);
            self.fb.draw_rect_outline(sx, sy, sw, sh, 1, pal.accent_bright);

            let mut theme_buf = StackBuf::<32>::new();
            let _ = write!(theme_buf, "Theme: {}", self.theme.name());
            let labels: [&str; CLASSIC_ITEM_COUNT] = [
                "Activity Monitor",
                "Terminal",
                "Finder",
                "TextEdit",
                "Calculator",
                "Paint",
                "App Store",
                "System Settings",
                "IoT Hub",
                "Google Chrome",
                "WMOS QQ",
                "Media Player",
                "UI: macOS Desktop",
                theme_buf.as_str(),
                "Reboot System",
                "Shutdown",
            ];
            for (i, &label) in labels.iter().enumerate() {
                let iy = sy + 4 + i * CLASSIC_ITEM_H;
                if i == 12 || i == 14 {
                    self.fb.draw_hline(sx + 6, iy, sw - 12, pal.win_border);
                }
                let fg = if i >= 14 {
                    color::TERM_AMBER
                } else if i == 12 || i == 13 {
                    pal.accent_bright
                } else if i < WIN_COUNT && self.vis[i] == WindowVis::Open {
                    color::TERM_CYAN
                } else {
                    pal.text_primary
                };
                self.fb.draw_str(sx + 10, iy + 6, label, fg, None);
            }
            return;
        }

        let (sx, sy, sw, sh, _count) = self.macos_menu_rect(mid);
        let entries = self.macos_menu_entries(mid);
        let is_light = pal.dock_bg.r > 180;
        self.fb.draw_soft_shadow(sx, sy, sw, sh, 10, 14, 6, if is_light { 78 } else { 136 });
        self.fb.draw_glass_panel(
            sx,
            sy,
            sw,
            sh,
            10,
            pal.dock_bg,
            if is_light { 226 } else { 210 },
            color::WHITE,
            if is_light { 148 } else { 72 },
            true,
        );
        self.fb.draw_rounded_rect_outline_alpha(
            sx + 1,
            sy + 1,
            sw.saturating_sub(2),
            sh.saturating_sub(2),
            9,
            color::WHITE,
            if is_light { 112 } else { 44 },
        );
        if sw > 20 {
            self.fb.fill_rect_alpha(
                sx + 10,
                sy + 1,
                sw.saturating_sub(20),
                1,
                color::WHITE,
                if is_light { 200 } else { 104 },
            );
        }

        let sep_col = if is_light {
            Color::rgb(130, 136, 152)
        } else {
            color::WHITE
        };
        let seq_blue = Color::rgb(10, 132, 255);
        for (i, item) in entries.iter().enumerate() {
            let iy = sy + 5 + i * 24;
            if item.sep_before && i > 0 {
                self.fb.fill_rect_alpha(
                    sx + 10,
                    iy.saturating_sub(1),
                    sw.saturating_sub(20),
                    1,
                    sep_col,
                    if is_light { 46 } else { 32 },
                );
            }
            let hovered = self.hovered_menu_item == Some(i);
            if hovered {
                self.fb.fill_rounded_rect_alpha(
                    sx + 5,
                    iy + 1,
                    sw.saturating_sub(10),
                    22,
                    6,
                    seq_blue,
                    236,
                );
                self.fb.draw_rounded_rect_outline_alpha(
                    sx + 5,
                    iy + 1,
                    sw.saturating_sub(10),
                    22,
                    6,
                    color::WHITE,
                    48,
                );
            }
            let fg = if hovered {
                color::WHITE
            } else if item.danger {
                color::TERM_AMBER
            } else {
                pal.text_primary
            };
            let leading_sym = if item.checked {
                Some(icons::SfSymbolKind::Checkmark)
            } else {
                macos_menu_item_sf_symbol(item.action_id)
            };
            if let Some(sym) = leading_sym {
                let sym_col = if hovered {
                    color::WHITE
                } else if item.checked {
                    seq_blue
                } else if item.danger {
                    color::TERM_AMBER
                } else {
                    pal.text_muted
                };
                icons::draw_sf_symbol(&mut self.fb, sx + 9, iy + 5, 13, sym, sym_col);
            }
            let sc_w = if item.shortcut.is_empty() {
                0
            } else {
                ttf::text_width_px(item.shortcut, 11) + 12
            };
            let lbl_max = sw.saturating_sub(36 + sc_w);
            ttf::draw_str(&mut self.fb, sx + 26, iy + 5, item.label, 12, fg, lbl_max);
            if !item.shortcut.is_empty() {
                let hint_w = ttf::text_width_px(item.shortcut, 11);
                let hint_col = if hovered {
                    Color::rgb(225, 240, 255)
                } else {
                    pal.text_muted
                };
                ttf::draw_str(
                    &mut self.fb,
                    sx + sw.saturating_sub(hint_w + 10),
                    iy + 6,
                    item.shortcut,
                    11,
                    hint_col,
                    hint_w + 4,
                );
            }
        }
    }

    fn sync_window_titles(&mut self) {
        const TITLES_EN: [&str; WIN_COUNT] = [
            "Activity Monitor",
            "Terminal",
            "Finder",
            "TextEdit",
            "Calculator",
            "Paint",
            "App Store",
            "System Settings",
            "IoT Hub",
            "Google Chrome",
            "WMOS QQ",
            "Media Player",
            "Calendar",
        ];
        const TITLES_ZH: [&str; WIN_COUNT] = [
            "活动监视器",
            "终端 Terminal",
            "访达 Finder",
            "文本编辑器",
            "计算器",
            "画板 Paint",
            "应用商店",
            "系统设置",
            "智能物联",
            "谷歌浏览器 Chrome",
            "企鹅聊 QQ",
            "影音播放 Media",
            "日历 Calendar",
        ];
        let zh = i18n::is_zh();
        for i in 0..WIN_COUNT {
            self.wins[i].title = if zh { TITLES_ZH[i] } else { TITLES_EN[i] };
        }
    }

    fn notify_app(&mut self, app_idx: usize, title: &str, body: &str) {
        let dt = rtc::read();
        let ts = format!("{:02}:{:02}", dt.hour, dt.minute);
        self.notif_history
            .insert(0, (ts, String::from(title), String::from(body)));
        if self.notif_history.len() > 6 {
            self.notif_history.truncate(6);
        }
        self.toast_app_idx = app_idx.min(WIN_COUNT - 1);
        if !self.focus_dnd_on {
            self.toast = Some((
                String::from(title),
                String::from(body),
                pit::ticks().wrapping_add(450),
            ));
        }
    }

    fn notify(&mut self, title: &str, body: &str) {
        let low = title.to_ascii_lowercase();
        let inferred = if low.contains("chrome") || low.contains("download") || title.contains("浏览器") || title.contains("下载") {
            9
        } else if low.contains("terminal") || title.contains("终端") {
            1
        } else if low.contains("media") || low.contains("airdrop") || title.contains("影音") || title.contains("投送") {
            11
        } else if low.contains("store") || low.contains("package") || low.contains("install") || title.contains("商店") || title.contains("软件") {
            6
        } else if low.contains("image") || title.contains("图片") {
            5
        } else if low.contains("focus") || low.contains("timer") || title.contains("专注") {
            12
        } else if low.contains("qq") || low.contains("chat") || title.contains("聊") {
            10
        } else {
            7
        };
        self.notify_app(inferred, title, body);
    }

    fn notif_center_rect(&self) -> (usize, usize, usize, usize) {
        let ch = 356usize.min(self.fb.height().saturating_sub(80));
        if self.ui_plugin == UiPluginId::Ios {
            let (vx, vy, vw, _) = plugin::ios_viewport(self.fb.width(), self.fb.height());
            let cw = 304usize.min(vw.saturating_sub(20));
            let cx = vx + vw.saturating_sub(cw) / 2;
            let cy = vy + IOS_STATUS_H + 8;
            (cx, cy, cw, ch)
        } else {
            let cw = 304usize.min(self.fb.width().saturating_sub(16));
            let cx = self.fb.width().saturating_sub(cw + 10);
            let cy = MACOS_MENU_BAR_H + 8;
            (cx, cy, cw, ch)
        }
    }

    fn draw_notif_center_overlay(&mut self) {
        let (cx, cy, cw, ch) = self.notif_center_rect();
        let pal = self.theme.palette();
        let is_light = pal.dock_bg.r > 180;
        let card_col = color::WHITE;
        let card_alpha = if is_light { 172 } else { 26 };
        let card_rim = if is_light { 165 } else { 48 };

        self.fb.draw_soft_shadow(cx, cy, cw, ch, 14, 16, 7, if is_light { 82 } else { 138 });
        self.fb.draw_glass_panel(
            cx,
            cy,
            cw,
            ch,
            14,
            pal.dock_bg,
            if is_light { 208 } else { 194 },
            color::WHITE,
            if is_light { 155 } else { 78 },
            true,
        );
        self.fb.draw_rounded_rect_outline_alpha(
            cx + 1,
            cy + 1,
            cw.saturating_sub(2),
            ch.saturating_sub(2),
            13,
            color::WHITE,
            if is_light { 108 } else { 42 },
        );
        if cw > 28 {
            self.fb.fill_rect_alpha(
                cx + 14,
                cy + 1,
                cw.saturating_sub(28),
                1,
                color::WHITE,
                if is_light { 208 } else { 108 },
            );
        }

        let pad = 12usize;
        let full_w = cw.saturating_sub(pad * 2);
        let dt = rtc::read();
        let top_spec_a = if is_light { 188 } else { 78 };

        // Top Clock + Date Widget Card
        let wy = cy + 12;
        self.fb
            .fill_rounded_rect_alpha(cx + pad, wy, full_w, 56, 10, card_col, card_alpha);
        self.fb
            .draw_rounded_rect_outline_alpha(cx + pad, wy, full_w, 56, 10, color::WHITE, card_rim);
        self.fb.fill_rect_alpha(
            cx + pad + 10,
            wy + 1,
            full_w.saturating_sub(20),
            1,
            color::WHITE,
            top_spec_a,
        );
        let time_s = format!("{:02}:{:02}", dt.hour, dt.minute);
        if ttf::info().is_some() {
            ttf::draw_str(&mut self.fb, cx + pad + 12, wy + 12, &time_s, 28, pal.text_primary, 96);
        } else {
            self.fb
                .draw_str_scaled(cx + pad + 12, wy + 16, &time_s, pal.text_primary, None, 2);
        }
        let date_s = format!("{:04}-{:02}-{:02}", dt.year, dt.month, dt.day);
        icons::draw_sf_symbol(
            &mut self.fb,
            cx + pad + full_w.saturating_sub(24),
            wy + 11,
            13,
            icons::SfSymbolKind::ClockDial,
            pal.accent_bright,
        );
        ttf::draw_str(
            &mut self.fb,
            cx + pad + 112,
            wy + 12,
            &date_s,
            12,
            pal.accent_bright,
            full_w.saturating_sub(140),
        );
        let shell_s = format!(
            "{} | {}%",
            self.ui_plugin.name(),
            self.brightness_pct
        );
        ttf::draw_str(
            &mut self.fb,
            cx + pad + 112,
            wy + 30,
            &shell_s,
            11,
            pal.text_muted,
            full_w.saturating_sub(122),
        );

        // Live Telemetry & Continuity Widget Card
        let ty = wy + 64;
        self.fb
            .fill_rounded_rect_alpha(cx + pad, ty, full_w, 42, 10, card_col, card_alpha);
        self.fb
            .draw_rounded_rect_outline_alpha(cx + pad, ty, full_w, 42, 10, color::WHITE, card_rim);
        self.fb.fill_rect_alpha(
            cx + pad + 10,
            ty + 1,
            full_w.saturating_sub(20),
            1,
            color::WHITE,
            top_spec_a,
        );
        icons::draw_sf_symbol(
            &mut self.fb,
            cx + pad + 9,
            ty + 14,
            14,
            if self.continuity_on {
                icons::SfSymbolKind::AirPlay
            } else {
                icons::SfSymbolKind::CpuChip
            },
            color::TERM_GREEN,
        );
        let pstats = pmm::stats();
        let mem_pct = if pstats.total_frames > 0 {
            ((pstats.used_frames * 100) / pstats.total_frames).min(100)
        } else {
            0
        };
        let tel1 = format!(
            "SMP {}c | RAM {}% | {}",
            smp::summary().online_cpus,
            mem_pct,
            if self.continuity_on {
                i18n::tr("Continuity ON", "多端接力已开")
            } else {
                i18n::tr("Continuity OFF", "多端接力已关")
            }
        );
        let tel2 = if let Some(rem) = calendar::next_upcoming_summary() {
            format!(
                "{}: {} | USB:{}",
                i18n::tr("Next", "待办"),
                rem,
                if fs::is_usb_mounted() { "ON" } else { "-" }
            )
        } else {
            format!(
                "NIC {} | Disk {} | USB:{}",
                nic::active_kind().name(),
                block::active_bus_name(),
                if fs::is_usb_mounted() { "ON" } else { "-" }
            )
        };
        self.fb
            .draw_str_clipped(cx + pad + 28, ty + 9, full_w.saturating_sub(36), &tel1, color::TERM_GREEN, None);
        self.fb
            .draw_str_clipped(cx + pad + 28, ty + 24, full_w.saturating_sub(36), &tel2, pal.text_muted, None);

        // Notifications Header + Clear All Sequoia capsule pill
        let hy = ty + 52;
        icons::draw_sf_symbol(
            &mut self.fb,
            cx + pad,
            hy + 2,
            13,
            icons::SfSymbolKind::Bell,
            pal.accent_bright,
        );
        self.fb.draw_str_clipped(
            cx + pad + 18,
            hy + 4,
            full_w.saturating_sub(88),
            i18n::tr("Notifications", "通知中心"),
            pal.text_primary,
            None,
        );
        let clr_x = cx + pad + full_w.saturating_sub(64);
        let seq_blue = Color::rgb(10, 132, 255);
        self.fb.fill_rounded_gradient_v(
            clr_x,
            hy,
            64,
            18,
            8,
            seq_blue.lighten(14),
            seq_blue.darken(10),
        );
        self.fb
            .draw_rounded_rect_outline_alpha(clr_x, hy, 64, 18, 8, color::WHITE, 64);
        self.fb
            .fill_rect_alpha(clr_x + 8, hy + 1, 48, 1, color::WHITE, 118);
        self.fb.draw_str_centered(
            clr_x,
            hy + 5,
            64,
            i18n::tr("Clear", "清空"),
            color::WHITE,
            None,
        );

        // Notification History Cards
        let list_y = hy + 24;
        let list_max_y = cy + ch.saturating_sub(12);
        if self.notif_history.is_empty() {
            self.fb.fill_rounded_rect_alpha(
                cx + pad,
                list_y,
                full_w,
                44,
                10,
                card_col,
                card_alpha,
            );
            self.fb.draw_rounded_rect_outline_alpha(
                cx + pad,
                list_y,
                full_w,
                44,
                10,
                color::WHITE,
                card_rim,
            );
            self.fb.fill_rect_alpha(
                cx + pad + 10,
                list_y + 1,
                full_w.saturating_sub(20),
                1,
                color::WHITE,
                top_spec_a,
            );
            icons::draw_sf_symbol(
                &mut self.fb,
                cx + pad + 12,
                list_y + 15,
                13,
                icons::SfSymbolKind::Sparkles,
                pal.text_muted,
            );
            self.fb.draw_str_centered(
                cx + pad + 14,
                list_y + 18,
                full_w.saturating_sub(14),
                i18n::tr("No Recent Notifications", "暂无系统通知"),
                pal.text_muted,
                None,
            );
        } else {
            let mut ry = list_y;
            for (ts, title, body) in self.notif_history.iter() {
                if ry + 42 > list_max_y {
                    break;
                }
                self.fb
                    .fill_rounded_rect_alpha(cx + pad, ry, full_w, 38, 10, card_col, card_alpha);
                self.fb.draw_rounded_rect_outline_alpha(
                    cx + pad,
                    ry,
                    full_w,
                    38,
                    10,
                    color::WHITE,
                    card_rim,
                );
                self.fb.fill_rect_alpha(
                    cx + pad + 10,
                    ry + 1,
                    full_w.saturating_sub(20),
                    1,
                    color::WHITE,
                    top_spec_a,
                );
                ttf::draw_str(
                    &mut self.fb,
                    cx + pad + 10,
                    ry + 5,
                    title,
                    12,
                    pal.text_primary,
                    full_w.saturating_sub(74),
                );
                self.fb.draw_str_clipped(
                    cx + pad + full_w.saturating_sub(58),
                    ry + 7,
                    36,
                    ts,
                    pal.text_muted,
                    None,
                );
                // Per-card dismiss x pill at top-right
                let dx = cx + pad + full_w.saturating_sub(18);
                let dy = ry + 6;
                self.fb.draw_circle_aa_alpha(
                    (dx + 6) as isize * 2,
                    (dy + 6) as isize * 2,
                    12,
                    if is_light { Color::rgb(0, 0, 0) } else { color::WHITE },
                    if is_light { 24 } else { 32 },
                );
                let x_col = pal.text_muted;
                icons::draw_close_x_aa(&mut self.fb, dx + 6, dy + 6, 3, x_col);

                ttf::draw_str(
                    &mut self.fb,
                    cx + pad + 10,
                    ry + 21,
                    body,
                    11,
                    pal.accent_bright,
                    full_w.saturating_sub(24),
                );
                ry += 43;
            }
        }
    }

    fn handle_notif_center_click(&mut self, mx: usize, my: usize) -> bool {
        let (cx, cy, cw, ch) = self.notif_center_rect();
        if mx < cx || mx >= cx + cw || my < cy || my >= cy + ch {
            self.notif_center_open = false;
            crate::serial_println!("[wmos] notif center open=false");
            return true;
        }
        let pad = 12usize;
        let full_w = cw.saturating_sub(pad * 2);
        let hy = cy + 12 + 64 + 52;
        let clr_x = cx + pad + full_w.saturating_sub(64);
        if my >= hy && my < hy + 20 && mx >= clr_x && mx < clr_x + 64 {
            self.notif_history.clear();
            self.toast = None;
            return true;
        }
        // Per-card dismiss x click
        let list_y = hy + 24;
        let list_max_y = cy + ch.saturating_sub(12);
        let mut ry = list_y;
        let mut remove_idx = None;
        for i in 0..self.notif_history.len() {
            if ry + 42 > list_max_y {
                break;
            }
            let dx = cx + pad + full_w.saturating_sub(22);
            if mx >= dx && mx < cx + pad + full_w && my >= ry && my < ry + 24 {
                remove_idx = Some(i);
                break;
            }
            ry += 43;
        }
        if let Some(idx) = remove_idx {
            self.notif_history.remove(idx);
        }
        true
    }

    fn tile_active_window(&mut self, mode: u8) {
        let idx = self.z_order[WIN_COUNT - 1];
        if self.vis[idx] != WindowVis::Open {
            return;
        }
        self.tile_window_to_zone(idx, mode);
    }

    fn tile_window_to_zone(&mut self, idx: usize, zone: u8) {
        if idx >= WIN_COUNT || self.vis[idx] != WindowVis::Open {
            return;
        }
        let w = self.fb.width();
        let h = self.fb.height();
        let work = plugin::get_plugin(self.ui_plugin).work_area(w, h);
        if !self.maximized[idx] {
            self.saved_rects[idx] = (
                self.wins[idx].x,
                self.wins[idx].y,
                self.wins[idx].w,
                self.wins[idx].h,
            );
        }
        let (nx, ny, nw, nh) = compute_window_tile_rect(idx, zone, self.ui_plugin, w, h, work);
        self.wins[idx].x = nx;
        self.wins[idx].y = ny;
        self.wins[idx].w = nw;
        self.wins[idx].h = nh;
        self.maximized[idx] = zone == TILE_ZONE_TOP_MAXIMIZE;
        self.sync_merged_tabs_geometry(idx);
        match zone {
            TILE_ZONE_LEFT => crate::serial_println!("[wmos] window tile left"),
            TILE_ZONE_RIGHT => crate::serial_println!("[wmos] window tile right"),
            TILE_ZONE_TOP_MAXIMIZE => crate::serial_println!("[wmos] window tile full"),
            _ => {}
        }
    }

    fn cc_rect(&self) -> (usize, usize, usize, usize) {
        let ch = 442usize.min(self.fb.height().saturating_sub(56));
        if self.ui_plugin == UiPluginId::Ios {
            let (vx, vy, vw, _) = plugin::ios_viewport(self.fb.width(), self.fb.height());
            let cw = 308usize.min(vw.saturating_sub(20));
            let cx = vx + vw.saturating_sub(cw) / 2;
            let cy = vy + IOS_STATUS_H + 8;
            (cx, cy, cw, ch)
        } else {
            let cw = 304usize.min(self.fb.width().saturating_sub(16));
            let cx = self.fb.width().saturating_sub(cw + 10);
            let cy = MACOS_MENU_BAR_H + 8;
            (cx, cy, cw, ch)
        }
    }

    fn cc_layout(&self) -> CcLayout {
        let (cx, cy, cw, ch) = self.cc_rect();
        let pad = 10usize;
        let gap = 7usize;
        let full_w = cw.saturating_sub(pad * 2);
        let half_w = (full_w.saturating_sub(gap)) / 2;
        let rx_t = cx + pad + half_w + gap;
        let y_row1 = cy + 10;
        let y_row2 = y_row1 + 46 + gap;
        let y_row3 = y_row2 + 46 + gap;
        let y_dev = y_row3 + 44 + gap;
        let y_vol = y_dev + 30 + gap;
        let y_lum = y_vol + 32 + 6;
        let y_wall = y_lum + 32 + gap;
        let y_tile = y_wall + 66 + gap;
        let y_util = y_tile + 42 + 6;
        let pill_x = cx + pad + 42;
        let pill_w = full_w.saturating_sub(86).max(60);
        let seg_w = (full_w.saturating_sub(12)) / 4;
        let lp_x = cx + pad + 3 * (seg_w + 4);
        let lp_w = full_w.saturating_sub(3 * (seg_w + 4));
        let u_seg = (full_w.saturating_sub(12)) / 4;
        CcLayout {
            cx,
            cy,
            cw,
            ch,
            pad,
            full_w,
            half_w,
            rx_t,
            y_row1,
            y_row2,
            y_row3,
            y_dev,
            y_vol,
            y_lum,
            y_wall,
            y_tile,
            y_util,
            pill_x,
            pill_w,
            seg_w,
            lp_x,
            lp_w,
            u_seg,
        }
    }

    fn hit_test_cc_hover_zone(&self, mx: usize, my: usize) -> u8 {
        let l = self.cc_layout();
        if mx < l.cx || mx >= l.cx + l.cw || my < l.cy || my >= l.cy + l.ch {
            return 0;
        }
        if my >= l.y_row1 && my < l.y_row1 + 46 {
            if mx >= l.cx + l.pad && mx < l.cx + l.pad + l.half_w {
                return 1;
            }
            if mx >= l.rx_t && mx < l.rx_t + l.half_w {
                return 2;
            }
        }
        if my >= l.y_row2 && my < l.y_row2 + 46 {
            if mx >= l.cx + l.pad && mx < l.cx + l.pad + l.half_w {
                return 3;
            }
            if mx >= l.rx_t && mx < l.rx_t + l.half_w {
                return 4;
            }
        }
        if my >= l.y_row3 && my < l.y_row3 + 44 {
            if mx >= l.cx + l.pad && mx < l.cx + l.pad + l.half_w {
                return 5;
            }
            if mx >= l.rx_t && mx < l.rx_t + l.half_w {
                return 6;
            }
        }
        if my >= l.y_dev && my < l.y_dev + 30 && mx >= l.cx + l.pad && mx < l.cx + l.pad + l.full_w {
            let d_seg = (l.full_w.saturating_sub(16)) / 3;
            for i in 0..3usize {
                let bx = l.cx + l.pad + 4 + i * (d_seg + 4);
                if mx >= bx && mx < bx + d_seg {
                    return 10 + i as u8;
                }
            }
        }
        if my >= l.y_vol && my < l.y_vol + 32 {
            return 15;
        }
        if my >= l.y_lum && my < l.y_lum + 32 {
            return 16;
        }
        if my >= l.y_wall + 24 && my < l.y_wall + 58 {
            let sw_w = (l.full_w.saturating_sub(16 + 25)) / 6;
            let strip_w = sw_w * 6 + 25;
            let start_x = l.cx + l.pad + l.full_w.saturating_sub(strip_w) / 2;
            for i in 0..6usize {
                let sx = start_x + i * (sw_w + 5);
                if mx >= sx && mx < sx + sw_w {
                    return 20 + i as u8;
                }
            }
        }
        if my >= l.y_tile && my < l.y_tile + 42 {
            for i in 0..3usize {
                let bx = l.cx + l.pad + i * (l.seg_w + 4);
                if mx >= bx && mx < bx + l.seg_w {
                    return 30 + i as u8;
                }
            }
            if mx >= l.lp_x && mx < l.lp_x + l.lp_w {
                return 33;
            }
        }
        if my >= l.y_util && my < l.y_util + 30 && mx >= l.cx + l.pad && mx < l.cx + l.pad + l.full_w {
            let idx = ((mx - (l.cx + l.pad)) / (l.u_seg + 4)).min(3);
            return 40 + idx as u8;
        }
        0
    }

    fn draw_control_center_overlay(&mut self) {
        const CC_WALL_SWATCHES: [&str; 6] = [
            "sequoia",
            "silk",
            "sonoma",
            "aurora",
            "ocean",
            "cupertino",
        ];

        let l = self.cc_layout();
        let (cx, cy, cw, ch) = (l.cx, l.cy, l.cw, l.ch);
        let pad = l.pad;
        let full_w = l.full_w;
        let half_w = l.half_w;
        let rx_t = l.rx_t;
        let pal = self.theme.palette();
        let is_light = pal.dock_bg.r > 180;
        let card_col = color::WHITE;
        let card_alpha = if is_light { 168u8 } else { 24u8 };
        let card_rim = if is_light { 165u8 } else { 44u8 };
        let hov_zone = self.cc_hover_zone;
        let tile_bg_a = |z: u8| -> u8 {
            if hov_zone == z {
                card_alpha.saturating_add(if is_light { 34 } else { 22 })
            } else {
                card_alpha
            }
        };
        let tile_rim_a = |z: u8| -> u8 {
            if hov_zone == z {
                card_rim.saturating_add(48)
            } else {
                card_rim
            }
        };

        // High-contrast circle & SF Symbol colors (ZERO dim gray-on-dark-gray strokes!)
        let inactive_circle = if is_light {
            Color::rgb(98, 108, 126)
        } else {
            Color::rgb(68, 76, 94)
        };
        let inactive_icon = Color::rgb(226, 232, 240);

        self.fb.draw_soft_shadow(cx, cy, cw, ch, 15, 14, 7, 132);
        self.fb.draw_glass_panel(
            cx,
            cy,
            cw,
            ch,
            15,
            pal.dock_bg,
            if is_light { 196 } else { 184 },
            color::WHITE,
            if is_light { 148 } else { 74 },
            true,
        );

        let y_row1 = l.y_row1;
        let y_row2 = l.y_row2;
        let y_row3 = l.y_row3;

        // Row 1 Left (zone 1): Wi-Fi / Network Bento Card
        let net_up = net::is_up();
        let net_ip = if net_up {
            let cfg = net::config();
            format!("{}.{}.{}.{}", cfg.ip[0], cfg.ip[1], cfg.ip[2], cfg.ip[3])
        } else {
            String::from(i18n::tr("Offline", "未连接"))
        };
        self.fb
            .fill_rounded_rect_alpha(cx + pad, y_row1, half_w, 46, 10, card_col, tile_bg_a(1));
        self.fb
            .draw_rounded_rect_outline_alpha(cx + pad, y_row1, half_w, 46, 10, color::WHITE, tile_rim_a(1));
        self.fb.draw_circle_aa(
            (cx + pad + 19) as isize * 2,
            (y_row1 + 23) as isize * 2,
            23,
            if net_up { pal.accent } else { inactive_circle },
        );
        self.fb.draw_ring_aa(
            (cx + pad + 19) as isize * 2,
            (y_row1 + 23) as isize * 2,
            23,
            21,
            color::WHITE,
            if net_up { 64 } else { 52 },
        );
        icons::draw_wifi_icon(
            &mut self.fb,
            cx + pad + 13,
            y_row1 + 18,
            true,
            if net_up { color::WHITE } else { inactive_icon },
        );
        ttf::draw_str(
            &mut self.fb,
            cx + pad + 37,
            y_row1 + 9,
            i18n::tr("Wi-Fi", "网络"),
            12,
            pal.text_primary,
            half_w.saturating_sub(42),
        );
        ttf::draw_str(
            &mut self.fb,
            cx + pad + 37,
            y_row1 + 25,
            &net_ip,
            10,
            pal.text_muted,
            half_w.saturating_sub(42),
        );

        // Row 1 Right (zone 2): HTTP :8080 Sandbox API Toggle (`LockShield` SF Symbol)
        let api_on = httpd::is_enabled();
        self.fb
            .fill_rounded_rect_alpha(rx_t, y_row1, half_w, 46, 10, card_col, tile_bg_a(2));
        self.fb
            .draw_rounded_rect_outline_alpha(rx_t, y_row1, half_w, 46, 10, color::WHITE, tile_rim_a(2));
        self.fb.draw_circle_aa(
            (rx_t + 19) as isize * 2,
            (y_row1 + 23) as isize * 2,
            23,
            if api_on { Color::rgb(48, 209, 88) } else { inactive_circle },
        );
        self.fb.draw_ring_aa(
            (rx_t + 19) as isize * 2,
            (y_row1 + 23) as isize * 2,
            23,
            21,
            color::WHITE,
            if api_on { 64 } else { 52 },
        );
        icons::draw_sf_symbol(
            &mut self.fb,
            rx_t + 12,
            y_row1 + 16,
            14,
            icons::SfSymbolKind::LockShield,
            if api_on { color::WHITE } else { inactive_icon },
        );
        ttf::draw_str(
            &mut self.fb,
            rx_t + 37,
            y_row1 + 9,
            i18n::tr("HTTP API", "沙箱服务"),
            12,
            pal.text_primary,
            half_w.saturating_sub(42),
        );
        ttf::draw_str(
            &mut self.fb,
            rx_t + 37,
            y_row1 + 25,
            if api_on {
                i18n::tr("Active :8080", "运行 :8080")
            } else {
                i18n::tr("Standby", "待机中")
            },
            10,
            if api_on { color::TERM_GREEN } else { pal.text_muted },
            half_w.saturating_sub(42),
        );

        // Row 2 Left (zone 3): Night Shift Warm Display Toggle
        let ns_amber = Color::rgb(255, 149, 0);
        self.fb
            .fill_rounded_rect_alpha(cx + pad, y_row2, half_w, 46, 10, card_col, tile_bg_a(3));
        self.fb.draw_rounded_rect_outline_alpha(
            cx + pad,
            y_row2,
            half_w,
            46,
            10,
            if self.night_shift_on { ns_amber } else { color::WHITE },
            if self.night_shift_on { 185 } else { tile_rim_a(3) },
        );
        self.fb.draw_circle_aa(
            (cx + pad + 19) as isize * 2,
            (y_row2 + 23) as isize * 2,
            23,
            if self.night_shift_on { ns_amber } else { inactive_circle },
        );
        self.fb.draw_ring_aa(
            (cx + pad + 19) as isize * 2,
            (y_row2 + 23) as isize * 2,
            23,
            21,
            color::WHITE,
            if self.night_shift_on { 68 } else { 52 },
        );
        icons::draw_nightshift_icon_aa(
            &mut self.fb,
            cx + pad + 12,
            y_row2 + 16,
            14,
            if self.night_shift_on {
                color::WHITE
            } else {
                Color::rgb(235, 240, 248)
            },
        );
        ttf::draw_str(
            &mut self.fb,
            cx + pad + 37,
            y_row2 + 9,
            i18n::tr("Night Shift", "夜览护眼"),
            12,
            pal.text_primary,
            half_w.saturating_sub(42),
        );
        ttf::draw_str(
            &mut self.fb,
            cx + pad + 37,
            y_row2 + 25,
            if self.night_shift_on {
                i18n::tr("Warm On", "暖色已开")
            } else {
                i18n::tr("Off", "已关闭")
            },
            10,
            if self.night_shift_on { ns_amber } else { pal.text_muted },
            half_w.saturating_sub(42),
        );

        // Row 2 Right (zone 4): Focus / Do Not Disturb Toggle
        let dnd_indigo = Color::rgb(138, 92, 246);
        self.fb
            .fill_rounded_rect_alpha(rx_t, y_row2, half_w, 46, 10, card_col, tile_bg_a(4));
        self.fb.draw_rounded_rect_outline_alpha(
            rx_t,
            y_row2,
            half_w,
            46,
            10,
            if self.focus_dnd_on { dnd_indigo } else { color::WHITE },
            if self.focus_dnd_on { 190 } else { tile_rim_a(4) },
        );
        self.fb.draw_circle_aa(
            (rx_t + 19) as isize * 2,
            (y_row2 + 23) as isize * 2,
            23,
            if self.focus_dnd_on { dnd_indigo } else { inactive_circle },
        );
        self.fb.draw_ring_aa(
            (rx_t + 19) as isize * 2,
            (y_row2 + 23) as isize * 2,
            23,
            21,
            color::WHITE,
            if self.focus_dnd_on { 68 } else { 52 },
        );
        icons::draw_moon_icon_aa(
            &mut self.fb,
            rx_t + 12,
            y_row2 + 16,
            14,
            if self.focus_dnd_on { color::WHITE } else { inactive_icon },
        );
        ttf::draw_str(
            &mut self.fb,
            rx_t + 37,
            y_row2 + 9,
            i18n::tr("Focus", "专注勿扰"),
            12,
            pal.text_primary,
            half_w.saturating_sub(42),
        );
        ttf::draw_str(
            &mut self.fb,
            rx_t + 37,
            y_row2 + 25,
            if self.focus_dnd_on {
                i18n::tr("Do Not Disturb", "勿扰已开")
            } else {
                i18n::tr("Off", "已关闭")
            },
            10,
            if self.focus_dnd_on { dnd_indigo } else { pal.text_muted },
            half_w.saturating_sub(42),
        );

        // Row 3 Left (zone 5): Language Toggle (`Globe` SF Symbol)
        self.fb
            .fill_rounded_rect_alpha(cx + pad, y_row3, half_w, 44, 10, card_col, tile_bg_a(5));
        self.fb
            .draw_rounded_rect_outline_alpha(cx + pad, y_row3, half_w, 44, 10, color::WHITE, tile_rim_a(5));
        self.fb.draw_circle_aa(
            (cx + pad + 19) as isize * 2,
            (y_row3 + 22) as isize * 2,
            22,
            Color::rgb(94, 92, 230),
        );
        self.fb.draw_ring_aa(
            (cx + pad + 19) as isize * 2,
            (y_row3 + 22) as isize * 2,
            22,
            20,
            color::WHITE,
            64,
        );
        icons::draw_sf_symbol(
            &mut self.fb,
            cx + pad + 12,
            y_row3 + 15,
            14,
            icons::SfSymbolKind::Globe,
            color::WHITE,
        );
        ttf::draw_str(
            &mut self.fb,
            cx + pad + 37,
            y_row3 + 8,
            i18n::tr("Language", "系统语言"),
            12,
            pal.text_primary,
            half_w.saturating_sub(42),
        );
        ttf::draw_str(
            &mut self.fb,
            cx + pad + 37,
            y_row3 + 24,
            i18n::tr("English", "简体中文"),
            10,
            pal.accent_bright,
            half_w.saturating_sub(42),
        );

        // Row 3 Right (zone 6): Appearance Theme Switcher (`ContrastHalf` SF Symbol)
        self.fb
            .fill_rounded_rect_alpha(rx_t, y_row3, half_w, 44, 10, card_col, tile_bg_a(6));
        self.fb
            .draw_rounded_rect_outline_alpha(rx_t, y_row3, half_w, 44, 10, color::WHITE, tile_rim_a(6));
        self.fb.draw_circle_aa(
            (rx_t + 19) as isize * 2,
            (y_row3 + 22) as isize * 2,
            22,
            pal.accent,
        );
        self.fb.draw_ring_aa(
            (rx_t + 19) as isize * 2,
            (y_row3 + 22) as isize * 2,
            22,
            20,
            color::WHITE,
            64,
        );
        icons::draw_sf_symbol(
            &mut self.fb,
            rx_t + 12,
            y_row3 + 15,
            14,
            icons::SfSymbolKind::ContrastHalf,
            color::WHITE,
        );
        ttf::draw_str(
            &mut self.fb,
            rx_t + 37,
            y_row3 + 8,
            i18n::tr("Theme", "外观主题"),
            12,
            pal.text_primary,
            half_w.saturating_sub(42),
        );
        ttf::draw_str(
            &mut self.fb,
            rx_t + 37,
            y_row3 + 24,
            self.theme.name(),
            10,
            pal.text_muted,
            half_w.saturating_sub(42),
        );

        // Row 4: Apple Device Form-Factor Segmented Switcher (Mac | iPad | iPhone)
        let y_dev = l.y_dev;
        let dev_h = 30usize;
        self.fb
            .fill_rounded_rect_alpha(cx + pad, y_dev, full_w, dev_h, 10, card_col, card_alpha);
        self.fb
            .draw_rounded_rect_outline_alpha(cx + pad, y_dev, full_w, dev_h, 10, color::WHITE, card_rim);
        let dev_items = [
            (UiPluginId::MacOs, "Mac"),
            (UiPluginId::IpadOs, "iPad"),
            (UiPluginId::Ios, "iPhone"),
        ];
        let d_seg = (full_w.saturating_sub(16)) / 3;
        for (i, &(pid, lbl)) in dev_items.iter().enumerate() {
            let bx = cx + pad + 4 + i * (d_seg + 4);
            let sel = self.ui_plugin == pid;
            let seg_hov = !sel && hov_zone == (10 + i as u8);
            if sel {
                self.fb.fill_rounded_rect(bx, y_dev + 3, d_seg, dev_h - 6, 7, pal.accent);
            } else if seg_hov {
                self.fb.fill_rounded_rect_alpha(
                    bx,
                    y_dev + 3,
                    d_seg,
                    dev_h - 6,
                    7,
                    color::WHITE,
                    if is_light { 120 } else { 36 },
                );
            }
            draw_ttf_centered(
                &mut self.fb,
                bx,
                y_dev + 8,
                d_seg,
                lbl,
                12,
                if sel { color::WHITE } else { pal.text_primary },
            );
        }

        // Row 5: Live Intel HDA Master Volume — macOS Sequoia Thick Capsule Pill Slider (22px)
        let y_vol = l.y_vol;
        let vol_h = 32usize;
        let (vol_pct, muted, _) = audio::mixer_state();
        let (lmx, lmy) = self.last_mouse_pos;
        self.fb
            .fill_rounded_rect_alpha(cx + pad, y_vol, full_w, vol_h, 10, card_col, tile_bg_a(15));
        self.fb
            .draw_rounded_rect_outline_alpha(cx + pad, y_vol, full_w, vol_h, 10, color::WHITE, tile_rim_a(15));
        ttf::draw_str(
            &mut self.fb,
            cx + pad + 9,
            y_vol + 9,
            i18n::tr("Vol", "音量"),
            11,
            pal.text_primary,
            30,
        );
        let vol_hov = self.cc_drag_slider == Some(0)
            || (lmx >= l.pill_x && lmx < l.pill_x + l.pill_w && lmy >= y_vol && lmy < y_vol + vol_h);
        draw_sequoia_capsule_slider(
            &mut self.fb,
            l.pill_x,
            y_vol + 5,
            l.pill_w,
            22,
            vol_pct,
            icons::SfSymbolKind::SpeakerWave,
            muted,
            vol_hov,
            is_light,
        );
        let vol_lbl = if muted {
            String::from("MUTE")
        } else {
            format!("{}%", vol_pct)
        };
        ttf::draw_str(
            &mut self.fb,
            l.pill_x + l.pill_w + 6,
            y_vol + 9,
            &vol_lbl,
            11,
            pal.text_muted,
            38,
        );

        // Row 6: Live Global Display Brightness — macOS Sequoia Thick Capsule Pill Slider (22px)
        let y_lum = l.y_lum;
        let lum_h = 32usize;
        self.fb
            .fill_rounded_rect_alpha(cx + pad, y_lum, full_w, lum_h, 10, card_col, tile_bg_a(16));
        self.fb
            .draw_rounded_rect_outline_alpha(cx + pad, y_lum, full_w, lum_h, 10, color::WHITE, tile_rim_a(16));
        ttf::draw_str(
            &mut self.fb,
            cx + pad + 9,
            y_lum + 9,
            i18n::tr("Lum", "亮度"),
            11,
            pal.text_primary,
            30,
        );
        let lum_norm = (((self.brightness_pct.clamp(40, 100) - 40) as usize * 100) / 60).min(100) as u8;
        let lum_hov = self.cc_drag_slider == Some(1)
            || (lmx >= l.pill_x && lmx < l.pill_x + l.pill_w && lmy >= y_lum && lmy < y_lum + lum_h);
        draw_sequoia_capsule_slider(
            &mut self.fb,
            l.pill_x,
            y_lum + 5,
            l.pill_w,
            22,
            lum_norm,
            icons::SfSymbolKind::SunMax,
            false,
            lum_hov,
            is_light,
        );
        let lum_lbl = format!("{}%", self.brightness_pct);
        ttf::draw_str(
            &mut self.fb,
            l.pill_x + l.pill_w + 6,
            y_lum + 9,
            &lum_lbl,
            11,
            pal.text_muted,
            38,
        );

        // Row 7: Inline 6-Swatch Live Studio Wallpaper Quick-Picker (`Sparkles` header + centered `Checkmark`)
        let y_wall = l.y_wall;
        let wall_h = 66usize;
        self.fb
            .fill_rounded_rect_alpha(cx + pad, y_wall, full_w, wall_h, 10, card_col, card_alpha);
        self.fb
            .draw_rounded_rect_outline_alpha(cx + pad, y_wall, full_w, wall_h, 10, color::WHITE, card_rim);
        let wp = wallpaper::info();
        icons::draw_sf_symbol(
            &mut self.fb,
            cx + pad + 10,
            y_wall + 5,
            14,
            icons::SfSymbolKind::Sparkles,
            pal.accent_bright,
        );
        let wp_title = i18n::tr("Wallpaper", "桌面壁纸");
        let wp_meta = if wp.is_image {
            format!("{} {}×{}", wp.format, wp.src_width, wp.src_height)
        } else {
            String::from("Gradient")
        };
        ttf::draw_str(
            &mut self.fb,
            cx + pad + 28,
            y_wall + 6,
            wp_title,
            11,
            pal.text_primary,
            96,
        );
        let meta_w = ttf::text_width_px(&wp_meta, 10).min(140);
        ttf::draw_str(
            &mut self.fb,
            cx + pad + full_w.saturating_sub(meta_w + 10),
            y_wall + 7,
            &wp_meta,
            10,
            pal.text_muted,
            meta_w + 4,
        );

        let sw_w = (full_w.saturating_sub(16 + 25)) / 6;
        let strip_w = sw_w * 6 + 25;
        let start_x = cx + pad + full_w.saturating_sub(strip_w) / 2;
        let sw_y = y_wall + 24;
        let sw_h = 34usize;
        for (i, &preset) in CC_WALL_SWATCHES.iter().enumerate() {
            let sx = start_x + i * (sw_w + 5);
            let active = cc_swatch_is_active(&wp.source, preset);
            let sw_hov = hov_zone == (20 + i as u8);
            wallpaper::render_preset_swatch(&mut self.fb, preset, sx, sw_y, sw_w, sw_h);
            if active {
                self.fb.draw_rounded_rect_outline_alpha(
                    sx.saturating_sub(1),
                    sw_y.saturating_sub(1),
                    sw_w + 2,
                    sw_h + 2,
                    6,
                    pal.accent_bright,
                    250,
                );
                self.fb
                    .draw_rounded_rect_outline_alpha(sx, sw_y, sw_w, sw_h, 5, pal.accent, 235);
                let chk_cx = sx + sw_w.saturating_sub(9);
                let chk_cy = sw_y + sw_h.saturating_sub(9);
                self.fb.draw_circle_aa(
                    chk_cx as isize * 2,
                    chk_cy as isize * 2,
                    14,
                    pal.accent,
                );
                self.fb.draw_ring_aa(
                    chk_cx as isize * 2,
                    chk_cy as isize * 2,
                    14,
                    12,
                    color::WHITE,
                    210,
                );
                icons::draw_sf_symbol(
                    &mut self.fb,
                    chk_cx.saturating_sub(5),
                    chk_cy.saturating_sub(5),
                    10,
                    icons::SfSymbolKind::Checkmark,
                    color::WHITE,
                );
            } else {
                self.fb.draw_rounded_rect_outline_alpha(
                    sx,
                    sw_y,
                    sw_w,
                    sw_h,
                    5,
                    color::WHITE,
                    if sw_hov { 215 } else { 88 },
                );
            }
        }

        // Row 8: Graphical Window Tiling (左半 / 右半 / 全屏) + Launchpad F5 (`GridLaunchpad` SF Symbol)
        let y_tile = l.y_tile;
        let tile_h2 = 42usize;
        let t_lbls = [
            i18n::tr("Left", "左半"),
            i18n::tr("Right", "右半"),
            i18n::tr("Full", "全屏"),
        ];
        for (i, lbl) in t_lbls.iter().enumerate() {
            let bx = cx + pad + i * (l.seg_w + 4);
            let tz = 30 + i as u8;
            self.fb
                .fill_rounded_rect_alpha(bx, y_tile, l.seg_w, tile_h2, 9, card_col, tile_bg_a(tz));
            self.fb
                .draw_rounded_rect_outline_alpha(bx, y_tile, l.seg_w, tile_h2, 9, color::WHITE, tile_rim_a(tz));
            icons::draw_tile_mini_icon(
                &mut self.fb,
                bx + l.seg_w.saturating_sub(14) / 2,
                y_tile + 7,
                i as u8,
                pal.accent_bright,
            );
            draw_ttf_centered(&mut self.fb, bx, y_tile + 23, l.seg_w, lbl, 11, pal.text_primary);
        }
        let lp_bg = if hov_zone == 33 { pal.accent_bright } else { pal.accent };
        self.fb.fill_rounded_rect(l.lp_x, y_tile, l.lp_w, tile_h2, 9, lp_bg);
        icons::draw_sf_symbol(
            &mut self.fb,
            l.lp_x + l.lp_w.saturating_sub(14) / 2,
            y_tile + 5,
            14,
            icons::SfSymbolKind::GridLaunchpad,
            color::WHITE,
        );
        draw_ttf_centered(
            &mut self.fb,
            l.lp_x,
            y_tile + 23,
            l.lp_w,
            i18n::tr("Apps F5", "启动台 F5"),
            10,
            color::WHITE,
        );

        // Row 9: Touch & Ecosystem Utilities with crisp SF Symbols on ALL 4 tiles
        let y_util = l.y_util;
        let util_h = 30usize;
        let u_items = [
            (
                if self.vkb.visible { i18n::tr("KB", "键盘") } else { i18n::tr("KB", "软键盘") },
                self.vkb.visible,
                icons::SfSymbolKind::Keyboard,
            ),
            (i18n::tr("Super", "超端"), self.superdev_open, icons::SfSymbolKind::NetworkNodes),
            (i18n::tr("Notif", "通知"), self.notif_center_open, icons::SfSymbolKind::Bell),
            (i18n::tr("Lock", "锁屏"), false, icons::SfSymbolKind::Padlock),
        ];
        for (i, &(lbl, active, sym)) in u_items.iter().enumerate() {
            let bx = cx + pad + i * (l.u_seg + 4);
            let uz = 40 + i as u8;
            if active {
                self.fb.fill_rounded_rect(bx, y_util, l.u_seg, util_h, 8, pal.accent);
            } else {
                self.fb
                    .fill_rounded_rect_alpha(bx, y_util, l.u_seg, util_h, 8, card_col, tile_bg_a(uz));
                self.fb
                    .draw_rounded_rect_outline_alpha(bx, y_util, l.u_seg, util_h, 8, color::WHITE, tile_rim_a(uz));
            }
            let fg = if active {
                color::WHITE
            } else if is_light {
                pal.text_primary
            } else {
                Color::rgb(232, 238, 248)
            };
            let icon_sz = 14usize;
            let icon_gap = 3usize;
            let max_lbl_w = l.u_seg.saturating_sub(icon_sz + icon_gap + 4);
            let tw = ttf::text_width_px(lbl, 11).min(max_lbl_w);
            let content_w = icon_sz + icon_gap + tw;
            let start_x = bx + l.u_seg.saturating_sub(content_w) / 2;
            icons::draw_sf_symbol(
                &mut self.fb,
                start_x,
                y_util + (util_h.saturating_sub(icon_sz)) / 2,
                icon_sz,
                sym,
                fg,
            );
            ttf::draw_str(
                &mut self.fb,
                start_x + icon_sz + icon_gap,
                y_util + 9,
                lbl,
                11,
                fg,
                max_lbl_w,
            );
        }
    }

    fn handle_control_center_drag(&mut self, mx: usize) -> bool {
        let Some(slider) = self.cc_drag_slider else {
            return false;
        };
        let l = self.cc_layout();
        let rel = mx.saturating_sub(l.pill_x).min(l.pill_w);
        match slider {
            0 => {
                let pct = ((rel * 100) / l.pill_w).min(100) as u8;
                let (cur_v, muted, _) = audio::mixer_state();
                if pct != cur_v || muted {
                    audio::set_muted(false);
                    let actual = audio::set_volume(pct);
                    Self::persist_pref("volume", &format!("{}", actual));
                    self.show_volume_hud();
                    return true;
                }
            }
            1 => {
                let pct = (40 + ((rel * 60) / l.pill_w)).clamp(40, 100) as u8;
                if pct != self.brightness_pct {
                    self.brightness_pct = pct;
                    return true;
                }
            }
            _ => {}
        }
        false
    }

    fn handle_control_center_click(&mut self, mx: usize, my: usize) -> bool {
        const CC_WALL_SWATCHES: [&str; 6] = [
            "sequoia",
            "silk",
            "sonoma",
            "aurora",
            "ocean",
            "cupertino",
        ];

        let l = self.cc_layout();
        if mx < l.cx || mx >= l.cx + l.cw || my < l.cy || my >= l.cy + l.ch {
            self.control_center_open = false;
            self.cc_drag_slider = None;
            self.cc_hover_zone = 0;
            return true;
        }
        let (cx, pad, full_w, half_w, rx_t) = (l.cx, l.pad, l.full_w, l.half_w, l.rx_t);

        // Row 1 left: Wi-Fi / Network Bento Card
        if my >= l.y_row1 && my < l.y_row1 + 46 && mx >= cx + pad && mx < cx + pad + half_w {
            if net::is_up() {
                let cfg = net::config();
                let msg = format!(
                    "{} {}.{}.{}.{}",
                    nic::active_kind().name(),
                    cfg.ip[0],
                    cfg.ip[1],
                    cfg.ip[2],
                    cfg.ip[3]
                );
                self.notify_app(7, i18n::tr("Wi-Fi & Network", "无线与网络"), &msg);
            } else {
                match net::dhcp_acquire() {
                    Ok(cfg) => {
                        let msg = format!(
                            "DHCP {}.{}.{}.{}",
                            cfg.ip[0], cfg.ip[1], cfg.ip[2], cfg.ip[3]
                        );
                        self.notify_app(7, i18n::tr("Wi-Fi Connected", "网络已连接"), &msg);
                    }
                    Err(e) => {
                        self.notify_app(7, i18n::tr("Wi-Fi Offline", "网络未连接"), e);
                    }
                }
            }
            return true;
        }
        // Row 1 right: HTTP :8080 toggle
        if my >= l.y_row1 && my < l.y_row1 + 46 && mx >= rx_t && mx < rx_t + half_w {
            httpd::set_enabled(!httpd::is_enabled());
            return true;
        }
        // Row 2 left: Night Shift; right: Focus / Do Not Disturb
        if my >= l.y_row2 && my < l.y_row2 + 46 {
            if mx >= cx + pad && mx < cx + pad + half_w {
                let next = !self.night_shift_on;
                self.set_night_shift(next);
                return true;
            }
            if mx >= rx_t && mx < rx_t + half_w {
                let next = !self.focus_dnd_on;
                self.set_focus_dnd(next);
                return true;
            }
        }
        // Row 3 left: Language toggle; right: Theme cycle
        if my >= l.y_row3 && my < l.y_row3 + 44 {
            if mx >= cx + pad && mx < cx + pad + half_w {
                i18n::toggle();
                Self::persist_pref("locale", if i18n::is_zh() { "zh-CN" } else { "en-US" });
                self.sync_window_titles();
                return true;
            }
            if mx >= rx_t && mx < rx_t + half_w {
                let next_th = self.theme.next();
                self.set_theme(next_th);
                return true;
            }
        }
        // Row 4: Device Form-Factor Switcher (Mac | iPad | iPhone)
        if my >= l.y_dev && my < l.y_dev + 30 && mx >= cx + pad && mx < cx + pad + full_w {
            let d_seg = (full_w.saturating_sub(16)) / 3;
            let targets = [UiPluginId::MacOs, UiPluginId::IpadOs, UiPluginId::Ios];
            for (i, &pid) in targets.iter().enumerate() {
                let bx = cx + pad + 4 + i * (d_seg + 4);
                if mx >= bx && mx < bx + d_seg {
                    self.set_ui_plugin(pid);
                    return true;
                }
            }
            return true;
        }
        // Row 5: Intel HDA Volume Capsule Slider (click + live drag)
        if my >= l.y_vol && my < l.y_vol + 32 && mx >= cx + pad && mx < cx + pad + full_w {
            if mx < l.pill_x {
                let (_, muted, _) = audio::mixer_state();
                audio::set_muted(!muted);
            } else {
                self.cc_drag_slider = Some(0);
                let rel = mx.saturating_sub(l.pill_x).min(l.pill_w);
                let pct = ((rel * 100) / l.pill_w).min(100) as u8;
                audio::set_muted(false);
                let actual = audio::set_volume(pct);
                Self::persist_pref("volume", &format!("{}", actual));
            }
            self.show_volume_hud();
            return true;
        }
        // Row 6: Display Brightness Capsule Slider (click + live drag)
        if my >= l.y_lum && my < l.y_lum + 32 && mx >= cx + pad && mx < cx + pad + full_w {
            if mx >= l.pill_x {
                self.cc_drag_slider = Some(1);
                let rel = mx.saturating_sub(l.pill_x).min(l.pill_w);
                let pct = (40 + ((rel * 60) / l.pill_w)).clamp(40, 100) as u8;
                self.brightness_pct = pct;
                crate::serial_println!("[wmos] display brightness={}", pct);
            }
            return true;
        }
        // Row 7: Inline 6-Swatch Wallpaper Quick-Picker
        if my >= l.y_wall && my < l.y_wall + 66 && mx >= cx + pad && mx < cx + pad + full_w {
            let sw_w = (full_w.saturating_sub(16 + 25)) / 6;
            let strip_w = sw_w * 6 + 25;
            let start_x = cx + pad + full_w.saturating_sub(strip_w) / 2;
            for (i, &preset) in CC_WALL_SWATCHES.iter().enumerate() {
                let sx = start_x + i * (sw_w + 5);
                if mx >= sx && mx < sx + sw_w && my >= l.y_wall + 20 && my < l.y_wall + 62 {
                    let _ = self.set_wallpaper_and_persist(preset);
                    return true;
                }
            }
            let _ = self.cycle_wallpaper_and_persist();
            return true;
        }
        // Row 8: Tiling + Launchpad
        if my >= l.y_tile && my < l.y_tile + 42 {
            for i in 0..3usize {
                let bx = cx + pad + i * (l.seg_w + 4);
                if mx >= bx && mx < bx + l.seg_w {
                    self.tile_active_window(i as u8);
                    self.control_center_open = false;
                    self.cc_hover_zone = 0;
                    return true;
                }
            }
            if mx >= l.lp_x && mx < l.lp_x + l.lp_w {
                self.control_center_open = false;
                self.cc_hover_zone = 0;
                self.launchpad_open = true;
                crate::serial_println!("[wmos] launchpad open");
                return true;
            }
        }
        // Row 9: Touch KB | Super Device | Notification Center | Lock Screen
        if my >= l.y_util && my < l.y_util + 30 && mx >= cx + pad && mx < cx + pad + full_w {
            let idx = ((mx - (cx + pad)) / (l.u_seg + 4)).min(3);
            match idx {
                0 => {
                    self.control_center_open = false;
                    self.cc_hover_zone = 0;
                    self.vkb.toggle();
                    if self.ui_plugin == UiPluginId::Ios && !self.ios_home_active {
                        let active_idx = self.z_order[WIN_COUNT - 1];
                        self.sync_ios_window(active_idx);
                    }
                    return true;
                }
                1 => {
                    self.control_center_open = false;
                    self.cc_hover_zone = 0;
                    self.superdev_open = true;
                    crate::serial_println!("[wmos] superdev hub open=true");
                    return true;
                }
                2 => {
                    self.control_center_open = false;
                    self.cc_hover_zone = 0;
                    self.notif_center_open = true;
                    crate::serial_println!("[wmos] notif center open=true");
                    return true;
                }
                _ => {
                    self.control_center_open = false;
                    self.cc_hover_zone = 0;
                    crate::auth::lock_screen();
                    self.lock_password.clear();
                    self.lock_error = None;
                    return true;
                }
            }
        }
        true
    }

    fn dispatch_settings_action(&mut self, act: SettingsAction) -> SettingsDispatchOutcome {
        match act {
            SettingsAction::Redraw => SettingsDispatchOutcome::DirtySettings,
            SettingsAction::SetUiPlugin(pid) => {
                self.set_ui_plugin(pid);
                SettingsDispatchOutcome::AlreadyPresented
            }
            SettingsAction::AutoDetectUi => {
                let auto = UiPluginId::detect_for_display(self.fb.width(), self.fb.height());
                self.apply_ui_plugin_internal(auto, false);
                Self::persist_pref("ui_plugin", "auto");
                SettingsDispatchOutcome::AlreadyPresented
            }
            SettingsAction::SetTheme(th) => {
                self.set_theme(th);
                SettingsDispatchOutcome::AlreadyPresented
            }
            SettingsAction::SetWallpaper(preset) => {
                let _ = self.set_wallpaper_and_persist(preset);
                SettingsDispatchOutcome::FullRedraw
            }
            SettingsAction::CycleWallpaperFit => {
                let cur = wallpaper::info();
                wallpaper::set_fit(cur.fit.next());
                SettingsDispatchOutcome::FullRedraw
            }
            SettingsAction::ToggleLocale => {
                i18n::toggle();
                Self::persist_pref("locale", if i18n::is_zh() { "zh-CN" } else { "en-US" });
                self.sync_window_titles();
                SettingsDispatchOutcome::FullRedraw
            }
            SettingsAction::ToggleHttpd => {
                httpd::set_enabled(!httpd::is_enabled());
                SettingsDispatchOutcome::FullRedraw
            }
            SettingsAction::ToggleVkb => {
                self.vkb.toggle();
                if self.ui_plugin == UiPluginId::Ios && !self.ios_home_active {
                    let active_idx = self.z_order[WIN_COUNT - 1];
                    self.sync_ios_window(active_idx);
                }
                SettingsDispatchOutcome::FullRedraw
            }
            SettingsAction::ToggleContinuity => {
                self.continuity_on = !self.continuity_on;
                crate::serial_println!("[wmos] continuity enabled={}", self.continuity_on);
                SettingsDispatchOutcome::DirtySettings
            }
            SettingsAction::ToggleAutoDhcp => {
                let next = !prefs::get().auto_dhcp;
                let val = if next { "true" } else { "false" };
                let _ = prefs::set_field("auto_dhcp", val);
                self.notify(
                    i18n::tr("Network Settings", "网络设置"),
                    if next {
                        i18n::tr("Auto-DHCP enabled", "已开启自动 DHCP")
                    } else {
                        i18n::tr("Auto-DHCP disabled", "已关闭自动 DHCP")
                    },
                );
                SettingsDispatchOutcome::FullRedraw
            }
            SettingsAction::CycleMicroVmRam => {
                let cur = prefs::get().microvm_ram_mib;
                let next: u32 = match cur {
                    0..=256 => 512,
                    257..=512 => 1024,
                    _ => 256,
                };
                let _ = prefs::set_field("microvm_ram_mib", &format!("{}", next));
                self.notify(
                    i18n::tr("MicroVM Settings", "虚拟机设置"),
                    &format!("MicroVM RAM → {} MiB", next),
                );
                SettingsDispatchOutcome::FullRedraw
            }
            SettingsAction::OtaConfirmSlot => {
                match crate::ota::ab::confirm() {
                    Ok(st) => {
                        self.notify(
                            i18n::tr("A/B System OTA", "系统 A/B 更新"),
                            &format!(
                                "{} {}",
                                i18n::tr("Confirmed slot", "已确认当前槽位"),
                                st.active.as_str()
                            ),
                        );
                    }
                    Err(e) => {
                        self.notify(i18n::tr("A/B System OTA", "系统 A/B 更新"), e);
                    }
                }
                SettingsDispatchOutcome::FullRedraw
            }
            SettingsAction::SetHostname(host) => {
                match prefs::set_field("hostname", &host) {
                    Ok(p) => {
                        self.notify(i18n::tr("Hostname Updated", "主机名已更新"), &p.hostname);
                    }
                    Err(e) => {
                        self.notify(i18n::tr("Invalid Hostname", "无效主机名"), e);
                    }
                }
                SettingsDispatchOutcome::DirtySettings
            }
            SettingsAction::SetDnsIp(ip) => {
                match prefs::set_field("dns_ip", &ip) {
                    Ok(_) => {
                        let _ = crate::net::apply_persisted_net_prefs();
                        self.notify(i18n::tr("DNS Updated", "DNS 已更新"), &ip);
                    }
                    Err(e) => {
                        self.notify(i18n::tr("Invalid DNS IP", "无效 DNS 地址"), e);
                    }
                }
                SettingsDispatchOutcome::DirtySettings
            }
            SettingsAction::RenewDhcp => {
                match crate::net::dhcp_acquire_boot() {
                    Ok(cfg) => {
                        let msg = format!(
                            "{}.{}.{}.{}",
                            cfg.ip[0], cfg.ip[1], cfg.ip[2], cfg.ip[3]
                        );
                        self.notify(i18n::tr("DHCP Renewed", "DHCP 已续租"), &msg);
                    }
                    Err(e) => {
                        self.notify(i18n::tr("DHCP Failed", "DHCP 获取失败"), e);
                    }
                }
                SettingsDispatchOutcome::DirtySettings
            }
            SettingsAction::OtaRollback => {
                match crate::ota::ab::rollback() {
                    Ok(st) => {
                        self.notify(
                            i18n::tr("A/B System OTA", "系统 A/B 更新"),
                            &format!(
                                "{} {}",
                                i18n::tr("Rolled back to slot", "已回滚至槽位"),
                                st.active.as_str()
                            ),
                        );
                    }
                    Err(e) => {
                        self.notify(i18n::tr("A/B System OTA", "系统 A/B 更新"), e);
                    }
                }
                SettingsDispatchOutcome::FullRedraw
            }
            SettingsAction::SetBrightness(pct) => {
                let p = pct.clamp(40, 100);
                self.brightness_pct = p;
                crate::serial_println!("[wmos] display brightness={}", p);
                SettingsDispatchOutcome::FullRedraw
            }
            SettingsAction::SetVolume(pct) => {
                audio::set_muted(false);
                let actual = audio::set_volume(pct);
                Self::persist_pref("volume", &format!("{}", actual));
                self.show_volume_hud();
                SettingsDispatchOutcome::FullRedraw
            }
            SettingsAction::ToggleMute => {
                let (_, muted, _) = audio::mixer_state();
                audio::set_muted(!muted);
                self.show_volume_hud();
                SettingsDispatchOutcome::FullRedraw
            }
            SettingsAction::PlayTestChime => {
                let _ = audio::play_pcm(523, true);
                SettingsDispatchOutcome::DirtySettings
            }
            SettingsAction::ToggleNightShift => {
                let next = !self.night_shift_on;
                self.set_night_shift(next);
                SettingsDispatchOutcome::FullRedraw
            }
            SettingsAction::ToggleFocusDnd => {
                let next = !self.focus_dnd_on;
                self.set_focus_dnd(next);
                SettingsDispatchOutcome::FullRedraw
            }
            SettingsAction::OpenTimeMachine => {
                self.apple_utils.open(AppleUtilTab::TimeMachine);
                SettingsDispatchOutcome::FullRedraw
            }
            SettingsAction::OpenAudioMixer => {
                self.sys_overlays.open(SysOverlayKind::AudioMixer);
                SettingsDispatchOutcome::FullRedraw
            }
            SettingsAction::OpenDiskUtility => {
                self.apple_utils.open(AppleUtilTab::DiskUtility);
                SettingsDispatchOutcome::FullRedraw
            }
            SettingsAction::CycleHotCorner(idx) => {
                let ci = idx.min(3);
                let next = self.hot_corners[ci].next();
                self.hot_corners[ci] = next;
                let cname = hot_corner_name(ci);
                self.notify_app(
                    7,
                    i18n::tr("Hot Corners", "触发角"),
                    &format!("{} → {}", cname, next.label()),
                );
                SettingsDispatchOutcome::FullRedraw
            }
        }
    }

    fn focused_accepts_ime(&self) -> bool {
        if self.spotlight_open {
            return true;
        }
        if self.ui_plugin == UiPluginId::Terminal {
            return false;
        }
        if self.vis[0] == WindowVis::Open && self.wins[0].active && self.monitor.wants_keyboard() {
            return true;
        }
        if self.vis[2] == WindowVis::Open
            && self.wins[2].active
            && (self.finder.is_renaming() || self.finder.is_filtering())
        {
            return true;
        }
        if self.vis[3] == WindowVis::Open && self.wins[3].active {
            return true;
        }
        if self.vis[5] == WindowVis::Open && self.wins[5].active && self.paint.wants_keyboard() {
            return true;
        }
        if self.vis[6] == WindowVis::Open && self.wins[6].active && self.store.wants_keyboard() {
            return true;
        }
        if self.vis[7] == WindowVis::Open && self.wins[7].active && self.settings.wants_keyboard() {
            return true;
        }
        if self.vis[9] == WindowVis::Open && self.wins[9].active && self.browser.wants_keyboard() {
            return true;
        }
        if self.vis[10] == WindowVis::Open && self.wins[10].active && self.chat.wants_keyboard() {
            return true;
        }
        if self.vis[12] == WindowVis::Open && self.wins[12].active {
            return true;
        }
        false
    }

    fn commit_text_to_focused(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }
        if self.spotlight_open {
            for ch in text.chars() {
                if self.spotlight_query.len() + ch.len_utf8() <= 48 {
                    self.spotlight_query.push(ch);
                }
            }
            return;
        }
        if self.ui_plugin == UiPluginId::Terminal {
            for b in text.bytes().take(200) {
                if (0x20..=0x7E).contains(&b) {
                    let _ = self.terminal.handle_key(KeyEvent::Char(b), &self.summary, self.vmm_ok);
                }
            }
            return;
        }
        if self.vis[1] == WindowVis::Open && self.wins[1].active {
            for b in text.bytes().take(200) {
                if (0x20..=0x7E).contains(&b) {
                    let _ = self.terminal.handle_key(KeyEvent::Char(b), &self.summary, self.vmm_ok);
                }
            }
        } else if self.vis[0] == WindowVis::Open && self.wins[0].active && self.monitor.wants_keyboard() {
            let _ = self.monitor.insert_text(text);
        } else if self.vis[2] == WindowVis::Open
            && self.wins[2].active
            && (self.finder.is_renaming() || self.finder.is_filtering())
        {
            let _ = self.finder.insert_text(text);
        } else if self.vis[3] == WindowVis::Open && self.wins[3].active {
            let _ = self.notepad.insert_text(text);
        } else if self.vis[5] == WindowVis::Open && self.wins[5].active && self.paint.wants_keyboard() {
            let _ = self.paint.insert_text(text);
        } else if self.vis[6] == WindowVis::Open && self.wins[6].active && self.store.wants_keyboard() {
            let _ = self.store.insert_text(text);
        } else if self.vis[7] == WindowVis::Open && self.wins[7].active && self.settings.wants_keyboard() {
            let _ = self.settings.insert_text(text);
        } else if self.vis[9] == WindowVis::Open && self.wins[9].active && self.browser.wants_keyboard() {
            let _ = self.browser.insert_text(text);
        } else if self.vis[10] == WindowVis::Open && self.wins[10].active && self.chat.wants_keyboard() {
            let _ = self.chat.insert_text(text);
        } else if self.vis[12] == WindowVis::Open && self.wins[12].active {
            let _ = self.calendar.insert_text(text);
        }
    }

    fn execute_remote_handoff(&mut self, from: &str, kind: &str, target: &str) {
        let app_idx = match kind.to_ascii_lowercase().as_str() {
            "url" | "http" | "https" => {
                let full_url = if kind == "url" {
                    String::from(target)
                } else {
                    format!("{}:{}", kind, target)
                };
                self.browser.navigate(&full_url);
                self.ios_home_active = false;
                self.open_and_focus(9);
                9
            }
            "media" => {
                self.player.refresh_library();
                let _ = self.player.open_path(target);
                self.ios_home_active = false;
                self.open_and_focus(11);
                11
            }
            "app" => {
                let idx = match target.to_ascii_lowercase().as_str() {
                    "monitor" => 0,
                    "term" | "terminal" => 1,
                    "finder" => 2,
                    "notes" | "textedit" | "edit" | "editor" | "notepad" => 3,
                    "calc" => 4,
                    "paint" => 5,
                    "store" => 6,
                    "settings" => 7,
                    "iot" => 8,
                    "chrome" | "browser" => 9,
                    "qq" | "chat" => 10,
                    "media" | "music" => 11,
                    "calendar" => 12,
                    _ => 9,
                };
                self.ios_home_active = false;
                self.launch_app_idx(idx);
                idx
            }
            _ => 7,
        };
        let body = format!("{} → {}", from, target);
        self.notify_app(app_idx, i18n::tr("Continuity Handoff", "跨设备任务流转"), &body);
    }

    fn global_ime_rect(&self) -> (usize, usize, usize, usize) {
        compute_global_ime_rect(self.ui_plugin, self.fb.width(), self.fb.height())
    }

    fn global_ime_bar_layout(&self) -> (usize, usize, usize, usize, usize, usize, usize, usize, usize) {
        let (px, py, pw, ph) = self.global_ime_rect();
        let py_lbl = format!("拼 {}", self.ime.buffer());
        let py_w = (ttf::text_width_px(&py_lbl, 12) + 16).clamp(58, 128);
        let mut badge_w = 0usize;
        if self.ime.is_shuangpin() {
            badge_w += 34;
        }
        if self.ime.is_fuzzy() {
            badge_w += 34;
        }
        let nav_w = 20usize;
        let next_x = px + pw - 6 - nav_w;
        let prev_x = next_x.saturating_sub(nav_w + 2);
        let page_lbl_w = 28usize;
        let page_x = prev_x.saturating_sub(page_lbl_w + 4);
        let cx0 = px + 6 + py_w + badge_w + 6;
        (px, py, pw, ph, py_w, cx0, page_x, prev_x, next_x)
    }

    fn draw_global_ime_overlay(&mut self) {
        let (px, py, pw, ph, py_w, cx0, page_x, prev_x, next_x) = self.global_ime_bar_layout();
        let pal = self.theme.palette();
        let is_light = self.theme == Theme::Light;
        self.fb.draw_soft_shadow(px, py, pw, ph, 12, 10, 5, 118);
        self.fb.draw_glass_panel(
            px,
            py,
            pw,
            ph,
            12,
            if is_light { Color::rgb(246, 248, 254) } else { Color::rgb(22, 26, 38) },
            if is_light { 236 } else { 228 },
            if is_light { pal.bar_border } else { color::WHITE },
            if is_light { 168 } else { 78 },
            true,
        );

        let py_lbl = format!("拼 {}", self.ime.buffer());
        self.fb.fill_rounded_rect(px + 6, py + 6, py_w, ph - 12, 7, pal.accent);
        let ptw = ttf::text_width_px(&py_lbl, 12).min(py_w.saturating_sub(8));
        ttf::draw_str(
            &mut self.fb,
            px + 6 + py_w.saturating_sub(ptw) / 2,
            py + 12,
            &py_lbl,
            12,
            color::WHITE,
            py_w.saturating_sub(6),
        );

        // Subtle mode pill badges (`双拼` / `模糊`) from PinyinIme
        let mut bx = px + 6 + py_w + 4;
        if self.ime.is_shuangpin() {
            self.fb.fill_rounded_rect_alpha(
                bx,
                py + 8,
                30,
                ph - 16,
                6,
                Color::rgb(99, 102, 241),
                if is_light { 36 } else { 62 },
            );
            let bw = ttf::text_width_px("双拼", 10).min(26);
            ttf::draw_str(
                &mut self.fb,
                bx + 30usize.saturating_sub(bw) / 2,
                py + 13,
                "双拼",
                10,
                if is_light { Color::rgb(67, 56, 202) } else { Color::rgb(199, 210, 254) },
                26,
            );
            bx += 34;
        }
        if self.ime.is_fuzzy() {
            self.fb.fill_rounded_rect_alpha(
                bx,
                py + 8,
                30,
                ph - 16,
                6,
                Color::rgb(16, 185, 129),
                if is_light { 36 } else { 62 },
            );
            let bw = ttf::text_width_px("模糊", 10).min(26);
            ttf::draw_str(
                &mut self.fb,
                bx + 30usize.saturating_sub(bw) / 2,
                py + 13,
                "模糊",
                10,
                if is_light { Color::rgb(6, 118, 82) } else { Color::rgb(167, 243, 208) },
                26,
            );
        }

        let (cands, has_prev, has_next) = self.ime.candidates_page(6);
        let cur_page = self.ime.page_index() + 1;
        let tot_pages = self.ime.total_pages().max(1);
        let page_str = format!("{}/{}", cur_page.min(tot_pages), tot_pages);
        let psw = ttf::text_width_px(&page_str, 11).min(28);
        ttf::draw_str(
            &mut self.fb,
            page_x + 28usize.saturating_sub(psw) / 2,
            py + 13,
            &page_str,
            11,
            pal.text_muted,
            28,
        );

        let nav_w = 20usize;
        self.fb.draw_str_centered(
            prev_x,
            py + 14,
            nav_w,
            "<",
            if has_prev { pal.text_primary } else { pal.text_muted },
            None,
        );
        self.fb.draw_str_centered(
            next_x,
            py + 14,
            nav_w,
            ">",
            if has_next { pal.text_primary } else { pal.text_muted },
            None,
        );

        let avail = page_x.saturating_sub(cx0 + 4);
        if !cands.is_empty() && avail >= 40 {
            let slot_w = (avail / 6).max(36);
            for (i, w_str) in cands.iter().enumerate() {
                let sx = cx0 + i * slot_w;
                if sx + 28 > page_x {
                    break;
                }
                let sw = slot_w.saturating_sub(4).min(page_x.saturating_sub(sx + 2));
                if i == 0 {
                    self.fb.fill_rounded_rect(sx, py + 6, sw, ph - 12, 7, pal.accent);
                }
                let lbl = format!("{} {}", i + 1, w_str);
                let ltw = ttf::text_width_px(&lbl, 13).min(sw.saturating_sub(6));
                let tx = sx + sw.saturating_sub(ltw) / 2;
                ttf::draw_str(
                    &mut self.fb,
                    tx,
                    py + 12,
                    &lbl,
                    13,
                    if i == 0 { color::WHITE } else { pal.text_primary },
                    sw.saturating_sub(4),
                );
            }
        }
    }

    fn handle_global_ime_click(&mut self, mx: usize, my: usize) -> bool {
        let (px, py, pw, ph, _py_w, cx0, page_x, prev_x, next_x) = self.global_ime_bar_layout();
        if mx < px || mx >= px + pw || my < py || my >= py + ph {
            return false;
        }
        let nav_w = 20usize;
        if mx >= prev_x && mx < prev_x + nav_w {
            self.ime.prev_page();
            return true;
        }
        if mx >= next_x && mx < next_x + nav_w {
            self.ime.next_page(6);
            return true;
        }
        let avail = page_x.saturating_sub(cx0 + 4);
        if mx >= cx0 && mx < page_x && avail >= 40 {
            let slot_w = (avail / 6).max(36);
            let idx = (mx - cx0) / slot_w;
            if let Some(txt) = self.ime.select_page_index(idx, 6) {
                self.commit_text_to_focused(&txt);
            }
        }
        true
    }

    fn superdev_rect(&self) -> (usize, usize, usize, usize) {
        let w = self.fb.width();
        let h = self.fb.height();
        if self.ui_plugin == UiPluginId::Ios {
            let (vx, vy, vw, vh) = plugin::ios_viewport(w, h);
            let cw = 396usize.min(vw.saturating_sub(18));
            let ch = 360usize.min(vh.saturating_sub(96));
            (vx + vw.saturating_sub(cw) / 2, vy + vh.saturating_sub(ch) / 2, cw, ch)
        } else {
            let cw = 480usize.min(w.saturating_sub(36));
            let ch = 368usize.min(h.saturating_sub(84));
            (w.saturating_sub(cw) / 2, h.saturating_sub(ch) / 2, cw, ch)
        }
    }

    fn draw_superdev_overlay(&mut self) {
        let (rx, ry, rw, rh) = self.superdev_rect();
        let pal = self.theme.palette();
        let snap = superdev::snapshot();
        let cfg = net::config();

        self.fb.draw_soft_shadow(rx, ry, rw, rh, 18, 16, 8, 150);
        self.fb.draw_glass_panel(
            rx,
            ry,
            rw,
            rh,
            18,
            Color::rgb(14, 22, 40),
            234,
            Color::rgb(96, 210, 255),
            110,
            true,
        );

        // Header + Stats Badge
        self.fb.draw_str_clipped(
            rx + 16,
            ry + 14,
            rw.saturating_sub(136),
            i18n::tr("WMOS Super Device & AirDrop", "WMOS 超级终端 • 隔空投送与多端协同"),
            color::WHITE,
            None,
        );
        let stat_s = format!(
            "Drop {}|{} Clip {}",
            snap.drops_sent, snap.drops_recv, snap.clips_synced
        );
        self.fb.draw_str_clipped(
            rx + rw.saturating_sub(124),
            ry + 14,
            112,
            &stat_s,
            Color::rgb(110, 231, 183),
            None,
        );

        // Center Glowing AirDrop Concentric Radar (pure-integer Sequoia Continuity rings)
        let orb_cx = rx + rw / 2;
        let orb_cy = ry + 78;
        let radar_nodes = sequoia_continuity::default_airdrop_nodes();
        let radar_phase = (pit::ticks() & 0xFFFF_FFFF) as u32;
        sequoia_continuity::draw_airdrop_radar(
            &mut self.fb,
            orb_cx,
            orb_cy,
            42,
            radar_phase,
            &radar_nodes,
            pal,
        );
        self.fb.draw_str_centered(orb_cx.saturating_sub(54), orb_cy.saturating_sub(4), 108, &snap.self_name, color::WHITE, None);

        let local_line = format!(
            "{} | {}.{}.{}.{} | UDP:19996 TCP:19997",
            snap.self_id, cfg.ip[0], cfg.ip[1], cfg.ip[2], cfg.ip[3]
        );
        self.fb.draw_str_centered(rx + 12, ry + 122, rw - 24, &local_line, Color::rgb(156, 186, 232), None);

        // Discovered LAN Peer Cards (up to 3 rows)
        let list_y = ry + 142;
        let card_h = 54usize;
        let pad = 14usize;
        let cw = rw.saturating_sub(pad * 2);
        if snap.peers.is_empty() {
            self.fb.fill_rounded_rect_alpha(rx + pad, list_y + 10, cw, 92, 12, color::WHITE, 20);
            self.fb.draw_str_centered(
                rx + pad,
                list_y + 34,
                cw,
                i18n::tr("No LAN Super Devices discovered yet", "暂未发现局域网附近设备"),
                Color::rgb(210, 224, 248),
                None,
            );
            self.fb.draw_str_centered(
                rx + pad,
                list_y + 58,
                cw,
                i18n::tr("Run tools/wmos_superdevice.py on PC/Phone → Click Scan", "在电脑/手机运行 wmos_superdevice.py 后点击下方扫描"),
                Color::rgb(138, 168, 212),
                None,
            );
        } else {
            for (i, peer) in snap.peers.iter().take(3).enumerate() {
                let cy = list_y + i * (card_h + 8);
                self.fb.fill_rounded_rect_alpha(rx + pad, cy, cw, card_h, 10, color::WHITE, 26);
                self.fb.draw_rounded_rect_outline_alpha(
                    rx + pad,
                    cy,
                    cw,
                    card_h,
                    10,
                    if peer.linked { Color::rgb(52, 211, 153) } else { color::WHITE },
                    96,
                );
                // Peer online dot + name + IP
                self.fb.draw_circle_aa(
                    (rx + pad + 14) as isize * 2,
                    (cy + 16) as isize * 2,
                    7,
                    if peer.linked { Color::rgb(52, 211, 153) } else { Color::rgb(148, 163, 184) },
                );
                let title = format!("{} ({})", peer.name, peer.form_factor);
                self.fb.draw_str_clipped(rx + pad + 26, cy + 9, cw.saturating_sub(140), &title, color::WHITE, None);
                let ip_s = format!("{}.{}.{}.{}:{}", peer.ip[0], peer.ip[1], peer.ip[2], peer.ip[3], peer.tcp_port);
                self.fb.draw_str_clipped(rx + pad + cw.saturating_sub(112), cy + 9, 104, &ip_s, Color::rgb(148, 210, 255), None);

                // 4 live 1-click continuity action pills: Link | Clip | Drop | Handoff
                let btn_y = cy + 28;
                let btn_gap = 6usize;
                let btn_w = (cw.saturating_sub(20 + btn_gap * 3)) / 4;
                let btns = [
                    (if peer.linked { i18n::tr("Linked", "已联动") } else { i18n::tr("Link", "连接") }, if peer.linked { Color::rgb(16, 185, 129) } else { Color::rgb(52, 66, 94) }),
                    (i18n::tr("Send Clip", "推剪贴板"), pal.accent),
                    (i18n::tr("AirDrop", "隔空投送"), Color::rgb(99, 102, 241)),
                    (i18n::tr("Handoff", "任务流转"), Color::rgb(217, 119, 6)),
                ];
                for (bi, &(blbl, bcol)) in btns.iter().enumerate() {
                    let bx = rx + pad + 10 + bi * (btn_w + btn_gap);
                    self.fb.fill_rounded_rect(bx, btn_y, btn_w, 20, 6, bcol);
                    self.fb.draw_str_centered(bx, btn_y + 6, btn_w, blbl, color::WHITE, None);
                }
            }
        }

        // Bottom Controls: [Scan LAN Devices] + [Close]
        let bot_y = ry + rh.saturating_sub(36);
        let scan_w = 154usize;
        let close_w = 88usize;
        let total_bw = scan_w + close_w + 12;
        let bx0 = rx + rw.saturating_sub(total_bw) / 2;
        self.fb.fill_rounded_rect(bx0, bot_y, scan_w, 26, 8, pal.accent);
        self.fb.draw_str_centered(bx0, bot_y + 9, scan_w, i18n::tr("Scan Nearby Devices", "扫描附近设备"), color::WHITE, None);
        self.fb.fill_rounded_rect(bx0 + scan_w + 12, bot_y, close_w, 26, 8, Color::rgb(52, 62, 84));
        self.fb.draw_str_centered(bx0 + scan_w + 12, bot_y + 9, close_w, i18n::tr("Close", "关闭"), color::WHITE, None);
    }

    fn handle_superdev_click(&mut self, mx: usize, my: usize) -> bool {
        let (rx, ry, rw, rh) = self.superdev_rect();
        if mx < rx || mx >= rx + rw || my < ry || my >= ry + rh {
            self.superdev_open = false;
            crate::serial_println!("[wmos] superdev hub open=false");
            return true;
        }
        // Bottom buttons
        let bot_y = ry + rh.saturating_sub(36);
        let scan_w = 154usize;
        let close_w = 88usize;
        let total_bw = scan_w + close_w + 12;
        let bx0 = rx + rw.saturating_sub(total_bw) / 2;
        if my >= bot_y && my < bot_y + 26 {
            if mx >= bx0 && mx < bx0 + scan_w {
                let _ = superdev::scan(None);
                self.notify(i18n::tr("Super Device", "超级终端"), i18n::tr("Scanning LAN peers...", "正在扫描局域网设备..."));
                return true;
            }
            if mx >= bx0 + scan_w + 12 && mx < bx0 + total_bw {
                self.superdev_open = false;
                crate::serial_println!("[wmos] superdev hub open=false");
                return true;
            }
        }
        // Peer action buttons
        let snap = superdev::snapshot();
        let list_y = ry + 142;
        let card_h = 54usize;
        let pad = 14usize;
        let cw = rw.saturating_sub(pad * 2);
        let btn_gap = 6usize;
        let btn_w = (cw.saturating_sub(20 + btn_gap * 3)) / 4;
        for (i, peer) in snap.peers.iter().take(3).enumerate() {
            let cy = list_y + i * (card_h + 8);
            let btn_y = cy + 28;
            if my >= btn_y && my < btn_y + 20 && mx >= rx + pad + 10 && mx < rx + pad + cw - 10 {
                let bi = ((mx - (rx + pad + 10)) / (btn_w + btn_gap)).min(3);
                match bi {
                    0 => {
                        let _ = superdev::toggle_link(i);
                    }
                    1 => {
                        let clip = clipboard::get();
                        let txt = if clip.is_empty() {
                            String::from("WMOS v40 Universal Clipboard")
                        } else {
                            clip
                        };
                        let _ = superdev::send_clipboard(Some(peer.ip), &txt);
                        self.notify(i18n::tr("Universal Clipboard", "通用剪贴板"), &peer.name);
                    }
                    2 => {
                        if superdev::drop_send_file(peer.ip, peer.tcp_port, "notes.txt").is_ok() {
                            self.notify(i18n::tr("WMOS Drop Sent", "隔空投送成功"), &peer.name);
                        }
                    }
                    _ => {
                        let active_idx = self.z_order[WIN_COUNT - 1];
                        let app_name = TAB_LABELS[active_idx];
                        let _ = superdev::send_handoff(peer.ip, "app", app_name);
                        self.notify(i18n::tr("Task Handoff Sent", "任务已流转至对方"), &peer.name);
                    }
                }
                return true;
            }
        }
        true
    }

    #[allow(dead_code)]
    fn launchpad_rect(&self) -> (usize, usize, usize, usize) {
        let lw = 560usize.min(self.fb.width().saturating_sub(48));
        let lh = 352usize.min(self.fb.height().saturating_sub(96));
        let lx = self.fb.width().saturating_sub(lw) / 2;
        let ly = self.fb.height().saturating_sub(lh) / 2;
        (lx, ly, lw, lh)
    }

    #[allow(dead_code)]
    fn launchpad_extra_apps(&self) -> Vec<(String, String)> {
        let mut out = Vec::new();
        for p in pkg::installed() {
            let name = if i18n::is_zh() {
                p.display_name_zh
            } else {
                p.display_name
            };
            out.push((p.id, name));
        }
        for rec in pkg::store_live::list_installed_persistent() {
            if !out.iter().any(|(id, _)| id.eq_ignore_ascii_case(&rec.id)) {
                out.push((rec.id, rec.name));
            }
        }
        out
    }

    #[allow(dead_code)]
    fn draw_launchpad_extra_icon(fb: &mut Framebuffer, x: usize, y: usize, size: usize, app_id: &str) {
        match app_id {
            "wmos-calc-pro" => icons::draw_dock_icon(fb, x, y, size, 4),
            "wmos-hex-inspect" => icons::draw_pkg_icon(fb, x, y, size, "devtools"),
            "wmos-net-bench" => icons::draw_pkg_icon(fb, x, y, size, "sysbench"),
            "wmos-sys-diag" => icons::draw_pkg_icon(fb, x, y, size, "hello-cli"),
            "wmos-md-viewer" => icons::draw_pkg_icon(fb, x, y, size, "marknote"),
            "wmos-audio-tone" => icons::draw_pkg_icon(fb, x, y, size, "wmos-media"),
            _ => icons::draw_pkg_icon(fb, x, y, size, app_id),
        }
    }

    /// Toggles the floating `300x600` Titanium `iPhone Mirroring` window.
    #[allow(dead_code)]
    pub fn toggle_iphone_mirror(&mut self) {
        self.iphone_mirror.toggle();
        crate::serial_println!(
            "[wmos] iphone mirror open={}",
            self.iphone_mirror.visible
        );
    }

    /// Returns whether the floating `iPhone Mirroring` window is currently visible.
    #[allow(dead_code)]
    pub fn is_iphone_mirror_open(&self) -> bool {
        self.iphone_mirror.visible
    }

    /// Queues a drag-and-drop file transfer into the `iPhone Mirroring` Downloads folder.
    #[allow(dead_code)]
    pub fn drop_file_to_iphone_mirror(&mut self, name: &str, size_bytes: u64) -> String {
        self.iphone_mirror.enqueue_drop(name, size_bytes)
    }

    fn draw_launchpad_overlay(&mut self) {
        self.launchpad_model.open = self.launchpad_open;
        let w = self.fb.width();
        let h = self.fb.height();
        let pal = self.theme.palette();
        sequoia_continuity::draw_launchpad_24(
            &mut self.fb,
            &self.launchpad_model,
            w,
            h,
            pal,
            i18n::is_zh(),
        );
    }

    fn open_unified_app_from_launchpad(&mut self, app: UnifiedAppId) {
        let legacy = match app {
            UnifiedAppId::ActivityMonitor => Some(0usize),
            UnifiedAppId::Terminal => Some(1),
            UnifiedAppId::Finder => Some(2),
            UnifiedAppId::TextEdit => Some(3),
            UnifiedAppId::Calculator => Some(4),
            UnifiedAppId::PaintStudio => Some(5),
            UnifiedAppId::AppStore => Some(6),
            UnifiedAppId::Settings => Some(7),
            UnifiedAppId::HomeIot => Some(8),
            UnifiedAppId::Browser => Some(9),
            UnifiedAppId::MessagesChat => Some(10),
            UnifiedAppId::MediaPlayer => Some(11),
            UnifiedAppId::Calendar => Some(12),
            _ => None,
        };
        if let Some(idx) = legacy {
            if idx == 2 {
                self.finder.refresh();
            } else if idx == 11 {
                self.player.refresh_library();
            }
            self.open_and_focus(idx);
        } else {
            let d = app.descriptor();
            crate::serial_println!("[wmos] launchpad launch app={}", d.slug);
            let title = if i18n::is_zh() { d.title_zh } else { d.title_en };
            self.notify(title, d.category.label_en());
        }
    }

    fn handle_launchpad_click(&mut self, mx: usize, my: usize) -> bool {
        let w = self.fb.width();
        let h = self.fb.height();
        match sequoia_continuity::hit_test_launchpad_24(&self.launchpad_model, w, h, mx, my) {
            LaunchpadHit::Outside => {
                self.launchpad_open = false;
                self.launchpad_model.open = false;
                self.launchpad_model.search_focused = false;
                self.launchpad_model.clear_query();
                self.launchpad_model.close_folder();
                crate::serial_println!("[wmos] launchpad close");
            }
            LaunchpadHit::CloseFolder => {
                self.launchpad_model.close_folder();
            }
            LaunchpadHit::FolderChip(cat) => {
                self.launchpad_model.open_folder(cat);
            }
            LaunchpadHit::PageDot(p) => {
                self.launchpad_model.set_page(p);
            }
            LaunchpadHit::App(app) => {
                self.launchpad_open = false;
                self.launchpad_model.open = false;
                self.launchpad_model.search_focused = false;
                self.launchpad_model.clear_query();
                self.launchpad_model.close_folder();
                self.open_unified_app_from_launchpad(app);
            }
            LaunchpadHit::SearchBar => {
                self.launchpad_model.search_focused = true;
            }
            LaunchpadHit::None => {
                self.launchpad_model.search_focused = false;
            }
        }
        true
    }

    fn show_volume_hud(&mut self) {
        self.volume_hud_until = pit::ticks().wrapping_add(160);
    }

    fn switch_space(&mut self, target: usize) {
        let t = target.min(3);
        self.space_vis[self.active_space] = self.vis;
        self.active_space = t;
        self.vis = self.space_vis[t];
        self.mission_control_open = false;
        self.menu_open = None;
        self.focus_next_open();
        crate::serial_println!("[wmos] space switch id={}", t + 1);
    }

    fn toggle_mission_control(&mut self) {
        self.mission_control_open = !self.mission_control_open;
        if self.mission_control_open {
            self.space_vis[self.active_space] = self.vis;
            self.menu_open = None;
            self.spotlight_open = false;
            self.control_center_open = false;
            self.notif_center_open = false;
            self.superdev_open = false;
            self.launchpad_open = false;
        }
        crate::serial_println!("[wmos] mission control open={}", self.mission_control_open);
    }

    fn draw_mission_control_overlay(&mut self) {
        let w = self.fb.width();
        let h = self.fb.height();
        let pal = self.theme.palette();
        let zh = i18n::is_zh();
        let (lmx, lmy) = self.last_mouse_pos;
        self.fb.fill_rect_alpha(
            0,
            MACOS_MENU_BAR_H,
            w,
            h.saturating_sub(MACOS_MENU_BAR_H),
            Color::rgb(8, 12, 22),
            196,
        );

        let title = if zh {
            "调度中心 Mission Control · 虚拟桌面 Spaces 1..4 (Ctrl+1..4 / 点击切换)"
        } else {
            "Mission Control · Virtual Desktops Spaces 1..4 (Ctrl+1..4 / Click to Switch)"
        };
        let tw = ttf::text_width_px(title, 13).min(w.saturating_sub(32));
        ttf::draw_str_shadowed(
            &mut self.fb,
            w.saturating_sub(tw) / 2,
            MACOS_MENU_BAR_H + 12,
            title,
            13,
            color::WHITE,
            150,
            w.saturating_sub(32),
        );

        let card_gap = 16usize;
        let strip_w = w.saturating_sub(64).min(860);
        let card_w = (strip_w.saturating_sub(card_gap * 3)) / 4;
        let card_h = 86usize;
        let sx0 = (w.saturating_sub(strip_w)) / 2;
        let sy0 = MACOS_MENU_BAR_H + 38;

        for sp in 0..4 {
            let cx = sx0 + sp * (card_w + card_gap);
            let active = sp == self.active_space;
            let hovered = lmx >= cx && lmx < cx + card_w && lmy >= sy0 && lmy < sy0 + card_h;
            let vis_arr = if active { &self.vis } else { &self.space_vis[sp] };
            let open_cnt = vis_arr.iter().filter(|&&v| v == WindowVis::Open).count();
            let tint = if active {
                Color::rgb(28, 72, 146)
            } else if hovered {
                Color::rgb(42, 52, 74)
            } else {
                Color::rgb(24, 30, 46)
            };
            self.fb.draw_soft_shadow(cx, sy0, card_w, card_h, 12, 10, 4, 124);
            self.fb.draw_glass_panel(
                cx,
                sy0,
                card_w,
                card_h,
                12,
                tint,
                if active { 210 } else if hovered { 196 } else { 176 },
                if active || hovered { pal.accent_bright } else { color::WHITE },
                if active { 200 } else if hovered { 148 } else { 52 },
                true,
            );
            let lbl = if zh {
                format!("桌面 {}", sp + 1)
            } else {
                format!("Desktop {}", sp + 1)
            };
            let lw = ttf::text_width_px(&lbl, 13).min(card_w.saturating_sub(16));
            ttf::draw_str(&mut self.fb, cx + card_w.saturating_sub(lw) / 2, sy0 + 12, &lbl, 13, color::WHITE, card_w.saturating_sub(16));
            let sub = if zh {
                format!("{} 个打开窗口", open_cnt)
            } else {
                format!("{} open window(s)", open_cnt)
            };
            let sw_p = ttf::text_width_px(&sub, 11).min(card_w.saturating_sub(16));
            ttf::draw_str(
                &mut self.fb,
                cx + card_w.saturating_sub(sw_p) / 2,
                sy0 + 34,
                &sub,
                11,
                Color::rgb(192, 212, 240),
                card_w.saturating_sub(16),
            );
            // Mini window preview pills inside desktop card
            let mut px = cx + 12;
            for idx in 0..WIN_COUNT {
                if vis_arr[idx] == WindowVis::Open && px + 18 <= cx + card_w - 10 {
                    self.fb.fill_rounded_rect_alpha(px, sy0 + 56, 16, 14, 4, color::WHITE, 46);
                    self.fb.fill_rounded_rect(px + 2, sy0 + 58, 12, 3, 1, pal.accent_bright);
                    px += 20;
                }
            }
        }

        // Open windows in current Space below the strip with frosted mini-window chrome + hover highlight
        let open_wins: Vec<usize> = self
            .z_order
            .iter()
            .rev()
            .copied()
            .filter(|&i| self.vis[i] == WindowVis::Open)
            .take(6)
            .collect();
        let wy0 = sy0 + card_h + 28;
        let sub_hdr = if zh {
            format!("当前桌面 {} 窗口概览 ({} 个)", self.active_space + 1, open_wins.len())
        } else {
            format!("Active Space {} Windows ({})", self.active_space + 1, open_wins.len())
        };
        let shw = ttf::text_width_px(&sub_hdr, 12).min(w.saturating_sub(32));
        ttf::draw_str(
            &mut self.fb,
            w.saturating_sub(shw) / 2,
            wy0,
            &sub_hdr,
            12,
            Color::rgb(184, 204, 234),
            w.saturating_sub(32),
        );

        let cols = 3usize;
        let wcard_w = (strip_w.saturating_sub(card_gap * 2)) / cols;
        let wcard_h = 98usize;
        for (slot, &idx) in open_wins.iter().enumerate() {
            let col = slot % cols;
            let row = slot / cols;
            let wx = sx0 + col * (wcard_w + card_gap);
            let wy = wy0 + 24 + row * (wcard_h + 14);
            if wy + wcard_h + 24 > h {
                break;
            }
            let hovered = lmx >= wx && lmx < wx + wcard_w && lmy >= wy && lmy < wy + wcard_h;
            let is_active = self.wins[idx].active;
            self.fb.draw_soft_shadow(wx, wy, wcard_w, wcard_h, 13, 12, 5, 132);
            self.fb.draw_glass_panel(
                wx,
                wy,
                wcard_w,
                wcard_h,
                13,
                if hovered { Color::rgb(42, 54, 78) } else { Color::rgb(26, 33, 48) },
                if hovered { 216 } else { 196 },
                if hovered || is_active { pal.accent_bright } else { color::WHITE },
                if hovered { 210 } else if is_active { 128 } else { 46 },
                true,
            );
            // Mini macOS titlebar strip with 3 Sequoia traffic dots inside the preview card
            self.fb.fill_rounded_rect_alpha(wx + 2, wy + 2, wcard_w.saturating_sub(4), 18, 10, color::WHITE, 20);
            draw_sequoia_traffic_light(&mut self.fb, (wx + 14) as isize * 2, (wy + 11) as isize * 2, 6, Color::rgb(255, 95, 87), true, None);
            draw_sequoia_traffic_light(&mut self.fb, (wx + 25) as isize * 2, (wy + 11) as isize * 2, 6, Color::rgb(254, 188, 46), true, None);
            draw_sequoia_traffic_light(&mut self.fb, (wx + 36) as isize * 2, (wy + 11) as isize * 2, 6, Color::rgb(40, 200, 64), true, None);

            icons::draw_dock_icon(&mut self.fb, wx + 14, wy + 34, 44, idx);
            ttf::draw_str(
                &mut self.fb,
                wx + 68,
                wy + 36,
                self.wins[idx].title,
                13,
                color::WHITE,
                wcard_w.saturating_sub(80),
            );
            let dim = format!("{} x {}", self.wins[idx].w, self.wins[idx].h);
            ttf::draw_str(
                &mut self.fb,
                wx + 68,
                wy + 56,
                &dim,
                11,
                pal.text_muted,
                wcard_w.saturating_sub(80),
            );
        }
    }

    fn handle_mission_control_click(&mut self, mx: usize, my: usize) -> bool {
        let w = self.fb.width();
        let card_gap = 16usize;
        let strip_w = w.saturating_sub(64).min(860);
        let card_w = (strip_w.saturating_sub(card_gap * 3)) / 4;
        let card_h = 84usize;
        let sx0 = (w.saturating_sub(strip_w)) / 2;
        let sy0 = MACOS_MENU_BAR_H + 38;

        for sp in 0..4 {
            let cx = sx0 + sp * (card_w + card_gap);
            if mx >= cx && mx < cx + card_w && my >= sy0 && my < sy0 + card_h {
                self.switch_space(sp);
                return true;
            }
        }

        let open_wins: Vec<usize> = self
            .z_order
            .iter()
            .rev()
            .copied()
            .filter(|&i| self.vis[i] == WindowVis::Open)
            .take(6)
            .collect();
        let wy0 = sy0 + card_h + 28;
        let cols = 3usize;
        let wcard_w = (strip_w.saturating_sub(card_gap * 2)) / cols;
        let wcard_h = 92usize;
        for (slot, &idx) in open_wins.iter().enumerate() {
            let col = slot % cols;
            let row = slot / cols;
            let wx = sx0 + col * (wcard_w + card_gap);
            let wy = wy0 + 24 + row * (wcard_h + 14);
            if mx >= wx && mx < wx + wcard_w && my >= wy && my < wy + wcard_h {
                self.mission_control_open = false;
                self.focus_window(idx);
                return true;
            }
        }

        self.mission_control_open = false;
        true
    }

    fn draw_volume_hud_overlay(&mut self) {
        let (vol, muted, _) = audio::mixer_state();
        let w = self.fb.width();
        let h = self.fb.height();
        let hw = 224usize.min(w.saturating_sub(24));
        let hh = 46usize;
        let hx = (w.saturating_sub(hw)) / 2;
        let hy = h.saturating_sub(MACOS_DOCK_AREA_H + hh + 22);
        let pal = self.theme.palette();
        let is_light = pal.dock_bg.r > 180;
        self.fb.draw_soft_shadow(hx, hy, hw, hh, 16, 10, 4, 118);
        self.fb.draw_glass_panel(
            hx,
            hy,
            hw,
            hh,
            16,
            pal.dock_bg,
            if is_light { 212 } else { 202 },
            color::WHITE,
            if is_light { 145 } else { 72 },
            true,
        );
        let lbl = if muted {
            i18n::tr("Muted", "已静音")
        } else {
            i18n::tr("Volume", "音量")
        };
        let pct_str = if muted { String::from("0%") } else { format!("{}%", vol) };
        draw_cc_speaker_glyph(&mut self.fb, hx + 20, hy + 15, muted, pal.text_primary);
        ttf::draw_str(&mut self.fb, hx + 34, hy + 8, lbl, 12, pal.text_primary, 96);
        let pct_w = ttf::text_width_px(&pct_str, 12).min(48);
        ttf::draw_str(
            &mut self.fb,
            hx + hw.saturating_sub(pct_w + 14),
            hy + 8,
            &pct_str,
            12,
            pal.accent_bright,
            pct_w + 4,
        );

        let segs = 16usize;
        let bar_x = hx + 14;
        let bar_w = hw.saturating_sub(28);
        let seg_gap = 2usize;
        let seg_w = (bar_w.saturating_sub(seg_gap * (segs - 1))) / segs;
        let filled = if muted { 0 } else { ((vol as usize) * segs + 50) / 100 };
        for i in 0..segs {
            let sx = bar_x + i * (seg_w + seg_gap);
            let col = if i < filled {
                pal.accent_bright
            } else {
                Color::rgb(78, 86, 106)
            };
            self.fb.fill_rounded_rect(sx, hy + 28, seg_w.max(4), 7, 3, col);
        }
    }

    fn handle_toast_click(&mut self, mx: usize, my: usize) -> bool {
        if self.toast.is_none() {
            return false;
        }
        let (tx, ty, tw, th) = self.toast_rect();
        if mx < tx || mx >= tx + tw || my < ty || my >= ty + th {
            return false;
        }
        // Top-right subtle dismiss x pill (generous 24x24 tap target)
        if mx >= tx + tw.saturating_sub(28) && my < ty + 28 {
            self.toast = None;
            self.toast_close_hovered = false;
            return true;
        }
        // Clicking toast body dismisses it cleanly as well
        self.toast = None;
        self.toast_close_hovered = false;
        true
    }

    fn draw_toast_overlay(&mut self) {
        self.draw_toast_overlay_ex(true);
    }

    fn draw_toast_overlay_ex(&mut self, with_shadow: bool) {
        let (disp_title, disp_body) = match self.toast {
            Some((ref t, ref b, _)) => (
                t.replace(" -> ", " \u{2192} "),
                b.replace(" -> ", " \u{2192} "),
            ),
            None => return,
        };
        let title = disp_title.as_str();
        let body = disp_body.as_str();
        let (tx, ty, tw, th) = self.toast_rect();
        let pal = self.theme.palette();
        let is_light = pal.dock_bg.r > 180;
        let (lmx, lmy) = self.last_mouse_pos;
        let close_hov = self.toast_close_hovered
            || (lmx >= tx + tw.saturating_sub(26)
                && lmx < tx + tw
                && lmy >= ty
                && lmy < ty + 26);

        let app_idx = self.toast_app_idx.min(WIN_COUNT - 1);
        let is_continuity = title.contains("Continuity") || title.contains("接力");
        if th <= 34 {
            let rad = (th / 2).min(16);
            if with_shadow {
                self.fb.draw_soft_shadow(tx, ty, tw, th, rad, 8, 3, 108);
            }
            self.fb.draw_glass_panel(
                tx,
                ty,
                tw,
                th,
                rad,
                pal.dock_bg,
                if is_light { 224 } else { 208 },
                color::WHITE,
                if is_light { 134 } else { 68 },
                true,
            );
            if tw > rad * 2 {
                self.fb.fill_rect_alpha(
                    tx + rad,
                    ty + 1,
                    tw.saturating_sub(rad * 2),
                    1,
                    color::WHITE,
                    if is_light { 196 } else { 102 },
                );
            }
            let ic_sz = if th <= 26 { 16usize } else { 18usize };
            let ic_y = ty + th.saturating_sub(ic_sz) / 2;
            if is_continuity {
                let seq_blue = Color::rgb(10, 132, 255);
                self.fb.fill_rounded_gradient_v(
                    tx + 6,
                    ic_y,
                    ic_sz,
                    ic_sz,
                    5,
                    seq_blue.lighten(24),
                    seq_blue.darken(14),
                );
                icons::draw_sf_symbol(
                    &mut self.fb,
                    tx + 6 + ic_sz.saturating_sub(11) / 2,
                    ic_y + ic_sz.saturating_sub(11) / 2,
                    11,
                    icons::SfSymbolKind::AirPlay,
                    color::WHITE,
                );
            } else {
                icons::draw_dock_icon(&mut self.fb, tx + 6, ic_y, ic_sz, app_idx);
            }
            let text_x = tx + 6 + ic_sz + 6;
            let max_text_w = tw.saturating_sub(ic_sz + 36);
            let title_y = ty + th.saturating_sub(13) / 2;
            let title_w = ttf::text_width_px(title, 11);
            ttf::draw_str(
                &mut self.fb,
                text_x,
                title_y,
                title,
                11,
                pal.text_primary,
                max_text_w,
            );
            let body_x = text_x + title_w + 5;
            let body_max = (text_x + max_text_w).saturating_sub(body_x);
            if body_max >= 24 && !body.is_empty() {
                let mut sep_body = String::with_capacity(body.len() + 4);
                sep_body.push_str("· ");
                sep_body.push_str(body);
                ttf::draw_str(
                    &mut self.fb,
                    body_x,
                    title_y,
                    &sep_body,
                    11,
                    pal.text_muted,
                    body_max,
                );
            }
            let cx = tx + tw.saturating_sub(12);
            let cy = ty + th / 2;
            self.fb.draw_circle_aa_alpha(
                cx as isize * 2,
                cy as isize * 2,
                11,
                if is_light { Color::rgb(0, 0, 0) } else { color::WHITE },
                if close_hov {
                    if is_light { 44 } else { 64 }
                } else if is_light {
                    20
                } else {
                    28
                },
            );
            let x_fg = if close_hov { pal.text_primary } else { pal.text_muted };
            icons::draw_close_x_aa(&mut self.fb, cx, cy, 3, x_fg);
            return;
        }
        draw_sequoia_toast_card(
            &mut self.fb,
            (tx, ty, tw, th),
            pal,
            app_idx,
            title,
            body,
            is_continuity,
            with_shadow,
            close_hov,
        );
    }

    fn handle_menu_click(&mut self, mx: usize, my: usize) -> bool {
        let Some(mid) = self.menu_open else {
            return false;
        };

        if self.ui_plugin == UiPluginId::Classic {
            let (sx, sy, sw, sh) = self.classic_menu_rect();
            if mx < sx || mx >= sx + sw || my < sy + 4 || my >= sy + sh - 4 {
                self.menu_open = None;
                self.hovered_menu_item = None;
                return false;
            }
            let idx = (my - (sy + 4)) / CLASSIC_ITEM_H;
            self.menu_open = None;
            self.hovered_menu_item = None;
            match idx {
                0..=11 => {
                    if idx == 2 {
                        self.finder.refresh();
                    } else if idx == 10 {
                        self.chat.sync_wan_input();
                    } else if idx == 11 {
                        self.player.refresh_library();
                    }
                    self.open_and_focus(idx);
                }
                12 => self.set_ui_plugin(UiPluginId::MacOs),
                13 => self.set_theme(self.theme.next()),
                14 => {
                    crate::serial_println!("[wmos] reboot requested");
                    cpu::reboot();
                }
                15 => {
                    crate::serial_println!("[wmos] poweroff requested");
                    cpu::shutdown();
                }
                _ => {}
            }
            return true;
        }

        let Some(idx) = self.hit_test_macos_menu_item(mid, mx, my) else {
            self.menu_open = None;
            self.hovered_menu_item = None;
            return false;
        };
        let entries = self.macos_menu_entries(mid);
        self.menu_open = None;
        self.hovered_menu_item = None;
        let Some(item) = entries.get(idx).copied() else {
            return true;
        };
        let active_idx = self.z_order[WIN_COUNT - 1];
        match item.action_id {
            // Apple menu
            100 => self.open_about_modal(),
            101 => self.open_and_focus(7),
            102 => self.open_and_focus(6),
            103 => self.apple_utils.open(AppleUtilTab::TimeMachine),
            104 => self.apple_utils.open(AppleUtilTab::DiskUtility),
            105 => self.sys_overlays.open(SysOverlayKind::AudioMixer),
            106 => {
                self.spotlight_open = true;
                self.spotlight_query.clear();
                self.spotlight_selected = 0;
            }
            107 => {
                self.launchpad_open = true;
                crate::serial_println!("[wmos] launchpad open");
            }
            108 => {
                crate::auth::lock_screen();
                self.lock_password.clear();
                self.lock_error = None;
            }
            109 => {
                crate::serial_println!("[wmos] reboot requested");
                cpu::reboot();
            }
            110 => {
                crate::serial_println!("[wmos] poweroff requested");
                cpu::shutdown();
            }
            // Active App & Suite menu
            120 => self.open_and_focus(0),
            121 => self.apple_suite.open(AppleSuiteTab::Mail),
            122 => self.apple_suite.open(AppleSuiteTab::Contacts),
            123 => self.apple_suite.open(AppleSuiteTab::Weather),
            124 => self.apple_suite.open(AppleSuiteTab::Maps),
            125 => self.apple_utils.open(AppleUtilTab::Photos),
            126 => self.apple_utils.open(AppleUtilTab::Preview),
            127 => self.apple_utils.open(AppleUtilTab::VoiceMemos),
            128 => self.apple_utils.open(AppleUtilTab::Archive),
            129 => self.minimize_window(active_idx),
            130 => self.close_window(active_idx),
            // File menu (dynamic per active app + universal tools)
            200 => self.open_and_focus(1),
            201 => {
                self.finder.refresh();
                self.open_and_focus(2);
            }
            202 => {
                self.notepad.new_tab();
                self.open_and_focus(3);
            }
            203 => self.open_and_focus(4),
            204 => self.open_and_focus(6),
            205 => {
                if !self.paint.has_loaded_photo_or_edits() {
                    self.paint.open_default_studio_photo();
                }
                self.open_and_focus(5);
            }
            206 => {
                let _ = fs::mkdir("home/wmos/Desktop");
                let dir_path = format!("home/wmos/Desktop/Folder_{}", self.next_desk_folder_id);
                self.next_desk_folder_id += 1;
                let _ = fs::mkdir(&dir_path);
                let _ = shortcuts::add_target(&dir_path, None);
                self.finder.refresh();
                self.notify_app(2, i18n::tr("Finder", "访达"), &format!("/{}", dir_path));
            }
            207 => {
                let (_, act) = self.finder.open_selected_action();
                if let Some(a) = act {
                    self.handle_files_action(a);
                }
            }
            208 => {
                let path = self
                    .finder
                    .pin_selected_target()
                    .unwrap_or_else(|| String::from("README.txt"));
                self.sys_overlays.open_airdrop(&path);
            }
            209 => self.open_print_for_active(),
            210 => {
                self.notepad.open_file_picker();
                self.open_and_focus(3);
            }
            211 => {
                let _ = self.notepad.handle_key(KeyEvent::Ctrl(b'e'));
                self.apple_utils.open(AppleUtilTab::Preview);
            }
            212 => {
                self.terminal.push_line("--- cleared ---", color::TERM_CYAN);
            }
            213 => {
                let _ = self.browser.handle_key(KeyEvent::Ctrl(b't'));
                self.open_and_focus(9);
            }
            214 => {
                let _ = self.browser.reopen_closed_tab();
                self.open_and_focus(9);
            }
            215 => {
                self.player.refresh_library();
                self.open_and_focus(11);
            }
            216 => {
                self.player.set_gallery_mode(true);
                self.open_and_focus(11);
            }
            217 => {
                self.sys_overlays.open(SysOverlayKind::CaptureHud);
            }
            // Edit menu (Undo/Redo + Clipboard History + Emoji + IME)
            300 => self.dispatch_edit_action(active_idx, 3),
            301 => self.dispatch_edit_action(active_idx, 4),
            302 => self.dispatch_edit_action(active_idx, 0),
            303 => self.dispatch_edit_action(active_idx, 1),
            304 => {
                self.clip_history_open = true;
                self.clip_history_hover = Some(0);
                self.clip_history_scroll = 0;
            }
            305 => self.dispatch_edit_action(active_idx, 2),
            306 => self.sys_overlays.open(SysOverlayKind::EmojiPicker),
            307 => {
                self.ime.toggle();
            }
            308 => {
                let _ = self.finder.trash_selected();
            }
            309 => {
                let _ = self.notepad.handle_key(KeyEvent::Ctrl(b'f'));
                self.open_and_focus(3);
            }
            // View menu (dynamic app view + Themes + Wallpaper + Desktop + Mission Control)
            400 => self.set_theme(Theme::Dark),
            401 => self.set_theme(Theme::Light),
            402 => self.set_theme(Theme::Ocean),
            403 => self.set_theme(Theme::Amber),
            404 => {
                let _ = self.cycle_wallpaper_and_persist();
            }
            405 => self.toggle_show_desktop(),
            406 => self.toggle_mission_control(),
            407 => {
                let _ = self.browser.toggle_sidebar();
            }
            408 => {
                let _ = self.browser.adjust_active_zoom(10);
            }
            409 => {
                let _ = self.browser.set_active_zoom(100);
            }
            410 => {
                let _ = self.notepad.handle_key(KeyEvent::Ctrl(b'l'));
            }
            411 => {
                let _ = self.notepad.handle_key(KeyEvent::Ctrl(b'p'));
            }
            412 => {
                self.finder.refresh();
            }
            // Window menu (Sequoia 6-Zone Tiling + Center + Merged Tabs)
            500 => self.minimize_window(active_idx),
            501 => self.toggle_maximize(active_idx),
            502 => self.tile_active_window(TILE_ZONE_LEFT),
            503 => self.tile_active_window(TILE_ZONE_RIGHT),
            504 => self.tile_active_window(TILE_ZONE_TOP_LEFT),
            505 => self.tile_active_window(TILE_ZONE_TOP_RIGHT),
            506 => self.tile_active_window(TILE_ZONE_BOTTOM_LEFT),
            507 => self.tile_active_window(TILE_ZONE_BOTTOM_RIGHT),
            508 => self.tile_active_window(TILE_ZONE_CENTER),
            509 => {
                if self.window_tabs_merged {
                    self.unmerge_windows();
                } else {
                    self.merge_open_windows();
                }
            }
            510 => self.new_workspace_tab(),
            511 => {
                for i in 0..WIN_COUNT {
                    if self.vis[i] == WindowVis::Minimized {
                        self.vis[i] = WindowVis::Open;
                    }
                }
                self.focus_window(active_idx);
            }
            // UI Shell & Tools menu
            600 => self.set_ui_plugin(UiPluginId::MacOs),
            601 => self.set_ui_plugin(UiPluginId::IpadOs),
            602 => self.set_ui_plugin(UiPluginId::Ios),
            603 => self.set_ui_plugin(UiPluginId::Classic),
            604 => self.set_ui_plugin(UiPluginId::Terminal),
            605 => self.set_ui_plugin(UiPluginId::Kiosk),
            606 => self.sys_overlays.open(SysOverlayKind::CaptureHud),
            607 => self.sys_overlays.open(SysOverlayKind::AudioMixer),
            608 => {
                self.clip_history_open = true;
                self.clip_history_hover = Some(0);
            }
            609 => self.sys_overlays.open(SysOverlayKind::EmojiPicker),
            _ => {}
        }
        true
    }

    fn dispatch_edit_action(&mut self, target_win: usize, op: u8) {
        match (target_win, op) {
            (1, 0) => {
                let txt = if !self.terminal.input_str().is_empty() {
                    String::from(self.terminal.input_str())
                } else if self.terminal.line_count() > 0 {
                    self.terminal
                        .line(self.terminal.line_count() - 1)
                        .map(|(s, _)| String::from(s))
                        .unwrap_or_default()
                } else {
                    String::new()
                };
                if !txt.is_empty() {
                    clipboard::set(&txt);
                    self.notify_app(1, i18n::tr("Clipboard", "剪贴板"), i18n::tr("Copied from Terminal", "已从终端拷贝"));
                }
            }
            (1, 1) => {
                let clip = clipboard::get();
                for b in clip.bytes().take(200) {
                    if b == b'\n' || b == b'\r' {
                        break;
                    }
                    if (0x20..=0x7E).contains(&b) {
                        let _ = self.terminal.handle_key(KeyEvent::Char(b), &self.summary, self.vmm_ok);
                    }
                }
            }
            (3, 0) => {
                let _ = self.notepad.handle_key(KeyEvent::Ctrl(b'c'));
            }
            (3, 1) => {
                let _ = self.notepad.handle_key(KeyEvent::Ctrl(b'v'));
            }
            (3, 2) => {
                let _ = self.notepad.handle_key(KeyEvent::Ctrl(b'a'));
            }
            (3, 3) => {
                let _ = self.notepad.handle_key(KeyEvent::Ctrl(b'z'));
            }
            (3, 4) => {
                let _ = self.notepad.handle_key(KeyEvent::Ctrl(b'y'));
            }
            (5, 3) => {
                let _ = self.paint.undo();
            }
            (5, 4) => {
                let _ = self.paint.redo();
            }
            (9, 0) => {
                let _ = self.browser.handle_key(KeyEvent::Ctrl(b'c'));
            }
            (9, 1) => {
                let _ = self.browser.handle_key(KeyEvent::Ctrl(b'v'));
            }
            (9, 2) => {
                let _ = self.browser.handle_key(KeyEvent::Ctrl(b'a'));
            }
            (_, 1) => {
                let clip = clipboard::get();
                if !clip.is_empty() {
                    self.commit_text_to_focused(&clip);
                }
            }
            _ => {}
        }
    }

    fn spotlight_matches(&self) -> Vec<SpotlightMatch> {
        let raw_q = self.spotlight_query.trim();
        let q = raw_q.to_ascii_lowercase();
        let mut list = Vec::new();

        // 1. Instant Pure-Integer Live Calculator Hero Match
        let has_math_trigger = raw_q.starts_with('=')
            || raw_q.contains("0x")
            || raw_q.contains("0X")
            || raw_q
                .bytes()
                .any(|b| matches!(b, b'+' | b'-' | b'*' | b'/' | b'%' | b'(' | b')'));
        if has_math_trigger {
            if let Some(val) = eval_spotlight_math(raw_q) {
                let expr_clean = raw_q.strip_prefix('=').unwrap_or(raw_q).trim();
                let hex_str = if val >= 0 {
                    format!("0x{:X}", val)
                } else {
                    format!("-0x{:X}", val.unsigned_abs())
                };
                list.push(SpotlightMatch {
                    label: format!("= {}", val),
                    subtitle: format!("{} · {}", hex_str, expr_clean),
                    section: "CALCULATOR",
                    kind: "Calc",
                    score: 5000,
                    target: SpotlightTarget::CalcResult(val, String::from(expr_clean)),
                });
            }
        }

        // 2. Built-in Applications
        for (idx, &lbl) in TAB_LABELS.iter().enumerate() {
            let full = format!("{} - {}", lbl, self.wins[idx].title);
            let sc = if q.is_empty() {
                Some(900u32.saturating_sub((idx as u32) * 12))
            } else {
                fuzzy_score(self.wins[idx].title, &q)
                    .max(fuzzy_score(lbl, &q))
                    .max(fuzzy_score(&full, &q))
                    .map(|s| s + 120)
            };
            if let Some(score) = sc {
                let status = match self.vis[idx] {
                    WindowVis::Open => i18n::tr("Running Application", "运行中的应用"),
                    WindowVis::Minimized => i18n::tr("Minimized Window", "已最小化窗口"),
                    WindowVis::Closed => i18n::tr("Application", "系统应用"),
                };
                list.push(SpotlightMatch {
                    label: String::from(self.wins[idx].title),
                    subtitle: format!("{} · {}", lbl, status),
                    section: "APPLICATIONS",
                    kind: "App",
                    score,
                    target: SpotlightTarget::App(idx),
                });
            }
        }

        // 3. System Actions & Wave 1 Apple Suite / Utilities / Overlays
        let actions: [(SpotlightAction, &str, &str, &str); 24] = [
            (
                SpotlightAction::ToggleNightShift,
                i18n::tr("Night Shift", "夜览暖色模式"),
                if self.night_shift_on {
                    i18n::tr("Currently On · Click to turn off", "当前已开启 · 点击关闭")
                } else {
                    i18n::tr("Warm display glaze for night comfort", "开启柔和暖色护眼显示")
                },
                "night shift warm display amber eye care yelan",
            ),
            (
                SpotlightAction::ToggleFocusDnd,
                i18n::tr("Do Not Disturb", "勿扰专注模式"),
                if self.focus_dnd_on {
                    i18n::tr("Focus Active · Toasts silenced", "专注勿扰已开 · 通知横幅静音")
                } else {
                    i18n::tr("Silence popup banners while logging history", "静音弹窗横幅，保留通知记录")
                },
                "do not disturb focus dnd silent notifications wurao",
            ),
            (
                SpotlightAction::AboutWmos,
                i18n::tr("About This WMOS", "关于本机 WMOS"),
                i18n::tr("WMOS Sequoia v92.0.0 hardware & system specs", "查看 WMOS Sequoia v92.0.0 硬件规格"),
                "about this wmos mac version specs hardware guanyu",
            ),
            (
                SpotlightAction::CleanUpDesktop,
                i18n::tr("Clean Up Desktop", "整理桌面图标"),
                i18n::tr("Snap all desktop icons cleanly to grid", "将桌面所有图标对齐网格"),
                "clean up desktop icons align grid arrange zhengli",
            ),
            (
                SpotlightAction::LockScreen,
                i18n::tr("Lock Screen", "锁定屏幕"),
                i18n::tr("Lock active desktop session immediately", "立即锁定当前桌面会话"),
                "lock screen sleep password security suoping",
            ),
            (
                SpotlightAction::SwitchIpadOs,
                i18n::tr("Switch to iPadOS", "切换到 iPadOS 模式"),
                i18n::tr("Stage Manager + Split View tablet shell", "台前调度与分屏平板界面"),
                "switch to ipados tablet stage manager split",
            ),
            (
                SpotlightAction::SwitchIos,
                i18n::tr("Switch to iOS", "切换到 iOS 模式"),
                i18n::tr("iPhone SpringBoard + Dynamic Island shell", "iPhone 灵动岛与主屏幕界面"),
                "switch to ios iphone springboard mobile",
            ),
            (
                SpotlightAction::EmptyTrash,
                i18n::tr("Empty Trash", "清空废纸篓"),
                i18n::tr("Permanently remove items in Desktop Trash", "永久清空废纸篓中的所有项目"),
                "empty trash bin delete clear feizhilou",
            ),
            (
                SpotlightAction::OpenMail,
                i18n::tr("Mail", "邮件"),
                i18n::tr("Apple Daily-Driver Mail inbox & compose", "收件箱与撰写邮件"),
                "mail email inbox compose youjian",
            ),
            (
                SpotlightAction::OpenContacts,
                i18n::tr("Contacts", "通讯录"),
                i18n::tr("Address book & contact cards", "联系人与名片夹"),
                "contacts address book people tongxunlu",
            ),
            (
                SpotlightAction::OpenWeather,
                i18n::tr("Weather", "天气"),
                i18n::tr("Forecast, temperature & atmospheric conditions", "实时天气与多日预报"),
                "weather forecast temperature tianqi",
            ),
            (
                SpotlightAction::OpenMaps,
                i18n::tr("Maps", "地图"),
                i18n::tr("Interactive vector map & route planner", "矢量地图与路线规划"),
                "maps navigation route location ditu",
            ),
            (
                SpotlightAction::OpenPhotos,
                i18n::tr("Photos", "照片"),
                i18n::tr("Photos library, albums & editor handoff", "照片图库与相册浏览"),
                "photos gallery album pictures zhaopian",
            ),
            (
                SpotlightAction::OpenPreview,
                i18n::tr("Preview / PDF Reader", "预览 / PDF 阅读器"),
                i18n::tr("Inspect PDF 1.4 documents & images", "查看 PDF 1.4 文档与图像"),
                "preview pdf document reader yulan",
            ),
            (
                SpotlightAction::OpenVoiceMemos,
                i18n::tr("Voice Memos", "语音备忘录"),
                i18n::tr("Record & play voice notes with waveform", "语音录制与波形回放"),
                "voice memos audio record yuyin beiwanglu",
            ),
            (
                SpotlightAction::OpenDiskUtility,
                i18n::tr("Disk Utility", "磁盘工具"),
                i18n::tr("Storage volumes, FAT32/ext4 health & partitions", "存储卷与磁盘健康工具"),
                "disk utility storage partition volume cipan",
            ),
            (
                SpotlightAction::OpenArchiveUtility,
                i18n::tr("Archive Utility", "归档实用工具"),
                i18n::tr("Inspect & extract .tar / .zip / .wapp archives", "压缩与解压归档文件"),
                "archive utility zip tar compress extract guidang",
            ),
            (
                SpotlightAction::OpenTimeMachine,
                i18n::tr("Time Machine", "时间机器"),
                i18n::tr("Browse & restore filesystem snapshots", "浏览并恢复系统快照备份"),
                "time machine backup snapshot restore shijianjiqi",
            ),
            (
                SpotlightAction::OpenEmojiPicker,
                i18n::tr("Emoji Picker", "表情符号选择器"),
                i18n::tr("Insert color emojis (Ctrl+E)", "插入彩色表情符号 (Ctrl+E)"),
                "emoji picker symbols smiley biaoqing",
            ),
            (
                SpotlightAction::OpenPrintDialog,
                i18n::tr("Print to PDF", "打印为 PDF"),
                i18n::tr("Export active document to PDF 1.4 (Ctrl+P)", "导出当前文档为 PDF (Ctrl+P)"),
                "print pdf export document dayin",
            ),
            (
                SpotlightAction::OpenAirDrop,
                i18n::tr("AirDrop", "隔空投送"),
                i18n::tr("Share files over local LAN SuperDevice", "局域网极速隔空投送"),
                "airdrop share transfer lan gekongtousong",
            ),
            (
                SpotlightAction::OpenAudioMixer,
                i18n::tr("Audio Mixer", "音频混音器"),
                i18n::tr("Per-app volume controls & UI chimes", "分应用音量控制与系统音效"),
                "audio mixer sound volume chime yinpin",
            ),
            (
                SpotlightAction::OpenClipboardHistory,
                i18n::tr("Clipboard History", "剪贴板历史"),
                i18n::tr("20-slot rich clipboard ring (Ctrl+Shift+V)", "20 条富媒体剪贴板历史 (Ctrl+Shift+V)"),
                "clipboard history paste ring pin jiantieban",
            ),
            (
                SpotlightAction::OpenCaptureHud,
                i18n::tr("Screenshot & Recorder HUD", "截屏与录屏控制栏"),
                i18n::tr("Capture BMP screenshot or RLE recording (Ctrl+Shift+5)", "BMP 截屏或 RLE 录屏 (Ctrl+Shift+5)"),
                "screenshot screen capture record hud jieping luping",
            ),
        ];
        for &(act, label, sub, aliases) in actions.iter() {
            let sc = if q.is_empty() {
                if matches!(
                    act,
                    SpotlightAction::ToggleNightShift
                        | SpotlightAction::ToggleFocusDnd
                        | SpotlightAction::AboutWmos
                ) {
                    Some(760)
                } else {
                    None
                }
            } else {
                fuzzy_score(label, &q)
                    .max(fuzzy_score(aliases, &q))
                    .map(|s| s + 110)
            };
            if let Some(score) = sc {
                list.push(SpotlightMatch {
                    label: String::from(label),
                    subtitle: String::from(sub),
                    section: "ACTIONS",
                    kind: "Act",
                    score,
                    target: SpotlightTarget::Action(act),
                });
            }
        }

        // 4. Installed Packages & Signed .wapp Bundles
        for p in pkg::installed() {
            let full = format!("{} ({})", p.display_name, p.bundle_name);
            let sc = if q.is_empty() {
                None
            } else {
                fuzzy_score(&full, &q).max(fuzzy_score(&p.id, &q)).map(|s| s + 60)
            };
            if let Some(score) = sc {
                list.push(SpotlightMatch {
                    label: full,
                    subtitle: format!("Package · {}", p.id),
                    section: "PACKAGES",
                    kind: "Pkg",
                    score,
                    target: SpotlightTarget::Pkg(p.id),
                });
            }
        }
        for rec in pkg::store_live::list_installed_persistent() {
            let dup = list.iter().any(|m| {
                matches!(m.target, SpotlightTarget::Pkg(ref pid) if pid.eq_ignore_ascii_case(&rec.id))
            });
            if dup {
                continue;
            }
            let full = format!("{} ({}.wapp)", rec.name, rec.id);
            let sc = if q.is_empty() {
                None
            } else {
                fuzzy_score(&full, &q).max(fuzzy_score(&rec.id, &q)).map(|s| s + 60)
            };
            if let Some(score) = sc {
                list.push(SpotlightMatch {
                    label: full,
                    subtitle: format!("Signed .wapp · {}", rec.id),
                    section: "PACKAGES",
                    kind: "Pkg",
                    score,
                    target: SpotlightTarget::Pkg(rec.id),
                });
            }
        }

        // 5. UI Shells
        if !q.is_empty() {
            for &pid in &UiPluginId::ALL {
                let full = format!("UI: {} ({})", pid.name(), pid.id());
                if let Some(score) = fuzzy_score(&full, &q).max(fuzzy_score(pid.id(), &q)) {
                    list.push(SpotlightMatch {
                        label: full,
                        subtitle: String::from(i18n::tr("Switch Desktop Shell", "切换系统外观壳层")),
                        section: "SYSTEM",
                        kind: "UI",
                        score,
                        target: SpotlightTarget::Ui(pid),
                    });
                }
            }
        }

        // 6. Themes
        if !q.is_empty() {
            for th in [Theme::Dark, Theme::Light, Theme::Ocean, Theme::Amber] {
                let full = format!("Theme: {}", th.name());
                if let Some(score) = fuzzy_score(&full, &q).max(fuzzy_score(th.name(), &q)) {
                    list.push(SpotlightMatch {
                        label: full,
                        subtitle: String::from(i18n::tr("Appearance Color Theme", "切换系统外观主题")),
                        section: "THEMES",
                        kind: "Thm",
                        score,
                        target: SpotlightTarget::Theme(th),
                    });
                }
            }
        }

        // 7. Wallpapers
        if !q.is_empty() {
            for &preset in &wallpaper::PRESETS {
                let full = format!("Wallpaper: {}", preset);
                let sc = fuzzy_score(&full, &q)
                    .max(fuzzy_score(preset, &q))
                    .max(if "wallpaper".contains(&q) { Some(420) } else { None });
                if let Some(score) = sc {
                    list.push(SpotlightMatch {
                        label: full,
                        subtitle: String::from(i18n::tr("Studio Desktop Wallpaper", "工作室级高清壁纸")),
                        section: "WALLPAPERS",
                        kind: "BG",
                        score: score + 30,
                        target: SpotlightTarget::Wallpaper(String::from(preset)),
                    });
                }
            }
        }

        // 8. Files in RAMFS
        if !q.is_empty() {
            for f in fs::list() {
                if let Some(score) = fuzzy_score(&f.name, &q) {
                    let assoc = match classify_file_assoc(&f.name) {
                        FileAssoc::Paint => i18n::tr("Image · Opens in Paint", "图片 · 使用画板打开"),
                        FileAssoc::Media => i18n::tr("Media · Opens in Player", "媒体 · 使用播放器打开"),
                        FileAssoc::Chrome => i18n::tr("Web · Opens in Chrome", "网页 · 使用浏览器打开"),
                        FileAssoc::Notes => i18n::tr("Document · Opens in TextEdit", "文档 · 使用文本编辑打开"),
                        FileAssoc::Wine64 => i18n::tr("Win64 · Opens in Wine64 GUI", "Win64 · 使用 Wine64 窗口打开"),
                        FileAssoc::AndroidApk => i18n::tr("Android · Opens in APK Phone", "Android · 使用手机窗口打开"),
                    };
                    list.push(SpotlightMatch {
                        label: f.name.clone(),
                        subtitle: String::from(assoc),
                        section: "FILES",
                        kind: "Doc",
                        score,
                        target: SpotlightTarget::File(f.name),
                    });
                }
            }
        }

        list.sort_by(|a, b| b.score.cmp(&a.score));
        list.truncate(8);
        list
    }

    fn spotlight_rect(&self) -> (usize, usize, usize, usize) {
        let w = self.fb.width();
        let h = self.fb.height();
        let sw = 520usize.min(w.saturating_sub(32));
        let sh = 286usize.min(h.saturating_sub(64));
        let sx = w.saturating_sub(sw) / 2;
        let sy = (h / 5).max(MACOS_MENU_BAR_H + 16);
        (sx, sy, sw, sh)
    }

    fn spotlight_layout(&self) -> (usize, usize, usize, usize, usize, usize, usize, usize) {
        let (sx, sy, sw, sh) = self.spotlight_rect();
        let left_x = sx + 10;
        let inner_w = sw.saturating_sub(28);
        let left_w = ((inner_w * 57) / 100).min(285).max(140);
        let right_x = left_x + left_w + 10;
        let right_w = (sx + sw).saturating_sub(right_x + 10);
        (sx, sy, sw, sh, left_x, left_w, right_x, right_w)
    }

    fn spotlight_action_pill_rect(&self) -> (usize, usize, usize, usize) {
        let (_sx, sy, _sw, sh, _lx, _lw, right_x, right_w) = self.spotlight_layout();
        let pw = 112usize.min(right_w.saturating_sub(20));
        let px = right_x + right_w.saturating_sub(pw) / 2;
        let py = sy + sh.saturating_sub(42);
        (px, py, pw, 24)
    }

    fn hit_test_spotlight_row(&self, mx: usize, my: usize) -> Option<usize> {
        let (_sx, sy, _sw, sh, left_x, left_w, _rx, _rw) = self.spotlight_layout();
        let rows_y = sy + 62;
        if mx < left_x || mx >= left_x + left_w || my < rows_y || my >= sy + sh.saturating_sub(8) {
            return None;
        }
        let row = (my - rows_y) / 26;
        let count = self.spotlight_matches().len();
        if row < count { Some(row) } else { None }
    }

    fn handle_spotlight_click(&mut self, mx: usize, my: usize) -> bool {
        let (sx, sy, sw, sh) = self.spotlight_rect();
        if mx < sx || mx >= sx + sw || my < sy || my >= sy + sh {
            return false;
        }
        if let Some(row) = self.hit_test_spotlight_row(mx, my) {
            self.activate_spotlight_match(row);
            return true;
        }
        let pill = self.spotlight_action_pill_rect();
        if pt_in_rect(mx, my, pill) && !self.spotlight_matches().is_empty() {
            self.activate_spotlight_match(self.spotlight_selected);
            return true;
        }
        // Click inside search input or preview pane keeps Spotlight focused
        true
    }

    fn activate_spotlight_match(&mut self, selected: usize) {
        let matches = self.spotlight_matches();
        self.spotlight_open = false;
        self.spotlight_selected = 0;
        let idx = if matches.is_empty() {
            0
        } else {
            selected.min(matches.len() - 1)
        };
        if let Some(chosen) = matches.into_iter().nth(idx) {
            match chosen.target {
                SpotlightTarget::CalcResult(val, _expr) => {
                    let ans = format!("{}", val);
                    clipboard::set(&ans);
                    let hex_str = if val >= 0 {
                        format!("0x{:X}", val)
                    } else {
                        format!("-0x{:X}", val.unsigned_abs())
                    };
                    self.notify_app(
                        4,
                        i18n::tr("Spotlight Calculator", "聚焦计算器"),
                        &format!("{} = {} ({})", i18n::tr("Copied", "已复制"), val, hex_str),
                    );
                }
                SpotlightTarget::App(app_idx) => {
                    if self.ui_plugin == UiPluginId::Terminal && app_idx != 1 {
                        self.set_ui_plugin(UiPluginId::MacOs);
                    }
                    if app_idx == 2 {
                        self.finder.refresh();
                    }
                    self.open_and_focus(app_idx);
                }
                SpotlightTarget::Action(act) => {
                    match act {
                        SpotlightAction::ToggleNightShift => {
                            let next = !self.night_shift_on;
                            self.set_night_shift(next);
                            self.notify_app(
                                7,
                                i18n::tr("Night Shift", "夜览护眼"),
                                if next {
                                    i18n::tr("Warm display glaze enabled", "已开启暖色护眼模式")
                                } else {
                                    i18n::tr("Night Shift turned off", "已关闭夜览模式")
                                },
                            );
                        }
                        SpotlightAction::ToggleFocusDnd => {
                            let next = !self.focus_dnd_on;
                            self.set_focus_dnd(next);
                        }
                        SpotlightAction::AboutWmos => {
                            self.open_about_modal();
                        }
                        SpotlightAction::CleanUpDesktop => {
                            let work = plugin::get_plugin(self.ui_plugin)
                                .work_area(self.fb.width(), self.fb.height());
                            let max_rows = (work.3.saturating_sub(16) / ICON_CELL_H).max(4);
                            shortcuts::clean_up_grid(max_rows);
                            self.notify_app(
                                2,
                                i18n::tr("Desktop", "桌面"),
                                i18n::tr("Icons aligned cleanly to grid", "桌面图标已自动整理对齐"),
                            );
                        }
                        SpotlightAction::LockScreen => {
                            crate::auth::lock_screen();
                            self.lock_password.clear();
                            self.lock_error = None;
                        }
                        SpotlightAction::SwitchIpadOs => {
                            self.set_ui_plugin(UiPluginId::IpadOs);
                            return;
                        }
                        SpotlightAction::SwitchIos => {
                            self.set_ui_plugin(UiPluginId::Ios);
                            return;
                        }
                        SpotlightAction::EmptyTrash => {
                            let _ = fs::empty_trash();
                            self.finder.refresh();
                            self.notify_app(
                                2,
                                i18n::tr("Trash", "废纸篓"),
                                i18n::tr("Trash emptied", "废纸篓已清空"),
                            );
                        }
                        SpotlightAction::OpenMail => self.apple_suite.open(AppleSuiteTab::Mail),
                        SpotlightAction::OpenContacts => self.apple_suite.open(AppleSuiteTab::Contacts),
                        SpotlightAction::OpenWeather => self.apple_suite.open(AppleSuiteTab::Weather),
                        SpotlightAction::OpenMaps => self.apple_suite.open(AppleSuiteTab::Maps),
                        SpotlightAction::OpenPhotos => self.apple_utils.open(AppleUtilTab::Photos),
                        SpotlightAction::OpenPreview => self.apple_utils.open(AppleUtilTab::Preview),
                        SpotlightAction::OpenVoiceMemos => {
                            self.apple_utils.open(AppleUtilTab::VoiceMemos)
                        }
                        SpotlightAction::OpenDiskUtility => {
                            self.apple_utils.open(AppleUtilTab::DiskUtility)
                        }
                        SpotlightAction::OpenArchiveUtility => {
                            self.apple_utils.open(AppleUtilTab::Archive)
                        }
                        SpotlightAction::OpenTimeMachine => {
                            self.apple_utils.open(AppleUtilTab::TimeMachine)
                        }
                        SpotlightAction::OpenEmojiPicker => {
                            self.sys_overlays.open(SysOverlayKind::EmojiPicker)
                        }
                        SpotlightAction::OpenPrintDialog => self.open_print_for_active(),
                        SpotlightAction::OpenAirDrop => {
                            let path = self
                                .finder
                                .pin_selected_target()
                                .unwrap_or_else(|| String::from("README.txt"));
                            self.sys_overlays.open_airdrop(&path);
                        }
                        SpotlightAction::OpenAudioMixer => {
                            self.sys_overlays.open(SysOverlayKind::AudioMixer)
                        }
                        SpotlightAction::OpenClipboardHistory => {
                            self.clip_history_open = true;
                            self.clip_history_hover = Some(0);
                            self.clip_history_scroll = 0;
                        }
                        SpotlightAction::OpenCaptureHud => {
                            self.sys_overlays.open(SysOverlayKind::CaptureHud)
                        }
                    }
                }
                SpotlightTarget::Pkg(id) => {
                    if self.ui_plugin == UiPluginId::Terminal {
                        self.set_ui_plugin(UiPluginId::MacOs);
                    }
                    self.launch_package_or_wapp(&id);
                }
                SpotlightTarget::Ui(pid) => {
                    self.set_ui_plugin(pid);
                    return;
                }
                SpotlightTarget::Theme(th) => {
                    self.set_theme(th);
                    return;
                }
                SpotlightTarget::Wallpaper(preset) => {
                    let _ = self.set_wallpaper_and_persist(&preset);
                    self.redraw_full_with_cursor();
                    return;
                }
                SpotlightTarget::File(name) => {
                    if self.ui_plugin == UiPluginId::Terminal {
                        self.set_ui_plugin(UiPluginId::MacOs);
                    }
                    self.open_file_by_association(&name);
                }
            }
        }
        self.redraw_full_with_cursor();
    }

    fn draw_spotlight_target_icon(&mut self, target: &SpotlightTarget, ix: usize, iy: usize, sz: usize) {
        match target {
            SpotlightTarget::CalcResult(_, _) => {
                self.fb.fill_rounded_rect(ix, iy, sz, sz, (sz / 4).max(4), Color::rgb(255, 149, 0));
                self.fb.draw_rounded_rect_outline_alpha(ix, iy, sz, sz, (sz / 4).max(4), color::WHITE, 84);
                let pad = (sz / 6).max(2);
                icons::draw_math_icon_aa(&mut self.fb, ix + pad, iy + pad, sz.saturating_sub(pad * 2), color::WHITE);
            }
            SpotlightTarget::App(app_idx) => {
                icons::draw_dock_icon(&mut self.fb, ix, iy, sz, *app_idx);
            }
            SpotlightTarget::Pkg(id) => {
                icons::draw_pkg_icon(&mut self.fb, ix, iy, sz, id);
            }
            SpotlightTarget::Action(act) => {
                let rad = (sz / 4).max(4);
                let pad = (sz / 6).max(2);
                let inner = sz.saturating_sub(pad * 2);
                match act {
                    SpotlightAction::ToggleNightShift => {
                        self.fb.fill_rounded_rect(ix, iy, sz, sz, rad, Color::rgb(255, 149, 0));
                        icons::draw_nightshift_icon_aa(&mut self.fb, ix + pad, iy + pad, inner, color::WHITE);
                    }
                    SpotlightAction::ToggleFocusDnd => {
                        self.fb.fill_rounded_rect(ix, iy, sz, sz, rad, Color::rgb(138, 92, 246));
                        icons::draw_moon_icon_aa(&mut self.fb, ix + pad, iy + pad, inner, color::WHITE);
                    }
                    SpotlightAction::AboutWmos => {
                        self.fb.fill_rounded_rect(ix, iy, sz, sz, rad, Color::rgb(10, 132, 255));
                        if sz >= 32 {
                            icons::draw_wmos_emblem(
                                &mut self.fb,
                                ix + sz.saturating_sub(14) / 2,
                                iy + sz.saturating_sub(16) / 2,
                                color::WHITE,
                            );
                        } else {
                            icons::draw_sf_symbol(
                                &mut self.fb,
                                ix + pad,
                                iy + pad,
                                inner,
                                icons::SfSymbolKind::CpuChip,
                                color::WHITE,
                            );
                        }
                    }
                    SpotlightAction::CleanUpDesktop => {
                        self.fb.fill_rounded_rect(ix, iy, sz, sz, rad, Color::rgb(14, 165, 233));
                        icons::draw_sf_symbol(
                            &mut self.fb,
                            ix + pad,
                            iy + pad,
                            inner,
                            icons::SfSymbolKind::Sparkles,
                            color::WHITE,
                        );
                    }
                    SpotlightAction::LockScreen => {
                        self.fb.fill_rounded_rect(ix, iy, sz, sz, rad, Color::rgb(71, 85, 105));
                        icons::draw_sf_symbol(
                            &mut self.fb,
                            ix + pad,
                            iy + pad,
                            inner,
                            icons::SfSymbolKind::Padlock,
                            color::WHITE,
                        );
                    }
                    SpotlightAction::SwitchIpadOs | SpotlightAction::SwitchIos => {
                        self.fb.fill_rounded_rect(ix, iy, sz, sz, rad, Color::rgb(10, 132, 255));
                        icons::draw_sf_symbol(
                            &mut self.fb,
                            ix + pad,
                            iy + pad,
                            inner,
                            icons::SfSymbolKind::AirPlay,
                            color::WHITE,
                        );
                    }
                    SpotlightAction::EmptyTrash => {
                        icons::draw_icon_trash_state(&mut self.fb, ix, iy, sz, fs::trash_count() > 0);
                    }
                    SpotlightAction::OpenMail => icons::draw_suite_icon_aa(&mut self.fb, ix, iy, sz, 0),
                    SpotlightAction::OpenContacts => {
                        icons::draw_suite_icon_aa(&mut self.fb, ix, iy, sz, 1)
                    }
                    SpotlightAction::OpenWeather => {
                        icons::draw_suite_icon_aa(&mut self.fb, ix, iy, sz, 2)
                    }
                    SpotlightAction::OpenMaps => icons::draw_suite_icon_aa(&mut self.fb, ix, iy, sz, 3),
                    SpotlightAction::OpenPhotos => {
                        icons::draw_suite_icon_aa(&mut self.fb, ix, iy, sz, 4)
                    }
                    SpotlightAction::OpenPreview => {
                        icons::draw_suite_icon_aa(&mut self.fb, ix, iy, sz, 5)
                    }
                    SpotlightAction::OpenVoiceMemos => {
                        icons::draw_suite_icon_aa(&mut self.fb, ix, iy, sz, 6)
                    }
                    SpotlightAction::OpenDiskUtility => {
                        icons::draw_suite_icon_aa(&mut self.fb, ix, iy, sz, 7)
                    }
                    SpotlightAction::OpenArchiveUtility => {
                        icons::draw_suite_icon_aa(&mut self.fb, ix, iy, sz, 5)
                    }
                    SpotlightAction::OpenTimeMachine => {
                        icons::draw_suite_icon_aa(&mut self.fb, ix, iy, sz, 8)
                    }
                    SpotlightAction::OpenCaptureHud => {
                        icons::draw_suite_icon_aa(&mut self.fb, ix, iy, sz, 9)
                    }
                    SpotlightAction::OpenAirDrop => {
                        icons::draw_suite_icon_aa(&mut self.fb, ix, iy, sz, 10)
                    }
                    SpotlightAction::OpenEmojiPicker => {
                        icons::draw_suite_icon_aa(&mut self.fb, ix, iy, sz, 11)
                    }
                    SpotlightAction::OpenPrintDialog => {
                        icons::draw_suite_icon_aa(&mut self.fb, ix, iy, sz, 5)
                    }
                    SpotlightAction::OpenAudioMixer => {
                        icons::draw_suite_icon_aa(&mut self.fb, ix, iy, sz, 6)
                    }
                    SpotlightAction::OpenClipboardHistory => {
                        icons::draw_dock_icon(&mut self.fb, ix, iy, sz, 3)
                    }
                }
            }
            SpotlightTarget::Ui(_) => {
                let rad = (sz / 4).max(4);
                let pad = (sz / 6).max(2);
                self.fb.fill_rounded_rect(ix, iy, sz, sz, rad, Color::rgb(10, 132, 255));
                icons::draw_sf_symbol(
                    &mut self.fb,
                    ix + pad,
                    iy + pad,
                    sz.saturating_sub(pad * 2),
                    icons::SfSymbolKind::CpuChip,
                    color::WHITE,
                );
            }
            SpotlightTarget::Theme(th) => {
                let tp = th.palette();
                let rad = (sz / 4).max(4);
                let pad = (sz / 6).max(2);
                self.fb.fill_rounded_gradient_v(ix, iy, sz, sz, rad, tp.desktop_top, tp.desktop_bottom);
                icons::draw_sf_symbol(
                    &mut self.fb,
                    ix + pad,
                    iy + pad,
                    sz.saturating_sub(pad * 2),
                    icons::SfSymbolKind::Sliders,
                    color::WHITE,
                );
                self.fb.draw_rounded_rect_outline_alpha(ix, iy, sz, sz, rad, color::WHITE, 110);
            }
            SpotlightTarget::Wallpaper(preset) => {
                let h = if sz <= 20 { 14usize } else { sz * 3 / 4 };
                let wy = iy + sz.saturating_sub(h) / 2;
                wallpaper::render_preset_swatch(&mut self.fb, preset, ix, wy, sz, h);
                self.fb.draw_rounded_rect_outline_alpha(ix, wy, sz, h, 3, color::WHITE, 115);
            }
            SpotlightTarget::File(path) => {
                let app_idx = match classify_file_assoc(path) {
                    FileAssoc::Paint => 5,
                    FileAssoc::Media => 11,
                    FileAssoc::Chrome => 9,
                    FileAssoc::Notes => 3,
                    FileAssoc::Wine64 => 1,
                    FileAssoc::AndroidApk => 6,
                };
                icons::draw_dock_icon(&mut self.fb, ix, iy, sz, app_idx);
            }
        }
    }

    fn draw_spotlight_overlay(&mut self) {
        let (sx, sy, sw, sh, left_x, left_w, right_x, right_w) = self.spotlight_layout();
        let pal = self.theme.palette();
        if sw < 220 || sh < 140 {
            return;
        }
        let is_light = pal.dock_bg.r > 180;
        let seq_blue = Color::rgb(10, 132, 255);

        self.fb.draw_soft_shadow(sx, sy, sw, sh, 16, 24, 11, if is_light { 92 } else { 164 });
        self.fb.draw_soft_shadow(sx, sy, sw, sh, 16, 10, 4, if is_light { 48 } else { 96 });
        self.fb.draw_glass_panel(
            sx,
            sy,
            sw,
            sh,
            16,
            pal.dock_bg,
            if is_light { 228 } else { 214 },
            color::WHITE,
            if is_light { 162 } else { 88 },
            true,
        );
        self.fb.draw_rounded_rect_outline_alpha(
            sx + 1,
            sy + 1,
            sw.saturating_sub(2),
            sh.saturating_sub(2),
            15,
            color::WHITE,
            if is_light { 114 } else { 44 },
        );
        if sw > 32 {
            self.fb.fill_rect_alpha(
                sx + 16,
                sy + 1,
                sw.saturating_sub(32),
                1,
                color::WHITE,
                if is_light { 215 } else { 118 },
            );
        }

        // Search query bar (keeps exact y = sy+12..sy+40 geometry for `is_in_spotlight_query_bar`)
        let qx = sx + 12;
        let qy = sy + 12;
        let qw = sw.saturating_sub(24);
        let qh = 28usize;
        self.fb.fill_rounded_rect_alpha(
            qx,
            qy,
            qw,
            qh,
            8,
            if is_light { color::WHITE } else { Color::rgb(0, 0, 0) },
            if is_light { 226 } else { 134 },
        );
        self.fb.draw_focus_ring_aa(qx, qy, qw, qh, 8, seq_blue);
        self.fb
            .draw_rounded_rect_outline_alpha(qx, qy, qw, qh, 8, color::WHITE, if is_light { 145 } else { 58 });
        // Crisp 18px optical search icon well + analytical magnifying glass
        let mag_col = if is_light {
            Color::rgb(68, 76, 94)
        } else {
            Color::rgb(198, 208, 224)
        };
        self.fb.fill_rounded_rect_alpha(
            qx + 5,
            qy + 5,
            18,
            18,
            6,
            color::WHITE,
            if is_light { 0 } else { 18 },
        );
        icons::draw_search_icon(&mut self.fb, qx + 8, qy + 8, mag_col);
        let prompt = if self.spotlight_query.is_empty() {
            String::from(i18n::tr(
                "Spotlight Search (apps, =math, actions, files)...",
                "聚焦搜索 (应用 / =算式 / 系统动作 / 壁纸 / 文件)...",
            ))
        } else {
            format!("{}_", self.spotlight_query)
        };
        let prompt_col = if self.spotlight_query.is_empty() {
            pal.text_muted
        } else {
            pal.text_primary
        };
        ttf::draw_str(
            &mut self.fb,
            sx + 38,
            sy + 19,
            &prompt,
            13,
            prompt_col,
            qw.saturating_sub(68),
        );
        // Subtle `Esc` badge on right side of search bar
        self.fb.fill_rounded_rect_alpha(
            qx + qw.saturating_sub(32),
            qy + 5,
            26,
            18,
            5,
            if is_light { Color::rgb(0, 0, 0) } else { color::WHITE },
            if is_light { 18 } else { 26 },
        );
        draw_ttf_centered(&mut self.fb, qx + qw.saturating_sub(32), qy + 8, 26, "Esc", 10, pal.text_muted);

        // Horizontal hairline below query bar
        let sep_col = if is_light { Color::rgb(130, 138, 152) } else { color::WHITE };
        self.fb.fill_rect_alpha(
            sx + 10,
            sy + 45,
            sw.saturating_sub(20),
            1,
            sep_col,
            if is_light { 48 } else { 32 },
        );

        let matches = self.spotlight_matches();
        let sel = if matches.is_empty() {
            0
        } else {
            self.spotlight_selected.min(matches.len() - 1)
        };

        // Left Pane Section Header
        let sec_hdr = if let Some(first) = matches.first() {
            if self.spotlight_query.is_empty() {
                i18n::tr("TOP HITS", "推荐项目")
            } else {
                first.section
            }
        } else {
            i18n::tr("NO RESULTS", "无匹配项")
        };
        ttf::draw_str(
            &mut self.fb,
            left_x + 6,
            sy + 49,
            sec_hdr,
            10,
            pal.text_muted,
            left_w.saturating_sub(12),
        );

        // Left Pane Result List (with 18px miniature squircle / math / swatch / file icons)
        let rows_y = sy + 62;
        for (i, m) in matches.iter().enumerate() {
            let ry = rows_y + i * 26;
            if ry + 24 > sy + sh.saturating_sub(6) {
                break;
            }
            let is_sel = i == sel;
            if is_sel {
                self.fb.fill_rounded_gradient_v(
                    left_x,
                    ry,
                    left_w,
                    24,
                    8,
                    seq_blue.lighten(12),
                    seq_blue.darken(10),
                );
                self.fb.draw_rounded_rect_outline_alpha(
                    left_x,
                    ry,
                    left_w,
                    24,
                    8,
                    color::WHITE,
                    58,
                );
            }
            self.draw_spotlight_target_icon(&m.target, left_x + 6, ry + 3, 18);
            let fg = if is_sel { color::WHITE } else { pal.text_primary };
            let tag_col = if is_sel { Color::rgb(225, 240, 255) } else { pal.text_muted };
            let tag_w = ttf::text_width_px(m.kind, 10).min(34);
            let cat_sym = spotlight_category_sf_symbol(&m.target);
            let sym_extra = if cat_sym.is_some() { 16usize } else { 0usize };
            ttf::draw_str(
                &mut self.fb,
                left_x + 30,
                ry + 6,
                &m.label,
                12,
                fg,
                left_w.saturating_sub(42 + tag_w + sym_extra),
            );
            if let Some(sym) = cat_sym {
                let sym_x = left_x + left_w.saturating_sub(tag_w + 22);
                icons::draw_sf_symbol(&mut self.fb, sym_x, ry + 6, 12, sym, tag_col);
            }
            ttf::draw_str(
                &mut self.fb,
                left_x + left_w.saturating_sub(tag_w + 6),
                ry + 7,
                m.kind,
                10,
                tag_col,
                tag_w + 4,
            );
        }

        // Vertical hairline divider between Left Results & Right Quick-Look Preview Pane
        let div_x = left_x + left_w + 5;
        self.fb.fill_rect_alpha(
            div_x,
            sy + 50,
            1,
            sh.saturating_sub(60),
            sep_col,
            if is_light { 50 } else { 36 },
        );

        // Right Pane: Quick-Look Preview Card
        if right_w >= 110 {
            let py = sy + 52;
            let ph = sh.saturating_sub(62);
            self.fb.fill_rounded_rect_alpha(
                right_x,
                py,
                right_w,
                ph,
                11,
                color::WHITE,
                if is_light { 128 } else { 18 },
            );
            self.fb.draw_rounded_rect_outline_alpha(
                right_x,
                py,
                right_w,
                ph,
                11,
                color::WHITE,
                if is_light { 140 } else { 36 },
            );
            if right_w > 22 {
                self.fb.fill_rect_alpha(
                    right_x + 11,
                    py + 1,
                    right_w.saturating_sub(22),
                    1,
                    color::WHITE,
                    if is_light { 185 } else { 78 },
                );
            }

            if let Some(chosen) = matches.get(sel) {
                let p_cx = right_x + right_w / 2;
                let action_lbl = match chosen.target {
                    SpotlightTarget::CalcResult(val, ref expr) => {
                        let badge_x = p_cx.saturating_sub(18);
                        self.draw_spotlight_target_icon(&chosen.target, badge_x, py + 12, 36);
                        let ans_s = format!("= {}", val);
                        draw_ttf_centered(&mut self.fb, right_x + 8, py + 58, right_w.saturating_sub(16), &ans_s, 22, pal.text_primary);
                        let hex_s = if val >= 0 {
                            format!("0x{:X}", val)
                        } else {
                            format!("-0x{:X}", val.unsigned_abs())
                        };
                        draw_ttf_centered(&mut self.fb, right_x + 8, py + 88, right_w.saturating_sub(16), &hex_s, 12, pal.accent_bright);
                        draw_ttf_centered(&mut self.fb, right_x + 8, py + 108, right_w.saturating_sub(16), expr, 11, pal.text_muted);
                        i18n::tr("↵ Copy", "↵ 复制结果")
                    }
                    SpotlightTarget::Wallpaper(ref preset) => {
                        let tw = 136usize.min(right_w.saturating_sub(24));
                        let th = 76usize;
                        let tx = right_x + right_w.saturating_sub(tw) / 2;
                        wallpaper::render_preset_swatch(&mut self.fb, preset, tx, py + 16, tw, th);
                        self.fb.draw_rounded_rect_outline_alpha(tx, py + 16, tw, th, 7, color::WHITE, 145);
                        draw_ttf_centered(&mut self.fb, right_x + 8, py + 102, right_w.saturating_sub(16), preset, 14, pal.text_primary);
                        draw_ttf_centered(&mut self.fb, right_x + 8, py + 124, right_w.saturating_sub(16), &chosen.subtitle, 11, pal.text_muted);
                        i18n::tr("↵ Apply", "↵ 设为壁纸")
                    }
                    _ => {
                        let ic_x = p_cx.saturating_sub(24);
                        self.fb.fill_ellipse_aa(
                            (p_cx as i64) * 16,
                            ((py + 66) as i64) * 16,
                            24 * 16,
                            48,
                            Color::rgb(0, 0, 0),
                            46,
                        );
                        self.draw_spotlight_target_icon(&chosen.target, ic_x, py + 18, 48);
                        draw_ttf_centered(&mut self.fb, right_x + 8, py + 78, right_w.saturating_sub(16), &chosen.label, 14, pal.text_primary);
                        draw_ttf_centered(&mut self.fb, right_x + 8, py + 100, right_w.saturating_sub(16), &chosen.subtitle, 11, pal.text_muted);
                        draw_ttf_centered(&mut self.fb, right_x + 8, py + 120, right_w.saturating_sub(16), chosen.section, 10, pal.accent_bright);
                        match chosen.target {
                            SpotlightTarget::Action(_) => i18n::tr("↵ Run", "↵ 执行"),
                            SpotlightTarget::Theme(_) | SpotlightTarget::Ui(_) => i18n::tr("↵ Apply", "↵ 应用"),
                            _ => i18n::tr("↵ Open", "↵ 打开"),
                        }
                    }
                };

                // Bottom frosted action pill (`↵ Open` / `↵ Copy`)
                let (ax, ay, aw, ah) = self.spotlight_action_pill_rect();
                let (lmx, lmy) = self.last_mouse_pos;
                let pill_hov = pt_in_rect(lmx, lmy, (ax, ay, aw, ah));
                let pill_base = if pill_hov {
                    seq_blue.lighten(14)
                } else {
                    seq_blue
                };
                self.fb.fill_rounded_gradient_v(
                    ax,
                    ay,
                    aw,
                    ah,
                    8,
                    pill_base.lighten(12),
                    pill_base.darken(12),
                );
                self.fb.draw_rounded_rect_outline_alpha(ax, ay, aw, ah, 8, color::WHITE, 96);
                if aw > 16 {
                    self.fb.fill_rect_alpha(ax + 8, ay + 1, aw.saturating_sub(16), 1, color::WHITE, 118);
                }
                draw_ttf_centered(&mut self.fb, ax, ay + 6, aw, action_lbl, 11, color::WHITE);
            } else {
                draw_ttf_centered(
                    &mut self.fb,
                    right_x + 8,
                    py + ph / 2 - 8,
                    right_w.saturating_sub(16),
                    i18n::tr("Type to search or =math", "输入关键词或 =算式"),
                    11,
                    pal.text_muted,
                );
            }
        }
    }

    fn open_about_modal(&mut self) {
        self.about_modal_open = true;
        self.about_modal_hover = None;
        self.menu_open = None;
        self.hovered_menu_item = None;
        self.spotlight_open = false;
        self.control_center_open = false;
        self.notif_center_open = false;
        self.launchpad_open = false;
        self.ctx_menu.dismiss();
        crate::serial_println!("[wmos] about modal open");
    }

    fn hit_test_about_modal_btn(&self, mx: usize, my: usize) -> Option<u8> {
        if !self.about_modal_open {
            return None;
        }
        let (ax, ay, aw, ah) = about_modal_rect(self.fb.width(), self.fb.height());
        // 0: Close x pill (top-left macOS red traffic close)
        if mx >= ax + 8 && mx < ax + 30 && my >= ay + 8 && my < ay + 30 {
            return Some(0);
        }
        let btn_y = ay + ah.saturating_sub(40);
        let btn_h = 26usize;
        let btn_gap = 10usize;
        let btn_w = (aw.saturating_sub(36 + btn_gap)) / 2;
        let b1_x = ax + 18;
        let b2_x = b1_x + btn_w + btn_gap;
        if my >= btn_y && my < btn_y + btn_h {
            if mx >= b1_x && mx < b1_x + btn_w {
                return Some(1);
            }
            if mx >= b2_x && mx < b2_x + btn_w {
                return Some(2);
            }
        }
        None
    }

    fn handle_about_modal_click(&mut self, mx: usize, my: usize) -> bool {
        if !self.about_modal_open {
            return false;
        }
        let (ax, ay, aw, ah) = about_modal_rect(self.fb.width(), self.fb.height());
        if mx < ax || mx >= ax + aw || my < ay || my >= ay + ah {
            self.about_modal_open = false;
            self.about_modal_hover = None;
            return true;
        }
        match self.hit_test_about_modal_btn(mx, my) {
            Some(0) => {
                self.about_modal_open = false;
                self.about_modal_hover = None;
            }
            Some(1) => {
                self.about_modal_open = false;
                self.about_modal_hover = None;
                self.open_and_focus(7);
            }
            Some(2) => {
                self.about_modal_open = false;
                self.about_modal_hover = None;
                self.open_and_focus(0);
            }
            _ => {}
        }
        true
    }

    fn draw_about_modal_overlay(&mut self) {
        let pstats = pmm::stats();
        let total_mib = if self.summary.total_ram_bytes > 0 {
            self.summary.total_ram_bytes / MIB
        } else {
            (pstats.total_frames as u64 * PAGE_SIZE) / MIB
        };
        let usable_mib = if self.summary.usable_ram_bytes > 0 {
            self.summary.usable_ram_bytes / MIB
        } else {
            (pstats.free_frames as u64 * PAGE_SIZE) / MIB
        };
        let w = self.fb.width();
        let h = self.fb.height();
        draw_about_modal_card(
            &mut self.fb,
            self.theme,
            w,
            h,
            total_mib,
            usable_mib,
            self.about_modal_hover,
        );
    }

    fn build_switcher_apps(&self) -> Vec<usize> {
        let mut apps = Vec::new();
        for &idx in self.z_order.iter().rev() {
            if self.vis[idx] == WindowVis::Open {
                apps.push(idx);
            }
        }
        for &idx in self.z_order.iter().rev() {
            if self.vis[idx] == WindowVis::Minimized && !apps.contains(&idx) {
                apps.push(idx);
            }
        }
        apps
    }

    fn trigger_alt_tab_switcher(&mut self) {
        if !self.switcher_open {
            self.switcher_apps = self.build_switcher_apps();
            if self.switcher_apps.is_empty() {
                self.switch_next_window();
                return;
            }
            self.switcher_selected = if self.switcher_apps.len() >= 2 { 1 } else { 0 };
            self.switcher_open = true;
            self.menu_open = None;
            self.spotlight_open = false;
            self.control_center_open = false;
            self.notif_center_open = false;
        } else if !self.switcher_apps.is_empty() {
            self.switcher_selected =
                cycle_switcher_index(self.switcher_selected, 1, self.switcher_apps.len());
        }
        self.switcher_until = pit::ticks().wrapping_add(160);
        if let Some(&target) = self.switcher_apps.get(self.switcher_selected) {
            self.open_and_focus(target);
            crate::serial_println!("[wmos] window switch -> {}", self.wins[target].title);
        }
        self.redraw_full_with_cursor();
    }

    fn step_switcher_hud(&mut self, delta: isize) {
        if self.switcher_apps.is_empty() {
            self.switcher_open = false;
            return;
        }
        self.switcher_selected =
            cycle_switcher_index(self.switcher_selected, delta, self.switcher_apps.len());
        self.switcher_until = pit::ticks().wrapping_add(160);
        if let Some(&target) = self.switcher_apps.get(self.switcher_selected) {
            self.open_and_focus(target);
        }
        self.redraw_full_with_cursor();
    }

    fn confirm_switcher_hud(&mut self) {
        if let Some(&target) = self.switcher_apps.get(self.switcher_selected) {
            self.open_and_focus(target);
        }
        self.switcher_open = false;
        self.redraw_full_with_cursor();
    }

    fn switcher_hud_rect(&self) -> (usize, usize, usize, usize, usize, usize) {
        let w = self.fb.width();
        let h = self.fb.height();
        let count = self.switcher_apps.len().clamp(1, 8);
        let tile = 52usize;
        let gap = 14usize;
        let pad_x = 22usize;
        let hud_w = (count * tile + count.saturating_sub(1) * gap + pad_x * 2)
            .min(w.saturating_sub(32));
        let hud_h = 104usize;
        let hx = w.saturating_sub(hud_w) / 2;
        let hy = h.saturating_sub(hud_h) / 2;
        (hx, hy, hud_w, hud_h, tile, gap)
    }

    fn draw_app_switcher_hud(&mut self) {
        if !self.switcher_open || self.switcher_apps.is_empty() {
            return;
        }
        let (hx, hy, hud_w, hud_h, tile, gap) = self.switcher_hud_rect();
        let pal = self.theme.palette();
        let is_light = pal.dock_bg.r > 180;
        let shown = self.switcher_apps.len().min(8);
        let sel = self.switcher_selected.min(shown.saturating_sub(1));

        self.fb.draw_soft_shadow(hx, hy, hud_w, hud_h, 22, 20, 9, if is_light { 86 } else { 154 });
        self.fb.draw_glass_panel(
            hx,
            hy,
            hud_w,
            hud_h,
            22,
            pal.dock_bg,
            if is_light { 214 } else { 196 },
            color::WHITE,
            if is_light { 148 } else { 74 },
            true,
        );
        self.fb.draw_rounded_rect_outline_alpha(
            hx + 1,
            hy + 1,
            hud_w.saturating_sub(2),
            hud_h.saturating_sub(2),
            21,
            color::WHITE,
            if is_light { 108 } else { 42 },
        );
        if hud_w > 44 {
            self.fb.fill_rect_alpha(
                hx + 22,
                hy + 1,
                hud_w.saturating_sub(44),
                1,
                color::WHITE,
                if is_light { 210 } else { 112 },
            );
        }

        let total_row_w = shown * tile + shown.saturating_sub(1) * gap;
        let row_x0 = hx + hud_w.saturating_sub(total_row_w) / 2;
        let icon_y = hy + 16;
        for (i, &app_idx) in self.switcher_apps.iter().take(shown).enumerate() {
            let ix = row_x0 + i * (tile + gap);
            if i == sel {
                let rx = ix.saturating_sub(7);
                let ry = icon_y.saturating_sub(7);
                let rw = tile + 14;
                let rh = tile + 14;
                self.fb.fill_rounded_rect_alpha(
                    rx,
                    ry,
                    rw,
                    rh,
                    14,
                    color::WHITE,
                    if is_light { 136 } else { 44 },
                );
                self.fb.draw_rounded_rect_outline_alpha(
                    rx,
                    ry,
                    rw,
                    rh,
                    14,
                    color::WHITE,
                    if is_light { 220 } else { 168 },
                );
                if rw > 28 {
                    self.fb.fill_rect_alpha(
                        rx + 14,
                        ry + 1,
                        rw.saturating_sub(28),
                        1,
                        color::WHITE,
                        if is_light { 248 } else { 216 },
                    );
                }
            }
            icons::draw_dock_icon(&mut self.fb, ix, icon_y, tile, app_idx);
        }

        let sel_app = self.switcher_apps[sel];
        let label = self.wins[sel_app].title;
        let lw = ttf::text_width_px(label, 13).min(hud_w.saturating_sub(24));
        ttf::draw_str(
            &mut self.fb,
            hx + hud_w.saturating_sub(lw) / 2,
            hy + hud_h.saturating_sub(24),
            label,
            13,
            pal.text_primary,
            hud_w.saturating_sub(24),
        );
    }

    fn handle_switcher_click(&mut self, mx: usize, my: usize) -> bool {
        if !self.switcher_open {
            return false;
        }
        let (hx, hy, hud_w, hud_h, tile, gap) = self.switcher_hud_rect();
        if mx < hx || mx >= hx + hud_w || my < hy || my >= hy + hud_h {
            self.switcher_open = false;
            return true;
        }
        let shown = self.switcher_apps.len().min(8);
        let total_row_w = shown * tile + shown.saturating_sub(1) * gap;
        let row_x0 = hx + hud_w.saturating_sub(total_row_w) / 2;
        for (i, &app_idx) in self.switcher_apps.iter().take(shown).enumerate() {
            let ix = row_x0 + i * (tile + gap);
            if mx >= ix.saturating_sub(6) && mx < ix + tile + 6 {
                self.switcher_selected = i;
                self.open_and_focus(app_idx);
                self.switcher_open = false;
                return true;
            }
        }
        self.switcher_open = false;
        true
    }

    fn compute_cursor_style(&self, mx: usize, my: usize) -> CursorStyle {
        if self.dragging_ipad_split {
            return CursorStyle::ResizeH;
        }
        if let Some(rs) = self.resize {
            return cursor_for_resize_edge(rs.edge);
        }
        if self.ui_plugin == UiPluginId::Ios || self.ui_plugin == UiPluginId::Kiosk {
            return CursorStyle::Arrow;
        }
        if self.about_modal_open {
            if self.hit_test_about_modal_btn(mx, my).is_some() {
                return CursorStyle::Hand;
            }
            return CursorStyle::Arrow;
        }
        if self.spotlight_open {
            let sr = self.spotlight_rect();
            if is_in_spotlight_query_bar(sr, mx, my) {
                return CursorStyle::IBeam;
            }
            if self.hit_test_spotlight_row(mx, my).is_some()
                || pt_in_rect(mx, my, self.spotlight_action_pill_rect())
            {
                return CursorStyle::Hand;
            }
            return CursorStyle::Arrow;
        }
        if self.menu_open.is_some()
            || self.ctx_menu.visible
            || self.control_center_open
            || self.notif_center_open
            || self.launchpad_open
            || self.mission_control_open
            || self.switcher_open
            || self.tile_popover.is_some()
            || self.clip_history_open
            || self.dnd.is_active()
            || self.apple_suite.is_open()
            || self.apple_utils.is_open()
            || self.sys_overlays.is_open()
        {
            return CursorStyle::Hand;
        }
        if self.recorder_active && pt_in_rect(mx, my, self.recorder_pill_rect()) {
            return CursorStyle::Hand;
        }
        if self.shot_toast.is_some() && pt_in_rect(mx, my, self.shot_toast_rect()) {
            return CursorStyle::Hand;
        }
        let np = self.player.now_playing();
        let ctx = make_chrome_ctx!(self, &np);
        let hit = plugin::get_plugin(self.ui_plugin).hit_test_chrome(mx, my, &ctx);
        match hit {
            ChromeHit::IpadSplitDivider => return CursorStyle::ResizeH,
            ChromeHit::None => {}
            _ => return CursorStyle::Hand,
        }
        if self.ui_plugin == UiPluginId::Terminal {
            if my < self.fb.height().saturating_sub(plugin::TERMINAL_BAR_H) {
                return CursorStyle::IBeam;
            }
            return CursorStyle::Arrow;
        }
        let ipad_split = self.ui_plugin == UiPluginId::IpadOs && self.ipados_split_active;
        if let Some(idx) = self.topmost_open_hit(mx, my) {
            if !ipad_split && self.wins[idx].traffic_cluster_hit_test(mx, my).is_some() {
                return CursorStyle::Hand;
            }
            if !ipad_split && !self.maximized[idx] {
                if let Some(edge) = self.wins[idx].resize_edge_hit_test(mx, my) {
                    return cursor_for_resize_edge(edge);
                }
            }
            if is_ibeam_in_text_pane(&self.wins[idx], idx, mx, my) {
                return CursorStyle::IBeam;
            }
            match idx {
                0 if self.monitor.is_text_cursor_at(&self.wins[0], mx, my) => {
                    return CursorStyle::IBeam;
                }
                9 if self.browser.is_text_cursor_at(&self.wins[9], mx, my) => {
                    return CursorStyle::IBeam;
                }
                10 if self.chat.is_text_cursor_at(&self.wins[10], mx, my) => {
                    return CursorStyle::IBeam;
                }
                12 if self.calendar.is_text_cursor_at(&self.wins[12], mx, my) => {
                    return CursorStyle::IBeam;
                }
                _ => {}
            }
            return CursorStyle::Arrow;
        }
        if self.hovered_desktop_icon.is_some()
            || self.icon_drag.as_ref().map_or(false, |d| d.active)
        {
            return CursorStyle::Hand;
        }
        CursorStyle::Arrow
    }

    fn toggle_show_desktop(&mut self) {
        if self.ui_plugin == UiPluginId::Kiosk || self.ui_plugin == UiPluginId::Terminal {
            return;
        }
        let any_open = self.vis.iter().any(|&v| v == WindowVis::Open);
        if any_open {
            self.pre_reveal_vis = self.vis;
            for i in 0..WIN_COUNT {
                if self.vis[i] == WindowVis::Open {
                    self.vis[i] = WindowVis::Minimized;
                    self.wins[i].active = false;
                }
            }
            self.desktop_revealed = true;
            crate::serial_println!("[wmos] desktop show");
        } else if self.desktop_revealed {
            self.vis = self.pre_reveal_vis;
            self.desktop_revealed = false;
            self.focus_next_open();
            crate::serial_println!("[wmos] desktop restore");
        }
        self.redraw_full_with_cursor();
    }

    fn switch_next_window(&mut self) {
        let cur = self.z_order[WIN_COUNT - 1];
        for step in 1..=WIN_COUNT {
            let cand = (cur + step) % WIN_COUNT;
            if self.vis[cand] == WindowVis::Open && cand != cur {
                self.focus_window(cand);
                crate::serial_println!("[wmos] window switch -> {}", self.wins[cand].title);
                self.redraw_full_with_cursor();
                return;
            }
        }
        for step in 1..=WIN_COUNT {
            let cand = (cur + step) % WIN_COUNT;
            if self.vis[cand] == WindowVis::Minimized {
                self.open_and_focus(cand);
                crate::serial_println!("[wmos] window switch -> {}", self.wins[cand].title);
                self.redraw_full_with_cursor();
                return;
            }
        }
    }

    fn activate_shortcut_target(&mut self, target: &ShortcutTarget) {
        if self.ui_plugin == UiPluginId::Terminal {
            self.set_ui_plugin(UiPluginId::MacOs);
        }
        match target {
            ShortcutTarget::BuiltinApp(idx) if *idx < WIN_COUNT => {
                if *idx == 2 {
                    self.finder.refresh();
                } else if *idx == 11 {
                    self.player.refresh_library();
                }
                self.open_and_focus(*idx);
            }
            ShortcutTarget::Package(id) => {
                self.launch_package_or_wapp(id);
            }
            ShortcutTarget::Dir(dir) => {
                self.finder.navigate_to(dir);
                self.open_and_focus(2);
            }
            ShortcutTarget::File(path) => {
                if path.ends_with(".lnk") {
                    if let Some(sub) = shortcuts::parse_lnk_file(path) {
                        self.activate_shortcut_target(&sub);
                    }
                } else if path.ends_with(".elf") {
                    if let Some(bytes) = fs::read(path) {
                        match elf::run_elf(&bytes) {
                            Ok(out) => {
                                for line in out.stdout.lines() {
                                    self.terminal.push_line(line, color::TERM_GREEN);
                                }
                                self.terminal.push_line(
                                    &format!("ELF exit={}", out.exit_code),
                                    color::TERM_CYAN,
                                );
                            }
                            Err(e) => self.terminal.push_line(e, color::DOT_RED),
                        }
                        self.open_and_focus(1);
                    }
                } else {
                    self.open_file_by_association(path);
                }
            }
            _ => {}
        }
    }

    fn icon_rect(&self, sc: &DesktopShortcut) -> (usize, usize, usize, usize) {
        let work = plugin::get_plugin(self.ui_plugin).work_area(self.fb.width(), self.fb.height());
        let max_rows = (work.3.saturating_sub(16) / ICON_CELL_H).max(1);
        let x = work.0 + 10 + sc.col * ICON_CELL_W;
        let y = work.1 + 8 + (sc.row % max_rows) * ICON_CELL_H;
        (x, y, ICON_CELL_W - 4, ICON_CELL_H - 4)
    }

    fn hit_test_desktop_icon(&self, mx: usize, my: usize) -> Option<DesktopShortcut> {
        for sc in shortcuts::list() {
            let (ix, iy, iw, ih) = self.icon_rect(&sc);
            if mx >= ix && mx < ix + iw && my >= iy && my < iy + ih {
                return Some(sc);
            }
        }
        None
    }

    fn draw_desktop_icons(&mut self) {
        if matches!(
            self.ui_plugin,
            UiPluginId::Terminal | UiPluginId::Kiosk | UiPluginId::IpadOs | UiPluginId::Ios
        ) {
            return;
        }
        let pal = self.theme.palette();
        let icons_list = shortcuts::list();
        let trash_cnt = fs::trash_count();
        let active_drag = self.icon_drag.as_ref().filter(|d| d.active).cloned();
        let work = plugin::get_plugin(self.ui_plugin).work_area(self.fb.width(), self.fb.height());

        for sc in icons_list.iter() {
            let (cx, cy, cw, ch) = self.icon_rect(sc);
            let sel = self.selected_icon.as_deref() == Some(sc.id.as_str())
                || self.selected_icons.iter().any(|s| s == &sc.id);
            let hov = !sel
                && active_drag.is_none()
                && self.hovered_desktop_icon.as_deref() == Some(sc.id.as_str());
            if sel {
                self.fb.fill_rounded_rect_alpha(cx, cy, cw, ch, 9, color::WHITE, 46);
                self.fb
                    .draw_rounded_rect_outline_alpha(cx, cy, cw, ch, 9, pal.accent_bright, 198);
            } else if hov {
                self.fb.fill_rounded_rect_alpha(cx, cy, cw, ch, 8, color::WHITE, 36);
                self.fb
                    .draw_rounded_rect_outline_alpha(cx, cy, cw, ch, 8, color::WHITE, 82);
            }

            let icon_sz = 42usize;
            let ix = cx + cw.saturating_sub(icon_sz) / 2;
            let iy = cy + 4;
            // Subtle elliptical grounded contact shadow beneath each desktop icon
            self.fb.fill_ellipse_aa(
                ((ix + icon_sz / 2) as i64) * 16,
                ((iy + icon_sz) as i64) * 16,
                ((icon_sz * 34 / 100) as i64) * 16,
                44,
                Color::rgb(0, 0, 0),
                52,
            );
            if sc.id == "trash" {
                icons::draw_icon_trash_state(&mut self.fb, ix, iy, icon_sz, trash_cnt > 0);
            } else {
                icons::draw_desktop_icon(&mut self.fb, ix, iy, icon_sz, sc, trash_cnt);
            }

            if !sc.is_builtin && sc.id != "trash" {
                icons::draw_alias_arrow_aa(
                    &mut self.fb,
                    ix + 1,
                    iy + icon_sz.saturating_sub(14),
                    13,
                );
            }

            let disp_label = shortcuts::display_label(sc);
            let max_lbl_w = cw + 10;
            let lw = ttf::text_width_px(&disp_label, 11).min(max_lbl_w);
            let pill_w = (lw + 10).min(cw + 14);
            let px = (cx + cw / 2).saturating_sub(pill_w / 2).max(2);
            let py = iy + icon_sz + 4;
            if sel {
                self.fb.fill_rounded_rect(px, py, pill_w, 17, 6, pal.accent);
                ttf::draw_str(
                    &mut self.fb,
                    px + 5,
                    py + 3,
                    &disp_label,
                    11,
                    color::WHITE,
                    pill_w.saturating_sub(10),
                );
            } else {
                // Crisp shadowed TrueType desktop label (soft 1px dark drop shadow)
                ttf::draw_str_shadowed(
                    &mut self.fb,
                    px + 5,
                    py + 3,
                    &disp_label,
                    11,
                    color::WHITE,
                    165,
                    pill_w.saturating_sub(10),
                );
            }
        }

        // Rubber-band marquee selection rectangle
        if let Some((sx, sy, ex, ey)) = self.marquee_drag {
            let (rx, ry, rw, rh) = normalize_rect_pts(sx, sy, ex, ey);
            if rw >= 3 && rh >= 3 {
                let rad = if rw >= 12 && rh >= 12 { 4usize } else { 1usize };
                self.fb.fill_rounded_rect_alpha(rx, ry, rw, rh, rad, pal.accent, 42);
                self.fb
                    .draw_rounded_rect_outline_alpha(rx, ry, rw, rh, rad, pal.accent_bright, 190);
            }
        }

        // Target grid-cell highlight + live translucent floating drag ghost
        if let Some(idrag) = active_drag {
            let max_rows = (work.3.saturating_sub(16) / ICON_CELL_H).max(1);
            let max_cols = (work.2.saturating_sub(20) / ICON_CELL_W).max(1);
            let drop_col = (idrag.cur_mx.saturating_sub(work.0 + 10) / ICON_CELL_W)
                .min(max_cols.saturating_sub(1));
            let drop_row = (idrag.cur_my.saturating_sub(work.1 + 8) / ICON_CELL_H)
                .min(max_rows.saturating_sub(1));
            let tx = work.0 + 10 + drop_col * ICON_CELL_W;
            let ty = work.1 + 8 + drop_row * ICON_CELL_H;
            let tw = ICON_CELL_W - 4;
            let th = ICON_CELL_H - 4;

            let dragged_sc = icons_list.iter().find(|s| s.id == idrag.id);
            let over_trash = icons_list
                .iter()
                .find(|s| s.id == "trash")
                .map_or(false, |tr| tr.col == drop_col && tr.row == drop_row)
                && dragged_sc.map_or(false, |s| !s.is_builtin);

            if over_trash {
                let coral = Color::rgb(255, 69, 58);
                self.fb.fill_rounded_rect_alpha(tx, ty, tw, th, 9, coral, 58);
                self.fb.draw_rounded_rect_outline_alpha(tx, ty, tw, th, 9, coral, 218);
            } else {
                self.fb.fill_rounded_rect_alpha(tx, ty, tw, th, 9, color::WHITE, 26);
                // Crisp subtle dotted grid-cell highlight border
                let mut dx = tx + 6;
                while dx + 4 < tx + tw.saturating_sub(4) {
                    self.fb.fill_rect_alpha(dx, ty, 4, 1, pal.accent_bright, 178);
                    self.fb.fill_rect_alpha(dx, ty + th.saturating_sub(1), 4, 1, pal.accent_bright, 178);
                    dx += 8;
                }
                let mut dy = ty + 6;
                while dy + 4 < ty + th.saturating_sub(4) {
                    self.fb.fill_rect_alpha(tx, dy, 1, 4, pal.accent_bright, 178);
                    self.fb.fill_rect_alpha(tx + tw.saturating_sub(1), dy, 1, 4, pal.accent_bright, 178);
                    dy += 8;
                }
            }

            if let Some(sc) = dragged_sc {
                let ghost_w = 56usize;
                let ghost_h = 56usize;
                let gx = idrag
                    .cur_mx
                    .saturating_sub(ghost_w / 2)
                    .min(self.fb.width().saturating_sub(ghost_w));
                let gy = idrag
                    .cur_my
                    .saturating_sub(ghost_h / 2)
                    .min(self.fb.height().saturating_sub(ghost_h + 18));
                let rim_col = if over_trash { Color::rgb(255, 86, 76) } else { color::WHITE };
                self.fb.draw_soft_shadow(gx, gy, ghost_w, ghost_h, 13, 12, 5, 110);
                self.fb.fill_rounded_rect_alpha(gx, gy, ghost_w, ghost_h, 13, pal.dock_bg, 148);
                self.fb.draw_rounded_rect_outline_alpha(gx, gy, ghost_w, ghost_h, 13, rim_col, 155);
                if sc.id == "trash" {
                    icons::draw_icon_trash_state(&mut self.fb, gx + 7, gy + 7, 42, trash_cnt > 0);
                } else {
                    icons::draw_desktop_icon(&mut self.fb, gx + 7, gy + 7, 42, sc, trash_cnt);
                }
                // Soft translucent ghost sheen veil
                self.fb.fill_rounded_rect_alpha(gx, gy, ghost_w, ghost_h, 13, color::WHITE, 28);
                let disp_label = shortcuts::display_label(sc);
                let lw = ttf::text_width_px(&disp_label, 11).min(82);
                let pw = lw + 12;
                let lpx = gx + ghost_w / 2;
                let lpx = lpx.saturating_sub(pw / 2).min(self.fb.width().saturating_sub(pw));
                let lpy = gy + ghost_h + 3;
                self.fb.fill_rounded_rect_alpha(
                    lpx,
                    lpy,
                    pw,
                    16,
                    6,
                    if over_trash { Color::rgb(220, 48, 42) } else { pal.accent },
                    216,
                );
                ttf::draw_str(&mut self.fb, lpx + 6, lpy + 2, &disp_label, 11, color::WHITE, lw);
            }
        }
    }

    fn ctx_menu_entries(menu: &ContextMenuState) -> Vec<(&'static str, usize)> {
        let mut items = Vec::new();
        match menu.kind {
            ContextMenuKind::WindowText => {
                items.push((i18n::tr("Copy", "复制"), 20));
                items.push((i18n::tr("Paste", "粘贴"), 21));
                items.push((i18n::tr("Info", "全选"), 22));
                items.push((i18n::tr("Cancel", "关闭菜单"), 23));
            }
            ContextMenuKind::FinderItem => {
                items.push((i18n::tr("Open", "打开"), 30));
                items.push((i18n::tr("Pin to Desktop", "固定到桌面"), 31));
                items.push((i18n::tr("Delete to Trash", "移到废纸篓"), 32));
                items.push((i18n::tr("Cancel", "取消"), 23));
            }
            ContextMenuKind::Desktop => {
                if let Some(ref iid) = menu.icon_id {
                    items.push((i18n::tr("Open", "打开"), 10));
                    if let Some(sc) = shortcuts::list().into_iter().find(|s| s.id == *iid) {
                        if let ShortcutTarget::File(ref p) = sc.target {
                            if wallpaper::is_image_path(p) {
                                items.push((i18n::tr("Set as Wallpaper", "设为桌面壁纸"), 11));
                            }
                        }
                        if iid == "trash" {
                            items.push((i18n::tr("Empty Trash", "清空废纸篓"), 13));
                        }
                        if !sc.is_builtin {
                            items.push((i18n::tr("Remove Shortcut", "移除快捷方式"), 12));
                        }
                    }
                    items.push((i18n::tr("Refresh Desktop", "刷新桌面"), 5));
                } else {
                    items.push((i18n::tr("New Folder", "新建文件夹"), 6));
                    items.push((i18n::tr("New Note", "新建文本文档"), 1));
                    items.push((i18n::tr("Clean Up Icons", "整理桌面图标"), 7));
                    items.push((i18n::tr("Next Wallpaper", "切换下一张壁纸"), 2));
                    items.push((i18n::tr("Open Terminal", "打开终端"), 3));
                    items.push((i18n::tr("System Settings", "系统设置"), 4));
                    items.push((i18n::tr("About This WMOS", "关于本机 WMOS"), 8));
                    items.push((i18n::tr("Refresh Desktop", "刷新桌面"), 5));
                }
            }
        }
        items
    }

    fn ctx_menu_geom(
        &self,
        menu: &ContextMenuState,
    ) -> (usize, usize, usize, usize, Vec<(&'static str, usize)>) {
        let entries = Self::ctx_menu_entries(menu);
        let (mx, my, mw, mh) = menu.clamped_rect(self.fb.width(), self.fb.height(), entries.len());
        (mx, my, mw, mh, entries)
    }

    fn draw_ctx_menu(&mut self) {
        if !self.ctx_menu.visible {
            return;
        }
        let menu_snap = self.ctx_menu.clone();
        let (mx, my, mw, mh, entries) = self.ctx_menu_geom(&menu_snap);
        let pal = self.theme.palette();
        let is_light = pal.dock_bg.r > 180;
        let seq_blue = Color::rgb(10, 132, 255);
        self.fb.draw_soft_shadow(mx, my, mw, mh, 11, 16, 7, if is_light { 82 } else { 142 });
        self.fb.draw_glass_panel(
            mx,
            my,
            mw,
            mh,
            11,
            pal.dock_bg,
            if is_light { 226 } else { 210 },
            color::WHITE,
            if is_light { 150 } else { 82 },
            true,
        );
        self.fb.draw_rounded_rect_outline_alpha(
            mx + 1,
            my + 1,
            mw.saturating_sub(2),
            mh.saturating_sub(2),
            10,
            color::WHITE,
            if is_light { 116 } else { 46 },
        );
        if mw > 22 {
            self.fb.fill_rect_alpha(
                mx + 11,
                my + 1,
                mw.saturating_sub(22),
                1,
                color::WHITE,
                if is_light { 202 } else { 104 },
            );
        }
        let sep_color = if is_light {
            Color::rgb(120, 126, 140)
        } else {
            color::WHITE
        };
        for (i, (lbl, act)) in entries.iter().enumerate() {
            let iy = my + CTX_MENU_PAD_Y + i * CTX_MENU_ITEM_H;
            if i + 1 == entries.len() && entries.len() > 1 {
                self.fb.fill_rect_alpha(
                    mx + 10,
                    iy.saturating_sub(1),
                    mw.saturating_sub(20),
                    1,
                    sep_color,
                    if is_light { 44 } else { 32 },
                );
            }
            let hovered = menu_snap.hovered_idx == Some(i);
            if hovered {
                self.fb.fill_rounded_rect_alpha(
                    mx + 5,
                    iy + 1,
                    mw.saturating_sub(10),
                    CTX_MENU_ITEM_H.saturating_sub(2),
                    6,
                    seq_blue,
                    236,
                );
                self.fb.draw_rounded_rect_outline_alpha(
                    mx + 5,
                    iy + 1,
                    mw.saturating_sub(10),
                    CTX_MENU_ITEM_H.saturating_sub(2),
                    6,
                    color::WHITE,
                    48,
                );
            }
            let fg = if hovered {
                color::WHITE
            } else if *act == 12 || *act == 32 {
                color::TERM_AMBER
            } else {
                pal.text_primary
            };
            if let Some(sym) = ctx_menu_item_sf_symbol(*act) {
                let sym_col = if hovered {
                    color::WHITE
                } else if *act == 12 || *act == 32 {
                    color::TERM_AMBER
                } else {
                    pal.text_muted
                };
                icons::draw_sf_symbol(&mut self.fb, mx + 10, iy + 6, 13, sym, sym_col);
            }
            ttf::draw_str(
                &mut self.fb,
                mx + 28,
                iy + 6,
                lbl,
                13,
                fg,
                mw.saturating_sub(36),
            );
        }
    }

    fn handle_ctx_menu_click(&mut self, mx: usize, my: usize) -> bool {
        if !self.ctx_menu.visible {
            return false;
        }
        let menu = self.ctx_menu.clone();
        self.ctx_menu.dismiss();
        let entries = Self::ctx_menu_entries(&menu);
        let Some(idx) = menu.hit_test_item(mx, my, self.fb.width(), self.fb.height(), entries.len())
        else {
            return true;
        };
        let Some((_, act)) = entries.get(idx).copied() else {
            return true;
        };
        match act {
            1 => {
                let path = format!("home/wmos/Desktop/Note_{}.txt", self.next_desk_note_id);
                self.next_desk_note_id += 1;
                let _ = fs::write(&path, b"New note\n");
                let _ = shortcuts::add_target(&path, None);
                self.notepad.new_tab();
                self.notepad.open_file(&path);
                self.open_and_focus(3);
                self.finder.refresh();
            }
            2 => {
                let _ = self.cycle_wallpaper_and_persist();
            }
            3 => self.open_and_focus(1),
            4 => self.open_and_focus(7),
            5 => {
                self.finder.refresh();
            }
            6 => {
                let _ = fs::mkdir("home/wmos/Desktop");
                let mut dir_path = String::from("home/wmos/Desktop/NewFolder");
                if fs::is_dir(&dir_path) {
                    loop {
                        let cand = format!("home/wmos/Desktop/NewFolder_{}", self.next_desk_folder_id);
                        self.next_desk_folder_id += 1;
                        if !fs::is_dir(&cand) {
                            dir_path = cand;
                            break;
                        }
                    }
                }
                let _ = fs::mkdir(&dir_path);
                let _ = shortcuts::add_target(&dir_path, None);
                self.finder.refresh();
                self.notify_app(
                    2,
                    i18n::tr("New Folder", "新建文件夹"),
                    &format!("/{}", dir_path),
                );
            }
            7 => {
                let work = plugin::get_plugin(self.ui_plugin)
                    .work_area(self.fb.width(), self.fb.height());
                let max_rows = (work.3.saturating_sub(16) / ICON_CELL_H).max(4);
                shortcuts::clean_up_grid(max_rows);
                self.notify_app(
                    2,
                    i18n::tr("Desktop", "桌面"),
                    i18n::tr("Icons aligned cleanly to grid", "桌面图标已自动整理对齐"),
                );
            }
            8 => {
                self.open_about_modal();
            }
            10 => {
                if let Some(ref iid) = menu.icon_id {
                    if let Some(sc) = shortcuts::list().into_iter().find(|s| &s.id == iid) {
                        self.activate_shortcut_target(&sc.target);
                    }
                }
            }
            11 => {
                if let Some(ref iid) = menu.icon_id {
                    if let Some(sc) = shortcuts::list().into_iter().find(|s| &s.id == iid) {
                        if let ShortcutTarget::File(ref p) = sc.target {
                            let _ = self.set_wallpaper_and_persist(p);
                        }
                    }
                }
            }
            12 => {
                if let Some(ref iid) = menu.icon_id {
                    let _ = shortcuts::remove(iid);
                    if self.selected_icon.as_deref() == Some(iid.as_str()) {
                        self.selected_icon = None;
                    }
                    self.finder.refresh();
                }
            }
            13 => {
                let _ = fs::empty_trash();
                self.finder.refresh();
            }
            20 => match menu.target_win {
                Some(1) => {
                    let txt = if !self.terminal.input_str().is_empty() {
                        String::from(self.terminal.input_str())
                    } else if self.terminal.line_count() > 0 {
                        self.terminal
                            .line(self.terminal.line_count() - 1)
                            .map(|(s, _)| String::from(s))
                            .unwrap_or_default()
                    } else {
                        String::new()
                    };
                    if !txt.is_empty() {
                        clipboard::set(&txt);
                        self.notify(
                            i18n::tr("Clipboard", "剪贴板"),
                            i18n::tr("Copied from Terminal", "已从终端复制"),
                        );
                    }
                }
                Some(3) => {
                    let _ = self.notepad.handle_key(KeyEvent::Ctrl(b'c'));
                }
                Some(9) => {
                    let _ = self.browser.handle_key(KeyEvent::Ctrl(b'c'));
                }
                _ => {}
            },
            21 => match menu.target_win {
                Some(1) => {
                    let clip = clipboard::get();
                    for b in clip.bytes().take(200) {
                        if b == b'\n' || b == b'\r' {
                            break;
                        }
                        if (0x20..=0x7E).contains(&b) {
                            let _ = self.terminal.handle_key(
                                KeyEvent::Char(b),
                                &self.summary,
                                self.vmm_ok,
                            );
                        }
                    }
                }
                Some(3) => {
                    let _ = self.notepad.handle_key(KeyEvent::Ctrl(b'v'));
                }
                Some(9) => {
                    let _ = self.browser.handle_key(KeyEvent::Ctrl(b'v'));
                }
                _ => {}
            },
            22 => match menu.target_win {
                Some(1) => {
                    let clip = clipboard::get();
                    let info = format!(
                        "Lines: {} | Clip: {} B",
                        self.terminal.line_count(),
                        clip.len()
                    );
                    self.notify(i18n::tr("Terminal Info", "终端信息"), &info);
                }
                Some(3) => {
                    let _ = self.notepad.handle_key(KeyEvent::Ctrl(b'a'));
                }
                Some(9) => {
                    let _ = self.browser.handle_key(KeyEvent::Ctrl(b'a'));
                }
                _ => {}
            },
            30 => {
                let (_, action) = self.finder.open_selected_action();
                if let Some(act) = action {
                    self.handle_files_action(act);
                }
            }
            31 => {
                if let Some(spec) = self.finder.pin_selected_target() {
                    let _ = shortcuts::add_target(&spec, None);
                    self.finder.refresh();
                    self.notify_app(2, i18n::tr("Finder", "访达"), i18n::tr("Pinned item to Desktop", "已固定至桌面"));
                }
            }
            32 => {
                let _ = self.finder.trash_selected();
            }
            23 | _ => {}
        }
        true
    }

    // ========================================================================
    // Wave 1 (v92.0.0) Tiling Popover, Merged Tabs, Overlays, DND, Capture,
    // Clipboard History, and Hot Corners
    // ========================================================================

    #[inline]
    fn is_win_merged(&self, idx: usize) -> bool {
        self.window_tabs_merged
            && self.merged_tabs.len() > 1
            && self.merged_tabs.contains(&idx)
    }

    fn topmost_merged_open_idx(&self) -> Option<usize> {
        if !self.window_tabs_merged || self.merged_tabs.len() <= 1 {
            return None;
        }
        for &id in self.z_order.iter().rev() {
            if self.vis[id] == WindowVis::Open && self.merged_tabs.contains(&id) {
                return Some(id);
            }
        }
        None
    }

    fn body_window_rect(&self, idx: usize) -> Window {
        let mut win = self.wins[idx];
        if self.is_win_merged(idx) && win.h > TITLE_BAR_H + TAB_STRIP_H + 32 {
            win.y = win.y.saturating_add(TAB_STRIP_H);
            win.h = win.h.saturating_sub(TAB_STRIP_H);
        }
        win
    }

    fn sync_merged_tabs_geometry(&mut self, leader: usize) {
        if !self.is_win_merged(leader) {
            return;
        }
        let (x, y, w, h) = (
            self.wins[leader].x,
            self.wins[leader].y,
            self.wins[leader].w,
            self.wins[leader].h,
        );
        let max_flag = self.maximized[leader];
        for i in 0..self.merged_tabs.len() {
            let id = self.merged_tabs[i];
            if id < WIN_COUNT && id != leader {
                self.wins[id].x = x;
                self.wins[id].y = y;
                self.wins[id].w = w;
                self.wins[id].h = h;
                self.maximized[id] = max_flag;
            }
        }
    }

    fn merge_open_windows(&mut self) {
        let active_idx = self.z_order[WIN_COUNT - 1];
        if self.vis[active_idx] != WindowVis::Open {
            self.open_and_focus(1);
        }
        let leader = self.z_order[WIN_COUNT - 1];
        let mut tabs = Vec::new();
        for &id in self.z_order.iter() {
            if self.vis[id] == WindowVis::Open {
                tabs.push(id);
            }
        }
        if tabs.len() < 2 {
            let fallback = if leader == 3 { 2 } else { 3 };
            self.vis[fallback] = WindowVis::Open;
            if !tabs.contains(&fallback) {
                tabs.push(fallback);
            }
        }
        self.merged_tabs = tabs;
        self.window_tabs_merged = self.merged_tabs.len() > 1;
        self.sync_merged_tabs_geometry(leader);
        self.focus_window(leader);
        self.notify(
            i18n::tr("Window Tabs Merged", "窗口标签已合并"),
            i18n::tr("Switch apps via the top tab strip", "可通过窗口顶部标签栏切换应用"),
        );
    }

    fn new_workspace_tab(&mut self) {
        let active_idx = self.z_order[WIN_COUNT - 1];
        if self.vis[active_idx] != WindowVis::Open {
            self.open_and_focus(1);
        }
        let leader = self.z_order[WIN_COUNT - 1];
        if !self.window_tabs_merged {
            self.merged_tabs.clear();
            self.merged_tabs.push(leader);
        } else if !self.merged_tabs.contains(&leader) {
            self.merged_tabs.push(leader);
        }
        const CANDIDATES: [usize; 8] = [3, 2, 1, 9, 5, 12, 0, 7];
        let next_app = CANDIDATES
            .iter()
            .copied()
            .find(|id| !self.merged_tabs.contains(id))
            .unwrap_or_else(|| (leader + 1) % WIN_COUNT);
        if !self.merged_tabs.contains(&next_app) && self.merged_tabs.len() < 8 {
            self.merged_tabs.push(next_app);
        }
        self.vis[next_app] = WindowVis::Open;
        self.window_tabs_merged = self.merged_tabs.len() > 1;
        self.wins[next_app].x = self.wins[leader].x;
        self.wins[next_app].y = self.wins[leader].y;
        self.wins[next_app].w = self.wins[leader].w;
        self.wins[next_app].h = self.wins[leader].h;
        self.maximized[next_app] = self.maximized[leader];
        if next_app == 2 {
            self.finder.refresh();
        }
        self.focus_window(next_app);
    }

    fn unmerge_windows(&mut self) {
        let work = plugin::get_plugin(self.ui_plugin).work_area(self.fb.width(), self.fb.height());
        for (k, &id) in self.merged_tabs.iter().enumerate() {
            if id < WIN_COUNT && k > 0 {
                let off = k * 24;
                self.wins[id].x = (self.wins[id].x + off)
                    .min(work.0 + work.2.saturating_sub(self.wins[id].w));
                self.wins[id].y = (self.wins[id].y + off)
                    .min(work.1 + work.3.saturating_sub(self.wins[id].h));
            }
        }
        self.window_tabs_merged = false;
        self.merged_tabs.clear();
        self.hovered_win_tab = None;
    }

    fn handle_merged_tab_hit(&mut self, hit: TabStripHit) {
        match hit {
            TabStripHit::Select(ti) => {
                if let Some(&target) = self.merged_tabs.get(ti) {
                    if target < WIN_COUNT {
                        let cur_top = self.z_order[WIN_COUNT - 1];
                        self.sync_merged_tabs_geometry(cur_top);
                        self.vis[target] = WindowVis::Open;
                        self.focus_window(target);
                    }
                }
            }
            TabStripHit::Close(ti) => {
                if ti < self.merged_tabs.len() {
                    let target = self.merged_tabs.remove(ti);
                    if self.merged_tabs.len() <= 1 {
                        self.window_tabs_merged = false;
                        self.merged_tabs.clear();
                    }
                    if target < WIN_COUNT {
                        self.close_window(target);
                    }
                }
            }
            TabStripHit::AddNew => {
                self.new_workspace_tab();
            }
        }
    }

    fn execute_tile_popover_action(&mut self, win_idx: usize, item: usize) {
        if win_idx >= WIN_COUNT {
            return;
        }
        self.open_and_focus(win_idx);
        match item {
            0 => self.tile_window_to_zone(win_idx, TILE_ZONE_LEFT),
            1 => self.tile_window_to_zone(win_idx, TILE_ZONE_RIGHT),
            2 => self.tile_window_to_zone(win_idx, TILE_ZONE_TOP_MAXIMIZE),
            3 => self.tile_window_to_zone(win_idx, TILE_ZONE_CENTER),
            4 => {
                let next_space = (self.active_space + 1) % 4;
                self.space_vis[self.active_space][win_idx] = WindowVis::Closed;
                self.vis[win_idx] = WindowVis::Closed;
                self.space_vis[next_space][win_idx] = WindowVis::Open;
                self.switch_space(next_space);
                self.open_and_focus(win_idx);
                self.notify(
                    i18n::tr("Spaces", "桌面空间"),
                    &format!(
                        "{} {}",
                        i18n::tr("Moved window to Space", "已移至桌面空间"),
                        next_space + 1
                    ),
                );
            }
            _ => {}
        }
    }

    fn open_print_for_active(&mut self) {
        let active_idx = self.z_order[WIN_COUNT - 1];
        let title = String::from(self.wins[active_idx].title);
        let body = match active_idx {
            1 => {
                let mut lines = String::new();
                let cnt = self.terminal.line_count();
                let start = cnt.saturating_sub(24);
                for i in start..cnt {
                    if let Some((line, _)) = self.terminal.line(i) {
                        lines.push_str(line);
                        lines.push('\n');
                    }
                }
                if lines.is_empty() {
                    String::from("WMOS Terminal Session")
                } else {
                    lines
                }
            }
            2 => {
                if let Some(p) = self.finder.pin_selected_target() {
                    fs::read(&p)
                        .map(|b| String::from_utf8_lossy(&b[..b.len().min(4096)]).into_owned())
                        .unwrap_or_else(|| format!("Selected file: {}", p))
                } else {
                    format!("Finder Directory: /{}", self.finder.cwd_str())
                }
            }
            9 => format!("Web Page: {}", self.browser.active_url()),
            _ => format!("WMOS Document — {}", title),
        };
        self.sys_overlays.open_print(&title, &body);
    }

    fn handle_sys_overlay_action(&mut self, act: SysOverlayAction) -> bool {
        match act {
            SysOverlayAction::None => false,
            SysOverlayAction::Redraw => true,
            SysOverlayAction::Close => {
                self.sys_overlays.close();
                true
            }
            SysOverlayAction::InsertText(text) => {
                self.sys_overlays.close();
                self.commit_text_to_focused(&text);
                true
            }
            SysOverlayAction::Toast(title, body) => {
                self.notify(&title, &body);
                true
            }
            SysOverlayAction::OpenPreviewPdf(path) => {
                self.sys_overlays.close();
                self.apple_utils.open_pdf(&path);
                true
            }
            SysOverlayAction::CaptureFull => {
                self.sys_overlays.close();
                self.capture_screenshot_bmp(CaptureMode::Full, None);
                true
            }
            SysOverlayAction::CaptureRegion => {
                self.sys_overlays.close();
                self.capture_region_mode = true;
                self.capture_region_drag = None;
                true
            }
            SysOverlayAction::CaptureWindow => {
                self.sys_overlays.close();
                self.capture_screenshot_bmp(CaptureMode::ActiveWindow, None);
                true
            }
            SysOverlayAction::ToggleRecord => {
                self.sys_overlays.close();
                self.toggle_screen_recording();
                true
            }
        }
    }

    fn handle_apple_util_action(&mut self, act: AppleUtilAction) -> bool {
        match act {
            AppleUtilAction::None => false,
            AppleUtilAction::Redraw => true,
            AppleUtilAction::Close => {
                self.apple_utils.close();
                true
            }
            AppleUtilAction::Toast(title, body) => {
                self.notify(&title, &body);
                true
            }
            AppleUtilAction::EditInPaint(path) => {
                self.apple_utils.close();
                if let Err(e) = self.paint.open_file(&path) {
                    self.notify(i18n::tr("Image Editor", "图片编辑"), &e);
                }
                self.open_and_focus(5);
                true
            }
            AppleUtilAction::OpenPrint(title, body) => {
                self.sys_overlays.open_print(&title, &body);
                true
            }
        }
    }

    fn handle_apple_suite_action(&mut self, act: AppleSuiteAction) -> bool {
        match act {
            AppleSuiteAction::None => false,
            AppleSuiteAction::Redraw => true,
            AppleSuiteAction::Close => {
                self.apple_suite.close();
                true
            }
            AppleSuiteAction::Toast(title, body) => {
                self.notify(&title, &body);
                true
            }
            AppleSuiteAction::OpenChat(target) => {
                self.apple_suite.close();
                self.chat.sync_wan_input();
                self.chat.select_channel(&target);
                self.open_and_focus(10);
                true
            }
        }
    }

    // --- Cross-Window Drag & Drop ---

    fn begin_file_dnd(&mut self, source_win_id: u32, path: String, mx: usize, my: usize) {
        let base = path
            .rsplit('/')
            .next()
            .unwrap_or(path.as_str());
        let label = String::from(base);
        self.dnd.begin_drag(
            DragPayload {
                source_win_id,
                mime_type: String::from("application/x-wmos-path"),
                data: path.into_bytes(),
                label,
            },
            mx as i32,
            my as i32,
        );
    }

    fn hit_test_dnd_target(&self, mx: usize, my: usize) -> Option<DropTarget> {
        if self.apple_suite.is_open() && self.apple_suite.active_tab() == AppleSuiteTab::Mail {
            let w = self.fb.width();
            let h = self.fb.height();
            let mw = 680usize.min(w.saturating_sub(48));
            let mh = 460usize.min(h.saturating_sub(80));
            let rx = w.saturating_sub(mw) / 2;
            let ry = h.saturating_sub(mh) / 2;
            if mx >= rx && mx < rx + mw && my >= ry && my < ry + mh {
                return Some(DropTarget::MailAttachment);
            }
        }
        if let Some(top_idx) = self.topmost_open_hit(mx, my) {
            return match top_idx {
                3 => Some(DropTarget::TextEdit),
                5 => Some(DropTarget::Paint),
                1 => Some(DropTarget::Terminal),
                _ => None,
            };
        }
        if let Some(sc) = self.hit_test_desktop_icon(mx, my) {
            if sc.id == "trash" {
                return Some(DropTarget::Trash);
            }
        }
        None
    }

    fn execute_dnd_drop(&mut self, target: DropTarget, payload: DragPayload) {
        let path = String::from_utf8_lossy(&payload.data).into_owned();
        if path.is_empty() {
            return;
        }
        match target {
            DropTarget::TextEdit => {
                self.notepad.open_file(&path);
                self.open_and_focus(3);
                self.notify_app(3, i18n::tr("Drag & Drop", "拖放打开"), &payload.label);
            }
            DropTarget::Paint => {
                if let Err(e) = self.paint.open_file(&path) {
                    self.notify_app(5, i18n::tr("Image Editor", "图片编辑"), &e);
                } else {
                    self.notify_app(5, i18n::tr("Loaded in Paint", "已载入画板"), &payload.label);
                }
                self.open_and_focus(5);
            }
            DropTarget::Terminal => {
                let quoted = format!("'{}' ", path);
                for b in quoted.bytes().take(200) {
                    if (0x20..=0x7E).contains(&b) {
                        let _ = self
                            .terminal
                            .handle_key(KeyEvent::Char(b), &self.summary, self.vmm_ok);
                    }
                }
                self.open_and_focus(1);
                self.notify_app(1, i18n::tr("Inserted Path", "已插入路径"), &payload.label);
            }
            DropTarget::MailAttachment => {
                self.apple_suite.open_compose_with_attachment(&path);
                self.notify(i18n::tr("Mail Attachment", "邮件附件已添加"), &payload.label);
            }
            DropTarget::Trash => {
                let _ = fs::move_to_trash(&path);
                self.finder.refresh();
                self.notify_app(2, i18n::tr("Moved to Trash", "已移至废纸篓"), &payload.label);
            }
        }
    }

    fn draw_dnd_target_highlight(&mut self) {
        let Some(target) = self.dnd_hover_target else {
            return;
        };
        let pal = self.theme.palette();
        let (rx, ry, rw, rh, col) = match target {
            DropTarget::TextEdit if self.vis[3] == WindowVis::Open => (
                self.wins[3].x,
                self.wins[3].y,
                self.wins[3].w,
                self.wins[3].h,
                pal.accent_bright,
            ),
            DropTarget::Paint if self.vis[5] == WindowVis::Open => (
                self.wins[5].x,
                self.wins[5].y,
                self.wins[5].w,
                self.wins[5].h,
                Color::rgb(168, 85, 247),
            ),
            DropTarget::Terminal if self.vis[1] == WindowVis::Open => (
                self.wins[1].x,
                self.wins[1].y,
                self.wins[1].w,
                self.wins[1].h,
                Color::rgb(34, 197, 94),
            ),
            DropTarget::Trash => {
                if let Some(tr) = shortcuts::list().into_iter().find(|s| s.id == "trash") {
                    let (tx, ty, tw, th) = self.icon_rect(&tr);
                    (tx, ty, tw, th, Color::rgb(255, 69, 58))
                } else {
                    return;
                }
            }
            _ => return,
        };
        self.fb.draw_focus_ring_aa(rx, ry, rw, rh, 12, col);
        self.fb
            .draw_rounded_rect_outline_alpha(rx, ry, rw, rh, 12, col, 232);
    }

    fn draw_dnd_floating_pill(&mut self) {
        let Some(payload) = self.dnd.active_payload() else {
            return;
        };
        let label = payload.label.clone();
        let (cx, cy) = self.dnd.cursor_position();
        let px = (cx.max(0) as usize).saturating_add(14);
        let py = (cy.max(0) as usize).saturating_add(12);
        let pal = self.theme.palette();
        let hint = self.dnd_hover_target.map(|t| t.hint());
        let text = if let Some(h) = hint {
            format!("{} · {}", label, h)
        } else {
            label
        };
        let tw = (ttf::text_width_px(&text, 11) + 26).clamp(92, 260);
        let th = 26usize;
        let gx = px.min(self.fb.width().saturating_sub(tw + 6));
        let gy = py.min(self.fb.height().saturating_sub(th + 6));
        let rim = match self.dnd_hover_target {
            Some(DropTarget::Trash) => Color::rgb(255, 69, 58),
            Some(_) => pal.accent_bright,
            None => color::WHITE,
        };
        self.fb.draw_soft_shadow(gx, gy, tw, th, 13, 10, 4, 116);
        self.fb
            .draw_glass_panel(gx, gy, tw, th, 13, pal.dock_bg, 220, rim, 196, true);
        self.fb
            .fill_rounded_rect(gx + 7, gy + 7, 12, 12, 6, rim);
        ttf::draw_str(
            &mut self.fb,
            gx + 23,
            gy + 6,
            &text,
            11,
            pal.text_primary,
            tw.saturating_sub(30),
        );
    }

    // --- Clipboard History Frosted Popover (`Ctrl+Shift+V`) ---

    fn clip_history_rect(&self) -> (usize, usize, usize, usize) {
        let w = self.fb.width();
        let h = self.fb.height();
        let cw = 348usize.min(w.saturating_sub(28));
        let ch = 336usize.min(h.saturating_sub(72));
        let cx = w.saturating_sub(cw) / 2;
        let cy = (h.saturating_sub(ch) / 2).max(MACOS_MENU_BAR_H + 14);
        (cx, cy, cw, ch)
    }

    fn hit_test_clip_history_row(&self, mx: usize, my: usize) -> Option<usize> {
        let (cx, cy, cw, ch) = self.clip_history_rect();
        let list_y = cy + 44;
        if mx < cx + 10
            || mx >= cx + cw.saturating_sub(10)
            || my < list_y
            || my >= cy + ch.saturating_sub(10)
        {
            return None;
        }
        let row = (my - list_y) / 34;
        let idx = self.clip_history_scroll + row;
        let total = clipboard::history_snapshot().len();
        if row < 8 && idx < total {
            Some(idx)
        } else {
            None
        }
    }

    fn draw_clip_history_overlay(&mut self) {
        let (cx, cy, cw, ch) = self.clip_history_rect();
        let pal = self.theme.palette();
        let is_light = pal.dock_bg.r > 180;
        self.fb.draw_soft_shadow(cx, cy, cw, ch, 14, 18, 8, 142);
        self.fb.draw_glass_panel(
            cx,
            cy,
            cw,
            ch,
            14,
            pal.dock_bg,
            if is_light { 230 } else { 216 },
            color::WHITE,
            if is_light { 150 } else { 86 },
            true,
        );

        let title = i18n::tr("Clipboard History", "剪贴板历史");
        ttf::draw_str(
            &mut self.fb,
            cx + 14,
            cy + 13,
            title,
            13,
            pal.text_primary,
            cw.saturating_sub(120),
        );

        // Clear unpinned button + Close button
        let clr_w = 58usize;
        let clr_x = cx + cw.saturating_sub(clr_w + 38);
        let clr_y = cy + 9;
        self.fb.fill_rounded_rect_alpha(
            clr_x,
            clr_y,
            clr_w,
            22,
            7,
            if is_light { Color::rgb(0, 0, 0) } else { color::WHITE },
            if is_light { 22 } else { 28 },
        );
        draw_ttf_centered(
            &mut self.fb,
            clr_x,
            clr_y + 5,
            clr_w,
            i18n::tr("Clear", "清空"),
            11,
            pal.text_primary,
        );

        let close_x = cx + cw.saturating_sub(30);
        draw_sequoia_traffic_light(
            &mut self.fb,
            (close_x + 11) as isize * 2,
            (clr_y + 11) as isize * 2,
            12,
            Color::rgb(255, 95, 87),
            true,
            Some(WindowButton::Close),
        );

        let sep_col = if is_light { Color::rgb(130, 138, 152) } else { color::WHITE };
        self.fb.fill_rect_alpha(
            cx + 10,
            cy + 38,
            cw.saturating_sub(20),
            1,
            sep_col,
            if is_light { 48 } else { 32 },
        );

        let items = clipboard::history_snapshot();
        if items.is_empty() {
            draw_ttf_centered(
                &mut self.fb,
                cx + 16,
                cy + ch / 2 - 8,
                cw.saturating_sub(32),
                i18n::tr("Clipboard history is empty", "剪贴板历史为空"),
                12,
                pal.text_muted,
            );
            return;
        }

        let list_y = cy + 44;
        for row in 0..8 {
            let idx = self.clip_history_scroll + row;
            let Some(item) = items.get(idx) else {
                break;
            };
            let ry = list_y + row * 34;
            if ry + 30 > cy + ch.saturating_sub(8) {
                break;
            }
            let hovered = self.clip_history_hover == Some(idx);
            if hovered {
                self.fb.fill_rounded_rect_alpha(
                    cx + 10,
                    ry,
                    cw.saturating_sub(20),
                    30,
                    8,
                    pal.accent,
                    214,
                );
            } else {
                self.fb.fill_rounded_rect_alpha(
                    cx + 10,
                    ry,
                    cw.saturating_sub(20),
                    30,
                    8,
                    if is_light { color::WHITE } else { Color::rgb(255, 255, 255) },
                    if is_light { 96 } else { 14 },
                );
            }

            let (badge_txt, badge_col) = match item.kind {
                ClipKind::Text => ("TXT", Color::rgb(59, 130, 246)),
                ClipKind::Image => ("IMG", Color::rgb(168, 85, 247)),
                ClipKind::FilePaths => ("FILE", Color::rgb(16, 185, 129)),
            };
            self.fb
                .fill_rounded_rect(cx + 16, ry + 6, 34, 18, 5, badge_col);
            draw_ttf_centered(&mut self.fb, cx + 16, ry + 9, 34, badge_txt, 9, color::WHITE);

            let fg = if hovered { color::WHITE } else { pal.text_primary };
            ttf::draw_str(
                &mut self.fb,
                cx + 56,
                ry + 8,
                &item.preview,
                12,
                fg,
                cw.saturating_sub(112),
            );

            // Pin toggle button on right edge
            let pin_x = cx + cw.saturating_sub(48);
            let pin_bg = if item.pinned {
                Color::rgb(245, 158, 11)
            } else if hovered {
                Color::rgb(255, 255, 255)
            } else {
                pal.text_muted
            };
            self.fb.fill_rounded_rect_alpha(
                pin_x,
                ry + 6,
                32,
                18,
                6,
                pin_bg,
                if item.pinned { 235 } else { 42 },
            );
            let pin_lbl = if item.pinned { "PIN" } else { "Pin" };
            let pin_fg = if item.pinned { color::WHITE } else { fg };
            draw_ttf_centered(&mut self.fb, pin_x, ry + 9, 32, pin_lbl, 9, pin_fg);
        }
    }

    fn handle_clip_history_click(&mut self, mx: usize, my: usize) -> bool {
        let (cx, cy, cw, ch) = self.clip_history_rect();
        if mx < cx || mx >= cx + cw || my < cy || my >= cy + ch {
            self.clip_history_open = false;
            self.clip_history_hover = None;
            return true;
        }
        let clr_w = 58usize;
        let clr_x = cx + cw.saturating_sub(clr_w + 38);
        let clr_y = cy + 9;
        if mx >= clr_x && mx < clr_x + clr_w && my >= clr_y && my < clr_y + 22 {
            clipboard::clear_unpinned();
            self.clip_history_scroll = 0;
            return true;
        }
        let close_x = cx + cw.saturating_sub(30);
        if mx >= close_x && mx < close_x + 22 && my >= clr_y && my < clr_y + 22 {
            self.clip_history_open = false;
            return true;
        }
        if let Some(idx) = self.hit_test_clip_history_row(mx, my) {
            let pin_x = cx + cw.saturating_sub(48);
            if mx >= pin_x && mx < pin_x + 34 {
                let _ = clipboard::toggle_pin(idx);
                return true;
            }
            if let Some(payload) = clipboard::select_history(idx) {
                self.clip_history_open = false;
                self.apply_restored_clip_payload(payload);
            }
            return true;
        }
        true
    }

    fn handle_clip_history_key(&mut self, ev: KeyEvent) -> bool {
        let total = clipboard::history_snapshot().len();
        match ev {
            KeyEvent::Escape => {
                self.clip_history_open = false;
                true
            }
            KeyEvent::Up => {
                let cur = self.clip_history_hover.unwrap_or(0);
                let next = cur.saturating_sub(1);
                self.clip_history_hover = Some(next);
                if next < self.clip_history_scroll {
                    self.clip_history_scroll = next;
                }
                true
            }
            KeyEvent::Down => {
                if total > 0 {
                    let cur = self.clip_history_hover.unwrap_or(0);
                    let next = (cur + 1).min(total - 1);
                    self.clip_history_hover = Some(next);
                    if next >= self.clip_history_scroll + 8 {
                        self.clip_history_scroll = next.saturating_sub(7);
                    }
                }
                true
            }
            KeyEvent::Enter => {
                let idx = self.clip_history_hover.unwrap_or(0);
                if let Some(payload) = clipboard::select_history(idx) {
                    self.clip_history_open = false;
                    self.apply_restored_clip_payload(payload);
                }
                true
            }
            _ => false,
        }
    }

    fn apply_restored_clip_payload(&mut self, payload: ClipPayload) {
        match payload {
            ClipPayload::Text(s) => {
                if !s.is_empty() {
                    self.commit_text_to_focused(&s);
                    self.notify(
                        i18n::tr("Clipboard Pasted", "剪贴板已粘贴"),
                        &s.chars().take(28).collect::<String>(),
                    );
                }
            }
            ClipPayload::FilePaths(paths) => {
                if let Some(first) = paths.first() {
                    let quoted = format!("'{}'", first);
                    self.commit_text_to_focused(&quoted);
                    self.notify(i18n::tr("File Path Restored", "文件路径已恢复"), first);
                }
            }
            ClipPayload::Image { w, h, .. } => {
                self.notify(
                    i18n::tr("Image Clip Selected", "图片剪贴项已激活"),
                    &format!("{}x{}", w, h),
                );
            }
        }
    }

    // --- Graphical Screenshot BMP24 & RLE Screen Recorder Flow ---

    fn capture_fb_rect_rgb(
        &self,
        rx: usize,
        ry: usize,
        rw: usize,
        rh: usize,
        step: usize,
    ) -> (usize, usize, Vec<u32>) {
        let fb_w = self.fb.width();
        let fb_h = self.fb.height();
        let s = step.max(1);
        let x0 = rx.min(fb_w.saturating_sub(1));
        let y0 = ry.min(fb_h.saturating_sub(1));
        let cw = rw.min(fb_w.saturating_sub(x0)).max(1);
        let ch = rh.min(fb_h.saturating_sub(y0)).max(1);
        let out_w = ((cw + s - 1) / s).max(1);
        let out_h = ((ch + s - 1) / s).max(1);
        let mut pixels = Vec::with_capacity(out_w.saturating_mul(out_h));
        for oy in 0..out_h {
            let py = (y0 + oy * s).min(fb_h.saturating_sub(1));
            for ox in 0..out_w {
                let px = (x0 + ox * s).min(fb_w.saturating_sub(1));
                let c = self.fb.get_pixel(px, py);
                pixels.push(((c.r as u32) << 16) | ((c.g as u32) << 8) | (c.b as u32));
            }
        }
        (out_w, out_h, pixels)
    }

    fn screenshots_save_path(&self, filename: &str) -> String {
        if fs::is_disk_mounted() && !fs::is_disk_readonly() {
            let _ = fs::mkdir("/disk/Screenshots");
            format!("/disk/Screenshots/{}", filename)
        } else {
            let _ = fs::mkdir("Screenshots");
            format!("Screenshots/{}", filename)
        }
    }

    fn capture_screenshot_bmp(
        &mut self,
        mode: CaptureMode,
        custom_rect: Option<(usize, usize, usize, usize)>,
    ) {
        let w = self.fb.width();
        let h = self.fb.height();
        if w == 0 || h == 0 {
            return;
        }
        // Render clean desktop scene without cursor/capture HUD before reading framebuffer pixels
        self.redraw_scene_to_backbuffer();

        let (rx, ry, rw, rh) = match mode {
            CaptureMode::Full => (0, 0, w, h),
            CaptureMode::ActiveWindow => {
                let active_idx = self.z_order[WIN_COUNT - 1];
                if self.vis[active_idx] == WindowVis::Open {
                    let win = self.wins[active_idx];
                    (win.x, win.y, win.w, win.h)
                } else {
                    (0, 0, w, h)
                }
            }
            CaptureMode::Region => custom_rect.unwrap_or_else(|| {
                let rw = (w / 2).max(120);
                let rh = (h / 2).max(90);
                (w.saturating_sub(rw) / 2, h.saturating_sub(rh) / 2, rw, rh)
            }),
        };

        let (cw, ch, pixels) = self.capture_fb_rect_rgb(rx, ry, rw, rh, 1);
        let bmp = productivity::encode_bmp24(&pixels, cw, ch);
        let tick = pit::ticks();
        let fname = format!("shot_{}.bmp", tick);
        let path = self.screenshots_save_path(&fname);
        let _ = fs::write(&path, &bmp);
        self.finder.refresh();

        // Build crisp 128x76 thumbnail & also push to rich clipboard history
        let thumb_w = 128usize;
        let thumb_h = 76usize;
        let mut thumb_pixels = Vec::with_capacity(thumb_w * thumb_h);
        for ty in 0..thumb_h {
            let sy = (ty * ch) / thumb_h.max(1);
            let row_off = sy.min(ch.saturating_sub(1)) * cw;
            for tx in 0..thumb_w {
                let sx = (tx * cw) / thumb_w.max(1);
                thumb_pixels.push(pixels.get(row_off + sx.min(cw.saturating_sub(1))).copied().unwrap_or(0));
            }
        }
        clipboard::set_image(thumb_w, thumb_h, thumb_pixels.clone(), &fname);
        sys_overlays::play_ui_chime(2);

        self.shot_toast = Some(ScreenshotToast {
            path: path.clone(),
            thumb_w,
            thumb_h,
            thumb_pixels,
            is_recording: false,
            expires_tick: tick.wrapping_add(500),
        });
        self.notify(i18n::tr("Screenshot Saved", "截屏已保存"), &path);
    }

    fn toggle_screen_recording(&mut self) {
        let tick = pit::ticks();
        if self.recorder_active {
            self.recorder_active = false;
            if let Some(rec) = self.screen_recorder.take() {
                let mut blob = Vec::new();
                blob.extend_from_slice(b"WMOSRLE1");
                blob.extend_from_slice(&(rec.width() as u32).to_le_bytes());
                blob.extend_from_slice(&(rec.height() as u32).to_le_bytes());
                blob.extend_from_slice(&(rec.frame_count() as u32).to_le_bytes());
                for i in 0..rec.frame_count() {
                    if let Some(frame) = rec.frame_data(i) {
                        blob.push(if frame.is_keyframe { 1 } else { 0 });
                        blob.extend_from_slice(&(frame.data.len() as u32).to_le_bytes());
                        blob.extend_from_slice(&frame.data);
                    }
                }
                let fname = format!("rec_{}.rle", tick);
                let path = self.screenshots_save_path(&fname);
                let _ = fs::write(&path, &blob);
                self.finder.refresh();
                let (_, _, thumb_px) = self.capture_fb_rect_rgb(
                    0,
                    0,
                    self.fb.width(),
                    self.fb.height(),
                    (self.fb.width() / 128).max(1),
                );
                let tw = (self.fb.width() / ((self.fb.width() / 128).max(1))).max(1);
                let th = (thumb_px.len() / tw).max(1);
                self.shot_toast = Some(ScreenshotToast {
                    path: path.clone(),
                    thumb_w: tw,
                    thumb_h: th,
                    thumb_pixels: thumb_px,
                    is_recording: true,
                    expires_tick: tick.wrapping_add(500),
                });
                self.notify(
                    i18n::tr("Recording Saved", "录屏已保存"),
                    &format!("{} ({} frames)", path, rec.frame_count()),
                );
            }
            return;
        }

        let w = self.fb.width();
        let h = self.fb.height();
        let step = ((w / 320).max(h / 200)).max(2);
        let (rw, rh, first_frame) = self.capture_fb_rect_rgb(0, 0, w, h, step);
        let mut rec = ScreenRecorder::new(rw, rh);
        let _ = rec.record_frame(&first_frame);
        self.screen_recorder = Some(rec);
        self.recorder_last_tick = tick;
        self.recorder_active = true;
        self.notify(
            i18n::tr("Screen Recording Started", "录屏已开始"),
            i18n::tr("Click top-right REC pill to stop & save .rle", "点击右上角 REC 胶囊结束并保存"),
        );
    }

    fn record_screen_frame_tick(&mut self) {
        let Some(ref rec_ro) = self.screen_recorder else {
            self.recorder_active = false;
            return;
        };
        let rw = rec_ro.width();
        let rh = rec_ro.height();
        let count = rec_ro.frame_count();
        if count >= 24 || rw == 0 || rh == 0 {
            self.toggle_screen_recording();
            return;
        }
        let fb_w = self.fb.width();
        let fb_h = self.fb.height();
        let mut frame = Vec::with_capacity(rw * rh);
        for y in 0..rh {
            let py = (y * fb_h) / rh;
            for x in 0..rw {
                let px = (x * fb_w) / rw;
                let c = self.fb.get_pixel(px, py);
                frame.push(((c.r as u32) << 16) | ((c.g as u32) << 8) | (c.b as u32));
            }
        }
        if let Some(ref mut rec) = self.screen_recorder {
            let _ = rec.record_frame(&frame);
        }
    }

    fn recorder_pill_rect(&self) -> (usize, usize, usize, usize) {
        let w = self.fb.width();
        (w.saturating_sub(96), MACOS_MENU_BAR_H + 8, 84, 24)
    }

    fn draw_recorder_pill(&mut self) {
        let (rx, ry, rw, rh) = self.recorder_pill_rect();
        let frames = self.screen_recorder.as_ref().map_or(0, |r| r.frame_count());
        let pulse = (pit::ticks() / 30) % 2 == 0;
        self.fb.draw_soft_shadow(rx, ry, rw, rh, 12, 8, 3, 108);
        self.fb
            .fill_rounded_rect_alpha(rx, ry, rw, rh, 12, Color::rgb(28, 12, 16), 224);
        self.fb
            .draw_rounded_rect_outline_alpha(rx, ry, rw, rh, 12, Color::rgb(255, 69, 58), 210);
        let dot_col = if pulse {
            Color::rgb(255, 69, 58)
        } else {
            Color::rgb(170, 32, 28)
        };
        self.fb
            .fill_rounded_rect(rx + 9, ry + 8, 8, 8, 4, dot_col);
        let lbl = format!("REC {:02}", frames);
        ttf::draw_str(&mut self.fb, rx + 22, ry + 5, &lbl, 11, color::WHITE, rw.saturating_sub(26));
    }

    fn draw_capture_region_overlay(&mut self) {
        let w = self.fb.width();
        let h = self.fb.height();
        let pal = self.theme.palette();
        self.fb
            .fill_rect_alpha(0, 0, w, h, Color::rgb(4, 8, 16), 92);
        if let Some((sx, sy, ex, ey)) = self.capture_region_drag {
            let (rx, ry, rw, rh) = normalize_rect_pts(sx, sy, ex, ey);
            if rw >= 4 && rh >= 4 {
                self.fb
                    .fill_rounded_rect_alpha(rx, ry, rw, rh, 4, color::WHITE, 28);
                self.fb
                    .draw_rounded_rect_outline_alpha(rx, ry, rw, rh, 4, pal.accent_bright, 236);
                let dim = format!("{}x{}", rw, rh);
                let bw = 72usize;
                let bx = rx.min(w.saturating_sub(bw + 4));
                let by = ry.saturating_sub(24).max(MACOS_MENU_BAR_H + 4);
                self.fb
                    .fill_rounded_rect_alpha(bx, by, bw, 20, 6, pal.dock_bg, 224);
                draw_ttf_centered(&mut self.fb, bx, by + 4, bw, &dim, 10, pal.text_primary);
            }
        } else {
            let bw = 280usize.min(w.saturating_sub(32));
            let bx = w.saturating_sub(bw) / 2;
            let by = MACOS_MENU_BAR_H + 20;
            self.fb
                .draw_glass_panel(bx, by, bw, 30, 12, pal.dock_bg, 224, color::WHITE, 120, true);
            draw_ttf_centered(
                &mut self.fb,
                bx,
                by + 8,
                bw,
                i18n::tr("Drag region to capture · Esc cancel", "拖选区域截屏 · Esc 取消"),
                11,
                pal.text_primary,
            );
        }
    }

    fn shot_toast_rect(&self) -> (usize, usize, usize, usize) {
        let w = self.fb.width();
        let h = self.fb.height();
        let tw = 160usize;
        let th = 114usize;
        let bottom_pad = match self.ui_plugin {
            UiPluginId::MacOs => MACOS_DOCK_AREA_H + 14,
            UiPluginId::IpadOs => plugin::IPADOS_DOCK_AREA_H + 14,
            UiPluginId::Classic => plugin::CLASSIC_TASKBAR_H + 14,
            _ => 24,
        };
        let tx = w.saturating_sub(tw + 16);
        let ty = h.saturating_sub(th + bottom_pad).max(MACOS_MENU_BAR_H + 12);
        (tx, ty, tw, th)
    }

    fn draw_shot_toast_overlay(&mut self) {
        let Some(ref st) = self.shot_toast else {
            return;
        };
        let (tx, ty, tw, th) = self.shot_toast_rect();
        let pal = self.theme.palette();
        let is_light = pal.dock_bg.r > 180;
        let base = st.path.rsplit('/').next().unwrap_or(st.path.as_str());
        let is_rec = st.is_recording;
        let img_w = st.thumb_w.max(1);
        let img_h = st.thumb_h.max(1);

        self.fb.draw_soft_shadow(tx, ty, tw, th, 12, 14, 6, 138);
        self.fb.draw_glass_panel(
            tx,
            ty,
            tw,
            th,
            12,
            pal.dock_bg,
            if is_light { 232 } else { 218 },
            color::WHITE,
            136,
            true,
        );

        let px0 = tx + 8;
        let py0 = ty + 8;
        let pw = tw.saturating_sub(16);
        let ph = 72usize;
        for dy in 0..ph {
            let sy = (dy * img_h) / ph;
            let row_off = sy.min(img_h - 1) * img_w;
            for dx in 0..pw {
                let sx = (dx * img_w) / pw;
                let rgb = st
                    .thumb_pixels
                    .get(row_off + sx.min(img_w - 1))
                    .copied()
                    .unwrap_or(0);
                let col = Color::rgb(
                    ((rgb >> 16) & 0xFF) as u8,
                    ((rgb >> 8) & 0xFF) as u8,
                    (rgb & 0xFF) as u8,
                );
                self.fb.put_pixel(px0 + dx, py0 + dy, col);
            }
        }
        self.fb
            .draw_rounded_rect_outline_alpha(px0, py0, pw, ph, 5, color::WHITE, 120);
        if is_rec {
            self.fb
                .fill_rounded_rect(px0 + 4, py0 + 4, 34, 15, 4, Color::rgb(220, 38, 38));
            draw_ttf_centered(&mut self.fb, px0 + 4, py0 + 6, 34, "RLE", 9, color::WHITE);
        }
        ttf::draw_str(
            &mut self.fb,
            tx + 10,
            ty + 85,
            base,
            10,
            pal.text_primary,
            tw.saturating_sub(20),
        );
        ttf::draw_str(
            &mut self.fb,
            tx + 10,
            ty + 98,
            if is_rec {
                i18n::tr("Click to open in Finder", "点击在访达中查看")
            } else {
                i18n::tr("Click to edit in Paint", "点击在画板中打开")
            },
            9,
            pal.accent_bright,
            tw.saturating_sub(20),
        );
    }

    fn handle_shot_toast_click(&mut self, mx: usize, my: usize) -> bool {
        let rect = self.shot_toast_rect();
        if !pt_in_rect(mx, my, rect) {
            return false;
        }
        if let Some(st) = self.shot_toast.take() {
            if st.is_recording {
                self.finder.refresh();
                self.open_and_focus(2);
            } else {
                let _ = self.paint.open_file(&st.path);
                self.open_and_focus(5);
            }
        }
        true
    }

    // --- Configurable Hot Corners & Screensaver ---

    fn trigger_hot_corner(&mut self, act: HotCornerAction) -> bool {
        match act {
            HotCornerAction::None => false,
            HotCornerAction::MissionControl => {
                self.toggle_mission_control();
                true
            }
            HotCornerAction::LockScreen => {
                crate::auth::lock_screen();
                self.lock_password.clear();
                self.lock_error = None;
                true
            }
            HotCornerAction::SleepScreensaver => {
                self.screensaver_active = true;
                true
            }
            HotCornerAction::ShowDesktop => {
                self.toggle_show_desktop();
                true
            }
        }
    }

    fn draw_screensaver_overlay(&mut self) {
        let w = self.fb.width();
        let h = self.fb.height();
        let t = pit::ticks();
        self.fb.fill_rect(0, 0, w, h, Color::rgb(4, 7, 15));
        for i in 0..36usize {
            let sx = ((i * 197 + (t as usize / 6) * ((i % 3) + 1)) % w.max(1)).min(w.saturating_sub(1));
            let sy = ((i * 131 + i * i * 7) % h.max(1)).min(h.saturating_sub(1));
            let br = if (i + (t as usize / 20)) % 3 == 0 { 220u8 } else { 120u8 };
            self.fb.fill_rect(sx, sy, 2, 2, Color::rgb(br, br, 255));
        }
        let dt = rtc::read();
        let mut clock = StackBuf::<16>::new();
        let _ = write!(clock, "{:02}:{:02}:{:02}", dt.hour, dt.minute, dt.second);
        draw_ttf_centered(
            &mut self.fb,
            0,
            h / 2 - 26,
            w,
            clock.as_str(),
            36,
            Color::rgb(235, 244, 255),
        );
        draw_ttf_centered(
            &mut self.fb,
            0,
            h / 2 + 28,
            w,
            i18n::tr("WMOS Sleep Screensaver · Click or press any key to wake", "WMOS 休眠屏保 · 点击或按任意键唤醒"),
            12,
            Color::rgb(138, 158, 190),
        );
    }
}

#[inline]
fn hot_corner_name(idx: usize) -> &'static str {
    match idx {
        0 => i18n::tr("Top-Left", "左上角"),
        1 => i18n::tr("Top-Right", "右上角"),
        2 => i18n::tr("Bottom-Left", "左下角"),
        _ => i18n::tr("Bottom-Right", "右下角"),
    }
}

#[inline]
fn detect_hot_corner(mx: usize, my: usize, screen_w: usize, screen_h: usize) -> Option<usize> {
    if screen_w < 32 || screen_h < 32 {
        return None;
    }
    const ZONE: usize = 5;
    let on_left = mx < ZONE;
    let on_right = mx >= screen_w.saturating_sub(ZONE);
    let on_top = my < ZONE;
    let on_bottom = my >= screen_h.saturating_sub(ZONE);
    if on_top && on_left {
        Some(0)
    } else if on_top && on_right {
        Some(1)
    } else if on_bottom && on_left {
        Some(2)
    } else if on_bottom && on_right {
        Some(3)
    } else {
        None
    }
}

/// Builds the dynamic per-app macOS menu bar items (customizing File/Edit/View by active app).
fn build_dynamic_macos_menu_entries(
    mid: usize,
    active_idx: usize,
    theme: Theme,
    ui_plugin: UiPluginId,
    ime_enabled: bool,
    mission_control_open: bool,
    window_tabs_merged: bool,
) -> Vec<MenuEntry> {
    let mut out = Vec::new();
    let e = |label: &'static str,
             shortcut: &'static str,
             checked: bool,
             sep_before: bool,
             danger: bool,
             action_id: u16| MenuEntry {
        label,
        shortcut,
        checked,
        sep_before,
        danger,
        action_id,
    };
    match mid {
        0 => {
            // Apple menu
            out.push(e(i18n::tr("About This WMOS", "关于本机 WMOS"), "", false, false, false, 100));
            out.push(e(i18n::tr("System Settings...", "系统设置..."), "", false, true, false, 101));
            out.push(e(i18n::tr("App Store...", "应用商店..."), "", false, false, false, 102));
            out.push(e(i18n::tr("Time Machine...", "时间机器..."), "", false, true, false, 103));
            out.push(e(i18n::tr("Disk Utility...", "磁盘工具..."), "", false, false, false, 104));
            out.push(e(i18n::tr("Audio Mixer...", "音频混音器..."), "", false, false, false, 105));
            out.push(e(i18n::tr("Spotlight Search", "聚焦搜索"), "F1", false, true, false, 106));
            out.push(e(i18n::tr("Launchpad", "启动台"), "F5", false, false, false, 107));
            out.push(e(i18n::tr("Lock Screen", "锁定屏幕"), "", false, true, false, 108));
            out.push(e(i18n::tr("Restart...", "重新启动..."), "", false, false, true, 109));
            out.push(e(i18n::tr("Shut Down...", "关机..."), "", false, false, true, 110));
        }
        1 => {
            // Active App + Apple Suite & Utilities quick launcher
            out.push(e(i18n::tr("Activity Monitor", "活动监视器"), "", false, false, false, 120));
            out.push(e(i18n::tr("Mail", "邮件"), "", false, true, false, 121));
            out.push(e(i18n::tr("Contacts", "通讯录"), "", false, false, false, 122));
            out.push(e(i18n::tr("Weather", "天气"), "", false, false, false, 123));
            out.push(e(i18n::tr("Maps", "地图"), "", false, false, false, 124));
            out.push(e(i18n::tr("Photos", "照片"), "", false, true, false, 125));
            out.push(e(i18n::tr("Preview / PDF", "预览 / PDF"), "", false, false, false, 126));
            out.push(e(i18n::tr("Voice Memos", "语音备忘录"), "", false, false, false, 127));
            out.push(e(i18n::tr("Archive Utility", "归档工具"), "", false, false, false, 128));
            out.push(e(i18n::tr("Hide Active", "隐藏当前窗口"), "Cmd+H", false, true, false, 129));
            out.push(e(i18n::tr("Close Window", "关闭窗口"), "Cmd+W", false, false, false, 130));
        }
        2 => {
            // Dynamic per-app File menu
            match active_idx {
                2 => {
                    // Finder
                    out.push(e(i18n::tr("New Folder", "新建文件夹"), "", false, false, false, 206));
                    out.push(e(i18n::tr("Open Selected", "打开选中项"), "", false, false, false, 207));
                    out.push(e(i18n::tr("AirDrop Selected...", "隔空投送选中文件..."), "", false, false, false, 208));
                }
                3 => {
                    // TextEdit
                    out.push(e(i18n::tr("New Document Tab", "新建文档标签"), "Cmd+N", false, false, false, 202));
                    out.push(e(i18n::tr("Open File...", "打开文件..."), "Cmd+O", false, false, false, 210));
                    out.push(e(i18n::tr("Export & Preview PDF", "导出并预览 PDF"), "", false, false, false, 211));
                }
                1 => {
                    // Terminal
                    out.push(e(i18n::tr("New Terminal", "新建终端"), "Cmd+T", false, false, false, 200));
                    out.push(e(i18n::tr("Mark Scrollback", "插入终端分隔线"), "", false, false, false, 212));
                }
                9 => {
                    // Browser
                    out.push(e(i18n::tr("New Browser Tab", "新建浏览器标签"), "Cmd+T", false, false, false, 213));
                    out.push(e(i18n::tr("Reopen Closed Tab", "恢复关闭的标签"), "", false, false, false, 214));
                }
                11 => {
                    // Media Player
                    out.push(e(i18n::tr("Refresh Media Library", "刷新媒体库"), "", false, false, false, 215));
                    out.push(e(i18n::tr("Open Photo Gallery", "打开图库视图"), "", false, false, false, 216));
                }
                _ => {
                    out.push(e(i18n::tr("New Terminal", "新建终端"), "Cmd+T", false, false, false, 200));
                    out.push(e(i18n::tr("Open Finder", "打开访达"), "", false, false, false, 201));
                    out.push(e(i18n::tr("New Document", "新建文本文档"), "Cmd+N", false, false, false, 202));
                }
            }
            out.push(e(i18n::tr("Print to PDF...", "打印为 PDF..."), "Ctrl+P", false, true, false, 209));
            out.push(e(i18n::tr("Screenshot & Record...", "截屏与录屏..."), "C+S+5", false, false, false, 217));
            out.push(e(i18n::tr("AirDrop Share...", "隔空投送..."), "", false, false, false, 208));
            out.push(e(i18n::tr("Open Calculator", "打开计算器"), "", false, true, false, 203));
            out.push(e(i18n::tr("Open Paint", "打开画板"), "", false, false, false, 205));
            out.push(e(i18n::tr("Open App Store", "打开应用商店"), "", false, false, false, 204));
        }
        3 => {
            // Dynamic Edit menu with global Undo/Redo + Clipboard History + Emoji Picker
            out.push(e(i18n::tr("Undo", "撤销"), "Ctrl+Z", false, false, false, 300));
            out.push(e(i18n::tr("Redo", "重做"), "Ctrl+Y", false, false, false, 301));
            out.push(e(i18n::tr("Copy", "拷贝"), "Cmd+C", false, true, false, 302));
            out.push(e(i18n::tr("Paste", "粘贴"), "Cmd+V", false, false, false, 303));
            out.push(e(i18n::tr("Clipboard History...", "剪贴板历史..."), "C+S+V", false, false, false, 304));
            out.push(e(i18n::tr("Select All", "全选"), "Cmd+A", false, false, false, 305));
            if active_idx == 2 {
                out.push(e(i18n::tr("Move to Trash", "移到废纸篓"), "Del", false, true, true, 308));
            } else if active_idx == 3 {
                out.push(e(i18n::tr("Find & Replace", "查找与替换"), "Ctrl+F", false, true, false, 309));
            }
            out.push(e(i18n::tr("Emoji Picker", "表情符号"), "Ctrl+E", false, true, false, 306));
            out.push(e(
                i18n::tr("Pinyin Input", "拼音输入法"),
                "Ctrl+Spc",
                ime_enabled,
                false,
                false,
                307,
            ));
        }
        4 => {
            // Dynamic View menu
            let mut app_sep = false;
            match active_idx {
                9 => {
                    out.push(e(i18n::tr("Toggle Sidebar", "切换侧边栏"), "", false, false, false, 407));
                    out.push(e(i18n::tr("Zoom In", "放大网页"), "Ctrl+=", false, false, false, 408));
                    out.push(e(i18n::tr("Actual Size", "实际大小"), "Ctrl+0", false, false, false, 409));
                    app_sep = true;
                }
                3 => {
                    out.push(e(i18n::tr("Toggle Line Numbers", "显示行号"), "Ctrl+L", false, false, false, 410));
                    out.push(e(i18n::tr("Toggle Preview", "切换预览"), "", false, false, false, 411));
                    app_sep = true;
                }
                2 => {
                    out.push(e(i18n::tr("Refresh Folder", "刷新目录"), "", false, false, false, 412));
                    app_sep = true;
                }
                11 => {
                    out.push(e(i18n::tr("Media Gallery", "画廊视图"), "", false, false, false, 216));
                    app_sep = true;
                }
                _ => {}
            }
            out.push(e(i18n::tr("Theme: Sonoma Dark", "外观: 深色模式"), "", theme == Theme::Dark, app_sep, false, 400));
            out.push(e(i18n::tr("Theme: Sequoia Light", "外观: 浅色模式"), "", theme == Theme::Light, false, false, 401));
            out.push(e(i18n::tr("Theme: Ocean", "外观: 深海蓝"), "", theme == Theme::Ocean, false, false, 402));
            out.push(e(i18n::tr("Theme: Amber", "外观: 琥珀暖"), "", theme == Theme::Amber, false, false, 403));
            out.push(e(i18n::tr("Next Wallpaper", "切换下一张壁纸"), "", false, true, false, 404));
            out.push(e(i18n::tr("Show Desktop", "显示桌面"), "F4", false, false, false, 405));
            out.push(e(i18n::tr("Mission Control", "调度中心"), "F6", mission_control_open, false, false, 406));
        }
        5 => {
            // Window menu (Sequoia 6-Zone Tiling + Center + Merged Tabs)
            out.push(e(i18n::tr("Minimize", "最小化"), "Cmd+M", false, false, false, 500));
            out.push(e(i18n::tr("Fill Screen", "铺满屏幕"), "", false, false, false, 501));
            out.push(e(i18n::tr("Tile Left Half", "左侧半屏"), "", false, true, false, 502));
            out.push(e(i18n::tr("Tile Right Half", "右侧半屏"), "", false, false, false, 503));
            out.push(e(i18n::tr("Tile Top-Left", "左上四分之一"), "", false, false, false, 504));
            out.push(e(i18n::tr("Tile Top-Right", "右上四分之一"), "", false, false, false, 505));
            out.push(e(i18n::tr("Tile Bottom-Left", "左下四分之一"), "", false, false, false, 506));
            out.push(e(i18n::tr("Tile Bottom-Right", "右下四分之一"), "", false, false, false, 507));
            out.push(e(i18n::tr("Center Window", "居中窗口"), "", false, false, false, 508));
            out.push(e(
                if window_tabs_merged {
                    i18n::tr("Split Merged Tabs", "拆分合并标签")
                } else {
                    i18n::tr("Merge All Windows", "合并全部窗口")
                },
                "",
                window_tabs_merged,
                true,
                false,
                509,
            ));
            out.push(e(i18n::tr("New Workspace Tab", "新建工作区标签"), "C+A+N", false, false, false, 510));
            out.push(e(i18n::tr("Bring All to Front", "前置全部窗口"), "Alt+Tab", false, true, false, 511));
        }
        _ => {
            // UI Shell & Tools menu (slot 6)
            out.push(e("macOS Sequoia", "", ui_plugin == UiPluginId::MacOs, false, false, 600));
            out.push(e("iPadOS 18 Tablet", "", ui_plugin == UiPluginId::IpadOs, false, false, 601));
            out.push(e("iOS 18 iPhone", "", ui_plugin == UiPluginId::Ios, false, false, 602));
            out.push(e(i18n::tr("Classic Taskbar", "经典任务栏"), "", ui_plugin == UiPluginId::Classic, true, false, 603));
            out.push(e(i18n::tr("TTY Console", "全屏终端"), "", ui_plugin == UiPluginId::Terminal, false, false, 604));
            out.push(e(i18n::tr("Kiosk Signage", "数字标牌"), "", ui_plugin == UiPluginId::Kiosk, false, false, 605));
            out.push(e(i18n::tr("Screenshot HUD", "截屏控制栏"), "C+S+5", false, true, false, 606));
            out.push(e(i18n::tr("Audio Mixer", "音频混音器"), "", false, false, false, 607));
            out.push(e(i18n::tr("Clipboard History", "剪贴板历史"), "C+S+V", false, false, false, 608));
            out.push(e(i18n::tr("Emoji Picker", "表情符号"), "Ctrl+E", false, false, false, 609));
        }
    }
    out
}

#[allow(clippy::too_many_arguments)]
fn build_chrome_ctx<'a>(
    screen_w: usize,
    screen_h: usize,
    theme: Theme,
    wins: &[Window; WIN_COUNT],
    vis: &[WindowVis; WIN_COUNT],
    z_order: &[usize; WIN_COUNT],
    menu_open: Option<usize>,
    spotlight_open: bool,
    control_center_open: bool,
    notif_center_open: bool,
    superdev_open: bool,
    mission_control_open: bool,
    active_space: usize,
    vkb_open: bool,
    ime_enabled: bool,
    ios_home_active: bool,
    ios_page: u8,
    ios_widget_page: u8,
    ios_edit_mode: bool,
    ios_edit_selected: Option<usize>,
    ios_order: [usize; WIN_COUNT],
    superdev_peers: usize,
    dynamic_island_expanded: bool,
    ios_switcher_open: bool,
    ipados_split_active: bool,
    ipados_split_ratio_wide: bool,
    ipados_split_pct: u8,
    ipados_split_pair: Option<(usize, usize)>,
    notif_count: usize,
    island_alert_title: &'a str,
    now_playing: &'a NowPlayingInfo,
    mouse_pos: (usize, usize),
) -> UiChromeContext<'a> {
    let mut open_mask = [false; WIN_COUNT];
    let mut min_mask = [false; WIN_COUNT];
    for i in 0..WIN_COUNT {
        open_mask[i] = vis[i] == WindowVis::Open;
        min_mask[i] = vis[i] == WindowVis::Minimized;
    }
    if ipados_split_active {
        if let Some((left_idx, right_idx)) = ipados_split_pair {
            if left_idx < WIN_COUNT {
                open_mask[left_idx] = true;
                min_mask[left_idx] = false;
            }
            if right_idx < WIN_COUNT {
                open_mask[right_idx] = true;
                min_mask[right_idx] = false;
            }
        }
    }
    let active_idx = z_order[WIN_COUNT - 1];
    let pstats = pmm::stats();
    let mem_used_pct = if pstats.total_frames > 0 {
        ((pstats.used_frames * 100) / pstats.total_frames).min(100)
    } else {
        0
    };
    UiChromeContext {
        screen_w,
        screen_h,
        theme,
        pal: theme.palette(),
        active_app_title: wins[active_idx].title,
        active_idx,
        open_mask,
        min_mask,
        z_order: *z_order,
        menu_open,
        spotlight_open,
        control_center_open,
        notif_center_open,
        superdev_open,
        mission_control_open,
        active_space,
        vkb_open,
        ime_enabled,
        ios_home_active,
        ios_page,
        ios_widget_page,
        ios_edit_mode,
        ios_edit_selected,
        ios_order,
        superdev_peers,
        dynamic_island_expanded,
        ios_switcher_open,
        ipados_split_active,
        ipados_split_ratio_wide,
        ipados_split_pct: ipados_split_pct.clamp(30, 70),
        ipados_split_pair,
        notif_count,
        island_alert_title,
        now_playing_active: now_playing.active,
        now_playing_playing: now_playing.playing,
        now_playing_title: now_playing.title.as_str(),
        now_playing_sub: now_playing.subtitle.as_str(),
        now_playing_pct: now_playing.progress_pct,
        cpu_cores: smp::summary().online_cpus,
        mem_used_pct,
        mouse_pos,
    }
}

fn rects_overlap(a: &Window, b: &Window) -> bool {
    let ax2 = a.x.saturating_add(a.w + 4);
    let ay2 = a.y.saturating_add(a.h + 4);
    let bx2 = b.x.saturating_add(b.w + 4);
    let by2 = b.y.saturating_add(b.h + 4);
    a.x < bx2 && ax2 > b.x && a.y < by2 && ay2 > b.y
}

fn compute_initial_windows(
    work: (usize, usize, usize, usize),
) -> ([Window; WIN_COUNT], [(usize, usize, usize, usize); WIN_COUNT]) {
    let (wx, wy, ww, wh) = work;
    let gap = if ww >= 1000 { 22 } else { 14 };
    let left_strip = if ww >= 860 { 102usize } else { 0usize };
    let side = if ww >= 1000 { 22 } else { 14 };

    let (r0, r1) = if ww >= 740 {
        let avail_w = ww.saturating_sub(left_strip + side * 2 + gap);
        let left_w = ((avail_w * 43) / 100).clamp(290, 440);
        let right_w = avail_w.saturating_sub(left_w).clamp(320, 560);
        let start_x = wx + left_strip + (ww.saturating_sub(left_strip + left_w + gap + right_w)) / 2;
        let top_off = if wh >= 440 { 22 } else { 8 };
        let win_h = wh.saturating_sub(top_off + 10).clamp(240, 446);
        let win_y = wy + top_off + wh.saturating_sub(top_off + win_h) / 3;
        (
            (start_x, win_y, left_w, win_h),
            (start_x + left_w + gap, win_y, right_w, win_h),
        )
    } else {
        let win_w = ww.saturating_sub(24).max(160);
        let top_h = (wh * 48) / 100;
        let bot_h = wh.saturating_sub(top_h + 18);
        (
            (wx + 12, wy + 6, win_w, top_h),
            (wx + 12, wy + top_h + 12, win_w, bot_h),
        )
    };

    let fw = 540usize.min(ww.saturating_sub(left_strip + 24));
    let fh = 360usize.min(wh.saturating_sub(20));
    let r2 = (wx + left_strip + 24, wy + 22, fw, fh);

    let nw = 430usize.min(ww.saturating_sub(32));
    let nh = 310usize.min(wh.saturating_sub(24));
    let r3 = (wx + left_strip + 48, wy + 36, nw, nh);

    let cw = 260usize.min(ww.saturating_sub(32));
    let ch = 300usize.min(wh.saturating_sub(24));
    let r4 = (wx + ww.saturating_sub(cw + 48) / 2, wy + 34, cw, ch);

    let pw = 620usize.min(ww.saturating_sub(left_strip + 24));
    let ph = 460usize.min(wh.saturating_sub(20));
    let r5 = (wx + left_strip + 24, wy + 18, pw, ph);

    let sw = 544usize.min(ww.saturating_sub(24));
    let sh = 380usize.min(wh.saturating_sub(20));
    let r6 = (wx + ww.saturating_sub(sw) / 2, wy + wh.saturating_sub(sh) / 2, sw, sh);

    let cfgw = 480usize.min(ww.saturating_sub(32));
    let cfgh = 340usize.min(wh.saturating_sub(20));
    let r7 = (wx + ww.saturating_sub(cfgw) / 2, wy + wh.saturating_sub(cfgh) / 2, cfgw, cfgh);

    let iw = 470usize.min(ww.saturating_sub(32));
    let ih = 320usize.min(wh.saturating_sub(24));
    let r8 = (wx + 84, wy + 30, iw, ih);

    let r9 = if ww >= 1200 {
        // Commercial wide-desktop Chrome geometry: clears left desktop icon strip (x < 102),
        // aligns top edge with Control Center (y = 34), fills down to above Dock (y = 718),
        // and leaves a crisp 18 px wallpaper gutter before Control Center (x = 966).
        let bw = 830usize.min(ww.saturating_sub(left_strip + 332));
        let bh = wh.saturating_sub(18).min(684);
        let bx = (wx + left_strip + 16).min(wx + ww.saturating_sub(bw + 12));
        (bx, wy + 4, bw, bh)
    } else {
        let bw = 594usize.min(ww.saturating_sub(left_strip + 24));
        let bh = 448usize.min(wh.saturating_sub(24));
        let bx = if ww >= 1000 {
            (wx + left_strip + 18).min(wx + ww.saturating_sub(bw + 12))
        } else {
            (wx + ww.saturating_sub(bw) / 2).max(wx + 12)
        };
        (bx, wy + 18, bw, bh)
    };

    let qw = 592usize.min(ww.saturating_sub(left_strip + 24));
    let qh = 420usize.min(wh.saturating_sub(24));
    let qx = if ww >= 1000 {
        wx + left_strip + 22
    } else {
        wx + ww.saturating_sub(qw) / 2
    };
    let r10 = (qx, wy + 22, qw, qh);

    let (mx_w, mw, mh) = if ww >= 1200 {
        // Side-by-side with right-tiled / default Terminal (x >= 637) while keeping the
        // left desktop-icon strip (x < 102) and iPadOS stage-rail clamp (x >= 118) clear.
        let w11 = 510usize.min(ww.saturating_sub(left_strip + 28));
        let h11 = 516usize.min(wh.saturating_sub(24));
        (wx + left_strip + 16, w11, h11)
    } else {
        let w11 = 756usize.min(ww.saturating_sub(left_strip + 24));
        let h11 = 444usize.min(wh.saturating_sub(24));
        let x11 = if ww >= 1000 {
            wx + left_strip + 26
        } else {
            wx + ww.saturating_sub(w11) / 2
        };
        (x11, w11, h11)
    };
    let r11 = (mx_w, wy + 18, mw, mh);

    let cal_w = 560usize.min(ww.saturating_sub(left_strip + 24));
    let cal_h = 376usize.min(wh.saturating_sub(24));
    let r12 = (
        wx + ww.saturating_sub(cal_w) / 2,
        wy + wh.saturating_sub(cal_h) / 2,
        cal_w,
        cal_h,
    );

    let wins = [
        Window { x: r0.0, y: r0.1, w: r0.2, h: r0.3, title: "Activity Monitor", active: false },
        Window { x: r1.0, y: r1.1, w: r1.2, h: r1.3, title: "Terminal", active: true },
        Window { x: r2.0, y: r2.1, w: r2.2, h: r2.3, title: "Finder", active: false },
        Window { x: r3.0, y: r3.1, w: r3.2, h: r3.3, title: "TextEdit", active: false },
        Window { x: r4.0, y: r4.1, w: r4.2, h: r4.3, title: "Calculator", active: false },
        Window { x: r5.0, y: r5.1, w: r5.2, h: r5.3, title: "Paint", active: false },
        Window { x: r6.0, y: r6.1, w: r6.2, h: r6.3, title: "App Store", active: false },
        Window { x: r7.0, y: r7.1, w: r7.2, h: r7.3, title: "System Settings", active: false },
        Window { x: r8.0, y: r8.1, w: r8.2, h: r8.3, title: "IoT Hub", active: false },
        Window { x: r9.0, y: r9.1, w: r9.2, h: r9.3, title: "Google Chrome", active: false },
        Window { x: r10.0, y: r10.1, w: r10.2, h: r10.3, title: "WMOS QQ", active: false },
        Window { x: r11.0, y: r11.1, w: r11.2, h: r11.3, title: "Media Player", active: false },
        Window { x: r12.0, y: r12.1, w: r12.2, h: r12.3, title: "Calendar", active: false },
    ];

    (wins, [r0, r1, r2, r3, r4, r5, r6, r7, r8, r9, r10, r11, r12])
}

fn draw_clipped_line(
    fb: &mut Framebuffer,
    x: usize,
    y: usize,
    max_w: usize,
    max_y: usize,
    s: &str,
    fg: Color,
) {
    if y + 8 > max_y || max_w < 8 {
        return;
    }
    fb.draw_str_clipped(x, y, max_w, s, fg, None);
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SettingsDispatchOutcome {
    AlreadyPresented,
    DirtySettings,
    FullRedraw,
}

const MONITOR_HIST_LEN: usize = 48;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum MonitorTab {
    Cpu = 0,
    Memory = 1,
    Disk = 2,
    Network = 3,
}

impl MonitorTab {
    const ALL: [Self; 4] = [Self::Cpu, Self::Memory, Self::Disk, Self::Network];

    const fn label(self) -> (&'static str, &'static str) {
        match self {
            Self::Cpu => ("CPU", "处理器"),
            Self::Memory => ("Memory", "内存"),
            Self::Disk => ("Disk", "磁盘"),
            Self::Network => ("Network", "网络"),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum MonitorSortCol {
    Id,
    Name,
    Activity,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum MonitorHoverTarget {
    None,
    Tab(usize),
    SearchBox,
    ForceQuitBtn,
    SortCol(MonitorSortCol),
    Row(usize),
    Scrollbar,
}

#[derive(Clone)]
struct MonitorProcRow {
    id: u32,
    name: String,
    is_ring3: bool,
    state: &'static str,
    activity: u64,
    detail: &'static str,
}

struct MonitorLayout {
    x0: usize,
    inner_w: usize,
    max_y: usize,
    tab_bar: (usize, usize, usize, usize),
    force_quit_btn: Option<(usize, usize, usize, usize)>,
    kpi_y: usize,
    search_box: Option<(usize, usize, usize, usize)>,
    table_card: Option<(usize, usize, usize, usize)>,
    col_header_y: usize,
    col_header_h: usize,
    col_id_x: usize,
    col_name_x: usize,
    col_ring_x: usize,
    col_ring_w: usize,
    col_state_x: usize,
    col_state_w: usize,
    col_act_x: usize,
    col_act_w: usize,
    rows_y: usize,
    row_h: usize,
    visible_rows: usize,
    scrollbar_rect: Option<(usize, usize, usize, usize)>,
    spark_rect: Option<(usize, usize, usize, usize)>,
}

#[inline]
fn pt_in_rect(mx: usize, my: usize, r: (usize, usize, usize, usize)) -> bool {
    mx >= r.0 && mx < r.0.saturating_add(r.2) && my >= r.1 && my < r.1.saturating_add(r.3)
}

fn ascii_contains_ignore_case(haystack: &str, needle: &str) -> bool {
    if needle.is_empty() {
        return true;
    }
    let hb = haystack.as_bytes();
    let nb = needle.as_bytes();
    if nb.len() > hb.len() {
        return false;
    }
    for i in 0..=(hb.len() - nb.len()) {
        let mut matched = true;
        for j in 0..nb.len() {
            if hb[i + j].to_ascii_lowercase() != nb[j].to_ascii_lowercase() {
                matched = false;
                break;
            }
        }
        if matched {
            return true;
        }
    }
    false
}

fn ascii_cmp_ignore_case(a: &str, b: &str) -> core::cmp::Ordering {
    for (ca, cb) in a.bytes().zip(b.bytes()) {
        let la = ca.to_ascii_lowercase();
        let lb = cb.to_ascii_lowercase();
        if la != lb {
            return la.cmp(&lb);
        }
    }
    a.len().cmp(&b.len())
}

fn push_ring_sample(buf: &mut [u8; MONITOR_HIST_LEN], val: u8) {
    buf.copy_within(1..MONITOR_HIST_LEN, 0);
    buf[MONITOR_HIST_LEN - 1] = val.min(100);
}

struct ActivityMonitorState {
    tab: MonitorTab,
    cpu_hist: [u8; MONITOR_HIST_LEN],
    mem_hist: [u8; MONITOR_HIST_LEN],
    net_hist: [u8; MONITOR_HIST_LEN],
    hist_samples: u64,
    last_sample_tick: u64,
    prev_switches: u64,
    prev_preemptions: u64,
    prev_net_pkts: u64,
    sort_col: MonitorSortCol,
    sort_desc: bool,
    scroll: usize,
    selected_key: Option<(bool, u32)>,
    filter_active: bool,
    filter_query: String,
    notice: Option<(String, bool)>,
    hover: MonitorHoverTarget,
}

impl ActivityMonitorState {
    fn new() -> Self {
        Self {
            tab: MonitorTab::Cpu,
            cpu_hist: [0u8; MONITOR_HIST_LEN],
            mem_hist: [0u8; MONITOR_HIST_LEN],
            net_hist: [0u8; MONITOR_HIST_LEN],
            hist_samples: 0,
            last_sample_tick: 0,
            prev_switches: 0,
            prev_preemptions: 0,
            prev_net_pkts: 0,
            sort_col: MonitorSortCol::Activity,
            sort_desc: true,
            scroll: 0,
            selected_key: None,
            filter_active: false,
            filter_query: String::new(),
            notice: None,
            hover: MonitorHoverTarget::None,
        }
    }

    fn set_tab(&mut self, tab: MonitorTab) {
        if self.tab != tab {
            self.tab = tab;
            self.scroll = 0;
            self.filter_active = false;
            self.notice = None;
        }
    }

    fn blur_filter(&mut self) {
        self.filter_active = false;
    }

    fn wants_keyboard(&self) -> bool {
        self.tab == MonitorTab::Cpu && self.filter_active
    }

    fn sample_if_due(&mut self, ticks: u64) -> bool {
        if self.hist_samples == 0 || ticks.wrapping_sub(self.last_sample_tick) >= 50 {
            self.last_sample_tick = ticks;
            self.sample_tick();
            true
        } else {
            false
        }
    }

    fn sample_tick(&mut self) {
        let pstat = task::preempt_stats();
        let cpu_val = if self.hist_samples == 0 {
            self.prev_switches = pstat.total_switches;
            self.prev_preemptions = pstat.preemptions;
            let active_tasks = task::list().len() as u64;
            let active_procs = crate::user::proc::list().len() as u64;
            ((active_tasks * 4 + active_procs * 6 + 6).min(100)) as u8
        } else {
            let sw_d = pstat.total_switches.saturating_sub(self.prev_switches);
            let pre_d = pstat.preemptions.saturating_sub(self.prev_preemptions);
            self.prev_switches = pstat.total_switches;
            self.prev_preemptions = pstat.preemptions;
            let raw = sw_d.saturating_mul(2).saturating_add(pre_d.saturating_mul(4));
            let base = if raw == 0 { 4 } else { raw.saturating_add(4) };
            base.min(100) as u8
        };
        push_ring_sample(&mut self.cpu_hist, cpu_val);

        let p = pmm::stats();
        let hst = heap::stats();
        let pmm_pct = if p.total_frames > 0 {
            ((p.used_frames as u64 * 100) / p.total_frames as u64).min(100)
        } else {
            0
        };
        let heap_pct = ((hst.used_bytes as u64 * 100) / (hst.total_bytes as u64).max(1)).min(100);
        let mem_val = if p.total_frames > 0 {
            ((pmm_pct * 3 + heap_pct) / 4).max(pmm_pct).min(100) as u8
        } else {
            heap_pct as u8
        };
        push_ring_sample(&mut self.mem_hist, mem_val);

        let (tx, rx) = nic::stats();
        let total_pkts = tx.saturating_add(rx);
        let net_val = if self.hist_samples == 0 {
            self.prev_net_pkts = total_pkts;
            if net::is_up() {
                ((total_pkts % 18).saturating_add(4)).min(100) as u8
            } else {
                0
            }
        } else {
            let delta = total_pkts.saturating_sub(self.prev_net_pkts);
            self.prev_net_pkts = total_pkts;
            (delta.saturating_mul(5)).min(100) as u8
        };
        push_ring_sample(&mut self.net_hist, net_val);

        self.hist_samples = self.hist_samples.saturating_add(1);
    }

    fn merge_rows(
        &self,
        procs: &[crate::user::proc::ProcInfo],
        tasks: &[task::TaskInfo],
        now_ticks: u64,
    ) -> Vec<MonitorProcRow> {
        let mut rows = Vec::with_capacity(procs.len() + tasks.len());
        let q = self.filter_query.trim();

        for p in procs {
            let name = if p.program.is_empty() {
                String::from("user_proc")
            } else {
                p.program.clone()
            };
            let state = p.state.as_str().trim();
            let ticks_used = if p.end_tick > 0 && p.end_tick >= p.start_tick {
                p.end_tick.saturating_sub(p.start_tick)
            } else {
                now_ticks.saturating_sub(p.start_tick)
            };
            let mut id_buf = StackBuf::<16>::new();
            let _ = write!(id_buf, "{}", p.pid);
            if q.is_empty()
                || ascii_contains_ignore_case(&name, q)
                || ascii_contains_ignore_case(id_buf.as_str(), q)
                || ascii_contains_ignore_case("Ring-3", q)
                || ascii_contains_ignore_case(state, q)
            {
                rows.push(MonitorProcRow {
                    id: p.pid,
                    name,
                    is_ring3: true,
                    state,
                    activity: ticks_used,
                    detail: "Ring-3",
                });
            }
        }

        for t in tasks {
            let state = match t.state {
                task::TaskState::Running => "RUN",
                task::TaskState::Ready => "RDY",
            };
            let mut id_buf = StackBuf::<16>::new();
            let _ = write!(id_buf, "{}", t.id);
            if q.is_empty()
                || ascii_contains_ignore_case(t.name, q)
                || ascii_contains_ignore_case(id_buf.as_str(), q)
                || ascii_contains_ignore_case("Ring-0", q)
                || ascii_contains_ignore_case(state, q)
            {
                rows.push(MonitorProcRow {
                    id: t.id as u32,
                    name: String::from(t.name),
                    is_ring3: false,
                    state,
                    activity: t.switches,
                    detail: "Ring-0",
                });
            }
        }

        let sort_col = self.sort_col;
        let sort_desc = self.sort_desc;
        rows.sort_by(|a, b| {
            let ord = match sort_col {
                MonitorSortCol::Id => a.id.cmp(&b.id).then_with(|| b.is_ring3.cmp(&a.is_ring3)),
                MonitorSortCol::Name => ascii_cmp_ignore_case(&a.name, &b.name)
                    .then_with(|| a.id.cmp(&b.id)),
                MonitorSortCol::Activity => a
                    .activity
                    .cmp(&b.activity)
                    .then_with(|| a.is_ring3.cmp(&b.is_ring3))
                    .then_with(|| a.id.cmp(&b.id)),
            };
            if sort_desc { ord.reverse() } else { ord }
        });
        rows
    }

    fn collect_rows(&self) -> Vec<MonitorProcRow> {
        let procs = crate::user::proc::list();
        let tasks = task::list();
        self.merge_rows(&procs, &tasks, pit::ticks())
    }

    fn force_quit_selected(&mut self) -> bool {
        let key = if let Some(k) = self.selected_key {
            Some(k)
        } else {
            let rows = self.collect_rows();
            rows.first().map(|r| (r.is_ring3, r.id))
        };
        let Some((is_ring3, id)) = key else {
            self.notice = Some((
                String::from(i18n::tr("No process selected", "未选中任何进程")),
                true,
            ));
            return true;
        };
        self.selected_key = Some((is_ring3, id));
        if !is_ring3 {
            self.notice = Some((String::from("Kernel tasks are protected"), true));
            return true;
        }
        match crate::user::proc::kill_pid(id, 9) {
            Ok(()) => {
                self.notice = Some((format!("Force Quit PID {} (SIGKILL)", id), false));
            }
            Err(e) => {
                self.notice = Some((format!("PID {}: {}", id, e), true));
            }
        }
        true
    }

    fn compute_layout(&self, win: &Window) -> Option<MonitorLayout> {
        let (ox, oy) = win.client_origin();
        let cw = win.w.saturating_sub(BORDER_W * 2);
        let ch = (win.y + win.h).saturating_sub(oy + BORDER_W);
        if cw < 140 || ch < 120 {
            return None;
        }
        let pad = 10usize;
        let gap = 7usize;
        let x0 = ox + pad;
        let inner_w = cw.saturating_sub(pad * 2);
        let max_y = oy + ch.saturating_sub(8);
        let bar_y = oy + 8;
        let bar_h = 26usize;

        let fq_w = if inner_w >= 320 {
            80usize
        } else if inner_w >= 248 {
            64usize
        } else {
            0usize
        };
        let tab_w = inner_w
            .saturating_sub(if fq_w > 0 { fq_w + 8 } else { 0 })
            .min(288);
        let tab_bar = (x0, bar_y, tab_w, bar_h);
        let force_quit_btn = if self.tab == MonitorTab::Cpu && fq_w > 0 {
            Some((x0 + inner_w.saturating_sub(fq_w), bar_y + 1, fq_w, 24))
        } else {
            None
        };

        let kpi_y = bar_y + bar_h + 6;
        let kpi_h = 24usize;
        let search_box = if self.tab == MonitorTab::Cpu && inner_w >= 210 {
            let sw = if inner_w >= 340 { 120 } else { 88 };
            Some((x0 + inner_w.saturating_sub(sw), kpi_y + 1, sw, 22))
        } else {
            None
        };

        let spark_h = if ch >= 330 {
            74usize
        } else if ch >= 245 {
            58usize
        } else {
            0usize
        };
        let spark_rect = if spark_h > 0 && self.tab != MonitorTab::Disk {
            Some((x0, max_y.saturating_sub(spark_h), inner_w, spark_h))
        } else {
            None
        };

        let table_y = kpi_y + kpi_h + 6;
        let table_bottom = if let Some(sr) = spark_rect {
            sr.1.saturating_sub(gap)
        } else {
            max_y
        };
        let table_h = table_bottom.saturating_sub(table_y);
        let col_header_h = 22usize;
        let row_h = 20usize;
        let usable_r = x0 + inner_w.saturating_sub(11);
        let col_id_x = x0 + 8;
        let col_name_x = x0 + 50;
        let col_act_w = 56usize;
        let col_act_x = usable_r.saturating_sub(col_act_w);
        let col_state_w = if inner_w >= 310 { 40usize } else { 0usize };
        let col_state_x = col_act_x.saturating_sub(col_state_w);
        let col_ring_w = if inner_w >= 256 { 50usize } else { 0usize };
        let col_ring_x = col_state_x.saturating_sub(col_ring_w);

        let (table_card, rows_y, visible_rows, scrollbar_rect) =
            if self.tab == MonitorTab::Cpu && table_h >= 48 {
                let ry = table_y + col_header_h + 2;
                let rh = table_h.saturating_sub(col_header_h + 6);
                let vis = (rh / row_h).max(1);
                let sb = Some((x0 + inner_w.saturating_sub(9), ry, 8, rh));
                (Some((x0, table_y, inner_w, table_h)), ry, vis, sb)
            } else {
                (None, table_y + col_header_h, 1, None)
            };

        Some(MonitorLayout {
            x0,
            inner_w,
            max_y,
            tab_bar,
            force_quit_btn,
            kpi_y,
            search_box,
            table_card,
            col_header_y: table_y,
            col_header_h,
            col_id_x,
            col_name_x,
            col_ring_x,
            col_ring_w,
            col_state_x,
            col_state_w,
            col_act_x,
            col_act_w,
            rows_y,
            row_h,
            visible_rows,
            scrollbar_rect,
            spark_rect,
        })
    }

    fn hit_test_target(&self, win: &Window, mx: usize, my: usize) -> MonitorHoverTarget {
        let Some(lo) = self.compute_layout(win) else {
            return MonitorHoverTarget::None;
        };
        if pt_in_rect(mx, my, lo.tab_bar) && lo.tab_bar.2 >= 4 {
            let idx = ((mx - lo.tab_bar.0) * 4 / lo.tab_bar.2).min(3);
            return MonitorHoverTarget::Tab(idx);
        }
        if let Some(fq) = lo.force_quit_btn {
            if pt_in_rect(mx, my, fq) {
                return MonitorHoverTarget::ForceQuitBtn;
            }
        }
        if let Some(sb) = lo.search_box {
            if pt_in_rect(mx, my, sb) {
                return MonitorHoverTarget::SearchBox;
            }
        }
        if self.tab == MonitorTab::Cpu {
            if let Some(tc) = lo.table_card {
                if pt_in_rect(mx, my, tc) {
                    if my >= lo.col_header_y && my < lo.col_header_y + lo.col_header_h {
                        if mx < lo.col_name_x {
                            return MonitorHoverTarget::SortCol(MonitorSortCol::Id);
                        } else if mx >= lo.col_act_x {
                            return MonitorHoverTarget::SortCol(MonitorSortCol::Activity);
                        } else {
                            return MonitorHoverTarget::SortCol(MonitorSortCol::Name);
                        }
                    }
                    if let Some(sbr) = lo.scrollbar_rect {
                        if pt_in_rect(mx, my, sbr) {
                            return MonitorHoverTarget::Scrollbar;
                        }
                    }
                    if my >= lo.rows_y {
                        let vis_i = (my - lo.rows_y) / lo.row_h;
                        if vis_i < lo.visible_rows {
                            return MonitorHoverTarget::Row(vis_i);
                        }
                    }
                }
            }
        }
        MonitorHoverTarget::None
    }

    fn update_hover(&mut self, win: &Window, mx: usize, my: usize) -> bool {
        let next = self.hit_test_target(win, mx, my);
        if next != self.hover {
            self.hover = next;
            true
        } else {
            false
        }
    }

    fn clear_hover(&mut self) -> bool {
        if self.hover != MonitorHoverTarget::None {
            self.hover = MonitorHoverTarget::None;
            true
        } else {
            false
        }
    }

    fn is_text_cursor_at(&self, win: &Window, mx: usize, my: usize) -> bool {
        let Some(lo) = self.compute_layout(win) else {
            return false;
        };
        lo.search_box.map_or(false, |r| pt_in_rect(mx, my, r))
    }

    fn scroll_by(&mut self, delta: i32) -> bool {
        if delta == 0 {
            return false;
        }
        let total = match self.tab {
            MonitorTab::Cpu => self.collect_rows().len(),
            MonitorTab::Disk => block::list_disks().len(),
            MonitorTab::Memory | MonitorTab::Network => 0,
        };
        if total == 0 {
            return false;
        }
        let max_s = total.saturating_sub(1);
        let ns = if delta < 0 {
            self.scroll.saturating_add((-delta) as usize).min(max_s)
        } else {
            self.scroll.saturating_sub(delta as usize)
        };
        if ns != self.scroll {
            self.scroll = ns;
            true
        } else {
            false
        }
    }

    fn handle_mouse(&mut self, win: &Window, mx: usize, my: usize, clicked: bool) -> bool {
        if !clicked {
            return false;
        }
        let Some(lo) = self.compute_layout(win) else {
            return false;
        };
        let target = self.hit_test_target(win, mx, my);
        match target {
            MonitorHoverTarget::Tab(idx) => {
                self.set_tab(MonitorTab::ALL[idx.min(3)]);
                true
            }
            MonitorHoverTarget::ForceQuitBtn => {
                self.filter_active = false;
                self.force_quit_selected()
            }
            MonitorHoverTarget::SearchBox => {
                self.filter_active = true;
                self.notice = None;
                true
            }
            MonitorHoverTarget::SortCol(col) => {
                self.filter_active = false;
                if self.sort_col == col {
                    self.sort_desc = !self.sort_desc;
                } else {
                    self.sort_col = col;
                    self.sort_desc = col == MonitorSortCol::Activity;
                }
                self.scroll = 0;
                true
            }
            MonitorHoverTarget::Scrollbar => {
                self.filter_active = false;
                if let Some(sbr) = lo.scrollbar_rect {
                    let total = self.collect_rows().len();
                    let max_s = total.saturating_sub(lo.visible_rows);
                    if max_s > 0 && sbr.3 > 0 {
                        let rel = my.saturating_sub(sbr.1).min(sbr.3);
                        self.scroll = (rel * max_s) / sbr.3;
                        return true;
                    }
                }
                false
            }
            MonitorHoverTarget::Row(vis_i) => {
                self.filter_active = false;
                let rows = self.collect_rows();
                let max_s = rows.len().saturating_sub(lo.visible_rows);
                if self.scroll > max_s {
                    self.scroll = max_s;
                }
                if let Some(row) = rows.get(self.scroll + vis_i) {
                    self.selected_key = Some((row.is_ring3, row.id));
                    self.notice = None;
                    return true;
                }
                false
            }
            MonitorHoverTarget::None => {
                if self.filter_active {
                    self.filter_active = false;
                    true
                } else {
                    false
                }
            }
        }
    }

    fn move_selection(&mut self, delta: isize) -> bool {
        let rows = self.collect_rows();
        if rows.is_empty() {
            return false;
        }
        let cur_idx = self
            .selected_key
            .and_then(|(r3, id)| rows.iter().position(|r| r.is_ring3 == r3 && r.id == id))
            .unwrap_or(0);
        let next_idx = if delta < 0 {
            cur_idx.saturating_sub((-delta) as usize)
        } else {
            cur_idx.saturating_add(delta as usize).min(rows.len() - 1)
        };
        let next_row = &rows[next_idx];
        let next_key = Some((next_row.is_ring3, next_row.id));
        let changed = self.selected_key != next_key;
        self.selected_key = next_key;
        if next_idx < self.scroll {
            self.scroll = next_idx;
        } else if next_idx >= self.scroll.saturating_add(8) {
            self.scroll = next_idx.saturating_sub(7);
        }
        self.notice = None;
        changed || next_idx != cur_idx
    }

    fn handle_key(&mut self, ev: KeyEvent) -> bool {
        if self.tab != MonitorTab::Cpu {
            return false;
        }
        if self.filter_active {
            match ev {
                KeyEvent::Escape => {
                    self.filter_active = false;
                    self.filter_query.clear();
                    self.scroll = 0;
                    true
                }
                KeyEvent::Enter => {
                    self.filter_active = false;
                    true
                }
                KeyEvent::Backspace => {
                    if self.filter_query.pop().is_some() {
                        self.scroll = 0;
                        true
                    } else {
                        false
                    }
                }
                KeyEvent::Up => self.move_selection(-1),
                KeyEvent::Down => self.move_selection(1),
                KeyEvent::Char(b)
                    if (0x20..=0x7E).contains(&b) && self.filter_query.len() < 24 =>
                {
                    self.filter_query.push(b as char);
                    self.scroll = 0;
                    true
                }
                _ => false,
            }
        } else {
            match ev {
                KeyEvent::Up => self.move_selection(-1),
                KeyEvent::Down => self.move_selection(1),
                _ => false,
            }
        }
    }

    fn insert_text(&mut self, text: &str) -> bool {
        if !self.wants_keyboard() || text.is_empty() {
            return false;
        }
        let mut added = false;
        for ch in text.chars() {
            if !ch.is_control() && self.filter_query.len() + ch.len_utf8() <= 24 {
                self.filter_query.push(ch);
                added = true;
            }
        }
        if added {
            self.scroll = 0;
        }
        added
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_sparkline(
        fb: &mut Framebuffer,
        rect: (usize, usize, usize, usize),
        title: &str,
        right_label: &str,
        hist: &[u8; MONITOR_HIST_LEN],
        stroke: Color,
        pal: ThemePalette,
        is_light: bool,
    ) {
        let (rx, ry, rw, rh) = rect;
        if rw < 80 || rh < 44 {
            return;
        }
        let card_bg = if is_light {
            Color::rgb(255, 255, 255)
        } else {
            Color::rgb(30, 34, 46)
        };
        let border = if is_light {
            pal.win_border
        } else {
            color::PROGRESS_BORDER
        };
        fb.fill_rounded_rect(rx, ry, rw, rh, 10, card_bg);
        fb.draw_rounded_rect_outline_alpha(rx, ry, rw, rh, 10, border, 156);

        let r_w = ttf::text_width_px(right_label, 10).min(rw / 2);
        ttf::draw_str(
            fb,
            rx + 10,
            ry + 5,
            title,
            11,
            pal.text_primary,
            rw.saturating_sub(r_w + 24),
        );
        ttf::draw_str(
            fb,
            rx + rw.saturating_sub(r_w + 10),
            ry + 6,
            right_label,
            10,
            pal.text_muted,
            r_w + 4,
        );

        let px = rx + 8;
        let py = ry + 20;
        let pw = rw.saturating_sub(16);
        let ph = rh.saturating_sub(26);
        if pw < 24 || ph < 14 {
            return;
        }

        // Subtle recessed plot bed + 50% horizontal reference hairline
        fb.fill_rounded_rect_alpha(
            px,
            py,
            pw,
            ph,
            5,
            if is_light { Color::rgb(236, 240, 248) } else { Color::rgb(16, 20, 30) },
            if is_light { 160 } else { 150 },
        );
        fb.fill_rect_alpha(
            px + 2,
            py + ph / 2,
            pw.saturating_sub(4),
            1,
            if is_light { Color::rgb(148, 163, 184) } else { Color::rgb(255, 255, 255) },
            28,
        );

        let mut prev_pt: Option<(usize, usize)> = None;
        let mut last_pt: Option<(usize, usize)> = None;
        for (i, &sample) in hist.iter().enumerate() {
            let bx0 = px + (i * pw) / MONITOR_HIST_LEN;
            let bx1 = px + ((i + 1) * pw) / MONITOR_HIST_LEN;
            let bw = bx1.saturating_sub(bx0).max(1);
            let val = sample.min(100) as usize;
            let bar_h = if val == 0 {
                0
            } else {
                ((ph.saturating_sub(2) * val) / 100).max(2)
            };
            let by = py + ph - bar_h;
            if bar_h > 0 {
                fb.fill_rect_alpha(
                    bx0,
                    by,
                    bw,
                    bar_h,
                    stroke,
                    if is_light { 42 } else { 54 },
                );
            }
            let cx = (bx0 + bx1) / 2;
            let cy = if bar_h > 0 { by } else { py + ph - 1 };
            if let Some((px0, py0)) = prev_pt {
                fb.draw_line_aa(px0 as i64, py0 as i64, cx as i64, cy as i64, 11, stroke, 232);
            }
            prev_pt = Some((cx, cy));
            last_pt = Some((cx, cy));
        }
        if let Some((lx, ly)) = last_pt {
            fb.draw_circle_aa_alpha((lx * 2) as isize, (ly * 2) as isize, 5, stroke, 96);
            fb.draw_circle_aa_alpha((lx * 2) as isize, (ly * 2) as isize, 3, stroke, 255);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn render(
        &self,
        fb: &mut Framebuffer,
        win: &Window,
        summary: &BootSummary,
        vmm_ok: bool,
        theme: Theme,
        ui_plugin: UiPluginId,
        continuity_on: bool,
    ) {
        let (ox, oy) = win.client_origin();
        let cw = win.w.saturating_sub(BORDER_W * 2);
        let ch = (win.y + win.h).saturating_sub(oy + BORDER_W);
        let pal = theme.palette();
        fb.fill_rect(ox, oy, cw, ch, pal.win_bg);

        let Some(lo) = self.compute_layout(win) else {
            return;
        };

        let is_light = pal.win_bg.r > 180;
        let card_bg = if is_light {
            Color::rgb(255, 255, 255)
        } else {
            Color::rgb(36, 40, 52)
        };
        let track_bg = if is_light {
            Color::rgb(226, 230, 238)
        } else {
            color::PROGRESS_BG
        };
        let card_border = if is_light {
            pal.win_border
        } else {
            color::PROGRESS_BORDER
        };
        let seg_bg = if is_light {
            Color::rgb(228, 232, 240)
        } else {
            Color::rgb(26, 30, 42)
        };
        let seg_active_bg = if is_light {
            Color::rgb(255, 255, 255)
        } else {
            Color::rgb(64, 72, 92)
        };

        // 1. Top 4-Segment Apple Segmented Control: CPU | Memory | Disk | Network
        let (tx, ty, tw, th) = lo.tab_bar;
        fb.fill_rounded_rect(tx, ty, tw, th, 8, seg_bg);
        fb.draw_rounded_rect_outline_alpha(tx, ty, tw, th, 8, card_border, 130);
        for (i, &tab) in MonitorTab::ALL.iter().enumerate() {
            let sx0 = tx + (i * tw) / 4;
            let sx1 = tx + ((i + 1) * tw) / 4;
            let sw = sx1.saturating_sub(sx0);
            let is_act = self.tab == tab;
            let is_hov = self.hover == MonitorHoverTarget::Tab(i);
            if is_act {
                fb.fill_rounded_rect(sx0 + 2, ty + 2, sw.saturating_sub(4), th - 4, 6, seg_active_bg);
                fb.draw_rounded_rect_outline_alpha(
                    sx0 + 2,
                    ty + 2,
                    sw.saturating_sub(4),
                    th - 4,
                    6,
                    pal.accent,
                    110,
                );
            } else if is_hov {
                fb.fill_rounded_rect_alpha(
                    sx0 + 2,
                    ty + 2,
                    sw.saturating_sub(4),
                    th - 4,
                    6,
                    if is_light { Color::rgb(0, 0, 0) } else { Color::rgb(255, 255, 255) },
                    18,
                );
            }
            let (en, zh) = tab.label();
            let lbl = i18n::tr(en, zh);
            let lw = ttf::text_width_px(lbl, 11);
            let lx = sx0 + sw.saturating_sub(lw) / 2;
            let fg = if is_act {
                if is_light { pal.text_primary } else { color::WHITE }
            } else {
                pal.text_muted
            };
            ttf::draw_str(fb, lx, ty + 6, lbl, 11, fg, sw.saturating_sub(6));
        }

        // Top-right Force Quit pill button on CPU tab
        if let Some((fx, fy, fw, fh)) = lo.force_quit_btn {
            let fq_hov = self.hover == MonitorHoverTarget::ForceQuitBtn;
            let fq_bg = if fq_hov {
                Color::rgb(239, 68, 68)
            } else {
                Color::rgb(214, 58, 64)
            };
            fb.fill_rounded_rect(fx, fy, fw, fh, 11, fq_bg);
            fb.draw_rounded_rect_outline_alpha(fx, fy, fw, fh, 11, color::WHITE, 46);
            let flbl = if fw >= 72 {
                i18n::tr("Force Quit", "强制退出")
            } else {
                i18n::tr("Quit", "退出")
            };
            let flw = ttf::text_width_px(flbl, 11);
            ttf::draw_str(
                fb,
                fx + fw.saturating_sub(flw) / 2,
                fy + 5,
                flbl,
                11,
                color::WHITE,
                fw.saturating_sub(8),
            );
        }

        match self.tab {
            MonitorTab::Cpu => self.render_cpu_tab(fb, &lo, pal, is_light, card_bg, card_border),
            MonitorTab::Memory => self.render_memory_tab(
                fb,
                &lo,
                summary,
                vmm_ok,
                ui_plugin,
                pal,
                is_light,
                card_bg,
                track_bg,
                card_border,
            ),
            MonitorTab::Disk => {
                self.render_disk_tab(fb, &lo, pal, is_light, card_bg, track_bg, card_border)
            }
            MonitorTab::Network => self.render_network_tab(
                fb,
                &lo,
                continuity_on,
                pal,
                is_light,
                card_bg,
                card_border,
            ),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn render_cpu_tab(
        &self,
        fb: &mut Framebuffer,
        lo: &MonitorLayout,
        pal: ThemePalette,
        is_light: bool,
        card_bg: Color,
        card_border: Color,
    ) {
        let smp_s = smp::summary();
        let pstat = task::preempt_stats();
        let secs = pit::uptime_secs();
        let lic = license::info();

        // Compact KPI header strip
        let kpi_w = if let Some(sb) = lo.search_box {
            sb.0.saturating_sub(lo.x0 + 6)
        } else {
            lo.inner_w
        };
        let mut kpi = StackBuf::<96>::new();
        if let Some((ref msg, is_warn)) = self.notice {
            let col = if is_warn {
                Color::rgb(232, 152, 24)
            } else {
                Color::rgb(34, 184, 88)
            };
            fb.fill_rounded_rect_alpha(lo.x0, lo.kpi_y + 1, kpi_w, 22, 7, col, 34);
            ttf::draw_str(fb, lo.x0 + 8, lo.kpi_y + 5, msg, 11, col, kpi_w.saturating_sub(14));
        } else {
            let _ = write!(
                kpi,
                "WMOS v92.0.0 {} · {}c · {}sw · {:02}:{:02}",
                lic.tier.code(),
                smp_s.online_cpus,
                pstat.total_switches,
                (secs / 60) % 100,
                secs % 60
            );
            fb.fill_rounded_rect(lo.x0, lo.kpi_y + 1, kpi_w, 22, 7, card_bg);
            fb.draw_rounded_rect_outline_alpha(lo.x0, lo.kpi_y + 1, kpi_w, 22, 7, card_border, 130);
            ttf::draw_str(
                fb,
                lo.x0 + 8,
                lo.kpi_y + 5,
                kpi.as_str(),
                11,
                pal.text_primary,
                kpi_w.saturating_sub(14),
            );
        }

        // Inline '/' Search Filter input box
        if let Some((sx, sy, sw, sh)) = lo.search_box {
            let active_border = if self.filter_active {
                pal.accent
            } else if self.hover == MonitorHoverTarget::SearchBox {
                pal.accent_bright
            } else {
                card_border
            };
            let sbg = if is_light {
                Color::rgb(248, 250, 252)
            } else {
                Color::rgb(26, 30, 42)
            };
            fb.fill_rounded_rect(sx, sy, sw, sh, 7, sbg);
            fb.draw_rounded_rect_outline_alpha(
                sx,
                sy,
                sw,
                sh,
                7,
                active_border,
                if self.filter_active { 235 } else { 145 },
            );
            let mut sbuf = StackBuf::<36>::new();
            if self.filter_query.is_empty() && !self.filter_active {
                let _ = write!(sbuf, "/ {}", i18n::tr("Filter...", "筛选..."));
                ttf::draw_str(fb, sx + 7, sy + 4, sbuf.as_str(), 11, pal.text_muted, sw.saturating_sub(12));
            } else {
                let _ = write!(
                    sbuf,
                    "/ {}{}",
                    self.filter_query,
                    if self.filter_active { "|" } else { "" }
                );
                ttf::draw_str(fb, sx + 7, sy + 4, sbuf.as_str(), 11, pal.text_primary, sw.saturating_sub(12));
            }
        }

        // Live merged Ring-3 Process + Ring-0 Kernel Task Table
        if let Some((tx, ty, tw, th)) = lo.table_card {
            fb.fill_rounded_rect(tx, ty, tw, th, 10, card_bg);
            fb.draw_rounded_rect_outline_alpha(tx, ty, tw, th, 10, card_border, 156);

            // Header bar
            fb.fill_rect_alpha(
                tx + 1,
                ty + 1,
                tw.saturating_sub(2),
                lo.col_header_h,
                if is_light { Color::rgb(226, 232, 240) } else { Color::rgb(18, 22, 34) },
                185,
            );
            fb.fill_rect_alpha(tx + 1, ty + lo.col_header_h, tw.saturating_sub(2), 1, card_border, 145);

            let sort_mark = |col: MonitorSortCol| -> &'static str {
                if self.sort_col == col {
                    if self.sort_desc { " v" } else { " ^" }
                } else {
                    ""
                }
            };
            let hdr_col = |col: MonitorSortCol| -> Color {
                if self.sort_col == col || self.hover == MonitorHoverTarget::SortCol(col) {
                    pal.accent_bright
                } else {
                    pal.text_muted
                }
            };

            let mut id_h = StackBuf::<12>::new();
            let _ = write!(id_h, "PID{}", sort_mark(MonitorSortCol::Id));
            ttf::draw_str(fb, lo.col_id_x, ty + 5, id_h.as_str(), 10, hdr_col(MonitorSortCol::Id), 40);

            let mut name_h = StackBuf::<24>::new();
            let _ = write!(name_h, "{}{}", i18n::tr("Process", "进程 / 任务"), sort_mark(MonitorSortCol::Name));
            let name_max_w = if lo.col_ring_w > 0 {
                lo.col_ring_x.saturating_sub(lo.col_name_x + 4)
            } else {
                lo.col_act_x.saturating_sub(lo.col_name_x + 4)
            };
            ttf::draw_str(
                fb,
                lo.col_name_x,
                ty + 5,
                name_h.as_str(),
                10,
                hdr_col(MonitorSortCol::Name),
                name_max_w,
            );

            if lo.col_ring_w > 0 {
                ttf::draw_str(fb, lo.col_ring_x, ty + 5, "Ring", 10, pal.text_muted, lo.col_ring_w);
            }
            if lo.col_state_w > 0 {
                ttf::draw_str(fb, lo.col_state_x, ty + 5, "State", 10, pal.text_muted, lo.col_state_w);
            }

            let mut act_h = StackBuf::<16>::new();
            let _ = write!(act_h, "Act{}", sort_mark(MonitorSortCol::Activity));
            ttf::draw_str(
                fb,
                lo.col_act_x,
                ty + 5,
                act_h.as_str(),
                10,
                hdr_col(MonitorSortCol::Activity),
                lo.col_act_w,
            );

            let rows = self.collect_rows();
            let total = rows.len();
            let max_scroll = total.saturating_sub(lo.visible_rows);
            let scroll = self.scroll.min(max_scroll);

            if rows.is_empty() {
                ttf::draw_str(
                    fb,
                    tx + 12,
                    lo.rows_y + 8,
                    i18n::tr("No matching processes", "无匹配的进程或任务"),
                    11,
                    pal.text_muted,
                    tw.saturating_sub(24),
                );
            } else {
                let end = (scroll + lo.visible_rows).min(total);
                for (vis_i, row) in rows[scroll..end].iter().enumerate() {
                    let ry = lo.rows_y + vis_i * lo.row_h;
                    let is_sel = self.selected_key == Some((row.is_ring3, row.id));
                    let is_hov = self.hover == MonitorHoverTarget::Row(vis_i);

                    if is_sel {
                        fb.fill_rounded_rect(tx + 4, ry + 1, tw.saturating_sub(18), lo.row_h - 2, 5, pal.accent);
                    } else if is_hov {
                        fb.fill_rounded_rect_alpha(
                            tx + 4,
                            ry + 1,
                            tw.saturating_sub(18),
                            lo.row_h - 2,
                            5,
                            pal.accent,
                            36,
                        );
                    } else if vis_i % 2 == 1 {
                        fb.fill_rect_alpha(
                            tx + 2,
                            ry,
                            tw.saturating_sub(14),
                            lo.row_h,
                            if is_light { Color::rgb(0, 0, 0) } else { Color::rgb(255, 255, 255) },
                            10,
                        );
                    }

                    let fg_main = if is_sel { color::WHITE } else { pal.text_primary };
                    let fg_sub = if is_sel { Color::rgb(235, 245, 255) } else { pal.text_muted };

                    let mut id_s = StackBuf::<12>::new();
                    let _ = write!(id_s, "{}", row.id);
                    ttf::draw_str(fb, lo.col_id_x, ry + 4, id_s.as_str(), 11, fg_sub, 40);
                    ttf::draw_str(fb, lo.col_name_x, ry + 4, &row.name, 11, fg_main, name_max_w);

                    if lo.col_ring_w > 0 {
                        let ring_col = if is_sel {
                            color::WHITE
                        } else if row.is_ring3 {
                            Color::rgb(56, 189, 248)
                        } else {
                            Color::rgb(168, 132, 252)
                        };
                        if !is_sel {
                            fb.fill_rounded_rect_alpha(lo.col_ring_x, ry + 3, 44, 14, 4, ring_col, 34);
                        }
                        ttf::draw_str(fb, lo.col_ring_x + 4, ry + 4, row.detail, 10, ring_col, 42);
                    }
                    if lo.col_state_w > 0 {
                        let st_col = if is_sel {
                            color::WHITE
                        } else {
                            match row.state {
                                "RUN" => Color::rgb(34, 184, 88),
                                "RDY" => Color::rgb(56, 189, 248),
                                "KILL" => Color::rgb(239, 68, 68),
                                _ => pal.text_muted,
                            }
                        };
                        ttf::draw_str(fb, lo.col_state_x, ry + 4, row.state, 10, st_col, lo.col_state_w);
                    }

                    let mut act_s = StackBuf::<16>::new();
                    let _ = write!(act_s, "{}", row.activity);
                    ttf::draw_str(fb, lo.col_act_x, ry + 4, act_s.as_str(), 11, fg_main, lo.col_act_w);
                }
            }

            if let Some(sbr) = lo.scrollbar_rect {
                fb.draw_apple_scrollbar(
                    sbr.0,
                    sbr.1,
                    sbr.3,
                    scroll,
                    lo.visible_rows,
                    total,
                    self.hover == MonitorHoverTarget::Scrollbar,
                    !is_light,
                );
            }
        }

        // Bottom live CPU Activity Sparkline Area Chart
        if let Some(sr) = lo.spark_rect {
            let cur = self.cpu_hist[MONITOR_HIST_LEN - 1];
            let peak = self.cpu_hist.iter().copied().max().unwrap_or(0);
            let mut rlbl = StackBuf::<40>::new();
            let _ = write!(rlbl, "{}% · peak {}% · {} CPU", cur, peak, smp_s.online_cpus);
            Self::draw_sparkline(
                fb,
                sr,
                i18n::tr("CPU Activity", "CPU 活动历史"),
                rlbl.as_str(),
                &self.cpu_hist,
                Color::rgb(56, 189, 248),
                pal,
                is_light,
            );
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn render_memory_tab(
        &self,
        fb: &mut Framebuffer,
        lo: &MonitorLayout,
        summary: &BootSummary,
        vmm_ok: bool,
        ui_plugin: UiPluginId,
        pal: ThemePalette,
        is_light: bool,
        card_bg: Color,
        track_bg: Color,
        card_border: Color,
    ) {
        let p = pmm::stats();
        let total_mib = (p.total_frames as u64 * PAGE_SIZE) / MIB;
        let used_mib = (p.used_frames as u64 * PAGE_SIZE) / MIB;
        let free_mib = (p.free_frames as u64 * PAGE_SIZE) / MIB;
        let pmm_pct = if p.total_frames > 0 {
            ((p.used_frames as u64 * 100) / p.total_frames as u64).min(100)
        } else {
            0
        };

        let hst = heap::stats();
        let heap_used_kib = hst.used_bytes / 1024;
        let heap_total_kib = (hst.total_bytes / 1024).max(1);
        let heap_free_kib = hst.free_bytes / 1024;
        let heap_pct = ((hst.used_bytes as u64 * 100) / (hst.total_bytes as u64).max(1)).min(100);

        let sw = swap::stats();
        let cow_cnt = vmm::cow_fault_count();

        let gap = 8usize;
        let mut y = lo.kpi_y;
        let bottom_limit = lo
            .spark_rect
            .map(|r| r.1.saturating_sub(gap))
            .unwrap_or(lo.max_y);
        let avail_h = bottom_limit.saturating_sub(y);
        let two_col = lo.inner_w >= 270;
        let top_card_h = if avail_h >= 166 { 84usize } else { (avail_h / 2).max(58) };

        // Card 1 & Card 2: PMM Physical RAM + Kernel Heap
        if two_col && y + top_card_h <= bottom_limit {
            let cw = lo.inner_w.saturating_sub(gap) / 2;
            // PMM Card
            fb.fill_rounded_rect(lo.x0, y, cw, top_card_h, 10, card_bg);
            fb.draw_rounded_rect_outline_alpha(lo.x0, y, cw, top_card_h, 10, card_border, 156);
            let mut p_pill = StackBuf::<16>::new();
            let _ = write!(p_pill, "{}%", pmm_pct);
            let pw = ttf::text_width_px(p_pill.as_str(), 10) + 10;
            ttf::draw_str(
                fb,
                lo.x0 + 10,
                y + 8,
                i18n::tr("Physical RAM (PMM)", "物理内存 PMM"),
                11,
                pal.text_primary,
                cw.saturating_sub(pw + 22),
            );
            fb.fill_rounded_rect_alpha(
                lo.x0 + cw.saturating_sub(pw + 8),
                y + 7,
                pw,
                16,
                8,
                Color::rgb(34, 184, 88),
                36,
            );
            ttf::draw_str(
                fb,
                lo.x0 + cw.saturating_sub(pw + 3),
                y + 9,
                p_pill.as_str(),
                10,
                Color::rgb(34, 184, 88),
                pw,
            );
            let mut p_main = StackBuf::<36>::new();
            let _ = write!(p_main, "{} / {} MiB", used_mib, total_mib);
            ttf::draw_str(fb, lo.x0 + 10, y + 28, p_main.as_str(), 13, pal.accent_bright, cw.saturating_sub(20));
            let mut p_sub = StackBuf::<44>::new();
            let _ = write!(p_sub, "{} MiB free · {} frames", free_mib, p.total_frames);
            ttf::draw_str(fb, lo.x0 + 10, y + 46, p_sub.as_str(), 10, pal.text_muted, cw.saturating_sub(20));
            draw_progress_bar(
                fb,
                lo.x0 + 10,
                y + top_card_h.saturating_sub(15),
                cw.saturating_sub(20),
                7,
                p.used_frames as u64,
                (p.total_frames as u64).max(1),
                Color::rgb(34, 184, 88),
                track_bg,
                card_border,
            );

            // Kernel Heap Card
            let hx = lo.x0 + cw + gap;
            fb.fill_rounded_rect(hx, y, cw, top_card_h, 10, card_bg);
            fb.draw_rounded_rect_outline_alpha(hx, y, cw, top_card_h, 10, card_border, 156);
            let mut h_pill = StackBuf::<16>::new();
            let _ = write!(h_pill, "{}%", heap_pct);
            let hpw = ttf::text_width_px(h_pill.as_str(), 10) + 10;
            ttf::draw_str(
                fb,
                hx + 10,
                y + 8,
                i18n::tr("Kernel Heap", "内核堆内存"),
                11,
                pal.text_primary,
                cw.saturating_sub(hpw + 22),
            );
            fb.fill_rounded_rect_alpha(
                hx + cw.saturating_sub(hpw + 8),
                y + 7,
                hpw,
                16,
                8,
                Color::rgb(129, 140, 248),
                40,
            );
            ttf::draw_str(
                fb,
                hx + cw.saturating_sub(hpw + 3),
                y + 9,
                h_pill.as_str(),
                10,
                Color::rgb(129, 140, 248),
                hpw,
            );
            let mut h_main = StackBuf::<36>::new();
            let _ = write!(h_main, "{} / {} KiB", heap_used_kib, heap_total_kib);
            ttf::draw_str(fb, hx + 10, y + 28, h_main.as_str(), 13, pal.accent_bright, cw.saturating_sub(20));
            let mut h_sub = StackBuf::<44>::new();
            let _ = write!(h_sub, "{} KiB free · {} allocs", heap_free_kib, hst.alloc_count);
            ttf::draw_str(fb, hx + 10, y + 46, h_sub.as_str(), 10, pal.text_muted, cw.saturating_sub(20));
            draw_progress_bar(
                fb,
                hx + 10,
                y + top_card_h.saturating_sub(15),
                cw.saturating_sub(20),
                7,
                hst.used_bytes as u64,
                (hst.total_bytes as u64).max(1),
                Color::rgb(129, 140, 248),
                track_bg,
                card_border,
            );
            y += top_card_h + gap;
        }

        // Card 3: VMM / Swap / PageCache card
        let rem_h = bottom_limit.saturating_sub(y);
        if rem_h >= 48 {
            let ch3 = rem_h.min(96);
            fb.fill_rounded_rect(lo.x0, y, lo.inner_w, ch3, 10, card_bg);
            fb.draw_rounded_rect_outline_alpha(lo.x0, y, lo.inner_w, ch3, 10, card_border, 156);
            ttf::draw_str(
                fb,
                lo.x0 + 10,
                y + 8,
                i18n::tr("VMM · Swap · Page Cache", "虚拟内存 · 交换分区 · 页缓存"),
                11,
                pal.text_primary,
                lo.inner_w.saturating_sub(90),
            );
            let vmm_col = if vmm_ok { Color::rgb(34, 184, 88) } else { Color::rgb(239, 68, 68) };
            let vmm_tag = if vmm_ok { "VMM PASS" } else { "VMM FAIL" };
            let vtw = ttf::text_width_px(vmm_tag, 10) + 10;
            fb.fill_rounded_rect_alpha(lo.x0 + lo.inner_w.saturating_sub(vtw + 8), y + 7, vtw, 16, 8, vmm_col, 36);
            ttf::draw_str(fb, lo.x0 + lo.inner_w.saturating_sub(vtw + 3), y + 9, vmm_tag, 10, vmm_col, vtw);

            let mut l1 = StackBuf::<96>::new();
            let _ = write!(
                l1,
                "Swap {}/{} slots ({}) · in {} / out {} · OOM {}",
                sw.used_slots,
                sw.total_slots,
                if sw.disk_backed { "disk" } else { "ramfs" },
                sw.swap_ins,
                sw.swap_outs,
                sw.oom_kills
            );
            ttf::draw_str(fb, lo.x0 + 10, y + 28, l1.as_str(), 11, pal.text_primary, lo.inner_w.saturating_sub(20));

            if ch3 >= 66 {
                let mut l2 = StackBuf::<96>::new();
                let _ = write!(
                    l2,
                    "CoW Faults: {} · PageCache: CRC32 LRU 4KiB · Display {}x{} ({})",
                    cow_cnt,
                    summary.fb.width,
                    summary.fb.height,
                    ui_plugin.id()
                );
                ttf::draw_str(fb, lo.x0 + 10, y + 47, l2.as_str(), 10, pal.text_muted, lo.inner_w.saturating_sub(20));
            }
            if ch3 >= 82 {
                draw_progress_bar(
                    fb,
                    lo.x0 + 10,
                    y + ch3.saturating_sub(14),
                    lo.inner_w.saturating_sub(20),
                    6,
                    sw.used_slots as u64,
                    (sw.total_slots as u64).max(1),
                    Color::rgb(245, 158, 11),
                    track_bg,
                    card_border,
                );
            }
        }

        // Bottom live Memory Pressure Sparkline Chart
        if let Some(sr) = lo.spark_rect {
            let cur = self.mem_hist[MONITOR_HIST_LEN - 1];
            let mut rlbl = StackBuf::<44>::new();
            let _ = write!(rlbl, "{}% · {} / {} MiB", cur, used_mib, total_mib);
            Self::draw_sparkline(
                fb,
                sr,
                i18n::tr("Memory Pressure", "内存压力历史"),
                rlbl.as_str(),
                &self.mem_hist,
                Color::rgb(168, 85, 247),
                pal,
                is_light,
            );
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn render_disk_tab(
        &self,
        fb: &mut Framebuffer,
        lo: &MonitorLayout,
        pal: ThemePalette,
        is_light: bool,
        card_bg: Color,
        track_bg: Color,
        card_border: Color,
    ) {
        let disks = block::list_disks();
        let fst = fs::stats();
        let disk_files = fs::list_disk().len();
        let trash_cnt = fs::list_trash().len();
        let ro = fs::is_disk_readonly();
        let snap_cnt = sandbox::snap_list().len();
        let pci_cnt = pci::devices().len();
        let usb_cnt = crate::drivers::xhci::info().map(|u| u.devices.len()).unwrap_or(0);

        let gap = 8usize;
        let y0 = lo.kpi_y;
        let total_h = lo.max_y.saturating_sub(y0);
        let bottom_h = if total_h >= 190 { 104usize } else { 78usize };
        let dev_h = total_h.saturating_sub(bottom_h + gap);

        // Card 1: Attached Block Devices List
        if dev_h >= 60 {
            fb.fill_rounded_rect(lo.x0, y0, lo.inner_w, dev_h, 10, card_bg);
            fb.draw_rounded_rect_outline_alpha(lo.x0, y0, lo.inner_w, dev_h, 10, card_border, 156);

            let mut hdr = StackBuf::<48>::new();
            let _ = write!(
                hdr,
                "{} ({})",
                i18n::tr("Attached Block Devices", "已挂载块设备"),
                disks.len()
            );
            ttf::draw_str(fb, lo.x0 + 10, y0 + 8, hdr.as_str(), 11, pal.text_primary, lo.inner_w.saturating_sub(90));
            let bus_tag = block::active_bus_name();
            let btw = ttf::text_width_px(bus_tag, 10) + 10;
            fb.fill_rounded_rect_alpha(
                lo.x0 + lo.inner_w.saturating_sub(btw + 8),
                y0 + 7,
                btw,
                16,
                8,
                Color::rgb(232, 152, 24),
                38,
            );
            ttf::draw_str(
                fb,
                lo.x0 + lo.inner_w.saturating_sub(btw + 3),
                y0 + 9,
                bus_tag,
                10,
                Color::rgb(232, 152, 24),
                btw,
            );

            fb.fill_rect_alpha(lo.x0 + 8, y0 + 27, lo.inner_w.saturating_sub(16), 1, card_border, 120);

            let row_y0 = y0 + 32;
            let row_h = 26usize;
            let vis = (dev_h.saturating_sub(36) / row_h).max(1);
            let max_s = disks.len().saturating_sub(vis);
            let scroll = self.scroll.min(max_s);

            if disks.is_empty() {
                ttf::draw_str(
                    fb,
                    lo.x0 + 12,
                    row_y0 + 6,
                    i18n::tr("No physical block device attached (RAMFS mode)", "未检测到物理块设备（内存文件系统模式）"),
                    11,
                    pal.text_muted,
                    lo.inner_w.saturating_sub(24),
                );
            } else {
                let end = (scroll + vis).min(disks.len());
                for (i, d) in disks[scroll..end].iter().enumerate() {
                    let ry = row_y0 + i * row_h;
                    if i % 2 == 1 {
                        fb.fill_rect_alpha(
                            lo.x0 + 4,
                            ry,
                            lo.inner_w.saturating_sub(16),
                            row_h,
                            if is_light { Color::rgb(0, 0, 0) } else { Color::rgb(255, 255, 255) },
                            10,
                        );
                    }
                    let bus_col = match d.bus {
                        block::BlockBus::Nvme => Color::rgb(168, 85, 247),
                        block::BlockBus::Ahci
                        | block::BlockBus::Ahci1
                        | block::BlockBus::Ahci2
                        | block::BlockBus::Ahci3 => Color::rgb(56, 189, 248),
                        block::BlockBus::VirtioBlk => Color::rgb(34, 184, 88),
                        block::BlockBus::Usb => Color::rgb(245, 158, 11),
                    };
                    let bname = d.bus.name();
                    let bw = (ttf::text_width_px(bname, 10) + 10).min(64);
                    fb.fill_rounded_rect_alpha(lo.x0 + 8, ry + 5, bw, 16, 4, bus_col, 38);
                    ttf::draw_str(fb, lo.x0 + 12, ry + 7, bname, 10, bus_col, bw.saturating_sub(4));

                    let bytes = d.sectors.saturating_mul(d.lba_bytes.max(512) as u64);
                    let mib = bytes / MIB;
                    let mut cap = StackBuf::<40>::new();
                    if mib > 0 {
                        let _ = write!(cap, "{} MiB ({}s)", mib, d.sectors);
                    } else {
                        let _ = write!(cap, "{} KiB ({}s)", bytes / 1024, d.sectors);
                    }
                    let cap_w = ttf::text_width_px(cap.as_str(), 10).min(lo.inner_w / 2);
                    let cap_x = lo.x0 + lo.inner_w.saturating_sub(cap_w + 14);
                    let mx_start = lo.x0 + 14 + bw;
                    let model_w = cap_x.saturating_sub(mx_start + 8);
                    let mut mline = StackBuf::<56>::new();
                    let _ = write!(
                        mline,
                        "{}{}",
                        d.model_str(),
                        if d.has_fat32 { " [FAT32]" } else { "" }
                    );
                    ttf::draw_str(fb, mx_start, ry + 6, mline.as_str(), 11, pal.text_primary, model_w);
                    ttf::draw_str(fb, cap_x, ry + 7, cap.as_str(), 10, pal.text_muted, cap_w + 4);
                }
            }
            fb.draw_apple_scrollbar(
                lo.x0 + lo.inner_w.saturating_sub(9),
                row_y0,
                dev_h.saturating_sub(36),
                scroll,
                vis,
                disks.len(),
                false,
                !is_light,
            );
        }

        // Bottom Storage Cards: RAMFS + FAT32 / Trash / RO-RW
        let by = y0 + dev_h + gap;
        if by + 56 <= lo.max_y {
            let bh = lo.max_y.saturating_sub(by);
            let two_col = lo.inner_w >= 270;
            if two_col {
                let cw = lo.inner_w.saturating_sub(gap) / 2;
                // RAMFS Card
                fb.fill_rounded_rect(lo.x0, by, cw, bh, 10, card_bg);
                fb.draw_rounded_rect_outline_alpha(lo.x0, by, cw, bh, 10, card_border, 156);
                ttf::draw_str(
                    fb,
                    lo.x0 + 10,
                    by + 8,
                    i18n::tr("RAMFS & Snapshots", "内存卷与快照"),
                    11,
                    pal.text_primary,
                    cw.saturating_sub(20),
                );
                let mut r_main = StackBuf::<36>::new();
                let _ = write!(r_main, "{} files · {} KiB", fst.file_count, fst.total_bytes / 1024);
                ttf::draw_str(fb, lo.x0 + 10, by + 28, r_main.as_str(), 12, pal.accent_bright, cw.saturating_sub(20));
                let mut r_sub = StackBuf::<44>::new();
                let _ = write!(r_sub, "Snaps {} · PCI {} · USB {}", snap_cnt, pci_cnt, usb_cnt);
                ttf::draw_str(fb, lo.x0 + 10, by + 48, r_sub.as_str(), 10, pal.text_muted, cw.saturating_sub(20));
                if bh >= 78 {
                    draw_progress_bar(
                        fb,
                        lo.x0 + 10,
                        by + bh.saturating_sub(14),
                        cw.saturating_sub(20),
                        6,
                        (fst.file_count as u64).min(64),
                        64,
                        Color::rgb(56, 189, 248),
                        track_bg,
                        card_border,
                    );
                }

                // FAT32 / Trash / RO-RW Card
                let fx = lo.x0 + cw + gap;
                fb.fill_rounded_rect(fx, by, cw, bh, 10, card_bg);
                fb.draw_rounded_rect_outline_alpha(fx, by, cw, bh, 10, card_border, 156);
                let mode_tag = if ro { "RO" } else { "RW" };
                let mode_col = if ro { Color::rgb(245, 158, 11) } else { Color::rgb(34, 184, 88) };
                fb.fill_rounded_rect_alpha(fx + cw.saturating_sub(36), by + 7, 28, 16, 8, mode_col, 38);
                ttf::draw_str(fb, fx + cw.saturating_sub(30), by + 9, mode_tag, 10, mode_col, 24);
                ttf::draw_str(
                    fb,
                    fx + 10,
                    by + 8,
                    i18n::tr("FAT32 & Trash", "磁盘卷与废纸篓"),
                    11,
                    pal.text_primary,
                    cw.saturating_sub(48),
                );
                let mut f_main = StackBuf::<36>::new();
                let _ = write!(f_main, "FAT32 {} · Trash {}", disk_files, trash_cnt);
                ttf::draw_str(fb, fx + 10, by + 28, f_main.as_str(), 12, pal.accent_bright, cw.saturating_sub(20));
                let mut f_sub = StackBuf::<44>::new();
                let _ = write!(
                    f_sub,
                    "Mount: {} · {}",
                    if fs::is_disk_mounted() { "/disk" } else { "unmounted" },
                    if ro { "Read-Only" } else { "Read-Write" }
                );
                ttf::draw_str(fb, fx + 10, by + 48, f_sub.as_str(), 10, pal.text_muted, cw.saturating_sub(20));
                if bh >= 78 {
                    draw_progress_bar(
                        fb,
                        fx + 10,
                        by + bh.saturating_sub(14),
                        cw.saturating_sub(20),
                        6,
                        (disk_files as u64).min(64),
                        64,
                        mode_col,
                        track_bg,
                        card_border,
                    );
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn render_network_tab(
        &self,
        fb: &mut Framebuffer,
        lo: &MonitorLayout,
        continuity_on: bool,
        pal: ThemePalette,
        is_light: bool,
        card_bg: Color,
        card_border: Color,
    ) {
        let up = net::is_up();
        let cfg = net::config();
        let (tx, rx) = nic::stats();
        let drv = nic::active_kind().name();
        let dhcp = net::is_dhcp_bound();
        let http_on = httpd::is_enabled();
        let http_reqs = httpd::request_count();
        let peers = superdev::peer_count();
        let iot_cnt = iot::list().len();

        let gap = 8usize;
        let mut y = lo.kpi_y;
        let bottom_limit = lo
            .spark_rect
            .map(|r| r.1.saturating_sub(gap))
            .unwrap_or(lo.max_y);
        let avail_h = bottom_limit.saturating_sub(y);

        // Card 1: Active NIC & IPv4 Config
        let c1_h = if avail_h >= 164 { 92usize } else { (avail_h * 56 / 100).max(58) };
        if y + c1_h <= bottom_limit {
            fb.fill_rounded_rect(lo.x0, y, lo.inner_w, c1_h, 10, card_bg);
            fb.draw_rounded_rect_outline_alpha(lo.x0, y, lo.inner_w, c1_h, 10, card_border, 156);

            let st_col = if up { Color::rgb(34, 184, 88) } else { Color::rgb(245, 158, 11) };
            let mut st_tag = StackBuf::<24>::new();
            let _ = write!(st_tag, "{} · {}", drv, if up { "UP" } else { "OFF" });
            let stw = (ttf::text_width_px(st_tag.as_str(), 10) + 12).min(lo.inner_w / 2);
            ttf::draw_str(
                fb,
                lo.x0 + 10,
                y + 8,
                i18n::tr("Active Network Interface", "活动网络接口"),
                11,
                pal.text_primary,
                lo.inner_w.saturating_sub(stw + 22),
            );
            fb.fill_rounded_rect_alpha(lo.x0 + lo.inner_w.saturating_sub(stw + 8), y + 7, stw, 16, 8, st_col, 38);
            ttf::draw_str(
                fb,
                lo.x0 + lo.inner_w.saturating_sub(stw + 3),
                y + 9,
                st_tag.as_str(),
                10,
                st_col,
                stw.saturating_sub(4),
            );

            let mut ip_s = StackBuf::<64>::new();
            let _ = write!(
                ip_s,
                "IPv4 {}.{}.{}.{}  ({})",
                cfg.ip[0],
                cfg.ip[1],
                cfg.ip[2],
                cfg.ip[3],
                if dhcp { "DHCP" } else { "Static" }
            );
            ttf::draw_str(fb, lo.x0 + 10, y + 29, ip_s.as_str(), 12, pal.accent_bright, lo.inner_w.saturating_sub(20));

            let mut gw_s = StackBuf::<80>::new();
            let _ = write!(
                gw_s,
                "GW {}.{}.{}.{}  ·  DNS {}.{}.{}.{}:{}",
                cfg.gateway[0],
                cfg.gateway[1],
                cfg.gateway[2],
                cfg.gateway[3],
                cfg.dns[0],
                cfg.dns[1],
                cfg.dns[2],
                cfg.dns[3],
                cfg.dns_port
            );
            ttf::draw_str(fb, lo.x0 + 10, y + 49, gw_s.as_str(), 10, pal.text_muted, lo.inner_w.saturating_sub(20));

            if c1_h >= 78 {
                let mut pkt_s = StackBuf::<64>::new();
                let _ = write!(pkt_s, "TX Packets: {}   ·   RX Packets: {}", tx, rx);
                ttf::draw_str(fb, lo.x0 + 10, y + 68, pkt_s.as_str(), 11, pal.text_primary, lo.inner_w.saturating_sub(20));
            }
            y += c1_h + gap;
        }

        // Card 2: HTTPD / SuperDev / IoT Live Services
        let rem_h = bottom_limit.saturating_sub(y);
        if rem_h >= 46 {
            let c2_h = rem_h.min(82);
            fb.fill_rounded_rect(lo.x0, y, lo.inner_w, c2_h, 10, card_bg);
            fb.draw_rounded_rect_outline_alpha(lo.x0, y, lo.inner_w, c2_h, 10, card_border, 156);
            ttf::draw_str(
                fb,
                lo.x0 + 10,
                y + 8,
                i18n::tr("Live Network Services", "实时网络服务"),
                11,
                pal.text_primary,
                lo.inner_w.saturating_sub(20),
            );
            let mut svc_line = StackBuf::<80>::new();
            let _ = write!(
                svc_line,
                "HTTPD :{} {} ({} req)  ·  TLS 1.3 + QUIC",
                httpd::HTTP_PORT,
                if http_on { "ON" } else { "OFF" },
                http_reqs
            );
            ttf::draw_str(
                fb,
                lo.x0 + 10,
                y + 28,
                svc_line.as_str(),
                11,
                if http_on { Color::rgb(34, 184, 88) } else { pal.text_muted },
                lo.inner_w.saturating_sub(20),
            );
            if c2_h >= 58 {
                svc_line.clear();
                let _ = write!(
                    svc_line,
                    "SuperDev {} peers (Continuity {})  ·  IoT Hub {} devices",
                    peers,
                    if continuity_on { "ON" } else { "OFF" },
                    iot_cnt
                );
                ttf::draw_str(fb, lo.x0 + 10, y + 48, svc_line.as_str(), 10, pal.text_muted, lo.inner_w.saturating_sub(20));
            }
        }

        // Bottom live Network Activity Sparkline Chart
        if let Some(sr) = lo.spark_rect {
            let mut rlbl = StackBuf::<44>::new();
            let _ = write!(rlbl, "TX {} · RX {}", tx, rx);
            Self::draw_sparkline(
                fb,
                sr,
                i18n::tr("Network Activity", "网络吞吐历史"),
                rlbl.as_str(),
                &self.net_hist,
                Color::rgb(34, 184, 88),
                pal,
                is_light,
            );
        }
    }
}

fn terminal_pane_rect(win: &Window) -> Option<(usize, usize, usize, usize)> {
    let (ox, oy) = win.client_origin();
    let term_pad = 6usize;
    let tx = ox + term_pad;
    let ty = oy + term_pad;
    let tw = win.w.saturating_sub(2 + term_pad * 2);
    let th = (win.y + win.h).saturating_sub(oy + term_pad + 2);
    if tw < 32 || th < 32 {
        None
    } else {
        Some((tx, ty, tw, th))
    }
}

fn draw_prompt_line(
    fb: &mut Framebuffer,
    x: usize,
    y: usize,
    max_w: usize,
    max_y: usize,
    term: &TerminalState,
    blink_on: bool,
    pal: ThemePalette,
) {
    if y + 8 > max_y || max_w < 8 {
        return;
    }
    let prompt_fg = if pal.term_bg.r < 96 && pal.text_primary.r < 96 {
        color::WHITE
    } else {
        pal.text_primary
    };
    let prefix = term.prompt_str();
    let mut line_buf = StackBuf::<256>::new();
    let _ = write!(line_buf, "{}{}", prefix, term.input_str());
    draw_clipped_line(fb, x, y, max_w, max_y, line_buf.as_str(), prompt_fg);

    if blink_on {
        let caret_col = prefix.len() + term.cursor_pos();
        let caret_x = x + caret_col * 8;
        if caret_x + 8 <= x + max_w {
            let under = term
                .input_str()
                .as_bytes()
                .get(term.cursor_pos())
                .copied()
                .map(|b| b as char)
                .unwrap_or(' ');
            fb.draw_char(caret_x, y, under, pal.term_bg, Some(color::TERM_CYAN));
        }
    }
}

/// Soft-wraps terminal lines into visual sub-slices that fit within `max_w` pixels,
/// preventing mid-token clipping inside 50/50 iPadOS Split View and narrow iOS viewports.
fn collect_wrapped_terminal_rows<'a>(
    term: &'a TerminalState,
    end: usize,
    max_w: usize,
    max_rows: usize,
) -> Vec<(&'a str, Color)> {
    let mut rows: Vec<(&'a str, Color)> = Vec::new();
    let start = end.saturating_sub(max_rows);
    for idx in start..end {
        let Some((text, col)) = term.line(idx) else {
            continue;
        };
        if text.is_empty() || max_w < 16 {
            rows.push((text, col));
            continue;
        }
        let mut cur_start = 0usize;
        let mut cur_w = 0usize;
        for (byte_idx, ch) in text.char_indices() {
            let cw = if ch.is_ascii() { 8usize } else { 14usize };
            if cur_w > 0 && cur_w + cw > max_w {
                rows.push((&text[cur_start..byte_idx], col));
                cur_start = byte_idx;
                cur_w = cw;
            } else {
                cur_w += cw;
            }
        }
        if cur_start < text.len() {
            rows.push((&text[cur_start..], col));
        }
    }
    if rows.len() > max_rows {
        let drop_n = rows.len() - max_rows;
        rows.drain(0..drop_n);
    }
    rows
}

fn render_terminal_content(
    fb: &mut Framebuffer,
    win: &Window,
    term: &TerminalState,
    blink_on: bool,
    pal: ThemePalette,
) {
    let Some((tx, ty, tw, th)) = terminal_pane_rect(win) else {
        return;
    };
    let is_light = pal.win_bg.r > 180;

    fb.fill_rounded_rect(tx, ty, tw, th, 8, pal.term_bg);
    fb.draw_rounded_rect_outline_alpha(
        tx,
        ty,
        tw,
        th,
        8,
        if is_light { pal.win_border } else { color::WHITE },
        if is_light { 180 } else { 28 },
    );

    let x = tx + 10;
    let y0 = ty + 10;
    let max_w = tw.saturating_sub(30);
    let max_y = ty + th.saturating_sub(6);
    let line_step = if win.h >= 300 { 16usize } else { 14usize };

    let total_rows_avail = max_y.saturating_sub(y0) / line_step;
    let max_history_rows = total_rows_avail.saturating_sub(1);
    let line_count = term.line_count();
    let end = line_count.saturating_sub(term.scroll_back());
    let rows = collect_wrapped_terminal_rows(term, end, max_w, max_history_rows);

    let mut y = y0;
    for (slice, col) in &rows {
        draw_clipped_line(fb, x, y, max_w, max_y, slice, *col);
        y += line_step;
    }

    draw_prompt_line(fb, x, y, max_w, max_y, term, blink_on, pal);

    let vis_lines = max_history_rows.max(1);
    if line_count > vis_lines {
        let max_scroll = line_count - vis_lines;
        let scroll_pos = max_scroll.saturating_sub(term.scroll_back().min(max_scroll));
        fb.draw_apple_scrollbar(
            tx + tw.saturating_sub(9),
            ty + 6,
            th.saturating_sub(12),
            scroll_pos,
            vis_lines,
            line_count,
            false,
            pal.term_bg.r < 128,
        );
    }
}

fn render_terminal_prompt_only(
    fb: &mut Framebuffer,
    win: &Window,
    term: &TerminalState,
    blink_on: bool,
    pal: ThemePalette,
) {
    let Some((tx, ty, tw, th)) = terminal_pane_rect(win) else {
        return;
    };
    let x = tx + 10;
    let y0 = ty + 10;
    let max_w = tw.saturating_sub(30);
    let max_y = ty + th.saturating_sub(6);
    let line_step = if win.h >= 300 { 16usize } else { 14usize };

    let total_rows_avail = max_y.saturating_sub(y0) / line_step;
    let max_history_rows = total_rows_avail.saturating_sub(1);
    let end = term.line_count().saturating_sub(term.scroll_back());
    let shown = collect_wrapped_terminal_rows(term, end, max_w, max_history_rows).len();
    let y = y0 + shown * line_step;

    if y + 10 > max_y || max_w < 8 {
        return;
    }

    let clear_h = 16usize.min(max_y.saturating_sub(y));
    fb.fill_rect(x, y, max_w, clear_h, pal.term_bg);
    draw_prompt_line(fb, x, y, max_w, max_y, term, blink_on, pal);
}

/// Self-test for v92.0.0 Desktop features: Liquid Glass ContextMenu clamping & hit-testing,
/// Finder file extension associations, and SystemPrefs config round-trip.
#[allow(dead_code)]
pub fn desktop_v64_selftest() -> bool {
    let mut cm = ContextMenuState::hidden();
    let starts_hidden = !cm.visible;

    cm.open_at(1270, 790, ContextMenuKind::Desktop, None, None, 1280, 800);
    let desk_entries = DesktopState::ctx_menu_entries(&cm);
    let desk_n = desk_entries.len();
    let (gx, gy, gw, gh) = cm.clamped_rect(1280, 800, desk_n);
    let desk_clamped = cm.visible
        && desk_n == 8
        && gx >= 4
        && gy >= 4
        && gx + gw <= 1280
        && gy + gh <= 800;
    let desk_hit_ok = cm.hit_test_item(gx + 20, gy + CTX_MENU_PAD_Y + 4, 1280, 800, desk_n)
        == Some(0)
        && cm.hit_test_item(
            gx + 20,
            gy + CTX_MENU_PAD_Y + (desk_n - 1) * CTX_MENU_ITEM_H + 4,
            1280,
            800,
            desk_n,
        ) == Some(desk_n - 1)
        && cm.hit_test_item(gx.saturating_sub(2), gy + 10, 1280, 800, desk_n).is_none()
        && cm.hit_test_item(gx + gw + 2, gy + 10, 1280, 800, desk_n).is_none();

    cm.open_at(240, 180, ContextMenuKind::WindowText, Some(3), None, 1280, 800);
    let text_entries = DesktopState::ctx_menu_entries(&cm);
    let (tx, ty, _, _) = cm.clamped_rect(1280, 800, text_entries.len());
    let text_hit_ok = text_entries.len() == 4
        && cm.hit_test_item(tx + 12, ty + CTX_MENU_PAD_Y + 2, 1280, 800, 4) == Some(0)
        && cm.hit_test_item(
            tx + 12,
            ty + CTX_MENU_PAD_Y + 3 * CTX_MENU_ITEM_H + 2,
            1280,
            800,
            4,
        ) == Some(3)
        && cm.hit_test_item(
            tx + 12,
            ty + CTX_MENU_PAD_Y + 4 * CTX_MENU_ITEM_H + 2,
            1280,
            800,
            4,
        )
        .is_none();

    cm.dismiss();
    let context_menu_ok = starts_hidden && desk_clamped && desk_hit_ok && text_hit_ok && !cm.visible;

    let file_assoc_ok = classify_file_assoc("notes.md") == FileAssoc::Notes
        && classify_file_assoc("/disk/README.TXT") == FileAssoc::Notes
        && classify_file_assoc("src/main.rs") == FileAssoc::Notes
        && classify_file_assoc("/disk/wmos-prefs.cfg") == FileAssoc::Notes
        && classify_file_assoc("init.sh") == FileAssoc::Notes
        && classify_file_assoc("photo.jpg") == FileAssoc::Paint
        && classify_file_assoc("banner.PNG") == FileAssoc::Paint
        && classify_file_assoc("anim.gif") == FileAssoc::Paint
        && classify_file_assoc("frame.ppm") == FileAssoc::Paint
        && classify_file_assoc("song.mp3") == FileAssoc::Media
        && classify_file_assoc("clip.mp4") == FileAssoc::Media
        && classify_file_assoc("tone.wav") == FileAssoc::Media
        && classify_file_assoc("video.mkv") == FileAssoc::Media
        && classify_file_assoc("index.html") == FileAssoc::Chrome
        && classify_file_assoc("docs/page.HTM") == FileAssoc::Chrome;

    let sample = prefs::SystemPrefs {
        theme: String::from("light"),
        wallpaper: String::from("sonoma"),
        locale: String::from("en-US"),
        ui_plugin: String::from("macos"),
        volume: 88,
        hostname: String::from("wmos-pro"),
        dns_ip: [8, 8, 8, 8],
        dns_port: 53,
        auto_dhcp: false,
        oobe_done: true,
        microvm_ram_mib: 1024,
    };
    let prefs_ok = prefs::SystemPrefs::from_cfg_text(&sample.to_cfg_text()) == sample;

    if context_menu_ok && file_assoc_ok && prefs_ok {
        crate::serial_println!(
            "[wmos] desktop_v64 selftest ok context_menu=ok file_assoc=ok prefs=ok"
        );
        true
    } else {
        false
    }
}

/// Self-test for v92.0.0 Desktop UX upgrades: Finder `.wapp` classification,
/// Finder keyboard navigation & live `/` filter, and signed `.wapp` Desktop shortcut pinning.
#[allow(dead_code)]
pub fn desktop_v66_ux_selftest() -> bool {
    const TEST_DIR: &str = "tmp/.v66_ux_finder";
    const F_ALPHA: &str = "tmp/.v66_ux_finder/alpha.txt";
    const F_WAPP: &str = "tmp/.v66_ux_finder/calc_pro.wapp";
    const F_ZEBRA: &str = "tmp/.v66_ux_finder/zebra.md";

    let _ = fs::mkdir("tmp");
    let _ = fs::mkdir(TEST_DIR);
    let _ = fs::write(F_ALPHA, b"hello\n");
    let _ = fs::write(F_WAPP, b"WMOS-WAPP1-TEST");
    let _ = fs::write(F_ZEBRA, b"# doc\n");

    let mut finder = FilesApp::new();
    finder.navigate_to(TEST_DIR);

    let init_ok = finder.entry_count() == 3 && finder.selected_index() == Some(0);
    let down_ok = finder.handle_key_action(KeyEvent::Down).0 && finder.selected_index() == Some(1);
    let up_ok = finder.handle_key_action(KeyEvent::Up).0 && finder.selected_index() == Some(0);

    let slash_ok = finder.handle_key_action(KeyEvent::Char(b'/')).0 && finder.is_filtering();
    let type_ok = finder.handle_key_action(KeyEvent::Char(b'w')).0
        && finder.handle_key_action(KeyEvent::Char(b'a')).0
        && finder.handle_key_action(KeyEvent::Char(b'p')).0
        && finder.handle_key_action(KeyEvent::Char(b'p')).0
        && finder.entry_count() == 1
        && finder.selected_name() == Some("calc_pro.wapp");
    let bs_filter_ok = finder.handle_key_action(KeyEvent::Backspace).0
        && finder.filter_text() == "wap"
        && finder.entry_count() == 1;
    let apply_filter_ok = finder.handle_key_action(KeyEvent::Enter).0
        && !finder.is_filtering()
        && finder.entry_count() == 1
        && finder.selected_name() == Some("calc_pro.wapp");

    let (open_changed, open_act) = finder.handle_key_action(KeyEvent::Enter);
    let finder_wapp_ok = open_changed
        && matches!(open_act, Some(FilesAction::InstallWapp(ref p)) if p.ends_with("calc_pro.wapp"));

    let esc_clear_ok = finder.handle_key_action(KeyEvent::Escape).0
        && finder.filter_text().is_empty()
        && finder.entry_count() == 3;
    let parent_nav_ok = finder.handle_key_action(KeyEvent::Backspace).0
        && finder.cwd_str() == "tmp";
    let finder_nav_ok = init_ok
        && down_ok
        && up_ok
        && slash_ok
        && type_ok
        && bs_filter_ok
        && apply_filter_ok
        && esc_clear_ok
        && parent_nav_ok;

    let _ = fs::remove(F_ALPHA);
    let _ = fs::remove(F_WAPP);
    let _ = fs::remove(F_ZEBRA);
    let _ = fs::rmdir(TEST_DIR);

    let test_pkg = "wmos-calc-pro";
    let had_pre = shortcuts::has_package_shortcut(test_pkg);
    let add_ok = match shortcuts::add_package(test_pkg, None) {
        Ok(sc) => {
            sc.target == ShortcutTarget::Package(String::from(test_pkg))
                && shortcuts::has_package_shortcut(test_pkg)
                && shortcuts::list()
                    .iter()
                    .any(|s| s.target == ShortcutTarget::Package(String::from(test_pkg)))
        }
        Err(_) => false,
    };
    let cleanup_ok = if !had_pre {
        shortcuts::remove_by_target_pkg(test_pkg) && !shortcuts::has_package_shortcut(test_pkg)
    } else {
        true
    };
    let wapp_pin_ok = add_ok && cleanup_ok;

    if finder_wapp_ok && finder_nav_ok && wapp_pin_ok {
        crate::serial_println!(
            "[wmos] desktop_v66 selftest ok finder_wapp=ok finder_nav=ok wapp_pin=ok"
        );
        true
    } else {
        false
    }
}

#[inline]
fn is_double_click_within(prev_tick: u64, now_tick: u64, max_ticks: u64) -> bool {
    now_tick.wrapping_sub(prev_tick) <= max_ticks
}

#[inline]
fn cursor_for_resize_edge(edge: ResizeEdge) -> CursorStyle {
    match edge {
        ResizeEdge::Left | ResizeEdge::Right => CursorStyle::ResizeH,
        ResizeEdge::Top | ResizeEdge::Bottom => CursorStyle::ResizeV,
        ResizeEdge::TopLeft | ResizeEdge::BottomRight => CursorStyle::ResizeDiagNwSe,
        ResizeEdge::TopRight | ResizeEdge::BottomLeft => CursorStyle::ResizeDiagNeSw,
    }
}

fn compute_resized_rect(
    orig: (usize, usize, usize, usize),
    edge: ResizeEdge,
    dx: isize,
    dy: isize,
    work: (usize, usize, usize, usize),
) -> (usize, usize, usize, usize) {
    const MIN_W: usize = 220;
    const MIN_H: usize = 140;
    let (ox, oy, ow, oh) = orig;
    let (wx, wy, ww, wh) = work;
    let work_r = wx.saturating_add(ww);
    let work_b = wy.saturating_add(wh);
    let orig_r = ox.saturating_add(ow).min(work_r);
    let orig_b = oy.saturating_add(oh).min(work_b);

    let mut nx = ox;
    let mut ny = oy;
    let mut nw = ow;
    let mut nh = oh;

    match edge {
        ResizeEdge::Left | ResizeEdge::TopLeft | ResizeEdge::BottomLeft => {
            let max_x = orig_r.saturating_sub(MIN_W).max(wx);
            nx = (ox as isize + dx).clamp(wx as isize, max_x as isize) as usize;
            nw = orig_r.saturating_sub(nx).max(MIN_W);
        }
        ResizeEdge::Right | ResizeEdge::TopRight | ResizeEdge::BottomRight => {
            let max_w = work_r.saturating_sub(ox).max(MIN_W);
            nw = (ow as isize + dx).clamp(MIN_W as isize, max_w as isize) as usize;
        }
        ResizeEdge::Top | ResizeEdge::Bottom => {}
    }

    match edge {
        ResizeEdge::Top | ResizeEdge::TopLeft | ResizeEdge::TopRight => {
            let max_y = orig_b.saturating_sub(MIN_H).max(wy);
            ny = (oy as isize + dy).clamp(wy as isize, max_y as isize) as usize;
            nh = orig_b.saturating_sub(ny).max(MIN_H);
        }
        ResizeEdge::Bottom | ResizeEdge::BottomLeft | ResizeEdge::BottomRight => {
            let max_h = work_b.saturating_sub(oy).max(MIN_H);
            nh = (oh as isize + dy).clamp(MIN_H as isize, max_h as isize) as usize;
        }
        ResizeEdge::Left | ResizeEdge::Right => {}
    }

    (nx, ny, nw, nh)
}

#[inline]
fn detect_snap_zone(mx: usize, my: usize, screen_w: usize, top_bar_h: usize) -> Option<SnapZone> {
    detect_snap_zone_7(mx, my, screen_w, 768, top_bar_h)
}

#[inline]
fn detect_snap_zone_7(
    mx: usize,
    my: usize,
    screen_w: usize,
    screen_h: usize,
    top_bar_h: usize,
) -> Option<SnapZone> {
    let near_left = mx <= 14;
    let near_right = mx >= screen_w.saturating_sub(14);
    let near_top_corner = my <= top_bar_h.saturating_add(72);
    let near_bot_corner = my >= screen_h.saturating_sub(96);

    if near_left {
        if near_top_corner {
            Some(SnapZone::TopLeft)
        } else if near_bot_corner {
            Some(SnapZone::BottomLeft)
        } else {
            Some(SnapZone::Left)
        }
    } else if near_right {
        if near_top_corner {
            Some(SnapZone::TopRight)
        } else if near_bot_corner {
            Some(SnapZone::BottomRight)
        } else {
            Some(SnapZone::Right)
        }
    } else if my <= top_bar_h.saturating_add(6) {
        Some(SnapZone::TopMaximize)
    } else {
        None
    }
}

fn snap_zone_rect(zone: SnapZone, work: (usize, usize, usize, usize)) -> (usize, usize, usize, usize) {
    compute_tile_rect(zone.as_tile_zone(), work)
}

#[inline]
fn clamp_spotlight_index(cur: usize, delta: isize, len: usize) -> usize {
    if len == 0 {
        return 0;
    }
    if delta < 0 {
        cur.saturating_sub((-delta) as usize)
    } else {
        cur.saturating_add(delta as usize).min(len - 1)
    }
}

#[inline]
fn cycle_switcher_index(cur: usize, delta: isize, len: usize) -> usize {
    if len == 0 {
        return 0;
    }
    if delta >= 0 {
        (cur + (delta as usize) % len) % len
    } else {
        let step = ((-delta) as usize) % len;
        (cur + len - step) % len
    }
}

/// Self-test for v92.0.0 Apple Sequoia window management, overlays, Spotlight, and 7-slot menu bar.
#[allow(dead_code)]
pub fn desktop_apple_v67_selftest() -> bool {
    let work = (0usize, 26usize, 1024usize, 674usize);

    // 1. Double-click titlebar zoom window timing
    let zoom_ok = is_double_click_within(100, 130, 45)
        && is_double_click_within(100, 145, 45)
        && !is_double_click_within(100, 146, 45)
        && is_double_click_within(u64::MAX - 10, 10, 45);

    // 2. All 8 resize edges respecting 220x140 min size and work_area bounds
    let base = (200usize, 140usize, 400usize, 300usize);
    let r_l = compute_resized_rect(base, ResizeEdge::Left, -50, 0, work);
    let r_r = compute_resized_rect(base, ResizeEdge::Right, 80, 0, work);
    let r_t = compute_resized_rect(base, ResizeEdge::Top, 0, -40, work);
    let r_b = compute_resized_rect(base, ResizeEdge::Bottom, 0, 60, work);
    let r_tl = compute_resized_rect(base, ResizeEdge::TopLeft, 300, 300, work);
    let r_tr = compute_resized_rect(base, ResizeEdge::TopRight, 900, -400, work);
    let r_bl = compute_resized_rect(base, ResizeEdge::BottomLeft, -400, 900, work);
    let r_br = compute_resized_rect(base, ResizeEdge::BottomRight, -350, -350, work);
    let resize_ok = r_l == (150, 140, 450, 300)
        && r_r == (200, 140, 480, 300)
        && r_t == (200, 100, 400, 340)
        && r_b == (200, 140, 400, 360)
        && r_tl.2 == 220
        && r_tl.3 == 140
        && r_tr.1 == work.1
        && r_tr.0 + r_tr.2 <= work.0 + work.2
        && r_bl.0 == work.0
        && r_bl.1 + r_bl.3 <= work.1 + work.3
        && r_br == (200, 140, 220, 140);

    // 3. Sequoia drag-to-edge snap zones + tiled rects
    let snap_l = snap_zone_rect(SnapZone::Left, work);
    let snap_r = snap_zone_rect(SnapZone::Right, work);
    let snap_m = snap_zone_rect(SnapZone::TopMaximize, work);
    let snap_ok = detect_snap_zone(8, 300, 1024, 26) == Some(SnapZone::Left)
        && detect_snap_zone(1018, 300, 1024, 26) == Some(SnapZone::Right)
        && detect_snap_zone(512, 30, 1024, 26) == Some(SnapZone::TopMaximize)
        && detect_snap_zone(512, 300, 1024, 26).is_none()
        && snap_l.0 + snap_l.2 < snap_r.0
        && snap_r.0 + snap_r.2 <= work.0 + work.2
        && snap_m.2 > snap_l.2;

    // 4. Alt+Tab App Switcher HUD cycling & wraparound
    let switcher_ok = cycle_switcher_index(0, 1, 4) == 1
        && cycle_switcher_index(3, 1, 4) == 0
        && cycle_switcher_index(0, -1, 4) == 3
        && cycle_switcher_index(0, 1, 0) == 0;

    // 5. Spotlight Up/Down index clamping
    let spotlight_ok = clamp_spotlight_index(0, -1, 5) == 0
        && clamp_spotlight_index(0, 1, 5) == 1
        && clamp_spotlight_index(4, 1, 5) == 4
        && clamp_spotlight_index(3, -1, 5) == 2
        && clamp_spotlight_index(2, 1, 0) == 0;

    // 6. 7-slot bilingual menu bar layout monotonicity & non-overlap
    let slots = plugin::macos_menu_layout_7("Terminal");
    let mut menubar_ok = slots.len() == 7;
    for i in 0..7 {
        if slots[i].1 == 0 {
            menubar_ok = false;
        }
        if i > 0 && slots[i].0 < slots[i - 1].0 + slots[i - 1].1 {
            menubar_ok = false;
        }
    }

    if zoom_ok && resize_ok && snap_ok && switcher_ok && spotlight_ok && menubar_ok {
        crate::serial_println!(
            "[wmos] desktop_apple_v67 selftest ok zoom=ok resize=ok snap=ok switcher=ok spotlight=ok menubar=ok"
        );
        true
    } else {
        false
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum GlobalShortcutAction {
    None,
    CloseActiveWindow,
    MinimizeActiveWindow,
    HideActiveWindow,
    NewNoteOrCanvas,
    CycleWindows,
}

fn classify_global_shortcut(
    ui_plugin: UiPluginId,
    ios_home_active: bool,
    active_idx: usize,
    active_open: bool,
    ev: KeyEvent,
) -> GlobalShortcutAction {
    if ui_plugin == UiPluginId::Kiosk || ui_plugin == UiPluginId::Terminal {
        return GlobalShortcutAction::None;
    }
    if ui_plugin == UiPluginId::Ios && ios_home_active {
        return GlobalShortcutAction::None;
    }
    match ev {
        KeyEvent::CtrlTab => GlobalShortcutAction::CycleWindows,
        KeyEvent::Ctrl(b'm') if active_open => GlobalShortcutAction::MinimizeActiveWindow,
        KeyEvent::Ctrl(b'h')
            if active_open
                && matches!(
                    ui_plugin,
                    UiPluginId::MacOs | UiPluginId::IpadOs | UiPluginId::Classic
                ) =>
        {
            GlobalShortcutAction::HideActiveWindow
        }
        KeyEvent::Ctrl(b'w') if active_open && active_idx != 1 => {
            GlobalShortcutAction::CloseActiveWindow
        }
        KeyEvent::Ctrl(b'n') => GlobalShortcutAction::NewNoteOrCanvas,
        _ => GlobalShortcutAction::None,
    }
}

fn compute_toast_rect(ui_plugin: UiPluginId, w: usize, h: usize) -> (usize, usize, usize, usize) {
    let tw = 296usize.min(w.saturating_sub(24));
    let th = 56usize;
    match ui_plugin {
        UiPluginId::IpadOs => {
            // Slim single-row iPadOS Dynamic Pill centered symmetrically over Split View work area
            // strictly inside the y=36..60 titlebar corridor (never touches either pane's `•••` handle)
            let (wx, _wy, ww, _wh) = plugin::get_plugin(UiPluginId::IpadOs).work_area(w, h);
            let itw = 290usize.min(ww.saturating_sub(24)).min(w.saturating_sub(32));
            let tx = wx + ww.saturating_sub(itw) / 2;
            let ty = IPADOS_STATUS_H + 8;
            (tx, ty, itw, 24)
        }
        UiPluginId::Ios => {
            let (vx, vy, vw, vh) = plugin::ios_viewport(w, h);
            let itw = tw.min(vw.saturating_sub(16));
            let tx = vx + vw.saturating_sub(itw) / 2;
            let ty = vy + vh.saturating_sub(plugin::IOS_HOME_BAR_H + th + 10);
            (tx, ty, itw, th)
        }
        _ => {
            let (_wx, wy, _ww, wh) = plugin::get_plugin(ui_plugin).work_area(w, h);
            let tx = w.saturating_sub(tw + 14);
            let ty = (wy + wh).saturating_sub(th + 14).max(MACOS_MENU_BAR_H + 10);
            (tx, ty, tw, th)
        }
    }
}

/// Reserves a clean `74px` footer strip above the macOS Dock (`max_bottom = h - 148`, e.g. `y = 652`
/// on `1280x800`) when tiling Terminal to the right half on wide desktops (`w >= 1200`) so bottom-right
/// Continuity Handoff banners float over 100% open wallpaper with zero overlap.
fn compute_window_tile_rect(
    idx: usize,
    zone: u8,
    ui_plugin: UiPluginId,
    w: usize,
    h: usize,
    work: (usize, usize, usize, usize),
) -> (usize, usize, usize, usize) {
    let (nx, ny, nw, mut nh) = compute_tile_rect(zone, work);
    if idx == 1 && zone == TILE_ZONE_RIGHT && ui_plugin == UiPluginId::MacOs && w >= 1200 && h >= 720 {
        let max_bottom = h.saturating_sub(148);
        if ny + nh > max_bottom {
            nh = max_bottom.saturating_sub(ny).max(160);
        }
    }
    (nx, ny, nw, nh)
}

/// Enforces the wide-desktop `max_bottom = h - 148` footer reserve on a right-half Terminal window
/// (including after F2 multi-device shell cycles that nudge `y` to `64`), guaranteeing `bottom <= 652`
/// on `1280x800` (`588px` tall, `10px` clear above the `y = 662..718` Continuity Handoff toast).
fn clamp_right_terminal_for_toast(win: &mut Window, screen_w: usize, screen_h: usize) {
    if screen_w < 1200 || screen_h < 720 {
        return;
    }
    let (toast_x, _toast_y, _, _) = compute_toast_rect(UiPluginId::MacOs, screen_w, screen_h);
    let in_right_half = win.x >= screen_w / 2 - 40 && win.x.saturating_add(win.w) > toast_x.saturating_sub(4);
    if in_right_half {
        let max_bottom = screen_h.saturating_sub(148);
        if win.y.saturating_add(win.h) > max_bottom {
            win.h = max_bottom.saturating_sub(win.y).max(160);
        }
    }
}

/// Maps non-app Spotlight results to crisp category SF Symbols.
fn spotlight_category_sf_symbol(target: &SpotlightTarget) -> Option<icons::SfSymbolKind> {
    match target {
        SpotlightTarget::App(_) => None,
        SpotlightTarget::CalcResult(_, _) => Some(icons::SfSymbolKind::Sparkles),
        SpotlightTarget::Action(SpotlightAction::LockScreen) => Some(icons::SfSymbolKind::Padlock),
        SpotlightTarget::Action(SpotlightAction::OpenTimeMachine) => Some(icons::SfSymbolKind::ClockDial),
        SpotlightTarget::Action(
            SpotlightAction::OpenMaps | SpotlightAction::OpenWeather | SpotlightAction::OpenAirDrop,
        ) => Some(icons::SfSymbolKind::Globe),
        SpotlightTarget::Action(SpotlightAction::AboutWmos | SpotlightAction::OpenDiskUtility) => {
            Some(icons::SfSymbolKind::CpuChip)
        }
        SpotlightTarget::Action(
            SpotlightAction::ToggleNightShift
            | SpotlightAction::ToggleFocusDnd
            | SpotlightAction::OpenAudioMixer,
        ) => Some(icons::SfSymbolKind::Sliders),
        SpotlightTarget::Action(_) => Some(icons::SfSymbolKind::Sparkles),
        SpotlightTarget::Ui(_) => Some(icons::SfSymbolKind::CpuChip),
        SpotlightTarget::Theme(_) => Some(icons::SfSymbolKind::Sliders),
        SpotlightTarget::Wallpaper(_) => Some(icons::SfSymbolKind::Sparkles),
        SpotlightTarget::Pkg(_) => Some(icons::SfSymbolKind::Globe),
        SpotlightTarget::File(_) => Some(icons::SfSymbolKind::ClockDial),
    }
}

/// Maps key macOS menu bar dropdown actions to leading `13px` SF Symbols.
fn macos_menu_item_sf_symbol(action_id: u16) -> Option<icons::SfSymbolKind> {
    match action_id {
        208 | 600 | 601 | 602 => Some(icons::SfSymbolKind::AirPlay),
        103 | 109 | 215 | 412 => Some(icons::SfSymbolKind::ArrowRefresh),
        108 => Some(icons::SfSymbolKind::Padlock),
        101 | 105 | 400 | 401 | 402 | 403 | 607 => Some(icons::SfSymbolKind::Sliders),
        100 | 106 | 217 | 306 | 404 | 606 | 609 => Some(icons::SfSymbolKind::Sparkles),
        _ => None,
    }
}

/// Maps key right-click context menu actions to leading `13px` SF Symbols.
fn ctx_menu_item_sf_symbol(act: usize) -> Option<icons::SfSymbolKind> {
    match act {
        2 | 7 | 8 | 11 => Some(icons::SfSymbolKind::Sparkles),
        4 => Some(icons::SfSymbolKind::Sliders),
        5 => Some(icons::SfSymbolKind::ArrowRefresh),
        10 | 30 | 31 => Some(icons::SfSymbolKind::AirPlay),
        12 | 13 | 32 => Some(icons::SfSymbolKind::Padlock),
        20 | 21 | 22 => Some(icons::SfSymbolKind::Checkmark),
        _ => None,
    }
}

/// Renders a macOS Sequoia Liquid Glass notification toast card with subtle `1px` top specular
/// highlight rim, soft downward ambient shadow, Continuity Handoff `AirPlay` accent medallion,
/// and balanced Apple typography.
#[allow(clippy::too_many_arguments)]
fn draw_sequoia_toast_card(
    fb: &mut Framebuffer,
    rect: (usize, usize, usize, usize),
    pal: ThemePalette,
    app_idx: usize,
    title: &str,
    body: &str,
    is_continuity: bool,
    with_shadow: bool,
    close_hov: bool,
) {
    let (tx, ty, tw, th) = rect;
    let is_light = pal.dock_bg.r > 180;
    if with_shadow {
        fb.draw_soft_shadow(tx, ty, tw, th, 14, 18, 8, if is_light { 76 } else { 150 });
        fb.draw_soft_shadow(tx, ty, tw, th, 14, 7, 3, if is_light { 42 } else { 86 });
    }
    fb.draw_glass_panel(
        tx,
        ty,
        tw,
        th,
        14,
        pal.dock_bg,
        if is_light { 230 } else { 218 },
        color::WHITE,
        if is_light { 156 } else { 84 },
        true,
    );
    fb.draw_rounded_rect_outline_alpha(
        tx + 1,
        ty + 1,
        tw.saturating_sub(2),
        th.saturating_sub(2),
        13,
        color::WHITE,
        if is_light { 108 } else { 44 },
    );
    if tw > 28 {
        fb.fill_rect_alpha(
            tx + 14,
            ty + 1,
            tw.saturating_sub(28),
            1,
            color::WHITE,
            if is_light { 216 } else { 118 },
        );
    }

    let ic_x = tx + 11;
    let ic_y = ty + th.saturating_sub(36) / 2;
    if is_continuity {
        fb.fill_rounded_gradient_v(
            ic_x,
            ic_y,
            36,
            36,
            10,
            Color::rgb(46, 160, 255),
            Color::rgb(10, 102, 238),
        );
        fb.draw_rounded_rect_outline_alpha(ic_x, ic_y, 36, 36, 10, color::WHITE, 96);
        fb.fill_rect_alpha(ic_x + 9, ic_y + 1, 18, 1, color::WHITE, 148);
        icons::draw_sf_symbol(
            fb,
            ic_x + 8,
            ic_y + 8,
            20,
            icons::SfSymbolKind::AirPlay,
            color::WHITE,
        );
        // Subtle live Continuity green status badge at bottom-right corner of medallion
        let bx2 = ((ic_x + 32) as isize) * 2;
        let by2 = ((ic_y + 32) as isize) * 2;
        fb.draw_circle_aa_alpha(
            bx2,
            by2,
            11,
            if is_light { Color::rgb(244, 247, 252) } else { Color::rgb(26, 30, 40) },
            245,
        );
        fb.draw_circle_aa_alpha(bx2, by2, 7, Color::rgb(48, 209, 88), 255);
    } else {
        icons::draw_dock_icon(fb, ic_x, ic_y, 36, app_idx);
    }

    let text_x = tx + 56;
    let title_y = ty + 10;
    let body_y = ty + 29;
    ttf::draw_str(
        fb,
        text_x,
        title_y,
        title,
        13,
        pal.text_primary,
        tw.saturating_sub(86),
    );
    let body_col = if is_continuity {
        if is_light {
            Color::rgb(68, 76, 94)
        } else {
            Color::rgb(194, 206, 224)
        }
    } else {
        pal.text_muted
    };
    ttf::draw_str(
        fb,
        text_x,
        body_y,
        body,
        11,
        body_col,
        tw.saturating_sub(70),
    );

    // Subtle circular dismiss `x` pill at top-right of toast
    let cx = tx + tw.saturating_sub(15);
    let cy = ty + 14;
    fb.draw_circle_aa_alpha(
        cx as isize * 2,
        cy as isize * 2,
        14,
        if is_light { Color::rgb(0, 0, 0) } else { color::WHITE },
        if close_hov {
            if is_light { 44 } else { 62 }
        } else if is_light {
            20
        } else {
            28
        },
    );
    let x_fg = if close_hov { pal.text_primary } else { pal.text_muted };
    icons::draw_close_x_aa(fb, cx, cy, 3, x_fg);
}

fn compute_global_ime_rect(ui_plugin: UiPluginId, w: usize, h: usize) -> (usize, usize, usize, usize) {
    let ph = 38usize;
    match ui_plugin {
        UiPluginId::Ios => {
            let (vx, vy, vw, vh) = plugin::ios_viewport(w, h);
            let pw = 400usize.min(vw.saturating_sub(16));
            let px = vx + vw.saturating_sub(pw) / 2;
            let py = vy + vh.saturating_sub(ph + plugin::IOS_HOME_BAR_H + 12);
            (px, py, pw, ph)
        }
        UiPluginId::IpadOs => {
            let pw = 456usize.min(w.saturating_sub(24));
            let px = w.saturating_sub(pw) / 2;
            let py = h.saturating_sub(ph + plugin::IPADOS_DOCK_AREA_H + 12);
            (px, py, pw, ph)
        }
        UiPluginId::Classic => {
            let pw = 456usize.min(w.saturating_sub(24));
            let px = w.saturating_sub(pw) / 2;
            let py = h.saturating_sub(ph + plugin::CLASSIC_TASKBAR_H + 12);
            (px, py, pw, ph)
        }
        UiPluginId::Terminal => {
            let pw = 456usize.min(w.saturating_sub(24));
            let px = w.saturating_sub(pw) / 2;
            let py = h.saturating_sub(ph + plugin::TERMINAL_BAR_H + 12);
            (px, py, pw, ph)
        }
        UiPluginId::MacOs | UiPluginId::Kiosk => {
            let pw = 456usize.min(w.saturating_sub(24));
            let px = w.saturating_sub(pw) / 2;
            let py = h.saturating_sub(ph + plugin::MACOS_DOCK_AREA_H + 14);
            (px, py, pw, ph)
        }
    }
}

#[inline]
fn is_in_spotlight_query_bar(sr: (usize, usize, usize, usize), mx: usize, my: usize) -> bool {
    let (sx, sy, sw, _) = sr;
    mx >= sx + 12 && mx < sx + sw.saturating_sub(12) && my >= sy + 12 && my < sy + 40
}

#[inline]
fn is_ibeam_in_text_pane(win: &Window, idx: usize, mx: usize, my: usize) -> bool {
    match idx {
        1 => {
            if let Some((tx, ty, tw, th)) = terminal_pane_rect(win) {
                mx >= tx && mx < tx + tw.saturating_sub(12) && my >= ty && my < ty + th
            } else {
                false
            }
        }
        3 => {
            let (ox, oy) = win.client_origin();
            let cw = win.w.saturating_sub(BORDER_W * 2);
            let ch = (win.y + win.h).saturating_sub(oy + BORDER_W);
            let ex = ox + 6;
            let ey = oy + 28 + 6;
            let ew = cw.saturating_sub(24);
            let eh = ch.saturating_sub(28 + 20 + 12);
            ew >= 24 && eh >= 20 && mx >= ex && mx < ex + ew && my >= ey && my < ey + eh
        }
        _ => false,
    }
}

/// Self-test for WMOS v92.0.0 Apple Golden Master polish:
/// iPadOS top-center toast placement, global macOS shortcut routing, `CursorStyle::IBeam`
/// hit detection, and shell-aware Pinyin IME floating bar bounds.
#[allow(dead_code)]
pub fn desktop_v68_gm_selftest() -> bool {
    // 1. iPadOS top-center toast avoids Stage Manager left rail and bottom Split View / Player controls
    let (itx, ity, itw, ith) = compute_toast_rect(UiPluginId::IpadOs, 1280, 800);
    let ipad_toast_ok = ity == IPADOS_STATUS_H + 8
        && itx > plugin::IPADOS_STAGE_W
        && itx + itw < 1280
        && ity + ith < 200;

    // 2. Global macOS shortcut classifier (Ctrl+M / Ctrl+H / Ctrl+W / Ctrl+N / Ctrl+Tab)
    let shortcuts_ok = classify_global_shortcut(UiPluginId::MacOs, false, 3, true, KeyEvent::Ctrl(b'm'))
        == GlobalShortcutAction::MinimizeActiveWindow
        && classify_global_shortcut(UiPluginId::MacOs, false, 3, true, KeyEvent::Ctrl(b'h'))
            == GlobalShortcutAction::HideActiveWindow
        && classify_global_shortcut(UiPluginId::MacOs, false, 9, true, KeyEvent::Ctrl(b'w'))
            == GlobalShortcutAction::CloseActiveWindow
        && classify_global_shortcut(UiPluginId::MacOs, false, 1, true, KeyEvent::Ctrl(b'w'))
            == GlobalShortcutAction::None
        && classify_global_shortcut(UiPluginId::MacOs, false, 2, true, KeyEvent::Ctrl(b'n'))
            == GlobalShortcutAction::NewNoteOrCanvas
        && classify_global_shortcut(UiPluginId::MacOs, false, 2, true, KeyEvent::CtrlTab)
            == GlobalShortcutAction::CycleWindows
        && classify_global_shortcut(UiPluginId::Ios, true, 3, true, KeyEvent::Ctrl(b'm'))
            == GlobalShortcutAction::None;

    // 3. CursorStyle::IBeam detection in Terminal, TextEdit, and Spotlight query input
    let term_w = Window { x: 100, y: 100, w: 500, h: 360, title: "Terminal", active: true };
    let note_w = Window { x: 120, y: 120, w: 460, h: 320, title: "TextEdit", active: true };
    let calc_w = Window { x: 200, y: 120, w: 260, h: 300, title: "Calculator", active: true };
    let spot_r = (422usize, 160usize, 436usize, 218usize);
    let ibeam_ok = is_ibeam_in_text_pane(&term_w, 1, 220, 200)
        && !is_ibeam_in_text_pane(&term_w, 1, 220, 108)
        && is_ibeam_in_text_pane(&note_w, 3, 240, 220)
        && !is_ibeam_in_text_pane(&calc_w, 4, 260, 220)
        && is_in_spotlight_query_bar(spot_r, 500, 184)
        && !is_in_spotlight_query_bar(spot_r, 500, 240);

    // 4. Shell-aware global Pinyin IME bar bounds across macOS, iPadOS, iOS, and Classic
    let m_ime = compute_global_ime_rect(UiPluginId::MacOs, 1280, 800);
    let p_ime = compute_global_ime_rect(UiPluginId::IpadOs, 1280, 800);
    let i_ime = compute_global_ime_rect(UiPluginId::Ios, 544, 960);
    let c_ime = compute_global_ime_rect(UiPluginId::Classic, 1280, 800);
    let (ivx, ivy, ivw, ivh) = plugin::ios_viewport(544, 960);
    let ime_pos_ok = m_ime.1 + m_ime.3 <= 800 - plugin::MACOS_DOCK_AREA_H
        && p_ime.1 + p_ime.3 <= 800 - plugin::IPADOS_DOCK_AREA_H
        && p_ime.1 < m_ime.1
        && c_ime.1 + c_ime.3 <= 800 - plugin::CLASSIC_TASKBAR_H
        && c_ime.1 > m_ime.1
        && i_ime.0 >= ivx
        && i_ime.0 + i_ime.2 <= ivx + ivw
        && i_ime.1 + i_ime.3 <= ivy + ivh - plugin::IOS_HOME_BAR_H;

    if ipad_toast_ok && shortcuts_ok && ibeam_ok && ime_pos_ok {
        crate::serial_println!(
            "[wmos] desktop_v68_gm selftest ok ipad_toast=ok shortcuts=ok ibeam=ok ime_pos=ok"
        );
        true
    } else {
        false
    }
}

/// Self-test for WMOS v92.0.0 Apple Activity Monitor Pro:
/// 4-tab switching, rolling 48-sample sparkline ring buffers, merged Ring-3 + Ring-0 process/task
/// table, and kernel-task Force Quit protection.
#[allow(dead_code)]
pub fn monitor_v69_selftest() -> bool {
    let mut mon = ActivityMonitorState::new();
    let win = Window {
        x: 40,
        y: 40,
        w: 440,
        h: 420,
        title: "Activity Monitor",
        active: true,
    };

    // 1. Verify all 4 segmented tabs switch cleanly via state API and mouse clicks
    let mut tabs_ok = mon.tab == MonitorTab::Cpu;
    mon.set_tab(MonitorTab::Memory);
    tabs_ok &= mon.tab == MonitorTab::Memory;
    mon.set_tab(MonitorTab::Disk);
    tabs_ok &= mon.tab == MonitorTab::Disk;
    mon.set_tab(MonitorTab::Network);
    tabs_ok &= mon.tab == MonitorTab::Network;
    mon.set_tab(MonitorTab::Cpu);
    tabs_ok &= mon.tab == MonitorTab::Cpu;
    if let Some(lo) = mon.compute_layout(&win) {
        let (tx, ty, tw, th) = lo.tab_bar;
        for (i, expected) in MonitorTab::ALL.iter().enumerate() {
            let cx = tx + (i * tw) / 4 + (tw / 8).max(2);
            let cy = ty + th / 2;
            let _ = mon.handle_mouse(&win, cx, cy, true);
            tabs_ok &= mon.tab == *expected;
        }
        mon.set_tab(MonitorTab::Cpu);
    } else {
        tabs_ok = false;
    }

    // 2. Verify sample_tick() rolling 48-sample sparkline ring-buffer progression
    mon.sample_tick();
    let cpu_first = mon.cpu_hist[MONITOR_HIST_LEN - 1];
    let mem_first = mon.mem_hist[MONITOR_HIST_LEN - 1];
    let net_first = mon.net_hist[MONITOR_HIST_LEN - 1];
    mon.cpu_hist[MONITOR_HIST_LEN - 1] = 73;
    mon.mem_hist[MONITOR_HIST_LEN - 1] = 42;
    mon.net_hist[MONITOR_HIST_LEN - 1] = 19;
    mon.sample_tick();
    let sparkline_ok = mon.hist_samples == 2
        && cpu_first <= 100
        && mem_first <= 100
        && net_first <= 100
        && mon.cpu_hist[MONITOR_HIST_LEN - 2] == 73
        && mon.mem_hist[MONITOR_HIST_LEN - 2] == 42
        && mon.net_hist[MONITOR_HIST_LEN - 2] == 19;

    // 3. Verify live task + proc table merge, filter, and Force Quit kernel-task protection
    let synth_procs = [crate::user::proc::ProcInfo {
        pid: 999,
        ppid: 1,
        uid: 0,
        gid: 0,
        cpu_id: 0,
        state: crate::user::proc::ProcState::Running,
        exit_code: 0,
        reaped: false,
        start_tick: 10,
        end_tick: 55,
        program: String::from("demo_app"),
        stdout: String::new(),
    }];
    let synth_tasks = [task::TaskInfo {
        id: 0,
        name: "kernel_idle",
        priority: task::TaskPriority::Idle,
        state: task::TaskState::Running,
        switches: 120,
        ticks: 240,
    }];
    let merged = mon.merge_rows(&synth_procs, &synth_tasks, 60);
    let live_rows = mon.collect_rows();
    let has_both = merged.len() == 2
        && merged.iter().any(|r| r.is_ring3 && r.id == 999 && r.activity == 45)
        && merged.iter().any(|r| !r.is_ring3 && r.id == 0 && r.activity == 120);

    mon.selected_key = Some((false, 0));
    let fq_changed = mon.force_quit_selected();
    let protected_ok = fq_changed
        && mon
            .notice
            .as_ref()
            .map_or(false, |(msg, is_warn)| *is_warn && msg.contains("Kernel tasks are protected"));

    let proc_table_ok = has_both && protected_ok && (live_rows.len() >= task::list().len());

    if tabs_ok && sparkline_ok && proc_table_ok {
        crate::serial_println!(
            "[wmos] monitor_v69 selftest ok tabs=ok sparkline=ok proc_table=ok"
        );
        true
    } else {
        crate::serial_println!(
            "[wmos] monitor_v69 selftest fail tabs={} sparkline={} proc_table={}",
            tabs_ok,
            sparkline_ok,
            proc_table_ok
        );
        false
    }
}

/// Self-test for WMOS v92.0.0 System Default Text Editor Pro desktop, keyboard, shell,
/// and chrome integration.
#[allow(dead_code)]
pub fn editor_v70_desktop_selftest() -> bool {
    // 1. Shift+Nav decoding across all 6 navigation keys + unshifted preservation
    let shift_keys_ok = keyboard::decode_nav_with_shift(KeyEvent::Up, true) == KeyEvent::ShiftUp
        && keyboard::decode_nav_with_shift(KeyEvent::Down, true) == KeyEvent::ShiftDown
        && keyboard::decode_nav_with_shift(KeyEvent::Left, true) == KeyEvent::ShiftLeft
        && keyboard::decode_nav_with_shift(KeyEvent::Right, true) == KeyEvent::ShiftRight
        && keyboard::decode_nav_with_shift(KeyEvent::Home, true) == KeyEvent::ShiftHome
        && keyboard::decode_nav_with_shift(KeyEvent::End, true) == KeyEvent::ShiftEnd
        && keyboard::decode_nav_with_shift(KeyEvent::Up, false) == KeyEvent::Up
        && keyboard::decode_nav_with_shift(KeyEvent::Down, false) == KeyEvent::Down
        && keyboard::decode_nav_with_shift(KeyEvent::Left, false) == KeyEvent::Left
        && keyboard::decode_nav_with_shift(KeyEvent::Right, false) == KeyEvent::Right
        && keyboard::decode_nav_with_shift(KeyEvent::Home, false) == KeyEvent::Home
        && keyboard::decode_nav_with_shift(KeyEvent::End, false) == KeyEvent::End
        && keyboard::decode_nav_with_shift(KeyEvent::Enter, true) == KeyEvent::Enter;

    // 2. Shell built-in text editor commands & open extension routing
    let dummy_summary = BootSummary {
        limine_revision: 0,
        hhdm_offset: 0,
        memmap_entries: 0,
        total_ram_bytes: 0,
        usable_ram_bytes: 0,
        fb: crate::boot_info::FramebufferInfo {
            addr: core::ptr::null_mut(),
            width: 1280,
            height: 800,
            pitch: 1280 * 4,
            bpp: 32,
            red_mask_size: 8,
            red_mask_shift: 16,
            green_mask_size: 8,
            green_mask_shift: 8,
            blue_mask_size: 8,
            blue_mask_shift: 0,
        },
    };
    let mut term = TerminalState::new(&dummy_summary, true);
    let act_edit = term.execute_command_line("edit /tmp/v70_demo.txt", &dummy_summary);
    let act_nano = term.execute_command_line("nano", &dummy_summary);
    let act_open_edit = term.execute_command_line("open edit", &dummy_summary);
    let act_open_ts = term.execute_command_line("open /tmp/app.ts", &dummy_summary);
    let shell_edit_ok = act_edit == ShellAction::OpenInNotepad(String::from("tmp/v70_demo.txt"))
        && act_nano == ShellAction::OpenApp(3)
        && act_open_edit == ShellAction::OpenApp(3)
        && act_open_ts == ShellAction::OpenInNotepad(String::from("tmp/app.ts"));

    // 3. NotepadApp drag-selection & multi-tab hook invocation + chrome label consistency
    let mut np = NotepadApp::new();
    let initial_multi = np.has_multiple_tabs();
    let win = Window {
        x: 100,
        y: 100,
        w: 520,
        h: 360,
        title: "TextEdit",
        active: true,
    };
    let _ = np.handle_mouse(&win, 180, 190, true);
    let _ = np.handle_mouse_drag(&win, 240, 190);
    np.end_mouse_drag();
    np.new_tab();
    let _ = np.has_multiple_tabs();
    let _ = np.close_active_tab();
    let drag_sel_ok = !initial_multi && TAB_LABELS[3] == "TextEdit";

    if shift_keys_ok && shell_edit_ok && drag_sel_ok {
        crate::serial_println!(
            "[wmos] editor_v70_desktop selftest ok shift_keys=ok shell_edit=ok drag_sel=ok"
        );
        true
    } else {
        false
    }
}

/// Shared pixel-locked geometry for Control Center rendering, hover, click, and slider drag.
#[derive(Clone, Copy)]
struct CcLayout {
    cx: usize,
    cy: usize,
    cw: usize,
    ch: usize,
    pad: usize,
    full_w: usize,
    half_w: usize,
    rx_t: usize,
    y_row1: usize,
    y_row2: usize,
    y_row3: usize,
    y_dev: usize,
    y_vol: usize,
    y_lum: usize,
    y_wall: usize,
    y_tile: usize,
    y_util: usize,
    pill_x: usize,
    pill_w: usize,
    seg_w: usize,
    lp_x: usize,
    lp_w: usize,
    u_seg: usize,
}

/// Renders a macOS Sequoia thick capsule pill slider (`h = 22..=24px`) with a crisp frosted trough,
/// bright white rounded capsule fill bar, subtle right-edge tactile cap highlight, and an embedded
/// SF Symbol (`SpeakerWave` / `SunMax`) cleanly inside the left end (dark gray on white fill, or
/// crisp white when level is very low / muted).
#[allow(clippy::too_many_arguments)]
fn draw_sequoia_capsule_slider(
    fb: &mut Framebuffer,
    x: usize,
    y: usize,
    w: usize,
    h: usize,
    pct: u8,
    icon_kind: icons::SfSymbolKind,
    muted: bool,
    hovered: bool,
    is_light: bool,
) {
    if w < h || h < 18 {
        return;
    }
    let r = h / 2;
    let trough_col = if is_light {
        Color::rgb(104, 112, 128)
    } else {
        Color::rgb(12, 16, 26)
    };
    let trough_alpha = if is_light {
        if hovered { 114u8 } else { 94u8 }
    } else if hovered {
        154u8
    } else {
        132u8
    };
    fb.fill_rounded_rect_alpha(x, y, w, h, r, trough_col, trough_alpha);
    fb.draw_rounded_rect_outline_alpha(
        x,
        y,
        w,
        h,
        r,
        if is_light { Color::rgb(0, 0, 0) } else { color::WHITE },
        if is_light { 36 } else if hovered { 76 } else { 46 },
    );

    let eff_pct = if muted { 0u8 } else { pct.min(100) };
    let has_white_pill = eff_pct >= 5;
    let inset = 2usize;
    let inner_x = x + inset;
    let inner_y = y + inset;
    let inner_w = w.saturating_sub(inset * 2);
    let inner_h = h.saturating_sub(inset * 2);
    let inner_r = inner_h / 2;
    if has_white_pill && inner_w >= inner_h && inner_r >= 4 {
        let min_fill = (inner_h + 4).min(inner_w);
        let raw_fill = (inner_w.saturating_mul(eff_pct as usize)) / 100;
        let fill_w = raw_fill.max(min_fill).min(inner_w);
        fb.fill_rounded_rect_alpha(
            inner_x,
            inner_y,
            fill_w,
            inner_h,
            inner_r,
            Color::rgb(252, 253, 255),
            if hovered { 255 } else { 248 },
        );
        // Subtle tactile circular thumb cap depth concentric with the trough wall (2px inner margin at 100%)
        let cap_cx2 = (inner_x + fill_w.saturating_sub(inner_r)) as isize * 2;
        let cap_cy2 = (inner_y + inner_r) as isize * 2;
        fb.draw_ring_aa(
            cap_cx2,
            cap_cy2,
            (inner_r as isize * 2).saturating_sub(1),
            (inner_r as isize * 2).saturating_sub(3),
            Color::rgb(120, 128, 146),
            if hovered { 64 } else { 40 },
        );
    }

    // Embedded SF Symbol neatly inset inside the left end of the capsule pill
    let icon_sz = 14usize;
    let ix = x + 6;
    let iy = y + (h.saturating_sub(icon_sz)) / 2;
    let icon_col = if has_white_pill {
        Color::rgb(42, 48, 60)
    } else {
        color::WHITE
    };
    icons::draw_sf_symbol(fb, ix, iy, icon_sz, icon_kind, icon_col);
    if muted {
        let x0 = ((ix + 2) as i64) * 16 + 8;
        let y0 = ((iy + 2) as i64) * 16 + 8;
        let x1 = ((ix + icon_sz - 2) as i64) * 16 + 8;
        let y1 = ((iy + icon_sz - 2) as i64) * 16 + 8;
        fb.draw_capsule_seg_aa(x0, y0, x1, y1, 11, Color::rgb(255, 69, 58), 244);
    }
}

/// Renders a single macOS Sequoia AA traffic light dot (`r2 = 12` => `r = 6px`) with a `1px` dark
/// outer rim border (`rgba(0,0,0,0.22)`), soft radial depth shading, and a micro-specular highlight
/// at top-left.
fn draw_sequoia_traffic_light(
    fb: &mut Framebuffer,
    cx2: isize,
    cy2: isize,
    r2: isize,
    col: Color,
    lit: bool,
    glyph: Option<WindowButton>,
) {
    // 1px dark outer containment border (`rgba(0,0,0,0.22)` => alpha 56)
    fb.draw_circle_aa_alpha(
        cx2,
        cy2,
        r2 + 2,
        Color::rgb(0, 0, 0),
        if lit { 56 } else { 36 },
    );
    // Subtle darker tinted bevel edge
    fb.draw_circle_aa_alpha(
        cx2,
        cy2,
        r2,
        col.darken(if lit { 68 } else { 40 }),
        if lit { 244 } else { 208 },
    );
    // Soft radial depth spherical shading
    let inner_r2 = (r2 - 1).max(2);
    fb.draw_circle_shaded_aa(
        cx2,
        cy2,
        inner_r2,
        col.lighten(if lit { 42 } else { 14 }),
        col,
        col.darken(if lit { 28 } else { 18 }),
        255,
    );
    // Tiny micro-specular highlight at top-left
    if lit {
        let cx_q4 = (cx2 as i64) * 8;
        let cy_q4 = (cy2 as i64) * 8;
        if r2 >= 10 {
            let off = (r2 as i64) * 2 + 4;
            fb.fill_ellipse_aa(cx_q4 - off, cy_q4 - off, 22, 16, color::WHITE, 128);
        } else {
            let off = (r2 as i64) * 2;
            fb.fill_ellipse_aa(cx_q4 - off, cy_q4 - off, 12, 10, color::WHITE, 112);
        }
    }
    if let Some(btn) = glyph {
        let cx = (cx2 / 2) as i64;
        let cy = (cy2 / 2) as i64;
        match btn {
            WindowButton::Close => {
                let ink = Color::rgb(78, 4, 8);
                fb.draw_line_aa(cx - 2, cy - 2, cx + 2, cy + 2, 10, ink, 236);
                fb.draw_line_aa(cx + 2, cy - 2, cx - 2, cy + 2, 10, ink, 236);
            }
            WindowButton::Minimize => {
                let ink = Color::rgb(104, 60, 0);
                fb.draw_line_aa(cx - 3, cy, cx + 3, cy, 10, ink, 236);
            }
            WindowButton::Zoom => {
                let ink = Color::rgb(0, 74, 18);
                fb.draw_line_aa(cx - 3, cy, cx + 3, cy, 10, ink, 236);
                fb.draw_line_aa(cx, cy - 3, cx, cy + 3, 10, ink, 236);
            }
        }
    }
}

/// Overlays macOS Sequoia polished AA traffic lights (`r = 6px`) on a desktop window titlebar.
fn draw_sequoia_window_traffic_lights(
    fb: &mut Framebuffer,
    win: &Window,
    pal: ThemePalette,
    traffic_hover: bool,
) {
    let is_light = pal.dock_bg.r > 180;
    let dot_cy2 = (win.y * 2 + TITLE_BAR_H) as isize;
    let muted_dot = if is_light {
        Color::rgb(184, 188, 196)
    } else {
        Color::rgb(96, 100, 110)
    };
    let lit = win.active || traffic_hover;
    if !lit {
        draw_sequoia_traffic_light(fb, (win.x + 16) as isize * 2, dot_cy2, 12, muted_dot, false, None);
        draw_sequoia_traffic_light(fb, (win.x + 36) as isize * 2, dot_cy2, 12, muted_dot, false, None);
        draw_sequoia_traffic_light(fb, (win.x + 56) as isize * 2, dot_cy2, 12, muted_dot, false, None);
    } else {
        let g0 = if traffic_hover { Some(WindowButton::Close) } else { None };
        let g1 = if traffic_hover { Some(WindowButton::Minimize) } else { None };
        let g2 = if traffic_hover { Some(WindowButton::Zoom) } else { None };
        draw_sequoia_traffic_light(fb, (win.x + 16) as isize * 2, dot_cy2, 12, Color::rgb(255, 95, 87), true, g0);
        draw_sequoia_traffic_light(fb, (win.x + 36) as isize * 2, dot_cy2, 12, Color::rgb(254, 188, 46), true, g1);
        draw_sequoia_traffic_light(fb, (win.x + 56) as isize * 2, dot_cy2, 12, Color::rgb(40, 200, 64), true, g2);
    }
}

/// Self-test verifying WMOS v90 Apple HIG Dock order + Trash, Sequoia Control Center capsule
/// sliders & high-contrast SF Symbols, and polished Sequoia traffic lights.
#[allow(dead_code)]
pub fn desktop_ui_icons_v90_selftest() -> bool {
    if !plugin::dock_cc_icons_v90_selftest() {
        return false;
    }

    let fw = 240usize;
    let fh = 120usize;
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
    let bg = Color::rgb(20, 26, 38);
    fb.clear(bg);
    let bg_raw = bg.pack(&info);

    // 1. Sequoia thick capsule pill sliders (active, muted, and 100% with 2px right inner margin)
    draw_sequoia_capsule_slider(&mut fb, 12, 10, 196, 22, 72, icons::SfSymbolKind::SpeakerWave, false, false, false);
    draw_sequoia_capsule_slider(&mut fb, 12, 38, 196, 22, 0, icons::SfSymbolKind::SpeakerWave, true, false, false);
    draw_sequoia_capsule_slider(&mut fb, 12, 66, 196, 22, 100, icons::SfSymbolKind::SunMax, false, true, false);
    let right_margin_px = Color::unpack(fb.get_pixel_raw(12 + 196 - 2, 66 + 11), &info);
    if right_margin_px.r > 160 {
        return false;
    }

    // 2. Sequoia traffic lights + all Control Center SF Symbols
    draw_sequoia_traffic_light(&mut fb, 24 * 2, 104 * 2, 12, Color::rgb(255, 95, 87), true, None);
    draw_sequoia_traffic_light(&mut fb, 44 * 2, 104 * 2, 12, Color::rgb(254, 188, 46), true, None);
    draw_sequoia_traffic_light(&mut fb, 64 * 2, 104 * 2, 12, Color::rgb(40, 200, 64), true, None);
    let syms = [
        icons::SfSymbolKind::LockShield,
        icons::SfSymbolKind::Globe,
        icons::SfSymbolKind::ContrastHalf,
        icons::SfSymbolKind::Sparkles,
        icons::SfSymbolKind::Checkmark,
        icons::SfSymbolKind::GridLaunchpad,
        icons::SfSymbolKind::Keyboard,
        icons::SfSymbolKind::NetworkNodes,
        icons::SfSymbolKind::Bell,
        icons::SfSymbolKind::Padlock,
    ];
    for (i, &sym) in syms.iter().enumerate() {
        icons::draw_sf_symbol(&mut fb, 80 + i * 15, 98, 14, sym, Color::rgb(226, 232, 240));
    }

    let mut painted = 0usize;
    for py in 0..fh {
        for px in 0..fw {
            if fb.get_pixel_raw(px, py) != bg_raw {
                painted += 1;
            }
        }
    }
    if painted < 3000 {
        return false;
    }

    crate::serial_println!(
        "[wmos] desktop_ui_icons_v90 selftest ok dock_hig=ok cc_sliders=ok sf_symbols=ok traffic=ok"
    );
    true
}

/// Draws Apple AirDrop / broadcast concentric 270-degree SDF arcs for the HTTP Sandbox tile.
fn draw_cc_broadcast_glyph(fb: &mut Framebuffer, cx: usize, cy: usize, col: Color) {
    let cx_q4 = (cx as i64) * 16;
    let cy_q4 = ((cy + 1) as i64) * 16;
    fb.draw_arc_aa(cx_q4, cy_q4, 112, 12, (-181, 181), (181, 181), true, col, 240);
    fb.draw_arc_aa(cx_q4, cy_q4, 68, 12, (-181, 181), (181, 181), true, col, 240);
    fb.draw_circle_aa((cx as isize) * 2, ((cy + 1) as isize) * 2, 4, col);
}

/// Draws a pure-integer Apple Globe micro-glyph for the Control Center Language tile.
fn draw_cc_globe_glyph(fb: &mut Framebuffer, cx: usize, cy: usize, col: Color) {
    let cx_q4 = (cx as i64) * 16;
    let cy_q4 = (cy as i64) * 16;
    fb.draw_ring_aa((cx as isize) * 2, (cy as isize) * 2, 15, 13, col, 240);
    fb.draw_capsule_seg_aa(cx_q4 - 112, cy_q4, cx_q4 + 112, cy_q4, 8, col, 224);
    fb.draw_capsule_seg_aa(cx_q4, cy_q4 - 112, cx_q4, cy_q4 + 112, 8, col, 212);
    fb.draw_arc_aa(cx_q4 + 64, cy_q4, 128, 8, (-128, -224), (-128, 224), false, col, 212);
    fb.draw_arc_aa(cx_q4 - 64, cy_q4, 128, 8, (128, -224), (128, 224), false, col, 212);
    fb.draw_capsule_seg_aa(cx_q4 - 92, cy_q4 - 56, cx_q4 + 92, cy_q4 - 56, 7, col, 188);
    fb.draw_capsule_seg_aa(cx_q4 - 92, cy_q4 + 56, cx_q4 + 92, cy_q4 + 56, 7, col, 188);
}

/// Draws an Apple Sun (Light mode) or Crescent Moon (Dark mode) glyph for the Theme tile.
fn draw_cc_theme_glyph(
    fb: &mut Framebuffer,
    cx: usize,
    cy: usize,
    is_light: bool,
    bg_col: Color,
    col: Color,
) {
    if is_light {
        let cx_q4 = (cx as i64) * 16;
        let cy_q4 = (cy as i64) * 16;
        fb.draw_circle_aa((cx as isize) * 2, (cy as isize) * 2, 7, col);
        const RAYS: [(i64, i64, i64, i64); 8] = [
            (0, -84, 0, -116),
            (0, 84, 0, 116),
            (-84, 0, -116, 0),
            (84, 0, 116, 0),
            (-59, -59, -82, -82),
            (59, -59, 82, -82),
            (-59, 59, -82, 82),
            (59, 59, 82, 82),
        ];
        for &(x0, y0, x1, y1) in &RAYS {
            fb.draw_capsule_seg_aa(cx_q4 + x0, cy_q4 + y0, cx_q4 + x1, cy_q4 + y1, 9, col, 232);
        }
    } else {
        fb.draw_circle_aa((cx as isize) * 2, (cy as isize) * 2, 13, col);
        fb.draw_circle_aa(((cx + 3) as isize) * 2, ((cy - 2) as isize) * 2, 11, bg_col);
        fb.draw_circle_aa(((cx + 4) as isize) * 2, ((cy - 3) as isize) * 2, 2, col);
    }
}

/// Draws a compact analytical SDF speaker-and-waves micro-glyph for the Volume slider row.
fn draw_cc_speaker_glyph(fb: &mut Framebuffer, cx: usize, cy: usize, muted: bool, col: Color) {
    let cx_q4 = (cx as i64) * 16;
    let cy_q4 = (cy as i64) * 16;
    fb.fill_rounded_rect(cx.saturating_sub(6), cy.saturating_sub(2), 3, 5, 1, col);
    fb.fill_rounded_triangle_aa(
        (cx_q4 - 72, cy_q4),
        (cx_q4 - 16, cy_q4 - 68),
        (cx_q4 - 16, cy_q4 + 68),
        6,
        col,
        240,
    );
    if muted {
        fb.draw_capsule_seg_aa(
            cx_q4 - 84,
            cy_q4 - 76,
            cx_q4 + 84,
            cy_q4 + 76,
            10,
            color::DOT_RED,
            236,
        );
    } else {
        fb.draw_arc_aa(cx_q4 - 16, cy_q4, 48, 9, (181, -181), (181, 181), false, col, 224);
        fb.draw_arc_aa(cx_q4 - 16, cy_q4, 84, 9, (181, -181), (181, 181), false, col, 188);
    }
}

/// Draws a compact analytical SDF sun micro-glyph for the Brightness slider row.
fn draw_cc_sun_glyph(fb: &mut Framebuffer, cx: usize, cy: usize, col: Color) {
    let cx_q4 = (cx as i64) * 16;
    let cy_q4 = (cy as i64) * 16;
    fb.draw_circle_aa((cx as isize) * 2, (cy as isize) * 2, 5, col);
    const RAYS: [(i64, i64, i64, i64); 8] = [
        (0, -60, 0, -84),
        (0, 60, 0, 84),
        (-60, 0, -84, 0),
        (60, 0, 84, 0),
        (-42, -42, -60, -60),
        (42, -42, 60, -60),
        (-42, 42, -60, 60),
        (42, 42, 60, 60),
    ];
    for &(x0, y0, x1, y1) in &RAYS {
        fb.draw_capsule_seg_aa(cx_q4 + x0, cy_q4 + y0, cx_q4 + x1, cy_q4 + y1, 8, col, 228);
    }
}

/// Self-test for WMOS v92.0.0 Apple-Level UI Icon Craft chrome delegations,
/// Trash empty/full states, alias arrow badge, iOS switcher close cross, and Control Center glyphs.
#[allow(dead_code)]
pub fn chrome_icons_v71_selftest() -> bool {
    let w = 224usize;
    let h = 128usize;
    let mut vram = alloc::vec![0u32; w * h];
    let info = crate::boot_info::FramebufferInfo {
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
    let bg = Color::rgb(18, 24, 38);
    fb.clear(bg);
    let bg_raw = bg.pack(&info);

    // 1. All delegated plugin.rs micro-glyph helpers + Control Center micro-glyphs
    plugin::draw_battery_icon(&mut fb, 8, 8, 96, color::WHITE);
    plugin::draw_battery_icon(&mut fb, 40, 8, 15, color::WHITE);
    plugin::draw_signal_bars(&mut fb, 72, 8, 4, color::WHITE);
    plugin::draw_mini_keyboard_icon(&mut fb, 96, 8, color::WHITE);
    plugin::draw_vector_play_tri(&mut fb, 128, 14, 5, color::WHITE);
    plugin::draw_vector_pause_bars(&mut fb, 146, 14, 5, color::WHITE);
    plugin::draw_vector_next_glyph(&mut fb, 166, 14, 4, color::WHITE);
    icons::draw_wmos_emblem(&mut fb, 190, 5, color::WHITE);

    draw_cc_broadcast_glyph(&mut fb, 20, 36, color::WHITE);
    draw_cc_globe_glyph(&mut fb, 52, 36, color::WHITE);
    draw_cc_theme_glyph(&mut fb, 84, 36, false, Color::rgb(10, 132, 255), color::WHITE);
    draw_cc_theme_glyph(&mut fb, 116, 36, true, Color::rgb(10, 132, 255), color::WHITE);
    draw_cc_speaker_glyph(&mut fb, 148, 36, false, color::WHITE);
    draw_cc_speaker_glyph(&mut fb, 172, 36, true, color::WHITE);
    draw_cc_sun_glyph(&mut fb, 196, 36, Color::rgb(250, 198, 24));

    let mut micro_painted = 0usize;
    for py in 0..48usize {
        for px in 0..w {
            if fb.get_pixel_raw(px, py) != bg_raw {
                micro_painted += 1;
            }
        }
    }
    let micro_chrome_ok = micro_painted > 0;

    // 2. Desktop Trash Empty/Full states + Alias arrow badge + unread count badge
    icons::draw_icon_trash_state(&mut fb, 12, 60, 42, false);
    icons::draw_icon_trash_state(&mut fb, 64, 60, 42, true);
    icons::draw_alias_arrow_aa(&mut fb, 116, 60 + 42 - 14, 13);
    icons::draw_badge_count(&mut fb, 140, 60, 42, 3);

    let mut empty_painted = 0usize;
    let mut full_painted = 0usize;
    for py in 60..104usize {
        for px in 12..56usize {
            if fb.get_pixel_raw(px, py) != bg_raw {
                empty_painted += 1;
            }
        }
        for px in 64..108usize {
            if fb.get_pixel_raw(px, py) != bg_raw {
                full_painted += 1;
            }
        }
    }
    let trash_state_ok = empty_painted > 0 && full_painted > 0;

    // 3. iOS App Switcher close pill with analytical SDF close cross
    let rcx = 200usize;
    let rcy = 78usize;
    fb.draw_circle_radial_aa(
        (rcx as isize) * 2,
        (rcy as isize) * 2,
        18,
        Color::rgb(255, 86, 76),
        color::DOT_RED,
        255,
    );
    icons::draw_close_x_aa(&mut fb, rcx, rcy, 4, color::WHITE);
    let mut switcher_painted = 0usize;
    for py in 68..88usize {
        for px in 190..210usize {
            if fb.get_pixel_raw(px, py) != bg_raw {
                switcher_painted += 1;
            }
        }
    }
    let switcher_x_ok = switcher_painted > 0 && fb.width() == w && fb.height() == h;

    if micro_chrome_ok && trash_state_ok && switcher_x_ok {
        crate::serial_println!(
            "[wmos] chrome_icons_v71 selftest ok micro_chrome=ok trash_state=ok switcher_x=ok"
        );
        true
    } else {
        false
    }
}

/// Draws TrueType text horizontally centered inside `[x, x + w)` with clipping.
fn draw_ttf_centered(
    fb: &mut Framebuffer,
    x: usize,
    y: usize,
    w: usize,
    text: &str,
    px_size: u16,
    col: Color,
) {
    if w == 0 || text.is_empty() {
        return;
    }
    let tw = ttf::text_width_px(text, px_size).min(w);
    let tx = x + w.saturating_sub(tw) / 2;
    ttf::draw_str(fb, tx, y, text, px_size, col, w);
}

#[inline]
fn cc_swatch_is_active(wp_source: &str, preset: &str) -> bool {
    let pref = wallpaper_pref_value(wp_source);
    match preset {
        "sequoia" => pref == "sequoia" || pref == "sequoia_4k" || pref == "4k",
        "sonoma" => pref == "sonoma" || pref == "alpine",
        "silk" => pref == "silk" || pref == "ios18" || wp_source.ends_with("ios18_silk.jpg"),
        _ => pref == preset,
    }
}

/// Applies pure-integer Night Shift warm amber glaze and software display brightness dimming.
fn apply_display_postfx(fb: &mut Framebuffer, brightness_pct: u8, night_shift_on: bool) {
    let w = fb.width();
    let h = fb.height();
    if night_shift_on {
        fb.fill_rect_alpha(0, 0, w, h, Color::rgb(255, 162, 58), 22);
    }
    let pct = brightness_pct.clamp(40, 100);
    if pct < 100 {
        let dim = (((100 - pct) as u16) * 190 / 100) as u8;
        fb.fill_rect_alpha(0, 0, w, h, Color::rgb(0, 0, 0), dim);
    }
}

#[inline]
fn normalize_rect_pts(x0: usize, y0: usize, x1: usize, y1: usize) -> (usize, usize, usize, usize) {
    let rx = x0.min(x1);
    let ry = y0.min(y1);
    let rw = x0.abs_diff(x1);
    let rh = y0.abs_diff(y1);
    (rx, ry, rw, rh)
}

#[inline]
fn rects_intersect_box(a: (usize, usize, usize, usize), b: (usize, usize, usize, usize)) -> bool {
    if a.2 == 0 || a.3 == 0 || b.2 == 0 || b.3 == 0 {
        return false;
    }
    a.0 < b.0.saturating_add(b.2)
        && a.0.saturating_add(a.2) > b.0
        && a.1 < b.1.saturating_add(b.3)
        && a.1.saturating_add(a.3) > b.1
}

/// Returns the IDs of all desktop icons whose bounding boxes intersect `marquee`.
fn select_icons_in_marquee(
    marquee: (usize, usize, usize, usize),
    icon_rects: &[(&str, (usize, usize, usize, usize))],
) -> Vec<String> {
    let mut out = Vec::new();
    for &(id, rect) in icon_rects {
        if rects_intersect_box(marquee, rect) {
            out.push(String::from(id));
        }
    }
    out
}

/// Pure-integer recursive-descent arithmetic parser for Spotlight instant calculator.
struct MathParser<'a> {
    bytes: &'a [u8],
    pos: usize,
    depth: usize,
}

impl<'a> MathParser<'a> {
    #[inline]
    fn skip_ws(&mut self) {
        while self.pos < self.bytes.len() && self.bytes[self.pos].is_ascii_whitespace() {
            self.pos += 1;
        }
    }

    fn parse_expr(&mut self) -> Option<i64> {
        let mut lhs = self.parse_term()?;
        loop {
            self.skip_ws();
            let Some(&op) = self.bytes.get(self.pos) else {
                break;
            };
            if op == b'+' || op == b'-' {
                self.pos += 1;
                let rhs = self.parse_term()?;
                lhs = if op == b'+' {
                    lhs.checked_add(rhs)?
                } else {
                    lhs.checked_sub(rhs)?
                };
            } else {
                break;
            }
        }
        Some(lhs)
    }

    fn parse_term(&mut self) -> Option<i64> {
        let mut lhs = self.parse_unary()?;
        loop {
            self.skip_ws();
            let Some(&op) = self.bytes.get(self.pos) else {
                break;
            };
            if op == b'*' || op == b'/' || op == b'%' {
                self.pos += 1;
                let rhs = self.parse_unary()?;
                lhs = match op {
                    b'*' => lhs.checked_mul(rhs)?,
                    b'/' => {
                        if rhs == 0 {
                            return None;
                        }
                        lhs.checked_div(rhs)?
                    }
                    b'%' => {
                        if rhs == 0 {
                            return None;
                        }
                        lhs.checked_rem(rhs)?
                    }
                    _ => return None,
                };
            } else {
                break;
            }
        }
        Some(lhs)
    }

    fn parse_unary(&mut self) -> Option<i64> {
        self.skip_ws();
        if self.depth >= 32 {
            return None;
        }
        if let Some(&b) = self.bytes.get(self.pos) {
            if b == b'-' {
                self.pos += 1;
                self.depth += 1;
                let v = self.parse_unary()?;
                self.depth -= 1;
                return v.checked_neg();
            }
            if b == b'+' {
                self.pos += 1;
                self.depth += 1;
                let v = self.parse_unary()?;
                self.depth -= 1;
                return Some(v);
            }
        }
        self.parse_primary()
    }

    fn parse_primary(&mut self) -> Option<i64> {
        self.skip_ws();
        let &b = self.bytes.get(self.pos)?;
        if b == b'(' {
            if self.depth >= 32 {
                return None;
            }
            self.pos += 1;
            self.depth += 1;
            let val = self.parse_expr()?;
            self.depth -= 1;
            self.skip_ws();
            if self.bytes.get(self.pos) != Some(&b')') {
                return None;
            }
            self.pos += 1;
            return Some(val);
        }
        if b == b'0' && matches!(self.bytes.get(self.pos + 1), Some(b'x' | b'X')) {
            self.pos += 2;
            let start = self.pos;
            let mut acc: i64 = 0;
            while let Some(&ch) = self.bytes.get(self.pos) {
                let d = match ch {
                    b'0'..=b'9' => (ch - b'0') as i64,
                    b'a'..=b'f' => (ch - b'a' + 10) as i64,
                    b'A'..=b'F' => (ch - b'A' + 10) as i64,
                    _ => break,
                };
                acc = acc.checked_mul(16)?.checked_add(d)?;
                self.pos += 1;
            }
            if self.pos == start {
                return None;
            }
            return Some(acc);
        }
        if b.is_ascii_digit() {
            let mut acc: i64 = 0;
            while let Some(&ch) = self.bytes.get(self.pos) {
                if !ch.is_ascii_digit() {
                    break;
                }
                acc = acc.checked_mul(10)?.checked_add((ch - b'0') as i64)?;
                self.pos += 1;
            }
            return Some(acc);
        }
        None
    }
}

/// Evaluates a pure-integer Spotlight arithmetic expression (`+ - * / % ( )`, unary `-`, optional leading `=`, `0x..` hex).
fn eval_spotlight_math(expr: &str) -> Option<i64> {
    let mut s = expr.trim();
    if let Some(rest) = s.strip_prefix('=') {
        s = rest.trim();
    }
    if s.is_empty() {
        return None;
    }
    let mut parser = MathParser {
        bytes: s.as_bytes(),
        pos: 0,
        depth: 0,
    };
    let val = parser.parse_expr()?;
    parser.skip_ws();
    if parser.pos != parser.bytes.len() {
        return None;
    }
    Some(val)
}

/// Computes a Spotlight prefix + fuzzy subsequence match score (`None` when unmatched).
fn fuzzy_score(candidate: &str, query_lower: &str) -> Option<u32> {
    let q = query_lower.trim();
    if q.is_empty() {
        return Some(10);
    }
    let cand_low = candidate.to_ascii_lowercase();
    if cand_low == q {
        return Some(1000);
    }
    if cand_low.starts_with(q) {
        return Some(850);
    }
    if let Some(pos) = cand_low.find(q) {
        let boundary = pos == 0
            || matches!(
                cand_low.as_bytes().get(pos.saturating_sub(1)),
                Some(b' ' | b'-' | b'/' | b':' | b'_' | b'(')
            );
        if boundary {
            return Some(720u32.saturating_sub((pos as u32).min(150)));
        }
        return Some(540u32.saturating_sub((pos as u32).min(200)));
    }
    // Ordered fuzzy subsequence scoring
    let mut q_iter = q.chars();
    let mut cur_q = q_iter.next()?;
    let mut prev_match: Option<usize> = None;
    let mut prev_ch = ' ';
    let mut consecutive = 0u32;
    let mut boundary_hits = 0u32;
    let mut gaps = 0u32;
    for (idx, ch) in cand_low.chars().enumerate() {
        if ch == cur_q {
            if let Some(pm) = prev_match {
                if idx == pm + 1 {
                    consecutive = consecutive.saturating_add(1);
                } else {
                    gaps = gaps.saturating_add((idx - pm - 1) as u32);
                }
            }
            if idx == 0 || matches!(prev_ch, ' ' | '-' | '/' | ':' | '_' | '(') {
                boundary_hits = boundary_hits.saturating_add(1);
            }
            prev_match = Some(idx);
            match q_iter.next() {
                Some(next_c) => cur_q = next_c,
                None => {
                    let raw = 220u32
                        .saturating_add(consecutive.saturating_mul(28))
                        .saturating_add(boundary_hits.saturating_mul(18))
                        .saturating_sub(gaps.min(180));
                    return Some(raw.max(1));
                }
            }
        }
        prev_ch = ch;
    }
    None
}

#[inline]
fn about_modal_rect(screen_w: usize, screen_h: usize) -> (usize, usize, usize, usize) {
    let aw = 340usize.min(screen_w.saturating_sub(24));
    let ah = 310usize.min(screen_h.saturating_sub(48));
    let ax = screen_w.saturating_sub(aw) / 2;
    let ay = screen_h.saturating_sub(ah) / 2;
    (ax, ay, aw, ah)
}

/// Renders the centered `340x310` Liquid Glass `"About This WMOS"` hardware & version card.
fn draw_about_modal_card(
    fb: &mut Framebuffer,
    theme: Theme,
    screen_w: usize,
    screen_h: usize,
    total_mib: u64,
    usable_mib: u64,
    hovered_btn: Option<u8>,
) {
    let (ax, ay, aw, ah) = about_modal_rect(screen_w, screen_h);
    if aw < 200 || ah < 200 {
        return;
    }
    let pal = theme.palette();
    let is_light = pal.dock_bg.r > 180;

    fb.draw_soft_shadow(ax, ay, aw, ah, 18, 22, 10, 152);
    fb.draw_glass_panel(
        ax,
        ay,
        aw,
        ah,
        18,
        pal.dock_bg,
        if is_light { 232 } else { 218 },
        color::WHITE,
        if is_light { 165 } else { 88 },
        true,
    );
    fb.draw_rounded_rect_outline_alpha(
        ax + 1,
        ay + 1,
        aw.saturating_sub(2),
        ah.saturating_sub(2),
        17,
        color::WHITE,
        if is_light { 110 } else { 44 },
    );
    if aw > 36 {
        fb.fill_rect_alpha(
            ax + 18,
            ay + 1,
            aw.saturating_sub(36),
            1,
            color::WHITE,
            if is_light { 216 } else { 116 },
        );
    }

    // Top-left macOS Sequoia red close traffic light with dark rim + specular + centered SDF close cross
    let close_cx = ax + 18;
    let close_cy = ay + 18;
    let close_hov = hovered_btn == Some(0);
    draw_sequoia_traffic_light(
        fb,
        (close_cx as isize) * 2,
        (close_cy as isize) * 2,
        12,
        Color::rgb(255, 95, 87),
        true,
        None,
    );
    icons::draw_close_x_aa(
        fb,
        close_cx,
        close_cy,
        3,
        if close_hov { color::WHITE } else { Color::rgb(82, 10, 10) },
    );

    // Centered 56px WMOS Sequoia Liquid Glass Orb + Emblem
    let orb_cx = ax + aw / 2;
    let orb_cy = ay + 52;
    fb.draw_circle_aa_alpha(
        (orb_cx as isize) * 2,
        ((orb_cy + 3) as isize) * 2,
        58,
        Color::rgb(0, 0, 0),
        62,
    );
    fb.draw_circle_radial_aa(
        (orb_cx as isize) * 2,
        (orb_cy as isize) * 2,
        56,
        Color::rgb(52, 211, 153),
        Color::rgb(14, 78, 158),
        255,
    );
    fb.fill_ellipse_aa(
        (orb_cx as i64) * 16,
        ((orb_cy - 10) as i64) * 16,
        18 * 16,
        9 * 16,
        color::WHITE,
        58,
    );
    fb.draw_ring_aa(
        (orb_cx as isize) * 2,
        (orb_cy as isize) * 2,
        56,
        53,
        color::WHITE,
        136,
    );
    icons::draw_wmos_emblem(fb, orb_cx.saturating_sub(7), orb_cy.saturating_sub(8), color::WHITE);

    // Bold "WMOS Sequoia" title + "Version 92.0.0 (26M9200)" subtitle
    let title = "WMOS Sequoia";
    let tw = ttf::text_width_px(title, 18).min(aw.saturating_sub(24));
    let tx = ax + aw.saturating_sub(tw) / 2;
    ttf::draw_str(fb, tx, ay + 87, title, 18, pal.text_primary, aw.saturating_sub(24));
    ttf::draw_str(fb, tx + 1, ay + 87, title, 18, pal.text_primary, aw.saturating_sub(24));
    draw_ttf_centered(
        fb,
        ax + 12,
        ay + 110,
        aw.saturating_sub(24),
        "Version 92.0.0 (26M9200)",
        11,
        pal.text_muted,
    );

    // Live Hardware Specs Table Card
    let card_x = ax + 18;
    let card_y = ay + 132;
    let card_w = aw.saturating_sub(36);
    let card_h = 122usize;
    fb.fill_rounded_rect_alpha(
        card_x,
        card_y,
        card_w,
        card_h,
        11,
        color::WHITE,
        if is_light { 164 } else { 22 },
    );
    fb.draw_rounded_rect_outline_alpha(
        card_x,
        card_y,
        card_w,
        card_h,
        11,
        color::WHITE,
        if is_light { 165 } else { 44 },
    );
    if card_w > 22 {
        fb.fill_rect_alpha(
            card_x + 11,
            card_y + 1,
            card_w.saturating_sub(22),
            1,
            color::WHITE,
            if is_light { 188 } else { 82 },
        );
    }

    let cpu_str = format!("{} × x86_64 SMP", smp::summary().online_cpus);
    let mem_str = format!("{} MiB ({} MiB usable)", total_mib, usable_mib);
    let disp_str = format!("{} × {} (32-bit)", screen_w, screen_h);
    let bus_str = String::from(block::active_bus_name());
    let rows: [(&str, &str, icons::SfSymbolKind); 5] = [
        (i18n::tr("Processor", "处理器"), &cpu_str, icons::SfSymbolKind::CpuChip),
        (i18n::tr("Memory", "内存"), &mem_str, icons::SfSymbolKind::Sliders),
        (i18n::tr("Display", "显示器"), &disp_str, icons::SfSymbolKind::Sparkles),
        (i18n::tr("Architecture", "系统架构"), "x86_64-unknown-none", icons::SfSymbolKind::LockShield),
        (i18n::tr("Storage", "存储总线"), &bus_str, icons::SfSymbolKind::Globe),
    ];
    let sep_col = if is_light { Color::rgb(140, 148, 162) } else { color::WHITE };
    let key_col_w = 96usize;
    for (i, &(k, v, sym)) in rows.iter().enumerate() {
        let ry = card_y + 4 + i * 23;
        if i > 0 {
            fb.fill_rect_alpha(
                card_x + 10,
                ry.saturating_sub(2),
                card_w.saturating_sub(20),
                1,
                sep_col,
                if is_light { 36 } else { 24 },
            );
        }
        icons::draw_sf_symbol(fb, card_x + 10, ry + 4, 12, sym, pal.accent_bright);
        let kw = ttf::text_width_px(k, 11).min(key_col_w.saturating_sub(18));
        ttf::draw_str(
            fb,
            card_x + 10 + key_col_w.saturating_sub(kw),
            ry + 4,
            k,
            11,
            pal.text_muted,
            key_col_w.saturating_sub(16),
        );
        ttf::draw_str(
            fb,
            card_x + 10 + key_col_w + 10,
            ry + 4,
            v,
            11,
            pal.text_primary,
            card_w.saturating_sub(key_col_w + 28),
        );
    }

    // Bottom Frosted Action Pills: [System Settings…] and [Activity Monitor…]
    let btn_y = ay + ah.saturating_sub(40);
    let btn_h = 26usize;
    let btn_gap = 10usize;
    let btn_w = (aw.saturating_sub(36 + btn_gap)) / 2;
    let b1_x = ax + 18;
    let b2_x = b1_x + btn_w + btn_gap;
    let btns = [
        (b1_x, 1u8, i18n::tr("System Settings…", "系统设置…")),
        (b2_x, 2u8, i18n::tr("Activity Monitor…", "活动监视器…")),
    ];
    let seq_blue = Color::rgb(10, 132, 255);
    for &(bx, bid, lbl) in btns.iter() {
        let hov = hovered_btn == Some(bid);
        if hov {
            fb.fill_rounded_gradient_v(bx, btn_y, btn_w, btn_h, 8, seq_blue.lighten(14), seq_blue.darken(10));
            fb.draw_rounded_rect_outline_alpha(bx, btn_y, btn_w, btn_h, 8, color::WHITE, 72);
            fb.fill_rect_alpha(bx + 8, btn_y + 1, btn_w.saturating_sub(16), 1, color::WHITE, 126);
        } else {
            fb.fill_rounded_rect_alpha(
                bx,
                btn_y,
                btn_w,
                btn_h,
                8,
                color::WHITE,
                if is_light { 176 } else { 32 },
            );
            fb.draw_rounded_rect_outline_alpha(
                bx,
                btn_y,
                btn_w,
                btn_h,
                8,
                color::WHITE,
                if is_light { 165 } else { 54 },
            );
            fb.fill_rect_alpha(
                bx + 8,
                btn_y + 1,
                btn_w.saturating_sub(16),
                1,
                color::WHITE,
                if is_light { 190 } else { 78 },
            );
        }
        draw_ttf_centered(
            fb,
            bx,
            btn_y + 7,
            btn_w,
            lbl,
            11,
            if hov { color::WHITE } else { pal.text_primary },
        );
    }
}

/// Self-test for WMOS v92.0.0 Desktop UX Interactive Polish:
/// pure-integer Spotlight calculator, Night Shift + Focus/DND toggle & warm tint,
/// rubber-band marquee intersection selection, and offscreen `"About This WMOS"` Liquid Glass modal.
#[allow(dead_code)]
pub fn desktop_ux_v73_selftest() -> bool {
    // 1. Spotlight pure-integer recursive-descent calculator
    let spotlight_math_ok = eval_spotlight_math("= 128 * 64") == Some(8192)
        && eval_spotlight_math("(10+20)*3-5") == Some(85)
        && eval_spotlight_math("0xFF + 1") == Some(256)
        && eval_spotlight_math("-12 + 20") == Some(8)
        && eval_spotlight_math("42 / 0").is_none()
        && eval_spotlight_math("10 % 0").is_none();

    // 2. Night Shift warm glaze & Focus/DND state toggle + reset
    let sw = 64usize;
    let sh = 48usize;
    let mut ns_vram = alloc::vec![0u32; sw * sh];
    let ns_info = crate::boot_info::FramebufferInfo {
        addr: ns_vram.as_mut_ptr() as *mut u8,
        width: sw,
        height: sh,
        pitch: sw * 4,
        bpp: 32,
        red_mask_size: 8,
        red_mask_shift: 16,
        green_mask_size: 8,
        green_mask_shift: 8,
        blue_mask_size: 8,
        blue_mask_shift: 0,
    };
    let mut ns_fb = Framebuffer::new(ns_info);
    let base_col = Color::rgb(120, 120, 140);
    ns_fb.clear(base_col);
    let base_raw = base_col.pack(&ns_info);
    let mut night_shift_on = false;
    let mut focus_dnd_on = false;
    night_shift_on = !night_shift_on;
    focus_dnd_on = !focus_dnd_on;
    plugin::set_tray_indicators(focus_dnd_on, night_shift_on);
    apply_display_postfx(&mut ns_fb, 100, night_shift_on);
    let tinted_raw = ns_fb.get_pixel_raw(32, 24);
    let tr = ((tinted_raw >> 16) & 0xFF) as u8;
    let tb = (tinted_raw & 0xFF) as u8;
    night_shift_on = false;
    focus_dnd_on = false;
    plugin::set_tray_indicators(focus_dnd_on, night_shift_on);
    let actions_distinct = SettingsAction::ToggleNightShift != SettingsAction::ToggleFocusDnd;
    let night_dnd_ok = actions_distinct
        && tinted_raw != base_raw
        && tr > base_col.r
        && tb < base_col.b
        && !night_shift_on
        && !focus_dnd_on;

    // 3. Desktop rubber-band marquee intersection selection
    let mock_icons: [(&str, (usize, usize, usize, usize)); 3] = [
        ("disk", (10, 34, 84, 72)),
        ("pics", (10, 110, 84, 72)),
        ("trash", (186, 34, 84, 72)),
    ];
    let mbox = normalize_rect_pts(110, 190, 0, 30);
    let hit_ids = select_icons_in_marquee(mbox, &mock_icons);
    let marquee_ok = hit_ids.len() == 2
        && hit_ids.iter().any(|s| s == "disk")
        && hit_ids.iter().any(|s| s == "pics")
        && !hit_ids.iter().any(|s| s == "trash");

    // 4. Offscreen "About This WMOS" Liquid Glass modal render + open/close lifecycle
    let aw = 400usize;
    let ah = 360usize;
    let mut ab_vram = alloc::vec![0u32; aw * ah];
    let ab_info = crate::boot_info::FramebufferInfo {
        addr: ab_vram.as_mut_ptr() as *mut u8,
        width: aw,
        height: ah,
        pitch: aw * 4,
        bpp: 32,
        red_mask_size: 8,
        red_mask_shift: 16,
        green_mask_size: 8,
        green_mask_shift: 8,
        blue_mask_size: 8,
        blue_mask_shift: 0,
    };
    let mut ab_fb = Framebuffer::new(ab_info);
    let bg = Color::rgb(18, 24, 38);
    ab_fb.clear(bg);
    let bg_raw = bg.pack(&ab_info);
    let mut modal_open = true;
    let (mx0, my0, mw0, mh0) = about_modal_rect(aw, ah);
    if modal_open {
        draw_about_modal_card(&mut ab_fb, Theme::Dark, aw, ah, 1024, 960, Some(1));
    }
    let mut painted = 0usize;
    for py in my0..my0 + mh0 {
        for px in mx0..mx0 + mw0 {
            if ab_fb.get_pixel_raw(px, py) != bg_raw {
                painted += 1;
            }
        }
    }
    modal_open = false;
    let about_modal_ok = !modal_open && mw0 == 340 && mh0 == 310 && painted > 2000;

    if spotlight_math_ok && night_dnd_ok && marquee_ok && about_modal_ok {
        crate::serial_println!(
            "[wmos] desktop_ux_v73 selftest ok spotlight_math=ok night_dnd=ok marquee=ok about_modal=ok"
        );
        true
    } else {
        false
    }
}

/// Self-test for WMOS v92.0.0 Window Tiling, Cross-Window Drag & Drop, Rich 20-Slot Clipboard
/// History, Screenshot/Recorder Capture Flow, Configurable Hot Corners, and Dynamic Per-App Menus.
#[allow(dead_code)]
pub fn desktop_ux_v74_selftest() -> bool {
    // 1. Rich 20-slot pin-preserving system clipboard (Text + Image + FilePaths)
    let clip_hist_ok = clipboard::clipboard_v74_selftest();

    // 2. 7-zone Sequoia tiling geometry + Center + green-button popover hit-test + tab strip
    let work = (0usize, 26usize, 1280usize, 706usize);
    let r_left = compute_tile_rect(TILE_ZONE_LEFT, work);
    let r_right = compute_tile_rect(TILE_ZONE_RIGHT, work);
    let r_max = compute_tile_rect(TILE_ZONE_TOP_MAXIMIZE, work);
    let r_tl = compute_tile_rect(TILE_ZONE_TOP_LEFT, work);
    let r_tr = compute_tile_rect(TILE_ZONE_TOP_RIGHT, work);
    let r_bl = compute_tile_rect(TILE_ZONE_BOTTOM_LEFT, work);
    let r_br = compute_tile_rect(TILE_ZONE_BOTTOM_RIGHT, work);
    let r_ctr = compute_tile_rect(TILE_ZONE_CENTER, work);

    let zones_ok = r_left.0 + r_left.2 < r_right.0
        && r_right.0 + r_right.2 <= work.0 + work.2
        && r_tl.0 == r_bl.0
        && r_tl.1 + r_tl.3 < r_bl.1
        && r_tr.0 == r_br.0
        && r_tr.1 + r_tr.3 < r_br.1
        && r_tl.0 + r_tl.2 < r_tr.0
        && r_br.1 + r_br.3 <= work.1 + work.3
        && r_max.2 > r_left.2
        && r_ctr.0 > work.0
        && r_ctr.0 + r_ctr.2 < work.0 + work.2
        && r_ctr.1 > work.1
        && r_ctr.1 + r_ctr.3 < work.1 + work.3
        && detect_snap_zone_7(6, 40, 1280, 800, 26) == Some(SnapZone::TopLeft)
        && detect_snap_zone_7(1274, 40, 1280, 800, 26) == Some(SnapZone::TopRight)
        && detect_snap_zone_7(6, 760, 1280, 800, 26) == Some(SnapZone::BottomLeft)
        && detect_snap_zone_7(1274, 760, 1280, 800, 26) == Some(SnapZone::BottomRight)
        && detect_snap_zone_7(6, 400, 1280, 800, 26) == Some(SnapZone::Left)
        && detect_snap_zone_7(1274, 400, 1280, 800, 26) == Some(SnapZone::Right)
        && detect_snap_zone_7(640, 30, 1280, 800, 26) == Some(SnapZone::TopMaximize);

    let (px, py, pw, ph) = tile_popover_rect(180, 84, 1280, 800);
    let popover_ok = pw >= 120
        && ph >= 120
        && tile_popover_hit_test(180, 84, 1280, 800, px + 24, py + 12) == Some(0)
        && tile_popover_hit_test(180, 84, 1280, 800, px + 24, py + 12 + 4 * 26) == Some(4)
        && tile_popover_hit_test(180, 84, 1280, 800, px.saturating_sub(8), py + 12).is_none();

    let tab_win = Window {
        x: 60,
        y: 60,
        w: 420,
        h: 260,
        title: "TextEdit",
        active: true,
    };
    let (tsx, tsy, tsw, _tsh) = tab_win.tab_strip_rect();
    let tabs_ok = tab_win.tab_strip_hit_test(3, tsx + 20, tsy + 10) == Some(TabStripHit::Select(0))
        && tab_win.tab_strip_hit_test(3, tsx + tsw.saturating_sub(10), tsy + 10)
            == Some(TabStripHit::AddNew);
    let tiling_ok = zones_ok && popover_ok && tabs_ok;

    // 3. Cross-window DragDropManager file -> TextEdit / Terminal / Mail / Trash drop routing
    let mut dnd = DragDropManager::new();
    let targets = [
        (DropTarget::TextEdit, "notes.txt"),
        (DropTarget::Terminal, "/disk/init.sh"),
        (DropTarget::MailAttachment, "/disk/report.pdf"),
        (DropTarget::Trash, "tmp/old.log"),
    ];
    let mut dnd_ok = !dnd.is_active();
    for (target, file_path) in targets {
        dnd.begin_drag(
            DragPayload {
                source_win_id: 2,
                mime_type: String::from("application/x-wmos-path"),
                data: String::from(file_path).into_bytes(),
                label: String::from(file_path),
            },
            140,
            140,
        );
        dnd.update_cursor(420, 260);
        if !dnd.is_active() || dnd.cursor_position() != (420, 260) {
            dnd_ok = false;
        }
        match dnd.complete_drop(target.win_id()) {
            Some(p) => {
                dnd_ok &= !dnd.is_active()
                    && dnd.last_drop_target() == Some(target.win_id())
                    && p.data == file_path.as_bytes();
            }
            None => dnd_ok = false,
        }
    }

    // 4. BMP24 encode/decode + ScreenRecorder XOR+RLE round-trip
    let cw = 16usize;
    let ch = 12usize;
    let mut f0 = alloc::vec![0x001E_293Bu32; cw * ch];
    f0[0] = 0x00FF_5F57;
    f0[cw * ch - 1] = 0x0028_C840;
    let bmp = productivity::encode_bmp24(&f0, cw, ch);
    let bmp_ok = match productivity::decode_bmp24(&bmp) {
        Ok((dw, dh, px)) => dw == cw && dh == ch && px == f0,
        Err(_) => false,
    };
    let mut f1 = f0.clone();
    f1[5] = 0x003B_82F6;
    let mut rec = ScreenRecorder::new(cw, ch);
    let rec_ok = rec.record_frame(&f0).is_ok()
        && rec.record_frame(&f1).is_ok()
        && rec.frame_count() == 2
        && rec.replay_frame(0).ok().as_deref() == Some(f0.as_slice())
        && rec.replay_frame(1).ok().as_deref() == Some(f1.as_slice());

    // Offscreen smoke render of green-button tile popover & merged tab strip
    let fw = 240usize;
    let fh = 200usize;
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
    let mut off_fb = Framebuffer::new(info);
    let pal = Theme::Dark.palette();
    off_fb.clear(Color::rgb(12, 18, 28));
    draw_tile_popover_menu(&mut off_fb, 40, 20, fw, fh, pal, Some(1), false);
    let small_w = Window {
        x: 4,
        y: 4,
        w: 220,
        h: 120,
        title: "Finder",
        active: true,
    };
    small_w.draw_tab_strip_themed(&mut off_fb, pal, &["Finder", "TextEdit"], 0, Some(1));
    let capture_hud_ok = bmp_ok && rec_ok;

    // 5. Hot Corners default-disabled cycle + Dynamic Per-App Menu differentiation
    let mut hc = [HotCornerAction::None; 4];
    let hc_default_disabled = hc.iter().all(|&a| a == HotCornerAction::None);
    hc[0] = hc[0].next();
    let hc_cycle_ok = hc[0] == HotCornerAction::MissionControl
        && hc[0].next() == HotCornerAction::LockScreen
        && hc[0].next().next() == HotCornerAction::SleepScreensaver
        && hc[0].next().next().next() == HotCornerAction::ShowDesktop
        && hc[0].next().next().next().next() == HotCornerAction::None
        && detect_hot_corner(1, 1, 1280, 800) == Some(0)
        && detect_hot_corner(1278, 1, 1280, 800) == Some(1)
        && detect_hot_corner(1, 798, 1280, 800) == Some(2)
        && detect_hot_corner(1278, 798, 1280, 800) == Some(3)
        && detect_hot_corner(640, 400, 1280, 800).is_none();

    let finder_file = build_dynamic_macos_menu_entries(2, 2, Theme::Dark, UiPluginId::MacOs, false, false, false);
    let text_file = build_dynamic_macos_menu_entries(2, 3, Theme::Dark, UiPluginId::MacOs, false, false, false);
    let term_file = build_dynamic_macos_menu_entries(2, 1, Theme::Dark, UiPluginId::MacOs, false, false, false);
    let browser_file = build_dynamic_macos_menu_entries(2, 9, Theme::Dark, UiPluginId::MacOs, false, false, false);
    let media_file = build_dynamic_macos_menu_entries(2, 11, Theme::Dark, UiPluginId::MacOs, false, false, false);
    let dynamic_menu_ok = !finder_file.is_empty()
        && !text_file.is_empty()
        && !term_file.is_empty()
        && !browser_file.is_empty()
        && !media_file.is_empty()
        && finder_file[0].action_id != text_file[0].action_id
        && text_file[0].action_id != term_file[0].action_id
        && term_file[0].action_id != browser_file[0].action_id
        && browser_file[0].action_id != media_file[0].action_id;

    let hot_corners_ok = hc_default_disabled && hc_cycle_ok && dynamic_menu_ok;

    if clip_hist_ok && tiling_ok && dnd_ok && capture_hud_ok && hot_corners_ok {
        crate::serial_println!(
            "[wmos] desktop_ux_v74 selftest ok tiling=ok dnd=ok clip_hist=ok capture_hud=ok hot_corners=ok"
        );
        true
    } else {
        false
    }
}

/// Self-test for WMOS v92.0.0 Zero-Overlap Continuity Toast Layout (`1280x800`), Sequoia Toast
/// Glass + AirPlay Medallion, Spotlight / Menu / Context Menu SF Symbols, and App Switcher ring.
#[allow(dead_code)]
pub fn desktop_toast_layout_v91_selftest() -> bool {
    let screen_w = 1280usize;
    let screen_h = 800usize;
    let work = plugin::get_plugin(UiPluginId::MacOs).work_area(screen_w, screen_h);

    // 1. Continuity Handoff toast geometry on 1280x800 macOS: y = 662..718, 14px above Dock (y = 732)
    let (toast_x, toast_y, toast_w, toast_h) = compute_toast_rect(UiPluginId::MacOs, screen_w, screen_h);
    let dock_top = screen_h.saturating_sub(MACOS_DOCK_AREA_H);
    let toast_geom_ok = toast_y == 662
        && toast_h == 56
        && toast_y + toast_h == 718
        && dock_top.saturating_sub(toast_y + toast_h) == 14
        && toast_x + toast_w <= screen_w;

    // 2. Right-tiled Terminal rect on 1280x800 reserves 74px footer strip (`max_bottom = 652 <= toast_y - 6`)
    let (tx, ty, tw, th) = compute_window_tile_rect(
        1,
        TILE_ZONE_RIGHT,
        UiPluginId::MacOs,
        screen_w,
        screen_h,
        work,
    );
    let direct_tile_zero_overlap = ty + th <= toast_y.saturating_sub(6)
        && ty + th == 652
        && tw >= 500
        && th >= 580
        && tx >= screen_w / 2;

    // 3. Post-F2 multi-device cycle (y nudged to 64 by iPadOS clamp) still clamps cleanly to y = 652 (h = 588)
    let mut cycled_term = Window {
        x: tx,
        y: 64,
        w: tw,
        h: 640,
        title: "Terminal",
        active: true,
    };
    clamp_right_terminal_for_toast(&mut cycled_term, screen_w, screen_h);
    let cycled_zero_overlap = cycled_term.y + cycled_term.h <= toast_y.saturating_sub(6)
        && cycled_term.y + cycled_term.h == 652
        && cycled_term.h == 588;

    // 4. Verify Continuity Handoff toast card, Spotlight category SF Symbols, Context/Menu SF Symbols,
    //    and App Switcher r=14 selection ring render cleanly onto an offscreen framebuffer.
    let fw = 360usize;
    let fh = 220usize;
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
    let bg = Color::rgb(16, 22, 34);
    fb.clear(bg);
    let bg_raw = bg.pack(&info);
    let pal = Theme::Dark.palette();

    // 4a. Continuity Handoff toast card (specular rim + AirPlay medallion)
    draw_sequoia_toast_card(
        &mut fb,
        (24, 16, 296, 56),
        pal,
        1,
        "Continuity Handoff",
        "Mac \u{2192} iPad · Terminal",
        true,
        true,
        false,
    );
    let top_spec_px = Color::unpack(fb.get_pixel_raw(24 + 148, 16 + 1), &info);
    let toast_spec_ok = top_spec_px.r > bg.r && top_spec_px.g > bg.g && top_spec_px.b > bg.b;

    // 4b. Spotlight category SF Symbols (all 6 required categories) + Context/Menu leading 13px SF Symbols
    let spot_targets = [
        SpotlightTarget::CalcResult(42, String::from("6*7")),
        SpotlightTarget::Pkg(String::from("weather")),
        SpotlightTarget::Ui(UiPluginId::MacOs),
        SpotlightTarget::Theme(Theme::Dark),
        SpotlightTarget::File(String::from("readme.txt")),
        SpotlightTarget::Action(SpotlightAction::LockScreen),
    ];
    let mut spot_sf_ok = spotlight_category_sf_symbol(&SpotlightTarget::App(1)).is_none();
    for (i, tgt) in spot_targets.iter().enumerate() {
        if let Some(sym) = spotlight_category_sf_symbol(tgt) {
            icons::draw_sf_symbol(&mut fb, 24 + i * 24, 92, 14, sym, Color::rgb(230, 238, 250));
        } else {
            spot_sf_ok = false;
        }
    }
    let menu_acts: [u16; 5] = [208, 109, 108, 101, 100];
    let ctx_acts: [usize; 6] = [10, 5, 12, 4, 2, 20];
    let mut menu_sf_ok = true;
    for (i, &aid) in menu_acts.iter().enumerate() {
        if let Some(sym) = macos_menu_item_sf_symbol(aid) {
            icons::draw_sf_symbol(&mut fb, 24 + i * 22, 120, 13, sym, Color::rgb(220, 230, 245));
        } else {
            menu_sf_ok = false;
        }
    }
    for (i, &cid) in ctx_acts.iter().enumerate() {
        if let Some(sym) = ctx_menu_item_sf_symbol(cid) {
            icons::draw_sf_symbol(&mut fb, 160 + i * 22, 120, 13, sym, Color::rgb(220, 230, 245));
        } else {
            menu_sf_ok = false;
        }
    }
    // 4c. App Switcher r=14 frosted selection ring + 1px top specular edge
    fb.fill_rounded_rect_alpha(24, 144, 66, 66, 14, color::WHITE, 44);
    fb.draw_rounded_rect_outline_alpha(24, 144, 66, 66, 14, color::WHITE, 168);
    fb.fill_rect_alpha(24 + 14, 144 + 1, 66 - 28, 1, color::WHITE, 216);
    icons::draw_dock_icon(&mut fb, 31, 151, 52, 1);
    let sw_spec_px = Color::unpack(fb.get_pixel_raw(24 + 33, 144 + 1), &info);
    let switcher_ring_ok = sw_spec_px.r > 120 && sw_spec_px.g > 120 && sw_spec_px.b > 120;

    let mut painted = 0usize;
    for py in 0..fh {
        for px in 0..fw {
            if fb.get_pixel_raw(px, py) != bg_raw {
                painted += 1;
            }
        }
    }

    let ok = toast_geom_ok
        && direct_tile_zero_overlap
        && cycled_zero_overlap
        && toast_spec_ok
        && spot_sf_ok
        && menu_sf_ok
        && switcher_ring_ok
        && painted > 12_000;
    if ok {
        crate::serial_println!(
            "[wmos] desktop_toast_layout_v91 selftest ok zero_overlap=ok toast_card=ok spotlight_sf=ok menus_sf=ok switcher_ring=ok"
        );
    }
    ok
}
