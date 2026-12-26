//! VESA E-EDID 1.3/1.4 128-Byte Monitor Parser & HiDPI Scale Detector (`drivers/edid.rs`).
//!
//! Parses authentic 128-byte VESA EDID base blocks using 100% integer math (`#![no_std]`):
//! - Validates the 8-byte VESA header (`00 FF FF FF FF FF FF 00`), EDID 1.x version, and mod-256 checksum
//! - Decodes the 3-letter PNP Manufacturer ID (`bytes[8..10]`), product code, manufacture week/year,
//!   and physical panel dimensions (`width_cm`, `height_cm`)
//! - Extracts Detailed Timing Descriptors (DTDs at offsets `54, 72, 90, 108`) with pixel clock (kHz),
//!   active/blanking geometry, sync timings, integer refresh rate (Hz), and Monitor Name (`0xFC`)
//! - Computes integer horizontal/vertical PPI (`dpi_x`, `dpi_y`) and recommended Retina HiDPI scale (`1` or `2`)

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

/// Length of a standard VESA E-EDID base block in bytes.
#[allow(dead_code)]
pub const EDID_BLOCK_LEN: usize = 128;

/// Standard 8-byte VESA EDID header magic (`00 FF FF FF FF FF FF 00`).
#[allow(dead_code)]
pub const EDID_HEADER: [u8; 8] = [0x00, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0x00];

/// Minimum PPI threshold for Apple-style 2x Retina HiDPI scaling.
#[allow(dead_code)]
pub const HIDPI_PPI_THRESHOLD: u32 = 160;

const DTD_OFFSETS: [usize; 4] = [54, 72, 90, 108];
const DESC_TAG_MONITOR_NAME: u8 = 0xFC;
const DESC_TAG_DUMMY: u8 = 0x10;

/// Parsed VESA Detailed Timing Descriptor (DTD) mode.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EdidTiming {
    pub pixel_clock_khz: u32,
    pub h_active: u16,
    pub h_blank: u16,
    pub v_active: u16,
    pub v_blank: u16,
    pub h_sync_offset: u16,
    pub h_sync_pulse: u16,
    pub v_sync_offset: u8,
    pub v_sync_pulse: u8,
    pub h_image_mm: u16,
    pub v_image_mm: u16,
    pub refresh_hz: u16,
    pub interlaced: bool,
}

/// Decoded VESA E-EDID 1.3/1.4 monitor identity, timings, and HiDPI recommendation.
#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EdidInfo {
    pub manufacturer_id: [u8; 3],
    pub product_code: u16,
    pub serial_number: u32,
    pub manufacture_week: u8,
    pub manufacture_year: u16,
    pub edid_version: u8,
    pub edid_revision: u8,
    pub digital_input: bool,
    pub width_cm: u8,
    pub height_cm: u8,
    pub extension_blocks: u8,
    pub monitor_name: [u8; 13],
    pub monitor_name_len: u8,
    pub timings: Vec<EdidTiming>,
    pub preferred: Option<EdidTiming>,
    pub dpi_x: u32,
    pub dpi_y: u32,
    pub hidpi_scale: u8,
}

impl EdidInfo {
    /// Returns the 3-letter uppercase PNP manufacturer code (for example `"APP"` or `"DEL"`).
    #[allow(dead_code)]
    pub fn manufacturer_str(&self) -> &str {
        core::str::from_utf8(&self.manufacturer_id).unwrap_or("???")
    }

    /// Returns the trimmed ASCII monitor product name from descriptor tag `0xFC`.
    #[allow(dead_code)]
    pub fn monitor_name_str(&self) -> &str {
        let len = (self.monitor_name_len as usize).min(self.monitor_name.len());
        core::str::from_utf8(&self.monitor_name[..len]).unwrap_or("")
    }
}

/// Validates that the modulo-256 sum of all 128 bytes equals zero.
#[allow(dead_code)]
pub fn validate_checksum(block: &[u8; 128]) -> bool {
    let mut sum = 0u8;
    for &byte in block.iter() {
        sum = sum.wrapping_add(byte);
    }
    sum == 0
}

fn decode_pnp_id(raw: u16) -> Option<[u8; 3]> {
    if (raw & 0x8000) != 0 {
        return None;
    }
    let c1 = ((raw >> 10) & 0x1F) as u8;
    let c2 = ((raw >> 5) & 0x1F) as u8;
    let c3 = (raw & 0x1F) as u8;
    if !(1..=26).contains(&c1) || !(1..=26).contains(&c2) || !(1..=26).contains(&c3) {
        return None;
    }
    Some([b'A' + (c1 - 1), b'A' + (c2 - 1), b'A' + (c3 - 1)])
}

fn encode_pnp_char(ch: u8) -> u16 {
    let upper = if ch.is_ascii_lowercase() {
        ch - b'a' + b'A'
    } else {
        ch
    };
    let clamped = if upper.is_ascii_uppercase() {
        upper
    } else {
        b'X'
    };
    (clamped - b'A' + 1) as u16
}

fn encode_pnp_id(mfg: [u8; 3]) -> u16 {
    (encode_pnp_char(mfg[0]) << 10) | (encode_pnp_char(mfg[1]) << 5) | encode_pnp_char(mfg[2])
}

fn parse_dtd(d: &[u8]) -> Option<EdidTiming> {
    if d.len() < 18 {
        return None;
    }
    let pclk_10khz = u16::from_le_bytes([d[0], d[1]]);
    if pclk_10khz == 0 {
        return None;
    }

    let pixel_clock_khz = (pclk_10khz as u32) * 10;
    let h_active = (d[2] as u16) | (((d[4] as u16) & 0xF0) << 4);
    let h_blank = (d[3] as u16) | (((d[4] as u16) & 0x0F) << 8);
    let v_active = (d[5] as u16) | (((d[7] as u16) & 0xF0) << 4);
    let v_blank = (d[6] as u16) | (((d[7] as u16) & 0x0F) << 8);

    if h_active == 0 || v_active == 0 {
        return None;
    }

    let h_sync_offset = (d[8] as u16) | ((((d[11] >> 6) & 0x03) as u16) << 8);
    let h_sync_pulse = (d[9] as u16) | ((((d[11] >> 4) & 0x03) as u16) << 8);
    let v_sync_offset = ((d[10] >> 4) & 0x0F) | (((d[11] >> 2) & 0x03) << 4);
    let v_sync_pulse = (d[10] & 0x0F) | ((d[11] & 0x03) << 4);

    let h_image_mm = (d[12] as u16) | (((d[14] as u16) & 0xF0) << 4);
    let v_image_mm = (d[13] as u16) | (((d[14] as u16) & 0x0F) << 8);
    let interlaced = (d[17] & 0x80) != 0;

    let h_total = (h_active as u64) + (h_blank as u64);
    let v_total = (v_active as u64) + (v_blank as u64);
    let total_pixels = h_total.saturating_mul(v_total);
    let pixel_clock_hz = (pixel_clock_khz as u64).saturating_mul(1_000);
    let refresh_hz = if total_pixels > 0 {
        let rounded = (pixel_clock_hz + (total_pixels / 2)) / total_pixels;
        rounded.min(u16::MAX as u64) as u16
    } else {
        0
    };

    Some(EdidTiming {
        pixel_clock_khz,
        h_active,
        h_blank,
        v_active,
        v_blank,
        h_sync_offset,
        h_sync_pulse,
        v_sync_offset,
        v_sync_pulse,
        h_image_mm,
        v_image_mm,
        refresh_hz,
        interlaced,
    })
}

fn parse_monitor_name(d: &[u8]) -> ([u8; 13], u8) {
    let mut out = [0u8; 13];
    let mut len = 0usize;
    for &b in &d[5..18] {
        if b == 0x0A || b == 0x00 {
            break;
        }
        if (0x20..=0x7E).contains(&b) {
            out[len] = b;
            len += 1;
        }
    }
    while len > 0 && out[len - 1] == b' ' {
        out[len - 1] = 0;
        len -= 1;
    }
    (out, len as u8)
}

fn compute_ppi(pixels: u16, size_mm: u16, size_cm: u8) -> u32 {
    if pixels == 0 {
        return 0;
    }
    let cm_as_mm = (size_cm as u16) * 10;
    let use_mm = size_mm >= 100 && (size_cm == 0 || size_mm.abs_diff(cm_as_mm) <= 20);
    if use_mm {
        let denom = (size_mm as u64) * 10;
        (((pixels as u64) * 254 + (denom / 2)) / denom) as u32
    } else if size_cm > 0 {
        let denom = (size_cm as u64) * 100;
        (((pixels as u64) * 254 + (denom / 2)) / denom) as u32
    } else {
        0
    }
}

