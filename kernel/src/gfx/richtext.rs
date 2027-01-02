//! Pure-Rust `#![no_std]` Zero-Float International Rich Text Shaper, 32-Emoji 16x16 Color Atlas,
//! Variable Font Weight Synthesis, Cross-Window Drag & Drop, and 20-Slot Clipboard History (`gfx/richtext.rs`).
//!
//! Provides:
//! - Unicode BiDi direction detection and visual run reordering (Latin, CJK, Arabic/Hebrew RTL `0x0590..=0x06FF`)
//! - Typographic kerning pairs (`AV`, `To`, `Wa`, etc.) and Latin ligature folding (`fi`, `fl`, `ffi`, `ffl`)
//! - Variable font weight advance scaling (`300..=900`) and 8-bit -> 16-bit bitmap stroke thinning/bolding
//! - Built-in 16x16 ARGB color emoji bitmap/palette atlas & pure-integer SDF AA renderer for 32 emojis
//! - Cross-window Drag & Drop session state machine (`DragDropManager`)
//! - 20-slot deduplicating, pin-preserving clipboard history ring (`ClipboardHistory`)

#![allow(dead_code)]

use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use crate::gfx::color::Color;
use crate::gfx::fb::Framebuffer;
use crate::serial_println;

/// Side length in pixels of every built-in color emoji tile.
pub const EMOJI_SIZE: usize = 16;

/// Maximum number of retained entries in [`ClipboardHistory`].
pub const MAX_CLIPBOARD_HISTORY: usize = 20;

/// Minimum supported CSS-style font weight (Light).
pub const MIN_FONT_WEIGHT: u16 = 300;
/// Default Regular font weight.
pub const REGULAR_FONT_WEIGHT: u16 = 400;
/// Maximum supported CSS-style font weight (Black).
pub const MAX_FONT_WEIGHT: u16 = 900;

/// The original 8 iconic Unicode scalar values kept for backward compatibility.
///
/// Note: `⚙️` (`U+2699 U+FE0F`) and `⚠️` (`U+26A0 U+FE0F`) match on their base scalar values
/// `'\u{2699}'` and `'\u{26A0}'`; [`shape_text`] automatically consumes trailing variation
/// selectors (`U+FE0F` / `U+FE0E`).
pub const SUPPORTED_EMOJIS: [char; 8] = [
    '\u{1F600}', // 😀 Grinning Face
    '\u{1F680}', // 🚀 Rocket
    '\u{1F512}', // 🔒 Locked
    '\u{1F4C1}', // 📁 File Folder
    '\u{1F3B5}', // 🎵 Musical Note
    '\u{2699}',  // ⚙️ Gear
    '\u{2705}',  // ✅ Check Mark Button
    '\u{26A0}',  // ⚠️ Warning
];

/// Metadata entry for the built-in 32-emoji pure-integer color atlas.
///
/// Category indices:
/// - `0`: Smileys (`表情`)
/// - `1`: Gestures & People (`手势`)
/// - `2`: Objects & Tech (`物体`)
/// - `3`: Symbols & Nature (`符号`)
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EmojiEntry {
    pub codepoint: char,
    pub name: &'static str,
    pub keywords: &'static str,
    pub category: u8,
}

/// Complete 32-emoji pure-integer color atlas organized into 4 categories (8 entries each).
pub const EXTENDED_EMOJIS: [EmojiEntry; 32] = [
    // Category 0: Smileys
    EmojiEntry { codepoint: '\u{1F600}', name: "Grinning Face",   keywords: "grin smile happy joy face 笑 开心",       category: 0 },
    EmojiEntry { codepoint: '\u{1F602}', name: "Tears of Joy",    keywords: "laugh lol joy cry funny 笑哭 哈哈",       category: 0 },
    EmojiEntry { codepoint: '\u{1F60D}', name: "Heart Eyes",      keywords: "love heart crush adore 喜欢 爱心",        category: 0 },
    EmojiEntry { codepoint: '\u{1F60E}', name: "Sunglasses",      keywords: "cool shades sun awesome 酷 墨镜",         category: 0 },
    EmojiEntry { codepoint: '\u{1F914}', name: "Thinking Face",   keywords: "think hmm wonder idea 思考 想",           category: 0 },
    EmojiEntry { codepoint: '\u{1F973}', name: "Partying Face",   keywords: "party celebrate birthday hat 派对 庆祝",  category: 0 },
    EmojiEntry { codepoint: '\u{1F622}', name: "Crying Face",     keywords: "cry sad tear sorry 哭 难过",              category: 0 },
    EmojiEntry { codepoint: '\u{1F621}', name: "Pouting Face",    keywords: "angry mad rage furious 生气 愤怒",        category: 0 },
    // Category 1: Gestures & People
    EmojiEntry { codepoint: '\u{1F44D}', name: "Thumbs Up",       keywords: "thumbs up ok good like approve 赞 好",    category: 1 },
    EmojiEntry { codepoint: '\u{1F44F}', name: "Clapping Hands",  keywords: "clap bravo applause hands 鼓掌 棒",       category: 1 },
    EmojiEntry { codepoint: '🙏',        name: "Folded Hands",    keywords: "thanks please pray grateful 谢谢 拜托",   category: 1 },
    EmojiEntry { codepoint: '\u{2764}',  name: "Red Heart",       keywords: "heart love red like romance 红心 爱",     category: 1 },
    EmojiEntry { codepoint: '\u{1F525}', name: "Fire",            keywords: "fire flame hot lit trend 火 热",          category: 1 },
    EmojiEntry { codepoint: '\u{2728}',  name: "Sparkles",        keywords: "sparkles star magic shine 闪亮 星星",     category: 1 },
    EmojiEntry { codepoint: '\u{1F389}', name: "Party Popper",    keywords: "tada confetti celebrate party 庆祝 礼花", category: 1 },
    EmojiEntry { codepoint: '\u{1F4AF}', name: "Hundred Points",  keywords: "100 hundred score perfect 满分 完美",     category: 1 },
    // Category 2: Objects & Tech
    EmojiEntry { codepoint: '\u{1F4BB}', name: "Laptop",          keywords: "laptop computer mac pc code 电脑 笔记本", category: 2 },
    EmojiEntry { codepoint: '\u{1F4F1}', name: "Mobile Phone",    keywords: "phone mobile iphone cell 手机 电话",      category: 2 },
    EmojiEntry { codepoint: '\u{1F4C1}', name: "File Folder",     keywords: "folder directory files finder 文件夹",    category: 2 },
    EmojiEntry { codepoint: '\u{1F512}', name: "Locked",          keywords: "lock security private key 锁 安全",       category: 2 },
    EmojiEntry { codepoint: '\u{1F3B5}', name: "Musical Note",    keywords: "music note audio song sound 音乐 音符",   category: 2 },
    EmojiEntry { codepoint: '\u{1F4F7}', name: "Camera",          keywords: "camera photo picture capture 相机 拍照",  category: 2 },
    EmojiEntry { codepoint: '\u{1F4E7}', name: "E-Mail",          keywords: "email mail envelope inbox 邮件 邮箱",     category: 2 },
    EmojiEntry { codepoint: '\u{1F4C5}', name: "Calendar",        keywords: "calendar date schedule event 日历 日程",  category: 2 },
    // Category 3: Symbols & Nature
    EmojiEntry { codepoint: '\u{2600}',  name: "Sun",             keywords: "sun weather bright sunny day 太阳 晴天",  category: 3 },
    EmojiEntry { codepoint: '\u{1F319}', name: "Crescent Moon",   keywords: "moon night sleep dark sky 月亮 夜晚",     category: 3 },
    EmojiEntry { codepoint: '\u{1F308}', name: "Rainbow",         keywords: "rainbow color sky weather 彩虹",          category: 3 },
    EmojiEntry { codepoint: '\u{26A1}',  name: "High Voltage",    keywords: "bolt lightning zap energy 闪电 能量",     category: 3 },
    EmojiEntry { codepoint: '\u{2705}',  name: "Check Mark",      keywords: "check done pass ok yes 完成 对勾",        category: 3 },
    EmojiEntry { codepoint: '\u{26A0}',  name: "Warning",         keywords: "warning alert caution danger 警告 注意",  category: 3 },
    EmojiEntry { codepoint: '\u{2699}',  name: "Gear",            keywords: "gear settings config system 设置 齿轮",   category: 3 },
    EmojiEntry { codepoint: '\u{1F680}', name: "Rocket",          keywords: "rocket launch ship fast boost 火箭 起飞", category: 3 },
];

/// Looks up metadata for a supported emoji scalar value.
#[inline]
pub fn emoji_entry(ch: char) -> Option<&'static EmojiEntry> {
    emoji_index(ch).map(|idx| &EXTENDED_EMOJIS[idx])
}

/// Paragraph or run text progression direction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextDirection {
    Ltr,
    Rtl,
}

/// A single visually positioned glyph emitted by [`shape_text`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ShapedGlyph {
    pub codepoint: char,
    pub x_offset: i32,
    pub advance: i32,
    pub is_emoji: bool,
    pub rtl: bool,
}

/// Returns `true` if `ch` belongs to a right-to-left script (Hebrew/Arabic `0x0590..=0x06FF`
/// and Arabic/Hebrew presentation/extended blocks).
#[inline]
pub fn is_rtl_char(ch: char) -> bool {
    let cp = ch as u32;
    matches!(
        cp,
        0x0590..=0x06FF
            | 0x0750..=0x077F
            | 0x08A0..=0x08FF
            | 0xFB1D..=0xFDFF
            | 0xFE70..=0xFEFF
    )
}

/// Returns `true` if `ch` is a CJK / fullwidth East Asian character.
#[inline]
pub fn is_cjk_char(ch: char) -> bool {
    let cp = ch as u32;
    matches!(
        cp,
        0x2E80..=0x30FF
            | 0x3100..=0x9FFF
            | 0xAC00..=0xD7AF
            | 0xF900..=0xFAFF
            | 0xFF01..=0xFF60
    )
}

/// Returns `true` if `ch` is a Unicode emoji variation selector that modifies the preceding scalar.
#[inline]
fn is_variation_selector(ch: char) -> bool {
    matches!(ch, '\u{FE0E}' | '\u{FE0F}')
}

/// Returns `true` if `ch` is present in the built-in 16x16 color emoji atlas.
#[inline]
pub fn is_color_emoji(ch: char) -> bool {
    emoji_index(ch).is_some()
}

/// Returns `true` if `ch` is a strong left-to-right directional character.
#[inline]
fn is_strong_ltr(ch: char) -> bool {
    if is_rtl_char(ch) || is_color_emoji(ch) || is_variation_selector(ch) {
        return false;
    }
    ch.is_ascii_alphabetic()
        || is_cjk_char(ch)
        || matches!(ch as u32, 0x00C0..=0x02AF | 0x0370..=0x052F | 0xFB00..=0xFB06)
}

/// Detects the base paragraph direction from the first strong directional character in `text`.
pub fn detect_direction(text: &str) -> TextDirection {
    for ch in text.chars() {
        if is_rtl_char(ch) {
            return TextDirection::Rtl;
        }
        if is_strong_ltr(ch) {
            return TextDirection::Ltr;
        }
    }
    TextDirection::Ltr
}

/// Returns a kerning adjustment in thousandths of an em (negative tightens spacing) for a pair.
#[inline]
fn kerning_permille(left: char, right: char) -> i32 {
    match (left, right) {
        ('A', 'V') | ('V', 'A') | ('A', 'W') | ('W', 'A') => -125,
        ('A', 'Y') | ('Y', 'A') | ('A', 'T') | ('T', 'A') => -110,
        ('T', 'o') | ('T', 'a') | ('T', 'e') | ('T', 'r') | ('T', 'u') | ('T', 'y') => -105,
        ('W', 'a') | ('W', 'e') | ('W', 'o') | ('W', 'r') => -100,
        ('V', 'a') | ('V', 'e') | ('V', 'o') => -100,
        ('Y', 'a') | ('Y', 'e') | ('Y', 'o') => -105,
        ('L', 'T') | ('L', 'V') | ('L', 'W') | ('L', 'Y') => -100,
        ('F', 'A') | ('P', 'A') | ('K', 'o') => -90,
        _ => 0,
    }
}

/// Computes integer pixel advance for a single glyph at `font_px` and `weight` (`300..=900`).
fn glyph_advance(ch: char, font_px: u16, weight: u16, is_emoji: bool) -> i32 {
    let px = (font_px as i32).max(6);
    if is_emoji {
        return px;
    }
    if ch == ' ' {
        return ((px * 38 + 50) / 100).max(3);
    }

    let base_adv = if is_cjk_char(ch) {
        px
    } else {
        match ch {
            'i' | 'l' | 'I' | '!' | '.' | ',' | ':' | ';' | '|' | '\'' | '`' => {
                ((px * 44 + 50) / 100).max(3)
            }
            'M' | 'W' | 'm' | 'w' | '@' | '%' | '&' => ((px * 82 + 50) / 100).max(5),
            '\u{FB01}' | '\u{FB02}' => ((px * 84 + 50) / 100).max(5), // fi / fl ligature
            '\u{FB03}' | '\u{FB04}' => ((px * 120 + 50) / 100).max(7), // ffi / ffl ligature
            _ => ((px * 60 + 50) / 100).max(4),
        }
    };

    let w = weight.clamp(MIN_FONT_WEIGHT, MAX_FONT_WEIGHT) as i32;
    let scale_permille = 1000 + ((w - REGULAR_FONT_WEIGHT as i32) * 60) / 100;
    let mut adv = (base_adv * scale_permille + 500) / 1000;
    if w < REGULAR_FONT_WEIGHT as i32 && adv == base_adv && base_adv > 3 {
        adv -= 1;
    } else if w > REGULAR_FONT_WEIGHT as i32 && adv == base_adv {
        adv += 1;
    }
    adv.max(2)
}

/// Computes integer kerning pixel delta for `(left, right)` at `font_px`.
#[inline]
fn kerning_delta_px(left: char, right: char, font_px: u16) -> i32 {
    let permille = kerning_permille(left, right);
    if permille == 0 {
        return 0;
    }
    let px = (font_px as i32).max(6);
    let raw = (px * permille - 500) / 1000;
    if raw == 0 { -1 } else { raw }
}

/// Logical token produced prior to BiDi run reordering.
#[derive(Clone, Copy)]
struct LogicalToken {
    codepoint: char,
    is_emoji: bool,
    dir: Option<TextDirection>,
}

