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
use crate::gfx::{i18n, icons, png, svg, ttf, webp_gbk};
use crate::gfx::ui::{BORDER_W, Window};
use crate::gfx::wallpaper;
use crate::gfx::web_engine::{
    self, BrowserCssEngine, BrowserCssProps, CssPositionMode, SpaComplexityReport, WebStorageStore,
};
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
const LINUX_FALLBACK_BAR_H: usize = 28;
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

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TlsSiteInfo {
    pub protocol: String,
    pub cipher: String,
    pub cert_cn: String,
    pub host_ok: bool,
    pub time_ok: bool,
    pub trust_txt: String,
    pub chain_len: usize,
    pub fingerprint_short: String,
    pub http_status: u16,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NavItem {
    pub label: String,
    pub href: String,
    pub bold: bool,
}

#[derive(Clone)]
pub struct InlineSpan {
    pub text: String,
    pub href: Option<String>,
    pub bold: bool,
    pub color: Option<Color>,
    pub icon: Option<(usize, usize, Vec<Color>, Option<Vec<u8>>)>,
}

#[derive(Clone)]
pub struct GridCard {
    pub title: String,
    pub snippet: String,
    pub href: Option<String>,
    pub thumb: Option<(usize, usize, Vec<Color>, Option<Vec<u8>>)>,
    pub bg: Option<Color>,
    pub fg: Option<Color>,
    pub border: Option<Color>,
    pub shadow: bool,
    pub gradient: Option<(Color, Color, bool)>,
}

#[derive(Clone)]
pub enum PageBlock {
    Heading(u8, String),
    Paragraph(String),
    Link { text: String, href: String },
    Code(String),
    Rule,
    Image {
        w: usize,
        h: usize,
        pixels: Vec<Color>,
        alpha: Option<Vec<u8>>,
        disp_w_hint: Option<usize>,
        disp_h_hint: Option<usize>,
        standalone_photo: bool,
        source: String,
    },
    InfoBanner { title: String, body: String, action_url: Option<String> },
    StyledCard {
        title: String,
        body: String,
        bg: Color,
        fg: Color,
        accent: Color,
        shadow: bool,
        gradient: Option<(Color, Color, bool)>,
    },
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
    NavRow {
        items: Vec<NavItem>,
        bg: Option<Color>,
        fg: Option<Color>,
        border: Option<Color>,
        sticky: bool,
        shadow: bool,
        gradient: Option<(Color, Color, bool)>,
    },
    FormRow {
        id: String,
        form_idx: usize,
        name: String,
        value: String,
        placeholder: String,
        is_password: bool,
        submit_label: String,
        submit_bg: Color,
        onclick_js: Option<String>,
    },
    RichLine {
        spans: Vec<InlineSpan>,
        align_center: bool,
    },
    CardGrid {
        cols: usize,
        cards: Vec<GridCard>,
    },
    Table {
        headers: Vec<String>,
        rows: Vec<Vec<String>>,
    },
    MediaEmbed {
        is_video: bool,
        src: String,
        title: String,
        playing: bool,
        progress_pct: u8,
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
    DismissLinuxFallback,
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
    ToggleMediaEmbed(usize),
    ScrubMediaEmbed(usize, u8),
    ToggleTlsPopover,
    ConsumeTlsPopover,
    ImageCtxSetWallpaper(usize),
    ImageCtxSavePhoto(usize),
    ImageCtxCopyUrl(String),
}

#[derive(Clone)]
struct ImageHitRegion {
    x: usize,
    y: usize,
    w: usize,
    h: usize,
    block_idx: usize,
    source: String,
}

impl ImageHitRegion {
    #[inline]
    fn contains(&self, px: usize, py: usize) -> bool {
        px >= self.x
            && px < self.x.saturating_add(self.w)
            && py >= self.y
            && py < self.y.saturating_add(self.h)
    }
}

#[derive(Clone)]
struct ImageContextMenu {
    x: usize,
    y: usize,
    block_idx: usize,
    source: String,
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
    tls_info: Option<TlsSiteInfo>,
    page_bg: Option<Color>,
    page_fg: Option<Color>,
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
            tls_info: None,
            page_bg: None,
            page_fg: None,
        }
    }

    fn can_back(&self) -> bool {
        self.history_idx > 0
    }

    fn can_forward(&self) -> bool {
        self.history_idx + 1 < self.history.len()
    }
}

/// Phase of a frame-sliced non-blocking browser navigation job.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AsyncLoadPhase {
    Idle,
    DnsResolving,
    Connecting,
    TlsHandshake,
    FetchingBody,
    DecodingSubresources,
    Complete,
    Failed,
}

/// Frame-sliced non-blocking navigation job so UI input and painting stay responsive.
#[allow(dead_code)]
#[derive(Clone, Debug)]
pub struct AsyncNavJob {
    pub url: String,
    pub canonical_url: String,
    pub tab_index: usize,
    pub phase: AsyncLoadPhase,
    pub progress_pct: u8,
    pub status_text: String,
    pub partial_headers: String,
    pub partial_body: Vec<u8>,
    pub subresource_queue: Vec<String>,
    pub subresource_fetched: usize,
    pub redirect_chain: Vec<String>,
    pub redirect_hops: u8,
    pub tick_budget: u16,
    pub error: Option<String>,
    pub method: &'static str,
    pub is_https: bool,
    pub synthetic_mode: bool,
}

impl AsyncNavJob {
    fn new(url: &str, tab_index: usize, synthetic_mode: bool) -> Self {
        let normalized = normalize_omnibox_input(url);
        let parsed = parse_url(&normalized);
        let canonical = canonical_url(&parsed);
        let is_https = matches!(parsed, ParsedUrl::Https { .. });
        let initial_phase = match parsed {
            ParsedUrl::Http { .. } | ParsedUrl::Https { .. } => AsyncLoadPhase::DnsResolving,
            ParsedUrl::File(_) | ParsedUrl::Chrome(_) => AsyncLoadPhase::FetchingBody,
        };
        let status = match initial_phase {
            AsyncLoadPhase::DnsResolving => String::from("Resolving DNS..."),
            _ => String::from("Loading resource..."),
        };
        Self {
            url: normalized,
            canonical_url: canonical.clone(),
            tab_index,
            phase: initial_phase,
            progress_pct: 5,
            status_text: status,
            partial_headers: String::new(),
            partial_body: Vec::new(),
            subresource_queue: Vec::new(),
            subresource_fetched: 0,
            redirect_chain: alloc::vec![canonical],
            redirect_hops: 0,
            tick_budget: 64,
            error: None,
            method: "GET",
            is_https,
            synthetic_mode,
        }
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
    linux_fallback_banner: Option<String>,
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
    tls_popover_open: bool,
    img_ctx_menu: Option<ImageContextMenu>,
    img_hit_regions: Vec<ImageHitRegion>,
    async_nav: Option<AsyncNavJob>,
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
            linux_fallback_banner: None,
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
            tls_popover_open: false,
            img_ctx_menu: None,
            img_hit_regions: Vec::new(),
            async_nav: None,
        };
        app.load_into_active("chrome://newtab", false);
        app.focus_omnibox();
        app
    }

    /// Starts a frame-sliced non-blocking navigation job for `url` on the active tab.
    #[allow(dead_code)]
    pub fn start_async_nav(&mut self, url: &str) {
        self.async_nav = Some(AsyncNavJob::new(url, self.active_tab, false));
    }

    /// Starts a deterministic non-blocking navigation job without issuing socket I/O.
    #[allow(dead_code)]
    pub fn start_async_nav_synthetic(&mut self, url: &str) {
        self.async_nav = Some(AsyncNavJob::new(url, self.active_tab, true));
    }

    /// Returns the current phase of any active async navigation job.
    #[allow(dead_code)]
    pub fn async_nav_phase(&self) -> AsyncLoadPhase {
        self.async_nav
            .as_ref()
            .map_or(AsyncLoadPhase::Idle, |j| j.phase)
    }

    /// Returns the active progress percent (`1..=99`) when a loading bar should be displayed.
    #[allow(dead_code)]
    pub fn active_async_progress(&self) -> Option<u8> {
        let pct = self.async_nav.as_ref()?.progress_pct;
        if pct > 0 && pct < 100 {
            Some(pct)
        } else {
            None
        }
    }

    /// Computes the `(x, y, w, h)` screen rectangle of the sleek 3px top loading progress bar.
    #[allow(dead_code)]
    pub fn async_progress_bar_rect(
        &self,
        ox: usize,
        oy: usize,
        cw: usize,
    ) -> Option<(usize, usize, usize, usize)> {
        let pct = self.active_async_progress()? as usize;
        if cw == 0 {
            return None;
        }
        let bar_h = 3usize;
        let bar_y = oy + CHROME_TOP_H.saturating_sub(bar_h);
        let bar_w = cw.saturating_mul(pct) / 100;
        let clamped_w = bar_w.max(2).min(cw);
        Some((ox, bar_y, clamped_w, bar_h))
    }

    /// Advances the active async navigation job by exactly one non-blocking slice.
    /// Returns `true` when progress or phase changed and the browser chrome should redraw.
    #[allow(dead_code)]
    pub fn poll_async_nav_tick(&mut self) -> bool {
        let Some(mut job) = self.async_nav.take() else {
            return false;
        };
        if matches!(
            job.phase,
            AsyncLoadPhase::Idle | AsyncLoadPhase::Complete | AsyncLoadPhase::Failed
        ) {
            self.async_nav = Some(job);
            return false;
        }
        if job.tick_budget == 0 {
            job.phase = AsyncLoadPhase::Failed;
            job.progress_pct = 100;
            job.status_text = String::from("Navigation tick budget exceeded");
            job.error = Some(String::from("tick budget exceeded"));
            self.async_nav = Some(job);
            return true;
        }
        job.tick_budget = job.tick_budget.saturating_sub(1);

        let mut finish_load_url: Option<String> = None;

        match job.phase {
            AsyncLoadPhase::DnsResolving => {
                if !job.synthetic_mode {
                    let parsed = parse_url(&job.url);
                    if let ParsedUrl::Http { ref host, .. } | ParsedUrl::Https { ref host, .. } =
                        parsed
                    {
                        if !host.eq_ignore_ascii_case("localhost")
                            && host != "127.0.0.1"
                            && net::parse_ipv4(host).is_none()
                        {
                            if let Err(err) = net::dns_resolve(host) {
                                job.phase = AsyncLoadPhase::Failed;
                                job.progress_pct = 100;
                                job.status_text = format!("DNS failed: {}", err);
                                job.error = Some(String::from(err));
                                self.async_nav = Some(job);
                                return true;
                            }
                        }
                    }
                }
                job.phase = AsyncLoadPhase::Connecting;
                job.progress_pct = 25;
                job.status_text = String::from("Connecting...");
            }
            AsyncLoadPhase::Connecting => {
                if job.is_https {
                    job.phase = AsyncLoadPhase::TlsHandshake;
                    job.progress_pct = 45;
                    job.status_text = String::from("TLS 1.3 handshake...");
                } else {
                    job.phase = AsyncLoadPhase::FetchingBody;
                    job.progress_pct = 55;
                    job.status_text = String::from("Fetching body...");
                }
            }
            AsyncLoadPhase::TlsHandshake => {
                job.phase = AsyncLoadPhase::FetchingBody;
                job.progress_pct = 60;
                job.status_text = String::from("Fetching encrypted body...");
            }
            AsyncLoadPhase::FetchingBody => {
                if !job.synthetic_mode {
                    let parsed = parse_url(&job.url);
                    match parsed {
                        ParsedUrl::Chrome(_) | ParsedUrl::File(_) => {
                            finish_load_url = Some(job.canonical_url.clone());
                        }
                        ParsedUrl::Http { .. } | ParsedUrl::Https { .. } => {
                            if let Some(txt) = fetch_url_text(&job.url) {
                                job.partial_body = txt.into_bytes();
                                let spa_tmp = web_engine::NativeSpaRuntime::new(
                                    web_engine::DomDocument::parse_html(
                                        core::str::from_utf8(&job.partial_body).unwrap_or(""),
                                    ),
                                );
                                job.subresource_queue = spa_tmp.extract_external_script_srcs(4);
                            }
                        }
                    }
                } else if job.subresource_queue.is_empty() {
                    job.partial_body = alloc::vec![b'o', b'k'];
                }
                job.phase = AsyncLoadPhase::DecodingSubresources;
                job.progress_pct = 82;
                job.status_text = String::from("Decoding subresources...");
            }
            AsyncLoadPhase::DecodingSubresources => {
                if let Some(next_sub) = job.subresource_queue.pop() {
                    if !job.synthetic_mode && job.subresource_fetched < 4 {
                        let abs = resolve_href(&next_sub, Some(&job.canonical_url));
                        let _ = fetch_url_text(&abs);
                    }
                    job.subresource_fetched = job.subresource_fetched.saturating_add(1);
                    job.progress_pct = job.progress_pct.saturating_add(3).min(96);
                    job.status_text = format!("Subresource {}...", job.subresource_fetched);
                } else {
                    if !job.synthetic_mode && finish_load_url.is_none() {
                        finish_load_url = Some(job.canonical_url.clone());
                    }
                    job.phase = AsyncLoadPhase::Complete;
                    job.progress_pct = 100;
                    job.status_text = String::from("Done");
                }
            }
            AsyncLoadPhase::Idle | AsyncLoadPhase::Complete | AsyncLoadPhase::Failed => {}
        }

        let target_tab = job.tab_index;
        self.async_nav = Some(job);

        if let Some(url_to_load) = finish_load_url {
            let prev_tab = self.active_tab;
            if target_tab < self.tabs.len() {
                self.active_tab = target_tab;
                self.load_into_active(&url_to_load, false);
                if prev_tab < self.tabs.len() {
                    self.active_tab = prev_tab;
                }
            }
        }
        true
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
        let target = url
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("https://qq.com/");
        let snap = crate::arch::chrome_microvm::status_snapshot();
        let has_hw_virt = snap.caps.backend != crate::arch::vmx_hw::HwVirtBackend::None;
        let has_linux_disk = snap.assets.has_kernel();
        if !has_hw_virt || !has_linux_disk {
            self.linux_chrome_mode = false;
            let msg = if native_browser_runtime_manifest_present() {
                i18n::tr(
                    "Native Engine v81 (Flex/Grid + JS/Wasm + WebGL-Q16 + WebRTC — Ready, Zero VT-x Required)",
                    "原生引擎已就绪 — Native Engine v81 (Flex/Grid + JS/Wasm + WebGL-Q16 + WebRTC — Ready, Zero VT-x Required)",
                )
            } else if !has_hw_virt && !has_linux_disk {
                i18n::tr(
                    "Native Engine v81 (Flex/Grid + JS/Wasm + WebGL-Q16 + WebRTC — Ready, Zero VT-x Required) | MicroVM optional",
                    "硬件无 VT-x 已启用原生引擎: Native Engine v81 (Flex/Grid + JS/Wasm + WebGL-Q16 + WebRTC — Ready, Zero VT-x Required)",
                )
            } else if !has_hw_virt {
                i18n::tr(
                    "Hardware VT-x/AMD-V disabled — Native Engine v81 (Flex/Grid + JS/Wasm + WebGL-Q16 + WebRTC — Ready, Zero VT-x Required)",
                    "硬件 VT-x/AMD-V 未开启 — Native Engine v81 (Flex/Grid + JS/Wasm + WebGL-Q16 + WebRTC — Ready, Zero VT-x Required)",
                )
            } else {
                i18n::tr(
                    "wmos-chromium-vm.img not mounted — Native Engine v81 (Flex/Grid + JS/Wasm + WebGL-Q16 + WebRTC — Ready, Zero VT-x Required)",
                    "未挂载 wmos-chromium-vm.img — Native Engine v81 (Flex/Grid + JS/Wasm + WebGL-Q16 + WebRTC — Ready, Zero VT-x Required)",
                )
            };
            self.linux_fallback_banner = Some(String::from(msg));
            return;
        }
        self.linux_fallback_banner = None;
        self.linux_chrome_mode = true;
        self.omnibox_focused = false;
        self.omnibox_selected = false;
        self.find_focused = false;
        self.focused_input_block = None;
        self.omnibox = String::from(target);
        self.omnibox_cursor = self.omnibox.len();
        if snap.frame_seq == 0 {
            if !snap.session_running {
                let _ = crate::arch::chrome_microvm::start_session(None);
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
                match tab.blocks.get_mut(bidx) {
                    Some(PageBlock::FormInput { value, .. })
                    | Some(PageBlock::FormRow { value, .. }) => {
                        for ch in text.chars() {
                            if ch != '\r' && ch != '\n' && value.len() + ch.len_utf8() <= 160 {
                                value.push(ch);
                            }
                        }
                        return true;
                    }
                    _ => {}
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
            match blk {
                PageBlock::FormInput {
                    id, name, value, ..
                }
                | PageBlock::FormRow {
                    id, name, value, ..
                } => {
                    if key.is_empty()
                        || id.eq_ignore_ascii_case(key)
                        || name.eq_ignore_ascii_case(key)
                    {
                        *value = String::from(new_val);
                        return true;
                    }
                }
                _ => {}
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
                .position(|b| matches!(b, PageBlock::ActionButton { .. } | PageBlock::FormRow { .. }))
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
                Some(PageBlock::FormRow {
                    onclick_js,
                    form_idx,
                    ..
                }) => (onclick_js.clone(), Some(*form_idx)),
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
                match blk {
                    PageBlock::FormInput { id, name, value, .. }
                    | PageBlock::FormRow { id, name, value, .. } => {
                        let esc = escape_js_str(value);
                        if !id.is_empty() {
                            preamble.push_str(&format!(
                                "__inputs['{}'] = '{}';\n",
                                escape_js_str(id),
                                esc
                            ));
                        }
                        if !name.is_empty() {
                            preamble.push_str(&format!(
                                "__inputs['{}'] = '{}';\n",
                                escape_js_str(name),
                                esc
                            ));
                        }
                    }
                    _ => {}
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
                shadow: false,
                gradient: None,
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
                match blk {
                    PageBlock::FormInput {
                        name,
                        id,
                        value,
                        form_idx: fi,
                        ..
                    }
                    | PageBlock::FormRow {
                        name,
                        id,
                        value,
                        form_idx: fi,
                        ..
                    } => {
                        if *fi == form_idx {
                            let key = if !name.is_empty() {
                                name.as_str()
                            } else {
                                id.as_str()
                            };
                            if !key.is_empty() {
                                kv.push((String::from(key), value.clone()));
                            }
                        }
                    }
                    _ => {}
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
                    let (title, blocks, forms, spa_rep, page_bg, page_fg) =
                        render_http_payload(&raw, &path, &body);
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
                        tab.tls_info = None;
                        tab.page_bg = page_bg;
                        tab.page_fg = page_fg;
                    }
                    self.focused_input_block = None;
                    self.tls_popover_open = false;
                    self.img_ctx_menu = None;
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
                    let (badge, tls_info) = build_tls_site_info(&resp);
                    let (title, blocks, forms, spa_rep, page_bg, page_fg) =
                        render_http_payload(&resp.final_url, &path, &resp.body);
                    if let Some(tab) = self.tabs.get_mut(self.active_tab) {
                        tab.url = resp.final_url.clone();
                        tab.title = title;
                        tab.badge = badge;
                        tab.blocks = blocks;
                        tab.forms = forms;
                        tab.is_newtab = false;
                        tab.is_version = false;
                        tab.scroll_y = 0;
                        tab.spa_report = spa_rep;
                        tab.spa_banner_dismissed = false;
                        tab.tls_info = Some(tls_info);
                        tab.page_bg = page_bg;
                        tab.page_fg = page_fg;
                    }
                    self.focused_input_block = None;
                    self.tls_popover_open = false;
                    self.img_ctx_menu = None;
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
                self.tls_popover_open = false;
                self.img_ctx_menu = None;
                self.focus_omnibox();
                return true;
            }
            KeyEvent::Ctrl(b'f') => {
                self.reader_popover_open = false;
                self.tls_popover_open = false;
                self.img_ctx_menu = None;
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
                    self.tls_popover_open = false;
                    self.img_ctx_menu = None;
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
                if self.img_ctx_menu.is_some() {
                    self.img_ctx_menu = None;
                    return true;
                }
                if self.tls_popover_open {
                    self.tls_popover_open = false;
                    return true;
                }
                if self.reader_popover_open {
                    self.reader_popover_open = false;
                    return true;
                }
                if self.linux_fallback_banner.is_some() {
                    self.linux_fallback_banner = None;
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
                            Some(PageBlock::FormInput { form_idx, .. })
                            | Some(PageBlock::FormRow { form_idx, .. }) => Some(*form_idx),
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
                        match tab.blocks.get_mut(bidx) {
                            Some(PageBlock::FormInput { value, .. })
                            | Some(PageBlock::FormRow { value, .. }) => {
                                value.pop();
                                return true;
                            }
                            _ => {}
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
                        match tab.blocks.get_mut(bidx) {
                            Some(PageBlock::FormInput { value, .. })
                            | Some(PageBlock::FormRow { value, .. }) => {
                                if value.len() < 160 {
                                    value.push(b as char);
                                }
                                return true;
                            }
                            _ => {}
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
        if self.linux_chrome_mode {
            let Some((sx, sy)) = self.map_linux_viewport_coords(win, mx, my) else {
                return false;
            };
            self.last_linux_mouse = Some((sx, sy));
            let _ = crate::arch::chrome_microvm::push_input_event(
                crate::arch::microvm_dev::SharedInputEvent::mouse_move(sx, sy),
            );
            return crate::arch::chrome_microvm::push_input_event(
                crate::arch::microvm_dev::SharedInputEvent::mouse_right(sx, sy, action),
            );
        }
        if action != 0 {
            return false;
        }
        let hit = self
            .img_hit_regions
            .iter()
            .rev()
            .find(|r| r.contains(mx, my))
            .cloned();
        if let Some(h) = hit {
            self.img_ctx_menu = Some(ImageContextMenu {
                x: mx,
                y: my,
                block_idx: h.block_idx,
                source: h.source,
            });
            self.tls_popover_open = false;
            self.reader_popover_open = false;
            return true;
        }
        if self.img_ctx_menu.is_some() {
            self.img_ctx_menu = None;
        }
        false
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

        if self.img_ctx_menu.is_some() {
            self.img_ctx_menu = None;
            return (true, BrowserAction::None);
        }

        if self.tls_popover_open {
            self.tls_popover_open = false;
            return (true, BrowserAction::None);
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
        let keeps_tls = matches!(
            target,
            ClickTarget::ToggleTlsPopover | ClickTarget::ConsumeTlsPopover
        );
        if !keeps_tls {
            self.tls_popover_open = false;
        }
        let is_img_ctx = matches!(
            target,
            ClickTarget::ImageCtxSetWallpaper(_)
                | ClickTarget::ImageCtxSavePhoto(_)
                | ClickTarget::ImageCtxCopyUrl(_)
        );
        if !is_img_ctx {
            self.img_ctx_menu = None;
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
                if self.linux_chrome_mode {
                    self.linux_chrome_mode = false;
                    self.linux_fallback_banner = None;
                    self.sync_omnibox_from_active();
                } else if self.linux_fallback_banner.is_some() {
                    self.linux_fallback_banner = None;
                } else {
                    let url = if self.omnibox.trim().is_empty() || self.omnibox.starts_with("chrome://") {
                        String::from("https://qq.com/")
                    } else {
                        self.omnibox.clone()
                    };
                    self.open_linux_chrome_mode(Some(&url));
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
            ClickTarget::DismissLinuxFallback => {
                self.linux_fallback_banner = None;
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
            ClickTarget::ToggleMediaEmbed(bidx) => {
                self.omnibox_focused = false;
                self.omnibox_selected = false;
                self.find_focused = false;
                let mut started_video: Option<bool> = None;
                if let Some(tab) = self.tabs.get_mut(self.active_tab) {
                    if let Some(PageBlock::MediaEmbed {
                        is_video,
                        playing,
                        progress_pct,
                        ..
                    }) = tab.blocks.get_mut(bidx)
                    {
                        *playing = !*playing;
                        if *playing {
                            if *progress_pct == 0 || *progress_pct >= 100 {
                                *progress_pct = 25;
                            }
                            started_video = Some(*is_video);
                        }
                    }
                }
                if let Some(is_vid) = started_video {
                    if pit::ticks() > 0 {
                        trigger_inline_media_chime(is_vid);
                    }
                }
                (true, BrowserAction::None)
            }
            ClickTarget::ScrubMediaEmbed(bidx, pct) => {
                self.omnibox_focused = false;
                self.omnibox_selected = false;
                self.find_focused = false;
                if let Some(tab) = self.tabs.get_mut(self.active_tab) {
                    if let Some(PageBlock::MediaEmbed { progress_pct, .. }) =
                        tab.blocks.get_mut(bidx)
                    {
                        *progress_pct = pct.min(100);
                    }
                }
                (true, BrowserAction::None)
            }
            ClickTarget::ToggleTlsPopover => {
                self.tls_popover_open = !self.tls_popover_open;
                self.reader_popover_open = false;
                self.img_ctx_menu = None;
                self.omnibox_focused = false;
                self.omnibox_selected = false;
                (true, BrowserAction::None)
            }
            ClickTarget::ConsumeTlsPopover => (false, BrowserAction::None),
            ClickTarget::ImageCtxSetWallpaper(bidx) => {
                self.img_ctx_menu = None;
                if let Some(saved_path) = self.save_image_block_to_album(bidx, true) {
                    (true, BrowserAction::SetWallpaper(saved_path))
                } else {
                    (true, BrowserAction::None)
                }
            }
            ClickTarget::ImageCtxSavePhoto(bidx) => {
                self.img_ctx_menu = None;
                let _ = self.save_image_block_to_album(bidx, false);
                (true, BrowserAction::None)
            }
            ClickTarget::ImageCtxCopyUrl(url) => {
                self.img_ctx_menu = None;
                clipboard::set(&url);
                (true, BrowserAction::None)
            }
        }
    }

    fn save_image_block_to_album(&self, bidx: usize, for_wallpaper: bool) -> Option<String> {
        let tab = self.tabs.get(self.active_tab)?;
        let PageBlock::Image {
            w,
            h,
            pixels,
            source,
            ..
        } = tab.blocks.get(bidx)?
        else {
            return None;
        };
        if !source.starts_with("http://")
            && !source.starts_with("https://")
            && !source.starts_with("canvas://")
            && fs::read(source).is_some()
        {
            return Some(source.clone());
        }
        let png_bytes = png::encode_png_rgb(*w, *h, pixels);
        let dst = if for_wallpaper {
            String::from("home/wmos/Pictures/chrome_wallpaper.png")
        } else {
            let raw_name = source
                .split('?')
                .next()
                .unwrap_or("")
                .rsplit('/')
                .next()
                .unwrap_or("web_image");
            let mut clean = String::new();
            for ch in raw_name.chars() {
                if ch.is_ascii_alphanumeric() || ch == '_' || ch == '-' {
                    clean.push(ch);
                } else if ch == '.' {
                    break;
                }
                if clean.len() >= 24 {
                    break;
                }
            }
            if clean.is_empty() {
                clean.push_str("chrome_saved");
            }
            format!("home/wmos/Pictures/{}.png", clean)
        };
        if fs::write(&dst, &png_bytes).is_ok() {
            crate::serial_println!(
                "[wmos] chrome img saved path={} bytes={}",
                dst,
                png_bytes.len()
            );
            Some(dst)
        } else {
            None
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
                let (badge, has_tls_info) = self
                    .tabs
                    .get(self.active_tab)
                    .map_or((UrlBadge::Local, false), |t| (t.badge, t.tls_info.is_some()));
                if badge != UrlBadge::Local || has_tls_info {
                    let has_lock = matches!(badge, UrlBadge::Https | UrlBadge::HttpsCa);
                    let badge_w = ttf::text_width_px(badge.label(), 10)
                        + 12
                        + if has_lock { 15 } else { 0 };
                    if mx >= omni_x + 4 && mx < omni_x + 4 + badge_w {
                        return Some(ClickTarget::ToggleTlsPopover);
                    }
                }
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
        self.tls_popover_open = false;
        self.img_ctx_menu = None;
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

        let loaded: LoadedPage = match &parsed {
            ParsedUrl::Chrome(page) => {
                let (route, query_str) = match page.split_once('?') {
                    Some((r, q)) => (r, q),
                    None => (page.as_str(), ""),
                };
                match route {
                    "newtab" | "" => LoadedPage {
                        title: String::from(i18n::tr("New Tab", "新标签页")),
                        badge: UrlBadge::Local,
                        blocks: Vec::new(),
                        forms: Vec::new(),
                        is_newtab: true,
                        is_version: false,
                        spa_report: SpaComplexityReport::default(),
                        tls_info: None,
                        page_bg: None,
                        page_fg: None,
                    },
                    "version" => LoadedPage {
                        title: String::from(i18n::tr("Chrome Version", "版本与兼容")),
                        badge: UrlBadge::Local,
                        blocks: build_version_blocks(screen_w, screen_h, res_tier, proxy_cfg),
                        forms: Vec::new(),
                        is_newtab: false,
                        is_version: true,
                        spa_report: SpaComplexityReport::default(),
                        tls_info: None,
                        page_bg: None,
                        page_fg: None,
                    },
                    "bookmarks" => {
                        self.user_bookmarks = load_user_bookmarks();
                        LoadedPage {
                            title: String::from(i18n::tr("Bookmarks", "书签管理")),
                            badge: UrlBadge::Local,
                            blocks: build_bookmarks_blocks(&self.user_bookmarks),
                            forms: Vec::new(),
                            is_newtab: false,
                            is_version: false,
                            spa_report: SpaComplexityReport::default(),
                            tls_info: None,
                            page_bg: None,
                            page_fg: None,
                        }
                    }
                    "downloads" => LoadedPage {
                        title: String::from(i18n::tr("Downloads", "下载管理")),
                        badge: UrlBadge::Local,
                        blocks: build_downloads_blocks(),
                        forms: Vec::new(),
                        is_newtab: false,
                        is_version: false,
                        spa_report: SpaComplexityReport::default(),
                        tls_info: None,
                        page_bg: None,
                        page_fg: None,
                    },
                    "search" => {
                        self.user_bookmarks = load_user_bookmarks();
                        let q = extract_query_param(query_str, "q").unwrap_or_default();
                        let title = if q.is_empty() {
                            String::from(i18n::tr("Search", "本地与网页搜索"))
                        } else {
                            format!("{}: {}", i18n::tr("Search", "搜索"), q)
                        };
                        LoadedPage {
                            title,
                            badge: UrlBadge::Local,
                            blocks: build_search_blocks(&q, &self.user_bookmarks),
                            forms: Vec::new(),
                            is_newtab: false,
                            is_version: false,
                            spa_report: SpaComplexityReport::default(),
                            tls_info: None,
                            page_bg: None,
                            page_fg: None,
                        }
                    }
                    "linux-vm" => {
                        let mount_req = extract_query_param(query_str, "action")
                            .map_or(false, |v| v.eq_ignore_ascii_case("mount"));
                        LoadedPage {
                            title: String::from(i18n::tr(
                                "Linux Chromium MicroVM",
                                "Linux Chromium MicroVM 扩展",
                            )),
                            badge: UrlBadge::Local,
                            blocks: build_linux_vm_blocks(mount_req),
                            forms: Vec::new(),
                            is_newtab: false,
                            is_version: false,
                            spa_report: SpaComplexityReport::default(),
                            tls_info: None,
                            page_bg: None,
                            page_fg: None,
                        }
                    }
                    other => LoadedPage {
                        title: format!("chrome://{}", other),
                        badge: UrlBadge::Local,
                        blocks: alloc::vec![
                            PageBlock::Heading(1, format!("chrome://{}", other)),
                            PageBlock::InfoBanner {
                                title: String::from(i18n::tr(
                                    "Unknown Internal Page",
                                    "未知内部页面",
                                )),
                                body: String::from(i18n::tr(
                                    "Supported internal pages: chrome://newtab, chrome://version, chrome://bookmarks, chrome://downloads, chrome://linux-vm, chrome://search?q=...",
                                    "支持的内置页面: chrome://newtab, chrome://version, chrome://bookmarks, chrome://downloads, chrome://linux-vm, chrome://search?q=...",
                                )),
                                action_url: Some(String::from("chrome://newtab")),
                            },
                        ],
                        forms: Vec::new(),
                        is_newtab: false,
                        is_version: false,
                        spa_report: SpaComplexityReport::default(),
                        tls_info: None,
                        page_bg: None,
                        page_fg: None,
                    },
                }
            }
            ParsedUrl::File(vfs_path) => {
                let (t, b, spa, page_bg, page_fg) = load_file_url(vfs_path);
                LoadedPage {
                    title: t,
                    badge: UrlBadge::File,
                    blocks: b,
                    forms: Vec::new(),
                    is_newtab: false,
                    is_version: false,
                    spa_report: spa,
                    tls_info: None,
                    page_bg,
                    page_fg,
                }
            }
            ParsedUrl::Https {
                raw,
                host,
                port,
                path,
                fallback_http,
            } => {
                if let Some((pip, pport)) = proxy_cfg {
                    let (t, b, spa, page_bg, page_fg) = load_http_via_proxy(pip, pport, raw);
                    LoadedPage {
                        title: t,
                        badge: UrlBadge::Http,
                        blocks: b,
                        forms: Vec::new(),
                        is_newtab: false,
                        is_version: false,
                        spa_report: spa,
                        tls_info: None,
                        page_bg,
                        page_fg,
                    }
                } else {
                    load_https_url(raw, host, *port, path, fallback_http)
                }
            }
            ParsedUrl::Http {
                raw,
                host,
                port,
                path,
            } => load_http_url(raw, host, *port, path, proxy_cfg),
        };

        self.focused_input_block = None;
        self.tls_popover_open = false;
        self.img_ctx_menu = None;
        if push_history {
            self.record_global_history(&canonical, &loaded.title);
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
            tab.title = loaded.title;
            tab.badge = loaded.badge;
            tab.blocks = loaded.blocks;
            tab.forms = loaded.forms;
            tab.is_newtab = loaded.is_newtab;
            tab.is_version = loaded.is_version;
            tab.scroll_y = 0;
            tab.spa_report = loaded.spa_report;
            tab.spa_banner_dismissed = false;
            tab.tls_info = loaded.tls_info;
            tab.page_bg = loaded.page_bg;
            tab.page_fg = loaded.page_fg;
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
        self.img_hit_regions.clear();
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
        let is_reader = self.reader_mode
            && !self.tabs.get(self.active_tab).map_or(true, |t| t.is_newtab);
        let (reader_bg, reader_fg, reader_muted, reader_hairline) = self.reader_theme.colors();
        let (is_web_page, tab_page_bg, tab_page_fg) = self
            .tabs
            .get(self.active_tab)
            .map(|t| {
                let web = !t.is_newtab
                    && (t.url.starts_with("http://") || t.url.starts_with("https://"));
                (web, t.page_bg, t.page_fg)
            })
            .unwrap_or((false, None, None));
        let canvas_bg = if is_reader {
            reader_bg
        } else if is_web_page {
            tab_page_bg.unwrap_or(Color::rgb(255, 255, 255))
        } else if let Some(bg) = tab_page_bg {
            bg
        } else if is_light {
            Color::rgb(255, 255, 255)
        } else {
            Color::rgb(30, 32, 38)
        };
        let page_is_light =
            (canvas_bg.r as u32 + canvas_bg.g as u32 + canvas_bg.b as u32) >= 384;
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
        } else if is_web_page {
            tab_page_fg.unwrap_or(if page_is_light {
                Color::rgb(31, 35, 40)
            } else {
                Color::rgb(236, 238, 244)
            })
        } else if let Some(fg) = tab_page_fg {
            fg
        } else if is_light {
            Color::rgb(28, 30, 34)
        } else {
            Color::rgb(236, 238, 244)
        };
        let text_muted = if is_reader {
            reader_muted
        } else if is_web_page {
            if page_is_light {
                Color::rgb(101, 109, 118)
            } else {
                Color::rgb(154, 160, 172)
            }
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
        let link_col = if is_reader {
            if page_is_light {
                Color::rgb(9, 105, 218)
            } else {
                Color::rgb(121, 192, 255)
            }
        } else if is_web_page {
            if page_is_light {
                Color::rgb(9, 105, 218)
            } else {
                Color::rgb(121, 192, 255)
            }
        } else if is_light {
            accent
        } else {
            pal.accent_bright
        };
        let hairline = if is_light {
            Color::rgb(212, 217, 226)
        } else {
            Color::rgb(62, 66, 76)
        };
        let page_hairline = if is_reader {
            reader_hairline
        } else if is_web_page {
            if page_is_light {
                Color::rgb(208, 215, 222)
            } else {
                Color::rgb(62, 66, 76)
            }
        } else {
            hairline
        };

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

            let fav_sym = tab_favicon_symbol(self.tabs[idx].badge, self.tabs[idx].url.as_str());
            let fav_col = tab_favicon_color(
                self.tabs[idx].badge,
                is_active,
                is_pinned,
                is_light,
                accent,
                chrome_muted,
            );
            let fav_y = ty + (th.saturating_sub(12)) / 2;

            if is_pinned {
                // Compact pinned tab: crisp 12px SF Symbol favicon + single initial, locked from closing
                icons::draw_sf_symbol(fb, tx + 5, fav_y, 12, fav_sym, fav_col);
                let init_ch = self.tabs[idx].title.chars().next().unwrap_or('S');
                let mut init_buf = [0u8; 4];
                let init_s = init_ch.encode_utf8(&mut init_buf);
                draw_ttf_centered(
                    fb,
                    tx + 18,
                    ty,
                    this_w.saturating_sub(20),
                    th,
                    init_s,
                    11,
                    if is_active { chrome_text } else { chrome_muted },
                );
            } else {
                icons::draw_sf_symbol(fb, tx + 8, fav_y, 12, fav_sym, fav_col);
                let close_reserve = if self.tabs.len() > 1 { 20 } else { 8 };
                let title_max = this_w.saturating_sub(26 + close_reserve);
                let title_display = truncate_tab_title(self.tabs[idx].title.as_str(), title_max);
                draw_ttf_vcenter(
                    fb,
                    tx + 24,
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
            let alpha = if enabled { 244u8 } else { 112u8 };
            let cx_q4 = ((bx + bw / 2) as i64) * 16 + 8;
            let cy_q4 = ((by + bh / 2) as i64) * 16 + 8;
            let sym_x = bx + (bw.saturating_sub(14)) / 2;
            let sym_y = by + (bh.saturating_sub(14)) / 2;
            match kind {
                0 => {
                    // Crisp SDF left chevron (<) harmonized with 14px SF stroke weight
                    fb.draw_capsule_seg_aa(cx_q4 + 30, cy_q4 - 64, cx_q4 - 38, cy_q4, 11, fg, alpha);
                    fb.draw_capsule_seg_aa(cx_q4 - 38, cy_q4, cx_q4 + 30, cy_q4 + 64, 11, fg, alpha);
                }
                1 => {
                    // Crisp SDF right chevron (>) harmonized with 14px SF stroke weight
                    fb.draw_capsule_seg_aa(cx_q4 - 30, cy_q4 - 64, cx_q4 + 38, cy_q4, 11, fg, alpha);
                    fb.draw_capsule_seg_aa(cx_q4 + 38, cy_q4, cx_q4 - 30, cy_q4 + 64, 11, fg, alpha);
                }
                2 => {
                    // Crisp Apple SF Symbol Reload (`ArrowRefresh`) optically centered in pill
                    icons::draw_sf_symbol(fb, sym_x, sym_y, 14, icons::SfSymbolKind::ArrowRefresh, fg);
                }
                _ => {
                    // Crisp Apple SF Symbol Home (`HomeOutline`) optically centered in pill
                    icons::draw_sf_symbol(fb, sym_x, sym_y, 14, icons::SfSymbolKind::HomeOutline, fg);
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
            let (badge_bg_base, badge_fg) = badge.colors(is_light);
            let badge_hov = self.hover_target == Some(ClickTarget::ToggleTlsPopover)
                || self.tls_popover_open;
            let badge_bg = if badge_hov {
                if is_light {
                    badge_bg_base.darken(12)
                } else {
                    badge_bg_base.lighten(16)
                }
            } else {
                badge_bg_base
            };
            let badge_txt = badge.label();
            let has_lock = matches!(badge, UrlBadge::Https | UrlBadge::HttpsCa);
            let lock_extra = if has_lock { 15usize } else { 0usize };
            let badge_w = ttf::text_width_px(badge_txt, 10) + 12 + lock_extra;
            let badge_h = 18usize;
            let badge_y = omni_y + (omni_h.saturating_sub(badge_h)) / 2;
            fb.fill_rounded_rect(omni_x + 4, badge_y, badge_w, badge_h, 9, badge_bg);
            if badge_hov {
                fb.draw_rounded_rect_outline_alpha(
                    omni_x + 4,
                    badge_y,
                    badge_w,
                    badge_h,
                    9,
                    badge_fg,
                    150,
                );
            }
            if has_lock {
                icons::draw_sf_symbol(
                    fb,
                    omni_x + 7,
                    badge_y + (badge_h.saturating_sub(14)) / 2,
                    14,
                    icons::SfSymbolKind::Padlock,
                    badge_fg,
                );
                draw_ttf_vcenter(
                    fb,
                    omni_x + 22,
                    badge_y,
                    badge_h,
                    badge_w.saturating_sub(20),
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
            let has_tls_info = self
                .tabs
                .get(self.active_tab)
                .and_then(|t| t.tls_info.as_ref())
                .is_some();
            if badge != UrlBadge::Local || has_tls_info {
                self.click_regions.push(ClickRegion {
                    x: omni_x + 4,
                    y: badge_y,
                    w: badge_w,
                    h: badge_h,
                    target: ClickTarget::ToggleTlsPopover,
                });
            }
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
        draw_bookmark_star_aa(
            fb,
            star_x + (24usize.saturating_sub(14)) / 2,
            omni_y + (omni_h.saturating_sub(14)) / 2,
            14,
            active_starred,
            star_col,
        );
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
        } else if self.linux_fallback_banner.is_some() {
            let base = Color::rgb(217, 119, 6);
            if linux_hov { base.lighten(18) } else { base }
        } else if linux_hov {
            nav_btn_hov
        } else {
            nav_btn_bg
        };
        let linux_fg = if self.linux_chrome_mode || self.linux_fallback_banner.is_some() {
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

        // 3a. Sleek 3px Top Async Navigation Progress Bar (0..100%)
        if let Some((px, py, pw, ph)) = self.async_progress_bar_rect(ox, oy, cw) {
            fb.fill_rect(px, py, pw, ph, accent);
            let cap_w = pw.min(18);
            let cap_x = px + pw.saturating_sub(cap_w);
            fb.fill_rect(cap_x, py, cap_w, ph, accent.lighten(42));
        }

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

        // 3b-2. Graceful Hardware VT-x / wmos-chromium-vm.img Fallback Status Pill
        // Keeps the upgraded native 2D Chrome engine active while guiding offline image setup.
        if !self.linux_chrome_mode && ch >= top_h + LINUX_FALLBACK_BAR_H + 24 {
            if let Some(fb_msg) = self.linux_fallback_banner.clone() {
                let ly = oy + top_h;
                let bar_bg = if is_light {
                    Color::rgb(255, 251, 235)
                } else {
                    Color::rgb(32, 26, 18)
                };
                let pill_tint = if is_light {
                    Color::rgb(254, 243, 199)
                } else {
                    Color::rgb(64, 44, 18)
                };
                let bdr_col = if is_light {
                    Color::rgb(245, 158, 11)
                } else {
                    Color::rgb(217, 119, 6)
                };
                let txt_col = if is_light {
                    Color::rgb(120, 53, 15)
                } else {
                    Color::rgb(254, 243, 199)
                };
                fb.fill_rect(ox, ly, cw, LINUX_FALLBACK_BAR_H, bar_bg);
                let px = ox + 6;
                let py = ly + 3;
                let pw = cw.saturating_sub(12);
                let ph = LINUX_FALLBACK_BAR_H.saturating_sub(6);
                if pw >= 80 {
                    fb.fill_rounded_rect_alpha(px, py, pw, ph, 8, pill_tint, 232);
                    fb.draw_rounded_rect_outline_alpha(px, py, pw, ph, 8, bdr_col, 185);
                    fb.draw_circle_aa_alpha(
                        (px + 12) as isize * 2,
                        (py + ph / 2) as isize * 2,
                        7,
                        bdr_col,
                        245,
                    );
                    let close_w = 18usize;
                    let close_x = px + pw.saturating_sub(close_w + 5);
                    let close_y = py + 2;
                    let close_h = ph.saturating_sub(4);
                    let close_hov = self.hover_target == Some(ClickTarget::DismissLinuxFallback);
                    if close_hov {
                        fb.fill_rounded_rect_alpha(close_x, close_y, close_w, close_h, 5, bdr_col, 70);
                    }
                    let cx = (close_x + close_w / 2) as i64;
                    let cy = (close_y + close_h / 2) as i64;
                    fb.draw_line_aa(cx - 3, cy - 3, cx + 3, cy + 3, 10, txt_col, 220);
                    fb.draw_line_aa(cx + 3, cy - 3, cx - 3, cy + 3, 10, txt_col, 220);
                    self.click_regions.push(ClickRegion {
                        x: close_x,
                        y: close_y,
                        w: close_w,
                        h: close_h,
                        target: ClickTarget::DismissLinuxFallback,
                    });
                    let msg_x = px + 22;
                    let msg_w = close_x.saturating_sub(msg_x + 6);
                    if msg_w >= 32 {
                        draw_ttf_vcenter(fb, msg_x, py, ph, msg_w, &fb_msg, 11, txt_col);
                    }
                }
                fb.draw_hline(ox, ly + LINUX_FALLBACK_BAR_H - 1, cw, hairline);
                top_h += LINUX_FALLBACK_BAR_H;
            }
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

                // Crisp Sparkles SF Symbol + banner copy
                icons::draw_sf_symbol(
                    fb,
                    pill_x + 7,
                    pill_y + (pill_h.saturating_sub(12)) / 2,
                    12,
                    icons::SfSymbolKind::Sparkles,
                    accent,
                );
                let msg_x = pill_x + 23;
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
                page_is_light,
                pal,
                text_primary,
                text_muted,
                link_col,
                page_hairline,
            );
        }

        // 5. Floating Chrome Address-Bar Site Security / TLS Popover
        if self.tls_popover_open && !self.linux_chrome_mode && cw >= 220 && ch >= CHROME_TOP_H + 110 {
            self.render_tls_popover(
                fb,
                ox,
                cw,
                nav_y + NAV_BAR_H + 4,
                omni_x + 4,
                is_light,
                chrome_text,
                chrome_muted,
                hairline,
            );
        }

        // 6. Floating Safari `Aa` Reader Appearance Popover (topmost overlay & click priority)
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

        // 7. Floating Chrome Image Right-Click Context Menu
        if !self.linux_chrome_mode && self.img_ctx_menu.is_some() {
            self.render_image_context_menu(
                fb,
                ox,
                oy,
                cw,
                ch,
                is_light,
                accent,
                chrome_text,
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
                    let bm_sym = if is_user {
                        icons::SfSymbolKind::StarOutline
                    } else if url.starts_with("https://") {
                        icons::SfSymbolKind::LockShield
                    } else if url.starts_with("http://") {
                        icons::SfSymbolKind::Globe
                    } else {
                        icons::SfSymbolKind::Sparkles
                    };
                    icons::draw_sf_symbol(fb, row_x + 4, ry + 9, 11, bm_sym, dot_col);
                    ttf::draw_str(fb, row_x + 19, ry + 3, &title, 11, fg, row_w.saturating_sub(22));
                    ttf::draw_str(fb, row_x + 19, ry + 16, &url, 10, muted, row_w.saturating_sub(22));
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
    fn render_tls_popover(
        &mut self,
        fb: &mut Framebuffer,
        ox: usize,
        cw: usize,
        pop_y: usize,
        anchor_x: usize,
        is_light: bool,
        fg: Color,
        muted: Color,
        hairline: Color,
    ) {
        let Some(tab) = self.tabs.get(self.active_tab) else {
            return;
        };
        let tls_opt = tab.tls_info.clone();
        let badge = tab.badge;
        let url_copy = tab.url.clone();

        let pop_w = 296usize.min(cw.saturating_sub(16));
        let pop_h = if tls_opt.is_some() { 174usize } else { 88usize };
        let pop_x = anchor_x.clamp(ox + 8, ox + cw.saturating_sub(pop_w + 8));

        let glass_tint = if is_light {
            Color::rgb(252, 253, 255)
        } else {
            Color::rgb(30, 33, 42)
        };
        fb.draw_soft_shadow(
            pop_x,
            pop_y,
            pop_w,
            pop_h,
            12,
            14,
            5,
            if is_light { 72 } else { 144 },
        );
        fb.draw_glass_panel(
            pop_x,
            pop_y,
            pop_w,
            pop_h,
            12,
            glass_tint,
            if is_light { 244 } else { 236 },
            hairline,
            if is_light { 190 } else { 130 },
            true,
        );

        let inner_x = pop_x + 12;
        let inner_w = pop_w.saturating_sub(24);
        let (status_col, header_txt) = match badge {
            UrlBadge::Https | UrlBadge::HttpsCa => (
                if is_light {
                    Color::rgb(6, 122, 82)
                } else {
                    Color::rgb(110, 231, 183)
                },
                i18n::tr("Connection is secure", "连接是安全的"),
            ),
            UrlBadge::TlsWarn => (
                Color::rgb(217, 48, 37),
                i18n::tr("Connection warning", "连接安全警告"),
            ),
            UrlBadge::Http => (
                Color::rgb(217, 119, 6),
                i18n::tr("Not secure (HTTP)", "未加密连接 (HTTP)"),
            ),
            UrlBadge::File => (
                Color::rgb(146, 92, 12),
                i18n::tr("Local file", "本地文件"),
            ),
            UrlBadge::Local => (
                Color::rgb(26, 115, 232),
                i18n::tr("WMOS Chrome internal page", "WMOS Chrome 内置页面"),
            ),
        };

        let mut ry = pop_y + 11;
        if matches!(badge, UrlBadge::Https | UrlBadge::HttpsCa) {
            icons::draw_sf_symbol(fb, inner_x, ry, 14, icons::SfSymbolKind::Padlock, status_col);
            ttf::draw_str(
                fb,
                inner_x + 18,
                ry,
                header_txt,
                13,
                status_col,
                inner_w.saturating_sub(18),
            );
        } else {
            ttf::draw_str(fb, inner_x, ry, header_txt, 13, status_col, inner_w);
        }
        ry += 22;
        fb.draw_hline(inner_x, ry, inner_w, hairline);
        ry += 8;

        if let Some(info) = tls_opt {
            let line1 = format!("{} | {}", info.protocol, info.cipher);
            let line2 = format!("Cert CN: {}", info.cert_cn);
            let line3 = format!(
                "Host: {}  |  Valid: {}  |  HTTP {}",
                if info.host_ok { "OK" } else { "WARN" },
                if info.time_ok { "OK" } else { "EXPIRED" },
                info.http_status
            );
            let line4 = format!("Trust: {}", info.trust_txt);
            let line5 = format!(
                "Chain: {}  |  SHA-256: {}...",
                info.chain_len, info.fingerprint_short
            );
            for (i, line) in [&line1, &line2, &line3, &line4, &line5].iter().enumerate() {
                let col = if i == 0 || i == 1 { fg } else { muted };
                ttf::draw_str(fb, inner_x, ry, line, 11, col, inner_w);
                ry += 20;
            }
            ttf::draw_str(
                fb,
                inner_x,
                ry + 2,
                i18n::tr("Click outside or Esc to close", "点击空白处或按 Esc 关闭"),
                10,
                muted,
                inner_w,
            );
        } else {
            ttf::draw_str(fb, inner_x, ry, &url_copy, 11, fg, inner_w);
            ry += 20;
            ttf::draw_str(
                fb,
                inner_x,
                ry,
                i18n::tr(
                    "No TLS certificate for this scheme.",
                    "此协议未使用 TLS 证书。",
                ),
                11,
                muted,
                inner_w,
            );
        }

        self.click_regions.push(ClickRegion {
            x: pop_x,
            y: pop_y,
            w: pop_w,
            h: pop_h,
            target: ClickTarget::ConsumeTlsPopover,
        });
    }

    #[allow(clippy::too_many_arguments)]
    fn render_image_context_menu(
        &mut self,
        fb: &mut Framebuffer,
        ox: usize,
        oy: usize,
        cw: usize,
        ch: usize,
        is_light: bool,
        accent: Color,
        fg: Color,
        hairline: Color,
    ) {
        let Some(menu) = self.img_ctx_menu.clone() else {
            return;
        };
        let menu_w = 168usize.min(cw.saturating_sub(12));
        let item_h = 26usize;
        let menu_h = item_h * 3 + 12;
        let mx = menu
            .x
            .clamp(ox + 6, ox + cw.saturating_sub(menu_w + 6));
        let my = menu
            .y
            .clamp(oy + CHROME_TOP_H + 4, oy + ch.saturating_sub(menu_h + 6));

        let panel_bg = if is_light {
            Color::rgb(252, 253, 255)
        } else {
            Color::rgb(34, 37, 46)
        };
        fb.draw_soft_shadow(
            mx,
            my,
            menu_w,
            menu_h,
            10,
            12,
            4,
            if is_light { 70 } else { 140 },
        );
        fb.draw_glass_panel(
            mx,
            my,
            menu_w,
            menu_h,
            10,
            panel_bg,
            if is_light { 246 } else { 238 },
            hairline,
            190,
            true,
        );

        let items: [(&str, ClickTarget); 3] = [
            (
                i18n::tr("Set as Wallpaper", "设为桌面壁纸"),
                ClickTarget::ImageCtxSetWallpaper(menu.block_idx),
            ),
            (
                i18n::tr("Save Image to Album", "保存图片到相册"),
                ClickTarget::ImageCtxSavePhoto(menu.block_idx),
            ),
            (
                i18n::tr("Copy Image Link", "复制图片链接"),
                ClickTarget::ImageCtxCopyUrl(menu.source),
            ),
        ];

        for (i, (label, target)) in items.into_iter().enumerate() {
            let iy = my + 6 + i * item_h;
            let hov = self.hover_target == Some(target.clone());
            if hov {
                fb.fill_rounded_rect(mx + 5, iy + 1, menu_w.saturating_sub(10), item_h - 2, 6, accent);
            }
            draw_ttf_vcenter(
                fb,
                mx + 12,
                iy,
                item_h,
                menu_w.saturating_sub(24),
                label,
                12,
                if hov { color::WHITE } else { fg },
            );
            self.click_regions.push(ClickRegion {
                x: mx + 5,
                y: iy,
                w: menu_w.saturating_sub(10),
                h: item_h,
                target,
            });
        }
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
                i18n::tr(
                    "2. Build offline image: python tools/wmos_build_chromium_vm.py --build",
                    "2. 运行 python tools/wmos_build_chromium_vm.py --build 构建 wmos-chromium-vm.img",
                ),
                12,
                text_muted,
                card_w.saturating_sub(32),
            );
            ttf::draw_str(
                fb,
                card_x + 16,
                card_y + 86,
                i18n::tr(
                    "3. Attach dist/wmos-chromium-vm.img or copy assets to /disk/linux/",
                    "3. 挂载 dist/wmos-chromium-vm.img 或将 vmlinuz + initramfs 放入 /disk/linux/",
                ),
                12,
                text_muted,
                card_w.saturating_sub(32),
            );
            if card_h >= 126 {
                let v81_col = if is_light {
                    Color::rgb(5, 150, 105)
                } else {
                    Color::rgb(110, 231, 183)
                };
                ttf::draw_str(
                    fb,
                    card_x + 16,
                    card_y + 108,
                    NATIVE_ENGINE_V81_READY_LABEL,
                    11,
                    v81_col,
                    card_w.saturating_sub(32),
                );
            }
        }
        if footer_h > 0 {
            let fy = vp_y + vp_h.saturating_sub(footer_h);
            fb.fill_rect(vp_x, fy, vp_w, footer_h, strip_bg);
            fb.draw_hline(vp_x, fy, vp_w, hairline);
            let hint = i18n::tr(
                "Offline Setup: Enable VT-x/SVM, run python tools/wmos_build_chromium_vm.py --build -> dist/wmos-chromium-vm.img (/disk/linux/).",
                "离线部署: 开启 VT-x/SVM，运行 python tools/wmos_build_chromium_vm.py --build 生成 wmos-chromium-vm.img 并放入 /disk/linux/。",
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
        let wordmark_w = ttf::text_width_px("WMOS Chrome", 26);
        let emblem_sz = 28usize;
        let emblem_gap = 10usize;
        let total_logo_w = emblem_sz + emblem_gap + wordmark_w;
        let logo_x0 = vp_x + vp_w.saturating_sub(total_logo_w) / 2;
        if let Some(sy) = content_to_screen(vp_y, cursor_y, scroll_y, 30, clip_top, clip_bot) {
            draw_portal_brand_medallion(fb, logo_x0, sy, emblem_sz);
            let mut lx = logo_x0 + emblem_sz + emblem_gap;
            for &(ch, col) in &wordmark {
                let mut buf = [0u8; 4];
                let s = ch.encode_utf8(&mut buf);
                if ch == ' ' {
                    lx += ttf::text_width_px(" ", 26);
                } else {
                    let adv = ttf::draw_str(fb, lx, sy + 1, s, 26, col, vp_w);
                    lx += adv.max(1);
                }
            }
        }
        cursor_y += 36;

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

        // 2x2 Quick Shortcut Tiles with soft elevation, SF Symbol badges & hover states
        let tiles: [(&str, &str, &str, Color, icons::SfSymbolKind); 4] = [
            (
                "Test Web",
                "测试网页 (HTTP)",
                "http://10.0.2.2:18080/welcome.html",
                pal.accent,
                icons::SfSymbolKind::Globe,
            ),
            (
                "4K Photo",
                "4K 高清相片预览",
                "file:///home/wmos/Pictures/sequoia_4k.jpg",
                Color::rgb(52, 168, 83),
                icons::SfSymbolKind::Sparkles,
            ),
            (
                "CN Guide",
                "中文使用指南",
                "file:///home/wmos/Documents/cn_guide.txt",
                Color::rgb(245, 166, 12),
                icons::SfSymbolKind::HomeOutline,
            ),
            (
                "Version & Compat",
                "版本与跨平台兼容",
                "chrome://version",
                Color::rgb(234, 67, 53),
                icons::SfSymbolKind::CpuChip,
            ),
        ];

        let grid_w = vp_w.saturating_sub(48).clamp(200, 456);
        let grid_x = vp_x + vp_w.saturating_sub(grid_w) / 2;
        let gap = 14usize;
        let card_w = (grid_w.saturating_sub(gap)) / 2;
        let card_h = 56usize;

        for (i, &(en, zh, url, accent, sym)) in tiles.iter().enumerate() {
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
                let bx = cx + 10;
                let by = sy + (card_h.saturating_sub(28)) / 2;
                fb.fill_rounded_rect_alpha(bx, by, 28, 28, 8, accent, if is_light { 34 } else { 48 });
                fb.draw_rounded_rect_outline_alpha(bx, by, 28, 28, 8, accent, 110);
                icons::draw_sf_symbol(
                    fb,
                    bx + 6,
                    by + 6,
                    16,
                    sym,
                    if is_light { accent } else { accent.lighten(42) },
                );
                let title = i18n::tr(en, zh);
                ttf::draw_str(
                    fb,
                    cx + 46,
                    sy + 11,
                    title,
                    13,
                    text_primary,
                    card_w.saturating_sub(54),
                );
                ttf::draw_str(
                    fb,
                    cx + 46,
                    sy + 32,
                    url,
                    11,
                    text_muted,
                    card_w.saturating_sub(54),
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
        let mut pinned_sticky_nav: Option<(
            Vec<NavItem>,
            Color,
            Color,
            Color,
            Option<(Color, Color, bool)>,
            Vec<Vec<(usize, usize, usize)>>,
            u16,
            usize,
            usize,
            usize,
        )> = None;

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
                        1 if is_light => text_primary,
                        1 => pal.accent,
                        _ => text_primary,
                    };
                    if level == 1 {
                        cy += 6;
                    }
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
                        cy += 3;
                        if let Some(sy) =
                            content_to_screen(vp_y, cy, tab_scroll, 2, clip_top, clip_bot)
                        {
                            fb.draw_hline(content_x, sy, content_w, hairline);
                        }
                        cy += 11;
                    } else {
                        cy += 6;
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
                    alpha,
                    disp_w_hint,
                    disp_h_hint,
                    standalone_photo,
                    source,
                } => {
                    let (disp_w, disp_h) = resolve_image_display_size(
                        w,
                        h,
                        disp_w_hint,
                        disp_h_hint,
                        standalone_photo,
                        content_w,
                    );
                    if standalone_photo {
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
                                fb.fill_rect(
                                    content_x,
                                    vis_top,
                                    frame_w,
                                    vis_bot - vis_top,
                                    frame_bg,
                                );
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
                                alpha.as_deref(),
                                clip_top,
                                clip_bot,
                            );
                            if vis_bot > vis_top {
                                self.img_hit_regions.push(ImageHitRegion {
                                    x: content_x + 3,
                                    y: vis_top,
                                    w: disp_w,
                                    h: vis_bot - vis_top,
                                    block_idx: idx,
                                    source: source.clone(),
                                });
                            }
                        }
                        cy += frame_h + 10;

                        // Explicit [Set as Wallpaper] / [设为桌面壁纸] action pill ONLY for standalone photos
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
                            draw_ttf_centered(
                                fb,
                                content_x,
                                sy,
                                btn_w,
                                btn_h,
                                btn_label,
                                12,
                                color::WHITE,
                            );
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
                                draw_ttf_vcenter(
                                    fb, src_x, sy, btn_h, src_max, &source, 11, text_muted,
                                );
                            }
                        }
                        cy += btn_h + 12;
                    } else {
                        // Clean Chrome webpage <img>: direct alpha-blended render, zero frame/button/URL chrome!
                        let screen_top = (vp_y as isize) + (cy as isize) - (tab_scroll as isize);
                        let screen_bot = screen_top + (disp_h as isize);
                        if screen_bot > clip_top as isize && screen_top < clip_bot as isize {
                            if screen_top >= clip_top as isize
                                && screen_bot <= clip_bot as isize
                                && is_wmos_portal_brand_orb(&source, disp_w, disp_h, w, h, &pixels)
                            {
                                // Cleanly re-composite the `wmos.test` portal badge as an inset
                                // analytical SDF circular medallion so raw PNG halos never clip.
                                decorate_portal_brand_orb(
                                    fb,
                                    content_x,
                                    screen_top as usize,
                                    disp_w,
                                    disp_h,
                                );
                            } else {
                                blit_image_clipped(
                                    fb,
                                    content_x,
                                    screen_top,
                                    disp_w,
                                    disp_h,
                                    w,
                                    h,
                                    &pixels,
                                    alpha.as_deref(),
                                    clip_top,
                                    clip_bot,
                                );
                            }
                            let vis_top = screen_top.max(clip_top as isize) as usize;
                            let vis_bot = screen_bot.min(clip_bot as isize) as usize;
                            if vis_bot > vis_top {
                                self.img_hit_regions.push(ImageHitRegion {
                                    x: content_x,
                                    y: vis_top,
                                    w: disp_w,
                                    h: vis_bot - vis_top,
                                    block_idx: idx,
                                    source,
                                });
                            }
                        }
                        cy += disp_h + 8;
                    }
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
                    shadow,
                    gradient,
                } => {
                    let inner_w = content_w.saturating_sub(24);
                    let mut body_lines = Vec::new();
                    for raw_l in body.lines() {
                        body_lines.extend(wrap_text_px(raw_l, inner_w, p_px));
                    }
                    let has_title = !title.is_empty();
                    let title_step = scale_px(20, zoom_pct);
                    let box_h = 12 + if has_title { title_step } else { 0 } + body_lines.len() * card_step + 8;
                    draw_clipped_styled_box(
                        fb,
                        content_x,
                        vp_y,
                        cy,
                        tab_scroll,
                        content_w,
                        box_h,
                        bg,
                        accent,
                        shadow,
                        gradient,
                        is_light,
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
                PageBlock::NavRow {
                    items,
                    bg,
                    fg,
                    border,
                    sticky,
                    shadow,
                    gradient,
                } => {
                    let nav_px = scale_u16(13, zoom_pct);
                    let row_h = (nav_px as usize) + 10;
                    let pad_x = 10usize;
                    let pad_y = 6usize;
                    let inner_w = content_w.saturating_sub(pad_x * 2);
                    let rows = layout_nav_rows(&items, inner_w, nav_px);
                    let box_h = pad_y * 2
                        + rows.len().max(1) * row_h
                        + rows.len().saturating_sub(1) * 4;
                    let bar_bg = bg.unwrap_or(if is_light {
                        Color::rgb(246, 248, 250)
                    } else {
                        Color::rgb(36, 40, 48)
                    });
                    let bar_bdr = border.unwrap_or(hairline);
                    let item_fg_base = fg.unwrap_or(if is_light {
                        Color::rgb(31, 35, 40)
                    } else {
                        Color::rgb(236, 238, 244)
                    });
                    let should_pin = sticky
                        && !reader_mode
                        && pinned_sticky_nav.is_none()
                        && tab_scroll > cy
                        && box_h + 12 <= vp_h;
                    if should_pin {
                        let saved_match_cursor = match_cursor;
                        if !find_q.is_empty() {
                            for row in &rows {
                                for &(item_idx, _, _) in row {
                                    match_cursor +=
                                        count_occurrences_opt(&items[item_idx].label, &find_q, find_cs);
                                }
                            }
                        }
                        pinned_sticky_nav = Some((
                            items,
                            bar_bg,
                            item_fg_base,
                            bar_bdr,
                            gradient,
                            rows,
                            nav_px,
                            row_h,
                            box_h,
                            saved_match_cursor,
                        ));
                    } else {
                        draw_clipped_styled_box(
                            fb,
                            content_x,
                            vp_y,
                            cy,
                            tab_scroll,
                            content_w,
                            box_h,
                            bar_bg,
                            bar_bdr,
                            shadow,
                            gradient,
                            is_light,
                            clip_top,
                            clip_bot,
                        );
                        let mut ry = cy + pad_y;
                        for row in &rows {
                            if let Some(sy) =
                                content_to_screen(vp_y, ry, tab_scroll, row_h, clip_top, clip_bot)
                            {
                                for &(item_idx, x_off, item_w) in row {
                                    let item = &items[item_idx];
                                    let ix = content_x + pad_x + x_off;
                                    let target = ClickTarget::Navigate(item.href.clone());
                                    let hov = self.hover_target == Some(target.clone());
                                    if hov {
                                        let hov_bg = if is_light {
                                            Color::rgb(232, 240, 254)
                                        } else {
                                            Color::rgb(52, 60, 76)
                                        };
                                        fb.fill_rounded_rect(ix, sy, item_w, row_h, 6, hov_bg);
                                    }
                                    let col = if hov { link_col } else { item_fg_base };
                                    let ty = sy + (row_h.saturating_sub(nav_px as usize)) / 2;
                                    draw_line_with_find_highlights(
                                        fb,
                                        ix + 6,
                                        ty,
                                        item_w.saturating_sub(10),
                                        &item.label,
                                        nav_px,
                                        col,
                                        item.bold,
                                        &find_q,
                                        find_cs,
                                        find_target_idx,
                                        &mut match_cursor,
                                    );
                                    if hov {
                                        let lw = ttf::text_width_px(&item.label, nav_px)
                                            .min(item_w.saturating_sub(12));
                                        fb.fill_rect_alpha(
                                            ix + 6,
                                            ty + nav_px as usize + 1,
                                            lw,
                                            1,
                                            link_col,
                                            230,
                                        );
                                    }
                                    self.click_regions.push(ClickRegion {
                                        x: ix,
                                        y: sy,
                                        w: item_w,
                                        h: row_h,
                                        target,
                                    });
                                }
                            } else if !find_q.is_empty() {
                                for &(item_idx, _, _) in row {
                                    match_cursor +=
                                        count_occurrences_opt(&items[item_idx].label, &find_q, find_cs);
                                }
                            }
                            ry += row_h + 4;
                        }
                    }
                    cy += box_h + 10;
                }
                PageBlock::FormRow {
                    placeholder,
                    value,
                    is_password,
                    submit_label,
                    submit_bg,
                    ..
                } => {
                    let row_h = scale_px(32, zoom_pct);
                    let gap = 8usize;
                    let btn_w = (ttf::text_width_px(&submit_label, p_px) + 26)
                        .clamp(56, (content_w / 3).max(56));
                    let input_w = content_w
                        .saturating_sub(btn_w + gap)
                        .min(460)
                        .max(80)
                        .min(content_w.saturating_sub(btn_w + gap).max(40));
                    let is_foc = self.focused_input_block == Some(idx);
                    let inp_bg = if is_light {
                        color::WHITE
                    } else {
                        Color::rgb(24, 28, 38)
                    };
                    let inp_bdr = if is_foc { pal.accent } else { hairline };
                    if let Some(sy) =
                        content_to_screen(vp_y, cy, tab_scroll, row_h, clip_top, clip_bot)
                    {
                        fb.fill_rounded_rect(content_x, sy, input_w, row_h, 7, inp_bg);
                        fb.draw_rounded_rect_outline(content_x, sy, input_w, row_h, 7, inp_bdr);
                        if is_foc && input_w > 4 && row_h > 4 {
                            fb.draw_rounded_rect_outline_alpha(
                                content_x + 1,
                                sy + 1,
                                input_w - 2,
                                row_h - 2,
                                6,
                                pal.accent,
                                160,
                            );
                        }
                        if value.is_empty() {
                            let ph = if placeholder.is_empty() {
                                i18n::tr("Search or type...", "请输入内容...")
                            } else {
                                placeholder.as_str()
                            };
                            draw_ttf_vcenter(
                                fb,
                                content_x + 10,
                                sy,
                                row_h,
                                input_w.saturating_sub(20),
                                ph,
                                p_px,
                                text_muted,
                            );
                            if is_foc {
                                fb.fill_rect(
                                    content_x + 10,
                                    sy + row_h.saturating_sub(16) / 2,
                                    2,
                                    16,
                                    pal.accent,
                                );
                            }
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
                                row_h,
                                input_w.saturating_sub(20),
                                &shown,
                                p_px,
                                text_primary,
                            );
                            if is_foc {
                                let cx = content_x + 10 + adv.min(input_w.saturating_sub(22));
                                fb.fill_rect(
                                    cx,
                                    sy + row_h.saturating_sub(16) / 2,
                                    2,
                                    16,
                                    pal.accent,
                                );
                            }
                        }
                        self.click_regions.push(ClickRegion {
                            x: content_x,
                            y: sy,
                            w: input_w,
                            h: row_h,
                            target: ClickTarget::FocusInput(idx),
                        });

                        let bx = content_x + input_w + gap;
                        let btn_target = ClickTarget::ClickButton(idx);
                        let hov = self.hover_target == Some(btn_target.clone());
                        fb.fill_rounded_rect(
                            bx,
                            sy,
                            btn_w,
                            row_h,
                            7,
                            if hov {
                                submit_bg.lighten(20)
                            } else {
                                submit_bg
                            },
                        );
                        draw_ttf_centered(
                            fb,
                            bx,
                            sy,
                            btn_w,
                            row_h,
                            &submit_label,
                            p_px,
                            color::WHITE,
                        );
                        self.click_regions.push(ClickRegion {
                            x: bx,
                            y: sy,
                            w: btn_w,
                            h: row_h,
                            target: btn_target,
                        });
                    }
                    cy += row_h + 10;
                }
                PageBlock::RichLine {
                    spans,
                    align_center,
                } => {
                    let vlines = layout_rich_lines(&spans, content_w, p_px, align_center);
                    for (_, line_h, items) in &vlines {
                        let step_h = (*line_h).max(p_step);
                        if let Some(sy) =
                            content_to_screen(vp_y, cy, tab_scroll, step_h, clip_top, clip_bot)
                        {
                            for item in items {
                                let sx = content_x + item.x;
                                if let Some(sidx) = item.icon_span_idx {
                                    if let Some((iw, ih, ref px, ref al)) = spans[sidx].icon {
                                        let iy = sy
                                            + step_h.saturating_sub(item.h) / 2;
                                        blit_image_clipped(
                                            fb,
                                            sx,
                                            iy as isize,
                                            item.w,
                                            item.h,
                                            iw,
                                            ih,
                                            px,
                                            al.as_deref(),
                                            clip_top,
                                            clip_bot,
                                        );
                                    }
                                } else {
                                    let ty = sy + step_h.saturating_sub(p_px as usize) / 2;
                                    if let Some(ref href) = item.href {
                                        let target = ClickTarget::Navigate(href.clone());
                                        let hov = self.hover_target == Some(target.clone());
                                        let fg = item.color.unwrap_or(if hov {
                                            link_col.lighten(20)
                                        } else {
                                            link_col
                                        });
                                        draw_line_with_find_highlights(
                                            fb,
                                            sx,
                                            ty,
                                            item.w + 2,
                                            &item.text,
                                            p_px,
                                            fg,
                                            item.bold,
                                            &find_q,
                                            find_cs,
                                            find_target_idx,
                                            &mut match_cursor,
                                        );
                                        fb.fill_rect_alpha(
                                            sx,
                                            ty + p_px as usize + 1,
                                            item.w,
                                            1,
                                            fg,
                                            if hov { 255 } else { 170 },
                                        );
                                        self.click_regions.push(ClickRegion {
                                            x: sx,
                                            y: sy,
                                            w: item.w.max(12),
                                            h: step_h,
                                            target,
                                        });
                                    } else {
                                        let fg = item.color.unwrap_or(text_primary);
                                        draw_line_with_find_highlights(
                                            fb,
                                            sx,
                                            ty,
                                            item.w + 2,
                                            &item.text,
                                            p_px,
                                            fg,
                                            item.bold,
                                            &find_q,
                                            find_cs,
                                            find_target_idx,
                                            &mut match_cursor,
                                        );
                                    }
                                }
                            }
                        } else if !find_q.is_empty() {
                            for item in items {
                                if item.icon_span_idx.is_none() {
                                    match_cursor +=
                                        count_occurrences_opt(&item.text, &find_q, find_cs);
                                }
                            }
                        }
                        cy += step_h;
                    }
                    cy += p_gap;
                }
                PageBlock::CardGrid { cols, cards } => {
                    if !cards.is_empty() {
                        let gap = 12usize;
                        let eff_cols = cols
                            .clamp(1, 4)
                            .min((content_w / 150).max(1))
                            .min(cards.len().max(1));
                        let title_px = scale_u16(14, zoom_pct);
                        let snip_px = scale_u16(12, zoom_pct);
                        let t_step = scale_px(18, zoom_pct);
                        let s_step = scale_px(16, zoom_pct);
                        for chunk in cards.chunks(eff_cols) {
                            let (row_h, rects, measured) = measure_card_grid_row(
                                content_w, eff_cols, gap, chunk, title_px, snip_px, t_step, s_step,
                            );
                            for (ci, card) in chunk.iter().enumerate() {
                                let rect = rects[ci];
                                let (ref t_lines, ref s_lines, thumb_dims) = measured[ci];
                                let cx = content_x + rect.x;
                                let card_target = card
                                    .href
                                    .as_ref()
                                    .map(|h| ClickTarget::Navigate(h.clone()));
                                let is_hov = card_target
                                    .as_ref()
                                    .map_or(false, |t| self.hover_target.as_ref() == Some(t));
                                let card_bg = card.bg.unwrap_or(if is_light {
                                    if is_hov {
                                        Color::rgb(246, 249, 255)
                                    } else {
                                        Color::rgb(255, 255, 255)
                                    }
                                } else if is_hov {
                                    pal.surface_alt.lighten(12)
                                } else {
                                    pal.surface_alt
                                });
                                let card_bdr = if is_hov {
                                    link_col
                                } else {
                                    card.border.unwrap_or(hairline)
                                };
                                let card_fg = card.fg.unwrap_or(text_primary);
                                let card_muted = if card.fg.is_some() {
                                    card_fg
                                } else {
                                    text_muted
                                };

                                draw_clipped_styled_box(
                                    fb,
                                    cx,
                                    vp_y,
                                    cy,
                                    tab_scroll,
                                    rect.w,
                                    rect.h,
                                    card_bg,
                                    card_bdr,
                                    card.shadow,
                                    card.gradient,
                                    is_light,
                                    clip_top,
                                    clip_bot,
                                );

                                let screen_top =
                                    (vp_y as isize) + (cy as isize) - (tab_scroll as isize);
                                let screen_bot = screen_top + (rect.h as isize);
                                if let Some(ref target) = card_target {
                                    if screen_bot > clip_top as isize
                                        && screen_top < clip_bot as isize
                                    {
                                        let vis_top = screen_top.max(clip_top as isize) as usize;
                                        let vis_bot = screen_bot.min(clip_bot as isize) as usize;
                                        if vis_bot > vis_top {
                                            self.click_regions.push(ClickRegion {
                                                x: cx,
                                                y: vis_top,
                                                w: rect.w,
                                                h: vis_bot - vis_top,
                                                target: target.clone(),
                                            });
                                        }
                                    }
                                }

                                let inner_x = cx + 10;
                                let inner_w = rect.w.saturating_sub(20);
                                let mut cur_y = cy + 10;
                                if let Some((dw, dh)) = thumb_dims {
                                    if let Some((iw, ih, ref px, ref al)) = card.thumb {
                                        let ty = (vp_y as isize) + (cur_y as isize)
                                            - (tab_scroll as isize);
                                        blit_image_clipped(
                                            fb,
                                            inner_x,
                                            ty,
                                            dw,
                                            dh,
                                            iw,
                                            ih,
                                            px,
                                            al.as_deref(),
                                            clip_top,
                                            clip_bot,
                                        );
                                    }
                                    cur_y += dh + 6;
                                }
                                for line in t_lines {
                                    if let Some(sy) = content_to_screen(
                                        vp_y,
                                        cur_y,
                                        tab_scroll,
                                        title_px as usize + 2,
                                        clip_top,
                                        clip_bot,
                                    ) {
                                        draw_line_with_find_highlights(
                                            fb,
                                            inner_x,
                                            sy,
                                            inner_w,
                                            line,
                                            title_px,
                                            if card.href.is_some() && is_hov {
                                                link_col
                                            } else {
                                                card_fg
                                            },
                                            true,
                                            &find_q,
                                            find_cs,
                                            find_target_idx,
                                            &mut match_cursor,
                                        );
                                    } else if !find_q.is_empty() {
                                        match_cursor +=
                                            count_occurrences_opt(line, &find_q, find_cs);
                                    }
                                    cur_y += t_step;
                                }
                                if !t_lines.is_empty() && !s_lines.is_empty() {
                                    cur_y += 3;
                                }
                                for line in s_lines {
                                    if let Some(sy) = content_to_screen(
                                        vp_y,
                                        cur_y,
                                        tab_scroll,
                                        snip_px as usize + 2,
                                        clip_top,
                                        clip_bot,
                                    ) {
                                        draw_line_with_find_highlights(
                                            fb,
                                            inner_x,
                                            sy,
                                            inner_w,
                                            line,
                                            snip_px,
                                            card_muted,
                                            false,
                                            &find_q,
                                            find_cs,
                                            find_target_idx,
                                            &mut match_cursor,
                                        );
                                    } else if !find_q.is_empty() {
                                        match_cursor +=
                                            count_occurrences_opt(line, &find_q, find_cs);
                                    }
                                    cur_y += s_step;
                                }
                            }
                            cy += row_h + gap;
                        }
                    }
                }
                PageBlock::Table { headers, rows } => {
                    let cell_px = scale_u16(12, zoom_pct);
                    let cell_step = scale_px(16, zoom_pct);
                    let ncols = headers
                        .len()
                        .max(rows.iter().map(|r| r.len()).max().unwrap_or(0))
                        .clamp(1, 8);
                    let col_rects = layout_grid(content_w, ncols, 24, 0, ncols);
                    let hdr_bg = if is_light {
                        Color::rgb(246, 248, 250)
                    } else {
                        Color::rgb(42, 46, 56)
                    };
                    let zebra_bg = if is_light {
                        Color::rgb(250, 251, 252)
                    } else {
                        Color::rgb(34, 38, 46)
                    };
                    let row_bg_even = if is_light {
                        Color::rgb(255, 255, 255)
                    } else {
                        Color::rgb(28, 31, 38)
                    };

                    if !headers.is_empty() {
                        let (row_h, wrapped_cells) =
                            measure_table_row(&headers, &col_rects, cell_px, cell_step);
                        draw_clipped_box(
                            fb,
                            content_x,
                            vp_y,
                            cy,
                            tab_scroll,
                            content_w,
                            row_h,
                            hdr_bg,
                            hairline,
                            clip_top,
                            clip_bot,
                        );
                        for (ci, lines) in wrapped_cells.iter().enumerate() {
                            let r = col_rects[ci];
                            if ci > 0 {
                                draw_clipped_bar(
                                    fb,
                                    content_x + r.x,
                                    vp_y,
                                    cy,
                                    tab_scroll,
                                    1,
                                    row_h,
                                    hairline,
                                    clip_top,
                                    clip_bot,
                                );
                            }
                            let mut ly = cy + 6;
                            for line in lines {
                                if let Some(sy) = content_to_screen(
                                    vp_y,
                                    ly,
                                    tab_scroll,
                                    cell_px as usize + 2,
                                    clip_top,
                                    clip_bot,
                                ) {
                                    draw_line_with_find_highlights(
                                        fb,
                                        content_x + r.x + 6,
                                        sy,
                                        r.w.saturating_sub(12),
                                        line,
                                        cell_px,
                                        text_primary,
                                        true,
                                        &find_q,
                                        find_cs,
                                        find_target_idx,
                                        &mut match_cursor,
                                    );
                                } else if !find_q.is_empty() {
                                    match_cursor += count_occurrences_opt(line, &find_q, find_cs);
                                }
                                ly += cell_step;
                            }
                        }
                        cy += row_h;
                    }
                    for (ri, row) in rows.iter().enumerate() {
                        let (row_h, wrapped_cells) =
                            measure_table_row(row, &col_rects, cell_px, cell_step);
                        let bg = if ri % 2 == 1 { zebra_bg } else { row_bg_even };
                        draw_clipped_box(
                            fb,
                            content_x,
                            vp_y,
                            cy,
                            tab_scroll,
                            content_w,
                            row_h,
                            bg,
                            hairline,
                            clip_top,
                            clip_bot,
                        );
                        for (ci, lines) in wrapped_cells.iter().enumerate() {
                            let r = col_rects[ci];
                            if ci > 0 {
                                draw_clipped_bar(
                                    fb,
                                    content_x + r.x,
                                    vp_y,
                                    cy,
                                    tab_scroll,
                                    1,
                                    row_h,
                                    hairline,
                                    clip_top,
                                    clip_bot,
                                );
                            }
                            let mut ly = cy + 6;
                            for line in lines {
                                if let Some(sy) = content_to_screen(
                                    vp_y,
                                    ly,
                                    tab_scroll,
                                    cell_px as usize + 2,
                                    clip_top,
                                    clip_bot,
                                ) {
                                    draw_line_with_find_highlights(
                                        fb,
                                        content_x + r.x + 6,
                                        sy,
                                        r.w.saturating_sub(12),
                                        line,
                                        cell_px,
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
                                ly += cell_step;
                            }
                        }
                        cy += row_h;
                    }
                    cy += 10;
                }
                PageBlock::MediaEmbed {
                    is_video,
                    src,
                    title,
                    playing,
                    progress_pct,
                } => {
                    let (card_w, stage_h, box_h) = media_embed_dims(is_video, content_w, zoom_pct);
                    if let Some(sy) =
                        content_to_screen(vp_y, cy, tab_scroll, box_h, clip_top, clip_bot)
                    {
                        let open_lbl = "在影音播放器打开";
                        let open_target = media_handoff_target(&src);
                        let open_hov = self.hover_target == Some(open_target.clone());
                        let play_target = ClickTarget::ToggleMediaEmbed(idx);
                        let play_hov = self.hover_target == Some(play_target.clone());
                        let badge_txt = if is_video { "HTML5 VIDEO" } else { "HTML5 AUDIO" };
                        let pct_clamped = progress_pct.min(100) as usize;

                        if is_video {
                            fb.draw_soft_shadow(
                                content_x,
                                sy,
                                card_w,
                                box_h,
                                10,
                                10,
                                3,
                                if is_light { 62 } else { 128 },
                            );
                            fb.fill_rounded_gradient_v(
                                content_x,
                                sy,
                                card_w,
                                box_h,
                                10,
                                Color::rgb(15, 20, 32),
                                Color::rgb(24, 32, 48),
                            );
                            fb.draw_rounded_rect_outline(
                                content_x,
                                sy,
                                card_w,
                                box_h,
                                10,
                                Color::rgb(56, 70, 96),
                            );

                            // Format badge pill (top-left)
                            let bdg_w = ttf::text_width_px(badge_txt, 10) + 14;
                            fb.fill_rounded_rect(
                                content_x + 10,
                                sy + 10,
                                bdg_w,
                                18,
                                7,
                                Color::rgb(37, 99, 235),
                            );
                            draw_ttf_centered(
                                fb,
                                content_x + 10,
                                sy + 10,
                                bdg_w,
                                18,
                                badge_txt,
                                10,
                                color::WHITE,
                            );

                            // Open in Media Player button (top-right)
                            let open_w = (ttf::text_width_px(open_lbl, 11) + 16)
                                .min(card_w.saturating_sub(bdg_w + 28));
                            if open_w >= 48 {
                                let ox_btn = content_x + card_w.saturating_sub(open_w + 10);
                                let obg = if open_hov {
                                    Color::rgb(59, 130, 246)
                                } else {
                                    Color::rgb(38, 52, 78)
                                };
                                fb.fill_rounded_rect(ox_btn, sy + 9, open_w, 20, 7, obg);
                                fb.draw_rounded_rect_outline(
                                    ox_btn,
                                    sy + 9,
                                    open_w,
                                    20,
                                    7,
                                    Color::rgb(96, 165, 250),
                                );
                                draw_ttf_centered(
                                    fb,
                                    ox_btn,
                                    sy + 9,
                                    open_w,
                                    20,
                                    open_lbl,
                                    11,
                                    color::WHITE,
                                );
                                self.click_regions.push(ClickRegion {
                                    x: ox_btn,
                                    y: sy + 9,
                                    w: open_w,
                                    h: 20,
                                    target: open_target,
                                });
                            }

                            // Center 16:9 cinema Play/Pause medallion
                            let mcx = content_x + card_w / 2;
                            let mcy = sy + stage_h / 2 + 4;
                            fb.draw_circle_aa_alpha(
                                (mcx as isize) * 2,
                                (mcy as isize) * 2,
                                44,
                                if play_hov {
                                    Color::rgb(37, 99, 235)
                                } else {
                                    Color::rgb(15, 23, 42)
                                },
                                216,
                            );
                            fb.draw_ring_aa(
                                (mcx as isize) * 2,
                                (mcy as isize) * 2,
                                44,
                                40,
                                Color::rgb(147, 197, 253),
                                210,
                            );
                            draw_play_pause_glyph(fb, mcx, mcy, playing, color::WHITE);
                            self.click_regions.push(ClickRegion {
                                x: mcx.saturating_sub(24),
                                y: mcy.saturating_sub(24),
                                w: 48,
                                h: 48,
                                target: play_target.clone(),
                            });

                            // Bottom cinema control bar
                            let ctrl_y = sy + stage_h;
                            let ctrl_h = box_h.saturating_sub(stage_h);
                            fb.draw_hline(
                                content_x + 1,
                                ctrl_y,
                                card_w.saturating_sub(2),
                                Color::rgb(45, 58, 82),
                            );
                            let pbx = content_x + 10;
                            let pby = ctrl_y + ctrl_h.saturating_sub(22) / 2;
                            fb.fill_rounded_rect(
                                pbx,
                                pby,
                                24,
                                22,
                                6,
                                if play_hov {
                                    Color::rgb(59, 130, 246)
                                } else {
                                    Color::rgb(37, 99, 235)
                                },
                            );
                            draw_play_pause_glyph(fb, pbx + 12, pby + 11, playing, color::WHITE);
                            self.click_regions.push(ClickRegion {
                                x: pbx,
                                y: pby,
                                w: 24,
                                h: 22,
                                target: play_target,
                            });

                            // Title + interactive progress scrubber
                            let sc_x = pbx + 32;
                            let sc_w = card_w.saturating_sub(52);
                            if sc_w >= 48 {
                                let title_y = ctrl_y + 3;
                                draw_line_with_find_highlights(
                                    fb,
                                    sc_x,
                                    title_y,
                                    sc_w,
                                    &title,
                                    11,
                                    Color::rgb(226, 232, 240),
                                    false,
                                    &find_q,
                                    find_cs,
                                    find_target_idx,
                                    &mut match_cursor,
                                );
                                let bar_y = ctrl_y + ctrl_h.saturating_sub(11);
                                fb.fill_rounded_rect(
                                    sc_x,
                                    bar_y,
                                    sc_w,
                                    6,
                                    3,
                                    Color::rgb(51, 65, 85),
                                );
                                let fill_w = ((sc_w * pct_clamped) / 100).clamp(4, sc_w);
                                fb.fill_rounded_rect(
                                    sc_x,
                                    bar_y,
                                    fill_w,
                                    6,
                                    3,
                                    Color::rgb(56, 189, 248),
                                );
                                let knob_x = sc_x + fill_w.min(sc_w.saturating_sub(2));
                                fb.draw_circle_aa(
                                    (knob_x as isize) * 2,
                                    ((bar_y + 3) as isize) * 2,
                                    10,
                                    color::WHITE,
                                );
                                let seg_w = (sc_w / 5).max(1);
                                for seg in 0..5usize {
                                    let sx_seg = sc_x + seg * seg_w;
                                    let sw_seg = if seg == 4 {
                                        (sc_x + sc_w).saturating_sub(sx_seg)
                                    } else {
                                        seg_w
                                    };
                                    let pct_val = (seg as u8) * 20 + 15;
                                    self.click_regions.push(ClickRegion {
                                        x: sx_seg,
                                        y: bar_y.saturating_sub(4),
                                        w: sw_seg,
                                        h: 14,
                                        target: ClickTarget::ScrubMediaEmbed(idx, pct_val),
                                    });
                                }
                            }
                        } else {
                            // Compact Chrome HTML5 Audio Pill Bar
                            fb.draw_soft_shadow(
                                content_x,
                                sy,
                                card_w,
                                box_h,
                                14,
                                8,
                                2,
                                if is_light { 48 } else { 110 },
                            );
                            fb.fill_rounded_gradient_v(
                                content_x,
                                sy,
                                card_w,
                                box_h,
                                14,
                                Color::rgb(24, 30, 44),
                                Color::rgb(34, 42, 60),
                            );
                            fb.draw_rounded_rect_outline(
                                content_x,
                                sy,
                                card_w,
                                box_h,
                                14,
                                Color::rgb(64, 78, 106),
                            );

                            let pbx = content_x + 12;
                            let pby = sy + box_h.saturating_sub(30) / 2;
                            fb.fill_rounded_rect(
                                pbx,
                                pby,
                                30,
                                30,
                                15,
                                if play_hov {
                                    Color::rgb(52, 211, 153)
                                } else {
                                    Color::rgb(16, 185, 129)
                                },
                            );
                            draw_play_pause_glyph(fb, pbx + 15, pby + 15, playing, color::WHITE);
                            self.click_regions.push(ClickRegion {
                                x: pbx,
                                y: pby,
                                w: 30,
                                h: 30,
                                target: play_target,
                            });

                            let open_w = (ttf::text_width_px(open_lbl, 11) + 14)
                                .min(card_w / 3 + 24);
                            let ox_btn = content_x + card_w.saturating_sub(open_w + 10);
                            let oy_btn = sy + box_h.saturating_sub(22) / 2;
                            if open_w >= 48 {
                                fb.fill_rounded_rect(
                                    ox_btn,
                                    oy_btn,
                                    open_w,
                                    22,
                                    8,
                                    if open_hov {
                                        Color::rgb(59, 130, 246)
                                    } else {
                                        Color::rgb(42, 56, 82)
                                    },
                                );
                                draw_ttf_centered(
                                    fb,
                                    ox_btn,
                                    oy_btn,
                                    open_w,
                                    22,
                                    open_lbl,
                                    11,
                                    color::WHITE,
                                );
                                self.click_regions.push(ClickRegion {
                                    x: ox_btn,
                                    y: oy_btn,
                                    w: open_w,
                                    h: 22,
                                    target: open_target,
                                });
                            }

                            let mid_x = pbx + 40;
                            let mid_w = ox_btn.saturating_sub(mid_x + 10);
                            if mid_w >= 48 {
                                let bdg_w = ttf::text_width_px(badge_txt, 10) + 10;
                                fb.fill_rounded_rect(
                                    mid_x,
                                    sy + 8,
                                    bdg_w.min(mid_w),
                                    16,
                                    5,
                                    Color::rgb(6, 95, 70),
                                );
                                draw_ttf_centered(
                                    fb,
                                    mid_x,
                                    sy + 8,
                                    bdg_w.min(mid_w),
                                    16,
                                    badge_txt,
                                    10,
                                    Color::rgb(167, 243, 208),
                                );
                                let tx_x = mid_x + bdg_w + 6;
                                if mid_x + mid_w > tx_x + 12 {
                                    draw_line_with_find_highlights(
                                        fb,
                                        tx_x,
                                        sy + 9,
                                        (mid_x + mid_w).saturating_sub(tx_x),
                                        &title,
                                        11,
                                        Color::rgb(226, 232, 240),
                                        false,
                                        &find_q,
                                        find_cs,
                                        find_target_idx,
                                        &mut match_cursor,
                                    );
                                }
                                let bar_y = sy + box_h.saturating_sub(14);
                                fb.fill_rounded_rect(
                                    mid_x,
                                    bar_y,
                                    mid_w,
                                    6,
                                    3,
                                    Color::rgb(51, 65, 85),
                                );
                                let fill_w = ((mid_w * pct_clamped) / 100).clamp(4, mid_w);
                                fb.fill_rounded_rect(
                                    mid_x,
                                    bar_y,
                                    fill_w,
                                    6,
                                    3,
                                    Color::rgb(52, 211, 153),
                                );
                                let seg_w = (mid_w / 5).max(1);
                                for seg in 0..5usize {
                                    let sx_seg = mid_x + seg * seg_w;
                                    let sw_seg = if seg == 4 {
                                        (mid_x + mid_w).saturating_sub(sx_seg)
                                    } else {
                                        seg_w
                                    };
                                    let pct_val = (seg as u8) * 20 + 15;
                                    self.click_regions.push(ClickRegion {
                                        x: sx_seg,
                                        y: bar_y.saturating_sub(4),
                                        w: sw_seg,
                                        h: 14,
                                        target: ClickTarget::ScrubMediaEmbed(idx, pct_val),
                                    });
                                }
                            }
                        }
                    } else if !find_q.is_empty() {
                        match_cursor += count_occurrences_opt(&title, &find_q, find_cs);
                    }
                    cy += box_h + 10;
                }
            }
        }

        // Pinned Sticky / Fixed Top NavRow overlay (stays cleanly pinned at viewport top while scrolling)
        if let Some((
            items,
            bar_bg,
            item_fg_base,
            bar_bdr,
            gradient,
            rows,
            nav_px,
            row_h,
            box_h,
            mut pin_match_cursor,
        )) = pinned_sticky_nav
        {
            let pin_y = vp_y + 2;
            fb.draw_soft_shadow(
                content_x,
                pin_y,
                content_w,
                box_h,
                6,
                9,
                3,
                if is_light { 62 } else { 132 },
            );
            if let Some((c0, c1, horiz)) = gradient {
                fill_gradient_rounded(fb, content_x, pin_y, content_w, box_h, 6, c0, c1, horiz);
            } else {
                fb.fill_rounded_rect(content_x, pin_y, content_w, box_h, 6, bar_bg);
            }
            fb.draw_rounded_rect_outline(content_x, pin_y, content_w, box_h, 6, bar_bdr);
            let pad_x = 10usize;
            let mut ry = pin_y + 6;
            for row in &rows {
                if ry + row_h <= clip_bot {
                    for &(item_idx, x_off, item_w) in row {
                        let item = &items[item_idx];
                        let ix = content_x + pad_x + x_off;
                        let target = ClickTarget::Navigate(item.href.clone());
                        let hov = self.hover_target == Some(target.clone());
                        if hov {
                            let hov_bg = if is_light {
                                Color::rgb(232, 240, 254)
                            } else {
                                Color::rgb(52, 60, 76)
                            };
                            fb.fill_rounded_rect(ix, ry, item_w, row_h, 6, hov_bg);
                        }
                        let col = if hov { link_col } else { item_fg_base };
                        let ty = ry + (row_h.saturating_sub(nav_px as usize)) / 2;
                        draw_line_with_find_highlights(
                            fb,
                            ix + 6,
                            ty,
                            item_w.saturating_sub(10),
                            &item.label,
                            nav_px,
                            col,
                            item.bold,
                            &find_q,
                            find_cs,
                            find_target_idx,
                            &mut pin_match_cursor,
                        );
                        self.click_regions.push(ClickRegion {
                            x: ix,
                            y: ry,
                            w: item_w,
                            h: row_h,
                            target,
                        });
                    }
                }
                ry += row_h + 4;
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
fn fill_gradient_rounded(
    fb: &mut Framebuffer,
    x: usize,
    y: usize,
    w: usize,
    h: usize,
    radius: usize,
    c0: Color,
    c1: Color,
    horizontal: bool,
) {
    if w == 0 || h == 0 {
        return;
    }
    if !horizontal {
        fb.fill_rounded_gradient_v(x, y, w, h, radius, c0, c1);
        return;
    }
    // Horizontal blend inside rounded box: base rounded fill + interior column ramp
    fb.fill_rounded_rect(x, y, w, h, radius, c0);
    let r = radius.min(w / 2).min(h / 2);
    let denom = w.saturating_sub(1).max(1);
    for col_off in 0..w {
        let t = ((col_off * 255) / denom).min(255) as u8;
        let col = c1.blend(c0, t);
        let inset = if col_off < r {
            r - col_off
        } else if col_off + r >= w {
            col_off + r + 1 - w
        } else {
            0
        };
        let y0 = y + inset;
        let seg_h = h.saturating_sub(inset * 2);
        if seg_h > 0 {
            fb.fill_rect(x + col_off, y0, 1, seg_h, col);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_clipped_styled_box(
    fb: &mut Framebuffer,
    x: usize,
    vp_y: usize,
    content_y: usize,
    scroll_y: usize,
    w: usize,
    h: usize,
    fill: Color,
    border: Color,
    shadow: bool,
    gradient: Option<(Color, Color, bool)>,
    is_light: bool,
    clip_top: usize,
    clip_bot: usize,
) {
    let top = (vp_y as isize) + (content_y as isize) - (scroll_y as isize);
    let bot = top + (h as isize);
    if bot <= clip_top as isize || top >= clip_bot as isize {
        return;
    }
    if top >= clip_top as isize && bot <= clip_bot as isize {
        let ty = top as usize;
        if shadow {
            fb.draw_soft_shadow(x, ty, w, h, 6, 9, 3, if is_light { 58 } else { 124 });
        }
        if let Some((c0, c1, horiz)) = gradient {
            fill_gradient_rounded(fb, x, ty, w, h, 6, c0, c1, horiz);
        } else {
            fb.fill_rounded_rect(x, ty, w, h, 6, fill);
        }
        fb.draw_rounded_rect_outline(x, ty, w, h, 6, border);
    } else {
        let fill_eff = gradient.map_or(fill, |(c0, c1, _)| c0.blend(c1, 128));
        draw_clipped_box(
            fb, x, vp_y, content_y, scroll_y, w, h, fill_eff, border, clip_top, clip_bot,
        );
    }
}

fn draw_play_pause_glyph(fb: &mut Framebuffer, cx: usize, cy: usize, playing: bool, col: Color) {
    if playing {
        // Twin crisp pause bars
        fb.fill_rounded_rect(cx.saturating_sub(5), cy.saturating_sub(5), 3, 10, 1, col);
        fb.fill_rounded_rect(cx + 2, cy.saturating_sub(5), 3, 10, 1, col);
    } else {
        // Crisp Play right-pointing triangle
        let x0 = cx.saturating_sub(3);
        for dy in -5isize..=5isize {
            let span = (6 - dy.abs()).max(1) as usize;
            let py = (cy as isize + dy).max(0) as usize;
            fb.fill_rect(x0, py, span, 1, col);
        }
    }
}

fn media_embed_dims(is_video: bool, content_w: usize, zoom_pct: u16) -> (usize, usize, usize) {
    let card_w = content_w.min(480).max(160);
    if is_video {
        let stage_h = ((card_w * 9) / 16).clamp(96, 236);
        let ctrl_h = scale_px(38, zoom_pct);
        (card_w, stage_h, stage_h + ctrl_h)
    } else {
        let pill_h = scale_px(54, zoom_pct);
        (card_w, 0, pill_h)
    }
}

fn media_handoff_target(src: &str) -> ClickTarget {
    let s = src.trim();
    if let Some(rest) = s.strip_prefix("file:///") {
        ClickTarget::OpenFile(String::from(rest))
    } else if let Some(rest) = s.strip_prefix("file://") {
        ClickTarget::OpenFile(String::from(rest.trim_start_matches('/')))
    } else if s.starts_with("http://") || s.starts_with("https://") {
        ClickTarget::Navigate(String::from(s))
    } else if !s.is_empty() {
        ClickTarget::OpenFile(String::from(s.trim_start_matches('/')))
    } else {
        ClickTarget::OpenFile(String::from("home/wmos/Videos"))
    }
}

fn trigger_inline_media_chime(is_video: bool) {
    let frames = 1200usize; // 25 ms @ 48 kHz, pure-integer non-blocking mixer overlay
    let (f1, f2) = if is_video { (523usize, 659usize) } else { (440usize, 554usize) };
    let mut pcm = Vec::with_capacity(frames);
    for i in 0..frames {
        let env = if i < 120 {
            (i * 100) / 120
        } else {
            ((frames - i) * 100) / (frames - 120)
        } as i32;
        let p1 = (i * f1 * 4) / 48_000;
        let r1 = ((i * f1 * 4) % 48_000) as i32;
        let w1 = match p1 % 4 {
            0 => (r1 * 8_000) / 48_000,
            1 => 8_000 - (r1 * 8_000) / 48_000,
            2 => -(r1 * 8_000) / 48_000,
            _ => -8_000 + (r1 * 8_000) / 48_000,
        };
        let p2 = (i * f2 * 4) / 48_000;
        let r2 = ((i * f2 * 4) % 48_000) as i32;
        let w2 = match p2 % 4 {
            0 => (r2 * 6_000) / 48_000,
            1 => 6_000 - (r2 * 6_000) / 48_000,
            2 => -(r2 * 6_000) / 48_000,
            _ => -6_000 + (r2 * 6_000) / 48_000,
        };
        let sample = (((w1 + w2) * env) / 100).clamp(-32_000, 32_000) as i16;
        pcm.push(sample);
    }
    let _ = crate::drivers::audio::mix_channel_play(pcm, 48_000, 1, 55);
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
    alpha: Option<&[u8]>,
    clip_top: usize,
    clip_bot: usize,
) {
    let needed = img_w.saturating_mul(img_h);
    if dw == 0 || dh == 0 || img_w == 0 || img_h == 0 || pixels.len() < needed {
        return;
    }
    let alpha_valid = alpha.filter(|a| a.len() >= needed);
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
        if let Some(a_buf) = alpha_valid {
            for px_off in 0..draw_w {
                let sx = (((px_off as u64) * (img_w as u64)) / (dw as u64))
                    .min((img_w - 1) as u64) as usize;
                let a = a_buf[row_off + sx];
                if a == 0 {
                    continue;
                } else if a == 255 {
                    fb.put_pixel(dx + px_off, py, pixels[row_off + sx]);
                } else {
                    fb.blend_pixel(dx + px_off, py, pixels[row_off + sx], a);
                }
            }
        } else {
            for px_off in 0..draw_w {
                let sx = (((px_off as u64) * (img_w as u64)) / (dw as u64))
                    .min((img_w - 1) as u64) as usize;
                fb.put_pixel(dx + px_off, py, pixels[row_off + sx]);
            }
        }
    }
}

fn resolve_image_display_size(
    w: usize,
    h: usize,
    disp_w_hint: Option<usize>,
    disp_h_hint: Option<usize>,
    standalone_photo: bool,
    content_w: usize,
) -> (usize, usize) {
    if standalone_photo {
        return fit_aspect(w, h, content_w.min(420), MAX_PREVIEW_H);
    }
    let nat_w = w.max(1);
    let nat_h = h.max(1);
    let (target_w, target_h) = match (disp_w_hint, disp_h_hint) {
        (Some(hw), Some(hh)) if hw > 0 && hh > 0 => (hw, hh),
        (Some(hw), None) if hw > 0 => {
            let hh = (((nat_h as u64) * (hw as u64)) / (nat_w as u64)).max(1) as usize;
            (hw, hh)
        }
        (None, Some(hh)) if hh > 0 => {
            let hw = (((nat_w as u64) * (hh as u64)) / (nat_h as u64)).max(1) as usize;
            (hw, hh)
        }
        _ => (nat_w, nat_h),
    };
    fit_aspect(target_w, target_h, content_w.min(640).max(16), 360)
}

struct PositionedSpan {
    x: usize,
    w: usize,
    h: usize,
    text: String,
    href: Option<String>,
    bold: bool,
    color: Option<Color>,
    icon_span_idx: Option<usize>,
}

fn layout_nav_rows(items: &[NavItem], inner_w: usize, px_sz: u16) -> Vec<Vec<(usize, usize, usize)>> {
    let mut rows: Vec<Vec<(usize, usize, usize)>> = Vec::new();
    let mut cur_row: Vec<(usize, usize, usize)> = Vec::new();
    let mut cur_x = 0usize;
    let gap = 6usize;
    let max_w = inner_w.max(48);

    for (idx, item) in items.iter().enumerate() {
        let pill_w = (ttf::text_width_px(&item.label, px_sz) + 12).min(max_w);
        if cur_x > 0 && cur_x + pill_w > max_w {
            rows.push(cur_row);
            cur_row = Vec::new();
            cur_x = 0;
        }
        cur_row.push((idx, cur_x, pill_w));
        cur_x += pill_w + gap;
    }
    if !cur_row.is_empty() {
        rows.push(cur_row);
    }
    rows
}

fn layout_rich_lines(
    spans: &[InlineSpan],
    max_w: usize,
    px_sz: u16,
    align_center: bool,
) -> Vec<(usize, usize, Vec<PositionedSpan>)> {
    let lim = max_w.max(32);
    let base_h = (px_sz as usize) + 6;
    let mut out: Vec<(usize, usize, Vec<PositionedSpan>)> = Vec::new();
    let mut cur_items: Vec<PositionedSpan> = Vec::new();
    let mut cur_x = 0usize;
    let mut cur_h = base_h;
    let mut ch_buf = [0u8; 4];

    for (sidx, span) in spans.iter().enumerate() {
        if let Some((iw, ih, _, _)) = span.icon {
            let (dw, dh) = fit_aspect(iw, ih, 32, 28);
            if cur_x > 0 && cur_x + dw > lim {
                out.push((cur_x, cur_h, cur_items));
                cur_items = Vec::new();
                cur_x = 0;
                cur_h = base_h;
            }
            cur_items.push(PositionedSpan {
                x: cur_x,
                w: dw,
                h: dh,
                text: String::new(),
                href: span.href.clone(),
                bold: false,
                color: None,
                icon_span_idx: Some(sidx),
            });
            cur_x += dw + 4;
            cur_h = cur_h.max(dh + 2);
            continue;
        }

        if span.text.is_empty() {
            continue;
        }
        let mut seg = String::new();
        let mut seg_w = 0usize;
        let mut seg_start_x = cur_x;

        for ch in span.text.chars() {
            if ch == '\r' {
                continue;
            }
            if ch == '\n' {
                if !seg.is_empty() {
                    cur_items.push(PositionedSpan {
                        x: seg_start_x,
                        w: seg_w,
                        h: base_h,
                        text: seg,
                        href: span.href.clone(),
                        bold: span.bold,
                        color: span.color,
                        icon_span_idx: None,
                    });
                    seg = String::new();
                    seg_w = 0;
                }
                out.push((cur_x, cur_h, cur_items));
                cur_items = Vec::new();
                cur_x = 0;
                seg_start_x = 0;
                cur_h = base_h;
                continue;
            }
            let cw = ttf::text_width_px(ch.encode_utf8(&mut ch_buf), px_sz);
            if cur_x + cw > lim && (cur_x > 0 || !seg.is_empty()) {
                if !seg.is_empty() {
                    if ch != ' ' && (ch as u32) <= 0x7E {
                        if let Some(sp_idx) = seg.rfind(' ') {
                            if sp_idx > 0 {
                                let tail = String::from(&seg[sp_idx + 1..]);
                                seg.truncate(sp_idx);
                                let trim_w = ttf::text_width_px(&seg, px_sz);
                                cur_items.push(PositionedSpan {
                                    x: seg_start_x,
                                    w: trim_w,
                                    h: base_h,
                                    text: seg,
                                    href: span.href.clone(),
                                    bold: span.bold,
                                    color: span.color,
                                    icon_span_idx: None,
                                });
                                out.push((seg_start_x + trim_w, cur_h, cur_items));
                                cur_items = Vec::new();
                                cur_h = base_h;
                                seg = tail;
                                seg.push(ch);
                                seg_start_x = 0;
                                seg_w = ttf::text_width_px(&seg, px_sz);
                                cur_x = seg_w;
                                continue;
                            }
                        }
                    }
                    cur_items.push(PositionedSpan {
                        x: seg_start_x,
                        w: seg_w,
                        h: base_h,
                        text: seg,
                        href: span.href.clone(),
                        bold: span.bold,
                        color: span.color,
                        icon_span_idx: None,
                    });
                    seg = String::new();
                    seg_w = 0;
                }
                out.push((cur_x, cur_h, cur_items));
                cur_items = Vec::new();
                cur_x = 0;
                seg_start_x = 0;
                cur_h = base_h;
                if ch == ' ' {
                    continue;
                }
            }
            seg.push(ch);
            seg_w += cw;
            cur_x += cw;
        }
        if !seg.is_empty() {
            cur_items.push(PositionedSpan {
                x: seg_start_x,
                w: seg_w,
                h: base_h,
                text: seg,
                href: span.href.clone(),
                bold: span.bold,
                color: span.color,
                icon_span_idx: None,
            });
        }
    }

    if !cur_items.is_empty() {
        out.push((cur_x, cur_h, cur_items));
    }

    if align_center {
        for (line_w, _, items) in &mut out {
            let shift = lim.saturating_sub(*line_w) / 2;
            for item in items {
                item.x += shift;
            }
        }
    }
    out
}

#[allow(clippy::too_many_arguments)]
fn measure_card_grid_row(
    content_w: usize,
    eff_cols: usize,
    gap: usize,
    chunk: &[GridCard],
    title_px: u16,
    snip_px: u16,
    t_step: usize,
    s_step: usize,
) -> (
    usize,
    Vec<LayoutRect>,
    Vec<(Vec<String>, Vec<String>, Option<(usize, usize)>)>,
) {
    let probe_rects = layout_grid(content_w, eff_cols, 100, gap, chunk.len());
    let mut measured = Vec::with_capacity(chunk.len());
    let mut max_h = 56usize;

    for (i, card) in chunk.iter().enumerate() {
        let inner_w = probe_rects[i].w.saturating_sub(20).max(24);
        let thumb_dims = card.thumb.as_ref().map(|(iw, ih, _, _)| {
            fit_aspect(*iw, *ih, inner_w.min(220), 110)
        });
        let mut t_lines = if card.title.is_empty() {
            Vec::new()
        } else {
            wrap_text_px(&card.title, inner_w, title_px)
        };
        if t_lines.len() > 2 {
            t_lines.truncate(2);
        }
        let mut s_lines = if card.snippet.is_empty() {
            Vec::new()
        } else {
            wrap_text_px(&card.snippet, inner_w, snip_px)
        };
        if s_lines.len() > 3 {
            s_lines.truncate(3);
        }
        let thumb_h = thumb_dims.map_or(0, |(_, dh)| dh + 6);
        let mid_gap = if !t_lines.is_empty() && !s_lines.is_empty() {
            3
        } else {
            0
        };
        let card_h = 20 + thumb_h + t_lines.len() * t_step + mid_gap + s_lines.len() * s_step;
        if card_h > max_h {
            max_h = card_h;
        }
        measured.push((t_lines, s_lines, thumb_dims));
    }

    let rects = layout_grid(content_w, eff_cols, max_h, gap, chunk.len());
    (max_h, rects, measured)
}

fn measure_table_row(
    cells: &[String],
    col_rects: &[LayoutRect],
    cell_px: u16,
    cell_step: usize,
) -> (usize, Vec<Vec<String>>) {
    let ncols = col_rects.len();
    let mut wrapped = Vec::with_capacity(ncols);
    let mut max_lines = 1usize;
    for ci in 0..ncols {
        let cell_txt = cells.get(ci).map(|s| s.as_str()).unwrap_or("");
        let cw = col_rects[ci].w.saturating_sub(12).max(16);
        let mut lines = if cell_txt.is_empty() {
            alloc::vec![String::new()]
        } else {
            wrap_text_px(cell_txt, cw, cell_px)
        };
        if lines.len() > 3 {
            lines.truncate(3);
        }
        if lines.len() > max_lines {
            max_lines = lines.len();
        }
        wrapped.push(lines);
    }
    let row_h = (max_lines * cell_step + 12).max(26);
    (row_h, wrapped)
}

#[allow(dead_code)]
fn compute_total_content_height(
    blocks: &[PageBlock],
    content_w: usize,
    reader_mode: bool,
    zoom_pct: u16,
) -> usize {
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
                cy += wrap_text_px(text, content_w, px_sz).len() * step;
                cy += if *level == 1 { 9 } else { 5 };
            }
            PageBlock::Paragraph(text) => {
                cy += wrap_text_px(text, content_w, p_px).len() * p_step + p_gap;
            }
            PageBlock::Link { text, href } => {
                if href.starts_with("bookmark-rm:") {
                    cy += 28;
                } else {
                    cy += wrap_text_px(text, content_w, p_px).len() * link_step + 4;
                }
            }
            PageBlock::Code(text) => {
                let code_w = content_w.saturating_sub(16);
                let mut nlines = 0usize;
                for raw_line in text.lines() {
                    nlines += wrap_text_px(raw_line, code_w, code_px).len().max(1);
                }
                cy += nlines.max(1) * code_step + 22;
            }
            PageBlock::Rule => cy += 12,
            PageBlock::Image {
                w,
                h,
                disp_w_hint,
                disp_h_hint,
                standalone_photo,
                ..
            } => {
                let (_, disp_h) = resolve_image_display_size(
                    *w,
                    *h,
                    *disp_w_hint,
                    *disp_h_hint,
                    *standalone_photo,
                    content_w,
                );
                if *standalone_photo {
                    cy += disp_h + 6 + 10 + 24 + 12;
                } else {
                    cy += disp_h + 8;
                }
            }
            PageBlock::InfoBanner {
                body, action_url, ..
            } => {
                let inner_w = content_w.saturating_sub(24);
                let mut nlines = 0usize;
                for raw_l in body.lines() {
                    nlines += wrap_text_px(raw_l, inner_w, p_px).len();
                }
                let box_h = 10
                    + title_step
                    + nlines * card_step
                    + if action_url.is_some() { 32 } else { 10 };
                cy += box_h + 10;
            }
            PageBlock::StyledCard { title, body, .. } => {
                let inner_w = content_w.saturating_sub(24);
                let mut nlines = 0usize;
                for raw_l in body.lines() {
                    nlines += wrap_text_px(raw_l, inner_w, p_px).len();
                }
                let box_h = 12
                    + if !title.is_empty() { title_step } else { 0 }
                    + nlines * card_step
                    + 8;
                cy += box_h + 8;
            }
            PageBlock::FormInput { .. } => cy += 36,
            PageBlock::ActionButton { .. } => cy += 38,
            PageBlock::NavRow { items, .. } => {
                let nav_px = scale_u16(13, zoom_pct);
                let row_h = (nav_px as usize) + 10;
                let rows = layout_nav_rows(items, content_w.saturating_sub(20), nav_px);
                let box_h = 12 + rows.len().max(1) * row_h + rows.len().saturating_sub(1) * 4;
                cy += box_h + 10;
            }
            PageBlock::FormRow { .. } => {
                cy += scale_px(32, zoom_pct) + 10;
            }
            PageBlock::RichLine {
                spans,
                align_center,
            } => {
                let vlines = layout_rich_lines(spans, content_w, p_px, *align_center);
                for (_, line_h, _) in vlines {
                    cy += line_h.max(p_step);
                }
                cy += p_gap;
            }
            PageBlock::CardGrid { cols, cards } => {
                if !cards.is_empty() {
                    let gap = 12usize;
                    let eff_cols = (*cols)
                        .clamp(1, 4)
                        .min((content_w / 150).max(1))
                        .min(cards.len().max(1));
                    let title_px = scale_u16(14, zoom_pct);
                    let snip_px = scale_u16(12, zoom_pct);
                    let t_step = scale_px(18, zoom_pct);
                    let s_step = scale_px(16, zoom_pct);
                    for chunk in cards.chunks(eff_cols) {
                        let (row_h, _, _) = measure_card_grid_row(
                            content_w, eff_cols, gap, chunk, title_px, snip_px, t_step, s_step,
                        );
                        cy += row_h + gap;
                    }
                }
            }
            PageBlock::Table { headers, rows } => {
                let cell_px = scale_u16(12, zoom_pct);
                let cell_step = scale_px(16, zoom_pct);
                let ncols = headers
                    .len()
                    .max(rows.iter().map(|r| r.len()).max().unwrap_or(0))
                    .clamp(1, 8);
                let col_rects = layout_grid(content_w, ncols, 24, 0, ncols);
                if !headers.is_empty() {
                    let (row_h, _) = measure_table_row(headers, &col_rects, cell_px, cell_step);
                    cy += row_h;
                }
                for row in rows {
                    let (row_h, _) = measure_table_row(row, &col_rects, cell_px, cell_step);
                    cy += row_h;
                }
                cy += 10;
            }
            PageBlock::MediaEmbed { is_video, .. } => {
                let (_, _, box_h) = media_embed_dims(*is_video, content_w, zoom_pct);
                cy += box_h + 10;
            }
        }
    }
    cy + 12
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

fn tab_favicon_symbol(badge: UrlBadge, url: &str) -> icons::SfSymbolKind {
    match badge {
        UrlBadge::Https | UrlBadge::HttpsCa => icons::SfSymbolKind::LockShield,
        UrlBadge::Http | UrlBadge::TlsWarn => icons::SfSymbolKind::Globe,
        UrlBadge::Local | UrlBadge::File => {
            if url.starts_with("https://") {
                icons::SfSymbolKind::LockShield
            } else if url.starts_with("http://") {
                icons::SfSymbolKind::Globe
            } else {
                icons::SfSymbolKind::Sparkles
            }
        }
    }
}

fn tab_favicon_color(
    badge: UrlBadge,
    is_active: bool,
    is_pinned: bool,
    is_light: bool,
    accent: Color,
    chrome_muted: Color,
) -> Color {
    match badge {
        UrlBadge::Https | UrlBadge::HttpsCa => {
            if is_active || is_pinned {
                if is_light {
                    Color::rgb(16, 158, 96)
                } else {
                    Color::rgb(52, 211, 153)
                }
            } else if is_light {
                Color::rgb(56, 148, 112)
            } else {
                Color::rgb(104, 178, 148)
            }
        }
        UrlBadge::TlsWarn => Color::rgb(239, 68, 68),
        UrlBadge::Http => {
            if is_active || is_pinned {
                if is_light {
                    Color::rgb(10, 116, 232)
                } else {
                    Color::rgb(96, 178, 255)
                }
            } else {
                chrome_muted
            }
        }
        UrlBadge::Local | UrlBadge::File => {
            if is_active || is_pinned {
                accent
            } else {
                chrome_muted
            }
        }
    }
}

/// Detects the plain circular cyan-blue gradient brand orb served at `wmos.test/.../avatar.png`
/// so Chrome can refine it into a crisp Apple-style vector brand emblem without touching other
/// webpage `<img>` assets (such as synthetic RGBA test images).
fn is_wmos_portal_brand_orb(
    source: &str,
    disp_w: usize,
    disp_h: usize,
    img_w: usize,
    img_h: usize,
    pixels: &[Color],
) -> bool {
    if disp_w < 28 || disp_h < 28 || disp_w > 64 || disp_h > 64 {
        return false;
    }
    if !(source.contains("wmos.test") && source.ends_with("/avatar.png")) {
        return false;
    }
    if img_w < 16 || img_h < 16 || pixels.len() < img_w.saturating_mul(img_h) {
        return false;
    }
    let center = pixels[(img_h / 2) * img_w + (img_w / 2)];
    center.b >= 200 && center.r <= 130
}

/// Renders the centered white WMOS Apple silhouette captured from `icons::draw_wmos_emblem`,
/// automatically measuring its tight 8-bit AA alpha bounds for exact optical centering and using
/// smooth pure-integer bilinear alpha resampling (with contour-preserving AA crispness) whenever
/// the medallion scales (`>= 40px` or compact badges) so there is zero stair-stepping.
fn draw_centered_portal_emblem(
    fb: &mut Framebuffer,
    x: usize,
    y: usize,
    disp_w: usize,
    disp_h: usize,
) {
    const CAP_SZ: usize = 24;
    let mut scratch = alloc::vec![0u32; CAP_SZ * CAP_SZ];
    let s_info = crate::boot_info::FramebufferInfo {
        addr: scratch.as_mut_ptr() as *mut u8,
        width: CAP_SZ,
        height: CAP_SZ,
        pitch: CAP_SZ * 4,
        bpp: 32,
        red_mask_size: 8,
        red_mask_shift: 16,
        green_mask_size: 8,
        green_mask_shift: 8,
        blue_mask_size: 8,
        blue_mask_shift: 0,
    };
    let mut sfb = Framebuffer::new(s_info);
    icons::draw_wmos_emblem(&mut sfb, 5, 4, color::WHITE);

    let mut mask = [0u8; CAP_SZ * CAP_SZ];
    let mut bx0 = CAP_SZ;
    let mut by0 = CAP_SZ;
    let mut bx1 = 0usize;
    let mut by1 = 0usize;
    for sy in 0..CAP_SZ {
        for sx in 0..CAP_SZ {
            let a = sfb.get_pixel(sx, sy).r;
            mask[sy * CAP_SZ + sx] = a;
            if a > 0 {
                if sx < bx0 {
                    bx0 = sx;
                }
                if sx > bx1 {
                    bx1 = sx;
                }
                if sy < by0 {
                    by0 = sy;
                }
                if sy > by1 {
                    by1 = sy;
                }
            }
        }
    }
    if bx0 > bx1 || by0 > by1 {
        let ex = x + (disp_w / 2).saturating_sub(6);
        let ey = y + (disp_h / 2).saturating_sub(7);
        icons::draw_wmos_emblem(fb, ex, ey, color::WHITE);
        return;
    }

    let src_w = bx1 - bx0 + 1;
    let src_h = by1 - by0 + 1;
    let min_dim = disp_w.min(disp_h);
    let (dst_w, dst_h) = if min_dim >= 40 {
        let th = ((min_dim * 50) / 100).max(src_h);
        let tw = ((th * src_w + src_h / 2) / src_h).max(1);
        (tw, th)
    } else if src_h > (min_dim * 58) / 100 {
        let th = ((min_dim * 54) / 100).max(8);
        let tw = ((th * src_w + src_h / 2) / src_h).max(1);
        (tw, th)
    } else {
        (src_w, src_h)
    };

    let ox = x + disp_w.saturating_sub(dst_w) / 2;
    let oy = y + disp_h.saturating_sub(dst_h) / 2;
    let shadow_col = Color::rgb(0, 32, 96);

    if dst_w == src_w && dst_h == src_h {
        for dy in 0..src_h {
            for dx in 0..src_w {
                let a = mask[(by0 + dy) * CAP_SZ + (bx0 + dx)];
                if a > 0 {
                    let sh = ((a as u16) * 64 / 255) as u8;
                    fb.blend_pixel(ox + dx, oy + dy + 1, shadow_col, sh);
                }
            }
        }
        for dy in 0..src_h {
            for dx in 0..src_w {
                let a = mask[(by0 + dy) * CAP_SZ + (bx0 + dx)];
                if a > 0 {
                    fb.blend_pixel(ox + dx, oy + dy, color::WHITE, a);
                }
            }
        }
        return;
    }

    let upscaling = dst_h > src_h;
    let sample_alpha = |u_q8: i32, v_q8: i32| -> u8 {
        let ix = u_q8.div_euclid(256);
        let fx = (u_q8 - ix * 256) as u32;
        let iy = v_q8.div_euclid(256);
        let fy = (v_q8 - iy * 256) as u32;
        let at = |sx: i32, sy: i32| -> u32 {
            if (0..CAP_SZ as i32).contains(&sx) && (0..CAP_SZ as i32).contains(&sy) {
                mask[(sy as usize) * CAP_SZ + (sx as usize)] as u32
            } else {
                0
            }
        };
        let top = at(ix, iy) * (256 - fx) + at(ix + 1, iy) * fx;
        let bot = at(ix, iy + 1) * (256 - fx) + at(ix + 1, iy + 1) * fx;
        let raw_a = ((top * (256 - fy) + bot * fy + 32_768) >> 16).min(255) as i32;
        if upscaling {
            ((raw_a * 5 - 128) / 4).clamp(0, 255) as u8
        } else {
            raw_a as u8
        }
    };

    for pass in 0..2u8 {
        for dy in 0..dst_h {
            let v_q8 = (by0 as i32) * 256
                + (((dy as i32) * 2 + 1) * (src_h as i32) * 128) / (dst_h as i32)
                - 128;
            for dx in 0..dst_w {
                let u_q8 = (bx0 as i32) * 256
                    + (((dx as i32) * 2 + 1) * (src_w as i32) * 128) / (dst_w as i32)
                    - 128;
                let a = sample_alpha(u_q8, v_q8);
                if a > 0 {
                    if pass == 0 {
                        let sh = ((a as u16) * 64 / 255) as u8;
                        fb.blend_pixel(ox + dx, oy + dy + 1, shadow_col, sh);
                    } else {
                        fb.blend_pixel(ox + dx, oy + dy, color::WHITE, a);
                    }
                }
            }
        }
    }
}

/// Cleanly composites a razor-smooth analytical SDF Apple circular brand medallion strictly inset
/// inside `(x, y, disp_w, disp_h)` (`r = min(w,h)/2 - 2`, zero edge cutoff) with a luminous
/// sky-to-cobalt radial gradient (`#38BDF8 -> #007AFF -> #0051CC`), crisp 1px top-arc specular
/// glass highlight, and smooth centered white WMOS Apple emblem.
fn decorate_portal_brand_orb(
    fb: &mut Framebuffer,
    x: usize,
    y: usize,
    disp_w: usize,
    disp_h: usize,
) {
    let min_dim = disp_w.min(disp_h);
    if min_dim < 16 {
        return;
    }
    let cx_2 = (x * 2 + disp_w) as isize;
    let cy_2 = (y * 2 + disp_h) as isize;
    let r_px = (min_dim / 2).saturating_sub(3).max(6);
    let r_2 = (r_px * 2) as isize;
    let cx_q4 = (cx_2 as i64) * 8;
    let cy_q4 = (cy_2 as i64) * 8;
    let r_q4 = (r_px as i64) * 16;

    // Subtle grounded contact shadow strictly contained inside the `2px` inset margin
    let contact_col = Color::rgb(0, 48, 148);
    fb.draw_circle_shaded_aa(cx_2, cy_2 + 1, r_2, contact_col, contact_col, contact_col, 34);

    // Analytical SDF circular medallion: luminous Apple sky -> system blue -> deep cobalt rim
    fb.draw_circle_shaded_aa(
        cx_2,
        cy_2,
        r_2,
        Color::rgb(56, 189, 248),
        Color::rgb(0, 122, 255),
        Color::rgb(0, 81, 204),
        255,
    );

    // Delicate inner glass border + crisp 1px top-arc specular glass highlight
    let ring_r_q4 = r_q4.saturating_sub(10).max(32);
    fb.draw_arc_aa(
        cx_q4,
        cy_q4,
        ring_r_q4,
        6,
        (256, 0),
        (256, 0),
        true,
        Color::rgb(186, 232, 255),
        54,
    );
    fb.draw_arc_aa(
        cx_q4,
        cy_q4,
        ring_r_q4,
        8,
        (-222, -128),
        (222, -128),
        false,
        color::WHITE,
        172,
    );

    // Smooth, crisp, optically centered white WMOS Apple emblem
    draw_centered_portal_emblem(fb, x, y, disp_w, disp_h);
}

/// Draws a polished circular Apple cyan-blue gradient medallion with specular rim and crisp white
/// WMOS emblem for the `chrome://newtab` hero header.
fn draw_portal_brand_medallion(fb: &mut Framebuffer, x: usize, y: usize, size: usize) {
    if size < 20 {
        return;
    }
    decorate_portal_brand_orb(fb, x, y, size, size);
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

/// Smooth analytical SDF bookmark star (`SfSymbolKind::StarOutline` when unstarred;
/// pure-integer 10-vertex AA pentagram fill + `StarOutline` rim when bookmarked).
fn draw_bookmark_star_aa(
    fb: &mut Framebuffer,
    x: usize,
    y: usize,
    size: usize,
    filled: bool,
    col: Color,
) {
    let sz = size.max(10);
    if filled {
        // Exact Q14 `(cos, sin)` unit circle directions for `deg = -90 + i * 36` (`0..10`)
        const STAR_DIRS_Q14: [(i64, i64); 10] = [
            (0, -16384),
            (9630, -13255),
            (15582, -5063),
            (15582, 5063),
            (9630, 13255),
            (0, 16384),
            (-9630, 13255),
            (-15582, 5063),
            (-15582, -5063),
            (-9630, -13255),
        ];
        let cx = (x as i64) * 16 + ((sz as i64) * 16) / 2;
        let cy = (y as i64) * 16 + ((sz as i64) * 16 * 515 + 500) / 1000;
        let r_out = ((sz as i64) * 16 * 395 + 500) / 1000;
        let r_in = ((sz as i64) * 16 * 165 + 500) / 1000;
        let mut pts = [(0i64, 0i64); 10];
        for i in 0..10usize {
            let r = if i % 2 == 0 { r_out } else { r_in };
            let (ca, sa) = STAR_DIRS_Q14[i];
            pts[i] = (cx + ((r * ca) >> 14), cy + ((r * sa) >> 14));
        }
        for i in 0..10usize {
            fb.fill_triangle_aa((cx, cy), pts[i], pts[(i + 1) % 10], col, 246);
        }
    }
    icons::draw_sf_symbol(fb, x, y, sz, icons::SfSymbolKind::StarOutline, col);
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
            | PageBlock::ActionButton { .. }
            | PageBlock::FormRow { .. } => {}
            PageBlock::NavRow { items, .. } => {
                for item in items {
                    total += count_occurrences_opt(&item.label, query, case_sensitive);
                }
            }
            PageBlock::RichLine { spans, .. } => {
                for span in spans {
                    if span.icon.is_none() {
                        total += count_occurrences_opt(&span.text, query, case_sensitive);
                    }
                }
            }
            PageBlock::CardGrid { cards, .. } => {
                for card in cards {
                    if !card.title.is_empty() {
                        total += count_occurrences_opt(&card.title, query, case_sensitive);
                    }
                    if !card.snippet.is_empty() {
                        total += count_occurrences_opt(&card.snippet, query, case_sensitive);
                    }
                }
            }
            PageBlock::Table { headers, rows } => {
                for h in headers {
                    total += count_occurrences_opt(h, query, case_sensitive);
                }
                for row in rows {
                    for cell in row {
                        total += count_occurrences_opt(cell, query, case_sensitive);
                    }
                }
            }
            PageBlock::MediaEmbed { title, .. } => {
                if !title.is_empty() {
                    total += count_occurrences_opt(title, query, case_sensitive);
                }
            }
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
            PageBlock::Image {
                w,
                h,
                disp_w_hint,
                disp_h_hint,
                standalone_photo,
                ..
            } => {
                let (_, disp_h) = resolve_image_display_size(
                    *w,
                    *h,
                    *disp_w_hint,
                    *disp_h_hint,
                    *standalone_photo,
                    content_w,
                );
                if *standalone_photo {
                    cy += disp_h + 6 + 10 + 24 + 12;
                } else {
                    cy += disp_h + 8;
                }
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
            PageBlock::NavRow { items, .. } => {
                let nav_px = scale_u16(13, zoom_pct);
                let row_h = (nav_px as usize) + 10;
                let rows = layout_nav_rows(items, content_w.saturating_sub(20), nav_px);
                let mut ry = cy + 6;
                for row in &rows {
                    for &(item_idx, _, _) in row {
                        let hits =
                            count_occurrences_opt(&items[item_idx].label, find_query, case_sensitive);
                        if target_idx >= cursor && target_idx < cursor + hits {
                            return Some(ry);
                        }
                        cursor += hits;
                    }
                    ry += row_h + 4;
                }
                let box_h = 12 + rows.len().max(1) * row_h + rows.len().saturating_sub(1) * 4;
                cy += box_h + 10;
            }
            PageBlock::FormRow { .. } => cy += scale_px(32, zoom_pct) + 10,
            PageBlock::RichLine {
                spans,
                align_center,
            } => {
                let vlines = layout_rich_lines(spans, content_w, p_px, *align_center);
                for (_, line_h, items) in &vlines {
                    let step_h = (*line_h).max(p_step);
                    for item in items {
                        if item.icon_span_idx.is_none() {
                            let hits =
                                count_occurrences_opt(&item.text, find_query, case_sensitive);
                            if target_idx >= cursor && target_idx < cursor + hits {
                                return Some(cy);
                            }
                            cursor += hits;
                        }
                    }
                    cy += step_h;
                }
                cy += p_gap;
            }
            PageBlock::CardGrid { cols, cards } => {
                if !cards.is_empty() {
                    let gap = 12usize;
                    let eff_cols = (*cols)
                        .clamp(1, 4)
                        .min((content_w / 150).max(1))
                        .min(cards.len().max(1));
                    let title_px = scale_u16(14, zoom_pct);
                    let snip_px = scale_u16(12, zoom_pct);
                    let t_step = scale_px(18, zoom_pct);
                    let s_step = scale_px(16, zoom_pct);
                    for chunk in cards.chunks(eff_cols) {
                        let (row_h, _, measured) = measure_card_grid_row(
                            content_w, eff_cols, gap, chunk, title_px, snip_px, t_step, s_step,
                        );
                        for (t_lines, s_lines, _) in &measured {
                            for line in t_lines {
                                let hits = count_occurrences_opt(line, find_query, case_sensitive);
                                if target_idx >= cursor && target_idx < cursor + hits {
                                    return Some(cy);
                                }
                                cursor += hits;
                            }
                            for line in s_lines {
                                let hits = count_occurrences_opt(line, find_query, case_sensitive);
                                if target_idx >= cursor && target_idx < cursor + hits {
                                    return Some(cy);
                                }
                                cursor += hits;
                            }
                        }
                        cy += row_h + gap;
                    }
                }
            }
            PageBlock::Table { headers, rows } => {
                let cell_px = scale_u16(12, zoom_pct);
                let cell_step = scale_px(16, zoom_pct);
                let ncols = headers
                    .len()
                    .max(rows.iter().map(|r| r.len()).max().unwrap_or(0))
                    .clamp(1, 8);
                let col_rects = layout_grid(content_w, ncols, 24, 0, ncols);
                if !headers.is_empty() {
                    let (row_h, wrapped_cells) =
                        measure_table_row(headers, &col_rects, cell_px, cell_step);
                    for lines in &wrapped_cells {
                        for line in lines {
                            let hits = count_occurrences_opt(line, find_query, case_sensitive);
                            if target_idx >= cursor && target_idx < cursor + hits {
                                return Some(cy);
                            }
                            cursor += hits;
                        }
                    }
                    cy += row_h;
                }
                for row in rows {
                    let (row_h, wrapped_cells) =
                        measure_table_row(row, &col_rects, cell_px, cell_step);
                    for lines in &wrapped_cells {
                        for line in lines {
                            let hits = count_occurrences_opt(line, find_query, case_sensitive);
                            if target_idx >= cursor && target_idx < cursor + hits {
                                return Some(cy);
                            }
                            cursor += hits;
                        }
                    }
                    cy += row_h;
                }
                cy += 10;
            }
            PageBlock::MediaEmbed {
                is_video, title, ..
            } => {
                let hits = count_occurrences_opt(title, find_query, case_sensitive);
                if target_idx >= cursor && target_idx < cursor + hits {
                    return Some(cy);
                }
                cursor += hits;
                let (_, _, box_h) = media_embed_dims(*is_video, content_w, zoom_pct);
                cy += box_h + 10;
            }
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

/// Canonical Wave 1 (`v91.0.0`) status label for the non-VT-x native modern web engine.
pub const NATIVE_ENGINE_V81_READY_LABEL: &str =
    "Native Engine v81 (Flex/Grid + JS/Wasm + WebGL-Q16 + WebRTC — Ready, Zero VT-x Required)";

/// Returns `true` when the pre-bundled `/disk/system/browser/manifest.json` (or `/system/browser/manifest.json`)
/// native browser runtime asset package is mounted in VFS or FAT32 `/disk`.
pub fn native_browser_runtime_manifest_present() -> bool {
    fs::read("disk/system/browser/manifest.json").is_some()
        || fs::read("system/browser/manifest.json").is_some()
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
        "NativeSpaRuntime In-Kernel DOM/JS + WebAssembly 1.0 MVP (Zero VT-x)"
    };
    let bundle_present = native_browser_runtime_manifest_present();
    let native_v81_line = if bundle_present {
        format!(
            "{} [/disk/system/browser/manifest.json]",
            NATIVE_ENGINE_V81_READY_LABEL
        )
    } else {
        String::from(NATIVE_ENGINE_V81_READY_LABEL)
    };
    let cfg = net::config();
    let mut blocks = alloc::vec![
        PageBlock::Heading(1, String::from("WMOS Chrome v91.0.0 (Native Engine v81 + Flex/Grid + JS/Wasm + WebGL-Q16 + WebRTC + TLS 1.3)")),
        PageBlock::Paragraph(String::from(i18n::tr(
            "Pure Rust #![no_std] Chrome-UI browser with nested Flex/Grid Q16.16 CSS solver, live <script> DOM + inline WebAssembly runtime, <canvas> WebGL-Q16 3D shader pipeline, WebRTC ICE/STUN/SRTP/DataChannel, and RFC 8446 TLS 1.3.",
            "纯 Rust #![no_std] Chrome 浏览器，原生内置嵌套 Flex/Grid Q16.16 排版求解器、实时 <script> DOM 与内联 WebAssembly 运行时、<canvas> WebGL-Q16 3D 着色管线、WebRTC ICE/STUN/SRTP/DataChannel 与 RFC 8446 TLS 1.3（零 VT-x 依赖）。"
        ))),
        PageBlock::Code(format!(
            "Web Engine:  {}\n\
             HTML Engine: WMOS MiniHTML+CSS v91.0.0 (Flex/Grid/calc + Forms/POST/Remote IMG/WebGL-Q16)\n\
             TLS Engine:  Native RFC 8446 TLS 1.3 (X25519, ChaCha20-Poly1305, AES-128-GCM, WebPKI RSA-2048/4096 + P-256 + Ed25519)\n\
             JS/Wasm:     {}\n\
             Display:     {}x{} ({})\n\
             IPv4 Stack:  {}.{}.{}.{} (GW {}.{}.{}.{} | DNS {}.{}.{}.{}:{})\n\
             HTTP Proxy:  {}\n\
             Uptime:      {}s",
            native_v81_line,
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
    ];
    if bundle_present {
        blocks.push(PageBlock::Link {
            text: String::from(i18n::tr(
                "Open Pre-Bundled Native WebGL-Q16 + WebAssembly Demo (/system/browser/webgl_wasm_demo.html)",
                "打开预置原生 WebGL-Q16 + WebAssembly 演示页 (/system/browser/webgl_wasm_demo.html)",
            )),
            href: String::from("file:///system/browser/webgl_wasm_demo.html"),
        });
    }
    blocks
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
        text: String::from("Studio 4K Sequoia — file:///home/wmos/Pictures/sequoia_4k.jpg"),
        href: String::from("file:///home/wmos/Pictures/sequoia_4k.jpg"),
    });
    blocks.push(PageBlock::Link {
        text: String::from("Studio Cupertino Alpine — file:///home/wmos/Pictures/cupertino_alpine.jpg"),
        href: String::from("file:///home/wmos/Pictures/cupertino_alpine.jpg"),
    });
    blocks.push(PageBlock::Link {
        text: String::from("Studio Pacific Ocean — file:///home/wmos/Pictures/ocean_pacific.jpg"),
        href: String::from("file:///home/wmos/Pictures/ocean_pacific.jpg"),
    });
    blocks.push(PageBlock::Link {
        text: String::from("Studio Sonoma Horizon — file:///home/wmos/Pictures/sonoma_horizon.jpg"),
        href: String::from("file:///home/wmos/Pictures/sonoma_horizon.jpg"),
    });
    blocks.push(PageBlock::Link {
        text: String::from("Studio Aurora HD — file:///home/wmos/Pictures/aurora_hd.jpg"),
        href: String::from("file:///home/wmos/Pictures/aurora_hd.jpg"),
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

fn inspect_vm_file_line(path: &str, label: &str) -> String {
    match fs::file_size(path) {
        Some(sz) => format!("  [OK] {} ({})", label, format_bytes(sz)),
        None => format!("  [MISSING] {} ({})", label, path),
    }
}

fn build_linux_vm_blocks(mount_requested: bool) -> Vec<PageBlock> {
    let assets = crate::arch::chrome_microvm::probe_offline_assets();
    let snap = crate::arch::chrome_microvm::status_snapshot();
    let mut blocks = alloc::vec![
        PageBlock::Heading(
            1,
            String::from(i18n::tr(
                "Linux Chromium MicroVM Bundle Inspector",
                "Linux Chromium MicroVM 扩展包检查器",
            )),
        ),
        PageBlock::Paragraph(String::from(i18n::tr(
            "Inspects /disk/linux/ and /usb/linux/ for vmlinuz, initramfs.cpio.gz, chrome-rootfs.ext4, and WMVMBND1 (.wmvm) extension bundles.",
            "检查 /disk/linux/ 与 /usb/linux/ 下的 vmlinuz、initramfs.cpio.gz、chrome-rootfs.ext4 及 WMVMBND1 (.wmvm) 扩展包。",
        ))),
    ];

    if mount_requested {
        let mount_msg = if assets.has_kernel() {
            match crate::arch::chrome_microvm::start_session(None) {
                Ok(ok_msg) => format!("Bundle mount triggered: {}", ok_msg),
                Err(err) => format!("Mount failed: {}", err),
            }
        } else {
            String::from(i18n::tr(
                "No offline vmlinuz found in /disk/linux/ or /usb/linux/. Attach dist/wmos-chromium-vm.img or place bundle files first.",
                "未在 /disk/linux/ 或 /usb/linux/ 找到离线 vmlinuz，请先挂载 dist/wmos-chromium-vm.img 或放入扩展包文件。",
            ))
        };
        blocks.push(PageBlock::InfoBanner {
            title: String::from(i18n::tr("Mount Action Result", "挂载操作结果")),
            body: mount_msg,
            action_url: Some(String::from("chrome://linux-vm")),
        });
    }

    let mut report = format!(
        "MicroVM Session Active: {}\nHardware VM Backend: {:?}\nKernel Present: {}\nRootFS Present: {}\nBundle Ready: {}\n",
        if snap.session_running { "YES" } else { "NO" },
        snap.last_backend,
        if assets.has_kernel() { "YES" } else { "NO" },
        if assets.rootfs_bytes.is_some() { "YES" } else { "NO" },
        if assets.is_ready() { "YES" } else { "NO" }
    );

    report.push_str("\n/disk/linux/ assets:\n");
    report.push_str(&inspect_vm_file_line("disk/linux/vmlinuz", "vmlinuz"));
    report.push('\n');
    report.push_str(&inspect_vm_file_line(
        "disk/linux/initramfs.cpio.gz",
        "initramfs.cpio.gz",
    ));
    report.push('\n');
    report.push_str(&inspect_vm_file_line(
        "disk/linux/chrome-rootfs.ext4",
        "chrome-rootfs.ext4",
    ));

    report.push_str("\n\n/usb/linux/ assets:\n");
    report.push_str(&inspect_vm_file_line("usb/linux/vmlinuz", "vmlinuz"));
    report.push('\n');
    report.push_str(&inspect_vm_file_line(
        "usb/linux/initramfs.cpio.gz",
        "initramfs.cpio.gz",
    ));
    report.push('\n');
    report.push_str(&inspect_vm_file_line(
        "usb/linux/chrome-rootfs.ext4",
        "chrome-rootfs.ext4",
    ));

    // Scan for .wmvm (WMVMBND1) extension bundles without loading large files blindly.
    let mut wmvm_lines: Vec<String> = Vec::new();
    let mut all_entries: Vec<fs::FileEntry> = Vec::new();
    if fs::is_disk_mounted() {
        all_entries.extend(fs::list_disk());
    }
    if fs::is_usb_mounted() {
        all_entries.extend(fs::list_usb());
    }
    for entry in all_entries {
        if entry.name.to_ascii_lowercase().ends_with(".wmvm") {
            let magic_status = if entry.size <= 1024 * 1024 {
                match fs::read(&entry.name) {
                    Some(bytes) if bytes.len() >= 8 && &bytes[..8] == b"WMVMBND1" => {
                        "WMVMBND1 valid"
                    }
                    Some(_) => "invalid magic (expected WMVMBND1)",
                    None => "unreadable",
                }
            } else {
                "oversize (>1MiB, header skipped)"
            };
            wmvm_lines.push(format!(
                "  {} ({}) - {}",
                entry.name,
                format_bytes(entry.size),
                magic_status
            ));
        }
    }
    report.push_str("\n\n.wmvm (WMVMBND1) Bundles:\n");
    if wmvm_lines.is_empty() {
        report.push_str("  (none detected on /disk/ or /usb/)");
    } else {
        for line in wmvm_lines {
            report.push_str(&line);
            report.push('\n');
        }
    }

    blocks.push(PageBlock::StyledCard {
        title: String::from(i18n::tr("Bundle & Asset Manifest", "扩展包与资产清单")),
        body: report,
        bg: Color::rgb(245, 248, 255),
        fg: Color::rgb(24, 34, 52),
        accent: Color::rgb(37, 99, 235),
        shadow: true,
        gradient: None,
    });
    blocks.push(PageBlock::InfoBanner {
        title: String::from(i18n::tr("One-Click Mount Action", "一键挂载操作")),
        body: String::from(i18n::tr(
            "Click below to probe offline assets and mount/start the Chromium MicroVM extension bundle.",
            "点击下方按钮立即探测离线资产并挂载/启动 Chromium MicroVM 扩展包。",
        )),
        action_url: Some(String::from("chrome://linux-vm?action=mount")),
    });
    blocks.push(PageBlock::Link {
        text: String::from(i18n::tr(
            "[Mount Bundle] Probe & Launch Chromium MicroVM",
            "[挂载扩展包] 探测并启动 Chromium MicroVM",
        )),
        href: String::from("chrome://linux-vm?action=mount"),
    });
    blocks.push(PageBlock::Link {
        text: String::from(i18n::tr("Return to New Tab -> chrome://newtab", "返回新标签页 -> chrome://newtab")),
        href: String::from("chrome://newtab"),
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

struct LoadedPage {
    title: String,
    badge: UrlBadge,
    blocks: Vec<PageBlock>,
    forms: Vec<FormMeta>,
    is_newtab: bool,
    is_version: bool,
    spa_report: SpaComplexityReport,
    tls_info: Option<TlsSiteInfo>,
    page_bg: Option<Color>,
    page_fg: Option<Color>,
}

const PNG_SIG: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];

fn is_png_bytes(bytes: &[u8]) -> bool {
    bytes.len() >= 8 && bytes[..8] == PNG_SIG
}

fn build_tls_site_info(resp: &tls::HttpsResponse) -> (UrlBadge, TlsSiteInfo) {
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
    let info = TlsSiteInfo {
        protocol: format!("TLS 1.3 {}", resp.tls.trust_level.as_str()),
        cipher: String::from(resp.tls.cipher.name()),
        cert_cn: String::from(cn),
        host_ok: resp.tls.hostname_match,
        time_ok: resp.tls.time_valid,
        trust_txt,
        chain_len: resp.tls.chain_len,
        fingerprint_short: String::from(fp_short),
        http_status: resp.status,
    };
    (badge, info)
}

fn load_file_url(
    vfs_path: &str,
) -> (
    String,
    Vec<PageBlock>,
    SpaComplexityReport,
    Option<Color>,
    Option<Color>,
) {
    let norm = vfs_path.trim().trim_start_matches('/');
    let filename = norm.rsplit('/').next().unwrap_or(norm);
    let bytes_opt = fs::read(norm).or_else(|| {
        if !norm.starts_with("disk/") {
            fs::read(&format!("disk/{}", norm))
        } else {
            None
        }
    });
    let Some(bytes) = bytes_opt else {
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
            None,
            None,
        );
    };

    if wallpaper::is_image_path(norm) || looks_like_image(&bytes) {
        if webp_gbk::is_webp_bytes(&bytes) {
            if let Ok(rgba) = webp_gbk::decode_webp_rgba_to_dims(&bytes, MAX_PREVIEW_W, MAX_PREVIEW_H)
            {
                let heading = format!("{} (WebP {}x{})", filename, rgba.src_width, rgba.src_height);
                return (
                    String::from(filename),
                    alloc::vec![
                        PageBlock::Heading(2, heading),
                        PageBlock::Image {
                            w: rgba.width,
                            h: rgba.height,
                            pixels: rgba.pixels,
                            alpha: Some(rgba.alpha),
                            disp_w_hint: None,
                            disp_h_hint: None,
                            standalone_photo: true,
                            source: String::from(norm),
                        },
                        PageBlock::Paragraph(format!(
                            "{}: {} bytes | {}: {}x{} | {}: {}x{}",
                            i18n::tr("File Size", "文件大小"),
                            bytes.len(),
                            i18n::tr("Source", "原始分辨率"),
                            rgba.src_width,
                            rgba.src_height,
                            i18n::tr("Preview", "预览尺寸"),
                            rgba.width,
                            rgba.height
                        )),
                    ],
                    SpaComplexityReport::default(),
                    None,
                    None,
                );
            }
        }
        if norm.to_ascii_lowercase().ends_with(".svg") || looks_like_svg_document(&bytes).is_some()
        {
            let svg_text = looks_like_svg_document(&bytes)
                .map(String::from)
                .unwrap_or_else(|| String::from(String::from_utf8_lossy(&bytes)));
            let (tw, th) = infer_svg_target_dims(&svg_text, None, None, 256, MAX_PREVIEW_W, MAX_PREVIEW_H);
            if let Ok(rgba) = svg::rasterize_svg_rgba(&svg_text, tw, th, 0x001F_2328) {
                let heading = format!("{} (SVG {}x{})", filename, rgba.width, rgba.height);
                return (
                    String::from(filename),
                    alloc::vec![
                        PageBlock::Heading(2, heading),
                        PageBlock::Image {
                            w: rgba.width,
                            h: rgba.height,
                            pixels: rgba.pixels,
                            alpha: Some(rgba.alpha),
                            disp_w_hint: None,
                            disp_h_hint: None,
                            standalone_photo: true,
                            source: String::from(norm),
                        },
                    ],
                    SpaComplexityReport::default(),
                    None,
                    None,
                );
            }
        }
        if is_png_bytes(&bytes) {
            if let Ok(rgba) = png::decode_png_rgba_to_dims(&bytes, MAX_PREVIEW_W, MAX_PREVIEW_H) {
                let heading = format!("{} (PNG {}x{})", filename, rgba.src_width, rgba.src_height);
                return (
                    String::from(filename),
                    alloc::vec![
                        PageBlock::Heading(2, heading),
                        PageBlock::Image {
                            w: rgba.width,
                            h: rgba.height,
                            pixels: rgba.pixels,
                            alpha: Some(rgba.alpha),
                            disp_w_hint: None,
                            disp_h_hint: None,
                            standalone_photo: true,
                            source: String::from(norm),
                        },
                        PageBlock::Paragraph(format!(
                            "{}: {} bytes | {}: {}x{} | {}: {}x{}",
                            i18n::tr("File Size", "文件大小"),
                            bytes.len(),
                            i18n::tr("Source", "原始分辨率"),
                            rgba.src_width,
                            rgba.src_height,
                            i18n::tr("Preview", "预览尺寸"),
                            rgba.width,
                            rgba.height
                        )),
                    ],
                    SpaComplexityReport::default(),
                    None,
                    None,
                );
            }
        }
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
                            alpha: None,
                            disp_w_hint: None,
                            disp_h_hint: None,
                            standalone_photo: true,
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
                    None,
                    None,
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
                None,
                None,
            ),
        };
    }

    let low = norm.to_ascii_lowercase();
    if low.ends_with(".html") || low.ends_with(".htm") {
        let text = webp_gbk::detect_and_decode_html_charset(&bytes, None);
        let base = format!("file:///{}", norm);
        let spa = web_engine::analyze_spa_complexity(&text, &base);
        let (title_opt, blocks, _, page_bg, page_fg) = parse_html_full(&text, Some(&base));
        return (
            title_opt.unwrap_or_else(|| String::from(filename)),
            blocks,
            spa,
            page_bg,
            page_fg,
        );
    }
    let text = String::from_utf8_lossy(&bytes);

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
    (
        String::from(filename),
        blocks,
        SpaComplexityReport::default(),
        None,
        None,
    )
}

fn load_http_via_proxy(
    proxy_ip: [u8; 4],
    proxy_port: u16,
    full_url: &str,
) -> (
    String,
    Vec<PageBlock>,
    SpaComplexityReport,
    Option<Color>,
    Option<Color>,
) {
    match tcp::http_get_body(proxy_ip, proxy_port, full_url) {
        Ok(bytes) => {
            crate::serial_println!("[wmos] chrome fetch ok url={} bytes={}", full_url, bytes.len());
            let (title, blocks, _, spa, page_bg, page_fg) =
                render_http_payload(full_url, full_url, &bytes);
            (title, blocks, spa, page_bg, page_fg)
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
            None,
            None,
        ),
    }
}

fn load_http_url(
    raw_url: &str,
    host: &str,
    port: u16,
    path: &str,
    proxy: Option<([u8; 4], u16)>,
) -> LoadedPage {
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
        return LoadedPage {
            title: String::from("localhost"),
            badge: UrlBadge::Local,
            blocks,
            forms: Vec::new(),
            is_newtab: false,
            is_version: false,
            spa_report: SpaComplexityReport::default(),
            tls_info: None,
            page_bg: None,
            page_fg: None,
        };
    }

    if let Some((pip, pport)) = proxy {
        let (title, blocks, spa, page_bg, page_fg) = load_http_via_proxy(pip, pport, raw_url);
        return LoadedPage {
            title,
            badge: UrlBadge::Http,
            blocks,
            forms: Vec::new(),
            is_newtab: false,
            is_version: false,
            spa_report: spa,
            tls_info: None,
            page_bg,
            page_fg,
        };
    }

    let target_ip = if let Some(ip) = net::parse_ipv4(host) {
        ip
    } else {
        match net::dns_resolve(host) {
            Ok(ip) => ip,
            Err(err) => {
                let cfg = net::config();
                return LoadedPage {
                    title: String::from(host),
                    badge: UrlBadge::Http,
                    blocks: alloc::vec![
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
                    forms: Vec::new(),
                    is_newtab: false,
                    is_version: false,
                    spa_report: web_engine::analyze_spa_complexity("", raw_url),
                    tls_info: None,
                    page_bg: None,
                    page_fg: None,
                };
            }
        }
    };

    match tcp::http_get_body_host(target_ip, port, host, path)
        .or_else(|_| tcp::http_get_body_host(target_ip, port, host, path))
    {
        Ok(bytes) => {
            crate::serial_println!("[wmos] chrome fetch ok url={} bytes={}", raw_url, bytes.len());
            let (title, blocks, forms, spa, page_bg, page_fg) =
                render_http_payload(raw_url, path, &bytes);
            LoadedPage {
                title,
                badge: UrlBadge::Http,
                blocks,
                forms,
                is_newtab: false,
                is_version: false,
                spa_report: spa,
                tls_info: None,
                page_bg,
                page_fg,
            }
        }
        Err(err) => LoadedPage {
            title: String::from(host),
            badge: UrlBadge::Http,
            blocks: alloc::vec![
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
            forms: Vec::new(),
            is_newtab: false,
            is_version: false,
            spa_report: web_engine::analyze_spa_complexity("", raw_url),
            tls_info: None,
            page_bg: None,
            page_fg: None,
        },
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
) -> LoadedPage {
    match tls::https_get_with_meta(host, port, path) {
        Ok(resp) => {
            crate::serial_println!(
                "[wmos] chrome https ok url={} cipher={} bytes={}",
                resp.final_url,
                resp.tls.cipher.name(),
                resp.body.len()
            );
            crate::auth::record_audit("HTTPS", &resp.final_url);
            let (badge, tls_info) = build_tls_site_info(&resp);
            let (title, page_blocks, forms, spa, page_bg, page_fg) =
                render_http_payload(&resp.final_url, path, &resp.body);
            // Clean Chrome page body: TLS details live inside the clickable address-bar padlock popover.
            LoadedPage {
                title,
                badge,
                blocks: page_blocks,
                forms,
                is_newtab: false,
                is_version: false,
                spa_report: spa,
                tls_info: Some(tls_info),
                page_bg,
                page_fg,
            }
        }
        Err(err) => LoadedPage {
            title: String::from(host),
            badge: UrlBadge::TlsWarn,
            blocks: alloc::vec![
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
            forms: Vec::new(),
            is_newtab: false,
            is_version: false,
            spa_report: web_engine::analyze_spa_complexity("", raw_url),
            tls_info: None,
            page_bg: None,
            page_fg: None,
        },
    }
}

fn render_http_payload(
    raw_url: &str,
    path: &str,
    bytes: &[u8],
) -> (
    String,
    Vec<PageBlock>,
    Vec<FormMeta>,
    SpaComplexityReport,
    Option<Color>,
    Option<Color>,
) {
    let filename = path
        .split('?')
        .next()
        .unwrap_or(path)
        .rsplit('/')
        .next()
        .filter(|s| !s.is_empty())
        .unwrap_or("index.html");

    let filename_low = filename.to_ascii_lowercase();
    if wallpaper::is_image_path(filename)
        || filename_low.ends_with(".webp")
        || filename_low.ends_with(".svg")
        || looks_like_image(bytes)
    {
        if webp_gbk::is_webp_bytes(bytes) {
            if let Ok(rgba) = webp_gbk::decode_webp_rgba_to_dims(bytes, MAX_PREVIEW_W, MAX_PREVIEW_H)
            {
                let saved_path = String::from("home/wmos/Pictures/chrome_web.webp");
                let _ = fs::write(&saved_path, bytes);
                let heading = format!("{} (WebP {}x{})", filename, rgba.src_width, rgba.src_height);
                return (
                    String::from(filename),
                    alloc::vec![
                        PageBlock::Heading(2, heading),
                        PageBlock::Image {
                            w: rgba.width,
                            h: rgba.height,
                            pixels: rgba.pixels,
                            alpha: Some(rgba.alpha),
                            disp_w_hint: None,
                            disp_h_hint: None,
                            standalone_photo: true,
                            source: saved_path,
                        },
                    ],
                    Vec::new(),
                    SpaComplexityReport::default(),
                    None,
                    None,
                );
            }
        }
        if filename_low.ends_with(".svg") || looks_like_svg_document(bytes).is_some() {
            let dec_svg = web_engine::maybe_decompress_http_body(bytes);
            if let Some(svg_xml) = looks_like_svg_document(&dec_svg) {
                let (tw, th) =
                    infer_svg_target_dims(svg_xml, None, None, 256, MAX_PREVIEW_W, MAX_PREVIEW_H);
                if let Ok(rgba) = svg::rasterize_svg_rgba(svg_xml, tw, th, 0x001F_2328) {
                    let saved_path = String::from("home/wmos/Pictures/chrome_web.svg");
                    let _ = fs::write(&saved_path, &dec_svg);
                    let heading = format!("{} (SVG {}x{})", filename, rgba.width, rgba.height);
                    return (
                        String::from(filename),
                        alloc::vec![
                            PageBlock::Heading(2, heading),
                            PageBlock::Image {
                                w: rgba.width,
                                h: rgba.height,
                                pixels: rgba.pixels,
                                alpha: Some(rgba.alpha),
                                disp_w_hint: None,
                                disp_h_hint: None,
                                standalone_photo: true,
                                source: saved_path,
                            },
                        ],
                        Vec::new(),
                        SpaComplexityReport::default(),
                        None,
                        None,
                    );
                }
            }
        }
        if is_png_bytes(bytes) {
            if let Ok(rgba) = png::decode_png_rgba_to_dims(bytes, MAX_PREVIEW_W, MAX_PREVIEW_H) {
                let saved_path = String::from("home/wmos/Pictures/chrome_web.png");
                let _ = fs::write(&saved_path, bytes);
                let heading = format!("{} (PNG {}x{})", filename, rgba.src_width, rgba.src_height);
                return (
                    String::from(filename),
                    alloc::vec![
                        PageBlock::Heading(2, heading),
                        PageBlock::Image {
                            w: rgba.width,
                            h: rgba.height,
                            pixels: rgba.pixels,
                            alpha: Some(rgba.alpha),
                            disp_w_hint: None,
                            disp_h_hint: None,
                            standalone_photo: true,
                            source: saved_path,
                        },
                    ],
                    Vec::new(),
                    SpaComplexityReport::default(),
                    None,
                    None,
                );
            }
        }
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
                        alpha: None,
                        disp_w_hint: None,
                        disp_h_hint: None,
                        standalone_photo: true,
                        source: saved_path,
                    },
                ],
                Vec::new(),
                SpaComplexityReport::default(),
                None,
                None,
            );
        }
    }

    let decoded_body = web_engine::maybe_decompress_http_body(bytes);
    let text = webp_gbk::detect_and_decode_html_charset(&decoded_body, None);
    let spa = web_engine::analyze_spa_complexity(&text, raw_url);
    let (title_opt, blocks, forms, page_bg, page_fg) = parse_html_full(&text, Some(raw_url));
    (
        title_opt.unwrap_or_else(|| String::from(filename)),
        blocks,
        forms,
        spa,
        page_bg,
        page_fg,
    )
}

fn looks_like_svg_document(bytes: &[u8]) -> Option<&str> {
    if bytes.is_empty() || bytes.len() > 256 * 1024 {
        return None;
    }
    let stripped = if bytes.len() >= 3 && bytes[0] == 0xEF && bytes[1] == 0xBB && bytes[2] == 0xBF
    {
        &bytes[3..]
    } else {
        bytes
    };
    let s = core::str::from_utf8(stripped).ok()?;
    let mut rest = s.trim_start();
    loop {
        if rest.starts_with("<?") {
            let end = rest.find("?>")?;
            rest = rest[end + 2..].trim_start();
        } else if rest.starts_with("<!--") {
            let end = rest.find("-->")?;
            rest = rest[end + 3..].trim_start();
        } else if rest.len() >= 9 && rest[..9].eq_ignore_ascii_case("<!doctype") {
            let end = rest.find('>')?;
            let dt = &rest[..end];
            if !contains_ci(dt, "svg") {
                return None;
            }
            rest = rest[end + 1..].trim_start();
        } else {
            break;
        }
    }
    if rest.len() >= 4 && rest[..4].eq_ignore_ascii_case("<svg") {
        let next_b = rest.as_bytes().get(4).copied().unwrap_or(b'>');
        if next_b.is_ascii_whitespace() || next_b == b'>' || next_b == b'/' {
            return Some(s);
        }
    }
    None
}

fn infer_svg_target_dims(
    svg_xml: &str,
    hint_w: Option<usize>,
    hint_h: Option<usize>,
    default_dim: usize,
    cap_w: usize,
    cap_h: usize,
) -> (usize, usize) {
    let open_end = svg_xml.find('>').unwrap_or(svg_xml.len().min(512));
    let head = &svg_xml[..open_end];
    let svg_w = hint_w.or_else(|| extract_attr(head, "width").and_then(|v| parse_html_dim_attr(&v)));
    let svg_h =
        hint_h.or_else(|| extract_attr(head, "height").and_then(|v| parse_html_dim_attr(&v)));
    let vb_dims = extract_attr(head, "viewbox").and_then(|vb| {
        let mut nums = vb
            .split(|c: char| c.is_ascii_whitespace() || c == ',')
            .filter(|t| !t.is_empty());
        let _vx = nums.next()?;
        let _vy = nums.next()?;
        let vw = nums.next()?.split('.').next()?.parse::<usize>().ok()?;
        let vh = nums.next()?.split('.').next()?.parse::<usize>().ok()?;
        if vw > 0 && vh > 0 {
            Some((vw, vh))
        } else {
            None
        }
    });
    let (raw_w, raw_h) = match (svg_w, svg_h, vb_dims) {
        (Some(w), Some(h), _) if w > 0 && h > 0 => (w, h),
        (Some(w), None, Some((vw, vh))) if w > 0 => (w, ((w * vh) / vw.max(1)).max(1)),
        (None, Some(h), Some((vw, vh))) if h > 0 => (((h * vw) / vh.max(1)).max(1), h),
        (Some(w), None, None) if w > 0 => (w, w),
        (None, Some(h), None) if h > 0 => (h, h),
        (None, None, Some((vw, vh))) => {
            if vw <= cap_w && vh <= cap_h && vw >= 8 && vh >= 8 && default_dim > 64 {
                (vw, vh)
            } else {
                fit_aspect(vw, vh, default_dim, default_dim)
            }
        }
        _ => (default_dim, default_dim),
    };
    let (fw, fh) = fit_aspect(raw_w.max(4), raw_h.max(4), cap_w.max(8), cap_h.max(8));
    (fw.clamp(4, cap_w.max(4)), fh.clamp(4, cap_h.max(4)))
}

fn looks_like_image(bytes: &[u8]) -> bool {
    (bytes.len() >= 3 && bytes[0] == 0xFF && bytes[1] == 0xD8 && bytes[2] == 0xFF)
        || (bytes.len() >= 8 && &bytes[0..8] == b"\x89PNG\r\n\x1a\n")
        || (bytes.len() >= 6 && (&bytes[0..6] == b"GIF87a" || &bytes[0..6] == b"GIF89a"))
        || (bytes.len() >= 2 && &bytes[0..2] == b"BM")
        || (bytes.len() >= 2 && &bytes[0..2] == b"P6")
        || webp_gbk::is_webp_bytes(bytes)
        || looks_like_svg_document(bytes).is_some()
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
    let decoded = web_engine::maybe_decompress_http_body(&bytes);
    let cap = decoded.len().min(32 * 1024);
    Some(webp_gbk::detect_and_decode_html_charset(&decoded[..cap], None))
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

type DecodedImgData = (usize, usize, Vec<Color>, Option<Vec<u8>>);

fn is_supported_data_image_uri(url: &str) -> bool {
    let low = url.trim().to_ascii_lowercase();
    low.starts_with("data:image/svg+xml")
        || low.starts_with("data:image/webp")
        || low.starts_with("data:image/png")
        || low.starts_with("data:image/jpeg")
        || low.starts_with("data:image/jpg")
        || low.starts_with("data:image/gif")
        || low.starts_with("data:image/bmp")
}

fn decode_base64_bytes(b64: &str) -> Option<Vec<u8>> {
    fn b64_val(b: u8) -> Option<u8> {
        match b {
            b'A'..=b'Z' => Some(b - b'A'),
            b'a'..=b'z' => Some(b - b'a' + 26),
            b'0'..=b'9' => Some(b - b'0' + 52),
            b'+' | b'-' => Some(62),
            b'/' | b'_' => Some(63),
            _ => None,
        }
    }
    let mut out = Vec::with_capacity((b64.len() * 3) / 4);
    let mut buf = 0u32;
    let mut bits = 0u8;
    for &b in b64.as_bytes() {
        if b.is_ascii_whitespace() {
            continue;
        }
        if b == b'=' {
            break;
        }
        let v = b64_val(b)? as u32;
        buf = (buf << 6) | v;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push(((buf >> bits) & 0xFF) as u8);
        }
    }
    Some(out)
}

fn decode_data_image_uri(
    uri: &str,
    cap_w: usize,
    cap_h: usize,
    current_rgb: u32,
) -> Option<(DecodedImgData, usize, usize)> {
    let u = uri.trim();
    let low = u.to_ascii_lowercase();
    if low.starts_with("data:image/svg+xml") {
        let rgba = svg::decode_svg_data_uri_rgba(
            u,
            cap_w.clamp(8, 320),
            cap_h.clamp(8, 240),
            current_rgb,
        )
        .ok()?;
        return Some((
            (rgba.width, rgba.height, rgba.pixels, Some(rgba.alpha)),
            rgba.src_width,
            rgba.src_height,
        ));
    }
    let (hdr, payload) = u.split_once(',')?;
    if !hdr.to_ascii_lowercase().contains(";base64") {
        return None;
    }
    let raw = decode_base64_bytes(payload)?;
    if raw.is_empty() || raw.len() > 512 * 1024 {
        return None;
    }
    if webp_gbk::is_webp_bytes(&raw) {
        let rgba = webp_gbk::decode_webp_rgba_to_dims(&raw, cap_w.max(8), cap_h.max(8)).ok()?;
        return Some((
            (rgba.width, rgba.height, rgba.pixels, Some(rgba.alpha)),
            rgba.src_width,
            rgba.src_height,
        ));
    }
    if is_png_bytes(&raw) {
        let rgba = png::decode_png_rgba_to_dims(&raw, cap_w.max(8), cap_h.max(8)).ok()?;
        return Some((
            (rgba.width, rgba.height, rgba.pixels, Some(rgba.alpha)),
            rgba.src_width,
            rgba.src_height,
        ));
    }
    let img = wallpaper::decode_image(&raw).ok()?;
    let (pw, ph, preview) =
        downsample_image(img.width, img.height, &img.pixels, cap_w.max(8), cap_h.max(8));
    Some(((pw, ph, preview, None), img.src_width, img.src_height))
}

fn should_skip_image_url(url: &str) -> bool {
    let u = url.trim();
    if u.is_empty() {
        return true;
    }
    let low = u.to_ascii_lowercase();
    if low.starts_with("javascript:") || low.starts_with("about:") {
        return true;
    }
    if low.starts_with("data:") {
        return !is_supported_data_image_uri(u);
    }
    false
}

fn fetch_remote_image(abs_url: &str, cap_w: usize, cap_h: usize) -> Option<DecodedImgData> {
    if should_skip_image_url(abs_url) {
        return None;
    }
    if abs_url.trim().to_ascii_lowercase().starts_with("data:") {
        let (decoded, sw, sh) =
            decode_data_image_uri(abs_url, cap_w, cap_h, 0x001F_2328)?;
        let short_src = if abs_url.len() > 48 {
            &abs_url[..48]
        } else {
            abs_url
        };
        crate::serial_println!(
            "[wmos] chrome img ok src={} w={} h={} rgba=true",
            short_src,
            sw,
            sh
        );
        return Some(decoded);
    }
    let parsed = parse_url(abs_url);
    let is_local_file = matches!(parsed, ParsedUrl::File(_));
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
    let min_dim = if is_local_file { 1usize } else { 4usize };
    if webp_gbk::is_webp_bytes(&bytes) {
        let rgba = webp_gbk::decode_webp_rgba_to_dims(&bytes, cap_w.max(16), cap_h.max(16)).ok()?;
        if rgba.src_width < min_dim || rgba.src_height < min_dim {
            return None;
        }
        crate::serial_println!(
            "[wmos] chrome img ok src={} w={} h={} rgba=true",
            abs_url,
            rgba.src_width,
            rgba.src_height
        );
        return Some((rgba.width, rgba.height, rgba.pixels, Some(rgba.alpha)));
    }
    if is_png_bytes(&bytes) {
        let rgba = png::decode_png_rgba_to_dims(&bytes, cap_w.max(16), cap_h.max(16)).ok()?;
        if rgba.src_width < min_dim || rgba.src_height < min_dim {
            return None;
        }
        crate::serial_println!(
            "[wmos] chrome img ok src={} w={} h={} rgba=true",
            abs_url,
            rgba.src_width,
            rgba.src_height
        );
        return Some((rgba.width, rgba.height, rgba.pixels, Some(rgba.alpha)));
    }
    let low_path = abs_url
        .split('?')
        .next()
        .unwrap_or(abs_url)
        .split('#')
        .next()
        .unwrap_or(abs_url)
        .to_ascii_lowercase();
    let maybe_dec = if low_path.ends_with(".svg") || low_path.ends_with(".svgz") {
        Some(web_engine::maybe_decompress_http_body(&bytes))
    } else {
        None
    };
    let svg_probe = maybe_dec.as_deref().unwrap_or(&bytes);
    if let Some(svg_xml) = looks_like_svg_document(svg_probe) {
        let (tw, th) = infer_svg_target_dims(
            svg_xml,
            None,
            None,
            32,
            cap_w.clamp(16, 320),
            cap_h.clamp(16, 240),
        );
        let rgba = svg::rasterize_svg_rgba(svg_xml, tw, th, 0x001F_2328).ok()?;
        crate::serial_println!(
            "[wmos] chrome img ok src={} w={} h={} rgba=true",
            abs_url,
            rgba.width,
            rgba.height
        );
        return Some((rgba.width, rgba.height, rgba.pixels, Some(rgba.alpha)));
    }
    let img = wallpaper::decode_image(&bytes).ok()?;
    if img.src_width < min_dim || img.src_height < min_dim {
        return None;
    }
    let (pw, ph, preview) =
        downsample_image(img.width, img.height, &img.pixels, cap_w.max(16), cap_h.max(16));
    crate::serial_println!(
        "[wmos] chrome img ok src={} w={} h={}",
        abs_url,
        img.src_width,
        img.src_height
    );
    Some((pw, ph, preview, None))
}

fn parse_html_dim_attr(raw: &str) -> Option<usize> {
    let t = raw.trim().to_ascii_lowercase();
    if t.is_empty() || t.ends_with('%') || t == "auto" {
        return None;
    }
    let digits = t.strip_suffix("px").unwrap_or(&t).trim();
    digits.parse::<usize>().ok()
}

fn has_bool_attr(attrs: &str, name: &str) -> bool {
    let low = attrs.to_ascii_lowercase();
    let bytes = low.as_bytes();
    let nb = name.as_bytes();
    if nb.is_empty() || nb.len() > bytes.len() {
        return false;
    }
    let mut i = 0usize;
    while i + nb.len() <= bytes.len() {
        if &bytes[i..i + nb.len()] == nb {
            let prev_ok = i == 0 || bytes[i - 1].is_ascii_whitespace();
            let next_i = i + nb.len();
            let next_ok =
                next_i == bytes.len() || bytes[next_i].is_ascii_whitespace() || bytes[next_i] == b'=';
            if prev_ok && next_ok {
                return true;
            }
        }
        i += 1;
    }
    false
}

fn style_has_visibility_hidden(style: &str) -> bool {
    for decl in style.split(';') {
        if let Some((k, v)) = decl.split_once(':') {
            if k.trim().eq_ignore_ascii_case("visibility")
                && v.trim().eq_ignore_ascii_case("hidden")
            {
                return true;
            }
        }
    }
    false
}

fn is_void_html_tag(tag: &str) -> bool {
    matches!(
        tag,
        "area"
            | "base"
            | "br"
            | "col"
            | "embed"
            | "hr"
            | "img"
            | "input"
            | "link"
            | "meta"
            | "param"
            | "source"
            | "track"
            | "wbr"
    )
}

fn classes_hint_nav(classes: &str) -> bool {
    for tok in classes.split_ascii_whitespace() {
        let low = tok.to_ascii_lowercase();
        if low == "nav"
            || low == "navbar"
            || low == "menu"
            || low == "topbar"
            || low == "channels"
            || low.starts_with("nav-")
            || low.starts_with("nav_")
            || low.ends_with("-nav")
            || low.ends_with("_nav")
            || low.contains("channel-list")
            || low.contains("nav-list")
            || low.contains("main-nav")
        {
            return true;
        }
    }
    false
}

fn collect_page_css(html: &str, base_url: Option<&str>) -> BrowserCssEngine {
    let mut css = BrowserCssEngine::new();
    let bytes = html.as_bytes();
    let len = bytes.len();
    let mut pos = 0usize;
    let mut ext_css_count = 0usize;
    let mut total_css_bytes = 0usize;
    let can_fetch_ext = base_url.map_or(false, |u| {
        u.starts_with("http://") || u.starts_with("https://") || u.starts_with("file://")
    });

    while pos < len && total_css_bytes < 64 * 1024 {
        let Some(rel_lt) = bytes[pos..].iter().position(|&b| b == b'<') else {
            break;
        };
        pos += rel_lt;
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
        if tag_trim.is_empty()
            || tag_trim.starts_with('/')
            || tag_trim.starts_with('!')
            || tag_trim.starts_with('?')
        {
            continue;
        }
        let inner = tag_trim.trim_end_matches('/').trim();
        let name_end = inner
            .find(|c: char| c.is_ascii_whitespace() || c == '/')
            .unwrap_or(inner.len());
        let tag_name = inner[..name_end].to_ascii_lowercase();
        let attrs = &inner[name_end..];

        if tag_name == "style" {
            let (style_body, next_pos) = extract_until_close_tag(html, pos, b"style");
            let trimmed = style_body.trim();
            if !trimmed.is_empty() {
                total_css_bytes += trimmed.len();
                css.add_css(trimmed);
            }
            pos = next_pos;
        } else if tag_name == "link" && can_fetch_ext && ext_css_count < 4 {
            let is_sheet = extract_attr(attrs, "rel")
                .map_or(false, |r| contains_ci(&r, "stylesheet"));
            if is_sheet {
                if let Some(href) = extract_attr(attrs, "href") {
                    let abs = resolve_href(&href, base_url);
                    if !abs.is_empty() {
                        ext_css_count += 1;
                        if let Some(sheet_text) = fetch_url_text(&abs) {
                            total_css_bytes += sheet_text.len();
                            css.add_css(&sheet_text);
                        }
                    }
                }
            }
        }
    }
    css
}

fn extract_until_close_tag<'a>(html: &'a str, start: usize, close_name: &[u8]) -> (&'a str, usize) {
    let bytes = html.as_bytes();
    let len = bytes.len();
    let nlen = close_name.len();
    let mut i = start;
    while i + 2 + nlen <= len {
        if bytes[i] == b'<'
            && bytes[i + 1] == b'/'
            && bytes[i + 2..i + 2 + nlen].eq_ignore_ascii_case(close_name)
        {
            let after = i + 2 + nlen;
            if after < len
                && (bytes[after] == b'>' || bytes[after].is_ascii_whitespace())
            {
                let mut end = after;
                while end < len && bytes[end] != b'>' {
                    end += 1;
                }
                if end < len {
                    end += 1;
                }
                return (&html[start..i], end);
            }
        }
        i += 1;
    }
    (&html[start..], len)
}

type CardVisualStyle = (Color, Color, Color, bool, Option<(Color, Color, bool)>);

#[derive(Clone, Copy, PartialEq, Eq)]
enum HtmlFrameKind {
    Normal,
    Nav,
    Grid,
    Card,
    Table,
    Form,
}

struct HtmlElemFrame {
    tag: String,
    hidden: bool,
    kind: HtmlFrameKind,
    pushed_bold: bool,
    pushed_sticky: bool,
    prev_color: Option<Color>,
    prev_align_center: bool,
    prev_card_style: Option<CardVisualStyle>,
    prev_href: Option<String>,
    after_content: Option<String>,
    child_seq: usize,
}

struct NavCollector {
    items: Vec<NavItem>,
    bg: Option<Color>,
    fg: Option<Color>,
    border: Option<Color>,
    sticky: bool,
    shadow: bool,
    gradient: Option<(Color, Color, bool)>,
}

struct GridCollector {
    cols: usize,
    is_explicit_grid: bool,
    cards: Vec<GridCard>,
    direct_nav_items: Vec<NavItem>,
    bg: Option<Color>,
    fg: Option<Color>,
    border: Option<Color>,
    sticky: bool,
    shadow: bool,
    gradient: Option<(Color, Color, bool)>,
}

struct CardBuilder {
    title: String,
    snippet: String,
    href: Option<String>,
    thumb: Option<DecodedImgData>,
    bg: Option<Color>,
    fg: Option<Color>,
    border: Option<Color>,
    shadow: bool,
    gradient: Option<(Color, Color, bool)>,
    in_standalone_article: bool,
}

fn extract_nested_media_source(inner_html: &str) -> Option<String> {
    let bytes = inner_html.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        let Some(lt) = bytes[i..].iter().position(|&b| b == b'<') else {
            break;
        };
        i += lt;
        let Some(gt) = bytes[i + 1..].iter().position(|&b| b == b'>') else {
            break;
        };
        let raw_tag = inner_html[i + 1..i + 1 + gt].trim().trim_end_matches('/').trim();
        i = i + 1 + gt + 1;
        let nend = raw_tag
            .find(|c: char| c.is_ascii_whitespace())
            .unwrap_or(raw_tag.len());
        if raw_tag[..nend].eq_ignore_ascii_case("source") {
            if let Some(src) = extract_attr(&raw_tag[nend..], "src") {
                let s = src.trim();
                if !s.is_empty() {
                    return Some(String::from(s));
                }
            }
        }
    }
    None
}

fn derive_media_title(
    is_video: bool,
    explicit_title: Option<String>,
    src: &str,
    poster: Option<&str>,
) -> String {
    if let Some(t) = explicit_title {
        let clean = collapse_whitespace(&t);
        if !clean.is_empty() {
            return clean;
        }
    }
    let candidate = if !src.trim().is_empty() {
        src.trim()
    } else {
        poster.unwrap_or("")
    };
    let leaf = candidate
        .split('?')
        .next()
        .unwrap_or(candidate)
        .split('#')
        .next()
        .unwrap_or(candidate)
        .rsplit('/')
        .next()
        .unwrap_or("")
        .trim();
    if !leaf.is_empty() {
        return String::from(leaf);
    }
    String::from(if is_video { "HTML5 Video" } else { "HTML5 Audio" })
}

#[inline]
fn props_has_shadow(props: &BrowserCssProps) -> bool {
    props.box_shadow.map_or(false, |(_, _, _, _, a)| a > 0)
}

#[inline]
fn props_is_top_sticky(props: &BrowserCssProps) -> bool {
    matches!(
        props.position,
        CssPositionMode::Sticky | CssPositionMode::Fixed
    ) && props.top_px.unwrap_or(0) <= 48
}

struct TableBuilder {
    headers: Vec<String>,
    rows: Vec<Vec<String>>,
    cur_row: Vec<String>,
    cur_cell: String,
    row_all_th: bool,
    in_cell: bool,
}

#[allow(dead_code)]
fn parse_html(html: &str, base_url: Option<&str>) -> (Option<String>, Vec<PageBlock>) {
    let (t, b, _, _, _) = parse_html_full(html, base_url);
    (t, b)
}

fn parse_html_full(
    raw_html: &str,
    base_url: Option<&str>,
) -> (
    Option<String>,
    Vec<PageBlock>,
    Vec<FormMeta>,
    Option<Color>,
    Option<Color>,
) {
    const MAX_REMOTE_IMGS: usize = 24;

    // Live Non-VT-x <script> DOM + external <script src="..."> + inline WebAssembly pre-initializer
    let mut spa_mutated_buf: Option<String> = None;
    let mut spa_canvas_fallback: Option<(usize, usize, Vec<Color>, Vec<u8>)> = None;
    if raw_html.len() <= 64 * 1024 && contains_ci(raw_html, "<script") {
        let can_fetch_ext = base_url.map_or(false, |u| {
            u.starts_with("http://") || u.starts_with("https://") || u.starts_with("file://")
        });
        let spa_rt = if can_fetch_ext && contains_ci(raw_html, "src=") {
            let base = base_url.unwrap_or("");
            let mut fetched_urls: Vec<String> = Vec::new();
            web_engine::NativeSpaRuntime::from_html_with_external_scripts(raw_html, 4, |src| {
                let abs = resolve_href(src, Some(base));
                if abs.is_empty() || fetched_urls.iter().any(|u| u == &abs) {
                    return None;
                }
                fetched_urls.push(abs.clone());
                fetch_url_text(&abs)
            })
        } else {
            web_engine::NativeSpaRuntime::from_html(raw_html)
        };
        if spa_rt.mutation_count > 0 {
            spa_mutated_buf = Some(spa_rt.doc.serialize_html());
        }
        if let Some(ctx) = spa_rt.first_rendered_canvas() {
            let (px, al) = ctx.to_color_alpha_buffers();
            spa_canvas_fallback = Some((ctx.width, ctx.height, px, al));
        }
    }
    let html: &str = spa_mutated_buf.as_deref().unwrap_or(raw_html);

    let css = collect_page_css(html, base_url);
    let (mut page_bg, mut page_fg) = css.body_colors();

    let bytes = html.as_bytes();
    let len = bytes.len();
    let mut pos = 0usize;

    let mut page_title: Option<String> = None;
    let mut blocks: Vec<PageBlock> = Vec::new();
    let mut forms: Vec<FormMeta> = Vec::new();
    let mut stack: Vec<HtmlElemFrame> = Vec::new();
    let mut hidden_depth = 0usize;
    let mut in_head = false;
    let mut in_title = false;
    let mut title_buf = String::new();
    let mut in_pre = false;
    let mut in_code = false;
    let mut heading_level: u8 = 0;
    let mut in_list_item = false;
    let mut bold_depth = 0usize;
    let mut active_href: Option<String> = None;
    let mut inline_color: Option<Color> = None;
    let mut align_center = false;
    let mut active_form: Option<usize> = None;
    let mut active_button: Option<(Option<String>, Option<usize>, Color)> = None;
    let mut button_buf = String::new();
    let mut active_card_style: Option<CardVisualStyle> = None;
    let mut sticky_depth: usize = 0;
    let mut root_child_seq: usize = 0;

    let mut inline_spans: Vec<InlineSpan> = Vec::new();
    let mut pre_buf = String::new();

    let mut nav_collector: Option<NavCollector> = None;
    let mut nav_link_buf = String::new();
    let mut nav_link_href: Option<String> = None;
    let mut nav_link_bold = false;

    let mut grid_collector: Option<GridCollector> = None;
    let mut card_builder: Option<CardBuilder> = None;
    let mut pending_articles: Vec<GridCard> = Vec::new();
    let mut table_builder: Option<TableBuilder> = None;

    let mut remote_img_count: usize = 0;
    let mut img_cache: Vec<(String, Option<DecodedImgData>)> = Vec::new();
    let mut canvas_dims: Option<(usize, usize)> = None;
    let mut collected_scripts: Vec<String> = Vec::new();

    let flush_pending_articles = |pending: &mut Vec<GridCard>, out: &mut Vec<PageBlock>| {
        if pending.is_empty() {
            return;
        }
        let cards = core::mem::take(pending);
        if cards.len() >= 2 {
            let cols = if cards.len() >= 6 { 3 } else { 2 };
            out.push(PageBlock::CardGrid { cols, cards });
        } else if let Some(card) = cards.into_iter().next() {
            if let Some((w, h, px, al)) = card.thumb {
                out.push(PageBlock::Image {
                    w,
                    h,
                    pixels: px,
                    alpha: al,
                    disp_w_hint: None,
                    disp_h_hint: None,
                    standalone_photo: false,
                    source: card.href.clone().unwrap_or_default(),
                });
            }
            if !card.title.is_empty() {
                if let Some(href) = card.href {
                    out.push(PageBlock::Link {
                        text: card.title,
                        href,
                    });
                } else {
                    out.push(PageBlock::Heading(3, card.title));
                }
            }
            if !card.snippet.is_empty() {
                out.push(PageBlock::Paragraph(card.snippet));
            }
        }
    };

    let flush_inline = |spans: &mut Vec<InlineSpan>,
                        pbuf: &mut String,
                        blocks_out: &mut Vec<PageBlock>,
                        pending_arts: &mut Vec<GridCard>,
                        h_lvl: u8,
                        pre_mode: bool,
                        code_mode: bool,
                        li_mode: bool,
                        centered: bool,
                        card_style: Option<CardVisualStyle>| {
        if pre_mode {
            let raw = core::mem::take(pbuf);
            spans.clear();
            if !raw.trim().is_empty() {
                flush_pending_articles(pending_arts, blocks_out);
                blocks_out.push(PageBlock::Code(raw));
            }
            return;
        }
        let taken = core::mem::take(spans);
        if taken.is_empty() {
            return;
        }
        // Normalize whitespace across spans while preserving inter-span single spaces
        let mut norm: Vec<InlineSpan> = Vec::new();
        for mut sp in taken {
            if sp.icon.is_some() {
                norm.push(sp);
                continue;
            }
            let lead_ws = sp.text.chars().next().map_or(false, |c| c.is_ascii_whitespace());
            let trail_ws = sp.text.chars().last().map_or(false, |c| c.is_ascii_whitespace());
            let col = collapse_whitespace(&sp.text);
            if col.is_empty() {
                if !norm.is_empty() {
                    if let Some(prev) = norm.last_mut() {
                        if prev.icon.is_none() && !prev.text.ends_with(' ') {
                            prev.text.push(' ');
                        }
                    }
                }
                continue;
            }
            let mut txt = String::new();
            if lead_ws && !norm.is_empty() {
                if let Some(prev) = norm.last() {
                    if prev.icon.is_none() && !prev.text.ends_with(' ') {
                        txt.push(' ');
                    }
                }
            }
            txt.push_str(&col);
            if trail_ws {
                txt.push(' ');
            }
            sp.text = txt;
            norm.push(sp);
        }
        while let Some(last) = norm.last_mut() {
            if last.icon.is_none() {
                while last.text.ends_with(' ') {
                    last.text.pop();
                }
                if last.text.is_empty() {
                    norm.pop();
                    continue;
                }
            }
            break;
        }
        if let Some(first) = norm.first_mut() {
            if first.icon.is_none() {
                let trimmed = first.text.trim_start();
                if trimmed.len() != first.text.len() {
                    first.text = String::from(trimmed);
                }
            }
        }
        if norm.is_empty() {
            return;
        }

        flush_pending_articles(pending_arts, blocks_out);

        if h_lvl > 0 || code_mode {
            let mut joined = String::new();
            for sp in &norm {
                joined.push_str(&sp.text);
            }
            let clean = collapse_whitespace(&joined);
            if !clean.is_empty() {
                if h_lvl > 0 {
                    blocks_out.push(PageBlock::Heading(h_lvl, clean));
                } else {
                    blocks_out.push(PageBlock::Code(clean));
                }
            }
            return;
        }

        if let Some((bg, fg, accent, shadow, gradient)) = card_style {
            let mut joined = String::new();
            for sp in &norm {
                joined.push_str(&sp.text);
            }
            let clean = collapse_whitespace(&joined);
            if !clean.is_empty() {
                blocks_out.push(PageBlock::StyledCard {
                    title: String::new(),
                    body: clean,
                    bg,
                    fg,
                    accent,
                    shadow,
                    gradient,
                });
            }
            return;
        }

        if norm.len() == 1 && !centered {
            let only = &norm[0];
            if only.icon.is_none() && !only.bold && only.color.is_none() {
                if let Some(ref href) = only.href {
                    blocks_out.push(PageBlock::Link {
                        text: only.text.clone(),
                        href: href.clone(),
                    });
                    return;
                } else {
                    let txt = if li_mode {
                        format!("- {}", only.text)
                    } else {
                        only.text.clone()
                    };
                    blocks_out.push(PageBlock::Paragraph(txt));
                    return;
                }
            }
        }

        if li_mode {
            if let Some(first) = norm.first_mut() {
                if first.icon.is_none() {
                    first.text.insert_str(0, "- ");
                }
            }
        }
        blocks_out.push(PageBlock::RichLine {
            spans: norm,
            align_center: centered,
        });
    };

    let flush_nav = |nav_opt: &mut Option<NavCollector>,
                     out: &mut Vec<PageBlock>,
                     pending_arts: &mut Vec<GridCard>| {
        if let Some(nav) = nav_opt.take() {
            if !nav.items.is_empty() {
                flush_pending_articles(pending_arts, out);
                out.push(PageBlock::NavRow {
                    items: nav.items,
                    bg: nav.bg,
                    fg: nav.fg,
                    border: nav.border,
                    sticky: nav.sticky,
                    shadow: nav.shadow,
                    gradient: nav.gradient,
                });
            }
        }
    };

    let finish_card = |card_opt: &mut Option<CardBuilder>,
                       grid_opt: &mut Option<GridCollector>,
                       pending_arts: &mut Vec<GridCard>| {
        if let Some(cb) = card_opt.take() {
            let has_any = !cb.title.is_empty() || !cb.snippet.is_empty() || cb.thumb.is_some();
            if has_any {
                let card = GridCard {
                    title: collapse_whitespace(&cb.title),
                    snippet: collapse_whitespace(&cb.snippet),
                    href: cb.href,
                    thumb: cb.thumb,
                    bg: cb.bg,
                    fg: cb.fg,
                    border: cb.border,
                    shadow: cb.shadow,
                    gradient: cb.gradient,
                };
                if let Some(ref mut g) = grid_opt {
                    g.cards.push(card);
                } else if cb.in_standalone_article {
                    pending_arts.push(card);
                }
            }
        }
    };

    let flush_grid = |grid_opt: &mut Option<GridCollector>,
                      out: &mut Vec<PageBlock>,
                      pending_arts: &mut Vec<GridCard>| {
        if let Some(g) = grid_opt.take() {
            if !g.cards.is_empty() {
                flush_pending_articles(pending_arts, out);
                let all_short_nav = !g.is_explicit_grid
                    && g.cards.iter().all(|c| {
                        c.snippet.is_empty()
                            && c.thumb.is_none()
                            && c.href.is_some()
                            && !c.title.is_empty()
                            && c.title.chars().count() <= 18
                    });
                if all_short_nav {
                    let items: Vec<NavItem> = g
                        .cards
                        .into_iter()
                        .filter_map(|c| {
                            Some(NavItem {
                                label: c.title,
                                href: c.href?,
                                bold: false,
                            })
                        })
                        .collect();
                    if !items.is_empty() {
                        out.push(PageBlock::NavRow {
                            items,
                            bg: g.bg,
                            fg: g.fg,
                            border: g.border,
                            sticky: g.sticky,
                            shadow: g.shadow,
                            gradient: g.gradient,
                        });
                    }
                } else {
                    out.push(PageBlock::CardGrid {
                        cols: g.cols,
                        cards: g.cards,
                    });
                }
            } else if !g.direct_nav_items.is_empty() {
                flush_pending_articles(pending_arts, out);
                out.push(PageBlock::NavRow {
                    items: g.direct_nav_items,
                    bg: g.bg,
                    fg: g.fg,
                    border: g.border,
                    sticky: g.sticky,
                    shadow: g.shadow,
                    gradient: g.gradient,
                });
            }
        }
    };

    let flush_table = |tbl_opt: &mut Option<TableBuilder>,
                       out: &mut Vec<PageBlock>,
                       pending_arts: &mut Vec<GridCard>| {
        if let Some(mut tbl) = tbl_opt.take() {
            if tbl.in_cell {
                tbl.cur_row.push(collapse_whitespace(&tbl.cur_cell));
                tbl.cur_cell.clear();
            }
            if !tbl.cur_row.is_empty() {
                if tbl.row_all_th && tbl.headers.is_empty() {
                    tbl.headers = core::mem::take(&mut tbl.cur_row);
                } else {
                    tbl.rows.push(core::mem::take(&mut tbl.cur_row));
                }
            }
            if !tbl.headers.is_empty() || !tbl.rows.is_empty() {
                flush_pending_articles(pending_arts, out);
                out.push(PageBlock::Table {
                    headers: tbl.headers,
                    rows: tbl.rows,
                });
            }
        }
    };

    let fetch_cached_img = |abs_url: &str,
                            cap_w: usize,
                            cap_h: usize,
                            count: &mut usize,
                            cache: &mut Vec<(String, Option<DecodedImgData>)>|
     -> Option<DecodedImgData> {
        if let Some((_, cached)) = cache.iter().find(|(u, _)| u == abs_url) {
            return cached.clone();
        }
        if *count >= MAX_REMOTE_IMGS {
            return None;
        }
        let fetched = fetch_remote_image(abs_url, cap_w, cap_h);
        if fetched.is_some() {
            *count += 1;
        }
        if cache.len() < MAX_REMOTE_IMGS * 2 {
            cache.push((String::from(abs_url), fetched.clone()));
        }
        fetched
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

            let tag_open_pos = pos;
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
            let self_closing = !is_closing && tag_trim.ends_with('/');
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

            // Raw-text tags always consumed up to matching close tag
            if !is_closing && tag_name == "script" {
                let has_src = extract_attr(attrs, "src").is_some();
                let (script_body, next_pos) = extract_until_close_script(html, pos);
                if !has_src && hidden_depth == 0 {
                    let trimmed = script_body.trim();
                    if !trimmed.is_empty() && collected_scripts.len() < 8 {
                        collected_scripts.push(String::from(trimmed));
                    }
                }
                pos = next_pos;
                continue;
            }
            if !is_closing && tag_name == "style" {
                let (_, next_pos) = extract_until_close_tag(html, pos, b"style");
                pos = next_pos;
                continue;
            }
            if !is_closing && tag_name == "svg" {
                let next_pos = if self_closing {
                    pos
                } else {
                    let (_, np) = extract_until_close_tag(html, pos, b"svg");
                    np
                };
                let svg_slice = &html[tag_open_pos..next_pos];
                pos = next_pos;
                if hidden_depth == 0 && !in_head && svg_slice.len() <= 16 * 1024 {
                    let id_opt = extract_attr(attrs, "id");
                    let classes = extract_attr(attrs, "class").unwrap_or_default();
                    let inline_style = extract_attr(attrs, "style").unwrap_or_default();
                    let props = css.resolve(&tag_name, id_opt.as_deref(), &classes, &inline_style);
                    let aria_hidden = extract_attr(attrs, "aria-hidden")
                        .map_or(false, |v| v.trim().eq_ignore_ascii_case("true"));
                    if !props.display_none
                        && !style_has_visibility_hidden(&inline_style)
                        && !has_bool_attr(attrs, "hidden")
                        && !aria_hidden
                    {
                        let attr_w = extract_attr(attrs, "width")
                            .and_then(|s| parse_html_dim_attr(&s))
                            .or(props.width_px);
                        let attr_h = extract_attr(attrs, "height")
                            .and_then(|s| parse_html_dim_attr(&s))
                            .or(props.height_px);
                        let (tw, th) =
                            infer_svg_target_dims(svg_slice, attr_w, attr_h, 24, 320, 240);
                        let cur_rgb = props
                            .fg_color
                            .or(inline_color)
                            .map_or(0x001F_2328, |c| {
                                ((c.r as u32) << 16) | ((c.g as u32) << 8) | (c.b as u32)
                            });
                        if let Ok(rgba) = svg::rasterize_svg_rgba(svg_slice, tw, th, cur_rgb) {
                            if let Some(ref mut cb) = card_builder {
                                if cb.thumb.is_none() {
                                    cb.thumb = Some((
                                        rgba.width,
                                        rgba.height,
                                        rgba.pixels,
                                        Some(rgba.alpha),
                                    ));
                                }
                            } else if !inline_spans.is_empty() && tw <= 32 && th <= 32 {
                                inline_spans.push(InlineSpan {
                                    text: String::new(),
                                    href: active_href.clone(),
                                    bold: false,
                                    color: None,
                                    icon: Some((
                                        rgba.width,
                                        rgba.height,
                                        rgba.pixels,
                                        Some(rgba.alpha),
                                    )),
                                });
                            } else if table_builder.is_none() && nav_collector.is_none() {
                                flush_inline(
                                    &mut inline_spans,
                                    &mut pre_buf,
                                    &mut blocks,
                                    &mut pending_articles,
                                    heading_level,
                                    in_pre,
                                    in_code,
                                    in_list_item,
                                    align_center,
                                    active_card_style,
                                );
                                flush_pending_articles(&mut pending_articles, &mut blocks);
                                blocks.push(PageBlock::Image {
                                    w: rgba.width,
                                    h: rgba.height,
                                    pixels: rgba.pixels,
                                    alpha: Some(rgba.alpha),
                                    disp_w_hint: Some(tw),
                                    disp_h_hint: Some(th),
                                    standalone_photo: false,
                                    source: String::from("inline://svg"),
                                });
                            }
                        }
                    }
                }
                continue;
            }
            if !is_closing && (tag_name == "video" || tag_name == "audio") {
                let is_video = tag_name == "video";
                let (media_inner, next_pos) = if self_closing {
                    ("", pos)
                } else {
                    extract_until_close_tag(html, pos, tag_name.as_bytes())
                };
                pos = next_pos;
                if hidden_depth == 0 && !in_head {
                    let id_opt = extract_attr(attrs, "id");
                    let classes = extract_attr(attrs, "class").unwrap_or_default();
                    let inline_style = extract_attr(attrs, "style").unwrap_or_default();
                    let props = css.resolve(&tag_name, id_opt.as_deref(), &classes, &inline_style);
                    if !props.display_none
                        && !style_has_visibility_hidden(&inline_style)
                        && !has_bool_attr(attrs, "hidden")
                    {
                        let raw_src = extract_attr(attrs, "src")
                            .filter(|s| !s.trim().is_empty())
                            .or_else(|| extract_nested_media_source(media_inner))
                            .unwrap_or_default();
                        let poster_opt = extract_attr(attrs, "poster")
                            .filter(|s| !s.trim().is_empty());
                        let title_attr = extract_attr(attrs, "title")
                            .or_else(|| extract_attr(attrs, "aria-label"));
                        let autoplay = has_bool_attr(attrs, "autoplay");
                        let resolved_src = if raw_src.trim().is_empty() {
                            String::new()
                        } else {
                            resolve_href(&raw_src, base_url)
                        };
                        let title = derive_media_title(
                            is_video,
                            title_attr,
                            &raw_src,
                            poster_opt.as_deref(),
                        );
                        flush_nav(&mut nav_collector, &mut blocks, &mut pending_articles);
                        flush_inline(
                            &mut inline_spans,
                            &mut pre_buf,
                            &mut blocks,
                            &mut pending_articles,
                            heading_level,
                            in_pre,
                            in_code,
                            in_list_item,
                            align_center,
                            active_card_style,
                        );
                        flush_pending_articles(&mut pending_articles, &mut blocks);
                        blocks.push(PageBlock::MediaEmbed {
                            is_video,
                            src: resolved_src,
                            title,
                            playing: autoplay,
                            progress_pct: if autoplay { 20 } else { 0 },
                        });
                    }
                }
                continue;
            }
            if !is_closing && matches!(tag_name.as_str(), "noscript" | "template" | "iframe")
            {
                let close_b = tag_name.as_bytes();
                let (_, next_pos) = extract_until_close_tag(html, pos, close_b);
                pos = next_pos;
                continue;
            }

            if tag_name == "head" {
                in_head = !is_closing;
                continue;
            }
            if tag_name == "body" {
                if !is_closing {
                    in_head = false;
                    if let Some(style) = extract_attr(attrs, "style") {
                        let (bg_o, fg_o) = parse_inline_style_colors(&style);
                        if bg_o.is_some() {
                            page_bg = bg_o;
                        }
                        if fg_o.is_some() {
                            page_fg = fg_o;
                        }
                    }
                }
                continue;
            }
            if tag_name == "title" {
                if !is_closing {
                    title_buf.clear();
                    in_title = true;
                } else if in_title {
                    let t = collapse_whitespace(&title_buf);
                    if !t.is_empty() {
                        page_title = Some(t);
                    }
                    title_buf.clear();
                    in_title = false;
                }
                continue;
            }

            // Closing tag handling with stack unwinding
            if is_closing {
                if tag_name == "button" {
                    if let Some((onclick, fidx, bg)) = active_button.take() {
                        let lbl = collapse_whitespace(&button_buf);
                        button_buf.clear();
                        if hidden_depth == 0 {
                            flush_pending_articles(&mut pending_articles, &mut blocks);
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
                    continue;
                }

                let search_from = stack.len().saturating_sub(20);
                let matched_stack_idx = stack[search_from..]
                    .iter()
                    .rposition(|f| f.tag == tag_name)
                    .map(|rel| search_from + rel);

                if hidden_depth == 0 {
                    if let Some(midx) = matched_stack_idx {
                        if let Some(after_s) = stack[midx].after_content.take() {
                            if !after_s.is_empty() {
                                if active_button.is_some() {
                                    button_buf.push_str(&after_s);
                                } else if nav_collector.is_some() && nav_link_href.is_some() {
                                    nav_link_buf.push_str(&after_s);
                                } else if let Some(ref mut tbl) = table_builder {
                                    if tbl.in_cell {
                                        tbl.cur_cell.push_str(&after_s);
                                    }
                                } else if let Some(ref mut cb) = card_builder {
                                    if !cb.title.is_empty() && cb.snippet.is_empty() {
                                        cb.title.push_str(&after_s);
                                    } else {
                                        cb.snippet.push_str(&after_s);
                                    }
                                } else if in_pre {
                                    pre_buf.push_str(&after_s);
                                } else {
                                    inline_spans.push(InlineSpan {
                                        text: after_s,
                                        href: active_href.clone(),
                                        bold: bold_depth > 0,
                                        color: inline_color,
                                        icon: None,
                                    });
                                }
                            }
                        }
                    }
                    if tag_name == "a" {
                        if nav_collector.is_some() {
                            if let Some(href) = nav_link_href.take() {
                                let lbl = collapse_whitespace(&nav_link_buf);
                                nav_link_buf.clear();
                                if !lbl.is_empty() {
                                    if let Some(ref mut nav) = nav_collector {
                                        nav.items.push(NavItem {
                                            label: lbl,
                                            href,
                                            bold: nav_link_bold,
                                        });
                                    }
                                }
                            }
                        } else if grid_collector.is_some() && card_builder.is_none() {
                            if let Some(href) = nav_link_href.take() {
                                let lbl = collapse_whitespace(&nav_link_buf);
                                nav_link_buf.clear();
                                if !lbl.is_empty() {
                                    if let Some(ref mut g) = grid_collector {
                                        g.direct_nav_items.push(NavItem {
                                            label: lbl,
                                            href,
                                            bold: nav_link_bold,
                                        });
                                    }
                                }
                            }
                        }
                    } else if let Some(ref mut tbl) = table_builder {
                        if tag_name == "td" || tag_name == "th" {
                            if tbl.in_cell {
                                tbl.cur_row.push(collapse_whitespace(&tbl.cur_cell));
                                tbl.cur_cell.clear();
                                tbl.in_cell = false;
                            }
                        } else if tag_name == "tr" {
                            if tbl.in_cell {
                                tbl.cur_row.push(collapse_whitespace(&tbl.cur_cell));
                                tbl.cur_cell.clear();
                                tbl.in_cell = false;
                            }
                            if !tbl.cur_row.is_empty() {
                                if tbl.row_all_th && tbl.headers.is_empty() {
                                    tbl.headers = core::mem::take(&mut tbl.cur_row);
                                } else {
                                    tbl.rows.push(core::mem::take(&mut tbl.cur_row));
                                }
                            }
                        }
                    }

                    if matches!(
                        tag_name.as_str(),
                        "h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "p" | "div" | "section" | "article"
                            | "header" | "footer" | "li" | "pre" | "code" | "blockquote" | "main"
                    ) && nav_collector.is_none()
                        && card_builder.is_none()
                        && table_builder.is_none()
                    {
                        flush_inline(
                            &mut inline_spans,
                            &mut pre_buf,
                            &mut blocks,
                            &mut pending_articles,
                            heading_level,
                            in_pre,
                            in_code,
                            in_list_item,
                            align_center,
                            active_card_style,
                        );
                    }
                }

                if matches!(tag_name.as_str(), "h1" | "h2" | "h3" | "h4" | "h5" | "h6") {
                    heading_level = 0;
                } else if tag_name == "li" {
                    in_list_item = false;
                } else if tag_name == "pre" {
                    in_pre = false;
                } else if tag_name == "code" && !in_pre {
                    in_code = false;
                }

                // Unwind matching element frame from stack (bounded search)
                if let Some(match_idx) = matched_stack_idx {
                    while stack.len() > match_idx {
                        if let Some(frame) = stack.pop() {
                            if frame.hidden {
                                hidden_depth = hidden_depth.saturating_sub(1);
                            }
                            if frame.pushed_bold {
                                bold_depth = bold_depth.saturating_sub(1);
                            }
                            if frame.pushed_sticky {
                                sticky_depth = sticky_depth.saturating_sub(1);
                            }
                            inline_color = frame.prev_color;
                            align_center = frame.prev_align_center;
                            active_card_style = frame.prev_card_style;
                            if frame.tag == "a" {
                                active_href = frame.prev_href;
                            }
                            match frame.kind {
                                HtmlFrameKind::Nav => {
                                    flush_nav(&mut nav_collector, &mut blocks, &mut pending_articles);
                                }
                                HtmlFrameKind::Card => {
                                    finish_card(
                                        &mut card_builder,
                                        &mut grid_collector,
                                        &mut pending_articles,
                                    );
                                }
                                HtmlFrameKind::Grid => {
                                    finish_card(
                                        &mut card_builder,
                                        &mut grid_collector,
                                        &mut pending_articles,
                                    );
                                    flush_grid(
                                        &mut grid_collector,
                                        &mut blocks,
                                        &mut pending_articles,
                                    );
                                }
                                HtmlFrameKind::Table => {
                                    flush_table(
                                        &mut table_builder,
                                        &mut blocks,
                                        &mut pending_articles,
                                    );
                                }
                                HtmlFrameKind::Form => {
                                    active_form = None;
                                }
                                HtmlFrameKind::Normal => {}
                            }
                        }
                    }
                }
                continue;
            }

            // Opening tag: compute CSS props & hidden state (with sibling child index for :first-child / :nth-child)
            let child_idx = if let Some(parent_frame) = stack.last_mut() {
                let ci = parent_frame.child_seq;
                parent_frame.child_seq = parent_frame.child_seq.saturating_add(1);
                ci
            } else {
                let ci = root_child_seq;
                root_child_seq = root_child_seq.saturating_add(1);
                ci
            };
            let id_opt = extract_attr(attrs, "id");
            let classes = extract_attr(attrs, "class").unwrap_or_default();
            let inline_style = extract_attr(attrs, "style").unwrap_or_default();
            let props = css.resolve_with_state(
                &tag_name,
                id_opt.as_deref(),
                &classes,
                &inline_style,
                child_idx,
                child_idx.saturating_add(2),
                false,
            );

            let aria_hidden = extract_attr(attrs, "aria-hidden")
                .map_or(false, |v| v.trim().eq_ignore_ascii_case("true"));
            let is_hidden_elem = props.display_none
                || style_has_visibility_hidden(&inline_style)
                || has_bool_attr(attrs, "hidden")
                || aria_hidden;

            let is_void = self_closing || is_void_html_tag(&tag_name);

            if hidden_depth > 0 || is_hidden_elem {
                if !is_void {
                    if is_hidden_elem {
                        hidden_depth += 1;
                    }
                    stack.push(HtmlElemFrame {
                        tag: tag_name,
                        hidden: is_hidden_elem,
                        kind: HtmlFrameKind::Normal,
                        pushed_bold: false,
                        pushed_sticky: false,
                        prev_color: inline_color,
                        prev_align_center: align_center,
                        prev_card_style: active_card_style,
                        prev_href: active_href.clone(),
                        after_content: None,
                        child_seq: 0,
                    });
                }
                continue;
            }

            // Void / special non-container elements
            match tag_name.as_str() {
                "hr" => {
                    if nav_collector.is_none() && card_builder.is_none() && table_builder.is_none()
                    {
                        flush_inline(
                            &mut inline_spans,
                            &mut pre_buf,
                            &mut blocks,
                            &mut pending_articles,
                            heading_level,
                            in_pre,
                            in_code,
                            in_list_item,
                            align_center,
                            active_card_style,
                        );
                        flush_pending_articles(&mut pending_articles, &mut blocks);
                        blocks.push(PageBlock::Rule);
                    }
                    continue;
                }
                "br" => {
                    if in_pre {
                        pre_buf.push('\n');
                    } else if let Some(ref mut cb) = card_builder {
                        if !cb.snippet.is_empty() && !cb.snippet.ends_with(' ') {
                            cb.snippet.push(' ');
                        }
                    } else if let Some(ref mut tbl) = table_builder {
                        if tbl.in_cell && !tbl.cur_cell.ends_with(' ') {
                            tbl.cur_cell.push(' ');
                        }
                    } else if nav_collector.is_none() {
                        flush_inline(
                            &mut inline_spans,
                            &mut pre_buf,
                            &mut blocks,
                            &mut pending_articles,
                            heading_level,
                            in_pre,
                            in_code,
                            in_list_item,
                            align_center,
                            active_card_style,
                        );
                    }
                    continue;
                }
                "img" => {
                    let lazy_alt = extract_attr(attrs, "data-src")
                        .or_else(|| extract_attr(attrs, "data-original"))
                        .filter(|s| !s.trim().is_empty());
                    let raw_src = extract_attr(attrs, "src")
                        .filter(|s| {
                            let t = s.trim();
                            if t.is_empty() {
                                return false;
                            }
                            let low = t.to_ascii_lowercase();
                            if low.starts_with("data:") {
                                if lazy_alt.is_some() && low.starts_with("data:image/gif") {
                                    return false;
                                }
                                return is_supported_data_image_uri(t);
                            }
                            true
                        })
                        .or(lazy_alt);
                    if let Some(src) = raw_src {
                        let attr_w = extract_attr(attrs, "width")
                            .and_then(|s| parse_html_dim_attr(&s))
                            .or(props.width_px);
                        let attr_h = extract_attr(attrs, "height")
                            .and_then(|s| parse_html_dim_attr(&s))
                            .or(props.height_px);
                        // Skip explicit tracking pixels (<4px) before any network I/O
                        let is_tracker = attr_w.map_or(false, |w| w < 4)
                            || attr_h.map_or(false, |h| h < 4);
                        if !is_tracker {
                            let abs = resolve_href(&src, base_url);
                            let cap_w = attr_w.unwrap_or(480).clamp(16, 480);
                            let cap_h = attr_h.unwrap_or(320).clamp(16, 320);
                            if let Some((pw, ph, pixels, alpha)) = fetch_cached_img(
                                &abs,
                                cap_w,
                                cap_h,
                                &mut remote_img_count,
                                &mut img_cache,
                            ) {
                                if let Some(ref mut cb) = card_builder {
                                    if cb.thumb.is_none() {
                                        cb.thumb = Some((pw, ph, pixels, alpha));
                                    }
                                } else if nav_collector.is_some() {
                                    // Keep nav bar crisp & clean (logo image precedes nav if needed)
                                    let disp_w = attr_w.unwrap_or(pw);
                                    let disp_h = attr_h.unwrap_or(ph);
                                    if disp_w <= 180 && disp_h <= 48 {
                                        if let Some(nav) = nav_collector.as_ref() {
                                            if nav.items.is_empty() {
                                                flush_pending_articles(
                                                    &mut pending_articles,
                                                    &mut blocks,
                                                );
                                                blocks.push(PageBlock::Image {
                                                    w: pw,
                                                    h: ph,
                                                    pixels,
                                                    alpha,
                                                    disp_w_hint: attr_w,
                                                    disp_h_hint: attr_h,
                                                    standalone_photo: false,
                                                    source: abs,
                                                });
                                            }
                                        }
                                    }
                                } else if !inline_spans.is_empty()
                                    && attr_w.unwrap_or(pw) <= 32
                                    && attr_h.unwrap_or(ph) <= 32
                                {
                                    inline_spans.push(InlineSpan {
                                        text: String::new(),
                                        href: active_href.clone(),
                                        bold: false,
                                        color: None,
                                        icon: Some((pw, ph, pixels, alpha)),
                                    });
                                } else if table_builder.is_none() {
                                    flush_inline(
                                        &mut inline_spans,
                                        &mut pre_buf,
                                        &mut blocks,
                                        &mut pending_articles,
                                        heading_level,
                                        in_pre,
                                        in_code,
                                        in_list_item,
                                        align_center,
                                        active_card_style,
                                    );
                                    flush_pending_articles(&mut pending_articles, &mut blocks);
                                    blocks.push(PageBlock::Image {
                                        w: pw,
                                        h: ph,
                                        pixels,
                                        alpha,
                                        disp_w_hint: attr_w,
                                        disp_h_hint: attr_h,
                                        standalone_photo: false,
                                        source: abs,
                                    });
                                }
                            }
                        }
                    }
                    continue;
                }
                "input" => {
                    flush_nav(&mut nav_collector, &mut blocks, &mut pending_articles);
                    flush_inline(
                        &mut inline_spans,
                        &mut pre_buf,
                        &mut blocks,
                        &mut pending_articles,
                        heading_level,
                        in_pre,
                        in_code,
                        in_list_item,
                        align_center,
                        active_card_style,
                    );
                    flush_pending_articles(&mut pending_articles, &mut blocks);
                    let itype = extract_attr(attrs, "type")
                        .unwrap_or_else(|| String::from("text"))
                        .to_ascii_lowercase();
                    if itype == "submit" || itype == "button" {
                        let label = extract_attr(attrs, "value")
                            .unwrap_or_else(|| String::from("Submit"));
                        let onclick = extract_attr(attrs, "onclick");
                        let bg = props.bg_color.unwrap_or(Color::rgb(26, 115, 232));
                        blocks.push(PageBlock::ActionButton {
                            label,
                            onclick_js: onclick,
                            form_idx: active_form,
                            bg,
                        });
                    } else if itype != "hidden" {
                        let id = id_opt.unwrap_or_default();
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
                    continue;
                }
                "canvas" => {
                    if !self_closing {
                        let (_, next_p) = extract_until_close_tag(html, pos, b"canvas");
                        pos = next_p;
                    }
                    let cw = extract_attr(attrs, "width")
                        .and_then(|s| parse_html_dim_attr(&s))
                        .or(props.width_px)
                        .unwrap_or(240)
                        .clamp(48, 360);
                    let ch = extract_attr(attrs, "height")
                        .and_then(|s| parse_html_dim_attr(&s))
                        .or(props.height_px)
                        .unwrap_or(120)
                        .clamp(48, 240);
                    if let Some(webgl_spec) = extract_attr(attrs, "data-webgl")
                        .or_else(|| extract_attr(attrs, "data-shader"))
                    {
                        let mut gl = web_engine::WebGlLiteContext::new(cw, ch);
                        let _ = gl.render_preset_scene(&webgl_spec);
                        let (pixels, alpha) = gl.to_color_alpha_buffers();
                        if let Some(ref mut cb) = card_builder {
                            if cb.thumb.is_none() {
                                cb.thumb = Some((cw, ch, pixels, Some(alpha)));
                            }
                        } else if table_builder.is_none() && nav_collector.is_none() {
                            flush_inline(
                                &mut inline_spans,
                                &mut pre_buf,
                                &mut blocks,
                                &mut pending_articles,
                                heading_level,
                                in_pre,
                                in_code,
                                in_list_item,
                                align_center,
                                active_card_style,
                            );
                            flush_pending_articles(&mut pending_articles, &mut blocks);
                            blocks.push(PageBlock::Image {
                                w: cw,
                                h: ch,
                                pixels,
                                alpha: Some(alpha),
                                disp_w_hint: Some(cw),
                                disp_h_hint: Some(ch),
                                standalone_photo: false,
                                source: format!(
                                    "canvas://webgl-q16/{}",
                                    if webgl_spec.trim().is_empty() {
                                        "cube"
                                    } else {
                                        webgl_spec.trim()
                                    }
                                ),
                            });
                        }
                    } else {
                        canvas_dims = Some((cw.clamp(64, 320), ch.clamp(48, 180)));
                    }
                    continue;
                }
                "meta" | "link" | "base" | "source" | "col" | "area" | "param" | "track"
                | "wbr" => {
                    continue;
                }
                _ => {}
            }

            if tag_name == "button" {
                flush_nav(&mut nav_collector, &mut blocks, &mut pending_articles);
                flush_inline(
                    &mut inline_spans,
                    &mut pre_buf,
                    &mut blocks,
                    &mut pending_articles,
                    heading_level,
                    in_pre,
                    in_code,
                    in_list_item,
                    align_center,
                    active_card_style,
                );
                let onclick = extract_attr(attrs, "onclick");
                let btype = extract_attr(attrs, "type")
                    .unwrap_or_else(|| String::from("submit"))
                    .to_ascii_lowercase();
                let style_bg = props.bg_color.unwrap_or(Color::rgb(26, 115, 232));
                let fidx = if btype == "button" { None } else { active_form };
                active_button = Some((onclick, fidx, style_bg));
                button_buf.clear();
                continue;
            }

            // Container & inline element entry
            let mut kind = HtmlFrameKind::Normal;
            let prev_color = inline_color;
            let prev_align_center = align_center;
            let prev_card_style = active_card_style;
            let prev_href = active_href.clone();
            let mut pushed_bold = false;
            let pushed_sticky = props_is_top_sticky(&props);
            if pushed_sticky {
                sticky_depth += 1;
            }
            let elem_has_shadow = props_has_shadow(&props);
            let elem_grad = props.linear_gradient;

            if matches!(tag_name.as_str(), "strong" | "b") || props.font_bold {
                bold_depth += 1;
                pushed_bold = true;
            }
            if let Some(c) = props.fg_color {
                inline_color = Some(c);
            }
            if props.text_align_center {
                align_center = true;
            }

            match tag_name.as_str() {
                "form" => {
                    flush_nav(&mut nav_collector, &mut blocks, &mut pending_articles);
                    flush_inline(
                        &mut inline_spans,
                        &mut pre_buf,
                        &mut blocks,
                        &mut pending_articles,
                        heading_level,
                        in_pre,
                        in_code,
                        in_list_item,
                        align_center,
                        active_card_style,
                    );
                    flush_pending_articles(&mut pending_articles, &mut blocks);
                    let action = extract_attr(attrs, "action").unwrap_or_default();
                    let method =
                        extract_attr(attrs, "method").unwrap_or_else(|| String::from("get"));
                    let fidx = forms.len();
                    forms.push(FormMeta { action, method });
                    active_form = Some(fidx);
                    kind = HtmlFrameKind::Form;
                }
                "nav" => {
                    flush_inline(
                        &mut inline_spans,
                        &mut pre_buf,
                        &mut blocks,
                        &mut pending_articles,
                        heading_level,
                        in_pre,
                        in_code,
                        in_list_item,
                        align_center,
                        active_card_style,
                    );
                    if nav_collector.is_none() && grid_collector.is_none() && table_builder.is_none()
                    {
                        let inh_bg = props
                            .bg_color
                            .or_else(|| active_card_style.map(|(bg, _, _, _, _)| bg));
                        let inh_shadow = elem_has_shadow
                            || active_card_style.map_or(false, |(_, _, _, sh, _)| sh);
                        let inh_grad = elem_grad
                            .or_else(|| active_card_style.and_then(|(_, _, _, _, gr)| gr));
                        nav_collector = Some(NavCollector {
                            items: Vec::new(),
                            bg: inh_bg,
                            fg: props.fg_color,
                            border: props.border_color,
                            sticky: sticky_depth > 0,
                            shadow: inh_shadow,
                            gradient: inh_grad,
                        });
                        kind = HtmlFrameKind::Nav;
                    }
                }
                "table" => {
                    flush_nav(&mut nav_collector, &mut blocks, &mut pending_articles);
                    flush_inline(
                        &mut inline_spans,
                        &mut pre_buf,
                        &mut blocks,
                        &mut pending_articles,
                        heading_level,
                        in_pre,
                        in_code,
                        in_list_item,
                        align_center,
                        active_card_style,
                    );
                    if table_builder.is_none() {
                        table_builder = Some(TableBuilder {
                            headers: Vec::new(),
                            rows: Vec::new(),
                            cur_row: Vec::new(),
                            cur_cell: String::new(),
                            row_all_th: true,
                            in_cell: false,
                        });
                        kind = HtmlFrameKind::Table;
                    }
                }
                "tr" => {
                    if let Some(ref mut tbl) = table_builder {
                        if tbl.in_cell {
                            tbl.cur_row.push(collapse_whitespace(&tbl.cur_cell));
                            tbl.cur_cell.clear();
                            tbl.in_cell = false;
                        }
                        if !tbl.cur_row.is_empty() {
                            if tbl.row_all_th && tbl.headers.is_empty() {
                                tbl.headers = core::mem::take(&mut tbl.cur_row);
                            } else {
                                tbl.rows.push(core::mem::take(&mut tbl.cur_row));
                            }
                        }
                        tbl.row_all_th = true;
                    }
                }
                "th" | "td" => {
                    if let Some(ref mut tbl) = table_builder {
                        if tbl.in_cell {
                            tbl.cur_row.push(collapse_whitespace(&tbl.cur_cell));
                            tbl.cur_cell.clear();
                        }
                        if tag_name == "td" {
                            tbl.row_all_th = false;
                        }
                        tbl.in_cell = true;
                    }
                }
                "article" => {
                    if nav_collector.is_none() && table_builder.is_none() {
                        flush_inline(
                            &mut inline_spans,
                            &mut pre_buf,
                            &mut blocks,
                            &mut pending_articles,
                            heading_level,
                            in_pre,
                            in_code,
                            in_list_item,
                            align_center,
                            active_card_style,
                        );
                        if card_builder.is_none() {
                            card_builder = Some(CardBuilder {
                                title: String::new(),
                                snippet: String::new(),
                                href: None,
                                thumb: None,
                                bg: props.bg_color,
                                fg: props.fg_color,
                                border: props.border_color,
                                shadow: elem_has_shadow,
                                gradient: elem_grad,
                                in_standalone_article: grid_collector.is_none(),
                            });
                            kind = HtmlFrameKind::Card;
                        }
                    }
                }
                "div" | "section" | "main" | "ul" | "ol" | "header" | "footer" | "aside" => {
                    let inside_nav = nav_collector.is_some();
                    let inside_tbl = table_builder.is_some();
                    if !inside_nav && !inside_tbl {
                        if grid_collector.is_some() && card_builder.is_none() {
                            // Direct child block inside an active CSS Grid/Flex container -> Card!
                            card_builder = Some(CardBuilder {
                                title: String::new(),
                                snippet: String::new(),
                                href: None,
                                thumb: None,
                                bg: props.bg_color,
                                fg: props.fg_color,
                                border: props.border_color,
                                shadow: elem_has_shadow,
                                gradient: elem_grad,
                                in_standalone_article: false,
                            });
                            kind = HtmlFrameKind::Card;
                        } else if grid_collector.is_none() && card_builder.is_none() {
                            flush_inline(
                                &mut inline_spans,
                                &mut pre_buf,
                                &mut blocks,
                                &mut pending_articles,
                                heading_level,
                                in_pre,
                                in_code,
                                in_list_item,
                                align_center,
                                active_card_style,
                            );
                            if props.display_grid {
                                let cols = if props.grid_cols >= 2 {
                                    props.grid_cols.min(4)
                                } else {
                                    3
                                };
                                grid_collector = Some(GridCollector {
                                    cols,
                                    is_explicit_grid: true,
                                    cards: Vec::new(),
                                    direct_nav_items: Vec::new(),
                                    bg: props.bg_color,
                                    fg: props.fg_color,
                                    border: props.border_color,
                                    sticky: sticky_depth > 0,
                                    shadow: elem_has_shadow,
                                    gradient: elem_grad,
                                });
                                kind = HtmlFrameKind::Grid;
                            } else if (tag_name == "ul" || tag_name == "div" || tag_name == "header")
                                && classes_hint_nav(&classes)
                            {
                                nav_collector = Some(NavCollector {
                                    items: Vec::new(),
                                    bg: props.bg_color,
                                    fg: props.fg_color,
                                    border: props.border_color,
                                    sticky: sticky_depth > 0,
                                    shadow: elem_has_shadow,
                                    gradient: elem_grad,
                                });
                                kind = HtmlFrameKind::Nav;
                            } else if props.display_flex && !props.flex_column && tag_name != "header"
                            {
                                grid_collector = Some(GridCollector {
                                    cols: 3,
                                    is_explicit_grid: false,
                                    cards: Vec::new(),
                                    direct_nav_items: Vec::new(),
                                    bg: props.bg_color,
                                    fg: props.fg_color,
                                    border: props.border_color,
                                    sticky: sticky_depth > 0,
                                    shadow: elem_has_shadow,
                                    gradient: elem_grad,
                                });
                                kind = HtmlFrameKind::Grid;
                            } else {
                                let (inl_bg, inl_fg, inl_bdr) = extract_attr(attrs, "style")
                                    .map(|st| parse_inline_style_box(&st))
                                    .unwrap_or((None, None, None));
                                let bg_opt = inl_bg.or(props.bg_color);
                                let fg_opt = inl_fg.or(props.fg_color);
                                let border_opt = inl_bdr.or(props.border_color);
                                let bg_distinct = bg_opt.map_or(false, |c| {
                                    !(c.r >= 245 && c.g >= 245 && c.b >= 245)
                                });
                                if bg_distinct
                                    || border_opt.is_some()
                                    || elem_has_shadow
                                    || elem_grad.is_some()
                                {
                                    let bg = bg_opt
                                        .or_else(|| elem_grad.map(|(c0, _, _)| c0))
                                        .unwrap_or(Color::rgb(246, 248, 250));
                                    let is_dark_bg =
                                        (bg.r as u32 + bg.g as u32 + bg.b as u32) < 384;
                                    let fg = fg_opt.unwrap_or(if is_dark_bg {
                                        color::WHITE
                                    } else {
                                        Color::rgb(31, 35, 40)
                                    });
                                    let accent = border_opt.unwrap_or(if elem_has_shadow {
                                        Color::rgb(203, 213, 225)
                                    } else {
                                        Color::rgb(56, 189, 248)
                                    });
                                    active_card_style =
                                        Some((bg, fg, accent, elem_has_shadow, elem_grad));
                                }
                            }
                        }
                    }
                }
                "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
                    let lvl = match tag_name.as_str() {
                        "h1" => 1,
                        "h2" => 2,
                        _ => 3,
                    };
                    if card_builder.is_none() && nav_collector.is_none() && table_builder.is_none()
                    {
                        flush_inline(
                            &mut inline_spans,
                            &mut pre_buf,
                            &mut blocks,
                            &mut pending_articles,
                            heading_level,
                            in_pre,
                            in_code,
                            in_list_item,
                            align_center,
                            active_card_style,
                        );
                    }
                    heading_level = lvl;
                }
                "p" | "blockquote" => {
                    if card_builder.is_none() && nav_collector.is_none() && table_builder.is_none()
                    {
                        flush_inline(
                            &mut inline_spans,
                            &mut pre_buf,
                            &mut blocks,
                            &mut pending_articles,
                            heading_level,
                            in_pre,
                            in_code,
                            in_list_item,
                            align_center,
                            active_card_style,
                        );
                    }
                }
                "li" => {
                    if nav_collector.is_none() && table_builder.is_none() {
                        if grid_collector.is_some() && card_builder.is_none() {
                            card_builder = Some(CardBuilder {
                                title: String::new(),
                                snippet: String::new(),
                                href: None,
                                thumb: None,
                                bg: props.bg_color,
                                fg: props.fg_color,
                                border: props.border_color,
                                shadow: elem_has_shadow,
                                gradient: elem_grad,
                                in_standalone_article: false,
                            });
                            kind = HtmlFrameKind::Card;
                        } else if card_builder.is_none() {
                            flush_inline(
                                &mut inline_spans,
                                &mut pre_buf,
                                &mut blocks,
                                &mut pending_articles,
                                heading_level,
                                in_pre,
                                in_code,
                                in_list_item,
                                align_center,
                                active_card_style,
                            );
                            in_list_item = true;
                        }
                    }
                }
                "pre" => {
                    if card_builder.is_none() && nav_collector.is_none() && table_builder.is_none()
                    {
                        flush_inline(
                            &mut inline_spans,
                            &mut pre_buf,
                            &mut blocks,
                            &mut pending_articles,
                            heading_level,
                            in_pre,
                            in_code,
                            in_list_item,
                            align_center,
                            active_card_style,
                        );
                        in_pre = true;
                    }
                }
                "code" => {
                    if !in_pre
                        && card_builder.is_none()
                        && nav_collector.is_none()
                        && table_builder.is_none()
                        && inline_spans.is_empty()
                    {
                        in_code = true;
                    }
                }
                "a" => {
                    if let Some(href_raw) = extract_attr(attrs, "href") {
                        let resolved = resolve_href(&href_raw, base_url);
                        if nav_collector.is_some()
                            || (grid_collector.is_some() && card_builder.is_none())
                        {
                            nav_link_href = Some(resolved.clone());
                            nav_link_buf.clear();
                            nav_link_bold = bold_depth > 0 || props.font_bold;
                        } else if let Some(ref mut cb) = card_builder {
                            if cb.href.is_none() {
                                cb.href = Some(resolved.clone());
                            }
                        }
                        active_href = Some(resolved);
                    }
                }
                _ => {}
            }

            if let Some(before_s) = props.before_content {
                if !before_s.is_empty() && !in_head {
                    if active_button.is_some() {
                        button_buf.push_str(&before_s);
                    } else if nav_collector.is_some() && nav_link_href.is_some() {
                        nav_link_buf.push_str(&before_s);
                    } else if let Some(ref mut tbl) = table_builder {
                        if tbl.in_cell {
                            tbl.cur_cell.push_str(&before_s);
                        }
                    } else if let Some(ref mut cb) = card_builder {
                        if cb.title.is_empty() {
                            cb.title.push_str(&before_s);
                        } else {
                            cb.snippet.push_str(&before_s);
                        }
                    } else if in_pre {
                        pre_buf.push_str(&before_s);
                    } else {
                        inline_spans.push(InlineSpan {
                            text: before_s,
                            href: active_href.clone(),
                            bold: true,
                            color: props.fg_color.or(inline_color),
                            icon: None,
                        });
                    }
                }
            }

            if !is_void {
                stack.push(HtmlElemFrame {
                    tag: tag_name,
                    hidden: false,
                    kind,
                    pushed_bold,
                    pushed_sticky,
                    prev_color,
                    prev_align_center,
                    prev_card_style,
                    prev_href,
                    after_content: props.after_content,
                    child_seq: 0,
                });
            } else if pushed_sticky {
                sticky_depth = sticky_depth.saturating_sub(1);
            }
        } else {
            let next_lt = bytes[pos..]
                .iter()
                .position(|&b| b == b'<')
                .map_or(len, |rel| pos + rel);
            let raw_seg = &html[pos..next_lt];
            pos = next_lt;

            if in_title {
                let decoded = web_engine::decode_html_entities_full(raw_seg);
                title_buf.push_str(&decoded);
                continue;
            }
            if hidden_depth > 0 || in_head {
                continue;
            }

            let decoded = web_engine::decode_html_entities_full(raw_seg);
            if active_button.is_some() {
                button_buf.push_str(&decoded);
            } else if nav_collector.is_some() {
                if nav_link_href.is_some() {
                    nav_link_buf.push_str(&decoded);
                }
            } else if let Some(ref mut tbl) = table_builder {
                if tbl.in_cell {
                    tbl.cur_cell.push_str(&decoded);
                }
            } else if let Some(ref mut cb) = card_builder {
                let t = collapse_whitespace(&decoded);
                if !t.is_empty() {
                    if heading_level > 0 || (cb.title.is_empty() && active_href.is_some()) {
                        if !cb.title.is_empty() {
                            cb.title.push(' ');
                        }
                        cb.title.push_str(&t);
                    } else if cb.title.is_empty() && cb.snippet.is_empty() {
                        cb.title.push_str(&t);
                    } else {
                        if !cb.snippet.is_empty() {
                            cb.snippet.push(' ');
                        }
                        cb.snippet.push_str(&t);
                    }
                }
            } else if grid_collector.is_some() {
                if nav_link_href.is_some() {
                    nav_link_buf.push_str(&decoded);
                }
            } else if in_pre {
                pre_buf.push_str(&decoded);
            } else if !decoded.is_empty() {
                inline_spans.push(InlineSpan {
                    text: decoded,
                    href: active_href.clone(),
                    bold: bold_depth > 0,
                    color: inline_color,
                    icon: None,
                });
            }
        }
    }

    // Flush any remaining open builders
    finish_card(&mut card_builder, &mut grid_collector, &mut pending_articles);
    flush_grid(&mut grid_collector, &mut blocks, &mut pending_articles);
    flush_nav(&mut nav_collector, &mut blocks, &mut pending_articles);
    flush_table(&mut table_builder, &mut blocks, &mut pending_articles);
    if !in_title {
        flush_inline(
            &mut inline_spans,
            &mut pre_buf,
            &mut blocks,
            &mut pending_articles,
            heading_level,
            in_pre,
            in_code,
            in_list_item,
            align_center,
            active_card_style,
        );
    }
    flush_pending_articles(&mut pending_articles, &mut blocks);

    // Pass 3: Post-cohesion — merge inline FormInput+ActionButton -> FormRow, and short vertical link runs -> NavRow
    blocks = coalesce_chrome_blocks(blocks);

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
                alpha: None,
                disp_w_hint: Some(cw),
                disp_h_hint: Some(ch),
                standalone_photo: false,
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
    } else if let Some((cw, ch, pixels, alpha)) = spa_canvas_fallback {
        blocks.push(PageBlock::Image {
            w: cw,
            h: ch,
            pixels,
            alpha: Some(alpha),
            disp_w_hint: Some(cw),
            disp_h_hint: Some(ch),
            standalone_photo: false,
            source: String::from("canvas://native-v81"),
        });
    }

    if blocks.is_empty() {
        let plain = html.trim();
        if !plain.is_empty() {
            blocks.push(PageBlock::Paragraph(String::from(plain)));
        }
    }

    (page_title, blocks, forms, page_bg, page_fg)
}

fn coalesce_chrome_blocks(input: Vec<PageBlock>) -> Vec<PageBlock> {
    let mut merged: Vec<PageBlock> = Vec::with_capacity(input.len());
    let mut iter = input.into_iter().peekable();
    while let Some(blk) = iter.next() {
        if let PageBlock::FormInput {
            id,
            name,
            placeholder,
            value,
            form_idx,
            is_password,
        } = blk
        {
            let can_merge = matches!(
                iter.peek(),
                Some(PageBlock::ActionButton { form_idx: bfi, .. })
                    if *bfi == Some(form_idx) || bfi.is_none()
            );
            if can_merge {
                if let Some(PageBlock::ActionButton {
                    label,
                    onclick_js,
                    bg,
                    ..
                }) = iter.next()
                {
                    merged.push(PageBlock::FormRow {
                        id,
                        form_idx,
                        name,
                        value,
                        placeholder,
                        is_password,
                        submit_label: label,
                        submit_bg: bg,
                        onclick_js,
                    });
                    continue;
                }
            }
            merged.push(PageBlock::FormInput {
                id,
                name,
                placeholder,
                value,
                form_idx,
                is_password,
            });
        } else {
            merged.push(blk);
        }
    }

    // Group consecutive runs of >=3 short links (typical horizontal portal channel bars) into NavRow
    let mut out: Vec<PageBlock> = Vec::with_capacity(merged.len());
    let mut short_links: Vec<NavItem> = Vec::new();
    let flush_short = |buf: &mut Vec<NavItem>, dst: &mut Vec<PageBlock>| {
        if buf.len() >= 3 {
            let items = core::mem::take(buf);
            dst.push(PageBlock::NavRow {
                items,
                bg: None,
                fg: None,
                border: None,
                sticky: false,
                shadow: false,
                gradient: None,
            });
        } else {
            for item in buf.drain(..) {
                dst.push(PageBlock::Link {
                    text: item.label,
                    href: item.href,
                });
            }
        }
    };

    for blk in merged {
        let is_short_nav_link = match &blk {
            PageBlock::Link { text, href } => {
                !href.starts_with("bookmark-rm:")
                    && !href.starts_with("openfile:")
                    && !text.is_empty()
                    && text.chars().count() <= 14
            }
            _ => false,
        };
        if is_short_nav_link {
            if let PageBlock::Link { text, href } = blk {
                short_links.push(NavItem {
                    label: text,
                    href,
                    bold: false,
                });
            }
        } else {
            flush_short(&mut short_links, &mut out);
            out.push(blk);
        }
    }
    flush_short(&mut short_links, &mut out);
    out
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
                    return Some(web_engine::decode_html_entities_full(&attrs[start..end]));
                } else {
                    let start = j;
                    let end = bytes[start..]
                        .iter()
                        .position(|&b| b.is_ascii_whitespace() || b == b'>')
                        .map_or(bytes.len(), |r| start + r);
                    return Some(web_engine::decode_html_entities_full(&attrs[start..end]));
                }
            }
        }
        i += 1;
    }
    None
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
        || low.starts_with("data:")
    {
        return String::from(h);
    }
    if h.starts_with("//") {
        let scheme = if base.map_or(false, |b| b.starts_with("https://")) {
            "https:"
        } else {
            "http:"
        };
        return format!("{}{}", scheme, h);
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
// WMOS v91.0.0 Web Engine v5: CSS3 Flexbox/Grid Layout, Integer WebGL, Sandbox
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

#[allow(dead_code)]
fn build_synthetic_rgba_png_4x4() -> Vec<u8> {
    fn crc32_u(mut crc: u32, data: &[u8]) -> u32 {
        for &b in data {
            crc ^= b as u32;
            for _ in 0..8 {
                let m = (crc & 1).wrapping_neg();
                crc = (crc >> 1) ^ (0xEDB8_8320 & m);
            }
        }
        crc
    }
    fn adler32_u(data: &[u8]) -> u32 {
        let mut a: u32 = 1;
        let mut b: u32 = 0;
        for &x in data {
            a = (a + x as u32) % 65521;
            b = (b + a) % 65521;
        }
        (b << 16) | a
    }
    fn push_c(out: &mut Vec<u8>, tag: &[u8; 4], data: &[u8]) {
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        out.extend_from_slice(tag);
        out.extend_from_slice(data);
        let crc = crc32_u(crc32_u(0xFFFF_FFFF, tag), data);
        out.extend_from_slice(&(!crc).to_be_bytes());
    }

    // 4x4 RGBA image: transparent corners (a=0, rgb=0,0,0), opaque red interior (a=255, rgb=220,40,60)
    let mut raw = Vec::with_capacity(4 * (1 + 4 * 4));
    for y in 0..4usize {
        raw.push(0); // filter None
        for x in 0..4usize {
            let opaque = (x == 1 || x == 2) && (y == 1 || y == 2);
            if opaque {
                raw.extend_from_slice(&[220, 40, 60, 255]);
            } else {
                raw.extend_from_slice(&[0, 0, 0, 0]);
            }
        }
    }
    let mut zlib = Vec::with_capacity(raw.len() + 16);
    zlib.push(0x78);
    zlib.push(0x01);
    zlib.push(0x01); // final stored block
    let l16 = raw.len() as u16;
    zlib.extend_from_slice(&l16.to_le_bytes());
    zlib.extend_from_slice(&(!l16).to_le_bytes());
    zlib.extend_from_slice(&raw);
    zlib.extend_from_slice(&adler32_u(&raw).to_be_bytes());

    let mut ihdr = Vec::with_capacity(13);
    ihdr.extend_from_slice(&4u32.to_be_bytes());
    ihdr.extend_from_slice(&4u32.to_be_bytes());
    ihdr.push(8); // bit depth
    ihdr.push(6); // color type 6: Truecolor RGBA
    ihdr.push(0);
    ihdr.push(0);
    ihdr.push(0);

    let mut out = Vec::with_capacity(160);
    out.extend_from_slice(&PNG_SIG);
    push_c(&mut out, b"IHDR", &ihdr);
    push_c(&mut out, b"IDAT", &zlib);
    push_c(&mut out, b"IEND", &[]);
    out
}

/// Runs deterministic v91.0.0 Chrome-authentic renderer, RGBA PNG alpha, 2D HTML+CSS layout,
/// inline form row, and address-bar TLS popover self-tests (zero network I/O, zero PIT sleeps).
#[allow(dead_code)]
pub fn browser_chrome_v77_selftest() -> bool {
    let fixture = "<style>.hidden{display:none} nav{display:flex} .grid{display:grid;grid-template-columns:repeat(3,1fr)}</style>\
        <header>\
            <nav><a href=\"/news\">新闻</a><a href=\"/tech\">科技</a></nav>\
            <form action=\"/s\"><input name=\"q\" placeholder=\"搜索\"><button>搜索</button></form>\
        </header>\
        <div class=\"hidden\">SECRET_HIDDEN</div>\
        <div class=\"grid\">\
            <article><h3>Headline 1</h3><p>Body 1</p></article>\
            <article><h3>Headline 2</h3><p>Body 2</p></article>\
        </div>";

    let (_, mut blocks, forms, page_bg, page_fg) = parse_html_full(fixture, None);

    // (a) Verify CSS 2D layout blocks & hidden content filtering
    let has_nav_row = blocks.iter().any(|b| match b {
        PageBlock::NavRow { items, .. } => {
            items.len() == 2 && items[0].label == "新闻" && items[1].label == "科技"
        }
        _ => false,
    });
    let has_form_row = blocks.iter().any(|b| match b {
        PageBlock::FormRow {
            name,
            placeholder,
            submit_label,
            ..
        } => name == "q" && placeholder == "搜索" && submit_label == "搜索",
        _ => false,
    });
    let has_card_grid = blocks.iter().any(|b| match b {
        PageBlock::CardGrid { cols, cards } => {
            *cols == 3
                && cards.len() == 2
                && cards[0].title == "Headline 1"
                && cards[0].snippet == "Body 1"
                && cards[1].title == "Headline 2"
                && cards[1].snippet == "Body 2"
        }
        _ => false,
    });
    let hidden_skipped = count_find_matches(&blocks, "SECRET_HIDDEN") == 0;
    let css_2d_layout_ok = has_nav_row && has_card_grid && hidden_skipped && forms.len() == 1;
    let form_inline_ok = has_form_row;

    // (b) Verify external PNG RGBA decoding preserves alpha and renders cleanly without dark halo
    let png_bytes = build_synthetic_rgba_png_4x4();
    let rgba_res = png::decode_png_rgba_to_dims(&png_bytes, 64, 64);
    let mut png_rgba_ok = false;
    if let Ok(rgba) = rgba_res {
        if rgba.width == 4
            && rgba.height == 4
            && rgba.alpha.len() == 16
            && rgba.alpha[0] == 0
            && rgba.alpha[5] == 255
        {
            blocks.push(PageBlock::Image {
                w: rgba.width,
                h: rgba.height,
                pixels: rgba.pixels,
                alpha: Some(rgba.alpha),
                disp_w_hint: Some(16),
                disp_h_hint: Some(16),
                standalone_photo: false,
                source: String::from("https://qq.com/avatar.png"),
            });
            png_rgba_ok = true;
        }
    }

    // (c) Verify clean HTTPS page representation (zero injected TLS debug banner) + white canvas + TLS popover
    let no_tls_banner_in_body = !blocks.iter().any(|b| match b {
        PageBlock::InfoBanner { title, .. } => title.contains("TLS 1.3") || title.contains("TOFU"),
        _ => false,
    });
    let img_not_standalone = blocks.iter().any(|b| {
        matches!(
            b,
            PageBlock::Image {
                standalone_photo: false,
                alpha: Some(_),
                ..
            }
        )
    });

    let mut app = BrowserApp::new();
    if let Some(tab) = app.tabs.get_mut(app.active_tab) {
        tab.url = String::from("https://qq.com/");
        tab.title = String::from("腾讯网");
        tab.badge = UrlBadge::Https;
        tab.blocks = blocks;
        tab.forms = forms;
        tab.is_newtab = false;
        tab.is_version = false;
        tab.scroll_y = 0;
        tab.page_bg = page_bg;
        tab.page_fg = page_fg;
        tab.tls_info = Some(TlsSiteInfo {
            protocol: String::from("TLS 1.3 TOFU"),
            cipher: String::from("TLS_AES_128_GCM_SHA256"),
            cert_cn: String::from("www.qq.com"),
            host_ok: true,
            time_ok: true,
            trust_txt: String::from("TOFU"),
            chain_len: 3,
            fingerprint_short: String::from("a1b2c3d4e5f60708"),
            http_status: 200,
        });
    }
    app.sync_omnibox_from_active();

    let fw = 640usize;
    let fh = 420usize;
    let mut vram = alloc::vec![0u32; fw * fh];
    let fb_info = crate::boot_info::FramebufferInfo {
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
    let mut fb = Framebuffer::new(fb_info);
    let win = Window {
        x: 0,
        y: 0,
        w: fw,
        h: fh,
        title: "WMOS Chrome",
        active: true,
    };
    let dark_pal = color::Theme::Dark.palette();

    // Render webpage under dark desktop theme -> webpage viewport MUST stay Chrome white (#FFFFFF)
    app.render(&mut fb, &win, dark_pal);
    let (ox, _) = win.client_origin();
    let vp_bg_px = fb.get_pixel(ox + win.w.saturating_sub(48), win.y + win.h.saturating_sub(24));
    let white_canvas_ok = vp_bg_px == Color::rgb(255, 255, 255);

    // Verify rendered RGBA image corner stays pure white (alpha=0) and center is opaque red (alpha=255)
    let mut rgba_blend_ok = false;
    if let Some(hit) = app.img_hit_regions.first().cloned() {
        let corner_px = fb.get_pixel(hit.x, hit.y);
        let center_px = fb.get_pixel(hit.x + hit.w / 2, hit.y + hit.h / 2);
        rgba_blend_ok = corner_px == Color::rgb(255, 255, 255)
            && center_px.r >= 200
            && center_px.g <= 60;
        // Also verify right-click on rendered image opens context menu cleanly
        let rclick_ok = app.handle_mouse_right(&win, hit.x + 2, hit.y + 2, 0)
            && app.img_ctx_menu.is_some();
        if rclick_ok {
            app.render(&mut fb, &win, dark_pal);
            let _ = app.handle_key(KeyEvent::Escape);
        } else {
            rgba_blend_ok = false;
        }
    }
    png_rgba_ok = png_rgba_ok && rgba_blend_ok;

    // Verify TLS padlock popover toggle open -> render -> Escape close
    let (opened, _) = app.dispatch_click_target(ClickTarget::ToggleTlsPopover);
    let pop_open_ok = opened && app.tls_popover_open;
    app.render(&mut fb, &win, dark_pal);
    let pop_close_ok = app.handle_key(KeyEvent::Escape) && !app.tls_popover_open;
    let tls_popover_ok =
        pop_open_ok && pop_close_ok && app.tabs[app.active_tab].tls_info.is_some();

    let total_h = compute_total_content_height(
        &app.tabs[app.active_tab].blocks,
        fw.saturating_sub(40),
        false,
        100,
    );
    let clean_page_ok = no_tls_banner_in_body && img_not_standalone && white_canvas_ok && total_h > 80;

    let ok = clean_page_ok && png_rgba_ok && css_2d_layout_ok && form_inline_ok && tls_popover_ok;
    if ok {
        crate::serial_println!(
            "[wmos] browser_chrome_v77 selftest ok clean_page=ok png_rgba=ok css_2d_layout=ok form_inline=ok tls_popover=ok"
        );
    } else {
        crate::serial_println!(
            "[wmos] browser_chrome_v77 selftest fail clean_page={} png_rgba={} css_2d_layout={} form_inline={} tls_popover={}",
            clean_page_ok,
            png_rgba_ok,
            css_2d_layout_ok,
            form_inline_ok,
            tls_popover_ok
        );
    }
    ok
}

#[allow(dead_code)]
fn encode_base64_for_test(data: &[u8]) -> String {
    const ALPHA: &[u8; 64] =
        b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(((data.len() + 2) / 3) * 4);
    let mut i = 0usize;
    while i + 3 <= data.len() {
        let b0 = data[i];
        let b1 = data[i + 1];
        let b2 = data[i + 2];
        out.push(ALPHA[(b0 >> 2) as usize] as char);
        out.push(ALPHA[(((b0 & 0x03) << 4) | (b1 >> 4)) as usize] as char);
        out.push(ALPHA[(((b1 & 0x0F) << 2) | (b2 >> 6)) as usize] as char);
        out.push(ALPHA[(b2 & 0x3F) as usize] as char);
        i += 3;
    }
    match data.len() - i {
        1 => {
            let b0 = data[i];
            out.push(ALPHA[(b0 >> 2) as usize] as char);
            out.push(ALPHA[((b0 & 0x03) << 4) as usize] as char);
            out.push('=');
            out.push('=');
        }
        2 => {
            let b0 = data[i];
            let b1 = data[i + 1];
            out.push(ALPHA[(b0 >> 2) as usize] as char);
            out.push(ALPHA[(((b0 & 0x03) << 4) | (b1 >> 4)) as usize] as char);
            out.push(ALPHA[((b1 & 0x0F) << 2) as usize] as char);
            out.push('=');
        }
        _ => {}
    }
    out
}

#[allow(dead_code)]
fn build_synthetic_vp8l_webp_4x4() -> Vec<u8> {
    struct LsbBits {
        bytes: Vec<u8>,
        cur: u8,
        used: u8,
    }
    impl LsbBits {
        fn push(&mut self, mut val: u32, count: u8) {
            for _ in 0..count {
                if (val & 1) != 0 {
                    self.cur |= 1 << self.used;
                }
                val >>= 1;
                self.used += 1;
                if self.used == 8 {
                    self.bytes.push(self.cur);
                    self.cur = 0;
                    self.used = 0;
                }
            }
        }
        fn finish(mut self) -> Vec<u8> {
            if self.used > 0 {
                self.bytes.push(self.cur);
            }
            self.bytes
        }
    }

    // RFC 9649 VP8L lossless 4x4 RGBA stream using 1-symbol simple prefix codes:
    // RGBA = (37, 99, 235, 255) across all 16 pixels (0 bits per pixel in entropy stream).
    let mut bits = LsbBits {
        bytes: Vec::with_capacity(16),
        cur: 0,
        used: 0,
    };
    bits.push(0x2F, 8); // VP8L signature
    bits.push(3, 14); // width - 1 = 3 (4px)
    bits.push(3, 14); // height - 1 = 3 (4px)
    bits.push(1, 1); // alpha_is_used = 1
    bits.push(0, 3); // version = 0
    bits.push(0, 1); // no transforms
    bits.push(0, 1); // no color cache
    bits.push(0, 1); // no meta prefix codes
    for &sym in &[99u32, 37u32, 235u32, 255u32] {
        bits.push(1, 1); // simple code
        bits.push(0, 1); // 1 symbol
        bits.push(1, 1); // 8-bit first symbol
        bits.push(sym, 8);
    }
    // Distance tree: simple code, 1 symbol, 1-bit symbol = 0
    bits.push(1, 1);
    bits.push(0, 1);
    bits.push(0, 1);
    bits.push(0, 1);
    let vp8l = bits.finish();

    let pad = vp8l.len() & 1;
    let riff_size = (4 + 8 + vp8l.len() + pad) as u32;
    let mut out = Vec::with_capacity(12 + 8 + vp8l.len() + pad);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&riff_size.to_le_bytes());
    out.extend_from_slice(b"WEBP");
    out.extend_from_slice(b"VP8L");
    out.extend_from_slice(&(vp8l.len() as u32).to_le_bytes());
    out.extend_from_slice(&vp8l);
    if pad == 1 {
        out.push(0);
    }
    out
}

/// Runs deterministic v91.0.0 Chrome Browser self-tests (zero network I/O, zero PIT sleeps, pre-PIT safe):
/// 1. Inline `<svg>` + `data:image/svg+xml` + embedded `VP8L` WebP image inside HTML,
/// 2. GBK-encoded `<meta charset="gbk"><h1>中文门户</h1>` decoded via `render_http_payload`,
/// 3. HTML5 `<video>` + `<audio>` `PageBlock::MediaEmbed` play/pause click toggle & offscreen render,
/// 4. CSS `--accent`, `position: sticky; top: 0`, `box-shadow`, and `::before { content: "[NEW] " }` offscreen render.
#[allow(dead_code)]
pub fn browser_v78_selftest() -> bool {
    // 1. Inline <svg> + data:image/svg+xml + embedded VP8L WebP image inside HTML
    let webp_bytes = build_synthetic_vp8l_webp_4x4();
    let webp_direct_ok = webp_gbk::is_webp_bytes(&webp_bytes)
        && webp_gbk::decode_webp_rgba_to_dims(&webp_bytes, 64, 64)
            .map_or(false, |img| img.width == 4 && img.height == 4 && img.alpha.len() == 16);
    let webp_b64 = encode_base64_for_test(&webp_bytes);
    let svg_html = format!(
        "<div>\
            <svg width=\"24\" height=\"24\"><circle cx=\"12\" cy=\"12\" r=\"10\" fill=\"#0969da\"/></svg>\
            <img src=\"data:image/svg+xml,%3Csvg%20xmlns%3D%22http%3A%2F%2Fwww.w3.org%2F2000%2Fsvg%22%20width%3D%2216%22%20height%3D%2216%22%3E%3Crect%20x%3D%222%22%20y%3D%222%22%20width%3D%2212%22%20height%3D%2212%22%20fill%3D%22%2310b981%22%2F%3E%3C%2Fsvg%3E\" width=\"16\" height=\"16\"/>\
            <img src=\"data:image/webp;base64,{}\" width=\"16\" height=\"16\"/>\
        </div>",
        webp_b64
    );
    let (_, svg_webp_blocks, _, _, _) = parse_html_full(&svg_html, None);
    let rgba_img_count = svg_webp_blocks
        .iter()
        .filter(|b| {
            matches!(
                b,
                PageBlock::Image {
                    standalone_photo: false,
                    alpha: Some(_),
                    ..
                }
            )
        })
        .count();
    let inline_svg_webp_ok = webp_direct_ok && rgba_img_count >= 3;

    // 2. GBK-encoded <meta charset="gbk"><h1>中文门户</h1> parsed via render_http_payload -> "中文门户"
    let gbk_html: &[u8] = b"<!DOCTYPE html><html><head><meta charset=\"gbk\"><title>\xD6\xD0\xCE\xC4\xC3\xC5\xBB\xA7</title></head><body><h1>\xD6\xD0\xCE\xC4\xC3\xC5\xBB\xA7</h1></body></html>";
    let (gbk_title, gbk_blocks, _, _, _, _) =
        render_http_payload("http://portal.cn/index.html", "/index.html", gbk_html);
    let has_gbk_h1 = gbk_blocks.iter().any(|b| match b {
        PageBlock::Heading(1, text) => text == "中文门户",
        _ => false,
    });
    let gbk_charset_ok = gbk_title == "中文门户" && has_gbk_h1;

    // 3. HTML5 <video> & <audio> -> PageBlock::MediaEmbed play/pause click toggle & offscreen render
    // 4. CSS --accent, position: sticky; top: 0, box-shadow, ::before { content: "[NEW] " }
    let combined_html = "<style>\
        :root { --accent: #2563eb; }\
        nav.sticky-top { position: sticky; top: 0; background: linear-gradient(180deg, #1e3a8a, #2563eb); box-shadow: 0 4px 12px rgba(0,0,0,0.2); }\
        .hero-card { background: var(--accent); color: #ffffff; box-shadow: 0 4px 12px rgba(0,0,0,0.2); }\
        .tag-new::before { content: \"[NEW] \"; }\
    </style>\
    <nav class=\"sticky-top\"><a href=\"/home\">首页</a><a href=\"/video\">影音</a></nav>\
    <div class=\"hero-card\"><span class=\"tag-new\">Sequoia Portal</span></div>\
    <video src=\"/home/wmos/Videos/sequoia_cinema.mp4\" controls></video>\
    <audio src=\"/home/wmos/Music/sequoia_nocturne.mp3\" controls></audio>\
    <p>Paragraph 1</p><p>Paragraph 2</p><p>Paragraph 3</p>\
    <p>Paragraph 4</p><p>Paragraph 5</p><p>Paragraph 6</p>";

    let (_, page_blocks, page_forms, page_bg, page_fg) = parse_html_full(combined_html, None);
    let video_idx = page_blocks.iter().position(|b| {
        matches!(
            b,
            PageBlock::MediaEmbed {
                is_video: true,
                src,
                playing: false,
                ..
            } if src.contains("sequoia_cinema.mp4")
        )
    });
    let audio_idx = page_blocks.iter().position(|b| {
        matches!(
            b,
            PageBlock::MediaEmbed {
                is_video: false,
                src,
                playing: false,
                ..
            } if src.contains("sequoia_nocturne.mp3")
        )
    });
    let has_sticky_nav = page_blocks.iter().any(|b| {
        matches!(
            b,
            PageBlock::NavRow {
                sticky: true,
                shadow: true,
                ..
            }
        )
    });
    let has_shadow_card = page_blocks.iter().any(|b| {
        matches!(
            b,
            PageBlock::StyledCard {
                shadow: true,
                body,
                ..
            } if body.contains("[NEW]")
        )
    });
    let has_before_badge = count_find_matches(&page_blocks, "[NEW]") >= 1;

    let mut app = BrowserApp::new();
    if let Some(tab) = app.tabs.get_mut(app.active_tab) {
        tab.url = String::from("https://portal.wmos.local/");
        tab.title = String::from("Sequoia Portal");
        tab.badge = UrlBadge::Https;
        tab.blocks = page_blocks;
        tab.forms = page_forms;
        tab.is_newtab = false;
        tab.is_version = false;
        tab.scroll_y = 0;
        tab.page_bg = page_bg;
        tab.page_fg = page_fg;
    }
    app.sync_omnibox_from_active();

    let mut html5_media_ok = false;
    if let (Some(vi), Some(ai)) = (video_idx, audio_idx) {
        let (t1, _) = app.dispatch_click_target(ClickTarget::ToggleMediaEmbed(vi));
        let vid_playing = matches!(
            app.tabs[app.active_tab].blocks.get(vi),
            Some(PageBlock::MediaEmbed {
                is_video: true,
                playing: true,
                progress_pct,
                ..
            }) if *progress_pct > 0
        );
        let (t2, _) = app.dispatch_click_target(ClickTarget::ScrubMediaEmbed(ai, 60));
        let aud_scrubbed = matches!(
            app.tabs[app.active_tab].blocks.get(ai),
            Some(PageBlock::MediaEmbed {
                is_video: false,
                progress_pct: 60,
                ..
            })
        );
        let (t3, _) = app.dispatch_click_target(ClickTarget::ToggleMediaEmbed(vi));
        let vid_paused = matches!(
            app.tabs[app.active_tab].blocks.get(vi),
            Some(PageBlock::MediaEmbed {
                is_video: true,
                playing: false,
                ..
            })
        );
        html5_media_ok = t1 && vid_playing && t2 && aud_scrubbed && t3 && vid_paused;
    }

    // Render into offscreen Framebuffer at scroll_y = 0 AND scrolled past sticky nav (scroll_y = 80)
    let fw = 640usize;
    let fh = 340usize;
    let mut vram = alloc::vec![0u32; fw * fh];
    let fb_info = crate::boot_info::FramebufferInfo {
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
    let mut fb = Framebuffer::new(fb_info);
    let win = Window {
        x: 0,
        y: 0,
        w: fw,
        h: fh,
        title: "WMOS Chrome",
        active: true,
    };
    let (_, win_oy) = win.client_origin();
    let light_pal = color::Theme::Light.palette();
    app.render(&mut fb, &win, light_pal);
    if let Some(tab) = app.tabs.get_mut(app.active_tab) {
        tab.scroll_y = 80;
    }
    app.render(&mut fb, &win, light_pal);
    let pinned_nav_hit = app.click_regions.iter().any(|r| {
        matches!(&r.target, ClickTarget::Navigate(u) if u.ends_with("/home"))
            && r.y >= win_oy + CHROME_TOP_H
            && r.y <= win_oy + CHROME_TOP_H + LINUX_FALLBACK_BAR_H + 36
    });

    let sticky_shadow_ok = has_sticky_nav && has_shadow_card && has_before_badge && pinned_nav_hit;
    let ok = inline_svg_webp_ok && gbk_charset_ok && html5_media_ok && sticky_shadow_ok;
    if ok {
        crate::serial_println!(
            "[wmos] browser_v78 selftest ok inline_svg_webp=ok gbk_charset=ok html5_media=ok sticky_shadow=ok"
        );
    } else {
        crate::serial_println!(
            "[wmos] browser_v78 selftest fail inline_svg_webp={} gbk_charset={} html5_media={} sticky_shadow={} (nav={} card={} before={} pin={})",
            inline_svg_webp_ok,
            gbk_charset_ok,
            html5_media_ok,
            sticky_shadow_ok,
            has_sticky_nav,
            has_shadow_card,
            has_before_badge,
            pinned_nav_hit
        );
    }
    ok
}

// ============================================================================
// Wave 1 (v91.0.0): HTTP/1.1 Long-Tail (Redirects, Chunked, Deflate/Zlib, Brotli)
// ============================================================================

const MAX_HTTP_DECODE_BYTES: usize = 2 * 1024 * 1024;
const MAX_REDIRECT_HOPS: u8 = 8;

/// Single hop response passed into [`follow_redirects_with`].
#[derive(Clone, Debug)]
pub struct RedirectHopResponse {
    pub status: u16,
    pub headers: String,
    pub body: Vec<u8>,
}

/// Final result produced by [`follow_redirects_with`].
#[allow(dead_code)]
#[derive(Clone, Debug)]
pub struct RedirectResult {
    pub final_url: String,
    pub final_method: &'static str,
    pub hops: u8,
    pub chain: Vec<String>,
    pub cookie_header: Option<String>,
    pub status: u16,
    pub body: Vec<u8>,
}

fn split_url_scheme_authority_path(url: &str) -> Option<(&str, &str, &str)> {
    let trimmed = url.trim();
    let (scheme, rest) = if let Some(r) = trimmed.strip_prefix("https://") {
        ("https", r)
    } else if let Some(r) = trimmed.strip_prefix("http://") {
        ("http", r)
    } else if trimmed.len() >= 8 && trimmed[..8].eq_ignore_ascii_case("https://") {
        ("https", &trimmed[8..])
    } else if trimmed.len() >= 7 && trimmed[..7].eq_ignore_ascii_case("http://") {
        ("http", &trimmed[7..])
    } else {
        return None;
    };
    let rest_no_frag = rest.split('#').next().unwrap_or(rest);
    let path_idx = rest_no_frag.find('/').or_else(|| rest_no_frag.find('?'));
    let (authority, path) = match path_idx {
        Some(idx) => (&rest_no_frag[..idx], &rest_no_frag[idx..]),
        None => (rest_no_frag, "/"),
    };
    if authority.is_empty() {
        return None;
    }
    Some((scheme, authority, if path.is_empty() { "/" } else { path }))
}

fn normalize_url_dot_segments(path: &str) -> String {
    let (bare, query) = match path.split_once('?') {
        Some((b, q)) => (b, Some(q)),
        None => (path, None),
    };
    let trailing_slash = bare.ends_with('/');
    let mut stack: Vec<&str> = Vec::new();
    for seg in bare.split('/') {
        if seg.is_empty() || seg == "." {
            continue;
        }
        if seg == ".." {
            stack.pop();
        } else {
            stack.push(seg);
        }
    }
    let mut out = String::from("/");
    for (idx, seg) in stack.iter().enumerate() {
        if idx > 0 {
            out.push('/');
        }
        out.push_str(seg);
    }
    if trailing_slash && out != "/" {
        out.push('/');
    }
    if let Some(q) = query {
        out.push('?');
        out.push_str(q);
    }
    out
}

/// Resolves an HTTP `Location` header against `current_url` (absolute, protocol-relative,
/// root-relative, query-relative, or path-relative with `.`/`..` normalization).
pub fn resolve_redirect_url(current_url: &str, location: &str) -> String {
    let loc = location.trim();
    if loc.is_empty() {
        return String::from(current_url);
    }
    let loc_no_frag = loc.split('#').next().unwrap_or(loc);
    let low = loc_no_frag.to_ascii_lowercase();
    if low.starts_with("http://") || low.starts_with("https://") {
        if let Some((scheme, auth, path)) = split_url_scheme_authority_path(loc_no_frag) {
            return format!("{}://{}{}", scheme, auth, normalize_url_dot_segments(path));
        }
        return String::from(loc_no_frag);
    }
    let Some((cur_scheme, cur_auth, cur_path)) = split_url_scheme_authority_path(current_url) else {
        return resolve_href(loc_no_frag, Some(current_url));
    };
    if let Some(rest) = loc_no_frag.strip_prefix("//") {
        let joined = format!("{}:{}", cur_scheme, format!("//{}", rest));
        if let Some((scheme, auth, path)) = split_url_scheme_authority_path(&joined) {
            return format!("{}://{}{}", scheme, auth, normalize_url_dot_segments(path));
        }
        return joined;
    }
    if loc_no_frag.starts_with('/') {
        return format!(
            "{}://{}{}",
            cur_scheme,
            cur_auth,
            normalize_url_dot_segments(loc_no_frag)
        );
    }
    if loc_no_frag.starts_with('?') {
        let bare = cur_path.split('?').next().unwrap_or("/");
        return format!("{}://{}{}{}", cur_scheme, cur_auth, bare, loc_no_frag);
    }
    let bare = cur_path.split('?').next().unwrap_or("/");
    let dir = match bare.rfind('/') {
        Some(idx) => &bare[..=idx],
        None => "/",
    };
    let merged = format!("{}{}", dir, loc_no_frag);
    format!(
        "{}://{}{}",
        cur_scheme,
        cur_auth,
        normalize_url_dot_segments(&merged)
    )
}

fn extract_header_ci(headers: &str, target_key: &str) -> Option<String> {
    for line in headers.lines() {
        let Some((k, v)) = line.split_once(':') else {
            continue;
        };
        if k.trim().eq_ignore_ascii_case(target_key) {
            return Some(String::from(v.trim()));
        }
    }
    None
}

/// Follows multi-hop (`<= 8`, loop-guarded) HTTP `301`/`302`/`303`/`307`/`308` redirects
/// (including cross-host and `HTTP -> HTTPS` upgrades) while maintaining RFC 6265 cookie jar
/// continuity across every hop.
pub fn follow_redirects_with<F>(
    initial_url: &str,
    initial_method: &'static str,
    jar: &mut net::cookie::CookieJar,
    max_hops: u8,
    mut send_one: F,
) -> Result<RedirectResult, &'static str>
where
    F: FnMut(&str, &'static str, Option<&str>) -> Result<RedirectHopResponse, &'static str>,
{
    let cap = max_hops.min(MAX_REDIRECT_HOPS);
    let mut cur_url = String::from(initial_url);
    let mut cur_method = initial_method;
    let mut chain = alloc::vec![cur_url.clone()];
    let mut hops: u8 = 0;

    let origin_host = split_url_scheme_authority_path(initial_url)
        .map(|(_, auth, _)| String::from(auth.split(':').next().unwrap_or(auth).to_ascii_lowercase()))
        .unwrap_or_default();

    loop {
        let Some((scheme, auth, path)) = split_url_scheme_authority_path(&cur_url) else {
            return Err("Invalid redirect URL");
        };
        let host = auth.split(':').next().unwrap_or(auth);
        let is_https = scheme == "https";
        let is_cross_site = !origin_host.is_empty() && !host.eq_ignore_ascii_case(&origin_host);
        let cookie_hdr = jar.header_for_url(host, path, is_https, is_cross_site, true, pit::ticks());

        let resp = send_one(&cur_url, cur_method, cookie_hdr.as_deref())?;
        let _ = jar.store_from_headers_for_url(host, path, &resp.headers, pit::ticks(), pit::HZ);

        let is_redir = matches!(resp.status, 301 | 302 | 303 | 307 | 308);
        if !is_redir {
            return Ok(RedirectResult {
                final_url: cur_url,
                final_method: cur_method,
                hops,
                chain,
                cookie_header: cookie_hdr,
                status: resp.status,
                body: resp.body,
            });
        }

        if hops >= cap {
            return Err("Too many HTTP redirects");
        }
        let Some(location) = extract_header_ci(&resp.headers, "location") else {
            return Err("Redirect missing Location header");
        };
        let next_url = resolve_redirect_url(&cur_url, &location);
        if chain.iter().any(|seen| seen == &next_url) {
            return Err("HTTP redirect loop detected");
        }

        // RFC 9110: 303 always switches POST -> GET; 301/302 switch POST -> GET; 307/308 preserve method.
        if (resp.status == 303 || resp.status == 301 || resp.status == 302) && cur_method == "POST" {
            cur_method = "GET";
        }
        hops = hops.saturating_add(1);
        chain.push(next_url.clone());
        cur_url = next_url;
    }
}

/// Pure-integer RFC 9112 section 7.1 `Transfer-Encoding: chunked` body decoder.
pub fn decode_chunked_body(raw: &[u8]) -> Result<Vec<u8>, &'static str> {
    let mut out = Vec::new();
    let mut pos = 0usize;
    let len = raw.len();

    loop {
        if pos >= len {
            return Err("Truncated chunked stream");
        }
        // Parse chunk-size line up to LF (tolerate optional CR and `;chunk-ext`).
        let Some(lf_rel) = raw[pos..].iter().position(|&b| b == b'\n') else {
            return Err("Missing chunk size line terminator");
        };
        let line_end = pos + lf_rel;
        let line_slice = if line_end > pos && raw[line_end - 1] == b'\r' {
            &raw[pos..line_end - 1]
        } else {
            &raw[pos..line_end]
        };
        pos = line_end + 1;

        let size_part = match line_slice.iter().position(|&b| b == b';') {
            Some(semi) => &line_slice[..semi],
            None => line_slice,
        };
        let Ok(size_str) = core::str::from_utf8(size_part) else {
            return Err("Invalid chunk size encoding");
        };
        let hex_trim = size_str.trim();
        if hex_trim.is_empty() {
            return Err("Empty chunk size");
        }
        let chunk_len = usize::from_str_radix(hex_trim, 16).map_err(|_| "Invalid hex chunk size")?;
        if chunk_len == 0 {
            return Ok(out);
        }
        if out.len().saturating_add(chunk_len) > MAX_HTTP_DECODE_BYTES {
            return Err("Chunked payload exceeds decode limit");
        }
        let data_end = pos
            .checked_add(chunk_len)
            .ok_or("Chunk length overflow")?;
        if data_end > len {
            return Err("Truncated chunk payload");
        }
        out.extend_from_slice(&raw[pos..data_end]);
        pos = data_end;

        if pos < len && raw[pos] == b'\r' {
            pos += 1;
        }
        if pos >= len || raw[pos] != b'\n' {
            return Err("Missing CRLF after chunk payload");
        }
        pos += 1;
    }
}

/// Pure-integer RFC 1950 (`zlib`), RFC 1952 (`gzip`), or raw RFC 1951 (`deflate`) decoder.
pub fn decode_deflate_or_zlib(data: &[u8], max_out: usize) -> Result<Vec<u8>, &'static str> {
    if data.is_empty() {
        return Err("Empty deflate stream");
    }
    let cap = max_out.min(MAX_HTTP_DECODE_BYTES);
    if data.len() >= 2 && data[0] == 0x1F && data[1] == 0x8B {
        return png::inflate_gzip(data, cap);
    }
    if data.len() >= 6
        && (data[0] & 0x0F) == 8
        && (((data[0] as u16) << 8) | (data[1] as u16)) % 31 == 0
    {
        return png::inflate_zlib(data, cap);
    }
    png::inflate_raw(data, cap)
}

struct BrBitReader<'a> {
    data: &'a [u8],
    bit_pos: usize,
}

impl<'a> BrBitReader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, bit_pos: 0 }
    }

    fn total_bits(&self) -> usize {
        self.data.len().saturating_mul(8)
    }

    fn read_bits(&mut self, n: u8) -> Result<u32, &'static str> {
        if n == 0 {
            return Ok(0);
        }
        if n > 24 {
            return Err("Brotli bit read > 24");
        }
        let end = self
            .bit_pos
            .checked_add(n as usize)
            .ok_or("Brotli bit overflow")?;
        if end > self.total_bits() {
            return Err("Truncated Brotli stream");
        }
        let mut val = 0u32;
        for shift in 0..n {
            let bp = self.bit_pos + shift as usize;
            let byte = self.data[bp >> 3];
            let bit = ((byte >> (bp & 7)) & 1) as u32;
            val |= bit << shift;
        }
        self.bit_pos = end;
        Ok(val)
    }

    fn align_byte_zero_pad(&mut self) -> Result<(), &'static str> {
        let rem = self.bit_pos & 7;
        if rem != 0 {
            let pad = self.read_bits((8 - rem) as u8)?;
            if pad != 0 {
                return Err("Non-zero Brotli byte-alignment padding");
            }
        }
        Ok(())
    }

    fn read_aligned_bytes(&mut self, count: usize, out: &mut Vec<u8>) -> Result<(), &'static str> {
        self.align_byte_zero_pad()?;
        let start = self.bit_pos >> 3;
        let end = start
            .checked_add(count)
            .ok_or("Brotli byte count overflow")?;
        if end > self.data.len() {
            return Err("Truncated Brotli uncompressed meta-block");
        }
        out.extend_from_slice(&self.data[start..end]);
        self.bit_pos = end << 3;
        Ok(())
    }

    fn skip_aligned_bytes(&mut self, count: usize) -> Result<(), &'static str> {
        self.align_byte_zero_pad()?;
        let start = self.bit_pos >> 3;
        let end = start
            .checked_add(count)
            .ok_or("Brotli metadata skip overflow")?;
        if end > self.data.len() {
            return Err("Truncated Brotli metadata block");
        }
        self.bit_pos = end << 3;
        Ok(())
    }
}

#[derive(Clone)]
struct BrPrefixTree {
    // Canonical code lookup: for each bit length l (1..=15), ordered symbols.
    counts: [u16; 16],
    syms: Vec<u16>,
    single_sym: Option<u16>,
}

impl BrPrefixTree {
    fn from_code_lengths(lens: &[u8]) -> Result<Self, &'static str> {
        let mut counts = [0u16; 16];
        let mut nonzero = 0usize;
        let mut last_sym = 0u16;
        for (sym, &l) in lens.iter().enumerate() {
            if l > 15 {
                return Err("Brotli code length > 15");
            }
            if l > 0 {
                counts[l as usize] = counts[l as usize].saturating_add(1);
                nonzero += 1;
                last_sym = sym as u16;
            }
        }
        if nonzero == 0 {
            return Err("Empty Brotli prefix tree");
        }
        if nonzero == 1 {
            return Ok(Self {
                counts,
                syms: alloc::vec![last_sym],
                single_sym: Some(last_sym),
            });
        }
        // Kraft sum check (must be <= 1 << 15).
        let mut left = 1i32;
        for bits in 1..=15usize {
            left <<= 1;
            left -= counts[bits] as i32;
            if left < 0 {
                return Err("Oversubscribed Brotli Huffman tree");
            }
        }
        let mut offsets = [0usize; 16];
        let mut total = 0usize;
        for bits in 1..=15usize {
            offsets[bits] = total;
            total += counts[bits] as usize;
        }
        let mut syms = alloc::vec![0u16; total];
        for (sym, &l) in lens.iter().enumerate() {
            if l > 0 {
                let idx = offsets[l as usize];
                syms[idx] = sym as u16;
                offsets[l as usize] += 1;
            }
        }
        Ok(Self {
            counts,
            syms,
            single_sym: None,
        })
    }

    fn decode(&self, br: &mut BrBitReader<'_>) -> Result<u16, &'static str> {
        if let Some(s) = self.single_sym {
            return Ok(s);
        }
        // Canonical MSB-first value assembled from LSB-first Brotli bitstream (RFC 7932 §3.2).
        let mut code = 0u32;
        let mut first = 0u32;
        let mut index = 0usize;
        for len in 1..=15usize {
            code = (code << 1) | br.read_bits(1)?;
            let count = self.counts[len] as u32;
            if code < first + count {
                return Ok(self.syms[index + (code - first) as usize]);
            }
            index += count as usize;
            first = (first + count) << 1;
        }
        Err("Invalid Brotli Huffman code")
    }
}

fn br_ceil_log2(alphabet_size: usize) -> u8 {
    let mut bits = 0u8;
    let mut v = 1usize;
    while v < alphabet_size && bits < 16 {
        v <<= 1;
        bits += 1;
    }
    bits
}

fn br_read_var_len_uint8(br: &mut BrBitReader<'_>) -> Result<usize, &'static str> {
    if br.read_bits(1)? == 0 {
        return Ok(0);
    }
    let nbits = br.read_bits(3)? as u8;
    if nbits == 0 {
        return Ok(1);
    }
    Ok((br.read_bits(nbits)? as usize) + (1usize << nbits))
}

fn br_read_prefix_code(
    br: &mut BrBitReader<'_>,
    alphabet_size: usize,
) -> Result<BrPrefixTree, &'static str> {
    const CODE_LEN_ORDER: [usize; 18] = [
        1, 2, 3, 4, 0, 5, 17, 6, 16, 7, 8, 9, 10, 11, 12, 13, 14, 15,
    ];
    let hskip = br.read_bits(2)?;
    if hskip == 1 {
        // Simple prefix code (RFC 7932 §3.5)
        let nsym = (br.read_bits(2)? as usize) + 1;
        let max_bits = br_ceil_log2(alphabet_size);
        let mut syms = [0usize; 4];
        for i in 0..nsym {
            let s = br.read_bits(max_bits)? as usize;
            if s >= alphabet_size {
                return Err("Brotli simple symbol out of range");
            }
            for j in 0..i {
                if syms[j] == s {
                    return Err("Duplicate Brotli simple symbol");
                }
            }
            syms[i] = s;
        }
        let mut lens = alloc::vec![0u8; alphabet_size];
        match nsym {
            1 => lens[syms[0]] = 1,
            2 => {
                lens[syms[0]] = 1;
                lens[syms[1]] = 1;
            }
            3 => {
                lens[syms[0]] = 1;
                lens[syms[1]] = 2;
                lens[syms[2]] = 2;
            }
            4 => {
                let tree_sel = br.read_bits(1)?;
                if tree_sel == 0 {
                    lens[syms[0]] = 2;
                    lens[syms[1]] = 2;
                    lens[syms[2]] = 2;
                    lens[syms[3]] = 2;
                } else {
                    lens[syms[0]] = 1;
                    lens[syms[1]] = 2;
                    lens[syms[2]] = 3;
                    lens[syms[3]] = 3;
                }
            }
            _ => return Err("Invalid Brotli simple nsym"),
        }
        return BrPrefixTree::from_code_lengths(&lens);
    }

    // Complex prefix code (RFC 7932 §3.5)
    let mut cl_lens = [0u8; 18];
    let mut space = 32i32;
    for &idx in CODE_LEN_ORDER.iter().skip(hskip as usize) {
        if space <= 0 {
            break;
        }
        let l = match br.read_bits(2)? {
            0 => 0u8, // 00 -> 0
            1 => 4u8, // 01 -> 4
            2 => 3u8, // 10 -> 3
            _ => {
                // 11...
                if br.read_bits(1)? == 0 {
                    2u8 // 110 -> 2
                } else if br.read_bits(1)? == 0 {
                    1u8 // 1110 -> 1
                } else {
                    5u8 // 1111 -> 5
                }
            }
        };
        cl_lens[idx] = l;
        if l != 0 {
            space -= 32 >> l;
        }
    }
    let cl_tree = BrPrefixTree::from_code_lengths(&cl_lens)?;
    let mut lens = alloc::vec![0u8; alphabet_size];
    let mut sym = 0usize;
    let mut prev_nonzero = 8u8;
    let mut prev_repeat = 0usize;
    let mut prev_repeat_val = 0u8;
    let mut rem_space = 32768i32;

    while sym < alphabet_size && rem_space > 0 {
        let code = cl_tree.decode(br)? as u8;
        if code < 16 {
            lens[sym] = code;
            sym += 1;
            if code != 0 {
                prev_nonzero = code;
                rem_space -= 32768 >> code;
            }
            prev_repeat = 0;
        } else if code == 16 || code == 17 {
            let extra_bits = if code == 16 { 2 } else { 3 };
            let val = if code == 16 { prev_nonzero } else { 0 };
            let delta = br.read_bits(extra_bits)? as usize;
            let count = if prev_repeat > 0 && prev_repeat_val == val {
                let next = ((prev_repeat - 2) << extra_bits) + 3 + delta;
                let diff = next.saturating_sub(prev_repeat);
                prev_repeat = next;
                diff
            } else {
                prev_repeat_val = val;
                prev_repeat = 3 + delta;
                prev_repeat
            };
            for _ in 0..count {
                if sym >= alphabet_size {
                    return Err("Brotli Huffman repeat overflow");
                }
                lens[sym] = val;
                sym += 1;
                if val != 0 {
                    rem_space -= 32768 >> val;
                }
            }
        } else {
            return Err("Invalid Brotli repeat symbol");
        }
    }
    BrPrefixTree::from_code_lengths(&lens)
}

fn br_decode_insert_and_copy(cmd: usize, br: &mut BrBitReader<'_>) -> Result<(usize, usize, bool), &'static str> {
    const INS_BASE: [usize; 24] = [
        0, 1, 2, 3, 4, 5, 6, 8, 10, 14, 18, 26, 34, 50, 66, 98, 130, 194, 322, 578, 1090, 2114,
        6210, 22594,
    ];
    const INS_EXTRA: [u8; 24] = [
        0, 0, 0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 7, 8, 9, 10, 12, 14, 24,
    ];
    const CPY_BASE: [usize; 24] = [
        2, 3, 4, 5, 6, 7, 8, 9, 10, 12, 14, 18, 22, 30, 38, 54, 70, 102, 134, 198, 326, 582, 1094,
        2118,
    ];
    const CPY_EXTRA: [u8; 24] = [
        0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 7, 8, 9, 10, 24,
    ];
    if cmd >= 704 {
        return Err("Brotli command out of range");
    }
    let use_last_dist = cmd < 128;
    let range_idx = cmd >> 6;
    let (ins_row, cpy_row) = match range_idx {
        0 => (0, 0),
        1 => (0, 8),
        2 => (0, 0),
        3 => (0, 8),
        4 => (8, 0),
        5 => (8, 8),
        6 => (0, 16),
        7 => (8, 16),
        8 => (16, 0),
        9 => (16, 8),
        _ => (16, 16),
    };
    let ins_code = ins_row + ((cmd >> 3) & 7);
    let cpy_code = cpy_row + (cmd & 7);
    let ins_len = INS_BASE[ins_code] + (br.read_bits(INS_EXTRA[ins_code])? as usize);
    let cpy_len = CPY_BASE[cpy_code] + (br.read_bits(CPY_EXTRA[cpy_code])? as usize);
    Ok((ins_len, cpy_len, use_last_dist))
}

fn br_decode_distance(
    sym: usize,
    npostfix: u32,
    ndirect: usize,
    dist_ring: &mut [usize; 4],
    br: &mut BrBitReader<'_>,
) -> Result<usize, &'static str> {
    if sym < 16 {
        let d = match sym {
            0 => dist_ring[0],
            1 => dist_ring[1],
            2 => dist_ring[2],
            3 => dist_ring[3],
            4 => dist_ring[0].saturating_sub(1),
            5 => dist_ring[0].saturating_add(1),
            6 => dist_ring[0].saturating_sub(2),
            7 => dist_ring[0].saturating_add(2),
            8 => dist_ring[0].saturating_sub(3),
            9 => dist_ring[0].saturating_add(3),
            10 => dist_ring[1].saturating_sub(1),
            11 => dist_ring[1].saturating_add(1),
            12 => dist_ring[1].saturating_sub(2),
            13 => dist_ring[1].saturating_add(2),
            14 => dist_ring[1].saturating_sub(3),
            _ => dist_ring[1].saturating_add(3),
        };
        if d == 0 {
            return Err("Invalid Brotli ring distance");
        }
        if sym != 0 {
            dist_ring[3] = dist_ring[2];
            dist_ring[2] = dist_ring[1];
            dist_ring[1] = dist_ring[0];
            dist_ring[0] = d;
        }
        return Ok(d);
    }
    let rel = sym - 16;
    let dist = if rel < ndirect {
        rel + 1
    } else {
        let dcode = rel - ndirect;
        let hcode = dcode >> npostfix;
        let lcode = dcode & ((1usize << npostfix) - 1);
        let ndistbits = 1 + (hcode >> 1);
        let offset = ((2 + (hcode & 1)) << ndistbits) - 4;
        let extra = br.read_bits(ndistbits as u8)? as usize;
        ((offset + extra) << npostfix) + lcode + ndirect + 1
    };
    dist_ring[3] = dist_ring[2];
    dist_ring[2] = dist_ring[1];
    dist_ring[1] = dist_ring[0];
    dist_ring[0] = dist;
    Ok(dist)
}

/// Pure-integer RFC 7932 Brotli (`Content-Encoding: br`) meta-block decoder.
/// Handles uncompressed meta-blocks, metadata blocks, simple/complex canonical prefix codes,
/// insert-and-copy commands, and LZ77 backward references with strict bounds checking.
pub fn decode_brotli_simple(data: &[u8], max_out: usize) -> Result<Vec<u8>, &'static str> {
    if data.is_empty() {
        return Err("Empty Brotli stream");
    }
    let cap = max_out.min(MAX_HTTP_DECODE_BYTES);
    let mut br = BrBitReader::new(data);

    // WBITS header (RFC 7932 §9.1)
    let _wbits = if br.read_bits(1)? == 0 {
        16u8
    } else {
        let n = br.read_bits(3)?;
        if n != 0 {
            17 + (n as u8)
        } else {
            let m = br.read_bits(3)?;
            if m == 1 {
                return Err("Reserved Brotli WBITS encoding");
            }
            if m == 0 { 17 } else { 8 + (m as u8) }
        }
    };

    let mut out = Vec::new();
    let mut dist_ring: [usize; 4] = [4, 11, 15, 16];

    loop {
        let is_last = br.read_bits(1)? == 1;
        if is_last && br.read_bits(1)? == 1 {
            break;
        }
        let mnibbles = match br.read_bits(2)? {
            0 => 4u8,
            1 => 5u8,
            2 => 6u8,
            _ => 0u8,
        };
        if mnibbles == 0 {
            if br.read_bits(1)? != 0 {
                return Err("Non-zero Brotli metadata reserved bit");
            }
            let mskip_bytes = br.read_bits(2)? as usize;
            if mskip_bytes == 0 {
                br.align_byte_zero_pad()?;
            } else {
                let mut mskip_len = 0usize;
                for i in 0..mskip_bytes {
                    mskip_len |= (br.read_bits(8)? as usize) << (i * 8);
                }
                br.skip_aligned_bytes(mskip_len + 1)?;
            }
            if is_last {
                break;
            }
            continue;
        }

        let mlen = (br.read_bits(mnibbles * 4)? as usize) + 1;
        if out.len().saturating_add(mlen) > cap {
            return Err("Brotli payload exceeds decode limit");
        }

        let is_uncompressed = if !is_last {
            br.read_bits(1)? == 1
        } else {
            false
        };
        if is_uncompressed {
            br.read_aligned_bytes(mlen, &mut out)?;
            continue;
        }

        // Compressed meta-block (single block-type fast path for literals, commands, distances).
        let nbltypes_l = br_read_var_len_uint8(&mut br)? + 1;
        let nbltypes_i = br_read_var_len_uint8(&mut br)? + 1;
        let nbltypes_d = br_read_var_len_uint8(&mut br)? + 1;
        if nbltypes_l != 1 || nbltypes_i != 1 || nbltypes_d != 1 {
            return Err("Unsupported multi-block-type Brotli meta-block");
        }

        let npostfix = br.read_bits(2)?;
        let ndirect = (br.read_bits(4)? as usize) << npostfix;
        let _ctx_mode = br.read_bits(2)?;
        let ntrees_l = br_read_var_len_uint8(&mut br)? + 1;
        let ntrees_d = br_read_var_len_uint8(&mut br)? + 1;
        if ntrees_l != 1 || ntrees_d != 1 {
            return Err("Unsupported multi-tree Brotli context map");
        }

        let dist_alphabet = 16usize
            .saturating_add(ndirect)
            .saturating_add(48usize << npostfix);
        let lit_tree = br_read_prefix_code(&mut br, 256)?;
        let cmd_tree = br_read_prefix_code(&mut br, 704)?;
        let dist_tree = br_read_prefix_code(&mut br, dist_alphabet)?;

        let meta_start = out.len();
        while out.len() - meta_start < mlen {
            let cmd = cmd_tree.decode(&mut br)? as usize;
            let (ins_len, cpy_len, use_last_dist) = br_decode_insert_and_copy(cmd, &mut br)?;
            if (out.len() - meta_start).saturating_add(ins_len) > mlen {
                return Err("Brotli insert length exceeds meta-block");
            }
            for _ in 0..ins_len {
                let lit = lit_tree.decode(&mut br)?;
                if lit > 255 {
                    return Err("Brotli literal out of range");
                }
                out.push(lit as u8);
            }
            if out.len() - meta_start >= mlen {
                break;
            }
            let dist = if use_last_dist {
                dist_ring[0]
            } else {
                let dsym = dist_tree.decode(&mut br)? as usize;
                br_decode_distance(dsym, npostfix, ndirect, &mut dist_ring, &mut br)?
            };
            if dist == 0 || dist > out.len() {
                return Err("Brotli backward distance out of bounds");
            }
            if (out.len() - meta_start).saturating_add(cpy_len) > mlen {
                return Err("Brotli copy length exceeds meta-block");
            }
            for _ in 0..cpy_len {
                let b = out[out.len() - dist];
                out.push(b);
            }
        }

        if is_last {
            break;
        }
    }

    Ok(out)
}

/// Decodes an HTTP response payload according to its `Content-Encoding` header (`gzip`, `deflate`, `br`, `identity`).
#[allow(dead_code)]
pub fn decode_http_content_encoding(body: &[u8], encoding: &str) -> Result<Vec<u8>, &'static str> {
    let enc = encoding.trim().to_ascii_lowercase();
    if enc.is_empty() || enc == "identity" {
        return Ok(body.to_vec());
    }
    if enc.contains("br") {
        return decode_brotli_simple(body, MAX_HTTP_DECODE_BYTES);
    }
    if enc.contains("gzip") || enc.contains("x-gzip") {
        return png::inflate_gzip(body, MAX_HTTP_DECODE_BYTES);
    }
    if enc.contains("deflate") {
        return decode_deflate_or_zlib(body, MAX_HTTP_DECODE_BYTES);
    }
    Ok(body.to_vec())
}

// ============================================================================
// Wave 1 (v91.0.0) Boot Self-Test
// ============================================================================

struct BrBitWriter {
    bytes: Vec<u8>,
    bit_pos: usize,
}

impl BrBitWriter {
    fn new() -> Self {
        Self {
            bytes: Vec::new(),
            bit_pos: 0,
        }
    }

    fn write_bits(&mut self, val: u32, n: u8) {
        for i in 0..n {
            let bit = ((val >> i) & 1) as u8;
            let byte_idx = self.bit_pos >> 3;
            if byte_idx >= self.bytes.len() {
                self.bytes.push(0);
            }
            self.bytes[byte_idx] |= bit << (self.bit_pos & 7);
            self.bit_pos += 1;
        }
    }

    fn align_byte(&mut self) {
        while (self.bit_pos & 7) != 0 {
            self.write_bits(0, 1);
        }
    }
}

/// Comprehensive Wave 1 (`v91.0.0`) self-test covering:
/// 1. Frame-sliced non-blocking `AsyncNavJob` progression and progress bar geometry
/// 2. Multi-hop HTTP redirects (`301`/`302`/`303` POST->GET + loop guard), `chunked`, `deflate`/`zlib`, and Brotli (`br`)
/// 3. Full RFC 6265 Cookie Jar (`Domain`, `Path`, `Secure`, `HttpOnly`, `Max-Age=0`, `SameSite`, cross-redirect continuity)
/// 4. Responsive `@media` filtering, external `<script src="...">` execution in `NativeSpaRuntime`, and `chrome://linux-vm`
#[allow(dead_code)]
pub fn async_browser_liveweb_v84_selftest() -> bool {
    // 1. Async navigation state machine & sleek progress bar geometry
    let mut app = BrowserApp::new();
    app.start_async_nav_synthetic("https://example.wmos.local/app");
    let mut saw_in_flight = false;
    let mut bar_ok = false;
    let mut steps = 0usize;
    let mut last_pct = 0u8;
    while app.poll_async_nav_tick() && steps < 16 {
        steps += 1;
        if let Some(p) = app.active_async_progress() {
            if p >= last_pct {
                last_pct = p;
            } else {
                return false;
            }
            saw_in_flight = true;
            if let Some((_x, y, w, h)) = app.async_progress_bar_rect(0, 0, 800) {
                if y == CHROME_TOP_H - 3 && h == 3 && w >= 2 && w < 800 {
                    bar_ok = true;
                }
            }
        }
        if app.async_nav_phase() == AsyncLoadPhase::Complete {
            break;
        }
    }
    let async_nav_ok = saw_in_flight
        && bar_ok
        && app.async_nav_phase() == AsyncLoadPhase::Complete
        && app.active_async_progress().is_none()
        && steps >= 4
        && steps <= 6;

    // 2a. Redirect URL resolution + multi-hop 301/302/303 (POST->GET) + loop guard
    let r1 = resolve_redirect_url("http://a.example/dir/page.html", "../v2/next?k=1");
    let r2 = resolve_redirect_url("https://a.example/p", "//b.example/login");
    let r3 = resolve_redirect_url("http://a.example/x/y", "/root");
    let redir_url_ok = r1 == "http://a.example/v2/next?k=1"
        && r2 == "https://b.example/login"
        && r3 == "http://a.example/root";

    let mut redir_jar = net::cookie::CookieJar::new();
    let redir_res = follow_redirects_with(
        "http://auth.wmos.test/submit",
        "POST",
        &mut redir_jar,
        8,
        |url, method, cookie_hdr| {
            if url == "http://auth.wmos.test/submit" && method == "POST" {
                Ok(RedirectHopResponse {
                    status: 303,
                    headers: String::from(
                        "Location: https://auth.wmos.test/step2\r\nSet-Cookie: sid=abc; Domain=.wmos.test; Path=/; Secure; HttpOnly; SameSite=Lax\r\n",
                    ),
                    body: Vec::new(),
                })
            } else if url == "https://auth.wmos.test/step2" && method == "GET" {
                if !cookie_hdr.map_or(false, |c| c.contains("sid=abc")) {
                    return Err("missing hop cookie");
                }
                Ok(RedirectHopResponse {
                    status: 302,
                    headers: String::from("Location: /final\r\n"),
                    body: Vec::new(),
                })
            } else if url == "https://auth.wmos.test/final" && method == "GET" {
                Ok(RedirectHopResponse {
                    status: 200,
                    headers: String::new(),
                    body: b"REDIRECT_OK".to_vec(),
                })
            } else {
                Err("unexpected hop")
            }
        },
    );
    let mut loop_jar = net::cookie::CookieJar::new();
    let loop_rejected = follow_redirects_with(
        "http://loop.test/a",
        "GET",
        &mut loop_jar,
        8,
        |url, _, _| {
            let loc = if url.ends_with("/a") { "/b" } else { "/a" };
            Ok(RedirectHopResponse {
                status: 301,
                headers: format!("Location: {}\r\n", loc),
                body: Vec::new(),
            })
        },
    )
    .is_err();
    let redir_chain_ok = match redir_res {
        Ok(res) => {
            res.final_url == "https://auth.wmos.test/final"
                && res.final_method == "GET"
                && res.hops == 2
                && res.chain.len() == 3
                && res.status == 200
                && res.body == b"REDIRECT_OK"
                && res.cookie_header.as_deref().map_or(false, |c| c.contains("sid=abc"))
        }
        Err(_) => false,
    };

    // 2b. HTTP/1.1 Transfer-Encoding: chunked decoder
    let chunked_ok = decode_chunked_body(b"5;ext=1\r\nHello\r\n6\r\n World\r\n0\r\nX-End: 1\r\n\r\n")
        .map_or(false, |b| b == b"Hello World")
        && decode_chunked_body(b"5\r\nHel").is_err();

    // 2c. Deflate / Zlib stored block decode + malformed rejection
    let raw_deflate_stored = [0x01u8, 0x05, 0x00, 0xFA, 0xFF, b'W', b'M', b'O', b'S', b'!'];
    let zlib_stored = [
        0x78u8, 0x01, 0x01, 0x05, 0x00, 0xFA, 0xFF, b'W', b'M', b'O', b'S', b'!', 0x00, 0x00, 0x00,
        0x00,
    ];
    let deflate_ok = decode_deflate_or_zlib(&raw_deflate_stored, 256)
        .map_or(false, |b| b == b"WMOS!")
        && decode_deflate_or_zlib(&zlib_stored, 256).map_or(false, |b| b == b"WMOS!")
        && decode_deflate_or_zlib(&[0x78, 0x9C, 0x01], 256).is_err();

    // 2d. RFC 7932 Brotli uncompressed meta-block + compressed LZ77 backward-ref meta-block
    let mut br_uncomp = BrBitWriter::new();
    br_uncomp.write_bits(0, 1); // WBITS = 16
    br_uncomp.write_bits(0, 1); // ISLAST = 0
    br_uncomp.write_bits(0, 2); // MNIBBLES = 4
    br_uncomp.write_bits(4, 16); // MLEN = 5 ("HELLO")
    br_uncomp.write_bits(1, 1); // ISUNCOMPRESSED = 1
    br_uncomp.align_byte();
    for &b in b"HELLO" {
        br_uncomp.write_bits(b as u32, 8);
    }
    br_uncomp.write_bits(1, 1); // ISLAST = 1
    br_uncomp.write_bits(1, 1); // ISLASTEMPTY = 1

    // Compressed Brotli meta-block: insert 1 literal 'A', then copy 3 bytes at dist=1 -> "AAAA"
    let mut br_lz = BrBitWriter::new();
    br_lz.write_bits(0, 1); // WBITS = 16
    br_lz.write_bits(1, 1); // ISLAST = 1
    br_lz.write_bits(0, 1); // ISLASTEMPTY = 0
    br_lz.write_bits(0, 2); // MNIBBLES = 4
    br_lz.write_bits(3, 16); // MLEN = 4 ("AAAA")
    br_lz.write_bits(0, 1); // NBLTYPESL = 1
    br_lz.write_bits(0, 1); // NBLTYPESI = 1
    br_lz.write_bits(0, 1); // NBLTYPESD = 1
    br_lz.write_bits(0, 2); // NPOSTFIX = 0
    br_lz.write_bits(0, 4); // NDIRECT = 0
    br_lz.write_bits(0, 2); // ctx_mode = 0
    br_lz.write_bits(0, 1); // NTREESL = 1
    br_lz.write_bits(0, 1); // NTREESD = 1
    // lit_tree: simple nsym=1, symbol='A' (65)
    br_lz.write_bits(1, 2); // HSKIP = 1
    br_lz.write_bits(0, 2); // NSYM - 1 = 0 -> 1 symbol
    br_lz.write_bits(b'A' as u32, 8);
    // cmd_tree: simple nsym=1, symbol = 128 + (1 << 3) + 1 = 137 (ins=1, cpy=3, read dist)
    br_lz.write_bits(1, 2);
    br_lz.write_bits(0, 2);
    br_lz.write_bits(137, 10);
    // dist_tree: simple nsym=1, symbol=16 (with npostfix=0, ndirect=0 -> 1 extra bit 0 gives dist=1)
    br_lz.write_bits(1, 2);
    br_lz.write_bits(0, 2);
    br_lz.write_bits(16, 6);
    br_lz.write_bits(0, 1); // extra bit for dcode=0 -> dist=1

    let brotli_ok = decode_brotli_simple(&br_uncomp.bytes, 256)
        .map_or(false, |b| b == b"HELLO")
        && decode_brotli_simple(&br_lz.bytes, 256).map_or(false, |b| b == b"AAAA")
        && decode_http_content_encoding(&br_uncomp.bytes, "br")
            .map_or(false, |b| b == b"HELLO")
        && decode_http_content_encoding(&zlib_stored, "deflate")
            .map_or(false, |b| b == b"WMOS!")
        && decode_http_content_encoding(b"plain", "identity")
            .map_or(false, |b| b == b"plain")
        && decode_brotli_simple(&[], 256).is_err()
        && decode_brotli_simple(&br_uncomp.bytes[..4], 256).is_err();

    let redir_chunk_br_ok = redir_url_ok && redir_chain_ok && loop_rejected && chunked_ok && deflate_ok && brotli_ok;

    // 3. RFC 6265 Cookie Jar (purely in-memory: never writes probe cookies to /disk/cookies.cfg)
    let mut jar = net::cookie::CookieJar::new();
    let hdrs = concat!(
        "Set-Cookie: sess=tok1; Domain=.example.com; Path=/app; Secure; HttpOnly; SameSite=Strict\r\n",
        "Set-Cookie: theme=dark; Path=/; Max-Age=60; SameSite=Lax\r\n",
        "Set-Cookie: bad=no; Domain=evil.org; Path=/\r\n",
        "Set-Cookie: dropme=1; Path=/\r\n",
    );
    let _ = jar.store_from_headers_for_url("sub.example.com", "/app/home", hdrs, 1000, 100);
    let https_same = jar.header_for_url("sub.example.com", "/app/page", true, false, true, 1000);
    let http_same = jar.header_for_url("sub.example.com", "/app/page", false, false, true, 1000);
    let https_cross = jar.header_for_url("sub.example.com", "/app/page", true, true, true, 1000);
    let https_no_httponly = jar.header_for_url("sub.example.com", "/app/page", true, false, false, 1000);
    let wrong_path = jar.header_for_url("sub.example.com", "/other", true, false, true, 1000);
    let evil_hdr = jar.header_for_url("evil.org", "/", true, false, true, 1000);
    let _ = jar.store_from_headers_for_url(
        "sub.example.com",
        "/",
        "Set-Cookie: dropme=gone; Path=/; Max-Age=0",
        1000,
        100,
    );
    let after_del = jar.header_for_url("sub.example.com", "/", true, false, true, 1000);
    let after_exp = jar.header_for_url("sub.example.com", "/", true, false, true, 1000 + 60 * 100);
    let ser = jar.serialize();
    let mut rt_jar = net::cookie::CookieJar::new();
    rt_jar.load_from_str(&format!("legacy.test|old|123\n{}", ser));
    let cookie_roundtrip_ok = rt_jar
        .header_for_url("legacy.test", "/", false, false, true, 1000)
        .as_deref()
        == Some("old=123")
        && rt_jar
            .header_for_url("sub.example.com", "/app/page", true, false, true, 1000)
            .map_or(false, |h| h.contains("sess=tok1"));

    let cookie_rfc6265_ok = https_same.as_deref() == Some("sess=tok1; theme=dark; dropme=1")
        && http_same.as_deref() == Some("theme=dark; dropme=1")
        && https_cross.as_deref() == Some("theme=dark; dropme=1")
        && https_no_httponly.as_deref() == Some("theme=dark; dropme=1")
        && wrong_path.as_deref() == Some("theme=dark; dropme=1")
        && evil_hdr.is_none()
        && after_del.as_deref() == Some("theme=dark")
        && after_exp.is_none()
        && cookie_roundtrip_ok;

    // 4. @media query filtering, external <script src="..."> execution, and chrome://linux-vm rendering
    let media_css = r#"
        .box { color: #111111; }
        @media screen and (max-width: 600px) { .box { color: #ff0000; } }
        @media (min-width: 800px) and (prefers-color-scheme: dark) { .box { color: #00ff00; } }
        @media (min-width: 800px) and (prefers-color-scheme: light) { .box { color: #0000ff; } }
    "#;
    let mut mobile_css = BrowserCssEngine::new_for_viewport(480, 800, false);
    mobile_css.add_css(media_css);
    let mut desk_dark_css = BrowserCssEngine::new_for_viewport(1280, 720, true);
    desk_dark_css.add_css(media_css);
    let mut desk_light_css = BrowserCssEngine::new_for_viewport(1280, 720, false);
    desk_light_css.add_css(media_css);
    let media_ok = mobile_css.resolve("div", None, "box", "").fg_color
        == Some(Color::rgb(0xFF, 0x00, 0x00))
        && desk_dark_css.resolve("div", None, "box", "").fg_color
            == Some(Color::rgb(0x00, 0xFF, 0x00))
        && desk_light_css.resolve("div", None, "box", "").fg_color
            == Some(Color::rgb(0x00, 0x00, 0xFF));

    let ext_html = r#"<html><body><div id="status">INIT</div><script src="/app.js"></script><script src="/app.js"></script></body></html>"#;
    let mut fetch_calls = 0usize;
    let spa_rt = web_engine::NativeSpaRuntime::from_html_with_external_scripts(ext_html, 4, |src| {
        fetch_calls += 1;
        if src == "/app.js" {
            Some(String::from("document.getElementById('status').textContent = 'EXT_JS_OK';"))
        } else {
            None
        }
    });
    let ext_js_ok = fetch_calls == 1
        && spa_rt.mutation_count > 0
        && spa_rt.doc.serialize_html().contains("EXT_JS_OK");

    app.load_into_active("chrome://linux-vm", false);
    let linux_vm_ok = app.active_url() == "chrome://linux-vm"
        && app.tabs[app.active_tab].blocks.iter().any(|b| match b {
            PageBlock::StyledCard { body, .. } => body.contains("WMVMBND1"),
            _ => false,
        });

    let media_extjs_ok = media_ok && ext_js_ok && linux_vm_ok;

    let ok = async_nav_ok && redir_chunk_br_ok && cookie_rfc6265_ok && media_extjs_ok;
    if ok {
        crate::serial_println!(
            "[wmos] browser_async_v84 selftest ok async_nav=ok redir_chunk_br=ok cookie_rfc6265=ok media_extjs=ok"
        );
    } else {
        crate::serial_println!(
            "[wmos] browser_async_v84 selftest fail async_nav={} redir_chunk_br={} (url={} chain={} loop={} chunk={} deflate={} br={}) cookie_rfc6265={} media_extjs={} (media={} extjs={} vm={})",
            async_nav_ok,
            redir_chunk_br_ok,
            redir_url_ok,
            redir_chain_ok,
            loop_rejected,
            chunked_ok,
            deflate_ok,
            brotli_ok,
            cookie_rfc6265_ok,
            media_extjs_ok,
            media_ok,
            ext_js_ok,
            linux_vm_ok
        );
    }
    ok
}

#[allow(dead_code)]
fn measure_chrome_icon_region(
    fb: &Framebuffer,
    x: usize,
    y: usize,
    w: usize,
    h: usize,
    bg: Color,
) -> (u64, usize, u32, usize) {
    let luma = |c: Color| -> u32 {
        (c.r as u32 * 77 + c.g as u32 * 150 + c.b as u32 * 29) >> 8
    };
    let mut hash = 0x9E37_79B9_7F4A_7C15u64;
    let mut min_l = 255u32;
    let mut max_l = 0u32;
    let mut changed = 0usize;
    let mut distinct: Vec<u16> = Vec::new();
    let max_x = x.saturating_add(w).min(fb.width());
    let max_y = y.saturating_add(h).min(fb.height());
    for py in y..max_y {
        for px in x..max_x {
            let c = fb.get_pixel(px, py);
            if c != bg {
                changed += 1;
            }
            let l = luma(c);
            min_l = min_l.min(l);
            max_l = max_l.max(l);
            let q = ((c.r >> 4) as u16) << 8 | ((c.g >> 4) as u16) << 4 | (c.b >> 4) as u16;
            if distinct.len() < 64 && !distinct.contains(&q) {
                distinct.push(q);
            }
            let delta = l.abs_diff(luma(bg));
            let bucket = (delta / 20) as u64;
            hash = hash.wrapping_mul(0xBF58_476D_1CE4_E5B9).wrapping_add(bucket + 1);
        }
    }
    (hash, distinct.len(), max_l.saturating_sub(min_l), changed)
}

/// Deterministic self-test for WMOS v91.0.0 Chrome Browser SF Symbol & Portal Brand Emblem upgrade:
/// verifies tab favicons (`LockShield` / `Globe` / `Sparkles`), toolbar icons (`ArrowRefresh`,
/// `HomeOutline`, `StarOutline` unstarred & starred), omnibox `TLS 1.3 CA` `Padlock`, and the
/// refined portal brand emblem on `https://wmos.test:18443/avatar.png` render cleanly without panics.
#[allow(dead_code)]
pub fn browser_icons_v90_selftest() -> bool {
    let fw = 960usize;
    let fh = 600usize;
    let mut vram = alloc::vec![0u32; fw * fh];
    let fb_info = crate::boot_info::FramebufferInfo {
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
    let mut fb = Framebuffer::new(fb_info);
    let win = Window {
        x: 0,
        y: 0,
        w: fw,
        h: fh,
        title: "WMOS Chrome",
        active: true,
    };

    // Build synthetic 36x36 cyan-blue portal orb matching `https://wmos.test:18443/avatar.png`
    let orb_sz = 36usize;
    let mut orb_px = Vec::with_capacity(orb_sz * orb_sz);
    let mut orb_al = Vec::with_capacity(orb_sz * orb_sz);
    for yy in 0..orb_sz {
        let dy = (yy as isize) * 2 - (orb_sz as isize - 1);
        for xx in 0..orb_sz {
            let dx = (xx as isize) * 2 - (orb_sz as isize - 1);
            let d2 = dx * dx + dy * dy;
            if d2 <= 32 * 32 {
                let r = (42 + (xx * 60) / orb_sz) as u8;
                let g = (132 + (yy * 88) / orb_sz) as u8;
                orb_px.push(Color::rgb(r, g, 248));
                orb_al.push(255u8);
            } else {
                orb_px.push(Color::rgb(0, 0, 0));
                orb_al.push(0u8);
            }
        }
    }

    let mut app = BrowserApp::new();
    app.tabs.clear();
    let mut t_https = BrowserTab::new_empty();
    t_https.url = String::from("https://wmos.test:18443/secure.html");
    t_https.title = String::from("WMOS Portal");
    t_https.badge = UrlBadge::HttpsCa;
    t_https.is_newtab = false;
    t_https.blocks = alloc::vec![
        PageBlock::Image {
            w: orb_sz,
            h: orb_sz,
            pixels: orb_px,
            alpha: Some(orb_al),
            disp_w_hint: Some(orb_sz),
            disp_h_hint: Some(orb_sz),
            standalone_photo: false,
            source: String::from("https://wmos.test:18443/avatar.png"),
        },
        PageBlock::Heading(1, String::from("WMOS Portal")),
    ];

    let mut t_http = BrowserTab::new_empty();
    t_http.url = String::from("http://10.0.2.2:18080/welcome.html");
    t_http.title = String::from("Welcome");
    t_http.badge = UrlBadge::Http;
    t_http.is_newtab = false;

    let t_local = BrowserTab::new_empty();

    app.tabs.push(t_https);
    app.tabs.push(t_http);
    app.tabs.push(t_local);
    app.active_tab = 0;
    app.omnibox_focused = false;
    app.user_bookmarks.clear();
    app.sync_omnibox_from_active();

    let (ox, oy) = win.client_origin();
    let cw = win.w.saturating_sub(BORDER_W * 2);
    let nav_y = oy + TAB_BAR_H;
    let omni_y = nav_y + 4;
    let omni_h = 24usize;
    let (omni_x, _, star_x, _, _) = nav_bar_layout(ox, cw);

    // 1. Render under Light theme and verify favicons, toolbar icons, padlock, star & portal orb
    let light_pal = color::Theme::Light.palette();
    app.render(&mut fb, &win, light_pal);

    // Exact tab geometry matching `render()` (3 unpinned tabs, no closed tabs)
    let right_tools_w = 28usize + 10;
    let avail_unpinned = cw.saturating_sub(36 + right_tools_w);
    let tab_w = (avail_unpinned / 3).clamp(58, 166);
    let ty = oy + 4;
    let th = TAB_BAR_H - 4;
    let fav_y = ty + (th.saturating_sub(12)) / 2;
    let active_tab_bg = Color::rgb(255, 255, 255);
    let inactive_tab_bg = Color::rgb(214, 219, 228);

    let (h_https, d_https, s_https, c_https) =
        measure_chrome_icon_region(&fb, ox + 6 + 8, fav_y, 12, 12, active_tab_bg);
    let (h_http, d_http, s_http, c_http) =
        measure_chrome_icon_region(&fb, ox + 6 + (tab_w + 4) + 8, fav_y, 12, 12, inactive_tab_bg);
    let (h_local, d_local, s_local, c_local) =
        measure_chrome_icon_region(&fb, ox + 6 + 2 * (tab_w + 4) + 8, fav_y, 12, 12, inactive_tab_bg);
    let favicons_ok = c_https >= 18
        && d_https >= 3
        && s_https >= 40
        && c_http >= 18
        && d_http >= 3
        && s_http >= 40
        && c_local >= 14
        && d_local >= 3
        && s_local >= 40
        && h_https != h_http
        && h_http != h_local
        && h_https != h_local;

    // Toolbar Reload (`i = 2`) & Home (`i = 3`) SF Symbols
    let nav_btn_bg = Color::rgb(240, 243, 248);
    let rel_bx = ox + 32 + 2 * 24;
    let home_bx = ox + 32 + 3 * 24;
    let sym_y = nav_y + 4 + (24usize.saturating_sub(14)) / 2;
    let (h_rel, d_rel, s_rel, c_rel) =
        measure_chrome_icon_region(&fb, rel_bx + 4, sym_y, 14, 14, nav_btn_bg);
    let (h_home, d_home, s_home, c_home) =
        measure_chrome_icon_region(&fb, home_bx + 4, sym_y, 14, 14, nav_btn_bg);
    let toolbar_ok = c_rel >= 20
        && d_rel >= 3
        && s_rel >= 50
        && c_home >= 20
        && d_home >= 3
        && s_home >= 50
        && h_rel != h_home;

    // Omnibox `TLS 1.3 CA` Padlock (`14x14` inside 18px badge pill)
    let (badge_bg, _) = UrlBadge::HttpsCa.colors(true);
    let badge_y = omni_y + (omni_h.saturating_sub(18)) / 2;
    let lock_x = omni_x + 7;
    let lock_y = badge_y + 2;
    let (_, d_lock, s_lock, c_lock) =
        measure_chrome_icon_region(&fb, lock_x, lock_y, 14, 14, badge_bg);
    let (_, _, _, c_shackle) = measure_chrome_icon_region(&fb, lock_x, lock_y + 2, 14, 4, badge_bg);
    let (_, _, _, c_body) = measure_chrome_icon_region(&fb, lock_x, lock_y + 7, 14, 6, badge_bg);
    let padlock_ok = c_lock >= 22 && d_lock >= 3 && s_lock >= 50 && c_shackle >= 4 && c_body >= 12;

    // Bookmark star unstarred vs starred (strictly in-memory: never writes to disk)
    let star_sym_x = star_x + (24usize.saturating_sub(14)) / 2;
    let star_sym_y = omni_y + (omni_h.saturating_sub(14)) / 2;
    let (h_star_off, d_star_off, s_star_off, c_star_off) =
        measure_chrome_icon_region(&fb, star_sym_x, star_sym_y, 14, 14, nav_btn_bg);

    // Portal brand orb (`https://wmos.test:18443/avatar.png`): verify centered white vector emblem
    // pixels inside orb AND strictly inset outer perimeter (zero clipped glow at box boundary)
    let mut orb_white_px = 0usize;
    let mut orb_border_clean = false;
    if let Some(hit) = app.img_hit_regions.first() {
        let cx0 = hit.x + hit.w / 4;
        let cx1 = hit.x + (hit.w * 3) / 4;
        let cy0 = hit.y + hit.h / 4;
        let cy1 = hit.y + (hit.h * 3) / 4;
        for py in cy0..cy1 {
            for px in cx0..cx1 {
                let c = fb.get_pixel(px, py);
                if c.r >= 210 && c.g >= 210 && c.b >= 210 {
                    orb_white_px += 1;
                }
            }
        }
        let is_page_bg = |c: Color| c.r >= 245 && c.g >= 245 && c.b >= 245;
        orb_border_clean = is_page_bg(fb.get_pixel(hit.x, hit.y))
            && is_page_bg(fb.get_pixel(hit.x + hit.w - 1, hit.y))
            && is_page_bg(fb.get_pixel(hit.x + hit.w / 2, hit.y))
            && is_page_bg(fb.get_pixel(hit.x, hit.y + hit.h / 2))
            && is_page_bg(fb.get_pixel(hit.x + hit.w - 1, hit.y + hit.h / 2))
            && is_page_bg(fb.get_pixel(hit.x + hit.w / 2, hit.y + hit.h - 1));
    }
    // Also verify `48x48` bilinear-scaled portal orb keeps clean perimeter + smooth white emblem
    let mut orb48_buf = alloc::vec![0x00FF_FFFFu32; 48 * 48];
    let orb48_info = crate::boot_info::FramebufferInfo {
        addr: orb48_buf.as_mut_ptr() as *mut u8,
        width: 48,
        height: 48,
        pitch: 48 * 4,
        bpp: 32,
        red_mask_size: 8,
        red_mask_shift: 16,
        green_mask_size: 8,
        green_mask_shift: 8,
        blue_mask_size: 8,
        blue_mask_shift: 0,
    };
    let mut orb48_fb = Framebuffer::new(orb48_info);
    orb48_fb.clear(color::WHITE);
    decorate_portal_brand_orb(&mut orb48_fb, 0, 0, 48, 48);
    let mut orb48_white = 0usize;
    let mut orb48_blue = 0usize;
    for py in 10..38usize {
        for px in 10..38usize {
            let c = orb48_fb.get_pixel(px, py);
            if c.r >= 210 && c.g >= 210 && c.b >= 210 {
                orb48_white += 1;
            } else if c.b >= 180 && c.r <= 120 {
                orb48_blue += 1;
            }
        }
    }
    let orb48_edges_clean = [(0usize, 0usize), (24, 0), (47, 24), (24, 47), (0, 24)]
        .iter()
        .all(|&(px, py)| {
            let c = orb48_fb.get_pixel(px, py);
            c.r == 255 && c.g == 255 && c.b == 255
        });
    let portal_orb_ok =
        orb_white_px >= 24 && orb_border_clean && orb48_white >= 80 && orb48_blue >= 120 && orb48_edges_clean;

    // 2. Toggle bookmark in-memory + switch to Dark theme and verify starred icon + newtab render
    app.user_bookmarks.push(BookmarkEntry {
        title: String::from("WMOS Portal"),
        url: String::from("https://wmos.test:18443/secure.html"),
    });
    let dark_pal = color::Theme::Dark.palette();
    app.render(&mut fb, &win, dark_pal);
    let star_on_bg = Color::rgb(78, 58, 18);
    let (h_star_on, d_star_on, s_star_on, c_star_on) =
        measure_chrome_icon_region(&fb, star_sym_x, star_sym_y, 14, 14, star_on_bg);
    let star_ok = c_star_off >= 14
        && d_star_off >= 3
        && s_star_off >= 40
        && c_star_on >= 24
        && d_star_on >= 3
        && s_star_on >= 50
        && h_star_off != h_star_on;

    // Verify chrome://newtab tab renders medallion + quick tiles cleanly without panics
    app.active_tab = 2;
    app.sync_omnibox_from_active();
    app.render(&mut fb, &win, dark_pal);

    let all_ok = favicons_ok && toolbar_ok && padlock_ok && star_ok && portal_orb_ok;
    if !all_ok {
        crate::serial_println!(
            "[wmos] browser_icons_v90 diag fav={} tool={} lock={} star={} orb={} (w36={} b36={} w48={} bl48={} e48={})",
            favicons_ok,
            toolbar_ok,
            padlock_ok,
            star_ok,
            portal_orb_ok,
            orb_white_px,
            orb_border_clean,
            orb48_white,
            orb48_blue,
            orb48_edges_clean
        );
    }
    all_ok
}