/// Parses a 128-byte VESA E-EDID 1.3/1.4 base block into structured monitor metadata and timings.
#[allow(dead_code)]
pub fn parse_edid(block: &[u8; 128]) -> Option<EdidInfo> {
    if block[0..8] != EDID_HEADER {
        return None;
    }
    if !validate_checksum(block) {
        return None;
    }

    let edid_version = block[18];
    let edid_revision = block[19];
    if edid_version != 1 {
        return None;
    }

    let mfg_raw = u16::from_be_bytes([block[8], block[9]]);
    let manufacturer_id = decode_pnp_id(mfg_raw)?;
    let product_code = u16::from_le_bytes([block[10], block[11]]);
    let serial_number = u32::from_le_bytes([block[12], block[13], block[14], block[15]]);
    let manufacture_week = block[16];
    let manufacture_year = 1990u16 + (block[17] as u16);

    let digital_input = (block[20] & 0x80) != 0;
    let width_cm = block[21];
    let height_cm = block[22];
    let extension_blocks = block[126];

    let mut timings = Vec::new();
    let mut monitor_name = [0u8; 13];
    let mut monitor_name_len = 0u8;

    for &off in &DTD_OFFSETS {
        let desc = &block[off..off + 18];
        if desc[0] != 0 || desc[1] != 0 {
            if let Some(timing) = parse_dtd(desc) {
                timings.push(timing);
            }
        } else if desc[2] == 0 && desc[3] == DESC_TAG_MONITOR_NAME && monitor_name_len == 0 {
            let (parsed_name, parsed_len) = parse_monitor_name(desc);
            monitor_name = parsed_name;
            monitor_name_len = parsed_len;
        }
    }

    let preferred = timings.first().copied();
    let (dpi_x, dpi_y) = if let Some(pref) = preferred {
        (
            compute_ppi(pref.h_active, pref.h_image_mm, width_cm),
            compute_ppi(pref.v_active, pref.v_image_mm, height_cm),
        )
    } else {
        (0, 0)
    };

    let hidpi_scale = if dpi_x >= HIDPI_PPI_THRESHOLD || dpi_y >= HIDPI_PPI_THRESHOLD {
        2
    } else if dpi_x == 0 && dpi_y == 0 {
        match preferred {
            Some(pref) if pref.h_active >= 3840 && pref.v_active >= 2160 => 2,
            _ => 1,
        }
    } else {
        1
    };

    Some(EdidInfo {
        manufacturer_id,
        product_code,
        serial_number,
        manufacture_week,
        manufacture_year,
        edid_version,
        edid_revision,
        digital_input,
        width_cm,
        height_cm,
        extension_blocks,
        monitor_name,
        monitor_name_len,
        timings,
        preferred,
        dpi_x,
        dpi_y,
        hidpi_scale,
    })
}

/// Builds a valid 128-byte VESA E-EDID 1.4 block for a display panel with one preferred DTD and `0xFC` monitor name.
#[allow(dead_code)]
pub fn build_sample_edid(
    mfg: [u8; 3],
    name: &str,
    w: u16,
    h: u16,
    hz: u16,
    w_cm: u8,
    h_cm: u8,
) -> [u8; 128] {
    let mut block = [0u8; 128];

    block[0..8].copy_from_slice(&EDID_HEADER);

    let pnp = encode_pnp_id(mfg).to_be_bytes();
    block[8] = pnp[0];
    block[9] = pnp[1];

    block[10..12].copy_from_slice(&0x4D34u16.to_le_bytes());
    block[12..16].copy_from_slice(&0x0001_0001u32.to_le_bytes());
    block[16] = 12;
    block[17] = 36; // 1990 + 36 = 2026

    block[18] = 1; // EDID 1.4
    block[19] = 4;

    block[20] = 0xA5; // Digital 8-bpc DisplayPort
    block[21] = w_cm;
    block[22] = h_cm;
    block[23] = 120; // Gamma 2.20
    block[24] = 0x06; // sRGB + preferred timing is native

    // Standard sRGB chromaticity coordinates
    block[25..35].copy_from_slice(&[0xEE, 0x91, 0xA3, 0x54, 0x4C, 0x99, 0x26, 0x0F, 0x50, 0x54]);

    // Standard timing slots unused (`0x01, 0x01` per VESA EDID 1.4)
    for slot in 0..8 {
        let base = 38 + slot * 2;
        block[base] = 0x01;
        block[base + 1] = 0x01;
    }

    // Descriptor 1 (offset 54): Preferred Detailed Timing Descriptor (CVT-RB blanking)
    let h_active = w.clamp(1, 4095);
    let v_active = h.clamp(1, 4095);
    let h_blank: u16 = 160;
    let v_blank: u16 = if v_active == 1080 { 45 } else { 46 };
    let h_total = (h_active as u64) + (h_blank as u64);
    let v_total = (v_active as u64) + (v_blank as u64);
    let target_hz = hz.max(1) as u64;
    let pclk_10khz = ((h_total * v_total * target_hz + 5_000) / 10_000)
        .clamp(1, u16::MAX as u64) as u16;
    let h_mm = ((w_cm as u16) * 10).min(4095);
    let v_mm = ((h_cm as u16) * 10).min(4095);

    let d0 = &mut block[54..72];
    d0[0..2].copy_from_slice(&pclk_10khz.to_le_bytes());
    d0[2] = (h_active & 0xFF) as u8;
    d0[3] = (h_blank & 0xFF) as u8;
    d0[4] = ((((h_active >> 8) & 0x0F) << 4) | ((h_blank >> 8) & 0x0F)) as u8;
    d0[5] = (v_active & 0xFF) as u8;
    d0[6] = (v_blank & 0xFF) as u8;
    d0[7] = ((((v_active >> 8) & 0x0F) << 4) | ((v_blank >> 8) & 0x0F)) as u8;
    d0[8] = 48; // H sync offset
    d0[9] = 32; // H sync pulse width
    d0[10] = (3 << 4) | 5; // V sync offset = 3, pulse = 5
    d0[11] = 0;
    d0[12] = (h_mm & 0xFF) as u8;
    d0[13] = (v_mm & 0xFF) as u8;
    d0[14] = ((((h_mm >> 8) & 0x0F) << 4) | ((v_mm >> 8) & 0x0F)) as u8;
    d0[15] = 0;
    d0[16] = 0;
    d0[17] = 0x1A; // Non-interlaced, digital separate sync (+H/-V)

    // Descriptor 2 (offset 72): Monitor Name (`0xFC`)
    let d1 = &mut block[72..90];
    d1[3] = DESC_TAG_MONITOR_NAME;
    let name_bytes = name.as_bytes();
    let copy_len = name_bytes.len().min(13);
    let mut written = 0usize;
    for &b in &name_bytes[..copy_len] {
        d1[5 + written] = if (0x20..=0x7E).contains(&b) { b } else { b' ' };
        written += 1;
    }
    if written < 13 {
        d1[5 + written] = 0x0A;
        written += 1;
        while written < 13 {
            d1[5 + written] = 0x20;
            written += 1;
        }
    }

    // Descriptors 3 & 4 (offsets 90, 108): Dummy descriptors (`0x10`)
    block[90 + 3] = DESC_TAG_DUMMY;
    block[108 + 3] = DESC_TAG_DUMMY;

    // Extension count = 0; compute mod-256 checksum byte
    block[126] = 0;
    let mut sum = 0u8;
    for &byte in &block[..127] {
        sum = sum.wrapping_add(byte);
    }
    block[127] = 0u8.wrapping_sub(sum);

    block
}

/// Physical display connector type reported by GPU / display controller.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DisplayConnectorKind {
    EdpInternal,
    Hdmi,
    DisplayPort,
    UsbCAltDp,
}

impl DisplayConnectorKind {
    /// Returns a compact human-readable connector label.
    #[allow(dead_code)]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::EdpInternal => "eDP",
            Self::Hdmi => "HDMI",
            Self::DisplayPort => "DP",
            Self::UsbCAltDp => "USB-C DP",
        }
    }
}

/// Logical and physical display output descriptor managed by the multi-display compositor.
#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DisplayOutput {
    pub id: u8,
    pub connector: DisplayConnectorKind,
    pub name: String,
    pub phys_w: u32,
    pub phys_h: u32,
    pub refresh_hz: u16,
    pub scale_x100: u16,
    pub origin_x: i32,
    pub origin_y: i32,
    pub primary: bool,
    pub connected: bool,
}

