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
use crate::gfx::apps::{
    AppStoreAction, AppStoreApp, CalculatorApp, FilesAction, FilesApp, IotApp, NotepadApp,
    PaintAction, PaintApp, SettingsAction, SettingsApp,
};
use crate::gfx::browser::{BrowserAction, BrowserApp};
use crate::gfx::calendar::{self, CalendarApp};
use crate::gfx::chat::{ChatAction, ChatApp};
use crate::gfx::clipboard;
use crate::gfx::color::{self, Color, Theme, ThemePalette};
use crate::gfx::fb::Framebuffer;
use crate::gfx::ime::PinyinIme;
use crate::gfx::{font, i18n, icons, ttf};
use crate::gfx::kiosk;
use crate::gfx::media;
use crate::gfx::player::{MediaPlayerApp, NowPlayingInfo, PlayerAction};
use crate::gfx::plugin::{
    self, APP_COUNT, ChromeHit, IPADOS_STATUS_H, IOS_STATUS_H, MACOS_DOCK_AREA_H,
    MACOS_MENU_BAR_H, TAB_LABELS, UiChromeContext, UiPluginId,
};
use crate::gfx::shortcuts::{self, DesktopShortcut, ShortcutTarget};
use crate::gfx::ui::{
    BORDER_W, CURSOR_H, CURSOR_W, CursorLayer, StackBuf, Window, WindowButton, draw_progress_bar,
};
use crate::gfx::vkb::{VirtualKeyboard, VkbHit};
use crate::gfx::wallpaper;
use crate::iot;
use crate::license;
use crate::mem::{heap, pmm};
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
}

#[derive(Clone, Copy)]
struct ResizeState {
    win_idx: usize,
    start_mx: usize,
    start_my: usize,
    orig_w: usize,
    orig_h: usize,
}

const CTX_MENU_ITEM_H: usize = 26;
const CTX_MENU_PAD_Y: usize = 6;
const CTX_MENU_WIDTH: usize = 196;

/// Target category for the frosted Liquid Glass right-click context menu.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ContextMenuKind {
    Desktop,
    WindowText,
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
}

