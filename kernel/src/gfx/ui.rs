use core::fmt;

use crate::gfx::color::{self, Color, Theme, ThemePalette};
use crate::gfx::fb::Framebuffer;

pub const TITLE_BAR_H: usize = 28;
pub const TAB_STRIP_H: usize = 24;
pub const BORDER_W: usize = 1;

pub const TILE_ZONE_LEFT: u8 = 0;
pub const TILE_ZONE_RIGHT: u8 = 1;
pub const TILE_ZONE_TOP_MAXIMIZE: u8 = 2;
pub const TILE_ZONE_TOP_LEFT: u8 = 3;
pub const TILE_ZONE_TOP_RIGHT: u8 = 4;
pub const TILE_ZONE_BOTTOM_LEFT: u8 = 5;
pub const TILE_ZONE_BOTTOM_RIGHT: u8 = 6;
pub const TILE_ZONE_CENTER: u8 = 7;

pub const TILE_POPOVER_COUNT: usize = 5;
const TILE_POPOVER_W: usize = 172;
const TILE_POPOVER_ITEM_H: usize = 26;
const TILE_POPOVER_PAD_Y: usize = 7;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TabStripHit {
    Select(usize),
    Close(usize),
    AddNew,
}

const APPLE_DOT_RED: Color = Color::rgb(255, 95, 87);
const APPLE_DOT_YELLOW: Color = Color::rgb(254, 188, 46);
const APPLE_DOT_GREEN: Color = Color::rgb(40, 200, 64);