impl DisplayOutput {
    /// Returns the logical width in compositor points derived from `phys_w` and `scale_x100`.
    #[allow(dead_code)]
    pub fn logical_width(&self) -> u32 {
        let scale = self.scale_x100.max(50) as u64;
        (((self.phys_w as u64) * 100) + (scale / 2))
            .checked_div(scale)
            .unwrap_or(0)
            .min(u32::MAX as u64) as u32
    }

    /// Returns the logical height in compositor points derived from `phys_h` and `scale_x100`.
    #[allow(dead_code)]
    pub fn logical_height(&self) -> u32 {
        let scale = self.scale_x100.max(50) as u64;
        (((self.phys_h as u64) * 100) + (scale / 2))
            .checked_div(scale)
            .unwrap_or(0)
            .min(u32::MAX as u64) as u32
    }

    /// Returns `(logical_width, logical_height)` in compositor points.
    #[allow(dead_code)]
    pub fn logical_size(&self) -> (u32, u32) {
        (self.logical_width(), self.logical_height())
    }
}

/// Pure-integer VESA EDID mode selector and Retina HiDPI scale recommender.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, Default)]
pub struct EdidModeSelector;

impl EdidModeSelector {
    /// Selects the highest-priority valid timing from a parsed [`EdidInfo`].
    #[allow(dead_code)]
    pub fn select_preferred_timing(info: &EdidInfo) -> Option<EdidTiming> {
        if let Some(pref) = info.preferred {
            if !pref.interlaced && pref.h_active > 0 && pref.v_active > 0 {
                return Some(pref);
            }
        }
        info.timings
            .iter()
            .copied()
            .filter(|t| !t.interlaced && t.h_active > 0 && t.v_active > 0)
            .max_by_key(|t| (t.h_active as u64) * (t.v_active as u64))
            .or(info.preferred)
    }

    /// Recommends an optimal Retina HiDPI scale factor (`scale_x100`):
    /// - `100` (1x) for `<= 1080p` panels,
    /// - `150` (1.5x) for `1440p` / QHD panels at desktop density,
    /// - `200` (2x) for 4K UHD (`>= 3840x2160`) or Retina panels (`>= 2560px` wide with high PPI or `>= 2880px`).
    #[allow(dead_code)]
    pub fn recommend_scale_x100(info: &EdidInfo) -> u16 {
        let Some(pref) = Self::select_preferred_timing(info) else {
            return 100;
        };
        let w = pref.h_active as u32;
        let h = pref.v_active as u32;
        let max_dpi = info.dpi_x.max(info.dpi_y);

        if w <= 1920 && h <= 1080 {
            return 100;
        }
        if w >= 3840 || h >= 2160 || (w >= 2560 && (max_dpi >= HIDPI_PPI_THRESHOLD || w >= 2880)) {
            return 200;
        }
        if h >= 1200 || w > 1920 {
            return 150;
        }
        100
    }

    /// Parses a real 128-byte VESA EDID block and constructs a [`DisplayOutput`] with optimal
    /// timing and recommended Retina HiDPI scale (`100` / `150` / `200`).
    #[allow(dead_code)]
    pub fn select_display_output(
        id: u8,
        connector: DisplayConnectorKind,
        edid_block: &[u8; EDID_BLOCK_LEN],
        primary: bool,
    ) -> Option<DisplayOutput> {
        let info = parse_edid(edid_block)?;
        let timing = Self::select_preferred_timing(&info)?;
        let scale_x100 = Self::recommend_scale_x100(&info);
        let mon_name = info.monitor_name_str();
        let name = if mon_name.is_empty() {
            format!("{}-{}", connector.as_str(), info.manufacturer_str())
        } else {
            String::from(mon_name)
        };
        Some(DisplayOutput {
            id,
            connector,
            name,
            phys_w: timing.h_active as u32,
            phys_h: timing.v_active as u32,
            refresh_hz: timing.refresh_hz.max(1),
            scale_x100,
            origin_x: 0,
            origin_y: 0,
            primary,
            connected: true,
        })
    }
}

/// Self-tests EDID 1.4 construction, parsing, Retina/standard HiDPI detection, and corruption rejection.
#[allow(dead_code)]
pub fn edid_selftest() -> bool {
    // 1. 14-inch 2560x1600@60Hz Retina Apple panel (~30cm x 19cm -> ~217x214 PPI -> 2x HiDPI)
    let retina_block = build_sample_edid(*b"APP", "Color LCD", 2560, 1600, 60, 30, 19);
    let Some(retina) = parse_edid(&retina_block) else {
        return false;
    };
    let Some(retina_pref) = retina.preferred else {
        return false;
    };
    if retina.manufacturer_str() != "APP"
        || retina.monitor_name_str() != "Color LCD"
        || retina.edid_version != 1
        || retina.edid_revision != 4
        || !retina.digital_input
        || retina.width_cm != 30
        || retina.height_cm != 19
        || retina_pref.h_active != 2560
        || retina_pref.v_active != 1600
        || retina_pref.refresh_hz != 60
        || retina.dpi_x < HIDPI_PPI_THRESHOLD
        || retina.dpi_y < HIDPI_PPI_THRESHOLD
        || retina.hidpi_scale != 2
    {
        return false;
    }

    // 2. 24-inch 1920x1080@60Hz Dell desktop panel (~53cm x 30cm -> ~92x91 PPI -> 1x standard)
    let desktop_block = build_sample_edid(*b"DEL", "DELL U2422H", 1920, 1080, 60, 53, 30);
    let Some(desktop) = parse_edid(&desktop_block) else {
        return false;
    };
    let Some(desktop_pref) = desktop.preferred else {
        return false;
    };
    if desktop.manufacturer_str() != "DEL"
        || desktop.monitor_name_str() != "DELL U2422H"
        || desktop.width_cm != 53
        || desktop.height_cm != 30
        || desktop_pref.h_active != 1920
        || desktop_pref.v_active != 1080
        || desktop_pref.refresh_hz != 60
        || desktop.dpi_x == 0
        || desktop.dpi_x >= HIDPI_PPI_THRESHOLD
        || desktop.dpi_y == 0
        || desktop.dpi_y >= HIDPI_PPI_THRESHOLD
        || desktop.hidpi_scale != 1
    {
        return false;
    }

    // 3. Corrupted checksum must be rejected
    let mut bad_checksum = retina_block;
    bad_checksum[127] ^= 0x01;
    if validate_checksum(&bad_checksum) || parse_edid(&bad_checksum).is_some() {
        return false;
    }

    // 4. Corrupted VESA header with recomputed valid checksum must still be rejected
    let mut bad_header = desktop_block;
    bad_header[0] = 0xFF;
    let mut sum = 0u8;
    for &byte in &bad_header[..127] {
        sum = sum.wrapping_add(byte);
    }
    bad_header[127] = 0u8.wrapping_sub(sum);
    if !validate_checksum(&bad_header) || parse_edid(&bad_header).is_some() {
        return false;
    }

    true
}

// ============================================================================
// DP/HDMI Hotplug Detect (HPD), DPCD Link Training & CEA-861 Engine (v87.0.0)
// ============================================================================

/// VESA DisplayPort DPCD link configuration & status register offsets (`0x00100..=0x00207`).
#[allow(dead_code)]
pub const DPCD_LINK_BW_SET: u32 = 0x00100;
#[allow(dead_code)]
pub const DPCD_LANE_COUNT_SET: u32 = 0x00101;
#[allow(dead_code)]
pub const DPCD_TRAINING_PATTERN_SET: u32 = 0x00102;
#[allow(dead_code)]
pub const DPCD_TRAINING_LANE0_SET: u32 = 0x00103;
#[allow(dead_code)]
pub const DPCD_TRAINING_LANE1_SET: u32 = 0x00104;
#[allow(dead_code)]
pub const DPCD_TRAINING_LANE2_SET: u32 = 0x00105;
#[allow(dead_code)]
pub const DPCD_TRAINING_LANE3_SET: u32 = 0x00106;
#[allow(dead_code)]
pub const DPCD_DOWNSPREAD_CTRL: u32 = 0x00107;

#[allow(dead_code)]
pub const DPCD_SINK_COUNT: u32 = 0x00200;
#[allow(dead_code)]
pub const DPCD_DEVICE_SERVICE_IRQ_VECTOR: u32 = 0x00201;
#[allow(dead_code)]
pub const DPCD_LANE0_1_STATUS: u32 = 0x00202;
#[allow(dead_code)]
pub const DPCD_LANE2_3_STATUS: u32 = 0x00203;
#[allow(dead_code)]
pub const DPCD_LANE_ALIGN_STATUS_UPDATED: u32 = 0x00204;
#[allow(dead_code)]
pub const DPCD_SINK_STATUS: u32 = 0x00205;
#[allow(dead_code)]
pub const DPCD_ADJUST_REQUEST_LANE0_1: u32 = 0x00206;
#[allow(dead_code)]
pub const DPCD_ADJUST_REQUEST_LANE2_3: u32 = 0x00207;

