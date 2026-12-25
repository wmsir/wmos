//! Apple Messages & QQ-style macOS Sequoia LAN + WAN desktop chat client (`WMOS QQ`).
#![allow(dead_code)]

use alloc::collections::{BTreeMap, BTreeSet};
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use crate::crypto::hmac::{ct_eq, hmac_sha256};
use crate::drivers::keyboard::KeyEvent;
use crate::fs;
use crate::gfx::clipboard;
use crate::gfx::color::{self, Color, ThemePalette};
use crate::gfx::fb::Framebuffer;
use crate::gfx::{i18n, icons, ttf};
use crate::gfx::ui::{BORDER_W, Window};
use crate::net::chat::{
    self, ChatMessage, ChatSnapshot, DEFAULT_WAN_PORT, LAN_UDP_PORT, ROOM_LAN_HALL, ROOM_WAN_WORLD,
    TransportScope, UserStatus, WanState,
};

const RAIL_W: usize = 44;
const LIST_W: usize = 158;
const HEADER_H: usize = 36;
const SEARCH_BAR_H: usize = 30;
const WAN_BAR_H: usize = 30;
const REPLY_BANNER_H: usize = 24;
const COMPOSER_H: usize = 62;
const MAX_INPUT_BYTES: usize = 200;
const MAX_SEARCH_BYTES: usize = 48;
const TAPBACK_TOKENS: [&str; 5] = ["+1", "♥", "HA", "!", "?"];

#[derive(Clone, Copy, PartialEq, Eq)]
enum InputFocus {
    Message,
    WanServer,
    Search,
}

