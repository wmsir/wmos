//! QQ-style macOS Sequoia LAN + WAN desktop chat client (`WMOS QQ`).

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use crate::drivers::keyboard::KeyEvent;
use crate::gfx::clipboard;
use crate::gfx::color::{self, Color, ThemePalette};
use crate::gfx::fb::Framebuffer;
use crate::gfx::{font, i18n, icons};
use crate::gfx::ui::{BORDER_W, Window};
use crate::net::chat::{
    self, ChatMessage, ChatSnapshot, DEFAULT_WAN_PORT, LAN_UDP_PORT, ROOM_LAN_HALL, ROOM_WAN_WORLD,
    TransportScope, UserStatus, WanState,
};

const RAIL_W: usize = 44;
const LIST_W: usize = 158;
const HEADER_H: usize = 36;
const WAN_BAR_H: usize = 30;
const COMPOSER_H: usize = 62;
const MAX_INPUT_BYTES: usize = 200;

#[derive(Clone, Copy, PartialEq, Eq)]
enum InputFocus {
    Message,
    WanServer,
}

#[derive(Clone)]
enum ClickTarget {
    CycleStatus,
    NavChat,
    NavLanScan,
    ToggleWanBar,
    SelectChannel(String),
    ScanLan,
    ToggleE2ee,
    ToggleWanConnect,
    FocusWanInput,
    FocusMsgInput,
    SendMessage,
    SendNudge,
    InsertChip(&'static str),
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
    focus: InputFocus,
    scroll_back: usize,
    status_hint: String,
    clicks: Vec<ClickRegion>,
}

impl ChatApp {
    pub fn new() -> Self {
        Self {
            active_channel: String::from(ROOM_LAN_HALL),
            input: String::new(),
            cursor: 0,
            wan_bar_open: false,
            wan_input: format!("10.0.2.2:{}", DEFAULT_WAN_PORT),
            wan_cursor: format!("10.0.2.2:{}", DEFAULT_WAN_PORT).len(),
            focus: InputFocus::Message,
            scroll_back: 0,
            status_hint: String::new(),
            clicks: Vec::new(),
        }
    }

    pub fn wants_keyboard(&self) -> bool {
        true
    }