/// DPCD `TRAINING_PATTERN_SET` values (`0x20` = scrambling disabled during TPS1/2/3).
#[allow(dead_code)]
pub const DP_TRAINING_PATTERN_DISABLE: u8 = 0x00;
#[allow(dead_code)]
pub const DP_TRAINING_PATTERN_1: u8 = 0x21;
#[allow(dead_code)]
pub const DP_TRAINING_PATTERN_2: u8 = 0x22;
#[allow(dead_code)]
pub const DP_TRAINING_PATTERN_3: u8 = 0x23;

/// Per-lane nibble status flags in `DPCD_LANE0_1_STATUS` / `DPCD_LANE2_3_STATUS`.
#[allow(dead_code)]
pub const DP_LANE_CR_DONE: u8 = 0x01;
#[allow(dead_code)]
pub const DP_LANE_CHANNEL_EQ_DONE: u8 = 0x02;
#[allow(dead_code)]
pub const DP_LANE_SYMBOL_LOCKED: u8 = 0x04;
#[allow(dead_code)]
pub const DP_LANE_FULL_LOCK: u8 =
    DP_LANE_CR_DONE | DP_LANE_CHANNEL_EQ_DONE | DP_LANE_SYMBOL_LOCKED;
#[allow(dead_code)]
pub const DP_INTERLANE_ALIGN_DONE: u8 = 0x01;

/// Maximum retries per DP Clock Recovery or Channel Equalization phase before down-shifting.
#[allow(dead_code)]
pub const DP_MAX_PHASE_RETRIES: u8 = 5;

/// CTA/CEA-861 extension block tag (`0x02`).
#[allow(dead_code)]
pub const CEA861_EXTENSION_TAG: u8 = 0x02;

/// DisplayPort / HDMI Hotplug Detect (`HPD`) interrupt pulse classification.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HpdPulseEvent {
    /// Short HPD IRQ pulse (`0.5..2.0 ms`): sink requests link status verification / retrain.
    ShortPulseLinkVerify,
    /// Long HPD assertion (`>= 2.0 ms` high): display plugged in.
    LongPulseConnect,
    /// Long HPD de-assertion (`>= 2.0 ms` low): display unplugged.
    LongPulseDisconnect,
}

#[allow(dead_code)]
impl HpdPulseEvent {
    /// Classifies a raw GPIO/PHY HPD pulse from pin state and low/high pulse duration in microseconds.
    pub const fn from_pulse_us(pin_asserted: bool, duration_us: u32) -> Self {
        if !pin_asserted {
            Self::LongPulseDisconnect
        } else if duration_us >= 500 && duration_us < 2_000 {
            Self::ShortPulseLinkVerify
        } else {
            Self::LongPulseConnect
        }
    }
}

/// VESA DisplayPort per-lane raw signaling rate.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum DpLaneRate {
    Rbr1620Mbps,
    Hbr2700Mbps,
    Hbr2_5400Mbps,
    Hbr3_8100Mbps,
}

#[allow(dead_code)]
impl DpLaneRate {
    /// Raw per-lane line rate in Mbps (`1620`, `2700`, `5400`, or `8100`).
    pub const fn raw_mbps(self) -> u32 {
        match self {
            Self::Rbr1620Mbps => 1620,
            Self::Hbr2700Mbps => 2700,
            Self::Hbr2_5400Mbps => 5400,
            Self::Hbr3_8100Mbps => 8100,
        }
    }

    /// VESA `DPCD_LINK_BW_SET` (`0x00100`) multiplier value (in units of `270 Mbps`).
    pub const fn dpcd_bw_code(self) -> u8 {
        match self {
            Self::Rbr1620Mbps => 0x06,
            Self::Hbr2700Mbps => 0x0A,
            Self::Hbr2_5400Mbps => 0x14,
            Self::Hbr3_8100Mbps => 0x1E,
        }
    }

    /// Decodes a `DPCD_LINK_BW_SET` byte back into a [`DpLaneRate`].
    pub const fn from_dpcd_bw_code(code: u8) -> Option<Self> {
        match code {
            0x06 => Some(Self::Rbr1620Mbps),
            0x0A => Some(Self::Hbr2700Mbps),
            0x14 => Some(Self::Hbr2_5400Mbps),
            0x1E => Some(Self::Hbr3_8100Mbps),
            _ => None,
        }
    }

    /// Next lower VESA DisplayPort lane rate used when link training fails at the current rate.
    pub const fn downshift(self) -> Option<Self> {
        match self {
            Self::Hbr3_8100Mbps => Some(Self::Hbr2_5400Mbps),
            Self::Hbr2_5400Mbps => Some(Self::Hbr2700Mbps),
            Self::Hbr2700Mbps => Some(Self::Rbr1620Mbps),
            Self::Rbr1620Mbps => None,
        }
    }

    /// Returns `true` when Channel Equalization uses `TPS3` (`HBR2` and `HBR3`).
    pub const fn uses_tps3(self) -> bool {
        matches!(self, Self::Hbr2_5400Mbps | Self::Hbr3_8100Mbps)
    }

    /// Computes maximum supported pixel clock in kHz for `lanes` (`1..=4`) and `bpp` bits per pixel
    /// using 100% integer 8b/10b channel coding (`8 / 10` payload efficiency).
    pub const fn max_pixel_clock_khz(self, lanes: u8, bpp: u8) -> u32 {
        if lanes == 0 || bpp == 0 {
            return 0;
        }
        let clamped_lanes = if lanes > 4 { 4 } else { lanes } as u64;
        // raw_mbps * 1_000 kbps/Mbps * 8 / 10 = raw_mbps * 800 payload kbps per lane.
        let payload_kbps = (self.raw_mbps() as u64) * 800 * clamped_lanes;
        let max_khz = payload_kbps / (bpp as u64);
        if max_khz > (u32::MAX as u64) {
            u32::MAX
        } else {
            max_khz as u32
        }
    }
}

/// Safe VESA DMT `1024x768@60Hz` (`65_000` kHz) fallback timing applied on link-loss or unplug.
#[allow(dead_code)]
pub const fn safe_vesa_1024x768_60() -> EdidTiming {
    EdidTiming {
        pixel_clock_khz: 65_000,
        h_active: 1024,
        h_blank: 320,
        v_active: 768,
        v_blank: 38,
        h_sync_offset: 24,
        h_sync_pulse: 136,
        v_sync_offset: 3,
        v_sync_pulse: 6,
        h_image_mm: 304,
        v_image_mm: 228,
        refresh_hz: 60,
        interlaced: false,
    }
}

/// DisplayPort AUX channel register access interface over DPCD (`0x00000..=0xFFFFF`).
#[allow(dead_code)]
pub trait DpAuxChannel {
    fn dpcd_read(&mut self, addr: u32) -> Option<u8>;
    fn dpcd_write(&mut self, addr: u32, val: u8) -> bool;
}

/// Hardware-accurate DPCD (`0x00100..=0x00207`) sink register model responding to AUX link
/// training sequences (`TPS1` Clock Recovery and `TPS2`/`TPS3` Channel Equalization).
#[allow(dead_code)]
#[derive(Clone, Debug)]
pub struct DpcdAuxSink {
    link_cfg: [u8; 8],
    link_status: [u8; 8],
    pub connected: bool,
    pub max_rate: DpLaneRate,
    pub max_lanes: u8,
    pub target_vswing: u8,
    pub target_preemph: u8,
}

#[allow(dead_code)]
impl DpcdAuxSink {
    /// Creates a connected DPCD sink supporting up to `max_rate` across `max_lanes`, requiring
    /// `target_vswing` (`0..=3`) and `target_preemph` (`0..=3`) before asserting CR/EQ lock.
    pub fn new(
        max_rate: DpLaneRate,
        max_lanes: u8,
        target_vswing: u8,
        target_preemph: u8,
    ) -> Self {
        let vs = target_vswing.min(3);
        let pe = target_preemph.min(3 - vs);
        let mut sink = Self {
            link_cfg: [0; 8],
            link_status: [0; 8],
            connected: true,
            max_rate,
            max_lanes: max_lanes.clamp(1, 4),
            target_vswing: vs,
            target_preemph: pe,
        };
        sink.link_status[0] = 1; // SINK_COUNT = 1
        sink
    }

    /// Simulates a sudden cable unplug or electrical link drop clearing lane lock bits.
    pub fn simulate_link_drop(&mut self, still_connected: bool) {
        self.connected = still_connected;
        self.link_status[0] = u8::from(still_connected);
        self.link_status[2] = 0;
        self.link_status[3] = 0;
        self.link_status[4] = 0;
    }