#[derive(Clone, PartialEq, Eq)]
enum ClickTarget {
    CycleStatus,
    NavChat,
    NavLanScan,
    ToggleWanBar,
    FocusSearch,
    ClearSearch,
    TogglePinChannel,
    SelectChannel(String),
    ScanLan,
    ToggleE2ee,
    ToggleWanConnect,
    FocusWanInput,
    FocusMsgInput,
    SendMessage,
    SendNudge,
    InsertChip(&'static str),
    OpenTapback(u64, String, String),
    ToggleReaction(u64, &'static str),
    StartReply(String, String),
    ClearReply,
    SwitchAccount,
}

struct ClickRegion {
    x: usize,
    y: usize,
    w: usize,
    h: usize,
    target: ClickTarget,
}

pub enum ChatAction {
    None,
    Notify(String, String),
}

pub struct ChatApp {
    active_channel: String,
    input: String,
    cursor: usize,
    wan_bar_open: bool,
    wan_input: String,
    wan_cursor: usize,
    search_query: String,
    search_cursor: usize,
    pinned_channels: Vec<String>,
    reactions: BTreeMap<u64, Vec<&'static str>>,
    active_tapback_msg: Option<(u64, String, String)>,
    reply_to: Option<(String, String)>,
    focus: InputFocus,
    scroll_back: usize,
    status_hint: String,
    clicks: Vec<ClickRegion>,
    hover_target: Option<ClickTarget>,
    hover_scrollbar: bool,
    scrollbar_rect: Option<(usize, usize, usize, usize)>,
    accounts: Vec<ChatAuthAccount>,
    active_account_idx: usize,
    outbox: ChatOfflineOutbox,
}

impl ChatApp {
    pub fn new() -> Self {
        let snap = chat::snapshot();
        let primary_uin = if snap.my_uin.is_empty() {
            String::from("10001")
        } else {
            snap.my_uin.clone()
        };
        let primary_nick = if snap.my_nick.is_empty() {
            String::from("WMOS User")
        } else {
            snap.my_nick.clone()
        };
        let acct_primary = ChatAuthAccount::new_authenticated(
            "acct-primary",
            &primary_uin,
            &primary_nick,
            b"WMOS-QQ-SESSION-KEY-v80",
            1,
        );
        let acct_work = ChatAuthAccount::new_authenticated(
            "acct-studio",
            "10088",
            "WMOS Studio",
            b"WMOS-QQ-SESSION-KEY-v80",
            1,
        );
        Self {
            active_channel: String::from(ROOM_LAN_HALL),
            input: String::new(),
            cursor: 0,
            wan_bar_open: false,
            wan_input: format!("10.0.2.2:{}", DEFAULT_WAN_PORT),
            wan_cursor: format!("10.0.2.2:{}", DEFAULT_WAN_PORT).len(),
            search_query: String::new(),
            search_cursor: 0,
            pinned_channels: Vec::new(),
            reactions: BTreeMap::new(),
            active_tapback_msg: None,
            reply_to: None,
            focus: InputFocus::Message,
            scroll_back: 0,
            status_hint: String::new(),
            clicks: Vec::new(),
            hover_target: None,
            hover_scrollbar: false,
            scrollbar_rect: None,
            accounts: alloc::vec![acct_primary, acct_work],
            active_account_idx: 0,
            outbox: ChatOfflineOutbox::load_from_vfs(),
        }
    }

    #[allow(dead_code)]
    pub fn toggle_reaction(&mut self, msg_key: u64, reaction: &'static str) -> bool {
        let entry = self.reactions.entry(msg_key).or_default();
        if let Some(pos) = entry.iter().position(|&r| r == reaction) {
            entry.remove(pos);
            if entry.is_empty() {
                self.reactions.remove(&msg_key);
            }
            false
        } else {
            entry.push(reaction);
            true
        }
    }

    #[allow(dead_code)]
    pub fn reaction_count(&self, msg_key: u64) -> usize {
        self.reactions.get(&msg_key).map_or(0, Vec::len)
    }

    #[allow(dead_code)]
    pub fn toggle_pin_channel(&mut self, channel: &str) -> bool {
        if let Some(pos) = self.pinned_channels.iter().position(|c| c == channel) {
            self.pinned_channels.remove(pos);
            false
        } else {
            self.pinned_channels.push(String::from(channel));
            true
        }
    }

    #[allow(dead_code)]
    pub fn is_channel_pinned(&self, channel: &str) -> bool {
        self.pinned_channels.iter().any(|c| c == channel)
    }

    #[allow(dead_code)]
    pub fn set_search_query(&mut self, q: &str) {
        self.search_query.clear();
        for ch in q.chars() {
            if self.search_query.len() + ch.len_utf8() <= MAX_SEARCH_BYTES {
                self.search_query.push(ch);
            }
        }
        self.search_cursor = self.search_query.len();
    }

    #[allow(dead_code)]
    pub fn matches_search(&self, text: &str) -> bool {
        let q = self.search_query.trim();
        if q.is_empty() {
            return true;
        }
        contains_ascii_ci(text, q)
    }

    pub fn wants_keyboard(&self) -> bool {
        true
    }

    pub fn select_channel(&mut self, channel: &str) {
        self.active_channel = String::from(channel);
        self.scroll_back = 0;
        self.active_tapback_msg = None;
        self.focus = InputFocus::Message;
        chat::clear_unread(channel);
    }

    pub fn sync_wan_input(&mut self) {
        let snap = chat::snapshot();
        if !snap.wan_host.is_empty() {
            self.wan_input = format!("{}:{}", snap.wan_host, snap.wan_port);
            self.wan_cursor = self.wan_input.len();
        }
    }

    pub fn scroll_by(&mut self, delta: i32) -> bool {
        if delta > 0 {
            self.scroll_back = self.scroll_back.saturating_add((delta as usize) * 28).min(2400);
        } else if delta < 0 {
            self.scroll_back = self.scroll_back.saturating_sub((delta.unsigned_abs() as usize) * 28);
        }
        true
    }

    #[allow(dead_code)]
    pub fn update_hover(&mut self, win: &Window, mx: usize, my: usize) -> bool {
        let (ox, oy) = win.client_origin();
        let cw = win.w.saturating_sub(BORDER_W * 2);
        let ch = (win.y + win.h).saturating_sub(oy + BORDER_W);
        if mx < ox || mx >= ox + cw || my < oy || my >= oy + ch {
            return self.clear_hover();
        }
        let next_sb = self.scrollbar_rect.map_or(false, |(sx, sy, sw, sh)| {
            mx >= sx && mx < sx + sw && my >= sy && my < sy + sh
        });
        let next_target = self
            .clicks
            .iter()
            .rev()
            .find(|r| mx >= r.x && mx < r.x + r.w && my >= r.y && my < r.y + r.h)
            .map(|r| r.target.clone());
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
        if let Some(hit) = self
            .clicks
            .iter()
            .rev()
            .find(|r| mx >= r.x && mx < r.x + r.w && my >= r.y && my < r.y + r.h)
        {
            return matches!(
                hit.target,
                ClickTarget::FocusMsgInput | ClickTarget::FocusWanInput | ClickTarget::FocusSearch
            );
        }
        if cw < 320 || ch < 200 {
            return false;
        }
        let max_list = if cw < 460 {
            112usize
        } else if cw < 560 {
            132usize
        } else {
            LIST_W
        };
        let list_w = max_list.min(cw.saturating_sub(RAIL_W + 180));
        let rx = ox + RAIL_W + 1 + list_w + 1;
        let rw = (ox + cw).saturating_sub(rx);
        let composer_y = oy + ch.saturating_sub(COMPOSER_H);
        let inp_y = composer_y + 26;
        let inp_h = 28usize;
        let send_w = 56usize;
        let inp_w = rw.saturating_sub(send_w + 22).max(60);
        let inp_x = rx + 8;
        mx >= inp_x && mx < inp_x + inp_w && my >= inp_y && my < inp_y + inp_h
    }

    fn parse_wan_endpoint(raw: &str) -> (String, u16) {
        let trimmed = raw.trim();
        if let Some((h, p_str)) = trimmed.rsplit_once(':') {
            if let Ok(p) = p_str.parse::<u16>() {
                if p > 0 && !h.is_empty() {
                    return (String::from(h.trim()), p);
                }
            }
        }
        if trimmed.is_empty() {
            (String::from("10.0.2.2"), DEFAULT_WAN_PORT)
        } else {
            (String::from(trimmed), DEFAULT_WAN_PORT)
        }
    }

    fn submit_message(&mut self) -> ChatAction {
        let raw_text = String::from(self.input.trim());
        if raw_text.is_empty() {
            return ChatAction::None;
        }
        self.input.clear();
        self.cursor = 0;
        self.scroll_back = 0;
        self.active_tapback_msg = None;
        let payload = if let Some((from_nick, snippet)) = self.reply_to.take() {
            let short_snip = clip_utf8_chars(&snippet, 42);
            format!(">> @{}: {} // {}", from_nick, short_snip, raw_text)
        } else {
            raw_text
        };
        match chat::send_to_channel(&self.active_channel, &payload) {
            Ok(()) => {
                self.status_hint.clear();
                ChatAction::None
            }
            Err(e) => {
                let acct_id = self.active_account().account_id.clone();
                let qid = self
                    .outbox
                    .enqueue_offline(&acct_id, &self.active_channel, &payload);
                self.status_hint = format!("Queued #{} ({})", qid, e);
                ChatAction::Notify(
                    String::from(i18n::tr("WMOS QQ Offline Queue", "企鹅聊离线队列")),
                    format!("Queued msg #{} for reconnect", qid),
                )
            }
        }
    }

    fn connect_wan_from_input(&mut self) -> ChatAction {
        let (host, port) = Self::parse_wan_endpoint(&self.wan_input);
        match chat::wan_connect(&host, port) {
            Ok((h, _, rtt)) => {
                self.wan_input = format!("{}:{}", h, port);
                self.wan_cursor = self.wan_input.len();
                self.wan_bar_open = false;
                self.focus = InputFocus::Message;
                self.select_channel(ROOM_WAN_WORLD);
                let flushed = self.flush_offline_outbox();
                self.status_hint = if flushed > 0 {
                    format!("WAN {}:{} ({}ms, retried {})", h, port, rtt, flushed)
                } else {
                    format!("WAN {}:{} ({}ms)", h, port, rtt)
                };
                ChatAction::Notify(
                    String::from(i18n::tr("QQ WAN Connected", "广域网已连接")),
                    format!("{}:{} ({}ms)", h, port, rtt),
                )
            }
            Err(e) => {
                self.status_hint = String::from(e);
                ChatAction::Notify(
                    String::from(i18n::tr("WAN Connect Failed", "广域网连接失败")),
                    String::from(e),
                )
            }
        }
    }

    pub fn insert_text(&mut self, text: &str) -> bool {
        if text.is_empty() {
            return false;
        }
        let (buf, cur, max_len) = match self.focus {
            InputFocus::Message => (&mut self.input, &mut self.cursor, MAX_INPUT_BYTES),
            InputFocus::WanServer => (&mut self.wan_input, &mut self.wan_cursor, 64usize),
            InputFocus::Search => (&mut self.search_query, &mut self.search_cursor, MAX_SEARCH_BYTES),
        };
        let mut inserted = false;
        for ch in text.chars() {
            if ch == '\r' || ch == '\n' {
                continue;
            }
            let clen = ch.len_utf8();
            if buf.len() + clen <= max_len {
                let pos = (*cur).min(buf.len());
                buf.insert(pos, ch);
                *cur = pos + clen;
                inserted = true;
            }
        }
        inserted
    }

    pub fn handle_key(&mut self, ev: KeyEvent) -> (bool, ChatAction) {
        let (buf, cur, max_len) = match self.focus {
            InputFocus::Message => (&mut self.input, &mut self.cursor, MAX_INPUT_BYTES),
            InputFocus::WanServer => (&mut self.wan_input, &mut self.wan_cursor, 64usize),
            InputFocus::Search => (&mut self.search_query, &mut self.search_cursor, MAX_SEARCH_BYTES),
        };

        match ev {
            KeyEvent::Enter => {
                let act = match self.focus {
                    InputFocus::Message => self.submit_message(),
                    InputFocus::WanServer => self.connect_wan_from_input(),
                    InputFocus::Search => {
                        self.focus = InputFocus::Message;
                        ChatAction::None
                    }
                };
                return (true, act);
            }
            KeyEvent::Escape => {
                if self.active_tapback_msg.is_some() {
                    self.active_tapback_msg = None;
                    return (true, ChatAction::None);
                }
                if self.focus == InputFocus::Search {
                    self.search_query.clear();
                    self.search_cursor = 0;
                    self.focus = InputFocus::Message;
                    return (true, ChatAction::None);
                }
                if self.focus == InputFocus::WanServer {
                    self.focus = InputFocus::Message;
                    self.wan_bar_open = false;
                    return (true, ChatAction::None);
                }
                if self.reply_to.is_some() {
                    self.reply_to = None;
                    return (true, ChatAction::None);
                }
                return (false, ChatAction::None);
            }
            KeyEvent::Ctrl(b'c') => {
                clipboard::set(buf.as_str());
                return (false, ChatAction::None);
            }
            KeyEvent::Ctrl(b'v') => {
                let clip = clipboard::get();
                if clip.is_empty() {
                    return (false, ChatAction::None);
                }
                return (self.insert_text(&clip), ChatAction::None);
            }
            KeyEvent::Char(b) if (0x20..=0x7E).contains(&b) => {
                if buf.len() < max_len {
                    let pos = (*cur).min(buf.len());
                    buf.insert(pos, b as char);
                    *cur = pos + 1;
                }
                return (true, ChatAction::None);
            }
            KeyEvent::Backspace => {
                if *cur > 0 && *cur <= buf.len() {
                    let prev = prev_char_boundary(buf, *cur);
                    buf.drain(prev..*cur);
                    *cur = prev;
                    return (true, ChatAction::None);
                }
                return (true, ChatAction::None);
            }
            KeyEvent::Delete => {
                if *cur < buf.len() {
                    let next = next_char_boundary(buf, *cur);
                    buf.drain(*cur..next);
                    return (true, ChatAction::None);
                }
                return (true, ChatAction::None);
            }
            KeyEvent::Left => {
                if *cur > 0 {
                    *cur = prev_char_boundary(buf, *cur);
                }
                return (true, ChatAction::None);
            }
            KeyEvent::Right => {
                if *cur < buf.len() {
                    *cur = next_char_boundary(buf, *cur);
                }
                return (true, ChatAction::None);
            }
            KeyEvent::Home => {
                *cur = 0;
                return (true, ChatAction::None);
            }
            KeyEvent::End => {
                *cur = buf.len();
                return (true, ChatAction::None);
            }
            KeyEvent::Up => {
                self.scroll_back = self.scroll_back.saturating_add(36).min(2400);
                return (true, ChatAction::None);
            }
            KeyEvent::Down => {
                self.scroll_back = self.scroll_back.saturating_sub(36);
                return (true, ChatAction::None);
            }
            KeyEvent::PageUp => {
                self.scroll_back = self.scroll_back.saturating_add(160).min(2400);
                return (true, ChatAction::None);
            }
            KeyEvent::PageDown => {
                self.scroll_back = self.scroll_back.saturating_sub(160);
                return (true, ChatAction::None);
            }
            _ => {}
        }
        (false, ChatAction::None)
    }

    pub fn handle_mouse(
        &mut self,
        _win: &Window,
        mx: usize,
        my: usize,
        left_just: bool,
    ) -> (bool, ChatAction) {
        if !left_just {
            return (false, ChatAction::None);
        }
        let hit = self
            .clicks
            .iter()
            .rev()
            .find(|r| mx >= r.x && mx < r.x + r.w && my >= r.y && my < r.y + r.h)
            .map(|r| r.target.clone());

        let Some(target) = hit else {
            if self.active_tapback_msg.is_some() {
                self.active_tapback_msg = None;
                return (true, ChatAction::None);
            }
            return (false, ChatAction::None);
        };

        if !matches!(
            target,
            ClickTarget::OpenTapback(_, _, _)
                | ClickTarget::ToggleReaction(_, _)
                | ClickTarget::StartReply(_, _)
        ) {
            self.active_tapback_msg = None;
        }

        match target {
            ClickTarget::CycleStatus => {
                let st = chat::cycle_status();
                self.status_hint = format!("Status: {}", st.label(i18n::is_zh()));
                (true, ChatAction::None)
            }
            ClickTarget::NavChat => {
                self.wan_bar_open = false;
                self.focus = InputFocus::Message;
                (true, ChatAction::None)
            }
            ClickTarget::NavLanScan => {
                self.select_channel(ROOM_LAN_HALL);
                let _ = chat::lan_scan();
                self.status_hint = String::from(i18n::tr("LAN scan sent (:19999)", "已广播局域网探测"));
                (true, ChatAction::None)
            }
            ClickTarget::ToggleWanBar => {
                self.wan_bar_open = !self.wan_bar_open;
                if self.wan_bar_open {
                    self.sync_wan_input();
                    self.focus = InputFocus::WanServer;
                } else {
                    self.focus = InputFocus::Message;
                }
                (true, ChatAction::None)
            }
            ClickTarget::FocusSearch => {
                self.focus = InputFocus::Search;
                self.search_cursor = self.search_query.len();
                (true, ChatAction::None)
            }
            ClickTarget::ClearSearch => {
                self.search_query.clear();
                self.search_cursor = 0;
                self.focus = InputFocus::Message;
                (true, ChatAction::None)
            }
            ClickTarget::TogglePinChannel => {
                let ch = self.active_channel.clone();
                let pinned = self.toggle_pin_channel(&ch);
                self.status_hint = String::from(if pinned {
                    i18n::tr("Conversation pinned", "会话已置顶")
                } else {
                    i18n::tr("Conversation unpinned", "已取消置顶")
                });
                (true, ChatAction::None)
            }
            ClickTarget::SelectChannel(ch) => {
                self.select_channel(&ch);
                (true, ChatAction::None)
            }
            ClickTarget::ScanLan => {
                match chat::lan_scan() {
                    Ok(()) => {
                        self.status_hint = String::from(i18n::tr("LAN beacon broadcast OK", "局域网扫描已发送"));
                    }
                    Err(e) => {
                        self.status_hint = String::from(e);
                    }
                }
                (true, ChatAction::None)
            }
            ClickTarget::ToggleE2ee => {
                let next = !chat::is_e2ee_enabled();
                chat::set_e2ee(next);
                self.status_hint = String::from(if next {
                    i18n::tr("E2EE ON (X25519+ChaCha20)", "端到端加密已开启")
                } else {
                    i18n::tr("E2EE OFF (Plaintext)", "端到端加密已关闭")
                });
                (true, ChatAction::None)
            }
            ClickTarget::ToggleWanConnect => {
                let snap = chat::snapshot();
                if snap.wan_state == WanState::Connected {
                    chat::wan_disconnect();
                    self.status_hint = String::from(i18n::tr("WAN disconnected", "广域网已断开"));
                    (true, ChatAction::None)
                } else {
                    if !self.wan_bar_open {
                        self.sync_wan_input();
                    }
                    let act = self.connect_wan_from_input();
                    (true, act)
                }
            }
            ClickTarget::FocusWanInput => {
                self.focus = InputFocus::WanServer;
                self.wan_cursor = self.wan_input.len();
                (true, ChatAction::None)
            }
            ClickTarget::FocusMsgInput => {
                self.focus = InputFocus::Message;
                self.cursor = self.input.len();
                (true, ChatAction::None)
            }
            ClickTarget::SendMessage => {
                let act = self.submit_message();
                (true, act)
            }
            ClickTarget::SendNudge => {
                match chat::send_nudge(&self.active_channel) {
                    Ok(()) => {
                        self.status_hint = String::from(i18n::tr("Sent QQ nudge!", "已发送窗口震动"));
                        (true, ChatAction::None)
                    }
                    Err(e) => {
                        self.status_hint = String::from(e);
                        (
                            true,
                            ChatAction::Notify(String::from("WMOS QQ"), String::from(e)),
                        )
                    }
                }
            }
            ClickTarget::InsertChip(chip) => {
                self.focus = InputFocus::Message;
                if self.input.len() + chip.len() <= MAX_INPUT_BYTES {
                    let pos = self.cursor.min(self.input.len());
                    self.input.insert_str(pos, chip);
                    self.cursor = pos + chip.len();
                }
                (true, ChatAction::None)
            }
            ClickTarget::OpenTapback(key, nick, snip) => {
                if self.active_tapback_msg.as_ref().map_or(false, |t| t.0 == key) {
                    self.active_tapback_msg = None;
                } else {
                    self.active_tapback_msg = Some((key, nick, snip));
                }
                (true, ChatAction::None)
            }
            ClickTarget::ToggleReaction(key, tok) => {
                let _ = self.toggle_reaction(key, tok);
                self.active_tapback_msg = None;
                (true, ChatAction::None)
            }
            ClickTarget::StartReply(nick, snip) => {
                self.reply_to = Some((nick, snip));
                self.active_tapback_msg = None;
                self.focus = InputFocus::Message;
                (true, ChatAction::None)
            }
            ClickTarget::ClearReply => {
                self.reply_to = None;
                (true, ChatAction::None)
            }
            ClickTarget::SwitchAccount => {
                let next_lbl = self.cycle_account();
                let pending = self
                    .outbox
                    .pending_count_for_account(&self.active_account().account_id);
                self.status_hint = if pending > 0 {
                    format!("Acct: {} ({} queued)", next_lbl, pending)
                } else {
                    format!("Acct: {}", next_lbl)
                };
                (true, ChatAction::None)
            }
        }
    }

    pub fn render(&mut self, fb: &mut Framebuffer, win: &Window, pal: ThemePalette) {
        self.clicks.clear();
        self.scrollbar_rect = None;
        chat::clear_unread(&self.active_channel);

        let (ox, oy) = win.client_origin();
        let cw = win.w.saturating_sub(BORDER_W * 2);
        let ch = (win.y + win.h).saturating_sub(oy + BORDER_W);
        if cw < 320 || ch < 200 {
            fb.fill_rect(ox, oy, cw, ch, pal.win_bg);
            return;
        }

        let snap = chat::snapshot();
        let zh = i18n::is_zh();
        let is_light = pal.win_bg.r > 180;

        let rail_bg = if is_light {
            Color::rgb(232, 236, 244)
        } else {
            Color::rgb(22, 24, 31)
        };
        let list_bg = if is_light {
            Color::rgb(242, 245, 250)
        } else {
            Color::rgb(28, 30, 38)
        };
        let chat_bg = pal.win_bg;
        let sep_col = pal.win_border;
        let accent = pal.accent;
        let lan_green = Color::rgb(48, 209, 88);
        let hover_neutral = if is_light {
            Color::rgb(220, 226, 238)
        } else {
            Color::rgb(52, 56, 68)
        };

        // 1. Left Avatar & Mode Rail (AA vector glyphs + non-overlapping layout)
        fb.fill_rect(ox, oy, RAIL_W, ch, rail_bg);
        fb.fill_rect(ox + RAIL_W, oy, 1, ch, sep_col);

        let av_x = ox + 7;
        let av_y = oy + 10;
        icons::draw_icon_qq(fb, av_x, av_y, 30);
        if self.hover_target == Some(ClickTarget::CycleStatus) {
            fb.draw_ring_aa((av_x + 15) as isize * 2, (av_y + 15) as isize * 2, 33, 30, accent, 200);
        }
        let st_col = status_color(snap.my_status);
        fb.draw_circle_aa((av_x + 27) as isize * 2, (av_y + 27) as isize * 2, 7, rail_bg);
        fb.draw_circle_aa((av_x + 27) as isize * 2, (av_y + 27) as isize * 2, 5, st_col);
        self.clicks.push(ClickRegion {
            x: av_x,
            y: av_y,
            w: 32,
            h: 32,
            target: ClickTarget::CycleStatus,
        });

        let compact_rail = ch < 252;
        let nav_h = if compact_rail { 26usize } else { 34usize };
        let nav_step = if compact_rail { 32usize } else { 40usize };
        let nav_top = oy + 52;
        let nav_items: [(u8, &str, bool, ClickTarget); 3] = [
            (
                0,
                i18n::tr("Msg", "聊"),
                !self.wan_bar_open && self.active_channel != ROOM_LAN_HALL,
                ClickTarget::NavChat,
            ),
            (
                1,
                i18n::tr("LAN", "局"),
                !self.wan_bar_open && self.active_channel == ROOM_LAN_HALL,
                ClickTarget::NavLanScan,
            ),
            (
                2,
                i18n::tr("WAN", "网"),
                self.wan_bar_open,
                ClickTarget::ToggleWanBar,
            ),
        ];
        for (i, (kind, lbl, active, target)) in nav_items.into_iter().enumerate() {
            let ny = nav_top + i * nav_step;
            let nx = ox + 5;
            let nw = RAIL_W - 10;
            let hov = self.hover_target == Some(target.clone());
            let bg = if active {
                if hov { accent.lighten(18) } else { accent }
            } else if hov {
                hover_neutral
            } else {
                pal.surface_alt
            };
            fb.fill_rounded_rect(nx, ny, nw, nav_h, 8, bg);
            if !active && is_light {
                fb.draw_rounded_rect_outline_alpha(nx, ny, nw, nav_h, 8, sep_col, 140);
            }
            let fg = if active { color::WHITE } else { pal.text_primary };
            let icx = (nx + nw / 2) as i64;
            let icy = if compact_rail {
                (ny + nav_h / 2) as i64
            } else {
                (ny + 11) as i64
            };
            match kind {
                0 => draw_rail_icon_msg(fb, icx, icy, fg),
                1 => draw_rail_icon_lan(fb, icx, icy, fg),
                _ => draw_rail_icon_wan(fb, icx, icy, fg),
            }
            if !compact_rail {
                draw_ttf_centered(fb, nx, ny + 19, nw, 13, lbl, 10, fg);
            }
            self.clicks.push(ClickRegion {
                x: nx,
                y: ny,
                w: nw,
                h: nav_h,
                target,
            });
        }

        // Bottom online status label on rail (skip only if window is extremely short to prevent overlap)
        let nav_bottom = nav_top + 2 * nav_step + nav_h;
        let st_lbl_y = oy + ch.saturating_sub(20);
        if st_lbl_y >= nav_bottom + 6 {
            draw_ttf_centered(fb, ox + 2, st_lbl_y, RAIL_W - 4, 16, snap.my_status.label(zh), 10, st_col);
        }

        // 2. Middle Contact & Group List Pane (responsive compact width on narrow phone/split panes)
        let list_x = ox + RAIL_W + 1;
        let max_list = if cw < 460 {
            116usize
        } else if cw < 560 {
            136usize
        } else {
            LIST_W
        };
        let list_w = max_list.min(cw.saturating_sub(RAIL_W + 180));
        fb.fill_rect(list_x, oy, list_w, ch, list_bg);
        fb.fill_rect(list_x + list_w, oy, 1, ch, sep_col);

        // User Profile Header (TrueType) + Multi-Account Switcher Hit Region
        fb.fill_rect(list_x, oy, list_w, HEADER_H, list_bg);
        fb.draw_hline(list_x, oy + HEADER_H - 1, list_w, sep_col);
        let active_acct = self.active_account();
        let shown_nick = if self.active_account_idx == 0 {
            snap.my_nick.as_str()
        } else {
            active_acct.display_name.as_str()
        };
        let shown_uin = if self.active_account_idx == 0 {
            snap.my_uin.as_str()
        } else {
            active_acct.uin.as_str()
        };
        ttf::draw_str(
            fb,
            list_x + 8,
            oy + 4,
            shown_nick,
            13,
            pal.text_primary,
            list_w.saturating_sub(14),
        );
        let q_cnt = self.outbox.pending_count_for_account(&active_acct.account_id);
        let uin_line = if q_cnt > 0 {
            format!("QQ {} [Q:{}]", shown_uin, q_cnt)
        } else {
            format!("QQ {}", shown_uin)
        };
        ttf::draw_str(
            fb,
            list_x + 8,
            oy + 20,
            &uin_line,
            11,
            pal.text_muted,
            list_w.saturating_sub(14),
        );
        self.clicks.push(ClickRegion {
            x: list_x + 4,
            y: oy + 2,
            w: list_w.saturating_sub(8),
            h: HEADER_H.saturating_sub(4),
            target: ClickTarget::SwitchAccount,
        });

        // Apple Search Pill at top of middle sidebar (filters conversations & highlights feed)
        let mut cy = oy + HEADER_H + 5;
        {
            let sx = list_x + 6;
            let sw = list_w.saturating_sub(12);
            let sh = 22usize;
            let sbg = if is_light { color::WHITE } else { Color::rgb(20, 22, 28) };
            let sbdr = if self.focus == InputFocus::Search { accent } else { sep_col };
            fb.fill_rounded_rect(sx, cy, sw, sh, 11, sbg);
            fb.draw_rounded_rect_outline(sx, cy, sw, sh, 11, sbdr);
            // Crisp AA magnifying glass glyph
            let gx = (sx + 10) as isize;
            let gy = (cy + 10) as isize;
            fb.draw_ring_aa(gx * 2, gy * 2, 9, 6, pal.text_muted, 225);
            fb.draw_line_aa(gx as i64 + 3, gy as i64 + 3, gx as i64 + 6, gy as i64 + 6, 10, pal.text_muted, 225);

            let has_clr = !self.search_query.is_empty() && sw >= 48;
            let clr_res = if has_clr { 18usize } else { 0usize };
            let txt_x = sx + 20;
            let txt_w = sw.saturating_sub(24 + clr_res);
            if self.search_query.is_empty() {
                draw_ttf_vcenter(
                    fb,
                    txt_x,
                    cy,
                    sh,
                    txt_w,
                    i18n::tr("Search", "搜索"),
                    11,
                    pal.text_muted,
                );
                if self.focus == InputFocus::Search {
                    fb.fill_rect(txt_x, cy + 5, 2, 12, accent);
                }
            } else {
                let (vis, _, cpx) = visible_composer_slice(&self.search_query, self.search_cursor, txt_w, 11);
                draw_ttf_vcenter(fb, txt_x, cy, sh, txt_w, vis, 11, pal.text_primary);
                if self.focus == InputFocus::Search {
                    let cx = txt_x + cpx.min(txt_w.saturating_sub(2));
                    fb.fill_rect(cx, cy + 5, 2, 12, accent);
                }
            }
            self.clicks.push(ClickRegion {
                x: sx,
                y: cy,
                w: sw.saturating_sub(clr_res),
                h: sh,
                target: ClickTarget::FocusSearch,
            });
            if has_clr {
                let cx = sx + sw.saturating_sub(17);
                let cy_mid = cy + sh / 2;
                let clr_hov = self.hover_target == Some(ClickTarget::ClearSearch);
                fb.draw_circle_aa_alpha(
                    (cx + 6) as isize * 2,
                    cy_mid as isize * 2,
                    12,
                    if clr_hov { accent } else { pal.text_muted },
                    if clr_hov { 200 } else { 72 },
                );
                let xf = if clr_hov { color::WHITE } else { pal.text_primary };
                fb.draw_line_aa((cx + 4) as i64, (cy_mid - 2) as i64, (cx + 8) as i64, (cy_mid + 2) as i64, 10, xf, 235);
                fb.draw_line_aa((cx + 8) as i64, (cy_mid - 2) as i64, (cx + 4) as i64, (cy_mid + 2) as i64, 10, xf, 235);
                self.clicks.push(ClickRegion {
                    x: cx,
                    y: cy,
                    w: 17,
                    h: sh,
                    target: ClickTarget::ClearSearch,
                });
            }
            cy += SEARCH_BAR_H - 2;
        }

        // Collect all rooms + buddies and split cleanly into PINNED section + unpinned sections
        let wan_badge_col = if snap.wan_state == WanState::Connected {
            accent
        } else {
            pal.text_muted
        };
        struct SidebarItem {
            ch_id: String,
            title: String,
            badge: &'static str,
            badge_col: Color,
            is_buddy: bool,
        }
        let mut all_items: Vec<SidebarItem> = Vec::with_capacity(2 + snap.peers.len());
        all_items.push(SidebarItem {
            ch_id: String::from(ROOM_LAN_HALL),
            title: String::from(i18n::tr("LAN Hall", "局域网大厅")),
            badge: "LAN",
            badge_col: lan_green,
            is_buddy: false,
        });
        all_items.push(SidebarItem {
            ch_id: String::from(ROOM_WAN_WORLD),
            title: String::from(i18n::tr("WAN Plaza", "广域网广场")),
            badge: "WAN",
            badge_col: wan_badge_col,
            is_buddy: false,
        });
        for peer in &snap.peers {
            let (tag, col) = match peer.scope {
                TransportScope::Lan => ("LAN", lan_green),
                _ => ("WAN", accent),
            };
            all_items.push(SidebarItem {
                ch_id: peer.uin.clone(),
                title: peer.nick.clone(),
                badge: tag,
                badge_col: col,
                is_buddy: true,
            });
        }

        let pinned_list: Vec<&SidebarItem> = all_items
            .iter()
            .filter(|it| {
                self.is_channel_pinned(&it.ch_id)
                    && (self.matches_search(&it.title) || self.matches_search(&it.ch_id))
            })
            .collect();
        if !pinned_list.is_empty() && cy + 16 < oy + ch {
            ttf::draw_str(
                fb,
                list_x + 8,
                cy + 1,
                i18n::tr("PINNED", "置顶会话"),
                10,
                accent,
                list_w.saturating_sub(14),
            );
            cy += 15;
            for it in pinned_list {
                if cy + 38 > oy + ch.saturating_sub(4) {
                    break;
                }
                cy = self.draw_channel_row(
                    fb,
                    list_x + 5,
                    cy,
                    list_w.saturating_sub(10),
                    &it.ch_id,
                    &it.title,
                    it.badge,
                    it.badge_col,
                    true,
                    &snap,
                    pal,
                    is_light,
                );
            }
        }

        // Unpinned Rooms
        let unpinned_rooms: Vec<&SidebarItem> = all_items
            .iter()
            .filter(|it| {
                !it.is_buddy
                    && !self.is_channel_pinned(&it.ch_id)
                    && (self.matches_search(&it.title) || self.matches_search(&it.ch_id))
            })
            .collect();
        for it in unpinned_rooms {
            if cy + 38 > oy + ch.saturating_sub(4) {
                break;
            }
            cy = self.draw_channel_row(
                fb,
                list_x + 5,
                cy,
                list_w.saturating_sub(10),
                &it.ch_id,
                &it.title,
                it.badge,
                it.badge_col,
                false,
                &snap,
                pal,
                is_light,
            );
        }

        // Unpinned Online Buddies
        let unpinned_buddies: Vec<&SidebarItem> = all_items
            .iter()
            .filter(|it| {
                it.is_buddy
                    && !self.is_channel_pinned(&it.ch_id)
                    && (self.matches_search(&it.title) || self.matches_search(&it.ch_id))
            })
            .collect();
        if cy + 16 < oy + ch {
            let hdr = if zh {
                format!("在线好友 ({})", unpinned_buddies.len())
            } else {
                format!("Buddies ({})", unpinned_buddies.len())
            };
            ttf::draw_str(
                fb,
                list_x + 8,
                cy + 2,
                &hdr,
                11,
                pal.text_muted,
                list_w.saturating_sub(14),
            );
            cy += 18;
        }
        for it in unpinned_buddies {
            if cy + 38 > oy + ch.saturating_sub(4) {
                break;
            }
            cy = self.draw_channel_row(
                fb,
                list_x + 5,
                cy,
                list_w.saturating_sub(10),
                &it.ch_id,
                &it.title,
                it.badge,
                it.badge_col,
                false,
                &snap,
                pal,
                is_light,
            );
        }

        // 3. Right Conversation Area
        let rx = list_x + list_w + 1;
        let rw = (ox + cw).saturating_sub(rx);
        fb.fill_rect(rx, oy, rw, ch, chat_bg);

        // Conversation Header Bar
        fb.fill_rect(rx, oy, rw, HEADER_H, list_bg);
        fb.draw_hline(rx, oy + HEADER_H - 1, rw, sep_col);

        let (ch_title, ch_sub, sub_col) = self.active_channel_meta(&snap, zh, lan_green, accent, pal);

        // Right-aligned action buttons in Header (Pin | E2EE | Scan | WAN)
        let wan_btn_lbl = if snap.wan_state == WanState::Connected {
            i18n::tr("Disc", "断开")
        } else {
            i18n::tr("WAN", "连广域网")
        };
        let wan_btn_w = (ttf::text_width_px(wan_btn_lbl, 11) + 14).max(42);
        let scan_btn_lbl = i18n::tr("Scan", "扫局域网");
        let scan_btn_w = (ttf::text_width_px(scan_btn_lbl, 11) + 14).max(42);
        let e2ee_btn_lbl = if snap.e2ee_enabled { "E2EE" } else { "Plain" };
        let e2ee_lock_pad = if snap.e2ee_enabled { 9usize } else { 0usize };
        let e2ee_btn_w = (ttf::text_width_px(e2ee_btn_lbl, 11) + 12 + e2ee_lock_pad).max(44);
        let is_active_pinned = self.is_channel_pinned(&self.active_channel);
        let pin_btn_lbl = i18n::tr("Pin", "置顶");
        let pin_btn_w = (ttf::text_width_px(pin_btn_lbl, 11) + 12).max(34);

        let wan_btn_x = rx + rw.saturating_sub(wan_btn_w + 8);
        let scan_btn_x = wan_btn_x.saturating_sub(scan_btn_w + 5);
        let e2ee_btn_x = scan_btn_x.saturating_sub(e2ee_btn_w + 5);
        let pin_btn_x = e2ee_btn_x.saturating_sub(pin_btn_w + 5);
        let btn_y = oy + 7;
        let btn_h = 22usize;

        let title_max_w = pin_btn_x.saturating_sub(rx + 12);
        ttf::draw_str(fb, rx + 10, oy + 4, &ch_title, 13, pal.text_primary, title_max_w);
        ttf::draw_str(fb, rx + 10, oy + 20, &ch_sub, 11, sub_col, title_max_w);

        // Pin Conversation Toggle Pill
        if pin_btn_x >= rx + 64 {
            let pin_hov = self.hover_target == Some(ClickTarget::TogglePinChannel);
            let pin_bg = if is_active_pinned {
                if pin_hov { accent.lighten(18) } else { accent }
            } else if pin_hov {
                hover_neutral
            } else {
                pal.surface_alt
            };
            let pin_fg = if is_active_pinned { color::WHITE } else { pal.text_primary };
            fb.fill_rounded_rect(pin_btn_x, btn_y, pin_btn_w, btn_h, 7, pin_bg);
            if !is_active_pinned {
                fb.draw_rounded_rect_outline(pin_btn_x, btn_y, pin_btn_w, btn_h, 7, sep_col);
            }
            draw_ttf_centered(fb, pin_btn_x, btn_y, pin_btn_w, btn_h, pin_btn_lbl, 11, pin_fg);
            self.clicks.push(ClickRegion {
                x: pin_btn_x,
                y: btn_y,
                w: pin_btn_w,
                h: btn_h,
                target: ClickTarget::TogglePinChannel,
            });
        }

        // E2EE Toggle Pill with mini vector lock icon
        let e2ee_hov = self.hover_target == Some(ClickTarget::ToggleE2ee);
        let e2ee_bg = if snap.e2ee_enabled {
            let base = Color::rgb(16, 138, 86);
            if e2ee_hov { base.lighten(20) } else { base }
        } else if e2ee_hov {
            hover_neutral
        } else {
            pal.surface_alt
        };
        let e2ee_fg = if snap.e2ee_enabled { color::WHITE } else { pal.text_muted };
        fb.fill_rounded_rect(e2ee_btn_x, btn_y, e2ee_btn_w, btn_h, 7, e2ee_bg);
        if !snap.e2ee_enabled {
            fb.draw_rounded_rect_outline(e2ee_btn_x, btn_y, e2ee_btn_w, btn_h, 7, sep_col);
        }
        if snap.e2ee_enabled {
            draw_mini_lock(fb, e2ee_btn_x + 6, btn_y + 7, color::WHITE);
            draw_ttf_vcenter(
                fb,
                e2ee_btn_x + 15,
                btn_y,
                btn_h,
                e2ee_btn_w.saturating_sub(18),
                e2ee_btn_lbl,
                11,
                e2ee_fg,
            );
        } else {
            draw_ttf_centered(fb, e2ee_btn_x, btn_y, e2ee_btn_w, btn_h, e2ee_btn_lbl, 11, e2ee_fg);
        }
        self.clicks.push(ClickRegion {
            x: e2ee_btn_x,
            y: btn_y,
            w: e2ee_btn_w,
            h: btn_h,
            target: ClickTarget::ToggleE2ee,
        });

        // Scan LAN button
        let scan_hov = self.hover_target == Some(ClickTarget::ScanLan);
        fb.fill_rounded_rect(
            scan_btn_x,
            btn_y,
            scan_btn_w,
            btn_h,
            7,
            if scan_hov { hover_neutral } else { pal.surface_alt },
        );
        fb.draw_rounded_rect_outline(scan_btn_x, btn_y, scan_btn_w, btn_h, 7, sep_col);
        draw_ttf_centered(fb, scan_btn_x, btn_y, scan_btn_w, btn_h, scan_btn_lbl, 11, pal.text_primary);
        self.clicks.push(ClickRegion {
            x: scan_btn_x,
            y: btn_y,
            w: scan_btn_w,
            h: btn_h,
            target: ClickTarget::ScanLan,
        });

        // Connect / Disconnect WAN button
        let wan_hov = self.hover_target == Some(ClickTarget::ToggleWanConnect);
        let wan_base = if snap.wan_state == WanState::Connected {
            Color::rgb(215, 58, 73)
        } else {
            accent
        };
        let wan_bg = if wan_hov { wan_base.lighten(20) } else { wan_base };
        fb.fill_rounded_rect(wan_btn_x, btn_y, wan_btn_w, btn_h, 7, wan_bg);
        draw_ttf_centered(fb, wan_btn_x, btn_y, wan_btn_w, btn_h, wan_btn_lbl, 11, color::WHITE);
        self.clicks.push(ClickRegion {
            x: wan_btn_x,
            y: btn_y,
            w: wan_btn_w,
            h: btn_h,
            target: ClickTarget::ToggleWanConnect,
        });

        // Optional WAN Server Address Bar
        let mut feed_y = oy + HEADER_H;
        if self.wan_bar_open {
            fb.fill_rect(rx, feed_y, rw, WAN_BAR_H, pal.surface_alt);
            fb.draw_hline(rx, feed_y + WAN_BAR_H - 1, rw, sep_col);
            let lbl = i18n::tr("WAN:", "服务器:");
            let lbl_w = ttf::text_width_px(lbl, 11);
            draw_ttf_vcenter(fb, rx + 8, feed_y, WAN_BAR_H, lbl_w + 4, lbl, 11, pal.text_muted);

            let box_x = rx + 12 + lbl_w;
            let go_w = 50usize;
            let box_w = rw.saturating_sub(lbl_w + go_w + 26).max(60);
            let box_y = feed_y + 4;
            let box_h = 22usize;
            let box_bg = if is_light { color::WHITE } else { Color::rgb(20, 22, 28) };
            let box_bdr = if self.focus == InputFocus::WanServer { accent } else { sep_col };
            fb.fill_rounded_rect(box_x, box_y, box_w, box_h, 6, box_bg);
            fb.draw_rounded_rect_outline(box_x, box_y, box_w, box_h, 6, box_bdr);
            let (wan_vis, _, wan_caret_px) =
                visible_composer_slice(&self.wan_input, self.wan_cursor, box_w.saturating_sub(14), 12);
            draw_ttf_vcenter(
                fb,
                box_x + 6,
                box_y,
                box_h,
                box_w.saturating_sub(12),
                wan_vis,
                12,
                pal.text_primary,
            );
            if self.focus == InputFocus::WanServer {
                let cx = box_x + 6 + wan_caret_px;
                if cx + 2 < box_x + box_w - 4 {
                    fb.fill_rect(cx, box_y + 4, 2, 14, accent);
                }
            }
            self.clicks.push(ClickRegion {
                x: box_x,
                y: box_y,
                w: box_w,
                h: box_h,
                target: ClickTarget::FocusWanInput,
            });

            let go_x = box_x + box_w + 6;
            fb.fill_rounded_rect(go_x, box_y, go_w, box_h, 6, accent);
            draw_ttf_centered(fb, go_x, box_y, go_w, box_h, i18n::tr("Join", "连接"), 11, color::WHITE);
            self.clicks.push(ClickRegion {
                x: go_x,
                y: box_y,
                w: go_w,
                h: box_h,
                target: ClickTarget::ToggleWanConnect,
            });
            feed_y += WAN_BAR_H;
        }

        // Scrollable Message Bubble Feed + Optional Dismissible Quote-Reply Banner above Composer
        let composer_y = oy + ch.saturating_sub(COMPOSER_H);
        let reply_h = if self.reply_to.is_some() { REPLY_BANNER_H } else { 0 };
        let feed_h = composer_y.saturating_sub(feed_y + reply_h);
        self.render_message_feed(fb, rx, feed_y, rw, feed_h, &snap, pal, is_light, accent, lan_green);

        if let Some((ref r_nick, ref r_snip)) = self.reply_to {
            let ry = composer_y.saturating_sub(REPLY_BANNER_H);
            let rbg = if is_light {
                Color::rgb(236, 241, 250)
            } else {
                Color::rgb(34, 38, 48)
            };
            fb.fill_rect(rx, ry, rw, REPLY_BANNER_H, rbg);
            fb.draw_hline(rx, ry, rw, sep_col);
            fb.fill_rect(rx + 8, ry + 4, 3, REPLY_BANNER_H - 8, accent);
            let banner_lbl = format!(
                "{} {}: {}",
                i18n::tr("Replying to", "回复"),
                r_nick,
                r_snip
            );
            draw_ttf_vcenter(
                fb,
                rx + 16,
                ry,
                REPLY_BANNER_H,
                rw.saturating_sub(42),
                &banner_lbl,
                11,
                pal.text_primary,
            );
            let cx = rx + rw.saturating_sub(22);
            let cy_mid = ry + REPLY_BANNER_H / 2;
            let clr_hov = self.hover_target == Some(ClickTarget::ClearReply);
            fb.draw_circle_aa_alpha(
                (cx + 8) as isize * 2,
                cy_mid as isize * 2,
                14,
                if clr_hov { accent } else { pal.text_muted },
                if clr_hov { 200 } else { 64 },
            );
            let xf = if clr_hov { color::WHITE } else { pal.text_primary };
            fb.draw_line_aa((cx + 5) as i64, (cy_mid - 3) as i64, (cx + 11) as i64, (cy_mid + 3) as i64, 10, xf, 235);
            fb.draw_line_aa((cx + 11) as i64, (cy_mid - 3) as i64, (cx + 5) as i64, (cy_mid + 3) as i64, 10, xf, 235);
            self.clicks.push(ClickRegion {
                x: cx,
                y: ry + 2,
                w: 18,
                h: REPLY_BANNER_H - 4,
                target: ClickTarget::ClearReply,
            });
        }

        // Bottom Composer Area
        fb.fill_rect(rx, composer_y, rw, COMPOSER_H, list_bg);
        fb.draw_hline(rx, composer_y, rw, sep_col);

        // Quick Sticker / Nudge Toolbar
        let chips: [(&str, &str); 4] = [
            (i18n::tr(":)", "[微笑]"), ":)"),
            (i18n::tr("+1", "[赞]"), "[+1]"),
            (i18n::tr("Hi", "[握手]"), "[Hi]"),
            (i18n::tr("Go", "[火箭]"), "[Go!]"),
        ];
        let mut cx_chip = rx + 8;
        let chip_y = composer_y + 4;
        for (lbl, insert) in chips {
            let cw_chip = (ttf::text_width_px(lbl, 11) + 12).max(28);
            if cx_chip + cw_chip + 60 > rx + rw {
                break;
            }
            let target = ClickTarget::InsertChip(insert);
            let hov = self.hover_target == Some(target.clone());
            fb.fill_rounded_rect(
                cx_chip,
                chip_y,
                cw_chip,
                19,
                6,
                if hov { hover_neutral } else { pal.surface_alt },
            );
            if is_light {
                fb.draw_rounded_rect_outline_alpha(cx_chip, chip_y, cw_chip, 19, 6, sep_col, 130);
            }
            draw_ttf_centered(fb, cx_chip, chip_y, cw_chip, 19, lbl, 11, pal.text_primary);
            self.clicks.push(ClickRegion {
                x: cx_chip,
                y: chip_y,
                w: cw_chip,
                h: 19,
                target,
            });
            cx_chip += cw_chip + 5;
        }

        // QQ Nudge button
        let nudge_lbl = i18n::tr("Nudge", "震动");
        let nudge_w = (ttf::text_width_px(nudge_lbl, 11) + 14).max(42);
        if cx_chip + nudge_w + 8 <= rx + rw {
            let nudge_hov = self.hover_target == Some(ClickTarget::SendNudge);
            let nudge_base = Color::rgb(198, 120, 18);
            fb.fill_rounded_rect(
                cx_chip,
                chip_y,
                nudge_w,
                19,
                6,
                if nudge_hov { nudge_base.lighten(20) } else { nudge_base },
            );
            draw_ttf_centered(fb, cx_chip, chip_y, nudge_w, 19, nudge_lbl, 11, color::WHITE);
            self.clicks.push(ClickRegion {
                x: cx_chip,
                y: chip_y,
                w: nudge_w,
                h: 19,
                target: ClickTarget::SendNudge,
            });
            cx_chip += nudge_w + 8;
        }

        if !self.status_hint.is_empty() && cx_chip + 30 < rx + rw {
            let hint_col = if is_light {
                Color::rgb(154, 78, 12)
            } else {
                color::TERM_AMBER
            };
            draw_ttf_vcenter(
                fb,
                cx_chip,
                chip_y,
                19,
                (rx + rw).saturating_sub(cx_chip + 8),
                &self.status_hint,
                11,
                hint_col,
            );
        }

        // Message Input Box + Send Button (UTF-8 boundary-safe slicing!)
        let inp_y = composer_y + 27;
        let inp_h = 28usize;
        let send_w = 56usize;
        let inp_w = rw.saturating_sub(send_w + 22).max(60);
        let inp_x = rx + 8;
        let inp_bg = if is_light { color::WHITE } else { Color::rgb(20, 22, 28) };
        let inp_bdr = if self.focus == InputFocus::Message { accent } else { sep_col };
        fb.fill_rounded_rect(inp_x, inp_y, inp_w, inp_h, 8, inp_bg);
        fb.draw_rounded_rect_outline(inp_x, inp_y, inp_w, inp_h, 8, inp_bdr);

        if self.input.is_empty() {
            let ph = i18n::tr("Type message and press Enter...", "输入消息并按回车发送...");
            draw_ttf_vcenter(fb, inp_x + 9, inp_y, inp_h, inp_w.saturating_sub(16), ph, 12, pal.text_muted);
            if self.focus == InputFocus::Message {
                fb.fill_rect(inp_x + 9, inp_y + 6, 2, 16, accent);
            }
        } else {
            let avail_px = inp_w.saturating_sub(18);
            let (visible, _, caret_px) =
                visible_composer_slice(&self.input, self.cursor, avail_px, 12);
            draw_ttf_vcenter(fb, inp_x + 9, inp_y, inp_h, avail_px, visible, 12, pal.text_primary);
            if self.focus == InputFocus::Message {
                let caret_x = inp_x + 9 + caret_px.min(avail_px);
                if caret_x + 2 < inp_x + inp_w - 4 {
                    fb.fill_rect(caret_x, inp_y + 6, 2, 16, accent);
                }
            }
        }
        self.clicks.push(ClickRegion {
            x: inp_x,
            y: inp_y,
            w: inp_w,
            h: inp_h,
            target: ClickTarget::FocusMsgInput,
        });

        let send_x = inp_x + inp_w + 6;
        let can_send = !self.input.is_empty();
        let send_hov = can_send && self.hover_target == Some(ClickTarget::SendMessage);
        let (send_bg, send_fg) = if can_send {
            (if send_hov { accent.lighten(20) } else { accent }, color::WHITE)
        } else {
            (pal.surface_alt, pal.text_muted)
        };
        fb.fill_rounded_rect(send_x, inp_y, send_w, inp_h, 8, send_bg);
        if !can_send {
            fb.draw_rounded_rect_outline(send_x, inp_y, send_w, inp_h, 8, sep_col);
        }
        draw_ttf_centered(fb, send_x, inp_y, send_w, inp_h, i18n::tr("Send", "发送"), 12, send_fg);
        self.clicks.push(ClickRegion {
            x: send_x,
            y: inp_y,
            w: send_w,
            h: inp_h,
            target: ClickTarget::SendMessage,
        });
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_channel_row(
        &mut self,
        fb: &mut Framebuffer,
        x: usize,
        y: usize,
        w: usize,
        ch_id: &str,
        title: &str,
        badge: &str,
        badge_col: Color,
        is_pinned: bool,
        snap: &ChatSnapshot,
        pal: ThemePalette,
        is_light: bool,
    ) -> usize {
        let row_h = 36usize;
        let selected = self.active_channel == ch_id;
        let target = ClickTarget::SelectChannel(String::from(ch_id));
        let hovered = self.hover_target == Some(target.clone());
        let bg = if selected {
            pal.accent
        } else if hovered {
            if is_light {
                Color::rgb(224, 231, 244)
            } else {
                Color::rgb(46, 50, 64)
            }
        } else if is_light {
            Color::rgb(235, 239, 246)
        } else {
            Color::rgb(35, 38, 48)
        };
        fb.fill_rounded_rect(x, y, w, row_h, 8, bg);

        // Colored initial avatar dot (10px radius = 20px diameter)
        let av_cx2 = (x + 15) as isize * 2;
        let av_cy2 = (y + row_h / 2) as isize * 2;
        fb.draw_circle_aa(av_cx2, av_cy2, 20, badge_col);
        let init_ch = title.chars().next().unwrap_or('Q');
        let mut init_buf = [0u8; 4];
        let init_s = init_ch.encode_utf8(&mut init_buf);
        draw_ttf_centered(fb, x + 5, y + 8, 20, 20, init_s, 11, color::WHITE);
        if is_pinned {
            let dot_col = if selected { color::WHITE } else { pal.accent };
            fb.draw_circle_aa((x + 23) as isize * 2, (y + 9) as isize * 2, 6, bg);
            fb.draw_circle_aa((x + 23) as isize * 2, (y + 9) as isize * 2, 4, dot_col);
        }

        let unread = snap
            .unread
            .iter()
            .find(|(c, _)| c == ch_id)
            .map_or(0, |(_, n)| *n);

        let badge_w = 28usize;
        let text_max_w = w.saturating_sub(34 + badge_w + 8);
        let fg = if selected { color::WHITE } else { pal.text_primary };
        let sub_fg = if selected {
            Color::rgb(226, 240, 255)
        } else {
            pal.text_muted
        };
        ttf::draw_str(fb, x + 31, y + 5, title, 12, fg, text_max_w);
        ttf::draw_str(fb, x + 31, y + 20, ch_id, 10, sub_fg, text_max_w);

        // Right pill: unread red badge or LAN/WAN scope tag
        let pill_x = x + w.saturating_sub(badge_w + 4);
        if unread > 0 {
            let num_s = if unread > 99 {
                String::from("99+")
            } else {
                format!("{}", unread)
            };
            fb.fill_rounded_rect(pill_x, y + 10, badge_w, 16, 8, Color::rgb(255, 69, 58));
            draw_ttf_centered(fb, pill_x, y + 10, badge_w, 16, &num_s, 10, color::WHITE);
        } else {
            let pill_bg = if selected {
                pal.accent.lighten(42)
            } else {
                pal.surface_alt
            };
            fb.fill_rounded_rect(pill_x, y + 11, badge_w, 14, 5, pill_bg);
            draw_ttf_centered(
                fb,
                pill_x,
                y + 11,
                badge_w,
                14,
                badge,
                10,
                if selected { color::WHITE } else { badge_col },
            );
        }

        self.clicks.push(ClickRegion {
            x,
            y,
            w,
            h: row_h,
            target,
        });
        y + row_h + 4
    }

    fn active_channel_meta(
        &self,
        snap: &ChatSnapshot,
        zh: bool,
        lan_green: Color,
        accent: Color,
        pal: ThemePalette,
    ) -> (String, String, Color) {
        if self.active_channel == ROOM_LAN_HALL {
            let title = String::from(if zh { "局域网大厅 (#lan-hall)" } else { "LAN Hall (#lan-hall)" });
            let lan_peers = snap.peers.iter().filter(|p| p.scope == TransportScope::Lan).count();
            let sub = format!("UDP :{} | {} LAN peers", LAN_UDP_PORT, lan_peers);
            (title, sub, lan_green)
        } else if self.active_channel == ROOM_WAN_WORLD {
            let title = String::from(if zh { "广域网广场 (#world)" } else { "WAN Plaza (#world)" });
            let (sub, col) = match snap.wan_state {
                WanState::Connected => (
                    format!(
                        "{}:{} {}ms {}",
                        snap.wan_host, snap.wan_port, snap.wan_rtt_ms, snap.wan_server_name
                    ),
                    accent,
                ),
                WanState::Connecting => (String::from("WAN connecting..."), color::TERM_AMBER),
                WanState::Disconnected => (
                    format!("WAN offline ({}:{})", snap.wan_host, snap.wan_port),
                    pal.text_muted,
                ),
            };
            (title, sub, col)
        } else if let Some(p) = snap.peers.iter().find(|p| p.uin == self.active_channel) {
            let title = format!("{} ({})", p.nick, p.uin);
            let (sub, col) = match (p.scope, p.lan_ip) {
                (TransportScope::Lan, Some(ip)) => (
                    format!("LAN P2P {}.{}.{}.{}:{}", ip[0], ip[1], ip[2], ip[3], LAN_UDP_PORT),
                    lan_green,
                ),
                _ => (format!("WAN Relay {}:{}", snap.wan_host, snap.wan_port), accent),
            };
            (title, sub, col)
        } else {
            (self.active_channel.clone(), String::from("WMOS QQ"), pal.text_muted)
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn render_message_feed(
        &mut self,
        fb: &mut Framebuffer,
        x: usize,
        y: usize,
        w: usize,
        h: usize,
        snap: &ChatSnapshot,
        pal: ThemePalette,
        is_light: bool,
        accent: Color,
        lan_green: Color,
    ) {
        if h < 24 || w < 80 {
            return;
        }
        let msgs: Vec<&ChatMessage> = snap
            .messages
            .iter()
            .filter(|m| m.channel == self.active_channel)
            .collect();

        let last_self_idx = msgs
            .iter()
            .rposition(|m| m.is_self && m.scope != TransportScope::System && !m.is_nudge);
        let search_q = self.search_query.trim();

        let feed_pad_r = 12usize;
        let usable_w = w.saturating_sub(feed_pad_r);
        let bubble_max_w = ((usable_w * 72) / 100).clamp(112, usable_w.saturating_sub(42));
        let text_wrap_w = bubble_max_w.saturating_sub(20);

        struct RenderedItem<'a> {
            msg: &'a ChatMessage,
            key: u64,
            quote_hdr: Option<String>,
            body_text: String,
            lines: Vec<String>,
            item_h: usize,
            bubble_w: usize,
            has_reactions: bool,
            show_receipt: bool,
            search_hit: bool,
        }

        let mut items: Vec<RenderedItem<'_>> = Vec::with_capacity(msgs.len());
        let mut total_h = 8usize;

        for (mi, m) in msgs.into_iter().enumerate() {
            let key = compute_msg_key(m, mi);
            let (quote_hdr, body_text) = split_quoted_reply(&m.text);
            let lines = wrap_text_px(&body_text, text_wrap_w, 12);
            let mut max_line_px = lines
                .iter()
                .map(|l| ttf::text_width_px(l, 12))
                .max()
                .unwrap_or(24);
            if let Some(ref qh) = quote_hdr {
                let qw = ttf::text_width_px(qh, 10) + 12;
                if qw > max_line_px {
                    max_line_px = qw;
                }
            }
            let bw = (max_line_px + 20).min(bubble_max_w).max(52);
            let has_reactions = self.reactions.get(&key).map_or(false, |v| !v.is_empty());
            let show_receipt = last_self_idx == Some(mi);
            let quote_extra = if quote_hdr.is_some() { 20usize } else { 0usize };
            let react_extra = if has_reactions { 14usize } else { 0usize };
            let receipt_extra = if show_receipt { 13usize } else { 0usize };
            let search_hit = !search_q.is_empty()
                && (contains_ascii_ci(&m.text, search_q) || contains_ascii_ci(&m.from_nick, search_q));
            let ih = if m.scope == TransportScope::System || m.is_nudge {
                lines.len() * 16 + 14
            } else {
                16 + quote_extra + lines.len() * 17 + 14 + react_extra + receipt_extra
            };
            total_h += ih + 8;
            items.push(RenderedItem {
                msg: m,
                key,
                quote_hdr,
                body_text,
                lines,
                item_h: ih,
                bubble_w: bw,
                has_reactions,
                show_receipt,
                search_hit,
            });
        }

        let max_scroll = total_h.saturating_sub(h);
        let eff_scroll = self.scroll_back.min(max_scroll);
        let view_top = max_scroll.saturating_sub(eff_scroll);
        let view_bottom = view_top + h;

        let mut tapback_anchor: Option<(usize, usize, u64, String, String)> = None;
        let mut cur_y = 6usize;
        for it in &items {
            let item_top = cur_y;
            let item_bot = cur_y + it.item_h;
            cur_y = item_bot + 8;

            if item_bot <= view_top || item_top >= view_bottom {
                continue;
            }
            if item_top < view_top {
                continue;
            }
            let draw_y = y + (item_top - view_top);
            if draw_y + it.item_h > y + h {
                continue;
            }

            let m = it.msg;
            if m.scope == TransportScope::System || m.is_nudge {
                let pill_w = (it.bubble_w + 18).min(usable_w.saturating_sub(24));
                let pill_x = x + (usable_w.saturating_sub(pill_w)) / 2;
                let pill_bg = if m.is_nudge {
                    Color::rgb(176, 108, 20)
                } else if is_light {
                    Color::rgb(228, 234, 244)
                } else {
                    Color::rgb(42, 46, 58)
                };
                let pill_fg = if m.is_nudge { color::WHITE } else { pal.text_muted };
                fb.fill_rounded_rect(pill_x, draw_y + 2, pill_w, it.item_h.saturating_sub(4), 9, pill_bg);
                for (li, line) in it.lines.iter().enumerate() {
                    draw_ttf_centered(
                        fb,
                        pill_x + 4,
                        draw_y + 5 + li * 16,
                        pill_w.saturating_sub(8),
                        15,
                        line,
                        11,
                        pill_fg,
                    );
                }
            } else {
                let quote_extra = if it.quote_hdr.is_some() { 20usize } else { 0usize };
                let bh = quote_extra + it.lines.len() * 17 + 12;
                let by = draw_y + 15;
                let bx = if m.is_self {
                    let meta = format!("{} · {:02}:{:02}", m.from_nick, m.hh, m.mm);
                    let meta_w = ttf::text_width_px(&meta, 11);
                    let meta_x = (x + usable_w).saturating_sub(meta_w + 8);
                    if m.encrypted && meta_x >= x + 12 {
                        draw_mini_lock(fb, meta_x.saturating_sub(9), draw_y + 2, lan_green);
                    }
                    ttf::draw_str(fb, meta_x, draw_y, &meta, 11, pal.text_muted, meta_w + 4);
                    (x + usable_w).saturating_sub(it.bubble_w + 6)
                } else {
                    let scope_lbl = if m.scope == TransportScope::Lan { "LAN" } else { "WAN" };
                    let meta = format!("{} · {} · {:02}:{:02}", m.from_nick, scope_lbl, m.hh, m.mm);
                    let av_col = if m.encrypted {
                        Color::rgb(16, 185, 129)
                    } else if m.scope == TransportScope::Lan {
                        lan_green
                    } else {
                        accent
                    };
                    let av_cx = x + 18;
                    let av_cy = draw_y + 26;
                    fb.draw_circle_aa(av_cx as isize * 2, av_cy as isize * 2, 20, av_col);
                    let init_ch = m.from_nick.chars().next().unwrap_or('?');
                    let mut init_buf = [0u8; 4];
                    let init_s = init_ch.encode_utf8(&mut init_buf);
                    draw_ttf_centered(fb, av_cx.saturating_sub(10), av_cy.saturating_sub(10), 20, 20, init_s, 11, color::WHITE);

                    let mut meta_x = x + 34;
                    if m.encrypted {
                        draw_mini_lock(fb, meta_x, draw_y + 2, lan_green);
                        meta_x += 9;
                    }
                    ttf::draw_str(
                        fb,
                        meta_x,
                        draw_y,
                        &meta,
                        11,
                        pal.text_muted,
                        usable_w.saturating_sub(meta_x.saturating_sub(x) + 6),
                    );
                    x + 34
                };

                let bbg = if m.is_self {
                    accent
                } else if is_light {
                    Color::rgb(240, 243, 249)
                } else {
                    Color::rgb(44, 48, 60)
                };
                fb.fill_rounded_rect(bx, by, it.bubble_w, bh, 11, bbg);
                if it.search_hit {
                    fb.draw_rounded_rect_outline(bx, by, it.bubble_w, bh, 11, Color::rgb(251, 191, 36));
                    if it.bubble_w > 2 && bh > 2 {
                        fb.draw_rounded_rect_outline_alpha(
                            bx + 1,
                            by + 1,
                            it.bubble_w - 2,
                            bh - 2,
                            10,
                            Color::rgb(251, 191, 36),
                            180,
                        );
                    }
                } else if !m.is_self && is_light {
                    fb.draw_rounded_rect_outline_alpha(
                        bx,
                        by,
                        it.bubble_w,
                        bh,
                        11,
                        pal.win_border,
                        175,
                    );
                }

                // Optional Muted Quoted-Reply Header inside bubble
                if let Some(ref qh) = it.quote_hdr {
                    let qx = bx + 8;
                    let qy = by + 5;
                    let qw = it.bubble_w.saturating_sub(16);
                    let qbg = if m.is_self {
                        Color::rgb(255, 255, 255)
                    } else if is_light {
                        Color::rgb(220, 226, 238)
                    } else {
                        Color::rgb(62, 68, 84)
                    };
                    fb.fill_rounded_rect_alpha(qx, qy, qw, 16, 5, qbg, if m.is_self { 46 } else { 190 });
                    fb.fill_rect(qx + 2, qy + 2, 2, 12, if m.is_self { color::WHITE } else { accent });
                    ttf::draw_str(
                        fb,
                        qx + 7,
                        qy + 3,
                        qh,
                        10,
                        if m.is_self { Color::rgb(232, 242, 255) } else { pal.text_muted },
                        qw.saturating_sub(10),
                    );
                }

                let text_fg = if m.is_self { color::WHITE } else { pal.text_primary };
                let text_y0 = by + 6 + quote_extra;
                for (li, line) in it.lines.iter().enumerate() {
                    let ly = text_y0 + li * 17;
                    if !search_q.is_empty() && contains_ascii_ci(line, search_q) {
                        fb.fill_rounded_rect_alpha(
                            bx + 8,
                            ly.saturating_sub(1),
                            it.bubble_w.saturating_sub(16),
                            15,
                            4,
                            Color::rgb(253, 224, 71),
                            if m.is_self { 88 } else { 140 },
                        );
                    }
                    ttf::draw_str(
                        fb,
                        bx + 10,
                        ly,
                        line,
                        12,
                        text_fg,
                        it.bubble_w.saturating_sub(16),
                    );
                }

                // Make bubble clickable to open Apple Tapback + Reply picker bar
                let snip = clip_utf8_chars(&it.body_text, 36);
                self.clicks.push(ClickRegion {
                    x: bx,
                    y: by,
                    w: it.bubble_w,
                    h: bh,
                    target: ClickTarget::OpenTapback(it.key, m.from_nick.clone(), snip.clone()),
                });

                if self.active_tapback_msg.as_ref().map_or(false, |t| t.0 == it.key) {
                    tapback_anchor = Some((bx + it.bubble_w / 2, by, it.key, m.from_nick.clone(), snip));
                }

                // Floating Apple Tapback Reaction Pills at bubble corner
                let mut below_y = by + bh + 2;
                if it.has_reactions {
                    if let Some(reacts) = self.reactions.get(&it.key) {
                        let mut pills_w = 0usize;
                        for tok in reacts {
                            let pw = if *tok == "♥" { 20 } else { (ttf::text_width_px(tok, 10) + 10).max(20) };
                            pills_w += pw + 3;
                        }
                        pills_w = pills_w.saturating_sub(3);
                        let mut px = if m.is_self {
                            (bx + it.bubble_w).saturating_sub(pills_w + 4)
                        } else {
                            bx + 6
                        };
                        let py = by + bh.saturating_sub(5);
                        for &tok in reacts {
                            let pw = if tok == "♥" { 20 } else { (ttf::text_width_px(tok, 10) + 10).max(20) };
                            let pbg = if is_light { color::WHITE } else { Color::rgb(52, 56, 70) };
                            fb.fill_rounded_rect(px, py, pw, 16, 8, pbg);
                            fb.draw_rounded_rect_outline(px, py, pw, 16, 8, accent);
                            if tok == "♥" {
                                draw_mini_heart(fb, px + pw / 2, py + 8, Color::rgb(255, 59, 92));
                            } else {
                                draw_ttf_centered(fb, px, py, pw, 16, tok, 10, pal.text_primary);
                            }
                            self.clicks.push(ClickRegion {
                                x: px,
                                y: py,
                                w: pw,
                                h: 16,
                                target: ClickTarget::ToggleReaction(it.key, tok),
                            });
                            px += pw + 3;
                        }
                        below_y = py + 17;
                    }
                }

                // Clean muted Apple Delivery / Read Receipt footer beneath newest outgoing message
                if it.show_receipt {
                    let receipt = if self.active_channel == ROOM_WAN_WORLD && snap.wan_state != WanState::Connected {
                        String::from(i18n::tr("Delivered", "已送达"))
                    } else if snap.peers.is_empty() && self.active_channel == ROOM_LAN_HALL {
                        String::from(i18n::tr("Delivered", "已送达"))
                    } else {
                        format!("{} {:02}:{:02}", i18n::tr("Read", "已读"), m.hh, m.mm)
                    };
                    let rw_px = ttf::text_width_px(&receipt, 10);
                    let rx_pos = (bx + it.bubble_w).saturating_sub(rw_px + 2);
                    ttf::draw_str(fb, rx_pos, below_y, &receipt, 10, pal.text_muted, rw_px + 4);
                }
            }
        }

        // Render Floating Apple Tapback Picker Bar (+1 | ♥ | HA | ! | ? | Reply) topmost above bubble
        if let Some((anchor_cx, bubble_y, key, nick, snip)) = tapback_anchor {
            let reply_lbl = i18n::tr("Reply", "回复");
            let reply_w = (ttf::text_width_px(reply_lbl, 10) + 12).max(36);
            let bar_w = (TAPBACK_TOKENS.len() * 24 + reply_w + 18).min(usable_w.saturating_sub(12));
            let bar_h = 26usize;
            let bar_x = anchor_cx
                .saturating_sub(bar_w / 2)
                .clamp(x + 6, (x + usable_w).saturating_sub(bar_w + 6));
            let bar_y = if bubble_y >= y + bar_h + 4 {
                bubble_y - bar_h - 3
            } else {
                y + 4
            };
            let glass = if is_light { Color::rgb(252, 253, 255) } else { Color::rgb(34, 38, 48) };
            fb.draw_soft_shadow(bar_x, bar_y, bar_w, bar_h, 13, 10, 4, if is_light { 72 } else { 138 });
            fb.draw_glass_panel(
                bar_x,
                bar_y,
                bar_w,
                bar_h,
                13,
                glass,
                if is_light { 242 } else { 232 },
                pal.win_border,
                180,
                true,
            );
            let active_list = self.reactions.get(&key);
            let mut tx = bar_x + 6;
            for &tok in &TAPBACK_TOKENS {
                let is_on = active_list.map_or(false, |v| v.contains(&tok));
                let target = ClickTarget::ToggleReaction(key, tok);
                let hov = self.hover_target == Some(target.clone());
                if is_on {
                    fb.fill_rounded_rect(tx, bar_y + 3, 22, 20, 10, accent);
                } else if hov {
                    fb.fill_rounded_rect(
                        tx,
                        bar_y + 3,
                        22,
                        20,
                        10,
                        if is_light { Color::rgb(226, 232, 244) } else { Color::rgb(56, 62, 76) },
                    );
                }
                if tok == "♥" {
                    draw_mini_heart(
                        fb,
                        tx + 11,
                        bar_y + 13,
                        if is_on { color::WHITE } else { Color::rgb(255, 59, 92) },
                    );
                } else {
                    draw_ttf_centered(
                        fb,
                        tx,
                        bar_y + 3,
                        22,
                        20,
                        tok,
                        10,
                        if is_on { color::WHITE } else { pal.text_primary },
                    );
                }
                self.clicks.push(ClickRegion {
                    x: tx,
                    y: bar_y + 3,
                    w: 22,
                    h: 20,
                    target,
                });
                tx += 24;
            }
            fb.fill_rect_alpha(tx + 1, bar_y + 5, 1, bar_h - 10, pal.win_border, 180);
            tx += 5;
            let r_target = ClickTarget::StartReply(nick, snip);
            let r_hov = self.hover_target == Some(r_target.clone());
            let r_bg = if r_hov {
                accent
            } else if is_light {
                Color::rgb(232, 238, 248)
            } else {
                Color::rgb(52, 58, 72)
            };
            fb.fill_rounded_rect(tx, bar_y + 3, reply_w, 20, 10, r_bg);
            draw_ttf_centered(
                fb,
                tx,
                bar_y + 3,
                reply_w,
                20,
                reply_lbl,
                10,
                if r_hov { color::WHITE } else { pal.text_primary },
            );
            self.clicks.push(ClickRegion {
                x: tx,
                y: bar_y + 3,
                w: reply_w,
                h: 20,
                target: r_target,
            });
        }

        // Apple overlay pill scrollbar whenever feed overflows
        if max_scroll > 0 && h > 20 {
            let sb_x = x + w.saturating_sub(9);
            let sb_h = h.saturating_sub(8);
            self.scrollbar_rect = Some((sb_x.saturating_sub(2), y + 4, 11, sb_h));
            fb.draw_apple_scrollbar(
                sb_x,
                y + 4,
                sb_h,
                view_top,
                h,
                total_h,
                self.hover_scrollbar,
                !is_light,
            );
        }
    }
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

fn draw_mini_lock(fb: &mut Framebuffer, x: usize, y: usize, col: Color) {
    fb.draw_line_aa((x + 1) as i64, (y + 3) as i64, (x + 1) as i64, (y + 1) as i64, 9, col, 240);
    fb.draw_line_aa((x + 1) as i64, (y + 1) as i64, (x + 4) as i64, (y + 1) as i64, 9, col, 240);
    fb.draw_line_aa((x + 4) as i64, (y + 1) as i64, (x + 4) as i64, (y + 3) as i64, 9, col, 240);
    fb.fill_rounded_rect(x, y + 3, 6, 5, 1, col);
}

fn draw_mini_heart(fb: &mut Framebuffer, cx: usize, cy: usize, col: Color) {
    let lx = (cx.saturating_sub(2)) as isize * 2;
    let rx = (cx + 2) as isize * 2;
    let ty = (cy.saturating_sub(1)) as isize * 2;
    fb.draw_circle_aa(lx, ty, 5, col);
    fb.draw_circle_aa(rx, ty, 5, col);
    for dy in 0..=4usize {
        let half = 4usize.saturating_sub(dy);
        fb.fill_rect(cx.saturating_sub(half), cy + dy, half * 2 + 1, 1, col);
    }
}

fn contains_ascii_ci(haystack: &str, needle: &str) -> bool {
    if needle.is_empty() {
        return true;
    }
    haystack
        .to_ascii_lowercase()
        .contains(needle.to_ascii_lowercase().as_str())
}

fn clip_utf8_chars(s: &str, max_chars: usize) -> String {
    let mut out = String::new();
    for (i, ch) in s.chars().enumerate() {
        if i >= max_chars {
            out.push_str("..");
            break;
        }
        out.push(ch);
    }
    out
}

fn compute_msg_key(m: &ChatMessage, idx: usize) -> u64 {
    let mut h: u64 = 0xCBF2_9CE4_8422_2325;
    let mut mix = |bytes: &[u8]| {
        for &b in bytes {
            h ^= b as u64;
            h = h.wrapping_mul(0x0100_0000_01B3);
        }
    };
    mix(m.channel.as_bytes());
    mix(&[0x1F]);
    mix(m.from_nick.as_bytes());
    mix(&[m.hh, m.mm, m.is_self as u8]);
    mix(&(idx as u64).to_le_bytes());
    mix(m.text.as_bytes());
    h
}

fn split_quoted_reply(raw: &str) -> (Option<String>, String) {
    if let Some(rest) = raw.strip_prefix(">> @") {
        if let Some((hdr, body)) = rest.split_once(" // ") {
            return (Some(format!("@{}", hdr)), String::from(body));
        }
    }
    (None, String::from(raw))
}

fn draw_rail_icon_msg(fb: &mut Framebuffer, cx: i64, cy: i64, col: Color) {
    let rx = (cx - 6).max(0) as usize;
    let ry = (cy - 5).max(0) as usize;
    fb.draw_rounded_rect_outline(rx, ry, 13, 9, 3, col);
    fb.draw_line_aa(cx - 2, cy + 4, cx - 4, cy + 6, 10, col, 235);
    fb.draw_line_aa(cx - 4, cy + 6, cx + 1, cy + 4, 10, col, 235);
}

fn draw_rail_icon_lan(fb: &mut Framebuffer, cx: i64, cy: i64, col: Color) {
    fb.draw_line_aa(cx, cy - 4, cx - 5, cy + 3, 10, col, 220);
    fb.draw_line_aa(cx, cy - 4, cx + 5, cy + 3, 10, col, 220);
    fb.draw_line_aa(cx - 5, cy + 3, cx + 5, cy + 3, 10, col, 220);
    fb.draw_circle_aa((cx as isize) * 2, ((cy - 4) as isize) * 2, 4, col);
    fb.draw_circle_aa(((cx - 5) as isize) * 2, ((cy + 3) as isize) * 2, 4, col);
    fb.draw_circle_aa(((cx + 5) as isize) * 2, ((cy + 3) as isize) * 2, 4, col);
}

fn draw_rail_icon_wan(fb: &mut Framebuffer, cx: i64, cy: i64, col: Color) {
    fb.draw_ring_aa((cx as isize) * 2, (cy as isize) * 2, 12, 9, col, 235);
    fb.draw_line_aa(cx - 5, cy, cx + 5, cy, 9, col, 225);
    fb.draw_line_aa(cx, cy - 5, cx, cy + 5, 9, col, 225);
}

/// Snaps `raw_start` cleanly onto a valid UTF-8 character boundary so multi-byte CJK slicing never panics.
pub(crate) fn safe_utf8_tail_slice(s: &str, raw_start: usize) -> (&str, usize) {
    let mut start = raw_start.min(s.len());
    while start < s.len() && !s.is_char_boundary(start) {
        start += 1;
    }
    (&s[start..], start)
}

/// Returns `(visible_slice, byte_start, caret_px)` with guaranteed UTF-8 boundary safety for CJK & Latin input.
fn visible_composer_slice(s: &str, cursor: usize, max_px: usize, px_size: u16) -> (&str, usize, usize) {
    let mut clamped_cur = cursor.min(s.len());
    while clamped_cur > 0 && !s.is_char_boundary(clamped_cur) {
        clamped_cur -= 1;
    }
    let target_px = max_px.saturating_sub(6);
    let mut start = 0usize;
    while start < clamped_cur && ttf::text_width_px(&s[start..clamped_cur], px_size) > target_px {
        start = next_char_boundary(s, start);
    }
    let (visible, safe_start) = safe_utf8_tail_slice(s, start);
    let mut rel_cur = clamped_cur.saturating_sub(safe_start).min(visible.len());
    while rel_cur > 0 && !visible.is_char_boundary(rel_cur) {
        rel_cur -= 1;
    }
    let caret_px = ttf::text_width_px(&visible[..rel_cur], px_size);
    (visible, safe_start, caret_px)
}

fn status_color(st: UserStatus) -> Color {
    match st {
        UserStatus::Online => Color::rgb(48, 209, 88),
        UserStatus::Busy => Color::rgb(255, 69, 58),
        UserStatus::Away => Color::rgb(255, 214, 10),
    }
}

fn wrap_text_px(s: &str, max_px: usize, px_size: u16) -> Vec<String> {
    if max_px < 16 {
        return alloc::vec![String::from(s)];
    }
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut line_px = 0usize;
    let mut ch_buf = [0u8; 4];
    for ch in s.chars() {
        let w = ttf::text_width_px(ch.encode_utf8(&mut ch_buf), px_size);
        if line_px + w > max_px && !cur.is_empty() {
            out.push(cur);
            cur = String::new();
            line_px = 0;
        }
        cur.push(ch);
        line_px += w;
    }
    if !cur.is_empty() || out.is_empty() {
        out.push(cur);
    }
    out
}

fn prev_char_boundary(s: &str, mut idx: usize) -> usize {
    if idx == 0 {
        return 0;
    }
    idx -= 1;
    while idx > 0 && !s.is_char_boundary(idx) {
        idx -= 1;
    }
    idx
}

fn next_char_boundary(s: &str, mut idx: usize) -> usize {
    if idx >= s.len() {
        return s.len();
    }
    idx += 1;
    while idx < s.len() && !s.is_char_boundary(idx) {
        idx += 1;
    }
    idx
}

/// Aggregated v80.0.0 Daily Apps Golden Master self-test covering Chat UTF-8 CJK safety,
/// Calendar scrolling & Light-mode input legibility, Paint themed rendering, and Browser hover/IBeam states.
#[allow(dead_code)]
pub fn daily_apps_v68_selftest() -> bool {
    use crate::boot_info::FramebufferInfo;
    use crate::gfx::browser::BrowserApp;
    use crate::gfx::calendar::{self, CalendarApp};
    use crate::gfx::color::Theme;
    use crate::gfx::image_editor::PaintApp;

    // 1. Multi-byte UTF-8 CJK composer slicing helper never panics on any byte boundary
    let cjk_sample = "你好世界WMOS企鹅聊多字节边界防崩溃验证测试消息2026中文输入";
    let mut utf8_safe = true;
    for raw_start in 0..=(cjk_sample.len() + 4) {
        let (tail, idx) = safe_utf8_tail_slice(cjk_sample, raw_start);
        if idx > cjk_sample.len() || !cjk_sample.is_char_boundary(idx) || tail != &cjk_sample[idx..] {
            utf8_safe = false;
            break;
        }
    }
    for cur in 0..=cjk_sample.len() {
        for max_px in [0usize, 12, 36, 72, 140, 320] {
            let (vis, start, _) = visible_composer_slice(cjk_sample, cur, max_px, 12);
            if !cjk_sample.is_char_boundary(start) || vis.len() > cjk_sample.len() {
                utf8_safe = false;
            }
        }
    }

    // 2. CalendarApp::scroll_by + Light-mode elevated input surface pixel & palette sanity
    let light_pal = Theme::Light.palette();
    let dark_pal = Theme::Dark.palette();
    let light_inp = calendar::input_surface_color(light_pal);
    let dark_inp = calendar::input_surface_color(dark_pal);
    let mut cal = CalendarApp::new();
    let scrolled_down = cal.scroll_by(-1);
    let scrolled_up = cal.scroll_by(1);

    // 3. Real offscreen Framebuffer verification for Calendar Light mode, Paint themed render,
    //    and Browser/Chat/Calendar hover & IBeam states
    let fw = 520usize;
    let fh = 320usize;
    let mut vram = alloc::vec![0u32; fw * fh];
    let fb_info = FramebufferInfo {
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
        x: 10,
        y: 10,
        w: 500,
        h: 300,
        title: "DailyTest",
        active: true,
    };
    let (ox, oy) = win.client_origin();

    cal.draw(&mut fb, &win, light_pal);
    let cal_inp_px = Color::unpack(fb.get_pixel_raw(ox + 410, oy + 245), &fb_info);
    let cal_ibeam = cal.is_text_cursor_at(&win, ox + 280, oy + 245);
    let cal_hov_set = cal.update_hover(&win, ox + 280, oy + 245);
    let cal_hov_clr = cal.clear_hover();
    let calendar_light = light_inp.r >= 240
        && light_inp.g >= 240
        && light_inp.b >= 240
        && light_inp != light_pal.term_bg
        && dark_inp.r < 60
        && cal_inp_px.r >= 240
        && cal_inp_px.g >= 240
        && cal_inp_px.b >= 240
        && cal_ibeam
        && cal_hov_set
        && cal_hov_clr
        && scrolled_down
        && scrolled_up;

    let mut paint = PaintApp::new();
    paint.new_blank(64, 48);
    paint.render_themed(&mut fb, &win, light_pal);
    let light_tb_px = Color::unpack(fb.get_pixel_raw(ox + 2, oy + 2), &fb_info);
    paint.render_themed(&mut fb, &win, dark_pal);
    let dark_tb_px = Color::unpack(fb.get_pixel_raw(ox + 2, oy + 2), &fb_info);
    let paint_hov_set = paint.update_hover(&win, ox + 12, oy + 10);
    let paint_hov_clr = paint.clear_hover();

    let mut browser = BrowserApp::new();
    browser.render(&mut fb, &win, light_pal);
    let br_hov_set = browser.update_hover(&win, ox + 160, oy + 44);
    let br_ibeam = browser.is_text_cursor_at(&win, ox + 160, oy + 44);
    let br_hov_clr = browser.clear_hover();
    let br_hov_idle = !browser.clear_hover();

    let mut chat_app = ChatApp::new();
    chat_app.render(&mut fb, &win, light_pal);
    let ch_ibeam = chat_app.is_text_cursor_at(&win, ox + 260, oy + 245);
    let ch_hov_clr = !chat_app.clear_hover();

    let apps_hover = light_tb_px.r > 200
        && dark_tb_px.r < 90
        && paint_hov_set
        && paint_hov_clr
        && br_hov_set
        && br_ibeam
        && br_hov_clr
        && br_hov_idle
        && ch_ibeam
        && ch_hov_clr;

    let ok = utf8_safe && calendar_light && apps_hover;
    if ok {
        crate::serial_println!(
            "[wmos] daily_apps_v68 selftest ok utf8_safe=ok calendar_light=ok apps_hover=ok"
        );
    } else {
        crate::serial_println!(
            "[wmos] daily_apps_v68 selftest fail utf8_safe={} calendar_light={} apps_hover={}",
            utf8_safe,
            calendar_light,
            apps_hover
        );
    }
    ok
}

// ============================================================================
// Wave 3 (`v80.0.0`): Multi-Account Authenticated Token Session, Persistent
// VFS Offline Outbox Queue & Seq-ACK History Replay Deduplication
// ============================================================================

/// Primary FAT32 disk path for the persistent offline chat outbox queue.
pub const CHAT_OUTBOX_DISK_PATH: &str = "/disk/chat_outbox.q";
/// RAMFS fallback path for the persistent offline chat outbox queue.
pub const CHAT_OUTBOX_RAM_PATH: &str = "/tmp/chat_outbox.q";

fn hex_encode_32(bytes: &[u8; 32]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(64);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0F) as usize] as char);
    }
    out
}

fn hex_decode_32(hex: &str) -> Option<[u8; 32]> {
    let bytes = hex.trim().as_bytes();
    if bytes.len() != 64 {
        return None;
    }
    let mut out = [0u8; 32];
    for i in 0..32 {
        let hi = match bytes[i * 2] {
            b'0'..=b'9' => bytes[i * 2] - b'0',
            b'a'..=b'f' => bytes[i * 2] - b'a' + 10,
            b'A'..=b'F' => bytes[i * 2] - b'A' + 10,
            _ => return None,
        };
        let lo = match bytes[i * 2 + 1] {
            b'0'..=b'9' => bytes[i * 2 + 1] - b'0',
            b'a'..=b'f' => bytes[i * 2 + 1] - b'a' + 10,
            b'A'..=b'F' => bytes[i * 2 + 1] - b'A' + 10,
            _ => return None,
        };
        out[i] = (hi << 4) | lo;
    }
    Some(out)
}

/// Authenticated chat account session with HMAC-SHA256 bearer token and last acknowledged server sequence.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChatAuthAccount {
    pub account_id: String,
    pub uin: String,
    pub display_name: String,
    pub hmac_session_token: String,
    pub last_acked_seq: u64,
}