/// Shapes international UTF-8 text into visually ordered [`ShapedGlyph`] entries.
///
/// Features:
/// - BiDi direction detection (`0x0590..=0x06FF` Arabic/Hebrew RTL + embedded RTL runs)
/// - Common Latin ligatures (`fi` -> `U+FB01`, `fl` -> `U+FB02`, `ffi` -> `U+FB03`, `ffl` -> `U+FB04`)
/// - Kerning pairs (`AV`, `To`, `Wa`, `VA`, `LY`, etc.)
/// - Weight-adjusted advances for `weight` clamped to `300..=900`
/// - Emoji scalar recognition with `U+FE0F`/`U+FE0E` variation selector folding
pub fn shape_text(text: &str, font_px: u16, weight: u16) -> Vec<ShapedGlyph> {
    if text.is_empty() {
        return Vec::new();
    }

    let base_dir = detect_direction(text);
    let raw_chars: Vec<char> = text.chars().collect();

    // 1. Fold variation selectors and common Latin ligatures into logical tokens.
    let mut tokens: Vec<LogicalToken> = Vec::with_capacity(raw_chars.len());
    let mut i = 0usize;
    while i < raw_chars.len() {
        let ch = raw_chars[i];
        if is_variation_selector(ch) {
            i += 1;
            continue;
        }

        // Check 3-char ligatures (ffi, ffl) before 2-char ligatures (fi, fl).
        if ch == 'f' && i + 2 < raw_chars.len() && raw_chars[i + 1] == 'f' {
            if raw_chars[i + 2] == 'i' {
                tokens.push(LogicalToken {
                    codepoint: '\u{FB03}',
                    is_emoji: false,
                    dir: Some(TextDirection::Ltr),
                });
                i += 3;
                continue;
            }
            if raw_chars[i + 2] == 'l' {
                tokens.push(LogicalToken {
                    codepoint: '\u{FB04}',
                    is_emoji: false,
                    dir: Some(TextDirection::Ltr),
                });
                i += 3;
                continue;
            }
        }
        if ch == 'f' && i + 1 < raw_chars.len() {
            if raw_chars[i + 1] == 'i' {
                tokens.push(LogicalToken {
                    codepoint: '\u{FB01}',
                    is_emoji: false,
                    dir: Some(TextDirection::Ltr),
                });
                i += 2;
                continue;
            }
            if raw_chars[i + 1] == 'l' {
                tokens.push(LogicalToken {
                    codepoint: '\u{FB02}',
                    is_emoji: false,
                    dir: Some(TextDirection::Ltr),
                });
                i += 2;
                continue;
            }
        }

        let emoji = is_color_emoji(ch);
        if emoji && i + 1 < raw_chars.len() && is_variation_selector(raw_chars[i + 1]) {
            i += 1;
        }

        let dir = if is_rtl_char(ch) {
            Some(TextDirection::Rtl)
        } else if is_strong_ltr(ch) || emoji {
            Some(TextDirection::Ltr)
        } else {
            None
        };

        tokens.push(LogicalToken {
            codepoint: ch,
            is_emoji: emoji,
            dir,
        });
        i += 1;
    }

    if tokens.is_empty() {
        return Vec::new();
    }

    // 2. Resolve neutral characters (spaces/punctuation): if bracketed by identical strong
    //    directions, inherit that direction; otherwise inherit the paragraph base direction.
    let mut resolved_dirs: Vec<TextDirection> = Vec::with_capacity(tokens.len());
    for idx in 0..tokens.len() {
        if let Some(d) = tokens[idx].dir {
            resolved_dirs.push(d);
            continue;
        }
        let prev_strong = tokens[..idx].iter().rev().find_map(|t| t.dir);
        let next_strong = tokens[idx + 1..].iter().find_map(|t| t.dir);
        let chosen = match (prev_strong, next_strong) {
            (Some(a), Some(b)) if a == b => a,
            _ => base_dir,
        };
        resolved_dirs.push(chosen);
    }

    // 3. Partition into directional runs.
    let mut runs: Vec<(TextDirection, usize, usize)> = Vec::new();
    let mut run_start = 0usize;
    for idx in 1..tokens.len() {
        if resolved_dirs[idx] != resolved_dirs[run_start] {
            runs.push((resolved_dirs[run_start], run_start, idx));
            run_start = idx;
        }
    }
    runs.push((resolved_dirs[run_start], run_start, tokens.len()));

    // For RTL paragraphs, visual run order is right-to-left (reverse of logical run order).
    if base_dir == TextDirection::Rtl {
        runs.reverse();
    }

    // 4. Emit visually ordered glyphs (reversing glyphs inside each RTL run).
    let mut shaped: Vec<ShapedGlyph> = Vec::with_capacity(tokens.len());
    for (dir, start, end) in runs {
        let rtl = dir == TextDirection::Rtl;
        if rtl {
            for idx in (start..end).rev() {
                let tok = tokens[idx];
                let adv = glyph_advance(tok.codepoint, font_px, weight, tok.is_emoji);
                shaped.push(ShapedGlyph {
                    codepoint: tok.codepoint,
                    x_offset: 0,
                    advance: adv,
                    is_emoji: tok.is_emoji,
                    rtl: true,
                });
            }
        } else {
            for idx in start..end {
                let tok = tokens[idx];
                let adv = glyph_advance(tok.codepoint, font_px, weight, tok.is_emoji);
                shaped.push(ShapedGlyph {
                    codepoint: tok.codepoint,
                    x_offset: 0,
                    advance: adv,
                    is_emoji: tok.is_emoji,
                    rtl: false,
                });
            }
        }
    }

    // 5. Apply LTR kerning pairs and compute cumulative visual `x_offset`.
    let mut pen_x: i32 = 0;
    for idx in 0..shaped.len() {
        shaped[idx].x_offset = pen_x;
        if idx + 1 < shaped.len()
            && !shaped[idx].rtl
            && !shaped[idx + 1].rtl
            && !shaped[idx].is_emoji
            && !shaped[idx + 1].is_emoji
        {
            let kern = kerning_delta_px(shaped[idx].codepoint, shaped[idx + 1].codepoint, font_px);
            if kern != 0 {
                shaped[idx].advance = (shaped[idx].advance + kern).max(2);
            }
        }
        pen_x = pen_x.saturating_add(shaped[idx].advance);
    }

    shaped
}

/// Synthesizes a variable-weight bitmap row from an 8-bit glyph scanline (`bits`, bit 7 = leftmost).
///
/// - `weight < 350` (Light): thins multi-pixel horizontal runs by 1 pixel while preserving 1-pixel stems.
/// - `350..550` (Regular): returns `bits as u16` unchanged.
/// - `550..750` (SemiBold / Bold): dilates horizontal strokes by +1 pixel (`w | (w << 1)`).
/// - `weight >= 750` (ExtraBold / Black): dilates horizontal strokes by +2 pixels (`w | (w << 1) | (w << 2)`).
#[inline]
pub fn synthesize_weight_row(bits: u8, weight: u16) -> u16 {
    let w = weight.clamp(MIN_FONT_WEIGHT, MAX_FONT_WEIGHT);
    if w < 350 {
        let right_edge_of_run = bits & (bits >> 1) & !(bits << 1);
        (bits & !right_edge_of_run) as u16
    } else if w < 550 {
        bits as u16
    } else if w < 750 {
        let base = bits as u16;
        base | (base << 1)
    } else {
        let base = bits as u16;
        base | (base << 1) | (base << 2)
    }
}

// ============================================================================
// Built-in 16x16 Color Emoji Bitmap / Palette Atlas & SDF AA Renderer (32 Emojis)
// ============================================================================

#[inline]
fn emoji_index(ch: char) -> Option<usize> {
    EXTENDED_EMOJIS.iter().position(|e| e.codepoint == ch)
}

// --- Category 0: Smileys (0..8) ---

const EMOJI_00_GRIN: [&[u8; 16]; 16] = [
    b"....OOOOOOOO....",
    b"..OOYYHHHHYYOO..",
    b".OYHYYYYYYYYYYO.",
    b".OYYYYYYYYYYYYO.",
    b"OYYYYKYYYYKYYYYO",
    b"OYYYKKYYYYKKYYYO",
    b"OYYYYKYYYYKYYYYO",
    b"OYYCCYYYYYYCCYYO",
    b"OYYYYYYYYYYYYYYO",
    b"OYYKKKKKKKKKKYYO",
    b"OYYKWWWWWWWWKYYO",
    b".OYYKPPPPPPKYYO.",
    b".OYYYKKKKKKYYYO.",
    b"..OOYYYYYYYYOO..",
    b"....OOOOOOOO....",
    b"................",
];

const EMOJI_01_JOY: [&[u8; 16]; 16] = [
    b"....OOOOOOOO....",
    b"..OOYYHHHHYYOO..",
    b".OYHYYYYYYYYYYO.",
    b".OYYKKYYYYKKYYO.",
    b"OYYKYYKYYKYYKYYO",
    b"OYYYYYYYYYYYYYYO",
    b"BCCYYYYYYYYYYCCB",
    b"BBBCYYYYYYYYCBBB",
    b"BBBYKKKKKKKKYBBB",
    b".BBKWWWWWWWWKBB.",
    b"..YKWWWWWWWWKY..",
    b".OYYKPPPPPPKYYO.",
    b".OYYYKKKKKKYYYO.",
    b"..OOYYYYYYYYOO..",
    b"....OOOOOOOO....",
    b"................",
];

const EMOJI_02_HEART_EYES: [&[u8; 16]; 16] = [
    b"....OOOOOOOO....",
    b"..OOYYHHHHYYOO..",
    b".OYHYYYYYYYYYYO.",
    b".OYRRRYRYRRRYRO.",
    b"OYRRRRRYYRRRRRYO",
    b"OYRRRRRYYRRRRRYO",
    b"OYYRRRYYYYRRRYOO",
    b"OYYYRYYYYYYRYYYO",
    b"OYYYYYYYYYYYYYYO",
    b"OYYKKKKKKKKKKYYO",
    b"OYYKWWWWWWWWKYYO",
    b".OYYKPPPPPPKYYO.",
    b".OYYYKKKKKKYYYO.",
    b"..OOYYYYYYYYOO..",
    b"....OOOOOOOO....",
    b"................",
];

const EMOJI_03_COOL: [&[u8; 16]; 16] = [
    b"....OOOOOOOO....",
    b"..OOYYHHHHYYOO..",
    b".OYHYYYYYYYYYYO.",
    b".OYYYYYYYYYYYYO.",
    b"OKKKKKKKKKKKKKKO",
    b"OKKWKKKYYKKWKKKO",
    b"OKKKWKKYYKKKWKKO",
    b"OYKKKKKYYKKKKKYO",
    b"OYYYYYYYYYYYYYYO",
    b"OYYYYYYYYYYYYYYO",
    b"OYYYYKKKKKKYYYYO",
    b".OYYKYYYYYYKYYO.",
    b".OYYYYYYYYYYYYO.",
    b"..OOYYYYYYYYOO..",
    b"....OOOOOOOO....",
    b"................",
];

const EMOJI_04_THINK: [&[u8; 16]; 16] = [
    b"....OOOOOOOO....",
    b"..OOYYHHHHYYOO..",
    b".OYKKYYYYYYYYYO.",
    b".OYYYYYYYYKKYYO.",
    b"OYYYKKYYYYKKYYYO",
    b"OYYYKKYYYYKKYYYO",
    b"OYYYYYYYYYYYYYYO",
    b"OYYYYYKKKKYYYYYO",
    b"OYYYYKYYYYKYYYYO",
    b"OYYYYYYYYYYYYYYO",
    b".OOYYYYYYYYYYOO.",
    b".OYYOOOOOOOOYYO.",
    b"OYYYOHHYYYYYO...",
    b"OYYYYYYYYYYO....",
    b".OOOOOOOOOO.....",
    b"................",
];

const EMOJI_05_PARTY: [&[u8; 16]; 16] = [
    b".......HH.......",
    b"......BPPB......",
    b".....BBPPBB.....",
    b"....BBOYYOBB....",
    b"..OOYYHHHHYYOO..",
    b".OYHYYYYYYYYYYO.",
    b"OYYKKYYYYYYKKYYO",
    b"OYKYYKYYYYKYYKYO",
    b"OYYCCYYYYYYCCYYO",
    b"OYYYYYYKKYYYRRYO",
    b"OYYYYYYKRRRRRRRO",
    b".OYYYYYKKYRRRRO.",
    b".OYYYYYYYYYYYYO.",
    b"..OOYYYYYYYYOO..",
    b"....OOOOOOOO....",
    b"................",
];

const EMOJI_06_CRY: [&[u8; 16]; 16] = [
    b"....OOOOOOOO....",
    b"..OOYYHHHHYYOO..",
    b".OYHYYYYYYYYYYO.",
    b".OYKKYYYYYYKKYO.",
    b"OYYYYKYYYYKYYYYO",
    b"OYYYKKYYYYKKYYYO",
    b"OYYYYYYYYYYBBYYO",
    b"OYYYYYYYYYBCCBYO",
    b"OYYYYYYYYYBBBBYO",
    b"OYYYYKKKKKKBBYYO",
    b"OYYYKYYYYYYKYYYO",
    b".OYYKYYYYYYKYYO.",
    b".OYYYYYYYYYYYYO.",
    b"..OOYYYYYYYYOO..",
    b"....OOOOOOOO....",
    b"................",
];

const EMOJI_07_ANGRY: [&[u8; 16]; 16] = [
    b"....DDDDDDDD....",
    b"..DDRRLLLLRRDD..",
    b".DRLRRRRRRRRRRD.",
    b".DRKKRRRRRRKKRD.",
    b"DRRRKKRRRRKKRRRD",
    b"DRRRKKRRRRKKRRRD",
    b"DRRRRRRRRRRRRRRD",
    b"DRRRRRRRRRRRRRRD",
    b"DRRRRRRRRRRRRRRD",
    b"DRRRRKKKKKKRRRRD",
    b"DRRRKRRRRRRKRRRD",
    b".DRKRRRRRRRRKRD.",
    b".DRRRRRRRRRRRRD.",
    b"..DDRRRRRRRRDD..",
    b"....DDDDDDDD....",
    b"................",
];

// --- Category 1: Gestures & People (8..16) ---

const EMOJI_08_THUMBS_UP: [&[u8; 16]; 16] = [
    b".......OOO......",
    b"......OYHYO.....",
    b"......OYYYO.....",
    b"......OYYYO.....",
    b".....OYYYYO.....",
    b".BBBBYYYYYYOOO..",
    b".BWWBYYYYYYHYYO.",
    b".BWWBYYYYYYYYYO.",
    b".BWWBYYYYYYYYYO.",
    b".BWWBYYYYYYYYO..",
    b".BWWBYYYYYYYYO..",
    b".BWWBYYYYYYYO...",
    b".BWWBYYYYYYYO...",
    b".BBBBYYYYYYO....",
    b".....OOOOOO.....",
    b"................",
];

const EMOJI_09_CLAP: [&[u8; 16]; 16] = [
    b"..R....R....R...",
    b"...R...R...R....",
    b".....OO..OO.....",
    b"....OYHOOYHO....",
    b"...OYYYOOYYYO...",
    b"..OYYYYOOYYYYO..",
    b"..OYYYYOYYYYYO..",
    b".OYYYYYOOYYYYYO.",
    b".OYYYYYOOYYYYYO.",
    b"..OYYYYOOYYYYO..",
    b"...OYYYOOYYYO...",
    b"...OYYYOOYYYO...",
    b"....OYYOOYYO....",
    b".....OOOOOO.....",
    b"................",
    b"................",
];

