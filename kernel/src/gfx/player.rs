//! Apple macOS Sequoia QuickTime + Photos Native Multimedia Player (`影音播放 Media`).
//!
//! Plays real H.264/AVC `.mp4`/`.mov` (via Ring-3 `/disk/bin/h264dec.elf`), native in-kernel
//! MJPEG `.mp4`/`.avi`, multi-frame Animated `.gif`, `.wav` PCM audio (via Intel HDA DMA),
//! and all 7 common photo formats up to 4K UHD (`.jpg`/`.png`/`.gif`/`.bmp`/`.tga`/`.ppm`).

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use crate::arch::pit;
use crate::drivers::audio;
use crate::drivers::keyboard::KeyEvent;
use crate::fs;
use crate::gfx::codec;
use crate::gfx::color::{self, Color, ThemePalette};
use crate::gfx::fb::Framebuffer;
use crate::gfx::media::{self, DecodedMedia, MediaError, MediaKind, MediaLibraryEntry};
use crate::gfx::ui::{BORDER_W, Window};
use crate::gfx::{font, i18n, icons, ttf};
use crate::serial_println;

const SIDEBAR_W: usize = 206;
const QUEUE_W: usize = 184;
const TOP_HUD_H: usize = 34;
const CTRL_BAR_H: usize = 66;
const SPEED_STEPS_Q2: [u8; 4] = [2, 4, 6, 8]; // 0.5x, 1.0x, 1.5x, 2.0x
const SLIDESHOW_INTERVALS: [u8; 4] = [2, 3, 5, 10];
const MAX_SRT_BYTES: usize = 262_144;
const MAX_SRT_CUES: usize = 1024;
const MAX_QUEUE_LEN: usize = 64;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum VisualizerMode {
    Bars,
    Mirror,
    Peak,
    Vinyl,
}

impl VisualizerMode {
    #[inline]
    const fn next(self) -> Self {
        match self {
            Self::Bars => Self::Mirror,
            Self::Mirror => Self::Peak,
            Self::Peak => Self::Vinyl,
            Self::Vinyl => Self::Bars,
        }
    }

