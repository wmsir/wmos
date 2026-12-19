//! Pure-Rust `#![no_std]` Zero-Float Offline Formant Speech Synthesizer (VoiceOver)
//! and Integer 20 ms Wake-Word Energy/Cadence Detector (`drivers/tts.rs`).
//!
//! Architecture:
//! - Pure-integer 16 kHz (configurable `8_000..=48_000` Hz) 16-bit PCM speech synthesis
//! - Three parallel 2-pole fixed-point (Q12) formant resonators (`F1`, `F2`, `F3`) with
//!   Padé `(1,1)` integer pole radius (`r = exp(-pi * B / fs)`) and quarter-wave Q12 cosine LUT
//! - Voiced Rosenberg-style glottal pulse generator + 32-bit Galois LFSR fricative noise source
//! - English grapheme/digraph + Chinese Pinyin/Hanzi phoneme mapper with coarticulation ramps
//! - Direct offline VoiceOver bridge [`speak_a11y_announcement`] for `a11y.rs` roles/labels/values
//! - Pure-integer 20 ms frame AC-RMS + ZCR 2-syllable wake-word detector (`"hey wmos"`)

#![allow(dead_code)]

use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use crate::serial_println;

/// Default PCM sample rate for offline VoiceOver speech synthesis (16 kHz).
pub const DEFAULT_TTS_SAMPLE_RATE_HZ: u32 = 16_000;
/// Minimum supported speech rate percentage (0.5x speed).
pub const MIN_SPEECH_RATE_PCT: u8 = 50;
/// Normal speech rate percentage (1.0x speed).
pub const DEFAULT_SPEECH_RATE_PCT: u8 = 100;
/// Maximum supported speech rate percentage (2.0x speed).
pub const MAX_SPEECH_RATE_PCT: u8 = 200;

const Q12_ONE: i32 = 4096;
const PCM_SOFT_LIMIT: i32 = 28_000;

/// Exact Q12 quarter-wave cosine lookup table: `round(4096 * cos(i * pi / 128))` for `i in 0..=64`.
const COS_Q12: [i16; 65] = [
    4096, 4095, 4091, 4085, 4076, 4065, 4052, 4036, 4017, 3996, 3973, 3948, 3920, 3889, 3857, 3822,
    3784, 3745, 3703, 3659, 3612, 3564, 3513, 3461, 3406, 3349, 3290, 3229, 3166, 3102, 3035, 2967,
    2896, 2824, 2751, 2675, 2598, 2520, 2440, 2359, 2276, 2191, 2106, 2019, 1931, 1842, 1751, 1660,
    1567, 1474, 1380, 1285, 1189, 1092, 995, 897, 799, 700, 601, 501, 401, 301, 201, 101, 0,
];

#[inline]
fn cos_quarter_q12(q: u16) -> i32 {
    let idx = (q >> 8) as usize;
    if idx >= 64 {
        return 0;
    }
    let frac = (q & 0xFF) as i32;
    let v0 = COS_Q12[idx] as i32;
    let v1 = COS_Q12[idx + 1] as i32;
    v0 + (((v1 - v0) * frac) >> 8)
}

/// Pure-integer cosine in Q12 where `phase_q16` covers `[0, 65536)` = `[0, 2*pi)`.
#[inline]
fn cos_q12(phase_q16: u16) -> i32 {
    if phase_q16 <= 16_384 {
        cos_quarter_q12(phase_q16)
    } else if phase_q16 <= 32_768 {
        -cos_quarter_q12(32_768 - phase_q16)
    } else if phase_q16 <= 49_152 {
        -cos_quarter_q12(phase_q16 - 32_768)
    } else {
        cos_quarter_q12((65_536u32 - phase_q16 as u32) as u16)
    }
}

/// Pure-integer sine in Q12 where `phase_q16` covers `[0, 65536)` = `[0, 2*pi)`.
#[inline]
fn sin_q12(phase_q16: u16) -> i32 {
    cos_q12(phase_q16.wrapping_sub(16_384))
}

/// Pure-integer floor square root for `u64`.
#[inline]
fn isqrt_u64(n: u64) -> u64 {
    if n < 2 {
        return n;
    }
    let mut x = 1u64 << ((64 - n.leading_zeros()).div_ceil(2));
    loop {
        let next = (x + n / x) >> 1;
        if next >= x {
            return x;
        }
        x = next;
    }
}

/// Linearly interpolates between `a` and `b` by `num / den` in pure integers.
#[inline]
fn lerp_u16(a: u16, b: u16, num: usize, den: usize) -> u16 {
    if den == 0 || num >= den {
        return b;
    }
    let diff = b as i64 - a as i64;
    let v = a as i64 + (diff * num as i64) / den as i64;
    v.clamp(0, u16::MAX as i64) as u16
}

/// 2-pole integer fixed-point (Q12) digital formant resonator:
/// `y[n] = (a0 * x[n] + a1 * y[n-1] + a2 * y[n-2]) / 4096`.
#[derive(Debug, Clone, Copy)]
struct FormantResonator {
    a0: i32,
    a1: i32,
    a2: i32,
    y1: i32,
    y2: i32,
}

impl FormantResonator {
    const fn new() -> Self {
        Self {
            a0: 0,
            a1: 0,
            a2: 0,
            y1: 0,
            y2: 0,
        }
    }

    fn reset(&mut self) {
        self.y1 = 0;
        self.y2 = 0;
    }

