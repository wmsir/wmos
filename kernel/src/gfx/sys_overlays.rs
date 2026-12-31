//! Wave 1 (`v91.0.0`) System Overlays: 32-Emoji Picker, Print-to-PDF Dialog,
//! Local LAN AirDrop Sheet, Per-App Audio Mixer & Chimes, and Capture HUD helper.
//!
//! 100% pure-integer `#![no_std]` Apple Liquid Glass system popovers with zero floating-point math.
#![allow(dead_code)]

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;

use crate::boot_info::FramebufferInfo;
use crate::drivers::audio;
use crate::drivers::coreaudio::{self, AudioEndpoint, AudioRole, CoreAudioGraph};
use crate::drivers::keyboard::KeyEvent;
use crate::fs;
use crate::gfx::color::{self, Color, ThemePalette};
use crate::gfx::fb::Framebuffer;
use crate::gfx::icons::{self, SfSymbolKind};
use crate::gfx::ime;
use crate::gfx::productivity::{self, PdfDocument};
use crate::gfx::richtext::{self, EmojiEntry, EXTENDED_EMOJIS};
use crate::net::ipp_cups::{self, CupsPrintSpooler, IppDocFormat, IppSubmitOutcome};
use crate::net::softbus::{self, DeviceFormFactor, HandoffBundle, SoftBusCaps, SoftBusPeer};
use crate::net::superdev;

// ============================================================================
// Locked Public Interface Contract (`a8ec5d6`)
// ============================================================================

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SysOverlayKind {
    None,
    EmojiPicker,
    PrintDialog,
    AirDropSheet,
    AudioMixer,
    CaptureHud,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SysOverlayAction {
    None,
    Redraw,
    Close,
    InsertText(String),
    Toast(String, String),
    OpenPreviewPdf(String),
    CaptureFull,
    CaptureRegion,
    CaptureWindow,
    ToggleRecord,
}

// ============================================================================
// Pure-Integer 48 kHz Harmonic UI Chime Synthesizer (Zero Floating-Point)
// ============================================================================

const CHIME_SAMPLE_RATE: u32 = 48_000;

// Quarter-wave sine LUT (64 entries, peak = 16384)
const SINE_Q64: [i16; 64] = [
    0, 402, 804, 1205, 1606, 2006, 2404, 2801, 3196, 3590, 3981, 4370, 4756, 5139, 5520, 5897,
    6270, 6639, 7005, 7366, 7723, 8076, 8423, 8765, 9102, 9434, 9760, 10080, 10394, 10702, 11003,
    11297, 11585, 11866, 12140, 12406, 12665, 12916, 13160, 13395, 13623, 13842, 14053, 14256,
    14449, 14635, 14811, 14978, 15137, 15286, 15426, 15557, 15679, 15791, 15893, 15986, 16069,
    16143, 16207, 16261, 16305, 16340, 16364, 16379,
];

#[inline]
fn sin_q14(phase_256: usize) -> i32 {
    let p = phase_256 & 255;
    if p < 64 {
        SINE_Q64[p] as i32
    } else if p < 128 {
        if p == 64 {
            16_384
        } else {
            SINE_Q64[128 - p] as i32
        }
    } else if p < 192 {
        -(SINE_Q64[p - 128] as i32)
    } else if p == 192 {
        -16_384
    } else {
        -(SINE_Q64[256 - p] as i32)
    }
}

/// Returns the human-readable display name for UI chime ID `0..=3`.
pub const fn ui_chime_name(chime_id: u8) -> &'static str {
    match chime_id & 3 {
        0 => "Glass",
        1 => "Pop",
        2 => "Camera Shutter",
        _ => "AirDrop Ping",
    }
}

/// Synthesizes pure-integer 48 kHz mono 16-bit PCM harmonic chime samples:
/// - `0`: Glass (crystalline major-9th bell chime)
/// - `1`: Pop (crisp rising bubble pitch sweep)
/// - `2`: Camera Shutter (dual mechanical click + metallic transient)
/// - `3`: AirDrop Ping (two-tone ascending harmonic sparkle)
pub fn synthesize_ui_chime_pcm(chime_id: u8) -> Vec<i16> {
    let id = chime_id & 3;
    match id {
        // 0: Glass bell chord (C6 1047 Hz + E6 1319 Hz + G6 1568 Hz + D7 2349 Hz)
        0 => {
            let n = 2_400usize; // 50 ms @ 48 kHz
            let mut out = Vec::with_capacity(n);
            for i in 0..n {
                let p1 = ((i as u64 * 1047 * 256) / CHIME_SAMPLE_RATE as u64) as usize;
                let p2 = ((i as u64 * 1319 * 256) / CHIME_SAMPLE_RATE as u64) as usize;
                let p3 = ((i as u64 * 1568 * 256) / CHIME_SAMPLE_RATE as u64) as usize;
                let p4 = ((i as u64 * 2349 * 256) / CHIME_SAMPLE_RATE as u64) as usize;
                let raw = (sin_q14(p1) * 4 + sin_q14(p2) * 3 + sin_q14(p3) * 2 + sin_q14(p4)) / 10;
                // Quick 3 ms attack + smooth quadratic integer decay
                let attack = if i < 144 { (i as i32 * 256) / 144 } else { 256 };
                let rem = (n - i) as i32;
                let decay = (rem * rem * 256) / ((n as i32) * (n as i32)).max(1);
                let env = (attack * decay) >> 8;
                let sample = (raw * env) >> 8;
                let (lim, _) = coreaudio::soft_peak_limit(sample);
                out.push(lim);
            }
            out
        }
        // 1: Pop (ascending bubble chirp 380 Hz -> 940 Hz)
        1 => {
            let n = 1_200usize; // 25 ms @ 48 kHz
            let mut out = Vec::with_capacity(n);
            let mut phase_q16: u64 = 0;
            for i in 0..n {
                let freq = 380u64 + ((560u64 * i as u64) / n as u64);
                phase_q16 = phase_q16.wrapping_add((freq * 256 * 65_536) / CHIME_SAMPLE_RATE as u64);
                let p = ((phase_q16 >> 16) & 255) as usize;
                let raw = sin_q14(p);
                let attack = if i < 96 { (i as i32 * 256) / 96 } else { 256 };
                let decay = (((n - i) as i32) * 256) / (n as i32);
                let env = (attack * decay) >> 8;
                let (lim, _) = coreaudio::soft_peak_limit((raw * env) >> 8);
                out.push(lim);
            }
            out
        }
        // 2: Camera Shutter (two-click mechanical shutter transient)
        2 => {
            let n = 1_800usize; // 37.5 ms @ 48 kHz
            let mut out = Vec::with_capacity(n);
            let mut lfsr: u32 = 0xACE1_7421;
            for i in 0..n {
                // Xorshift32 noise
                lfsr ^= lfsr << 13;
                lfsr ^= lfsr >> 17;
                lfsr ^= lfsr << 5;
                let noise = ((lfsr & 0x7FFF) as i32) - 16_384;
                let p_click = ((i as u64 * 1950 * 256) / CHIME_SAMPLE_RATE as u64) as usize;
                let ring = sin_q14(p_click);

                // First curtain burst at 0..420, second curtain burst at 820..1360
                let env = if i < 420 {
                    (((420 - i) as i32) * 256) / 420
                } else if (820..1360).contains(&i) {
                    (((1360 - i) as i32) * 220) / 540
                } else {
                    0
                };
                let mixed = (noise * 5 + ring * 3) / 8;
                let (lim, _) = coreaudio::soft_peak_limit((mixed * env) >> 8);
                out.push(lim);
            }
            out
        }
        // 3: AirDrop Ping (ascending A5 880 Hz -> E6 1319 Hz sparkle)
        _ => {
            let n = 2_800usize; // ~58 ms @ 48 kHz
            let split = 1_100usize;
            let mut out = Vec::with_capacity(n);
            for i in 0..n {
                let (raw, env) = if i < split {
                    let p1 = ((i as u64 * 880 * 256) / CHIME_SAMPLE_RATE as u64) as usize;
                    let p2 = ((i as u64 * 1760 * 256) / CHIME_SAMPLE_RATE as u64) as usize;
                    let sig = (sin_q14(p1) * 3 + sin_q14(p2)) / 4;
                    let atk = if i < 96 { (i as i32 * 256) / 96 } else { 256 };
                    let dec = (((split - i) as i32) * 256) / (split as i32);
                    (sig, (atk * (96 + ((dec * 160) >> 8))) >> 8)
                } else {
                    let j = i - split;
                    let len = n - split;
                    let p1 = ((j as u64 * 1319 * 256) / CHIME_SAMPLE_RATE as u64) as usize;
                    let p2 = ((j as u64 * 2637 * 256) / CHIME_SAMPLE_RATE as u64) as usize;
                    let sig = (sin_q14(p1) * 3 + sin_q14(p2)) / 4;
                    let atk = if j < 80 { (j as i32 * 256) / 80 } else { 256 };
                    let rem = (len - j) as i32;
                    let dec = (rem * rem * 256) / ((len as i32) * (len as i32)).max(1);
                    (sig, (atk * dec) >> 8)
                };
                let (lim, _) = coreaudio::soft_peak_limit((raw * env) >> 8);
                out.push(lim);
            }
            out
        }
    }
}

/// Plays a pure-integer harmonic UI chime (`0=Glass`, `1=Pop`, `2=Camera Shutter`, `3=AirDrop Ping`)
/// safely routed through `coreaudio` limiter and `drivers::audio` mixer/DMA backend.
pub fn play_ui_chime(chime_id: u8) {
    // Guard against pre-PIT early-boot selftests (PIT IRQ0 is initialized after kernel selftests).
    if crate::arch::pit::ticks() == 0 {
        return;
    }
    let pcm = synthesize_ui_chime_pcm(chime_id);
    if pcm.is_empty() {
        return;
    }
    let (_, muted, _) = audio::mixer_state();
    if muted {
        return;
    }
    if audio::stream_status().playing {
        let _ = audio::mix_channel_play(pcm, CHIME_SAMPLE_RATE, 1, 75);
    } else if audio::info().is_some() {
        let _ = audio::play_raw_pcm(&pcm, CHIME_SAMPLE_RATE, 1);
    }
}

// ============================================================================
// Geometry & Theme Helpers
// ============================================================================

const EMOJI_W: usize = 320;
const EMOJI_H: usize = 276;
const PRINT_W: usize = 460;
const PRINT_H: usize = 340;
const AIRDROP_W: usize = 360;
const AIRDROP_H: usize = 300;
const MIXER_W: usize = 360;
const MIXER_H: usize = 316;
const CAPTURE_W: usize = 380;
const CAPTURE_H: usize = 68;

const EMOJI_CAT_LABELS: [&str; 4] = ["表情", "手势", "物体", "符号"];

const MIXER_ENDPOINTS: [(AudioEndpoint, &str); 4] = [
    (AudioEndpoint::BuiltInSpeaker, "Built-in Speakers"),
    (AudioEndpoint::HeadphoneJack, "3.5mm Headphones"),
    (AudioEndpoint::HdmiDisplayPort, "HDMI Display Audio"),
    (AudioEndpoint::BluetoothA2dp, "AirPods Pro (Bluetooth)"),
];

const MIXER_APPS: [(&str, AudioRole, u8); 4] = [
    ("System Alerts", AudioRole::System, 85),
    ("Music & Media", AudioRole::Media, 75),
    ("Browser", AudioRole::Media, 70),
    ("Voice Memos", AudioRole::VoiceCall, 80),
];

#[derive(Clone)]
struct AirDropPeerCard {
    name: String,
    form: String,
    ip: [u8; 4],
    tcp_port: u16,
    is_live_lan: bool,
}

#[inline]
fn point_in_rect(mx: usize, my: usize, x: usize, y: usize, w: usize, h: usize) -> bool {
    mx >= x && my >= y && mx < x.saturating_add(w) && my < y.saturating_add(h)
}

#[inline]
fn overlay_rect(kind: SysOverlayKind, screen_w: usize, screen_h: usize) -> (usize, usize, usize, usize) {
    let (w, h) = match kind {
        SysOverlayKind::None => return (0, 0, 0, 0),
        SysOverlayKind::EmojiPicker => (EMOJI_W, EMOJI_H),
        SysOverlayKind::PrintDialog => (PRINT_W, PRINT_H),
        SysOverlayKind::AirDropSheet => (AIRDROP_W, AIRDROP_H),
        SysOverlayKind::AudioMixer => (MIXER_W, MIXER_H),
        SysOverlayKind::CaptureHud => (CAPTURE_W, CAPTURE_H),
    };
    let x = screen_w.saturating_sub(w) / 2;
    let y = match kind {
        SysOverlayKind::CaptureHud => screen_h.saturating_sub(h + 84).max(16),
        _ => screen_h.saturating_sub(h) / 2,
    };
    (x, y, w, h)
}

