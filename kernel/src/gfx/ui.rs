use core::fmt;

use crate::gfx::color::{self, Color, Theme, ThemePalette};
use crate::gfx::fb::Framebuffer;

pub const TITLE_BAR_H: usize = 26;
pub const BORDER_W: usize = 1;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum WindowButton {
    Close,
    Minimize,
    Zoom,
}

/// Fixed-capacity stack string buffer for `no_std` formatting without heap allocation.
pub struct StackBuf<const N: usize> {
    buf: [u8; N],
    len: usize,
}

impl<const N: usize> StackBuf<N> {
    pub const fn new() -> Self {
        Self {
            buf: [0u8; N],
            len: 0,
        }
    }

    pub fn clear(&mut self) {
        self.len = 0;
    }

    pub fn as_str(&self) -> &str {
        core::str::from_utf8(&self.buf[..self.len]).unwrap_or("")
    }
}

impl<const N: usize> fmt::Write for StackBuf<N> {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        let avail = N.saturating_sub(self.len);
        if avail == 0 {
            return Ok(());
        }
        let bytes = s.as_bytes();
        let mut copy_len = bytes.len().min(avail);
        while copy_len > 0 && !s.is_char_boundary(copy_len) {
            copy_len -= 1;
        }
        self.buf[self.len..self.len + copy_len].copy_from_slice(&bytes[..copy_len]);
        self.len += copy_len;
        Ok(())
    }
}

#[derive(Clone, Copy)]
pub struct Window {
    pub x: usize,
    pub y: usize,
    pub w: usize,
    pub h: usize,
    pub title: &'static str,
    pub active: bool,
}

impl Window {
    #[allow(dead_code)]
    pub fn draw(&self, fb: &mut Framebuffer) {
        self.draw_themed(fb, Theme::Dark.palette(), false);
    }

    pub fn draw_themed(&self, fb: &mut Framebuffer, pal: ThemePalette, macos_style: bool) {
        if self.w < 24 || self.h < TITLE_BAR_H + 8 {
            return;
        }

        let border_col = if self.active {
            pal.win_border_active
        } else {
            pal.win_border
        };
        let title_bg = if self.active {
            pal.title_active
        } else {
            pal.title_inactive
        };
        let inner_w = self.w.saturating_sub(BORDER_W * 2);

        if macos_style {
            fb.fill_rounded_rect(
                self.x.saturating_add(5),
                self.y.saturating_add(5),
                self.w,
                self.h,
                7,
                pal.shadow,
            );
            fb.fill_rounded_rect(self.x, self.y, self.w, self.h, 7, pal.win_bg);
            fb.fill_rect(
                self.x + 4,
                self.y + BORDER_W,
                self.w.saturating_sub(8),
                TITLE_BAR_H - BORDER_W,
                title_bg,
            );
            fb.draw_hline(
                self.x + BORDER_W,
                self.y + TITLE_BAR_H,
                inner_w,
                pal.win_border,
            );
            fb.draw_rounded_rect_outline(self.x, self.y, self.w, self.h, 7, border_col);
        } else {
            fb.fill_rect(
                self.x.saturating_add(4),
                self.y.saturating_add(4),
                self.w,
                self.h,
                pal.shadow,
            );
            fb.fill_rect(self.x, self.y, self.w, self.h, pal.win_bg);
            fb.fill_rect(
                self.x + BORDER_W,
                self.y + BORDER_W,
                inner_w,
                TITLE_BAR_H - BORDER_W,
                title_bg,
            );
            fb.draw_hline(
                self.x + BORDER_W,
                self.y + TITLE_BAR_H,
                inner_w,
                border_col,
            );
            fb.draw_rect_outline(self.x, self.y, self.w, self.h, BORDER_W, border_col);
        }

        // Three window control dots: Red (Close), Yellow (Minimize), Green (Zoom)
        let dot_y = self.y + (TITLE_BAR_H.saturating_sub(8)) / 2;
        if macos_style && !self.active {
            draw_dot(fb, self.x + 10, dot_y, pal.text_muted);
            draw_dot(fb, self.x + 22, dot_y, pal.text_muted);
            draw_dot(fb, self.x + 34, dot_y, pal.text_muted);
        } else {
            draw_dot(fb, self.x + 10, dot_y, color::DOT_RED);
            draw_dot(fb, self.x + 22, dot_y, color::DOT_YELLOW);
            draw_dot(fb, self.x + 34, dot_y, color::DOT_GREEN);
        }

        // Title text: centered in macOS style, left-aligned in Classic style
        let title_y = self.y + (TITLE_BAR_H.saturating_sub(8)) / 2;
        let max_chars = self.w.saturating_sub(64) / 8;
        let shown_chars = self.title.chars().count().min(max_chars);
        let title_x = if macos_style {
            let centered = self.x + self.w.saturating_sub(shown_chars * 8) / 2;
            centered.max(self.x + 50)
        } else {
            self.x + 50
        };
        let title_fg = if self.active {
            pal.text_primary
        } else {
            pal.text_muted
        };
        for (idx, ch) in self.title.chars().take(max_chars).enumerate() {
            fb.draw_char(title_x + idx * 8, title_y, ch, title_fg, None);
        }

        if self.active && self.w >= 48 && self.h >= TITLE_BAR_H + 24 {
            let rx = self.x + self.w;
            let ry = self.y + self.h;
            fb.fill_rect(rx - 5, ry - 5, 2, 2, pal.text_muted);
            fb.fill_rect(rx - 9, ry - 5, 2, 2, pal.text_muted);
            fb.fill_rect(rx - 5, ry - 9, 2, 2, pal.text_muted);
        }
    }

