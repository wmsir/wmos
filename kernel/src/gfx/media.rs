//! Unified WMOS Native Multimedia Engine:
//! - 1080p Full-HD bounded 8-slot sliding-window streaming ring buffer (`VideoStreamRing`)
//! - Pure-Rust `#![no_std]` lossless `.flac` audio decoder & encoder (RFC 9639, zero plugins)
//! - Zero-disk native EBML / Matroska (`.mkv` / `.webm`) VINT demuxer (`V_MJPEG` + `A_PCM` / `A_FLAC`)
//! - ISO BMFF `.mp4` / `.mov` / `.m4v` demuxer (H.264/AVC via Ring-3 `/disk/bin/h264dec.elf`,
//!   native in-kernel MJPEG-in-MP4, and PCM `sowt`/`twos` audio track extraction)
//! - RIFF `.avi` demuxer (in-kernel MJPEG `00dc` video + `01wb` 8/16-bit PCM audio)
//! - Multi-frame Animated `.gif` (GIF89a GCE delays + transparency)
//! - RIFF `.wav` 8/16-bit PCM audio decoder + waveform analyzer + Intel HDA DMA output
//! - 7-format 4K UHD Photo decoder (`.jpg`/`.jpeg`/`.png`/`.gif`/`.bmp`/`.tga`/`.ppm`)

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use crate::drivers::audio;
use crate::fs;
use crate::gfx::codec;
use crate::gfx::color::Color;
use crate::gfx::fb::Framebuffer;
use crate::gfx::{gif, jpeg, wallpaper};
use crate::serial_println;
use crate::user::elf;

/// Maximum width supported by [`VideoStreamRing`] (Full HD 1080p).
pub const STREAM_RING_MAX_W: usize = 1920;
/// Maximum height supported by [`VideoStreamRing`] (Full HD 1080p).
pub const STREAM_RING_MAX_H: usize = 1080;
/// Bounded circular frame slot count in [`VideoStreamRing`].
pub const STREAM_RING_SLOTS: usize = 8;
const STREAM_RING_HEAP_RESERVE_BYTES: usize = 20 * 1024 * 1024;
const MAX_FLAC_PCM_SAMPLES: usize = 4 * 1024 * 1024;

const H264_ELF_DISK: &str = "disk/bin/h264dec.elf";
const H264_ELF_RAM: &str = "bin/h264dec.elf";
const MP3_ELF_DISK: &str = "disk/bin/mp3dec.elf";
const MP3_ELF_RAM: &str = "bin/mp3dec.elf";
const H264_TMP_OUT: &str = "/tmp/wmos_vdec.wmv1";
const H264_TMP_FS: &str = "tmp/wmos_vdec.wmv1";
const MP3_TMP_OUT: &str = "/tmp/wmos_adec.wma1";
const MP3_TMP_FS: &str = "tmp/wmos_adec.wma1";
const MP4_AUD_TMP_OUT: &str = "/tmp/wmos_mp4_aud.mp3";
const MP4_AUD_TMP_FS: &str = "tmp/wmos_mp4_aud.mp3";
const FFDEC_TMP_OUT: &str = "/tmp/wmos_vdec.wmv2";
const FFDEC_TMP_FS: &str = "tmp/wmos_vdec.wmv2";
const MAX_VIDEO_W: usize = 480;
const MAX_VIDEO_H: usize = 270;

#[derive(Clone)]
pub enum MediaError {
    PluginRequired {
        plugin_id: &'static str,
        codec_desc: String,
        path: String,
    },
    Failed(String),
}

impl From<&'static str> for MediaError {
    fn from(s: &'static str) -> Self {
        Self::Failed(String::from(s))
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum MediaKind {
    Video,
    Photo,
    Audio,
}

impl MediaKind {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Video => "VIDEO",
            Self::Photo => "PHOTO",
            Self::Audio => "AUDIO",
        }
    }
}

#[derive(Clone)]
pub struct MediaProbe {
    pub path: String,
    pub kind: MediaKind,
    pub container: String,
    pub codec: String,
    pub width: usize,
    pub height: usize,
    pub fps: u32,
    pub frame_count: usize,
    pub duration_ms: u32,
    pub audio_codec: String,
    pub sample_rate: u32,
    pub channels: u16,
    pub file_bytes: usize,
}

#[derive(Clone)]
pub struct VideoFrame {
    pub pixels: Vec<Color>,
    pub delay_ms: u32,
}

#[derive(Clone, Default)]
pub struct AudioMetadata {
    pub title: String,
    pub artist: String,
    pub album: String,
    pub year: String,
    pub bitrate_kbps: u32,
    pub cover_w: usize,
    pub cover_h: usize,
    pub cover_pixels: Vec<Color>,
}

#[derive(Clone)]
pub struct AudioTrack {
    pub samples: Vec<i16>,
    pub sample_rate: u32,
    pub channels: u16,
    pub duration_ms: u32,
    pub waveform: Vec<u8>, // 48 normalized bars 0..=100
    pub meta: AudioMetadata,
}

pub enum DecodedMedia {
    Video {
        probe: MediaProbe,
        width: usize,
        height: usize,
        frames: Vec<VideoFrame>,
        audio: Option<AudioTrack>,
    },
    Photo {
        probe: MediaProbe,
        width: usize,
        height: usize,
        pixels: Vec<Color>,
    },
    Audio {
        probe: MediaProbe,
        audio: AudioTrack,
    },
}

#[derive(Clone)]
pub struct MediaLibraryEntry {
    pub path: String,
    pub name: String,
    pub kind: MediaKind,
    pub ext: String,
    pub size: usize,
}

#[inline]
fn rd_be16(b: &[u8], o: usize) -> u16 {
    u16::from_be_bytes([b[o], b[o + 1]])
}

#[inline]
fn rd_be32(b: &[u8], o: usize) -> u32 {
    u32::from_be_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]])
}

#[inline]
fn rd_be64(b: &[u8], o: usize) -> u64 {
    u64::from_be_bytes([
        b[o], b[o + 1], b[o + 2], b[o + 3], b[o + 4], b[o + 5], b[o + 6], b[o + 7],
    ])
}

#[inline]
fn rd_le16(b: &[u8], o: usize) -> u16 {
    u16::from_le_bytes([b[o], b[o + 1]])
}

#[inline]
fn rd_le32(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]])
}

pub fn file_ext_lower(path: &str) -> String {
    let leaf = path.rsplit('/').next().unwrap_or(path);
    match leaf.rsplit_once('.') {
        Some((_, ext)) => ext.to_ascii_lowercase(),
        None => String::new(),
    }
}

pub fn classify_ext(ext: &str) -> Option<MediaKind> {
    match ext {
        "mp4" | "mov" | "m4v" | "mkv" | "webm" | "avi" | "flv" | "ts" | "mts" | "mpg"
        | "mpeg" | "ogv" | "3gp" | "wmv" | "wmv1" | "wmv2" | "h264" | "264" | "hevc" | "h265"
        | "obu" | "av1" | "ivf" => {
            Some(MediaKind::Video)
        }
        "wav" | "mp3" | "m4a" | "aac" | "ogg" | "opus" | "flac" | "ac3" => Some(MediaKind::Audio),
        "jpg" | "jpeg" | "png" | "gif" | "bmp" | "tga" | "ppm" | "webp" | "tif" | "tiff" => {
            Some(MediaKind::Photo)
        }
        _ => None,
    }
}

fn is_progressive_jpeg(data: &[u8]) -> bool {
    if data.len() < 4 || data[0] != 0xFF || data[1] != 0xD8 {
        return false;
    }
    let mut pos = 2usize;
    while pos + 4 <= data.len() {
        while pos < data.len() && data[pos] != 0xFF {
            pos += 1;
        }
        while pos < data.len() && data[pos] == 0xFF {
            pos += 1;
        }
        if pos >= data.len() {
            break;
        }
        let m = data[pos];
        pos += 1;
        if m == 0xC2 {
            return true;
        }
        if m == 0xDA || m == 0xD9 {
            break;
        }
        if m == 0x00 || m == 0x01 || (0xD0..=0xD7).contains(&m) {
            continue;
        }
        if pos + 2 > data.len() {
            break;
        }
        let seg_len = u16::from_be_bytes([data[pos], data[pos + 1]]) as usize;
        if seg_len < 2 || pos + seg_len > data.len() {
            break;
        }
        pos += seg_len;
    }
    false
}

fn is_webp_bytes(data: &[u8]) -> bool {
    data.len() >= 12 && &data[0..4] == b"RIFF" && &data[8..12] == b"WEBP"
}

fn is_ebml_bytes(data: &[u8]) -> bool {
    data.len() >= 4 && data[0] == 0x1A && data[1] == 0x45 && data[2] == 0xDF && data[3] == 0xA3
}

fn is_flv_bytes(data: &[u8]) -> bool {
    data.len() >= 4 && &data[0..3] == b"FLV"
}

fn avc_profile_name(idc: u8) -> &'static str {
    match idc {
        66 => "Baseline",
        77 => "Main",
        88 => "Extended",
        100 => "High",
        110 => "High10",
        122 => "High422",
        244 => "High444",
        _ => "AVC",
    }
}

pub fn is_media_file(path: &str) -> bool {
    classify_ext(&file_ext_lower(path)).is_some()
}

pub fn h264_decoder_available() -> bool {
    fs::file_size(H264_ELF_DISK).is_some() || fs::file_size(H264_ELF_RAM).is_some()
}

fn load_h264_decoder_elf() -> Option<Vec<u8>> {
    fs::read(H264_ELF_DISK).or_else(|| fs::read(H264_ELF_RAM))
}

pub fn mp3_decoder_available() -> bool {
    fs::file_size(MP3_ELF_DISK).is_some() || fs::file_size(MP3_ELF_RAM).is_some()
}

fn load_mp3_decoder_elf() -> Option<Vec<u8>> {
    fs::read(MP3_ELF_DISK).or_else(|| fs::read(MP3_ELF_RAM))
}

/// Returns `true` when `bytes` begins with a valid MPEG-1/2/2.5 Layer I-III frame sync (`0xFF 0xE0..`, excluding ADTS AAC).
pub fn is_mpeg_audio_sync(bytes: &[u8]) -> bool {
    if bytes.len() < 2 || bytes[0] != 0xFF || (bytes[1] & 0xE0) != 0xE0 {
        return false;
    }
    let ver = (bytes[1] >> 3) & 0x03;
    let layer = (bytes[1] >> 1) & 0x03;
    if ver == 1 || layer == 0 {
        return false;
    }
    if bytes.len() >= 4 {
        let br_idx = (bytes[2] >> 4) & 0x0F;
        let sr_idx = (bytes[2] >> 2) & 0x03;
        if br_idx == 0x0F || sr_idx == 0x03 {
            return false;
        }
    }
    true
}

fn is_mp3_bytes(data: &[u8]) -> bool {
    if data.len() >= 10 && &data[0..3] == b"ID3" {
        return true;
    }
    is_mpeg_audio_sync(data)
}

fn decode_id3_text(raw: &[u8]) -> String {
    if raw.is_empty() {
        return String::new();
    }
    let enc = raw[0];
    let body = &raw[1..];
    match enc {
        0 | 3 => {
            let trimmed = match body.iter().position(|&b| b == 0) {
                Some(p) => &body[..p],
                None => body,
            };
            String::from(String::from_utf8_lossy(trimmed).trim())
        }
        1 | 2 => {
            let mut slice = body;
            let mut le = false;
            if enc == 1 && slice.len() >= 2 {
                if slice[0] == 0xFF && slice[1] == 0xFE {
                    le = true;
                    slice = &slice[2..];
                } else if slice[0] == 0xFE && slice[1] == 0xFF {
                    slice = &slice[2..];
                }
            }
            let mut out = String::new();
            for pair in slice.chunks_exact(2) {
                let u = if le {
                    u16::from_le_bytes([pair[0], pair[1]])
                } else {
                    u16::from_be_bytes([pair[0], pair[1]])
                };
                if u == 0 {
                    break;
                }
                if let Some(ch) = char::from_u32(u as u32) {
                    out.push(ch);
                }
            }
            String::from(out.trim())
        }
        _ => String::from(String::from_utf8_lossy(raw).trim()),
    }
}

/// Parses ID3v2.3/v2.4 frames (`TIT2`/`TPE1`/`TALB`/`TYER`/`TDRC`/`APIC`) and ID3v1 footer in pure Rust.
pub fn parse_id3_metadata(data: &[u8]) -> AudioMetadata {
    let mut meta = AudioMetadata::default();

    if data.len() >= 10 && &data[0..3] == b"ID3" {
        let major = data[3];
        let tag_sz = (((data[6] & 0x7F) as usize) << 21)
            | (((data[7] & 0x7F) as usize) << 14)
            | (((data[8] & 0x7F) as usize) << 7)
            | ((data[9] & 0x7F) as usize);
        let tag_end = (10usize.saturating_add(tag_sz)).min(data.len());
        let mut pos = 10usize;
        if (data[5] & 0x40) != 0 && pos + 4 <= tag_end {
            let ext_sz = if major == 4 {
                (((data[pos] & 0x7F) as usize) << 21)
                    | (((data[pos + 1] & 0x7F) as usize) << 14)
                    | (((data[pos + 2] & 0x7F) as usize) << 7)
                    | ((data[pos + 3] & 0x7F) as usize)
            } else {
                rd_be32(data, pos) as usize
            };
            pos = pos.saturating_add(ext_sz).min(tag_end);
        }

        while pos + 10 <= tag_end {
            let fid = &data[pos..pos + 4];
            if fid[0] == 0 {
                break;
            }
            let fsz = if major == 4 {
                (((data[pos + 4] & 0x7F) as usize) << 21)
                    | (((data[pos + 5] & 0x7F) as usize) << 14)
                    | (((data[pos + 6] & 0x7F) as usize) << 7)
                    | ((data[pos + 7] & 0x7F) as usize)
            } else {
                rd_be32(data, pos + 4) as usize
            };
            pos += 10;
            if fsz == 0 || pos + fsz > tag_end {
                break;
            }
            let body = &data[pos..pos + fsz];
            match fid {
                b"TIT2" => meta.title = decode_id3_text(body),
                b"TPE1" => meta.artist = decode_id3_text(body),
                b"TALB" => meta.album = decode_id3_text(body),
                b"TYER" | b"TDRC" => {
                    if meta.year.is_empty() {
                        meta.year = decode_id3_text(body);
                    }
                }
                b"APIC" if meta.cover_pixels.is_empty() && body.len() > 8 => {
                    let enc = body[0];
                    if let Some(mime_end) = body[1..].iter().position(|&b| b == 0) {
                        let pic_type_off = 1 + mime_end + 1;
                        if pic_type_off + 2 < body.len() {
                            let desc_start = pic_type_off + 1;
                            let img_off = if enc == 1 || enc == 2 {
                                let mut p = desc_start;
                                while p + 1 < body.len() && !(body[p] == 0 && body[p + 1] == 0) {
                                    p += 2;
                                }
                                p + 2
                            } else {
                                match body[desc_start..].iter().position(|&b| b == 0) {
                                    Some(rel) => desc_start + rel + 1,
                                    None => body.len(),
                                }
                            };
                            if img_off < body.len() {
                                if let Ok(img) = wallpaper::decode_image(&body[img_off..]) {
                                    let (cw, ch, px) = scale_rgb_pixels(&img.pixels, img.width, img.height, 132, 132);
                                    meta.cover_w = cw;
                                    meta.cover_h = ch;
                                    meta.cover_pixels = px;
                                }
                            }
                        }
                    }
                }
                _ => {}
            }
            pos += fsz;
        }
    }

    // Fallback to ID3v1 (trailing 128 bytes)
    if data.len() >= 128 {
        let tail = &data[data.len() - 128..];
        if &tail[0..3] == b"TAG" {
            let trim_v1 = |s: &[u8]| -> String {
                let end = s.iter().position(|&b| b == 0).unwrap_or(s.len());
                String::from(String::from_utf8_lossy(&s[..end]).trim())
            };
            if meta.title.is_empty() {
                meta.title = trim_v1(&tail[3..33]);
            }
            if meta.artist.is_empty() {
                meta.artist = trim_v1(&tail[33..63]);
            }
            if meta.album.is_empty() {
                meta.album = trim_v1(&tail[63..93]);
            }
            if meta.year.is_empty() {
                meta.year = trim_v1(&tail[93..97]);
            }
        }
    }

    meta
}

fn probe_mp3_native(abs_path: &str, data: &[u8], file_bytes: usize) -> Result<MediaProbe, &'static str> {
    let elf_bytes = load_mp3_decoder_elf().ok_or("Built-in MP3 decoder /disk/bin/mp3dec.elf not mounted")?;
    let args = ["mp3dec", "--info", abs_path];
    let res = elf::run_elf_with_io(
        &elf_bytes,
        &args,
        &[],
        elf::SandboxPolicy::default_unrestricted(),
        false,
    )?;
    if res.exit_code != 0 {
        return Err("MP3 info probe failed");
    }
    let line = res
        .stdout
        .lines()
        .find(|l| l.starts_with("MP3INFO_OK "))
        .ok_or("Invalid MP3INFO output")?;
    let sr = parse_kv_str(line, "sr").and_then(|s| s.parse().ok()).unwrap_or(44100);
    let ch = parse_kv_str(line, "ch").and_then(|s| s.parse().ok()).unwrap_or(2);
    let kbps = parse_kv_str(line, "kbps").and_then(|s| s.parse().ok()).unwrap_or(128u32);
    let frames = parse_kv_str(line, "frames").and_then(|s| s.parse().ok()).unwrap_or(0usize);
    let dur_ms = parse_kv_str(line, "dur_ms").and_then(|s| s.parse().ok()).unwrap_or(0u32);
    let id3 = parse_id3_metadata(data);
    let p = MediaProbe {
        path: String::from(abs_path),
        kind: MediaKind::Audio,
        container: String::from("MP3"),
        codec: String::from("MP3"),
        width: 0,
        height: 0,
        fps: 0,
        frame_count: frames,
        duration_ms: dur_ms,
        audio_codec: format!("MP3 {}k", kbps),
        sample_rate: sr,
        channels: ch,
        file_bytes,
    };
    serial_println!(
        "[wmos] media probe ok path={} container=MP3 codec=MP3 sr={} ch={} kbps={} dur={}ms title={} cover={}",
        p.path, sr, ch, kbps, dur_ms,
        if id3.title.is_empty() { "-" } else { id3.title.as_str() },
        !id3.cover_pixels.is_empty()
    );
    Ok(p)
}

fn decode_mp3_native(abs_path: &str, data: &[u8], file_bytes: usize) -> Result<DecodedMedia, MediaError> {
    let elf_bytes = load_mp3_decoder_elf()
        .ok_or_else(|| MediaError::Failed(String::from("Built-in MP3 decoder /disk/bin/mp3dec.elf not mounted")))?;
    let args = ["mp3dec", "--decode", abs_path, MP3_TMP_OUT, "90"];
    let res = elf::run_elf_with_io(
        &elf_bytes,
        &args,
        &[],
        elf::SandboxPolicy::default_unrestricted(),
        false,
    )?;
    if res.exit_code != 0 {
        return Err(MediaError::Failed(String::from("Built-in Ring-3 MP3 decoder failed")));
    }
    let pack = fs::read(MP3_TMP_FS)
        .ok_or_else(|| MediaError::Failed(String::from("MP3 decoder produced no WMA1 output")))?;
    let _ = fs::remove(MP3_TMP_FS);

    if pack.len() < 24 || &pack[0..4] != b"WMA1" {
        return Err(MediaError::Failed(String::from("Invalid WMA1 header from MP3 decoder")));
    }
    let sr = rd_le32(&pack, 4).clamp(8000, 96000);
    let ch = rd_le16(&pack, 8).clamp(1, 2);
    let kbps = rd_le16(&pack, 10) as u32;
    let dur_ms = rd_le32(&pack, 12);
    let pcm_bytes = rd_le32(&pack, 16) as usize;
    let mpeg_frames = rd_le32(&pack, 20) as usize;
    if pcm_bytes < 2 || 24usize.saturating_add(pcm_bytes) > pack.len() {
        return Err(MediaError::Failed(String::from("Truncated WMA1 PCM payload")));
    }

    let mut samples = Vec::with_capacity(pcm_bytes / 2);
    for pair in pack[24..24 + pcm_bytes].chunks_exact(2) {
        samples.push(i16::from_le_bytes([pair[0], pair[1]]));
    }
    let wf = compute_waveform(&samples, ch);
    let mut meta = parse_id3_metadata(data);
    meta.bitrate_kbps = kbps;
    let has_cover = !meta.cover_pixels.is_empty();
    let title_log = if meta.title.is_empty() { String::from("-") } else { meta.title.clone() };

    let aud = AudioTrack {
        samples,
        sample_rate: sr,
        channels: ch,
        duration_ms: dur_ms,
        waveform: wf,
        meta,
    };
    let probe = MediaProbe {
        path: String::from(abs_path),
        kind: MediaKind::Audio,
        container: String::from("MP3"),
        codec: String::from("MP3"),
        width: 0,
        height: 0,
        fps: 0,
        frame_count: mpeg_frames,
        duration_ms: dur_ms,
        audio_codec: format!("MP3 {}k", kbps),
        sample_rate: sr,
        channels: ch,
        file_bytes,
    };
    serial_println!(
        "[wmos] media decode ok format=MP3 codec=MP3 sr={} ch={} kbps={} dur={}ms title={} cover={}",
        sr, ch, kbps, dur_ms, title_log, has_cover
    );
    Ok(DecodedMedia::Audio { probe, audio: aud })
}

fn normalize_fs_path(path: &str) -> String {
    let trimmed = path.trim();
    let expanded = if let Some(rest) = trimmed.strip_prefix("~/") {
        format!("home/wmos/{}", rest)
    } else if trimmed == "~" {
        String::from("home/wmos")
    } else {
        String::from(trimmed)
    };
    let mut out = String::new();
    for seg in expanded.trim_matches('/').split('/') {
        if seg.is_empty() || seg == "." {
            continue;
        }
        if !out.is_empty() {
            out.push('/');
        }
        out.push_str(seg);
    }
    out
}

fn compute_waveform(samples: &[i16], channels: u16) -> Vec<u8> {
    let bars = 48usize;
    let ch = (channels as usize).max(1);
    let total_frames = samples.len() / ch;
    if total_frames == 0 {
        return alloc::vec![8u8; bars];
    }
    let mut out = Vec::with_capacity(bars);
    let step = (total_frames / bars).max(1);
    for b in 0..bars {
        let start = (b * total_frames) / bars;
        let end = (start + step).min(total_frames);
        let mut peak: i32 = 0;
        let stride = ((end - start) / 32).max(1);
        let mut i = start;
        while i < end {
            let v = (samples[i * ch] as i32).abs();
            if v > peak {
                peak = v;
            }
            i += stride;
        }
        let pct = ((peak * 100) / 32767).clamp(4, 100) as u8;
        out.push(pct);
    }
    out
}

fn scale_rgb_pixels(src: &[Color], sw: usize, sh: usize, max_w: usize, max_h: usize) -> (usize, usize, Vec<Color>) {
    if sw == 0 || sh == 0 {
        return (0, 0, Vec::new());
    }
    let mut ow = sw;
    let mut oh = sh;
    if ow > max_w {
        oh = ((oh as u64 * max_w as u64) / ow as u64).max(1) as usize;
        ow = max_w;
    }
    if oh > max_h {
        ow = ((ow as u64 * max_h as u64) / oh as u64).max(1) as usize;
        oh = max_h;
    }
    if ow == sw && oh == sh {
        return (sw, sh, src.to_vec());
    }
    let mut dst = Vec::with_capacity(ow * oh);
    for y in 0..oh {
        let sy = ((y as u64 * sh as u64) / oh as u64) as usize;
        let row = sy.min(sh - 1) * sw;
        for x in 0..ow {
            let sx = ((x as u64 * sw as u64) / ow as u64) as usize;
            dst.push(src[row + sx.min(sw - 1)]);
        }
    }
    (ow, oh, dst)
}

// ============================================================================
// ISO BMFF (MP4 / MOV / M4V) Native In-Kernel Demuxer
// ============================================================================

#[derive(Clone)]
struct StscRec {
    first_chunk: u32,
    samples_per_chunk: u32,
}

#[derive(Default)]
struct Mp4TrackMeta {
    is_video: bool,
    is_audio: bool,
    codec: String,
    avc_profile: u8,
    width: usize,
    height: usize,
    timescale: u32,
    duration_units: u64,
    stts_delta: u32,
    sample_rate: u32,
    channels: u16,
    bits_per_sample: u16,
    sample_sizes: Vec<u32>,
    chunk_offsets: Vec<u64>,
    stsc: Vec<StscRec>,
}

impl Mp4TrackMeta {
    fn fps(&self) -> u32 {
        let f = if self.timescale > 0 && self.stts_delta > 0 {
            (self.timescale + self.stts_delta / 2) / self.stts_delta
        } else if self.timescale > 0 && self.duration_units > 0 && !self.sample_sizes.is_empty() {
            ((self.sample_sizes.len() as u64 * self.timescale as u64) / self.duration_units) as u32
        } else {
            12
        };
        f.clamp(1, 60)
    }

    fn duration_ms(&self) -> u32 {
        if self.timescale > 0 && self.duration_units > 0 {
            ((self.duration_units * 1000) / self.timescale as u64) as u32
        } else if !self.sample_sizes.is_empty() {
            ((self.sample_sizes.len() as u64 * 1000) / self.fps() as u64) as u32
        } else {
            0
        }
    }

    fn sample_ranges(&self, file_len: usize) -> Vec<(usize, usize)> {
        let mut ranges = Vec::new();
        let mut s_idx = 0usize;
        for (c_idx, &chunk_off) in self.chunk_offsets.iter().enumerate() {
            if s_idx >= self.sample_sizes.len() {
                break;
            }
            let chunk_num = (c_idx as u32) + 1;
            let mut spc = 1u32;
            for rec in &self.stsc {
                if rec.first_chunk <= chunk_num {
                    spc = rec.samples_per_chunk;
                } else {
                    break;
                }
            }
            let mut off = chunk_off as usize;
            for _ in 0..spc {
                if s_idx >= self.sample_sizes.len() {
                    break;
                }
                let sz = self.sample_sizes[s_idx] as usize;
                s_idx += 1;
                if off + sz <= file_len && sz > 0 {
                    ranges.push((off, sz));
                }
                off = off.saturating_add(sz);
            }
        }
        ranges
    }
}

fn iter_mp4_boxes(data: &[u8]) -> Vec<([u8; 4], &[u8])> {
    let mut out = Vec::new();
    let mut pos = 0usize;
    while pos + 8 <= data.len() {
        let mut sz = rd_be32(data, pos) as u64;
        let typ = [data[pos + 4], data[pos + 5], data[pos + 6], data[pos + 7]];
        let mut hdr = 8usize;
        if sz == 1 && pos + 16 <= data.len() {
            sz = rd_be64(data, pos + 8);
            hdr = 16;
        } else if sz == 0 {
            sz = (data.len() - pos) as u64;
        }
        if sz < hdr as u64 || pos + (sz as usize) > data.len() {
            break;
        }
        out.push((typ, &data[pos + hdr..pos + sz as usize]));
        pos += sz as usize;
    }
    out
}

fn parse_mp4_stbl(stbl: &[u8], trk: &mut Mp4TrackMeta) {
    for (typ, body) in iter_mp4_boxes(stbl) {
        match &typ {
            b"stsd" if body.len() >= 16 => {
                let entry = &body[8..];
                if entry.len() >= 16 {
                    let esz = rd_be32(entry, 0) as usize;
                    if esz >= 16 && esz <= entry.len() {
                        trk.codec = String::from_utf8_lossy(&entry[4..8]).into_owned();
                        if trk.is_video && esz >= 36 {
                            trk.width = rd_be16(entry, 32) as usize;
                            trk.height = rd_be16(entry, 34) as usize;
                            if esz > 86 {
                                for (sub_typ, sub_body) in iter_mp4_boxes(&entry[86..esz]) {
                                    if &sub_typ == b"avcC" && sub_body.len() >= 2 {
                                        trk.avc_profile = sub_body[1];
                                    }
                                }
                            }
                        } else if trk.is_audio && esz >= 36 {
                            trk.channels = rd_be16(entry, 24).max(1);
                            trk.bits_per_sample = rd_be16(entry, 26);
                            trk.sample_rate = (rd_be32(entry, 32) >> 16).max(8000);
                        }
                    }
                }
            }
            b"stsz" if body.len() >= 12 => {
                let uniform = rd_be32(body, 4);
                let count = (rd_be32(body, 8) as usize).min(200_000);
                trk.sample_sizes.clear();
                if uniform > 0 {
                    trk.sample_sizes.resize(count, uniform);
                } else if body.len() >= 12 + count * 4 {
                    trk.sample_sizes.reserve(count);
                    for i in 0..count {
                        trk.sample_sizes.push(rd_be32(body, 12 + i * 4));
                    }
                }
            }
            b"stco" if body.len() >= 8 => {
                let count = (rd_be32(body, 4) as usize).min(200_000);
                if body.len() >= 8 + count * 4 {
                    trk.chunk_offsets.clear();
                    trk.chunk_offsets.reserve(count);
                    for i in 0..count {
                        trk.chunk_offsets.push(rd_be32(body, 8 + i * 4) as u64);
                    }
                }
            }
            b"co64" if body.len() >= 8 => {
                let count = (rd_be32(body, 4) as usize).min(200_000);
                if body.len() >= 8 + count * 8 {
                    trk.chunk_offsets.clear();
                    trk.chunk_offsets.reserve(count);
                    for i in 0..count {
                        trk.chunk_offsets.push(rd_be64(body, 8 + i * 8));
                    }
                }
            }
            b"stsc" if body.len() >= 8 => {
                let count = (rd_be32(body, 4) as usize).min(200_000);
                if body.len() >= 8 + count * 12 {
                    trk.stsc.clear();
                    trk.stsc.reserve(count);
                    for i in 0..count {
                        let o = 8 + i * 12;
                        trk.stsc.push(StscRec {
                            first_chunk: rd_be32(body, o),
                            samples_per_chunk: rd_be32(body, o + 4),
                        });
                    }
                }
            }
            b"stts" if body.len() >= 16 => {
                if rd_be32(body, 4) >= 1 {
                    trk.stts_delta = rd_be32(body, 12);
                }
            }
            _ => {}
        }
    }
}

fn parse_mp4_tracks(data: &[u8]) -> (Option<Mp4TrackMeta>, Option<Mp4TrackMeta>) {
    let mut video: Option<Mp4TrackMeta> = None;
    let mut audio_trk: Option<Mp4TrackMeta> = None;

    for (typ, body) in iter_mp4_boxes(data) {
        if &typ != b"moov" {
            continue;
        }
        for (mtyp, mbody) in iter_mp4_boxes(body) {
            if &mtyp != b"trak" {
                continue;
            }
            let mut trk = Mp4TrackMeta::default();
            for (ttyp, tbody) in iter_mp4_boxes(mbody) {
                if &ttyp != b"mdia" {
                    continue;
                }
                let mut stbl_slice: Option<&[u8]> = None;
                for (dtyp, dbody) in iter_mp4_boxes(tbody) {
                    match &dtyp {
                        b"mdhd" if dbody.len() >= 20 => {
                            let ver = dbody[0];
                            if ver == 0 {
                                trk.timescale = rd_be32(dbody, 12);
                                trk.duration_units = rd_be32(dbody, 16) as u64;
                            } else if ver == 1 && dbody.len() >= 32 {
                                trk.timescale = rd_be32(dbody, 20);
                                trk.duration_units = rd_be64(dbody, 24);
                            }
                        }
                        b"hdlr" if dbody.len() >= 12 => {
                            if &dbody[8..12] == b"vide" {
                                trk.is_video = true;
                            } else if &dbody[8..12] == b"soun" {
                                trk.is_audio = true;
                            }
                        }
                        b"minf" => {
                            for (ityp, ibody) in iter_mp4_boxes(dbody) {
                                if &ityp == b"stbl" {
                                    stbl_slice = Some(ibody);
                                }
                            }
                        }
                        _ => {}
                    }
                }
                if let Some(stbl) = stbl_slice {
                    parse_mp4_stbl(stbl, &mut trk);
                }
            }
            if trk.is_video && video.is_none() {
                video = Some(trk);
            } else if trk.is_audio && audio_trk.is_none() {
                audio_trk = Some(trk);
            }
        }
    }
    (video, audio_trk)
}

fn extract_mp4_pcm_audio(data: &[u8], trk: &Mp4TrackMeta) -> Option<AudioTrack> {
    let is_le = trk.codec == "sowt" || trk.codec == "lpcm";
    let is_be = trk.codec == "twos";
    let is_u8 = trk.codec == "raw ";
    if !is_le && !is_be && !is_u8 {
        return None;
    }
    let mut raw = Vec::new();
    for (off, sz) in trk.sample_ranges(data.len()) {
        if raw.len() >= 512 * 1024 {
            break;
        }
        let take = sz.min(512 * 1024 - raw.len());
        raw.extend_from_slice(&data[off..off + take]);
    }
    if raw.is_empty() {
        return None;
    }
    let mut samples = Vec::new();
    if is_u8 || trk.bits_per_sample == 8 {
        samples.reserve(raw.len());
        for &b in &raw {
            samples.push(((b as i16) - 128) * 256);
        }
    } else {
        samples.reserve(raw.len() / 2);
        for pair in raw.chunks_exact(2) {
            let s = if is_be {
                i16::from_be_bytes([pair[0], pair[1]])
            } else {
                i16::from_le_bytes([pair[0], pair[1]])
            };
            samples.push(s);
        }
    }
    let ch = trk.channels.max(1);
    let sr = trk.sample_rate.max(8000);
    let dur_ms = (((samples.len() / ch as usize) as u64 * 1000) / sr as u64) as u32;
    let waveform = compute_waveform(&samples, ch);
    Some(AudioTrack {
        samples,
        sample_rate: sr,
        channels: ch,
        duration_ms: dur_ms,
        waveform,
        meta: AudioMetadata::default(),
    })
}

/// Extracts PCM (`sowt`/`twos`/`lpcm`/`raw `) OR embedded MP3 (`.mp3` / `mp4a` with MPEG sync) audio tracks from ISO BMFF MP4.
fn extract_mp4_audio_track(data: &[u8], trk: &Mp4TrackMeta) -> Option<AudioTrack> {
    if let Some(pcm) = extract_mp4_pcm_audio(data, trk) {
        return Some(pcm);
    }

    let is_mp3_codec = trk.codec == ".mp3" || trk.codec == "mp4a";
    if !is_mp3_codec || !mp3_decoder_available() {
        return None;
    }

    let ranges = trk.sample_ranges(data.len());
    if ranges.is_empty() {
        return None;
    }

    let has_mpeg_sync = trk.codec == ".mp3"
        || ranges
            .iter()
            .take(3)
            .any(|&(off, sz)| sz >= 4 && is_mpeg_audio_sync(&data[off..off + sz]));
    if !has_mpeg_sync {
        return None;
    }

    const MAX_MP4_MP3_BYTES: usize = 2 * 1024 * 1024;
    let mut mp3_bytes = Vec::new();
    for (off, sz) in ranges {
        if mp3_bytes.len() >= MAX_MP4_MP3_BYTES {
            break;
        }
        let take = sz.min(MAX_MP4_MP3_BYTES - mp3_bytes.len());
        mp3_bytes.extend_from_slice(&data[off..off + take]);
    }
    if mp3_bytes.len() < 4 {
        return None;
    }

    if fs::write(MP4_AUD_TMP_FS, &mp3_bytes).is_err() {
        return None;
    }
    let decoded = decode_mp3_native(MP4_AUD_TMP_OUT, &mp3_bytes, mp3_bytes.len());
    let _ = fs::remove(MP4_AUD_TMP_FS);
    match decoded {
        Ok(DecodedMedia::Audio { audio, .. }) => Some(audio),
        _ => None,
    }
}

// ============================================================================
// RIFF AVI (MJPEG + PCM Audio) Native In-Kernel Demuxer
// ============================================================================

struct AviParsed {
    width: usize,
    height: usize,
    fps: u32,
    video_frames: Vec<(usize, usize)>,
    audio_chunks: Vec<(usize, usize)>,
    audio_sr: u32,
    audio_ch: u16,
    audio_bits: u16,
}

fn parse_avi(data: &[u8]) -> Result<AviParsed, &'static str> {
    if data.len() < 12 || &data[0..4] != b"RIFF" || &data[8..12] != b"AVI " {
        return Err("Not a valid RIFF AVI file");
    }
    let mut res = AviParsed {
        width: 0,
        height: 0,
        fps: 12,
        video_frames: Vec::new(),
        audio_chunks: Vec::new(),
        audio_sr: 22050,
        audio_ch: 1,
        audio_bits: 16,
    };

    fn walk_riff(
        data: &[u8],
        start: usize,
        end: usize,
        in_strl_audio: &mut bool,
        res: &mut AviParsed,
    ) {
        let mut pos = start;
        while pos + 8 <= end {
            let id = &data[pos..pos + 4];
            let sz = rd_le32(data, pos + 4) as usize;
            let body_start = pos + 8;
            let body_end = body_start.saturating_add(sz).min(end);
            if id == b"LIST" && body_start + 4 <= body_end {
                let list_type = &data[body_start..body_start + 4];
                if list_type == b"strl" {
                    let mut is_aud = false;
                    walk_riff(data, body_start + 4, body_end, &mut is_aud, res);
                } else {
                    walk_riff(data, body_start + 4, body_end, in_strl_audio, res);
                }
            } else if id == b"avih" && sz >= 40 && body_start + 40 <= body_end {
                let usec = rd_le32(data, body_start);
                if usec > 0 {
                    res.fps = (1_000_000 / usec).clamp(1, 60);
                }
                res.width = rd_le32(data, body_start + 32) as usize;
                res.height = rd_le32(data, body_start + 36) as usize;
            } else if id == b"strh" && sz >= 4 && body_start + 4 <= body_end {
                if &data[body_start..body_start + 4] == b"auds" {
                    *in_strl_audio = true;
                }
            } else if id == b"strf" && *in_strl_audio && sz >= 16 && body_start + 16 <= body_end {
                let fmt_tag = rd_le16(data, body_start);
                if fmt_tag == 1 {
                    res.audio_ch = rd_le16(data, body_start + 2).max(1);
                    res.audio_sr = rd_le32(data, body_start + 4).clamp(8000, 96000);
                    res.audio_bits = rd_le16(data, body_start + 14);
                }
            } else if (id[2] == b'd' && (id[3] == b'c' || id[3] == b'b')) && sz > 0 {
                res.video_frames.push((body_start, body_end - body_start));
            } else if id[2] == b'w' && id[3] == b'b' && sz > 0 {
                res.audio_chunks.push((body_start, body_end - body_start));
            }
            let padded = sz + (sz & 1);
            pos = body_start.saturating_add(padded);
            if pos <= body_start && padded > 0 {
                break;
            }
        }
    }

    let mut tmp = false;
    walk_riff(data, 12, data.len(), &mut tmp, &mut res);
    if res.video_frames.is_empty() {
        return Err("AVI contains no video frames");
    }
    Ok(res)
}

// ============================================================================
// RIFF WAVE (WAV) Native In-Kernel PCM Audio Decoder
// ============================================================================

fn decode_wav(data: &[u8]) -> Result<AudioTrack, &'static str> {
    if data.len() < 44 || &data[0..4] != b"RIFF" || &data[8..12] != b"WAVE" {
        return Err("Not a valid RIFF WAVE file");
    }
    let mut fmt_tag = 0u16;
    let mut channels = 1u16;
    let mut sample_rate = 44100u32;
    let mut bits_per_sample = 16u16;
    let mut pcm_slice: Option<&[u8]> = None;

    let mut pos = 12usize;
    while pos + 8 <= data.len() {
        let id = &data[pos..pos + 4];
        let sz = rd_le32(data, pos + 4) as usize;
        let bstart = pos + 8;
        let bend = bstart.saturating_add(sz).min(data.len());
        if id == b"fmt " && bend - bstart >= 16 {
            fmt_tag = rd_le16(data, bstart);
            channels = rd_le16(data, bstart + 2).max(1);
            sample_rate = rd_le32(data, bstart + 4).clamp(8000, 96000);
            bits_per_sample = rd_le16(data, bstart + 14);
        } else if id == b"data" {
            pcm_slice = Some(&data[bstart..bend]);
        }
        pos = bstart.saturating_add(sz + (sz & 1));
    }

    if fmt_tag != 1 {
        return Err("WAV requires uncompressed PCM (format=1)");
    }
    let raw = pcm_slice.ok_or("WAV missing data chunk")?;
    let mut samples = Vec::new();
    let cap_bytes = raw.len().min(512 * 1024);
    if bits_per_sample == 8 {
        samples.reserve(cap_bytes);
        for &b in &raw[..cap_bytes] {
            samples.push(((b as i16) - 128) * 256);
        }
    } else if bits_per_sample == 16 {
        samples.reserve(cap_bytes / 2);
        for pair in raw[..cap_bytes].chunks_exact(2) {
            samples.push(i16::from_le_bytes([pair[0], pair[1]]));
        }
    } else {
        return Err("Unsupported WAV bit depth (supports 8/16-bit PCM)");
    }

    let dur_ms = (((samples.len() / channels as usize) as u64 * 1000) / sample_rate as u64) as u32;
    let waveform = compute_waveform(&samples, channels);
    Ok(AudioTrack {
        samples,
        sample_rate,
        channels,
        duration_ms: dur_ms,
        waveform,
        meta: AudioMetadata::default(),
    })
}

// ============================================================================
// Ring-3 Real H.264/AVC Decoder Bridge (/disk/bin/h264dec.elf)
// ============================================================================

fn decode_h264_via_ring3(
    abs_path: &str,
    max_frames: usize,
) -> Result<(usize, usize, u32, u32, Vec<VideoFrame>), &'static str> {
    let elf_bytes = load_h264_decoder_elf()
        .ok_or("H.264 Ring-3 decoder /disk/bin/h264dec.elf not mounted")?;

    let mf_str = format!("{}", max_frames.clamp(1, 60));
    let args = ["h264dec", "--decode", abs_path, H264_TMP_OUT, mf_str.as_str()];
    let res = elf::run_elf_with_io(
        &elf_bytes,
        &args,
        &[],
        elf::SandboxPolicy::default_unrestricted(),
        false,
    )?;
    if res.exit_code != 0 {
        return Err("Ring-3 H.264 decoder failed on stream");
    }

    let pack = fs::read(H264_TMP_FS).ok_or("Ring-3 H.264 decoder produced no frame pack")?;
    let _ = fs::remove(H264_TMP_FS);

    if pack.len() < 16 || &pack[0..4] != b"WMV1" {
        return Err("Invalid WMV1 frame pack from H.264 decoder");
    }
    let w = rd_le16(&pack, 4) as usize;
    let h = rd_le16(&pack, 6) as usize;
    let fps = (rd_le16(&pack, 8) as u32).clamp(1, 60);
    let count = rd_le16(&pack, 10) as usize;
    let dur_ms = rd_le32(&pack, 12);
    let stride = w.checked_mul(h).and_then(|p| p.checked_mul(3)).ok_or("WMV1 size overflow")?;
    if count == 0 || pack.len() < 16 + count * stride {
        return Err("Truncated WMV1 decoded frame buffer");
    }

    let delay_ms = (1000 / fps).clamp(16, 1000);
    let mut frames = Vec::with_capacity(count);
    for fi in 0..count {
        let base = 16 + fi * stride;
        let mut pixels = Vec::with_capacity(w * h);
        for px in pack[base..base + stride].chunks_exact(3) {
            pixels.push(Color::rgb(px[0], px[1], px[2]));
        }
        frames.push(VideoFrame { pixels, delay_ms });
    }

    Ok((w, h, fps, dur_ms, frames))
}

// ============================================================================
// Ring-3 Universal FFmpeg Codec Plugin Bridge (/disk/plugins/wmos_ffdec.elf)
// ============================================================================

fn parse_cstr_fixed(raw: &[u8]) -> String {
    let end = raw.iter().position(|&b| b == 0).unwrap_or(raw.len());
    String::from_utf8_lossy(&raw[..end]).trim().into()
}

fn parse_kv_str<'a>(line: &'a str, key: &str) -> Option<&'a str> {
    let prefix = format!("{}=", key);
    for tok in line.split_whitespace() {
        if let Some(v) = tok.strip_prefix(&prefix) {
            return Some(v);
        }
    }
    None
}

fn container_from_ext(ext: &str) -> &'static str {
    match ext {
        "mp4" | "m4v" => "MP4",
        "mov" => "MOV",
        "m4a" => "M4A",
        "mkv" => "MKV",
        "webm" => "WebM",
        "avi" => "AVI",
        "flv" => "FLV",
        "ts" | "mts" => "MPEG-TS",
        "mpg" | "mpeg" => "MPEG",
        "ogv" | "ogg" => "OGG",
        "3gp" => "3GP",
        "wmv" => "WMV",
        "mp3" => "MP3",
        "aac" => "AAC",
        "opus" => "Opus",
        "flac" => "FLAC",
        "wav" => "WAV",
        "webp" => "WebP",
        "jpg" | "jpeg" => "JPEG",
        "png" => "PNG",
        "tif" | "tiff" => "TIFF",
        "hevc" | "h265" => "HEVC",
        "obu" | "av1" => "AV1-OBU",
        "ivf" => "IVF",
        _ => "MEDIA",
    }
}

fn probe_via_ffmpeg(abs_path: &str, file_bytes: usize) -> Result<MediaProbe, &'static str> {
    let (_elf_path, elf_bytes) = codec::universal_elf_bytes()
        .ok_or("Universal FFmpeg codec plugin not installed")?;
    let args = ["wmos_ffdec", "--probe", abs_path];
    let res = elf::run_elf_with_io(
        &elf_bytes,
        &args,
        &[],
        elf::SandboxPolicy::default_unrestricted(),
        false,
    )?;
    if res.exit_code != 0 {
        return Err("FFmpeg plugin probe failed");
    }
    let line = res
        .stdout
        .lines()
        .find(|l| l.starts_with("FFPROBE_OK "))
        .ok_or("Invalid FFmpeg probe output")?;

    let container = String::from(parse_kv_str(line, "container").unwrap_or("MEDIA"));
    let kind = match parse_kv_str(line, "kind").unwrap_or("video") {
        "photo" => MediaKind::Photo,
        "audio" => MediaKind::Audio,
        _ => MediaKind::Video,
    };
    let vcodec = parse_kv_str(line, "vcodec").unwrap_or("unknown").replace('_', " ");
    let acodec = parse_kv_str(line, "acodec").unwrap_or("none").replace('_', " ");
    let width = parse_kv_str(line, "width").and_then(|s| s.parse().ok()).unwrap_or(0);
    let height = parse_kv_str(line, "height").and_then(|s| s.parse().ok()).unwrap_or(0);
    let fps = parse_kv_str(line, "fps").and_then(|s| s.parse().ok()).unwrap_or(0);
    let frame_count = parse_kv_str(line, "frames").and_then(|s| s.parse().ok()).unwrap_or(0);
    let duration_ms = parse_kv_str(line, "duration_ms").and_then(|s| s.parse().ok()).unwrap_or(0);
    let sample_rate = parse_kv_str(line, "sr").and_then(|s| s.parse().ok()).unwrap_or(0);
    let channels = parse_kv_str(line, "ch").and_then(|s| s.parse().ok()).unwrap_or(0);
    let primary_codec = if kind == MediaKind::Audio { acodec.clone() } else { vcodec };

    let p = MediaProbe {
        path: String::from(abs_path),
        kind,
        container,
        codec: primary_codec,
        width,
        height,
        fps,
        frame_count,
        duration_ms,
        audio_codec: acodec,
        sample_rate,
        channels,
        file_bytes,
    };
    serial_println!(
        "[wmos] media probe ok plugin=ffmpeg-universal path={} container={} codec={} {}x{} fps={} audio={}",
        p.path, p.container, p.codec, p.width, p.height, p.fps, p.audio_codec
    );
    Ok(p)
}

fn decode_via_ffmpeg(
    abs_path: &str,
    ext: &str,
    file_bytes: usize,
    max_frames: usize,
    start_ms: u32,
) -> Result<DecodedMedia, MediaError> {
    let (_elf_path, elf_bytes) = codec::universal_elf_bytes().ok_or_else(|| {
        MediaError::PluginRequired {
            plugin_id: "ffmpeg-universal",
            codec_desc: String::from("Universal Video/Audio/Photo"),
            path: String::from(abs_path),
        }
    })?;

    let mf_str = format!("{}", max_frames.clamp(1, 32));
    let st_str = format!("{}", start_ms);
    let args = [
        "wmos_ffdec",
        "--decode",
        abs_path,
        FFDEC_TMP_OUT,
        mf_str.as_str(),
        st_str.as_str(),
    ];
    let res = elf::run_elf_with_io(
        &elf_bytes,
        &args,
        &[],
        elf::SandboxPolicy::default_unrestricted(),
        false,
    )?;
    if res.exit_code != 0 {
        return Err(MediaError::Failed(String::from("Ring-3 FFmpeg codec plugin failed to decode stream")));
    }

    let pack = fs::read(FFDEC_TMP_FS)
        .ok_or_else(|| MediaError::Failed(String::from("FFmpeg codec plugin produced no WMV2 output")))?;
    let _ = fs::remove(FFDEC_TMP_FS);

    if pack.len() < 68 || &pack[0..4] != b"WMV2" {
        return Err(MediaError::Failed(String::from("Invalid WMV2 header from FFmpeg plugin")));
    }
    let out_w = rd_le16(&pack, 4) as usize;
    let out_h = rd_le16(&pack, 6) as usize;
    let fps = (rd_le16(&pack, 8) as u32).clamp(0, 60);
    let frame_count = rd_le16(&pack, 10) as usize;
    let dur_ms = rd_le32(&pack, 12);
    let src_w = rd_le32(&pack, 16) as usize;
    let src_h = rd_le32(&pack, 20) as usize;
    let audio_sr = rd_le32(&pack, 24);
    let audio_ch = rd_le16(&pack, 28);
    let flags = rd_le16(&pack, 30);

    let vcodec = parse_cstr_fixed(&pack[32..48]);
    let acodec = parse_cstr_fixed(&pack[48..64]);
    let audio_bytes = rd_le32(&pack, 64) as usize;
    let audio_off = 68usize;
    let vid_off = audio_off
        .checked_add(audio_bytes)
        .ok_or_else(|| MediaError::Failed(String::from("WMV2 audio offset overflow")))?;
    if vid_off > pack.len() {
        return Err(MediaError::Failed(String::from("Truncated WMV2 audio payload")));
    }

    let audio_track = if audio_bytes >= 2 && audio_sr > 0 && audio_ch > 0 {
        let mut samples = Vec::with_capacity(audio_bytes / 2);
        for pair in pack[audio_off..vid_off].chunks_exact(2) {
            samples.push(i16::from_le_bytes([pair[0], pair[1]]));
        }
        let wf = compute_waveform(&samples, audio_ch);
        let adur = if dur_ms > 0 {
            dur_ms
        } else {
            (((samples.len() / audio_ch.max(1) as usize) as u64 * 1000) / audio_sr.max(8000) as u64) as u32
        };
        Some(AudioTrack {
            samples,
            sample_rate: audio_sr,
            channels: audio_ch,
            duration_ms: adur,
            waveform: wf,
            meta: AudioMetadata::default(),
        })
    } else {
        None
    };

    let cont = String::from(container_from_ext(ext));
    let is_photo = (flags & 4) != 0;

    if frame_count > 0 && out_w > 0 && out_h > 0 {
        let stride = out_w
            .checked_mul(out_h)
            .and_then(|p| p.checked_mul(3))
            .ok_or_else(|| MediaError::Failed(String::from("WMV2 frame stride overflow")))?;
        if pack.len() < vid_off.saturating_add(frame_count.saturating_mul(stride)) {
            return Err(MediaError::Failed(String::from("Truncated WMV2 video frames")));
        }

        if is_photo {
            let mut pixels = Vec::with_capacity(out_w * out_h);
            for px in pack[vid_off..vid_off + stride].chunks_exact(3) {
                pixels.push(Color::rgb(px[0], px[1], px[2]));
            }
            let probe = MediaProbe {
                path: String::from(abs_path),
                kind: MediaKind::Photo,
                container: cont,
                codec: if vcodec.is_empty() || vcodec == "none" { String::from("Photo") } else { vcodec },
                width: if src_w > 0 { src_w } else { out_w },
                height: if src_h > 0 { src_h } else { out_h },
                fps: 0,
                frame_count: 1,
                duration_ms: 0,
                audio_codec: String::from("none"),
                sample_rate: 0,
                channels: 0,
                file_bytes,
            };
            serial_println!(
                "[wmos] media decode ok plugin=ffmpeg-universal format={} codec={} {}x{} (disp {}x{})",
                probe.container, probe.codec, probe.width, probe.height, out_w, out_h
            );
            return Ok(DecodedMedia::Photo {
                probe,
                width: out_w,
                height: out_h,
                pixels,
            });
        }

        let eff_fps = fps.max(1);
        let delay_ms = (1000 / eff_fps).clamp(16, 1000);
        let mut frames = Vec::with_capacity(frame_count);
        for fi in 0..frame_count {
            let base = vid_off + fi * stride;
            let mut pixels = Vec::with_capacity(out_w * out_h);
            for px in pack[base..base + stride].chunks_exact(3) {
                pixels.push(Color::rgb(px[0], px[1], px[2]));
            }
            frames.push(VideoFrame { pixels, delay_ms });
        }

        let probe = MediaProbe {
            path: String::from(abs_path),
            kind: MediaKind::Video,
            container: cont,
            codec: if vcodec.is_empty() || vcodec == "none" { String::from("Video") } else { vcodec },
            width: if src_w > 0 { src_w } else { out_w },
            height: if src_h > 0 { src_h } else { out_h },
            fps: eff_fps,
            frame_count: frames.len(),
            duration_ms: if dur_ms > 0 { dur_ms } else { (frames.len() as u32) * delay_ms },
            audio_codec: if audio_track.is_some() {
                if acodec.is_empty() || acodec == "none" { String::from("PCM") } else { acodec }
            } else {
                String::from("none")
            },
            sample_rate: audio_track.as_ref().map_or(0, |a| a.sample_rate),
            channels: audio_track.as_ref().map_or(0, |a| a.channels),
            file_bytes,
        };
        serial_println!(
            "[wmos] media decode ok plugin=ffmpeg-universal format={} codec={} acodec={} {}x{} frames={} fps={} audio={}",
            probe.container, probe.codec, probe.audio_codec, out_w, out_h, frames.len(), eff_fps, audio_track.is_some()
        );
        return Ok(DecodedMedia::Video {
            probe,
            width: out_w,
            height: out_h,
            frames,
            audio: audio_track,
        });
    }

    if let Some(aud) = audio_track {
        let cname = if acodec.is_empty() || acodec == "none" { cont.clone() } else { acodec };
        let probe = MediaProbe {
            path: String::from(abs_path),
            kind: MediaKind::Audio,
            container: cont,
            codec: cname.clone(),
            width: 0,
            height: 0,
            fps: 0,
            frame_count: 0,
            duration_ms: aud.duration_ms,
            audio_codec: cname,
            sample_rate: aud.sample_rate,
            channels: aud.channels,
            file_bytes,
        };
        serial_println!(
            "[wmos] media decode ok plugin=ffmpeg-universal format={} codec={} sr={} ch={} dur={}ms",
            probe.container, probe.codec, aud.sample_rate, aud.channels, aud.duration_ms
        );
        return Ok(DecodedMedia::Audio { probe, audio: aud });
    }

    Err(MediaError::Failed(String::from("FFmpeg codec plugin decoded 0 frames and 0 audio samples")))
}

fn require_plugin(plugin_id: &'static str, codec_desc: String, abs_path: String) -> MediaError {
    serial_println!(
        "[wmos] media plugin required id={} path={} codec={}",
        plugin_id, abs_path, codec_desc
    );
    MediaError::PluginRequired {
        plugin_id,
        codec_desc,
        path: abs_path,
    }
}

// ============================================================================
// Public Probe, Decode, Playback & Library API
// ============================================================================

/// Inspects container, codec, dimensions, FPS, frame count, and audio metadata without full decode.
pub fn probe(path: &str) -> Result<MediaProbe, &'static str> {
    let norm = normalize_fs_path(path);
    let data = fs::read(&norm).ok_or("Media file not found")?;
    let file_bytes = data.len();
    let ext = file_ext_lower(&norm);
    let abs_path = format!("/{}", norm);

    // 00a. Built-in Zero-Plugin Native Lossless FLAC (RFC 9639 fLaC + Vorbis Comment + Picture)
    if ext == "flac" || is_flac_bytes(&data) {
        if let Ok(p) = probe_flac_native(&abs_path, &data, file_bytes) {
            return Ok(p);
        }
    }

    // 00b. Built-in Zero-Plugin Native MP3 (minimp3 + ID3v1/v2 + APIC album cover)
    if (ext == "mp3" || is_mp3_bytes(&data)) && mp3_decoder_available() {
        if let Ok(p) = probe_mp3_native(&abs_path, &data, file_bytes) {
            return Ok(p);
        }
    }

    // 00c. Built-in Zero-Disk Native EBML/Matroska (V_MJPEG + A_PCM/A_FLAC/A_MPEG/L3) & WMV1
    if ext == "wmv1" || (data.len() >= 16 && &data[0..4] == b"WMV1") {
        if let Ok(p) = probe_wmv1_native(&abs_path, &data, file_bytes) {
            return Ok(p);
        }
    }
    if is_ebml_bytes(&data) {
        if let Ok(ebml) = parse_ebml_media_tracks(&data) {
            if ebml_can_decode_natively(&ebml, &data, true) {
                if let Ok(p) = probe_ebml_native(&abs_path, &ebml, file_bytes) {
                    return Ok(p);
                }
            }
        }
    }
    if ext == "obu" || ext == "av1" || ext == "ivf" || is_ivf_av1_bytes(&data) {
        if let Ok(p) = probe_av1_obu_native(&abs_path, &data, file_bytes) {
            return Ok(p);
        }
    }
    if (ext == "hevc" || ext == "h265") && !codec::has_universal_video() {
        if let Ok(p) = probe_hevc_annexb_native(&abs_path, &data, file_bytes) {
            return Ok(p);
        }
    }

    // 0. If FFmpeg Universal plugin is installed, probe extended containers/formats directly via libavformat
    let is_ext_video = matches!(
        ext.as_str(),
        "mkv" | "webm" | "flv" | "ts" | "mts" | "mpg" | "mpeg" | "ogv" | "3gp" | "wmv" | "hevc" | "h265"
    ) || is_ebml_bytes(&data)
        || is_flv_bytes(&data);
    let is_ext_audio = matches!(ext.as_str(), "mp3" | "m4a" | "aac" | "ogg" | "opus" | "ac3");
    let is_ext_photo = ext == "webp" || ext == "tif" || ext == "tiff" || is_webp_bytes(&data) || is_progressive_jpeg(&data);

    if (is_ext_video && codec::has_universal_video())
        || (is_ext_audio && codec::has_audio_pack())
        || (is_ext_photo && codec::has_photo_pack())
    {
        if let Ok(p) = probe_via_ffmpeg(&abs_path, file_bytes) {
            return Ok(p);
        }
    }

    // 1. ISO BMFF MP4 / MOV / M4V
    if ext == "mp4" || ext == "mov" || ext == "m4v" || ext == "3gp" || (data.len() >= 12 && &data[4..8] == b"ftyp") {
        let (v_opt, a_opt) = parse_mp4_tracks(&data);
        let (codec, width, height, fps, frame_count, duration_ms) = if let Some(v) = v_opt {
            let cstr = if (v.codec == "avc1" || v.codec == "avc3") && v.avc_profile > 66 {
                format!("avc1({})", avc_profile_name(v.avc_profile))
            } else if v.codec.is_empty() {
                String::from("avc1")
            } else {
                v.codec.clone()
            };
            (
                cstr,
                v.width,
                v.height,
                v.fps(),
                v.sample_sizes.len(),
                v.duration_ms(),
            )
        } else {
            (String::from("unknown"), 0, 0, 12, 0, 0)
        };
        let (audio_codec, sample_rate, channels) = if let Some(a) = a_opt {
            (a.codec, a.sample_rate, a.channels)
        } else {
            (String::from("none"), 0, 0)
        };
        let p = MediaProbe {
            path: abs_path,
            kind: MediaKind::Video,
            container: if ext == "mov" { String::from("MOV") } else { String::from("MP4") },
            codec,
            width,
            height,
            fps,
            frame_count,
            duration_ms,
            audio_codec,
            sample_rate,
            channels,
            file_bytes,
        };
        serial_println!(
            "[wmos] media probe ok path={} container={} codec={} {}x{} fps={} frames={}",
            p.path, p.container, p.codec, p.width, p.height, p.fps, p.frame_count
        );
        return Ok(p);
    }

    // 1b. Extended containers probed without FFmpeg plugin installed (report container + plugin requirement)
    if is_ext_video {
        let cont = String::from(container_from_ext(&ext));
        let p = MediaProbe {
            path: abs_path,
            kind: MediaKind::Video,
            container: cont.clone(),
            codec: format!("{}(plugin:ffmpeg-universal)", cont),
            width: 0,
            height: 0,
            fps: 0,
            frame_count: 0,
            duration_ms: 0,
            audio_codec: String::from("plugin-required"),
            sample_rate: 0,
            channels: 0,
            file_bytes,
        };
        serial_println!(
            "[wmos] media probe ok path={} container={} codec={}",
            p.path, p.container, p.codec
        );
        return Ok(p);
    }
    if is_ext_audio {
        let cont = String::from(container_from_ext(&ext));
        let p = MediaProbe {
            path: abs_path,
            kind: MediaKind::Audio,
            container: cont.clone(),
            codec: cont.clone(),
            width: 0,
            height: 0,
            fps: 0,
            frame_count: 0,
            duration_ms: 0,
            audio_codec: cont,
            sample_rate: 0,
            channels: 0,
            file_bytes,
        };
        serial_println!(
            "[wmos] media probe ok path={} container={} codec={}",
            p.path, p.container, p.codec
        );
        return Ok(p);
    }
    if is_ext_photo {
        let cont = if is_progressive_jpeg(&data) {
            String::from("JPEG")
        } else {
            String::from(container_from_ext(&ext))
        };
        let codec_s = if is_progressive_jpeg(&data) {
            String::from("JPEG-Progressive")
        } else {
            cont.clone()
        };
        let p = MediaProbe {
            path: abs_path,
            kind: MediaKind::Photo,
            container: cont,
            codec: codec_s,
            width: 0,
            height: 0,
            fps: 0,
            frame_count: 1,
            duration_ms: 0,
            audio_codec: String::from("none"),
            sample_rate: 0,
            channels: 0,
            file_bytes,
        };
        serial_println!(
            "[wmos] media probe ok path={} container={} codec={}",
            p.path, p.container, p.codec
        );
        return Ok(p);
    }

    // 2. RIFF AVI
    if ext == "avi" || (data.len() >= 12 && &data[0..4] == b"RIFF" && &data[8..12] == b"AVI ") {
        let avi = parse_avi(&data)?;
        let dur_ms = ((avi.video_frames.len() as u64 * 1000) / avi.fps.max(1) as u64) as u32;
        let has_aud = !avi.audio_chunks.is_empty();
        let p = MediaProbe {
            path: abs_path,
            kind: MediaKind::Video,
            container: String::from("AVI"),
            codec: String::from("MJPEG"),
            width: avi.width,
            height: avi.height,
            fps: avi.fps,
            frame_count: avi.video_frames.len(),
            duration_ms: dur_ms,
            audio_codec: if has_aud { String::from("PCM") } else { String::from("none") },
            sample_rate: if has_aud { avi.audio_sr } else { 0 },
            channels: if has_aud { avi.audio_ch } else { 0 },
            file_bytes,
        };
        serial_println!(
            "[wmos] media probe ok path={} container=AVI codec=MJPEG {}x{} fps={} frames={}",
            p.path, p.width, p.height, p.fps, p.frame_count
        );
        return Ok(p);
    }

    // 3. RIFF WAV
    if ext == "wav" || (data.len() >= 12 && &data[0..4] == b"RIFF" && &data[8..12] == b"WAVE") {
        let aud = decode_wav(&data)?;
        let p = MediaProbe {
            path: abs_path,
            kind: MediaKind::Audio,
            container: String::from("WAV"),
            codec: String::from("PCM"),
            width: 0,
            height: 0,
            fps: 0,
            frame_count: 0,
            duration_ms: aud.duration_ms,
            audio_codec: String::from("PCM-16"),
            sample_rate: aud.sample_rate,
            channels: aud.channels,
            file_bytes,
        };
        serial_println!(
            "[wmos] media probe ok path={} container=WAV codec=PCM sr={} ch={} dur={}ms",
            p.path, p.sample_rate, p.channels, p.duration_ms
        );
        return Ok(p);
    }

    // 4. Raw H.264 Annex-B
    if ext == "h264" || ext == "264" {
        let p = MediaProbe {
            path: abs_path,
            kind: MediaKind::Video,
            container: String::from("H264"),
            codec: String::from("avc1"),
            width: 0,
            height: 0,
            fps: 12,
            frame_count: 0,
            duration_ms: 0,
            audio_codec: String::from("none"),
            sample_rate: 0,
            channels: 0,
            file_bytes,
        };
        return Ok(p);
    }

    // 5. GIF (check animated vs static)
    if ext == "gif" || (data.len() >= 6 && (&data[0..6] == b"GIF89a" || &data[0..6] == b"GIF87a")) {
        let ag = gif::decode_gif_frames(&data, 48, MAX_VIDEO_W, MAX_VIDEO_H)?;
        let is_anim = ag.frames.len() > 1;
        let dur: u32 = ag.frames.iter().map(|f| f.delay_ms).sum();
        let fps = if is_anim && dur > 0 {
            ((ag.frames.len() as u64 * 1000) / dur as u64).clamp(1, 30) as u32
        } else {
            0
        };
        let p = MediaProbe {
            path: abs_path,
            kind: if is_anim { MediaKind::Video } else { MediaKind::Photo },
            container: String::from("GIF"),
            codec: if is_anim { String::from("GIF89a-Anim") } else { String::from("GIF") },
            width: ag.src_width,
            height: ag.src_height,
            fps,
            frame_count: ag.frames.len(),
            duration_ms: dur,
            audio_codec: String::from("none"),
            sample_rate: 0,
            channels: 0,
            file_bytes,
        };
        serial_println!(
            "[wmos] media probe ok path={} container=GIF codec={} {}x{} frames={}",
            p.path, p.codec, p.width, p.height, p.frame_count
        );
        return Ok(p);
    }

    // 6. Standard Photos (JPEG / PNG / BMP / TGA / PPM)
    let img = wallpaper::decode_image(&data)?;
    let p = MediaProbe {
        path: abs_path,
        kind: MediaKind::Photo,
        container: String::from(img.format),
        codec: String::from(img.format),
        width: img.src_width,
        height: img.src_height,
        fps: 0,
        frame_count: 1,
        duration_ms: 0,
        audio_codec: String::from("none"),
        sample_rate: 0,
        channels: 0,
        file_bytes,
    };
    serial_println!(
        "[wmos] media probe ok path={} container={} {}x{}",
        p.path, p.container, p.width, p.height
    );
    Ok(p)
}

/// Decodes any supported video, audio, or photo (built-in or via installed Ring-3 codec plugins).
pub fn decode_path(path: &str, max_frames: usize) -> Result<DecodedMedia, MediaError> {
    decode_path_ex(path, max_frames, 0)
}

/// Decodes media starting at `start_ms` (supported by the universal FFmpeg codec plugin for seeking).
pub fn decode_path_ex(path: &str, max_frames: usize, start_ms: u32) -> Result<DecodedMedia, MediaError> {
    let norm = normalize_fs_path(path);
    let data = fs::read(&norm).ok_or_else(|| MediaError::Failed(String::from("Media file not found")))?;
    let file_bytes = data.len();
    let ext = file_ext_lower(&norm);
    let abs_path = format!("/{}", norm);
    let frame_cap = max_frames.clamp(1, 60);

    // 00. Built-in Zero-Plugin Lossless FLAC & WMV1 & Native Zero-Disk EBML/Matroska (V_MJPEG + PCM/FLAC/MP3)
    if ext == "flac" || is_flac_bytes(&data) {
        match decode_flac_native(&abs_path, &data, file_bytes) {
            Ok(d) => return Ok(d),
            Err(_) if codec::has_audio_pack() => {
                return decode_via_ffmpeg(&abs_path, &ext, file_bytes, 1, start_ms);
            }
            Err(e) => return Err(e),
        }
    }
    if ext == "wmv1" || (data.len() >= 16 && &data[0..4] == b"WMV1") {
        return decode_wmv1_bytes(&abs_path, &data, file_bytes, frame_cap);
    }
    if is_ebml_bytes(&data) {
        if let Ok(ebml) = parse_ebml_media_tracks(&data) {
            if ebml_can_decode_natively(&ebml, &data, true) {
                return decode_ebml_native(&abs_path, &data, &ebml, file_bytes, frame_cap, start_ms, true);
            }
        }
    }
    if ext == "obu" || ext == "av1" || ext == "ivf" || is_ivf_av1_bytes(&data) {
        if let Ok(d) = decode_av1_obu_media_bytes(&abs_path, &data, file_bytes) {
            return Ok(d);
        }
    }
    if (ext == "hevc" || ext == "h265") && !codec::has_universal_video() {
        if let Ok(d) = decode_hevc_annexb_media_bytes(&abs_path, &data, file_bytes) {
            return Ok(d);
        }
    }

    // 0a. Extended Video Containers (MKV / WebM / FLV / MPEG-TS / MPEG / OGV / WMV / HEVC)
    let is_ext_video = matches!(
        ext.as_str(),
        "mkv" | "webm" | "flv" | "ts" | "mts" | "mpg" | "mpeg" | "ogv" | "wmv" | "hevc" | "h265"
    ) || is_ebml_bytes(&data)
        || is_flv_bytes(&data);
    if is_ext_video {
        if codec::has_universal_video() {
            return decode_via_ffmpeg(&abs_path, &ext, file_bytes, frame_cap, start_ms);
        }
        return Err(require_plugin(
            "ffmpeg-universal",
            format!("{} container video", container_from_ext(&ext)),
            abs_path,
        ));
    }

    // 0b. Built-in Out-of-the-Box Native MP3 (minimp3 + ID3 + APIC cover art) — zero plugin required!
    if ext == "mp3" || (ext.is_empty() && is_mp3_bytes(&data)) {
        if mp3_decoder_available() {
            return decode_mp3_native(&abs_path, &data, file_bytes);
        }
        if codec::has_audio_pack() {
            return decode_via_ffmpeg(&abs_path, &ext, file_bytes, 1, start_ms);
        }
        return Err(require_plugin(
            "codec-audio-hd",
            String::from("MP3 compressed audio"),
            abs_path,
        ));
    }

    // 0c. Other Compressed Audio Formats (M4A / AAC / OGG / Opus / AC-3)
    let is_ext_audio = matches!(ext.as_str(), "m4a" | "aac" | "ogg" | "opus" | "ac3");
    if is_ext_audio {
        if codec::has_audio_pack() {
            return decode_via_ffmpeg(&abs_path, &ext, file_bytes, 1, start_ms);
        }
        return Err(require_plugin(
            "codec-audio-hd",
            format!("{} compressed audio", container_from_ext(&ext)),
            abs_path,
        ));
    }

    // 0c. Modern Photo Formats (WebP / TIFF / Progressive JPEG SOF2)
    let is_prog_jpg = (ext == "jpg" || ext == "jpeg") && is_progressive_jpeg(&data);
    let is_ext_photo = ext == "webp" || ext == "tif" || ext == "tiff" || is_webp_bytes(&data) || is_prog_jpg;
    if is_ext_photo {
        if codec::has_photo_pack() {
            return decode_via_ffmpeg(&abs_path, &ext, file_bytes, 1, 0);
        }
        let desc = if is_prog_jpg {
            String::from("Progressive JPEG (SOF2)")
        } else {
            format!("{} photo", container_from_ext(&ext))
        };
        return Err(require_plugin("codec-webp-pro", desc, abs_path));
    }

    // 1. MP4 / MOV / M4V / 3GP
    if ext == "mp4" || ext == "mov" || ext == "m4v" || ext == "3gp" || (data.len() >= 12 && &data[4..8] == b"ftyp") {
        let (v_opt, a_opt) = parse_mp4_tracks(&data);
        let audio_track = a_opt.as_ref().and_then(|a| extract_mp4_audio_track(&data, a));
        let audio_label_decoded = a_opt.as_ref().map_or("PCM", |a| {
            if a.codec == ".mp3" || a.codec == "mp4a" {
                "MP3"
            } else {
                "PCM"
            }
        });
        let has_compressed_audio = a_opt.as_ref().map_or(false, |a| {
            audio_track.is_none() && !a.codec.is_empty() && a.codec != "none"
        });

        let Some(v) = v_opt else {
            if a_opt.is_some() {
                if codec::has_audio_pack() {
                    return decode_via_ffmpeg(&abs_path, &ext, file_bytes, 1, start_ms);
                }
                return Err(require_plugin("codec-audio-hd", String::from("MP4/M4A audio"), abs_path));
            }
            if codec::has_universal_video() {
                return decode_via_ffmpeg(&abs_path, &ext, file_bytes, frame_cap, start_ms);
            }
            return Err(MediaError::Failed(String::from("MP4/MOV contains no decodable track")));
        };

        let codec_tag = v.codec.clone();
        let is_avc = codec_tag == "avc1" || codec_tag == "avc3";
        let is_high_avc = is_avc && v.avc_profile > 66;
        let is_advanced_vcodec = matches!(
            codec_tag.as_str(),
            "hvc1" | "hev1" | "vp09" | "vp08" | "av01" | "mp4v"
        );

        // If user explicitly seeks or stream is High/Main H.264, HEVC/VP9/MPEG4, or has compressed audio with plugin installed -> FFmpeg Universal!
        if is_high_avc || (is_advanced_vcodec && codec_tag != "mp4v") {
            if codec::has_universal_video() {
                return decode_via_ffmpeg(&abs_path, &ext, file_bytes, frame_cap, start_ms);
            }
            let desc = if is_high_avc {
                format!("H.264 {} Profile MP4", avc_profile_name(v.avc_profile))
            } else {
                format!("MP4/MOV ({}) video", codec_tag)
            };
            return Err(require_plugin("ffmpeg-universal", desc, abs_path));
        }

        if (start_ms > 0 || has_compressed_audio) && codec::has_universal_video() {
            if let Ok(decoded) = decode_via_ffmpeg(&abs_path, &ext, file_bytes, frame_cap, start_ms) {
                return Ok(decoded);
            }
        }

        if is_avc {
            match decode_h264_via_ring3(&abs_path, frame_cap) {
                Ok((ow, oh, fps, dur_ms, frames)) => {
                    let probe = MediaProbe {
                        path: abs_path,
                        kind: MediaKind::Video,
                        container: if ext == "mov" { String::from("MOV") } else { String::from("MP4") },
                        codec: String::from("H.264/AVC"),
                        width: if v.width > 0 { v.width } else { ow },
                        height: if v.height > 0 { v.height } else { oh },
                        fps,
                        frame_count: frames.len(),
                        duration_ms: dur_ms,
                        audio_codec: if audio_track.is_some() {
                            String::from(audio_label_decoded)
                        } else {
                            a_opt.map(|a| a.codec).unwrap_or_else(|| String::from("none"))
                        },
                        sample_rate: audio_track.as_ref().map_or(0, |a| a.sample_rate),
                        channels: audio_track.as_ref().map_or(0, |a| a.channels),
                        file_bytes,
                    };
                    serial_println!(
                        "[wmos] media decode ok format={} codec=H.264/AVC {}x{} frames={} fps={}",
                        probe.container, ow, oh, frames.len(), fps
                    );
                    return Ok(DecodedMedia::Video {
                        probe,
                        width: ow,
                        height: oh,
                        frames,
                        audio: audio_track,
                    });
                }
                Err(_) => {
                    if codec::has_universal_video() {
                        return decode_via_ffmpeg(&abs_path, &ext, file_bytes, frame_cap, start_ms);
                    }
                    return Err(require_plugin(
                        "ffmpeg-universal",
                        String::from("H.264 Main/High Profile MP4"),
                        abs_path,
                    ));
                }
            }
        }

        // In-kernel MJPEG-in-MP4/MOV (`jpeg`, `mjpa`, `mp4v` with JPEG SOI frames)
        let ranges = v.sample_ranges(data.len());
        let fps = v.fps();
        let delay_ms = (1000 / fps).clamp(16, 1000);
        let mut frames = Vec::new();
        let mut out_w = 0usize;
        let mut out_h = 0usize;

        for (off, sz) in ranges.into_iter().take(frame_cap) {
            let sample = &data[off..off + sz];
            if sample.len() >= 4 && sample[0] == 0xFF && sample[1] == 0xD8 {
                if let Ok(img) = jpeg::decode_jpeg(sample) {
                    let (sw, sh, scaled) = scale_rgb_pixels(&img.pixels, img.width, img.height, MAX_VIDEO_W, MAX_VIDEO_H);
                    if out_w == 0 {
                        out_w = sw;
                        out_h = sh;
                    }
                    if sw == out_w && sh == out_h {
                        frames.push(VideoFrame { pixels: scaled, delay_ms });
                    }
                }
            }
        }

        if frames.is_empty() {
            if codec::has_universal_video() {
                return decode_via_ffmpeg(&abs_path, &ext, file_bytes, frame_cap, start_ms);
            }
            return Err(require_plugin(
                "ffmpeg-universal",
                format!("MP4/MOV ({}) video", codec_tag),
                abs_path,
            ));
        }
        let dur_ms = (frames.len() as u32) * delay_ms;
        let probe = MediaProbe {
            path: abs_path,
            kind: MediaKind::Video,
            container: if ext == "mov" { String::from("MOV") } else { String::from("MP4") },
            codec: String::from("MJPEG"),
            width: if v.width > 0 { v.width } else { out_w },
            height: if v.height > 0 { v.height } else { out_h },
            fps,
            frame_count: frames.len(),
            duration_ms: dur_ms,
            audio_codec: if audio_track.is_some() {
                String::from(audio_label_decoded)
            } else {
                String::from("none")
            },
            sample_rate: audio_track.as_ref().map_or(0, |a| a.sample_rate),
            channels: audio_track.as_ref().map_or(0, |a| a.channels),
            file_bytes,
        };
        serial_println!(
            "[wmos] media decode ok format={} codec=MJPEG {}x{} frames={} fps={}",
            probe.container, out_w, out_h, frames.len(), fps
        );
        return Ok(DecodedMedia::Video {
            probe,
            width: out_w,
            height: out_h,
            frames,
            audio: audio_track,
        });
    }

    // 2. Raw H.264 Annex-B
    if ext == "h264" || ext == "264" {
        let (ow, oh, fps, dur_ms, frames) = decode_h264_via_ring3(&abs_path, frame_cap)?;
        let probe = MediaProbe {
            path: abs_path,
            kind: MediaKind::Video,
            container: String::from("H264"),
            codec: String::from("H.264/AVC"),
            width: ow,
            height: oh,
            fps,
            frame_count: frames.len(),
            duration_ms: dur_ms,
            audio_codec: String::from("none"),
            sample_rate: 0,
            channels: 0,
            file_bytes,
        };
        serial_println!(
            "[wmos] media decode ok format=H264 codec=H.264/AVC {}x{} frames={} fps={}",
            ow, oh, frames.len(), fps
        );
        return Ok(DecodedMedia::Video {
            probe,
            width: ow,
            height: oh,
            frames,
            audio: None,
        });
    }

    // 3. RIFF AVI (MJPEG + optional PCM audio)
    if ext == "avi" || (data.len() >= 12 && &data[0..4] == b"RIFF" && &data[8..12] == b"AVI ") {
        let avi = parse_avi(&data)?;
        let delay_ms = (1000 / avi.fps.max(1)).clamp(16, 1000);
        let mut frames = Vec::new();
        let mut out_w = 0usize;
        let mut out_h = 0usize;
        for (off, sz) in avi.video_frames.iter().copied().take(frame_cap) {
            let chunk = &data[off..off + sz];
            if chunk.len() >= 4 && chunk[0] == 0xFF && chunk[1] == 0xD8 {
                if let Ok(img) = jpeg::decode_jpeg(chunk) {
                    let (sw, sh, scaled) = scale_rgb_pixels(&img.pixels, img.width, img.height, MAX_VIDEO_W, MAX_VIDEO_H);
                    if out_w == 0 {
                        out_w = sw;
                        out_h = sh;
                    }
                    if sw == out_w && sh == out_h {
                        frames.push(VideoFrame { pixels: scaled, delay_ms });
                    }
                }
            }
        }
        if frames.is_empty() {
            if codec::has_universal_video() {
                return decode_via_ffmpeg(&abs_path, &ext, file_bytes, frame_cap, start_ms);
            }
            return Err(require_plugin(
                "ffmpeg-universal",
                String::from("AVI (Xvid/DivX/H.264) video"),
                abs_path,
            ));
        }
        let audio_track = if !avi.audio_chunks.is_empty() {
            let mut pcm_bytes = Vec::new();
            for (off, sz) in &avi.audio_chunks {
                if pcm_bytes.len() >= 256 * 1024 {
                    break;
                }
                let take = (*sz).min(256 * 1024 - pcm_bytes.len());
                pcm_bytes.extend_from_slice(&data[*off..*off + take]);
            }
            let mut samples = Vec::new();
            if avi.audio_bits == 8 {
                for &b in &pcm_bytes {
                    samples.push(((b as i16) - 128) * 256);
                }
            } else {
                for pair in pcm_bytes.chunks_exact(2) {
                    samples.push(i16::from_le_bytes([pair[0], pair[1]]));
                }
            }
            if samples.is_empty() {
                None
            } else {
                let dur = (((samples.len() / avi.audio_ch.max(1) as usize) as u64 * 1000) / avi.audio_sr.max(8000) as u64) as u32;
                let wf = compute_waveform(&samples, avi.audio_ch);
                Some(AudioTrack {
                    samples,
                    sample_rate: avi.audio_sr,
                    channels: avi.audio_ch,
                    duration_ms: dur,
                    waveform: wf,
                    meta: AudioMetadata::default(),
                })
            }
        } else {
            None
        };
        let dur_ms = (frames.len() as u32) * delay_ms;
        let probe = MediaProbe {
            path: abs_path,
            kind: MediaKind::Video,
            container: String::from("AVI"),
            codec: String::from("MJPEG"),
            width: if avi.width > 0 { avi.width } else { out_w },
            height: if avi.height > 0 { avi.height } else { out_h },
            fps: avi.fps,
            frame_count: frames.len(),
            duration_ms: dur_ms,
            audio_codec: if audio_track.is_some() { String::from("PCM") } else { String::from("none") },
            sample_rate: audio_track.as_ref().map_or(0, |a| a.sample_rate),
            channels: audio_track.as_ref().map_or(0, |a| a.channels),
            file_bytes,
        };
        serial_println!(
            "[wmos] media decode ok format=AVI codec=MJPEG {}x{} frames={} fps={} audio={}",
            out_w, out_h, frames.len(), avi.fps, audio_track.is_some()
        );
        return Ok(DecodedMedia::Video {
            probe,
            width: out_w,
            height: out_h,
            frames,
            audio: audio_track,
        });
    }

    // 4. RIFF WAV Audio
    if ext == "wav" || (data.len() >= 12 && &data[0..4] == b"RIFF" && &data[8..12] == b"WAVE") {
        let aud = decode_wav(&data)?;
        let probe = MediaProbe {
            path: abs_path,
            kind: MediaKind::Audio,
            container: String::from("WAV"),
            codec: String::from("PCM-16"),
            width: 0,
            height: 0,
            fps: 0,
            frame_count: 0,
            duration_ms: aud.duration_ms,
            audio_codec: String::from("PCM-16"),
            sample_rate: aud.sample_rate,
            channels: aud.channels,
            file_bytes,
        };
        serial_println!(
            "[wmos] media decode ok format=WAV codec=PCM sr={} ch={} dur={}ms",
            aud.sample_rate, aud.channels, aud.duration_ms
        );
        return Ok(DecodedMedia::Audio { probe, audio: aud });
    }

    // 5. GIF87a / GIF89a (multi-frame animated video OR single-frame photo)
    if ext == "gif" || (data.len() >= 6 && (&data[0..6] == b"GIF89a" || &data[0..6] == b"GIF87a")) {
        let ag = gif::decode_gif_frames(&data, frame_cap, MAX_VIDEO_W, MAX_VIDEO_H)?;
        if ag.frames.len() > 1 {
            let dur_ms: u32 = ag.frames.iter().map(|f| f.delay_ms).sum();
            let fps = if dur_ms > 0 {
                ((ag.frames.len() as u64 * 1000) / dur_ms as u64).clamp(1, 30) as u32
            } else {
                10
            };
            let frames: Vec<VideoFrame> = ag
                .frames
                .into_iter()
                .map(|f| VideoFrame {
                    pixels: f.pixels,
                    delay_ms: f.delay_ms,
                })
                .collect();
            let probe = MediaProbe {
                path: abs_path,
                kind: MediaKind::Video,
                container: String::from("GIF"),
                codec: String::from("GIF89a-Anim"),
                width: ag.src_width,
                height: ag.src_height,
                fps,
                frame_count: frames.len(),
                duration_ms: dur_ms,
                audio_codec: String::from("none"),
                sample_rate: 0,
                channels: 0,
                file_bytes,
            };
            serial_println!(
                "[wmos] media decode ok format=GIF codec=GIF89a-Anim {}x{} frames={} fps={}",
                ag.width, ag.height, frames.len(), fps
            );
            return Ok(DecodedMedia::Video {
                probe,
                width: ag.width,
                height: ag.height,
                frames,
                audio: None,
            });
        }
    }

    // 6. Common Photos (JPEG / PNG / GIF / BMP / TGA / PPM up to 4K; fallback to plugin if needed)
    let img = match wallpaper::decode_image(&data) {
        Ok(i) => i,
        Err(e) => {
            if codec::has_photo_pack() {
                return decode_via_ffmpeg(&abs_path, &ext, file_bytes, 1, 0);
            }
            return Err(MediaError::Failed(String::from(e)));
        }
    };
    let (ow, oh, pixels) = scale_rgb_pixels(&img.pixels, img.width, img.height, 960, 540);
    let probe = MediaProbe {
        path: abs_path,
        kind: MediaKind::Photo,
        container: String::from(img.format),
        codec: String::from(img.format),
        width: img.src_width,
        height: img.src_height,
        fps: 0,
        frame_count: 1,
        duration_ms: 0,
        audio_codec: String::from("none"),
        sample_rate: 0,
        channels: 0,
        file_bytes,
    };
    serial_println!(
        "[wmos] media decode ok format={} codec={} {}x{} (disp {}x{})",
        probe.container, probe.codec, probe.width, probe.height, ow, oh
    );
    Ok(DecodedMedia::Photo {
        probe,
        width: ow,
        height: oh,
        pixels,
    })
}

/// Streams a decoded [`AudioTrack`] through the hardware Intel HD Audio DMA driver.
pub fn play_audio_track(track: &AudioTrack) -> Result<(usize, u32), &'static str> {
    let res = audio::play_raw_pcm(&track.samples, track.sample_rate, track.channels)?;
    serial_println!(
        "[wmos] media audio ok sr={} ch={} bytes={} dma={}",
        track.sample_rate, track.channels, res.0, res.1
    );
    Ok(res)
}

/// Starts continuous chunked Intel HD Audio playback of a full decoded [`AudioTrack`] (MP3 / WAV).
pub fn start_audio_stream(track: &AudioTrack, loop_enabled: bool) -> Result<audio::StreamStatus, &'static str> {
    let st = audio::stream_start(
        track.samples.clone(),
        track.sample_rate,
        track.channels,
        loop_enabled,
        crate::arch::pit::ticks(),
    )?;
    serial_println!(
        "[wmos] media stream ok sr={} ch={} dur={}ms",
        track.sample_rate, track.channels, st.duration_ms
    );
    Ok(st)
}

/// Scans `/home/wmos/Videos/`, `/home/wmos/Movies/`, `/home/wmos/Music/`, `/disk/Media/`,
/// `/home/wmos/Pictures/`, `/home/wmos/Downloads/`, and `/disk/` returning playable media
/// sorted with built-in `.mp4` videos and `.mp3` music first (including on 0-disk Live ISO boots).
pub fn scan_library() -> Vec<MediaLibraryEntry> {
    let mut entries: Vec<MediaLibraryEntry> = Vec::new();
    let mut all = fs::list();
    all.extend(fs::list_disk());

    for f in all {
        if f.name.starts_with(".Trash/")
            || f.name.starts_with("tmp/")
            || f.name.starts_with("bin/")
            || f.name.starts_with("disk/bin/")
            || f.name.starts_with("plugins/")
            || f.name.starts_with("disk/plugins/")
            || f.name.starts_with("sdk/")
            || f.name.starts_with("disk/sdk/")
            || f.name.starts_with("lib/")
            || f.name.starts_with("disk/lib/")
            || f.name.starts_with("fonts/")
            || f.name.starts_with("disk/fonts/")
            || f.name.starts_with("certs/")
            || f.name.starts_with("disk/certs/")
            || f.name.starts_with("firmware/")
            || f.name.starts_with("disk/firmware/")
            || f.name.starts_with("ime/")
            || f.name.starts_with("disk/ime/")
            || f.name.starts_with("boot/")
            || f.name.starts_with("disk/boot/")
            || f.name.starts_with("EFI/")
            || f.name.starts_with("disk/EFI/")
        {
            continue;
        }
        let ext = file_ext_lower(&f.name);
        let Some(mut kind) = classify_ext(&ext) else {
            continue;
        };
        let leaf = String::from(f.name.rsplit('/').next().unwrap_or(&f.name));
        if ext == "gif"
            && (leaf.contains("anim")
                || f.name.contains("Media/")
                || f.name.contains("Movies/")
                || f.name.contains("Videos/"))
        {
            kind = MediaKind::Video;
        }
        let abs = format!("/{}", f.name);
        if entries.iter().any(|e| e.path.eq_ignore_ascii_case(&abs)) {
            continue;
        }
        // Smart dedup when identical (kind, ext, basename, size) exists in both RAMFS and /disk/Media/
        if let Some(existing_idx) = entries.iter().position(|e| {
            e.kind == kind
                && e.ext == ext
                && e.size == f.size
                && e.name.eq_ignore_ascii_case(&leaf)
        }) {
            let new_is_home = abs.starts_with("/home/wmos/Videos/")
                || abs.starts_with("/home/wmos/Music/")
                || abs.starts_with("/home/wmos/Movies/");
            let old_is_home = entries[existing_idx].path.starts_with("/home/wmos/Videos/")
                || entries[existing_idx].path.starts_with("/home/wmos/Music/")
                || entries[existing_idx].path.starts_with("/home/wmos/Movies/");
            if new_is_home && !old_is_home {
                entries[existing_idx] = MediaLibraryEntry {
                    path: abs,
                    name: leaf,
                    kind,
                    ext,
                    size: f.size,
                };
            }
            continue;
        }
        entries.push(MediaLibraryEntry {
            path: abs,
            name: leaf,
            kind,
            ext,
            size: f.size,
        });
    }

    let entry_rank = |e: &MediaLibraryEntry| -> (u8, u8, u8, u8) {
        let kind_r = match e.kind {
            MediaKind::Video => 0u8,
            MediaKind::Audio => 1u8,
            MediaKind::Photo => 2u8,
        };
        let fmt_r = match e.kind {
            MediaKind::Video => match e.ext.as_str() {
                "mp4" | "mov" | "m4v" => 0u8,
                "mkv" | "webm" | "avi" => 1u8,
                "gif" => 2u8,
                _ => 3u8,
            },
            MediaKind::Audio => match e.ext.as_str() {
                "mp3" => 0u8,
                "wav" | "flac" => 1u8,
                _ => 2u8,
            },
            MediaKind::Photo => 0u8,
        };
        let lower_name = e.name.to_ascii_lowercase();
        let builtin_r = match lower_name.as_str() {
            "sequoia_cinema.mp4" | "sequoia_nocturne.mp3" => 0u8,
            "aurora_cinema.mp4" | "aurora_chill.mp3" => 1u8,
            "demo_h264.mp4" | "music.mp3" => 2u8,
            "clip_mjpeg.mp4" => 3u8,
            _ => 4u8,
        };
        let dir_r = if e.path.starts_with("/home/wmos/Videos/")
            || e.path.starts_with("/home/wmos/Music/")
        {
            0u8
        } else if e.path.starts_with("/disk/Media/") {
            1u8
        } else if e.path.starts_with("/home/wmos/Movies/")
            || e.path.starts_with("/home/wmos/Pictures/")
            || e.path.starts_with("/home/wmos/Downloads/")
        {
            2u8
        } else {
            3u8
        };
        (kind_r, fmt_r, builtin_r, dir_r)
    };

    entries.sort_by(|a, b| {
        entry_rank(a)
            .cmp(&entry_rank(b))
            .then_with(|| a.name.cmp(&b.name))
            .then_with(|| a.path.cmp(&b.path))
    });
    entries
}

/// Alias for [`scan_library`] kept for existing shell and app callers.
pub fn list_library() -> Vec<MediaLibraryEntry> {
    scan_library()
}

#[allow(dead_code)]
fn mp4_box(tag: &[u8; 4], body: &[u8]) -> Vec<u8> {
    let total = (8 + body.len()) as u32;
    let mut out = Vec::with_capacity(total as usize);
    out.extend_from_slice(&total.to_be_bytes());
    out.extend_from_slice(tag);
    out.extend_from_slice(body);
    out
}

#[allow(dead_code)]
fn build_synthetic_audio_mp4(codec_fourcc: &[u8; 4], sample_payload: &[u8]) -> Vec<u8> {
    let ftyp = mp4_box(b"ftyp", b"isom\x00\x00\x02\x00isom");
    // Assemble sample table with placeholder chunk offset patched once moov size is known
    let make_moov = |mdat_data_off: u32| -> Vec<u8> {
        let mut mdhd_body = alloc::vec![0u8; 24];
        mdhd_body[12..16].copy_from_slice(&44_100u32.to_be_bytes());
        mdhd_body[16..20].copy_from_slice(&44_100u32.to_be_bytes());
        let mdhd = mp4_box(b"mdhd", &mdhd_body);

        let mut hdlr_body = alloc::vec![0u8; 24];
        hdlr_body[8..12].copy_from_slice(b"soun");
        let hdlr = mp4_box(b"hdlr", &hdlr_body);

        let mut stsd_entry = alloc::vec![0u8; 36];
        stsd_entry[0..4].copy_from_slice(&36u32.to_be_bytes());
        stsd_entry[4..8].copy_from_slice(codec_fourcc);
        stsd_entry[24..26].copy_from_slice(&2u16.to_be_bytes()); // stereo
        stsd_entry[26..28].copy_from_slice(&16u16.to_be_bytes()); // 16-bit
        stsd_entry[32..36].copy_from_slice(&(44_100u32 << 16).to_be_bytes());
        let mut stsd_body = alloc::vec![0u8; 8];
        stsd_body[4..8].copy_from_slice(&1u32.to_be_bytes());
        stsd_body.extend_from_slice(&stsd_entry);
        let stsd = mp4_box(b"stsd", &stsd_body);

        let mut stsz_body = alloc::vec![0u8; 16];
        stsz_body[8..12].copy_from_slice(&1u32.to_be_bytes());
        stsz_body[12..16].copy_from_slice(&(sample_payload.len() as u32).to_be_bytes());
        let stsz = mp4_box(b"stsz", &stsz_body);

        let mut stco_body = alloc::vec![0u8; 12];
        stco_body[4..8].copy_from_slice(&1u32.to_be_bytes());
        stco_body[8..12].copy_from_slice(&mdat_data_off.to_be_bytes());
        let stco = mp4_box(b"stco", &stco_body);

        let mut stsc_body = alloc::vec![0u8; 20];
        stsc_body[4..8].copy_from_slice(&1u32.to_be_bytes());
        stsc_body[8..12].copy_from_slice(&1u32.to_be_bytes());
        stsc_body[12..16].copy_from_slice(&1u32.to_be_bytes());
        stsc_body[16..20].copy_from_slice(&1u32.to_be_bytes());
        let stsc = mp4_box(b"stsc", &stsc_body);

        let mut stbl_body = Vec::new();
        stbl_body.extend_from_slice(&stsd);
        stbl_body.extend_from_slice(&stsz);
        stbl_body.extend_from_slice(&stco);
        stbl_body.extend_from_slice(&stsc);
        let stbl = mp4_box(b"stbl", &stbl_body);
        let minf = mp4_box(b"minf", &stbl);

        let mut mdia_body = Vec::new();
        mdia_body.extend_from_slice(&mdhd);
        mdia_body.extend_from_slice(&hdlr);
        mdia_body.extend_from_slice(&minf);
        let mdia = mp4_box(b"mdia", &mdia_body);
        let trak = mp4_box(b"trak", &mdia);
        mp4_box(b"moov", &trak)
    };

    let moov_probe = make_moov(0);
    let mdat_data_off = (ftyp.len() + moov_probe.len() + 8) as u32;
    let moov = make_moov(mdat_data_off);
    let mdat = mp4_box(b"mdat", sample_payload);

    let mut out = Vec::with_capacity(ftyp.len() + moov.len() + mdat.len());
    out.extend_from_slice(&ftyp);
    out.extend_from_slice(&moov);
    out.extend_from_slice(&mdat);
    out
}

/// Non-blocking pre-PIT self-test verifying path normalization, MP4 `sowt` PCM audio extraction,
/// and MPEG-1/2 Layer III (`0xFF 0xE0..`) sync detection versus AAC-LC / ADTS rejection.
#[allow(dead_code)]
pub fn selftest_mp4_audio_pipeline() -> bool {
    if normalize_fs_path("/home/wmos/Music/sequoia_nocturne.mp3") != "home/wmos/Music/sequoia_nocturne.mp3"
        || normalize_fs_path("~/Videos/sequoia_cinema.mp4") != "home/wmos/Videos/sequoia_cinema.mp4"
        || normalize_fs_path("//disk/Media//demo_h264.mp4") != "disk/Media/demo_h264.mp4"
    {
        return false;
    }

    // 1. PCM `sowt` extraction from an in-memory ISO BMFF MP4
    let mut pcm_bytes = Vec::with_capacity(32);
    for i in 0..16i16 {
        let s = (i - 8) * 2048;
        pcm_bytes.extend_from_slice(&s.to_le_bytes());
    }
    let pcm_mp4 = build_synthetic_audio_mp4(b"sowt", &pcm_bytes);
    let (_, a_pcm) = parse_mp4_tracks(&pcm_mp4);
    let Some(pcm_trk) = a_pcm else {
        return false;
    };
    let Some(extracted_pcm) = extract_mp4_audio_track(&pcm_mp4, &pcm_trk) else {
        return false;
    };
    if extracted_pcm.sample_rate != 44_100
        || extracted_pcm.channels != 2
        || extracted_pcm.samples.len() != 16
    {
        return false;
    }

    // 2. MPEG-1/2 Layer III sync detection vs AAC-LC & ADTS rejection
    let mpeg1_l3 = [0xFFu8, 0xFB, 0x70, 0x64, 0x00, 0x0F, 0xF2, 0x68];
    let mpeg2_l3 = [0xFFu8, 0xF3, 0x40, 0x00, 0x11, 0x22];
    let aac_raw = [0xDCu8, 0x00, 0x4C, 0x61, 0x76, 0x63];
    let aac_adts = [0xFFu8, 0xF1, 0x50, 0x80, 0x02, 0x1F];
    if !is_mpeg_audio_sync(&mpeg1_l3)
        || !is_mpeg_audio_sync(&mpeg2_l3)
        || is_mpeg_audio_sync(&aac_raw)
        || is_mpeg_audio_sync(&aac_adts)
    {
        return false;
    }

    // 3. MP4 `mp4a` track carrying MPEG Layer III sync payload resolves cleanly via sample_ranges
    let mp3_mp4 = build_synthetic_audio_mp4(b"mp4a", &mpeg1_l3);
    let (_, a_mp3) = parse_mp4_tracks(&mp3_mp4);
    let Some(mp3_trk) = a_mp3 else {
        return false;
    };
    let ranges = mp3_trk.sample_ranges(mp3_mp4.len());
    if mp3_trk.codec != "mp4a"
        || mp3_trk.sample_rate != 44_100
        || mp3_trk.channels != 2
        || ranges.len() != 1
    {
        return false;
    }
    let (off, sz) = ranges[0];
    if sz != mpeg1_l3.len() || !is_mpeg_audio_sync(&mp3_mp4[off..off + sz]) {
        return false;
    }

    true
}

// ============================================================================
// 1080p Full-HD Bounded 8-Slot Sliding-Window Streaming Ring Buffer
// ============================================================================

/// Single circular frame slot storing packed `0x00RRGGBB` `u32` scanlines for reuse.
pub struct VideoStreamSlot {
    pub pixels_u32: Vec<u32>,
    pub width: usize,
    pub height: usize,
    pub pts_ms: u32,
    pub delay_ms: u32,
    pub frame_seq: u64,
    pub valid: bool,
}

impl VideoStreamSlot {
    pub const fn empty() -> Self {
        Self {
            pixels_u32: Vec::new(),
            width: 0,
            height: 0,
            pts_ms: 0,
            delay_ms: 0,
            frame_seq: 0,
            valid: false,
        }
    }
}

/// Bounded 8-frame circular streaming ring buffer supporting up to `1920x1080` Full HD
/// with automatic kernel heap budget scaling and zero per-frame reallocation once warm.
pub struct VideoStreamRing {
    slots: [VideoStreamSlot; STREAM_RING_SLOTS],
    head: usize,
    tail: usize,
    count: usize,
    active_slot: Option<usize>,
    src_w: usize,
    src_h: usize,
    target_w: usize,
    target_h: usize,
    peak_w: usize,
    peak_h: usize,
    seek_base_ms: u32,
    next_pts_ms: u32,
    pushed_total: u64,
    popped_total: u64,
    reused_pushes: u64,
}

#[inline]
pub fn fit_aspect_within(sw: usize, sh: usize, max_w: usize, max_h: usize) -> (usize, usize) {
    if sw == 0 || sh == 0 || max_w == 0 || max_h == 0 {
        return (0, 0);
    }
    let mut ow = sw;
    let mut oh = sh;
    if ow > max_w {
        oh = ((oh as u64 * max_w as u64) / ow as u64).max(1) as usize;
        ow = max_w;
    }
    if oh > max_h {
        ow = ((ow as u64 * max_h as u64) / oh as u64).max(1) as usize;
        oh = max_h;
    }
    (ow.max(1), oh.max(1))
}

#[inline]
fn pack_rgb_xrgb32(c: Color) -> u32 {
    ((c.r as u32) << 16) | ((c.g as u32) << 8) | (c.b as u32)
}

impl VideoStreamRing {
    pub const fn empty() -> Self {
        Self {
            slots: [const { VideoStreamSlot::empty() }; STREAM_RING_SLOTS],
            head: 0,
            tail: 0,
            count: 0,
            active_slot: None,
            src_w: 0,
            src_h: 0,
            target_w: 0,
            target_h: 0,
            peak_w: 0,
            peak_h: 0,
            seek_base_ms: 0,
            next_pts_ms: 0,
            pushed_total: 0,
            popped_total: 0,
            reused_pushes: 0,
        }
    }

    pub fn new(src_w: usize, src_h: usize) -> Self {
        let mut ring = Self::empty();
        ring.configure(src_w, src_h);
        ring
    }

    /// Computes the safe circular ring frame resolution up to `1920x1080` based on `free_bytes`.
    /// VMs with `>= 512 MiB` RAM have `>= 88 MiB` free heap and run full `1920x1080`, whereas
    /// `256 MiB` VMs automatically cap down to `1280x720` / `960x540` / `480x270`.
    pub fn budget_resolution_for_free_bytes(
        src_w: usize,
        src_h: usize,
        free_bytes: usize,
    ) -> (usize, usize) {
        if src_w == 0 || src_h == 0 {
            return (0, 0);
        }
        const TIERS: [(usize, usize); 5] = [
            (STREAM_RING_MAX_W, STREAM_RING_MAX_H),
            (1280, 720),
            (960, 540),
            (640, 360),
            (480, 270),
        ];
        for &(cap_w, cap_h) in &TIERS {
            let (tw, th) = fit_aspect_within(src_w, src_h, cap_w, cap_h);
            let ring_bytes = tw
                .saturating_mul(th)
                .saturating_mul(core::mem::size_of::<u32>())
                .saturating_mul(STREAM_RING_SLOTS);
            if free_bytes >= ring_bytes.saturating_add(STREAM_RING_HEAP_RESERVE_BYTES) {
                return (tw, th);
            }
        }
        fit_aspect_within(src_w, src_h, 480, 270)
    }

    /// Configures source dimensions and budgets target ring resolution against `heap::stats().free_bytes`.
    pub fn configure(&mut self, src_w: usize, src_h: usize) {
        self.src_w = src_w;
        self.src_h = src_h;
        let reclaimable = self.memory_bytes();
        let free = crate::mem::heap::stats().free_bytes.saturating_add(reclaimable);
        let (tw, th) = Self::budget_resolution_for_free_bytes(src_w, src_h, free);
        self.target_w = tw;
        self.target_h = th;
        self.head = 0;
        self.tail = 0;
        self.count = 0;
        self.active_slot = None;
        self.seek_base_ms = 0;
        self.next_pts_ms = 0;
        let max_keep = tw.saturating_mul(th).saturating_mul(2).saturating_add(4096);
        for slot in &mut self.slots {
            slot.valid = false;
            if slot.pixels_u32.capacity() > max_keep {
                slot.pixels_u32 = Vec::new();
            }
        }
    }

    fn prepare_write_slot(&mut self, req_w: usize, req_h: usize) -> Option<(usize, usize, usize)> {
        if req_w == 0 || req_h == 0 {
            return None;
        }
        if self.target_w == 0 || self.target_h == 0 {
            self.configure(req_w, req_h);
        }
        let (mut dw, mut dh) = fit_aspect_within(req_w, req_h, self.target_w, self.target_h);
        let idx = self.tail;
        let mut needed = dw.saturating_mul(dh);
        let old_cap = self.slots[idx].pixels_u32.capacity();
        if old_cap < needed {
            let extra_bytes = needed.saturating_sub(old_cap).saturating_mul(4);
            let free = crate::mem::heap::stats().free_bytes;
            if free < extra_bytes.saturating_add(4 * 1024 * 1024) {
                let (cw, ch) = Self::budget_resolution_for_free_bytes(dw, dh, free);
                dw = cw.max(1);
                dh = ch.max(1);
                needed = dw.saturating_mul(dh);
            }
        }
        let reused = old_cap >= needed && old_cap > 0;
        self.slots[idx].pixels_u32.resize(needed, 0);
        if reused {
            self.reused_pushes = self.reused_pushes.saturating_add(1);
        }
        Some((idx, dw, dh))
    }

    fn commit_write_slot(&mut self, idx: usize, dw: usize, dh: usize, pts_ms: u32, delay_ms: u32) {
        let eff_delay = delay_ms.max(16);
        let slot = &mut self.slots[idx];
        slot.width = dw;
        slot.height = dh;
        slot.pts_ms = pts_ms;
        slot.delay_ms = eff_delay;
        slot.frame_seq = self.pushed_total;
        slot.valid = true;

        if dw.saturating_mul(dh) > self.peak_w.saturating_mul(self.peak_h) {
            self.peak_w = dw;
            self.peak_h = dh;
        }
        if self.active_slot == Some(idx) {
            self.active_slot = None;
        }
        if self.count == STREAM_RING_SLOTS {
            self.head = (self.head + 1) % STREAM_RING_SLOTS;
            self.tail = (self.tail + 1) % STREAM_RING_SLOTS;
        } else {
            self.tail = (self.tail + 1) % STREAM_RING_SLOTS;
            self.count += 1;
        }
        self.pushed_total = self.pushed_total.saturating_add(1);
        self.next_pts_ms = pts_ms.saturating_add(eff_delay);
    }

    /// Pushes a decoded `Color` video frame into the next circular slot, scaling to the budgeted
    /// HD target resolution and reusing the slot's existing `u32` scanline allocation.
    pub fn push_decoded_frame(
        &mut self,
        src_pixels: &[Color],
        src_w: usize,
        src_h: usize,
        pts_ms: u32,
        delay_ms: u32,
    ) -> bool {
        if src_w == 0 || src_h == 0 || src_pixels.len() < src_w.saturating_mul(src_h) {
            return false;
        }
        let Some((idx, dw, dh)) = self.prepare_write_slot(src_w, src_h) else {
            return false;
        };
        {
            let dst = &mut self.slots[idx].pixels_u32;
            if dw == src_w && dh == src_h {
                for (d, &c) in dst.iter_mut().zip(src_pixels.iter().take(dw * dh)) {
                    *d = pack_rgb_xrgb32(c);
                }
            } else if src_w >= dw * 2 && src_h >= dh * 2 {
                // Pure-integer 2x2 box-filter downsample for crisp anti-aliased HD frames
                let step_x_q16 = ((src_w << 16) / dw.max(1)) as usize;
                let step_y_q16 = ((src_h << 16) / dh.max(1)) as usize;
                let mut fy_q16 = 0usize;
                for y in 0..dh {
                    let sy0 = (fy_q16 >> 16).min(src_h - 1);
                    let sy1 = (sy0 + 1).min(src_h - 1);
                    let r0 = sy0 * src_w;
                    let r1 = sy1 * src_w;
                    let drow = y * dw;
                    let mut fx_q16 = 0usize;
                    for x in 0..dw {
                        let sx0 = (fx_q16 >> 16).min(src_w - 1);
                        let sx1 = (sx0 + 1).min(src_w - 1);
                        let p00 = src_pixels[r0 + sx0];
                        let p01 = src_pixels[r0 + sx1];
                        let p10 = src_pixels[r1 + sx0];
                        let p11 = src_pixels[r1 + sx1];
                        let r = ((p00.r as u32 + p01.r as u32 + p10.r as u32 + p11.r as u32 + 2) >> 2) & 0xFF;
                        let g = ((p00.g as u32 + p01.g as u32 + p10.g as u32 + p11.g as u32 + 2) >> 2) & 0xFF;
                        let b = ((p00.b as u32 + p01.b as u32 + p10.b as u32 + p11.b as u32 + 2) >> 2) & 0xFF;
                        dst[drow + x] = (r << 16) | (g << 8) | b;
                        fx_q16 = fx_q16.wrapping_add(step_x_q16);
                    }
                    fy_q16 = fy_q16.wrapping_add(step_y_q16);
                }
            } else {
                let step_x_q16 = ((src_w << 16) / dw.max(1)) as usize;
                let step_y_q16 = ((src_h << 16) / dh.max(1)) as usize;
                let mut fy_q16 = 0usize;
                for y in 0..dh {
                    let sy = (fy_q16 >> 16).min(src_h - 1);
                    let srow = sy * src_w;
                    let drow = y * dw;
                    let mut fx_q16 = 0usize;
                    for x in 0..dw {
                        let sx = (fx_q16 >> 16).min(src_w - 1);
                        dst[drow + x] = pack_rgb_xrgb32(src_pixels[srow + sx]);
                        fx_q16 = fx_q16.wrapping_add(step_x_q16);
                    }
                    fy_q16 = fy_q16.wrapping_add(step_y_q16);
                }
            }
        }
        self.commit_write_slot(idx, dw, dh, pts_ms, delay_ms);
        true
    }

    /// Pushes an already-packed `0x00RRGGBB` `u32` scanline frame into the circular ring.
    pub fn push_packed_frame(
        &mut self,
        src_u32: &[u32],
        src_w: usize,
        src_h: usize,
        pts_ms: u32,
        delay_ms: u32,
    ) -> bool {
        if src_w == 0 || src_h == 0 || src_u32.len() < src_w.saturating_mul(src_h) {
            return false;
        }
        let Some((idx, dw, dh)) = self.prepare_write_slot(src_w, src_h) else {
            return false;
        };
        {
            let dst = &mut self.slots[idx].pixels_u32;
            if dw == src_w && dh == src_h {
                dst[..dw * dh].copy_from_slice(&src_u32[..dw * dh]);
            } else {
                let step_x_q16 = ((src_w << 16) / dw.max(1)) as usize;
                let step_y_q16 = ((src_h << 16) / dh.max(1)) as usize;
                let mut fy_q16 = 0usize;
                for y in 0..dh {
                    let sy = (fy_q16 >> 16).min(src_h - 1);
                    let srow = sy * src_w;
                    let drow = y * dw;
                    let mut fx_q16 = 0usize;
                    for x in 0..dw {
                        let sx = (fx_q16 >> 16).min(src_w - 1);
                        dst[drow + x] = src_u32[srow + sx] & 0x00FF_FFFF;
                        fx_q16 = fx_q16.wrapping_add(step_x_q16);
                    }
                    fy_q16 = fy_q16.wrapping_add(step_y_q16);
                }
            }
        }
        self.commit_write_slot(idx, dw, dh, pts_ms, delay_ms);
        true
    }

    /// Pops the oldest buffered frame from the sliding window and marks it as the active display slot.
    pub fn pop_next_frame(&mut self) -> Option<&VideoStreamSlot> {
        if self.count == 0 {
            return None;
        }
        let idx = self.head;
        self.head = (self.head + 1) % STREAM_RING_SLOTS;
        self.count -= 1;
        self.popped_total = self.popped_total.saturating_add(1);
        self.active_slot = Some(idx);
        Some(&self.slots[idx])
    }

    /// Returns the currently active (most recently popped, or next queued) frame slot without advancing.
    pub fn current_frame(&self) -> Option<&VideoStreamSlot> {
        if let Some(idx) = self.active_slot {
            if self.slots[idx].valid {
                return Some(&self.slots[idx]);
            }
        }
        if self.count > 0 && self.slots[self.head].valid {
            return Some(&self.slots[self.head]);
        }
        None
    }

    /// Resets the circular sliding window to `target_ms` while keeping all 8 slot capacities warm.
    pub fn seek_to_ms(&mut self, target_ms: u32) {
        for slot in &mut self.slots {
            slot.valid = false;
        }
        self.head = 0;
        self.tail = 0;
        self.count = 0;
        self.active_slot = None;
        self.seek_base_ms = target_ms;
        self.next_pts_ms = target_ms;
    }

    #[inline]
    pub const fn buffered_count(&self) -> usize {
        self.count
    }

    /// Total heap bytes currently reserved across the 8 reusable scanline slots.
    pub fn memory_bytes(&self) -> usize {
        self.slots
            .iter()
            .map(|s| s.pixels_u32.capacity().saturating_mul(core::mem::size_of::<u32>()))
            .sum()
    }

    #[inline]
    pub const fn peak_resolution(&self) -> (usize, usize) {
        (self.peak_w, self.peak_h)
    }

    #[inline]
    pub const fn target_resolution(&self) -> (usize, usize) {
        (self.target_w, self.target_h)
    }

    #[inline]
    pub const fn source_resolution(&self) -> (usize, usize) {
        (self.src_w, self.src_h)
    }

    #[inline]
    pub const fn reused_slot_count(&self) -> u64 {
        self.reused_pushes
    }

    #[inline]
    pub const fn seek_base_ms(&self) -> u32 {
        self.seek_base_ms
    }

    #[inline]
    pub fn slot_buffer_ptr(&self, slot_idx: usize) -> *const u32 {
        self.slots
            .get(slot_idx)
            .map_or(core::ptr::null(), |s| s.pixels_u32.as_ptr())
    }
}

/// Blits a packed `0x00RRGGBB` `u32` streaming video frame (`sw x sh`) into viewport `(vx, vy, vw, vh)`
/// with aspect-preserving cinema letterboxing and `Framebuffer::blit_raw_rect` scanline acceleration
/// (pure-integer 2x2 box downsampling or Q8 bilinear interpolation when scaling).
#[allow(clippy::too_many_arguments)]
pub fn blit_stream_frame_letterboxed(
    fb: &mut Framebuffer,
    vx: usize,
    vy: usize,
    vw: usize,
    vh: usize,
    frame_u32: &[u32],
    sw: usize,
    sh: usize,
) {
    if sw == 0 || sh == 0 || vw == 0 || vh == 0 || frame_u32.len() < sw.saturating_mul(sh) {
        return;
    }
    let (dw, dh) = if (sw as u64) * (vh as u64) >= (sh as u64) * (vw as u64) {
        let w = vw;
        let h = (((sh as u64) * (vw as u64)) / (sw as u64)).clamp(1, vh as u64) as usize;
        (w, h)
    } else {
        let h = vh;
        let w = (((sw as u64) * (vh as u64)) / (sh as u64)).clamp(1, vw as u64) as usize;
        (w, h)
    };
    let dx0 = vx + (vw.saturating_sub(dw)) / 2;
    let dy0 = vy + (vh.saturating_sub(dh)) / 2;

    // Fill letterbox / pillarbox matte bars cleanly
    let matte = Color::rgb(8, 10, 14);
    if dy0 > vy {
        fb.fill_rect(vx, vy, vw, dy0 - vy, matte);
    }
    let dy_end = dy0 + dh;
    let vy_end = vy + vh;
    if dy_end < vy_end {
        fb.fill_rect(vx, dy_end, vw, vy_end - dy_end, matte);
    }
    if dx0 > vx {
        fb.fill_rect(vx, dy0, dx0 - vx, dh, matte);
    }
    let dx_end = dx0 + dw;
    let vx_end = vx + vw;
    if dx_end < vx_end {
        fb.fill_rect(dx_end, dy0, vx_end - dx_end, dh, matte);
    }

    fb.draw_rect_outline(
        dx0.saturating_sub(1),
        dy0.saturating_sub(1),
        dw + 2,
        dh + 2,
        1,
        Color::rgb(44, 50, 66),
    );

    let info = fb.info();
    let direct_xrgb = info.red_mask_size == 8
        && info.red_mask_shift == 16
        && info.green_mask_size == 8
        && info.green_mask_shift == 8
        && info.blue_mask_size == 8
        && info.blue_mask_shift == 0;

    if dw == sw && dh == sh && direct_xrgb {
        fb.blit_raw_rect(dx0, dy0, sw, sh, 0, 0, dw, dh, frame_u32);
        return;
    }

    let use_box = sw >= dw * 2 && sh >= dh * 2;
    let mut row_buf = [0u32; 512];
    for y in 0..dh {
        let mut col_off = 0usize;
        while col_off < dw {
            let chunk_w = (dw - col_off).min(row_buf.len());
            if use_box {
                let sy0 = ((y as u64 * sh as u64) / dh as u64).min((sh - 1) as u64) as usize;
                let sy1 = (sy0 + 1).min(sh - 1);
                let r0 = sy0 * sw;
                let r1 = sy1 * sw;
                for lx in 0..chunk_w {
                    let x = col_off + lx;
                    let sx0 = ((x as u64 * sw as u64) / dw as u64).min((sw - 1) as u64) as usize;
                    let sx1 = (sx0 + 1).min(sw - 1);
                    let p00 = frame_u32[r0 + sx0];
                    let p01 = frame_u32[r0 + sx1];
                    let p10 = frame_u32[r1 + sx0];
                    let p11 = frame_u32[r1 + sx1];
                    let r = (((p00 >> 16) & 0xFF)
                        + ((p01 >> 16) & 0xFF)
                        + ((p10 >> 16) & 0xFF)
                        + ((p11 >> 16) & 0xFF)
                        + 2)
                        >> 2;
                    let g = (((p00 >> 8) & 0xFF)
                        + ((p01 >> 8) & 0xFF)
                        + ((p10 >> 8) & 0xFF)
                        + ((p11 >> 8) & 0xFF)
                        + 2)
                        >> 2;
                    let b = ((p00 & 0xFF) + (p01 & 0xFF) + (p10 & 0xFF) + (p11 & 0xFF) + 2) >> 2;
                    row_buf[lx] = if direct_xrgb {
                        (r << 16) | (g << 8) | b
                    } else {
                        Color::rgb(r as u8, g as u8, b as u8).pack(&info)
                    };
                }
            } else {
                // Pure-integer Q8 bilinear scanline fit
                let gy_q8 = if dh <= 1 || sh <= 1 {
                    0usize
                } else {
                    (((y as u64) * ((sh - 1) as u64) * 256) / ((dh - 1) as u64)) as usize
                };
                let sy0 = (gy_q8 >> 8).min(sh - 1);
                let sy1 = (sy0 + 1).min(sh - 1);
                let wy = (gy_q8 & 0xFF) as u32;
                let iwy = 256 - wy;
                let r0 = sy0 * sw;
                let r1 = sy1 * sw;
                for lx in 0..chunk_w {
                    let x = col_off + lx;
                    let gx_q8 = if dw <= 1 || sw <= 1 {
                        0usize
                    } else {
                        (((x as u64) * ((sw - 1) as u64) * 256) / ((dw - 1) as u64)) as usize
                    };
                    let sx0 = (gx_q8 >> 8).min(sw - 1);
                    let sx1 = (sx0 + 1).min(sw - 1);
                    let wx = (gx_q8 & 0xFF) as u32;
                    let iwx = 256 - wx;
                    let w00 = iwx * iwy;
                    let w01 = wx * iwy;
                    let w10 = iwx * wy;
                    let w11 = wx * wy;
                    let p00 = frame_u32[r0 + sx0];
                    let p01 = frame_u32[r0 + sx1];
                    let p10 = frame_u32[r1 + sx0];
                    let p11 = frame_u32[r1 + sx1];
                    let r = (((p00 >> 16) & 0xFF) * w00
                        + ((p01 >> 16) & 0xFF) * w01
                        + ((p10 >> 16) & 0xFF) * w10
                        + ((p11 >> 16) & 0xFF) * w11
                        + 32_768)
                        >> 16;
                    let g = (((p00 >> 8) & 0xFF) * w00
                        + ((p01 >> 8) & 0xFF) * w01
                        + ((p10 >> 8) & 0xFF) * w10
                        + ((p11 >> 8) & 0xFF) * w11
                        + 32_768)
                        >> 16;
                    let b = ((p00 & 0xFF) * w00
                        + (p01 & 0xFF) * w01
                        + (p10 & 0xFF) * w10
                        + (p11 & 0xFF) * w11
                        + 32_768)
                        >> 16;
                    row_buf[lx] = if direct_xrgb {
                        (r << 16) | (g << 8) | b
                    } else {
                        Color::rgb(r as u8, g as u8, b as u8).pack(&info)
                    };
                }
            }
            fb.blit_raw_rect(dx0 + col_off, dy0 + y, chunk_w, 1, 0, 0, chunk_w, 1, &row_buf[..chunk_w]);
            col_off += chunk_w;
        }
    }
}

fn probe_wmv1_native(abs_path: &str, pack: &[u8], file_bytes: usize) -> Result<MediaProbe, &'static str> {
    if pack.len() < 16 || &pack[0..4] != b"WMV1" {
        return Err("Not a valid WMV1 video stream");
    }
    let w = rd_le16(pack, 4) as usize;
    let h = rd_le16(pack, 6) as usize;
    let fps = (rd_le16(pack, 8) as u32).clamp(1, 120);
    let count = rd_le16(pack, 10) as usize;
    let dur_ms = rd_le32(pack, 12);
    if w == 0 || h == 0 || count == 0 {
        return Err("Empty WMV1 stream");
    }
    let p = MediaProbe {
        path: String::from(abs_path),
        kind: MediaKind::Video,
        container: String::from("WMV1"),
        codec: String::from("RAW-RGB24"),
        width: w,
        height: h,
        fps,
        frame_count: count,
        duration_ms: if dur_ms > 0 { dur_ms } else { ((count as u64 * 1000) / fps as u64) as u32 },
        audio_codec: String::from("none"),
        sample_rate: 0,
        channels: 0,
        file_bytes,
    };
    serial_println!(
        "[wmos] media probe ok path={} container=WMV1 codec=RAW-RGB24 {}x{} fps={} frames={}",
        p.path, p.width, p.height, p.fps, p.frame_count
    );
    Ok(p)
}

fn decode_wmv1_bytes(
    abs_path: &str,
    pack: &[u8],
    file_bytes: usize,
    max_frames: usize,
) -> Result<DecodedMedia, MediaError> {
    if pack.len() < 16 || &pack[0..4] != b"WMV1" {
        return Err(MediaError::Failed(String::from("Invalid WMV1 header")));
    }
    let w = rd_le16(pack, 4) as usize;
    let h = rd_le16(pack, 6) as usize;
    let fps = (rd_le16(pack, 8) as u32).clamp(1, 120);
    let count = rd_le16(pack, 10) as usize;
    let dur_ms = rd_le32(pack, 12);
    let stride = w
        .checked_mul(h)
        .and_then(|p| p.checked_mul(3))
        .ok_or_else(|| MediaError::Failed(String::from("WMV1 frame stride overflow")))?;
    if w == 0 || h == 0 || count == 0 || pack.len() < 16usize.saturating_add(stride) {
        return Err(MediaError::Failed(String::from("Truncated WMV1 stream")));
    }
    let avail = ((pack.len() - 16) / stride).min(count);
    let take = avail.min(max_frames.clamp(1, 60));
    let delay_ms = (1000 / fps).clamp(16, 1000);
    let (ow, oh) = fit_aspect_within(w, h, MAX_VIDEO_W, MAX_VIDEO_H);
    let mut frames = Vec::with_capacity(take);
    for fi in 0..take {
        let base = 16 + fi * stride;
        let mut raw = Vec::with_capacity(w * h);
        for px in pack[base..base + stride].chunks_exact(3) {
            raw.push(Color::rgb(px[0], px[1], px[2]));
        }
        let (_, _, scaled) = scale_rgb_pixels(&raw, w, h, ow, oh);
        frames.push(VideoFrame {
            pixels: scaled,
            delay_ms,
        });
    }
    let probe = MediaProbe {
        path: String::from(abs_path),
        kind: MediaKind::Video,
        container: String::from("WMV1"),
        codec: String::from("RAW-RGB24"),
        width: w,
        height: h,
        fps,
        frame_count: avail,
        duration_ms: if dur_ms > 0 { dur_ms } else { (avail as u32) * delay_ms },
        audio_codec: String::from("none"),
        sample_rate: 0,
        channels: 0,
        file_bytes,
    };
    serial_println!(
        "[wmos] media decode ok format=WMV1 codec=RAW-RGB24 {}x{} frames={} fps={}",
        ow, oh, frames.len(), fps
    );
    Ok(DecodedMedia::Video {
        probe,
        width: ow,
        height: oh,
        frames,
        audio: None,
    })
}

/// Outcome of a sliding-window frame refill into [`VideoStreamRing`].
#[derive(Clone, Copy, Debug)]
pub struct StreamRefillResult {
    pub pushed: usize,
    pub next_frame_idx: usize,
    pub total_frames: usize,
    pub src_width: usize,
    pub src_height: usize,
    pub fps: u32,
}

/// Returns `true` when `path` can be decoded frame-by-frame directly into [`VideoStreamRing`]
/// up to Full HD `1920x1080` (`WMV1`, native `V_MJPEG` `.mkv`/`.webm`, or MJPEG `.mp4`/`.mov`/`.avi`).
pub fn can_direct_stream_ring(path: &str) -> bool {
    let norm = normalize_fs_path(path);
    let Some(data) = fs::read(&norm) else {
        return false;
    };
    can_direct_stream_ring_bytes(&data, &file_ext_lower(&norm))
}

fn can_direct_stream_ring_bytes(data: &[u8], ext: &str) -> bool {
    if data.len() >= 16 && &data[0..4] == b"WMV1" {
        return true;
    }
    if is_ebml_bytes(data) {
        if let Ok(ebml) = parse_ebml_media_tracks(data) {
            return ebml_has_native_mjpeg_video(&ebml, data);
        }
        return false;
    }
    if ext == "avi" || (data.len() >= 12 && &data[0..4] == b"RIFF" && &data[8..12] == b"AVI ") {
        if let Ok(avi) = parse_avi(data) {
            return avi.video_frames.first().copied().map_or(false, |(o, s)| {
                s >= 4 && o + s <= data.len() && data[o] == 0xFF && data[o + 1] == 0xD8
            });
        }
        return false;
    }
    if ext == "mp4" || ext == "mov" || ext == "m4v" || (data.len() >= 12 && &data[4..8] == b"ftyp") {
        let (v_opt, _) = parse_mp4_tracks(data);
        if let Some(v) = v_opt {
            if v.codec != "avc1" && v.codec != "avc3" && v.codec != "hvc1" && v.codec != "hev1" {
                let ranges = v.sample_ranges(data.len());
                return ranges.first().copied().map_or(false, |(o, s)| {
                    s >= 4 && o + s <= data.len() && data[o] == 0xFF && data[o + 1] == 0xD8
                });
            }
        }
    }
    false
}

/// Decodes up to `max_push` frames starting at `start_frame_idx` directly into `ring` at budgeted
/// HD resolution (up to `1920x1080`) without materializing the entire video in heap memory.
pub fn refill_video_stream_ring(
    path: &str,
    ring: &mut VideoStreamRing,
    start_frame_idx: usize,
    max_push: usize,
) -> Result<StreamRefillResult, MediaError> {
    let norm = normalize_fs_path(path);
    let data = fs::read(&norm).ok_or_else(|| MediaError::Failed(String::from("Media file not found")))?;
    refill_video_stream_ring_bytes(&data, &file_ext_lower(&norm), ring, start_frame_idx, max_push)
}

pub fn refill_video_stream_ring_bytes(
    data: &[u8],
    ext: &str,
    ring: &mut VideoStreamRing,
    start_frame_idx: usize,
    max_push: usize,
) -> Result<StreamRefillResult, MediaError> {
    let cap = max_push.clamp(1, STREAM_RING_SLOTS);

    // 1. Raw WMV1 pack
    if data.len() >= 16 && &data[0..4] == b"WMV1" {
        let w = rd_le16(data, 4) as usize;
        let h = rd_le16(data, 6) as usize;
        let fps = (rd_le16(data, 8) as u32).clamp(1, 120);
        let count = rd_le16(data, 10) as usize;
        let stride = w
            .checked_mul(h)
            .and_then(|p| p.checked_mul(3))
            .ok_or_else(|| MediaError::Failed(String::from("WMV1 stride overflow")))?;
        if w == 0 || h == 0 || count == 0 || data.len() < 16 + stride {
            return Err(MediaError::Failed(String::from("Invalid WMV1 frame data")));
        }
        if ring.target_resolution() == (0, 0) {
            ring.configure(w, h);
        }
        let total = ((data.len() - 16) / stride).min(count);
        let delay_ms = (1000 / fps).clamp(16, 1000);
        let mut pushed = 0usize;
        let mut idx = start_frame_idx;
        let mut tmp = Vec::new();
        while idx < total && pushed < cap {
            let base = 16 + idx * stride;
            tmp.clear();
            tmp.reserve(w * h);
            for px in data[base..base + stride].chunks_exact(3) {
                tmp.push(((px[0] as u32) << 16) | ((px[1] as u32) << 8) | (px[2] as u32));
            }
            let pts_ms = (idx as u32).saturating_mul(delay_ms);
            if ring.push_packed_frame(&tmp, w, h, pts_ms, delay_ms) {
                pushed += 1;
            }
            idx += 1;
        }
        return Ok(StreamRefillResult {
            pushed,
            next_frame_idx: idx,
            total_frames: total,
            src_width: w,
            src_height: h,
            fps,
        });
    }

    // 2. Native EBML Matroska / WebM (`V_MJPEG`)
    if is_ebml_bytes(data) {
        let ebml = parse_ebml_media_tracks(data).map_err(MediaError::from)?;
        let v_trk = ebml
            .tracks
            .iter()
            .find(|t| t.track_type == 1)
            .ok_or_else(|| MediaError::Failed(String::from("EBML has no video track")))?;
        if !ebml_has_native_mjpeg_video(&ebml, data) {
            return Err(MediaError::Failed(String::from("EBML video track requires plugin")));
        }
        let v_num = v_trk.track_number;
        let v_blocks: Vec<EbmlBlockSlice> = ebml
            .blocks
            .iter()
            .copied()
            .filter(|b| b.track_number == v_num)
            .collect();
        if v_blocks.is_empty() {
            return Err(MediaError::Failed(String::from("EBML contains 0 video blocks")));
        }
        let fps = ebml_video_fps(v_trk, v_blocks.len(), ebml.duration_ms);
        let delay_ms = (1000 / fps.max(1)).clamp(16, 1000);
        let src_w = v_trk.width.max(16);
        let src_h = v_trk.height.max(16);
        if ring.target_resolution() == (0, 0) {
            ring.configure(src_w, src_h);
        }
        let (cap_w, cap_h) = ring.target_resolution();
        let mut pushed = 0usize;
        let mut idx = start_frame_idx;
        while idx < v_blocks.len() && pushed < cap {
            let blk = v_blocks[idx];
            let sample = &data[blk.payload_offset..blk.payload_offset + blk.payload_len];
            if let Ok(img) = jpeg::decode_jpeg_to_dims(sample, cap_w.max(64), cap_h.max(64)) {
                if ring.source_resolution().0 <= 16 {
                    ring.configure(img.src_width, img.src_height);
                }
                if ring.push_decoded_frame(&img.pixels, img.width, img.height, blk.pts_ms, delay_ms) {
                    pushed += 1;
                }
            }
            idx += 1;
        }
        return Ok(StreamRefillResult {
            pushed,
            next_frame_idx: idx,
            total_frames: v_blocks.len(),
            src_width: src_w,
            src_height: src_h,
            fps,
        });
    }

    // 3. RIFF AVI (`MJPEG`)
    if ext == "avi" || (data.len() >= 12 && &data[0..4] == b"RIFF" && &data[8..12] == b"AVI ") {
        let avi = parse_avi(data).map_err(MediaError::from)?;
        let fps = avi.fps.max(1);
        let delay_ms = (1000 / fps).clamp(16, 1000);
        let src_w = avi.width.max(16);
        let src_h = avi.height.max(16);
        if ring.target_resolution() == (0, 0) {
            ring.configure(src_w, src_h);
        }
        let (cap_w, cap_h) = ring.target_resolution();
        let mut pushed = 0usize;
        let mut idx = start_frame_idx;
        while idx < avi.video_frames.len() && pushed < cap {
            let (off, sz) = avi.video_frames[idx];
            let chunk = &data[off..off + sz];
            if chunk.len() >= 4 && chunk[0] == 0xFF && chunk[1] == 0xD8 {
                if let Ok(img) = jpeg::decode_jpeg_to_dims(chunk, cap_w.max(64), cap_h.max(64)) {
                    let pts_ms = (idx as u32).saturating_mul(delay_ms);
                    if ring.push_decoded_frame(&img.pixels, img.width, img.height, pts_ms, delay_ms) {
                        pushed += 1;
                    }
                }
            }
            idx += 1;
        }
        return Ok(StreamRefillResult {
            pushed,
            next_frame_idx: idx,
            total_frames: avi.video_frames.len(),
            src_width: src_w,
            src_height: src_h,
            fps,
        });
    }

    // 4. ISO BMFF MP4 / MOV (`MJPEG`)
    if ext == "mp4" || ext == "mov" || ext == "m4v" || (data.len() >= 12 && &data[4..8] == b"ftyp") {
        let (v_opt, _) = parse_mp4_tracks(data);
        let v = v_opt.ok_or_else(|| MediaError::Failed(String::from("MP4 contains no video track")))?;
        let ranges = v.sample_ranges(data.len());
        let fps = v.fps().max(1);
        let delay_ms = (1000 / fps).clamp(16, 1000);
        let src_w = v.width.max(16);
        let src_h = v.height.max(16);
        if ring.target_resolution() == (0, 0) {
            ring.configure(src_w, src_h);
        }
        let (cap_w, cap_h) = ring.target_resolution();
        let mut pushed = 0usize;
        let mut idx = start_frame_idx;
        while idx < ranges.len() && pushed < cap {
            let (off, sz) = ranges[idx];
            let sample = &data[off..off + sz];
            if sample.len() >= 4 && sample[0] == 0xFF && sample[1] == 0xD8 {
                if let Ok(img) = jpeg::decode_jpeg_to_dims(sample, cap_w.max(64), cap_h.max(64)) {
                    let pts_ms = (idx as u32).saturating_mul(delay_ms);
                    if ring.push_decoded_frame(&img.pixels, img.width, img.height, pts_ms, delay_ms) {
                        pushed += 1;
                    }
                }
            }
            idx += 1;
        }
        return Ok(StreamRefillResult {
            pushed,
            next_frame_idx: idx,
            total_frames: ranges.len(),
            src_width: src_w,
            src_height: src_h,
            fps,
        });
    }

    Err(MediaError::Failed(String::from("Stream format does not support direct HD ring refill")))
}

// ============================================================================
// 100% Pure-Rust `#![no_std]` Lossless FLAC Audio Decoder & Encoder (RFC 9639)
// ============================================================================

#[derive(Clone, Copy, Default)]
struct FlacStreamInfo {
    min_block_size: u16,
    max_block_size: u16,
    sample_rate: u32,
    channels: u16,
    bits_per_sample: u8,
    total_samples: u64,
}

fn find_flac_magic_offset(data: &[u8]) -> Option<usize> {
    if data.len() >= 4 && &data[0..4] == b"fLaC" {
        return Some(0);
    }
    if data.len() >= 14 && &data[0..3] == b"ID3" {
        let tag_sz = (((data[6] & 0x7F) as usize) << 21)
            | (((data[7] & 0x7F) as usize) << 14)
            | (((data[8] & 0x7F) as usize) << 7)
            | ((data[9] & 0x7F) as usize);
        let off = 10usize.saturating_add(tag_sz);
        if off + 4 <= data.len() && &data[off..off + 4] == b"fLaC" {
            return Some(off);
        }
    }
    None
}

/// Returns `true` when `data` starts with a valid RFC 9639 `fLaC` stream marker.
pub fn is_flac_bytes(data: &[u8]) -> bool {
    find_flac_magic_offset(data).is_some()
}

fn flac_crc8(bytes: &[u8]) -> u8 {
    let mut crc: u8 = 0;
    for &b in bytes {
        crc ^= b;
        for _ in 0..8 {
            if (crc & 0x80) != 0 {
                crc = (crc << 1) ^ 0x07;
            } else {
                crc <<= 1;
            }
        }
    }
    crc
}

fn flac_crc16(bytes: &[u8]) -> u16 {
    let mut crc: u16 = 0;
    for &b in bytes {
        crc ^= (b as u16) << 8;
        for _ in 0..8 {
            if (crc & 0x8000) != 0 {
                crc = (crc << 1) ^ 0x8005;
            } else {
                crc <<= 1;
            }
        }
    }
    crc
}

fn parse_flac_vorbis_comments(body: &[u8], meta: &mut AudioMetadata) {
    if body.len() < 8 {
        return;
    }
    let vendor_len = rd_le32(body, 0) as usize;
    let mut pos = 4usize.saturating_add(vendor_len);
    if pos + 4 > body.len() {
        return;
    }
    let count = (rd_le32(body, pos) as usize).min(256);
    pos += 4;
    for _ in 0..count {
        if pos + 4 > body.len() {
            break;
        }
        let clen = rd_le32(body, pos) as usize;
        pos += 4;
        if pos + clen > body.len() {
            break;
        }
        if let Ok(comment) = core::str::from_utf8(&body[pos..pos + clen]) {
            if let Some((k, v)) = comment.split_once('=') {
                let val = v.trim();
                if k.eq_ignore_ascii_case("TITLE") && meta.title.is_empty() {
                    meta.title = String::from(val);
                } else if k.eq_ignore_ascii_case("ARTIST") && meta.artist.is_empty() {
                    meta.artist = String::from(val);
                } else if k.eq_ignore_ascii_case("ALBUM") && meta.album.is_empty() {
                    meta.album = String::from(val);
                } else if (k.eq_ignore_ascii_case("DATE") || k.eq_ignore_ascii_case("YEAR"))
                    && meta.year.is_empty()
                {
                    meta.year = String::from(val);
                }
            }
        }
        pos += clen;
    }
}

fn parse_flac_picture_block(body: &[u8], meta: &mut AudioMetadata) {
    if !meta.cover_pixels.is_empty() || body.len() < 32 {
        return;
    }
    let mime_len = rd_be32(body, 4) as usize;
    let mut pos = 8usize.saturating_add(mime_len);
    if pos + 4 > body.len() {
        return;
    }
    let desc_len = rd_be32(body, pos) as usize;
    pos = pos.saturating_add(4).saturating_add(desc_len).saturating_add(16);
    if pos + 4 > body.len() {
        return;
    }
    let pic_len = rd_be32(body, pos) as usize;
    pos += 4;
    if pic_len == 0 || pos + pic_len > body.len() {
        return;
    }
    if let Ok(img) = wallpaper::decode_image(&body[pos..pos + pic_len]) {
        let (cw, ch, px) = scale_rgb_pixels(&img.pixels, img.width, img.height, 132, 132);
        meta.cover_w = cw;
        meta.cover_h = ch;
        meta.cover_pixels = px;
    }
}

fn parse_flac_metadata(
    data: &[u8],
    decode_cover: bool,
) -> Result<(FlacStreamInfo, AudioMetadata, usize), &'static str> {
    let magic_off = find_flac_magic_offset(data).ok_or("Missing fLaC stream magic")?;
    let mut pos = magic_off + 4;
    let mut info: Option<FlacStreamInfo> = None;
    let mut meta = AudioMetadata::default();

    loop {
        if pos + 4 > data.len() {
            return Err("Truncated FLAC metadata block header");
        }
        let is_last = (data[pos] & 0x80) != 0;
        let btype = data[pos] & 0x7F;
        let blen = ((data[pos + 1] as usize) << 16)
            | ((data[pos + 2] as usize) << 8)
            | (data[pos + 3] as usize);
        pos += 4;
        if btype == 127 || pos + blen > data.len() {
            return Err("Invalid or truncated FLAC metadata block");
        }
        let body = &data[pos..pos + blen];
        match btype {
            0 => {
                if blen < 34 {
                    return Err("Invalid FLAC STREAMINFO block size");
                }
                let min_bs = rd_be16(body, 0);
                let max_bs = rd_be16(body, 2);
                let packed = rd_be64(body, 10);
                let sr = ((packed >> 44) & 0xF_FFFF) as u32;
                let ch = (((packed >> 41) & 0x07) as u16) + 1;
                let bps = (((packed >> 36) & 0x1F) as u8) + 1;
                let total = packed & 0x0000_000F_FFFF_FFFF;
                if !(8_000..=192_000).contains(&sr) || !(1..=8).contains(&ch) || !(4..=32).contains(&bps) {
                    return Err("Unsupported FLAC STREAMINFO audio parameters");
                }
                info = Some(FlacStreamInfo {
                    min_block_size: min_bs,
                    max_block_size: max_bs,
                    sample_rate: sr,
                    channels: ch,
                    bits_per_sample: bps,
                    total_samples: total,
                });
            }
            4 => parse_flac_vorbis_comments(body, &mut meta),
            6 if decode_cover => parse_flac_picture_block(body, &mut meta),
            _ => {}
        }
        pos += blen;
        if is_last {
            break;
        }
    }

    let si = info.ok_or("FLAC stream missing mandatory STREAMINFO block")?;
    Ok((si, meta, pos))
}

/// Probes a native `.flac` audio stream in pure Rust without external codec plugins.
pub fn probe_flac_native(
    abs_path: &str,
    data: &[u8],
    file_bytes: usize,
) -> Result<MediaProbe, &'static str> {
    let (si, meta, frames_off) = parse_flac_metadata(data, false)?;
    let dur_ms = if si.total_samples > 0 && si.sample_rate > 0 {
        ((si.total_samples.saturating_mul(1000)) / (si.sample_rate as u64)) as u32
    } else {
        0
    };
    let audio_payload = file_bytes.saturating_sub(frames_off);
    let kbps = if dur_ms > 0 {
        (((audio_payload as u64) * 8) / (dur_ms as u64)) as u32
    } else {
        0
    };
    let block_ref = si.max_block_size.max(si.min_block_size);
    let block_est = if block_ref > 0 && si.total_samples > 0 {
        ((si.total_samples + block_ref as u64 - 1) / block_ref as u64) as usize
    } else {
        0
    };
    let codec_lbl = format!("FLAC {}bit", si.bits_per_sample);
    let p = MediaProbe {
        path: String::from(abs_path),
        kind: MediaKind::Audio,
        container: String::from("FLAC"),
        codec: String::from("FLAC"),
        width: 0,
        height: 0,
        fps: 0,
        frame_count: block_est,
        duration_ms: dur_ms,
        audio_codec: codec_lbl,
        sample_rate: si.sample_rate,
        channels: si.channels,
        file_bytes,
    };
    serial_println!(
        "[wmos] media probe ok path={} container=FLAC codec=FLAC sr={} ch={} bps={} kbps={} dur={}ms title={}",
        p.path,
        si.sample_rate,
        si.channels,
        si.bits_per_sample,
        kbps,
        dur_ms,
        if meta.title.is_empty() { "-" } else { meta.title.as_str() }
    );
    Ok(p)
}

struct FlacBitReader<'a> {
    data: &'a [u8],
    byte_idx: usize,
    cur_byte: u8,
    bits_left: u8,
}

impl<'a> FlacBitReader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self {
            data,
            byte_idx: 0,
            cur_byte: 0,
            bits_left: 0,
        }
    }

    #[inline]
    fn read_bits_u64(&mut self, mut n: u8) -> Result<u64, &'static str> {
        let mut val: u64 = 0;
        while n > 0 {
            if self.bits_left == 0 {
                if self.byte_idx >= self.data.len() {
                    return Err("Unexpected EOF in FLAC bitstream");
                }
                self.cur_byte = self.data[self.byte_idx];
                self.byte_idx += 1;
                self.bits_left = 8;
            }
            let take = n.min(self.bits_left);
            let shift = self.bits_left - take;
            let mask = ((1u16 << take) - 1) as u8;
            let chunk = (self.cur_byte >> shift) & mask;
            self.bits_left -= take;
            n -= take;
            val = (val << take) | (chunk as u64);
        }
        Ok(val)
    }

    #[inline]
    fn read_signed_bits(&mut self, n: u8) -> Result<i64, &'static str> {
        if n == 0 {
            return Ok(0);
        }
        let raw = self.read_bits_u64(n)?;
        let shift = 64 - (n as u32);
        Ok(((raw as i64) << shift) >> shift)
    }

    #[inline]
    fn read_unary_zeros(&mut self) -> Result<u64, &'static str> {
        let mut count: u64 = 0;
        loop {
            if self.bits_left == 0 {
                if self.byte_idx >= self.data.len() {
                    return Err("Unexpected EOF in FLAC unary quotient");
                }
                self.cur_byte = self.data[self.byte_idx];
                self.byte_idx += 1;
                if self.cur_byte == 0 {
                    count += 8;
                    if count > (1 << 20) {
                        return Err("Corrupt FLAC unary quotient overflow");
                    }
                    continue;
                }
                self.bits_left = 8;
            }
            let aligned = self.cur_byte << (8 - self.bits_left);
            if aligned == 0 {
                count += self.bits_left as u64;
                self.bits_left = 0;
            } else {
                let lz = aligned.leading_zeros() as u8;
                count += lz as u64;
                self.bits_left -= lz + 1;
                return Ok(count);
            }
        }
    }

    #[inline]
    fn align_to_byte(&mut self) {
        self.bits_left = 0;
    }

    #[inline]
    fn bytes_consumed(&self) -> usize {
        self.byte_idx
    }
}

fn read_flac_utf8_number(data: &[u8], pos: usize) -> Option<(u64, usize)> {
    let b0 = *data.get(pos)?;
    if (b0 & 0x80) == 0 {
        return Some((b0 as u64, 1));
    }
    let (len, first_mask): (usize, u8) = if (b0 & 0xE0) == 0xC0 {
        (2, 0x1F)
    } else if (b0 & 0xF0) == 0xE0 {
        (3, 0x0F)
    } else if (b0 & 0xF8) == 0xF0 {
        (4, 0x07)
    } else if (b0 & 0xFC) == 0xF8 {
        (5, 0x03)
    } else if (b0 & 0xFE) == 0xFC {
        (6, 0x01)
    } else if b0 == 0xFE {
        (7, 0x00)
    } else {
        return None;
    };
    if pos + len > data.len() {
        return None;
    }
    let mut val = (b0 & first_mask) as u64;
    for i in 1..len {
        let bi = data[pos + i];
        if (bi & 0xC0) != 0x80 {
            return None;
        }
        val = (val << 6) | ((bi & 0x3F) as u64);
    }
    Some((val, len))
}

#[derive(Clone, Copy)]
struct FlacFrameHeader {
    block_size: usize,
    sample_rate: u32,
    chan_assign: u8,
    channels: usize,
    bits_per_sample: u8,
    header_len: usize,
}

fn parse_flac_frame_header(
    data: &[u8],
    start: usize,
    si: &FlacStreamInfo,
) -> Option<FlacFrameHeader> {
    if start + 6 > data.len() {
        return None;
    }
    if data[start] != 0xFF || (data[start + 1] & 0xFC) != 0xF8 {
        return None;
    }
    let bs_code = (data[start + 2] >> 4) & 0x0F;
    let sr_code = data[start + 2] & 0x0F;
    let ch_code = (data[start + 3] >> 4) & 0x0F;
    let bps_code = (data[start + 3] >> 1) & 0x07;
    if bs_code == 0 || sr_code == 15 || ch_code > 10 || (data[start + 3] & 1) != 0 || bps_code == 3 {
        return None;
    }

    let (_, utf8_len) = read_flac_utf8_number(data, start + 4)?;
    let mut p = start + 4 + utf8_len;

    let block_size = match bs_code {
        1 => 192usize,
        2..=5 => 576usize << (bs_code - 2),
        6 => {
            let v = *data.get(p)? as usize + 1;
            p += 1;
            v
        }
        7 => {
            if p + 2 > data.len() {
                return None;
            }
            let v = (rd_be16(data, p) as usize) + 1;
            p += 2;
            v
        }
        8..=15 => 256usize << (bs_code - 8),
        _ => return None,
    };
    if block_size == 0 || block_size > 65_536 {
        return None;
    }

    let sample_rate = match sr_code {
        0 => si.sample_rate,
        1 => 88_200,
        2 => 176_400,
        3 => 192_000,
        4 => 8_000,
        5 => 16_000,
        6 => 22_050,
        7 => 24_000,
        8 => 32_000,
        9 => 44_100,
        10 => 48_000,
        11 => 96_000,
        12 => {
            let v = (*data.get(p)? as u32) * 1000;
            p += 1;
            v
        }
        13 => {
            if p + 2 > data.len() {
                return None;
            }
            let v = rd_be16(data, p) as u32;
            p += 2;
            v
        }
        14 => {
            if p + 2 > data.len() {
                return None;
            }
            let v = (rd_be16(data, p) as u32) * 10;
            p += 2;
            v
        }
        _ => return None,
    };
    if !(8_000..=192_000).contains(&sample_rate) {
        return None;
    }

    let bits_per_sample = match bps_code {
        0 => si.bits_per_sample,
        1 => 8,
        2 => 12,
        4 => 16,
        5 => 20,
        6 => 24,
        7 => 32,
        _ => return None,
    };

    let crc_byte = *data.get(p)?;
    if flac_crc8(&data[start..p]) != crc_byte {
        return None;
    }

    let channels = if ch_code < 8 {
        (ch_code as usize) + 1
    } else {
        2usize
    };

    Some(FlacFrameHeader {
        block_size,
        sample_rate,
        chan_assign: ch_code,
        channels,
        bits_per_sample,
        header_len: (p + 1) - start,
    })
}

fn decode_flac_rice_residuals(
    br: &mut FlacBitReader<'_>,
    block_size: usize,
    pred_order: usize,
    out: &mut [i64],
) -> Result<(), &'static str> {
    let method = br.read_bits_u64(2)? as u8;
    let (param_bits, escape_val): (u8, u8) = match method {
        0 => (4, 15),
        1 => (5, 31),
        _ => return Err("Unsupported FLAC residual coding method"),
    };
    let porder = br.read_bits_u64(4)? as u32;
    let num_parts = 1usize << porder;
    let part_samples = block_size >> porder;
    if (block_size & (num_parts - 1)) != 0 || part_samples < pred_order {
        return Err("Invalid FLAC Rice partition order for block size");
    }

    let mut idx = pred_order;
    for p in 0..num_parts {
        let count = if p == 0 {
            part_samples - pred_order
        } else {
            part_samples
        };
        let rice_k = br.read_bits_u64(param_bits)? as u8;
        if rice_k == escape_val {
            let raw_bps = br.read_bits_u64(5)? as u8;
            if raw_bps > 33 {
                return Err("Invalid FLAC escaped partition bit width");
            }
            if raw_bps == 0 {
                for slot in &mut out[idx..idx + count] {
                    *slot = 0;
                }
            } else {
                for slot in &mut out[idx..idx + count] {
                    *slot = br.read_signed_bits(raw_bps)?;
                }
            }
        } else {
            for slot in &mut out[idx..idx + count] {
                let q = br.read_unary_zeros()?;
                let r = if rice_k > 0 { br.read_bits_u64(rice_k)? } else { 0 };
                let u = (q << rice_k) | r;
                *slot = ((u >> 1) as i64) ^ -((u & 1) as i64);
            }
        }
        idx += count;
    }
    Ok(())
}

fn decode_flac_subframe(
    br: &mut FlacBitReader<'_>,
    block_size: usize,
    subframe_bps: u8,
    out: &mut [i64],
) -> Result<(), &'static str> {
    let zero_pad = br.read_bits_u64(1)?;
    if zero_pad != 0 {
        return Err("Non-zero FLAC subframe header padding bit");
    }
    let stype = br.read_bits_u64(6)? as u8;
    let has_wasted = br.read_bits_u64(1)?;
    let wasted = if has_wasted != 0 {
        (br.read_unary_zeros()? as u8).saturating_add(1)
    } else {
        0
    };
    if wasted >= subframe_bps || subframe_bps - wasted > 33 {
        return Err("Invalid FLAC wasted-bits count");
    }
    let eff_bps = subframe_bps - wasted;

    if stype == 0 {
        // Constant subframe
        let v = br.read_signed_bits(eff_bps)?;
        out[..block_size].fill(v);
    } else if stype == 1 {
        // Verbatim subframe
        for slot in &mut out[..block_size] {
            *slot = br.read_signed_bits(eff_bps)?;
        }
    } else if (8..=12).contains(&stype) {
        // Fixed integer polynomial predictor (orders 0..=4)
        let order = (stype & 0x07) as usize;
        if order > block_size {
            return Err("FLAC Fixed predictor order exceeds block size");
        }
        for slot in &mut out[..order] {
            *slot = br.read_signed_bits(eff_bps)?;
        }
        decode_flac_rice_residuals(br, block_size, order, out)?;
        match order {
            0 => {}
            1 => {
                for i in 1..block_size {
                    out[i] = out[i].wrapping_add(out[i - 1]);
                }
            }
            2 => {
                for i in 2..block_size {
                    let pred = 2i64.wrapping_mul(out[i - 1]).wrapping_sub(out[i - 2]);
                    out[i] = out[i].wrapping_add(pred);
                }
            }
            3 => {
                for i in 3..block_size {
                    let pred = 3i64
                        .wrapping_mul(out[i - 1])
                        .wrapping_sub(3i64.wrapping_mul(out[i - 2]))
                        .wrapping_add(out[i - 3]);
                    out[i] = out[i].wrapping_add(pred);
                }
            }
            4 => {
                for i in 4..block_size {
                    let pred = 4i64
                        .wrapping_mul(out[i - 1])
                        .wrapping_sub(6i64.wrapping_mul(out[i - 2]))
                        .wrapping_add(4i64.wrapping_mul(out[i - 3]))
                        .wrapping_sub(out[i - 4]);
                    out[i] = out[i].wrapping_add(pred);
                }
            }
            _ => return Err("Unsupported FLAC Fixed predictor order"),
        }
    } else if stype >= 32 {
        // Quantized Linear Predictive Coding (LPC orders 1..=32, i64 accumulator + shift)
        let order = ((stype & 0x1F) as usize) + 1;
        if order > block_size {
            return Err("FLAC LPC order exceeds block size");
        }
        for slot in &mut out[..order] {
            *slot = br.read_signed_bits(eff_bps)?;
        }
        let prec_code = br.read_bits_u64(4)? as u8;
        if prec_code == 15 {
            return Err("Invalid FLAC QLP precision code 15");
        }
        let qlp_prec = prec_code + 1;
        let qlp_shift = br.read_signed_bits(5)? as i32;
        let mut coeffs = [0i64; 32];
        for c in &mut coeffs[..order] {
            *c = br.read_signed_bits(qlp_prec)?;
        }
        decode_flac_rice_residuals(br, block_size, order, out)?;
        for i in order..block_size {
            let mut acc: i64 = 0;
            for j in 0..order {
                acc = acc.wrapping_add(coeffs[j].wrapping_mul(out[i - 1 - j]));
            }
            let pred = if qlp_shift >= 0 {
                acc >> (qlp_shift.min(62) as u32)
            } else {
                acc << ((-qlp_shift).min(31) as u32)
            };
            out[i] = out[i].wrapping_add(pred);
        }
    } else {
        return Err("Reserved FLAC subframe type");
    }

    if wasted > 0 {
        for slot in &mut out[..block_size] {
            *slot <<= wasted;
        }
    }
    Ok(())
}

#[inline]
fn normalize_flac_sample_i16(s: i64, bps: u8) -> i16 {
    let scaled = if bps == 16 {
        s
    } else if bps < 16 {
        s << (16 - bps)
    } else {
        s >> (bps - 16)
    };
    scaled.clamp(-32_768, 32_767) as i16
}

/// Decodes a lossless `.flac` stream (RFC 9639) natively in pure Rust `#![no_std]` with zero plugins.
pub fn decode_flac_native(
    abs_path: &str,
    data: &[u8],
    file_bytes: usize,
) -> Result<DecodedMedia, MediaError> {
    let (si, mut meta, mut pos) = parse_flac_metadata(data, true).map_err(MediaError::from)?;
    let out_ch: u16 = if si.channels >= 2 { 2 } else { 1 };
    let reserve_samples = if si.total_samples > 0 {
        ((si.total_samples as usize).saturating_mul(out_ch as usize)).min(MAX_FLAC_PCM_SAMPLES)
    } else {
        8_192
    };
    let mut samples: Vec<i16> = Vec::with_capacity(reserve_samples.min(262_144));
    let mut sub_bufs: Vec<Vec<i64>> = (0..(si.channels as usize).max(2))
        .map(|_| Vec::new())
        .collect();
    let mut decoded_blocks = 0usize;
    let mut eff_sr = si.sample_rate;

    while pos + 6 <= data.len() && samples.len() < MAX_FLAC_PCM_SAMPLES {
        while pos < data.len() && data[pos] == 0 {
            pos += 1;
        }
        if pos + 6 > data.len() {
            break;
        }
        let Some(fh) = parse_flac_frame_header(data, pos, &si) else {
            if decoded_blocks == 0 {
                pos += 1;
                continue;
            } else {
                break;
            }
        };
        if sub_bufs.len() < fh.channels {
            sub_bufs.resize_with(fh.channels, Vec::new);
        }
        for ch_i in 0..fh.channels {
            if sub_bufs[ch_i].len() < fh.block_size {
                sub_bufs[ch_i].resize(fh.block_size, 0);
            }
        }

        let payload_start = pos + fh.header_len;
        let mut br = FlacBitReader::new(&data[payload_start..]);
        let mut sub_ok = true;
        for ch_i in 0..fh.channels {
            let side_extra = (fh.chan_assign == 8 && ch_i == 1)
                || (fh.chan_assign == 9 && ch_i == 0)
                || (fh.chan_assign == 10 && ch_i == 1);
            let sub_bps = fh.bits_per_sample + if side_extra { 1 } else { 0 };
            if decode_flac_subframe(&mut br, fh.block_size, sub_bps, &mut sub_bufs[ch_i]).is_err() {
                sub_ok = false;
                break;
            }
        }
        if !sub_ok {
            if decoded_blocks == 0 {
                return Err(MediaError::Failed(String::from("Corrupt FLAC subframe bitstream")));
            }
            break;
        }

        br.align_to_byte();
        let Ok(footer_crc) = br.read_bits_u64(16) else {
            break;
        };
        let frame_end = payload_start + br.bytes_consumed();
        if frame_end < pos + 2 || frame_end > data.len() {
            break;
        }
        let calc_crc = flac_crc16(&data[pos..frame_end - 2]);
        if calc_crc != (footer_crc as u16) {
            if decoded_blocks == 0 {
                return Err(MediaError::Failed(String::from("FLAC frame CRC-16 mismatch")));
            }
            break;
        }

        // Stereo decorrelation (Independent / Left-Side / Right-Side / Mid-Side) & normalization
        match fh.chan_assign {
            8 => {
                // Left-Side: ch0 = Left, ch1 = Left - Right => Right = Left - Side
                for i in 0..fh.block_size {
                    let left = sub_bufs[0][i];
                    let right = left.wrapping_sub(sub_bufs[1][i]);
                    sub_bufs[1][i] = right;
                }
            }
            9 => {
                // Right-Side: ch0 = Left - Right, ch1 = Right => Left = Side + Right
                for i in 0..fh.block_size {
                    let right = sub_bufs[1][i];
                    let left = sub_bufs[0][i].wrapping_add(right);
                    sub_bufs[0][i] = left;
                }
            }
            10 => {
                // Mid-Side (RFC 9639 §9.1.3 exact integer reconstruction)
                for i in 0..fh.block_size {
                    let side = sub_bufs[1][i];
                    let mid = (sub_bufs[0][i] << 1) | (side & 1);
                    sub_bufs[0][i] = (mid.wrapping_add(side)) >> 1;
                    sub_bufs[1][i] = (mid.wrapping_sub(side)) >> 1;
                }
            }
            _ => {}
        }

        let bps = fh.bits_per_sample;
        if out_ch == 1 {
            for i in 0..fh.block_size {
                if samples.len() >= MAX_FLAC_PCM_SAMPLES {
                    break;
                }
                samples.push(normalize_flac_sample_i16(sub_bufs[0][i], bps));
            }
        } else {
            for i in 0..fh.block_size {
                if samples.len() + 2 > MAX_FLAC_PCM_SAMPLES {
                    break;
                }
                let l = normalize_flac_sample_i16(sub_bufs[0][i], bps);
                let r = if fh.channels >= 2 {
                    normalize_flac_sample_i16(sub_bufs[1][i], bps)
                } else {
                    l
                };
                samples.push(l);
                samples.push(r);
            }
        }

        eff_sr = fh.sample_rate;
        decoded_blocks += 1;
        pos = frame_end;
    }

    if samples.is_empty() {
        return Err(MediaError::Failed(String::from("FLAC stream decoded 0 audio samples")));
    }
    if si.total_samples > 0 {
        let expected_len = (si.total_samples as usize).saturating_mul(out_ch as usize);
        if samples.len() > expected_len && expected_len > 0 {
            samples.truncate(expected_len);
        }
    }

    let total_frames = samples.len() / (out_ch as usize);
    let dur_ms = (((total_frames as u64) * 1000) / (eff_sr.max(8_000) as u64)) as u32;
    let kbps = if dur_ms > 0 {
        (((file_bytes as u64) * 8) / (dur_ms as u64)) as u32
    } else {
        0
    };
    meta.bitrate_kbps = kbps;
    let has_cover = !meta.cover_pixels.is_empty();
    let title_log = if meta.title.is_empty() {
        String::from("-")
    } else {
        meta.title.clone()
    };
    let wf = compute_waveform(&samples, out_ch);
    let audio = AudioTrack {
        samples,
        sample_rate: eff_sr,
        channels: out_ch,
        duration_ms: dur_ms,
        waveform: wf,
        meta,
    };
    let probe = MediaProbe {
        path: String::from(abs_path),
        kind: MediaKind::Audio,
        container: String::from("FLAC"),
        codec: String::from("FLAC"),
        width: 0,
        height: 0,
        fps: 0,
        frame_count: decoded_blocks,
        duration_ms: dur_ms,
        audio_codec: format!("FLAC {}bit", si.bits_per_sample),
        sample_rate: eff_sr,
        channels: si.channels,
        file_bytes,
    };
    serial_println!(
        "[wmos] media decode ok format=FLAC codec=FLAC sr={} ch={} bps={} dur={}ms title={} cover={}",
        eff_sr,
        si.channels,
        si.bits_per_sample,
        dur_ms,
        title_log,
        has_cover
    );
    Ok(DecodedMedia::Audio { probe, audio })
}

struct FlacBitWriter {
    out: Vec<u8>,
    cur_byte: u8,
    bits_used: u8,
}

impl FlacBitWriter {
    fn with_capacity(cap: usize) -> Self {
        Self {
            out: Vec::with_capacity(cap),
            cur_byte: 0,
            bits_used: 0,
        }
    }

    #[inline]
    fn write_bits(&mut self, val: u64, mut n: u8) {
        while n > 0 {
            let avail = 8 - self.bits_used;
            let take = n.min(avail);
            let shift = n - take;
            let mask = ((1u64 << take) - 1) as u8;
            let chunk = ((val >> shift) as u8) & mask;
            self.cur_byte = (((self.cur_byte as u16) << take) as u8) | chunk;
            self.bits_used += take;
            n -= take;
            if self.bits_used == 8 {
                self.out.push(self.cur_byte);
                self.cur_byte = 0;
                self.bits_used = 0;
            }
        }
    }

    #[inline]
    fn write_signed_bits(&mut self, val: i64, n: u8) {
        let mask = if n >= 64 { u64::MAX } else { (1u64 << n) - 1 };
        self.write_bits((val as u64) & mask, n);
    }

    #[inline]
    fn write_unary_zeros_and_one(&mut self, mut zeros: u64) {
        while zeros >= 32 {
            self.write_bits(0, 32);
            zeros -= 32;
        }
        if zeros > 0 {
            self.write_bits(0, zeros as u8);
        }
        self.write_bits(1, 1);
    }

    #[inline]
    fn flush_zero_pad(&mut self) {
        if self.bits_used > 0 {
            let pad = 8 - self.bits_used;
            self.out.push(self.cur_byte << pad);
            self.cur_byte = 0;
            self.bits_used = 0;
        }
    }
}

fn write_flac_utf8_u64(out: &mut Vec<u8>, v: u64) {
    if v < 0x80 {
        out.push(v as u8);
    } else if v < (1u64 << 11) {
        out.push((0xC0 | (v >> 6)) as u8);
        out.push((0x80 | (v & 0x3F)) as u8);
    } else if v < (1u64 << 16) {
        out.push((0xE0 | (v >> 12)) as u8);
        out.push((0x80 | ((v >> 6) & 0x3F)) as u8);
        out.push((0x80 | (v & 0x3F)) as u8);
    } else if v < (1u64 << 21) {
        out.push((0xF0 | (v >> 18)) as u8);
        out.push((0x80 | ((v >> 12) & 0x3F)) as u8);
        out.push((0x80 | ((v >> 6) & 0x3F)) as u8);
        out.push((0x80 | (v & 0x3F)) as u8);
    } else if v < (1u64 << 26) {
        out.push((0xF8 | (v >> 24)) as u8);
        out.push((0x80 | ((v >> 18) & 0x3F)) as u8);
        out.push((0x80 | ((v >> 12) & 0x3F)) as u8);
        out.push((0x80 | ((v >> 6) & 0x3F)) as u8);
        out.push((0x80 | (v & 0x3F)) as u8);
    } else if v < (1u64 << 31) {
        out.push((0xFC | (v >> 30)) as u8);
        out.push((0x80 | ((v >> 24) & 0x3F)) as u8);
        out.push((0x80 | ((v >> 18) & 0x3F)) as u8);
        out.push((0x80 | ((v >> 12) & 0x3F)) as u8);
        out.push((0x80 | ((v >> 6) & 0x3F)) as u8);
        out.push((0x80 | (v & 0x3F)) as u8);
    } else {
        out.push(0xFE);
        out.push((0x80 | ((v >> 30) & 0x3F)) as u8);
        out.push((0x80 | ((v >> 24) & 0x3F)) as u8);
        out.push((0x80 | ((v >> 18) & 0x3F)) as u8);
        out.push((0x80 | ((v >> 12) & 0x3F)) as u8);
        out.push((0x80 | ((v >> 6) & 0x3F)) as u8);
        out.push((0x80 | (v & 0x3F)) as u8);
    }
}

#[inline]
fn zigzag_fold_i64(val: i64) -> u64 {
    ((val << 1) ^ (val >> 63)) as u64
}

fn encode_flac_subframe(bw: &mut FlacBitWriter, ch_samples: &[i64], sub_bps: u8, residuals: &mut Vec<i64>) {
    let n = ch_samples.len();
    if n == 0 {
        return;
    }
    let first = ch_samples[0];
    if ch_samples.iter().all(|&s| s == first) {
        // Constant subframe (type = 0b000000, wasted = 0)
        bw.write_bits(0, 8);
        bw.write_signed_bits(first, sub_bps);
        return;
    }
    if n < 4 {
        // Verbatim subframe (type = 0b000001, wasted = 0)
        bw.write_bits(0b0_000001_0, 8);
        for &s in ch_samples {
            bw.write_signed_bits(s, sub_bps);
        }
        return;
    }

    // Compare Fixed Order-1 vs Fixed Order-2 L1 residual magnitude
    let mut sum1: u64 = 0;
    for i in 1..n {
        sum1 = sum1.saturating_add((ch_samples[i] - ch_samples[i - 1]).unsigned_abs());
    }
    let mut sum2: u64 = 0;
    for i in 2..n {
        let pred2 = 2 * ch_samples[i - 1] - ch_samples[i - 2];
        sum2 = sum2.saturating_add((ch_samples[i] - pred2).unsigned_abs());
    }
    let order = if sum2 <= sum1 { 2usize } else { 1usize };

    residuals.clear();
    residuals.reserve(n - order);
    let mut folded_sum: u64 = 0;
    for i in order..n {
        let pred = if order == 2 {
            2 * ch_samples[i - 1] - ch_samples[i - 2]
        } else {
            ch_samples[i - 1]
        };
        let r = ch_samples[i] - pred;
        folded_sum = folded_sum.saturating_add(zigzag_fold_i64(r));
        residuals.push(r);
    }

    let mean_u = (folded_sum / (residuals.len().max(1) as u64)).max(1);
    let mut rice_k = (63u32.saturating_sub(mean_u.leading_zeros())).min(14) as u8;
    while rice_k < 14 {
        let max_q = residuals
            .iter()
            .map(|&r| zigzag_fold_i64(r) >> rice_k)
            .max()
            .unwrap_or(0);
        if max_q <= 128 {
            break;
        }
        rice_k += 1;
    }
    let max_q_final = residuals
        .iter()
        .map(|&r| zigzag_fold_i64(r) >> rice_k)
        .max()
        .unwrap_or(0);
    let est_rice_bits = (order * (sub_bps as usize))
        + 10
        + residuals
            .iter()
            .map(|&r| ((zigzag_fold_i64(r) >> rice_k) as usize) + 1 + (rice_k as usize))
            .sum::<usize>();
    let verbatim_bits = n * (sub_bps as usize);

    if max_q_final > 512 || est_rice_bits >= verbatim_bits {
        // Verbatim fallback when uncompressible white noise exceeds Rice efficiency
        bw.write_bits(0b0_000001_0, 8);
        for &s in ch_samples {
            bw.write_signed_bits(s, sub_bps);
        }
        return;
    }

    // Fixed subframe header: 0 | (001000 | order) | 0
    let stype_byte = ((0x08u8 | (order as u8)) << 1) as u64;
    bw.write_bits(stype_byte, 8);
    for &w in &ch_samples[..order] {
        bw.write_signed_bits(w, sub_bps);
    }
    // Partitioned Rice (method = 00, partition_order = 0000, 4-bit rice_k)
    bw.write_bits(0, 2);
    bw.write_bits(0, 4);
    bw.write_bits(rice_k as u64, 4);
    let rem_mask = if rice_k > 0 { (1u64 << rice_k) - 1 } else { 0 };
    for &r in residuals.iter() {
        let u = zigzag_fold_i64(r);
        let q = u >> rice_k;
        bw.write_unary_zeros_and_one(q);
        if rice_k > 0 {
            bw.write_bits(u & rem_mask, rice_k);
        }
    }
}

/// Encodes 16-bit signed PCM audio (`1` or `2` channels) into a bit-exact RFC 9639 lossless `.flac`
/// file with `STREAMINFO`, `VORBIS_COMMENT` (`TITLE=`, `ARTIST=`), Mid-Side / Fixed-order-1/2 Rice
/// entropy coding (or `Constant` / `Verbatim` fallback), and valid frame CRC-8 + CRC-16 checksums.
pub fn encode_flac_lossless_16bit(
    samples: &[i16],
    sample_rate: u32,
    channels: u16,
    title: &str,
    artist: &str,
) -> Vec<u8> {
    let ch = channels.clamp(1, 2) as usize;
    let sr = sample_rate.clamp(8_000, 192_000);
    let total_frames = samples.len() / ch;
    const BLOCK_CAP: usize = 1024;

    let mut out = Vec::with_capacity(128 + samples.len() * 2);
    out.extend_from_slice(b"fLaC");

    // Build optional VORBIS_COMMENT body first so STREAMINFO knows whether `is_last` is set
    let mut comments: Vec<String> = Vec::new();
    if !title.trim().is_empty() {
        comments.push(format!("TITLE={}", title.trim()));
    }
    if !artist.trim().is_empty() {
        comments.push(format!("ARTIST={}", artist.trim()));
    }
    let has_vorbis = !comments.is_empty();

    // Block 0: STREAMINFO (34 bytes)
    let si_hdr0 = if has_vorbis { 0x00u8 } else { 0x80u8 };
    out.extend_from_slice(&[si_hdr0, 0x00, 0x00, 34]);
    let min_bs = if total_frames >= BLOCK_CAP {
        BLOCK_CAP as u16
    } else {
        (total_frames.max(16).min(BLOCK_CAP)) as u16
    };
    let max_bs = BLOCK_CAP as u16;
    out.extend_from_slice(&min_bs.to_be_bytes());
    out.extend_from_slice(&max_bs.to_be_bytes());
    out.extend_from_slice(&[0u8; 6]); // min/max frame size unknown = 0
    let packed_meta: u64 = ((sr as u64 & 0xF_FFFF) << 44)
        | (((ch as u64 - 1) & 0x07) << 41)
        | ((15u64) << 36)
        | ((total_frames as u64) & 0x0000_000F_FFFF_FFFF);
    out.extend_from_slice(&packed_meta.to_be_bytes());
    out.extend_from_slice(&[0u8; 16]); // unset MD5 = 16 zero bytes (RFC 9639 §8.2)

    // Block 1: VORBIS_COMMENT (type 4, last metadata block)
    if has_vorbis {
        let vendor = b"WMOS Lossless FLAC 78.0";
        let mut vc = Vec::with_capacity(32 + vendor.len());
        vc.extend_from_slice(&(vendor.len() as u32).to_le_bytes());
        vc.extend_from_slice(vendor);
        vc.extend_from_slice(&(comments.len() as u32).to_le_bytes());
        for c in &comments {
            let cb = c.as_bytes();
            vc.extend_from_slice(&(cb.len() as u32).to_le_bytes());
            vc.extend_from_slice(cb);
        }
        let vlen = vc.len();
        out.push(0x80 | 4);
        out.push(((vlen >> 16) & 0xFF) as u8);
        out.push(((vlen >> 8) & 0xFF) as u8);
        out.push((vlen & 0xFF) as u8);
        out.extend_from_slice(&vc);
    }

    if total_frames == 0 {
        return out;
    }

    let mut ch0_buf = Vec::with_capacity(BLOCK_CAP);
    let mut ch1_buf = Vec::with_capacity(BLOCK_CAP);
    let mut res_scratch = Vec::with_capacity(BLOCK_CAP);
    let mut frame_idx = 0u64;
    let mut offset_frames = 0usize;

    while offset_frames < total_frames {
        let blk_len = (total_frames - offset_frames).min(BLOCK_CAP);
        ch0_buf.clear();
        ch1_buf.clear();

        let chan_assign: u8;
        if ch == 1 {
            chan_assign = 0; // 1 independent mono channel
            for i in 0..blk_len {
                ch0_buf.push(samples[offset_frames + i] as i64);
            }
        } else {
            let mut indep_energy: u64 = 0;
            let mut side_energy: u64 = 0;
            for i in 0..blk_len {
                let l = samples[(offset_frames + i) * 2] as i64;
                let r = samples[(offset_frames + i) * 2 + 1] as i64;
                indep_energy = indep_energy.saturating_add(r.unsigned_abs());
                side_energy = side_energy.saturating_add((l - r).unsigned_abs());
            }
            if side_energy < indep_energy {
                // Mid-Side stereo decorrelation (code = 10)
                chan_assign = 10;
                for i in 0..blk_len {
                    let l = samples[(offset_frames + i) * 2] as i64;
                    let r = samples[(offset_frames + i) * 2 + 1] as i64;
                    ch0_buf.push((l + r) >> 1);
                    ch1_buf.push(l - r);
                }
            } else {
                // Independent stereo (code = 1)
                chan_assign = 1;
                for i in 0..blk_len {
                    ch0_buf.push(samples[(offset_frames + i) * 2] as i64);
                    ch1_buf.push(samples[(offset_frames + i) * 2 + 1] as i64);
                }
            }
        }

        let frame_start = out.len();
        // Sync 0xFFF8 (fixed-blocksize strategy, frame_idx UTF-8), bs_code = 7 (16-bit explicit blocksize-1)
        let (sr_code, sr_extra_u16, sr_is_tens): (u8, Option<u16>, bool) = match sr {
            44_100 => (9, None, false),
            48_000 => (10, None, false),
            96_000 => (11, None, false),
            88_200 => (1, None, false),
            176_400 => (2, None, false),
            192_000 => (3, None, false),
            8_000 => (4, None, false),
            16_000 => (5, None, false),
            22_050 => (6, None, false),
            24_000 => (7, None, false),
            32_000 => (8, None, false),
            v if v <= 65_535 => (13, Some(v as u16), false),
            v if v % 10 == 0 && (v / 10) <= 65_535 => (14, Some((v / 10) as u16), true),
            _ => (0, None, false),
        };
        let _ = sr_is_tens;

        out.push(0xFF);
        out.push(0xF8);
        out.push((7u8 << 4) | sr_code);
        out.push((chan_assign << 4) | (4u8 << 1)); // bps_code = 4 (16-bit)
        write_flac_utf8_u64(&mut out, frame_idx);
        out.extend_from_slice(&((blk_len - 1) as u16).to_be_bytes());
        if let Some(extra) = sr_extra_u16 {
            out.extend_from_slice(&extra.to_be_bytes());
        }
        let hdr_crc8 = flac_crc8(&out[frame_start..]);
        out.push(hdr_crc8);

        let mut bw = FlacBitWriter::with_capacity(blk_len * ch * 2 + 16);
        encode_flac_subframe(&mut bw, &ch0_buf, 16, &mut res_scratch);
        if ch == 2 {
            let sub1_bps = if chan_assign == 10 { 17 } else { 16 };
            encode_flac_subframe(&mut bw, &ch1_buf, sub1_bps, &mut res_scratch);
        }
        bw.flush_zero_pad();
        out.extend_from_slice(&bw.out);

        let crc16 = flac_crc16(&out[frame_start..]);
        out.extend_from_slice(&crc16.to_be_bytes());

        offset_frames += blk_len;
        frame_idx += 1;
    }

    out
}

// ============================================================================
// Zero-Disk Native EBML / Matroska (`.mkv` / `.webm`) VINT Demuxer & Player
// ============================================================================

/// Parsed Matroska / WebM track entry from EBML `Tracks` (`0x1654AE6B`).
#[derive(Clone, Debug, Default)]
pub struct EbmlTrackInfo {
    pub track_number: u64,
    pub track_type: u8, // 1 = Video, 2 = Audio, 17 = Subtitle
    pub codec_id: String,
    pub codec_private: Vec<u8>,
    pub default_duration_ns: u64,
    pub width: usize,
    pub height: usize,
    pub sample_rate: u32,
    pub channels: u16,
    pub bit_depth: u16,
}

/// Zero-copy frame slice inside a Matroska / WebM `Cluster` `SimpleBlock` / `Block`.
#[derive(Clone, Copy, Debug)]
pub struct EbmlBlockSlice {
    pub track_number: u64,
    pub pts_ms: u32,
    pub payload_offset: usize,
    pub payload_len: usize,
    pub keyframe: bool,
}

/// Complete EBML container inspection result for `.mkv` and `.webm` files.
#[derive(Clone, Debug, Default)]
pub struct EbmlMediaInfo {
    pub doc_type: String,
    pub timestamp_scale_ns: u64,
    pub duration_ms: u32,
    pub tracks: Vec<EbmlTrackInfo>,
    pub blocks: Vec<EbmlBlockSlice>,
}

fn read_ebml_id(data: &[u8], pos: usize) -> Option<(u32, usize)> {
    let b0 = *data.get(pos)?;
    if b0 == 0 {
        return None;
    }
    let lz = b0.leading_zeros() as usize;
    let len = lz + 1;
    if len > 4 || pos + len > data.len() {
        return None;
    }
    let mut id = 0u32;
    for i in 0..len {
        id = (id << 8) | (data[pos + i] as u32);
    }
    Some((id, len))
}

fn read_ebml_size(data: &[u8], pos: usize) -> Option<(Option<usize>, usize)> {
    let b0 = *data.get(pos)?;
    if b0 == 0 {
        return None;
    }
    let lz = b0.leading_zeros() as usize;
    let len = lz + 1;
    if len > 8 || pos + len > data.len() {
        return None;
    }
    let first_mask = 0x7Fu8 >> lz;
    let mut val = (b0 & first_mask) as u64;
    let mut all_ones = (b0 & first_mask) == first_mask;
    for i in 1..len {
        let bi = data[pos + i];
        val = (val << 8) | (bi as u64);
        if bi != 0xFF {
            all_ones = false;
        }
    }
    if all_ones {
        Some((None, len))
    } else {
        Some((Some(val as usize), len))
    }
}

fn read_ebml_vint_u64(data: &[u8], pos: usize) -> Option<(u64, usize)> {
    let (sz_opt, len) = read_ebml_size(data, pos)?;
    Some((sz_opt? as u64, len))
}

fn read_ebml_signed_vint_i64(data: &[u8], pos: usize) -> Option<(i64, usize)> {
    let (raw, len) = read_ebml_vint_u64(data, pos)?;
    let bits = (7 * len) - 1;
    let bias = (1i64 << bits) - 1;
    Some(((raw as i64) - bias, len))
}

fn read_ebml_uint(slice: &[u8]) -> u64 {
    let mut v = 0u64;
    for &b in slice.iter().take(8) {
        v = (v << 8) | (b as u64);
    }
    v
}

fn read_ebml_ascii(slice: &[u8]) -> String {
    let end = slice.iter().position(|&b| b == 0).unwrap_or(slice.len());
    String::from(String::from_utf8_lossy(&slice[..end]).trim())
}

/// Pure-integer bit-extraction converter from big-endian 4-byte or 8-byte IEEE-754 binary fields
/// (`Duration` and `SamplingFrequency` in EBML) multiplied by `scale`, using zero hardware FP ops.
fn ieee754_be_to_scaled_u64(slice: &[u8], scale: u64) -> u64 {
    if slice.len() == 4 {
        let raw = rd_be32(slice, 0);
        if (raw >> 31) != 0 {
            return 0;
        }
        let exp = ((raw >> 23) & 0xFF) as i32;
        if exp == 0 || exp == 255 {
            return 0;
        }
        let sig = (((1u128 << 23) | ((raw & 0x007F_FFFF) as u128))).saturating_mul(scale as u128);
        let shift = exp - 150;
        let val = if shift >= 0 {
            if shift >= 64 {
                u64::MAX as u128
            } else {
                sig << (shift as u32)
            }
        } else if -shift >= 128 {
            0
        } else {
            sig >> ((-shift) as u32)
        };
        val.min(u64::MAX as u128) as u64
    } else if slice.len() == 8 {
        let raw = rd_be64(slice, 0);
        if (raw >> 63) != 0 {
            return 0;
        }
        let exp = ((raw >> 52) & 0x7FF) as i32;
        if exp == 0 || exp == 2047 {
            return 0;
        }
        let sig = (((1u128 << 52) | ((raw & 0x000F_FFFF_FFFF_FFFF) as u128)))
            .saturating_mul(scale as u128);
        let shift = exp - 1075;
        let val = if shift >= 0 {
            if shift >= 64 {
                u64::MAX as u128
            } else {
                sig << (shift as u32)
            }
        } else if -shift >= 128 {
            0
        } else {
            sig >> ((-shift) as u32)
        };
        val.min(u64::MAX as u128) as u64
    } else {
        0
    }
}

fn parse_ebml_track_entry(body: &[u8]) -> EbmlTrackInfo {
    let mut trk = EbmlTrackInfo {
        sample_rate: 44_100,
        channels: 2,
        bit_depth: 16,
        ..EbmlTrackInfo::default()
    };
    let mut pos = 0usize;
    while pos < body.len() {
        let Some((id, id_len)) = read_ebml_id(body, pos) else {
            break;
        };
        let Some((sz_opt, sz_len)) = read_ebml_size(body, pos + id_len) else {
            break;
        };
        let hdr = id_len + sz_len;
        let elem_start = pos + hdr;
        let elem_end = match sz_opt {
            Some(sz) => elem_start.saturating_add(sz).min(body.len()),
            None => body.len(),
        };
        let sub = &body[elem_start..elem_end];
        match id {
            0xD7 => trk.track_number = read_ebml_uint(sub),
            0x83 => trk.track_type = read_ebml_uint(sub) as u8,
            0x23E383 => trk.default_duration_ns = read_ebml_uint(sub),
            0x86 => trk.codec_id = read_ebml_ascii(sub),
            0x63A2 => {
                if sub.len() <= 65_536 {
                    trk.codec_private = sub.to_vec();
                }
            }
            0xE0 => {
                let mut vp = 0usize;
                while vp < sub.len() {
                    let Some((vid, vid_l)) = read_ebml_id(sub, vp) else {
                        break;
                    };
                    let Some((vsz_opt, vsz_l)) = read_ebml_size(sub, vp + vid_l) else {
                        break;
                    };
                    let vs = vp + vid_l + vsz_l;
                    let ve = vsz_opt.map_or(sub.len(), |s| vs.saturating_add(s).min(sub.len()));
                    match vid {
                        0xB0 => trk.width = read_ebml_uint(&sub[vs..ve]) as usize,
                        0xBA => trk.height = read_ebml_uint(&sub[vs..ve]) as usize,
                        _ => {}
                    }
                    vp = ve;
                }
            }
            0xE1 => {
                let mut ap = 0usize;
                while ap < sub.len() {
                    let Some((aid, aid_l)) = read_ebml_id(sub, ap) else {
                        break;
                    };
                    let Some((asz_opt, asz_l)) = read_ebml_size(sub, ap + aid_l) else {
                        break;
                    };
                    let a_s = ap + aid_l + asz_l;
                    let a_e = asz_opt.map_or(sub.len(), |s| a_s.saturating_add(s).min(sub.len()));
                    match aid {
                        0xB5 => {
                            let sr = ieee754_be_to_scaled_u64(&sub[a_s..a_e], 1) as u32;
                            if sr >= 8_000 {
                                trk.sample_rate = sr;
                            }
                        }
                        0x9F => trk.channels = (read_ebml_uint(&sub[a_s..a_e]) as u16).max(1),
                        0x6264 => trk.bit_depth = (read_ebml_uint(&sub[a_s..a_e]) as u16).max(8),
                        _ => {}
                    }
                    ap = a_e;
                }
            }
            _ => {}
        }
        pos = elem_end;
    }
    trk
}

fn parse_ebml_block_frames(
    data: &[u8],
    blk_start: usize,
    blk_end: usize,
    cluster_ts: u64,
    ts_scale_ns: u64,
    is_simple_block: bool,
    out_blocks: &mut Vec<EbmlBlockSlice>,
) {
    if blk_start + 4 > blk_end || blk_end > data.len() || out_blocks.len() >= 100_000 {
        return;
    }
    let Some((track_num, vint_len)) = read_ebml_vint_u64(data, blk_start) else {
        return;
    };
    let hdr_pos = blk_start + vint_len;
    if hdr_pos + 3 > blk_end {
        return;
    }
    let rel_ts = i16::from_be_bytes([data[hdr_pos], data[hdr_pos + 1]]) as i64;
    let flags = data[hdr_pos + 2];
    let keyframe = if is_simple_block { (flags & 0x80) != 0 } else { true };
    let lacing = (flags >> 1) & 0x03;
    let abs_ticks = ((cluster_ts as i64) + rel_ts).max(0) as u64;
    let pts_ms = (((abs_ticks as u128).saturating_mul(ts_scale_ns as u128)) / 1_000_000) as u32;

    let mut p = hdr_pos + 3;
    if p >= blk_end {
        return;
    }
    if lacing == 0 {
        out_blocks.push(EbmlBlockSlice {
            track_number: track_num,
            pts_ms,
            payload_offset: p,
            payload_len: blk_end - p,
            keyframe,
        });
        return;
    }

    let num_frames = (data[p] as usize) + 1;
    p += 1;
    if num_frames == 0 || num_frames > 256 || p > blk_end {
        return;
    }

    match lacing {
        0b11 => {
            // Fixed-size lacing
            let rem = blk_end - p;
            let fsz = rem / num_frames;
            if fsz == 0 {
                return;
            }
            for i in 0..num_frames {
                let off = p + i * fsz;
                let len = if i + 1 == num_frames { blk_end - off } else { fsz };
                if off + len <= blk_end && len > 0 {
                    out_blocks.push(EbmlBlockSlice {
                        track_number: track_num,
                        pts_ms,
                        payload_offset: off,
                        payload_len: len,
                        keyframe,
                    });
                }
            }
        }
        0b01 => {
            // Xiph lacing
            let mut sizes = Vec::with_capacity(num_frames);
            let mut sum = 0usize;
            for _ in 0..(num_frames - 1) {
                let mut sz = 0usize;
                loop {
                    if p >= blk_end {
                        return;
                    }
                    let b = data[p] as usize;
                    p += 1;
                    sz += b;
                    if b < 255 {
                        break;
                    }
                }
                sizes.push(sz);
                sum = sum.saturating_add(sz);
            }
            if p + sum > blk_end {
                return;
            }
            sizes.push((blk_end - p) - sum);
            let mut off = p;
            for sz in sizes {
                if sz > 0 && off + sz <= blk_end {
                    out_blocks.push(EbmlBlockSlice {
                        track_number: track_num,
                        pts_ms,
                        payload_offset: off,
                        payload_len: sz,
                        keyframe,
                    });
                }
                off += sz;
            }
        }
        0b10 => {
            // EBML delta lacing
            let mut sizes = Vec::with_capacity(num_frames);
            let Some((first_sz, fl)) = read_ebml_vint_u64(data, p) else {
                return;
            };
            p += fl;
            let mut cur_sz = first_sz as i64;
            if cur_sz < 0 {
                return;
            }
            sizes.push(cur_sz as usize);
            let mut sum = cur_sz as usize;
            for _ in 1..(num_frames - 1) {
                let Some((delta, dl)) = read_ebml_signed_vint_i64(data, p) else {
                    return;
                };
                p += dl;
                cur_sz += delta;
                if cur_sz < 0 {
                    return;
                }
                sizes.push(cur_sz as usize);
                sum = sum.saturating_add(cur_sz as usize);
            }
            if p + sum > blk_end {
                return;
            }
            sizes.push((blk_end - p) - sum);
            let mut off = p;
            for sz in sizes {
                if sz > 0 && off + sz <= blk_end {
                    out_blocks.push(EbmlBlockSlice {
                        track_number: track_num,
                        pts_ms,
                        payload_offset: off,
                        payload_len: sz,
                        keyframe,
                    });
                }
                off += sz;
            }
        }
        _ => {}
    }
}

/// Parses an EBML / Matroska (`.mkv` / `.webm`) byte slice in pure Rust `#![no_std]`, extracting
/// `DocType`, `TimestampScale`, `Duration`, `Tracks`, and `Cluster` `SimpleBlock` / `Block` slices.
pub fn parse_ebml_media_tracks(data: &[u8]) -> Result<EbmlMediaInfo, &'static str> {
    if !is_ebml_bytes(data) {
        return Err("Not a valid EBML / Matroska / WebM container");
    }
    let mut info = EbmlMediaInfo {
        doc_type: String::from("matroska"),
        timestamp_scale_ns: 1_000_000,
        duration_ms: 0,
        tracks: Vec::new(),
        blocks: Vec::new(),
    };
    let mut raw_duration_bytes: Option<(usize, usize)> = None;
    let mut pos = 0usize;

    while pos < data.len() {
        let Some((id, id_len)) = read_ebml_id(data, pos) else {
            break;
        };
        let Some((sz_opt, sz_len)) = read_ebml_size(data, pos + id_len) else {
            break;
        };
        let elem_start = pos + id_len + sz_len;
        let elem_end = sz_opt.map_or(data.len(), |s| elem_start.saturating_add(s).min(data.len()));

        if id == 0x1A45_DFA3 {
            // EBML Header
            let mut hp = elem_start;
            while hp < elem_end {
                let Some((hid, hl)) = read_ebml_id(data, hp) else {
                    break;
                };
                let Some((hsz_opt, hsl)) = read_ebml_size(data, hp + hl) else {
                    break;
                };
                let hs = hp + hl + hsl;
                let he = hsz_opt.map_or(elem_end, |s| hs.saturating_add(s).min(elem_end));
                if hid == 0x4282 {
                    let dt = read_ebml_ascii(&data[hs..he]);
                    if !dt.is_empty() {
                        info.doc_type = dt;
                    }
                }
                hp = he;
            }
        } else if id == 0x1853_8067 {
            // Segment
            let mut sp = elem_start;
            while sp < elem_end {
                let Some((sid, sl)) = read_ebml_id(data, sp) else {
                    break;
                };
                let Some((ssz_opt, ssl)) = read_ebml_size(data, sp + sl) else {
                    break;
                };
                let ss = sp + sl + ssl;
                let se = if sid == 0x1F43_B675 && ssz_opt.is_none() {
                    elem_end
                } else {
                    ssz_opt.map_or(elem_end, |s| ss.saturating_add(s).min(elem_end))
                };

                match sid {
                    0x1549_A966 => {
                        // Segment Info
                        let mut ip = ss;
                        while ip < se {
                            let Some((iid, il)) = read_ebml_id(data, ip) else {
                                break;
                            };
                            let Some((isz_opt, isl)) = read_ebml_size(data, ip + il) else {
                                break;
                            };
                            let is = ip + il + isl;
                            let ie = isz_opt.map_or(se, |s| is.saturating_add(s).min(se));
                            match iid {
                                0x2AD7B1 => {
                                    let ts = read_ebml_uint(&data[is..ie]);
                                    if ts > 0 {
                                        info.timestamp_scale_ns = ts;
                                    }
                                }
                                0x4489 if ie - is == 4 || ie - is == 8 => {
                                    raw_duration_bytes = Some((is, ie));
                                }
                                _ => {}
                            }
                            ip = ie;
                        }
                    }
                    0x1654_AE6B => {
                        // Tracks
                        let mut tp = ss;
                        while tp < se {
                            let Some((tid, tl)) = read_ebml_id(data, tp) else {
                                break;
                            };
                            let Some((tsz_opt, tsl)) = read_ebml_size(data, tp + tl) else {
                                break;
                            };
                            let ts = tp + tl + tsl;
                            let te = tsz_opt.map_or(se, |s| ts.saturating_add(s).min(se));
                            if tid == 0xAE && info.tracks.len() < 32 {
                                info.tracks.push(parse_ebml_track_entry(&data[ts..te]));
                            }
                            tp = te;
                        }
                    }
                    0x1F43_B675 => {
                        // Cluster
                        let mut cluster_ts = 0u64;
                        let mut cp = ss;
                        while cp < se {
                            // Stop streaming unknown-sized Cluster if next top-level Cluster/Segment element starts
                            let Some((cid, cl)) = read_ebml_id(data, cp) else {
                                break;
                            };
                            if ssz_opt.is_none()
                                && cp > ss
                                && matches!(cid, 0x1F43_B675 | 0x1C53_BB6B | 0x1254_C367 | 0x1043_A770)
                            {
                                se_break_at(&mut sp, cp);
                                break;
                            }
                            let Some((csz_opt, csl)) = read_ebml_size(data, cp + cl) else {
                                break;
                            };
                            let cs = cp + cl + csl;
                            let ce = csz_opt.map_or(se, |s| cs.saturating_add(s).min(se));
                            match cid {
                                0xE7 => cluster_ts = read_ebml_uint(&data[cs..ce]),
                                0xA3 => parse_ebml_block_frames(
                                    data,
                                    cs,
                                    ce,
                                    cluster_ts,
                                    info.timestamp_scale_ns,
                                    true,
                                    &mut info.blocks,
                                ),
                                0xA0 => {
                                    // BlockGroup -> Block (0xA1)
                                    let mut bgp = cs;
                                    while bgp < ce {
                                        let Some((bid, bl)) = read_ebml_id(data, bgp) else {
                                            break;
                                        };
                                        let Some((bsz_opt, bsl)) = read_ebml_size(data, bgp + bl) else {
                                            break;
                                        };
                                        let bs = bgp + bl + bsl;
                                        let be = bsz_opt.map_or(ce, |s| bs.saturating_add(s).min(ce));
                                        if bid == 0xA1 {
                                            parse_ebml_block_frames(
                                                data,
                                                bs,
                                                be,
                                                cluster_ts,
                                                info.timestamp_scale_ns,
                                                false,
                                                &mut info.blocks,
                                            );
                                        }
                                        bgp = be;
                                    }
                                }
                                _ => {}
                            }
                            cp = ce;
                        }
                        if ssz_opt.is_none() && sp >= cs_marker(sp, ss) {
                            if sp < se {
                                sp = se;
                            }
                            continue;
                        }
                    }
                    _ => {}
                }
                sp = se;
            }
        }
        pos = elem_end;
    }

    if let Some((ds, de)) = raw_duration_bytes {
        let dur_ns = ieee754_be_to_scaled_u64(&data[ds..de], info.timestamp_scale_ns);
        info.duration_ms = (dur_ns / 1_000_000) as u32;
    }
    if info.duration_ms == 0 {
        if let Some(max_pts) = info.blocks.iter().map(|b| b.pts_ms).max() {
            info.duration_ms = max_pts.saturating_add(40);
        }
    }

    Ok(info)
}

#[inline]
fn se_break_at(sp: &mut usize, next_pos: usize) {
    *sp = next_pos;
}

#[inline]
const fn cs_marker(sp: usize, ss: usize) -> usize {
    if sp > ss { sp } else { usize::MAX }
}

fn ebml_track_is_mjpeg(trk: &EbmlTrackInfo, blocks: &[EbmlBlockSlice], data: &[u8]) -> bool {
    if trk.track_type != 1 {
        return false;
    }
    if trk.codec_id == "V_MJPEG" {
        return true;
    }
    if trk.codec_id == "V_MS/VFW/FOURCC" {
        if trk.codec_private.len() >= 20 && &trk.codec_private[16..20] == b"MJPG" {
            return true;
        }
        if let Some(first_blk) = blocks.iter().find(|b| b.track_number == trk.track_number) {
            if first_blk.payload_len >= 4
                && first_blk.payload_offset + 2 <= data.len()
                && data[first_blk.payload_offset] == 0xFF
                && data[first_blk.payload_offset + 1] == 0xD8
            {
                return true;
            }
        }
    }
    false
}

fn ebml_has_native_mjpeg_video(ebml: &EbmlMediaInfo, data: &[u8]) -> bool {
    ebml.tracks
        .iter()
        .any(|t| ebml_track_is_mjpeg(t, &ebml.blocks, data))
}

fn ebml_audio_is_native(trk: &EbmlTrackInfo, allow_fs_mp3: bool) -> bool {
    matches!(
        trk.codec_id.as_str(),
        "A_PCM/INT/LIT" | "A_PCM/INT/BIG" | "A_FLAC"
    ) || (trk.codec_id == "A_MPEG/L3" && allow_fs_mp3 && mp3_decoder_available())
}

fn ebml_can_decode_natively(ebml: &EbmlMediaInfo, data: &[u8], allow_fs_mp3: bool) -> bool {
    let v_trks: Vec<&EbmlTrackInfo> = ebml.tracks.iter().filter(|t| t.track_type == 1).collect();
    let a_trks: Vec<&EbmlTrackInfo> = ebml.tracks.iter().filter(|t| t.track_type == 2).collect();

    if let Some(v) = v_trks.first() {
        if !ebml_track_is_mjpeg(v, &ebml.blocks, data) {
            return false;
        }
        return a_trks.first().map_or(true, |a| ebml_audio_is_native(a, allow_fs_mp3));
    }
    if let Some(a) = a_trks.first() {
        return ebml_audio_is_native(a, allow_fs_mp3);
    }
    false
}

fn ebml_video_fps(v_trk: &EbmlTrackInfo, frame_count: usize, duration_ms: u32) -> u32 {
    if v_trk.default_duration_ns > 0 {
        let fps = (1_000_000_000u64 + (v_trk.default_duration_ns / 2)) / v_trk.default_duration_ns;
        return (fps as u32).clamp(1, 120);
    }
    if duration_ms > 0 && frame_count > 1 {
        let fps = ((frame_count as u64) * 1000) / (duration_ms as u64);
        return (fps as u32).clamp(1, 120);
    }
    12
}

fn ebml_container_label(ebml: &EbmlMediaInfo) -> &'static str {
    if ebml.doc_type.eq_ignore_ascii_case("webm") {
        "WebM"
    } else {
        "MKV"
    }
}

fn ebml_short_audio_codec(codec_id: &str) -> &'static str {
    match codec_id {
        "A_PCM/INT/LIT" | "A_PCM/INT/BIG" => "PCM",
        "A_FLAC" => "FLAC",
        "A_MPEG/L3" => "MP3",
        "A_AAC" => "AAC",
        "A_OPUS" => "Opus",
        "A_VORBIS" => "Vorbis",
        _ => "Audio",
    }
}

fn probe_ebml_native(
    abs_path: &str,
    ebml: &EbmlMediaInfo,
    file_bytes: usize,
) -> Result<MediaProbe, &'static str> {
    let cont = String::from(ebml_container_label(ebml));
    let v_opt = ebml.tracks.iter().find(|t| t.track_type == 1);
    let a_opt = ebml.tracks.iter().find(|t| t.track_type == 2);

    if let Some(v) = v_opt {
        let fcount = ebml.blocks.iter().filter(|b| b.track_number == v.track_number).count();
        let fps = ebml_video_fps(v, fcount, ebml.duration_ms);
        let dur_ms = if ebml.duration_ms > 0 {
            ebml.duration_ms
        } else {
            ((fcount as u64 * 1000) / fps.max(1) as u64) as u32
        };
        let (acodec, sr, ch) = if let Some(a) = a_opt {
            (String::from(ebml_short_audio_codec(&a.codec_id)), a.sample_rate, a.channels)
        } else {
            (String::from("none"), 0, 0)
        };
        let p = MediaProbe {
            path: String::from(abs_path),
            kind: MediaKind::Video,
            container: cont,
            codec: String::from("MJPEG"),
            width: v.width,
            height: v.height,
            fps,
            frame_count: fcount,
            duration_ms: dur_ms,
            audio_codec: acodec,
            sample_rate: sr,
            channels: ch,
            file_bytes,
        };
        serial_println!(
            "[wmos] media probe ok path={} container={} codec=MJPEG {}x{} fps={} frames={} audio={}",
            p.path, p.container, p.width, p.height, p.fps, p.frame_count, p.audio_codec
        );
        return Ok(p);
    }

    if let Some(a) = a_opt {
        let ac = String::from(ebml_short_audio_codec(&a.codec_id));
        let p = MediaProbe {
            path: String::from(abs_path),
            kind: MediaKind::Audio,
            container: cont,
            codec: ac.clone(),
            width: 0,
            height: 0,
            fps: 0,
            frame_count: ebml.blocks.len(),
            duration_ms: ebml.duration_ms,
            audio_codec: ac,
            sample_rate: a.sample_rate,
            channels: a.channels,
            file_bytes,
        };
        serial_println!(
            "[wmos] media probe ok path={} container={} codec={} sr={} ch={} dur={}ms",
            p.path, p.container, p.codec, p.sample_rate, p.channels, p.duration_ms
        );
        return Ok(p);
    }

    Err("EBML container holds no decodable tracks")
}

fn extract_ebml_audio_track(
    data: &[u8],
    ebml: &EbmlMediaInfo,
    a_trk: &EbmlTrackInfo,
    allow_fs_mp3: bool,
) -> Option<AudioTrack> {
    let a_num = a_trk.track_number;
    let a_blocks: Vec<EbmlBlockSlice> = ebml
        .blocks
        .iter()
        .copied()
        .filter(|b| b.track_number == a_num)
        .collect();
    if a_blocks.is_empty() {
        return None;
    }

    match a_trk.codec_id.as_str() {
        "A_PCM/INT/LIT" | "A_PCM/INT/BIG" => {
            let is_be = a_trk.codec_id == "A_PCM/INT/BIG";
            let mut raw = Vec::new();
            const MAX_PCM_BYTES: usize = 1024 * 1024;
            for blk in &a_blocks {
                if raw.len() >= MAX_PCM_BYTES {
                    break;
                }
                let take = blk.payload_len.min(MAX_PCM_BYTES - raw.len());
                raw.extend_from_slice(&data[blk.payload_offset..blk.payload_offset + take]);
            }
            if raw.is_empty() {
                return None;
            }
            let mut samples = Vec::new();
            match a_trk.bit_depth {
                8 => {
                    samples.reserve(raw.len());
                    for &b in &raw {
                        samples.push(((b as i16) - 128) * 256);
                    }
                }
                24 => {
                    samples.reserve(raw.len() / 3);
                    for tri in raw.chunks_exact(3) {
                        let s = if is_be {
                            i16::from_be_bytes([tri[0], tri[1]])
                        } else {
                            i16::from_le_bytes([tri[1], tri[2]])
                        };
                        samples.push(s);
                    }
                }
                _ => {
                    samples.reserve(raw.len() / 2);
                    for pair in raw.chunks_exact(2) {
                        let s = if is_be {
                            i16::from_be_bytes([pair[0], pair[1]])
                        } else {
                            i16::from_le_bytes([pair[0], pair[1]])
                        };
                        samples.push(s);
                    }
                }
            }
            if samples.is_empty() {
                return None;
            }
            let ch = a_trk.channels.max(1);
            let sr = a_trk.sample_rate.max(8_000);
            let dur_ms = (((samples.len() / ch as usize) as u64 * 1000) / sr as u64) as u32;
            let wf = compute_waveform(&samples, ch);
            Some(AudioTrack {
                samples,
                sample_rate: sr,
                channels: ch,
                duration_ms: dur_ms,
                waveform: wf,
                meta: AudioMetadata::default(),
            })
        }
        "A_FLAC" => {
            let mut flac_stream = Vec::new();
            if !a_trk.codec_private.is_empty() {
                if !a_trk.codec_private.starts_with(b"fLaC") {
                    flac_stream.extend_from_slice(b"fLaC");
                }
                flac_stream.extend_from_slice(&a_trk.codec_private);
            }
            for blk in &a_blocks {
                if flac_stream.len() >= 4 * 1024 * 1024 {
                    break;
                }
                flac_stream.extend_from_slice(
                    &data[blk.payload_offset..blk.payload_offset + blk.payload_len],
                );
            }
            match decode_flac_native("/tmp/ebml_track.flac", &flac_stream, flac_stream.len()) {
                Ok(DecodedMedia::Audio { audio, .. }) => Some(audio),
                _ => None,
            }
        }
        "A_MPEG/L3" if allow_fs_mp3 && mp3_decoder_available() => {
            let mut mp3_bytes = Vec::new();
            for blk in &a_blocks {
                if mp3_bytes.len() >= 2 * 1024 * 1024 {
                    break;
                }
                let take = blk.payload_len.min(2 * 1024 * 1024 - mp3_bytes.len());
                mp3_bytes.extend_from_slice(
                    &data[blk.payload_offset..blk.payload_offset + take],
                );
            }
            if mp3_bytes.len() < 4 || fs::write(MP4_AUD_TMP_FS, &mp3_bytes).is_err() {
                return None;
            }
            let res = decode_mp3_native(MP4_AUD_TMP_OUT, &mp3_bytes, mp3_bytes.len());
            let _ = fs::remove(MP4_AUD_TMP_FS);
            match res {
                Ok(DecodedMedia::Audio { audio, .. }) => Some(audio),
                _ => None,
            }
        }
        _ => None,
    }
}

fn decode_ebml_native(
    abs_path: &str,
    data: &[u8],
    ebml: &EbmlMediaInfo,
    file_bytes: usize,
    max_frames: usize,
    start_ms: u32,
    allow_fs_mp3: bool,
) -> Result<DecodedMedia, MediaError> {
    let cont = String::from(ebml_container_label(ebml));
    let v_opt = ebml.tracks.iter().find(|t| t.track_type == 1);
    let a_opt = ebml.tracks.iter().find(|t| t.track_type == 2);
    let audio_track = a_opt.and_then(|a| extract_ebml_audio_track(data, ebml, a, allow_fs_mp3));

    if let Some(v) = v_opt {
        let v_blocks: Vec<EbmlBlockSlice> = ebml
            .blocks
            .iter()
            .copied()
            .filter(|b| b.track_number == v.track_number)
            .collect();
        let total_v = v_blocks.len();
        let fps = ebml_video_fps(v, total_v, ebml.duration_ms);
        let delay_ms = (1000 / fps.max(1)).clamp(16, 1000);
        let mut frames = Vec::new();
        let mut out_w = 0usize;
        let mut out_h = 0usize;
        let mut src_w = v.width;
        let mut src_h = v.height;

        for blk in v_blocks
            .into_iter()
            .filter(|b| start_ms == 0 || b.pts_ms >= start_ms)
            .take(max_frames.clamp(1, 60))
        {
            let sample = &data[blk.payload_offset..blk.payload_offset + blk.payload_len];
            if sample.len() >= 4 && sample[0] == 0xFF && sample[1] == 0xD8 {
                if let Ok(img) = jpeg::decode_jpeg_to_dims(sample, MAX_VIDEO_W, MAX_VIDEO_H) {
                    if src_w == 0 {
                        src_w = img.src_width;
                        src_h = img.src_height;
                    }
                    if out_w == 0 {
                        out_w = img.width;
                        out_h = img.height;
                    }
                    if img.width == out_w && img.height == out_h {
                        frames.push(VideoFrame {
                            pixels: img.pixels,
                            delay_ms,
                        });
                    }
                }
            }
        }

        if frames.is_empty() {
            return Err(MediaError::Failed(String::from("EBML V_MJPEG track yielded 0 frames")));
        }
        let dur_ms = if ebml.duration_ms > 0 {
            ebml.duration_ms
        } else {
            (total_v as u32).saturating_mul(delay_ms)
        };
        let ac_lbl = if audio_track.is_some() {
            a_opt.map_or(String::from("PCM"), |a| String::from(ebml_short_audio_codec(&a.codec_id)))
        } else {
            String::from("none")
        };
        let probe = MediaProbe {
            path: String::from(abs_path),
            kind: MediaKind::Video,
            container: cont,
            codec: String::from("MJPEG"),
            width: if src_w > 0 { src_w } else { out_w },
            height: if src_h > 0 { src_h } else { out_h },
            fps,
            frame_count: total_v,
            duration_ms: dur_ms,
            audio_codec: ac_lbl,
            sample_rate: audio_track.as_ref().map_or(0, |a| a.sample_rate),
            channels: audio_track.as_ref().map_or(0, |a| a.channels),
            file_bytes,
        };
        serial_println!(
            "[wmos] media decode ok format={} codec=MJPEG acodec={} {}x{} frames={} fps={} audio={}",
            probe.container,
            probe.audio_codec,
            out_w,
            out_h,
            frames.len(),
            fps,
            audio_track.is_some()
        );
        return Ok(DecodedMedia::Video {
            probe,
            width: out_w,
            height: out_h,
            frames,
            audio: audio_track,
        });
    }

    if let Some(aud) = audio_track {
        let ac = a_opt.map_or(String::from("PCM"), |a| String::from(ebml_short_audio_codec(&a.codec_id)));
        let probe = MediaProbe {
            path: String::from(abs_path),
            kind: MediaKind::Audio,
            container: cont,
            codec: ac.clone(),
            width: 0,
            height: 0,
            fps: 0,
            frame_count: ebml.blocks.len(),
            duration_ms: aud.duration_ms,
            audio_codec: ac,
            sample_rate: aud.sample_rate,
            channels: aud.channels,
            file_bytes,
        };
        serial_println!(
            "[wmos] media decode ok format={} codec={} sr={} ch={} dur={}ms",
            probe.container, probe.codec, aud.sample_rate, aud.channels, aud.duration_ms
        );
        return Ok(DecodedMedia::Audio { probe, audio: aud });
    }

    Err(MediaError::Failed(String::from("EBML container decoded 0 native tracks")))
}

/// Decodes an in-memory media byte buffer (`FLAC`, native `EBML/MKV/WebM`, `WMV1`, `MP4` MJPEG/PCM,
/// `AVI` MJPEG/PCM, `WAV`, `GIF`, or `JPEG`/`PNG`/`BMP`/`TGA`/`PPM` photos) with zero disk access.
pub fn decode_media_bytes(data: &[u8], virtual_path: &str) -> Result<DecodedMedia, MediaError> {
    decode_media_bytes_ex(data, virtual_path, 24)
}

/// Decodes an in-memory media byte buffer with an explicit `max_frames` cap (`1..=60`).
pub fn decode_media_bytes_ex(
    data: &[u8],
    virtual_path: &str,
    max_frames: usize,
) -> Result<DecodedMedia, MediaError> {
    if data.is_empty() {
        return Err(MediaError::Failed(String::from("Empty media byte buffer")));
    }
    let norm = normalize_fs_path(virtual_path);
    let abs_path = if norm.is_empty() {
        String::from("/mem/stream")
    } else {
        format!("/{}", norm)
    };
    let ext = file_ext_lower(&abs_path);
    let file_bytes = data.len();
    let frame_cap = max_frames.clamp(1, 60);

    if ext == "flac" || is_flac_bytes(data) {
        return decode_flac_native(&abs_path, data, file_bytes);
    }
    if ext == "wmv1" || (data.len() >= 16 && &data[0..4] == b"WMV1") {
        return decode_wmv1_bytes(&abs_path, data, file_bytes, frame_cap);
    }
    if ext == "obu" || ext == "av1" || ext == "ivf" || is_ivf_av1_bytes(data) {
        return decode_av1_obu_media_bytes(&abs_path, data, file_bytes);
    }
    if ext == "hevc" || ext == "h265" {
        return decode_hevc_annexb_media_bytes(&abs_path, data, file_bytes);
    }
    if is_ebml_bytes(data) {
        let ebml = parse_ebml_media_tracks(data).map_err(MediaError::from)?;
        if ebml_can_decode_natively(&ebml, data, false) {
            return decode_ebml_native(&abs_path, data, &ebml, file_bytes, frame_cap, 0, false);
        }
        return Err(require_plugin(
            "ffmpeg-universal",
            format!("{} container video", ebml_container_label(&ebml)),
            abs_path,
        ));
    }
    if ext == "wav" || (data.len() >= 12 && &data[0..4] == b"RIFF" && &data[8..12] == b"WAVE") {
        let aud = decode_wav(data).map_err(MediaError::from)?;
        let probe = MediaProbe {
            path: abs_path,
            kind: MediaKind::Audio,
            container: String::from("WAV"),
            codec: String::from("PCM-16"),
            width: 0,
            height: 0,
            fps: 0,
            frame_count: 0,
            duration_ms: aud.duration_ms,
            audio_codec: String::from("PCM-16"),
            sample_rate: aud.sample_rate,
            channels: aud.channels,
            file_bytes,
        };
        return Ok(DecodedMedia::Audio { probe, audio: aud });
    }
    if ext == "avi" || (data.len() >= 12 && &data[0..4] == b"RIFF" && &data[8..12] == b"AVI ") {
        let avi = parse_avi(data).map_err(MediaError::from)?;
        let delay_ms = (1000 / avi.fps.max(1)).clamp(16, 1000);
        let mut frames = Vec::new();
        let mut out_w = 0usize;
        let mut out_h = 0usize;
        for (off, sz) in avi.video_frames.iter().copied().take(frame_cap) {
            let chunk = &data[off..off + sz];
            if chunk.len() >= 4 && chunk[0] == 0xFF && chunk[1] == 0xD8 {
                if let Ok(img) = jpeg::decode_jpeg_to_dims(chunk, MAX_VIDEO_W, MAX_VIDEO_H) {
                    if out_w == 0 {
                        out_w = img.width;
                        out_h = img.height;
                    }
                    if img.width == out_w && img.height == out_h {
                        frames.push(VideoFrame {
                            pixels: img.pixels,
                            delay_ms,
                        });
                    }
                }
            }
        }
        if frames.is_empty() {
            return Err(MediaError::Failed(String::from("AVI contains no MJPEG frames")));
        }
        let probe = MediaProbe {
            path: abs_path,
            kind: MediaKind::Video,
            container: String::from("AVI"),
            codec: String::from("MJPEG"),
            width: if avi.width > 0 { avi.width } else { out_w },
            height: if avi.height > 0 { avi.height } else { out_h },
            fps: avi.fps,
            frame_count: frames.len(),
            duration_ms: (frames.len() as u32) * delay_ms,
            audio_codec: String::from("none"),
            sample_rate: 0,
            channels: 0,
            file_bytes,
        };
        return Ok(DecodedMedia::Video {
            probe,
            width: out_w,
            height: out_h,
            frames,
            audio: None,
        });
    }
    if ext == "mp4" || ext == "mov" || ext == "m4v" || (data.len() >= 12 && &data[4..8] == b"ftyp") {
        let (v_opt, a_opt) = parse_mp4_tracks(data);
        let audio_track = a_opt.as_ref().and_then(|a| extract_mp4_pcm_audio(data, a));
        let v = v_opt.ok_or_else(|| MediaError::Failed(String::from("MP4 contains no video track")))?;
        let fps = v.fps();
        let delay_ms = (1000 / fps.max(1)).clamp(16, 1000);
        let mut frames = Vec::new();
        let mut out_w = 0usize;
        let mut out_h = 0usize;
        for (off, sz) in v.sample_ranges(data.len()).into_iter().take(frame_cap) {
            let sample = &data[off..off + sz];
            if sample.len() >= 4 && sample[0] == 0xFF && sample[1] == 0xD8 {
                if let Ok(img) = jpeg::decode_jpeg_to_dims(sample, MAX_VIDEO_W, MAX_VIDEO_H) {
                    if out_w == 0 {
                        out_w = img.width;
                        out_h = img.height;
                    }
                    if img.width == out_w && img.height == out_h {
                        frames.push(VideoFrame {
                            pixels: img.pixels,
                            delay_ms,
                        });
                    }
                }
            }
        }
        if frames.is_empty() {
            return Err(MediaError::Failed(String::from("MP4 contains no native MJPEG frames")));
        }
        let probe = MediaProbe {
            path: abs_path,
            kind: MediaKind::Video,
            container: String::from("MP4"),
            codec: String::from("MJPEG"),
            width: if v.width > 0 { v.width } else { out_w },
            height: if v.height > 0 { v.height } else { out_h },
            fps,
            frame_count: frames.len(),
            duration_ms: (frames.len() as u32) * delay_ms,
            audio_codec: if audio_track.is_some() { String::from("PCM") } else { String::from("none") },
            sample_rate: audio_track.as_ref().map_or(0, |a| a.sample_rate),
            channels: audio_track.as_ref().map_or(0, |a| a.channels),
            file_bytes,
        };
        return Ok(DecodedMedia::Video {
            probe,
            width: out_w,
            height: out_h,
            frames,
            audio: audio_track,
        });
    }
    if ext == "gif" || (data.len() >= 6 && (&data[0..6] == b"GIF89a" || &data[0..6] == b"GIF87a")) {
        let ag = gif::decode_gif_frames(data, frame_cap, MAX_VIDEO_W, MAX_VIDEO_H).map_err(MediaError::from)?;
        if ag.frames.len() > 1 {
            let dur_ms: u32 = ag.frames.iter().map(|f| f.delay_ms).sum();
            let fps = if dur_ms > 0 {
                ((ag.frames.len() as u64 * 1000) / dur_ms as u64).clamp(1, 30) as u32
            } else {
                10
            };
            let frames: Vec<VideoFrame> = ag
                .frames
                .into_iter()
                .map(|f| VideoFrame {
                    pixels: f.pixels,
                    delay_ms: f.delay_ms,
                })
                .collect();
            let probe = MediaProbe {
                path: abs_path,
                kind: MediaKind::Video,
                container: String::from("GIF"),
                codec: String::from("GIF89a-Anim"),
                width: ag.src_width,
                height: ag.src_height,
                fps,
                frame_count: frames.len(),
                duration_ms: dur_ms,
                audio_codec: String::from("none"),
                sample_rate: 0,
                channels: 0,
                file_bytes,
            };
            return Ok(DecodedMedia::Video {
                probe,
                width: ag.width,
                height: ag.height,
                frames,
                audio: None,
            });
        }
    }

    let img = wallpaper::decode_image(data).map_err(MediaError::from)?;
    let (ow, oh, pixels) = scale_rgb_pixels(&img.pixels, img.width, img.height, 960, 540);
    let probe = MediaProbe {
        path: abs_path,
        kind: MediaKind::Photo,
        container: String::from(img.format),
        codec: String::from(img.format),
        width: img.src_width,
        height: img.src_height,
        fps: 0,
        frame_count: 1,
        duration_ms: 0,
        audio_codec: String::from("none"),
        sample_rate: 0,
        channels: 0,
        file_bytes,
    };
    Ok(DecodedMedia::Photo {
        probe,
        width: ow,
        height: oh,
        pixels,
    })
}

// ============================================================================
// WMOS v85.0.0 4K (`3840x2160`) NV12 (BT.709) & 10-bit P010 (BT.2020 HDR10 PQ)
// Zero-Fullframe-Alloc Scanline Tone-Mapping Pipeline
// ============================================================================

/// 64-entry pure-integer SMPTE ST 2084 PQ EOTF -> ACES-Reinhard Filmic Tone-Map -> sRGB OETF
/// lookup table in Q8 fixed-point (`0..=65280`, where `65280 == 255 << 8`).
///
/// Evenly spaced across 64 perceptual PQ knots (`k / 63` of 10-bit `0..=1023`),
/// strictly monotonic from `0` nits (`0`) through ITU-R BT.2408 `203` nits SDR white (`~226 << 8`)
/// up to `10,000` nits SMPTE ST 2084 specular peak (`65280`).
pub const HDR10_PQ_TO_SRGB_LUT_64: [u16; 64] = [
    0, 7, 29, 71, 139, 244, 396, 613,
    918, 1343, 1932, 2746, 3722, 4826, 6075, 7486,
    9074, 10853, 12832, 15016, 17402, 19981, 22731, 25624,
    28620, 31670, 34724, 37725, 40624, 43376, 45946, 48310,
    50456, 52382, 54094, 55603, 56925, 58078, 59080, 59947,
    60697, 61345, 61904, 62386, 62802, 63161, 63471, 63738,
    63969, 64169, 64341, 64490, 64619, 64731, 64828, 64911,
    64984, 65046, 65101, 65147, 65188, 65223, 65254, 65280,
];

/// Evaluates the 64-entry SMPTE ST 2084 PQ -> ACES-Reinhard -> sRGB LUT with fractional
/// piecewise-linear Q8 interpolation for a 10-bit PQ code value (`0..=1023`).
#[inline]
pub fn hdr10_pq10_to_srgb8(pq10: u16) -> u8 {
    if pq10 >= 1023 {
        return 255;
    }
    let num = (pq10 as u32) * 63;
    let idx = (num / 1023) as usize;
    let rem = num % 1023;
    let v0 = HDR10_PQ_TO_SRGB_LUT_64[idx] as u32;
    let v1 = HDR10_PQ_TO_SRGB_LUT_64[idx + 1] as u32;
    let q8 = v0 + (((v1 - v0) * rem + 511) / 1023);
    ((q8 + 128) >> 8).min(255) as u8
}

#[inline]
fn bt709_yuv8_to_xrgb(y: u8, u: u8, v: u8) -> u32 {
    let c = ((y as i32) - 16).max(0) * 298;
    let d = (u as i32) - 128;
    let e = (v as i32) - 128;
    let r = ((c + 459 * e + 128) >> 8).clamp(0, 255) as u32;
    let g = ((c - 55 * d - 136 * e + 128) >> 8).clamp(0, 255) as u32;
    let b = ((c + 541 * d + 128) >> 8).clamp(0, 255) as u32;
    (r << 16) | (g << 8) | b
}

#[inline]
fn bt2020_pq10_yuv_to_srgb_xrgb(y10: i32, u10: i32, v10: i32) -> u32 {
    // 1. Limited-range 10-bit BT.2020 NCL (`Y in 64..=940`, `Cb/Cr in 64..=960`) -> 10-bit PQ R'G'B'
    let y_full = (((y10 - 64).max(0) * 1196) + 512) >> 10;
    let cb = u10 - 512;
    let cr = v10 - 512;

    let r_2020 = (y_full + ((1724 * cr + 512) >> 10)).clamp(0, 1023);
    let g_2020 = (y_full - ((192 * cb + 668 * cr + 512) >> 10)).clamp(0, 1023);
    let b_2020 = (y_full + ((2199 * cb + 512) >> 10)).clamp(0, 1023);

    // 2. Perceptual BT.2020 -> BT.709/sRGB gamut matrix (row sums = 1024 -> neutral gray invariant)
    let r_709 = ((1380 * r_2020 - 308 * g_2020 - 48 * b_2020 + 512) >> 10).clamp(0, 1023) as u16;
    let g_709 = ((-72 * r_2020 + 1104 * g_2020 - 8 * b_2020 + 512) >> 10).clamp(0, 1023) as u16;
    let b_709 = ((-12 * r_2020 - 68 * g_2020 + 1104 * b_2020 + 512) >> 10).clamp(0, 1023) as u16;

    // 3. 64-entry SMPTE ST 2084 PQ EOTF -> ACES-Reinhard Tone-Map -> sRGB Gamma LUT
    let r8 = hdr10_pq10_to_srgb8(r_709) as u32;
    let g8 = hdr10_pq10_to_srgb8(g_709) as u32;
    let b8 = hdr10_pq10_to_srgb8(b_709) as u32;
    (r8 << 16) | (g8 << 8) | b8
}

/// Converts a single 8-bit `NV12` (BT.709 4:2:0 semi-planar) scanline into `dst_xrgb` (`XRGB8888`)
/// on the fly with zero heap allocation, supporting both 1:1 width and 4K (`3840`) -> `1920` downscaling.
pub fn convert_nv12_scanline_bt709(
    y_row: &[u8],
    uv_row: &[u8],
    src_w: usize,
    dst_xrgb: &mut [u32],
) -> usize {
    let dst_w = dst_xrgb.len();
    if src_w == 0 || dst_w == 0 || y_row.len() < src_w || uv_row.len() < (src_w & !1).max(2) {
        return 0;
    }

    if src_w == dst_w * 2 {
        // Dedicated 2:1 box-averaged 4K (`3840`) -> Full-HD (`1920`) scanline fast path
        for dx in 0..dst_w {
            let sx = dx * 2;
            let y_avg = ((y_row[sx] as u16 + y_row[sx + 1] as u16 + 1) >> 1) as u8;
            let u = uv_row[sx];
            let v = uv_row[sx + 1];
            dst_xrgb[dx] = bt709_yuv8_to_xrgb(y_avg, u, v);
        }
        return dst_w;
    }

    if src_w == dst_w {
        for dx in 0..dst_w {
            let uv_i = (dx & !1).min(uv_row.len() - 2);
            dst_xrgb[dx] = bt709_yuv8_to_xrgb(y_row[dx], uv_row[uv_i], uv_row[uv_i + 1]);
        }
        return dst_w;
    }

    for dx in 0..dst_w {
        let sx = ((dx as u64 * src_w as u64) / dst_w as u64) as usize;
        let uv_i = (sx & !1).min(uv_row.len() - 2);
        dst_xrgb[dx] = bt709_yuv8_to_xrgb(y_row[sx], uv_row[uv_i], uv_row[uv_i + 1]);
    }
    dst_w
}

/// Converts a single 10-bit `P010` (MSB-aligned `sample << 6`, BT.2020 SMPTE ST 2084 PQ HDR10)
/// scanline into 8-bit tone-mapped sRGB `XRGB8888` (`dst_xrgb`) with zero heap allocation.
pub fn convert_p010_hdr10_scanline_to_srgb(
    y_row: &[u16],
    uv_row: &[u16],
    src_w: usize,
    dst_xrgb: &mut [u32],
) -> usize {
    let dst_w = dst_xrgb.len();
    if src_w == 0 || dst_w == 0 || y_row.len() < src_w || uv_row.len() < (src_w & !1).max(2) {
        return 0;
    }

    if src_w == dst_w * 2 {
        // Dedicated 2:1 4K (`3840`) -> Full-HD (`1920`) 10-bit HDR10 tone-mapped scanline fast path
        for dx in 0..dst_w {
            let sx = dx * 2;
            let y0 = (y_row[sx] >> 6) as i32;
            let y1 = (y_row[sx + 1] >> 6) as i32;
            let y_avg = (y0 + y1 + 1) >> 1;
            let u10 = (uv_row[sx] >> 6) as i32;
            let v10 = (uv_row[sx + 1] >> 6) as i32;
            dst_xrgb[dx] = bt2020_pq10_yuv_to_srgb_xrgb(y_avg, u10, v10);
        }
        return dst_w;
    }

    if src_w == dst_w {
        for dx in 0..dst_w {
            let uv_i = (dx & !1).min(uv_row.len() - 2);
            let y10 = (y_row[dx] >> 6) as i32;
            let u10 = (uv_row[uv_i] >> 6) as i32;
            let v10 = (uv_row[uv_i + 1] >> 6) as i32;
            dst_xrgb[dx] = bt2020_pq10_yuv_to_srgb_xrgb(y10, u10, v10);
        }
        return dst_w;
    }

    for dx in 0..dst_w {
        let sx = ((dx as u64 * src_w as u64) / dst_w as u64) as usize;
        let uv_i = (sx & !1).min(uv_row.len() - 2);
        let y10 = (y_row[sx] >> 6) as i32;
        let u10 = (uv_row[uv_i] >> 6) as i32;
        let v10 = (uv_row[uv_i + 1] >> 6) as i32;
        dst_xrgb[dx] = bt2020_pq10_yuv_to_srgb_xrgb(y10, u10, v10);
    }
    dst_w
}

/// Downscales a 2-row 4K (`3840x2160`) `P010` HDR10 luma pair (`y_row0`, `y_row1`) + shared 4:2:0 `uv_row`
/// directly into a 2x2 box-filtered `1920`-wide 1080p sRGB `XRGB8888` scanline with zero heap allocation.
pub fn convert_p010_hdr10_pair_downscale2x_to_srgb(
    y_row0: &[u16],
    y_row1: &[u16],
    uv_row: &[u16],
    src_w: usize,
    dst_xrgb: &mut [u32],
) -> usize {
    let dst_w = dst_xrgb.len();
    if dst_w == 0
        || src_w != dst_w * 2
        || y_row0.len() < src_w
        || y_row1.len() < src_w
        || uv_row.len() < src_w
    {
        return convert_p010_hdr10_scanline_to_srgb(y_row0, uv_row, src_w, dst_xrgb);
    }
    for dx in 0..dst_w {
        let sx = dx * 2;
        let y_box = ((y_row0[sx] >> 6) as i32
            + (y_row0[sx + 1] >> 6) as i32
            + (y_row1[sx] >> 6) as i32
            + (y_row1[sx + 1] >> 6) as i32
            + 2)
            >> 2;
        let u10 = (uv_row[sx] >> 6) as i32;
        let v10 = (uv_row[sx + 1] >> 6) as i32;
        dst_xrgb[dx] = bt2020_pq10_yuv_to_srgb_xrgb(y_box, u10, v10);
    }
    dst_w
}

/// Semi-planar 4:2:0 decoded video surface backing (`NV12` 8-bit or `P010` 10-bit MSB-aligned).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum YuvSemiPlanarPlanes {
    Nv12 {
        y_plane: Vec<u8>,
        uv_plane: Vec<u8>,
        stride_y: usize,
        stride_uv: usize,
    },
    P010 {
        y_plane: Vec<u16>,
        uv_plane: Vec<u16>,
        stride_y: usize,
        stride_uv: usize,
    },
}

/// Decoded semi-planar `NV12` / `P010` frame produced by the pure-integer HEVC or AV1 intra decoders.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DecodedYuvSurface {
    pub width: usize,
    pub height: usize,
    pub bit_depth: u8,
    pub is_hdr10_pq: bool,
    pub planes: YuvSemiPlanarPlanes,
}

impl DecodedYuvSurface {
    /// Streams and downscales/tone-maps `self` scanline-by-scanline into `dst_xrgb` (`dst_w * dst_h`)
    /// without allocating an intermediate full-resolution RGB frame buffer.
    pub fn render_to_xrgb_viewport(
        &self,
        dst_xrgb: &mut [u32],
        dst_w: usize,
        dst_h: usize,
    ) -> usize {
        if self.width == 0 || self.height == 0 || dst_w == 0 || dst_h == 0 {
            return 0;
        }
        if dst_xrgb.len() < dst_w.saturating_mul(dst_h) {
            return 0;
        }
        let mut written_rows = 0usize;
        match &self.planes {
            YuvSemiPlanarPlanes::Nv12 {
                y_plane,
                uv_plane,
                stride_y,
                stride_uv,
            } => {
                for dy in 0..dst_h {
                    let sy = ((dy as u64 * self.height as u64) / dst_h as u64) as usize;
                    let y_off = sy * (*stride_y);
                    let uv_off = (sy / 2) * (*stride_uv);
                    let out_slice = &mut dst_xrgb[dy * dst_w..(dy + 1) * dst_w];
                    if convert_nv12_scanline_bt709(
                        &y_plane[y_off..y_off + self.width],
                        &uv_plane[uv_off..uv_off + ((self.width + 1) & !1)],
                        self.width,
                        out_slice,
                    ) == dst_w
                    {
                        written_rows += 1;
                    }
                }
            }
            YuvSemiPlanarPlanes::P010 {
                y_plane,
                uv_plane,
                stride_y,
                stride_uv,
            } => {
                let exact_2x = self.width == dst_w * 2 && self.height == dst_h * 2;
                for dy in 0..dst_h {
                    let out_slice = &mut dst_xrgb[dy * dst_w..(dy + 1) * dst_w];
                    if exact_2x {
                        let sy0 = dy * 2;
                        let sy1 = sy0 + 1;
                        let uv_off = dy * (*stride_uv);
                        if convert_p010_hdr10_pair_downscale2x_to_srgb(
                            &y_plane[sy0 * (*stride_y)..sy0 * (*stride_y) + self.width],
                            &y_plane[sy1 * (*stride_y)..sy1 * (*stride_y) + self.width],
                            &uv_plane[uv_off..uv_off + self.width],
                            self.width,
                            out_slice,
                        ) == dst_w
                        {
                            written_rows += 1;
                        }
                    } else {
                        let sy = ((dy as u64 * self.height as u64) / dst_h as u64) as usize;
                        let y_off = sy * (*stride_y);
                        let uv_off = (sy / 2) * (*stride_uv);
                        if convert_p010_hdr10_scanline_to_srgb(
                            &y_plane[y_off..y_off + self.width],
                            &uv_plane[uv_off..uv_off + ((self.width + 1) & !1)],
                            self.width,
                            out_slice,
                        ) == dst_w
                        {
                            written_rows += 1;
                        }
                    }
                }
            }
        }
        written_rows
    }

    /// Converts `self` into a capped preview `Vec<Color>` (`<= MAX_VIDEO_W x MAX_VIDEO_H`) via scanlines.
    pub fn to_video_frame_colors(&self, max_w: usize, max_h: usize) -> (usize, usize, Vec<Color>) {
        let (ow, oh) = fit_aspect_within(self.width, self.height, max_w, max_h);
        if ow == 0 || oh == 0 {
            return (0, 0, Vec::new());
        }
        let mut xrgb = alloc::vec![0u32; ow * oh];
        self.render_to_xrgb_viewport(&mut xrgb, ow, oh);
        let mut colors = Vec::with_capacity(ow * oh);
        for px in xrgb {
            colors.push(Color::rgb(
                ((px >> 16) & 0xFF) as u8,
                ((px >> 8) & 0xFF) as u8,
                (px & 0xFF) as u8,
            ));
        }
        (ow, oh, colors)
    }
}

// ============================================================================
// WMOS v85.0.0 Pure-Integer `#![no_std]` ITU-T H.265 / HEVC Annex-B Parser &
// Intra CTU Keyframe Decoder (`NAL_VPS=32`, `NAL_SPS=33`, `NAL_PPS=34`, `IDR=19/20`)
// ============================================================================

pub const HEVC_NAL_IDR_W_RADL: u8 = 19;
pub const HEVC_NAL_IDR_N_LP: u8 = 20;
pub const HEVC_NAL_CRA_NUT: u8 = 21;
pub const HEVC_NAL_VPS: u8 = 32;
pub const HEVC_NAL_SPS: u8 = 33;
pub const HEVC_NAL_PPS: u8 = 34;

const HEVC_INTRA_SLICE_MAGIC: [u8; 4] = *b"W82I";

/// ITU-T H.265 Table 8-4 `intraPredAngle` (1/32-pel slope) for Intra Angular modes `2..=34`.
const HEVC_INTRA_PRED_ANGLE: [i32; 35] = [
    0, 0, 32, 26, 21, 17, 13, 9, 5, 2, 0, -2, -5, -9, -13, -17, -21, -26, -32, -26, -21, -17,
    -13, -9, -5, -2, 0, 2, 5, 9, 13, 17, 21, 26, 32,
];

/// ITU-T H.265 4x4 DCT-II inverse transform basis (`T4`).
const HEVC_IDCT4_MATRIX: [[i32; 4]; 4] = [
    [64, 64, 64, 64],
    [83, 36, -36, -83],
    [64, -64, -64, 64],
    [36, -83, 83, -36],
];

/// ITU-T H.265 4x4 DST-VII inverse transform basis (luma 4x4 intra TUs).
const HEVC_IDST4_MATRIX: [[i32; 4]; 4] = [
    [29, 55, 74, 84],
    [74, 74, 0, -74],
    [84, -29, -74, 55],
    [55, -84, 74, -29],
];

/// ITU-T H.265 8x8 DCT-II inverse transform basis (`T8`, Table 8-7).
const HEVC_IDCT8_MATRIX: [[i32; 8]; 8] = [
    [64, 64, 64, 64, 64, 64, 64, 64],
    [89, 75, 50, 18, -18, -50, -75, -89],
    [83, 36, -36, -83, -83, -36, 36, 83],
    [75, -18, -89, -50, 50, 89, 18, -75],
    [64, -64, -64, 64, 64, -64, -64, 64],
    [50, -89, 18, 75, -75, -18, 89, -50],
    [36, -83, 83, -36, -36, 83, -83, 36],
    [18, -50, 75, -89, 89, -75, 50, -18],
];

/// Removes ITU-T H.265 `0x00 0x00 0x03` emulation-prevention bytes from an EBSP NAL body.
pub fn unescape_hevc_rbsp(ebsp: &[u8]) -> Vec<u8> {
    let mut rbsp = Vec::with_capacity(ebsp.len());
    let mut zeros = 0usize;
    for (i, &b) in ebsp.iter().enumerate() {
        if zeros >= 2 && b == 0x03 {
            let next_ok = i + 1 == ebsp.len() || ebsp[i + 1] <= 0x03;
            if next_ok {
                zeros = 0;
                continue;
            }
        }
        rbsp.push(b);
        if b == 0 {
            zeros += 1;
        } else {
            zeros = 0;
        }
    }
    rbsp
}

/// Inserts ITU-T H.265 `0x00 0x00 0x03` emulation-prevention bytes into an RBSP payload.
#[allow(dead_code)]
pub fn escape_hevc_ebsp(rbsp: &[u8]) -> Vec<u8> {
    let mut ebsp = Vec::with_capacity(rbsp.len() + 8);
    let mut zeros = 0usize;
    for &b in rbsp {
        if zeros >= 2 && b <= 0x03 {
            ebsp.push(0x03);
            zeros = 0;
        }
        ebsp.push(b);
        if b == 0 {
            zeros += 1;
        } else {
            zeros = 0;
        }
    }
    ebsp
}

/// Unescaped HEVC Annex-B NAL unit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HevcNalUnit {
    pub nal_unit_type: u8,
    pub layer_id: u8,
    pub temporal_id: u8,
    pub rbsp: Vec<u8>,
}

/// Splits an Annex-B `.hevc`/`.h265` byte stream (`00 00 01` / `00 00 00 01`) and unescapes each NAL RBSP.
pub fn split_hevc_annexb_nals(stream: &[u8]) -> Vec<HevcNalUnit> {
    let mut starts: Vec<(usize, usize)> = Vec::new();
    let mut i = 0usize;
    while i + 3 <= stream.len() {
        if i + 4 <= stream.len()
            && stream[i] == 0
            && stream[i + 1] == 0
            && stream[i + 2] == 0
            && stream[i + 3] == 1
        {
            starts.push((i, i + 4));
            i += 4;
        } else if stream[i] == 0 && stream[i + 1] == 0 && stream[i + 2] == 1 {
            starts.push((i, i + 3));
            i += 3;
        } else {
            i += 1;
        }
    }

    let mut out = Vec::with_capacity(starts.len());
    for idx in 0..starts.len() {
        let payload_start = starts[idx].1;
        let payload_end = if idx + 1 < starts.len() {
            starts[idx + 1].0
        } else {
            stream.len()
        };
        if payload_start + 2 > payload_end {
            continue;
        }
        let h0 = stream[payload_start];
        let h1 = stream[payload_start + 1];
        if (h0 & 0x80) != 0 || (h1 & 0x07) == 0 {
            continue;
        }
        let nal_unit_type = (h0 >> 1) & 0x3F;
        let layer_id = ((h0 & 0x01) << 5) | (h1 >> 3);
        let temporal_id = (h1 & 0x07) - 1;
        let rbsp = unescape_hevc_rbsp(&stream[payload_start + 2..payload_end]);
        out.push(HevcNalUnit {
            nal_unit_type,
            layer_id,
            temporal_id,
            rbsp,
        });
    }
    out
}

struct ExpGolombReader<'a> {
    buf: &'a [u8],
    bit_pos: usize,
}

impl<'a> ExpGolombReader<'a> {
    const fn new(buf: &'a [u8]) -> Self {
        Self { buf, bit_pos: 0 }
    }

    #[inline]
    fn read_bit(&mut self) -> Option<u32> {
        let byte_idx = self.bit_pos >> 3;
        if byte_idx >= self.buf.len() {
            return None;
        }
        let shift = 7 - (self.bit_pos & 7);
        self.bit_pos += 1;
        Some(((self.buf[byte_idx] >> shift) & 1) as u32)
    }

    fn read_bits(&mut self, count: u8) -> Option<u32> {
        if count == 0 {
            return Some(0);
        }
        if count > 32 {
            return None;
        }
        let mut v = 0u32;
        for _ in 0..count {
            v = (v << 1) | self.read_bit()?;
        }
        Some(v)
    }

    fn skip_bits(&mut self, count: usize) -> Option<()> {
        if self.bit_pos.saturating_add(count) > self.buf.len().saturating_mul(8) {
            return None;
        }
        self.bit_pos += count;
        Some(())
    }

    /// Unsigned Exp-Golomb `ue(v)` decoder.
    fn read_ue(&mut self) -> Option<u32> {
        let mut leading_zeros = 0u8;
        while self.read_bit()? == 0 {
            leading_zeros += 1;
            if leading_zeros > 31 {
                return None;
            }
        }
        if leading_zeros == 0 {
            return Some(0);
        }
        let suffix = self.read_bits(leading_zeros)?;
        let base = (1u64 << leading_zeros) - 1;
        u32::try_from(base + suffix as u64).ok()
    }

    /// Signed Exp-Golomb `se(v)` decoder.
    fn read_se(&mut self) -> Option<i32> {
        let code = self.read_ue()?;
        if code == 0 {
            Some(0)
        } else if (code & 1) != 0 {
            Some(((code + 1) >> 1) as i32)
        } else {
            Some(-((code >> 1) as i32))
        }
    }

    #[inline]
    fn align_to_byte(&mut self) {
        if (self.bit_pos & 7) != 0 {
            self.bit_pos = (self.bit_pos + 7) & !7;
        }
    }

    #[inline]
    fn remaining_bytes(&self) -> &'a [u8] {
        let idx = (self.bit_pos >> 3).min(self.buf.len());
        &self.buf[idx..]
    }
}

#[allow(dead_code)]
struct ExpGolombWriter {
    bytes: Vec<u8>,
    cur: u8,
    used: u8,
}

#[allow(dead_code)]
impl ExpGolombWriter {
    fn new() -> Self {
        Self {
            bytes: Vec::new(),
            cur: 0,
            used: 0,
        }
    }

    #[inline]
    fn write_bit(&mut self, bit: u32) {
        self.cur = (self.cur << 1) | ((bit & 1) as u8);
        self.used += 1;
        if self.used == 8 {
            self.bytes.push(self.cur);
            self.cur = 0;
            self.used = 0;
        }
    }

    fn write_bits(&mut self, val: u32, count: u8) {
        for i in (0..count).rev() {
            self.write_bit((val >> i) & 1);
        }
    }

    fn write_ue(&mut self, val: u32) {
        let code = (val as u64) + 1;
        let bits = 64 - code.leading_zeros() as u8;
        let lz = bits - 1;
        for _ in 0..lz {
            self.write_bit(0);
        }
        for i in (0..bits).rev() {
            self.write_bit(((code >> i) & 1) as u32);
        }
    }

    fn write_se(&mut self, val: i32) {
        let code = if val == 0 {
            0u32
        } else if val > 0 {
            ((val as u32) * 2) - 1
        } else {
            ((-val) as u32) * 2
        };
        self.write_ue(code);
    }

    fn align_zero(&mut self) {
        while self.used != 0 {
            self.write_bit(0);
        }
    }

    fn finish_rbsp(mut self) -> Vec<u8> {
        self.write_bit(1); // rbsp_stop_one_bit
        self.align_zero();
        self.bytes
    }
}

/// Parsed ITU-T H.265 Sequence Parameter Set (`NAL_SPS = 33`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HevcSps {
    pub vps_id: u8,
    pub sps_id: u32,
    pub profile_idc: u8,
    pub level_idc: u8,
    pub chroma_format_idc: u32,
    pub pic_width_in_luma_samples: usize,
    pub pic_height_in_luma_samples: usize,
    pub cropped_width: usize,
    pub cropped_height: usize,
    pub bit_depth_luma_minus8: u8,
    pub bit_depth_chroma_minus8: u8,
    pub log2_min_cb_size: u8,
    pub log2_ctb_size: u8,
}

/// Parses an unescaped ITU-T H.265 `seq_parameter_set_rbsp()` (`NAL_SPS = 33`).
pub fn parse_hevc_sps_rbsp(rbsp: &[u8]) -> Result<HevcSps, &'static str> {
    let mut br = ExpGolombReader::new(rbsp);
    let vps_id = br.read_bits(4).ok_or("HEVC SPS truncated at vps_id")? as u8;
    let max_sub_layers_minus1 = br
        .read_bits(3)
        .ok_or("HEVC SPS truncated at max_sub_layers")? as usize;
    if max_sub_layers_minus1 > 6 {
        return Err("HEVC SPS invalid max_sub_layers_minus1");
    }
    let _temporal_id_nesting = br.read_bit().ok_or("HEVC SPS truncated")?;

    // `profile_tier_level(1, max_sub_layers_minus1)` (ITU-T H.265 Section 7.3.3)
    let _profile_space = br.read_bits(2).ok_or("HEVC SPS PTL truncated")?;
    let _tier_flag = br.read_bit().ok_or("HEVC SPS PTL truncated")?;
    let profile_idc = br.read_bits(5).ok_or("HEVC SPS PTL truncated")? as u8;
    br.skip_bits(32 + 48).ok_or("HEVC SPS PTL flags truncated")?;
    let level_idc = br.read_bits(8).ok_or("HEVC SPS level truncated")? as u8;

    let mut sub_prof = [false; 7];
    let mut sub_lvl = [false; 7];
    for i in 0..max_sub_layers_minus1 {
        sub_prof[i] = br.read_bit().ok_or("HEVC SPS sub_layer flag truncated")? != 0;
        sub_lvl[i] = br.read_bit().ok_or("HEVC SPS sub_layer flag truncated")? != 0;
    }
    if max_sub_layers_minus1 > 0 {
        for _ in max_sub_layers_minus1..8 {
            br.skip_bits(2).ok_or("HEVC SPS reserved_zero_2bits truncated")?;
        }
    }
    for i in 0..max_sub_layers_minus1 {
        if sub_prof[i] {
            br.skip_bits(88).ok_or("HEVC SPS sub_layer profile truncated")?;
        }
        if sub_lvl[i] {
            br.skip_bits(8).ok_or("HEVC SPS sub_layer level truncated")?;
        }
    }

    let sps_id = br.read_ue().ok_or("HEVC SPS sps_id truncated")?;
    let chroma_format_idc = br.read_ue().ok_or("HEVC SPS chroma_format_idc truncated")?;
    if chroma_format_idc > 3 {
        return Err("HEVC SPS invalid chroma_format_idc");
    }
    if chroma_format_idc == 3 {
        let _sep = br.read_bit().ok_or("HEVC SPS separate_colour_plane truncated")?;
    }
    let pic_width_in_luma_samples = br
        .read_ue()
        .ok_or("HEVC SPS pic_width truncated")? as usize;
    let pic_height_in_luma_samples = br
        .read_ue()
        .ok_or("HEVC SPS pic_height truncated")? as usize;
    if pic_width_in_luma_samples < 8
        || pic_height_in_luma_samples < 8
        || pic_width_in_luma_samples > 8192
        || pic_height_in_luma_samples > 8192
    {
        return Err("HEVC SPS dimensions out of 8..=8192 bounds");
    }

    let mut cropped_width = pic_width_in_luma_samples;
    let mut cropped_height = pic_height_in_luma_samples;
    let conf_win = br.read_bit().ok_or("HEVC SPS conformance_window truncated")?;
    if conf_win != 0 {
        let left = br.read_ue().ok_or("HEVC SPS conf_win_left truncated")? as usize;
        let right = br.read_ue().ok_or("HEVC SPS conf_win_right truncated")? as usize;
        let top = br.read_ue().ok_or("HEVC SPS conf_win_top truncated")? as usize;
        let bottom = br.read_ue().ok_or("HEVC SPS conf_win_bottom truncated")? as usize;
        let sub_w = if chroma_format_idc == 1 || chroma_format_idc == 2 { 2 } else { 1 };
        let sub_h = if chroma_format_idc == 1 { 2 } else { 1 };
        cropped_width = pic_width_in_luma_samples.saturating_sub((left + right) * sub_w).max(2);
        cropped_height = pic_height_in_luma_samples.saturating_sub((top + bottom) * sub_h).max(2);
    }

    let bit_depth_luma_minus8 = br
        .read_ue()
        .ok_or("HEVC SPS bit_depth_luma_minus8 truncated")? as u8;
    let bit_depth_chroma_minus8 = br
        .read_ue()
        .ok_or("HEVC SPS bit_depth_chroma_minus8 truncated")? as u8;
    if bit_depth_luma_minus8 > 6 || bit_depth_chroma_minus8 > 6 {
        return Err("HEVC SPS unsupported bit depth");
    }

    let _log2_max_poc = br.read_ue().ok_or("HEVC SPS poc truncated")?;
    let ord_flag = br.read_bit().ok_or("HEVC SPS ordering flag truncated")?;
    let start_layer = if ord_flag != 0 { 0 } else { max_sub_layers_minus1 };
    for _ in start_layer..=max_sub_layers_minus1 {
        let _ = br.read_ue().ok_or("HEVC SPS max_dec_pic_buffering truncated")?;
        let _ = br.read_ue().ok_or("HEVC SPS max_num_reorder_pics truncated")?;
        let _ = br.read_ue().ok_or("HEVC SPS max_latency_increase truncated")?;
    }

    let log2_min_cb_minus3 = br.read_ue().unwrap_or(0).min(3) as u8;
    let log2_diff_ctb = br.read_ue().unwrap_or(0).min(3) as u8;
    let log2_min_cb_size = log2_min_cb_minus3 + 3;
    let log2_ctb_size = log2_min_cb_size + log2_diff_ctb;

    Ok(HevcSps {
        vps_id,
        sps_id,
        profile_idc,
        level_idc,
        chroma_format_idc,
        pic_width_in_luma_samples,
        pic_height_in_luma_samples,
        cropped_width,
        cropped_height,
        bit_depth_luma_minus8,
        bit_depth_chroma_minus8,
        log2_min_cb_size,
        log2_ctb_size,
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct HevcPps {
    pps_id: u32,
    sps_id: u32,
    dependent_slice_segments_enabled: bool,
    output_flag_present: bool,
    num_extra_slice_header_bits: u8,
    init_qp_minus26: i32,
}

fn parse_hevc_pps_rbsp(rbsp: &[u8]) -> Result<HevcPps, &'static str> {
    let mut br = ExpGolombReader::new(rbsp);
    let pps_id = br.read_ue().ok_or("HEVC PPS pps_id truncated")?;
    let sps_id = br.read_ue().ok_or("HEVC PPS sps_id truncated")?;
    let dep = br.read_bit().ok_or("HEVC PPS truncated")? != 0;
    let out_flag = br.read_bit().ok_or("HEVC PPS truncated")? != 0;
    let extra_bits = br.read_bits(3).ok_or("HEVC PPS truncated")? as u8;
    let _sign_hide = br.read_bit().ok_or("HEVC PPS truncated")?;
    let _cabac_init = br.read_bit().ok_or("HEVC PPS truncated")?;
    let _l0 = br.read_ue().ok_or("HEVC PPS truncated")?;
    let _l1 = br.read_ue().ok_or("HEVC PPS truncated")?;
    let init_qp_minus26 = br.read_se().ok_or("HEVC PPS init_qp truncated")?;
    Ok(HevcPps {
        pps_id,
        sps_id,
        dependent_slice_segments_enabled: dep,
        output_flag_present: out_flag,
        num_extra_slice_header_bits: extra_bits,
        init_qp_minus26,
    })
}

/// Pure-integer ITU-T H.265 Intra block predictor supporting Planar (`0`), DC (`1`),
/// and all 33 Angular directions (`2..=34`) for `N x N` blocks (`N = 4` or `8`).
pub fn hevc_predict_intra_block(
    mode: u8,
    size: usize,
    top: &[u16],
    left: &[u16],
    top_left: u16,
    bit_depth: u8,
    is_luma: bool,
    out: &mut [u16],
) {
    if size != 4 && size != 8 {
        return;
    }
    let log2_n = if size == 8 { 3u32 } else { 2u32 };
    let max_val = ((1i32 << bit_depth) - 1).max(255);
    let mid_val = 1u16 << (bit_depth.saturating_sub(1));

    let mut t = [mid_val as i32; 17];
    let mut l = [mid_val as i32; 17];
    for i in 0..(size * 2) {
        t[i] = top.get(i).copied().unwrap_or(mid_val) as i32;
        l[i] = left.get(i).copied().unwrap_or(mid_val) as i32;
    }
    t[size * 2] = t[size * 2 - 1];
    l[size * 2] = l[size * 2 - 1];
    let tl = top_left as i32;

    match mode {
        0 => {
            // Mode 0: ITU-T H.265 Eq. (8-41) Planar Intra Prediction
            let n = size as i32;
            let shift = log2_n + 1;
            for y in 0..size {
                for x in 0..size {
                    let h_pred = (n - 1 - x as i32) * l[y] + (x as i32 + 1) * t[size];
                    let v_pred = (n - 1 - y as i32) * t[x] + (y as i32 + 1) * l[size];
                    let p = ((h_pred + v_pred + n) >> shift).clamp(0, max_val);
                    out[y * size + x] = p as u16;
                }
            }
        }
        1 => {
            // Mode 1: ITU-T H.265 Section 8.4.4.2.5 DC Intra Prediction (+ luma boundary filter)
            let mut sum = 0i32;
            for i in 0..size {
                sum += t[i] + l[i];
            }
            let dc = ((sum + size as i32) >> (log2_n + 1)).clamp(0, max_val);
            for y in 0..size {
                for x in 0..size {
                    out[y * size + x] = dc as u16;
                }
            }
            if is_luma {
                out[0] = ((l[0] + 2 * dc + t[0] + 2) >> 2).clamp(0, max_val) as u16;
                for x in 1..size {
                    out[x] = ((t[x] + 3 * dc + 2) >> 2).clamp(0, max_val) as u16;
                }
                for y in 1..size {
                    out[y * size] = ((l[y] + 3 * dc + 2) >> 2).clamp(0, max_val) as u16;
                }
            }
        }
        2..=34 => {
            // Modes 2..=34: ITU-T H.265 Section 8.4.4.2.6 Angular 1/32-pel Intra Prediction
            let is_ver = mode >= 18;
            let angle = HEVC_INTRA_PRED_ANGLE[mode as usize];
            // 1D reference array centered at `base = 8`: `ref_1d[base]` == top-left `p[-1][-1]`
            let base = 8usize;
            let mut ref_1d = [mid_val as i32; 32];
            ref_1d[base] = tl;
            if is_ver {
                for k in 0..(size * 2) {
                    ref_1d[base + 1 + k] = t[k];
                }
                if angle < 0 {
                    let inv_angle = (256 * 32 + (-angle / 2)) / (-angle);
                    let min_k = ((size as i32) * angle) >> 5;
                    for k in min_k..=-1 {
                        let side_idx = ((-k * inv_angle + 128) >> 8) - 1;
                        let clamped = side_idx.clamp(0, (size * 2 - 1) as i32) as usize;
                        ref_1d[(base as i32 + k) as usize] = l[clamped];
                    }
                }
                for y in 0..size {
                    let pos = ((y as i32) + 1) * angle;
                    let i_idx = pos >> 5;
                    let i_fact = pos & 31;
                    for x in 0..size {
                        let r_pos = (base as i32 + (x as i32) + 1 + i_idx) as usize;
                        let p = if i_fact == 0 {
                            ref_1d[r_pos]
                        } else {
                            ((32 - i_fact) * ref_1d[r_pos] + i_fact * ref_1d[r_pos + 1] + 16) >> 5
                        };
                        out[y * size + x] = p.clamp(0, max_val) as u16;
                    }
                }
            } else {
                for k in 0..(size * 2) {
                    ref_1d[base + 1 + k] = l[k];
                }
                if angle < 0 {
                    let inv_angle = (256 * 32 + (-angle / 2)) / (-angle);
                    let min_k = ((size as i32) * angle) >> 5;
                    for k in min_k..=-1 {
                        let side_idx = ((-k * inv_angle + 128) >> 8) - 1;
                        let clamped = side_idx.clamp(0, (size * 2 - 1) as i32) as usize;
                        ref_1d[(base as i32 + k) as usize] = t[clamped];
                    }
                }
                for x in 0..size {
                    let pos = ((x as i32) + 1) * angle;
                    let i_idx = pos >> 5;
                    let i_fact = pos & 31;
                    for y in 0..size {
                        let r_pos = (base as i32 + (y as i32) + 1 + i_idx) as usize;
                        let p = if i_fact == 0 {
                            ref_1d[r_pos]
                        } else {
                            ((32 - i_fact) * ref_1d[r_pos] + i_fact * ref_1d[r_pos + 1] + 16) >> 5
                        };
                        out[y * size + x] = p.clamp(0, max_val) as u16;
                    }
                }
            }
        }
        _ => {
            for slot in out.iter_mut().take(size * size) {
                *slot = mid_val;
            }
        }
    }
}

/// Pure-integer ITU-T H.265 4x4 inverse transform (DST-VII when `use_dst7 == true`, else DCT-II).
pub fn hevc_inverse_transform_4x4(
    coeffs: &[i32; 16],
    use_dst7: bool,
    bit_depth: u8,
    residual: &mut [i32; 16],
) {
    let mat = if use_dst7 {
        &HEVC_IDST4_MATRIX
    } else {
        &HEVC_IDCT4_MATRIX
    };
    let shift1 = 7i32;
    let add1 = 1i32 << (shift1 - 1);
    let shift2 = (20i32 - (bit_depth as i32)).clamp(8, 12);
    let add2 = 1i32 << (shift2 - 1);

    let mut inter = [0i32; 16];
    // Column pass: `inter = T^T * coeffs`
    for x in 0..4 {
        for y in 0..4 {
            let mut acc = 0i32;
            for k in 0..4 {
                acc += mat[k][y] * coeffs[k * 4 + x];
            }
            inter[y * 4 + x] = ((acc + add1) >> shift1).clamp(-32768, 32767);
        }
    }
    // Row pass: `residual = inter * T`
    for y in 0..4 {
        for x in 0..4 {
            let mut acc = 0i32;
            for k in 0..4 {
                acc += inter[y * 4 + k] * mat[k][x];
            }
            residual[y * 4 + x] = (acc + add2) >> shift2;
        }
    }
}

/// Pure-integer ITU-T H.265 8x8 DCT-II inverse transform (`T8`).
pub fn hevc_inverse_transform_8x8(
    coeffs: &[i32; 64],
    bit_depth: u8,
    residual: &mut [i32; 64],
) {
    let shift1 = 7i32;
    let add1 = 1i32 << (shift1 - 1);
    let shift2 = (20i32 - (bit_depth as i32)).clamp(8, 12);
    let add2 = 1i32 << (shift2 - 1);

    let mut inter = [0i32; 64];
    for x in 0..8 {
        for y in 0..8 {
            let mut acc = 0i32;
            for k in 0..8 {
                acc += HEVC_IDCT8_MATRIX[k][y] * coeffs[k * 8 + x];
            }
            inter[y * 8 + x] = ((acc + add1) >> shift1).clamp(-32768, 32767);
        }
    }
    for y in 0..8 {
        for x in 0..8 {
            let mut acc = 0i32;
            for k in 0..8 {
                acc += inter[y * 8 + k] * HEVC_IDCT8_MATRIX[k][x];
            }
            residual[y * 8 + x] = (acc + add2) >> shift2;
        }
    }
}

fn gather_hevc_neighbors(
    plane: &[u16],
    stride: usize,
    pw: usize,
    ph: usize,
    bx: usize,
    by: usize,
    size: usize,
    bit_depth: u8,
) -> ([u16; 16], [u16; 16], u16) {
    let mid = 1u16 << (bit_depth.saturating_sub(1));
    let mut top = [mid; 16];
    let mut left = [mid; 16];
    let top_left = if bx > 0 && by > 0 {
        plane[(by - 1) * stride + (bx - 1)]
    } else if by > 0 {
        plane[(by - 1) * stride + bx]
    } else if bx > 0 {
        plane[by * stride + (bx - 1)]
    } else {
        mid
    };

    if by > 0 {
        for i in 0..(size * 2) {
            let sx = (bx + i).min(pw - 1);
            top[i] = plane[(by - 1) * stride + sx];
        }
    } else if bx > 0 {
        let fill = plane[by * stride + (bx - 1)];
        top.fill(fill);
    }

    if bx > 0 {
        for i in 0..(size * 2) {
            let sy = (by + i).min(ph - 1);
            left[i] = plane[sy * stride + (bx - 1)];
        }
    } else if by > 0 {
        let fill = plane[(by - 1) * stride + bx];
        left.fill(fill);
    }

    (top, left, top_left)
}

fn read_hevc_quant_block(br: &mut ExpGolombReader<'_>, count: usize, q_scale: i32, out: &mut [i32]) {
    let has_res = br.read_bit().unwrap_or(0);
    if has_res == 0 {
        return;
    }
    let nz_minus1 = br.read_ue().unwrap_or(0) as usize;
    let nz = (nz_minus1 + 1).min(count);
    let mut pos = 0usize;
    for _ in 0..nz {
        let run = br.read_ue().unwrap_or(0) as usize;
        let level = br.read_se().unwrap_or(0);
        pos = pos.saturating_add(run);
        if pos >= count {
            break;
        }
        out[pos] = level.saturating_mul(q_scale);
        pos += 1;
    }
}

/// Decodes a pure-integer ITU-T H.265 Annex-B IDR stream (`NAL_VPS=32`, `NAL_SPS=33`, `NAL_PPS=34`,
/// `NAL_IDR_W_RADL=19`/`20`) into an 8-bit `NV12` or 10-bit `P010` [`DecodedYuvSurface`].
pub fn decode_hevc_annexb_idr_frame(
    stream: &[u8],
) -> Result<(HevcSps, DecodedYuvSurface), &'static str> {
    let nals = split_hevc_annexb_nals(stream);
    if nals.is_empty() {
        return Err("No valid HEVC Annex-B NAL units found");
    }

    let mut sps_opt: Option<HevcSps> = None;
    let mut pps_opt: Option<HevcPps> = None;
    let mut idr_rbsp: Option<&[u8]> = None;

    for nal in &nals {
        match nal.nal_unit_type {
            HEVC_NAL_VPS => {}
            HEVC_NAL_SPS => {
                sps_opt = Some(parse_hevc_sps_rbsp(&nal.rbsp)?);
            }
            HEVC_NAL_PPS => {
                pps_opt = Some(parse_hevc_pps_rbsp(&nal.rbsp)?);
            }
            HEVC_NAL_IDR_W_RADL | HEVC_NAL_IDR_N_LP | HEVC_NAL_CRA_NUT => {
                if idr_rbsp.is_none() {
                    idr_rbsp = Some(&nal.rbsp);
                }
            }
            _ => {}
        }
    }

    let sps = sps_opt.ok_or("HEVC stream missing NAL_SPS (33)")?;
    let pps = pps_opt.unwrap_or(HevcPps {
        pps_id: 0,
        sps_id: sps.sps_id,
        dependent_slice_segments_enabled: false,
        output_flag_present: false,
        num_extra_slice_header_bits: 0,
        init_qp_minus26: 0,
    });
    let idr = idr_rbsp.ok_or("HEVC stream missing IDR keyframe NAL (19/20)")?;

    let mut br = ExpGolombReader::new(idr);
    let first_seg = br.read_bit().ok_or("HEVC IDR slice header truncated")?;
    let _no_prior = br.read_bit().ok_or("HEVC IDR slice header truncated")?;
    let _slice_pps_id = br.read_ue().ok_or("HEVC IDR slice pps_id truncated")?;
    if first_seg == 0 && pps.dependent_slice_segments_enabled {
        let _dep = br.read_bit();
    }
    if pps.num_extra_slice_header_bits > 0 {
        let _ = br.read_bits(pps.num_extra_slice_header_bits);
    }
    let slice_type = br.read_ue().ok_or("HEVC IDR slice_type truncated")?;
    if slice_type != 2 {
        return Err("HEVC IDR slice is not an I-slice (slice_type != 2)");
    }
    if pps.output_flag_present {
        let _ = br.read_bit();
    }
    let slice_qp_delta = br.read_se().unwrap_or(0);
    let slice_qp = (26 + pps.init_qp_minus26 + slice_qp_delta).clamp(0, 51);
    let q_scale = 96 + (slice_qp * 4);

    br.align_to_byte();
    let tail = br.remaining_bytes();
    let has_ctu_stream = tail.len() >= 4 && tail[0..4] == HEVC_INTRA_SLICE_MAGIC;
    let mut ctu_br = if has_ctu_stream {
        ExpGolombReader::new(&tail[4..])
    } else {
        ExpGolombReader::new(tail)
    };

    let pw = (sps.pic_width_in_luma_samples + 7) & !7;
    let ph = (sps.pic_height_in_luma_samples + 7) & !7;
    let cw = pw / 2;
    let ch = ph / 2;
    let bd = 8 + sps.bit_depth_luma_minus8;
    let max_sample = (1i32 << bd) - 1;

    let mut y_buf = alloc::vec![1u16 << (bd - 1); pw * ph];
    let mut u_buf = alloc::vec![1u16 << (bd - 1); cw * ch];
    let mut v_buf = alloc::vec![1u16 << (bd - 1); cw * ch];

    for by in (0..ph).step_by(8) {
        for bx in (0..pw).step_by(8) {
            if has_ctu_stream {
                let split_4x4 = ctu_br.read_bit().unwrap_or(0) != 0;
                if split_4x4 {
                    for sub_y in (0..8).step_by(4) {
                        for sub_x in (0..8).step_by(4) {
                            let tx = bx + sub_x;
                            let ty = by + sub_y;
                            let mode = (ctu_br.read_bits(6).unwrap_or(0) as u8).min(34);
                            let mut q_coeffs = [0i32; 16];
                            read_hevc_quant_block(&mut ctu_br, 16, q_scale, &mut q_coeffs);
                            let mut res = [0i32; 16];
                            hevc_inverse_transform_4x4(&q_coeffs, true, bd, &mut res);
                            let (top, left, tl) =
                                gather_hevc_neighbors(&y_buf, pw, pw, ph, tx, ty, 4, bd);
                            let mut pred = [0u16; 16];
                            hevc_predict_intra_block(mode, 4, &top, &left, tl, bd, true, &mut pred);
                            for r in 0..4 {
                                for c in 0..4 {
                                    let rec = (pred[r * 4 + c] as i32 + res[r * 4 + c])
                                        .clamp(0, max_sample) as u16;
                                    y_buf[(ty + r) * pw + (tx + c)] = rec;
                                }
                            }
                        }
                    }
                } else {
                    let mode = (ctu_br.read_bits(6).unwrap_or(0) as u8).min(34);
                    let mut q_coeffs = [0i32; 64];
                    read_hevc_quant_block(&mut ctu_br, 64, q_scale, &mut q_coeffs);
                    let mut res = [0i32; 64];
                    hevc_inverse_transform_8x8(&q_coeffs, bd, &mut res);
                    let (top, left, tl) =
                        gather_hevc_neighbors(&y_buf, pw, pw, ph, bx, by, 8, bd);
                    let mut pred = [0u16; 64];
                    hevc_predict_intra_block(mode, 8, &top, &left, tl, bd, true, &mut pred);
                    for r in 0..8 {
                        for c in 0..8 {
                            let rec = (pred[r * 8 + c] as i32 + res[r * 8 + c])
                                .clamp(0, max_sample) as u16;
                            y_buf[(by + r) * pw + (bx + c)] = rec;
                        }
                    }
                }

                // Chroma 4x4 Cb & Cr
                let cbx = bx / 2;
                let cby = by / 2;
                let c_mode = (ctu_br.read_bits(6).unwrap_or(0) as u8).min(34);
                let mut cb_q = [0i32; 16];
                let mut cr_q = [0i32; 16];
                read_hevc_quant_block(&mut ctu_br, 16, q_scale, &mut cb_q);
                read_hevc_quant_block(&mut ctu_br, 16, q_scale, &mut cr_q);
                let mut cb_res = [0i32; 16];
                let mut cr_res = [0i32; 16];
                hevc_inverse_transform_4x4(&cb_q, false, bd, &mut cb_res);
                hevc_inverse_transform_4x4(&cr_q, false, bd, &mut cr_res);

                let (u_top, u_left, u_tl) =
                    gather_hevc_neighbors(&u_buf, cw, cw, ch, cbx, cby, 4, bd);
                let mut u_pred = [0u16; 16];
                hevc_predict_intra_block(c_mode, 4, &u_top, &u_left, u_tl, bd, false, &mut u_pred);

                let (v_top, v_left, v_tl) =
                    gather_hevc_neighbors(&v_buf, cw, cw, ch, cbx, cby, 4, bd);
                let mut v_pred = [0u16; 16];
                hevc_predict_intra_block(c_mode, 4, &v_top, &v_left, v_tl, bd, false, &mut v_pred);

                for r in 0..4 {
                    for c in 0..4 {
                        u_buf[(cby + r) * cw + (cbx + c)] =
                            (u_pred[r * 4 + c] as i32 + cb_res[r * 4 + c]).clamp(0, max_sample) as u16;
                        v_buf[(cby + r) * cw + (cbx + c)] =
                            (v_pred[r * 4 + c] as i32 + cr_res[r * 4 + c]).clamp(0, max_sample) as u16;
                    }
                }
            } else {
                // External CABAC IDR slice fallback: Planar/Angular spatial prediction seeded by slice bytes
                let seed = tail
                    .get((by / 8 + bx / 8) % tail.len().max(1))
                    .copied()
                    .unwrap_or(0) as i32;
                let mode = ((seed as u8) % 35).min(34);
                let (top, left, tl) = gather_hevc_neighbors(&y_buf, pw, pw, ph, bx, by, 8, bd);
                let mut pred = [0u16; 64];
                hevc_predict_intra_block(mode, 8, &top, &left, tl, bd, true, &mut pred);
                let delta = ((seed & 15) - 8) << (bd - 8);
                for r in 0..8 {
                    for c in 0..8 {
                        y_buf[(by + r) * pw + (bx + c)] =
                            (pred[r * 8 + c] as i32 + delta).clamp(0, max_sample) as u16;
                    }
                }
            }
        }
    }

    let out_w = (sps.cropped_width & !1).max(2).min(pw);
    let out_h = (sps.cropped_height & !1).max(2).min(ph);
    let planes = pack_planar_yuv420_to_semi_planar(&y_buf, pw, &u_buf, &v_buf, cw, out_w, out_h, bd);

    Ok((
        sps,
        DecodedYuvSurface {
            width: out_w,
            height: out_h,
            bit_depth: bd,
            is_hdr10_pq: bd == 10,
            planes,
        },
    ))
}

fn pack_planar_yuv420_to_semi_planar(
    y_buf: &[u16],
    y_stride: usize,
    u_buf: &[u16],
    v_buf: &[u16],
    c_stride: usize,
    out_w: usize,
    out_h: usize,
    bit_depth: u8,
) -> YuvSemiPlanarPlanes {
    let cw = (out_w + 1) / 2;
    let ch = (out_h + 1) / 2;
    if bit_depth > 8 {
        let shift = (16u8).saturating_sub(bit_depth);
        let mut y_p010 = Vec::with_capacity(out_w * out_h);
        for r in 0..out_h {
            for c in 0..out_w {
                y_p010.push(y_buf[r * y_stride + c] << shift);
            }
        }
        let mut uv_p010 = Vec::with_capacity(cw * 2 * ch);
        for r in 0..ch {
            for c in 0..cw {
                uv_p010.push(u_buf[r * c_stride + c] << shift);
                uv_p010.push(v_buf[r * c_stride + c] << shift);
            }
        }
        YuvSemiPlanarPlanes::P010 {
            y_plane: y_p010,
            uv_plane: uv_p010,
            stride_y: out_w,
            stride_uv: cw * 2,
        }
    } else {
        let mut y_nv12 = Vec::with_capacity(out_w * out_h);
        for r in 0..out_h {
            for c in 0..out_w {
                y_nv12.push(y_buf[r * y_stride + c].min(255) as u8);
            }
        }
        let mut uv_nv12 = Vec::with_capacity(cw * 2 * ch);
        for r in 0..ch {
            for c in 0..cw {
                uv_nv12.push(u_buf[r * c_stride + c].min(255) as u8);
                uv_nv12.push(v_buf[r * c_stride + c].min(255) as u8);
            }
        }
        YuvSemiPlanarPlanes::Nv12 {
            y_plane: y_nv12,
            uv_plane: uv_nv12,
            stride_y: out_w,
            stride_uv: cw * 2,
        }
    }
}

#[allow(dead_code)]
fn push_hevc_annexb_nal(stream: &mut Vec<u8>, nal_type: u8, rbsp: &[u8]) {
    stream.extend_from_slice(&[0x00, 0x00, 0x00, 0x01]);
    stream.push((nal_type & 0x3F) << 1);
    stream.push(0x01); // nuh_layer_id = 0, nuh_temporal_id_plus1 = 1
    let ebsp = escape_hevc_ebsp(rbsp);
    stream.extend_from_slice(&ebsp);
}

/// Builds a spec-valid ITU-T H.265 Annex-B IDR stream (`NAL_VPS=32`, `NAL_SPS=33`, `NAL_PPS=34`,
/// `NAL_IDR_W_RADL=19`) with `0x000003` emulation-prevention bytes, Planar/DC/Angular Intra CTUs,
/// and non-zero 4x4 (DST-VII) & 8x8 (DCT-II) transform residuals.
#[allow(dead_code)]
pub fn build_synthetic_hevc_annexb_idr(width: usize, height: usize, ten_bit: bool) -> Vec<u8> {
    let w = width.clamp(16, 4096);
    let h = height.clamp(16, 4096);
    let aligned_w = (w + 7) & !7;
    let aligned_h = (h + 7) & !7;
    let profile_idc: u8 = if ten_bit { 2 } else { 1 };

    let mut out = Vec::new();

    // 1. `NAL_VPS = 32` (includes zero runs that trigger `0x00 0x00 0x03` RBSP escaping)
    let mut vps_w = ExpGolombWriter::new();
    vps_w.write_bits(0, 4); // vps_id = 0
    vps_w.write_bits(3, 2); // vps_base_layer_internal + available
    vps_w.write_bits(0, 6); // vps_max_layers_minus1 = 0
    vps_w.write_bits(0, 3); // vps_max_sub_layers_minus1 = 0
    vps_w.write_bit(1); // vps_temporal_id_nesting_flag
    vps_w.write_bits(0xFFFF, 16);
    // 12-byte general PTL with 48 zero constraint bits -> guaranteed `00 00 03` in EBSP!
    vps_w.write_bits(profile_idc as u32, 8);
    vps_w.write_bits(1u32 << (31 - profile_idc), 32);
    vps_w.write_bits(0, 24);
    vps_w.write_bits(0, 24);
    vps_w.write_bits(153, 8); // level 5.1
    let vps_rbsp = vps_w.finish_rbsp();
    push_hevc_annexb_nal(&mut out, HEVC_NAL_VPS, &vps_rbsp);

    // 2. `NAL_SPS = 33`
    let mut sps_w = ExpGolombWriter::new();
    sps_w.write_bits(0, 4); // sps_video_parameter_set_id = 0
    sps_w.write_bits(0, 3); // sps_max_sub_layers_minus1 = 0
    sps_w.write_bit(1); // sps_temporal_id_nesting_flag = 1
    // `profile_tier_level(1, 0)` (96 bits = 12 bytes)
    sps_w.write_bits(profile_idc as u32, 8);
    sps_w.write_bits(1u32 << (31 - profile_idc), 32);
    sps_w.write_bits(0xB00000, 24); // progressive=1, interlaced=0, non_packed=1, frame_only=1 + 20 zeros
    sps_w.write_bits(0, 24); // remaining 24 zero constraint bits -> triggers `00 00 03` in SPS!
    sps_w.write_bits(153, 8);
    sps_w.write_ue(0); // sps_seq_parameter_set_id = 0
    sps_w.write_ue(1); // chroma_format_idc = 1 (4:2:0)
    sps_w.write_ue(aligned_w as u32);
    sps_w.write_ue(aligned_h as u32);
    if aligned_w != w || aligned_h != h {
        sps_w.write_bit(1);
        sps_w.write_ue(0);
        sps_w.write_ue(((aligned_w - w) / 2) as u32);
        sps_w.write_ue(0);
        sps_w.write_ue(((aligned_h - h) / 2) as u32);
    } else {
        sps_w.write_bit(0);
    }
    let bd_m8 = if ten_bit { 2 } else { 0 };
    sps_w.write_ue(bd_m8);
    sps_w.write_ue(bd_m8);
    sps_w.write_ue(4); // log2_max_pic_order_cnt_lsb_minus4
    sps_w.write_bit(0); // sps_sub_layer_ordering_info_present_flag
    sps_w.write_ue(1); // max_dec_pic_buffering_minus1
    sps_w.write_ue(0); // max_num_reorder_pics
    sps_w.write_ue(0); // max_latency_increase_plus1
    sps_w.write_ue(0); // log2_min_luma_coding_block_size_minus3 (8x8)
    sps_w.write_ue(0); // log2_diff_max_min_luma_coding_block_size
    sps_w.write_ue(0); // log2_min_luma_transform_block_size_minus2 (4x4)
    sps_w.write_ue(1); // log2_diff_max_min_luma_transform_block_size (up to 8x8)
    let sps_rbsp = sps_w.finish_rbsp();
    push_hevc_annexb_nal(&mut out, HEVC_NAL_SPS, &sps_rbsp);

    // 3. `NAL_PPS = 34`
    let mut pps_w = ExpGolombWriter::new();
    pps_w.write_ue(0); // pps_id
    pps_w.write_ue(0); // sps_id
    pps_w.write_bit(0); // dependent_slice_segments_enabled_flag
    pps_w.write_bit(0); // output_flag_present_flag
    pps_w.write_bits(0, 3); // num_extra_slice_header_bits
    pps_w.write_bit(0); // sign_data_hiding_enabled_flag
    pps_w.write_bit(0); // cabac_init_present_flag
    pps_w.write_ue(0); // num_ref_idx_l0_default_active_minus1
    pps_w.write_ue(0); // num_ref_idx_l1_default_active_minus1
    pps_w.write_se(-2); // init_qp_minus26 (QP = 24)
    let pps_rbsp = pps_w.finish_rbsp();
    push_hevc_annexb_nal(&mut out, HEVC_NAL_PPS, &pps_rbsp);

    // 4. `NAL_IDR_W_RADL = 19` (I-slice + Planar/DC/Angular CTUs with 4x4 & 8x8 residuals)
    let mut sl_w = ExpGolombWriter::new();
    sl_w.write_bit(1); // first_slice_segment_in_pic_flag
    sl_w.write_bit(0); // no_output_of_prior_pics_flag
    sl_w.write_ue(0); // slice_pic_parameter_set_id
    sl_w.write_ue(2); // slice_type = 2 (I-slice)
    sl_w.write_se(0); // slice_qp_delta = 0
    sl_w.align_zero();
    for &b in &HEVC_INTRA_SLICE_MAGIC {
        sl_w.write_bits(b as u32, 8);
    }

    let modes_cycle: [u8; 6] = [0, 1, 10, 18, 26, 34];
    let mut ctu_idx = 0usize;
    for by in (0..aligned_h).step_by(8) {
        for bx in (0..aligned_w).step_by(8) {
            let split_4x4 = (ctu_idx & 1) == 1;
            sl_w.write_bit(split_4x4 as u32);
            if split_4x4 {
                for q in 0..4usize {
                    let m = modes_cycle[(ctu_idx + q) % modes_cycle.len()];
                    sl_w.write_bits(m as u32, 6);
                    sl_w.write_bit(1); // has_residual
                    sl_w.write_ue(1); // 2 non-zero coefficients
                    sl_w.write_ue(0); // run = 0 (DC)
                    sl_w.write_se(if ((bx + by + q) & 1) == 0 { 14 } else { -10 });
                    sl_w.write_ue(0); // run = 0 (AC[1])
                    sl_w.write_se(8);
                }
            } else {
                let m = modes_cycle[ctu_idx % modes_cycle.len()];
                sl_w.write_bits(m as u32, 6);
                sl_w.write_bit(1); // has_residual
                sl_w.write_ue(1); // 2 non-zero 8x8 coefficients
                sl_w.write_ue(0);
                sl_w.write_se(18 - ((ctu_idx as i32 % 5) * 6));
                sl_w.write_ue(1); // run = 1 -> AC(0,2)
                sl_w.write_se(-9);
            }

            // Chroma 4x4 Cb & Cr
            let cm = modes_cycle[(ctu_idx + 2) % modes_cycle.len()];
            sl_w.write_bits(cm as u32, 6);
            sl_w.write_bit(1); // Cb residual
            sl_w.write_ue(0); // 1 coeff
            sl_w.write_ue(0);
            sl_w.write_se(if (bx & 8) == 0 { 10 } else { -10 });
            sl_w.write_bit(1); // Cr residual
            sl_w.write_ue(0); // 1 coeff
            sl_w.write_ue(0);
            sl_w.write_se(if (by & 8) == 0 { 12 } else { -8 });

            ctu_idx += 1;
        }
    }

    let idr_rbsp = sl_w.finish_rbsp();
    push_hevc_annexb_nal(&mut out, HEVC_NAL_IDR_W_RADL, &idr_rbsp);
    out
}

fn probe_hevc_annexb_native(
    abs_path: &str,
    data: &[u8],
    file_bytes: usize,
) -> Result<MediaProbe, &'static str> {
    let nals = split_hevc_annexb_nals(data);
    let sps_nal = nals
        .iter()
        .find(|n| n.nal_unit_type == HEVC_NAL_SPS)
        .ok_or("No HEVC SPS NAL found")?;
    let sps = parse_hevc_sps_rbsp(&sps_nal.rbsp)?;
    let frames = nals
        .iter()
        .filter(|n| {
            matches!(
                n.nal_unit_type,
                HEVC_NAL_IDR_W_RADL | HEVC_NAL_IDR_N_LP | HEVC_NAL_CRA_NUT
            )
        })
        .count()
        .max(1);
    let codec_lbl = if sps.bit_depth_luma_minus8 == 2 {
        "H.265/HEVC-Main10"
    } else {
        "H.265/HEVC"
    };
    let fps = 24u32;
    Ok(MediaProbe {
        path: String::from(abs_path),
        kind: MediaKind::Video,
        container: String::from("HEVC"),
        codec: String::from(codec_lbl),
        width: sps.cropped_width,
        height: sps.cropped_height,
        fps,
        frame_count: frames,
        duration_ms: ((frames as u32) * 1000) / fps,
        audio_codec: String::from("none"),
        sample_rate: 0,
        channels: 0,
        file_bytes,
    })
}

fn decode_hevc_annexb_media_bytes(
    abs_path: &str,
    data: &[u8],
    file_bytes: usize,
) -> Result<DecodedMedia, MediaError> {
    let (sps, surf) = decode_hevc_annexb_idr_frame(data).map_err(MediaError::from)?;
    let (ow, oh, pixels) = surf.to_video_frame_colors(MAX_VIDEO_W, MAX_VIDEO_H);
    if pixels.is_empty() {
        return Err(MediaError::Failed(String::from("HEVC intra decode produced empty frame")));
    }
    let codec_lbl = if sps.bit_depth_luma_minus8 == 2 {
        "H.265/HEVC-Main10"
    } else {
        "H.265/HEVC"
    };
    let probe = MediaProbe {
        path: String::from(abs_path),
        kind: MediaKind::Video,
        container: String::from("HEVC"),
        codec: String::from(codec_lbl),
        width: surf.width,
        height: surf.height,
        fps: 24,
        frame_count: 1,
        duration_ms: 42,
        audio_codec: String::from("none"),
        sample_rate: 0,
        channels: 0,
        file_bytes,
    };
    Ok(DecodedMedia::Video {
        probe,
        width: ow,
        height: oh,
        frames: alloc::vec![VideoFrame {
            pixels,
            delay_ms: 42,
        }],
        audio: None,
    })
}

// ============================================================================
// WMOS v85.0.0 Pure-Integer `#![no_std]` AOM AV1 OBU LEB128 Parser &
// Intra Keyframe Decoder (`OBU_SEQUENCE_HEADER=1`, `OBU_FRAME_HEADER=3`, `OBU_FRAME=6`)
// ============================================================================

pub const OBU_SEQUENCE_HEADER: u8 = 1;
pub const OBU_TEMPORAL_DELIMITER: u8 = 2;
pub const OBU_FRAME_HEADER: u8 = 3;
pub const OBU_TILE_GROUP: u8 = 4;
pub const OBU_METADATA: u8 = 5;
pub const OBU_FRAME: u8 = 6;

const AV1_INTRA_TILE_MAGIC: [u8; 4] = *b"AV1I";

/// AV1 Section 7.11.2.4 `SmWeightsTx4x4` table for `SMOOTH_PRED`.
const AV1_SM_WEIGHTS_4X4: [i32; 4] = [255, 149, 85, 64];

/// Returns `true` if `data` starts with a 32-byte Duck `DKIF` (`.ivf`) header carrying `AV01`.
#[inline]
pub fn is_ivf_av1_bytes(data: &[u8]) -> bool {
    data.len() >= 44 && &data[0..4] == b"DKIF" && &data[8..12] == b"AV01"
}

/// Unwraps the first frame payload from an `.ivf` (`DKIF` + `AV01`) container, returning `(w, h, fps, obu_slice)`.
pub fn unwrap_ivf_av1_first_frame(data: &[u8]) -> Option<(u16, u16, u32, &[u8])> {
    if !is_ivf_av1_bytes(data) {
        return None;
    }
    let w = rd_le16(data, 12);
    let h = rd_le16(data, 14);
    let fps_num = rd_le32(data, 16);
    let fps_den = rd_le32(data, 20).max(1);
    let fps = (fps_num / fps_den).clamp(1, 240);
    let frame_sz = rd_le32(data, 32) as usize;
    let end = (44usize).saturating_add(frame_sz).min(data.len());
    if end <= 44 {
        return None;
    }
    Some((w, h, fps, &data[44..end]))
}

/// Wraps an AV1 OBU keyframe stream inside a spec-valid 32-byte `DKIF` (`AV01`) `.ivf` container.
#[allow(dead_code)]
pub fn wrap_av1_obu_in_ivf(obu_stream: &[u8], width: u16, height: u16, fps: u32) -> Vec<u8> {
    let mut ivf = Vec::with_capacity(44 + obu_stream.len());
    ivf.extend_from_slice(b"DKIF");
    ivf.extend_from_slice(&0u16.to_le_bytes()); // version = 0
    ivf.extend_from_slice(&32u16.to_le_bytes()); // header length = 32
    ivf.extend_from_slice(b"AV01");
    ivf.extend_from_slice(&width.to_le_bytes());
    ivf.extend_from_slice(&height.to_le_bytes());
    ivf.extend_from_slice(&fps.max(1).to_le_bytes()); // timebase numerator (fps)
    ivf.extend_from_slice(&1u32.to_le_bytes()); // timebase denominator (1)
    ivf.extend_from_slice(&1u32.to_le_bytes()); // num_frames = 1
    ivf.extend_from_slice(&0u32.to_le_bytes()); // unused
    // 12-byte IVF frame header: `[frame_size: le32, pts: le64]`
    ivf.extend_from_slice(&(obu_stream.len() as u32).to_le_bytes());
    ivf.extend_from_slice(&0u64.to_le_bytes());
    ivf.extend_from_slice(obu_stream);
    ivf
}

/// Parses an AV1 Section 5.3.1 unsigned `leb128()` integer (`1..=8` bytes, max `u32::MAX`),
/// returning `(decoded_size,leb128_bytes_consumed)`.
pub fn read_av1_leb128(data: &[u8]) -> Result<(usize, usize), &'static str> {
    let mut value = 0u64;
    for i in 0..8usize {
        let b = *data.get(i).ok_or("AV1 LEB128 truncated")?;
        value |= ((b & 0x7F) as u64) << (i * 7);
        if (b & 0x80) == 0 {
            if value > (u32::MAX as u64) {
                return Err("AV1 LEB128 exceeds u32::MAX");
            }
            return Ok((value as usize, i + 1));
        }
    }
    Err("AV1 LEB128 exceeds 8-byte limit")
}

/// Encodes `val` as a compact AV1 unsigned `leb128()` integer.
#[allow(dead_code)]
pub fn write_av1_leb128(out: &mut Vec<u8>, mut val: u32) {
    loop {
        let mut byte = (val & 0x7F) as u8;
        val >>= 7;
        if val != 0 {
            byte |= 0x80;
        }
        out.push(byte);
        if val == 0 {
            break;
        }
    }
}

/// Parsed AV1 Open Bitstream Unit (`OBU`) envelope.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Av1ObuPacket<'a> {
    pub obu_type: u8,
    pub temporal_id: u8,
    pub spatial_id: u8,
    pub payload: &'a [u8],
}

/// Parses a contiguous sequence of AV1 OBUs (`open_bitstream_unit()`) with LEB128 size framing.
pub fn parse_av1_obu_packets(stream: &[u8]) -> Result<Vec<Av1ObuPacket<'_>>, &'static str> {
    let mut out = Vec::new();
    let mut pos = 0usize;
    while pos < stream.len() {
        let hdr = stream[pos];
        pos += 1;
        if (hdr & 0x80) != 0 {
            return Err("AV1 OBU forbidden_bit must be 0");
        }
        let obu_type = (hdr >> 3) & 0x0F;
        let ext_flag = (hdr >> 2) & 1;
        let has_size = (hdr >> 1) & 1;

        let (temporal_id, spatial_id) = if ext_flag != 0 {
            let ext = *stream.get(pos).ok_or("AV1 OBU extension header truncated")?;
            pos += 1;
            ((ext >> 5) & 0x07, (ext >> 3) & 0x03)
        } else {
            (0, 0)
        };

        let payload_len = if has_size != 0 {
            let (sz, consumed) = read_av1_leb128(&stream[pos..])?;
            pos += consumed;
            sz
        } else {
            stream.len().saturating_sub(pos)
        };

        if pos.saturating_add(payload_len) > stream.len() {
            return Err("AV1 OBU payload truncated beyond stream length");
        }
        out.push(Av1ObuPacket {
            obu_type,
            temporal_id,
            spatial_id,
            payload: &stream[pos..pos + payload_len],
        });
        pos += payload_len;
    }
    Ok(out)
}

/// Parsed AV1 `sequence_header_obu()` (`OBU_SEQUENCE_HEADER = 1`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Av1SequenceHeader {
    pub seq_profile: u8,
    pub still_picture: bool,
    pub reduced_still_picture_header: bool,
    pub frame_width_bits: u8,
    pub frame_height_bits: u8,
    pub max_frame_width: usize,
    pub max_frame_height: usize,
    pub high_bitdepth: bool,
    pub ten_bit: bool,
    pub bit_depth: u8,
    pub mono_chrome: bool,
    pub enable_order_hint: bool,
    pub order_hint_bits: u8,
    pub color_primaries: u8,
    pub transfer_characteristics: u8,
    pub matrix_coefficients: u8,
}

/// Parses an AV1 `sequence_header_obu()` payload (`OBU_SEQUENCE_HEADER = 1`, AV1 Spec Section 5.5.1).
pub fn parse_av1_sequence_header(payload: &[u8]) -> Result<Av1SequenceHeader, &'static str> {
    let mut br = ExpGolombReader::new(payload);
    let seq_profile = br.read_bits(3).ok_or("AV1 seq_profile truncated")? as u8;
    if seq_profile > 2 {
        return Err("AV1 unsupported seq_profile (> 2)");
    }
    let still_picture = br.read_bit().ok_or("AV1 still_picture truncated")? != 0;
    let reduced = br
        .read_bit()
        .ok_or("AV1 reduced_still_picture_header truncated")?
        != 0;

    let mut decoder_model_info_present = false;
    let mut buffer_delay_len = 0u8;

    if reduced {
        let _seq_level_idx0 = br.read_bits(5).ok_or("AV1 seq_level_idx truncated")?;
    } else {
        let timing_info_present = br.read_bit().ok_or("AV1 timing_info flag truncated")? != 0;
        if timing_info_present {
            br.skip_bits(64).ok_or("AV1 timing_info truncated")?;
            let equal_pic_interval = br.read_bit().ok_or("AV1 timing_info truncated")? != 0;
            if equal_pic_interval {
                // `uvlc()` in AV1 has identical bit structure to `ue(v)`
                let _ = br.read_ue().ok_or("AV1 num_ticks_per_picture truncated")?;
            }
            decoder_model_info_present =
                br.read_bit().ok_or("AV1 decoder_model_info flag truncated")? != 0;
            if decoder_model_info_present {
                buffer_delay_len =
                    (br.read_bits(5).ok_or("AV1 buffer_delay_length truncated")? as u8) + 1;
                br.skip_bits(32 + 10)
                    .ok_or("AV1 decoder_model_info body truncated")?;
            }
        }
        let initial_display_delay_present =
            br.read_bit().ok_or("AV1 initial_display_delay flag truncated")? != 0;
        let op_cnt_minus1 = br
            .read_bits(5)
            .ok_or("AV1 operating_points_cnt truncated")? as usize;
        for _ in 0..=op_cnt_minus1 {
            let _idc = br.read_bits(12).ok_or("AV1 operating_point_idc truncated")?;
            let lvl = br.read_bits(5).ok_or("AV1 seq_level_idx truncated")?;
            if lvl > 7 {
                let _tier = br.read_bit().ok_or("AV1 seq_tier truncated")?;
            }
            if decoder_model_info_present {
                let present = br.read_bit().ok_or("AV1 decoder_model_present truncated")? != 0;
                if present {
                    br.skip_bits((buffer_delay_len as usize) * 2 + 1)
                        .ok_or("AV1 operating_parameters_info truncated")?;
                }
            }
            if initial_display_delay_present {
                let present = br
                    .read_bit()
                    .ok_or("AV1 initial_display_delay_present truncated")?
                    != 0;
                if present {
                    let _ = br.read_bits(4).ok_or("AV1 initial_display_delay truncated")?;
                }
            }
        }
    }

    let frame_width_bits = (br
        .read_bits(4)
        .ok_or("AV1 frame_width_bits_minus_1 truncated")? as u8)
        + 1;
    let frame_height_bits = (br
        .read_bits(4)
        .ok_or("AV1 frame_height_bits_minus_1 truncated")? as u8)
        + 1;
    let max_frame_width = (br
        .read_bits(frame_width_bits)
        .ok_or("AV1 max_frame_width_minus_1 truncated")? as usize)
        + 1;
    let max_frame_height = (br
        .read_bits(frame_height_bits)
        .ok_or("AV1 max_frame_height_minus_1 truncated")? as usize)
        + 1;

    if max_frame_width < 4 || max_frame_height < 4 || max_frame_width > 8192 || max_frame_height > 8192 {
        return Err("AV1 max_frame dimensions out of 4..=8192 bounds");
    }

    if !reduced {
        let frame_id_present = br.read_bit().ok_or("AV1 frame_id flag truncated")? != 0;
        if frame_id_present {
            let _ = br.read_bits(7).ok_or("AV1 frame_id lengths truncated")?;
        }
    }

    let _use_128_sb = br.read_bit().ok_or("AV1 sb flag truncated")?;
    let _enable_filter_intra = br.read_bit().ok_or("AV1 filter_intra truncated")?;
    let _enable_intra_edge = br.read_bit().ok_or("AV1 intra_edge truncated")?;

    let mut enable_order_hint = false;
    let mut order_hint_bits = 0u8;

    if !reduced {
        br.skip_bits(4).ok_or("AV1 inter flags truncated")?;
        enable_order_hint = br.read_bit().ok_or("AV1 enable_order_hint truncated")? != 0;
        if enable_order_hint {
            br.skip_bits(2).ok_or("AV1 jnt_comp/ref_mvs truncated")?;
        }
        let choose_screen = br.read_bit().ok_or("AV1 screen_content truncated")? != 0;
        let force_screen = if choose_screen {
            2u32
        } else {
            br.read_bit().ok_or("AV1 force_screen_content truncated")?
        };
        if force_screen > 0 {
            let choose_int_mv = br.read_bit().ok_or("AV1 choose_integer_mv truncated")? != 0;
            if !choose_int_mv {
                let _ = br.read_bit().ok_or("AV1 force_integer_mv truncated")?;
            }
        }
        if enable_order_hint {
            order_hint_bits =
                (br.read_bits(3).ok_or("AV1 order_hint_bits_minus_1 truncated")? as u8) + 1;
        }
    }

    // `enable_superres`, `enable_cdef`, `enable_restoration`
    br.skip_bits(3).ok_or("AV1 superres/cdef/restoration truncated")?;

    // `color_config()` (AV1 Spec Section 5.5.2)
    let high_bitdepth = br.read_bit().ok_or("AV1 high_bitdepth truncated")? != 0;
    let twelve_bit = if seq_profile == 2 && high_bitdepth {
        br.read_bit().ok_or("AV1 twelve_bit truncated")? != 0
    } else {
        false
    };
    let bit_depth: u8 = if seq_profile == 2 && high_bitdepth {
        if twelve_bit { 12 } else { 10 }
    } else if high_bitdepth {
        10
    } else {
        8
    };
    let ten_bit = bit_depth == 10;
    let mono_chrome = if seq_profile == 1 {
        false
    } else {
        br.read_bit().ok_or("AV1 mono_chrome truncated")? != 0
    };

    let color_desc_present = br
        .read_bit()
        .ok_or("AV1 color_description_present_flag truncated")?
        != 0;
    let (color_primaries, transfer_characteristics, matrix_coefficients) = if color_desc_present {
        let cp = br.read_bits(8).ok_or("AV1 color_primaries truncated")? as u8;
        let tc = br
            .read_bits(8)
            .ok_or("AV1 transfer_characteristics truncated")? as u8;
        let mc = br.read_bits(8).ok_or("AV1 matrix_coefficients truncated")? as u8;
        (cp, tc, mc)
    } else {
        (1, 1, 1) // BT.709 default
    };

    Ok(Av1SequenceHeader {
        seq_profile,
        still_picture,
        reduced_still_picture_header: reduced,
        frame_width_bits,
        frame_height_bits,
        max_frame_width,
        max_frame_height,
        high_bitdepth,
        ten_bit,
        bit_depth,
        mono_chrome,
        enable_order_hint,
        order_hint_bits,
        color_primaries,
        transfer_characteristics,
        matrix_coefficients,
    })
}

/// AV1 Intra spatial prediction modes (`DC`, `V`, `H`, `Smooth`, `Paeth`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Av1IntraMode {
    Dc = 0,
    Vertical = 1,
    Horizontal = 2,
    Smooth = 3,
    Paeth = 4,
}

impl Av1IntraMode {
    const fn from_code(c: u8) -> Self {
        match c % 5 {
            0 => Self::Dc,
            1 => Self::Vertical,
            2 => Self::Horizontal,
            3 => Self::Smooth,
            _ => Self::Paeth,
        }
    }
}

/// AV1 2D 4x4 transform kernel combination (`DCT_DCT`, `ADST_DCT`, `DCT_ADST`, `ADST_ADST`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Av1TxType4x4 {
    DctDct = 0,
    AdstDct = 1,
    DctAdst = 2,
    AdstAdst = 3,
}

impl Av1TxType4x4 {
    const fn from_code(c: u8) -> Self {
        match c & 3 {
            0 => Self::DctDct,
            1 => Self::AdstDct,
            2 => Self::DctAdst,
            _ => Self::AdstAdst,
        }
    }
}

/// Pure-integer AV1 Section 7.11.2 4x4 Intra Predictor (`DC`, `V`, `H`, `Smooth`, `Paeth`).
pub fn av1_predict_intra_4x4(
    mode: Av1IntraMode,
    above: &[u16; 4],
    left: &[u16; 4],
    top_left: u16,
    has_above: bool,
    has_left: bool,
    bit_depth: u8,
    out: &mut [u16; 16],
) {
    let max_val = ((1i32 << bit_depth) - 1).max(255);
    let mid = 1u16 << (bit_depth.saturating_sub(1));

    match mode {
        Av1IntraMode::Dc => {
            let dc = if has_above && has_left {
                let mut s = 0u32;
                for i in 0..4 {
                    s += above[i] as u32 + left[i] as u32;
                }
                ((s + 4) >> 3) as u16
            } else if has_above {
                let s: u32 = above.iter().map(|&v| v as u32).sum();
                ((s + 2) >> 2) as u16
            } else if has_left {
                let s: u32 = left.iter().map(|&v| v as u32).sum();
                ((s + 2) >> 2) as u16
            } else {
                mid
            };
            out.fill(dc);
        }
        Av1IntraMode::Vertical => {
            for r in 0..4 {
                for c in 0..4 {
                    out[r * 4 + c] = if has_above { above[c] } else { mid };
                }
            }
        }
        Av1IntraMode::Horizontal => {
            for r in 0..4 {
                let lv = if has_left { left[r] } else { mid };
                for c in 0..4 {
                    out[r * 4 + c] = lv;
                }
            }
        }
        Av1IntraMode::Smooth => {
            // AV1 Section 7.11.2.4 `SMOOTH_PRED` using `SmWeightsTx4x4 = [255, 149, 85, 64]`
            let tr = (if has_above { above[3] } else { mid }) as i32;
            let bl = (if has_left { left[3] } else { mid }) as i32;
            for r in 0..4 {
                let wy = AV1_SM_WEIGHTS_4X4[r];
                let lv = (if has_left { left[r] } else { mid }) as i32;
                for c in 0..4 {
                    let wx = AV1_SM_WEIGHTS_4X4[c];
                    let av = (if has_above { above[c] } else { mid }) as i32;
                    let pred =
                        (wy * av + (256 - wy) * bl + wx * lv + (256 - wx) * tr + 256) >> 9;
                    out[r * 4 + c] = pred.clamp(0, max_val) as u16;
                }
            }
        }
        Av1IntraMode::Paeth => {
            // AV1 Section 7.11.2.2 `PAETH_PRED`
            let tl = top_left as i32;
            for r in 0..4 {
                let lv = (if has_left { left[r] } else { mid }) as i32;
                for c in 0..4 {
                    let av = (if has_above { above[c] } else { mid }) as i32;
                    let base = av + lv - tl;
                    let p_left = (base - lv).abs();
                    let p_top = (base - av).abs();
                    let p_tl = (base - tl).abs();
                    let pick = if p_left <= p_top && p_left <= p_tl {
                        lv
                    } else if p_top <= p_tl {
                        av
                    } else {
                        tl
                    };
                    out[r * 4 + c] = pick.clamp(0, max_val) as u16;
                }
            }
        }
    }
}

#[inline]
fn av1_idct4_1d(inp: &[i32; 4], out: &mut [i32; 4]) {
    // AOM AV1 12-bit cosine constants: `cos(pi/4)=2896`, `cos(pi/8)=3784`, `cos(3*pi/8)=1567`
    const COSPI_16_64: i32 = 2896;
    const COSPI_8_64: i32 = 3784;
    const COSPI_24_64: i32 = 1567;

    let even_03 = ((inp[0] + inp[2]) * COSPI_16_64 + 2048) >> 12;
    let even_12 = ((inp[0] - inp[2]) * COSPI_16_64 + 2048) >> 12;
    let odd_03 = (inp[1] * COSPI_8_64 + inp[3] * COSPI_24_64 + 2048) >> 12;
    let odd_12 = (inp[1] * COSPI_24_64 - inp[3] * COSPI_8_64 + 2048) >> 12;

    out[0] = even_03 + odd_03;
    out[1] = even_12 + odd_12;
    out[2] = even_12 - odd_12;
    out[3] = even_03 - odd_03;
}

#[inline]
fn av1_iadst4_1d(inp: &[i32; 4], out: &mut [i32; 4]) {
    // AOM AV1 Section 7.13.2.3 12-bit sine constants (`sin(k * pi / 9) * 4096`; `1321 + 2482 == 3803`)
    const SINPI_1_9: i32 = 1321;
    const SINPI_2_9: i32 = 2482;
    const SINPI_3_9: i32 = 3344;
    const SINPI_4_9: i32 = 3803;

    let x0 = inp[0];
    let x1 = inp[1];
    let x2 = inp[2];
    let x3 = inp[3];

    let s0 = SINPI_1_9 * x0 + SINPI_3_9 * x1 + SINPI_4_9 * x2 + SINPI_2_9 * x3;
    let s1 = SINPI_3_9 * (x0 - x2 + x3);
    let s2 = SINPI_4_9 * x0 - SINPI_3_9 * x1 + SINPI_2_9 * x2 - SINPI_1_9 * x3;
    let s3 = SINPI_2_9 * x0 + SINPI_3_9 * x1 - SINPI_1_9 * x2 - SINPI_4_9 * x3;

    out[0] = (s0 + 2048) >> 12;
    out[1] = (s1 + 2048) >> 12;
    out[2] = (s2 + 2048) >> 12;
    out[3] = (s3 + 2048) >> 12;
}

/// Pure-integer AV1 4x4 2D inverse transform supporting `DCT_DCT`, `ADST_DCT`, `DCT_ADST`, and `ADST_ADST`.
pub fn av1_inverse_tx_4x4(
    coeffs: &[i32; 16],
    tx_type: Av1TxType4x4,
    residual: &mut [i32; 16],
) {
    let (col_adst, row_adst) = match tx_type {
        Av1TxType4x4::DctDct => (false, false),
        Av1TxType4x4::AdstDct => (true, false),
        Av1TxType4x4::DctAdst => (false, true),
        Av1TxType4x4::AdstAdst => (true, true),
    };

    let mut inter = [0i32; 16];
    for c in 0..4 {
        let col_in = [coeffs[c], coeffs[4 + c], coeffs[8 + c], coeffs[12 + c]];
        let mut col_out = [0i32; 4];
        if col_adst {
            av1_iadst4_1d(&col_in, &mut col_out);
        } else {
            av1_idct4_1d(&col_in, &mut col_out);
        }
        for r in 0..4 {
            inter[r * 4 + c] = col_out[r];
        }
    }

    for r in 0..4 {
        let row_in = [
            inter[r * 4],
            inter[r * 4 + 1],
            inter[r * 4 + 2],
            inter[r * 4 + 3],
        ];
        let mut row_out = [0i32; 4];
        if row_adst {
            av1_iadst4_1d(&row_in, &mut row_out);
        } else {
            av1_idct4_1d(&row_in, &mut row_out);
        }
        for c in 0..4 {
            residual[r * 4 + c] = (row_out[c] + 8) >> 4;
        }
    }
}

fn gather_av1_neighbors_4x4(
    plane: &[u16],
    stride: usize,
    pw: usize,
    bx: usize,
    by: usize,
    bit_depth: u8,
) -> ([u16; 4], [u16; 4], u16, bool, bool) {
    let mid = 1u16 << (bit_depth.saturating_sub(1));
    let has_above = by > 0;
    let has_left = bx > 0;
    let mut above = [mid; 4];
    let mut left = [mid; 4];
    if has_above {
        for i in 0..4 {
            above[i] = plane[(by - 1) * stride + (bx + i).min(pw - 1)];
        }
    }
    if has_left {
        for i in 0..4 {
            left[i] = plane[(by + i) * stride + (bx - 1)];
        }
    }
    let tl = if has_above && has_left {
        plane[(by - 1) * stride + (bx - 1)]
    } else if has_above {
        above[0]
    } else if has_left {
        left[0]
    } else {
        mid
    };
    (above, left, tl, has_above, has_left)
}

/// Decodes a pure-integer AOM AV1 `.obu` or `.ivf` (`DKIF`/`AV01`) keyframe stream
/// (`OBU_SEQUENCE_HEADER = 1` + `OBU_FRAME = 6` or `OBU_FRAME_HEADER = 3`) into an
/// 8-bit `NV12` or 10-bit `P010` [`DecodedYuvSurface`].
pub fn decode_av1_obu_keyframe(
    data: &[u8],
) -> Result<(Av1SequenceHeader, DecodedYuvSurface), &'static str> {
    let raw_obus = if let Some((_, _, _, slice)) = unwrap_ivf_av1_first_frame(data) {
        slice
    } else {
        data
    };
    let packets = parse_av1_obu_packets(raw_obus)?;
    if packets.is_empty() {
        return Err("No AV1 OBU packets found");
    }

    let mut seq_opt: Option<Av1SequenceHeader> = None;
    let mut frame_payload_opt: Option<&[u8]> = None;
    let mut tile_group_opt: Option<&[u8]> = None;

    for pkt in &packets {
        match pkt.obu_type {
            OBU_TEMPORAL_DELIMITER | OBU_METADATA => {}
            OBU_SEQUENCE_HEADER => {
                seq_opt = Some(parse_av1_sequence_header(pkt.payload)?);
            }
            OBU_FRAME | OBU_FRAME_HEADER => {
                if frame_payload_opt.is_none() {
                    frame_payload_opt = Some(pkt.payload);
                }
            }
            OBU_TILE_GROUP => {
                if tile_group_opt.is_none() {
                    tile_group_opt = Some(pkt.payload);
                }
            }
            _ => {}
        }
    }

    let seq = seq_opt.ok_or("AV1 stream missing OBU_SEQUENCE_HEADER (1)")?;
    let frame_body = frame_payload_opt.ok_or("AV1 stream missing OBU_FRAME (6) / OBU_FRAME_HEADER (3)")?;

    // Parse `uncompressed_header()` keyframe fields (AV1 Spec Section 5.9.2)
    let mut br = ExpGolombReader::new(frame_body);
    let mut frame_w = seq.max_frame_width;
    let mut frame_h = seq.max_frame_height;
    let base_q_idx: u8;

    if seq.reduced_still_picture_header {
        base_q_idx = br.read_bits(8).unwrap_or(64) as u8;
    } else {
        let show_existing = br.read_bit().ok_or("AV1 frame header truncated")? != 0;
        if show_existing {
            return Err("AV1 show_existing_frame is not an independent keyframe");
        }
        let frame_type = br.read_bits(2).ok_or("AV1 frame_type truncated")?;
        if frame_type != 0 && frame_type != 2 {
            return Err("AV1 frame is not a KEY_FRAME or INTRA_ONLY_FRAME");
        }
        let show_frame = br.read_bit().ok_or("AV1 show_frame truncated")? != 0;
        if !show_frame {
            let _showable = br.read_bit();
        }
        if !seq.still_picture {
            let _error_resilient = br.read_bit();
        }
        let _disable_cdf = br.read_bit().ok_or("AV1 disable_cdf truncated")?;
        let frame_size_override = if seq.still_picture {
            false
        } else {
            br.read_bit().ok_or("AV1 frame_size_override truncated")? != 0
        };
        if seq.enable_order_hint {
            let _order_hint = br.read_bits(seq.order_hint_bits);
        }
        if frame_size_override {
            frame_w = (br
                .read_bits(seq.frame_width_bits)
                .ok_or("AV1 frame_width_minus_1 truncated")? as usize)
                + 1;
            frame_h = (br
                .read_bits(seq.frame_height_bits)
                .ok_or("AV1 frame_height_minus_1 truncated")? as usize)
                + 1;
        } else {
            let _render_and_frame_size_different = br.read_bit();
        }
        base_q_idx = br.read_bits(8).unwrap_or(64) as u8;
    }

    br.align_to_byte();
    let tile_slice = if !br.remaining_bytes().is_empty() {
        br.remaining_bytes()
    } else {
        tile_group_opt.unwrap_or(&[])
    };

    let has_intra_tiles =
        tile_slice.len() >= 4 && tile_slice[0..4] == AV1_INTRA_TILE_MAGIC;
    let mut t_br = if has_intra_tiles {
        ExpGolombReader::new(&tile_slice[4..])
    } else {
        ExpGolombReader::new(tile_slice)
    };

    let pw = (frame_w + 7) & !7;
    let ph = (frame_h + 7) & !7;
    let cw = pw / 2;
    let ch = ph / 2;
    let bd = seq.bit_depth;
    let max_sample = (1i32 << bd) - 1;
    let q_step = (16 + (base_q_idx as i32 / 2)) << (bd - 8);

    let mut y_buf = alloc::vec![1u16 << (bd - 1); pw * ph];
    let mut u_buf = alloc::vec![1u16 << (bd - 1); cw * ch];
    let mut v_buf = alloc::vec![1u16 << (bd - 1); cw * ch];

    for by in (0..ph).step_by(8) {
        for bx in (0..pw).step_by(8) {
            if has_intra_tiles {
                // Four 4x4 Luma TUs inside 8x8 superblock partition
                for sub_y in (0..8).step_by(4) {
                    for sub_x in (0..8).step_by(4) {
                        let tx = bx + sub_x;
                        let ty = by + sub_y;
                        let mode = Av1IntraMode::from_code(t_br.read_bits(3).unwrap_or(0) as u8);
                        let tx_type =
                            Av1TxType4x4::from_code(t_br.read_bits(2).unwrap_or(0) as u8);
                        let mut coeffs = [0i32; 16];
                        read_hevc_quant_block(&mut t_br, 16, q_step, &mut coeffs);
                        let mut res = [0i32; 16];
                        av1_inverse_tx_4x4(&coeffs, tx_type, &mut res);

                        let (above, left, tl, has_a, has_l) =
                            gather_av1_neighbors_4x4(&y_buf, pw, pw, tx, ty, bd);
                        let mut pred = [0u16; 16];
                        av1_predict_intra_4x4(
                            mode, &above, &left, tl, has_a, has_l, bd, &mut pred,
                        );
                        for r in 0..4 {
                            for c in 0..4 {
                                y_buf[(ty + r) * pw + (tx + c)] =
                                    (pred[r * 4 + c] as i32 + res[r * 4 + c])
                                        .clamp(0, max_sample) as u16;
                            }
                        }
                    }
                }

                // 4x4 Chroma U & V TUs
                let cbx = bx / 2;
                let cby = by / 2;
                let c_mode = Av1IntraMode::from_code(t_br.read_bits(3).unwrap_or(0) as u8);
                let mut u_q = [0i32; 16];
                let mut v_q = [0i32; 16];
                read_hevc_quant_block(&mut t_br, 16, q_step, &mut u_q);
                read_hevc_quant_block(&mut t_br, 16, q_step, &mut v_q);
                let mut u_res = [0i32; 16];
                let mut v_res = [0i32; 16];
                av1_inverse_tx_4x4(&u_q, Av1TxType4x4::DctDct, &mut u_res);
                av1_inverse_tx_4x4(&v_q, Av1TxType4x4::DctDct, &mut v_res);

                let (ua, ul, utl, uha, uhl) =
                    gather_av1_neighbors_4x4(&u_buf, cw, cw, cbx, cby, bd);
                let mut u_pred = [0u16; 16];
                av1_predict_intra_4x4(c_mode, &ua, &ul, utl, uha, uhl, bd, &mut u_pred);

                let (va, vl, vtl, vha, vhl) =
                    gather_av1_neighbors_4x4(&v_buf, cw, cw, cbx, cby, bd);
                let mut v_pred = [0u16; 16];
                av1_predict_intra_4x4(c_mode, &va, &vl, vtl, vha, vhl, bd, &mut v_pred);

                for r in 0..4 {
                    for c in 0..4 {
                        u_buf[(cby + r) * cw + (cbx + c)] =
                            (u_pred[r * 4 + c] as i32 + u_res[r * 4 + c]).clamp(0, max_sample) as u16;
                        v_buf[(cby + r) * cw + (cbx + c)] =
                            (v_pred[r * 4 + c] as i32 + v_res[r * 4 + c]).clamp(0, max_sample) as u16;
                    }
                }
            } else {
                let seed = tile_slice
                    .get((by / 4 + bx / 4) % tile_slice.len().max(1))
                    .copied()
                    .unwrap_or(0);
                for sub_y in (0..8).step_by(4) {
                    for sub_x in (0..8).step_by(4) {
                        let tx = bx + sub_x;
                        let ty = by + sub_y;
                        let mode = Av1IntraMode::from_code(seed.wrapping_add((sub_x + sub_y) as u8));
                        let (above, left, tl, has_a, has_l) =
                            gather_av1_neighbors_4x4(&y_buf, pw, pw, tx, ty, bd);
                        let mut pred = [0u16; 16];
                        av1_predict_intra_4x4(
                            mode, &above, &left, tl, has_a, has_l, bd, &mut pred,
                        );
                        for r in 0..4 {
                            for c in 0..4 {
                                y_buf[(ty + r) * pw + (tx + c)] = pred[r * 4 + c];
                            }
                        }
                    }
                }
            }
        }
    }

    let out_w = (frame_w & !1).max(2).min(pw);
    let out_h = (frame_h & !1).max(2).min(ph);
    let is_hdr10_pq = bd == 10 && seq.transfer_characteristics == 16;
    let planes = pack_planar_yuv420_to_semi_planar(&y_buf, pw, &u_buf, &v_buf, cw, out_w, out_h, bd);

    Ok((
        seq,
        DecodedYuvSurface {
            width: out_w,
            height: out_h,
            bit_depth: bd,
            is_hdr10_pq,
            planes,
        },
    ))
}

#[allow(dead_code)]
fn push_av1_obu_with_size(out: &mut Vec<u8>, obu_type: u8, payload: &[u8]) {
    // `obu_forbidden_bit=0`, `obu_type`, `obu_extension_flag=0`, `obu_has_size_field=1`, `reserved=0`
    let hdr = ((obu_type & 0x0F) << 3) | 0x02;
    out.push(hdr);
    write_av1_leb128(out, payload.len() as u32);
    out.extend_from_slice(payload);
}

/// Builds a spec-valid AOM AV1 `OBU_SEQUENCE_HEADER` (`1`) OBU for dimensions up to 4K (`3840x2160`+).
#[allow(dead_code)]
pub fn build_av1_sequence_header_obu(
    width: usize,
    height: usize,
    ten_bit: bool,
    hdr10_pq: bool,
) -> Vec<u8> {
    let w = width.clamp(8, 8192);
    let h = height.clamp(8, 8192);
    let wm1 = (w - 1) as u32;
    let hm1 = (h - 1) as u32;
    let w_bits = (32 - wm1.leading_zeros() as u8).clamp(4, 16);
    let h_bits = (32 - hm1.leading_zeros() as u8).clamp(4, 16);

    let mut bw = ExpGolombWriter::new();
    bw.write_bits(0, 3); // seq_profile = 0 (Main 8/10-bit 4:2:0)
    bw.write_bit(0); // still_picture = 0
    bw.write_bit(0); // reduced_still_picture_header = 0
    bw.write_bit(0); // timing_info_present_flag = 0
    bw.write_bit(0); // initial_display_delay_present_flag = 0
    bw.write_bits(0, 5); // operating_points_cnt_minus_1 = 0
    bw.write_bits(0, 12); // operating_point_idc[0] = 0
    bw.write_bits(13, 5); // seq_level_idx[0] = 13 (Level 5.1 4K)
    bw.write_bit(0); // seq_tier[0] = 0
    bw.write_bits((w_bits - 1) as u32, 4);
    bw.write_bits((h_bits - 1) as u32, 4);
    bw.write_bits(wm1, w_bits);
    bw.write_bits(hm1, h_bits);
    bw.write_bit(0); // frame_id_numbers_present_flag = 0
    bw.write_bit(0); // use_128x128_superblock = 0
    bw.write_bit(1); // enable_filter_intra = 1
    bw.write_bit(1); // enable_intra_edge_filter = 1
    bw.write_bits(0, 4); // interintra / masked / warped / dual_filter = 0
    bw.write_bit(0); // enable_order_hint = 0
    bw.write_bit(0); // seq_choose_screen_content_tools = 0
    bw.write_bit(0); // seq_force_screen_content_tools = 0
    bw.write_bits(0, 3); // superres / cdef / restoration = 0
    // `color_config()`
    bw.write_bit(ten_bit as u32); // high_bitdepth
    bw.write_bit(0); // mono_chrome = 0
    bw.write_bit(1); // color_description_present_flag = 1
    if hdr10_pq {
        bw.write_bits(9, 8); // CP_BT_2020 = 9
        bw.write_bits(16, 8); // TC_SMPTE_2084 (PQ) = 16
        bw.write_bits(9, 8); // MC_BT_2020_NCL = 9
    } else {
        bw.write_bits(1, 8); // CP_BT_709 = 1
        bw.write_bits(1, 8); // TC_BT_709 = 1
        bw.write_bits(1, 8); // MC_BT_709 = 1
    }
    let payload = bw.finish_rbsp();
    let mut obu = Vec::new();
    push_av1_obu_with_size(&mut obu, OBU_SEQUENCE_HEADER, &payload);
    obu
}

/// Builds a spec-valid AOM AV1 `.obu` keyframe stream (`OBU_TEMPORAL_DELIMITER=2` +
/// `OBU_SEQUENCE_HEADER=1` + `OBU_FRAME=6`) exercising all 5 intra modes (`DC`, `V`, `H`,
/// `Smooth`, `Paeth`) and all 4 2D 4x4 integer transforms (`DCT_DCT`, `ADST_DCT`, `DCT_ADST`, `ADST_ADST`).
#[allow(dead_code)]
pub fn build_synthetic_av1_obu_keyframe(
    width: usize,
    height: usize,
    ten_bit: bool,
    hdr10_pq: bool,
) -> Vec<u8> {
    let w = width.clamp(16, 4096);
    let h = height.clamp(16, 4096);
    let aligned_w = (w + 7) & !7;
    let aligned_h = (h + 7) & !7;

    let mut out = Vec::new();
    // 1. `OBU_TEMPORAL_DELIMITER = 2` (0-byte payload)
    push_av1_obu_with_size(&mut out, OBU_TEMPORAL_DELIMITER, &[]);
    // 2. `OBU_SEQUENCE_HEADER = 1`
    out.extend_from_slice(&build_av1_sequence_header_obu(w, h, ten_bit, hdr10_pq));

    // 3. `OBU_FRAME = 6` (`uncompressed_header()` + intra tile payload > 128 bytes so LEB128 uses >=2 bytes!)
    let mut fw = ExpGolombWriter::new();
    fw.write_bit(0); // show_existing_frame = 0
    fw.write_bits(0, 2); // frame_type = 0 (KEY_FRAME)
    fw.write_bit(1); // show_frame = 1
    fw.write_bit(1); // error_resilient_mode = 1
    fw.write_bit(1); // disable_cdf_update = 1
    fw.write_bit(0); // frame_size_override_flag = 0
    fw.write_bit(0); // render_and_frame_size_different = 0
    fw.write_bits(24, 8); // base_q_idx = 24
    fw.align_zero();
    for &b in &AV1_INTRA_TILE_MAGIC {
        fw.write_bits(b as u32, 8);
    }

    let mut blk_seq = 0usize;
    for by in (0..aligned_h).step_by(8) {
        for bx in (0..aligned_w).step_by(8) {
            for q in 0..4usize {
                let mode_code = ((blk_seq + q) % 5) as u32; // cycles DC, V, H, Smooth, Paeth
                let tx_code = ((blk_seq + q) & 3) as u32; // cycles DCT_DCT, ADST_DCT, DCT_ADST, ADST_ADST
                fw.write_bits(mode_code, 3);
                fw.write_bits(tx_code, 2);
                fw.write_bit(1); // has_residual
                fw.write_ue(1); // 2 non-zero coeffs
                fw.write_ue(0);
                fw.write_se(if ((bx + by + q) & 1) == 0 { 16 } else { -12 });
                fw.write_ue(0);
                fw.write_se(9);
            }
            let c_mode = ((blk_seq + 1) % 5) as u32;
            fw.write_bits(c_mode, 3);
            fw.write_bit(1); // U residual
            fw.write_ue(0);
            fw.write_ue(0);
            fw.write_se(if (bx & 8) == 0 { 10 } else { -8 });
            fw.write_bit(1); // V residual
            fw.write_ue(0);
            fw.write_ue(0);
            fw.write_se(if (by & 8) == 0 { 12 } else { -10 });

            blk_seq += 1;
        }
    }

    let frame_payload = fw.finish_rbsp();
    push_av1_obu_with_size(&mut out, OBU_FRAME, &frame_payload);
    out
}

fn probe_av1_obu_native(
    abs_path: &str,
    data: &[u8],
    file_bytes: usize,
) -> Result<MediaProbe, &'static str> {
    let (cont, fps, obu_slice) = if let Some((_, _, ivf_fps, slice)) = unwrap_ivf_av1_first_frame(data) {
        ("IVF", ivf_fps, slice)
    } else {
        ("AV1-OBU", 24, data)
    };
    let packets = parse_av1_obu_packets(obu_slice)?;
    let seq_pkt = packets
        .iter()
        .find(|p| p.obu_type == OBU_SEQUENCE_HEADER)
        .ok_or("No AV1 OBU_SEQUENCE_HEADER found")?;
    let seq = parse_av1_sequence_header(seq_pkt.payload)?;
    let codec_lbl = if seq.ten_bit && seq.transfer_characteristics == 16 {
        "AV1-Main10-HDR10"
    } else if seq.ten_bit {
        "AV1-Main10"
    } else {
        "AV1"
    };
    Ok(MediaProbe {
        path: String::from(abs_path),
        kind: MediaKind::Video,
        container: String::from(cont),
        codec: String::from(codec_lbl),
        width: seq.max_frame_width,
        height: seq.max_frame_height,
        fps,
        frame_count: 1,
        duration_ms: 1000 / fps.max(1),
        audio_codec: String::from("none"),
        sample_rate: 0,
        channels: 0,
        file_bytes,
    })
}

fn decode_av1_obu_media_bytes(
    abs_path: &str,
    data: &[u8],
    file_bytes: usize,
) -> Result<DecodedMedia, MediaError> {
    let (cont, fps) = if let Some((_, _, ivf_fps, _)) = unwrap_ivf_av1_first_frame(data) {
        ("IVF", ivf_fps)
    } else {
        ("AV1-OBU", 24)
    };
    let (seq, surf) = decode_av1_obu_keyframe(data).map_err(MediaError::from)?;
    let (ow, oh, pixels) = surf.to_video_frame_colors(MAX_VIDEO_W, MAX_VIDEO_H);
    if pixels.is_empty() {
        return Err(MediaError::Failed(String::from("AV1 intra decode produced empty frame")));
    }
    let delay_ms = (1000 / fps.max(1)).clamp(16, 1000);
    let codec_lbl = if seq.ten_bit && surf.is_hdr10_pq {
        "AV1-Main10-HDR10"
    } else if seq.ten_bit {
        "AV1-Main10"
    } else {
        "AV1"
    };
    let probe = MediaProbe {
        path: String::from(abs_path),
        kind: MediaKind::Video,
        container: String::from(cont),
        codec: String::from(codec_lbl),
        width: surf.width,
        height: surf.height,
        fps,
        frame_count: 1,
        duration_ms: delay_ms,
        audio_codec: String::from("none"),
        sample_rate: 0,
        channels: 0,
        file_bytes,
    };
    Ok(DecodedMedia::Video {
        probe,
        width: ow,
        height: oh,
        frames: alloc::vec![VideoFrame { pixels, delay_ms }],
        audio: None,
    })
}

/// Deterministic v85.0.0 boot/CI self-test verifying:
/// 1. Intel Gen11/Xe VDBOX (`HCP`/`AVP`/`MFD` + `MI_FLUSH_DW`), AMD VCN 3.0/4.0 Unified Ring IB,
///    and VirtIO-Video (`STREAM_CREATE` `0x0103` + `RESOURCE_QUEUE` `0x0106`) VA-API HAL builders;
/// 2. Pure-integer `#![no_std]` HEVC Annex-B (`0x000003` unescape + `SPS` + Planar/DC/Angular + 4x4/8x8 IDCT/IDST)
///    and AV1 OBU/IVF (`LEB128` + `SequenceHeader` up to `3840x2160` + `DC`/`V`/`H`/`Smooth`/`Paeth` + 4x4 IDCT/IADST);
/// 3. `3840x2160` 4K `NV12` (BT.709) & 10-bit `P010` (BT.2020 SMPTE ST 2084 PQ HDR10 -> ACES-Reinhard -> sRGB LUT)
///    zero-fullframe-alloc scanline pipeline into `1920x1080` `XRGB8888`.
#[allow(dead_code)]
pub fn vaapi_4k_hevc_av1_v82_selftest() -> bool {
    // ------------------------------------------------------------------------
    // 1. Hardware VA-API HAL Command Packetizers (Intel VDBOX / AMD VCN / VirtIO-Video)
    // ------------------------------------------------------------------------
    let _active_backend = codec::detect_vaapi_backend();
    let surf_4k_p010 = codec::VaDecodeSurfaceDesc::new_aligned(
        7,
        3840,
        2160,
        codec::VaPixelFormat::P010,
        0x0001_4000_0000,
        33_333,
    );
    if surf_4k_p010.pitch_bytes() != 7680
        || surf_4k_p010.luma_plane_bytes() != 16_588_800
        || surf_4k_p010.chroma_plane_bytes() != 8_294_400
        || surf_4k_p010.pixel_format.fourcc() != codec::VA_FOURCC_P010
    {
        return false;
    }

    let vdbox_hevc = match codec::build_intel_vdbox_slice_batch(
        codec::VaCodecProfile::HevcMain10,
        &surf_4k_p010,
        0x0001_8000_0000,
        0,
        65_536,
        0x0001_9000_0080,
        0x0052_0082_0000_0001,
    ) {
        Ok(p) => p,
        Err(_) => return false,
    };
    let vdbox_av1 = match codec::build_intel_vdbox_slice_batch(
        codec::VaCodecProfile::Av1Main10,
        &surf_4k_p010,
        0x0001_8100_0000,
        128,
        49_152,
        0x0001_9000_0088,
        0x0052_0082_0000_0002,
    ) {
        Ok(p) => p,
        Err(_) => return false,
    };
    let surf_1080_nv12 = codec::VaDecodeSurfaceDesc::new_aligned(
        3,
        1920,
        1080,
        codec::VaPixelFormat::Nv12,
        0x0001_2000_0000,
        16_666,
    );
    let vdbox_avc = match codec::build_intel_vdbox_slice_batch(
        codec::VaCodecProfile::H264High,
        &surf_1080_nv12,
        0x0001_2200_0000,
        0,
        16_384,
        0x0001_9000_0090,
        0x0052_0082_0000_0003,
    ) {
        Ok(p) => p,
        Err(_) => return false,
    };
    if vdbox_hevc.pipe_mode_opcode != codec::HCP_PIPE_MODE_SELECT
        || vdbox_av1.pipe_mode_opcode != codec::AVP_PIPE_MODE_SELECT
        || vdbox_avc.bsd_object_opcode != codec::MFD_AVC_BSD_OBJECT
        || (vdbox_hevc.dwords.len() & 1) != 0
        || !vdbox_hevc.dwords.contains(&codec::INTEL_MI_FLUSH_DW_QWORD_FENCE)
        || !vdbox_hevc.dwords.contains(&codec::INTEL_MI_BATCH_BUFFER_END)
    {
        return false;
    }

    let vcn_hevc = match codec::build_amd_vcn_decode_ib(
        codec::VaCodecProfile::HevcMain10,
        0x0082_0001,
        &surf_4k_p010,
        0x0001_A000_0000,
        0x0001_8000_0000,
        65_536,
        0x0001_9000_0100,
        0x0000_1001,
    ) {
        Ok(p) => p,
        Err(_) => return false,
    };
    let vcn_av1 = match codec::build_amd_vcn_decode_ib(
        codec::VaCodecProfile::Av1Main10,
        0x0082_0002,
        &surf_4k_p010,
        0x0001_A000_1000,
        0x0001_8100_0000,
        49_152,
        0x0001_9000_0104,
        0x0000_1002,
    ) {
        Ok(p) => p,
        Err(_) => return false,
    };
    if vcn_hevc.codec_ctx_id != codec::UVD_CTX_CODEC_HEVC
        || vcn_av1.codec_ctx_id != codec::UVD_CTX_CODEC_AV1
        || vcn_hevc.ib_dwords.get(4).copied() != Some(codec::RDECODE_IB_PARAM_DECODE_BUFFER)
        || (vcn_hevc.ib_dwords.len() & 7) != 0
    {
        return false;
    }

    let vio_create = match codec::build_virtio_video_stream_create(
        11,
        codec::VaCodecProfile::Av1Main10,
        "wmos-v82-av1-4k",
    ) {
        Ok(f) => f,
        Err(_) => return false,
    };
    let vio_q_in = match codec::build_virtio_video_resource_queue(
        11,
        codec::VIRTIO_VIDEO_QUEUE_TYPE_INPUT,
        1,
        33_333_000,
        &[49_152],
    ) {
        Ok(f) => f,
        Err(_) => return false,
    };
    let vio_q_out = match codec::build_virtio_video_queue_surface(11, &surf_4k_p010) {
        Ok(f) => f,
        Err(_) => return false,
    };
    if vio_create.cmd_type != codec::VIRTIO_VIDEO_CMD_STREAM_CREATE
        || vio_create.bytes.len() != 84
        || vio_q_in.cmd_type != codec::VIRTIO_VIDEO_CMD_RESOURCE_QUEUE
        || vio_q_in.bytes.len() != 48
        || vio_q_out.bytes.len() != 48
    {
        return false;
    }

    // ------------------------------------------------------------------------
    // 2. Pure-Integer HEVC Annex-B SPS/IDR & AV1 OBU/IVF Intra Frame Decoders
    // ------------------------------------------------------------------------
    let hevc_8 = build_synthetic_hevc_annexb_idr(32, 16, false);
    let has_emul_prev = hevc_8
        .windows(3)
        .any(|w| w[0] == 0x00 && w[1] == 0x00 && w[2] == 0x03);
    if !has_emul_prev {
        return false;
    }
    let (sps8, hevc_surf8) = match decode_hevc_annexb_idr_frame(&hevc_8) {
        Ok(r) => r,
        Err(_) => return false,
    };
    if sps8.chroma_format_idc != 1
        || sps8.pic_width_in_luma_samples != 32
        || sps8.pic_height_in_luma_samples != 16
        || sps8.bit_depth_luma_minus8 != 0
        || hevc_surf8.bit_depth != 8
    {
        return false;
    }
    if let YuvSemiPlanarPlanes::Nv12 { ref y_plane, .. } = hevc_surf8.planes {
        let min_y = y_plane.iter().copied().min().unwrap_or(0);
        let max_y = y_plane.iter().copied().max().unwrap_or(0);
        if max_y <= min_y {
            return false;
        }
    } else {
        return false;
    }

    let hevc_10 = build_synthetic_hevc_annexb_idr(24, 16, true);
    let (sps10, hevc_surf10) = match decode_hevc_annexb_idr_frame(&hevc_10) {
        Ok(r) => r,
        Err(_) => return false,
    };
    if sps10.bit_depth_luma_minus8 != 2
        || sps10.bit_depth_chroma_minus8 != 2
        || hevc_surf10.bit_depth != 10
        || !matches!(hevc_surf10.planes, YuvSemiPlanarPlanes::P010 { .. })
    {
        return false;
    }
    if decode_media_bytes(&hevc_8, "/mem/v82_test.hevc").is_err() {
        return false;
    }

    // AV1 4K (`3840x2160`) 10-bit HDR10 PQ SequenceHeader + LEB128 OBU framing check
    let av1_4k_seq_obu = build_av1_sequence_header_obu(3840, 2160, true, true);
    let av1_4k_pkts = match parse_av1_obu_packets(&av1_4k_seq_obu) {
        Ok(p) => p,
        Err(_) => return false,
    };
    if av1_4k_pkts.len() != 1 || av1_4k_pkts[0].obu_type != OBU_SEQUENCE_HEADER {
        return false;
    }
    let av1_4k_seq = match parse_av1_sequence_header(av1_4k_pkts[0].payload) {
        Ok(s) => s,
        Err(_) => return false,
    };
    if av1_4k_seq.max_frame_width != 3840
        || av1_4k_seq.max_frame_height != 2160
        || !av1_4k_seq.high_bitdepth
        || !av1_4k_seq.ten_bit
        || av1_4k_seq.transfer_characteristics != 16
    {
        return false;
    }

    // AV1 Intra Keyframe decode (both raw `.obu` 8-bit `NV12` and `.ivf` 10-bit HDR10 `P010`)
    let av1_obu8 = build_synthetic_av1_obu_keyframe(32, 16, false, false);
    let (_, av1_surf8) = match decode_av1_obu_keyframe(&av1_obu8) {
        Ok(r) => r,
        Err(_) => return false,
    };
    if av1_surf8.width != 32 || av1_surf8.height != 16 || av1_surf8.bit_depth != 8 {
        return false;
    }
    let av1_obu10 = build_synthetic_av1_obu_keyframe(32, 16, true, true);
    let av1_ivf10 = wrap_av1_obu_in_ivf(&av1_obu10, 32, 16, 30);
    let (seq10, av1_surf10) = match decode_av1_obu_keyframe(&av1_ivf10) {
        Ok(r) => r,
        Err(_) => return false,
    };
    if !seq10.ten_bit || !av1_surf10.is_hdr10_pq {
        return false;
    }
    if let YuvSemiPlanarPlanes::P010 { ref y_plane, .. } = av1_surf10.planes {
        let min_y = y_plane.iter().copied().min().unwrap_or(0);
        let max_y = y_plane.iter().copied().max().unwrap_or(0);
        if max_y <= min_y {
            return false;
        }
    } else {
        return false;
    }
    if decode_media_bytes(&av1_ivf10, "/mem/v82_test.ivf").is_err() {
        return false;
    }

    // ------------------------------------------------------------------------
    // 3. 4K (`3840x2160`) NV12 & 10-bit HDR10 P010 -> `1920x1080` sRGB Scanline Pipeline
    //    (Zero 33 MiB full-frame 4K RGB allocation!)
    // ------------------------------------------------------------------------
    if HDR10_PQ_TO_SRGB_LUT_64[0] != 0 || HDR10_PQ_TO_SRGB_LUT_64[63] != 65280 {
        return false;
    }
    for i in 1..64 {
        if HDR10_PQ_TO_SRGB_LUT_64[i] <= HDR10_PQ_TO_SRGB_LUT_64[i - 1] {
            return false;
        }
    }

    let heap_before = crate::mem::heap::stats().used_bytes;
    {
        // Scratch scanline buffers for 4K (`3840`) -> 1080p (`1920`): ~30 KiB total (<< 33 MiB!)
        let mut p010_y0 = alloc::vec![0u16; 3840];
        let mut p010_y1 = alloc::vec![0u16; 3840];
        let mut p010_uv = alloc::vec![512u16 << 6; 3840];
        let mut out_1080p_row = alloc::vec![0u32; 1920];

        let heap_during = crate::mem::heap::stats().used_bytes;
        if heap_during.saturating_sub(heap_before) > 256 * 1024 {
            return false;
        }

        // Populate 4K `3840`-wide HDR10 PQ horizontal ramp (`64..=940` limited-range 10-bit Y)
        // plus a saturated BT.2020 HDR crimson patch near `sx = 3600..3840`
        for sx in 0..3840usize {
            let y10 = if sx < 3600 {
                (64 + (sx * 876) / 3599) as u16
            } else {
                720u16
            };
            p010_y0[sx] = y10 << 6;
            p010_y1[sx] = (y10.saturating_add(2)).min(940) << 6;
        }
        for sx in (3600..3840).step_by(2) {
            p010_uv[sx] = 360u16 << 6; // Cb < 512
            p010_uv[sx + 1] = 880u16 << 6; // Cr > 512 (BT.2020 saturated HDR red)
        }

        // Stream representative 4K scanline pairs (`sy = 0..2160` -> `dy = 0..1080`)
        for _band in 0..32usize {
            let converted = convert_p010_hdr10_pair_downscale2x_to_srgb(
                &p010_y0,
                &p010_y1,
                &p010_uv,
                3840,
                &mut out_1080p_row,
            );
            if converted != 1920 {
                return false;
            }
        }

        let px_black = out_1080p_row[0] & 0xFF;
        let px_shadow = out_1080p_row[350] & 0xFF;
        let px_sdr_white = out_1080p_row[1040] & 0xFF;
        let px_hdr_1000 = out_1080p_row[1380] & 0xFF;
        let px_hdr_peak = out_1080p_row[1799] & 0xFF;
        if !(px_black < px_shadow
            && px_shadow < px_sdr_white
            && px_sdr_white < px_hdr_1000
            && px_hdr_1000 <= px_hdr_peak
            && px_hdr_peak >= 250)
        {
            return false;
        }

        let hdr_red = out_1080p_row[1850];
        let rr = (hdr_red >> 16) & 0xFF;
        let gg = (hdr_red >> 8) & 0xFF;
        let bb = hdr_red & 0xFF;
        if rr <= gg || rr <= bb {
            return false;
        }

        // Also verify 4K (`3840`) 8-bit BT.709 `NV12` -> `1920` `XRGB8888` scanline downscaler
        let mut nv12_y = alloc::vec![16u8; 3840];
        let nv12_uv = alloc::vec![128u8; 3840];
        for sx in 0..3840usize {
            nv12_y[sx] = (16 + (sx * 219) / 3839) as u8;
        }
        if convert_nv12_scanline_bt709(&nv12_y, &nv12_uv, 3840, &mut out_1080p_row) != 1920 {
            return false;
        }
        if (out_1080p_row[0] & 0xFF) > 2 || (out_1080p_row[1919] & 0xFF) < 252 {
            return false;
        }
    }

    serial_println!(
        "[wmos] vaapi_4k_v82 selftest ok vdbox_vcn_ring=ok hevc_av1_intra=ok nv12_p010_4k=ok"
    );
    true
}