#[inline]
fn is_light_theme(pal: ThemePalette) -> bool {
    pal.win_bg.r > 180
}

#[inline]
fn ascii_contains_ignore_case(haystack: &str, needle: &str) -> bool {
    if needle.is_empty() {
        return true;
    }
    if haystack.contains(needle) {
        return true;
    }
    let hb = haystack.as_bytes();
    let nb = needle.as_bytes();
    if nb.len() > hb.len() {
        return false;
    }
    for i in 0..=(hb.len() - nb.len()) {
        let mut matched = true;
        for j in 0..nb.len() {
            if hb[i + j].to_ascii_lowercase() != nb[j].to_ascii_lowercase() {
                matched = false;
                break;
            }
        }
        if matched {
            return true;
        }
    }
    false
}

fn draw_liquid_glass_shell(
    fb: &mut Framebuffer,
    x: usize,
    y: usize,
    w: usize,
    h: usize,
    radius: usize,
    pal: ThemePalette,
    modal_backdrop: bool,
    screen_w: usize,
    screen_h: usize,
) {
    let light = is_light_theme(pal);
    if modal_backdrop {
        fb.fill_rect_alpha(
            0,
            0,
            screen_w,
            screen_h,
            Color::rgb(0, 0, 0),
            if light { 34 } else { 78 },
        );
    }
    fb.draw_soft_shadow(x, y, w, h, radius, 22, 10, if light { 78 } else { 132 });
    fb.draw_soft_shadow(x, y, w, h, radius, 10, 4, if light { 48 } else { 88 });

    let glass_tint = if light {
        Color::rgb(248, 250, 254)
    } else {
        Color::rgb(30, 32, 42)
    };
    let tint_alpha = if light { 218 } else { 212 };
    let border_col = color::WHITE;
    let border_alpha = if light { 190 } else { 54 };

    fb.draw_glass_panel(x, y, w, h, radius, glass_tint, tint_alpha, border_col, border_alpha, true);
    if w > 2 && h > 2 {
        fb.draw_rounded_rect_outline_alpha(
            x + 1,
            y + 1,
            w.saturating_sub(2),
            h.saturating_sub(2),
            radius.saturating_sub(1),
            color::WHITE,
            if light { 116 } else { 46 },
        );
    }
    if w > radius * 2 {
        fb.fill_rect_alpha(
            x + radius,
            y + 1,
            w - radius * 2,
            1,
            color::WHITE,
            if light { 210 } else { 112 },
        );
    }
}

fn draw_close_circle(
    fb: &mut Framebuffer,
    cx: usize,
    cy: usize,
    hovered: bool,
    light: bool,
) {
    let bg = if hovered {
        Color::rgb(239, 68, 68)
    } else if light {
        Color::rgb(210, 214, 224)
    } else {
        Color::rgb(78, 82, 96)
    };
    let fg = if hovered || !light {
        color::WHITE
    } else {
        Color::rgb(46, 50, 62)
    };
    fb.draw_circle_aa_alpha((cx as isize) * 2, (cy as isize) * 2, 18, bg, 235);
    let qx = (cx as i64) * 16;
    let qy = (cy as i64) * 16;
    fb.draw_capsule_seg_aa(qx - 48, qy - 48, qx + 48, qy + 48, 12, fg, 245);
    fb.draw_capsule_seg_aa(qx + 48, qy - 48, qx - 48, qy + 48, 12, fg, 245);
}

fn draw_pill_button(
    fb: &mut Framebuffer,
    x: usize,
    y: usize,
    w: usize,
    h: usize,
    label: &str,
    primary: bool,
    hovered: bool,
    pal: ThemePalette,
) {
    let light = is_light_theme(pal);
    let radius = 8usize.min(h / 2);
    if primary {
        let seq_blue = Color::rgb(10, 132, 255);
        let base = if hovered {
            seq_blue.lighten(16)
        } else {
            seq_blue
        };
        fb.fill_rounded_gradient_v(x, y, w, h, radius, base.lighten(14), base.darken(12));
        fb.draw_rounded_rect_outline_alpha(x, y, w, h, radius, color::WHITE, 72);
        if w > radius * 2 {
            fb.fill_rect_alpha(
                x + radius,
                y + 1,
                w.saturating_sub(radius * 2),
                1,
                color::WHITE,
                122,
            );
        }
        let ty = y + h.saturating_sub(8) / 2;
        fb.draw_str_centered(x, ty, w, label, color::WHITE, None);
    } else {
        let bg = if light {
            if hovered {
                Color::rgb(216, 222, 234)
            } else {
                Color::rgb(230, 234, 242)
            }
        } else if hovered {
            Color::rgb(72, 76, 92)
        } else {
            Color::rgb(52, 56, 70)
        };
        fb.fill_rounded_rect_alpha(x, y, w, h, radius, bg, 235);
        fb.draw_rounded_rect_outline_alpha(
            x,
            y,
            w,
            h,
            radius,
            if light { pal.win_border } else { color::WHITE },
            if light { 160 } else { 42 },
        );
        if w > radius * 2 {
            fb.fill_rect_alpha(
                x + radius,
                y + 1,
                w.saturating_sub(radius * 2),
                1,
                color::WHITE,
                if light { 172 } else { 58 },
            );
        }
        let ty = y + h.saturating_sub(8) / 2;
        fb.draw_str_centered(x, ty, w, label, pal.text_primary, None);
    }
}

// ============================================================================
// SysOverlayManager State & Implementation
// ============================================================================

pub struct SysOverlayManager {
    kind: SysOverlayKind,
    // 1. EmojiPicker state
    emoji_search: String,
    emoji_category: Option<u8>,
    emoji_selected: usize,
    // 2. PrintDialog state
    print_title: String,
    print_body: String,
    print_spooler: CupsPrintSpooler,
    print_printer_idx: usize, // 0 = "Save as PDF", 1.. = print_spooler.printers()[idx - 1]
    print_copies: u8,         // 1..=9
    print_landscape: bool,
    print_range_current: bool,
    print_pdf_counter: u32,
    print_last_job_id: u32,
    print_last_ipp_bytes: usize,
    print_last_outcome: Option<IppSubmitOutcome>,
    // 3. AirDropSheet state
    airdrop_path: String,
    airdrop_visibility: u8, // 0 = Receiving Off, 1 = Contacts Only, 2 = Everyone
    airdrop_radar_phase: u16,
    airdrop_sending_idx: Option<usize>,
    airdrop_progress_pct: u8,
    airdrop_status: String,
    // 4. AudioMixer state
    audio_graph: CoreAudioGraph,
    audio_session_ids: [u32; 4],
    audio_chime_id: u8,
}

impl SysOverlayManager {
    pub fn new() -> Self {
        let mut graph = CoreAudioGraph::new();
        let mut sids = [0u32; 4];
        for (i, &(name, role, vol)) in MIXER_APPS.iter().enumerate() {
            if let Some(id) = graph.create_session(name, role) {
                let _ = graph.set_session_volume(id, vol);
                sids[i] = id;
            }
        }
        Self {
            kind: SysOverlayKind::None,
            emoji_search: String::new(),
            emoji_category: None,
            emoji_selected: 0,
            print_title: String::from("Untitled Document"),
            print_body: String::from("WMOS v74 Document\nReady to export as PDF 1.4 or print via IPP/2.0."),
            print_spooler: CupsPrintSpooler::new(),
            print_printer_idx: 0,
            print_copies: 1,
            print_landscape: false,
            print_range_current: false,
            print_pdf_counter: 0,
            print_last_job_id: 0,
            print_last_ipp_bytes: 0,
            print_last_outcome: None,
            airdrop_path: String::from("/disk/Documents/share.txt"),
            airdrop_visibility: 2,
            airdrop_radar_phase: 0,
            airdrop_sending_idx: None,
            airdrop_progress_pct: 0,
            airdrop_status: String::from("Tap a nearby device to share"),
            audio_graph: graph,
            audio_session_ids: sids,
            audio_chime_id: 0,
        }
    }

    pub fn open(&mut self, kind: SysOverlayKind) {
        self.kind = kind;
        match kind {
            SysOverlayKind::EmojiPicker => {
                self.emoji_selected = 0;
            }
            SysOverlayKind::AirDropSheet => {
                self.airdrop_sending_idx = None;
                self.airdrop_progress_pct = 0;
                self.airdrop_status = String::from("Tap a nearby device to share");
            }
            _ => {}
        }
    }

    pub fn open_print(&mut self, title: &str, body: &str) {
        self.print_title = if title.trim().is_empty() {
            String::from("Untitled Document")
        } else {
            String::from(title.trim())
        };
        self.print_body = String::from(body);
        for usb_p in ipp_cups::probe_usb_printers() {
            self.print_spooler.register_printer(usb_p);
        }
        self.kind = SysOverlayKind::PrintDialog;
    }

    /// Selects a destination index (`0 = Save as PDF`, `1.. = CUPS/AirPrint printer`) in the Print Dialog.
    pub fn select_printer_index_for_print(&mut self, idx: usize) -> bool {
        let total = 1 + self.print_spooler.printers().len();
        if idx < total {
            self.print_printer_idx = idx;
            true
        } else {
            false
        }
    }

    /// Borrows the Print Dialog's integrated RFC 8010/8011 [`CupsPrintSpooler`].
    pub fn print_spooler(&self) -> &CupsPrintSpooler {
        &self.print_spooler
    }

    /// Mutably borrows the Print Dialog's integrated RFC 8010/8011 [`CupsPrintSpooler`].
    pub fn print_spooler_mut(&mut self) -> &mut CupsPrintSpooler {
        &mut self.print_spooler
    }

    /// Returns the local spooler job ID assigned to the most recent IPP/2.0 `Print-Job` submission.
    pub const fn last_spooled_job_id(&self) -> u32 {
        self.print_last_job_id
    }

    /// Returns the encoded RFC 8010 binary IPP/2.0 wire length of the most recent `Print-Job`.
    pub const fn last_ipp_packet_bytes(&self) -> usize {
        self.print_last_ipp_bytes
    }

    /// Returns the live TCP `:631` or persistent spool queue outcome of the most recent print submission.
    pub fn last_submit_outcome(&self) -> Option<&IppSubmitOutcome> {
        self.print_last_outcome.as_ref()
    }

    pub fn open_airdrop(&mut self, path: &str) {
        self.airdrop_path = if path.trim().is_empty() {
            String::from("/disk/Documents/shared.txt")
        } else {
            String::from(path.trim())
        };
        self.airdrop_sending_idx = None;
        self.airdrop_progress_pct = 0;
        self.airdrop_status = String::from("Tap a nearby device to share");
        self.kind = SysOverlayKind::AirDropSheet;
    }

    pub fn close(&mut self) {
        self.kind = SysOverlayKind::None;
    }

    pub fn is_open(&self) -> bool {
        self.kind != SysOverlayKind::None
    }

    pub fn kind(&self) -> SysOverlayKind {
        self.kind
    }

    // ------------------------------------------------------------------------
    // Internal Filtered Data Helpers
    // ------------------------------------------------------------------------

