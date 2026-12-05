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
                desktop_top: Color::rgb(17, 25, 48),
                desktop_bottom: Color::rgb(46, 36, 78),
                accent: Color::rgb(59, 130, 246),
                accent_bright: Color::rgb(96, 165, 250),
                title_active: Color::rgb(44, 52, 72),
                title_inactive: Color::rgb(32, 38, 54),
                bar_bg: Color::rgb(22, 27, 42),
                bar_border: Color::rgb(58, 70, 96),
                dock_bg: Color::rgb(28, 34, 52),
                dock_border: Color::rgb(82, 98, 134),
                win_bg: Color::rgb(26, 32, 46),
                win_border: Color::rgb(62, 74, 102),
                win_border_active: Color::rgb(96, 165, 250),
                surface_alt: Color::rgb(36, 44, 62),
                text_primary: Color::rgb(241, 245, 249),
                text_muted: Color::rgb(156, 168, 190),
                term_bg: Color::rgb(14, 18, 28),
                shadow: Color::rgb(8, 10, 18),
            },
            Self::Light => ThemePalette {
                desktop_top: Color::rgb(98, 154, 214),
                desktop_bottom: Color::rgb(186, 214, 242),
                accent: Color::rgb(10, 132, 255),
                accent_bright: Color::rgb(0, 102, 220),
                title_active: Color::rgb(232, 236, 242),
                title_inactive: Color::rgb(218, 223, 230),
                bar_bg: Color::rgb(238, 241, 246),
                bar_border: Color::rgb(190, 198, 210),
                dock_bg: Color::rgb(236, 240, 246),
                dock_border: Color::rgb(176, 188, 204),
                win_bg: Color::rgb(246, 248, 252),
                win_border: Color::rgb(194, 202, 214),
                win_border_active: Color::rgb(10, 132, 255),
                surface_alt: Color::rgb(232, 236, 244),
                text_primary: Color::rgb(24, 30, 42),
                text_muted: Color::rgb(96, 108, 126),
                term_bg: Color::rgb(22, 27, 36),
                shadow: Color::rgb(64, 88, 118),
            },
            Self::Ocean => ThemePalette {
                desktop_top: Color::rgb(8, 28, 44),
                desktop_bottom: Color::rgb(14, 68, 96),
                accent: Color::rgb(14, 165, 233),
                accent_bright: Color::rgb(56, 189, 248),
                title_active: Color::rgb(20, 60, 88),
                title_inactive: Color::rgb(16, 44, 66),
                bar_bg: Color::rgb(12, 34, 52),
                bar_border: Color::rgb(42, 92, 124),
                dock_bg: Color::rgb(16, 46, 70),
                dock_border: Color::rgb(56, 124, 160),
                win_bg: Color::rgb(18, 36, 52),
                win_border: Color::rgb(46, 86, 116),
                win_border_active: Color::rgb(56, 189, 248),
                surface_alt: Color::rgb(24, 52, 76),
                text_primary: Color::rgb(241, 245, 249),
                text_muted: Color::rgb(148, 174, 196),
                term_bg: Color::rgb(10, 18, 28),
                shadow: Color::rgb(6, 12, 20),
            },
            Self::Amber => ThemePalette {
                desktop_top: Color::rgb(34, 20, 14),
                desktop_bottom: Color::rgb(78, 44, 22),
                accent: Color::rgb(217, 119, 6),
                accent_bright: Color::rgb(251, 191, 36),
                title_active: Color::rgb(72, 46, 28),
                title_inactive: Color::rgb(52, 34, 22),
                bar_bg: Color::rgb(42, 26, 18),
                bar_border: Color::rgb(102, 68, 42),
                dock_bg: Color::rgb(56, 36, 24),
                dock_border: Color::rgb(138, 92, 52),
                win_bg: Color::rgb(36, 24, 18),
                win_border: Color::rgb(96, 66, 44),
                win_border_active: Color::rgb(251, 191, 36),
                surface_alt: Color::rgb(58, 38, 26),
                text_primary: Color::rgb(250, 245, 238),
                text_muted: Color::rgb(196, 168, 142),
                term_bg: Color::rgb(20, 14, 10),
                shadow: Color::rgb(14, 8, 6),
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
pub const TASKBAR_TAB_ACTIVE: Color = Color::rgb(42, 56, 92);
pub const TASKBAR_TAB_INACTIVE: Color = Color::rgb(24, 32, 54);

pub const ACCENT: Color = Color::rgb(99, 102, 241);
pub const ACCENT_BRIGHT: Color = Color::rgb(129, 140, 248);

#[allow(dead_code)]
pub const WIN_SHADOW: Color = Color::rgb(7, 10, 20);
pub const WIN_BG: Color = Color::rgb(22, 29, 46);
pub const WIN_BORDER: Color = Color::rgb(64, 79, 112);
pub const WIN_BORDER_ACTIVE: Color = Color::rgb(104, 122, 184);
pub const WIN_TITLE_ACTIVE: Color = Color::rgb(34, 45, 74);
pub const WIN_TITLE_INACTIVE: Color = Color::rgb(26, 34, 56);

pub const TEXT_PRIMARY: Color = Color::rgb(241, 245, 249);
pub const TEXT_MUTED: Color = Color::rgb(148, 163, 184);

pub const TERM_BG: Color = Color::rgb(10, 14, 24);
pub const TERM_GREEN: Color = Color::rgb(74, 222, 128);
pub const TERM_CYAN: Color = Color::rgb(56, 189, 248);
pub const TERM_AMBER: Color = Color::rgb(251, 191, 36);

pub const DOT_RED: Color = Color::rgb(239, 68, 68);
pub const DOT_YELLOW: Color = Color::rgb(245, 158, 11);
pub const DOT_GREEN: Color = Color::rgb(34, 197, 94);

pub const PROGRESS_BG: Color = Color::rgb(14, 20, 34);
pub const PROGRESS_BORDER: Color = Color::rgb(58, 72, 104);

pub const CURSOR_OUTLINE: Color = Color::rgb(10, 14, 24);
pub const CURSOR_FILL: Color = Color::rgb(248, 250, 252);
