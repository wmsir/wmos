//! Native ARM64 Apple Liquid Glass Graphical Desktop Renderer (`640x480` `B8G8R8X8`, `#![no_std]`, zero-float, zero-alloc).
//!
//! Renders an Apple macOS Tahoe / Sequoia-inspired Liquid Glass desktop directly into the static `.bss` framebuffer:
//! - Cached decoded 640x480 studio photograph wallpaper (with smooth pure-integer fallback gradient)
//! - Authentic translucent frosted macOS menu bar (`h=24`) with Apple-inspired emblem and spaced status items
//! - Zero-alloc separable horizontal+vertical box-blurred Liquid Glass panels with curved specular highlights & soft outer shadows
//! - Apple Inset Grouped translucent telemetry surfaces with subtle hairline row dividers and high-contrast meter tracks
//! - Floating frosted-glass HIG Dock with 6 G2 superellipse squircle icons, translucent divider, Sequoia frosted-mesh Trash, and active indicator dots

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

/// Renders macOS glossy rimmed traffic lights (`r=5` hero, `r=4` desktop, `r=3` compact)
/// using smooth 256-level analytical SDF circles, subtle dark 1px outer rims, radial depth,
/// and top-left specular gloss highlights.
pub(crate) fn draw_traffic_lights_slice(
    fb: &mut [u32],
    stride: usize,
    fb_h: usize,
    x: usize,
    cy: usize,
    spacing: usize,
    r: usize,
) {
    if stride == 0 || fb_h == 0 || r == 0 {
        return;
    }
    let eff_h = fb_h.min(fb.len() / stride);
    if eff_h == 0 {
        return;
    }
    // (dark_outer_rim, top_highlight, vibrant_core, lower_shade)
    let lights: [(u32, u32, u32, u32); 3] = [
        (0xBD3028, 0xFF837B, 0xFF5F56, 0xE03E36), // Red (Close)
        (0xB8800E, 0xFFD673, 0xFFBD2E, 0xDF9C14), // Yellow (Minimize)
        (0x148A26, 0x62E876, 0x27C93F, 0x1AAB30), // Green (Zoom)
    ];
    let r_q4 = (r as i64) * 16;
    let inner_r_q4 = (r_q4 - 14).max(16);

    for (i, &(rim_col, hi_col, core_col, lo_col)) in lights.iter().enumerate() {
        let cx = x + i * spacing;
        let cx_q4 = (cx as i64) * 16 + 8;
        let cy_q4 = (cy as i64) * 16 + 8;
        let reach = r_q4 + 20;
        let min_x = ((cx_q4 - reach) / 16).max(0) as usize;
        let min_y = ((cy_q4 - reach) / 16).max(0) as usize;
        let max_x = (((cx_q4 + reach + 15) / 16).max(0) as usize).min(stride);
        let max_y = (((cy_q4 + reach + 15) / 16).max(0) as usize).min(eff_h);

        let hx = cx_q4 - (r_q4 * 30) / 100;
        let hy = cy_q4 - (r_q4 * 34) / 100;
        let gloss_r_q4 = ((r_q4 * 34) / 100).max(14);
        let shade_span = ((r_q4 * 155) / 100).max(1);

        for py in min_y..max_y {
            let qy = (py as i64) * 16 + 8;
            let dy = qy - cy_q4;
            let dy2 = dy * dy;
            let dhy = qy - hy;
            let dhy2 = dhy * dhy;
            let row = py * stride;

            for px in min_x..max_x {
                let qx = (px as i64) * 16 + 8;
                let dx = qx - cx_q4;
                let dist = isqrt_u64((dx * dx + dy2) as u64) as i64;
                let outer_cov = sdf_smooth_cov_q4(dist - r_q4);
                if outer_cov == 0 {
                    continue;
                }
                let inner_cov = sdf_smooth_cov_q4(dist - inner_r_q4);
                let dhx = qx - hx;
                let d_hl = isqrt_u64((dhx * dhx + dhy2) as u64) as i64;
                let t = ((d_hl * 255) / shade_span).clamp(0, 255) as usize;
                let mut core_px = if t <= 110 {
                    lerp_color(hi_col, core_col, t, 110)
                } else {
                    lerp_color(core_col, lo_col, t - 110, 145)
                };
                if d_hl < gloss_r_q4 {
                    let g_rem = (gloss_r_q4 - d_hl) as u64;
                    let ga = ((g_rem * g_rem * 155) / (gloss_r_q4 * gloss_r_q4) as u64) as u8;
                    if ga > 0 {
                        core_px = blend_pixel(core_px, 0xFFFFFF, ga);
                    }
                }
                let col = blend_pixel(rim_col, core_px, inner_cov);
                let idx = row + px;
                if idx < fb.len() {
                    fb[idx] = blend_pixel(fb[idx], col, outer_cov);
                }
            }
        }
    }
}

