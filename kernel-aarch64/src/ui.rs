//! Native ARM64 Apple Liquid Glass Graphical Desktop Renderer (`640x480` `B8G8R8X8`, `#![no_std]`, zero-float, zero-alloc).
//!
//! Renders an Apple macOS Tahoe / Sequoia-inspired Liquid Glass desktop directly into the static `.bss` framebuffer:
//! - Cached decoded 640x480 studio photograph wallpaper (with smooth pure-integer fallback gradient)
//! - Authentic translucent frosted macOS menu bar (`h=24`) with Apple-inspired emblem and spaced status items
//! - Zero-alloc separable horizontal+vertical box-blurred Liquid Glass panels with curved specular highlights & soft outer shadows
//! - Apple Inset Grouped translucent telemetry surfaces with subtle hairline row dividers and high-contrast meter tracks
//! - Floating frosted-glass Dock with 6 `n=4` superellipse squircle icons, vertical divider, and active indicator dots

use core::cell::UnsafeCell;
use core::fmt::{self, Write};
use core::sync::atomic::{AtomicBool, AtomicU8, Ordering};

pub const FB_W: usize = 640;
pub const FB_H: usize = 480;

/// Built-in ARM64 wallpaper presets selectable at runtime via `wallpaper <preset>`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ArmWallpaper {
    Sequoia = 0,
    Silk = 1,
    Gradient = 2,
}

/// Built-in ARM64 Apple Liquid Glass material themes selectable at runtime via `theme <mode>`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ArmGlassTheme {
    Dark = 0,
    Light = 1,
    Vibrant = 2,
}

/// Unified color & translucency tokens for `Dark` / `Light` / `Vibrant` Liquid Glass surfaces.
#[derive(Clone, Copy)]
pub(crate) struct GlassPalette {
    pub is_light: bool,
    pub menu_tint: u32,
    pub menu_alpha: u8,
    pub window_tint: u32,
    pub window_alpha: u8,
    pub dock_tint: u32,
    pub dock_alpha: u8,
    pub card_tint: u32,
    pub card_alpha: u8,
    pub sidebar_tint: u32,
    pub sidebar_alpha: u8,
    pub terminal_tint: u32,
    pub terminal_alpha: u8,
    pub editor_tint: u32,
    pub editor_alpha: u8,
    pub editor_bar_tint: u32,
    pub editor_bar_alpha: u8,
    pub editor_gutter_tint: u32,
    pub editor_gutter_alpha: u8,
    pub border_col: u32,
    pub border_alpha: u8,
    pub outer_ring_col: u32,
    pub outer_ring_alpha: u8,
    pub title_wash_col: u32,
    pub title_wash_alpha: u8,
    pub divider_col: u32,
    pub divider_alpha: u8,
    pub meter_track: u32,
    pub meter_track_alpha: u8,
    pub pill_bg: u32,
    pub pill_bg_alpha: u8,
    pub pill_border_alpha: u8,
    pub fg_primary: u32,
    pub fg_secondary: u32,
    pub fg_muted: u32,
    pub accent_blue: u32,
    pub accent_cyan: u32,
    pub accent_green: u32,
    pub accent_amber: u32,
    pub accent_purple: u32,
    pub accent_red: u32,
    pub dot_col: u32,
    pub vibrancy_pct: i32,
    pub top_spec_peak: u8,
    pub bot_bounce_peak: u8,
}

impl ArmWallpaper {
    fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::Silk,
            2 => Self::Gradient,
            _ => Self::Sequoia,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Sequoia => "sequoia",
            Self::Silk => "silk",
            Self::Gradient => "gradient",
        }
    }
}

impl ArmGlassTheme {
    fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::Light,
            2 => Self::Vibrant,
            _ => Self::Dark,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Dark => "dark",
            Self::Light => "light",
            Self::Vibrant => "vibrant",
        }
    }

    pub(crate) const fn palette(self) -> GlassPalette {
        match self {
            Self::Dark => GlassPalette {
                is_light: false,
                menu_tint: 0x080F1E,
                menu_alpha: 142,
                window_tint: 0x0C1324,
                window_alpha: 138,
                dock_tint: 0x121A30,
                dock_alpha: 114,
                card_tint: 0x080E1D,
                card_alpha: 136,
                sidebar_tint: 0x060B18,
                sidebar_alpha: 82,
                terminal_tint: 0x060B16,
                terminal_alpha: 192,
                editor_tint: 0x070D1B,
                editor_alpha: 172,
                editor_bar_tint: 0x1E293B,
                editor_bar_alpha: 124,
                editor_gutter_tint: 0x040812,
                editor_gutter_alpha: 118,
                border_col: 0xFFFFFF,
                border_alpha: 28,
                outer_ring_col: 0x02050C,
                outer_ring_alpha: 112,
                title_wash_col: 0xFFFFFF,
                title_wash_alpha: 16,
                divider_col: 0xFFFFFF,
                divider_alpha: 22,
                meter_track: 0x334155,
                meter_track_alpha: 184,
                pill_bg: 0xFFFFFF,
                pill_bg_alpha: 28,
                pill_border_alpha: 46,
                fg_primary: 0xF8FAFC,
                fg_secondary: 0xCBD5E1,
                fg_muted: 0x94A3B8,
                accent_blue: 0x60A5FA,
                accent_cyan: 0x38BDF8,
                accent_green: 0x34D399,
                accent_amber: 0xFBBF24,
                accent_purple: 0xC084FC,
                accent_red: 0xFB7185,
                dot_col: 0xF8FAFC,
                vibrancy_pct: 118,
                top_spec_peak: 60,
                bot_bounce_peak: 22,
            },
            Self::Light => GlassPalette {
                is_light: true,
                menu_tint: 0xF1F5F9,
                menu_alpha: 152,
                window_tint: 0xF4F7FC,
                window_alpha: 146,
                dock_tint: 0xEDF2FA,
                dock_alpha: 120,
                card_tint: 0xFFFFFF,
                card_alpha: 152,
                sidebar_tint: 0xDCE6F5,
                sidebar_alpha: 96,
                terminal_tint: 0x0A101E,
                terminal_alpha: 212,
                editor_tint: 0xF8FAFC,
                editor_alpha: 192,
                editor_bar_tint: 0xE2E8F0,
                editor_bar_alpha: 152,
                editor_gutter_tint: 0xE2E8F0,
                editor_gutter_alpha: 126,
                border_col: 0xFFFFFF,
                border_alpha: 86,
                outer_ring_col: 0x0F172A,
                outer_ring_alpha: 54,
                title_wash_col: 0xFFFFFF,
                title_wash_alpha: 44,
                divider_col: 0x0F172A,
                divider_alpha: 26,
                meter_track: 0xCBD5E1,
                meter_track_alpha: 196,
                pill_bg: 0x0F172A,
                pill_bg_alpha: 20,
                pill_border_alpha: 42,
                fg_primary: 0x0F172A,
                fg_secondary: 0x334155,
                fg_muted: 0x475569,
                accent_blue: 0x2563EB,
                accent_cyan: 0x0284C7,
                accent_green: 0x059669,
                accent_amber: 0xB45309,
                accent_purple: 0x7C3AED,
                accent_red: 0xE11D48,
                dot_col: 0x1E293B,
                vibrancy_pct: 122,
                top_spec_peak: 68,
                bot_bounce_peak: 24,
            },
            Self::Vibrant => GlassPalette {
                is_light: false,
                menu_tint: 0x101A3A,
                menu_alpha: 134,
                window_tint: 0x131F44,
                window_alpha: 128,
                dock_tint: 0x1A2854,
                dock_alpha: 108,
                card_tint: 0x0D1736,
                card_alpha: 132,
                sidebar_tint: 0x0B1330,
                sidebar_alpha: 78,
                terminal_tint: 0x081024,
                terminal_alpha: 188,
                editor_tint: 0x0B1430,
                editor_alpha: 168,
                editor_bar_tint: 0x1E3360,
                editor_bar_alpha: 134,
                editor_gutter_tint: 0x081028,
                editor_gutter_alpha: 122,
                border_col: 0xDCEEFF,
                border_alpha: 38,
                outer_ring_col: 0x020617,
                outer_ring_alpha: 118,
                title_wash_col: 0x93C5FD,
                title_wash_alpha: 22,
                divider_col: 0xBAE6FD,
                divider_alpha: 28,
                meter_track: 0x1E3A5F,
                meter_track_alpha: 190,
                pill_bg: 0xBAE6FD,
                pill_bg_alpha: 30,
                pill_border_alpha: 54,
                fg_primary: 0xFFFFFF,
                fg_secondary: 0xE0F2FE,
                fg_muted: 0x93C5FD,
                accent_blue: 0x60A5FA,
                accent_cyan: 0x38BDF8,
                accent_green: 0x34D399,
                accent_amber: 0xFCD34D,
                accent_purple: 0xD8B4FE,
                accent_red: 0xFB7185,
                dot_col: 0xF8FAFC,
                vibrancy_pct: 126,
                top_spec_peak: 66,
                bot_bounce_peak: 24,
            },
        }
    }
}

static ACTIVE_WALLPAPER: AtomicU8 = AtomicU8::new(ArmWallpaper::Sequoia as u8);
static CACHED_WALL_ID: AtomicU8 = AtomicU8::new(0xFF);
static ACTIVE_GLASS_THEME: AtomicU8 = AtomicU8::new(ArmGlassTheme::Dark as u8);

pub(crate) fn current_wallpaper() -> ArmWallpaper {
    ArmWallpaper::from_u8(ACTIVE_WALLPAPER.load(Ordering::Acquire))
}

pub fn current_wallpaper_name() -> &'static str {
    current_wallpaper().as_str()
}

pub(crate) fn current_glass_theme() -> ArmGlassTheme {
    ArmGlassTheme::from_u8(ACTIVE_GLASS_THEME.load(Ordering::Acquire))
}

pub fn current_glass_theme_name() -> &'static str {
    current_glass_theme().as_str()
}

pub(crate) fn active_glass_palette() -> GlassPalette {
    current_glass_theme().palette()
}

pub fn set_glass_theme(name: &str) -> Result<&'static str, &'static str> {
    let theme = if name.eq_ignore_ascii_case("dark") {
        ArmGlassTheme::Dark
    } else if name.eq_ignore_ascii_case("light") {
        ArmGlassTheme::Light
    } else if name.eq_ignore_ascii_case("vibrant") {
        ArmGlassTheme::Vibrant
    } else {
        return Err("invalid theme (use: dark, light, vibrant)");
    };
    ACTIVE_GLASS_THEME.store(theme as u8, Ordering::Release);
    Ok(theme.as_str())
}

pub fn set_wallpaper_preset(name: &str) -> Result<&'static str, &'static str> {
    let preset = if name.eq_ignore_ascii_case("sequoia") {
        ArmWallpaper::Sequoia
    } else if name.eq_ignore_ascii_case("silk") {
        ArmWallpaper::Silk
    } else if name.eq_ignore_ascii_case("gradient") {
        ArmWallpaper::Gradient
    } else {
        return Err("invalid wallpaper preset (use: sequoia, silk, gradient)");
    };
    ACTIVE_WALLPAPER.store(preset as u8, Ordering::Release);
    if ensure_wallpaper_cached().is_some() {
        Ok(preset.as_str())
    } else {
        Err("failed to decode wallpaper preset")
    }
}

#[derive(Clone, Copy)]
pub struct DesktopTelemetry {
    pub el: u64,
    pub midr: u64,
    pub timer_mhz: u64,
    pub virtio_active: usize,
    pub gpu_res: (u32, u32),
    pub gpu_ver: u32,
    pub sha256_ok: bool,
    pub uptime_ms: u64,
    pub heap_used_kib: usize,
    pub heap_total_kib: usize,
    pub vfs_files: usize,
    pub mmu_enabled: bool,
}

#[repr(transparent)]
struct WallCacheCell<T>(UnsafeCell<T>);

unsafe impl<T> Sync for WallCacheCell<T> {}

impl<T> WallCacheCell<T> {
    const fn new(v: T) -> Self {
        Self(UnsafeCell::new(v))
    }

    #[inline]
    fn as_ptr(&self) -> *mut T {
        self.0.get()
    }
}

/// Static `.bss` decoded 640x480 studio wallpaper cache (decoded once, shared across UI engines).
static CACHED_WALL_FB: WallCacheCell<[u32; FB_W * FB_H]> =
    WallCacheCell::new([0u32; FB_W * FB_H]);
static CACHED_WALL_READY: AtomicBool = AtomicBool::new(false);

/// Static `.bss` zero-alloc scratch buffers for separable horizontal+vertical Liquid Glass blur.
static BLUR_SCRATCH: WallCacheCell<[u32; FB_W * FB_H]> =
    WallCacheCell::new([0u32; FB_W * FB_H]);
static BLUR_LINE: WallCacheCell<[u32; FB_W]> = WallCacheCell::new([0u32; FB_W]);

/// Decodes the ARM64 CPU short name directly from `MIDR_EL1[15:4]` (`PartNum`).
pub(crate) fn cpu_short_name(midr: u64) -> &'static str {
    match (midr >> 4) & 0xFFF {
        0xD08 => "A72",
        0xD03 => "A53",
        0xD05 => "A55",
        0xD0B => "A76",
        0xD40 => "N1",
        _ => "ARMv8",
    }
}

fn cpu_full_name(midr: u64) -> &'static str {
    match (midr >> 4) & 0xFFF {
        0xD08 => "Cortex-A72",
        0xD03 => "Cortex-A53",
        0xD05 => "Cortex-A55",
        0xD0B => "Cortex-A76",
        0xD40 => "Neoverse-N1",
        _ => "ARMv8-A",
    }
}

struct FixedBuf<const N: usize> {
    buf: [u8; N],
    len: usize,
}

impl<const N: usize> FixedBuf<N> {
    const fn new() -> Self {
        Self {
            buf: [0u8; N],
            len: 0,
        }
    }

    fn as_str(&self) -> &str {
        core::str::from_utf8(&self.buf[..self.len]).unwrap_or("")
    }
}

impl<const N: usize> Write for FixedBuf<N> {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        for b in s.bytes() {
            if self.len < N {
                self.buf[self.len] = b;
                self.len += 1;
            }
        }
        Ok(())
    }
}

