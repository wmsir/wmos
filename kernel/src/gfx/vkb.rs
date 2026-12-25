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
use crate::gfx::{i18n, ttf};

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

/// Interactive hover target inside the virtual keyboard surface.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum VkbHoverTarget {
    None,
    PrevPage,
    NextPage,
    Candidate(usize),
    Row0(usize),
    Row1(usize),
    Shift,
    Row2(usize),
    Backspace,
    Symbols,
    ToggleIme,
    Space,
    Dot,
    Return,
    Hide,
}

/// Interactive state for the Apple-style frosted virtual keyboard.
pub struct VirtualKeyboard {
    pub visible: bool,
    pub shift: bool,
    pub symbols: bool,
    hovered: VkbHoverTarget,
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
            hovered: VkbHoverTarget::None,
        }
    }

    pub fn set_visible(&mut self, open: bool) {
        self.visible = open;
        if !open {
            self.shift = false;
            self.hovered = VkbHoverTarget::None;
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

    fn hit_hover_target(
        &self,
        mx: usize,
        my: usize,
        screen_w: usize,
        screen_h: usize,
        ui: UiPluginId,
        ime_bar: bool,
    ) -> VkbHoverTarget {
        if !self.visible {
            return VkbHoverTarget::None;
        }
        let (kx, ky, kw, kh) = self.rect(screen_w, screen_h, ui, ime_bar);
        if kw < 240 || kh < 120 || mx < kx || mx >= kx + kw || my < ky || my >= ky + kh {
            return VkbHoverTarget::None;
        }

        let pad_x = 8usize;
        let pad_y = 8usize;
        let gap_x = 5usize;
        let gap_y = 6usize;
        let inner_w = kw.saturating_sub(pad_x * 2);

        if ime_bar && my < ky + VKB_CAND_H + 2 {
            let default_py = i18n::tr("Pinyin Ready", "拼音就绪");
            let py_w = (ttf::text_width_px(default_py, 12) + 16).clamp(68, 124);
            let nav_w = 24usize;
            let nav_right = kx + kw - pad_x - 2;
            let next_x = nav_right.saturating_sub(nav_w);
            let prev_x = next_x.saturating_sub(nav_w + 4);
            if mx >= prev_x && mx < prev_x + nav_w {
                return VkbHoverTarget::PrevPage;
            }
            if mx >= next_x && mx < next_x + nav_w {
                return VkbHoverTarget::NextPage;
            }
            let cand_x0 = kx + pad_x + py_w + 8;
            let cand_avail = prev_x.saturating_sub(cand_x0 + 6);
            if mx >= cand_x0 && mx < prev_x && cand_avail >= 48 {
                let slot_w = (cand_avail / VKB_PAGE_SIZE).max(36);
                let idx = (mx - cand_x0) / slot_w;
                if idx < VKB_PAGE_SIZE {
                    return VkbHoverTarget::Candidate(idx);
                }
            }
            return VkbHoverTarget::None;
        }

        let keys_top_y = if ime_bar { ky + VKB_CAND_H + 4 } else { ky + pad_y };
        let keys_h = (ky + kh).saturating_sub(keys_top_y + pad_y);
        let row_h = (keys_h.saturating_sub(gap_y * 3)) / 4;
        let k0_w = (inner_w.saturating_sub(gap_x * 9)) / 10;

        let r0_y = keys_top_y;
        let r1_y = r0_y + row_h + gap_y;
        let r2_y = r1_y + row_h + gap_y;
        let r3_y = r2_y + row_h + gap_y;

        if my >= r0_y && my < r0_y + row_h {
            let r0_total = k0_w * 10 + gap_x * 9;
            let r0_x0 = kx + pad_x + inner_w.saturating_sub(r0_total) / 2;
            for i in 0..10usize {
                let x0 = r0_x0 + i * (k0_w + gap_x);
                if mx >= x0 && mx < x0 + k0_w {
                    return VkbHoverTarget::Row0(i);
                }
            }
            return VkbHoverTarget::None;
        }

        if my >= r1_y && my < r1_y + row_h {
            let r1_total = k0_w * 9 + gap_x * 8;
            let r1_x0 = kx + pad_x + inner_w.saturating_sub(r1_total) / 2;
            for i in 0..9usize {
                let x0 = r1_x0 + i * (k0_w + gap_x);
                if mx >= x0 && mx < x0 + k0_w {
                    return VkbHoverTarget::Row1(i);
                }
            }
            return VkbHoverTarget::None;
        }

        if my >= r2_y && my < r2_y + row_h {
            let mid_total = k0_w * 7 + gap_x * 6;
            let side_w = (inner_w.saturating_sub(mid_total + gap_x * 2)) / 2;
            let shift_x = kx + pad_x;
            if mx >= shift_x && mx < shift_x + side_w {
                return VkbHoverTarget::Shift;
            }
            let mid_x0 = shift_x + side_w + gap_x;
            for i in 0..7usize {
                let x0 = mid_x0 + i * (k0_w + gap_x);
                if mx >= x0 && mx < x0 + k0_w {
                    return VkbHoverTarget::Row2(i);
                }
            }
            let bksp_x = mid_x0 + mid_total + gap_x;
            if mx >= bksp_x && mx < kx + kw - pad_x {
                return VkbHoverTarget::Backspace;
            }
            return VkbHoverTarget::None;
        }

        if my >= r3_y && my < r3_y + row_h {
            let sym_w = (inner_w * 14) / 100;
            let ime_w = (inner_w * 12) / 100;
            let dot_w = (inner_w * 9) / 100;
            let ret_w = (inner_w * 18) / 100;
            let hide_w = (inner_w * 11) / 100;
            let space_w = inner_w.saturating_sub(sym_w + ime_w + dot_w + ret_w + hide_w + gap_x * 5);

            let mut x = kx + pad_x;
            if mx >= x && mx < x + sym_w {
                return VkbHoverTarget::Symbols;
            }
            x += sym_w + gap_x;
            if mx >= x && mx < x + ime_w {
                return VkbHoverTarget::ToggleIme;
            }
            x += ime_w + gap_x;
            if mx >= x && mx < x + space_w {
                return VkbHoverTarget::Space;
            }
            x += space_w + gap_x;
            if mx >= x && mx < x + dot_w {
                return VkbHoverTarget::Dot;
            }
            x += dot_w + gap_x;
            if mx >= x && mx < x + ret_w {
                return VkbHoverTarget::Return;
            }
            x += ret_w + gap_x;
            if mx >= x && mx < kx + kw - pad_x {
                return VkbHoverTarget::Hide;
            }
        }

        VkbHoverTarget::None
    }

    #[allow(dead_code)]
    pub fn update_hover(
        &mut self,
        mx: usize,
        my: usize,
        screen_w: usize,
        screen_h: usize,
        ui: UiPluginId,
        ime_bar: bool,
    ) -> bool {
        let next = self.hit_hover_target(mx, my, screen_w, screen_h, ui, ime_bar);
        if next != self.hovered {
            self.hovered = next;
            true
        } else {
            false
        }
    }

    #[allow(dead_code)]
    pub fn clear_hover(&mut self) -> bool {
        if self.hovered != VkbHoverTarget::None {
            self.hovered = VkbHoverTarget::None;
            true
        } else {
            false
        }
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
        let has_ttf = ttf::info().is_some() || ttf::has_cjk_ttf();

        fb.draw_soft_shadow(kx, ky, kw, kh, 16, 12, 6, if is_light { 76 } else { 132 });
        fb.draw_glass_panel(
            kx,
            ky,
            kw,
            kh,
            16,
            if is_light {
                Color::rgb(220, 226, 238)
            } else {
                Color::rgb(22, 26, 38)
            },
            if is_light { 232 } else { 222 },
            color::WHITE,
            if is_light { 180 } else { 82 },
            true,
        );

        let key_bg = if is_light {
            Color::rgb(253, 254, 255)
        } else {
            Color::rgb(62, 68, 86)
        };
        let mod_bg = if is_light {
            Color::rgb(184, 192, 208)
        } else {
            Color::rgb(42, 48, 64)
        };
        let key_fg = if is_light {
            Color::rgb(20, 24, 34)
        } else {
            color::WHITE
        };
        let nav_disabled_bg = if is_light {
            Color::rgb(206, 212, 224)
        } else {
            Color::rgb(28, 32, 46)
        };
        let nav_disabled_fg = if is_light {
            Color::rgb(142, 150, 166)
        } else {
            pal.text_muted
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
                if is_light { 196 } else { 155 },
            );
            let py_tag = if ime.buffer().is_empty() {
                String::from(i18n::tr("Pinyin Ready", "拼音就绪"))
            } else {
                format!("拼:{}", ime.buffer())
            };
            let py_w = (ttf::text_width_px(&py_tag, 12) + 16).clamp(68, 124);
            fb.fill_rounded_rect(kx + pad_x + 2, cy + 2, py_w, ch - 4, 6, pal.accent);
            draw_vkb_centered_ttf(
                fb,
                kx + pad_x + 2,
                cy + 2,
                py_w,
                ch - 4,
                &py_tag,
                12,
                color::WHITE,
                has_ttf,
            );

            let nav_w = 24usize;
            let nav_right = kx + kw - pad_x - 2;
            let next_x = nav_right.saturating_sub(nav_w);
            let prev_x = next_x.saturating_sub(nav_w + 4);
            let (cands, has_prev, has_next) = ime.candidates_page(VKB_PAGE_SIZE);

            let prev_hov = self.hovered == VkbHoverTarget::PrevPage && has_prev;
            let prev_bg = if has_prev {
                if prev_hov {
                    if is_light { color::WHITE } else { mod_bg.lighten(24) }
                } else {
                    mod_bg
                }
            } else {
                nav_disabled_bg
            };
            fb.fill_rounded_rect(prev_x, cy + 2, nav_w, ch - 4, 5, prev_bg);
            draw_vkb_centered_ttf(
                fb,
                prev_x,
                cy + 2,
                nav_w,
                ch - 4,
                "<",
                12,
                if has_prev { key_fg } else { nav_disabled_fg },
                has_ttf,
            );

            let next_hov = self.hovered == VkbHoverTarget::NextPage && has_next;
            let next_bg = if has_next {
                if next_hov {
                    if is_light { color::WHITE } else { mod_bg.lighten(24) }
                } else {
                    mod_bg
                }
            } else {
                nav_disabled_bg
            };
            fb.fill_rounded_rect(next_x, cy + 2, nav_w, ch - 4, 5, next_bg);
            draw_vkb_centered_ttf(
                fb,
                next_x,
                cy + 2,
                nav_w,
                ch - 4,
                ">",
                12,
                if has_next { key_fg } else { nav_disabled_fg },
                has_ttf,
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
                    let hov = self.hovered == VkbHoverTarget::Candidate(i);
                    let chip_bg = if i == 0 {
                        if hov { pal.accent_bright } else { pal.accent }
                    } else if hov {
                        if is_light {
                            color::WHITE
                        } else {
                            mod_bg.lighten(26)
                        }
                    } else {
                        mod_bg
                    };
                    fb.fill_rounded_rect(sx, cy + 2, sw, ch - 4, 6, chip_bg);
                    if hov {
                        fb.draw_rounded_rect_outline_alpha(
                            sx,
                            cy + 2,
                            sw,
                            ch - 4,
                            6,
                            if i == 0 { color::WHITE } else { pal.accent },
                            120,
                        );
                    }
                    let lbl = format!("{}{}", i + 1, word);
                    draw_vkb_centered_ttf(
                        fb,
                        sx,
                        cy + 2,
                        sw,
                        ch - 4,
                        &lbl,
                        12,
                        if i == 0 { color::WHITE } else { key_fg },
                        has_ttf,
                    );
                }
            } else if ime.buffer().is_empty() {
                let hint = i18n::tr(
                    "Type pinyin -> tap word or Space",
                    "输入拼音字母 -> 点选词条或按空格上屏",
                );
                let hint_y = cy + if has_ttf { ch.saturating_sub(11) / 2 } else { 7 };
                ttf::draw_str(fb, cand_x0 + 4, hint_y, hint, 11, pal.text_muted, cand_avail);
            }
            ky + VKB_CAND_H + 4
        } else {
            ky + pad_y
        };

        let keys_h = (ky + kh).saturating_sub(keys_top_y + pad_y);
        let row_h = (keys_h.saturating_sub(gap_y * 3)) / 4;
        let char_px: u16 = if row_h >= 34 { 14 } else { 13 };
        let label_px: u16 = if row_h >= 34 { 12 } else { 11 };

        let draw_key_shell = |fb: &mut Framebuffer,
                              x: usize,
                              y: usize,
                              w: usize,
                              h: usize,
                              bg: Color,
                              is_accent: bool,
                              hovered: bool| {
            // Tactile bottom keycap bevel (soft cool-gray in Light mode, dark shadow in Dark mode)
            if is_light {
                fb.fill_rounded_rect_alpha(x, y + 1, w, h, 7, Color::rgb(154, 162, 176), 170);
            } else {
                fb.fill_rounded_rect_alpha(x, y + 1, w, h, 7, Color::rgb(6, 8, 14), 215);
            }
            let eff_bg = if hovered {
                if is_accent {
                    pal.accent_bright
                } else if is_light {
                    bg.blend(pal.accent, 22).lighten(10)
                } else {
                    bg.lighten(28)
                }
            } else {
                bg
            };
            let kh_face = h.saturating_sub(1);
            fb.fill_rounded_rect(x, y, w, kh_face, 7, eff_bg);
            if w > 14 {
                fb.fill_rect_alpha(
                    x + 6,
                    y + 1,
                    w.saturating_sub(12),
                    1,
                    color::WHITE,
                    if is_light {
                        if hovered { 230 } else { 180 }
                    } else if hovered {
                        78
                    } else {
                        34
                    },
                );
            }
            let (rim_col, rim_alpha) = if hovered {
                if is_accent {
                    (color::WHITE, 138u8)
                } else if is_light {
                    (pal.accent, 132u8)
                } else {
                    (color::WHITE, 112u8)
                }
            } else if is_light {
                (Color::rgb(176, 184, 200), 108u8)
            } else {
                (color::WHITE, 48u8)
            };
            fb.draw_rounded_rect_outline_alpha(x, y, w, kh_face, 7, rim_col, rim_alpha);
        };

        let draw_key = |fb: &mut Framebuffer,
                        x: usize,
                        y: usize,
                        w: usize,
                        h: usize,
                        bg: Color,
                        fg: Color,
                        lbl: &str,
                        px_sz: u16,
                        is_accent: bool,
                        hovered: bool| {
            draw_key_shell(fb, x, y, w, h, bg, is_accent, hovered);
            draw_vkb_centered_ttf(fb, x, y, w, h.saturating_sub(1), lbl, px_sz, fg, has_ttf);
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
            draw_key(
                fb,
                r0_x0 + i * (k0_w + gap_x),
                r0_y,
                k0_w,
                row_h,
                key_bg,
                key_fg,
                lbl,
                char_px,
                false,
                self.hovered == VkbHoverTarget::Row0(i),
            );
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
            draw_key(
                fb,
                r1_x0 + i * (k0_w + gap_x),
                r1_y,
                k0_w,
                row_h,
                key_bg,
                key_fg,
                lbl,
                char_px,
                false,
                self.hovered == VkbHoverTarget::Row1(i),
            );
        }

        // Row 2: [Shift ⇧] + 7 keys + [Backspace ⌫]
        let r2 = if self.symbols { &ROW2_SYM } else { &ROW2_ALPHA };
        let r2_y = r1_y + row_h + gap_y;
        let mid_total = k0_w * 7 + gap_x * 6;
        let side_w = (inner_w.saturating_sub(mid_total + gap_x * 2)) / 2;
        let shift_x = kx + pad_x;
        let shift_active = self.shift && !self.symbols;
        let shift_bg = if shift_active { pal.accent } else { mod_bg };
        let shift_fg = if shift_active { color::WHITE } else { key_fg };
        let shift_hov = self.hovered == VkbHoverTarget::Shift;
        if self.symbols {
            draw_key(
                fb,
                shift_x,
                r2_y,
                side_w,
                row_h,
                shift_bg,
                shift_fg,
                "#+",
                label_px,
                false,
                shift_hov,
            );
        } else {
            draw_key_shell(fb, shift_x, r2_y, side_w, row_h, shift_bg, shift_active, shift_hov);
            draw_shift_glyph(fb, shift_x, r2_y, side_w, row_h.saturating_sub(1), shift_fg);
        }

        let mid_x0 = shift_x + side_w + gap_x;
        for (i, &ch) in r2.iter().enumerate() {
            let shown = if !self.symbols && self.shift {
                ch.to_ascii_uppercase()
            } else {
                ch
            };
            let s = [shown];
            let lbl = core::str::from_utf8(&s).unwrap_or(" ");
            draw_key(
                fb,
                mid_x0 + i * (k0_w + gap_x),
                r2_y,
                k0_w,
                row_h,
                key_bg,
                key_fg,
                lbl,
                char_px,
                false,
                self.hovered == VkbHoverTarget::Row2(i),
            );
        }
        let bksp_x = mid_x0 + mid_total + gap_x;
        let bksp_w = (kx + kw - pad_x).saturating_sub(bksp_x);
        draw_key_shell(
            fb,
            bksp_x,
            r2_y,
            bksp_w,
            row_h,
            mod_bg,
            false,
            self.hovered == VkbHoverTarget::Backspace,
        );
        draw_backspace_glyph(fb, bksp_x, r2_y, bksp_w, row_h.saturating_sub(1), key_fg);

        // Row 3: [123/ABC] [中/EN] [Space/空格] [.] [Return ↵] [Hide ⌨⌄]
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
            label_px,
            self.symbols,
            self.hovered == VkbHoverTarget::Symbols,
        );
        x += sym_w + gap_x;
        draw_key(
            fb,
            x,
            r3_y,
            ime_w,
            row_h,
            if ime_on { pal.accent } else { mod_bg },
            if ime_on { color::WHITE } else { key_fg },
            if ime_on { "中" } else { "EN" },
            label_px,
            ime_on,
            self.hovered == VkbHoverTarget::ToggleIme,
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
            label_px,
            false,
            self.hovered == VkbHoverTarget::Space,
        );
        x += space_w + gap_x;
        draw_key(
            fb,
            x,
            r3_y,
            dot_w,
            row_h,
            key_bg,
            key_fg,
            ".",
            char_px,
            false,
            self.hovered == VkbHoverTarget::Dot,
        );
        x += dot_w + gap_x;
        draw_key_shell(
            fb,
            x,
            r3_y,
            ret_w,
            row_h,
            pal.accent,
            true,
            self.hovered == VkbHoverTarget::Return,
        );
        draw_return_glyph(fb, x, r3_y, ret_w, row_h.saturating_sub(1), color::WHITE);
        x += ret_w + gap_x;
        let rem_w = (kx + kw - pad_x).saturating_sub(x);
        draw_key_shell(
            fb,
            x,
            r3_y,
            rem_w,
            row_h,
            mod_bg,
            false,
            self.hovered == VkbHoverTarget::Hide,
        );
        draw_hide_kbd_glyph(fb, x, r3_y, rem_w, row_h.saturating_sub(1), key_fg);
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
            let py_w = (ttf::text_width_px(&py_tag, 12) + 16).clamp(68, 124);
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

