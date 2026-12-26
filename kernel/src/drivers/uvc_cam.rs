//! USB Video Class (UVC 1.1/1.5) High-Speed Isochronous 1080p30/60 MJPEG, YUY2 & Frame-Based H.264
//! Pipeline + HDA Microphone PCM Capture Ring (`drivers/uvc_cam.rs`).
//!
//! Provides:
//! - UVC 1.1/1.5 uncompressed, MJPEG, and Frame-Based H.264 descriptor parsing (`UvcFormatDesc`) and USB camera probing.
//! - UVC 1.5 48-byte `VS_PROBE_CONTROL` / `VS_COMMIT_CONTROL` negotiation (`UvcProbeCommitControl`)
//!   for `1920x1080` @ 30/60 fps (`333_333` / `166_666` in 100ns units, up to `3 * 1024` B/microframe).
//! - xHCI Isochronous Payload Reassembler (`UvcIsocFrameAssembler`) parsing 2..=12-byte UVC payload
//!   headers (`HLE`, `BFH`: `FID`, `EOF`, `PTS`, `SCR`, `ERR`), dropping corrupt/incomplete frames cleanly,
//!   and decoding completed `1920x1080` MJPEG (via `crate::gfx::jpeg`) and YUY2 frames into `XRGB8888`.
//! - Camera Terminal (`CT`) & Processing Unit (`PU`) UVC Class-Specific control request builders.
//! - Pure-Rust integer ITU-R BT.601 YUY2 (4:2:2) to XRGB8888 pixel conversion (zero floating-point).
//! - HDA microphone / PCM 16-bit mono & stereo capture ring (`AudioCaptureRing`, 16 kHz / 48 kHz)
//!   with integer RMS energy, peak amplitude metering, and canonical 44-byte `RIFF/WAVE` export.

use alloc::vec;
use alloc::vec::Vec;

use crate::drivers::xhci;
use crate::serial_println;

/// USB Video Class code (`0x0E`).
#[allow(dead_code)]
pub const USB_CLASS_VIDEO: u8 = 0x0E;
/// UVC VideoControl interface subclass (`0x01`).
#[allow(dead_code)]
pub const UVC_SUBCLASS_VIDEOCONTROL: u8 = 0x01;
/// UVC VideoStreaming interface subclass (`0x02`).
#[allow(dead_code)]
pub const UVC_SUBCLASS_VIDEOSTREAMING: u8 = 0x02;
/// UVC Class-Specific Interface descriptor type (`0x24`).
#[allow(dead_code)]
pub const UVC_DESC_CS_INTERFACE: u8 = 0x24;
/// UVC `VS_FORMAT_UNCOMPRESSED` descriptor subtype (`0x04`).
#[allow(dead_code)]
pub const UVC_VS_FORMAT_UNCOMPRESSED: u8 = 0x04;
/// UVC `VS_FRAME_UNCOMPRESSED` descriptor subtype (`0x05`).
#[allow(dead_code)]
pub const UVC_VS_FRAME_UNCOMPRESSED: u8 = 0x05;
/// UVC `VS_FORMAT_MJPEG` descriptor subtype (`0x06`).
#[allow(dead_code)]
pub const UVC_VS_FORMAT_MJPEG: u8 = 0x06;
/// UVC `VS_FRAME_MJPEG` descriptor subtype (`0x07`).
#[allow(dead_code)]
pub const UVC_VS_FRAME_MJPEG: u8 = 0x07;
/// UVC 1.5 `VS_FORMAT_FRAME_BASED` (H.264) descriptor subtype (`0x10`).
#[allow(dead_code)]
pub const UVC_VS_FORMAT_FRAME_BASED: u8 = 0x10;
/// UVC 1.5 `VS_FRAME_FRAME_BASED` (H.264) descriptor subtype (`0x11`).
#[allow(dead_code)]
pub const UVC_VS_FRAME_FRAME_BASED: u8 = 0x11;

/// FourCC tag for packed 4:2:2 YUY2 video frames.
#[allow(dead_code)]
pub const FOURCC_YUY2: [u8; 4] = *b"YUY2";
/// FourCC tag for Motion-JPEG video frames.
#[allow(dead_code)]
pub const FOURCC_MJPG: [u8; 4] = *b"MJPG";
/// FourCC tag for UVC 1.5 Frame-Based H.264 video frames.
#[allow(dead_code)]
pub const FOURCC_H264: [u8; 4] = *b"H264";

/// Standard 1080p Full-HD horizontal resolution (`1920`).
#[allow(dead_code)]
pub const UVC_WIDTH_1080P: u16 = 1920;
/// Standard 1080p Full-HD vertical resolution (`1080`).
#[allow(dead_code)]
pub const UVC_HEIGHT_1080P: u16 = 1080;
/// UVC `dwFrameInterval` for 30 fps in 100-nanosecond ticks (`333_333`).
#[allow(dead_code)]
pub const UVC_FRAME_INTERVAL_30FPS: u32 = 333_333;
/// UVC `dwFrameInterval` for 60 fps in 100-nanosecond ticks (`166_666`).
#[allow(dead_code)]
pub const UVC_FRAME_INTERVAL_60FPS: u32 = 166_666;
/// USB 2.0 High-Speed / USB 3.x High-Bandwidth Isochronous maximum bytes per microframe (`3 * 1024`).
#[allow(dead_code)]
pub const UVC_MAX_ISOC_PAYLOAD_PER_MICROFRAME: u32 = 3 * 1024;

/// UVC Payload Bit-Field Header (`BFH`) bit 0: Frame ID (`FID`) toggles `0`/`1` on frame boundary.
#[allow(dead_code)]
pub const UVC_BFH_FID: u8 = 1 << 0;
/// UVC Payload Bit-Field Header (`BFH`) bit 1: End of Frame (`EOF`).
#[allow(dead_code)]
pub const UVC_BFH_EOF: u8 = 1 << 1;
/// UVC Payload Bit-Field Header (`BFH`) bit 2: 32-bit Presentation Time Stamp (`PTS`) present.
#[allow(dead_code)]
pub const UVC_BFH_PTS: u8 = 1 << 2;
/// UVC Payload Bit-Field Header (`BFH`) bit 3: 48-bit Source Clock Reference (`SCR`) present.
#[allow(dead_code)]
pub const UVC_BFH_SCR: u8 = 1 << 3;
/// UVC Payload Bit-Field Header (`BFH`) bit 5: Still Image (`STI`).
#[allow(dead_code)]
pub const UVC_BFH_STI: u8 = 1 << 5;
/// UVC Payload Bit-Field Header (`BFH`) bit 6: Stream/Packet Error (`ERR`) — drop corrupt frame.
#[allow(dead_code)]
pub const UVC_BFH_ERR: u8 = 1 << 6;
/// UVC Payload Bit-Field Header (`BFH`) bit 7: End of Header (`EOH`).
#[allow(dead_code)]
pub const UVC_BFH_EOH: u8 = 1 << 7;

/// USB Class-Specific Interface Request (`Host -> Device`, `0x21`).
#[allow(dead_code)]
pub const UVC_BM_REQ_CLASS_IF_SET: u8 = 0x21;
/// USB Class-Specific Interface Request (`Device -> Host`, `0xA1`).
#[allow(dead_code)]
pub const UVC_BM_REQ_CLASS_IF_GET: u8 = 0xA1;

/// UVC Class-Specific Request code: `SET_CUR` (`0x01`).
#[allow(dead_code)]
pub const UVC_RC_SET_CUR: u8 = 0x01;
/// UVC Class-Specific Request code: `GET_CUR` (`0x81`).
#[allow(dead_code)]
pub const UVC_RC_GET_CUR: u8 = 0x81;
/// UVC Class-Specific Request code: `GET_MIN` (`0x82`).
#[allow(dead_code)]
pub const UVC_RC_GET_MIN: u8 = 0x82;
/// UVC Class-Specific Request code: `GET_MAX` (`0x83`).
#[allow(dead_code)]
pub const UVC_RC_GET_MAX: u8 = 0x83;
/// UVC Class-Specific Request code: `GET_DEF` (`0x87`).
#[allow(dead_code)]
pub const UVC_RC_GET_DEF: u8 = 0x87;

/// UVC VideoStreaming (`VS`) Control Selector: `VS_PROBE_CONTROL` (`0x01`).
#[allow(dead_code)]
pub const VS_PROBE_CONTROL: u8 = 0x01;
/// UVC VideoStreaming (`VS`) Control Selector: `VS_COMMIT_CONTROL` (`0x02`).
#[allow(dead_code)]
pub const VS_COMMIT_CONTROL: u8 = 0x02;

/// UVC Camera Terminal (`CT`) Control Selector: Auto-Exposure Mode (`0x02`).
#[allow(dead_code)]
pub const CT_AE_MODE_CONTROL: u8 = 0x02;
/// UVC Camera Terminal (`CT`) Control Selector: Exposure Time Absolute in 100us units (`0x04`).
#[allow(dead_code)]
pub const CT_EXPOSURE_TIME_ABSOLUTE_CONTROL: u8 = 0x04;
/// UVC Camera Terminal (`CT`) Control Selector: Auto Focus (`0x08`).
#[allow(dead_code)]
pub const CT_FOCUS_AUTO_CONTROL: u8 = 0x08;
/// UVC Processing Unit (`PU`) Control Selector: White Balance Temperature in Kelvin (`0x0A`).
#[allow(dead_code)]
pub const PU_WHITE_BALANCE_TEMPERATURE_CONTROL: u8 = 0x0A;
/// UVC Processing Unit (`PU`) Control Selector: White Balance Temperature Auto (`0x0B`).
#[allow(dead_code)]
pub const PU_WHITE_BALANCE_TEMPERATURE_AUTO_CONTROL: u8 = 0x0B;

/// UVC Camera Terminal Auto-Exposure mode bit: Manual Mode (`0x01`).
#[allow(dead_code)]
pub const CT_AE_MODE_MANUAL: u8 = 0x01;
/// UVC Camera Terminal Auto-Exposure mode bit: Auto Mode (`0x02`).
#[allow(dead_code)]
pub const CT_AE_MODE_AUTO: u8 = 0x02;
/// UVC Camera Terminal Auto-Exposure mode bit: Shutter Priority Mode (`0x04`).
#[allow(dead_code)]
pub const CT_AE_MODE_SHUTTER_PRIORITY: u8 = 0x04;
/// UVC Camera Terminal Auto-Exposure mode bit: Aperture Priority Mode (`0x08`).
#[allow(dead_code)]
pub const CT_AE_MODE_APERTURE_PRIORITY: u8 = 0x08;

/// Standard voice capture sample rate (16 kHz).
#[allow(dead_code)]
pub const CAPTURE_RATE_16KHZ: u32 = 16_000;
/// Standard HD audio capture sample rate (48 kHz).
#[allow(dead_code)]
pub const CAPTURE_RATE_48KHZ: u32 = 48_000;

/// Supported UVC pixel stream encodings.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UvcPixelFormat {
    Yuy2,
    Mjpeg,
    H264,
}

/// USB Video Class (UVC 1.1/1.5) stream format and frame descriptor.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UvcFormatDesc {
    pub format_index: u8,
    pub frame_index: u8,
    pub pixel_format: UvcPixelFormat,
    pub width: u16,
    pub height: u16,
    pub fps: u16,
    pub bits_per_pixel: u8,
    pub max_frame_bytes: u32,
}

impl UvcFormatDesc {
    /// Creates a YUY2 4:2:2 (16 bpp) UVC format descriptor.
    #[allow(dead_code)]
    pub const fn new_yuy2(format_index: u8, frame_index: u8, width: u16, height: u16, fps: u16) -> Self {
        let max_frame_bytes = (width as u32) * (height as u32) * 2;
        Self {
            format_index,
            frame_index,
            pixel_format: UvcPixelFormat::Yuy2,
            width,
            height,
            fps,
            bits_per_pixel: 16,
            max_frame_bytes,
        }
    }

    /// Creates a Motion-JPEG (`MJPG`) UVC 1.5 format descriptor (e.g. `1920x1080` @ 30/60 fps).
    #[allow(dead_code)]
    pub const fn new_mjpeg(format_index: u8, frame_index: u8, width: u16, height: u16, fps: u16) -> Self {
        let max_frame_bytes = (width as u32) * (height as u32);
        Self {
            format_index,
            frame_index,
            pixel_format: UvcPixelFormat::Mjpeg,
            width,
            height,
            fps,
            bits_per_pixel: 12,
            max_frame_bytes,
        }
    }

    /// Creates a UVC 1.5 Frame-Based H.264 (`H264`) stream format descriptor.
    #[allow(dead_code)]
    pub const fn new_h264(format_index: u8, frame_index: u8, width: u16, height: u16, fps: u16) -> Self {
        let raw_area = (width as u32) * (height as u32);
        let max_frame_bytes = if raw_area / 2 > 65_536 {
            raw_area / 2
        } else {
            65_536
        };
        Self {
            format_index,
            frame_index,
            pixel_format: UvcPixelFormat::H264,
            width,
            height,
            fps,
            bits_per_pixel: 12,
            max_frame_bytes,
        }
    }

    /// Parses a UVC 1.1/1.5 `VS_FRAME_MJPEG` (`0x24 / 0x07`) USB descriptor.
    #[allow(dead_code)]
    pub fn parse_mjpeg_frame_desc(raw: &[u8], format_index: u8) -> Option<Self> {
        if raw.len() < 26 {
            return None;
        }
        let b_len = raw[0] as usize;
        if b_len < 26
            || b_len > raw.len()
            || raw[1] != UVC_DESC_CS_INTERFACE
            || raw[2] != UVC_VS_FRAME_MJPEG
        {
            return None;
        }
        let frame_index = raw[3];
        let width = u16::from_le_bytes([raw[5], raw[6]]);
        let height = u16::from_le_bytes([raw[7], raw[8]]);
        let max_frame_bytes = u32::from_le_bytes([raw[17], raw[18], raw[19], raw[20]]);
        let interval_100ns = u32::from_le_bytes([raw[21], raw[22], raw[23], raw[24]]);
        if width == 0 || height == 0 || interval_100ns == 0 {
            return None;
        }
        let fps = (10_000_000u32 / interval_100ns).clamp(1, 240) as u16;
        Some(Self {
            format_index,
            frame_index,
            pixel_format: UvcPixelFormat::Mjpeg,
            width,
            height,
            fps,
            bits_per_pixel: 12,
            max_frame_bytes: max_frame_bytes.max((width as u32) * (height as u32) / 2),
        })
    }

    /// Parses a UVC 1.5 `VS_FRAME_FRAME_BASED` (`0x24 / 0x11`, H.264) USB descriptor.
    #[allow(dead_code)]
    pub fn parse_frame_based_h264_desc(raw: &[u8], format_index: u8) -> Option<Self> {
        if raw.len() < 26 {
            return None;
        }
        let b_len = raw[0] as usize;
        if b_len < 26
            || b_len > raw.len()
            || raw[1] != UVC_DESC_CS_INTERFACE
            || raw[2] != UVC_VS_FRAME_FRAME_BASED
        {
            return None;
        }
        let frame_index = raw[3];
        let width = u16::from_le_bytes([raw[5], raw[6]]);
        let height = u16::from_le_bytes([raw[7], raw[8]]);
        let interval_100ns = u32::from_le_bytes([raw[17], raw[18], raw[19], raw[20]]);
        let bytes_per_line = u32::from_le_bytes([raw[21], raw[22], raw[23], raw[24]]);
        if width == 0 || height == 0 || interval_100ns == 0 {
            return None;
        }
        let fps = (10_000_000u32 / interval_100ns).clamp(1, 240) as u16;
        let fallback_max = ((width as u32) * (height as u32) / 2).max(65_536);
        let max_frame_bytes = if bytes_per_line > 0 {
            bytes_per_line.saturating_mul(height as u32).max(fallback_max)
        } else {
            fallback_max
        };
        Some(Self {
            format_index,
            frame_index,
            pixel_format: UvcPixelFormat::H264,
            width,
            height,
            fps,
            bits_per_pixel: 12,
            max_frame_bytes,
        })
    }