impl ChatAuthAccount {
    /// Derives an RFC 2104 HMAC-SHA256 authenticated session token bound to `(account_id, uin, display_name, session_epoch)`.
    pub fn new_authenticated(
        account_id: &str,
        uin: &str,
        display_name: &str,
        secret_key: &[u8],
        session_epoch: u64,
    ) -> Self {
        let material = format!(
            "{}|{}|{}|{}",
            account_id.trim(),
            uin.trim(),
            display_name.trim(),
            session_epoch
        );
        let mac = hmac_sha256(secret_key, material.as_bytes());
        Self {
            account_id: String::from(account_id.trim()),
            uin: String::from(uin.trim()),
            display_name: String::from(display_name.trim()),
            hmac_session_token: hex_encode_32(&mac),
            last_acked_seq: 0,
        }
    }

    /// Constant-time verification of `hmac_session_token` against `secret_key` and `session_epoch`.
    pub fn verify_session_token(&self, secret_key: &[u8], session_epoch: u64) -> bool {
        let Some(actual) = hex_decode_32(&self.hmac_session_token) else {
            return false;
        };
        let material = format!(
            "{}|{}|{}|{}",
            self.account_id, self.uin, self.display_name, session_epoch
        );
        let expected = hmac_sha256(secret_key, material.as_bytes());
        ct_eq(&actual, &expected)
    }