    /// Configures center frequency `freq_hz` and bandwidth `bw_hz` at `sample_rate_hz`
    /// with poles strictly inside the unit circle (`r_q12 <= 4020`).
    fn configure(&mut self, freq_hz: u16, bw_hz: u16, sample_rate_hz: u32) {
        let sr = sample_rate_hz.clamp(8_000, 48_000);
        let max_f = (sr / 2).saturating_sub(150).max(160);
        let f = (freq_hz as u32).clamp(80, max_f);
        let bw = (bw_hz as u32).clamp(40, 1_200);

        // alpha_q12 = pi * bw / sr in Q12; Padé (1,1) r = (2 - alpha) / (2 + alpha).
        let alpha_q12 =
            ((3_141_593u64 * bw as u64 * Q12_ONE as u64) / (1_000_000u64 * sr as u64)).min(6_144)
                as i64;
        let r_q12 = (((8_192 - alpha_q12) * Q12_ONE as i64) / (8_192 + alpha_q12))
            .clamp(2_048, 4_020) as i32;

        let phase_q16 = (((f as u64) * 65_536) / (sr as u64)) as u16;
        let c_q12 = cos_q12(phase_q16);
        let s_q12 = sin_q12(phase_q16).abs().max(480);

        let a1 = ((2i64 * r_q12 as i64 * c_q12 as i64) / Q12_ONE as i64) as i32;
        let r2_q12 = ((r_q12 as i64 * r_q12 as i64) / Q12_ONE as i64) as i32;
        let a2 = -r2_q12;
        let one_minus_r2 = (Q12_ONE - r2_q12).max(128);
        let a0 = ((one_minus_r2 as i64 * s_q12 as i64) / Q12_ONE as i64).max(36) as i32;

        self.a0 = a0;
        self.a1 = a1;
        self.a2 = a2;
    }

    #[inline]
    fn tick(&mut self, x: i32) -> i32 {
        let acc = (self.a0 as i64) * (x as i64)
            + (self.a1 as i64) * (self.y1 as i64)
            + (self.a2 as i64) * (self.y2 as i64);
        // Truncating division toward zero avoids negative-side -1 limit cycles on silence.
        let y = (acc / Q12_ONE as i64).clamp(-30_000, 30_000) as i32;
        self.y2 = self.y1;
        self.y1 = y;
        y
    }
}

/// Acoustic target parameters for a single phoneme or pause segment.
#[derive(Debug, Clone, Copy)]
struct PhonemeTarget {
    f1_hz: u16,
    b1_hz: u16,
    f2_hz: u16,
    b2_hz: u16,
    f3_hz: u16,
    b3_hz: u16,
    /// `0` = unvoiced noise only, `255` = fully voiced glottal excitation.
    voicing_q8: u8,
    /// Overall gain in Q8 (`0` = silence/pause).
    gain_q8: u8,
    /// Nominal segment duration at 100% speech rate in milliseconds.
    duration_ms: u16,
    /// Pitch multiplier offset in Hz relative to engine base pitch.
    pitch_delta_hz: i16,
}

impl PhonemeTarget {
    const fn silence(duration_ms: u16) -> Self {
        Self {
            f1_hz: 500,
            b1_hz: 150,
            f2_hz: 1500,
            b2_hz: 200,
            f3_hz: 2500,
            b3_hz: 250,
            voicing_q8: 0,
            gain_q8: 0,
            duration_ms,
            pitch_delta_hz: 0,
        }
    }

    const fn vowel(f1: u16, f2: u16, f3: u16, duration_ms: u16) -> Self {
        Self {
            f1_hz: f1,
            b1_hz: 70,
            f2_hz: f2,
            b2_hz: 100,
            f3_hz: f3,
            b3_hz: 140,
            voicing_q8: 255,
            gain_q8: 235,
            duration_ms,
            pitch_delta_hz: 0,
        }
    }

    const fn voiced_cons(f1: u16, f2: u16, f3: u16, voicing_q8: u8, duration_ms: u16) -> Self {
        Self {
            f1_hz: f1,
            b1_hz: 110,
            f2_hz: f2,
            b2_hz: 150,
            f3_hz: f3,
            b3_hz: 200,
            voicing_q8,
            gain_q8: 175,
            duration_ms,
            pitch_delta_hz: -4,
        }
    }

    const fn unvoiced_cons(f1: u16, f2: u16, f3: u16, gain_q8: u8, duration_ms: u16) -> Self {
        Self {
            f1_hz: f1,
            b1_hz: 240,
            f2_hz: f2,
            b2_hz: 320,
            f3_hz: f3,
            b3_hz: 400,
            voicing_q8: 0,
            gain_q8,
            duration_ms,
            pitch_delta_hz: 0,
        }
    }
}

// Canonical vowel formant targets (English & Chinese Pinyin vowels a/e/i/o/u/v)
const PH_A: PhonemeTarget = PhonemeTarget::vowel(730, 1090, 2440, 82);
const PH_E: PhonemeTarget = PhonemeTarget::vowel(530, 1840, 2480, 76);
const PH_I: PhonemeTarget = PhonemeTarget::vowel(270, 2290, 3010, 76);
const PH_O: PhonemeTarget = PhonemeTarget::vowel(570, 840, 2410, 82);
const PH_U: PhonemeTarget = PhonemeTarget::vowel(300, 870, 2240, 78);
const PH_V_UMLAUT: PhonemeTarget = PhonemeTarget::vowel(280, 1850, 2200, 78); // Pinyin ü/v
const PH_ER: PhonemeTarget = PhonemeTarget::vowel(490, 1350, 1690, 80);

