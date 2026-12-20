//! Native Ring-3 WindowServer Compositor IPC (`winsrv`).
//!
//! Hosts up to 8 external Ring-3 GUI client windows created via `SYS_WMOS_WIN_OPEN (510)`,
//! `SYS_WMOS_WIN_PRESENT (511)`, `SYS_WMOS_WIN_POLL (512)`, and `SYS_WMOS_WIN_CLOSE (513)`.
//! Renders every client surface inside a native macOS Sequoia traffic-light frame with
//! real drag, focus, close, mouse-click, keyboard event delivery, and Ring-3 crash isolation
//! that atomically reclaims crashed-PID windows without disrupting healthy applications.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::arch::asm;
use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use crate::arch::{cpu, pit};
use crate::drivers::keyboard::KeyEvent;
use crate::gfx::color::{Color, DOT_RED, ThemePalette};
use crate::gfx::fb::Framebuffer;
use crate::gfx::font;
use crate::gfx::ui::{BORDER_W, TITLE_BAR_H, Window};
use crate::serial_println;

pub const MAX_CLIENT_WINDOWS: usize = 8;
pub const MIN_WIN_W: usize = 120;
pub const MIN_WIN_H: usize = 80;
pub const MAX_WIN_W: usize = 720;
pub const MAX_WIN_H: usize = 480;
const MAX_EVENTS_PER_WIN: usize = 32;
#[allow(dead_code)]
pub const MAX_CRASH_RECORDS: usize = 16;
const CRASH_BANNER_TTL_TICKS: u64 = 500;

pub const WIN_EVENT_MOUSE_DOWN: u32 = 1;
pub const WIN_EVENT_KEY_CHAR: u32 = 2;
pub const WIN_EVENT_CLOSE: u32 = 3;

#[derive(Clone, Debug, PartialEq, Eq)]
#[allow(dead_code)]
pub struct AppCrashRecord {
    pub pid: u32,
    pub app_title: String,
    pub exit_code: i64,
    pub windows_reclaimed: usize,
    pub crash_tick: u64,
}

#[derive(Clone, Copy)]
pub struct WinEvent {
    pub kind: u32,
    pub a: i32,
    pub b: i32,
}

#[derive(Clone)]
pub struct ClientWindowMeta {
    pub id: u32,
    pub owner_pid: u32,
    pub title: String,
    pub x: usize,
    pub y: usize,
    pub w: usize,
    pub h: usize,
    pub frames_presented: u32,
}

struct ClientWindow {
    id: u32,
    owner_pid: u32,
    title: String,
    x: usize,
    y: usize,
    w: usize,
    h: usize,
    pixels: Vec<u32>,
    focused: bool,
    frames_presented: u32,
    events: Vec<WinEvent>,
    ime_queue: Vec<String>,
}

struct DragState {
    win_id: u32,
    off_x: usize,
    off_y: usize,
}

struct CrashBanner {
    record: AppCrashRecord,
    shown_tick: u64,
    rect: (usize, usize, usize, usize),
}

struct WinSrvState {
    windows: Vec<ClientWindow>,
    drag: Option<DragState>,
    crash_log: Vec<AppCrashRecord>,
    active_banner: Option<CrashBanner>,
}

struct WinSrvLock {
    locked: AtomicBool,
    inner: UnsafeCell<Option<WinSrvState>>,
}

unsafe impl Sync for WinSrvLock {}

static WINSRV: WinSrvLock = WinSrvLock {
    locked: AtomicBool::new(false),
    inner: UnsafeCell::new(None),
};
static NEXT_WIN_ID: AtomicU32 = AtomicU32::new(1);
static DIRTY: AtomicBool = AtomicBool::new(false);

struct Guard<'a> {
    lock: &'a WinSrvLock,
    saved_if: bool,
}

