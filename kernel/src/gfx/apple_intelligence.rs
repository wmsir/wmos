//! Apple Intelligence Writing Tools, Edge-Glow Siri, App Intents & Notification Summaries.
//!
//! Pure `#![no_std]` (`alloc`) integer-only module with zero floating-point arithmetic.

#![allow(dead_code)]

use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use crate::boot_info::FramebufferInfo;
use crate::drivers::coreaudio::{
    self, SystemSound,
};
use crate::drivers::tts;
use crate::gfx::a11y::{A11yNode, A11yRole, A11yTree};
use crate::gfx::color::Color;
use crate::gfx::fb::Framebuffer;
use crate::gfx::image_editor::{
    ToneCurvePreset, apply_tone_curve_rgba, build_tone_curve_lut, clean_up_inpaint_brush,
    compute_histogram_256,
};
use crate::gfx::player::{
    NowPlayingButton, NowPlayingInfo, NowPlayingPopoverState, render_now_playing_popover,
};
use crate::gfx::richtext::{FontWeight, RichDragKind, RichDragPayload};
use crate::gfx::ttf;
use crate::serial_println;
use crate::user::ai_multimodal::PhotoSemanticIndex;

// ============================================================================
// 1. System-Wide Writing Tools (`写作工具`)
// ============================================================================

/// All 8 Sequoia Apple Intelligence Writing Tools transformation modes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WritingToolMode {
    Proofread,
    Rewrite,
    Friendly,
    Professional,
    Concise,
    Summary,
    KeyPoints,
    Table,
}

impl WritingToolMode {
    pub const ALL: [Self; 8] = [
        Self::Proofread,
        Self::Rewrite,
        Self::Friendly,
        Self::Professional,
        Self::Concise,
        Self::Summary,
        Self::KeyPoints,
        Self::Table,
    ];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Proofread => "Proofread",
            Self::Rewrite => "Rewrite",
            Self::Friendly => "Friendly",
            Self::Professional => "Professional",
            Self::Concise => "Concise",
            Self::Summary => "Summary",
            Self::KeyPoints => "Key Points",
            Self::Table => "Table",
        }
    }

    pub const fn label_zh(self) -> &'static str {
        match self {
            Self::Proofread => "校对",
            Self::Rewrite => "重写",
            Self::Friendly => "友好",
            Self::Professional => "专业",
            Self::Concise => "简洁",
            Self::Summary => "摘要",
            Self::KeyPoints => "要点",
            Self::Table => "表格",
        }
    }
}

/// Collapses consecutive ASCII whitespace into single spaces and trims ends.
fn normalize_spaces(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut pending_space = false;
    for ch in s.trim().chars() {
        if ch.is_ascii_whitespace() {
            if !out.is_empty() {
                pending_space = true;
            }
        } else {
            if pending_space {
                out.push(' ');
                pending_space = false;
            }
            out.push(ch);
        }
    }
    out
}

/// Capitalizes the first ASCII letter of `s` and ensures terminal punctuation when non-empty.
fn polish_sentence(s: &str) -> String {
    let norm = normalize_spaces(s);
    if norm.is_empty() {
        return norm;
    }
    let mut out = String::with_capacity(norm.len() + 2);
    let mut cap_next = true;
    for ch in norm.chars() {
        if cap_next && ch.is_ascii_lowercase() {
            out.push((ch as u8 - 32) as char);
            cap_next = false;
        } else {
            out.push(ch);
            if ch.is_ascii_alphanumeric() {
                cap_next = false;
            } else if matches!(ch, '.' | '!' | '?') {
                cap_next = true;
            }
        }
    }
    if let Some(last) = out.chars().last() {
        if !matches!(last, '.' | '!' | '?' | '。' | '！' | '？') {
            out.push('.');
        }
    }
    out
}

/// Replaces case-insensitive ASCII whole-word matches using a deterministic dictionary.
fn replace_words(input: &str, dict: &[(&str, &str)]) -> String {
    let mut out = String::with_capacity(input.len() + 16);
    for (idx, word) in input.split(' ').enumerate() {
        if idx > 0 {
            out.push(' ');
        }
        let mut core_end = word.len();
        while core_end > 0 {
            let b = word.as_bytes()[core_end - 1];
            if matches!(b, b'.' | b',' | b'!' | b'?' | b';' | b':') {
                core_end -= 1;
            } else {
                break;
            }
        }
        let core = &word[..core_end];
        let punct = &word[core_end..];
        let lower = core.to_ascii_lowercase();
        let mut replaced: Option<&str> = None;
        for &(from, to) in dict {
            if lower == from {
                replaced = Some(to);
                break;
            }
        }
        if let Some(r) = replaced {
            if !r.is_empty() {
                out.push_str(r);
            }
            out.push_str(punct);
        } else {
            out.push_str(word);
        }
    }
    normalize_spaces(&out)
}