    /// Formats the WAN session resume / authentication handshake line including `last_acked_seq`.
    pub fn format_auth_handshake(&self) -> String {
        format!(
            "AUTH {} {} {} {}",
            self.account_id, self.uin, self.hmac_session_token, self.last_acked_seq
        )
    }
}

/// Delivery state of a message inside [`ChatOfflineOutbox`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OutboxMsgState {
    QueuedOffline,
    RetryingInFlight,
    Delivered,
}

impl OutboxMsgState {
    const fn as_tag(self) -> &'static str {
        match self {
            Self::QueuedOffline => "Q",
            Self::RetryingInFlight => "R",
            Self::Delivered => "D",
        }
    }

    fn from_tag(tag: &str) -> Self {
        match tag.trim() {
            "R" => Self::RetryingInFlight,
            "D" => Self::Delivered,
            _ => Self::QueuedOffline,
        }
    }
}

/// Single outgoing message tracked by [`ChatOfflineOutbox`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OutboxQueuedMsg {
    pub client_msg_id: u64,
    pub account_id: String,
    pub channel: String,
    pub payload: String,
    pub state: OutboxMsgState,
    pub server_seq: Option<u64>,
    pub attempts: u32,
}

/// Replayed history message parsed from `SYNC_HIST seq=...` wire frames.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReplayedHistoryMsg {
    pub seq: u64,
    pub channel: String,
    pub from_nick: String,
    pub text: String,
}

