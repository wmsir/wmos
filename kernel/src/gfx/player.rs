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
use crate::gfx::{font, i18n};
use crate::serial_println;

const SIDEBAR_W: usize = 202;
const TOP_HUD_H: usize = 30;
const CTRL_BAR_H: usize = 54;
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

#[derive(Clone, Copy, PartialEq, Eq)]
enum LibraryFilter {
    All,
    Video,
    Photo,
    Audio,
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
    VolumeStep(i16),
    VolumeBar(usize, usize), // (bar_x, bar_w)
    ReplayAudio,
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
            ClickTarget::VolumeStep(delta) => {
                self.adjust_volume(delta);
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
            ClickTarget::ReplayAudio => {
                let played = match &self.active {
                    Some(DecodedMedia::Audio { audio: a, .. }) => {
                        media::start_audio_stream(a, self.playback_mode.is_stream_loop()).is_ok()
                    }
                    Some(DecodedMedia::Video { audio: Some(a), .. }) => {
                        media::play_audio_track(a).is_ok()
                    }
                    _ => audio::play_pcm(523, true).is_ok(),
                };
                if played {
                    self.playing = true;
                    self.frame_idx = 0;
                    self.eq_phase = 0;
                    self.last_frame_tick = pit::ticks();
                }
                self.status_msg = String::from(if played {
                    i18n::tr("Streaming Intel HDA PCM", "音频硬件流式播放中")
                } else {
                    i18n::tr("Audio hardware standby", "音频设备待机")
                });
                (true, PlayerAction::None)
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
            fb.fill_rect(ox, oy, cw, ch, Color::rgb(12, 14, 20));
            return;
        }

        let zh = i18n::is_zh();
        let is_light = pal.win_bg.r > 180;
        let sidebar_bg = if is_light {
            Color::rgb(236, 240, 248)
        } else {
            Color::rgb(22, 24, 32)
        };
        let stage_bg = Color::rgb(10, 12, 18);
        let hud_bg = Color::rgb(20, 23, 32);
        let sep_col = if is_light {
            Color::rgb(206, 212, 224)
        } else {
            Color::rgb(46, 52, 66)
        };
        let accent = Color::rgb(255, 69, 98);

        let show_sidebar = if cw >= 640 {
            self.sidebar_open
        } else if cw >= 420 {
            self.sidebar_user_toggled && self.sidebar_open
        } else {
            false
        };
        let stage_x = if show_sidebar { ox + SIDEBAR_W + 1 } else { ox };
        let stage_w = (ox + cw).saturating_sub(stage_x);

        // 1. Left Media Library Sidebar
        if show_sidebar {
            fb.fill_rect(ox, oy, SIDEBAR_W, ch, sidebar_bg);
            fb.fill_rect(ox + SIDEBAR_W, oy, 1, ch, sep_col);

            // Filter pill strip
            let filters: [(LibraryFilter, &str); 4] = [
                (LibraryFilter::All, i18n::tr("All", "全")),
                (LibraryFilter::Video, i18n::tr("Vid", "视")),
                (LibraryFilter::Photo, i18n::tr("Pic", "图")),
                (LibraryFilter::Audio, i18n::tr("Aud", "音")),
            ];
            let fw = (SIDEBAR_W.saturating_sub(14)) / 4;
            for (i, (flt, lbl)) in filters.iter().enumerate() {
                let fx = ox + 6 + i * (fw + 1);
                let fy = oy + 6;
                let active_f = self.filter == *flt;
                let bg = if active_f { accent } else { pal.surface_alt };
                let fg = if active_f { color::WHITE } else { pal.text_muted };
                fb.fill_rounded_rect(fx, fy, fw, 20, 5, bg);
                fb.draw_str_centered(fx, fy + 5, fw, lbl, fg, None);
                self.clicks.push(ClickRegion {
                    x: fx,
                    y: fy,
                    w: fw,
                    h: 20,
                    target: ClickTarget::SetFilter(*flt),
                });
            }

            let idxs = self.filtered_indices();
            let list_y0 = oy + 32;
            let row_h = 28usize;
            let max_rows = ch.saturating_sub(38) / (row_h + 3);
            let max_scroll = idxs.len().saturating_sub(max_rows.max(1));
            if self.scroll_idx > max_scroll {
                self.scroll_idx = max_scroll;
            }

            for (row_i, &lib_idx) in idxs.iter().skip(self.scroll_idx).take(max_rows).enumerate() {
                let e = &self.library[lib_idx];
                let ry = list_y0 + row_i * (row_h + 3);
                let sel = e.path == self.selected_path;
                let rbg = if sel {
                    Color::rgb(38, 108, 224)
                } else if is_light {
                    Color::rgb(228, 233, 244)
                } else {
                    Color::rgb(31, 35, 46)
                };
                fb.fill_rounded_rect(ox + 6, ry, SIDEBAR_W - 12, row_h, 6, rbg);

                let badge_col = match e.ext.as_str() {
                    "mp4" | "mov" | "m4v" | "h264" | "hevc" | "h265" => Color::rgb(245, 72, 100),
                    "mkv" | "webm" | "flv" | "ts" | "mts" | "mpg" | "ogv" | "3gp" => Color::rgb(108, 92, 231),
                    "avi" | "wmv" => Color::rgb(242, 154, 46),
                    "gif" => Color::rgb(176, 98, 248),
                    "wav" | "mp3" | "m4a" | "aac" | "ogg" | "opus" | "flac" | "ac3" => Color::rgb(42, 188, 224),
                    _ => Color::rgb(42, 196, 120),
                };
                let ext_up = e.ext.to_ascii_uppercase();
                let ext_lbl = if ext_up.len() > 4 { &ext_up[..4] } else { ext_up.as_str() };
                fb.fill_rounded_rect(ox + 10, ry + 5, 38, 17, 4, badge_col);
                fb.draw_str_centered(ox + 10, ry + 10, 38, ext_lbl, color::WHITE, None);

                let fg = if sel { color::WHITE } else { pal.text_primary };
                let sub_fg = if sel { Color::rgb(220, 236, 255) } else { pal.text_muted };
                let name_max_w = SIDEBAR_W.saturating_sub(62);
                let shown_name = fit_label_ellipsis(&e.name, name_max_w);
                fb.draw_str_clipped(
                    ox + 52,
                    ry + 4,
                    name_max_w,
                    &shown_name,
                    fg,
                    None,
                );
                let sz_s = if e.size >= 1024 {
                    format!("{} KB", e.size / 1024)
                } else {
                    format!("{} B", e.size)
                };
                fb.draw_str_clipped(
                    ox + 52,
                    ry + 16,
                    SIDEBAR_W.saturating_sub(64),
                    &sz_s,
                    sub_fg,
                    None,
                );
                self.clicks.push(ClickRegion {
                    x: ox + 6,
                    y: ry,
                    w: SIDEBAR_W - 12,
                    h: row_h,
                    target: ClickTarget::SelectItem(lib_idx),
                });
            }
        }

        // 2. Cinema Stage Background + Top HUD Bar
        fb.fill_rect(stage_x, oy, stage_w, ch, stage_bg);
        fb.fill_rect(stage_x, oy, stage_w, TOP_HUD_H, hud_bg);
        fb.draw_hline(stage_x, oy + TOP_HUD_H - 1, stage_w, Color::rgb(38, 44, 58));

        let mut hx = stage_x + 8;
        let lib_lbl = i18n::tr("Lib", "库");
        let lib_w = (font::text_width(lib_lbl) + 12).max(30);
        fb.fill_rounded_rect(hx, oy + 5, lib_w, 20, 5, Color::rgb(42, 48, 64));
        fb.draw_str_centered(hx, oy + 10, lib_w, lib_lbl, color::WHITE, None);
        self.clicks.push(ClickRegion {
            x: hx,
            y: oy + 5,
            w: lib_w,
            h: 20,
            target: ClickTarget::ToggleSidebar,
        });
        hx += lib_w + 6;

        let gal_lbl = i18n::tr("Photos", "相册");
        let gal_w = (font::text_width(gal_lbl) + 12).max(40);
        fb.fill_rounded_rect(
            hx,
            oy + 5,
            gal_w,
            20,
            5,
            if self.gallery_mode { Color::rgb(10, 132, 255) } else { Color::rgb(42, 48, 64) },
        );
        fb.draw_str_centered(hx, oy + 10, gal_w, gal_lbl, color::WHITE, None);
        self.clicks.push(ClickRegion {
            x: hx,
            y: oy + 5,
            w: gal_w,
            h: 20,
            target: ClickTarget::ToggleGallery,
        });
        hx += gal_w + 8;

        let is_photo = matches!(self.active, Some(DecodedMedia::Photo { .. }));
        let is_video = matches!(self.active, Some(DecodedMedia::Video { .. }));
        let mut right_edge = stage_x + stage_w - 14;

        // Right-side AirDrop 1-click LAN Share button
        if !self.selected_path.is_empty() && !self.gallery_mode {
            let drop_lbl = i18n::tr("Drop", "投送");
            let drop_w = (font::text_width(drop_lbl) + 12).max(40);
            right_edge = right_edge.saturating_sub(drop_w);
            fb.fill_rounded_rect(right_edge, oy + 5, drop_w, 20, 5, Color::rgb(10, 132, 255));
            fb.draw_str_centered(right_edge, oy + 10, drop_w, drop_lbl, color::WHITE, None);
            self.clicks.push(ClickRegion {
                x: right_edge,
                y: oy + 5,
                w: drop_w,
                h: 20,
                target: ClickTarget::AirDropShare,
            });
            right_edge = right_edge.saturating_sub(6);
        }

        // Right-side Codec Plugin status / 1-click install badge
        let has_ff = codec::has_universal_video();
        let plug_lbl = if has_ff {
            i18n::tr("FFmpeg", "全能插件")
        } else {
            i18n::tr("+Codec", "+装插件")
        };
        let plug_w = (font::text_width(plug_lbl) + 12).max(48);
        right_edge = right_edge.saturating_sub(plug_w);
        fb.fill_rounded_rect(
            right_edge,
            oy + 5,
            plug_w,
            20,
            5,
            if has_ff { Color::rgb(24, 148, 96) } else { Color::rgb(218, 134, 24) },
        );
        fb.draw_str_centered(right_edge, oy + 10, plug_w, plug_lbl, color::WHITE, None);
        if !has_ff {
            self.clicks.push(ClickRegion {
                x: right_edge,
                y: oy + 5,
                w: plug_w,
                h: 20,
                target: ClickTarget::InstallPlugin("ffmpeg-universal"),
            });
        }
        right_edge = right_edge.saturating_sub(6);

        if is_video {
            let cc_lbl = if !self.subtitles.is_empty() { "CC*" } else { "CC" };
            let cc_w = (font::text_width(cc_lbl) + 12).max(34);
            right_edge = right_edge.saturating_sub(cc_w);
            let cc_bg = if self.cc_enabled {
                if !self.subtitles.is_empty() {
                    Color::rgb(26, 138, 224)
                } else {
                    Color::rgb(52, 82, 132)
                }
            } else {
                Color::rgb(42, 48, 64)
            };
            fb.fill_rounded_rect(right_edge, oy + 5, cc_w, 20, 5, cc_bg);
            fb.draw_str_centered(right_edge, oy + 10, cc_w, cc_lbl, color::WHITE, None);
            self.clicks.push(ClickRegion {
                x: right_edge,
                y: oy + 5,
                w: cc_w,
                h: 20,
                target: ClickTarget::ToggleCc,
            });
            right_edge = right_edge.saturating_sub(6);
        }

        if is_photo {
            let bg_lbl = i18n::tr("Set BG", "设为壁纸");
            let bg_w = (font::text_width(bg_lbl) + 12).max(52);
            right_edge = right_edge.saturating_sub(bg_w);
            fb.fill_rounded_rect(right_edge, oy + 5, bg_w, 20, 5, Color::rgb(24, 152, 92));
            fb.draw_str_centered(right_edge, oy + 10, bg_w, bg_lbl, color::WHITE, None);
            self.clicks.push(ClickRegion {
                x: right_edge,
                y: oy + 5,
                w: bg_w,
                h: 20,
                target: ClickTarget::SetWallpaper,
            });
            right_edge = right_edge.saturating_sub(6);

            let rot_lbl = i18n::tr("Rot90", "旋转");
            let rot_w = (font::text_width(rot_lbl) + 12).max(40);
            right_edge = right_edge.saturating_sub(rot_w);
            fb.fill_rounded_rect(right_edge, oy + 5, rot_w, 20, 5, Color::rgb(52, 60, 82));
            fb.draw_str_centered(right_edge, oy + 10, rot_w, rot_lbl, color::WHITE, None);
            self.clicks.push(ClickRegion {
                x: right_edge,
                y: oy + 5,
                w: rot_w,
                h: 20,
                target: ClickTarget::RotatePhoto,
            });
            right_edge = right_edge.saturating_sub(6);

            let edit_lbl = i18n::tr("Edit", "编辑");
            let edit_w = (font::text_width(edit_lbl) + 12).max(40);
            right_edge = right_edge.saturating_sub(edit_w);
            fb.fill_rounded_rect(right_edge, oy + 5, edit_w, 20, 5, Color::rgb(48, 118, 224));
            fb.draw_str_centered(right_edge, oy + 10, edit_w, edit_lbl, color::WHITE, None);
            self.clicks.push(ClickRegion {
                x: right_edge,
                y: oy + 5,
                w: edit_w,
                h: 20,
                target: ClickTarget::EditInPaint,
            });
            right_edge = right_edge.saturating_sub(8);
        }

        // Codec & Title pill in Top HUD
        if let Some(ref item) = self.active {
            let (badge_txt, badge_col, title_txt) = match item {
                DecodedMedia::Video { probe, .. } => {
                    let b = if probe.audio_codec != "none" && !probe.audio_codec.is_empty() {
                        format!("{} {}+{}", probe.container, probe.codec, probe.audio_codec)
                    } else {
                        format!("{} {}", probe.container, probe.codec)
                    };
                    let t = format!(
                        "{} {}x{} {}fps",
                        probe.path.rsplit('/').next().unwrap_or(&probe.path),
                        probe.width,
                        probe.height,
                        probe.fps
                    );
                    (b, accent, t)
                }
                DecodedMedia::Photo { probe, .. } => {
                    let b = if probe.width >= 3840 {
                        format!("{} 4K", probe.container)
                    } else {
                        probe.container.clone()
                    };
                    let t = format!(
                        "{} ({}x{})",
                        probe.path.rsplit('/').next().unwrap_or(&probe.path),
                        probe.width,
                        probe.height
                    );
                    (b, Color::rgb(34, 178, 108), t)
                }
                DecodedMedia::Audio { probe, audio: aud } => {
                    let b = if aud.meta.bitrate_kbps > 0 {
                        format!("{} {}k", probe.codec, aud.meta.bitrate_kbps)
                    } else {
                        format!("{} {}", probe.container, probe.codec)
                    };
                    let title_name = if !aud.meta.title.is_empty() {
                        aud.meta.title.as_str()
                    } else {
                        probe.path.rsplit('/').next().unwrap_or(&probe.path)
                    };
                    let t = format!(
                        "{} {}Hz {}ch",
                        title_name,
                        probe.sample_rate,
                        probe.channels
                    );
                    (b, Color::rgb(42, 188, 224), t)
                }
            };
            let bw = (font::text_width(&badge_txt) + 12).min(164);
            if hx + bw + 8 < right_edge {
                fb.fill_rounded_rect(hx, oy + 6, bw, 18, 5, badge_col);
                fb.draw_str_centered(hx, oy + 10, bw, &badge_txt, color::WHITE, None);
                hx += bw + 8;
            }
            if hx + 20 < right_edge {
                let avail_w = right_edge.saturating_sub(hx);
                let shown_title = fit_label_ellipsis(&title_txt, avail_w);
                fb.draw_str_clipped(
                    hx,
                    oy + 10,
                    avail_w,
                    &shown_title,
                    Color::rgb(232, 238, 248),
                    None,
                );
            }
        } else {
            let empty_msg = i18n::tr("Select an MP4 / AVI / GIF / Photo from library", "从左侧选择 MP4 / AVI / GIF / 照片播放");
            fb.draw_str_clipped(hx, oy + 10, right_edge.saturating_sub(hx), empty_msg, pal.text_muted, None);
        }

        // 3. Cinema Viewport (Video Frame / Rotated Photo / Audio Spectrum)
        let vp_y = oy + TOP_HUD_H + 4;
        let ctrl_y = oy + ch.saturating_sub(CTRL_BAR_H);
        let vp_h = ctrl_y.saturating_sub(vp_y + 4);
        let vp_x = stage_x + 8;
        let vp_w = stage_w.saturating_sub(16);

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
                    format!("相册网格 ({} 张照片 — 点击大图预览 / 设壁纸 / 隔空投送)", photos.len())
                } else {
                    format!("Photo Gallery ({} photos — click to view / wallpaper / AirDrop)", photos.len())
                };
                fb.draw_str_clipped(vp_x + 4, vp_y + 4, vp_w.saturating_sub(8), &header_s, Color::rgb(210, 224, 246), None);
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
                    fb.fill_rounded_rect(cx + 12, cy + 12, 40, 16, 4, Color::rgb(14, 18, 28));
                    fb.draw_str_centered(cx + 12, cy + 16, 40, &ext_up, color::WHITE, None);
                    let sz_lbl = format!("{} KB", (e.size / 1024).max(1));
                    fb.draw_str_clipped(cx + 58, cy + 16, cell_w.saturating_sub(68), &sz_lbl, Color::rgb(228, 238, 255), None);
                    let shown = fit_label_ellipsis(&e.name, cell_w.saturating_sub(14));
                    fb.draw_str_clipped(cx + 7, cy + 56, cell_w.saturating_sub(14), &shown, color::WHITE, None);
                    let src_lbl = if e.path.starts_with("usb/") {
                        "USB"
                    } else if e.path.starts_with("disk/") {
                        "Disk"
                    } else {
                        "Photos"
                    };
                    fb.draw_str_clipped(cx + 7, cy + 69, cell_w.saturating_sub(14), src_lbl, pal.text_muted, None);
                    if sel {
                        fb.draw_rounded_rect_outline(cx, cy, cell_w, cell_h, 10, Color::rgb(46, 160, 255));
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
                                fb.draw_rounded_rect_outline_alpha(
                                    cap_x,
                                    cap_y,
                                    cap_w,
                                    cap_h,
                                    7,
                                    Color::rgb(120, 140, 176),
                                    96,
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
                    let card_h = vp_h.min(252);
                    let card_w = vp_w.saturating_sub(24);
                    let card_x = vp_x + 12;
                    let card_y = vp_y + (vp_h.saturating_sub(card_h)) / 2;
                    fb.draw_soft_shadow(card_x, card_y, card_w, card_h, 14, 12, 5, 118);
                    fb.fill_rounded_rect_alpha(card_x, card_y, card_w, card_h, 14, Color::rgb(18, 24, 38), 220);
                    fb.draw_rounded_rect_outline_alpha(card_x, card_y, card_w, card_h, 14, color::WHITE, 38);

                    // Left Album Cover Art (decoded from MP3 ID3 APIC) with soft drop shadow
                    let art_sz = card_h.saturating_sub(42).clamp(80, 126);
                    let art_x = card_x + 16;
                    let art_y = card_y + (card_h.saturating_sub(art_sz)) / 2;
                    if !aud.meta.cover_pixels.is_empty() && aud.meta.cover_w > 0 && aud.meta.cover_h > 0 {
                        fb.draw_soft_shadow(art_x, art_y, art_sz, art_sz, 10, 8, 4, 130);
                        draw_scaled_canvas(
                            fb,
                            art_x,
                            art_y,
                            art_sz,
                            art_sz,
                            &aud.meta.cover_pixels,
                            aud.meta.cover_w,
                            aud.meta.cover_h,
                            0,
                        );
                        fb.draw_rounded_rect_outline_alpha(art_x, art_y, art_sz, art_sz, 4, color::WHITE, 48);
                    } else {
                        fb.fill_rounded_rect(art_x, art_y, art_sz, art_sz, 10, Color::rgb(14, 18, 28));
                        let cx2 = ((art_x + art_sz / 2) as isize) * 2;
                        let cy2 = ((art_y + art_sz / 2) as isize) * 2;
                        let r_outer = (art_sz as isize).saturating_sub(14);
                        fb.draw_circle_aa(cx2, cy2, r_outer, Color::rgb(34, 42, 62));
                        fb.draw_circle_aa(cx2, cy2, (r_outer * 3) / 4, Color::rgb(24, 30, 44));
                        fb.draw_circle_aa(cx2, cy2, r_outer / 3, accent);
                        fb.draw_circle_aa(cx2, cy2, 8, Color::rgb(16, 20, 30));
                    }

                    // Right Track ID3 Metadata + Track Index + Status Badges + Synchronized 48-bar EQ
                    let info_x = art_x + art_sz + 16;
                    let info_w = (card_x + card_w).saturating_sub(info_x + 16);
                    let aud_idxs: Vec<usize> = self
                        .library
                        .iter()
                        .enumerate()
                        .filter(|(_, e)| e.kind == MediaKind::Audio)
                        .map(|(i, _)| i)
                        .collect();
                    let track_total = aud_idxs.len().max(1);
                    let track_pos = aud_idxs
                        .iter()
                        .position(|&i| self.library[i].path == probe.path)
                        .map_or(1, |p| p + 1);
                    let trk_lbl = if zh {
                        format!("曲目 {}/{}", track_pos, track_total)
                    } else {
                        format!("Track {}/{}", track_pos, track_total)
                    };
                    let trk_w = (font::text_width(&trk_lbl) + 12).min(info_w / 2);
                    let rpl_lbl = i18n::tr("Replay", "重播");
                    let rpl_w = (font::text_width(rpl_lbl) + 12).max(40);
                    let title_right = (info_x + info_w).saturating_sub(trk_w + rpl_w + 10);
                    let title_w = title_right.saturating_sub(info_x).max(40);

                    let disp_title = if !aud.meta.title.is_empty() {
                        aud.meta.title.as_str()
                    } else {
                        probe.path.rsplit('/').next().unwrap_or("Audio")
                    };
                    let shown_title = fit_label_ellipsis(disp_title, title_w);
                    if crate::gfx::ttf::info().is_some() || crate::gfx::ttf::has_cjk_ttf() {
                        crate::gfx::ttf::draw_str_shadowed(fb, info_x, card_y + 13, &shown_title, 15, color::WHITE, 90, title_w);
                    } else {
                        fb.draw_str_clipped(info_x, card_y + 16, title_w, &shown_title, color::WHITE, None);
                    }

                    if info_w >= trk_w + rpl_w + 48 {
                        let rpl_x = (info_x + info_w).saturating_sub(rpl_w);
                        fb.fill_rounded_rect(rpl_x, card_y + 13, rpl_w, 18, 5, Color::rgb(42, 52, 74));
                        fb.draw_str_centered(rpl_x, card_y + 17, rpl_w, rpl_lbl, Color::rgb(212, 226, 248), None);
                        self.clicks.push(ClickRegion {
                            x: rpl_x,
                            y: card_y + 13,
                            w: rpl_w,
                            h: 18,
                            target: ClickTarget::ReplayAudio,
                        });
                        let trk_x = rpl_x.saturating_sub(trk_w + 5);
                        fb.fill_rounded_rect(trk_x, card_y + 13, trk_w, 18, 5, Color::rgb(30, 56, 94));
                        fb.draw_str_centered(trk_x, card_y + 17, trk_w, &trk_lbl, Color::rgb(138, 212, 255), None);
                    }

                    let sub_line = if !aud.meta.artist.is_empty() && !aud.meta.album.is_empty() {
                        format!("{} - {}", aud.meta.artist, aud.meta.album)
                    } else if !aud.meta.artist.is_empty() {
                        aud.meta.artist.clone()
                    } else {
                        String::from(probe.path.rsplit('/').next().unwrap_or("WMOS Audio"))
                    };
                    let shown_sub = fit_label_ellipsis(&sub_line, info_w);
                    fb.draw_str_clipped(info_x, card_y + 36, info_w, &shown_sub, Color::rgb(186, 200, 224), None);

                    // Format / sample-rate + clickable Speed / Mode / Volume badges row
                    let mut badge_x = info_x;
                    let badge_y = card_y + 54;
                    let sr_khz = format_sample_rate_khz(probe.sample_rate);
                    let fmt_lbl = if aud.meta.bitrate_kbps > 0 {
                        format!("{} {}k {}", probe.codec, aud.meta.bitrate_kbps, sr_khz)
                    } else {
                        format!("{} {} {}ch", probe.codec, sr_khz, probe.channels)
                    };
                    let fmt_w = (font::text_width(&fmt_lbl) + 12).min(info_w);
                    if badge_x + fmt_w <= info_x + info_w {
                        fb.fill_rounded_rect(badge_x, badge_y, fmt_w, 18, 5, Color::rgb(26, 78, 108));
                        fb.draw_str_centered(badge_x, badge_y + 4, fmt_w, &fmt_lbl, Color::rgb(148, 232, 255), None);
                        badge_x += fmt_w + 5;
                    }

                    let sp_lbl = speed_label(self.speed_q2);
                    let sp_w = font::text_width(sp_lbl) + 10;
                    if badge_x + sp_w <= info_x + info_w {
                        let sp_bg = if self.speed_q2 == 4 {
                            Color::rgb(42, 52, 72)
                        } else {
                            Color::rgb(138, 86, 24)
                        };
                        fb.fill_rounded_rect(badge_x, badge_y, sp_w, 18, 5, sp_bg);
                        fb.draw_str_centered(badge_x, badge_y + 4, sp_w, sp_lbl, color::WHITE, None);
                        self.clicks.push(ClickRegion {
                            x: badge_x,
                            y: badge_y,
                            w: sp_w,
                            h: 18,
                            target: ClickTarget::CycleSpeed,
                        });
                        badge_x += sp_w + 5;
                    }

                    let md_lbl = self.playback_mode.label();
                    let md_w = font::text_width(md_lbl) + 10;
                    if badge_x + md_w <= info_x + info_w {
                        let md_bg = match self.playback_mode {
                            PlaybackMode::Off => Color::rgb(42, 52, 72),
                            PlaybackMode::RepeatAll => Color::rgb(34, 118, 208),
                            PlaybackMode::RepeatOne => Color::rgb(28, 152, 112),
                            PlaybackMode::Shuffle => Color::rgb(156, 78, 218),
                        };
                        fb.fill_rounded_rect(badge_x, badge_y, md_w, 18, 5, md_bg);
                        fb.draw_str_centered(badge_x, badge_y + 4, md_w, md_lbl, color::WHITE, None);
                        self.clicks.push(ClickRegion {
                            x: badge_x,
                            y: badge_y,
                            w: md_w,
                            h: 18,
                            target: ClickTarget::CycleMode,
                        });
                        badge_x += md_w + 5;
                    }

                    let (_, muted, _) = audio::mixer_state();
                    let vol_lbl = if muted || self.volume_pct == 0 {
                        String::from("Muted")
                    } else {
                        format!("Vol {}%", self.volume_pct)
                    };
                    let vol_w = font::text_width(&vol_lbl) + 10;
                    if badge_x + vol_w <= info_x + info_w {
                        let vol_bg = if muted || self.volume_pct == 0 {
                            Color::rgb(142, 48, 62)
                        } else {
                            Color::rgb(36, 74, 88)
                        };
                        fb.fill_rounded_rect(badge_x, badge_y, vol_w, 18, 5, vol_bg);
                        fb.draw_str_centered(badge_x, badge_y + 4, vol_w, &vol_lbl, color::WHITE, None);
                        self.clicks.push(ClickRegion {
                            x: badge_x,
                            y: badge_y,
                            w: vol_w,
                            h: 18,
                            target: ClickTarget::ToggleMute,
                        });
                    }

                    // Smooth Synchronized 48-bar EQ Spectrum Visualizer (live across seek & pause)
                    let wf_x = info_x;
                    let wf_w = info_w;
                    let wf_y = card_y + 82;
                    let wf_h = card_h.saturating_sub(100).max(32);
                    let mut live_bars = [0u8; 48];
                    let has_live = audio::stream_live_bars(&mut live_bars);
                    let base_bars: &[u8] = if has_live { &live_bars } else { &aud.waveform };
                    let mut shaped = [6u8; 48];
                    let ph = self.eq_phase;
                    let gain_pct = if muted { 18u32 } else { (self.volume_pct as u32).max(18) };
                    for i in 0..48 {
                        let raw = base_bars.get(i).copied().unwrap_or(10) as u32;
                        let prev = if i > 0 {
                            base_bars.get(i - 1).copied().unwrap_or(raw as u8) as u32
                        } else {
                            raw
                        };
                        let next = if i + 1 < base_bars.len() {
                            base_bars[i + 1] as u32
                        } else {
                            raw
                        };
                        let smoothed = (prev + raw * 2 + next) / 4;
                        let wave = if self.playing {
                            let tri = ((i as u32).wrapping_mul(7).wrapping_add(ph.wrapping_mul(3))) & 15;
                            let tri_sym = if tri < 8 { tri } else { 15 - tri };
                            78u32 + tri_sym * 4 // 78%..106% smooth harmonic motion
                        } else {
                            82u32
                        };
                        let scaled = (smoothed.saturating_mul(wave).saturating_mul(gain_pct)) / (100 * 100);
                        shaped[i] = scaled.clamp(6, 100) as u8;
                    }
                    let slot_w = (wf_w / 48).max(3);
                    let bar_w = slot_w.saturating_sub(2).max(2);
                    for (i, &pct) in shaped.iter().enumerate() {
                        let bx = wf_x + i * slot_w;
                        if bx + bar_w > wf_x + wf_w {
                            break;
                        }
                        let bh = ((wf_h * (pct as usize)) / 100).max(4);
                        let by = wf_y + (wf_h.saturating_sub(bh)) / 2;
                        let col = if i == self.frame_idx {
                            Color::rgb(255, 118, 152)
                        } else if i < self.frame_idx {
                            Color::rgb(56, 206, 248)
                        } else {
                            Color::rgb(58, 72, 100)
                        };
                        fb.fill_rounded_rect(bx, by, bar_w, bh, 2, col);
                    }
                }
                None => {
                    if let Some(ref pend) = self.pending_plugin {
                        let card_w = vp_w.saturating_sub(28).min(410);
                        let card_h = vp_h.saturating_sub(18).min(196);
                        let cx = vp_x + (vp_w.saturating_sub(card_w)) / 2;
                        let cy = vp_y + (vp_h.saturating_sub(card_h)) / 2;
                        fb.fill_rounded_rect(cx, cy, card_w, card_h, 12, Color::rgb(22, 26, 38));
                        fb.draw_rounded_rect_outline(cx, cy, card_w, card_h, 12, Color::rgb(82, 98, 138));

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
                        fb.fill_rounded_rect(btn_x, btn_y, btn_w, 28, 7, Color::rgb(26, 162, 102));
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
                            "WMOS 影音播放器 — 支持 MP4/MKV/WebM/AVI/GIF/MP3/WAV/WebP/4K 照片"
                        } else {
                            "WMOS Media Player — MP4/MKV/WebM/AVI/GIF/MP3/WAV/WebP & 4K Photos"
                        };
                        fb.draw_str_centered(vp_x, vp_y + vp_h / 2 - 6, vp_w, hint, Color::rgb(148, 160, 184), None);
                    }
                }
            }
            }
        }

        // 4. Bottom QuickTime Transport Control Bar
        fb.fill_rect(stage_x, ctrl_y, stage_w, CTRL_BAR_H, hud_bg);
        fb.draw_hline(stage_x, ctrl_y, stage_w, Color::rgb(40, 46, 62));

        // Progress / Scrubbing Timeline
        let bar_x = stage_x + 12;
        let bar_w = stage_w.saturating_sub(24);
        let bar_y = ctrl_y + 8;
        fb.fill_rounded_rect(bar_x, bar_y, bar_w, 6, 3, Color::rgb(46, 52, 70));

        let (progress_pct, time_label) = match &self.active {
            Some(DecodedMedia::Video { probe, frames, .. }) => {
                let total = frames.len().max(1);
                let (cur_ms, total_dur) = self.current_video_pos_ms(probe.duration_ms, total);
                let pct = ((cur_ms as usize) * 100) / (total_dur.max(1) as usize);
                let lbl = format!(
                    "C{} F{}/{} {:02}:{:02}/{:02}:{:02}",
                    self.stream_chunk + 1,
                    self.frame_idx + 1,
                    total,
                    (cur_ms / 1000) / 60,
                    (cur_ms / 1000) % 60,
                    (total_dur / 1000) / 60,
                    (total_dur / 1000) % 60
                );
                (pct.min(100), lbl)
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
                let lbl = format!(
                    "{:02}:{:02}/{:02}:{:02} {}",
                    (pos / 1000) / 60,
                    (pos / 1000) % 60,
                    (dur / 1000) / 60,
                    (dur / 1000) % 60,
                    probe.codec
                );
                (pct, lbl)
            }
            Some(DecodedMedia::Photo { probe, .. }) => {
                let idxs = self.filtered_indices();
                let pos = idxs
                    .iter()
                    .position(|&i| self.library[i].path == self.selected_path)
                    .map_or(1, |p| p + 1);
                let pct = if idxs.is_empty() { 100 } else { (pos * 100) / idxs.len() };
                (pct.min(100), format!("{} {}/{}", probe.container, pos, idxs.len().max(1)))
            }
            None => (0, String::from("00:00")),
        };

        let fill_w = (bar_w * progress_pct) / 100;
        if fill_w > 0 {
            fb.fill_rounded_rect(bar_x, bar_y, fill_w.max(6), 6, 3, accent);
        }
        let knob_x = bar_x + fill_w.min(bar_w.saturating_sub(2));
        fb.draw_circle_aa((knob_x as isize) * 2, ((bar_y + 3) as isize) * 2, 10, color::WHITE);
        self.clicks.push(ClickRegion {
            x: bar_x,
            y: bar_y.saturating_sub(3),
            w: bar_w,
            h: 14,
            target: ClickTarget::ScrubBar(bar_x, bar_w),
        });

        // Transport buttons row
        let by = ctrl_y + 22;
        let bh = 24usize;
        let mut bx = stage_x + 12;
        let tw = font::text_width(&time_label);
        let right_time_reserve = tw + 20;
        let btn_limit = (stage_x + stage_w).saturating_sub(right_time_reserve.min(stage_w / 3));

        let mode_col = match self.playback_mode {
            PlaybackMode::Off => Color::rgb(46, 52, 68),
            PlaybackMode::RepeatAll => Color::rgb(34, 128, 224),
            PlaybackMode::RepeatOne => Color::rgb(28, 152, 112),
            PlaybackMode::Shuffle => Color::rgb(156, 78, 218),
        };
        let speed_col = if self.speed_q2 == 4 {
            Color::rgb(46, 52, 68)
        } else {
            Color::rgb(164, 96, 24)
        };
        let core_buttons: [(&str, Color, ClickTarget); 5] = [
            ("|<", Color::rgb(46, 52, 68), ClickTarget::PrevItem),
            (
                if self.playing { "||" } else { "|>" },
                accent,
                ClickTarget::TogglePlay,
            ),
            (">|", Color::rgb(46, 52, 68), ClickTarget::NextItem),
            (self.playback_mode.label(), mode_col, ClickTarget::CycleMode),
            (speed_label(self.speed_q2), speed_col, ClickTarget::CycleSpeed),
        ];

        for (lbl, col, act) in core_buttons {
            let bw = (font::text_width(lbl) + 12).max(28);
            if bx + bw > btn_limit {
                break;
            }
            fb.fill_rounded_rect_alpha(bx, by, bw, bh, 8, col, 224);
            fb.draw_rounded_rect_outline_alpha(bx, by, bw, bh, 8, color::WHITE, 34);
            fb.draw_str_centered(bx, by + 7, bw, lbl, color::WHITE, None);
            self.clicks.push(ClickRegion {
                x: bx,
                y: by,
                w: bw,
                h: bh,
                target: act,
            });
            bx += bw + 5;
        }

        if is_photo {
            let sl_lbl = if self.slideshow { "Slide*" } else { "Slide" };
            let sl_w = (font::text_width(sl_lbl) + 12).max(40);
            if bx + sl_w <= btn_limit {
                let sl_col = if self.slideshow {
                    Color::rgb(24, 152, 92)
                } else {
                    Color::rgb(46, 52, 68)
                };
                fb.fill_rounded_rect(bx, by, sl_w, bh, 6, sl_col);
                fb.draw_str_centered(bx, by + 7, sl_w, sl_lbl, color::WHITE, None);
                self.clicks.push(ClickRegion {
                    x: bx,
                    y: by,
                    w: sl_w,
                    h: bh,
                    target: ClickTarget::ToggleSlideshow,
                });
                bx += sl_w + 5;
            }
        } else {
            let (_, muted, _) = audio::mixer_state();
            let mute_lbl = if muted || self.volume_pct == 0 { "Mute" } else { "Vol" };
            let mute_w = (font::text_width(mute_lbl) + 10).max(32);
            if bx + mute_w <= btn_limit {
                let mute_col = if muted || self.volume_pct == 0 {
                    Color::rgb(148, 48, 64)
                } else {
                    Color::rgb(46, 52, 68)
                };
                fb.fill_rounded_rect(bx, by, mute_w, bh, 6, mute_col);
                fb.draw_str_centered(bx, by + 7, mute_w, mute_lbl, color::WHITE, None);
                self.clicks.push(ClickRegion {
                    x: bx,
                    y: by,
                    w: mute_w,
                    h: bh,
                    target: ClickTarget::ToggleMute,
                });
                bx += mute_w + 4;
            }
            if bx + 20 <= btn_limit {
                fb.fill_rounded_rect(bx, by, 20, bh, 5, Color::rgb(42, 48, 64));
                fb.draw_str_centered(bx, by + 7, 20, "-", color::WHITE, None);
                self.clicks.push(ClickRegion {
                    x: bx,
                    y: by,
                    w: 20,
                    h: bh,
                    target: ClickTarget::VolumeStep(-10),
                });
                bx += 23;
            }
            let vbar_w = 46usize;
            if bx + vbar_w + 23 <= btn_limit {
                let vbar_y = by + (bh.saturating_sub(6)) / 2;
                fb.fill_rounded_rect(bx, vbar_y, vbar_w, 6, 3, Color::rgb(44, 52, 70));
                let eff_vol = if muted { 0 } else { self.volume_pct as usize };
                let vfill_w = (vbar_w * eff_vol) / 100;
                if vfill_w > 0 {
                    fb.fill_rounded_rect(bx, vbar_y, vfill_w.max(4), 6, 3, Color::rgb(52, 186, 240));
                }
                self.clicks.push(ClickRegion {
                    x: bx,
                    y: by,
                    w: vbar_w,
                    h: bh,
                    target: ClickTarget::VolumeBar(bx, vbar_w),
                });
                bx += vbar_w + 3;
            }
            if bx + 20 <= btn_limit {
                fb.fill_rounded_rect(bx, by, 20, bh, 5, Color::rgb(42, 48, 64));
                fb.draw_str_centered(bx, by + 7, 20, "+", color::WHITE, None);
                self.clicks.push(ClickRegion {
                    x: bx,
                    y: by,
                    w: 20,
                    h: bh,
                    target: ClickTarget::VolumeStep(10),
                });
                bx += 24;
            }
            let pct_lbl = format!("{}%", self.volume_pct);
            let pct_w = font::text_width(&pct_lbl);
            if bx + pct_w <= btn_limit {
                let pct_col = if muted || self.volume_pct == 0 {
                    Color::rgb(176, 118, 128)
                } else {
                    Color::rgb(178, 198, 224)
                };
                fb.draw_str(bx, by + 7, &pct_lbl, pct_col, None);
                bx += pct_w + 6;
            }
        }

        // Right-aligned timecode & status
        let tx = (stage_x + stage_w).saturating_sub(tw + 12);
        if tx > bx + 6 {
            fb.draw_str(tx, by + 7, &time_label, Color::rgb(186, 198, 220), None);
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