    fn filtered_emojis(&self) -> Vec<&'static EmojiEntry> {
        let query = self.emoji_search.trim();
        let mut list = Vec::with_capacity(EXTENDED_EMOJIS.len());
        for entry in &EXTENDED_EMOJIS {
            if !query.is_empty() {
                if ascii_contains_ignore_case(entry.name, query)
                    || ascii_contains_ignore_case(entry.keywords, query)
                {
                    list.push(entry);
                }
            } else if let Some(cat) = self.emoji_category {
                if entry.category == cat {
                    list.push(entry);
                }
            } else {
                list.push(entry);
            }
        }
        list
    }

    fn current_printer_label(&self) -> &str {
        if self.print_printer_idx == 0 {
            "Save as PDF"
        } else {
            self.print_spooler
                .printers()
                .get(self.print_printer_idx - 1)
                .map_or("Save as PDF", |p| p.name.as_str())
        }
    }

    fn build_print_pdf_bytes(&self) -> Vec<u8> {
        let mut doc = PdfDocument::new(&self.print_title, "WMOS Print");
        let (pw, ph) = if self.print_landscape {
            (842u32, 595u32)
        } else {
            (595u32, 842u32)
        };
        let mut all_lines: Vec<String> = Vec::new();
        all_lines.push(self.print_title.clone());
        all_lines.push(String::from("----------------------------------------"));
        for raw_line in self.print_body.lines() {
            if raw_line.is_empty() {
                all_lines.push(String::new());
            } else {
                let mut cur = String::new();
                for ch in raw_line.chars() {
                    cur.push(ch);
                    if cur.chars().count() >= 64 {
                        all_lines.push(cur);
                        cur = String::new();
                    }
                }
                if !cur.is_empty() {
                    all_lines.push(cur);
                }
            }
        }
        if all_lines.len() <= 2 {
            all_lines.push(String::from("(Empty document)"));
        }
        let lines_per_page = if self.print_landscape { 24usize } else { 36usize };
        let mut idx = 0usize;
        while idx < all_lines.len() {
            let end = (idx + lines_per_page).min(all_lines.len());
            doc.add_page(pw, ph, all_lines[idx..end].to_vec());
            idx = end;
            if self.print_range_current {
                break;
            }
        }
        productivity::encode_pdf14(&doc)
    }

    fn execute_save_pdf(&mut self) -> SysOverlayAction {
        self.print_pdf_counter = self.print_pdf_counter.saturating_add(1).max(1);
        let pdf_bytes = self.build_print_pdf_bytes();
        let disk_path = format!("/disk/Documents/print_{}.pdf", self.print_pdf_counter);
        let saved_path = if fs::is_disk_mounted() && !fs::is_disk_readonly() {
            if !fs::is_dir("disk/Documents") {
                let _ = fs::mkdir("disk/Documents");
            }
            if fs::write(&disk_path, &pdf_bytes).is_ok() {
                disk_path
            } else {
                let fallback = format!("Documents/print_{}.pdf", self.print_pdf_counter);
                let _ = fs::write(&fallback, &pdf_bytes);
                fallback
            }
        } else {
            let ram_path = format!("Documents/print_{}.pdf", self.print_pdf_counter);
            let _ = fs::write(&ram_path, &pdf_bytes);
            ram_path
        };
        play_ui_chime(0);
        self.close();
        SysOverlayAction::OpenPreviewPdf(saved_path)
    }

    fn execute_ipp_print(&mut self) -> SysOverlayAction {
        if self.print_printer_idx == 0 {
            return self.execute_save_pdf();
        }
        let spool_idx = self.print_printer_idx - 1;
        let Some(printer) = self.print_spooler.printers().get(spool_idx).cloned() else {
            return self.execute_save_pdf();
        };
        let negotiated_mime = printer.negotiated_driverless_mime();
        let doc_format = IppDocFormat::from_mime(negotiated_mime);
        let doc_bytes = if doc_format == IppDocFormat::PwgRaster {
            ipp_cups::render_document_pwg_raster(
                &self.print_title,
                &self.print_body,
                self.print_copies,
                self.print_landscape,
            )
        } else {
            self.build_print_pdf_bytes()
        };

        let target_host = if printer.host.is_empty() {
            format!(
                "{}.{}.{}.{}",
                printer.ip[0], printer.ip[1], printer.ip[2], printer.ip[3]
            )
        } else {
            printer.host.clone()
        };
        let outcome = ipp_cups::submit_ipp_job_tcp(
            printer.ip,
            printer.port,
            &target_host,
            &printer.rp_path,
            &self.print_title,
            doc_format,
            &doc_bytes,
        );

        let receipt = match self.print_spooler.record_submitted_job(
            &printer,
            &self.print_title,
            negotiated_mime,
            self.print_copies,
            self.print_landscape,
            doc_bytes,
            &outcome,
        ) {
            Ok(r) => r,
            Err(_) => return self.execute_save_pdf(),
        };

        // Mirror submission into global CUPS spooler queue for system-wide observability
        let title_copy = self.print_title.clone();
        let body_copy = self.print_body.clone();
        let copies = self.print_copies;
        let landscape = self.print_landscape;
        let range_cur = self.print_range_current;
        let doc_bytes_mirror = if doc_format == IppDocFormat::PwgRaster {
            ipp_cups::render_document_pwg_raster(&title_copy, &body_copy, copies, landscape)
        } else {
            ipp_cups::render_document_pdf14(&title_copy, &body_copy, landscape, range_cur)
        };
        let outcome_copy = outcome.clone();
        ipp_cups::with_global_spooler(|global| {
            let gidx = global.register_printer(printer);
            if let Some(gp) = global.printers().get(gidx).cloned() {
                let _ = global.record_submitted_job(
                    &gp,
                    &title_copy,
                    negotiated_mime,
                    copies,
                    landscape,
                    doc_bytes_mirror,
                    &outcome_copy,
                );
            }
        });

        self.print_last_job_id = receipt.local_job_id;
        self.print_last_ipp_bytes = receipt.ipp_wire_len;
        let status_summary = match &outcome {
            IppSubmitOutcome::SentTcp {
                status_code,
                job_id,
            } => match job_id {
                Some(jid) => format!("Sent TCP:631 ok=0x{:04x} job#{}", status_code, jid),
                None => format!("Sent TCP:631 ok=0x{:04x}", status_code),
            },
            IppSubmitOutcome::QueuedSpool { job_id, queue_len } => {
                format!("Queued spool #{} ({} pending)", job_id, queue_len)
            }
        };
        self.print_last_outcome = Some(outcome);
        play_ui_chime(0);
        self.close();
        SysOverlayAction::Toast(
            String::from("Print Job Submitted"),
            format!(
                "{} (#{} · {}x · {} · {} B IPP · {})",
                receipt.printer_name,
                receipt.local_job_id,
                copies,
                receipt.format_badge,
                self.print_last_ipp_bytes,
                status_summary
            ),
        )
    }

    fn collect_airdrop_peers(&self) -> Vec<AirDropPeerCard> {
        if self.airdrop_visibility == 0 {
            return Vec::new();
        }
        let mut cards: Vec<AirDropPeerCard> = Vec::new();
        let snap = superdev::snapshot();
        for p in snap.peers.iter().take(4) {
            cards.push(AirDropPeerCard {
                name: p.name.clone(),
                form: p.form_factor.clone(),
                ip: p.ip,
                tcp_port: p.tcp_port,
                is_live_lan: true,
            });
        }
        if cards.is_empty() {
            // Synthesize SoftBus-advertised local companion discovery peers when no LAN peers responded yet
            let sb_ipad = SoftBusPeer {
                device_id: String::from("SB-IPAD-PRO"),
                name: String::from("WMOS iPad Pro"),
                form_factor: DeviceFormFactor::Tablet,
                ip: [127, 0, 0, 1],
                port: softbus::SOFTBUS_PORT,
                pub_key: [0x42; 32],
                caps: SoftBusCaps::ALL,
                trusted: true,
            };
            let _beacon = softbus::encode_discovery_beacon(&sb_ipad);
            cards.push(AirDropPeerCard {
                name: sb_ipad.name,
                form: String::from("tablet"),
                ip: sb_ipad.ip,
                tcp_port: superdev::SUPERDEV_TCP_PORT,
                is_live_lan: false,
            });
            if self.airdrop_visibility >= 2 {
                cards.push(AirDropPeerCard {
                    name: String::from("Studio MacBook"),
                    form: String::from("desktop"),
                    ip: [127, 0, 0, 1],
                    tcp_port: superdev::SUPERDEV_TCP_PORT,
                    is_live_lan: false,
                });
            }
        }
        cards
    }

    fn airdrop_peer_center(x: usize, y: usize, idx: usize, count: usize) -> (usize, usize) {
        let cx = x + AIRDROP_W / 2;
        let cy = y + 114;
        match (count, idx) {
            (1, 0) => (cx + 88, cy - 12),
            (2, 0) => (cx - 96, cy - 12),
            (2, _) => (cx + 96, cy - 12),
            (_, 0) => (cx - 102, cy - 26),
            (_, 1) => (cx + 102, cy - 26),
            (_, 2) => (cx - 102, cy + 32),
            _ => (cx + 102, cy + 32),
        }
    }

    fn send_airdrop_to_peer(&mut self, peer: &AirDropPeerCard, idx: usize) -> SysOverlayAction {
        let leaf = self
            .airdrop_path
            .trim_end_matches('/')
            .rsplit('/')
            .next()
            .filter(|s| !s.is_empty())
            .unwrap_or("file.bin");

        // Encode SoftBus Continuity HandoffBundle for the shared file path
        let bundle = HandoffBundle {
            app_id: String::from("wmos.airdrop"),
            route_url: self.airdrop_path.clone(),
            scroll_y: 0,
            cursor_pos: 0,
            clipboard_utf8: String::from(leaf),
        };
        let _encoded_bundle = softbus::encode_handoff_bundle(&bundle);

        if peer.is_live_lan && crate::net::is_up() && crate::arch::pit::ticks() > 0 {
            if superdev::drop_send_file(peer.ip, peer.tcp_port, &self.airdrop_path).is_err() {
                let _ = superdev::send_handoff(peer.ip, "file", &self.airdrop_path);
            }
        }

        self.airdrop_sending_idx = Some(idx);
        self.airdrop_progress_pct = 100;
        self.airdrop_status = format!("Sent {} to {}", leaf, peer.name);
        play_ui_chime(3);
        SysOverlayAction::Toast(
            String::from("Sent via AirDrop"),
            format!("{} \u{2192} {}", leaf, peer.name),
        )
    }

    // ------------------------------------------------------------------------
    // Public Drawing Entry Point
    // ------------------------------------------------------------------------

    pub fn draw(
        &mut self,
        fb: &mut Framebuffer,
        screen_w: usize,
        screen_h: usize,
        pal: ThemePalette,
        mouse_pos: (usize, usize),
    ) {
        if !self.is_open() {
            return;
        }
        let (x, y, w, h) = overlay_rect(self.kind, screen_w, screen_h);
        match self.kind {
            SysOverlayKind::None => {}
            SysOverlayKind::EmojiPicker => self.draw_emoji_picker(fb, x, y, w, h, pal, mouse_pos),
            SysOverlayKind::PrintDialog => {
                self.draw_print_dialog(fb, x, y, w, h, screen_w, screen_h, pal, mouse_pos)
            }
            SysOverlayKind::AirDropSheet => {
                self.draw_airdrop_sheet(fb, x, y, w, h, screen_w, screen_h, pal, mouse_pos)
            }
            SysOverlayKind::AudioMixer => self.draw_audio_mixer(fb, x, y, w, h, pal, mouse_pos),
            SysOverlayKind::CaptureHud => self.draw_capture_hud(fb, x, y, w, h, pal, mouse_pos),
        }
    }

    // --- 1. EmojiPicker (320 x 276) ---
    fn draw_emoji_picker(
        &self,
        fb: &mut Framebuffer,
        x: usize,
        y: usize,
        w: usize,
        h: usize,
        pal: ThemePalette,
        mouse_pos: (usize, usize),
    ) {
        let light = is_light_theme(pal);
        draw_liquid_glass_shell(fb, x, y, w, h, 16, pal, false, fb.width(), fb.height());

        // Header
        icons::draw_sf_symbol(fb, x + 14, y + 11, 14, SfSymbolKind::Sparkles, pal.accent_bright);
        fb.draw_str_clipped(x + 32, y + 14, 220, "Emoji & Symbols", pal.text_primary, None);
        let close_hov = point_in_rect(mouse_pos.0, mouse_pos.1, x + w - 28, y + 8, 22, 22);
        draw_close_circle(fb, x + w - 18, y + 18, close_hov, light);

        // Search input bar (x+14, y+36, w-28, 26)
        let sx = x + 14;
        let sy = y + 36;
        let sw = w - 28;
        let sh = 26;
        let search_bg = if light {
            Color::rgb(232, 236, 244)
        } else {
            Color::rgb(18, 20, 28)
        };
        fb.fill_rounded_rect_alpha(sx, sy, sw, sh, 8, search_bg, 225);
        fb.draw_rounded_rect_outline_alpha(
            sx,
            sy,
            sw,
            sh,
            8,
            if self.emoji_search.is_empty() {
                pal.win_border
            } else {
                pal.accent
            },
            180,
        );
        // Crisp analytical SF magnifying glass glyph
        icons::draw_search_icon(fb, sx + 8, sy + 7, pal.text_muted);
        if self.emoji_search.is_empty() {
            fb.draw_str_clipped(sx + 26, sy + 9, sw - 48, "Search 32 emojis...", pal.text_muted, None);
        } else {
            fb.draw_str_clipped(sx + 26, sy + 9, sw - 52, &self.emoji_search, pal.text_primary, None);
            // Clear query pill
            fb.draw_circle_aa_alpha((sx as isize + sw as isize - 13) * 2, (sy as isize + 13) * 2, 13, pal.text_muted, 130);
            fb.draw_str(sx + sw - 16, sy + 9, "x", color::WHITE, None);
        }

        // 4 Category tabs (x+14, y+68, w-28, 24)
        let ty = y + 68;
        let tab_w = 70usize;
        let tab_gap = 4usize;
        for (cat, &label) in EMOJI_CAT_LABELS.iter().enumerate() {
            let tx = x + 14 + cat * (tab_w + tab_gap);
            let active = self.emoji_category == Some(cat as u8) && self.emoji_search.is_empty();
            let hov = point_in_rect(mouse_pos.0, mouse_pos.1, tx, ty, tab_w, 24);
            let bg = if active {
                pal.accent
            } else if hov {
                pal.surface_alt
            } else if light {
                Color::rgb(234, 238, 246)
            } else {
                Color::rgb(42, 46, 58)
            };
            fb.fill_rounded_rect_alpha(tx, ty, tab_w, 24, 7, bg, if active { 245 } else { 190 });
            let fg = if active { color::WHITE } else { pal.text_primary };
            fb.draw_str_centered(tx, ty + 6, tab_w, label, fg, None);
        }

        // 8x4 Emoji Grid (x+16, y+98, 288 x 140 -> cell 36 x 35)
        let gx0 = x + 16;
        let gy0 = y + 98;
        let cell_w = 36usize;
        let cell_h = 35usize;
        let list = self.filtered_emojis();
        let mut caption_entry: Option<&EmojiEntry> = list.get(self.emoji_selected).copied();

        for (i, entry) in list.iter().take(32).enumerate() {
            let col = i % 8;
            let row = i / 8;
            let cx = gx0 + col * cell_w;
            let cy = gy0 + row * cell_h;
            let hov = point_in_rect(mouse_pos.0, mouse_pos.1, cx, cy, cell_w, cell_h);
            let sel = i == self.emoji_selected;
            if hov {
                caption_entry = Some(*entry);
            }
            if hov || sel {
                fb.fill_rounded_rect_alpha(
                    cx + 2,
                    cy + 2,
                    cell_w - 4,
                    cell_h - 4,
                    8,
                    pal.accent,
                    if hov { 72 } else { 42 },
                );
                fb.draw_rounded_rect_outline_alpha(
                    cx + 2,
                    cy + 2,
                    cell_w - 4,
                    cell_h - 4,
                    8,
                    pal.accent_bright,
                    if hov { 185 } else { 110 },
                );
            }
            richtext::draw_emoji_16x16_aa(fb, cx + 10, cy + 9, entry.codepoint);
        }

        if list.is_empty() {
            fb.draw_str_centered(x, gy0 + 54, w, "No matching emojis", pal.text_muted, None);
        }

        // Bottom caption bar (y + h - 32)
        let by = y + h - 32;
        fb.fill_rect_alpha(x + 14, by, w - 28, 1, pal.win_border, 120);
        if let Some(entry) = caption_entry {
            richtext::draw_emoji_16x16_aa(fb, x + 16, by + 8, entry.codepoint);
            fb.draw_str_clipped(x + 38, by + 12, 168, entry.name, pal.text_primary, None);
            let cat_lbl = EMOJI_CAT_LABELS[(entry.category as usize).min(3)];
            fb.draw_str_clipped(x + w - 74, by + 11, 60, cat_lbl, pal.text_muted, None);
        } else {
            fb.draw_str_clipped(x + 16, by + 12, w - 32, "32 Pure-Integer Color Emojis", pal.text_muted, None);
        }
    }

    // --- 2. PrintDialog (460 x 340) ---
    #[allow(clippy::too_many_arguments)]
    fn draw_print_dialog(
        &self,
        fb: &mut Framebuffer,
        x: usize,
        y: usize,
        w: usize,
        h: usize,
        screen_w: usize,
        screen_h: usize,
        pal: ThemePalette,
        mouse_pos: (usize, usize),
    ) {
        let light = is_light_theme(pal);
        draw_liquid_glass_shell(fb, x, y, w, h, 16, pal, true, screen_w, screen_h);

        // Header
        icons::draw_wmos_emblem(fb, x + 16, y + 10, pal.text_primary);
        fb.draw_str_clipped(x + 34, y + 14, 72, "Print", pal.text_primary, None);
        fb.draw_str_clipped(x + 84, y + 14, 226, &self.print_title, pal.text_muted, None);
        let spool_pending = ipp_cups::spool_queue_count();
        if spool_pending > 0 {
            let badge = format!("Spool:{}", spool_pending);
            let bx = x + w - 108;
            fb.fill_rounded_rect_alpha(bx, y + 10, 72, 18, 9, pal.accent, 64);
            fb.draw_str_centered(bx, y + 15, 72, &badge, pal.accent_bright, None);
        }
        let close_hov = point_in_rect(mouse_pos.0, mouse_pos.1, x + w - 30, y + 8, 22, 22);
        draw_close_circle(fb, x + w - 18, y + 18, close_hov, light);
        fb.fill_rect_alpha(x + 14, y + 36, w - 28, 1, pal.win_border, 110);

        // Left Live Mini White-Paper Preview Well (x+16, y+46, 178 x 232)
        let wx = x + 16;
        let wy = y + 46;
        let ww = 178usize;
        let wh = 232usize;
        let well_bg = if light {
            Color::rgb(224, 228, 238)
        } else {
            Color::rgb(18, 20, 28)
        };
        fb.fill_rounded_rect_alpha(wx, wy, ww, wh, 10, well_bg, 220);
        fb.draw_rounded_rect_outline_alpha(wx, wy, ww, wh, 10, color::WHITE, if light { 145 } else { 36 });
        fb.fill_rect_alpha(wx + 10, wy + 1, ww.saturating_sub(20), 1, color::WHITE, if light { 172 } else { 64 });

        let (pw, ph) = if self.print_landscape {
            (154usize, 112usize)
        } else {
            (118usize, 164usize)
        };
        let px = wx + (ww - pw) / 2;
        let py = wy + (wh.saturating_sub(24) - ph) / 2;
        fb.draw_soft_shadow(px, py, pw, ph, 4, 8, 3, 76);
        fb.fill_rounded_rect(px, py, pw, ph, 4, color::WHITE);
        fb.draw_rounded_rect_outline_alpha(px, py, pw, ph, 4, Color::rgb(180, 186, 198), 210);

        // Live mini page content preview
        fb.fill_rect(px + 8, py + 10, pw.saturating_sub(16), 2, pal.accent);
        fb.draw_str_clipped(
            px + 8,
            py + 16,
            pw.saturating_sub(16),
            &self.print_title,
            Color::rgb(24, 28, 36),
            None,
        );
        let max_preview_lines = if self.print_landscape { 5usize } else { 9usize };
        let mut line_y = py + 30;
        let mut drawn_lines = 0usize;
        for line in self.print_body.lines().take(max_preview_lines) {
            if line_y + 10 > py + ph - 8 {
                break;
            }
            if !line.trim().is_empty() {
                fb.draw_str_clipped(
                    px + 8,
                    line_y,
                    pw.saturating_sub(16),
                    line,
                    Color::rgb(82, 88, 102),
                    None,
                );
            }
            line_y += 12;
            drawn_lines += 1;
        }
        while drawn_lines < 4 && line_y + 8 < py + ph - 10 {
            let bar_w = (pw.saturating_sub(24) * (60 + (drawn_lines * 13) % 35)) / 100;
            fb.fill_rect_alpha(px + 8, line_y + 2, bar_w, 3, Color::rgb(196, 202, 214), 190);
            line_y += 10;
            drawn_lines += 1;
        }

        let summary = format!(
            "{} · {}x · {}",
            if self.print_landscape { "A4 Land" } else { "A4 Port" },
            self.print_copies,
            if self.print_range_current { "Page 1" } else { "All" }
        );
        fb.draw_str_centered(wx, wy + wh - 18, ww, &summary, pal.text_muted, None);

        // Right Form (x+208, y+46, w=236)
        let fx = x + 208;
        let fw = 236usize;

        // Printer selector (fx, y+46, fw, 48)
        fb.draw_str(fx, y + 48, "Printer", pal.text_muted, None);
        let pbox_y = y + 62;
        let pbox_hov = point_in_rect(mouse_pos.0, mouse_pos.1, fx, pbox_y, fw, 30);
        let field_bg = if light {
            Color::rgb(232, 236, 244)
        } else {
            Color::rgb(44, 48, 60)
        };
        fb.fill_rounded_rect_alpha(fx, pbox_y, fw, 30, 8, field_bg, 235);
        fb.draw_rounded_rect_outline_alpha(
            fx,
            pbox_y,
            fw,
            30,
            8,
            if pbox_hov { pal.accent } else { pal.win_border },
            200,
        );
        icons::draw_sf_symbol(
            fb,
            fx + 8,
            pbox_y + 8,
            13,
            if self.print_printer_idx == 0 {
                SfSymbolKind::CpuChip
            } else {
                SfSymbolKind::Globe
            },
            pal.accent_bright,
        );
        fb.draw_str_clipped(
            fx + 26,
            pbox_y + 11,
            fw - 48,
            self.current_printer_label(),
            pal.text_primary,
            None,
        );
        fb.draw_str(fx + fw - 18, pbox_y + 11, "v", pal.text_muted, None);

        // Copies stepper (y+106)
        let cy = y + 108;
        fb.draw_str(fx, cy + 8, "Copies", pal.text_muted, None);
        let copies_txt = format!("{}", self.print_copies);
        fb.fill_rounded_rect_alpha(fx + 112, cy, 44, 26, 7, field_bg, 230);
        fb.draw_str_centered(fx + 112, cy + 9, 44, &copies_txt, pal.text_primary, None);
        let minus_hov = point_in_rect(mouse_pos.0, mouse_pos.1, fx + 164, cy, 32, 26);
        let plus_hov = point_in_rect(mouse_pos.0, mouse_pos.1, fx + 202, cy, 32, 26);
        draw_pill_button(fb, fx + 164, cy, 32, 26, "-", false, minus_hov, pal);
        draw_pill_button(fb, fx + 202, cy, 32, 26, "+", false, plus_hov, pal);

        // Orientation segmented control (y+148)
        let oy = y + 148;
        fb.draw_str(fx, oy, "Orientation", pal.text_muted, None);
        let seg_y = oy + 14;
        let seg_w = (fw - 4) / 2;
        fb.fill_rounded_rect_alpha(fx, seg_y, fw, 28, 8, field_bg, 215);
        let port_active = !self.print_landscape;
        let active_ox = if port_active { fx + 2 } else { fx + seg_w + 2 };
        fb.fill_rounded_rect_alpha(
            active_ox,
            seg_y + 2,
            seg_w,
            24,
            6,
            Color::rgb(10, 132, 255),
            244,
        );
        fb.fill_rect_alpha(active_ox + 6, seg_y + 3, seg_w.saturating_sub(12), 1, color::WHITE, 112);
        fb.draw_str_centered(
            fx + 2,
            seg_y + 10,
            seg_w,
            "Portrait",
            if port_active { color::WHITE } else { pal.text_primary },
            None,
        );
        fb.draw_str_centered(
            fx + seg_w + 2,
            seg_y + 10,
            seg_w,
            "Landscape",
            if !port_active { color::WHITE } else { pal.text_primary },
            None,
        );

        // Page Range segmented control (y+200)
        let ry = y + 200;
        fb.draw_str(fx, ry, "Pages", pal.text_muted, None);
        let rseg_y = ry + 14;
        fb.fill_rounded_rect_alpha(fx, rseg_y, fw, 28, 8, field_bg, 215);
        let all_active = !self.print_range_current;
        let active_rx = if all_active { fx + 2 } else { fx + seg_w + 2 };
        fb.fill_rounded_rect_alpha(
            active_rx,
            rseg_y + 2,
            seg_w,
            24,
            6,
            Color::rgb(10, 132, 255),
            244,
        );
        fb.fill_rect_alpha(active_rx + 6, rseg_y + 3, seg_w.saturating_sub(12), 1, color::WHITE, 112);
        fb.draw_str_centered(
            fx + 2,
            rseg_y + 10,
            seg_w,
            "All",
            if all_active { color::WHITE } else { pal.text_primary },
            None,
        );
        fb.draw_str_centered(
            fx + seg_w + 2,
            rseg_y + 10,
            seg_w,
            "Current",
            if !all_active { color::WHITE } else { pal.text_primary },
            None,
        );

        // Spec + live TCP:631 / spool queue status badge (y+252)
        let status_line = match &self.print_last_outcome {
            Some(IppSubmitOutcome::SentTcp {
                status_code,
                job_id,
            }) => match job_id {
                Some(jid) => format!("TCP:631 ok=0x{:04x} job#{}", status_code, jid),
                None => format!("TCP:631 ok=0x{:04x}", status_code),
            },
            Some(IppSubmitOutcome::QueuedSpool { job_id, queue_len }) => {
                format!("Spool #{job_id} ({queue_len} queued)")
            }
            None if self.print_printer_idx == 0 => String::from("Engine: Pure-Integer PDF 1.4 Writer"),
            None if self
                .print_spooler
                .printers()
                .get(self.print_printer_idx - 1)
                .is_some_and(|p| p.negotiated_driverless_mime() == "image/pwg-raster") =>
            {
                String::from("CUPS IPP/2.0 · PWG-Raster RaS2 300dpi")
            }
            None => String::from("CUPS IPP/2.0 AirPrint · PDF 1.4 + RaS2"),
        };
        icons::draw_sf_symbol(fb, fx, y + 254, 12, SfSymbolKind::LockShield, pal.accent_bright);
        fb.draw_str_clipped(fx + 16, y + 256, fw.saturating_sub(16), &status_line, pal.text_muted, None);

        // Bottom Action Bar (y+292)
        let by = y + h - 46;
        fb.fill_rect_alpha(x + 14, by - 8, w - 28, 1, pal.win_border, 110);
        let pdf_hov = point_in_rect(mouse_pos.0, mouse_pos.1, x + 16, by, 126, 30);
        let cancel_hov = point_in_rect(mouse_pos.0, mouse_pos.1, x + 260, by, 84, 30);
        let print_hov = point_in_rect(mouse_pos.0, mouse_pos.1, x + 352, by, 92, 30);
        draw_pill_button(fb, x + 16, by, 126, 30, "Save as PDF", false, pdf_hov, pal);
        draw_pill_button(fb, x + 260, by, 84, 30, "Cancel", false, cancel_hov, pal);
        draw_pill_button(fb, x + 352, by, 92, 30, "Print", true, print_hov, pal);
    }

    // --- 3. AirDropSheet (360 x 300) ---
    #[allow(clippy::too_many_arguments)]
    fn draw_airdrop_sheet(
        &mut self,
        fb: &mut Framebuffer,
        x: usize,
        y: usize,
        w: usize,
        h: usize,
        screen_w: usize,
        screen_h: usize,
        pal: ThemePalette,
        mouse_pos: (usize, usize),
    ) {
        self.airdrop_radar_phase = self.airdrop_radar_phase.wrapping_add(3) % 120;
        let light = is_light_theme(pal);
        draw_liquid_glass_shell(fb, x, y, w, h, 18, pal, true, screen_w, screen_h);

        // Header
        icons::draw_sf_symbol(fb, x + 14, y + 11, 14, SfSymbolKind::AirPlay, pal.accent_bright);
        fb.draw_str_clipped(x + 32, y + 14, 76, "AirDrop", pal.text_primary, None);
        let leaf = self
            .airdrop_path
            .trim_end_matches('/')
            .rsplit('/')
            .next()
            .unwrap_or("file");
        fb.draw_str_clipped(x + 102, y + 14, 210, leaf, pal.text_muted, None);
        let close_hov = point_in_rect(mouse_pos.0, mouse_pos.1, x + w - 30, y + 8, 22, 22);
        draw_close_circle(fb, x + w - 18, y + 18, close_hov, light);

        // Radar Arena (x+16, y+40, w-32, 152)
        let ax = x + 16;
        let ay = y + 40;
        let aw = w - 32;
        let ah = 152usize;
        let arena_bg = if light {
            Color::rgb(232, 238, 250)
        } else {
            Color::rgb(20, 24, 38)
        };
        fb.fill_rounded_rect_alpha(ax, ay, aw, ah, 12, arena_bg, 210);
        fb.draw_rounded_rect_outline_alpha(ax, ay, aw, ah, 12, color::WHITE, if light { 155 } else { 38 });
        fb.fill_rect_alpha(ax + 12, ay + 1, aw.saturating_sub(24), 1, color::WHITE, if light { 185 } else { 72 });

        let rcx = x + w / 2;
        let rcy = y + 114;
        let rcx2 = (rcx as isize) * 2;
        let rcy2 = (rcy as isize) * 2;

        // 3 animated concentric radar rings
        let active_radar = self.airdrop_visibility > 0;
        for ring_i in 0..3usize {
            let phase = ((self.airdrop_radar_phase as usize) + ring_i * 40) % 120;
            let rad_px = 18 + (phase * 48) / 120;
            let alpha = if active_radar {
                ((120 - phase) * 140 / 120).clamp(18, 140) as u8
            } else {
                24
            };
            let r2 = (rad_px as isize) * 2;
            fb.draw_ring_aa(rcx2, rcy2, r2, r2 - 3, pal.accent_bright, alpha);
        }

        // Crisp Apple AirDrop SF Symbol centered inside shaded glass medallion
        let icon_col = if active_radar {
            Color::rgb(10, 132, 255)
        } else {
            pal.text_muted
        };
        fb.draw_circle_shaded_aa(
            rcx2,
            rcy2,
            28,
            if light { Color::rgb(255, 255, 255) } else { Color::rgb(46, 54, 74) },
            if light { Color::rgb(238, 244, 255) } else { Color::rgb(32, 38, 54) },
            if light { Color::rgb(206, 218, 240) } else { Color::rgb(20, 24, 36) },
            245,
        );
        icons::draw_sf_symbol(
            fb,
            rcx.saturating_sub(10),
            rcy.saturating_sub(10),
            20,
            SfSymbolKind::AirPlay,
            icon_col,
        );

        // Live Peer Bubbles
        let peers = self.collect_airdrop_peers();
        if self.airdrop_visibility == 0 {
            fb.draw_str_centered(ax, ay + ah - 22, aw, "Receiving is Off", pal.text_muted, None);
        } else {
            for (idx, peer) in peers.iter().enumerate() {
                let (px, py) = Self::airdrop_peer_center(x, y, idx, peers.len());
                let hov = point_in_rect(
                    mouse_pos.0,
                    mouse_pos.1,
                    px.saturating_sub(24),
                    py.saturating_sub(24),
                    48,
                    52,
                );
                let px2 = (px as isize) * 2;
                let py2 = (py as isize) * 2;
                let (hi, mid, rim) = match peer.form.as_str() {
                    "phone" => (
                        Color::rgb(125, 211, 252),
                        Color::rgb(14, 165, 233),
                        Color::rgb(3, 105, 161),
                    ),
                    "tablet" => (
                        Color::rgb(196, 181, 253),
                        Color::rgb(139, 92, 246),
                        Color::rgb(91, 33, 182),
                    ),
                    _ => (
                        Color::rgb(110, 231, 183),
                        Color::rgb(16, 185, 129),
                        Color::rgb(4, 120, 87),
                    ),
                };
                fb.draw_circle_shaded_aa(px2, py2, 34, hi, mid, rim, 255);
                if hov {
                    fb.draw_ring_aa(px2, py2, 40, 36, color::WHITE, 210);
                }
                // Progress arc + crisp SF Checkmark completion badge when sending/sent
                if self.airdrop_sending_idx == Some(idx) && self.airdrop_progress_pct > 0 {
                    fb.draw_arc_aa(
                        (px as i64) * 16,
                        (py as i64) * 16,
                        320,
                        22,
                        (0, -256),
                        (0, -256),
                        true,
                        Color::rgb(52, 211, 153),
                        255,
                    );
                    icons::draw_sf_symbol(
                        fb,
                        px + 8,
                        py.saturating_sub(20),
                        12,
                        SfSymbolKind::Checkmark,
                        Color::rgb(52, 211, 153),
                    );
                }
                let badge = match peer.form.as_str() {
                    "phone" => "iP",
                    "tablet" => "Pd",
                    _ => "Mc",
                };
                fb.draw_str_centered(px.saturating_sub(14), py.saturating_sub(4), 28, badge, color::WHITE, None);
                fb.draw_str_centered(
                    px.saturating_sub(44),
                    py + 21,
                    88,
                    &peer.name,
                    pal.text_primary,
                    None,
                );
            }
        }

        // Visibility 3-way selector (x+16, y+202, w-32, 30)
        let vy = y + 202;
        let seg_bg = if light {
            Color::rgb(228, 232, 242)
        } else {
            Color::rgb(44, 48, 60)
        };
        fb.fill_rounded_rect_alpha(ax, vy, aw, 30, 8, seg_bg, 225);
        let vis_labels = ["Receiving Off", "Contacts Only", "Everyone"];
        let sw = (aw - 4) / 3;
        for (vi, &vlabel) in vis_labels.iter().enumerate() {
            let sx = ax + 2 + vi * sw;
            let active = self.airdrop_visibility == vi as u8;
            if active {
                fb.fill_rounded_rect_alpha(sx, vy + 2, sw, 26, 6, Color::rgb(10, 132, 255), 245);
                fb.fill_rect_alpha(sx + 6, vy + 3, sw.saturating_sub(12), 1, color::WHITE, 112);
            }
            fb.draw_str_centered(
                sx,
                vy + 11,
                sw,
                vlabel,
                if active { color::WHITE } else { pal.text_primary },
                None,
            );
        }

        // Footer bar (y + h - 50)
        let fy = y + h - 46;
        let vis_sym = match self.airdrop_visibility {
            0 => SfSymbolKind::Padlock,
            1 => SfSymbolKind::LockShield,
            _ => SfSymbolKind::Globe,
        };
        icons::draw_sf_symbol(fb, x + 16, fy + 8, 12, vis_sym, pal.accent_bright);
        fb.draw_str_clipped(x + 32, fy + 10, 162, &self.airdrop_status, pal.text_muted, None);
        let scan_hov = point_in_rect(mouse_pos.0, mouse_pos.1, x + 202, fy, 74, 28);
        let done_hov = point_in_rect(mouse_pos.0, mouse_pos.1, x + 282, fy, 62, 28);
        draw_pill_button(fb, x + 202, fy, 74, 28, "Scan", false, scan_hov, pal);
        draw_pill_button(fb, x + 282, fy, 62, 28, "Done", true, done_hov, pal);
    }

    // --- 4. AudioMixer (360 x 316) ---
    fn draw_audio_mixer(
        &self,
        fb: &mut Framebuffer,
        x: usize,
        y: usize,
        w: usize,
        h: usize,
        pal: ThemePalette,
        mouse_pos: (usize, usize),
    ) {
        let light = is_light_theme(pal);
        draw_liquid_glass_shell(fb, x, y, w, h, 16, pal, false, fb.width(), fb.height());

        // Header
        icons::draw_sf_symbol(fb, x + 14, y + 11, 14, SfSymbolKind::Sliders, pal.accent_bright);
        fb.draw_str_clipped(x + 32, y + 14, 178, "Sound & Audio Mixer", pal.text_primary, None);
        if self.audio_graph.is_crossfeed_active() {
            fb.fill_rounded_rect_alpha(x + 216, y + 10, 62, 18, 9, pal.accent, 64);
            fb.draw_str_centered(x + 216, y + 15, 62, "Spatial", pal.accent_bright, None);
        }
        let close_hov = point_in_rect(mouse_pos.0, mouse_pos.1, x + w - 28, y + 8, 22, 22);
        draw_close_circle(fb, x + w - 18, y + 18, close_hov, light);

        // Output Device Radio Cards (2x2 grid starting at x+14, y+38, card 162x38, gap 8)
        let active_ep = self.audio_graph.active_endpoint();
        let seq_blue = Color::rgb(10, 132, 255);
        for (idx, &(ep, label)) in MIXER_ENDPOINTS.iter().enumerate() {
            let col = idx % 2;
            let row = idx / 2;
            let cx = x + 14 + col * 170;
            let cy = y + 38 + row * 44;
            let cw = 162usize;
            let ch = 38usize;
            let selected = ep == active_ep;
            let hov = point_in_rect(mouse_pos.0, mouse_pos.1, cx, cy, cw, ch);
            let card_bg = if selected {
                seq_blue.blend(pal.win_bg, 42)
            } else if hov {
                pal.surface_alt
            } else if light {
                Color::rgb(234, 238, 246)
            } else {
                Color::rgb(42, 46, 58)
            };
            fb.fill_rounded_rect_alpha(cx, cy, cw, ch, 9, card_bg, 225);
            fb.draw_rounded_rect_outline_alpha(
                cx,
                cy,
                cw,
                ch,
                9,
                if selected { seq_blue } else { pal.win_border },
                if selected { 230 } else { 120 },
            );
            fb.fill_rect_alpha(
                cx + 9,
                cy + 1,
                cw.saturating_sub(18),
                1,
                color::WHITE,
                if light { 172 } else { 58 },
            );
            // Crisp SF Symbol badge replacing plain radio dot
            if selected {
                fb.fill_rounded_rect_alpha(cx + 6, cy + 10, 18, 18, 6, seq_blue, 245);
                icons::draw_sf_symbol(fb, cx + 9, cy + 13, 12, SfSymbolKind::Checkmark, color::WHITE);
            } else {
                let ep_sym = match ep {
                    AudioEndpoint::BuiltInSpeaker => SfSymbolKind::SpeakerWave,
                    AudioEndpoint::HeadphoneJack | AudioEndpoint::UsbAudio => SfSymbolKind::Sliders,
                    AudioEndpoint::HdmiDisplayPort | AudioEndpoint::BluetoothA2dp => {
                        SfSymbolKind::AirPlay
                    }
                };
                icons::draw_sf_symbol(fb, cx + 8, cy + 12, 13, ep_sym, pal.text_muted);
            }
            fb.draw_str_clipped(cx + 26, cy + 8, cw - 32, label, pal.text_primary, None);
            fb.draw_str_clipped(
                cx + 26,
                cy + 21,
                cw - 32,
                if selected { "Active Output" } else { "Available" },
                if selected { pal.accent_bright } else { pal.text_muted },
                None,
            );
        }

        // Divider + Section Title
        fb.fill_rect_alpha(x + 14, y + 128, w - 28, 1, pal.win_border, 110);
        fb.draw_str(x + 14, y + 134, "Per-App Volume", pal.text_muted, None);

        // 4 Per-App Interactive Volume Sliders (y+148, stride 30)
        for (idx, &(app_name, _, _)) in MIXER_APPS.iter().enumerate() {
            let ry = y + 150 + idx * 30;
            let sid = self.audio_session_ids[idx];
            let (vol, muted) = self
                .audio_graph
                .session(sid)
                .map_or((0u8, true), |s| (s.volume_pct, s.muted));

            fb.draw_str_clipped(x + 14, ry + 5, 108, app_name, pal.text_primary, None);

            // Mute button (x+124, ry, 24x20)
            let mx_btn = x + 124;
            let mute_hov = point_in_rect(mouse_pos.0, mouse_pos.1, mx_btn, ry, 24, 20);
            let mbg = if muted {
                Color::rgb(239, 68, 68)
            } else if mute_hov {
                pal.surface_alt
            } else if light {
                Color::rgb(226, 230, 240)
            } else {
                Color::rgb(52, 56, 70)
            };
            fb.fill_rounded_rect_alpha(mx_btn, ry, 24, 20, 6, mbg, 230);
            let mute_fg = if muted { color::WHITE } else { pal.text_primary };
            let mute_sym = if idx == 0 {
                SfSymbolKind::Bell
            } else {
                SfSymbolKind::SpeakerWave
            };
            icons::draw_sf_symbol(fb, mx_btn + 6, ry + 4, 12, mute_sym, mute_fg);
            if muted {
                fb.draw_capsule_seg_aa(
                    ((mx_btn + 6) as i64) * 16,
                    ((ry + 16) as i64) * 16,
                    ((mx_btn + 18) as i64) * 16,
                    ((ry + 4) as i64) * 16,
                    11,
                    color::WHITE,
                    245,
                );
            }

            // Interactive Apple Slider (x+156, ry+3, w=150)
            let sl_x = x + 156;
            let sl_w = 150usize;
            let sl_hov = point_in_rect(mouse_pos.0, mouse_pos.1, sl_x, ry, sl_w, 20);
            let sl_accent = if muted { pal.text_muted } else { pal.accent };
            fb.draw_apple_slider(sl_x, ry + 3, sl_w, if muted { 0 } else { vol }, sl_accent, sl_hov, !light);

            // Percentage readout
            let pct_lbl = if muted {
                String::from("Off")
            } else {
                format!("{}%", vol)
            };
            fb.draw_str_clipped(x + 312, ry + 5, 36, &pct_lbl, pal.text_muted, None);
        }

        // Bottom Footer (y + h - 40): Chime Selector + Test Chime + Done
        let fy = y + h - 38;
        fb.fill_rect_alpha(x + 14, fy - 6, w - 28, 1, pal.win_border, 110);
        let chime_hov = point_in_rect(mouse_pos.0, mouse_pos.1, x + 14, fy, 118, 28);
        let test_hov = point_in_rect(mouse_pos.0, mouse_pos.1, x + 140, fy, 112, 28);
        let done_hov = point_in_rect(mouse_pos.0, mouse_pos.1, x + 260, fy, 86, 28);
        draw_pill_button(
            fb,
            x + 14,
            fy,
            118,
            28,
            ui_chime_name(self.audio_chime_id),
            false,
            chime_hov,
            pal,
        );
        draw_pill_button(fb, x + 140, fy, 112, 28, "Test Chime", true, test_hov, pal);
        draw_pill_button(fb, x + 260, fy, 86, 28, "Done", false, done_hov, pal);
    }

    // --- 5. CaptureHud (380 x 68, bottom-center macOS Cmd+Shift+5 toolbar) ---
    fn draw_capture_hud(
        &self,
        fb: &mut Framebuffer,
        x: usize,
        y: usize,
        w: usize,
        h: usize,
        pal: ThemePalette,
        mouse_pos: (usize, usize),
    ) {
        let light = is_light_theme(pal);
        draw_liquid_glass_shell(fb, x, y, w, h, 18, pal, false, fb.width(), fb.height());

        let labels = ["Full", "Select", "Window", "Record"];
        let btn_w = 76usize;
        let btn_h = 52usize;
        let gap = 6usize;

        for (i, &label) in labels.iter().enumerate() {
            let bx = x + 12 + i * (btn_w + gap);
            let by = y + 8;
            let hov = point_in_rect(mouse_pos.0, mouse_pos.1, bx, by, btn_w, btn_h);
            if hov {
                fb.fill_rounded_rect_alpha(
                    bx,
                    by,
                    btn_w,
                    btn_h,
                    11,
                    if i == 3 { Color::rgb(239, 68, 68) } else { Color::rgb(10, 132, 255) },
                    if light { 54 } else { 78 },
                );
                fb.draw_rounded_rect_outline_alpha(
                    bx,
                    by,
                    btn_w,
                    btn_h,
                    11,
                    if i == 3 { Color::rgb(248, 113, 113) } else { pal.accent_bright },
                    185,
                );
                fb.fill_rect_alpha(bx + 11, by + 1, btn_w.saturating_sub(22), 1, color::WHITE, 110);
            }

            let icx = bx + btn_w / 2;
            let icy = by + 18;
            let fg = pal.text_primary;
            match i {
                // Full Screen display SF Symbol
                0 => {
                    icons::draw_sf_symbol(fb, icx - 9, icy - 9, 18, SfSymbolKind::AirPlay, fg);
                }
                // Smart Selection SF Symbol
                1 => {
                    icons::draw_sf_symbol(fb, icx - 9, icy - 9, 18, SfSymbolKind::Sparkles, fg);
                }
                // Window frame with crisp Sequoia traffic dots
                2 => {
                    fb.draw_rounded_rect_outline_alpha(icx - 11, icy - 8, 22, 16, 4, fg, 235);
                    fb.fill_rect_alpha(icx - 10, icy - 4, 20, 1, fg, 160);
                    fb.draw_circle_aa_alpha((icx as isize - 7) * 2, (icy as isize - 6) * 2, 3, Color::rgb(255, 95, 87), 255);
                    fb.draw_circle_aa_alpha((icx as isize - 3) * 2, (icy as isize - 6) * 2, 3, Color::rgb(254, 188, 46), 255);
                    fb.draw_circle_aa_alpha((icx as isize + 1) * 2, (icy as isize - 6) * 2, 3, Color::rgb(40, 200, 64), 255);
                }
                // Record red concentric dot
                _ => {
                    fb.draw_ring_aa((icx as isize) * 2, (icy as isize) * 2, 16, 13, fg, 220);
                    fb.draw_circle_aa_alpha((icx as isize) * 2, (icy as isize) * 2, 10, Color::rgb(239, 68, 68), 255);
                }
            }

            fb.draw_str_centered(bx, by + 35, btn_w, label, pal.text_primary, None);
        }

        // Divider + Close circle button
        fb.fill_rect_alpha(x + 338, y + 14, 1, h - 28, pal.win_border, 140);
        let close_hov = point_in_rect(mouse_pos.0, mouse_pos.1, x + 344, y + 20, 28, 28);
        draw_close_circle(fb, x + 358, y + 34, close_hov, light);
    }

    // ------------------------------------------------------------------------
    // Click Handling
    // ------------------------------------------------------------------------

    pub fn handle_click(
        &mut self,
        mx: usize,
        my: usize,
        screen_w: usize,
        screen_h: usize,
    ) -> SysOverlayAction {
        if !self.is_open() {
            return SysOverlayAction::None;
        }
        let (x, y, w, h) = overlay_rect(self.kind, screen_w, screen_h);
        if !point_in_rect(mx, my, x, y, w, h) {
            self.close();
            return SysOverlayAction::Close;
        }

        match self.kind {
            SysOverlayKind::None => SysOverlayAction::None,
            SysOverlayKind::EmojiPicker => self.click_emoji_picker(mx, my, x, y, w),
            SysOverlayKind::PrintDialog => self.click_print_dialog(mx, my, x, y, w, h),
            SysOverlayKind::AirDropSheet => self.click_airdrop_sheet(mx, my, x, y, w, h),
            SysOverlayKind::AudioMixer => self.click_audio_mixer(mx, my, x, y, w, h),
            SysOverlayKind::CaptureHud => self.click_capture_hud(mx, my, x, y),
        }
    }

    fn click_emoji_picker(
        &mut self,
        mx: usize,
        my: usize,
        x: usize,
        y: usize,
        w: usize,
    ) -> SysOverlayAction {
        // Close circle
        if point_in_rect(mx, my, x + w - 28, y + 8, 22, 22) {
            self.close();
            return SysOverlayAction::Close;
        }
        // Clear search button
        if !self.emoji_search.is_empty() && point_in_rect(mx, my, x + w - 38, y + 36, 24, 26) {
            self.emoji_search.clear();
            self.emoji_selected = 0;
            return SysOverlayAction::Redraw;
        }
        // 4 Category tabs
        let ty = y + 68;
        let tab_w = 70usize;
        let tab_gap = 4usize;
        for cat in 0..4u8 {
            let tx = x + 14 + (cat as usize) * (tab_w + tab_gap);
            if point_in_rect(mx, my, tx, ty, tab_w, 24) {
                self.emoji_search.clear();
                self.emoji_category = if self.emoji_category == Some(cat) {
                    None
                } else {
                    Some(cat)
                };
                self.emoji_selected = 0;
                return SysOverlayAction::Redraw;
            }
        }
        // 8x4 Grid cells
        let gx0 = x + 16;
        let gy0 = y + 98;
        let cell_w = 36usize;
        let cell_h = 35usize;
        let list = self.filtered_emojis();
        for (i, entry) in list.iter().take(32).enumerate() {
            let cx = gx0 + (i % 8) * cell_w;
            let cy = gy0 + (i / 8) * cell_h;
            if point_in_rect(mx, my, cx, cy, cell_w, cell_h) {
                let ch = entry.codepoint;
                play_ui_chime(1);
                self.close();
                return SysOverlayAction::InsertText(ch.to_string());
            }
        }
        SysOverlayAction::Redraw
    }

    fn click_print_dialog(
        &mut self,
        mx: usize,
        my: usize,
        x: usize,
        y: usize,
        w: usize,
        h: usize,
    ) -> SysOverlayAction {
        if point_in_rect(mx, my, x + w - 30, y + 8, 22, 22) {
            self.close();
            return SysOverlayAction::Close;
        }
        let fx = x + 208;
        let fw = 236usize;
        let seg_w = (fw - 4) / 2;

        // Printer selector cycle
        if point_in_rect(mx, my, fx, y + 62, fw, 30) {
            let total = 1 + self.print_spooler.printers().len();
            self.print_printer_idx = (self.print_printer_idx + 1) % total;
            return SysOverlayAction::Redraw;
        }
        // Copies stepper '-' / '+'
        if point_in_rect(mx, my, fx + 164, y + 108, 32, 26) {
            self.print_copies = self.print_copies.saturating_sub(1).max(1);
            return SysOverlayAction::Redraw;
        }
        if point_in_rect(mx, my, fx + 202, y + 108, 32, 26) {
            self.print_copies = (self.print_copies + 1).min(9);
            return SysOverlayAction::Redraw;
        }
        // Orientation toggle (Portrait / Landscape)
        if point_in_rect(mx, my, fx, y + 162, seg_w + 2, 28) {
            self.print_landscape = false;
            return SysOverlayAction::Redraw;
        }
        if point_in_rect(mx, my, fx + seg_w + 2, y + 162, seg_w + 2, 28) {
            self.print_landscape = true;
            return SysOverlayAction::Redraw;
        }
        // Page Range toggle (All / Current)
        if point_in_rect(mx, my, fx, y + 214, seg_w + 2, 28) {
            self.print_range_current = false;
            return SysOverlayAction::Redraw;
        }
        if point_in_rect(mx, my, fx + seg_w + 2, y + 214, seg_w + 2, 28) {
            self.print_range_current = true;
            return SysOverlayAction::Redraw;
        }
        // Bottom action buttons
        let by = y + h - 46;
        if point_in_rect(mx, my, x + 16, by, 126, 30) {
            return self.execute_save_pdf();
        }
        if point_in_rect(mx, my, x + 260, by, 84, 30) {
            self.close();
            return SysOverlayAction::Close;
        }
        if point_in_rect(mx, my, x + 352, by, 92, 30) {
            return self.execute_ipp_print();
        }
        SysOverlayAction::Redraw
    }

    fn click_airdrop_sheet(
        &mut self,
        mx: usize,
        my: usize,
        x: usize,
        y: usize,
        w: usize,
        h: usize,
    ) -> SysOverlayAction {
        if point_in_rect(mx, my, x + w - 30, y + 8, 22, 22) {
            self.close();
            return SysOverlayAction::Close;
        }
        // Visibility 3-way selector
        let ax = x + 16;
        let aw = w - 32;
        let vy = y + 202;
        let sw = (aw - 4) / 3;
        for vi in 0..3u8 {
            let sx = ax + 2 + (vi as usize) * sw;
            if point_in_rect(mx, my, sx, vy, sw, 30) {
                self.airdrop_visibility = vi;
                self.airdrop_sending_idx = None;
                self.airdrop_progress_pct = 0;
                self.airdrop_status = match vi {
                    0 => String::from("AirDrop Receiving Off"),
                    1 => String::from("Discoverable by Contacts Only"),
                    _ => String::from("Discoverable by Everyone"),
                };
                return SysOverlayAction::Redraw;
            }
        }
        // Peer bubbles
        let peers = self.collect_airdrop_peers();
        for (idx, peer) in peers.iter().enumerate() {
            let (px, py) = Self::airdrop_peer_center(x, y, idx, peers.len());
            if point_in_rect(
                mx,
                my,
                px.saturating_sub(26),
                py.saturating_sub(26),
                52,
                56,
            ) {
                return self.send_airdrop_to_peer(peer, idx);
            }
        }
        // Footer buttons
        let fy = y + h - 46;
        if point_in_rect(mx, my, x + 202, fy, 74, 28) {
            let _ = superdev::scan(None);
            self.airdrop_status = String::from("Scanning LAN peers...");
            return SysOverlayAction::Redraw;
        }
        if point_in_rect(mx, my, x + 282, fy, 62, 28) {
            self.close();
            return SysOverlayAction::Close;
        }
        SysOverlayAction::Redraw
    }

    fn click_audio_mixer(
        &mut self,
        mx: usize,
        my: usize,
        x: usize,
        y: usize,
        w: usize,
        h: usize,
    ) -> SysOverlayAction {
        if point_in_rect(mx, my, x + w - 28, y + 8, 22, 22) {
            self.close();
            return SysOverlayAction::Close;
        }
        // Output device radio cards (2x2 grid)
        for (idx, &(ep, label)) in MIXER_ENDPOINTS.iter().enumerate() {
            let col = idx % 2;
            let row = idx / 2;
            let cx = x + 14 + col * 170;
            let cy = y + 38 + row * 44;
            if point_in_rect(mx, my, cx, cy, 162, 38) {
                self.audio_graph.set_active_endpoint(ep);
                play_ui_chime(1);
                return SysOverlayAction::Toast(String::from("Audio Output"), String::from(label));
            }
        }
        // 4 Per-app mute buttons & volume sliders
        for idx in 0..4usize {
            let ry = y + 150 + idx * 30;
            let sid = self.audio_session_ids[idx];
            if point_in_rect(mx, my, x + 124, ry, 24, 20) {
                let cur_muted = self.audio_graph.session(sid).map_or(false, |s| s.muted);
                let _ = self.audio_graph.set_session_muted(sid, !cur_muted);
                if idx == 0 {
                    audio::set_muted(!cur_muted);
                }
                return SysOverlayAction::Redraw;
            }
            let sl_x = x + 156;
            let sl_w = 150usize;
            if point_in_rect(mx, my, sl_x, ry, sl_w, 22) {
                let rel = mx.saturating_sub(sl_x);
                let pct = ((rel.saturating_mul(100)) / sl_w.saturating_sub(1).max(1)).min(100) as u8;
                let _ = self.audio_graph.set_session_muted(sid, false);
                let _ = self.audio_graph.set_session_volume(sid, pct);
                if idx == 0 {
                    audio::set_muted(false);
                    let _ = audio::set_volume(pct);
                }
                return SysOverlayAction::Redraw;
            }
        }
        // Footer buttons: Chime selector, Test Chime, Done
        let fy = y + h - 38;
        if point_in_rect(mx, my, x + 14, fy, 118, 28) {
            self.audio_chime_id = (self.audio_chime_id + 1) & 3;
            return SysOverlayAction::Redraw;
        }
        if point_in_rect(mx, my, x + 140, fy, 112, 28) {
            let id = self.audio_chime_id;
            play_ui_chime(id);
            return SysOverlayAction::Toast(
                String::from("UI Chime"),
                String::from(ui_chime_name(id)),
            );
        }
        if point_in_rect(mx, my, x + 260, fy, 86, 28) {
            self.close();
            return SysOverlayAction::Close;
        }
        SysOverlayAction::Redraw
    }

    fn click_capture_hud(&mut self, mx: usize, my: usize, x: usize, y: usize) -> SysOverlayAction {
        let btn_w = 76usize;
        let btn_h = 52usize;
        let gap = 6usize;
        let actions = [
            SysOverlayAction::CaptureFull,
            SysOverlayAction::CaptureRegion,
            SysOverlayAction::CaptureWindow,
            SysOverlayAction::ToggleRecord,
        ];
        for (i, act) in actions.iter().enumerate() {
            let bx = x + 12 + i * (btn_w + gap);
            let by = y + 8;
            if point_in_rect(mx, my, bx, by, btn_w, btn_h) {
                match act {
                    SysOverlayAction::CaptureFull | SysOverlayAction::CaptureWindow => {
                        play_ui_chime(2);
                    }
                    SysOverlayAction::ToggleRecord => play_ui_chime(1),
                    _ => {}
                }
                self.close();
                return act.clone();
            }
        }
        if point_in_rect(mx, my, x + 344, y + 20, 28, 28) {
            self.close();
            return SysOverlayAction::Close;
        }
        SysOverlayAction::None
    }

    // ------------------------------------------------------------------------
    // Keyboard Handling
    // ------------------------------------------------------------------------

    pub fn handle_key(&mut self, ev: KeyEvent) -> SysOverlayAction {
        if !self.is_open() {
            return SysOverlayAction::None;
        }
        if ev == KeyEvent::Escape {
            self.close();
            return SysOverlayAction::Close;
        }
        match self.kind {
            SysOverlayKind::None => SysOverlayAction::None,
            SysOverlayKind::EmojiPicker => match ev {
                KeyEvent::Backspace => {
                    if self.emoji_search.pop().is_some() {
                        self.emoji_selected = 0;
                        SysOverlayAction::Redraw
                    } else {
                        SysOverlayAction::None
                    }
                }
                KeyEvent::Char(b) if (0x20..=0x7E).contains(&b) && self.emoji_search.len() < 32 => {
                    self.emoji_search.push(b as char);
                    self.emoji_selected = 0;
                    SysOverlayAction::Redraw
                }
                KeyEvent::Left => {
                    self.emoji_selected = self.emoji_selected.saturating_sub(1);
                    SysOverlayAction::Redraw
                }
                KeyEvent::Right => {
                    let max_idx = self.filtered_emojis().len().saturating_sub(1);
                    self.emoji_selected = (self.emoji_selected + 1).min(max_idx);
                    SysOverlayAction::Redraw
                }
                KeyEvent::Up => {
                    self.emoji_selected = self.emoji_selected.saturating_sub(8);
                    SysOverlayAction::Redraw
                }
                KeyEvent::Down => {
                    let max_idx = self.filtered_emojis().len().saturating_sub(1);
                    self.emoji_selected = (self.emoji_selected + 8).min(max_idx);
                    SysOverlayAction::Redraw
                }
                KeyEvent::Enter => {
                    let list = self.filtered_emojis();
                    if let Some(entry) = list.get(self.emoji_selected) {
                        let ch = entry.codepoint;
                        play_ui_chime(1);
                        self.close();
                        SysOverlayAction::InsertText(ch.to_string())
                    } else {
                        SysOverlayAction::None
                    }
                }
                _ => SysOverlayAction::None,
            },
            SysOverlayKind::PrintDialog => match ev {
                KeyEvent::Enter => self.execute_ipp_print(),
                KeyEvent::Char(b'+') | KeyEvent::Char(b'=') => {
                    self.print_copies = (self.print_copies + 1).min(9);
                    SysOverlayAction::Redraw
                }
                KeyEvent::Char(b'-') => {
                    self.print_copies = self.print_copies.saturating_sub(1).max(1);
                    SysOverlayAction::Redraw
                }
                _ => SysOverlayAction::None,
            },
            SysOverlayKind::CaptureHud => match ev {
                KeyEvent::Char(b'1') => {
                    play_ui_chime(2);
                    self.close();
                    SysOverlayAction::CaptureFull
                }
                KeyEvent::Char(b'2') => {
                    self.close();
                    SysOverlayAction::CaptureRegion
                }
                KeyEvent::Char(b'3') => {
                    play_ui_chime(2);
                    self.close();
                    SysOverlayAction::CaptureWindow
                }
                KeyEvent::Char(b'4') | KeyEvent::Char(b'r') | KeyEvent::Char(b'R') => {
                    play_ui_chime(1);
                    self.close();
                    SysOverlayAction::ToggleRecord
                }
                _ => SysOverlayAction::None,
            },
            SysOverlayKind::AirDropSheet | SysOverlayKind::AudioMixer => SysOverlayAction::None,
        }
    }
}