/// 8x8 bitmap font covering all 95 printable ASCII characters (`0x20..=0x7E`).
/// Each glyph is 8 rows top-to-bottom, with bit 7 (`0x80`) as the leftmost pixel.
pub const FONT_8X8: [[u8; 8]; 95] = [
    // 0x20 ' '
    [0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00],
    // 0x21 '!'
    [0x18, 0x18, 0x18, 0x18, 0x18, 0x00, 0x18, 0x00],
    // 0x22 '"'
    [0x6C, 0x6C, 0x48, 0x00, 0x00, 0x00, 0x00, 0x00],
    // 0x23 '#'
    [0x36, 0x36, 0x7F, 0x36, 0x7F, 0x36, 0x36, 0x00],
    // 0x24 '$'
    [0x18, 0x3E, 0x60, 0x3C, 0x06, 0x7C, 0x18, 0x00],
    // 0x25 '%'
    [0x62, 0x64, 0x08, 0x10, 0x26, 0x46, 0x00, 0x00],
    // 0x26 '&'
    [0x38, 0x44, 0x38, 0x54, 0x4A, 0x44, 0x3A, 0x00],
    // 0x27 '\''
    [0x18, 0x18, 0x10, 0x00, 0x00, 0x00, 0x00, 0x00],
    // 0x28 '('
    [0x0C, 0x18, 0x30, 0x30, 0x30, 0x18, 0x0C, 0x00],
    // 0x29 ')'
    [0x30, 0x18, 0x0C, 0x0C, 0x0C, 0x18, 0x30, 0x00],
    // 0x2A '*'
    [0x00, 0x66, 0x3C, 0xFF, 0x3C, 0x66, 0x00, 0x00],
    // 0x2B '+'
    [0x00, 0x18, 0x18, 0x7E, 0x18, 0x18, 0x00, 0x00],
    // 0x2C ','
    [0x00, 0x00, 0x00, 0x00, 0x00, 0x18, 0x18, 0x30],
    // 0x2D '-'
    [0x00, 0x00, 0x00, 0x7E, 0x00, 0x00, 0x00, 0x00],
    // 0x2E '.'
    [0x00, 0x00, 0x00, 0x00, 0x00, 0x18, 0x18, 0x00],
    // 0x2F '/'
    [0x06, 0x0C, 0x18, 0x30, 0x60, 0xC0, 0x80, 0x00],
    // 0x30 '0'
    [0x3C, 0x66, 0x6E, 0x76, 0x66, 0x66, 0x3C, 0x00],
    // 0x31 '1'
    [0x18, 0x38, 0x18, 0x18, 0x18, 0x18, 0x7E, 0x00],
    // 0x32 '2'
    [0x3C, 0x66, 0x06, 0x1C, 0x30, 0x60, 0x7E, 0x00],
    // 0x33 '3'
    [0x3C, 0x66, 0x06, 0x1C, 0x06, 0x66, 0x3C, 0x00],
    // 0x34 '4'
    [0x0C, 0x1C, 0x3C, 0x6C, 0x7E, 0x0C, 0x0C, 0x00],
    // 0x35 '5'
    [0x7E, 0x60, 0x7C, 0x06, 0x06, 0x66, 0x3C, 0x00],
    // 0x36 '6'
    [0x3C, 0x60, 0x7C, 0x66, 0x66, 0x66, 0x3C, 0x00],
    // 0x37 '7'
    [0x7E, 0x06, 0x0C, 0x18, 0x30, 0x30, 0x30, 0x00],
    // 0x38 '8'
    [0x3C, 0x66, 0x66, 0x3C, 0x66, 0x66, 0x3C, 0x00],
    // 0x39 '9'
    [0x3C, 0x66, 0x66, 0x3E, 0x06, 0x0C, 0x38, 0x00],
    // 0x3A ':'
    [0x00, 0x18, 0x18, 0x00, 0x18, 0x18, 0x00, 0x00],
    // 0x3B ';'
    [0x00, 0x18, 0x18, 0x00, 0x18, 0x18, 0x30, 0x00],
    // 0x3C '<'
    [0x0C, 0x18, 0x30, 0x60, 0x30, 0x18, 0x0C, 0x00],
    // 0x3D '='
    [0x00, 0x00, 0x7E, 0x00, 0x7E, 0x00, 0x00, 0x00],
    // 0x3E '>'
    [0x30, 0x18, 0x0C, 0x06, 0x0C, 0x18, 0x30, 0x00],
    // 0x3F '?'
    [0x3C, 0x66, 0x06, 0x0C, 0x18, 0x00, 0x18, 0x00],
    // 0x40 '@'
    [0x3C, 0x66, 0x6E, 0x6E, 0x6C, 0x60, 0x3E, 0x00],
    // 0x41 'A'
    [0x18, 0x3C, 0x66, 0x66, 0x7E, 0x66, 0x66, 0x00],
    // 0x42 'B'
    [0x7C, 0x66, 0x66, 0x7C, 0x66, 0x66, 0x7C, 0x00],
    // 0x43 'C'
    [0x3C, 0x66, 0x60, 0x60, 0x60, 0x66, 0x3C, 0x00],
    // 0x44 'D'
    [0x78, 0x6C, 0x66, 0x66, 0x66, 0x6C, 0x78, 0x00],
    // 0x45 'E'
    [0x7E, 0x60, 0x60, 0x78, 0x60, 0x60, 0x7E, 0x00],
    // 0x46 'F'
    [0x7E, 0x60, 0x60, 0x78, 0x60, 0x60, 0x60, 0x00],
    // 0x47 'G'
    [0x3C, 0x66, 0x60, 0x6E, 0x66, 0x66, 0x3E, 0x00],
    // 0x48 'H'
    [0x66, 0x66, 0x66, 0x7E, 0x66, 0x66, 0x66, 0x00],
    // 0x49 'I'
    [0x3C, 0x18, 0x18, 0x18, 0x18, 0x18, 0x3C, 0x00],
    // 0x4A 'J'
    [0x1E, 0x0C, 0x0C, 0x0C, 0x6C, 0x6C, 0x38, 0x00],
    // 0x4B 'K'
    [0x66, 0x6C, 0x78, 0x70, 0x78, 0x6C, 0x66, 0x00],
    // 0x4C 'L'
    [0x60, 0x60, 0x60, 0x60, 0x60, 0x60, 0x7E, 0x00],
    // 0x4D 'M'
    [0xC6, 0xEE, 0xFE, 0xD6, 0xC6, 0xC6, 0xC6, 0x00],
    // 0x4E 'N'
    [0x66, 0x76, 0x7E, 0x7E, 0x6E, 0x66, 0x66, 0x00],
    // 0x4F 'O'
    [0x3C, 0x66, 0x66, 0x66, 0x66, 0x66, 0x3C, 0x00],
    // 0x50 'P'
    [0x7C, 0x66, 0x66, 0x7C, 0x60, 0x60, 0x60, 0x00],
    // 0x51 'Q'
    [0x3C, 0x66, 0x66, 0x66, 0x6A, 0x6C, 0x36, 0x00],
    // 0x52 'R'
    [0x7C, 0x66, 0x66, 0x7C, 0x6C, 0x66, 0x66, 0x00],
    // 0x53 'S'
    [0x3C, 0x66, 0x60, 0x3C, 0x06, 0x66, 0x3C, 0x00],
    // 0x54 'T'
    [0x7E, 0x18, 0x18, 0x18, 0x18, 0x18, 0x18, 0x00],
    // 0x55 'U'
    [0x66, 0x66, 0x66, 0x66, 0x66, 0x66, 0x3C, 0x00],
    // 0x56 'V'
    [0xC3, 0xC3, 0x66, 0x66, 0x3C, 0x3C, 0x18, 0x00],
    // 0x57 'W'
    [0xC6, 0xC6, 0xC6, 0xD6, 0xFE, 0xEE, 0xC6, 0x00],
    // 0x58 'X'
    [0x66, 0x66, 0x3C, 0x18, 0x3C, 0x66, 0x66, 0x00],
    // 0x59 'Y'
    [0x66, 0x66, 0x66, 0x3C, 0x18, 0x18, 0x18, 0x00],
    // 0x5A 'Z'
    [0x7E, 0x06, 0x0C, 0x18, 0x30, 0x60, 0x7E, 0x00],
    // 0x5B '['
    [0x3C, 0x30, 0x30, 0x30, 0x30, 0x30, 0x3C, 0x00],
    // 0x5C '\\'
    [0xC0, 0x60, 0x30, 0x18, 0x0C, 0x06, 0x02, 0x00],
    // 0x5D ']'
    [0x3C, 0x0C, 0x0C, 0x0C, 0x0C, 0x0C, 0x3C, 0x00],
    // 0x5E '^'
    [0x18, 0x3C, 0x66, 0x00, 0x00, 0x00, 0x00, 0x00],
    // 0x5F '_'
    [0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0xFF],
    // 0x60 '`'
    [0x30, 0x18, 0x0C, 0x00, 0x00, 0x00, 0x00, 0x00],
    // 0x61 'a'
    [0x00, 0x00, 0x3C, 0x06, 0x3E, 0x66, 0x3E, 0x00],
    // 0x62 'b'
    [0x60, 0x60, 0x7C, 0x66, 0x66, 0x66, 0x7C, 0x00],
    // 0x63 'c'
    [0x00, 0x00, 0x3C, 0x60, 0x60, 0x60, 0x3C, 0x00],
    // 0x64 'd'
    [0x06, 0x06, 0x3E, 0x66, 0x66, 0x66, 0x3E, 0x00],
    // 0x65 'e'
    [0x00, 0x00, 0x3C, 0x66, 0x7E, 0x60, 0x3C, 0x00],
    // 0x66 'f'
    [0x1C, 0x30, 0x7C, 0x30, 0x30, 0x30, 0x30, 0x00],
    // 0x67 'g'
    [0x00, 0x00, 0x3E, 0x66, 0x66, 0x3E, 0x06, 0x3C],
    // 0x68 'h'
    [0x60, 0x60, 0x7C, 0x66, 0x66, 0x66, 0x66, 0x00],
    // 0x69 'i'
    [0x18, 0x00, 0x38, 0x18, 0x18, 0x18, 0x3C, 0x00],
    // 0x6A 'j'
    [0x0C, 0x00, 0x1C, 0x0C, 0x0C, 0x6C, 0x6C, 0x38],
    // 0x6B 'k'
    [0x60, 0x60, 0x66, 0x6C, 0x78, 0x6C, 0x66, 0x00],
    // 0x6C 'l'
    [0x38, 0x18, 0x18, 0x18, 0x18, 0x18, 0x3C, 0x00],
    // 0x6D 'm'
    [0x00, 0x00, 0xEC, 0xFE, 0xD6, 0xC6, 0xC6, 0x00],
    // 0x6E 'n'
    [0x00, 0x00, 0x7C, 0x66, 0x66, 0x66, 0x66, 0x00],
    // 0x6F 'o'
    [0x00, 0x00, 0x3C, 0x66, 0x66, 0x66, 0x3C, 0x00],
    // 0x70 'p'
    [0x00, 0x00, 0x7C, 0x66, 0x66, 0x7C, 0x60, 0x60],
    // 0x71 'q'
    [0x00, 0x00, 0x3E, 0x66, 0x66, 0x3E, 0x06, 0x06],
    // 0x72 'r'
    [0x00, 0x00, 0x5C, 0x66, 0x60, 0x60, 0x60, 0x00],
    // 0x73 's'
    [0x00, 0x00, 0x3E, 0x60, 0x3C, 0x06, 0x7C, 0x00],
    // 0x74 't'
    [0x30, 0x30, 0x7C, 0x30, 0x30, 0x34, 0x18, 0x00],
    // 0x75 'u'
    [0x00, 0x00, 0x66, 0x66, 0x66, 0x66, 0x3E, 0x00],
    // 0x76 'v'
    [0x00, 0x00, 0xC3, 0x66, 0x66, 0x3C, 0x18, 0x00],
    // 0x77 'w'
    [0x00, 0x00, 0xC6, 0xC6, 0xD6, 0xFE, 0x6C, 0x00],
    // 0x78 'x'
    [0x00, 0x00, 0x66, 0x3C, 0x18, 0x3C, 0x66, 0x00],
    // 0x79 'y'
    [0x00, 0x00, 0x66, 0x66, 0x66, 0x3E, 0x06, 0x3C],
    // 0x7A 'z'
    [0x00, 0x00, 0x7E, 0x0C, 0x18, 0x30, 0x7E, 0x00],
    // 0x7B '{'
    [0x1C, 0x30, 0x30, 0x60, 0x30, 0x30, 0x1C, 0x00],
    // 0x7C '|'
    [0x18, 0x18, 0x18, 0x18, 0x18, 0x18, 0x18, 0x00],
    // 0x7D '}'
    [0x38, 0x0C, 0x0C, 0x06, 0x0C, 0x0C, 0x38, 0x00],
    // 0x7E '~'
    [0x32, 0x4C, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00],
];

const EM_DASH_GLYPH: [u8; 8] = [0x00, 0x00, 0x00, 0xFF, 0x00, 0x00, 0x00, 0x00];
const MIDDOT_GLYPH: [u8; 8] = [0x00, 0x00, 0x00, 0x18, 0x18, 0x00, 0x00, 0x00];
const FALLBACK_GLYPH: [u8; 8] = [0x7E, 0x42, 0x42, 0x42, 0x42, 0x42, 0x7E, 0x00];

#[inline]
pub(crate) fn text_width(s: &str) -> usize {
    if s.is_ascii() {
        crate::font_aa::text_width(s, false)
    } else {
        crate::cjk_ime::text_width_mixed(s, false)
    }
}

#[inline]
pub(crate) fn text_width_bold(s: &str) -> usize {
    if s.is_ascii() {
        crate::font_aa::text_width(s, true)
    } else {
        crate::cjk_ime::text_width_mixed(s, true)
    }
}

#[inline]
pub(crate) fn glyph_for(ch: char) -> &'static [u8; 8] {
    match ch {
        '\u{2014}' | '\u{2013}' => &EM_DASH_GLYPH,
        '\u{00B7}' | '\u{2022}' => &MIDDOT_GLYPH,
        _ => {
            let code = ch as u32;
            if (0x20..=0x7E).contains(&code) {
                &FONT_8X8[(code - 0x20) as usize]
            } else {
                &FALLBACK_GLYPH
            }
        }
    }
}

#[inline]
pub(crate) fn isqrt_u64(n: u64) -> u64 {
    if n < 2 {
        return n;
    }
    let mut x = n;
    let mut y = (x + 1) >> 1;
    while y < x {
        x = y;
        y = (x + n / x) >> 1;
    }
    x
}

#[inline]
fn rgb(r: u8, g: u8, b: u8) -> u32 {
    ((r as u32) << 16) | ((g as u32) << 8) | (b as u32)
}

#[inline]
pub(crate) fn lerp_u8(a: u8, b: u8, num: usize, den: usize) -> u8 {
    if den == 0 {
        return a;
    }
    let clamped = num.min(den);
    let av = a as i32;
    let bv = b as i32;
    let res = av + ((bv - av) * (clamped as i32)) / (den as i32);
    res.clamp(0, 255) as u8
}

#[inline]
pub(crate) fn lerp_color(c0: u32, c1: u32, num: usize, den: usize) -> u32 {
    let r = lerp_u8(((c0 >> 16) & 0xFF) as u8, ((c1 >> 16) & 0xFF) as u8, num, den);
    let g = lerp_u8(((c0 >> 8) & 0xFF) as u8, ((c1 >> 8) & 0xFF) as u8, num, den);
    let b = lerp_u8((c0 & 0xFF) as u8, (c1 & 0xFF) as u8, num, den);
    rgb(r, g, b)
}

#[inline]
pub(crate) fn blend_pixel(dst: u32, src: u32, alpha: u8) -> u32 {
    if alpha == 0 {
        return dst;
    }
    if alpha == 255 {
        return src & 0x00FF_FFFF;
    }
    let a = alpha as u32;
    let inv = 255 - a;
    let sr = (src >> 16) & 0xFF;
    let sg = (src >> 8) & 0xFF;
    let sb = src & 0xFF;
    let dr = (dst >> 16) & 0xFF;
    let dg = (dst >> 8) & 0xFF;
    let db = dst & 0xFF;
    let r = (sr * a + dr * inv + 127) / 255;
    let g = (sg * a + dg * inv + 127) / 255;
    let b = (sb * a + db * inv + 127) / 255;
    (r << 16) | (g << 8) | b
}

#[inline]
fn blend_px(fb: &mut [u32; FB_W * FB_H], x: usize, y: usize, color: u32, alpha: u8) {
    if x < FB_W && y < FB_H {
        let idx = y * FB_W + x;
        fb[idx] = blend_pixel(fb[idx], color, alpha);
    }
}