    pub fn client_origin(&self) -> (usize, usize) {
        (self.x + BORDER_W, self.y + TITLE_BAR_H + 1)
    }

    pub fn hit_test(&self, px: usize, py: usize) -> bool {
        px >= self.x
            && px < self.x.saturating_add(self.w)
            && py >= self.y
            && py < self.y.saturating_add(self.h)
    }

    pub fn title_bar_hit_test(&self, px: usize, py: usize) -> bool {
        px >= self.x
            && px < self.x.saturating_add(self.w)
            && py >= self.y
            && py < self.y.saturating_add(TITLE_BAR_H)
    }

    pub fn resize_handle_hit_test(&self, px: usize, py: usize) -> bool {
        if self.w < 32 || self.h < TITLE_BAR_H + 20 {
            return false;
        }
        px >= self.x + self.w.saturating_sub(14)
            && px < self.x.saturating_add(self.w)
            && py >= self.y + self.h.saturating_sub(14)
            && py < self.y.saturating_add(self.h)
    }

    pub fn button_hit_test(&self, px: usize, py: usize) -> Option<WindowButton> {
        let dot_y = self.y + (TITLE_BAR_H.saturating_sub(8)) / 2;
        if py < dot_y.saturating_sub(1) || py >= dot_y + 9 {
            return None;
        }
        if px >= self.x + 9 && px < self.x + 19 {
            Some(WindowButton::Close)
        } else if px >= self.x + 21 && px < self.x + 31 {
            Some(WindowButton::Minimize)
        } else if px >= self.x + 33 && px < self.x + 43 {
            Some(WindowButton::Zoom)
        } else {
            None
        }
    }
}

fn draw_dot(fb: &mut Framebuffer, x: usize, y: usize, col: Color) {
    fb.fill_rect(x + 1, y, 6, 8, col);
    fb.fill_rect(x, y + 1, 8, 6, col);
}