const EMOJI_10_PRAY: [&[u8; 16]; 16] = [
    b".......HH.......",
    b"....H..HH..H....",
    b"......OOOO......",
    b".....OYOOYO.....",
    b".....OHOOYO.....",
    b"....OYYOOYYO....",
    b"....OYYOOYYO....",
    b"...OYYYOOYYYO...",
    b"...OYYYOOYYYO...",
    b"..OYYYYOOYYYYO..",
    b"..OYYYYOOYYYYO..",
    b".BBBBBB..BBBBBB.",
    b".BWWWWB..BWWWWB.",
    b".BBBBBB..BBBBBB.",
    b"................",
    b"................",
];

const EMOJI_11_HEART: [&[u8; 16]; 16] = [
    b"................",
    b"..DDDD....DDDD..",
    b".DRLLRD..DRRRRD.",
    b"DRLWWWRDDRRRRRRD",
    b"DRLWWRRRRRRRRRRD",
    b"DRRRRRRRRRRRRRRD",
    b"DRRRRRRRRRRRRRRD",
    b".DRRRRRRRRRRRRD.",
    b"..DRRRRRRRRRRD..",
    b"...DRRRRRRRRD...",
    b"....DRRRRRRD....",
    b".....DRRRRD.....",
    b"......DRRD......",
    b".......DD.......",
    b"................",
    b"................",
];

const EMOJI_12_FIRE: [&[u8; 16]; 16] = [
    b".......RR.......",
    b"......RRRR......",
    b"......RROOR.....",
    b".....RROOOR.....",
    b"....RROOOOR.R...",
    b"...RROOYYORRR...",
    b"..RROOYYYYORRR..",
    b"..RROYYYYYYORR..",
    b".RROOYYWWYYORR..",
    b".RROOYYWWYYOOR..",
    b".RROOYYYYYYOOR..",
    b"..RROOYYYYOORR..",
    b"..RRROOOOOORRR..",
    b"...RRRRRRRRRR...",
    b".....RRRRRR.....",
    b"................",
];

const EMOJI_13_SPARKLES: [&[u8; 16]; 16] = [
    b"...........Y....",
    b".....O....YWY...",
    b".....O.....Y....",
    b"....OYO.........",
    b"....OYO.........",
    b"...OYYYO........",
    b".OOYYWYYOO......",
    b"OYYWWWWWYYO.....",
    b".OOYYWYYOO..O...",
    b"...OYYYO...OYO..",
    b"....OYO...OYWYO.",
    b"....OYO....OYO..",
    b".....O......O...",
    b".....O..........",
    b"................",
    b"................",
];

const EMOJI_14_POPPER: [&[u8; 16]; 16] = [
    b"........R...B...",
    b"......G...Y...P.",
    b".........R..G...",
    b"....B..P...B....",
    b"......O...Y..R..",
    b".....OYY.....G..",
    b"....OYYYO..P....",
    b"....OYYOOY......",
    b"...OYYOYYYO.....",
    b"...OYYYYOO......",
    b"..OYYOYYO.......",
    b"..OYYYYO........",
    b".OYYOYO.........",
    b".OYYYO..........",
    b".OOOO...........",
    b"................",
];

const EMOJI_15_HUNDRED: [&[u8; 16]; 16] = [
    b"................",
    b"..RR..RRR..RRR..",
    b".RRR.RLLR.RLLR..",
    b"..RR.R..R.R..R..",
    b"..RR.R..R.R..R..",
    b"..RR.R..R.R..R..",
    b"..RR.R..R.R..R..",
    b"..RR.RLLR.RLLR..",
    b".RRRR.RRR..RRR..",
    b"................",
    b".RRRRRRRRRRRRRR.",
    b".LLLLLLLLLLLLLL.",
    b"................",
    b"..RRRRRRRRRRRR..",
    b"..LLLLLLLLLLLL..",
    b"................",
];

// --- Category 2: Objects & Tech (16..24) ---

const EMOJI_16_LAPTOP: [&[u8; 16]; 16] = [
    b"................",
    b"..DDDDDDDDDDDD..",
    b"..DSSSSSSSSSSD..",
    b"..DSCCCCCCCCSD..",
    b"..DSCWWCCCCCSD..",
    b"..DSCCCCWWCCSD..",
    b"..DSCWWWCCCCSD..",
    b"..DSCCCCCCCCSD..",
    b"..DSSSSSSSSSSD..",
    b"..DDDDDDDDDDDD..",
    b".DSSSSSSSSSSSSD.",
    b"DSSSDDDDDDDDssSD",
    b"DSSSSSSSSSSSSSSD",
    b".DDDDDDDDDDDDDD.",
    b"................",
    b"................",
];

const EMOJI_17_PHONE: [&[u8; 16]; 16] = [
    b"....DDDDDDDD....",
    b"...DSSSSSSSSSD..",
    b"...DSCCKKCCSD...",
    b"...DSCCCCCCSD...",
    b"...DSCCWWCCSD...",
    b"...DSCCBBCCSD...",
    b"...DSBBBBBBSD...",
    b"...DSBBWWBBSD...",
    b"...DSBBBBBBSD...",
    b"...DSPPPPPPSSD..",
    b"...DSPPPPPPSSD..",
    b"...DSPPWWPPSSD..",
    b"...DSPPPPPPSSD..",
    b"...DSSSSSSSSSD..",
    b"....DDDDDDDD....",
    b"................",
];

const EMOJI_18_FOLDER: [&[u8; 16]; 16] = [
    b"................",
    b".BBBBBB.........",
    b"BYYYYYYBBBBBBBB.",
    b"BYYYYYYYYYYYYYYB",
    b"BWWWWWWWWWWWWWWB",
    b"BLLLLLLLLLLLLLLB",
    b"BYYYYYYYYYYYYYYB",
    b"BYYYYYYYYYYYYYYB",
    b"BYYYYYYYYYYYYYYB",
    b"BYYYYYYYYYYYYYYB",
    b"BYYYYYYYYYYYYYYB",
    b"BYYYYYYYYYYYYYYB",
    b"BSSSSSSSSSSSSSSB",
    b".BBBBBBBBBBBBBB.",
    b"................",
    b"................",
];

const EMOJI_19_LOCK: [&[u8; 16]; 16] = [
    b".....SSSSSS.....",
    b"....SSDDDDSS....",
    b"...SS......SS...",
    b"...SD......DS...",
    b"...SD......DS...",
    b"...SD......DS...",
    b"..BBBBBBBBBBBB..",
    b".BLLLLLLLLLLLLB.",
    b".BGGGGGGGGGGGGB.",
    b".BGGGGKKKGGGGGB.",
    b".BGGGKKKKKGGGGB.",
    b".BGGGGKKKGGGGGB.",
    b".BGGGGGKGGGGGGB.",
    b".BGGGGGKGGGGGGB.",
    b"..BBBBBBBBBBBB..",
    b"................",
];

const EMOJI_20_MUSIC: [&[u8; 16]; 16] = [
    b"......MMMMMMMMM.",
    b".....MPPPPPPPPM.",
    b".....MMMMMMMMMM.",
    b".....MM......MM.",
    b".....MV......MV.",
    b".....MM......MM.",
    b".....MV......MV.",
    b".....MM......MM.",
    b".....MV......MV.",
    b".....MM....MMMM.",
    b"...MMMM...MPPMM.",
    b"..MPPMM...MMMMV.",
    b"..MMMMV....VVV..",
    b"...VVV..........",
    b"................",
    b"................",
];

const EMOJI_21_CAMERA: [&[u8; 16]; 16] = [
    b"................",
    b".....DDDDDD.....",
    b"....DSSSSSSD....",
    b".DDDDDDDDDDDDDD.",
    b"DSSSSSSSSRSSSSSD",
    b"DSDDDDDDDDDDDDsD",
    b"DSDDSSCCCCSSDDsD",
    b"DSDSCWWCCCCCSDsD",
    b"DSDSCCKKKKCCSDsD",
    b"DSDSCCKKKKCCSDsD",
    b"DSDSCCCCCCCCSDsD",
    b"DSDDSSCCCCSSDDsD",
    b"DSSSSSSSSSSSSSSD",
    b".DDDDDDDDDDDDDD.",
    b"................",
    b"................",
];

const EMOJI_22_EMAIL: [&[u8; 16]; 16] = [
    b"................",
    b"................",
    b".BBBBBBBBBBBBBB.",
    b"BWWWWWWWWWWWWWWB",
    b"BWWBWWWWWWWWBWWB",
    b"BWWWBWWWWWWBWWWB",
    b"BWWWWBWWWWBWWWWB",
    b"BWWWWWBWWBWWWWWB",
    b"BWWWWWWBBWWWWWWB",
    b"BWWWWBWWWWBWWWWB",
    b"BWWWBWWWWWWBWWWB",
    b"BWWBWWWWWWWWBWWB",
    b"BSSSSSSSSSSSSSSB",
    b".BBBBBBBBBBBBBB.",
    b"................",
    b"................",
];

const EMOJI_23_CALENDAR: [&[u8; 16]; 16] = [
    b"...DD......DD...",
    b"..DRRRRRRRRRRD..",
    b".DRRRRRRRRRRRRD.",
    b".DRRRRRRRRRRRRD.",
    b".DWWWWWWWWWWWWD.",
    b".DWBBWWBBWWBBWD.",
    b".DWBBWWBBWWBBWD.",
    b".DWWWWWWWWWWWWD.",
    b".DWBBWWRRWWBBWD.",
    b".DWBBWWRRWWBBWD.",
    b".DWWWWWWWWWWWWD.",
    b".DWBBWWBBWWBBWD.",
    b".DSSSSSSSSSSSSD.",
    b"..DDDDDDDDDDDD..",
    b"................",
    b"................",
];

// --- Category 3: Symbols & Nature (24..32) ---

const EMOJI_24_SUN: [&[u8; 16]; 16] = [
    b".......OO.......",
    b"..O....OO....O..",
    b"...O..OOOO..O...",
    b".....OYYYYO.....",
    b"....OYHHHHYO....",
    b"...OYYHHHHYYO...",
    b"OO.OYYYYYYYYO.OO",
    b"OO.OYYYYYYYYO.OO",
    b"...OYYYYYYYYO...",
    b"....OYYYYYYO....",
    b".....OYYYYO.....",
    b"...O..OOOO..O...",
    b"..O....OO....O..",
    b".......OO.......",
    b"................",
    b"................",
];

const EMOJI_25_MOON: [&[u8; 16]; 16] = [
    b"................",
    b"......OOOOO.....",
    b"....OOYYYYHO....",
    b"...OYYYYHO......",
    b"..OYYYYO....W...",
    b"..OYYYO....WWW..",
    b".OYYYYO.....W...",
    b".OYYYYO.........",
    b".OYYYYO.........",
    b"..OYYYO.........",
    b"..OYYYYO........",
    b"...OYYYYOO......",
    b"....OOYYYYOO....",
    b"......OOOOOO....",
    b"................",
    b"................",
];

const EMOJI_26_RAINBOW: [&[u8; 16]; 16] = [
    b"................",
    b"................",
    b"....RRRRRRRR....",
    b"..RRROOOOOORRR..",
    b".RROOYYYYYYOORR.",
    b".ROYGGGGGGGGYOR.",
    b"ROYGGBBBBBBGGYOR",
    b"OYGBBPPPPPPBBGYO",
    b"YGBP........PBGY",
    b"YGB..........BGY",
    b".WW..........WW.",
    b"WWWW........WWWW",
    b"WWWW........WWWW",
    b".WW..........WW.",
    b"................",
    b"................",
];

const EMOJI_27_BOLT: [&[u8; 16]; 16] = [
    b"........OOO.....",
    b".......OYYO.....",
    b"......OYYYO.....",
    b".....OYHYYO.....",
    b"....OYHYYO......",
    b"...OYYYYOOOOO...",
    b"..OYYYYYYYYYO...",
    b"..OOOOOOOOYYO...",
    b"........OYYO....",
    b".......OYHYO....",
    b"......OYYYO.....",
    b".....OYYYO......",
    b"....OYYYO.......",
    b"....OYYO........",
    b"....OOO.........",
    b"................",
];

const EMOJI_28_CHECK: [&[u8; 16]; 16] = [
    b"..DDDDDDDDDDDD..",
    b".DLLLLLLLLLLLLD.",
    b"DLGGGGGGGGGGGGLD",
    b"DGGGGGGGGGGGGGGD",
    b"DGGGGGGGGGGGWGGD",
    b"DGGGGGGGGGGWWGGD",
    b"DGGGGGGGGGWWGGGD",
    b"DGGWGGGGGWWGGGGD",
    b"DGGWWGGGWWGGGGGD",
    b"DGGGWWGWWGGGGGGD",
    b"DGGGGWWWGGGGGGGD",
    b"DGGGGGWWGGGGGGGD",
    b"DGGGGGGGGGGGGGGD",
    b"DGGGGGGGGGGGGGGD",
    b".DDDDDDDDDDDDDD.",
    b"................",
];

const EMOJI_29_WARN: [&[u8; 16]; 16] = [
    b".......DD.......",
    b"......DYYD......",
    b".....DYLLYD.....",
    b".....DYYYYD.....",
    b"....DYYKKYYD....",
    b"....DYYKKYYD....",
    b"...DYYYKKYYYD...",
    b"...DYYYKKYYYD...",
    b"..DYYYYKKYYYYD..",
    b"..DYYYYKKYYYYD..",
    b".DYYYYYYYYYYYYD.",
    b".DYYYYYKKYYYYYD.",
    b"DYYYYYYKKYYYYYYD",
    b"DYYYYYYYYYYYYYYD",
    b".DDDDDDDDDDDDDD.",
    b"................",
];

const EMOJI_30_GEAR: [&[u8; 16]; 16] = [
    b"......DDDD......",
    b"......DLLD......",
    b"..DD..DLLD..DD..",
    b".DLLDDSSSSDDLLD.",
    b".DLSSSSSSSSSSLD.",
    b"..DSSSCCCCSSSD..",
    b"DDDSSC....CSSDDD",
    b"DLLSC......CSLLD",
    b"DLLSC......CSLLD",
    b"DDDSSC....CSSDDD",
    b"..DSSSCCCCSSSD..",
    b".DLSSSSSSSSSSLD.",
    b".DLLDDSSSSDDLLD.",
    b"..DD..DSSD..DD..",
    b"......DSSD......",
    b"......DDDD......",
];

const EMOJI_31_ROCKET: [&[u8; 16]; 16] = [
    b"...........RRRR.",
    b"..........RRRRR.",
    b".........RRRRRR.",
    b"........WWWRRRR.",
    b".......WWWWWRR..",
    b"......WWCCWWWS..",
    b".....WWCCCCWWS..",
    b"....WWWWCCWWSS..",
    b"...RWWWWWWWSS...",
    b"..RRRWWWWWSS....",
    b".RRRRWWWWSS.....",
    b"..R.OOWWSR......",
    b"...OYOO.RRR.....",
    b"..OYYO...RRR....",
    b".OOYO.....R.....",
    b".O..............",
];

