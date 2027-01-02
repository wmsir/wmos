//! Native Apple-style Calendar, Persistent Reminders (`/disk/reminders.cfg`) & Clock Pro Suite.
//!
//! Pure integer `#![no_std]` Gregorian calendar math, timed events with categories/priorities/
//! recurrence, Month/Week/Day/Clock segmented views, Smart Lists with inline editing, circular
//! progress Focus Timer, 100 Hz PIT Stopwatch with laps, 5-city World Clock, and Global Chinese
//! Pinyin IME input support.
#![allow(dead_code)]

use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::arch::asm;
use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use crate::arch::{cpu, pit, rtc};
use crate::drivers::keyboard::KeyEvent;
use crate::fs;
use crate::gfx::clipboard;
use crate::gfx::color::{self, Color, Theme, ThemePalette};
use crate::gfx::fb::Framebuffer;
use crate::gfx::ui::{BORDER_W, Window};
use crate::gfx::{i18n, ttf};
use crate::serial_println;

const REMINDERS_DISK_PATH: &str = "disk/reminders.cfg";
const MAX_REMINDERS: usize = 64;
const MAX_LAPS: usize = 8;

/// Category IDs for Apple Calendar events & reminders.
pub const CAT_WORK: u8 = 0;
pub const CAT_PERSONAL: u8 = 1;
pub const CAT_URGENT: u8 = 2;
pub const CAT_FAMILY: u8 = 3;

/// Recurrence modes for events & reminders.
pub const RECUR_NONE: u8 = 0;
pub const RECUR_DAILY: u8 = 1;
pub const RECUR_WEEKLY: u8 = 2;
pub const RECUR_MONTHLY: u8 = 3;
pub const RECUR_YEARLY: u8 = 4;

/// Quarter-wave sine table scaled by 1024 for 64-step pure-integer circular arcs.
const SIN_Q16: [i32; 17] = [
    0, 100, 200, 297, 392, 483, 569, 650, 724, 792, 851, 903, 946, 980, 1004, 1019, 1024,
];

/// Returns `(dx, dy)` in `[-1024, 1024]` clockwise from 12 o'clock for `step` in `0..=64`.
#[inline]
const fn sin_cos_64(step: usize) -> (i32, i32) {
    let s = step & 63;
    if s < 16 {
        (SIN_Q16[s], -SIN_Q16[16 - s])
    } else if s < 32 {
        (SIN_Q16[32 - s], SIN_Q16[s - 16])
    } else if s < 48 {
        (-SIN_Q16[s - 32], SIN_Q16[48 - s])
    } else {
        (-SIN_Q16[64 - s], -SIN_Q16[s - 48])
    }
}

/// Returns the Apple system color for category `0..=3`.
pub const fn category_color(cat: u8) -> Color {
    match cat {
        CAT_WORK => Color::rgb(0x0A, 0x84, 0xFF),
        CAT_PERSONAL => Color::rgb(0x30, 0xD1, 0x58),
        CAT_URGENT => Color::rgb(0xFF, 0x45, 0x3A),
        CAT_FAMILY => Color::rgb(0xBF, 0x5A, 0xF2),
        _ => Color::rgb(0x0A, 0x84, 0xFF),
    }
}

fn category_name(cat: u8) -> &'static str {
    match cat {
        CAT_WORK => i18n::tr("Work", "工作"),
        CAT_PERSONAL => i18n::tr("Personal", "个人"),
        CAT_URGENT => i18n::tr("Urgent", "紧急"),
        CAT_FAMILY => i18n::tr("Family", "家庭"),
        _ => i18n::tr("Work", "工作"),
    }
}

fn priority_badge(prio: u8) -> &'static str {
    match prio {
        1 => "!",
        2 => "!!",
        3 => "!!!",
        _ => "",
    }
}

fn recur_name(recur: u8) -> &'static str {
    match recur {
        RECUR_DAILY => i18n::tr("Daily", "每天"),
        RECUR_WEEKLY => i18n::tr("Weekly", "每周"),
        RECUR_MONTHLY => i18n::tr("Monthly", "每月"),
        RECUR_YEARLY => i18n::tr("Yearly", "每年"),
        _ => i18n::tr("Once", "单次"),
    }
}