    fn pack_adjust_nibble(vswing: u8, preemph: u8) -> u8 {
        (vswing & 0x03) | ((preemph & 0x03) << 2)
    }

    fn recompute_status(&mut self) {
        if !self.connected {
            self.link_status = [0; 8];
            return;
        }
        self.link_status[0] = 1;
        let Some(req_rate) = DpLaneRate::from_dpcd_bw_code(self.link_cfg[0]) else {
            self.link_status[2] = 0;
            self.link_status[3] = 0;
            self.link_status[4] = 0;
            return;
        };
        let req_lanes = (self.link_cfg[1] & 0x1F).clamp(1, 4);
        let pattern = self.link_cfg[2];

        // Over-budget rate or lane count fails CR/EQ, forcing trainer to exhaust retries & down-shift.
        if req_rate > self.max_rate || req_lanes > self.max_lanes {
            self.link_status[2] = 0;
            self.link_status[3] = 0;
            self.link_status[4] = 0;
            let max_adj = Self::pack_adjust_nibble(3, 0);
            self.link_status[6] = max_adj | (max_adj << 4);
            self.link_status[7] = max_adj | (max_adj << 4);
            return;
        }

        if pattern == DP_TRAINING_PATTERN_DISABLE {
            return;
        }

        let mut lane_stat = [0u8; 4];
        let mut lane_adj = [0u8; 4];
        let mut all_eq = true;

        for lane in 0..(req_lanes as usize) {
            let set_byte = self.link_cfg[3 + lane];
            let cur_vs = set_byte & 0x03;
            let cur_pe = (set_byte >> 3) & 0x03;

            if pattern == DP_TRAINING_PATTERN_1 {
                if cur_vs >= self.target_vswing {
                    lane_stat[lane] = DP_LANE_CR_DONE;
                    lane_adj[lane] = Self::pack_adjust_nibble(cur_vs, self.target_preemph);
                } else {
                    let next_vs = (cur_vs + 1).min(self.target_vswing);
                    lane_adj[lane] = Self::pack_adjust_nibble(next_vs, cur_pe);
                    all_eq = false;
                }
            } else if pattern == DP_TRAINING_PATTERN_2 || pattern == DP_TRAINING_PATTERN_3 {
                let tps_ok = !req_rate.uses_tps3() || pattern == DP_TRAINING_PATTERN_3;
                if cur_vs >= self.target_vswing && cur_pe >= self.target_preemph && tps_ok {
                    lane_stat[lane] = DP_LANE_FULL_LOCK;
                    lane_adj[lane] = Self::pack_adjust_nibble(cur_vs, cur_pe);
                } else if cur_vs >= self.target_vswing {
                    lane_stat[lane] = DP_LANE_CR_DONE;
                    let next_pe = (cur_pe + 1).min(self.target_preemph);
                    lane_adj[lane] = Self::pack_adjust_nibble(cur_vs, next_pe);
                    all_eq = false;
                } else {
                    let next_vs = (cur_vs + 1).min(self.target_vswing);
                    lane_adj[lane] = Self::pack_adjust_nibble(next_vs, cur_pe);
                    all_eq = false;
                }
            }
        }

        self.link_status[2] = lane_stat[0] | (lane_stat[1] << 4);
        self.link_status[3] = lane_stat[2] | (lane_stat[3] << 4);
        self.link_status[4] = if (pattern == DP_TRAINING_PATTERN_2
            || pattern == DP_TRAINING_PATTERN_3)
            && all_eq
        {
            DP_INTERLANE_ALIGN_DONE
        } else {
            0
        };
        self.link_status[6] = lane_adj[0] | (lane_adj[1] << 4);
        self.link_status[7] = lane_adj[2] | (lane_adj[3] << 4);
    }
}

impl DpAuxChannel for DpcdAuxSink {
    fn dpcd_read(&mut self, addr: u32) -> Option<u8> {
        if !self.connected {
            return None;
        }
        match addr {
            0x00001 => Some(self.max_rate.dpcd_bw_code()),
            0x00002 => Some(self.max_lanes | 0x80),
            0x00100..=0x00107 => Some(self.link_cfg[(addr - 0x00100) as usize]),
            0x00200..=0x00207 => Some(self.link_status[(addr - 0x00200) as usize]),
            _ => Some(0),
        }
    }

    fn dpcd_write(&mut self, addr: u32, val: u8) -> bool {
        if !self.connected {
            return false;
        }
        if (0x00100..=0x00107).contains(&addr) {
            self.link_cfg[(addr - 0x00100) as usize] = val;
            self.recompute_status();
            true
        } else {
            false
        }
    }
}

/// Link training state reported by [`DpLinkTrainer`].
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DpLinkState {
    Untrained,
    Trained {
        rate: DpLaneRate,
        lanes: u8,
        vswing: u8,
        preemph: u8,
    },
    SafeFallback1024x768,
}

/// VESA DisplayPort Link Training State Machine over DPCD (`0x00100..=0x00207`).
///
/// Executes Phase 1 Clock Recovery (`TPS1`, voltage swing `0..3` + pre-emphasis `0..3` up to
/// 5 retries until `CR_DONE`) and Phase 2 Channel Equalization (`TPS2`/`TPS3`, symbol lock +
/// interlane align `EQ_DONE`), down-shifting lane rate on failure and falling back to safe
/// `1024x768@60` timing on unplug or total link-loss.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DpLinkTrainer {
    pub state: DpLinkState,
    pub cr_attempts: u8,
    pub eq_attempts: u8,
    pub downshifts: u8,
    pub fallback_timing: EdidTiming,
}

impl Default for DpLinkTrainer {
    fn default() -> Self {
        Self::new()
    }
}

#[allow(dead_code)]
impl DpLinkTrainer {
    pub const fn new() -> Self {
        Self {
            state: DpLinkState::Untrained,
            cr_attempts: 0,
            eq_attempts: 0,
            downshifts: 0,
            fallback_timing: safe_vesa_1024x768_60(),
        }
    }

    fn encode_lane_set(vswing: u8, preemph: u8) -> u8 {
        let vs = vswing.min(3);
        let pe = preemph.min(3 - vs);
        let max_vs = if vs == 3 { 1 << 2 } else { 0 };
        let max_pe = if vs + pe >= 3 { 1 << 5 } else { 0 };
        vs | max_vs | (pe << 3) | max_pe
    }

    fn extract_lane_status(stat_01: u8, stat_23: u8, lane: u8) -> u8 {
        match lane {
            0 => stat_01 & 0x0F,
            1 => (stat_01 >> 4) & 0x0F,
            2 => stat_23 & 0x0F,
            _ => (stat_23 >> 4) & 0x0F,
        }
    }

    fn extract_adjust_req(adj_01: u8, adj_23: u8, lane: u8) -> (u8, u8) {
        let nib = match lane {
            0 => adj_01 & 0x0F,
            1 => (adj_01 >> 4) & 0x0F,
            2 => adj_23 & 0x0F,
            _ => (adj_23 >> 4) & 0x0F,
        };
        let vs = (nib & 0x03).min(3);
        let pe = ((nib >> 2) & 0x03).min(3 - vs);
        (vs, pe)
    }

    /// Checks whether all active lanes remain locked (`CR_DONE | EQ_DONE | SYMBOL_LOCKED` +
    /// `INTERLANE_ALIGN_DONE`) on `ShortPulseLinkVerify`.
    pub fn verify_link_locked<A: DpAuxChannel>(&self, aux: &mut A) -> bool {
        let DpLinkState::Trained { lanes, .. } = self.state else {
            return false;
        };
        let (Some(s01), Some(s23), Some(align)) = (
            aux.dpcd_read(DPCD_LANE0_1_STATUS),
            aux.dpcd_read(DPCD_LANE2_3_STATUS),
            aux.dpcd_read(DPCD_LANE_ALIGN_STATUS_UPDATED),
        ) else {
            return false;
        };
        if (align & DP_INTERLANE_ALIGN_DONE) == 0 {
            return false;
        }
        for lane in 0..lanes {
            if (Self::extract_lane_status(s01, s23, lane) & DP_LANE_FULL_LOCK) != DP_LANE_FULL_LOCK
            {
                return false;
            }
        }
        true
    }

    /// Forces safe `1024x768@60Hz` fallback state on unplug or unrecoverable link-loss.
    pub fn enter_safe_fallback(&mut self) -> EdidTiming {
        self.state = DpLinkState::SafeFallback1024x768;
        self.fallback_timing = safe_vesa_1024x768_60();
        self.fallback_timing
    }