pub fn blend_rect(
    fb: &mut [u32; FB_W * FB_H],
    x: usize,
    y: usize,
    w: usize,
    h: usize,
    color: u32,
    alpha: u8,
) {
    let x1 = x.saturating_add(w).min(FB_W);
    let y1 = y.saturating_add(h).min(FB_H);
    for py in y..y1 {
        let row = py * FB_W;
        for px in x..x1 {
            let idx = row + px;
            fb[idx] = blend_pixel(fb[idx], color, alpha);
        }
    }
}

/// Pure-integer 4x4 subpixel supersampled corner coverage (`0..=255`, 17 levels) for rounded rects.
#[inline]
pub(crate) fn rounded_rect_coverage(lx: usize, ly: usize, w: usize, h: usize, r: usize) -> u8 {
    if r == 0 || w == 0 || h == 0 {
        return 255;
    }
    let rad = r.min(w / 2).min(h / 2);
    if rad == 0 {
        return 255;
    }
    let in_x = lx < rad || lx >= w - rad;
    let in_y = ly < rad || ly >= h - rad;
    if !in_x || !in_y {
        return 255;
    }
    let cx = if lx < rad { lx } else { w - 1 - lx };
    let cy = if ly < rad { ly } else { h - 1 - ly };
    let r8 = (rad as i64) * 8;
    let r8_sq = r8 * r8;
    let bx = (cx as i64) * 8;
    let by = (cy as i64) * 8;
    let mut hits = 0u16;
    for sy in 0..4i64 {
        let dy = r8 - (by + sy * 2 + 1);
        let dy2 = dy * dy;
        for sx in 0..4i64 {
            let dx = r8 - (bx + sx * 2 + 1);
            if dx * dx + dy2 <= r8_sq {
                hits += 1;
            }
        }
    }
    ((hits * 255 + 8) / 16) as u8
}

/// Pure-integer 4x4 subpixel supersampled `n=4` superellipse squircle corner coverage (`0..=255`).
/// `dx` and `dy` are pixel offsets (`0..r`) measured inward from the corner bounding box edge.
#[inline]
pub(crate) fn squircle_cov(dx: usize, dy: usize, r: usize) -> u8 {
    if r == 0 {
        return 255;
    }
    let r8 = (r as i128) * 8;
    let r2 = r8 * r8;
    let r4 = r2 * r2;
    let bx = (dx as i128) * 8;
    let by = (dy as i128) * 8;
    let mut hits = 0u16;
    for sy in 0..4i128 {
        let py = r8 - (by + sy * 2 + 1);
        let py2 = py * py;
        let py4 = py2 * py2;
        for sx in 0..4i128 {
            let px = r8 - (bx + sx * 2 + 1);
            let px2 = px * px;
            if px2 * px2 + py4 <= r4 {
                hits += 1;
            }
        }
    }
    ((hits * 255 + 8) / 16) as u8
}

/// Pure-integer 4x4 subpixel supersampled `n=4` superellipse squircle coverage across a full rect.
#[inline]
pub(crate) fn squircle_rect_coverage(lx: usize, ly: usize, w: usize, h: usize, r: usize) -> u8 {
    if r == 0 || w == 0 || h == 0 {
        return 255;
    }
    let rad = r.min(w / 2).min(h / 2);
    if rad == 0 {
        return 255;
    }
    let in_x = lx < rad || lx >= w - rad;
    let in_y = ly < rad || ly >= h - rad;
    if !in_x || !in_y {
        return 255;
    }
    let cx = if lx < rad { lx } else { w - 1 - lx };
    let cy = if ly < rad { ly } else { h - 1 - ly };
    squircle_cov(cx, cy, rad)
}

pub fn fill_rounded_rect(
    fb: &mut [u32; FB_W * FB_H],
    x: usize,
    y: usize,
    w: usize,
    h: usize,
    r: usize,
    color: u32,
    alpha: u8,
) {
    if w == 0 || h == 0 || alpha == 0 {
        return;
    }
    let x1 = x.saturating_add(w).min(FB_W);
    let y1 = y.saturating_add(h).min(FB_H);
    for py in y..y1 {
        let ly = py - y;
        let row = py * FB_W;
        for px in x..x1 {
            let lx = px - x;
            let cov = rounded_rect_coverage(lx, ly, w, h, r);
            if cov == 0 {
                continue;
            }
            let eff_a = ((alpha as u32 * cov as u32 + 127) / 255) as u8;
            let idx = row + px;
            fb[idx] = blend_pixel(fb[idx], color, eff_a);
        }
    }
}

fn stroke_rounded_rect(
    fb: &mut [u32; FB_W * FB_H],
    x: usize,
    y: usize,
    w: usize,
    h: usize,
    r: usize,
    color: u32,
    alpha: u8,
) {
    if w < 2 || h < 2 || alpha == 0 {
        return;
    }
    let x1 = x.saturating_add(w).min(FB_W);
    let y1 = y.saturating_add(h).min(FB_H);
    let inner_r = r.saturating_sub(1);
    for py in y..y1 {
        let ly = py - y;
        let row = py * FB_W;
        for px in x..x1 {
            let lx = px - x;
            let out_cov = rounded_rect_coverage(lx, ly, w, h, r);
            if out_cov == 0 {
                continue;
            }
            let in_cov = if lx >= 1 && ly >= 1 && lx + 1 < w && ly + 1 < h {
                rounded_rect_coverage(lx - 1, ly - 1, w - 2, h - 2, inner_r)
            } else {
                0
            };
            let rim = out_cov.saturating_sub(in_cov);
            if rim > 0 {
                let eff_a = ((alpha as u32 * rim as u32 + 127) / 255) as u8;
                let idx = row + px;
                fb[idx] = blend_pixel(fb[idx], color, eff_a);
            }
        }
    }
}

/// Smooth 4x4 subpixel anti-aliased filled circle on an arbitrary slice framebuffer.
#[allow(clippy::too_many_arguments)]
pub(crate) fn fill_circle_aa_slice(
    fb: &mut [u32],
    stride: usize,
    fb_h: usize,
    cx_q4: i64,
    cy_q4: i64,
    r_q4: i64,
    color: u32,
    alpha: u8,
) {
    if r_q4 <= 0 || alpha == 0 || stride == 0 || fb_h == 0 {
        return;
    }
    let x0 = ((cx_q4 - r_q4 - 16) / 16).max(0) as usize;
    let y0 = ((cy_q4 - r_q4 - 16) / 16).max(0) as usize;
    let x1 = (((cx_q4 + r_q4 + 31) / 16).max(0) as usize).min(stride);
    let y1 = (((cy_q4 + r_q4 + 31) / 16).max(0) as usize).min(fb_h);
    let r2 = r_q4 * r_q4;
    for py in y0..y1 {
        let base_y = (py as i64) * 16;
        let row = py * stride;
        for px in x0..x1 {
            let base_x = (px as i64) * 16;
            let mut hits = 0u16;
            for sy in 0..4i64 {
                let dy = base_y + sy * 4 + 2 - cy_q4;
                let dy2 = dy * dy;
                for sx in 0..4i64 {
                    let dx = base_x + sx * 4 + 2 - cx_q4;
                    if dx * dx + dy2 <= r2 {
                        hits += 1;
                    }
                }
            }
            if hits > 0 {
                let cov = ((hits * 255 + 8) / 16) as u32;
                let eff = ((alpha as u32 * cov + 127) / 255) as u8;
                let idx = row + px;
                if idx < fb.len() {
                    fb[idx] = blend_pixel(fb[idx], color, eff);
                }
            }
        }
    }
}

/// Pure-integer anti-aliased thick line segment with rounded endcaps in Q4 (`1/16` px) precision.
#[allow(clippy::too_many_arguments)]
pub(crate) fn draw_aa_line_slice(
    fb: &mut [u32],
    stride: usize,
    fb_h: usize,
    x0_q4: i64,
    y0_q4: i64,
    x1_q4: i64,
    y1_q4: i64,
    half_w_q4: i64,
    color: u32,
    alpha: u8,
) {
    if half_w_q4 <= 0 || alpha == 0 || stride == 0 || fb_h == 0 {
        return;
    }
    let pad = (half_w_q4 + 24) / 16 + 1;
    let min_x = ((x0_q4.min(x1_q4) / 16) - pad).max(0) as usize;
    let min_y = ((y0_q4.min(y1_q4) / 16) - pad).max(0) as usize;
    let max_x = (((x0_q4.max(x1_q4) / 16) + pad + 1).max(0) as usize).min(stride);
    let max_y = (((y0_q4.max(y1_q4) / 16) + pad + 1).max(0) as usize).min(fb_h);
    let vx = x1_q4 - x0_q4;
    let vy = y1_q4 - y0_q4;
    let len2 = vx * vx + vy * vy;

    for py in min_y..max_y {
        let qy = (py as i64) * 16 + 8 - y0_q4;
        let row = py * stride;
        for px in min_x..max_x {
            let qx = (px as i64) * 16 + 8 - x0_q4;
            let (dx, dy) = if len2 == 0 {
                (qx, qy)
            } else {
                let t_num = (qx * vx + qy * vy).clamp(0, len2);
                let cx = (vx * t_num) / len2;
                let cy = (vy * t_num) / len2;
                (qx - cx, qy - cy)
            };
            let dist = isqrt_u64((dx * dx + dy * dy) as u64) as i64;
            let cov = crate::icons::sdf_cov_q4(dist - half_w_q4) as u32;
            if cov > 0 {
                let eff = ((alpha as u32 * cov + 127) / 255) as u8;
                let idx = row + px;
                if idx < fb.len() {
                    fb[idx] = blend_pixel(fb[idx], color, eff);
                }
            }
        }
    }
}

/// Multi-layer outer-only soft elevation drop shadow (never muddies translucent glass interiors).
#[allow(clippy::too_many_arguments)]
pub(crate) fn draw_outer_shadow_slice(
    fb: &mut [u32],
    stride: usize,
    fb_h: usize,
    x: usize,
    y: usize,
    w: usize,
    h: usize,
    r: usize,
    is_squircle: bool,
    spread: usize,
    dy: usize,
    max_alpha: u8,
) {
    if stride == 0 || fb_h == 0 || w == 0 || h == 0 || spread == 0 || max_alpha == 0 {
        return;
    }
    let rad = r.min(w / 2).min(h / 2);
    let min_x = x.saturating_sub(spread);
    let min_y = y.saturating_sub(spread);
    let max_x = x.saturating_add(w).saturating_add(spread).min(stride);
    let max_y = y.saturating_add(h).saturating_add(dy).saturating_add(spread).min(fb_h);
    let spread_q4 = (spread as i64) * 16;
    let rad_q4 = (rad as i64) * 16;

    for py in min_y..max_y {
        let row = py * stride;
        let in_panel_y = py >= y && py < y + h;
        let sy_q4 = ((py as isize) - (y as isize + dy as isize)) as i64 * 16 + 8;
        let qy = if sy_q4 < rad_q4 {
            rad_q4 - sy_q4
        } else if sy_q4 > ((h as i64) * 16 - rad_q4) {
            sy_q4 - ((h as i64) * 16 - rad_q4)
        } else {
            0
        };
        for px in min_x..max_x {
            let panel_cov = if in_panel_y && px >= x && px < x + w {
                if is_squircle {
                    squircle_rect_coverage(px - x, py - y, w, h, rad)
                } else {
                    rounded_rect_coverage(px - x, py - y, w, h, rad)
                }
            } else {
                0
            };
            if panel_cov == 255 {
                continue;
            }
            let sx_q4 = ((px as isize) - (x as isize)) as i64 * 16 + 8;
            let qx = if sx_q4 < rad_q4 {
                rad_q4 - sx_q4
            } else if sx_q4 > ((w as i64) * 16 - rad_q4) {
                sx_q4 - ((w as i64) * 16 - rad_q4)
            } else {
                0
            };
            let dist_q4 = if qx == 0 && qy == 0 {
                0
            } else if qx == 0 {
                (qy - rad_q4).max(0)
            } else if qy == 0 {
                (qx - rad_q4).max(0)
            } else {
                (isqrt_u64((qx * qx + qy * qy) as u64) as i64 - rad_q4).max(0)
            };
            if dist_q4 >= spread_q4 {
                continue;
            }
            let rem = (spread_q4 - dist_q4) as u64;
            let frac = (rem * 255) / (spread_q4 as u64);
            let quad = (frac * frac) / 255;
            let inv_panel = (255 - panel_cov) as u64;
            let a = ((quad * (max_alpha as u64) * inv_panel) / (255 * 255)) as u8;
            if a > 0 {
                let idx = row + px;
                if idx < fb.len() {
                    fb[idx] = blend_pixel(fb[idx], 0x02040B, a);
                }
            }
        }
    }
}

/// Runs one pure-integer separable horizontal + vertical box-blur pass (`radius = br`) in-place
/// on `scratch[0..bw*bh]` using static `.bss` line buffer `line[0..max(bw,bh)]`.
fn separable_box_blur_pass(scratch: &mut [u32], line: &mut [u32], bw: usize, bh: usize, br: usize) {
    if br == 0 || bw < 2 || bh < 2 {
        return;
    }
    let diam = (br * 2 + 1) as u32;
    let half = diam / 2;

    // Horizontal pass
    for ry in 0..bh {
        let row = ry * bw;
        let mut acc_r = 0u32;
        let mut acc_g = 0u32;
        let mut acc_b = 0u32;
        for k in 0..=(br * 2) {
            let sx = k.saturating_sub(br).min(bw - 1);
            let p = scratch[row + sx];
            acc_r += (p >> 16) & 0xFF;
            acc_g += (p >> 8) & 0xFF;
            acc_b += p & 0xFF;
        }
        for rx in 0..bw {
            let r = (acc_r + half) / diam;
            let g = (acc_g + half) / diam;
            let b = (acc_b + half) / diam;
            line[rx] = (r << 16) | (g << 8) | b;
            let out_x = rx.saturating_sub(br);
            let in_x = (rx + br + 1).min(bw - 1);
            let p_out = scratch[row + out_x];
            let p_in = scratch[row + in_x];
            acc_r = acc_r + ((p_in >> 16) & 0xFF) - ((p_out >> 16) & 0xFF);
            acc_g = acc_g + ((p_in >> 8) & 0xFF) - ((p_out >> 8) & 0xFF);
            acc_b = acc_b + (p_in & 0xFF) - (p_out & 0xFF);
        }
        scratch[row..row + bw].copy_from_slice(&line[..bw]);
    }

    // Vertical pass
    for rx in 0..bw {
        let mut acc_r = 0u32;
        let mut acc_g = 0u32;
        let mut acc_b = 0u32;
        for k in 0..=(br * 2) {
            let sy = k.saturating_sub(br).min(bh - 1);
            let p = scratch[sy * bw + rx];
            acc_r += (p >> 16) & 0xFF;
            acc_g += (p >> 8) & 0xFF;
            acc_b += p & 0xFF;
        }
        for ry in 0..bh {
            let r = (acc_r + half) / diam;
            let g = (acc_g + half) / diam;
            let b = (acc_b + half) / diam;
            line[ry] = (r << 16) | (g << 8) | b;
            let out_y = ry.saturating_sub(br);
            let in_y = (ry + br + 1).min(bh - 1);
            let p_out = scratch[out_y * bw + rx];
            let p_in = scratch[in_y * bw + rx];
            acc_r = acc_r + ((p_in >> 16) & 0xFF) - ((p_out >> 16) & 0xFF);
            acc_g = acc_g + ((p_in >> 8) & 0xFF) - ((p_out >> 8) & 0xFF);
            acc_b = acc_b + (p_in & 0xFF) - (p_out & 0xFF);
        }
        for ry in 0..bh {
            scratch[ry * bw + rx] = line[ry];
        }
    }
}