const EMOJI_ATLAS_32: [[&[u8; 16]; 16]; 32] = [
    EMOJI_00_GRIN,
    EMOJI_01_JOY,
    EMOJI_02_HEART_EYES,
    EMOJI_03_COOL,
    EMOJI_04_THINK,
    EMOJI_05_PARTY,
    EMOJI_06_CRY,
    EMOJI_07_ANGRY,
    EMOJI_08_THUMBS_UP,
    EMOJI_09_CLAP,
    EMOJI_10_PRAY,
    EMOJI_11_HEART,
    EMOJI_12_FIRE,
    EMOJI_13_SPARKLES,
    EMOJI_14_POPPER,
    EMOJI_15_HUNDRED,
    EMOJI_16_LAPTOP,
    EMOJI_17_PHONE,
    EMOJI_18_FOLDER,
    EMOJI_19_LOCK,
    EMOJI_20_MUSIC,
    EMOJI_21_CAMERA,
    EMOJI_22_EMAIL,
    EMOJI_23_CALENDAR,
    EMOJI_24_SUN,
    EMOJI_25_MOON,
    EMOJI_26_RAINBOW,
    EMOJI_27_BOLT,
    EMOJI_28_CHECK,
    EMOJI_29_WARN,
    EMOJI_30_GEAR,
    EMOJI_31_ROCKET,
];

#[inline]
fn emoji_palette_color(idx: usize, sym: u8) -> u32 {
    if sym == b'.' {
        return 0;
    }
    match idx {
        // Smileys (yellow sphere family)
        0 | 1 | 2 | 3 | 4 | 5 | 6 => match sym {
            b'O' => 0xFFD9_9018,
            b'Y' => 0xFFFF_D83B,
            b'H' => 0xFFFF_F099,
            b'K' => 0xFF2B_1B0E,
            b'W' => 0xFFFF_FFFF,
            b'P' => 0xFFFF_6B81,
            b'C' => 0xFFFF_A94D,
            b'B' => 0xFF38_BDF8,
            b'R' => 0xFFEF_4444,
            _ => 0,
        },
        // Pouting angry face
        7 => match sym {
            b'D' => 0xFF99_1B1B,
            b'R' => 0xFFEF_4444,
            b'L' => 0xFFFC_A5A5,
            b'K' => 0xFF2B_1111,
            _ => 0,
        },
        // Hand gestures
        8 | 9 | 10 => match sym {
            b'O' => 0xFFD9_8A1B,
            b'Y' => 0xFFFF_D54F,
            b'H' => 0xFFFF_F3B0,
            b'B' => 0xFF25_63EB,
            b'W' => 0xFF93_C5FD,
            b'R' => 0xFFF9_7316,
            _ => 0,
        },
        // Heart & Hundred
        11 | 15 => match sym {
            b'D' => 0xFF9F_1239,
            b'R' => 0xFFEF_4444,
            b'L' => 0xFFF8_7171,
            b'W' => 0xFFFF_E4E6,
            _ => 0,
        },
        // Fire
        12 => match sym {
            b'R' => 0xFFEA_580C,
            b'O' => 0xFFFB_923C,
            b'Y' => 0xFFFD_E047,
            b'W' => 0xFFFF_FBEB,
            _ => 0,
        },
        // Sparkles & Party Popper
        13 | 14 => match sym {
            b'O' => 0xFFD9_7706,
            b'Y' => 0xFFFA_CC15,
            b'W' => 0xFFFF_FFF0,
            b'R' => 0xFFEF_4444,
            b'B' => 0xFF3B_82F6,
            b'G' => 0xFF22_C55E,
            b'P' => 0xFFA8_55F7,
            _ => 0,
        },
        // Laptop, Phone, Camera
        16 | 17 | 21 => match sym {
            b'D' => 0xFF33_4155,
            b'S' => 0xFFCB_D5E1,
            b's' => 0xFF94_A3B8,
            b'C' => 0xFF0E_A5E9,
            b'B' => 0xFF3B_82F6,
            b'P' => 0xFF63_66F1,
            b'K' => 0xFF0F_172A,
            b'W' => 0xFFF8_FAFC,
            b'R' => 0xFFEF_4444,
            _ => 0,
        },
        // Folder
        18 => match sym {
            b'B' => 0xFFD9_8200,
            b'Y' => 0xFFFF_CA28,
            b'L' => 0xFFFF_E57F,
            b'S' => 0xFFE0_9F1F,
            b'W' => 0xFFF5_F7FA,
            _ => 0,
        },
        // Lock
        19 => match sym {
            b'S' => 0xFFCF_D8DC,
            b'D' => 0xFF78_909C,
            b'G' => 0xFFFF_C107,
            b'L' => 0xFFFF_E082,
            b'B' => 0xFFE6_8900,
            b'K' => 0xFF26_3238,
            _ => 0,
        },
        // Music
        20 => match sym {
            b'M' => 0xFFD8_1B60,
            b'P' => 0xFFFF_6090,
            b'V' => 0xFF88_0E4F,
            _ => 0,
        },
        // E-Mail & Calendar
        22 | 23 => match sym {
            b'B' => 0xFF25_63EB,
            b'D' => 0xFF47_5569,
            b'W' => 0xFFFF_FFFF,
            b'S' => 0xFFE2_E8F0,
            b'R' => 0xFFEF_4444,
            _ => 0,
        },
        // Sun, Moon, Bolt
        24 | 25 | 27 => match sym {
            b'O' => 0xFFF5_9E0B,
            b'Y' => 0xFFFD_E047,
            b'H' => 0xFFFF_FBEB,
            b'W' => 0xFFFF_FFFF,
            _ => 0,
        },
        // Rainbow
        26 => match sym {
            b'R' => 0xFFEF_4444,
            b'O' => 0xFFF9_7316,
            b'Y' => 0xFFFA_CC15,
            b'G' => 0xFF22_C55E,
            b'B' => 0xFF3B_82F6,
            b'P' => 0xFF8B_5CF6,
            b'W' => 0xFFF8_FAFC,
            _ => 0,
        },
        // Check Mark
        28 => match sym {
            b'D' => 0xFF1B_8A3E,
            b'G' => 0xFF2E_CC71,
            b'L' => 0xFF58_D68D,
            b'W' => 0xFFFF_FFFF,
            _ => 0,
        },
        // Warning
        29 => match sym {
            b'D' => 0xFF5D_4037,
            b'Y' => 0xFFFF_D600,
            b'L' => 0xFFFF_FF72,
            b'K' => 0xFF1A_1A1A,
            _ => 0,
        },
        // Gear
        30 => match sym {
            b'L' => 0xFFCF_D8DC,
            b'S' => 0xFF90_A4AE,
            b'D' => 0xFF45_5A64,
            b'C' => 0xFF60_7D8B,
            _ => 0,
        },
        // Rocket
        31 => match sym {
            b'R' => 0xFFE5_3935,
            b'W' => 0xFFF2_F5F9,
            b'S' => 0xFFB0_BEC5,
            b'C' => 0xFF29_B6F6,
            b'O' => 0xFFFF_7043,
            b'Y' => 0xFFFF_EB3B,
            _ => 0,
        },
        _ => 0,
    }
}

/// Returns the 16x16 ARGB (`0xAARRGGBB`, `0` = transparent) color bitmap for any of the 32 built-in emojis.
pub fn emoji_bitmap(ch: char) -> Option<[u32; 256]> {
    let idx = emoji_index(ch)?;
    let tile = &EMOJI_ATLAS_32[idx];
    let mut out = [0u32; 256];
    for (row_idx, row) in tile.iter().enumerate() {
        let base = row_idx * EMOJI_SIZE;
        for (col_idx, &sym) in row.iter().enumerate() {
            out[base + col_idx] = emoji_palette_color(idx, sym);
        }
    }
    Some(out)
}

/// Blits one of the 32 built-in 16x16 color emojis onto an ARGB/XRGB `u32` destination buffer.
///
/// Transparent pixels (`0x0000_0000`) preserve the existing destination pixel. Out-of-bounds
/// coordinates are clipped safely without panicking. Returns `true` if `ch` is a supported
/// color emoji and `stride > 0`, or `false` otherwise.
pub fn render_color_emoji(ch: char, dst: &mut [u32], stride: usize, x: usize, y: usize) -> bool {
    let Some(bmp) = emoji_bitmap(ch) else {
        return false;
    };
    if stride == 0 || dst.is_empty() {
        return false;
    }

    for row_idx in 0..EMOJI_SIZE {
        let Some(py) = y.checked_add(row_idx) else {
            break;
        };
        let Some(row_base) = py.checked_mul(stride) else {
            break;
        };
        if row_base >= dst.len() {
            break;
        }
        let tile_row = row_idx * EMOJI_SIZE;
        for col_idx in 0..EMOJI_SIZE {
            let color = bmp[tile_row + col_idx];
            if color == 0 {
                continue;
            }
            let Some(px) = x.checked_add(col_idx) else {
                continue;
            };
            if px >= stride {
                continue;
            }
            let Some(off) = row_base.checked_add(px) else {
                continue;
            };
            if off < dst.len() {
                dst[off] = color;
            }
        }
    }
    true
}

/// Helper for drawing a shaded yellow smiley base disc strictly within `[x..x+16, y..y+16)`.
#[inline]
fn draw_smiley_base(fb: &mut Framebuffer, x: usize, y: usize) {
    let cx2 = (x as isize) * 2 + 16;
    let cy2 = (y as isize) * 2 + 16;
    fb.draw_circle_shaded_aa(
        cx2,
        cy2,
        14,
        Color::rgb(255, 245, 160),
        Color::rgb(255, 212, 48),
        Color::rgb(224, 146, 18),
        255,
    );
    fb.draw_ring_aa(cx2, cy2, 14, 13, Color::rgb(196, 118, 12), 140);
}

