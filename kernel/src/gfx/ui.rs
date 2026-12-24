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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResizeEdge {
    Left,
    Right,
    Top,
    Bottom,
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CursorStyle {
    Arrow,
    Hand,
    IBeam,
    ResizeH,
    ResizeV,
    ResizeDiagNwSe,
    ResizeDiagNeSw,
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
        self.draw_themed_ex(fb, pal, macos_style, false, false);
    }

    #[allow(clippy::too_many_arguments)]
    pub fn draw_themed_ex(
        &self,
        fb: &mut Framebuffer,
        pal: ThemePalette,
        macos_style: bool,
        traffic_hover: bool,
        borderless_ipad: bool,
    ) {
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
        let is_light = pal.win_bg.r > 180;

        if borderless_ipad {
            // iPadOS 18 concentric borderless pane: larger r=14, subtle translucent bar, centered `•••` pill
            let r = 14usize;
            fb.draw_soft_shadow(
                self.x,
                self.y,
                self.w,
                self.h,
                r,
                if self.active { 18 } else { 9 },
                if self.active { 8 } else { 4 },
                if self.active { 124 } else { 66 },
            );
            fb.fill_rounded_rect(self.x, self.y, self.w, self.h, r, pal.win_bg);
            let bar_top = title_bg.lighten(if is_light { 10 } else { 12 });
            let bar_bot = title_bg.darken(4);
            fb.fill_top_rounded_gradient_v(self.x, self.y, self.w, TITLE_BAR_H, r, bar_top, bar_bot);
            if self.w > 32 {
                fb.fill_rect_alpha(
                    self.x + r,
                    self.y + 1,
                    self.w - r * 2,
                    1,
                    color::WHITE,
                    if self.active { 38 } else { 16 },
                );
            }
            fb.fill_rect_alpha(
                self.x + 1,
                self.y + TITLE_BAR_H,
                self.w.saturating_sub(2),
                1,
                if is_light { pal.win_border } else { Color::rgb(255, 255, 255) },
                if is_light { 68 } else { 22 },
            );
            // Quiet outer specular hairline (no harsh wireframe border)
            fb.draw_rounded_rect_outline_alpha(
                self.x,
                self.y,
                self.w,
                self.h,
                r,
                if is_light { Color::rgb(255, 255, 255) } else { color::WHITE },
                if is_light { 96 } else if self.active { 30 } else { 14 },
            );

            // Centered iPadOS multitasking `•••` pill
            let cx = self.x + self.w / 2;
            let pill_w = 28usize;
            let pill_x = cx.saturating_sub(pill_w / 2);
            let pill_y = self.y + 2;
            fb.fill_rounded_rect_alpha(
                pill_x,
                pill_y,
                pill_w,
                8,
                4,
                if is_light { Color::rgb(0, 0, 0) } else { color::WHITE },
                if self.active { 24 } else { 14 },
            );
            let dot_col = if self.active {
                pal.text_muted.lighten(42)
            } else {
                pal.text_muted
            };
            let dot_y2 = (pill_y + 4) as isize * 2;
            for dx in [-6isize, 0, 6] {
                fb.draw_circle_aa((cx as isize + dx) * 2, dot_y2, 2, dot_col);
            }

            // Clean centered pane title beneath multitasking dots
            let max_title_w = self.w.saturating_sub(28);
            let title_fg = if self.active {
                pal.text_primary
            } else {
                pal.text_muted
            };
            let has_ttf = crate::gfx::ttf::info().is_some() || crate::gfx::ttf::has_cjk_ttf();
            let tw = crate::gfx::ttf::text_width_px(self.title, 12).min(max_title_w);
            let title_x = self.x + self.w.saturating_sub(tw) / 2;
            let title_y = if has_ttf { self.y + 12 } else { self.y + 15 };
            crate::gfx::ttf::draw_str(fb, title_x, title_y, self.title, 12, title_fg, max_title_w);
            return;
        }

        if macos_style {
            // Authentic macOS Sequoia layered ambient + contact Z-depth shadow
            if self.active {
                fb.draw_soft_shadow(self.x, self.y, self.w, self.h, 12, 22, 10, 168);
                fb.draw_soft_shadow(self.x, self.y, self.w, self.h, 12, 6, 3, 92);
            } else {
                fb.draw_soft_shadow(self.x, self.y, self.w, self.h, 12, 11, 4, 76);
            }
            // Crisp dark outer shadow ring separating stacked windows cleanly
            if self.x > 0 && self.y > 0 {
                fb.draw_rounded_rect_outline_alpha(
                    self.x - 1,
                    self.y - 1,
                    self.w + 2,
                    self.h + 2,
                    13,
                    Color::rgb(0, 0, 0),
                    if is_light {
                        if self.active { 76 } else { 42 }
                    } else if self.active {
                        140
                    } else {
                        78
                    },
                );
            }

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
                    if self.active { 46 } else { 18 },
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
            // Soft translucent inner specular highlight ring (distinct active vs inactive contrast)
            let (frame_col, frame_alpha) = if is_light {
                (border_col, if self.active { 184 } else { 122 })
            } else if self.active {
                (Color::rgb(255, 255, 255), 34)
            } else {
                (Color::rgb(255, 255, 255), 16)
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

        // Three smooth anti-aliased macOS traffic lights: Red (Close), Yellow (Minimize), Green (Zoom).
        // Hovering the cluster illuminates all 3 dots and reveals crisp dark inner glyphs (`×`, `−`, `+`).
        let dot_cy2 = (self.y * 2 + TITLE_BAR_H) as isize;
        let muted_dot = if is_light {
            Color::rgb(184, 188, 196)
        } else {
            Color::rgb(96, 100, 110)
        };
        let lit = !macos_style || self.active || traffic_hover;
        if !lit {
            draw_traffic_light(fb, (self.x + 16) as isize * 2, dot_cy2, muted_dot, false, None);
            draw_traffic_light(fb, (self.x + 36) as isize * 2, dot_cy2, muted_dot, false, None);
            draw_traffic_light(fb, (self.x + 56) as isize * 2, dot_cy2, muted_dot, false, None);
        } else {
            let g0 = if traffic_hover { Some(WindowButton::Close) } else { None };
            let g1 = if traffic_hover { Some(WindowButton::Minimize) } else { None };
            let g2 = if traffic_hover { Some(WindowButton::Zoom) } else { None };
            draw_traffic_light(fb, (self.x + 16) as isize * 2, dot_cy2, color::DOT_RED, true, g0);
            draw_traffic_light(fb, (self.x + 36) as isize * 2, dot_cy2, color::DOT_YELLOW, true, g1);
            draw_traffic_light(fb, (self.x + 56) as isize * 2, dot_cy2, color::DOT_GREEN, true, g2);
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

    /// Multi-edge window resize hit test: 6px edge grab margins on all 4 edges + 14px corner zones.
    /// Returns `None` for degenerate/collapsed rectangles or points outside the resize perimeter.
    #[allow(dead_code)]
    pub fn resize_edge_hit_test(&self, mx: usize, my: usize) -> Option<ResizeEdge> {
        if self.w < 32 || self.h < TITLE_BAR_H + 20 || !self.hit_test(mx, my) {
            return None;
        }
        const EDGE_MARGIN: usize = 6;
        const CORNER_ZONE: usize = 14;

        let lx = mx - self.x;
        let ly = my - self.y;
        let rx = (self.x + self.w - 1) - mx;
        let by = (self.y + self.h - 1) - my;

        let on_left = lx < EDGE_MARGIN;
        let on_right = rx < EDGE_MARGIN;
        let on_top = ly < EDGE_MARGIN;
        let on_bottom = by < EDGE_MARGIN;

        if !on_left && !on_right && !on_top && !on_bottom {
            return None;
        }

        if (on_top || on_left) && lx < CORNER_ZONE && ly < CORNER_ZONE {
            Some(ResizeEdge::TopLeft)
        } else if (on_top || on_right) && rx < CORNER_ZONE && ly < CORNER_ZONE {
            Some(ResizeEdge::TopRight)
        } else if (on_bottom || on_left) && lx < CORNER_ZONE && by < CORNER_ZONE {
            Some(ResizeEdge::BottomLeft)
        } else if (on_bottom || on_right) && rx < CORNER_ZONE && by < CORNER_ZONE {
            Some(ResizeEdge::BottomRight)
        } else if on_left {
            Some(ResizeEdge::Left)
        } else if on_right {
            Some(ResizeEdge::Right)
        } else if on_top {
            Some(ResizeEdge::Top)
        } else {
            Some(ResizeEdge::Bottom)
        }
    }

    /// Hit-tests the macOS traffic-light cluster: `Some(0)` close, `Some(1)` minimize,
    /// `Some(2)` zoom, or `Some(3)` hovering anywhere inside the cluster box `[x+8..=x+66, y+6..=y+22]`.
    #[allow(dead_code)]
    pub fn traffic_cluster_hit_test(&self, mx: usize, my: usize) -> Option<u8> {
        if self.w < 72 || self.h < TITLE_BAR_H {
            return None;
        }
        if let Some(btn) = self.button_hit_test(mx, my) {
            return Some(match btn {
                WindowButton::Close => 0,
                WindowButton::Minimize => 1,
                WindowButton::Zoom => 2,
            });
        }
        if mx >= self.x.saturating_add(8)
            && mx <= self.x.saturating_add(66)
            && my >= self.y.saturating_add(6)
            && my <= self.y.saturating_add(22)
        {
            return Some(3);
        }
        None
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

fn draw_traffic_light(
    fb: &mut Framebuffer,
    cx2: isize,
    cy2: isize,
    col: Color,
    glossy: bool,
    glyph: Option<WindowButton>,
) {
    // Subtle dark outer rim + smooth radial-shaded 4x4 AA disc + top-left specular catchlight
    fb.draw_circle_aa(cx2, cy2, 12, col.darken(if glossy { 84 } else { 48 }));
    fb.draw_circle_radial_aa(cx2, cy2, 10, col.lighten(if glossy { 36 } else { 14 }), col.darken(16), 255);
    if glossy {
        let hx = (cx2 / 2 - 2).max(0) as usize;
        let hy = (cy2 / 2 - 2).max(0) as usize;
        fb.blend_pixel(hx, hy, color::WHITE, 148);
        fb.blend_pixel(hx + 1, hy, color::WHITE, 88);
        fb.blend_pixel(hx, hy + 1, color::WHITE, 56);
    }
    if let Some(btn) = glyph {
        let cx = (cx2 / 2) as i64;
        let cy = (cy2 / 2) as i64;
        match btn {
            WindowButton::Close => {
                let ink = Color::rgb(78, 4, 8);
                fb.draw_line_aa(cx - 2, cy - 2, cx + 2, cy + 2, 10, ink, 232);
                fb.draw_line_aa(cx + 2, cy - 2, cx - 2, cy + 2, 10, ink, 232);
            }
            WindowButton::Minimize => {
                let ink = Color::rgb(104, 60, 0);
                fb.draw_line_aa(cx - 3, cy, cx + 3, cy, 10, ink, 232);
            }
            WindowButton::Zoom => {
                let ink = Color::rgb(0, 74, 18);
                fb.draw_line_aa(cx - 3, cy, cx + 3, cy, 10, ink, 232);
                fb.draw_line_aa(cx, cy - 3, cx, cy + 3, 10, ink, 232);
            }
        }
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

// 0 = transparent, 1 = soft shadow, 2 = white outline, 3 = AA white edge, 4 = obsidian black core
const CURSOR_ARROW: [[u8; CURSOR_W]; CURSOR_H] = [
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

const CURSOR_HAND: [[u8; CURSOR_W]; CURSOR_H] = [
    [0, 0, 0, 0, 3, 2, 2, 3, 0, 0, 0, 0, 0, 0, 0, 0],
    [0, 0, 0, 0, 2, 4, 4, 2, 1, 0, 0, 0, 0, 0, 0, 0],
    [0, 0, 0, 0, 2, 4, 4, 2, 1, 0, 0, 0, 0, 0, 0, 0],
    [0, 0, 0, 0, 2, 4, 4, 2, 1, 0, 0, 0, 0, 0, 0, 0],
    [0, 0, 0, 0, 2, 4, 4, 2, 1, 0, 0, 0, 0, 0, 0, 0],
    [0, 0, 0, 0, 2, 4, 4, 2, 2, 2, 3, 0, 0, 0, 0, 0],
    [0, 0, 0, 0, 2, 4, 4, 2, 4, 4, 2, 2, 3, 0, 0, 0],
    [0, 3, 2, 3, 2, 4, 4, 2, 4, 4, 2, 4, 2, 2, 0, 0],
    [3, 2, 4, 2, 2, 4, 4, 4, 4, 4, 4, 4, 2, 4, 2, 0],
    [2, 4, 4, 4, 2, 4, 4, 4, 4, 4, 4, 4, 4, 4, 2, 1],
    [2, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 2, 1],
    [3, 2, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 2, 1],
    [0, 3, 2, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 2, 1],
    [0, 0, 2, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 2, 1, 0],
    [0, 0, 3, 2, 4, 4, 4, 4, 4, 4, 4, 4, 4, 2, 1, 0],
    [0, 0, 0, 2, 4, 4, 4, 4, 4, 4, 4, 4, 2, 1, 0, 0],
    [0, 0, 0, 3, 2, 4, 4, 4, 4, 4, 4, 4, 2, 1, 0, 0],
    [0, 0, 0, 0, 2, 4, 4, 4, 4, 4, 4, 2, 1, 0, 0, 0],
    [0, 0, 0, 0, 2, 2, 2, 2, 2, 2, 2, 2, 1, 0, 0, 0],
    [0, 0, 0, 0, 1, 1, 1, 1, 1, 1, 1, 1, 0, 0, 0, 0],
    [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
    [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
];

const CURSOR_IBEAM: [[u8; CURSOR_W]; CURSOR_H] = [
    [0, 0, 2, 2, 2, 2, 3, 0, 3, 2, 2, 2, 2, 0, 0, 0],
    [0, 0, 2, 4, 4, 4, 2, 2, 2, 4, 4, 4, 2, 1, 0, 0],
    [0, 0, 2, 2, 2, 2, 4, 4, 4, 2, 2, 2, 2, 1, 0, 0],
    [0, 0, 0, 1, 1, 2, 4, 4, 2, 1, 1, 1, 0, 0, 0, 0],
    [0, 0, 0, 0, 0, 0, 2, 4, 2, 1, 0, 0, 0, 0, 0, 0],
    [0, 0, 0, 0, 0, 0, 2, 4, 2, 1, 0, 0, 0, 0, 0, 0],
    [0, 0, 0, 0, 0, 0, 2, 4, 2, 1, 0, 0, 0, 0, 0, 0],
    [0, 0, 0, 0, 0, 0, 2, 4, 2, 1, 0, 0, 0, 0, 0, 0],
    [0, 0, 0, 0, 0, 0, 2, 4, 2, 1, 0, 0, 0, 0, 0, 0],
    [0, 0, 0, 0, 0, 0, 2, 4, 2, 1, 0, 0, 0, 0, 0, 0],
    [0, 0, 0, 0, 0, 0, 2, 4, 2, 1, 0, 0, 0, 0, 0, 0],
    [0, 0, 0, 0, 0, 0, 2, 4, 2, 1, 0, 0, 0, 0, 0, 0],
    [0, 0, 0, 0, 0, 0, 2, 4, 2, 1, 0, 0, 0, 0, 0, 0],
    [0, 0, 0, 0, 0, 0, 2, 4, 2, 1, 0, 0, 0, 0, 0, 0],
    [0, 0, 0, 0, 0, 0, 2, 4, 2, 1, 0, 0, 0, 0, 0, 0],
    [0, 0, 0, 0, 0, 0, 2, 4, 2, 1, 0, 0, 0, 0, 0, 0],
    [0, 0, 2, 2, 2, 2, 4, 4, 4, 2, 2, 2, 2, 0, 0, 0],
    [0, 0, 2, 4, 4, 4, 2, 2, 2, 4, 4, 4, 2, 1, 0, 0],
    [0, 0, 2, 2, 2, 2, 3, 0, 3, 2, 2, 2, 2, 1, 0, 0],
    [0, 0, 0, 1, 1, 1, 0, 0, 0, 1, 1, 1, 1, 0, 0, 0],
    [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
    [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
];

const CURSOR_RESIZE_H: [[u8; CURSOR_W]; CURSOR_H] = [
    [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
    [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
    [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
    [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
    [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
    [0, 0, 0, 0, 3, 2, 0, 0, 0, 0, 2, 3, 0, 0, 0, 0],
    [0, 0, 0, 2, 4, 2, 0, 0, 0, 0, 2, 4, 2, 0, 0, 0],
    [0, 0, 2, 4, 4, 2, 2, 2, 2, 2, 2, 4, 4, 2, 0, 0],
    [0, 2, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 2, 0],
    [2, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 2],
    [0, 2, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 2, 1],
    [0, 0, 2, 4, 4, 2, 2, 2, 2, 2, 2, 4, 4, 2, 1, 0],
    [0, 0, 0, 2, 4, 2, 1, 1, 1, 1, 2, 4, 2, 1, 0, 0],
    [0, 0, 0, 0, 3, 2, 1, 0, 0, 0, 2, 3, 1, 0, 0, 0],
    [0, 0, 0, 0, 0, 1, 0, 0, 0, 0, 1, 1, 0, 0, 0, 0],
    [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
    [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
    [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
    [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
    [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
    [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
    [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
];

const CURSOR_RESIZE_V: [[u8; CURSOR_W]; CURSOR_H] = [
    [0, 0, 0, 0, 0, 0, 0, 2, 0, 0, 0, 0, 0, 0, 0, 0],
    [0, 0, 0, 0, 0, 0, 2, 4, 2, 0, 0, 0, 0, 0, 0, 0],
    [0, 0, 0, 0, 0, 2, 4, 4, 4, 2, 0, 0, 0, 0, 0, 0],
    [0, 0, 0, 0, 2, 4, 4, 4, 4, 4, 2, 0, 0, 0, 0, 0],
    [0, 0, 0, 3, 2, 2, 2, 4, 2, 2, 2, 3, 0, 0, 0, 0],
    [0, 0, 0, 0, 1, 1, 2, 4, 2, 1, 1, 0, 0, 0, 0, 0],
    [0, 0, 0, 0, 0, 0, 2, 4, 2, 1, 0, 0, 0, 0, 0, 0],
    [0, 0, 0, 0, 0, 0, 2, 4, 2, 1, 0, 0, 0, 0, 0, 0],
    [0, 0, 0, 0, 0, 0, 2, 4, 2, 1, 0, 0, 0, 0, 0, 0],
    [0, 0, 0, 0, 0, 0, 2, 4, 2, 1, 0, 0, 0, 0, 0, 0],
    [0, 0, 0, 0, 0, 0, 2, 4, 2, 1, 0, 0, 0, 0, 0, 0],
    [0, 0, 0, 0, 0, 0, 2, 4, 2, 1, 0, 0, 0, 0, 0, 0],
    [0, 0, 0, 0, 0, 0, 2, 4, 2, 1, 0, 0, 0, 0, 0, 0],
    [0, 0, 0, 3, 2, 2, 2, 4, 2, 2, 2, 3, 0, 0, 0, 0],
    [0, 0, 0, 0, 2, 4, 4, 4, 4, 4, 2, 1, 0, 0, 0, 0],
    [0, 0, 0, 0, 0, 2, 4, 4, 4, 2, 1, 0, 0, 0, 0, 0],
    [0, 0, 0, 0, 0, 0, 2, 4, 2, 1, 0, 0, 0, 0, 0, 0],
    [0, 0, 0, 0, 0, 0, 0, 2, 1, 0, 0, 0, 0, 0, 0, 0],
    [0, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0],
    [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
    [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
    [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
];

const CURSOR_RESIZE_NWSE: [[u8; CURSOR_W]; CURSOR_H] = [
    [2, 2, 2, 2, 2, 2, 3, 0, 0, 0, 0, 0, 0, 0, 0, 0],
    [2, 4, 4, 4, 4, 2, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0],
    [2, 4, 4, 4, 2, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
    [2, 4, 4, 4, 4, 2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
    [2, 4, 2, 4, 4, 4, 2, 0, 0, 0, 0, 0, 0, 0, 0, 0],
    [2, 2, 1, 2, 4, 4, 4, 2, 0, 0, 0, 0, 0, 0, 0, 0],
    [3, 1, 0, 0, 2, 4, 4, 4, 2, 0, 0, 0, 0, 0, 0, 0],
    [0, 0, 0, 0, 0, 2, 4, 4, 4, 2, 0, 0, 0, 0, 0, 0],
    [0, 0, 0, 0, 0, 0, 2, 4, 4, 4, 2, 0, 2, 3, 0, 0],
    [0, 0, 0, 0, 0, 0, 0, 2, 4, 4, 4, 2, 4, 2, 0, 0],
    [0, 0, 0, 0, 0, 0, 0, 0, 2, 4, 4, 4, 4, 2, 1, 0],
    [0, 0, 0, 0, 0, 0, 0, 0, 0, 2, 4, 4, 4, 2, 1, 0],
    [0, 0, 0, 0, 0, 0, 0, 0, 2, 4, 4, 4, 4, 2, 1, 0],
    [0, 0, 0, 0, 0, 0, 0, 3, 2, 2, 2, 2, 2, 2, 1, 0],
    [0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 1, 1, 0, 0],
    [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
    [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
    [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
    [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
    [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
    [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
    [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
];

const CURSOR_RESIZE_NESW: [[u8; CURSOR_W]; CURSOR_H] = [
    [0, 0, 0, 0, 0, 0, 0, 3, 2, 2, 2, 2, 2, 2, 0, 0],
    [0, 0, 0, 0, 0, 0, 0, 0, 2, 4, 4, 4, 4, 2, 1, 0],
    [0, 0, 0, 0, 0, 0, 0, 0, 0, 2, 4, 4, 4, 2, 1, 0],
    [0, 0, 0, 0, 0, 0, 0, 0, 2, 4, 4, 4, 4, 2, 1, 0],
    [0, 0, 0, 0, 0, 0, 0, 2, 4, 4, 4, 2, 4, 2, 1, 0],
    [0, 0, 0, 0, 0, 0, 2, 4, 4, 4, 2, 1, 2, 2, 1, 0],
    [0, 0, 0, 0, 0, 2, 4, 4, 4, 2, 1, 0, 0, 3, 0, 0],
    [0, 0, 0, 0, 2, 4, 4, 4, 2, 1, 0, 0, 0, 0, 0, 0],
    [0, 3, 2, 0, 2, 4, 4, 2, 1, 0, 0, 0, 0, 0, 0, 0],
    [0, 2, 4, 2, 4, 4, 2, 1, 0, 0, 0, 0, 0, 0, 0, 0],
    [0, 2, 4, 4, 4, 2, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0],
    [0, 2, 4, 4, 4, 4, 2, 0, 0, 0, 0, 0, 0, 0, 0, 0],
    [0, 2, 4, 4, 4, 4, 2, 1, 0, 0, 0, 0, 0, 0, 0, 0],
    [0, 2, 2, 2, 2, 2, 2, 3, 0, 0, 0, 0, 0, 0, 0, 0],
    [0, 1, 1, 1, 1, 1, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0],
    [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
    [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
    [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
    [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
    [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
    [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
    [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
];

#[inline]
fn cursor_bitmap(style: CursorStyle) -> &'static [[u8; CURSOR_W]; CURSOR_H] {
    match style {
        CursorStyle::Arrow => &CURSOR_ARROW,
        CursorStyle::Hand => &CURSOR_HAND,
        CursorStyle::IBeam => &CURSOR_IBEAM,
        CursorStyle::ResizeH => &CURSOR_RESIZE_H,
        CursorStyle::ResizeV => &CURSOR_RESIZE_V,
        CursorStyle::ResizeDiagNwSe => &CURSOR_RESIZE_NWSE,
        CursorStyle::ResizeDiagNeSw => &CURSOR_RESIZE_NESW,
    }
}

pub struct CursorLayer {
    saved_bg: [u32; CURSOR_W * CURSOR_H],
    saved_x: usize,
    saved_y: usize,
    saved_style: CursorStyle,
    has_saved: bool,
    style: CursorStyle,
    visible: bool,
}

impl CursorLayer {
    pub const fn new() -> Self {
        Self {
            saved_bg: [0u32; CURSOR_W * CURSOR_H],
            saved_x: 0,
            saved_y: 0,
            saved_style: CursorStyle::Arrow,
            has_saved: false,
            style: CursorStyle::Arrow,
            visible: true,
        }
    }

    pub fn position(&self) -> (usize, usize) {
        (self.saved_x, self.saved_y)
    }

    #[allow(dead_code)]
    pub fn set_style(&mut self, style: CursorStyle) {
        self.style = style;
    }

    #[allow(dead_code)]
    pub fn style(&self) -> CursorStyle {
        self.style
    }

    #[allow(dead_code)]
    pub fn set_visible(&mut self, visible: bool) {
        self.visible = visible;
    }

    #[allow(dead_code)]
    pub fn is_visible(&self) -> bool {
        self.visible
    }

    #[allow(dead_code)]
    pub fn draw(&mut self, fb: &mut Framebuffer) {
        let (x, y) = (self.saved_x, self.saved_y);
        self.save_and_draw(fb, x, y);
    }

    #[allow(dead_code)]
    pub fn move_to(&mut self, fb: &mut Framebuffer, x: usize, y: usize) {
        self.restore(fb);
        self.save_and_draw(fb, x, y);
    }

    pub fn save_and_draw(&mut self, fb: &mut Framebuffer, x: usize, y: usize) {
        if !self.visible {
            if self.has_saved {
                self.restore(fb);
            }
            self.saved_x = x;
            self.saved_y = y;
            return;
        }
        self.saved_x = x;
        self.saved_y = y;
        self.saved_style = self.style;
        self.has_saved = true;

        let bitmap = cursor_bitmap(self.style);
        let black = Color::rgb(0, 0, 0);
        for (row, pattern) in bitmap.iter().enumerate() {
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
        let bitmap = cursor_bitmap(self.saved_style);
        for (row, pattern) in bitmap.iter().enumerate() {
            let py = self.saved_y.saturating_add(row);
            for (col, &pixel) in pattern.iter().enumerate() {
                if pixel != 0 {
                    let px = self.saved_x.saturating_add(col);
                    let raw = self.saved_bg[row * CURSOR_W + col];
                    fb.put_pixel_raw(px, py, raw);
                }
            }
        }
        self.has_saved = false;
    }
}

/// Self-test verifying Apple v67 window chrome, 8-way resize hit zones, traffic-light hover cluster,
/// and context-aware cursor switching / visibility hygiene.
#[allow(dead_code)]
pub fn ui_apple_v67_selftest() -> bool {
    let win = Window {
        x: 100,
        y: 80,
        w: 300,
        h: 200,
        title: "Sequoia",
        active: true,
    };

    // 1. All 8 resize edges + interior/exterior exclusion
    let edges_ok = win.resize_edge_hit_test(102, 82) == Some(ResizeEdge::TopLeft)
        && win.resize_edge_hit_test(397, 82) == Some(ResizeEdge::TopRight)
        && win.resize_edge_hit_test(102, 277) == Some(ResizeEdge::BottomLeft)
        && win.resize_edge_hit_test(397, 277) == Some(ResizeEdge::BottomRight)
        && win.resize_edge_hit_test(102, 180) == Some(ResizeEdge::Left)
        && win.resize_edge_hit_test(397, 180) == Some(ResizeEdge::Right)
        && win.resize_edge_hit_test(250, 82) == Some(ResizeEdge::Top)
        && win.resize_edge_hit_test(250, 277) == Some(ResizeEdge::Bottom)
        && win.resize_edge_hit_test(250, 180).is_none()
        && win.resize_edge_hit_test(50, 50).is_none()
        && win.resize_handle_hit_test(395, 275);

    // 2. Traffic-light cluster hit test (0=Close, 1=Min, 2=Zoom, 3=Cluster gap)
    let cluster_ok = win.traffic_cluster_hit_test(116, 94) == Some(0)
        && win.traffic_cluster_hit_test(136, 94) == Some(1)
        && win.traffic_cluster_hit_test(156, 94) == Some(2)
        && win.traffic_cluster_hit_test(126, 94) == Some(3)
        && win.traffic_cluster_hit_test(240, 94).is_none();

    // 3. Context-aware cursor switching + invisible-mode no-paint + clean restore
    let fw = 48usize;
    let fh = 48usize;
    let mut vram = alloc::vec![0u32; fw * fh];
    let info = crate::boot_info::FramebufferInfo {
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
    let mut fb = Framebuffer::new(info);
    let bg = Color::rgb(28, 34, 48);
    fb.clear(bg);
    let bg_raw = bg.pack(&info);

    let mut cur = CursorLayer::new();
    let mut cursor_ok = cur.style() == CursorStyle::Arrow && cur.is_visible();
    for style in [
        CursorStyle::Arrow,
        CursorStyle::Hand,
        CursorStyle::IBeam,
        CursorStyle::ResizeH,
        CursorStyle::ResizeV,
        CursorStyle::ResizeDiagNwSe,
        CursorStyle::ResizeDiagNeSw,
    ] {
        cur.set_style(style);
        if cur.style() != style {
            cursor_ok = false;
        }
        cur.move_to(&mut fb, 8, 8);
        cur.restore(&mut fb);
    }
    // Verify clean restore left zero stale pixels
    for py in 0..fh {
        for px in 0..fw {
            if fb.get_pixel_raw(px, py) != bg_raw {
                cursor_ok = false;
            }
        }
    }
    // Verify hidden cursor draws nothing
    cur.set_visible(false);
    cursor_ok &= !cur.is_visible();
    cur.move_to(&mut fb, 12, 12);
    for py in 0..fh {
        for px in 0..fw {
            if fb.get_pixel_raw(px, py) != bg_raw {
                cursor_ok = false;
            }
        }
    }
    cur.set_visible(true);

    // 4. Smoke-render Sequoia + borderless iPadOS chrome on offscreen fb
    let small_win = Window {
        x: 4,
        y: 4,
        w: 40,
        h: 40,
        title: "A",
        active: true,
    };
    let pal = Theme::Dark.palette();
    small_win.draw_themed_ex(&mut fb, pal, true, true, false);
    small_win.draw_themed_ex(&mut fb, pal, true, false, true);

    let ok = edges_ok && cluster_ok && cursor_ok;
    if ok {
        crate::serial_println!(
            "[wmos] ui_apple_v67 selftest ok chrome=ok resize_edges=ok cursor=ok"
        );
    }
    ok
}