    #[inline]
    const fn label(self) -> &'static str {
        match self {
            Self::Bars => "Bars",
            Self::Mirror => "Mirror",
            Self::Peak => "Peak",
            Self::Vinyl => "Vinyl",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PhotoZoom {
    Fit,
    Pct100,
    Pct200,
}

impl PhotoZoom {
    #[inline]
    const fn next(self) -> Self {
        match self {
            Self::Fit => Self::Pct100,
            Self::Pct100 => Self::Pct200,
            Self::Pct200 => Self::Fit,
        }
    }

    #[inline]
    const fn label(self) -> &'static str {
        match self {
            Self::Fit => "Fit",
            Self::Pct100 => "100%",
            Self::Pct200 => "200%",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PlaybackMode {
    Off,
    RepeatAll,
    RepeatOne,
    Shuffle,
}

impl PlaybackMode {
    #[inline]
    const fn next(self) -> Self {
        match self {
            Self::Off => Self::RepeatAll,
            Self::RepeatAll => Self::RepeatOne,
            Self::RepeatOne => Self::Shuffle,
            Self::Shuffle => Self::Off,
        }
    }

    #[inline]
    const fn label(self) -> &'static str {
        match self {
            Self::Off => "Off",
            Self::RepeatAll => "R:All",
            Self::RepeatOne => "R:1",
            Self::Shuffle => "Shuf",
        }
    }

    #[inline]
    const fn is_stream_loop(self) -> bool {
        matches!(self, Self::RepeatOne)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct SubtitleCue {
    start_ms: u32,
    end_ms: u32,
    text: String,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum LibraryFilter {
    All,
    Video,
    Photo,
    Audio,
    Favorites,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum HoverTarget {
    None,
    Filter(LibraryFilter),
    Row(usize),
    RowEnqueue(usize),
    Scrollbar,
    ToolbarToggleSidebar,
    ToolbarToggleGallery,
    ToolbarToggleQueue,
    ToolbarToggleMini,
    ToolbarFavorite,
    ToolbarPhotoInfo,
    ToolbarPhotoZoom,
    ToolbarAirDrop,
    ToolbarInstallCodec,
    ToolbarCc,
    ToolbarSetWallpaper,
    ToolbarRotate,
    ToolbarEdit,
    VisualizerMode(VisualizerMode),
    QueueItem(usize),
    QueueClear,
    TransportPrev,
    TransportPlay,
    TransportNext,
    TransportSpeed,
    TransportRepeat,
    TransportMute,
    TransportSlideshow,
    TransportSlideshowInterval,
    ScrubBar,
    VolumeBar,
    GalleryItem(usize),
    InstallCard,
}

#[derive(Clone)]
enum ClickTarget {
    SetFilter(LibraryFilter),
    ToggleSidebar,
    ToggleGallery,
    ToggleQueue,
    ToggleMini,
    ToggleFavorite(String),
    EnqueuePath(String, usize),
    PlayQueueIdx(usize),
    ClearQueue,
    SetVisualizer(VisualizerMode),
    TogglePhotoInfo,
    CyclePhotoZoom,
    CycleSlideshowInterval,
    AirDropShare,
    SelectItem(usize),
    PrevItem,
    NextItem,
    TogglePlay,
    CycleMode,
    CycleSpeed,
    ToggleCc,
    ToggleSlideshow,
    RotatePhoto,
    EditInPaint,
    SetWallpaper,
    ToggleMute,
    VolumeBar(usize, usize), // (bar_x, bar_w)
    InstallPlugin(&'static str),
    ScrubBar(usize, usize), // (bar_x, bar_w)
}

#[derive(Clone)]
struct PendingPlugin {
    plugin_id: &'static str,
    codec_desc: String,
    path: String,
}

struct ClickRegion {
    x: usize,
    y: usize,
    w: usize,
    h: usize,
    target: ClickTarget,
}

pub enum PlayerAction {
    None,
    SetWallpaper(String),
    EditImage(String),
    AirDropFile(String),
    Notify(String, String),
}

#[derive(Clone, Default)]
pub struct NowPlayingInfo {
    pub active: bool,
    pub playing: bool,
    pub title: String,
    pub subtitle: String,
    pub progress_pct: usize,
}

pub struct MediaPlayerApp {
    library: Vec<MediaLibraryEntry>,
    filter: LibraryFilter,
    sidebar_open: bool,
    sidebar_user_toggled: bool,
    gallery_mode: bool,
    queue_open: bool,
    queue: Vec<String>,
    favorites: Vec<String>,
    viz_mode: VisualizerMode,
    peak_caps: [u8; 36],
    mini_mode: bool,
    photo_info_open: bool,
    photo_zoom: PhotoZoom,
    slideshow_secs: u8,
    scroll_idx: usize,
    selected_path: String,
    active: Option<DecodedMedia>,
    prefetched_window: Option<(String, u32, usize, DecodedMedia)>,
    pending_plugin: Option<PendingPlugin>,
    stream_ring: media::VideoStreamRing,
    stream_ring_active: bool,
    stream_ring_direct: bool,
    stream_next_frame: usize,
    stream_total_frames: usize,
    frame_idx: usize,
    window_start_ms: u32,
    window_end_ms: u32,
    stream_chunk: usize,
    playing: bool,
    playback_mode: PlaybackMode,
    speed_q2: u8, // 2=0.5x, 4=1.0x, 6=1.5x, 8=2.0x
    shuffle_seed: u64,
    volume_pct: u8, // 0..=100
    cc_enabled: bool,
    subtitles: Vec<SubtitleCue>,
    subtitle_path: String,
    eq_phase: u32,
    slideshow: bool,
    rotation_q: u8, // 0, 1 (90°), 2 (180°), 3 (270°)
    last_frame_tick: u64,
    status_msg: String,
    clicks: Vec<ClickRegion>,
    hovered: HoverTarget,
    sidebar_sb_rect: (usize, usize, usize, usize),
}

impl MediaPlayerApp {
    pub fn new() -> Self {
        let init_vol = crate::prefs::get().volume.min(100);
        audio::set_volume(init_vol);
        Self {
            library: Vec::new(),
            filter: LibraryFilter::All,
            sidebar_open: true,
            sidebar_user_toggled: false,
            gallery_mode: false,
            queue_open: false,
            queue: Vec::new(),
            favorites: Vec::new(),
            viz_mode: VisualizerMode::Bars,
            peak_caps: [0u8; 36],
            mini_mode: false,
            photo_info_open: false,
            photo_zoom: PhotoZoom::Fit,
            slideshow_secs: 3,
            scroll_idx: 0,
            selected_path: String::new(),
            active: None,
            prefetched_window: None,
            pending_plugin: None,
            stream_ring: media::VideoStreamRing::empty(),
            stream_ring_active: false,
            stream_ring_direct: false,
            stream_next_frame: 0,
            stream_total_frames: 0,
            frame_idx: 0,
            window_start_ms: 0,
            window_end_ms: 0,
            stream_chunk: 0,
            playing: true,
            playback_mode: PlaybackMode::RepeatAll,
            speed_q2: 4,
            shuffle_seed: pit::ticks() ^ 0x9E37_79B9_7F4A_7C15,
            volume_pct: init_vol,
            cc_enabled: true,
            subtitles: Vec::new(),
            subtitle_path: String::new(),
            eq_phase: 0,
            slideshow: false,
            rotation_q: 0,
            last_frame_tick: 0,
            status_msg: String::new(),
            clicks: Vec::new(),
            hovered: HoverTarget::None,
            sidebar_sb_rect: (0, 0, 0, 0),
        }
    }

    #[allow(dead_code)]
    pub fn enqueue_path(&mut self, path: &str) {
        if path.is_empty() || self.queue.len() >= MAX_QUEUE_LEN {
            return;
        }
        self.queue.push(String::from(path));
        self.status_msg = format!("Queued ({})", self.queue.len());
    }

    #[allow(dead_code)]
    pub fn clear_queue(&mut self) {
        self.queue.clear();
        self.status_msg = String::from("Queue cleared");
    }

    #[allow(dead_code)]
    pub fn queue_len(&self) -> usize {
        self.queue.len()
    }

    #[allow(dead_code)]
    pub fn cycle_visualizer(&mut self) -> &'static str {
        self.viz_mode = self.viz_mode.next();
        self.status_msg = format!("Viz {}", self.viz_mode.label());
        self.viz_mode.label()
    }

    #[allow(dead_code)]
    pub fn toggle_favorite(&mut self, path: &str) -> bool {
        if path.is_empty() {
            return false;
        }
        if let Some(pos) = self.favorites.iter().position(|p| p == path) {
            self.favorites.remove(pos);
            false
        } else {
            self.favorites.push(String::from(path));
            true
        }
    }

    #[allow(dead_code)]
    pub fn is_favorite(&self, path: &str) -> bool {
        self.favorites.iter().any(|p| p == path)
    }

    pub fn set_gallery_mode(&mut self, on: bool) {
        self.refresh_library();
        self.gallery_mode = on;
        if on {
            self.filter = LibraryFilter::Photo;
        }
        serial_println!("[wmos] player gallery open={}", self.gallery_mode);
    }

    pub fn now_playing(&self) -> NowPlayingInfo {
        let Some(ref media_item) = self.active else {
            return NowPlayingInfo::default();
        };
        match media_item {
            DecodedMedia::Audio { probe, audio: aud } => {
                let title = if !aud.meta.title.is_empty() {
                    aud.meta.title.clone()
                } else {
                    String::from(probe.path.rsplit('/').next().unwrap_or("WMOS Audio"))
                };
                let subtitle = if !aud.meta.artist.is_empty() {
                    aud.meta.artist.clone()
                } else {
                    format!("{} {}Hz", probe.codec, probe.sample_rate)
                };
                let st = audio::stream_status();
                let pct = if st.active && st.duration_ms > 0 {
                    ((st.pos_ms as usize * 100) / st.duration_ms as usize).min(100)
                } else {
                    ((self.frame_idx * 100) / 47).min(100)
                };
                NowPlayingInfo {
                    active: true,
                    playing: self.playing,
                    title,
                    subtitle,
                    progress_pct: pct,
                }
            }
            DecodedMedia::Video { probe, frames, .. } => {
                let title = String::from(probe.path.rsplit('/').next().unwrap_or("WMOS Video"));
                let subtitle = format!("{} {}x{}", probe.codec, probe.width, probe.height);
                let pct = if frames.len() > 1 {
                    ((self.frame_idx * 100) / (frames.len() - 1)).min(100)
                } else {
                    0
                };
                NowPlayingInfo {
                    active: true,
                    playing: self.playing,
                    title,
                    subtitle,
                    progress_pct: pct,
                }
            }
            DecodedMedia::Photo { probe, .. } => NowPlayingInfo {
                active: true,
                playing: false,
                title: String::from(probe.path.rsplit('/').next().unwrap_or("Photo")),
                subtitle: format!("{} {}x{}", probe.codec, probe.width, probe.height),
                progress_pct: 100,
            },
        }
    }

    #[inline]
    fn has_active_audio_stream(&self) -> bool {
        matches!(
            self.active,
            Some(DecodedMedia::Audio { .. }) | Some(DecodedMedia::Video { audio: Some(_), .. })
        )
    }

    pub fn toggle_play_pause(&mut self) -> bool {
        if self.active.is_none() {
            return self.open_audio_playlist().is_ok();
        }
        self.playing = !self.playing;
        self.last_frame_tick = pit::ticks();
        if self.has_active_audio_stream() && self.last_frame_tick > 0 {
            if self.playing {
                audio::stream_resume(self.last_frame_tick);
            } else {
                audio::stream_pause();
            }
        }
        true
    }

    fn auto_open_candidates(&self) -> Vec<String> {
        let h264_ok = media::h264_decoder_available();
        let mp3_ok = media::mp3_decoder_available();
        let ff_ok = codec::has_universal_video();
        let mut ranked: Vec<(u8, String)> = Vec::new();
        for e in &self.library {
            let lower = e.name.to_ascii_lowercase();
            let prio = match lower.as_str() {
                "sequoia_cinema.mp4" if h264_ok => 0u8,
                "demo_h264.mp4" if h264_ok => 1u8,
                "aurora_cinema.mp4" => 2u8,
                "clip_mjpeg.mp4" => 3u8,
                "sequoia_nocturne.mp3" if mp3_ok => 4u8,
                "music.mp3" if mp3_ok => 5u8,
                "aurora_chill.mp3" if mp3_ok => 6u8,
                _ if e.kind == MediaKind::Video && e.ext == "mp4" => {
                    if matches!(lower.as_str(), "high_aac.mp4" | "hevc_clip.mp4") && !ff_ok {
                        40u8
                    } else {
                        10u8
                    }
                }
                _ if e.kind == MediaKind::Audio && e.ext == "mp3" && mp3_ok => 12u8,
                _ if e.kind == MediaKind::Video && e.ext == "avi" => 14u8,
                _ if e.kind == MediaKind::Video => 16u8,
                _ if e.kind == MediaKind::Audio && e.ext == "wav" => 18u8,
                _ if e.kind == MediaKind::Audio => 22u8,
                _ => 30u8,
            };
            ranked.push((prio, e.path.clone()));
        }
        ranked.sort_by(|a, b| a.0.cmp(&b.0));
        ranked.into_iter().map(|(_, p)| p).collect()
    }

    pub fn refresh_library(&mut self) {
        self.library = media::scan_library();
        if self.active.is_none() && !self.library.is_empty() {
            // Prioritize opening a real built-in .mp4 video or .mp3 audio track cleanly out of the box
            let candidates = self.auto_open_candidates();
            for cand in candidates {
                if self.open_path(&cand).is_ok() {
                    break;
                }
            }
        }
    }

    pub fn open_audio_playlist(&mut self) -> Result<String, String> {
        self.library = media::scan_library();
        self.filter = LibraryFilter::Audio;
        self.scroll_idx = 0;
        let first_audio = self
            .library
            .iter()
            .find(|e| {
                e.kind == MediaKind::Audio
                    && (e.name.eq_ignore_ascii_case("sequoia_nocturne.mp3")
                        || e.name.eq_ignore_ascii_case("music.mp3")
                        || e.name.eq_ignore_ascii_case("aurora_chill.mp3"))
            })
            .or_else(|| {
                self.library
                    .iter()
                    .find(|e| e.kind == MediaKind::Audio && (e.ext == "mp3" || e.ext == "flac"))
            })
            .or_else(|| self.library.iter().find(|e| e.kind == MediaKind::Audio))
            .map(|e| e.path.clone());
        match first_audio {
            Some(p) => self.open_path(&p),
            None => Err(String::from("No audio tracks found in Media Library")),
        }
    }

    pub fn open_path(&mut self, path: &str) -> Result<String, String> {
        self.library = media::scan_library();
        self.selected_path = String::from(path);
        self.prefetched_window = None;
        let decoded = match media::decode_path(path, 28) {
            Ok(d) => {
                self.pending_plugin = None;
                d
            }
            Err(MediaError::PluginRequired { plugin_id, codec_desc, path: p }) => {
                self.active = None;
                self.playing = false;
                let msg = format!("Requires plugin '{}': {}", plugin_id, codec_desc);
                self.status_msg = msg.clone();
                self.pending_plugin = Some(PendingPlugin {
                    plugin_id,
                    codec_desc,
                    path: p,
                });
                return Err(msg);
            }
            Err(MediaError::Failed(e)) => {
                self.pending_plugin = None;
                self.status_msg = e.clone();
                return Err(e);
            }
        };
        let summary = match &decoded {
            DecodedMedia::Video { probe, width, height, frames, audio: aud } => {
                audio::stream_stop();
                if let Some(a) = aud {
                    if pit::ticks() > 0 {
                        let _ = media::start_audio_stream(a, self.playback_mode.is_stream_loop());
                    }
                }
                self.load_subtitles_for_video(&probe.path);
                self.init_stream_ring_for_video(&probe.path, probe, *width, *height, frames);
                let span_ms: u32 = frames.iter().map(|f| f.delay_ms.max(30)).sum();
                self.window_start_ms = 0;
                self.window_end_ms = span_ms.min(probe.duration_ms.max(span_ms));
                self.stream_chunk = 0;
                self.playing = true;
                self.frame_idx = 0;
                self.rotation_q = 0;
                self.last_frame_tick = pit::ticks();
                let total_f = if self.stream_ring_direct && self.stream_total_frames > 0 {
                    self.stream_total_frames
                } else {
                    frames.len()
                };
                let msg = format!(
                    "{} {} {}x{} @ {}fps ({}f)",
                    probe.container, probe.codec, probe.width, probe.height, probe.fps, total_f
                );
                serial_println!(
                    "[wmos] player open video path={} codec={} frames={} ring={} srt_cues={}",
                    probe.path, probe.codec, total_f, self.stream_ring_active, self.subtitles.len()
                );
                msg
            }
            DecodedMedia::Photo { probe, .. } => {
                audio::stream_stop();
                self.clear_subtitles();
                self.stream_ring_active = false;
                self.stream_ring_direct = false;
                self.playing = false;
                self.frame_idx = 0;
                self.rotation_q = 0;
                self.photo_zoom = PhotoZoom::Fit;
                self.last_frame_tick = pit::ticks();
                let msg = format!("{} {}x{}", probe.container, probe.width, probe.height);
                serial_println!(
                    "[wmos] player open photo path={} fmt={} {}x{}",
                    probe.path, probe.container, probe.width, probe.height
                );
                msg
            }
            DecodedMedia::Audio { probe, audio: aud } => {
                self.clear_subtitles();
                self.stream_ring_active = false;
                self.stream_ring_direct = false;
                if pit::ticks() > 0 {
                    let _ = media::start_audio_stream(aud, self.playback_mode.is_stream_loop());
                } else {
                    audio::stream_stop();
                }
                self.playing = true;
                self.frame_idx = 0;
                self.eq_phase = 0;
                self.last_frame_tick = pit::ticks();
                let disp_title = if !aud.meta.title.is_empty() {
                    aud.meta.title.as_str()
                } else {
                    probe.path.rsplit('/').next().unwrap_or("Audio")
                };
                let msg = format!(
                    "{} [{}] {}Hz {}ch ({}ms)",
                    disp_title, probe.codec, probe.sample_rate, probe.channels, probe.duration_ms
                );
                serial_println!(
                    "[wmos] player open audio path={} codec={} sr={} ch={} cover={}",
                    probe.path, probe.codec, probe.sample_rate, probe.channels, !aud.meta.cover_pixels.is_empty()
                );
                msg
            }
        };

        self.selected_path = match &decoded {
            DecodedMedia::Video { probe, .. }
            | DecodedMedia::Photo { probe, .. }
            | DecodedMedia::Audio { probe, .. } => probe.path.clone(),
        };
        self.status_msg = summary.clone();
        self.active = Some(decoded);
        Ok(summary)
    }

    /// Decodes and loads a continuous streaming video window starting at `start_ms` (using prefetched buffer when ready).
    pub fn load_video_window(&mut self, path: &str, start_ms: u32, chunk_idx: usize) -> Result<usize, String> {
        const CHUNK_FRAMES: usize = 16;
        let mut from_prefetch = false;
        let decoded = if let Some((pp, pms, pch, pdec)) = self.prefetched_window.take() {
            if pp == path && pms == start_ms && pch == chunk_idx {
                from_prefetch = true;
                pdec
            } else {
                media::decode_path_ex(path, CHUNK_FRAMES, start_ms).map_err(|e| match e {
                    MediaError::Failed(s) => s,
                    MediaError::PluginRequired { plugin_id, codec_desc, .. } => {
                        format!("Requires plugin '{}': {}", plugin_id, codec_desc)
                    }
                })?
            }
        } else {
            media::decode_path_ex(path, CHUNK_FRAMES, start_ms).map_err(|e| match e {
                MediaError::Failed(s) => s,
                MediaError::PluginRequired { plugin_id, codec_desc, .. } => {
                    format!("Requires plugin '{}': {}", plugin_id, codec_desc)
                }
            })?
        };
        match decoded {
            DecodedMedia::Video { probe, width, height, frames, audio: aud } => {
                let fcnt = frames.len();
                if fcnt == 0 {
                    return Err(String::from("Stream window decoded 0 frames"));
                }
                let span_ms: u32 = frames.iter().map(|f| f.delay_ms.max(30)).sum();
                let total_ms = probe.duration_ms.max(start_ms.saturating_add(span_ms));
                let end_ms = start_ms.saturating_add(span_ms).min(total_ms);
                if let Some(ref a) = aud {
                    if pit::ticks() > 0 {
                        let _ = media::start_audio_stream(a, self.playback_mode.is_stream_loop());
                    }
                }
                if self.selected_path != probe.path || self.subtitle_path.is_empty() {
                    self.load_subtitles_for_video(&probe.path);
                }
                self.refill_ring_from_window_frames(&probe, width, height, &frames, start_ms);
                self.window_start_ms = start_ms;
                self.window_end_ms = end_ms;
                self.stream_chunk = chunk_idx;
                self.frame_idx = 0;
                self.playing = true;
                self.last_frame_tick = pit::ticks();
                self.selected_path = probe.path.clone();
                self.status_msg = format!(
                    "{} chunk #{} ({}..{}ms / {}ms)",
                    probe.codec,
                    chunk_idx,
                    start_ms,
                    end_ms,
                    total_ms
                );
                if from_prefetch {
                    serial_println!(
                        "[wmos] media prefetch swap path={} start_ms={} frames={} chunk={}",
                        probe.path,
                        start_ms,
                        fcnt,
                        chunk_idx
                    );
                }
                serial_println!(
                    "[wmos] media stream window path={} start_ms={} end_ms={} total_ms={} frames={} chunk={}",
                    probe.path,
                    start_ms,
                    end_ms,
                    total_ms,
                    fcnt,
                    chunk_idx
                );
                self.active = Some(DecodedMedia::Video {
                    probe,
                    width,
                    height,
                    frames,
                    audio: aud,
                });
                Ok(fcnt)
            }
            _ => Err(String::from("Not a video stream")),
        }
    }

    /// Periodic animation ticker called from `DesktopState::handle_tick`. Returns `true` when repaint is needed.
    pub fn tick(&mut self, now_ticks: u64) -> bool {
        let mut advance_req: Option<(String, u32, usize)> = None;
        let mut prefetch_req: Option<(String, u32, usize)> = None;
        let mut direct_refill_req: Option<String> = None;
        let mut direct_rewind_req: Option<String> = None;
        let mut window_ring_rewind: Option<(usize, usize)> = None;
        let mut video_step_shuffle: Option<bool> = None;
        let mut audio_finished = false;
        let has_prefetch = self.prefetched_window.is_some();
        let ring_active = self.stream_ring_active;
        let ring_direct = self.stream_ring_direct;
        let repainted = {
            let Some(ref media_item) = self.active else {
                return false;
            };
            match media_item {
                DecodedMedia::Video { probe, width, height, frames, audio: vid_audio } => {
                    if self.playing && vid_audio.is_some() && now_ticks > 0 {
                        let _ = audio::stream_poll(now_ticks);
                    }
                    let eff_total_frames = if ring_direct && self.stream_total_frames > 0 {
                        self.stream_total_frames
                    } else {
                        frames.len()
                    };
                    if !self.playing || eff_total_frames <= 1 {
                        false
                    } else {
                        let base_delay_ms = if ring_active {
                            self.stream_ring
                                .current_frame()
                                .map_or(83, |s| s.delay_ms)
                                .clamp(30, 1500)
                        } else {
                            frames
                                .get(self.frame_idx)
                                .map_or(83, |f| f.delay_ms)
                                .clamp(30, 1500)
                        };
                        let delay_ms = scaled_delay_ms(base_delay_ms, self.speed_q2);
                        let delay_ticks = ((delay_ms as u64 * pit::HZ) / 1000).max(1);
                        if now_ticks.wrapping_sub(self.last_frame_tick) >= delay_ticks {
                            self.last_frame_tick = now_ticks;
                            if ring_active && ring_direct {
                                if self.stream_ring.buffered_count() > 0 {
                                    let _ = self.stream_ring.pop_next_frame();
                                    self.frame_idx = (self.frame_idx + 1).min(eff_total_frames - 1);
                                    if self.stream_ring.buffered_count() <= media::STREAM_RING_SLOTS / 2
                                        && self.stream_next_frame < self.stream_total_frames
                                    {
                                        direct_refill_req = Some(probe.path.clone());
                                    }
                                } else if self.stream_next_frame < self.stream_total_frames {
                                    direct_refill_req = Some(probe.path.clone());
                                } else {
                                    match self.playback_mode {
                                        PlaybackMode::RepeatOne => {
                                            direct_rewind_req = Some(probe.path.clone());
                                            if vid_audio.is_some() && now_ticks > 0 {
                                                let _ = audio::stream_seek_ms(0, now_ticks);
                                                audio::stream_resume(now_ticks);
                                            }
                                        }
                                        PlaybackMode::RepeatAll => {
                                            video_step_shuffle = Some(false);
                                        }
                                        PlaybackMode::Shuffle => {
                                            video_step_shuffle = Some(true);
                                        }
                                        PlaybackMode::Off => {
                                            self.playing = false;
                                            if vid_audio.is_some() {
                                                audio::stream_pause();
                                            }
                                        }
                                    }
                                }
                            } else if self.frame_idx + 1 < frames.len() {
                                self.frame_idx += 1;
                                if ring_active {
                                    if self.stream_ring.buffered_count() <= media::STREAM_RING_SLOTS / 2
                                        && self.stream_next_frame < frames.len()
                                    {
                                        let push_lim = (media::STREAM_RING_SLOTS
                                            - self.stream_ring.buffered_count())
                                        .min(frames.len() - self.stream_next_frame);
                                        let mut pts = self.window_start_ms;
                                        for f in frames.iter().take(self.stream_next_frame) {
                                            pts = pts.saturating_add(f.delay_ms.max(16));
                                        }
                                        for fi in self.stream_next_frame..(self.stream_next_frame + push_lim) {
                                            let f = &frames[fi];
                                            let _ = self.stream_ring.push_decoded_frame(
                                                &f.pixels,
                                                *width,
                                                *height,
                                                pts,
                                                f.delay_ms,
                                            );
                                            pts = pts.saturating_add(f.delay_ms.max(16));
                                        }
                                        self.stream_next_frame += push_lim;
                                    }
                                    let _ = self.stream_ring.pop_next_frame();
                                }
                                if !has_prefetch
                                    && self.frame_idx == frames.len() / 2
                                    && codec::has_universal_video()
                                    && self.window_end_ms.saturating_add(80) < probe.duration_ms
                                {
                                    prefetch_req = Some((
                                        probe.path.clone(),
                                        self.window_end_ms,
                                        self.stream_chunk.saturating_add(1),
                                    ));
                                }
                            } else if codec::has_universal_video()
                                && self.window_end_ms.saturating_add(80) < probe.duration_ms
                            {
                                advance_req = Some((
                                    probe.path.clone(),
                                    self.window_end_ms,
                                    self.stream_chunk.saturating_add(1),
                                ));
                            } else {
                                match self.playback_mode {
                                    PlaybackMode::RepeatOne => {
                                        if self.window_start_ms > 0 && codec::has_universal_video() {
                                            advance_req = Some((probe.path.clone(), 0, 0));
                                        } else {
                                            self.frame_idx = 0;
                                            if ring_active {
                                                window_ring_rewind = Some((*width, *height));
                                            }
                                            if vid_audio.is_some() && now_ticks > 0 {
                                                let _ = audio::stream_seek_ms(0, now_ticks);
                                                audio::stream_resume(now_ticks);
                                            }
                                        }
                                    }
                                    PlaybackMode::RepeatAll => {
                                        video_step_shuffle = Some(false);
                                    }
                                    PlaybackMode::Shuffle => {
                                        video_step_shuffle = Some(true);
                                    }
                                    PlaybackMode::Off => {
                                        self.playing = false;
                                        if vid_audio.is_some() {
                                            audio::stream_pause();
                                        }
                                    }
                                }
                            }
                            true
                        } else {
                            false
                        }
                    }
                }
                DecodedMedia::Audio { .. } => {
                    if !self.playing {
                        false
                    } else {
                        let st = audio::stream_poll(now_ticks);
                        let eq_interval = ((10u64 * 4) / (self.speed_q2.max(2) as u64)).max(3);
                        if st.active {
                            if st.finished && !self.playback_mode.is_stream_loop() {
                                audio_finished = true;
                                true
                            } else if now_ticks.wrapping_sub(self.last_frame_tick) >= eq_interval {
                                self.last_frame_tick = now_ticks;
                                let dur = st.duration_ms.max(1) as usize;
                                self.frame_idx = ((st.pos_ms as usize * 48) / dur).min(47);
                                self.eq_phase = self.eq_phase.wrapping_add(1);
                                true
                            } else {
                                false
                            }
                        } else if now_ticks.wrapping_sub(self.last_frame_tick)
                            >= eq_interval.saturating_add(2)
                        {
                            self.last_frame_tick = now_ticks;
                            self.frame_idx = (self.frame_idx + 1) % 48;
                            self.eq_phase = self.eq_phase.wrapping_add(1);
                            true
                        } else {
                            false
                        }
                    }
                }
                DecodedMedia::Photo { .. } => {
                    let slide_ticks = (self.slideshow_secs.max(1) as u64).saturating_mul(pit::HZ);
                    if !self.slideshow {
                        false
                    } else if now_ticks.wrapping_sub(self.last_frame_tick) >= slide_ticks {
                        self.last_frame_tick = now_ticks;
                        self.step_library(1);
                        true
                    } else {
                        false
                    }
                }
            }
        };
        if let Some((dw, dh)) = window_ring_rewind {
            if let Some(DecodedMedia::Video { frames, .. }) = &self.active {
                let cloned = frames.clone();
                self.sync_window_ring_to_idx(dw, dh, &cloned, 0);
            }
        }
        if let Some(path) = direct_rewind_req {
            self.seek_direct_stream_ring(&path, 0, 0);
            return true;
        }
        if let Some(path) = direct_refill_req {
            let room = media::STREAM_RING_SLOTS.saturating_sub(self.stream_ring.buffered_count());
            if room > 0 && self.stream_next_frame < self.stream_total_frames {
                let was_empty = self.stream_ring.buffered_count() == 0;
                if let Ok(res) = media::refill_video_stream_ring(
                    &path,
                    &mut self.stream_ring,
                    self.stream_next_frame,
                    room,
                ) {
                    self.stream_next_frame = res.next_frame_idx;
                    if was_empty && res.pushed > 0 {
                        let _ = self.stream_ring.pop_next_frame();
                    }
                }
            }
        }
        if audio_finished {
            self.step_audio_playlist(1);
            return true;
        }
        if let Some(use_shuffle) = video_step_shuffle {
            self.step_video_or_loop(use_shuffle);
            return true;
        }
        if let Some((path, next_ms, next_chunk)) = prefetch_req {
            if let Ok(decoded) = media::decode_path_ex(&path, 16, next_ms) {
                let fcnt = match &decoded {
                    DecodedMedia::Video { frames, .. } => frames.len(),
                    _ => 0,
                };
                if fcnt > 0 {
                    serial_println!(
                        "[wmos] media prefetch ok path={} next_ms={} frames={} chunk={}",
                        path,
                        next_ms,
                        fcnt,
                        next_chunk
                    );
                    self.prefetched_window = Some((path, next_ms, next_chunk, decoded));
                }
            }
        }
        if let Some((path, next_ms, next_chunk)) = advance_req {
            if self.load_video_window(&path, next_ms, next_chunk).is_err() {
                if self.playback_mode == PlaybackMode::Off {
                    self.playing = false;
                } else {
                    self.frame_idx = 0;
                }
            }
            return true;
        }
        repainted
    }

    fn clear_subtitles(&mut self) {
        self.subtitles.clear();
        self.subtitle_path.clear();
    }

    fn load_subtitles_for_video(&mut self, video_path: &str) {
        self.clear_subtitles();
        let Some(srt_path) = srt_sidecar_path(video_path) else {
            return;
        };
        let Some(sz) = fs::file_size(&srt_path) else {
            return;
        };
        if sz == 0 || sz > MAX_SRT_BYTES {
            return;
        }
        let Some(raw) = fs::read(&srt_path) else {
            return;
        };
        let text = match String::from_utf8(raw) {
            Ok(s) => s,
            Err(e) => String::from_utf8_lossy(e.as_bytes()).into_owned(),
        };
        let cues = parse_srt(&text);
        if !cues.is_empty() {
            serial_println!(
                "[wmos] player srt loaded path={} cues={}",
                srt_path,
                cues.len()
            );
            self.subtitles = cues;
            self.subtitle_path = srt_path;
        }
    }

    fn set_volume_pct(&mut self, vol: u8) -> u8 {
        let clamped = vol.min(100);
        self.volume_pct = clamped;
        audio::set_volume(clamped);
        if clamped == 0 {
            audio::set_muted(true);
        } else if audio::mixer_state().1 {
            audio::set_muted(false);
        }
        if fs::is_disk_mounted() && !fs::is_disk_readonly() {
            let _ = crate::prefs::set_field("volume", &format!("{}", clamped));
        }
        self.status_msg = format!("Vol {}%", clamped);
        clamped
    }

    fn adjust_volume(&mut self, delta: i16) -> u8 {
        let next = clamp_volume_step(self.volume_pct, delta);
        self.set_volume_pct(next)
    }

    fn init_stream_ring_for_video(
        &mut self,
        path: &str,
        probe: &media::MediaProbe,
        dec_w: usize,
        dec_h: usize,
        frames: &[media::VideoFrame],
    ) {
        self.stream_ring_active = false;
        self.stream_ring_direct = false;
        self.stream_next_frame = 0;
        self.stream_total_frames = frames.len();

        if probe.container == "GIF" {
            return;
        }

        if media::can_direct_stream_ring(path) {
            self.stream_ring
                .configure(probe.width.max(dec_w), probe.height.max(dec_h));
            if let Ok(res) =
                media::refill_video_stream_ring(path, &mut self.stream_ring, 0, media::STREAM_RING_SLOTS)
            {
                if res.pushed > 0 {
                    let _ = self.stream_ring.pop_next_frame();
                    self.stream_ring_active = true;
                    self.stream_ring_direct = true;
                    self.stream_next_frame = res.next_frame_idx;
                    self.stream_total_frames = res.total_frames.max(res.pushed);
                    return;
                }
            }
        }

        if !frames.is_empty() && dec_w > 0 && dec_h > 0 {
            self.stream_ring.configure(dec_w, dec_h);
            self.sync_window_ring_to_idx(dec_w, dec_h, frames, 0);
            self.stream_ring_active = self.stream_ring.current_frame().is_some();
            self.stream_ring_direct = false;
        }
    }

    fn refill_ring_from_window_frames(
        &mut self,
        probe: &media::MediaProbe,
        dec_w: usize,
        dec_h: usize,
        frames: &[media::VideoFrame],
        start_ms: u32,
    ) {
        if probe.container == "GIF" || frames.is_empty() || dec_w == 0 || dec_h == 0 {
            self.stream_ring_active = false;
            self.stream_ring_direct = false;
            return;
        }
        if self.stream_ring.target_resolution() != (dec_w, dec_h) {
            self.stream_ring.configure(dec_w, dec_h);
        } else {
            self.stream_ring.seek_to_ms(start_ms);
        }
        let take = frames.len().min(media::STREAM_RING_SLOTS);
        let mut pts = start_ms;
        for f in frames.iter().take(take) {
            let _ = self
                .stream_ring
                .push_decoded_frame(&f.pixels, dec_w, dec_h, pts, f.delay_ms);
            pts = pts.saturating_add(f.delay_ms.max(16));
        }
        let _ = self.stream_ring.pop_next_frame();
        self.stream_next_frame = take;
        self.stream_total_frames = frames.len();
        self.stream_ring_active = true;
        self.stream_ring_direct = false;
    }

    fn sync_window_ring_to_idx(
        &mut self,
        dec_w: usize,
        dec_h: usize,
        frames: &[media::VideoFrame],
        start_idx: usize,
    ) {
        if frames.is_empty() || dec_w == 0 || dec_h == 0 {
            return;
        }
        let idx = start_idx.min(frames.len() - 1);
        let mut pts = self.window_start_ms;
        for f in frames.iter().take(idx) {
            pts = pts.saturating_add(f.delay_ms.max(16));
        }
        self.stream_ring.seek_to_ms(pts);
        let take = (frames.len() - idx).min(media::STREAM_RING_SLOTS);
        for f in frames.iter().skip(idx).take(take) {
            let _ = self
                .stream_ring
                .push_decoded_frame(&f.pixels, dec_w, dec_h, pts, f.delay_ms);
            pts = pts.saturating_add(f.delay_ms.max(16));
        }
        let _ = self.stream_ring.pop_next_frame();
        self.stream_next_frame = idx + take;
        self.stream_total_frames = frames.len();
    }

    fn seek_direct_stream_ring(&mut self, path: &str, target_ms: u32, target_frame: usize) {
        let clamped = target_frame.min(self.stream_total_frames.saturating_sub(1));
        self.stream_ring.seek_to_ms(target_ms);
        if let Ok(res) = media::refill_video_stream_ring(
            path,
            &mut self.stream_ring,
            clamped,
            media::STREAM_RING_SLOTS,
        ) {
            if res.pushed > 0 {
                let _ = self.stream_ring.pop_next_frame();
            }
            self.stream_next_frame = res.next_frame_idx;
            self.stream_total_frames = res.total_frames.max(self.stream_total_frames);
            self.frame_idx = clamped;
            self.last_frame_tick = pit::ticks();
        }
    }

    fn current_video_pos_ms(&self, probe_duration_ms: u32, frame_count: usize) -> (u32, u32) {
        if self.stream_ring_active && self.stream_ring_direct && self.stream_total_frames > 0 {
            let total_dur = probe_duration_ms.max(1);
            let cur_ms = (((total_dur as u64) * ((self.frame_idx + 1) as u64))
                / (self.stream_total_frames as u64))
                .min(total_dur as u64) as u32;
            return (cur_ms, total_dur);
        }
        let total = frame_count.max(1);
        let win_span = self.window_end_ms.saturating_sub(self.window_start_ms).max(1);
        let total_dur = probe_duration_ms.max(win_span);
        let cur_ms = self
            .window_start_ms
            .saturating_add(
                ((win_span as u64 * (self.frame_idx + 1) as u64) / total as u64) as u32,
            )
            .min(total_dur);
        (cur_ms, total_dur)
    }

    fn step_video_or_loop(&mut self, use_shuffle: bool) {
        let vid_idxs: Vec<usize> = self
            .library
            .iter()
            .enumerate()
            .filter(|(_, e)| e.kind == MediaKind::Video)
            .map(|(i, _)| i)
            .collect();
        if vid_idxs.len() <= 1 {
            if self.window_start_ms > 0 && codec::has_universal_video() && !self.selected_path.is_empty() {
                let path = self.selected_path.clone();
                if self.load_video_window(&path, 0, 0).is_err() {
                    self.frame_idx = 0;
                }
            } else {
                self.frame_idx = 0;
            }
            return;
        }
        let cur = vid_idxs
            .iter()
            .position(|&i| self.library[i].path == self.selected_path)
            .unwrap_or(0);
        let next = if use_shuffle {
            pick_shuffle_index(cur, vid_idxs.len(), &mut self.shuffle_seed)
        } else {
            (cur + 1) % vid_idxs.len()
        };
        let target = self.library[vid_idxs[next]].path.clone();
        if self.open_path(&target).is_err() {
            self.frame_idx = 0;
        }
    }

    pub fn scroll_by(&mut self, delta: i32) -> bool {
        if delta > 0 {
            self.scroll_idx = self.scroll_idx.saturating_add(delta as usize);
        } else if delta < 0 {
            self.scroll_idx = self.scroll_idx.saturating_sub(delta.unsigned_abs() as usize);
        }
        true
    }

    fn hover_for_click(&self, target: &ClickTarget) -> HoverTarget {
        match target {
            ClickTarget::SetFilter(f) => HoverTarget::Filter(*f),
            ClickTarget::ToggleSidebar => HoverTarget::ToolbarToggleSidebar,
            ClickTarget::ToggleGallery => HoverTarget::ToolbarToggleGallery,
            ClickTarget::ToggleQueue => HoverTarget::ToolbarToggleQueue,
            ClickTarget::ToggleMini => HoverTarget::ToolbarToggleMini,
            ClickTarget::ToggleFavorite(_) => HoverTarget::ToolbarFavorite,
            ClickTarget::EnqueuePath(_, idx) => HoverTarget::RowEnqueue(*idx),
            ClickTarget::PlayQueueIdx(qi) => HoverTarget::QueueItem(*qi),
            ClickTarget::ClearQueue => HoverTarget::QueueClear,
            ClickTarget::SetVisualizer(vm) => HoverTarget::VisualizerMode(*vm),
            ClickTarget::TogglePhotoInfo => HoverTarget::ToolbarPhotoInfo,
            ClickTarget::CyclePhotoZoom => HoverTarget::ToolbarPhotoZoom,
            ClickTarget::CycleSlideshowInterval => HoverTarget::TransportSlideshowInterval,
            ClickTarget::AirDropShare => HoverTarget::ToolbarAirDrop,
            ClickTarget::SelectItem(idx) => {
                if self.gallery_mode {
                    HoverTarget::GalleryItem(*idx)
                } else {
                    HoverTarget::Row(*idx)
                }
            }
            ClickTarget::PrevItem => HoverTarget::TransportPrev,
            ClickTarget::NextItem => HoverTarget::TransportNext,
            ClickTarget::TogglePlay => HoverTarget::TransportPlay,
            ClickTarget::CycleMode => HoverTarget::TransportRepeat,
            ClickTarget::CycleSpeed => HoverTarget::TransportSpeed,
            ClickTarget::ToggleCc => HoverTarget::ToolbarCc,
            ClickTarget::ToggleSlideshow => HoverTarget::TransportSlideshow,
            ClickTarget::RotatePhoto => HoverTarget::ToolbarRotate,
            ClickTarget::EditInPaint => HoverTarget::ToolbarEdit,
            ClickTarget::SetWallpaper => HoverTarget::ToolbarSetWallpaper,
            ClickTarget::ToggleMute => HoverTarget::TransportMute,
            ClickTarget::VolumeBar(_, _) => HoverTarget::VolumeBar,
            ClickTarget::InstallPlugin(_) => {
                if self.pending_plugin.is_some() {
                    HoverTarget::InstallCard
                } else {
                    HoverTarget::ToolbarInstallCodec
                }
            }
            ClickTarget::ScrubBar(_, _) => HoverTarget::ScrubBar,
        }
    }

    #[allow(dead_code)]
    pub fn update_hover(&mut self, win: &Window, mx: usize, my: usize) -> bool {
        let (ox, oy) = win.client_origin();
        let cw = win.w.saturating_sub(BORDER_W * 2);
        let ch = (win.y + win.h).saturating_sub(oy + BORDER_W);
        if mx < ox || mx >= ox + cw || my < oy || my >= oy + ch {
            return self.clear_hover();
        }

        let mut next = HoverTarget::None;
        let (sbx, sby, sbw, sbh) = self.sidebar_sb_rect;
        if sbw > 0 && sbh > 0 && mx >= sbx && mx < sbx + sbw && my >= sby && my < sby + sbh {
            next = HoverTarget::Scrollbar;
        } else {
            for r in self.clicks.iter().rev() {
                if mx >= r.x && mx < r.x + r.w && my >= r.y && my < r.y + r.h {
                    next = self.hover_for_click(&r.target);
                    break;
                }
            }
            // Fallback hit test for top sidebar filter tabs before first render populates `clicks`
            if next == HoverTarget::None && self.clicks.is_empty() && cw >= 640 && self.sidebar_open {
                let seg_x = ox + 10;
                let seg_y = oy + 10;
                let seg_w = SIDEBAR_W.saturating_sub(20);
                if mx >= seg_x && mx < seg_x + seg_w && my >= seg_y && my < seg_y + 20 {
                    let fw = (seg_w / 5).max(1);
                    let idx = ((mx - seg_x) / fw).min(4);
                    next = HoverTarget::Filter(match idx {
                        0 => LibraryFilter::All,
                        1 => LibraryFilter::Video,
                        2 => LibraryFilter::Photo,
                        3 => LibraryFilter::Audio,
                        _ => LibraryFilter::Favorites,
                    });
                }
            }
        }

        if next != self.hovered {
            self.hovered = next;
            true
        } else {
            false
        }
    }

    #[allow(dead_code)]
    pub fn clear_hover(&mut self) -> bool {
        if self.hovered != HoverTarget::None {
            self.hovered = HoverTarget::None;
            true
        } else {
            false
        }
    }

    fn filtered_indices(&self) -> Vec<usize> {
        self.library
            .iter()
            .enumerate()
            .filter(|(_, e)| match self.filter {
                LibraryFilter::All => true,
                LibraryFilter::Video => e.kind == MediaKind::Video,
                LibraryFilter::Photo => e.kind == MediaKind::Photo,
                LibraryFilter::Audio => e.kind == MediaKind::Audio,
                LibraryFilter::Favorites => self.is_favorite(&e.path),
            })
            .map(|(i, _)| i)
            .collect()
    }

    fn try_dequeue_next(&mut self) -> bool {
        if self.queue.is_empty() {
            return false;
        }
        let next_path = self.queue.remove(0);
        if let Err(e) = self.open_path(&next_path) {
            self.status_msg = e;
        }
        true
    }

    fn step_audio_playlist(&mut self, delta: isize) {
        if delta > 0 && self.playback_mode != PlaybackMode::RepeatOne && self.try_dequeue_next() {
            return;
        }
        let aud_idxs: Vec<usize> = self
            .library
            .iter()
            .enumerate()
            .filter(|(_, e)| e.kind == MediaKind::Audio)
            .map(|(i, _)| i)
            .collect();
        if aud_idxs.is_empty() {
            self.playing = false;
            return;
        }
        let cur = aud_idxs
            .iter()
            .position(|&i| self.library[i].path == self.selected_path)
            .unwrap_or(0);
        if self.playback_mode == PlaybackMode::Off && delta > 0 && cur + 1 >= aud_idxs.len() {
            self.playing = false;
            return;
        }
        if aud_idxs.len() == 1 || self.playback_mode == PlaybackMode::RepeatOne {
            if matches!(self.playback_mode, PlaybackMode::RepeatAll | PlaybackMode::RepeatOne | PlaybackMode::Shuffle) {
                let _ = audio::stream_seek_ms(0, pit::ticks());
                audio::stream_resume(pit::ticks());
                self.frame_idx = 0;
                self.playing = true;
            } else {
                self.playing = false;
            }
            return;
        }
        let next = if self.playback_mode == PlaybackMode::Shuffle && delta > 0 {
            pick_shuffle_index(cur, aud_idxs.len(), &mut self.shuffle_seed)
        } else if delta >= 0 {
            (cur + delta as usize) % aud_idxs.len()
        } else {
            (cur + aud_idxs.len() - (delta.unsigned_abs() % aud_idxs.len())) % aud_idxs.len()
        };
        let target = self.library[aud_idxs[next]].path.clone();
        if let Err(e) = self.open_path(&target) {
            self.status_msg = e;
        }
    }

    fn step_library(&mut self, delta: isize) {
        if delta > 0 && self.try_dequeue_next() {
            return;
        }
        let idxs = self.filtered_indices();
        if idxs.is_empty() {
            return;
        }
        let cur_pos = idxs
            .iter()
            .position(|&i| self.library[i].path == self.selected_path)
            .unwrap_or(0);
        let next_pos = next_playlist_index(
            cur_pos,
            idxs.len(),
            delta,
            self.playback_mode,
            &mut self.shuffle_seed,
        );
        let target = self.library[idxs[next_pos]].path.clone();
        if let Err(e) = self.open_path(&target) {
            self.status_msg = e;
        }
    }

    fn seek_relative_ms(&mut self, delta_ms: i32) -> bool {
        let mut video_seek_req: Option<(String, u32)> = None;
        let mut direct_seek_req: Option<(String, u32, usize)> = None;
        let mut win_ring_sync: Option<(usize, usize, usize)> = None;
        let handled = match &self.active {
            Some(DecodedMedia::Audio { probe, .. }) => {
                let st = audio::stream_status();
                let (cur_ms, dur_ms) = if st.active && st.duration_ms > 0 {
                    (st.pos_ms, st.duration_ms)
                } else {
                    let dur = probe.duration_ms.max(1);
                    let pos = ((dur as u64 * (self.frame_idx + 1) as u64) / 48) as u32;
                    (pos, dur)
                };
                let target_ms = seek_clamp_ms(cur_ms, dur_ms, delta_ms);
                let after = audio::stream_seek_ms(target_ms, pit::ticks());
                let (eff_pos, eff_dur) = if after.active && after.duration_ms > 0 {
                    (after.pos_ms, after.duration_ms)
                } else {
                    (target_ms, dur_ms)
                };
                self.frame_idx = ((eff_pos as usize * 48) / eff_dur.max(1) as usize).min(47);
                self.eq_phase = self.eq_phase.wrapping_add(1);
                self.status_msg = format!(
                    "Seek {:02}:{:02}/{:02}:{:02}",
                    (eff_pos / 1000) / 60,
                    (eff_pos / 1000) % 60,
                    (eff_dur / 1000) / 60,
                    (eff_dur / 1000) % 60
                );
                true
            }
            Some(DecodedMedia::Video { probe, width, height, frames, audio: vid_audio }) => {
                let eff_len = if self.stream_ring_direct && self.stream_total_frames > 0 {
                    self.stream_total_frames
                } else {
                    frames.len()
                };
                if eff_len == 0 {
                    false
                } else if !self.playing {
                    let next_idx = if delta_ms < 0 {
                        if self.frame_idx == 0 {
                            eff_len - 1
                        } else {
                            self.frame_idx - 1
                        }
                    } else {
                        (self.frame_idx + 1) % eff_len
                    };
                    self.frame_idx = next_idx;
                    if self.stream_ring_active {
                        if self.stream_ring_direct {
                            let target_ms = ((probe.duration_ms as u64 * next_idx as u64)
                                / eff_len.max(1) as u64) as u32;
                            direct_seek_req = Some((probe.path.clone(), target_ms, next_idx));
                        } else {
                            win_ring_sync = Some((*width, *height, next_idx));
                        }
                    }
                    true
                } else {
                    let (cur_ms, total_dur) = self.current_video_pos_ms(probe.duration_ms, frames.len());
                    let target_ms = seek_clamp_ms(cur_ms, total_dur, delta_ms);
                    if self.stream_ring_active && self.stream_ring_direct {
                        let mut mapped = ((target_ms as u64 * eff_len as u64) / total_dur.max(1) as u64)
                            .min((eff_len - 1) as u64) as usize;
                        if mapped == self.frame_idx && eff_len > 1 {
                            mapped = if delta_ms < 0 {
                                self.frame_idx.saturating_sub(1)
                            } else {
                                (self.frame_idx + 1).min(eff_len - 1)
                            };
                        }
                        direct_seek_req = Some((probe.path.clone(), target_ms, mapped));
                        if vid_audio.is_some() && pit::ticks() > 0 {
                            let _ = audio::stream_seek_ms(target_ms, pit::ticks());
                        }
                    } else if codec::has_universal_video()
                        && (target_ms < self.window_start_ms || target_ms >= self.window_end_ms)
                    {
                        video_seek_req = Some((probe.path.clone(), target_ms));
                    } else {
                        let win_span = self.window_end_ms.saturating_sub(self.window_start_ms).max(1);
                        let local_ms = target_ms.saturating_sub(self.window_start_ms).min(win_span);
                        let mapped = ((local_ms as usize * frames.len()) / win_span as usize)
                            .min(frames.len() - 1);
                        self.frame_idx = if mapped == self.frame_idx && frames.len() > 1 {
                            if delta_ms < 0 {
                                self.frame_idx.saturating_sub(1)
                            } else {
                                (self.frame_idx + 1).min(frames.len() - 1)
                            }
                        } else {
                            mapped
                        };
                        if self.stream_ring_active {
                            win_ring_sync = Some((*width, *height, self.frame_idx));
                        }
                        self.last_frame_tick = pit::ticks();
                        if vid_audio.is_some() && self.last_frame_tick > 0 {
                            let _ = audio::stream_seek_ms(target_ms, self.last_frame_tick);
                        }
                    }
                    self.status_msg = format!(
                        "Seek {:02}:{:02}/{:02}:{:02}",
                        (target_ms / 1000) / 60,
                        (target_ms / 1000) % 60,
                        (total_dur / 1000) / 60,
                        (total_dur / 1000) % 60
                    );
                    true
                }
            }
            _ => false,
        };
        if let Some((path, target_ms, target_frame)) = direct_seek_req {
            self.seek_direct_stream_ring(&path, target_ms, target_frame);
        } else if let Some((dw, dh, idx)) = win_ring_sync {
            if let Some(DecodedMedia::Video { frames, .. }) = &self.active {
                let cloned = frames.clone();
                self.sync_window_ring_to_idx(dw, dh, &cloned, idx);
            }
        }
        if let Some((path, target_ms)) = video_seek_req {
            let _ = self.load_video_window(&path, target_ms, self.stream_chunk.saturating_add(1));
        }
        handled
    }

    pub fn handle_key(&mut self, ev: KeyEvent) -> (bool, PlayerAction) {
        match ev {
            KeyEvent::Char(b' ') => {
                self.playing = !self.playing;
                self.last_frame_tick = pit::ticks();
                if self.has_active_audio_stream() && self.last_frame_tick > 0 {
                    if self.playing {
                        audio::stream_resume(self.last_frame_tick);
                    } else {
                        audio::stream_pause();
                    }
                }
                (true, PlayerAction::None)
            }
            KeyEvent::Left => {
                if !self.seek_relative_ms(-5_000) {
                    self.step_library(-1);
                }
                (true, PlayerAction::None)
            }
            KeyEvent::Right => {
                if !self.seek_relative_ms(5_000) {
                    self.step_library(1);
                }
                (true, PlayerAction::None)
            }
            KeyEvent::Up => {
                self.adjust_volume(10);
                (true, PlayerAction::None)
            }
            KeyEvent::Down => {
                self.adjust_volume(-10);
                (true, PlayerAction::None)
            }
            KeyEvent::Char(b'[') => {
                self.speed_q2 = step_speed_q2(self.speed_q2, -1);
                self.status_msg = format!("Speed {}", speed_label(self.speed_q2));
                (true, PlayerAction::None)
            }
            KeyEvent::Char(b']') => {
                self.speed_q2 = step_speed_q2(self.speed_q2, 1);
                self.status_msg = format!("Speed {}", speed_label(self.speed_q2));
                (true, PlayerAction::None)
            }
            KeyEvent::Char(b'n') | KeyEvent::Char(b'N') => {
                self.step_library(1);
                (true, PlayerAction::None)
            }
            KeyEvent::Char(b'p') | KeyEvent::Char(b'P') => {
                self.step_library(-1);
                (true, PlayerAction::None)
            }
            KeyEvent::Char(b'c') | KeyEvent::Char(b'C') => {
                self.cc_enabled = !self.cc_enabled;
                self.status_msg = String::from(if self.cc_enabled { "CC On" } else { "CC Off" });
                (true, PlayerAction::None)
            }
            KeyEvent::Char(b'l') | KeyEvent::Char(b'L') => {
                self.playback_mode = self.playback_mode.next();
                audio::stream_set_loop(self.playback_mode.is_stream_loop());
                self.status_msg = format!("Mode {}", self.playback_mode.label());
                (true, PlayerAction::None)
            }
            KeyEvent::Char(b'r') | KeyEvent::Char(b'R') => {
                self.rotation_q = (self.rotation_q + 1) % 4;
                (true, PlayerAction::None)
            }
            KeyEvent::Char(b'e') | KeyEvent::Char(b'E') => {
                if matches!(self.active, Some(DecodedMedia::Photo { .. }))
                    && !self.selected_path.is_empty()
                {
                    (true, PlayerAction::EditImage(self.selected_path.clone()))
                } else {
                    (false, PlayerAction::None)
                }
            }
            KeyEvent::Char(b's') | KeyEvent::Char(b'S') => {
                self.slideshow = !self.slideshow;
                self.last_frame_tick = pit::ticks();
                (true, PlayerAction::None)
            }
            KeyEvent::Char(b'm') | KeyEvent::Char(b'M') => {
                let (_, muted, _) = audio::mixer_state();
                audio::set_muted(!muted);
                (true, PlayerAction::None)
            }
            _ => (false, PlayerAction::None),
        }
    }

    pub fn handle_click(&mut self, mx: usize, my: usize) -> (bool, PlayerAction) {
        let mut hit: Option<ClickTarget> = None;
        for r in self.clicks.iter().rev() {
            if mx >= r.x && mx < r.x + r.w && my >= r.y && my < r.y + r.h {
                hit = Some(r.target.clone());
                break;
            }
        }
        let Some(target) = hit else {
            return (false, PlayerAction::None);
        };

        match target {
            ClickTarget::SetFilter(f) => {
                self.filter = f;
                self.scroll_idx = 0;
                (true, PlayerAction::None)
            }
            ClickTarget::ToggleSidebar => {
                self.sidebar_user_toggled = true;
                self.sidebar_open = !self.sidebar_open;
                (true, PlayerAction::None)
            }
            ClickTarget::ToggleGallery => {
                self.gallery_mode = !self.gallery_mode;
                if self.gallery_mode {
                    self.mini_mode = false;
                    self.refresh_library();
                    self.filter = LibraryFilter::Photo;
                }
                serial_println!("[wmos] player gallery open={}", self.gallery_mode);
                (true, PlayerAction::None)
            }
            ClickTarget::ToggleQueue => {
                self.queue_open = !self.queue_open;
                if self.queue_open {
                    self.mini_mode = false;
                }
                (true, PlayerAction::None)
            }
            ClickTarget::ToggleMini => {
                self.mini_mode = !self.mini_mode;
                if self.mini_mode {
                    self.gallery_mode = false;
                    self.queue_open = false;
                }
                (true, PlayerAction::None)
            }
            ClickTarget::ToggleFavorite(path) => {
                let on = self.toggle_favorite(&path);
                self.status_msg = String::from(if on {
                    i18n::tr("Added to Favorites", "已加入收藏")
                } else {
                    i18n::tr("Removed from Favorites", "已取消收藏")
                });
                (true, PlayerAction::None)
            }
            ClickTarget::EnqueuePath(path, _) => {
                self.enqueue_path(&path);
                (true, PlayerAction::None)
            }
            ClickTarget::PlayQueueIdx(qi) => {
                if qi < self.queue.len() {
                    let target = self.queue[qi].clone();
                    self.queue.drain(0..=qi);
                    let _ = self.open_path(&target);
                    (true, PlayerAction::None)
                } else {
                    (false, PlayerAction::None)
                }
            }
            ClickTarget::ClearQueue => {
                self.clear_queue();
                (true, PlayerAction::None)
            }
            ClickTarget::SetVisualizer(vm) => {
                self.viz_mode = vm;
                self.status_msg = format!("Viz {}", vm.label());
                (true, PlayerAction::None)
            }
            ClickTarget::TogglePhotoInfo => {
                self.photo_info_open = !self.photo_info_open;
                (true, PlayerAction::None)
            }
            ClickTarget::CyclePhotoZoom => {
                self.photo_zoom = self.photo_zoom.next();
                self.status_msg = format!("Zoom {}", self.photo_zoom.label());
                (true, PlayerAction::None)
            }
            ClickTarget::CycleSlideshowInterval => {
                let idx = SLIDESHOW_INTERVALS
                    .iter()
                    .position(|&s| s == self.slideshow_secs)
                    .unwrap_or(1);
                self.slideshow_secs = SLIDESHOW_INTERVALS[(idx + 1) % SLIDESHOW_INTERVALS.len()];
                self.status_msg = format!("Slide {}s", self.slideshow_secs);
                (true, PlayerAction::None)
            }
            ClickTarget::AirDropShare => {
                if !self.selected_path.is_empty() {
                    return (true, PlayerAction::AirDropFile(self.selected_path.clone()));
                }
                (false, PlayerAction::None)
            }
            ClickTarget::SelectItem(lib_idx) => {
                if let Some(entry) = self.library.get(lib_idx) {
                    let path = entry.path.clone();
                    self.gallery_mode = false;
                    match self.open_path(&path) {
                        Ok(_) => (true, PlayerAction::None),
                        Err(e) => {
                            if self.pending_plugin.is_some() {
                                (true, PlayerAction::None)
                            } else {
                                self.status_msg = e.clone();
                                (
                                    true,
                                    PlayerAction::Notify(
                                        String::from(i18n::tr("Media Player", "影音播放")),
                                        e,
                                    ),
                                )
                            }
                        }
                    }
                } else {
                    (false, PlayerAction::None)
                }
            }
            ClickTarget::PrevItem => {
                self.step_library(-1);
                (true, PlayerAction::None)
            }
            ClickTarget::NextItem => {
                self.step_library(1);
                (true, PlayerAction::None)
            }
            ClickTarget::TogglePlay => {
                self.playing = !self.playing;
                self.last_frame_tick = pit::ticks();
                if self.has_active_audio_stream() && self.last_frame_tick > 0 {
                    if self.playing {
                        audio::stream_resume(self.last_frame_tick);
                    } else {
                        audio::stream_pause();
                    }
                }
                (true, PlayerAction::None)
            }
            ClickTarget::CycleMode => {
                self.playback_mode = self.playback_mode.next();
                audio::stream_set_loop(self.playback_mode.is_stream_loop());
                self.status_msg = format!("Mode {}", self.playback_mode.label());
                (true, PlayerAction::None)
            }
            ClickTarget::CycleSpeed => {
                self.speed_q2 = next_speed_q2(self.speed_q2);
                self.status_msg = format!("Speed {}", speed_label(self.speed_q2));
                (true, PlayerAction::None)
            }
            ClickTarget::ToggleCc => {
                self.cc_enabled = !self.cc_enabled;
                self.status_msg = String::from(if self.cc_enabled { "CC On" } else { "CC Off" });
                (true, PlayerAction::None)
            }
            ClickTarget::ToggleSlideshow => {
                self.slideshow = !self.slideshow;
                self.last_frame_tick = pit::ticks();
                (true, PlayerAction::None)
            }
            ClickTarget::RotatePhoto => {
                self.rotation_q = (self.rotation_q + 1) % 4;
                (true, PlayerAction::None)
            }
            ClickTarget::EditInPaint => {
                if !self.selected_path.is_empty() {
                    return (true, PlayerAction::EditImage(self.selected_path.clone()));
                }
                (false, PlayerAction::None)
            }
            ClickTarget::SetWallpaper => {
                if !self.selected_path.is_empty() {
                    return (true, PlayerAction::SetWallpaper(self.selected_path.clone()));
                }
                (false, PlayerAction::None)
            }
            ClickTarget::ToggleMute => {
                let (_, muted, _) = audio::mixer_state();
                audio::set_muted(!muted);
                (true, PlayerAction::None)
            }
            ClickTarget::VolumeBar(bx, bw) => {
                if bw > 0 {
                    let rel = mx.saturating_sub(bx).min(bw);
                    let pct = ((rel * 100) / bw).min(100) as u8;
                    self.set_volume_pct(pct);
                    (true, PlayerAction::None)
                } else {
                    (false, PlayerAction::None)
                }
            }
            ClickTarget::InstallPlugin(pid) => {
                match codec::install(pid) {
                    Ok(installed) => {
                        let retry_path = self
                            .pending_plugin
                            .take()
                            .map(|p| p.path)
                            .unwrap_or_else(|| self.selected_path.clone());
                        if !retry_path.is_empty() {
                            let _ = self.open_path(&retry_path);
                        }
                        let cname = if i18n::is_zh() { installed.name_zh } else { installed.name };
                        (
                            true,
                            PlayerAction::Notify(
                                String::from(i18n::tr("Codec Plugin Installed", "编解码插件已安装")),
                                cname,
                            ),
                        )
                    }
                    Err(e) => (
                        true,
                        PlayerAction::Notify(
                            String::from(i18n::tr("Plugin Install Failed", "插件安装失败")),
                            String::from(e),
                        ),
                    ),
                }
            }
            ClickTarget::ScrubBar(bx, bw) => (self.apply_scrub(bx, bw, mx, false), PlayerAction::None),
        }
    }

    fn apply_scrub(&mut self, bx: usize, bw: usize, mx: usize, is_drag: bool) -> bool {
        if bw == 0 {
            return false;
        }
        let rel = mx.saturating_sub(bx).min(bw);
        let mut seek_req: Option<(String, u32)> = None;
        let mut direct_scrub: Option<(String, u32, usize, bool)> = None;
        let mut win_ring_scrub: Option<(usize, usize, usize, bool)> = None;
        if let Some(DecodedMedia::Video { probe, width, height, frames, audio: vid_audio }) = &self.active {
            let eff_len = if self.stream_ring_direct && self.stream_total_frames > 0 {
                self.stream_total_frames
            } else {
                frames.len()
            };
            if eff_len > 0 {
                let total_dur = probe.duration_ms.max(1);
                let target_ms = ((rel as u64 * total_dur as u64) / bw as u64) as u32;
                if self.stream_ring_active && self.stream_ring_direct {
                    let next_idx = ((rel as u64 * eff_len as u64) / bw as u64)
                        .min((eff_len - 1) as u64) as usize;
                    let changed = next_idx != self.frame_idx;
                    if vid_audio.is_some() && pit::ticks() > 0 {
                        let _ = audio::stream_seek_ms(target_ms, pit::ticks());
                    }
                    direct_scrub = Some((probe.path.clone(), target_ms, next_idx, changed));
                } else if codec::has_universal_video()
                    && (target_ms < self.window_start_ms || target_ms >= self.window_end_ms)
                {
                    seek_req = Some((probe.path.clone(), target_ms));
                } else if !frames.is_empty() {
                    let win_span = self.window_end_ms.saturating_sub(self.window_start_ms).max(1);
                    let local_ms = target_ms.saturating_sub(self.window_start_ms).min(win_span);
                    let next_idx = ((local_ms as usize * frames.len()) / win_span as usize)
                        .min(frames.len() - 1);
                    let changed = next_idx != self.frame_idx;
                    self.frame_idx = next_idx;
                    self.last_frame_tick = pit::ticks();
                    if vid_audio.is_some() && self.last_frame_tick > 0 {
                        let _ = audio::stream_seek_ms(target_ms, self.last_frame_tick);
                    }
                    if self.stream_ring_active && changed {
                        win_ring_scrub = Some((*width, *height, next_idx, changed));
                    } else {
                        return if is_drag { changed } else { true };
                    }
                }
            }
        } else if let Some(DecodedMedia::Audio { probe, .. }) = &self.active {
            let target_ms = ((rel as u64 * probe.duration_ms as u64) / bw as u64) as u32;
            let st = audio::stream_seek_ms(target_ms, pit::ticks());
            let (eff_pos, eff_dur) = if st.active && st.duration_ms > 0 {
                (st.pos_ms, st.duration_ms)
            } else {
                (target_ms, probe.duration_ms.max(1))
            };
            let next_idx = ((eff_pos as usize * 48) / eff_dur.max(1) as usize).min(47);
            let changed = next_idx != self.frame_idx;
            self.frame_idx = next_idx;
            self.eq_phase = self.eq_phase.wrapping_add(1);
            return if is_drag { changed } else { true };
        }
        if let Some((path, target_ms, next_idx, changed)) = direct_scrub {
            if !is_drag || changed {
                self.seek_direct_stream_ring(&path, target_ms, next_idx);
            }
            return if is_drag { changed } else { true };
        }
        if let Some((dw, dh, next_idx, changed)) = win_ring_scrub {
            if let Some(DecodedMedia::Video { frames, .. }) = &self.active {
                let cloned = frames.clone();
                self.sync_window_ring_to_idx(dw, dh, &cloned, next_idx);
            }
            return if is_drag { changed } else { true };
        }
        if let Some((path, target_ms)) = seek_req {
            let _ = self.load_video_window(&path, target_ms, self.stream_chunk.saturating_add(1));
            return true;
        }
        false
    }

    /// Handles continuous left-button mouse drag across timeline scrub and volume slider tracks only.
    pub fn handle_drag(&mut self, win: &Window, mx: usize, my: usize) -> bool {
        let (ox, oy) = win.client_origin();
        let cw = win.w.saturating_sub(BORDER_W * 2);
        let ch = (win.y + win.h).saturating_sub(oy + BORDER_W);
        if mx < ox || mx >= ox + cw || my < oy || my >= oy + ch {
            return false;
        }
        let mut hit: Option<ClickTarget> = None;
        for r in self.clicks.iter().rev() {
            match r.target {
                ClickTarget::ScrubBar(_, _) | ClickTarget::VolumeBar(_, _) => {
                    let x_lo = r.x.saturating_sub(4);
                    let x_hi = r.x.saturating_add(r.w).saturating_add(4);
                    if mx >= x_lo && mx <= x_hi && my >= r.y && my < r.y + r.h {
                        hit = Some(r.target.clone());
                        break;
                    }
                }
                _ => {}
            }
        }
        match hit {
            Some(ClickTarget::ScrubBar(bx, bw)) => self.apply_scrub(bx, bw, mx, true),
            Some(ClickTarget::VolumeBar(bx, bw)) if bw > 0 => {
                let rel = mx.saturating_sub(bx).min(bw);
                let pct = ((rel * 100) / bw).min(100) as u8;
                if pct != self.volume_pct {
                    self.set_volume_pct(pct);
                    true
                } else {
                    false
                }
            }
            _ => false,
        }
    }

    pub fn render(&mut self, fb: &mut Framebuffer, win: &Window, pal: ThemePalette) {
        self.clicks.clear();
        self.volume_pct = audio::mixer_state().0.min(100);
        if self.library.is_empty() {
            self.refresh_library();
        }

        let (ox, oy) = win.client_origin();
        let cw = win.w.saturating_sub(BORDER_W * 2);
        let ch = (win.y + win.h).saturating_sub(oy + BORDER_W);
        if cw < 280 || ch < 180 {
            fb.fill_rect(ox, oy, cw, ch, Color::rgb(14, 16, 22));
            return;
        }

        let zh = i18n::is_zh();
        let is_light = pal.win_bg.r > 180;
        let dark_ui = !is_light;
        let use_ttf = ttf::info().is_some() || ttf::has_cjk_ttf();

        let sidebar_bg = if is_light {
            Color::rgb(240, 243, 249)
        } else {
            Color::rgb(23, 25, 33)
        };
        let stage_bg = Color::rgb(13, 15, 21);
        let hud_bg = Color::rgb(19, 21, 29);
        let sep_col = if is_light {
            Color::rgb(214, 219, 230)
        } else {
            Color::rgb(42, 46, 58)
        };
        let accent = Color::rgb(250, 45, 72);

        // Compact Apple Music Mini-Player Mode (collapses sidebar & full stage into sleek floating bar)
        if self.mini_mode {
            fb.fill_rect(ox, oy, cw, ch, stage_bg);
            self.sidebar_sb_rect = (0, 0, 0, 0);
            self.render_mini_player(fb, ox, oy, cw, ch, accent, use_ttf);
            return;
        }

        let show_sidebar = if cw >= 640 {
            self.sidebar_open
        } else if cw >= 420 {
            self.sidebar_user_toggled && self.sidebar_open
        } else {
            false
        };
        if !show_sidebar {
            self.sidebar_sb_rect = (0, 0, 0, 0);
        }
        let stage_x = if show_sidebar { ox + SIDEBAR_W + 1 } else { ox };
        let stage_w = (ox + cw).saturating_sub(stage_x);

        // 1. Left Apple Music Media Library Sidebar
        if show_sidebar {
            fb.fill_rect(ox, oy, SIDEBAR_W, ch, sidebar_bg);
            fb.fill_rect(ox + SIDEBAR_W, oy, 1, ch, sep_col);

            // macOS Translucent Segmented Filter Control (All | Vid | Pic | Aud | ♥)
            let seg_x = ox + 8;
            let seg_y = oy + 8;
            let seg_w = SIDEBAR_W.saturating_sub(16);
            let seg_h = 24usize;
            fb.fill_rounded_rect_alpha(
                seg_x,
                seg_y,
                seg_w,
                seg_h,
                7,
                if is_light { Color::rgb(0, 0, 0) } else { Color::rgb(10, 12, 18) },
                if is_light { 18 } else { 150 },
            );
            fb.draw_rounded_rect_outline_alpha(
                seg_x,
                seg_y,
                seg_w,
                seg_h,
                7,
                if is_light { Color::rgb(0, 0, 0) } else { color::WHITE },
                if is_light { 24 } else { 28 },
            );
            let filters: [(LibraryFilter, &str); 5] = [
                (LibraryFilter::All, i18n::tr("All", "全")),
                (LibraryFilter::Video, i18n::tr("Vid", "视")),
                (LibraryFilter::Photo, i18n::tr("Pic", "图")),
                (LibraryFilter::Audio, i18n::tr("Aud", "音")),
                (LibraryFilter::Favorites, i18n::tr("Fav", "藏")),
            ];
            let inner_x = seg_x + 2;
            let inner_w = seg_w.saturating_sub(4);
            let fw = inner_w / 5;
            for (i, (flt, lbl)) in filters.iter().enumerate() {
                let fx = inner_x + i * fw;
                let fy = seg_y + 2;
                let item_w = if i == 4 { (inner_x + inner_w).saturating_sub(fx) } else { fw };
                let active_f = self.filter == *flt;
                let hov = self.hovered == HoverTarget::Filter(*flt);
                if active_f {
                    fb.fill_rounded_gradient_v(
                        fx,
                        fy,
                        item_w,
                        20,
                        5,
                        if hov { pal.accent_bright.lighten(14) } else { pal.accent_bright },
                        pal.accent,
                    );
                    if item_w > 10 {
                        fb.fill_rect_alpha(fx + 5, fy + 1, item_w.saturating_sub(10), 1, color::WHITE, 82);
                    }
                    fb.draw_rounded_rect_outline_alpha(
                        fx,
                        fy,
                        item_w,
                        20,
                        5,
                        color::WHITE,
                        if is_light { 112 } else { 96 },
                    );
                } else if hov {
                    fb.fill_rounded_rect_alpha(
                        fx,
                        fy,
                        item_w,
                        20,
                        5,
                        if is_light { Color::rgb(0, 0, 0) } else { color::WHITE },
                        if is_light { 20 } else { 32 },
                    );
                }
                let fg = if active_f {
                    color::WHITE
                } else if hov {
                    if is_light { Color::rgb(30, 36, 48) } else { color::WHITE }
                } else if is_light {
                    Color::rgb(96, 104, 122)
                } else {
                    Color::rgb(154, 162, 180)
                };
                let tw = ttf::text_width_px(lbl, 11);
                let tx = fx + item_w.saturating_sub(tw) / 2;
                ttf::draw_str(fb, tx, fy + if use_ttf { 4 } else { 6 }, lbl, 11, fg, item_w);
                self.clicks.push(ClickRegion {
                    x: fx,
                    y: fy,
                    w: item_w,
                    h: 20,
                    target: ClickTarget::SetFilter(*flt),
                });
            }

            let idxs = self.filtered_indices();
            let list_y0 = oy + 40;
            let row_h = 34usize;
            let row_gap = 2usize;
            // Guaranteed 12px clean bottom breathing room so the last visible row never crowds window border
            let list_h = ch.saturating_sub(52);
            let max_rows = (list_h / (row_h + row_gap)).max(1);
            let max_scroll = idxs.len().saturating_sub(max_rows);
            if self.scroll_idx > max_scroll {
                self.scroll_idx = max_scroll;
            }

            let row_x = ox + 6;
            let row_w = SIDEBAR_W.saturating_sub(20); // 6px left inset + clean right room for Apple scrollbar
            for (row_i, &lib_idx) in idxs.iter().skip(self.scroll_idx).take(max_rows).enumerate() {
                let e = &self.library[lib_idx];
                let ry = list_y0 + row_i * (row_h + row_gap);
                let sel = e.path == self.selected_path;
                let hov = self.hovered == HoverTarget::Row(lib_idx);

                // Rounded inset selection pill (6px horizontal inset, r=8, soft Apple accent tint)
                if sel {
                    fb.fill_rounded_rect_alpha(
                        row_x,
                        ry,
                        row_w,
                        row_h,
                        8,
                        accent,
                        if is_light {
                            if hov { 46 } else { 34 }
                        } else if hov {
                            68
                        } else {
                            54
                        },
                    );
                    fb.draw_rounded_rect_outline_alpha(
                        row_x,
                        ry,
                        row_w,
                        row_h,
                        8,
                        accent,
                        if is_light { 86 } else { 112 },
                    );
                } else if hov {
                    fb.fill_rounded_rect_alpha(
                        row_x,
                        ry,
                        row_w,
                        row_h,
                        8,
                        if is_light { Color::rgb(0, 0, 0) } else { color::WHITE },
                        if is_light { 16 } else { 26 },
                    );
                    fb.draw_rounded_rect_outline_alpha(
                        row_x,
                        ry,
                        row_w,
                        row_h,
                        8,
                        if is_light { Color::rgb(0, 0, 0) } else { color::WHITE },
                        if is_light { 24 } else { 34 },
                    );
                }

                // Subtle leading media-kind dot (understated, never blocky neon badge boxes!)
                let kind_dot = match e.kind {
                    MediaKind::Audio => accent,
                    MediaKind::Video => Color::rgb(94, 156, 255),
                    MediaKind::Photo => Color::rgb(52, 199, 89),
                };
                fb.draw_circle_aa_alpha(
                    (row_x + 11) as isize * 2,
                    (ry + row_h / 2) as isize * 2,
                    6,
                    kind_dot,
                    if sel || hov { 255 } else { 175 },
                );

                // Right-aligned compact +Q enqueue pill + small muted extension label
                let q_btn_w = 24usize;
                let q_btn_x = row_x + row_w.saturating_sub(q_btn_w + 4);
                let q_btn_y = ry + 17;
                let q_hov = self.hovered == HoverTarget::RowEnqueue(lib_idx);
                fb.fill_rounded_rect_alpha(
                    q_btn_x,
                    q_btn_y,
                    q_btn_w,
                    14,
                    4,
                    if q_hov { accent } else if is_light { Color::rgb(0, 0, 0) } else { color::WHITE },
                    if q_hov { 220 } else if is_light { 18 } else { 24 },
                );
                let qw = ttf::text_width_px("+Q", 9);
                ttf::draw_str(
                    fb,
                    q_btn_x + q_btn_w.saturating_sub(qw) / 2,
                    q_btn_y + 2,
                    "+Q",
                    9,
                    if q_hov { color::WHITE } else { pal.text_muted },
                    q_btn_w,
                );

                let ext_up = e.ext.to_ascii_uppercase();
                let ext_lbl = if ext_up.len() > 4 { &ext_up[..4] } else { ext_up.as_str() };
                let ext_w = ttf::text_width_px(ext_lbl, 10).min(34);
                let ext_x = row_x + row_w.saturating_sub(ext_w + 6);
                let ext_col = if sel {
                    if is_light { accent } else { Color::rgb(255, 168, 182) }
                } else if is_light {
                    Color::rgb(134, 142, 158)
                } else {
                    Color::rgb(116, 124, 142)
                };
                ttf::draw_str(fb, ext_x, ry + 4, ext_lbl, 10, ext_col, ext_w + 2);
                if self.is_favorite(&e.path) && ext_x >= row_x + 36 {
                    draw_heart_glyph(fb, ext_x.saturating_sub(9), ry + 9, true, accent);
                }

                let fg = if sel || hov {
                    if is_light { Color::rgb(24, 26, 34) } else { color::WHITE }
                } else {
                    pal.text_primary
                };
                let sub_fg = if sel {
                    if is_light { Color::rgb(88, 94, 108) } else { Color::rgb(210, 218, 234) }
                } else if is_light {
                    Color::rgb(122, 130, 146)
                } else {
                    Color::rgb(132, 140, 158)
                };

                let name_x = row_x + 21;
                let name_max_w = ext_x.saturating_sub(name_x + if self.is_favorite(&e.path) { 18 } else { 6 });
                let shown_name = fit_label_ellipsis_ttf(&e.name, name_max_w, 12);
                ttf::draw_str(
                    fb,
                    name_x,
                    ry + if use_ttf { 4 } else { 5 },
                    &shown_name,
                    12,
                    fg,
                    name_max_w,
                );
                let sz_s = if e.size >= 1024 {
                    format!("{} KB", e.size / 1024)
                } else {
                    format!("{} B", e.size)
                };
                ttf::draw_str(
                    fb,
                    name_x,
                    ry + 19,
                    &sz_s,
                    10,
                    sub_fg,
                    q_btn_x.saturating_sub(name_x + 4),
                );
                self.clicks.push(ClickRegion {
                    x: row_x,
                    y: ry,
                    w: row_w,
                    h: row_h,
                    target: ClickTarget::SelectItem(lib_idx),
                });
                self.clicks.push(ClickRegion {
                    x: q_btn_x,
                    y: q_btn_y,
                    w: q_btn_w,
                    h: 14,
                    target: ClickTarget::EnqueuePath(e.path.clone(), lib_idx),
                });
            }

            // Sleek macOS overlay pill scrollbar along sidebar right edge (shown whenever items fill or exceed viewport)
            let sb_x = ox + SIDEBAR_W - 10;
            let sb_y = list_y0;
            let sb_h = list_h;
            self.sidebar_sb_rect = (sb_x.saturating_sub(4), sb_y, 14, sb_h);
            let sb_hov = self.hovered == HoverTarget::Scrollbar;
            let sb_total = if idxs.len() == max_rows && !idxs.is_empty() {
                idxs.len() + 1
            } else {
                idxs.len()
            };
            fb.draw_apple_scrollbar(
                sb_x,
                sb_y,
                sb_h,
                self.scroll_idx,
                max_rows,
                sb_total,
                sb_hov,
                dark_ui,
            );
        }

        // 2. Main Cinema Stage + Quiet Spacious Top Toolbar (Zero Badge Soup!)
        fb.fill_rect(stage_x, oy, stage_w, ch, stage_bg);
        fb.fill_rect(stage_x, oy, stage_w, TOP_HUD_H, hud_bg);
        fb.fill_rect_alpha(stage_x, oy + TOP_HUD_H - 1, stage_w, 1, color::WHITE, 20);

        let tb_y = oy + 6;
        let tb_h = 22usize;
        let mut hx = stage_x + 10;

        let draw_frosted_pill = |fb: &mut Framebuffer,
                                 x: usize,
                                 y: usize,
                                 w: usize,
                                 h: usize,
                                 lbl: &str,
                                 active: bool,
                                 hov: bool| {
            let (bg, alpha, fg) = if active {
                (if hov { accent.lighten(20) } else { accent }, 218u8, color::WHITE)
            } else if hov {
                (color::WHITE, 46u8, color::WHITE)
            } else {
                (color::WHITE, 20u8, Color::rgb(218, 224, 236))
            };
            fb.fill_rounded_rect_alpha(x, y, w, h, 7, bg, alpha);
            if hov {
                fb.draw_rounded_rect_outline_alpha(x, y, w, h, 7, color::WHITE, 64);
            }
            let tw = ttf::text_width_px(lbl, 11);
            let tx = x + w.saturating_sub(tw) / 2;
            ttf::draw_str(fb, tx, y + if use_ttf { 5 } else { 7 }, lbl, 11, fg, w);
        };

        // Unified Apple Segmented Control: Lib / Photos / Up Next / Mini (one frosted track r=8)
        let lib_lbl = i18n::tr("Lib", "库");
        let gal_lbl = i18n::tr("Photos", "相册");
        let q_lbl = if self.queue.is_empty() {
            String::from(i18n::tr("Up Next", "待播"))
        } else {
            format!("{} ({})", i18n::tr("Up Next", "待播"), self.queue.len())
        };
        let mini_lbl = i18n::tr("Mini", "迷你");

        let seg_items: [(&str, usize, HoverTarget, ClickTarget); 4] = [
            (
                lib_lbl,
                (ttf::text_width_px(lib_lbl, 11) + 14).max(32),
                HoverTarget::ToolbarToggleSidebar,
                ClickTarget::ToggleSidebar,
            ),
            (
                gal_lbl,
                (ttf::text_width_px(gal_lbl, 11) + 14).max(42),
                HoverTarget::ToolbarToggleGallery,
                ClickTarget::ToggleGallery,
            ),
            (
                q_lbl.as_str(),
                (ttf::text_width_px(q_lbl.as_str(), 11) + 14).max(44),
                HoverTarget::ToolbarToggleQueue,
                ClickTarget::ToggleQueue,
            ),
            (
                mini_lbl,
                (ttf::text_width_px(mini_lbl, 11) + 14).max(36),
                HoverTarget::ToolbarToggleMini,
                ClickTarget::ToggleMini,
            ),
        ];

        let active_seg: Option<usize> = if self.mini_mode {
            Some(3)
        } else if self.gallery_mode {
            Some(1)
        } else if self.queue_open {
            Some(2)
        } else {
            Some(0)
        };

        let seg_y = oy + 5;
        let seg_h = 24usize;
        let seg_inner_y = seg_y + 2;
        let seg_inner_h = 20usize;
        let seg_sum_w: usize = seg_items.iter().map(|it| it.1).sum();
        let track_w = seg_sum_w + 4;
        fb.fill_rounded_rect_alpha(hx, seg_y, track_w, seg_h, 8, Color::rgb(10, 12, 18), 168);
        fb.draw_rounded_rect_outline_alpha(hx, seg_y, track_w, seg_h, 8, color::WHITE, 34);
        if track_w > 16 {
            fb.fill_rect_alpha(hx + 8, seg_y + 1, track_w.saturating_sub(16), 1, color::WHITE, 18);
        }

        let mut sx = hx + 2;
        for (idx, (lbl, sw, hov_t, clk_t)) in seg_items.iter().enumerate() {
            let is_sel = active_seg == Some(idx);
            let is_hov = self.hovered == *hov_t;
            if idx > 0 && !is_sel && active_seg != Some(idx - 1) {
                fb.fill_rect_alpha(sx, seg_inner_y + 4, 1, 12, color::WHITE, 26);
            }
            if is_sel {
                fb.fill_rounded_rect_alpha(sx, seg_inner_y + 1, *sw, seg_inner_h, 6, Color::rgb(0, 0, 0), 54);
                fb.fill_rounded_rect_alpha(
                    sx,
                    seg_inner_y,
                    *sw,
                    seg_inner_h,
                    6,
                    color::WHITE,
                    if is_hov { 60 } else { 46 },
                );
                fb.draw_rounded_rect_outline_alpha(sx, seg_inner_y, *sw, seg_inner_h, 6, color::WHITE, 38);
                if *sw > 12 {
                    fb.fill_rect_alpha(sx + 6, seg_inner_y + 1, sw.saturating_sub(12), 1, color::WHITE, 78);
                }
            } else if is_hov {
                fb.fill_rounded_rect_alpha(sx, seg_inner_y, *sw, seg_inner_h, 6, color::WHITE, 28);
            }
            let fg = if is_sel || is_hov {
                color::WHITE
            } else {
                Color::rgb(198, 206, 224)
            };
            let tw = ttf::text_width_px(lbl, 11);
            let tx = sx + sw.saturating_sub(tw) / 2;
            ttf::draw_str(fb, tx, seg_inner_y + if use_ttf { 4 } else { 6 }, lbl, 11, fg, *sw);
            self.clicks.push(ClickRegion {
                x: sx,
                y: seg_y,
                w: *sw,
                h: seg_h,
                target: clk_t.clone(),
            });
            sx += *sw;
        }
        hx += track_w + 10;

        let is_photo = matches!(self.active, Some(DecodedMedia::Photo { .. }));
        let is_video = matches!(self.active, Some(DecodedMedia::Video { .. }));
        let mut right_edge = stage_x + stage_w.saturating_sub(12);

        // Per-item Favorites Toggle in Top Toolbar (crisp StarOutline SF Symbol when unset, smooth AA heart when active)
        if !self.selected_path.is_empty() && !self.gallery_mode {
            let fav_w = 24usize;
            right_edge = right_edge.saturating_sub(fav_w);
            let is_fav = self.is_favorite(&self.selected_path);
            let fav_hov = self.hovered == HoverTarget::ToolbarFavorite;
            fb.fill_rounded_rect_alpha(
                right_edge,
                tb_y,
                fav_w,
                tb_h,
                7,
                if is_fav { accent } else { color::WHITE },
                if is_fav { 58 } else if fav_hov { 46 } else { 20 },
            );
            if fav_hov || is_fav {
                fb.draw_rounded_rect_outline_alpha(
                    right_edge,
                    tb_y,
                    fav_w,
                    tb_h,
                    7,
                    if is_fav { accent } else { color::WHITE },
                    96,
                );
            }
            if is_fav {
                draw_heart_glyph(fb, right_edge + fav_w / 2, tb_y + tb_h / 2, true, accent);
            } else {
                let star_sz = 16usize;
                icons::draw_sf_symbol(
                    fb,
                    right_edge + (fav_w.saturating_sub(star_sz)) / 2,
                    tb_y + (tb_h.saturating_sub(star_sz)) / 2,
                    star_sz,
                    icons::SfSymbolKind::StarOutline,
                    if fav_hov { color::WHITE } else { Color::rgb(234, 240, 250) },
                );
            }
            self.clicks.push(ClickRegion {
                x: right_edge,
                y: tb_y,
                w: fav_w,
                h: tb_h,
                target: ClickTarget::ToggleFavorite(self.selected_path.clone()),
            });
            right_edge = right_edge.saturating_sub(6);
        }

        // Right-side clean frosted AirPlay / 投送 pill with crisp AirPlay SF Symbol
        if !self.selected_path.is_empty() && !self.gallery_mode {
            let drop_lbl = i18n::tr("AirPlay", "投送");
            let drop_tw = ttf::text_width_px(drop_lbl, 11);
            let drop_w = (14 + 4 + drop_tw + 14).max(60);
            right_edge = right_edge.saturating_sub(drop_w);
            let hov = self.hovered == HoverTarget::ToolbarAirDrop;
            let fg = if hov { color::WHITE } else { Color::rgb(226, 232, 242) };
            fb.fill_rounded_rect_alpha(
                right_edge,
                tb_y,
                drop_w,
                tb_h,
                7,
                color::WHITE,
                if hov { 46 } else { 20 },
            );
            if hov {
                fb.draw_rounded_rect_outline_alpha(right_edge, tb_y, drop_w, tb_h, 7, color::WHITE, 64);
            }
            let content_w = 14 + 4 + drop_tw;
            let sx_air = right_edge + drop_w.saturating_sub(content_w) / 2;
            icons::draw_sf_symbol(
                fb,
                sx_air,
                tb_y + (tb_h.saturating_sub(14)) / 2,
                14,
                icons::SfSymbolKind::AirPlay,
                fg,
            );
            ttf::draw_str(
                fb,
                sx_air + 18,
                tb_y + if use_ttf { 5 } else { 7 },
                drop_lbl,
                11,
                fg,
                drop_tw + 2,
            );
            self.clicks.push(ClickRegion {
                x: right_edge,
                y: tb_y,
                w: drop_w,
                h: tb_h,
                target: ClickTarget::AirDropShare,
            });
            right_edge = right_edge.saturating_sub(6);
        }

        // Only show quiet +Codec install pill when universal video plugin is NOT yet installed (never bright green FFmpeg soup!)
        if !codec::has_universal_video() {
            let plug_lbl = i18n::tr("+Codec", "+装插件");
            let plug_w = (ttf::text_width_px(plug_lbl, 11) + 14).max(48);
            right_edge = right_edge.saturating_sub(plug_w);
            let hov = self.hovered == HoverTarget::ToolbarInstallCodec;
            draw_frosted_pill(fb, right_edge, tb_y, plug_w, tb_h, plug_lbl, false, hov);
            self.clicks.push(ClickRegion {
                x: right_edge,
                y: tb_y,
                w: plug_w,
                h: tb_h,
                target: ClickTarget::InstallPlugin("ffmpeg-universal"),
            });
            right_edge = right_edge.saturating_sub(6);
        }

        if is_video {
            let cc_lbl = if !self.subtitles.is_empty() { "CC*" } else { "CC" };
            let cc_w = (ttf::text_width_px(cc_lbl, 11) + 14).max(34);
            right_edge = right_edge.saturating_sub(cc_w);
            let hov = self.hovered == HoverTarget::ToolbarCc;
            draw_frosted_pill(
                fb,
                right_edge,
                tb_y,
                cc_w,
                tb_h,
                cc_lbl,
                self.cc_enabled && !self.subtitles.is_empty(),
                hov,
            );
            self.clicks.push(ClickRegion {
                x: right_edge,
                y: tb_y,
                w: cc_w,
                h: tb_h,
                target: ClickTarget::ToggleCc,
            });
            right_edge = right_edge.saturating_sub(6);
        }

        if is_photo {
            let info_w = 24usize;
            right_edge = right_edge.saturating_sub(info_w);
            let info_hov = self.hovered == HoverTarget::ToolbarPhotoInfo;
            draw_frosted_pill(fb, right_edge, tb_y, info_w, tb_h, "i", self.photo_info_open, info_hov);
            self.clicks.push(ClickRegion {
                x: right_edge,
                y: tb_y,
                w: info_w,
                h: tb_h,
                target: ClickTarget::TogglePhotoInfo,
            });
            right_edge = right_edge.saturating_sub(5);

            let zm_lbl = self.photo_zoom.label();
            let zm_w = (ttf::text_width_px(zm_lbl, 11) + 12).max(36);
            right_edge = right_edge.saturating_sub(zm_w);
            let zm_hov = self.hovered == HoverTarget::ToolbarPhotoZoom;
            draw_frosted_pill(
                fb,
                right_edge,
                tb_y,
                zm_w,
                tb_h,
                zm_lbl,
                self.photo_zoom != PhotoZoom::Fit,
                zm_hov,
            );
            self.clicks.push(ClickRegion {
                x: right_edge,
                y: tb_y,
                w: zm_w,
                h: tb_h,
                target: ClickTarget::CyclePhotoZoom,
            });
            right_edge = right_edge.saturating_sub(5);

            let bg_lbl = i18n::tr("Set BG", "设为壁纸");
            let bg_w = (ttf::text_width_px(bg_lbl, 11) + 14).max(52);
            right_edge = right_edge.saturating_sub(bg_w);
            let hov = self.hovered == HoverTarget::ToolbarSetWallpaper;
            draw_frosted_pill(fb, right_edge, tb_y, bg_w, tb_h, bg_lbl, false, hov);
            self.clicks.push(ClickRegion {
                x: right_edge,
                y: tb_y,
                w: bg_w,
                h: tb_h,
                target: ClickTarget::SetWallpaper,
            });
            right_edge = right_edge.saturating_sub(5);

            let rot_lbl = i18n::tr("Rot90", "旋转");
            let rot_w = (ttf::text_width_px(rot_lbl, 11) + 14).max(40);
            right_edge = right_edge.saturating_sub(rot_w);
            let hov = self.hovered == HoverTarget::ToolbarRotate;
            draw_frosted_pill(fb, right_edge, tb_y, rot_w, tb_h, rot_lbl, false, hov);
            self.clicks.push(ClickRegion {
                x: right_edge,
                y: tb_y,
                w: rot_w,
                h: tb_h,
                target: ClickTarget::RotatePhoto,
            });
            right_edge = right_edge.saturating_sub(5);

            let edit_lbl = i18n::tr("Edit", "编辑");
            let edit_w = (ttf::text_width_px(edit_lbl, 11) + 14).max(40);
            right_edge = right_edge.saturating_sub(edit_w);
            let hov = self.hovered == HoverTarget::ToolbarEdit;
            draw_frosted_pill(fb, right_edge, tb_y, edit_w, tb_h, edit_lbl, false, hov);
            self.clicks.push(ClickRegion {
                x: right_edge,
                y: tb_y,
                w: edit_w,
                h: tb_h,
                target: ClickTarget::EditInPaint,
            });
            right_edge = right_edge.saturating_sub(6);
        }

        // Quiet media kind / track subtitle in Top Toolbar (zero duplicate codec chip soup!)
        if hx + 24 < right_edge {
            let avail_w = right_edge.saturating_sub(hx + 6);
            let top_sub = match &self.active {
                Some(DecodedMedia::Video { probe, .. }) => {
                    let fname = probe.path.rsplit('/').next().unwrap_or(&probe.path);
                    format!("{} · {}x{} · {}fps", fname, probe.width, probe.height, probe.fps)
                }
                Some(DecodedMedia::Photo { probe, .. }) => {
                    let fname = probe.path.rsplit('/').next().unwrap_or(&probe.path);
                    format!("{} · {}x{}", fname, probe.width, probe.height)
                }
                Some(DecodedMedia::Audio { probe, audio: aud }) => {
                    let kind_lbl = i18n::tr("Music", "音乐");
                    let name = if !aud.meta.title.is_empty() {
                        aud.meta.title.as_str()
                    } else {
                        probe.path.rsplit('/').next().unwrap_or("Audio")
                    };
                    format!("{} · {}", kind_lbl, name)
                }
                None => String::from(i18n::tr("Media Library", "媒体库")),
            };
            let shown = fit_label_ellipsis_ttf(&top_sub, avail_w, 12);
            ttf::draw_str(
                fb,
                hx,
                oy + if use_ttf { 10 } else { 12 },
                &shown,
                12,
                Color::rgb(176, 184, 202),
                avail_w,
            );
        }

        // 3. Center Cinema Stage + Optional Right-Side `Up Next` Queue Drawer
        let vp_y = oy + TOP_HUD_H + 6;
        let ctrl_y = oy + ch.saturating_sub(CTRL_BAR_H);
        let vp_h = ctrl_y.saturating_sub(vp_y + 6);
        let show_queue = self.queue_open && stage_w >= 360 && vp_h >= 80;
        let queue_reserve = if show_queue { QUEUE_W + 10 } else { 0 };
        let vp_x = stage_x + 12;
        let vp_w = stage_w.saturating_sub(24 + queue_reserve);

        if show_queue {
            let qx = stage_x + stage_w.saturating_sub(QUEUE_W + 6);
            let qy = vp_y;
            let qh = vp_h;
            self.render_up_next_drawer(fb, qx, qy, QUEUE_W, qh, accent, use_ttf);
        }

        if vp_w >= 40 && vp_h >= 40 {
            if self.gallery_mode {
                let photos: Vec<usize> = self
                    .library
                    .iter()
                    .enumerate()
                    .filter(|(_, e)| e.kind == MediaKind::Photo)
                    .map(|(i, _)| i)
                    .collect();
                let header_s = if zh {
                    format!("相册网格 ({} 张照片 — 点击大图预览 / 设壁纸 / 投送)", photos.len())
                } else {
                    format!("Photo Gallery ({} photos — click to view / wallpaper / AirPlay)", photos.len())
                };
                ttf::draw_str(fb, vp_x + 4, vp_y + 4, &header_s, 12, Color::rgb(206, 218, 238), vp_w.saturating_sub(8));
                let cols = if vp_w >= 420 { 3usize } else { 2usize };
                let gap = 10usize;
                let cell_w = (vp_w.saturating_sub(gap * (cols + 1))) / cols;
                let cell_h = 84usize;
                let g_y0 = vp_y + 24;
                for (slot, &lib_idx) in photos.iter().take(9).enumerate() {
                    let row = slot / cols;
                    let col = slot % cols;
                    let cx = vp_x + gap + col * (cell_w + gap);
                    let cy = g_y0 + row * (cell_h + gap);
                    if cy + cell_h > vp_y + vp_h {
                        break;
                    }
                    let e = &self.library[lib_idx];
                    let sel = e.path == self.selected_path;
                    let hue_bg = match slot % 6 {
                        0 => Color::rgb(28, 72, 138),
                        1 => Color::rgb(82, 46, 132),
                        2 => Color::rgb(24, 108, 92),
                        3 => Color::rgb(138, 66, 38),
                        4 => Color::rgb(46, 86, 128),
                        _ => Color::rgb(112, 42, 86),
                    };
                    fb.fill_rounded_rect(cx, cy, cell_w, cell_h, 10, Color::rgb(24, 29, 42));
                    fb.fill_rounded_rect(cx + 6, cy + 6, cell_w.saturating_sub(12), 44, 7, hue_bg);
                    let ext_up = e.ext.to_ascii_uppercase();
                    let sz_lbl = format!("{} · {} KB", ext_up, (e.size / 1024).max(1));
                    ttf::draw_str(fb, cx + 12, cy + 16, &sz_lbl, 11, Color::rgb(228, 238, 255), cell_w.saturating_sub(24));
                    let shown = fit_label_ellipsis_ttf(&e.name, cell_w.saturating_sub(14), 11);
                    ttf::draw_str(fb, cx + 8, cy + 55, &shown, 11, color::WHITE, cell_w.saturating_sub(16));
                    let src_lbl = if e.path.starts_with("usb/") {
                        "USB"
                    } else if e.path.starts_with("disk/") {
                        "Disk"
                    } else {
                        "Photos"
                    };
                    ttf::draw_str(fb, cx + 8, cy + 69, src_lbl, 10, Color::rgb(134, 144, 166), cell_w.saturating_sub(16));
                    if sel {
                        fb.draw_rounded_rect_outline(cx, cy, cell_w, cell_h, 10, accent);
                    } else if self.hovered == HoverTarget::GalleryItem(lib_idx) {
                        fb.draw_rounded_rect_outline_alpha(cx, cy, cell_w, cell_h, 10, color::WHITE, 96);
                    }
                    self.clicks.push(ClickRegion {
                        x: cx,
                        y: cy,
                        w: cell_w,
                        h: cell_h,
                        target: ClickTarget::SelectItem(lib_idx),
                    });
                }
            } else {
                match &self.active {
                    Some(DecodedMedia::Video { probe, width, height, frames, .. }) => {
                        let mut rendered_via_ring = false;
                        if self.stream_ring_active {
                            if let Some(slot) = self.stream_ring.current_frame() {
                                media::blit_stream_frame_letterboxed(
                                    fb,
                                    vp_x,
                                    vp_y,
                                    vp_w,
                                    vp_h,
                                    &slot.pixels_u32,
                                    slot.width,
                                    slot.height,
                                );
                                rendered_via_ring = true;
                            }
                        }
                        if !rendered_via_ring {
                            if let Some(frame) = frames.get(self.frame_idx.min(frames.len().saturating_sub(1))) {
                                draw_scaled_canvas(fb, vp_x, vp_y, vp_w, vp_h, &frame.pixels, *width, *height, 0);
                            }
                        }
                        // Live QuickTime HD Stream Ring HUD Badge (`1080p STREAM` + 8-slot fill pips)
                        if rendered_via_ring && vp_w >= 164 && vp_h >= 54 {
                            let (rw, rh) = self.stream_ring.target_resolution();
                            let tier_lbl = if probe.width >= 1920
                                || probe.height >= 1080
                                || rw >= 1920
                                || rh >= 1080
                            {
                                "1080p STREAM"
                            } else if probe.width >= 1280
                                || probe.height >= 720
                                || rw >= 1280
                                || rh >= 720
                            {
                                "720p STREAM"
                            } else {
                                "HD STREAM"
                            };
                            let filled = (self.stream_ring.buffered_count() + 1)
                                .min(media::STREAM_RING_SLOTS);
                            let badge_txt = format!("{} \u{00B7} {}/{}", tier_lbl, filled, media::STREAM_RING_SLOTS);
                            let tw = ttf::text_width_px(&badge_txt, 10);
                            let pips_w = media::STREAM_RING_SLOTS * 5;
                            let bw = (tw + pips_w + 22).min(vp_w.saturating_sub(16));
                            let bh = 20usize;
                            let bx = vp_x + vp_w.saturating_sub(bw + 8);
                            let by = vp_y + 8;
                            fb.fill_rounded_rect_alpha(bx, by, bw, bh, 6, Color::rgb(10, 14, 22), 206);
                            fb.draw_rounded_rect_outline_alpha(bx, by, bw, bh, 6, color::WHITE, 42);
                            let pip_col = Color::rgb(48, 209, 88);
                            fb.draw_circle_aa((bx + 8) as isize * 2, (by + 10) as isize * 2, 5, pip_col);
                            ttf::draw_str(
                                fb,
                                bx + 15,
                                by + if use_ttf { 4 } else { 6 },
                                &badge_txt,
                                10,
                                Color::rgb(232, 240, 255),
                                tw + 4,
                            );
                            let px0 = bx + bw.saturating_sub(pips_w + 6);
                            for si in 0..media::STREAM_RING_SLOTS {
                                let px = px0 + si * 5;
                                if px + 3 < bx + bw {
                                    fb.fill_rect_alpha(
                                        px,
                                        by + 7,
                                        3,
                                        6,
                                        if si < filled { pip_col } else { color::WHITE },
                                        if si < filled { 232 } else { 42 },
                                    );
                                }
                            }
                        }
                        if self.cc_enabled && !self.subtitles.is_empty() && vp_w >= 120 && vp_h >= 60 {
                            let (cur_ms, _) = self.current_video_pos_ms(probe.duration_ms, frames.len());
                            if let Some(cue_text) = lookup_subtitle_cue(&self.subtitles, cur_ms) {
                                let max_text_w = vp_w.saturating_sub(40);
                                let mut sub_lines: Vec<String> = Vec::new();
                                let mut widest = 0usize;
                                for raw_line in cue_text.split('\n').take(2) {
                                    let fitted = fit_label_ellipsis(raw_line.trim(), max_text_w);
                                    let lw = font::text_width(&fitted);
                                    if lw > widest {
                                        widest = lw;
                                    }
                                    if !fitted.is_empty() {
                                        sub_lines.push(fitted);
                                    }
                                }
                                if !sub_lines.is_empty() {
                                    let cap_w = (widest + 24).clamp(80, vp_w.saturating_sub(16));
                                    let cap_h = sub_lines.len() * 16 + 10;
                                    let cap_x = vp_x + (vp_w.saturating_sub(cap_w)) / 2;
                                    let cap_y = (vp_y + vp_h).saturating_sub(cap_h + 8);
                                    fb.fill_rounded_rect_alpha(
                                        cap_x,
                                        cap_y,
                                        cap_w,
                                        cap_h,
                                        7,
                                        Color::rgb(8, 10, 16),
                                        204,
                                    );
                                    for (li, line_s) in sub_lines.iter().enumerate() {
                                        fb.draw_str_centered_shadowed(
                                            cap_x + 8,
                                            cap_y + 7 + li * 16,
                                            cap_w.saturating_sub(16),
                                            line_s,
                                            color::WHITE,
                                        );
                                    }
                                }
                            }
                        }
                    }
                    Some(DecodedMedia::Photo { probe, width, height, pixels }) => {
                        draw_scaled_photo_zoom(
                            fb,
                            vp_x,
                            vp_y,
                            vp_w,
                            vp_h,
                            pixels,
                            *width,
                            *height,
                            self.rotation_q,
                            self.photo_zoom,
                        );
                        // Optional Translucent Photo Inspector (`i`) EXIF / Properties Overlay Card
                        if self.photo_info_open && vp_w >= 190 && vp_h >= 120 {
                            let iw = 196usize.min(vp_w.saturating_sub(16));
                            let ih = 112usize.min(vp_h.saturating_sub(12));
                            let ix = vp_x + vp_w.saturating_sub(iw + 8);
                            let iy = vp_y + 8;
                            fb.draw_soft_shadow(ix, iy, iw, ih, 10, 10, 4, 132);
                            fb.draw_glass_panel(
                                ix,
                                iy,
                                iw,
                                ih,
                                10,
                                Color::rgb(18, 22, 32),
                                218,
                                color::WHITE,
                                52,
                                true,
                            );
                            let fname = probe.path.rsplit('/').next().unwrap_or(&probe.path);
                            let shown_fn = fit_label_ellipsis_ttf(fname, iw.saturating_sub(20), 12);
                            ttf::draw_str(fb, ix + 10, iy + 8, &shown_fn, 12, color::WHITE, iw.saturating_sub(20));
                            fb.fill_rect_alpha(ix + 10, iy + 25, iw.saturating_sub(20), 1, color::WHITE, 28);
                            let g = gcd_usize(*width, *height).max(1);
                            let ar_w = *width / g;
                            let ar_h = *height / g;
                            let sz_str = if probe.file_bytes >= 1024 * 1024 {
                                format!("{}.{} MB", probe.file_bytes / (1024 * 1024), (probe.file_bytes % (1024 * 1024)) / 104_858)
                            } else if probe.file_bytes >= 1024 {
                                format!("{} KB", probe.file_bytes / 1024)
                            } else {
                                format!("{} B", probe.file_bytes)
                            };
                            let rows = [
                                format!("Format: {} ({})", probe.container, probe.codec),
                                format!("Res: {}x{}  ({}:{})", probe.width, probe.height, ar_w, ar_h),
                                format!("Size: {}  Zoom: {}", sz_str, self.photo_zoom.label()),
                                format!("Rot: {} deg", (self.rotation_q as u16) * 90),
                            ];
                            for (ri, line) in rows.iter().enumerate() {
                                let ry = iy + 31 + ri * 18;
                                if ry + 14 > iy + ih {
                                    break;
                                }
                                ttf::draw_str(
                                    fb,
                                    ix + 10,
                                    ry,
                                    line,
                                    11,
                                    Color::rgb(196, 206, 226),
                                    iw.saturating_sub(18),
                                );
                            }
                        }
                    }
                    Some(DecodedMedia::Audio { probe, audio: aud }) => {
                        // Apple Music Pro Center Stage: Cover Art + Title + Artist/Album/Year + Multi-Mode Visualizer
                        let card_h = vp_h.min(258);
                        let card_w = vp_w.min(556);
                        let card_x = vp_x + vp_w.saturating_sub(card_w) / 2;
                        let card_y = vp_y + vp_h.saturating_sub(card_h) / 2;

                        fb.draw_soft_shadow(card_x, card_y, card_w, card_h, 16, 14, 6, 108);
                        fb.fill_rounded_rect_alpha(card_x, card_y, card_w, card_h, 16, Color::rgb(22, 25, 36), 216);
                        fb.fill_rect_alpha(card_x + 16, card_y + 1, card_w.saturating_sub(32), 1, color::WHITE, 28);

                        // Generous rounded album cover (r=14 with soft shadow)
                        let art_sz = card_h.saturating_sub(42).clamp(84, 148).min(card_w / 3);
                        let art_x = card_x + 20;
                        let art_y = card_y + card_h.saturating_sub(art_sz) / 2;
                        fb.draw_soft_shadow(art_x, art_y, art_sz, art_sz, 14, 14, 6, 138);
                        if !aud.meta.cover_pixels.is_empty() && aud.meta.cover_w > 0 && aud.meta.cover_h > 0 {
                            draw_scaled_rounded_canvas(
                                fb,
                                art_x,
                                art_y,
                                art_sz,
                                art_sz,
                                14,
                                &aud.meta.cover_pixels,
                                aud.meta.cover_w,
                                aud.meta.cover_h,
                            );
                        } else if !crate::gfx::wallpaper::draw_album_art_thumb(
                            fb, art_x, art_y, art_sz, art_sz, 14,
                        ) {
                            fb.fill_rounded_gradient_v(
                                art_x,
                                art_y,
                                art_sz,
                                art_sz,
                                14,
                                Color::rgb(176, 36, 74),
                                Color::rgb(46, 22, 58),
                            );
                            let cx2 = ((art_x + art_sz / 2) as isize) * 2;
                            let cy2 = ((art_y + art_sz / 2) as isize) * 2;
                            let r_outer = (art_sz as isize).saturating_sub(26).max(20);
                            fb.draw_circle_aa_alpha(cx2, cy2, r_outer, Color::rgb(14, 16, 24), 170);
                            fb.draw_circle_aa(cx2, cy2, r_outer / 3, accent);
                            fb.draw_circle_aa(cx2, cy2, 7, Color::rgb(20, 22, 30));
                        }
                        fb.fill_rect_alpha(art_x + 14, art_y + 1, art_sz.saturating_sub(28), 1, color::WHITE, 54);

                        let info_x = art_x + art_sz + 20;
                        let info_w = (card_x + card_w).saturating_sub(info_x + 18);

                        // Clean TrueType Track Title
                        let disp_title = if !aud.meta.title.is_empty() {
                            aud.meta.title.as_str()
                        } else {
                            probe.path.rsplit('/').next().unwrap_or("Sequoia Nocturne")
                        };
                        let shown_title = fit_label_ellipsis_ttf(disp_title, info_w, 18);
                        let title_y = art_y + 2;
                        if use_ttf {
                            ttf::draw_str_shadowed(fb, info_x, title_y, &shown_title, 18, color::WHITE, 110, info_w);
                        } else {
                            fb.draw_str_clipped(info_x, title_y + 4, info_w, &shown_title, color::WHITE, None);
                        }

                        // Concise responsive audio metadata subtitle (zero mid-word clipping even in 50/50 Split View)
                        let shown_meta = format_audio_subtitle(
                            aud.meta.artist.as_str(),
                            probe.codec.as_str(),
                            probe.sample_rate,
                            probe.channels,
                            info_w,
                            11,
                        );
                        let meta_y = title_y + 25;
                        ttf::draw_str(
                            fb,
                            info_x,
                            meta_y,
                            &shown_meta,
                            11,
                            Color::rgb(164, 174, 196),
                            info_w,
                        );

                        // Clickable Visualizer Mode Switcher (Bars | Mirror | Peak | Vinyl)
                        let sw_y = meta_y + 18;
                        let viz_modes = [
                            VisualizerMode::Bars,
                            VisualizerMode::Mirror,
                            VisualizerMode::Peak,
                            VisualizerMode::Vinyl,
                        ];
                        let mut vx = info_x;
                        for vm in viz_modes {
                            let lbl = vm.label();
                            let vw = (ttf::text_width_px(lbl, 10) + 12).max(34);
                            if vx + vw > info_x + info_w {
                                break;
                            }
                            let is_on = self.viz_mode == vm;
                            let is_hov = self.hovered == HoverTarget::VisualizerMode(vm);
                            fb.fill_rounded_rect_alpha(
                                vx,
                                sw_y,
                                vw,
                                17,
                                5,
                                if is_on { accent } else { color::WHITE },
                                if is_on { 210 } else if is_hov { 42 } else { 18 },
                            );
                            let tw = ttf::text_width_px(lbl, 10);
                            ttf::draw_str(
                                fb,
                                vx + vw.saturating_sub(tw) / 2,
                                sw_y + 3,
                                lbl,
                                10,
                                if is_on { color::WHITE } else { Color::rgb(190, 198, 218) },
                                vw,
                            );
                            self.clicks.push(ClickRegion {
                                x: vx,
                                y: sw_y,
                                w: vw,
                                h: 17,
                                target: ClickTarget::SetVisualizer(vm),
                            });
                            vx += vw + 4;
                        }

                        // Multi-Mode Pure-Integer Audio Visualizer Stage
                        let wf_x = info_x;
                        let wf_w = info_w;
                        let wf_y = sw_y + 22;
                        let wf_h = (card_y + card_h).saturating_sub(wf_y + 12).clamp(32, 74);
                        let (_, muted, _) = audio::mixer_state();
                        let mut live_bars = [0u8; 48];
                        let has_live = audio::stream_live_bars(&mut live_bars);
                        let base_bars: &[u8] = if has_live { &live_bars } else { &aud.waveform };
                        let ph = self.eq_phase;
                        let gain_pct = if muted { 18u32 } else { (self.volume_pct as u32).max(20) };
                        let bar_count = 36usize;
                        let slot_w = (wf_w / bar_count).max(4);
                        let bar_w = slot_w.saturating_sub(2).max(2);
                        let played_bars = (self.frame_idx * bar_count) / 48;

                        if self.viz_mode == VisualizerMode::Vinyl {
                            // Rotating Pure-Integer Vinyl Disc with Audio-Reactive Outer Halo
                            let mut avg_e = 0u32;
                            for b in base_bars.iter().take(36) {
                                avg_e += *b as u32;
                            }
                            avg_e = (avg_e / 36).min(100);
                            let disc_r = (wf_h / 2).clamp(16, 34) as isize;
                            let vcx = (wf_x + wf_w / 2) as isize;
                            let vcy = (wf_y + wf_h / 2) as isize;
                            let pulse = ((avg_e * gain_pct) / 2500) as isize;
                            fb.draw_ring_aa(vcx * 2, vcy * 2, (disc_r + 3 + pulse) * 2, (disc_r + 1) * 2, accent, 150);
                            fb.draw_circle_aa(vcx * 2, vcy * 2, disc_r * 2, Color::rgb(16, 18, 24));
                            fb.draw_ring_aa(vcx * 2, vcy * 2, (disc_r * 2) - 4, (disc_r * 2) - 6, Color::rgb(46, 52, 66), 140);
                            fb.draw_ring_aa(vcx * 2, vcy * 2, (disc_r * 3) / 2, (disc_r * 3) / 2 - 2, Color::rgb(42, 48, 62), 130);
                            // Rotating specular sheen needle driven by eq_phase (pure integer octant LUT)
                            const ROT_DX: [i64; 16] = [100, 92, 71, 38, 0, -38, -71, -92, -100, -92, -71, -38, 0, 38, 71, 92];
                            const ROT_DY: [i64; 16] = [0, 38, 71, 92, 100, 92, 71, 38, 0, -38, -71, -92, -100, -92, -71, -38];
                            let aidx = if self.playing { (ph as usize) & 15 } else { 2 };
                            let r_len = (disc_r - 3) as i64;
                            let sx1 = vcx as i64 + (ROT_DX[aidx] * r_len) / 100;
                            let sy1 = vcy as i64 + (ROT_DY[aidx] * r_len) / 100;
                            let sx2 = vcx as i64 - (ROT_DX[aidx] * r_len) / 100;
                            let sy2 = vcy as i64 - (ROT_DY[aidx] * r_len) / 100;
                            fb.draw_line_aa(sx2, sy2, sx1, sy1, 14, color::WHITE, 64);
                            fb.draw_circle_aa(vcx * 2, vcy * 2, (disc_r * 2) / 3, accent);
                            fb.draw_circle_aa(vcx * 2, vcy * 2, 5, Color::rgb(18, 20, 28));
                        } else {
                            for bi in 0..bar_count {
                                let src_i = (bi * 48) / bar_count;
                                let raw = base_bars.get(src_i).copied().unwrap_or(14) as u32;
                                let prev = base_bars.get(src_i.saturating_sub(1)).copied().unwrap_or(raw as u8) as u32;
                                let next = base_bars.get((src_i + 1).min(47)).copied().unwrap_or(raw as u8) as u32;
                                let smoothed = (prev + raw * 2 + next) / 4;
                                let wave = if self.playing {
                                    let tri = ((bi as u32).wrapping_mul(5).wrapping_add(ph.wrapping_mul(2))) & 15;
                                    let tri_sym = if tri < 8 { tri } else { 15 - tri };
                                    72u32 + tri_sym * 4
                                } else {
                                    68u32
                                };
                                let pct = ((smoothed.saturating_mul(wave).saturating_mul(gain_pct)) / (100 * 100))
                                    .clamp(10, 94) as usize;
                                // Update peak hold caps smoothly
                                if pct as u8 >= self.peak_caps[bi] {
                                    self.peak_caps[bi] = pct as u8;
                                } else {
                                    self.peak_caps[bi] = self.peak_caps[bi].saturating_sub(3);
                                }
                                let bx = wf_x + bi * slot_w;
                                if bx + bar_w > wf_x + wf_w {
                                    break;
                                }
                                let bh = ((wf_h * pct) / 100).max(4);
                                match self.viz_mode {
                                    VisualizerMode::Bars => {
                                        let by = wf_y + wf_h.saturating_sub(bh);
                                        if bi <= played_bars {
                                            fb.fill_rounded_rect_alpha(
                                                bx,
                                                by,
                                                bar_w,
                                                bh,
                                                1,
                                                if bi == played_bars { accent.lighten(28) } else { accent },
                                                224,
                                            );
                                        } else {
                                            fb.fill_rounded_rect_alpha(bx, by, bar_w, bh, 1, color::WHITE, 46);
                                        }
                                    }
                                    VisualizerMode::Mirror => {
                                        let half = (bh / 2).max(2);
                                        let mid_y = wf_y + wf_h / 2;
                                        let top_y = mid_y.saturating_sub(half);
                                        let col = if bi <= played_bars { accent } else { Color::rgb(138, 178, 255) };
                                        fb.fill_rounded_rect_alpha(bx, top_y, bar_w, half * 2, 1, col, 210);
                                        fb.fill_rect_alpha(bx, mid_y, bar_w, 1, color::WHITE, 90);
                                    }
                                    VisualizerMode::Peak => {
                                        let by = wf_y + wf_h.saturating_sub(bh);
                                        let col = if bi <= played_bars { accent } else { Color::rgb(96, 165, 250) };
                                        fb.fill_rounded_rect_alpha(bx, by, bar_w, bh, 1, col, 196);
                                        let peak_h = ((wf_h * (self.peak_caps[bi] as usize)) / 100).max(bh);
                                        let py = wf_y + wf_h.saturating_sub(peak_h).saturating_sub(2);
                                        fb.fill_rect(bx, py.max(wf_y), bar_w, 2, color::WHITE);
                                    }
                                    VisualizerMode::Vinyl => {}
                                }
                            }
                        }
                    }
                    None => {
                        if let Some(ref pend) = self.pending_plugin {
                            let card_w = vp_w.saturating_sub(28).min(410);
                            let card_h = vp_h.saturating_sub(18).min(196);
                            let cx = vp_x + (vp_w.saturating_sub(card_w)) / 2;
                            let cy = vp_y + (vp_h.saturating_sub(card_h)) / 2;
                            fb.fill_rounded_rect(cx, cy, card_w, card_h, 14, Color::rgb(22, 26, 38));
                            fb.draw_rounded_rect_outline_alpha(cx, cy, card_w, card_h, 14, color::WHITE, 44);

                            let title = i18n::tr("Codec Plugin Required", "需要安装解码插件");
                            fb.draw_str_centered(cx + 12, cy + 16, card_w - 24, title, Color::rgb(255, 196, 78), None);

                            let fname = pend.path.rsplit('/').next().unwrap_or(&pend.path);
                            let info_line = format!("{}  [{}]", fname, pend.codec_desc);
                            fb.draw_str_centered(cx + 12, cy + 40, card_w - 24, &info_line, color::WHITE, None);

                            let spec_desc = codec::find_spec(pend.plugin_id)
                                .map(|s| if zh { s.summary_zh } else { s.summary })
                                .unwrap_or(pend.plugin_id);
                            let pkg_line = format!("Plugin: {}", pend.plugin_id);
                            fb.draw_str_centered(cx + 12, cy + 60, card_w - 24, &pkg_line, Color::rgb(138, 196, 255), None);
                            fb.draw_str_clipped(cx + 14, cy + 80, card_w - 28, spec_desc, Color::rgb(164, 174, 196), None);

                            let btn_lbl = i18n::tr("Install Codec Plugin & Play", "一键安装插件并立即播放");
                            let btn_w = (font::text_width(btn_lbl) + 24).min(card_w - 32);
                            let btn_x = cx + (card_w.saturating_sub(btn_w)) / 2;
                            let btn_y = cy + card_h.saturating_sub(44);
                            let inst_hov = self.hovered == HoverTarget::InstallCard;
                            fb.fill_rounded_rect(
                                btn_x,
                                btn_y,
                                btn_w,
                                28,
                                8,
                                if inst_hov { accent.lighten(20) } else { accent },
                            );
                            if inst_hov {
                                fb.draw_rounded_rect_outline_alpha(btn_x, btn_y, btn_w, 28, 8, color::WHITE, 96);
                            }
                            fb.draw_str_centered(btn_x, btn_y + 9, btn_w, btn_lbl, color::WHITE, None);
                            self.clicks.push(ClickRegion {
                                x: btn_x,
                                y: btn_y,
                                w: btn_w,
                                h: 28,
                                target: ClickTarget::InstallPlugin(pend.plugin_id),
                            });
                        } else {
                            let hint = if zh {
                                "WMOS 影音播放器 — 从左侧媒体库选择音乐、视频或照片"
                            } else {
                                "WMOS Media Player — Choose music, video, or photos from library"
                            };
                            fb.draw_str_centered(vp_x, vp_y + vp_h / 2 - 6, vp_w, hint, Color::rgb(148, 160, 184), None);
                        }
                    }
                }
            }
        }

        // 4. Clean Uncluttered Apple Bottom Transport Bar
        fb.fill_rect(stage_x, ctrl_y, stage_w, CTRL_BAR_H, hud_bg);
        fb.fill_rect_alpha(stage_x, ctrl_y, stage_w, 1, color::WHITE, 22);

        // Compute timeline progress + clean MM:SS timestamps on both ends
        let (progress_pct, left_ts, right_ts) = match &self.active {
            Some(DecodedMedia::Video { probe, frames, .. }) => {
                let total = frames.len().max(1);
                let (cur_ms, total_dur) = self.current_video_pos_ms(probe.duration_ms, total);
                let pct = ((cur_ms as usize) * 100) / (total_dur.max(1) as usize);
                let l = format!("{:02}:{:02}", (cur_ms / 1000) / 60, (cur_ms / 1000) % 60);
                let r = format!("{:02}:{:02}", (total_dur / 1000) / 60, (total_dur / 1000) % 60);
                (pct.min(100), l, r)
            }
            Some(DecodedMedia::Audio { probe, .. }) => {
                let st = audio::stream_status();
                let dur = if st.active && st.duration_ms > 0 { st.duration_ms } else { probe.duration_ms.max(1) };
                let pos = if st.active {
                    st.pos_ms.min(dur)
                } else {
                    ((dur as usize * (self.frame_idx + 1)) / 48) as u32
                };
                let pct = ((pos as usize * 100) / dur as usize).min(100);
                let l = format!("{:02}:{:02}", (pos / 1000) / 60, (pos / 1000) % 60);
                let r = format!("{:02}:{:02}", (dur / 1000) / 60, (dur / 1000) % 60);
                (pct, l, r)
            }
            Some(DecodedMedia::Photo { .. }) => {
                let idxs = self.filtered_indices();
                let pos = idxs
                    .iter()
                    .position(|&i| self.library[i].path == self.selected_path)
                    .map_or(1, |p| p + 1);
                let pct = if idxs.is_empty() { 100 } else { (pos * 100) / idxs.len() };
                (pct.min(100), format!("{}", pos), format!("{}", idxs.len().max(1)))
            }
            None => (0, String::from("00:00"), String::from("00:00")),
        };

        // Row 1: Sleek fb.draw_apple_slider timeline scrubber with MM:SS on both ends
        let ts_pad = 42usize;
        let scrub_y = ctrl_y + 7;
        let bar_x = stage_x + 14 + ts_pad;
        let bar_w = stage_w.saturating_sub(28 + ts_pad * 2).max(24);
        let ts_col = Color::rgb(158, 168, 188);
        ttf::draw_str(fb, stage_x + 14, scrub_y + 2, &left_ts, 11, ts_col, ts_pad);
        let r_tw = ttf::text_width_px(&right_ts, 11);
        ttf::draw_str(
            fb,
            (stage_x + stage_w).saturating_sub(14 + r_tw),
            scrub_y + 2,
            &right_ts,
            11,
            ts_col,
            ts_pad,
        );
        let scrub_hov = self.hovered == HoverTarget::ScrubBar;
        draw_player_scrubber(fb, bar_x, scrub_y, bar_w, progress_pct as u8, accent, scrub_hov);
        self.clicks.push(ClickRegion {
            x: bar_x,
            y: scrub_y.saturating_sub(2),
            w: bar_w,
            h: 18,
            target: ClickTarget::ScrubBar(bar_x, bar_w),
        });

        // Row 2: Centered Apple Transport Cluster (Prev · Play/Pause · Next) + Compact Right Cluster
        let row_cy = ctrl_y + 44;
        let pill_h = 22usize;
        let pill_y = row_cy.saturating_sub(pill_h / 2);

        // Compute compact right cluster from right to left: [1.0x] [Repeat] [Speaker] [Volume Slider]
        let (_, muted, _) = audio::mixer_state();
        let show_vol_slider = !is_photo && stage_w >= 340;
        let vbar_w = if stage_w >= 460 { 70usize } else { 52usize };
        let sp_lbl = speed_label(self.speed_q2);
        let sp_w = (ttf::text_width_px(sp_lbl, 11) + 12).max(34);
        let md_lbl = self.playback_mode.label();
        let md_w = (ttf::text_width_px(md_lbl, 11) + 12).max(36);

        let mut rx = stage_x + stage_w.saturating_sub(14);
        if show_vol_slider {
            rx = rx.saturating_sub(vbar_w);
            let vbar_x = rx;
            let vbar_y = row_cy.saturating_sub(7);
            let eff_vol = if muted { 0u8 } else { self.volume_pct };
            let vol_hov = self.hovered == HoverTarget::VolumeBar;
            draw_player_scrubber(
                fb,
                vbar_x,
                vbar_y,
                vbar_w,
                eff_vol,
                Color::rgb(228, 234, 246),
                vol_hov,
            );
            self.clicks.push(ClickRegion {
                x: vbar_x,
                y: vbar_y.saturating_sub(2),
                w: vbar_w,
                h: 18,
                target: ClickTarget::VolumeBar(vbar_x, vbar_w),
            });
            rx = rx.saturating_sub(6);

            // Mute/Speaker icon button
            let mute_w = 22usize;
            rx = rx.saturating_sub(mute_w);
            let mute_hov = self.hovered == HoverTarget::TransportMute;
            if mute_hov {
                fb.fill_rounded_rect_alpha(rx, pill_y, mute_w, pill_h, 6, color::WHITE, 36);
                fb.draw_rounded_rect_outline_alpha(rx, pill_y, mute_w, pill_h, 6, color::WHITE, 56);
            }
            let spk_col = if muted || self.volume_pct == 0 {
                accent
            } else if mute_hov {
                color::WHITE
            } else {
                Color::rgb(236, 240, 248)
            };
            draw_speaker_glyph(fb, rx + 3, row_cy, muted || self.volume_pct == 0, spk_col);
            self.clicks.push(ClickRegion {
                x: rx,
                y: pill_y,
                w: mute_w,
                h: pill_h,
                target: ClickTarget::ToggleMute,
            });
            rx = rx.saturating_sub(8);
        }

        // Single Repeat/Mode pill
        if rx > stage_x + 150 {
            rx = rx.saturating_sub(md_w);
            let md_hov = self.hovered == HoverTarget::TransportRepeat;
            let md_active = self.playback_mode != PlaybackMode::Off;
            let (bg, alpha, fg) = if md_active {
                (accent, if md_hov { 76u8 } else { 44u8 }, Color::rgb(255, 134, 152))
            } else if md_hov {
                (color::WHITE, 42u8, color::WHITE)
            } else {
                (color::WHITE, 18u8, Color::rgb(174, 184, 202))
            };
            fb.fill_rounded_rect_alpha(rx, pill_y, md_w, pill_h, 6, bg, alpha);
            if md_hov {
                fb.draw_rounded_rect_outline_alpha(rx, pill_y, md_w, pill_h, 6, color::WHITE, 64);
            }
            let tw = ttf::text_width_px(md_lbl, 11);
            ttf::draw_str(fb, rx + md_w.saturating_sub(tw) / 2, pill_y + if use_ttf { 5 } else { 7 }, md_lbl, 11, fg, md_w);
            self.clicks.push(ClickRegion {
                x: rx,
                y: pill_y,
                w: md_w,
                h: pill_h,
                target: ClickTarget::CycleMode,
            });
            rx = rx.saturating_sub(6);
        }

        // Single 1.0x Speed pill
        if rx > stage_x + 140 {
            rx = rx.saturating_sub(sp_w);
            let sp_hov = self.hovered == HoverTarget::TransportSpeed;
            let sp_mod = self.speed_q2 != 4;
            let (bg, alpha, fg) = if sp_mod {
                (accent, if sp_hov { 76u8 } else { 44u8 }, Color::rgb(255, 134, 152))
            } else if sp_hov {
                (color::WHITE, 42u8, color::WHITE)
            } else {
                (color::WHITE, 18u8, Color::rgb(194, 204, 222))
            };
            fb.fill_rounded_rect_alpha(rx, pill_y, sp_w, pill_h, 6, bg, alpha);
            if sp_hov {
                fb.draw_rounded_rect_outline_alpha(rx, pill_y, sp_w, pill_h, 6, color::WHITE, 64);
            }
            let tw = ttf::text_width_px(sp_lbl, 11);
            ttf::draw_str(fb, rx + sp_w.saturating_sub(tw) / 2, pill_y + if use_ttf { 5 } else { 7 }, sp_lbl, 11, fg, sp_w);
            self.clicks.push(ClickRegion {
                x: rx,
                y: pill_y,
                w: sp_w,
                h: pill_h,
                target: ClickTarget::CycleSpeed,
            });
            rx = rx.saturating_sub(12);
        }

        // Centered Apple Transport Cluster: [Prev]  (Play/Pause)  [Next]
        let prev_w = 28usize;
        let play_d = 32usize;
        let next_w = 28usize;
        let t_gap = 10usize;
        let cluster_w = prev_w + t_gap + play_d + t_gap + next_w;
        let ideal_cx = stage_x + stage_w.saturating_sub(cluster_w) / 2;
        let cluster_x = ideal_cx.min(rx.saturating_sub(cluster_w)).max(stage_x + 12);

        // Optional Photo Slideshow button + Interval selector (2s/3s/5s/10s) on far left
        if is_photo && cluster_x >= stage_x + 64 {
            let sl_lbl = if self.slideshow { i18n::tr("Slide*", "幻灯*") } else { i18n::tr("Slide", "幻灯") };
            let sl_w = (ttf::text_width_px(sl_lbl, 11) + 14).max(44);
            let sl_x = stage_x + 14;
            if sl_x + sl_w + 8 <= cluster_x {
                let hov = self.hovered == HoverTarget::TransportSlideshow;
                draw_frosted_pill(fb, sl_x, pill_y, sl_w, pill_h, sl_lbl, self.slideshow, hov);
                self.clicks.push(ClickRegion {
                    x: sl_x,
                    y: pill_y,
                    w: sl_w,
                    h: pill_h,
                    target: ClickTarget::ToggleSlideshow,
                });
                let iv_lbl = format!("{}s", self.slideshow_secs);
                let iv_w = (ttf::text_width_px(&iv_lbl, 10) + 10).max(26);
                let iv_x = sl_x + sl_w + 5;
                if iv_x + iv_w + 6 <= cluster_x {
                    let iv_hov = self.hovered == HoverTarget::TransportSlideshowInterval;
                    draw_frosted_pill(fb, iv_x, pill_y, iv_w, pill_h, &iv_lbl, false, iv_hov);
                    self.clicks.push(ClickRegion {
                        x: iv_x,
                        y: pill_y,
                        w: iv_w,
                        h: pill_h,
                        target: ClickTarget::CycleSlideshowInterval,
                    });
                }
            }
        }

        // Prev button
        let prev_x = cluster_x;
        let prev_y = row_cy.saturating_sub(14);
        let prev_hov = self.hovered == HoverTarget::TransportPrev;
        if prev_hov {
            fb.draw_circle_aa_alpha((prev_x + 14) as isize * 2, row_cy as isize * 2, 26, color::WHITE, 38);
        }
        draw_prev_glyph(fb, prev_x + 14, row_cy, if prev_hov { color::WHITE } else { Color::rgb(212, 220, 236) });
        self.clicks.push(ClickRegion {
            x: prev_x,
            y: prev_y,
            w: prev_w,
            h: 28,
            target: ClickTarget::PrevItem,
        });

        // Prominent Circular Play/Pause button (32x32 crisp white Apple button)
        let play_x = prev_x + prev_w + t_gap;
        let play_y = row_cy.saturating_sub(play_d / 2);
        let play_hov = self.hovered == HoverTarget::TransportPlay;
        let pcx2 = (play_x + play_d / 2) as isize * 2;
        let pcy2 = row_cy as isize * 2;
        fb.draw_circle_aa_alpha(pcx2, pcy2 + 3, 33, Color::rgb(0, 0, 0), 82);
        fb.draw_circle_radial_aa(
            pcx2,
            pcy2,
            if play_hov { 33 } else { 31 },
            color::WHITE,
            if play_hov { Color::rgb(246, 248, 255) } else { Color::rgb(228, 234, 244) },
            255,
        );
        if play_hov {
            fb.draw_ring_aa(pcx2, pcy2, 34, 32, color::WHITE, 96);
        }
        let glyph_dark = Color::rgb(18, 20, 28);
        if self.playing {
            draw_pause_glyph(fb, play_x + play_d / 2, row_cy, 6, glyph_dark);
        } else {
            draw_play_glyph(fb, play_x + play_d / 2, row_cy, 6, glyph_dark);
        }
        self.clicks.push(ClickRegion {
            x: play_x,
            y: play_y,
            w: play_d,
            h: play_d,
            target: ClickTarget::TogglePlay,
        });

        // Next button
        let next_x = play_x + play_d + t_gap;
        let next_y = row_cy.saturating_sub(14);
        let next_hov = self.hovered == HoverTarget::TransportNext;
        if next_hov {
            fb.draw_circle_aa_alpha((next_x + 14) as isize * 2, row_cy as isize * 2, 26, color::WHITE, 38);
        }
        draw_next_glyph(fb, next_x + 14, row_cy, if next_hov { color::WHITE } else { Color::rgb(212, 220, 236) });
        self.clicks.push(ClickRegion {
            x: next_x,
            y: next_y,
            w: next_w,
            h: 28,
            target: ClickTarget::NextItem,
        });
    }

    #[allow(clippy::too_many_arguments)]
    fn render_up_next_drawer(
        &mut self,
        fb: &mut Framebuffer,
        qx: usize,
        qy: usize,
        qw: usize,
        qh: usize,
        accent: Color,
        use_ttf: bool,
    ) {
        fb.draw_soft_shadow(qx, qy, qw, qh, 12, 10, 4, 110);
        fb.fill_rounded_rect_alpha(qx, qy, qw, qh, 12, Color::rgb(22, 25, 35), 232);
        fb.draw_rounded_rect_outline_alpha(qx, qy, qw, qh, 12, color::WHITE, 34);

        // Header: Up Next + Clear button
        let hdr = i18n::tr("Up Next", "待播队列");
        ttf::draw_str(fb, qx + 10, qy + 8, hdr, 12, color::WHITE, qw.saturating_sub(58));
        if !self.queue.is_empty() {
            let clr_lbl = i18n::tr("Clear", "清空");
            let clr_w = (ttf::text_width_px(clr_lbl, 10) + 10).max(34);
            let clr_x = qx + qw.saturating_sub(clr_w + 8);
            let clr_hov = self.hovered == HoverTarget::QueueClear;
            fb.fill_rounded_rect_alpha(
                clr_x,
                qy + 6,
                clr_w,
                18,
                6,
                if clr_hov { accent } else { color::WHITE },
                if clr_hov { 210 } else { 24 },
            );
            let tw = ttf::text_width_px(clr_lbl, 10);
            ttf::draw_str(fb, clr_x + clr_w.saturating_sub(tw) / 2, qy + 9, clr_lbl, 10, color::WHITE, clr_w);
            self.clicks.push(ClickRegion {
                x: clr_x,
                y: qy + 6,
                w: clr_w,
                h: 18,
                target: ClickTarget::ClearQueue,
            });
        }
        fb.fill_rect_alpha(qx + 8, qy + 28, qw.saturating_sub(16), 1, color::WHITE, 26);

        let mut ry = qy + 34;
        // Now Playing entry
        let np = self.now_playing();
        if np.active && ry + 34 <= qy + qh {
            fb.fill_rounded_rect_alpha(qx + 6, ry, qw.saturating_sub(12), 30, 7, accent, 46);
            ttf::draw_str(fb, qx + 12, ry + 3, i18n::tr("NOW PLAYING", "正在播放"), 9, Color::rgb(255, 148, 166), qw.saturating_sub(24));
            let shown = fit_label_ellipsis_ttf(&np.title, qw.saturating_sub(24), 11);
            ttf::draw_str(fb, qx + 12, ry + 14, &shown, 11, color::WHITE, qw.saturating_sub(24));
            ry += 36;
        }

        if self.queue.is_empty() {
            ttf::draw_str(
                fb,
                qx + 10,
                ry + 6,
                i18n::tr("Click +Q in Library to queue", "点击左侧 +Q 加入待播"),
                10,
                Color::rgb(138, 148, 170),
                qw.saturating_sub(20),
            );
            return;
        }

        for (qi, path) in self.queue.iter().enumerate() {
            if ry + 26 > qy + qh.saturating_sub(6) {
                break;
            }
            let hov = self.hovered == HoverTarget::QueueItem(qi);
            if hov {
                fb.fill_rounded_rect_alpha(qx + 6, ry, qw.saturating_sub(12), 24, 6, color::WHITE, 28);
            }
            let leaf = path.rsplit('/').next().unwrap_or(path.as_str());
            let line = format!("{}. {}", qi + 1, leaf);
            let shown = fit_label_ellipsis_ttf(&line, qw.saturating_sub(20), 11);
            ttf::draw_str(
                fb,
                qx + 10,
                ry + if use_ttf { 5 } else { 7 },
                &shown,
                11,
                if hov { color::WHITE } else { Color::rgb(206, 214, 230) },
                qw.saturating_sub(20),
            );
            self.clicks.push(ClickRegion {
                x: qx + 6,
                y: ry,
                w: qw.saturating_sub(12),
                h: 24,
                target: ClickTarget::PlayQueueIdx(qi),
            });
            ry += 26;
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn render_mini_player(
        &mut self,
        fb: &mut Framebuffer,
        ox: usize,
        oy: usize,
        cw: usize,
        ch: usize,
        accent: Color,
        use_ttf: bool,
    ) {
        let card_w = cw.saturating_sub(24).min(540);
        let card_h = ch.saturating_sub(24).min(126);
        let cx = ox + cw.saturating_sub(card_w) / 2;
        let cy = oy + ch.saturating_sub(card_h) / 2;

        fb.draw_soft_shadow(cx, cy, card_w, card_h, 16, 14, 6, 130);
        fb.draw_glass_panel(cx, cy, card_w, card_h, 16, Color::rgb(22, 26, 36), 232, color::WHITE, 38, true);

        let art_sz = card_h.saturating_sub(24).clamp(48, 80);
        let art_x = cx + 12;
        let art_y = cy + (card_h.saturating_sub(art_sz)) / 2;
        if let Some(DecodedMedia::Audio { audio: aud, .. }) = &self.active {
            if !aud.meta.cover_pixels.is_empty() && aud.meta.cover_w > 0 && aud.meta.cover_h > 0 {
                draw_scaled_rounded_canvas(fb, art_x, art_y, art_sz, art_sz, 10, &aud.meta.cover_pixels, aud.meta.cover_w, aud.meta.cover_h);
            } else if !crate::gfx::wallpaper::draw_album_art_thumb(fb, art_x, art_y, art_sz, art_sz, 10) {
                fb.fill_rounded_gradient_v(art_x, art_y, art_sz, art_sz, 10, Color::rgb(176, 36, 74), Color::rgb(46, 22, 58));
            }
        } else {
            fb.fill_rounded_gradient_v(art_x, art_y, art_sz, art_sz, 10, Color::rgb(52, 92, 168), Color::rgb(28, 36, 62));
        }

        let info_x = art_x + art_sz + 14;
        let full_lbl = i18n::tr("Full", "完整");
        let full_w = (ttf::text_width_px(full_lbl, 11) + 14).max(40);
        let full_x = cx + card_w.saturating_sub(full_w + 12);
        let full_y = cy + 12;
        let full_hov = self.hovered == HoverTarget::ToolbarToggleMini;
        fb.fill_rounded_rect_alpha(full_x, full_y, full_w, 22, 7, color::WHITE, if full_hov { 46 } else { 22 });
        let ftw = ttf::text_width_px(full_lbl, 11);
        ttf::draw_str(fb, full_x + full_w.saturating_sub(ftw) / 2, full_y + if use_ttf { 5 } else { 7 }, full_lbl, 11, color::WHITE, full_w);
        self.clicks.push(ClickRegion {
            x: full_x,
            y: full_y,
            w: full_w,
            h: 22,
            target: ClickTarget::ToggleMini,
        });

        let np = self.now_playing();
        let title = if np.active { np.title.as_str() } else { i18n::tr("Apple Music Mini", "迷你播放器") };
        let sub = if np.active { np.subtitle.as_str() } else { i18n::tr("Select media to play", "选择媒体播放") };
        let text_w = full_x.saturating_sub(info_x + 8);
        ttf::draw_str(fb, info_x, cy + 12, &fit_label_ellipsis_ttf(title, text_w, 14), 14, color::WHITE, text_w);
        ttf::draw_str(fb, info_x, cy + 30, &fit_label_ellipsis_ttf(sub, text_w, 11), 11, Color::rgb(164, 174, 196), text_w);

        // Sleek 3px Mini scrubber slider
        let bar_x = info_x;
        let bar_w = (cx + card_w).saturating_sub(info_x + 14).max(32);
        let bar_y = cy + 50;
        let scrub_hov = self.hovered == HoverTarget::ScrubBar;
        draw_player_scrubber(fb, bar_x, bar_y, bar_w, np.progress_pct.min(100) as u8, accent, scrub_hov);
        self.clicks.push(ClickRegion {
            x: bar_x,
            y: bar_y.saturating_sub(2),
            w: bar_w,
            h: 18,
            target: ClickTarget::ScrubBar(bar_x, bar_w),
        });

        // Compact Transport (Prev · Play/Pause · Next)
        let t_cy = cy + card_h.saturating_sub(24);
        let prev_x = info_x;
        let play_x = prev_x + 34;
        let next_x = play_x + 38;
        draw_prev_glyph(fb, prev_x + 12, t_cy, Color::rgb(212, 220, 236));
        self.clicks.push(ClickRegion {
            x: prev_x,
            y: t_cy.saturating_sub(12),
            w: 24,
            h: 24,
            target: ClickTarget::PrevItem,
        });
        fb.draw_circle_aa((play_x + 14) as isize * 2, t_cy as isize * 2, 28, color::WHITE);
        let dark = Color::rgb(18, 20, 28);
        if self.playing {
            draw_pause_glyph(fb, play_x + 14, t_cy, 5, dark);
        } else {
            draw_play_glyph(fb, play_x + 14, t_cy, 5, dark);
        }
        self.clicks.push(ClickRegion {
            x: play_x,
            y: t_cy.saturating_sub(14),
            w: 28,
            h: 28,
            target: ClickTarget::TogglePlay,
        });
        draw_next_glyph(fb, next_x + 12, t_cy, Color::rgb(212, 220, 236));
        self.clicks.push(ClickRegion {
            x: next_x,
            y: t_cy.saturating_sub(12),
            w: 24,
            h: 24,
            target: ClickTarget::NextItem,
        });
    }
}

fn draw_heart_glyph(fb: &mut Framebuffer, cx: usize, cy: usize, filled: bool, col: Color) {
    let lx = (cx.saturating_sub(2)) as isize * 2;
    let rx = (cx + 2) as isize * 2;
    let ty = (cy.saturating_sub(1)) as isize * 2;
    if filled {
        fb.draw_circle_aa(lx, ty, 5, col);
        fb.draw_circle_aa(rx, ty, 5, col);
        let cx_q4 = (cx as i64) * 16 + 8;
        let cy_q4 = (cy as i64) * 16 + 8;
        fb.fill_rounded_triangle_aa(
            (cx_q4 - 68, cy_q4 - 6),
            (cx_q4 + 68, cy_q4 - 6),
            (cx_q4, cy_q4 + 72),
            10,
            col,
            252,
        );
    } else {
        icons::draw_sf_symbol(
            fb,
            cx.saturating_sub(7),
            cy.saturating_sub(7),
            14,
            icons::SfSymbolKind::StarOutline,
            col,
        );
    }
}

fn gcd_usize(mut a: usize, mut b: usize) -> usize {
    while b != 0 {
        let r = a % b;
        a = b;
        b = r;
    }
    a
}

#[allow(clippy::too_many_arguments)]
fn draw_scaled_photo_zoom(
    fb: &mut Framebuffer,
    vx: usize,
    vy: usize,
    vw: usize,
    vh: usize,
    pixels: &[Color],
    sw: usize,
    sh: usize,
    rotation_q: u8,
    zoom: PhotoZoom,
) {
    if zoom == PhotoZoom::Fit {
        draw_scaled_canvas(fb, vx, vy, vw, vh, pixels, sw, sh, rotation_q);
        return;
    }
    if sw == 0 || sh == 0 || pixels.len() < sw.saturating_mul(sh) {
        return;
    }
    let (eff_w, eff_h) = if (rotation_q & 1) == 1 { (sh, sw) } else { (sw, sh) };
    let scale = if zoom == PhotoZoom::Pct200 { 2usize } else { 1usize };
    let full_w = eff_w.saturating_mul(scale);
    let full_h = eff_h.saturating_mul(scale);
    let dw = full_w.min(vw);
    let dh = full_h.min(vh);
    let dx0 = vx + (vw.saturating_sub(dw)) / 2;
    let dy0 = vy + (vh.saturating_sub(dh)) / 2;
    let crop_x0 = full_w.saturating_sub(dw) / 2;
    let crop_y0 = full_h.saturating_sub(dh) / 2;

    fb.draw_rect_outline(
        dx0.saturating_sub(1),
        dy0.saturating_sub(1),
        dw + 2,
        dh + 2,
        1,
        Color::rgb(44, 50, 66),
    );
    for y in 0..dh {
        let ey = ((crop_y0 + y) / scale).min(eff_h - 1);
        for x in 0..dw {
            let ex = ((crop_x0 + x) / scale).min(eff_w - 1);
            let (sx, sy) = match rotation_q & 3 {
                1 => (ey.min(sw - 1), sh.saturating_sub(1 + ex.min(sh - 1))),
                2 => (sw.saturating_sub(1 + ex.min(sw - 1)), sh.saturating_sub(1 + ey.min(sh - 1))),
                3 => (sw.saturating_sub(1 + ey.min(sw - 1)), ex.min(sh - 1)),
                _ => (ex.min(sw - 1), ey.min(sh - 1)),
            };
            fb.put_pixel(dx0 + x, dy0 + y, pixels[sy * sw + sx]);
        }
    }
}

fn draw_play_glyph(fb: &mut Framebuffer, cx: usize, cy: usize, half_h: usize, col: Color) {
    icons::draw_play_tri_aa(fb, cx, cy, half_h, col);
}

fn draw_pause_glyph(fb: &mut Framebuffer, cx: usize, cy: usize, half_h: usize, col: Color) {
    icons::draw_pause_bars_aa(fb, cx, cy, half_h, col);
}

fn draw_prev_glyph(fb: &mut Framebuffer, cx: usize, cy: usize, col: Color) {
    // Crisp analytical SDF double left-pointing rounded triangles (<<) with clean inter-triangle spacing
    let hh = 5i64;
    let cx_q4 = (cx as i64) * 16 + 8;
    let cy_q4 = (cy as i64) * 16 + 8;
    let cr = ((hh * 16 * 16) / 100).max(6);
    let tri_w = (hh * 17).max(28);
    let tri_hh = (hh * 12).max(20);
    let half_shift = (tri_w + 24) / 2;
    for offset in [-half_shift, half_shift] {
        let bx = cx_q4 + offset;
        let p0 = (bx + tri_w / 2 - cr, cy_q4 - tri_hh + cr);
        let p1 = (bx - tri_w / 2 + cr, cy_q4);
        let p2 = (bx + tri_w / 2 - cr, cy_q4 + tri_hh - cr);
        fb.fill_rounded_triangle_aa(p0, p1, p2, cr, col, 252);
    }
}

fn draw_next_glyph(fb: &mut Framebuffer, cx: usize, cy: usize, col: Color) {
    // Crisp analytical SDF double right-pointing rounded triangles (>>), exact mirror of draw_prev_glyph
    let hh = 5i64;
    let cx_q4 = (cx as i64) * 16 + 8;
    let cy_q4 = (cy as i64) * 16 + 8;
    let cr = ((hh * 16 * 16) / 100).max(6);
    let tri_w = (hh * 17).max(28);
    let tri_hh = (hh * 12).max(20);
    let half_shift = (tri_w + 24) / 2;
    for offset in [-half_shift, half_shift] {
        let bx = cx_q4 + offset;
        let p0 = (bx - tri_w / 2 + cr, cy_q4 - tri_hh + cr);
        let p1 = (bx + tri_w / 2 - cr, cy_q4);
        let p2 = (bx - tri_w / 2 + cr, cy_q4 + tri_hh - cr);
        fb.fill_rounded_triangle_aa(p0, p1, p2, cr, col, 252);
    }
}

fn draw_speaker_glyph(fb: &mut Framebuffer, x: usize, cy: usize, muted: bool, col: Color) {
    let sz = 16usize;
    let sy = cy.saturating_sub(sz / 2);
    icons::draw_sf_symbol(fb, x, sy, sz, icons::SfSymbolKind::SpeakerWave, col);
    if muted {
        let x0 = ((x + 2) as i64) * 16 + 8;
        let y0 = ((sy + 2) as i64) * 16 + 8;
        let x1 = ((x + sz - 2) as i64) * 16 + 8;
        let y1 = ((sy + sz - 2) as i64) * 16 + 8;
        fb.draw_capsule_seg_aa(x0, y0, x1, y1, 10, Color::rgb(255, 69, 58), 244);
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_scaled_rounded_canvas(
    fb: &mut Framebuffer,
    dx0: usize,
    dy0: usize,
    dw: usize,
    dh: usize,
    radius: usize,
    pixels: &[Color],
    sw: usize,
    sh: usize,
) {
    if sw == 0 || sh == 0 || dw == 0 || dh == 0 || pixels.len() < sw.saturating_mul(sh) {
        return;
    }
    let r = radius.min(dw / 2).min(dh / 2);
    let r2 = (r * r) as isize;
    for y in 0..dh {
        let sy = (((y as u64) * (sh as u64)) / (dh as u64)).min((sh - 1) as u64) as usize;
        for x in 0..dw {
            let cx = if x < r {
                r - x
            } else if x >= dw.saturating_sub(r) {
                x + 1 - (dw - r)
            } else {
                0
            };
            let cy = if y < r {
                r - y
            } else if y >= dh.saturating_sub(r) {
                y + 1 - (dh - r)
            } else {
                0
            };
            if cx > 0 && cy > 0 && ((cx * cx + cy * cy) as isize) > r2 {
                continue;
            }
            let sx = (((x as u64) * (sw as u64)) / (dw as u64)).min((sw - 1) as u64) as usize;
            fb.put_pixel(dx0 + x, dy0 + y, pixels[sy * sw + sx]);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_scaled_canvas(
    fb: &mut Framebuffer,
    vx: usize,
    vy: usize,
    vw: usize,
    vh: usize,
    pixels: &[Color],
    sw: usize,
    sh: usize,
    rotation_q: u8,
) {
    if sw == 0 || sh == 0 || pixels.len() < sw.saturating_mul(sh) {
        return;
    }
    let (eff_w, eff_h) = if (rotation_q & 1) == 1 { (sh, sw) } else { (sw, sh) };

    // Letterbox aspect-preserving fit inside (vw, vh)
    let (dw, dh) = if (eff_w as u64) * (vh as u64) >= (eff_h as u64) * (vw as u64) {
        let w = vw;
        let h = (((eff_h as u64) * (vw as u64)) / (eff_w as u64)).clamp(1, vh as u64) as usize;
        (w, h)
    } else {
        let h = vh;
        let w = (((eff_w as u64) * (vh as u64)) / (eff_h as u64)).clamp(1, vw as u64) as usize;
        (w, h)
    };
    let dx0 = vx + (vw.saturating_sub(dw)) / 2;
    let dy0 = vy + (vh.saturating_sub(dh)) / 2;

    // Subtle dark cinema border around frame
    fb.draw_rect_outline(
        dx0.saturating_sub(1),
        dy0.saturating_sub(1),
        dw + 2,
        dh + 2,
        1,
        Color::rgb(44, 50, 66),
    );

    for y in 0..dh {
        let ey = ((y as u64 * eff_h as u64) / dh as u64) as usize;
        for x in 0..dw {
            let ex = ((x as u64 * eff_w as u64) / dw as u64) as usize;
            let (sx, sy) = match rotation_q & 3 {
                1 => (ey.min(sw - 1), sh.saturating_sub(1 + ex.min(sh - 1))),
                2 => (sw.saturating_sub(1 + ex.min(sw - 1)), sh.saturating_sub(1 + ey.min(sh - 1))),
                3 => (sw.saturating_sub(1 + ey.min(sw - 1)), ex.min(sh - 1)),
                _ => (ex.min(sw - 1), ey.min(sh - 1)),
            };
            let col = pixels[sy * sw + sx];
            fb.put_pixel(dx0 + x, dy0 + y, col);
        }
    }
}

/// Draws a refined Apple Music `3px` rounded playback/volume scrubber track with a sleek
/// subtle circular thumb knob (`9px` resting, expanding to `11px` with soft accent halo on hover).
fn draw_player_scrubber(
    fb: &mut Framebuffer,
    x: usize,
    y: usize,
    w: usize,
    pct: u8,
    accent: Color,
    hovered: bool,
) {
    if w < 14 {
        return;
    }
    let cy = y + 7;
    let track_y = cy.saturating_sub(1);
    let track_h = 3usize;

    // 3px rounded background track
    fb.fill_rounded_rect_alpha(
        x,
        track_y,
        w,
        track_h,
        1,
        color::WHITE,
        if hovered { 54 } else { 36 },
    );

    let p = pct.min(100) as usize;
    let pad = 5usize;
    let travel = w.saturating_sub(pad * 2);
    let knob_cx = x + pad + (travel.saturating_mul(p)) / 100;
    let fill_w = knob_cx.saturating_sub(x).min(w);
    if fill_w >= 2 {
        let active_col = if hovered { accent.lighten(18) } else { accent };
        if hovered {
            fb.fill_rounded_rect_alpha(
                x,
                track_y.saturating_sub(1),
                fill_w,
                5,
                2,
                active_col,
                46,
            );
        }
        fb.fill_rounded_rect_alpha(x, track_y, fill_w, track_h, 1, active_col, 248);
    }

    // Subtle circular Apple thumb (9px resting -> 11px with soft highlight ring on hover/drag)
    let cx2 = knob_cx as isize * 2;
    let cy2 = cy as isize * 2;
    let r2 = if hovered { 11isize } else { 9isize };
    if hovered {
        fb.draw_ring_aa(cx2, cy2, r2 + 4, r2 + 1, accent, 78);
    }
    fb.draw_circle_aa_alpha(
        cx2,
        cy2 + 2,
        r2 + 1,
        Color::rgb(0, 0, 0),
        if hovered { 64 } else { 46 },
    );
    fb.draw_circle_radial_aa(
        cx2,
        cy2,
        r2,
        color::WHITE,
        if hovered {
            Color::rgb(248, 250, 255)
        } else {
            Color::rgb(234, 238, 246)
        },
        255,
    );
    fb.draw_ring_aa(cx2, cy2, r2 + 1, r2, Color::rgb(0, 0, 0), 42);
}

fn trim_ellipsis_tail(out: &mut String) {
    while let Some(ch) = out.chars().last() {
        if ch.is_ascii_whitespace() || matches!(ch, '.' | '\u{00B7}' | ',' | '-' | '/') {
            out.pop();
        } else {
            break;
        }
    }
}

#[inline]
fn ellipsis_token_ttf(px_size: u16) -> &'static str {
    if ttf::info().is_some() || ttf::has_cjk_ttf() {
        if ttf::get_glyph('\u{2026}', px_size).is_some() {
            "\u{2026}"
        } else {
            "..."
        }
    } else {
        "\u{2026}"
    }
}

fn fit_label_ellipsis(s: &str, max_w: usize) -> String {
    if font::text_width(s) <= max_w {
        return String::from(s);
    }
    let ell = "\u{2026}";
    let ell_w = font::text_width(ell);
    if max_w < ell_w {
        return String::new();
    }
    let budget = max_w.saturating_sub(ell_w);
    let mut out = String::new();
    let mut used = 0usize;
    for ch in s.chars() {
        let cw = font::char_width(ch);
        if used + cw > budget {
            break;
        }
        out.push(ch);
        used += cw;
    }
    trim_ellipsis_tail(&mut out);
    out.push_str(ell);
    out
}

fn fit_label_ellipsis_ttf(s: &str, max_w: usize, px_size: u16) -> String {
    if ttf::text_width_px(s, px_size) <= max_w {
        return String::from(s);
    }
    let ell = ellipsis_token_ttf(px_size);
    let ell_w = ttf::text_width_px(ell, px_size);
    if max_w < ell_w {
        return String::new();
    }
    let budget = max_w.saturating_sub(ell_w);
    let mut out = String::new();
    let mut used = 0usize;
    let mut enc = [0u8; 4];
    for ch in s.chars() {
        let cw = ttf::text_width_px(ch.encode_utf8(&mut enc), px_size);
        if used + cw > budget {
            break;
        }
        out.push(ch);
        used += cw;
    }
    trim_ellipsis_tail(&mut out);
    out.push_str(ell);
    out
}

fn format_audio_subtitle(
    artist: &str,
    codec: &str,
    sample_rate: u32,
    channels: u16,
    max_w: usize,
    px_size: u16,
) -> String {
    let sr_disp = if (sample_rate % 1000) / 100 > 0 {
        format!("{}.{} kHz", sample_rate / 1000, (sample_rate % 1000) / 100)
    } else {
        format!("{} kHz", sample_rate / 1000)
    };
    let ch_lbl = match channels {
        1 => String::from("Mono"),
        2 => String::from("Stereo"),
        n => format!("{}ch", n),
    };
    let core = format!("{} \u{00B7} {} \u{00B7} {}", codec, sr_disp, ch_lbl);
    if !artist.is_empty() {
        let with_artist = format!("{} \u{00B7} {}", artist, core);
        if ttf::text_width_px(&with_artist, px_size) <= max_w {
            return with_artist;
        }
    }
    if ttf::text_width_px(&core, px_size) <= max_w {
        return core;
    }
    let compact = format!("{} \u{00B7} {}", codec, sr_disp);
    if ttf::text_width_px(&compact, px_size) <= max_w {
        return compact;
    }
    fit_label_ellipsis_ttf(&compact, max_w, px_size)
}

/// Maximum positive/negative A/V sync tolerance (ms) for immediate frame presentation.
#[allow(dead_code)]
pub const AV_SYNC_PRESENT_TOLERANCE_MS: i64 = 20;
/// Negative drift threshold (ms) below which late video frames are dropped to catch up to audio.
#[allow(dead_code)]
pub const AV_SYNC_DROP_THRESHOLD_MS: i64 = -25;

/// Presentation scheduling decision returned by [`AvSyncClock::evaluate_video_frame`].
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AvSyncDecision {
    Present,
    Hold(u64),
    DropFrame,
}

/// Pure-integer audio-master PTS A/V synchronization clock and drift controller.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AvSyncClock {
    pub audio_pts_ms: u64,
    pub video_pts_ms: u64,
    pub drift_ms: i64,
    pub dropped_frames: u64,
    pub held_frames: u64,
    pub presented_frames: u64,
}

impl AvSyncClock {
    /// Creates a zeroed A/V sync clock at PTS `0 ms`.
    #[allow(dead_code)]
    pub const fn new() -> Self {
        Self {
            audio_pts_ms: 0,
            video_pts_ms: 0,
            drift_ms: 0,
            dropped_frames: 0,
            held_frames: 0,
            presented_frames: 0,
        }
    }

    /// Resets timestamps, drift, and frame counters to zero.
    #[allow(dead_code)]
    pub fn reset(&mut self) {
        *self = Self::new();
    }

    /// Advances the master audio clock by `samples` frames played at `sample_rate_hz` using pure integer arithmetic.
    #[allow(dead_code)]
    pub fn advance_audio_samples(&mut self, samples: u64, sample_rate_hz: u32) {
        if sample_rate_hz == 0 || samples == 0 {
            return;
        }
        let delta_ms = ((samples as u128).saturating_mul(1000) / (sample_rate_hz as u128)) as u64;
        self.audio_pts_ms = self.audio_pts_ms.saturating_add(delta_ms);
    }

    /// Evaluates whether a decoded video frame at `frame_pts_ms` (duration `frame_dur_ms`) should be
    /// presented (`±20ms` sync window), held (`drift > +frame_dur_ms`), or dropped (`drift < -25ms`).
    #[allow(dead_code)]
    pub fn evaluate_video_frame(&mut self, frame_pts_ms: u64, frame_dur_ms: u64) -> AvSyncDecision {
        let drift: i64 = if frame_pts_ms >= self.audio_pts_ms {
            let diff = frame_pts_ms - self.audio_pts_ms;
            diff.min(i64::MAX as u64) as i64
        } else {
            let diff = self.audio_pts_ms - frame_pts_ms;
            -(diff.min(i64::MAX as u64) as i64)
        };

        self.video_pts_ms = frame_pts_ms;
        self.drift_ms = drift;

        let hold_threshold = frame_dur_ms
            .max(AV_SYNC_PRESENT_TOLERANCE_MS as u64)
            .min(i64::MAX as u64) as i64;

        if drift < AV_SYNC_DROP_THRESHOLD_MS {
            self.dropped_frames = self.dropped_frames.saturating_add(1);
            AvSyncDecision::DropFrame
        } else if drift > hold_threshold {
            self.held_frames = self.held_frames.saturating_add(1);
            AvSyncDecision::Hold(drift as u64)
        } else {
            self.presented_frames = self.presented_frames.saturating_add(1);
            AvSyncDecision::Present
        }
    }
}

/// Self-test verifying integer audio sample PTS advancement and Present/Hold/DropFrame A/V sync decisions.
#[allow(dead_code)]
pub fn av_sync_selftest() -> bool {
    let mut clk = AvSyncClock::new();

    // Advance 4800 samples at 48 kHz -> exactly 100 ms master audio clock.
    clk.advance_audio_samples(4_800, 48_000);
    if clk.audio_pts_ms != 100 {
        return false;
    }

    // Zero-sample-rate guard must be a safe no-op.
    clk.advance_audio_samples(4_800, 0);
    if clk.audio_pts_ms != 100 {
        return false;
    }

    // 1. Exact sync (drift = 0 ms) -> Present.
    if clk.evaluate_video_frame(100, 33) != AvSyncDecision::Present || clk.drift_ms != 0 {
        return false;
    }

    // 2. Slightly early within ±20 ms (drift = +15 ms) -> Present.
    if clk.evaluate_video_frame(115, 33) != AvSyncDecision::Present || clk.drift_ms != 15 {
        return false;
    }

    // 3. Early beyond +frame_dur (drift = +50 ms > 33 ms) -> Hold(50).
    if clk.evaluate_video_frame(150, 33) != AvSyncDecision::Hold(50) || clk.drift_ms != 50 {
        return false;
    }

    // 4. Late beyond -25 ms (drift = -40 ms) -> DropFrame to catch up.
    if clk.evaluate_video_frame(60, 33) != AvSyncDecision::DropFrame || clk.drift_ms != -40 {
        return false;
    }

    // 5. Advance audio by 50 ms (2400 samples @ 48 kHz -> 150 ms) so previously held frame now presents cleanly.
    clk.advance_audio_samples(2_400, 48_000);
    if clk.audio_pts_ms != 150
        || clk.evaluate_video_frame(150, 33) != AvSyncDecision::Present
        || clk.presented_frames != 3
        || clk.held_frames != 1
        || clk.dropped_frames != 1
    {
        return false;
    }

    serial_println!(
        "[wmos] av_sync ok audio_pts={}ms presented={} held={} dropped={}",
        clk.audio_pts_ms,
        clk.presented_frames,
        clk.held_frames,
        clk.dropped_frames
    );
    true
}

#[inline]
fn speed_label(speed_q2: u8) -> &'static str {
    match speed_q2 {
        2 => "0.5x",
        4 => "1.0x",
        6 => "1.5x",
        8 => "2.0x",
        _ => "1.0x",
    }
}

#[inline]
fn next_speed_q2(speed_q2: u8) -> u8 {
    match speed_q2 {
        2 => 4,
        4 => 6,
        6 => 8,
        _ => 2,
    }
}

#[inline]
fn step_speed_q2(speed_q2: u8, dir: i8) -> u8 {
    let idx = match speed_q2 {
        2 => 0usize,
        4 => 1,
        6 => 2,
        8 => 3,
        _ => 1,
    };
    let next = if dir > 0 {
        (idx + 1).min(SPEED_STEPS_Q2.len() - 1)
    } else if dir < 0 {
        idx.saturating_sub(1)
    } else {
        idx
    };
    SPEED_STEPS_Q2[next]
}

#[inline]
fn scaled_delay_ms(base_delay_ms: u32, speed_q2: u8) -> u32 {
    let clamped_base = base_delay_ms.clamp(30, 1500);
    let sp = (speed_q2.max(1)) as u32;
    ((clamped_base.saturating_mul(4)) / sp).clamp(15, 3000)
}

#[inline]
fn lcg_next(state: u64) -> u64 {
    state
        .wrapping_mul(6364136223846793005)
        .wrapping_add(1442695040888963407)
}

fn pick_shuffle_index(cur: usize, len: usize, rng_state: &mut u64) -> usize {
    if len <= 1 {
        return 0;
    }
    *rng_state = lcg_next(*rng_state);
    let offset = 1 + (((*rng_state >> 33) as usize) % (len - 1));
    (cur + offset) % len
}

fn next_playlist_index(
    cur: usize,
    len: usize,
    delta: isize,
    mode: PlaybackMode,
    rng_state: &mut u64,
) -> usize {
    if len == 0 {
        return 0;
    }
    if mode == PlaybackMode::Shuffle && delta > 0 && len > 1 {
        pick_shuffle_index(cur, len, rng_state)
    } else if delta >= 0 {
        (cur + delta as usize) % len
    } else {
        (cur + len - (delta.unsigned_abs() % len)) % len
    }
}

#[inline]
fn seek_clamp_ms(cur_ms: u32, duration_ms: u32, delta_ms: i32) -> u32 {
    let dur = duration_ms as i64;
    let target = (cur_ms as i64).saturating_add(delta_ms as i64);
    target.clamp(0, dur) as u32
}

#[inline]
fn clamp_volume_step(vol: u8, delta: i16) -> u8 {
    (vol as i16 + delta).clamp(0, 100) as u8
}

fn format_sample_rate_khz(sr_hz: u32) -> String {
    let khz = sr_hz / 1000;
    let frac = (sr_hz % 1000) / 100;
    if frac > 0 {
        format!("{}.{}kHz", khz, frac)
    } else {
        format!("{}kHz", khz)
    }
}

fn srt_sidecar_path(video_path: &str) -> Option<String> {
    let slash = video_path.rfind('/').map_or(0, |i| i + 1);
    let leaf = &video_path[slash..];
    let (stem, _ext) = leaf.rsplit_once('.')?;
    if stem.is_empty() {
        return None;
    }
    Some(format!("{}{}.srt", &video_path[..slash], stem))
}

fn parse_digits_u32(bytes: &[u8]) -> Option<u32> {
    if bytes.is_empty() {
        return None;
    }
    let mut val: u32 = 0;
    for &b in bytes {
        if !b.is_ascii_digit() {
            return None;
        }
        val = val.checked_mul(10)?.checked_add((b - b'0') as u32)?;
    }
    Some(val)
}

/// Parses `HH:MM:SS,mmm` (also accepting `.` before fractional milliseconds) into integer milliseconds.
fn parse_srt_timestamp_ms(raw: &str) -> Option<u32> {
    let s = raw.trim();
    let mut colon_parts = s.split(':');
    let h_str = colon_parts.next()?;
    let m_str = colon_parts.next()?;
    let sec_ms_str = colon_parts.next()?;
    if colon_parts.next().is_some() {
        return None;
    }
    let (sec_str, ms_str) = sec_ms_str
        .split_once(',')
        .or_else(|| sec_ms_str.split_once('.'))?;
    let hours = parse_digits_u32(h_str.as_bytes())?;
    let mins = parse_digits_u32(m_str.as_bytes())?;
    let secs = parse_digits_u32(sec_str.as_bytes())?;
    let ms_raw = ms_str.as_bytes();
    if mins >= 60 || secs >= 60 || ms_raw.is_empty() || ms_raw.len() > 3 {
        return None;
    }
    let mut ms = parse_digits_u32(ms_raw)?;
    if ms_raw.len() == 1 {
        ms *= 100;
    } else if ms_raw.len() == 2 {
        ms *= 10;
    }
    hours
        .checked_mul(3_600_000)?
        .checked_add(mins.checked_mul(60_000)?)?
        .checked_add(secs.checked_mul(1_000)?)?
        .checked_add(ms)
}

fn strip_simple_srt_tags(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut in_tag = false;
    for ch in line.chars() {
        match ch {
            '<' => in_tag = true,
            '>' if in_tag => in_tag = false,
            _ if !in_tag => out.push(ch),
            _ => {}
        }
    }
    String::from(out.trim())
}

fn parse_srt(input: &str) -> Vec<SubtitleCue> {
    let mut cues = Vec::new();
    let trimmed = input.strip_prefix('\u{feff}').unwrap_or(input);
    let mut lines = trimmed.lines().peekable();
    while let Some(line) = lines.next() {
        let l = line.trim().trim_end_matches('\r');
        if l.is_empty() {
            continue;
        }
        let timing_line = if l.contains("-->") {
            l
        } else if parse_digits_u32(l.as_bytes()).is_some() {
            let Some(next) = lines.next() else {
                break;
            };
            next.trim().trim_end_matches('\r')
        } else {
            continue;
        };
        let Some((start_s, rest)) = timing_line.split_once("-->") else {
            continue;
        };
        let end_s = rest.trim().split_whitespace().next().unwrap_or("");
        let (Some(start_ms), Some(end_ms)) = (
            parse_srt_timestamp_ms(start_s),
            parse_srt_timestamp_ms(end_s),
        ) else {
            continue;
        };
        let mut text = String::new();
        while let Some(&peek_line) = lines.peek() {
            let tl = peek_line.trim().trim_end_matches('\r');
            if tl.is_empty() {
                let _ = lines.next();
                break;
            }
            let _ = lines.next();
            let cleaned = strip_simple_srt_tags(tl);
            if cleaned.is_empty() {
                continue;
            }
            if !text.is_empty() {
                text.push('\n');
            }
            text.push_str(&cleaned);
        }
        if end_ms >= start_ms && !text.is_empty() {
            cues.push(SubtitleCue {
                start_ms,
                end_ms,
                text,
            });
            if cues.len() >= MAX_SRT_CUES {
                break;
            }
        }
    }
    cues
}

fn lookup_subtitle_cue<'a>(cues: &'a [SubtitleCue], pos_ms: u32) -> Option<&'a str> {
    cues.iter()
        .find(|c| pos_ms >= c.start_ms && pos_ms <= c.end_ms)
        .map(|c| c.text.as_str())
}

/// Self-test verifying speed scaling, `.srt` subtitle parsing & lookup, shuffle/repeat cycling,
/// and volume clamping (`0..=100`).
#[allow(dead_code)]
pub fn player_upgrade_selftest() -> bool {
    // 1. Fixed-point playback speed scaling (0.5x / 1.0x / 1.5x / 2.0x)
    if scaled_delay_ms(100, 2) != 200
        || scaled_delay_ms(100, 4) != 100
        || scaled_delay_ms(100, 6) != 66
        || scaled_delay_ms(100, 8) != 50
    {
        return false;
    }
    if next_speed_q2(2) != 4
        || next_speed_q2(4) != 6
        || next_speed_q2(6) != 8
        || next_speed_q2(8) != 2
        || step_speed_q2(2, -1) != 2
        || step_speed_q2(8, 1) != 8
    {
        return false;
    }

    // 2. SRT timestamp parsing, sidecar derivation, cue lookup, and tag stripping
    if srt_sidecar_path("/disk/Media/foo.mp4").as_deref() != Some("/disk/Media/foo.srt") {
        return false;
    }
    let sample_srt = "1\r\n00:00:01,500 --> 00:00:04,250\r\n<i>Hello WMOS</i>\r\n\r\n2\n00:00:06,000 --> 00:00:08,500\nLine Two\n";
    let cues = parse_srt(sample_srt);
    if cues.len() != 2
        || cues[0].start_ms != 1500
        || cues[0].end_ms != 4250
        || lookup_subtitle_cue(&cues, 2500) != Some("Hello WMOS")
        || lookup_subtitle_cue(&cues, 5000).is_some()
        || lookup_subtitle_cue(&cues, 6000) != Some("Line Two")
    {
        return false;
    }

    // 3. Shuffle / Repeat mode cycling & deterministic LCG shuffle bounds
    let m0 = PlaybackMode::Off;
    let m1 = m0.next();
    let m2 = m1.next();
    let m3 = m2.next();
    let m4 = m3.next();
    if m1 != PlaybackMode::RepeatAll
        || m2 != PlaybackMode::RepeatOne
        || m3 != PlaybackMode::Shuffle
        || m4 != PlaybackMode::Off
    {
        return false;
    }
    let mut seed = 0x1234_5678_9ABC_DEF0u64;
    let mut cur = 0usize;
    for _ in 0..8 {
        let nxt = pick_shuffle_index(cur, 5, &mut seed);
        if nxt >= 5 || nxt == cur {
            return false;
        }
        cur = nxt;
    }

    // 4. Volume clamping (0..=100) & seek clamping
    if clamp_volume_step(85, 25) != 100
        || clamp_volume_step(10, -20) != 0
        || clamp_volume_step(85, -10) != 75
        || clamp_volume_step(50, 10) != 60
        || seek_clamp_ms(2_000, 15_000, -5_000) != 0
        || seek_clamp_ms(12_000, 15_000, 5_000) != 15_000
        || seek_clamp_ms(3_000, 15_000, 5_000) != 8_000
        || format_sample_rate_khz(44_100) != "44.1kHz"
        || format_sample_rate_khz(48_000) != "48kHz"
    {
        return false;
    }

    // 5. Next/Prev playlist wrapping & keyboard-driven playback controls
    let mut nav_seed = 0xCAFE_BABE_1234_5678u64;
    if next_playlist_index(0, 4, 1, PlaybackMode::RepeatAll, &mut nav_seed) != 1
        || next_playlist_index(3, 4, 1, PlaybackMode::RepeatAll, &mut nav_seed) != 0
        || next_playlist_index(0, 4, -1, PlaybackMode::RepeatAll, &mut nav_seed) != 3
    {
        return false;
    }
    let shuf_nxt = next_playlist_index(2, 4, 1, PlaybackMode::Shuffle, &mut nav_seed);
    if shuf_nxt >= 4 || shuf_nxt == 2 {
        return false;
    }

    let (orig_vol, orig_muted, _) = audio::mixer_state();
    let orig_pref_vol = crate::prefs::get().volume;
    let mut app = MediaPlayerApp::new();
    let init_vol = app.volume_pct;
    let up1 = clamp_volume_step(init_vol, 10);
    let up2 = clamp_volume_step(up1, 10);
    let dn1 = clamp_volume_step(up2, -10);
    let ok_kbd = app.handle_key(KeyEvent::Char(b' ')).0
        && !app.playing
        && app.handle_key(KeyEvent::Char(b' ')).0
        && app.playing
        && app.handle_key(KeyEvent::Up).0
        && app.volume_pct == up1
        && app.handle_key(KeyEvent::Up).0
        && app.volume_pct == up2
        && app.handle_key(KeyEvent::Down).0
        && app.volume_pct == dn1
        && app.handle_key(KeyEvent::Char(b']')).0
        && app.speed_q2 == 6
        && app.handle_key(KeyEvent::Char(b'[')).0
        && app.speed_q2 == 4
        && app.handle_key(KeyEvent::Char(b'l')).0
        && app.playback_mode == PlaybackMode::RepeatOne
        && app.handle_key(KeyEvent::Char(b'c')).0
        && !app.cc_enabled
        && app.handle_key(KeyEvent::Char(b'm')).0
        && app.handle_key(KeyEvent::Char(b'n')).0
        && app.handle_key(KeyEvent::Char(b'p')).0;
    audio::set_volume(orig_vol);
    audio::set_muted(orig_muted);
    if fs::is_disk_mounted() && !fs::is_disk_readonly() {
        let _ = crate::prefs::set_field("volume", &format!("{}", orig_pref_vol));
    }
    if !ok_kbd {
        return false;
    }

    serial_println!("[wmos] player_v56 selftest ok speed=ok srt=ok modes=ok vol=ok");
    true
}

/// Self-test verifying `v92.0.0` Media Player UI polish: proper Unicode ellipsis truncation,
/// concise Split-View audio subtitle formatting, unified 4-segment toolbar control hit-testing,
/// and single interactive Favorite heart button.
#[allow(dead_code)]
pub fn player_v73_ui_selftest() -> bool {
    use crate::boot_info::FramebufferInfo;
    use crate::gfx::color::Theme;

    // 1. Proper Unicode ellipsis truncation (zero ".." double-dot artifacts)
    let short = fit_label_ellipsis_ttf("Sequoia", 200, 12);
    if short != "Sequoia" {
        return false;
    }
    let trunc = fit_label_ellipsis_ttf("Sequoia Nocturne 128kbps 44.1kHz Extended Mix", 96, 12);
    let has_valid_ell = trunc.ends_with('\u{2026}') || trunc.ends_with("...");
    if !has_valid_ell || (trunc.ends_with("..") && !trunc.ends_with("...")) {
        return false;
    }
    if ttf::text_width_px(&trunc, 12) > 96 {
        return false;
    }
    let bm_trunc = fit_label_ellipsis("Sequoia Nocturne Extended Mix", 88);
    if !bm_trunc.ends_with('\u{2026}') || bm_trunc.contains("..") {
        return false;
    }

    // 2. Concise Split-View audio subtitle formatting (zero "128k.. 4.." mid-word clipping)
    let sub_split = format_audio_subtitle("WMOS Studio", "MP3", 44_100, 2, 196, 11);
    if sub_split.contains("..") || !sub_split.contains("MP3") || !sub_split.contains("44.1 kHz") {
        return false;
    }

    // 3. Unified Segmented Control hit-testing + single Favorite heart check on offscreen render
    let (orig_vol, orig_muted, _) = audio::mixer_state();
    let w = 720usize;
    let h = 420usize;
    let mut vram = alloc::vec![0u32; w * h];
    let fb_info = FramebufferInfo {
        addr: vram.as_mut_ptr() as *mut u8,
        width: w,
        height: h,
        pitch: w * 4,
        bpp: 32,
        red_mask_size: 8,
        red_mask_shift: 16,
        green_mask_size: 8,
        green_mask_shift: 8,
        blue_mask_size: 8,
        blue_mask_shift: 0,
    };
    let mut fb = Framebuffer::new(fb_info);
    let win = Window {
        x: 0,
        y: 0,
        w,
        h,
        title: "Media",
        active: true,
    };
    let mut app = MediaPlayerApp::new();
    app.library.push(MediaLibraryEntry {
        path: String::from("/disk/Media/sequoia.mp3"),
        name: String::from("Sequoia Nocturne"),
        kind: MediaKind::Audio,
        ext: String::from("mp3"),
        size: 16_384,
    });
    app.selected_path = String::from("/disk/Media/sequoia.mp3");
    app.render(&mut fb, &win, Theme::Dark.palette());

    // Locate the 4 unified segmented control click regions and count toolbar Favorite hearts
    let mut seg_rects = [(0usize, 0usize, 0usize, 0usize); 4];
    let mut seg_found = [false; 4];
    let mut fav_count = 0usize;
    let mut fav_rect = (0usize, 0usize, 0usize, 0usize);
    for r in &app.clicks {
        match r.target {
            ClickTarget::ToggleSidebar => {
                seg_rects[0] = (r.x, r.y, r.w, r.h);
                seg_found[0] = true;
            }
            ClickTarget::ToggleGallery => {
                seg_rects[1] = (r.x, r.y, r.w, r.h);
                seg_found[1] = true;
            }
            ClickTarget::ToggleQueue => {
                seg_rects[2] = (r.x, r.y, r.w, r.h);
                seg_found[2] = true;
            }
            ClickTarget::ToggleMini => {
                seg_rects[3] = (r.x, r.y, r.w, r.h);
                seg_found[3] = true;
            }
            ClickTarget::ToggleFavorite(_) => {
                fav_count += 1;
                fav_rect = (r.x, r.y, r.w, r.h);
            }
            _ => {}
        }
    }

    let all_found = seg_found.iter().all(|&f| f);
    let contiguous = all_found
        && seg_rects[0].1 == seg_rects[1].1
        && seg_rects[1].1 == seg_rects[2].1
        && seg_rects[2].1 == seg_rects[3].1
        && seg_rects[0].0 + seg_rects[0].2 == seg_rects[1].0
        && seg_rects[1].0 + seg_rects[1].2 == seg_rects[2].0
        && seg_rects[2].0 + seg_rects[2].2 == seg_rects[3].0;

    let mut hit_ok = contiguous && fav_count == 1;
    if hit_ok {
        // Verify hover resolves Photos segment cleanly
        let gal_cx = seg_rects[1].0 + seg_rects[1].2 / 2;
        let gal_cy = seg_rects[1].1 + seg_rects[1].3 / 2;
        let _ = app.update_hover(&win, gal_cx, gal_cy);
        let gal_hov_ok = app.hovered == HoverTarget::ToolbarToggleGallery;

        // Verify Up Next segment click toggles queue_open
        let q_cx = seg_rects[2].0 + seg_rects[2].2 / 2;
        let q_cy = seg_rects[2].1 + seg_rects[2].3 / 2;
        let q_on = app.handle_click(q_cx, q_cy).0 && app.queue_open;
        let q_off = app.handle_click(q_cx, q_cy).0 && !app.queue_open;

        // Verify Lib segment click toggles sidebar_open
        let lib_cx = seg_rects[0].0 + seg_rects[0].2 / 2;
        let lib_cy = seg_rects[0].1 + seg_rects[0].3 / 2;
        let lib_off = app.handle_click(lib_cx, lib_cy).0 && !app.sidebar_open;
        let lib_on = app.handle_click(lib_cx, lib_cy).0 && app.sidebar_open;

        // Verify single Favorite heart button toggles favorite state
        let fav_cx = fav_rect.0 + fav_rect.2 / 2;
        let fav_cy = fav_rect.1 + fav_rect.3 / 2;
        let f_on = app.handle_click(fav_cx, fav_cy).0 && app.is_favorite("/disk/Media/sequoia.mp3");
        let f_off = app.handle_click(fav_cx, fav_cy).0 && !app.is_favorite("/disk/Media/sequoia.mp3");

        // Verify Mini segment click toggles mini_mode
        let mini_cx = seg_rects[3].0 + seg_rects[3].2 / 2;
        let mini_cy = seg_rects[3].1 + seg_rects[3].3 / 2;
        let mini_on = app.handle_click(mini_cx, mini_cy).0 && app.mini_mode;

        hit_ok = gal_hov_ok && q_on && q_off && lib_off && lib_on && f_on && f_off && mini_on;
    }

    audio::set_volume(orig_vol);
    audio::set_muted(orig_muted);
    hit_ok
}

/// Non-blocking pre-PIT self-test verifying `v92.0.0` out-of-the-box RAMFS/disk media library scanning
/// (`/home/wmos/Music/`, `/home/wmos/Videos/`, `/disk/Media/`), MP4 PCM `sowt` & MPEG Layer III audio
/// track handling, and `MediaPlayerApp` auto-open, filter switching, and play/pause toggling.
#[allow(dead_code)]
pub fn media_builtin_v77_selftest() -> bool {
    const TMP_VID_FS: &str = "home/wmos/Videos/v77_probe_clip.mp4";
    const TMP_MP3_FS: &str = "home/wmos/Music/v77_probe_song.mp3";
    const TMP_WAV_A_FS: &str = "home/wmos/Music/v77_probe_tone_a.wav";
    const TMP_WAV_B_FS: &str = "home/wmos/Music/v77_probe_tone_b.wav";

    let (orig_vol, orig_muted, _) = audio::mixer_state();
    let had_videos_dir = fs::is_dir("home/wmos/Videos");
    let had_music_dir = fs::is_dir("home/wmos/Music");

    // 1. Verify scan_library discovers /home/wmos/Videos/, /home/wmos/Music/, and ranks .mp4/.mp3 first
    let _ = fs::write(TMP_VID_FS, b"ftypisomv77probe");
    let _ = fs::write(TMP_MP3_FS, b"\xFF\xFB\x70\x64v77mp3");
    let scanned = media::scan_library();
    let vid_pos = scanned.iter().position(|e| e.path == "/home/wmos/Videos/v77_probe_clip.mp4");
    let mp3_pos = scanned.iter().position(|e| e.path == "/home/wmos/Music/v77_probe_song.mp3");
    let gif_pos = scanned.iter().position(|e| e.ext == "gif" && e.kind == MediaKind::Video);
    let ramfs_scan_ok = match (vid_pos, mp3_pos) {
        (Some(vp), Some(mp)) => {
            scanned[vp].kind == MediaKind::Video
                && scanned[mp].kind == MediaKind::Audio
                && gif_pos.map_or(true, |gp| vp < gp)
        }
        _ => false,
    };
    let _ = fs::remove(TMP_VID_FS);
    let _ = fs::remove(TMP_MP3_FS);

    // 2. Verify MP4 PCM `sowt` extraction and MPEG-1 Layer III (`0xFF 0xE0..`) sync detection
    let mp4_audio_ok = media::selftest_mp4_audio_pipeline();

    // 3. Build two tiny valid 44.1 kHz stereo RIFF WAVs in RAMFS to exercise MediaPlayerApp decode/filter/toggle/step pre-PIT
    let pcm_bytes: u32 = 64; // 16 stereo 16-bit samples
    let mut wav = Vec::with_capacity(44 + pcm_bytes as usize);
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&(36u32 + pcm_bytes).to_le_bytes());
    wav.extend_from_slice(b"WAVE");
    wav.extend_from_slice(b"fmt ");
    wav.extend_from_slice(&16u32.to_le_bytes());
    wav.extend_from_slice(&1u16.to_le_bytes()); // PCM
    wav.extend_from_slice(&2u16.to_le_bytes()); // stereo
    wav.extend_from_slice(&44_100u32.to_le_bytes());
    wav.extend_from_slice(&(44_100u32 * 4).to_le_bytes());
    wav.extend_from_slice(&4u16.to_le_bytes());
    wav.extend_from_slice(&16u16.to_le_bytes());
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&pcm_bytes.to_le_bytes());
    for i in 0..32i16 {
        let s = (i - 16) * 512;
        wav.extend_from_slice(&s.to_le_bytes());
    }
    let _ = fs::write(TMP_WAV_A_FS, &wav);
    let _ = fs::write(TMP_WAV_B_FS, &wav);

    let mut app = MediaPlayerApp::new();
    app.refresh_library();
    let auto_opened = app.active.is_some();

    app.filter = LibraryFilter::Video;
    let vid_count = app.filtered_indices().len();
    app.filter = LibraryFilter::Audio;
    let aud_count = app.filtered_indices().len();
    let opened_audio = app.open_path("/home/wmos/Music/v77_probe_tone_a.wav").is_ok();
    let play_init = app.playing;
    let toggled_off = app.toggle_play_pause() && !app.playing;
    let toggled_on = app.toggle_play_pause() && app.playing;
    app.step_library(1);
    let stepped_fwd = app.selected_path == "/home/wmos/Music/v77_probe_tone_b.wav" && app.active.is_some();
    app.step_library(-1);
    let stepped_back = app.selected_path == "/home/wmos/Music/v77_probe_tone_a.wav" && app.active.is_some();

    audio::stream_stop();
    let _ = fs::remove(TMP_WAV_A_FS);
    let _ = fs::remove(TMP_WAV_B_FS);
    if !had_videos_dir {
        let _ = fs::rmdir("home/wmos/Videos");
    }
    if !had_music_dir {
        let _ = fs::rmdir("home/wmos/Music");
    }
    audio::set_volume(orig_vol);
    audio::set_muted(orig_muted);

    let player_ok = auto_opened
        && vid_count >= 1
        && aud_count >= 2
        && opened_audio
        && play_init
        && toggled_off
        && toggled_on
        && stepped_fwd
        && stepped_back;
    if !(ramfs_scan_ok && mp4_audio_ok && player_ok) {
        return false;
    }

    serial_println!(
        "[wmos] media_builtin_v77 selftest ok ramfs_media=ok mp3_ready=ok mp4_audio_video=ok player_autoplay=ok"
    );
    true
}

fn ebml_test_push_size(out: &mut Vec<u8>, sz: usize) {
    if sz < 127 {
        out.push(0x80 | (sz as u8));
    } else if sz < 16_383 {
        out.push(0x40 | (((sz >> 8) & 0x3F) as u8));
        out.push((sz & 0xFF) as u8);
    } else {
        out.push(0x10 | (((sz >> 24) & 0x0F) as u8));
        out.push(((sz >> 16) & 0xFF) as u8);
        out.push(((sz >> 8) & 0xFF) as u8);
        out.push((sz & 0xFF) as u8);
    }
}

fn ebml_test_elem(id: &[u8], body: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(id.len() + 4 + body.len());
    out.extend_from_slice(id);
    ebml_test_push_size(&mut out, body.len());
    out.extend_from_slice(body);
    out
}

fn selftest_crc8_flac(bytes: &[u8]) -> u8 {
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

fn selftest_crc16_flac(bytes: &[u8]) -> u16 {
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

/// Builds a synthetic 2-frame RFC 9639 stereo `.flac` stream exercising:
/// - Frame 0: Fixed-order-2 predictor + Partitioned Rice (`k = 4`) + Mid-Side (`chan_assign = 10`, 17-bit Side)
/// - Frame 1: LPC-order-2 predictor (`qlp_prec = 8, qlp_shift = 4, coeffs = [24, -8]`) + Rice + Mid-Side
/// - `VORBIS_COMMENT` metadata (`TITLE=Sequoia Lossless`, `ARTIST=WMOS Studio`)
fn build_synthetic_fixed2_lpc_midside_flac(stereo_samples: &[i16]) -> Vec<u8> {
    struct MiniBw {
        out: Vec<u8>,
        cur: u8,
        used: u8,
    }
    impl MiniBw {
        fn push_bits(&mut self, val: u64, mut n: u8) {
            while n > 0 {
                let avail = 8 - self.used;
                let take = n.min(avail);
                let shift = n - take;
                let mask = ((1u64 << take) - 1) as u8;
                self.cur = (((self.cur as u16) << take) as u8) | (((val >> shift) as u8) & mask);
                self.used += take;
                n -= take;
                if self.used == 8 {
                    self.out.push(self.cur);
                    self.cur = 0;
                    self.used = 0;
                }
            }
        }
        fn push_signed(&mut self, v: i64, n: u8) {
            let mask = if n >= 64 { u64::MAX } else { (1u64 << n) - 1 };
            self.push_bits((v as u64) & mask, n);
        }
        fn push_rice(&mut self, r: i64, k: u8) {
            let u = ((r << 1) ^ (r >> 63)) as u64;
            let mut q = u >> k;
            while q >= 32 {
                self.push_bits(0, 32);
                q -= 32;
            }
            if q > 0 {
                self.push_bits(0, q as u8);
            }
            self.push_bits(1, 1);
            if k > 0 {
                self.push_bits(u & ((1u64 << k) - 1), k);
            }
        }
        fn pad_byte(&mut self) {
            if self.used > 0 {
                self.out.push(self.cur << (8 - self.used));
                self.cur = 0;
                self.used = 0;
            }
        }
    }

    let total_frames = stereo_samples.len() / 2;
    let half = total_frames / 2;
    let mut out = Vec::with_capacity(256 + stereo_samples.len() * 2);
    out.extend_from_slice(b"fLaC");

    // STREAMINFO (34 bytes, not last)
    out.extend_from_slice(&[0x00, 0x00, 0x00, 34]);
    out.extend_from_slice(&(half as u16).to_be_bytes());
    out.extend_from_slice(&(half as u16).to_be_bytes());
    out.extend_from_slice(&[0u8; 6]);
    let packed: u64 = ((44_100u64) << 44) | (1u64 << 41) | (15u64 << 36) | (total_frames as u64);
    out.extend_from_slice(&packed.to_be_bytes());
    out.extend_from_slice(&[0u8; 16]);

    // VORBIS_COMMENT (last metadata block)
    let vendor = b"WMOS-RFC9639";
    let c0 = b"TITLE=Sequoia Lossless";
    let c1 = b"ARTIST=WMOS Studio";
    let mut vc = Vec::new();
    vc.extend_from_slice(&(vendor.len() as u32).to_le_bytes());
    vc.extend_from_slice(vendor);
    vc.extend_from_slice(&2u32.to_le_bytes());
    vc.extend_from_slice(&(c0.len() as u32).to_le_bytes());
    vc.extend_from_slice(c0);
    vc.extend_from_slice(&(c1.len() as u32).to_le_bytes());
    vc.extend_from_slice(c1);
    out.extend_from_slice(&[0x84, 0x00, 0x00, vc.len() as u8]);
    out.extend_from_slice(&vc);

    for f_idx in 0..2usize {
        let base_f = f_idx * half;
        let blk_len = if f_idx == 0 { half } else { total_frames - half };
        let mut mid = Vec::with_capacity(blk_len);
        let mut side = Vec::with_capacity(blk_len);
        for i in 0..blk_len {
            let l = stereo_samples[(base_f + i) * 2] as i64;
            let r = stereo_samples[(base_f + i) * 2 + 1] as i64;
            mid.push((l + r) >> 1);
            side.push(l - r);
        }

        let f_start = out.len();
        // Frame header: 0xFFF8, bs_code=7 (16-bit explicit), sr_code=9 (44100 Hz), chan_assign=10 (Mid-Side), bps_code=4 (16-bit)
        out.extend_from_slice(&[0xFF, 0xF8, (7u8 << 4) | 9u8, (10u8 << 4) | (4u8 << 1), f_idx as u8]);
        out.extend_from_slice(&((blk_len - 1) as u16).to_be_bytes());
        let crc8 = selftest_crc8_flac(&out[f_start..]);
        out.push(crc8);

        let mut bw = MiniBw {
            out: Vec::new(),
            cur: 0,
            used: 0,
        };

        for (ch_i, ch_vec) in [(&mid, 16u8), (&side, 17u8)].into_iter().enumerate() {
            let (s_arr, sbps) = ch_vec;
            if f_idx == 0 {
                // Explicit Fixed order-2 subframe (0 | 001010 | 0 = 0x14) + Rice (k=7)
                bw.push_bits(0b0_001010_0, 8);
                bw.push_signed(s_arr[0], sbps);
                bw.push_signed(s_arr[1], sbps);
                bw.push_bits(0, 2); // Rice method 00
                bw.push_bits(0, 4); // partition order 0
                let k = 7u8;
                bw.push_bits(k as u64, 4);
                for i in 2..blk_len {
                    let pred = 2 * s_arr[i - 1] - s_arr[i - 2];
                    bw.push_rice(s_arr[i] - pred, k);
                }
            } else {
                // Explicit LPC order-2 subframe (0 | 100001 | 0 = 0x42), qlp_prec=8 (code 7), qlp_shift=4, coeffs=[24, -8]
                bw.push_bits(0b0_100001_0, 8);
                bw.push_signed(s_arr[0], sbps);
                bw.push_signed(s_arr[1], sbps);
                bw.push_bits(7, 4); // qlp_prec = 8 bits
                bw.push_signed(4, 5); // qlp_shift = 4
                bw.push_signed(24, 8); // coeff[0] = +24
                bw.push_signed(-8, 8); // coeff[1] = -8
                bw.push_bits(0, 2); // Rice method 00
                bw.push_bits(0, 4); // partition order 0
                let k = if ch_i == 0 { 8u8 } else { 7u8 };
                bw.push_bits(k as u64, 4);
                for i in 2..blk_len {
                    let pred = (24 * s_arr[i - 1] - 8 * s_arr[i - 2]) >> 4;
                    bw.push_rice(s_arr[i] - pred, k);
                }
            }
        }

        bw.pad_byte();
        out.extend_from_slice(&bw.out);
        let crc16 = selftest_crc16_flac(&out[f_start..]);
        out.extend_from_slice(&crc16.to_be_bytes());
    }
    out
}

/// Deterministic non-blocking `v92.0.0` self-test verifying:
/// 1. `VideoStreamRing` `1920x1080` 8-slot circular frame reuse, zero heap leak, seek reset, and letterboxed `Framebuffer` blit,
/// 2. Pure-Rust `#![no_std]` lossless `.flac` encode & Fixed-order-2/LPC Rice + Mid-Side stereo bit-exact decode (`"Sequoia Lossless"`),
/// 3. Zero-disk native EBML Matroska `.mkv` (`V_MJPEG` + `A_PCM/INT/LIT`) demuxing and in-kernel playback.
#[allow(dead_code)]
pub fn media_hd_flac_v78_selftest() -> bool {
    use crate::boot_info::FramebufferInfo;

    // ------------------------------------------------------------------------
    // (a) 1080p Full-HD Bounded 8-Slot Streaming Ring Buffer + Letterbox Blit
    // ------------------------------------------------------------------------
    if media::VideoStreamRing::budget_resolution_for_free_bytes(1920, 1080, 108 * 1024 * 1024)
        != (1920, 1080)
        || media::VideoStreamRing::budget_resolution_for_free_bytes(1920, 1080, 60 * 1024 * 1024)
            != (1280, 720)
        || media::VideoStreamRing::budget_resolution_for_free_bytes(1920, 1080, 16 * 1024 * 1024)
            != (480, 270)
    {
        return false;
    }

    let heap_before = crate::mem::heap::stats().used_bytes;
    let mut ring_ok = true;
    {
        let mut ring = media::VideoStreamRing::new(1920, 1080);
        let (tw, th) = ring.target_resolution();
        if tw < 480 || th < 270 || tw > media::STREAM_RING_MAX_W || th > media::STREAM_RING_MAX_H {
            ring_ok = false;
        } else {
            let px_len = tw * th;
            let mut src_frame = alloc::vec![0x001E_90FFu32; px_len];

            // Fill all 8 slots (frames 0..8)
            for fi in 0..media::STREAM_RING_SLOTS {
                if !ring.push_packed_frame(&src_frame, tw, th, (fi as u32) * 33, 33) {
                    ring_ok = false;
                }
            }
            let warm_mem = ring.memory_bytes();
            let warm_heap = crate::mem::heap::stats().used_bytes;
            let mut warm_ptrs = [core::ptr::null(); media::STREAM_RING_SLOTS];
            for (si, ptr_slot) in warm_ptrs.iter_mut().enumerate() {
                *ptr_slot = ring.slot_buffer_ptr(si);
                if ptr_slot.is_null() {
                    ring_ok = false;
                }
            }
            if ring.buffered_count() != media::STREAM_RING_SLOTS || warm_mem < px_len * 4 * media::STREAM_RING_SLOTS {
                ring_ok = false;
            }

            // Push 4 frames while full (circular wrap-around overwrite: frames 8..12)
            src_frame.fill(0x00E0_5830);
            for fi in 8..12usize {
                if !ring.push_packed_frame(&src_frame, tw, th, (fi as u32) * 33, 33) {
                    ring_ok = false;
                }
            }
            // Pop 4 frames (expecting oldest surviving frames 4..8) and push 4 more (frames 12..16 -> 16 total!)
            for expected_fi in 4..8usize {
                match ring.pop_next_frame() {
                    Some(slot) if slot.pts_ms == (expected_fi as u32) * 33 => {}
                    _ => ring_ok = false,
                }
            }
            for fi in 12..16usize {
                if !ring.push_packed_frame(&src_frame, tw, th, (fi as u32) * 33, 33) {
                    ring_ok = false;
                }
            }

            // Verify zero heap reallocation across all 8 wrap-around pushes
            if ring.buffered_count() != media::STREAM_RING_SLOTS
                || ring.memory_bytes() != warm_mem
                || crate::mem::heap::stats().used_bytes != warm_heap
                || ring.reused_slot_count() != 8
                || ring.peak_resolution() != (tw, th)
            {
                ring_ok = false;
            }
            for (si, &wptr) in warm_ptrs.iter().enumerate() {
                if ring.slot_buffer_ptr(si) != wptr {
                    ring_ok = false;
                }
            }

            // Pop frame #8 (color 0x00E0_5830) and blit letterboxed (16:9 -> 160x120 4:3 offscreen Framebuffer)
            let fb_w = 160usize;
            let fb_h = 120usize;
            let mut vram = alloc::vec![0u32; fb_w * fb_h];
            let fb_info = FramebufferInfo {
                addr: vram.as_mut_ptr() as *mut u8,
                width: fb_w,
                height: fb_h,
                pitch: fb_w * 4,
                bpp: 32,
                red_mask_size: 8,
                red_mask_shift: 16,
                green_mask_size: 8,
                green_mask_shift: 8,
                blue_mask_size: 8,
                blue_mask_shift: 0,
            };
            let mut fb = Framebuffer::new(fb_info);
            if let Some(slot) = ring.pop_next_frame() {
                if slot.pts_ms != 8 * 33 {
                    ring_ok = false;
                }
                media::blit_stream_frame_letterboxed(
                    &mut fb,
                    0,
                    0,
                    fb_w,
                    fb_h,
                    &slot.pixels_u32,
                    slot.width,
                    slot.height,
                );
            } else {
                ring_ok = false;
            }
            let top_matte = fb.get_pixel(80, 3);
            let bot_matte = fb.get_pixel(80, 116);
            let mid_px = fb.get_pixel(80, 60);
            if top_matte != Color::rgb(8, 10, 14)
                || bot_matte != Color::rgb(8, 10, 14)
                || mid_px != Color::rgb(0xE0, 0x58, 0x30)
            {
                ring_ok = false;
            }

            // Verify seek_to_ms resets queue while retaining warm slot buffers (zero realloc on post-seek push)
            ring.seek_to_ms(2_500);
            if ring.buffered_count() != 0
                || ring.seek_base_ms() != 2_500
                || ring.memory_bytes() != warm_mem
                || !ring.push_packed_frame(&src_frame, tw, th, 2_500, 33)
                || ring.reused_slot_count() != 9
                || ring.pop_next_frame().map(|s| s.pts_ms) != Some(2_500)
            {
                ring_ok = false;
            }
        }
    }
    let heap_after = crate::mem::heap::stats().used_bytes;
    if !ring_ok || heap_after != heap_before {
        return false;
    }

    // ------------------------------------------------------------------------
    // (b) Pure-Rust Lossless FLAC Encode & Fixed-2 / LPC / Mid-Side Decode
    // ------------------------------------------------------------------------
    // Pure-integer musical stereo chord waveform (256 stereo frames = 512 i16 samples)
    let frames_n = 256usize;
    let mut musical_pcm = Vec::with_capacity(frames_n * 2);
    for i in 0..frames_n {
        let p1 = ((i * 17) & 255) as i32 - 128;
        let tri1 = (128 - p1.abs() * 2) * 84; // smooth triangle fundamental
        let p2 = ((i * 29 + 40) & 255) as i32 - 128;
        let tri2 = (128 - p2.abs() * 2) * 36; // harmonic fifth
        let chorus = (((i * 11) & 63) as i32 - 32) * 18;
        let env = 64 + ((i.min(255 - i)) as i32);
        let left = (((tri1 + tri2) * env) / 160).clamp(-30_000, 30_000) as i16;
        let right = (((tri1 + tri2 + chorus) * env) / 160).clamp(-30_000, 30_000) as i16;
        musical_pcm.push(left);
        musical_pcm.push(right);
    }

    let encoded_flac = media::encode_flac_lossless_16bit(
        &musical_pcm,
        44_100,
        2,
        "Sequoia Lossless",
        "WMOS Studio",
    );
    if encoded_flac.len() < 42
        || &encoded_flac[0..4] != b"fLaC"
        || encoded_flac.len() >= musical_pcm.len() * 2
    {
        return false;
    }

    let enc_roundtrip_ok = match media::decode_media_bytes(
        &encoded_flac,
        "/home/wmos/Music/sequoia_lossless.flac",
    ) {
        Ok(DecodedMedia::Audio { probe, audio }) => {
            probe.container == "FLAC"
                && probe.codec == "FLAC"
                && audio.sample_rate == 44_100
                && audio.channels == 2
                && audio.meta.title == "Sequoia Lossless"
                && audio.meta.artist == "WMOS Studio"
                && audio.samples == musical_pcm
        }
        _ => false,
    };
    if !enc_roundtrip_ok {
        return false;
    }

    // Explicit synthetic Fixed-order-2 Rice + LPC-order-2 Rice + Mid-Side stereo FLAC verification
    let synth_flac = build_synthetic_fixed2_lpc_midside_flac(&musical_pcm);
    let synth_flac_ok = match media::decode_media_bytes(
        &synth_flac,
        "/home/wmos/Music/synth_fixed2_midside.flac",
    ) {
        Ok(DecodedMedia::Audio { probe, audio }) => {
            probe.container == "FLAC"
                && audio.sample_rate == 44_100
                && audio.channels == 2
                && audio.meta.title == "Sequoia Lossless"
                && audio.meta.artist == "WMOS Studio"
                && audio.samples == musical_pcm
        }
        _ => false,
    };
    if !synth_flac_ok {
        return false;
    }

    // ------------------------------------------------------------------------
    // (c) Zero-Disk Synthetic EBML Matroska `.mkv` (`V_MJPEG` + `A_PCM/INT/LIT`)
    // ------------------------------------------------------------------------
    let vid_w = 64usize;
    let vid_h = 36usize;
    let px0 = alloc::vec![Color::rgb(28, 116, 232); vid_w * vid_h];
    let px1 = alloc::vec![Color::rgb(24, 188, 132); vid_w * vid_h];
    let jpg0 = crate::gfx::jpeg::encode_jpeg_baseline(vid_w, vid_h, &px0);
    let jpg1 = crate::gfx::jpeg::encode_jpeg_baseline(vid_w, vid_h, &px1);

    let mut mkv_pcm_samples = Vec::with_capacity(128);
    let mut mkv_pcm_bytes = Vec::with_capacity(256);
    for i in 0..128i16 {
        let s = (i - 64) * 320;
        mkv_pcm_samples.push(s);
        mkv_pcm_bytes.extend_from_slice(&s.to_le_bytes());
    }

    // EBML Header (0x1A45DFA3) with DocType = "matroska" (0x4282)
    let mut ebml_hdr_body = Vec::new();
    ebml_hdr_body.extend_from_slice(&ebml_test_elem(&[0x42, 0x86], &[1]));
    ebml_hdr_body.extend_from_slice(&ebml_test_elem(&[0x42, 0xF7], &[1]));
    ebml_hdr_body.extend_from_slice(&ebml_test_elem(&[0x42, 0x82], b"matroska"));
    ebml_hdr_body.extend_from_slice(&ebml_test_elem(&[0x42, 0x87], &[4]));
    let ebml_hdr = ebml_test_elem(&[0x1A, 0x45, 0xDF, 0xA3], &ebml_hdr_body);

    // Segment Info (0x1549A966): TimestampScale = 1_000_000 (0x0F4240), Duration = 200 (IEEE-754 BE64 0x4069_0000_0000_0000)
    let mut seg_info_body = Vec::new();
    seg_info_body.extend_from_slice(&ebml_test_elem(&[0x2A, 0xD7, 0xB1], &[0x0F, 0x42, 0x40]));
    seg_info_body.extend_from_slice(&ebml_test_elem(
        &[0x44, 0x89],
        &0x4069_0000_0000_0000u64.to_be_bytes(),
    ));
    let seg_info = ebml_test_elem(&[0x15, 0x49, 0xA9, 0x66], &seg_info_body);

    // Track 1: Video V_MJPEG 64x36 @ 10 fps (DefaultDuration = 100_000_000 ns = 0x05F5_E100)
    let mut v_sub = Vec::new();
    v_sub.extend_from_slice(&ebml_test_elem(&[0xB0], &[vid_w as u8]));
    v_sub.extend_from_slice(&ebml_test_elem(&[0xBA], &[vid_h as u8]));
    let mut trk1_body = Vec::new();
    trk1_body.extend_from_slice(&ebml_test_elem(&[0xD7], &[1]));
    trk1_body.extend_from_slice(&ebml_test_elem(&[0x83], &[1]));
    trk1_body.extend_from_slice(&ebml_test_elem(
        &[0x23, 0xE3, 0x83],
        &100_000_000u32.to_be_bytes(),
    ));
    trk1_body.extend_from_slice(&ebml_test_elem(&[0x86], b"V_MJPEG"));
    trk1_body.extend_from_slice(&ebml_test_elem(&[0xE0], &v_sub));
    let trk1 = ebml_test_elem(&[0xAE], &trk1_body);

    // Track 2: Audio A_PCM/INT/LIT 44100 Hz (IEEE-754 BE64 0x40E5_8880_0000_0000), 2 ch, 16-bit
    let mut a_sub = Vec::new();
    a_sub.extend_from_slice(&ebml_test_elem(
        &[0xB5],
        &0x40E5_8880_0000_0000u64.to_be_bytes(),
    ));
    a_sub.extend_from_slice(&ebml_test_elem(&[0x9F], &[2]));
    a_sub.extend_from_slice(&ebml_test_elem(&[0x62, 0x64], &[16]));
    let mut trk2_body = Vec::new();
    trk2_body.extend_from_slice(&ebml_test_elem(&[0xD7], &[2]));
    trk2_body.extend_from_slice(&ebml_test_elem(&[0x83], &[2]));
    trk2_body.extend_from_slice(&ebml_test_elem(&[0x86], b"A_PCM/INT/LIT"));
    trk2_body.extend_from_slice(&ebml_test_elem(&[0xE1], &a_sub));
    let trk2 = ebml_test_elem(&[0xAE], &trk2_body);

    let mut tracks_body = Vec::new();
    tracks_body.extend_from_slice(&trk1);
    tracks_body.extend_from_slice(&trk2);
    let tracks_elem = ebml_test_elem(&[0x16, 0x54, 0xAE, 0x6B], &tracks_body);

    // Cluster (0x1F43B675) at Timestamp 0 with SimpleBlocks (0xA3) for Track 1 (V_MJPEG) & Track 2 (A_PCM/INT/LIT)
    let make_simple_block = |track_no: u8, rel_ms: i16, payload: &[u8]| -> Vec<u8> {
        let mut sb = Vec::with_capacity(4 + payload.len());
        sb.push(0x80 | track_no);
        sb.extend_from_slice(&rel_ms.to_be_bytes());
        sb.push(0x80); // keyframe, no lacing
        sb.extend_from_slice(payload);
        ebml_test_elem(&[0xA3], &sb)
    };
    let mut cluster_body = Vec::new();
    cluster_body.extend_from_slice(&ebml_test_elem(&[0xE7], &[0]));
    cluster_body.extend_from_slice(&make_simple_block(1, 0, &jpg0));
    cluster_body.extend_from_slice(&make_simple_block(2, 0, &mkv_pcm_bytes));
    cluster_body.extend_from_slice(&make_simple_block(1, 100, &jpg1));
    let cluster_elem = ebml_test_elem(&[0x1F, 0x43, 0xB6, 0x75], &cluster_body);

    let mut seg_body = Vec::new();
    seg_body.extend_from_slice(&seg_info);
    seg_body.extend_from_slice(&tracks_elem);
    seg_body.extend_from_slice(&cluster_elem);
    let seg_elem = ebml_test_elem(&[0x18, 0x53, 0x80, 0x67], &seg_body);

    let mut mkv_bytes = Vec::with_capacity(ebml_hdr.len() + seg_elem.len());
    mkv_bytes.extend_from_slice(&ebml_hdr);
    mkv_bytes.extend_from_slice(&seg_elem);

    let Ok(parsed_ebml) = media::parse_ebml_media_tracks(&mkv_bytes) else {
        return false;
    };
    if parsed_ebml.doc_type != "matroska"
        || parsed_ebml.timestamp_scale_ns != 1_000_000
        || parsed_ebml.duration_ms != 200
        || parsed_ebml.tracks.len() != 2
        || parsed_ebml.tracks[0].codec_id != "V_MJPEG"
        || parsed_ebml.tracks[0].width != vid_w
        || parsed_ebml.tracks[0].height != vid_h
        || parsed_ebml.tracks[1].codec_id != "A_PCM/INT/LIT"
        || parsed_ebml.tracks[1].sample_rate != 44_100
        || parsed_ebml.tracks[1].channels != 2
        || parsed_ebml.blocks.len() != 3
    {
        return false;
    }

    let ebml_decode_ok = match media::decode_media_bytes(&mkv_bytes, "/home/wmos/Videos/zerodisk_v78.mkv") {
        Ok(DecodedMedia::Video {
            probe,
            width,
            height,
            frames,
            audio: Some(aud),
        }) => {
            probe.container == "MKV"
                && probe.codec == "MJPEG"
                && probe.audio_codec == "PCM"
                && width == vid_w
                && height == vid_h
                && frames.len() == 2
                && aud.sample_rate == 44_100
                && aud.channels == 2
                && aud.samples == mkv_pcm_samples
        }
        _ => false,
    };
    if !ebml_decode_ok {
        return false;
    }

    // Verify direct HD VideoStreamRing refill over EBML Matroska V_MJPEG blocks
    let mut mkv_ring = media::VideoStreamRing::new(vid_w, vid_h);
    let Ok(refill) = media::refill_video_stream_ring_bytes(&mkv_bytes, "mkv", &mut mkv_ring, 0, 8) else {
        return false;
    };
    if refill.pushed != 2
        || refill.total_frames != 2
        || refill.src_width != vid_w
        || refill.src_height != vid_h
        || refill.fps != 10
        || !parsed_ebml.blocks[0].keyframe
        || mkv_ring.buffered_count() != 2
    {
        return false;
    }

    serial_println!(
        "[wmos] media_hd_flac_v78 selftest ok ring_1080p=ok flac_lossless=ok ebml_zerodisk=ok"
    );
    true
}

// ============================================================================
// Menu Bar Now Playing Frosted Mini-Popover (v92.0.0)
// ============================================================================

/// Interactive transport controls exposed by the Menu Bar `Now Playing` mini-popover.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NowPlayingButton {
    Prev,
    PlayPause,
    Next,
    Like,
    AirDrop,
}

/// Snapshot state rendered inside the frosted Menu Bar `Now Playing` mini-popover.
#[allow(dead_code)]
#[derive(Clone, PartialEq, Eq)]
pub struct NowPlayingPopoverState {
    pub title: String,
    pub artist: String,
    pub album: String,
    pub lyric_line: String,
    pub playing: bool,
    pub liked: bool,
    pub progress_pct: u8,
    pub elapsed_secs: u32,
    pub duration_secs: u32,
    pub spectrum_bars: [u8; 16],
    pub accent: Color,
    pub dark: bool,
}

#[allow(dead_code)]
impl NowPlayingPopoverState {
    /// Builds a popover snapshot from [`NowPlayingInfo`] and live audio spectrum telemetry.
    pub fn from_info(info: &NowPlayingInfo, lyric_line: &str, phase: u32, dark: bool) -> Self {
        let mut bars = [12u8; 16];
        let mut live48 = [0u8; 48];
        if audio::stream_live_bars(&mut live48) {
            for i in 0..16 {
                let s = (live48[i * 3] as u16 + live48[i * 3 + 1] as u16 + live48[i * 3 + 2] as u16) / 3;
                bars[i] = (s as u8).clamp(8, 100);
            }
        } else if info.playing {
            for (i, slot) in bars.iter_mut().enumerate() {
                let k = (phase.wrapping_add((i as u32) * 19)) % 64;
                let tri = if k < 32 { k } else { 63 - k };
                *slot = (14 + (tri * 76) / 31).min(100) as u8;
            }
        } else {
            for (i, slot) in bars.iter_mut().enumerate() {
                *slot = (10 + ((i % 4) * 4)) as u8;
            }
        }
        let pct = info.progress_pct.min(100) as u8;
        let dur = 180u32;
        let elapsed = (dur * (pct as u32)) / 100;
        Self {
            title: if info.title.is_empty() {
                String::from("Not Playing")
            } else {
                info.title.clone()
            },
            artist: if info.subtitle.is_empty() {
                String::from("WMOS Music")
            } else {
                info.subtitle.clone()
            },
            album: String::from("Sequoia Sessions"),
            lyric_line: String::from(lyric_line),
            playing: info.playing,
            liked: false,
            progress_pct: pct,
            elapsed_secs: elapsed,
            duration_secs: dur,
            spectrum_bars: bars,
            accent: Color::rgb(252, 60, 108),
            dark,
        }
    }
}

/// Hit-test rectangles returned by [`render_now_playing_popover`].
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NowPlayingPopoverLayout {
    pub x: usize,
    pub y: usize,
    pub w: usize,
    pub h: usize,
    pub prev_btn: (usize, usize, usize, usize),
    pub play_btn: (usize, usize, usize, usize),
    pub next_btn: (usize, usize, usize, usize),
    pub like_btn: (usize, usize, usize, usize),
    pub airdrop_btn: (usize, usize, usize, usize),
    pub progress_bar: (usize, usize, usize, usize),
}

#[allow(dead_code)]
impl NowPlayingPopoverLayout {
    #[inline]
    fn inside(rect: (usize, usize, usize, usize), mx: usize, my: usize) -> bool {
        mx >= rect.0 && mx < rect.0.saturating_add(rect.2) && my >= rect.1 && my < rect.1.saturating_add(rect.3)
    }

    /// Hit-tests pointer coordinates against popover transport controls.
    pub fn hit_test(&self, mx: usize, my: usize) -> Option<NowPlayingButton> {
        if Self::inside(self.play_btn, mx, my) {
            Some(NowPlayingButton::PlayPause)
        } else if Self::inside(self.prev_btn, mx, my) {
            Some(NowPlayingButton::Prev)
        } else if Self::inside(self.next_btn, mx, my) {
            Some(NowPlayingButton::Next)
        } else if Self::inside(self.like_btn, mx, my) {
            Some(NowPlayingButton::Like)
        } else if Self::inside(self.airdrop_btn, mx, my) {
            Some(NowPlayingButton::AirDrop)
        } else {
            None
        }
    }
}

/// Renders the Menu Bar `Now Playing` frosted mini-popover with album art frame, live spectrum
/// bars, synced lyrics preview line, progress scrubber, and playback transport buttons.
#[allow(dead_code)]
pub fn render_now_playing_popover(
    fb: &mut Framebuffer,
    anchor_x: usize,
    top_y: usize,
    state: &NowPlayingPopoverState,
) -> NowPlayingPopoverLayout {
    let fw = fb.width();
    let fh = fb.height();
    let pw = 276usize.min(fw.saturating_sub(8));
    let ph = 158usize.min(fh.saturating_sub(8));
    let px = anchor_x.min(fw.saturating_sub(pw.saturating_add(4)));
    let py = top_y.min(fh.saturating_sub(ph.saturating_add(4)));

    let (glass_bg, glass_alpha, border_col, title_col, sub_col, pill_bg) = if state.dark {
        (
            Color::rgb(30, 34, 48),
            218u8,
            Color::rgb(122, 134, 168),
            Color::rgb(244, 248, 255),
            Color::rgb(172, 182, 206),
            Color::rgb(46, 52, 72),
        )
    } else {
        (
            Color::rgb(242, 245, 252),
            228u8,
            Color::rgb(206, 214, 230),
            Color::rgb(22, 26, 36),
            Color::rgb(96, 106, 126),
            Color::rgb(226, 232, 246),
        )
    };

    // Soft elevation shadow & frosted translucent card body.
    fb.draw_soft_shadow(px, py, pw, ph, 14, 8, 4, if state.dark { 110 } else { 64 });
    fb.fill_rounded_rect_alpha(px, py, pw, ph, 14, glass_bg, glass_alpha);
    fb.draw_rounded_rect_outline_alpha(px, py, pw, ph, 14, border_col, 175);

    // Album art thumbnail with diagonal vinyl/gradient motif.
    let art_x = px + 14;
    let art_y = py + 14;
    let art_s = 50usize;
    fb.fill_rounded_gradient_v(
        art_x,
        art_y,
        art_s,
        art_s,
        10,
        state.accent,
        Color::rgb(82, 58, 178),
    );
    fb.draw_circle_shaded_aa(
        (art_x + art_s / 2) as isize * 2,
        (art_y + art_s / 2) as isize * 2,
        28,
        Color::rgb(48, 52, 68),
        Color::rgb(26, 28, 36),
        Color::rgb(14, 16, 22),
        235,
    );
    fb.draw_circle_aa_alpha(
        (art_x + art_s / 2) as isize * 2,
        (art_y + art_s / 2) as isize * 2,
        8,
        state.accent,
        255,
    );
    fb.draw_circle_aa_alpha(
        (art_x + art_s / 2) as isize * 2,
        (art_y + art_s / 2) as isize * 2,
        3,
        Color::rgb(255, 255, 255),
        240,
    );
    fb.draw_rounded_rect_outline_alpha(art_x, art_y, art_s, art_s, 10, Color::rgb(255, 255, 255), 110);

    // Title, artist, and right-aligned live 16-bar spectrum visualizer.
    let text_x = art_x + art_s + 12;
    let text_max = px + pw - 16 - text_x;
    let _ = ttf::draw_str(fb, text_x, py + 14, &state.title, 13, title_col, text_max);
    let _ = ttf::draw_str(fb, text_x, py + 30, &state.artist, 11, sub_col, text_max);

    let spec_x = text_x;
    let spec_y = py + 47;
    let spec_h = 17usize;
    let bar_w = 5usize;
    let bar_gap = 2usize;
    for (i, &lvl) in state.spectrum_bars.iter().enumerate() {
        let bx = spec_x + i * (bar_w + bar_gap);
        if bx + bar_w > px + pw - 12 {
            break;
        }
        let bh = ((lvl as usize * spec_h) / 100).clamp(3, spec_h);
        let by = spec_y + spec_h - bh;
        let bc = if i % 3 == 0 {
            state.accent
        } else {
            state.accent.lerp(Color::rgb(112, 148, 255), (i as u8).saturating_mul(14))
        };
        fb.fill_rounded_rect_alpha(bx, by, bar_w, bh, 2, bc, if state.playing { 235 } else { 115 });
    }

    // Synced lyrics preview pill.
    let lyric_x = px + 14;
    let lyric_y = py + 74;
    let lyric_w = pw.saturating_sub(28);
    let lyric_h = 22usize;
    fb.fill_rounded_rect_alpha(lyric_x, lyric_y, lyric_w, lyric_h, 6, pill_bg, 200);
    let lyric_text = if state.lyric_line.is_empty() {
        "Lyrics ready · Press Play"
    } else {
        state.lyric_line.as_str()
    };
    let _ = ttf::draw_str(
        fb,
        lyric_x + 8,
        lyric_y + 5,
        lyric_text,
        10,
        title_col.lerp(state.accent, 64),
        lyric_w.saturating_sub(16),
    );

    // Scrubber progress bar & elapsed/duration timestamps.
    let bar_x = px + 14;
    let bar_y = py + 105;
    let bar_w_total = pw.saturating_sub(28);
    let bar_h = 5usize;
    let track_col = if state.dark {
        Color::rgb(68, 76, 98)
    } else {
        Color::rgb(198, 206, 222)
    };
    fb.fill_rounded_rect(bar_x, bar_y, bar_w_total, bar_h, 2, track_col);
    let fill_w = (bar_w_total * (state.progress_pct.min(100) as usize)) / 100;
    if fill_w > 0 {
        fb.fill_rounded_rect(bar_x, bar_y, fill_w.max(4).min(bar_w_total), bar_h, 2, state.accent);
    }

    let elapsed_txt = format!("{}:{:02}", state.elapsed_secs / 60, state.elapsed_secs % 60);
    let total_txt = format!("{}:{:02}", state.duration_secs / 60, state.duration_secs % 60);
    let _ = ttf::draw_str(fb, bar_x, bar_y + 8, &elapsed_txt, 9, sub_col, 48);
    let _ = ttf::draw_str(
        fb,
        bar_x + bar_w_total.saturating_sub(28),
        bar_y + 8,
        &total_txt,
        9,
        sub_col,
        32,
    );

    // Transport buttons row: Like, Prev, Play/Pause, Next, AirDrop.
    let row_y = py + 123;
    let btn_h = 26usize;
    let center_x = px + pw / 2;
    let play_btn = (center_x.saturating_sub(18), row_y, 36usize, btn_h);
    let prev_btn = (play_btn.0.saturating_sub(44), row_y + 2, 32usize, 22usize);
    let next_btn = (play_btn.0 + play_btn.2 + 12, row_y + 2, 32usize, 22usize);
    let like_btn = (px + 14, row_y + 2, 26usize, 22usize);
    let airdrop_btn = (px + pw - 40, row_y + 2, 26usize, 22usize);

    fb.fill_rounded_rect_alpha(prev_btn.0, prev_btn.1, prev_btn.2, prev_btn.3, 6, pill_bg, 220);
    fb.fill_rounded_rect_alpha(next_btn.0, next_btn.1, next_btn.2, next_btn.3, 6, pill_bg, 220);
    fb.fill_rounded_rect(play_btn.0, play_btn.1, play_btn.2, play_btn.3, 8, state.accent);
    fb.fill_rounded_rect_alpha(like_btn.0, like_btn.1, like_btn.2, like_btn.3, 6, pill_bg, 200);
    fb.fill_rounded_rect_alpha(airdrop_btn.0, airdrop_btn.1, airdrop_btn.2, airdrop_btn.3, 6, pill_bg, 200);

    // Draw crisp geometric transport glyphs.
    let icon_fg = title_col;
    let p_cx = (prev_btn.0 + prev_btn.2 / 2) as i64 * 16;
    let p_cy = (prev_btn.1 + prev_btn.3 / 2) as i64 * 16;
    fb.fill_triangle_aa((p_cx - 64, p_cy), (p_cx + 48, p_cy - 64), (p_cx + 48, p_cy + 64), icon_fg, 255);
    fb.fill_rect(prev_btn.0 + 9, prev_btn.1 + 7, 2, 8, icon_fg);

    let n_cx = (next_btn.0 + next_btn.2 / 2) as i64 * 16;
    let n_cy = (next_btn.1 + next_btn.3 / 2) as i64 * 16;
    fb.fill_triangle_aa((n_cx + 64, n_cy), (n_cx - 48, n_cy - 64), (n_cx - 48, n_cy + 64), icon_fg, 255);
    fb.fill_rect(next_btn.0 + next_btn.2 - 11, next_btn.1 + 7, 2, 8, icon_fg);

    let white = Color::rgb(255, 255, 255);
    if state.playing {
        let bx0 = play_btn.0 + 12;
        let by0 = play_btn.1 + 6;
        fb.fill_rect(bx0, by0, 4, 14, white);
        fb.fill_rect(bx0 + 8, by0, 4, 14, white);
    } else {
        let cx_i = (play_btn.0 + play_btn.2 / 2) as i64 * 16;
        let cy_i = (play_btn.1 + play_btn.3 / 2) as i64 * 16;
        fb.fill_triangle_aa((cx_i - 56, cy_i - 80), (cx_i - 56, cy_i + 80), (cx_i + 88, cy_i), white, 255);
    }

    let heart_col = if state.liked { state.accent } else { sub_col };
    let hcx = (like_btn.0 + like_btn.2 / 2) as isize * 2;
    let hcy = (like_btn.1 + like_btn.3 / 2) as isize * 2;
    fb.draw_circle_aa_alpha(hcx - 4, hcy - 2, 4, heart_col, 255);
    fb.draw_circle_aa_alpha(hcx + 4, hcy - 2, 4, heart_col, 255);
    fb.fill_triangle_aa(
        ((like_btn.0 + 8) as i64 * 16, (like_btn.1 + 10) as i64 * 16),
        ((like_btn.0 + 18) as i64 * 16, (like_btn.1 + 10) as i64 * 16),
        ((like_btn.0 + 13) as i64 * 16, (like_btn.1 + 17) as i64 * 16),
        heart_col,
        255,
    );

    // AirDrop concentric arcs indicator.
    let acx = (airdrop_btn.0 + airdrop_btn.2 / 2) as isize * 2;
    let acy = (airdrop_btn.1 + airdrop_btn.3 / 2 + 2) as isize * 2;
    let wave_col = Color::rgb(64, 152, 255);
    fb.draw_ring_aa(acx, acy, 10, 8, wave_col, 210);
    fb.draw_ring_aa(acx, acy, 6, 4, wave_col, 240);
    fb.draw_circle_aa_alpha(acx, acy, 2, wave_col, 255);

    NowPlayingPopoverLayout {
        x: px,
        y: py,
        w: pw,
        h: ph,
        prev_btn,
        play_btn,
        next_btn,
        like_btn,
        airdrop_btn,
        progress_bar: (bar_x, bar_y, bar_w_total, bar_h),
    }
}