/// Renders a crisp 16x16 pure-integer SDF/shaded color emoji directly onto `fb` at `(x, y)`.
///
/// Supports all 32 entries in [`EXTENDED_EMOJIS`] with zero floating-point arithmetic,
/// staying strictly inside the `[x..x+16, y..y+16)` bounding tile.
pub fn draw_emoji_16x16_aa(fb: &mut Framebuffer, x: usize, y: usize, ch: char) {
    let Some(idx) = emoji_index(ch) else {
        return;
    };
    let bx = (x as i64) * 16;
    let by = (y as i64) * 16;
    let c2x = (x as isize) * 2;
    let c2y = (y as isize) * 2;
    let ink = Color::rgb(52, 32, 16);
    let white = Color::rgb(255, 255, 255);
    let cheek = Color::rgb(255, 140, 120);
    let red = Color::rgb(236, 56, 62);
    let blue = Color::rgb(42, 164, 248);

    match idx {
        // 0: 😀 Grinning Face
        0 => {
            draw_smiley_base(fb, x, y);
            fb.draw_circle_aa_alpha(c2x + 7, c2y + 17, 3, cheek, 115);
            fb.draw_circle_aa_alpha(c2x + 25, c2y + 17, 3, cheek, 115);
            fb.fill_ellipse_aa(bx + 88, by + 100, 16, 22, ink, 255);
            fb.fill_ellipse_aa(bx + 168, by + 100, 16, 22, ink, 255);
            fb.draw_arc_aa(bx + 128, by + 136, 60, 18, (256, 20), (-256, 20), false, ink, 255);
            fb.draw_capsule_seg_aa(bx + 84, by + 160, bx + 172, by + 160, 10, white, 245);
            fb.fill_ellipse_aa(bx + 128, by + 190, 26, 12, Color::rgb(248, 106, 134), 240);
        }
        // 1: 😂 Tears of Joy
        1 => {
            draw_smiley_base(fb, x, y);
            fb.draw_arc_aa(bx + 88, by + 104, 24, 9, (-220, -130), (220, -130), false, ink, 255);
            fb.draw_arc_aa(bx + 168, by + 104, 24, 9, (-220, -130), (220, -130), false, ink, 255);
            fb.draw_arc_aa(bx + 128, by + 138, 56, 18, (256, 16), (-256, 16), false, ink, 255);
            fb.draw_capsule_seg_aa(bx + 86, by + 158, bx + 170, by + 158, 9, white, 245);
            // Left & right bright cyan teardrops
            fb.draw_capsule_seg_aa(bx + 42, by + 122, bx + 22, by + 148, 17, blue, 255);
            fb.draw_capsule_seg_aa(bx + 214, by + 122, bx + 234, by + 148, 17, blue, 255);
            fb.draw_circle_aa_alpha(c2x + 4, c2y + 18, 2, Color::rgb(196, 240, 255), 220);
            fb.draw_circle_aa_alpha(c2x + 28, c2y + 18, 2, Color::rgb(196, 240, 255), 220);
        }
        // 2: 😍 Heart Eyes
        2 => {
            draw_smiley_base(fb, x, y);
            // Left mini heart eye
            fb.draw_circle_aa_alpha(c2x + 9, c2y + 11, 3, red, 255);
            fb.draw_circle_aa_alpha(c2x + 13, c2y + 11, 3, red, 255);
            fb.fill_triangle_aa((bx + 62, by + 94), (bx + 114, by + 94), (bx + 88, by + 128), red, 255);
            // Right mini heart eye
            fb.draw_circle_aa_alpha(c2x + 19, c2y + 11, 3, red, 255);
            fb.draw_circle_aa_alpha(c2x + 23, c2y + 11, 3, red, 255);
            fb.fill_triangle_aa((bx + 142, by + 94), (bx + 194, by + 94), (bx + 168, by + 128), red, 255);
            fb.draw_arc_aa(bx + 128, by + 140, 56, 15, (256, 28), (-256, 28), false, ink, 255);
            fb.draw_capsule_seg_aa(bx + 90, by + 166, bx + 166, by + 166, 8, white, 235);
        }
        // 3: 😎 Sunglasses
        3 => {
            draw_smiley_base(fb, x, y);
            let frame = Color::rgb(26, 28, 36);
            fb.draw_capsule_seg_aa(bx + 26, by + 100, bx + 230, by + 100, 12, frame, 255);
            fb.fill_rounded_rect_alpha(x + 2, y + 5, 6, 4, 2, frame, 255);
            fb.fill_rounded_rect_alpha(x + 8, y + 5, 6, 4, 2, frame, 255);
            fb.draw_capsule_seg_aa(bx + 46, by + 96, bx + 68, by + 120, 6, white, 165);
            fb.draw_capsule_seg_aa(bx + 146, by + 96, bx + 168, by + 120, 6, white, 165);
            fb.draw_arc_aa(bx + 128, by + 146, 52, 11, (220, 80), (-220, 80), false, ink, 255);
        }
        // 4: 🤔 Thinking Face
        4 => {
            draw_smiley_base(fb, x, y);
            fb.draw_arc_aa(bx + 84, by + 84, 24, 7, (-200, -160), (200, -160), false, ink, 245);
            fb.draw_capsule_seg_aa(bx + 146, by + 76, bx + 190, by + 82, 7, ink, 245);
            fb.draw_circle_aa_alpha(c2x + 11, c2y + 13, 3, ink, 255);
            fb.draw_circle_aa_alpha(c2x + 21, c2y + 13, 3, ink, 255);
            fb.draw_capsule_seg_aa(bx + 104, by + 166, bx + 158, by + 158, 9, ink, 255);
            // Thinking hand on chin
            let hand = Color::rgb(245, 184, 38);
            fb.draw_capsule_seg_aa(bx + 54, by + 220, bx + 128, by + 218, 22, hand, 255);
            fb.draw_capsule_seg_aa(bx + 46, by + 186, bx + 54, by + 220, 14, hand, 255);
            fb.draw_capsule_seg_aa(bx + 54, by + 220, bx + 126, by + 218, 12, Color::rgb(255, 224, 118), 180);
        }
        // 5: 🥳 Partying Face
        5 => {
            draw_smiley_base(fb, x, y);
            // Party cone hat
            fb.fill_triangle_aa(
                (bx + 108, by + 14),
                (bx + 56, by + 86),
                (bx + 162, by + 72),
                Color::rgb(59, 130, 246),
                255,
            );
            fb.draw_capsule_seg_aa(bx + 76, by + 64, bx + 142, by + 54, 8, Color::rgb(244, 114, 182), 240);
            fb.draw_circle_aa_alpha(c2x + 13, c2y + 2, 3, Color::rgb(250, 204, 21), 255);
            // Happy eyes
            fb.draw_arc_aa(bx + 88, by + 122, 20, 8, (-200, -150), (200, -150), false, ink, 255);
            fb.draw_arc_aa(bx + 164, by + 122, 20, 8, (-200, -150), (200, -150), false, ink, 255);
            // Party horn blowing right
            fb.draw_capsule_seg_aa(bx + 136, by + 178, bx + 226, by + 164, 13, red, 255);
            fb.draw_circle_aa_alpha(c2x + 28, c2y + 20, 3, Color::rgb(250, 204, 21), 255);
            fb.draw_circle_aa_alpha(c2x + 4, c2y + 6, 2, Color::rgb(34, 197, 94), 255);
            fb.draw_circle_aa_alpha(c2x + 27, c2y + 7, 2, Color::rgb(168, 85, 247), 255);
        }
        // 6: 😢 Crying Face
        6 => {
            draw_smiley_base(fb, x, y);
            fb.draw_capsule_seg_aa(bx + 66, by + 84, bx + 98, by + 74, 7, ink, 230);
            fb.draw_capsule_seg_aa(bx + 158, by + 74, bx + 190, by + 84, 7, ink, 230);
            fb.draw_circle_aa_alpha(c2x + 11, c2y + 13, 3, ink, 255);
            fb.draw_circle_aa_alpha(c2x + 21, c2y + 13, 3, ink, 255);
            fb.draw_arc_aa(bx + 128, by + 208, 46, 11, (-200, -150), (200, -150), false, ink, 255);
            // Falling azure teardrop
            fb.fill_ellipse_aa(bx + 188, by + 156, 16, 26, blue, 255);
            fb.draw_circle_aa_alpha(c2x + 23, c2y + 19, 2, Color::rgb(196, 240, 255), 220);
        }
        // 7: 😡 Pouting Face
        7 => {
            let cx2 = c2x + 16;
            let cy2 = c2y + 16;
            fb.draw_circle_shaded_aa(
                cx2,
                cy2,
                14,
                Color::rgb(255, 136, 102),
                Color::rgb(236, 54, 44),
                Color::rgb(164, 22, 26),
                255,
            );
            fb.draw_capsule_seg_aa(bx + 62, by + 78, bx + 108, by + 102, 10, ink, 255);
            fb.draw_capsule_seg_aa(bx + 194, by + 78, bx + 148, by + 102, 10, ink, 255);
            fb.draw_circle_aa_alpha(c2x + 11, c2y + 14, 3, ink, 255);
            fb.draw_circle_aa_alpha(c2x + 21, c2y + 14, 3, ink, 255);
            fb.draw_arc_aa(bx + 128, by + 208, 48, 12, (-210, -140), (210, -140), false, ink, 255);
        }
        // 8: 👍 Thumbs Up
        8 => {
            let skin_hi = Color::rgb(255, 232, 130);
            let skin = Color::rgb(255, 202, 56);
            let skin_rim = Color::rgb(208, 132, 18);
            // Blue sleeve cuff on left
            fb.fill_rounded_rect_alpha(x + 1, y + 6, 4, 8, 1, Color::rgb(37, 99, 235), 255);
            fb.fill_rect_alpha(x + 2, y + 7, 2, 6, Color::rgb(147, 197, 253), 180);
            // Upright thumb
            fb.draw_capsule_seg_aa(bx + 114, by + 98, bx + 126, by + 34, 22, skin_rim, 255);
            fb.draw_capsule_seg_aa(bx + 114, by + 96, bx + 126, by + 36, 16, skin_hi, 255);
            // Curled fist palm
            fb.fill_rounded_rect_alpha(x + 5, y + 6, 9, 8, 3, skin, 255);
            fb.draw_rounded_rect_outline_alpha(x + 5, y + 6, 9, 8, 3, skin_rim, 210);
            fb.draw_capsule_seg_aa(bx + 150, by + 128, bx + 206, by + 128, 7, skin_rim, 140);
            fb.draw_capsule_seg_aa(bx + 150, by + 162, bx + 202, by + 162, 7, skin_rim, 140);
        }
        // 9: 👏 Clapping Hands
        9 => {
            let skin = Color::rgb(255, 206, 62);
            let rim = Color::rgb(208, 132, 18);
            let ray = Color::rgb(249, 115, 22);
            // Motion rays at top
            fb.draw_capsule_seg_aa(bx + 54, by + 20, bx + 72, by + 44, 8, ray, 240);
            fb.draw_capsule_seg_aa(bx + 128, by + 14, bx + 128, by + 40, 8, ray, 240);
            fb.draw_capsule_seg_aa(bx + 202, by + 20, bx + 184, by + 44, 8, ray, 240);
            // Back palm + front palm
            fb.draw_capsule_seg_aa(bx + 86, by + 196, bx + 148, by + 78, 36, rim, 255);
            fb.draw_capsule_seg_aa(bx + 86, by + 196, bx + 148, by + 78, 28, Color::rgb(245, 178, 42), 255);
            fb.draw_capsule_seg_aa(bx + 132, by + 210, bx + 192, by + 104, 34, rim, 255);
            fb.draw_capsule_seg_aa(bx + 132, by + 210, bx + 192, by + 104, 26, skin, 255);
        }
        // 10: 🙏 Folded Hands
        10 => {
            let skin = Color::rgb(255, 206, 62);
            let rim = Color::rgb(204, 130, 20);
            let cuff = Color::rgb(37, 99, 235);
            fb.draw_capsule_seg_aa(bx + 128, by + 16, bx + 128, by + 34, 7, Color::rgb(250, 204, 21), 220);
            fb.draw_capsule_seg_aa(bx + 76, by + 28, bx + 92, by + 44, 6, Color::rgb(250, 204, 21), 200);
            fb.draw_capsule_seg_aa(bx + 180, by + 28, bx + 164, by + 44, 6, Color::rgb(250, 204, 21), 200);
            fb.fill_rounded_triangle_aa(
                (bx + 124, by + 56),
                (bx + 52, by + 192),
                (bx + 124, by + 192),
                12,
                skin,
                255,
            );
            fb.fill_rounded_triangle_aa(
                (bx + 132, by + 56),
                (bx + 132, by + 192),
                (bx + 204, by + 192),
                12,
                Color::rgb(245, 186, 46),
                255,
            );
            fb.draw_capsule_seg_aa(bx + 128, by + 56, bx + 128, by + 194, 7, rim, 220);
            fb.fill_rounded_rect_alpha(x + 2, y + 12, 5, 3, 1, cuff, 255);
            fb.fill_rounded_rect_alpha(x + 9, y + 12, 5, 3, 1, cuff, 255);
        }
        // 11: ❤️ Red Heart
        11 => {
            let hi = Color::rgb(255, 138, 152);
            let mid = Color::rgb(236, 44, 68);
            let rim = Color::rgb(168, 18, 42);
            fb.draw_circle_shaded_aa(c2x + 11, c2y + 11, 8, hi, mid, rim, 255);
            fb.draw_circle_shaded_aa(c2x + 21, c2y + 11, 8, hi, mid, rim, 255);
            fb.fill_triangle_aa(
                (bx + 30, by + 104),
                (bx + 226, by + 104),
                (bx + 128, by + 232),
                mid,
                255,
            );
            fb.draw_circle_aa_alpha(c2x + 9, c2y + 9, 2, white, 210);
        }
        // 12: 🔥 Fire
        12 => {
            let outer = Color::rgb(234, 88, 12);
            let mid = Color::rgb(251, 146, 60);
            let core = Color::rgb(254, 240, 138);
            fb.fill_ellipse_aa(bx + 128, by + 162, 82, 74, outer, 255);
            fb.fill_triangle_aa((bx + 54, by + 150), (bx + 198, by + 150), (bx + 122, by + 20), outer, 255);
            fb.fill_triangle_aa((bx + 124, by + 154), (bx + 206, by + 154), (bx + 178, by + 64), outer, 255);
            fb.fill_ellipse_aa(bx + 128, by + 172, 54, 52, mid, 255);
            fb.fill_triangle_aa((bx + 82, by + 166), (bx + 172, by + 166), (bx + 128, by + 76), mid, 255);
            fb.fill_ellipse_aa(bx + 128, by + 186, 30, 32, core, 255);
        }
        // 13: ✨ Sparkles
        13 => {
            let gold = Color::rgb(250, 204, 21);
            let amber = Color::rgb(217, 119, 6);
            // Main 4-point star
            fb.fill_triangle_aa((bx + 92, by + 24), (bx + 68, by + 124), (bx + 116, by + 124), gold, 255);
            fb.fill_triangle_aa((bx + 92, by + 224), (bx + 68, by + 124), (bx + 116, by + 124), gold, 255);
            fb.fill_triangle_aa((bx + 16, by + 124), (bx + 92, by + 100), (bx + 92, by + 148), amber, 255);
            fb.fill_triangle_aa((bx + 168, by + 124), (bx + 92, by + 100), (bx + 92, by + 148), gold, 255);
            fb.draw_circle_aa_alpha(c2x + 11, c2y + 15, 3, white, 240);
            // Upper-right & lower-right companion sparkles
            fb.draw_capsule_seg_aa(bx + 196, by + 30, bx + 196, by + 78, 10, gold, 255);
            fb.draw_capsule_seg_aa(bx + 172, by + 54, bx + 220, by + 54, 10, gold, 255);
            fb.draw_capsule_seg_aa(bx + 200, by + 150, bx + 200, by + 204, 10, gold, 255);
            fb.draw_capsule_seg_aa(bx + 174, by + 177, bx + 226, by + 177, 10, gold, 255);
        }
        // 14: 🎉 Party Popper
        14 => {
            fb.fill_rounded_triangle_aa(
                (bx + 28, by + 226),
                (bx + 96, by + 84),
                (bx + 172, by + 160),
                8,
                Color::rgb(245, 158, 11),
                255,
            );
            fb.draw_capsule_seg_aa(bx + 64, by + 154, bx + 108, by + 198, 9, Color::rgb(253, 224, 71), 240);
            fb.draw_capsule_seg_aa(bx + 92, by + 116, bx + 140, by + 164, 9, Color::rgb(239, 68, 68), 240);
            // Bursting confetti streamers
            fb.draw_capsule_seg_aa(bx + 132, by + 94, bx + 172, by + 44, 10, red, 255);
            fb.draw_capsule_seg_aa(bx + 164, by + 118, bx + 224, by + 90, 10, blue, 255);
            fb.draw_circle_aa_alpha(c2x + 13, c2y + 4, 3, Color::rgb(34, 197, 94), 255);
            fb.draw_circle_aa_alpha(c2x + 26, c2y + 5, 3, Color::rgb(168, 85, 247), 255);
            fb.draw_circle_aa_alpha(c2x + 27, c2y + 20, 3, Color::rgb(250, 204, 21), 255);
        }
        // 15: 💯 Hundred Points
        15 => {
            let c = Color::rgb(239, 48, 56);
            // "1"
            fb.draw_capsule_seg_aa(bx + 42, by + 44, bx + 42, by + 140, 13, c, 255);
            fb.draw_capsule_seg_aa(bx + 26, by + 58, bx + 42, by + 44, 10, c, 255);
            // "0" #1
            fb.draw_ring_aa(c2x + 14, c2y + 11, 7, 3, c, 255);
            // "0" #2
            fb.draw_ring_aa(c2x + 25, c2y + 11, 7, 3, c, 255);
            // Double underline
            fb.draw_capsule_seg_aa(bx + 26, by + 186, bx + 230, by + 178, 11, c, 255);
            fb.draw_capsule_seg_aa(bx + 36, by + 220, bx + 220, by + 214, 11, c, 255);
        }
        // 16: 💻 Laptop
        16 => {
            fb.fill_rounded_rect_alpha(x + 2, y + 2, 12, 9, 2, Color::rgb(71, 85, 105), 255);
            fb.fill_rounded_rect_alpha(x + 3, y + 3, 10, 7, 1, Color::rgb(14, 165, 233), 255);
            fb.fill_rect_alpha(x + 4, y + 4, 4, 1, white, 235);
            fb.fill_rect_alpha(x + 6, y + 6, 5, 1, Color::rgb(186, 230, 253), 235);
            fb.fill_rect_alpha(x + 4, y + 8, 6, 1, Color::rgb(125, 211, 252), 210);
            // Metallic base deck
            fb.fill_rounded_rect_alpha(x + 0, y + 11, 16, 3, 1, Color::rgb(203, 213, 225), 255);
            fb.fill_rect_alpha(x + 5, y + 12, 6, 1, Color::rgb(100, 116, 139), 220);
        }
        // 17: 📱 Mobile Phone
        17 => {
            fb.fill_rounded_rect_alpha(x + 3, y + 1, 10, 14, 2, Color::rgb(51, 65, 85), 255);
            fb.fill_rounded_gradient_v(
                x + 4,
                y + 2,
                8,
                12,
                1,
                Color::rgb(14, 165, 233),
                Color::rgb(99, 102, 241),
            );
            // Dynamic Island pill & home bar
            fb.fill_rect_alpha(x + 6, y + 3, 4, 1, Color::rgb(15, 23, 42), 255);
            fb.fill_rect_alpha(x + 6, y + 12, 4, 1, white, 220);
        }
        // 18: 📁 File Folder
        18 => {
            fb.fill_rounded_rect_alpha(x + 1, y + 2, 7, 4, 1, Color::rgb(217, 130, 0), 255);
            fb.fill_rounded_rect_alpha(x + 1, y + 4, 14, 10, 2, Color::rgb(255, 202, 40), 255);
            fb.fill_rect_alpha(x + 2, y + 5, 12, 1, Color::rgb(255, 243, 180), 220);
            fb.draw_rounded_rect_outline_alpha(x + 1, y + 4, 14, 10, 2, Color::rgb(196, 116, 0), 220);
        }
        // 19: 🔒 Locked
        19 => {
            fb.draw_arc_aa(
                bx + 128,
                by + 92,
                50,
                14,
                (-256, 0),
                (256, 0),
                false,
                Color::rgb(148, 163, 184),
                255,
            );
            fb.draw_capsule_seg_aa(bx + 78, by + 92, bx + 78, by + 124, 14, Color::rgb(148, 163, 184), 255);
            fb.draw_capsule_seg_aa(bx + 178, by + 92, bx + 178, by + 124, 14, Color::rgb(148, 163, 184), 255);
            fb.fill_rounded_rect_alpha(x + 2, y + 7, 12, 8, 2, Color::rgb(245, 180, 12), 255);
            fb.draw_rounded_rect_outline_alpha(x + 2, y + 7, 12, 8, 2, Color::rgb(180, 112, 0), 220);
            fb.draw_circle_aa_alpha(c2x + 16, c2y + 21, 3, Color::rgb(38, 50, 56), 255);
            fb.fill_rect_alpha(x + 7, y + 11, 2, 3, Color::rgb(38, 50, 56), 255);
        }
        // 20: 🎵 Musical Note
        20 => {
            let mag = Color::rgb(225, 29, 116);
            let pink = Color::rgb(251, 113, 133);
            fb.draw_capsule_seg_aa(bx + 92, by + 40, bx + 206, by + 24, 16, mag, 255);
            fb.draw_capsule_seg_aa(bx + 92, by + 40, bx + 92, by + 190, 12, mag, 255);
            fb.draw_capsule_seg_aa(bx + 204, by + 26, bx + 204, by + 172, 12, mag, 255);
            fb.fill_ellipse_aa(bx + 72, by + 196, 34, 24, mag, 255);
            fb.fill_ellipse_aa(bx + 184, by + 178, 34, 24, mag, 255);
            fb.draw_circle_aa_alpha(c2x + 8, c2y + 24, 2, pink, 220);
            fb.draw_circle_aa_alpha(c2x + 22, c2y + 21, 2, pink, 220);
        }
        // 21: 📷 Camera
        21 => {
            fb.fill_rounded_rect_alpha(x + 5, y + 2, 6, 3, 1, Color::rgb(100, 116, 139), 255);
            fb.fill_rounded_rect_alpha(x + 1, y + 4, 14, 10, 2, Color::rgb(71, 85, 105), 255);
            fb.fill_rect_alpha(x + 2, y + 5, 12, 2, Color::rgb(203, 213, 225), 230);
            fb.draw_circle_aa_alpha(c2x + 25, c2y + 11, 2, red, 255);
            fb.draw_circle_shaded_aa(
                c2x + 16,
                c2y + 19,
                7,
                Color::rgb(125, 211, 252),
                Color::rgb(14, 116, 144),
                Color::rgb(15, 23, 42),
                255,
            );
            fb.draw_circle_aa_alpha(c2x + 16, c2y + 19, 3, Color::rgb(15, 23, 42), 255);
            fb.draw_circle_aa_alpha(c2x + 14, c2y + 17, 1, white, 240);
        }
        // 22: 📧 E-Mail
        22 => {
            fb.fill_rounded_rect_alpha(x + 1, y + 3, 14, 10, 2, white, 255);
            fb.draw_rounded_rect_outline_alpha(x + 1, y + 3, 14, 10, 2, Color::rgb(59, 130, 246), 240);
            fb.draw_capsule_seg_aa(bx + 32, by + 64, bx + 128, by + 138, 10, Color::rgb(37, 99, 235), 255);
            fb.draw_capsule_seg_aa(bx + 224, by + 64, bx + 128, by + 138, 10, Color::rgb(37, 99, 235), 255);
            fb.draw_capsule_seg_aa(bx + 34, by + 188, bx + 94, by + 138, 7, Color::rgb(148, 163, 184), 200);
            fb.draw_capsule_seg_aa(bx + 222, by + 188, bx + 162, by + 138, 7, Color::rgb(148, 163, 184), 200);
        }
        // 23: 📅 Calendar
        23 => {
            fb.fill_rounded_rect_alpha(x + 1, y + 2, 14, 13, 2, white, 255);
            fb.fill_rounded_rect_alpha(x + 1, y + 2, 14, 4, 2, red, 255);
            fb.fill_rect_alpha(x + 4, y + 1, 2, 3, Color::rgb(100, 116, 139), 255);
            fb.fill_rect_alpha(x + 10, y + 1, 2, 3, Color::rgb(100, 116, 139), 255);
            fb.draw_rounded_rect_outline_alpha(x + 1, y + 2, 14, 13, 2, Color::rgb(148, 163, 184), 200);
            for gy in 0..3usize {
                for gx in 0..3usize {
                    let dot = if gx == 1 && gy == 1 { red } else { Color::rgb(59, 130, 246) };
                    fb.fill_rect_alpha(x + 3 + gx * 4, y + 7 + gy * 2, 2, 1, dot, 240);
                }
            }
        }
        // 24: ☀️ Sun
        24 => {
            let ray = Color::rgb(249, 115, 22);
            let dirs: [(i64, i64); 8] = [
                (0, -104), (74, -74), (104, 0), (74, 74),
                (0, 104), (-74, 74), (-104, 0), (-74, -74),
            ];
            for &(dx, dy) in &dirs {
                let x0 = bx + 128 + (dx * 58) / 100;
                let y0 = by + 128 + (dy * 58) / 100;
                let x1 = bx + 128 + dx;
                let y1 = by + 128 + dy;
                fb.draw_capsule_seg_aa(x0, y0, x1, y1, 10, ray, 255);
            }
            fb.draw_circle_shaded_aa(
                c2x + 16,
                c2y + 16,
                9,
                Color::rgb(255, 251, 200),
                Color::rgb(253, 224, 71),
                Color::rgb(245, 158, 11),
                255,
            );
        }
        // 25: 🌙 Crescent Moon
        25 => {
            // Crescent constructed from thick golden arc + twinkling star
            fb.draw_arc_aa(
                bx + 132,
                by + 128,
                72,
                26,
                (110, -230),
                (110, 230),
                true,
                Color::rgb(250, 204, 21),
                255,
            );
            fb.draw_arc_aa(
                bx + 124,
                by + 124,
                68,
                14,
                (90, -235),
                (90, 235),
                true,
                Color::rgb(254, 243, 199),
                190,
            );
            fb.draw_circle_aa_alpha(c2x + 24, c2y + 11, 2, white, 240);
            fb.draw_circle_aa_alpha(c2x + 21, c2y + 18, 2, Color::rgb(254, 240, 138), 210);
        }
        // 26: 🌈 Rainbow
        26 => {
            let cx = bx + 128;
            let cy = by + 206;
            fb.draw_arc_aa(cx, cy, 104, 12, (-256, 0), (256, 0), false, red, 255);
            fb.draw_arc_aa(cx, cy, 84, 12, (-256, 0), (256, 0), false, Color::rgb(250, 204, 21), 255);
            fb.draw_arc_aa(cx, cy, 64, 12, (-256, 0), (256, 0), false, Color::rgb(34, 197, 94), 255);
            fb.draw_arc_aa(cx, cy, 44, 11, (-256, 0), (256, 0), false, blue, 255);
            // Soft cloud puffs at feet
            fb.draw_circle_aa_alpha(c2x + 5, c2y + 25, 4, white, 245);
            fb.draw_circle_aa_alpha(c2x + 27, c2y + 25, 4, white, 245);
        }
        // 27: ⚡ High Voltage
        27 => {
            let gold = Color::rgb(250, 204, 21);
            let hi = Color::rgb(254, 249, 195);
            let edge = Color::rgb(217, 119, 6);
            fb.fill_triangle_aa((bx + 158, by + 16), (bx + 44, by + 140), (bx + 144, by + 136), edge, 255);
            fb.fill_triangle_aa((bx + 152, by + 24), (bx + 54, by + 136), (bx + 142, by + 132), gold, 255);
            fb.fill_triangle_aa((bx + 112, by + 122), (bx + 210, by + 118), (bx + 94, by + 240), edge, 255);
            fb.fill_triangle_aa((bx + 114, by + 126), (bx + 200, by + 122), (bx + 100, by + 232), gold, 255);
            fb.draw_capsule_seg_aa(bx + 142, by + 44, bx + 92, by + 114, 7, hi, 200);
        }
        // 28: ✅ Check Mark
        28 => {
            fb.fill_rounded_gradient_v(
                x + 1,
                y + 1,
                14,
                14,
                3,
                Color::rgb(52, 211, 153),
                Color::rgb(22, 163, 74),
            );
            fb.draw_rounded_rect_outline_alpha(x + 1, y + 1, 14, 14, 3, Color::rgb(21, 128, 61), 220);
            fb.draw_capsule_seg_aa(bx + 62, by + 136, bx + 108, by + 182, 15, white, 255);
            fb.draw_capsule_seg_aa(bx + 108, by + 182, bx + 196, by + 84, 15, white, 255);
        }
        // 29: ⚠️ Warning
        29 => {
            fb.fill_rounded_triangle_aa(
                (bx + 128, by + 28),
                (bx + 28, by + 220),
                (bx + 228, by + 220),
                14,
                Color::rgb(250, 204, 21),
                255,
            );
            fb.draw_capsule_seg_aa(bx + 128, by + 84, bx + 128, by + 156, 14, ink, 255);
            fb.draw_circle_aa_alpha(c2x + 16, c2y + 24, 3, ink, 255);
        }
        // 30: ⚙️ Gear
        30 => {
            let rim = Color::rgb(71, 85, 105);
            let body = Color::rgb(148, 163, 184);
            let hi = Color::rgb(226, 232, 240);
            for &(dx, dy) in &[(0, -96), (68, -68), (96, 0), (68, 68)] {
                fb.draw_capsule_seg_aa(bx + 128 - dx, by + 128 - dy, bx + 128 + dx, by + 128 + dy, 22, rim, 255);
                fb.draw_capsule_seg_aa(bx + 128 - dx, by + 128 - dy, bx + 128 + dx, by + 128 + dy, 15, body, 255);
            }
            fb.draw_circle_shaded_aa(c2x + 16, c2y + 16, 10, hi, body, rim, 255);
            fb.draw_circle_aa_alpha(c2x + 16, c2y + 16, 4, Color::rgb(30, 41, 59), 255);
            fb.draw_ring_aa(c2x + 16, c2y + 16, 5, 4, hi, 180);
        }
        // 31: 🚀 Rocket
        31 => {
            // Tail fins
            fb.fill_triangle_aa((bx + 64, by + 140), (bx + 36, by + 188), (bx + 94, by + 178), red, 255);
            fb.fill_triangle_aa((bx + 116, by + 190), (bx + 70, by + 220), (bx + 104, by + 162), red, 255);
            // Exhaust flame
            fb.fill_triangle_aa((bx + 54, by + 182), (bx + 76, by + 204), (bx + 22, by + 234), Color::rgb(249, 115, 22), 255);
            fb.draw_circle_aa_alpha(c2x + 7, c2y + 25, 3, Color::rgb(253, 224, 71), 240);
            // Fuselage
            fb.draw_capsule_seg_aa(bx + 76, by + 180, bx + 194, by + 62, 34, Color::rgb(241, 245, 249), 255);
            // Red nose cone
            fb.fill_triangle_aa((bx + 158, by + 44), (bx + 212, by + 98), (bx + 228, by + 28), red, 255);
            // Cyan porthole
            fb.draw_circle_shaded_aa(
                c2x + 18,
                c2y + 14,
                5,
                Color::rgb(186, 230, 253),
                Color::rgb(14, 165, 233),
                Color::rgb(3, 105, 161),
                255,
            );
        }
        _ => {}
    }
}