/// Splits text into clean non-empty sentence/clause fragments.
fn split_clauses(input: &str) -> Vec<String> {
    let mut parts = Vec::new();
    let mut cur = String::new();
    for ch in input.chars() {
        if matches!(ch, '.' | '!' | '?' | '\n' | ';' | '。' | '！' | '？') {
            let t = normalize_spaces(&cur);
            if !t.is_empty() {
                parts.push(t);
            }
            cur.clear();
        } else {
            cur.push(ch);
        }
    }
    let tail = normalize_spaces(&cur);
    if !tail.is_empty() {
        parts.push(tail);
    }
    if parts.is_empty() {
        let single = normalize_spaces(input);
        if !single.is_empty() {
            parts.push(single);
        }
    }
    parts
}

/// Applies one of the 8 local pure-integer Writing Tools transformations to `input`.
pub fn apply_writing_tool(input: &str, mode: WritingToolMode) -> String {
    let base = normalize_spaces(input);
    if base.is_empty() {
        return String::new();
    }

    match mode {
        WritingToolMode::Proofread => {
            const TYPOS: &[(&str, &str)] = &[
                ("teh", "the"),
                ("recieve", "receive"),
                ("seperate", "separate"),
                ("untill", "until"),
                ("adn", "and"),
                ("wiht", "with"),
                ("definately", "definitely"),
                ("occured", "occurred"),
                ("im", "I am"),
                ("i", "I"),
            ];
            polish_sentence(&replace_words(&base, TYPOS))
        }
        WritingToolMode::Rewrite => {
            let clauses = split_clauses(&base);
            if clauses.len() >= 2 {
                let mut out = String::new();
                for (i, c) in clauses.iter().enumerate() {
                    if i > 0 {
                        out.push(' ');
                    }
                    if i == 0 {
                        out.push_str(&format!("Clearly stated, {}", polish_sentence(c)));
                    } else {
                        out.push_str(&polish_sentence(c));
                    }
                }
                out
            } else {
                format!("In short, {}", polish_sentence(&base))
            }
        }
        WritingToolMode::Friendly => {
            const WARM: &[(&str, &str)] = &[
                ("hello", "Hi there"),
                ("cannot", "can't"),
                ("do not", "don't"),
            ];
            let body = polish_sentence(&replace_words(&base, WARM));
            if body.to_ascii_lowercase().starts_with("hi")
                || body.to_ascii_lowercase().starts_with("hey")
            {
                format!("{} Hope that helps!", body)
            } else {
                format!("Hi there! {} Happy to help anytime.", body)
            }
        }
        WritingToolMode::Professional => {
            const FORMAL: &[(&str, &str)] = &[
                ("hey", "Hello,"),
                ("hi", "Hello,"),
                ("thanks", "Thank you"),
                ("don't", "do not"),
                ("can't", "cannot"),
                ("won't", "will not"),
                ("it's", "it is"),
                ("gonna", "going to"),
                ("wanna", "want to"),
                ("asap", "as soon as possible"),
                ("fyi", "for your information"),
            ];
            polish_sentence(&replace_words(&base, FORMAL))
        }
        WritingToolMode::Concise => {
            const FILLERS: &[(&str, &str)] = &[
                ("very", ""),
                ("really", ""),
                ("just", ""),
                ("actually", ""),
                ("basically", ""),
                ("literally", ""),
                ("totally", ""),
            ];
            let stripped = replace_words(&base, FILLERS);
            let clauses = split_clauses(&stripped);
            if let Some(first) = clauses.first() {
                let words: Vec<&str> = first.split(' ').take(18).collect();
                polish_sentence(&words.join(" "))
            } else {
                polish_sentence(&stripped)
            }
        }
        WritingToolMode::Summary => {
            let clauses = split_clauses(&base);
            let lead = clauses.first().map(String::as_str).unwrap_or(&base);
            let words: Vec<&str> = lead.split(' ').take(16).collect();
            let mut summary = format!("Summary: {}", polish_sentence(&words.join(" ")));
            if clauses.len() > 1 {
                summary.push_str(&format!(" ({} points)", clauses.len()));
            }
            summary
        }
        WritingToolMode::KeyPoints => {
            let clauses = split_clauses(&base);
            let mut out = String::new();
            for (i, c) in clauses.iter().take(6).enumerate() {
                if i > 0 {
                    out.push('\n');
                }
                out.push_str("- ");
                out.push_str(&polish_sentence(c));
            }
            out
        }
        WritingToolMode::Table => {
            let clauses = split_clauses(&base);
            let mut out = String::from("| # | Key Point |\n|---|-----------|");
            for (i, c) in clauses.iter().take(6).enumerate() {
                out.push_str(&format!("\n| {} | {} |", i + 1, c));
            }
            out
        }
    }
}

/// Deterministic iridescent Sequoia pastel gradient color for perimeter phase `t` (`0..=255`).
#[inline]
fn siri_pastel_color(t: u8) -> Color {
    const STOPS: [Color; 5] = [
        Color::rgb(64, 212, 255),  // Cyan
        Color::rgb(112, 118, 255), // Indigo
        Color::rgb(232, 92, 248),  // Magenta
        Color::rgb(255, 118, 146), // Coral
        Color::rgb(255, 206, 98),  // Warm Gold
    ];
    let pos = (t as usize) * STOPS.len();
    let idx = (pos / 256) % STOPS.len();
    let next = (idx + 1) % STOPS.len();
    let frac = (pos % 256) as u8;
    STOPS[idx].lerp(STOPS[next], frac)
}

