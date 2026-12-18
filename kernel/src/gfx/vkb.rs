//! Frosted-glass Apple iOS 18 / iPadOS 18 On-Screen Virtual Touch Keyboard (`vkb`).
//!
//! Enables zero-hardware-keyboard text entry on touchscreen phones (Android Launcher / portrait iOS 18)
//! and tablets (iPadOS 18), injecting real [`KeyEvent`]s into Chrome, QQ, Terminal, TextEdit,
//! Spotlight, and the Lock Screen.

use crate::drivers::keyboard::KeyEvent;
use crate::gfx::color::{self, Color, Theme, ThemePalette};
use crate::gfx::fb::Framebuffer;
use crate::gfx::i18n;
use crate::gfx::plugin::{self, UiPluginId, IOS_HOME_BAR_H};

/// Result of a pointer click against the on-screen virtual keyboard.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum VkbHit {
    Outside,
    Consumed,
    Hide,
    Key(KeyEvent),
}

/// Interactive state for the Apple-style frosted virtual keyboard.
pub struct VirtualKeyboard {
    pub visible: bool,
    pub shift: bool,
    pub symbols: bool,
}

const ROW0_ALPHA: [u8; 10] = *b"qwertyuiop";
const ROW0_SYM: [u8; 10] = *b"1234567890";
const ROW1_ALPHA: [u8; 9] = *b"asdfghjkl";
const ROW1_SYM: [u8; 9] = *b"-/:;()$&@";
const ROW2_ALPHA: [u8; 7] = *b"zxcvbnm";
const ROW2_SYM: [u8; 7] = *b"_=.,?!'";

impl VirtualKeyboard {
    pub const fn new() -> Self {
        Self {
            visible: false,
            shift: false,
            symbols: false,
        }
    }

    pub fn set_visible(&mut self, open: bool) {
        self.visible = open;
        if !open {
            self.shift = false;
        }
        crate::serial_println!("[wmos] vkb open={}", open);
    }

    pub fn toggle(&mut self) -> bool {
        let next = !self.visible;
        self.set_visible(next);
        next
    }

    /// Computes the `(x, y, w, h)` bounding box of the keyboard for the current display & Apple shell.
    pub fn rect(&self, screen_w: usize, screen_h: usize, ui: UiPluginId) -> (usize, usize, usize, usize) {
        if ui == UiPluginId::Ios {
            let (vx, vy, vw, vh) = plugin::ios_viewport(screen_w, screen_h);
            let kh = if vh >= 720 { 184usize } else { 156usize };
            let ky = vy + vh.saturating_sub(IOS_HOME_BAR_H + kh + 4);
            (vx + 4, ky, vw.saturating_sub(8), kh)
        } else {
            let kw = 640usize.min(screen_w.saturating_sub(24));
            let kh = if screen_h >= 680 { 184usize } else { 156usize };
            let kx = screen_w.saturating_sub(kw) / 2;
            let bottom_pad = match ui {
                UiPluginId::IpadOs => plugin::IPADOS_DOCK_AREA_H + 8,
                UiPluginId::MacOs => plugin::MACOS_DOCK_AREA_H + 8,
                UiPluginId::Classic => plugin::CLASSIC_TASKBAR_H + 8,
                _ => 28,
            };
            let ky = screen_h.saturating_sub(kh + bottom_pad);
            (kx, ky, kw, kh)
        }
    }

    /// Returns the height reservation needed above the keyboard when open in iOS single-app mode.
    pub fn reserved_ios_height(&self, screen_w: usize, screen_h: usize) -> usize {
        if !self.visible {
            return 0;
        }
        let (_, _, _, kh) = self.rect(screen_w, screen_h, UiPluginId::Ios);
        kh + 8
    }