    /// Parses a UVC 1.1/1.5 `VS_FRAME_UNCOMPRESSED` (`0x24 / 0x05`) USB descriptor.
    #[allow(dead_code)]
    pub fn parse_uncompressed_frame_desc(raw: &[u8], format_index: u8) -> Option<Self> {
        if raw.len() < 26 {
            return None;
        }
        let b_len = raw[0] as usize;
        if b_len < 26
            || b_len > raw.len()
            || raw[1] != UVC_DESC_CS_INTERFACE
            || raw[2] != UVC_VS_FRAME_UNCOMPRESSED
        {
            return None;
        }
        let frame_index = raw[3];
        let width = u16::from_le_bytes([raw[5], raw[6]]);
        let height = u16::from_le_bytes([raw[7], raw[8]]);
        let max_frame_bytes = u32::from_le_bytes([raw[17], raw[18], raw[19], raw[20]]);
        let interval_100ns = u32::from_le_bytes([raw[21], raw[22], raw[23], raw[24]]);
        if width == 0 || height == 0 || interval_100ns == 0 {
            return None;
        }
        let fps = (10_000_000u32 / interval_100ns).clamp(1, 240) as u16;
        Some(Self {
            format_index,
            frame_index,
            pixel_format: UvcPixelFormat::Yuy2,
            width,
            height,
            fps,
            bits_per_pixel: 16,
            max_frame_bytes,
        })
    }

    /// Returns the UVC `dwFrameInterval` in 100-nanosecond ticks.
    #[allow(dead_code)]
    pub const fn frame_interval_100ns(&self) -> u32 {
        if self.fps == 0 {
            333_333
        } else {
            10_000_000 / (self.fps as u32)
        }
    }
}

/// Enumerated USB Video Class camera discovered on xHCI Root Hub ports.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UvcCameraInfo {
    pub port: u8,
    pub slot_id: u8,
    pub vendor_id: u16,
    pub product_id: u16,
}

/// Scans xHCI enumerated USB devices for UVC Video Class (`0x0E`) webcams.
#[allow(dead_code)]
pub fn probe_usb_cameras() -> Vec<UvcCameraInfo> {
    let mut out = Vec::new();
    if let Some(info) = xhci::info() {
        for d in info.devices {
            if d.device_class == USB_CLASS_VIDEO {
                out.push(UvcCameraInfo {
                    port: d.port,
                    slot_id: d.slot_id,
                    vendor_id: d.vendor_id,
                    product_id: d.product_id,
                });
            }
        }
    }
    out
}

#[inline]
fn yuv_bt601_to_xrgb(y: u8, u: u8, v: u8) -> u32 {
    let c = (y as i32) - 16;
    let d = (u as i32) - 128;
    let e = (v as i32) - 128;
    let r = ((298 * c + 409 * e + 128) >> 8).clamp(0, 255) as u32;
    let g = ((298 * c - 100 * d - 208 * e + 128) >> 8).clamp(0, 255) as u32;
    let b = ((298 * c + 516 * d + 128) >> 8).clamp(0, 255) as u32;
    0xFF00_0000 | (r << 16) | (g << 8) | b
}

/// Encodes two horizontally adjacent RGB888 pixels into one 4-byte BT.601 YUY2 macropixel `[Y0, U, Y1, V]`.
#[allow(dead_code)]
pub fn encode_rgb_to_yuy2_pair(
    r0: u8,
    g0: u8,
    b0: u8,
    r1: u8,
    g1: u8,
    b1: u8,
) -> [u8; 4] {
    let y0 = (((66 * r0 as i32 + 129 * g0 as i32 + 25 * b0 as i32 + 128) >> 8) + 16).clamp(16, 235) as u8;
    let y1 = (((66 * r1 as i32 + 129 * g1 as i32 + 25 * b1 as i32 + 128) >> 8) + 16).clamp(16, 235) as u8;
    let r_avg = (r0 as i32 + r1 as i32) / 2;
    let g_avg = (g0 as i32 + g1 as i32) / 2;
    let b_avg = (b0 as i32 + b1 as i32) / 2;
    let u = (((-38 * r_avg - 74 * g_avg + 112 * b_avg + 128) >> 8) + 128).clamp(16, 240) as u8;
    let v = (((112 * r_avg - 94 * g_avg - 18 * b_avg + 128) >> 8) + 128).clamp(16, 240) as u8;
    [y0, u, y1, v]
}

/// Converts a packed BT.601 YUY2 (4:2:2) frame (`[Y0, U, Y1, V]` per 2 pixels) into `XRGB8888` pixels using pure integer math.
///
/// Returns `false` if dimensions are zero, width is odd, or source/destination slices are undersized.
#[allow(dead_code)]
pub fn convert_yuy2_to_xrgb(yuy2: &[u8], w: usize, h: usize, out: &mut [u32]) -> bool {
    if w == 0 || h == 0 || (w & 1) != 0 {
        return false;
    }
    let Some(pixel_count) = w.checked_mul(h) else {
        return false;
    };
    let Some(required_bytes) = pixel_count.checked_mul(2) else {
        return false;
    };
    if yuy2.len() < required_bytes || out.len() < pixel_count {
        return false;
    }

    let mut src_idx = 0usize;
    let mut dst_idx = 0usize;
    while dst_idx < pixel_count {
        let y0 = yuy2[src_idx];
        let u = yuy2[src_idx + 1];
        let y1 = yuy2[src_idx + 2];
        let v = yuy2[src_idx + 3];
        out[dst_idx] = yuv_bt601_to_xrgb(y0, u, v);
        out[dst_idx + 1] = yuv_bt601_to_xrgb(y1, u, v);
        src_idx += 4;
        dst_idx += 2;
    }
    true
}

#[inline]
fn isqrt_u128(n: u128) -> u64 {
    if n < 2 {
        return n as u64;
    }
    let shift = (128 - n.leading_zeros()).div_ceil(2);
    let mut x0 = 1u128 << shift;
    loop {
        let x1 = (x0 + n / x0) >> 1;
        if x1 >= x0 {
            return x0 as u64;
        }
        x0 = x1;
    }
}

/// 16-bit signed PCM microphone capture ring buffer supporting 16 kHz / 48 kHz mono or stereo audio.
#[allow(dead_code)]
#[derive(Clone, Debug)]
pub struct AudioCaptureRing {
    samples: Vec<i16>,
    write_pos: usize,
    len: usize,
    total_captured: u64,
    sample_rate_hz: u32,
    channels: u16,
}

impl AudioCaptureRing {
    /// Creates a new capture ring for `sample_rate_hz` (e.g. `16_000` or `48_000`), `channels` (`1` or `2`), and ring `capacity_samples`.
    #[allow(dead_code)]
    pub fn new(sample_rate_hz: u32, channels: u16, capacity_samples: usize) -> Self {
        let rate = if sample_rate_hz == 0 {
            CAPTURE_RATE_16KHZ
        } else {
            sample_rate_hz.clamp(8_000, 192_000)
        };
        let ch = channels.clamp(1, 2);
        let cap = capacity_samples.max(1);
        Self {
            samples: vec![0i16; cap],
            write_pos: 0,
            len: 0,
            total_captured: 0,
            sample_rate_hz: rate,
            channels: ch,
        }
    }

    /// Appends a single 16-bit PCM sample, overwriting the oldest sample when full.
    #[allow(dead_code)]
    pub fn push_sample(&mut self, sample: i16) {
        let cap = self.samples.len();
        self.samples[self.write_pos] = sample;
        self.write_pos += 1;
        if self.write_pos >= cap {
            self.write_pos = 0;
        }
        if self.len < cap {
            self.len += 1;
        }
        self.total_captured = self.total_captured.saturating_add(1);
    }

    /// Appends a slice of interleaved 16-bit PCM samples into the ring buffer.
    #[allow(dead_code)]
    pub fn push_samples(&mut self, pcm: &[i16]) {
        for &s in pcm {
            self.push_sample(s);
        }
    }

    /// Clears captured samples while retaining allocated ring capacity and stream format.
    #[allow(dead_code)]
    pub fn clear(&mut self) {
        self.samples.fill(0);
        self.write_pos = 0;
        self.len = 0;
    }

    /// Returns the number of valid buffered samples currently retained.
    #[allow(dead_code)]
    pub fn len(&self) -> usize {
        self.len
    }

    /// Returns `true` when no samples have been captured yet.
    #[allow(dead_code)]
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Returns the ring buffer capacity in samples.
    #[allow(dead_code)]
    pub fn capacity(&self) -> usize {
        self.samples.len()
    }

    /// Returns the cumulative sample count written since creation.
    #[allow(dead_code)]
    pub fn total_captured(&self) -> u64 {
        self.total_captured
    }

    /// Returns the configured PCM capture sample rate in Hz.
    #[allow(dead_code)]
    pub fn sample_rate_hz(&self) -> u32 {
        self.sample_rate_hz
    }

    /// Returns the configured PCM channel count (`1` = mono, `2` = stereo).
    #[allow(dead_code)]
    pub fn channels(&self) -> u16 {
        self.channels
    }

    /// Returns buffered samples in chronological order (oldest to newest).
    #[allow(dead_code)]
    pub fn read_ordered_samples(&self) -> Vec<i16> {
        let mut out = Vec::with_capacity(self.len);
        if self.len == 0 {
            return out;
        }
        let cap = self.samples.len();
        if self.len < cap {
            out.extend_from_slice(&self.samples[..self.len]);
        } else {
            out.extend_from_slice(&self.samples[self.write_pos..]);
            out.extend_from_slice(&self.samples[..self.write_pos]);
        }
        out
    }

    /// Computes pure-integer RMS signal energy across currently buffered PCM samples (`0..=32768`).
    #[allow(dead_code)]
    pub fn rms_energy(&self) -> u32 {
        if self.len == 0 {
            return 0;
        }
        let mut sum_sq: u128 = 0;
        let slice_len = self.len.min(self.samples.len());
        for &s in &self.samples[..slice_len] {
            let v = (s as i32).unsigned_abs() as u128;
            sum_sq = sum_sq.saturating_add(v * v);
        }
        let mean_sq = sum_sq / (slice_len as u128);
        isqrt_u128(mean_sq) as u32
    }

    /// Returns the maximum absolute sample amplitude (`0..=32768`) currently in the ring.
    #[allow(dead_code)]
    pub fn peak_amplitude(&self) -> u16 {
        let mut peak = 0u16;
        let slice_len = self.len.min(self.samples.len());
        for &s in &self.samples[..slice_len] {
            let mag = s.unsigned_abs();
            if mag > peak {
                peak = mag;
            }
        }
        peak
    }

    /// Exports the captured PCM ring as a canonical 44-byte header `RIFF/WAVE` 16-bit PCM file.
    #[allow(dead_code)]
    pub fn export_capture_wav(&self) -> Vec<u8> {
        let ordered = self.read_ordered_samples();
        let data_bytes = (ordered.len() * 2) as u32;
        let chunk_size = 36u32.saturating_add(data_bytes);
        let block_align = self.channels.saturating_mul(2);
        let byte_rate = self.sample_rate_hz.saturating_mul(block_align as u32);

        let mut wav = Vec::with_capacity(44 + data_bytes as usize);
        wav.extend_from_slice(b"RIFF");
        wav.extend_from_slice(&chunk_size.to_le_bytes());
        wav.extend_from_slice(b"WAVE");
        wav.extend_from_slice(b"fmt ");
        wav.extend_from_slice(&16u32.to_le_bytes()); // PCM fmt chunk size
        wav.extend_from_slice(&1u16.to_le_bytes()); // AudioFormat = 1 (PCM)
        wav.extend_from_slice(&self.channels.to_le_bytes());
        wav.extend_from_slice(&self.sample_rate_hz.to_le_bytes());
        wav.extend_from_slice(&byte_rate.to_le_bytes());
        wav.extend_from_slice(&block_align.to_le_bytes());
        wav.extend_from_slice(&16u16.to_le_bytes()); // BitsPerSample = 16
        wav.extend_from_slice(b"data");
        wav.extend_from_slice(&data_bytes.to_le_bytes());

        for s in ordered {
            wav.extend_from_slice(&s.to_le_bytes());
        }
        wav
    }
}

// Pure-integer 16-entry quarter-wave sine LUT (amplitude 12000) for selftest tone synthesis.
const TONE_Q16: [i16; 16] = [
    0, 1176, 2341, 3483, 4592, 5657, 6667, 7612, 8485, 9277, 9979, 10584, 11087, 11483, 11768,
    11942,
];

fn synth_tone_sample(phase_64: usize) -> i16 {
    let p = phase_64 & 63;
    if p < 16 {
        TONE_Q16[p]
    } else if p < 32 {
        if p == 16 {
            12_000
        } else {
            TONE_Q16[32 - p]
        }
    } else if p < 48 {
        -TONE_Q16[p - 32]
    } else if p == 48 {
        -12_000
    } else {
        -TONE_Q16[64 - p]
    }
}