/// Pure-integer 4x4 subpixel corner coverage (`0..=255`) for inner specular refraction arcs.
#[inline]
fn corner_cov_4x4(r: usize, lx: usize, ly: usize) -> u8 {
    if r == 0 {
        return 255;
    }
    let r8 = (r as i64) * 8;
    let r8_sq = r8 * r8;
    let bx = (lx as i64) * 8;
    let by = (ly as i64) * 8;
    let mut hits = 0u16;
    for sy in 0..4i64 {
        let dy = r8 - (by + sy * 2 + 1);
        let dy2 = dy * dy;
        for sx in 0..4i64 {
            let dx = r8 - (bx + sx * 2 + 1);
            if dx * dx + dy2 <= r8_sq {
                hits += 1;
            }
        }
    }
    ((hits * 255 + 8) / 16) as u8
}

/// Pure-integer Apple Liquid Glass curved top-corner inner specular refraction arc (`alpha=52..68`
/// wrapping rounded top corners) + subtle bottom refractive bounce rim (`alpha=18..24`).
#[inline]
fn glass_specular_alpha(
    rx: usize,
    ry: usize,
    w: usize,
    h: usize,
    r: usize,
    top_peak: u8,
    bot_peak: u8,
) -> u8 {
    if w < 6 || h < 6 {
        return 0;
    }
    let top_p = top_peak as usize;
    let bot_p = bot_peak as usize;
    if ry >= 1 && ry <= r.max(2) {
        if rx >= r && rx + r < w {
            return match ry {
                1 => ((top_p * 86) / 100).min(255) as u8,
                2 => (top_p / 3).min(255) as u8,
                _ => 0,
            };
        }
        if r > 1 && rx >= 1 && rx + 1 < w {
            let lx = if rx < r { rx } else { w - 1 - rx };
            let c_out = corner_cov_4x4(r - 1, lx - 1, ry - 1);
            if c_out > 0 {
                let c_in = if r > 2 && lx >= 2 && ry >= 2 {
                    corner_cov_4x4(r - 2, lx - 2, ry - 2)
                } else {
                    0
                };
                let ring = c_out.saturating_sub(c_in);
                if ring > 0 {
                    let fade_drop = (top_p * 72) / 100;
                    let vert_fade =
                        top_p.saturating_sub((ry.saturating_sub(1) * fade_drop) / r.max(1));
                    return ((ring as u16 * vert_fade as u16 + 127) / 255) as u8;
                }
            }
        }
        return 0;
    }
    if ry + 1 < h && ry + r.max(2) >= h {
        let ly = h - 1 - ry;
        if rx >= r && rx + r < w {
            return if ly == 1 { ((bot_p * 85) / 100) as u8 } else { 0 };
        }
        if r > 1 && rx >= 1 && rx + 1 < w && ly >= 1 {
            let lx = if rx < r { rx } else { w - 1 - rx };
            let c_out = corner_cov_4x4(r - 1, lx - 1, ly - 1);
            if c_out > 0 {
                let c_in = if r > 2 && lx >= 2 && ly >= 2 {
                    corner_cov_4x4(r - 2, lx - 2, ly - 2)
                } else {
                    0
                };
                let ring = c_out.saturating_sub(c_in);
                if ring > 0 {
                    let fade_drop = (bot_p * 68) / 100;
                    let vert_fade =
                        bot_p.saturating_sub((ly.saturating_sub(1) * fade_drop) / r.max(1));
                    return ((ring as u16 * vert_fade as u16 + 127) / 255) as u8;
                }
            }
        }
    }
    0
}

/// Zero-alloc frosted Apple Liquid Glass panel compositor operating on an arbitrary slice framebuffer.
/// Blurs backdrop pixels inside `(x, y, w, h)` using `.bss` scratch buffers (`br=5` + `br=3` passes),
/// applies pure-integer Apple vibrancy saturation lift (`+18%..+26%`), translucent glass tint,
/// curved top-corner inner specular refraction arc, and subtle bottom refractive bounce rim.
#[allow(clippy::too_many_arguments)]
pub(crate) fn draw_glass_panel_slice(
    fb: &mut [u32],
    stride: usize,
    fb_h: usize,
    x: usize,
    y: usize,
    w: usize,
    h: usize,
    r: usize,
    tint: u32,
    tint_alpha: u8,
    specular_top: bool,
    border_alpha: u8,
) {
    if stride == 0 || fb_h == 0 || w == 0 || h == 0 || x >= stride || y >= fb_h {
        return;
    }
    let x1 = x.saturating_add(w).min(stride);
    let y1 = y.saturating_add(h).min(fb_h);
    let bw = x1 - x;
    let bh = y1 - y;
    if bw == 0 || bh == 0 {
        return;
    }
    let max_idx = (y1 - 1).saturating_mul(stride).saturating_add(x1);
    if max_idx > fb.len() {
        return;
    }

    let pal = active_glass_palette();
    let rad = r.min(w / 2).min(h / 2);
    let inner_r = rad.saturating_sub(1);
    let can_blur = bw <= FB_W && bh <= FB_H && bw.saturating_mul(bh) <= FB_W * FB_H;

    if can_blur {
        // SAFETY: Single-threaded bare-metal EL1 UI render path; scratch buffers are not aliased.
        let scratch = unsafe { &mut *BLUR_SCRATCH.as_ptr() };
        let line = unsafe { &mut *BLUR_LINE.as_ptr() };

        for ry in 0..bh {
            let src_row = (y + ry) * stride + x;
            let dst_row = ry * bw;
            scratch[dst_row..dst_row + bw].copy_from_slice(&fb[src_row..src_row + bw]);
        }

        if bw >= 4 && bh >= 4 {
            let br1 = 5usize.min(bw / 2).min(bh / 2);
            separable_box_blur_pass(scratch, line, bw, bh, br1);
            if bh >= 10 && bw >= 10 {
                let br2 = 3usize.min(bw / 2).min(bh / 2);
                separable_box_blur_pass(scratch, line, bw, bh, br2);
            }
        }

        for ry in 0..bh {
            let py = y + ry;
            let fb_row = py * stride + x;
            let sc_row = ry * bw;
            let sheen_a = if specular_top && ry < 20 {
                ((20 - ry) * 11 / 20) as u8
            } else {
                0
            };

            for rx in 0..bw {
                let out_cov = rounded_rect_coverage(rx, ry, w, h, rad);
                if out_cov == 0 {
                    continue;
                }
                let bp = scratch[sc_row + rx];
                let br_r = ((bp >> 16) & 0xFF) as i32;
                let br_g = ((bp >> 8) & 0xFF) as i32;
                let br_b = (bp & 0xFF) as i32;
                // Pure-integer Apple Vibrancy saturation boost (+18% Dark, +22% Light, +26% Vibrant)
                let luma = (br_r * 77 + br_g * 150 + br_b * 29) >> 8;
                let vr = (luma + ((br_r - luma) * pal.vibrancy_pct) / 100).clamp(0, 255) as u32;
                let vg = (luma + ((br_g - luma) * pal.vibrancy_pct) / 100).clamp(0, 255) as u32;
                let vb = (luma + ((br_b - luma) * pal.vibrancy_pct) / 100).clamp(0, 255) as u32;
                let mut col = blend_pixel((vr << 16) | (vg << 8) | vb, tint, tint_alpha);

                if sheen_a > 0 {
                    col = blend_pixel(col, 0xFFFFFF, sheen_a);
                }

                // Curved top-corner inner specular refraction arc + bottom refractive bounce rim
                if specular_top {
                    let spec_a = glass_specular_alpha(
                        rx,
                        ry,
                        w,
                        h,
                        rad,
                        pal.top_spec_peak,
                        pal.bot_bounce_peak,
                    );
                    if spec_a > 0 {
                        col = blend_pixel(col, 0xFFFFFF, spec_a);
                    }
                }

                if border_alpha > 0 {
                    let in_cov = if rx >= 1 && ry >= 1 && rx + 1 < w && ry + 1 < h {
                        rounded_rect_coverage(rx - 1, ry - 1, w - 2, h - 2, inner_r)
                    } else {
                        0
                    };
                    let rim = out_cov.saturating_sub(in_cov);
                    if rim > 0 {
                        let eff_rim = ((border_alpha as u32 * rim as u32 + 127) / 255) as u8;
                        col = blend_pixel(col, pal.border_col, eff_rim);
                    }
                }

                fb[fb_row + rx] = blend_pixel(fb[fb_row + rx], col, out_cov);
            }
        }
    } else {
        // Fallback path for oversized non-standard canvas dimensions
        for ry in 0..bh {
            let py = y + ry;
            let fb_row = py * stride + x;
            for rx in 0..bw {
                let out_cov = rounded_rect_coverage(rx, ry, w, h, rad);
                if out_cov == 0 {
                    continue;
                }
                let eff_a = ((tint_alpha as u32 * out_cov as u32 + 127) / 255) as u8;
                let mut px_c = blend_pixel(fb[fb_row + rx], tint, eff_a);
                if specular_top {
                    let spec_a = glass_specular_alpha(
                        rx,
                        ry,
                        w,
                        h,
                        rad,
                        pal.top_spec_peak,
                        pal.bot_bounce_peak,
                    );
                    if spec_a > 0 {
                        let eff_s = ((spec_a as u32 * out_cov as u32 + 127) / 255) as u8;
                        px_c = blend_pixel(px_c, 0xFFFFFF, eff_s);
                    }
                }
                if border_alpha > 0 {
                    let in_cov = if rx >= 1 && ry >= 1 && rx + 1 < w && ry + 1 < h {
                        rounded_rect_coverage(rx - 1, ry - 1, w - 2, h - 2, inner_r)
                    } else {
                        0
                    };
                    let rim = out_cov.saturating_sub(in_cov);
                    if rim > 0 {
                        let eff_rim = ((border_alpha as u32 * rim as u32 + 127) / 255) as u8;
                        px_c = blend_pixel(px_c, pal.border_col, eff_rim);
                    }
                }
                fb[fb_row + rx] = px_c;
            }
        }
    }
}

/// Convenience `640x480` ARM64 Liquid Glass panel renderer with optional outer drop shadow.
#[allow(clippy::too_many_arguments)]
fn draw_glass_panel_arm64(
    fb: &mut [u32; FB_W * FB_H],
    x: usize,
    y: usize,
    w: usize,
    h: usize,
    r: usize,
    tint: u32,
    tint_alpha: u8,
    specular_top: bool,
    border_alpha: u8,
    shadow_spread: usize,
    shadow_dy: usize,
    shadow_alpha: u8,
) {
    if shadow_spread > 0 && shadow_alpha > 0 {
        draw_outer_shadow_slice(
            fb,
            FB_W,
            FB_H,
            x,
            y,
            w,
            h,
            r,
            false,
            shadow_spread,
            shadow_dy,
            shadow_alpha,
        );
    }
    draw_glass_panel_slice(
        fb,
        FB_W,
        FB_H,
        x,
        y,
        w,
        h,
        r,
        tint,
        tint_alpha,
        specular_top,
        border_alpha,
    );
}

/// Renders macOS glossy rimmed traffic lights (`r=5` hero, `r=4` desktop, `r=3` compact).
pub(crate) fn draw_traffic_lights_slice(
    fb: &mut [u32],
    stride: usize,
    fb_h: usize,
    x: usize,
    cy: usize,
    spacing: usize,
    r: usize,
) {
    let lights: [(u32, u32); 3] = [
        (0xCC3B33, 0xFF5F56), // Red (rim, core)
        (0xC88F19, 0xFFBD2E), // Yellow
        (0x189A2C, 0x27C93F), // Green
    ];
    let r_q4 = (r as i64) * 16;
    let inner_r_q4 = (r_q4 - 11).max(16);
    for (i, &(rim_col, fill_col)) in lights.iter().enumerate() {
        let cx = x + i * spacing;
        let cx_q4 = (cx as i64) * 16 + 8;
        let cy_q4 = (cy as i64) * 16 + 8;
        // Subtle darker outer rim
        fill_circle_aa_slice(fb, stride, fb_h, cx_q4, cy_q4, r_q4, rim_col, 255);
        // Glossy vibrant core
        fill_circle_aa_slice(fb, stride, fb_h, cx_q4, cy_q4, inner_r_q4, fill_col, 255);
        // Tiny top-left specular gleam dot
        let gx_q4 = cx_q4 - (r_q4 * 32) / 100;
        let gy_q4 = cy_q4 - (r_q4 * 32) / 100;
        let gr_q4 = (r_q4 * 26 / 100).max(12);
        fill_circle_aa_slice(fb, stride, fb_h, gx_q4, gy_q4, gr_q4, 0xFFFFFF, 145);
    }
}

/// Compatibility alias forwarding to the unified 12x14 silky-smooth Apple silhouette in `icons.rs`.
#[allow(dead_code)]
pub(crate) fn draw_apple_glyph_slice(
    fb: &mut [u32],
    stride: usize,
    fb_h: usize,
    x: usize,
    y: usize,
    color: u32,
) {
    crate::icons::draw_apple_logo_slice(fb, stride, fb_h, x, y, color);
}