// Voiced consonants (nasals, liquids, glides, voiced stops/fricatives)
const PH_B: PhonemeTarget = PhonemeTarget::voiced_cons(220, 900, 2100, 200, 42);
const PH_D: PhonemeTarget = PhonemeTarget::voiced_cons(260, 1700, 2600, 200, 42);
const PH_G: PhonemeTarget = PhonemeTarget::voiced_cons(260, 1400, 2200, 195, 44);
const PH_J: PhonemeTarget = PhonemeTarget::voiced_cons(280, 2150, 2900, 175, 52);
const PH_L: PhonemeTarget = PhonemeTarget::voiced_cons(360, 1100, 2650, 240, 56);
const PH_M: PhonemeTarget = PhonemeTarget::voiced_cons(280, 1000, 2200, 245, 58);
const PH_N: PhonemeTarget = PhonemeTarget::voiced_cons(280, 1650, 2450, 245, 56);
const PH_NG: PhonemeTarget = PhonemeTarget::voiced_cons(280, 1350, 2300, 240, 60);
const PH_R: PhonemeTarget = PhonemeTarget::voiced_cons(420, 1300, 1650, 235, 56);
const PH_V: PhonemeTarget = PhonemeTarget::voiced_cons(320, 1200, 2300, 140, 54);
const PH_W: PhonemeTarget = PhonemeTarget::voiced_cons(300, 720, 2200, 240, 56);
const PH_Y: PhonemeTarget = PhonemeTarget::voiced_cons(270, 2250, 2950, 240, 54);
const PH_Z: PhonemeTarget = PhonemeTarget::voiced_cons(320, 1700, 3200, 135, 54);
const PH_ZH: PhonemeTarget = PhonemeTarget::voiced_cons(340, 1600, 2600, 145, 56);

// Unvoiced consonants (plosives & fricatives)
const PH_C: PhonemeTarget = PhonemeTarget::unvoiced_cons(500, 2100, 3400, 165, 48);
const PH_CH: PhonemeTarget = PhonemeTarget::unvoiced_cons(460, 1950, 3000, 170, 54);
const PH_F: PhonemeTarget = PhonemeTarget::unvoiced_cons(450, 1500, 2800, 145, 54);
const PH_H: PhonemeTarget = PhonemeTarget::unvoiced_cons(600, 1450, 2500, 150, 52);
const PH_K: PhonemeTarget = PhonemeTarget::unvoiced_cons(420, 1700, 2600, 165, 40);
const PH_P: PhonemeTarget = PhonemeTarget::unvoiced_cons(380, 1100, 2300, 160, 40);
const PH_Q: PhonemeTarget = PhonemeTarget::unvoiced_cons(400, 2300, 3200, 165, 50);
const PH_S: PhonemeTarget = PhonemeTarget::unvoiced_cons(520, 2200, 3550, 175, 58);
const PH_SH: PhonemeTarget = PhonemeTarget::unvoiced_cons(460, 1850, 2850, 175, 58);
const PH_T: PhonemeTarget = PhonemeTarget::unvoiced_cons(440, 1850, 2900, 165, 40);
const PH_TH: PhonemeTarget = PhonemeTarget::unvoiced_cons(420, 1650, 2750, 145, 52);
const PH_X: PhonemeTarget = PhonemeTarget::unvoiced_cons(440, 2350, 3300, 170, 56);

/// Maps common WMOS UI Hanzi characters to their Mandarin Pinyin syllables.
fn hanzi_to_pinyin(ch: char) -> Option<&'static str> {
    match ch {
        '确' => Some("que"),
        '定' => Some("ding"),
        '取' => Some("qu"),
        '消' => Some("xiao"),
        '按' => Some("an"),
        '钮' => Some("niu"),
        '窗' => Some("chuang"),
        '口' => Some("kou"),
        '文' => Some("wen"),
        '件' => Some("jian"),
        '设' => Some("she"),
        '置' => Some("zhi"),
        '音' => Some("yin"),
        '量' => Some("liang"),
        '启' => Some("qi"),
        '动' => Some("dong"),
        '就' => Some("jiu"),
        '绪' => Some("xu"),
        '完' => Some("wan"),
        '成' => Some("cheng"),
        '打' => Some("da"),
        '开' => Some("kai"),
        '关' => Some("guan"),
        '闭' => Some("bi"),
        '保' => Some("bao"),
        '存' => Some("cun"),
        '搜' => Some("sou"),
        '索' => Some("suo"),
        '网' => Some("wang"),
        '络' => Some("luo"),
        '终' => Some("zhong"),
        '端' => Some("duan"),
        '桌' => Some("zhuo"),
        '面' => Some("mian"),
        '系' => Some("xi"),
        '统' => Some("tong"),
        '你' => Some("ni"),
        '好' => Some("hao"),
        '语' => Some("yu"),
        '播' => Some("bo"),
        '报' => Some("bao"),
        _ => None,
    }
}

/// Deterministic fallback syllable table for unmapped CJK Unified Ideographs (`U+4E00..=U+9FFF`).
const CJK_FALLBACK_SYLLABLES: [&str; 16] = [
    "ba", "de", "di", "fu", "ge", "ha", "ji", "ke", "li", "ma", "ni", "po", "qi", "shi", "tu", "wu",
];

fn expand_digit(d: char) -> &'static str {
    match d {
        '0' => "zero",
        '1' => "one",
        '2' => "two",
        '3' => "three",
        '4' => "four",
        '5' => "five",
        '6' => "six",
        '7' => "seven",
        '8' => "eight",
        '9' => "nine",
        _ => "",
    }
}

