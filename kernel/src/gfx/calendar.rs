//! Native Apple-style Calendar, Persistent Reminders (`/disk/reminders.cfg`) & Live Focus Timer.
//!
//! Pure integer `#![no_std]` Gregorian calendar math, Global Chinese Pinyin IME input support,
//! live integration with the iOS 18 Smart Stack widget, Notification Center, and Dynamic Island.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::arch::asm;
use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicBool, Ordering};

use crate::arch::{cpu, pit, rtc};
use crate::drivers::keyboard::KeyEvent;
use crate::fs;
use crate::gfx::clipboard;
use crate::gfx::color::{self, Color, ThemePalette};
use crate::gfx::fb::Framebuffer;
use crate::gfx::ui::{BORDER_W, Window};
use crate::gfx::{font, i18n};
use crate::serial_println;

const REMINDERS_DISK_PATH: &str = "disk/reminders.cfg";
const MAX_REMINDERS: usize = 32;

#[derive(Clone)]
pub struct ReminderItem {
    pub id: u32,
    pub year: u16,
    pub month: u8,
    pub day: u8,
    pub title: String,
    pub done: bool,
}

struct CalendarShared {
    next_id: u32,
    items: Vec<ReminderItem>,
    timer_total_secs: u32,
    timer_rem_secs: u32,
    timer_running: bool,
    timer_last_tick: u64,
    timer_label: String,
    dirty: bool,
}

impl CalendarShared {
    fn new() -> Self {
        let dt = rtc::read();
        Self {
            next_id: 3,
            items: alloc::vec![
                ReminderItem {
                    id: 1,
                    year: dt.year,
                    month: dt.month,
                    day: dt.day,
                    title: String::from("WMOS v31 WebPKI 与多桌面联调"),
                    done: false,
                },
                ReminderItem {
                    id: 2,
                    year: dt.year,
                    month: dt.month,
                    day: dt.day,
                    title: String::from("晚间 25 分钟番茄专注"),
                    done: false,
                },
            ],
            timer_total_secs: 25 * 60,
            timer_rem_secs: 25 * 60,
            timer_running: false,
            timer_last_tick: 0,
            timer_label: String::from("Focus"),
            dirty: false,
        }
    }
}

struct CalLock {
    locked: AtomicBool,
    inner: UnsafeCell<Option<CalendarShared>>,
}

unsafe impl Sync for CalLock {}

static CAL: CalLock = CalLock {
    locked: AtomicBool::new(false),
    inner: UnsafeCell::new(None),
};

struct Guard<'a> {
    lock: &'a CalLock,
    saved_if: bool,
}

impl<'a> Guard<'a> {
    fn acquire(lock: &'a CalLock) -> Self {
        let rflags: u64;
        unsafe {
            asm!("pushfq", "pop {}", out(reg) rflags, options(nomem, preserves_flags));
        }
        let saved_if = (rflags & 0x200) != 0;
        cpu::cli();
        while lock
            .locked
            .compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            core::hint::spin_loop();
        }
        Self { lock, saved_if }
    }

    fn state_mut(&mut self) -> &mut CalendarShared {
        let slot = unsafe { &mut *self.lock.inner.get() };
        slot.get_or_insert_with(CalendarShared::new)
    }
}

impl Drop for Guard<'_> {
    fn drop(&mut self) {
        self.lock.locked.store(false, Ordering::Release);
        if self.saved_if {
            cpu::sti();
        }
    }
}

pub const fn is_leap_year(year: u16) -> bool {
    (year % 4 == 0 && year % 100 != 0) || (year % 400 == 0)
}

pub const fn days_in_month(year: u16, month: u8) -> u8 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if is_leap_year(year) {
                29
            } else {
                28
            }
        }
        _ => 30,
    }
}

/// Tomohiko Sakamoto's pure-integer algorithm: returns `0 = Sunday .. 6 = Saturday`.
pub const fn weekday_sun0(year: u16, month: u8, day: u8) -> u8 {
    const T: [u16; 12] = [0, 3, 2, 5, 0, 3, 5, 1, 4, 6, 2, 4];
    let m = if month >= 1 && month <= 12 {
        month as usize
    } else {
        1
    };
    let y = if m < 3 {
        year.saturating_sub(1) as u32
    } else {
        year as u32
    };
    ((y + y / 4 - y / 100 + y / 400 + T[m - 1] as u32 + day as u32) % 7) as u8
}