/// Renders the frosted iridescent Writing Tools popover onto `fb`.
/// Returns the clamped popover bounding rectangle `(x, y, w, h)`.
pub fn render_writing_tools_popover(
    fb: &mut Framebuffer,
    x: usize,
    y: usize,
    active_mode: WritingToolMode,
    preview: &str,
    dark: bool,
) -> (usize, usize, usize, usize) {
    let fw = fb.width();
    let fh = fb.height();
    let pw = 296usize.min(fw.saturating_sub(8));
    let ph = 186usize.min(fh.saturating_sub(8));
    let px = x.min(fw.saturating_sub(pw.saturating_add(4)));
    let py = y.min(fh.saturating_sub(ph.saturating_add(4)));

    let (bg, alpha, fg, sub, chip_bg) = if dark {
        (
            Color::rgb(28, 30, 46),
            228u8,
            Color::rgb(245, 248, 255),
            Color::rgb(176, 184, 210),
            Color::rgb(46, 50, 74),
        )
    } else {
        (
            Color::rgb(246, 248, 255),
            234u8,
            Color::rgb(24, 28, 40),
            Color::rgb(96, 104, 128),
            Color::rgb(228, 234, 248),
        )
    };

    fb.draw_soft_shadow(px, py, pw, ph, 14, 8, 4, if dark { 112 } else { 64 });
    fb.fill_rounded_rect_alpha(px, py, pw, ph, 14, bg, alpha);

    // Subtle iridescent rim along top & bottom edges.
    for dx in 12..pw.saturating_sub(12) {
        let t = ((dx * 255) / pw.max(1)) as u8;
        let col = siri_pastel_color(t);
        fb.blend_pixel(px + dx, py, col, 215);
        fb.blend_pixel(px + dx, py + 1, col, 140);
        fb.blend_pixel(px + dx, py + ph.saturating_sub(1), col, 170);
    }
    fb.draw_rounded_rect_outline_alpha(px, py, pw, ph, 14, Color::rgb(186, 152, 255), 160);

    // Header title with Apple Intelligence spark accent.
    fb.draw_circle_aa_alpha((px + 18) as isize * 2, (py + 16) as isize * 2, 7, siri_pastel_color(120), 235);
    fb.draw_circle_aa_alpha((px + 18) as isize * 2, (py + 16) as isize * 2, 3, Color::rgb(255, 255, 255), 240);
    let _ = ttf::draw_str_weighted(
        fb,
        px + 30,
        py + 9,
        "Writing Tools",
        13,
        FontWeight::Semibold,
        fg,
        pw.saturating_sub(42),
    );

    // 2x4 grid of mode chips.
    let cols = 4usize;
    let gap = 6usize;
    let inner_w = pw.saturating_sub(24);
    let chip_w = (inner_w.saturating_sub(gap * (cols - 1))) / cols;
    let chip_h = 24usize;
    for (i, &mode) in WritingToolMode::ALL.iter().enumerate() {
        let row = i / cols;
        let col = i % cols;
        let cx = px + 12 + col * (chip_w + gap);
        let cy = py + 32 + row * (chip_h + 6);
        let active = mode == active_mode;
        let fill = if active { siri_pastel_color((i as u8) * 32 + 40) } else { chip_bg };
        fb.fill_rounded_rect_alpha(cx, cy, chip_w, chip_h, 6, fill, if active { 235 } else { 215 });
        let txt_col = if active { Color::rgb(18, 22, 34) } else { fg };
        let _ = ttf::draw_str(fb, cx + 6, cy + 6, mode.label(), 9, txt_col, chip_w.saturating_sub(10));
    }

    // Output preview pane.
    let pv_x = px + 12;
    let pv_y = py + 96;
    let pv_w = inner_w;
    let pv_h = ph.saturating_sub(108);
    fb.fill_rounded_rect_alpha(pv_x, pv_y, pv_w, pv_h, 8, chip_bg, 185);
    let preview_str = if preview.is_empty() {
        "Select text to proofread, rewrite, or summarize."
    } else {
        preview
    };
    let mut line_y = pv_y + 8;
    for line in preview_str.split('\n').take(4) {
        if line_y + 12 > pv_y + pv_h {
            break;
        }
        let _ = ttf::draw_str(fb, pv_x + 8, line_y, line, 10, if preview.is_empty() { sub } else { fg }, pv_w.saturating_sub(16));
        line_y += 15;
    }

    (px, py, pw, ph)
}

// ============================================================================
// 2. 4-Edge Multi-Stop Pastel Siri Screen-Glow Renderer (`流光 Siri`)
// ============================================================================

/// Configuration for the animated 4-edge Apple Intelligence Siri screen glow border.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EdgeGlowConfig {
    pub thickness: usize,
    pub phase: u32,
    pub intensity_alpha: u8,
}