/// Converts arbitrary UTF-8 English / Pinyin / Hanzi text into an ASCII-normalized phoneme stream.
fn text_to_phonemes(text: &str) -> Vec<PhonemeTarget> {
    // 1. Expand Hanzi and digits into normalized lowercase Latin/Pinyin text.
    let mut normalized = String::with_capacity(text.len().saturating_mul(2));
    for ch in text.chars() {
        if ch.is_ascii_alphabetic() {
            normalized.push(ch.to_ascii_lowercase());
        } else if ch.is_ascii_digit() {
            if !normalized.ends_with(' ') && !normalized.is_empty() {
                normalized.push(' ');
            }
            normalized.push_str(expand_digit(ch));
            normalized.push(' ');
        } else if ch == 'ü' || ch == 'Ü' {
            normalized.push('v');
        } else if let Some(py) = hanzi_to_pinyin(ch) {
            if !normalized.ends_with(' ') && !normalized.is_empty() {
                normalized.push(' ');
            }
            normalized.push_str(py);
            normalized.push(' ');
        } else if ('\u{4E00}'..='\u{9FFF}').contains(&ch) {
            if !normalized.ends_with(' ') && !normalized.is_empty() {
                normalized.push(' ');
            }
            let idx = (ch as usize) & 0x0F;
            normalized.push_str(CJK_FALLBACK_SYLLABLES[idx]);
            normalized.push(' ');
        } else if matches!(ch, ',' | ';' | ':') {
            normalized.push(',');
        } else if matches!(ch, '.' | '!' | '?' | '\n') {
            normalized.push('.');
        } else if ch.is_ascii_whitespace() || matches!(ch, '-' | '_' | '/') {
            if !normalized.ends_with(' ') && !normalized.is_empty() {
                normalized.push(' ');
            }
        }
    }

    // 2. Greedy digraph + single-character grapheme-to-phoneme mapping.
    let bytes = normalized.as_bytes();
    let mut out: Vec<PhonemeTarget> = Vec::with_capacity(bytes.len());
    let mut i = 0usize;
    while i < bytes.len() {
        let b0 = bytes[i];
        let b1 = if i + 1 < bytes.len() { bytes[i + 1] } else { 0 };

        // Digraphs (English + Chinese Pinyin)
        match (b0, b1) {
            (b'z', b'h') => {
                out.push(PH_ZH);
                i += 2;
                continue;
            }
            (b'c', b'h') => {
                out.push(PH_CH);
                i += 2;
                continue;
            }
            (b's', b'h') => {
                out.push(PH_SH);
                i += 2;
                continue;
            }
            (b'n', b'g') => {
                out.push(PH_NG);
                i += 2;
                continue;
            }
            (b't', b'h') => {
                out.push(PH_TH);
                i += 2;
                continue;
            }
            (b'p', b'h') => {
                out.push(PH_F);
                i += 2;
                continue;
            }
            (b'e', b'r') => {
                out.push(PH_ER);
                i += 2;
                continue;
            }
            (b'e', b'e') | (b'e', b'a') => {
                out.push(PH_I);
                i += 2;
                continue;
            }
            (b'o', b'o') => {
                out.push(PH_U);
                i += 2;
                continue;
            }
            (b'a', b'i') => {
                out.push(PhonemeTarget { duration_ms: 52, ..PH_A });
                out.push(PhonemeTarget { duration_ms: 48, ..PH_I });
                i += 2;
                continue;
            }
            (b'e', b'i') | (b'e', b'y') => {
                out.push(PhonemeTarget { duration_ms: 52, ..PH_E });
                out.push(PhonemeTarget { duration_ms: 48, ..PH_I });
                i += 2;
                continue;
            }
            (b'a', b'o') => {
                out.push(PhonemeTarget { duration_ms: 52, ..PH_A });
                out.push(PhonemeTarget { duration_ms: 48, ..PH_O });
                i += 2;
                continue;
            }
            (b'o', b'u') => {
                out.push(PhonemeTarget { duration_ms: 52, ..PH_O });
                out.push(PhonemeTarget { duration_ms: 48, ..PH_U });
                i += 2;
                continue;
            }
            (b'q', b'u') => {
                out.push(PH_Q);
                out.push(PH_V_UMLAUT);
                i += 2;
                continue;
            }
            _ => {}
        }

        // Single-character English / Pinyin phonemes
        let ph = match b0 {
            b'a' => PH_A,
            b'e' => PH_E,
            b'i' => PH_I,
            b'o' => PH_O,
            b'u' => PH_U,
            b'b' => PH_B,
            b'c' => PH_C,
            b'd' => PH_D,
            b'f' => PH_F,
            b'g' => PH_G,
            b'h' => PH_H,
            b'j' => PH_J,
            b'k' => PH_K,
            b'l' => PH_L,
            b'm' => PH_M,
            b'n' => PH_N,
            b'p' => PH_P,
            b'q' => PH_Q,
            b'r' => PH_R,
            b's' => PH_S,
            b't' => PH_T,
            b'v' => {
                // Pinyin 'v' after n/l/j/q/x/y represents vowel ü; otherwise voiced fricative /v/.
                let prev = if i > 0 { bytes[i - 1] } else { 0 };
                if matches!(prev, b'n' | b'l' | b'j' | b'q' | b'x' | b'y') {
                    PH_V_UMLAUT
                } else {
                    PH_V
                }
            }
            b'w' => PH_W,
            b'x' => PH_X,
            b'y' => PH_Y,
            b'z' => PH_Z,
            b' ' => PhonemeTarget::silence(60),
            b',' => PhonemeTarget::silence(110),
            b'.' => PhonemeTarget::silence(150),
            _ => {
                i += 1;
                continue;
            }
        };
        out.push(ph);
        i += 1;
    }

    // Apply gentle natural intonation contour: slight rise at utterance onset, fall at tail.
    let len = out.len();
    for (idx, seg) in out.iter_mut().enumerate() {
        if seg.gain_q8 > 0 && len > 1 {
            let contour = 8i16 - ((idx as i32 * 16) / (len as i32 - 1)) as i16;
            seg.pitch_delta_hz = seg.pitch_delta_hz.saturating_add(contour);
        }
    }

    out
}