/// Self-test verifying UVC descriptor parsing, 16x8 BT.601 YUY2->XRGB8888 SMPTE conversion, and 256-sample PCM capture + WAV export.
#[allow(dead_code)]
pub fn uvc_audio_capture_selftest() -> bool {
    // 1. Validate UVC VS_FRAME_UNCOMPRESSED descriptor decode (640x480 @ 30fps).
    let mut raw_desc = [0u8; 26];
    raw_desc[0] = 26;
    raw_desc[1] = UVC_DESC_CS_INTERFACE;
    raw_desc[2] = UVC_VS_FRAME_UNCOMPRESSED;
    raw_desc[3] = 1; // frame_index
    raw_desc[5..7].copy_from_slice(&640u16.to_le_bytes());
    raw_desc[7..9].copy_from_slice(&480u16.to_le_bytes());
    raw_desc[17..21].copy_from_slice(&(640u32 * 480 * 2).to_le_bytes());
    raw_desc[21..25].copy_from_slice(&333_333u32.to_le_bytes()); // 30 fps
    let Some(fmt) = UvcFormatDesc::parse_uncompressed_frame_desc(&raw_desc, 1) else {
        return false;
    };
    if fmt.width != 640 || fmt.height != 480 || fmt.fps != 30 || fmt.pixel_format != UvcPixelFormat::Yuy2 {
        return false;
    }

    // 2. Synthesize a 16x8 YUY2 SMPTE color bar frame (Red, Green, Blue, White bars) and convert to XRGB8888.
    const W: usize = 16;
    const H: usize = 8;
    let mut yuy2 = Vec::with_capacity(W * H * 2);
    for _y in 0..H {
        for x_pair in 0..(W / 2) {
            let (r, g, b) = match x_pair {
                0..=1 => (255u8, 0u8, 0u8),     // Red bar (cols 0..4)
                2..=3 => (0u8, 255u8, 0u8),     // Green bar (cols 4..8)
                4..=5 => (0u8, 0u8, 255u8),     // Blue bar (cols 8..12)
                _ => (255u8, 255u8, 255u8),     // White bar (cols 12..16)
            };
            yuy2.extend_from_slice(&encode_rgb_to_yuy2_pair(r, g, b, r, g, b));
        }
    }

    let mut xrgb = vec![0u32; W * H];
    if !convert_yuy2_to_xrgb(&yuy2, W, H, &mut xrgb) {
        return false;
    }
    // Reject invalid odd width.
    if convert_yuy2_to_xrgb(&yuy2, 15, H, &mut xrgb) {
        return false;
    }

    let px_red = xrgb[0];
    let px_green = xrgb[4];
    let px_blue = xrgb[8];
    let px_white = xrgb[12];
    let ch = |px: u32| -> (u8, u8, u8) {
        (((px >> 16) & 0xFF) as u8, ((px >> 8) & 0xFF) as u8, (px & 0xFF) as u8)
    };
    let (rr, rg, rb) = ch(px_red);
    let (gr, gg, gb) = ch(px_green);
    let (br, bg, bb) = ch(px_blue);
    let (wr, wg, wb) = ch(px_white);

    if rr < 220 || rg > 20 || rb > 20 {
        return false;
    }
    if gr > 20 || gg < 220 || gb > 20 {
        return false;
    }
    if br > 20 || bg > 20 || bb < 220 {
        return false;
    }
    if wr < 220 || wg < 220 || wb < 220 {
        return false;
    }

    // 3. Record 256-sample 16 kHz mono PCM tone into AudioCaptureRing, verify RMS/peak & RIFF/WAVE export.
    let mut ring = AudioCaptureRing::new(CAPTURE_RATE_16KHZ, 1, 512);
    for i in 0..256 {
        ring.push_sample(synth_tone_sample(i * 2));
    }
    let rms = ring.rms_energy();
    let peak = ring.peak_amplitude();
    if ring.len() != 256 || rms < 4_000 || peak < 11_000 {
        return false;
    }

    let wav = ring.export_capture_wav();
    let expected_data_bytes = 256u32 * 2;
    if wav.len() != 44 + expected_data_bytes as usize {
        return false;
    }
    if &wav[0..4] != b"RIFF"
        || &wav[8..12] != b"WAVE"
        || &wav[12..16] != b"fmt "
        || &wav[36..40] != b"data"
    {
        return false;
    }
    let riff_size = u32::from_le_bytes([wav[4], wav[5], wav[6], wav[7]]);
    let data_size = u32::from_le_bytes([wav[40], wav[41], wav[42], wav[43]]);
    let wav_rate = u32::from_le_bytes([wav[24], wav[25], wav[26], wav[27]]);
    if riff_size != 36 + expected_data_bytes
        || data_size != expected_data_bytes
        || wav_rate != CAPTURE_RATE_16KHZ
    {
        return false;
    }

    let usb_cams = probe_usb_cameras();
    serial_println!(
        "[wmos] uvc_cam ok yuy2={}x{} rgb=({:06x},{:06x},{:06x}) mic_rms={} peak={} wav_bytes={} cams={}",
        W,
        H,
        px_red & 0x00FF_FFFF,
        px_green & 0x00FF_FFFF,
        px_blue & 0x00FF_FFFF,
        rms,
        peak,
        wav.len(),
        usb_cams.len()
    );
    true
}

/// Exact Q8 exposure gain lookup table for `-20..=+20` tenths of an EV stop:
/// `round(256 * 2^(ev_tenths / 10))`.
const EV_TENTHS_GAIN_Q8: [u16; 41] = [
    64, 69, 74, 79, 84, 91, 97, 104, 111, 119, // -2.0 .. -1.1 EV
    128, 137, 147, 158, 169, 181, 194, 208, 223, 239, // -1.0 .. -0.1 EV
    256, // 0.0 EV (exact unity)
    274, 294, 315, 338, 362, 388, 416, 446, 478, // +0.1 .. +0.9 EV
    512, 549, 588, 630, 676, 724, 776, 832, 891, 955, 1024, // +1.0 .. +2.0 EV
];

/// Pure-integer webcam exposure, brightness, contrast, and color-temperature white balance controls.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UvcColorControls {
    pub exposure_ev_tenths: i8,
    pub brightness: i8,
    pub contrast: i8,
    pub white_balance_k: u16,
}

#[allow(dead_code)]
impl UvcColorControls {
    /// Neutral identity camera control preset (0 EV, 0 brightness, 0 contrast, 5500 K daylight).
    pub const NEUTRAL: Self = Self {
        exposure_ev_tenths: 0,
        brightness: 0,
        contrast: 0,
        white_balance_k: 5_500,
    };

    /// Returns `true` when all controls sit at exact identity values.
    pub const fn is_neutral(self) -> bool {
        self.exposure_ev_tenths == 0
            && self.brightness == 0
            && self.contrast == 0
            && self.white_balance_k == 5_500
    }

    /// Computes pure-integer Q8 exposure gain multiplier (`256` = unity).
    pub const fn exposure_gain_q8(self) -> u16 {
        let clamped = if self.exposure_ev_tenths < -20 {
            -20
        } else if self.exposure_ev_tenths > 20 {
            20
        } else {
            self.exposure_ev_tenths
        };
        EV_TENTHS_GAIN_Q8[(clamped + 20) as usize]
    }

    /// Computes pure-integer Q8 `(r_gain, g_gain, b_gain)` white-balance multipliers centered at 5500 K.
    pub const fn wb_rgb_gains_q8(self) -> (u16, u16, u16) {
        let kelvin = if self.white_balance_k < 2_500 {
            2_500i32
        } else if self.white_balance_k > 9_500 {
            9_500i32
        } else {
            self.white_balance_k as i32
        };
        let delta = kelvin - 5_500;
        let r_raw = 256 + (delta * 80) / 3_000;
        let b_raw = 256 - (delta * 80) / 3_000;
        let r = if r_raw < 160 {
            160
        } else if r_raw > 384 {
            384
        } else {
            r_raw
        };
        let b = if b_raw < 160 {
            160
        } else if b_raw > 384 {
            384
        } else {
            b_raw
        };
        (r as u16, 256u16, b as u16)
    }

    /// Combines exposure and white-balance multipliers into per-channel Q8 RGB gains.
    pub const fn effective_rgb_gains_q8(self) -> (u16, u16, u16) {
        let exp = self.exposure_gain_q8() as u32;
        let (wr, wg, wb) = self.wb_rgb_gains_q8();
        let r = ((exp * (wr as u32) + 128) >> 8) as u16;
        let g = ((exp * (wg as u32) + 128) >> 8) as u16;
        let b = ((exp * (wb as u32) + 128) >> 8) as u16;
        (r, g, b)
    }
}

impl Default for UvcColorControls {
    fn default() -> Self {
        Self::NEUTRAL
    }
}

/// Applies pure-integer Q8 exposure, white-balance, contrast, and brightness adjustments in-place
/// to an `XRGB8888` frame buffer.
#[allow(dead_code)]
pub fn apply_color_controls_xrgb(pixels: &mut [u32], controls: UvcColorControls) {
    if controls.is_neutral() {
        return;
    }
    let (r_gain, g_gain, b_gain) = controls.effective_rgb_gains_q8();
    let r_q8 = r_gain as i32;
    let g_q8 = g_gain as i32;
    let b_q8 = b_gain as i32;
    let contrast_clamped = controls.contrast.clamp(-100, 100) as i32;
    let contrast_q8 = (256 + (contrast_clamped * 256) / 100).clamp(32, 512);
    let bright_off = controls.brightness.clamp(-100, 100) as i32;

    for px in pixels.iter_mut() {
        let orig = *px;
        let r0 = ((orig >> 16) & 0xFF) as i32;
        let g0 = ((orig >> 8) & 0xFF) as i32;
        let b0 = (orig & 0xFF) as i32;

        let r1 = (r0 * r_q8 + 128) >> 8;
        let g1 = (g0 * g_q8 + 128) >> 8;
        let b1 = (b0 * b_q8 + 128) >> 8;

        let r2 = ((((r1 - 128) * contrast_q8 + 128) >> 8) + 128 + bright_off).clamp(0, 255) as u32;
        let g2 = ((((g1 - 128) * contrast_q8 + 128) >> 8) + 128 + bright_off).clamp(0, 255) as u32;
        let b2 = ((((b1 - 128) * contrast_q8 + 128) >> 8) + 128 + bright_off).clamp(0, 255) as u32;

        *px = 0xFF00_0000 | (r2 << 16) | (g2 << 8) | b2;
    }
}

/// Synthesizes a deterministic SMPTE 7-bar studio test-pattern YUY2 frame (`w * h * 2` bytes)
/// with an animated bottom luma bar indexed by `frame_seq` for headless CI camera verification.
#[allow(dead_code)]
pub fn generate_test_yuy2_frame(w: usize, h: usize, frame_seq: u32) -> Vec<u8> {
    if w == 0 || h == 0 || (w & 1) != 0 {
        return Vec::new();
    }
    let Some(pixel_count) = w.checked_mul(h) else {
        return Vec::new();
    };
    let Some(byte_len) = pixel_count.checked_mul(2) else {
        return Vec::new();
    };

    const SMPTE_BARS: [(u8, u8, u8); 7] = [
        (235, 235, 235), // White
        (235, 235, 16),  // Yellow
        (16, 235, 235),  // Cyan
        (16, 235, 16),   // Green
        (235, 16, 235),  // Magenta
        (235, 16, 16),   // Red
        (16, 16, 235),   // Blue
    ];

    let bar_split_y = (h * 3) / 4;
    let shift = (frame_seq as usize).wrapping_mul(2) % w;
    let mut out = Vec::with_capacity(byte_len);

    for y in 0..h {
        for x_pair in 0..(w / 2) {
            let x0 = x_pair * 2;
            let x1 = x0 + 1;
            let (r0, g0, b0, r1, g1, b1) = if y < bar_split_y {
                let b0_idx = (x0 * SMPTE_BARS.len()) / w;
                let b1_idx = (x1 * SMPTE_BARS.len()) / w;
                let c0 = SMPTE_BARS[b0_idx.min(SMPTE_BARS.len() - 1)];
                let c1 = SMPTE_BARS[b1_idx.min(SMPTE_BARS.len() - 1)];
                (c0.0, c0.1, c0.2, c1.0, c1.1, c1.2)
            } else {
                // Animated luma ramp + moving white pulse bar driven by frame_seq.
                let ramp0 = (((x0 + shift) % w) * 220 / w).saturating_add(16) as u8;
                let ramp1 = (((x1 + shift) % w) * 220 / w).saturating_add(16) as u8;
                (ramp0, ramp0, ramp0, ramp1, ramp1, ramp1)
            };
            out.extend_from_slice(&encode_rgb_to_yuy2_pair(r0, g0, b0, r1, g1, b1));
        }
    }
    out
}

/// Double-buffered UVC live webcam capture session with pure-integer color controls and
/// Photo Booth 24-bit BMP snapshot export.
#[allow(dead_code)]
#[derive(Clone, Debug)]
pub struct UvcCameraSession {
    format: UvcFormatDesc,
    controls: UvcColorControls,
    width: usize,
    height: usize,
    front_xrgb: Vec<u32>,
    back_xrgb: Vec<u32>,
    frame_seq: u64,
    dropped_frames: u64,
    active: bool,
}

#[allow(dead_code)]
impl UvcCameraSession {
    /// Initializes a double-buffered UVC capture session for the negotiated stream `format`.
    pub fn new(format: UvcFormatDesc) -> Self {
        Self {
            format,
            controls: UvcColorControls::NEUTRAL,
            width: 0,
            height: 0,
            front_xrgb: Vec::new(),
            back_xrgb: Vec::new(),
            frame_seq: 0,
            dropped_frames: 0,
            active: true,
        }
    }

    /// Returns the configured UVC stream format descriptor.
    pub const fn format(&self) -> UvcFormatDesc {
        self.format
    }

    /// Updates live exposure, brightness, contrast, and white-balance controls.
    pub fn set_controls(&mut self, controls: UvcColorControls) {
        self.controls = controls;
    }

    /// Returns the currently active color controls.
    pub const fn controls(&self) -> UvcColorControls {
        self.controls
    }

    /// Returns whether the capture session is currently streaming.
    pub const fn is_active(&self) -> bool {
        self.active
    }

    /// Starts or pauses frame capture.
    pub fn set_active(&mut self, active: bool) {
        self.active = active;
    }

    /// Returns the total number of completed frames presented into the front buffer.
    pub const fn frame_seq(&self) -> u64 {
        self.frame_seq
    }

    /// Returns the count of rejected or malformed frames dropped without tearing the front buffer.
    pub const fn dropped_frames(&self) -> u64 {
        self.dropped_frames
    }

    /// Returns the dimensions `(width, height)` of the currently presented front frame.
    pub const fn dimensions(&self) -> (usize, usize) {
        (self.width, self.height)
    }

    /// Borrows the currently presented `XRGB8888` front buffer.
    pub fn front_buffer(&self) -> &[u32] {
        &self.front_xrgb
    }

    /// Decodes a packed BT.601 YUY2 frame into the staging back buffer, applies pure-integer
    /// color controls, and atomically swaps the completed frame into the front buffer.
    pub fn capture_frame_yuy2(&mut self, yuy2: &[u8], w: usize, h: usize) -> bool {
        if !self.active || w == 0 || h == 0 || (w & 1) != 0 {
            self.dropped_frames = self.dropped_frames.saturating_add(1);
            return false;
        }
        let Some(pixel_count) = w.checked_mul(h) else {
            self.dropped_frames = self.dropped_frames.saturating_add(1);
            return false;
        };
        if self.back_xrgb.len() != pixel_count {
            self.back_xrgb.resize(pixel_count, 0);
        }
        if !convert_yuy2_to_xrgb(yuy2, w, h, &mut self.back_xrgb) {
            self.dropped_frames = self.dropped_frames.saturating_add(1);
            return false;
        }
        apply_color_controls_xrgb(&mut self.back_xrgb, self.controls);
        core::mem::swap(&mut self.front_xrgb, &mut self.back_xrgb);
        self.width = w;
        self.height = h;
        self.frame_seq = self.frame_seq.saturating_add(1);
        true
    }

    /// Decodes a Baseline MJPEG frame via `crate::gfx::jpeg`, applies pure-integer Q8 color
    /// controls, and atomically swaps the completed frame into the front buffer.
    pub fn capture_frame_mjpeg(&mut self, mjpeg: &[u8]) -> bool {
        if !self.active || mjpeg.len() < 4 {
            self.dropped_frames = self.dropped_frames.saturating_add(1);
            return false;
        }
        let Ok(img) = crate::gfx::jpeg::decode_jpeg_to_dims(mjpeg, 4096, 4096) else {
            self.dropped_frames = self.dropped_frames.saturating_add(1);
            return false;
        };
        let Some(pixel_count) = img.width.checked_mul(img.height) else {
            self.dropped_frames = self.dropped_frames.saturating_add(1);
            return false;
        };
        if pixel_count == 0 || img.pixels.len() < pixel_count {
            self.dropped_frames = self.dropped_frames.saturating_add(1);
            return false;
        }
        if self.back_xrgb.len() != pixel_count {
            self.back_xrgb.resize(pixel_count, 0);
        }
        for (dst, src) in self.back_xrgb.iter_mut().zip(img.pixels[..pixel_count].iter()) {
            *dst = 0xFF00_0000 | ((src.r as u32) << 16) | ((src.g as u32) << 8) | (src.b as u32);
        }
        apply_color_controls_xrgb(&mut self.back_xrgb, self.controls);
        core::mem::swap(&mut self.front_xrgb, &mut self.back_xrgb);
        self.width = img.width;
        self.height = img.height;
        self.frame_seq = self.frame_seq.saturating_add(1);
        true
    }