/// Result of processing an inbound server ACK or history-sync frame.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SyncFrameOutcome {
    AckDelivered { client_msg_id: u64, server_seq: u64 },
    AckUnknownId { client_msg_id: u64, server_seq: u64 },
    HistoryApplied(ReplayedHistoryMsg),
    HistoryDuplicate(u64),
    Unrecognized,
}

fn escape_queue_field(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '\t' => out.push_str("\\t"),
            '\n' => out.push_str("\\n"),
            '\r' => {}
            other => out.push(other),
        }
    }
    out
}

fn unescape_queue_field(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            match chars.next() {
                Some('t') => out.push('\t'),
                Some('n') => out.push('\n'),
                Some('\\') => out.push('\\'),
                Some(other) => {
                    out.push('\\');
                    out.push(other);
                }
                None => out.push('\\'),
            }
        } else {
            out.push(ch);
        }
    }
    out
}

/// Persistent VFS-backed (`/disk/chat_outbox.q` or `/tmp/chat_outbox.q`) FIFO offline outbox
/// and sequence-deduplicated history replay engine.
#[derive(Clone, Debug)]
pub struct ChatOfflineOutbox {
    next_client_msg_id: u64,
    entries: Vec<OutboxQueuedMsg>,
    seen_history_seqs: BTreeSet<u64>,
    replayed_history: Vec<ReplayedHistoryMsg>,
    disk_path: String,
    ram_path: String,
}

