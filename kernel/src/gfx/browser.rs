//! Pure-integer `#![no_std]` macOS Chrome-style native web & 4K local photo browser.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use crate::arch::{pit, rtc};
use crate::drivers::keyboard::KeyEvent;
use crate::fs;
use crate::gfx::clipboard;
use crate::gfx::color::{self, Color, ThemePalette};
use crate::gfx::fb::Framebuffer;
use crate::gfx::{i18n, ttf};
use crate::gfx::ui::{BORDER_W, Window};
use crate::gfx::wallpaper;
use crate::gfx::web_engine::{self, SpaComplexityReport, WebStorageStore};
use crate::net::{self, httpd, tcp, tls};

const MAX_TABS: usize = 6;
const MAX_GLOBAL_HISTORY: usize = 120;
const MAX_CLOSED_TABS: usize = 16;
const ZOOM_MIN: u16 = 75;
const ZOOM_MAX: u16 = 150;
const ZOOM_STEP: i16 = 10;
const SIDEBAR_W: usize = 192;
const TAB_BAR_H: usize = 28;
const NAV_BAR_H: usize = 32;
const BOOKMARK_BAR_H: usize = 22;
const FIND_BAR_H: usize = 26;
const SPA_BANNER_H: usize = 30;
const CHROME_TOP_H: usize = TAB_BAR_H + NAV_BAR_H + BOOKMARK_BAR_H;
const LINE_SCROLL_PX: usize = 18;
const MAX_PREVIEW_W: usize = 380;
const MAX_PREVIEW_H: usize = 220;
const MAX_OMNIBOX_BYTES: usize = 256;
const MAX_FIND_BYTES: usize = 96;
const USER_BOOKMARKS_PATH: &str = "home/wmos/.wmos_bookmarks";

const BOOKMARKS: [(&str, &str, &str); 7] = [
    ("New Tab", "新标签页", "chrome://newtab"),
    ("Test Web", "测试网页", "http://10.0.2.2:18080/welcome.html"),
    ("4K Photo", "4K相片", "file:///home/wmos/Pictures/sequoia_4k.jpg"),
    ("CN Guide", "中文指南", "file:///home/wmos/Documents/cn_guide.txt"),
    ("Bookmarks", "书签", "chrome://bookmarks"),
    ("Downloads", "下载", "chrome://downloads"),
    ("Version", "版本兼容", "chrome://version"),
];

#[derive(Clone, Debug, PartialEq, Eq)]
struct BookmarkEntry {
    title: String,
    url: String,
}

#[derive(Clone, PartialEq, Eq)]
pub enum BrowserAction {
    None,
    SetWallpaper(String),
    OpenFile(String),
}

#[derive(Clone)]
pub enum PageBlock {
    Heading(u8, String),
    Paragraph(String),
    Link { text: String, href: String },
    Code(String),
    Rule,
    Image { w: usize, h: usize, pixels: Vec<Color>, source: String },
    InfoBanner { title: String, body: String, action_url: Option<String> },
    StyledCard { title: String, body: String, bg: Color, fg: Color, accent: Color },
    FormInput {
        id: String,
        name: String,
        placeholder: String,
        value: String,
        form_idx: usize,
        is_password: bool,
    },
    ActionButton {
        label: String,
        onclick_js: Option<String>,
        form_idx: Option<usize>,
        bg: Color,
    },
}

#[derive(Clone)]
struct FormMeta {
    action: String,
    method: String,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum UrlBadge {
    Local,
    Http,
    Https,
    HttpsCa,
    File,
    TlsWarn,
}

impl UrlBadge {
    const fn label(self) -> &'static str {
        match self {
            Self::Local => "LOCAL",
            Self::Http => "HTTP",
            Self::Https => "TLS 1.3",
            Self::HttpsCa => "TLS 1.3 CA",
            Self::File => "FILE",
            Self::TlsWarn => "TLS!",
        }
    }