// ============================================================================
// Cross-Window Drag & Drop Session (`DragDropManager`)
// ============================================================================

/// Payload carried during an active cross-window Drag & Drop session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DragPayload {
    pub source_win_id: u32,
    pub mime_type: String,
    pub data: Vec<u8>,
    pub label: String,
}

/// Manages active cross-window Drag & Drop state, cursor tracking, and drop completion.
#[derive(Debug, Clone)]
pub struct DragDropManager {
    active: Option<DragPayload>,
    cursor_x: i32,
    cursor_y: i32,
    last_drop_target: Option<u32>,
    completed_drops: u64,
    cancelled_drops: u64,
}

impl Default for DragDropManager {
    fn default() -> Self {
        Self::new()
    }
}

impl DragDropManager {
    /// Creates an idle Drag & Drop manager.
    pub const fn new() -> Self {
        Self {
            active: None,
            cursor_x: 0,
            cursor_y: 0,
            last_drop_target: None,
            completed_drops: 0,
            cancelled_drops: 0,
        }
    }

    /// Starts a drag session carrying `payload` from initial pointer coordinates `(start_x, start_y)`.
    pub fn begin_drag(&mut self, payload: DragPayload, start_x: i32, start_y: i32) {
        self.active = Some(payload);
        self.cursor_x = start_x;
        self.cursor_y = start_y;
    }

    /// Updates the pointer coordinates while a drag session is active.
    pub fn update_cursor(&mut self, x: i32, y: i32) {
        self.cursor_x = x;
        self.cursor_y = y;
    }

    /// Returns the most recently tracked drag cursor coordinates `(x, y)`.
    #[inline]
    pub const fn cursor_position(&self) -> (i32, i32) {
        (self.cursor_x, self.cursor_y)
    }

    /// Returns a reference to the active drag payload, if any.
    #[inline]
    pub fn active_payload(&self) -> Option<&DragPayload> {
        self.active.as_ref()
    }

    /// Completes the active drag session on `target_win_id`, consuming and returning its payload.
    pub fn complete_drop(&mut self, target_win_id: u32) -> Option<DragPayload> {
        let payload = self.active.take()?;
        self.last_drop_target = Some(target_win_id);
        self.completed_drops = self.completed_drops.saturating_add(1);
        Some(payload)
    }

    /// Cancels any active drag session. Returns `true` if an active drag was cancelled.
    pub fn cancel_drag(&mut self) -> bool {
        if self.active.take().is_some() {
            self.cancelled_drops = self.cancelled_drops.saturating_add(1);
            true
        } else {
            false
        }
    }

    /// Returns `true` if a drag session is currently in flight.
    #[inline]
    pub fn is_active(&self) -> bool {
        self.active.is_some()
    }

    /// Returns the target window ID of the last completed drop, if any.
    #[inline]
    pub const fn last_drop_target(&self) -> Option<u32> {
        self.last_drop_target
    }

    /// Returns `(completed_drops, cancelled_drops)` counters.
    #[inline]
    pub const fn stats(&self) -> (u64, u64) {
        (self.completed_drops, self.cancelled_drops)
    }
}