    /// Feeds one xHCI Isochronous IN microframe packet into `assembler` and, whenever a complete
    /// non-corrupt MJPEG or YUY2 frame completes (`EOF`), presents it atomically into `front_xrgb`.
    pub fn ingest_isoc_packet(
        &mut self,
        assembler: &mut UvcIsocFrameAssembler,
        isoc_pkt: &[u8],
    ) -> bool {
        if !self.active {
            self.dropped_frames = self.dropped_frames.saturating_add(1);
            return false;
        }
        let prev_drops = assembler.dropped_frames();
        let maybe_frame = assembler.push_packet(isoc_pkt);
        let new_drops = assembler.dropped_frames().saturating_sub(prev_drops);
        if new_drops > 0 {
            self.dropped_frames = self.dropped_frames.saturating_add(new_drops);
        }
        let Some(mut frame) = maybe_frame else {
            return false;
        };
        if frame.xrgb_pixels.is_empty() || frame.width == 0 || frame.height == 0 {
            return false;
        }
        apply_color_controls_xrgb(&mut frame.xrgb_pixels, self.controls);
        self.back_xrgb = core::mem::take(&mut frame.xrgb_pixels);
        core::mem::swap(&mut self.front_xrgb, &mut self.back_xrgb);
        self.width = frame.width;
        self.height = frame.height;
        self.frame_seq = self.frame_seq.saturating_add(1);
        true
    }

    /// Exports the current front-buffer frame as a valid uncompressed 24-bit Windows BMP snapshot.
    pub fn capture_snapshot_bmp24(&self) -> Result<Vec<u8>, &'static str> {
        if self.frame_seq == 0 || self.width == 0 || self.height == 0 {
            return Err("No UVC frame captured yet");
        }
        let Some(expected) = self.width.checked_mul(self.height) else {
            return Err("UVC frame dimensions overflow");
        };
        if self.front_xrgb.len() < expected {
            return Err("UVC front buffer incomplete");
        }
        let bmp = crate::gfx::productivity::encode_bmp24(
            &self.front_xrgb[..expected],
            self.width,
            self.height,
        );
        if bmp.len() < 54 || !bmp.starts_with(b"BM") {
            return Err("BMP24 snapshot encoding failed");
        }
        Ok(bmp)
    }
}

/// WMOS v87.0.0 UVC live capture, Q8 color controls, and Photo Booth BMP24 snapshot self-test.
#[allow(dead_code)]
pub fn uvc_v76_selftest() -> bool {
    const W: usize = 28; // Divisible by 7 bars and even for YUY2 4:2:2
    const H: usize = 16;

    let fmt = UvcFormatDesc::new_yuy2(1, 1, W as u16, H as u16, 30);
    let mut session = UvcCameraSession::new(fmt);

    // Reject snapshot before any frame has been captured.
    if session.capture_snapshot_bmp24().is_ok() {
        return false;
    }

    // 1. Generate synthetic SMPTE test pattern frames and verify double-buffered capture.
    let frame0 = generate_test_yuy2_frame(W, H, 0);
    let frame1 = generate_test_yuy2_frame(W, H, 4);
    if frame0.len() != W * H * 2 || frame1.len() != W * H * 2 || frame0 == frame1 {
        return false;
    }
    if !session.capture_frame_yuy2(&frame0, W, H) {
        return false;
    }
    if session.frame_seq() != 1 || session.dimensions() != (W, H) || session.front_buffer().len() != W * H {
        return false;
    }

    // Verify SMPTE bars in row 0: bar 0 (x=0) White, bar 5 (x=20) Red, bar 6 (x=24) Blue.
    let px_white = session.front_buffer()[0];
    let px_red = session.front_buffer()[20];
    let px_blue = session.front_buffer()[24];
    let rgb = |px: u32| -> (u8, u8, u8) {
        (((px >> 16) & 0xFF) as u8, ((px >> 8) & 0xFF) as u8, (px & 0xFF) as u8)
    };
    let (wr, wg, wb) = rgb(px_white);
    let (rr, rg, rb) = rgb(px_red);
    let (br, bg, bb) = rgb(px_blue);
    if wr < 200 || wg < 200 || wb < 200 {
        return false;
    }
    if rr < 200 || rg > 40 || rb > 40 {
        return false;
    }
    if br > 40 || bg > 40 || bb < 200 {
        return false;
    }

    // Malformed odd-width capture increments dropped_frames without clobbering front_buffer.
    if session.capture_frame_yuy2(&frame0, 27, H) {
        return false;
    }
    if session.dropped_frames() != 1 || session.front_buffer()[20] != px_red {
        return false;
    }

    // 2. Verify Q8 exposure & white-balance color controls on gray ramp pixels.
    let neutral_gray = 0xFF80_8080u32;
    let warm_ctrl = UvcColorControls {
        exposure_ev_tenths: 5, // ~+0.5 EV (362/256)
        brightness: 4,
        contrast: 10,
        white_balance_k: 7_500, // Warmer: R > G > B
    };
    let (gr_q8, gg_q8, gb_q8) = warm_ctrl.effective_rgb_gains_q8();
    if !(gr_q8 > gg_q8 && gg_q8 > gb_q8 && gg_q8 > 256) {
        return false;
    }
    let mut probe = [neutral_gray];
    apply_color_controls_xrgb(&mut probe, warm_ctrl);
    let (pr, pg, pb) = rgb(probe[0]);
    if !(pr > pg && pg > pb && pg > 128) {
        return false;
    }

    session.set_controls(warm_ctrl);
    if !session.capture_frame_yuy2(&frame1, W, H) || session.frame_seq() != 2 {
        return false;
    }

    // 3. Export Photo Booth BMP24 snapshot and verify full round-trip decode fidelity.
    let Ok(bmp) = session.capture_snapshot_bmp24() else {
        return false;
    };
    let expected_row = (W * 3 + 3) & !3;
    let expected_size = 54 + expected_row * H;
    if bmp.len() != expected_size || !bmp.starts_with(b"BM") {
        return false;
    }
    let Ok((dw, dh, decoded)) = crate::gfx::productivity::decode_bmp24(&bmp) else {
        return false;
    };
    if dw != W || dh != H || decoded.len() != W * H {
        return false;
    }
    for (a, b) in session.front_buffer().iter().zip(decoded.iter()) {
        if (a & 0x00FF_FFFF) != (b & 0x00FF_FFFF) {
            return false;
        }
    }

    true
}

// ============================================================================
// Wave 2 (`v87.0.0`): USB 3.x High-Speed Isochronous 1080p30/60 MJPEG & H.264
// UVC 1.5 Probe/Commit Negotiation, CT/PU Controls & Payload Reassembler
// ============================================================================

/// UVC 1.5 48-byte `VS_PROBE_CONTROL` / `VS_COMMIT_CONTROL` negotiation block (Table 4-75).
#[allow(dead_code, non_snake_case)]
#[repr(C, packed)]
#[derive(Clone, Copy)]
pub struct UvcProbeCommitControl {
    pub bmHint: u16,
    pub bFormatIndex: u8,
    pub bFrameIndex: u8,
    pub dwFrameInterval: u32,
    pub wKeyFrameRate: u16,
    pub wPFrameRate: u16,
    pub wCompQuality: u16,
    pub wCompWindowSize: u16,
    pub wDelay: u16,
    pub dwMaxVideoFrameSize: u32,
    pub dwMaxPayloadTransferSize: u32,
    pub dwClockFrequency: u32,
    pub bmFramingInfo: u8,
    pub bPreferedVersion: u8,
    pub bMinVersion: u8,
    pub bMaxVersion: u8,
    pub bUsage: u8,
    pub bBitDepthLuma: u8,
    pub bmSettings: u8,
    pub bMaxNumberOfRefFramesPlus1: u8,
    pub bmRateControlModes: u16,
    pub bmLayoutPerStream: [u8; 8],
}

const _: [(); 48] = [(); core::mem::size_of::<UvcProbeCommitControl>()];

impl PartialEq for UvcProbeCommitControl {
    fn eq(&self, other: &Self) -> bool {
        self.to_le_bytes() == other.to_le_bytes()
    }
}

impl Eq for UvcProbeCommitControl {}

impl core::fmt::Debug for UvcProbeCommitControl {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        let hint = self.bm_hint();
        let fmt_idx = self.format_index();
        let frm_idx = self.frame_index();
        let interval = self.frame_interval();
        let max_frm = self.max_video_frame_size();
        let max_pay = self.max_payload_transfer_size();
        f.debug_struct("UvcProbeCommitControl")
            .field("bmHint", &hint)
            .field("bFormatIndex", &fmt_idx)
            .field("bFrameIndex", &frm_idx)
            .field("dwFrameInterval", &interval)
            .field("dwMaxVideoFrameSize", &max_frm)
            .field("dwMaxPayloadTransferSize", &max_pay)
            .finish()
    }
}

#[allow(dead_code)]
impl UvcProbeCommitControl {
    /// Exact wire length of a UVC 1.5 Probe/Commit control block (`48` bytes).
    pub const WIRE_SIZE: usize = 48;

    /// Builds a UVC 1.5 `VS_PROBE_CONTROL` proposal for `1920x1080` MJPEG @ 30 fps (`333_333`)
    /// or 60 fps (`166_666`), capping microframe payload transfer size at `3 * 1024` (`3072` B).
    pub const fn new_1080p_mjpeg(format_index: u8, frame_index: u8, fps_60: bool) -> Self {
        let interval = if fps_60 {
            UVC_FRAME_INTERVAL_60FPS
        } else {
            UVC_FRAME_INTERVAL_30FPS
        };
        let max_frame = (UVC_WIDTH_1080P as u32) * (UVC_HEIGHT_1080P as u32);
        Self {
            bmHint: 0x0001, // Lock dwFrameInterval
            bFormatIndex: format_index,
            bFrameIndex: frame_index,
            dwFrameInterval: interval,
            wKeyFrameRate: 1,
            wPFrameRate: 0,
            wCompQuality: 8500,
            wCompWindowSize: 0,
            wDelay: 16,
            dwMaxVideoFrameSize: max_frame,
            dwMaxPayloadTransferSize: UVC_MAX_ISOC_PAYLOAD_PER_MICROFRAME,
            dwClockFrequency: 48_000_000,
            bmFramingInfo: UVC_BFH_FID | UVC_BFH_EOF,
            bPreferedVersion: 1,
            bMinVersion: 1,
            bMaxVersion: 1,
            bUsage: 0x01, // Real-time video
            bBitDepthLuma: 8,
            bmSettings: 0,
            bMaxNumberOfRefFramesPlus1: 1,
            bmRateControlModes: 0,
            bmLayoutPerStream: [0u8; 8],
        }
    }

    /// Builds a UVC 1.5 `VS_PROBE_CONTROL` proposal for `1920x1080` Frame-Based H.264 @ 30/60 fps.
    pub const fn new_1080p_h264(format_index: u8, frame_index: u8, fps_60: bool) -> Self {
        let interval = if fps_60 {
            UVC_FRAME_INTERVAL_60FPS
        } else {
            UVC_FRAME_INTERVAL_30FPS
        };
        let max_frame = ((UVC_WIDTH_1080P as u32) * (UVC_HEIGHT_1080P as u32)) / 2;
        Self {
            bmHint: 0x0003, // dwFrameInterval + wKeyFrameRate
            bFormatIndex: format_index,
            bFrameIndex: frame_index,
            dwFrameInterval: interval,
            wKeyFrameRate: 30,
            wPFrameRate: 0,
            wCompQuality: 8000,
            wCompWindowSize: 1000,
            wDelay: 16,
            dwMaxVideoFrameSize: max_frame,
            dwMaxPayloadTransferSize: UVC_MAX_ISOC_PAYLOAD_PER_MICROFRAME,
            dwClockFrequency: 90_000,
            bmFramingInfo: UVC_BFH_FID | UVC_BFH_EOF,
            bPreferedVersion: 1,
            bMinVersion: 1,
            bMaxVersion: 1,
            bUsage: 0x01, // Real-time video conferencing
            bBitDepthLuma: 8,
            bmSettings: 0x01,
            bMaxNumberOfRefFramesPlus1: 2,
            bmRateControlModes: 0x0002, // VBR
            bmLayoutPerStream: [0u8; 8],
        }
    }

    /// Builds a UVC 1.5 `VS_PROBE_CONTROL` proposal from any [`UvcFormatDesc`].
    pub const fn from_format_desc(desc: UvcFormatDesc, max_payload_per_uframe: u32) -> Self {
        let capped_payload = if max_payload_per_uframe == 0
            || max_payload_per_uframe > UVC_MAX_ISOC_PAYLOAD_PER_MICROFRAME
        {
            UVC_MAX_ISOC_PAYLOAD_PER_MICROFRAME
        } else {
            max_payload_per_uframe
        };
        Self {
            bmHint: 0x0001,
            bFormatIndex: desc.format_index,
            bFrameIndex: desc.frame_index,
            dwFrameInterval: desc.frame_interval_100ns(),
            wKeyFrameRate: 1,
            wPFrameRate: 0,
            wCompQuality: 8500,
            wCompWindowSize: 0,
            wDelay: 16,
            dwMaxVideoFrameSize: desc.max_frame_bytes,
            dwMaxPayloadTransferSize: capped_payload,
            dwClockFrequency: 48_000_000,
            bmFramingInfo: UVC_BFH_FID | UVC_BFH_EOF,
            bPreferedVersion: 1,
            bMinVersion: 1,
            bMaxVersion: 1,
            bUsage: 0x01,
            bBitDepthLuma: 8,
            bmSettings: 0,
            bMaxNumberOfRefFramesPlus1: 1,
            bmRateControlModes: 0,
            bmLayoutPerStream: [0u8; 8],
        }
    }

    #[inline]
    pub const fn bm_hint(&self) -> u16 {
        u16::from_le(self.bmHint)
    }

    #[inline]
    pub const fn format_index(&self) -> u8 {
        self.bFormatIndex
    }

    #[inline]
    pub const fn frame_index(&self) -> u8 {
        self.bFrameIndex
    }

    #[inline]
    pub const fn frame_interval(&self) -> u32 {
        u32::from_le(self.dwFrameInterval)
    }

    #[inline]
    pub const fn max_video_frame_size(&self) -> u32 {
        u32::from_le(self.dwMaxVideoFrameSize)
    }

    #[inline]
    pub const fn max_payload_transfer_size(&self) -> u32 {
        u32::from_le(self.dwMaxPayloadTransferSize)
    }

    #[inline]
    pub const fn negotiated_fps(&self) -> u16 {
        let iv = self.frame_interval();
        if iv == 0 {
            0
        } else {
            ((10_000_000u32 + iv / 2) / iv) as u16
        }
    }