    const fn colors(self, is_light: bool) -> (Color, Color) {
        match self {
            Self::Local => {
                if is_light {
                    (Color::rgb(224, 236, 255), Color::rgb(26, 115, 232))
                } else {
                    (Color::rgb(34, 52, 82), Color::rgb(138, 180, 248))
                }
            }
            Self::Http => {
                if is_light {
                    (Color::rgb(254, 243, 199), Color::rgb(217, 119, 6))
                } else {
                    (Color::rgb(68, 48, 22), Color::rgb(251, 191, 36))
                }
            }
            Self::Https | Self::HttpsCa => {
                if is_light {
                    (Color::rgb(209, 250, 229), Color::rgb(6, 95, 70))
                } else {
                    (Color::rgb(16, 72, 54), Color::rgb(110, 231, 183))
                }
            }
            Self::File => {
                if is_light {
                    (Color::rgb(240, 234, 214), Color::rgb(146, 92, 12))
                } else {
                    (Color::rgb(64, 52, 28), Color::rgb(253, 214, 99))
                }
            }
            Self::TlsWarn => {
                if is_light {
                    (Color::rgb(252, 224, 222), Color::rgb(197, 34, 31))
                } else {
                    (Color::rgb(78, 34, 34), Color::rgb(242, 139, 130))
                }
            }
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SidebarTab {
    Bookmarks,
    History,
    Downloads,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ReaderTheme {
    Light,
    Sepia,
    Slate,
    Night,
}

impl ReaderTheme {
    const fn label(self) -> &'static str {
        match self {
            Self::Light => "Light",
            Self::Sepia => "Sepia",
            Self::Slate => "Slate",
            Self::Night => "Night",
        }
    }

    const fn colors(self) -> (Color, Color, Color, Color) {
        match self {
            Self::Light => (
                Color::rgb(255, 255, 255),
                Color::rgb(24, 24, 27),
                Color::rgb(96, 102, 112),
                Color::rgb(220, 224, 232),
            ),
            Self::Sepia => (
                Color::rgb(248, 241, 227),
                Color::rgb(56, 42, 28),
                Color::rgb(122, 104, 84),
                Color::rgb(222, 210, 188),
            ),
            Self::Slate => (
                Color::rgb(52, 56, 66),
                Color::rgb(234, 238, 246),
                Color::rgb(166, 174, 190),
                Color::rgb(78, 84, 98),
            ),
            Self::Night => (
                Color::rgb(20, 22, 26),
                Color::rgb(236, 234, 228),
                Color::rgb(152, 150, 144),
                Color::rgb(52, 56, 64),
            ),
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
enum ClickTarget {
    SwitchTab(usize),
    CloseTab(usize),
    NewTab,
    TogglePinActiveTab,
    ReopenClosedTab,
    ToggleSidebar,
    SelectSidebarTab(SidebarTab),
    ClearHistory,
    Back,
    Forward,
    Reload,
    Home,
    FocusOmnibox,
    ToggleBookmark,
    RemoveBookmark(String),
    ToggleReader,
    ToggleReaderModeOnly,
    SetReaderTheme(ReaderTheme),
    ZoomOut,
    ZoomReset,
    ZoomIn,
    ToggleLinuxChrome,
    OpenSpaInLinuxChrome,
    DismissSpaBanner,
    StartLinuxMicroVm,
    StopLinuxMicroVm,
    CycleMicroVmRam,
    FocusFind,
    ToggleFindCase,
    ClearFind,
    FindPrev,
    FindNext,
    FindClose,
    Navigate(String),
    SetWallpaper(String),
    OpenFile(String),
    FocusInput(usize),
    ClickButton(usize),
}

#[derive(Clone)]
struct ClickRegion {
    x: usize,
    y: usize,
    w: usize,
    h: usize,
    target: ClickTarget,
}

impl ClickRegion {
    #[inline]
    fn contains(&self, px: usize, py: usize) -> bool {
        px >= self.x
            && px < self.x.saturating_add(self.w)
            && py >= self.y
            && py < self.y.saturating_add(self.h)
    }
}

enum ParsedUrl {
    Chrome(String),
    File(String),
    Https {
        raw: String,
        host: String,
        port: u16,
        path: String,
        fallback_http: String,
    },
    Http {
        raw: String,
        host: String,
        port: u16,
        path: String,
    },
}

struct BrowserTab {
    url: String,
    title: String,
    badge: UrlBadge,
    blocks: Vec<PageBlock>,
    forms: Vec<FormMeta>,
    is_newtab: bool,
    is_version: bool,
    scroll_y: usize,
    content_h: usize,
    viewport_h: usize,
    history: Vec<String>,
    history_idx: usize,
    zoom_pct: u16,
    pinned: bool,
    spa_report: SpaComplexityReport,
    spa_banner_dismissed: bool,
}

impl BrowserTab {
    fn new_empty() -> Self {
        Self {
            url: String::from("chrome://newtab"),
            title: String::from("New Tab"),
            badge: UrlBadge::Local,
            blocks: Vec::new(),
            forms: Vec::new(),
            is_newtab: true,
            is_version: false,
            scroll_y: 0,
            content_h: 0,
            viewport_h: 0,
            history: alloc::vec![String::from("chrome://newtab")],
            history_idx: 0,
            zoom_pct: 100,
            pinned: false,
            spa_report: SpaComplexityReport::default(),
            spa_banner_dismissed: false,
        }
    }

    fn can_back(&self) -> bool {
        self.history_idx > 0
    }

    fn can_forward(&self) -> bool {
        self.history_idx + 1 < self.history.len()
    }
}

pub struct BrowserApp {
    tabs: Vec<BrowserTab>,
    active_tab: usize,
    omnibox: String,
    omnibox_cursor: usize,
    omnibox_focused: bool,
    omnibox_selected: bool,
    focused_input_block: Option<usize>,
    proxy: Option<([u8; 4], u16)>,
    click_regions: Vec<ClickRegion>,
    last_screen_w: usize,
    last_screen_h: usize,
    last_res_tier: &'static str,
    user_bookmarks: Vec<BookmarkEntry>,
    reader_mode: bool,
    reader_popover_open: bool,
    reader_theme: ReaderTheme,
    sidebar_open: bool,
    sidebar_tab: SidebarTab,
    global_history: Vec<(String, String, u8, u8)>,
    closed_tabs: Vec<String>,
    linux_chrome_mode: bool,
    last_linux_mouse: Option<(i32, i32)>,
    last_linux_frame_seq: u32,
    find_open: bool,
    find_focused: bool,
    find_case_sensitive: bool,
    find_query: String,
    find_matches: usize,
    find_current: usize,
    pending_find_scroll: bool,
    hover_target: Option<ClickTarget>,
    hover_scrollbar: bool,
    scrollbar_rect: Option<(usize, usize, usize, usize)>,
    web_storage: WebStorageStore,
}

impl BrowserApp {
    pub fn new() -> Self {
        let mut app = Self {
            tabs: alloc::vec![BrowserTab::new_empty()],
            active_tab: 0,
            omnibox: String::from("chrome://newtab"),
            omnibox_cursor: "chrome://newtab".len(),
            omnibox_focused: true,
            omnibox_selected: true,
            focused_input_block: None,
            proxy: None,
            click_regions: Vec::new(),
            last_screen_w: 1280,
            last_screen_h: 800,
            last_res_tier: "HD",
            user_bookmarks: load_user_bookmarks(),
            reader_mode: false,
            reader_popover_open: false,
            reader_theme: ReaderTheme::Sepia,
            sidebar_open: false,
            sidebar_tab: SidebarTab::Bookmarks,
            global_history: Vec::new(),
            closed_tabs: Vec::new(),
            linux_chrome_mode: false,
            last_linux_mouse: None,
            last_linux_frame_seq: 0,
            find_open: false,
            find_focused: false,
            find_case_sensitive: false,
            find_query: String::new(),
            find_matches: 0,
            find_current: 0,
            pending_find_scroll: false,
            hover_target: None,
            hover_scrollbar: false,
            scrollbar_rect: None,
            web_storage: WebStorageStore::load_from_disk(),
        };
        app.load_into_active("chrome://newtab", false);
        app.focus_omnibox();
        app
    }

    /// Returns the active tab's SPA complexity report.
    #[allow(dead_code)]
    pub fn active_spa_report(&self) -> SpaComplexityReport {
        self.tabs
            .get(self.active_tab)
            .map_or(SpaComplexityReport::default(), |t| t.spa_report)
    }

    /// Analyzes HTML + URL for heavy-SPA signals and updates the active tab's MicroVM banner state.
    #[allow(dead_code)]
    pub fn inspect_html_spa(&mut self, url: &str, html: &str) -> SpaComplexityReport {
        let rep = web_engine::analyze_spa_complexity(html, url);
        if let Some(tab) = self.tabs.get_mut(self.active_tab) {
            tab.spa_report = rep;
            tab.spa_banner_dismissed = false;
        }
        rep
    }

    /// Writes a per-origin W3C `localStorage` entry for the active tab and persists when mounted.
    #[allow(dead_code)]
    pub fn local_storage_set(&mut self, key: &str, value: &str) -> bool {
        let origin = String::from(self.active_url());
        if self.web_storage.set_item(&origin, key, value) {
            let _ = self.web_storage.save_to_disk();
            true
        } else {
            false
        }
    }

    /// Reads a per-origin W3C `localStorage` entry for the active tab.
    #[allow(dead_code)]
    pub fn local_storage_get(&self, key: &str) -> Option<&str> {
        let origin = self.active_url();
        self.web_storage.get_item(origin, key)
    }

    /// Removes a per-origin W3C `localStorage` entry for the active tab.
    #[allow(dead_code)]
    pub fn local_storage_remove(&mut self, key: &str) -> bool {
        let origin = String::from(self.active_url());
        if self.web_storage.remove_item(&origin, key) {
            let _ = self.web_storage.save_to_disk();
            true
        } else {
            false
        }
    }

    /// Clears all W3C `localStorage` keys for the active tab's origin.
    #[allow(dead_code)]
    pub fn local_storage_clear(&mut self) {
        let origin = String::from(self.active_url());
        self.web_storage.clear(&origin);
        let _ = self.web_storage.save_to_disk();
    }

    /// Returns the number of W3C `localStorage` items stored for the active tab's origin.
    #[allow(dead_code)]
    pub fn local_storage_len(&self) -> usize {
        let origin = self.active_url();
        self.web_storage.len(origin)
    }

    /// Returns a shared reference to the browser's persistent per-origin `WebStorageStore`.
    #[allow(dead_code)]
    pub fn web_storage(&self) -> &WebStorageStore {
        &self.web_storage
    }

    /// Returns a mutable reference to the browser's persistent per-origin `WebStorageStore`.
    #[allow(dead_code)]
    pub fn web_storage_mut(&mut self) -> &mut WebStorageStore {
        &mut self.web_storage
    }

    #[allow(dead_code)]
    pub fn set_active_zoom(&mut self, pct: u16) -> u16 {
        let clamped = pct.clamp(ZOOM_MIN, ZOOM_MAX);
        if let Some(tab) = self.tabs.get_mut(self.active_tab) {
            tab.zoom_pct = clamped;
        }
        clamped
    }

    #[allow(dead_code)]
    pub fn active_zoom(&self) -> u16 {
        self.tabs.get(self.active_tab).map_or(100, |t| t.zoom_pct)
    }

    #[allow(dead_code)]
    pub fn adjust_active_zoom(&mut self, delta: i16) -> u16 {
        let cur = self.active_zoom() as i16;
        let next = cur.saturating_add(delta).clamp(ZOOM_MIN as i16, ZOOM_MAX as i16) as u16;
        self.set_active_zoom(next)
    }

    #[allow(dead_code)]
    pub fn toggle_sidebar(&mut self) -> bool {
        self.sidebar_open = !self.sidebar_open;
        self.sidebar_open
    }

    #[allow(dead_code)]
    pub fn global_history_len(&self) -> usize {
        self.global_history.len()
    }

    #[allow(dead_code)]
    pub fn toggle_active_tab_pinned(&mut self) -> bool {
        if let Some(tab) = self.tabs.get_mut(self.active_tab) {
            tab.pinned = !tab.pinned;
            tab.pinned
        } else {
            false
        }
    }

    #[allow(dead_code)]
    pub fn tab_count(&self) -> usize {
        self.tabs.len()
    }

    #[allow(dead_code)]
    pub fn close_active_tab(&mut self) -> bool {
        let before = self.tabs.len();
        self.close_tab(self.active_tab);
        self.tabs.len() < before
    }

    #[allow(dead_code)]
    pub fn reopen_closed_tab(&mut self) -> bool {
        if self.tabs.len() >= MAX_TABS {
            return false;
        }
        let Some(url) = self.closed_tabs.pop() else {
            return false;
        };
        self.tabs.push(BrowserTab::new_empty());
        self.active_tab = self.tabs.len() - 1;
        self.load_into_active(&url, false);
        self.omnibox_focused = false;
        self.omnibox_selected = false;
        true
    }

    fn record_global_history(&mut self, url: &str, title: &str) {
        if url.is_empty() {
            return;
        }
        let dt = rtc::read();
        let clean_title = if title.trim().is_empty() { url } else { title.trim() };
        if let Some(last) = self.global_history.last_mut() {
            if last.0 == url {
                last.1 = String::from(clean_title);
                last.2 = dt.hour;
                last.3 = dt.minute;
                return;
            }
        }
        if self.global_history.len() >= MAX_GLOBAL_HISTORY {
            self.global_history.remove(0);
        }
        self.global_history.push((
            String::from(url),
            String::from(clean_title),
            dt.hour,
            dt.minute,
        ));
    }

    pub fn focus_omnibox(&mut self) {
        self.find_focused = false;
        self.omnibox_focused = true;
        self.omnibox_selected = true;
        self.omnibox = String::from(self.active_url());
        self.omnibox_cursor = self.omnibox.len();
    }

    pub fn navigate(&mut self, url: &str) {
        self.load_into_active(url, true);
        self.omnibox_focused = false;
        self.omnibox_selected = false;
    }

    pub fn open_linux_chrome_mode(&mut self, url: Option<&str>) {
        self.linux_chrome_mode = true;
        self.omnibox_focused = false;
        self.omnibox_selected = false;
        self.find_focused = false;
        self.focused_input_block = None;
        let target = url
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("https://qq.com/");
        self.omnibox = String::from(target);
        self.omnibox_cursor = self.omnibox.len();
        let snap = crate::arch::chrome_microvm::status_snapshot();
        if snap.frame_seq == 0 {
            if snap.assets.has_kernel() {
                if !snap.session_running {
                    let _ = crate::arch::chrome_microvm::start_session(None);
                }
            } else {
                let _ = crate::arch::chrome_microvm::run_hw_microvm_chrome_demo(target);
            }
        } else {
            let _ = crate::arch::chrome_microvm::navigate_url(target);
        }
    }

    /// Returns `true` when the MicroVM shared framebuffer published a newer `frame_seq` since last render.
    pub fn take_linux_frame_dirty(&mut self) -> bool {
        if !self.linux_chrome_mode {
            return false;
        }
        let seq = crate::arch::chrome_microvm::current_frame_seq();
        if seq != self.last_linux_frame_seq {
            self.last_linux_frame_seq = seq;
            true
        } else {
            false
        }
    }

    pub fn set_proxy(&mut self, ip: [u8; 4], port: u16) {
        self.proxy = Some((ip, port));
    }

    pub fn clear_proxy(&mut self) {
        self.proxy = None;
    }

    pub fn proxy_str(&self) -> String {
        match self.proxy {
            Some((ip, port)) => format!("{}.{}.{}.{}:{}", ip[0], ip[1], ip[2], ip[3], port),
            None => String::from("none"),
        }
    }

    pub fn active_url(&self) -> &str {
        self.tabs
            .get(self.active_tab)
            .map_or("chrome://newtab", |t| t.url.as_str())
    }

    pub fn wants_keyboard(&self) -> bool {
        true
    }

    pub fn scroll_by(&mut self, delta_lines: isize) {
        if self.linux_chrome_mode {
            let _ = crate::arch::chrome_microvm::push_input_event(
                crate::arch::microvm_dev::SharedInputEvent::mouse_wheel(delta_lines as i32, 0, 0),
            );
            return;
        }
        let Some(tab) = self.tabs.get_mut(self.active_tab) else {
            return;
        };
        let delta_px = delta_lines.saturating_mul(LINE_SCROLL_PX as isize);
        if delta_px < 0 {
            tab.scroll_y = tab.scroll_y.saturating_sub(delta_px.unsigned_abs());
        } else {
            tab.scroll_y = tab.scroll_y.saturating_add(delta_px as usize);
        }
        let max_scroll = tab.content_h.saturating_sub(tab.viewport_h);
        if tab.content_h > 0 && tab.scroll_y > max_scroll {
            tab.scroll_y = max_scroll;
        }
    }

    pub fn insert_text(&mut self, text: &str) -> bool {
        if text.is_empty() {
            return false;
        }
        if self.linux_chrome_mode
            && !self.omnibox_focused
            && !(self.find_open && self.find_focused)
            && self.focused_input_block.is_none()
        {
            return crate::arch::chrome_microvm::push_ime_utf8(text);
        }
        if self.find_open && self.find_focused {
            let mut inserted = false;
            for ch in text.chars() {
                if ch == '\r' || ch == '\n' {
                    continue;
                }
                let clen = ch.len_utf8();
                if self.find_query.len() + clen <= MAX_FIND_BYTES {
                    self.find_query.push(ch);
                    inserted = true;
                }
            }
            if inserted {
                self.recompute_find_matches(true);
            }
            return inserted;
        }
        if let Some(bidx) = self.focused_input_block {
            if let Some(tab) = self.tabs.get_mut(self.active_tab) {
                if let Some(PageBlock::FormInput { value, .. }) = tab.blocks.get_mut(bidx) {
                    for ch in text.chars() {
                        if ch != '\r' && ch != '\n' && value.len() + ch.len_utf8() <= 160 {
                            value.push(ch);
                        }
                    }
                    return true;
                }
            }
            self.focused_input_block = None;
        }
        if !self.omnibox_focused || self.omnibox_selected {
            self.omnibox.clear();
            self.omnibox_cursor = 0;
            self.omnibox_focused = true;
            self.omnibox_selected = false;
        }
        let mut inserted = false;
        for ch in text.chars() {
            if ch == '\r' || ch == '\n' {
                continue;
            }
            let clen = ch.len_utf8();
            if self.omnibox.len() + clen <= MAX_OMNIBOX_BYTES {
                let pos = self.omnibox_cursor.min(self.omnibox.len());
                self.omnibox.insert(pos, ch);
                self.omnibox_cursor = pos + clen;
                inserted = true;
            }
        }
        inserted
    }

    pub fn set_input_value(&mut self, key: &str, new_val: &str) -> bool {
        let Some(tab) = self.tabs.get_mut(self.active_tab) else {
            return false;
        };
        for blk in &mut tab.blocks {
            if let PageBlock::FormInput {
                id, name, value, ..
            } = blk
            {
                if key.is_empty() || id.eq_ignore_ascii_case(key) || name.eq_ignore_ascii_case(key) {
                    *value = String::from(new_val);
                    return true;
                }
            }
        }
        false
    }

    pub fn trigger_button(&mut self, block_idx: Option<usize>) -> Result<String, &'static str> {
        let target_idx = if let Some(bi) = block_idx {
            bi
        } else {
            let tab = self.tabs.get(self.active_tab).ok_or("No active tab")?;
            tab.blocks
                .iter()
                .position(|b| matches!(b, PageBlock::ActionButton { .. }))
                .ok_or("No button found on current page")?
        };
        let (onclick_js, form_idx) = {
            let tab = self.tabs.get(self.active_tab).ok_or("No active tab")?;
            match tab.blocks.get(target_idx) {
                Some(PageBlock::ActionButton {
                    onclick_js,
                    form_idx,
                    ..
                }) => (onclick_js.clone(), *form_idx),
                _ => return Err("Target block is not a button"),
            }
        };
        if let Some(js_code) = onclick_js {
            return self.eval_dom_event_js(&js_code);
        }
        if let Some(fi) = form_idx {
            return self.submit_form(fi);
        }
        Err("Button has no onclick handler or parent form")
    }

    fn eval_dom_event_js(&mut self, js_code: &str) -> Result<String, &'static str> {
        if !crate::user::js::is_available() {
            return Err("QuickJS Ring-3 engine not available");
        }
        let mut preamble = String::from("const __inputs = {};\n");
        if let Some(tab) = self.tabs.get(self.active_tab) {
            for blk in &tab.blocks {
                if let PageBlock::FormInput { id, name, value, .. } = blk {
                    let esc = escape_js_str(value);
                    if !id.is_empty() {
                        preamble.push_str(&format!("__inputs['{}'] = '{}';\n", escape_js_str(id), esc));
                    }
                    if !name.is_empty() {
                        preamble.push_str(&format!("__inputs['{}'] = '{}';\n", escape_js_str(name), esc));
                    }
                }
            }
        }
        preamble.push_str("const __ls = {};\n");
        let active_origin = String::from(self.active_url());
        for (k, v) in self.web_storage.origin_entries(&active_origin) {
            preamble.push_str(&format!(
                "__ls['{}'] = '{}';\n",
                escape_js_str(k),
                escape_js_str(v)
            ));
        }
        preamble.push_str(
            "globalThis.localStorage = {\n\
               getItem: function(k) { return Object.prototype.hasOwnProperty.call(__ls, k) ? __ls[k] : null; },\n\
               setItem: function(k, v) { __ls[String(k)] = String(v); },\n\
               removeItem: function(k) { delete __ls[String(k)]; },\n\
               clear: function() { for (const k in __ls) delete __ls[k]; },\n\
               get length() { return Object.keys(__ls).length; }\n\
             };\n\
             const __origGet = document.getElementById;\n\
             document.getElementById = function(id) {\n\
               const el = __origGet(id);\n\
               if (Object.prototype.hasOwnProperty.call(__inputs, id)) el.value = __inputs[id];\n\
               return el;\n\
             };\n",
        );
        preamble.push_str(js_code);
        let res = crate::user::js::eval_dom_script(&preamble)?;
        let out = String::from(res.stdout.trim());
        crate::serial_println!("[wmos] chrome dom click ok bytes={}", out.len());
        if let Some(tab) = self.tabs.get_mut(self.active_tab) {
            tab.blocks.push(PageBlock::StyledCard {
                title: String::from(i18n::tr(
                    "QuickJS DOM Event Result",
                    "QuickJS 页面事件实时响应",
                )),
                body: if out.is_empty() {
                    String::from("(executed with exit=0)")
                } else {
                    out.clone()
                },
                bg: Color::rgb(18, 52, 42),
                fg: Color::rgb(220, 252, 231),
                accent: Color::rgb(52, 211, 153),
            });
        }
        Ok(out)
    }

    pub fn submit_form(&mut self, form_idx: usize) -> Result<String, &'static str> {
        let (base_url, form_meta, fields) = {
            let tab = self.tabs.get(self.active_tab).ok_or("No active tab")?;
            let meta = tab
                .forms
                .get(form_idx)
                .cloned()
                .unwrap_or(FormMeta {
                    action: tab.url.clone(),
                    method: String::from("get"),
                });
            let mut kv = Vec::new();
            for blk in &tab.blocks {
                if let PageBlock::FormInput {
                    name,
                    id,
                    value,
                    form_idx: fi,
                    ..
                } = blk
                {
                    if *fi == form_idx {
                        let key = if !name.is_empty() { name.as_str() } else { id.as_str() };
                        if !key.is_empty() {
                            kv.push((String::from(key), value.clone()));
                        }
                    }
                }
            }
            (tab.url.clone(), meta, kv)
        };

        let target_url = if form_meta.action.is_empty() {
            base_url.clone()
        } else {
            resolve_href(&form_meta.action, Some(&base_url))
        };
        let encoded = url_encode_form(&fields);

        if form_meta.method.eq_ignore_ascii_case("post") {
            let parsed = parse_url(&target_url);
            match parsed {
                ParsedUrl::Http {
                    raw,
                    host,
                    port,
                    path,
                } => {
                    let ip = if let Some(ip) = net::parse_ipv4(&host) {
                        ip
                    } else {
                        net::dns_resolve(&host)?
                    };
                    let (status, body) = tcp::http_post_body_host(
                        ip,
                        port,
                        &host,
                        &path,
                        "application/x-www-form-urlencoded",
                        encoded.as_bytes(),
                    )?;
                    crate::serial_println!(
                        "[wmos] chrome form post ok url={} status={} bytes={}",
                        raw,
                        status,
                        body.len()
                    );
                    let (title, blocks, forms, spa_rep) = render_http_payload(&raw, &path, &body);
                    if let Some(tab) = self.tabs.get_mut(self.active_tab) {
                        tab.url = raw.clone();
                        tab.title = title;
                        tab.badge = UrlBadge::Http;
                        tab.blocks = blocks;
                        tab.forms = forms;
                        tab.is_newtab = false;
                        tab.is_version = false;
                        tab.scroll_y = 0;
                        tab.spa_report = spa_rep;
                        tab.spa_banner_dismissed = false;
                    }
                    self.focused_input_block = None;
                    self.sync_omnibox_from_active();
                    Ok(format!("POST {} -> HTTP {} ({} B)", raw, status, body.len()))
                }
                ParsedUrl::Https {
                    raw,
                    host,
                    port,
                    path,
                    ..
                } => {
                    let resp = tls::https_post_with_meta(
                        &host,
                        port,
                        &path,
                        "application/x-www-form-urlencoded",
                        encoded.as_bytes(),
                    )?;
                    crate::serial_println!(
                        "[wmos] chrome form post ok url={} status={} bytes={}",
                        resp.final_url,
                        resp.status,
                        resp.body.len()
                    );
                    let (title, blocks, forms, spa_rep) =
                        render_http_payload(&resp.final_url, &path, &resp.body);
                    if let Some(tab) = self.tabs.get_mut(self.active_tab) {
                        tab.url = resp.final_url.clone();
                        tab.title = title;
                        tab.badge = UrlBadge::HttpsCa;
                        tab.blocks = blocks;
                        tab.forms = forms;
                        tab.is_newtab = false;
                        tab.is_version = false;
                        tab.scroll_y = 0;
                        tab.spa_report = spa_rep;
                        tab.spa_banner_dismissed = false;
                    }
                    self.focused_input_block = None;
                    self.sync_omnibox_from_active();
                    Ok(format!(
                        "POST {} -> HTTPS {} ({} B)",
                        raw,
                        resp.status,
                        resp.body.len()
                    ))
                }
                _ => Err("POST requires http:// or https:// form action"),
            }
        } else {
            let get_url = if encoded.is_empty() {
                target_url
            } else if target_url.contains('?') {
                format!("{}&{}", target_url, encoded)
            } else {
                format!("{}?{}", target_url, encoded)
            };
            self.navigate(&get_url);
            Ok(format!("GET {}", get_url))
        }
    }

    pub fn download_url(&mut self, raw_url: &str) -> Result<(String, usize), &'static str> {
        let parsed = parse_url(raw_url);
        let (path_str, bytes) = match parsed {
            ParsedUrl::Http {
                host, port, path, ..
            } => {
                let ip = if let Some(ip) = net::parse_ipv4(&host) {
                    ip
                } else {
                    net::dns_resolve(&host)?
                };
                let data = tcp::http_get_body_host(ip, port, &host, &path)?;
                (path, data)
            }
            ParsedUrl::Https {
                host, port, path, ..
            } => {
                let resp = tls::https_get_with_meta(&host, port, &path)?;
                (path, resp.body)
            }
            _ => return Err("Download requires http:// or https:// URL"),
        };
        let leaf = path_str
            .split('?')
            .next()
            .unwrap_or(&path_str)
            .rsplit('/')
            .next()
            .filter(|s| !s.is_empty())
            .unwrap_or("download.bin");
        let dst = format!("home/wmos/Downloads/{}", leaf);
        fs::write(&dst, &bytes)?;
        crate::serial_println!(
            "[wmos] chrome download ok file={} bytes={}",
            leaf,
            bytes.len()
        );
        if self.active_url() == "chrome://downloads" {
            if let Some(tab) = self.tabs.get_mut(self.active_tab) {
                tab.blocks = build_downloads_blocks();
            }
            self.recompute_find_matches(false);
        }
        Ok((dst, bytes.len()))
    }

    fn open_find(&mut self) {
        self.find_open = true;
        self.find_focused = true;
        self.omnibox_focused = false;
        self.omnibox_selected = false;
        self.focused_input_block = None;
        self.recompute_find_matches(true);
    }

    fn close_find(&mut self) {
        self.find_open = false;
        self.find_focused = false;
        self.find_matches = 0;
        self.find_current = 0;
        self.pending_find_scroll = false;
    }

    fn recompute_find_matches(&mut self, reset_and_scroll: bool) {
        if !self.find_open || self.find_query.is_empty() {
            self.find_matches = 0;
            self.find_current = 0;
            self.pending_find_scroll = false;
            return;
        }
        let count = self.tabs.get(self.active_tab).map_or(0, |t| {
            count_find_matches_ex(
                &t.blocks,
                &self.find_query,
                self.reader_mode,
                self.find_case_sensitive,
            )
        });
        self.find_matches = count;
        if count == 0 {
            self.find_current = 0;
            self.pending_find_scroll = false;
        } else if reset_and_scroll {
            self.find_current = 0;
            self.pending_find_scroll = true;
        } else if self.find_current >= count {
            self.find_current = count - 1;
        }
    }

    fn find_next_match(&mut self) {
        if self.find_matches == 0 {
            self.recompute_find_matches(true);
            return;
        }
        self.find_current = (self.find_current + 1) % self.find_matches;
        self.pending_find_scroll = true;
    }

    fn find_prev_match(&mut self) {
        if self.find_matches == 0 {
            self.recompute_find_matches(true);
            return;
        }
        self.find_current = if self.find_current == 0 {
            self.find_matches - 1
        } else {
            self.find_current - 1
        };
        self.pending_find_scroll = true;
    }

    fn is_bookmarked(&self, url: &str) -> bool {
        self.user_bookmarks.iter().any(|b| b.url == url)
    }

    fn toggle_active_bookmark(&mut self) {
        let Some((url, title)) = self
            .tabs
            .get(self.active_tab)
            .map(|t| (t.url.clone(), t.title.clone()))
        else {
            return;
        };
        if url.is_empty() {
            return;
        }
        if let Some(pos) = self.user_bookmarks.iter().position(|b| b.url == url) {
            self.user_bookmarks.remove(pos);
        } else {
            let clean_title = if title.trim().is_empty() {
                url.clone()
            } else {
                title
            };
            self.user_bookmarks.push(BookmarkEntry {
                title: clean_title,
                url,
            });
        }
        let _ = save_user_bookmarks(&self.user_bookmarks);
        if self.active_url() == "chrome://bookmarks" {
            let list = self.user_bookmarks.clone();
            if let Some(tab) = self.tabs.get_mut(self.active_tab) {
                tab.blocks = build_bookmarks_blocks(&list);
            }
            self.recompute_find_matches(false);
        }
    }

    fn remove_bookmark_by_url(&mut self, target_url: &str) {
        let before = self.user_bookmarks.len();
        self.user_bookmarks.retain(|b| b.url != target_url);
        if self.user_bookmarks.len() != before {
            let _ = save_user_bookmarks(&self.user_bookmarks);
        }
        if self.active_url() == "chrome://bookmarks" {
            let list = self.user_bookmarks.clone();
            if let Some(tab) = self.tabs.get_mut(self.active_tab) {
                tab.blocks = build_bookmarks_blocks(&list);
            }
            self.recompute_find_matches(false);
        }
    }

    pub fn handle_key(&mut self, ev: KeyEvent) -> bool {
        match ev {
            KeyEvent::Ctrl(b'l') => {
                self.reader_popover_open = false;
                self.focus_omnibox();
                return true;
            }
            KeyEvent::Ctrl(b'f') => {
                self.reader_popover_open = false;
                if self.find_open && !self.find_focused {
                    self.find_focused = true;
                    self.omnibox_focused = false;
                    self.omnibox_selected = false;
                    self.focused_input_block = None;
                } else if self.find_open {
                    self.close_find();
                } else {
                    self.open_find();
                }
                return true;
            }
            KeyEvent::Ctrl(b'-') => {
                self.adjust_active_zoom(-ZOOM_STEP);
                return true;
            }
            KeyEvent::Ctrl(b'=') | KeyEvent::Ctrl(b'+') => {
                self.adjust_active_zoom(ZOOM_STEP);
                return true;
            }
            KeyEvent::Ctrl(b'0') => {
                self.set_active_zoom(100);
                return true;
            }
            KeyEvent::CtrlTab => {
                if self.tabs.len() > 1 {
                    self.active_tab = (self.active_tab + 1) % self.tabs.len();
                    self.omnibox_focused = false;
                    self.find_focused = false;
                    self.sync_omnibox_from_active();
                    self.recompute_find_matches(true);
                    return true;
                }
                return false;
            }
            KeyEvent::Ctrl(b'd') => {
                self.toggle_active_bookmark();
                return true;
            }
            KeyEvent::Ctrl(b'a') => {
                if self.find_open && self.find_focused {
                    return true;
                }
                if !self.omnibox_focused {
                    self.focus_omnibox();
                } else {
                    self.omnibox_selected = true;
                    self.omnibox_cursor = self.omnibox.len();
                }
                return true;
            }
            KeyEvent::Ctrl(b'c') => {
                if self.linux_chrome_mode
                    && !self.omnibox_focused
                    && !(self.find_open && self.find_focused)
                {
                    let gclip = crate::arch::chrome_microvm::guest_clipboard();
                    if !gclip.is_empty() {
                        clipboard::set(&gclip);
                    } else {
                        clipboard::set(self.active_url());
                    }
                    return true;
                }
                let text = if self.find_open && self.find_focused {
                    self.find_query.as_str()
                } else if self.omnibox_focused {
                    self.omnibox.as_str()
                } else {
                    self.active_url()
                };
                clipboard::set(text);
                return true;
            }
            KeyEvent::Ctrl(b'v') => {
                let clip = clipboard::get();
                if clip.is_empty() {
                    return false;
                }
                if self.linux_chrome_mode
                    && !self.omnibox_focused
                    && !(self.find_open && self.find_focused)
                {
                    let synced = crate::arch::chrome_microvm::sync_clipboard_to_guest(&clip);
                    let _ = crate::arch::chrome_microvm::push_input_event(
                        crate::arch::microvm_dev::SharedInputEvent::key_special(0x100 + b'v' as u32),
                    );
                    return synced;
                }
                return self.insert_text(&clip);
            }
            KeyEvent::Ctrl(b't') => {
                if self.tabs.len() < MAX_TABS {
                    self.open_new_tab();
                    return true;
                }
                return false;
            }
            KeyEvent::Ctrl(b'w') => {
                if self.tabs.get(self.active_tab).map_or(false, |t| t.pinned) {
                    return false;
                }
                if self.tabs.len() > 1 {
                    self.close_tab(self.active_tab);
                    return true;
                }
                if self.active_url() != "chrome://newtab" {
                    self.navigate("chrome://newtab");
                    self.focus_omnibox();
                    return true;
                }
                return false;
            }
            KeyEvent::Ctrl(b'r') => {
                let url = String::from(self.active_url());
                self.load_into_active(&url, false);
                self.omnibox_focused = false;
                self.omnibox_selected = false;
                return true;
            }
            KeyEvent::Escape => {
                if self.reader_popover_open {
                    self.reader_popover_open = false;
                    return true;
                }
                if self.find_open {
                    self.close_find();
                    return true;
                }
                if self.omnibox_focused || self.focused_input_block.is_some() {
                    self.omnibox_focused = false;
                    self.omnibox_selected = false;
                    self.focused_input_block = None;
                    self.sync_omnibox_from_active();
                    return true;
                }
                return false;
            }
            KeyEvent::Enter => {
                if self.find_open && self.find_focused {
                    self.find_next_match();
                    return true;
                }
                if let Some(bidx) = self.focused_input_block {
                    let fidx = self
                        .tabs
                        .get(self.active_tab)
                        .and_then(|t| match t.blocks.get(bidx) {
                            Some(PageBlock::FormInput { form_idx, .. }) => Some(*form_idx),
                            _ => None,
                        });
                    if let Some(fi) = fidx {
                        let _ = self.submit_form(fi);
                        return true;
                    }
                }
                if self.omnibox_focused {
                    let target = String::from(self.omnibox.trim());
                    if self.linux_chrome_mode {
                        if !target.is_empty() {
                            let _ = crate::arch::chrome_microvm::navigate_url(&target);
                        }
                        self.omnibox_focused = false;
                        self.omnibox_selected = false;
                        return true;
                    }
                    if !target.is_empty() {
                        self.navigate(&target);
                    } else {
                        self.omnibox_focused = false;
                        self.omnibox_selected = false;
                        self.sync_omnibox_from_active();
                    }
                    return true;
                }
                if self.linux_chrome_mode {
                    let _ = crate::arch::chrome_microvm::push_input_event(
                        crate::arch::microvm_dev::SharedInputEvent::key_special(0x0D),
                    );
                    return true;
                }
                return false;
            }
            KeyEvent::Backspace if self.find_open && self.find_focused => {
                if self.find_query.pop().is_some() {
                    self.recompute_find_matches(true);
                }
                return true;
            }
            KeyEvent::Backspace if self.linux_chrome_mode && !self.omnibox_focused => {
                let _ = crate::arch::chrome_microvm::push_input_event(
                    crate::arch::microvm_dev::SharedInputEvent::key_special(0x08),
                );
                return true;
            }
            KeyEvent::Backspace if self.focused_input_block.is_some() => {
                if let Some(bidx) = self.focused_input_block {
                    if let Some(tab) = self.tabs.get_mut(self.active_tab) {
                        if let Some(PageBlock::FormInput { value, .. }) = tab.blocks.get_mut(bidx) {
                            value.pop();
                            return true;
                        }
                    }
                }
                return true;
            }
            KeyEvent::Char(b) if (0x20..=0x7E).contains(&b) => {
                if self.linux_chrome_mode && !self.omnibox_focused && !(self.find_open && self.find_focused) {
                    let _ = crate::arch::chrome_microvm::push_input_event(
                        crate::arch::microvm_dev::SharedInputEvent::key_char(b as char),
                    );
                    return true;
                }
                if self.find_open && self.find_focused {
                    if self.find_query.len() < MAX_FIND_BYTES {
                        self.find_query.push(b as char);
                        self.recompute_find_matches(true);
                    }
                    return true;
                }
                if let Some(bidx) = self.focused_input_block {
                    if let Some(tab) = self.tabs.get_mut(self.active_tab) {
                        if let Some(PageBlock::FormInput { value, .. }) = tab.blocks.get_mut(bidx) {
                            if value.len() < 160 {
                                value.push(b as char);
                            }
                            return true;
                        }
                    }
                    self.focused_input_block = None;
                }
                if !self.omnibox_focused || self.omnibox_selected {
                    self.omnibox.clear();
                    self.omnibox_cursor = 0;
                    self.omnibox_focused = true;
                    self.omnibox_selected = false;
                }
                if self.omnibox.len() < MAX_OMNIBOX_BYTES {
                    let pos = self.omnibox_cursor.min(self.omnibox.len());
                    self.omnibox.insert(pos, b as char);
                    self.omnibox_cursor = pos + 1;
                }
                return true;
            }
            _ => {}
        }

        if self.omnibox_focused {
            match ev {
                KeyEvent::Backspace => {
                    if self.omnibox_selected {
                        self.omnibox.clear();
                        self.omnibox_cursor = 0;
                        self.omnibox_selected = false;
                        return true;
                    }
                    if self.omnibox_cursor > 0 && self.omnibox_cursor <= self.omnibox.len() {
                        let prev = prev_char_boundary(&self.omnibox, self.omnibox_cursor);
                        self.omnibox.drain(prev..self.omnibox_cursor);
                        self.omnibox_cursor = prev;
                        return true;
                    }
                    true
                }
                KeyEvent::Delete => {
                    if self.omnibox_selected {
                        self.omnibox.clear();
                        self.omnibox_cursor = 0;
                        self.omnibox_selected = false;
                        return true;
                    }
                    if self.omnibox_cursor < self.omnibox.len() {
                        let next = next_char_boundary(&self.omnibox, self.omnibox_cursor);
                        self.omnibox.drain(self.omnibox_cursor..next);
                        return true;
                    }
                    true
                }
                KeyEvent::Left => {
                    self.omnibox_selected = false;
                    if self.omnibox_cursor > 0 {
                        self.omnibox_cursor = prev_char_boundary(&self.omnibox, self.omnibox_cursor);
                    }
                    true
                }
                KeyEvent::Right => {
                    self.omnibox_selected = false;
                    if self.omnibox_cursor < self.omnibox.len() {
                        self.omnibox_cursor = next_char_boundary(&self.omnibox, self.omnibox_cursor);
                    }
                    true
                }
                KeyEvent::Home => {
                    self.omnibox_selected = false;
                    self.omnibox_cursor = 0;
                    true
                }
                KeyEvent::End => {
                    self.omnibox_selected = false;
                    self.omnibox_cursor = self.omnibox.len();
                    true
                }
                _ => false,
            }
        } else if self.find_open && self.find_focused {
            match ev {
                KeyEvent::Up => {
                    self.find_prev_match();
                    true
                }
                KeyEvent::Down => {
                    self.find_next_match();
                    true
                }
                _ => false,
            }
        } else if self.focused_input_block.is_none() {
            match ev {
                KeyEvent::Up => {
                    self.scroll_by(-3);
                    true
                }
                KeyEvent::Down => {
                    self.scroll_by(3);
                    true
                }
                KeyEvent::PageUp => {
                    let step = self
                        .tabs
                        .get(self.active_tab)
                        .map_or(10isize, |t| (t.viewport_h / LINE_SCROLL_PX).max(6) as isize);
                    self.scroll_by(-step);
                    true
                }
                KeyEvent::PageDown => {
                    let step = self
                        .tabs
                        .get(self.active_tab)
                        .map_or(10isize, |t| (t.viewport_h / LINE_SCROLL_PX).max(6) as isize);
                    self.scroll_by(step);
                    true
                }
                KeyEvent::Home => {
                    if let Some(tab) = self.tabs.get_mut(self.active_tab) {
                        tab.scroll_y = 0;
                    }
                    true
                }
                KeyEvent::End => {
                    if let Some(tab) = self.tabs.get_mut(self.active_tab) {
                        tab.scroll_y = tab.content_h.saturating_sub(tab.viewport_h);
                    }
                    true
                }
                _ => false,
            }
        } else {
            false
        }
    }

    fn map_linux_viewport_coords(
        &self,
        win: &Window,
        mx: usize,
        my: usize,
    ) -> Option<(i32, i32)> {
        if !self.linux_chrome_mode {
            return None;
        }
        let (ox, oy) = win.client_origin();
        let cw = win.w.saturating_sub(BORDER_W * 2);
        let ch = (win.y + win.h).saturating_sub(oy + BORDER_W);
        let vp_y = oy + CHROME_TOP_H + 28;
        if mx < ox || mx >= ox + cw || my < vp_y || my >= oy + ch {
            return None;
        }
        let vp_h = ch.saturating_sub(CHROME_TOP_H + 28).max(1);
        let snap = crate::arch::chrome_microvm::status_snapshot();
        let sx = ((mx - ox) as u64 * snap.surface_w as u64 / cw.max(1) as u64) as i32;
        let sy = ((my - vp_y) as u64 * snap.surface_h as u64 / vp_h as u64) as i32;
        Some((sx, sy))
    }

    pub fn handle_mouse_move(&mut self, win: &Window, mx: usize, my: usize) -> bool {
        let Some((sx, sy)) = self.map_linux_viewport_coords(win, mx, my) else {
            return false;
        };
        if self.last_linux_mouse == Some((sx, sy)) {
            return false;
        }
        self.last_linux_mouse = Some((sx, sy));
        crate::arch::chrome_microvm::push_input_event(
            crate::arch::microvm_dev::SharedInputEvent::mouse_move(sx, sy),
        )
    }

    #[allow(dead_code)]
    pub fn update_hover(&mut self, win: &Window, mx: usize, my: usize) -> bool {
        let (ox, oy) = win.client_origin();
        let cw = win.w.saturating_sub(BORDER_W * 2);
        let ch = (win.y + win.h).saturating_sub(oy + BORDER_W);
        if mx < ox || mx >= ox + cw || my < oy || my >= oy + ch {
            return self.clear_hover();
        }
        if self.linux_chrome_mode {
            let _ = self.handle_mouse_move(win, mx, my);
        }
        let next_sb = self.scrollbar_rect.map_or(false, |(sx, sy, sw, sh)| {
            mx >= sx && mx < sx + sw && my >= sy && my < sy + sh
        });
        let next_target = self
            .click_regions
            .iter()
            .rev()
            .find(|r| r.contains(mx, my))
            .map(|r| r.target.clone())
            .or_else(|| {
                if self.click_regions.is_empty() && my < oy + CHROME_TOP_H {
                    self.chrome_fallback_hit(ox, oy, cw, mx, my)
                } else {
                    None
                }
            });
        if next_target != self.hover_target || next_sb != self.hover_scrollbar {
            self.hover_target = next_target;
            self.hover_scrollbar = next_sb;
            true
        } else {
            false
        }
    }

    #[allow(dead_code)]
    pub fn clear_hover(&mut self) -> bool {
        if self.hover_target.is_some() || self.hover_scrollbar {
            self.hover_target = None;
            self.hover_scrollbar = false;
            true
        } else {
            false
        }
    }

    #[allow(dead_code)]
    pub fn is_text_cursor_at(&self, win: &Window, mx: usize, my: usize) -> bool {
        let (ox, oy) = win.client_origin();
        let cw = win.w.saturating_sub(BORDER_W * 2);
        let ch = (win.y + win.h).saturating_sub(oy + BORDER_W);
        if mx < ox || mx >= ox + cw || my < oy || my >= oy + ch {
            return false;
        }
        if let Some(region) = self.click_regions.iter().rev().find(|r| r.contains(mx, my)) {
            return matches!(
                region.target,
                ClickTarget::FocusOmnibox | ClickTarget::FocusFind | ClickTarget::FocusInput(_)
            );
        }
        let nav_y = oy + TAB_BAR_H;
        let (omni_x, omni_w, _, _, _) = nav_bar_layout(ox, cw);
        omni_w >= 64
            && mx >= omni_x
            && mx < omni_x + omni_w
            && my >= nav_y + 4
            && my < nav_y + NAV_BAR_H.saturating_sub(4)
    }

    pub fn handle_mouse_right(
        &mut self,
        win: &Window,
        mx: usize,
        my: usize,
        action: u32,
    ) -> bool {
        let Some((sx, sy)) = self.map_linux_viewport_coords(win, mx, my) else {
            return false;
        };
        self.last_linux_mouse = Some((sx, sy));
        let _ = crate::arch::chrome_microvm::push_input_event(
            crate::arch::microvm_dev::SharedInputEvent::mouse_move(sx, sy),
        );
        crate::arch::chrome_microvm::push_input_event(
            crate::arch::microvm_dev::SharedInputEvent::mouse_right(sx, sy, action),
        )
    }

    pub fn handle_mouse(
        &mut self,
        win: &Window,
        mx: usize,
        my: usize,
        just_pressed: bool,
    ) -> (bool, BrowserAction) {
        if !just_pressed {
            let _ = self.handle_mouse_move(win, mx, my);
            return (false, BrowserAction::None);
        }

        let (ox, oy) = win.client_origin();
        let cw = win.w.saturating_sub(BORDER_W * 2);
        let ch = (win.y + win.h).saturating_sub(oy + BORDER_W);
        if mx < ox || mx >= ox + cw || my < oy || my >= oy + ch {
            return (false, BrowserAction::None);
        }

        // First check recorded hit regions from the latest render pass (exact rendered coordinates).
        let hit = self
            .click_regions
            .iter()
            .rev()
            .find(|r| r.contains(mx, my))
            .map(|r| r.target.clone());

        if let Some(target) = hit {
            return self.dispatch_click_target(target);
        }

        // Deterministic chrome fallback if a click arrives before the first render pass.
        if my < oy + CHROME_TOP_H {
            if let Some(target) = self.chrome_fallback_hit(ox, oy, cw, mx, my) {
                return self.dispatch_click_target(target);
            }
        }

        if self.reader_popover_open {
            self.reader_popover_open = false;
            return (true, BrowserAction::None);
        }

        if self.omnibox_focused || self.find_focused {
            self.omnibox_focused = false;
            self.omnibox_selected = false;
            self.find_focused = false;
            self.sync_omnibox_from_active();
            return (true, BrowserAction::None);
        }
        if let Some((sx, sy)) = self.map_linux_viewport_coords(win, mx, my) {
            self.last_linux_mouse = Some((sx, sy));
            let _ = crate::arch::chrome_microvm::push_input_event(
                crate::arch::microvm_dev::SharedInputEvent::mouse_move(sx, sy),
            );
            let _ = crate::arch::chrome_microvm::push_input_event(
                crate::arch::microvm_dev::SharedInputEvent::mouse_down(1, sx, sy),
            );
            return (true, BrowserAction::None);
        }
        (false, BrowserAction::None)
    }

    fn dispatch_click_target(&mut self, target: ClickTarget) -> (bool, BrowserAction) {
        let keeps_popover = matches!(
            target,
            ClickTarget::ToggleReader
                | ClickTarget::ToggleReaderModeOnly
                | ClickTarget::SetReaderTheme(_)
                | ClickTarget::ZoomOut
                | ClickTarget::ZoomReset
                | ClickTarget::ZoomIn
        );
        if !keeps_popover {
            self.reader_popover_open = false;
        }
        match target {
            ClickTarget::SwitchTab(idx) => {
                if idx < self.tabs.len() {
                    self.active_tab = idx;
                    self.omnibox_focused = false;
                    self.find_focused = false;
                    self.sync_omnibox_from_active();
                    self.recompute_find_matches(true);
                    return (true, BrowserAction::None);
                }
                (false, BrowserAction::None)
            }
            ClickTarget::CloseTab(idx) => {
                if self.tabs.len() > 1
                    && idx < self.tabs.len()
                    && !self.tabs[idx].pinned
                {
                    self.close_tab(idx);
                    return (true, BrowserAction::None);
                }
                (false, BrowserAction::None)
            }
            ClickTarget::NewTab => {
                if self.tabs.len() < MAX_TABS {
                    self.open_new_tab();
                    return (true, BrowserAction::None);
                }
                (false, BrowserAction::None)
            }
            ClickTarget::TogglePinActiveTab => {
                let _ = self.toggle_active_tab_pinned();
                (true, BrowserAction::None)
            }
            ClickTarget::ReopenClosedTab => (self.reopen_closed_tab(), BrowserAction::None),
            ClickTarget::ToggleSidebar => {
                self.sidebar_open = !self.sidebar_open;
                (true, BrowserAction::None)
            }
            ClickTarget::SelectSidebarTab(tab) => {
                self.sidebar_tab = tab;
                if tab == SidebarTab::Bookmarks {
                    self.user_bookmarks = load_user_bookmarks();
                }
                (true, BrowserAction::None)
            }
            ClickTarget::ClearHistory => {
                self.global_history.clear();
                (true, BrowserAction::None)
            }
            ClickTarget::Back => {
                let target_url = if let Some(tab) = self.tabs.get_mut(self.active_tab) {
                    if tab.history_idx > 0 {
                        tab.history_idx -= 1;
                        tab.history.get(tab.history_idx).cloned()
                    } else {
                        None
                    }
                } else {
                    None
                };
                if let Some(u) = target_url {
                    self.load_into_active(&u, false);
                    self.omnibox_focused = false;
                    return (true, BrowserAction::None);
                }
                (false, BrowserAction::None)
            }
            ClickTarget::Forward => {
                let target_url = if let Some(tab) = self.tabs.get_mut(self.active_tab) {
                    if tab.history_idx + 1 < tab.history.len() {
                        tab.history_idx += 1;
                        tab.history.get(tab.history_idx).cloned()
                    } else {
                        None
                    }
                } else {
                    None
                };
                if let Some(u) = target_url {
                    self.load_into_active(&u, false);
                    self.omnibox_focused = false;
                    return (true, BrowserAction::None);
                }
                (false, BrowserAction::None)
            }
            ClickTarget::Reload => {
                let u = String::from(self.active_url());
                self.load_into_active(&u, false);
                self.omnibox_focused = false;
                (true, BrowserAction::None)
            }
            ClickTarget::Home => {
                self.navigate("chrome://newtab");
                self.focus_omnibox();
                (true, BrowserAction::None)
            }
            ClickTarget::FocusOmnibox => {
                self.focused_input_block = None;
                self.find_focused = false;
                self.focus_omnibox();
                (true, BrowserAction::None)
            }
            ClickTarget::ToggleBookmark => {
                self.toggle_active_bookmark();
                (true, BrowserAction::None)
            }
            ClickTarget::RemoveBookmark(url) => {
                self.remove_bookmark_by_url(&url);
                (true, BrowserAction::None)
            }
            ClickTarget::ToggleReader => {
                if self.reader_popover_open {
                    self.reader_popover_open = false;
                    self.reader_mode = false;
                } else {
                    self.reader_mode = !self.reader_mode;
                    self.reader_popover_open = true;
                }
                self.recompute_find_matches(false);
                (true, BrowserAction::None)
            }
            ClickTarget::ToggleReaderModeOnly => {
                self.reader_mode = !self.reader_mode;
                self.recompute_find_matches(false);
                (true, BrowserAction::None)
            }
            ClickTarget::SetReaderTheme(theme) => {
                self.reader_theme = theme;
                self.reader_mode = true;
                self.recompute_find_matches(false);
                (true, BrowserAction::None)
            }
            ClickTarget::ZoomOut => {
                self.adjust_active_zoom(-ZOOM_STEP);
                (true, BrowserAction::None)
            }
            ClickTarget::ZoomReset => {
                self.set_active_zoom(100);
                (true, BrowserAction::None)
            }
            ClickTarget::ZoomIn => {
                self.adjust_active_zoom(ZOOM_STEP);
                (true, BrowserAction::None)
            }
            ClickTarget::ToggleLinuxChrome => {
                self.linux_chrome_mode = !self.linux_chrome_mode;
                if self.linux_chrome_mode {
                    let url = if self.omnibox.trim().is_empty() || self.omnibox.starts_with("chrome://") {
                        String::from("https://qq.com/")
                    } else {
                        self.omnibox.clone()
                    };
                    self.open_linux_chrome_mode(Some(&url));
                } else {
                    self.sync_omnibox_from_active();
                }
                (true, BrowserAction::None)
            }
            ClickTarget::OpenSpaInLinuxChrome => {
                let target_url = self
                    .tabs
                    .get(self.active_tab)
                    .map(|t| t.url.clone())
                    .filter(|u| !u.is_empty() && !u.starts_with("chrome://"))
                    .unwrap_or_else(|| String::from("https://qq.com/"));
                self.open_linux_chrome_mode(Some(&target_url));
                (true, BrowserAction::None)
            }
            ClickTarget::DismissSpaBanner => {
                if let Some(tab) = self.tabs.get_mut(self.active_tab) {
                    tab.spa_banner_dismissed = true;
                }
                (true, BrowserAction::None)
            }
            ClickTarget::StartLinuxMicroVm => {
                if crate::arch::chrome_microvm::session_active() {
                    let _ = crate::arch::chrome_microvm::stop_session("user-ui-stop");
                } else {
                    let assets = crate::arch::chrome_microvm::probe_offline_assets();
                    if assets.has_kernel() {
                        let _ = crate::arch::chrome_microvm::start_session(None);
                    } else {
                        let url = if self.omnibox.trim().is_empty()
                            || self.omnibox.starts_with("chrome://")
                        {
                            "https://qq.com/"
                        } else {
                            self.omnibox.trim()
                        };
                        let _ = crate::arch::chrome_microvm::run_hw_microvm_chrome_demo(url);
                    }
                }
                (true, BrowserAction::None)
            }
            ClickTarget::StopLinuxMicroVm => {
                let _ = crate::arch::chrome_microvm::stop_session("user-ui-stop");
                (true, BrowserAction::None)
            }
            ClickTarget::CycleMicroVmRam => {
                let cur = crate::prefs::get().microvm_ram_mib;
                let next = if cur <= 256 {
                    "512"
                } else if cur <= 512 {
                    "1024"
                } else {
                    "256"
                };
                let _ = crate::prefs::set_field("microvm_ram_mib", next);
                (true, BrowserAction::None)
            }
            ClickTarget::FocusFind => {
                self.omnibox_focused = false;
                self.omnibox_selected = false;
                self.focused_input_block = None;
                self.find_focused = true;
                (true, BrowserAction::None)
            }
            ClickTarget::ToggleFindCase => {
                self.find_case_sensitive = !self.find_case_sensitive;
                self.recompute_find_matches(true);
                (true, BrowserAction::None)
            }
            ClickTarget::ClearFind => {
                self.find_query.clear();
                self.find_focused = true;
                self.recompute_find_matches(true);
                (true, BrowserAction::None)
            }
            ClickTarget::FindPrev => {
                self.find_prev_match();
                (true, BrowserAction::None)
            }
            ClickTarget::FindNext => {
                self.find_next_match();
                (true, BrowserAction::None)
            }
            ClickTarget::FindClose => {
                self.close_find();
                (true, BrowserAction::None)
            }
            ClickTarget::Navigate(url) => {
                self.focused_input_block = None;
                self.find_focused = false;
                self.navigate(&url);
                (true, BrowserAction::None)
            }
            ClickTarget::SetWallpaper(source) => {
                self.omnibox_focused = false;
                self.focused_input_block = None;
                self.find_focused = false;
                (true, BrowserAction::SetWallpaper(source))
            }
            ClickTarget::OpenFile(path) => {
                self.omnibox_focused = false;
                self.focused_input_block = None;
                self.find_focused = false;
                (true, BrowserAction::OpenFile(path))
            }
            ClickTarget::FocusInput(bidx) => {
                self.omnibox_focused = false;
                self.omnibox_selected = false;
                self.find_focused = false;
                self.focused_input_block = Some(bidx);
                (true, BrowserAction::None)
            }
            ClickTarget::ClickButton(bidx) => {
                self.omnibox_focused = false;
                self.omnibox_selected = false;
                self.find_focused = false;
                let _ = self.trigger_button(Some(bidx));
                (true, BrowserAction::None)
            }
        }
    }

    fn chrome_fallback_hit(
        &self,
        ox: usize,
        oy: usize,
        cw: usize,
        mx: usize,
        my: usize,
    ) -> Option<ClickTarget> {
        if my < oy + TAB_BAR_H {
            let count = self.tabs.len().max(1);
            let avail = cw.saturating_sub(38);
            let tab_w = (avail / count).clamp(76, 172);
            let mut tx = ox + 6;
            for idx in 0..self.tabs.len() {
                if mx >= tx && mx < tx + tab_w {
                    if self.tabs.len() > 1 && mx >= tx + tab_w.saturating_sub(18) {
                        return Some(ClickTarget::CloseTab(idx));
                    }
                    return Some(ClickTarget::SwitchTab(idx));
                }
                tx += tab_w + 4;
            }
            if self.tabs.len() < MAX_TABS && mx >= tx && mx < tx + 22 {
                return Some(ClickTarget::NewTab);
            }
            return None;
        }
        if my < oy + TAB_BAR_H + NAV_BAR_H {
            let nav_x = ox + 6;
            if mx >= nav_x && mx < nav_x + 22 {
                return Some(ClickTarget::ToggleSidebar);
            }
            if mx >= nav_x + 26 && mx < nav_x + 48 {
                return Some(ClickTarget::Back);
            }
            if mx >= nav_x + 50 && mx < nav_x + 72 {
                return Some(ClickTarget::Forward);
            }
            if mx >= nav_x + 74 && mx < nav_x + 96 {
                return Some(ClickTarget::Reload);
            }
            if mx >= nav_x + 98 && mx < nav_x + 120 {
                return Some(ClickTarget::Home);
            }
            let (omni_x, omni_w, star_x, reader_x, linux_x) = nav_bar_layout(ox, cw);
            if mx >= linux_x && mx < linux_x + 40 {
                return Some(ClickTarget::ToggleLinuxChrome);
            }
            if mx >= star_x && mx < star_x + 24 {
                return Some(ClickTarget::ToggleBookmark);
            }
            if mx >= reader_x && mx < reader_x + 28 {
                return Some(ClickTarget::ToggleReader);
            }
            if mx >= omni_x && mx < omni_x + omni_w {
                return Some(ClickTarget::FocusOmnibox);
            }
            return None;
        }
        if my < oy + CHROME_TOP_H {
            let mut bx = ox + 8;
            for &(en, zh, url) in &BOOKMARKS {
                let label = i18n::tr(en, zh);
                let pw = ttf::text_width_px(label, 11) + 14;
                if mx >= bx && mx < bx + pw {
                    return Some(ClickTarget::Navigate(String::from(url)));
                }
                bx += pw + 6;
            }
        }
        None
    }

    fn open_new_tab(&mut self) {
        if self.tabs.len() >= MAX_TABS {
            return;
        }
        self.tabs.push(BrowserTab::new_empty());
        self.active_tab = self.tabs.len() - 1;
        self.load_into_active("chrome://newtab", false);
        self.focus_omnibox();
    }

    fn close_tab(&mut self, idx: usize) {
        if self.tabs.len() <= 1 || idx >= self.tabs.len() {
            return;
        }
        if self.tabs[idx].pinned {
            return;
        }
        let closed_url = self.tabs[idx].url.clone();
        if !closed_url.is_empty() {
            if self.closed_tabs.len() >= MAX_CLOSED_TABS {
                self.closed_tabs.remove(0);
            }
            self.closed_tabs.push(closed_url);
        }
        self.tabs.remove(idx);
        if self.active_tab >= self.tabs.len() {
            self.active_tab = self.tabs.len() - 1;
        } else if idx < self.active_tab {
            self.active_tab -= 1;
        }
        self.omnibox_focused = false;
        self.find_focused = false;
        self.sync_omnibox_from_active();
        self.recompute_find_matches(true);
    }

    fn sync_omnibox_from_active(&mut self) {
        self.omnibox = String::from(self.active_url());
        self.omnibox_cursor = self.omnibox.len();
    }

    fn load_into_active(&mut self, raw_input: &str, push_history: bool) {
        let parsed = parse_url(raw_input);
        let canonical = canonical_url(&parsed);
        let proxy_cfg = self.proxy;
        let screen_w = self.last_screen_w;
        let screen_h = self.last_screen_h;
        let res_tier = self.last_res_tier;

        let (title, badge, blocks, forms, is_newtab, is_version, spa_report) = match &parsed {
            ParsedUrl::Chrome(page) => {
                let (route, query_str) = match page.split_once('?') {
                    Some((r, q)) => (r, q),
                    None => (page.as_str(), ""),
                };
                match route {
                    "newtab" | "" => (
                        String::from(i18n::tr("New Tab", "新标签页")),
                        UrlBadge::Local,
                        Vec::new(),
                        Vec::new(),
                        true,
                        false,
                        SpaComplexityReport::default(),
                    ),
                    "version" => (
                        String::from(i18n::tr("Chrome Version", "版本与兼容")),
                        UrlBadge::Local,
                        build_version_blocks(screen_w, screen_h, res_tier, proxy_cfg),
                        Vec::new(),
                        false,
                        true,
                        SpaComplexityReport::default(),
                    ),
                    "bookmarks" => {
                        self.user_bookmarks = load_user_bookmarks();
                        (
                            String::from(i18n::tr("Bookmarks", "书签管理")),
                            UrlBadge::Local,
                            build_bookmarks_blocks(&self.user_bookmarks),
                            Vec::new(),
                            false,
                            false,
                            SpaComplexityReport::default(),
                        )
                    }
                    "downloads" => (
                        String::from(i18n::tr("Downloads", "下载管理")),
                        UrlBadge::Local,
                        build_downloads_blocks(),
                        Vec::new(),
                        false,
                        false,
                        SpaComplexityReport::default(),
                    ),
                    "search" => {
                        self.user_bookmarks = load_user_bookmarks();
                        let q = extract_query_param(query_str, "q").unwrap_or_default();
                        let title = if q.is_empty() {
                            String::from(i18n::tr("Search", "本地与网页搜索"))
                        } else {
                            format!("{}: {}", i18n::tr("Search", "搜索"), q)
                        };
                        (
                            title,
                            UrlBadge::Local,
                            build_search_blocks(&q, &self.user_bookmarks),
                            Vec::new(),
                            false,
                            false,
                            SpaComplexityReport::default(),
                        )
                    }
                    other => (
                        format!("chrome://{}", other),
                        UrlBadge::Local,
                        alloc::vec![
                            PageBlock::Heading(1, format!("chrome://{}", other)),
                            PageBlock::InfoBanner {
                                title: String::from(i18n::tr(
                                    "Unknown Internal Page",
                                    "未知内部页面",
                                )),
                                body: String::from(i18n::tr(
                                    "Supported internal pages: chrome://newtab, chrome://version, chrome://bookmarks, chrome://downloads, chrome://search?q=...",
                                    "支持的内置页面: chrome://newtab, chrome://version, chrome://bookmarks, chrome://downloads, chrome://search?q=...",
                                )),
                                action_url: Some(String::from("chrome://newtab")),
                            },
                        ],
                        Vec::new(),
                        false,
                        false,
                        SpaComplexityReport::default(),
                    ),
                }
            }
            ParsedUrl::File(vfs_path) => {
                let (t, b, spa) = load_file_url(vfs_path);
                (t, UrlBadge::File, b, Vec::new(), false, false, spa)
            }
            ParsedUrl::Https {
                raw,
                host,
                port,
                path,
                fallback_http,
            } => {
                if let Some((pip, pport)) = proxy_cfg {
                    let (t, b, spa) = load_http_via_proxy(pip, pport, raw);
                    (t, UrlBadge::Http, b, Vec::new(), false, false, spa)
                } else {
                    let (t, badge, b, f, spa) =
                        load_https_url(raw, host, *port, path, fallback_http);
                    (t, badge, b, f, false, false, spa)
                }
            }
            ParsedUrl::Http {
                raw,
                host,
                port,
                path,
            } => {
                let (t, badge, b, f, spa) = load_http_url(raw, host, *port, path, proxy_cfg);
                (t, badge, b, f, false, false, spa)
            }
        };

        self.focused_input_block = None;
        if push_history {
            self.record_global_history(&canonical, &title);
        }
        if let Some(tab) = self.tabs.get_mut(self.active_tab) {
            if push_history {
                let same_as_current = tab
                    .history
                    .get(tab.history_idx)
                    .map_or(false, |h| h == &canonical);
                if !same_as_current {
                    tab.history.truncate(tab.history_idx + 1);
                    tab.history.push(canonical.clone());
                    tab.history_idx = tab.history.len() - 1;
                }
            }
            tab.url = canonical;
            tab.title = title;
            tab.badge = badge;
            tab.blocks = blocks;
            tab.forms = forms;
            tab.is_newtab = is_newtab;
            tab.is_version = is_version;
            tab.scroll_y = 0;
            tab.spa_report = spa_report;
            tab.spa_banner_dismissed = false;
        }
        self.sync_omnibox_from_active();
        self.recompute_find_matches(true);
    }

    pub fn render(&mut self, fb: &mut Framebuffer, win: &Window, pal: ThemePalette) {
        let fb_w = fb.width();
        let fb_h = fb.height();
        let res_tier = fb.resolution_tier();
        let dims_changed = fb_w != self.last_screen_w || fb_h != self.last_screen_h;
        self.last_screen_w = fb_w;
        self.last_screen_h = fb_h;
        self.last_res_tier = res_tier;

        if dims_changed {
            if let Some(tab) = self.tabs.get_mut(self.active_tab) {
                if tab.is_version {
                    tab.blocks = build_version_blocks(fb_w, fb_h, res_tier, self.proxy);
                }
            }
        }

        let (ox, oy) = win.client_origin();
        let cw = win.w.saturating_sub(BORDER_W * 2);
        let ch = (win.y + win.h).saturating_sub(oy + BORDER_W);
        if cw < 120 || ch < CHROME_TOP_H + 24 {
            return;
        }

        self.click_regions.clear();
        self.scrollbar_rect = None;

        let is_light = pal.win_bg.r > 180;
        let accent = pal.accent;
        let strip_bg = if is_light {
            Color::rgb(226, 230, 238)
        } else {
            Color::rgb(24, 26, 32)
        };
        let toolbar_bg = if is_light {
            Color::rgb(255, 255, 255)
        } else {
            Color::rgb(42, 44, 52)
        };
        let inactive_tab_bg = if is_light {
            Color::rgb(214, 219, 228)
        } else {
            Color::rgb(32, 34, 42)
        };
        let hover_tab_bg = if is_light {
            Color::rgb(236, 240, 246)
        } else {
            Color::rgb(48, 51, 62)
        };
        let is_reader = self.reader_mode && !self.tabs.get(self.active_tab).map_or(true, |t| t.is_newtab);
        let (reader_bg, reader_fg, reader_muted, reader_hairline) = self.reader_theme.colors();
        let canvas_bg = if is_reader {
            reader_bg
        } else if is_light {
            Color::rgb(255, 255, 255)
        } else {
            Color::rgb(30, 32, 38)
        };
        let omnibox_bg = if self.omnibox_focused {
            if is_light {
                Color::rgb(255, 255, 255)
            } else {
                Color::rgb(22, 24, 30)
            }
        } else if is_light {
            Color::rgb(241, 243, 247)
        } else {
            Color::rgb(28, 30, 36)
        };
        let text_primary = if is_reader {
            reader_fg
        } else if is_light {
            Color::rgb(28, 30, 34)
        } else {
            Color::rgb(236, 238, 244)
        };
        let text_muted = if is_reader {
            reader_muted
        } else if is_light {
            Color::rgb(96, 102, 112)
        } else {
            Color::rgb(154, 160, 172)
        };
        let chrome_text = if is_light {
            Color::rgb(28, 30, 34)
        } else {
            Color::rgb(236, 238, 244)
        };
        let chrome_muted = if is_light {
            Color::rgb(96, 102, 112)
        } else {
            Color::rgb(154, 160, 172)
        };
        let link_col = if is_light {
            accent
        } else {
            pal.accent_bright
        };
        let hairline = if is_light {
            Color::rgb(212, 217, 226)
        } else {
            Color::rgb(62, 66, 76)
        };
        let page_hairline = if is_reader { reader_hairline } else { hairline };

        // 1. Tab Strip (28px Apple Sequoia breathing room, pinned tabs + Pin + Reopen Closed)
        fb.fill_rect(ox, oy, cw, TAB_BAR_H, strip_bg);
        let pin_btn_w = 28usize;
        let reopen_btn_w = if !self.closed_tabs.is_empty() { 24usize } else { 0usize };
        let right_tools_w = pin_btn_w + reopen_btn_w + if reopen_btn_w > 0 { 16 } else { 10 };
        let pinned_cnt = self.tabs.iter().filter(|t| t.pinned).count();
        let unpinned_cnt = self.tabs.len().saturating_sub(pinned_cnt);
        let pinned_tab_w = 34usize;
        let avail_unpinned = cw.saturating_sub(36 + right_tools_w + pinned_cnt * (pinned_tab_w + 4));
        let tab_w = if unpinned_cnt > 0 {
            (avail_unpinned / unpinned_cnt).clamp(58, 166)
        } else {
            120
        };
        let mut tx = ox + 6;
        let tabs_right_limit = ox + cw.saturating_sub(right_tools_w + 26);
        for idx in 0..self.tabs.len() {
            let is_active = idx == self.active_tab;
            let is_pinned = self.tabs[idx].pinned;
            let this_w = if is_pinned { pinned_tab_w } else { tab_w };
            if tx + this_w > tabs_right_limit && idx > 0 {
                break;
            }
            let tab_hov = self.hover_target == Some(ClickTarget::SwitchTab(idx))
                || self.hover_target == Some(ClickTarget::CloseTab(idx));
            let close_hov = self.hover_target == Some(ClickTarget::CloseTab(idx));
            let ty = oy + 4;
            let th = TAB_BAR_H - 4;
            if is_active {
                fb.fill_top_rounded_gradient_v(tx, ty, this_w, th, 8, toolbar_bg, toolbar_bg);
                fb.fill_rect(tx, oy + TAB_BAR_H - 2, this_w, 2, toolbar_bg);
                if this_w > 16 {
                    fb.fill_rect_alpha(tx + 8, ty, this_w - 16, 1, color::WHITE, if is_light { 160 } else { 36 });
                }
            } else if tab_hov {
                fb.fill_top_rounded_gradient_v(tx, ty + 1, this_w, th - 2, 7, hover_tab_bg, hover_tab_bg);
            } else {
                fb.fill_top_rounded_gradient_v(
                    tx,
                    ty + 2,
                    this_w,
                    th - 3,
                    6,
                    inactive_tab_bg,
                    inactive_tab_bg,
                );
            }

            if idx + 1 < self.tabs.len() && !is_active && idx + 1 != self.active_tab {
                let div_x = tx + this_w + 2;
                fb.fill_rect_alpha(div_x, ty + 5, 1, th.saturating_sub(10), hairline, 180);
            }

            let dot_col = if is_pinned {
                accent
            } else if is_active {
                if matches!(self.tabs[idx].badge, UrlBadge::Https | UrlBadge::HttpsCa) {
                    Color::rgb(52, 211, 153)
                } else {
                    accent
                }
            } else {
                chrome_muted
            };

            if is_pinned {
                // Compact pinned tab: pin dot + single crisp initial, locked from closing
                fb.draw_circle_aa((tx + 9) as isize * 2, (ty + th / 2) as isize * 2, 5, dot_col);
                let init_ch = self.tabs[idx].title.chars().next().unwrap_or('S');
                let mut init_buf = [0u8; 4];
                let init_s = init_ch.encode_utf8(&mut init_buf);
                draw_ttf_centered(
                    fb,
                    tx + 14,
                    ty,
                    this_w.saturating_sub(16),
                    th,
                    init_s,
                    11,
                    if is_active { chrome_text } else { chrome_muted },
                );
            } else {
                fb.draw_circle_aa((tx + 11) as isize * 2, (ty + th / 2) as isize * 2, 6, dot_col);
                let close_reserve = if self.tabs.len() > 1 { 20 } else { 8 };
                let title_max = this_w.saturating_sub(20 + close_reserve);
                let title_display = truncate_tab_title(self.tabs[idx].title.as_str(), title_max);
                draw_ttf_vcenter(
                    fb,
                    tx + 19,
                    ty,
                    th,
                    title_max,
                    title_display.as_str(),
                    12,
                    if is_active { chrome_text } else { chrome_muted },
                );
            }

            self.click_regions.push(ClickRegion {
                x: tx,
                y: ty,
                w: this_w,
                h: th,
                target: ClickTarget::SwitchTab(idx),
            });

            if self.tabs.len() > 1 && !is_pinned {
                let cx = tx + this_w.saturating_sub(18);
                let cy = ty + (th.saturating_sub(14)) / 2;
                let x_mid = (cx + 7) as isize;
                let y_mid = (cy + 7) as isize;
                if close_hov {
                    fb.draw_circle_aa_alpha(
                        x_mid * 2,
                        y_mid * 2,
                        14,
                        if is_light { Color::rgb(0, 0, 0) } else { color::WHITE },
                        if is_light { 34 } else { 42 },
                    );
                }
                let x_col = if close_hov { chrome_text } else { chrome_muted };
                fb.draw_line_aa(x_mid as i64 - 3, y_mid as i64 - 3, x_mid as i64 + 3, y_mid as i64 + 3, 10, x_col, 230);
                fb.draw_line_aa(x_mid as i64 + 3, y_mid as i64 - 3, x_mid as i64 - 3, y_mid as i64 + 3, 10, x_col, 230);
                self.click_regions.push(ClickRegion {
                    x: cx,
                    y: cy,
                    w: 15,
                    h: 15,
                    target: ClickTarget::CloseTab(idx),
                });
            }

            tx += this_w + 4;
        }

        if self.tabs.len() < MAX_TABS && tx + 22 <= ox + cw.saturating_sub(right_tools_w) {
            let py = oy + 5;
            let plus_hov = self.hover_target == Some(ClickTarget::NewTab);
            let plus_bg = if plus_hov { hover_tab_bg } else { inactive_tab_bg };
            fb.fill_rounded_rect(tx, py, 20, 18, 9, plus_bg);
            let pcx = (tx + 10) as i64;
            let pcy = (py + 9) as i64;
            fb.draw_line_aa(pcx - 4, pcy, pcx + 4, pcy, 11, chrome_text, 235);
            fb.draw_line_aa(pcx, pcy - 4, pcx, pcy + 4, 11, chrome_text, 235);
            self.click_regions.push(ClickRegion {
                x: tx,
                y: py,
                w: 20,
                h: 18,
                target: ClickTarget::NewTab,
            });
        }

        // Right-side Tab Strip Power Controls: Reopen Closed Tab (when stack non-empty) + Pin Active Tab
        let mut rtx = ox + cw.saturating_sub(6);
        let active_pinned = self.tabs.get(self.active_tab).map_or(false, |t| t.pinned);
        rtx = rtx.saturating_sub(pin_btn_w);
        let pin_hov = self.hover_target == Some(ClickTarget::TogglePinActiveTab);
        let pin_bg = if active_pinned {
            if pin_hov { accent.lighten(18) } else { accent }
        } else if pin_hov {
            hover_tab_bg
        } else {
            inactive_tab_bg
        };
        let pin_fg = if active_pinned { color::WHITE } else { chrome_muted };
        fb.fill_rounded_rect(rtx, oy + 5, pin_btn_w, 18, 6, pin_bg);
        draw_ttf_centered(fb, rtx, oy + 5, pin_btn_w, 18, i18n::tr("Pin", "钉"), 10, pin_fg);
        self.click_regions.push(ClickRegion {
            x: rtx,
            y: oy + 5,
            w: pin_btn_w,
            h: 18,
            target: ClickTarget::TogglePinActiveTab,
        });

        if !self.closed_tabs.is_empty() && self.tabs.len() < MAX_TABS {
            rtx = rtx.saturating_sub(reopen_btn_w + 4);
            let re_hov = self.hover_target == Some(ClickTarget::ReopenClosedTab);
            fb.fill_rounded_rect(rtx, oy + 5, reopen_btn_w, 18, 6, if re_hov { hover_tab_bg } else { inactive_tab_bg });
            draw_ttf_centered(fb, rtx, oy + 5, reopen_btn_w, 18, "Re", 10, chrome_text);
            self.click_regions.push(ClickRegion {
                x: rtx,
                y: oy + 5,
                w: reopen_btn_w,
                h: 18,
                target: ClickTarget::ReopenClosedTab,
            });
        }

        // 2. Navigation Toolbar (32px Apple Sequoia breathing room)
        let nav_y = oy + TAB_BAR_H;
        fb.fill_rect(ox, nav_y, cw, NAV_BAR_H, toolbar_bg);

        let can_back = self.tabs.get(self.active_tab).map_or(false, |t| t.can_back());
        let can_fwd = self
            .tabs
            .get(self.active_tab)
            .map_or(false, |t| t.can_forward());
        let nav_btn_bg = if is_light {
            Color::rgb(240, 243, 248)
        } else {
            Color::rgb(54, 57, 66)
        };
        let nav_btn_hov = if is_light {
            Color::rgb(224, 230, 240)
        } else {
            Color::rgb(70, 74, 86)
        };

        // Safari Left Sidebar Toggle Button
        {
            let bx = ox + 6;
            let by = nav_y + 4;
            let bh = 24usize;
            let bw = 22usize;
            let hov = self.hover_target == Some(ClickTarget::ToggleSidebar);
            let bg = if self.sidebar_open {
                if hov { accent.lighten(18) } else { accent }
            } else if hov {
                nav_btn_hov
            } else {
                nav_btn_bg
            };
            let fg = if self.sidebar_open { color::WHITE } else { chrome_text };
            fb.fill_rounded_rect(bx, by, bw, bh, 8, bg);
            fb.draw_rounded_rect_outline(bx + 5, by + 6, 12, 11, 2, fg);
            fb.draw_vline(bx + 9, by + 7, 9, fg);
            self.click_regions.push(ClickRegion {
                x: bx,
                y: by,
                w: bw,
                h: bh,
                target: ClickTarget::ToggleSidebar,
            });
        }

        let nav_buttons: [(u8, bool, ClickTarget); 4] = [
            (0, can_back, ClickTarget::Back),
            (1, can_fwd, ClickTarget::Forward),
            (2, true, ClickTarget::Reload),
            (3, true, ClickTarget::Home),
        ];
        for (i, (kind, enabled, target)) in nav_buttons.into_iter().enumerate() {
            let bx = ox + 32 + i * 24;
            let by = nav_y + 4;
            let bh = 24usize;
            let bw = 22usize;
            let hov = self.hover_target == Some(target.clone()) && enabled;
            let bg = if hov { nav_btn_hov } else { nav_btn_bg };
            fb.fill_rounded_rect(bx, by, bw, bh, 11, bg);
            let fg = if enabled { chrome_text } else { chrome_muted };
            let alpha = if enabled { 242u8 } else { 110u8 };
            let cx = (bx + bw / 2) as i64;
            let cy = (by + bh / 2) as i64;
            match kind {
                0 => {
                    // Crisp AA left chevron (<)
                    fb.draw_line_aa(cx + 2, cy - 4, cx - 3, cy, 12, fg, alpha);
                    fb.draw_line_aa(cx - 3, cy, cx + 2, cy + 4, 12, fg, alpha);
                }
                1 => {
                    // Crisp AA right chevron (>)
                    fb.draw_line_aa(cx - 2, cy - 4, cx + 3, cy, 12, fg, alpha);
                    fb.draw_line_aa(cx + 3, cy, cx - 2, cy + 4, 12, fg, alpha);
                }
                2 => {
                    // Crisp AA circular reload arc + arrowhead
                    fb.draw_ring_aa((cx as isize) * 2, (cy as isize) * 2, 11, 8, fg, alpha);
                    fb.fill_rect((cx + 2) as usize, (cy - 6) as usize, 5, 5, bg);
                    fb.draw_line_aa(cx + 2, cy - 5, cx + 5, cy - 2, 11, fg, alpha);
                    fb.draw_line_aa(cx + 5, cy - 2, cx + 1, cy - 2, 11, fg, alpha);
                }
                _ => {
                    // Crisp AA vector home glyph
                    fb.draw_line_aa(cx - 5, cy, cx, cy - 5, 11, fg, alpha);
                    fb.draw_line_aa(cx, cy - 5, cx + 5, cy, 11, fg, alpha);
                    fb.draw_line_aa(cx - 3, cy, cx - 3, cy + 4, 11, fg, alpha);
                    fb.draw_line_aa(cx + 3, cy, cx + 3, cy + 4, 11, fg, alpha);
                    fb.draw_line_aa(cx - 3, cy + 4, cx + 3, cy + 4, 11, fg, alpha);
                }
            }
            self.click_regions.push(ClickRegion {
                x: bx,
                y: by,
                w: bw,
                h: bh,
                target,
            });
        }

        // Rounded Omnibox pill + Bookmark Star + Reader Mode (Aa) + Linux MicroVM toggle
        let (omni_x, omni_w, star_x, reader_x, linux_x) = nav_bar_layout(ox, cw);
        let omni_y = nav_y + 4;
        let omni_h = 24usize;
        if omni_w >= 64 {
            fb.fill_rounded_rect(omni_x, omni_y, omni_w, omni_h, 12, omnibox_bg);
            if self.omnibox_focused {
                fb.draw_rounded_rect_outline(omni_x, omni_y, omni_w, omni_h, 12, accent);
                if omni_w > 4 && omni_h > 4 {
                    fb.draw_rounded_rect_outline_alpha(
                        omni_x + 1,
                        omni_y + 1,
                        omni_w - 2,
                        omni_h - 2,
                        11,
                        accent,
                        150,
                    );
                }
            } else {
                let omni_bdr = if self.hover_target == Some(ClickTarget::FocusOmnibox) {
                    accent.blend(hairline, 120)
                } else {
                    hairline
                };
                fb.draw_rounded_rect_outline(omni_x, omni_y, omni_w, omni_h, 12, omni_bdr);
            }

            let badge = self
                .tabs
                .get(self.active_tab)
                .map_or(UrlBadge::Local, |t| t.badge);
            let (badge_bg, badge_fg) = badge.colors(is_light);
            let badge_txt = badge.label();
            let has_lock = matches!(badge, UrlBadge::Https | UrlBadge::HttpsCa);
            let lock_extra = if has_lock { 11usize } else { 0usize };
            let badge_w = ttf::text_width_px(badge_txt, 10) + 12 + lock_extra;
            let badge_h = 16usize;
            let badge_y = omni_y + (omni_h.saturating_sub(badge_h)) / 2;
            fb.fill_rounded_rect(omni_x + 4, badge_y, badge_w, badge_h, 8, badge_bg);
            if has_lock {
                draw_padlock_glyph(fb, omni_x + 9, badge_y + 4, badge_fg);
                draw_ttf_vcenter(
                    fb,
                    omni_x + 18,
                    badge_y,
                    badge_h,
                    badge_w.saturating_sub(16),
                    badge_txt,
                    10,
                    badge_fg,
                );
            } else {
                draw_ttf_centered(fb, omni_x + 4, badge_y, badge_w, badge_h, badge_txt, 10, badge_fg);
            }

            let text_x = omni_x + badge_w + 10;
            let text_max_w = omni_w.saturating_sub(badge_w + 18);
            let display_str = if self.omnibox_focused {
                self.omnibox.as_str()
            } else {
                self.active_url()
            };

            if self.omnibox_focused {
                let (slice, caret_px) =
                    visible_omnibox_slice(display_str, self.omnibox_cursor, text_max_w, 12);
                if self.omnibox_selected && !slice.is_empty() {
                    let sel_w = ttf::text_width_px(slice, 12).min(text_max_w);
                    fb.fill_rounded_rect(
                        text_x.saturating_sub(2),
                        omni_y + 4,
                        sel_w + 4,
                        16,
                        4,
                        accent,
                    );
                    draw_ttf_vcenter(fb, text_x, omni_y, omni_h, text_max_w, slice, 12, color::WHITE);
                } else {
                    draw_ttf_vcenter(fb, text_x, omni_y, omni_h, text_max_w, slice, 12, chrome_text);
                    let cx = text_x + caret_px.min(text_max_w.saturating_sub(1));
                    fb.fill_rect(cx, omni_y + 5, 2, 14, accent);
                }
            } else {
                draw_ttf_vcenter(
                    fb,
                    text_x,
                    omni_y,
                    omni_h,
                    text_max_w,
                    display_str,
                    12,
                    chrome_text,
                );
            }

            self.click_regions.push(ClickRegion {
                x: omni_x,
                y: omni_y,
                w: omni_w,
                h: omni_h,
                target: ClickTarget::FocusOmnibox,
            });
        }

        let active_starred = self.is_bookmarked(self.active_url());
        let star_hov = self.hover_target == Some(ClickTarget::ToggleBookmark);
        let star_bg = if active_starred {
            if is_light {
                Color::rgb(254, 243, 199)
            } else {
                Color::rgb(78, 58, 18)
            }
        } else if star_hov {
            nav_btn_hov
        } else {
            nav_btn_bg
        };
        let star_col = if active_starred {
            Color::rgb(245, 158, 11)
        } else if star_hov {
            chrome_text
        } else {
            chrome_muted
        };
        fb.fill_rounded_rect(star_x, omni_y, 24, omni_h, 9, star_bg);
        draw_star_icon(fb, star_x + 6, omni_y + 6, active_starred, star_col);
        self.click_regions.push(ClickRegion {
            x: star_x,
            y: omni_y,
            w: 24,
            h: omni_h,
            target: ClickTarget::ToggleBookmark,
        });

        let reader_hov = self.hover_target == Some(ClickTarget::ToggleReader);
        let reader_bg = if self.reader_mode || self.reader_popover_open {
            if reader_hov { accent.lighten(18) } else { accent }
        } else if reader_hov {
            nav_btn_hov
        } else {
            nav_btn_bg
        };
        let reader_fg = if self.reader_mode || self.reader_popover_open {
            color::WHITE
        } else {
            chrome_text
        };
        fb.fill_rounded_rect(reader_x, omni_y, 28, omni_h, 9, reader_bg);
        draw_ttf_centered(fb, reader_x, omni_y, 28, omni_h, "Aa", 11, reader_fg);
        self.click_regions.push(ClickRegion {
            x: reader_x,
            y: omni_y,
            w: 28,
            h: omni_h,
            target: ClickTarget::ToggleReader,
        });

        let linux_hov = self.hover_target == Some(ClickTarget::ToggleLinuxChrome);
        let linux_bg = if self.linux_chrome_mode {
            let base = Color::rgb(16, 185, 129);
            if linux_hov { base.lighten(18) } else { base }
        } else if linux_hov {
            nav_btn_hov
        } else {
            nav_btn_bg
        };
        let linux_fg = if self.linux_chrome_mode {
            color::WHITE
        } else {
            chrome_text
        };
        fb.fill_rounded_rect(linux_x, omni_y, 40, omni_h, 9, linux_bg);
        draw_ttf_centered(fb, linux_x, omni_y, 40, omni_h, "Linux", 11, linux_fg);
        self.click_regions.push(ClickRegion {
            x: linux_x,
            y: omni_y,
            w: 40,
            h: omni_h,
            target: ClickTarget::ToggleLinuxChrome,
        });

        // 3. Bookmarks Bar (22px below nav toolbar) + Compact Right-Aligned Per-Tab Zoom Cluster (- 100% +)
        let bm_y = nav_y + NAV_BAR_H;
        fb.fill_rect(ox, bm_y, cw, BOOKMARK_BAR_H, toolbar_bg);
        let pill_bg = if is_light {
            Color::rgb(242, 245, 250)
        } else {
            Color::rgb(52, 56, 66)
        };
        let pill_hov_bg = if is_light {
            Color::rgb(226, 232, 244)
        } else {
            Color::rgb(68, 74, 88)
        };

        let show_zoom_bar = cw >= 320;
        let zoom_cluster_w = if show_zoom_bar { 82usize } else { 0usize };
        let bm_right_lim = ox + cw.saturating_sub(zoom_cluster_w + 8);
        let mut bx = ox + 8;
        for &(en, zh, url) in &BOOKMARKS {
            let label = i18n::tr(en, zh);
            let pw = ttf::text_width_px(label, 11) + 14;
            if bx + pw > bm_right_lim {
                break;
            }
            let target = ClickTarget::Navigate(String::from(url));
            let is_hov = self.hover_target == Some(target.clone());
            fb.fill_rounded_rect(bx, bm_y + 2, pw, 17, 8, if is_hov { pill_hov_bg } else { pill_bg });
            draw_ttf_centered(fb, bx, bm_y + 2, pw, 17, label, 11, chrome_text);
            self.click_regions.push(ClickRegion {
                x: bx,
                y: bm_y + 2,
                w: pw,
                h: 17,
                target,
            });
            bx += pw + 6;
        }
        if show_zoom_bar {
            let z_pct = self.active_zoom();
            let zx = ox + cw.saturating_sub(zoom_cluster_w + 4);
            let zy = bm_y + 2;
            let zh_h = 17usize;
            let minus_hov = self.hover_target == Some(ClickTarget::ZoomOut);
            let pct_hov = self.hover_target == Some(ClickTarget::ZoomReset);
            let plus_hov = self.hover_target == Some(ClickTarget::ZoomIn);
            fb.fill_rounded_rect(zx, zy, 18, zh_h, 6, if minus_hov { pill_hov_bg } else { pill_bg });
            draw_ttf_centered(fb, zx, zy, 18, zh_h, "-", 11, chrome_text);
            self.click_regions.push(ClickRegion {
                x: zx,
                y: zy,
                w: 18,
                h: zh_h,
                target: ClickTarget::ZoomOut,
            });
            let pct_lbl = format!("{}%", z_pct);
            let pct_x = zx + 20;
            let pct_w = 40usize;
            let pct_bg = if z_pct != 100 {
                if pct_hov { accent.lighten(18) } else { accent }
            } else if pct_hov {
                pill_hov_bg
            } else {
                pill_bg
            };
            let pct_fg = if z_pct != 100 { color::WHITE } else { chrome_muted };
            fb.fill_rounded_rect(pct_x, zy, pct_w, zh_h, 6, pct_bg);
            draw_ttf_centered(fb, pct_x, zy, pct_w, zh_h, &pct_lbl, 10, pct_fg);
            self.click_regions.push(ClickRegion {
                x: pct_x,
                y: zy,
                w: pct_w,
                h: zh_h,
                target: ClickTarget::ZoomReset,
            });
            let plus_x = pct_x + pct_w + 2;
            fb.fill_rounded_rect(plus_x, zy, 18, zh_h, 6, if plus_hov { pill_hov_bg } else { pill_bg });
            draw_ttf_centered(fb, plus_x, zy, 18, zh_h, "+", 11, chrome_text);
            self.click_regions.push(ClickRegion {
                x: plus_x,
                y: zy,
                w: 18,
                h: zh_h,
                target: ClickTarget::ZoomIn,
            });
        }
        fb.draw_hline(ox, bm_y + BOOKMARK_BAR_H - 1, cw, hairline);

        // 3b. Optional In-Page Find Bar (Ctrl+F, with Aa Match-Case & Clear ×)
        let mut top_h = CHROME_TOP_H;
        if self.find_open && ch >= CHROME_TOP_H + FIND_BAR_H + 16 {
            let fy = oy + CHROME_TOP_H;
            let find_bg = if is_light {
                Color::rgb(246, 248, 252)
            } else {
                Color::rgb(36, 38, 46)
            };
            fb.fill_rect(ox, fy, cw, FIND_BAR_H, find_bg);
            let lbl = i18n::tr("Find:", "查找:");
            let lbl_w = ttf::text_width_px(lbl, 11);
            draw_ttf_vcenter(fb, ox + 8, fy, FIND_BAR_H, lbl_w + 4, lbl, 11, chrome_muted);

            let input_x = ox + 14 + lbl_w;
            let controls_w = 172usize;
            let input_w = cw.saturating_sub(14 + lbl_w + controls_w + 8).max(72);
            let input_bg = if is_light {
                color::WHITE
            } else {
                Color::rgb(22, 24, 30)
            };
            let input_border = if self.find_focused { accent } else { hairline };
            fb.fill_rounded_rect(input_x, fy + 3, input_w, 20, 7, input_bg);
            fb.draw_rounded_rect_outline(input_x, fy + 3, input_w, 20, 7, input_border);
            let has_clear = !self.find_query.is_empty() && input_w >= 44;
            let clear_res = if has_clear { 20usize } else { 0usize };
            let q_max = input_w.saturating_sub(12 + clear_res);
            let (q_slice, q_caret) =
                visible_omnibox_slice(&self.find_query, self.find_query.len(), q_max, 12);
            if q_slice.is_empty() && !self.find_focused {
                draw_ttf_vcenter(
                    fb,
                    input_x + 6,
                    fy + 3,
                    20,
                    q_max,
                    i18n::tr("Search page...", "在页面中查找..."),
                    12,
                    chrome_muted,
                );
            } else {
                draw_ttf_vcenter(fb, input_x + 6, fy + 3, 20, q_max, q_slice, 12, chrome_text);
                if self.find_focused {
                    let cx = input_x + 6 + q_caret.min(q_max.saturating_sub(1));
                    fb.fill_rect(cx, fy + 6, 2, 13, accent);
                }
            }
            self.click_regions.push(ClickRegion {
                x: input_x,
                y: fy + 3,
                w: input_w.saturating_sub(clear_res),
                h: 20,
                target: ClickTarget::FocusFind,
            });
            if has_clear {
                let clr_x = input_x + input_w.saturating_sub(19);
                let clr_y = fy + 5;
                let clr_hov = self.hover_target == Some(ClickTarget::ClearFind);
                fb.draw_circle_aa_alpha(
                    (clr_x + 8) as isize * 2,
                    (clr_y + 8) as isize * 2,
                    14,
                    if clr_hov { accent } else { chrome_muted },
                    if clr_hov { 200 } else { 70 },
                );
                let cx = (clr_x + 8) as i64;
                let cy = (clr_y + 8) as i64;
                let x_fg = if clr_hov { color::WHITE } else { chrome_text };
                fb.draw_line_aa(cx - 2, cy - 2, cx + 2, cy + 2, 10, x_fg, 235);
                fb.draw_line_aa(cx + 2, cy - 2, cx - 2, cy + 2, 10, x_fg, 235);
                self.click_regions.push(ClickRegion {
                    x: clr_x,
                    y: fy + 3,
                    w: 18,
                    h: 20,
                    target: ClickTarget::ClearFind,
                });
            }

            let count_txt = if self.find_matches == 0 {
                String::from("0/0")
            } else {
                format!("{}/{}", self.find_current + 1, self.find_matches)
            };
            let count_fg = if !self.find_query.is_empty() && self.find_matches == 0 {
                Color::rgb(220, 38, 38)
            } else {
                chrome_muted
            };
            let count_x = input_x + input_w + 6;
            draw_ttf_vcenter(fb, count_x, fy, FIND_BAR_H, 48, &count_txt, 11, count_fg);

            let btn_y = fy + 3;
            // Aa Match-Case Toggle Pill
            let case_x = ox + cw.saturating_sub(104);
            let case_hov = self.hover_target == Some(ClickTarget::ToggleFindCase);
            let case_bg = if self.find_case_sensitive {
                if case_hov { accent.lighten(18) } else { accent }
            } else if case_hov {
                nav_btn_hov
            } else {
                nav_btn_bg
            };
            let case_fg = if self.find_case_sensitive { color::WHITE } else { chrome_text };
            fb.fill_rounded_rect(case_x, btn_y, 26, 20, 6, case_bg);
            draw_ttf_centered(fb, case_x, btn_y, 26, 20, "Aa", 10, case_fg);
            self.click_regions.push(ClickRegion {
                x: case_x,
                y: btn_y,
                w: 26,
                h: 20,
                target: ClickTarget::ToggleFindCase,
            });

            let prev_x = ox + cw.saturating_sub(74);
            let next_x = ox + cw.saturating_sub(50);
            let close_x = ox + cw.saturating_sub(26);
            let find_btns: [(usize, u8, ClickTarget); 3] = [
                (prev_x, 0, ClickTarget::FindPrev),
                (next_x, 1, ClickTarget::FindNext),
                (close_x, 2, ClickTarget::FindClose),
            ];
            for (bx, kind, target) in find_btns {
                let hov = self.hover_target == Some(target.clone());
                fb.fill_rounded_rect(bx, btn_y, 20, 20, 6, if hov { nav_btn_hov } else { nav_btn_bg });
                let cx = (bx + 10) as i64;
                let cy = (btn_y + 10) as i64;
                match kind {
                    0 => {
                        fb.draw_line_aa(cx + 2, cy - 3, cx - 2, cy, 11, chrome_text, 235);
                        fb.draw_line_aa(cx - 2, cy, cx + 2, cy + 3, 11, chrome_text, 235);
                    }
                    1 => {
                        fb.draw_line_aa(cx - 2, cy - 3, cx + 2, cy, 11, chrome_text, 235);
                        fb.draw_line_aa(cx + 2, cy, cx - 2, cy + 3, 11, chrome_text, 235);
                    }
                    _ => {
                        fb.draw_line_aa(cx - 3, cy - 3, cx + 3, cy + 3, 10, chrome_text, 235);
                        fb.draw_line_aa(cx + 3, cy - 3, cx - 3, cy + 3, 10, chrome_text, 235);
                    }
                }
                self.click_regions.push(ClickRegion {
                    x: bx,
                    y: btn_y,
                    w: 20,
                    h: 20,
                    target,
                });
            }
            fb.draw_hline(ox, fy + FIND_BAR_H - 1, cw, hairline);
            top_h += FIND_BAR_H;
        }

        // 3c. Optional Heavy-SPA Translucent Apple MicroVM Handoff Banner
        // Never displayed on chrome://newtab, boot, or lightweight pages.
        let show_spa_banner = !self.linux_chrome_mode
            && self
                .tabs
                .get(self.active_tab)
                .map_or(false, |t| t.spa_report.recommend_linux_chrome && !t.spa_banner_dismissed);
        if show_spa_banner && ch >= top_h + SPA_BANNER_H + 24 {
            let sy = oy + top_h;
            let base_bg = if is_light {
                Color::rgb(242, 246, 252)
            } else {
                Color::rgb(20, 26, 38)
            };
            let glass_tint = if is_light {
                Color::rgb(228, 240, 255)
            } else {
                Color::rgb(30, 48, 82)
            };
            let border_tint = if is_light {
                Color::rgb(147, 197, 253)
            } else {
                Color::rgb(96, 165, 250)
            };
            let banner_fg = if is_light {
                Color::rgb(24, 42, 74)
            } else {
                Color::rgb(226, 238, 255)
            };
            fb.fill_rect(ox, sy, cw, SPA_BANNER_H, base_bg);
            let pill_x = ox + 6;
            let pill_y = sy + 3;
            let pill_w = cw.saturating_sub(12);
            let pill_h = SPA_BANNER_H.saturating_sub(6);
            if pill_w >= 80 {
                fb.fill_rounded_rect_alpha(pill_x, pill_y, pill_w, pill_h, 8, glass_tint, 224);
                fb.fill_rect_alpha(
                    pill_x + 8,
                    pill_y + 1,
                    pill_w.saturating_sub(16),
                    1,
                    color::WHITE,
                    if is_light { 165 } else { 42 },
                );
                fb.draw_rounded_rect_outline_alpha(
                    pill_x,
                    pill_y,
                    pill_w,
                    pill_h,
                    8,
                    border_tint,
                    150,
                );

                // Subtle dismiss X button on the far right
                let close_w = 18usize;
                let close_x = pill_x + pill_w.saturating_sub(close_w + 5);
                let close_y = pill_y + 3;
                let close_h = pill_h.saturating_sub(6);
                let close_hov = self.hover_target == Some(ClickTarget::DismissSpaBanner);
                if close_hov {
                    fb.fill_rounded_rect_alpha(close_x, close_y, close_w, close_h, 5, chrome_muted, 70);
                }
                let cx = (close_x + close_w / 2) as i64;
                let cy = (close_y + close_h / 2) as i64;
                fb.draw_line_aa(cx - 3, cy - 3, cx + 3, cy + 3, 10, banner_fg, 210);
                fb.draw_line_aa(cx + 3, cy - 3, cx - 3, cy + 3, 10, banner_fg, 210);
                self.click_regions.push(ClickRegion {
                    x: close_x,
                    y: close_y,
                    w: close_w,
                    h: close_h,
                    target: ClickTarget::DismissSpaBanner,
                });

                // 1-click Linux Chrome MicroVM handoff pill button
                let cta_lbl = "Open MicroVM";
                let cta_w = (ttf::text_width_px(cta_lbl, 11) + 16).min(pill_w / 3);
                let cta_x = close_x.saturating_sub(cta_w + 6);
                let cta_y = pill_y + 3;
                let cta_h = pill_h.saturating_sub(6);
                let cta_hov = self.hover_target == Some(ClickTarget::OpenSpaInLinuxChrome);
                let cta_bg = if cta_hov { accent.lighten(18) } else { accent };
                fb.fill_rounded_rect(cta_x, cta_y, cta_w, cta_h, 6, cta_bg);
                draw_ttf_centered(fb, cta_x, cta_y, cta_w, cta_h, cta_lbl, 11, color::WHITE);
                self.click_regions.push(ClickRegion {
                    x: cta_x,
                    y: cta_y,
                    w: cta_w,
                    h: cta_h,
                    target: ClickTarget::OpenSpaInLinuxChrome,
                });

                // Status dot + banner copy
                fb.draw_circle_aa_alpha(
                    (pill_x + 12) as isize * 2,
                    (pill_y + pill_h / 2) as isize * 2,
                    7,
                    accent,
                    240,
                );
                let msg_x = pill_x + 22;
                let msg_w = cta_x.saturating_sub(msg_x + 8);
                if msg_w >= 48 {
                    let msg = "Complex Web App detected — Open in Linux Chrome MicroVM";
                    draw_ttf_vcenter(fb, msg_x, pill_y, pill_h, msg_w, msg, 11, banner_fg);
                }
            }
            fb.draw_hline(ox, sy + SPA_BANNER_H - 1, cw, hairline);
            top_h += SPA_BANNER_H;
        }

        // 4. Optional Safari Left Sidebar Drawer + Content Viewport
        let mut vp_x = ox;
        let vp_y = oy + top_h;
        let mut vp_w = cw;
        let vp_h = ch.saturating_sub(top_h);

        if self.sidebar_open && !self.linux_chrome_mode && cw >= 280 && vp_h >= 60 {
            let sw = SIDEBAR_W.min(cw / 3).max(126);
            self.render_sidebar(fb, ox, vp_y, sw, vp_h, is_light, accent, chrome_text, chrome_muted, hairline);
            vp_x += sw + 1;
            vp_w = vp_w.saturating_sub(sw + 1);
        }

        fb.fill_rect(vp_x, vp_y, vp_w, vp_h, canvas_bg);

        let is_newtab = self.tabs.get(self.active_tab).map_or(true, |t| t.is_newtab);
        if self.linux_chrome_mode {
            self.render_linux_chrome_viewport(
                fb,
                vp_x,
                vp_y,
                vp_w,
                vp_h,
                is_light,
                chrome_text,
                chrome_muted,
                hairline,
            );
        } else if is_newtab {
            let content_h = self.render_newtab(
                fb,
                vp_x,
                vp_y,
                vp_w,
                vp_h,
                is_light,
                pal,
                chrome_text,
                chrome_muted,
                hairline,
            );
            if let Some(tab) = self.tabs.get_mut(self.active_tab) {
                tab.content_h = content_h;
                tab.viewport_h = vp_h;
            }
        } else {
            self.render_blocks(
                fb,
                vp_x,
                vp_y,
                vp_w,
                vp_h,
                is_light,
                pal,
                text_primary,
                text_muted,
                link_col,
                page_hairline,
            );
        }

        // 5. Floating Safari `Aa` Reader Appearance Popover (topmost overlay & click priority)
        if self.reader_popover_open && !self.linux_chrome_mode && cw >= 220 && ch >= CHROME_TOP_H + 100 {
            self.render_reader_popover(
                fb,
                ox,
                cw,
                nav_y + NAV_BAR_H + 4,
                reader_x,
                is_light,
                accent,
                chrome_text,
                chrome_muted,
                hairline,
            );
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn render_sidebar(
        &mut self,
        fb: &mut Framebuffer,
        sx: usize,
        sy: usize,
        sw: usize,
        sh: usize,
        is_light: bool,
        accent: Color,
        fg: Color,
        muted: Color,
        hairline: Color,
    ) {
        let sb_bg = if is_light {
            Color::rgb(245, 247, 251)
        } else {
            Color::rgb(26, 28, 35)
        };
        let pill_bg = if is_light {
            Color::rgb(232, 236, 244)
        } else {
            Color::rgb(42, 46, 56)
        };
        let row_hov = if is_light {
            Color::rgb(228, 234, 246)
        } else {
            Color::rgb(44, 48, 60)
        };
        fb.fill_rect(sx, sy, sw, sh, sb_bg);
        fb.draw_vline(sx + sw, sy, sh, hairline);

        // 3 Segmented Tabs: Bookmarks | History | Downloads
        let seg_x = sx + 6;
        let seg_y = sy + 6;
        let seg_w = sw.saturating_sub(12);
        let seg_h = 22usize;
        fb.fill_rounded_rect(seg_x, seg_y, seg_w, seg_h, 7, pill_bg);
        let tabs: [(SidebarTab, &str); 3] = [
            (SidebarTab::Bookmarks, i18n::tr("Marks", "书签")),
            (SidebarTab::History, i18n::tr("Hist", "历史")),
            (SidebarTab::Downloads, i18n::tr("DLs", "下载")),
        ];
        let tw_each = seg_w.saturating_sub(4) / 3;
        for (i, (stab, lbl)) in tabs.into_iter().enumerate() {
            let tx = seg_x + 2 + i * tw_each;
            let bw = if i == 2 {
                (seg_x + seg_w.saturating_sub(2)).saturating_sub(tx)
            } else {
                tw_each
            };
            let active = self.sidebar_tab == stab;
            let target = ClickTarget::SelectSidebarTab(stab);
            let hov = self.hover_target == Some(target.clone());
            if active {
                fb.fill_rounded_rect(tx, seg_y + 2, bw, seg_h - 4, 5, accent);
            } else if hov {
                fb.fill_rounded_rect(tx, seg_y + 2, bw, seg_h - 4, 5, row_hov);
            }
            draw_ttf_centered(
                fb,
                tx,
                seg_y + 2,
                bw,
                seg_h - 4,
                lbl,
                10,
                if active { color::WHITE } else { fg },
            );
            self.click_regions.push(ClickRegion {
                x: tx,
                y: seg_y + 2,
                w: bw,
                h: seg_h - 4,
                target,
            });
        }

        let mut ry = sy + 36;
        let row_x = sx + 6;
        let row_w = sw.saturating_sub(12);
        let max_y = sy + sh.saturating_sub(8);

        match self.sidebar_tab {
            SidebarTab::Bookmarks => {
                // Live user bookmarks first, then curated defaults (deduplicated)
                let mut shown_urls: Vec<String> = Vec::new();
                let mut entries: Vec<(String, String, bool)> = Vec::new();
                for bm in &self.user_bookmarks {
                    if !shown_urls.iter().any(|u| u == &bm.url) {
                        shown_urls.push(bm.url.clone());
                        entries.push((bm.title.clone(), bm.url.clone(), true));
                    }
                }
                for &(en, zh, url) in &BOOKMARKS {
                    if !shown_urls.iter().any(|u| u == url) {
                        shown_urls.push(String::from(url));
                        entries.push((String::from(i18n::tr(en, zh)), String::from(url), false));
                    }
                }
                for (title, url, is_user) in entries {
                    if ry + 32 > max_y {
                        break;
                    }
                    let target = ClickTarget::Navigate(url.clone());
                    let hov = self.hover_target == Some(target.clone());
                    let active = self.active_url() == url;
                    if active {
                        fb.fill_rounded_rect_alpha(row_x, ry, row_w, 30, 7, accent, 38);
                    } else if hov {
                        fb.fill_rounded_rect(row_x, ry, row_w, 30, 7, row_hov);
                    }
                    let dot_col = if is_user { Color::rgb(245, 158, 11) } else { accent };
                    fb.draw_circle_aa((row_x + 9) as isize * 2, (ry + 11) as isize * 2, 5, dot_col);
                    ttf::draw_str(fb, row_x + 17, ry + 3, &title, 11, fg, row_w.saturating_sub(20));
                    ttf::draw_str(fb, row_x + 17, ry + 16, &url, 10, muted, row_w.saturating_sub(20));
                    self.click_regions.push(ClickRegion {
                        x: row_x,
                        y: ry,
                        w: row_w,
                        h: 30,
                        target,
                    });
                    ry += 32;
                }
            }
            SidebarTab::History => {
                if self.global_history.is_empty() {
                    ttf::draw_str(
                        fb,
                        row_x + 4,
                        ry + 6,
                        i18n::tr("No browsing history yet", "暂无浏览历史"),
                        11,
                        muted,
                        row_w.saturating_sub(8),
                    );
                } else {
                    // Header with Clear button
                    let hdr = format!("{} ({})", i18n::tr("Recent", "最近访问"), self.global_history.len());
                    ttf::draw_str(fb, row_x + 2, ry + 2, &hdr, 10, muted, row_w.saturating_sub(42));
                    let clr_w = 34usize;
                    let clr_x = row_x + row_w.saturating_sub(clr_w);
                    let clr_hov = self.hover_target == Some(ClickTarget::ClearHistory);
                    fb.fill_rounded_rect(clr_x, ry, clr_w, 16, 5, if clr_hov { row_hov } else { pill_bg });
                    draw_ttf_centered(fb, clr_x, ry, clr_w, 16, i18n::tr("Clr", "清空"), 10, muted);
                    self.click_regions.push(ClickRegion {
                        x: clr_x,
                        y: ry,
                        w: clr_w,
                        h: 16,
                        target: ClickTarget::ClearHistory,
                    });
                    ry += 20;

                    for (url, title, hh, mm) in self.global_history.iter().rev() {
                        if ry + 32 > max_y {
                            break;
                        }
                        let target = ClickTarget::Navigate(url.clone());
                        let hov = self.hover_target == Some(target.clone());
                        if hov {
                            fb.fill_rounded_rect(row_x, ry, row_w, 30, 7, row_hov);
                        }
                        let ts = format!("{:02}:{:02}", hh, mm);
                        let ts_w = ttf::text_width_px(&ts, 10) + 4;
                        ttf::draw_str(fb, row_x + 6, ry + 3, title, 11, fg, row_w.saturating_sub(ts_w + 10));
                        ttf::draw_str(fb, row_x + row_w.saturating_sub(ts_w), ry + 4, &ts, 10, muted, ts_w);
                        ttf::draw_str(fb, row_x + 6, ry + 16, url, 10, muted, row_w.saturating_sub(10));
                        self.click_regions.push(ClickRegion {
                            x: row_x,
                            y: ry,
                            w: row_w,
                            h: 30,
                            target,
                        });
                        ry += 32;
                    }
                }
            }
            SidebarTab::Downloads => {
                let files: Vec<fs::FileEntry> = fs::list()
                    .into_iter()
                    .filter(|e| {
                        e.name
                            .strip_prefix("home/wmos/Downloads/")
                            .map_or(false, |leaf| !leaf.is_empty())
                    })
                    .collect();
                if files.is_empty() {
                    ttf::draw_str(
                        fb,
                        row_x + 4,
                        ry + 6,
                        i18n::tr("No downloads yet", "暂无下载文件"),
                        11,
                        muted,
                        row_w.saturating_sub(8),
                    );
                } else {
                    for entry in files {
                        if ry + 32 > max_y {
                            break;
                        }
                        let leaf = entry
                            .name
                            .strip_prefix("home/wmos/Downloads/")
                            .unwrap_or(&entry.name);
                        let target = ClickTarget::OpenFile(entry.name.clone());
                        let hov = self.hover_target == Some(target.clone());
                        if hov {
                            fb.fill_rounded_rect(row_x, ry, row_w, 30, 7, row_hov);
                        }
                        ttf::draw_str(fb, row_x + 6, ry + 3, leaf, 11, fg, row_w.saturating_sub(10));
                        let sz = format_bytes(entry.size);
                        ttf::draw_str(fb, row_x + 6, ry + 16, &sz, 10, muted, row_w.saturating_sub(10));
                        self.click_regions.push(ClickRegion {
                            x: row_x,
                            y: ry,
                            w: row_w,
                            h: 30,
                            target,
                        });
                        ry += 32;
                    }
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn render_reader_popover(
        &mut self,
        fb: &mut Framebuffer,
        ox: usize,
        cw: usize,
        pop_y: usize,
        anchor_x: usize,
        is_light: bool,
        accent: Color,
        fg: Color,
        muted: Color,
        hairline: Color,
    ) {
        let pop_w = 204usize.min(cw.saturating_sub(16));
        let pop_h = 114usize;
        let pop_x = anchor_x
            .saturating_sub(pop_w.saturating_sub(36))
            .clamp(ox + 8, ox + cw.saturating_sub(pop_w + 8));

        let glass_tint = if is_light {
            Color::rgb(250, 251, 254)
        } else {
            Color::rgb(30, 33, 42)
        };
        fb.draw_soft_shadow(pop_x, pop_y, pop_w, pop_h, 12, 12, 5, if is_light { 74 } else { 140 });
        fb.draw_glass_panel(
            pop_x,
            pop_y,
            pop_w,
            pop_h,
            12,
            glass_tint,
            if is_light { 238 } else { 228 },
            hairline,
            if is_light { 180 } else { 120 },
            true,
        );

        // Row 1: Reader Mode toggle pill
        let r1_y = pop_y + 10;
        ttf::draw_str(fb, pop_x + 12, r1_y + 3, i18n::tr("Reader", "阅读视图"), 12, fg, 92);
        let tog_w = 62usize;
        let tog_x = pop_x + pop_w.saturating_sub(tog_w + 10);
        let tog_hov = self.hover_target == Some(ClickTarget::ToggleReaderModeOnly);
        let tog_bg = if self.reader_mode {
            if tog_hov { accent.lighten(18) } else { accent }
        } else if is_light {
            Color::rgb(228, 232, 240)
        } else {
            Color::rgb(52, 56, 68)
        };
        fb.fill_rounded_rect(tog_x, r1_y, tog_w, 20, 10, tog_bg);
        draw_ttf_centered(
            fb,
            tog_x,
            r1_y,
            tog_w,
            20,
            if self.reader_mode { "ON" } else { "OFF" },
            10,
            if self.reader_mode { color::WHITE } else { muted },
        );
        self.click_regions.push(ClickRegion {
            x: tog_x,
            y: r1_y,
            w: tog_w,
            h: 20,
            target: ClickTarget::ToggleReaderModeOnly,
        });

        fb.draw_hline(pop_x + 10, pop_y + 36, pop_w.saturating_sub(20), hairline);

        // Row 2: 4 Apple Reader Theme Swatches (Light / Sepia / Slate / Night)
        let themes = [
            ReaderTheme::Light,
            ReaderTheme::Sepia,
            ReaderTheme::Slate,
            ReaderTheme::Night,
        ];
        let sw_y = pop_y + 43;
        let sw_h = 26usize;
        let sw_gap = 6usize;
        let sw_w = (pop_w.saturating_sub(20 + sw_gap * 3)) / 4;
        for (i, theme) in themes.into_iter().enumerate() {
            let sx = pop_x + 10 + i * (sw_w + sw_gap);
            let (tbg, tfg, _, tbdr) = theme.colors();
            let active = self.reader_theme == theme;
            let target = ClickTarget::SetReaderTheme(theme);
            let hov = self.hover_target == Some(target.clone());
            fb.fill_rounded_rect(sx, sw_y, sw_w, sw_h, 7, tbg);
            fb.draw_rounded_rect_outline(
                sx,
                sw_y,
                sw_w,
                sw_h,
                7,
                if active { accent } else if hov { fg } else { tbdr },
            );
            if active && sw_w > 4 && sw_h > 4 {
                fb.draw_rounded_rect_outline(sx + 1, sw_y + 1, sw_w - 2, sw_h - 2, 6, accent);
            }
            draw_ttf_centered(fb, sx, sw_y, sw_w, sw_h, theme.label(), 10, tfg);
            self.click_regions.push(ClickRegion {
                x: sx,
                y: sw_y,
                w: sw_w,
                h: sw_h,
                target,
            });
        }

        // Row 3: Font Size / Zoom Controls (A- | 100% | A+)
        let r3_y = pop_y + 78;
        let r3_h = 24usize;
        let pill_bg = if is_light {
            Color::rgb(234, 238, 246)
        } else {
            Color::rgb(48, 52, 64)
        };
        let pill_hov = if is_light {
            Color::rgb(220, 226, 238)
        } else {
            Color::rgb(64, 70, 84)
        };
        let btn_w = (pop_w.saturating_sub(28)) / 3;
        let am_x = pop_x + 10;
        let zp_x = am_x + btn_w + 4;
        let ap_x = zp_x + btn_w + 4;

        let am_hov = self.hover_target == Some(ClickTarget::ZoomOut);
        fb.fill_rounded_rect(am_x, r3_y, btn_w, r3_h, 7, if am_hov { pill_hov } else { pill_bg });
        draw_ttf_centered(fb, am_x, r3_y, btn_w, r3_h, "A-", 12, fg);
        self.click_regions.push(ClickRegion {
            x: am_x,
            y: r3_y,
            w: btn_w,
            h: r3_h,
            target: ClickTarget::ZoomOut,
        });

        let z_lbl = format!("{}%", self.active_zoom());
        let zp_hov = self.hover_target == Some(ClickTarget::ZoomReset);
        fb.fill_rounded_rect(zp_x, r3_y, btn_w, r3_h, 7, if zp_hov { pill_hov } else { pill_bg });
        draw_ttf_centered(fb, zp_x, r3_y, btn_w, r3_h, &z_lbl, 11, muted);
        self.click_regions.push(ClickRegion {
            x: zp_x,
            y: r3_y,
            w: btn_w,
            h: r3_h,
            target: ClickTarget::ZoomReset,
        });

        let ap_hov = self.hover_target == Some(ClickTarget::ZoomIn);
        fb.fill_rounded_rect(ap_x, r3_y, btn_w, r3_h, 7, if ap_hov { pill_hov } else { pill_bg });
        draw_ttf_centered(fb, ap_x, r3_y, btn_w, r3_h, "A+", 12, fg);
        self.click_regions.push(ClickRegion {
            x: ap_x,
            y: r3_y,
            w: btn_w,
            h: r3_h,
            target: ClickTarget::ZoomIn,
        });
    }

    #[allow(clippy::too_many_arguments)]
    fn render_linux_chrome_viewport(
        &mut self,
        fb: &mut Framebuffer,
        vp_x: usize,
        vp_y: usize,
        vp_w: usize,
        vp_h: usize,
        is_light: bool,
        text_primary: Color,
        text_muted: Color,
        hairline: Color,
    ) {
        let snap = crate::arch::chrome_microvm::status_snapshot();
        self.last_linux_frame_seq = snap.frame_seq;
        let strip_h = 28usize.min(vp_h);
        let strip_bg = if is_light {
            Color::rgb(236, 242, 248)
        } else {
            Color::rgb(20, 26, 38)
        };
        fb.fill_rect(vp_x, vp_y, vp_w, strip_h, strip_bg);
        fb.draw_hline(vp_x, vp_y + strip_h.saturating_sub(1), vp_w, hairline);

        let backend_lbl = match snap.caps.backend {
            crate::arch::vmx_hw::HwVirtBackend::IntelVmx if snap.caps.intel_ept_usable => "Intel VT-x EPT",
            crate::arch::vmx_hw::HwVirtBackend::IntelVmx => "Intel VT-x (no EPT)",
            crate::arch::vmx_hw::HwVirtBackend::AmdSvm if snap.caps.amd_npt_usable => "AMD-V SVM NPT",
            crate::arch::vmx_hw::HwVirtBackend::AmdSvm => "AMD-V SVM (no NPT)",
            crate::arch::vmx_hw::HwVirtBackend::None => "VT-x Disabled",
        };
        let disk_lbl = if snap.assets.is_ready() {
            i18n::tr("Disk: Ready", "磁盘: 就绪")
        } else {
            i18n::tr("Disk: Missing (/disk/linux/)", "磁盘: 未安装 (/disk/linux/)")
        };
        let status_txt = format!("{} | {}", backend_lbl, disk_lbl);
        let btn_w = 104usize;
        let btn_x = vp_x + vp_w.saturating_sub(btn_w + 8);
        let btn_y = vp_y + 4;
        let (btn_label, btn_bg, btn_target) = if snap.session_running {
            (
                i18n::tr("Stop MicroVM", "停止 MicroVM"),
                Color::rgb(239, 68, 68),
                ClickTarget::StopLinuxMicroVm,
            )
        } else if snap.assets.has_kernel() {
            (
                i18n::tr("Start MicroVM", "启动 MicroVM"),
                Color::rgb(16, 185, 129),
                ClickTarget::StartLinuxMicroVm,
            )
        } else {
            (
                i18n::tr("Demo Frame", "运行硬件演示"),
                Color::rgb(16, 185, 129),
                ClickTarget::StartLinuxMicroVm,
            )
        };

        // Compact clickable RAM selector + WMIN v2 / zero-copy / NAT telemetry pills aligned left of action button.
        let mut right_edge = btn_x.saturating_sub(6);
        let min_status_room = vp_x + 110;

        let ram_pref = crate::prefs::get().microvm_ram_mib;
        let ram_lbl = format!("{}M", ram_pref);
        let ram_bg = if is_light {
            Color::rgb(254, 243, 199)
        } else {
            Color::rgb(120, 53, 15)
        };
        let ram_fg = if is_light {
            Color::rgb(146, 64, 14)
        } else {
            Color::rgb(253, 230, 138)
        };
        let ram_pw = ttf::text_width_px(&ram_lbl, 11) + 12;
        if right_edge >= min_status_room + ram_pw + 6 {
            let px = right_edge - ram_pw;
            fb.fill_rounded_rect(px, btn_y + 1, ram_pw, 18, 6, ram_bg);
            draw_ttf_centered(fb, px, btn_y + 1, ram_pw, 18, &ram_lbl, 11, ram_fg);
            self.click_regions.push(ClickRegion {
                x: px,
                y: btn_y + 1,
                w: ram_pw,
                h: 18,
                target: ClickTarget::CycleMicroVmRam,
            });
            right_edge = px.saturating_sub(5);
        }

        let seq_lbl = format!("Seq#{}", snap.frame_seq);
        let pills: [(&str, Color, Color); 3] = [
            (
                seq_lbl.as_str(),
                if is_light { Color::rgb(219, 234, 254) } else { Color::rgb(30, 58, 138) },
                if is_light { Color::rgb(29, 78, 216) } else { Color::rgb(147, 197, 253) },
            ),
            (
                "IME+Clip",
                if is_light { Color::rgb(237, 233, 254) } else { Color::rgb(76, 29, 149) },
                if is_light { Color::rgb(109, 40, 217) } else { Color::rgb(196, 181, 253) },
            ),
            (
                "ZC-SHM",
                if snap.shm_zc_ok {
                    if is_light { Color::rgb(209, 250, 229) } else { Color::rgb(6, 78, 59) }
                } else if is_light {
                    Color::rgb(226, 232, 240)
                } else {
                    Color::rgb(51, 65, 85)
                },
                if snap.shm_zc_ok {
                    if is_light { Color::rgb(4, 120, 87) } else { Color::rgb(110, 231, 183) }
                } else if is_light {
                    Color::rgb(71, 85, 105)
                } else {
                    Color::rgb(203, 213, 225)
                },
            ),
        ];
        for (lbl, pbg, pfg) in pills {
            let pw = ttf::text_width_px(lbl, 11) + 12;
            if right_edge < min_status_room + pw + 6 {
                break;
            }
            let px = right_edge - pw;
            fb.fill_rounded_rect(px, btn_y + 1, pw, 18, 6, pbg);
            draw_ttf_centered(fb, px, btn_y + 1, pw, 18, lbl, 11, pfg);
            right_edge = px.saturating_sub(5);
        }

        // Compact live NAT status pill (shows guest IP when running, plus TX/RX counters when active or space permits).
        let (nat_full, nat_short, nat_bg, nat_fg) = if snap.session_running {
            let full = format!(
                "NAT 10.0.20.2 TX:{}/RX:{}",
                snap.nat_tx_frames, snap.nat_rx_frames
            );
            let bg = if is_light {
                Color::rgb(207, 250, 254)
            } else {
                Color::rgb(22, 78, 99)
            };
            let fg = if is_light {
                Color::rgb(14, 116, 144)
            } else {
                Color::rgb(103, 232, 249)
            };
            (full, String::from("NAT 10.0.20.2"), bg, fg)
        } else {
            let full = if snap.nat_tx_frames > 0 || snap.nat_rx_frames > 0 {
                format!("NAT TX:{}/RX:{}", snap.nat_tx_frames, snap.nat_rx_frames)
            } else {
                String::from("NAT idle")
            };
            let bg = if is_light {
                Color::rgb(226, 232, 240)
            } else {
                Color::rgb(51, 65, 85)
            };
            let fg = if is_light {
                Color::rgb(71, 85, 105)
            } else {
                Color::rgb(203, 213, 225)
            };
            (full, String::from("NAT idle"), bg, fg)
        };
        let nat_full_pw = ttf::text_width_px(&nat_full, 11) + 12;
        let nat_short_pw = ttf::text_width_px(&nat_short, 11) + 12;
        if right_edge >= min_status_room + nat_full_pw + 6 {
            let px = right_edge - nat_full_pw;
            fb.fill_rounded_rect(px, btn_y + 1, nat_full_pw, 18, 6, nat_bg);
            draw_ttf_centered(fb, px, btn_y + 1, nat_full_pw, 18, &nat_full, 11, nat_fg);
            right_edge = px.saturating_sub(5);
        } else if right_edge >= min_status_room + nat_short_pw + 6 {
            let px = right_edge - nat_short_pw;
            fb.fill_rounded_rect(px, btn_y + 1, nat_short_pw, 18, 6, nat_bg);
            draw_ttf_centered(fb, px, btn_y + 1, nat_short_pw, 18, &nat_short, 11, nat_fg);
            right_edge = px.saturating_sub(5);
        }

        let max_status_w = right_edge.saturating_sub(vp_x + 16);
        if max_status_w > 24 {
            draw_ttf_vcenter(fb, vp_x + 10, vp_y, strip_h, max_status_w, &status_txt, 11, text_primary);
        }
        fb.fill_rounded_rect(btn_x, btn_y, btn_w, 20, 6, btn_bg);
        draw_ttf_centered(fb, btn_x, btn_y, btn_w, 20, btn_label, 11, color::WHITE);
        self.click_regions.push(ClickRegion {
            x: btn_x,
            y: btn_y,
            w: btn_w,
            h: 20,
            target: btn_target,
        });

        let body_y = vp_y + strip_h;
        let body_h = vp_h.saturating_sub(strip_h);
        if body_h < 24 {
            return;
        }
        let footer_h = if !snap.assets.is_ready() && body_h >= 84 { 34 } else { 0 };
        let frame_h = body_h.saturating_sub(footer_h);
        if snap.frame_seq > 0 {
            let _ = crate::arch::chrome_microvm::blit_surface(fb, vp_x, body_y, vp_w, frame_h);
        } else if !snap.recent_console.is_empty() {
            fb.fill_rect(vp_x, body_y, vp_w, frame_h, Color::rgb(12, 16, 23));
            let pad = 10usize;
            let header_line = format!(
                "[microvm] Live Linux Console ({}{})",
                snap.last_backend.as_str(),
                if snap.shm_zc_ok { " ZC-SHM" } else { "" }
            );
            fb.draw_str_clipped(
                vp_x + pad,
                body_y + 8,
                vp_w.saturating_sub(pad * 2),
                &header_line,
                Color::rgb(110, 231, 183),
                None,
            );
            let line_h = 12usize;
            let top_y = body_y + 26;
            let max_rows = frame_h.saturating_sub(34) / line_h;
            let start = snap.recent_console.len().saturating_sub(max_rows);
            for (row, line) in snap.recent_console[start..].iter().enumerate() {
                fb.draw_str_clipped(
                    vp_x + pad,
                    top_y + row * line_h,
                    vp_w.saturating_sub(pad * 2),
                    line,
                    Color::rgb(226, 232, 240),
                    None,
                );
            }
        } else {
            let card_w = vp_w.saturating_sub(40).min(560);
            let card_x = vp_x + (vp_w.saturating_sub(card_w)) / 2;
            let card_y = body_y + 20;
            let card_h = frame_h.saturating_sub(40).min(180);
            let card_bg = if is_light { Color::rgb(245, 247, 250) } else { Color::rgb(26, 32, 44) };
            fb.fill_rounded_rect(card_x, card_y, card_w, card_h, 10, card_bg);
            fb.draw_rounded_rect_outline(card_x, card_y, card_w, card_h, 10, hairline);
            ttf::draw_str(
                fb,
                card_x + 16,
                card_y + 16,
                i18n::tr("Linux Chrome MicroVM (Hardware VT-x / AMD-V)", "Linux Chrome MicroVM（硬件 VT-x / AMD-V）"),
                14,
                text_primary,
                card_w.saturating_sub(32),
            );
            ttf::draw_str(
                fb,
                card_x + 16,
                card_y + 42,
                i18n::tr("1. Enable VT-x/EPT or AMD-V/SVM in VMware or PC BIOS.", "1. 在 VMware 或实体机 BIOS 中开启 VT-x/EPT 或 AMD-V/SVM。"),
                12,
                text_muted,
                card_w.saturating_sub(32),
            );
            ttf::draw_str(
                fb,
                card_x + 16,
                card_y + 64,
                i18n::tr("2. Build disk with tools/wmos_build_linux_chrome_disk.sh", "2. 运行 tools/wmos_build_linux_chrome_disk.sh 构建离线镜像"),
                12,
                text_muted,
                card_w.saturating_sub(32),
            );
            ttf::draw_str(
                fb,
                card_x + 16,
                card_y + 86,
                i18n::tr("3. Copy vmlinuz + initramfs.cpio.gz + chrome-rootfs.ext4 to /disk/linux/", "3. 将 vmlinuz + initramfs.cpio.gz + chrome-rootfs.ext4 放入 /disk/linux/"),
                12,
                text_muted,
                card_w.saturating_sub(32),
            );
        }
        if footer_h > 0 {
            let fy = vp_y + vp_h.saturating_sub(footer_h);
            fb.fill_rect(vp_x, fy, vp_w, footer_h, strip_bg);
            fb.draw_hline(vp_x, fy, vp_w, hairline);
            let hint = i18n::tr(
                "Offline Setup: Enable VT-x/SVM, run tools/wmos_build_linux_chrome_disk.sh, copy to /disk/linux/ (or /usb/linux/).",
                "离线部署: 开启 VT-x/SVM，运行 tools/wmos_build_linux_chrome_disk.sh 并放入 /disk/linux/（或 /usb/linux/）。",
            );
            draw_ttf_vcenter(fb, vp_x + 10, fy, footer_h, vp_w.saturating_sub(20), hint, 11, text_muted);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn render_newtab(
        &mut self,
        fb: &mut Framebuffer,
        vp_x: usize,
        vp_y: usize,
        vp_w: usize,
        vp_h: usize,
        is_light: bool,
        pal: ThemePalette,
        text_primary: Color,
        text_muted: Color,
        hairline: Color,
    ) -> usize {
        let scroll_y = self.tabs.get(self.active_tab).map_or(0, |t| t.scroll_y);
        let clip_top = vp_y;
        let clip_bot = vp_y + vp_h;
        let mut cursor_y = 24usize;

        // Crisp 26px TrueType Hero wordmark ("WMOS Chrome") instead of blocky 2x bitmap scaling
        let wordmark: [(char, Color); 11] = [
            ('W', pal.accent),
            ('M', Color::rgb(234, 67, 53)),
            ('O', Color::rgb(245, 166, 12)),
            ('S', Color::rgb(52, 168, 83)),
            (' ', text_primary),
            ('C', pal.accent),
            ('h', Color::rgb(234, 67, 53)),
            ('r', Color::rgb(245, 166, 12)),
            ('o', pal.accent),
            ('m', Color::rgb(52, 168, 83)),
            ('e', Color::rgb(234, 67, 53)),
        ];
        let logo_w = ttf::text_width_px("WMOS Chrome", 26);
        let logo_x = vp_x + vp_w.saturating_sub(logo_w) / 2;
        if let Some(sy) = content_to_screen(vp_y, cursor_y, scroll_y, 28, clip_top, clip_bot) {
            let mut lx = logo_x;
            for &(ch, col) in &wordmark {
                let mut buf = [0u8; 4];
                let s = ch.encode_utf8(&mut buf);
                if ch == ' ' {
                    lx += ttf::text_width_px(" ", 26);
                } else {
                    let adv = ttf::draw_str(fb, lx, sy, s, 26, col, vp_w);
                    lx += adv.max(1);
                }
            }
        }
        cursor_y += 34;

        // Subtitle (13px TrueType)
        let subtitle = i18n::tr(
            "Native macOS-Style Web & 4K Photo Browser",
            "原生 macOS 风格网页与 4K 高清相片浏览器",
        );
        if let Some(sy) = content_to_screen(vp_y, cursor_y, scroll_y, 16, clip_top, clip_bot) {
            draw_ttf_centered(fb, vp_x + 12, sy, vp_w.saturating_sub(24), 16, subtitle, 13, text_muted);
        }
        cursor_y += 24;

        // Search / URL hint pill (click to focus omnibox)
        let search_w = vp_w.saturating_sub(64).clamp(180, 400);
        let search_x = vp_x + vp_w.saturating_sub(search_w) / 2;
        let search_h = 30usize;
        if let Some(sy) = content_to_screen(vp_y, cursor_y, scroll_y, search_h, clip_top, clip_bot) {
            let pill_hov = self.hover_target == Some(ClickTarget::FocusOmnibox);
            let pill_bg = if is_light {
                Color::rgb(255, 255, 255)
            } else {
                pal.surface_alt
            };
            fb.draw_soft_shadow(
                search_x,
                sy,
                search_w,
                search_h,
                15,
                7,
                2,
                if is_light { 34 } else { 78 },
            );
            fb.fill_rounded_rect(search_x, sy, search_w, search_h, 15, pill_bg);
            fb.draw_rounded_rect_outline(
                search_x,
                sy,
                search_w,
                search_h,
                15,
                if pill_hov { pal.accent } else { hairline },
            );
            let hint = i18n::tr(
                "Type URL, domain (baidu.com), or search terms + Enter...",
                "键入网址、域名 (如 baidu.com) 或搜索词并回车...",
            );
            draw_ttf_vcenter(
                fb,
                search_x + 16,
                sy,
                search_h,
                search_w.saturating_sub(32),
                hint,
                12,
                text_muted,
            );
            self.click_regions.push(ClickRegion {
                x: search_x,
                y: sy,
                w: search_w,
                h: search_h,
                target: ClickTarget::FocusOmnibox,
            });
        }
        cursor_y += 44;

        // 2x2 Quick Shortcut Tiles with soft elevation & hover states
        let tiles: [(&str, &str, &str, Color); 4] = [
            (
                "Test Web",
                "测试网页 (HTTP)",
                "http://10.0.2.2:18080/welcome.html",
                pal.accent,
            ),
            (
                "4K Photo",
                "4K 高清相片预览",
                "file:///home/wmos/Pictures/sequoia_4k.jpg",
                Color::rgb(52, 168, 83),
            ),
            (
                "CN Guide",
                "中文使用指南",
                "file:///home/wmos/Documents/cn_guide.txt",
                Color::rgb(245, 166, 12),
            ),
            (
                "Version & Compat",
                "版本与跨平台兼容",
                "chrome://version",
                Color::rgb(234, 67, 53),
            ),
        ];

        let grid_w = vp_w.saturating_sub(48).clamp(200, 456);
        let grid_x = vp_x + vp_w.saturating_sub(grid_w) / 2;
        let gap = 14usize;
        let card_w = (grid_w.saturating_sub(gap)) / 2;
        let card_h = 56usize;

        for (i, &(en, zh, url, accent)) in tiles.iter().enumerate() {
            let col = i % 2;
            let row = i / 2;
            let cx = grid_x + col * (card_w + gap);
            let cy_content = cursor_y + row * (card_h + gap);
            let target = ClickTarget::Navigate(String::from(url));
            let is_hov = self.hover_target == Some(target.clone());
            let card_bg = if is_hov {
                if is_light {
                    Color::rgb(244, 248, 255)
                } else {
                    pal.surface_alt.lighten(16)
                }
            } else if is_light {
                Color::rgb(255, 255, 255)
            } else {
                pal.surface_alt
            };
            if let Some(sy) = content_to_screen(vp_y, cy_content, scroll_y, card_h, clip_top, clip_bot)
            {
                fb.draw_soft_shadow(
                    cx,
                    sy,
                    card_w,
                    card_h,
                    10,
                    if is_hov { 10 } else { 7 },
                    if is_hov { 3 } else { 2 },
                    if is_light { 36 } else { 86 },
                );
                fb.fill_rounded_rect(cx, sy, card_w, card_h, 10, card_bg);
                fb.draw_rounded_rect_outline(
                    cx,
                    sy,
                    card_w,
                    card_h,
                    10,
                    if is_hov { accent } else { hairline },
                );
                fb.fill_rounded_rect(cx + 10, sy + 11, 5, card_h - 22, 3, accent);
                let title = i18n::tr(en, zh);
                ttf::draw_str(
                    fb,
                    cx + 23,
                    sy + 11,
                    title,
                    13,
                    text_primary,
                    card_w.saturating_sub(32),
                );
                ttf::draw_str(
                    fb,
                    cx + 23,
                    sy + 32,
                    url,
                    11,
                    text_muted,
                    card_w.saturating_sub(32),
                );
                self.click_regions.push(ClickRegion {
                    x: cx,
                    y: sy,
                    w: card_w,
                    h: card_h,
                    target,
                });
            }
        }
        cursor_y += 2 * (card_h + gap) + 10;

        // Footer status & proxy info (11px TrueType)
        let footer = format!(
            "WMOS Chrome v14.0  |  {}x{} ({})  |  Proxy: {}",
            self.last_screen_w,
            self.last_screen_h,
            self.last_res_tier,
            self.proxy_str()
        );
        if let Some(sy) = content_to_screen(vp_y, cursor_y, scroll_y, 14, clip_top, clip_bot) {
            draw_ttf_centered(fb, vp_x + 12, sy, vp_w.saturating_sub(24), 14, &footer, 11, text_muted);
        }
        let total_h = cursor_y + 24;
        if total_h > vp_h && vp_h > 20 {
            let sb_x = vp_x + vp_w.saturating_sub(9);
            let sb_h = vp_h.saturating_sub(8);
            self.scrollbar_rect = Some((sb_x.saturating_sub(2), vp_y + 4, 11, sb_h));
            fb.draw_apple_scrollbar(
                sb_x,
                vp_y + 4,
                sb_h,
                scroll_y,
                vp_h,
                total_h,
                self.hover_scrollbar,
                !is_light,
            );
        }
        total_h
    }

    #[allow(clippy::too_many_arguments)]
    fn render_blocks(
        &mut self,
        fb: &mut Framebuffer,
        vp_x: usize,
        vp_y: usize,
        vp_w: usize,
        vp_h: usize,
        is_light: bool,
        pal: ThemePalette,
        text_primary: Color,
        text_muted: Color,
        link_col: Color,
        hairline: Color,
    ) {
        let blocks_len = self.tabs[self.active_tab].blocks.len();
        let zoom_pct = self.tabs[self.active_tab].zoom_pct.clamp(ZOOM_MIN, ZOOM_MAX);
        let reader_mode = self.reader_mode;
        let find_cs = self.find_case_sensitive;
        let (content_x, content_w) = if reader_mode {
            let max_col = vp_w.saturating_sub(28);
            let reader_pad = (vp_w / 8).clamp(24, 72);
            let cw_col = vp_w
                .saturating_sub(reader_pad * 2 + 8)
                .min(640)
                .max(max_col.min(180));
            (vp_x + vp_w.saturating_sub(cw_col) / 2, cw_col)
        } else {
            let pad_x = 14usize;
            (vp_x + pad_x, vp_w.saturating_sub(pad_x * 2 + 8))
        };
        let find_active = self.find_open && !self.find_query.is_empty();
        let find_q = if find_active {
            self.find_query.clone()
        } else {
            String::new()
        };
        let find_target_idx = self.find_current;

        if self.pending_find_scroll && find_active {
            let scroll_target = compute_find_match_scroll_y(
                &self.tabs[self.active_tab].blocks,
                content_w,
                reader_mode,
                zoom_pct,
                find_cs,
                &find_q,
                find_target_idx,
            );
            if let Some(match_cy) = scroll_target {
                let desired = match_cy.saturating_sub(vp_h / 3);
                if let Some(tab) = self.tabs.get_mut(self.active_tab) {
                    tab.scroll_y = desired;
                }
            }
            self.pending_find_scroll = false;
        }

        let Some(tab_scroll) = self.tabs.get(self.active_tab).map(|t| t.scroll_y) else {
            return;
        };
        let clip_top = vp_y;
        let clip_bot = vp_y + vp_h;
        let mut cy = 12usize;
        let mut match_cursor = 0usize;

        if reader_mode {
            let r_title = format!(
                "{}  |  {}  ({}%)",
                i18n::tr("Reader Mode", "阅读模式"),
                self.tabs[self.active_tab].title,
                zoom_pct
            );
            if let Some(sy) = content_to_screen(vp_y, cy, tab_scroll, 16, clip_top, clip_bot) {
                ttf::draw_str(fb, content_x, sy, &r_title, 12, text_muted, content_w);
                fb.draw_hline(content_x, sy + 16, content_w, hairline);
            }
            cy += 26;
        }

        let p_px = scale_u16(13, zoom_pct);
        let code_px = scale_u16(12, zoom_pct);
        let card_title_px = scale_u16(14, zoom_pct);
        let p_step = scale_px(if reader_mode { 22 } else { 19 }, zoom_pct);
        let p_gap = scale_px(if reader_mode { 11 } else { 6 }, zoom_pct);
        let h1_step = scale_px(if reader_mode { 28 } else { 26 }, zoom_pct);
        let h2_step = scale_px(if reader_mode { 24 } else { 22 }, zoom_pct);
        let h3_step = scale_px(if reader_mode { 21 } else { 19 }, zoom_pct);
        let link_step = scale_px(if reader_mode { 22 } else { 20 }, zoom_pct);
        let code_step = scale_px(16, zoom_pct);
        let card_step = scale_px(18, zoom_pct);

        for idx in 0..blocks_len {
            let block = self.tabs[self.active_tab].blocks[idx].clone();
            if reader_mode && block_hidden_in_reader(&block) {
                continue;
            }
            match block {
                PageBlock::Heading(level, text) => {
                    let (px_sz, step) = match level {
                        1 => (scale_u16(20, zoom_pct), h1_step),
                        2 => (scale_u16(16, zoom_pct), h2_step),
                        _ => (scale_u16(14, zoom_pct), h3_step),
                    };
                    let lines = wrap_text_px(&text, content_w, px_sz);
                    let fg = match level {
                        1 => pal.accent,
                        _ => text_primary,
                    };
                    for line in &lines {
                        if let Some(sy) =
                            content_to_screen(vp_y, cy, tab_scroll, px_sz as usize + 2, clip_top, clip_bot)
                        {
                            draw_line_with_find_highlights(
                                fb,
                                content_x,
                                sy,
                                content_w,
                                line,
                                px_sz,
                                fg,
                                level <= 2,
                                &find_q,
                                find_cs,
                                find_target_idx,
                                &mut match_cursor,
                            );
                        } else if !find_q.is_empty() {
                            match_cursor += count_occurrences_opt(line, &find_q, find_cs);
                        }
                        cy += step;
                    }
                    if level == 1 {
                        if let Some(sy) =
                            content_to_screen(vp_y, cy, tab_scroll, 2, clip_top, clip_bot)
                        {
                            fb.draw_hline(content_x, sy, content_w, hairline);
                        }
                        cy += 9;
                    } else {
                        cy += 5;
                    }
                }
                PageBlock::Paragraph(text) => {
                    let lines = wrap_text_px(&text, content_w, p_px);
                    for line in &lines {
                        if let Some(sy) =
                            content_to_screen(vp_y, cy, tab_scroll, p_px as usize + 3, clip_top, clip_bot)
                        {
                            draw_line_with_find_highlights(
                                fb,
                                content_x,
                                sy,
                                content_w,
                                line,
                                p_px,
                                text_primary,
                                false,
                                &find_q,
                                find_cs,
                                find_target_idx,
                                &mut match_cursor,
                            );
                        } else if !find_q.is_empty() {
                            match_cursor += count_occurrences_opt(line, &find_q, find_cs);
                        }
                        cy += p_step;
                    }
                    cy += p_gap;
                }
                PageBlock::Link { text, href } => {
                    if let Some(rm_url) = href.strip_prefix("bookmark-rm:") {
                        let bw = (ttf::text_width_px(&text, 12) + 18).clamp(60, content_w);
                        let bh = 22usize;
                        let target = ClickTarget::RemoveBookmark(String::from(rm_url));
                        let hov = self.hover_target == Some(target.clone());
                        let bg = if is_light {
                            if hov { Color::rgb(254, 202, 202) } else { Color::rgb(254, 226, 226) }
                        } else if hov {
                            Color::rgb(104, 42, 42)
                        } else {
                            Color::rgb(82, 34, 34)
                        };
                        let fg = if is_light {
                            Color::rgb(185, 28, 28)
                        } else {
                            Color::rgb(252, 165, 165)
                        };
                        if let Some(sy) =
                            content_to_screen(vp_y, cy, tab_scroll, bh, clip_top, clip_bot)
                        {
                            fb.fill_rounded_rect(content_x, sy, bw, bh, 7, bg);
                            draw_line_with_find_highlights(
                                fb,
                                content_x + 9,
                                sy + 5,
                                bw.saturating_sub(14),
                                &text,
                                12,
                                fg,
                                false,
                                &find_q,
                                find_cs,
                                find_target_idx,
                                &mut match_cursor,
                            );
                            self.click_regions.push(ClickRegion {
                                x: content_x,
                                y: sy,
                                w: bw,
                                h: bh,
                                target,
                            });
                        } else if !find_q.is_empty() {
                            match_cursor += count_occurrences_opt(&text, &find_q, find_cs);
                        }
                        cy += bh + 6;
                    } else {
                        let click_target = if let Some(path) = href.strip_prefix("openfile:") {
                            ClickTarget::OpenFile(String::from(path))
                        } else {
                            ClickTarget::Navigate(href.clone())
                        };
                        let is_hov = self.hover_target == Some(click_target.clone());
                        let lines = wrap_text_px(&text, content_w, p_px);
                        for line in &lines {
                            let lw = ttf::text_width_px(line, p_px).min(content_w);
                            if let Some(sy) =
                                content_to_screen(vp_y, cy, tab_scroll, p_px as usize + 5, clip_top, clip_bot)
                            {
                                draw_line_with_find_highlights(
                                    fb,
                                    content_x,
                                    sy,
                                    content_w,
                                    line,
                                    p_px,
                                    if is_hov { link_col.lighten(24) } else { link_col },
                                    false,
                                    &find_q,
                                    find_cs,
                                    find_target_idx,
                                    &mut match_cursor,
                                );
                                fb.fill_rect_alpha(
                                    content_x,
                                    sy + p_px as usize + 2,
                                    lw,
                                    1,
                                    link_col,
                                    if is_hov { 255 } else { 185 },
                                );
                                self.click_regions.push(ClickRegion {
                                    x: content_x,
                                    y: sy,
                                    w: lw.max(24),
                                    h: p_px as usize + 4,
                                    target: click_target.clone(),
                                });
                            } else if !find_q.is_empty() {
                                match_cursor += count_occurrences_opt(line, &find_q, find_cs);
                            }
                            cy += link_step;
                        }
                        cy += 4;
                    }
                }
                PageBlock::Code(text) => {
                    let code_w = content_w.saturating_sub(16);
                    let mut wrapped = Vec::new();
                    for raw_line in text.lines() {
                        let mut parts = wrap_text_px(raw_line, code_w, code_px);
                        if parts.is_empty() {
                            parts.push(String::new());
                        }
                        wrapped.extend(parts);
                    }
                    if wrapped.is_empty() {
                        wrapped.push(String::new());
                    }
                    let box_h = wrapped.len() * code_step + 14;
                    let code_bg = if is_light {
                        Color::rgb(242, 245, 250)
                    } else {
                        pal.term_bg
                    };
                    let code_fg = if is_light {
                        Color::rgb(18, 98, 66)
                    } else {
                        color::TERM_GREEN
                    };

                    draw_clipped_box(
                        fb,
                        content_x,
                        vp_y,
                        cy,
                        tab_scroll,
                        content_w,
                        box_h,
                        code_bg,
                        hairline,
                        clip_top,
                        clip_bot,
                    );

                    let mut ly = cy + 7;
                    for line in &wrapped {
                        if let Some(sy) =
                            content_to_screen(vp_y, ly, tab_scroll, code_px as usize + 2, clip_top, clip_bot)
                        {
                            draw_line_with_find_highlights(
                                fb,
                                content_x + 8,
                                sy,
                                code_w,
                                line,
                                code_px,
                                code_fg,
                                false,
                                &find_q,
                                find_cs,
                                find_target_idx,
                                &mut match_cursor,
                            );
                        } else if !find_q.is_empty() {
                            match_cursor += count_occurrences_opt(line, &find_q, find_cs);
                        }
                        ly += code_step;
                    }
                    cy += box_h + 8;
                }
                PageBlock::Rule => {
                    if let Some(sy) =
                        content_to_screen(vp_y, cy + 4, tab_scroll, 2, clip_top, clip_bot)
                    {
                        fb.draw_hline(content_x, sy, content_w, hairline);
                    }
                    cy += 12;
                }
                PageBlock::Image {
                    w,
                    h,
                    pixels,
                    source,
                } => {
                    let (disp_w, disp_h) = fit_aspect(w, h, content_w.min(420), MAX_PREVIEW_H);
                    let frame_h = disp_h + 6;
                    let frame_w = disp_w + 6;
                    let screen_top = (vp_y as isize) + (cy as isize) - (tab_scroll as isize);
                    let screen_bot = screen_top + (frame_h as isize);
                    if screen_bot > clip_top as isize && screen_top < clip_bot as isize {
                        let vis_top = screen_top.max(clip_top as isize) as usize;
                        let vis_bot = screen_bot.min(clip_bot as isize) as usize;
                        let frame_bg = if is_light {
                            Color::rgb(248, 250, 254)
                        } else {
                            Color::rgb(38, 41, 50)
                        };
                        if screen_top >= clip_top as isize && screen_bot <= clip_bot as isize {
                            fb.draw_soft_shadow(
                                content_x,
                                screen_top as usize,
                                frame_w,
                                frame_h,
                                8,
                                8,
                                3,
                                if is_light { 54 } else { 112 },
                            );
                            fb.fill_rounded_rect(
                                content_x,
                                screen_top as usize,
                                frame_w,
                                frame_h,
                                8,
                                frame_bg,
                            );
                            fb.draw_rounded_rect_outline(
                                content_x,
                                screen_top as usize,
                                frame_w,
                                frame_h,
                                8,
                                hairline,
                            );
                        } else if vis_bot > vis_top {
                            fb.fill_rect(content_x, vis_top, frame_w, vis_bot - vis_top, frame_bg);
                            fb.draw_vline(content_x, vis_top, vis_bot - vis_top, hairline);
                            fb.draw_vline(
                                content_x + frame_w.saturating_sub(1),
                                vis_top,
                                vis_bot - vis_top,
                                hairline,
                            );
                        }
                        blit_image_clipped(
                            fb,
                            content_x + 3,
                            screen_top + 3,
                            disp_w,
                            disp_h,
                            w,
                            h,
                            &pixels,
                            clip_top,
                            clip_bot,
                        );
                    }
                    cy += frame_h + 10;

                    // [Set as Wallpaper] / [设为桌面壁纸] action pill
                    let btn_label = i18n::tr("Set as Wallpaper", "设为桌面壁纸");
                    let btn_w = ttf::text_width_px(btn_label, 12) + 22;
                    let btn_h = 24usize;
                    if let Some(sy) =
                        content_to_screen(vp_y, cy, tab_scroll, btn_h, clip_top, clip_bot)
                    {
                        let target = ClickTarget::SetWallpaper(source.clone());
                        let hov = self.hover_target == Some(target.clone());
                        fb.fill_rounded_rect(
                            content_x,
                            sy,
                            btn_w,
                            btn_h,
                            12,
                            if hov { pal.accent.lighten(20) } else { pal.accent },
                        );
                        draw_ttf_centered(fb, content_x, sy, btn_w, btn_h, btn_label, 12, color::WHITE);
                        self.click_regions.push(ClickRegion {
                            x: content_x,
                            y: sy,
                            w: btn_w,
                            h: btn_h,
                            target,
                        });
                        let src_x = content_x + btn_w + 10;
                        let src_max = content_w.saturating_sub(btn_w + 12);
                        if src_max > 24 {
                            draw_ttf_vcenter(fb, src_x, sy, btn_h, src_max, &source, 11, text_muted);
                        }
                    }
                    cy += btn_h + 12;
                }
                PageBlock::InfoBanner {
                    title,
                    body,
                    action_url,
                } => {
                    let inner_w = content_w.saturating_sub(24);
                    let mut body_lines = Vec::new();
                    for raw_l in body.lines() {
                        body_lines.extend(wrap_text_px(raw_l, inner_w, p_px));
                    }
                    let has_action = action_url.is_some();
                    let title_step = scale_px(20, zoom_pct);
                    let box_h = 10 + title_step + body_lines.len() * card_step + if has_action { 32 } else { 10 };
                    let card_bg = if is_light {
                        Color::rgb(244, 247, 252)
                    } else {
                        pal.surface_alt
                    };
                    let accent = if title.contains("Encrypted") {
                        Color::rgb(34, 197, 94)
                    } else if title.contains("Error")
                        || title.contains("Failed")
                        || title.contains("失败")
                    {
                        Color::rgb(234, 67, 53)
                    } else {
                        pal.accent
                    };

                    draw_clipped_box(
                        fb,
                        content_x,
                        vp_y,
                        cy,
                        tab_scroll,
                        content_w,
                        box_h,
                        card_bg,
                        hairline,
                        clip_top,
                        clip_bot,
                    );
                    draw_clipped_bar(
                        fb,
                        content_x,
                        vp_y,
                        cy,
                        tab_scroll,
                        4,
                        box_h,
                        accent,
                        clip_top,
                        clip_bot,
                    );

                    let mut by = cy + 8;
                    if let Some(sy) =
                        content_to_screen(vp_y, by, tab_scroll, card_title_px as usize + 2, clip_top, clip_bot)
                    {
                        draw_line_with_find_highlights(
                            fb,
                            content_x + 12,
                            sy,
                            inner_w,
                            &title,
                            card_title_px,
                            accent,
                            true,
                            &find_q,
                            find_cs,
                            find_target_idx,
                            &mut match_cursor,
                        );
                    } else if !find_q.is_empty() {
                        match_cursor += count_occurrences_opt(&title, &find_q, find_cs);
                    }
                    by += title_step;
                    for line in &body_lines {
                        if let Some(sy) =
                            content_to_screen(vp_y, by, tab_scroll, p_px as usize + 3, clip_top, clip_bot)
                        {
                            draw_line_with_find_highlights(
                                fb,
                                content_x + 12,
                                sy,
                                inner_w,
                                line,
                                p_px,
                                text_primary,
                                false,
                                &find_q,
                                find_cs,
                                find_target_idx,
                                &mut match_cursor,
                            );
                        } else if !find_q.is_empty() {
                            match_cursor += count_occurrences_opt(line, &find_q, find_cs);
                        }
                        by += card_step;
                    }
                    if let Some(act_url) = action_url {
                        by += 4;
                        let (btn_txt, target) = if let Some(path) = act_url.strip_prefix("openfile:") {
                            (
                                i18n::tr("Open in TextEdit", "在文本编辑器中打开"),
                                ClickTarget::OpenFile(String::from(path)),
                            )
                        } else {
                            (
                                i18n::tr("Open Action Link", "点击打开链接"),
                                ClickTarget::Navigate(act_url),
                            )
                        };
                        let bw = ttf::text_width_px(btn_txt, 12) + 20;
                        if let Some(sy) =
                            content_to_screen(vp_y, by, tab_scroll, 22, clip_top, clip_bot)
                        {
                            let hov = self.hover_target == Some(target.clone());
                            fb.fill_rounded_rect(
                                content_x + 12,
                                sy,
                                bw,
                                22,
                                11,
                                if hov { accent.lighten(20) } else { accent },
                            );
                            draw_ttf_centered(fb, content_x + 12, sy, bw, 22, btn_txt, 12, color::WHITE);
                            self.click_regions.push(ClickRegion {
                                x: content_x + 12,
                                y: sy,
                                w: bw,
                                h: 22,
                                target,
                            });
                        }
                    }
                    cy += box_h + 10;
                }
                PageBlock::StyledCard {
                    title,
                    body,
                    bg,
                    fg,
                    accent,
                } => {
                    let inner_w = content_w.saturating_sub(24);
                    let mut body_lines = Vec::new();
                    for raw_l in body.lines() {
                        body_lines.extend(wrap_text_px(raw_l, inner_w, p_px));
                    }
                    let has_title = !title.is_empty();
                    let title_step = scale_px(20, zoom_pct);
                    let box_h = 12 + if has_title { title_step } else { 0 } + body_lines.len() * card_step + 8;
                    draw_clipped_box(
                        fb,
                        content_x,
                        vp_y,
                        cy,
                        tab_scroll,
                        content_w,
                        box_h,
                        bg,
                        accent,
                        clip_top,
                        clip_bot,
                    );
                    draw_clipped_bar(
                        fb,
                        content_x,
                        vp_y,
                        cy,
                        tab_scroll,
                        4,
                        box_h,
                        accent,
                        clip_top,
                        clip_bot,
                    );
                    let mut by = cy + 8;
                    if has_title {
                        if let Some(sy) =
                            content_to_screen(vp_y, by, tab_scroll, card_title_px as usize + 2, clip_top, clip_bot)
                        {
                            draw_line_with_find_highlights(
                                fb,
                                content_x + 12,
                                sy,
                                inner_w,
                                &title,
                                card_title_px,
                                accent,
                                false,
                                &find_q,
                                find_cs,
                                find_target_idx,
                                &mut match_cursor,
                            );
                        } else if !find_q.is_empty() {
                            match_cursor += count_occurrences_opt(&title, &find_q, find_cs);
                        }
                        by += title_step;
                    }
                    for line in &body_lines {
                        if let Some(sy) =
                            content_to_screen(vp_y, by, tab_scroll, p_px as usize + 3, clip_top, clip_bot)
                        {
                            draw_line_with_find_highlights(
                                fb,
                                content_x + 12,
                                sy,
                                inner_w,
                                line,
                                p_px,
                                fg,
                                false,
                                &find_q,
                                find_cs,
                                find_target_idx,
                                &mut match_cursor,
                            );
                        } else if !find_q.is_empty() {
                            match_cursor += count_occurrences_opt(line, &find_q, find_cs);
                        }
                        by += card_step;
                    }
                    cy += box_h + 8;
                }
                PageBlock::FormInput {
                    placeholder,
                    value,
                    is_password,
                    ..
                } => {
                    let box_w = content_w.min(340);
                    let box_h = 28usize;
                    let is_foc = self.focused_input_block == Some(idx);
                    let bg = if is_light {
                        color::WHITE
                    } else {
                        Color::rgb(24, 28, 38)
                    };
                    let border = if is_foc { pal.accent } else { hairline };
                    if let Some(sy) =
                        content_to_screen(vp_y, cy, tab_scroll, box_h, clip_top, clip_bot)
                    {
                        fb.fill_rounded_rect(content_x, sy, box_w, box_h, 7, bg);
                        fb.draw_rounded_rect_outline(content_x, sy, box_w, box_h, 7, border);
                        if value.is_empty() {
                            let ph = if placeholder.is_empty() {
                                i18n::tr("Type text...", "请输入内容...")
                            } else {
                                placeholder.as_str()
                            };
                            draw_ttf_vcenter(
                                fb,
                                content_x + 10,
                                sy,
                                box_h,
                                box_w.saturating_sub(20),
                                ph,
                                12,
                                text_muted,
                            );
                        } else {
                            let shown = if is_password {
                                "*".repeat(value.chars().count().min(32))
                            } else {
                                value.clone()
                            };
                            let adv = draw_ttf_vcenter(
                                fb,
                                content_x + 10,
                                sy,
                                box_h,
                                box_w.saturating_sub(20),
                                &shown,
                                12,
                                text_primary,
                            );
                            if is_foc {
                                let cx = content_x + 10 + adv.min(box_w.saturating_sub(22));
                                fb.fill_rect(cx, sy + 7, 2, 14, pal.accent);
                            }
                        }
                        self.click_regions.push(ClickRegion {
                            x: content_x,
                            y: sy,
                            w: box_w,
                            h: box_h,
                            target: ClickTarget::FocusInput(idx),
                        });
                    }
                    cy += box_h + 8;
                }
                PageBlock::ActionButton { label, bg, .. } => {
                    let bw = (ttf::text_width_px(&label, 12) + 26).clamp(78, content_w);
                    let bh = 28usize;
                    if let Some(sy) =
                        content_to_screen(vp_y, cy, tab_scroll, bh, clip_top, clip_bot)
                    {
                        let target = ClickTarget::ClickButton(idx);
                        let hov = self.hover_target == Some(target.clone());
                        fb.fill_rounded_rect(
                            content_x,
                            sy,
                            bw,
                            bh,
                            8,
                            if hov { bg.lighten(20) } else { bg },
                        );
                        draw_ttf_centered(fb, content_x, sy, bw, bh, &label, 12, color::WHITE);
                        self.click_regions.push(ClickRegion {
                            x: content_x,
                            y: sy,
                            w: bw,
                            h: bh,
                            target,
                        });
                    }
                    cy += bh + 10;
                }
            }
        }

        let total_h = cy + 12;
        if let Some(tab) = self.tabs.get_mut(self.active_tab) {
            tab.content_h = total_h;
            tab.viewport_h = vp_h;
            let max_scroll = total_h.saturating_sub(vp_h);
            if tab.scroll_y > max_scroll {
                tab.scroll_y = max_scroll;
            }
        }

        // Apple overlay pill scrollbar when content overflows viewport
        if total_h > vp_h && vp_h > 20 {
            let sb_x = vp_x + vp_w.saturating_sub(9);
            let sb_h = vp_h.saturating_sub(8);
            let cur_s = self.tabs[self.active_tab].scroll_y;
            self.scrollbar_rect = Some((sb_x.saturating_sub(2), vp_y + 4, 11, sb_h));
            fb.draw_apple_scrollbar(
                sb_x,
                vp_y + 4,
                sb_h,
                cur_s,
                vp_h,
                total_h,
                self.hover_scrollbar,
                !is_light,
            );
        }
    }
}

fn content_to_screen(
    vp_y: usize,
    content_y: usize,
    scroll_y: usize,
    elem_h: usize,
    clip_top: usize,
    clip_bot: usize,
) -> Option<usize> {
    let sy = (vp_y as isize) + (content_y as isize) - (scroll_y as isize);
    if sy >= clip_top as isize && sy + (elem_h as isize) <= clip_bot as isize {
        Some(sy as usize)
    } else {
        None
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_clipped_box(
    fb: &mut Framebuffer,
    x: usize,
    vp_y: usize,
    content_y: usize,
    scroll_y: usize,
    w: usize,
    h: usize,
    fill: Color,
    border: Color,
    clip_top: usize,
    clip_bot: usize,
) {
    let top = (vp_y as isize) + (content_y as isize) - (scroll_y as isize);
    let bot = top + (h as isize);
    if bot <= clip_top as isize || top >= clip_bot as isize {
        return;
    }
    if top >= clip_top as isize && bot <= clip_bot as isize {
        fb.fill_rounded_rect(x, top as usize, w, h, 6, fill);
        fb.draw_rounded_rect_outline(x, top as usize, w, h, 6, border);
    } else {
        let vy0 = top.max(clip_top as isize) as usize;
        let vy1 = bot.min(clip_bot as isize) as usize;
        if vy1 > vy0 {
            fb.fill_rect(x, vy0, w, vy1 - vy0, fill);
            fb.draw_vline(x, vy0, vy1 - vy0, border);
            fb.draw_vline(x + w.saturating_sub(1), vy0, vy1 - vy0, border);
            if top >= clip_top as isize {
                fb.draw_hline(x, vy0, w, border);
            }
            if bot <= clip_bot as isize {
                fb.draw_hline(x, vy1 - 1, w, border);
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_clipped_bar(
    fb: &mut Framebuffer,
    x: usize,
    vp_y: usize,
    content_y: usize,
    scroll_y: usize,
    w: usize,
    h: usize,
    col: Color,
    clip_top: usize,
    clip_bot: usize,
) {
    let top = (vp_y as isize) + (content_y as isize) - (scroll_y as isize);
    let bot = top + (h as isize);
    if bot <= clip_top as isize || top >= clip_bot as isize {
        return;
    }
    let vy0 = top.max(clip_top as isize) as usize;
    let vy1 = bot.min(clip_bot as isize) as usize;
    if vy1 > vy0 {
        fb.fill_rect(x, vy0, w, vy1 - vy0, col);
    }
}

#[allow(clippy::too_many_arguments)]
fn blit_image_clipped(
    fb: &mut Framebuffer,
    dx: usize,
    dy: isize,
    dw: usize,
    dh: usize,
    img_w: usize,
    img_h: usize,
    pixels: &[Color],
    clip_top: usize,
    clip_bot: usize,
) {
    if dw == 0 || dh == 0 || img_w == 0 || img_h == 0 || pixels.len() < img_w.saturating_mul(img_h) {
        return;
    }
    let y0 = dy.max(clip_top as isize);
    let y1 = (dy + dh as isize).min(clip_bot as isize);
    if y0 >= y1 {
        return;
    }
    let fb_w = fb.width();
    let x_end = dx.saturating_add(dw).min(fb_w);
    if dx >= x_end {
        return;
    }
    let draw_w = x_end - dx;
    for py_i in y0..y1 {
        let local_y = (py_i - dy) as usize;
        let sy = (((local_y as u64) * (img_h as u64)) / (dh as u64))
            .min((img_h - 1) as u64) as usize;
        let row_off = sy * img_w;
        let py = py_i as usize;
        for px_off in 0..draw_w {
            let sx = (((px_off as u64) * (img_w as u64)) / (dw as u64))
                .min((img_w - 1) as u64) as usize;
            fb.put_pixel(dx + px_off, py, pixels[row_off + sx]);
        }
    }
}

fn fit_aspect(src_w: usize, src_h: usize, max_w: usize, max_h: usize) -> (usize, usize) {
    if src_w == 0 || src_h == 0 || max_w == 0 || max_h == 0 {
        return (1, 1);
    }
    if src_w <= max_w && src_h <= max_h {
        return (src_w, src_h);
    }
    if (src_w as u64) * (max_h as u64) >= (max_w as u64) * (src_h as u64) {
        let w = max_w.max(1);
        let h = (((src_h as u64) * (w as u64)) / (src_w as u64)).max(1) as usize;
        (w, h.min(max_h))
    } else {
        let h = max_h.max(1);
        let w = (((src_w as u64) * (h as u64)) / (src_h as u64)).max(1) as usize;
        (w.min(max_w), h)
    }
}

fn downsample_image(
    src_w: usize,
    src_h: usize,
    src_pixels: &[Color],
    max_w: usize,
    max_h: usize,
) -> (usize, usize, Vec<Color>) {
    let (dst_w, dst_h) = fit_aspect(src_w, src_h, max_w, max_h);
    if dst_w == src_w && dst_h == src_h {
        return (dst_w, dst_h, src_pixels.to_vec());
    }
    let mut out = Vec::with_capacity(dst_w * dst_h);
    for dy in 0..dst_h {
        let sy = (((dy as u64) * (src_h as u64)) / (dst_h as u64))
            .min(src_h.saturating_sub(1) as u64) as usize;
        let row = sy * src_w;
        for dx in 0..dst_w {
            let sx = (((dx as u64) * (src_w as u64)) / (dst_w as u64))
                .min(src_w.saturating_sub(1) as u64) as usize;
            out.push(src_pixels[row + sx]);
        }
    }
    (dst_w, dst_h, out)
}

fn prev_char_boundary(s: &str, idx: usize) -> usize {
    let mut i = idx.min(s.len()).saturating_sub(1);
    while i > 0 && !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}

fn next_char_boundary(s: &str, idx: usize) -> usize {
    if idx >= s.len() {
        return s.len();
    }
    let mut i = idx + 1;
    while i < s.len() && !s.is_char_boundary(i) {
        i += 1;
    }
    i
}

#[inline]
fn draw_ttf_centered(
    fb: &mut Framebuffer,
    x: usize,
    y: usize,
    w: usize,
    h: usize,
    text: &str,
    px_size: u16,
    fg: Color,
) {
    let has_ttf = ttf::info().is_some() || ttf::has_cjk_ttf();
    let max_w = w.saturating_sub(2);
    let tw = ttf::text_width_px(text, px_size).min(max_w);
    let tx = x + w.saturating_sub(tw) / 2;
    let ty = y + if has_ttf {
        h.saturating_sub(px_size as usize) / 2
    } else {
        h.saturating_sub(8) / 2
    };
    ttf::draw_str(fb, tx, ty, text, px_size, fg, max_w);
}

#[inline]
fn draw_ttf_vcenter(
    fb: &mut Framebuffer,
    x: usize,
    y: usize,
    h: usize,
    max_w: usize,
    text: &str,
    px_size: u16,
    fg: Color,
) -> usize {
    let has_ttf = ttf::info().is_some() || ttf::has_cjk_ttf();
    let ty = y + if has_ttf {
        h.saturating_sub(px_size as usize) / 2
    } else {
        h.saturating_sub(8) / 2
    };
    ttf::draw_str(fb, x, ty, text, px_size, fg, max_w)
}

fn draw_padlock_glyph(fb: &mut Framebuffer, x: usize, y: usize, col: Color) {
    // Shackle arch
    fb.draw_line_aa((x + 1) as i64, (y + 3) as i64, (x + 1) as i64, (y + 1) as i64, 9, col, 240);
    fb.draw_line_aa((x + 1) as i64, (y + 1) as i64, (x + 4) as i64, (y + 1) as i64, 9, col, 240);
    fb.draw_line_aa((x + 4) as i64, (y + 1) as i64, (x + 4) as i64, (y + 3) as i64, 9, col, 240);
    // Lock body
    fb.fill_rounded_rect(x, y + 3, 6, 5, 1, col);
}

fn visible_omnibox_slice(s: &str, cursor: usize, max_w: usize, px_size: u16) -> (&str, usize) {
    let mut clamped_cursor = cursor.min(s.len());
    while clamped_cursor > 0 && !s.is_char_boundary(clamped_cursor) {
        clamped_cursor -= 1;
    }
    let prefix = &s[..clamped_cursor];
    let prefix_w = ttf::text_width_px(prefix, px_size);
    if prefix_w <= max_w.saturating_sub(4) {
        return (s, prefix_w);
    }
    // Shift start forward until cursor sits inside visible width
    let mut start = 0usize;
    let target_w = max_w.saturating_sub(8);
    while start < clamped_cursor && ttf::text_width_px(&s[start..clamped_cursor], px_size) > target_w {
        start = next_char_boundary(s, start);
    }
    (&s[start..], ttf::text_width_px(&s[start..clamped_cursor], px_size))
}

fn wrap_text_px(s: &str, max_w: usize, px_size: u16) -> Vec<String> {
    if max_w < 16 {
        return alloc::vec![String::from(s)];
    }
    let mut out = Vec::new();
    let mut line = String::new();
    let mut line_w = 0usize;
    let mut ch_buf = [0u8; 4];

    for ch in s.chars() {
        if ch == '\r' {
            continue;
        }
        if ch == '\n' {
            out.push(line);
            line = String::new();
            line_w = 0;
            continue;
        }
        let cw = ttf::text_width_px(ch.encode_utf8(&mut ch_buf), px_size);
        if line_w + cw > max_w && !line.is_empty() {
            // Try breaking cleanly at the last ASCII space for readable English wrapping
            if ch != ' ' && (ch as u32) <= 0x7E {
                if let Some(sp_idx) = line.rfind(' ') {
                    if sp_idx > 0 {
                        let tail = String::from(&line[sp_idx + 1..]);
                        line.truncate(sp_idx);
                        out.push(line);
                        line = tail;
                        line.push(ch);
                        line_w = ttf::text_width_px(&line, px_size);
                        continue;
                    }
                }
            }
            out.push(line);
            line = String::new();
            line_w = 0;
            if ch == ' ' {
                continue;
            }
        }
        line.push(ch);
        line_w += cw;
    }
    if !line.is_empty() || out.is_empty() {
        out.push(line);
    }
    out
}

fn nav_bar_layout(ox: usize, cw: usize) -> (usize, usize, usize, usize, usize) {
    let linux_w = 40usize;
    let reader_w = 28usize;
    let star_w = 24usize;
    let linux_x = ox + cw.saturating_sub(8 + linux_w);
    let reader_x = linux_x.saturating_sub(4 + reader_w);
    let star_x = reader_x.saturating_sub(4 + star_w);
    let omni_x = ox + 130;
    let omni_w = star_x.saturating_sub(omni_x + 6);
    (omni_x, omni_w, star_x, reader_x, linux_x)
}

fn draw_star_icon(fb: &mut Framebuffer, x: usize, y: usize, filled: bool, col: Color) {
    const FILLED_STAR: [&str; 11] = [
        ".....#.....",
        ".....#.....",
        "....###....",
        "....###....",
        "###########",
        ".#########.",
        "..#######..",
        "..#######..",
        ".####.####.",
        ".##.....##.",
        "#.........#",
    ];
    const OUTLINE_STAR: [&str; 11] = [
        ".....#.....",
        "....#.#....",
        "....#.#....",
        "...#...#...",
        "####...####",
        ".#.......#.",
        "..#.....#..",
        "..#..#..#..",
        ".#..#.#..#.",
        ".#.#...#.#.",
        "#.........#",
    ];
    let mask = if filled { &FILLED_STAR } else { &OUTLINE_STAR };
    for (ry, row) in mask.iter().enumerate() {
        for (rx, b) in row.bytes().enumerate() {
            if b == b'#' {
                fb.put_pixel(x + rx, y + ry, col);
            }
        }
    }
}

fn serialize_bookmarks(entries: &[BookmarkEntry]) -> String {
    let mut out = String::new();
    for entry in entries {
        let clean_title: String = entry
            .title
            .chars()
            .filter(|&c| c != '\r' && c != '\n')
            .map(|c| if c == '\t' { ' ' } else { c })
            .collect();
        let clean_url: String = entry
            .url
            .chars()
            .filter(|&c| c != '\r' && c != '\n' && c != '\t')
            .collect();
        let url_trim = clean_url.trim();
        if url_trim.is_empty() {
            continue;
        }
        let title_trim = clean_title.trim();
        let eff_title = if title_trim.is_empty() {
            url_trim
        } else {
            title_trim
        };
        out.push_str(eff_title);
        out.push('\t');
        out.push_str(url_trim);
        out.push('\n');
    }
    out
}

fn parse_bookmarks(text: &str) -> Vec<BookmarkEntry> {
    let mut entries: Vec<BookmarkEntry> = Vec::new();
    for line in text.lines() {
        let trimmed = line.trim_matches(|c| c == '\r' || c == '\n');
        if trimmed.is_empty() {
            continue;
        }
        let Some((raw_title, raw_url)) = trimmed.split_once('\t') else {
            continue;
        };
        let url = raw_url.trim();
        if url.is_empty() || entries.iter().any(|e| e.url == url) {
            continue;
        }
        let title = raw_title.trim();
        entries.push(BookmarkEntry {
            title: String::from(if title.is_empty() { url } else { title }),
            url: String::from(url),
        });
    }
    entries
}

fn load_user_bookmarks() -> Vec<BookmarkEntry> {
    match fs::read_to_string(USER_BOOKMARKS_PATH) {
        Some(text) => parse_bookmarks(&text),
        None => Vec::new(),
    }
}

fn save_user_bookmarks(entries: &[BookmarkEntry]) -> Result<(), &'static str> {
    let data = serialize_bookmarks(entries);
    fs::write(USER_BOOKMARKS_PATH, data.as_bytes()).map(|_| ())
}

fn is_valid_bare_host(host: &str) -> bool {
    if host.is_empty() || !host.is_ascii() {
        return false;
    }
    if host.starts_with('.') || host.ends_with('.') || host.contains("..") {
        return false;
    }
    for label in host.split('.') {
        if label.is_empty() || label.starts_with('-') || label.ends_with('-') {
            return false;
        }
        if !label
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        {
            return false;
        }
    }
    true
}

fn percent_encode_query(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for &b in s.as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{:02X}", b));
        }
    }
    out
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn percent_decode_query(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2])) {
                out.push((hi << 4) | lo);
                i += 3;
                continue;
            }
        } else if bytes[i] == b'+' {
            out.push(b' ');
            i += 1;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from(String::from_utf8_lossy(&out))
}

fn extract_query_param(query: &str, key: &str) -> Option<String> {
    for pair in query.split('&') {
        if pair.is_empty() {
            continue;
        }
        let (k, v) = match pair.split_once('=') {
            Some((k, v)) => (k, v),
            None => (pair, ""),
        };
        if k.eq_ignore_ascii_case(key) {
            return Some(percent_decode_query(v));
        }
    }
    None
}

fn normalize_omnibox_input(raw_input: &str) -> String {
    let trimmed = raw_input.trim();
    if trimmed.is_empty() {
        return String::from("chrome://newtab");
    }
    let low = trimmed.to_ascii_lowercase();
    if low.starts_with("chrome://")
        || low.starts_with("file://")
        || low.starts_with("http://")
        || low.starts_with("https://")
        || trimmed.starts_with('/')
    {
        return String::from(trimmed);
    }

    let has_ws = trimmed.chars().any(char::is_whitespace);
    if has_ws || !trimmed.is_ascii() {
        return format!("chrome://search?q={}", percent_encode_query(trimmed));
    }

    let (authority, path_part) = match trimmed.find(|c| c == '/' || c == '?' || c == '#') {
        Some(pos) => {
            let tail = &trimmed[pos..];
            if tail.starts_with('/') {
                (&trimmed[..pos], String::from(tail))
            } else {
                (&trimmed[..pos], format!("/{}", tail))
            }
        }
        None => (trimmed, String::from("/")),
    };

    let (host, has_port) = match authority.rsplit_once(':') {
        Some((h, p_str)) if !h.is_empty() && p_str.parse::<u16>().is_ok() => (h, true),
        Some(_) => {
            return format!("chrome://search?q={}", percent_encode_query(trimmed));
        }
        None => (authority, false),
    };

    if !is_valid_bare_host(host) {
        return format!("chrome://search?q={}", percent_encode_query(trimmed));
    }

    let is_local_or_ip = host.eq_ignore_ascii_case("localhost") || net::parse_ipv4(host).is_some();
    if is_local_or_ip || has_port {
        return format!("http://{}{}", authority, path_part);
    }

    if let Some((_, last_label)) = host.rsplit_once('.') {
        if last_label.len() >= 2 && last_label.bytes().all(|b| b.is_ascii_alphabetic()) {
            return format!("https://{}{}", authority, path_part);
        }
    }

    format!("chrome://search?q={}", percent_encode_query(trimmed))
}

fn contains_ci(haystack: &str, needle: &str) -> bool {
    if needle.is_empty() {
        return true;
    }
    let h = haystack.to_ascii_lowercase();
    let n = needle.to_ascii_lowercase();
    h.contains(n.as_str())
}

#[inline]
fn scale_px(base: usize, zoom_pct: u16) -> usize {
    ((base.saturating_mul(zoom_pct as usize)) / 100).max(8)
}

#[inline]
fn scale_u16(base: u16, zoom_pct: u16) -> u16 {
    (((base as usize).saturating_mul(zoom_pct as usize)) / 100).clamp(9, 44) as u16
}

fn find_occurrences_opt(haystack: &str, needle: &str, case_sensitive: bool) -> Vec<(usize, usize)> {
    let mut hits = Vec::new();
    if needle.is_empty() || needle.len() > haystack.len() {
        return hits;
    }
    if case_sensitive {
        let nlen = needle.len();
        let mut offset = 0usize;
        while offset + nlen <= haystack.len() {
            if let Some(rel) = haystack[offset..].find(needle) {
                let start = offset + rel;
                let end = start + nlen;
                hits.push((start, end));
                offset = end;
            } else {
                break;
            }
        }
        return hits;
    }
    let h = haystack.to_ascii_lowercase();
    let n = needle.to_ascii_lowercase();
    let nlen = n.len();
    let mut offset = 0usize;
    while offset + nlen <= h.len() {
        if let Some(rel) = h[offset..].find(n.as_str()) {
            let start = offset + rel;
            let end = start + nlen;
            if haystack.is_char_boundary(start) && haystack.is_char_boundary(end) {
                hits.push((start, end));
            }
            offset = end;
        } else {
            break;
        }
    }
    hits
}

fn count_occurrences_opt(haystack: &str, needle: &str, case_sensitive: bool) -> usize {
    if needle.is_empty() || needle.len() > haystack.len() {
        return 0;
    }
    if case_sensitive {
        let nlen = needle.len();
        let mut count = 0usize;
        let mut offset = 0usize;
        while offset + nlen <= haystack.len() {
            if let Some(rel) = haystack[offset..].find(needle) {
                count += 1;
                offset += rel + nlen;
            } else {
                break;
            }
        }
        return count;
    }
    let h = haystack.to_ascii_lowercase();
    let n = needle.to_ascii_lowercase();
    let nlen = n.len();
    let mut count = 0usize;
    let mut offset = 0usize;
    while offset + nlen <= h.len() {
        if let Some(rel) = h[offset..].find(n.as_str()) {
            let start = offset + rel;
            let end = start + nlen;
            if haystack.is_char_boundary(start) && haystack.is_char_boundary(end) {
                count += 1;
            }
            offset = end;
        } else {
            break;
        }
    }
    count
}

fn block_hidden_in_reader(block: &PageBlock) -> bool {
    match block {
        PageBlock::InfoBanner {
            title, action_url, ..
        } => {
            let is_err = title.contains("Error")
                || title.contains("Failed")
                || title.contains("Not Found")
                || title.contains("失败")
                || title.contains("未找到");
            let is_openfile = action_url
                .as_deref()
                .map_or(false, |u| u.starts_with("openfile:"));
            !is_err && !is_openfile
        }
        _ => false,
    }
}

fn count_find_matches_ex(
    blocks: &[PageBlock],
    query: &str,
    reader_mode: bool,
    case_sensitive: bool,
) -> usize {
    if query.is_empty() {
        return 0;
    }
    let mut total = 0usize;
    for block in blocks {
        if reader_mode && block_hidden_in_reader(block) {
            continue;
        }
        match block {
            PageBlock::Heading(_, text) | PageBlock::Paragraph(text) | PageBlock::Code(text) => {
                total += count_occurrences_opt(text, query, case_sensitive);
            }
            PageBlock::Link { text, .. } => {
                total += count_occurrences_opt(text, query, case_sensitive);
            }
            PageBlock::InfoBanner { title, body, .. } => {
                total += count_occurrences_opt(title, query, case_sensitive);
                total += count_occurrences_opt(body, query, case_sensitive);
            }
            PageBlock::StyledCard { title, body, .. } => {
                if !title.is_empty() {
                    total += count_occurrences_opt(title, query, case_sensitive);
                }
                total += count_occurrences_opt(body, query, case_sensitive);
            }
            PageBlock::Rule
            | PageBlock::Image { .. }
            | PageBlock::FormInput { .. }
            | PageBlock::ActionButton { .. } => {}
        }
    }
    total
}

fn count_find_matches_mode(blocks: &[PageBlock], query: &str, reader_mode: bool) -> usize {
    count_find_matches_ex(blocks, query, reader_mode, false)
}

fn count_find_matches(blocks: &[PageBlock], query: &str) -> usize {
    count_find_matches_mode(blocks, query, false)
}

#[allow(clippy::too_many_arguments)]
fn draw_line_with_find_highlights(
    fb: &mut Framebuffer,
    x: usize,
    sy: usize,
    max_w: usize,
    line: &str,
    px_size: u16,
    fg: Color,
    bold: bool,
    find_query: &str,
    case_sensitive: bool,
    active_idx: usize,
    match_cursor: &mut usize,
) {
    ttf::draw_str(fb, x, sy, line, px_size, fg, max_w);
    if bold {
        ttf::draw_str(fb, x + 1, sy, line, px_size, fg, max_w.saturating_sub(1));
    }
    if find_query.is_empty() {
        return;
    }
    let hi_y = sy.saturating_sub(1);
    let hi_h = (px_size as usize) + 3;
    for (bs, be) in find_occurrences_opt(line, find_query, case_sensitive) {
        let is_active = *match_cursor == active_idx;
        *match_cursor += 1;
        let px_off = ttf::text_width_px(&line[..bs], px_size);
        if px_off >= max_w {
            continue;
        }
        let mw = ttf::text_width_px(&line[bs..be], px_size).min(max_w - px_off);
        let hi_bg = if is_active {
            Color::rgb(251, 146, 60)
        } else {
            Color::rgb(253, 224, 71)
        };
        fb.fill_rounded_rect(x + px_off, hi_y, mw.max(2), hi_h, 3, hi_bg);
        ttf::draw_str(
            fb,
            x + px_off,
            sy,
            &line[bs..be],
            px_size,
            Color::rgb(17, 24, 39),
            mw,
        );
    }
}

fn compute_find_match_scroll_y(
    blocks: &[PageBlock],
    content_w: usize,
    reader_mode: bool,
    zoom_pct: u16,
    case_sensitive: bool,
    find_query: &str,
    target_idx: usize,
) -> Option<usize> {
    if find_query.is_empty() {
        return None;
    }
    let mut cy = 12usize;
    if reader_mode {
        cy += 26;
    }
    let p_px = scale_u16(13, zoom_pct);
    let code_px = scale_u16(12, zoom_pct);
    let p_step = scale_px(if reader_mode { 22 } else { 19 }, zoom_pct);
    let p_gap = scale_px(if reader_mode { 11 } else { 6 }, zoom_pct);
    let h1_step = scale_px(if reader_mode { 28 } else { 26 }, zoom_pct);
    let h2_step = scale_px(if reader_mode { 24 } else { 22 }, zoom_pct);
    let h3_step = scale_px(if reader_mode { 21 } else { 19 }, zoom_pct);
    let link_step = scale_px(if reader_mode { 22 } else { 20 }, zoom_pct);
    let code_step = scale_px(16, zoom_pct);
    let card_step = scale_px(18, zoom_pct);
    let title_step = scale_px(20, zoom_pct);
    let mut cursor = 0usize;

    for block in blocks {
        if reader_mode && block_hidden_in_reader(block) {
            continue;
        }
        match block {
            PageBlock::Heading(level, text) => {
                let (px_sz, step) = match *level {
                    1 => (scale_u16(20, zoom_pct), h1_step),
                    2 => (scale_u16(16, zoom_pct), h2_step),
                    _ => (scale_u16(14, zoom_pct), h3_step),
                };
                for line in wrap_text_px(text, content_w, px_sz) {
                    let hits = count_occurrences_opt(&line, find_query, case_sensitive);
                    if target_idx >= cursor && target_idx < cursor + hits {
                        return Some(cy);
                    }
                    cursor += hits;
                    cy += step;
                }
                cy += if *level == 1 { 9 } else { 5 };
            }
            PageBlock::Paragraph(text) => {
                for line in wrap_text_px(text, content_w, p_px) {
                    let hits = count_occurrences_opt(&line, find_query, case_sensitive);
                    if target_idx >= cursor && target_idx < cursor + hits {
                        return Some(cy);
                    }
                    cursor += hits;
                    cy += p_step;
                }
                cy += p_gap;
            }
            PageBlock::Link { text, href } => {
                if href.starts_with("bookmark-rm:") {
                    let hits = count_occurrences_opt(text, find_query, case_sensitive);
                    if target_idx >= cursor && target_idx < cursor + hits {
                        return Some(cy);
                    }
                    cursor += hits;
                    cy += 28;
                } else {
                    for line in wrap_text_px(text, content_w, p_px) {
                        let hits = count_occurrences_opt(&line, find_query, case_sensitive);
                        if target_idx >= cursor && target_idx < cursor + hits {
                            return Some(cy);
                        }
                        cursor += hits;
                        cy += link_step;
                    }
                    cy += 4;
                }
            }
            PageBlock::Code(text) => {
                let code_w = content_w.saturating_sub(16);
                let mut wrapped = Vec::new();
                for raw_line in text.lines() {
                    let mut parts = wrap_text_px(raw_line, code_w, code_px);
                    if parts.is_empty() {
                        parts.push(String::new());
                    }
                    wrapped.extend(parts);
                }
                if wrapped.is_empty() {
                    wrapped.push(String::new());
                }
                let mut ly = cy + 7;
                for line in &wrapped {
                    let hits = count_occurrences_opt(line, find_query, case_sensitive);
                    if target_idx >= cursor && target_idx < cursor + hits {
                        return Some(ly);
                    }
                    cursor += hits;
                    ly += code_step;
                }
                cy += wrapped.len() * code_step + 22;
            }
            PageBlock::Rule => cy += 12,
            PageBlock::Image { w, h, .. } => {
                let (_, disp_h) = fit_aspect(*w, *h, content_w.min(420), MAX_PREVIEW_H);
                cy += disp_h + 6 + 10 + 24 + 12;
            }
            PageBlock::InfoBanner {
                title,
                body,
                action_url,
            } => {
                let inner_w = content_w.saturating_sub(24);
                let mut body_lines = Vec::new();
                for raw_l in body.lines() {
                    body_lines.extend(wrap_text_px(raw_l, inner_w, p_px));
                }
                let mut by = cy + 8;
                let t_hits = count_occurrences_opt(title, find_query, case_sensitive);
                if target_idx >= cursor && target_idx < cursor + t_hits {
                    return Some(by);
                }
                cursor += t_hits;
                by += title_step;
                for line in &body_lines {
                    let hits = count_occurrences_opt(line, find_query, case_sensitive);
                    if target_idx >= cursor && target_idx < cursor + hits {
                        return Some(by);
                    }
                    cursor += hits;
                    by += card_step;
                }
                let box_h = 10 + title_step + body_lines.len() * card_step + if action_url.is_some() { 32 } else { 10 };
                cy += box_h + 10;
            }
            PageBlock::StyledCard { title, body, .. } => {
                let inner_w = content_w.saturating_sub(24);
                let mut body_lines = Vec::new();
                for raw_l in body.lines() {
                    body_lines.extend(wrap_text_px(raw_l, inner_w, p_px));
                }
                let has_title = !title.is_empty();
                let mut by = cy + 8;
                if has_title {
                    let t_hits = count_occurrences_opt(title, find_query, case_sensitive);
                    if target_idx >= cursor && target_idx < cursor + t_hits {
                        return Some(by);
                    }
                    cursor += t_hits;
                    by += title_step;
                }
                for line in &body_lines {
                    let hits = count_occurrences_opt(line, find_query, case_sensitive);
                    if target_idx >= cursor && target_idx < cursor + hits {
                        return Some(by);
                    }
                    cursor += hits;
                    by += card_step;
                }
                let box_h = 12 + if has_title { title_step } else { 0 } + body_lines.len() * card_step + 8;
                cy += box_h + 8;
            }
            PageBlock::FormInput { .. } => cy += 36,
            PageBlock::ActionButton { .. } => cy += 38,
        }
    }
    None
}

fn format_bytes(bytes: usize) -> String {
    if bytes < 1024 {
        format!("{} B", bytes)
    } else if bytes < 1024 * 1024 {
        format!("{} KiB ({}.{} KB)", bytes / 1024, bytes / 1000, (bytes % 1000) / 100)
    } else {
        let mb = bytes / (1024 * 1024);
        let tenths = ((bytes % (1024 * 1024)) * 10) / (1024 * 1024);
        format!("{}.{} MiB", mb, tenths)
    }
}

fn parse_url(raw_input: &str) -> ParsedUrl {
    let normalized = normalize_omnibox_input(raw_input);
    let trimmed = normalized.trim();
    if trimmed.is_empty() {
        return ParsedUrl::Chrome(String::from("newtab"));
    }
    let low = trimmed.to_ascii_lowercase();
    if low.starts_with("chrome://") {
        let rest_raw = trimmed[9..].trim_matches('/');
        let rest = match rest_raw.split_once('?') {
            Some((route, query)) => format!("{}?{}", route.to_ascii_lowercase(), query),
            None => rest_raw.to_ascii_lowercase(),
        };
        return ParsedUrl::Chrome(rest);
    }
    if low.starts_with("file://") {
        let rest = trimmed[7..].trim_start_matches('/');
        return ParsedUrl::File(String::from(rest));
    }
    if trimmed.starts_with('/') {
        return ParsedUrl::File(String::from(trimmed.trim_start_matches('/')));
    }
    if low.starts_with("https://") {
        let rest = &trimmed[8..];
        let (authority, path_part) = match rest.find('/') {
            Some(pos) => (&rest[..pos], &rest[pos..]),
            None => (rest, "/"),
        };
        let (host, port) = match authority.rfind(':') {
            Some(colon) => {
                let p_str = &authority[colon + 1..];
                if let Ok(p) = p_str.parse::<u16>() {
                    (&authority[..colon], p)
                } else {
                    (authority, 443u16)
                }
            }
            None => (authority, 443u16),
        };
        let clean_host = if host.is_empty() { "127.0.0.1" } else { host };
        let clean_path = if path_part.is_empty() { "/" } else { path_part };
        let canonical_raw = if port == 443 {
            format!("https://{}{}", clean_host, clean_path)
        } else {
            format!("https://{}:{}{}", clean_host, port, clean_path)
        };
        return ParsedUrl::Https {
            raw: canonical_raw,
            host: String::from(clean_host),
            port,
            path: String::from(clean_path),
            fallback_http: format!("http://{}", rest),
        };
    }

    let without_scheme = if low.starts_with("http://") {
        &trimmed[7..]
    } else {
        trimmed
    };
    let (authority, path_part) = match without_scheme.find('/') {
        Some(pos) => (&without_scheme[..pos], &without_scheme[pos..]),
        None => (without_scheme, "/"),
    };
    let (host, port) = match authority.rfind(':') {
        Some(colon) => {
            let p_str = &authority[colon + 1..];
            if let Ok(p) = p_str.parse::<u16>() {
                (&authority[..colon], p)
            } else {
                (authority, 80u16)
            }
        }
        None => (authority, 80u16),
    };
    let clean_host = if host.is_empty() { "127.0.0.1" } else { host };
    let clean_path = if path_part.is_empty() { "/" } else { path_part };
    let canonical_raw = if port == 80 {
        format!("http://{}{}", clean_host, clean_path)
    } else {
        format!("http://{}:{}{}", clean_host, port, clean_path)
    };
    ParsedUrl::Http {
        raw: canonical_raw,
        host: String::from(clean_host),
        port,
        path: String::from(clean_path),
    }
}

fn canonical_url(parsed: &ParsedUrl) -> String {
    match parsed {
        ParsedUrl::Chrome(p) => {
            if p.is_empty() {
                String::from("chrome://newtab")
            } else {
                format!("chrome://{}", p)
            }
        }
        ParsedUrl::File(p) => format!("file:///{}", p.trim_start_matches('/')),
        ParsedUrl::Https { raw, .. } => raw.clone(),
        ParsedUrl::Http { raw, .. } => raw.clone(),
    }
}

fn build_version_blocks(
    screen_w: usize,
    screen_h: usize,
    res_tier: &'static str,
    proxy: Option<([u8; 4], u16)>,
) -> Vec<PageBlock> {
    let proxy_label = match proxy {
        Some((ip, port)) => format!("{}.{}.{}.{}:{}", ip[0], ip[1], ip[2], ip[3], port),
        None => String::from("none (direct HTTP/1.0)"),
    };
    let qjs_status = if crate::user::js::is_available() {
        "QuickJS ES2023 (Ring-3 ELF64 /disk/bin/qjs.elf + SSE2) [ACTIVE]"
    } else {
        "QuickJS ES2023 (/disk/bin/qjs.elf not mounted)"
    };
    let cfg = net::config();
    alloc::vec![
        PageBlock::Heading(1, String::from("WMOS Chrome v39.0 (MiniHTML+CSS v2 + QuickJS ES2023 + Full WebPKI RSA/P-256 TLS 1.3)")),
        PageBlock::Paragraph(String::from(i18n::tr(
            "Pure Rust #![no_std] Chrome-UI browser with CSS card styling, remote HTTP/HTTPS <img> fetching, interactive <form>/<input>/<button onclick> DOM bridge, HTTP/HTTPS POST, Downloads, RFC 8446 TLS 1.3 + WebPKI/Ed25519 CA, and Ring-3 QuickJS ES2023.",
            "纯 Rust #![no_std] Chrome 浏览器，原生支持 CSS 卡片排版、远程 HTTP/HTTPS 图片加载、交互式表单与 QuickJS 点击事件联动、HTTP/HTTPS POST、网页文件下载、RFC 8446 TLS 1.3 / Ed25519 根 CA 与 Ring-3 QuickJS ES2023。"
        ))),
        PageBlock::Code(format!(
            "HTML Engine: WMOS MiniHTML+CSS v39.0 (Forms/POST/Remote IMG/QuickJS DOM)\n\
             TLS Engine:  Native RFC 8446 TLS 1.3 (X25519, ChaCha20-Poly1305, AES-128-GCM, WebPKI RSA-2048/4096 + P-256 + Ed25519)\n\
             JS Engine:   {}\n\
             Display:     {}x{} ({})\n\
             IPv4 Stack:  {}.{}.{}.{} (GW {}.{}.{}.{} | DNS {}.{}.{}.{}:{})\n\
             HTTP Proxy:  {}\n\
             Uptime:      {}s",
            qjs_status,
            screen_w,
            screen_h,
            res_tier,
            cfg.ip[0],
            cfg.ip[1],
            cfg.ip[2],
            cfg.ip[3],
            cfg.gateway[0],
            cfg.gateway[1],
            cfg.gateway[2],
            cfg.gateway[3],
            cfg.dns[0],
            cfg.dns[1],
            cfg.dns[2],
            cfg.dns[3],
            cfg.dns_port,
            proxy_label,
            pit::uptime_secs(),
        )),
        PageBlock::Heading(
            2,
            String::from(i18n::tr(
                "Cross-Platform Package Compatibility",
                "跨平台软件包兼容矩阵"
            )),
        ),
        PageBlock::Paragraph(String::from(
            "- Linux:   .deb / .AppImage / .desktop / ELF64  (via 'apt install google-chrome')"
        )),
        PageBlock::Paragraph(String::from(
            "- macOS:   .dmg / .pkg / .app Info.plist        (via 'brew install google-chrome')"
        )),
        PageBlock::Paragraph(String::from(
            "- Windows: .exe / .msi -> Program Files/        (via 'winget install Google.Chrome')"
        )),
        PageBlock::Rule,
        PageBlock::InfoBanner {
            title: String::from(i18n::tr(
                "Technical Boundary (Honest Architecture Note)",
                "技术边界说明 (诚实架构声明)"
            )),
            body: String::from(i18n::tr(
                "TLS 1.3 transport encryption, RFC 8032 Ed25519 X.509/CertificateVerify verification, built-in WebPKI Root CAs + custom '/disk/ca_roots.cfg' ('ca add'), and SHA-256 host pinning ('tls pin') are native in-kernel. HTML/CSS uses lightweight WMOS MiniHTML (not Chromium Blink/Skia).",
                "内核已原生实现 RFC 8446 TLS 1.3、RFC 8032 Ed25519 证书链/握手验签、内置 WebPKI 根 CA 库与自定义根证书（'ca add'）及指纹钉扎（'tls pin'）；网页排版采用轻量 WMOS MiniHTML（非 Chromium Blink/Skia）。"
            )),
            action_url: Some(String::from("chrome://bookmarks")),
        },
    ]
}

fn build_bookmarks_blocks(user_bookmarks: &[BookmarkEntry]) -> Vec<PageBlock> {
    let mut blocks = alloc::vec![
        PageBlock::Heading(
            1,
            String::from(i18n::tr("WMOS Chrome Bookmarks", "WMOS Chrome 书签管理")),
        ),
        PageBlock::Paragraph(format!(
            "{} ({})",
            i18n::tr(
                "Saved user bookmarks in /home/wmos/.wmos_bookmarks",
                "已保存的用户书签 (/home/wmos/.wmos_bookmarks)",
            ),
            user_bookmarks.len()
        )),
    ];
    if user_bookmarks.is_empty() {
        blocks.push(PageBlock::Paragraph(String::from(i18n::tr(
            "No saved user bookmarks yet. Click the Star button in the navigation bar to bookmark any page.",
            "暂无用户书签，点击导航栏右侧星标按钮即可收藏当前页面。",
        ))));
    } else {
        for bm in user_bookmarks {
            blocks.push(PageBlock::Link {
                text: format!("{}  —  {}", bm.title, bm.url),
                href: bm.url.clone(),
            });
            blocks.push(PageBlock::Link {
                text: String::from(i18n::tr("Remove Bookmark", "删除书签")),
                href: format!("bookmark-rm:{}", bm.url),
            });
        }
    }
    blocks.push(PageBlock::Rule);
    blocks.push(PageBlock::Heading(
        2,
        String::from(i18n::tr("Built-in Bookmarks", "内置快捷书签")),
    ));
    for &(en, zh, url) in &BOOKMARKS {
        blocks.push(PageBlock::Link {
            text: format!("{}  —  {}", i18n::tr(en, zh), url),
            href: String::from(url),
        });
    }
    blocks.push(PageBlock::Rule);
    blocks.push(PageBlock::Link {
        text: String::from("Local Alpine Sunset JPEG — file:///home/wmos/Pictures/alpine_sunset.jpg"),
        href: String::from("file:///home/wmos/Pictures/alpine_sunset.jpg"),
    });
    blocks.push(PageBlock::Link {
        text: String::from("Local Cupertino PNG — file:///home/wmos/Pictures/cupertino.png"),
        href: String::from("file:///home/wmos/Pictures/cupertino.png"),
    });
    blocks.push(PageBlock::Link {
        text: String::from("Local Ocean Wave GIF — file:///home/wmos/Pictures/ocean_wave.gif"),
        href: String::from("file:///home/wmos/Pictures/ocean_wave.gif"),
    });
    blocks.push(PageBlock::Link {
        text: String::from("Local Loopback Status — http://127.0.0.1/"),
        href: String::from("http://127.0.0.1/"),
    });
    blocks
}

fn build_downloads_blocks() -> Vec<PageBlock> {
    let mut blocks = alloc::vec![
        PageBlock::Heading(
            1,
            String::from(i18n::tr("WMOS Chrome Downloads", "WMOS Chrome 下载管理")),
        ),
        PageBlock::Paragraph(String::from(i18n::tr(
            "Files stored in /home/wmos/Downloads/ (click Open to launch in TextEdit):",
            "/home/wmos/Downloads/ 目录中的下载文件 (点击 Open 在文本编辑器中打开):",
        ))),
    ];
    let files: Vec<fs::FileEntry> = fs::list()
        .into_iter()
        .filter(|e| {
            e.name
                .strip_prefix("home/wmos/Downloads/")
                .map_or(false, |leaf| !leaf.is_empty())
        })
        .collect();
    if files.is_empty() {
        blocks.push(PageBlock::InfoBanner {
            title: String::from(i18n::tr("No Downloads Yet", "暂无下载文件")),
            body: String::from(i18n::tr(
                "Downloaded files saved to /home/wmos/Downloads/ will appear here automatically.",
                "下载到 /home/wmos/Downloads/ 的文件会自动显示在这里。",
            )),
            action_url: Some(String::from("chrome://newtab")),
        });
    } else {
        for entry in files {
            let leaf = entry
                .name
                .strip_prefix("home/wmos/Downloads/")
                .unwrap_or(&entry.name);
            blocks.push(PageBlock::Link {
                text: format!(
                    "{}  {}  ({})",
                    i18n::tr("Open", "打开"),
                    leaf,
                    format_bytes(entry.size)
                ),
                href: format!("openfile:{}", entry.name),
            });
        }
    }
    blocks.push(PageBlock::Rule);
    blocks.push(PageBlock::Link {
        text: String::from(i18n::tr("Manage Bookmarks -> chrome://bookmarks", "管理书签 -> chrome://bookmarks")),
        href: String::from("chrome://bookmarks"),
    });
    blocks
}

fn build_search_blocks(query: &str, user_bookmarks: &[BookmarkEntry]) -> Vec<PageBlock> {
    let q = query.trim();
    let heading = if q.is_empty() {
        String::from(i18n::tr("WMOS Search", "WMOS 本地与网页搜索"))
    } else {
        format!("{} \"{}\"", i18n::tr("Search results for", "搜索结果:"), q)
    };
    let mut blocks = alloc::vec![PageBlock::Heading(1, heading)];

    if q.is_empty() {
        blocks.push(PageBlock::Paragraph(String::from(i18n::tr(
            "Type keywords directly in the address bar (e.g. 'wmos guide') to search bookmarks, /home/wmos/Documents/, and /disk/.",
            "直接在地址栏输入关键词 (如 wmos guide) 即可搜索书签、/home/wmos/Documents/ 与 /disk/。",
        ))));
        return blocks;
    }

    // 1. Matching bookmarks (built-in + persisted user bookmarks)
    let mut bm_hits = 0usize;
    blocks.push(PageBlock::Heading(
        2,
        String::from(i18n::tr("Bookmarks", "匹配书签")),
    ));
    for bm in user_bookmarks {
        if contains_ci(&bm.title, q) || contains_ci(&bm.url, q) {
            blocks.push(PageBlock::Link {
                text: format!("{}  —  {}", bm.title, bm.url),
                href: bm.url.clone(),
            });
            bm_hits += 1;
        }
    }
    for &(en, zh, url) in &BOOKMARKS {
        let label = i18n::tr(en, zh);
        if contains_ci(en, q) || contains_ci(zh, q) || contains_ci(url, q) {
            blocks.push(PageBlock::Link {
                text: format!("{}  —  {}", label, url),
                href: String::from(url),
            });
            bm_hits += 1;
        }
    }
    if bm_hits == 0 {
        blocks.push(PageBlock::Paragraph(String::from(i18n::tr(
            "No matching bookmarks.",
            "没有匹配的书签。",
        ))));
    }

    // 2. /home/wmos/Documents/ (filename + small UTF-8 text content search)
    let mut doc_hits = 0usize;
    blocks.push(PageBlock::Heading(
        2,
        String::from(i18n::tr("Local Documents (/home/wmos/Documents/)", "本地文档 (/home/wmos/Documents/)")),
    ));
    for entry in fs::list() {
        if !entry.name.starts_with("home/wmos/Documents/") {
            continue;
        }
        let name_hit = contains_ci(&entry.name, q);
        let content_hit = if !name_hit && entry.size <= 32 * 1024 && !wallpaper::is_image_path(&entry.name) {
            fs::read_to_string(&entry.name).map_or(false, |txt| contains_ci(&txt, q))
        } else {
            false
        };
        if name_hit || content_hit {
            let tag = if content_hit { " [content]" } else { "" };
            blocks.push(PageBlock::Link {
                text: format!("/{}  ({}){}", entry.name, format_bytes(entry.size), tag),
                href: format!("file:///{}", entry.name),
            });
            doc_hits += 1;
        }
    }
    if doc_hits == 0 {
        blocks.push(PageBlock::Paragraph(String::from(i18n::tr(
            "No matching files in /home/wmos/Documents/.",
            "/home/wmos/Documents/ 中没有匹配文件。",
        ))));
    }

    // 3. /disk/ files (filename/path metadata match)
    let mut disk_hits = 0usize;
    blocks.push(PageBlock::Heading(
        2,
        String::from(i18n::tr("Disk Storage (/disk/)", "持久化磁盘 (/disk/)")),
    ));
    for entry in fs::list_disk() {
        if contains_ci(&entry.name, q) {
            blocks.push(PageBlock::Link {
                text: format!("/{}  ({})", entry.name, format_bytes(entry.size)),
                href: format!("file:///{}", entry.name),
            });
            disk_hits += 1;
            if disk_hits >= 20 {
                break;
            }
        }
    }
    if disk_hits == 0 {
        blocks.push(PageBlock::Paragraph(String::from(i18n::tr(
            "No matching files on /disk/.",
            "/disk/ 中没有匹配文件。",
        ))));
    }

    // 4. Direct HTTPS Web Search Engines
    let enc = percent_encode_query(q);
    blocks.push(PageBlock::Rule);
    blocks.push(PageBlock::Heading(
        2,
        String::from(i18n::tr("Web Search Engines (HTTPS)", "网页搜索引擎 (HTTPS)")),
    ));
    let engines: [(&str, String); 4] = [
        ("DuckDuckGo", format!("https://duckduckgo.com/?q={}", enc)),
        ("Bing", format!("https://www.bing.com/search?q={}", enc)),
        ("Google", format!("https://www.google.com/search?q={}", enc)),
        ("Baidu", format!("https://www.baidu.com/s?wd={}", enc)),
    ];
    for (name, url) in engines {
        blocks.push(PageBlock::Link {
            text: format!("{}  —  {}", name, url),
            href: url,
        });
    }
    blocks
}

fn load_file_url(vfs_path: &str) -> (String, Vec<PageBlock>, SpaComplexityReport) {
    let norm = vfs_path.trim().trim_start_matches('/');
    let filename = norm.rsplit('/').next().unwrap_or(norm);
    let Some(bytes) = fs::read(norm) else {
        return (
            String::from("File Not Found"),
            alloc::vec![
                PageBlock::Heading(1, format!("file:///{}", norm)),
                PageBlock::InfoBanner {
                    title: String::from(i18n::tr("Local File Not Found", "未找到本地文件")),
                    body: format!("Cannot read '{}' from RAMFS or /disk.", norm),
                    action_url: Some(String::from("chrome://bookmarks")),
                },
            ],
            SpaComplexityReport::default(),
        );
    };

    if wallpaper::is_image_path(norm) || looks_like_image(&bytes) {
        return match wallpaper::decode_image(&bytes) {
            Ok(img) => {
                let (pw, ph, preview) =
                    downsample_image(img.width, img.height, &img.pixels, MAX_PREVIEW_W, MAX_PREVIEW_H);
                let heading = format!("{} ({} {}x{})", filename, img.format, img.src_width, img.src_height);
                (
                    String::from(filename),
                    alloc::vec![
                        PageBlock::Heading(2, heading),
                        PageBlock::Image {
                            w: pw,
                            h: ph,
                            pixels: preview,
                            source: String::from(norm),
                        },
                        PageBlock::Paragraph(format!(
                            "{}: {} bytes | {}: {}x{} | {}: {}x{}",
                            i18n::tr("File Size", "文件大小"),
                            bytes.len(),
                            i18n::tr("Source", "原始分辨率"),
                            img.src_width,
                            img.src_height,
                            i18n::tr("Preview", "预览尺寸"),
                            pw,
                            ph
                        )),
                    ],
                    SpaComplexityReport::default(),
                )
            }
            Err(err) => (
                String::from(filename),
                alloc::vec![
                    PageBlock::Heading(2, String::from(filename)),
                    PageBlock::InfoBanner {
                        title: String::from(i18n::tr("Photo Decode Error", "图片解码失败")),
                        body: String::from(err),
                        action_url: Some(String::from("chrome://bookmarks")),
                    },
                ],
                SpaComplexityReport::default(),
            ),
        };
    }

    let low = norm.to_ascii_lowercase();
    let text = String::from_utf8_lossy(&bytes);
    if low.ends_with(".html") || low.ends_with(".htm") {
        let base = format!("file:///{}", norm);
        let spa = web_engine::analyze_spa_complexity(&text, &base);
        let (title_opt, blocks) = parse_html(&text, Some(&base));
        return (title_opt.unwrap_or_else(|| String::from(filename)), blocks, spa);
    }

    // Plain UTF-8 text document
    let mut blocks = alloc::vec![
        PageBlock::Heading(2, format!("{} ({} bytes)", filename, bytes.len())),
        PageBlock::InfoBanner {
            title: String::from(i18n::tr("Local UTF-8 Document", "本地 UTF-8 文本文件")),
            body: format!("Path: /{}", norm),
            action_url: Some(format!("openfile:{}", norm)),
        },
    ];
    let mut code_chunk = String::new();
    let mut line_count = 0usize;
    for line in text.lines() {
        if line_count >= 120 {
            blocks.push(PageBlock::Paragraph(String::from(
                "... (truncated at 120 lines; click Open in TextEdit for full file)",
            )));
            break;
        }
        if !code_chunk.is_empty() {
            code_chunk.push('\n');
        }
        code_chunk.push_str(line);
        line_count += 1;
    }
    if !code_chunk.is_empty() {
        blocks.push(PageBlock::Code(code_chunk));
    }
    (String::from(filename), blocks, SpaComplexityReport::default())
}

fn load_http_via_proxy(
    proxy_ip: [u8; 4],
    proxy_port: u16,
    full_url: &str,
) -> (String, Vec<PageBlock>, SpaComplexityReport) {
    match tcp::http_get_body(proxy_ip, proxy_port, full_url) {
        Ok(bytes) => {
            crate::serial_println!("[wmos] chrome fetch ok url={} bytes={}", full_url, bytes.len());
            let (title, blocks, _, spa) = render_http_payload(full_url, full_url, &bytes);
            (title, blocks, spa)
        }
        Err(err) => (
            String::from("Proxy Error"),
            alloc::vec![
                PageBlock::Heading(1, String::from(full_url)),
                PageBlock::InfoBanner {
                    title: String::from(i18n::tr(
                        "HTTP Proxy Request Failed",
                        "HTTP 代理请求失败",
                    )),
                    body: format!(
                        "Proxy {}.{}.{}.{}:{} returned error: {}",
                        proxy_ip[0], proxy_ip[1], proxy_ip[2], proxy_ip[3], proxy_port, err
                    ),
                    action_url: Some(String::from(full_url)),
                },
            ],
            web_engine::analyze_spa_complexity("", full_url),
        ),
    }
}

fn load_http_url(
    raw_url: &str,
    host: &str,
    port: u16,
    path: &str,
    proxy: Option<([u8; 4], u16)>,
) -> (String, UrlBadge, Vec<PageBlock>, Vec<FormMeta>, SpaComplexityReport) {
    if host.eq_ignore_ascii_case("localhost") || host == "127.0.0.1" {
        let cfg = net::config();
        let blocks = alloc::vec![
            PageBlock::Heading(1, String::from("WMOS Loopback (127.0.0.1)")),
            PageBlock::InfoBanner {
                title: String::from(i18n::tr(
                    "Local Loopback Status Page",
                    "本机回环状态页",
                )),
                body: format!(
                    "Requested: {}\nLocal NIC IP: {}.{}.{}.{}\nBuilt-in httpd (:8080): {}\nNote: Bare-metal e1000 TCP client avoids self-loopback blocking and renders local diagnostics directly.",
                    raw_url,
                    cfg.ip[0],
                    cfg.ip[1],
                    cfg.ip[2],
                    cfg.ip[3],
                    if httpd::is_enabled() { "ENABLED" } else { "DISABLED" }
                ),
                action_url: Some(String::from("chrome://version")),
            },
            PageBlock::Link {
                text: String::from("Open Host Test Web -> http://10.0.2.2:18080/welcome.html"),
                href: String::from("http://10.0.2.2:18080/welcome.html"),
            },
            PageBlock::Link {
                text: String::from("Return to New Tab -> chrome://newtab"),
                href: String::from("chrome://newtab"),
            },
        ];
        return (
            String::from("localhost"),
            UrlBadge::Local,
            blocks,
            Vec::new(),
            SpaComplexityReport::default(),
        );
    }

    if let Some((pip, pport)) = proxy {
        let (title, blocks, spa) = load_http_via_proxy(pip, pport, raw_url);
        return (title, UrlBadge::Http, blocks, Vec::new(), spa);
    }

    let target_ip = if let Some(ip) = net::parse_ipv4(host) {
        ip
    } else {
        match net::dns_resolve(host) {
            Ok(ip) => ip,
            Err(err) => {
                let cfg = net::config();
                return (
                    String::from(host),
                    UrlBadge::Http,
                    alloc::vec![
                        PageBlock::Heading(1, String::from(raw_url)),
                        PageBlock::InfoBanner {
                            title: String::from(i18n::tr("DNS Lookup Failed", "DNS 域名解析失败")),
                            body: format!(
                                "Host '{}' could not be resolved via UDP DNS {}.{}.{}.{}:{} ({}).\nCheck DNS ('dns <ip>') or enter an IPv4 URL.",
                                host, cfg.dns[0], cfg.dns[1], cfg.dns[2], cfg.dns[3], cfg.dns_port, err
                            ),
                            action_url: Some(String::from(raw_url)),
                        },
                    ],
                    Vec::new(),
                    web_engine::analyze_spa_complexity("", raw_url),
                );
            }
        }
    };

    match tcp::http_get_body_host(target_ip, port, host, path)
        .or_else(|_| tcp::http_get_body_host(target_ip, port, host, path))
    {
        Ok(bytes) => {
            crate::serial_println!("[wmos] chrome fetch ok url={} bytes={}", raw_url, bytes.len());
            let (title, blocks, forms, spa) = render_http_payload(raw_url, path, &bytes);
            (title, UrlBadge::Http, blocks, forms, spa)
        }
        Err(err) => (
            String::from(host),
            UrlBadge::Http,
            alloc::vec![
                PageBlock::Heading(1, String::from(raw_url)),
                PageBlock::InfoBanner {
                    title: String::from(i18n::tr("Connection Failed", "网络连接失败")),
                    body: format!(
                        "GET {}.{}.{}.{}:{} {} failed: {}",
                        target_ip[0], target_ip[1], target_ip[2], target_ip[3], port, path, err
                    ),
                    action_url: Some(String::from(raw_url)),
                },
                PageBlock::Link {
                    text: String::from(i18n::tr("Retry Request", "重试连接")),
                    href: String::from(raw_url),
                },
            ],
            Vec::new(),
            web_engine::analyze_spa_complexity("", raw_url),
        ),
    }
}

fn truncate_tab_title(title: &str, max_px: usize) -> String {
    if ttf::text_width_px(title, 12) <= max_px {
        return String::from(title);
    }
    let ell_w = ttf::text_width_px("...", 12);
    if max_px <= ell_w {
        return String::from("...");
    }
    let limit = max_px - ell_w;
    let mut out = String::new();
    let mut used = 0usize;
    let mut ch_buf = [0u8; 4];
    for ch in title.chars() {
        let cw = ttf::text_width_px(ch.encode_utf8(&mut ch_buf), 12);
        if used + cw > limit {
            break;
        }
        out.push(ch);
        used += cw;
    }
    out.push_str("...");
    out
}

fn load_https_url(
    raw_url: &str,
    host: &str,
    port: u16,
    path: &str,
    fallback_http: &str,
) -> (String, UrlBadge, Vec<PageBlock>, Vec<FormMeta>, SpaComplexityReport) {
    match tls::https_get_with_meta(host, port, path) {
        Ok(resp) => {
            crate::serial_println!(
                "[wmos] chrome https ok url={} cipher={} bytes={}",
                resp.final_url,
                resp.tls.cipher.name(),
                resp.body.len()
            );
            crate::auth::record_audit("HTTPS", &resp.final_url);
            let (title, mut page_blocks, forms, spa) =
                render_http_payload(&resp.final_url, path, &resp.body);
            let fp_short = if resp.tls.cert.fingerprint_sha256.len() >= 16 {
                &resp.tls.cert.fingerprint_sha256[..16]
            } else {
                "-"
            };
            let cn = if resp.tls.cert.subject_cn.is_empty() {
                "-"
            } else {
                resp.tls.cert.subject_cn.as_str()
            };
            let trust_txt = match resp.tls.trust_level {
                crate::net::tls::TrustLevel::Pinned => String::from("PINNED OK"),
                crate::net::tls::TrustLevel::VerifiedCa => {
                    let ca_name = resp.tls.trusted_ca.as_deref().unwrap_or("WebPKI");
                    if resp.tls.ed25519_sig_ok {
                        format!("CA OK ({}, Ed25519)", ca_name)
                    } else {
                        format!("CA OK ({})", ca_name)
                    }
                }
                crate::net::tls::TrustLevel::Tofu => String::from("TOFU (use 'ca add' or 'tls pin')"),
            };
            let badge = if resp.tls.trust_level == crate::net::tls::TrustLevel::VerifiedCa
                || resp.tls.trust_level == crate::net::tls::TrustLevel::Pinned
            {
                UrlBadge::HttpsCa
            } else {
                UrlBadge::Https
            };
            let sec_banner = PageBlock::InfoBanner {
                title: format!(
                    "TLS 1.3 {} | {}",
                    resp.tls.trust_level.as_str(),
                    resp.tls.cipher.name()
                ),
                body: format!(
                    "Cert CN: {} | Host: {} | Valid: {} | Trust: {}\nChain: {} | SHA-256: {}... | HTTP {}",
                    cn,
                    if resp.tls.hostname_match { "OK" } else { "WARN" },
                    if resp.tls.time_valid { "OK" } else { "EXPIRED" },
                    trust_txt,
                    resp.tls.chain_len,
                    fp_short,
                    resp.status
                ),
                action_url: None,
            };
            let mut combined = Vec::with_capacity(page_blocks.len() + 1);
            combined.push(sec_banner);
            combined.append(&mut page_blocks);
            (title, badge, combined, forms, spa)
        }
        Err(err) => (
            String::from(host),
            UrlBadge::TlsWarn,
            alloc::vec![
                PageBlock::Heading(1, String::from(raw_url)),
                PageBlock::InfoBanner {
                    title: String::from(i18n::tr(
                        "TLS 1.3 / HTTPS Connection Failed",
                        "TLS 1.3 / HTTPS 加密连接失败",
                    )),
                    body: format!("HTTPS GET {}:{} {} failed: {}", host, port, path, err),
                    action_url: Some(String::from(raw_url)),
                },
                PageBlock::Link {
                    text: format!(
                        "{} {}",
                        i18n::tr("Try plain HTTP ->", "尝试 HTTP 明文访问 ->"),
                        fallback_http
                    ),
                    href: String::from(fallback_http),
                },
            ],
            Vec::new(),
            web_engine::analyze_spa_complexity("", raw_url),
        ),
    }
}

fn render_http_payload(
    raw_url: &str,
    path: &str,
    bytes: &[u8],
) -> (String, Vec<PageBlock>, Vec<FormMeta>, SpaComplexityReport) {
    let filename = path
        .split('?')
        .next()
        .unwrap_or(path)
        .rsplit('/')
        .next()
        .filter(|s| !s.is_empty())
        .unwrap_or("index.html");

    if wallpaper::is_image_path(filename) || looks_like_image(bytes) {
        if let Ok(img) = wallpaper::decode_image(bytes) {
            let ext = match img.format {
                "JPEG" => "jpg",
                "PNG" => "png",
                "GIF" => "gif",
                "BMP" => "bmp",
                "TGA" => "tga",
                _ => "ppm",
            };
            let saved_path = format!("home/wmos/Pictures/chrome_web.{}", ext);
            let _ = fs::write(&saved_path, bytes);
            let (pw, ph, preview) =
                downsample_image(img.width, img.height, &img.pixels, MAX_PREVIEW_W, MAX_PREVIEW_H);
            let heading = format!("{} ({} {}x{})", filename, img.format, img.src_width, img.src_height);
            return (
                String::from(filename),
                alloc::vec![
                    PageBlock::Heading(2, heading),
                    PageBlock::Image {
                        w: pw,
                        h: ph,
                        pixels: preview,
                        source: saved_path,
                    },
                ],
                Vec::new(),
                SpaComplexityReport::default(),
            );
        }
    }

    let text = String::from_utf8_lossy(bytes);
    let spa = web_engine::analyze_spa_complexity(&text, raw_url);
    let (title_opt, blocks, forms) = parse_html_full(&text, Some(raw_url));
    (
        title_opt.unwrap_or_else(|| String::from(filename)),
        blocks,
        forms,
        spa,
    )
}

fn looks_like_image(bytes: &[u8]) -> bool {
    (bytes.len() >= 3 && bytes[0] == 0xFF && bytes[1] == 0xD8 && bytes[2] == 0xFF)
        || (bytes.len() >= 8 && &bytes[0..8] == b"\x89PNG\r\n\x1a\n")
        || (bytes.len() >= 6 && (&bytes[0..6] == b"GIF87a" || &bytes[0..6] == b"GIF89a"))
        || (bytes.len() >= 2 && &bytes[0..2] == b"BM")
        || (bytes.len() >= 2 && &bytes[0..2] == b"P6")
}

fn parse_css_color(raw: &str) -> Option<Color> {
    let t = raw.trim().to_ascii_lowercase();
    if let Some(hex) = t.strip_prefix('#') {
        if hex.len() == 6 {
            let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
            let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
            let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
            return Some(Color::rgb(r, g, b));
        }
        if hex.len() == 3 {
            let r = u8::from_str_radix(&hex[0..1], 16).ok()? * 17;
            let g = u8::from_str_radix(&hex[1..2], 16).ok()? * 17;
            let b = u8::from_str_radix(&hex[2..3], 16).ok()? * 17;
            return Some(Color::rgb(r, g, b));
        }
    }
    match t.as_str() {
        "red" | "crimson" => Some(Color::rgb(220, 38, 38)),
        "green" | "emerald" => Some(Color::rgb(16, 185, 129)),
        "blue" | "royalblue" => Some(Color::rgb(37, 99, 235)),
        "navy" | "midnightblue" => Some(Color::rgb(24, 38, 72)),
        "purple" | "indigo" => Some(Color::rgb(99, 102, 241)),
        "orange" | "amber" => Some(Color::rgb(234, 88, 12)),
        "white" => Some(Color::rgb(248, 250, 252)),
        "black" | "slate" => Some(Color::rgb(22, 26, 36)),
        _ => None,
    }
}

fn parse_inline_style_colors(style: &str) -> (Option<Color>, Option<Color>) {
    let (bg, fg, _) = parse_inline_style_box(style);
    (bg, fg)
}

fn parse_inline_style_box(style: &str) -> (Option<Color>, Option<Color>, Option<Color>) {
    let mut bg = None;
    let mut fg = None;
    let mut border = None;
    for decl in style.split(';') {
        if let Some((k, v)) = decl.split_once(':') {
            let kl = k.trim().to_ascii_lowercase();
            if kl == "background" || kl == "background-color" {
                bg = parse_css_color(v);
            } else if kl == "color" {
                fg = parse_css_color(v);
            } else if kl == "border-color" || kl == "border-left-color" {
                border = parse_css_color(v);
            } else if kl == "border" || kl == "border-left" {
                for tok in v.split_whitespace() {
                    if let Some(c) = parse_css_color(tok) {
                        border = Some(c);
                    }
                }
            }
        }
    }
    (bg, fg, border)
}

fn fetch_url_text(abs_url: &str) -> Option<String> {
    let parsed = parse_url(abs_url);
    let bytes = match parsed {
        ParsedUrl::Http {
            host, port, path, ..
        } => {
            let ip = net::parse_ipv4(&host).or_else(|| net::dns_resolve(&host).ok())?;
            tcp::http_get_body_host(ip, port, &host, &path).ok()?
        }
        ParsedUrl::Https {
            host, port, path, ..
        } => tls::https_get_with_meta(&host, port, &path).ok()?.body,
        ParsedUrl::File(p) => fs::read(&p)?,
        ParsedUrl::Chrome(_) => return None,
    };
    let cap = bytes.len().min(16 * 1024);
    Some(String::from(String::from_utf8_lossy(&bytes[..cap])))
}

/// Runs page `<script>` blocks via Ring-3 QuickJS with a live two-pass `fetch(url)` HTTP/HTTPS bridge and `<canvas>` 2D shim.
fn run_dom_scripts_with_fetch(
    combined: &str,
    base_url: Option<&str>,
    canvas_dims: Option<(usize, usize)>,
) -> (Option<String>, Option<(usize, usize, Vec<Color>, usize)>) {
    const FETCH_SHIM: &str = "\
function fetch(u){\
  var c = globalThis.__WMOS_FETCH__;\
  if(c && Object.prototype.hasOwnProperty.call(c, u)){\
    var b = c[u];\
    var r = { ok:true, status:200, text:function(){return b;}, json:function(){return JSON.parse(b);} };\
    r.then = function(cb){ var v = cb(r); return { then:function(cb2){ return cb2 ? cb2(v) : v; } }; };\
    return r;\
  }\
  console.log('__WMOS_FETCH_REQ__:' + u);\
  return { ok:false, status:0, text:function(){return '';}, json:function(){return {};}, then:function(){return this;} };\
}\n\
var __wmosOrigGetEl = document.getElementById;\n\
document.getElementById = function(id){\
  var el = __wmosOrigGetEl ? __wmosOrigGetEl(id) : { innerText: '' };\
  el.getContext = function(kind){\
    if(kind !== '2d') return null;\
    var ctx = { fillStyle: '#ffffff' };\
    ctx.fillRect = function(x,y,w,h){ console.log('__WMOS_CANVAS__:rect:' + (x|0) + ':' + (y|0) + ':' + (w|0) + ':' + (h|0) + ':' + ctx.fillStyle); };\
    ctx.clearRect = function(x,y,w,h){ console.log('__WMOS_CANVAS__:rect:' + (x|0) + ':' + (y|0) + ':' + (w|0) + ':' + (h|0) + ':#101420'); };\
    return ctx;\
  };\
  return el;\
};\n";

    let pass1_src = format!("globalThis.__WMOS_FETCH__ = {{}};\n{}\n{}", FETCH_SHIM, combined);
    let Ok(out1) = crate::user::js::eval_dom_script(&pass1_src) else {
        return (None, None);
    };

    let mut reqs: Vec<String> = Vec::new();
    for line in out1.stdout.lines() {
        if let Some(u) = line.trim().strip_prefix("__WMOS_FETCH_REQ__:") {
            let trimmed = u.trim();
            if !trimmed.is_empty() && !reqs.iter().any(|x| x == trimmed) && reqs.len() < 4 {
                reqs.push(String::from(trimmed));
            }
        }
    }

    let final_stdout = if reqs.is_empty() {
        out1.stdout
    } else {
        let mut cache_js = String::from("globalThis.__WMOS_FETCH__ = {");
        let mut fetched_any = false;
        for req_u in &reqs {
            let abs = resolve_href(req_u, base_url);
            if let Some(body) = fetch_url_text(&abs) {
                crate::serial_println!(
                    "[wmos] chrome fetch ok url={} bytes={}",
                    abs,
                    body.len()
                );
                if fetched_any {
                    cache_js.push(',');
                }
                cache_js.push('\'');
                cache_js.push_str(&escape_js_str(req_u));
                cache_js.push_str("':'");
                cache_js.push_str(&escape_js_str(&body));
                cache_js.push('\'');
                fetched_any = true;
            }
        }
        cache_js.push_str("};\n");
        if fetched_any {
            let pass2_src = format!("{}{}\n{}", cache_js, FETCH_SHIM, combined);
            match crate::user::js::eval_dom_script(&pass2_src) {
                Ok(out2) => out2.stdout,
                Err(_) => out1.stdout,
            }
        } else {
            out1.stdout
        }
    };

    let mut clean = String::new();
    let mut canvas_ops: Vec<(i32, i32, i32, i32, Color)> = Vec::new();
    for line in final_stdout.lines() {
        let t = line.trim();
        if t.starts_with("__WMOS_FETCH_REQ__:") {
            continue;
        }
        if let Some(spec) = t.strip_prefix("__WMOS_CANVAS__:rect:") {
            let parts: Vec<&str> = spec.splitn(5, ':').collect();
            if parts.len() == 5 {
                if let (Ok(x), Ok(y), Ok(w), Ok(h)) = (
                    parts[0].parse::<i32>(),
                    parts[1].parse::<i32>(),
                    parts[2].parse::<i32>(),
                    parts[3].parse::<i32>(),
                ) {
                    let col = parse_css_color(parts[4]).unwrap_or(color::WHITE);
                    canvas_ops.push((x, y, w, h, col));
                }
            }
            continue;
        }
        if !clean.is_empty() {
            clean.push('\n');
        }
        clean.push_str(line);
    }

    let canvas_img = if let Some((cw, ch)) = canvas_dims {
        if !canvas_ops.is_empty() {
            let mut pixels = alloc::vec![Color::rgb(16, 20, 32); cw * ch];
            for &(rx, ry, rw, rh, col) in &canvas_ops {
                let x0 = rx.max(0) as usize;
                let y0 = ry.max(0) as usize;
                let x1 = (rx + rw).clamp(0, cw as i32) as usize;
                let y1 = (ry + rh).clamp(0, ch as i32) as usize;
                for yy in y0..y1 {
                    for xx in x0..x1 {
                        pixels[yy * cw + xx] = col;
                    }
                }
            }
            crate::serial_println!(
                "[wmos] chrome canvas ok w={} h={} ops={}",
                cw,
                ch,
                canvas_ops.len()
            );
            Some((cw, ch, pixels, canvas_ops.len()))
        } else {
            None
        }
    } else {
        None
    };

    let trimmed = clean.trim();
    let text_opt = if trimmed.is_empty() {
        None
    } else {
        if !reqs.is_empty() {
            crate::serial_println!("[wmos] chrome fetch dom ok len={}", trimmed.len());
        }
        Some(String::from(trimmed))
    };
    (text_opt, canvas_img)
}

fn escape_js_str(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '\'' => out.push_str("\\'"),
            '\n' => out.push_str("\\n"),
            '\r' => {}
            _ => out.push(ch),
        }
    }
    out
}

fn url_encode_form(fields: &[(String, String)]) -> String {
    let mut out = String::new();
    for (i, (k, v)) in fields.iter().enumerate() {
        if i > 0 {
            out.push('&');
        }
        for &b in k.as_bytes() {
            if b.is_ascii_alphanumeric() || b == b'-' || b == b'_' || b == b'.' {
                out.push(b as char);
            } else if b == b' ' {
                out.push('+');
            } else {
                out.push_str(&format!("%{:02X}", b));
            }
        }
        out.push('=');
        for &b in v.as_bytes() {
            if b.is_ascii_alphanumeric() || b == b'-' || b == b'_' || b == b'.' {
                out.push(b as char);
            } else if b == b' ' {
                out.push('+');
            } else {
                out.push_str(&format!("%{:02X}", b));
            }
        }
    }
    out
}

fn fetch_remote_image(abs_url: &str) -> Option<(usize, usize, Vec<Color>)> {
    let parsed = parse_url(abs_url);
    let bytes = match parsed {
        ParsedUrl::Http {
            host, port, path, ..
        } => {
            let ip = net::parse_ipv4(&host).or_else(|| net::dns_resolve(&host).ok())?;
            tcp::http_get_body_host(ip, port, &host, &path).ok()?
        }
        ParsedUrl::Https {
            host, port, path, ..
        } => tls::https_get_with_meta(&host, port, &path).ok()?.body,
        ParsedUrl::File(p) => fs::read(&p)?,
        ParsedUrl::Chrome(_) => return None,
    };
    if bytes.is_empty() || bytes.len() > 512 * 1024 {
        return None;
    }
    let img = wallpaper::decode_image(&bytes).ok()?;
    let (pw, ph, preview) =
        downsample_image(img.width, img.height, &img.pixels, MAX_PREVIEW_W, MAX_PREVIEW_H);
    crate::serial_println!(
        "[wmos] chrome img ok src={} w={} h={}",
        abs_url,
        img.src_width,
        img.src_height
    );
    Some((pw, ph, preview))
}

fn parse_html(html: &str, base_url: Option<&str>) -> (Option<String>, Vec<PageBlock>) {
    let (t, b, _) = parse_html_full(html, base_url);
    (t, b)
}

fn parse_html_full(
    html: &str,
    base_url: Option<&str>,
) -> (Option<String>, Vec<PageBlock>, Vec<FormMeta>) {
    let bytes = html.as_bytes();
    let len = bytes.len();
    let mut pos = 0usize;

    let mut page_title: Option<String> = None;
    let mut blocks: Vec<PageBlock> = Vec::new();
    let mut forms: Vec<FormMeta> = Vec::new();
    let mut buf = String::new();

    let mut in_style = false;
    let mut in_title = false;
    let mut in_pre = false;
    let mut in_code = false;
    let mut heading_level: u8 = 0;
    let mut in_list_item = false;
    let mut active_href: Option<String> = None;
    let mut active_form: Option<usize> = None;
    let mut active_button: Option<(Option<String>, Option<usize>, Color)> = None;
    let mut active_card: Option<(Color, Color, Color)> = None;
    let mut remote_img_count: usize = 0;
    let mut canvas_dims: Option<(usize, usize)> = None;
    let mut collected_scripts: Vec<String> = Vec::new();

    let flush_buf = |b: &mut String,
                     blocks_out: &mut Vec<PageBlock>,
                     h_lvl: u8,
                     pre_mode: bool,
                     code_mode: bool,
                     li_mode: bool,
                     href_opt: &Option<String>,
                     card_opt: &Option<(Color, Color, Color)>,
                     base: Option<&str>| {
        let raw = if pre_mode {
            b.clone()
        } else {
            collapse_whitespace(b)
        };
        b.clear();
        if raw.trim().is_empty() {
            return;
        }
        if let Some(ref href) = href_opt {
            blocks_out.push(PageBlock::Link {
                text: raw,
                href: resolve_href(href, base),
            });
        } else if let Some((bg, fg, accent)) = *card_opt {
            blocks_out.push(PageBlock::StyledCard {
                title: String::new(),
                body: raw,
                bg,
                fg,
                accent,
            });
        } else if h_lvl > 0 {
            blocks_out.push(PageBlock::Heading(h_lvl, raw));
        } else if pre_mode || code_mode {
            blocks_out.push(PageBlock::Code(raw));
        } else if li_mode {
            blocks_out.push(PageBlock::Paragraph(format!("- {}", raw)));
        } else {
            blocks_out.push(PageBlock::Paragraph(raw));
        }
    };

    while pos < len {
        if bytes[pos] == b'<' {
            // Skip HTML comments <!-- ... -->
            if pos + 4 <= len && &bytes[pos..pos + 4] == b"<!--" {
                if let Some(end_rel) = find_bytes(&bytes[pos + 4..], b"-->") {
                    pos = pos + 4 + end_rel + 3;
                } else {
                    break;
                }
                continue;
            }

            let Some(close_rel) = bytes[pos + 1..].iter().position(|&b| b == b'>') else {
                break;
            };
            let tag_raw = &html[pos + 1..pos + 1 + close_rel];
            pos = pos + 1 + close_rel + 1;

            let tag_trim = tag_raw.trim();
            if tag_trim.is_empty() || tag_trim.starts_with('!') || tag_trim.starts_with('?') {
                continue;
            }
            let is_closing = tag_trim.starts_with('/');
            let inner = if is_closing {
                tag_trim[1..].trim()
            } else {
                tag_trim.trim_end_matches('/').trim()
            };
            let name_end = inner
                .find(|c: char| c.is_ascii_whitespace() || c == '/')
                .unwrap_or(inner.len());
            let tag_name = inner[..name_end].to_ascii_lowercase();
            let attrs = &inner[name_end..];

            if in_style {
                if is_closing && tag_name == "style" {
                    in_style = false;
                }
                continue;
            }

            match tag_name.as_str() {
                "script" => {
                    if !is_closing {
                        let has_src = extract_attr(attrs, "src").is_some();
                        let (script_body, next_pos) = extract_until_close_script(html, pos);
                        if !has_src {
                            let trimmed = script_body.trim();
                            if !trimmed.is_empty() && collected_scripts.len() < 8 {
                                collected_scripts.push(String::from(trimmed));
                            }
                        }
                        pos = next_pos;
                    }
                }
                "style" => {
                    if !is_closing {
                        in_style = true;
                    }
                }
                "title" => {
                    if !is_closing {
                        buf.clear();
                        in_title = true;
                    } else if in_title {
                        let t = collapse_whitespace(&buf);
                        if !t.is_empty() {
                            page_title = Some(t);
                        }
                        buf.clear();
                        in_title = false;
                    }
                }
                "img" => {
                    if !is_closing && remote_img_count < 4 {
                        flush_buf(
                            &mut buf,
                            &mut blocks,
                            heading_level,
                            in_pre,
                            in_code,
                            in_list_item,
                            &active_href,
                            &active_card,
                            base_url,
                        );
                        if let Some(src) = extract_attr(attrs, "src") {
                            let abs = resolve_href(&src, base_url);
                            if let Some((pw, ph, pixels)) = fetch_remote_image(&abs) {
                                remote_img_count += 1;
                                blocks.push(PageBlock::Image {
                                    w: pw,
                                    h: ph,
                                    pixels,
                                    source: abs,
                                });
                            }
                        }
                    }
                }
                "form" => {
                    flush_buf(
                        &mut buf,
                        &mut blocks,
                        heading_level,
                        in_pre,
                        in_code,
                        in_list_item,
                        &active_href,
                        &active_card,
                        base_url,
                    );
                    if is_closing {
                        active_form = None;
                    } else {
                        let action = extract_attr(attrs, "action").unwrap_or_default();
                        let method = extract_attr(attrs, "method").unwrap_or_else(|| String::from("get"));
                        let fidx = forms.len();
                        forms.push(FormMeta { action, method });
                        active_form = Some(fidx);
                    }
                }
                "input" => {
                    if !is_closing {
                        flush_buf(
                            &mut buf,
                            &mut blocks,
                            heading_level,
                            in_pre,
                            in_code,
                            in_list_item,
                            &active_href,
                            &active_card,
                            base_url,
                        );
                        let itype = extract_attr(attrs, "type")
                            .unwrap_or_else(|| String::from("text"))
                            .to_ascii_lowercase();
                        if itype == "submit" || itype == "button" {
                            let label = extract_attr(attrs, "value")
                                .unwrap_or_else(|| String::from("Submit"));
                            let onclick = extract_attr(attrs, "onclick");
                            blocks.push(PageBlock::ActionButton {
                                label,
                                onclick_js: onclick,
                                form_idx: active_form,
                                bg: Color::rgb(26, 115, 232),
                            });
                        } else if itype != "hidden" {
                            let id = extract_attr(attrs, "id").unwrap_or_default();
                            let name = extract_attr(attrs, "name").unwrap_or_else(|| id.clone());
                            let placeholder = extract_attr(attrs, "placeholder").unwrap_or_default();
                            let value = extract_attr(attrs, "value").unwrap_or_default();
                            blocks.push(PageBlock::FormInput {
                                id,
                                name,
                                placeholder,
                                value,
                                form_idx: active_form.unwrap_or(0),
                                is_password: itype == "password",
                            });
                        }
                    }
                }
                "button" => {
                    if !is_closing {
                        flush_buf(
                            &mut buf,
                            &mut blocks,
                            heading_level,
                            in_pre,
                            in_code,
                            in_list_item,
                            &active_href,
                            &active_card,
                            base_url,
                        );
                        let onclick = extract_attr(attrs, "onclick");
                        let btype = extract_attr(attrs, "type")
                            .unwrap_or_else(|| String::from("submit"))
                            .to_ascii_lowercase();
                        let style_bg = extract_attr(attrs, "style")
                            .and_then(|s| parse_inline_style_colors(&s).0)
                            .unwrap_or(Color::rgb(26, 115, 232));
                        let fidx = if btype == "button" { None } else { active_form };
                        active_button = Some((onclick, fidx, style_bg));
                        buf.clear();
                    } else if let Some((onclick, fidx, bg)) = active_button.take() {
                        let lbl = collapse_whitespace(&buf);
                        buf.clear();
                        blocks.push(PageBlock::ActionButton {
                            label: if lbl.is_empty() {
                                String::from("Button")
                            } else {
                                lbl
                            },
                            onclick_js: onclick,
                            form_idx: fidx,
                            bg,
                        });
                    }
                }
                "h1" | "h2" | "h3" => {
                    let lvl = match tag_name.as_str() {
                        "h1" => 1,
                        "h2" => 2,
                        _ => 3,
                    };
                    flush_buf(
                        &mut buf,
                        &mut blocks,
                        heading_level,
                        in_pre,
                        in_code,
                        in_list_item,
                        &active_href,
                        &active_card,
                        base_url,
                    );
                    heading_level = if is_closing { 0 } else { lvl };
                }
                "p" | "div" | "section" | "article" | "header" | "footer" => {
                    flush_buf(
                        &mut buf,
                        &mut blocks,
                        heading_level,
                        in_pre,
                        in_code,
                        in_list_item,
                        &active_href,
                        &active_card,
                        base_url,
                    );
                    if is_closing {
                        active_card = None;
                    } else if let Some(style) = extract_attr(attrs, "style") {
                        let (bg_opt, fg_opt, border_opt) = parse_inline_style_box(&style);
                        if bg_opt.is_some() || border_opt.is_some() {
                            let bg = bg_opt.unwrap_or(Color::rgb(28, 34, 48));
                            let fg = fg_opt.unwrap_or(color::WHITE);
                            let accent = border_opt.unwrap_or(Color::rgb(56, 189, 248));
                            active_card = Some((bg, fg, accent));
                        }
                    }
                }
                "li" => {
                    flush_buf(
                        &mut buf,
                        &mut blocks,
                        heading_level,
                        in_pre,
                        in_code,
                        in_list_item,
                        &active_href,
                        &active_card,
                        base_url,
                    );
                    in_list_item = !is_closing;
                }
                "pre" => {
                    flush_buf(
                        &mut buf,
                        &mut blocks,
                        heading_level,
                        in_pre,
                        in_code,
                        in_list_item,
                        &active_href,
                        &active_card,
                        base_url,
                    );
                    in_pre = !is_closing;
                }
                "code" => {
                    if !in_pre {
                        flush_buf(
                            &mut buf,
                            &mut blocks,
                            heading_level,
                            in_pre,
                            in_code,
                            in_list_item,
                            &active_href,
                            &active_card,
                            base_url,
                        );
                        in_code = !is_closing;
                    }
                }
                "hr" => {
                    flush_buf(
                        &mut buf,
                        &mut blocks,
                        heading_level,
                        in_pre,
                        in_code,
                        in_list_item,
                        &active_href,
                        &active_card,
                        base_url,
                    );
                    blocks.push(PageBlock::Rule);
                }
                "br" => {
                    if in_pre {
                        buf.push('\n');
                    } else {
                        flush_buf(
                            &mut buf,
                            &mut blocks,
                            heading_level,
                            in_pre,
                            in_code,
                            in_list_item,
                            &active_href,
                            &active_card,
                            base_url,
                        );
                    }
                }
                "a" => {
                    flush_buf(
                        &mut buf,
                        &mut blocks,
                        heading_level,
                        in_pre,
                        in_code,
                        in_list_item,
                        &active_href,
                        &active_card,
                        base_url,
                    );
                    if is_closing {
                        active_href = None;
                    } else {
                        active_href = extract_attr(attrs, "href");
                    }
                }
                "canvas" => {
                    if !is_closing {
                        let cw = extract_attr(attrs, "width")
                            .and_then(|s| s.parse::<usize>().ok())
                            .unwrap_or(240)
                            .clamp(64, 320);
                        let ch = extract_attr(attrs, "height")
                            .and_then(|s| s.parse::<usize>().ok())
                            .unwrap_or(120)
                            .clamp(48, 180);
                        canvas_dims = Some((cw, ch));
                    }
                }
                _ => {}
            }
        } else {
            let next_lt = bytes[pos..]
                .iter()
                .position(|&b| b == b'<')
                .map_or(len, |rel| pos + rel);
            if !in_style {
                let decoded = decode_html_entities(&html[pos..next_lt]);
                buf.push_str(&decoded);
            }
            pos = next_lt;
        }
    }

    if !in_title {
        flush_buf(
            &mut buf,
            &mut blocks,
            heading_level,
            in_pre,
            in_code,
            in_list_item,
            &active_href,
            &active_card,
            base_url,
        );
    }

    if !collected_scripts.is_empty() && crate::user::js::is_available() {
        let mut combined = String::new();
        for s in &collected_scripts {
            if combined.len() + s.len() > 24 * 1024 {
                break;
            }
            if !combined.is_empty() {
                combined.push_str("\n;\n");
            }
            combined.push_str(s);
        }
        let (js_text_opt, canvas_opt) = run_dom_scripts_with_fetch(&combined, base_url, canvas_dims);
        if let Some((cw, ch, pixels, _ops)) = canvas_opt {
            blocks.push(PageBlock::Image {
                w: cw,
                h: ch,
                pixels,
                source: String::from("canvas://2d"),
            });
        }
        if let Some(js_text) = js_text_opt {
            blocks.push(PageBlock::Rule);
            blocks.push(PageBlock::Heading(
                3,
                String::from("QuickJS ES2023 Live Output (Ring-3)"),
            ));
            blocks.push(PageBlock::Code(js_text));
        }
    }

    if blocks.is_empty() {
        let plain = html.trim();
        if !plain.is_empty() {
            blocks.push(PageBlock::Paragraph(String::from(plain)));
        }
    }

    (page_title, blocks, forms)
}

fn extract_until_close_script(html: &str, start: usize) -> (&str, usize) {
    let bytes = html.as_bytes();
    let len = bytes.len();
    let needle = b"</script";
    let mut i = start;
    while i + needle.len() <= len {
        if bytes[i] == b'<'
            && bytes[i + 1] == b'/'
            && bytes[i + 2..i + 8].eq_ignore_ascii_case(b"script")
        {
            let mut end = i + 8;
            while end < len && bytes[end] != b'>' {
                end += 1;
            }
            if end < len {
                end += 1;
            }
            return (&html[start..i], end);
        }
        i += 1;
    }
    (&html[start..], len)
}

fn find_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || needle.len() > haystack.len() {
        return None;
    }
    haystack.windows(needle.len()).position(|w| w == needle)
}

fn extract_attr(attrs: &str, name: &str) -> Option<String> {
    let low = attrs.to_ascii_lowercase();
    let bytes = attrs.as_bytes();
    let low_bytes = low.as_bytes();
    let name_bytes = name.as_bytes();
    let mut i = 0usize;
    while i + name_bytes.len() < low_bytes.len() {
        if &low_bytes[i..i + name_bytes.len()] == name_bytes {
            let prev_ok = i == 0 || low_bytes[i - 1].is_ascii_whitespace();
            let mut j = i + name_bytes.len();
            while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                j += 1;
            }
            if prev_ok && j < bytes.len() && bytes[j] == b'=' {
                j += 1;
                while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                    j += 1;
                }
                if j >= bytes.len() {
                    return None;
                }
                if bytes[j] == b'"' || bytes[j] == b'\'' {
                    let quote = bytes[j];
                    let start = j + 1;
                    let end = bytes[start..]
                        .iter()
                        .position(|&b| b == quote)
                        .map_or(bytes.len(), |r| start + r);
                    return Some(decode_html_entities(&attrs[start..end]));
                } else {
                    let start = j;
                    let end = bytes[start..]
                        .iter()
                        .position(|&b| b.is_ascii_whitespace() || b == b'>')
                        .map_or(bytes.len(), |r| start + r);
                    return Some(decode_html_entities(&attrs[start..end]));
                }
            }
        }
        i += 1;
    }
    None
}

fn decode_html_entities(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let bytes = s.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'&' {
            if let Some(semi_rel) = bytes[i + 1..].iter().take(12).position(|&b| b == b';') {
                let entity = &s[i + 1..i + 1 + semi_rel];
                let decoded = match entity {
                    "amp" => Some('&'),
                    "lt" => Some('<'),
                    "gt" => Some('>'),
                    "quot" => Some('"'),
                    "nbsp" => Some(' '),
                    "apos" | "#39" => Some('\''),
                    _ if entity.starts_with("#x") || entity.starts_with("#X") => {
                        u32::from_str_radix(&entity[2..], 16)
                            .ok()
                            .and_then(char::from_u32)
                    }
                    _ if entity.starts_with('#') => entity[1..]
                        .parse::<u32>()
                        .ok()
                        .and_then(char::from_u32),
                    _ => None,
                };
                if let Some(ch) = decoded {
                    out.push(ch);
                    i += semi_rel + 2;
                    continue;
                }
            }
        }
        if let Some(ch) = s[i..].chars().next() {
            out.push(ch);
            i += ch.len_utf8();
        } else {
            break;
        }
    }
    out
}

fn collapse_whitespace(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut prev_ws = true;
    for ch in s.chars() {
        if ch.is_ascii_whitespace() {
            if !prev_ws {
                out.push(' ');
                prev_ws = true;
            }
        } else {
            out.push(ch);
            prev_ws = false;
        }
    }
    if out.ends_with(' ') {
        out.pop();
    }
    out
}

fn resolve_href(href: &str, base: Option<&str>) -> String {
    let h = href.trim();
    let low = h.to_ascii_lowercase();
    if low.starts_with("http://")
        || low.starts_with("https://")
        || low.starts_with("file://")
        || low.starts_with("chrome://")
    {
        return String::from(h);
    }
    if h.starts_with("//") {
        return format!("http:{}", h);
    }
    let Some(base_str) = base else {
        return String::from(h);
    };
    if let Some(rest) = base_str.strip_prefix("https://") {
        let authority = rest.split('/').next().unwrap_or("");
        if h.starts_with('/') {
            return format!("https://{}{}", authority, h);
        }
        let dir = match base_str.rfind('/') {
            Some(idx) if idx > 8 => &base_str[..=idx],
            _ => base_str,
        };
        return if dir.ends_with('/') {
            format!("{}{}", dir, h)
        } else {
            format!("{}/{}", dir, h)
        };
    }
    if let Some(rest) = base_str.strip_prefix("http://") {
        let authority = rest.split('/').next().unwrap_or("");
        if h.starts_with('/') {
            return format!("http://{}{}", authority, h);
        }
        let dir = match base_str.rfind('/') {
            Some(idx) if idx > 7 => &base_str[..=idx],
            _ => base_str,
        };
        return if dir.ends_with('/') {
            format!("{}{}", dir, h)
        } else {
            format!("{}/{}", dir, h)
        };
    }
    if let Some(rest) = base_str.strip_prefix("file:///") {
        if h.starts_with('/') {
            return format!("file://{}", h);
        }
        let dir = match rest.rfind('/') {
            Some(idx) => &rest[..=idx],
            None => "",
        };
        return format!("file:///{}{}", dir, h);
    }
    String::from(h)
}

// ============================================================================
// WMOS v76.0.0 Web Engine v5: CSS3 Flexbox/Grid Layout, Integer WebGL, Sandbox
// ============================================================================

/// Main-axis orientation for CSS3 Flexbox layout (`layout_flex`).
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FlexDirection {
    Row,
    Column,
}

/// Main-axis alignment for remaining space in CSS3 Flexbox layout (`layout_flex`).
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FlexJustify {
    Start,
    Center,
    End,
    SpaceBetween,
}

/// Input sizing descriptor for a single CSS3 Flexbox item.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FlexItem {
    pub basis: usize,
    pub grow: usize,
    pub min_w: usize,
    pub h: usize,
}

/// Pure-integer computed layout rectangle in pixels.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LayoutRect {
    pub x: usize,
    pub y: usize,
    pub w: usize,
    pub h: usize,
}

/// Solves 1D Flexbox main-axis placement `(pos, size)` using exact integer arithmetic.
fn solve_flex_axis(
    container_main: usize,
    gap: usize,
    justify: FlexJustify,
    bases: &[usize],
    grows: &[usize],
) -> Vec<(usize, usize)> {
    let n = bases.len();
    if n == 0 {
        return Vec::new();
    }

    let total_gap = gap.saturating_mul(n.saturating_sub(1));
    let mut total_base = 0usize;
    let mut total_grow = 0usize;
    for i in 0..n {
        total_base = total_base.saturating_add(bases[i]);
        total_grow = total_grow.saturating_add(grows[i]);
    }

    let used_with_gaps = total_base.saturating_add(total_gap);
    let remaining = container_main.saturating_sub(used_with_gaps);

    let mut sizes = Vec::with_capacity(n);
    let mut rem_numerators = Vec::with_capacity(n);
    let mut distributed = 0usize;

    for i in 0..n {
        if total_grow > 0 && grows[i] > 0 && remaining > 0 {
            let num = (remaining as u128) * (grows[i] as u128);
            let den = total_grow as u128;
            let extra = (num / den) as usize;
            let rem_part = num % den;
            sizes.push(bases[i].saturating_add(extra));
            rem_numerators.push(rem_part);
            distributed = distributed.saturating_add(extra);
        } else {
            sizes.push(bases[i]);
            rem_numerators.push(0);
        }
    }

    // Hamilton largest-remainder pass so integer division leaves zero lost pixels.
    let mut leftover = if total_grow > 0 {
        remaining.saturating_sub(distributed)
    } else {
        0
    };
    while leftover > 0 {
        let mut best_idx: Option<usize> = None;
        for i in 0..n {
            if grows[i] == 0 {
                continue;
            }
            match best_idx {
                None => best_idx = Some(i),
                Some(bi) if rem_numerators[i] > rem_numerators[bi] => best_idx = Some(i),
                _ => {}
            }
        }
        let Some(idx) = best_idx else {
            break;
        };
        sizes[idx] = sizes[idx].saturating_add(1);
        rem_numerators[idx] = 0;
        leftover -= 1;
    }

    let mut final_items_sum = 0usize;
    for &sz in &sizes {
        final_items_sum = final_items_sum.saturating_add(sz);
    }
    let free_space = container_main.saturating_sub(final_items_sum.saturating_add(total_gap));

    let mut out = Vec::with_capacity(n);
    let mut cursor = match justify {
        FlexJustify::Start | FlexJustify::SpaceBetween => 0,
        FlexJustify::Center => free_space / 2,
        FlexJustify::End => free_space,
    };

    let (between_extra, between_rem) = if justify == FlexJustify::SpaceBetween && n > 1 {
        let gaps = n - 1;
        (free_space / gaps, free_space % gaps)
    } else {
        (0, 0)
    };

    for i in 0..n {
        let sz = sizes[i];
        out.push((cursor, sz));
        if i + 1 < n {
            let extra_gap = between_extra.saturating_add(usize::from(i < between_rem));
            cursor = cursor
                .saturating_add(sz)
                .saturating_add(gap)
                .saturating_add(extra_gap);
        }
    }

    out
}

/// Computes pure-integer CSS3 Flexbox rectangles along `Row` or `Column` axes.
#[allow(dead_code)]
pub fn layout_flex(
    container_w: usize,
    container_h: usize,
    gap: usize,
    dir: FlexDirection,
    justify: FlexJustify,
    items: &[FlexItem],
) -> Vec<LayoutRect> {
    if items.is_empty() {
        return Vec::new();
    }

    let mut bases = Vec::with_capacity(items.len());
    let mut grows = Vec::with_capacity(items.len());

    match dir {
        FlexDirection::Row => {
            for item in items {
                bases.push(item.basis.max(item.min_w));
                grows.push(item.grow);
            }
            let axis = solve_flex_axis(container_w, gap, justify, &bases, &grows);
            let mut rects = Vec::with_capacity(items.len());
            for (i, (x, w)) in axis.into_iter().enumerate() {
                let h = if items[i].h > 0 {
                    if container_h > 0 {
                        items[i].h.min(container_h)
                    } else {
                        items[i].h
                    }
                } else {
                    container_h
                };
                rects.push(LayoutRect { x, y: 0, w, h });
            }
            rects
        }
        FlexDirection::Column => {
            for item in items {
                let base_h = if item.basis > 0 { item.basis } else { item.h };
                bases.push(base_h);
                grows.push(item.grow);
            }
            let axis = solve_flex_axis(container_h, gap, justify, &bases, &grows);
            let mut rects = Vec::with_capacity(items.len());
            for (i, (y, h)) in axis.into_iter().enumerate() {
                let w = container_w.max(items[i].min_w);
                rects.push(LayoutRect { x: 0, y, w, h });
            }
            rects
        }
    }
}

/// Computes pure-integer CSS3 Grid cell rectangles for `count` items across `cols` equal columns.
#[allow(dead_code)]
pub fn layout_grid(
    container_w: usize,
    cols: usize,
    row_h: usize,
    gap: usize,
    count: usize,
) -> Vec<LayoutRect> {
    if cols == 0 || count == 0 {
        return Vec::new();
    }

    let total_gap = gap.saturating_mul(cols.saturating_sub(1));
    let avail_w = container_w.saturating_sub(total_gap);
    let base_col_w = avail_w / cols;
    let rem = avail_w % cols;

    let mut rects = Vec::with_capacity(count);
    for i in 0..count {
        let row = i / cols;
        let col = i % cols;
        let w = base_col_w.saturating_add(usize::from(col < rem));
        let x = col
            .saturating_mul(base_col_w.saturating_add(gap))
            .saturating_add(col.min(rem));
        let y = row.saturating_mul(row_h.saturating_add(gap));
        rects.push(LayoutRect { x, y, w, h: row_h });
    }
    rects
}

/// Unit scale (`1.0`) for signed 16.16 fixed-point WebGL coordinates.
#[allow(dead_code)]
pub const WEBGL_FP16_ONE: i32 = 1 << 16;

/// 3D vertex expressed in signed 16.16 fixed-point integer coordinates.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Vec3Fp16 {
    pub x: i32,
    pub y: i32,
    pub z: i32,
}

#[allow(dead_code)]
impl Vec3Fp16 {
    /// Constructs a 16.16 fixed-point vertex from raw fixed-point components.
    pub const fn new(x: i32, y: i32, z: i32) -> Self {
        Self { x, y, z }
    }

    /// Constructs a 16.16 fixed-point vertex from whole integer coordinates.
    pub const fn from_ints(x: i32, y: i32, z: i32) -> Self {
        Self {
            x: x << 16,
            y: y << 16,
            z: z << 16,
        }
    }
}

/// Pure-integer software WebGL / Canvas3D rasterizer with 16.16 3D projection and Gouraud shading.
#[allow(dead_code)]
pub struct WebGlContext {
    width: usize,
    height: usize,
    bg_rgb: u32,
    pixels: Vec<u32>,
    depth: Vec<i32>,
}

#[inline]
fn edge_fn_i64(a: (i32, i32), b: (i32, i32), p: (i32, i32)) -> i64 {
    (p.0 as i64 - a.0 as i64) * (b.1 as i64 - a.1 as i64)
        - (p.1 as i64 - a.1 as i64) * (b.0 as i64 - a.0 as i64)
}

#[allow(dead_code)]
impl WebGlContext {
    /// Allocates a new software WebGL framebuffer (`0x00RRGGBB` pixels + integer depth buffer).
    pub fn new(w: usize, h: usize) -> Self {
        let count = w.checked_mul(h).unwrap_or(0);
        let (width, height) = if count == 0 { (0, 0) } else { (w, h) };
        Self {
            width,
            height,
            bg_rgb: 0,
            pixels: alloc::vec![0u32; count],
            depth: alloc::vec![i32::MAX; count],
        }
    }

    /// Returns the framebuffer width in pixels.
    pub fn width(&self) -> usize {
        self.width
    }

    /// Returns the framebuffer height in pixels.
    pub fn height(&self) -> usize {
        self.height
    }

    /// Clears the color buffer to `rgb` (`0x00RRGGBB`) and resets the depth buffer.
    pub fn clear(&mut self, rgb: u32) {
        let masked = rgb & 0x00FF_FFFF;
        self.bg_rgb = masked;
        self.pixels.fill(masked);
        self.depth.fill(i32::MAX);
    }

    /// Projects a camera-space 16.16 fixed-point 3D vertex into viewport pixel coordinates.
    pub fn project_vertex_fp16(&self, v: Vec3Fp16, focal_fp16: i32) -> Option<(i32, i32)> {
        const NEAR_Z_FP16: i32 = WEBGL_FP16_ONE / 16;
        if self.width == 0 || self.height == 0 || v.z < NEAR_Z_FP16 || focal_fp16 <= 0 {
            return None;
        }
        let z64 = v.z as i64;
        let focal64 = focal_fp16 as i64;
        let ndc_x = ((v.x as i64) * focal64) / z64;
        let ndc_y = ((v.y as i64) * focal64) / z64;
        let half_w = (self.width as i64) / 2;
        let half_h = (self.height as i64) / 2;
        let sx = half_w + ((ndc_x * half_w) >> 16);
        let sy = half_h - ((ndc_y * half_h) >> 16);
        Some((sx as i32, sy as i32))
    }

    /// Rasterizes a 2D triangle with exact integer barycentric Gouraud RGB color interpolation.
    pub fn draw_triangle_2d(
        &mut self,
        v0: (i32, i32),
        v1: (i32, i32),
        v2: (i32, i32),
        c0: u32,
        c1: u32,
        c2: u32,
    ) {
        self.rasterize_triangle_internal(v0, v1, v2, c0, c1, c2, None);
    }

    /// Projects three 16.16 fixed-point 3D vertices and rasterizes the depth-tested Gouraud triangle.
    pub fn draw_triangle_3d(
        &mut self,
        v0: Vec3Fp16,
        v1: Vec3Fp16,
        v2: Vec3Fp16,
        c0: u32,
        c1: u32,
        c2: u32,
        focal_fp16: i32,
    ) -> bool {
        let Some(p0) = self.project_vertex_fp16(v0, focal_fp16) else {
            return false;
        };
        let Some(p1) = self.project_vertex_fp16(v1, focal_fp16) else {
            return false;
        };
        let Some(p2) = self.project_vertex_fp16(v2, focal_fp16) else {
            return false;
        };
        self.rasterize_triangle_internal(p0, p1, p2, c0, c1, c2, Some((v0.z, v1.z, v2.z)));
        true
    }

    fn rasterize_triangle_internal(
        &mut self,
        v0: (i32, i32),
        v1: (i32, i32),
        v2: (i32, i32),
        c0: u32,
        c1: u32,
        c2: u32,
        depths: Option<(i32, i32, i32)>,
    ) {
        if self.width == 0 || self.height == 0 {
            return;
        }
        let area = edge_fn_i64(v0, v1, v2);
        if area == 0 {
            return;
        }

        let (p0, p1, p2, col0, col1, col2, z_vals, denom) = if area > 0 {
            (v0, v1, v2, c0, c1, c2, depths, area)
        } else {
            let swapped_z = depths.map(|(z0, z1, z2)| (z0, z2, z1));
            (v0, v2, v1, c0, c2, c1, swapped_z, -area)
        };

        let min_x = p0.0.min(p1.0).min(p2.0).max(0);
        let max_x = p0.0.max(p1.0).max(p2.0).min(self.width as i32 - 1);
        let min_y = p0.1.min(p1.1).min(p2.1).max(0);
        let max_y = p0.1.max(p1.1).max(p2.1).min(self.height as i32 - 1);
        if min_x > max_x || min_y > max_y {
            return;
        }

        let r0 = ((col0 >> 16) & 0xFF) as i64;
        let g0 = ((col0 >> 8) & 0xFF) as i64;
        let b0 = (col0 & 0xFF) as i64;
        let r1 = ((col1 >> 16) & 0xFF) as i64;
        let g1 = ((col1 >> 8) & 0xFF) as i64;
        let b1 = (col1 & 0xFF) as i64;
        let r2 = ((col2 >> 16) & 0xFF) as i64;
        let g2 = ((col2 >> 8) & 0xFF) as i64;
        let b2 = (col2 & 0xFF) as i64;
        let half = denom / 2;

        for py in min_y..=max_y {
            let row_off = (py as usize) * self.width;
            for px in min_x..=max_x {
                let p = (px, py);
                let w0 = edge_fn_i64(p1, p2, p);
                let w1 = edge_fn_i64(p2, p0, p);
                let w2 = edge_fn_i64(p0, p1, p);
                if w0 >= 0 && w1 >= 0 && w2 >= 0 {
                    let idx = row_off + (px as usize);
                    if let Some((z0, z1, z2)) = z_vals {
                        let z_interp = ((w0 * (z0 as i64)
                            + w1 * (z1 as i64)
                            + w2 * (z2 as i64)
                            + half)
                            / denom) as i32;
                        if z_interp >= self.depth[idx] {
                            continue;
                        }
                        self.depth[idx] = z_interp;
                    }
                    let r = ((w0 * r0 + w1 * r1 + w2 * r2 + half) / denom).clamp(0, 255) as u32;
                    let g = ((w0 * g0 + w1 * g1 + w2 * g2 + half) / denom).clamp(0, 255) as u32;
                    let b = ((w0 * b0 + w1 * b1 + w2 * b2 + half) / denom).clamp(0, 255) as u32;
                    self.pixels[idx] = (r << 16) | (g << 8) | b;
                }
            }
        }
    }

    /// Counts framebuffer pixels whose RGB value differs from the last `clear(rgb)` color.
    pub fn non_bg_pixels(&self) -> usize {
        self.pixels.iter().filter(|&&p| p != self.bg_rgb).count()
    }

    /// Returns a read-only slice of the `0x00RRGGBB` pixel framebuffer.
    pub fn pixels(&self) -> &[u32] {
        &self.pixels
    }
}

/// Site-isolation and resource-quota sandbox descriptor attached to a browser tab.
#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TabSandboxConfig {
    pub max_mem_kib: usize,
    pub allow_network: bool,
    pub allow_fs: bool,
    pub isolated_origin: String,
}

#[allow(dead_code)]
impl TabSandboxConfig {
    /// Creates a strict sandbox denying network and filesystem access for a single origin.
    pub fn strict(origin: &str, max_mem_kib: usize) -> Self {
        Self {
            max_mem_kib,
            allow_network: false,
            allow_fs: false,
            isolated_origin: String::from(origin),
        }
    }