/// Internal pure-integer 256-level anti-aliased proportional glyph blitter backed by `font_aa`.
#[allow(clippy::too_many_arguments)]
fn draw_aa_text_pass(
    fb: &mut [u32],
    stride: usize,
    eff_h: usize,
    x: usize,
    base_y: usize,
    max_x: usize,
    text: &str,
    color: u32,
    semibold: bool,
    alpha_scale: u8,
) {
    if alpha_scale == 0 {
        return;
    }
    let (adv_tbl, w_tbl, off_tbl, alpha_tbl, gh) = if semibold {
        (
            &crate::font_aa::AA_BOLD_ADV,
            &crate::font_aa::AA_BOLD_W,
            &crate::font_aa::AA_BOLD_OFF,
            &crate::font_aa::AA_BOLD_ALPHA[..],
            crate::font_aa::AA_BOLD_HEIGHT,
        )
    } else {
        (
            &crate::font_aa::AA_REG_ADV,
            &crate::font_aa::AA_REG_W,
            &crate::font_aa::AA_REG_OFF,
            &crate::font_aa::AA_REG_ALPHA[..],
            crate::font_aa::AA_REG_HEIGHT,
        )
    };

    let mut cx = x;
    for ch in text.chars() {
        let code = ch as u32;
        if (32..=126).contains(&code) {
            let idx = (code - 32) as usize;
            let adv = adv_tbl[idx] as usize;
            if cx.saturating_add(adv) > max_x {
                break;
            }
            let gw = w_tbl[idx] as usize;
            let off = off_tbl[idx] as usize;
            if gw > 0 {
                for gy in 0..gh {
                    let py = base_y + gy;
                    if py >= eff_h {
                        break;
                    }
                    let row = py * stride;
                    let src_row = off + gy * gw;
                    for gx in 0..gw {
                        let px = cx + gx;
                        if px >= max_x {
                            break;
                        }
                        let raw_a = alpha_tbl[src_row + gx];
                        if raw_a == 0 {
                            continue;
                        }
                        let a = if alpha_scale == 255 {
                            raw_a
                        } else {
                            ((raw_a as u32 * alpha_scale as u32 + 127) / 255) as u8
                        };
                        if a == 0 {
                            continue;
                        }
                        let p = row + px;
                        if p < fb.len() {
                            fb[p] = blend_pixel(fb[p], color, a);
                        }
                    }
                }
            }
            cx = cx.saturating_add(adv);
        } else if crate::cjk_ime::is_cjk_char(ch) {
            if cx >= max_x {
                break;
            }
            let adv = crate::cjk_ime::draw_cjk_glyph_aa(
                fb,
                stride,
                eff_h,
                cx,
                base_y,
                max_x,
                ch,
                color,
                alpha_scale,
            );
            if adv == 0 {
                break;
            }
            cx = cx.saturating_add(adv);
            if cx >= max_x {
                break;
            }
        } else if code == 0x00B7 || code == 0x2022 {
            let adv = 5usize;
            if cx.saturating_add(adv) > max_x {
                break;
            }
            let dcx_q4 = ((cx + 2) as i64) * 16 + 8;
            let dcy_q4 = ((base_y + 7) as i64) * 16 + 8;
            let r_q4 = if code == 0x2022 { 26 } else { 20 };
            fill_circle_aa_slice(fb, stride, eff_h, dcx_q4, dcy_q4, r_q4, color, alpha_scale);
            cx = cx.saturating_add(adv);
        } else if code == 0x2013 || code == 0x2014 {
            let adv = 8usize;
            if cx.saturating_add(adv) > max_x {
                break;
            }
            let py = base_y + 7;
            if py < eff_h {
                let row = py * stride;
                let soft_a = ((alpha_scale as u32 * 96 + 127) / 255) as u8;
                for gx in 1..7usize {
                    let px = cx + gx;
                    if px < max_x {
                        let p = row + px;
                        if p < fb.len() {
                            fb[p] = blend_pixel(fb[p], color, alpha_scale);
                        }
                        if py + 1 < eff_h && soft_a > 0 {
                            let p2 = (py + 1) * stride + px;
                            if p2 < fb.len() {
                                fb[p2] = blend_pixel(fb[p2], color, soft_a);
                            }
                        }
                    }
                }
            }
            cx = cx.saturating_add(adv);
        } else {
            let adv = 7usize;
            if cx.saturating_add(adv) > max_x {
                break;
            }
            for gy in 3..11usize {
                let py = base_y + gy;
                if py >= eff_h {
                    break;
                }
                let row = py * stride;
                for gx in 1..6usize {
                    if !(gy == 3 || gy == 10 || gx == 1 || gx == 5) {
                        continue;
                    }
                    let px = cx + gx;
                    if px < max_x {
                        let p = row + px;
                        if p < fb.len() {
                            fb[p] = blend_pixel(fb[p], color, alpha_scale);
                        }
                    }
                }
            }
            cx = cx.saturating_add(adv);
        }
    }
}

/// Renders smooth 256-level anti-aliased proportional sans-serif text on an arbitrary
/// `B8G8R8X8` slice framebuffer clipped to `max_w`.
#[allow(clippy::too_many_arguments)]
pub fn draw_text_aa(
    fb: &mut [u32],
    stride: usize,
    fb_h: usize,
    x: usize,
    y: usize,
    max_w: usize,
    text: &str,
    color: u32,
    semibold: bool,
) {
    if stride == 0 || fb_h == 0 || max_w == 0 || x >= stride || y >= fb_h {
        return;
    }
    let eff_h = fb_h.min(fb.len() / stride);
    if eff_h == 0 || y >= eff_h {
        return;
    }
    let max_x = x.saturating_add(max_w).min(stride);
    let base_y = y.saturating_sub(3);
    draw_aa_text_pass(fb, stride, eff_h, x, base_y, max_x, text, color, semibold, 255);
}

/// Renders smooth 256-level anti-aliased proportional sans-serif text with a soft 1px downward
/// drop shadow for effortless contrast over vibrant studio wallpapers and translucent Liquid Glass bars.
#[allow(clippy::too_many_arguments)]
pub fn draw_text_aa_shadow(
    fb: &mut [u32],
    stride: usize,
    fb_h: usize,
    x: usize,
    y: usize,
    max_w: usize,
    text: &str,
    color: u32,
    semibold: bool,
    shadow_alpha: u8,
) {
    if stride == 0 || fb_h == 0 || max_w == 0 || x >= stride || y >= fb_h {
        return;
    }
    let eff_h = fb_h.min(fb.len() / stride);
    if eff_h == 0 || y >= eff_h {
        return;
    }
    let max_x = x.saturating_add(max_w).min(stride);
    let base_y = y.saturating_sub(3);
    if shadow_alpha > 0 {
        draw_aa_text_pass(
            fb,
            stride,
            eff_h,
            x,
            base_y.saturating_add(1),
            max_x,
            text,
            0x020610,
            semibold,
            shadow_alpha,
        );
    }
    draw_aa_text_pass(fb, stride, eff_h, x, base_y, max_x, text, color, semibold, 255);
}

fn draw_text_semibold(fb: &mut [u32; FB_W * FB_H], x: usize, y: usize, text: &str, color: u32) {
    draw_text_aa(fb, FB_W, FB_H, x, y, FB_W.saturating_sub(x), text, color, true);
}

/// Embedded 640x480 Baseline SOF0 studio photographs: vibrant Sequoia alpine twilight + iOS Silk.
static ARM64_STUDIO_WALLPAPER_JPG: &[u8] =
    include_bytes!("../../kernel/assets/arm64_sequoia_640x480.jpg");
static ARM64_SILK_WALLPAPER_JPG: &[u8] =
    include_bytes!("../../kernel/assets/arm64_silk_640x480.jpg");

const JPEG_ZIGZAG: [usize; 64] = [
    0, 1, 8, 16, 9, 2, 3, 10, 17, 24, 32, 25, 18, 11, 4, 5, 12, 19, 26, 33, 40, 48, 41, 34, 27, 20,
    13, 6, 7, 14, 21, 28, 35, 42, 49, 56, 57, 50, 43, 36, 29, 22, 15, 23, 30, 37, 44, 51, 58, 59,
    52, 45, 38, 31, 39, 46, 53, 60, 61, 54, 47, 55, 62, 63,
];

const JPEG_DCT_BASIS: [[i32; 8]; 8] = [
    [1448, 1448, 1448, 1448, 1448, 1448, 1448, 1448],
    [2009, 1703, 1138, 400, -400, -1138, -1703, -2009],
    [1892, 784, -784, -1892, -1892, -784, 784, 1892],
    [1703, -400, -2009, -1138, 1138, 2009, 400, -1703],
    [1448, -1448, -1448, 1448, 1448, -1448, -1448, 1448],
    [1138, -2009, 400, 1703, -1703, -400, 2009, -1138],
    [784, -1892, 1892, -784, -784, 1892, -1892, 784],
    [400, -1138, 1703, -2009, 2009, -1703, 1138, -400],
];

#[derive(Clone, Copy)]
struct Arm64JpegHuff {
    valid: bool,
    counts: [u16; 16],
    vals: [u8; 256],
    val_len: usize,
}

impl Arm64JpegHuff {
    const fn empty() -> Self {
        Self {
            valid: false,
            counts: [0; 16],
            vals: [0; 256],
            val_len: 0,
        }
    }

    fn decode(&self, br: &mut Arm64BitReader<'_>) -> Option<u8> {
        if !self.valid {
            return None;
        }
        let mut code: i32 = 0;
        let mut first: i32 = 0;
        let mut idx: i32 = 0;
        for bits in 0..16usize {
            let b = br.read_bit()? as i32;
            code = (code << 1) | b;
            let cnt = self.counts[bits] as i32;
            if code - cnt < first {
                let slot = (idx + (code - first)) as usize;
                return if slot < self.val_len { Some(self.vals[slot]) } else { None };
            }
            idx += cnt;
            first = (first + cnt) << 1;
        }
        None
    }
}

struct Arm64BitReader<'a> {
    data: &'a [u8],
    pos: usize,
    bit_buf: u32,
    bit_cnt: u8,
}

impl<'a> Arm64BitReader<'a> {
    fn new(data: &'a [u8], pos: usize) -> Self {
        Self { data, pos, bit_buf: 0, bit_cnt: 0 }
    }

    #[inline]
    fn fill_byte(&mut self) {
        if self.pos >= self.data.len() {
            self.bit_buf <<= 8;
            self.bit_cnt += 8;
            return;
        }
        let b = self.data[self.pos];
        self.pos += 1;
        if b == 0xFF {
            if self.pos < self.data.len() && self.data[self.pos] == 0x00 {
                self.pos += 1;
            } else {
                self.pos = self.pos.saturating_sub(1);
                self.bit_buf <<= 8;
                self.bit_cnt += 8;
                return;
            }
        }
        self.bit_buf = (self.bit_buf << 8) | (b as u32);
        self.bit_cnt += 8;
    }

    #[inline]
    fn read_bit(&mut self) -> Option<u32> {
        if self.bit_cnt == 0 {
            self.fill_byte();
        }
        self.bit_cnt -= 1;
        Some((self.bit_buf >> self.bit_cnt) & 1)
    }

    #[inline]
    fn read_bits(&mut self, n: u8) -> Option<u32> {
        let mut out = 0u32;
        for _ in 0..n {
            out = (out << 1) | self.read_bit()?;
        }
        Some(out)
    }

    fn consume_restart(&mut self) {
        self.bit_buf = 0;
        self.bit_cnt = 0;
        while self.pos + 1 < self.data.len() {
            if self.data[self.pos] == 0xFF {
                let m = self.data[self.pos + 1];
                if (0xD0..=0xD7).contains(&m) {
                    self.pos += 2;
                    return;
                }
                if m == 0xFF {
                    self.pos += 1;
                    continue;
                }
                return;
            }
            self.pos += 1;
        }
    }
}

#[inline]
fn arm64_extend_sign(val: u32, bits: u8) -> i32 {
    if bits == 0 {
        return 0;
    }
    let threshold = 1u32 << (bits - 1);
    if val < threshold {
        (val as i32) - ((1i32 << bits) - 1)
    } else {
        val as i32
    }
}

fn arm64_idct_8x8(block: &[i32; 64], has_ac: bool, out: &mut [u8; 64]) {
    if !has_ac {
        let v = (((block[0] + 4) >> 3) + 128).clamp(0, 255) as u8;
        for px in out.iter_mut() {
            *px = v;
        }
        return;
    }
    let mut tmp = [0i32; 64];
    for y in 0..8usize {
        let row = y * 8;
        for x in 0..8usize {
            let mut sum = 0i32;
            for u in 0..8usize {
                let c = block[row + u];
                if c != 0 {
                    sum += c * JPEG_DCT_BASIS[u][x];
                }
            }
            tmp[row + x] = (sum + 256) >> 9;
        }
    }
    for x in 0..8usize {
        for y in 0..8usize {
            let mut sum = 0i32;
            for v in 0..8usize {
                let c = tmp[v * 8 + x];
                if c != 0 {
                    sum += c * JPEG_DCT_BASIS[v][y];
                }
            }
            out[y * 8 + x] = (((sum + 16_384) >> 15) + 128).clamp(0, 255) as u8;
        }
    }
}

#[inline]
fn arm64_ycbcr_to_u32(y: u8, cb: u8, cr: u8) -> u32 {
    let yi = y as i32;
    let cbi = cb as i32 - 128;
    let cri = cr as i32 - 128;
    let r = (yi + ((359 * cri + 128) >> 8)).clamp(0, 255) as u32;
    let g = (yi - ((88 * cbi + 183 * cri + 128) >> 8)).clamp(0, 255) as u32;
    let b = (yi + ((454 * cbi + 128) >> 8)).clamp(0, 255) as u32;
    (r << 16) | (g << 8) | b
}