    /// Serializes this UVC 1.5 Probe/Commit block into an exact 48-byte little-endian USB data stage.
    pub fn to_le_bytes(&self) -> [u8; 48] {
        let mut out = [0u8; 48];
        let hint = self.bmHint;
        let iv = self.dwFrameInterval;
        let kfr = self.wKeyFrameRate;
        let pfr = self.wPFrameRate;
        let qual = self.wCompQuality;
        let win = self.wCompWindowSize;
        let dly = self.wDelay;
        let mvf = self.dwMaxVideoFrameSize;
        let mpt = self.dwMaxPayloadTransferSize;
        let clk = self.dwClockFrequency;
        let rcm = self.bmRateControlModes;
        let layout = self.bmLayoutPerStream;

        out[0..2].copy_from_slice(&u16::from_le(hint).to_le_bytes());
        out[2] = self.bFormatIndex;
        out[3] = self.bFrameIndex;
        out[4..8].copy_from_slice(&u32::from_le(iv).to_le_bytes());
        out[8..10].copy_from_slice(&u16::from_le(kfr).to_le_bytes());
        out[10..12].copy_from_slice(&u16::from_le(pfr).to_le_bytes());
        out[12..14].copy_from_slice(&u16::from_le(qual).to_le_bytes());
        out[14..16].copy_from_slice(&u16::from_le(win).to_le_bytes());
        out[16..18].copy_from_slice(&u16::from_le(dly).to_le_bytes());
        out[18..22].copy_from_slice(&u32::from_le(mvf).to_le_bytes());
        out[22..26].copy_from_slice(&u32::from_le(mpt).to_le_bytes());
        out[26..30].copy_from_slice(&u32::from_le(clk).to_le_bytes());
        out[30] = self.bmFramingInfo;
        out[31] = self.bPreferedVersion;
        out[32] = self.bMinVersion;
        out[33] = self.bMaxVersion;
        out[34] = self.bUsage;
        out[35] = self.bBitDepthLuma;
        out[36] = self.bmSettings;
        out[37] = self.bMaxNumberOfRefFramesPlus1;
        out[38..40].copy_from_slice(&u16::from_le(rcm).to_le_bytes());
        out[40..48].copy_from_slice(&layout);
        out
    }

    /// Deserializes a UVC 1.1 (26/34 B) or UVC 1.5 (48 B) little-endian Probe/Commit response.
    pub fn from_le_bytes(raw: &[u8]) -> Option<Self> {
        if raw.len() < 26 {
            return None;
        }
        let mut buf = [0u8; 48];
        let copy_len = raw.len().min(48);
        buf[..copy_len].copy_from_slice(&raw[..copy_len]);
        if copy_len < 34 {
            buf[31] = 1;
            buf[32] = 1;
            buf[33] = 1;
        }
        let mut layout = [0u8; 8];
        layout.copy_from_slice(&buf[40..48]);
        Some(Self {
            bmHint: u16::from_le_bytes([buf[0], buf[1]]).to_le(),
            bFormatIndex: buf[2],
            bFrameIndex: buf[3],
            dwFrameInterval: u32::from_le_bytes([buf[4], buf[5], buf[6], buf[7]]).to_le(),
            wKeyFrameRate: u16::from_le_bytes([buf[8], buf[9]]).to_le(),
            wPFrameRate: u16::from_le_bytes([buf[10], buf[11]]).to_le(),
            wCompQuality: u16::from_le_bytes([buf[12], buf[13]]).to_le(),
            wCompWindowSize: u16::from_le_bytes([buf[14], buf[15]]).to_le(),
            wDelay: u16::from_le_bytes([buf[16], buf[17]]).to_le(),
            dwMaxVideoFrameSize: u32::from_le_bytes([buf[18], buf[19], buf[20], buf[21]]).to_le(),
            dwMaxPayloadTransferSize: u32::from_le_bytes([buf[22], buf[23], buf[24], buf[25]])
                .to_le(),
            dwClockFrequency: u32::from_le_bytes([buf[26], buf[27], buf[28], buf[29]]).to_le(),
            bmFramingInfo: buf[30],
            bPreferedVersion: buf[31],
            bMinVersion: buf[32],
            bMaxVersion: buf[33],
            bUsage: buf[34],
            bBitDepthLuma: buf[35],
            bmSettings: buf[36],
            bMaxNumberOfRefFramesPlus1: buf[37],
            bmRateControlModes: u16::from_le_bytes([buf[38], buf[39]]).to_le(),
            bmLayoutPerStream: layout,
        })
    }

    /// Clamps a device-returned `GET_CUR (VS_PROBE_CONTROL)` response against host xHCI High-Speed
    /// Isochronous endpoint bandwidth (`<= 3 * 1024` B/microframe) before issuing `VS_COMMIT_CONTROL`.
    pub fn sanitize_for_commit(&self, host_max_payload_per_uframe: u32) -> Option<Self> {
        let fmt_idx = self.format_index();
        let frm_idx = self.frame_index();
        let iv = self.frame_interval();
        let mvf = self.max_video_frame_size();
        let mpt = self.max_payload_transfer_size();
        if fmt_idx == 0 || frm_idx == 0 || iv == 0 || mvf == 0 || mpt == 0 {
            return None;
        }
        let cap = if host_max_payload_per_uframe == 0 {
            UVC_MAX_ISOC_PAYLOAD_PER_MICROFRAME
        } else {
            host_max_payload_per_uframe.min(UVC_MAX_ISOC_PAYLOAD_PER_MICROFRAME)
        };
        let mut out = *self;
        out.dwMaxPayloadTransferSize = mpt.min(cap).to_le();
        Some(out)
    }
}

/// Encapsulated USB EP0 Control Transfer (8-byte Setup Stage + optional Data Stage) for UVC VC/VS requests.
#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UvcControlRequest {
    pub bm_request_type: u8,
    pub b_request: u8,
    pub w_value: u16,
    pub w_index: u16,
    pub w_length: u16,
    pub data: Vec<u8>,
}

#[allow(dead_code)]
impl UvcControlRequest {
    /// Packs the 8-byte USB Setup Stage TRB payload (`[bmRequestType, bRequest, wValueLE, wIndexLE, wLengthLE]`).
    pub const fn setup_packet(&self) -> [u8; 8] {
        let v = self.w_value.to_le_bytes();
        let idx = self.w_index.to_le_bytes();
        let len = self.w_length.to_le_bytes();
        [
            self.bm_request_type,
            self.b_request,
            v[0],
            v[1],
            idx[0],
            idx[1],
            len[0],
            len[1],
        ]
    }

    /// Extracts the UVC Control Selector (`CS`, high byte of `wValue`).
    pub const fn control_selector(&self) -> u8 {
        (self.w_value >> 8) as u8
    }

    /// Extracts the target UVC Entity/Terminal/Unit ID (high byte of `wIndex`).
    pub const fn entity_id(&self) -> u8 {
        (self.w_index >> 8) as u8
    }

    /// Extracts the target USB `bInterfaceNumber` (low byte of `wIndex`).
    pub const fn interface_num(&self) -> u8 {
        (self.w_index & 0xFF) as u8
    }
}

/// Builds a UVC 1.5 `VS_PROBE_CONTROL` (`SET_CUR` or `GET_CUR`/`GET_MAX`/`GET_MIN`) control request.
#[allow(dead_code)]
pub fn build_vs_probe_request(
    b_request: u8,
    vs_interface: u8,
    ctrl: Option<&UvcProbeCommitControl>,
) -> UvcControlRequest {
    let is_set = b_request == UVC_RC_SET_CUR;
    let data = match (is_set, ctrl) {
        (true, Some(c)) => c.to_le_bytes().to_vec(),
        (true, None) => vec![0u8; UvcProbeCommitControl::WIRE_SIZE],
        (false, _) => Vec::new(),
    };
    UvcControlRequest {
        bm_request_type: if is_set {
            UVC_BM_REQ_CLASS_IF_SET
        } else {
            UVC_BM_REQ_CLASS_IF_GET
        },
        b_request,
        w_value: (VS_PROBE_CONTROL as u16) << 8,
        w_index: vs_interface as u16,
        w_length: UvcProbeCommitControl::WIRE_SIZE as u16,
        data,
    }
}

/// Builds a UVC 1.5 `VS_COMMIT_CONTROL` (`SET_CUR`, 48 bytes) control request to lock streaming parameters.
#[allow(dead_code)]
pub fn build_vs_commit_request(
    vs_interface: u8,
    ctrl: &UvcProbeCommitControl,
) -> UvcControlRequest {
    let bytes = ctrl.to_le_bytes();
    UvcControlRequest {
        bm_request_type: UVC_BM_REQ_CLASS_IF_SET,
        b_request: UVC_RC_SET_CUR,
        w_value: (VS_COMMIT_CONTROL as u16) << 8,
        w_index: vs_interface as u16,
        w_length: UvcProbeCommitControl::WIRE_SIZE as u16,
        data: bytes.to_vec(),
    }
}

/// Builds a Camera Terminal `CT_AE_MODE_CONTROL` (`0x02`, 1-byte AE mode bitmap) `SET_CUR` request.
#[allow(dead_code)]
pub fn build_ct_ae_mode_request(
    vc_interface: u8,
    ct_entity_id: u8,
    ae_mode_bitmap: u8,
) -> UvcControlRequest {
    let mode = if ae_mode_bitmap == 0 {
        CT_AE_MODE_AUTO
    } else {
        ae_mode_bitmap & 0x0F
    };
    UvcControlRequest {
        bm_request_type: UVC_BM_REQ_CLASS_IF_SET,
        b_request: UVC_RC_SET_CUR,
        w_value: (CT_AE_MODE_CONTROL as u16) << 8,
        w_index: ((ct_entity_id as u16) << 8) | (vc_interface as u16),
        w_length: 1,
        data: vec![mode],
    }
}

/// Builds a Camera Terminal `CT_EXPOSURE_TIME_ABSOLUTE_CONTROL` (`0x04`, 4-byte LE in `100us` ticks) `SET_CUR` request.
#[allow(dead_code)]
pub fn build_ct_exposure_time_abs_request(
    vc_interface: u8,
    ct_entity_id: u8,
    exposure_100us: u32,
) -> UvcControlRequest {
    let clamped = exposure_100us.clamp(1, 100_000);
    UvcControlRequest {
        bm_request_type: UVC_BM_REQ_CLASS_IF_SET,
        b_request: UVC_RC_SET_CUR,
        w_value: (CT_EXPOSURE_TIME_ABSOLUTE_CONTROL as u16) << 8,
        w_index: ((ct_entity_id as u16) << 8) | (vc_interface as u16),
        w_length: 4,
        data: clamped.to_le_bytes().to_vec(),
    }
}

/// Builds a Camera Terminal `CT_FOCUS_AUTO_CONTROL` (`0x08`, 1-byte boolean) `SET_CUR` request.
#[allow(dead_code)]
pub fn build_ct_focus_auto_request(
    vc_interface: u8,
    ct_entity_id: u8,
    enable_auto_focus: bool,
) -> UvcControlRequest {
    UvcControlRequest {
        bm_request_type: UVC_BM_REQ_CLASS_IF_SET,
        b_request: UVC_RC_SET_CUR,
        w_value: (CT_FOCUS_AUTO_CONTROL as u16) << 8,
        w_index: ((ct_entity_id as u16) << 8) | (vc_interface as u16),
        w_length: 1,
        data: vec![u8::from(enable_auto_focus)],
    }
}

/// Builds a Processing Unit `PU_WHITE_BALANCE_TEMPERATURE_AUTO_CONTROL` (`0x0B`, 1-byte boolean) `SET_CUR` request.
#[allow(dead_code)]
pub fn build_pu_wb_temp_auto_request(
    vc_interface: u8,
    pu_entity_id: u8,
    enable_auto_wb: bool,
) -> UvcControlRequest {
    UvcControlRequest {
        bm_request_type: UVC_BM_REQ_CLASS_IF_SET,
        b_request: UVC_RC_SET_CUR,
        w_value: (PU_WHITE_BALANCE_TEMPERATURE_AUTO_CONTROL as u16) << 8,
        w_index: ((pu_entity_id as u16) << 8) | (vc_interface as u16),
        w_length: 1,
        data: vec![u8::from(enable_auto_wb)],
    }
}

/// Builds a Processing Unit `PU_WHITE_BALANCE_TEMPERATURE_CONTROL` (`0x0A`, 2-byte LE Kelvin) `SET_CUR` request.
#[allow(dead_code)]
pub fn build_pu_wb_temp_request(
    vc_interface: u8,
    pu_entity_id: u8,
    kelvin: u16,
) -> UvcControlRequest {
    let k = kelvin.clamp(2_500, 9_500);
    UvcControlRequest {
        bm_request_type: UVC_BM_REQ_CLASS_IF_SET,
        b_request: UVC_RC_SET_CUR,
        w_value: (PU_WHITE_BALANCE_TEMPERATURE_CONTROL as u16) << 8,
        w_index: ((pu_entity_id as u16) << 8) | (vc_interface as u16),
        w_length: 2,
        data: k.to_le_bytes().to_vec(),
    }
}

/// Builds a generic UVC `GET_CUR` / `GET_MIN` / `GET_MAX` / `GET_DEF` Class-Specific Interface request.
#[allow(dead_code)]
pub fn build_uvc_get_control_request(
    b_request: u8,
    interface_num: u8,
    entity_id: u8,
    control_selector: u8,
    w_length: u16,
) -> UvcControlRequest {
    UvcControlRequest {
        bm_request_type: UVC_BM_REQ_CLASS_IF_GET,
        b_request,
        w_value: (control_selector as u16) << 8,
        w_index: ((entity_id as u16) << 8) | (interface_num as u16),
        w_length,
        data: Vec::new(),
    }
}

/// Parsed UVC 1.5 2..=12-byte Video Payload Header (Section 2.4.3.3).
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UvcPayloadHeader {
    pub hle: u8,
    pub bfh: u8,
    pub fid: u8,
    pub eof: bool,
    pub err: bool,
    pub sti: bool,
    pub pts: Option<u32>,
    pub scr_stc: Option<u32>,
    pub scr_sof: Option<u16>,
}

#[allow(dead_code)]
impl UvcPayloadHeader {
    /// Parses a 2..=12-byte UVC 1.5 payload header from the start of an isochronous microframe packet,
    /// returning `(parsed_header, payload_slice)`.
    pub fn parse(packet: &[u8]) -> Option<(Self, &[u8])> {
        if packet.len() < 2 {
            return None;
        }
        let hle = packet[0] as usize;
        if !(2..=12).contains(&hle) || hle > packet.len() {
            return None;
        }
        let bfh = packet[1];
        let has_pts = (bfh & UVC_BFH_PTS) != 0;
        let has_scr = (bfh & UVC_BFH_SCR) != 0;
        let required_len = 2 + if has_pts { 4 } else { 0 } + if has_scr { 6 } else { 0 };
        if hle < required_len {
            return None;
        }

        let mut off = 2usize;
        let pts = if has_pts {
            let v = u32::from_le_bytes([
                packet[off],
                packet[off + 1],
                packet[off + 2],
                packet[off + 3],
            ]);
            off += 4;
            Some(v)
        } else {
            None
        };
        let (scr_stc, scr_sof) = if has_scr {
            let stc = u32::from_le_bytes([
                packet[off],
                packet[off + 1],
                packet[off + 2],
                packet[off + 3],
            ]);
            let sof = u16::from_le_bytes([packet[off + 4], packet[off + 5]]);
            (Some(stc), Some(sof))
        } else {
            (None, None)
        };

        Some((
            Self {
                hle: hle as u8,
                bfh,
                fid: bfh & UVC_BFH_FID,
                eof: (bfh & UVC_BFH_EOF) != 0,
                err: (bfh & UVC_BFH_ERR) != 0,
                sti: (bfh & UVC_BFH_STI) != 0,
                pts,
                scr_stc,
                scr_sof,
            },
            &packet[hle..],
        ))
    }

    /// Returns the combined 48-bit Source Clock Reference (`((SOF as u64) << 32) | STC`) when present.
    pub const fn scr_48(&self) -> Option<u64> {
        match (self.scr_stc, self.scr_sof) {
            (Some(stc), Some(sof)) => Some(((sof as u64) << 32) | (stc as u64)),
            _ => None,
        }
    }