impl ChatOfflineOutbox {
    pub fn new() -> Self {
        Self::with_paths(CHAT_OUTBOX_DISK_PATH, CHAT_OUTBOX_RAM_PATH)
    }

    pub fn with_paths(disk_path: &str, ram_path: &str) -> Self {
        Self {
            next_client_msg_id: 1,
            entries: Vec::new(),
            seen_history_seqs: BTreeSet::new(),
            replayed_history: Vec::new(),
            disk_path: String::from(disk_path),
            ram_path: String::from(ram_path),
        }
    }

    pub fn load_from_vfs() -> Self {
        Self::load_from_paths(CHAT_OUTBOX_DISK_PATH, CHAT_OUTBOX_RAM_PATH)
    }

    pub fn load_from_paths(disk_path: &str, ram_path: &str) -> Self {
        let mut box_q = Self::with_paths(disk_path, ram_path);
        let raw = fs::read_to_string(disk_path)
            .filter(|s| !s.is_empty())
            .or_else(|| fs::read_to_string(ram_path));
        if let Some(text) = raw {
            box_q.deserialize_in_place(&text);
        }
        box_q
    }

    pub fn serialize(&self) -> String {
        let mut out = format!("#WMOS_CHAT_OUTBOX_V80 next={}\n", self.next_client_msg_id);
        for e in &self.entries {
            let seq_s = match e.server_seq {
                Some(s) => format!("{}", s),
                None => String::from("-"),
            };
            out.push_str(&format!(
                "MSG\t{}\t{}\t{}\t{}\t{}\t{}\t{}\n",
                e.client_msg_id,
                escape_queue_field(&e.account_id),
                escape_queue_field(&e.channel),
                e.state.as_tag(),
                seq_s,
                e.attempts,
                escape_queue_field(&e.payload)
            ));
        }
        for &seq in &self.seen_history_seqs {
            out.push_str(&format!("SEEN\t{}\n", seq));
        }
        out
    }