/// Zero-allocation pure-integer Baseline SOF0 JPEG decoder writing directly into the `640x480` ARM64 framebuffer.
fn decode_jpeg_wallpaper_640x480(bytes: &[u8], fb: &mut [u32; FB_W * FB_H]) -> bool {
    if bytes.len() < 32 || bytes[0] != 0xFF || bytes[1] != 0xD8 {
        return false;
    }
    let mut quants = [[16u16; 64]; 4];
    let mut dc_huffs = [Arm64JpegHuff::empty(); 4];
    let mut ac_huffs = [Arm64JpegHuff::empty(); 4];
    let mut width = 0usize;
    let mut height = 0usize;
    let mut ncomp = 0usize;
    let mut comp_id = [0u8; 3];
    let mut h_samp = [1usize; 3];
    let mut v_samp = [1usize; 3];
    let mut q_idx = [0usize; 3];
    let mut dc_tbl = [0usize; 3];
    let mut ac_tbl = [0usize; 3];
    let mut dc_pred = [0i32; 3];
    let mut restart_interval = 0usize;
    let mut pos = 2usize;
    let mut scan_start = None;

    while pos + 1 < bytes.len() {
        while pos < bytes.len() && bytes[pos] != 0xFF {
            pos += 1;
        }
        while pos < bytes.len() && bytes[pos] == 0xFF {
            pos += 1;
        }
        if pos >= bytes.len() {
            break;
        }
        let marker = bytes[pos];
        pos += 1;
        if marker == 0xD9 {
            break;
        }
        if marker == 0xD8 || (0xD0..=0xD7).contains(&marker) || marker == 0x01 {
            continue;
        }
        if pos + 2 > bytes.len() {
            return false;
        }
        let seg_len = u16::from_be_bytes([bytes[pos], bytes[pos + 1]]) as usize;
        if seg_len < 2 || pos + seg_len > bytes.len() {
            return false;
        }
        let seg = &bytes[pos + 2..pos + seg_len];
        pos += seg_len;

        match marker {
            0xDB => {
                let mut p = 0usize;
                while p < seg.len() {
                    let pq_tq = seg[p];
                    p += 1;
                    let prec = (pq_tq >> 4) & 0x0F;
                    let tq = (pq_tq & 0x0F) as usize;
                    if tq >= 4 || prec != 0 || p + 64 > seg.len() {
                        return false;
                    }
                    for i in 0..64usize {
                        quants[tq][JPEG_ZIGZAG[i]] = (seg[p + i] as u16).max(1);
                    }
                    p += 64;
                }
            }
            0xC0 => {
                if seg.len() < 6 || seg[0] != 8 {
                    return false;
                }
                height = u16::from_be_bytes([seg[1], seg[2]]) as usize;
                width = u16::from_be_bytes([seg[3], seg[4]]) as usize;
                ncomp = seg[5] as usize;
                if width != FB_W || height != FB_H || (ncomp != 1 && ncomp != 3) || seg.len() < 6 + ncomp * 3 {
                    return false;
                }
                for c in 0..ncomp {
                    let base = 6 + c * 3;
                    comp_id[c] = seg[base];
                    let hv = seg[base + 1];
                    h_samp[c] = ((hv >> 4) as usize).clamp(1, 2);
                    v_samp[c] = ((hv & 0x0F) as usize).clamp(1, 2);
                    q_idx[c] = (seg[base + 2] as usize).min(3);
                }
            }
            0xC4 => {
                let mut p = 0usize;
                while p + 17 <= seg.len() {
                    let tc_th = seg[p];
                    p += 1;
                    let tc = (tc_th >> 4) & 0x0F;
                    let th = (tc_th & 0x0F) as usize;
                    if th >= 4 || tc > 1 {
                        return false;
                    }
                    let mut tbl = Arm64JpegHuff::empty();
                    let mut total = 0usize;
                    for i in 0..16usize {
                        let c = seg[p + i] as usize;
                        tbl.counts[i] = c as u16;
                        total += c;
                    }
                    p += 16;
                    if total > 256 || p + total > seg.len() {
                        return false;
                    }
                    tbl.vals[..total].copy_from_slice(&seg[p..p + total]);
                    tbl.val_len = total;
                    tbl.valid = true;
                    p += total;
                    if tc == 0 {
                        dc_huffs[th] = tbl;
                    } else {
                        ac_huffs[th] = tbl;
                    }
                }
            }
            0xDD => {
                if seg.len() >= 2 {
                    restart_interval = u16::from_be_bytes([seg[0], seg[1]]) as usize;
                }
            }
            0xDA => {
                if seg.is_empty() {
                    return false;
                }
                let ns = seg[0] as usize;
                if seg.len() < 1 + ns * 2 {
                    return false;
                }
                for s in 0..ns {
                    let cid = seg[1 + s * 2];
                    let td_ta = seg[2 + s * 2];
                    for c in 0..ncomp {
                        if comp_id[c] == cid {
                            dc_tbl[c] = ((td_ta >> 4) as usize).min(3);
                            ac_tbl[c] = ((td_ta & 0x0F) as usize).min(3);
                        }
                    }
                }
                scan_start = Some(pos);
                break;
            }
            _ => {}
        }
    }

    let Some(scan_off) = scan_start else {
        return false;
    };
    if width != FB_W || height != FB_H || ncomp == 0 {
        return false;
    }

    let mut max_h = 1usize;
    let mut max_v = 1usize;
    for c in 0..ncomp {
        if h_samp[c] > max_h {
            max_h = h_samp[c];
        }
        if v_samp[c] > max_v {
            max_v = v_samp[c];
        }
    }
    let mcu_w = max_h * 8;
    let mcu_h = max_v * 8;
    let mcus_x = (width + mcu_w - 1) / mcu_w;
    let mcus_y = (height + mcu_h - 1) / mcu_h;

    let mut br = Arm64BitReader::new(bytes, scan_off);
    let mut mcu_count = 0usize;
    let mut comp_buf = [[128u8; 256]; 3];

    for my in 0..mcus_y {
        let y_base = my * mcu_h;
        let y_end = (y_base + mcu_h).min(height);
        for mx in 0..mcus_x {
            if restart_interval > 0 && mcu_count > 0 && (mcu_count % restart_interval) == 0 {
                br.consume_restart();
                dc_pred = [0; 3];
            }
            mcu_count += 1;

            for ci in 0..ncomp {
                let hs = h_samp[ci];
                let vs = v_samp[ci];
                let qi = q_idx[ci];
                let dt = dc_tbl[ci];
                let at = ac_tbl[ci];
                let pw = hs * 8;

                for bv in 0..vs {
                    for bh in 0..hs {
                        let mut coeff = [0i32; 64];
                        let Some(dc_cat) = dc_huffs[dt].decode(&mut br) else {
                            return false;
                        };
                        if dc_cat > 11 {
                            return false;
                        }
                        let dc_diff = if dc_cat > 0 {
                            let Some(bits) = br.read_bits(dc_cat) else {
                                return false;
                            };
                            arm64_extend_sign(bits, dc_cat)
                        } else {
                            0
                        };
                        dc_pred[ci] += dc_diff;
                        coeff[0] = dc_pred[ci] * (quants[qi][0] as i32);

                        let mut k = 1usize;
                        let mut has_ac = false;
                        while k < 64 {
                            let Some(sym) = ac_huffs[at].decode(&mut br) else {
                                return false;
                            };
                            if sym == 0x00 {
                                break;
                            }
                            let run = (sym >> 4) as usize;
                            let size = sym & 0x0F;
                            if sym == 0xF0 {
                                k += 16;
                                continue;
                            }
                            k += run;
                            if k >= 64 {
                                break;
                            }
                            let val = if size > 0 {
                                let Some(bits) = br.read_bits(size) else {
                                    return false;
                                };
                                arm64_extend_sign(bits, size)
                            } else {
                                0
                            };
                            if val != 0 {
                                let zz = JPEG_ZIGZAG[k];
                                coeff[zz] = val * (quants[qi][zz] as i32);
                                has_ac = true;
                            }
                            k += 1;
                        }

                        let mut block_px = [0u8; 64];
                        arm64_idct_8x8(&coeff, has_ac, &mut block_px);
                        for py in 0..8usize {
                            let dst_row = (bv * 8 + py) * pw + bh * 8;
                            let src_row = py * 8;
                            comp_buf[ci][dst_row..dst_row + 8]
                                .copy_from_slice(&block_px[src_row..src_row + 8]);
                        }
                    }
                }
            }

            let x_base = mx * mcu_w;
            let x_end = (x_base + mcu_w).min(width);
            for sy in y_base..y_end {
                let ly = sy - y_base;
                let row0 = ((ly * v_samp[0]) / max_v) * (h_samp[0] * 8);
                let row1 = if ncomp == 3 { ((ly * v_samp[1]) / max_v) * (h_samp[1] * 8) } else { 0 };
                let row2 = if ncomp == 3 { ((ly * v_samp[2]) / max_v) * (h_samp[2] * 8) } else { 0 };
                let fb_row = sy * FB_W;
                for sx in x_base..x_end {
                    let lx = sx - x_base;
                    let yv = comp_buf[0][row0 + (lx * h_samp[0]) / max_h];
                    fb[fb_row + sx] = if ncomp == 1 {
                        let g = yv as u32;
                        (g << 16) | (g << 8) | g
                    } else {
                        let cb = comp_buf[1][row1 + (lx * h_samp[1]) / max_h];
                        let cr = comp_buf[2][row2 + (lx * h_samp[2]) / max_h];
                        arm64_ycbcr_to_u32(yv, cb, cr)
                    };
                }
            }
        }
    }
    true
}

/// Applies subtle 4x4 Bayer sub-LSB debanding and gentle top/bottom protective twilight scrims
/// so Menu Bar (`y=0..24`) and Dock (`y=414..470`) read effortlessly without dimming central peaks.
fn apply_wallpaper_polish(fb: &mut [u32; FB_W * FB_H]) {
    const BAYER4_SUB: [i16; 16] = [
        -1, 1, -1, 1,
        1, -1, 1, -1,
        -1, 0, -1, 1,
        1, -1, 0, -1,
    ];
    const TOP_SCRIM_H: usize = 30;
    const BOT_SCRIM_START: usize = 414;
    const BOT_SCRIM_H: usize = FB_H - BOT_SCRIM_START;

    for y in 0..FB_H {
        let row = y * FB_W;
        let top_a = if y < TOP_SCRIM_H {
            (((TOP_SCRIM_H - y) * 44) / TOP_SCRIM_H) as u8
        } else {
            0
        };
        let bot_a = if y >= BOT_SCRIM_START {
            (((y - BOT_SCRIM_START) * 40) / BOT_SCRIM_H) as u8
        } else {
            0
        };
        let scrim_a = top_a.max(bot_a);
        let b_row = (y & 3) * 4;

        for x in 0..FB_W {
            let px = fb[row + x];
            let d = BAYER4_SUB[b_row + (x & 3)];
            let r = (((px >> 16) & 0xFF) as i16 + d).clamp(0, 255) as u32;
            let g = (((px >> 8) & 0xFF) as i16 + d).clamp(0, 255) as u32;
            let b = ((px & 0xFF) as i16 + d).clamp(0, 255) as u32;
            let mut c = (r << 16) | (g << 8) | b;
            if scrim_a > 0 {
                c = blend_pixel(c, 0x060A18, scrim_a);
            }
            fb[row + x] = c;
        }
    }
}

/// Lush 4x4 Bayer-dithered Sequoia twilight aurora procedural wallpaper (`640x480`).
fn render_gradient_wallpaper_640x480(fb: &mut [u32; FB_W * FB_H]) {
    const TOP_L: u32 = 0x102254;
    const TOP_R: u32 = 0x243A78;
    const MID_L: u32 = 0x4A2B8A;
    const MID_R: u32 = 0x7E3CA4;
    const HOR_L: u32 = 0xD86488;
    const HOR_R: u32 = 0xF89E68;
    const BOT_L: u32 = 0x2C1B4A;
    const BOT_R: u32 = 0x4C2B5E;
    const BAYER4: [i16; 16] = [
        -4, 0, -3, 1,
        2, -2, 3, -1,
        -3, 1, -4, 0,
        3, -1, 2, -2,
    ];

    for y in 0..FB_H {
        let (left_c, right_c) = if y < 188 {
            (lerp_color(TOP_L, MID_L, y, 188), lerp_color(TOP_R, MID_R, y, 188))
        } else if y < 356 {
            let t = y - 188;
            (lerp_color(MID_L, HOR_L, t, 168), lerp_color(MID_R, HOR_R, t, 168))
        } else {
            let t = y - 356;
            (
                lerp_color(HOR_L, BOT_L, t, FB_H - 356),
                lerp_color(HOR_R, BOT_R, t, FB_H - 356),
            )
        };
        let row = y * FB_W;
        let b_row = (y & 3) * 4;
        for x in 0..FB_W {
            let base = lerp_color(left_c, right_c, x, FB_W - 1);
            let d = BAYER4[b_row + (x & 3)];
            let r = (((base >> 16) & 0xFF) as i16 + d).clamp(0, 255) as u32;
            let g = (((base >> 8) & 0xFF) as i16 + d).clamp(0, 255) as u32;
            let b = ((base & 0xFF) as i16 + d).clamp(0, 255) as u32;
            fb[row + x] = (r << 16) | (g << 8) | b;
        }
    }

    draw_glow_orb(fb, 495, 278, 195, 0xFFB870, 112);
    draw_glow_orb(fb, 130, 128, 185, 0x58C4FF, 92);
    draw_glow_orb(fb, 330, 165, 165, 0x34D399, 64);

    // Per-pixel high-precision Q10 alpine mountain silhouettes
    for x in 0..FB_W {
        let tx = (x as i64 * 1024) / FB_W as i64;
        let d28 = (tx - 287).abs();
        let d55 = (tx - 563).abs();
        let d78 = (tx - 799).abs();
        let ridge_far = (362i64
            - ((d28 * d28) / 6710).min(24)
            + (if tx < 563 {
                (d55 * d55) / 10066
            } else {
                (d55 * d55) / 14680
            })
            - ((1024 - d78 * 2).max(0) * 18 / 1024))
            .clamp(310, 425) as usize;
        let d18 = (tx - 184).abs();
        let d84 = (tx - 860).abs();
        let d50 = (tx - 512).abs();
        let ridge_near = (402i64
            - ((461 - d18 * 2).max(0) * 28 / 461)
            - ((492 - d84 * 2).max(0) * 32 / 492)
            + (d50 * 6 / 512))
            .clamp(350, 450) as usize;

        for y in ridge_far.min(FB_H)..FB_H {
            let idx = y * FB_W + x;
            let depth = (y - ridge_far).min(24);
            let haze = (74 + (depth * 74) / 24) as u8;
            fb[idx] = blend_pixel(fb[idx], 0x261B4D, haze);
        }
        for y in ridge_near.min(FB_H)..FB_H {
            let idx = y * FB_W + x;
            fb[idx] = blend_pixel(fb[idx], 0x100E28, 178);
        }
    }
}

fn ensure_wallpaper_cached() -> Option<&'static [u32; FB_W * FB_H]> {
    let want = ACTIVE_WALLPAPER.load(Ordering::Acquire);
    if CACHED_WALL_READY.load(Ordering::Acquire) && CACHED_WALL_ID.load(Ordering::Acquire) == want {
        // SAFETY: `CACHED_WALL_FB` is populated for `want` before `CACHED_WALL_READY`/`ID` publish.
        return Some(unsafe { &*CACHED_WALL_FB.as_ptr() });
    }
    // SAFETY: Single-threaded EL1 rendering path initializes `CACHED_WALL_FB` before publishing.
    let cache = unsafe { &mut *CACHED_WALL_FB.as_ptr() };
    let ok = match ArmWallpaper::from_u8(want) {
        ArmWallpaper::Sequoia => decode_jpeg_wallpaper_640x480(ARM64_STUDIO_WALLPAPER_JPG, cache),
        ArmWallpaper::Silk => decode_jpeg_wallpaper_640x480(ARM64_SILK_WALLPAPER_JPG, cache),
        ArmWallpaper::Gradient => {
            render_gradient_wallpaper_640x480(cache);
            true
        }
    };
    if ok {
        apply_wallpaper_polish(cache);
        CACHED_WALL_ID.store(want, Ordering::Release);
        CACHED_WALL_READY.store(true, Ordering::Release);
        Some(unsafe { &*CACHED_WALL_FB.as_ptr() })
    } else {
        None
    }
}

/// Computes a fast FNV-1a signature over sampled pixels of the active decoded wallpaper cache.
pub(crate) fn wallpaper_cache_signature() -> u64 {
    let Some(buf) = ensure_wallpaper_cached() else {
        return 0;
    };
    let mut h: u64 = 0xCBF2_9CE4_8422_2325;
    let mut i = 0usize;
    while i < buf.len() {
        h ^= (buf[i] & 0x00FF_FFFF) as u64;
        h = h.wrapping_mul(0x0000_0100_0000_01B3);
        i += 257;
    }
    h
}

/// Returns whether the studio wallpaper JPEG has been decoded into `.bss` cache.
pub(crate) fn is_wallpaper_cached() -> bool {
    CACHED_WALL_READY.load(Ordering::Acquire)
}

/// Blits the cached 640x480 studio photograph into `dst[0..dw*dh]` using a fast slice copy
/// when dimensions match or pure-integer Q16 center-crop Cover-fit bilinear scaling otherwise.
pub(crate) fn blit_studio_wallpaper(dst: &mut [u32], dw: usize, dh: usize) -> bool {
    if dw == 0 || dh == 0 {
        return false;
    }
    let Some(total) = dw.checked_mul(dh) else {
        return false;
    };
    if dst.len() < total {
        return false;
    }
    let Some(src) = ensure_wallpaper_cached() else {
        return false;
    };

    if dw == FB_W && dh == FB_H {
        dst[..FB_W * FB_H].copy_from_slice(src);
        return true;
    }

    // Center-crop Cover fit preserving aspect ratio without distortion.
    let lhs = (FB_W as u64).saturating_mul(dh as u64);
    let rhs = (dw as u64).saturating_mul(FB_H as u64);
    let (crop_x, crop_y, crop_w, crop_h) = if lhs > rhs {
        let cw = ((FB_H as u64).saturating_mul(dw as u64) / (dh as u64)).clamp(1, FB_W as u64) as usize;
        ((FB_W - cw) / 2, 0usize, cw, FB_H)
    } else {
        let ch = ((FB_W as u64).saturating_mul(dh as u64) / (dw as u64)).clamp(1, FB_H as u64) as usize;
        (0usize, (FB_H - ch) / 2, FB_W, ch)
    };

    let step_x = ((crop_w as u64) << 16) / (dw as u64);
    let step_y = ((crop_h as u64) << 16) / (dh as u64);
    let min_sx = (crop_x as u64) << 16;
    let max_sx = ((crop_x + crop_w - 1) as u64) << 16;
    let min_sy = (crop_y as u64) << 16;
    let max_sy = ((crop_y + crop_h - 1) as u64) << 16;
    let base_sx = min_sx.saturating_add(step_x >> 1);
    let base_sy = min_sy.saturating_add(step_y >> 1);

    for dy in 0..dh {
        let sy_q16 = base_sy
            .saturating_add((dy as u64).saturating_mul(step_y))
            .saturating_sub(1 << 15)
            .clamp(min_sy, max_sy);
        let y0 = (sy_q16 >> 16) as usize;
        let y1 = (y0 + 1).min(FB_H - 1);
        let wy = ((sy_q16 >> 8) & 0xFF) as u32;
        let inv_wy = 256 - wy;
        let row0 = y0 * FB_W;
        let row1 = y1 * FB_W;
        let dst_row = dy * dw;

        let mut raw_sx = base_sx;
        for dx in 0..dw {
            let sx_q16 = raw_sx.saturating_sub(1 << 15).clamp(min_sx, max_sx);
            raw_sx = raw_sx.saturating_add(step_x);

            let x0 = (sx_q16 >> 16) as usize;
            let x1 = (x0 + 1).min(FB_W - 1);
            let wx = ((sx_q16 >> 8) & 0xFF) as u32;
            let inv_wx = 256 - wx;

            let p00 = src[row0 + x0];
            let p10 = src[row0 + x1];
            let p01 = src[row1 + x0];
            let p11 = src[row1 + x1];

            let w00 = inv_wx * inv_wy;
            let w10 = wx * inv_wy;
            let w01 = inv_wx * wy;
            let w11 = wx * wy;

            let r = (((p00 >> 16) & 0xFF) * w00
                + ((p10 >> 16) & 0xFF) * w10
                + ((p01 >> 16) & 0xFF) * w01
                + ((p11 >> 16) & 0xFF) * w11
                + 32_768)
                >> 16;
            let g = (((p00 >> 8) & 0xFF) * w00
                + ((p10 >> 8) & 0xFF) * w10
                + ((p01 >> 8) & 0xFF) * w01
                + ((p11 >> 8) & 0xFF) * w11
                + 32_768)
                >> 16;
            let b = ((p00 & 0xFF) * w00
                + (p10 & 0xFF) * w10
                + (p01 & 0xFF) * w01
                + (p11 & 0xFF) * w11
                + 32_768)
                >> 16;

            dst[dst_row + dx] = (r << 16) | (g << 8) | b;
        }
    }

    true
}

