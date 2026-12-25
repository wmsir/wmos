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