    pub fn select_channel(&mut self, channel: &str) {
        self.active_channel = String::from(channel);
        self.scroll_back = 0;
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
        let text = String::from(self.input.trim());
        if text.is_empty() {
            return ChatAction::None;
        }
        self.input.clear();
        self.cursor = 0;
        self.scroll_back = 0;
        match chat::send_to_channel(&self.active_channel, &text) {
            Ok(()) => {
                self.status_hint.clear();
                ChatAction::None
            }
            Err(e) => {
                self.status_hint = String::from(e);
                ChatAction::Notify(
                    String::from(i18n::tr("WMOS QQ", "企鹅聊 QQ")),
                    String::from(e),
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
                self.status_hint = format!("WAN {}:{} ({}ms)", h, port, rtt);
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
        };

        match ev {
            KeyEvent::Enter => {
                let act = match self.focus {
                    InputFocus::Message => self.submit_message(),
                    InputFocus::WanServer => self.connect_wan_from_input(),
                };
                return (true, act);
            }
            KeyEvent::Escape => {
                if self.focus == InputFocus::WanServer {
                    self.focus = InputFocus::Message;
                    self.wan_bar_open = false;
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
            return (false, ChatAction::None);
        };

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
        }
    }

    pub fn render(&mut self, fb: &mut Framebuffer, win: &Window, pal: ThemePalette) {
        self.clicks.clear();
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
        let qq_blue = Color::rgb(10, 132, 255);
        let lan_green = Color::rgb(48, 209, 88);

        // 1. Left Avatar & Mode Rail
        fb.fill_rect(ox, oy, RAIL_W, ch, rail_bg);
        fb.fill_rect(ox + RAIL_W, oy, 1, ch, sep_col);

        let av_x = ox + 7;
        let av_y = oy + 10;
        icons::draw_icon_qq(fb, av_x, av_y, 30);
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

        let nav_items: [(&str, bool, ClickTarget); 3] = [
            (
                i18n::tr("Msg", "聊"),
                !self.wan_bar_open && self.active_channel != ROOM_LAN_HALL,
                ClickTarget::NavChat,
            ),
            (
                i18n::tr("LAN", "局"),
                !self.wan_bar_open && self.active_channel == ROOM_LAN_HALL,
                ClickTarget::NavLanScan,
            ),
            (
                i18n::tr("WAN", "网"),
                self.wan_bar_open,
                ClickTarget::ToggleWanBar,
            ),
        ];
        for (i, (lbl, active, target)) in nav_items.into_iter().enumerate() {
            let ny = oy + 54 + i * 38;
            let nx = ox + 6;
            let nw = RAIL_W - 12;
            let nh = 28usize;
            if active {
                fb.fill_rounded_rect(nx, ny, nw, nh, 7, qq_blue);
            } else {
                fb.fill_rounded_rect(nx, ny, nw, nh, 7, pal.surface_alt);
            }
            fb.draw_str_centered(
                nx,
                ny + 9,
                nw,
                lbl,
                if active { color::WHITE } else { pal.text_primary },
                None,
            );
            self.clicks.push(ClickRegion {
                x: nx,
                y: ny,
                w: nw,
                h: nh,
                target,
            });
        }

        // Bottom online status label on rail
        fb.draw_str_centered(
            ox + 2,
            oy + ch.saturating_sub(20),
            RAIL_W - 4,
            snap.my_status.label(zh),
            st_col,
            None,
        );

        // 2. Middle Contact & Group List Pane (responsive compact width on narrow phone/split panes)
        let list_x = ox + RAIL_W + 1;
        let max_list = if cw < 460 {
            112usize
        } else if cw < 560 {
            132usize
        } else {
            LIST_W
        };
        let list_w = max_list.min(cw.saturating_sub(RAIL_W + 180));
        fb.fill_rect(list_x, oy, list_w, ch, list_bg);
        fb.fill_rect(list_x + list_w, oy, 1, ch, sep_col);

        // User Profile Header
        fb.fill_rect(list_x, oy, list_w, HEADER_H, list_bg);
        fb.draw_hline(list_x, oy + HEADER_H - 1, list_w, sep_col);
        fb.draw_str_clipped(
            list_x + 8,
            oy + 6,
            list_w.saturating_sub(14),
            &snap.my_nick,
            pal.text_primary,
            None,
        );
        let uin_line = format!("QQ {}", snap.my_uin);
        fb.draw_str_clipped(
            list_x + 8,
            oy + 21,
            list_w.saturating_sub(14),
            &uin_line,
            pal.text_muted,
            None,
        );

        let mut cy = oy + HEADER_H + 6;
        // Pinned Channel 1: LAN Hall
        cy = self.draw_channel_row(
            fb,
            list_x + 5,
            cy,
            list_w.saturating_sub(10),
            ROOM_LAN_HALL,
            i18n::tr("LAN Hall", "局域网大厅"),
            "LAN",
            lan_green,
            &snap,
            pal,
            is_light,
        );
        // Pinned Channel 2: WAN World Hall
        let wan_badge_col = if snap.wan_state == WanState::Connected {
            qq_blue
        } else {
            pal.text_muted
        };
        cy = self.draw_channel_row(
            fb,
            list_x + 5,
            cy,
            list_w.saturating_sub(10),
            ROOM_WAN_WORLD,
            i18n::tr("WAN Plaza", "广域网广场"),
            "WAN",
            wan_badge_col,
            &snap,
            pal,
            is_light,
        );

        // Online Friends Header
        if cy + 16 < oy + ch {
            let hdr = if zh {
                format!("在线好友 ({})", snap.peers.len())
            } else {
                format!("Buddies ({})", snap.peers.len())
            };
            fb.draw_str_clipped(
                list_x + 8,
                cy + 3,
                list_w.saturating_sub(14),
                &hdr,
                pal.text_muted,
                None,
            );
            cy += 18;
        }

        // Dynamic LAN/WAN Peers
        for peer in &snap.peers {
            if cy + 36 > oy + ch.saturating_sub(4) {
                break;
            }
            let (tag, col) = match peer.scope {
                TransportScope::Lan => ("LAN", lan_green),
                _ => ("WAN", qq_blue),
            };
            cy = self.draw_channel_row(
                fb,
                list_x + 5,
                cy,
                list_w.saturating_sub(10),
                &peer.uin,
                &peer.nick,
                tag,
                col,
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

        let (ch_title, ch_sub, sub_col) = self.active_channel_meta(&snap, zh, lan_green, qq_blue, pal);

        // Right-aligned action buttons in Header
        let wan_btn_lbl = if snap.wan_state == WanState::Connected {
            i18n::tr("Disc", "断开")
        } else {
            i18n::tr("WAN", "连广域网")
        };
        let wan_btn_w = (font::text_width(wan_btn_lbl) + 14).max(46);
        let scan_btn_lbl = i18n::tr("Scan", "扫局域网");
        let scan_btn_w = (font::text_width(scan_btn_lbl) + 14).max(46);
        let e2ee_btn_lbl = if snap.e2ee_enabled { "E2EE" } else { "Plain" };
        let e2ee_btn_w = (font::text_width(e2ee_btn_lbl) + 12).max(42);

        let wan_btn_x = rx + rw.saturating_sub(wan_btn_w + 8);
        let scan_btn_x = wan_btn_x.saturating_sub(scan_btn_w + 6);
        let e2ee_btn_x = scan_btn_x.saturating_sub(e2ee_btn_w + 6);
        let btn_y = oy + 7;
        let btn_h = 22usize;

        let title_max_w = e2ee_btn_x.saturating_sub(rx + 14);
        fb.draw_str_clipped(rx + 10, oy + 6, title_max_w, &ch_title, pal.text_primary, None);
        fb.draw_str_clipped(rx + 10, oy + 21, title_max_w, &ch_sub, sub_col, None);

        // E2EE Toggle Pill
        let e2ee_bg = if snap.e2ee_enabled {
            Color::rgb(16, 138, 86)
        } else {
            pal.surface_alt
        };
        let e2ee_fg = if snap.e2ee_enabled { color::WHITE } else { pal.text_muted };
        fb.fill_rounded_rect(e2ee_btn_x, btn_y, e2ee_btn_w, btn_h, 6, e2ee_bg);
        if !snap.e2ee_enabled {
            fb.draw_rounded_rect_outline(e2ee_btn_x, btn_y, e2ee_btn_w, btn_h, 6, sep_col);
        }
        fb.draw_str_centered(e2ee_btn_x, btn_y + 6, e2ee_btn_w, e2ee_btn_lbl, e2ee_fg, None);
        self.clicks.push(ClickRegion {
            x: e2ee_btn_x,
            y: btn_y,
            w: e2ee_btn_w,
            h: btn_h,
            target: ClickTarget::ToggleE2ee,
        });

        // Scan LAN button
        fb.fill_rounded_rect(scan_btn_x, btn_y, scan_btn_w, btn_h, 6, pal.surface_alt);
        fb.draw_rounded_rect_outline(scan_btn_x, btn_y, scan_btn_w, btn_h, 6, sep_col);
        fb.draw_str_centered(scan_btn_x, btn_y + 6, scan_btn_w, scan_btn_lbl, pal.text_primary, None);
        self.clicks.push(ClickRegion {
            x: scan_btn_x,
            y: btn_y,
            w: scan_btn_w,
            h: btn_h,
            target: ClickTarget::ScanLan,
        });

        // Connect / Disconnect WAN button
        let wan_bg = if snap.wan_state == WanState::Connected {
            Color::rgb(215, 58, 73)
        } else {
            qq_blue
        };
        fb.fill_rounded_rect(wan_btn_x, btn_y, wan_btn_w, btn_h, 6, wan_bg);
        fb.draw_str_centered(wan_btn_x, btn_y + 6, wan_btn_w, wan_btn_lbl, color::WHITE, None);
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
            let lbl_w = font::text_width(lbl);
            fb.draw_str(rx + 8, feed_y + 9, lbl, pal.text_muted, None);

            let box_x = rx + 12 + lbl_w;
            let go_w = 48usize;
            let box_w = rw.saturating_sub(lbl_w + go_w + 26).max(60);
            let box_y = feed_y + 4;
            let box_h = 22usize;
            let box_bg = if is_light { color::WHITE } else { Color::rgb(20, 22, 28) };
            let box_bdr = if self.focus == InputFocus::WanServer { qq_blue } else { sep_col };
            fb.fill_rounded_rect(box_x, box_y, box_w, box_h, 5, box_bg);
            fb.draw_rounded_rect_outline(box_x, box_y, box_w, box_h, 5, box_bdr);
            fb.draw_str_clipped(
                box_x + 6,
                box_y + 6,
                box_w.saturating_sub(12),
                &self.wan_input,
                pal.text_primary,
                None,
            );
            if self.focus == InputFocus::WanServer {
                let cx = box_x + 6 + font::text_width(&self.wan_input[..self.wan_cursor.min(self.wan_input.len())]);
                if cx + 2 < box_x + box_w - 4 {
                    fb.fill_rect(cx, box_y + 4, 2, 13, qq_blue);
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
            fb.fill_rounded_rect(go_x, box_y, go_w, box_h, 5, qq_blue);
            fb.draw_str_centered(go_x, box_y + 6, go_w, i18n::tr("Join", "连接"), color::WHITE, None);
            self.clicks.push(ClickRegion {
                x: go_x,
                y: box_y,
                w: go_w,
                h: box_h,
                target: ClickTarget::ToggleWanConnect,
            });
            feed_y += WAN_BAR_H;
        }

        // Scrollable Message Bubble Feed
        let composer_y = oy + ch.saturating_sub(COMPOSER_H);
        let feed_h = composer_y.saturating_sub(feed_y);
        self.render_message_feed(fb, rx, feed_y, rw, feed_h, &snap, pal, is_light, qq_blue, lan_green);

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
            let cw_chip = (font::text_width(lbl) + 10).max(28);
            if cx_chip + cw_chip + 60 > rx + rw {
                break;
            }
            fb.fill_rounded_rect(cx_chip, chip_y, cw_chip, 18, 5, pal.surface_alt);
            fb.draw_str_centered(cx_chip, chip_y + 4, cw_chip, lbl, pal.text_primary, None);
            self.clicks.push(ClickRegion {
                x: cx_chip,
                y: chip_y,
                w: cw_chip,
                h: 18,
                target: ClickTarget::InsertChip(insert),
            });
            cx_chip += cw_chip + 5;
        }

        // QQ Nudge button
        let nudge_lbl = i18n::tr("Nudge", "震动");
        let nudge_w = (font::text_width(nudge_lbl) + 12).max(40);
        if cx_chip + nudge_w + 8 <= rx + rw {
            fb.fill_rounded_rect(cx_chip, chip_y, nudge_w, 18, 5, Color::rgb(184, 114, 20));
            fb.draw_str_centered(cx_chip, chip_y + 4, nudge_w, nudge_lbl, color::WHITE, None);
            self.clicks.push(ClickRegion {
                x: cx_chip,
                y: chip_y,
                w: nudge_w,
                h: 18,
                target: ClickTarget::SendNudge,
            });
            cx_chip += nudge_w + 8;
        }

        if !self.status_hint.is_empty() && cx_chip + 30 < rx + rw {
            fb.draw_str_clipped(
                cx_chip,
                chip_y + 4,
                (rx + rw).saturating_sub(cx_chip + 8),
                &self.status_hint,
                color::TERM_AMBER,
                None,
            );
        }

        // Message Input Box + Send Button
        let inp_y = composer_y + 26;
        let inp_h = 28usize;
        let send_w = 54usize;
        let inp_w = rw.saturating_sub(send_w + 22).max(60);
        let inp_x = rx + 8;
        let inp_bg = if is_light { color::WHITE } else { Color::rgb(20, 22, 28) };
        let inp_bdr = if self.focus == InputFocus::Message { qq_blue } else { sep_col };
        fb.fill_rounded_rect(inp_x, inp_y, inp_w, inp_h, 7, inp_bg);
        fb.draw_rounded_rect_outline(inp_x, inp_y, inp_w, inp_h, 7, inp_bdr);

        if self.input.is_empty() {
            let ph = i18n::tr("Type message and press Enter...", "输入消息并按回车发送...");
            fb.draw_str_clipped(inp_x + 8, inp_y + 9, inp_w.saturating_sub(14), ph, pal.text_muted, None);
        } else {
            let avail_chars = inp_w.saturating_sub(18) / 8;
            let start = self.input.len().saturating_sub(avail_chars.max(1));
            let visible = &self.input[start..];
            fb.draw_str_clipped(inp_x + 8, inp_y + 9, inp_w.saturating_sub(16), visible, pal.text_primary, None);
            if self.focus == InputFocus::Message {
                let rel_cur = self.cursor.saturating_sub(start).min(visible.len());
                let caret_x = inp_x + 8 + font::text_width(&visible[..rel_cur]);
                if caret_x + 2 < inp_x + inp_w - 4 {
                    fb.fill_rect(caret_x, inp_y + 6, 2, 15, qq_blue);
                }
            }
        }
        if self.input.is_empty() && self.focus == InputFocus::Message {
            fb.fill_rect(inp_x + 8, inp_y + 6, 2, 15, qq_blue);
        }
        self.clicks.push(ClickRegion {
            x: inp_x,
            y: inp_y,
            w: inp_w,
            h: inp_h,
            target: ClickTarget::FocusMsgInput,
        });

        let send_x = inp_x + inp_w + 6;
        fb.fill_rounded_rect(send_x, inp_y, send_w, inp_h, 7, qq_blue);
        fb.draw_str_centered(send_x, inp_y + 9, send_w, i18n::tr("Send", "发送"), color::WHITE, None);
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
        snap: &ChatSnapshot,
        pal: ThemePalette,
        is_light: bool,
    ) -> usize {
        let row_h = 34usize;
        let selected = self.active_channel == ch_id;
        let bg = if selected {
            Color::rgb(10, 132, 255)
        } else if is_light {
            Color::rgb(234, 238, 246)
        } else {
            Color::rgb(35, 38, 48)
        };
        fb.fill_rounded_rect(x, y, w, row_h, 7, bg);

        // Colored initial avatar dot
        let av_cx2 = (x + 15) as isize * 2;
        let av_cy2 = (y + row_h / 2) as isize * 2;
        fb.draw_circle_aa(av_cx2, av_cy2, 19, badge_col);
        let init_ch = title.chars().next().unwrap_or('Q');
        let mut init_buf = [0u8; 4];
        let init_s = init_ch.encode_utf8(&mut init_buf);
        fb.draw_str_centered(x + 6, y + 11, 18, init_s, color::WHITE, None);

        let unread = snap
            .unread
            .iter()
            .find(|(c, _)| c == ch_id)
            .map_or(0, |(_, n)| *n);

        let badge_w = 28usize;
        let text_max_w = w.saturating_sub(32 + badge_w + 10);
        let fg = if selected { color::WHITE } else { pal.text_primary };
        let sub_fg = if selected {
            Color::rgb(220, 236, 255)
        } else {
            pal.text_muted
        };
        fb.draw_str_clipped(x + 30, y + 6, text_max_w, title, fg, None);
        fb.draw_str_clipped(x + 30, y + 20, text_max_w, ch_id, sub_fg, None);

        // Right pill: unread red badge or LAN/WAN scope tag
        let pill_x = x + w.saturating_sub(badge_w + 4);
        if unread > 0 {
            let num_s = if unread > 99 {
                String::from("99+")
            } else {
                format!("{}", unread)
            };
            fb.fill_rounded_rect(pill_x, y + 9, badge_w, 16, 8, Color::rgb(255, 69, 58));
            fb.draw_str_centered(pill_x, y + 13, badge_w, &num_s, color::WHITE, None);
        } else {
            let pill_bg = if selected {
                Color::rgb(48, 156, 255)
            } else {
                pal.surface_alt
            };
            fb.fill_rounded_rect(pill_x, y + 10, badge_w, 14, 4, pill_bg);
            fb.draw_str_centered(
                pill_x,
                y + 13,
                badge_w,
                badge,
                if selected { color::WHITE } else { badge_col },
                None,
            );
        }

        self.clicks.push(ClickRegion {
            x,
            y,
            w,
            h: row_h,
            target: ClickTarget::SelectChannel(String::from(ch_id)),
        });
        y + row_h + 4
    }

    fn active_channel_meta(
        &self,
        snap: &ChatSnapshot,
        zh: bool,
        lan_green: Color,
        qq_blue: Color,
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
                    qq_blue,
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
                _ => (format!("WAN Relay {}:{}", snap.wan_host, snap.wan_port), qq_blue),
            };
            (title, sub, col)
        } else {
            (self.active_channel.clone(), String::from("WMOS QQ"), pal.text_muted)
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn render_message_feed(
        &self,
        fb: &mut Framebuffer,
        x: usize,
        y: usize,
        w: usize,
        h: usize,
        snap: &ChatSnapshot,
        pal: ThemePalette,
        is_light: bool,
        qq_blue: Color,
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

        let bubble_max_w = ((w * 72) / 100).clamp(110, w.saturating_sub(36));
        let max_chars = (bubble_max_w.saturating_sub(18) / 8).max(12);

        struct RenderedItem<'a> {
            msg: &'a ChatMessage,
            lines: Vec<String>,
            item_h: usize,
            bubble_w: usize,
        }

        let mut items: Vec<RenderedItem<'_>> = Vec::with_capacity(msgs.len());
        let mut total_h = 8usize;

        for m in msgs {
            let lines = wrap_text(&m.text, max_chars);
            let max_line_px = lines
                .iter()
                .map(|l| font::text_width(l))
                .max()
                .unwrap_or(24);
            let bw = (max_line_px + 18).min(bubble_max_w).max(48);
            let ih = if m.scope == TransportScope::System || m.is_nudge {
                lines.len() * 14 + 14
            } else {
                14 + lines.len() * 15 + 14
            };
            total_h += ih + 6;
            items.push(RenderedItem {
                msg: m,
                lines,
                item_h: ih,
                bubble_w: bw,
            });
        }

        let max_scroll = total_h.saturating_sub(h);
        let eff_scroll = self.scroll_back.min(max_scroll);
        let view_top = max_scroll.saturating_sub(eff_scroll);
        let view_bottom = view_top + h;

        let mut cur_y = 6usize;
        for it in &items {
            let item_top = cur_y;
            let item_bot = cur_y + it.item_h;
            cur_y = item_bot + 6;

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
                let pill_w = (it.bubble_w + 16).min(w.saturating_sub(24));
                let pill_x = x + (w.saturating_sub(pill_w)) / 2;
                let pill_bg = if m.is_nudge {
                    Color::rgb(168, 102, 18)
                } else if is_light {
                    Color::rgb(226, 232, 242)
                } else {
                    Color::rgb(42, 46, 58)
                };
                let pill_fg = if m.is_nudge { color::WHITE } else { pal.text_muted };
                fb.fill_rounded_rect(pill_x, draw_y + 2, pill_w, it.item_h.saturating_sub(4), 8, pill_bg);
                for (li, line) in it.lines.iter().enumerate() {
                    fb.draw_str_centered(
                        pill_x + 4,
                        draw_y + 6 + li * 14,
                        pill_w.saturating_sub(8),
                        line,
                        pill_fg,
                        None,
                    );
                }
            } else if m.is_self {
                let meta = if m.encrypted {
                    format!("[E2EE] {} {:02}:{:02}", m.from_nick, m.hh, m.mm)
                } else {
                    format!("{} {:02}:{:02}", m.from_nick, m.hh, m.mm)
                };
                let meta_w = font::text_width(&meta);
                let meta_x = (x + w).saturating_sub(meta_w + 12);
                fb.draw_str(
                    meta_x,
                    draw_y,
                    &meta,
                    if m.encrypted { lan_green } else { pal.text_muted },
                    None,
                );

                let bx = (x + w).saturating_sub(it.bubble_w + 10);
                let by = draw_y + 13;
                let bh = it.lines.len() * 15 + 10;
                fb.fill_rounded_rect(bx, by, it.bubble_w, bh, 9, qq_blue);
                for (li, line) in it.lines.iter().enumerate() {
                    fb.draw_str_clipped(
                        bx + 9,
                        by + 6 + li * 15,
                        it.bubble_w.saturating_sub(14),
                        line,
                        color::WHITE,
                        None,
                    );
                }
            } else {
                let tag = if m.scope == TransportScope::Lan { "[LAN]" } else { "[WAN]" };
                let meta = if m.encrypted {
                    format!("{} {} [E2EE] {:02}:{:02}", m.from_nick, tag, m.hh, m.mm)
                } else {
                    format!("{} {} {:02}:{:02}", m.from_nick, tag, m.hh, m.mm)
                };
                let dot_col = if m.encrypted {
                    Color::rgb(16, 185, 129)
                } else if m.scope == TransportScope::Lan {
                    lan_green
                } else {
                    qq_blue
                };
                fb.draw_circle_aa((x + 14) as isize * 2, (draw_y + 22) as isize * 2, 10, dot_col);
                fb.draw_str_clipped(
                    x + 26,
                    draw_y,
                    w.saturating_sub(36),
                    &meta,
                    if m.encrypted { lan_green } else { pal.text_muted },
                    None,
                );

                let bx = x + 26;
                let by = draw_y + 13;
                let bh = it.lines.len() * 15 + 10;
                let bbg = if is_light {
                    Color::rgb(232, 236, 244)
                } else {
                    Color::rgb(44, 48, 60)
                };
                fb.fill_rounded_rect(bx, by, it.bubble_w, bh, 9, bbg);
                for (li, line) in it.lines.iter().enumerate() {
                    fb.draw_str_clipped(
                        bx + 9,
                        by + 6 + li * 15,
                        it.bubble_w.saturating_sub(14),
                        line,
                        pal.text_primary,
                        None,
                    );
                }
            }
        }
    }
}

fn status_color(st: UserStatus) -> Color {
    match st {
        UserStatus::Online => Color::rgb(48, 209, 88),
        UserStatus::Busy => Color::rgb(255, 69, 58),
        UserStatus::Away => Color::rgb(255, 214, 10),
    }
}

fn wrap_text(s: &str, max_cols: usize) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut cols = 0usize;
    for ch in s.chars() {
        let w = if ch.is_ascii() { 1 } else { 2 };
        if cols + w > max_cols && !cur.is_empty() {
            out.push(cur);
            cur = String::new();
            cols = 0;
        }
        cur.push(ch);
        cols += w;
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