/// Pure-integer offline formant speech synthesizer (`F1`, `F2`, `F3` Q12 2-pole resonators).
#[derive(Debug, Clone)]
pub struct FormantTts {
    sample_rate_hz: u32,
    base_pitch_hz: u16,
    speech_rate_pct: u8,
    f1: FormantResonator,
    f2: FormantResonator,
    f3: FormantResonator,
    lfsr: u32,
    prev_noise: i32,
    glottal_phase_q16: u32,
    prev_glottal: i32,
}

impl Default for FormantTts {
    fn default() -> Self {
        Self::new(DEFAULT_TTS_SAMPLE_RATE_HZ)
    }
}

impl FormantTts {
    /// Creates a formant TTS synthesizer at `sample_rate_hz` (clamped to `8_000..=48_000` Hz).
    pub fn new(sample_rate_hz: u32) -> Self {
        Self::with_config(sample_rate_hz, 128, DEFAULT_SPEECH_RATE_PCT)
    }

    /// Creates a formant TTS synthesizer with explicit sample rate, base pitch (`70..=300` Hz),
    /// and speech rate percentage (`50..=200`).
    pub fn with_config(sample_rate_hz: u32, base_pitch_hz: u16, speech_rate_pct: u8) -> Self {
        Self {
            sample_rate_hz: sample_rate_hz.clamp(8_000, 48_000),
            base_pitch_hz: base_pitch_hz.clamp(70, 300),
            speech_rate_pct: speech_rate_pct.clamp(MIN_SPEECH_RATE_PCT, MAX_SPEECH_RATE_PCT),
            f1: FormantResonator::new(),
            f2: FormantResonator::new(),
            f3: FormantResonator::new(),
            lfsr: 0xACE1_5EED,
            prev_noise: 0,
            glottal_phase_q16: 0,
            prev_glottal: 0,
        }
    }

    /// Resets resonator delay lines and excitation generators to a clean deterministic state.
    pub fn reset(&mut self) {
        self.f1.reset();
        self.f2.reset();
        self.f3.reset();
        self.lfsr = 0xACE1_5EED;
        self.prev_noise = 0;
        self.glottal_phase_q16 = 0;
        self.prev_glottal = 0;
    }

    /// Returns the active output PCM sample rate in Hz.
    #[inline]
    pub const fn sample_rate_hz(&self) -> u32 {
        self.sample_rate_hz
    }

    /// Returns the active speech rate percentage (`50..=200`).
    #[inline]
    pub const fn speech_rate_pct(&self) -> u8 {
        self.speech_rate_pct
    }

    /// Steps the 32-bit Galois LFSR and returns high-pass filtered fricative noise in `[-8192, 8192]`.
    #[inline]
    fn next_fricative_noise(&mut self) -> i32 {
        let lsb = self.lfsr & 1;
        self.lfsr >>= 1;
        if lsb != 0 {
            self.lfsr ^= 0xD000_0001;
        }
        let raw = (((self.lfsr & 0x3FFF) as i32) - 8_192) >> 1; // [-4096, +4095]
        let hp = raw - (self.prev_noise >> 1);
        self.prev_noise = raw;
        hp.clamp(-8_192, 8_192)
    }

    /// Advances the Rosenberg-inspired glottal volume-velocity pulse and applies a first-order
    /// lip-radiation derivative (`+6 dB/octave`) so `F1`, `F2`, and `F3` resonate clearly.
    #[inline]
    fn next_glottal_pulse(&mut self, pitch_hz: u16) -> i32 {
        let step = ((pitch_hz as u32) * 65_536) / self.sample_rate_hz;
        self.glottal_phase_q16 = (self.glottal_phase_q16 + step) & 0xFFFF;
        let p = self.glottal_phase_q16;

        // 0..26214 (0..40%): smooth glottal opening rising arc
        // 26214..30800 (40..47%): crisp glottal closure generating strong F1/F2/F3 harmonics
        // 30800..65536 (47..100%): closed phase returning smoothly to baseline
        let glottal = if p < 26_214 {
            let ang = ((p * 16_384) / 26_214) as u16;
            (sin_q12(ang) * 14_000) / Q12_ONE
        } else if p < 30_800 {
            let t = (p - 26_214) as i32;
            let span = (30_800 - 26_214) as i32;
            14_000 - (21_000 * t) / span
        } else {
            let t = (p - 30_800) as i32;
            let span = (65_536 - 30_800) as i32;
            -7_000 + (7_000 * t) / span
        };

        // First-order lip-radiation differentiator (eliminates DC rumble & excites F2/F3).
        let diff = glottal - (self.prev_glottal * 15) / 16;
        self.prev_glottal = glottal;
        (diff * 4).clamp(-16_000, 16_000)
    }