#[allow(clippy::too_many_arguments)]
fn draw_vkb_centered_ttf(
    fb: &mut Framebuffer,
    x: usize,
    y: usize,
    w: usize,
    h: usize,
    lbl: &str,
    px_sz: u16,
    fg: Color,
    has_ttf: bool,
) {
    let max_w = w.saturating_sub(4);
    let tw = ttf::text_width_px(lbl, px_sz).min(max_w);
    let tx = x + w.saturating_sub(tw) / 2;
    let ty = y + if has_ttf {
        h.saturating_sub(px_sz as usize) / 2
    } else {
        h.saturating_sub(8) / 2
    };
    ttf::draw_str(fb, tx, ty, lbl, px_sz, fg, max_w.max(8));
}

/// Crisp Apple-style upward Shift arrow (`⇧`) rendered with anti-aliased vector strokes.
fn draw_shift_glyph(fb: &mut Framebuffer, x: usize, y: usize, w: usize, h: usize, col: Color) {
    let cx = (x + w / 2) as i64;
    let cy = (y + h / 2) as i64;
    let s = (h / 5).clamp(4, 6) as i64;
    let stem = (s / 2).max(2);
    let st = 13i64;
    fb.draw_line_aa(cx, cy - s, cx - s - 1, cy, st, col, 248);
    fb.draw_line_aa(cx, cy - s, cx + s + 1, cy, st, col, 248);
    fb.draw_line_aa(cx - s - 1, cy, cx - stem, cy, st, col, 248);
    fb.draw_line_aa(cx + stem, cy, cx + s + 1, cy, st, col, 248);
    fb.draw_line_aa(cx - stem, cy, cx - stem, cy + s, st, col, 248);
    fb.draw_line_aa(cx + stem, cy, cx + stem, cy + s, st, col, 248);
    fb.draw_line_aa(cx - stem, cy + s, cx + stem, cy + s, st, col, 248);
}

