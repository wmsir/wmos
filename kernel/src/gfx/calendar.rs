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
use crate::gfx::{i18n, ttf};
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
                    title: String::from("WMOS Golden Master UI & Daily Tasks"),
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

#[derive(Clone, Copy, PartialEq, Eq)]
enum CalHover {
    None,
    PrevMonth,
    Today,
    NextMonth,
    Day(u8),
    TimerBtn(usize),
    ReminderRow(usize),
    ReminderDel(usize),
    Scrollbar,
    InputBox,
    AddBtn,
}

#[derive(Clone, Copy)]
struct CalLayout {
    ox: usize,
    oy: usize,
    cw: usize,
    ch: usize,
    wide: bool,
    left_w: usize,
    prev_x: usize,
    today_x: usize,
    next_x: usize,
    hdr_y: usize,
    hdr_h: usize,
    gx: usize,
    gy: usize,
    cell_w: usize,
    cell_h: usize,
    grid_h: usize,
    ty: usize,
    timer_card_h: usize,
    timer_btn_y: usize,
    timer_btn_h: usize,
    timer_bw: usize,
    rx: usize,
    ry: usize,
    rw: usize,
    rh: usize,
    inp_y: usize,
    inp_h: usize,
    add_w: usize,
    box_w: usize,
    list_y: usize,
    row_h: usize,
    row_stride: usize,
    vis_rows: usize,
}

impl CalLayout {
    fn compute(win: &Window) -> Option<Self> {
        let (ox, oy) = win.client_origin();
        let cw = win.w.saturating_sub(BORDER_W * 2);
        let ch = (win.y + win.h).saturating_sub(oy + BORDER_W);
        if cw < 120 || ch < 120 {
            return None;
        }
        let wide = cw >= 460;
        let left_w = if wide { (cw * 48) / 100 } else { cw };
        let hdr_y = oy + 7;
        let hdr_h = 22usize;
        let prev_x = ox + 8;
        let next_x = ox + left_w.saturating_sub(32);
        let today_x = ox + left_w.saturating_sub(84);

        let gx = ox + 10;
        let gy = oy + 52;
        let gw = left_w.saturating_sub(20);
        let cell_w = (gw / 7).max(20);
        let cell_h = if wide { 24usize } else { 20usize };
        let grid_h = cell_h * 6;

        let ty = gy + grid_h + 8;
        let timer_card_h = 66usize;
        let timer_btn_y = ty + 38;
        let timer_btn_h = 21usize;
        let timer_bw = (left_w.saturating_sub(40)) / 4;

        let rx = if wide { ox + left_w + 10 } else { ox + 10 };
        let rw = if wide {
            cw.saturating_sub(left_w + 20)
        } else {
            cw.saturating_sub(20)
        };
        let ry = if wide { oy + 10 } else { ty + 8 };
        let rh = if wide {
            ch.saturating_sub(20)
        } else {
            (oy + ch).saturating_sub(ry + 10)
        };

        let inp_h = 26usize;
        let inp_y = ry + rh.saturating_sub(inp_h + 2);
        let add_w = 56usize;
        let box_w = rw.saturating_sub(add_w + 6);
        let list_y = ry + 34;
        let row_h = 24usize;
        let row_stride = 28usize;
        let list_avail = inp_y.saturating_sub(list_y + 4);
        let vis_rows = (list_avail / row_stride).max(1);

        Some(Self {
            ox,
            oy,
            cw,
            ch,
            wide,
            left_w,
            prev_x,
            today_x,
            next_x,
            hdr_y,
            hdr_h,
            gx,
            gy,
            cell_w,
            cell_h,
            grid_h,
            ty,
            timer_card_h,
            timer_btn_y,
            timer_btn_h,
            timer_bw,
            rx,
            ry,
            rw,
            rh,
            inp_y,
            inp_h,
            add_w,
            box_w,
            list_y,
            row_h,
            row_stride,
            vis_rows,
        })
    }
}