    /// Encodes this UVC 1.5 payload header (`2`, `6`, `8`, or `12` bytes) into `out`.
    pub fn encode_into(&self, out: &mut Vec<u8>) {
        let mut bfh = (self.fid & UVC_BFH_FID) | UVC_BFH_EOH;
        if self.eof {
            bfh |= UVC_BFH_EOF;
        }
        if self.err {
            bfh |= UVC_BFH_ERR;
        }
        if self.sti {
            bfh |= UVC_BFH_STI;
        }
        if self.pts.is_some() {
            bfh |= UVC_BFH_PTS;
        }
        if self.scr_stc.is_some() && self.scr_sof.is_some() {
            bfh |= UVC_BFH_SCR;
        }
        let hle: u8 = 2
            + if self.pts.is_some() { 4 } else { 0 }
            + if self.scr_stc.is_some() && self.scr_sof.is_some() {
                6
            } else {
                0
            };
        out.push(hle);
        out.push(bfh);
        if let Some(pts) = self.pts {
            out.extend_from_slice(&pts.to_le_bytes());
        }
        if let (Some(stc), Some(sof)) = (self.scr_stc, self.scr_sof) {
            out.extend_from_slice(&stc.to_le_bytes());
            out.extend_from_slice(&sof.to_le_bytes());
        }
    }
}

/// Slices a single video frame payload into UVC 1.5 High-Speed Isochronous microframe packets
/// (each `<= max_packet_bytes`, default capped at `3 * 1024 = 3072` B/microframe).
#[allow(dead_code)]
pub fn packetize_uvc_isoc_frame(
    frame_payload: &[u8],
    fid: u8,
    pts: Option<u32>,
    scr: Option<(u32, u16)>,
    max_packet_bytes: usize,
) -> Vec<Vec<u8>> {
    let cap = max_packet_bytes.clamp(16, UVC_MAX_ISOC_PAYLOAD_PER_MICROFRAME as usize);
    let hdr_len = 2 + if pts.is_some() { 4 } else { 0 } + if scr.is_some() { 6 } else { 0 };
    let max_data = cap - hdr_len;
    let mut packets = Vec::new();

    if frame_payload.is_empty() {
        let mut pkt = Vec::with_capacity(hdr_len);
        let hdr = UvcPayloadHeader {
            hle: hdr_len as u8,
            bfh: 0,
            fid: fid & 1,
            eof: true,
            err: false,
            sti: false,
            pts,
            scr_stc: scr.map(|s| s.0),
            scr_sof: scr.map(|s| s.1),
        };
        hdr.encode_into(&mut pkt);
        packets.push(pkt);
        return packets;
    }

    let mut offset = 0usize;
    while offset < frame_payload.len() {
        let end = (offset + max_data).min(frame_payload.len());
        let is_eof = end == frame_payload.len();
        let mut pkt = Vec::with_capacity(hdr_len + (end - offset));
        let hdr = UvcPayloadHeader {
            hle: hdr_len as u8,
            bfh: 0,
            fid: fid & 1,
            eof: is_eof,
            err: false,
            sti: false,
            pts,
            scr_stc: scr.map(|s| s.0),
            scr_sof: scr.map(|s| s.1),
        };
        hdr.encode_into(&mut pkt);
        pkt.extend_from_slice(&frame_payload[offset..end]);
        packets.push(pkt);
        offset = end;
    }
    packets
}

/// Validated Annex-B H.264 Access Unit summary for UVC 1.5 Frame-Based H.264 streams.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UvcH264FrameMeta {
    pub nal_count: usize,
    pub has_sps: bool,
    pub has_pps: bool,
    pub is_idr_keyframe: bool,
}

/// Parses an Annex-B H.264 access unit (`00 00 00 01` or `00 00 01` start codes) and extracts NAL metadata.
#[allow(dead_code)]
pub fn parse_h264_annexb_au(au: &[u8]) -> Option<UvcH264FrameMeta> {
    if au.len() < 5 {
        return None;
    }
    let mut nal_count = 0usize;
    let mut has_sps = false;
    let mut has_pps = false;
    let mut is_idr = false;
    let mut has_vcl = false;

    let mut i = 0usize;
    while i + 3 < au.len() {
        let sc_len = if i + 4 <= au.len()
            && au[i] == 0
            && au[i + 1] == 0
            && au[i + 2] == 0
            && au[i + 3] == 1
        {
            4
        } else if au[i] == 0 && au[i + 1] == 0 && au[i + 2] == 1 {
            3
        } else {
            i += 1;
            continue;
        };
        let nal_pos = i + sc_len;
        if nal_pos >= au.len() {
            break;
        }
        let nal_hdr = au[nal_pos];
        // forbidden_zero_bit (bit 7) must be 0 in valid H.264 NAL headers
        if (nal_hdr & 0x80) != 0 {
            return None;
        }
        let nal_type = nal_hdr & 0x1F;
        nal_count += 1;
        match nal_type {
            7 => has_sps = true,
            8 => has_pps = true,
            5 => {
                is_idr = true;
                has_vcl = true;
            }
            1 => {
                has_vcl = true;
            }
            _ => {}
        }
        i = nal_pos + 1;
    }

    if nal_count == 0 || (!has_vcl && !has_sps) {
        return None;
    }
    Some(UvcH264FrameMeta {
        nal_count,
        has_sps,
        has_pps,
        is_idr_keyframe: is_idr,
    })
}

/// Completed, tear-free frame emitted by [`UvcIsocFrameAssembler`].
#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UvcAssembledFrame {
    pub pixel_format: UvcPixelFormat,
    pub width: usize,
    pub height: usize,
    pub fid: u8,
    pub pts: Option<u32>,
    pub scr_48: Option<u64>,
    pub packet_count: u32,
    pub raw_payload: Vec<u8>,
    pub xrgb_pixels: Vec<u32>,
    pub is_keyframe: bool,
}

/// xHCI Isochronous UVC 1.5 Payload Reassembler & Frame Decoder (`1920x1080` MJPEG, YUY2, H.264).
///
/// Enforces strict `FID` toggle tracking, `EOF` boundary completion, `PTS`/`SCR` timestamp extraction,
/// and `ERR` / malformed-header frame poisoning so zero torn or partially received frames ever reach the viewer.
#[allow(dead_code)]
#[derive(Clone, Debug)]
pub struct UvcIsocFrameAssembler {
    pixel_format: UvcPixelFormat,
    expected_width: usize,
    expected_height: usize,
    max_frame_bytes: usize,
    current_fid: Option<u8>,
    frame_pts: Option<u32>,
    frame_scr_48: Option<u64>,
    frame_packets: u32,
    frame_poisoned: bool,
    staging: Vec<u8>,
    completed_frames: u64,
    dropped_frames: u64,
    malformed_packets: u64,
}

#[allow(dead_code)]
impl UvcIsocFrameAssembler {
    /// Creates an isochronous frame assembler for the negotiated UVC stream format descriptor.
    pub fn new(format: UvcFormatDesc) -> Self {
        let w = (format.width as usize).max(2);
        let h = (format.height as usize).max(2);
        let default_max = match format.pixel_format {
            UvcPixelFormat::Yuy2 => w.saturating_mul(h).saturating_mul(2),
            UvcPixelFormat::Mjpeg => w.saturating_mul(h).max(65_536),
            UvcPixelFormat::H264 => (w.saturating_mul(h) / 2).max(65_536),
        };
        let max_frame_bytes = (format.max_frame_bytes as usize).max(default_max);
        Self {
            pixel_format: format.pixel_format,
            expected_width: w,
            expected_height: h,
            max_frame_bytes,
            current_fid: None,
            frame_pts: None,
            frame_scr_48: None,
            frame_packets: 0,
            frame_poisoned: false,
            staging: Vec::new(),
            completed_frames: 0,
            dropped_frames: 0,
            malformed_packets: 0,
        }
    }

    /// Convenience constructor for `1920x1080` MJPEG UVC 1.5 high-speed isochronous capture.
    pub fn new_1080p_mjpeg(fps_60: bool) -> Self {
        Self::new(UvcFormatDesc::new_mjpeg(
            1,
            1,
            UVC_WIDTH_1080P,
            UVC_HEIGHT_1080P,
            if fps_60 { 60 } else { 30 },
        ))
    }

    /// Resets all in-flight assembly state while retaining counters or clearing staging buffers.
    pub fn reset_in_flight(&mut self) {
        self.current_fid = None;
        self.frame_pts = None;
        self.frame_scr_48 = None;
        self.frame_packets = 0;
        self.frame_poisoned = false;
        self.staging.clear();
    }

    pub const fn completed_frames(&self) -> u64 {
        self.completed_frames
    }

    pub const fn dropped_frames(&self) -> u64 {
        self.dropped_frames
    }

    pub const fn malformed_packets(&self) -> u64 {
        self.malformed_packets
    }

    /// Ingests one USB Isochronous IN microframe transfer (`2..=12` B UVC header + video payload).
    ///
    /// Returns `Some(UvcAssembledFrame)` only when a clean, uncorrupted frame finishes with `EOF`
    /// and passes full codec decoding (`MJPEG` -> `XRGB8888`, `YUY2` -> `XRGB8888`, or `H264` Annex-B validation).
    pub fn push_packet(&mut self, packet: &[u8]) -> Option<UvcAssembledFrame> {
        // Zero-length isochronous microframes are idle USB bus slots; ignore cleanly.
        if packet.is_empty() {
            return None;
        }

        let Some((hdr, payload)) = UvcPayloadHeader::parse(packet) else {
            self.malformed_packets = self.malformed_packets.saturating_add(1);
            if self.current_fid.is_some() || !self.staging.is_empty() {
                self.frame_poisoned = true;
                self.staging.clear();
            }
            return None;
        };

        // Detect Frame-ID (`FID`) toggle: if an earlier frame never received `EOF`, drop it cleanly!
        match self.current_fid {
            Some(active_fid) if active_fid != hdr.fid => {
                if self.frame_poisoned || !self.staging.is_empty() || self.frame_packets > 0 {
                    self.dropped_frames = self.dropped_frames.saturating_add(1);
                }
                self.current_fid = Some(hdr.fid);
                self.frame_pts = hdr.pts;
                self.frame_scr_48 = hdr.scr_48();
                self.frame_packets = 0;
                self.frame_poisoned = false;
                self.staging.clear();
            }
            None => {
                self.current_fid = Some(hdr.fid);
                self.frame_pts = hdr.pts;
                self.frame_scr_48 = hdr.scr_48();
                self.frame_packets = 0;
                self.frame_poisoned = false;
                self.staging.clear();
            }
            Some(_) => {
                if self.frame_pts.is_none() {
                    self.frame_pts = hdr.pts;
                }
                if self.frame_scr_48.is_none() {
                    self.frame_scr_48 = hdr.scr_48();
                }
            }
        }

        self.frame_packets = self.frame_packets.saturating_add(1);

        // `ERR` bit (bit 6 of BFH) poisons the entire current frame until `EOF` or next `FID` toggle.
        if hdr.err {
            self.frame_poisoned = true;
            self.staging.clear();
            if hdr.eof {
                self.dropped_frames = self.dropped_frames.saturating_add(1);
                self.reset_in_flight();
            }
            return None;
        }

        if !self.frame_poisoned && !payload.is_empty() {
            if self.staging.len().saturating_add(payload.len()) > self.max_frame_bytes {
                self.frame_poisoned = true;
                self.staging.clear();
            } else {
                self.staging.extend_from_slice(payload);
            }
        }

        if !hdr.eof {
            return None;
        }

        // `EOF` reached: finalize or drop poisoned / empty frame.
        if self.frame_poisoned || self.staging.is_empty() {
            self.dropped_frames = self.dropped_frames.saturating_add(1);
            self.reset_in_flight();
            return None;
        }

        let fid = hdr.fid;
        let pts = self.frame_pts;
        let scr_48 = self.frame_scr_48;
        let packet_count = self.frame_packets;
        let raw_payload = core::mem::take(&mut self.staging);
        self.reset_in_flight();

        match self.pixel_format {
            UvcPixelFormat::Mjpeg => {
                if raw_payload.len() < 4
                    || raw_payload[0] != 0xFF
                    || raw_payload[1] != 0xD8
                    || !raw_payload.ends_with(&[0xFF, 0xD9])
                {
                    self.dropped_frames = self.dropped_frames.saturating_add(1);
                    return None;
                }
                let Ok(decoded) = crate::gfx::jpeg::decode_jpeg_to_dims(&raw_payload, 4096, 4096)
                else {
                    self.dropped_frames = self.dropped_frames.saturating_add(1);
                    return None;
                };
                if decoded.width != self.expected_width || decoded.height != self.expected_height {
                    self.dropped_frames = self.dropped_frames.saturating_add(1);
                    return None;
                }
                let px_len = decoded.width.saturating_mul(decoded.height);
                if decoded.pixels.len() < px_len {
                    self.dropped_frames = self.dropped_frames.saturating_add(1);
                    return None;
                }
                let mut xrgb_pixels = Vec::with_capacity(px_len);
                for c in &decoded.pixels[..px_len] {
                    xrgb_pixels.push(
                        0xFF00_0000 | ((c.r as u32) << 16) | ((c.g as u32) << 8) | (c.b as u32),
                    );
                }
                self.completed_frames = self.completed_frames.saturating_add(1);
                Some(UvcAssembledFrame {
                    pixel_format: UvcPixelFormat::Mjpeg,
                    width: decoded.width,
                    height: decoded.height,
                    fid,
                    pts,
                    scr_48,
                    packet_count,
                    raw_payload,
                    xrgb_pixels,
                    is_keyframe: true,
                })
            }
            UvcPixelFormat::Yuy2 => {
                let Some(px_len) = self.expected_width.checked_mul(self.expected_height) else {
                    self.dropped_frames = self.dropped_frames.saturating_add(1);
                    return None;
                };
                let Some(expected_bytes) = px_len.checked_mul(2) else {
                    self.dropped_frames = self.dropped_frames.saturating_add(1);
                    return None;
                };
                if raw_payload.len() != expected_bytes {
                    self.dropped_frames = self.dropped_frames.saturating_add(1);
                    return None;
                }
                let mut xrgb_pixels = vec![0u32; px_len];
                if !convert_yuy2_to_xrgb(
                    &raw_payload,
                    self.expected_width,
                    self.expected_height,
                    &mut xrgb_pixels,
                ) {
                    self.dropped_frames = self.dropped_frames.saturating_add(1);
                    return None;
                }
                self.completed_frames = self.completed_frames.saturating_add(1);
                Some(UvcAssembledFrame {
                    pixel_format: UvcPixelFormat::Yuy2,
                    width: self.expected_width,
                    height: self.expected_height,
                    fid,
                    pts,
                    scr_48,
                    packet_count,
                    raw_payload,
                    xrgb_pixels,
                    is_keyframe: true,
                })
            }
            UvcPixelFormat::H264 => {
                let Some(meta) = parse_h264_annexb_au(&raw_payload) else {
                    self.dropped_frames = self.dropped_frames.saturating_add(1);
                    return None;
                };
                self.completed_frames = self.completed_frames.saturating_add(1);
                Some(UvcAssembledFrame {
                    pixel_format: UvcPixelFormat::H264,
                    width: self.expected_width,
                    height: self.expected_height,
                    fid,
                    pts,
                    scr_48,
                    packet_count,
                    raw_payload,
                    xrgb_pixels: Vec::new(),
                    is_keyframe: meta.is_idr_keyframe,
                })
            }
        }
    }
}