/// Crisp Apple-style Backspace (`⌫`) outlined chevron pentagon + inner `×` using AA vector strokes.
fn draw_backspace_glyph(fb: &mut Framebuffer, x: usize, y: usize, w: usize, h: usize, col: Color) {
    let cx = (x + w / 2) as i64;
    let cy = (y + h / 2) as i64;
    let hw = (h / 3).clamp(6, 9) as i64;
    let hh = (h / 5).clamp(4, 6) as i64;
    let st = 12i64;
    fb.draw_line_aa(cx - hw, cy, cx - hw + hh, cy - hh, st, col, 248);
    fb.draw_line_aa(cx - hw, cy, cx - hw + hh, cy + hh, st, col, 248);
    fb.draw_line_aa(cx - hw + hh, cy - hh, cx + hw, cy - hh, st, col, 248);
    fb.draw_line_aa(cx - hw + hh, cy + hh, cx + hw, cy + hh, st, col, 248);
    fb.draw_line_aa(cx + hw, cy - hh, cx + hw, cy + hh, st, col, 248);
    let ix = cx + 2;
    let xr = (hh - 2).max(2);
    fb.draw_line_aa(ix - xr, cy - xr, ix + xr, cy + xr, st, col, 248);
    fb.draw_line_aa(ix - xr, cy + xr, ix + xr, cy - xr, st, col, 248);
}