impl EdgeGlowConfig {
    pub const fn default_glow(phase: u32) -> Self {
        Self {
            thickness: 6,
            phase,
            intensity_alpha: 196,
        }
    }
}

/// Renders a 4-edge multi-stop pastel Siri glow border onto `fb` using pure integer math.
/// Inward falloff preserves interior screen contents untouched.
pub fn render_siri_edge_glow(fb: &mut Framebuffer, config: EdgeGlowConfig) {
    let w = fb.width();
    let h = fb.height();
    if w == 0 || h == 0 || config.intensity_alpha == 0 {
        return;
    }
    let thick = config.thickness.clamp(1, (w.min(h) / 4).max(1));
    let phase = (config.phase & 0xFF) as u8;
    let base_a = config.intensity_alpha as u32;

    // Precompute pure-integer quadratic alpha decay per inset ring.
    for d in 0..thick {
        let inv = (thick - d) as u32;
        let ring_a = ((base_a * inv * inv) / ((thick as u32) * (thick as u32))).min(255) as u8;
        if ring_a == 0 {
            continue;
        }

        // Top & bottom edges
        for x in d..w.saturating_sub(d) {
            let t_top = (((x * 255) / w.max(1)) as u8).wrapping_add(phase);
            let t_bot = (((x * 255) / w.max(1)) as u8).wrapping_add(phase).wrapping_add(128);
            fb.blend_pixel(x, d, siri_pastel_color(t_top), ring_a);
            fb.blend_pixel(x, h - 1 - d, siri_pastel_color(t_bot), ring_a);
        }

        // Left & right edges (skip corners already blended)
        let y_start = d + 1;
        let y_end = h.saturating_sub(d + 1);
        for y in y_start..y_end {
            let t_left = (((y * 255) / h.max(1)) as u8).wrapping_add(phase).wrapping_add(192);
            let t_right = (((y * 255) / h.max(1)) as u8).wrapping_add(phase).wrapping_add(64);
            fb.blend_pixel(d, y, siri_pastel_color(t_left), ring_a);
            fb.blend_pixel(w - 1 - d, y, siri_pastel_color(t_right), ring_a);
        }
    }
}

// ============================================================================
// 3. Cross-App Compound App Intents Router
// ============================================================================

/// Individual typed action inside a chained [`AppIntentPlan`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AppIntentAction {
    SummarizeActivePage,
    CreateNote { title: String, body: String },
    CreateReminder { text: String, due_hint: String },
    SearchPhotos { query: String },
    OpenApp { name: String },
    SpeakSummary { text: String },
    ToggleFocus { name: String },
}

/// Resolved multi-step intent plan linking active `a11y` window context to chained actions.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AppIntentPlan {
    pub context_summary: String,
    pub actions: Vec<AppIntentAction>,
    pub spoken_cue: String,
}

/// Parses a compound natural-language command into chained cross-app [`AppIntentAction`] steps
/// enriched with the active window/focus context from `a11y_tree`.
pub fn plan_compound_intent(command: &str, a11y_tree: &A11yTree) -> AppIntentPlan {
    let context_summary = if let Some(focused) = a11y_tree.focused() {
        focused.format_announcement()
    } else if let Some(win) = a11y_tree.nodes().iter().find(|n| n.role == A11yRole::Window) {
        win.format_announcement()
    } else {
        String::from("Desktop")
    };

    let mut normalized = command.replace("->", "|").replace("and then", "|").replace("然后", "|");
    normalized = normalized.replace(" then ", "|").replace(',', "|");

    let mut actions = Vec::new();
    let mut last_summary = format!("Context: {}", context_summary);

    for raw_step in normalized.split('|') {
        let step = normalize_spaces(raw_step);
        if step.is_empty() {
            continue;
        }
        let low = step.to_ascii_lowercase();
        if low.contains("summarize") || low.contains("summary") || step.contains("摘要") || step.contains("总结") {
            actions.push(AppIntentAction::SummarizeActivePage);
            last_summary = apply_writing_tool(&context_summary, WritingToolMode::Summary);
        } else if low.contains("note") || step.contains("备忘") || step.contains("笔记") {
            actions.push(AppIntentAction::CreateNote {
                title: String::from("AI Note"),
                body: last_summary.clone(),
            });
        } else if low.contains("remind") || step.contains("提醒") {
            let due = if low.contains("tomorrow") {
                "tomorrow"
            } else if low.contains("tonight") {
                "tonight"
            } else {
                "today"
            };
            actions.push(AppIntentAction::CreateReminder {
                text: last_summary.clone(),
                due_hint: String::from(due),
            });
        } else if low.contains("photo") || low.contains("ocean") || low.contains("sunset") || step.contains("照片") {
            let q = if low.contains("ocean") {
                "ocean"
            } else if low.contains("sunset") {
                "sunset"
            } else if low.contains("night") {
                "night"
            } else {
                "2026"
            };
            actions.push(AppIntentAction::SearchPhotos {
                query: String::from(q),
            });
        } else if low.contains("speak") || low.contains("read") || step.contains("朗读") {
            actions.push(AppIntentAction::SpeakSummary {
                text: last_summary.clone(),
            });
        } else if low.contains("focus") || low.contains("dnd") || step.contains("专注") {
            let mode = if low.contains("sleep") {
                "Sleep"
            } else if low.contains("work") {
                "Work"
            } else {
                "DoNotDisturb"
            };
            actions.push(AppIntentAction::ToggleFocus {
                name: String::from(mode),
            });
        } else if low.starts_with("open ") {
            let app = step[5..].trim();
            if !app.is_empty() {
                actions.push(AppIntentAction::OpenApp {
                    name: String::from(app),
                });
            }
        }
    }

    let spoken_cue = if actions.is_empty() {
        format!("Ready for {}", context_summary)
    } else {
        format!("Running {} actions", actions.len())
    };

    AppIntentPlan {
        context_summary,
        actions,
        spoken_cue,
    }
}

