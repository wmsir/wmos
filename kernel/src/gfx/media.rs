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
        | "mpeg" | "ogv" | "3gp" | "wmv" | "wmv1" | "wmv2" | "h264" | "264" | "hevc" | "h265" => {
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