fn draw_wallpaper(fb: &mut [u32; FB_W * FB_H]) {
    if blit_studio_wallpaper(fb, FB_W, FB_H) {
        return;
    }
    render_gradient_wallpaper_640x480(fb);
    apply_wallpaper_polish(fb);
}

fn draw_glow_orb(
    fb: &mut [u32; FB_W * FB_H],
    cx: usize,
    cy: usize,
    radius: usize,
    color: u32,
    peak_alpha: u8,
) {
    let x0 = cx.saturating_sub(radius);
    let y0 = cy.saturating_sub(radius);
    let x1 = cx.saturating_add(radius).min(FB_W);
    let y1 = cy.saturating_add(radius).min(FB_H);
    let r2 = (radius * radius) as u64;
    if r2 == 0 {
        return;
    }
    for py in y0..y1 {
        let dy = (py as isize - cy as isize) as i64;
        let dy2 = (dy * dy) as u64;
        let row = py * FB_W;
        for px in x0..x1 {
            let dx = (px as isize - cx as isize) as i64;
            let d2 = (dx * dx) as u64 + dy2;
            if d2 >= r2 {
                continue;
            }
            let rem = r2 - d2;
            // Quadratic falloff: ((r^2 - d^2) / r^2)^2 in pure integer arithmetic
            let frac = (rem * 255) / r2;
            let quad = (frac * frac) / 255;
            let a = ((quad * (peak_alpha as u64)) / 255) as u8;
            if a > 0 {
                let idx = row + px;
                fb[idx] = blend_pixel(fb[idx], color, a);
            }
        }
    }
}

fn draw_status_bar(fb: &mut [u32; FB_W * FB_H], info: &DesktopTelemetry) {
    let pal = active_glass_palette();
    // Frosted translucent Apple Liquid Glass menu bar (`h=24`, balanced refraction opacity)
    draw_glass_panel_arm64(
        fb,
        0,
        0,
        FB_W,
        24,
        0,
        pal.menu_tint,
        pal.menu_alpha,
        false,
        0,
        0,
        0,
        0,
    );
    blend_rect(fb, 0, 23, FB_W, 1, pal.divider_col, pal.divider_alpha.saturating_add(8));

    let txt_sh = if pal.is_light { 0 } else { 112 };

    // Left: silky-smooth 14x16 Apple logo + bold WMOS ARM64 + quiet macOS menu items
    crate::icons::draw_apple_logo_slice(fb, FB_W, FB_H, 11, 5, pal.fg_primary);
    draw_text_aa_shadow(fb, FB_W, FB_H, 30, 8, 96, "WMOS ARM64", pal.fg_primary, true, txt_sh);
    draw_text_aa_shadow(fb, FB_W, FB_H, 126, 8, 40, "File", pal.fg_secondary, false, txt_sh);
    draw_text_aa_shadow(fb, FB_W, FB_H, 172, 8, 40, "View", pal.fg_secondary, false, txt_sh);
    draw_text_aa_shadow(fb, FB_W, FB_H, 218, 8, 56, "Window", pal.fg_secondary, false, txt_sh);

    // Right: cleanly spaced translucent status items with icons/dots and breathing room
    // Mathematical 640px layout check:
    //   Left ends at "Window" = 218 + 44 = 262px
    //   Right cluster = [CPU pill] · [MMU pill] · [Battery 100% pill] · [00:06]
    //   With "Cortex-A72": CPU pill starts at 321px -> 59px free gap (worst-case "Neoverse-N1": 49px >= 16px)
    let total_s = info.uptime_ms / 1000;
    let mins = (total_s / 60).min(99);
    let secs = total_s % 60;
    let mut clock_s = FixedBuf::<8>::new();
    let _ = write!(clock_s, "{:02}:{:02}", mins, secs);
    let clock_txt = clock_s.as_str();
    let clock_w = text_width_bold(clock_txt);
    let clock_x = FB_W.saturating_sub(14 + clock_w);
    draw_text_aa_shadow(fb, FB_W, FB_H, clock_x, 8, clock_w + 4, clock_txt, pal.fg_primary, true, txt_sh);

    // Subtle separator dot between Battery and Clock
    let sep3_x = clock_x.saturating_sub(9);
    fill_circle_aa_slice(fb, FB_W, FB_H, (sep3_x as i64) * 16 + 8, 12 * 16, 18, pal.fg_muted, 150);

    // Compact Apple battery glyph + percentage capsule (live from `soc::power_telemetry()`)
    let pwr = crate::soc::power_telemetry();
    let mut batt_s = FixedBuf::<8>::new();
    let _ = write!(batt_s, "{}%", pwr.battery_pct);
    let batt_txt = batt_s.as_str();
    let batt_item_w = 18 + 4 + text_width(batt_txt);
    let batt_pill_w = batt_item_w + 10;
    let batt_pill_x = sep3_x.saturating_sub(8 + batt_pill_w);
    let batt_x = batt_pill_x + 5;
    fill_rounded_rect(
        fb,
        batt_pill_x,
        4,
        batt_pill_w,
        16,
        8,
        pal.pill_bg,
        pal.pill_bg_alpha,
    );
    crate::icons::draw_battery_icon_slice(fb, FB_W, FB_H, batt_x, 7, pwr.battery_pct);
    if pal.is_light {
        stroke_rounded_rect(fb, batt_x, 7, 16, 9, 2, 0x334155, 165);
        fill_rounded_rect(fb, batt_x + 16, 9, 2, 5, 1, 0x475569, 165);
    }
    draw_text_aa_shadow(
        fb,
        FB_W,
        FB_H,
        batt_x + 22,
        8,
        text_width(batt_txt) + 4,
        batt_txt,
        pal.fg_primary,
        false,
        txt_sh,
    );

    // Subtle separator dot between MMU and Battery
    let sep2_x = batt_pill_x.saturating_sub(8);
    fill_circle_aa_slice(fb, FB_W, FB_H, (sep2_x as i64) * 16 + 8, 12 * 16, 18, pal.fg_muted, 150);

    // MMU status item (green/purple indicator dot + smooth AA label)
    let mmu_txt = if info.mmu_enabled { "MMU ON" } else { "EL1" };
    let mmu_dot_col = if info.mmu_enabled {
        pal.accent_green
    } else {
        pal.accent_purple
    };
    let mmu_item_w = 12 + text_width(mmu_txt);
    let mmu_pill_w = mmu_item_w + 10;
    let mmu_pill_x = sep2_x.saturating_sub(8 + mmu_pill_w);
    let mmu_x = mmu_pill_x + 5;
    fill_rounded_rect(
        fb,
        mmu_pill_x,
        4,
        mmu_pill_w,
        16,
        8,
        pal.pill_bg,
        pal.pill_bg_alpha,
    );
    fill_circle_aa_slice(
        fb,
        FB_W,
        FB_H,
        ((mmu_x + 3) as i64) * 16 + 8,
        12 * 16,
        34,
        mmu_dot_col,
        255,
    );
    draw_text_aa_shadow(fb, FB_W, FB_H, mmu_x + 12, 8, mmu_item_w, mmu_txt, pal.fg_primary, false, txt_sh);

    // Subtle separator dot between CPU and MMU
    let sep1_x = mmu_pill_x.saturating_sub(8);
    fill_circle_aa_slice(fb, FB_W, FB_H, (sep1_x as i64) * 16 + 8, 12 * 16, 18, pal.fg_muted, 150);

    // CPU silicon status item (crisp AA chip glyph + full CPU name)
    let cpu_txt = cpu_full_name(info.midr);
    let cpu_item_w = 14 + text_width(cpu_txt);
    let cpu_pill_w = cpu_item_w + 10;
    let cpu_pill_x = sep1_x.saturating_sub(8 + cpu_pill_w);
    let cpu_x = cpu_pill_x + 5;
    fill_rounded_rect(
        fb,
        cpu_pill_x,
        4,
        cpu_pill_w,
        16,
        8,
        pal.pill_bg,
        pal.pill_bg_alpha,
    );
    crate::icons::draw_chip_icon_slice(fb, FB_W, FB_H, cpu_x, 7, pal.accent_cyan);
    draw_text_aa_shadow(fb, FB_W, FB_H, cpu_x + 14, 8, cpu_item_w, cpu_txt, pal.fg_primary, false, txt_sh);
}

