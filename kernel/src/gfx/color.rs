use crate::boot_info::FramebufferInfo;

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Color {
    pub r: u8,
    pub g: u8,
    pub b: u8,
}

impl Color {
    pub const fn rgb(r: u8, g: u8, b: u8) -> Self {
        Self { r, g, b }
    }

    /// Packs this RGB color into a raw pixel integer matching the firmware framebuffer layout.
    pub fn pack(self, fb: &FramebufferInfo) -> u32 {
        pack_channel(self.r, fb.red_mask_size, fb.red_mask_shift)
            | pack_channel(self.g, fb.green_mask_size, fb.green_mask_shift)
            | pack_channel(self.b, fb.blue_mask_size, fb.blue_mask_shift)
    }

    /// Unpacks a raw firmware framebuffer pixel back into RGB channels using pure integer math.
    #[inline]
    pub fn unpack(raw: u32, fb: &FramebufferInfo) -> Self {
        Self {
            r: unpack_channel(raw, fb.red_mask_size, fb.red_mask_shift),
            g: unpack_channel(raw, fb.green_mask_size, fb.green_mask_shift),
            b: unpack_channel(raw, fb.blue_mask_size, fb.blue_mask_shift),
        }
    }

    /// Alpha-blends `self` (foreground) over `dst` (background) with `alpha` in `0..=255`.
    #[inline]
    pub const fn blend(self, dst: Color, alpha: u8) -> Color {
        if alpha == 0 {
            return dst;
        }
        if alpha == 255 {
            return self;
        }
        let a = alpha as u16;
        let inv = (255 - alpha) as u16;
        Color {
            r: (((self.r as u16) * a + (dst.r as u16) * inv + 127) / 255) as u8,
            g: (((self.g as u16) * a + (dst.g as u16) * inv + 127) / 255) as u8,
            b: (((self.b as u16) * a + (dst.b as u16) * inv + 127) / 255) as u8,
        }
    }

    /// Linearly interpolates from `self` (`t = 0`) to `other` (`t = 255`).
    #[inline]
    pub const fn lerp(self, other: Color, t: u8) -> Color {
        other.blend(self, t)
    }

    /// Lightens the color toward pure white by `amount` (`0..=255`).
    #[inline]
    pub const fn lighten(self, amount: u8) -> Color {
        WHITE.blend(self, amount)
    }

    /// Darkens the color toward pure black by `amount` (`0..=255`).
    #[inline]
    pub const fn darken(self, amount: u8) -> Color {
        BLACK.blend(self, amount)
    }
}

#[inline]
fn unpack_channel(raw: u32, mask_size: u8, mask_shift: u8) -> u8 {
    if mask_size == 0 || mask_shift >= 32 {
        return 0;
    }
    let shifted = raw >> (mask_shift as u32);
    if mask_size == 8 {
        (shifted & 0xFF) as u8
    } else if mask_size < 8 {
        let max_val = (1u32 << mask_size) - 1;
        let v = shifted & max_val;
        ((v * 255 + (max_val / 2)) / max_val) as u8
    } else {
        let capped = if mask_size >= 16 { 16 } else { mask_size };
        let max_val = (1u32 << capped) - 1;
        let v = shifted & max_val;
        ((v * 255 + (max_val / 2)) / max_val) as u8
    }
}