fn serialize_reminders(items: &[ReminderItem]) -> String {
    let mut out = String::new();
    for it in items {
        let clean: String = it
            .title
            .chars()
            .map(|c| if c == '\n' || c == '\r' || c == '|' { ' ' } else { c })
            .collect();
        let flag = if it.done { 1u8 } else { 0u8 };
        out.push_str(&format!(
            "{}|{:04}-{:02}-{:02}|{}|{}\n",
            it.id, it.year, it.month, it.day, flag, clean
        ));
    }
    out
}

fn save_to_disk_unlocked(items: &[ReminderItem]) {
    if !fs::is_disk_mounted() || fs::is_disk_readonly() {
        return;
    }
    let body = serialize_reminders(items);
    let _ = fs::write(REMINDERS_DISK_PATH, body.as_bytes());
}

/// Loads persisted reminders from `/disk/reminders.cfg` if present.
pub fn init_from_disk() {
    let mut loaded: Vec<ReminderItem> = Vec::new();
    let mut max_id = 0u32;
    if let Some(text) = fs::read_to_string(REMINDERS_DISK_PATH) {
        for line in text.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                continue;
            }
            let mut parts = trimmed.splitn(4, '|');
            let Some(id_s) = parts.next() else { continue };
            let Some(date_s) = parts.next() else { continue };
            let Some(done_s) = parts.next() else { continue };
            let Some(title) = parts.next() else { continue };
            let id = id_s.parse::<u32>().unwrap_or(0);
            let mut dp = date_s.split('-');
            let year = dp.next().and_then(|s| s.parse::<u16>().ok()).unwrap_or(2026);
            let month = dp.next().and_then(|s| s.parse::<u8>().ok()).unwrap_or(1).clamp(1, 12);
            let day = dp.next().and_then(|s| s.parse::<u8>().ok()).unwrap_or(1).clamp(1, 31);
            let done = done_s == "1" || done_s.eq_ignore_ascii_case("true");
            if id > max_id {
                max_id = id;
            }
            if loaded.len() < MAX_REMINDERS {
                loaded.push(ReminderItem {
                    id: id.max(1),
                    year,
                    month,
                    day,
                    title: String::from(title.trim()),
                    done,
                });
            }
        }
    }

    let mut g = Guard::acquire(&CAL);
    let st = g.state_mut();
    if !loaded.is_empty() {
        st.items = loaded;
        st.next_id = max_id.saturating_add(1).max(1);
    }
    serial_println!("[wmos] calendar ok reminders={}", st.items.len());
}

pub fn list_reminders() -> Vec<ReminderItem> {
    let mut g = Guard::acquire(&CAL);
    g.state_mut().items.clone()
}

pub fn pending_count() -> usize {
    let mut g = Guard::acquire(&CAL);
    g.state_mut().items.iter().filter(|it| !it.done).count()
}

pub fn next_upcoming_summary() -> Option<String> {
    let mut g = Guard::acquire(&CAL);
    g.state_mut()
        .items
        .iter()
        .find(|it| !it.done)
        .map(|it| it.title.clone())
}

pub fn add_reminder(year: u16, month: u8, day: u8, title: &str) -> Result<u32, &'static str> {
    let clean = title.trim();
    if clean.is_empty() {
        return Err("Reminder text is empty");
    }
    let (id, snapshot) = {
        let mut g = Guard::acquire(&CAL);
        let st = g.state_mut();
        if st.items.len() >= MAX_REMINDERS {
            return Err("Reminder list full (max 32)");
        }
        let id = st.next_id;
        st.next_id = st.next_id.saturating_add(1);
        st.items.push(ReminderItem {
            id,
            year,
            month: month.clamp(1, 12),
            day: day.clamp(1, days_in_month(year, month.clamp(1, 12))),
            title: String::from(clean),
            done: false,
        });
        st.dirty = true;
        (id, st.items.clone())
    };
    save_to_disk_unlocked(&snapshot);
    serial_println!(
        "[wmos] reminder add ok id={} date={:04}-{:02}-{:02}",
        id,
        year,
        month,
        day
    );
    Ok(id)
}