/// Optional offline VoiceOver TTS cue hook synthesizing `plan.spoken_cue` via `drivers::tts`.
pub fn speak_intent_cue(plan: &AppIntentPlan, sample_rate_hz: u32) -> Vec<i16> {
    if plan.spoken_cue.is_empty() {
        return Vec::new();
    }
    tts::synthesize_speech_pcm(&plan.spoken_cue, sample_rate_hz, 120)
}

// ============================================================================
// 4. Stacked Priority Notification Summaries & Focus Urgency Filter
// ============================================================================

/// Urgency tier for incoming desktop notifications.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum NotificationUrgency {
    Low,
    Standard,
    TimeSensitive,
    Critical,
}

/// Focus-mode filter policy controlling which notifications surface immediately.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FocusFilterMode {
    Off,
    Work,
    Sleep,
    DoNotDisturb,
}

/// Single notification record inside a stacked notification group.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NotificationItem {
    pub id: u32,
    pub app: String,
    pub title: String,
    pub body: String,
    pub urgency: NotificationUrgency,
    pub work_related: bool,
}

/// Compact Apple Intelligence digest summarizing a stack of notifications.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PriorityNotificationSummary {
    pub app: String,
    pub count: usize,
    pub max_urgency: NotificationUrgency,
    pub headline: String,
    pub one_line: String,
    pub suppressed_count: usize,
}

/// Filters notifications according to `focus`, returning `(visible, suppressed_count)`.
pub fn filter_notifications_for_focus(
    items: &[NotificationItem],
    focus: FocusFilterMode,
) -> (Vec<&NotificationItem>, usize) {
    let mut visible = Vec::new();
    let mut suppressed = 0usize;
    for item in items {
        let allow = match focus {
            FocusFilterMode::Off => true,
            FocusFilterMode::Work => item.work_related || item.urgency >= NotificationUrgency::TimeSensitive,
            FocusFilterMode::Sleep => item.urgency >= NotificationUrgency::TimeSensitive,
            FocusFilterMode::DoNotDisturb => item.urgency == NotificationUrgency::Critical,
        };
        if allow {
            visible.push(item);
        } else {
            suppressed += 1;
        }
    }
    (visible, suppressed)
}

/// Reduces a stack of notifications into a crisp one-line Priority Summary respecting Focus mode.
pub fn summarize_notification_stack(
    items: &[NotificationItem],
    focus: FocusFilterMode,
) -> PriorityNotificationSummary {
    let (mut visible, suppressed_count) = filter_notifications_for_focus(items, focus);
    if visible.is_empty() {
        return PriorityNotificationSummary {
            app: String::from("System"),
            count: 0,
            max_urgency: NotificationUrgency::Low,
            headline: String::from("All quiet"),
            one_line: if suppressed_count > 0 {
                format!("{} silenced by Focus", suppressed_count)
            } else {
                String::from("No notifications")
            },
            suppressed_count,
        };
    }

    // Prioritize highest urgency first, preserving original order on ties.
    visible.sort_by(|a, b| b.urgency.cmp(&a.urgency).then_with(|| a.id.cmp(&b.id)));
    let top = visible[0];
    let max_urgency = top.urgency;
    let app = top.app.clone();
    let mut one_line = format!("{} ({}): {}", app, visible.len(), top.title);
    if visible.len() >= 2 {
        one_line.push_str(&format!(", {}", visible[1].title));
    }
    if visible.len() >= 3 {
        one_line.push_str(&format!(", +{} more", visible.len() - 2));
    }
    PriorityNotificationSummary {
        app,
        count: visible.len(),
        max_urgency,
        headline: top.title.clone(),
        one_line,
        suppressed_count,
    }
}

// ============================================================================
// 5. Integrated v92.0.0 Selftest Suite
// ============================================================================

