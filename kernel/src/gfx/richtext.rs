//! Pure-Rust `#![no_std]` Zero-Float International Rich Text Shaper, 16x16 Color Emoji Atlas,
//! Variable Font Weight Synthesis, Cross-Window Drag & Drop, and 20-Slot Clipboard History (`gfx/richtext.rs`).
//!
//! Provides:
//! - Unicode BiDi direction detection and visual run reordering (Latin, CJK, Arabic/Hebrew RTL `0x0590..=0x06FF`)
//! - Typographic kerning pairs (`AV`, `To`, `Wa`, etc.) and Latin ligature folding (`fi`, `fl`, `ffi`, `ffl`)
//! - Variable font weight advance scaling (`300..=900`) and 8-bit -> 16-bit bitmap stroke thinning/bolding
//! - Built-in 16x16 ARGB color emoji bitmap/palette atlas for 8 iconic emojis
//! - Cross-window Drag & Drop session state machine (`DragDropManager`)
//! - 20-slot deduplicating, pin-preserving clipboard history ring (`ClipboardHistory`)

#![allow(dead_code)]

use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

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

/// The 8 iconic Unicode scalar values included in the built-in 16x16 color emoji atlas.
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
// Built-in 16x16 Color Emoji Bitmap / Palette Atlas (8 Iconic Emojis)
// ============================================================================

#[inline]
fn emoji_index(ch: char) -> Option<usize> {
    match ch {
        '\u{1F600}' => Some(0), // 😀
        '\u{1F680}' => Some(1), // 🚀
        '\u{1F512}' => Some(2), // 🔒
        '\u{1F4C1}' => Some(3), // 📁
        '\u{1F3B5}' => Some(4), // 🎵
        '\u{2699}' => Some(5),  // ⚙️
        '\u{2705}' => Some(6),  // ✅
        '\u{26A0}' => Some(7),  // ⚠️
        _ => None,
    }
}

const EMOJI_GRIN: [&[u8; 16]; 16] = [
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

const EMOJI_ROCKET: [&[u8; 16]; 16] = [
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

const EMOJI_LOCK: [&[u8; 16]; 16] = [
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

const EMOJI_FOLDER: [&[u8; 16]; 16] = [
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

const EMOJI_MUSIC: [&[u8; 16]; 16] = [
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

const EMOJI_GEAR: [&[u8; 16]; 16] = [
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

const EMOJI_CHECK: [&[u8; 16]; 16] = [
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

const EMOJI_WARN: [&[u8; 16]; 16] = [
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

const EMOJI_ATLAS: [[&[u8; 16]; 16]; 8] = [
    EMOJI_GRIN,
    EMOJI_ROCKET,
    EMOJI_LOCK,
    EMOJI_FOLDER,
    EMOJI_MUSIC,
    EMOJI_GEAR,
    EMOJI_CHECK,
    EMOJI_WARN,
];

#[inline]
fn emoji_palette_color(idx: usize, sym: u8) -> u32 {
    if sym == b'.' {
        return 0;
    }
    match idx {
        0 => match sym {
            b'O' => 0xFFD9_9018,
            b'Y' => 0xFFFF_D83B,
            b'H' => 0xFFFF_F099,
            b'K' => 0xFF2B_1B0E,
            b'W' => 0xFFFF_FFFF,
            b'P' => 0xFFFF_6B81,
            b'C' => 0xFFFF_A94D,
            _ => 0,
        },
        1 => match sym {
            b'R' => 0xFFE5_3935,
            b'W' => 0xFFF2_F5F9,
            b'S' => 0xFFB0_BEC5,
            b'C' => 0xFF29_B6F6,
            b'O' => 0xFFFF_7043,
            b'Y' => 0xFFFF_EB3B,
            _ => 0,
        },
        2 => match sym {
            b'S' => 0xFFCF_D8DC,
            b'D' => 0xFF78_909C,
            b'G' => 0xFFFF_C107,
            b'L' => 0xFFFF_E082,
            b'B' => 0xFFE6_8900,
            b'K' => 0xFF26_3238,
            _ => 0,
        },
        3 => match sym {
            b'B' => 0xFFD9_8200,
            b'Y' => 0xFFFF_CA28,
            b'L' => 0xFFFF_E57F,
            b'S' => 0xFFE0_9F1F,
            b'W' => 0xFFF5_F7FA,
            _ => 0,
        },
        4 => match sym {
            b'M' => 0xFFD8_1B60,
            b'P' => 0xFFFF_6090,
            b'V' => 0xFF88_0E4F,
            _ => 0,
        },
        5 => match sym {
            b'L' => 0xFFCF_D8DC,
            b'S' => 0xFF90_A4AE,
            b'D' => 0xFF45_5A64,
            b'C' => 0xFF60_7D8B,
            _ => 0,
        },
        6 => match sym {
            b'D' => 0xFF1B_8A3E,
            b'G' => 0xFF2E_CC71,
            b'L' => 0xFF58_D68D,
            b'W' => 0xFFFF_FFFF,
            _ => 0,
        },
        7 => match sym {
            b'D' => 0xFF5D_4037,
            b'Y' => 0xFFFF_D600,
            b'L' => 0xFFFF_FF72,
            b'K' => 0xFF1A_1A1A,
            _ => 0,
        },
        _ => 0,
    }
}

/// Blits one of the 8 built-in 16x16 color emojis onto an ARGB/XRGB `u32` destination buffer.
///
/// Transparent pixels (`0x0000_0000`) preserve the existing destination pixel. Out-of-bounds
/// coordinates are clipped safely without panicking. Returns `true` if `ch` is a supported
/// color emoji and `stride > 0`, or `false` otherwise.
pub fn render_color_emoji(ch: char, dst: &mut [u32], stride: usize, x: usize, y: usize) -> bool {
    let Some(idx) = emoji_index(ch) else {
        return false;
    };
    if stride == 0 || dst.is_empty() {
        return false;
    }

    let tile = &EMOJI_ATLAS[idx];
    for (row_idx, row) in tile.iter().enumerate() {
        let Some(py) = y.checked_add(row_idx) else {
            break;
        };
        let Some(row_base) = py.checked_mul(stride) else {
            break;
        };
        if row_base >= dst.len() {
            break;
        }
        for (col_idx, &sym) in row.iter().enumerate() {
            let color = emoji_palette_color(idx, sym);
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