/// 32x32 supersampled 8-bit smooth anti-aliased `13x15` Apple silhouette alpha mask (`0..=255`),
/// with cleanly detached tilted upper-right leaf (pure air separation above the cleft), smooth
/// rounded shoulders, crisp circular right bite, and 100% mirror-symmetric rounded twin lower lobes.
const APPLE_GLYPH_MASK_13X15: [[u8; 13]; 15] = [
    [0, 0, 0, 0, 0, 0, 7, 186, 254, 14, 0, 0, 0],
    [0, 0, 0, 0, 0, 0, 111, 255, 176, 0, 0, 0, 0],
    [0, 0, 0, 0, 0, 0, 147, 159, 15, 0, 0, 0, 0],
    [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
    [0, 0, 92, 183, 189, 113, 10, 113, 189, 183, 92, 0, 0],
    [0, 124, 255, 255, 255, 255, 243, 255, 255, 255, 191, 22, 0],
    [5, 244, 255, 255, 255, 255, 255, 255, 255, 201, 5, 0, 0],
    [13, 255, 255, 255, 255, 255, 255, 255, 255, 105, 0, 0, 0],
    [0, 194, 255, 255, 255, 255, 255, 255, 255, 105, 0, 0, 0],
    [0, 62, 255, 255, 255, 255, 255, 255, 255, 201, 5, 0, 0],
    [0, 0, 208, 255, 255, 255, 255, 255, 255, 255, 160, 0, 0],
    [0, 0, 160, 255, 255, 255, 255, 255, 255, 255, 160, 0, 0],
    [0, 0, 113, 255, 255, 255, 255, 255, 255, 255, 113, 0, 0],
    [0, 0, 18, 226, 255, 254, 169, 254, 255, 226, 18, 0, 0],
    [0, 0, 0, 23, 106, 58, 0, 58, 106, 23, 0, 0, 0],
];

/// Renders the supersampled 8-bit smooth anti-aliased Apple silhouette optically centered at `(x, y)`.
pub(crate) fn draw_apple_glyph_slice(
    fb: &mut [u32],
    stride: usize,
    fb_h: usize,
    x: usize,
    y: usize,
    color: u32,
) {
    if stride == 0 || fb_h == 0 || x >= stride || y >= fb_h {
        return;
    }
    let eff_h = fb_h.min(fb.len() / stride);
    if eff_h == 0 || y >= eff_h {
        return;
    }
    let bright = (((color >> 16) & 0xFF) + ((color >> 8) & 0xFF) + (color & 0xFF)) > 380;

    if bright {
        for (dy, row_mask) in APPLE_GLYPH_MASK_13X15.iter().enumerate() {
            let py = y + dy + 1;
            if py >= eff_h {
                break;
            }
            let row = py * stride;
            for (dx, &a) in row_mask.iter().enumerate() {
                if a == 0 {
                    continue;
                }
                let px = x + dx;
                if px < stride {
                    let sh = ((a as u16 * 72 + 127) / 255) as u8;
                    if sh > 0 {
                        let idx = row + px;
                        fb[idx] = blend_pixel(fb[idx], 0x020610, sh);
                    }
                }
            }
        }
    }

    for (dy, row_mask) in APPLE_GLYPH_MASK_13X15.iter().enumerate() {
        let py = y + dy;
        if py >= eff_h {
            break;
        }
        let row = py * stride;
        for (dx, &a) in row_mask.iter().enumerate() {
            if a == 0 {
                continue;
            }
            let px = x + dx;
            if px < stride {
                let idx = row + px;
                fb[idx] = blend_pixel(fb[idx], color, a);
            }
        }
    }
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

// ============================================================================
// v90 Pure-Integer Apple-Parity G2 Squircle, 7-Icon Dock, Menu & SF Symbol Engine
// ============================================================================

/// Exact pure-integer 128-bit floor square root (Newton-Raphson, zero floating point).
#[inline]
fn isqrt_u128(n: u128) -> u128 {
    if n < 2 {
        return n;
    }
    let shift = (128 - n.leading_zeros() + 1) / 2;
    let mut x = 1u128 << shift;
    loop {
        let y = (x + n / x) >> 1;
        if y >= x {
            return x;
        }
        x = y;
    }
}

/// Exact Q14 (`16384 = 1.0`) sine lookup table for `0..=90` integer degrees.
const V90_SIN_Q14: [i32; 91] = [
    0, 286, 572, 857, 1143, 1428, 1713, 1997, 2280, 2563, 2845, 3126, 3406, 3686, 3964, 4240,
    4516, 4790, 5063, 5334, 5604, 5872, 6138, 6402, 6664, 6924, 7182, 7438, 7692, 7943, 8192,
    8438, 8682, 8923, 9162, 9397, 9630, 9860, 10087, 10311, 10531, 10749, 10963, 11174, 11381,
    11585, 11786, 11982, 12176, 12365, 12551, 12733, 12911, 13085, 13255, 13421, 13583, 13741,
    13894, 14044, 14189, 14330, 14466, 14598, 14726, 14849, 14968, 15082, 15191, 15296, 15396,
    15491, 15582, 15668, 15749, 15826, 15897, 15964, 16026, 16083, 16135, 16182, 16225, 16262,
    16294, 16322, 16344, 16362, 16374, 16382, 16384,
];

#[inline]
fn v90_sin_q14(deg: i32) -> i64 {
    let mut a = deg % 360;
    if a < 0 {
        a += 360;
    }
    let v = if a <= 90 {
        V90_SIN_Q14[a as usize]
    } else if a <= 180 {
        V90_SIN_Q14[(180 - a) as usize]
    } else if a <= 270 {
        -V90_SIN_Q14[(a - 180) as usize]
    } else {
        -V90_SIN_Q14[(360 - a) as usize]
    };
    v as i64
}

#[inline]
fn v90_cos_q14(deg: i32) -> i64 {
    v90_sin_q14(deg + 90)
}

#[inline]
fn v90_q14_mul(v: i64, trig_q14: i64) -> i64 {
    let prod = v * trig_q14;
    if prod >= 0 {
        (prod + 8_192) / 16_384
    } else {
        (prod - 8_192) / 16_384
    }
}

/// Pure-integer cubic Hermite smoothstep AA coverage (`0..=255`) over `[-11..+11]` Q4 subpixels.
#[inline]
pub(crate) fn sdf_smooth_cov_q4(sd_q4: i64) -> u8 {
    if sd_q4 <= -11 {
        255
    } else if sd_q4 >= 11 {
        0
    } else {
        let t = (11 - sd_q4) as u64;
        let num = t * t * (66 - 2 * t) * 255 + 5_324;
        (num / 10_648).min(255) as u8
    }
}

/// Pure-integer configurable-width cubic Hermite smoothstep AA coverage (`0..=255`)
/// over `[-half_band_q4..+half_band_q4]` Q4 subpixels.
#[inline]
fn sdf_smooth_cov_band_q4(sd_q4: i64, half_band_q4: i64) -> u8 {
    if half_band_q4 <= 0 {
        return if sd_q4 <= 0 { 255 } else { 0 };
    }
    if sd_q4 <= -half_band_q4 {
        255
    } else if sd_q4 >= half_band_q4 {
        0
    } else {
        let t = (half_band_q4 - sd_q4) as u64;
        let d = (half_band_q4 * 2) as u64;
        let den = d * d * d;
        let num = t * t * (3 * d - 2 * t) * 255 + den / 2;
        (num / den).min(255) as u8
    }
}

#[inline]
fn v90_eff_h(fb_len: usize, fb_w: usize, fb_h: usize) -> usize {
    if fb_w == 0 || fb_h == 0 || fb_len == 0 {
        0
    } else {
        fb_h.min(fb_len / fb_w)
    }
}

#[inline]
fn v90_pixel_luma(px: u32) -> u32 {
    let r = (px >> 16) & 0xFF;
    let g = (px >> 8) & 0xFF;
    let b = px & 0xFF;
    (r * 77 + g * 150 + b * 29) >> 8
}

#[inline]
fn v90_point_seg_dist2_q4(px: i64, py: i64, ax: i64, ay: i64, bx: i64, by: i64) -> u64 {
    let vx = bx - ax;
    let vy = by - ay;
    let qx = px - ax;
    let qy = py - ay;
    let len2 = vx * vx + vy * vy;
    let (dx, dy) = if len2 == 0 {
        (qx, qy)
    } else {
        let t_num = (qx * vx + qy * vy).clamp(0, len2);
        let cx = (vx * t_num) / len2;
        let cy = (vy * t_num) / len2;
        (qx - cx, qy - cy)
    };
    (dx * dx + dy * dy) as u64
}

/// Analytical Euclidean signed distance (in Q4 subpixels) to a true Apple G2 continuous
/// superellipse squircle `|u|^5 + |v|^5 = a^5` centered at `(cx_q4, cy_q4)` with half-size `half_q4`.
/// Matches Apple's continuous corner diagonal inset (`12.94%` vs `13.1%`) with smooth curvature everywhere.
#[inline]
pub(crate) fn g2_squircle_sdf_q4(
    px_q4: i64,
    py_q4: i64,
    cx_q4: i64,
    cy_q4: i64,
    half_q4: i64,
) -> i64 {
    let a = half_q4.max(16) as i128;
    let u = (px_q4 - cx_q4).abs() as i128;
    let v = (py_q4 - cy_q4).abs() as i128;
    if u > a * 2 || v > a * 2 {
        return (u.max(v) - a) as i64;
    }
    let u2 = u * u;
    let u4 = u2 * u2;
    let u5 = u4 * u;
    let v2 = v * v;
    let v4 = v2 * v2;
    let v5 = v4 * v;
    let a2 = a * a;
    let a4 = a2 * a2;
    let a5 = a4 * a;
    let f = u5 + v5 - a5;
    let g_sq = (u4 as u128) * (u4 as u128) + (v4 as u128) * (v4 as u128);
    if g_sq == 0 {
        return -half_q4;
    }
    let grad = (5u128 * isqrt_u128(g_sq)).max(1) as i128;
    (f / grad).clamp(-a, a * 2) as i64
}

/// Smooth 256-level analytical G2 continuous superellipse squircle coverage (`0..=255`) for `(lx, ly)` in `size x size`.
#[inline]
pub(crate) fn g2_squircle_coverage(lx: usize, ly: usize, size: usize) -> u8 {
    if size == 0 {
        return 0;
    }
    let cx_q4 = (size as i64) * 8;
    let half_q4 = cx_q4.saturating_sub(4).max(8);
    let px_q4 = (lx as i64) * 16 + 8;
    let py_q4 = (ly as i64) * 16 + 8;
    sdf_smooth_cov_q4(g2_squircle_sdf_q4(px_q4, py_q4, cx_q4, cx_q4, half_q4))
}

/// Soft downward ambient contact shadow beneath a G2 superellipse Dock icon (zero interior darkening).
pub(crate) fn draw_g2_contact_shadow_slice(
    fb: &mut [u32],
    fb_w: usize,
    fb_h: usize,
    x: usize,
    y: usize,
    size: usize,
) {
    let eff_h = v90_eff_h(fb.len(), fb_w, fb_h);
    if eff_h == 0 || size < 10 || x >= fb_w || y >= eff_h {
        return;
    }
    let spread = (size / 8).clamp(3, 5);
    let dy_px = (size / 15).clamp(2, 3);
    let spread_q4 = (spread as i64) * 16;
    let cx_q4 = (x as i64) * 16 + (size as i64) * 8;
    let cy_q4 = (y as i64) * 16 + (size as i64) * 8;
    let half_q4 = ((size as i64) * 8 - 4).max(16);
    let sh_cy_q4 = cy_q4 + (dy_px as i64) * 16;
    let sh_half_q4 = (half_q4 * 96) / 100;

    let min_x = x.saturating_sub(spread);
    let min_y = y.saturating_sub(1);
    let max_x = x.saturating_add(size).saturating_add(spread).min(fb_w);
    let max_y = y
        .saturating_add(size)
        .saturating_add(dy_px)
        .saturating_add(spread)
        .min(eff_h);

    for py in min_y..max_y {
        let qy = (py as i64) * 16 + 8;
        let row = py * fb_w;
        for px in min_x..max_x {
            let qx = (px as i64) * 16 + 8;
            let icon_sd = g2_squircle_sdf_q4(qx, qy, cx_q4, cy_q4, half_q4);
            let icon_cov = sdf_smooth_cov_q4(icon_sd);
            if icon_cov == 255 {
                continue;
            }
            let sh_sd = g2_squircle_sdf_q4(qx, qy, cx_q4, sh_cy_q4, sh_half_q4);
            if sh_sd >= spread_q4 {
                continue;
            }
            let rem = (spread_q4 - sh_sd.max(0)) as u64;
            let frac = (rem * 255) / (spread_q4 as u64);
            let quad = (frac * frac) / 255;
            // Tighter contact occlusion right under the lower lip + softer ambient bloom
            let peak: u64 = if py >= y + size.saturating_sub(2) && py <= y + size + dy_px {
                92
            } else {
                64
            };
            let inv_icon = (255 - icon_cov) as u64;
            let a = ((quad * peak * inv_icon) / (255 * 255)) as u8;
            if a > 0 {
                let idx = row + px;
                fb[idx] = blend_pixel(fb[idx], 0x02050D, a);
            }
        }
    }
}

/// Crisp 1px top-edge white inner specular highlight rim (~20..26% alpha fading smoothly down
/// upper shoulders) + subtle dark bottom inner bevel, driven by exact G2 superellipse SDF.
#[allow(clippy::too_many_arguments)]
pub(crate) fn stroke_g2_squircle_rim_slice(
    fb: &mut [u32],
    fb_w: usize,
    fb_h: usize,
    x: usize,
    y: usize,
    size: usize,
    top_spec_alpha: u8,
    bot_bevel_alpha: u8,
) {
    let eff_h = v90_eff_h(fb.len(), fb_w, fb_h);
    if eff_h == 0 || size < 10 || x >= fb_w || y >= eff_h {
        return;
    }
    let cx_q4 = (size as i64) * 8;
    let half_q4 = cx_q4.saturating_sub(4).max(8);
    let x1 = x.saturating_add(size).min(fb_w);
    let y1 = y.saturating_add(size).min(eff_h);
    let top_fade_end = ((size * 52) / 100).max(1);
    let bot_start = ((size * 70) / 100).min(size.saturating_sub(1));
    let bot_span = size.saturating_sub(1).saturating_sub(bot_start).max(1);

    for py in y..y1 {
        let ly = py - y;
        let qy = (ly as i64) * 16 + 8;
        let row = py * fb_w;
        let spec_v = if ly < top_fade_end {
            let rem = (top_fade_end - ly) as u32;
            let t = (rem * 255) / (top_fade_end as u32);
            let curve = (t * t) / 255;
            ((top_spec_alpha as u32 * curve) / 255) as u8
        } else {
            0
        };
        let bev_v = if ly >= bot_start {
            lerp_u8(0, bot_bevel_alpha, ly - bot_start, bot_span)
        } else {
            0
        };
        if spec_v == 0 && bev_v == 0 {
            continue;
        }
        for px in x..x1 {
            let lx = px - x;
            let qx = (lx as i64) * 16 + 8;
            let sd = g2_squircle_sdf_q4(qx, qy, cx_q4, cx_q4, half_q4);
            if sd <= -26 || sd >= 11 {
                continue;
            }
            let out_cov = sdf_smooth_cov_q4(sd);
            if out_cov == 0 {
                continue;
            }
            let in_cov = sdf_smooth_cov_q4(sd + 16);
            let rim = out_cov.saturating_sub(in_cov);
            if rim == 0 {
                continue;
            }
            let idx = row + px;
            if spec_v > 0 {
                let eff = ((spec_v as u32 * rim as u32 + 127) / 255) as u8;
                if eff > 0 {
                    fb[idx] = blend_pixel(fb[idx], 0xFFFFFF, eff);
                }
            }
            if bev_v > 0 {
                let eff = ((bev_v as u32 * rim as u32 + 127) / 255) as u8;
                if eff > 0 {
                    fb[idx] = blend_pixel(fb[idx], 0x02050D, eff);
                }
            }
        }
    }
}

/// Renders a true Apple G2 superellipse squircle icon base with soft downward ambient contact
/// shadow, smooth vertical gradient, subtle upper glass dome gloss, 1px top specular highlight
/// rim, and dark bottom inner bevel.
#[allow(clippy::too_many_arguments)]
pub(crate) fn fill_g2_squircle_base_slice(
    fb: &mut [u32],
    fb_w: usize,
    fb_h: usize,
    x: usize,
    y: usize,
    size: usize,
    top_color: u32,
    bot_color: u32,
    top_spec_alpha: u8,
    bot_bevel_alpha: u8,
) {
    let eff_h = v90_eff_h(fb.len(), fb_w, fb_h);
    if eff_h == 0 || size < 10 || x >= fb_w || y >= eff_h {
        return;
    }
    draw_g2_contact_shadow_slice(fb, fb_w, eff_h, x, y, size);

    let x1 = x.saturating_add(size).min(fb_w);
    let y1 = y.saturating_add(size).min(eff_h);
    let den = size.saturating_sub(1).max(1);
    let gloss_h = ((size * 44) / 100).max(1);
    let gloss_h_sq = (gloss_h * gloss_h) as u32;
    let cx2 = size as i64 - 1;
    let cx2_sq = (cx2 * cx2).max(1);
    let avg_luma = (v90_pixel_luma(top_color) + v90_pixel_luma(bot_color)) / 2;
    let gloss_alpha: u32 = if avg_luma < 120 { 26 } else { 22 };

    for py in y..y1 {
        let ly = py - y;
        let grad_col = lerp_color(top_color, bot_color, ly, den);
        let v_factor = if ly < gloss_h {
            let v_rem = (gloss_h - ly) as u32;
            (v_rem * v_rem * 255) / gloss_h_sq
        } else {
            0
        };
        let row = py * fb_w;
        for px in x..x1 {
            let lx = px - x;
            let cov = g2_squircle_coverage(lx, ly, size);
            if cov == 0 {
                continue;
            }
            let col = if v_factor > 0 {
                let dx2 = ((lx as i64) * 2 - cx2).abs();
                let h_sq = ((dx2 * dx2 * 255) / cx2_sq) as u32;
                let h_factor = 255u32.saturating_sub((h_sq * 128) / 255);
                let ga = ((gloss_alpha * v_factor * h_factor + 32_512) / (255 * 255)) as u8;
                if ga > 0 {
                    blend_pixel(grad_col, 0xFFFFFF, ga)
                } else {
                    grad_col
                }
            } else {
                grad_col
            };
            let idx = row + px;
            fb[idx] = blend_pixel(fb[idx], col, cov);
        }
    }

    stroke_g2_squircle_rim_slice(fb, fb_w, eff_h, x, y, size, top_spec_alpha, bot_bevel_alpha);
}

/// Smooth single-pass min-distance analytical SDF polyline with configurable smoothstep AA band.
#[allow(clippy::too_many_arguments)]
fn draw_v90_polyline_sdf_band_slice(
    fb: &mut [u32],
    fb_w: usize,
    fb_h: usize,
    pts: &[(i64, i64)],
    half_w_q4: i64,
    band_q4: i64,
    color: u32,
    alpha: u8,
) {
    let eff_h = v90_eff_h(fb.len(), fb_w, fb_h);
    if eff_h == 0 || pts.len() < 2 || half_w_q4 <= 0 || alpha == 0 {
        return;
    }
    let mut min_px = pts[0].0;
    let mut max_px = pts[0].0;
    let mut min_py = pts[0].1;
    let mut max_py = pts[0].1;
    for &(px, py) in &pts[1..] {
        min_px = min_px.min(px);
        max_px = max_px.max(px);
        min_py = min_py.min(py);
        max_py = max_py.max(py);
    }
    let pad = (half_w_q4 + band_q4 + 16) / 16 + 1;
    let x0 = ((min_px / 16) - pad).max(0) as usize;
    let y0 = ((min_py / 16) - pad).max(0) as usize;
    let x1 = (((max_px / 16) + pad + 1).max(0) as usize).min(fb_w);
    let y1 = (((max_py / 16) + pad + 1).max(0) as usize).min(eff_h);

    for py in y0..y1 {
        let qy = (py as i64) * 16 + 8;
        let row = py * fb_w;
        for px in x0..x1 {
            let qx = (px as i64) * 16 + 8;
            let mut min_d2 = u64::MAX;
            for seg in pts.windows(2) {
                let d2 = v90_point_seg_dist2_q4(qx, qy, seg[0].0, seg[0].1, seg[1].0, seg[1].1);
                if d2 < min_d2 {
                    min_d2 = d2;
                }
            }
            let dist = isqrt_u64(min_d2) as i64;
            let cov = sdf_smooth_cov_band_q4(dist - half_w_q4, band_q4) as u32;
            if cov > 0 {
                let eff = ((alpha as u32 * cov + 127) / 255) as u8;
                let idx = row + px;
                fb[idx] = blend_pixel(fb[idx], color, eff);
            }
        }
    }
}

/// Smooth single-pass min-distance analytical SDF polyline with cubic smoothstep AA (zero vertex knots).
#[allow(clippy::too_many_arguments)]
fn draw_v90_polyline_sdf_slice(
    fb: &mut [u32],
    fb_w: usize,
    fb_h: usize,
    pts: &[(i64, i64)],
    half_w_q4: i64,
    color: u32,
    alpha: u8,
) {
    draw_v90_polyline_sdf_band_slice(fb, fb_w, fb_h, pts, half_w_q4, 11, color, alpha);
}

#[allow(clippy::too_many_arguments)]
fn draw_v90_capsule_sdf_slice(
    fb: &mut [u32],
    fb_w: usize,
    fb_h: usize,
    x0_q4: i64,
    y0_q4: i64,
    x1_q4: i64,
    y1_q4: i64,
    half_w_q4: i64,
    color: u32,
    alpha: u8,
) {
    let pts = [(x0_q4, y0_q4), (x1_q4, y1_q4)];
    draw_v90_polyline_sdf_slice(fb, fb_w, fb_h, &pts, half_w_q4, color, alpha);
}

#[allow(clippy::too_many_arguments)]
fn draw_v90_quad_bezier_band_slice(
    fb: &mut [u32],
    fb_w: usize,
    fb_h: usize,
    x0_q4: i64,
    y0_q4: i64,
    cx_q4: i64,
    cy_q4: i64,
    x1_q4: i64,
    y1_q4: i64,
    half_w_q4: i64,
    band_q4: i64,
    color: u32,
    alpha: u8,
) {
    const N: i64 = 24;
    const DEN: i64 = N * N;
    let mut pts = [(0i64, 0i64); 25];
    for (i, slot) in pts.iter_mut().enumerate() {
        let t = i as i64;
        let u = N - t;
        let w0 = u * u;
        let w1 = 2 * u * t;
        let w2 = t * t;
        slot.0 = (w0 * x0_q4 + w1 * cx_q4 + w2 * x1_q4 + DEN / 2) / DEN;
        slot.1 = (w0 * y0_q4 + w1 * cy_q4 + w2 * y1_q4 + DEN / 2) / DEN;
    }
    draw_v90_polyline_sdf_band_slice(fb, fb_w, fb_h, &pts, half_w_q4, band_q4, color, alpha);
}

#[allow(clippy::too_many_arguments)]
fn draw_v90_quad_bezier_slice(
    fb: &mut [u32],
    fb_w: usize,
    fb_h: usize,
    x0_q4: i64,
    y0_q4: i64,
    cx_q4: i64,
    cy_q4: i64,
    x1_q4: i64,
    y1_q4: i64,
    half_w_q4: i64,
    color: u32,
    alpha: u8,
) {
    draw_v90_quad_bezier_band_slice(
        fb, fb_w, fb_h, x0_q4, y0_q4, cx_q4, cy_q4, x1_q4, y1_q4, half_w_q4, 11, color, alpha,
    );
}

/// Analytical SDF filled triangle with smooth cubic anti-aliasing in Q4 precision.
#[allow(clippy::too_many_arguments)]
fn fill_v90_triangle_sdf_slice(
    fb: &mut [u32],
    fb_w: usize,
    fb_h: usize,
    a: (i64, i64),
    b: (i64, i64),
    c: (i64, i64),
    color: u32,
    alpha: u8,
) {
    let eff_h = v90_eff_h(fb.len(), fb_w, fb_h);
    if eff_h == 0 || alpha == 0 {
        return;
    }
    let area = (b.0 - a.0) * (c.1 - a.1) - (b.1 - a.1) * (c.0 - a.0);
    if area == 0 {
        return;
    }
    let sgn = if area > 0 { 1i64 } else { -1i64 };
    let min_x = (a.0.min(b.0).min(c.0) / 16 - 2).max(0) as usize;
    let min_y = (a.1.min(b.1).min(c.1) / 16 - 2).max(0) as usize;
    let max_x = ((a.0.max(b.0).max(c.0) / 16 + 3).max(0) as usize).min(fb_w);
    let max_y = ((a.1.max(b.1).max(c.1) / 16 + 3).max(0) as usize).min(eff_h);
    let edges = [(a, b), (b, c), (c, a)];

    for py in min_y..max_y {
        let qy = (py as i64) * 16 + 8;
        let row = py * fb_w;
        for px in min_x..max_x {
            let qx = (px as i64) * 16 + 8;
            let mut inside = true;
            let mut min_d2 = u64::MAX;
            for &(p0, p1) in &edges {
                let cross = ((p1.0 - p0.0) * (qy - p0.1) - (p1.1 - p0.1) * (qx - p0.0)) * sgn;
                if cross < 0 {
                    inside = false;
                }
                let d2 = v90_point_seg_dist2_q4(qx, qy, p0.0, p0.1, p1.0, p1.1);
                if d2 < min_d2 {
                    min_d2 = d2;
                }
            }
            let dist = isqrt_u64(min_d2) as i64;
            let sd = if inside { -dist } else { dist };
            let cov = sdf_smooth_cov_q4(sd) as u32;
            if cov > 0 {
                let eff = ((alpha as u32 * cov + 127) / 255) as u8;
                let idx = row + px;
                fb[idx] = blend_pixel(fb[idx], color, eff);
            }
        }
    }
}

/// Analytical SDF upper or lower elliptical arc stroke with rounded endcaps in Q4 precision.
#[allow(clippy::too_many_arguments)]
fn draw_v90_ellipse_arc_sdf_slice(
    fb: &mut [u32],
    fb_w: usize,
    fb_h: usize,
    cx_q4: i64,
    cy_q4: i64,
    rx_q4: i64,
    ry_q4: i64,
    upper_half: bool,
    half_w_q4: i64,
    color: u32,
    alpha: u8,
) {
    let eff_h = v90_eff_h(fb.len(), fb_w, fb_h);
    if eff_h == 0 || rx_q4 <= 0 || ry_q4 <= 0 || half_w_q4 <= 0 || alpha == 0 {
        return;
    }
    let min_x = ((cx_q4 - rx_q4 - half_w_q4 - 20) / 16).max(0) as usize;
    let min_y = ((cy_q4 - ry_q4 - half_w_q4 - 20) / 16).max(0) as usize;
    let max_x = (((cx_q4 + rx_q4 + half_w_q4 + 31) / 16).max(0) as usize).min(fb_w);
    let max_y = (((cy_q4 + ry_q4 + half_w_q4 + 31) / 16).max(0) as usize).min(eff_h);
    let a = rx_q4 as i128;
    let b = ry_q4 as i128;
    let ab = a * b;
    let min_r = rx_q4.min(ry_q4);

    for py in min_y..max_y {
        let qy = (py as i64) * 16 + 8;
        let dy_s = qy - cy_q4;
        if upper_half && dy_s > half_w_q4 + 12 {
            continue;
        }
        if !upper_half && dy_s < -(half_w_q4 + 12) {
            continue;
        }
        let dy = dy_s.abs() as i128;
        let ya = dy * a;
        let yaa = ya * a;
        let on_half = if upper_half { dy_s <= 0 } else { dy_s >= 0 };
        let row = py * fb_w;
        for px in min_x..max_x {
            let qx = (px as i64) * 16 + 8;
            let dx_i = (qx - cx_q4).abs();
            let dist = if on_half {
                let sd_e = if dx_i == 0 && dy == 0 {
                    -min_r
                } else {
                    let dx = dx_i as i128;
                    let xb = dx * b;
                    let n0 = isqrt_u128((xb * xb + ya * ya) as u128) as i128;
                    let xbb = xb * b;
                    let n1 = (isqrt_u128((xbb * xbb + yaa * yaa) as u128) as i128).max(1);
                    ((n0 * (n0 - ab)) / n1) as i64
                };
                sd_e.abs()
            } else {
                let ex = dx_i - rx_q4;
                let ey = dy_s;
                isqrt_u64((ex * ex + ey * ey) as u64) as i64
            };
            let cov = sdf_smooth_cov_q4(dist - half_w_q4) as u32;
            if cov > 0 {
                let eff = ((alpha as u32 * cov + 127) / 255) as u8;
                let idx = row + px;
                fb[idx] = blend_pixel(fb[idx], color, eff);
            }
        }
    }
}

/// Analytical SDF axis-aligned filled ellipse with cubic smoothstep anti-aliasing.
#[allow(clippy::too_many_arguments)]
fn fill_v90_ellipse_sdf_slice(
    fb: &mut [u32],
    fb_w: usize,
    fb_h: usize,
    cx_q4: i64,
    cy_q4: i64,
    rx_q4: i64,
    ry_q4: i64,
    color: u32,
    alpha: u8,
) {
    let eff_h = v90_eff_h(fb.len(), fb_w, fb_h);
    if eff_h == 0 || rx_q4 <= 0 || ry_q4 <= 0 || alpha == 0 {
        return;
    }
    let min_x = ((cx_q4 - rx_q4 - 20) / 16).max(0) as usize;
    let min_y = ((cy_q4 - ry_q4 - 20) / 16).max(0) as usize;
    let max_x = (((cx_q4 + rx_q4 + 31) / 16).max(0) as usize).min(fb_w);
    let max_y = (((cy_q4 + ry_q4 + 31) / 16).max(0) as usize).min(eff_h);
    let a = rx_q4 as i128;
    let b = ry_q4 as i128;
    let ab = a * b;
    let min_r = rx_q4.min(ry_q4);

    for py in min_y..max_y {
        let dy = ((py as i64) * 16 + 8 - cy_q4).abs() as i128;
        let ya = dy * a;
        let yaa = ya * a;
        let row = py * fb_w;
        for px in min_x..max_x {
            let dx = ((px as i64) * 16 + 8 - cx_q4).abs() as i128;
            let sd_q4 = if dx == 0 && dy == 0 {
                -min_r
            } else {
                let xb = dx * b;
                let n0 = isqrt_u128((xb * xb + ya * ya) as u128) as i128;
                let xbb = xb * b;
                let n1 = (isqrt_u128((xbb * xbb + yaa * yaa) as u128) as i128).max(1);
                ((n0 * (n0 - ab)) / n1) as i64
            };
            let cov = sdf_smooth_cov_q4(sd_q4) as u32;
            if cov > 0 {
                let eff = ((alpha as u32 * cov + 127) / 255) as u8;
                let idx = row + px;
                fb[idx] = blend_pixel(fb[idx], color, eff);
            }
        }
    }
}

/// Smooth quadratic-falloff radial glow orb in Q4 precision.
#[allow(clippy::too_many_arguments)]
fn fill_v90_radial_glow_slice(
    fb: &mut [u32],
    fb_w: usize,
    fb_h: usize,
    cx_q4: i64,
    cy_q4: i64,
    r_q4: i64,
    inner_col: u32,
    outer_col: u32,
    peak_alpha: u8,
) {
    let eff_h = v90_eff_h(fb.len(), fb_w, fb_h);
    if eff_h == 0 || r_q4 <= 0 || peak_alpha == 0 {
        return;
    }
    let min_x = ((cx_q4 - r_q4 - 16) / 16).max(0) as usize;
    let min_y = ((cy_q4 - r_q4 - 16) / 16).max(0) as usize;
    let max_x = (((cx_q4 + r_q4 + 31) / 16).max(0) as usize).min(fb_w);
    let max_y = (((cy_q4 + r_q4 + 31) / 16).max(0) as usize).min(eff_h);
    let den = r_q4.max(1);

    for py in min_y..max_y {
        let dy = (py as i64) * 16 + 8 - cy_q4;
        let dy2 = dy * dy;
        let row = py * fb_w;
        for px in min_x..max_x {
            let dx = (px as i64) * 16 + 8 - cx_q4;
            let dist = isqrt_u64((dx * dx + dy2) as u64) as i64;
            if dist >= r_q4 {
                continue;
            }
            let rem = (r_q4 - dist) as u64;
            let frac = (rem * 255) / (den as u64);
            let quad = (frac * frac) / 255;
            let eff = ((quad * (peak_alpha as u64)) / 255) as u8;
            if eff > 0 {
                let col = lerp_color(inner_col, outer_col, dist as usize, den as usize);
                let idx = row + px;
                fb[idx] = blend_pixel(fb[idx], col, eff);
            }
        }
    }
}

/// Smooth analytical SDF rounded-box outline + optional interior wash in Q4 precision.
#[allow(clippy::too_many_arguments)]
fn draw_v90_rbox_sdf_slice(
    fb: &mut [u32],
    fb_w: usize,
    fb_h: usize,
    cx_q4: i64,
    cy_q4: i64,
    hx_q4: i64,
    hy_q4: i64,
    rad_q4: i64,
    stroke_hw_q4: i64,
    fill_col: u32,
    fill_alpha: u8,
    stroke_col: u32,
    stroke_alpha: u8,
) {
    let eff_h = v90_eff_h(fb.len(), fb_w, fb_h);
    if eff_h == 0 || hx_q4 <= 0 || hy_q4 <= 0 {
        return;
    }
    let cr = rad_q4.min(hx_q4).min(hy_q4).max(0);
    let bx = hx_q4 - cr;
    let by = hy_q4 - cr;
    let reach_x = hx_q4 + stroke_hw_q4 + 20;
    let reach_y = hy_q4 + stroke_hw_q4 + 20;
    let min_x = ((cx_q4 - reach_x) / 16).max(0) as usize;
    let min_y = ((cy_q4 - reach_y) / 16).max(0) as usize;
    let max_x = (((cx_q4 + reach_x + 15) / 16).max(0) as usize).min(fb_w);
    let max_y = (((cy_q4 + reach_y + 15) / 16).max(0) as usize).min(eff_h);

    for py in min_y..max_y {
        let qy = ((py as i64) * 16 + 8 - cy_q4).abs() - by;
        let row = py * fb_w;
        for px in min_x..max_x {
            let qx = ((px as i64) * 16 + 8 - cx_q4).abs() - bx;
            let sd = if qx > 0 && qy > 0 {
                isqrt_u64((qx * qx + qy * qy) as u64) as i64 - cr
            } else {
                qx.max(qy) - cr
            };
            let idx = row + px;
            if fill_alpha > 0 {
                let fcov = sdf_smooth_cov_q4(sd) as u32;
                if fcov > 0 {
                    let eff = ((fill_alpha as u32 * fcov + 127) / 255) as u8;
                    fb[idx] = blend_pixel(fb[idx], fill_col, eff);
                }
            }
            if stroke_alpha > 0 && stroke_hw_q4 > 0 {
                let scov = sdf_smooth_cov_q4(sd.abs() - stroke_hw_q4) as u32;
                if scov > 0 {
                    let eff = ((stroke_alpha as u32 * scov + 127) / 255) as u8;
                    fb[idx] = blend_pixel(fb[idx], stroke_col, eff);
                }
            }
        }
    }
}

/// Smooth analytical SDF circular arc (`start_deg..end_deg`, `0 deg = +X`, `90 deg = +Y`).
#[allow(clippy::too_many_arguments)]
fn draw_v90_arc_sdf_slice(
    fb: &mut [u32],
    fb_w: usize,
    fb_h: usize,
    cx_q4: i64,
    cy_q4: i64,
    radius_q4: i64,
    start_deg: i32,
    end_deg: i32,
    half_w_q4: i64,
    color: u32,
    alpha: u8,
) {
    let eff_h = v90_eff_h(fb.len(), fb_w, fb_h);
    if eff_h == 0 || radius_q4 <= 0 || half_w_q4 <= 0 || alpha == 0 {
        return;
    }
    let span = (end_deg - start_deg).abs().min(360);
    let mid_deg = (start_deg + end_deg) / 2;
    let half_span = (span / 2).clamp(0, 180);
    let ux = v90_cos_q14(mid_deg);
    let uy = v90_sin_q14(mid_deg);
    let cos_a = v90_cos_q14(half_span);
    let sin_a = v90_sin_q14(half_span);
    let end_x = v90_q14_mul(radius_q4, cos_a);
    let end_y = v90_q14_mul(radius_q4, sin_a);

    let reach = radius_q4 + half_w_q4 + 20;
    let min_x = ((cx_q4 - reach) / 16).max(0) as usize;
    let min_y = ((cy_q4 - reach) / 16).max(0) as usize;
    let max_x = (((cx_q4 + reach + 15) / 16).max(0) as usize).min(fb_w);
    let max_y = (((cy_q4 + reach + 15) / 16).max(0) as usize).min(eff_h);

    for py in min_y..max_y {
        let dy = (py as i64) * 16 + 8 - cy_q4;
        let row = py * fb_w;
        for px in min_x..max_x {
            let dx = (px as i64) * 16 + 8 - cx_q4;
            let lx = (dx * ux + dy * uy) >> 14;
            let ly = (dy * ux - dx * uy).abs() >> 14;
            let rp = isqrt_u64((dx * dx + dy * dy) as u64) as i64;
            let dist = if lx * 16_384 >= rp * cos_a {
                (rp - radius_q4).abs()
            } else {
                let ex = lx - end_x;
                let ey = ly - end_y;
                isqrt_u64((ex * ex + ey * ey) as u64) as i64
            };
            let cov = sdf_smooth_cov_q4(dist - half_w_q4) as u32;
            if cov > 0 {
                let eff = ((alpha as u32 * cov + 127) / 255) as u8;
                let idx = row + px;
                fb[idx] = blend_pixel(fb[idx], color, eff);
            }
        }
    }
}

/// Smooth 4x4 cubic Hermite S-curve split x-coordinate (in Q4) for Apple Finder face division.
/// Zero zig-zag: continuous C1 smooth inflection across a full 4-pixel nose transition zone.
#[inline]
fn finder_s_curve_split_q4(yn_permille: i64, s_q4: i64) -> i64 {
    const NOSE_PEAK: i64 = 545;
    const NOSE_RETURN: i64 = 655;
    let split_norm = if yn_permille <= NOSE_PEAK {
        let t = (yn_permille.clamp(0, NOSE_PEAK) * 1000) / NOSE_PEAK;
        let h = (t * t * (3000 - 2 * t)) / 1_000_000;
        562 - (118 * h) / 1000
    } else if yn_permille <= NOSE_RETURN {
        let t = ((yn_permille - NOSE_PEAK) * 1000) / (NOSE_RETURN - NOSE_PEAK);
        let h = (t * t * (3000 - 2 * t)) / 1_000_000;
        444 + (92 * h) / 1000
    } else {
        let t = ((yn_permille - NOSE_RETURN).clamp(0, 1000 - NOSE_RETURN) * 1000)
            / (1000 - NOSE_RETURN);
        let h = (t * t * (3000 - 2 * t)) / 1_000_000;
        536 - (44 * h) / 1000
    };
    (s_q4 * split_norm) / 1000
}

/// Dock Icon 1 — macOS Sequoia Finder: G2 superellipse squircle, continuous perpendicular-SDF
/// wide-AA C1 S-curve divide (zero 1px steps), pillowed sky-to-royal blue (`#38B6FF -> #0066E6`)
/// left half vs sculptural pearl-silver (`#FFFFFF -> #DCE5F2`) right half, soft nose cast shadow,
/// refined oval eyes, and wide-AA round-capped smiling Bezier arc.
pub(crate) fn draw_arm64_icon_finder(
    fb: &mut [u32],
    fb_w: usize,
    fb_h: usize,
    x: usize,
    y: usize,
    size: usize,
) {
    let eff_h = v90_eff_h(fb.len(), fb_w, fb_h);
    if eff_h == 0 || size < 14 || x >= fb_w || y >= eff_h {
        return;
    }
    draw_g2_contact_shadow_slice(fb, fb_w, eff_h, x, y, size);

    let s_q4 = (size as i64) * 16;
    let ox_q4 = (x as i64) * 16;
    let oy_q4 = (y as i64) * 16;
    let x1 = x.saturating_add(size).min(fb_w);
    let y1 = y.saturating_add(size).min(eff_h);
    let den = size.saturating_sub(1).max(1);
    let sh_w_q4 = ((s_q4 * 96) / 1000).max(32);
    let gloss_h = ((size * 42) / 100).max(1);
    let gloss_h_sq = (gloss_h * gloss_h) as u32;
    let cx2 = size as i64 - 1;
    let cx2_sq = (cx2 * cx2).max(1);

    for py in y..y1 {
        let ly = py - y;
        let qy = (ly as i64) * 16 + 8;
        let yn = (qy * 1000) / s_q4;
        let split_q4 = finder_s_curve_split_q4(yn, s_q4);
        // Exact local curve slope ds/dy in Q8 -> perpendicular Euclidean distance factor
        let yn_lo = (yn - 15).max(0);
        let yn_hi = (yn + 15).min(1000);
        let sp_lo = finder_s_curve_split_q4(yn_lo, s_q4);
        let sp_hi = finder_s_curve_split_q4(yn_hi, s_q4);
        let dy_span = (((yn_hi - yn_lo) * s_q4) / 1000).max(1);
        let slope_q8 = ((sp_hi - sp_lo) * 256) / dy_span;
        let hyp_q8 = isqrt_u64((256 * 256 + slope_q8 * slope_q8) as u64).max(256) as i64;
        let inv_hyp_q8 = (256 * 256) / hyp_q8;

        let left_grad = lerp_color(0x38B6FF, 0x0066E6, ly, den);
        let right_grad = lerp_color(0xFFFFFF, 0xDCE5F2, ly, den);
        let v_factor = if ly < gloss_h {
            let v_rem = (gloss_h - ly) as u32;
            (v_rem * v_rem * 255) / gloss_h_sq
        } else {
            0
        };
        let row = py * fb_w;

        for px in x..x1 {
            let lx = px - x;
            let cov = g2_squircle_coverage(lx, ly, size);
            if cov == 0 {
                continue;
            }
            let qx = (lx as i64) * 16 + 8;

            // Subtle pillowed 3D cushion highlight on left sky-blue face
            let left_col = if lx < size / 2 && ly < (size * 58) / 100 {
                let lift_y = ((size * 58) / 100).saturating_sub(ly);
                let lift_x = (size / 2).saturating_sub(lx.abs_diff(size / 4));
                let cushion = ((lift_y * lift_x * 38) / ((size * size) / 4).max(1)).min(38) as u8;
                blend_pixel(left_grad, 0xA8E2FF, cushion)
            } else {
                left_grad
            };

            // Sculptural cool pearl-silver shading along right/lower cheek for rich depth
            let right_col = if lx > (size * 55) / 100 {
                let rx_f = ((lx - (size * 55) / 100) * 255) / ((size * 45) / 100).max(1);
                let ry_f = (ly * 255) / den;
                let pearl_sh = ((rx_f * (90 + (ry_f * 165) / 255) * 28) / (255 * 255)) as u8;
                blend_pixel(right_grad, 0xB8C7DC, pearl_sh)
            } else {
                right_grad
            };

            // Continuous perpendicular-SDF wide-AA (`+/-15` Q4) across the C1 S-curve divide
            let diff_x = qx - split_q4;
            let perp_sd = (diff_x * inv_hyp_q8) >> 8;
            let right_a = sdf_smooth_cov_band_q4(-perp_sd, 15);
            let mut col = blend_pixel(left_col, right_col, right_a);

            if diff_x > 0 && diff_x < sh_w_q4 {
                let rem = (sh_w_q4 - diff_x) as u64;
                let nose_sh = ((rem * rem * 74) / (sh_w_q4 * sh_w_q4) as u64).min(74) as u8;
                if nose_sh > 0 {
                    col = blend_pixel(col, 0x225092, nose_sh);
                }
            }

            // Soft upper dome specular gloss
            if v_factor > 0 {
                let dx2 = ((lx as i64) * 2 - cx2).abs();
                let h_sq = ((dx2 * dx2 * 255) / cx2_sq) as u32;
                let h_factor = 255u32.saturating_sub((h_sq * 128) / 255);
                let ga = ((18u32 * v_factor * h_factor + 32_512) / (255 * 255)) as u8;
                if ga > 0 {
                    col = blend_pixel(col, 0xFFFFFF, ga);
                }
            }

            let idx = row + px;
            fb[idx] = blend_pixel(fb[idx], col, cov);
        }
    }

    // Refined soft oval eyes (proportional slim vertical ovals + gentle depth shadow)
    let eye_rx = ((s_q4 * 34) / 1000).max(10);
    let eye_ry = ((s_q4 * 72) / 1000).max(17);
    let eye_cy = oy_q4 + (s_q4 * 366) / 1000;
    let eye_lx = ox_q4 + (s_q4 * 294) / 1000;
    let eye_rx_pos = ox_q4 + (s_q4 * 706) / 1000;
    let eye_sh_dy = ((s_q4 * 9) / 1000).max(3);
    fill_v90_ellipse_sdf_slice(fb, fb_w, eff_h, eye_lx, eye_cy + eye_sh_dy, eye_rx, eye_ry, 0x0C2E6C, 42);
    fill_v90_ellipse_sdf_slice(fb, fb_w, eff_h, eye_rx_pos, eye_cy + eye_sh_dy, eye_rx, eye_ry, 0x8CA2C0, 52);
    fill_v90_ellipse_sdf_slice(fb, fb_w, eff_h, eye_lx, eye_cy, eye_rx, eye_ry, 0x142640, 250);
    fill_v90_ellipse_sdf_slice(fb, fb_w, eff_h, eye_rx_pos, eye_cy, eye_rx, eye_ry, 0x142640, 250);

    // Wide graceful round-capped smile Bezier curve with boosted wide smoothstep AA (`+/-15` Q4)
    let smile_hw = ((s_q4 * 23) / 1000).max(8);
    draw_v90_quad_bezier_band_slice(
        fb,
        fb_w,
        eff_h,
        ox_q4 + (s_q4 * 218) / 1000,
        oy_q4 + (s_q4 * 668) / 1000,
        ox_q4 + (s_q4 * 500) / 1000,
        oy_q4 + (s_q4 * 876) / 1000,
        ox_q4 + (s_q4 * 782) / 1000,
        oy_q4 + (s_q4 * 668) / 1000,
        smile_hw,
        15,
        0x142640,
        248,
    );

    stroke_g2_squircle_rim_slice(fb, fb_w, eff_h, x, y, size, 58, 34);
}

/// Dock Icon 2 — macOS Sequoia Safari: pearlescent G2 squircle, 2x2 subpixel analytical-SDF
/// brushed anodized silver bezel (`#EEF2F8 -> #9FA9BB`), deep ocean-blue radial compass dial
/// (`#30C8FF -> #0068EB -> #0042B4`) with clipped inner crystal gloss, delicate perimeter ticks,
/// 4x4 continuous-SDF 45-degree red/white diamond compass needle (zero stair-stepping), and
/// 3D metallic pivot pin.
pub(crate) fn draw_arm64_icon_safari(
    fb: &mut [u32],
    fb_w: usize,
    fb_h: usize,
    x: usize,
    y: usize,
    size: usize,
) {
    let eff_h = v90_eff_h(fb.len(), fb_w, fb_h);
    if eff_h == 0 || size < 14 || x >= fb_w || y >= eff_h {
        return;
    }
    fill_g2_squircle_base_slice(fb, fb_w, eff_h, x, y, size, 0xFFFFFF, 0xE6ECF4, 56, 30);

    let s_q4 = (size as i64) * 16;
    let cx_q4 = (x as i64) * 16 + s_q4 / 2;
    let cy_q4 = (y as i64) * 16 + s_q4 / 2;

    let r_bezel_out = (s_q4 * 436) / 1000;
    let r_dial = (s_q4 * 390) / 1000;
    let min_x = ((cx_q4 - r_bezel_out - 20) / 16).max(0) as usize;
    let min_y = ((cy_q4 - r_bezel_out - 20) / 16).max(0) as usize;
    let max_x = (((cx_q4 + r_bezel_out + 31) / 16).max(0) as usize).min(fb_w);
    let max_y = (((cy_q4 + r_bezel_out + 31) / 16).max(0) as usize).min(eff_h);

    let hl_x = cx_q4 - (r_dial * 28) / 100;
    let hl_y = cy_q4 - (r_dial * 38) / 100;
    let gl_x = cx_q4 - (s_q4 * 58) / 1000;
    let gl_y = cy_q4 - (s_q4 * 124) / 1000;
    let gl_r = ((s_q4 * 235) / 1000).max(1);
    let dial_span = ((r_dial * 158) / 100).max(1);
    let bezel_span = (r_bezel_out * 2).max(1);

    // 2x2 subpixel analytical-SDF pass for razor-smooth brushed silver bezel + clipped blue dial
    for py in min_y..max_y {
        let base_y = (py as i64) * 16;
        let row = py * fb_w;
        for px in min_x..max_x {
            let base_x = (px as i64) * 16;
            let mut sum_cov = 0u32;
            let mut sum_r = 0u32;
            let mut sum_g = 0u32;
            let mut sum_b = 0u32;

            for sy in 0..2i64 {
                let qy = base_y + sy * 8 + 4;
                let dy = qy - cy_q4;
                let dy2 = dy * dy;
                let dhy = qy - hl_y;
                let dhy2 = dhy * dhy;
                let dgy = qy - gl_y;
                let dgy2 = dgy * dgy;

                for sx in 0..2i64 {
                    let qx = base_x + sx * 8 + 4;
                    let dx = qx - cx_q4;
                    let dist = isqrt_u64((dx * dx + dy2) as u64) as i64;
                    let outer_cov = sdf_smooth_cov_band_q4(dist - r_bezel_out, 11) as u32;
                    if outer_cov == 0 {
                        continue;
                    }
                    // Diagonal brushed anodized silver bezel gradient (`#EEF2F8 -> #9FA9BB`)
                    let diag_t = (((dx + dy) / 2 + r_bezel_out).clamp(0, bezel_span) * 255
                        / bezel_span) as usize;
                    let mut bezel_col = lerp_color(0xEEF2F8, 0x9FA9BB, diag_t, 255);
                    let edge_in = r_bezel_out - dist;
                    if (0..14).contains(&edge_in) {
                        let b_a = (((14 - edge_in) * 56) / 14) as u8;
                        bezel_col = blend_pixel(bezel_col, 0x64748B, b_a);
                    }

                    // Deep ocean-blue radial compass dial with crystal sheen clipped inside dial
                    let dial_cov = sdf_smooth_cov_band_q4(dist - r_dial, 11);
                    let col = if dial_cov == 0 {
                        bezel_col
                    } else {
                        let dhx = qx - hl_x;
                        let d_hl = isqrt_u64((dhx * dhx + dhy2) as u64) as i64;
                        let dt = ((d_hl * 255) / dial_span).clamp(0, 255) as usize;
                        let mut dial_col = if dt <= 120 {
                            lerp_color(0x30C8FF, 0x0068EB, dt, 120)
                        } else {
                            lerp_color(0x0068EB, 0x0042B4, dt - 120, 135)
                        };
                        // Upper-left convex crystal gloss strictly inside dial boundary
                        let dgx = qx - gl_x;
                        let d_gl = isqrt_u64((dgx * dgx + dgy2) as u64) as i64;
                        if d_gl < gl_r {
                            let rem = (gl_r - d_gl) as u64;
                            let frac = (rem * 255) / (gl_r as u64);
                            let ga = ((frac * frac * 42) / (255 * 255)) as u8;
                            if ga > 0 {
                                dial_col = blend_pixel(dial_col, 0xC4F3FF, ga);
                            }
                        }
                        // Soft recessed inner shadow strictly inside dial rim (never fights AA edge)
                        let in_rim = r_dial - dist;
                        if (0..20).contains(&in_rim) {
                            let rem = (20 - in_rim) as u64;
                            let g_a = ((rem * rem * 68) / 400) as u8;
                            dial_col = blend_pixel(dial_col, 0x06204E, g_a);
                        }
                        blend_pixel(bezel_col, dial_col, dial_cov)
                    };
                    sum_r += ((col >> 16) & 0xFF) * outer_cov;
                    sum_g += ((col >> 8) & 0xFF) * outer_cov;
                    sum_b += (col & 0xFF) * outer_cov;
                    sum_cov += outer_cov;
                }
            }

            if sum_cov > 0 {
                let avg = (((sum_r + sum_cov / 2) / sum_cov) << 16)
                    | (((sum_g + sum_cov / 2) / sum_cov) << 8)
                    | ((sum_b + sum_cov / 2) / sum_cov);
                let eff = ((sum_cov + 2) / 4).min(255) as u8;
                let idx = row + px;
                fb[idx] = blend_pixel(fb[idx], avg, eff);
            }
        }
    }

    // 24 crisp delicate Swiss-bezel perimeter tick marks safely inside inner rim
    let r_tick_out = (s_q4 * 358) / 1000;
    let r_major_in = (s_q4 * 302) / 1000;
    let r_minor_in = (s_q4 * 326) / 1000;
    let major_hw = ((s_q4 * 10) / 1000).max(5);
    let minor_hw = ((s_q4 * 7) / 1000).max(4);
    for i in 0..24i32 {
        let deg = i * 15;
        let is_major = i % 3 == 0;
        let r_in = if is_major { r_major_in } else { r_minor_in };
        let ca = v90_cos_q14(deg);
        let sa = v90_sin_q14(deg);
        draw_v90_capsule_sdf_slice(
            fb,
            fb_w,
            eff_h,
            cx_q4 + v90_q14_mul(r_in, ca),
            cy_q4 + v90_q14_mul(r_in, sa),
            cx_q4 + v90_q14_mul(r_tick_out, ca),
            cy_q4 + v90_q14_mul(r_tick_out, sa),
            if is_major { major_hw } else { minor_hw },
            if is_major { 0xF8FCFF } else { 0xBAE6FD },
            if is_major { 214 } else { 132 },
        );
    }

    // Razor-smooth 4x4 continuous-SDF 45-degree diamond compass needle + soft cast shadow
    let r_tip = (s_q4 * 318) / 1000;
    let r_waist = ((s_q4 * 68) / 1000).max(16);
    let u_max = (r_tip * 14_142) / 10_000;
    let v_max = (r_waist * 14_142) / 10_000;
    let limit = u_max * v_max;
    let seg_len2 = u_max * u_max + v_max * v_max;
    let seg_len = (isqrt_u64(seg_len2 as u64) as i64).max(1);
    let denom_q4 = ((seg_len * 14_142) / 10_000).max(1);
    let sh_dx = ((s_q4 * 18) / 1000).max(8);
    let sh_dy = ((s_q4 * 32) / 1000).max(12);

    let diamond_sd_q4 = |dx: i64, dy: i64| -> i64 {
        let au = (dx - dy).abs();
        let av = (dx + dy).abs();
        let proj = (u_max - au) * u_max + av * v_max;
        if proj <= 0 {
            let ex = au - u_max;
            let d = isqrt_u64((ex * ex + av * av) as u64) as i64;
            (d * 10_000) / 14_142
        } else if proj >= seg_len2 {
            let ey = av - v_max;
            let d = isqrt_u64((au * au + ey * ey) as u64) as i64;
            (d * 10_000) / 14_142
        } else {
            (au * v_max + av * u_max - limit) / denom_q4
        }
    };

    let reach = r_tip + sh_dy + 24;
    let nx0 = ((cx_q4 - reach) / 16).max(0) as usize;
    let ny0 = ((cy_q4 - reach) / 16).max(0) as usize;
    let nx1 = (((cx_q4 + reach + 15) / 16).max(0) as usize).min(fb_w);
    let ny1 = (((cy_q4 + reach + 15) / 16).max(0) as usize).min(eff_h);

    for py in ny0..ny1 {
        let base_y = (py as i64) * 16;
        let row = py * fb_w;
        for px in nx0..nx1 {
            let base_x = (px as i64) * 16;
            let mut sh_sum = 0u32;
            let mut cov_sum = 0u32;
            let mut sum_r = 0u32;
            let mut sum_g = 0u32;
            let mut sum_b = 0u32;

            for sy in 0..4i64 {
                let dy = base_y + sy * 4 + 2 - cy_q4;
                let sdy = dy - sh_dy;
                for sx in 0..4i64 {
                    let dx = base_x + sx * 4 + 2 - cx_q4;
                    let sdx = dx - sh_dx;

                    // Continuous-SDF soft cast shadow
                    let sh_sd = diamond_sd_q4(sdx, sdy);
                    sh_sum += sdf_smooth_cov_band_q4(sh_sd, 14) as u32;

                    // Continuous-SDF 4-facet diamond needle (4080 effective alpha levels, zero stair-steps!)
                    let sd = diamond_sd_q4(dx, dy);
                    let c = sdf_smooth_cov_band_q4(sd, 6) as u32;
                    if c > 0 {
                        let u = dx - dy;
                        let v = dx + dy;
                        let tv = (((v + 6) * 255) / 12).clamp(0, 255) as usize;
                        let c_red = lerp_color(0xFF3B30, 0xD21A16, tv, 255);
                        let c_wht = lerp_color(0xFFFFFF, 0xC8D3E1, tv, 255);
                        let tu = (((u + 6) * 255) / 12).clamp(0, 255) as usize;
                        let facet = lerp_color(c_wht, c_red, tu, 255);
                        sum_r += ((facet >> 16) & 0xFF) * c;
                        sum_g += ((facet >> 8) & 0xFF) * c;
                        sum_b += (facet & 0xFF) * c;
                        cov_sum += c;
                    }
                }
            }

            let idx = row + px;
            if sh_sum > 0 {
                let sa = ((sh_sum * 86 + 2_040) / 4_080).min(255) as u8;
                fb[idx] = blend_pixel(fb[idx], 0x021844, sa);
            }
            if cov_sum > 0 {
                let avg = (((sum_r + cov_sum / 2) / cov_sum) << 16)
                    | (((sum_g + cov_sum / 2) / cov_sum) << 8)
                    | ((sum_b + cov_sum / 2) / cov_sum);
                let cov = ((cov_sum + 8) / 16).min(255) as u8;
                fb[idx] = blend_pixel(fb[idx], avg, cov);
            }
        }
    }

    // Subtle metallic center pivot pin + soft shadow halo
    fill_v90_radial_glow_slice(
        fb,
        fb_w,
        eff_h,
        cx_q4 + 4,
        cy_q4 + 7,
        ((s_q4 * 78) / 1000).max(16),
        0x06204A,
        0x06204A,
        74,
    );
    let pin_r = ((s_q4 * 50) / 1000).max(12);
    crate::icons::fill_circle_shaded_slice(
        fb,
        fb_w,
        eff_h,
        cx_q4,
        cy_q4,
        pin_r,
        0xFFFFFF,
        0xD4DCE8,
        0x64748B,
        255,
    );
    fill_v90_ellipse_sdf_slice(
        fb,
        fb_w,
        eff_h,
        cx_q4,
        cy_q4,
        (pin_r * 42) / 100,
        (pin_r * 42) / 100,
        0x475569,
        180,
    );

    stroke_g2_squircle_rim_slice(fb, fb_w, eff_h, x, y, size, 56, 30);
}

/// Luminous multiply-style translucent blend for overlapping stained-glass Photos petals.
#[inline]
fn blend_photos_multiply(dst: u32, src: u32, alpha: u8) -> u32 {
    if alpha == 0 {
        return dst;
    }
    let dr = (dst >> 16) & 0xFF;
    let dg = (dst >> 8) & 0xFF;
    let db = dst & 0xFF;
    let sr = (src >> 16) & 0xFF;
    let sg = (src >> 8) & 0xFF;
    let sb = src & 0xFF;
    let mr = (dr * sr + 127) / 255;
    let mg = (dg * sg + 127) / 255;
    let mb = (db * sb + 127) / 255;
    let tr = (mr * 74 + sr * 26 + 50) / 100;
    let tg = (mg * 74 + sg * 26 + 50) / 100;
    let tb = (mb * 74 + sb * 26 + 50) / 100;
    blend_pixel(dst, (tr << 16) | (tg << 8) | tb, alpha)
}

/// Dock Icon 3 — macOS Sequoia Photos: soft pearlescent G2 squircle (`#FFFFFF -> #EFF4FA`) with
/// 8 slimmer, elongated classic Apple pill-capsule petals radiating from a clean bright white
/// center aperture with jewel-toned multiply-blend overlap petals.
pub(crate) fn draw_arm64_icon_photos(
    fb: &mut [u32],
    fb_w: usize,
    fb_h: usize,
    x: usize,
    y: usize,
    size: usize,
) {
    let eff_h = v90_eff_h(fb.len(), fb_w, fb_h);
    if eff_h == 0 || size < 14 || x >= fb_w || y >= eff_h {
        return;
    }
    fill_g2_squircle_base_slice(fb, fb_w, eff_h, x, y, size, 0xFFFFFF, 0xEFF4FA, 54, 28);

    let s_q4 = (size as i64) * 16;
    let cx_q4 = (x as i64) * 16 + s_q4 / 2;
    let cy_q4 = (y as i64) * 16 + s_q4 / 2;
    let r_in = (s_q4 * 150) / 1000;
    let r_out = (s_q4 * 324) / 1000;
    let pw = ((s_q4 * 76) / 1000).max(10);

    const PETALS: [(i32, u32); 8] = [
        (270, 0xFF9500), // Top: Apple Orange
        (315, 0xFFD60A), // NE: Sunburst Yellow
        (0, 0x34C759),   // East: Apple Green
        (45, 0x30B0C7),  // SE: Aqua Teal
        (90, 0x007AFF),  // South: Apple Blue
        (135, 0x5856D6), // SW: Royal Indigo
        (180, 0xAF52DE), // West: Vivid Purple
        (225, 0xFF3B52), // NW: Coral Crimson
    ];

    for &(deg, col) in &PETALS {
        let ca = v90_cos_q14(deg);
        let sa = v90_sin_q14(deg);
        let x0 = cx_q4 + v90_q14_mul(r_in, ca);
        let y0 = cy_q4 + v90_q14_mul(r_in, sa);
        let x1 = cx_q4 + v90_q14_mul(r_out, ca);
        let y1 = cy_q4 + v90_q14_mul(r_out, sa);
        let pad = (pw + 24) / 16 + 1;
        let min_x = ((x0.min(x1) / 16) - pad).max(0) as usize;
        let min_y = ((y0.min(y1) / 16) - pad).max(0) as usize;
        let max_x = (((x0.max(x1) / 16) + pad + 1).max(0) as usize).min(fb_w);
        let max_y = (((y0.max(y1) / 16) + pad + 1).max(0) as usize).min(eff_h);

        for py in min_y..max_y {
            let qy = (py as i64) * 16 + 8;
            let row = py * fb_w;
            for px in min_x..max_x {
                let qx = (px as i64) * 16 + 8;
                let d2 = v90_point_seg_dist2_q4(qx, qy, x0, y0, x1, y1);
                let dist = isqrt_u64(d2) as i64;
                let cov = sdf_smooth_cov_band_q4(dist - pw, 12) as u32;
                if cov > 0 {
                    let eff = ((214u32 * cov + 127) / 255) as u8;
                    let idx = row + px;
                    fb[idx] = blend_photos_multiply(fb[idx], col, eff);
                }
            }
        }
    }

    // Clean bright white pearlescent center aperture
    let eye_r = ((s_q4 * 50) / 1000).max(8);
    fill_v90_ellipse_sdf_slice(fb, fb_w, eff_h, cx_q4, cy_q4, eye_r, eye_r, 0xFFFFFF, 240);
    stroke_g2_squircle_rim_slice(fb, fb_w, eff_h, x, y, size, 54, 28);
}

/// Dock Icon 4 — macOS Sequoia Terminal: sleek dark-graphite metallic outer bevel
/// (`#3C3F47 -> #1E2026`), concentric recessed velvety dark screen (`#0D0F14 -> #181B22`, zero
/// thick white inner box), subtle top glass sheen, and crisp pure-white monochrome AA `>_`.
pub(crate) fn draw_arm64_icon_terminal(
    fb: &mut [u32],
    fb_w: usize,
    fb_h: usize,
    x: usize,
    y: usize,
    size: usize,
) {
    let eff_h = v90_eff_h(fb.len(), fb_w, fb_h);
    if eff_h == 0 || size < 14 || x >= fb_w || y >= eff_h {
        return;
    }
    draw_g2_contact_shadow_slice(fb, fb_w, eff_h, x, y, size);

    let cx_q4 = (size as i64) * 8;
    let outer_half_q4 = cx_q4.saturating_sub(4).max(16);
    let bevel_q4 = ((size as i64) * 16 * 58 / 1000).clamp(18, 42);
    let inner_half_q4 = outer_half_q4.saturating_sub(bevel_q4).max(12);
    let x1 = x.saturating_add(size).min(fb_w);
    let y1 = y.saturating_add(size).min(eff_h);
    let den = size.saturating_sub(1).max(1);

    for py in y..y1 {
        let ly = py - y;
        let qy = (ly as i64) * 16 + 8;
        let bezel_col = lerp_color(0x3C3F47, 0x1E2026, ly, den);
        let screen_col = lerp_color(0x0D0F14, 0x181B22, ly, den);
        let row = py * fb_w;

        for px in x..x1 {
            let lx = px - x;
            let qx = (lx as i64) * 16 + 8;
            let sd_out = g2_squircle_sdf_q4(qx, qy, cx_q4, cx_q4, outer_half_q4);
            let out_cov = sdf_smooth_cov_q4(sd_out);
            if out_cov == 0 {
                continue;
            }
            let sd_in = g2_squircle_sdf_q4(qx, qy, cx_q4, cx_q4, inner_half_q4);
            let in_cov = sdf_smooth_cov_q4(sd_in);

            let mut scr = screen_col;
            // Subtle top-left glass reflection across the dark velvety screen
            let diag_lim = (size * 66) / 100;
            if lx + ly < diag_lim {
                let sheen = (((diag_lim - (lx + ly)) * 18) / size.max(1)) as u8;
                scr = blend_pixel(scr, 0xFFFFFF, sheen);
            }
            // Subtle dark machined inner groove along upper bevel edge + faint bottom catch
            if sd_in > -16 && sd_in < 10 {
                let g_w = (16 - (sd_in + 3).abs().min(16)) as u8;
                if ly < size / 2 {
                    scr = blend_pixel(scr, 0x040508, g_w.saturating_mul(8));
                } else {
                    scr = blend_pixel(scr, 0x5E6472, g_w.saturating_mul(4));
                }
            }

            let col = blend_pixel(bezel_col, scr, in_cov);
            let idx = row + px;
            fb[idx] = blend_pixel(fb[idx], col, out_cov);
        }
    }

    // Crisp monochrome pure-white analytical-SDF `>_` prompt
    let s_q4 = (size as i64) * 16;
    let ox_q4 = (x as i64) * 16;
    let oy_q4 = (y as i64) * 16;
    let hw = ((s_q4 * 32) / 1000).max(9);
    let chev: [(i64, i64); 3] = [
        (ox_q4 + (s_q4 * 245) / 1000, oy_q4 + (s_q4 * 342) / 1000),
        (ox_q4 + (s_q4 * 426) / 1000, oy_q4 + (s_q4 * 496) / 1000),
        (ox_q4 + (s_q4 * 245) / 1000, oy_q4 + (s_q4 * 650) / 1000),
    ];
    draw_v90_polyline_sdf_slice(fb, fb_w, eff_h, &chev, hw + 7, 0xFFFFFF, 26);
    draw_v90_polyline_sdf_slice(fb, fb_w, eff_h, &chev, hw, 0xFFFFFF, 255);

    let ux0 = ox_q4 + (s_q4 * 496) / 1000;
    let ux1 = ox_q4 + (s_q4 * 736) / 1000;
    let uy = oy_q4 + (s_q4 * 650) / 1000;
    draw_v90_capsule_sdf_slice(fb, fb_w, eff_h, ux0, uy, ux1, uy, hw + 7, 0xFFFFFF, 26);
    draw_v90_capsule_sdf_slice(fb, fb_w, eff_h, ux0, uy, ux1, uy, hw, 0xFFFFFF, 255);

    stroke_g2_squircle_rim_slice(fb, fb_w, eff_h, x, y, size, 64, 46);
}

/// Dock Icon 5 — Activity Monitor: refined obsidian-graphite G2 squircle with subtle clipped
/// hairline oscilloscope grid and smooth analytical-SDF Apple emerald (`#30D158`) ECG waveform.
pub(crate) fn draw_arm64_icon_monitor(
    fb: &mut [u32],
    fb_w: usize,
    fb_h: usize,
    x: usize,
    y: usize,
    size: usize,
) {
    let eff_h = v90_eff_h(fb.len(), fb_w, fb_h);
    if eff_h == 0 || size < 14 || x >= fb_w || y >= eff_h {
        return;
    }
    fill_g2_squircle_base_slice(fb, fb_w, eff_h, x, y, size, 0x1D222B, 0x0B0E14, 64, 46);

    // Subtle hairline 3x3 oscilloscope grid strictly clipped inside G2 squircle
    let x1 = x.saturating_add(size).min(fb_w);
    let y1 = y.saturating_add(size).min(eff_h);
    let g1 = size / 4;
    let g2 = size / 2;
    let g3 = (size * 3) / 4;
    for py in y..y1 {
        let ly = py - y;
        let is_h = ly == g1 || ly == g2 || ly == g3;
        let row = py * fb_w;
        for px in x..x1 {
            let lx = px - x;
            let is_v = lx == g1 || lx == g2 || lx == g3;
            if (!is_h && !is_v) || lx < 2 || ly < 2 || lx + 2 >= size || ly + 2 >= size {
                continue;
            }
            let cov = g2_squircle_coverage(lx, ly, size);
            if cov > 0 {
                let a = ((24u32 * cov as u32) / 255) as u8;
                let idx = row + px;
                fb[idx] = blend_pixel(fb[idx], 0x30D158, a);
            }
        }
    }

    let s_q4 = (size as i64) * 16;
    let ox_q4 = (x as i64) * 16;
    let oy_q4 = (y as i64) * 16;
    let wave: [(i64, i64); 9] = [
        (ox_q4 + (s_q4 * 120) / 1000, oy_q4 + (s_q4 * 565) / 1000),
        (ox_q4 + (s_q4 * 255) / 1000, oy_q4 + (s_q4 * 565) / 1000),
        (ox_q4 + (s_q4 * 325) / 1000, oy_q4 + (s_q4 * 455) / 1000),
        (ox_q4 + (s_q4 * 385) / 1000, oy_q4 + (s_q4 * 600) / 1000),
        (ox_q4 + (s_q4 * 472) / 1000, oy_q4 + (s_q4 * 240) / 1000),
        (ox_q4 + (s_q4 * 562) / 1000, oy_q4 + (s_q4 * 752) / 1000),
        (ox_q4 + (s_q4 * 636) / 1000, oy_q4 + (s_q4 * 472) / 1000),
        (ox_q4 + (s_q4 * 712) / 1000, oy_q4 + (s_q4 * 565) / 1000),
        (ox_q4 + (s_q4 * 880) / 1000, oy_q4 + (s_q4 * 565) / 1000),
    ];

    let (peak_x, peak_y) = wave[4];
    fill_v90_radial_glow_slice(
        fb,
        fb_w,
        eff_h,
        peak_x,
        peak_y + (s_q4 * 68) / 1000,
        (s_q4 * 265) / 1000,
        0x30D158,
        0x0C2E1B,
        62,
    );

    let core_hw = ((s_q4 * 30) / 1000).max(9);
    let glow_hw = ((s_q4 * 60) / 1000).max(16);
    let hot_hw = ((s_q4 * 12) / 1000).max(5);
    draw_v90_polyline_sdf_slice(fb, fb_w, eff_h, &wave, glow_hw, 0x30D158, 72);
    draw_v90_polyline_sdf_slice(fb, fb_w, eff_h, &wave, core_hw, 0x30D158, 255);
    draw_v90_polyline_sdf_slice(fb, fb_w, eff_h, &wave, hot_hw, 0xD2FFE0, 195);

    fill_v90_radial_glow_slice(
        fb,
        fb_w,
        eff_h,
        peak_x,
        peak_y,
        ((s_q4 * 96) / 1000).max(18),
        0x68F28A,
        0x30D158,
        110,
    );
    crate::icons::fill_circle_shaded_slice(
        fb,
        fb_w,
        eff_h,
        peak_x,
        peak_y,
        ((s_q4 * 48) / 1000).max(11),
        0xFFFFFF,
        0xD4FFE2,
        0x30D158,
        255,
    );

    stroke_g2_squircle_rim_slice(fb, fb_w, eff_h, x, y, size, 64, 44);
}

/// Dock Icon 6 — System Settings: brushed anodized silver G2 squircle (`#E4E7EE -> #989FA9`),
/// CNC-milled dark recessed circular well, and 4x4 continuous-SDF dual-layer machined gear:
/// 12 silky-smooth tapered gunmetal outer teeth with CNC tip & root fillets + counter-shaded
/// brushed titanium-silver 6-spoke inner wheel and chrome axle hub.
pub(crate) fn draw_arm64_icon_settings(
    fb: &mut [u32],
    fb_w: usize,
    fb_h: usize,
    x: usize,
    y: usize,
    size: usize,
) {
    let eff_h = v90_eff_h(fb.len(), fb_w, fb_h);
    if eff_h == 0 || size < 14 || x >= fb_w || y >= eff_h {
        return;
    }
    fill_g2_squircle_base_slice(fb, fb_w, eff_h, x, y, size, 0xE4E7EE, 0x989FA9, 66, 40);

    let s_q4 = (size as i64) * 16;
    let cx_q4 = (x as i64) * 16 + s_q4 / 2;
    let cy_q4 = (y as i64) * 16 + s_q4 / 2;

    // CNC-milled recessed dark circular well with lower specular chamfer lip
    let well_r = (s_q4 * 408) / 1000;
    fill_v90_ellipse_sdf_slice(fb, fb_w, eff_h, cx_q4, cy_q4 + 8, well_r + 5, well_r + 5, 0xFFFFFF, 78);
    crate::icons::fill_circle_shaded_slice(
        fb,
        fb_w,
        eff_h,
        cx_q4,
        cy_q4,
        well_r,
        0x11151E,
        0x1E2430,
        0x353E4E,
        252,
    );

    // 4x4 continuous-SDF precision 12-tooth machined outer gunmetal ring + 6-spoke titanium inner wheel
    let r_tip = (s_q4 * 368) / 1000;
    let r_root = (s_q4 * 272) / 1000;
    let r_body = (s_q4 * 288) / 1000;
    let r_outer_in = (s_q4 * 226) / 1000;
    let r_wheel_out = (s_q4 * 224) / 1000;
    let r_wheel_in = (s_q4 * 188) / 1000;
    let r_hub_out = (s_q4 * 122) / 1000;
    let r_bore = (s_q4 * 58) / 1000;
    let w_root = (s_q4 * 43) / 1000;
    let w_tip = (s_q4 * 23) / 1000;
    let tooth_span = (r_tip - r_root).max(1);
    let fillet = ((s_q4 * 8) / 1000).max(3);
    let spoke_hw = ((s_q4 * 16) / 1000).max(7);

    const TOOTH_AXES: [(i64, i64); 4] = [
        (16_384, 0),
        (14_189, 8_192),
        (8_192, 14_189),
        (0, 16_384),
    ];
    const SPOKE_LINES_6: [(i64, i64); 3] = [
        (16_384, 0),
        (8_192, 14_189),
        (-8_192, 14_189),
    ];

    let reach = r_tip + 22;
    let min_x = ((cx_q4 - reach) / 16).max(0) as usize;
    let min_y = ((cy_q4 - reach) / 16).max(0) as usize;
    let max_x = (((cx_q4 + reach + 15) / 16).max(0) as usize).min(fb_w);
    let max_y = (((cy_q4 + reach + 15) / 16).max(0) as usize).min(eff_h);
    let shade_den = (r_tip * 2).max(1);

    for py in min_y..max_y {
        let base_y = (py as i64) * 16;
        let row = py * fb_w;
        for px in min_x..max_x {
            let base_x = (px as i64) * 16;
            let mut out_cov_sum = 0u32;
            let mut or_s = 0u32;
            let mut og_s = 0u32;
            let mut ob_s = 0u32;
            let mut in_cov_sum = 0u32;
            let mut ir_s = 0u32;
            let mut ig_s = 0u32;
            let mut ib_s = 0u32;

            for sy in 0..4i64 {
                let dy = base_y + sy * 4 + 2 - cy_q4;
                let ay = dy.abs();
                let dy2 = dy * dy;
                let grad_t = (((dy + r_tip).clamp(0, shade_den) * 255) / shade_den) as usize;
                let (gun_base, whl_base) = if grad_t <= 128 {
                    (
                        lerp_color(0xC2CAD8, 0x828C9E, grad_t, 128),
                        lerp_color(0xF6F8FC, 0xC4CDD9, grad_t, 128),
                    )
                } else {
                    (
                        lerp_color(0x828C9E, 0x525B6B, grad_t - 128, 127),
                        lerp_color(0xC4CDD9, 0x8692A6, grad_t - 128, 127),
                    )
                };

                for sx in 0..4i64 {
                    let dx = base_x + sx * 4 + 2 - cx_q4;
                    let ax = dx.abs();
                    let rp = isqrt_u64((dx * dx + dy2) as u64) as i64;
                    if rp > r_tip + 14 {
                        continue;
                    }

                    // 1. Continuous analytical SDF for 12 tapered trapezoidal teeth + smooth fillets
                    let mut best_proj = -1i64;
                    let mut best_u = TOOTH_AXES[0];
                    for &axis in &TOOTH_AXES {
                        let p = ax * axis.0 + ay * axis.1;
                        if p > best_proj {
                            best_proj = p;
                            best_u = axis;
                        }
                    }
                    let rx = best_proj >> 14;
                    let ry = (ax * best_u.1 - ay * best_u.0).abs() >> 14;
                    let t_tooth = (rx - r_root).clamp(0, tooth_span);
                    let hw = w_root - ((w_root - w_tip) * t_tooth) / tooth_span;
                    let d_side = ((ry - (hw - fillet)) * 96) / 100;
                    let d_tip = rx - (r_tip - fillet);
                    let d_root = r_root - rx;
                    let d_tooth = if d_side > 0 && d_tip > 0 {
                        isqrt_u64((d_side * d_side + d_tip * d_tip) as u64) as i64 - fillet
                    } else {
                        d_side.max(d_tip).max(d_root) - fillet
                    };
                    let d_ring_out = rp - r_body;
                    let diff_b = (d_ring_out - d_tooth).abs();
                    let d_un = if diff_b < 10 {
                        let h = 10 - diff_b;
                        d_ring_out.min(d_tooth) - (h * h) / 40
                    } else {
                        d_ring_out.min(d_tooth)
                    };
                    let d_outer = d_un.max(r_outer_in - rp);

                    let c_out = sdf_smooth_cov_band_q4(d_outer, 5) as u32;
                    if c_out > 0 {
                        let mut col = gun_base;
                        if rp > 8 {
                            let norm_r = ((rp * 142) / 100).max(1);
                            let d_main = ((dx + dy).abs() * 255) / norm_r;
                            let sheen = (255 - d_main.clamp(0, 255)) as u32;
                            col = blend_pixel(col, 0xFFFFFF, ((sheen * 58) / 255) as u8);
                        }
                        if (rp - r_root).abs() < 9 {
                            col = blend_pixel(col, 0x353E4E, 58);
                        }
                        if d_outer > -11 && dy < 0 {
                            col = blend_pixel(col, 0xFFFFFF, 74);
                        }
                        or_s += ((col >> 16) & 0xFF) * c_out;
                        og_s += ((col >> 8) & 0xFF) * c_out;
                        ob_s += (col & 0xFF) * c_out;
                        out_cov_sum += c_out;
                    }

                    // 2. Continuous analytical SDF for counter-shaded 6-spoke machined inner wheel
                    let d_ann = (r_hub_out - rp).max(rp - r_wheel_in);
                    let mut d_spoke = i64::MAX;
                    for &(sx_u, sy_u) in &SPOKE_LINES_6 {
                        let perp = (dx * sy_u - dy * sx_u).abs() >> 14;
                        let ds = perp - spoke_hw;
                        if ds < d_spoke {
                            d_spoke = ds;
                        }
                    }
                    let d_cutout = d_ann.max(-d_spoke);
                    let d_inner = (rp - r_wheel_out).max(-d_cutout).max(r_bore - rp);

                    let c_in = sdf_smooth_cov_band_q4(d_inner, 5) as u32;
                    if c_in > 0 {
                        let mut col = whl_base;
                        if rp > 8 {
                            let norm_r = ((rp * 142) / 100).max(1);
                            let d_counter = ((dx - dy).abs() * 255) / norm_r;
                            let sheen = (255 - d_counter.clamp(0, 255)) as u32;
                            col = blend_pixel(col, 0xFFFFFF, ((sheen * 62) / 255) as u8);
                        }
                        if rp > r_wheel_out - 16 {
                            col = blend_pixel(col, 0x262E3C, 66);
                        }
                        if rp <= r_hub_out && rp >= r_bore {
                            let hub_col = if dy < 0 { 0xFCFEFF } else { 0xB2BCCB };
                            col = blend_pixel(col, hub_col, 128);
                        }
                        if d_inner > -10 && dy < 0 {
                            col = blend_pixel(col, 0xFFFFFF, 68);
                        }
                        ir_s += ((col >> 16) & 0xFF) * c_in;
                        ig_s += ((col >> 8) & 0xFF) * c_in;
                        ib_s += (col & 0xFF) * c_in;
                        in_cov_sum += c_in;
                    }
                }
            }

            let idx = row + px;
            if out_cov_sum > 0 {
                let avg = (((or_s + out_cov_sum / 2) / out_cov_sum) << 16)
                    | (((og_s + out_cov_sum / 2) / out_cov_sum) << 8)
                    | ((ob_s + out_cov_sum / 2) / out_cov_sum);
                let cov = ((out_cov_sum + 8) / 16).min(255) as u8;
                fb[idx] = blend_pixel(fb[idx], avg, cov);
            }
            if in_cov_sum > 0 {
                let avg = (((ir_s + in_cov_sum / 2) / in_cov_sum) << 16)
                    | (((ig_s + in_cov_sum / 2) / in_cov_sum) << 8)
                    | ((ib_s + in_cov_sum / 2) / in_cov_sum);
                let cov = ((in_cov_sum + 8) / 16).min(255) as u8;
                fb[idx] = blend_pixel(fb[idx], avg, cov);
            }
        }
    }

    // Recessed machined axle bore + specular inner lip
    crate::icons::fill_circle_shaded_slice(
        fb,
        fb_w,
        eff_h,
        cx_q4,
        cy_q4,
        r_bore,
        0x070A10,
        0x111722,
        0x293242,
        252,
    );
    draw_v90_arc_sdf_slice(fb, fb_w, eff_h, cx_q4, cy_q4, r_bore + 4, 0, 360, 5, 0xBAC8DC, 108);

    stroke_g2_squircle_rim_slice(fb, fb_w, eff_h, x, y, size, 66, 40);
}

/// Dock Icon 7 — macOS Sequoia Frosted-Mesh Tapered Glass Trash Basket:
/// snug flush ambient contact shadow, recessed elliptical cavity with inner rim highlight,
/// subtle folded pearl-white paper corner peeking cleanly inside the frosted cylinder,
/// translucent curved-lip tapered body, curved mesh ribs/hoops, and brushed elliptical top lip.
pub(crate) fn draw_arm64_icon_trash(
    fb: &mut [u32],
    fb_w: usize,
    fb_h: usize,
    x: usize,
    y: usize,
    size: usize,
) {
    let eff_h = v90_eff_h(fb.len(), fb_w, fb_h);
    if eff_h == 0 || size < 14 || x >= fb_w || y >= eff_h {
        return;
    }
    let s_q4 = (size as i64) * 16;
    let ox_q4 = (x as i64) * 16;
    let oy_q4 = (y as i64) * 16;
    let cx_q4 = ox_q4 + s_q4 / 2;
    let top_y = oy_q4 + (s_q4 * 206) / 1000;
    let bot_y = oy_q4 + (s_q4 * 908) / 1000;
    let top_hw = (s_q4 * 342) / 1000;
    let bot_hw = (s_q4 * 234) / 1000;
    let rim_ry = ((s_q4 * 96) / 1000).max(18);
    let base_ry = ((s_q4 * 54) / 1000).max(11);

    // 1. Soft quadratic-falloff ambient shadow snugged flush right beneath the bin base (zero gap)
    let sh_cy = bot_y + (base_ry * 105) / 100;
    let sh_rx = ((bot_hw * 146) / 100).max(1);
    let sh_ry = ((s_q4 * 116) / 1000).max(18);
    let sx0 = ((cx_q4 - sh_rx - 16) / 16).max(0) as usize;
    let sy0 = ((sh_cy - sh_ry - 16) / 16).max(0) as usize;
    let sx1 = (((cx_q4 + sh_rx + 31) / 16).max(0) as usize).min(fb_w);
    let sy1 = (((sh_cy + sh_ry + 31) / 16).max(0) as usize).min(eff_h);
    for py in sy0..sy1 {
        let dy = (py as i64) * 16 + 8 - sh_cy;
        let ny = (dy * 1000) / sh_ry;
        let ny2 = ny * ny;
        let row = py * fb_w;
        for px in sx0..sx1 {
            let dx = (px as i64) * 16 + 8 - cx_q4;
            let nx = (dx * 1000) / sh_rx;
            let r2 = nx * nx + ny2;
            if r2 >= 1_000_000 {
                continue;
            }
            let r_norm = isqrt_u64(r2 as u64) as i64;
            let rem = (1000 - r_norm).max(0) as u64;
            let a = ((rem * rem * 112) / 1_000_000) as u8;
            if a > 0 {
                let idx = row + px;
                fb[idx] = blend_pixel(fb[idx], 0x02050D, a);
            }
        }
    }
    // Tight flush contact occlusion crease tucked directly against curved bottom rim
    fill_v90_ellipse_sdf_slice(
        fb,
        fb_w,
        eff_h,
        cx_q4,
        bot_y + (base_ry * 52) / 100,
        (bot_hw * 106) / 100,
        (base_ry * 86) / 100,
        0x02050D,
        86,
    );

    // 2. Dark recessed elliptical cavity + recessed inner rim highlight + back metallic lip
    fill_v90_ellipse_sdf_slice(fb, fb_w, eff_h, cx_q4, top_y, top_hw, rim_ry, 0x465268, 232);
    fill_v90_ellipse_sdf_slice(
        fb,
        fb_w,
        eff_h,
        cx_q4,
        top_y + rim_ry / 5,
        (top_hw * 86) / 100,
        (rim_ry * 74) / 100,
        0x1A2130,
        222,
    );
    draw_v90_ellipse_arc_sdf_slice(
        fb,
        fb_w,
        eff_h,
        cx_q4,
        top_y + rim_ry / 7,
        (top_hw * 89) / 100,
        (rim_ry * 76) / 100,
        true,
        ((s_q4 * 9) / 1000).max(4),
        0xCBD7E8,
        138,
    );
    let rim_hw = ((s_q4 * 15) / 1000).max(6);
    draw_v90_ellipse_arc_sdf_slice(
        fb,
        fb_w,
        eff_h,
        cx_q4,
        top_y,
        top_hw,
        rim_ry,
        true,
        (rim_hw * 78) / 100,
        0xB8C5D8,
        236,
    );

    // 3. Subtle soft folded white paper corner peeking cleanly inside the frosted cylinder
    let p_left = (cx_q4 - (top_hw * 26) / 100, top_y + (rim_ry * 72) / 100);
    let p_peak = (cx_q4 + (top_hw * 24) / 100, top_y - (rim_ry * 66) / 100);
    let p_fold = (cx_q4 + (top_hw * 12) / 100, top_y + (rim_ry * 86) / 100);
    let p_right = (cx_q4 + (top_hw * 64) / 100, top_y + (rim_ry * 52) / 100);
    fill_v90_triangle_sdf_slice(fb, fb_w, eff_h, p_left, p_peak, p_fold, 0xF6F9FF, 238);
    fill_v90_triangle_sdf_slice(fb, fb_w, eff_h, p_peak, p_right, p_fold, 0xCAD6E6, 226);
    // Soft translucent glow of folded paper resting inside the upper frosted cylinder
    fill_v90_ellipse_sdf_slice(
        fb,
        fb_w,
        eff_h,
        cx_q4 + (top_hw * 12) / 100,
        top_y + ((bot_y - top_y) * 26) / 100,
        (top_hw * 48) / 100,
        ((bot_y - top_y) * 22) / 100,
        0xF2F7FF,
        76,
    );

    // 4. 4x4 supersampled translucent frosted-glass tapered cylinder body bounded by exact front curve
    let min_x = ((cx_q4 - top_hw - 20) / 16).max(0) as usize;
    let max_x = (((cx_q4 + top_hw + 31) / 16).max(0) as usize).min(fb_w);
    let min_y = ((top_y - 16) / 16).max(0) as usize;
    let max_y = (((bot_y + base_ry + 24) / 16).max(0) as usize).min(eff_h);
    let h_span = (bot_y - top_y).max(1);
    let top_hw_safe = top_hw.max(1);
    let top_hw2 = top_hw_safe * top_hw_safe;
    let lip_sh_h = (h_span / 5).max(1);

    for py in min_y..max_y {
        let base_y = (py as i64) * 16;
        let row = py * fb_w;
        for px in min_x..max_x {
            let base_x = (px as i64) * 16;
            let mut hits = 0u32;
            let mut sum_r = 0u32;
            let mut sum_g = 0u32;
            let mut sum_b = 0u32;
            let mut sum_a = 0u32;

            for sy in 0..4i64 {
                let qy = base_y + sy * 4 + 2;
                if qy < top_y || qy > bot_y + base_ry {
                    continue;
                }
                let ty = (qy - top_y).clamp(0, h_span);
                let hw = top_hw - ((top_hw - bot_hw) * ty) / h_span;
                let v_col = lerp_color(0xE2EAF6, 0x99A8BE, ty as usize, h_span as usize);

                for sx in 0..4i64 {
                    let qx = base_x + sx * 4 + 2;
                    let dx = qx - cx_q4;
                    if dx.abs() > hw {
                        continue;
                    }
                    let ex_top = dx.abs().min(top_hw_safe);
                    let rad2 = (top_hw2 - ex_top * ex_top).max(0) as u64;
                    let y_front = top_y + (rim_ry * (isqrt_u64(rad2) as i64)) / top_hw_safe;
                    if qy < y_front {
                        continue;
                    }
                    if qy > bot_y {
                        let ex = dx as i128;
                        let ey = (qy - bot_y) as i128;
                        let a = bot_hw.max(1) as i128;
                        let b = base_ry.max(1) as i128;
                        if ex * ex * b * b + ey * ey * a * a > a * a * b * b {
                            continue;
                        }
                    }

                    // Cylindrical 3D frosted-glass lighting: left specular strip + right rim bounce
                    let nx_perm = (dx * 1000) / hw.max(1);
                    let mut col = v_col;
                    let mut a_tap: u32 = 150;
                    if (-740..=-240).contains(&nx_perm) {
                        let dist_hl = (nx_perm + 490).abs();
                        let hl = (((250 - dist_hl).max(0) * 92) / 250) as u8;
                        col = blend_pixel(col, 0xFFFFFF, hl);
                        a_tap = 172;
                    } else if nx_perm > 520 {
                        let rb = (((nx_perm - 520).min(480) * 36) / 480) as u8;
                        col = blend_pixel(col, 0xE6F0FC, rb);
                    } else if nx_perm > 200 {
                        let sh = (((nx_perm - 200).min(320) * 48) / 320) as u8;
                        col = blend_pixel(col, 0x1D2638, sh);
                    }
                    // Soft curved under-lip shadow directly beneath the front elliptical rim
                    let below_lip = qy - y_front;
                    if below_lip >= 0 && below_lip < lip_sh_h {
                        let top_sh = (((lip_sh_h - below_lip) * 58) / lip_sh_h) as u8;
                        col = blend_pixel(col, 0x1C2434, top_sh);
                    }

                    sum_r += (col >> 16) & 0xFF;
                    sum_g += (col >> 8) & 0xFF;
                    sum_b += col & 0xFF;
                    sum_a += a_tap;
                    hits += 1;
                }
            }

            if hits > 0 {
                let avg = (((sum_r + hits / 2) / hits) << 16)
                    | (((sum_g + hits / 2) / hits) << 8)
                    | ((sum_b + hits / 2) / hits);
                let eff_a = ((sum_a + 8) / 16).min(255) as u8;
                let idx = row + px;
                fb[idx] = blend_pixel(fb[idx], avg, eff_a);
            }
        }
    }

    // 5. Tapered vertical metallic mesh ribs + true-perspective curved horizontal hoops
    let rib_hw = ((s_q4 * 9) / 1000).max(4);
    for step in [-66i64, -33, 0, 33, 66] {
        let tx = cx_q4 + (top_hw * step) / 100;
        let bx = cx_q4 + (bot_hw * step) / 100;
        let rad_f = isqrt_u64((10_000 - step * step).max(0) as u64) as i64;
        let ty = top_y + (rim_ry * rad_f) / 100;
        let by = bot_y + (base_ry * rad_f) / 100;
        draw_v90_capsule_sdf_slice(fb, fb_w, eff_h, tx, ty, bx, by, rib_hw, 0x485468, 128);
        draw_v90_capsule_sdf_slice(
            fb,
            fb_w,
            eff_h,
            tx + rib_hw,
            ty,
            bx + rib_hw,
            by,
            (rib_hw * 70) / 100,
            0xF4F8FF,
            94,
        );
    }
    for row_frac in [36i64, 60, 82] {
        let ry_q4 = top_y + ((bot_y - top_y) * row_frac) / 100;
        let hw_row = top_hw - ((top_hw - bot_hw) * row_frac) / 100;
        let sag = ((rim_ry * (100 - row_frac) + base_ry * row_frac) * 90) / 10_000;
        draw_v90_quad_bezier_slice(
            fb,
            fb_w,
            eff_h,
            cx_q4 - hw_row,
            ry_q4,
            cx_q4,
            ry_q4 + sag * 2,
            cx_q4 + hw_row,
            ry_q4,
            rib_hw,
            0x525F74,
            114,
        );
        draw_v90_quad_bezier_slice(
            fb,
            fb_w,
            eff_h,
            cx_q4 - hw_row,
            ry_q4 - rib_hw / 2,
            cx_q4,
            ry_q4 + sag * 2 - rib_hw / 2,
            cx_q4 + hw_row,
            ry_q4 - rib_hw / 2,
            (rib_hw * 65) / 100,
            0xF2F7FF,
            68,
        );
    }

    // 6. Crisp brushed metallic side rails, curved base ring, and analytical curved elliptical top lip
    let side_hw = ((s_q4 * 11) / 1000).max(5);
    let tl = (cx_q4 - top_hw, top_y);
    let tr = (cx_q4 + top_hw, top_y);
    let bl = (cx_q4 - bot_hw, bot_y);
    let br = (cx_q4 + bot_hw, bot_y);
    draw_v90_capsule_sdf_slice(fb, fb_w, eff_h, tl.0, tl.1, bl.0, bl.1, side_hw, 0xEDF3FC, 214);
    draw_v90_capsule_sdf_slice(fb, fb_w, eff_h, tr.0, tr.1, br.0, br.1, side_hw, 0x919EB2, 210);

    // Exact curved brushed metallic bottom base rim
    draw_v90_ellipse_arc_sdf_slice(
        fb,
        fb_w,
        eff_h,
        cx_q4,
        bot_y,
        bot_hw,
        base_ry,
        false,
        ((s_q4 * 13) / 1000).max(5),
        0xCDD7E6,
        232,
    );

    // Under-lip bevel shadow directly beneath curved elliptical front lip
    draw_v90_ellipse_arc_sdf_slice(
        fb,
        fb_w,
        eff_h,
        cx_q4,
        top_y + (rim_hw * 75) / 100,
        top_hw,
        rim_ry,
        false,
        (rim_hw * 58) / 100,
        0x4E5C72,
        165,
    );
    // Main brushed metallic curved elliptical front lip
    draw_v90_ellipse_arc_sdf_slice(
        fb,
        fb_w,
        eff_h,
        cx_q4,
        top_y,
        top_hw,
        rim_ry,
        false,
        rim_hw,
        0xEAF1FA,
        248,
    );
    // Crisp anodized specular highlight gleam along front metallic lip crest
    draw_v90_ellipse_arc_sdf_slice(
        fb,
        fb_w,
        eff_h,
        cx_q4 - top_hw / 8,
        top_y - rim_hw / 4,
        (top_hw * 78) / 100,
        (rim_ry * 94) / 100,
        false,
        (rim_hw * 44) / 100,
        0xFFFFFF,
        198,
    );
}

/// Clean SF-Symbol-inspired Apple Silicon CPU chip micro-glyph (`12x12` footprint):
/// crisp rounded chip body, subtle centered inner die square, and balanced clean outer pins.
pub(crate) fn draw_arm64_cpu_glyph_slice(
    fb: &mut [u32],
    stride: usize,
    fb_h: usize,
    x: usize,
    y: usize,
    color: u32,
) {
    let eff_h = v90_eff_h(fb.len(), stride, fb_h);
    if eff_h == 0 || x >= stride || y >= eff_h {
        return;
    }
    let ox = (x as i64) * 16;
    let oy = (y as i64) * 16;
    let cx = ox + 96; // x + 6.0px
    let cy = oy + 96; // y + 6.0px

    // 8 crisp balanced outer pins (2 per side, clean 1.1px stroke, zero 1px noise clutter)
    let pin_hw = 8i64;
    let p_a = 68i64;
    let p_b = 124i64;
    let pins: [(i64, i64, i64, i64); 8] = [
        (ox + p_a, oy + 12, ox + p_a, oy + 32),
        (ox + p_b, oy + 12, ox + p_b, oy + 32),
        (ox + p_a, oy + 160, ox + p_a, oy + 180),
        (ox + p_b, oy + 160, ox + p_b, oy + 180),
        (ox + 12, oy + p_a, ox + 32, oy + p_a),
        (ox + 12, oy + p_b, ox + 32, oy + p_b),
        (ox + 160, oy + p_a, ox + 180, oy + p_a),
        (ox + 160, oy + p_b, ox + 180, oy + p_b),
    ];
    for &(x0, y0, x1, y1) in &pins {
        draw_v90_capsule_sdf_slice(fb, stride, eff_h, x0, y0, x1, y1, pin_hw, color, 212);
    }

    // Crisp rounded chip body (`7.5x7.5px`) + clean subtle inner die square (`3.5x3.5px`)
    draw_v90_rbox_sdf_slice(fb, stride, eff_h, cx, cy, 58, 58, 22, 9, color, 40, color, 240);
    draw_v90_rbox_sdf_slice(fb, stride, eff_h, cx, cy, 26, 26, 8, 0, color, 195, color, 0);
}

/// Crisp SF-style macOS Battery micro-glyph (`21x10` footprint):
/// smooth SDF rounded outer shell, genuine ~2px inner gap around the rounded charge fill,
/// and a sleek rounded positive terminal nub separated by a crisp 1px air gap.
#[allow(clippy::too_many_arguments)]
pub(crate) fn draw_arm64_battery_glyph_slice(
    fb: &mut [u32],
    stride: usize,
    fb_h: usize,
    x: usize,
    y: usize,
    pct: u8,
    is_light: bool,
) {
    let eff_h = v90_eff_h(fb.len(), stride, fb_h);
    if eff_h == 0 || x >= stride || y >= eff_h {
        return;
    }
    let ox = (x as i64) * 16;
    let oy = (y as i64) * 16;

    let (shell_col, shell_a, nub_col, nub_a) = if is_light {
        (0x334155u32, 205u8, 0x475569u32, 195u8)
    } else {
        (0xE2E8F0u32, 225u8, 0xCBD5E1u32, 212u8)
    };

    // Outer rounded battery shell (`18x10px`, centered at x+9.0, y+5.0, smooth 1.0px SDF rim)
    draw_v90_rbox_sdf_slice(
        fb,
        stride,
        eff_h,
        ox + 144,
        oy + 80,
        136,
        72,
        36,
        8,
        0,
        0,
        shell_col,
        shell_a,
    );

    // Sleek rounded positive terminal nub separated by clean 1px air gap (`x+19.2..20.8`)
    draw_v90_capsule_sdf_slice(
        fb,
        stride,
        eff_h,
        ox + 314,
        oy + 64,
        ox + 314,
        oy + 96,
        13,
        nub_col,
        nub_a,
    );

    // Rounded proportional charge fill inset with clean ~1.8px gap from inner border wall
    let clamped = pct.min(100) as i64;
    if clamped > 0 {
        let fill_col = if clamped <= 20 {
            0xFF3B30u32
        } else if clamped <= 45 {
            0xFF9F0Au32
        } else {
            0x34C759u32
        };
        let fill_x0 = ox + 46; // x + 2.875px (leaves crisp empty gap inside border at x+0..1.0)
        let max_w_q4 = 196i64; // 12.25px full charge -> ends at x + 15.125px (symmetric gap!)
        let fill_w_q4 = ((max_w_q4 * clamped) / 100).max(28).min(max_w_q4);
        let fill_cx = fill_x0 + fill_w_q4 / 2;
        draw_v90_rbox_sdf_slice(
            fb,
            stride,
            eff_h,
            fill_cx,
            oy + 80,
            fill_w_q4 / 2,
            34,
            16,
            0,
            fill_col,
            255,
            0,
            0,
        );
    }
}

/// Crisp SF Symbol glyphs rendered inside the 4 ARM64 Hero Window telemetry pills.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ArmTelemetrySymbol {
    Display,      // VirtIO-GPU 2D: Display/Monitor glyph
    MemoryShield, // MMU ON · EL1: CPU/Memory Shield glyph
    ShieldCheck,  // SHA-256 Verified: Shield-Checkmark glyph
    Power,        // PSCI Power: Power button glyph
}

/// Analytical-SDF signed distance to a symmetric Apple SF Shield centered in `10x10` at `(ox, oy)`.
#[inline]
fn sf_shield_sdf_q4(qx: i64, qy: i64, ox: i64, oy: i64) -> i64 {
    let cx = ox + 80;
    let dx = (qx - cx).abs();
    let y_top = oy + 18;
    let y_mid = oy + 80;
    let y_bot = oy + 146;
    let half_w = 54i64;

    if qy < y_top {
        let ex = (dx - half_w).max(0);
        let ey = y_top - qy;
        return isqrt_u64((ex * ex + ey * ey) as u64) as i64;
    }
    if qy <= y_mid {
        let d_top = y_top - qy;
        let d_side = dx - half_w;
        if d_side > 0 {
            return d_side;
        }
        return d_top.max(d_side);
    }
    // Lower tapered chevron from (half_w, y_mid) down to pointed apex (0, y_bot)
    let ax = half_w;
    let ay = y_mid;
    let bx = 0i64;
    let by = y_bot;
    let vx = bx - ax;
    let vy = by - ay;
    let len = isqrt_u64((vx * vx + vy * vy) as u64).max(1) as i64;
    // Outward normal of right-hand descending edge is (+vy, -vx) = (+66, +54)
    let signed_edge = ((dx - ax) * vy - (qy - ay) * vx) / len;
    if qy <= y_bot && signed_edge <= 0 {
        signed_edge.max(y_top - qy)
    } else {
        let d2 = v90_point_seg_dist2_q4(dx, qy, ax, ay, bx, by);
        isqrt_u64(d2) as i64
    }
}

/// Renders one of the 4 crisp `10x10` analytical-SDF SF Symbols for ARM64 telemetry pills.
pub(crate) fn draw_telemetry_symbol_slice(
    fb: &mut [u32],
    stride: usize,
    fb_h: usize,
    x: usize,
    y: usize,
    symbol: ArmTelemetrySymbol,
    color: u32,
) {
    let eff_h = v90_eff_h(fb.len(), stride, fb_h);
    if eff_h == 0 || x >= stride || y >= eff_h {
        return;
    }
    let ox = (x as i64) * 16;
    let oy = (y as i64) * 16;

    match symbol {
        ArmTelemetrySymbol::Display => {
            // SF Symbol `display`: crisp rounded monitor screen + center stand neck + base foot
            draw_v90_rbox_sdf_slice(
                fb,
                stride,
                eff_h,
                ox + 80,
                oy + 58,
                68,
                46,
                16,
                9,
                color,
                38,
                color,
                245,
            );
            draw_v90_capsule_sdf_slice(fb, stride, eff_h, ox + 80, oy + 106, ox + 80, oy + 138, 9, color, 240);
            draw_v90_capsule_sdf_slice(fb, stride, eff_h, ox + 46, oy + 142, ox + 114, oy + 142, 9, color, 245);
        }
        ArmTelemetrySymbol::MemoryShield => {
            // SF Symbol CPU/Memory Protection Shield: smooth SDF shield + inner silicon die core
            let min_x = x.saturating_sub(1);
            let min_y = y.saturating_sub(1);
            let max_x = x.saturating_add(11).min(stride);
            let max_y = y.saturating_add(11).min(eff_h);
            for py in min_y..max_y {
                let qy = (py as i64) * 16 + 8;
                let row = py * stride;
                for px in min_x..max_x {
                    let qx = (px as i64) * 16 + 8;
                    let sd = sf_shield_sdf_q4(qx, qy, ox, oy);
                    let idx = row + px;
                    let fcov = sdf_smooth_cov_q4(sd) as u32;
                    if fcov > 0 {
                        let fa = ((44u32 * fcov + 127) / 255) as u8;
                        fb[idx] = blend_pixel(fb[idx], color, fa);
                    }
                    let scov = sdf_smooth_cov_q4(sd.abs() - 9) as u32;
                    if scov > 0 {
                        let sa = ((242u32 * scov + 127) / 255) as u8;
                        fb[idx] = blend_pixel(fb[idx], color, sa);
                    }
                }
            }
            // Crisp centered protection cross (`+`) distinct from ShieldCheck's diagonal checkmark
            draw_v90_capsule_sdf_slice(fb, stride, eff_h, ox + 55, oy + 74, ox + 105, oy + 74, 7, color, 255);
            draw_v90_capsule_sdf_slice(fb, stride, eff_h, ox + 80, oy + 49, ox + 80, oy + 99, 7, color, 255);
        }
        ArmTelemetrySymbol::ShieldCheck => {
            // SF Symbol `checkmark.shield`: smooth SDF shield + razor-sharp checkmark inside
            let min_x = x.saturating_sub(1);
            let min_y = y.saturating_sub(1);
            let max_x = x.saturating_add(11).min(stride);
            let max_y = y.saturating_add(11).min(eff_h);
            for py in min_y..max_y {
                let qy = (py as i64) * 16 + 8;
                let row = py * stride;
                for px in min_x..max_x {
                    let qx = (px as i64) * 16 + 8;
                    let sd = sf_shield_sdf_q4(qx, qy, ox, oy);
                    let idx = row + px;
                    let fcov = sdf_smooth_cov_q4(sd) as u32;
                    if fcov > 0 {
                        let fa = ((44u32 * fcov + 127) / 255) as u8;
                        fb[idx] = blend_pixel(fb[idx], color, fa);
                    }
                    let scov = sdf_smooth_cov_q4(sd.abs() - 9) as u32;
                    if scov > 0 {
                        let sa = ((242u32 * scov + 127) / 255) as u8;
                        fb[idx] = blend_pixel(fb[idx], color, sa);
                    }
                }
            }
            let chk: [(i64, i64); 3] = [
                (ox + 50, oy + 76),
                (ox + 72, oy + 98),
                (ox + 112, oy + 54),
            ];
            draw_v90_polyline_sdf_slice(fb, stride, eff_h, &chk, 9, color, 255);
        }
        ArmTelemetrySymbol::Power => {
            // SF Symbol `power`: wide ~80-deg visual top opening cleanly framing vertical power stem
            draw_v90_arc_sdf_slice(fb, stride, eff_h, ox + 80, oy + 86, 62, -42, 222, 8, color, 248);
            draw_v90_capsule_sdf_slice(fb, stride, eff_h, ox + 80, oy + 14, ox + 80, oy + 72, 8, color, 255);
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

    // Left: 16x16 supersampled 8-bit AA Apple logo (optically centered at y=5) + bold WMOS ARM64
    draw_apple_glyph_slice(fb, FB_W, FB_H, 10, 5, pal.fg_primary);
    draw_text_aa_shadow(fb, FB_W, FB_H, 30, 8, 96, "WMOS ARM64", pal.fg_primary, true, txt_sh);
    draw_text_aa_shadow(fb, FB_W, FB_H, 126, 8, 40, "File", pal.fg_secondary, false, txt_sh);
    draw_text_aa_shadow(fb, FB_W, FB_H, 172, 8, 40, "View", pal.fg_secondary, false, txt_sh);
    draw_text_aa_shadow(fb, FB_W, FB_H, 218, 8, 56, "Window", pal.fg_secondary, false, txt_sh);

    // Right: cleanly spaced translucent status items with refined SF-style icons and breathing room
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

    // Padded SF-style Apple battery glyph (`21x10`, clean inner gap + rounded nub) + percentage
    let pwr = crate::soc::power_telemetry();
    let mut batt_s = FixedBuf::<8>::new();
    let _ = write!(batt_s, "{}%", pwr.battery_pct);
    let batt_txt = batt_s.as_str();
    let batt_item_w = 21 + 4 + text_width(batt_txt);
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
    draw_arm64_battery_glyph_slice(fb, FB_W, FB_H, batt_x, 7, pwr.battery_pct, pal.is_light);
    draw_text_aa_shadow(
        fb,
        FB_W,
        FB_H,
        batt_x + 25,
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

    // CPU silicon status item (clean SF-style chip glyph + full CPU name)
    let cpu_txt = cpu_full_name(info.midr);
    let cpu_item_w = 15 + text_width(cpu_txt);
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
    draw_arm64_cpu_glyph_slice(fb, FB_W, FB_H, cpu_x, 6, pal.accent_cyan);
    draw_text_aa_shadow(fb, FB_W, FB_H, cpu_x + 15, 8, cpu_item_w, cpu_txt, pal.fg_primary, false, txt_sh);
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

    // Refined frosted translucent Apple pill (`640x480 · v92.0.0`, replacing loud electric-blue pill)
    let mut res_pill = FixedBuf::<28>::new();
    let _ = write!(res_pill, "{}x{} \u{00B7} v92.0.0", info.gpu_res.0, info.gpu_res.1);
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

    // 4 Clean Telemetry Pill Badges with crisp SF Symbols across exact INNER_X..INNER_X+INNER_W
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
    const SYM_SLOT_W: usize = 15; // 10px SF Symbol + 5px gap
    let pill_a: u8 = if pal.is_light { 128 } else { 132 };
    let pills: [(&str, u32, u32, u32, ArmTelemetrySymbol); 4] = if pal.is_light {
        [
            ("VirtIO-GPU 2D", 0xE0F2FE, 0x0369A1, 0x0284C7, ArmTelemetrySymbol::Display),
            (
                mmu_badge.as_str(),
                if info.mmu_enabled { 0xCCFBF1 } else { 0xEDE9FE },
                if info.mmu_enabled { 0x0F766E } else { 0x6D28D9 },
                if info.mmu_enabled { 0x0D9488 } else { 0x7C3AED },
                ArmTelemetrySymbol::MemoryShield,
            ),
            (
                sha_badge,
                if info.sha256_ok { 0xD1FAE5 } else { 0xFFE4E6 },
                if info.sha256_ok { 0x047857 } else { 0xBE123C },
                if info.sha256_ok { 0x059669 } else { 0xE11D48 },
                ArmTelemetrySymbol::ShieldCheck,
            ),
            ("PSCI Power", 0xFEF3C7, 0xB45309, 0xD97706, ArmTelemetrySymbol::Power),
        ]
    } else {
        [
            ("VirtIO-GPU 2D", 0x0C3C5E, 0xBAE6FD, 0x38BDF8, ArmTelemetrySymbol::Display),
            (
                mmu_badge.as_str(),
                if info.mmu_enabled { 0x114E4A } else { 0x2E1D5B },
                if info.mmu_enabled { 0x99F6E4 } else { 0xDDD6FE },
                if info.mmu_enabled { 0x2DD4BF } else { 0xA78BFA },
                ArmTelemetrySymbol::MemoryShield,
            ),
            (
                sha_badge,
                if info.sha256_ok { 0x0B3D2E } else { 0x4C1124 },
                if info.sha256_ok { 0xA7F3D0 } else { 0xFECDD3 },
                if info.sha256_ok { 0x34D399 } else { 0xFB7185 },
                ArmTelemetrySymbol::ShieldCheck,
            ),
            ("PSCI Power", 0x452A0B, 0xFDE68A, 0xFBBF24, ArmTelemetrySymbol::Power),
        ]
    };

    let total_content_w: usize = pills.iter().map(|&(t, _, _, _, _)| SYM_SLOT_W + text_width(t)).sum();
    let total_gaps = PILL_GAP * (pills.len() - 1);
    let pad_pool = INNER_W.saturating_sub(total_content_w + total_gaps);
    let pad_each = pad_pool / pills.len();
    let pad_rem = pad_pool % pills.len();
    let mut pill_x = INNER_X;
    for (idx, &(label, bg, fg, accent, sym)) in pills.iter().enumerate() {
        let extra = if idx < pad_rem { 1 } else { 0 };
        let pw = SYM_SLOT_W + text_width(label) + pad_each + extra;
        let rad = PILL_H / 2;
        fill_rounded_rect(fb, pill_x, PILL_Y, pw, PILL_H, rad, bg, pill_a);
        stroke_rounded_rect(fb, pill_x, PILL_Y, pw, PILL_H, rad, fg, 42);
        let content_w = SYM_SLOT_W + text_width(label);
        let left_pad = pw.saturating_sub(content_w) / 2;
        let sym_x = pill_x + left_pad;
        let sym_y = PILL_Y + PILL_H.saturating_sub(10) / 2;
        draw_telemetry_symbol_slice(fb, FB_W, FB_H, sym_x, sym_y, sym, accent);
        let ty = PILL_Y + PILL_H.saturating_sub(8) / 2;
        draw_text_aa(
            fb,
            FB_W,
            FB_H,
            sym_x + SYM_SLOT_W,
            ty,
            pw.saturating_sub(left_pad + SYM_SLOT_W - 2),
            label,
            fg,
            false,
        );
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
    // Apple HIG Dock: 6 core apps left of divider + frosted glass divider + Sequoia Trash right
    // 16 + (6*36 + 5*10 = 266) + 10 + 1 + 10 + 36 + 17 = 356px centered cleanly at 640px
    const DW: usize = 356;
    const DH: usize = 56;
    const DX: usize = (FB_W - DW) / 2; // 142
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

    // Main Apple HIG group (left of divider): Finder, Safari, Photos, Terminal, Monitor, Settings
    let ix0 = DX + 16;
    let iy = DY + 7; // 421..457 -> 13px bottom margin inside Dock
    let step = DOCK_ICON_SZ + 10; // 46

    draw_arm64_icon_finder(fb, FB_W, FB_H, ix0, iy, DOCK_ICON_SZ);
    draw_arm64_icon_safari(fb, FB_W, FB_H, ix0 + step, iy, DOCK_ICON_SZ);
    draw_arm64_icon_photos(fb, FB_W, FB_H, ix0 + step * 2, iy, DOCK_ICON_SZ);
    draw_arm64_icon_terminal(fb, FB_W, FB_H, ix0 + step * 3, iy, DOCK_ICON_SZ);
    draw_arm64_icon_monitor(fb, FB_W, FB_H, ix0 + step * 4, iy, DOCK_ICON_SZ);
    draw_arm64_icon_settings(fb, FB_W, FB_H, ix0 + step * 5, iy, DOCK_ICON_SZ);

    // Crisp translucent vertical glass divider (bright inner highlight + subtle shadow line)
    let div_x = ix0 + step * 5 + DOCK_ICON_SZ + 10;
    blend_rect(fb, div_x, iy + 4, 1, DOCK_ICON_SZ - 8, pal.divider_col, 72);
    blend_rect(fb, div_x + 1, iy + 4, 1, DOCK_ICON_SZ - 8, 0x020612, 42);

    // Far right of divider: macOS Sequoia Frosted-Mesh Tapered Glass Trash Basket
    let trash_x = div_x + 11;
    draw_arm64_icon_trash(fb, FB_W, FB_H, trash_x, iy, DOCK_ICON_SZ);

    // Soft anti-aliased frosted-white circular running indicator dots under Finder & Terminal
    let dot_cy_q4 = ((DY + DH - 6) as i64) * 16 + 8;
    for slot_idx in [0usize, 3usize] {
        let icon_x = ix0 + step * slot_idx;
        let dot_cx_q4 = ((icon_x + DOCK_ICON_SZ / 2) as i64) * 16;
        crate::icons::fill_circle_shaded_slice(
            fb,
            FB_W,
            FB_H,
            dot_cx_q4,
            dot_cy_q4,
            44,
            pal.dot_col,
            pal.dot_col,
            pal.dot_col,
            52,
        );
        crate::icons::fill_circle_shaded_slice(
            fb,
            FB_W,
            FB_H,
            dot_cx_q4,
            dot_cy_q4,
            30,
            pal.dot_col,
            pal.dot_col,
            pal.fg_secondary,
            238,
        );
    }
}

/// Renders the complete Apple Liquid Glass ARM64 graphical desktop into `fb` (`640x480` `B8G8R8X8`).
pub fn render_desktop(fb: &mut [u32; 640 * 480], info: &DesktopTelemetry) {
    draw_wallpaper(fb);
    draw_status_bar(fb, info);
    draw_hero_window(fb, info);
    draw_dock(fb);
}

// ============================================================================
// WMOS v92.0.0 Q12 Parabolic Dock Magnification & Dynamic Resolution Desktop
// ============================================================================

/// Fixed-point Q12 unit scale (`1.0x` = `4096`).
pub const DOCK_MAG_Q12_ONE: u32 = 4096;

/// Pure-integer Q12 parabolic Dock magnification factor.
///
/// - When `hover_idx` is `None` (idle), strictly returns `DOCK_MAG_Q12_ONE` (`4096`, `1.0x`).
/// - Within radius `3` icons of `hover_idx`, applies smooth quadratic falloff
///   `1 + (max_scale - 1) * ((r - d) / r)^2`.
pub const fn dock_magnify_q12(
    item_idx: usize,
    hover_idx: Option<usize>,
    max_scale_q12: u32,
) -> u32 {
    let h = match hover_idx {
        Some(idx) => idx,
        None => return DOCK_MAG_Q12_ONE,
    };
    let clamped_max = if max_scale_q12 < DOCK_MAG_Q12_ONE {
        DOCK_MAG_Q12_ONE
    } else if max_scale_q12 > DOCK_MAG_Q12_ONE * 2 {
        DOCK_MAG_Q12_ONE * 2
    } else {
        max_scale_q12
    };
    let dist = if item_idx >= h {
        item_idx - h
    } else {
        h - item_idx
    };
    const RADIUS: usize = 3;
    if dist >= RADIUS {
        return DOCK_MAG_Q12_ONE;
    }
    let t = (RADIUS - dist) as u64;
    let bonus = (clamped_max - DOCK_MAG_Q12_ONE) as u64;
    let delta = (bonus * t * t) / ((RADIUS * RADIUS) as u64);
    DOCK_MAG_Q12_ONE + delta as u32
}

/// Scales a logical Dock icon dimension by a Q12 magnification factor with integer rounding.
#[inline]
pub const fn dock_item_scaled_px(base_px: usize, scale_q12: u32) -> usize {
    (((base_px as u64)
        .saturating_mul(scale_q12 as u64)
        .saturating_add((DOCK_MAG_Q12_ONE / 2) as u64))
        / (DOCK_MAG_Q12_ONE as u64)) as usize
}

/// Renders an adaptive Liquid Glass ARM64 desktop into an arbitrary `w x h` framebuffer slice
/// (supporting both `640x480` standard and `1280x800` HD VirtIO-GPU scanout modes).
pub fn render_desktop_dynamic(
    fb: &mut [u32],
    w: usize,
    h: usize,
    info: &DesktopTelemetry,
) {
    render_desktop_dynamic_with_hover(fb, w, h, info, None);
}

/// Same as `render_desktop_dynamic`, with optional Q12 parabolic Dock magnification hover index.
pub fn render_desktop_dynamic_with_hover(
    fb: &mut [u32],
    w: usize,
    h: usize,
    info: &DesktopTelemetry,
    dock_hover_idx: Option<usize>,
) {
    if w == 0 || h == 0 || fb.len() < w.saturating_mul(h) {
        return;
    }
    let pal = active_glass_palette();

    if !blit_studio_wallpaper(fb, w, h) {
        for py in 0..h {
            let row_col = lerp_color(0x0B152B, 0x1A2E52, py, h.max(1));
            let row = py * w;
            for px in 0..w {
                fb[row + px] = row_col;
            }
        }
    }

    // Menu bar
    let bar_h = 24usize.min(h);
    draw_glass_panel_slice(
        fb,
        w,
        h,
        0,
        0,
        w,
        bar_h,
        0,
        pal.menu_tint,
        pal.menu_alpha,
        false,
        pal.border_alpha,
    );
    if bar_h >= 16 {
        draw_text_aa(fb, w, h, 14, 8, w.saturating_sub(28), "WMOS ARM64", pal.fg_primary, true);
        let mut res_buf = FixedBuf::<32>::new();
        let _ = write!(&mut res_buf, "{}x{}", info.gpu_res.0, info.gpu_res.1);
        let rw = text_width(res_buf.as_str());
        if w > rw + 20 {
            draw_text_aa(
                fb,
                w,
                h,
                w - rw - 12,
                8,
                rw + 8,
                res_buf.as_str(),
                pal.fg_secondary,
                false,
            );
        }
    }

    // Centered adaptive Liquid Glass hero card
    if w >= 200 && h >= 160 {
        let cw = (w * 70 / 100).clamp(180, 760).min(w.saturating_sub(24));
        let ch = (h * 58 / 100).clamp(120, 420).min(h.saturating_sub(bar_h + 76));
        let cx = (w - cw) / 2;
        let cy = bar_h + ((h.saturating_sub(bar_h + 72)).saturating_sub(ch)) / 2;
        draw_outer_shadow_slice(fb, w, h, cx, cy, cw, ch, 16, true, 12, 8, 96);
        draw_glass_panel_slice(
            fb,
            w,
            h,
            cx,
            cy,
            cw,
            ch,
            16,
            pal.window_tint,
            pal.window_alpha,
            true,
            pal.border_alpha,
        );
        draw_text_aa_shadow(
            fb,
            w,
            h,
            cx + 20,
            cy + 18,
            cw.saturating_sub(40),
            "WMOS Sequoia HD Desktop",
            pal.fg_primary,
            true,
            132,
        );
        let mut meta = FixedBuf::<64>::new();
        let _ = write!(
            &mut meta,
            "CPU {}  EL{}  {}x{}  Heap {}/{} KiB",
            cpu_short_name(info.midr),
            info.el,
            w,
            h,
            info.heap_used_kib,
            info.heap_total_kib
        );
        draw_text_aa(
            fb,
            w,
            h,
            cx + 20,
            cy + 40,
            cw.saturating_sub(40),
            meta.as_str(),
            pal.fg_secondary,
            false,
        );
    }

    // Floating Dock with Q12 parabolic magnification
    if w >= 280 && h >= 100 {
        let base_sz = if w >= 960 { 44usize } else { 32usize };
        let gap = if w >= 960 { 12usize } else { 8usize };
        const ITEM_COUNT: usize = 7;
        let max_q12 = DOCK_MAG_Q12_ONE + (DOCK_MAG_Q12_ONE * 3) / 8; // 1.375x max hover
        let mut total_w = 24usize;
        let mut sizes = [0usize; ITEM_COUNT];
        for (i, slot) in sizes.iter_mut().enumerate() {
            let scale = dock_magnify_q12(i, dock_hover_idx, max_q12);
            *slot = dock_item_scaled_px(base_sz, scale);
            total_w += *slot;
            if i + 1 < ITEM_COUNT {
                total_w += gap;
            }
        }
        let dock_w = total_w.min(w.saturating_sub(16));
        let dock_h = base_sz + 16;
        let dock_x = (w - dock_w) / 2;
        let dock_y = h.saturating_sub(dock_h + 10);
        draw_outer_shadow_slice(fb, w, h, dock_x, dock_y, dock_w, dock_h, 16, true, 10, 6, 84);
        draw_glass_panel_slice(
            fb,
            w,
            h,
            dock_x,
            dock_y,
            dock_w,
            dock_h,
            16,
            pal.dock_tint,
            pal.dock_alpha,
            true,
            pal.border_alpha,
        );
        let mut cur_x = dock_x + 12;
        let icon_drawers: [fn(&mut [u32], usize, usize, usize, usize, usize); ITEM_COUNT] = [
            draw_arm64_icon_finder,
            draw_arm64_icon_safari,
            draw_arm64_icon_photos,
            draw_arm64_icon_terminal,
            draw_arm64_icon_monitor,
            draw_arm64_icon_settings,
            draw_arm64_icon_trash,
        ];
        for (i, &drawer) in icon_drawers.iter().enumerate() {
            let sz = sizes[i];
            if cur_x + sz > dock_x + dock_w {
                break;
            }
            let iy = (dock_y + dock_h).saturating_sub(sz + 8);
            drawer(fb, w, h, cur_x, iy, sz);
            cur_x += sz + gap;
        }
    }
}

// ============================================================================
// Deterministic Self-Test (`arm64_icons_v90_selftest`)
// ============================================================================

const V90_TEST_DIM: usize = 64;
static V90_ICON_TEST_FB: WallCacheCell<[u32; V90_TEST_DIM * V90_TEST_DIM]> =
    WallCacheCell::new([0u32; V90_TEST_DIM * V90_TEST_DIM]);

fn v90_region_stats(
    fb: &[u32],
    stride: usize,
    x: usize,
    y: usize,
    w: usize,
    h: usize,
    bg: u32,
) -> (u64, usize, usize, u32) {
    let bg_rgb = bg & 0x00FF_FFFF;
    let bg_l = v90_pixel_luma(bg_rgb);
    let mut hash: u64 = 0xCBF2_9CE4_8422_2325;
    let mut changed = 0usize;
    let mut min_l = 255u32;
    let mut max_l = 0u32;
    let mut buckets = [0u64; 4];

    for py in y..(y + h) {
        let row = py * stride;
        for px in x..(x + w) {
            let c = fb[row + px] & 0x00FF_FFFF;
            hash ^= c as u64;
            hash = hash.wrapping_mul(0x0000_0100_0000_01B3);
            if c != bg_rgb {
                changed += 1;
            }
            let l = v90_pixel_luma(c);
            if l < min_l {
                min_l = l;
            }
            if l > max_l {
                max_l = l;
            }
            buckets[(l as usize) >> 6] |= 1u64 << ((l as usize) & 63);
        }
    }
    let distinct = (buckets[0].count_ones()
        + buckets[1].count_ones()
        + buckets[2].count_ones()
        + buckets[3].count_ones()) as usize;
    let _ = bg_l;
    (hash, changed, distinct, max_l.saturating_sub(min_l))
}

fn v90_has_intermediate_aa(
    fb: &[u32],
    stride: usize,
    x: usize,
    y: usize,
    w: usize,
    h: usize,
    bg: u32,
    fg: u32,
) -> bool {
    let bg_l = v90_pixel_luma(bg);
    let fg_l = v90_pixel_luma(fg);
    let (lo, hi) = if bg_l < fg_l { (bg_l, fg_l) } else { (fg_l, bg_l) };
    if hi <= lo + 12 {
        return false;
    }
    let mut mid_count = 0usize;
    for py in y..(y + h) {
        let row = py * stride;
        for px in x..(x + w) {
            let l = v90_pixel_luma(fb[row + px]);
            if l > lo + 4 && l + 4 < hi {
                mid_count += 1;
            }
        }
    }
    mid_count >= 4
}

/// Deterministic zero-alloc self-test verifying the v90 ARM64 Apple-parity icon engine:
/// - True G2 continuous superellipse squircle AA (`0 < cov < 255` intermediate coverage)
/// - All 7 HIG Dock icons (`Finder`, `Safari`, `Photos`, `Terminal`, `Monitor`, `Settings`, `Trash`)
/// - Soft downward ambient contact shadows
/// - Supersampled 8-bit Apple menu bar glyph, clean CPU chip, padded Battery (verified inner gap)
/// - Smooth SDF Traffic Lights & all 4 Telemetry SF Symbols (`Display`, `MemoryShield`, `ShieldCheck`, `Power`)
/// - Panic-free degenerate & truncated slice bounds safety
#[allow(dead_code)]
pub fn arm64_icons_v90_selftest() -> bool {
    // 1. Verify G2 continuous superellipse squircle AA contour properties
    if g2_squircle_coverage(0, 0, 36) != 0 || g2_squircle_coverage(18, 18, 36) != 255 {
        return false;
    }
    let mut g2_aa_levels = [0u64; 4];
    let mut g2_aa_pixels = 0usize;
    for ly in 0..36usize {
        for lx in 0..36usize {
            let cov = g2_squircle_coverage(lx, ly, 36);
            if cov > 0 && cov < 255 {
                g2_aa_pixels += 1;
                g2_aa_levels[(cov as usize) >> 6] |= 1u64 << ((cov as usize) & 63);
            }
        }
    }
    let g2_distinct_aa = g2_aa_levels.iter().map(|b| b.count_ones()).sum::<u32>();
    if g2_aa_pixels < 32 || g2_distinct_aa < 6 {
        return false;
    }

    // SAFETY: Single-threaded bare-metal EL1 selftest buffer in static `.bss`.
    let fb = unsafe { &mut *V90_ICON_TEST_FB.as_ptr() };

    // 2. Verify all 7 ARM64 Dock icons (36x36 + compact 18x18), AA shades, contact shadow, uniqueness
    const BG: u32 = 0x141B2D;
    type IconFn = fn(&mut [u32], usize, usize, usize, usize, usize);
    let dock_icons: [IconFn; 7] = [
        draw_arm64_icon_finder,
        draw_arm64_icon_safari,
        draw_arm64_icon_photos,
        draw_arm64_icon_terminal,
        draw_arm64_icon_monitor,
        draw_arm64_icon_settings,
        draw_arm64_icon_trash,
    ];
    let mut icon_hashes = [0u64; 7];
    for (idx, &draw_fn) in dock_icons.iter().enumerate() {
        fb.fill(BG);
        let ox = 14usize;
        let oy = 12usize;
        draw_fn(fb, V90_TEST_DIM, V90_TEST_DIM, ox, oy, 36);
        let (h, changed, distinct, span) = v90_region_stats(fb, V90_TEST_DIM, ox, oy, 36, 36, BG);
        if changed < 500 || distinct < 12 || span < 60 {
            return false;
        }
        // Verify ambient downward contact shadow darkened pixels below icon bottom edge
        let bg_l = v90_pixel_luma(BG);
        let mut shadow_px = 0usize;
        for sy in (oy + 36)..(oy + 40) {
            for sx in (ox + 6)..(ox + 30) {
                if v90_pixel_luma(fb[sy * V90_TEST_DIM + sx]) < bg_l {
                    shadow_px += 1;
                }
            }
        }
        if shadow_px < 10 {
            return false;
        }
        icon_hashes[idx] = h;

        // Compact 18x18 check
        fb.fill(BG);
        draw_fn(fb, V90_TEST_DIM, V90_TEST_DIM, 20, 20, 18);
        let (_, ch18, d18, sp18) = v90_region_stats(fb, V90_TEST_DIM, 20, 20, 18, 18, BG);
        if ch18 < 100 || d18 < 6 || sp18 < 45 {
            return false;
        }
    }
    for i in 0..icon_hashes.len() {
        for j in (i + 1)..icon_hashes.len() {
            if icon_hashes[i] == icon_hashes[j] {
                return false;
            }
        }
    }

    // 3. Verify supersampled 8-bit Apple glyph smooth AA coverage
    const MENU_BG: u32 = 0x080F1E;
    fb.fill(MENU_BG);
    draw_apple_glyph_slice(fb, V90_TEST_DIM, V90_TEST_DIM, 16, 16, 0xF8FAFC);
    let (_, apple_ch, apple_dist, apple_span) =
        v90_region_stats(fb, V90_TEST_DIM, 15, 15, 16, 16, MENU_BG);
    if apple_ch < 40 || apple_dist < 8 || apple_span < 180 {
        return false;
    }
    if !v90_has_intermediate_aa(fb, V90_TEST_DIM, 15, 15, 16, 16, MENU_BG, 0xF8FAFC) {
        return false;
    }

    // 4. Verify refined CPU chip glyph & padded Battery glyph (confirming clean inner gap!)
    fb.fill(MENU_BG);
    draw_arm64_cpu_glyph_slice(fb, V90_TEST_DIM, V90_TEST_DIM, 16, 16, 0x38BDF8);
    let (_, cpu_ch, cpu_dist, _) = v90_region_stats(fb, V90_TEST_DIM, 14, 14, 16, 16, MENU_BG);
    if cpu_ch < 28 || cpu_dist < 6 {
        return false;
    }
    if !v90_has_intermediate_aa(fb, V90_TEST_DIM, 14, 14, 16, 16, MENU_BG, 0x38BDF8) {
        return false;
    }

    fb.fill(MENU_BG);
    draw_arm64_battery_glyph_slice(fb, V90_TEST_DIM, V90_TEST_DIM, 16, 16, 100, false);
    let (_, bat_ch, bat_dist, _) = v90_region_stats(fb, V90_TEST_DIM, 15, 15, 24, 12, MENU_BG);
    if bat_ch < 48 || bat_dist < 8 {
        return false;
    }
    // Verify clean inner gap between white outer border (x=16) and green charge fill (x>=19):
    // pixel `(17, 21)` must stay dark backdrop (not green charge fill) while `(22, 21)` is emerald green.
    let gap_px = fb[21 * V90_TEST_DIM + 17];
    let fill_px = fb[21 * V90_TEST_DIM + 22];
    let gap_g = (gap_px >> 8) & 0xFF;
    let fill_g = (fill_px >> 8) & 0xFF;
    if gap_g > 90 || fill_g < 160 {
        return false;
    }
    // Verify positive terminal nub painted cleanly to the right of the shell (`x = 35..37`)
    let nub_px = fb[21 * V90_TEST_DIM + 35];
    if (nub_px & 0x00FF_FFFF) == MENU_BG {
        return false;
    }

    // 5. Verify smooth SDF Traffic Lights
    fb.fill(MENU_BG);
    draw_traffic_lights_slice(fb, V90_TEST_DIM, V90_TEST_DIM, 14, 24, 16, 5);
    let (_, tl_ch, tl_dist, tl_span) = v90_region_stats(fb, V90_TEST_DIM, 8, 18, 46, 14, MENU_BG);
    if tl_ch < 120 || tl_dist < 10 || tl_span < 120 {
        return false;
    }

    // 6. Verify all 4 Telemetry SF Symbols render smooth AA & pairwise distinct silhouettes
    const PILL_BG: u32 = 0x0C3C5E;
    let syms = [
        (ArmTelemetrySymbol::Display, 0x38BDF8u32),
        (ArmTelemetrySymbol::MemoryShield, 0x2DD4BFu32),
        (ArmTelemetrySymbol::ShieldCheck, 0x34D399u32),
        (ArmTelemetrySymbol::Power, 0xFBBF24u32),
    ];
    let mut sym_hashes = [0u64; 4];
    for (idx, &(sym, col)) in syms.iter().enumerate() {
        fb.fill(PILL_BG);
        draw_telemetry_symbol_slice(fb, V90_TEST_DIM, V90_TEST_DIM, 20, 20, sym, col);
        let (h, ch, dist, _) = v90_region_stats(fb, V90_TEST_DIM, 18, 18, 14, 14, PILL_BG);
        if ch < 20 || dist < 5 {
            return false;
        }
        if !v90_has_intermediate_aa(fb, V90_TEST_DIM, 18, 18, 14, 14, PILL_BG, col) {
            return false;
        }
        sym_hashes[idx] = h;
    }
    for i in 0..sym_hashes.len() {
        for j in (i + 1)..sym_hashes.len() {
            if sym_hashes[i] == sym_hashes[j] {
                return false;
            }
        }
    }

    // 7. Degenerate & truncated slice boundary safety (must never panic)
    for &draw_fn in &dock_icons {
        draw_fn(&mut [], 0, 0, 0, 0, 36);
        draw_fn(&mut [], 640, 480, 10, 10, 36);
        draw_fn(&mut fb[..64], 640, 480, 0, 0, 36);
        draw_fn(fb, V90_TEST_DIM, V90_TEST_DIM, 10, 10, 0);
        draw_fn(fb, V90_TEST_DIM, V90_TEST_DIM, 56, 56, 36);
    }
    draw_apple_glyph_slice(&mut [], 640, 480, 0, 0, 0xFFFFFF);
    draw_apple_glyph_slice(&mut fb[..64], 640, 480, 0, 0, 0xFFFFFF);
    draw_arm64_cpu_glyph_slice(&mut [], 640, 480, 0, 0, 0x38BDF8);
    draw_arm64_battery_glyph_slice(&mut [], 640, 480, 0, 0, 80, false);
    draw_traffic_lights_slice(&mut [], 640, 480, 0, 0, 16, 5);
    for &(sym, col) in &syms {
        draw_telemetry_symbol_slice(&mut [], 640, 480, 0, 0, sym, col);
        draw_telemetry_symbol_slice(&mut fb[..64], 640, 480, 0, 0, sym, col);
    }

    true
}
