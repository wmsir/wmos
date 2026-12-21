use core::fmt;

use crate::gfx::color::{self, Color, Theme, ThemePalette};
use crate::gfx::fb::Framebuffer;

pub const TITLE_BAR_H: usize = 28;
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
            let is_light = pal.win_bg.r > 180;
            fb.draw_soft_shadow(
                self.x,
                self.y,
                self.w,
                self.h,
                12,
                if self.active { 18 } else { 10 },
                if self.active { 8 } else { 4 },
                if self.active { 148 } else { 84 },
            );
            fb.fill_rounded_rect(self.x, self.y, self.w, self.h, 12, pal.win_bg);
            let title_top = if is_light {
                title_bg.lighten(14)
            } else {
                title_bg.lighten(16)
            };
            let title_bot = title_bg.darken(6);
            fb.fill_top_rounded_gradient_v(
                self.x + BORDER_W,
                self.y + BORDER_W,
                inner_w,
                TITLE_BAR_H.saturating_sub(BORDER_W),
                11,
                title_top,
                title_bot,
            );
            // Crisp 1px top inner glass specular highlight
            if self.w > 26 {
                fb.fill_rect_alpha(
                    self.x + 12,
                    self.y + BORDER_W,
                    self.w - 24,
                    1,
                    color::WHITE,
                    if self.active { 38 } else { 18 },
                );
            }
            fb.fill_rect_alpha(
                self.x + BORDER_W,
                self.y + TITLE_BAR_H,
                inner_w,
                1,
                if is_light { pal.win_border } else { Color::rgb(0, 0, 0) },
                if is_light { 160 } else { 96 },
            );
            let frame_col = if is_light {
                border_col
            } else if self.active {
                color::WHITE
            } else {
                color::WHITE
            };
            let frame_alpha = if is_light {
                180
            } else if self.active {
                42
            } else {
                34
            };
            fb.draw_rounded_rect_outline_alpha(
                self.x,
                self.y,
                self.w,
                self.h,
                12,
                frame_col,
                frame_alpha,
            );
        } else {
            fb.draw_soft_shadow(self.x, self.y, self.w, self.h, 2, 6, 3, 72);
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

        // Three smooth anti-aliased macOS traffic lights: Red (Close), Yellow (Minimize), Green (Zoom)
        let dot_cy2 = (self.y * 2 + TITLE_BAR_H) as isize;
        let muted_dot = pal.win_border.blend(pal.text_muted, 90);
        if macos_style && !self.active {
            draw_traffic_light(fb, (self.x + 16) as isize * 2, dot_cy2, muted_dot, false);
            draw_traffic_light(fb, (self.x + 36) as isize * 2, dot_cy2, muted_dot, false);
            draw_traffic_light(fb, (self.x + 56) as isize * 2, dot_cy2, muted_dot, false);
        } else {
            draw_traffic_light(fb, (self.x + 16) as isize * 2, dot_cy2, color::DOT_RED, true);
            draw_traffic_light(fb, (self.x + 36) as isize * 2, dot_cy2, color::DOT_YELLOW, true);
            draw_traffic_light(fb, (self.x + 56) as isize * 2, dot_cy2, color::DOT_GREEN, true);
        }

        // Title text: centered TrueType 13px in macOS style, left-aligned in Classic style
        let max_title_w = self.w.saturating_sub(84);
        let title_fg = if self.active {
            pal.text_primary
        } else {
            pal.text_muted
        };
        if macos_style {
            let tw = crate::gfx::ttf::text_width_px(self.title, 13).min(max_title_w);
            let title_x = (self.x + self.w.saturating_sub(tw) / 2).max(self.x + 74);
            let title_y = if crate::gfx::ttf::info().is_some() || crate::gfx::ttf::has_cjk_ttf() {
                self.y + (TITLE_BAR_H.saturating_sub(14)) / 2
            } else {
                self.y + (TITLE_BAR_H.saturating_sub(8)) / 2
            };
            crate::gfx::ttf::draw_str(fb, title_x, title_y, self.title, 13, title_fg, max_title_w);
        } else {
            let title_y = self.y + (TITLE_BAR_H.saturating_sub(8)) / 2;
            fb.draw_str_clipped(self.x + 74, title_y, max_title_w, self.title, title_fg, None);
        }

        if self.active && self.w >= 48 && self.h >= TITLE_BAR_H + 24 {
            let rx = self.x + self.w;
            let ry = self.y + self.h;
            fb.fill_rect_alpha(rx - 6, ry - 6, 2, 2, pal.text_muted, 140);
            fb.fill_rect_alpha(rx - 10, ry - 6, 2, 2, pal.text_muted, 140);
            fb.fill_rect_alpha(rx - 6, ry - 10, 2, 2, pal.text_muted, 140);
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
        let dot_cy = self.y + TITLE_BAR_H / 2;
        if py.abs_diff(dot_cy) > 8 {
            return None;
        }
        if px.abs_diff(self.x + 16) <= 8 {
            Some(WindowButton::Close)
        } else if px.abs_diff(self.x + 36) <= 8 {
            Some(WindowButton::Minimize)
        } else if px.abs_diff(self.x + 56) <= 8 {
            Some(WindowButton::Zoom)
        } else {
            None
        }
    }
}