    fn deserialize_in_place(&mut self, text: &str) {
        self.entries.clear();
        self.seen_history_seqs.clear();
        let mut max_id = 0u64;
        let mut header_next = 1u64;

        for raw_line in text.lines() {
            let line = raw_line.trim_end_matches('\r');
            if line.is_empty() {
                continue;
            }
            if let Some(rest) = line.strip_prefix("#WMOS_CHAT_OUTBOX_V80") {
                for tok in rest.split_whitespace() {
                    if let Some(ns) = tok.strip_prefix("next=") {
                        if let Ok(v) = ns.parse::<u64>() {
                            header_next = v.max(1);
                        }
                    }
                }
                continue;
            }
            if let Some(rest) = line.strip_prefix("SEEN\t") {
                if let Ok(seq) = rest.trim().parse::<u64>() {
                    self.seen_history_seqs.insert(seq);
                }
                continue;
            }
            if let Some(rest) = line.strip_prefix("MSG\t") {
                let mut cols = rest.splitn(7, '\t');
                let (
                    Some(id_s),
                    Some(acct_s),
                    Some(ch_s),
                    Some(st_s),
                    Some(seq_s),
                    Some(att_s),
                    Some(pay_s),
                ) = (
                    cols.next(),
                    cols.next(),
                    cols.next(),
                    cols.next(),
                    cols.next(),
                    cols.next(),
                    cols.next(),
                )
                else {
                    continue;
                };
                let Ok(cid) = id_s.parse::<u64>() else {
                    continue;
                };
                if cid > max_id {
                    max_id = cid;
                }
                let server_seq = if seq_s == "-" {
                    None
                } else {
                    seq_s.parse::<u64>().ok()
                };
                let attempts = att_s.parse::<u32>().unwrap_or(0);
                self.entries.push(OutboxQueuedMsg {
                    client_msg_id: cid,
                    account_id: unescape_queue_field(acct_s),
                    channel: unescape_queue_field(ch_s),
                    payload: unescape_queue_field(pay_s),
                    state: OutboxMsgState::from_tag(st_s),
                    server_seq,
                    attempts,
                });
            }
        }
        self.entries.sort_by_key(|e| e.client_msg_id);
        self.next_client_msg_id = header_next.max(max_id.saturating_add(1)).max(1);
    }

