//! Unified WMOS Native Multimedia Engine:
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
use crate::gfx::{gif, jpeg, wallpaper};
use crate::serial_println;
use crate::user::elf;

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
        | "mpeg" | "ogv" | "3gp" | "wmv" | "h264" | "264" | "hevc" | "h265" => {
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

    // 00. Built-in Zero-Plugin Native MP3 (minimp3 + ID3v1/v2 + APIC album cover)
    if (ext == "mp3" || is_mp3_bytes(&data)) && mp3_decoder_available() {
        if let Ok(p) = probe_mp3_native(&abs_path, &data, file_bytes) {
            return Ok(p);
        }
    }

    // 0. If FFmpeg Universal plugin is installed, probe extended containers/formats directly via libavformat
    let is_ext_video = matches!(
        ext.as_str(),
        "mkv" | "webm" | "flv" | "ts" | "mts" | "mpg" | "mpeg" | "ogv" | "3gp" | "wmv" | "hevc" | "h265"
    ) || is_ebml_bytes(&data)
        || is_flv_bytes(&data);
    let is_ext_audio = matches!(ext.as_str(), "mp3" | "m4a" | "aac" | "ogg" | "opus" | "flac" | "ac3");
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

    // 0c. Other Compressed Audio Formats (M4A / AAC / OGG / Opus / FLAC / AC-3)
    let is_ext_audio = matches!(ext.as_str(), "m4a" | "aac" | "ogg" | "opus" | "flac" | "ac3");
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
                "wav" => 1u8,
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