    /// Runs full DPCD Clock Recovery + Channel Equalization starting from `preferred_rate`,
    /// down-shifting through lower `DpLaneRate`s on failure. Returns `true` if a DP link trained.
    pub fn train_link<A: DpAuxChannel>(
        &mut self,
        aux: &mut A,
        preferred_rate: DpLaneRate,
        lanes: u8,
    ) -> bool {
        if !(1..=4).contains(&lanes) {
            let _ = self.enter_safe_fallback();
            return false;
        }
        let active_lanes = lanes;
        self.downshifts = 0;
        let mut maybe_rate = Some(preferred_rate);

        while let Some(rate) = maybe_rate {
            if !aux.dpcd_write(DPCD_LINK_BW_SET, rate.dpcd_bw_code())
                || !aux.dpcd_write(DPCD_LANE_COUNT_SET, active_lanes | 0x80)
            {
                let _ = self.enter_safe_fallback();
                return false;
            }

            let mut vswing = [0u8; 4];
            let mut preemph = [0u8; 4];

            // Phase 1: Clock Recovery (TPS1, up to 5 retries)
            if !aux.dpcd_write(DPCD_TRAINING_PATTERN_SET, DP_TRAINING_PATTERN_1) {
                let _ = self.enter_safe_fallback();
                return false;
            }
            for lane in 0..active_lanes {
                let _ = aux.dpcd_write(
                    DPCD_TRAINING_LANE0_SET + (lane as u32),
                    Self::encode_lane_set(vswing[lane as usize], preemph[lane as usize]),
                );
            }

            let mut cr_ok = false;
            self.cr_attempts = 0;
            for _ in 0..DP_MAX_PHASE_RETRIES {
                self.cr_attempts += 1;
                let (Some(s01), Some(s23)) = (
                    aux.dpcd_read(DPCD_LANE0_1_STATUS),
                    aux.dpcd_read(DPCD_LANE2_3_STATUS),
                ) else {
                    let _ = self.enter_safe_fallback();
                    return false;
                };

                let mut all_cr = true;
                for lane in 0..active_lanes {
                    if (Self::extract_lane_status(s01, s23, lane) & DP_LANE_CR_DONE) == 0 {
                        all_cr = false;
                        break;
                    }
                }
                if all_cr {
                    cr_ok = true;
                    break;
                }

                let adj_01 = aux.dpcd_read(DPCD_ADJUST_REQUEST_LANE0_1).unwrap_or(0);
                let adj_23 = aux.dpcd_read(DPCD_ADJUST_REQUEST_LANE2_3).unwrap_or(0);
                for lane in 0..active_lanes {
                    let (req_vs, req_pe) = Self::extract_adjust_req(adj_01, adj_23, lane);
                    vswing[lane as usize] = req_vs;
                    preemph[lane as usize] = req_pe;
                    let _ = aux.dpcd_write(
                        DPCD_TRAINING_LANE0_SET + (lane as u32),
                        Self::encode_lane_set(req_vs, req_pe),
                    );
                }
            }

            // Phase 2: Channel Equalization (TPS2 / TPS3, up to 5 retries)
            let mut eq_ok = false;
            self.eq_attempts = 0;
            if cr_ok {
                let eq_pattern = if rate.uses_tps3() {
                    DP_TRAINING_PATTERN_3
                } else {
                    DP_TRAINING_PATTERN_2
                };
                let _ = aux.dpcd_write(DPCD_TRAINING_PATTERN_SET, eq_pattern);
                let adj_01 = aux.dpcd_read(DPCD_ADJUST_REQUEST_LANE0_1).unwrap_or(0);
                let adj_23 = aux.dpcd_read(DPCD_ADJUST_REQUEST_LANE2_3).unwrap_or(0);
                for lane in 0..active_lanes {
                    let (req_vs, req_pe) = Self::extract_adjust_req(adj_01, adj_23, lane);
                    vswing[lane as usize] = vswing[lane as usize].max(req_vs);
                    preemph[lane as usize] =
                        preemph[lane as usize].max(req_pe).min(3 - vswing[lane as usize]);
                    let _ = aux.dpcd_write(
                        DPCD_TRAINING_LANE0_SET + (lane as u32),
                        Self::encode_lane_set(vswing[lane as usize], preemph[lane as usize]),
                    );
                }

                for _ in 0..DP_MAX_PHASE_RETRIES {
                    self.eq_attempts += 1;
                    let (Some(s01), Some(s23), Some(align)) = (
                        aux.dpcd_read(DPCD_LANE0_1_STATUS),
                        aux.dpcd_read(DPCD_LANE2_3_STATUS),
                        aux.dpcd_read(DPCD_LANE_ALIGN_STATUS_UPDATED),
                    ) else {
                        let _ = self.enter_safe_fallback();
                        return false;
                    };

                    let mut cr_retained = true;
                    let mut all_locked = (align & DP_INTERLANE_ALIGN_DONE) != 0;
                    for lane in 0..active_lanes {
                        let st = Self::extract_lane_status(s01, s23, lane);
                        if (st & DP_LANE_CR_DONE) == 0 {
                            cr_retained = false;
                            break;
                        }
                        if (st & DP_LANE_FULL_LOCK) != DP_LANE_FULL_LOCK {
                            all_locked = false;
                        }
                    }
                    if !cr_retained {
                        break;
                    }
                    if all_locked {
                        eq_ok = true;
                        break;
                    }

                    let a01 = aux.dpcd_read(DPCD_ADJUST_REQUEST_LANE0_1).unwrap_or(0);
                    let a23 = aux.dpcd_read(DPCD_ADJUST_REQUEST_LANE2_3).unwrap_or(0);
                    for lane in 0..active_lanes {
                        let (req_vs, req_pe) = Self::extract_adjust_req(a01, a23, lane);
                        vswing[lane as usize] = req_vs;
                        preemph[lane as usize] = req_pe;
                        let _ = aux.dpcd_write(
                            DPCD_TRAINING_LANE0_SET + (lane as u32),
                            Self::encode_lane_set(req_vs, req_pe),
                        );
                    }
                }
            }

            let _ = aux.dpcd_write(DPCD_TRAINING_PATTERN_SET, DP_TRAINING_PATTERN_DISABLE);

            if cr_ok && eq_ok {
                self.state = DpLinkState::Trained {
                    rate,
                    lanes: active_lanes,
                    vswing: vswing[0],
                    preemph: preemph[0],
                };
                return true;
            }

            maybe_rate = rate.downshift();
            if maybe_rate.is_some() {
                self.downshifts = self.downshifts.saturating_add(1);
            }
        }

        let _ = self.enter_safe_fallback();
        false
    }

    /// Returns the trained link's maximum pixel clock budget in kHz at `bpp` bits/pixel
    /// (or `65_000` kHz safe VESA `1024x768@60` budget when in fallback mode).
    pub const fn max_pixel_clock_khz(&self, bpp: u8) -> u32 {
        match self.state {
            DpLinkState::Trained { rate, lanes, .. } => rate.max_pixel_clock_khz(lanes, bpp),
            DpLinkState::Untrained | DpLinkState::SafeFallback1024x768 => 65_000,
        }
    }
}

/// Decoded CTA/CEA-861 Short Video Descriptor (SVD) Video Identification Code mode.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CeaVicMode {
    pub vic: u8,
    pub native: bool,
    pub timing: EdidTiming,
}

/// Parsed 128-byte CTA/CEA-861 (`0x02`) EDID extension block metadata.
#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Cea861Extension {
    pub revision: u8,
    pub basic_audio: bool,
    pub underscan: bool,
    pub ycbcr_444: bool,
    pub ycbcr_422: bool,
    pub native_dtd_count: u8,
    pub hdmi_vsdb: bool,
    pub vic_modes: Vec<CeaVicMode>,
    pub dtds: Vec<EdidTiming>,
}