fn recur_short_letter(recur: u8) -> &'static str {
    match recur {
        RECUR_DAILY => "D",
        RECUR_WEEKLY => "W",
        RECUR_MONTHLY => "M",
        RECUR_YEARLY => "Y",
        _ => "",
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct ReminderItem {
    pub id: u32,
    pub year: u16,
    pub month: u8,
    pub day: u8,
    pub title: String,
    pub done: bool,
    pub start_min: Option<u16>,
    pub duration_min: u16,
    pub category: u8,
    pub priority: u8,
    pub recur: u8,
}

#[derive(Clone, PartialEq, Eq)]
pub struct ParsedEvent {
    pub title: String,
    pub start_min: Option<u16>,
    pub duration_min: u16,
    pub priority: Option<u8>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct WorldClockEntry {
    pub city_en: &'static str,
    pub city_zh: &'static str,
    pub offset_hours: i8,
    pub hour: u8,
    pub minute: u8,
    pub day_offset: i8,
    pub is_daytime: bool,
}

struct CalendarShared {
    next_id: u32,
    items: Vec<ReminderItem>,
    uid_map: BTreeMap<String, (u32, String)>,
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
        let y = dt.year.clamp(1970, 2099);
        let m = dt.month.clamp(1, 12);
        let d = dt.day.clamp(1, days_in_month(y, m));
        Self {
            next_id: 5,
            items: alloc::vec![
                ReminderItem {
                    id: 1,
                    year: y,
                    month: m,
                    day: d,
                    title: String::from("Daily Standup"),
                    done: false,
                    start_min: Some(9 * 60 + 30),
                    duration_min: 30,
                    category: CAT_WORK,
                    priority: 1,
                    recur: RECUR_DAILY,
                },
                ReminderItem {
                    id: 2,
                    year: y,
                    month: m,
                    day: d,
                    title: String::from("Product Design Review"),
                    done: false,
                    start_min: Some(14 * 60),
                    duration_min: 90,
                    category: CAT_PERSONAL,
                    priority: 2,
                    recur: RECUR_WEEKLY,
                },
                ReminderItem {
                    id: 3,
                    year: y,
                    month: m,
                    day: d,
                    title: String::from("晚间 25 分钟番茄专注"),
                    done: false,
                    start_min: Some(19 * 60),
                    duration_min: 45,
                    category: CAT_FAMILY,
                    priority: 0,
                    recur: RECUR_DAILY,
                },
                ReminderItem {
                    id: 4,
                    year: y,
                    month: m,
                    day: d,
                    title: String::from("WMOS Golden Master UI & Daily Tasks"),
                    done: false,
                    start_min: None,
                    duration_min: 60,
                    category: CAT_URGENT,
                    priority: 1,
                    recur: RECUR_NONE,
                },
            ],
            uid_map: BTreeMap::new(),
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

static SW_ACTIVE_FLAG: AtomicBool = AtomicBool::new(false);
static SW_LAST_POLL_TICK: AtomicU64 = AtomicU64::new(0);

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

/// Converts a Gregorian `(year, month, day)` to signed days since 1970-01-01 (pure integer).
pub fn days_from_civil(year: u16, month: u8, day: u8) -> i64 {
    let m = month.clamp(1, 12);
    let d = day.clamp(1, days_in_month(year, m));
    let y = year as i64 - if m <= 2 { 1 } else { 0 };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = (y - era * 400) as u64;
    let mp = if m > 2 { (m - 3) as u64 } else { (m + 9) as u64 };
    let doy = (153 * mp + 2) / 5 + (d as u64) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe as i64 - 719_468
}

/// Converts signed days since 1970-01-01 back to `(year, month, day)` clamped to `1970..=2099`.
pub fn civil_from_days(z: i64) -> (u16, u8, u8) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = y + if m <= 2 { 1 } else { 0 };
    if y < 1970 {
        (1970, 1, 1)
    } else if y > 2099 {
        (2099, 12, 31)
    } else {
        (y as u16, m as u8, d as u8)
    }
}

/// Shifts a Gregorian date by `delta` days across month, year, and leap-year boundaries.
pub fn add_days(year: u16, month: u8, day: u8, delta: i32) -> (u16, u8, u8) {
    civil_from_days(days_from_civil(year, month, day) + delta as i64)
}

/// Computes the next occurrence date for a recurring event (`1=Daily, 2=Weekly, 3=Monthly`).
pub fn next_recurrence_date(year: u16, month: u8, day: u8, recur: u8) -> Option<(u16, u8, u8)> {
    let m = month.clamp(1, 12);
    let d = day.clamp(1, days_in_month(year, m));
    match recur {
        RECUR_DAILY => Some(add_days(year, m, d, 1)),
        RECUR_WEEKLY => Some(add_days(year, m, d, 7)),
        RECUR_MONTHLY => {
            let (ny, nm) = if m >= 12 {
                (year.saturating_add(1).min(2099), 1)
            } else {
                (year, m + 1)
            };
            let nd = d.min(days_in_month(ny, nm));
            Some((ny, nm, nd))
        }
        RECUR_YEARLY => {
            let ny = year.saturating_add(1).min(2099);
            let nd = d.min(days_in_month(ny, m));
            Some((ny, m, nd))
        }
        _ => None,
    }
}

fn parse_hhmm(tok: &str) -> Option<u16> {
    let mut it = tok.split(':');
    let h_s = it.next()?;
    let m_s = it.next()?;
    if it.next().is_some() || h_s.is_empty() || h_s.len() > 2 || m_s.len() != 2 {
        return None;
    }
    let h = h_s.parse::<u16>().ok()?;
    let m = m_s.parse::<u16>().ok()?;
    if h < 24 && m < 60 {
        Some(h * 60 + m)
    } else {
        None
    }
}

fn parse_priority_token(tok: &str) -> Option<u8> {
    match tok {
        "!" | "!1" => Some(1),
        "!!" | "!2" => Some(2),
        "!!!" | "!3" => Some(3),
        _ => None,
    }
}

/// Smart Quick-Add parser: extracts leading `HH:MM` or `HH:MM-HH:MM` time range and `!`/`!1`..`!3`
/// priority tokens from free-form reminder text.
pub fn parse_event_input(raw: &str) -> ParsedEvent {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return ParsedEvent {
            title: String::new(),
            start_min: None,
            duration_min: 60,
            priority: None,
        };
    }

    let tokens: Vec<&str> = trimmed.split_whitespace().collect();
    let mut start_min: Option<u16> = None;
    let mut duration_min: u16 = 60;
    let mut priority: Option<u8> = None;
    let mut idx = 0usize;

    // Check leading time or time range (`09:30`, `14:00-15:30`, or `14:00 - 15:30`)
    if let Some(&first) = tokens.first() {
        if let Some(dash) = first.find('-') {
            let lhs = &first[..dash];
            let rhs = &first[dash + 1..];
            if let (Some(sm), Some(em)) = (parse_hhmm(lhs), parse_hhmm(rhs)) {
                start_min = Some(sm);
                let span = if em > sm {
                    em - sm
                } else {
                    1440 - sm + em
                };
                duration_min = span.clamp(15, 480);
                idx = 1;
            }
        } else if let Some(sm) = parse_hhmm(first) {
            start_min = Some(sm);
            idx = 1;
            if tokens.len() >= 3 && tokens[1] == "-" {
                if let Some(em) = parse_hhmm(tokens[2]) {
                    let span = if em > sm {
                        em - sm
                    } else {
                        1440 - sm + em
                    };
                    duration_min = span.clamp(15, 480);
                    idx = 3;
                }
            }
        }
    }

    let mut title_parts: Vec<&str> = Vec::new();
    for &tok in &tokens[idx..] {
        if let Some(p) = parse_priority_token(tok) {
            priority = Some(p);
        } else {
            title_parts.push(tok);
        }
    }

    let title = if title_parts.is_empty() {
        String::from(trimmed)
    } else {
        title_parts.join(" ")
    };

    ParsedEvent {
        title,
        start_min,
        duration_min,
        priority,
    }
}

/// Formats minutes since midnight (`0..1440`) as `HH:MM`.
pub fn format_hhmm(mins: u16) -> String {
    let m = mins % 1440;
    format!("{:02}:{:02}", m / 60, m % 60)
}

/// Formats centiseconds (`1/100 s`) as `MM:SS.cc`.
pub fn format_stopwatch_cs(total_cs: u64) -> String {
    let cs = total_cs % 100;
    let total_s = total_cs / 100;
    let s = total_s % 60;
    let m = (total_s / 60).min(999);
    format!("{:02}:{:02}.{:02}", m, s, cs)
}

/// Appends a stopwatch lap entry `(lap_no, cumulative_cs, split_cs)`, capped at `MAX_LAPS` (8).
fn record_lap_entry(laps: &mut Vec<(u16, u64, u64)>, lap_seq: &mut u16, current_cs: u64) {
    let prev_cum = laps.last().map(|&(_, cum, _)| cum).unwrap_or(0);
    let split = current_cs.saturating_sub(prev_cum);
    *lap_seq = lap_seq.saturating_add(1);
    if laps.len() >= MAX_LAPS {
        laps.remove(0);
    }
    laps.push((*lap_seq, current_cs, split));
}

/// Computes pure-integer local times for 5 global cities from UTC `(utc_hour, utc_minute)`.
pub fn compute_world_clocks(utc_hour: u8, utc_minute: u8) -> [WorldClockEntry; 5] {
    const CITIES: [(&str, &str, i8); 5] = [
        ("Cupertino", "库比蒂诺", -8),
        ("New York", "纽约", -5),
        ("London", "伦敦", 0),
        ("Beijing", "北京", 8),
        ("Tokyo", "东京", 9),
    ];
    let base_min = (utc_hour.min(23) as i32) * 60 + (utc_minute.min(59) as i32);
    let make = |idx: usize| -> WorldClockEntry {
        let (en, zh, off) = CITIES[idx];
        let total = base_min + (off as i32) * 60;
        let (day_offset, local_min) = if total < 0 {
            (-1i8, total + 1440)
        } else if total >= 1440 {
            (1i8, total - 1440)
        } else {
            (0i8, total)
        };
        let hour = (local_min / 60) as u8;
        let minute = (local_min % 60) as u8;
        WorldClockEntry {
            city_en: en,
            city_zh: zh,
            offset_hours: off,
            hour,
            minute,
            day_offset,
            is_daytime: hour >= 6 && hour < 18,
        }
    };
    [make(0), make(1), make(2), make(3), make(4)]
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
        let start_field = match it.start_min {
            Some(m) => format!("{}", m.min(1439)),
            None => String::from("-"),
        };
        out.push_str(&format!(
            "{}|{:04}|{:02}|{:02}|{}|{}|{}|{}|{}|{}|{}\n",
            it.id,
            it.year,
            it.month,
            it.day,
            flag,
            start_field,
            it.duration_min.clamp(15, 480),
            it.category.min(3),
            it.priority.min(3),
            it.recur.min(3),
            clean
        ));
    }
    out
}

/// Parses a single line from `/disk/reminders.cfg`.
/// Supports:
/// - Extended 11-column v69 lines: `id|y|m|d|done|start_min|dur|cat|prio|recur|title`
/// - Legacy 6-column lines: `id|y|m|d|done|title`
/// - Legacy 4-column v68 lines: `id|YYYY-MM-DD|done|title`
fn parse_reminder_line(line: &str) -> Option<ReminderItem> {
    let trimmed = line.trim();
    if trimmed.is_empty() || trimmed.starts_with('#') {
        return None;
    }
    let pipes = trimmed.bytes().filter(|&b| b == b'|').count();

    // Extended 11-column format
    if pipes >= 10 {
        let mut parts = trimmed.splitn(11, '|');
        let id = parts.next()?.parse::<u32>().ok()?;
        let year = parts.next()?.parse::<u16>().ok()?.clamp(1970, 2099);
        let month = parts.next()?.parse::<u8>().ok()?.clamp(1, 12);
        let day = parts.next()?.parse::<u8>().ok()?.clamp(1, days_in_month(year, month));
        let done_s = parts.next()?;
        let start_s = parts.next()?;
        let dur_s = parts.next()?;
        let cat_s = parts.next()?;
        let prio_s = parts.next()?;
        let recur_s = parts.next()?;
        let title = parts.next()?;
        let done = done_s == "1" || done_s.eq_ignore_ascii_case("true");
        let start_min = if start_s == "-" || start_s.is_empty() {
            None
        } else {
            start_s.parse::<u16>().ok().filter(|&m| m < 1440)
        };
        return Some(ReminderItem {
            id: id.max(1),
            year,
            month,
            day,
            title: String::from(title.trim()),
            done,
            start_min,
            duration_min: dur_s.parse::<u16>().unwrap_or(60).clamp(15, 480),
            category: cat_s.parse::<u8>().unwrap_or(0).min(3),
            priority: prio_s.parse::<u8>().unwrap_or(0).min(3),
            recur: recur_s.parse::<u8>().unwrap_or(0).min(4),
        });
    }

    // Legacy 6-column format: id|y|m|d|done|title
    if pipes >= 5 {
        let mut peek = trimmed.splitn(3, '|');
        let _id_p = peek.next()?;
        let second = peek.next()?;
        if !second.contains('-') {
            let mut parts = trimmed.splitn(6, '|');
            let id = parts.next()?.parse::<u32>().ok()?;
            let year = parts.next()?.parse::<u16>().ok()?.clamp(1970, 2099);
            let month = parts.next()?.parse::<u8>().ok()?.clamp(1, 12);
            let day = parts.next()?.parse::<u8>().ok()?.clamp(1, days_in_month(year, month));
            let done_s = parts.next()?;
            let title = parts.next()?;
            let done = done_s == "1" || done_s.eq_ignore_ascii_case("true");
            return Some(ReminderItem {
                id: id.max(1),
                year,
                month,
                day,
                title: String::from(title.trim()),
                done,
                start_min: None,
                duration_min: 60,
                category: 0,
                priority: 0,
                recur: 0,
            });
        }
    }

    // Legacy 4-column format: id|YYYY-MM-DD|done|title
    if pipes >= 3 {
        let mut parts = trimmed.splitn(4, '|');
        let id = parts.next()?.parse::<u32>().unwrap_or(0);
        let date_s = parts.next()?;
        let done_s = parts.next()?;
        let title = parts.next()?;
        let mut dp = date_s.split('-');
        let year = dp.next().and_then(|s| s.parse::<u16>().ok()).unwrap_or(2026).clamp(1970, 2099);
        let month = dp.next().and_then(|s| s.parse::<u8>().ok()).unwrap_or(1).clamp(1, 12);
        let day = dp
            .next()
            .and_then(|s| s.parse::<u8>().ok())
            .unwrap_or(1)
            .clamp(1, days_in_month(year, month));
        let done = done_s == "1" || done_s.eq_ignore_ascii_case("true");
        return Some(ReminderItem {
            id: id.max(1),
            year,
            month,
            day,
            title: String::from(title.trim()),
            done,
            start_min: None,
            duration_min: 60,
            category: 0,
            priority: 0,
            recur: 0,
        });
    }

    None
}

fn parse_reminders_text(text: &str) -> (Vec<ReminderItem>, u32) {
    let mut loaded: Vec<ReminderItem> = Vec::new();
    let mut max_id = 0u32;
    for line in text.lines() {
        if loaded.len() >= MAX_REMINDERS {
            break;
        }
        if let Some(item) = parse_reminder_line(line) {
            if item.id > max_id {
                max_id = item.id;
            }
            loaded.push(item);
        }
    }
    (loaded, max_id)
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
    let (loaded, max_id) = match fs::read_to_string(REMINDERS_DISK_PATH) {
        Some(text) => parse_reminders_text(&text),
        None => (Vec::new(), 0),
    };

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
    let parsed = parse_event_input(title);
    add_reminder_ex(
        year,
        month,
        day,
        &parsed.title,
        parsed.start_min,
        parsed.duration_min,
        CAT_WORK,
        parsed.priority.unwrap_or(0),
        RECUR_NONE,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn add_reminder_ex(
    year: u16,
    month: u8,
    day: u8,
    title: &str,
    start_min: Option<u16>,
    duration_min: u16,
    category: u8,
    priority: u8,
    recur: u8,
) -> Result<u32, &'static str> {
    let clean = title.trim();
    if clean.is_empty() {
        return Err("Reminder text is empty");
    }
    let y = year.clamp(1970, 2099);
    let m = month.clamp(1, 12);
    let d = day.clamp(1, days_in_month(y, m));
    let (id, snapshot) = {
        let mut g = Guard::acquire(&CAL);
        let st = g.state_mut();
        if st.items.len() >= MAX_REMINDERS {
            return Err("Reminder list full");
        }
        let id = st.next_id;
        st.next_id = st.next_id.saturating_add(1);
        st.items.push(ReminderItem {
            id,
            year: y,
            month: m,
            day: d,
            title: String::from(clean),
            done: false,
            start_min: start_min.filter(|&v| v < 1440),
            duration_min: duration_min.clamp(15, 480),
            category: category.min(3),
            priority: priority.min(3),
            recur: recur.min(4),
        });
        st.dirty = true;
        (id, st.items.clone())
    };
    save_to_disk_unlocked(&snapshot);
    serial_println!(
        "[wmos] reminder add ok id={} date={:04}-{:02}-{:02}",
        id,
        y,
        m,
        d
    );
    Ok(id)
}

pub fn update_reminder_by_id(
    id: u32,
    title: &str,
    start_min: Option<u16>,
    duration_min: u16,
    category: u8,
    priority: u8,
    recur: u8,
) -> bool {
    let clean = title.trim();
    if clean.is_empty() {
        return false;
    }
    let (updated, snapshot) = {
        let mut g = Guard::acquire(&CAL);
        let st = g.state_mut();
        let Some(item) = st.items.iter_mut().find(|it| it.id == id) else {
            return false;
        };
        item.title = String::from(clean);
        item.start_min = start_min.filter(|&v| v < 1440);
        item.duration_min = duration_min.clamp(15, 480);
        item.category = category.min(3);
        item.priority = priority.min(3);
        item.recur = recur.min(4);
        st.dirty = true;
        (true, st.items.clone())
    };
    if updated {
        save_to_disk_unlocked(&snapshot);
    }
    updated
}

pub fn toggle_reminder_by_id(id: u32) -> Option<bool> {
    let (new_done, snapshot) = {
        let mut g = Guard::acquire(&CAL);
        let st = g.state_mut();
        let idx = st.items.iter().position(|it| it.id == id)?;
        let was_done = st.items[idx].done;
        st.items[idx].done = !was_done;
        let now_done = st.items[idx].done;

        // Recurrence Auto-Advance: completing an incomplete recurring item spawns the next occurrence.
        if !was_done && now_done && st.items[idx].recur != RECUR_NONE && st.items.len() < MAX_REMINDERS {
            let src = st.items[idx].clone();
            if let Some((ny, nm, nd)) = next_recurrence_date(src.year, src.month, src.day, src.recur) {
                let already_exists = st.items.iter().any(|it| {
                    !it.done
                        && it.year == ny
                        && it.month == nm
                        && it.day == nd
                        && it.title == src.title
                        && it.start_min == src.start_min
                });
                if !already_exists {
                    let next_id = st.next_id;
                    st.next_id = st.next_id.saturating_add(1);
                    st.items.push(ReminderItem {
                        id: next_id,
                        year: ny,
                        month: nm,
                        day: nd,
                        title: src.title,
                        done: false,
                        start_min: src.start_min,
                        duration_min: src.duration_min,
                        category: src.category,
                        priority: src.priority,
                        recur: src.recur,
                    });
                }
            }
        }

        st.dirty = true;
        (now_done, st.items.clone())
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

pub fn timer_adjust_secs(delta: i32) {
    let mut g = Guard::acquire(&CAL);
    let st = g.state_mut();
    let cur = st.timer_rem_secs as i32;
    let next = (cur + delta).clamp(60, 99 * 60) as u32;
    st.timer_rem_secs = next;
    if !st.timer_running || next > st.timer_total_secs {
        st.timer_total_secs = next;
    }
    st.dirty = true;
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

/// Advances the live Focus Timer (and smooth Stopwatch redraw cadence) on desktop ticks.
/// Returns `(changed, just_finished)`.
pub fn timer_poll_tick() -> (bool, bool) {
    let now = pit::ticks();
    let mut timer_changed = false;
    let mut timer_finished = false;
    {
        let mut g = Guard::acquire(&CAL);
        let st = g.state_mut();
        if st.timer_running && now.wrapping_sub(st.timer_last_tick) >= pit::HZ {
            st.timer_last_tick = now;
            if st.timer_rem_secs > 1 {
                st.timer_rem_secs -= 1;
                st.dirty = true;
                timer_changed = true;
            } else {
                st.timer_rem_secs = 0;
                st.timer_running = false;
                st.dirty = true;
                timer_changed = true;
                timer_finished = true;
            }
        }
    }
    if timer_finished {
        serial_println!("[wmos] timer done");
        return (true, true);
    }
    if !timer_changed && SW_ACTIVE_FLAG.load(Ordering::Relaxed) {
        let last = SW_LAST_POLL_TICK.load(Ordering::Relaxed);
        if now.wrapping_sub(last) >= 5 {
            SW_LAST_POLL_TICK.store(now, Ordering::Relaxed);
            return (true, false);
        }
    }
    (timer_changed, false)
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

/// Returns the elevated input box background color for Calendar Reminders across themes.
pub(crate) fn input_surface_color(pal: ThemePalette) -> Color {
    if pal.win_bg.r > 180 {
        Color::rgb(255, 255, 255)
    } else {
        Color::rgb(22, 24, 30)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CalView {
    Month,
    Week,
    Day,
    Clock,
}

impl CalView {
    const ALL: [CalView; 4] = [CalView::Month, CalView::Week, CalView::Day, CalView::Clock];

    fn from_idx(i: usize) -> Self {
        match i {
            1 => CalView::Week,
            2 => CalView::Day,
            3 => CalView::Clock,
            _ => CalView::Month,
        }
    }

    fn label(self) -> &'static str {
        match self {
            CalView::Month => i18n::tr("Month", "月"),
            CalView::Week => i18n::tr("Week", "周"),
            CalView::Day => i18n::tr("Day", "日"),
            CalView::Clock => i18n::tr("Clock", "时钟"),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SmartList {
    Day,
    Today,
    Sched,
    All,
    Done,
}

impl SmartList {
    const ALL: [SmartList; 5] = [
        SmartList::Day,
        SmartList::Today,
        SmartList::Sched,
        SmartList::All,
        SmartList::Done,
    ];

    fn from_idx(i: usize) -> Self {
        match i {
            0 => SmartList::Day,
            1 => SmartList::Today,
            2 => SmartList::Sched,
            4 => SmartList::Done,
            _ => SmartList::All,
        }
    }

    fn label(self) -> &'static str {
        match self {
            SmartList::Day => i18n::tr("Day", "日"),
            SmartList::Today => i18n::tr("Today", "今天"),
            SmartList::Sched => i18n::tr("Sched", "定时"),
            SmartList::All => i18n::tr("All", "全部"),
            SmartList::Done => i18n::tr("Done", "已完"),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ClockSubTab {
    Timer,
    Stopwatch,
    World,
}

impl ClockSubTab {
    fn from_idx(i: usize) -> Self {
        match i {
            1 => ClockSubTab::Stopwatch,
            2 => ClockSubTab::World,
            _ => ClockSubTab::Timer,
        }
    }

    fn idx(self) -> usize {
        match self {
            ClockSubTab::Timer => 0,
            ClockSubTab::Stopwatch => 1,
            ClockSubTab::World => 2,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CalHover {
    None,
    ViewTab(usize),
    PrevYear,
    PrevNav,
    Today,
    NextNav,
    NextYear,
    DayCell(u8),
    WeekCol(usize),
    DayHour(u8),
    ClockSubTab(usize),
    TimerBtn(usize),
    SwBtn(usize),
    SmartFilter(usize),
    ReminderCheck(usize),
    ReminderRow(usize),
    ReminderDel(usize),
    Scrollbar,
    MetaCat(u8),
    MetaRecur,
    MetaCancelEdit,
    InputBox,
    AddBtn,
}

#[derive(Clone, Copy)]
struct Rect {
    x: usize,
    y: usize,
    w: usize,
    h: usize,
}

impl Rect {
    #[inline]
    const fn new(x: usize, y: usize, w: usize, h: usize) -> Self {
        Self { x, y, w, h }
    }

    #[inline]
    const fn contains(self, mx: usize, my: usize) -> bool {
        mx >= self.x && mx < self.x + self.w && my >= self.y && my < self.y + self.h
    }
}

#[derive(Clone, Copy)]
struct CalLayout {
    ox: usize,
    oy: usize,
    cw: usize,
    ch: usize,
    wide: bool,
    left_w: usize,
    seg_x: usize,
    seg_y: usize,
    seg_w: usize,
    seg_h: usize,
    hdr_y: usize,
    hdr_h: usize,
    prev_yr_x: usize,
    prev_x: usize,
    today_x: usize,
    today_w: usize,
    next_x: usize,
    next_yr_x: usize,
    nav_bw: usize,
    content_y: usize,
    left_content_bottom: usize,
    gx: usize,
    gy: usize,
    cell_w: usize,
    cell_h: usize,
    grid_h: usize,
    show_focus_card: bool,
    ty: usize,
    timer_card_h: usize,
    show_reminders: bool,
    rx: usize,
    ry: usize,
    rw: usize,
    rh: usize,
    filter_y: usize,
    filter_h: usize,
    list_y: usize,
    row_h: usize,
    row_stride: usize,
    vis_rows: usize,
    meta_y: usize,
    meta_h: usize,
    inp_y: usize,
    inp_h: usize,
    add_w: usize,
    box_w: usize,
}

impl CalLayout {
    fn compute(win: &Window, active_view: CalView) -> Option<Self> {
        let (ox, oy) = win.client_origin();
        let cw = win.w.saturating_sub(BORDER_W * 2);
        let ch = (win.y + win.h).saturating_sub(oy + BORDER_W);
        if cw < 140 || ch < 140 {
            return None;
        }
        let wide = cw >= 460;
        let left_w = if wide { (cw * 48) / 100 } else { cw };

        let seg_x = ox + 8;
        let seg_y = oy + 6;
        let seg_w = left_w.saturating_sub(16);
        let seg_h = 20usize;

        let hdr_y = oy + 30;
        let hdr_h = 20usize;
        let nav_bw = 20usize;
        let today_w = if left_w >= 260 { 42usize } else { 36usize };
        let prev_yr_x = ox + 8;
        let prev_x = prev_yr_x + nav_bw + 2;
        let next_yr_x = ox + left_w.saturating_sub(8 + nav_bw);
        let next_x = next_yr_x.saturating_sub(nav_bw + 2);
        let today_x = next_x.saturating_sub(today_w + 3);

        let content_y = oy + 54;
        let show_focus_card = wide && active_view == CalView::Month && ch >= 250;
        let timer_card_h = if ch >= 320 { 82usize } else { 68usize };
        let ty = oy + ch.saturating_sub(timer_card_h + 6);

        let left_content_bottom = if wide {
            if show_focus_card {
                ty.saturating_sub(5)
            } else {
                oy + ch.saturating_sub(8)
            }
        } else if active_view == CalView::Clock {
            oy + ch.saturating_sub(8)
        } else {
            oy + ((ch * 50) / 100).max(176).min(ch.saturating_sub(130))
        };

        let gx = ox + 8;
        let gw = left_w.saturating_sub(16);
        let cell_w = (gw / 7).max(18);
        let wd_h = if ch >= 320 { 16usize } else { 14usize };
        let gy = content_y + wd_h;
        let avail_grid_h = left_content_bottom.saturating_sub(gy);
        let cell_h = (avail_grid_h / 6).clamp(18, 28);
        let grid_h = cell_h * 6;

        let show_reminders = wide || active_view != CalView::Clock;
        let rx = if wide { ox + left_w + 10 } else { ox + 10 };
        let rw = if wide {
            cw.saturating_sub(left_w + 20)
        } else {
            cw.saturating_sub(20)
        };
        let ry = if wide { oy + 10 } else { left_content_bottom + 6 };
        let rh = if wide {
            ch.saturating_sub(20)
        } else {
            (oy + ch).saturating_sub(ry + 10)
        };

        let inp_h = 26usize;
        let inp_y = ry + rh.saturating_sub(inp_h + 2);
        let add_w = 56usize;
        let box_w = rw.saturating_sub(add_w + 6);

        let meta_h = 18usize;
        let meta_y = inp_y.saturating_sub(meta_h + 4);

        let filter_y = ry + 20;
        let filter_h = 18usize;
        let list_y = filter_y + filter_h + 5;
        let row_h = 24usize;
        let row_stride = 27usize;
        let list_avail = meta_y.saturating_sub(list_y + 3);
        let vis_rows = (list_avail / row_stride).max(1);

        Some(Self {
            ox,
            oy,
            cw,
            ch,
            wide,
            left_w,
            seg_x,
            seg_y,
            seg_w,
            seg_h,
            hdr_y,
            hdr_h,
            prev_yr_x,
            prev_x,
            today_x,
            today_w,
            next_x,
            next_yr_x,
            nav_bw,
            content_y,
            left_content_bottom,
            gx,
            gy,
            cell_w,
            cell_h,
            grid_h,
            show_focus_card,
            ty,
            timer_card_h,
            show_reminders,
            rx,
            ry,
            rw,
            rh,
            filter_y,
            filter_h,
            list_y,
            row_h,
            row_stride,
            vis_rows,
            meta_y,
            meta_h,
            inp_y,
            inp_h,
            add_w,
            box_w,
        })
    }

    fn seg_rect(&self, idx: usize) -> Rect {
        let inner_w = self.seg_w.saturating_sub(4);
        let sw = inner_w / 4;
        let x = self.seg_x + 2 + idx * sw;
        let w = if idx == 3 {
            (self.seg_x + self.seg_w - 2).saturating_sub(x)
        } else {
            sw
        };
        Rect::new(x, self.seg_y + 2, w, self.seg_h.saturating_sub(4))
    }

    fn filter_rect(&self, idx: usize) -> Rect {
        let gap = 3usize;
        let pw = self.rw.saturating_sub(gap * 4) / 5;
        let x = self.rx + idx * (pw + gap);
        let w = if idx == 4 {
            (self.rx + self.rw).saturating_sub(x)
        } else {
            pw
        };
        Rect::new(x, self.filter_y, w, self.filter_h)
    }

    fn clock_is_stacked(&self) -> bool {
        self.left_content_bottom.saturating_sub(self.content_y) >= 260
    }

    fn clock_subtab_rect(&self, idx: usize) -> Rect {
        let tx = self.ox + 8;
        let tw = self.left_w.saturating_sub(16);
        let sw = tw.saturating_sub(4) / 3;
        let x = tx + 2 + idx * sw;
        let w = if idx == 2 {
            (tx + tw - 2).saturating_sub(x)
        } else {
            sw
        };
        Rect::new(x, self.content_y, w, 18)
    }

    /// Computes Focus Timer button rectangles inside a timer card at `card`:
    /// `[0]=25m, [1]=5m, [2]=15m, [3]=-1m, [4]=+1m, [5]=Start/Pause, [6]=Reset`.
    fn timer_buttons_in(card: Rect) -> (usize, usize, isize, isize, [Rect; 7]) {
        let ring_d = card.h.saturating_sub(10).clamp(48, 76);
        let r_out2 = ring_d as isize;
        let r_in2 = (ring_d.saturating_sub(7)).max(36) as isize;
        let ring_cx = card.x + 8 + ring_d / 2;
        let ring_cy = card.y + card.h / 2;

        let ctrl_x = card.x + 12 + ring_d + 4;
        let ctrl_w = (card.x + card.w).saturating_sub(ctrl_x + 6);
        let gap = 3usize;
        let row_h = (card.h.saturating_sub(10 + gap * 2) / 3).clamp(16, 22);
        let total_rows_h = row_h * 3 + gap * 2;
        let r0_y = card.y + card.h.saturating_sub(total_rows_h) / 2;
        let r1_y = r0_y + row_h + gap;
        let r2_y = r1_y + row_h + gap;

        let w3 = ctrl_w.saturating_sub(gap * 2) / 3;
        let w2 = ctrl_w.saturating_sub(gap) / 2;
        let btns = [
            Rect::new(ctrl_x, r0_y, w3, row_h),
            Rect::new(ctrl_x + w3 + gap, r0_y, w3, row_h),
            Rect::new(ctrl_x + (w3 + gap) * 2, r0_y, ctrl_w.saturating_sub((w3 + gap) * 2), row_h),
            Rect::new(ctrl_x, r1_y, w2, row_h),
            Rect::new(ctrl_x + w2 + gap, r1_y, ctrl_w.saturating_sub(w2 + gap), row_h),
            Rect::new(ctrl_x, r2_y, w2, row_h),
            Rect::new(ctrl_x + w2 + gap, r2_y, ctrl_w.saturating_sub(w2 + gap), row_h),
        ];
        (ring_cx, ring_cy, r_out2, r_in2, btns)
    }

    fn focus_card_rect(&self) -> Rect {
        Rect::new(self.ox + 8, self.ty, self.left_w.saturating_sub(16), self.timer_card_h)
    }

    /// Returns `(timer_card, stopwatch_card, world_card)` for `CalView::Clock` stacked mode.
    fn clock_stacked_cards(&self) -> (Rect, Rect, Rect) {
        let x = self.ox + 8;
        let w = self.left_w.saturating_sub(16);
        let avail = self.left_content_bottom.saturating_sub(self.content_y);
        let gap = 5usize;
        let timer_h = ((avail * 31) / 100).clamp(80, 102);
        let sw_h = ((avail * 29) / 100).clamp(72, 118);
        let world_h = avail.saturating_sub(timer_h + sw_h + gap * 2).max(88);
        let c0 = Rect::new(x, self.content_y, w, timer_h);
        let c1 = Rect::new(x, c0.y + c0.h + gap, w, sw_h);
        let c2 = Rect::new(x, c1.y + c1.h + gap, w, world_h);
        (c0, c1, c2)
    }

    fn clock_single_card(&self) -> Rect {
        let x = self.ox + 8;
        let w = self.left_w.saturating_sub(16);
        let y = self.content_y + 22;
        let h = self.left_content_bottom.saturating_sub(y);
        Rect::new(x, y, w, h)
    }

    /// Returns `[Start/Pause, Lap, Reset]` rectangles for a Stopwatch card.
    fn stopwatch_buttons_in(card: Rect) -> [Rect; 3] {
        let bx = card.x + 8;
        let bw_tot = card.w.saturating_sub(16);
        let gap = 4usize;
        let bw = bw_tot.saturating_sub(gap * 2) / 3;
        let by = card.y + 28;
        let bh = 20usize;
        [
            Rect::new(bx, by, bw, bh),
            Rect::new(bx + bw + gap, by, bw, bh),
            Rect::new(bx + (bw + gap) * 2, by, bw_tot.saturating_sub((bw + gap) * 2), bh),
        ]
    }

    /// Returns `(cat_rects[4], recur_rect, cancel_edit_rect)` in the composer meta strip.
    fn meta_controls(&self, editing: bool) -> ([Rect; 4], Rect, Option<Rect>) {
        let y = self.meta_y;
        let h = self.meta_h;
        let cats = [
            Rect::new(self.rx, y, 16, h),
            Rect::new(self.rx + 17, y, 16, h),
            Rect::new(self.rx + 34, y, 16, h),
            Rect::new(self.rx + 51, y, 16, h),
        ];
        let cancel_w = if editing { 44usize } else { 0usize };
        let recur_w = 56usize;
        let cancel_rect = if editing {
            Some(Rect::new(self.rx + self.rw.saturating_sub(cancel_w), y, cancel_w, h))
        } else {
            None
        };
        let recur_x = if editing {
            self.rx + self.rw.saturating_sub(cancel_w + recur_w + 4)
        } else {
            self.rx + self.rw.saturating_sub(recur_w)
        };
        let recur_rect = Rect::new(recur_x, y, recur_w, h);
        (cats, recur_rect, cancel_rect)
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

/// Draws a pure-integer 4x4 supersampled AA circular progress arc clockwise from 12 o'clock.
#[allow(clippy::too_many_arguments)]
fn draw_progress_ring_aa(
    fb: &mut Framebuffer,
    cx: usize,
    cy: usize,
    r_out2: isize,
    r_in2: isize,
    rem: u32,
    total: u32,
    track_col: Color,
    prog_col: Color,
    is_light: bool,
) {
    let cx2 = (cx as isize) * 2;
    let cy2 = (cy as isize) * 2;
    let track_alpha = if is_light { 165u8 } else { 115u8 };
    fb.draw_ring_aa(cx2, cy2, r_out2, r_in2, track_col, track_alpha);

    let tot = total.max(1) as u64;
    let steps = (((rem as u64).min(tot) * 64 + tot / 2) / tot).min(64) as usize;
    if steps == 0 {
        return;
    }
    if steps >= 64 {
        fb.draw_ring_aa(cx2, cy2, r_out2, r_in2, prog_col, 245);
        return;
    }

    let (ex, ey) = sin_cos_64(steps);
    let ex64 = ex as i64;
    let ey64 = ey as i64;
    let cx8 = cx2 * 4;
    let cy8 = cy2 * 4;
    let ro8 = r_out2 * 4;
    let ri8 = r_in2.max(0) * 4;
    let ro_sq = (ro8 as i64) * (ro8 as i64);
    let ri_sq = (ri8 as i64) * (ri8 as i64);

    let min_x = ((cx2 - r_out2) / 2 - 1).max(0) as usize;
    let max_x = (((cx2 + r_out2) / 2 + 1).min(fb.width() as isize - 1)).max(0) as usize;
    let min_y = ((cy2 - r_out2) / 2 - 1).max(0) as usize;
    let max_y = (((cy2 + r_out2) / 2 + 1).min(fb.height() as isize - 1)).max(0) as usize;

    for py in min_y..=max_y {
        let py8 = (py as isize) * 8;
        for px in min_x..=max_x {
            let px8 = (px as isize) * 8;
            let mut hits = 0u16;
            for sy in 0..4isize {
                let dy = (py8 + sy * 2 + 1 - cy8) as i64;
                let dy2 = dy * dy;
                for sx in 0..4isize {
                    let dx = (px8 + sx * 2 + 1 - cx8) as i64;
                    let d2 = dx * dx + dy2;
                    if d2 <= ro_sq && d2 >= ri_sq {
                        let in_arc = if steps <= 32 {
                            dx >= 0 && (dx * ey64 >= dy * ex64)
                        } else {
                            dx >= 0 || (dx * ey64 >= dy * ex64)
                        };
                        if in_arc {
                            hits += 1;
                        }
                    }
                }
            }
            if hits > 0 {
                let cov = ((hits * 255 + 8) / 16) as u16;
                let eff = ((cov * 245 + 127) / 255) as u8;
                if eff > 0 {
                    fb.blend_pixel(px, py, prog_col, eff);
                }
            }
        }
    }

    // Crisp rounded start & end caps at mid-radius
    let mid_r2 = (r_out2 + r_in2) / 2;
    let cap_r2 = ((r_out2 - r_in2) / 2).max(2);
    fb.draw_circle_aa(cx2, cy2 - mid_r2, cap_r2, prog_col);
    let end_x2 = cx2 + ((mid_r2 as i64 * ex64) / 1024) as isize;
    let end_y2 = cy2 + ((mid_r2 as i64 * ey64) / 1024) as isize;
    fb.draw_circle_aa(end_x2, end_y2, cap_r2, prog_col);
}

/// Filters and chronologically sorts reminders for a Smart List view:
/// active items first by `(year, month, day, start_min, -priority, id)`, completed items at bottom.
fn filter_and_sort_items(
    items: &[ReminderItem],
    list: SmartList,
    sel: (u16, u8, u8),
    today: (u16, u8, u8),
) -> Vec<ReminderItem> {
    let mut out: Vec<ReminderItem> = items
        .iter()
        .filter(|it| match list {
            SmartList::Day => (it.year, it.month, it.day) == sel,
            SmartList::Today => (it.year, it.month, it.day) == today,
            SmartList::Sched => it.start_min.is_some(),
            SmartList::All => true,
            SmartList::Done => it.done,
        })
        .cloned()
        .collect();
    out.sort_by(|a, b| {
        a.done
            .cmp(&b.done)
            .then_with(|| (a.year, a.month, a.day).cmp(&(b.year, b.month, b.day)))
            .then_with(|| a.start_min.unwrap_or(u16::MAX).cmp(&b.start_min.unwrap_or(u16::MAX)))
            .then_with(|| b.priority.cmp(&a.priority))
            .then_with(|| a.id.cmp(&b.id))
    });
    out
}

fn smart_list_counts(items: &[ReminderItem], sel: (u16, u8, u8), today: (u16, u8, u8)) -> [usize; 5] {
    let mut c = [0usize; 5];
    c[3] = items.len();
    for it in items {
        if (it.year, it.month, it.day) == sel {
            c[0] += 1;
        }
        if (it.year, it.month, it.day) == today {
            c[1] += 1;
        }
        if it.start_min.is_some() {
            c[2] += 1;
        }
        if it.done {
            c[4] += 1;
        }
    }
    c
}

fn format_composer_for_edit(item: &ReminderItem) -> String {
    let mut s = String::new();
    if let Some(sm) = item.start_min {
        let em = (sm + item.duration_min) % 1440;
        if item.duration_min != 60 {
            s.push_str(&format!("{}-{} ", format_hhmm(sm), format_hhmm(em)));
        } else {
            s.push_str(&format!("{} ", format_hhmm(sm)));
        }
    }
    s.push_str(&item.title);
    if item.priority > 0 {
        s.push_str(&format!(" !{}", item.priority));
    }
    s
}

pub struct CalendarApp {
    view_year: u16,
    view_month: u8,
    selected_day: u8,
    active_view: CalView,
    smart_list: SmartList,
    clock_subtab: ClockSubTab,
    input_buf: String,
    input_focused: bool,
    composer_category: u8,
    composer_recur: u8,
    editing_id: Option<u32>,
    status: String,
    reminder_scroll: usize,
    last_vis_rows: usize,
    hover: CalHover,
    sw_running: bool,
    sw_start_tick: u64,
    sw_accum_ticks: u64,
    sw_lap_seq: u16,
    sw_laps: Vec<(u16, u64, u64)>,
}

impl CalendarApp {
    pub fn new() -> Self {
        let dt = rtc::read();
        let y = dt.year.clamp(1970, 2099);
        let m = dt.month.clamp(1, 12);
        let d = dt.day.clamp(1, days_in_month(y, m));
        Self {
            view_year: y,
            view_month: m,
            selected_day: d,
            active_view: CalView::Month,
            smart_list: SmartList::All,
            clock_subtab: ClockSubTab::Timer,
            input_buf: String::new(),
            input_focused: false,
            composer_category: CAT_WORK,
            composer_recur: RECUR_NONE,
            editing_id: None,
            status: String::new(),
            reminder_scroll: 0,
            last_vis_rows: 0,
            hover: CalHover::None,
            sw_running: false,
            sw_start_tick: 0,
            sw_accum_ticks: 0,
            sw_lap_seq: 0,
            sw_laps: Vec::new(),
        }
    }

    fn today_tuple() -> (u16, u8, u8) {
        let dt = rtc::read();
        let y = dt.year.clamp(1970, 2099);
        let m = dt.month.clamp(1, 12);
        let d = dt.day.clamp(1, days_in_month(y, m));
        (y, m, d)
    }

    fn selected_tuple(&self) -> (u16, u8, u8) {
        (self.view_year, self.view_month, self.selected_day)
    }

    fn set_date(&mut self, y: u16, m: u8, d: u8) {
        let yc = y.clamp(1970, 2099);
        let mc = m.clamp(1, 12);
        let dc = d.clamp(1, days_in_month(yc, mc));
        self.view_year = yc;
        self.view_month = mc;
        self.selected_day = dc;
    }

    fn jump_today(&mut self) {
        let (y, m, d) = Self::today_tuple();
        self.set_date(y, m, d);
    }

    fn shift_days(&mut self, delta: i32) {
        let (ny, nm, nd) = add_days(self.view_year, self.view_month, self.selected_day, delta);
        self.set_date(ny, nm, nd);
    }

    fn shift_month(&mut self, delta: i32) {
        let mut y = self.view_year as i32;
        let mut m = self.view_month as i32 + delta;
        while m < 1 {
            m += 12;
            y -= 1;
        }
        while m > 12 {
            m -= 12;
            y += 1;
        }
        let yc = y.clamp(1970, 2099) as u16;
        let mc = m as u8;
        let dc = self.selected_day.min(days_in_month(yc, mc));
        self.view_year = yc;
        self.view_month = mc;
        self.selected_day = dc;
    }

    fn shift_year(&mut self, delta: i32) {
        let yc = (self.view_year as i32 + delta).clamp(1970, 2099) as u16;
        let dc = self.selected_day.min(days_in_month(yc, self.view_month));
        self.view_year = yc;
        self.selected_day = dc;
    }

    fn nav_step(&mut self, dir: i32) {
        match self.active_view {
            CalView::Month => self.shift_month(dir),
            CalView::Week => self.shift_days(dir * 7),
            CalView::Day => self.shift_days(dir),
            CalView::Clock => self.shift_month(dir),
        }
    }

    fn stopwatch_elapsed_cs(&self) -> u64 {
        let extra = if self.sw_running {
            pit::ticks().wrapping_sub(self.sw_start_tick)
        } else {
            0
        };
        let total_ticks = self.sw_accum_ticks.saturating_add(extra);
        (total_ticks.saturating_mul(100)) / pit::HZ.max(1)
    }

    fn stopwatch_toggle(&mut self) {
        let now = pit::ticks();
        if self.sw_running {
            self.sw_accum_ticks = self
                .sw_accum_ticks
                .saturating_add(now.wrapping_sub(self.sw_start_tick));
            self.sw_running = false;
            SW_ACTIVE_FLAG.store(false, Ordering::Relaxed);
        } else {
            self.sw_start_tick = now;
            self.sw_running = true;
            SW_LAST_POLL_TICK.store(now, Ordering::Relaxed);
            SW_ACTIVE_FLAG.store(true, Ordering::Relaxed);
        }
    }

    fn stopwatch_lap(&mut self) {
        let cs = self.stopwatch_elapsed_cs();
        if self.sw_running || cs > 0 {
            record_lap_entry(&mut self.sw_laps, &mut self.sw_lap_seq, cs);
        }
    }

    fn stopwatch_reset(&mut self) {
        self.sw_running = false;
        self.sw_accum_ticks = 0;
        self.sw_start_tick = 0;
        self.sw_lap_seq = 0;
        self.sw_laps.clear();
        SW_ACTIVE_FLAG.store(false, Ordering::Relaxed);
    }

    fn visible_reminders(&self) -> Vec<ReminderItem> {
        let items = list_reminders();
        filter_and_sort_items(&items, self.smart_list, self.selected_tuple(), Self::today_tuple())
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
        let parsed = parse_event_input(&self.input_buf);
        if parsed.title.trim().is_empty() {
            return;
        }
        if let Some(eid) = self.editing_id {
            if update_reminder_by_id(
                eid,
                &parsed.title,
                parsed.start_min,
                parsed.duration_min,
                self.composer_category,
                parsed.priority.unwrap_or(0),
                self.composer_recur,
            ) {
                self.status = String::from(i18n::tr("Updated event", "已保存修改"));
            }
            self.editing_id = None;
            self.input_buf.clear();
            return;
        }

        match add_reminder_ex(
            self.view_year,
            self.view_month,
            self.selected_day,
            &parsed.title,
            parsed.start_min,
            parsed.duration_min,
            self.composer_category,
            parsed.priority.unwrap_or(0),
            self.composer_recur,
        ) {
            Ok(_) => {
                self.input_buf.clear();
                self.status = String::from(i18n::tr("Added event", "已添加日程提醒"));
            }
            Err(e) => {
                self.status = String::from(e);
            }
        }
    }

    fn start_inline_edit(&mut self, item: &ReminderItem) {
        self.editing_id = Some(item.id);
        self.composer_category = item.category.min(3);
        self.composer_recur = item.recur.min(3);
        self.input_buf = format_composer_for_edit(item);
        self.input_focused = true;
        self.status = String::from(i18n::tr("Editing item (Enter to save)", "编辑中 (回车保存)"));
    }

    fn cancel_inline_edit(&mut self) {
        self.editing_id = None;
        self.input_buf.clear();
        self.status.clear();
    }

    fn handle_timer_btn(&mut self, idx: usize) {
        match idx {
            0 => timer_start(25 * 60, "Pomodoro"),
            1 => timer_start(5 * 60, "Break"),
            2 => timer_start(15 * 60, "Deep Focus"),
            3 => timer_adjust_secs(-60),
            4 => timer_adjust_secs(60),
            5 => {
                let _ = timer_toggle();
            }
            _ => timer_stop(),
        }
    }

    fn handle_stopwatch_btn(&mut self, idx: usize) {
        match idx {
            0 => self.stopwatch_toggle(),
            1 => self.stopwatch_lap(),
            _ => self.stopwatch_reset(),
        }
    }

    pub fn handle_key(&mut self, ev: KeyEvent) -> bool {
        let nav_allowed = !self.input_focused || self.input_buf.is_empty();
        match ev {
            KeyEvent::Ctrl(b'v') | KeyEvent::Ctrl(b'V') => {
                let clip = clipboard::get();
                self.insert_text(&clip)
            }
            KeyEvent::Ctrl(b't') | KeyEvent::Ctrl(b'T') => {
                self.jump_today();
                true
            }
            KeyEvent::Escape => {
                if self.editing_id.is_some() {
                    self.cancel_inline_edit();
                } else {
                    self.input_focused = false;
                }
                true
            }
            KeyEvent::Left if nav_allowed => {
                self.shift_days(-1);
                true
            }
            KeyEvent::Right if nav_allowed => {
                self.shift_days(1);
                true
            }
            KeyEvent::Up if nav_allowed => {
                self.shift_days(-7);
                true
            }
            KeyEvent::Down if nav_allowed => {
                self.shift_days(7);
                true
            }
            KeyEvent::Char(b't') | KeyEvent::Char(b'T') if !self.input_focused => {
                self.jump_today();
                true
            }
            KeyEvent::Enter => {
                if !self.input_buf.trim().is_empty() {
                    self.commit_input();
                    true
                } else {
                    false
                }
            }
            KeyEvent::Backspace | KeyEvent::Delete => {
                if self.input_focused || !self.input_buf.is_empty() {
                    self.input_buf.pop();
                    true
                } else {
                    false
                }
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

    fn week_dates(&self) -> [(u16, u8, u8); 7] {
        let wd = weekday_sun0(self.view_year, self.view_month, self.selected_day) as i32;
        let mut out = [(self.view_year, self.view_month, self.selected_day); 7];
        for (i, slot) in out.iter_mut().enumerate() {
            *slot = add_days(self.view_year, self.view_month, self.selected_day, i as i32 - wd);
        }
        out
    }

    fn hit_test_hover(&self, lay: &CalLayout, items_len: usize, mx: usize, my: usize) -> CalHover {
        if mx < lay.ox || mx >= lay.ox + lay.cw || my < lay.oy || my >= lay.oy + lay.ch {
            return CalHover::None;
        }

        // Segmented view switcher (Month | Week | Day | Clock)
        for i in 0..4usize {
            if lay.seg_rect(i).contains(mx, my) {
                return CalHover::ViewTab(i);
            }
        }

        // Navigation header (<< < Title Today > >>)
        if my >= lay.hdr_y && my < lay.hdr_y + lay.hdr_h && mx < lay.ox + lay.left_w {
            if mx >= lay.prev_yr_x && mx < lay.prev_yr_x + lay.nav_bw {
                return CalHover::PrevYear;
            }
            if mx >= lay.prev_x && mx < lay.prev_x + lay.nav_bw {
                return CalHover::PrevNav;
            }
            if mx >= lay.today_x && mx < lay.today_x + lay.today_w {
                return CalHover::Today;
            }
            if mx >= lay.next_x && mx < lay.next_x + lay.nav_bw {
                return CalHover::NextNav;
            }
            if mx >= lay.next_yr_x && mx < lay.next_yr_x + lay.nav_bw {
                return CalHover::NextYear;
            }
        }

        // Left-pane view-specific interactive targets
        match self.active_view {
            CalView::Month => {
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
                        return CalHover::DayCell((slot - first_wd + 1) as u8);
                    }
                }
                if lay.show_focus_card {
                    let (_, _, _, _, btns) = CalLayout::timer_buttons_in(lay.focus_card_rect());
                    for (bi, r) in btns.iter().enumerate() {
                        if r.contains(mx, my) {
                            return CalHover::TimerBtn(bi);
                        }
                    }
                }
            }
            CalView::Week => {
                let gutter_w = 24usize;
                let wx = lay.ox + 8 + gutter_w;
                let ww = lay.left_w.saturating_sub(16 + gutter_w);
                let col_w = (ww / 7).max(12);
                if mx >= wx
                    && mx < wx + col_w * 7
                    && my >= lay.content_y
                    && my < lay.left_content_bottom
                {
                    let col = ((mx - wx) / col_w).min(6);
                    return CalHover::WeekCol(col);
                }
            }
            CalView::Day => {
                let banner_h = 18usize;
                let grid_y = lay.content_y + banner_h + 2;
                let grid_h = lay.left_content_bottom.saturating_sub(grid_y);
                if grid_h >= 26
                    && mx >= lay.ox + 8
                    && mx < lay.ox + lay.left_w.saturating_sub(8)
                    && my >= grid_y
                    && my < grid_y + grid_h
                {
                    let hr = (((my - grid_y) * 13) / grid_h).min(12) as u8;
                    return CalHover::DayHour(8 + hr);
                }
            }
            CalView::Clock => {
                if lay.clock_is_stacked() {
                    let (t_card, sw_card, _) = lay.clock_stacked_cards();
                    let (_, _, _, _, t_btns) = CalLayout::timer_buttons_in(t_card);
                    for (bi, r) in t_btns.iter().enumerate() {
                        if r.contains(mx, my) {
                            return CalHover::TimerBtn(bi);
                        }
                    }
                    let sw_btns = CalLayout::stopwatch_buttons_in(sw_card);
                    for (bi, r) in sw_btns.iter().enumerate() {
                        if r.contains(mx, my) {
                            return CalHover::SwBtn(bi);
                        }
                    }
                } else {
                    for i in 0..3usize {
                        if lay.clock_subtab_rect(i).contains(mx, my) {
                            return CalHover::ClockSubTab(i);
                        }
                    }
                    let card = lay.clock_single_card();
                    match self.clock_subtab {
                        ClockSubTab::Timer => {
                            let (_, _, _, _, t_btns) = CalLayout::timer_buttons_in(card);
                            for (bi, r) in t_btns.iter().enumerate() {
                                if r.contains(mx, my) {
                                    return CalHover::TimerBtn(bi);
                                }
                            }
                        }
                        ClockSubTab::Stopwatch => {
                            let sw_btns = CalLayout::stopwatch_buttons_in(card);
                            for (bi, r) in sw_btns.iter().enumerate() {
                                if r.contains(mx, my) {
                                    return CalHover::SwBtn(bi);
                                }
                            }
                        }
                        ClockSubTab::World => {}
                    }
                }
            }
        }

        if !lay.show_reminders || lay.rh < 56 || lay.rw < 80 {
            return CalHover::None;
        }

        // Smart List filter pills
        for i in 0..5usize {
            if lay.filter_rect(i).contains(mx, my) {
                return CalHover::SmartFilter(i);
            }
        }

        // Composer meta controls (category dots, recurrence pill, cancel edit)
        let (cat_rects, recur_rect, cancel_rect) = lay.meta_controls(self.editing_id.is_some());
        for (ci, r) in cat_rects.iter().enumerate() {
            if r.contains(mx, my) {
                return CalHover::MetaCat(ci as u8);
            }
        }
        if recur_rect.contains(mx, my) {
            return CalHover::MetaRecur;
        }
        if let Some(cr) = cancel_rect {
            if cr.contains(mx, my) {
                return CalHover::MetaCancelEdit;
            }
        }

        // Bottom input + Add/Save button
        if my >= lay.inp_y && my < lay.inp_y + lay.inp_h {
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
            && my < lay.meta_y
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
        if my >= lay.list_y && my < lay.meta_y && mx >= lay.rx && mx < lay.rx + row_w {
            let rel_y = my - lay.list_y;
            let vis_i = rel_y / lay.row_stride;
            if vis_i < lay.vis_rows && (rel_y % lay.row_stride) < lay.row_h {
                let real_idx = eff_scroll + vis_i;
                if real_idx < items_len {
                    if mx >= lay.rx + row_w.saturating_sub(22) {
                        return CalHover::ReminderDel(real_idx);
                    }
                    if mx < lay.rx + 26 {
                        return CalHover::ReminderCheck(real_idx);
                    }
                    return CalHover::ReminderRow(real_idx);
                }
            }
        }

        CalHover::None
    }

    pub fn handle_click(&mut self, win: &Window, mx: usize, my: usize) -> bool {
        let Some(lay) = CalLayout::compute(win, self.active_view) else {
            return false;
        };
        self.last_vis_rows = lay.vis_rows;
        if mx < lay.ox || mx >= lay.ox + lay.cw || my < lay.oy || my >= lay.oy + lay.ch {
            return false;
        }

        // 1. Segmented view switcher (Month | Week | Day | Clock)
        for i in 0..4usize {
            if lay.seg_rect(i).contains(mx, my) {
                self.active_view = CalView::from_idx(i);
                self.input_focused = false;
                return true;
            }
        }

        // 2. Navigation header (<< < Title Today > >>)
        if my >= lay.hdr_y && my < lay.hdr_y + lay.hdr_h && mx < lay.ox + lay.left_w {
            if mx >= lay.prev_yr_x && mx < lay.prev_yr_x + lay.nav_bw {
                self.shift_year(-1);
                self.input_focused = false;
                return true;
            }
            if mx >= lay.prev_x && mx < lay.prev_x + lay.nav_bw {
                self.nav_step(-1);
                self.input_focused = false;
                return true;
            }
            if mx >= lay.today_x && mx < lay.today_x + lay.today_w {
                self.jump_today();
                self.input_focused = false;
                return true;
            }
            if mx >= lay.next_x && mx < lay.next_x + lay.nav_bw {
                self.nav_step(1);
                self.input_focused = false;
                return true;
            }
            if mx >= lay.next_yr_x && mx < lay.next_yr_x + lay.nav_bw {
                self.shift_year(1);
                self.input_focused = false;
                return true;
            }
        }

        // 3. Left-pane view interactions
        match self.active_view {
            CalView::Month => {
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
                    } else if slot < first_wd + max_d {
                        self.selected_day = (slot - first_wd + 1) as u8;
                    } else {
                        let next_d = (slot - (first_wd + max_d) + 1) as u8;
                        self.shift_month(1);
                        let new_max = days_in_month(self.view_year, self.view_month);
                        self.selected_day = next_d.clamp(1, new_max);
                    }
                    self.input_focused = false;
                    return true;
                }
                if lay.show_focus_card {
                    let (_, _, _, _, btns) = CalLayout::timer_buttons_in(lay.focus_card_rect());
                    for (bi, r) in btns.iter().enumerate() {
                        if r.contains(mx, my) {
                            self.handle_timer_btn(bi);
                            self.input_focused = false;
                            return true;
                        }
                    }
                }
            }
            CalView::Week => {
                let gutter_w = 24usize;
                let wx = lay.ox + 8 + gutter_w;
                let ww = lay.left_w.saturating_sub(16 + gutter_w);
                let col_w = (ww / 7).max(12);
                if mx >= wx
                    && mx < wx + col_w * 7
                    && my >= lay.content_y
                    && my < lay.left_content_bottom
                {
                    let col = ((mx - wx) / col_w).min(6);
                    let dates = self.week_dates();
                    let (wy, wm, wd) = dates[col];
                    self.set_date(wy, wm, wd);
                    self.input_focused = false;
                    return true;
                }
            }
            CalView::Day => {
                let banner_h = 18usize;
                let grid_y = lay.content_y + banner_h + 2;
                let grid_h = lay.left_content_bottom.saturating_sub(grid_y);
                if grid_h >= 26
                    && mx >= lay.ox + 8
                    && mx < lay.ox + lay.left_w.saturating_sub(8)
                    && my >= grid_y
                    && my < grid_y + grid_h
                {
                    let sel = self.selected_tuple();
                    let items = list_reminders();
                    let click_min = 480u16 + (((my - grid_y) * 780) / grid_h).min(779) as u16;
                    // Check if user clicked an existing timed event card first
                    let hit_ev = items.iter().find(|it| {
                        (it.year, it.month, it.day) == sel
                            && it.start_min.map_or(false, |sm| {
                                let em = sm.saturating_add(it.duration_min.max(30));
                                click_min >= sm && click_min < em
                            })
                    });
                    if let Some(ev_item) = hit_ev {
                        self.start_inline_edit(ev_item);
                        return true;
                    }
                    // Empty hour row: prefill "HH:00 " into quick-add composer!
                    let hr = (((my - grid_y) * 13) / grid_h).min(12) as u8 + 8;
                    self.editing_id = None;
                    self.input_buf = format!("{:02}:00 ", hr);
                    self.input_focused = true;
                    self.status = format!(
                        "{} {:02}:00",
                        i18n::tr("New event at", "新建日程"),
                        hr
                    );
                    return true;
                }
            }
            CalView::Clock => {
                if lay.clock_is_stacked() {
                    let (t_card, sw_card, _) = lay.clock_stacked_cards();
                    let (_, _, _, _, t_btns) = CalLayout::timer_buttons_in(t_card);
                    for (bi, r) in t_btns.iter().enumerate() {
                        if r.contains(mx, my) {
                            self.handle_timer_btn(bi);
                            self.input_focused = false;
                            return true;
                        }
                    }
                    let sw_btns = CalLayout::stopwatch_buttons_in(sw_card);
                    for (bi, r) in sw_btns.iter().enumerate() {
                        if r.contains(mx, my) {
                            self.handle_stopwatch_btn(bi);
                            self.input_focused = false;
                            return true;
                        }
                    }
                } else {
                    for i in 0..3usize {
                        if lay.clock_subtab_rect(i).contains(mx, my) {
                            self.clock_subtab = ClockSubTab::from_idx(i);
                            self.input_focused = false;
                            return true;
                        }
                    }
                    let card = lay.clock_single_card();
                    match self.clock_subtab {
                        ClockSubTab::Timer => {
                            let (_, _, _, _, t_btns) = CalLayout::timer_buttons_in(card);
                            for (bi, r) in t_btns.iter().enumerate() {
                                if r.contains(mx, my) {
                                    self.handle_timer_btn(bi);
                                    self.input_focused = false;
                                    return true;
                                }
                            }
                        }
                        ClockSubTab::Stopwatch => {
                            let sw_btns = CalLayout::stopwatch_buttons_in(card);
                            for (bi, r) in sw_btns.iter().enumerate() {
                                if r.contains(mx, my) {
                                    self.handle_stopwatch_btn(bi);
                                    self.input_focused = false;
                                    return true;
                                }
                            }
                        }
                        ClockSubTab::World => {}
                    }
                }
            }
        }

        if !lay.show_reminders || lay.rh < 56 || lay.rw < 80 {
            return false;
        }

        // 4. Smart List filter pills
        for i in 0..5usize {
            if lay.filter_rect(i).contains(mx, my) {
                self.smart_list = SmartList::from_idx(i);
                self.reminder_scroll = 0;
                return true;
            }
        }

        // 5. Composer meta controls (category color dots, recurrence cycle pill, cancel edit)
        let (cat_rects, recur_rect, cancel_rect) = lay.meta_controls(self.editing_id.is_some());
        for (ci, r) in cat_rects.iter().enumerate() {
            if r.contains(mx, my) {
                self.composer_category = ci as u8;
                return true;
            }
        }
        if recur_rect.contains(mx, my) {
            self.composer_recur = (self.composer_recur + 1) % 4;
            return true;
        }
        if let Some(cr) = cancel_rect {
            if cr.contains(mx, my) {
                self.cancel_inline_edit();
                return true;
            }
        }

        // 6. Bottom input + Add/Save button
        if my >= lay.inp_y && my < lay.inp_y + lay.inp_h && mx >= lay.rx && mx < lay.rx + lay.rw {
            if mx >= lay.rx + lay.box_w + 6 {
                self.commit_input();
            } else {
                self.input_focused = true;
            }
            return true;
        }

        // 7. Reminder rows: left checkbox toggles (+ recurrence auto-advance), middle opens inline edit, right X deletes
        let items = self.visible_reminders();
        let has_sb = items.len() > lay.vis_rows;
        let row_w = if has_sb {
            lay.rw.saturating_sub(10)
        } else {
            lay.rw
        };
        let max_scroll = items.len().saturating_sub(lay.vis_rows);
        self.reminder_scroll = self.reminder_scroll.min(max_scroll);
        if my >= lay.list_y && my < lay.meta_y && mx >= lay.rx && mx < lay.rx + row_w {
            let rel_y = my - lay.list_y;
            let vis_i = rel_y / lay.row_stride;
            if vis_i < lay.vis_rows && (rel_y % lay.row_stride) < lay.row_h {
                let real_idx = self.reminder_scroll + vis_i;
                if let Some(item) = items.get(real_idx) {
                    if mx >= lay.rx + row_w.saturating_sub(22) {
                        if self.editing_id == Some(item.id) {
                            self.cancel_inline_edit();
                        }
                        delete_reminder_by_id(item.id);
                        let new_len = items.len().saturating_sub(1);
                        self.reminder_scroll =
                            self.reminder_scroll.min(new_len.saturating_sub(lay.vis_rows));
                    } else if mx < lay.rx + 26 {
                        toggle_reminder_by_id(item.id);
                    } else {
                        self.start_inline_edit(item);
                    }
                    return true;
                }
            }
        }

        false
    }

    #[allow(dead_code)]
    pub fn poll_tick(&mut self) -> bool {
        if self.sw_running {
            return true;
        }
        let (_, timer_running, _, _) = live_timer_state();
        timer_running
    }

    pub fn scroll_by(&mut self, delta: i32) -> bool {
        if delta == 0 {
            return false;
        }
        let total = self.visible_reminders().len();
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
        let Some(lay) = CalLayout::compute(win, self.active_view) else {
            return self.clear_hover();
        };
        self.last_vis_rows = lay.vis_rows;
        let items_len = self.visible_reminders().len();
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
        let Some(lay) = CalLayout::compute(win, self.active_view) else {
            return false;
        };
        lay.show_reminders
            && lay.rh >= 56
            && lay.rw >= 80
            && mx >= lay.rx
            && mx < lay.rx + lay.box_w
            && my >= lay.inp_y
            && my < lay.inp_y + lay.inp_h
    }

    fn draw_nav_button(
        &self,
        fb: &mut Framebuffer,
        x: usize,
        y: usize,
        w: usize,
        h: usize,
        hovered: bool,
        is_light: bool,
        pal: ThemePalette,
        kind: u8, // 0=<<, 1=<, 2=>, 3=>>
    ) {
        let bg = if hovered {
            if is_light {
                Color::rgb(218, 224, 236)
            } else {
                pal.bar_bg.lighten(26)
            }
        } else if is_light {
            Color::rgb(246, 248, 252)
        } else {
            pal.bar_bg
        };
        fb.fill_rounded_rect(x, y, w, h, 5, bg);
        if is_light || hovered {
            fb.draw_rounded_rect_outline(x, y, w, h, 5, pal.win_border);
        }
        let cx = (x + w / 2) as i64;
        let cy = (y + h / 2) as i64;
        match kind {
            0 => {
                fb.draw_line_aa(cx, cy - 3, cx - 3, cy, 11, pal.text_primary, 240);
                fb.draw_line_aa(cx - 3, cy, cx, cy + 3, 11, pal.text_primary, 240);
                fb.draw_line_aa(cx + 4, cy - 3, cx + 1, cy, 11, pal.text_primary, 240);
                fb.draw_line_aa(cx + 1, cy, cx + 4, cy + 3, 11, pal.text_primary, 240);
            }
            1 => {
                fb.draw_line_aa(cx + 2, cy - 4, cx - 2, cy, 12, pal.text_primary, 240);
                fb.draw_line_aa(cx - 2, cy, cx + 2, cy + 4, 12, pal.text_primary, 240);
            }
            2 => {
                fb.draw_line_aa(cx - 2, cy - 4, cx + 2, cy, 12, pal.text_primary, 240);
                fb.draw_line_aa(cx + 2, cy, cx - 2, cy + 4, 12, pal.text_primary, 240);
            }
            _ => {
                fb.draw_line_aa(cx - 4, cy - 3, cx - 1, cy, 11, pal.text_primary, 240);
                fb.draw_line_aa(cx - 1, cy, cx - 4, cy + 3, 11, pal.text_primary, 240);
                fb.draw_line_aa(cx, cy - 3, cx + 3, cy, 11, pal.text_primary, 240);
                fb.draw_line_aa(cx + 3, cy, cx, cy + 3, 11, pal.text_primary, 240);
            }
        }
    }

    fn draw_focus_timer_card(
        &self,
        fb: &mut Framebuffer,
        card: Rect,
        pal: ThemePalette,
        is_light: bool,
    ) {
        let (t_str, t_run, rem, tot) = live_timer_state();
        let card_bg = if is_light {
            Color::rgb(250, 251, 254)
        } else {
            Color::rgb(30, 34, 46)
        };
        let border_col = if t_run {
            Color::rgb(255, 159, 10)
        } else {
            pal.win_border
        };
        fb.fill_rounded_rect(card.x, card.y, card.w, card.h, 10, card_bg);
        fb.draw_rounded_rect_outline(card.x, card.y, card.w, card.h, 10, border_col);

        let (ring_cx, ring_cy, r_out2, r_in2, btns) = CalLayout::timer_buttons_in(card);
        let track_col = if is_light {
            Color::rgb(218, 224, 236)
        } else {
            Color::rgb(52, 58, 76)
        };
        let prog_col = if t_run {
            Color::rgb(255, 159, 10)
        } else {
            pal.accent
        };
        draw_progress_ring_aa(
            fb, ring_cx, ring_cy, r_out2, r_in2, rem, tot, track_col, prog_col, is_light,
        );

        // 22px TrueType countdown centered inside the circular progress ring
        let ring_box_w = (r_in2 as usize).max(48);
        let px_sz: u16 = if r_out2 >= 62 { 22 } else { 15 };
        draw_ttf_centered(
            fb,
            ring_cx.saturating_sub(ring_box_w / 2),
            ring_cy.saturating_sub(px_sz as usize / 2 + 1),
            ring_box_w,
            px_sz as usize + 2,
            &t_str,
            px_sz,
            if t_run {
                Color::rgb(255, 159, 10)
            } else {
                pal.text_primary
            },
        );

        let pill_bg = |hovered: bool| -> Color {
            if hovered {
                if is_light {
                    Color::rgb(218, 224, 236)
                } else {
                    pal.bar_bg.lighten(26)
                }
            } else if is_light {
                Color::rgb(242, 245, 250)
            } else {
                pal.bar_bg
            }
        };

        let labels = [
            "25m",
            "5m",
            "15m",
            "-1m",
            "+1m",
            if t_run {
                i18n::tr("Pause", "暂停")
            } else {
                i18n::tr("Start", "开始")
            },
            i18n::tr("Reset", "重置"),
        ];
        for (bi, &lbl) in labels.iter().enumerate() {
            let r = btns[bi];
            let hov = self.hover == CalHover::TimerBtn(bi);
            let bg = if bi == 5 {
                let base = if t_run {
                    Color::rgb(234, 88, 12)
                } else {
                    Color::rgb(48, 209, 88)
                };
                if hov { base.lighten(22) } else { base }
            } else {
                pill_bg(hov)
            };
            fb.fill_rounded_rect(r.x, r.y, r.w, r.h, 5, bg);
            if bi != 5 && (is_light || hov) {
                fb.draw_rounded_rect_outline(r.x, r.y, r.w, r.h, 5, pal.win_border);
            }
            let fg = if bi == 5 { color::WHITE } else { pal.text_primary };
            draw_ttf_centered(fb, r.x, r.y, r.w, r.h, lbl, 10, fg);
        }
    }

    fn draw_stopwatch_card(
        &self,
        fb: &mut Framebuffer,
        card: Rect,
        pal: ThemePalette,
        is_light: bool,
    ) {
        let card_bg = if is_light {
            Color::rgb(250, 251, 254)
        } else {
            Color::rgb(30, 34, 46)
        };
        let border_col = if self.sw_running {
            Color::rgb(48, 209, 88)
        } else {
            pal.win_border
        };
        fb.fill_rounded_rect(card.x, card.y, card.w, card.h, 10, card_bg);
        fb.draw_rounded_rect_outline(card.x, card.y, card.w, card.h, 10, border_col);

        let cs = self.stopwatch_elapsed_cs();
        let readout = format_stopwatch_cs(cs);
        draw_ttf_vcenter(
            fb,
            card.x + 10,
            card.y + 4,
            22,
            card.w.saturating_sub(110),
            i18n::tr("Stopwatch", "秒表"),
            11,
            pal.text_muted,
        );
        let rw = ttf::text_width_px(&readout, 18);
        let rx = card.x + card.w.saturating_sub(rw + 10);
        draw_ttf_vcenter(
            fb,
            rx,
            card.y + 3,
            22,
            rw + 4,
            &readout,
            18,
            if self.sw_running {
                Color::rgb(48, 209, 88)
            } else {
                pal.text_primary
            },
        );

        let btns = CalLayout::stopwatch_buttons_in(card);
        let labels = [
            if self.sw_running {
                i18n::tr("Pause", "暂停")
            } else {
                i18n::tr("Start", "开始")
            },
            i18n::tr("Lap", "计次"),
            i18n::tr("Reset", "重置"),
        ];
        for (bi, &lbl) in labels.iter().enumerate() {
            let r = btns[bi];
            let hov = self.hover == CalHover::SwBtn(bi);
            let bg = match bi {
                0 => {
                    let base = if self.sw_running {
                        Color::rgb(234, 88, 12)
                    } else {
                        Color::rgb(48, 209, 88)
                    };
                    if hov { base.lighten(20) } else { base }
                }
                1 => {
                    let base = pal.accent;
                    if hov { base.lighten(20) } else { base }
                }
                _ => {
                    if hov {
                        if is_light { Color::rgb(218, 224, 236) } else { pal.bar_bg.lighten(24) }
                    } else if is_light {
                        Color::rgb(242, 245, 250)
                    } else {
                        pal.bar_bg
                    }
                }
            };
            fb.fill_rounded_rect(r.x, r.y, r.w, r.h, 5, bg);
            if bi == 2 && (is_light || hov) {
                fb.draw_rounded_rect_outline(r.x, r.y, r.w, r.h, 5, pal.win_border);
            }
            let fg = if bi < 2 { color::WHITE } else { pal.text_primary };
            draw_ttf_centered(fb, r.x, r.y, r.w, r.h, lbl, 10, fg);
        }

        // Lap list (newest first, up to available card height)
        let lap_top = card.y + 52;
        let avail_h = (card.y + card.h).saturating_sub(lap_top + 4);
        let max_vis = avail_h / 14;
        if self.sw_laps.is_empty() && max_vis > 0 {
            draw_ttf_centered(
                fb,
                card.x + 8,
                lap_top,
                card.w.saturating_sub(16),
                14,
                i18n::tr("Tap Lap to record splits (up to 8)", "点击计次记录分段 (最多 8 次)"),
                10,
                pal.text_muted,
            );
        } else if max_vis > 0 {
            let min_split = self.sw_laps.iter().map(|&(_, _, sp)| sp).min().unwrap_or(0);
            let max_split = self.sw_laps.iter().map(|&(_, _, sp)| sp).max().unwrap_or(0);
            let highlight_ext = self.sw_laps.len() >= 2 && min_split != max_split;
            for (i, &(num, cum, split)) in self.sw_laps.iter().rev().take(max_vis).enumerate() {
                let ly = lap_top + i * 14;
                let col = if highlight_ext && split == min_split {
                    Color::rgb(48, 209, 88)
                } else if highlight_ext && split == max_split {
                    Color::rgb(255, 69, 58)
                } else {
                    pal.text_primary
                };
                let left_s = format!("#{} +{}", num, format_stopwatch_cs(split));
                let right_s = format_stopwatch_cs(cum);
                let rw = ttf::text_width_px(&right_s, 10);
                draw_ttf_vcenter(
                    fb,
                    card.x + 10,
                    ly,
                    14,
                    card.w.saturating_sub(rw + 24),
                    &left_s,
                    10,
                    col,
                );
                draw_ttf_vcenter(
                    fb,
                    card.x + card.w.saturating_sub(rw + 10),
                    ly,
                    14,
                    rw + 4,
                    &right_s,
                    10,
                    pal.text_muted,
                );
            }
        }
    }

    fn draw_world_clock_card(
        &self,
        fb: &mut Framebuffer,
        card: Rect,
        dt: rtc::RtcDateTime,
        pal: ThemePalette,
        is_light: bool,
    ) {
        let card_bg = if is_light {
            Color::rgb(250, 251, 254)
        } else {
            Color::rgb(30, 34, 46)
        };
        fb.fill_rounded_rect(card.x, card.y, card.w, card.h, 10, card_bg);
        fb.draw_rounded_rect_outline(card.x, card.y, card.w, card.h, 10, pal.win_border);

        draw_ttf_vcenter(
            fb,
            card.x + 10,
            card.y + 3,
            15,
            card.w.saturating_sub(20),
            i18n::tr("World Clock (UTC)", "世界时钟 (UTC)"),
            10,
            pal.text_muted,
        );

        let clocks = compute_world_clocks(dt.hour, dt.minute);
        let rows_y = card.y + 19;
        let rows_h = (card.y + card.h).saturating_sub(rows_y + 4);
        let row_h = (rows_h / 5).clamp(14, 24);

        for (i, entry) in clocks.iter().enumerate() {
            let ry = rows_y + i * row_h;
            if ry + 12 > card.y + card.h {
                break;
            }
            if i > 0 {
                fb.fill_rect_alpha(
                    card.x + 10,
                    ry,
                    card.w.saturating_sub(20),
                    1,
                    pal.win_border,
                    70,
                );
            }
            // Sun (amber) / Moon (indigo) day-night indicator dot
            let dot_col = if entry.is_daytime {
                Color::rgb(255, 159, 10)
            } else {
                Color::rgb(94, 92, 230)
            };
            let dcx2 = (card.x + 15) as isize * 2;
            let dcy2 = (ry + row_h / 2) as isize * 2;
            fb.draw_circle_aa_alpha(dcx2, dcy2, 8, dot_col, 48);
            fb.draw_circle_aa(dcx2, dcy2, 5, dot_col);

            let city = if i18n::is_zh() {
                entry.city_zh
            } else {
                entry.city_en
            };
            let day_tag = match entry.day_offset {
                1 => "+1d",
                -1 => "-1d",
                _ => i18n::tr("Today", "今天"),
            };
            let off_s = if entry.offset_hours >= 0 {
                format!("UTC+{} · {}", entry.offset_hours, day_tag)
            } else {
                format!("UTC{} · {}", entry.offset_hours, day_tag)
            };
            let time_s = format!("{:02}:{:02}", entry.hour, entry.minute);
            let tw = ttf::text_width_px(&time_s, 12).max(34);
            let tx = card.x + card.w.saturating_sub(tw + 10);

            let city_w = ttf::text_width_px(city, 11).min(78);
            draw_ttf_vcenter(fb, card.x + 24, ry, row_h, city_w + 4, city, 11, pal.text_primary);
            let off_x = card.x + 24 + city_w + 5;
            if tx > off_x + 20 {
                draw_ttf_vcenter(
                    fb,
                    off_x,
                    ry,
                    row_h,
                    tx.saturating_sub(off_x + 4),
                    &off_s,
                    9,
                    pal.text_muted,
                );
            }
            draw_ttf_vcenter(fb, tx, ry, row_h, tw + 4, &time_s, 12, pal.text_primary);
        }
    }

    fn draw_month_view(
        &self,
        fb: &mut Framebuffer,
        lay: &CalLayout,
        items: &[ReminderItem],
        dt: rtc::RtcDateTime,
        pal: ThemePalette,
        is_light: bool,
    ) {
        // Weekday strip
        let wdays_zh = ["日", "一", "二", "三", "四", "五", "六"];
        let wdays_en = ["Su", "Mo", "Tu", "We", "Th", "Fr", "Sa"];
        for c in 0..7usize {
            let lbl = if i18n::is_zh() { wdays_zh[c] } else { wdays_en[c] };
            let col = if c == 0 || c == 6 {
                Color::rgb(235, 92, 82)
            } else {
                pal.text_muted
            };
            draw_ttf_centered(
                fb,
                lay.gx + c * lay.cell_w,
                lay.content_y,
                lay.cell_w,
                lay.gy.saturating_sub(lay.content_y),
                lbl,
                10,
                col,
            );
        }

        // 6-row month grid with up to 3 distinct multi-color category dots per date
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
        let circle_r2 = if lay.cell_h >= 24 { 16isize } else { 13isize };

        for slot in 0..42usize {
            let row = slot / 7;
            let col = slot % 7;
            let cx = lay.gx + col * lay.cell_w;
            let cy = lay.gy + row * lay.cell_h;
            let text_box_h = lay.cell_h.saturating_sub(4);
            let center_x2 = (cx + lay.cell_w / 2) as isize * 2;
            let center_y2 = (cy + text_box_h / 2) as isize * 2;

            if slot < first_wd {
                let d_prev = prev_max.saturating_sub(first_wd - 1 - slot);
                let dstr = format!("{}", d_prev);
                draw_ttf_centered(fb, cx, cy, lay.cell_w, text_box_h, &dstr, 11, adj_fg);
                continue;
            }
            if slot >= first_wd + max_d {
                let d_next = slot - (first_wd + max_d) + 1;
                let dstr = format!("{}", d_next);
                draw_ttf_centered(fb, cx, cy, lay.cell_w, text_box_h, &dstr, 11, adj_fg);
                continue;
            }

            let d = (slot - first_wd + 1) as u8;
            let is_today =
                self.view_year == dt.year && self.view_month == dt.month && d == dt.day;
            let is_sel = d == self.selected_day;
            let is_hov = self.hover == CalHover::DayCell(d);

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
            draw_ttf_centered(fb, cx, cy, lay.cell_w, text_box_h, &dstr, 11, fg);

            // Collect up to 3 distinct multi-color category dots for events/reminders on this date
            let mut dot_cats = [0u8; 3];
            let mut dot_n = 0usize;
            for it in items {
                if it.year == self.view_year && it.month == self.view_month && it.day == d && !it.done {
                    let c = it.category.min(3);
                    if !dot_cats[..dot_n].contains(&c) {
                        dot_cats[dot_n] = c;
                        dot_n += 1;
                        if dot_n >= 3 {
                            break;
                        }
                    }
                }
            }
            if dot_n > 0 {
                let dot_y2 = (cy + lay.cell_h.saturating_sub(2)) as isize * 2;
                let step2 = 8isize; // 4px spacing in half-pixel coords
                let start_x2 = center_x2 - ((dot_n as isize - 1) * step2) / 2;
                for (di, &cat) in dot_cats[..dot_n].iter().enumerate() {
                    fb.draw_circle_aa(start_x2 + di as isize * step2, dot_y2, 3, category_color(cat));
                }
            }
        }

        if lay.show_focus_card {
            self.draw_focus_timer_card(fb, lay.focus_card_rect(), pal, is_light);
        }
    }

    fn draw_week_view(
        &self,
        fb: &mut Framebuffer,
        lay: &CalLayout,
        items: &[ReminderItem],
        dt: rtc::RtcDateTime,
        pal: ThemePalette,
        is_light: bool,
    ) {
        let dates = self.week_dates();
        let gutter_w = 24usize;
        let wx = lay.ox + 8 + gutter_w;
        let ww = lay.left_w.saturating_sub(16 + gutter_w);
        let col_w = (ww / 7).max(12);
        let head_h = 26usize;
        let grid_y = lay.content_y + head_h;
        let grid_h = lay.left_content_bottom.saturating_sub(grid_y).max(48);

        let wdays_zh = ["日", "一", "二", "三", "四", "五", "六"];
        let wdays_en = ["S", "M", "T", "W", "T", "F", "S"];
        let sel = self.selected_tuple();
        let today = (dt.year, dt.month, dt.day);

        // 7-column header pills
        for (c, &(y, m, d)) in dates.iter().enumerate() {
            let cx = wx + c * col_w;
            let is_today = (y, m, d) == today;
            let is_sel = (y, m, d) == sel;
            let is_hov = self.hover == CalHover::WeekCol(c);

            if is_sel {
                fb.fill_rect_alpha(cx, grid_y, col_w, grid_h, pal.accent, if is_light { 16 } else { 22 });
            } else if is_hov {
                let hc = if is_light { Color::rgb(0, 0, 0) } else { Color::rgb(255, 255, 255) };
                fb.fill_rect_alpha(cx, grid_y, col_w, grid_h, hc, 10);
            }

            let wd_lbl = if i18n::is_zh() { wdays_zh[c] } else { wdays_en[c] };
            let wd_col = if is_today {
                Color::rgb(255, 59, 48)
            } else if c == 0 || c == 6 {
                Color::rgb(235, 92, 82)
            } else {
                pal.text_muted
            };
            draw_ttf_centered(fb, cx, lay.content_y, col_w, 10, wd_lbl, 9, wd_col);

            let pill_y = lay.content_y + 11;
            let pill_h = 13usize;
            if is_today {
                fb.fill_rounded_rect(cx + 2, pill_y, col_w.saturating_sub(4), pill_h, 6, Color::rgb(255, 59, 48));
            } else if is_sel {
                fb.fill_rounded_rect(cx + 2, pill_y, col_w.saturating_sub(4), pill_h, 6, pal.accent);
            }
            let dstr = format!("{}", d);
            let dfg = if is_today || is_sel { color::WHITE } else { pal.text_primary };
            draw_ttf_centered(fb, cx, pill_y, col_w, pill_h, &dstr, 10, dfg);

            // Vertical column divider
            fb.fill_rect_alpha(cx, grid_y, 1, grid_h, pal.win_border, 65);
        }

        // Hourly grid lines (08:00..20:00, 12 hours)
        let label_step = if grid_h >= 180 { 1usize } else { 2usize };
        for h_off in 0..=12usize {
            let y = grid_y + (h_off * grid_h) / 12;
            fb.fill_rect_alpha(wx, y, col_w * 7, 1, pal.win_border, if h_off % 2 == 0 { 90 } else { 45 });
            if h_off < 12 && h_off % label_step == 0 {
                let lbl = format!("{:02}", 8 + h_off);
                draw_ttf_vcenter(fb, lay.ox + 8, y.saturating_sub(5), 11, gutter_w - 2, &lbl, 9, pal.text_muted);
            }
        }

        // Timed event blocks positioned by start_min & duration_min
        for (c, &(y, m, d)) in dates.iter().enumerate() {
            let cx = wx + c * col_w;
            for it in items {
                if (it.year, it.month, it.day) != (y, m, d) {
                    continue;
                }
                let Some(sm) = it.start_min else { continue };
                let s_clamped = sm.clamp(480, 1185);
                let e_clamped = sm.saturating_add(it.duration_min).clamp(s_clamped + 15, 1200);
                let y0 = grid_y + (((s_clamped - 480) as usize) * grid_h) / 720;
                let y1 = grid_y + (((e_clamped - 480) as usize) * grid_h) / 720;
                let bh = y1.saturating_sub(y0).max(9).min((grid_y + grid_h).saturating_sub(y0));
                if bh < 4 {
                    continue;
                }
                let col = category_color(it.category);
                let alpha = if it.done { 80u8 } else { 195u8 };
                let bw = col_w.saturating_sub(3);
                fb.fill_rounded_rect_alpha(cx + 2, y0, bw, bh, 4, col, alpha);
                fb.fill_rect(cx + 2, y0 + 1, 2, bh.saturating_sub(2), col);
                if bh >= 11 && bw >= 18 {
                    draw_ttf_vcenter(
                        fb,
                        cx + 5,
                        y0,
                        bh.min(13),
                        bw.saturating_sub(4),
                        &it.title,
                        9,
                        color::WHITE,
                    );
                }
            }
        }

        // Live Apple red current-time horizontal indicator line with left red dot
        let now_min = (dt.hour as u16) * 60 + (dt.minute as u16);
        let red = Color::rgb(255, 59, 48);
        if (480..=1200).contains(&now_min) {
            let ny = grid_y + (((now_min - 480) as usize) * grid_h) / 720;
            fb.fill_rect(wx, ny, col_w * 7, 2, red);
            fb.draw_circle_aa((wx as isize) * 2, (ny as isize) * 2 + 1, 6, red);
        } else {
            let tag = format!("{:02}:{:02}", dt.hour, dt.minute);
            let ny = if now_min < 480 { grid_y } else { grid_y + grid_h.saturating_sub(2) };
            fb.fill_rect_alpha(wx, ny, col_w * 7, 1, red, 150);
            fb.draw_circle_aa((wx as isize) * 2, (ny as isize) * 2, 5, red);
            draw_ttf_vcenter(fb, lay.ox + 8, lay.content_y + 10, 12, gutter_w, &tag, 8, red);
        }
    }

    fn draw_day_view(
        &self,
        fb: &mut Framebuffer,
        lay: &CalLayout,
        items: &[ReminderItem],
        dt: rtc::RtcDateTime,
        pal: ThemePalette,
        is_light: bool,
    ) {
        let sel = self.selected_tuple();
        let wd = weekday_sun0(sel.0, sel.1, sel.2) as usize;
        let wd_name = if i18n::is_zh() {
            ["周日", "周一", "周二", "周三", "周四", "周五", "周六"][wd]
        } else {
            ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"][wd]
        };

        // Top date + all-day summary banner
        let banner_h = 18usize;
        let bx = lay.ox + 8;
        let bw = lay.left_w.saturating_sub(16);
        let banner_bg = if is_light {
            Color::rgb(242, 245, 250)
        } else {
            Color::rgb(32, 36, 48)
        };
        fb.fill_rounded_rect(bx, lay.content_y, bw, banner_h, 6, banner_bg);

        let all_day_cnt = items
            .iter()
            .filter(|it| (it.year, it.month, it.day) == sel && it.start_min.is_none())
            .count();
        let banner_txt = if all_day_cnt > 0 {
            format!(
                "{} {:02}/{:02} · {} {}",
                wd_name,
                sel.1,
                sel.2,
                all_day_cnt,
                i18n::tr("all-day", "全天")
            )
        } else {
            format!(
                "{} {:04}-{:02}-{:02} · {}",
                wd_name,
                sel.0,
                sel.1,
                sel.2,
                i18n::tr("Click hour to add", "点击时段添加")
            )
        };
        draw_ttf_vcenter(fb, bx + 7, lay.content_y, banner_h, bw.saturating_sub(12), &banner_txt, 10, pal.text_primary);

        // Full hourly schedule 08:00..21:00 (13 hours = 780 minutes)
        let gutter_w = 34usize;
        let grid_x = bx + gutter_w;
        let grid_w = bw.saturating_sub(gutter_w);
        let grid_y = lay.content_y + banner_h + 2;
        let grid_h = lay.left_content_bottom.saturating_sub(grid_y).max(52);
        let label_step = if grid_h >= 195 { 1usize } else { 2usize };

        for h_off in 0..13usize {
            let hr = 8 + h_off as u8;
            let y0 = grid_y + (h_off * grid_h) / 13;
            let y1 = grid_y + ((h_off + 1) * grid_h) / 13;
            let rh = y1.saturating_sub(y0);
            if self.hover == CalHover::DayHour(hr) {
                fb.fill_rect_alpha(grid_x, y0, grid_w, rh, pal.accent, if is_light { 24 } else { 32 });
            }
            fb.fill_rect_alpha(grid_x, y0, grid_w, 1, pal.win_border, 75);
            if h_off % label_step == 0 {
                let lbl = format!("{:02}:00", hr);
                draw_ttf_vcenter(fb, bx, y0.saturating_sub(3), 12, gutter_w - 3, &lbl, 9, pal.text_muted);
            }
        }
        fb.fill_rect_alpha(grid_x, grid_y + grid_h, grid_w, 1, pal.win_border, 75);

        // Timed event cards for the selected day
        for it in items {
            if (it.year, it.month, it.day) != sel {
                continue;
            }
            let Some(sm) = it.start_min else { continue };
            let s_clamped = sm.clamp(480, 1245);
            let e_clamped = sm.saturating_add(it.duration_min).clamp(s_clamped + 15, 1260);
            let y0 = grid_y + (((s_clamped - 480) as usize) * grid_h) / 780;
            let y1 = grid_y + (((e_clamped - 480) as usize) * grid_h) / 780;
            let bh = y1.saturating_sub(y0).max(16).min((grid_y + grid_h).saturating_sub(y0));
            if bh < 10 {
                continue;
            }
            let col = category_color(it.category);
            let fill_alpha = if it.done { 48u8 } else if is_light { 42u8 } else { 78u8 };
            fb.fill_rounded_rect_alpha(grid_x + 2, y0, grid_w.saturating_sub(4), bh, 5, col, fill_alpha);
            fb.draw_rounded_rect_outline_alpha(
                grid_x + 2,
                y0,
                grid_w.saturating_sub(4),
                bh,
                5,
                col,
                if it.done { 90 } else { 190 },
            );
            fb.fill_rect(grid_x + 3, y0 + 2, 3, bh.saturating_sub(4), col);

            let end_m = (sm + it.duration_min) % 1440;
            let prio = priority_badge(it.priority);
            let rec = recur_short_letter(it.recur);
            let mut line = format!("{}-{} {}", format_hhmm(sm), format_hhmm(end_m), it.title);
            if !prio.is_empty() {
                line.push(' ');
                line.push_str(prio);
            }
            if !rec.is_empty() {
                line.push_str(" [");
                line.push_str(rec);
                line.push(']');
            }
            let txt_col = if it.done { pal.text_muted } else { pal.text_primary };
            draw_ttf_vcenter(
                fb,
                grid_x + 9,
                y0,
                bh.min(18),
                grid_w.saturating_sub(14),
                &line,
                10,
                txt_col,
            );
            if bh >= 28 {
                draw_ttf_vcenter(
                    fb,
                    grid_x + 9,
                    y0 + 14,
                    12,
                    grid_w.saturating_sub(14),
                    category_name(it.category),
                    9,
                    col,
                );
            }
        }

        // Live red current-time horizontal rule with left red dot
        let now_min = (dt.hour as u16) * 60 + (dt.minute as u16);
        let red = Color::rgb(255, 59, 48);
        if (480..=1260).contains(&now_min) {
            let ny = grid_y + (((now_min - 480) as usize) * grid_h) / 780;
            fb.fill_rect(grid_x, ny, grid_w, 2, red);
            fb.draw_circle_aa((grid_x as isize) * 2, (ny as isize) * 2 + 1, 6, red);
        }
    }

    fn draw_clock_view(
        &self,
        fb: &mut Framebuffer,
        lay: &CalLayout,
        dt: rtc::RtcDateTime,
        pal: ThemePalette,
        is_light: bool,
    ) {
        if lay.clock_is_stacked() {
            let (t_card, sw_card, w_card) = lay.clock_stacked_cards();
            self.draw_focus_timer_card(fb, t_card, pal, is_light);
            self.draw_stopwatch_card(fb, sw_card, pal, is_light);
            self.draw_world_clock_card(fb, w_card, dt, pal, is_light);
        } else {
            let tx = lay.ox + 8;
            let tw = lay.left_w.saturating_sub(16);
            let track_bg = if is_light {
                Color::rgb(228, 232, 240)
            } else {
                Color::rgb(24, 27, 36)
            };
            fb.fill_rounded_rect(tx, lay.content_y, tw, 18, 6, track_bg);
            let tabs = [
                i18n::tr("Timer", "计时"),
                i18n::tr("Stopwatch", "秒表"),
                i18n::tr("World", "世界"),
            ];
            for (i, &lbl) in tabs.iter().enumerate() {
                let r = lay.clock_subtab_rect(i);
                let active = self.clock_subtab.idx() == i;
                let hov = self.hover == CalHover::ClockSubTab(i);
                if active {
                    let abg = if is_light { color::WHITE } else { Color::rgb(58, 64, 82) };
                    fb.fill_rounded_rect(r.x, r.y + 1, r.w, r.h.saturating_sub(2), 5, abg);
                } else if hov {
                    let hc = if is_light { Color::rgb(0, 0, 0) } else { Color::rgb(255, 255, 255) };
                    fb.fill_rounded_rect_alpha(r.x, r.y + 1, r.w, r.h.saturating_sub(2), 5, hc, 16);
                }
                let fg = if active { pal.text_primary } else { pal.text_muted };
                draw_ttf_centered(fb, r.x, r.y, r.w, r.h, lbl, 10, fg);
            }

            let card = lay.clock_single_card();
            match self.clock_subtab {
                ClockSubTab::Timer => self.draw_focus_timer_card(fb, card, pal, is_light),
                ClockSubTab::Stopwatch => self.draw_stopwatch_card(fb, card, pal, is_light),
                ClockSubTab::World => self.draw_world_clock_card(fb, card, dt, pal, is_light),
            }
        }
    }

    pub fn draw(&self, fb: &mut Framebuffer, win: &Window, pal: ThemePalette) {
        let Some(lay) = CalLayout::compute(win, self.active_view) else {
            return;
        };
        let is_light = pal.win_bg.r > 180;
        fb.fill_rect(lay.ox, lay.oy, lay.cw, lay.ch, pal.win_bg);

        let dt = rtc::read();
        let today = (dt.year.clamp(1970, 2099), dt.month.clamp(1, 12), dt.day.clamp(1, 31));
        let all_items = list_reminders();

        // Left pane subtle panel tint
        fb.fill_rect(lay.ox, lay.oy, lay.left_w, lay.ch, pal.surface_alt);
        if lay.wide {
            fb.draw_vline(lay.ox + lay.left_w, lay.oy, lay.ch, pal.win_border);
        }

        // Row 1: Apple Segmented View Switcher (Month | Week | Day | Clock)
        let seg_track = if is_light {
            Color::rgb(228, 232, 240)
        } else {
            Color::rgb(24, 27, 36)
        };
        fb.fill_rounded_rect(lay.seg_x, lay.seg_y, lay.seg_w, lay.seg_h, 7, seg_track);
        for (i, &v) in CalView::ALL.iter().enumerate() {
            let r = lay.seg_rect(i);
            let active = self.active_view == v;
            let hov = self.hover == CalHover::ViewTab(i);
            if active {
                let abg = if is_light { color::WHITE } else { Color::rgb(58, 64, 82) };
                fb.fill_rounded_rect(r.x, r.y, r.w, r.h, 5, abg);
                if is_light {
                    fb.draw_rounded_rect_outline_alpha(r.x, r.y, r.w, r.h, 5, pal.win_border, 130);
                }
            } else if hov {
                let hc = if is_light { Color::rgb(0, 0, 0) } else { Color::rgb(255, 255, 255) };
                fb.fill_rounded_rect_alpha(r.x, r.y, r.w, r.h, 5, hc, 16);
            }
            let fg = if active { pal.text_primary } else { pal.text_muted };
            draw_ttf_centered(fb, r.x, r.y, r.w, r.h, v.label(), 11, fg);
        }

        // Row 2: Navigation cluster (<< < Title Today > >>)
        self.draw_nav_button(
            fb,
            lay.prev_yr_x,
            lay.hdr_y,
            lay.nav_bw,
            lay.hdr_h,
            self.hover == CalHover::PrevYear,
            is_light,
            pal,
            0,
        );
        self.draw_nav_button(
            fb,
            lay.prev_x,
            lay.hdr_y,
            lay.nav_bw,
            lay.hdr_h,
            self.hover == CalHover::PrevNav,
            is_light,
            pal,
            1,
        );

        let title_str = match self.active_view {
            CalView::Clock => String::from(i18n::tr("Clock Suite", "时钟套件")),
            CalView::Day => {
                if i18n::is_zh() {
                    format!("{:02}月{:02}日", self.view_month, self.selected_day)
                } else {
                    const MONTHS_EN: [&str; 12] = [
                        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
                    ];
                    let mn = MONTHS_EN[(self.view_month.clamp(1, 12) - 1) as usize];
                    format!("{} {}, {}", mn, self.selected_day, self.view_year)
                }
            }
            _ => {
                if i18n::is_zh() {
                    format!("{:04}年{:02}月", self.view_year, self.view_month)
                } else {
                    const MONTHS_EN: [&str; 12] = [
                        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
                    ];
                    let mn = MONTHS_EN[(self.view_month.clamp(1, 12) - 1) as usize];
                    format!("{} {:04}", mn, self.view_year)
                }
            }
        };
        let title_x = lay.prev_x + lay.nav_bw + 4;
        let title_w = lay.today_x.saturating_sub(title_x + 2);
        draw_ttf_centered(fb, title_x, lay.hdr_y, title_w, lay.hdr_h, &title_str, 13, pal.text_primary);

        let today_hov = self.hover == CalHover::Today;
        let today_col = if today_hov {
            Color::rgb(255, 79, 68)
        } else {
            Color::rgb(255, 59, 48)
        };
        fb.fill_rounded_rect(lay.today_x, lay.hdr_y, lay.today_w, lay.hdr_h, 6, today_col);
        draw_ttf_centered(
            fb,
            lay.today_x,
            lay.hdr_y,
            lay.today_w,
            lay.hdr_h,
            i18n::tr("Today", "今天"),
            10,
            color::WHITE,
        );

        self.draw_nav_button(
            fb,
            lay.next_x,
            lay.hdr_y,
            lay.nav_bw,
            lay.hdr_h,
            self.hover == CalHover::NextNav,
            is_light,
            pal,
            2,
        );
        self.draw_nav_button(
            fb,
            lay.next_yr_x,
            lay.hdr_y,
            lay.nav_bw,
            lay.hdr_h,
            self.hover == CalHover::NextYear,
            is_light,
            pal,
            3,
        );

        // Render active left-pane view
        match self.active_view {
            CalView::Month => self.draw_month_view(fb, &lay, &all_items, dt, pal, is_light),
            CalView::Week => self.draw_week_view(fb, &lay, &all_items, dt, pal, is_light),
            CalView::Day => self.draw_day_view(fb, &lay, &all_items, dt, pal, is_light),
            CalView::Clock => self.draw_clock_view(fb, &lay, dt, pal, is_light),
        }

        // Right/Bottom pane: Apple Reminders Smart Lists + Inline Edit
        if !lay.show_reminders || lay.rh < 56 || lay.rw < 80 {
            return;
        }

        let sel = self.selected_tuple();
        let counts = smart_list_counts(&all_items, sel, today);
        let items = filter_and_sort_items(&all_items, self.smart_list, sel, today);
        let pend = all_items.iter().filter(|it| !it.done).count();

        let hdr = if !self.status.is_empty() {
            self.status.clone()
        } else if i18n::is_zh() {
            format!("提醒 ({} 待办) · {:02}/{:02}", pend, self.view_month, self.selected_day)
        } else {
            format!("Reminders ({} open) · {:02}/{:02}", pend, self.view_month, self.selected_day)
        };
        let hdr_col = if !self.status.is_empty() {
            if is_light { Color::rgb(16, 138, 86) } else { Color::rgb(52, 211, 153) }
        } else {
            pal.text_primary
        };
        ttf::draw_str(fb, lay.rx + 2, lay.ry + 1, &hdr, 13, hdr_col, lay.rw.saturating_sub(4));

        // Segmented Smart List filter pills with live badge counts
        for (i, &sl) in SmartList::ALL.iter().enumerate() {
            let r = lay.filter_rect(i);
            let active = self.smart_list == sl;
            let hov = self.hover == CalHover::SmartFilter(i);
            let bg = if active {
                pal.accent
            } else if hov {
                if is_light { Color::rgb(224, 230, 242) } else { Color::rgb(50, 56, 72) }
            } else if is_light {
                Color::rgb(242, 245, 250)
            } else {
                Color::rgb(32, 36, 48)
            };
            fb.fill_rounded_rect(r.x, r.y, r.w, r.h, 5, bg);
            if !active && is_light {
                fb.draw_rounded_rect_outline_alpha(r.x, r.y, r.w, r.h, 5, pal.win_border, 130);
            }
            let pill_txt = format!("{} {}", sl.label(), counts[i]);
            let fg = if active { color::WHITE } else { pal.text_primary };
            draw_ttf_centered(fb, r.x, r.y, r.w, r.h, &pill_txt, 9, fg);
        }

        // Scrollable Reminder list
        let has_sb = items.len() > lay.vis_rows;
        let row_w = if has_sb {
            lay.rw.saturating_sub(10)
        } else {
            lay.rw
        };
        let max_scroll = items.len().saturating_sub(lay.vis_rows);
        let eff_scroll = self.reminder_scroll.min(max_scroll);

        if items.is_empty() {
            draw_ttf_centered(
                fb,
                lay.rx,
                lay.list_y + 12,
                row_w,
                24,
                i18n::tr("No items in this list", "当前列表暂无提醒"),
                11,
                pal.text_muted,
            );
        }

        for vis_i in 0..lay.vis_rows {
            let real_idx = eff_scroll + vis_i;
            let Some(item) = items.get(real_idx) else {
                break;
            };
            let row_y = lay.list_y + vis_i * lay.row_stride;
            if row_y + lay.row_h > lay.meta_y {
                break;
            }
            let is_editing = self.editing_id == Some(item.id);
            let chk_hov = self.hover == CalHover::ReminderCheck(real_idx);
            let del_hov = self.hover == CalHover::ReminderDel(real_idx);
            let row_hov = chk_hov || del_hov || self.hover == CalHover::ReminderRow(real_idx);

            let row_bg = if is_editing {
                if is_light { Color::rgb(228, 240, 255) } else { Color::rgb(34, 48, 72) }
            } else if row_hov {
                if is_light { Color::rgb(234, 240, 250) } else { Color::rgb(44, 49, 64) }
            } else if is_light {
                Color::rgb(252, 253, 255)
            } else {
                Color::rgb(34, 38, 50)
            };
            fb.fill_rounded_rect(lay.rx, row_y, row_w, lay.row_h, 7, row_bg);
            if is_editing {
                fb.draw_rounded_rect_outline(lay.rx, row_y, row_w, lay.row_h, 7, pal.accent);
            } else if is_light {
                fb.draw_rounded_rect_outline_alpha(lay.rx, row_y, row_w, lay.row_h, 7, pal.win_border, 140);
            }

            let cat_col = category_color(item.category);

            // Apple Reminders Circular Checkbox (colored by category)
            let chk_cx = lay.rx + 13;
            let chk_cy = row_y + lay.row_h / 2;
            let chk_cx2 = chk_cx as isize * 2;
            let chk_cy2 = chk_cy as isize * 2;
            if item.done {
                fb.draw_circle_aa(chk_cx2, chk_cy2, 12, cat_col);
                let cx = chk_cx as i64;
                let cy = chk_cy as i64;
                fb.draw_line_aa(cx - 3, cy, cx - 1, cy + 3, 12, color::WHITE, 250);
                fb.draw_line_aa(cx - 1, cy + 3, cx + 4, cy - 3, 12, color::WHITE, 250);
            } else {
                if chk_hov {
                    fb.draw_circle_aa_alpha(chk_cx2, chk_cy2, 10, cat_col, 42);
                }
                fb.draw_ring_aa(chk_cx2, chk_cy2, 12, 9, cat_col, 235);
            }

            let mut cur_x = lay.rx + 25;
            let right_limit = lay.rx + row_w.saturating_sub(24);

            // Overdue or regular MM-DD date chip
            let is_overdue = !item.done && (item.year, item.month, item.day) < today;
            let date_tag = format!("{:02}-{:02}", item.month, item.day);
            let date_w = ttf::text_width_px(&date_tag, 9).max(26);
            if is_overdue {
                let ov_bg = if is_light { Color::rgb(254, 226, 226) } else { Color::rgb(88, 28, 32) };
                let ov_fg = if is_light { Color::rgb(215, 0, 21) } else { Color::rgb(255, 85, 76) };
                fb.fill_rounded_rect(cur_x, row_y + 4, date_w + 6, 16, 4, ov_bg);
                draw_ttf_centered(fb, cur_x, row_y + 4, date_w + 6, 16, &date_tag, 9, ov_fg);
                cur_x += date_w + 9;
            } else {
                draw_ttf_vcenter(fb, cur_x, row_y, lay.row_h, date_w + 2, &date_tag, 9, pal.text_muted);
                cur_x += date_w + 4;
            }

            // Optional HH:MM timed chip
            if let Some(sm) = item.start_min {
                let t_chip = format_hhmm(sm);
                let tw = ttf::text_width_px(&t_chip, 9).max(26);
                if cur_x + tw + 8 < right_limit {
                    fb.fill_rounded_rect_alpha(cur_x, row_y + 4, tw + 6, 16, 4, cat_col, if is_light { 30 } else { 52 });
                    draw_ttf_centered(fb, cur_x, row_y + 4, tw + 6, 16, &t_chip, 9, cat_col);
                    cur_x += tw + 9;
                }
            }

            // Priority badge (! / !! / !!!)
            let prio_s = priority_badge(item.priority);
            if !prio_s.is_empty() && cur_x + 14 < right_limit {
                let pw = ttf::text_width_px(prio_s, 10).max(6);
                draw_ttf_vcenter(
                    fb,
                    cur_x,
                    row_y,
                    lay.row_h,
                    pw + 2,
                    prio_s,
                    10,
                    Color::rgb(255, 69, 58),
                );
                cur_x += pw + 3;
            }

            // Reserve space on the right for optional recurrence pill
            let rec_letter = recur_short_letter(item.recur);
            let rec_w = if !rec_letter.is_empty() { 22usize } else { 0usize };
            let title_limit = right_limit.saturating_sub(rec_w);
            if title_limit > cur_x + 10 {
                let txt_col = if item.done { pal.text_muted } else { pal.text_primary };
                let adv = draw_ttf_vcenter(
                    fb,
                    cur_x,
                    row_y,
                    lay.row_h,
                    title_limit - cur_x,
                    &item.title,
                    11,
                    txt_col,
                );
                if item.done && adv > 2 {
                    fb.fill_rect_alpha(
                        cur_x,
                        row_y + lay.row_h / 2,
                        adv.min(title_limit - cur_x),
                        1,
                        pal.text_muted,
                        180,
                    );
                }
            }

            // Recurrence pill with crisp mini AA loop ring + D/W/M
            if !rec_letter.is_empty() && right_limit >= lay.rx + 46 {
                let rx_p = right_limit.saturating_sub(20);
                let ry_p = row_y + 5;
                fb.fill_rounded_rect_alpha(rx_p, ry_p, 18, 14, 4, pal.accent, if is_light { 24 } else { 48 });
                fb.draw_ring_aa((rx_p + 5) as isize * 2, (ry_p + 7) as isize * 2, 6, 4, pal.accent, 220);
                draw_ttf_vcenter(fb, rx_p + 10, ry_p, 14, 8, rec_letter, 8, pal.accent);
            }

            // Hover delete X pill
            let del_x = lay.rx + row_w.saturating_sub(20);
            let del_y = row_y + (lay.row_h.saturating_sub(16)) / 2;
            if del_hov {
                let pill_c = if is_light { Color::rgb(254, 226, 226) } else { Color::rgb(88, 34, 38) };
                fb.fill_rounded_rect(del_x, del_y, 16, 16, 8, pill_c);
            }
            let x_alpha = if del_hov { 245u8 } else if row_hov { 185u8 } else { 72u8 };
            let x_col = if del_hov { Color::rgb(239, 68, 68) } else { pal.text_muted };
            let xcx = (del_x + 8) as i64;
            let xcy = (del_y + 8) as i64;
            fb.draw_line_aa(xcx - 3, xcy - 3, xcx + 3, xcy + 3, 10, x_col, x_alpha);
            fb.draw_line_aa(xcx + 3, xcy - 3, xcx - 3, xcy + 3, 10, x_col, x_alpha);
        }

        if has_sb {
            let sb_h = lay.meta_y.saturating_sub(lay.list_y + 3);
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

        // Composer Meta Strip: 4 Category color dots + active label + Recurrence cycle pill + optional Cancel
        let (cat_rects, recur_rect, cancel_rect) = lay.meta_controls(self.editing_id.is_some());
        for (ci, r) in cat_rects.iter().enumerate() {
            let col = category_color(ci as u8);
            let sel_c = self.composer_category == ci as u8;
            let hov_c = self.hover == CalHover::MetaCat(ci as u8);
            let cx2 = (r.x + r.w / 2) as isize * 2;
            let cy2 = (r.y + r.h / 2) as isize * 2;
            if sel_c {
                fb.draw_ring_aa(cx2, cy2, 13, 10, col, 240);
            } else if hov_c {
                fb.draw_ring_aa(cx2, cy2, 12, 10, col, 140);
            }
            fb.draw_circle_aa(cx2, cy2, 7, col);
        }
        let cat_lbl_x = lay.rx + 70;
        let cat_lbl_w = recur_rect.x.saturating_sub(cat_lbl_x + 4);
        if cat_lbl_w >= 24 {
            draw_ttf_vcenter(
                fb,
                cat_lbl_x,
                lay.meta_y,
                lay.meta_h,
                cat_lbl_w,
                category_name(self.composer_category),
                10,
                category_color(self.composer_category),
            );
        }

        let rec_hov = self.hover == CalHover::MetaRecur;
        let rec_bg = if self.composer_recur != RECUR_NONE {
            pal.accent.blend(pal.win_bg, if rec_hov { 68 } else { 42 })
        } else if rec_hov {
            if is_light { Color::rgb(224, 230, 242) } else { Color::rgb(52, 58, 74) }
        } else if is_light {
            Color::rgb(242, 245, 250)
        } else {
            Color::rgb(32, 36, 48)
        };
        fb.fill_rounded_rect(recur_rect.x, recur_rect.y, recur_rect.w, recur_rect.h, 5, rec_bg);
        if is_light || self.composer_recur != RECUR_NONE {
            fb.draw_rounded_rect_outline_alpha(
                recur_rect.x,
                recur_rect.y,
                recur_rect.w,
                recur_rect.h,
                5,
                if self.composer_recur != RECUR_NONE { pal.accent } else { pal.win_border },
                180,
            );
        }
        draw_ttf_centered(
            fb,
            recur_rect.x,
            recur_rect.y,
            recur_rect.w,
            recur_rect.h,
            recur_name(self.composer_recur),
            9,
            if self.composer_recur != RECUR_NONE { pal.accent } else { pal.text_primary },
        );

        if let Some(cr) = cancel_rect {
            let c_hov = self.hover == CalHover::MetaCancelEdit;
            let c_bg = if c_hov {
                Color::rgb(239, 68, 68)
            } else if is_light {
                Color::rgb(254, 226, 226)
            } else {
                Color::rgb(78, 30, 34)
            };
            let c_fg = if c_hov {
                color::WHITE
            } else if is_light {
                Color::rgb(200, 30, 30)
            } else {
                Color::rgb(255, 110, 102)
            };
            fb.fill_rounded_rect(cr.x, cr.y, cr.w, cr.h, 5, c_bg);
            draw_ttf_centered(fb, cr.x, cr.y, cr.w, cr.h, i18n::tr("Cancel", "取消"), 9, c_fg);
        }

        // Bottom Global IME Input + Add/Save button (elevated pure white fill in Light mode)
        let inp_bg = input_surface_color(pal);
        fb.fill_rounded_rect(lay.rx, lay.inp_y, lay.box_w, lay.inp_h, 7, inp_bg);
        fb.draw_rounded_rect_outline(
            lay.rx,
            lay.inp_y,
            lay.box_w,
            lay.inp_h,
            7,
            if self.input_focused { pal.accent } else { pal.win_border },
        );
        if self.input_buf.is_empty() {
            draw_ttf_vcenter(
                fb,
                lay.rx + 8,
                lay.inp_y,
                lay.inp_h,
                lay.box_w.saturating_sub(14),
                i18n::tr("09:30 Task !1...", "09:30 日程 !1..."),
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
        let add_base = if self.editing_id.is_some() {
            Color::rgb(48, 209, 88)
        } else {
            pal.accent
        };
        let add_bg = if add_hov { add_base.lighten(20) } else { add_base };
        fb.fill_rounded_rect(lay.rx + lay.box_w + 6, lay.inp_y, lay.add_w, lay.inp_h, 7, add_bg);
        let add_lbl = if self.editing_id.is_some() {
            i18n::tr("Save", "保存")
        } else {
            i18n::tr("+ Add", "+ 添加")
        };
        draw_ttf_centered(
            fb,
            lay.rx + lay.box_w + 6,
            lay.inp_y,
            lay.add_w,
            lay.inp_h,
            add_lbl,
            12,
            color::WHITE,
        );
    }
}

/// Self-test for WMOS v92.0.0 Apple Calendar, Clock & Reminders Pro overhaul.
#[allow(dead_code)]
pub fn calendar_v69_selftest() -> bool {
    use crate::boot_info::FramebufferInfo;

    // 1. Smart timed-event parser + extended & legacy persistence round-trip
    let p1 = parse_event_input("09:30 Standup");
    let p2 = parse_event_input("14:00-15:30 Review !2");
    let p3 = parse_event_input("Urgent Release !!!");
    let sample_items = alloc::vec![
        ReminderItem {
            id: 10,
            year: 2026,
            month: 12,
            day: 24,
            title: String::from("Design Sync"),
            done: false,
            start_min: Some(570),
            duration_min: 90,
            category: CAT_PERSONAL,
            priority: 2,
            recur: RECUR_WEEKLY,
        },
        ReminderItem {
            id: 11,
            year: 2026,
            month: 12,
            day: 25,
            title: String::from("All Day Holiday"),
            done: true,
            start_min: None,
            duration_min: 60,
            category: CAT_FAMILY,
            priority: 0,
            recur: RECUR_NONE,
        },
    ];
    let serialized = serialize_reminders(&sample_items);
    let (rt_items, rt_max) = parse_reminders_text(&serialized);
    let legacy6 = parse_reminder_line("42|2026|12|24|1|Legacy six col task");
    let legacy4 = parse_reminder_line("43|2026-12-24|0|Legacy four col task");

    let timed_events_ok = p1.start_min == Some(570)
        && p1.duration_min == 60
        && p1.title == "Standup"
        && p1.priority.is_none()
        && p2.start_min == Some(840)
        && p2.duration_min == 90
        && p2.title == "Review"
        && p2.priority == Some(2)
        && p3.start_min.is_none()
        && p3.priority == Some(3)
        && p3.title == "Urgent Release"
        && rt_max == 11
        && rt_items == sample_items
        && legacy6.as_ref().map_or(false, |it| {
            it.id == 42
                && it.year == 2026
                && it.month == 12
                && it.day == 24
                && it.done
                && it.start_min.is_none()
                && it.duration_min == 60
                && it.category == 0
                && it.priority == 0
                && it.recur == 0
                && it.title == "Legacy six col task"
        })
        && legacy4.as_ref().map_or(false, |it| {
            it.id == 43
                && it.year == 2026
                && it.month == 12
                && it.day == 24
                && !it.done
                && it.start_min.is_none()
                && it.title == "Legacy four col task"
        });

    // 2. Date arithmetic (leap years & boundaries) + recurrence next-date calculation
    let date_math_ok = add_days(2024, 2, 28, 1) == (2024, 2, 29)
        && add_days(2024, 2, 29, 1) == (2024, 3, 1)
        && add_days(2025, 2, 28, 1) == (2025, 3, 1)
        && add_days(2026, 12, 31, 1) == (2027, 1, 1)
        && add_days(2026, 1, 1, -1) == (2025, 12, 31)
        && next_recurrence_date(2026, 1, 31, RECUR_MONTHLY) == Some((2026, 2, 28))
        && next_recurrence_date(2024, 1, 31, RECUR_MONTHLY) == Some((2024, 2, 29))
        && next_recurrence_date(2026, 12, 24, RECUR_DAILY) == Some((2026, 12, 25))
        && next_recurrence_date(2026, 12, 24, RECUR_WEEKLY) == Some((2026, 12, 31));

    // 3. Smart List filtering & sorting + Stopwatch lap delta math + World Clock 5-city UTC wrapping
    let sl_items = alloc::vec![
        ReminderItem {
            id: 1,
            year: 2026,
            month: 12,
            day: 24,
            title: String::from("Late"),
            done: false,
            start_min: Some(900),
            duration_min: 60,
            category: 0,
            priority: 0,
            recur: 0,
        },
        ReminderItem {
            id: 2,
            year: 2026,
            month: 12,
            day: 24,
            title: String::from("Early"),
            done: false,
            start_min: Some(540),
            duration_min: 30,
            category: 1,
            priority: 1,
            recur: 0,
        },
        ReminderItem {
            id: 3,
            year: 2026,
            month: 12,
            day: 25,
            title: String::from("Tomorrow Done"),
            done: true,
            start_min: None,
            duration_min: 60,
            category: 2,
            priority: 0,
            recur: 0,
        },
    ];
    let f_day = filter_and_sort_items(&sl_items, SmartList::Day, (2026, 12, 24), (2026, 12, 24));
    let f_today = filter_and_sort_items(&sl_items, SmartList::Today, (2026, 12, 25), (2026, 12, 24));
    let f_sched = filter_and_sort_items(&sl_items, SmartList::Sched, (2026, 12, 24), (2026, 12, 24));
    let f_all = filter_and_sort_items(&sl_items, SmartList::All, (2026, 12, 24), (2026, 12, 24));
    let f_done = filter_and_sort_items(&sl_items, SmartList::Done, (2026, 12, 24), (2026, 12, 24));
    let smart_lists_ok = date_math_ok
        && f_day.len() == 2
        && f_day[0].id == 2
        && f_day[1].id == 1
        && f_today.len() == 2
        && f_sched.len() == 2
        && f_all.len() == 3
        && f_all[2].done
        && f_done.len() == 1
        && f_done[0].id == 3;

    let mut test_laps: Vec<(u16, u64, u64)> = Vec::new();
    let mut seq = 0u16;
    record_lap_entry(&mut test_laps, &mut seq, 425);
    record_lap_entry(&mut test_laps, &mut seq, 1280);
    let sw_ok = test_laps.len() == 2
        && test_laps[0] == (1, 425, 425)
        && test_laps[1] == (2, 1280, 855)
        && format_stopwatch_cs(1280) == "00:12.80";

    let wc_am = compute_world_clocks(2, 30);
    let wc_pm = compute_world_clocks(20, 15);
    let world_ok = wc_am[0].hour == 18
        && wc_am[0].minute == 30
        && wc_am[0].day_offset == -1
        && !wc_am[0].is_daytime
        && wc_am[3].hour == 10
        && wc_am[3].day_offset == 0
        && wc_am[3].is_daytime
        && wc_pm[3].hour == 4
        && wc_pm[3].minute == 15
        && wc_pm[3].day_offset == 1
        && wc_pm[4].hour == 5
        && wc_pm[4].day_offset == 1;
    let clock_suite_ok = sw_ok && world_ok;

    // 4. Smoke-render all 4 views (Month/Week/Day/Clock) + Light/Dark contrast & narrow layout
    let fw = 480usize;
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
    let wide_win = Window {
        x: 8,
        y: 8,
        w: 464,
        h: 304,
        title: "CalendarProTest",
        active: true,
    };
    let narrow_win = Window {
        x: 8,
        y: 8,
        w: 340,
        h: 304,
        title: "CalendarNarrow",
        active: true,
    };
    let light_pal = Theme::Light.palette();
    let dark_pal = Theme::Dark.palette();

    let mut cal = CalendarApp::new();
    let mut views_ok = true;
    for &view in &CalView::ALL {
        cal.active_view = view;
        cal.draw(&mut fb, &wide_win, light_pal);
        if view == CalView::Month {
            let p_light = fb.get_pixel_raw(40, 80);
            cal.draw(&mut fb, &wide_win, dark_pal);
            let p_dark = fb.get_pixel_raw(40, 80);
            if p_light == p_dark {
                views_ok = false;
            }
        }
    }
    cal.active_view = CalView::Clock;
    cal.draw(&mut fb, &narrow_win, light_pal);
    cal.active_view = CalView::Month;
    // Verify keyboard date navigation (Right -> +1 day, t -> Today) & Stopwatch poll_tick
    cal.set_date(2024, 2, 28);
    cal.input_focused = false;
    let moved = cal.handle_key(KeyEvent::Right);
    let leap_hit = cal.selected_tuple() == (2024, 2, 29);
    let jumped = cal.handle_key(KeyEvent::Char(b't'));
    cal.stopwatch_toggle();
    let sw_tick = cal.poll_tick();
    cal.stopwatch_reset();
    let sw_stopped = !cal.sw_running;
    views_ok = views_ok
        && moved
        && leap_hit
        && jumped
        && cal.selected_tuple() == CalendarApp::today_tuple()
        && sw_tick
        && sw_stopped;

    let ok = views_ok && timed_events_ok && smart_lists_ok && clock_suite_ok;
    if ok {
        serial_println!(
            "[wmos] calendar_v69 selftest ok views=ok timed_events=ok smart_lists=ok clock_suite=ok"
        );
    } else {
        serial_println!(
            "[wmos] calendar_v69 selftest fail views={} timed_events={} smart_lists={} clock_suite={}",
            views_ok,
            timed_events_ok,
            smart_lists_ok,
            clock_suite_ok
        );
    }
    ok
}

// ============================================================================
// Wave 3 (`v92.0.0`): RFC 5545 iCalendar (`.ics`) & RFC 4791 CalDAV Two-Way Sync
// ============================================================================

/// RFC 5545 recurrence frequency values (`FREQ=...`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IcsFreq {
    Daily,
    Weekly,
    Monthly,
    Yearly,
}

impl IcsFreq {
    pub const fn as_ics_str(self) -> &'static str {
        match self {
            Self::Daily => "DAILY",
            Self::Weekly => "WEEKLY",
            Self::Monthly => "MONTHLY",
            Self::Yearly => "YEARLY",
        }
    }

    pub fn from_ics_str(raw: &str) -> Option<Self> {
        let t = raw.trim();
        if t.eq_ignore_ascii_case("DAILY") {
            Some(Self::Daily)
        } else if t.eq_ignore_ascii_case("WEEKLY") {
            Some(Self::Weekly)
        } else if t.eq_ignore_ascii_case("MONTHLY") {
            Some(Self::Monthly)
        } else if t.eq_ignore_ascii_case("YEARLY") {
            Some(Self::Yearly)
        } else {
            None
        }
    }

    pub const fn to_recur_mode(self) -> u8 {
        match self {
            Self::Daily => RECUR_DAILY,
            Self::Weekly => RECUR_WEEKLY,
            Self::Monthly => RECUR_MONTHLY,
            Self::Yearly => RECUR_YEARLY,
        }
    }

    pub const fn from_recur_mode(mode: u8) -> Option<Self> {
        match mode {
            RECUR_DAILY => Some(Self::Daily),
            RECUR_WEEKLY => Some(Self::Weekly),
            RECUR_MONTHLY => Some(Self::Monthly),
            RECUR_YEARLY => Some(Self::Yearly),
            _ => None,
        }
    }
}

/// RFC 5545 §3.3.10 `RRULE` recurrence specification.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct IcsRrule {
    pub freq: IcsFreq,
    pub count: Option<u32>,
    pub interval: u32,
}

/// Parsed RFC 5545 `VEVENT` record with optional `RRULE` and nested `VALARM` trigger.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParsedIcsEvent {
    pub uid: String,
    pub year: u16,
    pub month: u8,
    pub day: u8,
    pub start_min: Option<u16>,
    pub end_year: u16,
    pub end_month: u8,
    pub end_day: u8,
    pub end_min: Option<u16>,
    pub duration_min: u16,
    pub summary: String,
    pub description: String,
    pub location: String,
    pub rrule: Option<IcsRrule>,
    /// Signed alarm offset in minutes relative to `DTSTART` (e.g. `-15` for `TRIGGER:-PT15M`).
    pub alarm_trigger_mins: Option<i32>,
    pub category: u8,
    pub priority: u8,
    pub done: bool,
}

impl ParsedIcsEvent {
    pub fn from_reminder(item: &ReminderItem) -> Self {
        let uid = format!("wmos-cal-{}@wmos.local", item.id);
        let dur = item.duration_min.clamp(15, 1440);
        let (ey, em, ed, emin) = match item.start_min {
            Some(sm) => {
                let total_m = (sm as u32) + (dur as u32);
                let day_add = (total_m / 1440) as i32;
                let rem_m = (total_m % 1440) as u16;
                let (ny, nm, nd) = add_days(item.year, item.month, item.day, day_add);
                (ny, nm, nd, Some(rem_m))
            }
            None => {
                let (ny, nm, nd) = add_days(item.year, item.month, item.day, 1);
                (ny, nm, nd, None)
            }
        };
        let rrule = IcsFreq::from_recur_mode(item.recur).map(|freq| IcsRrule {
            freq,
            count: None,
            interval: 1,
        });
        let alarm_trigger_mins = if item.start_min.is_some() {
            Some(-15)
        } else {
            None
        };
        Self {
            uid,
            year: item.year,
            month: item.month,
            day: item.day,
            start_min: item.start_min,
            end_year: ey,
            end_month: em,
            end_day: ed,
            end_min: emin,
            duration_min: dur,
            summary: item.title.clone(),
            description: String::new(),
            location: String::new(),
            rrule,
            alarm_trigger_mins,
            category: item.category.min(3),
            priority: item.priority.min(3),
            done: item.done,
        }
    }
}

/// Trait allowing [`export_icalendar_ics`] to serialize either [`ReminderItem`] or [`ParsedIcsEvent`] slices.
pub trait IcsExportable {
    fn to_ics_event(&self) -> ParsedIcsEvent;
}

impl IcsExportable for ParsedIcsEvent {
    fn to_ics_event(&self) -> ParsedIcsEvent {
        self.clone()
    }
}

impl IcsExportable for ReminderItem {
    fn to_ics_event(&self) -> ParsedIcsEvent {
        ParsedIcsEvent::from_reminder(self)
    }
}

impl<T: IcsExportable> IcsExportable for &T {
    fn to_ics_event(&self) -> ParsedIcsEvent {
        (*self).to_ics_event()
    }
}

fn escape_ics_text(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len() + 8);
    for ch in raw.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            ';' => out.push_str("\\;"),
            ',' => out.push_str("\\,"),
            '\n' => out.push_str("\\n"),
            '\r' => {}
            other => out.push(other),
        }
    }
    out
}

fn unescape_ics_text(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            match chars.next() {
                Some('n') | Some('N') => out.push('\n'),
                Some(',') => out.push(','),
                Some(';') => out.push(';'),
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

/// Appends an RFC 5545 §3.1 content line folded cleanly at UTF-8 character boundaries (`<= 75` octets/line).
fn push_ics_folded_line(out: &mut String, line: &str) {
    if line.len() <= 75 {
        out.push_str(line);
        out.push_str("\r\n");
        return;
    }
    let mut start = 0usize;
    let mut first = true;
    while start < line.len() {
        let limit = if first { 75usize } else { 74usize };
        let rem = &line[start..];
        if rem.len() <= limit {
            if !first {
                out.push(' ');
            }
            out.push_str(rem);
            out.push_str("\r\n");
            break;
        }
        let mut end = limit;
        while end > 0 && !rem.is_char_boundary(end) {
            end -= 1;
        }
        if end == 0 {
            end = rem.chars().next().map_or(rem.len(), char::len_utf8);
        }
        if !first {
            out.push(' ');
        }
        out.push_str(&rem[..end]);
        out.push_str("\r\n");
        start += end;
        first = false;
    }
}

/// Unfolds RFC 5545 §3.1 multi-line properties (`CRLF` + single space or horizontal tab).
fn unfold_ics_lines(ics_text: &str) -> Vec<String> {
    let mut unfolded: Vec<String> = Vec::new();
    for raw_line in ics_text.split('\n') {
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        if let Some(cont) = line.strip_prefix(' ').or_else(|| line.strip_prefix('\t')) {
            if let Some(last) = unfolded.last_mut() {
                last.push_str(cont);
                continue;
            }
        }
        if !line.is_empty() {
            unfolded.push(String::from(line));
        }
    }
    unfolded
}

fn split_ics_prop(line: &str) -> Option<(&str, &str)> {
    let mut in_quotes = false;
    for (idx, b) in line.bytes().enumerate() {
        if b == b'"' {
            in_quotes = !in_quotes;
        } else if b == b':' && !in_quotes {
            return Some((&line[..idx], &line[idx + 1..]));
        }
    }
    None
}

fn parse_ics_datetime(val: &str) -> Option<(u16, u8, u8, Option<u16>)> {
    let v = val.trim();
    if v.len() < 8 {
        return None;
    }
    let year = v[0..4].parse::<u16>().ok()?.clamp(1970, 2099);
    let month = v[4..6].parse::<u8>().ok()?.clamp(1, 12);
    let day = v[6..8].parse::<u8>().ok()?.clamp(1, days_in_month(year, month));
    if v.len() >= 13 && (v.as_bytes()[8] == b'T' || v.as_bytes()[8] == b't') {
        let hh = v[9..11].parse::<u16>().ok()?;
        let mm = v[11..13].parse::<u16>().ok()?;
        if hh < 24 && mm < 60 {
            return Some((year, month, day, Some(hh * 60 + mm)));
        }
    }
    Some((year, month, day, None))
}

fn parse_ics_rrule(val: &str) -> Option<IcsRrule> {
    let mut freq: Option<IcsFreq> = None;
    let mut count: Option<u32> = None;
    let mut interval: u32 = 1;
    for part in val.split(';') {
        let Some((k, v)) = part.split_once('=') else {
            continue;
        };
        let kt = k.trim();
        let vt = v.trim();
        if kt.eq_ignore_ascii_case("FREQ") {
            freq = IcsFreq::from_ics_str(vt);
        } else if kt.eq_ignore_ascii_case("COUNT") {
            count = vt.parse::<u32>().ok().filter(|&c| c > 0);
        } else if kt.eq_ignore_ascii_case("INTERVAL") {
            if let Ok(iv) = vt.parse::<u32>() {
                interval = iv.max(1);
            }
        }
    }
    freq.map(|f| IcsRrule {
        freq: f,
        count,
        interval,
    })
}

fn parse_ics_trigger_mins(val: &str) -> Option<i32> {
    let mut s = val.trim();
    if s.is_empty() {
        return None;
    }
    let neg = if let Some(rest) = s.strip_prefix('-') {
        s = rest;
        true
    } else if let Some(rest) = s.strip_prefix('+') {
        s = rest;
        false
    } else {
        false
    };
    let s = s.strip_prefix('P').or_else(|| s.strip_prefix('p'))?;
    let mut total_mins: i32 = 0;
    let mut num_acc: i32 = 0;
    let mut has_digits = false;
    let mut in_time = false;
    for ch in s.chars() {
        if ch == 'T' || ch == 't' {
            in_time = true;
            continue;
        }
        if ch.is_ascii_digit() {
            num_acc = num_acc.saturating_mul(10).saturating_add((ch as i32) - ('0' as i32));
            has_digits = true;
        } else {
            if !has_digits {
                continue;
            }
            match ch.to_ascii_uppercase() {
                'W' => total_mins = total_mins.saturating_add(num_acc.saturating_mul(7 * 1440)),
                'D' => total_mins = total_mins.saturating_add(num_acc.saturating_mul(1440)),
                'H' => total_mins = total_mins.saturating_add(num_acc.saturating_mul(60)),
                'M' if in_time => total_mins = total_mins.saturating_add(num_acc),
                'S' => total_mins = total_mins.saturating_add((num_acc + 30) / 60),
                _ => {}
            }
            num_acc = 0;
            has_digits = false;
        }
    }
    Some(if neg { -total_mins } else { total_mins })
}

fn format_ics_trigger(mins: i32) -> String {
    if mins < 0 {
        format!("-PT{}M", mins.unsigned_abs())
    } else {
        format!("PT{}M", mins)
    }
}

/// Serializes a slice of events (`ReminderItem` or `ParsedIcsEvent`) into a valid RFC 5545 `.ics` document.
pub fn export_icalendar_ics<E: IcsExportable>(events: &[E]) -> String {
    let mut out = String::with_capacity(256 + events.len() * 256);
    out.push_str("BEGIN:VCALENDAR\r\n");
    out.push_str("VERSION:2.0\r\n");
    out.push_str("PRODID:-//WMOS//Calendar//CN\r\n");
    out.push_str("CALSCALE:GREGORIAN\r\n");

    for raw_ev in events {
        let ev = raw_ev.to_ics_event();
        out.push_str("BEGIN:VEVENT\r\n");
        let uid = if ev.uid.trim().is_empty() {
            format!("wmos-{:04}{:02}{:02}@wmos.local", ev.year, ev.month, ev.day)
        } else {
            ev.uid.clone()
        };
        push_ics_folded_line(&mut out, &format!("UID:{}", uid));

        match ev.start_min {
            Some(sm) => {
                let sh = (sm / 60) % 24;
                let smin = sm % 60;
                out.push_str(&format!(
                    "DTSTART:{:04}{:02}{:02}T{:02}{:02}00Z\r\n",
                    ev.year, ev.month, ev.day, sh, smin
                ));
                let (ey, em, ed, emin) = match ev.end_min {
                    Some(em_v) => (ev.end_year, ev.end_month, ev.end_day, em_v),
                    None => {
                        let tot = (sm as u32) + (ev.duration_min.max(15) as u32);
                        let (ny, nm, nd) = add_days(ev.year, ev.month, ev.day, (tot / 1440) as i32);
                        (ny, nm, nd, (tot % 1440) as u16)
                    }
                };
                out.push_str(&format!(
                    "DTEND:{:04}{:02}{:02}T{:02}{:02}00Z\r\n",
                    ey,
                    em,
                    ed,
                    (emin / 60) % 24,
                    emin % 60
                ));
            }
            None => {
                out.push_str(&format!(
                    "DTSTART;VALUE=DATE:{:04}{:02}{:02}\r\n",
                    ev.year, ev.month, ev.day
                ));
                let (ey, em, ed) = if (ev.end_year, ev.end_month, ev.end_day)
                    > (ev.year, ev.month, ev.day)
                {
                    (ev.end_year, ev.end_month, ev.end_day)
                } else {
                    add_days(ev.year, ev.month, ev.day, 1)
                };
                out.push_str(&format!("DTEND;VALUE=DATE:{:04}{:02}{:02}\r\n", ey, em, ed));
            }
        }

        push_ics_folded_line(&mut out, &format!("SUMMARY:{}", escape_ics_text(&ev.summary)));
        if !ev.description.is_empty() {
            push_ics_folded_line(
                &mut out,
                &format!("DESCRIPTION:{}", escape_ics_text(&ev.description)),
            );
        }
        if !ev.location.is_empty() {
            push_ics_folded_line(
                &mut out,
                &format!("LOCATION:{}", escape_ics_text(&ev.location)),
            );
        }

        let cat_tag = match ev.category {
            CAT_PERSONAL => "PERSONAL",
            CAT_URGENT => "URGENT",
            CAT_FAMILY => "FAMILY",
            _ => "WORK",
        };
        out.push_str(&format!("CATEGORIES:{}\r\n", cat_tag));
        if ev.priority > 0 {
            let rfc_prio = match ev.priority {
                3 => 1,
                2 => 5,
                _ => 9,
            };
            out.push_str(&format!("PRIORITY:{}\r\n", rfc_prio));
        }
        if ev.done {
            out.push_str("STATUS:COMPLETED\r\n");
        }

        if let Some(rr) = ev.rrule {
            let mut rline = format!("RRULE:FREQ={}", rr.freq.as_ics_str());
            if let Some(cnt) = rr.count {
                rline.push_str(&format!(";COUNT={}", cnt));
            }
            rline.push_str(&format!(";INTERVAL={}", rr.interval.max(1)));
            out.push_str(&rline);
            out.push_str("\r\n");
        }

        if let Some(trig_mins) = ev.alarm_trigger_mins {
            out.push_str("BEGIN:VALARM\r\n");
            out.push_str("ACTION:DISPLAY\r\n");
            out.push_str("DESCRIPTION:Reminder\r\n");
            out.push_str(&format!("TRIGGER:{}\r\n", format_ics_trigger(trig_mins)));
            out.push_str("END:VALARM\r\n");
        }

        out.push_str("END:VEVENT\r\n");
    }

    out.push_str("END:VCALENDAR\r\n");
    out
}

/// Parses an RFC 5545 iCalendar (`.ics`) document into structured [`ParsedIcsEvent`] records.
pub fn import_icalendar_ics(ics_text: &str) -> Vec<ParsedIcsEvent> {
    let lines = unfold_ics_lines(ics_text);
    let mut events = Vec::new();
    let mut in_vcalendar = false;
    let mut in_vevent = false;
    let mut in_valarm = false;

    let mut cur_uid = String::new();
    let mut dtstart: Option<(u16, u8, u8, Option<u16>)> = None;
    let mut dtend: Option<(u16, u8, u8, Option<u16>)> = None;
    let mut summary = String::new();
    let mut description = String::new();
    let mut location = String::new();
    let mut rrule: Option<IcsRrule> = None;
    let mut alarm_mins: Option<i32> = None;
    let mut category: u8 = CAT_WORK;
    let mut priority: u8 = 0;
    let mut done = false;

    for line in &lines {
        let Some((prop_full, raw_val)) = split_ics_prop(line) else {
            continue;
        };
        let prop_name = prop_full.split(';').next().unwrap_or(prop_full).trim();
        let val_trim = raw_val.trim();

        if prop_name.eq_ignore_ascii_case("BEGIN") {
            if val_trim.eq_ignore_ascii_case("VCALENDAR") {
                in_vcalendar = true;
            } else if in_vcalendar && val_trim.eq_ignore_ascii_case("VEVENT") {
                in_vevent = true;
                in_valarm = false;
                cur_uid.clear();
                dtstart = None;
                dtend = None;
                summary.clear();
                description.clear();
                location.clear();
                rrule = None;
                alarm_mins = None;
                category = CAT_WORK;
                priority = 0;
                done = false;
            } else if in_vevent && val_trim.eq_ignore_ascii_case("VALARM") {
                in_valarm = true;
            }
            continue;
        }

        if prop_name.eq_ignore_ascii_case("END") {
            if in_valarm && val_trim.eq_ignore_ascii_case("VALARM") {
                in_valarm = false;
            } else if in_vevent && val_trim.eq_ignore_ascii_case("VEVENT") {
                in_vevent = false;
                in_valarm = false;
                let (sy, smon, sd, smin) = dtstart.unwrap_or_else(|| {
                    let (ty, tm, td) = CalendarApp::today_tuple();
                    (ty, tm, td, None)
                });
                let (ey, emon, ed, emin, dur_min) = match (smin, dtend) {
                    (Some(st_m), Some((ey_v, em_v, ed_v, Some(en_m)))) => {
                        let d_days =
                            days_from_civil(ey_v, em_v, ed_v) - days_from_civil(sy, smon, sd);
                        let diff = d_days * 1440 + (en_m as i64) - (st_m as i64);
                        let dur = diff.clamp(15, 1440) as u16;
                        (ey_v, em_v, ed_v, Some(en_m), dur)
                    }
                    (Some(st_m), _) => {
                        let tot = (st_m as u32) + 60;
                        let (ny, nm, nd) = add_days(sy, smon, sd, (tot / 1440) as i32);
                        (ny, nm, nd, Some((tot % 1440) as u16), 60)
                    }
                    (None, Some((ey_v, em_v, ed_v, _))) => (ey_v, em_v, ed_v, None, 60),
                    (None, None) => {
                        let (ny, nm, nd) = add_days(sy, smon, sd, 1);
                        (ny, nm, nd, None, 60)
                    }
                };
                let final_uid = if cur_uid.is_empty() {
                    format!(
                        "wmos-imp-{:04}{:02}{:02}-{}@wmos.local",
                        sy,
                        smon,
                        sd,
                        events.len() + 1
                    )
                } else {
                    cur_uid.clone()
                };
                let final_summary = if summary.trim().is_empty() {
                    String::from("(Untitled Event)")
                } else {
                    summary.clone()
                };
                events.push(ParsedIcsEvent {
                    uid: final_uid,
                    year: sy,
                    month: smon,
                    day: sd,
                    start_min: smin,
                    end_year: ey,
                    end_month: emon,
                    end_day: ed,
                    end_min: emin,
                    duration_min: dur_min,
                    summary: final_summary,
                    description: description.clone(),
                    location: location.clone(),
                    rrule,
                    alarm_trigger_mins: alarm_mins,
                    category,
                    priority,
                    done,
                });
            } else if val_trim.eq_ignore_ascii_case("VCALENDAR") {
                in_vcalendar = false;
            }
            continue;
        }

        if !in_vevent {
            continue;
        }
        if in_valarm {
            if prop_name.eq_ignore_ascii_case("TRIGGER") {
                alarm_mins = parse_ics_trigger_mins(val_trim);
            }
            continue;
        }

        if prop_name.eq_ignore_ascii_case("UID") {
            cur_uid = unescape_ics_text(val_trim);
        } else if prop_name.eq_ignore_ascii_case("DTSTART") {
            dtstart = parse_ics_datetime(val_trim);
        } else if prop_name.eq_ignore_ascii_case("DTEND") {
            dtend = parse_ics_datetime(val_trim);
        } else if prop_name.eq_ignore_ascii_case("SUMMARY") {
            summary = unescape_ics_text(val_trim);
        } else if prop_name.eq_ignore_ascii_case("DESCRIPTION") {
            description = unescape_ics_text(val_trim);
        } else if prop_name.eq_ignore_ascii_case("LOCATION") {
            location = unescape_ics_text(val_trim);
        } else if prop_name.eq_ignore_ascii_case("RRULE") {
            rrule = parse_ics_rrule(val_trim);
        } else if prop_name.eq_ignore_ascii_case("STATUS") {
            done = val_trim.eq_ignore_ascii_case("COMPLETED");
        } else if prop_name.eq_ignore_ascii_case("CATEGORIES") {
            let cat_u = val_trim.to_ascii_uppercase();
            if cat_u.contains("PERSONAL") {
                category = CAT_PERSONAL;
            } else if cat_u.contains("URGENT") {
                category = CAT_URGENT;
            } else if cat_u.contains("FAMILY") {
                category = CAT_FAMILY;
            } else {
                category = CAT_WORK;
            }
        } else if prop_name.eq_ignore_ascii_case("PRIORITY") {
            if let Ok(p) = val_trim.parse::<u8>() {
                priority = match p {
                    0 => 0,
                    1..=4 => 3,
                    5 => 2,
                    _ => 1,
                };
            }
        }
    }

    events
}

/// Builds an RFC 4791 §7.8 CalDAV `REPORT` (`calendar-query` time-range) HTTP/1.1 request.
pub fn build_caldav_report_request(
    host: &str,
    cal_path: &str,
    start_utc: &str,
    end_utc: &str,
) -> String {
    let path = if cal_path.starts_with('/') {
        String::from(cal_path)
    } else {
        format!("/{}", cal_path)
    };
    let xml_body = format!(
        "<?xml version=\"1.0\" encoding=\"utf-8\" ?>\r\n\
<C:calendar-query xmlns:D=\"DAV:\" xmlns:C=\"urn:ietf:params:xml:ns:caldav\">\r\n\
  <D:prop>\r\n\
    <D:getetag/>\r\n\
    <C:calendar-data/>\r\n\
  </D:prop>\r\n\
  <C:filter>\r\n\
    <C:comp-filter name=\"VCALENDAR\">\r\n\
      <C:comp-filter name=\"VEVENT\">\r\n\
        <C:time-range start=\"{}\" end=\"{}\"/>\r\n\
      </C:comp-filter>\r\n\
    </C:comp-filter>\r\n\
  </C:filter>\r\n\
</C:calendar-query>\r\n",
        start_utc.trim(),
        end_utc.trim()
    );
    format!(
        "REPORT {} HTTP/1.1\r\n\
Host: {}\r\n\
User-Agent: WMOS-CalDAV/80.0\r\n\
Depth: 1\r\n\
Content-Type: application/xml; charset=\"utf-8\"\r\n\
Content-Length: {}\r\n\
Connection: close\r\n\r\n\
{}",
        path,
        host.trim(),
        xml_body.len(),
        xml_body
    )
}

/// Builds an RFC 4791 §5.3.2 CalDAV `PUT` HTTP/1.1 request with optional `If-Match` / `If-None-Match` concurrency guard.
pub fn build_caldav_put_ics_request(
    host: &str,
    href: &str,
    etag: Option<&str>,
    ics_body: &str,
) -> String {
    let path = if href.starts_with('/') {
        String::from(href)
    } else {
        format!("/{}", href)
    };
    let cond_hdr = match etag.map(str::trim).filter(|e| !e.is_empty()) {
        Some(et) => format!("If-Match: {}\r\n", et),
        None => String::from("If-None-Match: *\r\n"),
    };
    format!(
        "PUT {} HTTP/1.1\r\n\
Host: {}\r\n\
User-Agent: WMOS-CalDAV/80.0\r\n\
Content-Type: text/calendar; charset=\"utf-8\"\r\n\
{}Content-Length: {}\r\n\
Connection: close\r\n\r\n\
{}",
        path,
        host.trim(),
        cond_hdr,
        ics_body.len(),
        ics_body
    )
}

fn unescape_xml_entities(raw: &str) -> String {
    let trimmed = raw.trim();
    if let Some(inner) = trimmed
        .strip_prefix("<![CDATA[")
        .and_then(|s| s.strip_suffix("]]>"))
    {
        return String::from(inner);
    }
    let mut out = String::with_capacity(raw.len());
    let bytes = raw.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i..].starts_with(b"<![CDATA[") {
            let start = i + 9;
            if let Some(end_rel) = raw[start..].find("]]>") {
                out.push_str(&raw[start..start + end_rel]);
                i = start + end_rel + 3;
                continue;
            }
        }
        if bytes[i] == b'&' {
            if let Some(semi_rel) = raw[i + 1..].find(';') {
                let ent = &raw[i + 1..i + 1 + semi_rel];
                let replaced = if ent.eq_ignore_ascii_case("lt") {
                    Some('<')
                } else if ent.eq_ignore_ascii_case("gt") {
                    Some('>')
                } else if ent.eq_ignore_ascii_case("amp") {
                    Some('&')
                } else if ent.eq_ignore_ascii_case("quot") {
                    Some('"')
                } else if ent.eq_ignore_ascii_case("apos") {
                    Some('\'')
                } else if let Some(hex) = ent.strip_prefix("#x").or_else(|| ent.strip_prefix("#X"))
                {
                    u32::from_str_radix(hex, 16).ok().and_then(char::from_u32)
                } else if let Some(dec) = ent.strip_prefix('#') {
                    dec.parse::<u32>().ok().and_then(char::from_u32)
                } else {
                    None
                };
                if let Some(ch) = replaced {
                    out.push(ch);
                    i += 2 + semi_rel;
                    continue;
                }
            }
        }
        let ch = raw[i..].chars().next().unwrap_or(' ');
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn find_xml_local_tag(src: &str, local_name: &str, from: usize) -> Option<(usize, usize, usize)> {
    let bytes = src.as_bytes();
    let mut pos = from;
    while pos < bytes.len() {
        let Some(lt_rel) = src[pos..].find('<') else {
            return None;
        };
        let lt = pos + lt_rel;
        if src[lt..].starts_with("<!--") {
            if let Some(end_c) = src[lt + 4..].find("-->") {
                pos = lt + 7 + end_c;
                continue;
            }
            return None;
        }
        if src[lt..].starts_with("<![CDATA[") {
            if let Some(end_cd) = src[lt + 9..].find("]]>") {
                pos = lt + 12 + end_cd;
                continue;
            }
            return None;
        }
        let Some(gt_rel) = src[lt + 1..].find('>') else {
            return None;
        };
        let gt = lt + 1 + gt_rel;
        let tag_inside = src[lt + 1..gt].trim();
        pos = gt + 1;
        if tag_inside.starts_with('/') || tag_inside.starts_with('?') || tag_inside.starts_with('!') || tag_inside.ends_with('/') {
            continue;
        }
        let qname = tag_inside
            .split(|c: char| c.is_ascii_whitespace())
            .next()
            .unwrap_or("");
        let local = qname.rsplit(':').next().unwrap_or(qname);
        if !local.eq_ignore_ascii_case(local_name) {
            continue;
        }
        // Locate matching closing tag `</...local_name>`
        let mut scan = gt + 1;
        while scan < bytes.len() {
            let Some(clt_rel) = src[scan..].find("</") else {
                return None;
            };
            let clt = scan + clt_rel;
            if src[scan..clt].contains("<![CDATA[") {
                if let Some(cd_rel) = src[scan..].find("<![CDATA[") {
                    let cd_start = scan + cd_rel + 9;
                    if let Some(cd_end) = src[cd_start..].find("]]>") {
                        if cd_start + cd_end > clt {
                            scan = cd_start + cd_end + 3;
                            continue;
                        }
                    }
                }
            }
            let Some(cgt_rel) = src[clt + 2..].find('>') else {
                return None;
            };
            let cgt = clt + 2 + cgt_rel;
            let close_qname = src[clt + 2..cgt].trim();
            let close_local = close_qname.rsplit(':').next().unwrap_or(close_qname);
            if close_local.eq_ignore_ascii_case(local_name) {
                return Some((gt + 1, clt, cgt + 1));
            }
            scan = cgt + 1;
        }
        return None;
    }
    None
}

/// Parses an RFC 4791 `<d:multistatus>` XML payload and extracts `(href, etag, calendar_data_ics)` tuples.
pub fn parse_caldav_multistatus_xml(xml: &str) -> Vec<(String, String, String)> {
    let mut results = Vec::new();
    let scope = match find_xml_local_tag(xml, "multistatus", 0) {
        Some((s, e, _)) => &xml[s..e],
        None => xml,
    };
    let mut cursor = 0usize;
    while let Some((r_start, r_end, r_after)) = find_xml_local_tag(scope, "response", cursor) {
        cursor = r_after;
        let resp_xml = &scope[r_start..r_end];
        let href = find_xml_local_tag(resp_xml, "href", 0)
            .map(|(s, e, _)| String::from(unescape_xml_entities(&resp_xml[s..e]).trim()))
            .unwrap_or_default();
        let etag = find_xml_local_tag(resp_xml, "getetag", 0)
            .map(|(s, e, _)| String::from(unescape_xml_entities(&resp_xml[s..e]).trim()))
            .unwrap_or_default();
        let cal_data = find_xml_local_tag(resp_xml, "calendar-data", 0)
            .map(|(s, e, _)| {
                let unesc = unescape_xml_entities(&resp_xml[s..e]);
                String::from(unesc.trim())
            })
            .unwrap_or_default();
        if !cal_data.is_empty() {
            results.push((href, etag, cal_data));
        }
    }
    results
}

/// Two-way CalDAV UID merge & deduplication statistics.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CalDavSyncStats {
    pub resources_parsed: usize,
    pub inserted: usize,
    pub updated: usize,
}

fn parse_wmos_local_uid(uid: &str) -> Option<u32> {
    let rest = uid.strip_prefix("wmos-cal-")?;
    let num_part = rest.split('@').next()?;
    num_part.parse::<u32>().ok()
}

/// Merges a CalDAV `<d:multistatus>` XML response into the live Calendar store, deduplicating by RFC 5545 `UID`.
pub fn merge_caldav_multistatus_into_calendar(xml: &str) -> CalDavSyncStats {
    let resources = parse_caldav_multistatus_xml(xml);
    let mut inserted = 0usize;
    let mut updated = 0usize;

    let snapshot = {
        let mut g = Guard::acquire(&CAL);
        let st = g.state_mut();
        for (_href, etag, ics_blob) in &resources {
            let parsed_events = import_icalendar_ics(ics_blob);
            for ev in parsed_events {
                let recur_mode = ev.rrule.map_or(RECUR_NONE, |r| r.freq.to_recur_mode());
                let existing_id = st
                    .uid_map
                    .get(&ev.uid)
                    .map(|(id, _)| *id)
                    .or_else(|| {
                        parse_wmos_local_uid(&ev.uid)
                            .filter(|&cid| st.items.iter().any(|it| it.id == cid))
                    });

                if let Some(eid) = existing_id {
                    if let Some(slot) = st.items.iter_mut().find(|it| it.id == eid) {
                        slot.year = ev.year;
                        slot.month = ev.month;
                        slot.day = ev.day;
                        slot.title = ev.summary.clone();
                        slot.done = ev.done;
                        slot.start_min = ev.start_min;
                        slot.duration_min = ev.duration_min.clamp(15, 480);
                        slot.category = ev.category.min(3);
                        slot.priority = ev.priority.min(3);
                        slot.recur = recur_mode;
                        st.uid_map.insert(ev.uid, (eid, etag.clone()));
                        st.dirty = true;
                        updated += 1;
                        continue;
                    }
                }

                if st.items.len() < MAX_REMINDERS {
                    let id = st.next_id;
                    st.next_id = st.next_id.saturating_add(1);
                    st.items.push(ReminderItem {
                        id,
                        year: ev.year,
                        month: ev.month,
                        day: ev.day,
                        title: ev.summary.clone(),
                        done: ev.done,
                        start_min: ev.start_min,
                        duration_min: ev.duration_min.clamp(15, 480),
                        category: ev.category.min(3),
                        priority: ev.priority.min(3),
                        recur: recur_mode,
                    });
                    st.uid_map.insert(ev.uid, (id, etag.clone()));
                    st.dirty = true;
                    inserted += 1;
                }
            }
        }
        if inserted > 0 || updated > 0 {
            Some(st.items.clone())
        } else {
            None
        }
    };

    if let Some(ref snap) = snapshot {
        save_to_disk_unlocked(snap);
    }

    CalDavSyncStats {
        resources_parsed: resources.len(),
        inserted,
        updated,
    }
}

/// Live CalDAV `REPORT` fetch + two-way `UID` merge over TCP or TLS 1.3/1.2 when network is up.
#[allow(dead_code)]
pub fn sync_caldav_live(
    host: &str,
    port: u16,
    use_tls: bool,
    cal_path: &str,
    start_utc: &str,
    end_utc: &str,
) -> Result<CalDavSyncStats, &'static str> {
    if !crate::net::is_up() {
        return Err("Network interface is offline");
    }
    let (clean_host, ip, _) = crate::net::resolve_host(host)?;
    let req = build_caldav_report_request(&clean_host, cal_path, start_utc, end_utc);
    let raw = if use_tls {
        let mut tls = crate::net::tls::TlsStream::connect(ip, port, &clean_host)?;
        tls.write_all(req.as_bytes())?;
        let resp = tls.read_to_end(256 * 1024, 240);
        tls.close();
        resp
    } else {
        let mut tcp = crate::net::tcp::TcpStream::connect(ip, port)?;
        tcp.send_all(req.as_bytes())?;
        let resp = tcp.recv_some(16, 240)?;
        tcp.close();
        resp
    };
    let text = String::from_utf8_lossy(&raw);
    let xml_body = match text.find("\r\n\r\n") {
        Some(idx) => &text[idx + 4..],
        None => text.as_ref(),
    };
    Ok(merge_caldav_multistatus_into_calendar(xml_body))
}

/// Wave 3 (`v92.0.0`) self-test for RFC 5545 iCalendar (`.ics`) & RFC 4791 CalDAV two-way sync.
pub fn caldav_ics_v80_selftest() -> bool {
    // 1. Export & import round-trip with escaped punctuation, newlines, RRULE, and VALARM -PT15M
    let ev1 = ParsedIcsEvent {
        uid: String::from("caldav-ev-1001@wmos.dev"),
        year: 2026,
        month: 12,
        day: 25,
        start_min: Some(9 * 60 + 30),
        end_year: 2026,
        end_month: 12,
        end_day: 25,
        end_min: Some(10 * 60 + 45),
        duration_min: 75,
        summary: String::from("Wave 3 Review, Sync; Architecture"),
        description: String::from("Agenda:\n1. RFC 5545 iCalendar\n2. RFC 4791 CalDAV, ETag; UID"),
        location: String::from("Cupertino, Bldg 4; Room 12"),
        rrule: Some(IcsRrule {
            freq: IcsFreq::Weekly,
            count: Some(6),
            interval: 2,
        }),
        alarm_trigger_mins: Some(-15),
        category: CAT_WORK,
        priority: 3,
        done: false,
    };
    let ev2 = ParsedIcsEvent {
        uid: String::from("caldav-ev-1002@wmos.dev"),
        year: 2026,
        month: 12,
        day: 31,
        start_min: None,
        end_year: 2027,
        end_month: 1,
        end_day: 1,
        end_min: None,
        duration_min: 60,
        summary: String::from("Annual Milestone Freeze"),
        description: String::from("Full-day release milestone"),
        location: String::from("Shanghai HQ"),
        rrule: Some(IcsRrule {
            freq: IcsFreq::Yearly,
            count: None,
            interval: 1,
        }),
        alarm_trigger_mins: None,
        category: CAT_URGENT,
        priority: 2,
        done: true,
    };

    let exported = export_icalendar_ics(&[ev1.clone(), ev2.clone()]);
    if !exported.contains("BEGIN:VCALENDAR\r\n")
        || !exported.contains("VERSION:2.0\r\n")
        || !exported.contains("PRODID:-//WMOS//Calendar//CN\r\n")
        || !exported.contains("RRULE:FREQ=WEEKLY;COUNT=6;INTERVAL=2\r\n")
        || !exported.contains("TRIGGER:-PT15M\r\n")
    {
        return false;
    }

    // Also verify explicit RFC 5545 CRLF-space line unfolding on manually folded input
    let folded_sample = "BEGIN:VCALENDAR\r\n\
VERSION:2.0\r\n\
PRODID:-//WMOS//Calendar//CN\r\n\
BEGIN:VEVENT\r\n\
UID:folded-uid-77@wmos.dev\r\n\
DTSTART:20261226T140000Z\r\n\
DTEND:20261226T150000Z\r\n\
SUMMARY:Folded Line\\, Semicolon\\; And\r\n Continuation Segment\r\n\
DESCRIPTION:Line1\\nLine2\r\n \\,Continued\r\n\
LOCATION:Lab\\; East\r\n\
RRULE:FREQ=MONTHLY;COUNT=12;INTERVAL=1\r\n\
BEGIN:VALARM\r\n\
ACTION:DISPLAY\r\n\
DESCRIPTION:Alarm Inner Text\r\n\
TRIGGER:-PT15M\r\n\
END:VALARM\r\n\
END:VEVENT\r\n\
END:VCALENDAR\r\n";

    let rt = import_icalendar_ics(&exported);
    let folded_parsed = import_icalendar_ics(folded_sample);
    if rt.len() != 2
        || rt[0].uid != ev1.uid
        || rt[0].summary != ev1.summary
        || rt[0].description != ev1.description
        || rt[0].location != ev1.location
        || rt[0].start_min != Some(9 * 60 + 30)
        || rt[0].duration_min != 75
        || rt[0].rrule != ev1.rrule
        || rt[0].alarm_trigger_mins != Some(-15)
        || rt[1].start_min.is_some()
        || !rt[1].done
        || rt[1].rrule
            != Some(IcsRrule {
                freq: IcsFreq::Yearly,
                count: None,
                interval: 1,
            })
    {
        return false;
    }

    if folded_parsed.len() != 1
        || folded_parsed[0].summary != "Folded Line, Semicolon; AndContinuation Segment"
        || folded_parsed[0].description != "Line1\nLine2,Continued"
        || folded_parsed[0].location != "Lab; East"
        || folded_parsed[0].alarm_trigger_mins != Some(-15)
    {
        return false;
    }

    // Also verify ReminderItem slice export compatibility
    let rem_ics = export_icalendar_ics(&list_reminders());
    if !rem_ics.contains("PRODID:-//WMOS//Calendar//CN\r\n") {
        return false;
    }

    // 2. RFC 4791 CalDAV REPORT & PUT HTTP builders
    let report_req = build_caldav_report_request(
        "caldav.wmos.dev",
        "/calendars/wmos/work/",
        "20261201T000000Z",
        "20261231T235959Z",
    );
    let put_req = build_caldav_put_ics_request(
        "caldav.wmos.dev",
        "/calendars/wmos/work/ev1001.ics",
        Some("\"etag-v1\""),
        &exported,
    );
    if !report_req.starts_with("REPORT /calendars/wmos/work/ HTTP/1.1\r\n")
        || !report_req.contains("Depth: 1\r\n")
        || !report_req.contains("<C:time-range start=\"20261201T000000Z\" end=\"20261231T235959Z\"/>")
        || !put_req.starts_with("PUT /calendars/wmos/work/ev1001.ics HTTP/1.1\r\n")
        || !put_req.contains("If-Match: \"etag-v1\"\r\n")
        || !put_req.contains("Content-Type: text/calendar")
    {
        return false;
    }

    // 3. RFC 4791 <d:multistatus> XML parse & two-way UID merge/dedup into Calendar
    let xml_wave1 = "<?xml version=\"1.0\" encoding=\"utf-8\"?>\r\n\
<d:multistatus xmlns:d=\"DAV:\" xmlns:c=\"urn:ietf:params:xml:ns:caldav\">\r\n\
  <d:response>\r\n\
    <d:href>/calendars/wmos/sync-a.ics</d:href>\r\n\
    <d:propstat>\r\n\
      <d:prop>\r\n\
        <d:getetag>&quot;etag-a1&quot;</d:getetag>\r\n\
        <c:calendar-data>BEGIN:VCALENDAR&#13;&#10;VERSION:2.0&#13;&#10;PRODID:-//WMOS//Calendar//CN&#13;&#10;BEGIN:VEVENT&#13;&#10;UID:caldav-sync-alpha@wmos.dev&#13;&#10;DTSTART:20261227T100000Z&#13;&#10;DTEND:20261227T110000Z&#13;&#10;SUMMARY:CalDAV Alpha Sync v1&#13;&#10;RRULE:FREQ=DAILY;INTERVAL=1&#13;&#10;BEGIN:VALARM&#13;&#10;ACTION:DISPLAY&#13;&#10;TRIGGER:-PT15M&#13;&#10;END:VALARM&#13;&#10;END:VEVENT&#13;&#10;END:VCALENDAR</c:calendar-data>\r\n\
      </d:prop>\r\n\
      <d:status>HTTP/1.1 200 OK</d:status>\r\n\
    </d:propstat>\r\n\
  </d:response>\r\n\
  <d:response>\r\n\
    <d:href>/calendars/wmos/sync-b.ics</d:href>\r\n\
    <d:propstat>\r\n\
      <d:prop>\r\n\
        <d:getetag>\"etag-b1\"</d:getetag>\r\n\
        <c:calendar-data><![CDATA[BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//WMOS//Calendar//CN\r\nBEGIN:VEVENT\r\nUID:caldav-sync-beta@wmos.dev\r\nDTSTART:20261228T160000Z\r\nDTEND:20261228T173000Z\r\nSUMMARY:CalDAV Beta Planning\r\nEND:VEVENT\r\nEND:VCALENDAR]]></c:calendar-data>\r\n\
      </d:prop>\r\n\
    </d:propstat>\r\n\
  </d:response>\r\n\
</d:multistatus>";

    let xml_wave2_update = "<d:multistatus xmlns:d=\"DAV:\" xmlns:c=\"urn:ietf:params:xml:ns:caldav\">\
<d:response>\
<d:href>/calendars/wmos/sync-a.ics</d:href>\
<d:propstat><d:prop>\
<d:getetag>\"etag-a2\"</d:getetag>\
<c:calendar-data>BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//WMOS//Calendar//CN\r\nBEGIN:VEVENT\r\nUID:caldav-sync-alpha@wmos.dev\r\nDTSTART:20261227T103000Z\r\nDTEND:20261227T113000Z\r\nSUMMARY:CalDAV Alpha Sync v2 Updated\r\nEND:VEVENT\r\nEND:VCALENDAR</c:calendar-data>\
</d:prop></d:propstat>\
</d:response>\
</d:multistatus>";

    let parsed_xml = parse_caldav_multistatus_xml(xml_wave1);
    if parsed_xml.len() != 2
        || parsed_xml[0].0 != "/calendars/wmos/sync-a.ics"
        || parsed_xml[0].1 != "\"etag-a1\""
        || parsed_xml[1].0 != "/calendars/wmos/sync-b.ics"
    {
        return false;
    }

    // Snapshot global Calendar state before testing live merge/dedup, then restore cleanly
    let (saved_next_id, saved_items, saved_uid_map) = {
        let mut g = Guard::acquire(&CAL);
        let st = g.state_mut();
        (st.next_id, st.items.clone(), st.uid_map.clone())
    };

    let count_before = saved_items.len();
    let stats1 = merge_caldav_multistatus_into_calendar(xml_wave1);
    let count_after_1 = list_reminders().len();
    let stats2 = merge_caldav_multistatus_into_calendar(xml_wave2_update);
    let items_after_2 = list_reminders();
    let updated_hit = items_after_2.iter().any(|it| {
        it.title == "CalDAV Alpha Sync v2 Updated" && it.start_min == Some(10 * 60 + 30)
    });

    {
        let mut g = Guard::acquire(&CAL);
        let st = g.state_mut();
        st.next_id = saved_next_id;
        st.items = saved_items;
        st.uid_map = saved_uid_map;
    }

    stats1.resources_parsed == 2
        && stats1.inserted == 2
        && stats1.updated == 0
        && count_after_1 == count_before + 2
        && stats2.resources_parsed == 1
        && stats2.inserted == 0
        && stats2.updated == 1
        && items_after_2.len() == count_before + 2
        && updated_hit
}

// ============================================================================
// v92.0.0 Apple Reminders Pro (`提醒事项`) & 4-in-1 Clock Pro (`时钟`)
// ============================================================================

/// A nested subtask inside an Apple Reminders Pro item.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReminderSubtask {
    pub id: u32,
    pub title: String,
    pub done: bool,
}

/// Rich reminder record supporting nested subtasks, flags, priorities, and
/// bidirectional link synchronization with Calendar events.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReminderProItem {
    pub id: u32,
    pub title: String,
    pub notes: String,
    pub due_year: u16,
    pub due_month: u8,
    pub due_day: u8,
    pub due_min: Option<u16>,
    pub priority: u8,
    pub flagged: bool,
    pub done: bool,
    pub category: u8,
    pub linked_event_id: Option<u32>,
    pub subtasks: Vec<ReminderSubtask>,
}

impl ReminderProItem {
    /// Returns `(completed_subtasks, total_subtasks)`.
    pub fn subtask_progress(&self) -> (usize, usize) {
        let done = self.subtasks.iter().filter(|s| s.done).count();
        (done, self.subtasks.len())
    }
}

/// 2x2 Smart Kanban bento counters for Apple Reminders.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SmartKanbanCounts {
    pub today: usize,
    pub scheduled: usize,
    pub all: usize,
    pub flagged: usize,
    pub completed: usize,
}

/// Apple Reminders Pro board with nested subtasks, priority/flag toggles,
/// 2x2 smart Kanban counts, and bidirectional Calendar synchronization.
#[derive(Clone, Debug, Default)]
pub struct RemindersBoard {
    pub items: Vec<ReminderProItem>,
    next_id: u32,
    next_subtask_id: u32,
}

impl RemindersBoard {
    /// Creates an empty Reminders Pro board.
    pub fn new() -> Self {
        Self {
            items: Vec::new(),
            next_id: 1,
            next_subtask_id: 1,
        }
    }

    /// Creates a board seeded with realistic daily tasks and nested subtasks.
    pub fn seeded(today_year: u16, today_month: u8, today_day: u8) -> Self {
        let mut board = Self::new();
        let a = board.add_item(
            "Ship WMOS v92 release notes",
            today_year,
            today_month,
            today_day,
            Some(10 * 60),
            2,
            true,
            CAT_WORK,
        );
        board.add_subtask(a, "Verify Reminders <-> Calendar sync");
        board.add_subtask(a, "Check Clock Pro Pomodoro ring");
        let b = board.add_item(
            "Review Q16.16 Math Notes curves",
            today_year,
            today_month,
            today_day,
            Some(15 * 60 + 30),
            1,
            false,
            CAT_PERSONAL,
        );
        board.add_subtask(b, "Plot y = sin_deg(x*4)");
        let (ny, nm, nd) = add_days(today_year, today_month, today_day, 1);
        board.add_item(
            "Archive Time Machine snapshot",
            ny,
            nm,
            nd,
            Some(18 * 60),
            1,
            true,
            CAT_URGENT,
        );
        board
    }

    /// Adds a new reminder item and returns its unique ID.
    #[allow(clippy::too_many_arguments)]
    pub fn add_item(
        &mut self,
        title: &str,
        due_year: u16,
        due_month: u8,
        due_day: u8,
        due_min: Option<u16>,
        priority: u8,
        flagged: bool,
        category: u8,
    ) -> u32 {
        let id = self.next_id.max(1);
        self.next_id = id.saturating_add(1);
        let y = due_year.clamp(1970, 2099);
        let m = due_month.clamp(1, 12);
        let d = due_day.clamp(1, days_in_month(y, m));
        self.items.push(ReminderProItem {
            id,
            title: String::from(title.trim()),
            notes: String::new(),
            due_year: y,
            due_month: m,
            due_day: d,
            due_min: due_min.filter(|&v| v < 1440),
            priority: priority.min(3),
            flagged,
            done: false,
            category: category.min(3),
            linked_event_id: None,
            subtasks: Vec::new(),
        });
        id
    }

    /// Finds an immutable reference to a reminder item by ID.
    pub fn get(&self, id: u32) -> Option<&ReminderProItem> {
        self.items.iter().find(|it| it.id == id)
    }

    /// Appends a nested subtask to reminder `parent_id`, returning its subtask ID.
    pub fn add_subtask(&mut self, parent_id: u32, title: &str) -> Option<u32> {
        let clean = title.trim();
        if clean.is_empty() {
            return None;
        }
        let item = self.items.iter_mut().find(|it| it.id == parent_id)?;
        let sid = self.next_subtask_id.max(1);
        self.next_subtask_id = sid.saturating_add(1);
        item.subtasks.push(ReminderSubtask {
            id: sid,
            title: String::from(clean),
            done: false,
        });
        Some(sid)
    }

    /// Toggles completion state of subtask `sub_id` under `parent_id`.
    pub fn toggle_subtask(&mut self, parent_id: u32, sub_id: u32) -> Option<bool> {
        let item = self.items.iter_mut().find(|it| it.id == parent_id)?;
        let sub = item.subtasks.iter_mut().find(|s| s.id == sub_id)?;
        sub.done = !sub.done;
        Some(sub.done)
    }

    /// Toggles flagged status of reminder `id`.
    pub fn toggle_flag(&mut self, id: u32) -> Option<bool> {
        let item = self.items.iter_mut().find(|it| it.id == id)?;
        item.flagged = !item.flagged;
        Some(item.flagged)
    }

    /// Sets priority (`0..=3`) of reminder `id`.
    pub fn set_priority(&mut self, id: u32, prio: u8) -> bool {
        if let Some(item) = self.items.iter_mut().find(|it| it.id == id) {
            item.priority = prio.min(3);
            true
        } else {
            false
        }
    }

    /// Toggles completion status of reminder `id`, keeping linked Calendar event in sync.
    pub fn toggle_done(&mut self, id: u32) -> Option<bool> {
        let (done, linked) = {
            let item = self.items.iter_mut().find(|it| it.id == id)?;
            item.done = !item.done;
            (item.done, item.linked_event_id)
        };
        if let Some(ev_id) = linked {
            let cal_items = list_reminders();
            if let Some(ev) = cal_items.iter().find(|e| e.id == ev_id) {
                if ev.done != done {
                    let _ = toggle_reminder_by_id(ev_id);
                }
            }
        }
        Some(done)
    }

    /// Computes live 2x2 smart Kanban counts (`Today`, `Scheduled`, `All`, `Flagged`, `Completed`).
    pub fn kanban_counts(&self, today_y: u16, today_m: u8, today_d: u8) -> SmartKanbanCounts {
        let mut counts = SmartKanbanCounts::default();
        for it in &self.items {
            if it.done {
                counts.completed += 1;
                continue;
            }
            counts.all += 1;
            if it.due_year == today_y && it.due_month == today_m && it.due_day == today_d {
                counts.today += 1;
            }
            if it.due_min.is_some()
                || (it.due_year, it.due_month, it.due_day) > (today_y, today_m, today_d)
            {
                counts.scheduled += 1;
            }
            if it.flagged {
                counts.flagged += 1;
            }
        }
        counts
    }

    /// Pushes a single reminder to Calendar and stores its `linked_event_id`.
    pub fn sync_item_to_calendar(&mut self, id: u32) -> Option<u32> {
        let (year, month, day, title, due_min, category, priority, done, existing) = {
            let it = self.items.iter().find(|r| r.id == id)?;
            (
                it.due_year,
                it.due_month,
                it.due_day,
                it.title.clone(),
                it.due_min,
                it.category,
                it.priority,
                it.done,
                it.linked_event_id,
            )
        };
        if let Some(ev_id) = existing {
            let _ = update_reminder_by_id(ev_id, &title, due_min, 30, category, priority, RECUR_NONE);
            let cal_items = list_reminders();
            if let Some(ev) = cal_items.iter().find(|e| e.id == ev_id) {
                if ev.done != done {
                    let _ = toggle_reminder_by_id(ev_id);
                }
            }
            return Some(ev_id);
        }
        let ev_id =
            add_reminder_ex(year, month, day, &title, due_min, 30, category, priority, RECUR_NONE)
                .ok()?;
        if done {
            let _ = toggle_reminder_by_id(ev_id);
        }
        if let Some(it) = self.items.iter_mut().find(|r| r.id == id) {
            it.linked_event_id = Some(ev_id);
        }
        Some(ev_id)
    }

    /// Performs bidirectional synchronization between this `RemindersBoard` and global Calendar events.
    /// Returns `(pushed_or_updated_count, pulled_from_calendar_count)`.
    pub fn sync_with_calendar(&mut self) -> (usize, usize) {
        let mut pushed = 0usize;
        let ids: Vec<u32> = self.items.iter().map(|it| it.id).collect();
        for id in ids {
            if self.sync_item_to_calendar(id).is_some() {
                pushed += 1;
            }
        }

        let cal_items = list_reminders();
        let mut pulled = 0usize;
        for ev in cal_items {
            if let Some(local) = self.items.iter_mut().find(|it| it.linked_event_id == Some(ev.id)) {
                local.title = ev.title;
                local.due_year = ev.year;
                local.due_month = ev.month;
                local.due_day = ev.day;
                local.due_min = ev.start_min;
                local.priority = ev.priority;
                local.category = ev.category;
                local.done = ev.done;
            } else {
                let id = self.next_id.max(1);
                self.next_id = id.saturating_add(1);
                self.items.push(ReminderProItem {
                    id,
                    title: ev.title,
                    notes: String::new(),
                    due_year: ev.year,
                    due_month: ev.month,
                    due_day: ev.day,
                    due_min: ev.start_min,
                    priority: ev.priority,
                    flagged: ev.priority >= 2,
                    done: ev.done,
                    category: ev.category,
                    linked_event_id: Some(ev.id),
                    subtasks: Vec::new(),
                });
                pulled += 1;
            }
        }
        (pushed, pulled)
    }

    /// Renders the 2x2 Apple Reminders Smart Kanban Bento grid and top task rows.
    #[allow(clippy::too_many_arguments)]
    pub fn draw_kanban_bento(
        &self,
        fb: &mut Framebuffer,
        x: usize,
        y: usize,
        w: usize,
        h: usize,
        today: (u16, u8, u8),
        pal: ThemePalette,
    ) {
        if w < 160 || h < 120 {
            return;
        }
        let counts = self.kanban_counts(today.0, today.1, today.2);
        let gap = 10usize;
        let card_w = w.saturating_sub(gap) / 2;
        let bento_h = (h / 2).clamp(96, 148);
        let card_h = bento_h.saturating_sub(gap) / 2;
        let is_light = pal.win_bg.r > 180;
        let card_bg = if is_light {
            Color::rgb(255, 255, 255)
        } else {
            Color::rgb(34, 38, 48)
        };
        let border_col = if is_light {
            Color::rgb(220, 224, 232)
        } else {
            Color::rgb(62, 68, 84)
        };

        let tiles: [(&str, usize, Color, usize, usize); 4] = [
            ("Today", counts.today, Color::rgb(0x0A, 0x84, 0xFF), x, y),
            (
                "Scheduled",
                counts.scheduled,
                Color::rgb(0xFF, 0x45, 0x3A),
                x + card_w + gap,
                y,
            ),
            (
                "All",
                counts.all,
                Color::rgb(0x64, 0x74, 0x8B),
                x,
                y + card_h + gap,
            ),
            (
                "Flagged",
                counts.flagged,
                Color::rgb(0xFF, 0x9F, 0x0A),
                x + card_w + gap,
                y + card_h + gap,
            ),
        ];

        for &(label, count, accent, cx, cy) in &tiles {
            fb.fill_rounded_rect_alpha(cx, cy, card_w, card_h, 12, card_bg, 236);
            fb.draw_rounded_rect_outline_alpha(cx, cy, card_w, card_h, 12, border_col, 160);
            let badge_r = 10isize;
            let bx2 = ((cx + 18) as isize) * 2;
            let by2 = ((cy + 18) as isize) * 2;
            fb.draw_circle_aa_alpha(bx2, by2, badge_r * 2, accent, 240);
            let cnt_s = format!("{}", count);
            let cnt_w = cnt_s.len() * 8;
            let cnt_x = (cx + card_w).saturating_sub(cnt_w + 12);
            fb.draw_str_clipped(cnt_x, cy + 12, cnt_w + 4, &cnt_s, pal.text_primary, None);
            let lbl_y = (cy + card_h).saturating_sub(20);
            fb.draw_str_clipped(cx + 12, lbl_y, card_w.saturating_sub(20), label, pal.text_muted, None);
        }

        // Render compact task list with nested subtask progress bars below the 2x2 bento grid.
        let mut row_y = y + bento_h + 12;
        let row_h = 28usize;
        for item in self.items.iter().take(6) {
            if row_y + row_h > y + h {
                break;
            }
            let row_bg = if item.done {
                Color::rgb(
                    card_bg.r.saturating_sub(8),
                    card_bg.g.saturating_sub(8),
                    card_bg.b.saturating_sub(8),
                )
            } else {
                card_bg
            };
            fb.fill_rounded_rect_alpha(x, row_y, w, row_h - 4, 8, row_bg, 210);
            let cat_col = category_color(item.category);
            fb.draw_ring_aa(
                ((x + 14) as isize) * 2,
                ((row_y + 12) as isize) * 2,
                14,
                10,
                cat_col,
                235,
            );
            if item.done {
                fb.draw_circle_aa_alpha(
                    ((x + 14) as isize) * 2,
                    ((row_y + 12) as isize) * 2,
                    8,
                    cat_col,
                    235,
                );
            }
            let mut label = item.title.clone();
            if item.priority > 0 {
                label.push(' ');
                label.push_str(priority_badge(item.priority));
            }
            fb.draw_str_clipped(
                x + 28,
                row_y + 6,
                w.saturating_sub(110),
                &label,
                if item.done { pal.text_muted } else { pal.text_primary },
                None,
            );
            if item.flagged {
                fb.draw_circle_aa_alpha(
                    ((x + w - 16) as isize) * 2,
                    ((row_y + 12) as isize) * 2,
                    7,
                    Color::rgb(0xFF, 0x9F, 0x0A),
                    240,
                );
            }
            let (sdone, stot) = item.subtask_progress();
            if stot > 0 {
                let tag = format!("{}/{}", sdone, stot);
                fb.draw_str_clipped(
                    (x + w).saturating_sub(62),
                    row_y + 6,
                    38,
                    &tag,
                    pal.text_muted,
                    None,
                );
            }
            row_y += row_h;
        }
    }
}

/// Alarm entry for the 4-in-1 Clock Pro suite.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AlarmEntry {
    pub id: u32,
    pub hour: u8,
    pub minute: u8,
    pub label: String,
    pub enabled: bool,
    pub repeat_mask: u8,
    pub snoozed_until_min: Option<u16>,
    pub triggered: bool,
}

impl AlarmEntry {
    /// Creates a new alarm entry.
    pub fn new(id: u32, hour: u8, minute: u8, label: &str, enabled: bool) -> Self {
        Self {
            id,
            hour: hour % 24,
            minute: minute % 60,
            label: String::from(label.trim()),
            enabled,
            repeat_mask: 0,
            snoozed_until_min: None,
            triggered: false,
        }
    }

    /// Toggles the enabled state and clears any active snooze/trigger flag when disabled.
    pub fn toggle(&mut self) -> bool {
        self.enabled = !self.enabled;
        if !self.enabled {
            self.snoozed_until_min = None;
            self.triggered = false;
        }
        self.enabled
    }

    /// Snoozes this alarm by `minutes` from its target (or current) minute of day.
    pub fn snooze(&mut self, cur_hour: u8, cur_min: u8, minutes: u16) {
        let now_min = (cur_hour as u16 % 24) * 60 + (cur_min as u16 % 60);
        self.snoozed_until_min = Some((now_min + minutes.max(1)) % 1440);
        self.triggered = false;
    }

    /// Dismisses a triggered alarm and clears snooze state.
    pub fn dismiss(&mut self) {
        self.snoozed_until_min = None;
        self.triggered = false;
    }

    /// Evaluates whether the alarm triggers at `(cur_hour, cur_min, cur_weekday_sun0)`.
    pub fn check_trigger(&mut self, cur_hour: u8, cur_min: u8, cur_weekday_sun0: u8) -> bool {
        if !self.enabled {
            return false;
        }
        if self.repeat_mask != 0 && (self.repeat_mask & (1u8 << (cur_weekday_sun0 & 7))) == 0 {
            return false;
        }
        let now_min = (cur_hour as u16 % 24) * 60 + (cur_min as u16 % 60);
        if let Some(snooze_min) = self.snoozed_until_min {
            if now_min == snooze_min {
                self.snoozed_until_min = None;
                self.triggered = true;
                return true;
            }
            return false;
        }
        let target_min = (self.hour as u16 % 24) * 60 + (self.minute as u16 % 60);
        if now_min == target_min {
            self.triggered = true;
            return true;
        }
        false
    }
}

/// High-precision millisecond stopwatch with lap split table.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct StopwatchPro {
    pub elapsed_ms: u64,
    pub running: bool,
    pub laps: Vec<(u16, u64, u64)>,
    next_lap_seq: u16,
}

impl StopwatchPro {
    /// Creates a stopped stopwatch at `00:00.000`.
    pub fn new() -> Self {
        Self::default()
    }

    pub fn start(&mut self) {
        self.running = true;
    }

    pub fn pause(&mut self) {
        self.running = false;
    }

    pub fn reset(&mut self) {
        self.elapsed_ms = 0;
        self.running = false;
        self.laps.clear();
        self.next_lap_seq = 0;
    }

    /// Advances elapsed time by `delta_ms` if currently running.
    pub fn advance_ms(&mut self, delta_ms: u64) {
        if self.running {
            self.elapsed_ms = self.elapsed_ms.saturating_add(delta_ms);
        }
    }

    /// Records a lap entry `(lap_no, cumulative_ms, split_ms)` and returns it.
    pub fn lap(&mut self) -> (u16, u64, u64) {
        let prev = self.laps.last().map(|&(_, cum, _)| cum).unwrap_or(0);
        let split = self.elapsed_ms.saturating_sub(prev);
        self.next_lap_seq = self.next_lap_seq.saturating_add(1);
        let entry = (self.next_lap_seq, self.elapsed_ms, split);
        if self.laps.len() >= MAX_LAPS {
            self.laps.remove(0);
        }
        self.laps.push(entry);
        entry
    }

    /// Formats milliseconds as `MM:SS.mmm`.
    pub fn format_ms(ms: u64) -> String {
        let rem_ms = ms % 1000;
        let total_s = ms / 1000;
        let s = total_s % 60;
        let m = (total_s / 60).min(999);
        format!("{:02}:{:02}.{:03}", m, s, rem_ms)
    }
}

/// Phase state machine for the Focus Pomodoro Timer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PomodoroPhase {
    Focus,
    ShortBreak,
    LongBreak,
}

impl PomodoroPhase {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Focus => "Focus",
            Self::ShortBreak => "Short Break",
            Self::LongBreak => "Long Break",
        }
    }

    pub const fn accent(self) -> Color {
        match self {
            Self::Focus => Color::rgb(0xFF, 0x45, 0x3A),
            Self::ShortBreak => Color::rgb(0x30, 0xD1, 0x58),
            Self::LongBreak => Color::rgb(0x0A, 0x84, 0xFF),
        }
    }
}

/// Focus Pomodoro timer with phase transitions and ring progress calculation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PomodoroTimer {
    pub phase: PomodoroPhase,
    pub focus_secs: u32,
    pub short_break_secs: u32,
    pub long_break_secs: u32,
    pub rem_secs: u32,
    pub total_secs: u32,
    pub running: bool,
    pub completed_focus_cycles: u32,
}

impl PomodoroTimer {
    /// Creates a standard 25/5/15 minute Pomodoro timer.
    pub const fn new_default() -> Self {
        Self {
            phase: PomodoroPhase::Focus,
            focus_secs: 25 * 60,
            short_break_secs: 5 * 60,
            long_break_secs: 15 * 60,
            rem_secs: 25 * 60,
            total_secs: 25 * 60,
            running: false,
            completed_focus_cycles: 0,
        }
    }

    pub fn start(&mut self) {
        self.running = true;
    }

    pub fn pause(&mut self) {
        self.running = false;
    }

    pub fn reset(&mut self) {
        self.running = false;
        self.phase = PomodoroPhase::Focus;
        self.total_secs = self.focus_secs.max(1);
        self.rem_secs = self.total_secs;
        self.completed_focus_cycles = 0;
    }

    /// Advances the timer by `delta_secs`, returning `true` if a phase transition occurred.
    pub fn advance_secs(&mut self, delta_secs: u32) -> bool {
        if !self.running || delta_secs == 0 {
            return false;
        }
        if delta_secs < self.rem_secs {
            self.rem_secs -= delta_secs;
            return false;
        }
        match self.phase {
            PomodoroPhase::Focus => {
                self.completed_focus_cycles = self.completed_focus_cycles.saturating_add(1);
                if self.completed_focus_cycles % 4 == 0 {
                    self.phase = PomodoroPhase::LongBreak;
                    self.total_secs = self.long_break_secs.max(1);
                } else {
                    self.phase = PomodoroPhase::ShortBreak;
                    self.total_secs = self.short_break_secs.max(1);
                }
            }
            PomodoroPhase::ShortBreak | PomodoroPhase::LongBreak => {
                self.phase = PomodoroPhase::Focus;
                self.total_secs = self.focus_secs.max(1);
            }
        }
        self.rem_secs = self.total_secs;
        true
    }

    /// Returns elapsed progress in `0..=1000` permille for ring rendering.
    pub fn progress_permille(&self) -> u32 {
        let total = self.total_secs.max(1) as u64;
        let elapsed = total.saturating_sub(self.rem_secs as u64);
        ((elapsed * 1000) / total).min(1000) as u32
    }
}

/// 4-in-1 Clock Pro suite aggregating World Clock, Alarms, Stopwatch Pro, and Pomodoro.
#[derive(Clone, Debug)]
pub struct ClockProSuite {
    pub alarms: Vec<AlarmEntry>,
    pub stopwatch: StopwatchPro,
    pub pomodoro: PomodoroTimer,
    next_alarm_id: u32,
}

impl Default for ClockProSuite {
    fn default() -> Self {
        Self::new()
    }
}

impl ClockProSuite {
    /// Creates a new Clock Pro suite with default alarms.
    pub fn new() -> Self {
        Self {
            alarms: alloc::vec![
                AlarmEntry::new(1, 7, 30, "Morning Wake Up", true),
                AlarmEntry::new(2, 9, 15, "Daily Standup", true),
            ],
            stopwatch: StopwatchPro::new(),
            pomodoro: PomodoroTimer::new_default(),
            next_alarm_id: 3,
        }
    }

    /// Adds a new alarm and returns its ID.
    pub fn add_alarm(&mut self, hour: u8, minute: u8, label: &str, enabled: bool) -> u32 {
        let id = self.next_alarm_id.max(1);
        self.next_alarm_id = id.saturating_add(1);
        self.alarms.push(AlarmEntry::new(id, hour, minute, label, enabled));
        id
    }

    /// Evaluates all enabled alarms at `(cur_hour, cur_min, weekday_sun0)` and returns triggered IDs.
    pub fn poll_alarms(&mut self, cur_hour: u8, cur_min: u8, weekday_sun0: u8) -> Vec<u32> {
        let mut fired = Vec::new();
        for alarm in &mut self.alarms {
            if alarm.check_trigger(cur_hour, cur_min, weekday_sun0) {
                fired.push(alarm.id);
            }
        }
        fired
    }
}

/// Pure-integer LUT analog dial clock renderer with day/night face and 12-hour tick marks.
#[allow(clippy::too_many_arguments)]
pub fn draw_analog_clock_dial(
    fb: &mut Framebuffer,
    cx: usize,
    cy: usize,
    radius: usize,
    hour: u8,
    minute: u8,
    second: u8,
    is_daytime: bool,
    pal: ThemePalette,
) {
    if radius < 16 {
        return;
    }
    let face_col = if is_daytime {
        Color::rgb(248, 250, 252)
    } else {
        Color::rgb(22, 26, 36)
    };
    let rim_col = if is_daytime {
        Color::rgb(203, 213, 225)
    } else {
        Color::rgb(71, 85, 105)
    };
    let hand_col = if is_daytime {
        Color::rgb(15, 23, 42)
    } else {
        Color::rgb(241, 245, 249)
    };

    let cx2 = (cx as isize) * 2;
    let cy2 = (cy as isize) * 2;
    let r2 = (radius as isize) * 2;
    fb.draw_circle_aa_alpha(cx2, cy2, r2, face_col, 248);
    fb.draw_ring_aa(cx2, cy2, r2, r2 - 4, rim_col, 230);

    // 12-hour tick marks using pure-integer LUT.
    for h in 0..12usize {
        let step = (h * 64) / 12;
        let (dx, dy) = sin_cos_64(step);
        let r_out = (radius as i64) - 4;
        let r_in = if h % 3 == 0 {
            (radius as i64) - 10
        } else {
            (radius as i64) - 7
        };
        let x0 = cx as i64 + (dx as i64 * r_in) / 1024;
        let y0 = cy as i64 + (dy as i64 * r_in) / 1024;
        let x1 = cx as i64 + (dx as i64 * r_out) / 1024;
        let y1 = cy as i64 + (dy as i64 * r_out) / 1024;
        fb.draw_line_aa(x0, y0, x1, y1, if h % 3 == 0 { 16 } else { 10 }, rim_col, 220);
    }

    // Hour hand (12-hour cycle mapped onto 0..64 LUT steps).
    let hr_frac_steps = (((hour % 12) as usize) * 60 + (minute as usize % 60)) * 64 / 720;
    let (hx, hy) = sin_cos_64(hr_frac_steps);
    let hr_len = (radius as i64 * 50) / 100;
    fb.draw_line_aa(
        cx as i64,
        cy as i64,
        cx as i64 + (hx as i64 * hr_len) / 1024,
        cy as i64 + (hy as i64 * hr_len) / 1024,
        24,
        hand_col,
        255,
    );

    // Minute hand.
    let min_steps = ((minute as usize % 60) * 64) / 60;
    let (mx, my) = sin_cos_64(min_steps);
    let min_len = (radius as i64 * 72) / 100;
    fb.draw_line_aa(
        cx as i64,
        cy as i64,
        cx as i64 + (mx as i64 * min_len) / 1024,
        cy as i64 + (my as i64 * min_len) / 1024,
        16,
        hand_col,
        245,
    );

    // Second hand.
    let sec_steps = ((second as usize % 60) * 64) / 60;
    let (sx, sy) = sin_cos_64(sec_steps);
    let sec_len = (radius as i64 * 80) / 100;
    fb.draw_line_aa(
        cx as i64,
        cy as i64,
        cx as i64 + (sx as i64 * sec_len) / 1024,
        cy as i64 + (sy as i64 * sec_len) / 1024,
        8,
        Color::rgb(0xFF, 0x9F, 0x0A),
        255,
    );

    // Center pivot pin + day/night dot.
    fb.draw_circle_aa_alpha(cx2, cy2, 6, pal.accent, 255);
    let badge_col = if is_daytime {
        Color::rgb(0xF5, 0x9E, 0x0B)
    } else {
        Color::rgb(0x63, 0x66, 0xF1)
    };
    fb.draw_circle_aa_alpha(
        cx2,
        ((cy + radius / 2) as isize) * 2,
        5,
        badge_col,
        220,
    );
}

/// Renders a circular Pomodoro progress ring using pure-integer LUT segments.
pub fn draw_pomodoro_ring(
    fb: &mut Framebuffer,
    cx: usize,
    cy: usize,
    radius: usize,
    timer: &PomodoroTimer,
    pal: ThemePalette,
) {
    if radius < 18 {
        return;
    }
    let cx2 = (cx as isize) * 2;
    let cy2 = (cy as isize) * 2;
    let r2 = (radius as isize) * 2;
    let track_col = if pal.win_bg.r > 180 {
        Color::rgb(226, 232, 240)
    } else {
        Color::rgb(51, 65, 85)
    };
    fb.draw_ring_aa(cx2, cy2, r2 + 6, r2 - 6, track_col, 220);

    let steps = ((timer.progress_permille() as usize) * 64) / 1000;
    let accent = timer.phase.accent();
    if steps > 0 {
        let mut prev = sin_cos_64(0);
        for s in 1..=steps.min(64) {
            let cur = sin_cos_64(s);
            let x0 = cx as i64 + (prev.0 as i64 * radius as i64) / 1024;
            let y0 = cy as i64 + (prev.1 as i64 * radius as i64) / 1024;
            let x1 = cx as i64 + (cur.0 as i64 * radius as i64) / 1024;
            let y1 = cy as i64 + (cur.1 as i64 * radius as i64) / 1024;
            fb.draw_capsule_seg_aa(x0 * 16, y0 * 16, x1 * 16, y1 * 16, 48, accent, 250);
            prev = cur;
        }
    }

    let mm = timer.rem_secs / 60;
    let ss = timer.rem_secs % 60;
    let txt = format!("{:02}:{:02}", mm, ss);
    fb.draw_str_centered(
        cx.saturating_sub(radius),
        cy.saturating_sub(8),
        radius * 2,
        &txt,
        pal.text_primary,
        None,
    );
    fb.draw_str_centered(
        cx.saturating_sub(radius),
        cy + 8,
        radius * 2,
        timer.phase.label(),
        accent,
        None,
    );
}

/// Renders the combined 4-in-1 Clock Pro panel (World Clock dials, Alarms, Stopwatch, Pomodoro).
#[allow(clippy::too_many_arguments)]
pub fn draw_clock_pro_panel(
    fb: &mut Framebuffer,
    x: usize,
    y: usize,
    w: usize,
    h: usize,
    suite: &ClockProSuite,
    utc_hour: u8,
    utc_minute: u8,
    utc_second: u8,
    pal: ThemePalette,
) {
    if w < 220 || h < 140 {
        return;
    }
    let clocks = compute_world_clocks(utc_hour, utc_minute);
    let dial_r = (w / 14).clamp(20, 32);
    let col_w = w / 5;
    for (i, wc) in clocks.iter().enumerate() {
        let cx = x + i * col_w + col_w / 2;
        let cy = y + dial_r + 12;
        draw_analog_clock_dial(
            fb,
            cx,
            cy,
            dial_r,
            wc.hour,
            wc.minute,
            utc_second,
            wc.is_daytime,
            pal,
        );
        let city = if i18n::is_zh() { wc.city_zh } else { wc.city_en };
        fb.draw_str_centered(x + i * col_w, cy + dial_r + 6, col_w, city, pal.text_primary, None);
    }

    let lower_y = y + dial_r * 2 + 34;
    let lower_h = (y + h).saturating_sub(lower_y);
    if lower_h >= 84 {
        let pomo_cx = x + lower_h.min(110) / 2 + 12;
        let pomo_cy = lower_y + lower_h / 2;
        let pomo_r = (lower_h / 2).saturating_sub(14).clamp(22, 46);
        draw_pomodoro_ring(fb, pomo_cx, pomo_cy, pomo_r, &suite.pomodoro, pal);

        let info_x = pomo_cx + pomo_r + 24;
        let info_w = (x + w).saturating_sub(info_x + 8);
        let sw_txt = format!("Stopwatch: {}", StopwatchPro::format_ms(suite.stopwatch.elapsed_ms));
        fb.draw_str_clipped(info_x, lower_y + 8, info_w, &sw_txt, pal.text_primary, None);
        for (i, &(seq, cum, split)) in suite.stopwatch.laps.iter().rev().take(3).enumerate() {
            let line = format!(
                "L{}  {}  (+{})",
                seq,
                StopwatchPro::format_ms(cum),
                StopwatchPro::format_ms(split)
            );
            fb.draw_str_clipped(info_x, lower_y + 28 + i * 16, info_w, &line, pal.text_muted, None);
        }
    }
}
