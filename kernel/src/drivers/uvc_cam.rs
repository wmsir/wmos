//! USB Video Class (UVC 1.1/1.5) YUY2 Frame Converter & HDA Microphone PCM Capture Ring (`drivers/uvc_cam.rs`).
//!
//! Provides:
//! - UVC 1.1/1.5 uncompressed format descriptor parsing (`UvcFormatDesc`) and USB camera probing.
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

/// FourCC tag for packed 4:2:2 YUY2 video frames.
#[allow(dead_code)]
pub const FOURCC_YUY2: [u8; 4] = *b"YUY2";
/// FourCC tag for Motion-JPEG video frames.
#[allow(dead_code)]
pub const FOURCC_MJPG: [u8; 4] = *b"MJPG";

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

/// WMOS v80.0.0 UVC live capture, Q8 color controls, and Photo Booth BMP24 snapshot self-test.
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