pub fn toggle_reminder_by_id(id: u32) -> Option<bool> {
    let (new_done, snapshot) = {
        let mut g = Guard::acquire(&CAL);
        let st = g.state_mut();
        let item = st.items.iter_mut().find(|it| it.id == id)?;
        item.done = !item.done;
        st.dirty = true;
        (item.done, st.items.clone())
    };
    save_to_disk_unlocked(&snapshot);
    serial_println!("[wmos] reminder toggle id={} done={}", id, new_done);
    Some(new_done)
}

pub fn delete_reminder_by_id(id: u32) -> bool {
    let (removed, snapshot) = {
        let mut g = Guard::acquire(&CAL);
        let st = g.state_mut();
        let before = st.items.len();
        st.items.retain(|it| it.id != id);
        let rem = st.items.len() < before;
        if rem {
            st.dirty = true;
        }
        (rem, st.items.clone())
    };
    if removed {
        save_to_disk_unlocked(&snapshot);
        serial_println!("[wmos] reminder del ok id={}", id);
    }
    removed
}

pub fn timer_start(secs: u32, label: &str) {
    let secs = secs.clamp(5, 99 * 60);
    let now = pit::ticks();
    {
        let mut g = Guard::acquire(&CAL);
        let st = g.state_mut();
        st.timer_total_secs = secs;
        st.timer_rem_secs = secs;
        st.timer_running = true;
        st.timer_last_tick = now;
        st.timer_label = if label.trim().is_empty() {
            String::from("Focus")
        } else {
            String::from(label.trim())
        };
        st.dirty = true;
    }
    serial_println!("[wmos] timer start secs={}", secs);
}

pub fn timer_toggle() -> bool {
    let now = pit::ticks();
    let running = {
        let mut g = Guard::acquire(&CAL);
        let st = g.state_mut();
        if st.timer_rem_secs == 0 {
            st.timer_rem_secs = st.timer_total_secs.max(60);
        }
        st.timer_running = !st.timer_running;
        st.timer_last_tick = now;
        st.dirty = true;
        st.timer_running
    };
    serial_println!("[wmos] timer running={}", running);
    running
}

pub fn timer_stop() {
    {
        let mut g = Guard::acquire(&CAL);
        let st = g.state_mut();
        st.timer_running = false;
        st.timer_rem_secs = st.timer_total_secs;
        st.dirty = true;
    }
    serial_println!("[wmos] timer stop");
}

/// Advances the live Focus Timer on desktop ticks. Returns `(changed, just_finished)`.
pub fn timer_poll_tick() -> (bool, bool) {
    let now = pit::ticks();
    let mut g = Guard::acquire(&CAL);
    let st = g.state_mut();
    if !st.timer_running {
        return (false, false);
    }
    if now.wrapping_sub(st.timer_last_tick) < pit::HZ {
        return (false, false);
    }
    st.timer_last_tick = now;
    if st.timer_rem_secs > 1 {
        st.timer_rem_secs -= 1;
        st.dirty = true;
        (true, false)
    } else {
        st.timer_rem_secs = 0;
        st.timer_running = false;
        st.dirty = true;
        serial_println!("[wmos] timer done");
        (true, true)
    }
}

/// Returns `(formatted_mm_ss, is_running, remaining_secs, total_secs)` when a timer is active or running.
pub fn live_timer_state() -> (String, bool, u32, u32) {
    let mut g = Guard::acquire(&CAL);
    let st = g.state_mut();
    let m = st.timer_rem_secs / 60;
    let s = st.timer_rem_secs % 60;
    (
        format!("{:02}:{:02}", m, s),
        st.timer_running,
        st.timer_rem_secs,
        st.timer_total_secs.max(1),
    )
}

pub fn take_dirty() -> bool {
    let mut g = Guard::acquire(&CAL);
    let st = g.state_mut();
    let d = st.dirty;
    st.dirty = false;
    d
}

pub struct CalendarApp {
    view_year: u16,
    view_month: u8,
    selected_day: u8,
    input_buf: String,
    input_focused: bool,
    status: String,
}

impl CalendarApp {
    pub fn new() -> Self {
        let dt = rtc::read();
        Self {
            view_year: dt.year,
            view_month: dt.month.clamp(1, 12),
            selected_day: dt.day.clamp(1, 31),
            input_buf: String::new(),
            input_focused: true,
            status: String::new(),
        }
    }