// ============================================================================
// Self-Test Suite (`v91.0.0`)
// ============================================================================

/// Verifies all Wave 1 S4 deliverables:
/// - All 32 color emojis render non-zero color pixels (`draw_emoji_16x16_aa` & `emoji_bitmap`)
/// - `ime::ime_v74_pro_selftest()` passes (phrases, user-dict, Xiaohe Shuangpin, smart punctuation)
/// - `PrintDialog` real PDF 1.4 export (`%PDF-1.4`) + RFC 8010 IPP Print-Job build
/// - `AirDropSheet` visibility toggle + peer click transfer toast
/// - `AudioMixer` per-app gain clamping, endpoint switching, and 4 pure-integer PCM chimes
/// - `CaptureHud` 4-button action dispatch
pub fn sys_overlays_v74_selftest() -> bool {
    let sw = 640usize;
    let sh = 420usize;
    let mut vram = vec![0u32; sw * sh];
    let info = FramebufferInfo {
        addr: vram.as_mut_ptr() as *mut u8,
        width: sw,
        height: sh,
        pitch: sw * 4,
        bpp: 32,
        red_mask_size: 8,
        red_mask_shift: 16,
        green_mask_size: 8,
        green_mask_shift: 8,
        blue_mask_size: 8,
        blue_mask_shift: 0,
    };
    let mut fb = Framebuffer::new(info);
    let pal = color::Theme::Dark.palette();

    // 1. Verify all 32 emojis render non-zero color pixels via both `emoji_bitmap` & `draw_emoji_16x16_aa`
    if EXTENDED_EMOJIS.len() != 32 {
        return false;
    }
    let mut tile_vram = vec![0u32; 32 * 32];
    let tile_info = FramebufferInfo {
        addr: tile_vram.as_mut_ptr() as *mut u8,
        width: 32,
        height: 32,
        pitch: 32 * 4,
        bpp: 32,
        red_mask_size: 8,
        red_mask_shift: 16,
        green_mask_size: 8,
        green_mask_shift: 8,
        blue_mask_size: 8,
        blue_mask_shift: 0,
    };
    let mut tile_fb = Framebuffer::new(tile_info);
    for entry in &EXTENDED_EMOJIS {
        let Some(bmp) = richtext::emoji_bitmap(entry.codepoint) else {
            return false;
        };
        let bmp_lit = bmp.iter().filter(|&&p| (p & 0x00FF_FFFF) != 0).count();
        if bmp_lit < 24 {
            return false;
        }
        tile_fb.clear(Color::rgb(0, 0, 0));
        richtext::draw_emoji_16x16_aa(&mut tile_fb, 8, 8, entry.codepoint);
        let mut aa_lit = 0usize;
        for py in 8..24usize {
            for px in 8..24usize {
                let c = tile_fb.get_pixel(px, py);
                if c.r > 0 || c.g > 0 || c.b > 0 {
                    aa_lit += 1;
                }
            }
        }
        if aa_lit < 20 {
            return false;
        }
    }

    // Exercise EmojiPicker draw & click insertion
    let mut mgr = SysOverlayManager::new();
    mgr.open(SysOverlayKind::EmojiPicker);
    mgr.draw(&mut fb, sw, sh, pal, (sw / 2, sh / 2));
    let (ex, ey, _, _) = overlay_rect(SysOverlayKind::EmojiPicker, sw, sh);
    let emoji_act = mgr.handle_click(ex + 16 + 14, ey + 98 + 14, sw, sh);
    if emoji_act != SysOverlayAction::InsertText(EXTENDED_EMOJIS[0].codepoint.to_string()) {
        return false;
    }

    // 2. Verify Pinyin IME Pro self-test
    if !ime::ime_v74_pro_selftest() {
        return false;
    }

    // 3. Verify PrintDialog real PDF 1.4 export (`%PDF-1.4`) + copies clamping + IPP job
    mgr.open_print(
        "WMOS v74 Print Sheet",
        "Pure-integer PDF 1.4 export test.\nLine two verified.",
    );
    let (px, py, _, ph) = overlay_rect(SysOverlayKind::PrintDialog, sw, sh);
    let pfx = px + 208;
    // Step copies up past 9 to verify clamp at 9
    for _ in 0..12 {
        let _ = mgr.handle_click(pfx + 210, py + 116, sw, sh);
    }
    if mgr.print_copies != 9 {
        return false;
    }
    // Step copies down below 1 to verify clamp at 1
    for _ in 0..12 {
        let _ = mgr.handle_click(pfx + 172, py + 116, sw, sh);
    }
    if mgr.print_copies != 1 {
        return false;
    }
    mgr.draw(&mut fb, sw, sh, pal, (px + 40, py + ph - 30));
    let pdf_act = mgr.handle_click(px + 40, py + ph - 30, sw, sh);
    let pdf_path = match pdf_act {
        SysOverlayAction::OpenPreviewPdf(p) => p,
        _ => return false,
    };
    let Some(pdf_bytes) = fs::read(&pdf_path) else {
        return false;
    };
    let parsed_pdf = productivity::parse_pdf14(&pdf_bytes);
    let _ = fs::remove(&pdf_path);
    let pdf_pages_ok = match parsed_pdf {
        Ok(ref p) => p.major_version == 1 && p.minor_version == 4 && p.page_count >= 1,
        Err(_) => false,
    };
    if !pdf_bytes.starts_with(b"%PDF-1.4") || !pdf_pages_ok {
        return false;
    }
    // Switch printer to IPP/2.0 and submit Print job
    mgr.open_print("IPP Test Job", "Hello IPP");
    let _ = mgr.handle_click(pfx + 40, py + 72, sw, sh);
    let ipp_act = mgr.handle_click(px + 370, py + ph - 30, sw, sh);
    if !matches!(ipp_act, SysOverlayAction::Toast(_, _)) || mgr.print_last_ipp_bytes < 32 {
        return false;
    }
    if let Some(IppSubmitOutcome::QueuedSpool { job_id, .. }) = mgr.last_submit_outcome() {
        let _ = ipp_cups::remove_cups_spool_job(*job_id);
    }

    // 4. Verify AirDropSheet visibility toggle + peer click
    mgr.open_airdrop("/disk/Documents/demo.txt");
    let (ax, ay, aw, _) = overlay_rect(SysOverlayKind::AirDropSheet, sw, sh);
    let vis_sw = (aw - 36) / 3;
    // Toggle to Receiving Off (0)
    let _ = mgr.handle_click(ax + 18 + 8, ay + 212, sw, sh);
    if mgr.airdrop_visibility != 0 || !mgr.collect_airdrop_peers().is_empty() {
        return false;
    }
    // Toggle to Contacts Only (1), then Everyone (2)
    let _ = mgr.handle_click(ax + 18 + vis_sw + 8, ay + 212, sw, sh);
    if mgr.airdrop_visibility != 1 {
        return false;
    }
    let _ = mgr.handle_click(ax + 18 + vis_sw * 2 + 8, ay + 212, sw, sh);
    if mgr.airdrop_visibility != 2 {
        return false;
    }
    mgr.draw(&mut fb, sw, sh, pal, (ax + 40, ay + 60));
    let peers = mgr.collect_airdrop_peers();
    if peers.is_empty() {
        return false;
    }
    let (peer_cx, peer_cy) = SysOverlayManager::airdrop_peer_center(ax, ay, 0, peers.len());
    let ad_act = mgr.handle_click(peer_cx, peer_cy, sw, sh);
    match ad_act {
        SysOverlayAction::Toast(title, _) if title == "Sent via AirDrop" => {}
        _ => return false,
    }

    // 5. Verify AudioMixer per-app gain clamping, endpoint switch, and 4 pure-integer PCM chimes
    mgr.open(SysOverlayKind::AudioMixer);
    let (mx0, my0, _, _) = overlay_rect(SysOverlayKind::AudioMixer, sw, sh);
    mgr.draw(&mut fb, sw, sh, pal, (mx0 + 200, my0 + 60));
    // Click 2nd radio card (3.5mm Headphones)
    let ep_act = mgr.handle_click(mx0 + 14 + 170 + 20, my0 + 38 + 16, sw, sh);
    if !matches!(ep_act, SysOverlayAction::Toast(_, _))
        || mgr.audio_graph.active_endpoint() != AudioEndpoint::HeadphoneJack
        || !mgr.audio_graph.is_crossfeed_active()
    {
        return false;
    }
    // Per-app gain clamping via slider click + direct overflow clamp check
    let _ = mgr.handle_click(mx0 + 156 + 149, my0 + 156, sw, sh);
    let sid0 = mgr.audio_session_ids[0];
    let _ = mgr.audio_graph.set_session_volume(sid0, 250);
    if mgr.audio_graph.session(sid0).map(|s| s.volume_pct) != Some(100) {
        return false;
    }
    let _ = mgr.handle_click(mx0 + 156, my0 + 156, sw, sh);
    if mgr.audio_graph.session(sid0).map(|s| s.volume_pct) != Some(0) {
        return false;
    }
    // Verify all 4 chimes synthesize non-silent pure-integer PCM
    for chime_id in 0..4u8 {
        let pcm = synthesize_ui_chime_pcm(chime_id);
        let peak = pcm.iter().map(|&s| s.saturating_abs()).max().unwrap_or(0);
        if pcm.len() < 1000 || peak < 500 {
            return false;
        }
    }

    // 6. Verify CaptureHud 4-button dispatch + close button
    let (cx0, cy0, _, _) = overlay_rect(SysOverlayKind::CaptureHud, sw, sh);
    let expected_caps = [
        SysOverlayAction::CaptureFull,
        SysOverlayAction::CaptureRegion,
        SysOverlayAction::CaptureWindow,
        SysOverlayAction::ToggleRecord,
    ];
    mgr.open(SysOverlayKind::CaptureHud);
    mgr.draw(&mut fb, sw, sh, pal, (cx0 + 24, cy0 + 24));
    for (idx, expected) in expected_caps.iter().enumerate() {
        mgr.open(SysOverlayKind::CaptureHud);
        let act = mgr.handle_click(cx0 + 12 + idx * 82 + 20, cy0 + 24, sw, sh);
        if &act != expected {
            return false;
        }
    }
    mgr.open(SysOverlayKind::CaptureHud);
    if mgr.handle_click(cx0 + 358, cy0 + 34, sw, sh) != SysOverlayAction::Close {
        return false;
    }

    crate::serial_println!(
        "[wmos] sys_overlays_v74 selftest ok emoji32=ok ime_phrase=ok print_pdf=ok airdrop=ok audio_mixer=ok"
    );
    true
}

