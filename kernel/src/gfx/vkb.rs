//! Frosted-glass Apple iOS 18 / iPadOS 18 On-Screen Virtual Touch Keyboard (`vkb`)
//! with integrated Global Chinese Pinyin IME Candidate Bar (`中/EN`).
//!
//! Enables zero-hardware-keyboard English AND Chinese UTF-8 text entry on touchscreen phones
//! (Android Launcher / portrait iOS 18) and tablets (iPadOS 18), injecting real [`KeyEvent`]s
//! and committed Chinese phrases into Chrome, WMOS QQ, Terminal, TextEdit, Finder Rename,
//! Spotlight, and the Lock Screen.

use alloc::format;
use alloc::string::String;

use crate::drivers::keyboard::KeyEvent;
use crate::gfx::color::{self, Color, Theme, ThemePalette};
use crate::gfx::fb::Framebuffer;
use crate::gfx::ime::PinyinIme;
use crate::gfx::plugin::{self, UiPluginId, IOS_HOME_BAR_H};
use crate::gfx::{font, i18n};

/// Result of a pointer click against the on-screen virtual keyboard.
#[derive(Clone, PartialEq, Eq)]
pub enum VkbHit {
    Outside,
    Consumed,
    Hide,
    ToggleIme,
    Key(KeyEvent),
    CommitText(String),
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
const VKB_CAND_H: usize = 30;
const VKB_PAGE_SIZE: usize = 5;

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