    /// Synthesizes `text` into bounded 16-bit signed mono PCM samples.
    pub fn synthesize(&mut self, text: &str) -> Vec<i16> {
        let phonemes = text_to_phonemes(text);
        if phonemes.is_empty() {
            return Vec::new();
        }

        let sr = self.sample_rate_hz;
        let rate = self.speech_rate_pct as u32;
        let total_est: usize = phonemes
            .iter()
            .map(|p| (((p.duration_ms as u64 * sr as u64) / 1000) * 100 / rate as u64).max(16) as usize)
            .sum();
        let mut pcm = Vec::with_capacity(total_est);

        let ramp_samples = ((sr * 4) / 1000).clamp(8, 128) as usize;
        let mut prev_target = phonemes[0];

        for (seg_idx, &target) in phonemes.iter().enumerate() {
            let seg_samples =
                ((((target.duration_ms as u64) * (sr as u64)) / 1000) * 100 / rate as u64).max(16)
                    as usize;
            let coart_samples = (seg_samples / 5).max(1);
            let pitch_hz = (self.base_pitch_hz as i32 + target.pitch_delta_hz as i32)
                .clamp(70, 320) as u16;

            if seg_idx == 0 || prev_target.gain_q8 == 0 {
                self.f1.configure(target.f1_hz, target.b1_hz, sr);
                self.f2.configure(target.f2_hz, target.b2_hz, sr);
                self.f3.configure(target.f3_hz, target.b3_hz, sr);
            }

            let env_ramp = ramp_samples.min(seg_samples / 3).max(1);

            for n in 0..seg_samples {
                // Coarticulation: interpolate formant frequencies across the first 20% of segment
                // (recomputing coefficients every 16 samples to keep synthesis fast in kernel mode).
                if seg_idx > 0
                    && prev_target.gain_q8 > 0
                    && target.gain_q8 > 0
                    && n <= coart_samples
                    && (n & 15) == 0
                {
                    let f1 = lerp_u16(prev_target.f1_hz, target.f1_hz, n, coart_samples);
                    let f2 = lerp_u16(prev_target.f2_hz, target.f2_hz, n, coart_samples);
                    let f3 = lerp_u16(prev_target.f3_hz, target.f3_hz, n, coart_samples);
                    self.f1.configure(f1, target.b1_hz, sr);
                    self.f2.configure(f2, target.b2_hz, sr);
                    self.f3.configure(f3, target.b3_hz, sr);
                }

                // Attack/release amplitude envelope (Q8) to eliminate segment-boundary clicks.
                let env_q8 = if n < env_ramp {
                    ((n + 1) * 256 / env_ramp).min(256) as i32
                } else if n + env_ramp >= seg_samples {
                    ((seg_samples - n) * 256 / env_ramp).min(256) as i32
                } else {
                    256
                };

                let exc = if target.gain_q8 == 0 {
                    0
                } else {
                    let voiced = self.next_glottal_pulse(pitch_hz);
                    let noise = self.next_fricative_noise();
                    let v = target.voicing_q8 as i32;
                    let u = 255 - v;
                    let mixed = (voiced * v + noise * u) / 255;
                    (mixed * target.gain_q8 as i32) / 256
                };

                let y1 = self.f1.tick(exc);
                let y2 = self.f2.tick(exc);
                let y3 = self.f3.tick(exc);

                // Parallel formant mix: F1 dominant warmth + F2 intelligibility + F3 brilliance.
                let sum = (y1 * 180 + y2 * 140 + y3 * 90) / 256;
                let shaped = (sum * env_q8) / 256;
                let bounded = shaped.clamp(-PCM_SOFT_LIMIT, PCM_SOFT_LIMIT) as i16;
                pcm.push(bounded);
            }

            if target.gain_q8 == 0 {
                self.f1.reset();
                self.f2.reset();
                self.f3.reset();
            }
            prev_target = target;
        }

        pcm
    }

    /// Synthesizes an accessibility VoiceOver announcement from `(role, label, value)`.
    pub fn speak_a11y(&mut self, role: &str, label: &str, value: &str) -> Vec<i16> {
        let phrase = format_a11y_phrase(role, label, value);
        self.synthesize(&phrase)
    }
}

/// Formats an accessibility tree node `(role, label, value)` into a concise VoiceOver phrase.
pub fn format_a11y_phrase(role: &str, label: &str, value: &str) -> String {
    let mut phrase = String::new();
    for part in [role.trim(), label.trim(), value.trim()] {
        if part.is_empty() {
            continue;
        }
        if !phrase.is_empty() {
            phrase.push_str(", ");
        }
        phrase.push_str(part);
    }
    if phrase.is_empty() {
        phrase.push_str("item");
    }
    phrase
}

/// Synthesizes `text` to bounded 16-bit mono PCM using the offline pure-integer formant TTS engine.
pub fn synthesize_speech_pcm(text: &str, sample_rate_hz: u32, speech_rate_pct: u8) -> Vec<i16> {
    let mut tts = FormantTts::with_config(sample_rate_hz, 128, speech_rate_pct);
    tts.synthesize(text)
}

/// Bridges accessibility (`a11y.rs`) focus/change announcements to offline VoiceOver 16 kHz PCM.
pub fn speak_a11y_announcement(role: &str, label: &str, value: &str) -> Vec<i16> {
    let phrase = format_a11y_phrase(role, label, value);
    synthesize_speech_pcm(&phrase, DEFAULT_TTS_SAMPLE_RATE_HZ, DEFAULT_SPEECH_RATE_PCT)
}

// ============================================================================
// Offline Integer Wake-Word Energy / Cadence Detector (`WakeWordDetector`)
// ============================================================================

/// Pure-integer acoustic features measured on a single 20 ms PCM frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FrameMetrics {
    /// DC-removed root-mean-square amplitude (`0..=32767`).
    pub ac_rms: u32,
    /// Zero-crossing count on the DC-removed frame (speech band: `5..=180` per 20 ms).
    pub zcr: u16,
    /// Whether this 20 ms frame passes speech-band AC energy and ZCR gates.
    pub is_speech: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WakeState {
    Idle,
    Syllable1 { speech_frames: u16 },
    InterGap { gap_frames: u16 },
    Syllable2 { speech_frames: u16 },
    Cooldown { quiet_frames: u16 },
}