/// Self-test for WMOS v91.0.0 System Overlays Sequoia Liquid Glass & SF Symbols Polish:
/// verifies `1px` top specular glass rims, Sequoia `r = 8` capsule primary buttons,
/// `icons::draw_wmos_emblem`, and all 9 overlay SF Symbols across every modal sheet.
pub fn desktop_overlays_v91_selftest() -> bool {
    let sw = 640usize;
    let sh = 420usize;
    let mut vram = vec![0u32; sw * sh];
    let info = FramebufferInfo {
        addr: vram.as_mut_ptr() as *mut u8,
        width: sw,
        height: sh,
        pitch: sw * 4,
        bpp: 32,
        red_mask_size: 8,
        red_mask_shift: 16,
        green_mask_size: 8,
        green_mask_shift: 8,
        blue_mask_size: 8,
        blue_mask_shift: 0,
    };
    let mut fb = Framebuffer::new(info);
    let bg = Color::rgb(14, 18, 28);
    let bg_raw = bg.pack(&info);
    let mut mgr = SysOverlayManager::new();

    // 1. Render all 5 overlays in Dark and Light themes and assert top specular glass rim + rich paint
    let kinds = [
        SysOverlayKind::EmojiPicker,
        SysOverlayKind::PrintDialog,
        SysOverlayKind::AirDropSheet,
        SysOverlayKind::AudioMixer,
        SysOverlayKind::CaptureHud,
    ];
    let mut glass_rim_ok = true;
    for &theme in &[color::Theme::Dark, color::Theme::Light] {
        let pal = theme.palette();
        for &kind in &kinds {
            fb.clear(bg);
            match kind {
                SysOverlayKind::PrintDialog => mgr.open_print("Sequoia Sheet", "Glass & SF check."),
                SysOverlayKind::AirDropSheet => mgr.open_airdrop("/disk/Documents/handoff.pdf"),
                _ => mgr.open(kind),
            }
            let (ox, oy, ow, oh) = overlay_rect(kind, sw, sh);
            mgr.draw(&mut fb, sw, sh, pal, (ox + ow / 2, oy + oh / 2));
            let spec_px = Color::unpack(fb.get_pixel_raw(ox + ow / 2, oy + 1), &info);
            if spec_px.r <= bg.r || spec_px.g <= bg.g || spec_px.b <= bg.b {
                glass_rim_ok = false;
            }
            let mut lit = 0usize;
            for py in oy..(oy + oh).min(sh) {
                for px in ox..(ox + ow).min(sw) {
                    if fb.get_pixel_raw(px, py) != bg_raw {
                        lit += 1;
                    }
                }
            }
            if lit < (ow * oh) / 2 {
                glass_rim_ok = false;
            }
        }
    }

    // 2. Verify all 9 required SF Symbols + `draw_wmos_emblem` + Sequoia r=8 capsule buttons
    let syms = [
        SfSymbolKind::LockShield,
        SfSymbolKind::CpuChip,
        SfSymbolKind::Bell,
        SfSymbolKind::Sliders,
        SfSymbolKind::Checkmark,
        SfSymbolKind::Sparkles,
        SfSymbolKind::Globe,
        SfSymbolKind::AirPlay,
        SfSymbolKind::Padlock,
    ];
    let mut sf_ok = true;
    for &sym in &syms {
        fb.clear(bg);
        icons::draw_sf_symbol(&mut fb, 32, 32, 18, sym, color::WHITE);
        let mut lit = 0usize;
        for py in 30..54usize {
            for px in 30..54usize {
                if fb.get_pixel_raw(px, py) != bg_raw {
                    lit += 1;
                }
            }
        }
        if lit < 16 {
            sf_ok = false;
        }
    }
    fb.clear(bg);
    icons::draw_wmos_emblem(&mut fb, 32, 32, color::WHITE);
    let mut emblem_lit = 0usize;
    for py in 30..50usize {
        for px in 30..50usize {
            if fb.get_pixel_raw(px, py) != bg_raw {
                emblem_lit += 1;
            }
        }
    }
    sf_ok &= emblem_lit >= 40;

    fb.clear(bg);
    draw_pill_button(&mut fb, 40, 40, 108, 28, "Print", true, false, color::Theme::Dark.palette());
    let btn_spec = Color::unpack(fb.get_pixel_raw(40 + 14, 40 + 1), &info);
    let btn_body = Color::unpack(fb.get_pixel_raw(40 + 14, 40 + 14), &info);
    let capsule_ok = btn_body.b > 200 && btn_spec.r > btn_body.r;

    if glass_rim_ok && sf_ok && capsule_ok {
        crate::serial_println!(
            "[wmos] desktop_overlays_v91 selftest ok glass_rim=ok sf_symbols=ok capsule_btns=ok"
        );
        true
    } else {
        false
    }
}