#[inline]
fn pack_channel(val: u8, mask_size: u8, mask_shift: u8) -> u32 {
    if mask_size == 0 || mask_shift >= 32 {
        return 0;
    }
    let scaled = if mask_size == 8 {
        val as u32
    } else if mask_size < 8 {
        let max_val = (1u32 << mask_size) - 1;
        ((val as u32) * max_val + 127) / 255
    } else {
        let capped = if mask_size >= 16 { 16 } else { mask_size };
        let max_val = (1u32 << capped) - 1;
        ((val as u32) * max_val + 127) / 255
    };
    scaled.checked_shl(mask_shift as u32).unwrap_or(0)
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct ThemePalette {
    pub desktop_top: Color,
    pub desktop_bottom: Color,
    pub accent: Color,
    pub accent_bright: Color,
    pub title_active: Color,
    pub title_inactive: Color,
    pub bar_bg: Color,
    pub bar_border: Color,
    pub dock_bg: Color,
    pub dock_border: Color,
    pub win_bg: Color,
    pub win_border: Color,
    pub win_border_active: Color,
    pub surface_alt: Color,
    pub text_primary: Color,
    pub text_muted: Color,
    pub term_bg: Color,
    pub shadow: Color,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Theme {
    Dark,
    Light,
    Ocean,
    Amber,
}

impl Theme {
    pub fn next(self) -> Self {
        match self {
            Self::Dark => Self::Light,
            Self::Light => Self::Ocean,
            Self::Ocean => Self::Amber,
            Self::Amber => Self::Dark,
        }
    }

    pub fn from_name(s: &str) -> Option<Self> {
        match s.trim() {
            "dark" | "sonoma" => Some(Self::Dark),
            "light" | "sequoia" => Some(Self::Light),
            "ocean" => Some(Self::Ocean),
            "amber" => Some(Self::Amber),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Dark => "Dark",
            Self::Light => "Light",
            Self::Ocean => "Ocean",
            Self::Amber => "Amber",
        }
    }

    pub fn palette(self) -> ThemePalette {
        match self {
            Self::Dark => ThemePalette {
                desktop_top: Color::rgb(20, 22, 34),
                desktop_bottom: Color::rgb(42, 34, 62),
                accent: Color::rgb(10, 132, 255),
                accent_bright: Color::rgb(64, 156, 255),
                title_active: Color::rgb(46, 48, 54),
                title_inactive: Color::rgb(35, 37, 42),
                bar_bg: Color::rgb(26, 28, 34),
                bar_border: Color::rgb(72, 75, 84),
                dock_bg: Color::rgb(32, 34, 42),
                dock_border: Color::rgb(112, 116, 128),
                win_bg: Color::rgb(30, 31, 36),
                win_border: Color::rgb(64, 66, 74),
                win_border_active: Color::rgb(108, 112, 126),
                surface_alt: Color::rgb(44, 46, 54),
                text_primary: Color::rgb(245, 245, 247),
                text_muted: Color::rgb(152, 152, 160),
                term_bg: Color::rgb(18, 20, 24),
                shadow: Color::rgb(0, 0, 0),
            },
            Self::Light => ThemePalette {
                desktop_top: Color::rgb(98, 154, 214),
                desktop_bottom: Color::rgb(186, 214, 242),
                accent: Color::rgb(0, 122, 255),
                accent_bright: Color::rgb(10, 108, 235),
                title_active: Color::rgb(238, 240, 244),
                title_inactive: Color::rgb(226, 228, 234),
                bar_bg: Color::rgb(242, 244, 248),
                bar_border: Color::rgb(194, 198, 208),
                dock_bg: Color::rgb(240, 242, 248),
                dock_border: Color::rgb(188, 194, 206),
                win_bg: Color::rgb(246, 247, 250),
                win_border: Color::rgb(200, 204, 212),
                win_border_active: Color::rgb(162, 170, 184),
                surface_alt: Color::rgb(232, 235, 242),
                text_primary: Color::rgb(28, 28, 30),
                text_muted: Color::rgb(108, 112, 122),
                term_bg: Color::rgb(22, 24, 30),
                shadow: Color::rgb(0, 0, 0),
            },
            Self::Ocean => ThemePalette {
                desktop_top: Color::rgb(8, 28, 44),
                desktop_bottom: Color::rgb(14, 68, 96),
                accent: Color::rgb(14, 165, 233),
                accent_bright: Color::rgb(56, 189, 248),
                title_active: Color::rgb(24, 54, 78),
                title_inactive: Color::rgb(18, 40, 58),
                bar_bg: Color::rgb(14, 32, 48),
                bar_border: Color::rgb(48, 94, 124),
                dock_bg: Color::rgb(18, 42, 64),
                dock_border: Color::rgb(68, 128, 162),
                win_bg: Color::rgb(18, 34, 48),
                win_border: Color::rgb(46, 82, 110),
                win_border_active: Color::rgb(78, 152, 196),
                surface_alt: Color::rgb(26, 48, 68),
                text_primary: Color::rgb(241, 245, 249),
                text_muted: Color::rgb(148, 174, 196),
                term_bg: Color::rgb(10, 18, 28),
                shadow: Color::rgb(0, 0, 0),
            },
            Self::Amber => ThemePalette {
                desktop_top: Color::rgb(34, 20, 14),
                desktop_bottom: Color::rgb(78, 44, 22),
                accent: Color::rgb(234, 138, 18),
                accent_bright: Color::rgb(251, 191, 36),
                title_active: Color::rgb(64, 44, 30),
                title_inactive: Color::rgb(48, 34, 24),
                bar_bg: Color::rgb(38, 26, 18),
                bar_border: Color::rgb(102, 70, 46),
                dock_bg: Color::rgb(48, 34, 24),
                dock_border: Color::rgb(138, 96, 62),
                win_bg: Color::rgb(34, 24, 18),
                win_border: Color::rgb(92, 64, 44),
                win_border_active: Color::rgb(176, 128, 76),
                surface_alt: Color::rgb(52, 36, 26),
                text_primary: Color::rgb(250, 245, 238),
                text_muted: Color::rgb(196, 168, 142),
                term_bg: Color::rgb(20, 14, 10),
                shadow: Color::rgb(0, 0, 0),
            },
        }
    }
}

#[allow(dead_code)]
pub const BLACK: Color = Color::rgb(0, 0, 0);
#[allow(dead_code)]
pub const WHITE: Color = Color::rgb(255, 255, 255);

// Modern dark-slate / indigo OS palette
#[allow(dead_code)]
pub const DESKTOP_TOP: Color = Color::rgb(13, 19, 36);
#[allow(dead_code)]
pub const DESKTOP_BOTTOM: Color = Color::rgb(31, 44, 82);

pub const TASKBAR_BG: Color = Color::rgb(15, 21, 38);
pub const TASKBAR_BORDER: Color = Color::rgb(52, 67, 99);
#[allow(dead_code)]
pub const TASKBAR_TAB_ACTIVE: Color = Color::rgb(42, 56, 92);
#[allow(dead_code)]
pub const TASKBAR_TAB_INACTIVE: Color = Color::rgb(24, 32, 54);

#[allow(dead_code)]
pub const ACCENT: Color = Color::rgb(99, 102, 241);
#[allow(dead_code)]
pub const ACCENT_BRIGHT: Color = Color::rgb(129, 140, 248);

#[allow(dead_code)]
pub const WIN_SHADOW: Color = Color::rgb(7, 10, 20);
#[allow(dead_code)]
pub const WIN_BG: Color = Color::rgb(22, 29, 46);
#[allow(dead_code)]
pub const WIN_BORDER: Color = Color::rgb(64, 79, 112);
#[allow(dead_code)]
pub const WIN_BORDER_ACTIVE: Color = Color::rgb(104, 122, 184);
#[allow(dead_code)]
pub const WIN_TITLE_ACTIVE: Color = Color::rgb(34, 45, 74);
#[allow(dead_code)]
pub const WIN_TITLE_INACTIVE: Color = Color::rgb(26, 34, 56);

pub const TEXT_PRIMARY: Color = Color::rgb(241, 245, 249);
pub const TEXT_MUTED: Color = Color::rgb(148, 163, 184);

#[allow(dead_code)]
pub const TERM_BG: Color = Color::rgb(10, 14, 24);
pub const TERM_GREEN: Color = Color::rgb(74, 222, 128);
pub const TERM_CYAN: Color = Color::rgb(56, 189, 248);
pub const TERM_AMBER: Color = Color::rgb(251, 191, 36);

pub const DOT_RED: Color = Color::rgb(255, 95, 86);
pub const DOT_YELLOW: Color = Color::rgb(255, 189, 46);
pub const DOT_GREEN: Color = Color::rgb(39, 201, 63);

pub const PROGRESS_BG: Color = Color::rgb(20, 22, 28);
pub const PROGRESS_BORDER: Color = Color::rgb(62, 66, 76);

pub const CURSOR_OUTLINE: Color = Color::rgb(255, 255, 255);
pub const CURSOR_FILL: Color = Color::rgb(16, 18, 22);