/// Pure-integer 20 ms frame RMS + ZCR detector for a 2-syllable wake cadence (`"hey wmos"`).
///
/// Rejects silence, constant DC offset, 50/60 Hz mains hum, nonstop broadband noise, and single
/// isolated bursts.
#[derive(Debug, Clone)]
pub struct WakeWordDetector {
    sample_rate_hz: u32,
    frame_samples: usize,
    energy_threshold: u32,
    min_zcr: u16,
    max_zcr: u16,
    state: WakeState,
    detections: u64,
    last_metrics: FrameMetrics,
}

impl Default for WakeWordDetector {
    fn default() -> Self {
        Self::new(DEFAULT_TTS_SAMPLE_RATE_HZ)
    }
}

impl WakeWordDetector {
    /// Creates a 20 ms cadence wake-word detector configured for `sample_rate_hz`.
    pub fn new(sample_rate_hz: u32) -> Self {
        let sr = sample_rate_hz.clamp(8_000, 48_000);
        let frame_samples = ((sr / 50) as usize).max(16);
        Self {
            sample_rate_hz: sr,
            frame_samples,
            energy_threshold: 450,
            min_zcr: 5,
            max_zcr: 180,
            state: WakeState::Idle,
            detections: 0,
            last_metrics: FrameMetrics {
                ac_rms: 0,
                zcr: 0,
                is_speech: false,
            },
        }
    }

    /// Resets the cadence state machine to `Idle` without clearing total detections.
    pub fn reset(&mut self) {
        self.state = WakeState::Idle;
    }

    /// Returns the 20 ms analysis frame length in samples (e.g., `320` at 16 kHz).
    #[inline]
    pub const fn frame_size(&self) -> usize {
        self.frame_samples
    }

    /// Returns the cumulative number of detected wake-word cadences.
    #[inline]
    pub const fn detections(&self) -> u64 {
        self.detections
    }

    /// Returns the metrics measured on the most recently processed 20 ms frame.
    #[inline]
    pub const fn last_metrics(&self) -> FrameMetrics {
        self.last_metrics
    }

    /// Computes DC-removed integer AC-RMS and zero-crossing rate for `frame`.
    pub fn analyze_frame(&self, frame: &[i16]) -> FrameMetrics {
        if frame.is_empty() {
            return FrameMetrics {
                ac_rms: 0,
                zcr: 0,
                is_speech: false,
            };
        }

        let n = frame.len() as i64;
        let mut sum: i64 = 0;
        for &s in frame {
            sum += s as i64;
        }
        let mean = sum / n;

        let mut energy_sum: u64 = 0;
        let mut zcr: u16 = 0;
        let mut prev_sign: i8 = 0;

        for &s in frame {
            let ac = (s as i64) - mean;
            let abs_ac = ac.unsigned_abs();
            energy_sum = energy_sum.saturating_add(abs_ac.saturating_mul(abs_ac));

            // Small ±24 deadband prevents thermal/quantization jitter from inflating ZCR.
            let sign: i8 = if ac > 24 {
                1
            } else if ac < -24 {
                -1
            } else {
                0
            };
            if sign != 0 {
                if prev_sign != 0 && sign != prev_sign {
                    zcr = zcr.saturating_add(1);
                }
                prev_sign = sign;
            }
        }

        let ac_rms = isqrt_u64(energy_sum / frame.len() as u64) as u32;
        let is_speech =
            ac_rms >= self.energy_threshold && zcr >= self.min_zcr && zcr <= self.max_zcr;
        FrameMetrics {
            ac_rms,
            zcr,
            is_speech,
        }
    }

    /// Processes a single 20 ms frame and returns `true` on the frame that completes a valid
    /// 2-syllable wake cadence (`Syllable1 -> InterGap -> Syllable2`).
    pub fn process_frame(&mut self, frame: &[i16]) -> bool {
        let m = self.analyze_frame(frame);
        self.last_metrics = m;

        match self.state {
            WakeState::Idle => {
                if m.is_speech {
                    self.state = WakeState::Syllable1 { speech_frames: 1 };
                }
                false
            }
            WakeState::Syllable1 { speech_frames } => {
                if m.is_speech {
                    let next = speech_frames.saturating_add(1);
                    if next > 30 {
                        // Continuous non-syllabic noise/tone (>600 ms): wait for quiet before re-arming.
                        self.state = WakeState::Cooldown { quiet_frames: 0 };
                    } else {
                        self.state = WakeState::Syllable1 { speech_frames: next };
                    }
                } else if speech_frames >= 2 {
                    self.state = WakeState::InterGap { gap_frames: 1 };
                } else {
                    self.state = WakeState::Idle;
                }
                false
            }
            WakeState::InterGap { gap_frames } => {
                if m.is_speech {
                    self.state = WakeState::Syllable2 { speech_frames: 1 };
                } else {
                    let next = gap_frames.saturating_add(1);
                    if next > 20 {
                        self.state = WakeState::Idle;
                    } else {
                        self.state = WakeState::InterGap { gap_frames: next };
                    }
                }
                false
            }
            WakeState::Syllable2 { speech_frames } => {
                if m.is_speech {
                    let next = speech_frames.saturating_add(1);
                    if next >= 3 {
                        self.detections = self.detections.saturating_add(1);
                        self.state = WakeState::Cooldown { quiet_frames: 0 };
                        return true;
                    }
                    self.state = WakeState::Syllable2 { speech_frames: next };
                } else {
                    self.state = WakeState::Idle;
                }
                false
            }
            WakeState::Cooldown { quiet_frames } => {
                if m.is_speech {
                    self.state = WakeState::Cooldown { quiet_frames: 0 };
                } else {
                    let next = quiet_frames.saturating_add(1);
                    if next >= 2 {
                        self.state = WakeState::Idle;
                    } else {
                        self.state = WakeState::Cooldown { quiet_frames: next };
                    }
                }
                false
            }
        }
    }