/// Creates a cleared offscreen 32-bit `Framebuffer` backed by heap memory for safe pixel tests.
fn make_offscreen_fb(w: usize, h: usize, clear_col: Color) -> (Vec<u32>, Framebuffer) {
    let mut vram = vec![0u32; w * h];
    let info = FramebufferInfo {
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
    let mut fb = Framebuffer::new(info);
    fb.clear(clear_col);
    (vram, fb)
}

/// Counts pixels in `[x..x+w, y..y+h)` that differ from `bg`.
fn count_non_bg(fb: &Framebuffer, x: usize, y: usize, w: usize, h: usize, bg: Color) -> usize {
    let mut diff = 0usize;
    let x1 = x.saturating_add(w).min(fb.width());
    let y1 = y.saturating_add(h).min(fb.height());
    for py in y..y1 {
        for px in x..x1 {
            if fb.get_pixel(px, py) != bg {
                diff += 1;
            }
        }
    }
    diff
}

/// Self-test covering Apple Intelligence Writing Tools, Edge-Glow Siri, App Intents,
/// Priority Notification Summaries, Photos Semantic Search + Clean Up Brush + Histogram256,
/// CoreText Color Emoji + FontWeight + RichDragPayload, CoreAudio System Sounds, and
/// Menu Bar Now Playing mini-popover.
pub fn apple_intel_emoji_audio_v92_selftest() -> bool {
    let bg = Color::rgb(18, 22, 30);

    // 1. Writing Tools: all 8 modes produce valid outputs + popover renders cleanly.
    let sample = "hey thanks for teh update. we can't wait untill tomorrow adn it's very good";
    for &mode in &WritingToolMode::ALL {
        let out = apply_writing_tool(sample, mode);
        if out.is_empty() {
            return false;
        }
    }
    let proof = apply_writing_tool("teh recieve untill adn", WritingToolMode::Proofread);
    let proof_low = proof.to_ascii_lowercase();
    if !proof_low.contains("the") || !proof_low.contains("receive") || !proof_low.contains("until") || !proof_low.contains("and") {
        serial_println!("[wmos] apple_intel_emoji_audio_v92 fail: proofread='{}'", proof);
        return false;
    }
    let prof = apply_writing_tool("don't wanna wait", WritingToolMode::Professional);
    let prof_low = prof.to_ascii_lowercase();
    if !prof_low.contains("do not") || !prof_low.contains("want to") {
        serial_println!("[wmos] apple_intel_emoji_audio_v92 fail: professional='{}'", prof);
        return false;
    }
    let table = apply_writing_tool("First item. Second item.", WritingToolMode::Table);
    if !table.contains("| 1 |") || !table.contains("| 2 |") {
        serial_println!("[wmos] apple_intel_emoji_audio_v92 fail: table='{}'", table);
        return false;
    }
    {
        let (_vram, mut fb) = make_offscreen_fb(320, 220, bg);
        let (_px, _py, pw, ph) =
            render_writing_tools_popover(&mut fb, 8, 8, WritingToolMode::Proofread, &proof, true);
        if pw == 0 || ph == 0 || count_non_bg(&fb, 8, 8, pw, ph, bg) < 500 {
            serial_println!("[wmos] apple_intel_emoji_audio_v92 fail: popover pw={} ph={}", pw, ph);
            return false;
        }
    }

    // 2. Edge-Glow Siri: all 4 edges painted, center interior pixel untouched.
    {
        let (_vram, mut fb) = make_offscreen_fb(128, 96, bg);
        render_siri_edge_glow(
            &mut fb,
            EdgeGlowConfig {
                thickness: 5,
                phase: 37,
                intensity_alpha: 210,
            },
        );
        if fb.get_pixel(64, 0) == bg
            || fb.get_pixel(64, 95) == bg
            || fb.get_pixel(0, 48) == bg
            || fb.get_pixel(127, 48) == bg
            || fb.get_pixel(64, 48) != bg
        {
            return false;
        }
    }

    // 3. Compound AppIntent parsing with active A11yTree context.
    let mut tree = A11yTree::new();
    let _ = tree.add_node(A11yNode {
        id: 0,
        role: A11yRole::Window,
        label: String::from("Safari"),
        value: String::from("WMOS Release Notes"),
        x: 0,
        y: 0,
        w: 800,
        h: 600,
        focused: false,
        enabled: true,
    });
    let focus_id = tree.add_node(A11yNode {
        id: 0,
        role: A11yRole::TextField,
        label: String::from("Article"),
        value: String::from("Apple Intelligence overview"),
        x: 20,
        y: 60,
        w: 400,
        h: 32,
        focused: true,
        enabled: true,
    });
    let _ = tree.set_focus(focus_id);
    let plan = plan_compound_intent("summarize page -> note -> reminder tomorrow", &tree);
    if plan.actions.len() != 3 || plan.spoken_cue.is_empty() {
        return false;
    }
    if !matches!(plan.actions[0], AppIntentAction::SummarizeActivePage)
        || !matches!(plan.actions[1], AppIntentAction::CreateNote { .. })
        || !matches!(plan.actions[2], AppIntentAction::CreateReminder { .. })
    {
        return false;
    }
    let cue_pcm = speak_intent_cue(&AppIntentPlan {
        context_summary: plan.context_summary.clone(),
        actions: Vec::new(),
        spoken_cue: String::from("ok"),
    }, 8_000);
    if cue_pcm.is_empty() {
        return false;
    }

    // 4. Priority Notification summaries & Focus urgency filtering.
    let stack = [
        NotificationItem {
            id: 1,
            app: String::from("Messages"),
            title: String::from("Dinner plans"),
            body: String::from("See you at 7pm"),
            urgency: NotificationUrgency::Standard,
            work_related: false,
        },
        NotificationItem {
            id: 2,
            app: String::from("Mail"),
            title: String::from("Build green"),
            body: String::from("CI passed"),
            urgency: NotificationUrgency::Standard,
            work_related: true,
        },
        NotificationItem {
            id: 3,
            app: String::from("Calendar"),
            title: String::from("Standup now"),
            body: String::from("Starts in 5 min"),
            urgency: NotificationUrgency::TimeSensitive,
            work_related: true,
        },
        NotificationItem {
            id: 4,
            app: String::from("Security"),
            title: String::from("Disk alert"),
            body: String::from("Low space"),
            urgency: NotificationUrgency::Critical,
            work_related: true,
        },
    ];
    let sum_all = summarize_notification_stack(&stack, FocusFilterMode::Off);
    let sum_work = summarize_notification_stack(&stack, FocusFilterMode::Work);
    let sum_sleep = summarize_notification_stack(&stack, FocusFilterMode::Sleep);
    let sum_dnd = summarize_notification_stack(&stack, FocusFilterMode::DoNotDisturb);
    if sum_all.count != 4
        || !sum_all.one_line.contains("+2 more")
        || sum_work.count != 3
        || sum_work.suppressed_count != 1
        || sum_sleep.count != 2
        || sum_dnd.count != 1
        || sum_dnd.max_urgency != NotificationUrgency::Critical
    {
        return false;
    }

    // 5. Photos Semantic Search, Memories slideshow, Clean Up brush, Histogram256 & Tone Curve.
    let mut photos = PhotoSemanticIndex::new();
    photos.add_photo(1, "/home/wmos/Pictures/ocean.jpg", "Pacific Coast", "2026-06-14", (24, 108, 220), &["beach"]);
    photos.add_photo(2, "/home/wmos/Pictures/sunset.jpg", "Golden Hour", "2026-07-01", (236, 128, 48), &["dusk"]);
    photos.add_photo(3, "/home/wmos/Pictures/night.jpg", "Midnight Stars", "2025-12-22", (18, 22, 34), &["sky"]);
    if photos.search("ocean", 4).first().map(|h| h.id) != Some(1)
        || photos.search("sunset", 4).first().map(|h| h.id) != Some(2)
        || photos.search("night", 4).first().map(|h| h.id) != Some(3)
        || photos.search("2026", 4).len() != 2
    {
        return false;
    }
    let mem = photos.build_memories_slideshow("Summer 2026", "2026", 3_000);
    if mem.photo_ids.len() != 2 || mem.total_duration_ms != 6_000 {
        return false;
    }

    let img_w = 16usize;
    let img_h = 16usize;
    let mut rgba = vec![0u8; img_w * img_h * 4];
    for i in 0..(img_w * img_h) {
        rgba[i * 4] = 40;
        rgba[i * 4 + 1] = 100;
        rgba[i * 4 + 2] = 180;
        rgba[i * 4 + 3] = 255;
    }
    // Paint a bright blemish spot at center (8, 8).
    let b_off = (8 * img_w + 8) * 4;
    rgba[b_off] = 255;
    rgba[b_off + 1] = 255;
    rgba[b_off + 2] = 255;
    let hist = compute_histogram_256(&rgba, img_w, img_h);
    let r_sum: u32 = hist.r.iter().sum();
    let g_sum: u32 = hist.g.iter().sum();
    let b_sum: u32 = hist.b.iter().sum();
    let y_sum: u32 = hist.luma.iter().sum();
    if hist.total_pixels != (img_w * img_h) as u32
        || r_sum != hist.total_pixels
        || g_sum != hist.total_pixels
        || b_sum != hist.total_pixels
        || y_sum != hist.total_pixels
    {
        return false;
    }
    let clean = clean_up_inpaint_brush(&mut rgba, img_w, img_h, 8, 8, 2, 4);
    if clean.pixels_inpainted == 0 || rgba[b_off].abs_diff(40) > 12 || rgba[b_off + 3] != 255 {
        return false;
    }
    let lut = build_tone_curve_lut(ToneCurvePreset::ShadowLift, &hist);
    let before_r = rgba[0];
    apply_tone_curve_rgba(&mut rgba, img_w, img_h, &lut);
    if rgba[0] < before_r || rgba[3] != 255 {
        return false;
    }

    // 6. CoreText Color Emoji renderer: multi-color non-tofu verification across key emojis.
    const TEST_EMOJIS: [char; 13] = [
        '\u{1F680}', '\u{2728}', '\u{1F525}', '\u{2764}', '\u{1F310}',
        '\u{1F4F8}', '\u{1F9E0}', '\u{1F34E}', '\u{2B50}', '\u{1F4AC}',
        '\u{1F50D}', '\u{2705}', '\u{26A0}',
    ];
    {
        let (_vram, mut fb) = make_offscreen_fb(240, 48, bg);
        for (i, &em) in TEST_EMOJIS.iter().enumerate() {
            if !ttf::is_supported_emoji(em) {
                return false;
            }
            let ex = 4 + i * 18;
            if !ttf::draw_color_emoji(&mut fb, ex, 8, 16, em) {
                return false;
            }
            let mut distinct = Vec::new();
            for py in 8..24 {
                for px in ex..(ex + 16) {
                    let c = fb.get_pixel(px, py);
                    if c != bg {
                        let key = ((c.r as u32) << 16) | ((c.g as u32) << 8) | (c.b as u32);
                        if !distinct.contains(&key) {
                            distinct.push(key);
                        }
                    }
                }
            }
            if distinct.len() < 3 {
                serial_println!(
                    "[wmos] apple_intel_emoji_audio_v92 fail: emoji U+{:04X} distinct={}",
                    em as u32,
                    distinct.len()
                );
                return false;
            }
        }
    }

    // 7. Multi-weight FontWeight & RichDragPayload.
    if FontWeight::Regular.to_css_weight() != 400
        || FontWeight::Medium.to_css_weight() != 500
        || FontWeight::Semibold.to_css_weight() != 600
        || FontWeight::Bold.to_css_weight() != 700
        || FontWeight::Bold.alpha_boost_q8() <= FontWeight::Regular.alpha_boost_q8()
    {
        return false;
    }
    let p_txt = RichDragPayload::from_text(1, 10, "Hello Sequoia");
    let p_img = RichDragPayload::from_image_rgba(2, 10, "thumb.png", 2, 2, vec![255u8; 16]);
    let p_uri = RichDragPayload::from_file_uri(3, 10, "file:///home/wmos/doc.md");
    if p_txt.mime_type() != "text/plain"
        || p_img.mime_type() != "image/rgba"
        || p_uri.mime_type() != "text/uri-list"
        || !matches!(p_uri.kind, RichDragKind::FileUri(_))
        || p_img.to_drag_payload().data.len() != 24
        || p_txt.preview_summary().is_empty()
    {
        return false;
    }

    // 8. CoreAudio System Sound Effects: non-silent bounded PCM for all 6 cues + mute toggle.
    let saved_mute = coreaudio::are_system_sounds_muted();
    for &cue in &SystemSound::ALL {
        let pcm = coreaudio::synthesize_system_sound(cue, 16_000);
        if pcm.is_empty() {
            coreaudio::set_system_sounds_muted(saved_mute);
            return false;
        }
        let mut peak: i32 = 0;
        for &s in &pcm {
            let mag = (s as i32).abs();
            if mag > 32_767 {
                coreaudio::set_system_sounds_muted(saved_mute);
                return false;
            }
            if mag > peak {
                peak = mag;
            }
        }
        if peak < 200 {
            serial_println!("[wmos] apple_intel_emoji_audio_v92 fail: coreaudio peak={}", peak);
            coreaudio::set_system_sounds_muted(saved_mute);
            return false;
        }
    }
    coreaudio::set_system_sounds_muted(true);
    let muted_res = coreaudio::submit_system_sound(SystemSound::VolumeTick, 16_000, 80);
    coreaudio::set_system_sounds_muted(saved_mute);
    if muted_res != 0 {
        return false;
    }

    // 9. Menu Bar Now Playing mini-popover render + hit-testing.
    {
        let (_vram, mut fb) = make_offscreen_fb(320, 200, bg);
        let np_info = NowPlayingInfo {
            active: true,
            playing: true,
            title: String::from("Sequoia Nocturne"),
            subtitle: String::from("WMOS Audio"),
            progress_pct: 42,
        };
        let state = NowPlayingPopoverState::from_info(&np_info, "Floating through midnight sky", 12, true);
        let layout = render_now_playing_popover(&mut fb, 16, 16, &state);
        if count_non_bg(&fb, layout.x, layout.y, layout.w, layout.h, bg) < 1000 {
            serial_println!("[wmos] apple_intel_emoji_audio_v92 fail: now_playing pixels");
            return false;
        }
        if layout.hit_test(layout.play_btn.0 + 4, layout.play_btn.1 + 4) != Some(NowPlayingButton::PlayPause)
            || layout.hit_test(layout.prev_btn.0 + 4, layout.prev_btn.1 + 4) != Some(NowPlayingButton::Prev)
            || layout.hit_test(layout.next_btn.0 + 4, layout.next_btn.1 + 4) != Some(NowPlayingButton::Next)
        {
            serial_println!("[wmos] apple_intel_emoji_audio_v92 fail: now_playing hit_test");
            return false;
        }
    }

    serial_println!(
        "[wmos] apple_intel_emoji_audio_v92 selftest ok writing_tools=8 edge_glow=ok intents=ok notify=ok photos=ok emoji=13 coreaudio=6 now_playing=ok"
    );
    true
}