    /// Creates a standard web-origin sandbox permitting network requests but denying local FS access.
    pub fn web_origin(origin: &str) -> Self {
        Self {
            max_mem_kib: 65536,
            allow_network: true,
            allow_fs: false,
            isolated_origin: String::from(origin),
        }
    }

    /// Returns `true` iff `target_origin` matches this tab's isolated origin policy.
    pub fn can_access_origin(&self, target_origin: &str) -> bool {
        !self.isolated_origin.is_empty() && self.isolated_origin.eq_ignore_ascii_case(target_origin)
    }

    /// Returns `true` iff `requested_kib` stays within the tab's memory cap.
    pub fn allows_allocation(&self, requested_kib: usize) -> bool {
        requested_kib <= self.max_mem_kib
    }
}

/// Runs deterministic Web Engine v5 self-tests (Flexbox, CSS Grid, software WebGL, TabSandbox).
#[allow(dead_code)]
pub fn web_engine_v5_selftest() -> bool {
    // 1. Flexbox Row grow distribution.
    let row_items = [
        FlexItem {
            basis: 80,
            grow: 0,
            min_w: 60,
            h: 40,
        },
        FlexItem {
            basis: 50,
            grow: 1,
            min_w: 40,
            h: 40,
        },
        FlexItem {
            basis: 50,
            grow: 2,
            min_w: 40,
            h: 0,
        },
    ];
    let row = layout_flex(
        500,
        100,
        10,
        FlexDirection::Row,
        FlexJustify::Start,
        &row_items,
    );
    if row.len() != 3
        || row[0] != (LayoutRect { x: 0, y: 0, w: 80, h: 40 })
        || row[1] != (LayoutRect { x: 90, y: 0, w: 150, h: 40 })
        || row[2] != (LayoutRect { x: 250, y: 0, w: 250, h: 100 })
    {
        return false;
    }

    // 2. Flexbox SpaceBetween & Column grow distribution.
    let sb_items = [
        FlexItem {
            basis: 60,
            grow: 0,
            min_w: 60,
            h: 24,
        },
        FlexItem {
            basis: 60,
            grow: 0,
            min_w: 60,
            h: 24,
        },
    ];
    let sb = layout_flex(
        200,
        40,
        10,
        FlexDirection::Row,
        FlexJustify::SpaceBetween,
        &sb_items,
    );
    if sb.len() != 2 || sb[0].x != 0 || sb[1].x + sb[1].w != 200 {
        return false;
    }

    let col_items = [
        FlexItem {
            basis: 50,
            grow: 1,
            min_w: 100,
            h: 50,
        },
        FlexItem {
            basis: 50,
            grow: 3,
            min_w: 100,
            h: 50,
        },
    ];
    let col = layout_flex(
        240,
        310,
        10,
        FlexDirection::Column,
        FlexJustify::Start,
        &col_items,
    );
    if col.len() != 2
        || col[0] != (LayoutRect { x: 0, y: 0, w: 240, h: 100 })
        || col[1] != (LayoutRect { x: 0, y: 110, w: 240, h: 200 })
    {
        return false;
    }

    // 3. 3-column CSS Grid placement.
    let grid = layout_grid(320, 3, 50, 10, 5);
    if grid.len() != 5
        || grid[0] != (LayoutRect { x: 0, y: 0, w: 100, h: 50 })
        || grid[1] != (LayoutRect { x: 110, y: 0, w: 100, h: 50 })
        || grid[2] != (LayoutRect { x: 220, y: 0, w: 100, h: 50 })
        || grid[3] != (LayoutRect { x: 0, y: 60, w: 100, h: 50 })
        || grid[4] != (LayoutRect { x: 110, y: 60, w: 100, h: 50 })
    {
        return false;
    }

    // 4. WebGL 16.16 3D projection + barycentric Gouraud-shaded triangle rasterization (>200 lit pixels).
    let mut gl = WebGlContext::new(64, 64);
    gl.clear(0x0010_1820);
    if gl.non_bg_pixels() != 0 {
        return false;
    }
    let projected = gl.draw_triangle_3d(
        Vec3Fp16::from_ints(0, 1, 2),
        Vec3Fp16::from_ints(-1, -1, 2),
        Vec3Fp16::from_ints(1, -1, 2),
        0x00FF_0000,
        0x0000_FF00,
        0x0000_00FF,
        WEBGL_FP16_ONE,
    );
    if !projected || gl.non_bg_pixels() <= 200 {
        return false;
    }
    // Verify Gouraud interpolation at the projected interior centroid (32, 37).
    let center_px = gl.pixels()[37 * 64 + 32];
    let cr = (center_px >> 16) & 0xFF;
    let cg = (center_px >> 8) & 0xFF;
    let cb = center_px & 0xFF;
    if cr < 40 || cg < 40 || cb < 40 {
        return false;
    }
    // Verify 2D rasterizer API directly as well (clockwise winding).
    let mut gl2 = WebGlContext::new(32, 32);
    gl2.clear(0x0000_0000);
    gl2.draw_triangle_2d((4, 4), (28, 8), (10, 28), 0x00FF_0000, 0x0000_FF00, 0x0000_00FF);
    if gl2.non_bg_pixels() <= 200 {
        return false;
    }

    // 5. TabSandboxConfig isolation & quota checks.
    let sandbox = TabSandboxConfig::strict("https://app.wmos.local", 32768);
    if sandbox.allow_network
        || sandbox.allow_fs
        || !sandbox.can_access_origin("https://app.wmos.local")
        || sandbox.can_access_origin("https://untrusted.example")
        || !sandbox.allows_allocation(16384)
        || sandbox.allows_allocation(65536)
    {
        return false;
    }

    true
}

/// Runs deterministic daily-driver Browser upgrade self-tests (Smart Omnibox, Find, Bookmarks, Downloads).
#[allow(dead_code)]
pub fn browser_upgrade_selftest() -> bool {
    // 1. Smart Omnibox URL normalization
    let omnibox_ok = normalize_omnibox_input("example.com") == "https://example.com/"
        && normalize_omnibox_input("baidu.com") == "https://baidu.com/"
        && normalize_omnibox_input("10.0.2.2:18080") == "http://10.0.2.2:18080/"
        && normalize_omnibox_input("localhost") == "http://localhost/"
        && normalize_omnibox_input("127.0.0.1:8080/status") == "http://127.0.0.1:8080/status"
        && normalize_omnibox_input("hello world") == "chrome://search?q=hello%20world";

    // 2. In-page find match counting on sample PageBlocks
    let sample_blocks = alloc::vec![
        PageBlock::Heading(1, String::from("WMOS Browser Guide")),
        PageBlock::Paragraph(String::from("Welcome to wmos Chrome daily driver on WMOS.")),
        PageBlock::Code(String::from("let os = \"wmos\";")),
        PageBlock::InfoBanner {
            title: String::from("TLS 1.3 Verified"),
            body: String::from("wmos tls banner"),
            action_url: None,
        },
    ];
    let find_ok = count_find_matches(&sample_blocks, "WMOS") == 5
        && count_find_matches_mode(&sample_blocks, "WMOS", true) == 4
        && count_find_matches(&sample_blocks, "missing-token") == 0
        && count_find_matches(&sample_blocks, "") == 0;

    // 3. Bookmark serialization/deserialization + clean persistence round-trip
    let sample_bms = alloc::vec![
        BookmarkEntry {
            title: String::from("Example\tHome"),
            url: String::from("https://example.com/"),
        },
        BookmarkEntry {
            title: String::from("Test Web"),
            url: String::from("http://10.0.2.2:18080/welcome.html"),
        },
    ];
    let serialized = serialize_bookmarks(&sample_bms);
    let parsed_mem = parse_bookmarks(&serialized);
    let mut bookmarks_ok = parsed_mem.len() == 2
        && parsed_mem[0].title == "Example Home"
        && parsed_mem[0].url == "https://example.com/"
        && parsed_mem[1].url == "http://10.0.2.2:18080/welcome.html";

    let prev_bm = fs::read(USER_BOOKMARKS_PATH);
    if save_user_bookmarks(&parsed_mem).is_ok() {
        let loaded = load_user_bookmarks();
        if loaded != parsed_mem {
            bookmarks_ok = false;
        }
    } else {
        bookmarks_ok = false;
    }

    // 4. chrome://bookmarks + chrome://downloads + chrome://search page generation
    let bm_blocks = build_bookmarks_blocks(&parsed_mem);
    let dl_blocks = build_downloads_blocks();
    let search_blocks = build_search_blocks("guide", &parsed_mem);
    let has_bm_rm = bm_blocks.iter().any(|b| {
        matches!(b, PageBlock::Link { href, .. } if href.starts_with("bookmark-rm:"))
    });
    let has_dl_heading = dl_blocks.iter().any(|b| {
        matches!(b, PageBlock::Heading(1, t) if t.contains("Downloads") || t.contains("下载"))
    });
    let has_search_https = search_blocks.iter().any(|b| {
        matches!(b, PageBlock::Link { href, .. } if href.starts_with("https://duckduckgo.com/?q="))
    });
    let downloads_ok = !bm_blocks.is_empty() && has_bm_rm && has_dl_heading && has_search_https;

    // 5. Routine keyboard shortcuts (Ctrl+T, Ctrl+W, Ctrl+L, Ctrl+F, Ctrl+D, scroll keys)
    let mut app = BrowserApp::new();
    let t_ok = app.handle_key(KeyEvent::Ctrl(b't')) && app.tabs.len() == 2;
    let w_ok = app.handle_key(KeyEvent::Ctrl(b'w')) && app.tabs.len() == 1;
    let l_ok = app.handle_key(KeyEvent::Ctrl(b'l')) && app.omnibox_focused && app.omnibox_selected;
    let f_open_ok = app.handle_key(KeyEvent::Ctrl(b'f')) && app.find_open && app.find_focused;
    let f_close_ok = app.handle_key(KeyEvent::Escape) && !app.find_open;
    let bm_url = String::from(app.active_url());
    let was_bm = app.is_bookmarked(&bm_url);
    let d_add_ok = app.handle_key(KeyEvent::Ctrl(b'd')) && app.is_bookmarked(&bm_url) != was_bm;
    let d_del_ok = app.handle_key(KeyEvent::Ctrl(b'd')) && app.is_bookmarked(&bm_url) == was_bm;
    app.omnibox_focused = false;
    app.focused_input_block = None;
    if let Some(tab) = app.tabs.get_mut(app.active_tab) {
        tab.scroll_y = 0;
        tab.content_h = 800;
        tab.viewport_h = 200;
    }
    let down_ok = app.handle_key(KeyEvent::Down) && app.tabs[app.active_tab].scroll_y == 54;
    let up_ok = app.handle_key(KeyEvent::Up) && app.tabs[app.active_tab].scroll_y == 0;
    let end_ok = app.handle_key(KeyEvent::End) && app.tabs[app.active_tab].scroll_y == 600;
    let home_ok = app.handle_key(KeyEvent::Home) && app.tabs[app.active_tab].scroll_y == 0;
    let shortcuts_ok = t_ok
        && w_ok
        && l_ok
        && f_open_ok
        && f_close_ok
        && d_add_ok
        && d_del_ok
        && down_ok
        && up_ok
        && end_ok
        && home_ok;

    // Restore original bookmark file state so selftest leaves zero dirty files.
    match prev_bm {
        Some(orig) => {
            let _ = fs::write(USER_BOOKMARKS_PATH, &orig);
        }
        None => {
            let _ = fs::remove(USER_BOOKMARKS_PATH);
        }
    }

    let ok = omnibox_ok && find_ok && bookmarks_ok && downloads_ok && shortcuts_ok;
    if ok {
        crate::serial_println!(
            "[wmos] browser_v56 selftest ok omnibox=ok find=ok bookmarks=ok downloads=ok"
        );
    } else {
        crate::serial_println!(
            "[wmos] browser_v56 selftest fail omnibox={} find={} bookmarks={} downloads={} shortcuts={}",
            omnibox_ok,
            find_ok,
            bookmarks_ok,
            downloads_ok,
            shortcuts_ok
        );
    }
    ok
}