fn draw_inset_grouped_card(
    fb: &mut [u32; FB_W * FB_H],
    x: usize,
    y: usize,
    w: usize,
    h: usize,
    rows: &[(&str, &str, u32)],
) {
    let pal = active_glass_palette();
    // Soft translucent Apple Inset Grouped card surface (no heavy grey border box)
    fill_rounded_rect(fb, x, y, w, h, 11, pal.card_tint, pal.card_alpha);
    stroke_rounded_rect(fb, x, y, w, h, 11, pal.border_col, pal.border_alpha.min(44));

    if rows.is_empty() {
        return;
    }
    let row_h = h / rows.len();
    for (idx, &(label, value, val_color)) in rows.iter().enumerate() {
        let ry = y + idx * row_h;
        let ty = ry + row_h.saturating_sub(8) / 2;
        draw_text_aa(fb, FB_W, FB_H, x + 13, ty, w / 2, label, pal.fg_muted, false);
        let vx = x + w.saturating_sub(13 + text_width(value));
        draw_text_aa(fb, FB_W, FB_H, vx, ty, text_width(value) + 4, value, val_color, false);

        // Subtle 1px internal hairline row divider
        if idx + 1 < rows.len() {
            blend_rect(
                fb,
                x + 13,
                ry + row_h,
                w.saturating_sub(26),
                1,
                pal.divider_col,
                pal.divider_alpha,
            );
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_status_pill(
    fb: &mut [u32; FB_W * FB_H],
    x: usize,
    y: usize,
    w: usize,
    h: usize,
    text: &str,
    bg: u32,
    bg_alpha: u8,
    fg: u32,
    border_col: u32,
    border_alpha: u8,
    dot_col: u32,
) {
    let rad = h / 2;
    fill_rounded_rect(fb, x, y, w, h, rad, bg, bg_alpha);
    stroke_rounded_rect(fb, x, y, w, h, rad, border_col, border_alpha);

    // Optically center `[status dot + gap + label]` inside the capsule width `w`.
    let vis_text_w = text_width(text);
    let content_w = 4 + 5 + vis_text_w;
    let left_pad = w.saturating_sub(content_w) / 2;
    let dcx_q4 = ((x + left_pad + 2) as i64) * 16;
    let dcy_q4 = ((y * 2 + h) as i64) * 8 - 4;
    fill_circle_aa_slice(fb, FB_W, FB_H, dcx_q4, dcy_q4, 50, dot_col, 62);
    fill_circle_aa_slice(fb, FB_W, FB_H, dcx_q4, dcy_q4, 32, dot_col, 255);

    let ty = y + h.saturating_sub(8) / 2;
    draw_text_aa(fb, FB_W, FB_H, x + left_pad + 9, ty, w.saturating_sub(left_pad + 8), text, fg, false);
}

#[allow(clippy::too_many_arguments)]
fn draw_meter_bar(
    fb: &mut [u32; FB_W * FB_H],
    x: usize,
    y: usize,
    w: usize,
    label: &str,
    pct_text: &str,
    pct: usize,
    c0: u32,
    c1: u32,
) {
    let pal = active_glass_palette();
    draw_text_aa(fb, FB_W, FB_H, x, y, w, label, pal.fg_secondary, false);
    let px = x + w.saturating_sub(text_width(pct_text));
    draw_text_aa(fb, FB_W, FB_H, px, y, text_width(pct_text) + 4, pct_text, pal.fg_primary, false);

    let bar_y = y + 13;
    const BAR_H: usize = 8;
    const BAR_R: usize = 4;

    // Clearly visible full-width rounded translucent track
    fill_rounded_rect(fb, x, bar_y, w, BAR_H, BAR_R, pal.meter_track, pal.meter_track_alpha);
    stroke_rounded_rect(fb, x, bar_y, w, BAR_H, BAR_R, pal.border_col, pal.border_alpha.min(36));

    if pct > 0 && w >= 4 {
        let inner_x = x + 1;
        let inner_y = bar_y + 1;
        let inner_w = w - 2;
        const INNER_H: usize = BAR_H - 2;
        const INNER_R: usize = INNER_H / 2;
        let fill_w = ((inner_w * pct.min(100)) / 100).max(10).min(inner_w);
        let den = fill_w.saturating_sub(1).max(1);
        for dx in 0..fill_w {
            let col = lerp_color(c0, c1, dx, den);
            for dy in 0..INNER_H {
                let cov = rounded_rect_coverage(dx, dy, fill_w, INNER_H, INNER_R);
                if cov > 0 {
                    let shade = if dy == 1 && dx > 1 && dx + 2 < fill_w {
                        blend_pixel(col, 0xFFFFFF, 40)
                    } else {
                        col
                    };
                    blend_px(fb, inner_x + dx, inner_y + dy, shade, cov);
                }
            }
        }
    }
}

fn draw_hero_window(fb: &mut [u32; FB_W * FB_H], info: &DesktopTelemetry) {
    let pal = active_glass_palette();
    // Balanced 318px hero window centered cleanly between Menu Bar (`24`) and Dock (`414`)
    // so the vibrant twilight alpine peaks frame the Liquid Glass window top and bottom.
    const WX: usize = 44;
    const WY: usize = 58;
    const WW: usize = 552;
    const WH: usize = 318;
    const WR: usize = 16;
    const INNER_X: usize = WX + 16;
    const INNER_W: usize = WW - 32; // 520

    // Frosted Liquid Glass window with balanced lower tint opacity + curved top-corner refraction
    draw_glass_panel_arm64(
        fb,
        WX,
        WY,
        WW,
        WH,
        WR,
        pal.window_tint,
        pal.window_alpha,
        true,
        pal.border_alpha,
        14,
        7,
        104,
    );
    // Crisp dark outer contrast ring around window perimeter
    stroke_rounded_rect(
        fb,
        WX.saturating_sub(1),
        WY.saturating_sub(1),
        WW + 2,
        WH + 2,
        WR + 1,
        pal.outer_ring_col,
        pal.outer_ring_alpha,
    );

    // Clipped titlebar wash strictly inside WR rounded corners (zero sharp corner bleed)
    const TB_H: usize = 32;
    for ly in 1..TB_H {
        let py = WY + ly;
        let row = py * FB_W;
        for lx in 1..(WW - 1) {
            let cov = if ly < WR {
                rounded_rect_coverage(lx, ly, WW, WH, WR)
            } else {
                255
            };
            if cov > 0 {
                let eff_a = ((pal.title_wash_alpha as u32 * cov as u32 + 127) / 255) as u8;
                let idx = row + WX + lx;
                fb[idx] = blend_pixel(fb[idx], pal.title_wash_col, eff_a);
            }
        }
    }
    blend_rect(fb, WX + 1, WY + TB_H, WW - 2, 1, pal.divider_col, pal.divider_alpha);

    // Glossy rimmed macOS traffic lights (r=5) + Apple HIG horizontally centered window title
    draw_traffic_lights_slice(fb, FB_W, FB_H, WX + 20, WY + 16, 18, 5);
    const WIN_TITLE: &str = "ARM64 Silicon Shell";
    let title_x = WX + WW.saturating_sub(text_width_bold(WIN_TITLE)) / 2;
    draw_text_semibold(fb, title_x, WY + 12, WIN_TITLE, pal.fg_primary);

    // Refined frosted translucent Apple pill (`640x480 · v87.0.0`, replacing loud electric-blue pill)
    let mut res_pill = FixedBuf::<28>::new();
    let _ = write!(res_pill, "{}x{} \u{00B7} v87.0.0", info.gpu_res.0, info.gpu_res.1);
    let rp_txt = res_pill.as_str();
    let rp_w = 24 + text_width(rp_txt);
    draw_status_pill(
        fb,
        INNER_X + INNER_W - rp_w,
        WY + 7,
        rp_w,
        18,
        rp_txt,
        pal.pill_bg,
        pal.pill_bg_alpha.saturating_add(12),
        pal.fg_secondary,
        pal.border_col,
        pal.pill_border_alpha,
        pal.accent_green,
    );

    // Section caption (symmetrically inset 18px on both sides using char-accurate text width)
    let cpu_name = cpu_full_name(info.midr);
    draw_text_aa(fb, FB_W, FB_H, WX + 18, WY + 41, 160, "SYSTEM TELEMETRY", pal.fg_muted, false);
    let mut sub_hdr = FixedBuf::<28>::new();
    let _ = write!(sub_hdr, "{} \u{00B7} AVF EL{}", cpu_name, info.el);
    let sh_txt = sub_hdr.as_str();
    draw_text_aa(
        fb,
        FB_W,
        FB_H,
        WX + WW - 18 - text_width(sh_txt),
        WY + 41,
        text_width(sh_txt) + 4,
        sh_txt,
        pal.fg_muted,
        false,
    );

    // Two clean Apple Inset Grouped telemetry surfaces (6 live rows, subtle hairline dividers)
    let mut el_val = FixedBuf::<16>::new();
    let _ = write!(el_val, "EL{} {}", info.el, cpu_short_name(info.midr));

    let mut midr_val = FixedBuf::<16>::new();
    let _ = write!(midr_val, "{:#010x}", info.midr);

    let mut timer_val = FixedBuf::<16>::new();
    let _ = write!(timer_val, "{} MHz", info.timer_mhz);

    let mut virtio_val = FixedBuf::<16>::new();
    let _ = write!(virtio_val, "{} active", info.virtio_active);

    let mut gpu_val = FixedBuf::<20>::new();
    let _ = write!(gpu_val, "{}x{} 2D v{}", info.gpu_res.0, info.gpu_res.1, info.gpu_ver);

    let sha_val = if info.sha256_ok { "FIPS PASS" } else { "FAILED" };
    let sha_col = if info.sha256_ok {
        pal.accent_green
    } else {
        pal.accent_red
    };

    let left_rows: [(&str, &str, u32); 3] = [
        ("Exec Level", el_val.as_str(), pal.accent_cyan),
        ("ARM Timer", timer_val.as_str(), pal.accent_amber),
        ("GPU Scanout", gpu_val.as_str(), pal.accent_blue),
    ];
    let right_rows: [(&str, &str, u32); 3] = [
        ("CPU MIDR", midr_val.as_str(), pal.accent_purple),
        ("VirtIO Bus", virtio_val.as_str(), pal.accent_green),
        ("SHA-256", sha_val, sha_col),
    ];

    draw_inset_grouped_card(fb, INNER_X, WY + 54, 252, 88, &left_rows);
    draw_inset_grouped_card(fb, INNER_X + 268, WY + 54, 252, 88, &right_rows);

    // 4 Clean Status Pill Badges distributed across exact INNER_X..INNER_X+INNER_W span
    let mut mmu_badge = FixedBuf::<16>::new();
    if info.mmu_enabled {
        let _ = write!(mmu_badge, "MMU ON \u{00B7} EL{}", info.el);
    } else {
        let _ = write!(mmu_badge, "ARM64 \u{00B7} EL{}", info.el);
    }
    let sha_badge = if info.sha256_ok {
        "SHA-256 Verified"
    } else {
        "SHA-256 Failed"
    };

    const PILL_Y: usize = WY + 152;
    const PILL_H: usize = 22;
    const PILL_GAP: usize = 8;
    let pill_a: u8 = if pal.is_light { 128 } else { 132 };
    let pills: [(&str, u32, u32, u32); 4] = if pal.is_light {
        [
            ("VirtIO-GPU 2D", 0xE0F2FE, 0x0369A1, 0x0284C7),
            (
                mmu_badge.as_str(),
                if info.mmu_enabled { 0xCCFBF1 } else { 0xEDE9FE },
                if info.mmu_enabled { 0x0F766E } else { 0x6D28D9 },
                if info.mmu_enabled { 0x0D9488 } else { 0x7C3AED },
            ),
            (
                sha_badge,
                if info.sha256_ok { 0xD1FAE5 } else { 0xFFE4E6 },
                if info.sha256_ok { 0x047857 } else { 0xBE123C },
                if info.sha256_ok { 0x059669 } else { 0xE11D48 },
            ),
            ("PSCI Power", 0xFEF3C7, 0xB45309, 0xD97706),
        ]
    } else {
        [
            ("VirtIO-GPU 2D", 0x0C3C5E, 0xBAE6FD, 0x38BDF8),
            (
                mmu_badge.as_str(),
                if info.mmu_enabled { 0x114E4A } else { 0x2E1D5B },
                if info.mmu_enabled { 0x99F6E4 } else { 0xDDD6FE },
                if info.mmu_enabled { 0x2DD4BF } else { 0xA78BFA },
            ),
            (
                sha_badge,
                if info.sha256_ok { 0x0B3D2E } else { 0x4C1124 },
                if info.sha256_ok { 0xA7F3D0 } else { 0xFECDD3 },
                if info.sha256_ok { 0x34D399 } else { 0xFB7185 },
            ),
            ("PSCI Power", 0x452A0B, 0xFDE68A, 0xFBBF24),
        ]
    };

    let total_text_w: usize = pills.iter().map(|&(t, _, _, _)| text_width(t)).sum();
    let total_gaps = PILL_GAP * (pills.len() - 1);
    let pad_pool = INNER_W.saturating_sub(total_text_w + total_gaps);
    let pad_each = pad_pool / pills.len();
    let pad_rem = pad_pool % pills.len();
    let mut pill_x = INNER_X;
    for (idx, &(label, bg, fg, dot)) in pills.iter().enumerate() {
        let extra = if idx < pad_rem { 1 } else { 0 };
        let pw = text_width(label) + pad_each + extra;
        draw_status_pill(fb, pill_x, PILL_Y, pw, PILL_H, label, bg, pill_a, fg, fg, 42, dot);
        pill_x += pw + PILL_GAP;
    }

    // Bottom Live Telemetry Cards (`WY + 186 .. WY + 302`, crisp 16px bottom inner margin)
    let heap_pct = if info.heap_total_kib > 0 {
        let raw = (info.heap_used_kib.saturating_mul(100)) / info.heap_total_kib;
        if info.heap_used_kib > 0 && raw == 0 {
            1
        } else {
            raw.min(100)
        }
    } else {
        0
    };
    let virtio_pct = ((info.virtio_active.saturating_mul(100)) / 4).min(100);
    let vfs_pct = ((info.vfs_files.saturating_mul(100)) / 16).min(100);
    let mmu_gpu_pct = (if info.mmu_enabled { 50 } else { 0 })
        + (if info.gpu_res.0 > 0 && info.gpu_res.1 > 0 { 50 } else { 0 });

    let mut virtio_bar_txt = FixedBuf::<16>::new();
    let _ = write!(virtio_bar_txt, "{}/4 {}%", info.virtio_active, virtio_pct);

    let mut heap_lbl = FixedBuf::<20>::new();
    let _ = write!(heap_lbl, "Heap {}/{}K", info.heap_used_kib, info.heap_total_kib);
    let mut heap_pct_txt = FixedBuf::<8>::new();
    let _ = write!(heap_pct_txt, "{}%", heap_pct);

    let mut vfs_pct_txt = FixedBuf::<16>::new();
    let _ = write!(vfs_pct_txt, "{} ({}%)", info.vfs_files, vfs_pct);

    const BOT_Y: usize = WY + 186;
    const BOT_H: usize = 116;
    const BOT_W: usize = 252;

    // Left bottom card: SILICON & VIRTIO BUS
    fill_rounded_rect(fb, WX + 16, BOT_Y, BOT_W, BOT_H, 11, pal.card_tint, pal.card_alpha);
    stroke_rounded_rect(fb, WX + 16, BOT_Y, BOT_W, BOT_H, 11, pal.border_col, pal.border_alpha.min(44));
    draw_text_aa(fb, FB_W, FB_H, WX + 30, BOT_Y + 12, BOT_W - 28, "SILICON & VIRTIO BUS", pal.fg_muted, false);
    blend_rect(fb, WX + 30, BOT_Y + 26, BOT_W - 28, 1, pal.divider_col, pal.divider_alpha);
    draw_meter_bar(
        fb,
        WX + 30,
        BOT_Y + 36,
        BOT_W - 28,
        cpu_name,
        if info.mmu_enabled { "MMU+2D" } else { "EL1+2D" },
        mmu_gpu_pct,
        0x38BDF8,
        0x6366F1,
    );
    draw_meter_bar(
        fb,
        WX + 30,
        BOT_Y + 74,
        BOT_W - 28,
        "VirtIO Dev",
        virtio_bar_txt.as_str(),
        virtio_pct,
        0x10B981,
        0x34D399,
    );

    // Right bottom card: LIVE HEAP & VFS
    fill_rounded_rect(fb, WX + 284, BOT_Y, BOT_W, BOT_H, 11, pal.card_tint, pal.card_alpha);
    stroke_rounded_rect(fb, WX + 284, BOT_Y, BOT_W, BOT_H, 11, pal.border_col, pal.border_alpha.min(44));
    draw_text_aa(fb, FB_W, FB_H, WX + 298, BOT_Y + 12, BOT_W - 28, "LIVE HEAP & VFS", pal.fg_muted, false);
    blend_rect(fb, WX + 298, BOT_Y + 26, BOT_W - 28, 1, pal.divider_col, pal.divider_alpha);
    draw_meter_bar(
        fb,
        WX + 298,
        BOT_Y + 36,
        BOT_W - 28,
        heap_lbl.as_str(),
        heap_pct_txt.as_str(),
        heap_pct,
        0xA855F7,
        0xF472B6,
    );
    draw_meter_bar(
        fb,
        WX + 298,
        BOT_Y + 74,
        BOT_W - 28,
        "VFS Files",
        vfs_pct_txt.as_str(),
        vfs_pct,
        0xF59E0B,
        0xFBBF24,
    );
}

const DOCK_ICON_SZ: usize = 36;

fn draw_dock(fb: &mut [u32; FB_W * FB_H]) {
    let pal = active_glass_palette();
    const DW: usize = 322;
    const DH: usize = 56;
    const DX: usize = (FB_W - DW) / 2; // 159
    const DY: usize = FB_H - DH - 10;  // 414..470

    // Frosted Liquid Glass Dock capsule with lower translucent tint & curved top specular refraction
    draw_glass_panel_arm64(
        fb,
        DX,
        DY,
        DW,
        DH,
        18,
        pal.dock_tint,
        pal.dock_alpha,
        true,
        pal.border_alpha,
        10,
        5,
        88,
    );

    // 5 primary icons (36x36, 12px gap) + frosted 1px vertical divider + Settings
    let ix0 = DX + 18;
    let iy = DY + 7; // 421..457 -> 13px bottom margin inside Dock
    let step = DOCK_ICON_SZ + 12; // 48

    crate::icons::draw_icon_finder(fb, FB_W, FB_H, ix0, iy, DOCK_ICON_SZ);
    crate::icons::draw_icon_terminal(fb, FB_W, FB_H, ix0 + step, iy, DOCK_ICON_SZ);
    crate::icons::draw_icon_photos(fb, FB_W, FB_H, ix0 + step * 2, iy, DOCK_ICON_SZ);
    crate::icons::draw_icon_safari(fb, FB_W, FB_H, ix0 + step * 3, iy, DOCK_ICON_SZ);
    crate::icons::draw_icon_activity(fb, FB_W, FB_H, ix0 + step * 4, iy, DOCK_ICON_SZ);

    // Subtle 1px vertical frosted Dock divider
    let div_x = ix0 + step * 4 + DOCK_ICON_SZ + 10;
    blend_rect(fb, div_x, iy + 4, 1, DOCK_ICON_SZ - 8, pal.divider_col, 56);

    // Settings icon after divider
    let settings_x = div_x + 11;
    crate::icons::draw_icon_settings(fb, FB_W, FB_H, settings_x, iy, DOCK_ICON_SZ);

    // Soft anti-aliased 4px frosted-white circular running dot cleanly centered beneath Terminal
    let dot_cy_q4 = ((DY + DH - 6) as i64) * 16 + 8;
    let terminal_ix = ix0 + step;
    let dot_cx_q4 = ((terminal_ix + DOCK_ICON_SZ / 2) as i64) * 16;
    crate::icons::fill_circle_shaded_slice(
        fb,
        FB_W,
        FB_H,
        dot_cx_q4,
        dot_cy_q4,
        46,
        pal.dot_col,
        pal.dot_col,
        pal.dot_col,
        54,
    );
    crate::icons::fill_circle_shaded_slice(
        fb,
        FB_W,
        FB_H,
        dot_cx_q4,
        dot_cy_q4,
        32,
        pal.dot_col,
        pal.dot_col,
        pal.fg_secondary,
        238,
    );
}

/// Renders the complete Apple Liquid Glass ARM64 graphical desktop into `fb` (`640x480` `B8G8R8X8`).
pub fn render_desktop(fb: &mut [u32; 640 * 480], info: &DesktopTelemetry) {
    draw_wallpaper(fb);
    draw_status_bar(fb, info);
    draw_hero_window(fb, info);
    draw_dock(fb);
}