/// Returns the elevated input box background color for Calendar Reminders across themes.
pub(crate) fn input_surface_color(pal: ThemePalette) -> Color {
    if pal.win_bg.r > 180 {
        Color::rgb(255, 255, 255)
    } else {
        Color::rgb(22, 24, 30)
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

pub struct CalendarApp {
    view_year: u16,
    view_month: u8,
    selected_day: u8,
    input_buf: String,
    input_focused: bool,
    status: String,
    reminder_scroll: usize,
    last_vis_rows: usize,
    hover: CalHover,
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
            reminder_scroll: 0,
            last_vis_rows: 0,
            hover: CalHover::None,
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
            KeyEvent::PageUp => self.scroll_by(3),
            KeyEvent::PageDown => self.scroll_by(-3),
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

    fn hit_test_hover(&self, lay: &CalLayout, items_len: usize, mx: usize, my: usize) -> CalHover {
        if mx < lay.ox || mx >= lay.ox + lay.cw || my < lay.oy || my >= lay.oy + lay.ch {
            return CalHover::None;
        }
        // Header buttons (< Today >)
        if my >= lay.hdr_y && my < lay.hdr_y + lay.hdr_h && mx < lay.ox + lay.left_w {
            if mx >= lay.prev_x && mx < lay.prev_x + 24 {
                return CalHover::PrevMonth;
            }
            if mx >= lay.next_x && mx < lay.next_x + 24 {
                return CalHover::NextMonth;
            }
            if mx >= lay.today_x && mx < lay.today_x + 46 {
                return CalHover::Today;
            }
        }
        // Calendar day cells
        if mx >= lay.gx
            && mx < lay.gx + lay.cell_w * 7
            && my >= lay.gy
            && my < lay.gy + lay.grid_h
        {
            let col = (mx - lay.gx) / lay.cell_w;
            let row = (my - lay.gy) / lay.cell_h;
            let first_wd = weekday_sun0(self.view_year, self.view_month, 1) as usize;
            let slot = row * 7 + col;
            let max_d = days_in_month(self.view_year, self.view_month) as usize;
            if slot >= first_wd && slot < first_wd + max_d {
                return CalHover::Day((slot - first_wd + 1) as u8);
            }
        }
        // Focus timer buttons
        if lay.wide
            && lay.ty + lay.timer_card_h <= lay.oy + lay.ch
            && my >= lay.timer_btn_y
            && my < lay.timer_btn_y + lay.timer_btn_h
            && mx >= lay.ox + 14
            && mx < lay.ox + lay.left_w.saturating_sub(14)
        {
            let step = lay.timer_bw + 4;
            if step > 0 {
                let rel_x = mx - (lay.ox + 14);
                let idx = rel_x / step;
                if idx < 4 && (rel_x % step) < lay.timer_bw {
                    return CalHover::TimerBtn(idx);
                }
            }
        }
        // Bottom input + Add button
        if lay.rh >= 56 && lay.rw >= 80 && my >= lay.inp_y && my < lay.inp_y + lay.inp_h {
            if mx >= lay.rx && mx < lay.rx + lay.box_w {
                return CalHover::InputBox;
            }
            if mx >= lay.rx + lay.box_w + 6 && mx < lay.rx + lay.rw {
                return CalHover::AddBtn;
            }
        }
        // Reminders scrollbar
        let has_sb = items_len > lay.vis_rows;
        if has_sb
            && mx >= lay.rx + lay.rw.saturating_sub(10)
            && mx < lay.rx + lay.rw
            && my >= lay.list_y
            && my < lay.inp_y
        {
            return CalHover::Scrollbar;
        }
        // Reminder rows
        let row_w = if has_sb {
            lay.rw.saturating_sub(10)
        } else {
            lay.rw
        };
        let max_scroll = items_len.saturating_sub(lay.vis_rows);
        let eff_scroll = self.reminder_scroll.min(max_scroll);
        if my >= lay.list_y && my < lay.inp_y && mx >= lay.rx && mx < lay.rx + row_w {
            let rel_y = my - lay.list_y;
            let vis_i = rel_y / lay.row_stride;
            if vis_i < lay.vis_rows && (rel_y % lay.row_stride) < lay.row_h {
                let real_idx = eff_scroll + vis_i;
                if real_idx < items_len {
                    if mx >= lay.rx + row_w.saturating_sub(24) {
                        return CalHover::ReminderDel(real_idx);
                    }
                    return CalHover::ReminderRow(real_idx);
                }
            }
        }
        CalHover::None
    }

    pub fn handle_click(&mut self, win: &Window, mx: usize, my: usize) -> bool {
        let Some(lay) = CalLayout::compute(win) else {
            return false;
        };
        self.last_vis_rows = lay.vis_rows;
        if mx < lay.ox || mx >= lay.ox + lay.cw || my < lay.oy || my >= lay.oy + lay.ch {
            return false;
        }

        // Header bar (< Today >)
        if my >= lay.hdr_y && my < lay.hdr_y + lay.hdr_h && mx < lay.ox + lay.left_w {
            if mx >= lay.prev_x && mx < lay.prev_x + 24 {
                self.shift_month(-1);
                return true;
            }
            if mx >= lay.next_x && mx < lay.next_x + 24 {
                self.shift_month(1);
                return true;
            }
            if mx >= lay.today_x && mx < lay.today_x + 46 {
                let dt = rtc::read();
                self.view_year = dt.year;
                self.view_month = dt.month.clamp(1, 12);
                self.selected_day = dt.day.clamp(1, 31);
                return true;
            }
        }

        // Calendar grid cell clicks (including adjacent-month navigation)
        if mx >= lay.gx
            && mx < lay.gx + lay.cell_w * 7
            && my >= lay.gy
            && my < lay.gy + lay.grid_h
        {
            let col = (mx - lay.gx) / lay.cell_w;
            let row = (my - lay.gy) / lay.cell_h;
            let first_wd = weekday_sun0(self.view_year, self.view_month, 1) as usize;
            let slot = row * 7 + col;
            let max_d = days_in_month(self.view_year, self.view_month) as usize;
            if slot < first_wd {
                self.shift_month(-1);
                let prev_max = days_in_month(self.view_year, self.view_month) as usize;
                self.selected_day = prev_max.saturating_sub(first_wd - 1 - slot).max(1) as u8;
                return true;
            } else if slot < first_wd + max_d {
                self.selected_day = (slot - first_wd + 1) as u8;
                return true;
            } else {
                let next_d = (slot - (first_wd + max_d) + 1) as u8;
                self.shift_month(1);
                let new_max = days_in_month(self.view_year, self.view_month);
                self.selected_day = next_d.clamp(1, new_max);
                return true;
            }
        }

        // Focus timer controls (below calendar grid on left pane)
        if lay.wide
            && lay.ty + lay.timer_card_h <= lay.oy + lay.ch
            && my >= lay.timer_btn_y
            && my < lay.timer_btn_y + lay.timer_btn_h
            && mx >= lay.ox + 14
            && mx < lay.ox + lay.left_w.saturating_sub(14)
        {
            let rel_x = mx - (lay.ox + 14);
            let idx = (rel_x / (lay.timer_bw + 4)).min(3);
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

        // Add button / input box at bottom of reminders pane
        if my >= lay.inp_y && my < lay.inp_y + lay.inp_h && mx >= lay.rx && mx < lay.rx + lay.rw {
            if mx >= lay.rx + lay.box_w + 6 {
                self.commit_input();
            } else {
                self.input_focused = true;
            }
            return true;
        }

        // Reminder rows (aligned with reminder_scroll)
        let items = list_reminders();
        let has_sb = items.len() > lay.vis_rows;
        let row_w = if has_sb {
            lay.rw.saturating_sub(10)
        } else {
            lay.rw
        };
        let max_scroll = items.len().saturating_sub(lay.vis_rows);
        self.reminder_scroll = self.reminder_scroll.min(max_scroll);
        if my >= lay.list_y && my < lay.inp_y && mx >= lay.rx && mx < lay.rx + row_w {
            let rel_y = my - lay.list_y;
            let vis_i = rel_y / lay.row_stride;
            if vis_i < lay.vis_rows && (rel_y % lay.row_stride) < lay.row_h {
                let real_idx = self.reminder_scroll + vis_i;
                if let Some(item) = items.get(real_idx) {
                    if mx >= lay.rx + row_w.saturating_sub(24) {
                        delete_reminder_by_id(item.id);
                        let new_len = items.len().saturating_sub(1);
                        self.reminder_scroll =
                            self.reminder_scroll.min(new_len.saturating_sub(lay.vis_rows));
                    } else {
                        toggle_reminder_by_id(item.id);
                    }
                    return true;
                }
            }
        }
        false
    }

    #[allow(dead_code)]
    pub fn scroll_by(&mut self, delta: i32) -> bool {
        if delta == 0 {
            return false;
        }
        let total = list_reminders().len();
        let max_scroll = if self.last_vis_rows > 0 {
            total.saturating_sub(self.last_vis_rows)
        } else {
            total.saturating_sub(1)
        };
        let old = self.reminder_scroll;
        if delta > 0 {
            self.reminder_scroll = self.reminder_scroll.saturating_sub(delta as usize);
        } else {
            self.reminder_scroll = self
                .reminder_scroll
                .saturating_add(delta.unsigned_abs() as usize)
                .min(max_scroll);
        }
        self.reminder_scroll != old
    }

    #[allow(dead_code)]
    pub fn update_hover(&mut self, win: &Window, mx: usize, my: usize) -> bool {
        let Some(lay) = CalLayout::compute(win) else {
            return self.clear_hover();
        };
        self.last_vis_rows = lay.vis_rows;
        let items_len = list_reminders().len();
        let next = self.hit_test_hover(&lay, items_len, mx, my);
        if next != self.hover {
            self.hover = next;
            true
        } else {
            false
        }
    }

    #[allow(dead_code)]
    pub fn clear_hover(&mut self) -> bool {
        if self.hover != CalHover::None {
            self.hover = CalHover::None;
            true
        } else {
            false
        }
    }

    #[allow(dead_code)]
    pub fn is_text_cursor_at(&self, win: &Window, mx: usize, my: usize) -> bool {
        let Some(lay) = CalLayout::compute(win) else {
            return false;
        };
        lay.rh >= 56
            && lay.rw >= 80
            && mx >= lay.rx
            && mx < lay.rx + lay.box_w
            && my >= lay.inp_y
            && my < lay.inp_y + lay.inp_h
    }

    pub fn draw(&self, fb: &mut Framebuffer, win: &Window, pal: ThemePalette) {
        let Some(lay) = CalLayout::compute(win) else {
            return;
        };
        let is_light = pal.win_bg.r > 180;
        fb.fill_rect(lay.ox, lay.oy, lay.cw, lay.ch, pal.win_bg);

        let dt = rtc::read();
        let items = list_reminders();

        // Left pane subtle panel tint
        fb.fill_rect(lay.ox, lay.oy, lay.left_w, lay.ch, pal.surface_alt);
        if lay.wide {
            fb.draw_vline(lay.ox + lay.left_w, lay.oy, lay.ch, pal.win_border);
        }

        // Month Header bar (< Month Year Today >)
        let pill_bg = |hovered: bool| -> Color {
            if hovered {
                if is_light {
                    Color::rgb(218, 224, 236)
                } else {
                    pal.bar_bg.lighten(26)
                }
            } else if is_light {
                Color::rgb(246, 248, 252)
            } else {
                pal.bar_bg
            }
        };

        // Prev month button with crisp AA left chevron
        let prev_hov = self.hover == CalHover::PrevMonth;
        fb.fill_rounded_rect(lay.prev_x, lay.hdr_y, 24, lay.hdr_h, 6, pill_bg(prev_hov));
        if is_light || prev_hov {
            fb.draw_rounded_rect_outline(lay.prev_x, lay.hdr_y, 24, lay.hdr_h, 6, pal.win_border);
        }
        let pcx = (lay.prev_x + 12) as i64;
        let pcy = (lay.hdr_y + lay.hdr_h / 2) as i64;
        fb.draw_line_aa(pcx + 2, pcy - 4, pcx - 2, pcy, 12, pal.text_primary, 240);
        fb.draw_line_aa(pcx - 2, pcy, pcx + 2, pcy + 4, 12, pal.text_primary, 240);

        // Month/Year 16px TrueType heading
        let title_str = if i18n::is_zh() {
            format!("{:04}年{:02}月", self.view_year, self.view_month)
        } else {
            const MONTHS_EN: [&str; 12] = [
                "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
            ];
            let mname = MONTHS_EN[(self.view_month.clamp(1, 12) - 1) as usize];
            format!("{} {:04}", mname, self.view_year)
        };
        draw_ttf_vcenter(
            fb,
            lay.ox + 38,
            lay.hdr_y,
            lay.hdr_h,
            lay.today_x.saturating_sub(lay.ox + 42),
            &title_str,
            16,
            pal.text_primary,
        );

        // Today pill (Apple Calendar red)
        let today_hov = self.hover == CalHover::Today;
        let today_col = if today_hov {
            Color::rgb(255, 79, 68)
        } else {
            Color::rgb(255, 59, 48)
        };
        fb.fill_rounded_rect(lay.today_x, lay.hdr_y, 46, lay.hdr_h, 7, today_col);
        draw_ttf_centered(
            fb,
            lay.today_x,
            lay.hdr_y,
            46,
            lay.hdr_h,
            i18n::tr("Today", "今天"),
            11,
            color::WHITE,
        );

        // Next month button with crisp AA right chevron
        let next_hov = self.hover == CalHover::NextMonth;
        fb.fill_rounded_rect(lay.next_x, lay.hdr_y, 24, lay.hdr_h, 6, pill_bg(next_hov));
        if is_light || next_hov {
            fb.draw_rounded_rect_outline(lay.next_x, lay.hdr_y, 24, lay.hdr_h, 6, pal.win_border);
        }
        let ncx = (lay.next_x + 12) as i64;
        let ncy = (lay.hdr_y + lay.hdr_h / 2) as i64;
        fb.draw_line_aa(ncx - 2, ncy - 4, ncx + 2, ncy, 12, pal.text_primary, 240);
        fb.draw_line_aa(ncx + 2, ncy, ncx - 2, ncy + 4, 12, pal.text_primary, 240);

        // Weekday strip (11px TrueType)
        let wdays_zh = ["日", "一", "二", "三", "四", "五", "六"];
        let wdays_en = ["Su", "Mo", "Tu", "We", "Th", "Fr", "Sa"];
        for c in 0..7usize {
            let lbl = if i18n::is_zh() { wdays_zh[c] } else { wdays_en[c] };
            let col = if c == 0 || c == 6 {
                Color::rgb(235, 92, 82)
            } else {
                pal.text_muted
            };
            draw_ttf_centered(fb, lay.gx + c * lay.cell_w, lay.oy + 34, lay.cell_w, 16, lbl, 11, col);
        }

        // 6-row Apple Calendar month grid (with subtle muted leading/trailing dates)
        let first_wd = weekday_sun0(self.view_year, self.view_month, 1) as usize;
        let max_d = days_in_month(self.view_year, self.view_month) as usize;
        let (prev_y, prev_m) = if self.view_month == 1 {
            (self.view_year.saturating_sub(1), 12)
        } else {
            (self.view_year, self.view_month - 1)
        };
        let prev_max = days_in_month(prev_y, prev_m) as usize;
        let adj_fg = if is_light {
            Color::rgb(174, 178, 188)
        } else {
            Color::rgb(82, 86, 98)
        };
        let circle_r2 = if lay.wide { 17isize } else { 14isize };

        for slot in 0..42usize {
            let row = slot / 7;
            let col = slot % 7;
            let cx = lay.gx + col * lay.cell_w;
            let cy = lay.gy + row * lay.cell_h;
            let center_x2 = (cx + lay.cell_w / 2) as isize * 2;
            let center_y2 = (cy + lay.cell_h.saturating_sub(3) / 2) as isize * 2;
            let text_box_h = lay.cell_h.saturating_sub(3);

            if slot < first_wd {
                let d_prev = prev_max.saturating_sub(first_wd - 1 - slot);
                let dstr = format!("{}", d_prev);
                draw_ttf_centered(fb, cx, cy, lay.cell_w, text_box_h, &dstr, 12, adj_fg);
                continue;
            }
            if slot >= first_wd + max_d {
                let d_next = slot - (first_wd + max_d) + 1;
                let dstr = format!("{}", d_next);
                draw_ttf_centered(fb, cx, cy, lay.cell_w, text_box_h, &dstr, 12, adj_fg);
                continue;
            }

            let d = (slot - first_wd + 1) as u8;
            let is_today =
                self.view_year == dt.year && self.view_month == dt.month && d == dt.day;
            let is_sel = d == self.selected_day;
            let is_hov = self.hover == CalHover::Day(d);
            let has_ev = items.iter().any(|it| {
                !it.done && it.year == self.view_year && it.month == self.view_month && it.day == d
            });

            if is_today && is_sel {
                fb.draw_circle_aa(center_x2, center_y2, circle_r2 - 1, Color::rgb(255, 59, 48));
                fb.draw_ring_aa(
                    center_x2,
                    center_y2,
                    circle_r2 + 4,
                    circle_r2 + 1,
                    pal.accent,
                    240,
                );
            } else if is_today {
                fb.draw_circle_aa(center_x2, center_y2, circle_r2, Color::rgb(255, 59, 48));
            } else if is_sel {
                fb.draw_circle_aa(center_x2, center_y2, circle_r2, pal.accent);
            } else if is_hov {
                let hcol = if is_light {
                    Color::rgb(0, 0, 0)
                } else {
                    Color::rgb(255, 255, 255)
                };
                fb.draw_circle_aa_alpha(center_x2, center_y2, circle_r2, hcol, 24);
            }

            let dstr = format!("{}", d);
            let fg = if is_today || is_sel {
                color::WHITE
            } else if col == 0 || col == 6 {
                Color::rgb(235, 112, 102)
            } else {
                pal.text_primary
            };
            draw_ttf_centered(fb, cx, cy, lay.cell_w, text_box_h, &dstr, 12, fg);

            if has_ev {
                let dot_col = if is_today || is_sel {
                    if is_light {
                        Color::rgb(255, 159, 10)
                    } else {
                        Color::rgb(255, 214, 10)
                    }
                } else {
                    Color::rgb(255, 159, 10)
                };
                let dot_y2 = (cy + lay.cell_h.saturating_sub(2)) as isize * 2;
                fb.draw_circle_aa(center_x2, dot_y2, 3, dot_col);
            }
        }

        // Live Focus Timer card (wide layout)
        if lay.wide && lay.ty + lay.timer_card_h <= lay.oy + lay.ch {
            let (t_str, t_run, _, _) = live_timer_state();
            let card_bg = if is_light {
                Color::rgb(250, 251, 254)
            } else {
                Color::rgb(30, 34, 46)
            };
            fb.fill_rounded_rect(
                lay.ox + 10,
                lay.ty,
                lay.left_w.saturating_sub(20),
                lay.timer_card_h,
                10,
                card_bg,
            );
            fb.draw_rounded_rect_outline(
                lay.ox + 10,
                lay.ty,
                lay.left_w.saturating_sub(20),
                lay.timer_card_h,
                10,
                if t_run {
                    Color::rgb(255, 159, 10)
                } else {
                    pal.win_border
                },
            );
            let readout_w = ttf::text_width_px(&t_str, 22);
            let readout_x = lay.ox + lay.left_w.saturating_sub(18 + readout_w);
            let lbl_max_w = readout_x.saturating_sub(lay.ox + 22);
            draw_ttf_vcenter(
                fb,
                lay.ox + 18,
                lay.ty + 6,
                26,
                lbl_max_w,
                i18n::tr("Focus Timer (Island)", "专注计时器 (灵动岛)"),
                11,
                pal.text_muted,
            );
            ttf::draw_str(
                fb,
                readout_x,
                lay.ty + 7,
                &t_str,
                22,
                if t_run {
                    Color::rgb(255, 159, 10)
                } else {
                    pal.text_primary
                },
                readout_w + 4,
            );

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
                let bx = lay.ox + 14 + bi * (lay.timer_bw + 4);
                let hov = self.hover == CalHover::TimerBtn(bi);
                let bg = if bi == 2 {
                    let base = if t_run {
                        Color::rgb(234, 88, 12)
                    } else {
                        Color::rgb(16, 185, 129)
                    };
                    if hov { base.lighten(22) } else { base }
                } else {
                    pill_bg(hov)
                };
                fb.fill_rounded_rect(bx, lay.timer_btn_y, lay.timer_bw, lay.timer_btn_h, 6, bg);
                if bi != 2 && (is_light || hov) {
                    fb.draw_rounded_rect_outline(
                        bx,
                        lay.timer_btn_y,
                        lay.timer_bw,
                        lay.timer_btn_h,
                        6,
                        pal.win_border,
                    );
                }
                let fg = if bi == 2 { color::WHITE } else { pal.text_primary };
                draw_ttf_centered(fb, bx, lay.timer_btn_y, lay.timer_bw, lay.timer_btn_h, lbl, 11, fg);
            }
        }

        // Right/Bottom pane: Reminders & Schedule
        if lay.rh < 56 || lay.rw < 80 {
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
        ttf::draw_str(
            fb,
            lay.rx + 2,
            lay.ry + 2,
            &hdr,
            14,
            pal.text_primary,
            lay.rw.saturating_sub(4),
        );
        if !self.status.is_empty() {
            let st_col = if is_light {
                Color::rgb(16, 138, 86)
            } else {
                Color::rgb(52, 211, 153)
            };
            ttf::draw_str(
                fb,
                lay.rx + 2,
                lay.ry + 19,
                &self.status,
                11,
                st_col,
                lay.rw.saturating_sub(4),
            );
        }

        let has_sb = items.len() > lay.vis_rows;
        let row_w = if has_sb {
            lay.rw.saturating_sub(10)
        } else {
            lay.rw
        };
        let max_scroll = items.len().saturating_sub(lay.vis_rows);
        let eff_scroll = self.reminder_scroll.min(max_scroll);

        for vis_i in 0..lay.vis_rows {
            let real_idx = eff_scroll + vis_i;
            let Some(item) = items.get(real_idx) else {
                break;
            };
            let row_y = lay.list_y + vis_i * lay.row_stride;
            if row_y + lay.row_h > lay.inp_y {
                break;
            }
            let row_hov = self.hover == CalHover::ReminderRow(real_idx)
                || self.hover == CalHover::ReminderDel(real_idx);
            let del_hov = self.hover == CalHover::ReminderDel(real_idx);
            let row_bg = if row_hov {
                if is_light {
                    Color::rgb(234, 240, 250)
                } else {
                    Color::rgb(44, 49, 64)
                }
            } else if is_light {
                Color::rgb(252, 253, 255)
            } else {
                Color::rgb(34, 38, 50)
            };
            fb.fill_rounded_rect(lay.rx, row_y, row_w, lay.row_h, 7, row_bg);
            if is_light {
                fb.draw_rounded_rect_outline_alpha(
                    lay.rx,
                    row_y,
                    row_w,
                    lay.row_h,
                    7,
                    pal.win_border,
                    140,
                );
            }

            // Apple Reminders Circular Checkbox (hollow ring unchecked, filled accent + AA check when done)
            let chk_cx = lay.rx + 14;
            let chk_cy = row_y + lay.row_h / 2;
            let chk_cx2 = chk_cx as isize * 2;
            let chk_cy2 = chk_cy as isize * 2;
            if item.done {
                fb.draw_circle_aa(chk_cx2, chk_cy2, 13, pal.accent);
                let cx = chk_cx as i64;
                let cy = chk_cy as i64;
                fb.draw_line_aa(cx - 3, cy, cx - 1, cy + 3, 12, color::WHITE, 250);
                fb.draw_line_aa(cx - 1, cy + 3, cx + 4, cy - 3, 12, color::WHITE, 250);
            } else {
                if row_hov {
                    fb.draw_circle_aa_alpha(chk_cx2, chk_cy2, 11, pal.accent, 28);
                }
                let ring_col = if row_hov { pal.accent } else { pal.text_muted };
                fb.draw_ring_aa(chk_cx2, chk_cy2, 13, 10, ring_col, 225);
            }

            let date_tag = format!("{:02}-{:02}", item.month, item.day);
            let date_w = ttf::text_width_px(&date_tag, 11).max(32);
            draw_ttf_vcenter(
                fb,
                lay.rx + 26,
                row_y,
                lay.row_h,
                date_w + 4,
                &date_tag,
                11,
                pal.accent,
            );
            let txt_col = if item.done {
                pal.text_muted
            } else {
                pal.text_primary
            };
            let title_x = lay.rx + 32 + date_w;
            let title_w = row_w.saturating_sub(32 + date_w + 26);
            draw_ttf_vcenter(fb, title_x, row_y, lay.row_h, title_w, &item.title, 12, txt_col);

            // Subtle AA vector delete X pill on hover
            let del_x = lay.rx + row_w.saturating_sub(21);
            let del_y = row_y + (lay.row_h.saturating_sub(16)) / 2;
            if del_hov {
                let pill_c = if is_light {
                    Color::rgb(254, 226, 226)
                } else {
                    Color::rgb(88, 34, 38)
                };
                fb.fill_rounded_rect(del_x, del_y, 16, 16, 8, pill_c);
            }
            let x_alpha = if del_hov {
                245u8
            } else if row_hov {
                185u8
            } else {
                72u8
            };
            let x_col = if del_hov {
                Color::rgb(239, 68, 68)
            } else {
                pal.text_muted
            };
            let xcx = (del_x + 8) as i64;
            let xcy = (del_y + 8) as i64;
            fb.draw_line_aa(xcx - 3, xcy - 3, xcx + 3, xcy + 3, 10, x_col, x_alpha);
            fb.draw_line_aa(xcx + 3, xcy - 3, xcx - 3, xcy + 3, 10, x_col, x_alpha);
        }

        // Apple Scrollbar in Reminders pane when scrollable
        if has_sb {
            let sb_h = lay.inp_y.saturating_sub(lay.list_y + 4);
            fb.draw_apple_scrollbar(
                lay.rx + lay.rw.saturating_sub(7),
                lay.list_y,
                sb_h,
                eff_scroll,
                lay.vis_rows,
                items.len(),
                self.hover == CalHover::Scrollbar,
                !is_light,
            );
        }

        // Bottom Global IME Input + Add button (CRITICAL FIX: elevated white fill in Light mode!)
        let inp_bg = input_surface_color(pal);
        fb.fill_rounded_rect(lay.rx, lay.inp_y, lay.box_w, lay.inp_h, 7, inp_bg);
        fb.draw_rounded_rect_outline(
            lay.rx,
            lay.inp_y,
            lay.box_w,
            lay.inp_h,
            7,
            if self.input_focused {
                pal.accent
            } else {
                pal.win_border
            },
        );
        if self.input_buf.is_empty() {
            draw_ttf_vcenter(
                fb,
                lay.rx + 8,
                lay.inp_y,
                lay.inp_h,
                lay.box_w.saturating_sub(14),
                i18n::tr("New reminder (Ctrl+Space IME)...", "输入新提醒 (支持全局中文拼音)..."),
                12,
                pal.text_muted,
            );
        } else {
            let max_in_w = lay.box_w.saturating_sub(18);
            let mut start = 0usize;
            while start < self.input_buf.len()
                && ttf::text_width_px(&self.input_buf[start..], 12) > max_in_w
            {
                let mut next = start + 1;
                while next < self.input_buf.len() && !self.input_buf.is_char_boundary(next) {
                    next += 1;
                }
                start = next;
            }
            let vis_str = &self.input_buf[start..];
            let adv = draw_ttf_vcenter(
                fb,
                lay.rx + 8,
                lay.inp_y,
                lay.inp_h,
                max_in_w,
                vis_str,
                12,
                pal.text_primary,
            );
            if self.input_focused {
                let cx = lay.rx + 8 + adv.min(max_in_w);
                fb.fill_rect(cx, lay.inp_y + 5, 2, 16, pal.accent);
            }
        }
        let add_hov = self.hover == CalHover::AddBtn;
        let add_bg = if add_hov {
            pal.accent.lighten(20)
        } else {
            pal.accent
        };
        fb.fill_rounded_rect(lay.rx + lay.box_w + 6, lay.inp_y, lay.add_w, lay.inp_h, 7, add_bg);
        draw_ttf_centered(
            fb,
            lay.rx + lay.box_w + 6,
            lay.inp_y,
            lay.add_w,
            lay.inp_h,
            i18n::tr("+ Add", "+ 添加"),
            12,
            color::WHITE,
        );
    }
}