    /// Processes an arbitrary mono PCM slice in 20 ms frames and returns `true` if a wake cadence
    /// is detected anywhere within the buffer.
    pub fn process_pcm(&mut self, pcm: &[i16]) -> bool {
        let mut triggered = false;
        for chunk in pcm.chunks(self.frame_samples) {
            if chunk.len() < self.frame_samples / 2 {
                break;
            }
            if self.process_frame(chunk) {
                triggered = true;
            }
        }
        triggered
    }
}

/// Computes `(rms, peak)` amplitude of a mono PCM buffer in pure integers.
fn pcm_rms_and_peak(pcm: &[i16]) -> (u32, u16) {
    if pcm.is_empty() {
        return (0, 0);
    }
    let mut sum_sq: u64 = 0;
    let mut peak: u16 = 0;
    for &s in pcm {
        let a = s.unsigned_abs();
        if a > peak {
            peak = a;
        }
        let a64 = a as u64;
        sum_sq = sum_sq.saturating_add(a64 * a64);
    }
    let rms = isqrt_u64(sum_sq / pcm.len() as u64) as u32;
    (rms, peak)
}

// ============================================================================
// Self-Test
// ============================================================================

/// Self-tests pure-integer Q12 formant speech synthesis (`"WMOS ready"`, speech-rate scaling,
/// Pinyin/Hanzi, A11y VoiceOver bridge) and 20 ms wake-word cadence detection vs silence/DC/hum.
pub fn tts_selftest() -> bool {
    // 1. Synthesize "WMOS ready" at 16 kHz normal rate and verify bounded non-zero PCM energy.
    let ready_pcm = synthesize_speech_pcm("WMOS ready", DEFAULT_TTS_SAMPLE_RATE_HZ, 100);
    let (rms, peak) = pcm_rms_and_peak(&ready_pcm);
    if ready_pcm.len() < 4_000 || rms < 300 || peak < 1_000 || peak > PCM_SOFT_LIMIT as u16 {
        return false;
    }
    // Zero hard clipping at i16 extremes.
    if ready_pcm.iter().any(|&s| s == i16::MIN || s == i16::MAX) {
        return false;
    }

    // 2. Verify speech-rate duration scaling (150% faster < 100% normal < 75% slower).
    let fast_pcm = synthesize_speech_pcm("WMOS ready", DEFAULT_TTS_SAMPLE_RATE_HZ, 150);
    let slow_pcm = synthesize_speech_pcm("WMOS ready", DEFAULT_TTS_SAMPLE_RATE_HZ, 75);
    if !(fast_pcm.len() < ready_pcm.len() && ready_pcm.len() < slow_pcm.len()) {
        return false;
    }

    // 3. Verify offline A11y VoiceOver announcement bridge and Chinese Pinyin/Hanzi synthesis.
    let a11y_pcm = speak_a11y_announcement("button", "Confirm", "enabled");
    let (a11y_rms, a11y_peak) = pcm_rms_and_peak(&a11y_pcm);
    if a11y_pcm.len() < 4_000 || a11y_rms < 300 || a11y_peak > PCM_SOFT_LIMIT as u16 {
        return false;
    }
    let zh_pcm = synthesize_speech_pcm("ni hao 确定", DEFAULT_TTS_SAMPLE_RATE_HZ, 100);
    let (zh_rms, zh_peak) = pcm_rms_and_peak(&zh_pcm);
    if zh_pcm.len() < 3_000 || zh_rms < 300 || zh_peak > PCM_SOFT_LIMIT as u16 {
        return false;
    }

    // 4. WakeWordDetector positive cadence ("hey wmos") vs negative silence / DC hum / 60 Hz hum.
    let mut wake_pcm = synthesize_speech_pcm("hey wmos", DEFAULT_TTS_SAMPLE_RATE_HZ, 100);
    wake_pcm.extend_from_slice(&[0i16; 640]); // trailing quiet tail
    let mut detector = WakeWordDetector::new(DEFAULT_TTS_SAMPLE_RATE_HZ);
    if !detector.process_pcm(&wake_pcm) || detector.detections() != 1 {
        return false;
    }

    // Reject pure silence.
    let silence = vec![0i16; 9_600];
    detector.reset();
    if detector.process_pcm(&silence) {
        return false;
    }

    // Reject constant DC hum.
    let dc_hum = vec![14_000i16; 9_600];
    detector.reset();
    if detector.process_pcm(&dc_hum) {
        return false;
    }

    // Reject 60 Hz AC mains hum (ZCR ~2..3 per 20 ms, below speech ZCR gate).
    let mut hum_60hz = Vec::with_capacity(9_600);
    for i in 0..9_600usize {
        let phase = (((i as u64) * 60 * 65_536) / DEFAULT_TTS_SAMPLE_RATE_HZ as u64) as u16;
        let sample = ((sin_q12(phase) * 10_000) / Q12_ONE) as i16;
        hum_60hz.push(sample);
    }
    detector.reset();
    if detector.process_pcm(&hum_60hz) {
        return false;
    }

    // Reject single-syllable audio without a 2nd wake syllable.
    let mut single_syl = synthesize_speech_pcm("hey", DEFAULT_TTS_SAMPLE_RATE_HZ, 100);
    single_syl.extend_from_slice(&[0i16; 3_200]);
    detector.reset();
    if detector.process_pcm(&single_syl) {
        return false;
    }

    serial_println!(
        "[wmos] tts selftest ok pcm_samples={} peak={} wake=ok",
        ready_pcm.len(),
        peak
    );
    true
}