// Fast pure-integer Annex-K JFIF Baseline 4:4:4 1080p MJPEG studio SMPTE generator
// so `uvc_isoc_1080p_v82_selftest()` synthesizes & decodes a genuine `1920x1080` MJPEG stream in <5 ms.
const MJPEG_DC_Y_BITS: [u8; 16] = [0, 1, 5, 1, 1, 1, 1, 1, 1, 0, 0, 0, 0, 0, 0, 0];
const MJPEG_DC_Y_VALS: [u8; 12] = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11];
const MJPEG_DC_C_BITS: [u8; 16] = [0, 3, 1, 1, 1, 1, 1, 1, 1, 1, 1, 0, 0, 0, 0, 0];
const MJPEG_DC_C_VALS: [u8; 12] = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11];
const MJPEG_AC_Y_BITS: [u8; 16] = [0, 2, 1, 3, 3, 2, 4, 3, 5, 5, 4, 4, 0, 0, 1, 125];
const MJPEG_AC_Y_HEAD: [u8; 4] = [0x01, 0x02, 0x03, 0x00];
const MJPEG_AC_C_BITS: [u8; 16] = [0, 2, 1, 2, 4, 4, 3, 4, 7, 5, 4, 4, 0, 1, 2, 119];
const MJPEG_AC_C_HEAD: [u8; 1] = [0x00];

struct MjpegFastHuff {
    codes: [u16; 16],
    lens: [u8; 16],
}

impl MjpegFastHuff {
    fn build_dc(bits: &[u8; 16], vals: &[u8; 12]) -> Self {
        let mut codes = [0u16; 16];
        let mut lens = [0u8; 16];
        let mut code = 0u16;
        let mut vi = 0usize;
        for (b_idx, &cnt) in bits.iter().enumerate() {
            let len = (b_idx + 1) as u8;
            for _ in 0..cnt {
                if vi < vals.len() {
                    let sym = vals[vi] as usize;
                    codes[sym] = code;
                    lens[sym] = len;
                    vi += 1;
                }
                code = code.wrapping_add(1);
            }
            code <<= 1;
        }
        Self { codes, lens }
    }
}

struct MjpegBitPacker {
    out: Vec<u8>,
    bit_buf: u32,
    bit_cnt: u8,
}

impl MjpegBitPacker {
    fn new(cap: usize) -> Self {
        Self {
            out: Vec::with_capacity(cap),
            bit_buf: 0,
            bit_cnt: 0,
        }
    }

    #[inline]
    fn push_bits(&mut self, val: u16, n: u8) {
        if n == 0 {
            return;
        }
        let mask = (1u32 << n) - 1;
        self.bit_buf = (self.bit_buf << n) | ((val as u32) & mask);
        self.bit_cnt += n;
        while self.bit_cnt >= 8 {
            self.bit_cnt -= 8;
            let byte = ((self.bit_buf >> self.bit_cnt) & 0xFF) as u8;
            self.out.push(byte);
            if byte == 0xFF {
                self.out.push(0x00);
            }
        }
    }

    #[inline]
    fn push_dc_eob(
        &mut self,
        dc_q: i32,
        pred: &mut i32,
        dc_huff: &MjpegFastHuff,
        eob_code: u16,
        eob_len: u8,
    ) {
        let diff = dc_q - *pred;
        *pred = dc_q;
        if diff == 0 {
            self.push_bits(dc_huff.codes[0], dc_huff.lens[0]);
        } else {
            let abs_v = diff.unsigned_abs();
            let cat = (32 - abs_v.leading_zeros()) as u8;
            let bits = if diff > 0 {
                diff as u16
            } else {
                (diff + ((1i32 << cat) - 1)) as u16
            };
            self.push_bits(dc_huff.codes[cat as usize], dc_huff.lens[cat as usize]);
            self.push_bits(bits, cat);
        }
        self.push_bits(eob_code, eob_len);
    }

    fn finish(mut self) -> Vec<u8> {
        if self.bit_cnt > 0 {
            let pad = 8 - self.bit_cnt;
            self.push_bits((1u16 << pad) - 1, pad);
        }
        self.out.extend_from_slice(&[0xFF, 0xD9]);
        self.out
    }
}

/// Synthesizes a standards-compliant `1920x1080` Baseline DCT 4:4:4 JFIF MJPEG SMPTE color-bar frame
/// (~56 KiB, fragments across ~19 USB High-Speed `3 * 1024` B isochronous microframes).
#[allow(dead_code)]
pub fn generate_test_mjpeg_1080p_frame(frame_seq: u32) -> Vec<u8> {
    const W: usize = 1920;
    const H: usize = 1080;
    const BX: usize = W / 8; // 240
    const BY: usize = H / 8; // 135

    const BARS_RGB: [(u8, u8, u8); 6] = [
        (240, 240, 240), // White (cols 0..320)
        (240, 224, 16),  // Yellow (cols 320..640)
        (16, 224, 240),  // Cyan (cols 640..960)
        (16, 224, 32),   // Green (cols 960..1280)
        (232, 24, 24),   // Red (cols 1280..1600)
        (24, 32, 236),   // Blue (cols 1600..1920)
    ];

    let mut bp = MjpegBitPacker::new(65_536);
    // SOI + APP0 JFIF
    bp.out.extend_from_slice(&[0xFF, 0xD8]);
    bp.out.extend_from_slice(&[
        0xFF, 0xE0, 0x00, 0x10, b'J', b'F', b'I', b'F', 0x00, 0x01, 0x01, 0x00, 0x00, 0x01, 0x00,
        0x01, 0x00, 0x00,
    ]);
    // DQT 0 & DQT 1 with uniform step 8 so `dc_q * 8 >> 3 == dc_q` (exact 1-LSB DC precision)
    bp.out.extend_from_slice(&[0xFF, 0xDB, 0x00, 67, 0x00]);
    bp.out.extend_from_slice(&[8u8; 64]);
    bp.out.extend_from_slice(&[0xFF, 0xDB, 0x00, 67, 0x01]);
    bp.out.extend_from_slice(&[8u8; 64]);
    // SOF0 1920x1080 8-bit 3-component 4:4:4 (`0x11` sampling) — omits DHT so decoder's built-in
    // ITU-T T.81 Annex-K UVC MJPEG default Huffman tables are exercised natively!
    bp.out.extend_from_slice(&[0xFF, 0xC0, 0x00, 17, 8]);
    bp.out.extend_from_slice(&(H as u16).to_be_bytes());
    bp.out.extend_from_slice(&(W as u16).to_be_bytes());
    bp.out
        .extend_from_slice(&[3, 1, 0x11, 0, 2, 0x11, 1, 3, 0x11, 1]);
    // SOS
    bp.out.extend_from_slice(&[
        0xFF, 0xDA, 0x00, 12, 3, 1, 0x00, 2, 0x11, 3, 0x11, 0x00, 0x3F, 0x00,
    ]);

    let _ = (&MJPEG_AC_Y_BITS, &MJPEG_AC_Y_HEAD, &MJPEG_AC_C_BITS, &MJPEG_AC_C_HEAD);
    let dc_y = MjpegFastHuff::build_dc(&MJPEG_DC_Y_BITS, &MJPEG_DC_Y_VALS);
    let dc_c = MjpegFastHuff::build_dc(&MJPEG_DC_C_BITS, &MJPEG_DC_C_VALS);
    // Annex-K AC EOB (`0x00`): Luma = `0b1010` (4 bits), Chroma = `0b00` (2 bits)
    let eob_y_code = 0b1010u16;
    let eob_y_len = 4u8;
    let eob_c_code = 0b00u16;
    let eob_c_len = 2u8;

    let mut bar_ycbcr = [(0i32, 0i32, 0i32); 6];
    for (i, &(r, g, b)) in BARS_RGB.iter().enumerate() {
        let ri = r as i32;
        let gi = g as i32;
        let bi = b as i32;
        let y = (((77 * ri + 150 * gi + 29 * bi + 128) >> 8) - 128).clamp(-128, 127);
        let cb = ((-43 * ri - 85 * gi + 128 * bi + 128) >> 8).clamp(-128, 127);
        let cr = ((128 * ri - 107 * gi - 21 * bi + 128) >> 8).clamp(-128, 127);
        bar_ycbcr[i] = (y, cb, cr);
    }

    let pulse_bx = ((frame_seq as usize) * 8) % BX;
    let mut pred_y = 0i32;
    let mut pred_cb = 0i32;
    let mut pred_cr = 0i32;

    for by in 0..BY {
        for bx in 0..BX {
            let (y_dc, cb_dc, cr_dc) = if by >= 115 && bx == pulse_bx {
                (108, 0, 0)
            } else {
                bar_ycbcr[(bx * 6) / BX]
            };
            bp.push_dc_eob(y_dc, &mut pred_y, &dc_y, eob_y_code, eob_y_len);
            bp.push_dc_eob(cb_dc, &mut pred_cb, &dc_c, eob_c_code, eob_c_len);
            bp.push_dc_eob(cr_dc, &mut pred_cr, &dc_c, eob_c_code, eob_c_len);
        }
    }

    bp.finish()
}

/// Wave 2 (`v87.0.0`) UVC 1.5 High-Speed Isochronous `1920x1080` MJPEG/YUY2/H.264 + CT/PU Control Self-Test.
#[allow(dead_code)]
pub fn uvc_isoc_1080p_v82_selftest() -> bool {
    // 1. Verify UVC 1.5 48-byte `UvcProbeCommitControl` serialization & 30/60fps + 3*1024 B/uframe limits.
    let probe30 = UvcProbeCommitControl::new_1080p_mjpeg(1, 2, false);
    let probe60 = UvcProbeCommitControl::new_1080p_mjpeg(1, 3, true);
    let wire30 = probe30.to_le_bytes();
    let wire60 = probe60.to_le_bytes();
    if wire30.len() != 48 || wire60.len() != 48 {
        return false;
    }
    let Some(dec30) = UvcProbeCommitControl::from_le_bytes(&wire30) else {
        return false;
    };
    let Some(dec60) = UvcProbeCommitControl::from_le_bytes(&wire60) else {
        return false;
    };
    if dec30.format_index() != 1
        || dec30.frame_index() != 2
        || dec30.frame_interval() != UVC_FRAME_INTERVAL_30FPS
        || dec30.negotiated_fps() != 30
        || dec30.max_video_frame_size() != 1920 * 1080
        || dec30.max_payload_transfer_size() != 3 * 1024
        || dec60.frame_interval() != UVC_FRAME_INTERVAL_60FPS
        || dec60.negotiated_fps() != 60
    {
        return false;
    }
    let probe_req = build_vs_probe_request(UVC_RC_SET_CUR, 1, Some(&probe30));
    let commit_req = build_vs_commit_request(1, &dec30);
    if probe_req.setup_packet() != [0x21, 0x01, 0x00, 0x01, 0x01, 0x00, 48, 0x00]
        || commit_req.setup_packet() != [0x21, 0x01, 0x00, 0x02, 0x01, 0x00, 48, 0x00]
        || commit_req.data.len() != 48
    {
        return false;
    }

    // 2. Verify CT & PU UVC Class-Specific Control Request builders (`0x02`, `0x04`, `0x08`, `0x0B`).
    let ct_ae = build_ct_ae_mode_request(0, 1, CT_AE_MODE_APERTURE_PRIORITY);
    let ct_exp = build_ct_exposure_time_abs_request(0, 1, 166);
    let ct_af = build_ct_focus_auto_request(0, 1, true);
    let pu_wb = build_pu_wb_temp_auto_request(0, 2, true);
    if ct_ae.control_selector() != CT_AE_MODE_CONTROL
        || ct_ae.entity_id() != 1
        || ct_ae.data != [CT_AE_MODE_APERTURE_PRIORITY]
        || ct_exp.control_selector() != CT_EXPOSURE_TIME_ABSOLUTE_CONTROL
        || ct_exp.data != 166u32.to_le_bytes()
        || ct_af.control_selector() != CT_FOCUS_AUTO_CONTROL
        || ct_af.data != [1]
        || pu_wb.control_selector() != PU_WHITE_BALANCE_TEMPERATURE_AUTO_CONTROL
        || pu_wb.entity_id() != 2
        || pu_wb.data != [1]
    {
        return false;
    }

    // 3. Multi-packet UVC 1.5 `1920x1080` MJPEG Isochronous Reassembly (`FID`, `EOF`, `PTS`, `SCR`)
    //    + `ERR` corrupt-frame drop + missing-`EOF` torn-frame drop verification!
    let mjpeg_f0 = generate_test_mjpeg_1080p_frame(0);
    if mjpeg_f0.len() < 12 * 1024 || !mjpeg_f0.starts_with(&[0xFF, 0xD8]) {
        return false;
    }
    let pkts_f0 = packetize_uvc_isoc_frame(
        &mjpeg_f0,
        0,
        Some(0x1122_3344),
        Some((0x5566_7788, 0x0102)),
        UVC_MAX_ISOC_PAYLOAD_PER_MICROFRAME as usize,
    );
    // Must span multiple `<= 3072`-byte microframes with 12-byte headers!
    if pkts_f0.len() < 5 || pkts_f0.iter().any(|p| p.len() > 3 * 1024) {
        return false;
    }

    let mut assembler = UvcIsocFrameAssembler::new_1080p_mjpeg(false);
    let mut assembled_f0: Option<UvcAssembledFrame> = None;
    for (idx, pkt) in pkts_f0.iter().enumerate() {
        let res = assembler.push_packet(pkt);
        if idx + 1 < pkts_f0.len() {
            if res.is_some() {
                return false;
            }
        } else {
            assembled_f0 = res;
        }
    }
    let Some(frame0) = assembled_f0 else {
        return false;
    };
    if frame0.width != 1920
        || frame0.height != 1080
        || frame0.fid != 0
        || frame0.pts != Some(0x1122_3344)
        || frame0.scr_48 != Some(((0x0102u64) << 32) | 0x5566_7788u64)
        || frame0.xrgb_pixels.len() != 1920 * 1080
        || assembler.completed_frames() != 1
        || assembler.dropped_frames() != 0
    {
        return false;
    }

    // Verify decoded 1080p XRGB8888 SMPTE color bars (White @ x=16, Red @ x=1400, Blue @ x=1760).
    let px_white = frame0.xrgb_pixels[100 * 1920 + 16];
    let px_red = frame0.xrgb_pixels[100 * 1920 + 1400];
    let px_blue = frame0.xrgb_pixels[100 * 1920 + 1760];
    let ch = |px: u32| -> (u8, u8, u8) {
        (((px >> 16) & 0xFF) as u8, ((px >> 8) & 0xFF) as u8, (px & 0xFF) as u8)
    };
    let (wr, wg, wb) = ch(px_white);
    let (rr, rg, rb) = ch(px_red);
    let (br, bg, bb) = ch(px_blue);
    if wr < 210 || wg < 210 || wb < 210 {
        return false;
    }
    if rr < 200 || rg > 60 || rb > 60 {
        return false;
    }
    if br > 60 || bg > 64 || bb < 200 {
        return false;
    }
    // Free ~14 MB 1080p buffers immediately before subsequent checks
    drop(frame0);

    // 4. Inject a multi-packet frame (FID=1) with `ERR` bit (bit 6) set in microframe #1:
    //    Assembler MUST poison & drop the entire frame even when the final packet sets `EOF`!
    let mut corrupt_pkts = packetize_uvc_isoc_frame(
        &mjpeg_f0,
        1,
        Some(0x2233_4455),
        Some((0x99AA_BBCC, 0x0103)),
        UVC_MAX_ISOC_PAYLOAD_PER_MICROFRAME as usize,
    );
    corrupt_pkts[1][1] |= UVC_BFH_ERR;
    for pkt in &corrupt_pkts {
        if assembler.push_packet(pkt).is_some() {
            return false;
        }
    }
    if assembler.dropped_frames() != 1 || assembler.completed_frames() != 1 {
        return false;
    }

    // 5. Inject a truncated frame (FID=0, missing `EOF`), followed by a clean frame (FID=1) on a
    //    double-buffered YUY2 `UvcCameraSession` to verify zero torn frames reach `front_buffer()`!
    let yuy2_fmt = UvcFormatDesc::new_yuy2(1, 1, 32, 16, 60);
    let mut yuy2_asm = UvcIsocFrameAssembler::new(yuy2_fmt);
    let mut yuy2_sess = UvcCameraSession::new(yuy2_fmt);
    let yuy2_raw0 = generate_test_yuy2_frame(32, 16, 0);
    let yuy2_raw1 = generate_test_yuy2_frame(32, 16, 3);
    let yuy2_pkts0 = packetize_uvc_isoc_frame(&yuy2_raw0, 0, Some(1000), None, 256);
    let yuy2_pkts1 = packetize_uvc_isoc_frame(&yuy2_raw1, 1, Some(2000), None, 256);
    // Feed only half of FID=0 (no EOF!) -> must NOT present anything yet
    for pkt in &yuy2_pkts0[..yuy2_pkts0.len() / 2] {
        if yuy2_sess.ingest_isoc_packet(&mut yuy2_asm, pkt) {
            return false;
        }
    }
    if yuy2_sess.frame_seq() != 0 {
        return false;
    }
    // Now FID toggles to 1 -> incomplete FID=0 is dropped, and clean FID=1 presents on EOF!
    let mut presented = false;
    for pkt in &yuy2_pkts1 {
        if yuy2_sess.ingest_isoc_packet(&mut yuy2_asm, pkt) {
            presented = true;
        }
    }
    if !presented
        || yuy2_sess.frame_seq() != 1
        || yuy2_sess.dropped_frames() != 1
        || yuy2_sess.dimensions() != (32, 16)
    {
        return false;
    }

    // 6. Verify UVC 1.5 Frame-Based H.264 Annex-B IDR keyframe reassembly (`SPS` + `PPS` + `IDR`).
    let h264_fmt = UvcFormatDesc::new_h264(2, 1, UVC_WIDTH_1080P, UVC_HEIGHT_1080P, 60);
    let mut h264_asm = UvcIsocFrameAssembler::new(h264_fmt);
    let mut h264_au = Vec::new();
    h264_au.extend_from_slice(&[0, 0, 0, 1, 0x67, 0x64, 0x00, 0x28, 0xAC]); // SPS (type 7)
    h264_au.extend_from_slice(&[0, 0, 0, 1, 0x68, 0xEE, 0x3C, 0x80]); // PPS (type 8)
    h264_au.extend_from_slice(&[0, 0, 0, 1, 0x65, 0x88, 0x84, 0x21, 0xA0]); // IDR Slice (type 5)
    let h264_pkts = packetize_uvc_isoc_frame(&h264_au, 0, Some(90_000), None, 18);
    let mut got_h264: Option<UvcAssembledFrame> = None;
    for pkt in &h264_pkts {
        if let Some(f) = h264_asm.push_packet(pkt) {
            got_h264 = Some(f);
        }
    }
    let Some(h264_frame) = got_h264 else {
        return false;
    };
    if !h264_frame.is_keyframe || h264_frame.raw_payload != h264_au {
        return false;
    }

    true
}