// ============================================================================
// 20-Slot Clipboard History Ring (`ClipboardHistory`)
// ============================================================================

/// A single entry stored in [`ClipboardHistory`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClipboardItem {
    pub id: u64,
    pub mime: String,
    pub text: String,
    pub pinned: bool,
}

/// 20-slot newest-first clipboard history ring with consecutive deduplication and pin preservation.
#[derive(Debug, Clone)]
pub struct ClipboardHistory {
    items: Vec<ClipboardItem>,
    next_id: u64,
}

impl Default for ClipboardHistory {
    fn default() -> Self {
        Self::new()
    }
}

impl ClipboardHistory {
    /// Creates an empty 20-slot clipboard history ring.
    pub const fn new() -> Self {
        Self {
            items: Vec::new(),
            next_id: 1,
        }
    }

    /// Pushes a new clip onto the top of the ring, returning its entry ID.
    ///
    /// - Consecutive identical clips (same `mime` and `text` as [`latest`](Self::latest)) are
    ///   deduplicated and return the existing top entry's ID without inserting a duplicate.
    /// - When the ring reaches [`MAX_CLIPBOARD_HISTORY`], the oldest unpinned entry is evicted
    ///   so pinned items survive arbitrarily many wraparounds.
    /// - If all 20 slots are pinned, returns `0` without evicting any pinned item.
    pub fn push(&mut self, mime: &str, text: &str) -> u64 {
        if let Some(top) = self.items.first() {
            if top.mime == mime && top.text == text {
                return top.id;
            }
        }

        if self.items.len() >= MAX_CLIPBOARD_HISTORY {
            let Some(evict_idx) = self.items.iter().rposition(|item| !item.pinned) else {
                return 0;
            };
            self.items.remove(evict_idx);
        }

        let id = self.next_id;
        self.next_id = self.next_id.wrapping_add(1);
        if self.next_id == 0 {
            self.next_id = 1;
        }

        self.items.insert(
            0,
            ClipboardItem {
                id,
                mime: String::from(mime),
                text: String::from(text),
                pinned: false,
            },
        );
        id
    }

    /// Returns the newest clipboard history entry, if any.
    #[inline]
    pub fn latest(&self) -> Option<&ClipboardItem> {
        self.items.first()
    }

    /// Returns all retained clipboard entries ordered newest-first.
    #[inline]
    pub fn list(&self) -> &[ClipboardItem] {
        &self.items
    }

    /// Returns the number of stored entries (`<= MAX_CLIPBOARD_HISTORY`).
    #[inline]
    pub fn len(&self) -> usize {
        self.items.len()
    }

    /// Returns `true` if no clipboard entries are stored.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// Pins entry `id` so it is preserved across wraparound eviction and [`clear_unpinned`](Self::clear_unpinned).
    pub fn pin(&mut self, id: u64) -> bool {
        if let Some(item) = self.items.iter_mut().find(|item| item.id == id) {
            item.pinned = true;
            true
        } else {
            false
        }
    }

    /// Unpins entry `id`. Returns `true` if found.
    pub fn unpin(&mut self, id: u64) -> bool {
        if let Some(item) = self.items.iter_mut().find(|item| item.id == id) {
            item.pinned = false;
            true
        } else {
            false
        }
    }

    /// Promotes entry `id` to the top (`index 0`) of the history ring and returns a reference to it.
    pub fn select_to_top(&mut self, id: u64) -> Option<&ClipboardItem> {
        let idx = self.items.iter().position(|item| item.id == id)?;
        if idx > 0 {
            let item = self.items.remove(idx);
            self.items.insert(0, item);
        }
        self.items.first()
    }

    /// Removes all unpinned entries while keeping pinned entries in their existing order.
    /// Returns the number of entries removed.
    pub fn clear_unpinned(&mut self) -> usize {
        let before = self.items.len();
        self.items.retain(|item| item.pinned);
        before - self.items.len()
    }
}

// ============================================================================
// Self-Test
// ============================================================================

/// Verifies Unicode BiDi shaping, kerning, ligatures, variable font weight, 16x16 color emoji
/// rendering, cross-window Drag & Drop, and 20-slot pin-preserving clipboard history.
pub fn richtext_selftest() -> bool {
    // 1. Kerning pairs (AV, To, Wa) must tighten advances relative to isolated glyphs.
    let single_a = shape_text("A", 16, 400);
    let pair_av = shape_text("AV", 16, 400);
    let single_t = shape_text("T", 16, 400);
    let pair_to = shape_text("To", 16, 400);
    let single_w = shape_text("W", 16, 400);
    let pair_wa = shape_text("Wa", 16, 400);
    if single_a.len() != 1
        || pair_av.len() != 2
        || pair_av[0].advance >= single_a[0].advance
        || pair_av[1].x_offset != pair_av[0].advance
        || single_t.len() != 1
        || pair_to.len() != 2
        || pair_to[0].advance >= single_t[0].advance
        || single_w.len() != 1
        || pair_wa.len() != 2
        || pair_wa[0].advance >= single_w[0].advance
    {
        return false;
    }

    // 2. Ligature folding (fi, fl).
    let lig = shape_text("fi fl", 16, 400);
    if lig.len() != 3 || lig[0].codepoint != '\u{FB01}' || lig[2].codepoint != '\u{FB02}' {
        return false;
    }

    // 3. BiDi RTL detection and visual reversal (Hebrew + Arabic) and mixed LTR+RTL.
    let hebrew = "שלום";
    let arabic = "مرحبا";
    if detect_direction(hebrew) != TextDirection::Rtl
        || detect_direction(arabic) != TextDirection::Rtl
        || detect_direction("WMOS") != TextDirection::Ltr
    {
        return false;
    }
    let shaped_heb = shape_text(hebrew, 16, 400);
    let heb_rev: Vec<char> = hebrew.chars().rev().collect();
    if shaped_heb.len() != heb_rev.len() {
        return false;
    }
    let mut prev_x = -1i32;
    for (g, &expected_ch) in shaped_heb.iter().zip(heb_rev.iter()) {
        if g.codepoint != expected_ch || !g.rtl || g.x_offset <= prev_x || g.advance <= 0 {
            return false;
        }
        prev_x = g.x_offset;
    }
    let shaped_arb = shape_text(arabic, 16, 400);
    if shaped_arb.len() != 5 || !shaped_arb.iter().all(|g| g.rtl) {
        return false;
    }

    // 4. Multilingual rich line: Latin + CJK + RTL + Color Emoji (including U+FE0F selector).
    let rich = shape_text("AV fi 你好 שלום 😀 ⚙️ ⚠️", 16, 400);
    let shaped_count = rich.len();
    let has_cjk = rich.iter().any(|g| g.codepoint == '你' && g.advance >= 16);
    let has_rtl = rich.iter().any(|g| g.rtl);
    let emoji_glyphs = rich.iter().filter(|g| g.is_emoji).count();
    if !has_cjk || !has_rtl || emoji_glyphs != 3 {
        return false;
    }

    // 5. Variable font weight advance scaling and bitmap row synthesis (300 < 400 < 700 < 900).
    let adv_300 = shape_text("H", 16, 300)[0].advance;
    let adv_400 = shape_text("H", 16, 400)[0].advance;
    let adv_700 = shape_text("H", 16, 700)[0].advance;
    let adv_900 = shape_text("H", 16, 900)[0].advance;
    if !(adv_300 < adv_400 && adv_400 < adv_700 && adv_700 < adv_900) {
        return false;
    }
    let row_300 = synthesize_weight_row(0x18, 300);
    let row_400 = synthesize_weight_row(0x18, 400);
    let row_700 = synthesize_weight_row(0x18, 700);
    let row_900 = synthesize_weight_row(0x18, 900);
    if !(row_300.count_ones() < row_400.count_ones()
        && row_400 == 0x0018
        && row_400.count_ones() < row_700.count_ones()
        && row_700.count_ones() < row_900.count_ones())
    {
        return false;
    }
    // Thinning must never erase an isolated 1-pixel stem.
    if synthesize_weight_row(0x10, 300) != 0x0010 {
        return false;
    }

    // 6. 16x16 Color Emoji Atlas rendering for all 8 emojis + rejection of non-emoji.
    let mut canvas = vec![0u32; 32 * 32];
    if render_color_emoji('A', &mut canvas, 32, 4, 4) {
        return false;
    }
    for &emoji_ch in &SUPPORTED_EMOJIS {
        canvas.fill(0);
        if !render_color_emoji(emoji_ch, &mut canvas, 32, 4, 4) {
            return false;
        }
        let mut inside_lit = 0usize;
        let mut outside_lit = 0usize;
        for py in 0..32usize {
            for px in 0..32usize {
                let pixel = canvas[py * 32 + px];
                let in_tile = (4..20).contains(&px) && (4..20).contains(&py);
                if in_tile {
                    if (pixel & 0xFF00_0000) == 0xFF00_0000 && (pixel & 0x00FF_FFFF) != 0 {
                        inside_lit += 1;
                    }
                } else if pixel != 0 {
                    outside_lit += 1;
                }
            }
        }
        if inside_lit < 32 || outside_lit != 0 {
            return false;
        }
    }

    // 7. Cross-window Drag & Drop lifecycle (begin -> move -> drop, plus cancel).
    let mut dnd = DragDropManager::new();
    if dnd.is_active() || dnd.complete_drop(2).is_some() {
        return false;
    }
    dnd.begin_drag(
        DragPayload {
            source_win_id: 1,
            mime_type: String::from("text/plain"),
            data: b"wmos-payload".to_vec(),
            label: String::from("note.txt"),
        },
        120,
        80,
    );
    dnd.update_cursor(460, 310);
    if !dnd.is_active() || dnd.cursor_position() != (460, 310) {
        return false;
    }
    let Some(dropped) = dnd.complete_drop(5) else {
        return false;
    };
    if dnd.is_active()
        || dropped.source_win_id != 1
        || dropped.mime_type != "text/plain"
        || dropped.data != b"wmos-payload"
        || dropped.label != "note.txt"
        || dnd.last_drop_target() != Some(5)
    {
        return false;
    }
    dnd.begin_drag(
        DragPayload {
            source_win_id: 3,
            mime_type: String::from("application/octet-stream"),
            data: vec![1, 2, 3],
            label: String::from("blob"),
        },
        10,
        10,
    );
    if !dnd.cancel_drag() || dnd.is_active() || dnd.complete_drop(6).is_some() {
        return false;
    }

    // 8. 20-slot Clipboard History ring: dedup, wraparound pin preservation, select_to_top, clear_unpinned.
    let mut hist = ClipboardHistory::new();
    let pinned_id = hist.push("text/plain", "PINNED_SECRET");
    let dup_id = hist.push("text/plain", "PINNED_SECRET");
    if pinned_id == 0 || dup_id != pinned_id || hist.len() != 1 || !hist.pin(pinned_id) {
        return false;
    }
    for n in 1..=25u32 {
        let mut s = String::from("clip-");
        let tens = ((n / 10) as u8) + b'0';
        let ones = ((n % 10) as u8) + b'0';
        s.push(tens as char);
        s.push(ones as char);
        let id = hist.push("text/plain", &s);
        if id == 0 {
            return false;
        }
    }
    let hist_count = hist.len();
    if hist_count != MAX_CLIPBOARD_HISTORY {
        return false;
    }
    let pinned_survived = hist
        .list()
        .iter()
        .any(|item| item.id == pinned_id && item.pinned && item.text == "PINNED_SECRET");
    if !pinned_survived {
        return false;
    }
    if hist.latest().map(|i| i.text.as_str()) != Some("clip-25") {
        return false;
    }
    let Some(promoted) = hist.select_to_top(pinned_id) else {
        return false;
    };
    if promoted.id != pinned_id || hist.latest().map(|i| i.id) != Some(pinned_id) {
        return false;
    }
    let removed = hist.clear_unpinned();
    if removed != MAX_CLIPBOARD_HISTORY - 1 || hist.len() != 1 {
        return false;
    }

    serial_println!(
        "[wmos] richtext selftest ok shaped={} emoji=ok dnd=ok clip_hist={}",
        shaped_count,
        hist_count
    );
    true
}

// ============================================================================
// Extended Color Emoji Dispatcher, FontWeight Tiers & RichDragPayload (v92.0.0)
// ============================================================================

/// Returns `true` if `ch` is a supported Unicode color emoji rendered as a multi-color icon
/// instead of a monochrome glyph or tofu box.
///
/// Covers all 32 entries in [`EXTENDED_EMOJIS`], the core Sequoia toolbar/chat set
/// (🌐 📸 🧠 🍎 ⭐ 💬 🔍), and the `U+1F300..=U+1FAFF` and `U+2600..=U+27BF` blocks.
#[inline]
pub fn is_supported_emoji(ch: char) -> bool {
    let cp = ch as u32;
    emoji_index(ch).is_some()
        || matches!(
            cp,
            0x1F300..=0x1FAFF | 0x2600..=0x27BF | 0x2B50
        )
}

/// Blits a scaled copy of an existing 16x16 ARGB emoji bitmap onto `fb` using pure-integer
/// box/nearest-alpha sampling so icons look crisp at arbitrary sizes (`8..=64` px).
fn blit_emoji_bitmap_scaled(fb: &mut Framebuffer, x: usize, y: usize, size: usize, bmp: &[u32; 256]) {
    let fb_w = fb.width();
    let fb_h = fb.height();
    let s = size.max(1);
    for dy in 0..s {
        let py = y.saturating_add(dy);
        if py >= fb_h {
            break;
        }
        let sy = (dy * EMOJI_SIZE) / s;
        for dx in 0..s {
            let px = x.saturating_add(dx);
            if px >= fb_w {
                break;
            }
            let sx = (dx * EMOJI_SIZE) / s;
            let argb = bmp[sy.min(15) * EMOJI_SIZE + sx.min(15)];
            let a = ((argb >> 24) & 0xFF) as u8;
            if a == 0 {
                continue;
            }
            let col = Color::rgb(
                ((argb >> 16) & 0xFF) as u8,
                ((argb >> 8) & 0xFF) as u8,
                (argb & 0xFF) as u8,
            );
            if a == 255 {
                fb.put_pixel(px, py, col);
            } else {
                fb.blend_pixel(px, py, col, a);
            }
        }
    }
}

