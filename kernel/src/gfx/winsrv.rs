//! Native Ring-3 WindowServer Compositor IPC (`winsrv`).
//!
//! Hosts up to 8 external Ring-3 GUI client windows created via `SYS_WMOS_WIN_OPEN (510)`,
//! `SYS_WMOS_WIN_PRESENT (511)`, `SYS_WMOS_WIN_POLL (512)`, and `SYS_WMOS_WIN_CLOSE (513)`.
//! Renders every client surface inside a native macOS Sequoia traffic-light frame with
//! real drag, focus, close, mouse-click, and keyboard event delivery.

use alloc::string::String;
use alloc::vec::Vec;
use core::arch::asm;
use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use crate::arch::cpu;
use crate::drivers::keyboard::KeyEvent;
use crate::gfx::color::{Color, ThemePalette};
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

pub const WIN_EVENT_MOUSE_DOWN: u32 = 1;
pub const WIN_EVENT_KEY_CHAR: u32 = 2;
pub const WIN_EVENT_CLOSE: u32 = 3;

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

struct WinSrvState {
    windows: Vec<ClientWindow>,
    drag: Option<DragState>,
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
}

pub fn handle_mouse_down(mx: usize, my: usize) -> bool {
    let mut g = Guard::acquire(&WINSRV);
    let st = g.state_mut();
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