fn draw_traffic_light(fb: &mut Framebuffer, cx2: isize, cy2: isize, col: Color, glossy: bool) {
    // Subtle dark outer rim + smooth radial-shaded 4x4 AA disc + delicate specular highlight
    fb.draw_circle_aa(cx2, cy2, 12, col.darken(72));
    fb.draw_circle_radial_aa(cx2, cy2, 10, col.lighten(34), col.darken(16), 255);
    if glossy {
        let hx = (cx2 / 2 - 2).max(0) as usize;
        let hy = (cy2 / 2 - 2).max(0) as usize;
        fb.blend_pixel(hx, hy, color::WHITE, 128);
        fb.blend_pixel(hx + 1, hy, color::WHITE, 78);
        fb.blend_pixel(hx, hy + 1, color::WHITE, 52);
    }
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
    let rad = (h / 2).min(5);
    fb.fill_rounded_rect(x, y, w, h, rad, bg_color);
    fb.draw_rounded_rect_outline_alpha(x, y, w, h, rad, border_color, 180);

    let inner_w = w.saturating_sub(2);
    let inner_h = h.saturating_sub(2);
    let fill_w = if denominator == 0 {
        0
    } else {
        let clamped = numerator.min(denominator);
        ((clamped as u128 * inner_w as u128) / (denominator as u128)) as usize
    };
    if fill_w > 0 && inner_h > 0 {
        let ir = (inner_h / 2).min(4);
        fb.fill_rounded_gradient_v(
            x + 1,
            y + 1,
            fill_w,
            inner_h,
            ir,
            fill_color.lighten(26),
            fill_color,
        );
    }
}

pub const CURSOR_W: usize = 16;
pub const CURSOR_H: usize = 22;

// High-DPI macOS-style pointer arrow:
// 0 = transparent, 1 = soft shadow, 2 = white edge, 3 = anti-aliased gray-white border, 4 = obsidian black core
const CURSOR_BITMAP: [[u8; CURSOR_W]; CURSOR_H] = [
    [2, 3, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
    [2, 2, 3, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
    [2, 4, 2, 3, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
    [2, 4, 4, 2, 3, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
    [2, 4, 4, 4, 2, 3, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0],
    [2, 4, 4, 4, 4, 2, 3, 1, 0, 0, 0, 0, 0, 0, 0, 0],
    [2, 4, 4, 4, 4, 4, 2, 3, 1, 0, 0, 0, 0, 0, 0, 0],
    [2, 4, 4, 4, 4, 4, 4, 2, 3, 1, 0, 0, 0, 0, 0, 0],
    [2, 4, 4, 4, 4, 4, 4, 4, 2, 3, 1, 0, 0, 0, 0, 0],
    [2, 4, 4, 4, 4, 4, 4, 4, 4, 2, 3, 1, 0, 0, 0, 0],
    [2, 4, 4, 4, 4, 4, 4, 4, 4, 4, 2, 3, 1, 0, 0, 0],
    [2, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 2, 3, 1, 0, 0],
    [2, 4, 4, 4, 4, 4, 4, 4, 2, 2, 2, 2, 2, 3, 1, 0],
    [2, 4, 4, 4, 4, 2, 4, 4, 2, 1, 1, 1, 1, 1, 0, 0],
    [2, 4, 4, 4, 2, 3, 4, 4, 4, 2, 1, 0, 0, 0, 0, 0],
    [2, 4, 4, 2, 3, 1, 2, 4, 4, 2, 1, 0, 0, 0, 0, 0],
    [2, 4, 2, 3, 1, 0, 2, 4, 4, 4, 2, 1, 0, 0, 0, 0],
    [2, 2, 3, 1, 0, 0, 3, 2, 4, 4, 2, 1, 0, 0, 0, 0],
    [3, 1, 1, 0, 0, 0, 0, 2, 4, 4, 2, 1, 0, 0, 0, 0],
    [0, 0, 0, 0, 0, 0, 0, 3, 2, 2, 3, 1, 0, 0, 0, 0],
    [0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 0, 0, 0, 0, 0],
    [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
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

        let black = Color::rgb(0, 0, 0);
        for (row, pattern) in CURSOR_BITMAP.iter().enumerate() {
            let py = y.saturating_add(row);
            for (col, &pixel) in pattern.iter().enumerate() {
                if pixel != 0 {
                    let px = x.saturating_add(col);
                    self.saved_bg[row * CURSOR_W + col] = fb.get_pixel_raw(px, py);
                    match pixel {
                        1 => fb.blend_pixel(px, py, black, 76),
                        2 => fb.put_pixel(px, py, color::CURSOR_OUTLINE),
                        3 => fb.blend_pixel(px, py, color::CURSOR_OUTLINE, 168),
                        _ => fb.put_pixel(px, py, color::CURSOR_FILL),
                    }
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