impl<'a> Guard<'a> {
    fn acquire(lock: &'a WinSrvLock) -> Self {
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

    fn state_mut(&mut self) -> &mut WinSrvState {
        let slot = unsafe { &mut *self.lock.inner.get() };
        slot.get_or_insert_with(|| WinSrvState {
            windows: Vec::new(),
            drag: None,
            crash_log: Vec::new(),
            active_banner: None,
        })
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

pub fn take_dirty() -> bool {
    DIRTY.swap(false, Ordering::AcqRel)
}

pub fn has_windows() -> bool {
    let mut g = Guard::acquire(&WINSRV);
    !g.state_mut().windows.is_empty()
}

pub fn reset_id_counter_if_empty() {
    let mut g = Guard::acquire(&WINSRV);
    if g.state_mut().windows.is_empty() {
        NEXT_WIN_ID.store(1, Ordering::Release);
    }
}

pub fn open_window(owner_pid: u32, title: &str, w: usize, h: usize) -> Result<u32, &'static str> {
    let cw = w.clamp(MIN_WIN_W, MAX_WIN_W);
    let ch = h.clamp(MIN_WIN_H, MAX_WIN_H);
    let clean_title = if title.trim().is_empty() {
        String::from("WMOS Ring-3 App")
    } else {
        String::from(title.trim())
    };

    let mut g = Guard::acquire(&WINSRV);
    let st = g.state_mut();
    if st.windows.len() >= MAX_CLIENT_WINDOWS {
        return Err("Maximum Ring-3 GUI windows reached");
    }
    for win in &mut st.windows {
        win.focused = false;
    }

    let id = NEXT_WIN_ID.fetch_add(1, Ordering::AcqRel);
    let cascade = (st.windows.len() * 28) % 168;
    let x = 220 + cascade;
    let y = 104 + cascade;
    let pixels = alloc::vec![0x0016_1B28u32; cw * ch];

    st.windows.push(ClientWindow {
        id,
        owner_pid,
        title: clean_title.clone(),
        x,
        y,
        w: cw,
        h: ch,
        pixels,
        focused: true,
        frames_presented: 0,
        events: Vec::new(),
        ime_queue: Vec::new(),
    });
    drop(g);

    DIRTY.store(true, Ordering::Release);
    serial_println!(
        "[wmos] winsrv open id={} pid={} w={} h={} title={}",
        id,
        owner_pid,
        cw,
        ch,
        clean_title
    );
    Ok(id)
}

pub fn present_pixels(win_id: u32, pixels: &[u32]) -> Result<usize, &'static str> {
    let mut g = Guard::acquire(&WINSRV);
    let st = g.state_mut();
    let Some(win) = st.windows.iter_mut().find(|w| w.id == win_id) else {
        return Err("Invalid window ID");
    };
    let n = pixels.len().min(win.pixels.len());
    win.pixels[..n].copy_from_slice(&pixels[..n]);
    win.frames_presented = win.frames_presented.saturating_add(1);
    let fp = win.frames_presented;
    drop(g);

    DIRTY.store(true, Ordering::Release);
    if fp == 1 || fp % 30 == 0 {
        serial_println!(
            "[wmos] winsrv present id={} pixels={} frame={}",
            win_id,
            n,
            fp
        );
    }
    Ok(n)
}

pub fn poll_event(win_id: u32) -> Option<WinEvent> {
    let mut g = Guard::acquire(&WINSRV);
    let st = g.state_mut();
    let win = st.windows.iter_mut().find(|w| w.id == win_id)?;
    if win.events.is_empty() {
        None
    } else {
        Some(win.events.remove(0))
    }
}

/// Queues committed UTF-8 IME text (e.g. Chinese Pinyin) into the focused Ring-3 GUI window.
#[allow(dead_code)]
pub fn push_ime_text(text: &str) -> bool {
    if text.is_empty() {
        return false;
    }
    let mut g = Guard::acquire(&WINSRV);
    let st = g.state_mut();
    let Some(win) = st.windows.iter_mut().rev().find(|w| w.focused) else {
        return false;
    };
    if win.ime_queue.len() >= 16 {
        win.ime_queue.remove(0);
    }
    win.ime_queue.push(String::from(text));
    true
}

/// Pops the next queued UTF-8 IME string for `win_id` (`SYS_WMOS_WIN_IME`).
pub fn poll_ime_text(win_id: u32) -> Option<String> {
    let mut g = Guard::acquire(&WINSRV);
    let st = g.state_mut();
    let win = st.windows.iter_mut().find(|w| w.id == win_id)?;
    if win.ime_queue.is_empty() {
        None
    } else {
        Some(win.ime_queue.remove(0))
    }
}

pub fn close_window(win_id: u32) -> bool {
    let mut g = Guard::acquire(&WINSRV);
    let st = g.state_mut();
    let Some(pos) = st.windows.iter().position(|w| w.id == win_id) else {
        return false;
    };
    st.windows.remove(pos);
    if let Some(d) = &st.drag {
        if d.win_id == win_id {
            st.drag = None;
        }
    }
    if let Some(last) = st.windows.last_mut() {
        last.focused = true;
    }
    drop(g);

    DIRTY.store(true, Ordering::Release);
    serial_println!("[wmos] winsrv close id={}", win_id);
    true
}

pub fn close_all() -> usize {
    let mut g = Guard::acquire(&WINSRV);
    let st = g.state_mut();
    let cnt = st.windows.len();
    st.windows.clear();
    st.drag = None;
    drop(g);
    if cnt > 0 {
        DIRTY.store(true, Ordering::Release);
        serial_println!("[wmos] winsrv close_all count={}", cnt);
    }
    cnt
}

/// Releases keyboard focus from windows owned by an exited Ring-3 process while keeping
/// their last presented frame visible for inspection (`winsrv list` / `winsrv close`).
pub fn unfocus_by_pid(pid: u32) {
    let mut g = Guard::acquire(&WINSRV);
    let st = g.state_mut();
    let mut changed = false;
    for w in &mut st.windows {
        if w.owner_pid == pid && w.focused {
            w.focused = false;
            changed = true;
        }
    }
    drop(g);
    if changed {
        DIRTY.store(true, Ordering::Release);
    }
}

/// Releases keyboard focus from all Ring-3 WindowServer windows when a native desktop window is focused.
pub fn unfocus_all() {
    let mut g = Guard::acquire(&WINSRV);
    let st = g.state_mut();
    let mut changed = false;
    for w in &mut st.windows {
        if w.focused {
            w.focused = false;
            changed = true;
        }
    }
    drop(g);
    if changed {
        DIRTY.store(true, Ordering::Release);
    }
}

pub fn list_windows() -> Vec<ClientWindowMeta> {
    let mut g = Guard::acquire(&WINSRV);
    g.state_mut()
        .windows
        .iter()
        .map(|w| ClientWindowMeta {
            id: w.id,
            owner_pid: w.owner_pid,
            title: w.title.clone(),
            x: w.x,
            y: w.y,
            w: w.w,
            h: w.h,
            frames_presented: w.frames_presented,
        })
        .collect()
}

pub fn render_all(fb: &mut Framebuffer, pal: ThemePalette, macos_style: bool) {
    let mut g = Guard::acquire(&WINSRV);
    let st = g.state_mut();
    for win in &st.windows {
        let frame_w = win.w + BORDER_W * 2;
        let frame_h = win.h + TITLE_BAR_H + BORDER_W * 2;
        let frame = Window {
            x: win.x,
            y: win.y,
            w: frame_w,
            h: frame_h,
            title: "",
            active: win.focused,
        };
        frame.draw_themed(fb, pal, macos_style);

        // Draw dynamic client window title using anti-aliased TrueType vector font when loaded
        let max_title_w = frame_w.saturating_sub(84);
        let tw = font::text_width(&win.title).min(max_title_w);
        let tx = (win.x + frame_w.saturating_sub(tw) / 2).max(win.x + 74);
        let ty = win.y + (TITLE_BAR_H.saturating_sub(12)) / 2;
        let title_col = if win.focused {
            pal.text_primary
        } else {
            pal.text_muted
        };
        if crate::gfx::ttf::info().is_some() {
            crate::gfx::ttf::draw_str(fb, tx, ty, &win.title, 13, title_col, max_title_w);
        } else {
            fb.draw_str_clipped(tx, win.y + (TITLE_BAR_H.saturating_sub(8)) / 2, max_title_w, &win.title, title_col, None);
        }

        // Blit Ring-3 client pixel buffer (0x00RRGGBB) directly into the client rectangle
        let cx = win.x + BORDER_W;
        let cy = win.y + TITLE_BAR_H + BORDER_W;
        let fb_w = fb.width();
        let fb_h = fb.height();
        for row in 0..win.h {
            let py = cy + row;
            if py >= fb_h {
                break;
            }
            let row_off = row * win.w;
            for col in 0..win.w {
                let px = cx + col;
                if px >= fb_w {
                    break;
                }
                let rgb = win.pixels[row_off + col];
                fb.put_pixel(
                    px,
                    py,
                    Color::rgb(((rgb >> 16) & 0xFF) as u8, ((rgb >> 8) & 0xFF) as u8, (rgb & 0xFF) as u8),
                );
            }
        }
    }

    // Draw transient crash isolation recovery banner if a Ring-3 app recently crashed.
    let now_ticks = pit::ticks();
    let expired = st
        .active_banner
        .as_ref()
        .map_or(false, |b| now_ticks.saturating_sub(b.shown_tick) >= CRASH_BANNER_TTL_TICKS);
    if expired {
        st.active_banner = None;
    }
    if let Some(banner) = st.active_banner.as_mut() {
        let fb_w = fb.width();
        let fb_h = fb.height();
        if fb_w >= 260 && fb_h >= 120 {
            let bw = 360usize.min(fb_w.saturating_sub(32));
            let bh = 52usize;
            let bx = fb_w.saturating_sub(bw + 16);
            let by = 36usize;
            banner.rect = (bx, by, bw, bh);

            fb.fill_rect_alpha(bx, by, bw, bh, Color::rgb(28, 22, 26), 232);
            let border = Color::rgb(218, 74, 74);
            fb.fill_rect(bx, by, bw, 1, border);
            fb.fill_rect(bx, by + bh - 1, bw, 1, border);
            fb.fill_rect(bx, by, 1, bh, border);
            fb.fill_rect(bx + bw - 1, by, 1, bh, border);
            fb.fill_rect(bx + 12, by + 13, 8, 8, DOT_RED);

            let header = "App Crashed & Isolated";
            let detail = format!(
                "{} (PID {} code {}) - reclaimed {}",
                banner.record.app_title,
                banner.record.pid,
                banner.record.exit_code,
                banner.record.windows_reclaimed
            );
            let max_text_w = bw.saturating_sub(36);
            let hdr_col = Color::rgb(255, 132, 132);
            let det_col = Color::rgb(242, 242, 246);
            if crate::gfx::ttf::info().is_some() {
                crate::gfx::ttf::draw_str(fb, bx + 26, by + 9, header, 12, hdr_col, max_text_w);
                crate::gfx::ttf::draw_str(fb, bx + 26, by + 29, &detail, 11, det_col, max_text_w);
            } else {
                fb.draw_str_clipped(bx + 26, by + 11, max_text_w, header, hdr_col, None);
                fb.draw_str_clipped(bx + 26, by + 31, max_text_w, &detail, det_col, None);
            }
        }
    }
}

pub fn handle_mouse_down(mx: usize, my: usize) -> bool {
    let mut g = Guard::acquire(&WINSRV);
    let st = g.state_mut();

    // Clicking an active crash-isolation banner dismisses it without disturbing healthy apps.
    if let Some(banner) = st.active_banner.as_ref() {
        let (bx, by, bw, bh) = banner.rect;
        if bw > 0 && bh > 0 && mx >= bx && mx < bx + bw && my >= by && my < by + bh {
            st.active_banner = None;
            drop(g);
            DIRTY.store(true, Ordering::Release);
            return true;
        }
    }

    let mut hit_idx: Option<usize> = None;
    for (idx, win) in st.windows.iter().enumerate().rev() {
        let frame_w = win.w + BORDER_W * 2;
        let frame_h = win.h + TITLE_BAR_H + BORDER_W * 2;
        if mx >= win.x && mx < win.x + frame_w && my >= win.y && my < win.y + frame_h {
            hit_idx = Some(idx);
            break;
        }
    }
    let Some(idx) = hit_idx else {
        for w in &mut st.windows {
            w.focused = false;
        }
        return false;
    };

    // Bring hit window to front
    let last_idx = st.windows.len() - 1;
    if idx != last_idx {
        let moved = st.windows.remove(idx);
        st.windows.push(moved);
    }
    for w in &mut st.windows {
        w.focused = false;
    }
    let win = st.windows.last_mut().unwrap();
    win.focused = true;

    let close_x = win.x + 14;
    let close_y = win.y + TITLE_BAR_H / 2;
    if my >= win.y && my < win.y + TITLE_BAR_H {
        if mx + 8 >= close_x && mx <= close_x + 8 && my + 8 >= close_y && my <= close_y + 8 {
            let id = win.id;
            st.windows.pop();
            if let Some(prev) = st.windows.last_mut() {
                prev.focused = true;
            }
            drop(g);
            DIRTY.store(true, Ordering::Release);
            serial_println!("[wmos] winsrv close id={}", id);
            return true;
        }
        st.drag = Some(DragState {
            win_id: win.id,
            off_x: mx.saturating_sub(win.x),
            off_y: my.saturating_sub(win.y),
        });
        DIRTY.store(true, Ordering::Release);
        return true;
    }

    let rx = mx.saturating_sub(win.x + BORDER_W) as i32;
    let ry = my.saturating_sub(win.y + TITLE_BAR_H + BORDER_W) as i32;
    if win.events.len() < MAX_EVENTS_PER_WIN {
        win.events.push(WinEvent {
            kind: WIN_EVENT_MOUSE_DOWN,
            a: rx,
            b: ry,
        });
    }
    DIRTY.store(true, Ordering::Release);
    true
}

pub fn handle_mouse_move(mx: usize, my: usize, fb_w: usize, fb_h: usize) -> bool {
    let mut g = Guard::acquire(&WINSRV);
    let st = g.state_mut();
    let Some(drag) = st.drag.as_ref() else {
        return false;
    };
    let wid = drag.win_id;
    let ox = drag.off_x;
    let oy = drag.off_y;
    if let Some(win) = st.windows.iter_mut().find(|w| w.id == wid) {
        let max_x = fb_w.saturating_sub(win.w + 4);
        let max_y = fb_h.saturating_sub(TITLE_BAR_H + 40);
        win.x = mx.saturating_sub(ox).min(max_x);
        win.y = my.saturating_sub(oy).clamp(28, max_y.max(28));
        DIRTY.store(true, Ordering::Release);
        return true;
    }
    false
}

pub fn handle_mouse_up() {
    let mut g = Guard::acquire(&WINSRV);
    g.state_mut().drag = None;
}

pub fn handle_key(ev: KeyEvent) -> bool {
    let mut g = Guard::acquire(&WINSRV);
    let st = g.state_mut();
    let Some(win) = st.windows.iter_mut().rev().find(|w| w.focused) else {
        return false;
    };
    let ch = match ev {
        KeyEvent::Char(b) => b as i32,
        KeyEvent::Enter => 10,
        KeyEvent::Escape => 27,
        KeyEvent::Backspace => 8,
        _ => return false,
    };
    if ch == 27 {
        if win.events.len() < MAX_EVENTS_PER_WIN {
            win.events.push(WinEvent {
                kind: WIN_EVENT_CLOSE,
                a: 0,
                b: 0,
            });
        }
    } else if win.events.len() < MAX_EVENTS_PER_WIN {
        win.events.push(WinEvent {
            kind: WIN_EVENT_KEY_CHAR,
            a: ch,
            b: 0,
        });
    }
    true
}

/// Atomically reclaims every Ring-3 client window owned by crashed `pid`, preserves all healthy
/// applications' windows & focus intact, cancels any drag referencing a reclaimed window, appends
/// an `AppCrashRecord` to the 16-entry bounded crash ring, and arms a transient recovery banner.
#[allow(dead_code)]
pub fn on_process_crash(pid: u32, exit_code: i64) -> usize {
    let crash_tick = pit::ticks();
    let reclaimed: usize;
    {
        let mut g = Guard::acquire(&WINSRV);
        let st = g.state_mut();

        let mut app_title: Option<String> = None;
        let mut removed_ids: Vec<u32> = Vec::new();
        let mut removed_had_focus = false;

        for win in &st.windows {
            if win.owner_pid == pid {
                if app_title.is_none() {
                    app_title = Some(win.title.clone());
                }
                if win.focused {
                    removed_had_focus = true;
                }
                removed_ids.push(win.id);
            }
        }

        reclaimed = removed_ids.len();
        if reclaimed > 0 {
            st.windows.retain(|w| w.owner_pid != pid);
            if let Some(d) = &st.drag {
                if removed_ids.contains(&d.win_id) {
                    st.drag = None;
                }
            }
            if removed_had_focus && !st.windows.iter().any(|w| w.focused) {
                if let Some(last) = st.windows.last_mut() {
                    last.focused = true;
                }
            }
        }

        let title = app_title.unwrap_or_else(|| format!("pid:{}", pid));
        let rec = AppCrashRecord {
            pid,
            app_title: title,
            exit_code,
            windows_reclaimed: reclaimed,
            crash_tick,
        };
        while st.crash_log.len() >= MAX_CRASH_RECORDS {
            st.crash_log.remove(0);
        }
        st.crash_log.push(rec.clone());
        st.active_banner = Some(CrashBanner {
            record: rec,
            shown_tick: crash_tick,
            rect: (0, 0, 0, 0),
        });
    }

    DIRTY.store(true, Ordering::Release);
    serial_println!(
        "[wmos] winsrv recover pid={} code={} reclaimed={}",
        pid,
        exit_code,
        reclaimed
    );
    reclaimed
}

/// Returns a cloned snapshot of up to the last 16 recorded Ring-3 app crash isolation events.
#[allow(dead_code)]
pub fn crash_history() -> Vec<AppCrashRecord> {
    let mut g = Guard::acquire(&WINSRV);
    g.state_mut().crash_log.clone()
}

/// Clears all recorded Ring-3 crash history entries and dismisses any active recovery banner.
#[allow(dead_code)]
pub fn clear_crash_history() {
    let had_banner = {
        let mut g = Guard::acquire(&WINSRV);
        let st = g.state_mut();
        st.crash_log.clear();
        st.active_banner.take().is_some()
    };
    if had_banner {
        DIRTY.store(true, Ordering::Release);
    }
}

/// Dismisses the transient desktop crash-isolation banner without clearing crash history.
#[allow(dead_code)]
pub fn dismiss_crash_banner() -> bool {
    let had_banner = {
        let mut g = Guard::acquire(&WINSRV);
        g.state_mut().active_banner.take().is_some()
    };
    if had_banner {
        DIRTY.store(true, Ordering::Release);
    }
    had_banner
}

/// Formats a human-readable recovery report of the bounded Ring-3 crash history.
#[allow(dead_code)]
pub fn format_crash_report() -> String {
    let hist = crash_history();
    if hist.is_empty() {
        return String::from("No Ring-3 application crashes recorded.");
    }
    let mut out = format!("Ring-3 App Crash Recovery Log ({} events):\n", hist.len());
    for rec in &hist {
        out.push_str(&format!(
            "  pid={} app={} exit_code={} reclaimed={} tick={}\n",
            rec.pid, rec.app_title, rec.exit_code, rec.windows_reclaimed, rec.crash_tick
        ));
    }
    out
}

/// Self-test verifying Ring-3 crash isolation: opens a healthy window (PID 9001) and a crashing
/// window (PID 9002), triggers `on_process_crash(9002, -11)` (SIGSEGV), verifies PID 9002's
/// window & active drag are reclaimed while PID 9001 stays intact and responsive, verifies the
/// crash record is logged, and cleanly removes test windows & test crash records.
#[allow(dead_code)]
pub fn crash_recovery_selftest() -> bool {
    const HEALTHY_PID: u32 = 9001;
    const CRASH_PID: u32 = 9002;
    const SIGSEGV_CODE: i64 = -11;

    let Ok(healthy_id) = open_window(HEALTHY_PID, "HealthyApp", 200, 120) else {
        serial_println!("[wmos] winsrv crash_recovery_selftest FAILED (open healthy)");
        return false;
    };
    let sample_pixels = [0x0011_2233u32; 16];
    let present_init_ok = present_pixels(healthy_id, &sample_pixels).is_ok();

    let crash_id = match open_window(CRASH_PID, "FaultyApp", 180, 100) {
        Ok(id) => id,
        Err(_) => {
            close_window(healthy_id);
            serial_println!("[wmos] winsrv crash_recovery_selftest FAILED (open crash)");
            return false;
        }
    };

    let ok = (|| -> bool {
        if !present_init_ok {
            return false;
        }

        // Start an active titlebar drag on the crashing window to verify drag cleanup on crash.
        let crash_pos = list_windows()
            .into_iter()
            .find(|w| w.id == crash_id)
            .map(|w| (w.x, w.y));
        let Some((cx, cy)) = crash_pos else {
            return false;
        };
        if !handle_mouse_down(cx + 48, cy + 6) {
            return false;
        }

        // Simulate SIGSEGV crash of PID 9002.
        let reclaimed = on_process_crash(CRASH_PID, SIGSEGV_CODE);
        if reclaimed != 1 {
            return false;
        }

        // Verify crashing PID's window is gone and healthy PID's window stays intact.
        let remaining = list_windows();
        if remaining.iter().any(|w| w.owner_pid == CRASH_PID || w.id == crash_id) {
            return false;
        }
        let Some(healthy_meta) = remaining.iter().find(|w| w.id == healthy_id) else {
            return false;
        };
        if healthy_meta.owner_pid != HEALTHY_PID
            || healthy_meta.title != "HealthyApp"
            || healthy_meta.frames_presented != 1
        {
            return false;
        }

        // Active drag on dead window must have been cleared.
        if handle_mouse_move(cx + 96, cy + 40, 1280, 720) {
            return false;
        }

        // Dead window must reject new frames; healthy window must accept frames & key events.
        if present_pixels(crash_id, &sample_pixels).is_ok() {
            return false;
        }
        if present_pixels(healthy_id, &sample_pixels).is_err() {
            return false;
        }
        if !handle_key(KeyEvent::Char(b'K')) {
            return false;
        }
        match poll_event(healthy_id) {
            Some(ev) if ev.kind == WIN_EVENT_KEY_CHAR && ev.a == b'K' as i32 => {}
            _ => return false,
        }

        // Verify crash record is logged accurately in crash history.
        let hist = crash_history();
        hist.iter().any(|r| {
            r.pid == CRASH_PID
                && r.app_title == "FaultyApp"
                && r.exit_code == SIGSEGV_CODE
                && r.windows_reclaimed == 1
        })
    })();

    // Clean up test healthy window and test crash record unconditionally.
    close_window(healthy_id);
    {
        let mut g = Guard::acquire(&WINSRV);
        let st = g.state_mut();
        st.crash_log.retain(|r| r.pid != CRASH_PID);
        if st
            .active_banner
            .as_ref()
            .map_or(false, |b| b.record.pid == CRASH_PID)
        {
            st.active_banner = None;
        }
    }
    DIRTY.store(true, Ordering::Release);

    let cleanup_ok = !list_windows()
        .iter()
        .any(|w| w.owner_pid == HEALTHY_PID || w.owner_pid == CRASH_PID)
        && !crash_history().iter().any(|r| r.pid == CRASH_PID);

    let passed = ok && cleanup_ok;
    if passed {
        serial_println!("[wmos] winsrv crash_recovery_selftest ok");
    } else {
        serial_println!("[wmos] winsrv crash_recovery_selftest FAILED");
    }
    passed
}