/// Renders a crisp multi-color shaded mini-icon for `ch` into `[x..x+size, y..y+size)`.
///
/// Handles all 32 [`EXTENDED_EMOJIS`] (native 16x16 SDF path when `size == 16`, integer-scaled
/// palette blit otherwise), dedicated multi-color SDF drawings for 🌐 📸 🧠 🍎 ⭐ 💬 🔍, and
/// a deterministic shaded multi-color badge for any remaining `U+1F300..=U+1FAFF` or
/// `U+2600..=U+27BF` codepoint so emoji text never degrades to tofu boxes.
pub fn draw_color_emoji(fb: &mut Framebuffer, x: usize, y: usize, size: usize, ch: char) -> bool {
    if !is_supported_emoji(ch) {
        return false;
    }
    let s = size.clamp(8, 64);
    if emoji_index(ch).is_some() {
        if s == EMOJI_SIZE {
            draw_emoji_16x16_aa(fb, x, y, ch);
        } else if let Some(bmp) = emoji_bitmap(ch) {
            blit_emoji_bitmap_scaled(fb, x, y, s, &bmp);
        }
        return true;
    }

    let c2x = (x as isize) * 2 + (s as isize);
    let c2y = (y as isize) * 2 + (s as isize);
    let r2 = ((s as isize) - 2).max(4);
    let q = (s / 4).max(2);

    match ch {
        // 🌐 Globe with Meridians
        '\u{1F310}' => {
            fb.draw_circle_shaded_aa(
                c2x,
                c2y,
                r2,
                Color::rgb(122, 214, 255),
                Color::rgb(38, 138, 240),
                Color::rgb(16, 72, 168),
                255,
            );
            fb.draw_ring_aa(c2x, c2y, r2, (r2 - 2).max(1), Color::rgb(220, 244, 255), 220);
            fb.draw_hline(x + 2, y + s / 2, s.saturating_sub(4), Color::rgb(224, 246, 255));
            fb.draw_hline(x + q, y + q + 1, s.saturating_sub(q * 2), Color::rgb(184, 232, 255));
            fb.draw_hline(x + q, y + s.saturating_sub(q + 1), s.saturating_sub(q * 2), Color::rgb(184, 232, 255));
            fb.draw_vline(x + s / 2, y + 2, s.saturating_sub(4), Color::rgb(224, 246, 255));
            fb.draw_ring_aa(c2x, c2y, r2 / 2, (r2 / 2 - 2).max(1), Color::rgb(210, 240, 255), 185);
        }
        // 📸 Camera with Flash
        '\u{1F4F8}' => {
            let body_y = y + q;
            let body_h = s.saturating_sub(q + 2).max(6);
            fb.fill_rounded_rect(x + 1, body_y, s.saturating_sub(2), body_h, 3, Color::rgb(78, 86, 98));
            fb.fill_rounded_rect(x + q + 1, y + 1, s.saturating_sub(q * 2 + 2).max(4), q, 2, Color::rgb(112, 122, 136));
            fb.draw_circle_shaded_aa(
                c2x,
                (body_y as isize) * 2 + (body_h as isize),
                (r2 / 2 + 1).max(3),
                Color::rgb(148, 224, 255),
                Color::rgb(32, 108, 212),
                Color::rgb(20, 32, 62),
                255,
            );
            // Golden flash burst in top-left corner
            fb.draw_circle_aa_alpha((x + q) as isize * 2, (y + q) as isize * 2, 3, Color::rgb(255, 224, 68), 255);
            fb.put_pixel(x + q, y + q, Color::rgb(255, 255, 232));
        }
        // 🧠 Brain
        '\u{1F9E0}' => {
            let lobe_r = (r2 * 5 / 8).max(3);
            let pink_hi = Color::rgb(255, 196, 210);
            let pink_mid = Color::rgb(244, 132, 162);
            let pink_lo = Color::rgb(192, 74, 108);
            fb.draw_circle_shaded_aa(c2x - lobe_r / 2, c2y - 1, lobe_r, pink_hi, pink_mid, pink_lo, 255);
            fb.draw_circle_shaded_aa(c2x + lobe_r / 2, c2y - 1, lobe_r, pink_hi, pink_mid, pink_lo, 255);
            fb.draw_circle_aa_alpha(c2x - lobe_r / 2, c2y + lobe_r / 2, (lobe_r * 2 / 3).max(2), pink_mid, 240);
            fb.draw_circle_aa_alpha(c2x + lobe_r / 2, c2y + lobe_r / 2, (lobe_r * 2 / 3).max(2), pink_mid, 240);
            fb.draw_vline(x + s / 2, y + q, s.saturating_sub(q * 2), pink_lo);
            fb.draw_hline(x + q + 1, y + s / 2, (s / 2).saturating_sub(q + 1), Color::rgb(255, 218, 228));
            fb.draw_hline(x + s / 2 + 1, y + s / 2 - 1, (s / 2).saturating_sub(q + 1), Color::rgb(255, 218, 228));
        }
        // 🍎 Red Apple
        '\u{1F34E}' => {
            let ar = (r2 * 5 / 7).max(4);
            fb.draw_circle_shaded_aa(
                c2x - ar / 3,
                c2y + 2,
                ar,
                Color::rgb(255, 132, 122),
                Color::rgb(232, 42, 54),
                Color::rgb(148, 18, 30),
                255,
            );
            fb.draw_circle_shaded_aa(
                c2x + ar / 3,
                c2y + 2,
                ar,
                Color::rgb(255, 118, 112),
                Color::rgb(218, 34, 48),
                Color::rgb(138, 14, 24),
                255,
            );
            // Stem & green leaf
            fb.draw_vline(x + s / 2, y + 1, q.max(3), Color::rgb(120, 74, 34));
            fb.fill_ellipse_aa(
                (x + s / 2 + q) as i64 * 16,
                (y + 2 + q / 2) as i64 * 16,
                (q as i64) * 14,
                (q as i64) * 8,
                Color::rgb(68, 198, 76),
                255,
            );
            fb.draw_circle_aa_alpha(c2x - ar / 2, c2y - ar / 3, 2, Color::rgb(255, 224, 220), 210);
        }
        // ⭐ Star
        '\u{2B50}' => {
            let cx_i = (x + s / 2) as i64 * 16;
            let cy_i = (y + s / 2) as i64 * 16;
            let outer = (s as i64) * 7;
            let gold = Color::rgb(255, 208, 42);
            let gold_hi = Color::rgb(255, 246, 152);
            let amber = Color::rgb(228, 150, 12);
            fb.fill_triangle_aa(
                (cx_i, cy_i - outer),
                (cx_i - outer * 3 / 5, cy_i + outer * 4 / 5),
                (cx_i + outer * 2 / 5, cy_i + outer / 4),
                gold,
                255,
            );
            fb.fill_triangle_aa(
                (cx_i, cy_i - outer),
                (cx_i + outer * 3 / 5, cy_i + outer * 4 / 5),
                (cx_i - outer * 2 / 5, cy_i + outer / 4),
                gold,
                255,
            );
            fb.fill_triangle_aa(
                (cx_i - outer, cy_i - outer / 5),
                (cx_i + outer, cy_i - outer / 5),
                (cx_i, cy_i + outer * 2 / 5),
                amber,
                255,
            );
            fb.draw_circle_aa_alpha(c2x, c2y - 1, (r2 / 3).max(2), gold_hi, 230);
        }
        // 💬 Speech Balloon
        '\u{1F4AC}' => {
            let bh = s.saturating_sub(q + 1).max(6);
            fb.fill_rounded_rect(x + 1, y + 2, s.saturating_sub(2), bh, 4, Color::rgb(236, 244, 255));
            fb.draw_rounded_rect_outline(x + 1, y + 2, s.saturating_sub(2), bh, 4, Color::rgb(64, 134, 236));
            fb.fill_triangle_aa(
                ((x + q) as i64 * 16, (y + bh) as i64 * 16),
                ((x + q * 2) as i64 * 16, (y + bh) as i64 * 16),
                ((x + q - 1) as i64 * 16, (y + s.saturating_sub(1)) as i64 * 16),
                Color::rgb(236, 244, 255),
                255,
            );
            let dot_y = (y + 2 + bh / 2) as isize * 2;
            let dot_c = Color::rgb(48, 118, 224);
            fb.draw_circle_aa_alpha((x + s / 4 + 1) as isize * 2, dot_y, 2, dot_c, 255);
            fb.draw_circle_aa_alpha(c2x, dot_y, 2, dot_c, 255);
            fb.draw_circle_aa_alpha((x + s * 3 / 4 - 1) as isize * 2, dot_y, 2, dot_c, 255);
        }
        // 🔍 Magnifying Glass
        '\u{1F50D}' => {
            let lr = (r2 * 5 / 9).max(3);
            let lcx = c2x - 2;
            let lcy = c2y - 2;
            fb.draw_circle_shaded_aa(
                lcx,
                lcy,
                lr,
                Color::rgb(218, 246, 255),
                Color::rgb(142, 212, 250),
                Color::rgb(64, 152, 228),
                255,
            );
            fb.draw_ring_aa(lcx, lcy, lr, (lr - 2).max(1), Color::rgb(82, 92, 108), 255);
            fb.draw_capsule_seg_aa(
                (lcx as i64 + lr as i64) * 8,
                (lcy as i64 + lr as i64) * 8,
                (x + s.saturating_sub(2)) as i64 * 16,
                (y + s.saturating_sub(2)) as i64 * 16,
                22,
                Color::rgb(96, 104, 120),
                255,
            );
            fb.draw_circle_aa_alpha(lcx - lr / 3, lcy - lr / 3, 2, Color::rgb(255, 255, 255), 220);
        }
        // Deterministic multi-color shaded orb badge for any other emoji in U+1F300..1FAFF / 2600..27BF
        _ => {
            let h = (ch as u32).wrapping_mul(2_654_435_761);
            let r_base = 88u8.saturating_add(((h >> 24) & 0x7F) as u8);
            let g_base = 88u8.saturating_add(((h >> 16) & 0x7F) as u8);
            let b_base = 88u8.saturating_add(((h >> 8) & 0x7F) as u8);
            let hi = Color::rgb(r_base.saturating_add(64), g_base.saturating_add(64), b_base.saturating_add(64));
            let mid = Color::rgb(r_base, g_base, b_base);
            let lo = Color::rgb(r_base / 2, g_base / 2, b_base / 2);
            fb.draw_circle_shaded_aa(c2x, c2y, r2, hi, mid, lo, 255);
            fb.draw_ring_aa(c2x, c2y, r2, (r2 - 2).max(1), hi, 180);
            // Crisp specular spark inside the orb so it reads clearly as a multi-color icon.
            let sp = (r2 / 3).max(2);
            fb.draw_circle_aa_alpha(c2x - sp, c2y - sp, sp, Color::rgb(255, 255, 255), 220);
            fb.draw_circle_aa_alpha(c2x + sp / 2, c2y + sp / 2, (sp - 1).max(1), Color::rgb(255, 232, 128), 210);
        }
    }
    true
}

/// Named CoreText-style typographic weight tiers for synthetic stem rendering.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FontWeight {
    Regular,
    Medium,
    Semibold,
    Bold,
}

impl FontWeight {
    /// Returns the corresponding CSS numeric weight (`400`, `500`, `600`, `700`).
    #[inline]
    pub const fn to_css_weight(self) -> u16 {
        match self {
            Self::Regular => 400,
            Self::Medium => 500,
            Self::Semibold => 600,
            Self::Bold => 700,
        }
    }

    /// Returns the synthetic horizontal stem dilation offset in pixels.
    #[inline]
    pub const fn stem_dilation_px(self) -> u8 {
        match self {
            Self::Regular | Self::Medium => 0,
            Self::Semibold | Self::Bold => 1,
        }
    }

    /// Returns the Q8 (`256 == 1.0x`) glyph coverage alpha boost factor.
    #[inline]
    pub const fn alpha_boost_q8(self) -> u16 {
        match self {
            Self::Regular => 256,
            Self::Medium => 300,
            Self::Semibold => 328,
            Self::Bold => 372,
        }
    }

    /// Returns the display label for this weight tier.
    #[inline]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Regular => "Regular",
            Self::Medium => "Medium",
            Self::Semibold => "Semibold",
            Self::Bold => "Bold",
        }
    }
}

/// Typed content payload for rich cross-window Drag & Drop transfers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RichDragKind {
    PlainText(String),
    ImageRgba {
        width: usize,
        height: usize,
        pixels: Vec<u8>,
    },
    FileUri(String),
}

/// Cross-window rich drag payload carrying typed text, RGBA image, or file URI data.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RichDragPayload {
    pub id: u64,
    pub source_win_id: u32,
    pub label: String,
    pub kind: RichDragKind,
}

impl RichDragPayload {
    /// Creates a plain-text rich drag payload.
    pub fn from_text(id: u64, source_win_id: u32, text: &str) -> Self {
        let mut label = String::new();
        for ch in text.chars().take(24) {
            label.push(ch);
        }
        Self {
            id,
            source_win_id,
            label,
            kind: RichDragKind::PlainText(String::from(text)),
        }
    }

    /// Creates an RGBA image rich drag payload.
    pub fn from_image_rgba(
        id: u64,
        source_win_id: u32,
        label: &str,
        width: usize,
        height: usize,
        pixels: Vec<u8>,
    ) -> Self {
        Self {
            id,
            source_win_id,
            label: String::from(label),
            kind: RichDragKind::ImageRgba {
                width,
                height,
                pixels,
            },
        }
    }

    /// Creates a file URI rich drag payload.
    pub fn from_file_uri(id: u64, source_win_id: u32, uri: &str) -> Self {
        let leaf = uri.rsplit('/').next().unwrap_or(uri);
        Self {
            id,
            source_win_id,
            label: String::from(leaf),
            kind: RichDragKind::FileUri(String::from(uri)),
        }
    }

    /// Returns the MIME type identifier for this payload.
    #[inline]
    pub const fn mime_type(&self) -> &'static str {
        match self.kind {
            RichDragKind::PlainText(_) => "text/plain",
            RichDragKind::ImageRgba { .. } => "image/rgba",
            RichDragKind::FileUri(_) => "text/uri-list",
        }
    }

    /// Returns the raw payload byte count.
    #[inline]
    pub fn byte_size(&self) -> usize {
        match &self.kind {
            RichDragKind::PlainText(s) | RichDragKind::FileUri(s) => s.len(),
            RichDragKind::ImageRgba { pixels, .. } => pixels.len(),
        }
    }

    /// Bridges this typed payload into the legacy [`DragPayload`] used by [`DragDropManager`].
    pub fn to_drag_payload(&self) -> DragPayload {
        let data = match &self.kind {
            RichDragKind::PlainText(s) | RichDragKind::FileUri(s) => s.as_bytes().to_vec(),
            RichDragKind::ImageRgba {
                width,
                height,
                pixels,
            } => {
                let mut buf = Vec::with_capacity(8 + pixels.len());
                buf.extend_from_slice(&(*width as u32).to_le_bytes());
                buf.extend_from_slice(&(*height as u32).to_le_bytes());
                buf.extend_from_slice(pixels);
                buf
            }
        };
        DragPayload {
            source_win_id: self.source_win_id,
            mime_type: String::from(self.mime_type()),
            data,
            label: self.label.clone(),
        }
    }

    /// Returns a compact human-readable description for drag ghost previews.
    pub fn preview_summary(&self) -> String {
        match &self.kind {
            RichDragKind::PlainText(_) => alloc::format!("Text: {}", self.label),
            RichDragKind::ImageRgba { width, height, .. } => {
                alloc::format!("Image {}x{}: {}", width, height, self.label)
            }
            RichDragKind::FileUri(uri) => alloc::format!("File: {}", uri),
        }
    }
}