#[inline]
const fn desaturate_soft(c: Color, amount: u8) -> Color {
    let luma = (((c.r as u16) * 77 + (c.g as u16) * 150 + (c.b as u16) * 29) >> 8) as u8;
    Color::rgb(luma, luma, luma).blend(c, amount)
}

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
            if self.active {
                fb.draw_soft_shadow(self.x, self.y, self.w, self.h, r, 22, 10, 118);
                fb.draw_soft_shadow(self.x, self.y, self.w, self.h, r, 10, 4, 72);
            } else {
                fb.draw_soft_shadow(self.x, self.y, self.w, self.h, r, 8, 3, 56);
            }
            fb.fill_rounded_rect(self.x, self.y, self.w, self.h, r, pal.win_bg);
            let bar_base = if self.active {
                title_bg
            } else {
                desaturate_soft(title_bg, 56)
            };
            let bar_top = bar_base.lighten(if self.active {
                if is_light { 12 } else { 15 }
            } else {
                if is_light { 6 } else { 7 }
            });
            let bar_bot = bar_base.darken(if self.active { 4 } else { 2 });
            fb.fill_top_rounded_gradient_v(self.x, self.y, self.w, TITLE_BAR_H, r, bar_top, bar_bot);
            if self.w > 32 {
                fb.fill_rect_alpha(
                    self.x + r,
                    self.y + 1,
                    self.w - r * 2,
                    1,
                    color::WHITE,
                    if self.active {
                        if is_light { 72 } else { 64 }
                    } else {
                        16
                    },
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
            // Quiet outer specular hairline (clear active vs inactive hierarchy)
            fb.draw_rounded_rect_outline_alpha(
                self.x,
                self.y,
                self.w,
                self.h,
                r,
                color::WHITE,
                if is_light {
                    if self.active { 112 } else { 68 }
                } else if self.active {
                    44
                } else {
                    14
                },
            );

            // Centered iPadOS multitasking `•••` pill with guaranteed breathing room from the
            // top-center Continuity pill across all display widths and Split View ratios.
            let pill_w = 26usize;
            let mut span_l = self.x + 14;
            let mut span_r = self.x + self.w.saturating_sub(14);
            let mut cx = self.x + self.w / 2;
            let fb_w = fb.width();
            if fb_w >= 640 && self.w >= 160 && self.y <= 64 {
                let wx = if fb_w >= 860 { 114usize } else { 4usize };
                let ww = fb_w.saturating_sub(wx + 4);
                let toast_w = 340usize.min(ww.saturating_sub(24)).min(fb_w.saturating_sub(32));
                let toast_l = wx + ww.saturating_sub(toast_w) / 2;
                let toast_r = toast_l + toast_w;
                let margin = 12usize;
                let excl_l = toast_l.saturating_sub(margin);
                let excl_r = toast_r + margin;
                let work_mid = wx + ww / 2;
                if cx < work_mid {
                    if self.x + self.w > excl_l && self.x + pill_w + 24 < excl_l {
                        span_r = span_r.min(excl_l);
                        if cx + pill_w / 2 > span_r {
                            cx = (span_l + span_r) / 2;
                        }
                    }
                } else if self.x < excl_r && excl_r + pill_w + 24 < self.x + self.w {
                    span_l = span_l.max(excl_r);
                    if cx < span_l + pill_w / 2 {
                        cx = (span_l + span_r) / 2;
                    }
                }
                let min_cx = self.x + pill_w / 2 + 12;
                let max_cx = self.x + self.w.saturating_sub(pill_w / 2 + 12);
                if min_cx <= max_cx {
                    cx = cx.clamp(min_cx, max_cx);
                }
            }

            let pill_x = cx.saturating_sub(pill_w / 2);
            let pill_y = self.y + 2;
            fb.fill_rounded_rect_alpha(
                pill_x,
                pill_y,
                pill_w,
                6,
                3,
                if is_light { Color::rgb(0, 0, 0) } else { color::WHITE },
                if self.active { 28 } else { 14 },
            );
            let dot_col = if self.active {
                pal.text_muted.lighten(48)
            } else {
                pal.text_muted
            };
            let dot_y2 = (pill_y + 3) as isize * 2;
            for dx in [-6isize, 0, 6] {
                fb.draw_circle_aa((cx as isize + dx) * 2, dot_y2, 2, dot_col);
            }

            // Clean centered pane title beneath multitasking dots (clamped to clear span)
            let safe_span = span_r.saturating_sub(span_l).max(24);
            let max_title_w = self.w.saturating_sub(28).min(safe_span);
            let title_fg = if self.active {
                pal.text_primary
            } else {
                pal.text_muted
            };
            let has_ttf = crate::gfx::ttf::info().is_some() || crate::gfx::ttf::has_cjk_ttf();
            let tw = crate::gfx::ttf::text_width_px(self.title, 11).min(max_title_w);
            let max_tx = span_r.saturating_sub(tw).max(span_l);
            let title_x = cx.saturating_sub(tw / 2).clamp(span_l, max_tx);
            let title_y = if has_ttf { self.y + 12 } else { self.y + 15 };
            crate::gfx::ttf::draw_str(fb, title_x, title_y, self.title, 11, title_fg, max_title_w);
            return;
        }

        if macos_style {
            // Authentic macOS Sequoia 3-tier ambient + key + contact Z-depth shadow hierarchy
            if self.active {
                fb.draw_soft_shadow(self.x, self.y, self.w, self.h, 12, 24, 12, 146);
                fb.draw_soft_shadow(self.x, self.y, self.w, self.h, 12, 12, 5, 116);
            } else {
                fb.draw_soft_shadow(self.x, self.y, self.w, self.h, 12, 8, 3, 62);
            }
            // Crisp dark outer contact ring separating stacked windows cleanly
            if self.x > 0 && self.y > 0 {
                fb.draw_rounded_rect_outline_alpha(
                    self.x - 1,
                    self.y - 1,
                    self.w + 2,
                    self.h + 2,
                    13,
                    Color::rgb(0, 0, 0),
                    if is_light {
                        if self.active { 88 } else { 34 }
                    } else if self.active {
                        158
                    } else {
                        62
                    },
                );
            }

            fb.fill_rounded_rect(self.x, self.y, self.w, self.h, 12, pal.win_bg);
            let title_base = if self.active {
                title_bg
            } else {
                desaturate_soft(title_bg, 64)
            };
            let title_top = if self.active {
                title_base.lighten(if is_light { 16 } else { 19 })
            } else {
                title_base.lighten(if is_light { 7 } else { 8 })
            };
            let title_bot = title_base.darken(if self.active { 5 } else { 3 });
            fb.fill_top_rounded_gradient_v(
                self.x + BORDER_W,
                self.y + BORDER_W,
                inner_w,
                TITLE_BAR_H.saturating_sub(BORDER_W),
                11,
                title_top,
                title_bot,
            );
            // Bright directional top-edge glass specular highlight on active window; quiet on inactive
            if self.w > 26 {
                fb.fill_rect_alpha(
                    self.x + 12,
                    self.y + BORDER_W,
                    self.w - 24,
                    1,
                    color::WHITE,
                    if self.active {
                        if is_light { 76 } else { 70 }
                    } else if is_light {
                        22
                    } else {
                        14
                    },
                );
                if self.active {
                    fb.fill_rect_alpha(
                        self.x + 14,
                        self.y + BORDER_W + 1,
                        self.w - 28,
                        1,
                        color::WHITE,
                        if is_light { 28 } else { 20 },
                    );
                }
            }
            fb.fill_rect_alpha(
                self.x + BORDER_W,
                self.y + TITLE_BAR_H,
                inner_w,
                1,
                if is_light { pal.win_border } else { Color::rgb(0, 0, 0) },
                if is_light {
                    if self.active { 166 } else { 110 }
                } else if self.active {
                    104
                } else {
                    68
                },
            );
            // Elevated translucent inner rim (unmistakable active focus vs softened inactive frame)
            let (frame_col, frame_alpha) = if is_light {
                (border_col, if self.active { 196 } else { 102 })
            } else if self.active {
                (Color::rgb(255, 255, 255), 54)
            } else {
                (Color::rgb(255, 255, 255), 14)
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

        // Three smooth anti-aliased macOS traffic lights: Red (#FF5F57), Yellow (#FEBC2E), Green (#28C840).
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
            draw_traffic_light(fb, (self.x + 16) as isize * 2, dot_cy2, APPLE_DOT_RED, true, g0);
            draw_traffic_light(fb, (self.x + 36) as isize * 2, dot_cy2, APPLE_DOT_YELLOW, true, g1);
            draw_traffic_light(fb, (self.x + 56) as isize * 2, dot_cy2, APPLE_DOT_GREEN, true, g2);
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

    /// Bounding box of the optional merged multi-window tab strip directly under the title bar.
    pub fn tab_strip_rect(&self) -> (usize, usize, usize, usize) {
        (
            self.x + BORDER_W,
            self.y + TITLE_BAR_H + 1,
            self.w.saturating_sub(BORDER_W * 2),
            TAB_STRIP_H,
        )
    }

    /// Draws a sleek macOS Sequoia merged-window tab bar directly beneath the title bar.
    pub fn draw_tab_strip_themed(
        &self,
        fb: &mut Framebuffer,
        pal: ThemePalette,
        tabs: &[&str],
        active_tab: usize,
        hovered_tab: Option<usize>,
    ) {
        if tabs.is_empty() || self.w < 96 || self.h < TITLE_BAR_H + TAB_STRIP_H + 16 {
            return;
        }
        let (sx, sy, sw, sh) = self.tab_strip_rect();
        let is_light = pal.win_bg.r > 180;
        let strip_bg = if is_light {
            pal.title_inactive.darken(4)
        } else {
            pal.title_inactive.darken(6)
        };
        fb.fill_rect(sx, sy, sw, sh, strip_bg);
        fb.fill_rect_alpha(
            sx,
            sy + sh.saturating_sub(1),
            sw,
            1,
            if is_light { pal.win_border } else { color::WHITE },
            if is_light { 128 } else { 26 },
        );

        let add_btn_w = 24usize;
        let tabs_avail = sw.saturating_sub(add_btn_w + 8);
        let count = tabs.len().min(8);
        let tab_w = (tabs_avail / count).clamp(48, 176);

        for (i, &label) in tabs.iter().take(count).enumerate() {
            let tx = sx + 4 + i * tab_w;
            let tw = tab_w.saturating_sub(3);
            let is_active = i == active_tab;
            let is_hov = hovered_tab == Some(i);

            if is_active {
                fb.fill_rounded_rect(tx, sy + 2, tw, sh.saturating_sub(4), 6, pal.win_bg);
                fb.draw_rounded_rect_outline_alpha(
                    tx,
                    sy + 2,
                    tw,
                    sh.saturating_sub(4),
                    6,
                    if is_light { pal.win_border } else { color::WHITE },
                    if is_light { 140 } else { 42 },
                );
            } else if is_hov {
                fb.fill_rounded_rect_alpha(
                    tx,
                    sy + 2,
                    tw,
                    sh.saturating_sub(4),
                    6,
                    if is_light { color::WHITE } else { color::WHITE },
                    if is_light { 110 } else { 24 },
                );
            } else if i > 0 && i != active_tab + 1 {
                fb.fill_rect_alpha(
                    tx.saturating_sub(2),
                    sy + 5,
                    1,
                    sh.saturating_sub(10),
                    pal.text_muted,
                    72,
                );
            }

            let fg = if is_active {
                pal.text_primary
            } else {
                pal.text_muted
            };
            let text_max = tw.saturating_sub(24);
            let lw = crate::gfx::ttf::text_width_px(label, 11).min(text_max);
            let lx = tx + 8 + text_max.saturating_sub(lw) / 2;
            crate::gfx::ttf::draw_str(fb, lx, sy + 6, label, 11, fg, text_max);

            if (is_active || is_hov) && tw >= 56 {
                let cx = (tx + tw.saturating_sub(10)) as i64;
                let cy = (sy + sh / 2) as i64;
                let x_col = if is_hov { pal.text_primary } else { pal.text_muted };
                fb.draw_line_aa(cx - 2, cy - 2, cx + 2, cy + 2, 10, x_col, 210);
                fb.draw_line_aa(cx + 2, cy - 2, cx - 2, cy + 2, 10, x_col, 210);
            }
        }

        // Right-edge `+` button to add a new merged workspace tab
        let ax = sx + sw.saturating_sub(add_btn_w + 2);
        let ay = sy + 3;
        let ah = sh.saturating_sub(6);
        fb.fill_rounded_rect_alpha(
            ax,
            ay,
            add_btn_w - 2,
            ah,
            5,
            if is_light { Color::rgb(0, 0, 0) } else { color::WHITE },
            if is_light { 18 } else { 22 },
        );
        let pcx = (ax + (add_btn_w - 2) / 2) as i64;
        let pcy = (ay + ah / 2) as i64;
        fb.draw_line_aa(pcx - 3, pcy, pcx + 3, pcy, 10, pal.text_primary, 220);
        fb.draw_line_aa(pcx, pcy - 3, pcx, pcy + 3, 10, pal.text_primary, 220);
    }

    /// Hit-tests the merged window tab strip for selecting, closing, or adding a tab.
    pub fn tab_strip_hit_test(&self, tab_count: usize, mx: usize, my: usize) -> Option<TabStripHit> {
        if tab_count == 0 || self.w < 96 || self.h < TITLE_BAR_H + TAB_STRIP_H + 16 {
            return None;
        }
        let (sx, sy, sw, sh) = self.tab_strip_rect();
        if mx < sx || mx >= sx + sw || my < sy || my >= sy + sh {
            return None;
        }
        let add_btn_w = 24usize;
        let ax = sx + sw.saturating_sub(add_btn_w + 2);
        if mx >= ax {
            return Some(TabStripHit::AddNew);
        }
        let count = tab_count.min(8);
        let tabs_avail = sw.saturating_sub(add_btn_w + 8);
        let tab_w = (tabs_avail / count).clamp(48, 176);
        if mx < sx + 4 {
            return None;
        }
        let rel_x = mx - (sx + 4);
        let idx = rel_x / tab_w;
        if idx >= count {
            return None;
        }
        let tx = sx + 4 + idx * tab_w;
        let tw = tab_w.saturating_sub(3);
        if tw >= 56 && mx >= tx + tw.saturating_sub(18) && mx < tx + tw {
            Some(TabStripHit::Close(idx))
        } else {
            Some(TabStripHit::Select(idx))
        }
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
    // Delicate sub-pixel dark outer containment ring (alpha=45) + crisp tinted rim + spherical AA disc
    fb.draw_circle_aa_alpha(
        cx2,
        cy2,
        13,
        Color::rgb(0, 0, 0),
        if glossy { 45 } else { 28 },
    );
    fb.draw_circle_aa_alpha(
        cx2,
        cy2,
        12,
        col.darken(if glossy { 74 } else { 44 }),
        if glossy { 236 } else { 200 },
    );
    fb.draw_circle_shaded_aa(
        cx2,
        cy2,
        11,
        col.lighten(if glossy { 38 } else { 14 }),
        col,
        col.darken(if glossy { 26 } else { 18 }),
        255,
    );
    if glossy {
        // Subtle top-left crescent specular catchlight
        let cx = (cx2 / 2) as usize;
        let cy = (cy2 / 2) as usize;
        if cx >= 3 && cy >= 3 {
            fb.blend_pixel(cx - 2, cy - 3, color::WHITE, 88);
            fb.blend_pixel(cx - 1, cy - 3, color::WHITE, 58);
            fb.blend_pixel(cx - 3, cy - 2, color::WHITE, 76);
            fb.blend_pixel(cx - 2, cy - 2, color::WHITE, 142);
            fb.blend_pixel(cx - 1, cy - 2, color::WHITE, 72);
            fb.blend_pixel(cx - 3, cy - 1, color::WHITE, 44);
        }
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

/// Computes pure-integer macOS Sequoia 7-zone window tiling + Center geometry inside `work`.
///
/// Zone codes:
/// - `0`: Left Half
/// - `1`: Right Half
/// - `2`: TopMaximize / Fill Screen
/// - `3`: Top-Left Quarter
/// - `4`: Top-Right Quarter
/// - `5`: Bottom-Left Quarter
/// - `6`: Bottom-Right Quarter
/// - `7`: Center
pub fn compute_tile_rect(zone: u8, work: (usize, usize, usize, usize)) -> (usize, usize, usize, usize) {
    let (wx, wy, ww, wh) = work;
    let pad = 6usize;
    let gap = 6usize;
    let half_w = (ww.saturating_sub(pad * 2 + gap) / 2).max(220.min(ww));
    let half_h = (wh.saturating_sub(pad * 2 + gap) / 2).max(140.min(wh));
    let full_h = wh.saturating_sub(pad * 2).max(140.min(wh));
    let right_x = wx + ww.saturating_sub(pad + half_w);
    let bottom_y = wy + wh.saturating_sub(pad + half_h);

    match zone {
        TILE_ZONE_LEFT => (wx + pad, wy + pad, half_w, full_h),
        TILE_ZONE_RIGHT => (right_x, wy + pad, half_w, full_h),
        TILE_ZONE_TOP_MAXIMIZE => {
            let mpad = 4usize;
            (
                wx + mpad,
                wy + mpad,
                ww.saturating_sub(mpad * 2).max(220.min(ww)),
                wh.saturating_sub(mpad * 2).max(140.min(wh)),
            )
        }
        TILE_ZONE_TOP_LEFT => (wx + pad, wy + pad, half_w, half_h),
        TILE_ZONE_TOP_RIGHT => (right_x, wy + pad, half_w, half_h),
        TILE_ZONE_BOTTOM_LEFT => (wx + pad, bottom_y, half_w, half_h),
        TILE_ZONE_BOTTOM_RIGHT => (right_x, bottom_y, half_w, half_h),
        _ => {
            let cw = ((ww * 74) / 100)
                .max(260.min(ww))
                .min(ww.saturating_sub(16).max(220.min(ww)));
            let ch = ((wh * 78) / 100)
                .max(180.min(wh))
                .min(wh.saturating_sub(16).max(140.min(wh)));
            let cx = wx + ww.saturating_sub(cw) / 2;
            let cy = wy + wh.saturating_sub(ch) / 2;
            (cx, cy, cw, ch)
        }
    }
}

/// Computes the clamped screen rectangle `(x, y, w, h)` for the green-button tile popover.
pub fn tile_popover_rect(
    anchor_x: usize,
    anchor_y: usize,
    screen_w: usize,
    screen_h: usize,
) -> (usize, usize, usize, usize) {
    let pw = TILE_POPOVER_W.min(screen_w.saturating_sub(12).max(96));
    let ph = TILE_POPOVER_COUNT * TILE_POPOVER_ITEM_H + TILE_POPOVER_PAD_Y * 2;
    let max_x = screen_w.saturating_sub(pw + 6);
    let max_y = screen_h.saturating_sub(ph + 6);
    let px = anchor_x.saturating_sub(24).clamp(6.min(max_x), max_x.max(6.min(max_x)));
    let py = anchor_y.saturating_add(6).clamp(6.min(max_y), max_y.max(6.min(max_y)));
    (px, py, pw, ph)
}

/// Hit-tests the green-button tile popover rows (`0=Left Half`, `1=Right Half`, `2=Fill Screen`,
/// `3=Center`, `4=Next Space`).
pub fn tile_popover_hit_test(
    anchor_x: usize,
    anchor_y: usize,
    screen_w: usize,
    screen_h: usize,
    mx: usize,
    my: usize,
) -> Option<usize> {
    let (px, py, pw, ph) = tile_popover_rect(anchor_x, anchor_y, screen_w, screen_h);
    if mx < px
        || mx >= px + pw
        || my < py + TILE_POPOVER_PAD_Y
        || my >= py + ph.saturating_sub(TILE_POPOVER_PAD_Y)
    {
        return None;
    }
    let idx = (my - (py + TILE_POPOVER_PAD_Y)) / TILE_POPOVER_ITEM_H;
    if idx < TILE_POPOVER_COUNT {
        Some(idx)
    } else {
        None
    }
}

/// Draws the frosted macOS Sequoia Liquid Glass tile popover beneath the green zoom button.
#[allow(clippy::too_many_arguments)]
pub fn draw_tile_popover_menu(
    fb: &mut Framebuffer,
    anchor_x: usize,
    anchor_y: usize,
    screen_w: usize,
    screen_h: usize,
    pal: ThemePalette,
    hovered: Option<usize>,
    zh: bool,
) {
    let (px, py, pw, ph) = tile_popover_rect(anchor_x, anchor_y, screen_w, screen_h);
    let is_light = pal.dock_bg.r > 180;
    fb.draw_soft_shadow(px, py, pw, ph, 11, 14, 6, 132);
    fb.draw_glass_panel(
        px,
        py,
        pw,
        ph,
        11,
        pal.dock_bg,
        if is_light { 226 } else { 210 },
        color::WHITE,
        if is_light { 144 } else { 82 },
        true,
    );

    let labels: [&str; TILE_POPOVER_COUNT] = if zh {
        ["左侧半屏", "右侧半屏", "铺满屏幕", "居中窗口", "移至下一空间"]
    } else {
        ["Left Half", "Right Half", "Fill Screen", "Center", "Next Space"]
    };

    let sep_col = if is_light {
        Color::rgb(126, 132, 146)
    } else {
        color::WHITE
    };

    for (i, &lbl) in labels.iter().enumerate() {
        let iy = py + TILE_POPOVER_PAD_Y + i * TILE_POPOVER_ITEM_H;
        if i == 4 {
            fb.fill_rect_alpha(
                px + 10,
                iy.saturating_sub(1),
                pw.saturating_sub(20),
                1,
                sep_col,
                if is_light { 46 } else { 32 },
            );
        }
        let is_hov = hovered == Some(i);
        if is_hov {
            fb.fill_rounded_rect_alpha(
                px + 5,
                iy + 1,
                pw.saturating_sub(10),
                TILE_POPOVER_ITEM_H.saturating_sub(2),
                7,
                pal.accent,
                222,
            );
        }
        let fg = if is_hov { color::WHITE } else { pal.text_primary };
        let fill_col = if is_hov { color::WHITE } else { pal.accent_bright };

        // Crisp 16x12 mini tiling wireframe preview icon
        let gx = px + 12;
        let gy = iy + 7;
        fb.draw_rounded_rect_outline_alpha(gx, gy, 16, 12, 3, fg, 195);
        match i {
            0 => {
                fb.fill_rounded_rect(gx + 2, gy + 2, 6, 8, 1, fill_col);
            }
            1 => {
                fb.fill_rounded_rect(gx + 8, gy + 2, 6, 8, 1, fill_col);
            }
            2 => {
                fb.fill_rounded_rect(gx + 2, gy + 2, 12, 8, 1, fill_col);
            }
            3 => {
                fb.fill_rounded_rect(gx + 4, gy + 3, 8, 6, 1, fill_col);
            }
            _ => {
                let ax = (gx + 5) as i64;
                let ay = (gy + 6) as i64;
                fb.draw_line_aa(ax, ay, ax + 6, ay, 10, fill_col, 235);
                fb.draw_line_aa(ax + 4, ay - 2, ax + 6, ay, 10, fill_col, 235);
                fb.draw_line_aa(ax + 4, ay + 2, ax + 6, ay, 10, fill_col, 235);
            }
        }

        crate::gfx::ttf::draw_str(
            fb,
            px + 34,
            iy + 6,
            lbl,
            12,
            fg,
            pw.saturating_sub(42),
        );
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