    /// Computes the `(x, y, w, h)` bounding box of the keyboard (including the top Chinese IME strip when active).
    pub fn rect(
        &self,
        screen_w: usize,
        screen_h: usize,
        ui: UiPluginId,
        ime_bar: bool,
    ) -> (usize, usize, usize, usize) {
        let extra = if ime_bar { VKB_CAND_H } else { 0 };
        if ui == UiPluginId::Ios {
            let (vx, vy, vw, vh) = plugin::ios_viewport(screen_w, screen_h);
            let kh = (if vh >= 720 { 180usize } else { 152usize }) + extra;
            let ky = vy + vh.saturating_sub(IOS_HOME_BAR_H + kh + 4);
            (vx + 4, ky, vw.saturating_sub(8), kh)
        } else {
            let kw = 640usize.min(screen_w.saturating_sub(24));
            let kh = (if screen_h >= 680 { 180usize } else { 152usize }) + extra;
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
    pub fn reserved_ios_height(&self, screen_w: usize, screen_h: usize, ime_bar: bool) -> usize {
        if !self.visible {
            return 0;
        }
        let (_, _, _, kh) = self.rect(screen_w, screen_h, UiPluginId::Ios, ime_bar);
        kh + 8
    }

    #[allow(clippy::too_many_arguments)]
    pub fn render(
        &self,
        fb: &mut Framebuffer,
        screen_w: usize,
        screen_h: usize,
        ui: UiPluginId,
        theme: Theme,
        pal: ThemePalette,
        ime: &PinyinIme,
    ) {
        if !self.visible {
            return;
        }
        let ime_on = ime.is_enabled();
        let (kx, ky, kw, kh) = self.rect(screen_w, screen_h, ui, ime_on);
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
            if is_light { 228 } else { 222 },
            color::WHITE,
            if is_light { 165 } else { 82 },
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

        // Optional Top Chinese Pinyin Candidate Strip (iOS 18 style)
        let keys_top_y = if ime_on {
            let cy = ky + 5;
            let ch = VKB_CAND_H - 6;
            fb.fill_rounded_rect_alpha(
                kx + pad_x,
                cy,
                inner_w,
                ch,
                8,
                if is_light { color::WHITE } else { Color::rgb(12, 16, 26) },
                if is_light { 180 } else { 155 },
            );
            let py_tag = if ime.buffer().is_empty() {
                String::from(i18n::tr("Pinyin Ready", "拼音就绪"))
            } else {
                format!("拼:{}", ime.buffer())
            };
            let py_w = (font::text_width(&py_tag) + 14).clamp(64, 118);
            fb.fill_rounded_rect(kx + pad_x + 2, cy + 2, py_w, ch - 4, 6, pal.accent);
            fb.draw_str_centered(kx + pad_x + 2, cy + 7, py_w, &py_tag, color::WHITE, None);

            let nav_w = 24usize;
            let nav_right = kx + kw - pad_x - 2;
            let next_x = nav_right.saturating_sub(nav_w);
            let prev_x = next_x.saturating_sub(nav_w + 4);
            let (cands, has_prev, has_next) = ime.candidates_page(VKB_PAGE_SIZE);

            fb.fill_rounded_rect(
                prev_x,
                cy + 2,
                nav_w,
                ch - 4,
                5,
                if has_prev { mod_bg } else { Color::rgb(28, 32, 46) },
            );
            fb.draw_str_centered(
                prev_x,
                cy + 7,
                nav_w,
                "<",
                if has_prev { key_fg } else { pal.text_muted },
                None,
            );
            fb.fill_rounded_rect(
                next_x,
                cy + 2,
                nav_w,
                ch - 4,
                5,
                if has_next { mod_bg } else { Color::rgb(28, 32, 46) },
            );
            fb.draw_str_centered(
                next_x,
                cy + 7,
                nav_w,
                ">",
                if has_next { key_fg } else { pal.text_muted },
                None,
            );

            let cand_x0 = kx + pad_x + py_w + 8;
            let cand_avail = prev_x.saturating_sub(cand_x0 + 6);
            if !cands.is_empty() && cand_avail >= 48 {
                let slot_w = (cand_avail / VKB_PAGE_SIZE).max(36);
                for (i, word) in cands.iter().enumerate() {
                    let sx = cand_x0 + i * slot_w;
                    if sx + 28 > prev_x {
                        break;
                    }
                    let sw = slot_w.saturating_sub(4).min(prev_x.saturating_sub(sx + 2));
                    let chip_bg = if i == 0 {
                        Color::rgb(42, 110, 218)
                    } else {
                        mod_bg
                    };
                    fb.fill_rounded_rect(sx, cy + 2, sw, ch - 4, 6, chip_bg);
                    let lbl = format!("{}{}", i + 1, word);
                    fb.draw_str_centered(
                        sx,
                        cy + 7,
                        sw,
                        &lbl,
                        if i == 0 { color::WHITE } else { key_fg },
                        None,
                    );
                }
            } else if ime.buffer().is_empty() {
                fb.draw_str_clipped(
                    cand_x0 + 4,
                    cy + 7,
                    cand_avail,
                    i18n::tr("Type pinyin -> tap word or Space", "输入拼音字母 -> 点选词条或按空格上屏"),
                    pal.text_muted,
                    None,
                );
            }
            ky + VKB_CAND_H + 4
        } else {
            ky + pad_y
        };

        let keys_h = (ky + kh).saturating_sub(keys_top_y + pad_y);
        let row_h = (keys_h.saturating_sub(gap_y * 3)) / 4;

        let draw_key =
            |fb: &mut Framebuffer, x: usize, y: usize, w: usize, h: usize, bg: Color, fg: Color, lbl: &str| {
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
        let r0_y = keys_top_y;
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

        // Row 3: [123/ABC] [中/EN] [Space/空格] [.] [Return/回车] [Hide/收起]
        let r3_y = r2_y + row_h + gap_y;
        let sym_w = (inner_w * 14) / 100;
        let ime_w = (inner_w * 12) / 100;
        let dot_w = (inner_w * 9) / 100;
        let ret_w = (inner_w * 18) / 100;
        let hide_w = (inner_w * 11) / 100;
        let space_w = inner_w.saturating_sub(sym_w + ime_w + dot_w + ret_w + hide_w + gap_x * 5);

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
        draw_key(
            fb,
            x,
            r3_y,
            ime_w,
            row_h,
            if ime_on { Color::rgb(34, 197, 94) } else { mod_bg },
            if ime_on { color::WHITE } else { key_fg },
            if ime_on { "中" } else { "EN" },
        );
        x += ime_w + gap_x;
        draw_key(
            fb,
            x,
            r3_y,
            space_w,
            row_h,
            key_bg,
            key_fg,
            if ime_on && !ime.buffer().is_empty() {
                i18n::tr("commit", "上屏")
            } else {
                i18n::tr("space", "空格")
            },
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
        ime: &mut PinyinIme,
    ) -> VkbHit {
        if !self.visible {
            return VkbHit::Outside;
        }
        let ime_on = ime.is_enabled();
        let (kx, ky, kw, kh) = self.rect(screen_w, screen_h, ui, ime_on);
        if mx < kx || mx >= kx + kw || my < ky || my >= ky + kh {
            return VkbHit::Outside;
        }

        let pad_x = 8usize;
        let pad_y = 8usize;
        let gap_x = 5usize;
        let gap_y = 6usize;
        let inner_w = kw.saturating_sub(pad_x * 2);

        // Candidate strip hit test when Chinese IME is enabled
        if ime_on && my < ky + VKB_CAND_H + 2 {
            let py_tag = if ime.buffer().is_empty() {
                String::from(i18n::tr("Pinyin Ready", "拼音就绪"))
            } else {
                format!("拼:{}", ime.buffer())
            };
            let py_w = (font::text_width(&py_tag) + 14).clamp(64, 118);
            let nav_w = 24usize;
            let nav_right = kx + kw - pad_x - 2;
            let next_x = nav_right.saturating_sub(nav_w);
            let prev_x = next_x.saturating_sub(nav_w + 4);
            if mx >= prev_x && mx < prev_x + nav_w {
                ime.prev_page();
                return VkbHit::Consumed;
            }
            if mx >= next_x && mx < next_x + nav_w {
                ime.next_page(VKB_PAGE_SIZE);
                return VkbHit::Consumed;
            }
            let cand_x0 = kx + pad_x + py_w + 8;
            let cand_avail = prev_x.saturating_sub(cand_x0 + 6);
            if mx >= cand_x0 && mx < prev_x && cand_avail >= 48 {
                let slot_w = (cand_avail / VKB_PAGE_SIZE).max(36);
                let idx = (mx - cand_x0) / slot_w;
                if let Some(text) = ime.select_page_index(idx, VKB_PAGE_SIZE) {
                    return VkbHit::CommitText(text);
                }
            }
            return VkbHit::Consumed;
        }

        let keys_top_y = if ime_on { ky + VKB_CAND_H + 4 } else { ky + pad_y };
        let keys_h = (ky + kh).saturating_sub(keys_top_y + pad_y);
        let row_h = (keys_h.saturating_sub(gap_y * 3)) / 4;
        let k0_w = (inner_w.saturating_sub(gap_x * 9)) / 10;

        let r0_y = keys_top_y;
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
            let sym_w = (inner_w * 14) / 100;
            let ime_w = (inner_w * 12) / 100;
            let dot_w = (inner_w * 9) / 100;
            let ret_w = (inner_w * 18) / 100;
            let hide_w = (inner_w * 11) / 100;
            let space_w = inner_w.saturating_sub(sym_w + ime_w + dot_w + ret_w + hide_w + gap_x * 5);

            let mut x = kx + pad_x;
            if mx >= x && mx < x + sym_w {
                self.symbols = !self.symbols;
                return VkbHit::Consumed;
            }
            x += sym_w + gap_x;
            if mx >= x && mx < x + ime_w {
                return VkbHit::ToggleIme;
            }
            x += ime_w + gap_x;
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
