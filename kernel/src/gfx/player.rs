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
use crate::gfx::{font, i18n, ttf};
use crate::serial_println;

const SIDEBAR_W: usize = 206;
const TOP_HUD_H: usize = 34;
const CTRL_BAR_H: usize = 66;
const SPEED_STEPS_Q2: [u8; 4] = [2, 4, 6, 8]; // 0.5x, 1.0x, 1.5x, 2.0x
const MAX_SRT_BYTES: usize = 262_144;
const MAX_SRT_CUES: usize = 1024;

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
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum HoverTarget {
    None,
    Filter(LibraryFilter),
    Row(usize),
    Scrollbar,
    ToolbarToggleSidebar,
    ToolbarToggleGallery,
    ToolbarAirDrop,
    ToolbarInstallCodec,
    ToolbarCc,
    ToolbarSetWallpaper,
    ToolbarRotate,
    ToolbarEdit,
    TransportPrev,
    TransportPlay,
    TransportNext,
    TransportSpeed,
    TransportRepeat,
    TransportMute,
    TransportSlideshow,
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
    scroll_idx: usize,
    selected_path: String,
    active: Option<DecodedMedia>,
    prefetched_window: Option<(String, u32, usize, DecodedMedia)>,
    pending_plugin: Option<PendingPlugin>,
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
            scroll_idx: 0,
            selected_path: String::new(),
            active: None,
            prefetched_window: None,
            pending_plugin: None,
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

    pub fn toggle_play_pause(&mut self) -> bool {
        if self.active.is_none() {
            return self.open_audio_playlist().is_ok();
        }
        self.playing = !self.playing;
        self.last_frame_tick = pit::ticks();
        if matches!(self.active, Some(DecodedMedia::Audio { .. })) {
            if self.playing {
                audio::stream_resume(self.last_frame_tick);
            } else {
                audio::stream_pause();
            }
        }
        true
    }

    pub fn refresh_library(&mut self) {
        self.library = media::list_library();
        if self.active.is_none() && !self.library.is_empty() {
            // Auto-open first video (e.g. demo_h264.mp4 or wave_anim.gif), else first photo
            let first_path = self.library[0].path.clone();
            let _ = self.open_path(&first_path);
        }
    }

    pub fn open_audio_playlist(&mut self) -> Result<String, String> {
        self.library = media::list_library();
        self.filter = LibraryFilter::Audio;
        self.scroll_idx = 0;
        let first_audio = self
            .library
            .iter()
            .find(|e| e.kind == MediaKind::Audio && e.ext == "mp3")
            .or_else(|| self.library.iter().find(|e| e.kind == MediaKind::Audio))
            .map(|e| e.path.clone());
        match first_audio {
            Some(p) => self.open_path(&p),
            None => Err(String::from("No audio tracks found in Media Library")),
        }
    }

    pub fn open_path(&mut self, path: &str) -> Result<String, String> {
        self.library = media::list_library();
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
            DecodedMedia::Video { probe, frames, audio: aud, .. } => {
                audio::stream_stop();
                if let Some(a) = aud {
                    let _ = media::play_audio_track(a);
                }
                self.load_subtitles_for_video(&probe.path);
                let span_ms: u32 = frames.iter().map(|f| f.delay_ms.max(30)).sum();
                self.window_start_ms = 0;
                self.window_end_ms = span_ms.min(probe.duration_ms.max(span_ms));
                self.stream_chunk = 0;
                self.playing = true;
                self.frame_idx = 0;
                self.rotation_q = 0;
                self.last_frame_tick = pit::ticks();
                let msg = format!(
                    "{} {} {}x{} @ {}fps ({}f)",
                    probe.container, probe.codec, probe.width, probe.height, probe.fps, frames.len()
                );
                serial_println!(
                    "[wmos] player open video path={} codec={} frames={} srt_cues={}",
                    probe.path, probe.codec, frames.len(), self.subtitles.len()
                );
                msg
            }
            DecodedMedia::Photo { probe, .. } => {
                audio::stream_stop();
                self.clear_subtitles();
                self.playing = false;
                self.frame_idx = 0;
                self.rotation_q = 0;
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
                let _ = media::start_audio_stream(aud, self.playback_mode.is_stream_loop());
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
                    let _ = media::play_audio_track(a);
                }
                if self.selected_path != probe.path || self.subtitle_path.is_empty() {
                    self.load_subtitles_for_video(&probe.path);
                }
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
        let mut video_step_shuffle: Option<bool> = None;
        let mut audio_finished = false;
        let has_prefetch = self.prefetched_window.is_some();
        let repainted = {
            let Some(ref media_item) = self.active else {
                return false;
            };
            match media_item {
                DecodedMedia::Video { probe, frames, .. } => {
                    if !self.playing || frames.len() <= 1 {
                        false
                    } else {
                        let base_delay_ms = frames
                            .get(self.frame_idx)
                            .map_or(83, |f| f.delay_ms)
                            .clamp(30, 1500);
                        let delay_ms = scaled_delay_ms(base_delay_ms, self.speed_q2);
                        let delay_ticks = ((delay_ms as u64 * pit::HZ) / 1000).max(1);
                        if now_ticks.wrapping_sub(self.last_frame_tick) >= delay_ticks {
                            self.last_frame_tick = now_ticks;
                            if self.frame_idx + 1 < frames.len() {
                                self.frame_idx += 1;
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
                    if !self.slideshow {
                        false
                    } else if now_ticks.wrapping_sub(self.last_frame_tick) >= 300 {
                        self.last_frame_tick = now_ticks;
                        self.step_library(1);
                        true
                    } else {
                        false
                    }
                }
            }
        };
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

    fn current_video_pos_ms(&self, probe_duration_ms: u32, frame_count: usize) -> (u32, u32) {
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
                    let fw = (seg_w / 4).max(1);
                    let idx = ((mx - seg_x) / fw).min(3);
                    next = HoverTarget::Filter(match idx {
                        0 => LibraryFilter::All,
                        1 => LibraryFilter::Video,
                        2 => LibraryFilter::Photo,
                        _ => LibraryFilter::Audio,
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
            })
            .map(|(i, _)| i)
            .collect()
    }

    fn step_audio_playlist(&mut self, delta: isize) {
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
            Some(DecodedMedia::Video { probe, frames, .. }) => {
                if frames.is_empty() {
                    false
                } else if !self.playing {
                    if delta_ms < 0 {
                        self.frame_idx = if self.frame_idx == 0 {
                            frames.len() - 1
                        } else {
                            self.frame_idx - 1
                        };
                    } else {
                        self.frame_idx = (self.frame_idx + 1) % frames.len();
                    }
                    true
                } else {
                    let (cur_ms, total_dur) = self.current_video_pos_ms(probe.duration_ms, frames.len());
                    let target_ms = seek_clamp_ms(cur_ms, total_dur, delta_ms);
                    if codec::has_universal_video()
                        && (target_ms < self.window_start_ms || target_ms >= self.window_end_ms)
                    {
                        video_seek_req = Some((probe.path.clone(), target_ms));
                    } else {
                        let win_span = self.window_end_ms.saturating_sub(self.window_start_ms).max(1);
                        let local_ms = target_ms.saturating_sub(self.window_start_ms).min(win_span);
                        let mapped = ((local_ms as usize * frames.len()) / win_span as usize)
                            .min(frames.len() - 1);
                        // Ensure short clips (<5s) visibly step backward/forward on Arrow keys.
                        self.frame_idx = if mapped == self.frame_idx && frames.len() > 1 {
                            if delta_ms < 0 {
                                self.frame_idx.saturating_sub(1)
                            } else {
                                (self.frame_idx + 1).min(frames.len() - 1)
                            }
                        } else {
                            mapped
                        };
                        self.last_frame_tick = pit::ticks();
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
                if matches!(self.active, Some(DecodedMedia::Audio { .. })) {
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
                    self.refresh_library();
                    self.filter = LibraryFilter::Photo;
                }
                serial_println!("[wmos] player gallery open={}", self.gallery_mode);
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
                if matches!(self.active, Some(DecodedMedia::Audio { .. })) {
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
        if let Some(DecodedMedia::Video { probe, frames, .. }) = &self.active {
            if !frames.is_empty() {
                let total_dur = probe.duration_ms.max(1);
                let target_ms = ((rel as u64 * total_dur as u64) / bw as u64) as u32;
                if codec::has_universal_video()
                    && (target_ms < self.window_start_ms || target_ms >= self.window_end_ms)
                {
                    seek_req = Some((probe.path.clone(), target_ms));
                } else {
                    let win_span = self.window_end_ms.saturating_sub(self.window_start_ms).max(1);
                    let local_ms = target_ms.saturating_sub(self.window_start_ms).min(win_span);
                    let next_idx = ((local_ms as usize * frames.len()) / win_span as usize)
                        .min(frames.len() - 1);
                    let changed = next_idx != self.frame_idx;
                    self.frame_idx = next_idx;
                    self.last_frame_tick = pit::ticks();
                    return if is_drag { changed } else { true };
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

            // macOS Translucent Segmented Filter Control with unmistakable active rounded pill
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
            let filters: [(LibraryFilter, &str); 4] = [
                (LibraryFilter::All, i18n::tr("All", "全")),
                (LibraryFilter::Video, i18n::tr("Vid", "视")),
                (LibraryFilter::Photo, i18n::tr("Pic", "图")),
                (LibraryFilter::Audio, i18n::tr("Aud", "音")),
            ];
            let inner_x = seg_x + 2;
            let inner_w = seg_w.saturating_sub(4);
            let fw = inner_w / 4;
            for (i, (flt, lbl)) in filters.iter().enumerate() {
                let fx = inner_x + i * fw;
                let fy = seg_y + 2;
                let item_w = if i == 3 { (inner_x + inner_w).saturating_sub(fx) } else { fw };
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

                // Right-aligned small muted extension label (e.g. MP3, MP4, PNG)
                let ext_up = e.ext.to_ascii_uppercase();
                let ext_lbl = if ext_up.len() > 4 { &ext_up[..4] } else { ext_up.as_str() };
                let ext_w = ttf::text_width_px(ext_lbl, 10).min(34);
                let ext_x = row_x + row_w.saturating_sub(ext_w + 8);
                let ext_col = if sel {
                    if is_light { accent } else { Color::rgb(255, 168, 182) }
                } else if is_light {
                    Color::rgb(134, 142, 158)
                } else {
                    Color::rgb(116, 124, 142)
                };
                ttf::draw_str(fb, ext_x, ry + 6, ext_lbl, 10, ext_col, ext_w + 2);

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
                let name_max_w = ext_x.saturating_sub(name_x + 6);
                let shown_name = fit_label_ellipsis(&e.name, name_max_w);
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
                    row_w.saturating_sub(28),
                );
                self.clicks.push(ClickRegion {
                    x: row_x,
                    y: ry,
                    w: row_w,
                    h: row_h,
                    target: ClickTarget::SelectItem(lib_idx),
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

        let lib_lbl = i18n::tr("Lib", "库");
        let lib_w = (ttf::text_width_px(lib_lbl, 11) + 14).max(32);
        let lib_hov = self.hovered == HoverTarget::ToolbarToggleSidebar;
        draw_frosted_pill(fb, hx, tb_y, lib_w, tb_h, lib_lbl, false, lib_hov);
        self.clicks.push(ClickRegion {
            x: hx,
            y: tb_y,
            w: lib_w,
            h: tb_h,
            target: ClickTarget::ToggleSidebar,
        });
        hx += lib_w + 6;

        let gal_lbl = i18n::tr("Photos", "相册");
        let gal_w = (ttf::text_width_px(gal_lbl, 11) + 14).max(44);
        let gal_hov = self.hovered == HoverTarget::ToolbarToggleGallery;
        draw_frosted_pill(fb, hx, tb_y, gal_w, tb_h, gal_lbl, self.gallery_mode, gal_hov);
        self.clicks.push(ClickRegion {
            x: hx,
            y: tb_y,
            w: gal_w,
            h: tb_h,
            target: ClickTarget::ToggleGallery,
        });
        hx += gal_w + 10;

        let is_photo = matches!(self.active, Some(DecodedMedia::Photo { .. }));
        let is_video = matches!(self.active, Some(DecodedMedia::Video { .. }));
        let mut right_edge = stage_x + stage_w.saturating_sub(12);

        // Right-side clean monochrome frosted AirPlay / 投送 pill
        if !self.selected_path.is_empty() && !self.gallery_mode {
            let drop_lbl = i18n::tr("AirPlay", "投送");
            let drop_w = (ttf::text_width_px(drop_lbl, 11) + 16).max(46);
            right_edge = right_edge.saturating_sub(drop_w);
            let hov = self.hovered == HoverTarget::ToolbarAirDrop;
            draw_frosted_pill(fb, right_edge, tb_y, drop_w, tb_h, drop_lbl, false, hov);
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
            right_edge = right_edge.saturating_sub(6);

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
            right_edge = right_edge.saturating_sub(6);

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
            right_edge = right_edge.saturating_sub(8);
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
            let shown = fit_label_ellipsis(&top_sub, avail_w);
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

        // 3. Center Cinema Stage (Video Frame / Rotated Photo / Apple Music Stage)
        let vp_y = oy + TOP_HUD_H + 6;
        let ctrl_y = oy + ch.saturating_sub(CTRL_BAR_H);
        let vp_h = ctrl_y.saturating_sub(vp_y + 6);
        let vp_x = stage_x + 12;
        let vp_w = stage_w.saturating_sub(24);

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
                    let shown = fit_label_ellipsis(&e.name, cell_w.saturating_sub(14));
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
                        if let Some(frame) = frames.get(self.frame_idx.min(frames.len().saturating_sub(1))) {
                            draw_scaled_canvas(fb, vp_x, vp_y, vp_w, vp_h, &frame.pixels, *width, *height, 0);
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
                    Some(DecodedMedia::Photo { width, height, pixels, .. }) => {
                        draw_scaled_canvas(
                            fb,
                            vp_x,
                            vp_y,
                            vp_w,
                            vp_h,
                            pixels,
                            *width,
                            *height,
                            self.rotation_q,
                        );
                    }
                    Some(DecodedMedia::Audio { probe, audio: aud }) => {
                        // Apple Music Minimal Center Stage: Generous r=14 Album Art + Clean Title + Single Quiet Metadata Line + Smooth EQ
                        let card_h = vp_h.min(248);
                        let card_w = vp_w.min(540);
                        let card_x = vp_x + vp_w.saturating_sub(card_w) / 2;
                        let card_y = vp_y + vp_h.saturating_sub(card_h) / 2;

                        fb.draw_soft_shadow(card_x, card_y, card_w, card_h, 16, 14, 6, 108);
                        fb.fill_rounded_rect_alpha(card_x, card_y, card_w, card_h, 16, Color::rgb(22, 25, 36), 216);
                        fb.fill_rect_alpha(card_x + 16, card_y + 1, card_w.saturating_sub(32), 1, color::WHITE, 28);

                        // Generous rounded album cover (r=14 with soft shadow)
                        let art_sz = card_h.saturating_sub(40).clamp(84, 144).min(card_w / 3);
                        let art_x = card_x + 22;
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
                        } else {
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

                        let info_x = art_x + art_sz + 22;
                        let info_w = (card_x + card_w).saturating_sub(info_x + 22);

                        // Clean TrueType Track Title
                        let disp_title = if !aud.meta.title.is_empty() {
                            aud.meta.title.as_str()
                        } else {
                            probe.path.rsplit('/').next().unwrap_or("Sequoia Nocturne")
                        };
                        let shown_title = fit_label_ellipsis(disp_title, info_w);
                        let title_y = art_y + 6;
                        if use_ttf {
                            ttf::draw_str_shadowed(fb, info_x, title_y, &shown_title, 18, color::WHITE, 110, info_w);
                        } else {
                            fb.draw_str_clipped(info_x, title_y + 4, info_w, &shown_title, color::WHITE, None);
                        }

                        // Single quiet metadata line (e.g. "Sequoia Nocturne · MP3 128k · 44.1 kHz")
                        let sr_disp = if (probe.sample_rate % 1000) / 100 > 0 {
                            format!("{}.{} kHz", probe.sample_rate / 1000, (probe.sample_rate % 1000) / 100)
                        } else {
                            format!("{} kHz", probe.sample_rate / 1000)
                        };
                        let lead_meta = if !aud.meta.artist.is_empty() {
                            aud.meta.artist.as_str()
                        } else {
                            disp_title
                        };
                        let meta_line = if aud.meta.bitrate_kbps > 0 {
                            format!("{} · {} {}k · {}", lead_meta, probe.codec, aud.meta.bitrate_kbps, sr_disp)
                        } else {
                            format!("{} · {} · {}", lead_meta, probe.codec, sr_disp)
                        };
                        let shown_meta = fit_label_ellipsis(&meta_line, info_w);
                        let meta_y = title_y + 28;
                        ttf::draw_str(
                            fb,
                            info_x,
                            meta_y,
                            &shown_meta,
                            12,
                            Color::rgb(164, 174, 196),
                            info_w,
                        );

                        // Subtle animated smooth equalizer bars (calm Apple Music palette, never noisy!)
                        let wf_x = info_x;
                        let wf_w = info_w;
                        let wf_y = meta_y + 24;
                        let wf_h = (art_y + art_sz).saturating_sub(wf_y + 4).clamp(24, 52);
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
                                .clamp(10, 92) as usize;
                            let bx = wf_x + bi * slot_w;
                            if bx + bar_w > wf_x + wf_w {
                                break;
                            }
                            let bh = ((wf_h * pct) / 100).max(4);
                            let by = wf_y + wf_h.saturating_sub(bh) / 2;
                            if bi <= played_bars {
                                fb.fill_rounded_rect_alpha(
                                    bx,
                                    by,
                                    bar_w,
                                    bh,
                                    1,
                                    if bi == played_bars { accent.lighten(28) } else { accent },
                                    220,
                                );
                            } else {
                                fb.fill_rounded_rect_alpha(bx, by, bar_w, bh, 1, color::WHITE, 42);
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
        fb.draw_apple_slider(bar_x, scrub_y, bar_w, progress_pct as u8, accent, scrub_hov, true);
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
            fb.draw_apple_slider(
                vbar_x,
                vbar_y,
                vbar_w,
                eff_vol,
                Color::rgb(228, 234, 246),
                vol_hov,
                true,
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
                Color::rgb(206, 214, 230)
            };
            draw_speaker_glyph(fb, rx + 5, row_cy, muted || self.volume_pct == 0, spk_col);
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

        // Optional Photo Slideshow button on far left when viewing photos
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
            draw_play_glyph(fb, play_x + play_d / 2 + 1, row_cy, 6, glyph_dark);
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
}

fn draw_play_glyph(fb: &mut Framebuffer, cx: usize, cy: usize, half_h: usize, col: Color) {
    let w = (half_h * 2 * 4) / 5;
    let x0 = cx.saturating_sub(w / 2);
    let h = half_h.max(3);
    for dx in 0..=w {
        let span = (h * (w - dx)) / w.max(1);
        fb.fill_rect(x0 + dx, cy.saturating_sub(span), 1, span * 2 + 1, col);
    }
}

fn draw_pause_glyph(fb: &mut Framebuffer, cx: usize, cy: usize, half_h: usize, col: Color) {
    let bh = (half_h * 2).max(8);
    let top = cy.saturating_sub(bh / 2);
    fb.fill_rounded_rect(cx.saturating_sub(5), top, 3, bh, 1, col);
    fb.fill_rounded_rect(cx + 2, top, 3, bh, 1, col);
}

fn draw_prev_glyph(fb: &mut Framebuffer, cx: usize, cy: usize, col: Color) {
    let h = 5usize;
    fb.fill_rounded_rect(cx.saturating_sub(6), cy.saturating_sub(h), 2, h * 2 + 1, 1, col);
    let w = 7usize;
    let x_tip = cx.saturating_sub(3);
    for dx in 0..=w {
        let span = (h * dx) / w;
        fb.fill_rect(x_tip + dx, cy.saturating_sub(span), 1, span * 2 + 1, col);
    }
}

fn draw_next_glyph(fb: &mut Framebuffer, cx: usize, cy: usize, col: Color) {
    let h = 5usize;
    let w = 7usize;
    let x0 = cx.saturating_sub(4);
    for dx in 0..=w {
        let span = (h * (w - dx)) / w;
        fb.fill_rect(x0 + dx, cy.saturating_sub(span), 1, span * 2 + 1, col);
    }
    fb.fill_rounded_rect(cx + 4, cy.saturating_sub(h), 2, h * 2 + 1, 1, col);
}

fn draw_speaker_glyph(fb: &mut Framebuffer, x: usize, cy: usize, muted: bool, col: Color) {
    // Mini speaker body + cone
    fb.fill_rect(x, cy.saturating_sub(2), 3, 5, col);
    for dx in 0..4usize {
        let span = 2 + dx;
        fb.fill_rect(x + 3 + dx, cy.saturating_sub(span), 1, span * 2 + 1, col);
    }
    if muted {
        for d in 0..7usize {
            fb.put_pixel(x + 8 + d / 2, cy.saturating_sub(3) + d, col);
            fb.put_pixel(x + 11 - d / 2, cy.saturating_sub(3) + d, col);
        }
    } else {
        fb.fill_rect(x + 9, cy.saturating_sub(2), 1, 5, col);
        fb.fill_rect(x + 11, cy.saturating_sub(4), 1, 9, col);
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

fn fit_label_ellipsis(s: &str, max_w: usize) -> String {
    if font::text_width(s) <= max_w {
        return String::from(s);
    }
    let ell_w = font::text_width("..");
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
    out.push_str("..");
    out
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