/// Maps standard CTA/CEA-861 Video Identification Codes (VICs) to exact progressive timings.
#[allow(dead_code)]
pub const fn cea861_vic_to_timing(vic: u8) -> Option<EdidTiming> {
    match vic {
        1 => Some(EdidTiming {
            pixel_clock_khz: 25_175,
            h_active: 640,
            h_blank: 160,
            v_active: 480,
            v_blank: 45,
            h_sync_offset: 16,
            h_sync_pulse: 96,
            v_sync_offset: 10,
            v_sync_pulse: 2,
            h_image_mm: 530,
            v_image_mm: 300,
            refresh_hz: 60,
            interlaced: false,
        }),
        4 => Some(EdidTiming {
            pixel_clock_khz: 74_250,
            h_active: 1280,
            h_blank: 370,
            v_active: 720,
            v_blank: 30,
            h_sync_offset: 110,
            h_sync_pulse: 40,
            v_sync_offset: 5,
            v_sync_pulse: 5,
            h_image_mm: 530,
            v_image_mm: 300,
            refresh_hz: 60,
            interlaced: false,
        }),
        16 => Some(EdidTiming {
            pixel_clock_khz: 148_500,
            h_active: 1920,
            h_blank: 280,
            v_active: 1080,
            v_blank: 45,
            h_sync_offset: 88,
            h_sync_pulse: 44,
            v_sync_offset: 4,
            v_sync_pulse: 5,
            h_image_mm: 600,
            v_image_mm: 340,
            refresh_hz: 60,
            interlaced: false,
        }),
        31 => Some(EdidTiming {
            pixel_clock_khz: 148_500,
            h_active: 1920,
            h_blank: 720,
            v_active: 1080,
            v_blank: 45,
            h_sync_offset: 528,
            h_sync_pulse: 44,
            v_sync_offset: 4,
            v_sync_pulse: 5,
            h_image_mm: 600,
            v_image_mm: 340,
            refresh_hz: 50,
            interlaced: false,
        }),
        95 => Some(EdidTiming {
            pixel_clock_khz: 297_000,
            h_active: 3840,
            h_blank: 560,
            v_active: 2160,
            v_blank: 90,
            h_sync_offset: 176,
            h_sync_pulse: 88,
            v_sync_offset: 8,
            v_sync_pulse: 10,
            h_image_mm: 600,
            v_image_mm: 340,
            refresh_hz: 30,
            interlaced: false,
        }),
        96 => Some(EdidTiming {
            pixel_clock_khz: 594_000,
            h_active: 3840,
            h_blank: 1440,
            v_active: 2160,
            v_blank: 90,
            h_sync_offset: 1056,
            h_sync_pulse: 88,
            v_sync_offset: 8,
            v_sync_pulse: 10,
            h_image_mm: 600,
            v_image_mm: 340,
            refresh_hz: 50,
            interlaced: false,
        }),
        97 => Some(EdidTiming {
            pixel_clock_khz: 594_000,
            h_active: 3840,
            h_blank: 560,
            v_active: 2160,
            v_blank: 90,
            h_sync_offset: 176,
            h_sync_pulse: 88,
            v_sync_offset: 8,
            v_sync_pulse: 10,
            h_image_mm: 600,
            v_image_mm: 340,
            refresh_hz: 60,
            interlaced: false,
        }),
        _ => None,
    }
}

/// Parses a 128-byte CTA/CEA-861 (`0x02`) extension block, extracting Short Video Descriptor
/// HDMI VIC modes, the `Basic Audio` capability bit, HDMI VSDB presence, and extension DTDs.
#[allow(dead_code)]
pub fn parse_cea861_extension(ext: &[u8; EDID_BLOCK_LEN]) -> Option<Cea861Extension> {
    if ext[0] != CEA861_EXTENSION_TAG || ext[1] == 0 || !validate_checksum(ext) {
        return None;
    }

    let revision = ext[1];
    let dtd_offset = ext[2] as usize;
    let flags = ext[3];
    let underscan = (flags & 0x80) != 0;
    let basic_audio = (flags & 0x40) != 0;
    let ycbcr_444 = (flags & 0x20) != 0;
    let ycbcr_422 = (flags & 0x10) != 0;
    let native_dtd_count = flags & 0x0F;

    let mut vic_modes = Vec::new();
    let mut dtds = Vec::new();
    let mut hdmi_vsdb = false;

    let dbc_end = if dtd_offset == 0 {
        4
    } else {
        dtd_offset.clamp(4, 127)
    };

    let mut pos = 4usize;
    while pos < dbc_end {
        let hdr = ext[pos];
        if hdr == 0 {
            break;
        }
        let tag = (hdr >> 5) & 0x07;
        let len = (hdr & 0x1F) as usize;
        if pos + 1 + len > dbc_end {
            break;
        }
        let payload = &ext[pos + 1..pos + 1 + len];
        if tag == 2 {
            // Video Data Block: Short Video Descriptors (SVDs)
            for (idx, &svd) in payload.iter().enumerate() {
                let (vic, native) = if (1..=64).contains(&svd) {
                    (svd, false)
                } else if (129..=192).contains(&svd) {
                    (svd & 0x7F, true)
                } else if (65..=127).contains(&svd) {
                    (svd, idx == 0 && native_dtd_count > 0)
                } else if svd > 192 {
                    (svd & 0x7F, true)
                } else {
                    continue;
                };
                if let Some(timing) = cea861_vic_to_timing(vic) {
                    vic_modes.push(CeaVicMode {
                        vic,
                        native,
                        timing,
                    });
                }
            }
        } else if tag == 3 && payload.len() >= 3 {
            // Vendor-Specific Data Block: HDMI Licensing IEEE OUI 00-0C-03 (`03 0C 00` LE) or HF-VSDB `D8 5D C4`
            if (payload[0] == 0x03 && payload[1] == 0x0C && payload[2] == 0x00)
                || (payload[0] == 0xD8 && payload[1] == 0x5D && payload[2] == 0xC4)
            {
                hdmi_vsdb = true;
            }
        }
        pos += 1 + len;
    }

    if dtd_offset >= 4 && dtd_offset + 18 <= 127 {
        let mut off = dtd_offset;
        while off + 18 <= 127 {
            let slice = &ext[off..off + 18];
            if slice[0] == 0 && slice[1] == 0 {
                break;
            }
            if let Some(t) = parse_dtd(slice) {
                dtds.push(t);
            }
            off += 18;
        }
    }

    Some(Cea861Extension {
        revision,
        basic_audio,
        underscan,
        ycbcr_444,
        ycbcr_422,
        native_dtd_count,
        hdmi_vsdb,
        vic_modes,
        dtds,
    })
}

/// Builds a valid 256-byte E-EDID (128-byte VESA 1.4 base block + 128-byte CEA-861 Rev 3
/// extension block) with HDMI VSDB, Short Video Descriptors (`vics`), and `Basic Audio` flag.
#[allow(dead_code, clippy::too_many_arguments)]
pub fn build_sample_edid_with_cea861(
    mfg: [u8; 3],
    name: &str,
    base_w: u16,
    base_h: u16,
    hz: u16,
    w_cm: u8,
    h_cm: u8,
    vics: &[(u8, bool)],
    basic_audio: bool,
) -> [u8; 256] {
    let mut base = build_sample_edid(mfg, name, base_w, base_h, hz, w_cm, h_cm);
    base[126] = 1; // 1 extension block follows
    let mut bsum = 0u8;
    for &b in &base[..127] {
        bsum = bsum.wrapping_add(b);
    }
    base[127] = 0u8.wrapping_sub(bsum);

    let mut ext = [0u8; 128];
    ext[0] = CEA861_EXTENSION_TAG;
    ext[1] = 0x03; // CEA-861 Rev 3
    let flags = 0x80 | if basic_audio { 0x40 } else { 0 } | 0x31; // Underscan + YCbCr + 1 native
    ext[3] = flags;

    let mut pos = 4usize;
    let svd_count = vics.len().min(16);
    if svd_count > 0 {
        ext[pos] = (2 << 5) | (svd_count as u8);
        pos += 1;
        for &(vic, native) in &vics[..svd_count] {
            ext[pos] = if native && (1..=64).contains(&vic) {
                vic | 0x80
            } else if native && (65..=127).contains(&vic) {
                vic | 0x80
            } else {
                vic
            };
            pos += 1;
        }
    }

    if basic_audio {
        // 3-byte LPCM Short Audio Descriptor (2ch, 32/44.1/48 kHz, 16/20/24-bit)
        ext[pos] = (1 << 5) | 3;
        ext[pos + 1] = 0x09;
        ext[pos + 2] = 0x07;
        ext[pos + 3] = 0x07;
        pos += 4;
    }

    // HDMI Licensing VSDB (IEEE OUI 00-0C-03, CEC phys addr 1.0.0.0)
    ext[pos] = (3 << 5) | 5;
    ext[pos + 1] = 0x03;
    ext[pos + 2] = 0x0C;
    ext[pos + 3] = 0x00;
    ext[pos + 4] = 0x10;
    ext[pos + 5] = 0x00;
    pos += 6;

    ext[2] = pos as u8;
    let mut esum = 0u8;
    for &b in &ext[..127] {
        esum = esum.wrapping_add(b);
    }
    ext[127] = 0u8.wrapping_sub(esum);

    let mut out = [0u8; 256];
    out[..128].copy_from_slice(&base);
    out[128..256].copy_from_slice(&ext);
    out
}

