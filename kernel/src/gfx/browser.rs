//! Pure-integer `#![no_std]` macOS Chrome-style native web & 4K local photo browser.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use crate::arch::pit;
use crate::drivers::keyboard::KeyEvent;
use crate::fs;
use crate::gfx::clipboard;
use crate::gfx::color::{self, Color, ThemePalette};
use crate::gfx::fb::Framebuffer;
use crate::gfx::{font, i18n};
use crate::gfx::ui::{BORDER_W, Window};
use crate::gfx::wallpaper;
use crate::net::{self, httpd, tcp, tls};

const MAX_TABS: usize = 4;
const TAB_BAR_H: usize = 24;
const NAV_BAR_H: usize = 26;
const BOOKMARK_BAR_H: usize = 20;
const CHROME_TOP_H: usize = TAB_BAR_H + NAV_BAR_H + BOOKMARK_BAR_H;
const LINE_SCROLL_PX: usize = 18;
const MAX_PREVIEW_W: usize = 380;
const MAX_PREVIEW_H: usize = 220;
const MAX_OMNIBOX_BYTES: usize = 256;

const BOOKMARKS: [(&str, &str, &str); 5] = [
    ("New Tab", "新标签页", "chrome://newtab"),
    ("Test Web", "测试网页", "http://10.0.2.2:18080/welcome.html"),
    ("4K Photo", "4K相片", "file:///home/wmos/Pictures/sequoia_4k.jpg"),
    ("CN Guide", "中文指南", "file:///home/wmos/Documents/cn_guide.txt"),
    ("Version", "版本兼容", "chrome://version"),
];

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
                    (Color::rgb(220, 246, 230), Color::rgb(24, 128, 56))
                } else {
                    (Color::rgb(26, 62, 42), Color::rgb(129, 201, 149))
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

#[derive(Clone)]
enum ClickTarget {
    SwitchTab(usize),
    CloseTab(usize),
    NewTab,
    Back,
    Forward,
    Reload,
    Home,
    FocusOmnibox,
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
        };
        app.load_into_active("chrome://newtab", false);
        app.focus_omnibox();
        app
    }

    pub fn focus_omnibox(&mut self) {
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
        preamble.push_str(
            "const __origGet = document.getElementById;\n\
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
                    let (title, blocks, forms) = render_http_payload(&raw, &path, &body);
                    if let Some(tab) = self.tabs.get_mut(self.active_tab) {
                        tab.url = raw.clone();
                        tab.title = title;
                        tab.badge = UrlBadge::Http;
                        tab.blocks = blocks;
                        tab.forms = forms;
                        tab.is_newtab = false;
                        tab.is_version = false;
                        tab.scroll_y = 0;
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
                    let (title, blocks, forms) =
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
        Ok((dst, bytes.len()))
    }

    pub fn handle_key(&mut self, ev: KeyEvent) -> bool {
        match ev {
            KeyEvent::Ctrl(b'l') => {
                self.focus_omnibox();
                return true;
            }
            KeyEvent::Ctrl(b'a') => {
                if !self.omnibox_focused {
                    self.focus_omnibox();
                } else {
                    self.omnibox_selected = true;
                    self.omnibox_cursor = self.omnibox.len();
                }
                return true;
            }
            KeyEvent::Ctrl(b'c') => {
                let text = if self.omnibox_focused {
                    self.omnibox.as_str()
                } else {
                    self.active_url()
                };
                clipboard::set(text);
                return false;
            }
            KeyEvent::Ctrl(b'v') => {
                let clip = clipboard::get();
                if clip.is_empty() {
                    return false;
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
                if self.omnibox_focused {
                    self.omnibox_focused = false;
                    self.omnibox_selected = false;
                    self.sync_omnibox_from_active();
                    return true;
                }
                return false;
            }
            KeyEvent::Enter => {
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
                    if !target.is_empty() {
                        self.navigate(&target);
                    } else {
                        self.omnibox_focused = false;
                        self.omnibox_selected = false;
                        self.sync_omnibox_from_active();
                    }
                    return true;
                }
                return false;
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
        } else {
            match ev {
                KeyEvent::Up => {
                    self.scroll_by(-3);
                    true
                }
                KeyEvent::Down => {
                    self.scroll_by(3);
                    true
                }
                _ => false,
            }
        }
    }

    pub fn handle_mouse(
        &mut self,
        win: &Window,
        mx: usize,
        my: usize,
        just_pressed: bool,
    ) -> (bool, BrowserAction) {
        if !just_pressed {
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

        if self.omnibox_focused {
            self.omnibox_focused = false;
            self.omnibox_selected = false;
            self.sync_omnibox_from_active();
            return (true, BrowserAction::None);
        }
        (false, BrowserAction::None)
    }

    fn dispatch_click_target(&mut self, target: ClickTarget) -> (bool, BrowserAction) {
        match target {
            ClickTarget::SwitchTab(idx) => {
                if idx < self.tabs.len() {
                    self.active_tab = idx;
                    self.omnibox_focused = false;
                    self.sync_omnibox_from_active();
                    return (true, BrowserAction::None);
                }
                (false, BrowserAction::None)
            }
            ClickTarget::CloseTab(idx) => {
                if self.tabs.len() > 1 && idx < self.tabs.len() {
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
                self.focus_omnibox();
                (true, BrowserAction::None)
            }
            ClickTarget::Navigate(url) => {
                self.focused_input_block = None;
                self.navigate(&url);
                (true, BrowserAction::None)
            }
            ClickTarget::SetWallpaper(source) => {
                self.omnibox_focused = false;
                self.focused_input_block = None;
                (true, BrowserAction::SetWallpaper(source))
            }
            ClickTarget::OpenFile(path) => {
                self.omnibox_focused = false;
                self.focused_input_block = None;
                (true, BrowserAction::OpenFile(path))
            }
            ClickTarget::FocusInput(bidx) => {
                self.omnibox_focused = false;
                self.omnibox_selected = false;
                self.focused_input_block = Some(bidx);
                (true, BrowserAction::None)
            }
            ClickTarget::ClickButton(bidx) => {
                self.omnibox_focused = false;
                self.omnibox_selected = false;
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
            let avail = cw.saturating_sub(36);
            let tab_w = (avail / count).clamp(72, 164);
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
                return Some(ClickTarget::Back);
            }
            if mx >= nav_x + 24 && mx < nav_x + 46 {
                return Some(ClickTarget::Forward);
            }
            if mx >= nav_x + 48 && mx < nav_x + 70 {
                return Some(ClickTarget::Reload);
            }
            if mx >= nav_x + 72 && mx < nav_x + 94 {
                return Some(ClickTarget::Home);
            }
            if mx >= nav_x + 100 && mx < ox + cw.saturating_sub(8) {
                return Some(ClickTarget::FocusOmnibox);
            }
            return None;
        }
        if my < oy + CHROME_TOP_H {
            let mut bx = ox + 8;
            for &(en, zh, url) in &BOOKMARKS {
                let label = i18n::tr(en, zh);
                let pw = font::text_width(label) + 12;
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
        self.tabs.remove(idx);
        if self.active_tab >= self.tabs.len() {
            self.active_tab = self.tabs.len() - 1;
        } else if idx < self.active_tab {
            self.active_tab -= 1;
        }
        self.omnibox_focused = false;
        self.sync_omnibox_from_active();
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

        let (title, badge, blocks, forms, is_newtab, is_version) = match &parsed {
            ParsedUrl::Chrome(page) => {
                match page.as_str() {
                    "newtab" | "" => (
                        String::from(i18n::tr("New Tab", "新标签页")),
                        UrlBadge::Local,
                        Vec::new(),
                        Vec::new(),
                        true,
                        false,
                    ),
                    "version" => (
                        String::from(i18n::tr("Chrome Version", "版本与兼容")),
                        UrlBadge::Local,
                        build_version_blocks(screen_w, screen_h, res_tier, proxy_cfg),
                        Vec::new(),
                        false,
                        true,
                    ),
                    "bookmarks" => (
                        String::from(i18n::tr("Bookmarks", "书签目录")),
                        UrlBadge::Local,
                        build_bookmarks_blocks(),
                        Vec::new(),
                        false,
                        false,
                    ),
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
                                    "Supported internal pages: chrome://newtab, chrome://version, chrome://bookmarks",
                                    "支持的内置页面: chrome://newtab, chrome://version, chrome://bookmarks",
                                )),
                                action_url: Some(String::from("chrome://newtab")),
                            },
                        ],
                        Vec::new(),
                        false,
                        false,
                    ),
                }
            }
            ParsedUrl::File(vfs_path) => {
                let (t, b) = load_file_url(vfs_path);
                (t, UrlBadge::File, b, Vec::new(), false, false)
            }
            ParsedUrl::Https {
                raw,
                host,
                port,
                path,
                fallback_http,
            } => {
                if let Some((pip, pport)) = proxy_cfg {
                    let (t, b) = load_http_via_proxy(pip, pport, raw);
                    (t, UrlBadge::Http, b, Vec::new(), false, false)
                } else {
                    let (t, badge, b, f) = load_https_url(raw, host, *port, path, fallback_http);
                    (t, badge, b, f, false, false)
                }
            }
            ParsedUrl::Http {
                raw,
                host,
                port,
                path,
            } => {
                let (t, badge, b, f) = load_http_url(raw, host, *port, path, proxy_cfg);
                (t, badge, b, f, false, false)
            }
        };

        self.focused_input_block = None;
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
        }
        self.sync_omnibox_from_active();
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

        let is_light = pal.win_bg.r > 180;
        let strip_bg = if is_light {
            Color::rgb(222, 226, 232)
        } else {
            Color::rgb(24, 26, 32)
        };
        let toolbar_bg = if is_light {
            Color::rgb(255, 255, 255)
        } else {
            Color::rgb(44, 46, 54)
        };
        let inactive_tab_bg = if is_light {
            Color::rgb(210, 214, 222)
        } else {
            Color::rgb(32, 34, 42)
        };
        let canvas_bg = if is_light {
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
            Color::rgb(241, 243, 246)
        } else {
            Color::rgb(28, 30, 36)
        };
        let text_primary = if is_light {
            Color::rgb(32, 33, 36)
        } else {
            Color::rgb(236, 238, 244)
        };
        let text_muted = if is_light {
            Color::rgb(95, 99, 104)
        } else {
            Color::rgb(154, 160, 172)
        };
        let link_col = if is_light {
            Color::rgb(26, 115, 232)
        } else {
            Color::rgb(138, 180, 248)
        };
        let hairline = if is_light {
            Color::rgb(214, 218, 224)
        } else {
            Color::rgb(62, 66, 76)
        };

        // 1. Tab Strip (top 24px)
        fb.fill_rect(ox, oy, cw, TAB_BAR_H, strip_bg);
        let tab_count = self.tabs.len().max(1);
        let avail_tab_w = cw.saturating_sub(36);
        let tab_w = (avail_tab_w / tab_count).clamp(72, 164);
        let mut tx = ox + 6;
        for idx in 0..self.tabs.len() {
            let is_active = idx == self.active_tab;
            let ty = oy + 3;
            let th = TAB_BAR_H - 3;
            if is_active {
                fb.fill_top_rounded_gradient_v(tx, ty, tab_w, th, 7, toolbar_bg, toolbar_bg);
                fb.fill_rect(tx, oy + TAB_BAR_H - 2, tab_w, 2, toolbar_bg);
            } else {
                fb.fill_top_rounded_gradient_v(
                    tx,
                    ty + 1,
                    tab_w,
                    th - 2,
                    6,
                    inactive_tab_bg,
                    inactive_tab_bg,
                );
            }

            // Mini accent dot on tab (emerald for TLS 1.3 HTTPS, blue for active HTTP/local)
            let dot_col = if is_active {
                if matches!(self.tabs[idx].badge, UrlBadge::Https | UrlBadge::HttpsCa) {
                    Color::rgb(52, 211, 153)
                } else {
                    Color::rgb(66, 133, 244)
                }
            } else {
                text_muted
            };
            fb.fill_rounded_rect(tx + 7, ty + 7, 6, 6, 3, dot_col);

            let close_reserve = if self.tabs.len() > 1 { 18 } else { 6 };
            let title_max = tab_w.saturating_sub(18 + close_reserve);
            let title_display = truncate_tab_title(self.tabs[idx].title.as_str(), title_max);
            fb.draw_str_clipped(
                tx + 17,
                ty + 6,
                title_max,
                title_display.as_str(),
                if is_active { text_primary } else { text_muted },
                None,
            );

            self.click_regions.push(ClickRegion {
                x: tx,
                y: ty,
                w: tab_w,
                h: th,
                target: ClickTarget::SwitchTab(idx),
            });

            if self.tabs.len() > 1 {
                let cx = tx + tab_w.saturating_sub(16);
                let cy = ty + 4;
                fb.draw_str(cx + 2, cy + 2, "x", text_muted, None);
                self.click_regions.push(ClickRegion {
                    x: cx,
                    y: cy,
                    w: 14,
                    h: 14,
                    target: ClickTarget::CloseTab(idx),
                });
            }

            tx += tab_w + 4;
        }

        if self.tabs.len() < MAX_TABS && tx + 22 <= ox + cw {
            let py = oy + 4;
            fb.fill_rounded_rect(tx, py, 20, 16, 8, inactive_tab_bg);
            fb.draw_str_centered(tx, py + 4, 20, "+", text_primary, None);
            self.click_regions.push(ClickRegion {
                x: tx,
                y: py,
                w: 20,
                h: 16,
                target: ClickTarget::NewTab,
            });
        }

        // 2. Navigation Toolbar (26px below tab bar)
        let nav_y = oy + TAB_BAR_H;
        fb.fill_rect(ox, nav_y, cw, NAV_BAR_H, toolbar_bg);

        let can_back = self.tabs.get(self.active_tab).map_or(false, |t| t.can_back());
        let can_fwd = self
            .tabs
            .get(self.active_tab)
            .map_or(false, |t| t.can_forward());
        let nav_btn_bg = if is_light {
            Color::rgb(238, 241, 245)
        } else {
            Color::rgb(56, 59, 68)
        };

        let nav_buttons: [(&str, bool, ClickTarget); 4] = [
            ("<", can_back, ClickTarget::Back),
            (">", can_fwd, ClickTarget::Forward),
            ("R", true, ClickTarget::Reload),
            ("H", true, ClickTarget::Home),
        ];
        for (i, (glyph, enabled, target)) in nav_buttons.into_iter().enumerate() {
            let bx = ox + 6 + i * 24;
            let by = nav_y + 3;
            fb.fill_rounded_rect(bx, by, 21, 20, 10, nav_btn_bg);
            let fg = if enabled { text_primary } else { text_muted };
            fb.draw_str_centered(bx, by + 6, 21, glyph, fg, None);
            self.click_regions.push(ClickRegion {
                x: bx,
                y: by,
                w: 21,
                h: 20,
                target,
            });
        }

        // Rounded Omnibox pill
        let omni_x = ox + 106;
        let omni_y = nav_y + 3;
        let omni_w = (ox + cw).saturating_sub(omni_x + 8);
        let omni_h = 20usize;
        if omni_w >= 64 {
            fb.fill_rounded_rect(omni_x, omni_y, omni_w, omni_h, 10, omnibox_bg);
            if self.omnibox_focused {
                fb.draw_rounded_rect_outline(
                    omni_x,
                    omni_y,
                    omni_w,
                    omni_h,
                    10,
                    Color::rgb(66, 133, 244),
                );
                if omni_w > 4 && omni_h > 4 {
                    fb.draw_rounded_rect_outline_alpha(
                        omni_x + 1,
                        omni_y + 1,
                        omni_w - 2,
                        omni_h - 2,
                        9,
                        Color::rgb(66, 133, 244),
                        160,
                    );
                }
            } else {
                fb.draw_rounded_rect_outline(omni_x, omni_y, omni_w, omni_h, 10, hairline);
            }

            let badge = self
                .tabs
                .get(self.active_tab)
                .map_or(UrlBadge::Local, |t| t.badge);
            let (badge_bg, badge_fg) = badge.colors(is_light);
            let badge_txt = badge.label();
            let badge_w = font::text_width(badge_txt) + 10;
            fb.fill_rounded_rect(omni_x + 4, omni_y + 3, badge_w, 14, 7, badge_bg);
            fb.draw_str_centered(omni_x + 4, omni_y + 6, badge_w, badge_txt, badge_fg, None);

            let text_x = omni_x + badge_w + 10;
            let text_max_w = omni_w.saturating_sub(badge_w + 18);
            let display_str = if self.omnibox_focused {
                self.omnibox.as_str()
            } else {
                self.active_url()
            };

            if self.omnibox_focused {
                let (slice, caret_px) =
                    visible_omnibox_slice(display_str, self.omnibox_cursor, text_max_w);
                if self.omnibox_selected && !slice.is_empty() {
                    let sel_w = font::text_width(slice).min(text_max_w);
                    fb.fill_rounded_rect(
                        text_x.saturating_sub(2),
                        omni_y + 3,
                        sel_w + 4,
                        14,
                        3,
                        Color::rgb(66, 133, 244),
                    );
                    fb.draw_str_clipped(text_x, omni_y + 6, text_max_w, slice, color::WHITE, None);
                } else {
                    fb.draw_str_clipped(text_x, omni_y + 6, text_max_w, slice, text_primary, None);
                    let cx = text_x + caret_px.min(text_max_w.saturating_sub(1));
                    fb.fill_rect(cx, omni_y + 4, 2, 12, Color::rgb(66, 133, 244));
                }
            } else {
                fb.draw_str_clipped(
                    text_x,
                    omni_y + 6,
                    text_max_w,
                    display_str,
                    text_primary,
                    None,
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

        // 3. Bookmarks Bar (20px below nav toolbar)
        let bm_y = nav_y + NAV_BAR_H;
        fb.fill_rect(ox, bm_y, cw, BOOKMARK_BAR_H, toolbar_bg);
        let pill_bg = if is_light {
            Color::rgb(240, 243, 248)
        } else {
            Color::rgb(56, 60, 70)
        };
        let mut bx = ox + 8;
        for &(en, zh, url) in &BOOKMARKS {
            let label = i18n::tr(en, zh);
            let pw = font::text_width(label) + 12;
            if bx + pw > ox + cw.saturating_sub(6) {
                break;
            }
            fb.fill_rounded_rect(bx, bm_y + 2, pw, 15, 7, pill_bg);
            fb.draw_str_centered(bx, bm_y + 5, pw, label, text_primary, None);
            self.click_regions.push(ClickRegion {
                x: bx,
                y: bm_y + 2,
                w: pw,
                h: 15,
                target: ClickTarget::Navigate(String::from(url)),
            });
            bx += pw + 6;
        }
        fb.draw_hline(ox, bm_y + BOOKMARK_BAR_H - 1, cw, hairline);

        // 4. Content Viewport
        let vp_x = ox;
        let vp_y = oy + CHROME_TOP_H;
        let vp_w = cw;
        let vp_h = ch.saturating_sub(CHROME_TOP_H);
        fb.fill_rect(vp_x, vp_y, vp_w, vp_h, canvas_bg);

        let is_newtab = self.tabs.get(self.active_tab).map_or(true, |t| t.is_newtab);
        if is_newtab {
            let content_h = self.render_newtab(
                fb,
                vp_x,
                vp_y,
                vp_w,
                vp_h,
                is_light,
                pal,
                text_primary,
                text_muted,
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
                hairline,
            );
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
        let mut cursor_y = 22usize;

        // 4-color scaled "WMOS Chrome" wordmark (11 chars * 16px = 176px)
        let wordmark: [(char, Color); 11] = [
            ('W', Color::rgb(66, 133, 244)),
            ('M', Color::rgb(234, 67, 53)),
            ('O', Color::rgb(251, 188, 5)),
            ('S', Color::rgb(52, 168, 83)),
            (' ', text_primary),
            ('C', Color::rgb(66, 133, 244)),
            ('h', Color::rgb(234, 67, 53)),
            ('r', Color::rgb(251, 188, 5)),
            ('o', Color::rgb(66, 133, 244)),
            ('m', Color::rgb(52, 168, 83)),
            ('e', Color::rgb(234, 67, 53)),
        ];
        let logo_w = wordmark.len() * 16;
        let logo_x = vp_x + vp_w.saturating_sub(logo_w) / 2;
        if let Some(sy) = content_to_screen(vp_y, cursor_y, scroll_y, 16, clip_top, clip_bot) {
            for (i, &(ch, col)) in wordmark.iter().enumerate() {
                if ch != ' ' {
                    let mut buf = [0u8; 4];
                    let s = ch.encode_utf8(&mut buf);
                    fb.draw_str_scaled(logo_x + i * 16, sy, s, col, None, 2);
                }
            }
        }
        cursor_y += 26;

        // Subtitle
        let subtitle = i18n::tr(
            "Native macOS-Style Web & 4K Photo Browser",
            "原生 macOS 风格网页与 4K 高清相片浏览器",
        );
        if let Some(sy) = content_to_screen(vp_y, cursor_y, scroll_y, 14, clip_top, clip_bot) {
            fb.draw_str_centered(vp_x + 12, sy, vp_w.saturating_sub(24), subtitle, text_muted, None);
        }
        cursor_y += 22;

        // Search / URL hint pill (click to focus omnibox)
        let search_w = vp_w.saturating_sub(64).clamp(180, 380);
        let search_x = vp_x + vp_w.saturating_sub(search_w) / 2;
        let search_h = 26usize;
        if let Some(sy) = content_to_screen(vp_y, cursor_y, scroll_y, search_h, clip_top, clip_bot) {
            let pill_bg = if is_light {
                Color::rgb(245, 247, 250)
            } else {
                pal.surface_alt
            };
            fb.fill_rounded_rect(search_x, sy, search_w, search_h, 13, pill_bg);
            fb.draw_rounded_rect_outline(search_x, sy, search_w, search_h, 13, hairline);
            let hint = i18n::tr(
                "Type any URL directly (e.g. http://example.com) + Enter...",
                "直接键入网址 (如 http://example.com) 并回车访问...",
            );
            fb.draw_str_clipped(
                search_x + 14,
                sy + 9,
                search_w.saturating_sub(28),
                hint,
                text_muted,
                None,
            );
            self.click_regions.push(ClickRegion {
                x: search_x,
                y: sy,
                w: search_w,
                h: search_h,
                target: ClickTarget::FocusOmnibox,
            });
        }
        cursor_y += 40;

        // 2x2 Quick Shortcut Tiles
        let tiles: [(&str, &str, &str, Color); 4] = [
            (
                "Test Web",
                "测试网页 (HTTP)",
                "http://10.0.2.2:18080/welcome.html",
                Color::rgb(66, 133, 244),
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
                Color::rgb(251, 188, 5),
            ),
            (
                "Version & Compat",
                "版本与跨平台兼容",
                "chrome://version",
                Color::rgb(234, 67, 53),
            ),
        ];

        let grid_w = vp_w.saturating_sub(48).clamp(200, 440);
        let grid_x = vp_x + vp_w.saturating_sub(grid_w) / 2;
        let gap = 12usize;
        let card_w = (grid_w.saturating_sub(gap)) / 2;
        let card_h = 52usize;
        let card_bg = if is_light {
            Color::rgb(246, 248, 252)
        } else {
            pal.surface_alt
        };

        for (i, &(en, zh, url, accent)) in tiles.iter().enumerate() {
            let col = i % 2;
            let row = i / 2;
            let cx = grid_x + col * (card_w + gap);
            let cy_content = cursor_y + row * (card_h + gap);
            if let Some(sy) = content_to_screen(vp_y, cy_content, scroll_y, card_h, clip_top, clip_bot)
            {
                fb.fill_rounded_rect(cx, sy, card_w, card_h, 8, card_bg);
                fb.draw_rounded_rect_outline(cx, sy, card_w, card_h, 8, hairline);
                fb.fill_rounded_rect(cx + 8, sy + 10, 6, card_h - 20, 3, accent);
                let title = i18n::tr(en, zh);
                fb.draw_str_clipped(
                    cx + 22,
                    sy + 12,
                    card_w.saturating_sub(30),
                    title,
                    text_primary,
                    None,
                );
                fb.draw_str_clipped(
                    cx + 22,
                    sy + 30,
                    card_w.saturating_sub(30),
                    url,
                    text_muted,
                    None,
                );
                self.click_regions.push(ClickRegion {
                    x: cx,
                    y: sy,
                    w: card_w,
                    h: card_h,
                    target: ClickTarget::Navigate(String::from(url)),
                });
            }
        }
        cursor_y += 2 * (card_h + gap) + 8;

        // Footer status & proxy info
        let footer = format!(
            "WMOS Chrome v14.0 | {}x{} ({}) | Proxy: {}",
            self.last_screen_w,
            self.last_screen_h,
            self.last_res_tier,
            self.proxy_str()
        );
        if let Some(sy) = content_to_screen(vp_y, cursor_y, scroll_y, 14, clip_top, clip_bot) {
            fb.draw_str_centered(vp_x + 12, sy, vp_w.saturating_sub(24), &footer, text_muted, None);
        }
        cursor_y + 22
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
        let Some(tab_scroll) = self.tabs.get(self.active_tab).map(|t| t.scroll_y) else {
            return;
        };
        let blocks_len = self.tabs[self.active_tab].blocks.len();
        let pad_x = 14usize;
        let content_x = vp_x + pad_x;
        let content_w = vp_w.saturating_sub(pad_x * 2 + 8);
        let clip_top = vp_y;
        let clip_bot = vp_y + vp_h;
        let mut cy = 12usize;

        for idx in 0..blocks_len {
            let block = self.tabs[self.active_tab].blocks[idx].clone();
            match block {
                PageBlock::Heading(level, text) => {
                    let lines = wrap_text(&text, content_w);
                    let fg = match level {
                        1 => pal.accent,
                        2 => text_primary,
                        _ => text_primary,
                    };
                    let step = if level == 1 { 18 } else { 16 };
                    for line in &lines {
                        if let Some(sy) =
                            content_to_screen(vp_y, cy, tab_scroll, 14, clip_top, clip_bot)
                        {
                            fb.draw_str_clipped(content_x, sy, content_w, line, fg, None);
                            // Crisp faux-bold stroke for headings (works on both ASCII & CJK)
                            if level <= 2 {
                                fb.draw_str_clipped(content_x + 1, sy, content_w, line, fg, None);
                            }
                        }
                        cy += step;
                    }
                    if level == 1 {
                        if let Some(sy) =
                            content_to_screen(vp_y, cy, tab_scroll, 2, clip_top, clip_bot)
                        {
                            fb.draw_hline(content_x, sy, content_w, hairline);
                        }
                        cy += 8;
                    } else {
                        cy += 4;
                    }
                }
                PageBlock::Paragraph(text) => {
                    let lines = wrap_text(&text, content_w);
                    for line in &lines {
                        if let Some(sy) =
                            content_to_screen(vp_y, cy, tab_scroll, 14, clip_top, clip_bot)
                        {
                            fb.draw_str_clipped(
                                content_x,
                                sy,
                                content_w,
                                line,
                                text_primary,
                                None,
                            );
                        }
                        cy += 15;
                    }
                    cy += 5;
                }
                PageBlock::Link { text, href } => {
                    let lines = wrap_text(&text, content_w);
                    for line in &lines {
                        let lw = font::text_width(line).min(content_w);
                        if let Some(sy) =
                            content_to_screen(vp_y, cy, tab_scroll, 14, clip_top, clip_bot)
                        {
                            fb.draw_str_clipped(content_x, sy, content_w, line, link_col, None);
                            fb.draw_hline(content_x, sy + 10, lw, link_col);
                            self.click_regions.push(ClickRegion {
                                x: content_x,
                                y: sy,
                                w: lw.max(24),
                                h: 14,
                                target: ClickTarget::Navigate(href.clone()),
                            });
                        }
                        cy += 16;
                    }
                    cy += 3;
                }
                PageBlock::Code(text) => {
                    let code_w = content_w.saturating_sub(16);
                    let mut wrapped = Vec::new();
                    for raw_line in text.lines() {
                        let mut parts = wrap_text(raw_line, code_w);
                        if parts.is_empty() {
                            parts.push(String::new());
                        }
                        wrapped.extend(parts);
                    }
                    if wrapped.is_empty() {
                        wrapped.push(String::new());
                    }
                    let box_h = wrapped.len() * 14 + 12;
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

                    let mut ly = cy + 6;
                    for line in &wrapped {
                        if let Some(sy) =
                            content_to_screen(vp_y, ly, tab_scroll, 12, clip_top, clip_bot)
                        {
                            fb.draw_str_clipped(
                                content_x + 8,
                                sy,
                                code_w,
                                line,
                                code_fg,
                                None,
                            );
                        }
                        ly += 14;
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
                    let frame_h = disp_h + 4;
                    let screen_top = (vp_y as isize) + (cy as isize) - (tab_scroll as isize);
                    let screen_bot = screen_top + (frame_h as isize);
                    if screen_bot > clip_top as isize && screen_top < clip_bot as isize {
                        let vis_top = screen_top.max(clip_top as isize) as usize;
                        let vis_bot = screen_bot.min(clip_bot as isize) as usize;
                        if vis_bot > vis_top {
                            fb.fill_rect(
                                content_x,
                                vis_top,
                                disp_w + 4,
                                vis_bot - vis_top,
                                hairline,
                            );
                        }
                        blit_image_clipped(
                            fb,
                            content_x + 2,
                            screen_top + 2,
                            disp_w,
                            disp_h,
                            w,
                            h,
                            &pixels,
                            clip_top,
                            clip_bot,
                        );
                    }
                    cy += frame_h + 8;

                    // [Set as Wallpaper] / [设为桌面壁纸] action pill
                    let btn_label = i18n::tr("Set as Wallpaper", "设为桌面壁纸");
                    let btn_w = font::text_width(btn_label) + 20;
                    let btn_h = 22usize;
                    if let Some(sy) =
                        content_to_screen(vp_y, cy, tab_scroll, btn_h, clip_top, clip_bot)
                    {
                        fb.fill_rounded_rect(
                            content_x,
                            sy,
                            btn_w,
                            btn_h,
                            11,
                            Color::rgb(26, 115, 232),
                        );
                        fb.draw_str_centered(
                            content_x,
                            sy + 7,
                            btn_w,
                            btn_label,
                            color::WHITE,
                            None,
                        );
                        self.click_regions.push(ClickRegion {
                            x: content_x,
                            y: sy,
                            w: btn_w,
                            h: btn_h,
                            target: ClickTarget::SetWallpaper(source.clone()),
                        });
                        let src_x = content_x + btn_w + 10;
                        let src_max = content_w.saturating_sub(btn_w + 12);
                        if src_max > 24 {
                            fb.draw_str_clipped(src_x, sy + 7, src_max, &source, text_muted, None);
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
                        body_lines.extend(wrap_text(raw_l, inner_w));
                    }
                    let has_action = action_url.is_some();
                    let box_h = 10 + 16 + body_lines.len() * 15 + if has_action { 30 } else { 8 };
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
                        Color::rgb(26, 115, 232)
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
                        content_to_screen(vp_y, by, tab_scroll, 14, clip_top, clip_bot)
                    {
                        fb.draw_str_clipped(content_x + 12, sy, inner_w, &title, accent, None);
                        fb.draw_str_clipped(content_x + 13, sy, inner_w, &title, accent, None);
                    }
                    by += 18;
                    for line in &body_lines {
                        if let Some(sy) =
                            content_to_screen(vp_y, by, tab_scroll, 14, clip_top, clip_bot)
                        {
                            fb.draw_str_clipped(
                                content_x + 12,
                                sy,
                                inner_w,
                                line,
                                text_primary,
                                None,
                            );
                        }
                        by += 15;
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
                        let bw = font::text_width(btn_txt) + 18;
                        if let Some(sy) =
                            content_to_screen(vp_y, by, tab_scroll, 20, clip_top, clip_bot)
                        {
                            fb.fill_rounded_rect(content_x + 12, sy, bw, 20, 10, accent);
                            fb.draw_str_centered(
                                content_x + 12,
                                sy + 6,
                                bw,
                                btn_txt,
                                color::WHITE,
                                None,
                            );
                            self.click_regions.push(ClickRegion {
                                x: content_x + 12,
                                y: sy,
                                w: bw,
                                h: 20,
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
                        body_lines.extend(wrap_text(raw_l, inner_w));
                    }
                    let has_title = !title.is_empty();
                    let box_h = 12 + if has_title { 18 } else { 0 } + body_lines.len() * 15 + 6;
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
                            content_to_screen(vp_y, by, tab_scroll, 14, clip_top, clip_bot)
                        {
                            fb.draw_str_clipped(content_x + 12, sy, inner_w, &title, accent, None);
                        }
                        by += 18;
                    }
                    for line in &body_lines {
                        if let Some(sy) =
                            content_to_screen(vp_y, by, tab_scroll, 14, clip_top, clip_bot)
                        {
                            fb.draw_str_clipped(content_x + 12, sy, inner_w, line, fg, None);
                        }
                        by += 15;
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
                    let box_h = 26usize;
                    let is_foc = self.focused_input_block == Some(idx);
                    let bg = if is_light {
                        color::WHITE
                    } else {
                        Color::rgb(24, 28, 38)
                    };
                    let border = if is_foc {
                        Color::rgb(26, 115, 232)
                    } else {
                        hairline
                    };
                    if let Some(sy) =
                        content_to_screen(vp_y, cy, tab_scroll, box_h, clip_top, clip_bot)
                    {
                        fb.fill_rounded_rect(content_x, sy, box_w, box_h, 6, bg);
                        fb.draw_rounded_rect_outline(content_x, sy, box_w, box_h, 6, border);
                        if value.is_empty() {
                            let ph = if placeholder.is_empty() {
                                i18n::tr("Type text...", "请输入内容...")
                            } else {
                                placeholder.as_str()
                            };
                            fb.draw_str_clipped(
                                content_x + 8,
                                sy + 8,
                                box_w.saturating_sub(16),
                                ph,
                                text_muted,
                                None,
                            );
                        } else {
                            let shown = if is_password {
                                "*".repeat(value.chars().count().min(32))
                            } else {
                                value.clone()
                            };
                            fb.draw_str_clipped(
                                content_x + 8,
                                sy + 8,
                                box_w.saturating_sub(16),
                                &shown,
                                text_primary,
                                None,
                            );
                            if is_foc {
                                let cx = content_x
                                    + 8
                                    + font::text_width(&shown).min(box_w.saturating_sub(18));
                                fb.fill_rect(cx, sy + 6, 2, 14, Color::rgb(26, 115, 232));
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
                    let bw = (font::text_width(&label) + 24).clamp(76, content_w);
                    let bh = 26usize;
                    if let Some(sy) =
                        content_to_screen(vp_y, cy, tab_scroll, bh, clip_top, clip_bot)
                    {
                        fb.fill_rounded_rect(content_x, sy, bw, bh, 8, bg);
                        fb.draw_str_centered(content_x, sy + 8, bw, &label, color::WHITE, None);
                        self.click_regions.push(ClickRegion {
                            x: content_x,
                            y: sy,
                            w: bw,
                            h: bh,
                            target: ClickTarget::ClickButton(idx),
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

        // Scrollbar thumb when content overflows viewport
        if total_h > vp_h && vp_h > 20 {
            let track_x = vp_x + vp_w.saturating_sub(6);
            let track_h = vp_h.saturating_sub(8);
            let thumb_h = ((vp_h * track_h) / total_h).clamp(18, track_h);
            let max_s = total_h.saturating_sub(vp_h).max(1);
            let cur_s = self.tabs[self.active_tab].scroll_y.min(max_s);
            let thumb_y = vp_y + 4 + ((cur_s * (track_h - thumb_h)) / max_s);
            fb.fill_rounded_rect(track_x, thumb_y, 4, thumb_h, 2, text_muted);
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

fn visible_omnibox_slice(s: &str, cursor: usize, max_w: usize) -> (&str, usize) {
    let clamped_cursor = cursor.min(s.len());
    let prefix = &s[..clamped_cursor];
    let prefix_w = font::text_width(prefix);
    if prefix_w <= max_w.saturating_sub(4) {
        return (s, prefix_w);
    }
    // Shift start forward until cursor sits inside visible width
    let mut start = 0usize;
    let target_w = max_w.saturating_sub(8);
    while start < clamped_cursor && font::text_width(&s[start..clamped_cursor]) > target_w {
        start = next_char_boundary(s, start);
    }
    (&s[start..], font::text_width(&s[start..clamped_cursor]))
}

fn wrap_text(s: &str, max_w: usize) -> Vec<String> {
    if max_w < 16 {
        return alloc::vec![String::from(s)];
    }
    let mut out = Vec::new();
    let mut line = String::new();
    let mut line_w = 0usize;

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
        let cw = font::char_width(ch);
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
                        line_w = font::text_width(&line);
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

fn parse_url(raw_input: &str) -> ParsedUrl {
    let trimmed = raw_input.trim();
    if trimmed.is_empty() {
        return ParsedUrl::Chrome(String::from("newtab"));
    }
    let low = trimmed.to_ascii_lowercase();
    if low.starts_with("chrome://") {
        let rest = trimmed[9..].trim_matches('/').to_ascii_lowercase();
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

fn build_bookmarks_blocks() -> Vec<PageBlock> {
    let mut blocks = alloc::vec![
        PageBlock::Heading(
            1,
            String::from(i18n::tr("WMOS Chrome Bookmarks", "WMOS Chrome 书签目录")),
        ),
        PageBlock::Paragraph(String::from(i18n::tr(
            "Click any bookmark below to open local 4K photos, UTF-8 guides, or HTTP web pages:",
            "点击以下任意书签即可打开本地 4K 相片、中文指南或 HTTP 网页:"
        ))),
    ];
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

fn load_file_url(vfs_path: &str) -> (String, Vec<PageBlock>) {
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
            ),
        };
    }

    let low = norm.to_ascii_lowercase();
    let text = String::from_utf8_lossy(&bytes);
    if low.ends_with(".html") || low.ends_with(".htm") {
        let base = format!("file:///{}", norm);
        let (title_opt, blocks) = parse_html(&text, Some(&base));
        return (title_opt.unwrap_or_else(|| String::from(filename)), blocks);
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
    (String::from(filename), blocks)
}

fn load_http_via_proxy(proxy_ip: [u8; 4], proxy_port: u16, full_url: &str) -> (String, Vec<PageBlock>) {
    match tcp::http_get_body(proxy_ip, proxy_port, full_url) {
        Ok(bytes) => {
            crate::serial_println!("[wmos] chrome fetch ok url={} bytes={}", full_url, bytes.len());
            let (title, blocks, _) = render_http_payload(full_url, full_url, &bytes);
            (title, blocks)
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
        ),
    }
}

fn load_http_url(
    raw_url: &str,
    host: &str,
    port: u16,
    path: &str,
    proxy: Option<([u8; 4], u16)>,
) -> (String, UrlBadge, Vec<PageBlock>, Vec<FormMeta>) {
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
        return (String::from("localhost"), UrlBadge::Local, blocks, Vec::new());
    }

    if let Some((pip, pport)) = proxy {
        let (title, blocks) = load_http_via_proxy(pip, pport, raw_url);
        return (title, UrlBadge::Http, blocks, Vec::new());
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
                );
            }
        }
    };

    match tcp::http_get_body_host(target_ip, port, host, path) {
        Ok(bytes) => {
            crate::serial_println!("[wmos] chrome fetch ok url={} bytes={}", raw_url, bytes.len());
            let (title, blocks, forms) = render_http_payload(raw_url, path, &bytes);
            (title, UrlBadge::Http, blocks, forms)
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
        ),
    }
}

fn truncate_tab_title(title: &str, max_px: usize) -> String {
    if font::text_width(title) <= max_px {
        return String::from(title);
    }
    let ell_w = font::text_width("...");
    if max_px <= ell_w {
        return String::from("...");
    }
    let limit = max_px - ell_w;
    let mut out = String::new();
    let mut used = 0usize;
    for ch in title.chars() {
        let cw = if ch.is_ascii() { 8 } else { 12 };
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
) -> (String, UrlBadge, Vec<PageBlock>, Vec<FormMeta>) {
    match tls::https_get_with_meta(host, port, path) {
        Ok(resp) => {
            crate::serial_println!(
                "[wmos] chrome https ok url={} cipher={} bytes={}",
                resp.final_url,
                resp.tls.cipher.name(),
                resp.body.len()
            );
            crate::auth::record_audit("HTTPS", &resp.final_url);
            let (title, mut page_blocks, forms) =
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
            (title, badge, combined, forms)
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
        ),
    }
}

fn render_http_payload(
    raw_url: &str,
    path: &str,
    bytes: &[u8],
) -> (String, Vec<PageBlock>, Vec<FormMeta>) {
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
            );
        }
    }

    let text = String::from_utf8_lossy(bytes);
    let (title_opt, blocks, forms) = parse_html_full(&text, Some(raw_url));
    (title_opt.unwrap_or_else(|| String::from(filename)), blocks, forms)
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
// WMOS v46.0.0 Web Engine v5: CSS3 Flexbox/Grid Layout, Integer WebGL, Sandbox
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