pub fn draw_progress_bar(
    fb: &mut Framebuffer,
    x: usize,
    y: usize,
    w: usize,
    h: usize,
    numerator: u64,
    denominator: u64,
    fill_color: Color,
    bg_color: Color,
    border_color: Color,
) {
    if w < 4 || h < 4 {
        return;
    }
    fb.fill_rect(x, y, w, h, bg_color);
    fb.draw_rect_outline(x, y, w, h, 1, border_color);

    let inner_w = w.saturating_sub(2);
    let inner_h = h.saturating_sub(2);
    let fill_w = if denominator == 0 {
        0
    } else {
        let clamped = numerator.min(denominator);
        ((clamped as u128 * inner_w as u128) / (denominator as u128)) as usize
    };
    if fill_w > 0 && inner_h > 0 {
        fb.fill_rect(x + 1, y + 1, fill_w, inner_h, fill_color);
    }
}

pub const CURSOR_W: usize = 12;
pub const CURSOR_H: usize = 16;

// 0 = transparent, 1 = dark outline, 2 = bright pointer fill
const CURSOR_BITMAP: [[u8; CURSOR_W]; CURSOR_H] = [
    [1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
    [1, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
    [1, 2, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0],
    [1, 2, 2, 1, 0, 0, 0, 0, 0, 0, 0, 0],
    [1, 2, 2, 2, 1, 0, 0, 0, 0, 0, 0, 0],
    [1, 2, 2, 2, 2, 1, 0, 0, 0, 0, 0, 0],
    [1, 2, 2, 2, 2, 2, 1, 0, 0, 0, 0, 0],
    [1, 2, 2, 2, 2, 2, 2, 1, 0, 0, 0, 0],
    [1, 2, 2, 2, 2, 2, 2, 2, 1, 0, 0, 0],
    [1, 2, 2, 2, 2, 2, 2, 2, 2, 1, 0, 0],
    [1, 2, 2, 2, 2, 2, 1, 1, 1, 1, 1, 0],
    [1, 2, 2, 1, 2, 2, 1, 0, 0, 0, 0, 0],
    [1, 2, 1, 0, 1, 2, 2, 1, 0, 0, 0, 0],
    [1, 1, 0, 0, 1, 2, 2, 1, 0, 0, 0, 0],
    [0, 0, 0, 0, 0, 1, 2, 1, 0, 0, 0, 0],
    [0, 0, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0],
];

pub struct CursorLayer {
    saved_bg: [u32; CURSOR_W * CURSOR_H],
    saved_x: usize,
    saved_y: usize,
    has_saved: bool,
}

impl CursorLayer {
    pub const fn new() -> Self {
        Self {
            saved_bg: [0u32; CURSOR_W * CURSOR_H],
            saved_x: 0,
            saved_y: 0,
            has_saved: false,
        }
    }

    pub fn position(&self) -> (usize, usize) {
        (self.saved_x, self.saved_y)
    }

    pub fn save_and_draw(&mut self, fb: &mut Framebuffer, x: usize, y: usize) {
        self.saved_x = x;
        self.saved_y = y;
        self.has_saved = true;

        for (row, pattern) in CURSOR_BITMAP.iter().enumerate() {
            let py = y.saturating_add(row);
            for (col, &pixel) in pattern.iter().enumerate() {
                if pixel != 0 {
                    let px = x.saturating_add(col);
                    self.saved_bg[row * CURSOR_W + col] = fb.get_pixel_raw(px, py);
                    let col_val = if pixel == 1 {
                        color::CURSOR_OUTLINE
                    } else {
                        color::CURSOR_FILL
                    };
                    fb.put_pixel(px, py, col_val);
                }
            }
        }
    }

    pub fn restore(&mut self, fb: &mut Framebuffer) {
        if !self.has_saved {
            return;
        }
        for row in 0..CURSOR_H {
            let py = self.saved_y.saturating_add(row);
            for col in 0..CURSOR_W {
                if CURSOR_BITMAP[row][col] != 0 {
                    let px = self.saved_x.saturating_add(col);
                    let raw = self.saved_bg[row * CURSOR_W + col];
                    fb.put_pixel_raw(px, py, raw);
                }
            }
        }
        self.has_saved = false;
    }
}