/// Crisp Apple-style Return arrow (`↵`) rendered with anti-aliased vector strokes.
fn draw_return_glyph(fb: &mut Framebuffer, x: usize, y: usize, w: usize, h: usize, col: Color) {
    let cx = (x + w / 2) as i64;
    let cy = (y + h / 2) as i64;
    let hw = (h / 3).clamp(6, 9) as i64;
    let hh = (h / 5).clamp(4, 5) as i64;
    let st = 14i64;
    fb.draw_line_aa(cx + hw, cy - hh, cx + hw, cy + 2, st, col, 252);
    fb.draw_line_aa(cx + hw, cy + 2, cx - hw + 1, cy + 2, st, col, 252);
    fb.draw_line_aa(cx - hw + 1, cy + 2, cx - hw + 5, cy - 2, st, col, 252);
    fb.draw_line_aa(cx - hw + 1, cy + 2, cx - hw + 5, cy + 6, st, col, 252);
}

/// Crisp Apple iPadOS-style Dismiss/Hide Keyboard icon (mini keyboard outline + downward chevron).
fn draw_hide_kbd_glyph(fb: &mut Framebuffer, x: usize, y: usize, w: usize, h: usize, col: Color) {
    let cx = (x + w / 2) as i64;
    let cy = (y + h / 2) as i64;
    let kw_i = 16usize.min(w.saturating_sub(10));
    let kh_i = 9usize;
    let kx0 = (x + w / 2).saturating_sub(kw_i / 2);
    let ky0 = (y + h / 2).saturating_sub(7);
    fb.draw_rounded_rect_outline_alpha(kx0, ky0, kw_i, kh_i, 2, col, 238);
    if kw_i >= 12 {
        for dx in (3..kw_i.saturating_sub(3)).step_by(3) {
            fb.fill_rect_alpha(kx0 + dx, ky0 + 2, 2, 2, col, 200);
        }
        fb.fill_rect_alpha(kx0 + 4, ky0 + 5, kw_i.saturating_sub(8), 2, col, 200);
    }
    let st = 12i64;
    fb.draw_line_aa(cx - 4, cy + 4, cx, cy + 7, st, col, 244);
    fb.draw_line_aa(cx, cy + 7, cx + 4, cy + 4, st, col, 244);
}

