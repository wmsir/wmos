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
    ToggleLoop,
    ToggleSlideshow,
    RotatePhoto,
    SetWallpaper,
    ToggleMute,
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
    looping: bool,
    slideshow: bool,
    rotation_q: u8, // 0, 1 (90°), 2 (180°), 3 (270°)
    kbd_focused: bool,
    last_frame_tick: u64,
    status_msg: String,
    clicks: Vec<ClickRegion>,
}

impl MediaPlayerApp {
    pub fn new() -> Self {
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
            looping: true,
            slideshow: false,
            rotation_q: 0,
            kbd_focused: false,
            last_frame_tick: 0,
            status_msg: String::new(),
            clicks: Vec::new(),
        }
    }

    pub fn set_kbd_focused(&mut self, focused: bool) {
        self.kbd_focused = focused;
    }

    pub fn set_gallery_mode(&mut self, on: bool) {
        self.refresh_library();
        self.gallery_mode = on;
        if on {
            self.filter = LibraryFilter::Photo;
        }
        serial_println!("[wmos] player gallery open={}", self.gallery_mode);
    }

    pub fn wants_keyboard(&self) -> bool {
        self.kbd_focused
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
                    "[wmos] player open video path={} codec={} frames={}",
                    probe.path, probe.codec, frames.len()
                );
                msg
            }
            DecodedMedia::Photo { probe, .. } => {
                audio::stream_stop();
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
                let _ = media::start_audio_stream(aud, self.looping);
                self.playing = true;
                self.frame_idx = 0;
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
                        let delay_ms = frames
                            .get(self.frame_idx)
                            .map_or(83, |f| f.delay_ms)
                            .clamp(30, 1500);
                        let delay_ticks = ((delay_ms as u64 * pit::HZ) / 1000).max(3);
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
                            } else if self.looping {
                                if self.window_start_ms > 0 && codec::has_universal_video() {
                                    advance_req = Some((probe.path.clone(), 0, 0));
                                } else {
                                    self.frame_idx = 0;
                                }
                            } else {
                                self.playing = false;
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
                        if st.active {
                            if st.finished && !self.looping {
                                self.step_audio_playlist(1);
                                true
                            } else if now_ticks.wrapping_sub(self.last_frame_tick) >= 10 {
                                self.last_frame_tick = now_ticks;
                                let dur = st.duration_ms.max(1) as usize;
                                self.frame_idx = ((st.pos_ms as usize * 48) / dur).min(47);
                                true
                            } else {
                                false
                            }
                        } else if now_ticks.wrapping_sub(self.last_frame_tick) >= 12 {
                            self.last_frame_tick = now_ticks;
                            self.frame_idx = (self.frame_idx + 1) % 48;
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
                if self.looping {
                    self.frame_idx = 0;
                } else {
                    self.playing = false;
                }
            }
            return true;
        }
        repainted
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
        if aud_idxs.len() <= 1 {
            self.playing = false;
            return;
        }
        let cur = aud_idxs
            .iter()
            .position(|&i| self.library[i].path == self.selected_path)
            .unwrap_or(0);
        let next = if delta >= 0 {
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
        let next_pos = if delta >= 0 {
            (cur_pos + delta as usize) % idxs.len()
        } else {
            (cur_pos + idxs.len() - (delta.unsigned_abs() % idxs.len())) % idxs.len()
        };
        let target = self.library[idxs[next_pos]].path.clone();
        if let Err(e) = self.open_path(&target) {
            self.status_msg = e;
        }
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
                if let Some(DecodedMedia::Video { frames, .. }) = &self.active {
                    if !self.playing && !frames.is_empty() {
                        self.frame_idx = if self.frame_idx == 0 {
                            frames.len() - 1
                        } else {
                            self.frame_idx - 1
                        };
                        return (true, PlayerAction::None);
                    }
                }
                self.step_library(-1);
                (true, PlayerAction::None)
            }
            KeyEvent::Right => {
                if let Some(DecodedMedia::Video { frames, .. }) = &self.active {
                    if !self.playing && !frames.is_empty() {
                        self.frame_idx = (self.frame_idx + 1) % frames.len();
                        return (true, PlayerAction::None);
                    }
                }
                self.step_library(1);
                (true, PlayerAction::None)
            }
            KeyEvent::Char(b'l') | KeyEvent::Char(b'L') => {
                self.looping = !self.looping;
                audio::stream_set_loop(self.looping);
                (true, PlayerAction::None)
            }
            KeyEvent::Char(b'r') | KeyEvent::Char(b'R') => {
                self.rotation_q = (self.rotation_q + 1) % 4;
                (true, PlayerAction::None)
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
            ClickTarget::ToggleLoop => {
                self.looping = !self.looping;
                audio::stream_set_loop(self.looping);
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
            ClickTarget::ReplayAudio => {
                let played = match &self.active {
                    Some(DecodedMedia::Audio { audio: a, .. }) => media::start_audio_stream(a, self.looping).is_ok(),
                    Some(DecodedMedia::Video { audio: Some(a), .. }) => media::play_audio_track(a).is_ok(),
                    _ => audio::play_pcm(523, true).is_ok(),
                };
                if played {
                    self.playing = true;
                    self.frame_idx = 0;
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
            ClickTarget::ScrubBar(bx, bw) => {
                if bw > 0 {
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
                                self.frame_idx = ((local_ms as usize * frames.len()) / win_span as usize)
                                    .min(frames.len() - 1);
                                self.last_frame_tick = pit::ticks();
                                return (true, PlayerAction::None);
                            }
                        }
                    } else if let Some(DecodedMedia::Audio { probe, .. }) = &self.active {
                        let target_ms = ((rel as u64 * probe.duration_ms as u64) / bw as u64) as u32;
                        let st = audio::stream_seek_ms(target_ms, pit::ticks());
                        let dur = st.duration_ms.max(1) as usize;
                        self.frame_idx = ((st.pos_ms as usize * 48) / dur).min(47);
                        return (true, PlayerAction::None);
                    }
                    if let Some((path, target_ms)) = seek_req {
                        let _ = self.load_video_window(&path, target_ms, self.stream_chunk.saturating_add(1));
                        return (true, PlayerAction::None);
                    }
                }
                (false, PlayerAction::None)
            }
        }
    }

    pub fn render(&mut self, fb: &mut Framebuffer, win: &Window, pal: ThemePalette) {
        self.clicks.clear();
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
                fb.fill_rounded_rect(ox + 10, ry + 6, 38, 16, 4, badge_col);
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
        let mut right_edge = stage_x + stage_w - 8;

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
                Some(DecodedMedia::Video { width, height, frames, .. }) => {
                    if let Some(frame) = frames.get(self.frame_idx.min(frames.len().saturating_sub(1))) {
                        draw_scaled_canvas(fb, vp_x, vp_y, vp_w, vp_h, &frame.pixels, *width, *height, 0);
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
                    let card_h = vp_h.min(232);
                    let card_w = vp_w.saturating_sub(24);
                    let card_x = vp_x + 12;
                    let card_y = vp_y + (vp_h.saturating_sub(card_h)) / 2;
                    fb.fill_rounded_rect(card_x, card_y, card_w, card_h, 12, Color::rgb(20, 26, 38));
                    fb.draw_rounded_rect_outline(card_x, card_y, card_w, card_h, 12, Color::rgb(54, 72, 102));

                    // Left 120x120 Album Cover Art (decoded from MP3 ID3 APIC) or Vinyl Disc Visualizer
                    let art_sz = card_h.saturating_sub(36).clamp(84, 124);
                    let art_x = card_x + 16;
                    let art_y = card_y + (card_h.saturating_sub(art_sz)) / 2;
                    if !aud.meta.cover_pixels.is_empty() && aud.meta.cover_w > 0 && aud.meta.cover_h > 0 {
                        fb.fill_rounded_rect(art_x.saturating_sub(2), art_y.saturating_sub(2), art_sz + 4, art_sz + 4, 8, Color::rgb(64, 82, 118));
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

                    // Right Track ID3 Metadata + Live 48-bar EQ Spectrum
                    let info_x = art_x + art_sz + 16;
                    let info_w = (card_x + card_w).saturating_sub(info_x + 16);
                    let disp_title = if !aud.meta.title.is_empty() {
                        aud.meta.title.as_str()
                    } else {
                        probe.path.rsplit('/').next().unwrap_or("Audio")
                    };
                    let shown_title = fit_label_ellipsis(disp_title, info_w);
                    fb.draw_str_clipped(info_x, card_y + 18, info_w, &shown_title, color::WHITE, None);

                    let sub_line = if !aud.meta.artist.is_empty() && !aud.meta.album.is_empty() {
                        format!("{} - {}", aud.meta.artist, aud.meta.album)
                    } else if !aud.meta.artist.is_empty() {
                        aud.meta.artist.clone()
                    } else {
                        String::from(probe.path.rsplit('/').next().unwrap_or("WMOS Audio"))
                    };
                    let shown_sub = fit_label_ellipsis(&sub_line, info_w);
                    fb.draw_str_clipped(info_x, card_y + 38, info_w, &shown_sub, Color::rgb(186, 200, 224), None);

                    let kb_str = if aud.meta.bitrate_kbps > 0 {
                        format!("{} {}k | ", probe.codec, aud.meta.bitrate_kbps)
                    } else {
                        format!("{} | ", probe.codec)
                    };
                    let meta_line = format!(
                        "{}{} Hz {}ch | HDA Stream",
                        kb_str, probe.sample_rate, probe.channels
                    );
                    let shown_meta = fit_label_ellipsis(&meta_line, info_w);
                    fb.draw_str_clipped(info_x, card_y + 56, info_w, &shown_meta, Color::rgb(96, 214, 248), None);

                    // Live 48-bar Waveform / Real-Time EQ Spectrum Visualizer
                    let wf_x = info_x;
                    let wf_w = info_w;
                    let wf_y = card_y + 78;
                    let wf_h = card_h.saturating_sub(96).max(32);
                    let mut live_bars = [0u8; 48];
                    let use_live = self.playing && audio::stream_live_bars(&mut live_bars);
                    let bars: &[u8] = if use_live { &live_bars } else { &aud.waveform };
                    let nbars = bars.len().max(1);
                    let slot_w = (wf_w / nbars).max(3);
                    let bar_w = slot_w.saturating_sub(2).max(2);
                    for (i, &pct) in bars.iter().enumerate() {
                        let bx = wf_x + i * slot_w;
                        if bx + bar_w > wf_x + wf_w {
                            break;
                        }
                        let bh = ((wf_h * (pct as usize)) / 100).max(4);
                        let by = wf_y + (wf_h.saturating_sub(bh)) / 2;
                        let col = if i <= self.frame_idx {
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
                let win_span = self.window_end_ms.saturating_sub(self.window_start_ms).max(1) as usize;
                let total_dur = (probe.duration_ms as usize).max(win_span);
                let cur_ms = (self.window_start_ms as usize
                    + (win_span * (self.frame_idx + 1)) / total)
                    .min(total_dur);
                let pct = (cur_ms * 100) / total_dur;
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

        let buttons: [(&str, Color, ClickTarget); 5] = [
            ("|<", Color::rgb(46, 52, 68), ClickTarget::PrevItem),
            (
                if self.playing { "||" } else { "|>" },
                accent,
                ClickTarget::TogglePlay,
            ),
            (">|", Color::rgb(46, 52, 68), ClickTarget::NextItem),
            (
                if self.looping { "Loop" } else { "Once" },
                if self.looping { Color::rgb(34, 128, 224) } else { Color::rgb(46, 52, 68) },
                ClickTarget::ToggleLoop,
            ),
            (
                if is_photo {
                    if self.slideshow { "Slide*" } else { "Slide" }
                } else {
                    let (vol, muted, _) = audio::mixer_state();
                    if muted { "Mute" } else if vol > 0 { "Aud" } else { "Vol0" }
                },
                if is_photo && self.slideshow {
                    Color::rgb(24, 152, 92)
                } else {
                    Color::rgb(46, 52, 68)
                },
                if is_photo {
                    ClickTarget::ToggleSlideshow
                } else if matches!(self.active, Some(DecodedMedia::Audio { .. })) {
                    ClickTarget::ReplayAudio
                } else {
                    ClickTarget::ToggleMute
                },
            ),
        ];

        for (lbl, col, act) in buttons {
            let bw = (font::text_width(lbl) + 14).max(32);
            if bx + bw + 90 > stage_x + stage_w {
                break;
            }
            fb.fill_rounded_rect(bx, by, bw, bh, 6, col);
            fb.draw_str_centered(bx, by + 7, bw, lbl, color::WHITE, None);
            self.clicks.push(ClickRegion {
                x: bx,
                y: by,
                w: bw,
                h: bh,
                target: act,
            });
            bx += bw + 6;
        }

        // Right-aligned timecode & status
        let tw = font::text_width(&time_label);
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