#[allow(dead_code)]
impl EdidModeSelector {
    /// Recommends an integer Retina HiDPI scale percentage (`100`, `150`, or `200`) for a specific
    /// negotiated [`EdidTiming`], ensuring bandwidth-downshifted 1080p/768p modes use `100%`.
    pub fn recommend_scale_for_timing(info: Option<&EdidInfo>, timing: &EdidTiming) -> u16 {
        let w = timing.h_active as u32;
        let h = timing.v_active as u32;
        if w <= 1920 && h <= 1080 {
            return 100;
        }
        let max_dpi = info.map_or(0, |i| {
            let dx = compute_ppi(timing.h_active, timing.h_image_mm, i.width_cm);
            let dy = compute_ppi(timing.v_active, timing.v_image_mm, i.height_cm);
            dx.max(dy)
        });
        if w >= 3840 || h >= 2160 || (w >= 2560 && (max_dpi >= HIDPI_PPI_THRESHOLD || w >= 2880)) {
            200
        } else if h >= 1200 || w > 1920 {
            150
        } else {
            100
        }
    }
}

/// DP/HDMI Hotplug Detect (`HPD`) manager combining DPCD link training, 128-byte base EDID +
/// optional 128-byte CEA-861 (`0x02`) parsing, bandwidth-constrained mode negotiation, and
/// safe `1024x768@60` fallback on unplug or link-loss.
#[allow(dead_code)]
#[derive(Clone, Debug)]
pub struct HotplugDisplayManager {
    pub output_id: u8,
    pub connector: DisplayConnectorKind,
    pub trainer: DpLinkTrainer,
    pub active_timing: EdidTiming,
    pub active_output: DisplayOutput,
    pub basic_audio: bool,
    pub hdmi_vsdb: bool,
    pub negotiated_vic: Option<u8>,
    pub hpd_event_count: u64,
}

#[allow(dead_code)]
impl HotplugDisplayManager {
    /// Creates a hotplug manager for `(output_id, connector)` initialized to safe `1024x768@60`.
    pub fn new(output_id: u8, connector: DisplayConnectorKind) -> Self {
        let safe = safe_vesa_1024x768_60();
        Self {
            output_id,
            connector,
            trainer: DpLinkTrainer::new(),
            active_timing: safe,
            active_output: DisplayOutput {
                id: output_id,
                connector,
                name: String::from("VESA-Safe-1024x768"),
                phys_w: 1024,
                phys_h: 768,
                refresh_hz: 60,
                scale_x100: 100,
                origin_x: 0,
                origin_y: 0,
                primary: output_id == 0,
                connected: false,
            },
            basic_audio: false,
            hdmi_vsdb: false,
            negotiated_vic: None,
            hpd_event_count: 0,
        }
    }

    fn apply_safe_fallback(&mut self, connected: bool) -> DisplayOutput {
        let safe = self.trainer.enter_safe_fallback();
        self.active_timing = safe;
        self.basic_audio = false;
        self.hdmi_vsdb = false;
        self.negotiated_vic = None;
        self.active_output = DisplayOutput {
            id: self.output_id,
            connector: self.connector,
            name: String::from("VESA-Safe-1024x768"),
            phys_w: safe.h_active as u32,
            phys_h: safe.v_active as u32,
            refresh_hz: safe.refresh_hz,
            scale_x100: 100,
            origin_x: 0,
            origin_y: 0,
            primary: self.output_id == 0,
            connected,
        };
        self.active_output.clone()
    }

    fn select_optimal_mode(&mut self, edid_bytes: &[u8], max_pclk_khz: u32) -> DisplayOutput {
        if edid_bytes.len() < EDID_BLOCK_LEN {
            return self.apply_safe_fallback(true);
        }
        let mut base_arr = [0u8; EDID_BLOCK_LEN];
        base_arr.copy_from_slice(&edid_bytes[..EDID_BLOCK_LEN]);
        let Some(base_info) = parse_edid(&base_arr) else {
            return self.apply_safe_fallback(true);
        };

        self.basic_audio = false;
        self.hdmi_vsdb = false;
        self.negotiated_vic = None;

        // Candidate tuple: (timing, is_native_or_preferred, optional_vic)
        let mut candidates: Vec<(EdidTiming, bool, Option<u8>)> = Vec::new();
        let mut advertised_vics: Vec<CeaVicMode> = Vec::new();

        for (idx, &t) in base_info.timings.iter().enumerate() {
            if !t.interlaced && t.h_active > 0 && t.v_active > 0 {
                candidates.push((t, idx == 0, None));
            }
        }

        if base_info.extension_blocks >= 1 && edid_bytes.len() >= 2 * EDID_BLOCK_LEN {
            let mut ext_arr = [0u8; EDID_BLOCK_LEN];
            ext_arr.copy_from_slice(&edid_bytes[EDID_BLOCK_LEN..2 * EDID_BLOCK_LEN]);
            if let Some(cea) = parse_cea861_extension(&ext_arr) {
                self.basic_audio = cea.basic_audio;
                self.hdmi_vsdb = cea.hdmi_vsdb;
                for vm in &cea.vic_modes {
                    if !vm.timing.interlaced {
                        advertised_vics.push(*vm);
                        candidates.push((vm.timing, vm.native, Some(vm.vic)));
                    }
                }
                for &dt in &cea.dtds {
                    if !dt.interlaced && dt.h_active > 0 && dt.v_active > 0 {
                        candidates.push((dt, false, None));
                    }
                }
            }
        }

        let best = candidates
            .into_iter()
            .filter(|(t, _, _)| t.pixel_clock_khz <= max_pclk_khz)
            .max_by_key(|(t, native, vic)| {
                let area = (t.h_active as u64) * (t.v_active as u64);
                (area, t.refresh_hz as u64, u64::from(*native), u64::from(vic.is_some()))
            });

        let (chosen_timing, mut chosen_vic) = match best {
            Some((t, _, vic)) => (t, vic),
            None => (safe_vesa_1024x768_60(), None),
        };
        if chosen_vic.is_none() {
            chosen_vic = advertised_vics
                .iter()
                .find(|vm| {
                    vm.timing.h_active == chosen_timing.h_active
                        && vm.timing.v_active == chosen_timing.v_active
                        && vm.timing.refresh_hz == chosen_timing.refresh_hz
                })
                .map(|vm| vm.vic);
        }

        self.active_timing = chosen_timing;
        self.negotiated_vic = chosen_vic;
        let scale_x100 =
            EdidModeSelector::recommend_scale_for_timing(Some(&base_info), &chosen_timing);
        let mon_name = base_info.monitor_name_str();
        let name = if mon_name.is_empty() {
            format!("{}-{}", self.connector.as_str(), base_info.manufacturer_str())
        } else {
            String::from(mon_name)
        };

        self.active_output = DisplayOutput {
            id: self.output_id,
            connector: self.connector,
            name,
            phys_w: chosen_timing.h_active as u32,
            phys_h: chosen_timing.v_active as u32,
            refresh_hz: chosen_timing.refresh_hz.max(1),
            scale_x100,
            origin_x: 0,
            origin_y: 0,
            primary: self.output_id == 0,
            connected: true,
        };
        self.active_output.clone()
    }

    /// Processes an [`HpdPulseEvent`], running DPCD link training/verification and negotiating
    /// the highest-resolution EDID / CEA-861 mode supported by the trained link bandwidth.
    pub fn process_hpd_event<A: DpAuxChannel>(
        &mut self,
        event: HpdPulseEvent,
        aux: &mut A,
        preferred_rate: DpLaneRate,
        lanes: u8,
        edid_bytes: &[u8],
    ) -> DisplayOutput {
        self.hpd_event_count = self.hpd_event_count.saturating_add(1);
        match event {
            HpdPulseEvent::LongPulseDisconnect => self.apply_safe_fallback(false),
            HpdPulseEvent::ShortPulseLinkVerify => {
                if self.trainer.verify_link_locked(aux) {
                    return self.active_output.clone();
                }
                if !self.trainer.train_link(aux, preferred_rate, lanes) {
                    return self.apply_safe_fallback(false);
                }
                let budget_khz = self.trainer.max_pixel_clock_khz(24);
                if self.active_timing.pixel_clock_khz > budget_khz && !edid_bytes.is_empty() {
                    self.select_optimal_mode(edid_bytes, budget_khz)
                } else {
                    self.active_output.clone()
                }
            }
            HpdPulseEvent::LongPulseConnect => {
                if !self.trainer.train_link(aux, preferred_rate, lanes) {
                    return self.apply_safe_fallback(true);
                }
                let budget_khz = self.trainer.max_pixel_clock_khz(24);
                self.select_optimal_mode(edid_bytes, budget_khz)
            }
        }
    }
}