/// Self-test for WMOS v78.0.0 Input & OOBE polish: verifies `VirtualKeyboard::update_hover` /
/// `clear_hover` state transitions and `oobe::OobeState` bilingual `zh-CN`/`en-US` step titles.
#[allow(dead_code)]
pub fn input_oobe_v68_selftest() -> bool {
    let mut vkb = VirtualKeyboard::new();
    // Hidden keyboard must not capture hover
    if vkb.update_hover(640, 700, 1280, 800, UiPluginId::MacOs, true) || vkb.clear_hover() {
        return false;
    }

    vkb.visible = true;
    let (kx, ky, kw, kh) = vkb.rect(1280, 800, UiPluginId::MacOs, true);
    let key_x = kx + kw / 2;
    let key_y = ky + kh.saturating_sub(22);

    // 1. Entering a valid key triggers hover dirty flag; repeating exact coords is idempotent
    if !vkb.update_hover(key_x, key_y, 1280, 800, UiPluginId::MacOs, true) {
        return false;
    }
    if vkb.update_hover(key_x, key_y, 1280, 800, UiPluginId::MacOs, true) {
        return false;
    }

    // 2. Moving to a distinct key on Row 0 updates hover cleanly
    let row0_x = kx + 28;
    let row0_y = ky + VKB_CAND_H + 14;
    if !vkb.update_hover(row0_x, row0_y, 1280, 800, UiPluginId::MacOs, true) {
        return false;
    }

    // 3. Moving outside keyboard clears hover; explicit clear_hover() clears & stays idempotent
    if !vkb.update_hover(kx.saturating_sub(12), ky.saturating_sub(12), 1280, 800, UiPluginId::MacOs, true) {
        return false;
    }
    if vkb.clear_hover() {
        return false;
    }
    if !vkb.update_hover(key_x, key_y, 1280, 800, UiPluginId::MacOs, true) {
        return false;
    }
    if !vkb.clear_hover() || vkb.clear_hover() {
        return false;
    }

    // 4. Verify OOBE bilingual zh-CN / en-US localization across all 6 steps
    let mut oobe = crate::gfx::oobe::OobeState::new();
    oobe.set_locale("zh_CN.UTF-8");
    if !oobe.is_zh() {
        return false;
    }
    for &step in &crate::gfx::oobe::OobeStep::ALL {
        let zh_title = step.title_localized(true);
        let en_title = step.title_localized(false);
        let zh_sub = step.subtitle_localized(true);
        let en_sub = step.subtitle_localized(false);
        if zh_title.is_empty()
            || en_title.is_empty()
            || zh_title == en_title
            || zh_sub.is_empty()
            || en_sub.is_empty()
            || zh_sub == en_sub
        {
            return false;
        }
    }
    if oobe.active_title() != crate::gfx::oobe::OobeStep::Welcome.title_localized(true) {
        return false;
    }
    oobe.set_locale("en_US.UTF-8");
    if oobe.is_zh() || oobe.active_title() != crate::gfx::oobe::OobeStep::Welcome.title() {
        return false;
    }

    crate::serial_println!("[wmos] input_oobe_v68 selftest ok vkb_hover=ok oobe_i18n=ok");
    true
}