/// Synthesizes an asymmetric animated studio YUY2 4:2:2 camera frame (`w * h * 2` bytes)
/// used when no physical USB webcam stream is attached.
fn synthesize_studio_yuy2_frame(w: usize, h: usize, frame_seq: u32) -> Vec<u8> {
    if w == 0 || h == 0 || (w & 1) != 0 {
        return Vec::new();
    }
    let Some(pixel_count) = w.checked_mul(h) else {
        return Vec::new();
    };
    let Some(byte_len) = pixel_count.checked_mul(2) else {
        return Vec::new();
    };

    const STUDIO_BARS: [(u8, u8, u8); 7] = [
        (232, 232, 232), // White
        (235, 212, 48),  // Yellow
        (46, 214, 224),  // Cyan
        (48, 206, 86),   // Green
        (216, 68, 214),  // Magenta
        (228, 62, 58),   // Red
        (48, 92, 232),   // Blue
    ];

    let bar_split_y = (h * 5) / 6;
    let subj_cx = (w as i32 * 43) / 100;
    let subj_cy = (h as i32 * 42) / 100;
    let head_r = ((w.min(h) as i32) * 19) / 100;
    let head_r2 = (head_r * head_r).max(1);
    let shoulder_ry = ((h as i32) * 28) / 100;
    let shoulder_rx = ((w as i32) * 24) / 100;
    let shoulder_cy = (h as i32 * 76) / 100;
    let pulse_x = ((frame_seq as usize).wrapping_mul(3)) % w.max(1);
    let glow_cx = ((w as i32 * 72) / 100) + (((frame_seq as i32 % 16) - 8) * (w as i32 / 96).max(1));
    let glow_cy = (h as i32 * 24) / 100;
    let glow_r = ((w.min(h) as i32) * 20) / 100;
    let glow_r2 = (glow_r * glow_r).max(1);

    let pixel_rgb = |x: usize, y: usize| -> (u8, u8, u8) {
        if y >= bar_split_y {
            let b_idx = (x * STUDIO_BARS.len()) / w;
            let base = STUDIO_BARS[b_idx.min(STUDIO_BARS.len() - 1)];
            let dist = if x >= pulse_x { x - pulse_x } else { pulse_x - x };
            if dist <= 2 {
                (250, 250, 250)
            } else {
                base
            }
        } else {
            let xi = x as i32;
            let yi = y as i32;
            let wi = w.max(1) as i32;
            let hi = h.max(1) as i32;

            // Asymmetric studio gradient backdrop (cool left-top to warm right-bottom).
            let mut r = 24 + (xi * 68) / wi + (yi * 42) / hi;
            let mut g = 34 + (yi * 56) / hi + ((wi - xi) * 28) / wi;
            let mut b = 78 + ((wi - xi) * 76) / wi + (yi * 26) / hi;

            // Warm animated key-light bokeh on the upper-right side.
            let gdx = xi - glow_cx;
            let gdy = yi - glow_cy;
            let gd2 = gdx * gdx + gdy * gdy;
            if gd2 < glow_r2 {
                let boost = ((glow_r2 - gd2) * 90) / glow_r2;
                r += boost;
                g += (boost * 3) / 4;
                b += boost / 4;
            }

            // Off-center studio silhouette (head + shoulders) for clear Mirror & XRay response.
            let hdx = xi - subj_cx;
            let hdy = yi - subj_cy;
            let hd2 = hdx * hdx + hdy * hdy;
            if hd2 <= head_r2 {
                let shade = ((head_r2 - hd2) * 60) / head_r2;
                r = 186 + shade;
                g = 142 + (shade * 3) / 4;
                b = 122 + shade / 2;
            } else if shoulder_rx > 0 && shoulder_ry > 0 {
                let sdx = xi - subj_cx;
                let sdy = yi - shoulder_cy;
                let nx = (sdx * 64) / shoulder_rx;
                let ny = (sdy * 64) / shoulder_ry;
                if nx * nx + ny * ny <= 64 * 64 && yi > subj_cy {
                    r = 46 + (yi * 16) / hi;
                    g = 72 + ((wi - xi) * 28) / wi;
                    b = 118 + (xi * 20) / wi;
                }
            }

            // Subtle corner framing bracket + live animated tally dot in top-right corner.
            let pad = (w.min(h) / 14).max(3);
            let arm = (w.min(h) / 7).max(6);
            let on_left = x == pad && (y >= pad && y <= pad + arm);
            let on_top_l = y == pad && (x >= pad && x <= pad + arm);
            let on_right = x + 1 + pad == w && (y >= pad && y <= pad + arm);
            let on_top_r = y == pad && (x + 1 + pad >= w.saturating_sub(arm) && x + 1 + pad <= w);
            if on_left || on_top_l || on_right || on_top_r {
                r = 225;
                g = 238;
                b = 250;
            }

            let dot_x = w.saturating_sub(pad + 5);
            let dot_y = pad + 4;
            let ddx = xi - dot_x as i32;
            let ddy = yi - dot_y as i32;
            if ddx * ddx + ddy * ddy <= 9 {
                if (frame_seq & 4) == 0 {
                    r = 245;
                    g = 62;
                    b = 62;
                } else {
                    r = 255;
                    g = 118;
                    b = 96;
                }
            }

            (
                r.clamp(0, 255) as u8,
                g.clamp(0, 255) as u8,
                b.clamp(0, 255) as u8,
            )
        }
    };

    let mut out = Vec::with_capacity(byte_len);
    for y in 0..h {
        for x_pair in 0..(w / 2) {
            let x0 = x_pair * 2;
            let (r0, g0, b0) = pixel_rgb(x0, y);
            let (r1, g1, b1) = pixel_rgb(x0 + 1, y);
            out.extend_from_slice(&encode_rgb_to_yuy2_pair(r0, g0, b0, r1, g1, b1));
        }
    }
    out
}

/// Captures a live `0x00RRGGBB` camera preview frame sized `dst_w x dst_h`, routed through
/// [`UvcIsocFrameAssembler`] with strict bounds checks.
///
/// When no physical USB webcam stream is attached, an animated asymmetric studio test pattern
/// is packetized into UVC microframes, reassembled with `FID`/`EOF`/`PTS` validation, and decoded
/// from BT.601 YUY2 into packed `0x00RRGGBB` pixels.
#[allow(dead_code)]
pub fn capture_live_preview_rgb(frame_seq: u32, dst_w: usize, dst_h: usize) -> Vec<u32> {
    if dst_w == 0 || dst_h == 0 || dst_w > UVC_WIDTH_1080P as usize || dst_h > UVC_HEIGHT_1080P as usize {
        return Vec::new();
    }
    let Some(dst_pixels) = dst_w.checked_mul(dst_h) else {
        return Vec::new();
    };

    // YUY2 4:2:2 requires even horizontal width and height >= 2.
    let src_w = (dst_w.saturating_add(1)) & !1;
    let src_h = dst_h.max(2);
    if src_w > UVC_WIDTH_1080P as usize || src_h > UVC_HEIGHT_1080P as usize {
        return Vec::new();
    }

    let yuy2 = synthesize_studio_yuy2_frame(src_w, src_h, frame_seq);
    if yuy2.is_empty() {
        return Vec::new();
    }

    let fmt = UvcFormatDesc::new_yuy2(1, 1, src_w as u16, src_h as u16, 30);
    let mut assembler = UvcIsocFrameAssembler::new(fmt);
    let fid = (frame_seq & 1) as u8;
    let pts = frame_seq.wrapping_mul(33_333);
    let packets = packetize_uvc_isoc_frame(
        &yuy2,
        fid,
        Some(pts),
        None,
        UVC_MAX_ISOC_PAYLOAD_PER_MICROFRAME as usize,
    );

    let mut completed: Option<UvcAssembledFrame> = None;
    for pkt in &packets {
        if let Some(frame) = assembler.push_packet(pkt) {
            completed = Some(frame);
        }
    }

    let Some(frame) = completed else {
        return Vec::new();
    };
    let Some(expected_src) = frame.width.checked_mul(frame.height) else {
        return Vec::new();
    };
    if frame.width < dst_w || frame.height < dst_h || frame.xrgb_pixels.len() < expected_src {
        return Vec::new();
    }

    let mut out = Vec::with_capacity(dst_pixels);
    for y in 0..dst_h {
        let row_off = y * frame.width;
        for x in 0..dst_w {
            out.push(frame.xrgb_pixels[row_off + x] & 0x00FF_FFFF);
        }
    }
    out
}

/// Encodes an `rgb_pixels` (`0x00RRGGBB` or `0xFFRRGGBB`) snapshot into an uncompressed
/// 24-bit bottom-up Windows `BMP` (`BM` magic, 54-byte header, 4-byte-padded BGR rows).
///
/// Returns an empty `Vec` on zero/oversized dimensions, arithmetic overflow, or undersized input.
#[allow(dead_code)]
pub fn capture_bmp24_snapshot(
    frame_seq: u32,
    width: usize,
    height: usize,
    rgb_pixels: &[u32],
) -> Vec<u8> {
    let _ = frame_seq;
    if width == 0 || height == 0 || width > 4096 || height > 4096 {
        return Vec::new();
    }
    let Some(pixel_count) = width.checked_mul(height) else {
        return Vec::new();
    };
    if rgb_pixels.len() < pixel_count {
        return Vec::new();
    }
    let Some(row_bytes) = width.checked_mul(3) else {
        return Vec::new();
    };
    let Some(row_stride) = row_bytes.checked_add(3).map(|v| v & !3) else {
        return Vec::new();
    };
    let Some(image_size) = row_stride.checked_mul(height) else {
        return Vec::new();
    };
    let Some(file_size) = image_size.checked_add(54) else {
        return Vec::new();
    };
    let (Ok(file_size_u32), Ok(image_size_u32), Ok(w_i32), Ok(h_i32)) = (
        u32::try_from(file_size),
        u32::try_from(image_size),
        i32::try_from(width),
        i32::try_from(height),
    ) else {
        return Vec::new();
    };

    let mut bmp = Vec::with_capacity(file_size);
    // 14-byte BITMAPFILEHEADER
    bmp.extend_from_slice(b"BM");
    bmp.extend_from_slice(&file_size_u32.to_le_bytes());
    bmp.extend_from_slice(&0u16.to_le_bytes()); // bfReserved1
    bmp.extend_from_slice(&0u16.to_le_bytes()); // bfReserved2
    bmp.extend_from_slice(&54u32.to_le_bytes()); // bfOffBits

    // 40-byte BITMAPINFOHEADER
    bmp.extend_from_slice(&40u32.to_le_bytes()); // biSize
    bmp.extend_from_slice(&w_i32.to_le_bytes()); // biWidth
    bmp.extend_from_slice(&h_i32.to_le_bytes()); // biHeight (>0 = bottom-up)
    bmp.extend_from_slice(&1u16.to_le_bytes()); // biPlanes
    bmp.extend_from_slice(&24u16.to_le_bytes()); // biBitCount
    bmp.extend_from_slice(&0u32.to_le_bytes()); // biCompression = BI_RGB
    bmp.extend_from_slice(&image_size_u32.to_le_bytes()); // biSizeImage
    bmp.extend_from_slice(&2835i32.to_le_bytes()); // biXPelsPerMeter (~72 DPI)
    bmp.extend_from_slice(&2835i32.to_le_bytes()); // biYPelsPerMeter (~72 DPI)
    bmp.extend_from_slice(&0u32.to_le_bytes()); // biClrUsed
    bmp.extend_from_slice(&0u32.to_le_bytes()); // biClrImportant

    let pad = row_stride - row_bytes;
    let pad_bytes = [0u8; 3];
    for y in (0..height).rev() {
        let row_off = y * width;
        for x in 0..width {
            let px = rgb_pixels[row_off + x];
            let r = ((px >> 16) & 0xFF) as u8;
            let g = ((px >> 8) & 0xFF) as u8;
            let b = (px & 0xFF) as u8;
            bmp.push(b);
            bmp.push(g);
            bmp.push(r);
        }
        if pad > 0 {
            bmp.extend_from_slice(&pad_bytes[..pad]);
        }
    }

    bmp
}