/// Classifies a file path by extension to its default WMOS desktop application.
pub fn classify_file_assoc(path: &str) -> FileAssoc {
    let ext = media::file_ext_lower(path);
    match ext.as_str() {
        "jpg" | "jpeg" | "png" | "bmp" | "gif" | "tga" | "ppm" => FileAssoc::Paint,
        "mp3" | "mp4" | "wav" | "avi" | "mkv" | "mov" | "m4v" | "webm" | "flac" | "ogg"
        | "m4a" | "aac" | "opus" => FileAssoc::Media,
        "html" | "htm" => FileAssoc::Chrome,
        "txt" | "md" | "c" | "h" | "rs" | "cfg" | "json" | "log" | "sh" => FileAssoc::Notes,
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
    if source.ends_with("sequoia_4k.jpg") {
        "sequoia_4k"
    } else if source.ends_with("sonoma.bmp") {
        "sonoma"
    } else if source.ends_with("aurora.bmp") {
        "aurora"
    } else if source.ends_with("ios18_silk.jpg") {
        "silk"
    } else if source.ends_with("sequoia.bmp") {
        "sequoia"
    } else if source.ends_with("ocean.bmp") {
        "ocean"
    } else if source.ends_with("cupertino.png") {
        "cupertino"
    } else if source.ends_with("alpine_sunset.jpg") {
        "alpine"
    } else {
        source
    }
}

#[derive(Clone)]
struct IconDragState {
    id: String,
}

#[derive(Clone)]
enum SpotlightTarget {
    App(usize),
    Pkg(String),
    Ui(UiPluginId),
    Theme(Theme),
    Wallpaper(String),
    File(String),
}

struct SpotlightMatch {
    label: String,
    kind: &'static str,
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
    spotlight_open: bool,
    spotlight_query: String,
    control_center_open: bool,
    notif_center_open: bool,
    superdev_open: bool,
    mission_control_open: bool,
    active_space: usize,
    space_vis: [[WindowVis; WIN_COUNT]; 4],
    volume_hud_until: u64,
    notif_history: Vec<(String, String, String)>,
    launchpad_open: bool,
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
    vkb: VirtualKeyboard,
    ime: PinyinIme,
    touch_swipe_start: Option<(usize, usize)>,
    brightness_pct: u8,
    continuity_on: bool,
    last_hovered_dock: Option<usize>,
    toast: Option<(String, String, u64)>,
    calc_kbd_focused: bool,
    selected_icon: Option<String>,
    last_icon_click: Option<(String, u64)>,
    icon_drag: Option<IconDragState>,
    ctx_menu: ContextMenuState,
    desktop_revealed: bool,
    pre_reveal_vis: [WindowVis; WIN_COUNT],
    next_desk_note_id: usize,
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
            spotlight_open: false,
            spotlight_query: String::new(),
            control_center_open: false,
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
            vkb: VirtualKeyboard::new(),
            ime: PinyinIme::new(),
            touch_swipe_start: None,
            brightness_pct: 100,
            continuity_on: true,
            last_hovered_dock: None,
            toast: None,
            calc_kbd_focused: false,
            selected_icon: None,
            last_icon_click: None,
            icon_drag: None,
            ctx_menu: ContextMenuState::hidden(),
            desktop_revealed: false,
            pre_reveal_vis: init_vis,
            next_desk_note_id: 1,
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
        };

        desktop.sync_window_titles();
        desktop.apply_persisted_prefs();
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
        self.ctx_menu.dismiss();
        self.spotlight_open = false;
        self.control_center_open = false;
        self.notif_center_open = false;
        self.superdev_open = false;
        self.mission_control_open = false;
        self.launchpad_open = false;
        self.dynamic_island_expanded = false;
        self.ios_switcher_open = false;
        self.ipados_split_active = false;
        self.ipados_split_ratio_wide = false;
        self.ios_page = 0;
        self.ios_edit_mode = false;
        self.ios_edit_selected = None;
        self.touch_swipe_start = None;
        self.last_hovered_dock = None;
        self.ios_home_active = id == UiPluginId::Ios;
        self.drag = None;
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
                "{} -> {} · {}",
                short_dev(prev),
                short_dev(id),
                plugin::short_app_label(active_idx)
            );
            self.notify(title, &body);
        }

        let w = self.fb.width();
        let h = self.fb.height();
        let work_rect = plugin::get_plugin(id).work_area(w, h);
        let (_, new_defaults) = compute_initial_windows(work_rect);
        self.default_rects = new_defaults;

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
        for i in 0..WIN_COUNT {
            if self.maximized[i] {
                let pad = 4usize;
                self.wins[i].x = wx + pad;
                self.wins[i].y = wy + pad;
                self.wins[i].w = ww.saturating_sub(pad * 2).max(160);
                self.wins[i].h = wh.saturating_sub(pad * 2).max(120);
            } else {
                let mut nw = self.wins[i].w.min(ww.saturating_sub(8)).max(160);
                let mut nh = self.wins[i].h.min(wh.saturating_sub(8)).max(120);
                if nw > ww {
                    nw = ww;
                }
                if nh > wh {
                    nh = wh;
                }
                let max_x = wx + ww.saturating_sub(nw);
                let max_y = wy + wh.saturating_sub(nh);
                self.wins[i].w = nw;
                self.wins[i].h = nh;
                self.wins[i].x = self.wins[i].x.clamp(wx, max_x.max(wx));
                self.wins[i].y = self.wins[i].y.clamp(wy, max_y.max(wy));
            }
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
                    match crate::auth::unlock_with_password(&self.lock_password) {
                        Ok(()) => {
                            self.lock_password.clear();
                            self.lock_error = None;
                        }
                        Err(msg) => {
                            self.lock_password.clear();
                            self.lock_error = Some(String::from(msg));
                        }
                    }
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
            self.launchpad_open = !self.launchpad_open;
            if self.launchpad_open {
                self.menu_open = None;
                self.spotlight_open = false;
                self.control_center_open = false;
                self.ios_switcher_open = false;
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
                self.switch_next_window();
            }
            return;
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
                self.menu_open = None;
                self.control_center_open = false;
                self.launchpad_open = false;
                self.ios_switcher_open = false;
            }
            self.redraw_full_with_cursor();
            return;
        }
        if ev == KeyEvent::Escape
            && (self.ctx_menu.visible
                || self.launchpad_open
                || self.control_center_open
                || self.notif_center_open
                || self.superdev_open
                || self.mission_control_open
                || self.ios_switcher_open
                || self.ios_edit_mode
                || self.dynamic_island_expanded
                || self.vkb.visible)
        {
            self.ctx_menu.dismiss();
            self.launchpad_open = false;
            self.control_center_open = false;
            self.notif_center_open = false;
            self.superdev_open = false;
            self.mission_control_open = false;
            self.ios_switcher_open = false;
            self.ios_edit_mode = false;
            self.ios_edit_selected = None;
            self.dynamic_island_expanded = false;
            if self.vkb.visible {
                self.vkb.set_visible(false);
            }
            self.redraw_full_with_cursor();
            return;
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
                    self.redraw_full_with_cursor();
                }
                KeyEvent::Backspace => {
                    self.spotlight_query.pop();
                    self.redraw_full_with_cursor();
                }
                KeyEvent::Enter => {
                    self.activate_top_spotlight_match();
                }
                KeyEvent::Char(b) if (0x20..=0x7E).contains(&b) && self.spotlight_query.len() < 40 => {
                    self.spotlight_query.push(b as char);
                    self.redraw_full_with_cursor();
                }
                _ => {}
            }
            return;
        }

        if self.menu_open.is_some() && ev == KeyEvent::Escape {
            self.menu_open = None;
            self.redraw_full_with_cursor();
            return;
        }

        let (mx, my) = self.cursor.position();
        self.cursor.restore(&mut self.fb);

        if self.ui_plugin != UiPluginId::Terminal {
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
                if self.notepad.handle_key(ev) {
                    self.notepad
                        .render(&mut self.fb, &self.wins[3], self.last_cursor_blink);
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
                        self.paint.render(&mut self.fb, &self.wins[5]);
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
                                        &format!("{} -> {}", path, peer.name),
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
                } else if app_idx == 9 && self.browser.active_url() == "chrome://newtab" {
                    self.browser.focus_omnibox();
                } else if app_idx == 10 {
                    self.chat.sync_wan_input();
                } else if app_idx == 11 {
                    self.player.refresh_library();
                }
                self.ios_home_active = false;
                self.ios_switcher_open = false;
                self.open_and_focus(app_idx);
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
                self.cursor.save_and_draw(&mut self.fb, mx, my);
                self.fb
                    .present_rect(term_win.x, term_win.y, term_win.w, term_win.h);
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

        let (old_mx, old_my) = self.cursor.position();
        let mut need_full_redraw = false;
        let mut dirty_win: Option<usize> = None;

        if wheel != 0 && !self.spotlight_open && self.menu_open.is_none() {
            if self.ui_plugin == UiPluginId::Terminal {
                if self.terminal.scroll_by(wheel) {
                    need_full_redraw = true;
                }
            } else if let Some(top_idx) = self.topmost_open_hit(mx, my) {
                match top_idx {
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
                    _ => {}
                }
            }
        }

        if !left && prev_left {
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
                self.spotlight_open = false;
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
                        self.control_center_open = false;
                        self.notif_center_open = false;
                        need_full_redraw = true;
                    }
                    ChromeHit::SpotlightToggle => {
                        self.menu_open = None;
                        self.control_center_open = false;
                        self.notif_center_open = false;
                        self.ios_switcher_open = false;
                        self.spotlight_open = !self.spotlight_open;
                        self.spotlight_query.clear();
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
                        if self.vis[idx] == WindowVis::Open && self.wins[idx].active {
                            self.minimize_window(idx);
                        } else {
                            self.launch_app_idx(idx);
                        }
                        need_full_redraw = true;
                    }
                    _ => {
                        if crate::auth::is_locked() {
                            self.draw_lock_screen_overlay();
                            return;
                        }

                        if self.menu_open.is_some() {
                            self.menu_open = None;
                            need_full_redraw = true;
                        } else if self.ui_plugin == UiPluginId::Ios && self.ios_home_active {
                            if self.dynamic_island_expanded {
                                self.dynamic_island_expanded = false;
                                need_full_redraw = true;
                            }
                        } else if self.ui_plugin != UiPluginId::Terminal {
                            if crate::gfx::winsrv::handle_mouse_down(mx, my) {
                                need_full_redraw = true;
                            } else if let Some(idx) = self.topmost_open_hit(mx, my) {
                                if self.wins[idx].title_bar_hit_test(mx, my) {
                                    match self.wins[idx].button_hit_test(mx, my) {
                                        Some(WindowButton::Close) => {
                                            self.close_window(idx);
                                            need_full_redraw = true;
                                        }
                                        Some(WindowButton::Minimize) => {
                                            self.minimize_window(idx);
                                            need_full_redraw = true;
                                        }
                                        Some(WindowButton::Zoom) => {
                                            self.toggle_maximize(idx);
                                            need_full_redraw = true;
                                        }
                                        None => {
                                            if self.focus_window(idx) {
                                                need_full_redraw = true;
                                            }
                                            if !self.maximized[idx] {
                                                self.drag = Some(DragState {
                                                    win_idx: idx,
                                                    off_x: mx.saturating_sub(self.wins[idx].x),
                                                    off_y: my.saturating_sub(self.wins[idx].y),
                                                });
                                            }
                                        }
                                    }
                                } else if !self.maximized[idx] && self.wins[idx].resize_handle_hit_test(mx, my) {
                                    if self.focus_window(idx) {
                                        need_full_redraw = true;
                                    }
                                    self.resize = Some(ResizeState {
                                        win_idx: idx,
                                        start_mx: mx,
                                        start_my: my,
                                        orig_w: self.wins[idx].w,
                                        orig_h: self.wins[idx].h,
                                    });
                                } else {
                                    if self.focus_window(idx) {
                                        need_full_redraw = true;
                                    }
                                    match idx {
                                        2 => {
                                            let (changed, action) =
                                                self.finder.handle_mouse(&self.wins[2], mx, my, true);
                                            if let Some(act) = action {
                                                self.handle_files_action(act);
                                                need_full_redraw = true;
                                            } else if changed {
                                                dirty_win = Some(2);
                                            }
                                        }
                                        3 => {
                                            if self.notepad.handle_mouse(&self.wins[3], mx, my, true) {
                                                dirty_win = Some(3);
                                            }
                                        }
                                        4 => {
                                            self.calc_kbd_focused = true;
                                            if self.calc.handle_mouse(&self.wins[4], mx, my, true) {
                                                dirty_win = Some(4);
                                            }
                                        }
                                        5 => {
                                            let (changed, pact) =
                                                self.paint.handle_mouse(&self.wins[5], mx, my, true, right_down, true);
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
                                                self.store.handle_mouse(&self.wins[6], mx, my, true);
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
                                            if let Some(act) = self.settings.handle_mouse(&self.wins[7], mx, my, true) {
                                                match act {
                                                    SettingsAction::Redraw => {
                                                        dirty_win = Some(7);
                                                    }
                                                    SettingsAction::SetUiPlugin(pid) => {
                                                        self.set_ui_plugin(pid);
                                                        return;
                                                    }
                                                    SettingsAction::AutoDetectUi => {
                                                        let auto = UiPluginId::detect_for_display(
                                                            self.fb.width(),
                                                            self.fb.height(),
                                                        );
                                                        self.apply_ui_plugin_internal(auto, false);
                                                        Self::persist_pref("ui_plugin", "auto");
                                                        return;
                                                    }
                                                    SettingsAction::SetTheme(th) => {
                                                        self.set_theme(th);
                                                        return;
                                                    }
                                                    SettingsAction::SetWallpaper(preset) => {
                                                        let _ = self.set_wallpaper_and_persist(preset);
                                                        need_full_redraw = true;
                                                    }
                                                    SettingsAction::CycleWallpaperFit => {
                                                        let cur = wallpaper::info();
                                                        wallpaper::set_fit(cur.fit.next());
                                                        need_full_redraw = true;
                                                    }
                                                    SettingsAction::ToggleLocale => {
                                                        i18n::toggle();
                                                        Self::persist_pref("locale", if i18n::is_zh() { "zh-CN" } else { "en-US" });
                                                        self.sync_window_titles();
                                                        need_full_redraw = true;
                                                    }
                                                    SettingsAction::ToggleHttpd => {
                                                        httpd::set_enabled(!httpd::is_enabled());
                                                        need_full_redraw = true;
                                                    }
                                                    SettingsAction::ToggleVkb => {
                                                        self.vkb.toggle();
                                                        if self.ui_plugin == UiPluginId::Ios && !self.ios_home_active {
                                                            let active_idx = self.z_order[WIN_COUNT - 1];
                                                            self.sync_ios_window(active_idx);
                                                        }
                                                        need_full_redraw = true;
                                                    }
                                                    SettingsAction::ToggleContinuity => {
                                                        self.continuity_on = !self.continuity_on;
                                                        crate::serial_println!(
                                                            "[wmos] continuity enabled={}",
                                                            self.continuity_on
                                                        );
                                                        dirty_win = Some(7);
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
                                                        need_full_redraw = true;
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
                                                            &format!("MicroVM RAM -> {} MiB", next),
                                                        );
                                                        need_full_redraw = true;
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
                                                                self.notify(
                                                                    i18n::tr("A/B System OTA", "系统 A/B 更新"),
                                                                    e,
                                                                );
                                                            }
                                                        }
                                                        need_full_redraw = true;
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
                                                                self.notify(
                                                                    i18n::tr("A/B System OTA", "系统 A/B 更新"),
                                                                    e,
                                                                );
                                                            }
                                                        }
                                                        need_full_redraw = true;
                                                    }
                                                    SettingsAction::SetBrightness(pct) => {
                                                        let p = pct.clamp(40, 100);
                                                        self.brightness_pct = p;
                                                        crate::serial_println!("[wmos] display brightness={}", p);
                                                        need_full_redraw = true;
                                                    }
                                                    SettingsAction::SetVolume(pct) => {
                                                        audio::set_muted(false);
                                                        let actual = audio::set_volume(pct);
                                                        Self::persist_pref("volume", &format!("{}", actual));
                                                        self.show_volume_hud();
                                                        need_full_redraw = true;
                                                    }
                                                    SettingsAction::ToggleMute => {
                                                        let (_, muted, _) = audio::mixer_state();
                                                        audio::set_muted(!muted);
                                                        self.show_volume_hud();
                                                        need_full_redraw = true;
                                                    }
                                                    SettingsAction::PlayTestChime => {
                                                        let _ = audio::play_pcm(523, true);
                                                        dirty_win = Some(7);
                                                    }
                                                }
                                            }
                                        }
                                        8 => {
                                            if self.iot.handle_mouse(&self.wins[8], mx, my, true) {
                                                dirty_win = Some(8);
                                            }
                                        }
                                        9 => {
                                            let (changed, bact) =
                                                self.browser.handle_mouse(&self.wins[9], mx, my, true);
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
                                                self.chat.handle_mouse(&self.wins[10], mx, my, true);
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
                                                                    &format!("{} -> {}", path, peer.name),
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
                                            if self.calendar.handle_click(&self.wins[12], mx, my) {
                                                dirty_win = Some(12);
                                            }
                                        }
                                        _ => {}
                                    }
                                }
                            } else {
                                // Click landed on Desktop icon or bare Wallpaper area
                                self.calc_kbd_focused = false;
                                if let Some(sc) = self.hit_test_desktop_icon(mx, my) {
                                    let now = pit::ticks();
                                    let is_dbl = self.last_icon_click.as_ref().map_or(false, |(prev_id, pt)| {
                                        prev_id == &sc.id && now.wrapping_sub(*pt) <= 50
                                    });
                                    self.selected_icon = Some(sc.id.clone());
                                    if is_dbl {
                                        self.last_icon_click = None;
                                        self.icon_drag = None;
                                        self.activate_shortcut_target(&sc.target);
                                    } else {
                                        self.last_icon_click = Some((sc.id.clone(), now));
                                        self.icon_drag = Some(IconDragState { id: sc.id });
                                    }
                                    need_full_redraw = true;
                                } else {
                                    if self.selected_icon.take().is_some() {
                                        need_full_redraw = true;
                                    }
                                    self.last_icon_click = None;
                                }
                            }
                        } else if self.ui_plugin == UiPluginId::Terminal {
                            self.selected_icon = None;
                        }
                    }
                }
            }
        } else if !left {
            self.drag = None;
            self.resize = None;
            crate::gfx::winsrv::handle_mouse_up();
            if let Some(idrag) = self.icon_drag.take() {
                if self.ui_plugin != UiPluginId::Terminal {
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

                    if drop_on_trash && dragged.as_ref().map_or(false, |s| !s.is_builtin) {
                        if let Some(sc) = dragged {
                            if let ShortcutTarget::File(ref path) = sc.target {
                                let _ = fs::move_to_trash(path);
                            } else if let ShortcutTarget::Dir(ref dir) = sc.target {
                                let _ = fs::move_to_trash(dir);
                            }
                            let _ = shortcuts::remove(&sc.id);
                            self.selected_icon = None;
                            self.finder.refresh();
                            crate::serial_println!("[wmos] desktop drop -> trash ({})", sc.id);
                        }
                    } else {
                        shortcuts::move_icon(&idrag.id, drop_col, drop_row);
                    }
                    need_full_redraw = true;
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
                if top_idx == 9 && !self.wins[9].title_bar_hit_test(mx, my) {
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
            if crate::gfx::winsrv::handle_mouse_move(mx, my, w, h) {
                self.cursor.restore(&mut self.fb);
                self.redraw_scene_to_backbuffer();
                self.cursor.save_and_draw(&mut self.fb, mx, my);
                self.last_mouse_pos = (mx, my);
                self.fb.present_all();
                return;
            }
            if let Some(rs) = self.resize {
                let (wx, wy, ww, wh) = plugin::get_plugin(self.ui_plugin).work_area(w, h);
                let win_x = self.wins[rs.win_idx].x;
                let win_y = self.wins[rs.win_idx].y;
                let max_w = (wx + ww).saturating_sub(win_x).max(240);
                let max_h = (wy + wh).saturating_sub(win_y).max(180);
                let nw = (rs.orig_w as isize + (mx as isize - rs.start_mx as isize))
                    .clamp(240, max_w as isize) as usize;
                let nh = (rs.orig_h as isize + (my as isize - rs.start_my as isize))
                    .clamp(180, max_h as isize) as usize;
                if nw != self.wins[rs.win_idx].w || nh != self.wins[rs.win_idx].h {
                    self.cursor.restore(&mut self.fb);
                    self.wins[rs.win_idx].w = nw;
                    self.wins[rs.win_idx].h = nh;
                    self.redraw_scene_to_backbuffer();
                    self.cursor.save_and_draw(&mut self.fb, mx, my);
                    self.last_mouse_pos = (mx, my);
                    self.fb.present_all();
                    return;
                }
            } else if let Some(drag) = self.drag {
                let (wx, wy, ww, wh) = plugin::get_plugin(self.ui_plugin).work_area(w, h);
                let win_w = self.wins[drag.win_idx].w;
                let win_h = self.wins[drag.win_idx].h;
                let max_x = wx + ww.saturating_sub(win_w);
                let max_y = wy + wh.saturating_sub(win_h);
                let nx = mx.saturating_sub(drag.off_x).clamp(wx, max_x.max(wx));
                let ny = my.saturating_sub(drag.off_y).clamp(wy, max_y.max(wy));

                if nx != self.wins[drag.win_idx].x || ny != self.wins[drag.win_idx].y {
                    self.cursor.restore(&mut self.fb);
                    self.wins[drag.win_idx].x = nx;
                    self.wins[drag.win_idx].y = ny;
                    self.redraw_scene_to_backbuffer();
                    self.cursor.save_and_draw(&mut self.fb, mx, my);
                    self.last_mouse_pos = (mx, my);
                    self.fb.present_all();
                    return;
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
            let cur_hover = {
                let np = self.player.now_playing();
                let ctx = make_chrome_ctx!(self, &np);
                match plugin::get_plugin(self.ui_plugin).hit_test_chrome(mx, my, &ctx) {
                    ChromeHit::DockOrTab(i) => Some(i),
                    ChromeHit::StageApp(i) => Some(100 + i),
                    _ => None,
                }
            };
            if cur_hover != self.last_hovered_dock {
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

        let overlay_active = self.has_glass_overlay();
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
                    let body = format!("{} -> {} ({}B)", from, filename, bytes);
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
        if (timer_changed || calendar::take_dirty())
            && self.ui_plugin != UiPluginId::Terminal
            && (self.vis[12] == WindowVis::Open || self.ui_plugin == UiPluginId::Ios)
        {
            self.redraw_scene_to_backbuffer();
            self.cursor.save_and_draw(&mut self.fb, mx, my);
            self.fb.present_all();
            return;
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
        if self.ui_plugin != UiPluginId::Terminal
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
                self.fb.fill_rect(ox, oy, cw, ch, pal.win_bg);
                render_system_info_content(
                    &mut self.fb,
                    &self.wins[0],
                    &self.summary,
                    self.vmm_ok,
                    self.theme,
                    self.ui_plugin,
                    self.last_mouse_pos,
                    self.prev_buttons,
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
                self.notepad.render(&mut self.fb, &self.wins[3], blink);
                self.fb.present_rect(
                    self.wins[3].x,
                    self.wins[3].y,
                    self.wins[3].w,
                    self.wins[3].h,
                );
            }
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
            || self.ios_switcher_open
            || self.vkb.visible
            || self.ime.has_composition()
            || self.menu_open.is_some()
            || self.ctx_menu.visible
            || self.toast.is_some()
    }

    fn toast_rect(&self) -> (usize, usize, usize, usize) {
        let tw = 312usize.min(self.fb.width().saturating_sub(24));
        let th = 54usize;
        let tx = self.fb.width().saturating_sub(tw + 12);
        let ty = MACOS_MENU_BAR_H + 10;
        (tx, ty, tw, th)
    }

    fn win_overlaps_glass_overlay(&self, idx: usize) -> bool {
        if self.spotlight_open
            || self.launchpad_open
            || self.menu_open.is_some()
            || self.ctx_menu.visible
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
        if self.toast.is_some() && intersects(self.toast_rect()) {
            return true;
        }
        false
    }

    fn present_window_dirty(&mut self, idx: usize, mx: usize, my: usize) {
        if self.win_overlaps_glass_overlay(idx) {
            self.redraw_scene_to_backbuffer();
            self.cursor.save_and_draw(&mut self.fb, mx, my);
            self.fb.present_all();
            return;
        }
        self.cursor.save_and_draw(&mut self.fb, mx, my);
        self.fb
            .present_rect(self.wins[idx].x, self.wins[idx].y, self.wins[idx].w, self.wins[idx].h);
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
        if target != 4 {
            self.calc_kbd_focused = false;
        }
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

    fn launch_app_idx(&mut self, idx: usize) {
        if idx == 2 {
            self.finder.refresh();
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
        self.wins[idx].x = ax;
        self.wins[idx].y = ay;
        self.wins[idx].w = aw;
        self.wins[idx].h = ah.saturating_sub(kb_res).max(180);
        self.maximized[idx] = true;
    }

    fn split_view_ipados(&mut self) {
        if self.ui_plugin != UiPluginId::IpadOs {
            self.set_ui_plugin(UiPluginId::IpadOs);
        } else if self.ipados_split_active {
            self.ipados_split_ratio_wide = !self.ipados_split_ratio_wide;
        }
        let (wx, wy, ww, wh) =
            plugin::get_plugin(UiPluginId::IpadOs).work_area(self.fb.width(), self.fb.height());
        let primary = self.z_order[WIN_COUNT - 1];
        let mut secondary = None;
        for &id in self.z_order.iter().rev() {
            if id != primary && self.vis[id] == WindowVis::Open {
                secondary = Some(id);
                break;
            }
        }
        let left_idx = primary;
        let right_idx = secondary.unwrap_or(if primary == 11 { 1 } else { 11 });
        if right_idx == 11 {
            self.player.refresh_library();
        } else if right_idx == 2 {
            self.finder.refresh();
        }
        let pad = 6usize;
        let gap = 10usize;
        let usable_w = ww.saturating_sub(pad * 2 + gap);
        let left_w = if self.ipados_split_ratio_wide {
            ((usable_w * 65) / 100).clamp(220, usable_w.saturating_sub(200))
        } else {
            usable_w / 2
        };
        let right_w = usable_w.saturating_sub(left_w);
        let h_eff = wh.saturating_sub(pad * 2).max(180);

        // Minimize every other open window so Stage Manager holds off-stage apps
        // and zero background chrome bleeds through the Split View divider gutter.
        for idx in 0..WIN_COUNT {
            if idx != left_idx && idx != right_idx && self.vis[idx] == WindowVis::Open {
                self.vis[idx] = WindowVis::Minimized;
                self.wins[idx].active = false;
            }
        }

        self.wins[left_idx].x = wx + pad;
        self.wins[left_idx].y = wy + pad;
        self.wins[left_idx].w = left_w.max(200);
        self.wins[left_idx].h = h_eff;
        self.vis[left_idx] = WindowVis::Open;
        self.maximized[left_idx] = false;

        self.wins[right_idx].x = wx + pad + left_w + gap;
        self.wins[right_idx].y = wy + pad;
        self.wins[right_idx].w = right_w.max(200);
        self.wins[right_idx].h = h_eff;
        self.vis[right_idx] = WindowVis::Open;
        self.maximized[right_idx] = false;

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

    fn minimize_window(&mut self, target: usize) {
        self.vis[target] = WindowVis::Minimized;
        self.wins[target].active = false;
        self.drag = None;
        self.focus_next_open();
    }

    fn close_window(&mut self, target: usize) {
        self.vis[target] = WindowVis::Closed;
        self.wins[target].active = false;
        self.maximized[target] = false;
        self.drag = None;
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
                self.wins[active_idx].draw_themed(&mut self.fb, pal, false);
                self.render_window_body(active_idx);
            }
        } else {
            self.draw_desktop_icons();
            let macos_style = plug.is_macos_style();
            for i in 0..WIN_COUNT {
                let idx = self.z_order[i];
                if self.vis[idx] == WindowVis::Open {
                    self.wins[idx].draw_themed(&mut self.fb, pal, macos_style);
                    self.render_window_body(idx);
                }
            }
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

        if self.menu_open.is_some() {
            self.draw_open_menu();
        }
        if self.ios_switcher_open {
            self.draw_ios_switcher_overlay();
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
        if self.spotlight_open {
            self.draw_spotlight_overlay();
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
            && !self.control_center_open
            && !self.notif_center_open
            && !self.superdev_open
            && !self.launchpad_open
            && !self.ios_switcher_open
        {
            self.draw_toast_overlay();
        }
        if self.ctx_menu.visible {
            self.draw_ctx_menu();
        }
        self.apply_brightness_dimmer();
    }

    fn apply_brightness_dimmer(&mut self) {
        let pct = self.brightness_pct.clamp(40, 100);
        if pct < 100 {
            let dim = (((100 - pct) as u16) * 190 / 100) as u8;
            let w = self.fb.width();
            let h = self.fb.height();
            self.fb.fill_rect_alpha(0, 0, w, h, Color::rgb(0, 0, 0), dim);
        }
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
            // Red close badge in top-right corner
            let rx = cx + card_w.saturating_sub(24);
            let ry = cy + 8;
            self.fb.fill_rounded_rect(rx, ry, 18, 18, 9, color::DOT_RED);
            self.fb.draw_str_centered(rx, ry + 5, 18, "x", color::WHITE, None);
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
        let user = crate::auth::current_user();
        let dt = crate::arch::rtc::read();

        // Frosted dark glass veil over the active 4K Sequoia wallpaper
        self.fb
            .fill_rect_alpha(0, 0, w, h, Color::rgb(8, 12, 22), 165);

        // Top Sequoia / iOS 18 lock screen date & large RTC clock
        let mut date_buf = StackBuf::<40>::new();
        let _ = write!(date_buf, "{:04}-{:02}-{:02}  WMOS v66.0.0", dt.year, dt.month, dt.day);
        self.fb.draw_str_centered_shadowed(
            0,
            h / 7,
            w,
            date_buf.as_str(),
            Color::rgb(215, 225, 242),
        );

        let mut time_buf = StackBuf::<16>::new();
        let _ = write!(time_buf, "{:02}:{:02}:{:02}", dt.hour, dt.minute, dt.second);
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

        // Centered frosted glass authentication card
        let cw = 360usize.min(w.saturating_sub(40));
        let ch = 248usize;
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
        self.fb.fill_rounded_gradient_v(
            av_x,
            av_y,
            av_w,
            av_w,
            28,
            Color::rgb(46, 148, 255),
            Color::rgb(22, 82, 200),
        );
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
        let role = if user.is_admin { "Admin" } else { "User" };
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
                "Enter Password or Tap Touch KB (PBKDF2)",
                "输入密码或点击触控键盘解锁 (PBKDF2)",
            );
            self.fb
                .draw_str_centered_shadowed(cx, py + 38, cw, sub, Color::rgb(165, 185, 215));
        }

        let btn_y = py + 58;
        let btn_gap = 8usize;
        let btn_w = (pw.saturating_sub(btn_gap)) / 2;
        self.fb.fill_rounded_rect(px, btn_y, btn_w, 26, 8, Color::rgb(37, 99, 235));
        self.fb.draw_str_centered(px, btn_y + 9, btn_w, i18n::tr("Unlock", "解锁屏幕"), color::WHITE, None);
        let kb_x = px + btn_w + btn_gap;
        self.fb.fill_rounded_rect(kb_x, btn_y, btn_w, 26, 8, Color::rgb(46, 56, 78));
        self.fb.draw_str_centered(kb_x, btn_y + 9, btn_w, i18n::tr("Touch KB", "触控键盘"), color::WHITE, None);

        if matches!(self.ui_plugin, UiPluginId::Ios | UiPluginId::IpadOs) {
            let quick_y = cy + ch + 12;
            let qw = 196usize.min(w.saturating_sub(40));
            let qx = w.saturating_sub(qw) / 2;
            self.fb.draw_glass_panel(qx, quick_y, qw, 28, 14, Color::rgb(30, 42, 66), 210, color::WHITE, 96, true);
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

    fn handle_lock_screen_click(&mut self, mx: usize, my: usize) -> bool {
        let w = self.fb.width();
        let h = self.fb.height();
        let cw = 360usize.min(w.saturating_sub(40));
        let ch = 248usize;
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
            match crate::auth::unlock_with_password(&self.lock_password) {
                Ok(()) => {
                    self.lock_password.clear();
                    self.lock_error = None;
                    self.vkb.set_visible(false);
                }
                Err(msg) => {
                    self.lock_password.clear();
                    self.lock_error = Some(String::from(msg));
                }
            }
            return true;
        }
        // Touch Keyboard button
        let kb_x = px + btn_w + btn_gap;
        if my >= btn_y && my < btn_y + 26 && mx >= kb_x && mx < kb_x + btn_w {
            self.vkb.toggle();
            return true;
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
        match idx {
            0 => render_system_info_content(
                &mut self.fb,
                &self.wins[0],
                &self.summary,
                self.vmm_ok,
                self.theme,
                self.ui_plugin,
                self.last_mouse_pos,
                self.prev_buttons,
            ),
            1 => render_terminal_content(
                &mut self.fb,
                &self.wins[1],
                &self.terminal,
                self.last_cursor_blink,
                pal,
            ),
            2 => self.finder.render(&mut self.fb, &self.wins[2], pal),
            3 => self
                .notepad
                .render(&mut self.fb, &self.wins[3], self.last_cursor_blink),
            4 => self.calc.render(&mut self.fb, &self.wins[4], pal),
            5 => self.paint.render(&mut self.fb, &self.wins[5]),
            6 => self.store.render(&mut self.fb, &self.wins[6], pal),
            7 => self.settings.render(
                &mut self.fb,
                &self.wins[7],
                self.ui_plugin,
                self.theme,
                pal,
                self.brightness_pct,
                self.vkb.visible,
                self.continuity_on,
            ),
            8 => self.iot.render(&mut self.fb, &self.wins[8]),
            9 => self.browser.render(&mut self.fb, &self.wins[9], pal),
            10 => self.chat.render(&mut self.fb, &self.wins[10], pal),
            11 => self.player.render(&mut self.fb, &self.wins[11], pal),
            12 => self.calendar.draw(&mut self.fb, &self.wins[12], pal),
            _ => {}
        }
    }

    fn macos_menu_rect(&self, mid: usize) -> (usize, usize, usize, usize, usize) {
        let active_idx = self.z_order[WIN_COUNT - 1];
        let slots = plugin::macos_menu_layout(self.wins[active_idx].title);
        let x0 = slots[mid.min(4)].0;
        let count = match mid {
            0 => 6usize,
            1 => 3usize,
            2 => 6usize,
            3 => 6usize,
            _ => 6usize,
        };
        let mw = 182usize;
        let mh = count * 20 + 8;
        let clamped_x = x0.min(self.fb.width().saturating_sub(mw + 8));
        (clamped_x, MACOS_MENU_BAR_H + 2, mw, mh, count)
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

        let (sx, sy, sw, sh, count) = self.macos_menu_rect(mid);
        let is_light = pal.dock_bg.r > 180;
        self.fb.draw_soft_shadow(sx, sy, sw, sh, 9, 9, 4, 108);
        self.fb.draw_glass_panel(
            sx,
            sy,
            sw,
            sh,
            9,
            pal.dock_bg,
            if is_light { 210 } else { 196 },
            color::WHITE,
            if is_light { 120 } else { 64 },
            true,
        );

        let items: [&str; 6] = match mid {
            0 => [
                "About This WMOS",
                "App Store...",
                "System Settings...",
                "Spotlight (F1)",
                "Restart...",
                "Shut Down...",
            ],
            1 => [
                "Activity Monitor",
                "Hide Active",
                "Close Active",
                "",
                "",
                "",
            ],
            2 => [
                "New Terminal",
                "Open Finder",
                "Open TextEdit",
                "Open Calculator",
                "Open App Store",
                "Open Paint",
            ],
            3 => [
                "Theme: Sonoma Dark",
                "Theme: Sequoia Light",
                "Theme: Ocean",
                "Theme: Amber",
                "Next Wallpaper",
                "Show Desktop (F4)",
            ],
            _ => [
                "UI: macOS Sequoia",
                "UI: iPadOS 18 Tablet",
                "UI: iOS 18 iPhone",
                "UI: Classic Taskbar",
                "UI: TTY Terminal",
                "UI: Kiosk Signage",
            ],
        };

        for i in 0..count {
            let iy = sy + 4 + i * 20;
            let fg = if mid == 0 && i >= 4 {
                color::TERM_AMBER
            } else {
                pal.text_primary
            };
            self.fb.draw_str(sx + 10, iy + 6, items[i], fg, None);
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
            "文本编辑",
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

    fn notify(&mut self, title: &str, body: &str) {
        let dt = rtc::read();
        let ts = format!("{:02}:{:02}", dt.hour, dt.minute);
        self.notif_history
            .insert(0, (ts, String::from(title), String::from(body)));
        if self.notif_history.len() > 6 {
            self.notif_history.truncate(6);
        }
        self.toast = Some((
            String::from(title),
            String::from(body),
            pit::ticks().wrapping_add(450),
        ));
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

        self.fb.draw_soft_shadow(cx, cy, cw, ch, 14, 12, 6, 126);
        self.fb.draw_glass_panel(
            cx,
            cy,
            cw,
            ch,
            14,
            pal.dock_bg,
            if is_light { 196 } else { 184 },
            color::WHITE,
            if is_light { 145 } else { 74 },
            true,
        );

        let pad = 12usize;
        let full_w = cw.saturating_sub(pad * 2);
        let dt = rtc::read();

        // Top Clock + Date Widget Card
        let wy = cy + 12;
        self.fb
            .fill_rounded_rect_alpha(cx + pad, wy, full_w, 56, 10, card_col, card_alpha);
        self.fb
            .draw_rounded_rect_outline_alpha(cx + pad, wy, full_w, 56, 10, color::WHITE, card_rim);
        let time_s = format!("{:02}:{:02}", dt.hour, dt.minute);
        self.fb
            .draw_str_scaled(cx + pad + 12, wy + 12, &time_s, pal.text_primary, None, 2);
        let date_s = format!("{:04}-{:02}-{:02}", dt.year, dt.month, dt.day);
        self.fb.draw_str_clipped(
            cx + pad + 112,
            wy + 14,
            full_w.saturating_sub(122),
            &date_s,
            pal.accent_bright,
            None,
        );
        let shell_s = format!(
            "{} | {}%",
            self.ui_plugin.name(),
            self.brightness_pct
        );
        self.fb.draw_str_clipped(
            cx + pad + 112,
            wy + 32,
            full_w.saturating_sub(122),
            &shell_s,
            pal.text_muted,
            None,
        );

        // Live Telemetry & Continuity Widget Card
        let ty = wy + 64;
        self.fb
            .fill_rounded_rect_alpha(cx + pad, ty, full_w, 42, 10, card_col, card_alpha);
        self.fb
            .draw_rounded_rect_outline_alpha(cx + pad, ty, full_w, 42, 10, color::WHITE, card_rim);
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
            .draw_str_clipped(cx + pad + 10, ty + 9, full_w.saturating_sub(20), &tel1, color::TERM_GREEN, None);
        self.fb
            .draw_str_clipped(cx + pad + 10, ty + 24, full_w.saturating_sub(20), &tel2, pal.text_muted, None);

        // Notifications Header + Clear All pill
        let hy = ty + 52;
        self.fb.draw_str_clipped(
            cx + pad,
            hy + 4,
            full_w.saturating_sub(72),
            i18n::tr("Notifications", "通知中心"),
            pal.text_primary,
            None,
        );
        let clr_x = cx + pad + full_w.saturating_sub(64);
        self.fb
            .fill_rounded_rect_alpha(clr_x, hy, 64, 18, 9, pal.accent, 210);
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
            self.fb.draw_str_centered(
                cx + pad,
                list_y + 18,
                full_w,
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
                    .fill_rounded_rect_alpha(cx + pad, ry, full_w, 38, 9, card_col, card_alpha);
                self.fb.draw_rounded_rect_outline_alpha(
                    cx + pad,
                    ry,
                    full_w,
                    38,
                    9,
                    color::WHITE,
                    card_rim,
                );
                self.fb.draw_str_clipped(
                    cx + pad + 10,
                    ry + 7,
                    full_w.saturating_sub(56),
                    title,
                    pal.text_primary,
                    None,
                );
                self.fb.draw_str_clipped(
                    cx + pad + full_w.saturating_sub(42),
                    ry + 7,
                    36,
                    ts,
                    pal.text_muted,
                    None,
                );
                self.fb.draw_str_clipped(
                    cx + pad + 10,
                    ry + 22,
                    full_w.saturating_sub(20),
                    body,
                    pal.accent_bright,
                    None,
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
        true
    }

    fn tile_active_window(&mut self, mode: u8) {
        let idx = self.z_order[WIN_COUNT - 1];
        if self.vis[idx] != WindowVis::Open {
            return;
        }
        let (wx, wy, ww, wh) =
            plugin::get_plugin(self.ui_plugin).work_area(self.fb.width(), self.fb.height());
        let left_strip = if ww >= 860 { 102usize } else { 0usize };
        let avail_x = wx + left_strip + 6;
        let avail_w = ww.saturating_sub(left_strip + 12);
        let pad = 4usize;
        self.maximized[idx] = mode == 2;
        match mode {
            0 => {
                self.wins[idx].x = avail_x;
                self.wins[idx].y = wy + pad;
                self.wins[idx].w = (avail_w / 2).saturating_sub(pad).max(200);
                self.wins[idx].h = wh.saturating_sub(pad * 2).max(160);
                crate::serial_println!("[wmos] window tile left");
            }
            1 => {
                let hw = (avail_w / 2).saturating_sub(pad).max(200);
                self.wins[idx].x = avail_x + avail_w.saturating_sub(hw);
                self.wins[idx].y = wy + pad;
                self.wins[idx].w = hw;
                self.wins[idx].h = wh.saturating_sub(pad * 2).max(160);
                crate::serial_println!("[wmos] window tile right");
            }
            _ => {
                self.wins[idx].x = avail_x;
                self.wins[idx].y = wy + pad;
                self.wins[idx].w = avail_w.max(240);
                self.wins[idx].h = wh.saturating_sub(pad * 2).max(160);
                crate::serial_println!("[wmos] window tile full");
            }
        }
    }

    fn cc_rect(&self) -> (usize, usize, usize, usize) {
        let ch = 386usize;
        if self.ui_plugin == UiPluginId::Ios {
            let (vx, vy, vw, _) = plugin::ios_viewport(self.fb.width(), self.fb.height());
            let cw = 304usize.min(vw.saturating_sub(20));
            let cx = vx + vw.saturating_sub(cw) / 2;
            let cy = vy + IOS_STATUS_H + 8;
            (cx, cy, cw, ch)
        } else {
            let cw = 288usize.min(self.fb.width().saturating_sub(16));
            let cx = self.fb.width().saturating_sub(cw + 10);
            let cy = MACOS_MENU_BAR_H + 8;
            (cx, cy, cw, ch)
        }
    }

    fn draw_control_center_overlay(&mut self) {
        let (cx, cy, cw, ch) = self.cc_rect();
        let pal = self.theme.palette();
        let is_light = pal.dock_bg.r > 180;
        let card_col = if is_light { color::WHITE } else { Color::rgb(255, 255, 255) };
        let card_alpha = if is_light { 165 } else { 24 };
        let card_rim = if is_light { 165 } else { 42 };

        self.fb.draw_soft_shadow(cx, cy, cw, ch, 14, 12, 6, 120);
        self.fb.draw_glass_panel(
            cx,
            cy,
            cw,
            ch,
            14,
            pal.dock_bg,
            if is_light { 188 } else { 172 },
            color::WHITE,
            if is_light { 140 } else { 68 },
            true,
        );

        let pad = 10usize;
        let gap = 8usize;
        let half_w = (cw.saturating_sub(pad * 2 + gap)) / 2;
        let tile_h = 50usize;
        let y_row1 = cy + 10;
        let y_row2 = y_row1 + tile_h + gap;

        // Tile 0 (Top-Left): Wi-Fi / Network Bento Card
        let net_up = net::is_up();
        let net_ip = if net_up {
            let cfg = net::config();
            format!("{}.{}.{}.{}", cfg.ip[0], cfg.ip[1], cfg.ip[2], cfg.ip[3])
        } else {
            String::from(i18n::tr("Offline", "未连接"))
        };
        self.fb.fill_rounded_rect_alpha(cx + pad, y_row1, half_w, tile_h, 10, card_col, card_alpha);
        self.fb.draw_rounded_rect_outline_alpha(cx + pad, y_row1, half_w, tile_h, 10, color::WHITE, card_rim);
        self.fb.draw_circle_aa(
            (cx + pad + 20) as isize * 2,
            (y_row1 + tile_h / 2) as isize * 2,
            24,
            if net_up { pal.accent } else { pal.surface_alt },
        );
        icons::draw_wifi_icon(&mut self.fb, cx + pad + 14, y_row1 + tile_h / 2 - 4, true, color::WHITE);
        self.fb.draw_str_clipped(
            cx + pad + 38,
            y_row1 + 12,
            half_w.saturating_sub(44),
            i18n::tr("Wi-Fi", "网络"),
            pal.text_primary,
            None,
        );
        self.fb.draw_str_clipped(
            cx + pad + 38,
            y_row1 + 29,
            half_w.saturating_sub(44),
            &net_ip,
            pal.text_muted,
            None,
        );

        // Tile 1 (Top-Right): HTTP :8080 Sandbox API Toggle
        let api_on = httpd::is_enabled();
        let rx_t = cx + pad + half_w + gap;
        self.fb.fill_rounded_rect_alpha(rx_t, y_row1, half_w, tile_h, 10, card_col, card_alpha);
        self.fb.draw_rounded_rect_outline_alpha(rx_t, y_row1, half_w, tile_h, 10, color::WHITE, card_rim);
        self.fb.draw_circle_aa(
            (rx_t + 20) as isize * 2,
            (y_row1 + tile_h / 2) as isize * 2,
            24,
            if api_on { color::DOT_GREEN } else { pal.surface_alt },
        );
        self.fb.draw_str(rx_t + 12, y_row1 + tile_h / 2 - 4, "80", color::WHITE, None);
        self.fb.draw_str_clipped(
            rx_t + 38,
            y_row1 + 12,
            half_w.saturating_sub(44),
            i18n::tr("HTTP API", "沙箱服务"),
            pal.text_primary,
            None,
        );
        self.fb.draw_str_clipped(
            rx_t + 38,
            y_row1 + 29,
            half_w.saturating_sub(44),
            if api_on { i18n::tr("Active :8080", "运行 :8080") } else { i18n::tr("Standby", "待机中") },
            if api_on { color::TERM_GREEN } else { pal.text_muted },
            None,
        );

        // Tile 2 (Mid-Left): Language Toggle
        self.fb.fill_rounded_rect_alpha(cx + pad, y_row2, half_w, tile_h, 10, card_col, card_alpha);
        self.fb.draw_rounded_rect_outline_alpha(cx + pad, y_row2, half_w, tile_h, 10, color::WHITE, card_rim);
        self.fb.draw_circle_aa(
            (cx + pad + 20) as isize * 2,
            (y_row2 + tile_h / 2) as isize * 2,
            24,
            Color::rgb(99, 102, 241),
        );
        self.fb.draw_str_centered(
            cx + pad + 8,
            y_row2 + tile_h / 2 - 4,
            24,
            i18n::current().short_tag(),
            color::WHITE,
            None,
        );
        self.fb.draw_str_clipped(
            cx + pad + 38,
            y_row2 + 12,
            half_w.saturating_sub(44),
            i18n::tr("Language", "系统语言"),
            pal.text_primary,
            None,
        );
        self.fb.draw_str_clipped(
            cx + pad + 38,
            y_row2 + 29,
            half_w.saturating_sub(44),
            i18n::tr("English", "简体中文"),
            pal.accent_bright,
            None,
        );

        // Tile 3 (Mid-Right): Appearance Theme Switcher
        self.fb.fill_rounded_rect_alpha(rx_t, y_row2, half_w, tile_h, 10, card_col, card_alpha);
        self.fb.draw_rounded_rect_outline_alpha(rx_t, y_row2, half_w, tile_h, 10, color::WHITE, card_rim);
        self.fb.draw_circle_aa(
            (rx_t + 20) as isize * 2,
            (y_row2 + tile_h / 2) as isize * 2,
            24,
            pal.accent,
        );
        self.fb.draw_circle_aa(
            (rx_t + 20) as isize * 2,
            (y_row2 + tile_h / 2) as isize * 2,
            11,
            color::WHITE,
        );
        self.fb.draw_str_clipped(
            rx_t + 38,
            y_row2 + 12,
            half_w.saturating_sub(44),
            i18n::tr("Theme", "外观主题"),
            pal.text_primary,
            None,
        );
        self.fb.draw_str_clipped(
            rx_t + 38,
            y_row2 + 29,
            half_w.saturating_sub(44),
            self.theme.name(),
            pal.text_muted,
            None,
        );

        // Row 3: Apple Device Form-Factor Segmented Switcher (Mac | iPad | iPhone)
        let y_dev = y_row2 + tile_h + gap;
        let dev_h = 32usize;
        let full_w = cw.saturating_sub(pad * 2);
        self.fb.fill_rounded_rect_alpha(cx + pad, y_dev, full_w, dev_h, 10, card_col, card_alpha);
        self.fb.draw_rounded_rect_outline_alpha(cx + pad, y_dev, full_w, dev_h, 10, color::WHITE, card_rim);
        let dev_items = [
            (UiPluginId::MacOs, "Mac"),
            (UiPluginId::IpadOs, "iPad"),
            (UiPluginId::Ios, "iPhone"),
        ];
        let d_seg = (full_w.saturating_sub(16)) / 3;
        for (i, &(pid, lbl)) in dev_items.iter().enumerate() {
            let bx = cx + pad + 4 + i * (d_seg + 4);
            let sel = self.ui_plugin == pid;
            if sel {
                self.fb.fill_rounded_rect(bx, y_dev + 4, d_seg, dev_h - 8, 7, pal.accent);
            }
            self.fb.draw_str_centered(
                bx,
                y_dev + 12,
                d_seg,
                lbl,
                if sel { color::WHITE } else { pal.text_primary },
                None,
            );
        }

        // Row 4: Live Intel HDA Master Volume Glass Slider
        let y_vol = y_dev + dev_h + gap;
        let vol_h = 32usize;
        let (vol_pct, muted, _) = audio::mixer_state();
        self.fb.fill_rounded_rect_alpha(cx + pad, y_vol, full_w, vol_h, 10, card_col, card_alpha);
        self.fb.draw_rounded_rect_outline_alpha(cx + pad, y_vol, full_w, vol_h, 10, color::WHITE, card_rim);
        self.fb.draw_str_clipped(
            cx + pad + 10,
            y_vol + 11,
            40,
            i18n::tr("Vol", "音量"),
            pal.text_primary,
            None,
        );
        let bar_x = cx + pad + 52;
        let bar_w = full_w.saturating_sub(100);
        self.fb.fill_rounded_rect_alpha(bar_x, y_vol + 12, bar_w, 8, 4, Color::rgb(12, 16, 28), 110);
        let fill_w = if muted { 0 } else { (bar_w * (vol_pct as usize).min(100)) / 100 };
        if fill_w > 0 {
            self.fb.fill_rounded_rect(bar_x, y_vol + 12, fill_w.max(6), 8, 4, pal.accent_bright);
        }
        let vol_lbl = if muted {
            String::from("MUTE")
        } else {
            format!("{}%", vol_pct)
        };
        self.fb.draw_str_clipped(
            bar_x + bar_w + 8,
            y_vol + 11,
            36,
            &vol_lbl,
            pal.text_muted,
            None,
        );

        // Row 5: Live Global Display Brightness Glass Slider
        let y_lum = y_vol + vol_h + 6;
        let lum_h = 32usize;
        self.fb.fill_rounded_rect_alpha(cx + pad, y_lum, full_w, lum_h, 10, card_col, card_alpha);
        self.fb.draw_rounded_rect_outline_alpha(cx + pad, y_lum, full_w, lum_h, 10, color::WHITE, card_rim);
        self.fb.draw_str_clipped(
            cx + pad + 10,
            y_lum + 11,
            40,
            i18n::tr("Lum", "亮度"),
            pal.text_primary,
            None,
        );
        self.fb.fill_rounded_rect_alpha(bar_x, y_lum + 12, bar_w, 8, 4, Color::rgb(12, 16, 28), 110);
        let lum_fill = (bar_w * ((self.brightness_pct as usize).saturating_sub(40))) / 60;
        self.fb.fill_rounded_rect(bar_x, y_lum + 12, lum_fill.max(6), 8, 4, Color::rgb(250, 204, 21));
        let lum_lbl = format!("{}%", self.brightness_pct);
        self.fb.draw_str_clipped(
            bar_x + bar_w + 8,
            y_lum + 11,
            36,
            &lum_lbl,
            pal.text_muted,
            None,
        );

        // Row 6: Live Bilinear Wallpaper Preview Card
        let y_wall = y_lum + lum_h + gap;
        let wall_h = 50usize;
        self.fb.fill_rounded_rect_alpha(cx + pad, y_wall, full_w, wall_h, 10, card_col, card_alpha);
        self.fb.draw_rounded_rect_outline_alpha(cx + pad, y_wall, full_w, wall_h, 10, color::WHITE, card_rim);
        if !wallpaper::render_thumbnail(&mut self.fb, cx + pad + 8, y_wall + 8, 56, 36) {
            self.fb.fill_rounded_gradient_v(
                cx + pad + 8,
                y_wall + 8,
                56,
                36,
                5,
                pal.desktop_top,
                pal.desktop_bottom,
            );
        }
        self.fb.draw_rounded_rect_outline_alpha(cx + pad + 8, y_wall + 8, 56, 36, 4, color::WHITE, 96);
        let wp = wallpaper::info();
        let is_4k = wp.is_image && wp.src_width >= 3840 && wp.src_height >= 2160;
        let wp_title = if is_4k {
            i18n::tr("Wallpaper 4K", "桌面壁纸 4K")
        } else {
            i18n::tr("Wallpaper", "桌面壁纸")
        };
        let wp_short = if wp.is_image {
            format!("{} {}x{}", wp.format, wp.src_width, wp.src_height)
        } else {
            String::from("Gradient")
        };
        self.fb.draw_str_clipped(
            cx + pad + 72,
            y_wall + 12,
            full_w.saturating_sub(142),
            wp_title,
            pal.text_primary,
            None,
        );
        self.fb.draw_str_clipped(
            cx + pad + 72,
            y_wall + 29,
            full_w.saturating_sub(142),
            &wp_short,
            pal.text_muted,
            None,
        );
        let next_bx = cx + pad + full_w - 60;
        self.fb.fill_rounded_rect(next_bx, y_wall + 15, 52, 22, 6, pal.accent);
        self.fb.draw_str_centered(next_bx, y_wall + 22, 52, i18n::tr("Next", "切换"), color::WHITE, None);

        // Row 4: Graphical Window Tiling + Launchpad Pill
        let y_tile = y_wall + wall_h + gap + 2;
        let tile_h2 = 42usize;
        let seg_w = (full_w.saturating_sub(68)) / 3;
        let t_lbls = [
            i18n::tr("Left", "左半"),
            i18n::tr("Right", "右半"),
            i18n::tr("Full", "全屏"),
        ];
        for (i, lbl) in t_lbls.iter().enumerate() {
            let bx = cx + pad + i * (seg_w + 4);
            self.fb.fill_rounded_rect_alpha(bx, y_tile, seg_w, tile_h2, 9, card_col, card_alpha);
            self.fb.draw_rounded_rect_outline_alpha(bx, y_tile, seg_w, tile_h2, 9, color::WHITE, card_rim);
            icons::draw_tile_mini_icon(&mut self.fb, bx + seg_w.saturating_sub(14) / 2, y_tile + 7, i as u8, pal.accent_bright);
            self.fb.draw_str_centered(bx, y_tile + 24, seg_w, lbl, pal.text_primary, None);
        }
        let lp_x = cx + pad + full_w - 58;
        self.fb.fill_rounded_rect(lp_x, y_tile, 58, tile_h2, 9, pal.accent);
        self.fb.draw_str_centered(lp_x, y_tile + 11, 58, i18n::tr("Apps", "启动台"), color::WHITE, None);
        self.fb.draw_str_centered(lp_x, y_tile + 26, 58, "F5", color::WHITE, None);

        // Row 8: Touch & Ecosystem Utilities (Touch KB | Super Device | Notifs | Lock)
        let y_util = y_tile + tile_h2 + 6;
        let util_h = 26usize;
        let u_seg = (full_w.saturating_sub(12)) / 4;
        let u_lbls = [
            (if self.vkb.visible { i18n::tr("KB", "键盘") } else { i18n::tr("KB", "软键盘") }, self.vkb.visible),
            (i18n::tr("Super", "超端"), self.superdev_open),
            (i18n::tr("Notif", "通知"), self.notif_center_open),
            (i18n::tr("Lock", "锁屏"), false),
        ];
        for (i, &(lbl, active)) in u_lbls.iter().enumerate() {
            let bx = cx + pad + i * (u_seg + 4);
            if active {
                self.fb.fill_rounded_rect(bx, y_util, u_seg, util_h, 8, pal.accent);
            } else {
                self.fb.fill_rounded_rect_alpha(bx, y_util, u_seg, util_h, 8, card_col, card_alpha);
                self.fb.draw_rounded_rect_outline_alpha(bx, y_util, u_seg, util_h, 8, color::WHITE, card_rim);
            }
            self.fb.draw_str_centered(
                bx,
                y_util + 9,
                u_seg,
                lbl,
                if active { color::WHITE } else { pal.text_primary },
                None,
            );
        }
    }

    fn handle_control_center_click(&mut self, mx: usize, my: usize) -> bool {
        let (cx, cy, cw, ch) = self.cc_rect();
        if mx < cx || mx >= cx + cw || my < cy || my >= cy + ch {
            self.control_center_open = false;
            return true;
        }
        let pad = 10usize;
        let gap = 8usize;
        let half_w = (cw.saturating_sub(pad * 2 + gap)) / 2;
        let tile_h = 50usize;
        let y_row1 = cy + 10;
        let y_row2 = y_row1 + tile_h + gap;
        let rx_t = cx + pad + half_w + gap;

        // Row 1 right: HTTP :8080 toggle
        if my >= y_row1 && my < y_row1 + tile_h && mx >= rx_t && mx < rx_t + half_w {
            httpd::set_enabled(!httpd::is_enabled());
            return true;
        }
        // Row 2 left: Language toggle; right: Theme cycle
        if my >= y_row2 && my < y_row2 + tile_h {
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
        // Row 3: Device Form-Factor Switcher (Mac | iPad | iPhone)
        let y_dev = y_row2 + tile_h + gap;
        let dev_h = 32usize;
        let full_w = cw.saturating_sub(pad * 2);
        if my >= y_dev && my < y_dev + dev_h && mx >= cx + pad && mx < cx + pad + full_w {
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
        // Row 4: Intel HDA Volume Slider
        let y_vol = y_dev + dev_h + gap;
        let vol_h = 32usize;
        if my >= y_vol && my < y_vol + vol_h && mx >= cx + pad && mx < cx + pad + full_w {
            let bar_x = cx + pad + 52;
            let bar_w = full_w.saturating_sub(100).max(1);
            if mx < bar_x {
                let (_, muted, _) = audio::mixer_state();
                audio::set_muted(!muted);
            } else {
                let rel = mx.saturating_sub(bar_x).min(bar_w);
                let pct = ((rel * 100) / bar_w).min(100) as u8;
                audio::set_muted(false);
                let actual = audio::set_volume(pct);
                Self::persist_pref("volume", &format!("{}", actual));
            }
            self.show_volume_hud();
            return true;
        }
        // Row 5: Display Brightness Slider
        let y_lum = y_vol + vol_h + 6;
        let lum_h = 32usize;
        if my >= y_lum && my < y_lum + lum_h && mx >= cx + pad && mx < cx + pad + full_w {
            let bar_x = cx + pad + 52;
            let bar_w = full_w.saturating_sub(100).max(1);
            if mx >= bar_x {
                let rel = mx.saturating_sub(bar_x).min(bar_w);
                let pct = (40 + ((rel * 60) / bar_w)).clamp(40, 100) as u8;
                self.brightness_pct = pct;
                crate::serial_println!("[wmos] display brightness={}", pct);
            }
            return true;
        }
        // Row 6: Wallpaper cycle
        let y_wall = y_lum + lum_h + gap;
        let wall_h = 50usize;
        if my >= y_wall && my < y_wall + wall_h && mx >= cx + pad && mx < cx + pad + full_w {
            let _ = self.cycle_wallpaper_and_persist();
            return true;
        }
        // Row 7: Tiling + Launchpad
        let y_tile = y_wall + wall_h + gap + 2;
        let tile_h2 = 42usize;
        if my >= y_tile && my < y_tile + tile_h2 {
            let seg_w = (full_w.saturating_sub(68)) / 3;
            for i in 0..3usize {
                let bx = cx + pad + i * (seg_w + 4);
                if mx >= bx && mx < bx + seg_w {
                    self.tile_active_window(i as u8);
                    self.control_center_open = false;
                    return true;
                }
            }
            let lp_x = cx + pad + full_w - 58;
            if mx >= lp_x && mx < lp_x + 58 {
                self.control_center_open = false;
                self.launchpad_open = true;
                crate::serial_println!("[wmos] launchpad open");
                return true;
            }
        }
        // Row 8: Touch KB | Super Device | Notification Center | Lock Screen
        let y_util = y_tile + tile_h2 + 6;
        let util_h = 26usize;
        if my >= y_util && my < y_util + util_h && mx >= cx + pad && mx < cx + pad + full_w {
            let u_seg = (full_w.saturating_sub(12)) / 4;
            let idx = ((mx - (cx + pad)) / (u_seg + 4)).min(3);
            match idx {
                0 => {
                    self.control_center_open = false;
                    self.vkb.toggle();
                    if self.ui_plugin == UiPluginId::Ios && !self.ios_home_active {
                        let active_idx = self.z_order[WIN_COUNT - 1];
                        self.sync_ios_window(active_idx);
                    }
                    return true;
                }
                1 => {
                    self.control_center_open = false;
                    self.superdev_open = true;
                    crate::serial_println!("[wmos] superdev hub open=true");
                    return true;
                }
                2 => {
                    self.control_center_open = false;
                    self.notif_center_open = true;
                    crate::serial_println!("[wmos] notif center open=true");
                    return true;
                }
                _ => {
                    self.control_center_open = false;
                    crate::auth::lock_screen();
                    self.lock_password.clear();
                    self.lock_error = None;
                    return true;
                }
            }
        }
        true
    }

    fn focused_accepts_ime(&self) -> bool {
        if self.spotlight_open {
            return true;
        }
        if self.ui_plugin == UiPluginId::Terminal {
            return false;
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
            return;
        }
        if self.vis[2] == WindowVis::Open
            && self.wins[2].active
            && (self.finder.is_renaming() || self.finder.is_filtering())
        {
            let _ = self.finder.insert_text(text);
        } else if self.vis[3] == WindowVis::Open && self.wins[3].active {
            let _ = self.notepad.insert_text(text);
        } else if self.vis[9] == WindowVis::Open && self.wins[9].active && self.browser.wants_keyboard() {
            let _ = self.browser.insert_text(text);
        } else if self.vis[10] == WindowVis::Open && self.wins[10].active && self.chat.wants_keyboard() {
            let _ = self.chat.insert_text(text);
        } else if self.vis[12] == WindowVis::Open && self.wins[12].active {
            let _ = self.calendar.insert_text(text);
        }
    }

    fn execute_remote_handoff(&mut self, from: &str, kind: &str, target: &str) {
        match kind.to_ascii_lowercase().as_str() {
            "url" | "http" | "https" => {
                let full_url = if kind == "url" {
                    String::from(target)
                } else {
                    format!("{}:{}", kind, target)
                };
                self.browser.navigate(&full_url);
                self.ios_home_active = false;
                self.open_and_focus(9);
            }
            "media" => {
                self.player.refresh_library();
                let _ = self.player.open_path(target);
                self.ios_home_active = false;
                self.open_and_focus(11);
            }
            "app" => {
                let idx = match target.to_ascii_lowercase().as_str() {
                    "monitor" => 0,
                    "term" | "terminal" => 1,
                    "finder" => 2,
                    "notes" | "textedit" => 3,
                    "calc" => 4,
                    "paint" => 5,
                    "store" => 6,
                    "settings" => 7,
                    "iot" => 8,
                    "chrome" | "browser" => 9,
                    "qq" | "chat" => 10,
                    "media" | "music" => 11,
                    _ => 9,
                };
                self.ios_home_active = false;
                self.launch_app_idx(idx);
            }
            _ => {}
        }
        let body = format!("{} -> {}", from, target);
        self.notify(i18n::tr("Continuity Handoff", "跨设备任务流转"), &body);
    }

    fn global_ime_rect(&self) -> (usize, usize, usize, usize) {
        let w = self.fb.width();
        let h = self.fb.height();
        let pw = 420usize.min(w.saturating_sub(24));
        let ph = 34usize;
        let px = w.saturating_sub(pw) / 2;
        let py = h.saturating_sub(ph + plugin::MACOS_DOCK_AREA_H + 14);
        (px, py, pw, ph)
    }

    fn draw_global_ime_overlay(&mut self) {
        let (px, py, pw, ph) = self.global_ime_rect();
        let pal = self.theme.palette();
        let is_light = self.theme == Theme::Light;
        self.fb.draw_soft_shadow(px, py, pw, ph, 11, 8, 4, 120);
        self.fb.draw_glass_panel(
            px,
            py,
            pw,
            ph,
            11,
            if is_light { Color::rgb(244, 248, 255) } else { Color::rgb(20, 26, 40) },
            232,
            color::WHITE,
            if is_light { 165 } else { 96 },
            true,
        );
        let py_lbl = format!("拼:{}", self.ime.buffer());
        let py_w = (font::text_width(&py_lbl) + 14).clamp(58, 124);
        self.fb.fill_rounded_rect(px + 6, py + 5, py_w, ph - 10, 7, pal.accent);
        self.fb.draw_str_centered(px + 6, py + 12, py_w, &py_lbl, color::WHITE, None);

        let (cands, has_prev, has_next) = self.ime.candidates_page(6);
        let nav_w = 20usize;
        let next_x = px + pw - 6 - nav_w;
        let prev_x = next_x.saturating_sub(nav_w + 3);
        self.fb.draw_str_centered(
            prev_x,
            py + 12,
            nav_w,
            "<",
            if has_prev { pal.text_primary } else { pal.text_muted },
            None,
        );
        self.fb.draw_str_centered(
            next_x,
            py + 12,
            nav_w,
            ">",
            if has_next { pal.text_primary } else { pal.text_muted },
            None,
        );

        let cx0 = px + 6 + py_w + 6;
        let avail = prev_x.saturating_sub(cx0 + 4);
        if !cands.is_empty() && avail >= 40 {
            let slot_w = (avail / 6).max(34);
            for (i, w_str) in cands.iter().enumerate() {
                let sx = cx0 + i * slot_w;
                if sx + 26 > prev_x {
                    break;
                }
                let sw = slot_w.saturating_sub(3).min(prev_x.saturating_sub(sx + 2));
                if i == 0 {
                    self.fb.fill_rounded_rect(sx, py + 5, sw, ph - 10, 6, Color::rgb(37, 99, 235));
                }
                let lbl = format!("{}{}", i + 1, w_str);
                self.fb.draw_str_centered(
                    sx,
                    py + 12,
                    sw,
                    &lbl,
                    if i == 0 { color::WHITE } else { pal.text_primary },
                    None,
                );
            }
        }
    }

    fn handle_global_ime_click(&mut self, mx: usize, my: usize) -> bool {
        let (px, py, pw, ph) = self.global_ime_rect();
        if mx < px || mx >= px + pw || my < py || my >= py + ph {
            return false;
        }
        let py_lbl = format!("拼:{}", self.ime.buffer());
        let py_w = (font::text_width(&py_lbl) + 14).clamp(58, 124);
        let nav_w = 20usize;
        let next_x = px + pw - 6 - nav_w;
        let prev_x = next_x.saturating_sub(nav_w + 3);
        if mx >= prev_x && mx < prev_x + nav_w {
            self.ime.prev_page();
            return true;
        }
        if mx >= next_x && mx < next_x + nav_w {
            self.ime.next_page(6);
            return true;
        }
        let cx0 = px + 6 + py_w + 6;
        let avail = prev_x.saturating_sub(cx0 + 4);
        if mx >= cx0 && mx < prev_x && avail >= 40 {
            let slot_w = (avail / 6).max(34);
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

        // Center Glowing Radar Orb (HarmonyOS Super Device visual metaphor)
        let orb_cx = rx + rw / 2;
        let orb_cy = ry + 78;
        self.fb.draw_circle_aa(orb_cx as isize * 2, orb_cy as isize * 2, 74, Color::rgb(22, 42, 78));
        self.fb.draw_circle_aa(orb_cx as isize * 2, orb_cy as isize * 2, 52, Color::rgb(26, 68, 126));
        self.fb.draw_circle_aa(orb_cx as isize * 2, orb_cy as isize * 2, 34, pal.accent);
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
                i18n::tr("Run tools/wmos_superdevice.py on PC/Phone -> Click Scan", "在电脑/手机运行 wmos_superdevice.py 后点击下方扫描"),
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

    fn launchpad_rect(&self) -> (usize, usize, usize, usize) {
        let lw = 560usize.min(self.fb.width().saturating_sub(48));
        let lh = 352usize.min(self.fb.height().saturating_sub(96));
        let lx = self.fb.width().saturating_sub(lw) / 2;
        let ly = self.fb.height().saturating_sub(lh) / 2;
        (lx, ly, lw, lh)
    }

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

    fn draw_launchpad_overlay(&mut self) {
        let (lx, ly, lw, lh) = self.launchpad_rect();
        let pal = self.theme.palette();
        let is_light = pal.dock_bg.r > 180;
        self.fb.draw_soft_shadow(lx, ly, lw, lh, 16, 16, 8, 130);
        self.fb.draw_glass_panel(
            lx,
            ly,
            lw,
            lh,
            16,
            pal.dock_bg,
            if is_light { 196 } else { 182 },
            color::WHITE,
            if is_light { 145 } else { 72 },
            true,
        );
        self.fb.draw_str_centered(
            lx,
            ly + 14,
            lw,
            i18n::tr("Launchpad (F5 / Esc to Close)", "Launchpad 启动台 (按 F5 或 Esc 关闭)"),
            pal.text_primary,
            None,
        );

        let cols = if lw < 420 { 3usize } else if lw < 510 { 4usize } else { 5usize };
        let cell_w = (lw - 32) / cols;
        let extras = self.launchpad_extra_apps();
        let total = WIN_COUNT + extras.len().min(7);
        let cell_h = if total > cols * 3 { 74usize } else { 84usize };
        for idx in 0..total {
            let r = idx / cols;
            let c = idx % cols;
            let tx = lx + 16 + c * cell_w + cell_w.saturating_sub(46) / 2;
            let ty = ly + 42 + r * cell_h;
            if ty + 64 > ly + lh {
                break;
            }
            if idx < WIN_COUNT {
                icons::draw_dock_icon(&mut self.fb, tx, ty, 46, idx);
                self.fb.draw_str_centered(
                    lx + 16 + c * cell_w,
                    ty + 52,
                    cell_w,
                    self.wins[idx].title,
                    pal.text_primary,
                    None,
                );
            } else if let Some((id, name)) = extras.get(idx - WIN_COUNT) {
                Self::draw_launchpad_extra_icon(&mut self.fb, tx, ty, 46, id);
                self.fb.draw_str_centered(
                    lx + 16 + c * cell_w,
                    ty + 52,
                    cell_w,
                    name,
                    pal.text_primary,
                    None,
                );
            }
        }
    }

    fn handle_launchpad_click(&mut self, mx: usize, my: usize) -> bool {
        let (lx, ly, lw, lh) = self.launchpad_rect();
        if mx < lx || mx >= lx + lw || my < ly || my >= ly + lh {
            self.launchpad_open = false;
            crate::serial_println!("[wmos] launchpad close");
            return true;
        }
        let cols = if lw < 420 { 3usize } else if lw < 510 { 4usize } else { 5usize };
        let cell_w = (lw - 32) / cols;
        let extras = self.launchpad_extra_apps();
        let total = WIN_COUNT + extras.len().min(7);
        let cell_h = if total > cols * 3 { 74usize } else { 84usize };
        if my >= ly + 42 && mx >= lx + 16 {
            let col = (mx - lx - 16) / cell_w;
            let row = (my - ly - 42) / cell_h;
            let idx = row * cols + col;
            if col < cols {
                if idx < WIN_COUNT {
                    self.launchpad_open = false;
                    if idx == 2 {
                        self.finder.refresh();
                    } else if idx == 11 {
                        self.player.refresh_library();
                    }
                    self.open_and_focus(idx);
                    return true;
                }
                if let Some((id, _)) = extras.get(idx - WIN_COUNT) {
                    self.launchpad_open = false;
                    self.launch_package_or_wapp(id);
                    return true;
                }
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
        self.fb.fill_rect_alpha(0, MACOS_MENU_BAR_H, w, h.saturating_sub(MACOS_MENU_BAR_H), Color::rgb(8, 12, 22), 196);

        let title = if zh {
            "调度中心 Mission Control — 虚拟桌面 Spaces 1..4 (Ctrl+1..4 / 点击切换)"
        } else {
            "Mission Control — Virtual Desktops Spaces 1..4 (Ctrl+1..4 / Click to Switch)"
        };
        self.fb.draw_str_centered_shadowed(0, MACOS_MENU_BAR_H + 14, w, title, color::WHITE);

        let card_gap = 16usize;
        let strip_w = w.saturating_sub(64).min(860);
        let card_w = (strip_w.saturating_sub(card_gap * 3)) / 4;
        let card_h = 84usize;
        let sx0 = (w.saturating_sub(strip_w)) / 2;
        let sy0 = MACOS_MENU_BAR_H + 38;

        for sp in 0..4 {
            let cx = sx0 + sp * (card_w + card_gap);
            let active = sp == self.active_space;
            let vis_arr = if active { &self.vis } else { &self.space_vis[sp] };
            let open_cnt = vis_arr.iter().filter(|&&v| v == WindowVis::Open).count();
            let bg = if active { Color::rgb(26, 56, 110) } else { Color::rgb(24, 30, 44) };
            self.fb.draw_soft_shadow(cx, sy0, card_w, card_h, 12, 8, 4, 110);
            self.fb.fill_rounded_rect(cx, sy0, card_w, card_h, 12, bg);
            self.fb.draw_rounded_rect_outline(
                cx,
                sy0,
                card_w,
                card_h,
                12,
                if active { Color::rgb(64, 172, 255) } else { Color::rgb(68, 78, 102) },
            );
            let lbl = if zh {
                format!("桌面 {}", sp + 1)
            } else {
                format!("Desktop {}", sp + 1)
            };
            self.fb.draw_str_centered(cx, sy0 + 14, card_w, &lbl, color::WHITE, None);
            let sub = if zh {
                format!("{} 个打开窗口", open_cnt)
            } else {
                format!("{} open window(s)", open_cnt)
            };
            self.fb.draw_str_centered(cx, sy0 + 36, card_w, &sub, Color::rgb(186, 206, 236), None);
            // Mini window pills
            let mut px = cx + 12;
            for idx in 0..WIN_COUNT {
                if vis_arr[idx] == WindowVis::Open && px + 14 <= cx + card_w - 10 {
                    self.fb.fill_rounded_rect(px, sy0 + 58, 12, 12, 3, pal.accent_bright);
                    px += 16;
                }
            }
        }

        // Open windows in current Space below the strip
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
        self.fb.draw_str_centered(0, wy0, w, &sub_hdr, Color::rgb(174, 194, 224), None);

        let cols = 3usize;
        let wcard_w = (strip_w.saturating_sub(card_gap * 2)) / cols;
        let wcard_h = 92usize;
        for (slot, &idx) in open_wins.iter().enumerate() {
            let col = slot % cols;
            let row = slot / cols;
            let wx = sx0 + col * (wcard_w + card_gap);
            let wy = wy0 + 24 + row * (wcard_h + 14);
            if wy + wcard_h + 24 > h {
                break;
            }
            self.fb.fill_rounded_rect(wx, wy, wcard_w, wcard_h, 12, Color::rgb(26, 32, 46));
            self.fb.draw_rounded_rect_outline(wx, wy, wcard_w, wcard_h, 12, Color::rgb(78, 92, 124));
            icons::draw_dock_icon(&mut self.fb, wx + 14, wy + 22, 44, idx);
            self.fb.draw_str_clipped(wx + 68, wy + 26, wcard_w.saturating_sub(80), self.wins[idx].title, color::WHITE, None);
            let dim = format!("{}x{}", self.wins[idx].w, self.wins[idx].h);
            self.fb.draw_str_clipped(wx + 68, wy + 48, wcard_w.saturating_sub(80), &dim, pal.text_muted, None);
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
        self.fb.draw_str_clipped(hx + 14, hy + 10, 64, lbl, pal.text_primary, None);
        self.fb.draw_str_clipped(hx + hw.saturating_sub(44), hy + 10, 36, &pct_str, pal.accent_bright, None);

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

    fn draw_toast_overlay(&mut self) {
        let Some((ref title, ref body, _)) = self.toast else {
            return;
        };
        let tw = 292usize.min(self.fb.width().saturating_sub(24));
        let th = 54usize;
        let tx = self.fb.width().saturating_sub(tw + 12);
        let ty = MACOS_MENU_BAR_H + 10;
        let pal = self.theme.palette();
        let is_light = pal.dock_bg.r > 180;
        self.fb.draw_soft_shadow(tx, ty, tw, th, 12, 10, 5, 112);
        self.fb.draw_glass_panel(
            tx,
            ty,
            tw,
            th,
            12,
            pal.dock_bg,
            if is_light { 176 } else { 154 },
            color::WHITE,
            if is_light { 96 } else { 40 },
            true,
        );
        icons::draw_dock_icon(&mut self.fb, tx + 10, ty + 11, 32, 7);
        self.fb.draw_str_clipped(tx + 50, ty + 11, tw.saturating_sub(62), title, pal.text_primary, None);
        self.fb.draw_str_clipped(tx + 50, ty + 29, tw.saturating_sub(62), body, pal.text_muted, None);
    }

    fn handle_menu_click(&mut self, mx: usize, my: usize) -> bool {
        let Some(mid) = self.menu_open else {
            return false;
        };

        if self.ui_plugin == UiPluginId::Classic {
            let (sx, sy, sw, sh) = self.classic_menu_rect();
            if mx < sx || mx >= sx + sw || my < sy + 4 || my >= sy + sh - 4 {
                self.menu_open = None;
                return false;
            }
            let idx = (my - (sy + 4)) / CLASSIC_ITEM_H;
            self.menu_open = None;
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

        let (sx, sy, sw, sh, count) = self.macos_menu_rect(mid);
        if mx < sx || mx >= sx + sw || my < sy + 4 || my >= sy + sh - 4 {
            self.menu_open = None;
            return false;
        }
        let idx = (my - (sy + 4)) / 20;
        if idx >= count {
            self.menu_open = None;
            return false;
        }
        self.menu_open = None;
        let active_idx = self.z_order[WIN_COUNT - 1];
        match (mid, idx) {
            (0, 0) => self.open_and_focus(0),
            (0, 1) => self.open_and_focus(6),
            (0, 2) => self.open_and_focus(7),
            (0, 3) => {
                self.spotlight_open = true;
                self.spotlight_query.clear();
            }
            (0, 4) => {
                crate::serial_println!("[wmos] reboot requested");
                cpu::reboot();
            }
            (0, 5) => {
                crate::serial_println!("[wmos] poweroff requested");
                cpu::shutdown();
            }
            (1, 0) => self.open_and_focus(0),
            (1, 1) => self.minimize_window(active_idx),
            (1, 2) => self.close_window(active_idx),
            (2, 0) => self.open_and_focus(1),
            (2, 1) => {
                self.finder.refresh();
                self.open_and_focus(2);
            }
            (2, 2) => self.open_and_focus(3),
            (2, 3) => self.open_and_focus(4),
            (2, 4) => self.open_and_focus(6),
            (2, 5) => self.open_and_focus(5),
            (3, 0) => self.set_theme(Theme::Dark),
            (3, 1) => self.set_theme(Theme::Light),
            (3, 2) => self.set_theme(Theme::Ocean),
            (3, 3) => self.set_theme(Theme::Amber),
            (3, 4) => {
                let _ = self.cycle_wallpaper_and_persist();
            }
            (3, 5) => self.toggle_show_desktop(),
            (4, 0) => self.set_ui_plugin(UiPluginId::MacOs),
            (4, 1) => self.set_ui_plugin(UiPluginId::IpadOs),
            (4, 2) => self.set_ui_plugin(UiPluginId::Ios),
            (4, 3) => self.set_ui_plugin(UiPluginId::Classic),
            (4, 4) => self.set_ui_plugin(UiPluginId::Terminal),
            (4, 5) => self.set_ui_plugin(UiPluginId::Kiosk),
            _ => {}
        }
        true
    }

    fn spotlight_matches(&self) -> Vec<SpotlightMatch> {
        let q = self.spotlight_query.to_ascii_lowercase();
        let mut list = Vec::new();
        for (idx, &lbl) in TAB_LABELS.iter().enumerate() {
            let full = format!("{} - {}", lbl, self.wins[idx].title);
            if q.is_empty() || full.to_ascii_lowercase().contains(&q) {
                list.push(SpotlightMatch {
                    label: full,
                    kind: "App",
                    target: SpotlightTarget::App(idx),
                });
            }
        }
        for p in pkg::installed() {
            let full = format!("{} ({})", p.display_name, p.bundle_name);
            if q.is_empty() || full.to_ascii_lowercase().contains(&q) || p.id.contains(&q) {
                list.push(SpotlightMatch {
                    label: full,
                    kind: "Pkg",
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
            if q.is_empty()
                || full.to_ascii_lowercase().contains(&q)
                || rec.id.to_ascii_lowercase().contains(&q)
            {
                list.push(SpotlightMatch {
                    label: full,
                    kind: "Pkg",
                    target: SpotlightTarget::Pkg(rec.id),
                });
            }
        }
        for &pid in &UiPluginId::ALL {
            let full = format!("UI: {} ({})", pid.name(), pid.id());
            if q.is_empty() || full.to_ascii_lowercase().contains(&q) {
                list.push(SpotlightMatch {
                    label: full,
                    kind: "UI ",
                    target: SpotlightTarget::Ui(pid),
                });
            }
        }
        for th in [Theme::Dark, Theme::Light, Theme::Ocean, Theme::Amber] {
            let full = format!("Theme: {}", th.name());
            if q.is_empty() || full.to_ascii_lowercase().contains(&q) {
                list.push(SpotlightMatch {
                    label: full,
                    kind: "Thm",
                    target: SpotlightTarget::Theme(th),
                });
            }
        }
        if !q.is_empty() {
            for &preset in &wallpaper::PRESETS {
                let full = format!("Wallpaper: {}", preset);
                if full.to_ascii_lowercase().contains(&q) || "wallpaper".contains(&q) {
                    list.push(SpotlightMatch {
                        label: full,
                        kind: "BG ",
                        target: SpotlightTarget::Wallpaper(String::from(preset)),
                    });
                }
            }
        }
        for f in fs::list() {
            if !q.is_empty() && f.name.to_ascii_lowercase().contains(&q) {
                list.push(SpotlightMatch {
                    label: f.name.clone(),
                    kind: "Doc",
                    target: SpotlightTarget::File(f.name),
                });
            }
        }
        list.truncate(7);
        list
    }

    fn activate_top_spotlight_match(&mut self) {
        let matches = self.spotlight_matches();
        self.spotlight_open = false;
        if let Some(first) = matches.into_iter().next() {
            match first.target {
                SpotlightTarget::App(idx) => {
                    if self.ui_plugin == UiPluginId::Terminal && idx != 1 {
                        self.set_ui_plugin(UiPluginId::MacOs);
                    }
                    if idx == 2 {
                        self.finder.refresh();
                    }
                    self.open_and_focus(idx);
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

    fn draw_spotlight_overlay(&mut self) {
        let w = self.fb.width();
        let h = self.fb.height();
        let pal = self.theme.palette();
        let sw = 420usize.min(w.saturating_sub(32));
        let sh = 200usize.min(h.saturating_sub(64));
        if sw < 180 || sh < 120 {
            return;
        }
        let sx = (w - sw) / 2;
        let sy = (h / 5).max(MACOS_MENU_BAR_H + 16);
        let is_light = pal.dock_bg.r > 180;

        self.fb.draw_soft_shadow(sx, sy, sw, sh, 14, 14, 7, 128);
        self.fb.draw_glass_panel(
            sx,
            sy,
            sw,
            sh,
            14,
            pal.dock_bg,
            if is_light { 205 } else { 190 },
            color::WHITE,
            if is_light { 145 } else { 72 },
            true,
        );

        self.fb.fill_rounded_rect_alpha(
            sx + 12,
            sy + 12,
            sw - 24,
            28,
            7,
            if is_light { color::WHITE } else { Color::rgb(0, 0, 0) },
            if is_light { 190 } else { 115 },
        );
        self.fb.draw_rounded_rect_outline_alpha(sx + 12, sy + 12, sw - 24, 28, 7, color::WHITE, 46);
        icons::draw_search_icon(&mut self.fb, sx + 20, sy + 20, pal.text_muted);
        let prompt = if self.spotlight_query.is_empty() {
            String::from(i18n::tr("Spotlight Search (app/pkg/ui/theme/file)...", "聚焦搜索 (应用 / 软件包 / 主题 / 文件)..."))
        } else {
            format!("{}_", self.spotlight_query)
        };
        let prompt_col = if self.spotlight_query.is_empty() {
            pal.text_muted
        } else {
            pal.text_primary
        };
        draw_clipped_line(&mut self.fb, sx + 38, sy + 22, sw - 56, sy + 38, &prompt, prompt_col);

        let matches = self.spotlight_matches();
        for (i, m) in matches.iter().enumerate() {
            let ry = sy + 48 + i * 20;
            if ry + 16 > sy + sh {
                break;
            }
            if i == 0 {
                self.fb.fill_rounded_rect(sx + 12, ry - 2, sw - 24, 18, 4, pal.accent);
            }
            let fg = if i == 0 { color::WHITE } else { pal.text_primary };
            let line = format!("[{}] {}", m.kind, m.label);
        draw_clipped_line(&mut self.fb, sx + 18, ry + 3, sw - 36, ry + 16, &line, fg);
        }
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
        for sc in icons_list.iter() {
            let (cx, cy, cw, ch) = self.icon_rect(sc);
            let sel = self.selected_icon.as_deref() == Some(sc.id.as_str());
            if sel {
                self.fb.fill_rounded_rect_alpha(cx, cy, cw, ch, 9, color::WHITE, 44);
                self.fb.draw_rounded_rect_outline_alpha(cx, cy, cw, ch, 9, pal.accent_bright, 195);
            }

            let icon_s = 42usize;
            let tx = cx + cw.saturating_sub(icon_s) / 2;
            let ty = cy + 4;
            icons::draw_desktop_icon(&mut self.fb, tx, ty, icon_s, sc, trash_cnt);

            if sc.id == "trash" && trash_cnt > 0 {
                let badge = format!("{}", trash_cnt.min(99));
                let bw = (badge.len() * 8 + 6).max(15);
                let bx = tx + icon_s.saturating_sub(bw - 4);
                let by = ty.saturating_sub(1);
                self.fb.fill_rounded_rect(bx, by, bw, 14, 7, color::DOT_RED);
                self.fb.draw_rounded_rect_outline_alpha(bx, by, bw, 14, 7, color::WHITE, 175);
                self.fb.draw_str_centered(bx, by + 3, bw, &badge, color::WHITE, None);
            } else if !sc.is_builtin {
                self.fb.fill_rounded_rect(tx.saturating_sub(1), ty + icon_s - 11, 12, 12, 3, color::WHITE);
                self.fb.draw_char(tx + 1, ty + icon_s - 10, '^', Color::rgb(18, 24, 38), None);
            }

            let disp_label = shortcuts::display_label(sc);
            let lw = font::text_width(&disp_label).min(cw.saturating_sub(4));
            let pill_w = lw + 10;
            let px = cx + cw.saturating_sub(pill_w) / 2;
            let py = ty + icon_s + 5;
            if sel {
                self.fb.fill_rounded_rect(px, py, pill_w, 16, 6, pal.accent);
                self.fb.draw_str_clipped(px + 5, py + 4, lw, &disp_label, color::WHITE, None);
            } else {
                // Clean floating macOS Sequoia desktop label with soft dual-tap ambient shadow
                self.fb.draw_str_shadowed_soft(px + 5, py + 4, lw, &disp_label, color::WHITE);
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
                    items.push((i18n::tr("New Note", "新建文本文档"), 1));
                    items.push((i18n::tr("Next Wallpaper", "切换下一张壁纸"), 2));
                    items.push((i18n::tr("Open Terminal", "打开终端"), 3));
                    items.push((i18n::tr("System Settings", "系统设置"), 4));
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
        self.fb.draw_soft_shadow(mx, my, mw, mh, 11, 14, 6, 128);
        self.fb.draw_glass_panel(
            mx,
            my,
            mw,
            mh,
            11,
            pal.dock_bg,
            if is_light { 222 } else { 206 },
            color::WHITE,
            if is_light { 140 } else { 78 },
            true,
        );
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
                    7,
                    pal.accent,
                    215,
                );
            }
            let fg = if hovered {
                color::WHITE
            } else if *act == 12 {
                color::TERM_AMBER
            } else {
                pal.text_primary
            };
            ttf::draw_str(
                &mut self.fb,
                mx + 14,
                iy + 6,
                lbl,
                13,
                fg,
                mw.saturating_sub(24),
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
            23 | _ => {}
        }
        true
    }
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
        let win_w = ww.saturating_sub(20).max(160);
        let top_h = (wh * 48) / 100;
        let bot_h = wh.saturating_sub(top_h + 18);
        (
            (wx + 10, wy + 6, win_w, top_h),
            (wx + 10, wy + top_h + 12, win_w, bot_h),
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

    let bw = 594usize.min(ww.saturating_sub(left_strip + 24));
    let bh = 448usize.min(wh.saturating_sub(24));
    let bx = if ww >= 1000 {
        wx + left_strip + 18
    } else {
        wx + ww.saturating_sub(bw) / 2
    };
    let r9 = (bx, wy + 18, bw, bh);

    let qw = 592usize.min(ww.saturating_sub(left_strip + 24));
    let qh = 420usize.min(wh.saturating_sub(24));
    let qx = if ww >= 1000 {
        wx + left_strip + 22
    } else {
        wx + ww.saturating_sub(qw) / 2
    };
    let r10 = (qx, wy + 22, qw, qh);

    let mw = 756usize.min(ww.saturating_sub(left_strip + 24));
    let mh = 444usize.min(wh.saturating_sub(24));
    let mx_w = if ww >= 1000 {
        wx + left_strip + 26
    } else {
        wx + ww.saturating_sub(mw) / 2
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

#[allow(clippy::too_many_arguments)]
fn render_system_info_content(
    fb: &mut Framebuffer,
    win: &Window,
    summary: &BootSummary,
    vmm_ok: bool,
    theme: Theme,
    ui_plugin: UiPluginId,
    mouse_pos: (usize, usize),
    mouse_buttons: u8,
) {
    let (ox, oy) = win.client_origin();
    let pad_x = 12usize;
    let pad_y = 8usize;
    let x = ox + pad_x;
    let mut y = oy + pad_y;
    let max_w = win.w.saturating_sub(pad_x * 2 + 2);
    let max_y = win.y + win.h.saturating_sub(6);
    let line_step = if win.h >= 370 { 15usize } else { 13usize };
    let pal = theme.palette();
    let mut line = StackBuf::<96>::new();

    draw_clipped_line(
        fb,
        x,
        y,
        max_w,
        max_y,
        "OS      : wmos v66.0.0 (Video Stream + C99 Make + WebPKI + Super Device)",
        pal.text_primary,
    );
    y += line_step;

    let _ = write!(
        line,
        "UI/Theme: {} | {} ({},{})",
        ui_plugin.name(),
        theme.name(),
        mouse_pos.0,
        mouse_pos.1
    );
    draw_clipped_line(fb, x, y, max_w, max_y, line.as_str(), pal.accent_bright);
    y += line_step;
    line.clear();

    let lic = license::info();
    let _ = write!(
        line,
        "Mode/Lic: {} | {} | Apps {}/{}",
        lic.mode.as_str(),
        lic.tier.code(),
        pkg::installed().len(),
        pkg::catalog().len()
    );
    draw_clipped_line(fb, x, y, max_w, max_y, line.as_str(), color::TERM_GREEN);
    y += line_step;
    line.clear();

    let dt = rtc::read();
    let _ = write!(
        line,
        "RTC     : {:04}-{:02}-{:02} {:02}:{:02}:{:02} | btn={:#x}",
        dt.year, dt.month, dt.day, dt.hour, dt.minute, dt.second, mouse_buttons
    );
    draw_clipped_line(fb, x, y, max_w, max_y, line.as_str(), color::TERM_CYAN);
    y += line_step;

    line.clear();
    let _ = write!(
        line,
        "Display : {}x{} {}bpp | DB={}",
        summary.fb.width,
        summary.fb.height,
        summary.fb.bpp,
        if fb.is_double_buffered() { "ON" } else { "OFF" }
    );
    draw_clipped_line(fb, x, y, max_w, max_y, line.as_str(), pal.text_primary);
    y += line_step;

    let p = pmm::stats();
    let free_mib = (p.free_frames as u64 * PAGE_SIZE) / MIB;
    let total_mib = (p.total_frames as u64 * PAGE_SIZE) / MIB;
    line.clear();
    let _ = write!(line, "PMM     : {} / {} MiB free", free_mib, total_mib);
    draw_clipped_line(fb, x, y, max_w, max_y, line.as_str(), color::TERM_GREEN);
    y += line_step;

    let bar_h = 10usize;
    if y + bar_h <= max_y {
        draw_progress_bar(
            fb,
            x,
            y,
            max_w.min(360),
            bar_h,
            p.free_frames as u64,
            (p.total_frames as u64).max(1),
            pal.accent,
            color::PROGRESS_BG,
            color::PROGRESS_BORDER,
        );
        y += bar_h + 5;
    }

    let hst = heap::stats();
    line.clear();
    let _ = write!(
        line,
        "Heap    : {}/{} KiB ({} allocs) | VMM {}",
        hst.used_bytes / 1024,
        hst.total_bytes / 1024,
        hst.alloc_count,
        if vmm_ok { "PASS" } else { "FAIL" }
    );
    draw_clipped_line(fb, x, y, max_w, max_y, line.as_str(), color::TERM_CYAN);
    y += line_step;

    if y + bar_h <= max_y {
        draw_progress_bar(
            fb,
            x,
            y,
            max_w.min(360),
            bar_h,
            hst.used_bytes as u64,
            (hst.total_bytes as u64).max(1),
            pal.accent_bright,
            color::PROGRESS_BG,
            color::PROGRESS_BORDER,
        );
        y += bar_h + 5;
    }

    let fst = fs::stats();
    let disk_cnt = fs::list_disk().len();
    let blk_cnt = block::list_disks().len();
    line.clear();
    let _ = write!(
        line,
        "Storage : RAMFS {} | {} disks ({} FAT32: {})",
        fst.file_count,
        blk_cnt,
        block::active_bus_name(),
        disk_cnt
    );
    draw_clipped_line(fb, x, y, max_w, max_y, line.as_str(), color::TERM_GREEN);
    y += line_step;

    let pci_cnt = pci::devices().len();
    let smp_s = smp::summary();
    let pstat = task::preempt_stats();
    let proc_cnt = crate::user::proc::list().len();
    line.clear();
    let _ = write!(
        line,
        "SMP/Proc: {}/{} CPUs | {} procs | {} sw ({} pre) | {} PCI",
        smp_s.online_cpus, smp_s.total_cpus, proc_cnt, pstat.total_switches, pstat.preemptions, pci_cnt
    );
    draw_clipped_line(fb, x, y, max_w, max_y, line.as_str(), pal.text_primary);
    y += line_step;

    line.clear();
    let net_col = if net::is_up() {
        let cfg = net::config();
        let (tx, rx) = nic::stats();
        let _ = write!(
            line,
            "Net     : {} {}.{}.{}.{} (TX {} / RX {})",
            nic::active_kind().name(),
            cfg.ip[0], cfg.ip[1], cfg.ip[2], cfg.ip[3], tx, rx
        );
        color::TERM_GREEN
    } else if nic::info().is_some() {
        let _ = write!(line, "Net     : {} down", nic::active_kind().name());
        color::TERM_AMBER
    } else {
        let _ = write!(line, "Net     : offline");
        pal.text_muted
    };
    draw_clipped_line(fb, x, y, max_w, max_y, line.as_str(), net_col);
    y += line_step;

    let ticks = pit::ticks();
    let secs = pit::uptime_secs();
    let usb_cnt = crate::drivers::xhci::info().map(|u| u.devices.len()).unwrap_or(0);
    let (aud_vol, aud_mute, _) = crate::drivers::audio::mixer_state();
    let aud_tag = crate::drivers::audio::info().map(|a| a.backend.name()).unwrap_or("none");
    line.clear();
    let _ = write!(
        line,
        "USB/Aud : {} USB | {} {}%{} | {:02}:{:02}:{:02} ({}t)",
        usb_cnt,
        aud_tag,
        aud_vol,
        if aud_mute { "M" } else { "" },
        secs / 3600,
        (secs % 3600) / 60,
        secs % 60,
        ticks
    );
    draw_clipped_line(fb, x, y, max_w, max_y, line.as_str(), pal.text_muted);
    y += line_step;

    line.clear();
    if httpd::is_enabled() {
        let _ = write!(
            line,
            "Services: HTTP :{} ON ({} req) | {} snaps",
            httpd::HTTP_PORT,
            httpd::request_count(),
            sandbox::snap_list().len()
        );
    } else {
        let _ = write!(
            line,
            "Services: Personal Mode (HTTP :8080 OFF) | {} IoT",
            iot::list().len()
        );
    }
    draw_clipped_line(fb, x, y, max_w, max_y, line.as_str(), color::TERM_CYAN);
    y += line_step;

    let wdt = task::wdt_stats();
    let disk_mode = if fs::is_disk_readonly() { "RO" } else { "RW" };
    line.clear();
    let _ = write!(
        line,
        "WDT/Disk: {} ({}k) | Disk: {} | Trash {}",
        if wdt.healthy { "OK" } else { "WARN" },
        wdt.kicks,
        disk_mode,
        fs::list_trash().len()
    );
    draw_clipped_line(
        fb,
        x,
        y,
        max_w,
        max_y,
        line.as_str(),
        if wdt.healthy { color::TERM_GREEN } else { color::TERM_AMBER },
    );
    y += line_step + 2;

    if y + 4 <= max_y {
        fb.draw_hline(x, y, max_w, pal.win_border);
        y += 8;
    }

    let checklist: [(&str, Color); 3] = [
        ("[OK] Kernel  : GDT/IDT/PMM/VMM/Heap/WDT", color::TERM_GREEN),
        ("[OK] Security: Zero-Trust Ed25519 + WebPKI CA + TLS 1.3 + QQ E2EE", color::TERM_GREEN),
        ("[OK] Runtime : QuickJS ES2023 + Chrome + QQ", color::TERM_GREEN),
    ];
    for &(item, col) in &checklist {
        if y + 8 > max_y {
            break;
        }
        draw_clipped_line(fb, x, y, max_w, max_y, item, col);
        y += line_step;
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
    let prefix = term.prompt_str();
    let mut line_buf = StackBuf::<256>::new();
    let _ = write!(line_buf, "{}{}", prefix, term.input_str());
    draw_clipped_line(fb, x, y, max_w, max_y, line_buf.as_str(), color::TEXT_PRIMARY);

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

    fb.fill_rect(tx, ty, tw, th, pal.term_bg);
    fb.draw_rect_outline(tx, ty, tw, th, 1, pal.win_border);

    let x = tx + 12;
    let y0 = ty + 10;
    let max_w = tw.saturating_sub(24);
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
    let x = tx + 12;
    let y0 = ty + 10;
    let max_w = tw.saturating_sub(24);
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

    fb.fill_rect(x, y, max_w, 10, pal.term_bg);
    draw_prompt_line(fb, x, y, max_w, max_y, term, blink_on, pal);
}

/// Self-test for v66.0.0 Desktop features: Liquid Glass ContextMenu clamping & hit-testing,
/// Finder file extension associations, and SystemPrefs config round-trip.
#[allow(dead_code)]
pub fn desktop_v64_selftest() -> bool {
    let mut cm = ContextMenuState::hidden();
    let starts_hidden = !cm.visible;

    cm.open_at(1270, 790, ContextMenuKind::Desktop, None, None, 1280, 800);
    let desk_entries = DesktopState::ctx_menu_entries(&cm);
    let (gx, gy, gw, gh) = cm.clamped_rect(1280, 800, desk_entries.len());
    let desk_clamped = cm.visible
        && desk_entries.len() == 5
        && gx >= 4
        && gy >= 4
        && gx + gw <= 1280
        && gy + gh <= 800;
    let desk_hit_ok = cm.hit_test_item(gx + 20, gy + CTX_MENU_PAD_Y + 4, 1280, 800, 5) == Some(0)
        && cm.hit_test_item(
            gx + 20,
            gy + CTX_MENU_PAD_Y + 4 * CTX_MENU_ITEM_H + 4,
            1280,
            800,
            5,
        ) == Some(4)
        && cm.hit_test_item(gx.saturating_sub(2), gy + 10, 1280, 800, 5).is_none()
        && cm.hit_test_item(gx + gw + 2, gy + 10, 1280, 800, 5).is_none();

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

/// Self-test for v66.0.0 Desktop UX upgrades: Finder `.wapp` classification,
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