    pub fn render(
        &self,
        fb: &mut Framebuffer,
        screen_w: usize,
        screen_h: usize,
        ui: UiPluginId,
        theme: Theme,
        pal: ThemePalette,
    ) {
        if !self.visible {
            return;
        }
        let (kx, ky, kw, kh) = self.rect(screen_w, screen_h, ui);
        if kw < 240 || kh < 120 {
            return;
        }
        let is_light = theme == Theme::Light;

        fb.draw_soft_shadow(kx, ky, kw, kh, 16, 12, 6, 132);
        fb.draw_glass_panel(
            kx,
            ky,
            kw,
            kh,
            16,
            if is_light {
                Color::rgb(218, 224, 236)
            } else {
                Color::rgb(22, 26, 38)
            },
            if is_light { 226 } else { 218 },
            color::WHITE,
            if is_light { 165 } else { 78 },
            true,
        );

        let key_bg = if is_light {
            Color::rgb(252, 253, 255)
        } else {
            Color::rgb(58, 64, 82)
        };
        let mod_bg = if is_light {
            Color::rgb(176, 184, 200)
        } else {
            Color::rgb(40, 46, 62)
        };
        let key_fg = if is_light {
            Color::rgb(20, 24, 34)
        } else {
            color::WHITE
        };

        let pad_x = 8usize;
        let pad_y = 8usize;
        let gap_x = 5usize;
        let gap_y = 6usize;
        let inner_w = kw.saturating_sub(pad_x * 2);
        let row_h = (kh.saturating_sub(pad_y * 2 + gap_y * 3)) / 4;

        let draw_key = |fb: &mut Framebuffer, x: usize, y: usize, w: usize, h: usize, bg: Color, fg: Color, lbl: &str| {
            fb.fill_rounded_rect(x, y + 1, w, h, 7, Color::rgb(6, 8, 14));
            fb.fill_rounded_rect(x, y, w, h.saturating_sub(1), 7, bg);
            fb.draw_rounded_rect_outline_alpha(x, y, w, h.saturating_sub(1), 7, color::WHITE, 48);
            let ty = y + h.saturating_sub(10) / 2;
            fb.draw_str_centered(x, ty, w, lbl, fg, None);
        };

        // Row 0: 10 keys
        let r0 = if self.symbols { &ROW0_SYM } else { &ROW0_ALPHA };
        let k0_w = (inner_w.saturating_sub(gap_x * 9)) / 10;
        let r0_total = k0_w * 10 + gap_x * 9;
        let r0_x0 = kx + pad_x + inner_w.saturating_sub(r0_total) / 2;
        let r0_y = ky + pad_y;
        for (i, &ch) in r0.iter().enumerate() {
            let shown = if !self.symbols && self.shift {
                ch.to_ascii_uppercase()
            } else {
                ch
            };
            let s = [shown];
            let lbl = core::str::from_utf8(&s).unwrap_or(" ");
            draw_key(fb, r0_x0 + i * (k0_w + gap_x), r0_y, k0_w, row_h, key_bg, key_fg, lbl);
        }

        // Row 1: 9 centered keys
        let r1 = if self.symbols { &ROW1_SYM } else { &ROW1_ALPHA };
        let r1_total = k0_w * 9 + gap_x * 8;
        let r1_x0 = kx + pad_x + inner_w.saturating_sub(r1_total) / 2;
        let r1_y = r0_y + row_h + gap_y;
        for (i, &ch) in r1.iter().enumerate() {
            let shown = if !self.symbols && self.shift {
                ch.to_ascii_uppercase()
            } else {
                ch
            };
            let s = [shown];
            let lbl = core::str::from_utf8(&s).unwrap_or(" ");
            draw_key(fb, r1_x0 + i * (k0_w + gap_x), r1_y, k0_w, row_h, key_bg, key_fg, lbl);
        }

        // Row 2: [Shift] + 7 keys + [Backspace]
        let r2 = if self.symbols { &ROW2_SYM } else { &ROW2_ALPHA };
        let r2_y = r1_y + row_h + gap_y;
        let mid_total = k0_w * 7 + gap_x * 6;
        let side_w = (inner_w.saturating_sub(mid_total + gap_x * 2)) / 2;
        let shift_x = kx + pad_x;
        let shift_bg = if self.shift && !self.symbols {
            pal.accent
        } else {
            mod_bg
        };
        let shift_fg = if self.shift && !self.symbols {
            color::WHITE
        } else {
            key_fg
        };
        draw_key(
            fb,
            shift_x,
            r2_y,
            side_w,
            row_h,
            shift_bg,
            shift_fg,
            if self.symbols { "#+" } else { "Shift" },
        );
        let mid_x0 = shift_x + side_w + gap_x;
        for (i, &ch) in r2.iter().enumerate() {
            let shown = if !self.symbols && self.shift {
                ch.to_ascii_uppercase()
            } else {
                ch
            };
            let s = [shown];
            let lbl = core::str::from_utf8(&s).unwrap_or(" ");
            draw_key(fb, mid_x0 + i * (k0_w + gap_x), r2_y, k0_w, row_h, key_bg, key_fg, lbl);
        }
        let bksp_x = mid_x0 + mid_total + gap_x;
        let bksp_w = (kx + kw - pad_x).saturating_sub(bksp_x);
        draw_key(fb, bksp_x, r2_y, bksp_w, row_h, mod_bg, key_fg, "Del");

        // Row 3: [123/ABC] [/] [Space] [.] [Return] [Hide]
        let r3_y = r2_y + row_h + gap_y;
        let sym_w = (inner_w * 15) / 100;
        let slash_w = (inner_w * 9) / 100;
        let dot_w = (inner_w * 9) / 100;
        let ret_w = (inner_w * 19) / 100;
        let hide_w = (inner_w * 11) / 100;
        let space_w = inner_w.saturating_sub(sym_w + slash_w + dot_w + ret_w + hide_w + gap_x * 5);

        let mut x = kx + pad_x;
        draw_key(
            fb,
            x,
            r3_y,
            sym_w,
            row_h,
            if self.symbols { pal.accent } else { mod_bg },
            if self.symbols { color::WHITE } else { key_fg },
            if self.symbols { "ABC" } else { "123" },
        );
        x += sym_w + gap_x;
        draw_key(fb, x, r3_y, slash_w, row_h, key_bg, key_fg, "/");
        x += slash_w + gap_x;
        draw_key(
            fb,
            x,
            r3_y,
            space_w,
            row_h,
            key_bg,
            key_fg,
            i18n::tr("space", "空格"),
        );
        x += space_w + gap_x;
        draw_key(fb, x, r3_y, dot_w, row_h, key_bg, key_fg, ".");
        x += dot_w + gap_x;
        draw_key(
            fb,
            x,
            r3_y,
            ret_w,
            row_h,
            pal.accent,
            color::WHITE,
            i18n::tr("Return", "回车"),
        );
        x += ret_w + gap_x;
        let rem_w = (kx + kw - pad_x).saturating_sub(x);
        draw_key(
            fb,
            x,
            r3_y,
            rem_w,
            row_h,
            mod_bg,
            key_fg,
            i18n::tr("Hide", "收起"),
        );
    }