    pub fn insert_text(&mut self, text: &str) -> bool {
        if text.is_empty() {
            return false;
        }
        self.input_focused = true;
        for ch in text.chars() {
            if ch != '\r' && ch != '\n' && self.input_buf.len() + ch.len_utf8() <= 96 {
                self.input_buf.push(ch);
            }
        }
        true
    }

    fn commit_input(&mut self) {
        if self.input_buf.trim().is_empty() {
            return;
        }
        let text = self.input_buf.clone();
        match add_reminder(self.view_year, self.view_month, self.selected_day, &text) {
            Ok(_) => {
                self.input_buf.clear();
                self.status = String::from(i18n::tr("Added reminder", "已添加提醒事项"));
            }
            Err(e) => {
                self.status = String::from(e);
            }
        }
    }

    pub fn handle_key(&mut self, ev: KeyEvent) -> bool {
        match ev {
            KeyEvent::Ctrl(b'v') | KeyEvent::Ctrl(b'V') => {
                let clip = clipboard::get();
                self.insert_text(&clip)
            }
            KeyEvent::Enter => {
                self.commit_input();
                true
            }
            KeyEvent::Backspace | KeyEvent::Delete => {
                self.input_buf.pop();
                true
            }
            KeyEvent::Char(b) if (0x20..=0x7E).contains(&b) => {
                self.input_focused = true;
                if self.input_buf.len() < 96 {
                    self.input_buf.push(b as char);
                }
                true
            }
            _ => false,
        }
    }

    fn shift_month(&mut self, delta: i32) {
        let mut y = self.view_year as i32;
        let mut m = self.view_month as i32 + delta;
        if m < 1 {
            m = 12;
            y = (y - 1).max(1970);
        } else if m > 12 {
            m = 1;
            y = (y + 1).min(2099);
        }
        self.view_year = y as u16;
        self.view_month = m as u8;
        let max_d = days_in_month(self.view_year, self.view_month);
        if self.selected_day > max_d {
            self.selected_day = max_d;
        }
    }

    pub fn handle_click(&mut self, win: &Window, mx: usize, my: usize) -> bool {
        let (ox, oy) = win.client_origin();
        let cw = win.w.saturating_sub(BORDER_W * 2);
        let ch = (win.y + win.h).saturating_sub(oy + BORDER_W);
        if mx < ox || mx >= ox + cw || my < oy || my >= oy + ch {
            return false;
        }
        let wide = cw >= 460;
        let left_w = if wide { (cw * 48) / 100 } else { cw };

        // Header bar (< Today >)
        if my >= oy + 6 && my < oy + 28 && mx < ox + left_w {
            if mx >= ox + 8 && mx < ox + 30 {
                self.shift_month(-1);
                return true;
            }
            if mx >= ox + left_w.saturating_sub(32) && mx < ox + left_w.saturating_sub(8) {
                self.shift_month(1);
                return true;
            }
            if mx >= ox + left_w.saturating_sub(82) && mx < ox + left_w.saturating_sub(36) {
                let dt = rtc::read();
                self.view_year = dt.year;
                self.view_month = dt.month.clamp(1, 12);
                self.selected_day = dt.day.clamp(1, 31);
                return true;
            }
        }

        // Calendar grid cell clicks
        let gx = ox + 10;
        let gy = oy + 50;
        let gw = left_w.saturating_sub(20);
        let cell_w = (gw / 7).max(20);
        let cell_h = if wide { 24usize } else { 20usize };
        let grid_h = cell_h * 6;
        if mx >= gx && mx < gx + cell_w * 7 && my >= gy && my < gy + grid_h {
            let col = (mx - gx) / cell_w;
            let row = (my - gy) / cell_h;
            let first_wd = weekday_sun0(self.view_year, self.view_month, 1) as usize;
            let slot = row * 7 + col;
            let max_d = days_in_month(self.view_year, self.view_month) as usize;
            if slot >= first_wd && slot < first_wd + max_d {
                self.selected_day = (slot - first_wd + 1) as u8;
                return true;
            }
        }

        // Focus timer controls (below calendar grid on left pane)
        let ty = gy + grid_h + 10;
        if wide && my >= ty + 34 && my < ty + 56 && mx >= ox + 12 && mx < ox + left_w - 12 {
            let rel_x = mx - (ox + 12);
            let bw = (left_w.saturating_sub(36)) / 4;
            let idx = (rel_x / (bw + 4)).min(3);
            match idx {
                0 => timer_start(25 * 60, "Pomodoro"),
                1 => timer_start(5 * 60, "Break"),
                2 => {
                    let _ = timer_toggle();
                }
                _ => timer_stop(),
            }
            return true;
        }

        // Right pane (or lower pane on narrow screens): Reminders + Input
        let rx = if wide { ox + left_w + 8 } else { ox + 10 };
        let rw = if wide {
            cw.saturating_sub(left_w + 16)
        } else {
            cw.saturating_sub(20)
        };
        let ry = if wide { oy + 10 } else { ty + 10 };
        let rh = if wide {
            ch.saturating_sub(20)
        } else {
            (oy + ch).saturating_sub(ry + 10)
        };

        // Add button / input box at bottom of reminders pane
        let inp_y = ry + rh.saturating_sub(28);
        if my >= inp_y && my < inp_y + 24 && mx >= rx && mx < rx + rw {
            let add_w = 54usize;
            if mx >= rx + rw.saturating_sub(add_w) {
                self.commit_input();
            } else {
                self.input_focused = true;
            }
            return true;
        }

        // Reminder rows
        let list_y = ry + 32;
        let items = list_reminders();
        for (i, item) in items.iter().enumerate() {
            let row_y = list_y + i * 26;
            if row_y + 22 > inp_y {
                break;
            }
            if my >= row_y && my < row_y + 22 && mx >= rx && mx < rx + rw {
                if mx >= rx + rw.saturating_sub(24) {
                    delete_reminder_by_id(item.id);
                } else {
                    toggle_reminder_by_id(item.id);
                }
                return true;
            }
        }
        false
    }