    pub fn save_to_vfs(&self) -> &'static str {
        let blob = self.serialize();
        let bytes = blob.as_bytes();
        let mut target = "RAMFS";
        if !self.disk_path.is_empty() && fs::is_disk_mounted() && !fs::is_disk_readonly() {
            if fs::write(&self.disk_path, bytes).is_ok() {
                target = "/disk";
            }
        }
        if !self.ram_path.is_empty() {
            let _ = fs::write(&self.ram_path, bytes);
        }
        target
    }

    /// Queues an outgoing message while offline with a strictly monotonic `client_msg_id` and persists to VFS.
    pub fn enqueue_offline(&mut self, account_id: &str, channel: &str, payload: &str) -> u64 {
        let cid = self.next_client_msg_id.max(1);
        self.next_client_msg_id = cid.saturating_add(1);
        self.entries.push(OutboxQueuedMsg {
            client_msg_id: cid,
            account_id: String::from(account_id.trim()),
            channel: String::from(channel.trim()),
            payload: String::from(payload),
            state: OutboxMsgState::QueuedOffline,
            server_seq: None,
            attempts: 0,
        });
        self.save_to_vfs();
        cid
    }

    pub fn entries(&self) -> &[OutboxQueuedMsg] {
        &self.entries
    }

    pub fn replayed_history(&self) -> &[ReplayedHistoryMsg] {
        &self.replayed_history
    }

    pub fn pending_count_for_account(&self, account_id: &str) -> usize {
        self.entries
            .iter()
            .filter(|e| e.account_id == account_id && e.state != OutboxMsgState::Delivered)
            .count()
    }

    /// Collects all undelivered messages for `account_id` in strict FIFO (`client_msg_id`) order,
    /// marks them `RetryingInFlight`, increments retry attempt counters, and persists to VFS.
    pub fn drain_fifo_for_reconnect(&mut self, account_id: &str) -> Vec<OutboxQueuedMsg> {
        let mut batch = Vec::new();
        let mut changed = false;
        for entry in &mut self.entries {
            if entry.account_id == account_id && entry.state != OutboxMsgState::Delivered {
                entry.state = OutboxMsgState::RetryingInFlight;
                entry.attempts = entry.attempts.saturating_add(1);
                batch.push(entry.clone());
                changed = true;
            }
        }
        if changed {
            self.save_to_vfs();
        }
        batch
    }

    /// Formats a queued message as a wire replay frame (`MSG_Q <client_msg_id> <channel> <payload>`).
    pub fn format_retry_wire_frame(msg: &OutboxQueuedMsg) -> String {
        format!("MSG_Q {} {} {}", msg.client_msg_id, msg.channel, msg.payload)
    }

    /// Processes server `ACK <client_msg_id> <server_seq>` and `SYNC_HIST seq=...` frames,
    /// updating delivery states, `account.last_acked_seq`, VFS persistence, and history replay deduplication.
    pub fn process_server_frame(
        &mut self,
        account: &mut ChatAuthAccount,
        frame: &str,
    ) -> SyncFrameOutcome {
        let trimmed = frame.trim();
        if let Some(rest) = trimmed.strip_prefix("ACK ") {
            let mut sp = rest.split_whitespace();
            let (Some(cid_s), Some(seq_s)) = (sp.next(), sp.next()) else {
                return SyncFrameOutcome::Unrecognized;
            };
            let (Ok(cid), Ok(srv_seq)) = (cid_s.parse::<u64>(), seq_s.parse::<u64>()) else {
                return SyncFrameOutcome::Unrecognized;
            };
            if srv_seq > account.last_acked_seq {
                account.last_acked_seq = srv_seq;
            }
            self.seen_history_seqs.insert(srv_seq);
            if let Some(item) = self.entries.iter_mut().find(|e| e.client_msg_id == cid) {
                item.state = OutboxMsgState::Delivered;
                item.server_seq = Some(srv_seq);
                self.save_to_vfs();
                return SyncFrameOutcome::AckDelivered {
                    client_msg_id: cid,
                    server_seq: srv_seq,
                };
            }
            self.save_to_vfs();
            return SyncFrameOutcome::AckUnknownId {
                client_msg_id: cid,
                server_seq: srv_seq,
            };
        }

        if let Some(rest) = trimmed.strip_prefix("SYNC_HIST ") {
            let Some(parsed) = parse_sync_hist_payload(rest) else {
                return SyncFrameOutcome::Unrecognized;
            };
            if !self.seen_history_seqs.insert(parsed.seq) {
                return SyncFrameOutcome::HistoryDuplicate(parsed.seq);
            }
            if parsed.seq > account.last_acked_seq {
                account.last_acked_seq = parsed.seq;
            }
            self.replayed_history.push(parsed.clone());
            self.save_to_vfs();
            return SyncFrameOutcome::HistoryApplied(parsed);
        }

        SyncFrameOutcome::Unrecognized
    }
}

fn parse_sync_hist_payload(rest: &str) -> Option<ReplayedHistoryMsg> {
    let trimmed = rest.trim();
    let after_seq = trimmed.strip_prefix("seq=")?;
    let mut sp = after_seq.splitn(2, char::is_whitespace);
    let seq = sp.next()?.trim().parse::<u64>().ok()?;
    let tail = sp.next().unwrap_or("").trim();
    if tail.is_empty() {
        return None;
    }

    // Key-value format: `channel=#world from=Alice text=Hello from replay`
    if tail.starts_with("channel=") {
        let after_ch = tail.strip_prefix("channel=")?;
        let (channel, rem1) = after_ch.split_once(char::is_whitespace)?;
        let rem1 = rem1.trim_start();
        if let Some(after_from) = rem1.strip_prefix("from=") {
            let (from_nick, rem2) = after_from.split_once(char::is_whitespace)?;
            let rem2 = rem2.trim_start();
            let text = rem2.strip_prefix("text=").unwrap_or(rem2);
            return Some(ReplayedHistoryMsg {
                seq,
                channel: String::from(channel),
                from_nick: String::from(from_nick),
                text: String::from(text),
            });
        }
    }

    // Positional format: `<channel> <from_nick> <text...>`
    let mut p = tail.splitn(3, char::is_whitespace);
    let channel = p.next()?.trim();
    let from_nick = p.next()?.trim();
    let text = p.next()?.trim();
    if channel.is_empty() || from_nick.is_empty() {
        return None;
    }
    Some(ReplayedHistoryMsg {
        seq,
        channel: String::from(channel),
        from_nick: String::from(from_nick),
        text: String::from(text),
    })
}

impl ChatApp {
    /// Returns the currently active authenticated chat account.
    pub fn active_account(&self) -> &ChatAuthAccount {
        let idx = self
            .active_account_idx
            .min(self.accounts.len().saturating_sub(1));
        &self.accounts[idx]
    }

    /// Returns all configured accounts in the multi-account switcher.
    #[allow(dead_code)]
    pub fn accounts(&self) -> &[ChatAuthAccount] {
        &self.accounts
    }

    /// Adds or updates an authenticated account in the switcher.
    pub fn upsert_account(&mut self, acct: ChatAuthAccount) {
        if let Some(slot) = self
            .accounts
            .iter_mut()
            .find(|a| a.account_id == acct.account_id)
        {
            *slot = acct;
        } else {
            self.accounts.push(acct);
        }
    }

    /// Switches the active account by `account_id` or `uin`; returns `true` when found.
    pub fn switch_account(&mut self, id_or_uin: &str) -> bool {
        if let Some(pos) = self
            .accounts
            .iter()
            .position(|a| a.account_id == id_or_uin || a.uin == id_or_uin)
        {
            self.active_account_idx = pos;
            true
        } else {
            false
        }
    }

    /// Cycles to the next configured account and returns its `"display_name (uin)"` summary.
    pub fn cycle_account(&mut self) -> String {
        if self.accounts.is_empty() {
            return String::from("(none)");
        }
        self.active_account_idx = (self.active_account_idx + 1) % self.accounts.len();
        let a = &self.accounts[self.active_account_idx];
        format!("{} ({})", a.display_name, a.uin)
    }

    /// Attempts FIFO retransmission of pending offline outbox messages for the active account.
    pub fn flush_offline_outbox(&mut self) -> usize {
        let acct_id = self.active_account().account_id.clone();
        let batch = self.outbox.drain_fifo_for_reconnect(&acct_id);
        let mut sent = 0usize;
        for msg in &batch {
            if chat::send_to_channel(&msg.channel, &msg.payload).is_ok() {
                sent += 1;
            }
        }
        sent
    }

    /// Feeds an inbound `ACK` or `SYNC_HIST` protocol frame into the active account and outbox.
    #[allow(dead_code)]
    pub fn ingest_sync_frame(&mut self, frame: &str) -> SyncFrameOutcome {
        let idx = self
            .active_account_idx
            .min(self.accounts.len().saturating_sub(1));
        let acct = &mut self.accounts[idx];
        self.outbox.process_server_frame(acct, frame)
    }
}

/// Wave 3 (`v80.0.0`) self-test for multi-account HMAC token sessions, VFS-backed offline outbox
/// FIFO queue/reconnect retry, `ACK <client_msg_id> <server_seq>`, and `SYNC_HIST seq=...` deduplication.
pub fn chat_sync_v80_selftest() -> bool {
    let secret = b"WMOS-V80-CHAT-HMAC-SECRET";
    let acct_alpha = ChatAuthAccount::new_authenticated("acct-alpha", "20001", "Lin Wei", secret, 42);
    let acct_beta = ChatAuthAccount::new_authenticated("acct-beta", "20002", "Zoe Alvarez", secret, 42);

    if !acct_alpha.verify_session_token(secret, 42)
        || acct_alpha.verify_session_token(secret, 43)
        || acct_alpha.verify_session_token(b"wrong-key", 42)
        || acct_alpha.hmac_session_token == acct_beta.hmac_session_token
        || !acct_alpha
            .format_auth_handshake()
            .starts_with("AUTH acct-alpha 20001 ")
    {
        return false;
    }

    // Multi-account switcher check on ChatApp
    let mut app = ChatApp::new();
    app.upsert_account(acct_alpha.clone());
    app.upsert_account(acct_beta.clone());
    if !app.switch_account("acct-alpha") || app.active_account().uin != "20001" {
        return false;
    }
    if !app.switch_account("20002") || app.active_account().account_id != "acct-beta" {
        return false;
    }
    let _ = app.cycle_account();

    // Persistent VFS-backed ChatOfflineOutbox round-trip using `/tmp/chat_outbox.q` (restoring any prior file)
    let prev_ram_file = fs::read(CHAT_OUTBOX_RAM_PATH);
    let mut outbox = ChatOfflineOutbox::with_paths("", CHAT_OUTBOX_RAM_PATH);

    let id1 = outbox.enqueue_offline("acct-alpha", "#world", "First offline message");
    let id2 = outbox.enqueue_offline("acct-alpha", "#world", "Second\tmessage\nwith newline");
    let id3 = outbox.enqueue_offline("acct-beta", "#lan-hall", "Beta account message");
    let id4 = outbox.enqueue_offline("acct-alpha", "20002", "Third alpha direct msg");

    if (id1, id2, id3, id4) != (1, 2, 3, 4)
        || outbox.pending_count_for_account("acct-alpha") != 3
        || outbox.pending_count_for_account("acct-beta") != 1
    {
        if let Some(prev) = prev_ram_file {
            let _ = fs::write(CHAT_OUTBOX_RAM_PATH, &prev);
        }
        return false;
    }

    // Reload from `/tmp/chat_outbox.q` in VFS and verify monotonic client_msg_id + exact FIFO order
    let mut reloaded = ChatOfflineOutbox::load_from_paths("", CHAT_OUTBOX_RAM_PATH);
    let fifo_alpha = reloaded.drain_fifo_for_reconnect("acct-alpha");
    if fifo_alpha.len() != 3
        || fifo_alpha[0].client_msg_id != 1
        || fifo_alpha[1].client_msg_id != 2
        || fifo_alpha[1].payload != "Second\tmessage\nwith newline"
        || fifo_alpha[2].client_msg_id != 4
        || ChatOfflineOutbox::format_retry_wire_frame(&fifo_alpha[0])
            != "MSG_Q 1 #world First offline message"
    {
        if let Some(prev) = prev_ram_file {
            let _ = fs::write(CHAT_OUTBOX_RAM_PATH, &prev);
        }
        return false;
    }

    // Process server ACKs out-of-order / sequentially and verify last_acked_seq + delivery state
    let mut live_alpha = acct_alpha;
    let ack1 = reloaded.process_server_frame(&mut live_alpha, "ACK 1 501");
    let ack2 = reloaded.process_server_frame(&mut live_alpha, "ACK 2 502");
    if ack1
        != (SyncFrameOutcome::AckDelivered {
            client_msg_id: 1,
            server_seq: 501,
        })
        || ack2
            != (SyncFrameOutcome::AckDelivered {
                client_msg_id: 2,
                server_seq: 502,
            })
        || live_alpha.last_acked_seq != 502
        || reloaded.pending_count_for_account("acct-alpha") != 1
    {
        if let Some(prev) = prev_ram_file {
            let _ = fs::write(CHAT_OUTBOX_RAM_PATH, &prev);
        }
        return false;
    }

    // Reconnect retry now only yields undelivered message #4
    let remaining = reloaded.drain_fifo_for_reconnect("acct-alpha");
    if remaining.len() != 1 || remaining[0].client_msg_id != 4 || remaining[0].attempts != 2 {
        if let Some(prev) = prev_ram_file {
            let _ = fs::write(CHAT_OUTBOX_RAM_PATH, &prev);
        }
        return false;
    }

    // Deduplicate incoming history replay frames `SYNC_HIST seq=...`
    let h1 = reloaded.process_server_frame(
        &mut live_alpha,
        "SYNC_HIST seq=503 channel=#world from=Zoe text=Welcome back online!",
    );
    let h1_dup = reloaded.process_server_frame(
        &mut live_alpha,
        "SYNC_HIST seq=503 channel=#world from=Zoe text=Welcome back online!",
    );
    let h_ack_dup = reloaded.process_server_frame(
        &mut live_alpha,
        "SYNC_HIST seq=502 channel=#world from=LinWei text=Already acked seq",
    );
    let h2 = reloaded.process_server_frame(
        &mut live_alpha,
        "SYNC_HIST seq=504 #world Craig Zero-float sync verified",
    );

    let hist_ok = matches!(h1, SyncFrameOutcome::HistoryApplied(_))
        && h1_dup == SyncFrameOutcome::HistoryDuplicate(503)
        && h_ack_dup == SyncFrameOutcome::HistoryDuplicate(502)
        && matches!(h2, SyncFrameOutcome::HistoryApplied(_))
        && reloaded.replayed_history().len() == 2
        && reloaded.replayed_history()[0].seq == 503
        && reloaded.replayed_history()[1].seq == 504
        && reloaded.replayed_history()[1].text == "Zero-float sync verified"
        && live_alpha.last_acked_seq == 504;

    // Verify VFS persistence after ACKs + history seqs
    let final_reloaded = ChatOfflineOutbox::load_from_paths("", CHAT_OUTBOX_RAM_PATH);
    let persist_ok = final_reloaded.pending_count_for_account("acct-alpha") == 1
        && final_reloaded.pending_count_for_account("acct-beta") == 1;

    match prev_ram_file {
        Some(prev) => {
            let _ = fs::write(CHAT_OUTBOX_RAM_PATH, &prev);
        }
        None => {
            let _ = fs::remove(CHAT_OUTBOX_RAM_PATH);
        }
    }

    hist_ok && persist_ok
}