    pub fn handle_click(
        &mut self,
        mx: usize,
        my: usize,
        screen_w: usize,
        screen_h: usize,
        ui: UiPluginId,
    ) -> VkbHit {
        if !self.visible {
            return VkbHit::Outside;
        }
        let (kx, ky, kw, kh) = self.rect(screen_w, screen_h, ui);
        if mx < kx || mx >= kx + kw || my < ky || my >= ky + kh {
            return VkbHit::Outside;
        }

        let pad_x = 8usize;
        let pad_y = 8usize;
        let gap_x = 5usize;
        let gap_y = 6usize;
        let inner_w = kw.saturating_sub(pad_x * 2);
        let row_h = (kh.saturating_sub(pad_y * 2 + gap_y * 3)) / 4;
        let k0_w = (inner_w.saturating_sub(gap_x * 9)) / 10;

        let r0_y = ky + pad_y;
        let r1_y = r0_y + row_h + gap_y;
        let r2_y = r1_y + row_h + gap_y;
        let r3_y = r2_y + row_h + gap_y;

        // Row 0
        if my >= r0_y && my < r0_y + row_h {
            let r0 = if self.symbols { &ROW0_SYM } else { &ROW0_ALPHA };
            let r0_total = k0_w * 10 + gap_x * 9;
            let r0_x0 = kx + pad_x + inner_w.saturating_sub(r0_total) / 2;
            for (i, &ch) in r0.iter().enumerate() {
                let x0 = r0_x0 + i * (k0_w + gap_x);
                if mx >= x0 && mx < x0 + k0_w {
                    let out = if !self.symbols && self.shift {
                        self.shift = false;
                        ch.to_ascii_uppercase()
                    } else {
                        ch
                    };
                    crate::serial_println!("[wmos] vkb key ok");
                    return VkbHit::Key(KeyEvent::Char(out));
                }
            }
            return VkbHit::Consumed;
        }

        // Row 1
        if my >= r1_y && my < r1_y + row_h {
            let r1 = if self.symbols { &ROW1_SYM } else { &ROW1_ALPHA };
            let r1_total = k0_w * 9 + gap_x * 8;
            let r1_x0 = kx + pad_x + inner_w.saturating_sub(r1_total) / 2;
            for (i, &ch) in r1.iter().enumerate() {
                let x0 = r1_x0 + i * (k0_w + gap_x);
                if mx >= x0 && mx < x0 + k0_w {
                    let out = if !self.symbols && self.shift {
                        self.shift = false;
                        ch.to_ascii_uppercase()
                    } else {
                        ch
                    };
                    crate::serial_println!("[wmos] vkb key ok");
                    return VkbHit::Key(KeyEvent::Char(out));
                }
            }
            return VkbHit::Consumed;
        }

        // Row 2
        if my >= r2_y && my < r2_y + row_h {
            let r2 = if self.symbols { &ROW2_SYM } else { &ROW2_ALPHA };
            let mid_total = k0_w * 7 + gap_x * 6;
            let side_w = (inner_w.saturating_sub(mid_total + gap_x * 2)) / 2;
            let shift_x = kx + pad_x;
            if mx >= shift_x && mx < shift_x + side_w {
                if !self.symbols {
                    self.shift = !self.shift;
                }
                return VkbHit::Consumed;
            }
            let mid_x0 = shift_x + side_w + gap_x;
            for (i, &ch) in r2.iter().enumerate() {
                let x0 = mid_x0 + i * (k0_w + gap_x);
                if mx >= x0 && mx < x0 + k0_w {
                    let out = if !self.symbols && self.shift {
                        self.shift = false;
                        ch.to_ascii_uppercase()
                    } else {
                        ch
                    };
                    crate::serial_println!("[wmos] vkb key ok");
                    return VkbHit::Key(KeyEvent::Char(out));
                }
            }
            let bksp_x = mid_x0 + mid_total + gap_x;
            if mx >= bksp_x {
                return VkbHit::Key(KeyEvent::Backspace);
            }
            return VkbHit::Consumed;
        }

        // Row 3
        if my >= r3_y && my < r3_y + row_h {
            let sym_w = (inner_w * 15) / 100;
            let slash_w = (inner_w * 9) / 100;
            let dot_w = (inner_w * 9) / 100;
            let ret_w = (inner_w * 19) / 100;
            let hide_w = (inner_w * 11) / 100;
            let space_w = inner_w.saturating_sub(sym_w + slash_w + dot_w + ret_w + hide_w + gap_x * 5);

            let mut x = kx + pad_x;
            if mx >= x && mx < x + sym_w {
                self.symbols = !self.symbols;
                return VkbHit::Consumed;
            }
            x += sym_w + gap_x;
            if mx >= x && mx < x + slash_w {
                return VkbHit::Key(KeyEvent::Char(b'/'));
            }
            x += slash_w + gap_x;
            if mx >= x && mx < x + space_w {
                return VkbHit::Key(KeyEvent::Char(b' '));
            }
            x += space_w + gap_x;
            if mx >= x && mx < x + dot_w {
                return VkbHit::Key(KeyEvent::Char(b'.'));
            }
            x += dot_w + gap_x;
            if mx >= x && mx < x + ret_w {
                return VkbHit::Key(KeyEvent::Enter);
            }
            x += ret_w + gap_x;
            if mx >= x {
                self.set_visible(false);
                return VkbHit::Hide;
            }
        }

        VkbHit::Consumed
    }
}