    pub fn draw(&self, fb: &mut Framebuffer, win: &Window, pal: ThemePalette) {
        let (ox, oy) = win.client_origin();
        let cw = win.w.saturating_sub(BORDER_W * 2);
        let ch = (win.y + win.h).saturating_sub(oy + BORDER_W);
        if cw < 120 || ch < 120 {
            return;
        }
        let is_light = pal.win_bg.r > 180;
        fb.fill_rect(ox, oy, cw, ch, pal.win_bg);

        let dt = rtc::read();
        let items = list_reminders();
        let wide = cw >= 460;
        let left_w = if wide { (cw * 48) / 100 } else { cw };

        // Left pane subtle panel tint
        fb.fill_rect(ox, oy, left_w, ch, pal.surface_alt);
        if wide {
            fb.draw_vline(ox + left_w, oy, ch, pal.win_border);
        }

        // Month Header bar
        fb.fill_rounded_rect(ox + 8, oy + 7, 22, 20, 6, pal.bar_bg);
        fb.draw_str_centered(ox + 8, oy + 12, 22, "<", pal.text_primary, None);

        let title_str = if i18n::is_zh() {
            format!("{:04}年{:02}月", self.view_year, self.view_month)
        } else {
            format!("{:04}-{:02}", self.view_year, self.view_month)
        };
        fb.draw_str_clipped(
            ox + 36,
            oy + 12,
            left_w.saturating_sub(122),
            &title_str,
            pal.text_primary,
            None,
        );

        let today_x = ox + left_w.saturating_sub(82);
        fb.fill_rounded_rect(today_x, oy + 7, 44, 20, 6, Color::rgb(235, 78, 66));
        fb.draw_str_centered(today_x, oy + 12, 44, i18n::tr("Today", "今天"), color::WHITE, None);

        let next_x = ox + left_w.saturating_sub(32);
        fb.fill_rounded_rect(next_x, oy + 7, 22, 20, 6, pal.bar_bg);
        fb.draw_str_centered(next_x, oy + 12, 22, ">", pal.text_primary, None);

        // Weekday strip
        let gx = ox + 10;
        let gw = left_w.saturating_sub(20);
        let cell_w = (gw / 7).max(20);
        let wdays_zh = ["日", "一", "二", "三", "四", "五", "六"];
        let wdays_en = ["Su", "Mo", "Tu", "We", "Th", "Fr", "Sa"];
        for c in 0..7usize {
            let lbl = if i18n::is_zh() { wdays_zh[c] } else { wdays_en[c] };
            let col = if c == 0 || c == 6 {
                Color::rgb(235, 92, 82)
            } else {
                pal.text_muted
            };
            fb.draw_str_centered(gx + c * cell_w, oy + 34, cell_w, lbl, col, None);
        }

        // 6-row calendar grid
        let gy = oy + 50;
        let cell_h = if wide { 24usize } else { 20usize };
        let first_wd = weekday_sun0(self.view_year, self.view_month, 1) as usize;
        let max_d = days_in_month(self.view_year, self.view_month);
        for d in 1..=max_d {
            let slot = first_wd + (d as usize) - 1;
            let row = slot / 7;
            let col = slot % 7;
            if row >= 6 {
                break;
            }
            let cx = gx + col * cell_w;
            let cy = gy + row * cell_h;
            let is_today =
                self.view_year == dt.year && self.view_month == dt.month && d == dt.day;
            let is_sel = d == self.selected_day;
            let has_ev = items.iter().any(|it| {
                !it.done && it.year == self.view_year && it.month == self.view_month && it.day == d
            });

            if is_today {
                fb.fill_rounded_rect(
                    cx + 2,
                    cy + 1,
                    cell_w.saturating_sub(4),
                    cell_h.saturating_sub(2),
                    8,
                    Color::rgb(235, 78, 66),
                );
            } else if is_sel {
                fb.fill_rounded_rect(
                    cx + 2,
                    cy + 1,
                    cell_w.saturating_sub(4),
                    cell_h.saturating_sub(2),
                    8,
                    pal.accent,
                );
            }

            let dstr = format!("{}", d);
            let fg = if is_today || is_sel {
                color::WHITE
            } else if col == 0 || col == 6 {
                Color::rgb(235, 118, 108)
            } else {
                pal.text_primary
            };
            fb.draw_str_centered(cx, cy + (cell_h.saturating_sub(10)) / 2, cell_w, &dstr, fg, None);

            if has_ev {
                let dot_col = if is_today || is_sel {
                    color::WHITE
                } else {
                    Color::rgb(255, 159, 10)
                };
                fb.fill_rect(cx + cell_w / 2 - 1, cy + cell_h.saturating_sub(4), 3, 2, dot_col);
            }
        }

        // Live Focus Timer card (wide layout)
        let ty = gy + cell_h * 6 + 10;
        if wide && ty + 62 <= oy + ch {
            let (t_str, t_run, _, _) = live_timer_state();
            let card_bg = if is_light {
                Color::rgb(236, 240, 248)
            } else {
                Color::rgb(30, 34, 46)
            };
            fb.fill_rounded_rect(ox + 10, ty, left_w.saturating_sub(20), 62, 10, card_bg);
            fb.draw_rounded_rect_outline(
                ox + 10,
                ty,
                left_w.saturating_sub(20),
                62,
                10,
                if t_run {
                    Color::rgb(255, 159, 10)
                } else {
                    pal.win_border
                },
            );
            fb.draw_str_clipped(
                ox + 18,
                ty + 9,
                left_w.saturating_sub(108),
                i18n::tr("Focus Timer (Island)", "专注计时器 (联动灵动岛)"),
                pal.text_muted,
                None,
            );
            fb.draw_str(
                ox + left_w.saturating_sub(74),
                ty + 9,
                &t_str,
                if t_run {
                    Color::rgb(255, 159, 10)
                } else {
                    pal.text_primary
                },
                None,
            );

            let bw = (left_w.saturating_sub(36)) / 4;
            let labels = [
                "25m",
                "5m",
                if t_run {
                    i18n::tr("Pause", "暂停")
                } else {
                    i18n::tr("Start", "开始")
                },
                i18n::tr("Reset", "重置"),
            ];
            for (bi, &lbl) in labels.iter().enumerate() {
                let bx = ox + 12 + bi * (bw + 4);
                let bg = if bi == 2 {
                    if t_run {
                        Color::rgb(234, 88, 12)
                    } else {
                        Color::rgb(16, 185, 129)
                    }
                } else {
                    pal.bar_bg
                };
                fb.fill_rounded_rect(bx, ty + 34, bw, 20, 6, bg);
                let fg = if bi == 2 { color::WHITE } else { pal.text_primary };
                fb.draw_str_centered(bx, ty + 39, bw, lbl, fg, None);
            }
        }

        // Right/Bottom pane: Reminders & Schedule
        let rx = if wide { ox + left_w + 8 } else { ox + 10 };
        let rw = if wide {
            cw.saturating_sub(left_w + 16)
        } else {
            cw.saturating_sub(20)
        };
        let ry = if wide { oy + 10 } else { ty + 10 };
        let rh = if wide {
            ch.saturating_sub(20)
        } else {
            (oy + ch).saturating_sub(ry + 10)
        };
        if rh < 56 || rw < 80 {
            return;
        }

        let pend = items.iter().filter(|it| !it.done).count();
        let hdr = if i18n::is_zh() {
            format!(
                "提醒事项 ({} 待办) · {:02}/{:02}",
                pend, self.view_month, self.selected_day
            )
        } else {
            format!(
                "Reminders ({} open) · {:02}/{:02}",
                pend, self.view_month, self.selected_day
            )
        };
        fb.draw_str_clipped(rx + 2, ry + 4, rw.saturating_sub(4), &hdr, pal.text_primary, None);
        if !self.status.is_empty() {
            fb.draw_str_clipped(
                rx + 2,
                ry + 18,
                rw.saturating_sub(4),
                &self.status,
                Color::rgb(52, 211, 153),
                None,
            );
        }

        let inp_y = ry + rh.saturating_sub(28);
        let list_y = ry + 32;
        for (i, item) in items.iter().enumerate() {
            let row_y = list_y + i * 26;
            if row_y + 22 > inp_y {
                break;
            }
            let row_bg = if is_light {
                Color::rgb(242, 245, 250)
            } else {
                Color::rgb(34, 38, 50)
            };
            fb.fill_rounded_rect(rx, row_y, rw, 22, 6, row_bg);
            // Checkbox
            let chk_col = if item.done {
                Color::rgb(16, 185, 129)
            } else {
                pal.win_border
            };
            fb.fill_rounded_rect(rx + 6, row_y + 5, 12, 12, 6, chk_col);
            if item.done {
                fb.draw_char(rx + 8, row_y + 7, 'v', color::WHITE, None);
            }
            let date_tag = format!("{:02}-{:02}", item.month, item.day);
            fb.draw_str(rx + 24, row_y + 7, &date_tag, pal.accent, None);
            let txt_col = if item.done {
                pal.text_muted
            } else {
                pal.text_primary
            };
            let title_x = rx + 68;
            let title_w = rw.saturating_sub(96);
            fb.draw_str_clipped(title_x, row_y + 7, title_w, &item.title, txt_col, None);

            // Delete pill
            fb.draw_str(
                rx + rw.saturating_sub(18),
                row_y + 7,
                "x",
                Color::rgb(239, 108, 108),
                None,
            );
        }

        // Bottom Global IME Input + Add button
        let add_w = 54usize;
        let box_w = rw.saturating_sub(add_w + 6);
        fb.fill_rounded_rect(rx, inp_y, box_w, 24, 6, pal.term_bg);
        fb.draw_rounded_rect_outline(
            rx,
            inp_y,
            box_w,
            24,
            6,
            if self.input_focused {
                pal.accent
            } else {
                pal.win_border
            },
        );
        if self.input_buf.is_empty() {
            fb.draw_str_clipped(
                rx + 8,
                inp_y + 7,
                box_w.saturating_sub(14),
                i18n::tr("New reminder (Ctrl+Space IME)...", "输入新提醒 (支持全局中文拼音)..."),
                pal.text_muted,
                None,
            );
        } else {
            fb.draw_str_clipped(
                rx + 8,
                inp_y + 7,
                box_w.saturating_sub(16),
                &self.input_buf,
                pal.text_primary,
                None,
            );
            if self.input_focused {
                let cx = rx + 8 + font::text_width(&self.input_buf).min(box_w.saturating_sub(18));
                fb.fill_rect(cx, inp_y + 5, 2, 14, pal.accent);
            }
        }
        fb.fill_rounded_rect(rx + box_w + 6, inp_y, add_w, 24, 6, pal.accent);
        fb.draw_str_centered(
            rx + box_w + 6,
            inp_y + 7,
            add_w,
            i18n::tr("+ Add", "+ 添加"),
            color::WHITE,
            None,
        );
        let _ = BORDER_W;
    }
}
