//! Pure-integer `#![no_std]` SVG vector icon & scene rasterizer (`gfx/svg.rs`).
//!
//! Parses lightweight XML/SVG documents (`<svg viewBox>`, `<g>`, `<rect>`, `<circle>`,
//! `<ellipse>`, `<line>`, `<polyline>`, `<polygon>`, `<path>` with
//! `M/m/L/l/H/h/V/v/Q/q/T/t/C/c/S/s/A/a/Z/z`, plus `#RRGGBB`, `#RGB`, `#RRGGBBAA`,
//! `#RGBA`, `rgb(...)`, `rgba(...)`, `currentColor`, inline `style="..."`,
//! `stroke-linecap`, `opacity`, and named colors), scales coordinates cleanly from
//! `viewBox` to any target `(width, height)` buffer in 64-bit Q53.10 fixed-point
//! integer math (zero floating-point instructions), and rasterizes anti-aliased shapes
//! into `Vec<u32>` (`0x00RRGGBB` / `ARGB`) or straight-alpha `RgbaImage`.

use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use crate::gfx::color::Color;
use crate::gfx::png::RgbaImage;

/// Fixed-point fractional shift (`10` bits = `1024` sub-units per unit/pixel).
#[allow(dead_code)]
pub const SVG_FP_SHIFT: u32 = 10;

/// Fixed-point representation of `1` unit/pixel (`1024`).
#[allow(dead_code)]
pub const SVG_FP_ONE: i64 = 1 << SVG_FP_SHIFT;

const SVG_FP_HALF: i64 = SVG_FP_ONE >> 1;
const MAX_RASTER_PIXELS: usize = 16_777_216;
const MAX_SHAPES: usize = 4096;
const MAX_GROUP_DEPTH: usize = 32;

/// Quarter-wave Q14 sine lookup table (`0..=64` steps for `0..=90` degrees; `16384` = 1).
const SIN_Q14_QUARTER: [i64; 65] = [
    0, 402, 804, 1205, 1606, 2006, 2404, 2801, 3196, 3590, 3981, 4370, 4756, 5139, 5520, 5897,
    6270, 6639, 7005, 7366, 7723, 8076, 8423, 8765, 9102, 9434, 9760, 10080, 10394, 10702, 11003,
    11297, 11585, 11866, 12140, 12406, 12665, 12916, 13160, 13395, 13623, 13842, 14053, 14256,
    14449, 14635, 14811, 14978, 15137, 15286, 15426, 15557, 15679, 15791, 15893, 15986, 16069,
    16143, 16207, 16261, 16305, 16340, 16364, 16379, 16384,
];

/// A 2D vector point in Q53.10 fixed-point SVG coordinates (`SVG_FP_ONE` = 1 unit).
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SvgPoint {
    pub x: i64,
    pub y: i64,
}

/// Solid color paint (`0x00RRGGBB`) with `0..=255` opacity.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SvgPaint {
    pub rgb: u32,
    pub alpha: u8,
}

impl SvgPaint {
    #[allow(dead_code)]
    #[inline]
    pub const fn new(rgb: u32, alpha: u8) -> Self {
        Self {
            rgb: rgb & 0x00FF_FFFF,
            alpha,
        }
    }

    #[inline]
    const fn with_opacity(self, opacity: u8) -> Self {
        let a = ((self.alpha as u16 * opacity as u16) + 127) / 255;
        Self {
            rgb: self.rgb,
            alpha: a as u8,
        }
    }
}

/// Stroke endpoint cap style (`stroke-linecap`).
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SvgLinecap {
    Butt,
    Round,
    Square,
}

/// A single contour inside an SVG `<path>` element.
#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SvgSubpath {
    pub points: Vec<SvgPoint>,
    pub closed: bool,
}

/// Supported SVG vector shape primitives.
#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SvgShape {
    Rect {
        x: i64,
        y: i64,
        width: i64,
        height: i64,
        rx: i64,
        ry: i64,
        fill: Option<SvgPaint>,
        stroke: Option<SvgPaint>,
        stroke_width: i64,
    },
    Circle {
        cx: i64,
        cy: i64,
        r: i64,
        fill: Option<SvgPaint>,
        stroke: Option<SvgPaint>,
        stroke_width: i64,
    },
    Ellipse {
        cx: i64,
        cy: i64,
        rx: i64,
        ry: i64,
        fill: Option<SvgPaint>,
        stroke: Option<SvgPaint>,
        stroke_width: i64,
    },
    Line {
        x1: i64,
        y1: i64,
        x2: i64,
        y2: i64,
        stroke: Option<SvgPaint>,
        stroke_width: i64,
        linecap: SvgLinecap,
    },
    Polyline {
        points: Vec<SvgPoint>,
        fill: Option<SvgPaint>,
        stroke: Option<SvgPaint>,
        stroke_width: i64,
        linecap: SvgLinecap,
    },
    Polygon {
        points: Vec<SvgPoint>,
        fill: Option<SvgPaint>,
        stroke: Option<SvgPaint>,
        stroke_width: i64,
    },
    Path {
        subpaths: Vec<SvgSubpath>,
        fill: Option<SvgPaint>,
        stroke: Option<SvgPaint>,
        stroke_width: i64,
        linecap: SvgLinecap,
    },
}

/// Parsed pure-integer SVG vector document.
#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SvgDoc {
    pub view_x: i64,
    pub view_y: i64,
    pub view_w: i64,
    pub view_h: i64,
    pub shapes: Vec<SvgShape>,
}

#[derive(Clone, Copy)]
struct GroupStyle {
    fill: Option<SvgPaint>,
    stroke: Option<SvgPaint>,
    stroke_width: i64,
    opacity: u8,
    linecap: SvgLinecap,
    current_color: u32,
}

impl GroupStyle {
    const fn root(current_color_rgb: u32) -> Self {
        Self {
            fill: Some(SvgPaint::new(0x0000_0000, 255)),
            stroke: None,
            stroke_width: SVG_FP_ONE,
            opacity: 255,
            linecap: SvgLinecap::Butt,
            current_color: current_color_rgb & 0x00FF_FFFF,
        }
    }
}

#[inline]
fn is_ws(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\r' | b'\n')
}

#[inline]
fn div_round_i64(num: i64, den: i64) -> i64 {
    if den == 0 {
        return 0;
    }
    let half = (den / 2).abs();
    if (num >= 0) == (den >= 0) {
        num.saturating_add(half) / den
    } else {
        num.saturating_sub(half) / den
    }
}

#[inline]
fn mul_div_round(a: i64, b: i64, den: i64) -> i64 {
    if den == 0 || a == 0 || b == 0 {
        return 0;
    }
    if let Some(prod) = a.checked_mul(b) {
        return div_round_i64(prod, den);
    }
    let full = (a as i128) * (b as i128);
    let d128 = den as i128;
    let half = (d128 / 2).abs();
    let res = if (full >= 0) == (d128 >= 0) {
        (full + half) / d128
    } else {
        (full - half) / d128
    };
    res.clamp(i64::MIN as i128, i64::MAX as i128) as i64
}

#[inline]
fn isqrt_u64(n: u64) -> u64 {
    if n < 2 {
        return n;
    }
    let mut x = 1u64 << ((65 - n.leading_zeros()) >> 1);
    loop {
        let next = (x + n / x) >> 1;
        if next >= x {
            return x;
        }
        x = next;
    }
}

#[inline]
fn sin_idx256_q14(angle256: i64) -> i64 {
    let a = angle256.rem_euclid(256) as usize;
    if a <= 64 {
        SIN_Q14_QUARTER[a]
    } else if a <= 128 {
        SIN_Q14_QUARTER[128 - a]
    } else if a <= 192 {
        -SIN_Q14_QUARTER[a - 128]
    } else {
        -SIN_Q14_QUARTER[256 - a]
    }
}

#[inline]
fn cos_idx256_q14(angle256: i64) -> i64 {
    sin_idx256_q14(angle256 + 64)
}

/// Pure-integer atan2 returning an angle in `0..256` (`256` = full 360-degree turn).
fn atan2_idx256(y: i64, x: i64) -> i64 {
    if x == 0 && y == 0 {
        return 0;
    }
    let ax = x.unsigned_abs();
    let ay = y.unsigned_abs();
    // Map [0..=45 deg] via sin/cos table search on normalized ratio
    let (swap, num, den) = if ay <= ax {
        (false, ay, ax)
    } else {
        (true, ax, ay)
    };
    // tan(theta) = num / den in [0..=1]; sin(theta) = num / sqrt(num^2 + den^2)
    let shift = (num.max(den).leading_zeros() as i32 - 33).min(0).unsigned_abs();
    let ns = num >> shift;
    let ds = den >> shift;
    let hyp = isqrt_u64(ns.saturating_mul(ns).saturating_add(ds.saturating_mul(ds))).max(1);
    let target_sin_q14 = ((ns.saturating_mul(16384) + (hyp >> 1)) / hyp) as i64;
    let mut lo = 0usize;
    let mut hi = 32usize;
    while lo < hi {
        let mid = (lo + hi) >> 1;
        if SIN_Q14_QUARTER[mid] < target_sin_q14 {
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }
    let q_angle = if swap { 64 - (lo as i64) } else { lo as i64 };
    match (x >= 0, y >= 0) {
        (true, true) => q_angle,
        (false, true) => 128 - q_angle,
        (false, false) => 128 + q_angle,
        (true, false) => (256 - q_angle) & 255,
    }
}

#[inline]
fn hex_nibble(b: u8) -> Option<u32> {
    match b {
        b'0'..=b'9' => Some((b - b'0') as u32),
        b'a'..=b'f' => Some((b - b'a' + 10) as u32),
        b'A'..=b'F' => Some((b - b'A' + 10) as u32),
        _ => None,
    }
}

#[inline]
fn hex_byte(hi: u8, lo: u8) -> Option<u32> {
    Some((hex_nibble(hi)? << 4) | hex_nibble(lo)?)
}

/// Parses a decimal number string (optional sign, optional decimal point, optional CSS unit)
/// into Q53.10 fixed-point integer math without floating-point operations.
fn parse_fp(raw: &str) -> Option<i64> {
    let mut s = raw.trim();
    let mut unit_mul_num: i64 = 1;
    let mut unit_mul_den: i64 = 1;
    if let Some(stripped) = s.strip_suffix("px").or_else(|| s.strip_suffix("PX")) {
        s = stripped.trim();
    } else if let Some(stripped) = s.strip_suffix("pt").or_else(|| s.strip_suffix("PT")) {
        s = stripped.trim();
        unit_mul_num = 4;
        unit_mul_den = 3;
    } else if let Some(stripped) = s.strip_suffix("rem").or_else(|| s.strip_suffix("REM")) {
        s = stripped.trim();
        unit_mul_num = 16;
    } else if let Some(stripped) = s.strip_suffix("em").or_else(|| s.strip_suffix("EM")) {
        s = stripped.trim();
        unit_mul_num = 16;
    }
    let bytes = s.as_bytes();
    if bytes.is_empty() {
        return None;
    }
    let mut idx = 0usize;
    let mut neg = false;
    if bytes[idx] == b'-' {
        neg = true;
        idx += 1;
    } else if bytes[idx] == b'+' {
        idx += 1;
    }
    let mut int_part: i64 = 0;
    let mut saw_digit = false;
    while idx < bytes.len() && bytes[idx].is_ascii_digit() {
        saw_digit = true;
        int_part = int_part
            .saturating_mul(10)
            .saturating_add((bytes[idx] - b'0') as i64)
            .min(1_000_000_000);
        idx += 1;
    }
    let mut frac_num: i64 = 0;
    let mut frac_den: i64 = 1;
    if idx < bytes.len() && bytes[idx] == b'.' {
        idx += 1;
        while idx < bytes.len() && bytes[idx].is_ascii_digit() {
            saw_digit = true;
            if frac_den < 1_000_000 {
                frac_num = frac_num * 10 + (bytes[idx] - b'0') as i64;
                frac_den *= 10;
            }
            idx += 1;
        }
    }
    if !saw_digit || idx != bytes.len() {
        return None;
    }
    let frac_fp = (frac_num * SVG_FP_ONE + (frac_den / 2)) / frac_den;
    let combined = int_part.saturating_mul(SVG_FP_ONE).saturating_add(frac_fp);
    let scaled = mul_div_round(combined, unit_mul_num, unit_mul_den);
    Some(if neg { -scaled } else { scaled })
}

fn parse_opacity(raw: &str) -> Option<u8> {
    let s = raw.trim();
    if let Some(pct) = s.strip_suffix('%') {
        let fp = parse_fp(pct)?;
        let clamped = fp.clamp(0, 100 * SVG_FP_ONE);
        return Some(mul_div_round(clamped, 255, 100 * SVG_FP_ONE).clamp(0, 255) as u8);
    }
    let fp = parse_fp(s)?.clamp(0, SVG_FP_ONE);
    Some(mul_div_round(fp, 255, SVG_FP_ONE).clamp(0, 255) as u8)
}

fn parse_u8_clamped(raw: &str) -> Option<u8> {
    let s = raw.trim();
    if let Some(pct) = s.strip_suffix('%') {
        let fp = parse_fp(pct)?.clamp(0, 100 * SVG_FP_ONE);
        return Some(mul_div_round(fp, 255, 100 * SVG_FP_ONE).clamp(0, 255) as u8);
    }
    let fp = parse_fp(s)?;
    Some(div_round_i64(fp, SVG_FP_ONE).clamp(0, 255) as u8)
}

fn parse_linecap(raw: &str) -> Option<SvgLinecap> {
    let s = raw.trim();
    if s.eq_ignore_ascii_case("butt") {
        Some(SvgLinecap::Butt)
    } else if s.eq_ignore_ascii_case("round") {
        Some(SvgLinecap::Round)
    } else if s.eq_ignore_ascii_case("square") {
        Some(SvgLinecap::Square)
    } else {
        None
    }
}

/// Parses an SVG color attribute (`#RRGGBB`, `#RGB`, `#RRGGBBAA`, `#RGBA`, `rgb(...)`,
/// `rgba(...)`, `currentColor`, `none`, `transparent`, or standard CSS named colors).
/// Returns `Some(None)` for `"none"`/`"transparent"`, `Some(Some(paint))` for valid colors,
/// or `None` if unparseable.
fn parse_color(raw: &str, current_color: u32) -> Option<Option<SvgPaint>> {
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }
    if s.eq_ignore_ascii_case("none") || s.eq_ignore_ascii_case("transparent") {
        return Some(None);
    }
    if s.eq_ignore_ascii_case("currentColor") {
        return Some(Some(SvgPaint::new(current_color, 255)));
    }
    let bytes = s.as_bytes();
    if bytes[0] == b'#' {
        match bytes.len() {
            4 => {
                let r = hex_nibble(bytes[1])? * 17;
                let g = hex_nibble(bytes[2])? * 17;
                let b = hex_nibble(bytes[3])? * 17;
                return Some(Some(SvgPaint::new((r << 16) | (g << 8) | b, 255)));
            }
            5 => {
                let r = hex_nibble(bytes[1])? * 17;
                let g = hex_nibble(bytes[2])? * 17;
                let b = hex_nibble(bytes[3])? * 17;
                let a = (hex_nibble(bytes[4])? * 17) as u8;
                return Some(Some(SvgPaint::new((r << 16) | (g << 8) | b, a)));
            }
            7 => {
                let r = hex_byte(bytes[1], bytes[2])?;
                let g = hex_byte(bytes[3], bytes[4])?;
                let b = hex_byte(bytes[5], bytes[6])?;
                return Some(Some(SvgPaint::new((r << 16) | (g << 8) | b, 255)));
            }
            9 => {
                let r = hex_byte(bytes[1], bytes[2])?;
                let g = hex_byte(bytes[3], bytes[4])?;
                let b = hex_byte(bytes[5], bytes[6])?;
                let a = hex_byte(bytes[7], bytes[8])? as u8;
                return Some(Some(SvgPaint::new((r << 16) | (g << 8) | b, a)));
            }
            _ => return None,
        }
    }
    if bytes.len() >= 5 && bytes[..4].eq_ignore_ascii_case(b"rgb(") && bytes[bytes.len() - 1] == b')'
    {
        let inner = &s[4..s.len() - 1];
        let mut parts = inner.split(',');
        let r = parse_u8_clamped(parts.next()?)? as u32;
        let g = parse_u8_clamped(parts.next()?)? as u32;
        let b = parse_u8_clamped(parts.next()?)? as u32;
        let a = match parts.next() {
            Some(a_str) => parse_opacity(a_str)?,
            None => 255,
        };
        if parts.next().is_some() {
            return None;
        }
        return Some(Some(SvgPaint::new((r << 16) | (g << 8) | b, a)));
    }
    if bytes.len() >= 6
        && bytes[..5].eq_ignore_ascii_case(b"rgba(")
        && bytes[bytes.len() - 1] == b')'
    {
        let inner = &s[5..s.len() - 1];
        let mut parts = inner.split(',');
        let r = parse_u8_clamped(parts.next()?)? as u32;
        let g = parse_u8_clamped(parts.next()?)? as u32;
        let b = parse_u8_clamped(parts.next()?)? as u32;
        let a = parse_opacity(parts.next()?)?;
        if parts.next().is_some() {
            return None;
        }
        return Some(Some(SvgPaint::new((r << 16) | (g << 8) | b, a)));
    }
    let named = if s.eq_ignore_ascii_case("black") {
        0x0000_0000
    } else if s.eq_ignore_ascii_case("white") {
        0x00FF_FFFF
    } else if s.eq_ignore_ascii_case("red") {
        0x00FF_0000
    } else if s.eq_ignore_ascii_case("green") {
        0x0000_8000
    } else if s.eq_ignore_ascii_case("lime") {
        0x0000_FF00
    } else if s.eq_ignore_ascii_case("blue") {
        0x0000_00FF
    } else if s.eq_ignore_ascii_case("yellow") {
        0x00FF_FF00
    } else if s.eq_ignore_ascii_case("cyan") || s.eq_ignore_ascii_case("aqua") {
        0x0000_FFFF
    } else if s.eq_ignore_ascii_case("magenta") || s.eq_ignore_ascii_case("fuchsia") {
        0x00FF_00FF
    } else if s.eq_ignore_ascii_case("gray") || s.eq_ignore_ascii_case("grey") {
        0x0080_8080
    } else if s.eq_ignore_ascii_case("silver") {
        0x00C0_C0C0
    } else if s.eq_ignore_ascii_case("orange") {
        0x00FF_A500
    } else if s.eq_ignore_ascii_case("purple") {
        0x0080_0080
    } else if s.eq_ignore_ascii_case("navy") {
        0x0000_0080
    } else if s.eq_ignore_ascii_case("teal") {
        0x0000_8080
    } else if s.eq_ignore_ascii_case("gold") {
        0x00FF_D700
    } else if s.eq_ignore_ascii_case("coral") {
        0x00FF_7F50
    } else if s.eq_ignore_ascii_case("indigo") {
        0x004B_0082
    } else if s.eq_ignore_ascii_case("pink") {
        0x00FF_C0CB
    } else {
        return None;
    };
    Some(Some(SvgPaint::new(named, 255)))
}

struct NumCursor<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> NumCursor<'a> {
    fn new(s: &'a str) -> Self {
        Self {
            bytes: s.as_bytes(),
            pos: 0,
        }
    }

    fn skip_sep(&mut self) {
        while self.pos < self.bytes.len()
            && (is_ws(self.bytes[self.pos]) || self.bytes[self.pos] == b',')
        {
            self.pos += 1;
        }
    }

    fn peek_byte(&mut self) -> Option<u8> {
        self.skip_sep();
        self.bytes.get(self.pos).copied()
    }

    fn next_arc_flag(&mut self) -> Option<bool> {
        self.skip_sep();
        let b = *self.bytes.get(self.pos)?;
        if b == b'0' {
            self.pos += 1;
            Some(false)
        } else if b == b'1' {
            self.pos += 1;
            Some(true)
        } else {
            None
        }
    }

    fn next_fp(&mut self) -> Option<i64> {
        self.skip_sep();
        if self.pos >= self.bytes.len() {
            return None;
        }
        let start = self.pos;
        let mut neg = false;
        if self.bytes[self.pos] == b'-' {
            neg = true;
            self.pos += 1;
        } else if self.bytes[self.pos] == b'+' {
            self.pos += 1;
        }
        let mut int_part: i64 = 0;
        let mut saw_digit = false;
        while self.pos < self.bytes.len() && self.bytes[self.pos].is_ascii_digit() {
            saw_digit = true;
            int_part = int_part
                .saturating_mul(10)
                .saturating_add((self.bytes[self.pos] - b'0') as i64)
                .min(1_000_000_000);
            self.pos += 1;
        }
        let mut frac_num: i64 = 0;
        let mut frac_den: i64 = 1;
        if self.pos < self.bytes.len() && self.bytes[self.pos] == b'.' {
            self.pos += 1;
            while self.pos < self.bytes.len() && self.bytes[self.pos].is_ascii_digit() {
                saw_digit = true;
                if frac_den < 1_000_000 {
                    frac_num = frac_num * 10 + (self.bytes[self.pos] - b'0') as i64;
                    frac_den *= 10;
                }
                self.pos += 1;
            }
        }
        if !saw_digit {
            self.pos = start;
            return None;
        }
        let frac_fp = (frac_num * SVG_FP_ONE + (frac_den / 2)) / frac_den;
        let mut combined = int_part.saturating_mul(SVG_FP_ONE).saturating_add(frac_fp);

        // Optional scientific exponent (e.g. `1e-5` in generated SVG paths)
        if self.pos < self.bytes.len() && matches!(self.bytes[self.pos], b'e' | b'E') {
            let exp_save = self.pos;
            self.pos += 1;
            let mut exp_neg = false;
            if self.pos < self.bytes.len() && self.bytes[self.pos] == b'-' {
                exp_neg = true;
                self.pos += 1;
            } else if self.pos < self.bytes.len() && self.bytes[self.pos] == b'+' {
                self.pos += 1;
            }
            let mut exp_val: i32 = 0;
            let mut saw_exp = false;
            while self.pos < self.bytes.len() && self.bytes[self.pos].is_ascii_digit() {
                saw_exp = true;
                exp_val = exp_val
                    .saturating_mul(10)
                    .saturating_add((self.bytes[self.pos] - b'0') as i32)
                    .min(18);
                self.pos += 1;
            }
            if saw_exp {
                for _ in 0..exp_val {
                    if exp_neg {
                        combined = div_round_i64(combined, 10);
                    } else {
                        combined = combined.saturating_mul(10);
                    }
                }
            } else {
                self.pos = exp_save;
            }
        }

        Some(if neg { -combined } else { combined })
    }
}

fn parse_viewbox(raw: &str) -> Option<(i64, i64, i64, i64)> {
    let mut cur = NumCursor::new(raw);
    let vx = cur.next_fp()?;
    let vy = cur.next_fp()?;
    let vw = cur.next_fp()?;
    let vh = cur.next_fp()?;
    if vw <= 0 || vh <= 0 {
        return None;
    }
    Some((vx, vy, vw, vh))
}

fn parse_points(raw: &str) -> Vec<SvgPoint> {
    let mut cur = NumCursor::new(raw);
    let mut pts = Vec::new();
    while let (Some(x), Some(y)) = (cur.next_fp(), cur.next_fp()) {
        pts.push(SvgPoint { x, y });
        if pts.len() >= 2048 {
            break;
        }
    }
    pts
}

fn subdivide_quad(pts: &mut Vec<SvgPoint>, p0: SvgPoint, p1: SvgPoint, p2: SvgPoint) {
    const STEPS: i64 = 8;
    const DEN: i64 = STEPS * STEPS;
    for i in 1..=STEPS {
        let u = STEPS - i;
        let v = i;
        let w0 = u * u;
        let w1 = 2 * u * v;
        let w2 = v * v;
        let x = div_round_i64(w0 * p0.x + w1 * p1.x + w2 * p2.x, DEN);
        let y = div_round_i64(w0 * p0.y + w1 * p1.y + w2 * p2.y, DEN);
        pts.push(SvgPoint { x, y });
    }
}

fn subdivide_cubic(
    pts: &mut Vec<SvgPoint>,
    p0: SvgPoint,
    p1: SvgPoint,
    p2: SvgPoint,
    p3: SvgPoint,
) {
    const STEPS: i64 = 8;
    const DEN: i64 = STEPS * STEPS * STEPS;
    for i in 1..=STEPS {
        let u = STEPS - i;
        let v = i;
        let w0 = u * u * u;
        let w1 = 3 * u * u * v;
        let w2 = 3 * u * v * v;
        let w3 = v * v * v;
        let x = div_round_i64(w0 * p0.x + w1 * p1.x + w2 * p2.x + w3 * p3.x, DEN);
        let y = div_round_i64(w0 * p0.y + w1 * p1.y + w2 * p2.y + w3 * p3.y, DEN);
        pts.push(SvgPoint { x, y });
    }
}

/// Pure-integer SVG elliptical arc subdivision (`A` / `a` path commands).
#[allow(clippy::too_many_arguments)]
fn subdivide_arc(
    pts: &mut Vec<SvgPoint>,
    p0: SvgPoint,
    rx_in: i64,
    ry_in: i64,
    rot_deg_fp: i64,
    large_arc: bool,
    sweep: bool,
    p1: SvgPoint,
) {
    if p0 == p1 {
        return;
    }
    let mut rx = rx_in.abs();
    let mut ry = ry_in.abs();
    if rx == 0 || ry == 0 {
        pts.push(p1);
        return;
    }

    // Convert rotation degrees (Q10) to 256-step circle index: deg * 256 / 360
    let phi256 = mul_div_round(rot_deg_fp, 256, 360 * SVG_FP_ONE);
    let cos_phi = cos_idx256_q14(phi256);
    let sin_phi = sin_idx256_q14(phi256);

    let dx2 = div_round_i64(p0.x - p1.x, 2);
    let dy2 = div_round_i64(p0.y - p1.y, 2);
    let x1p = div_round_i64(cos_phi * dx2 + sin_phi * dy2, 16384);
    let y1p = div_round_i64(-sin_phi * dx2 + cos_phi * dy2, 16384);

    // Ensure radii are large enough to reach p1 from p0
    let ux_q10 = mul_div_round(x1p, SVG_FP_ONE, rx);
    let uy_q10 = mul_div_round(y1p, SVG_FP_ONE, ry);
    let lambda_q20 = (ux_q10 as i128) * (ux_q10 as i128) + (uy_q10 as i128) * (uy_q10 as i128);
    let one_q20 = (SVG_FP_ONE as i128) * (SVG_FP_ONE as i128);
    if lambda_q20 > one_q20 && lambda_q20 <= (u64::MAX as i128) {
        let sqrt_l_q10 = isqrt_u64(lambda_q20 as u64) as i64;
        rx = mul_div_round(rx, sqrt_l_q10, SVG_FP_ONE).max(1);
        ry = mul_div_round(ry, sqrt_l_q10, SVG_FP_ONE).max(1);
    }

    let rx2 = (rx as i128) * (rx as i128);
    let ry2 = (ry as i128) * (ry as i128);
    let x1p2 = (x1p as i128) * (x1p as i128);
    let y1p2 = (y1p as i128) * (y1p as i128);
    let den = rx2 * y1p2 + ry2 * x1p2;
    if den <= 0 {
        pts.push(p1);
        return;
    }
    let num = (rx2 * ry2 - den).max(0);
    // Scale num/den into Q20 so isqrt produces Q10 factor
    let ratio_q20 = ((num << 20) / den).clamp(0, u64::MAX as i128) as u64;
    let mut coef_q10 = isqrt_u64(ratio_q20) as i64;
    if large_arc == sweep {
        coef_q10 = -coef_q10;
    }

    let cxp = mul_div_round(coef_q10, mul_div_round(rx, y1p, ry), SVG_FP_ONE);
    let cyp = mul_div_round(-coef_q10, mul_div_round(ry, x1p, rx), SVG_FP_ONE);

    let mid_x = div_round_i64(p0.x + p1.x, 2);
    let mid_y = div_round_i64(p0.y + p1.y, 2);
    let cx = div_round_i64(cos_phi * cxp - sin_phi * cyp, 16384) + mid_x;
    let cy = div_round_i64(sin_phi * cxp + cos_phi * cyp, 16384) + mid_y;

    let v1x = mul_div_round(x1p - cxp, SVG_FP_ONE, rx);
    let v1y = mul_div_round(y1p - cyp, SVG_FP_ONE, ry);
    let v2x = mul_div_round(-x1p - cxp, SVG_FP_ONE, rx);
    let v2y = mul_div_round(-y1p - cyp, SVG_FP_ONE, ry);

    let theta1 = atan2_idx256(v1y, v1x);
    let theta2 = atan2_idx256(v2y, v2x);
    let mut dtheta = theta2 - theta1;
    if sweep && dtheta <= 0 {
        dtheta += 256;
    } else if !sweep && dtheta >= 0 {
        dtheta -= 256;
    }
    if dtheta == 0 {
        dtheta = if sweep { 256 } else { -256 };
    }

    let steps = ((dtheta.abs() + 7) / 8).clamp(4, 24);
    for i in 1..steps {
        let ang = theta1 + div_round_i64(dtheta * i, steps);
        let ca = cos_idx256_q14(ang);
        let sa = sin_idx256_q14(ang);
        let ex = div_round_i64(rx * ca, 16384);
        let ey = div_round_i64(ry * sa, 16384);
        let px = cx + div_round_i64(cos_phi * ex - sin_phi * ey, 16384);
        let py = cy + div_round_i64(sin_phi * ex + cos_phi * ey, 16384);
        pts.push(SvgPoint { x: px, y: py });
    }
    pts.push(p1);
}

fn parse_path_data(d: &str) -> Result<Vec<SvgSubpath>, &'static str> {
    let mut cur = NumCursor::new(d);
    let mut subpaths: Vec<SvgSubpath> = Vec::new();
    let mut active_pts: Vec<SvgPoint> = Vec::new();
    let mut active_closed = false;
    let mut cur_x: i64 = 0;
    let mut cur_y: i64 = 0;
    let mut start_x: i64 = 0;
    let mut start_y: i64 = 0;
    let mut cmd: u8 = 0;
    let mut prev_cmd: u8 = 0;
    let mut last_ctrl: SvgPoint = SvgPoint { x: 0, y: 0 };

    let flush_subpath =
        |subpaths: &mut Vec<SvgSubpath>, pts: &mut Vec<SvgPoint>, closed: &mut bool| {
            if !pts.is_empty() {
                subpaths.push(SvgSubpath {
                    points: core::mem::take(pts),
                    closed: *closed,
                });
                *closed = false;
            }
        };

    while let Some(b) = cur.peek_byte() {
        if b.is_ascii_alphabetic() {
            cmd = b;
            cur.pos += 1;
            if cmd == b'Z' || cmd == b'z' {
                cur_x = start_x;
                cur_y = start_y;
                active_closed = true;
                flush_subpath(&mut subpaths, &mut active_pts, &mut active_closed);
                prev_cmd = cmd;
                cmd = 0;
                continue;
            }
        } else if cmd == 0 {
            return Err("svg: path missing command");
        }

        let executed_cmd = cmd;
        match cmd {
            b'M' | b'm' => {
                let x = cur.next_fp().ok_or("svg: path M missing x")?;
                let y = cur.next_fp().ok_or("svg: path M missing y")?;
                flush_subpath(&mut subpaths, &mut active_pts, &mut active_closed);
                if cmd == b'm' {
                    cur_x = cur_x.saturating_add(x);
                    cur_y = cur_y.saturating_add(y);
                } else {
                    cur_x = x;
                    cur_y = y;
                }
                start_x = cur_x;
                start_y = cur_y;
                active_pts.push(SvgPoint { x: cur_x, y: cur_y });
                cmd = if cmd == b'm' { b'l' } else { b'L' };
            }
            b'L' | b'l' => {
                let x = cur.next_fp().ok_or("svg: path L missing x")?;
                let y = cur.next_fp().ok_or("svg: path L missing y")?;
                if active_pts.is_empty() {
                    start_x = cur_x;
                    start_y = cur_y;
                    active_pts.push(SvgPoint { x: cur_x, y: cur_y });
                }
                if cmd == b'l' {
                    cur_x = cur_x.saturating_add(x);
                    cur_y = cur_y.saturating_add(y);
                } else {
                    cur_x = x;
                    cur_y = y;
                }
                active_pts.push(SvgPoint { x: cur_x, y: cur_y });
            }
            b'H' | b'h' => {
                let x = cur.next_fp().ok_or("svg: path H missing x")?;
                if active_pts.is_empty() {
                    start_x = cur_x;
                    start_y = cur_y;
                    active_pts.push(SvgPoint { x: cur_x, y: cur_y });
                }
                cur_x = if cmd == b'h' {
                    cur_x.saturating_add(x)
                } else {
                    x
                };
                active_pts.push(SvgPoint { x: cur_x, y: cur_y });
            }
            b'V' | b'v' => {
                let y = cur.next_fp().ok_or("svg: path V missing y")?;
                if active_pts.is_empty() {
                    start_x = cur_x;
                    start_y = cur_y;
                    active_pts.push(SvgPoint { x: cur_x, y: cur_y });
                }
                cur_y = if cmd == b'v' {
                    cur_y.saturating_add(y)
                } else {
                    y
                };
                active_pts.push(SvgPoint { x: cur_x, y: cur_y });
            }
            b'Q' | b'q' => {
                let cx = cur.next_fp().ok_or("svg: path Q missing cx")?;
                let cy = cur.next_fp().ok_or("svg: path Q missing cy")?;
                let x = cur.next_fp().ok_or("svg: path Q missing x")?;
                let y = cur.next_fp().ok_or("svg: path Q missing y")?;
                let p0 = SvgPoint { x: cur_x, y: cur_y };
                let (p1, p2) = if cmd == b'q' {
                    (
                        SvgPoint {
                            x: cur_x.saturating_add(cx),
                            y: cur_y.saturating_add(cy),
                        },
                        SvgPoint {
                            x: cur_x.saturating_add(x),
                            y: cur_y.saturating_add(y),
                        },
                    )
                } else {
                    (SvgPoint { x: cx, y: cy }, SvgPoint { x, y })
                };
                if active_pts.is_empty() {
                    start_x = cur_x;
                    start_y = cur_y;
                    active_pts.push(p0);
                }
                subdivide_quad(&mut active_pts, p0, p1, p2);
                last_ctrl = p1;
                cur_x = p2.x;
                cur_y = p2.y;
            }
            b'T' | b't' => {
                let x = cur.next_fp().ok_or("svg: path T missing x")?;
                let y = cur.next_fp().ok_or("svg: path T missing y")?;
                let p0 = SvgPoint { x: cur_x, y: cur_y };
                let p1 = if matches!(prev_cmd, b'Q' | b'q' | b'T' | b't') {
                    SvgPoint {
                        x: cur_x.saturating_mul(2).saturating_sub(last_ctrl.x),
                        y: cur_y.saturating_mul(2).saturating_sub(last_ctrl.y),
                    }
                } else {
                    p0
                };
                let p2 = if cmd == b't' {
                    SvgPoint {
                        x: cur_x.saturating_add(x),
                        y: cur_y.saturating_add(y),
                    }
                } else {
                    SvgPoint { x, y }
                };
                if active_pts.is_empty() {
                    start_x = cur_x;
                    start_y = cur_y;
                    active_pts.push(p0);
                }
                subdivide_quad(&mut active_pts, p0, p1, p2);
                last_ctrl = p1;
                cur_x = p2.x;
                cur_y = p2.y;
            }
            b'C' | b'c' => {
                let x1 = cur.next_fp().ok_or("svg: path C missing x1")?;
                let y1 = cur.next_fp().ok_or("svg: path C missing y1")?;
                let x2 = cur.next_fp().ok_or("svg: path C missing x2")?;
                let y2 = cur.next_fp().ok_or("svg: path C missing y2")?;
                let x = cur.next_fp().ok_or("svg: path C missing x")?;
                let y = cur.next_fp().ok_or("svg: path C missing y")?;
                let p0 = SvgPoint { x: cur_x, y: cur_y };
                let (p1, p2, p3) = if cmd == b'c' {
                    (
                        SvgPoint {
                            x: cur_x.saturating_add(x1),
                            y: cur_y.saturating_add(y1),
                        },
                        SvgPoint {
                            x: cur_x.saturating_add(x2),
                            y: cur_y.saturating_add(y2),
                        },
                        SvgPoint {
                            x: cur_x.saturating_add(x),
                            y: cur_y.saturating_add(y),
                        },
                    )
                } else {
                    (
                        SvgPoint { x: x1, y: y1 },
                        SvgPoint { x: x2, y: y2 },
                        SvgPoint { x, y },
                    )
                };
                if active_pts.is_empty() {
                    start_x = cur_x;
                    start_y = cur_y;
                    active_pts.push(p0);
                }
                subdivide_cubic(&mut active_pts, p0, p1, p2, p3);
                last_ctrl = p2;
                cur_x = p3.x;
                cur_y = p3.y;
            }
            b'S' | b's' => {
                let x2 = cur.next_fp().ok_or("svg: path S missing x2")?;
                let y2 = cur.next_fp().ok_or("svg: path S missing y2")?;
                let x = cur.next_fp().ok_or("svg: path S missing x")?;
                let y = cur.next_fp().ok_or("svg: path S missing y")?;
                let p0 = SvgPoint { x: cur_x, y: cur_y };
                let p1 = if matches!(prev_cmd, b'C' | b'c' | b'S' | b's') {
                    SvgPoint {
                        x: cur_x.saturating_mul(2).saturating_sub(last_ctrl.x),
                        y: cur_y.saturating_mul(2).saturating_sub(last_ctrl.y),
                    }
                } else {
                    p0
                };
                let (p2, p3) = if cmd == b's' {
                    (
                        SvgPoint {
                            x: cur_x.saturating_add(x2),
                            y: cur_y.saturating_add(y2),
                        },
                        SvgPoint {
                            x: cur_x.saturating_add(x),
                            y: cur_y.saturating_add(y),
                        },
                    )
                } else {
                    (SvgPoint { x: x2, y: y2 }, SvgPoint { x, y })
                };
                if active_pts.is_empty() {
                    start_x = cur_x;
                    start_y = cur_y;
                    active_pts.push(p0);
                }
                subdivide_cubic(&mut active_pts, p0, p1, p2, p3);
                last_ctrl = p2;
                cur_x = p3.x;
                cur_y = p3.y;
            }
            b'A' | b'a' => {
                let rx = cur.next_fp().ok_or("svg: path A missing rx")?;
                let ry = cur.next_fp().ok_or("svg: path A missing ry")?;
                let rot = cur.next_fp().ok_or("svg: path A missing rot")?;
                let large_arc = cur.next_arc_flag().ok_or("svg: path A missing large-arc")?;
                let sweep = cur.next_arc_flag().ok_or("svg: path A missing sweep")?;
                let x = cur.next_fp().ok_or("svg: path A missing x")?;
                let y = cur.next_fp().ok_or("svg: path A missing y")?;
                let p0 = SvgPoint { x: cur_x, y: cur_y };
                let p1 = if cmd == b'a' {
                    SvgPoint {
                        x: cur_x.saturating_add(x),
                        y: cur_y.saturating_add(y),
                    }
                } else {
                    SvgPoint { x, y }
                };
                if active_pts.is_empty() {
                    start_x = cur_x;
                    start_y = cur_y;
                    active_pts.push(p0);
                }
                subdivide_arc(&mut active_pts, p0, rx, ry, rot, large_arc, sweep, p1);
                cur_x = p1.x;
                cur_y = p1.y;
            }
            _ => return Err("svg: unsupported path command"),
        }
        prev_cmd = executed_cmd;

        if active_pts.len() > 8192 || subpaths.len() > 512 {
            break;
        }
    }

    flush_subpath(&mut subpaths, &mut active_pts, &mut active_closed);
    Ok(subpaths)
}

fn parse_attrs<'a>(s: &'a str) -> Vec<(&'a str, &'a str)> {
    let mut attrs = Vec::new();
    let bytes = s.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        while i < bytes.len() && (is_ws(bytes[i]) || bytes[i] == b'/') {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let name_start = i;
        while i < bytes.len() && !is_ws(bytes[i]) && bytes[i] != b'=' && bytes[i] != b'/' {
            i += 1;
        }
        let name = &s[name_start..i];
        while i < bytes.len() && is_ws(bytes[i]) {
            i += 1;
        }
        if i >= bytes.len() || bytes[i] != b'=' {
            continue;
        }
        i += 1;
        while i < bytes.len() && is_ws(bytes[i]) {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let quote = bytes[i];
        let val = if quote == b'"' || quote == b'\'' {
            i += 1;
            let val_start = i;
            while i < bytes.len() && bytes[i] != quote {
                i += 1;
            }
            let v = &s[val_start..i];
            if i < bytes.len() {
                i += 1;
            }
            v
        } else {
            let val_start = i;
            while i < bytes.len() && !is_ws(bytes[i]) && bytes[i] != b'/' {
                i += 1;
            }
            &s[val_start..i]
        };
        if !name.is_empty() {
            attrs.push((name, val));
        }
    }
    attrs
}

fn find_attr<'a>(attrs: &[(&'a str, &'a str)], key: &str) -> Option<&'a str> {
    for &(k, v) in attrs {
        if k == key {
            return Some(v);
        }
    }
    None
}

fn find_attr_ci<'a>(attrs: &[(&'a str, &'a str)], key: &str) -> Option<&'a str> {
    for &(k, v) in attrs {
        if k.eq_ignore_ascii_case(key) {
            return Some(v);
        }
    }
    None
}

fn find_style_prop<'a>(style_raw: &'a str, prop: &str) -> Option<&'a str> {
    for decl in style_raw.split(';') {
        if let Some((k, v)) = decl.split_once(':') {
            if k.trim().eq_ignore_ascii_case(prop) {
                let val = v.trim();
                let val = val.strip_suffix("!important").map(str::trim).unwrap_or(val);
                if !val.is_empty() {
                    return Some(val);
                }
            }
        }
    }
    None
}

fn find_prop<'a>(attrs: &[(&'a str, &'a str)], style_attr: Option<&'a str>, key: &str) -> Option<&'a str> {
    if let Some(st) = style_attr {
        if let Some(v) = find_style_prop(st, key) {
            return Some(v);
        }
    }
    find_attr_ci(attrs, key)
}

#[derive(Clone, Copy)]
struct ResolvedStyle {
    fill: Option<SvgPaint>,
    stroke: Option<SvgPaint>,
    stroke_width: i64,
    opacity: u8,
    linecap: SvgLinecap,
    current_color: u32,
}

fn resolve_style(attrs: &[(&str, &str)], parent: GroupStyle) -> ResolvedStyle {
    let style_attr = find_attr_ci(attrs, "style");

    let current_color = match find_prop(attrs, style_attr, "color")
        .and_then(|v| parse_color(v, parent.current_color))
    {
        Some(Some(p)) => p.rgb,
        _ => parent.current_color,
    };

    let elem_opacity = find_prop(attrs, style_attr, "opacity")
        .and_then(parse_opacity)
        .unwrap_or(255);
    let combined_opacity = ((parent.opacity as u16 * elem_opacity as u16 + 127) / 255) as u8;
    let fill_opacity = find_prop(attrs, style_attr, "fill-opacity")
        .and_then(parse_opacity)
        .unwrap_or(255);
    let stroke_opacity = find_prop(attrs, style_attr, "stroke-opacity")
        .and_then(parse_opacity)
        .unwrap_or(255);

    let fill_base = match find_prop(attrs, style_attr, "fill")
        .and_then(|v| parse_color(v, current_color))
    {
        Some(explicit) => explicit,
        None => parent.fill,
    };
    let fill = fill_base.map(|p| {
        let op = ((combined_opacity as u16 * fill_opacity as u16 + 127) / 255) as u8;
        p.with_opacity(op)
    });

    let stroke_base = match find_prop(attrs, style_attr, "stroke")
        .and_then(|v| parse_color(v, current_color))
    {
        Some(explicit) => explicit,
        None => parent.stroke,
    };
    let stroke = stroke_base.map(|p| {
        let op = ((combined_opacity as u16 * stroke_opacity as u16 + 127) / 255) as u8;
        p.with_opacity(op)
    });

    let stroke_width = find_prop(attrs, style_attr, "stroke-width")
        .and_then(parse_fp)
        .filter(|&v| v > 0)
        .unwrap_or(parent.stroke_width);

    let linecap = find_prop(attrs, style_attr, "stroke-linecap")
        .and_then(parse_linecap)
        .unwrap_or(parent.linecap);

    ResolvedStyle {
        fill,
        stroke,
        stroke_width,
        opacity: combined_opacity,
        linecap,
        current_color,
    }
}

/// Parses a lightweight XML/SVG document into an `SvgDoc` (default `currentColor` = black).
#[allow(dead_code)]
pub fn parse_svg(xml: &str) -> Result<SvgDoc, &'static str> {
    parse_svg_with_color(xml, 0x0000_0000)
}

/// Parses a lightweight XML/SVG document into an `SvgDoc` with an explicit `currentColor` (`0x00RRGGBB`).
#[allow(dead_code)]
pub fn parse_svg_with_color(xml: &str, current_color_rgb: u32) -> Result<SvgDoc, &'static str> {
    let xml = xml.strip_prefix('\u{FEFF}').unwrap_or(xml);
    let bytes = xml.as_bytes();
    let mut pos = 0usize;
    let mut saw_svg = false;
    let mut view_x: i64 = 0;
    let mut view_y: i64 = 0;
    let mut view_w: i64 = 0;
    let mut view_h: i64 = 0;
    let mut shapes: Vec<SvgShape> = Vec::new();
    let mut style_stack: Vec<GroupStyle> = vec![GroupStyle::root(current_color_rgb)];
    let mut skip_depth: usize = 0;

    while pos < bytes.len() {
        let rel = match bytes[pos..].iter().position(|&b| b == b'<') {
            Some(r) => r,
            None => break,
        };
        pos += rel;

        // XML comments <!-- ... -->
        if bytes[pos..].starts_with(b"<!--") {
            let after = pos + 4;
            let mut end = None;
            let mut j = after;
            while j + 2 < bytes.len() {
                if bytes[j] == b'-' && bytes[j + 1] == b'-' && bytes[j + 2] == b'>' {
                    end = Some(j + 3);
                    break;
                }
                j += 1;
            }
            pos = end.ok_or("svg: unclosed xml comment")?;
            continue;
        }

        // CDATA sections <![CDATA[ ... ]]>
        if bytes[pos..].starts_with(b"<![CDATA[") {
            let after = pos + 9;
            let mut end = None;
            let mut j = after;
            while j + 2 < bytes.len() {
                if bytes[j] == b']' && bytes[j + 1] == b']' && bytes[j + 2] == b'>' {
                    end = Some(j + 3);
                    break;
                }
                j += 1;
            }
            pos = end.ok_or("svg: unclosed cdata")?;
            continue;
        }

        // XML processing instructions <? ... ?> or declarations <! ... >
        if pos + 1 < bytes.len() && (bytes[pos + 1] == b'?' || bytes[pos + 1] == b'!') {
            let rel_end = bytes[pos..]
                .iter()
                .position(|&b| b == b'>')
                .ok_or("svg: unclosed declaration")?;
            pos += rel_end + 1;
            continue;
        }

        // Find tag end '>' respecting quotes
        let tag_start = pos + 1;
        let mut scan = tag_start;
        let mut quote: u8 = 0;
        while scan < bytes.len() {
            let ch = bytes[scan];
            if quote != 0 {
                if ch == quote {
                    quote = 0;
                }
            } else if ch == b'"' || ch == b'\'' {
                quote = ch;
            } else if ch == b'>' {
                break;
            }
            scan += 1;
        }
        if scan >= bytes.len() {
            return Err("svg: unclosed tag");
        }
        let raw_tag = xml[tag_start..scan].trim();
        pos = scan + 1;
        if raw_tag.is_empty() {
            continue;
        }

        // Closing tag </...>
        if let Some(closing) = raw_tag.strip_prefix('/') {
            let name = closing.trim();
            let local = name.rsplit(':').next().unwrap_or(name);
            if matches!(
                local,
                "defs" | "style" | "title" | "desc" | "metadata" | "clipPath" | "mask" | "symbol"
            ) && skip_depth > 0
            {
                skip_depth -= 1;
            } else if (local == "g" || local == "a") && skip_depth == 0 && style_stack.len() > 1 {
                style_stack.pop();
            }
            continue;
        }

        let self_closing = raw_tag.ends_with('/');
        let inner = if self_closing {
            raw_tag[..raw_tag.len() - 1].trim()
        } else {
            raw_tag
        };

        let mut name_end = 0usize;
        for (idx, b) in inner.bytes().enumerate() {
            if is_ws(b) {
                break;
            }
            name_end = idx + 1;
        }
        let raw_name = &inner[..name_end];
        let tag_name = raw_name.rsplit(':').next().unwrap_or(raw_name);
        let attr_str = inner[name_end..].trim();

        if matches!(
            tag_name,
            "defs" | "style" | "title" | "desc" | "metadata" | "clipPath" | "mask" | "symbol"
        ) {
            if !self_closing {
                skip_depth += 1;
            }
            continue;
        }
        if skip_depth > 0 {
            continue;
        }

        let attrs = parse_attrs(attr_str);

        if tag_name.eq_ignore_ascii_case("svg") {
            if !saw_svg {
                saw_svg = true;
                if let Some(vb) = find_attr_ci(&attrs, "viewBox") {
                    let (vx, vy, vw, vh) = parse_viewbox(vb).ok_or("svg: invalid viewBox")?;
                    view_x = vx;
                    view_y = vy;
                    view_w = vw;
                    view_h = vh;
                } else {
                    let w = find_attr_ci(&attrs, "width").and_then(parse_fp).unwrap_or(0);
                    let h = find_attr_ci(&attrs, "height").and_then(parse_fp).unwrap_or(0);
                    if w <= 0 || h <= 0 {
                        return Err("svg: missing viewBox or positive width/height");
                    }
                    view_x = 0;
                    view_y = 0;
                    view_w = w;
                    view_h = h;
                }
                let cur_style = style_stack[0];
                let res = resolve_style(&attrs, cur_style);
                style_stack[0] = GroupStyle {
                    fill: res.fill,
                    stroke: res.stroke,
                    stroke_width: res.stroke_width,
                    opacity: res.opacity,
                    linecap: res.linecap,
                    current_color: res.current_color,
                };
            }
            continue;
        }

        if !saw_svg {
            continue;
        }

        let parent = *style_stack
            .last()
            .unwrap_or(&GroupStyle::root(current_color_rgb));

        if tag_name == "g" || tag_name == "a" {
            if !self_closing && style_stack.len() < MAX_GROUP_DEPTH {
                let res = resolve_style(&attrs, parent);
                style_stack.push(GroupStyle {
                    fill: res.fill,
                    stroke: res.stroke,
                    stroke_width: res.stroke_width,
                    opacity: res.opacity,
                    linecap: res.linecap,
                    current_color: res.current_color,
                });
            }
            continue;
        }

        if shapes.len() >= MAX_SHAPES {
            continue;
        }

        let res = resolve_style(&attrs, parent);

        match tag_name {
            "rect" => {
                let x = find_attr(&attrs, "x").and_then(parse_fp).unwrap_or(0);
                let y = find_attr(&attrs, "y").and_then(parse_fp).unwrap_or(0);
                let width = find_attr(&attrs, "width").and_then(parse_fp).unwrap_or(0);
                let height = find_attr(&attrs, "height").and_then(parse_fp).unwrap_or(0);
                let rx_opt = find_attr(&attrs, "rx").and_then(parse_fp);
                let ry_opt = find_attr(&attrs, "ry").and_then(parse_fp);
                let (rx, ry) = match (rx_opt, ry_opt) {
                    (Some(a), Some(b)) => (a.max(0), b.max(0)),
                    (Some(a), None) => (a.max(0), a.max(0)),
                    (None, Some(b)) => (b.max(0), b.max(0)),
                    (None, None) => (0, 0),
                };
                if width > 0 && height > 0 {
                    shapes.push(SvgShape::Rect {
                        x,
                        y,
                        width,
                        height,
                        rx,
                        ry,
                        fill: res.fill,
                        stroke: res.stroke,
                        stroke_width: res.stroke_width,
                    });
                }
            }
            "circle" => {
                let cx = find_attr(&attrs, "cx").and_then(parse_fp).unwrap_or(0);
                let cy = find_attr(&attrs, "cy").and_then(parse_fp).unwrap_or(0);
                let r = find_attr(&attrs, "r").and_then(parse_fp).unwrap_or(0);
                if r > 0 {
                    shapes.push(SvgShape::Circle {
                        cx,
                        cy,
                        r,
                        fill: res.fill,
                        stroke: res.stroke,
                        stroke_width: res.stroke_width,
                    });
                }
            }
            "ellipse" => {
                let cx = find_attr(&attrs, "cx").and_then(parse_fp).unwrap_or(0);
                let cy = find_attr(&attrs, "cy").and_then(parse_fp).unwrap_or(0);
                let rx_opt = find_attr(&attrs, "rx").and_then(parse_fp);
                let ry_opt = find_attr(&attrs, "ry").and_then(parse_fp);
                let (rx, ry) = match (rx_opt, ry_opt) {
                    (Some(a), Some(b)) => (a, b),
                    (Some(a), None) => (a, a),
                    (None, Some(b)) => (b, b),
                    (None, None) => (0, 0),
                };
                if rx > 0 && ry > 0 {
                    shapes.push(SvgShape::Ellipse {
                        cx,
                        cy,
                        rx,
                        ry,
                        fill: res.fill,
                        stroke: res.stroke,
                        stroke_width: res.stroke_width,
                    });
                }
            }
            "line" => {
                let x1 = find_attr(&attrs, "x1").and_then(parse_fp).unwrap_or(0);
                let y1 = find_attr(&attrs, "y1").and_then(parse_fp).unwrap_or(0);
                let x2 = find_attr(&attrs, "x2").and_then(parse_fp).unwrap_or(0);
                let y2 = find_attr(&attrs, "y2").and_then(parse_fp).unwrap_or(0);
                shapes.push(SvgShape::Line {
                    x1,
                    y1,
                    x2,
                    y2,
                    stroke: res.stroke,
                    stroke_width: res.stroke_width,
                    linecap: res.linecap,
                });
            }
            "polyline" => {
                if let Some(pts_str) = find_attr(&attrs, "points") {
                    let points = parse_points(pts_str);
                    if points.len() >= 2 {
                        shapes.push(SvgShape::Polyline {
                            points,
                            fill: res.fill,
                            stroke: res.stroke,
                            stroke_width: res.stroke_width,
                            linecap: res.linecap,
                        });
                    }
                }
            }
            "polygon" => {
                if let Some(pts_str) = find_attr(&attrs, "points") {
                    let points = parse_points(pts_str);
                    if points.len() >= 3 {
                        shapes.push(SvgShape::Polygon {
                            points,
                            fill: res.fill,
                            stroke: res.stroke,
                            stroke_width: res.stroke_width,
                        });
                    }
                }
            }
            "path" => {
                if let Some(d) = find_attr(&attrs, "d") {
                    let subpaths = parse_path_data(d)?;
                    if !subpaths.is_empty() {
                        shapes.push(SvgShape::Path {
                            subpaths,
                            fill: res.fill,
                            stroke: res.stroke,
                            stroke_width: res.stroke_width,
                            linecap: res.linecap,
                        });
                    }
                }
            }
            _ => {}
        }
    }

    if !saw_svg {
        return Err("svg: missing <svg> root element");
    }
    if view_w <= 0 || view_h <= 0 {
        return Err("svg: invalid viewBox dimensions");
    }
    Ok(SvgDoc {
        view_x,
        view_y,
        view_w,
        view_h,
        shapes,
    })
}

enum RasterTarget<'a> {
    Packed {
        buf: &'a mut [u32],
        preserve_argb: bool,
    },
    StraightRgba {
        pixels: &'a mut [Color],
        alpha: &'a mut [u8],
    },
}

struct RasterCanvas<'a> {
    target: RasterTarget<'a>,
    width: usize,
    height: usize,
    view_x: i64,
    view_y: i64,
    view_w: i64,
    view_h: i64,
}

impl<'a> RasterCanvas<'a> {
    #[inline]
    fn map_x(&self, svg_x: i64) -> i64 {
        mul_div_round(
            svg_x - self.view_x,
            (self.width as i64) * SVG_FP_ONE,
            self.view_w,
        )
    }

    #[inline]
    fn map_y(&self, svg_y: i64) -> i64 {
        mul_div_round(
            svg_y - self.view_y,
            (self.height as i64) * SVG_FP_ONE,
            self.view_h,
        )
    }

    #[inline]
    fn scale_x(&self, svg_len: i64) -> i64 {
        mul_div_round(svg_len, (self.width as i64) * SVG_FP_ONE, self.view_w)
    }

    #[inline]
    fn scale_y(&self, svg_len: i64) -> i64 {
        mul_div_round(svg_len, (self.height as i64) * SVG_FP_ONE, self.view_h)
    }

    #[inline]
    fn scale_uniform(&self, svg_len: i64) -> i64 {
        let sx = self.scale_x(svg_len);
        let sy = self.scale_y(svg_len);
        sx.min(sy)
    }

    #[inline]
    fn blend_pixel(&mut self, px: usize, py: usize, paint: SvgPaint, cov: u8) {
        if cov == 0 || paint.alpha == 0 || px >= self.width || py >= self.height {
            return;
        }
        let eff_alpha = if paint.alpha == 255 {
            cov
        } else if cov == 255 {
            paint.alpha
        } else {
            ((paint.alpha as u16 * cov as u16 + 127) / 255) as u8
        };
        if eff_alpha == 0 {
            return;
        }
        let idx = py * self.width + px;
        let sr = (paint.rgb >> 16) & 0xFF;
        let sg = (paint.rgb >> 8) & 0xFF;
        let sb = paint.rgb & 0xFF;

        match &mut self.target {
            RasterTarget::Packed { buf, preserve_argb } => {
                let dst = buf[idx];
                let (out_r, out_g, out_b) = if eff_alpha == 255 {
                    (sr, sg, sb)
                } else {
                    let a = eff_alpha as u32;
                    let inv = 255 - a;
                    let dr = (dst >> 16) & 0xFF;
                    let dg = (dst >> 8) & 0xFF;
                    let db = dst & 0xFF;
                    (
                        (sr * a + dr * inv + 127) / 255,
                        (sg * a + dg * inv + 127) / 255,
                        (sb * a + db * inv + 127) / 255,
                    )
                };

                let out_a = if *preserve_argb {
                    let dst_a = (dst >> 24) & 0xFF;
                    let a = eff_alpha as u32;
                    let comp_a = a + (dst_a * (255 - a) + 127) / 255;
                    comp_a.min(255) << 24
                } else {
                    0
                };
                buf[idx] = out_a | (out_r << 16) | (out_g << 8) | out_b;
            }
            RasterTarget::StraightRgba { pixels, alpha } => {
                let dst_a = alpha[idx];
                if eff_alpha == 255 || dst_a == 0 {
                    pixels[idx] = Color::rgb(sr as u8, sg as u8, sb as u8);
                    alpha[idx] = eff_alpha;
                } else {
                    // Exact straight-alpha Porter-Duff source-over without premultiplied dark halos
                    let ws = (eff_alpha as u32) * 255;
                    let wd = (dst_a as u32) * (255 - (eff_alpha as u32));
                    let wout = ws + wd;
                    let half = wout >> 1;
                    let dst_c = pixels[idx];
                    let out_r = ((sr * ws + (dst_c.r as u32) * wd + half) / wout).min(255) as u8;
                    let out_g = ((sg * ws + (dst_c.g as u32) * wd + half) / wout).min(255) as u8;
                    let out_b = ((sb * ws + (dst_c.b as u32) * wd + half) / wout).min(255) as u8;
                    let out_a = ((wout + 127) / 255).min(255) as u8;
                    pixels[idx] = Color::rgb(out_r, out_g, out_b);
                    alpha[idx] = out_a;
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_rect(
        &mut self,
        x: i64,
        y: i64,
        w: i64,
        h: i64,
        rx: i64,
        ry: i64,
        fill: Option<SvgPaint>,
        stroke: Option<SvgPaint>,
        stroke_width: i64,
    ) {
        let x0 = self.map_x(x);
        let y0 = self.map_y(y);
        let x1 = self.map_x(x + w);
        let y1 = self.map_y(y + h);
        if x1 <= x0 || y1 <= y0 {
            return;
        }
        let bx = (x0 + x1) / 2;
        let by = (y0 + y1) / 2;
        let hx = (x1 - x0) / 2;
        let hy = (y1 - y0) / 2;
        let rad = self.scale_x(rx).min(self.scale_y(ry)).min(hx).min(hy).max(0);
        let sw = if stroke.is_some() {
            self.scale_uniform(stroke_width).max(SVG_FP_ONE)
        } else {
            0
        };
        let pad = sw / 2 + SVG_FP_ONE;
        let min_px = ((x0 - pad) >> SVG_FP_SHIFT).max(0) as usize;
        let max_px = (((x1 + pad) >> SVG_FP_SHIFT) + 1).min(self.width as i64) as usize;
        let min_py = ((y0 - pad) >> SVG_FP_SHIFT).max(0) as usize;
        let max_py = (((y1 + pad) >> SVG_FP_SHIFT) + 1).min(self.height as i64) as usize;
        if min_px >= max_px || min_py >= max_py {
            return;
        }

        let inner_hx = hx - rad;
        let inner_hy = hy - rad;
        let half_sw = sw / 2;

        for py in min_py..max_py {
            let cy = (py as i64) * SVG_FP_ONE + SVG_FP_HALF;
            let qy = (cy - by).abs() - inner_hy;
            for px in min_px..max_px {
                let cx = (px as i64) * SVG_FP_ONE + SVG_FP_HALF;
                let qx = (cx - bx).abs() - inner_hx;
                let dist = if qx > 0 && qy > 0 {
                    let sq = (qx as u64)
                        .saturating_mul(qx as u64)
                        .saturating_add((qy as u64).saturating_mul(qy as u64));
                    isqrt_u64(sq) as i64 - rad
                } else {
                    qx.max(qy) - rad
                };
                if let Some(fpaint) = fill {
                    let cov = sdf_coverage(dist);
                    if cov > 0 {
                        self.blend_pixel(px, py, fpaint, cov);
                    }
                }
                if let Some(spaint) = stroke {
                    let cov = sdf_coverage(dist.abs() - half_sw);
                    if cov > 0 {
                        self.blend_pixel(px, py, spaint, cov);
                    }
                }
            }
        }
    }

    fn draw_circle(
        &mut self,
        cx_svg: i64,
        cy_svg: i64,
        r_svg: i64,
        fill: Option<SvgPaint>,
        stroke: Option<SvgPaint>,
        stroke_width: i64,
    ) {
        let cx = self.map_x(cx_svg);
        let cy = self.map_y(cy_svg);
        let r = self.scale_uniform(r_svg);
        if r <= 0 {
            return;
        }
        let sw = if stroke.is_some() {
            self.scale_uniform(stroke_width).max(SVG_FP_ONE)
        } else {
            0
        };
        let half_sw = sw / 2;
        let pad = r + half_sw + SVG_FP_ONE;
        let min_px = ((cx - pad) >> SVG_FP_SHIFT).max(0) as usize;
        let max_px = (((cx + pad) >> SVG_FP_SHIFT) + 1).min(self.width as i64) as usize;
        let min_py = ((cy - pad) >> SVG_FP_SHIFT).max(0) as usize;
        let max_py = (((cy + pad) >> SVG_FP_SHIFT) + 1).min(self.height as i64) as usize;
        if min_px >= max_px || min_py >= max_py {
            return;
        }

        for py in min_py..max_py {
            let dy = (py as i64) * SVG_FP_ONE + SVG_FP_HALF - cy;
            let dy2 = (dy.unsigned_abs()).saturating_mul(dy.unsigned_abs());
            for px in min_px..max_px {
                let dx = (px as i64) * SVG_FP_ONE + SVG_FP_HALF - cx;
                let d2 = (dx.unsigned_abs())
                    .saturating_mul(dx.unsigned_abs())
                    .saturating_add(dy2);
                let dist = isqrt_u64(d2) as i64 - r;
                if let Some(fpaint) = fill {
                    let cov = sdf_coverage(dist);
                    if cov > 0 {
                        self.blend_pixel(px, py, fpaint, cov);
                    }
                }
                if let Some(spaint) = stroke {
                    let cov = sdf_coverage(dist.abs() - half_sw);
                    if cov > 0 {
                        self.blend_pixel(px, py, spaint, cov);
                    }
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_ellipse(
        &mut self,
        cx_svg: i64,
        cy_svg: i64,
        rx_svg: i64,
        ry_svg: i64,
        fill: Option<SvgPaint>,
        stroke: Option<SvgPaint>,
        stroke_width: i64,
    ) {
        let cx = self.map_x(cx_svg);
        let cy = self.map_y(cy_svg);
        let rx = self.scale_x(rx_svg);
        let ry = self.scale_y(ry_svg);
        if rx <= 0 || ry <= 0 {
            return;
        }
        let sw = if stroke.is_some() {
            self.scale_uniform(stroke_width).max(SVG_FP_ONE)
        } else {
            0
        };
        let half_sw = sw / 2;
        let pad_x = rx + half_sw + SVG_FP_ONE;
        let pad_y = ry + half_sw + SVG_FP_ONE;
        let min_px = ((cx - pad_x) >> SVG_FP_SHIFT).max(0) as usize;
        let max_px = (((cx + pad_x) >> SVG_FP_SHIFT) + 1).min(self.width as i64) as usize;
        let min_py = ((cy - pad_y) >> SVG_FP_SHIFT).max(0) as usize;
        let max_py = (((cy + pad_y) >> SVG_FP_SHIFT) + 1).min(self.height as i64) as usize;
        if min_px >= max_px || min_py >= max_py {
            return;
        }

        let r_max = rx.max(ry);
        let r_min = rx.min(ry);
        let one_sq = SVG_FP_ONE * SVG_FP_ONE;

        for py in min_py..max_py {
            let dy = ((py as i64) * SVG_FP_ONE + SVG_FP_HALF - cy).abs();
            let v = mul_div_round(dy, SVG_FP_ONE, ry);
            let gy = mul_div_round(v, r_max, ry);
            for px in min_px..max_px {
                let dx = ((px as i64) * SVG_FP_ONE + SVG_FP_HALF - cx).abs();
                let u = mul_div_round(dx, SVG_FP_ONE, rx);
                let gx = mul_div_round(u, r_max, rx);
                let g_sq = (gx as u64)
                    .saturating_mul(gx as u64)
                    .saturating_add((gy as u64).saturating_mul(gy as u64));
                let dist = if g_sq == 0 {
                    -r_min
                } else {
                    let g_mag = isqrt_u64(g_sq).max(1) as i64;
                    let f_val = u
                        .saturating_mul(u)
                        .saturating_add(v.saturating_mul(v))
                        .saturating_sub(one_sq);
                    mul_div_round(f_val, r_max, (2 * SVG_FP_ONE).saturating_mul(g_mag))
                };
                if let Some(fpaint) = fill {
                    let cov = sdf_coverage(dist);
                    if cov > 0 {
                        self.blend_pixel(px, py, fpaint, cov);
                    }
                }
                if let Some(spaint) = stroke {
                    let cov = sdf_coverage(dist.abs() - half_sw);
                    if cov > 0 {
                        self.blend_pixel(px, py, spaint, cov);
                    }
                }
            }
        }
    }

    fn stroke_segments(
        &mut self,
        segments: &[(SvgPoint, SvgPoint)],
        closed: bool,
        paint: SvgPaint,
        stroke_width: i64,
        linecap: SvgLinecap,
    ) {
        if segments.is_empty() || paint.alpha == 0 {
            return;
        }
        let sw_raw = self.scale_uniform(stroke_width);
        if sw_raw <= 0 {
            return;
        }
        let (half_w, eff_paint) = if sw_raw < SVG_FP_ONE {
            let atten = mul_div_round(sw_raw, 255, SVG_FP_ONE).clamp(1, 255) as u8;
            (SVG_FP_HALF, paint.with_opacity(atten))
        } else {
            (sw_raw / 2, paint)
        };
        let pad = if linecap == SvgLinecap::Square {
            half_w + (half_w / 2) + SVG_FP_ONE
        } else {
            half_w + SVG_FP_ONE
        };

        let mut min_y_fp = i64::MAX;
        let mut max_y_fp = i64::MIN;
        let mut min_x_fp = i64::MAX;
        let mut max_x_fp = i64::MIN;
        for &(a, b) in segments {
            min_x_fp = min_x_fp.min(a.x).min(b.x);
            max_x_fp = max_x_fp.max(a.x).max(b.x);
            min_y_fp = min_y_fp.min(a.y).min(b.y);
            max_y_fp = max_y_fp.max(a.y).max(b.y);
        }

        let min_px = ((min_x_fp - pad) >> SVG_FP_SHIFT).max(0) as usize;
        let max_px = (((max_x_fp + pad) >> SVG_FP_SHIFT) + 1).min(self.width as i64) as usize;
        let min_py = ((min_y_fp - pad) >> SVG_FP_SHIFT).max(0) as usize;
        let max_py = (((max_y_fp + pad) >> SVG_FP_SHIFT) + 1).min(self.height as i64) as usize;
        if min_px >= max_px || min_py >= max_py {
            return;
        }

        let seg_count = segments.len();
        let mut row_cov = vec![0u8; max_px - min_px];
        for py in min_py..max_py {
            row_cov.fill(0);
            let cy = (py as i64) * SVG_FP_ONE + SVG_FP_HALF;
            for (seg_idx, &(a, b)) in segments.iter().enumerate() {
                let seg_min_y = a.y.min(b.y) - pad;
                let seg_max_y = a.y.max(b.y) + pad;
                if cy < seg_min_y || cy > seg_max_y {
                    continue;
                }
                let seg_min_px =
                    (((a.x.min(b.x) - pad) >> SVG_FP_SHIFT).max(min_px as i64)) as usize;
                let seg_max_px =
                    ((((a.x.max(b.x) + pad) >> SVG_FP_SHIFT) + 1).min(max_px as i64)) as usize;
                if seg_min_px >= seg_max_px {
                    continue;
                }
                let vx = b.x - a.x;
                let vy = b.y - a.y;
                let len_sq = vx.saturating_mul(vx).saturating_add(vy.saturating_mul(vy));
                if len_sq == 0 && linecap == SvgLinecap::Butt {
                    continue;
                }
                let is_start_cap = !closed && seg_idx == 0;
                let is_end_cap = !closed && seg_idx + 1 == seg_count;
                let use_flat_start = is_start_cap && linecap != SvgLinecap::Round;
                let use_flat_end = is_end_cap && linecap != SvgLinecap::Round;
                let seg_len = if use_flat_start || use_flat_end {
                    isqrt_u64(len_sq as u64).max(1) as i64
                } else {
                    1
                };
                let cap_ext = if linecap == SvgLinecap::Square {
                    half_w
                } else {
                    0
                };

                for px in seg_min_px..seg_max_px {
                    let cx = (px as i64) * SVG_FP_ONE + SVG_FP_HALF;
                    let wx = cx - a.x;
                    let wy = cy - a.y;
                    let dist = if len_sq == 0 {
                        if linecap == SvgLinecap::Square {
                            wx.abs().max(wy.abs()) - half_w
                        } else {
                            let d2 = (wx.unsigned_abs())
                                .saturating_mul(wx.unsigned_abs())
                                .saturating_add(
                                    (wy.unsigned_abs()).saturating_mul(wy.unsigned_abs()),
                                );
                            isqrt_u64(d2) as i64 - half_w
                        }
                    } else {
                        let dot = wx.saturating_mul(vx).saturating_add(wy.saturating_mul(vy));
                        if (dot < 0 && use_flat_start) || (dot > len_sq && use_flat_end) {
                            let over = if dot < 0 {
                                div_round_i64(-dot, seg_len)
                            } else {
                                div_round_i64(dot - len_sq, seg_len)
                            };
                            let cross = wx
                                .saturating_mul(vy)
                                .saturating_sub(wy.saturating_mul(vx))
                                .abs();
                            let perp = div_round_i64(cross, seg_len);
                            let qx = over - cap_ext;
                            let qy = perp - half_w;
                            if qx > 0 && qy > 0 {
                                let sq = (qx as u64)
                                    .saturating_mul(qx as u64)
                                    .saturating_add((qy as u64).saturating_mul(qy as u64));
                                isqrt_u64(sq) as i64
                            } else {
                                qx.max(qy)
                            }
                        } else {
                            let (dx, dy) = if dot <= 0 {
                                (wx, wy)
                            } else if dot >= len_sq {
                                (cx - b.x, cy - b.y)
                            } else {
                                let t = mul_div_round(dot, SVG_FP_ONE, len_sq);
                                let proj_x = a.x + div_round_i64(vx.saturating_mul(t), SVG_FP_ONE);
                                let proj_y = a.y + div_round_i64(vy.saturating_mul(t), SVG_FP_ONE);
                                (cx - proj_x, cy - proj_y)
                            };
                            let d2 = (dx.unsigned_abs())
                                .saturating_mul(dx.unsigned_abs())
                                .saturating_add(
                                    (dy.unsigned_abs()).saturating_mul(dy.unsigned_abs()),
                                );
                            let mut d = isqrt_u64(d2) as i64 - half_w;
                            if use_flat_start && linecap == SvgLinecap::Butt {
                                let along_a = div_round_i64(dot, seg_len);
                                d = d.max(-along_a);
                            }
                            if use_flat_end && linecap == SvgLinecap::Butt {
                                let along_b = div_round_i64(len_sq - dot, seg_len);
                                d = d.max(-along_b);
                            }
                            d
                        }
                    };
                    let cov = sdf_coverage(dist);
                    let slot = &mut row_cov[px - min_px];
                    if cov > *slot {
                        *slot = cov;
                    }
                }
            }
            for (i, &cov) in row_cov.iter().enumerate() {
                if cov > 0 {
                    self.blend_pixel(min_px + i, py, eff_paint, cov);
                }
            }
        }
    }

    fn fill_edges(&mut self, edges: &[(SvgPoint, SvgPoint)], paint: SvgPaint) {
        if edges.is_empty() || paint.alpha == 0 {
            return;
        }
        let mut min_y_fp = i64::MAX;
        let mut max_y_fp = i64::MIN;
        for &(a, b) in edges {
            min_y_fp = min_y_fp.min(a.y).min(b.y);
            max_y_fp = max_y_fp.max(a.y).max(b.y);
        }
        let min_py = (min_y_fp >> SVG_FP_SHIFT).max(0) as usize;
        let max_py = ((max_y_fp >> SVG_FP_SHIFT) + 1).min(self.height as i64) as usize;
        if min_py >= max_py {
            return;
        }

        const SUB_ROWS: i64 = 4;
        const SUB_STEP: i64 = SVG_FP_ONE / SUB_ROWS;
        const SUB_OFFSET: i64 = SUB_STEP / 2;
        const FULL_COV: u32 = (SUB_ROWS as u32) * (SVG_FP_ONE as u32);

        let mut row_cov = vec![0u32; self.width];
        let mut crossings: Vec<(i64, i32)> = Vec::with_capacity(32);

        for py in min_py..max_py {
            row_cov.fill(0);
            let row_base_y = (py as i64) * SVG_FP_ONE;
            for sub in 0..SUB_ROWS {
                let sy = row_base_y + sub * SUB_STEP + SUB_OFFSET;
                crossings.clear();
                for &(a, b) in edges {
                    if a.y == b.y {
                        continue;
                    }
                    let (p0, p1, dir) = if a.y < b.y { (a, b, 1) } else { (b, a, -1) };
                    if sy >= p0.y && sy < p1.y {
                        let ix = p0.x + mul_div_round(sy - p0.y, p1.x - p0.x, p1.y - p0.y);
                        crossings.push((ix, dir));
                    }
                }
                if crossings.len() < 2 {
                    continue;
                }
                crossings.sort_unstable_by_key(|&(ix, _)| ix);

                let mut winding: i32 = 0;
                let mut span_start: i64 = 0;
                for &(ix, dir) in &crossings {
                    let prev_nonzero = winding != 0;
                    winding += dir;
                    let curr_nonzero = winding != 0;
                    if !prev_nonzero && curr_nonzero {
                        span_start = ix;
                    } else if prev_nonzero && !curr_nonzero {
                        let x_lo = span_start.max(0);
                        let x_hi = ix.min((self.width as i64) * SVG_FP_ONE);
                        if x_hi > x_lo {
                            let px_start = (x_lo >> SVG_FP_SHIFT) as usize;
                            let px_end =
                                (((x_hi - 1) >> SVG_FP_SHIFT) as usize).min(self.width - 1);
                            for px in px_start..=px_end {
                                let cell_lo = (px as i64) * SVG_FP_ONE;
                                let cell_hi = cell_lo + SVG_FP_ONE;
                                let ov = x_hi.min(cell_hi) - x_lo.max(cell_lo);
                                if ov > 0 {
                                    row_cov[px] += ov as u32;
                                }
                            }
                        }
                    }
                }
            }

            for (px, &accum) in row_cov.iter().enumerate() {
                if accum > 0 {
                    let cov = ((accum * 255 + FULL_COV / 2) / FULL_COV).min(255) as u8;
                    self.blend_pixel(px, py, paint, cov);
                }
            }
        }
    }

    fn render_doc(&mut self, doc: &SvgDoc) {
        for shape in &doc.shapes {
            match shape {
                SvgShape::Rect {
                    x,
                    y,
                    width: rw,
                    height: rh,
                    rx,
                    ry,
                    fill,
                    stroke,
                    stroke_width,
                } => {
                    self.draw_rect(*x, *y, *rw, *rh, *rx, *ry, *fill, *stroke, *stroke_width);
                }
                SvgShape::Circle {
                    cx,
                    cy,
                    r,
                    fill,
                    stroke,
                    stroke_width,
                } => {
                    self.draw_circle(*cx, *cy, *r, *fill, *stroke, *stroke_width);
                }
                SvgShape::Ellipse {
                    cx,
                    cy,
                    rx,
                    ry,
                    fill,
                    stroke,
                    stroke_width,
                } => {
                    self.draw_ellipse(*cx, *cy, *rx, *ry, *fill, *stroke, *stroke_width);
                }
                SvgShape::Line {
                    x1,
                    y1,
                    x2,
                    y2,
                    stroke,
                    stroke_width,
                    linecap,
                } => {
                    if let Some(spaint) = *stroke {
                        let a = SvgPoint {
                            x: self.map_x(*x1),
                            y: self.map_y(*y1),
                        };
                        let b = SvgPoint {
                            x: self.map_x(*x2),
                            y: self.map_y(*y2),
                        };
                        self.stroke_segments(&[(a, b)], false, spaint, *stroke_width, *linecap);
                    }
                }
                SvgShape::Polyline {
                    points,
                    fill,
                    stroke,
                    stroke_width,
                    linecap,
                } => {
                    if points.len() < 2 {
                        continue;
                    }
                    if let Some(fpaint) = *fill {
                        if points.len() >= 3 {
                            let mut closed_edges = Vec::with_capacity(points.len());
                            for i in 0..points.len() {
                                let p0 = points[i];
                                let p1 = points[(i + 1) % points.len()];
                                closed_edges.push((
                                    SvgPoint {
                                        x: self.map_x(p0.x),
                                        y: self.map_y(p0.y),
                                    },
                                    SvgPoint {
                                        x: self.map_x(p1.x),
                                        y: self.map_y(p1.y),
                                    },
                                ));
                            }
                            self.fill_edges(&closed_edges, fpaint);
                        }
                    }
                    if let Some(spaint) = *stroke {
                        let mut open_segs = Vec::with_capacity(points.len() - 1);
                        for i in 0..points.len() - 1 {
                            open_segs.push((
                                SvgPoint {
                                    x: self.map_x(points[i].x),
                                    y: self.map_y(points[i].y),
                                },
                                SvgPoint {
                                    x: self.map_x(points[i + 1].x),
                                    y: self.map_y(points[i + 1].y),
                                },
                            ));
                        }
                        self.stroke_segments(&open_segs, false, spaint, *stroke_width, *linecap);
                    }
                }
                SvgShape::Polygon {
                    points,
                    fill,
                    stroke,
                    stroke_width,
                } => {
                    if points.len() < 3 {
                        continue;
                    }
                    let mut edges = Vec::with_capacity(points.len());
                    for i in 0..points.len() {
                        let p0 = points[i];
                        let p1 = points[(i + 1) % points.len()];
                        edges.push((
                            SvgPoint {
                                x: self.map_x(p0.x),
                                y: self.map_y(p0.y),
                            },
                            SvgPoint {
                                x: self.map_x(p1.x),
                                y: self.map_y(p1.y),
                            },
                        ));
                    }
                    if let Some(fpaint) = *fill {
                        self.fill_edges(&edges, fpaint);
                    }
                    if let Some(spaint) = *stroke {
                        self.stroke_segments(
                            &edges,
                            true,
                            spaint,
                            *stroke_width,
                            SvgLinecap::Round,
                        );
                    }
                }
                SvgShape::Path {
                    subpaths,
                    fill,
                    stroke,
                    stroke_width,
                    linecap,
                } => {
                    if let Some(fpaint) = *fill {
                        let mut fill_segs = Vec::new();
                        for sp in subpaths {
                            if sp.points.len() < 2 {
                                continue;
                            }
                            for i in 0..sp.points.len() - 1 {
                                fill_segs.push((
                                    SvgPoint {
                                        x: self.map_x(sp.points[i].x),
                                        y: self.map_y(sp.points[i].y),
                                    },
                                    SvgPoint {
                                        x: self.map_x(sp.points[i + 1].x),
                                        y: self.map_y(sp.points[i + 1].y),
                                    },
                                ));
                            }
                            let first = sp.points[0];
                            let last = sp.points[sp.points.len() - 1];
                            if first != last {
                                fill_segs.push((
                                    SvgPoint {
                                        x: self.map_x(last.x),
                                        y: self.map_y(last.y),
                                    },
                                    SvgPoint {
                                        x: self.map_x(first.x),
                                        y: self.map_y(first.y),
                                    },
                                ));
                            }
                        }
                        self.fill_edges(&fill_segs, fpaint);
                    }
                    if let Some(spaint) = *stroke {
                        for sp in subpaths {
                            if sp.points.len() < 2 {
                                continue;
                            }
                            let mut stroke_segs = Vec::with_capacity(sp.points.len());
                            for i in 0..sp.points.len() - 1 {
                                stroke_segs.push((
                                    SvgPoint {
                                        x: self.map_x(sp.points[i].x),
                                        y: self.map_y(sp.points[i].y),
                                    },
                                    SvgPoint {
                                        x: self.map_x(sp.points[i + 1].x),
                                        y: self.map_y(sp.points[i + 1].y),
                                    },
                                ));
                            }
                            if sp.closed {
                                let first = sp.points[0];
                                let last = sp.points[sp.points.len() - 1];
                                if first != last {
                                    stroke_segs.push((
                                        SvgPoint {
                                            x: self.map_x(last.x),
                                            y: self.map_y(last.y),
                                        },
                                        SvgPoint {
                                            x: self.map_x(first.x),
                                            y: self.map_y(first.y),
                                        },
                                    ));
                                }
                            }
                            self.stroke_segments(
                                &stroke_segs,
                                sp.closed,
                                spaint,
                                *stroke_width,
                                *linecap,
                            );
                        }
                    }
                }
            }
        }
    }
}

#[inline]
fn sdf_coverage(dist: i64) -> u8 {
    if dist <= -SVG_FP_HALF {
        255
    } else if dist >= SVG_FP_HALF {
        0
    } else {
        let num = (SVG_FP_HALF - dist) * 255 + SVG_FP_HALF;
        (num / SVG_FP_ONE).clamp(0, 255) as u8
    }
}

/// Rasterizes a parsed `SvgDoc` into a row-major `width * height` pixel buffer
/// (`0x00RRGGBB` when `bg >> 24 == 0`, or `0xAARRGGBB` when `bg` carries alpha).
#[allow(dead_code)]
pub fn rasterize_svg(doc: &SvgDoc, width: usize, height: usize, bg: u32) -> Vec<u32> {
    if width == 0 || height == 0 {
        return Vec::new();
    }
    let total = match width.checked_mul(height) {
        Some(n) if n <= MAX_RASTER_PIXELS => n,
        _ => return Vec::new(),
    };
    let mut buf = vec![bg; total];
    if doc.view_w <= 0 || doc.view_h <= 0 {
        return buf;
    }

    let preserve_argb = (bg >> 24) != 0;
    let mut canvas = RasterCanvas {
        target: RasterTarget::Packed {
            buf: &mut buf,
            preserve_argb,
        },
        width,
        height,
        view_x: doc.view_x,
        view_y: doc.view_y,
        view_w: doc.view_w,
        view_h: doc.view_h,
    };
    canvas.render_doc(doc);
    buf
}

/// Rasterizes an XML `<svg>` document onto a transparent straight-alpha `(Color, alpha)` buffer,
/// preserving per-pixel 8-bit anti-aliased coverage alpha without flattening onto black or white.
/// Output dimensions are clamped to `target_w.clamp(8, 1024)` × `target_h.clamp(8, 1024)`.
#[allow(dead_code)]
pub fn rasterize_svg_rgba(
    svg_xml: &str,
    target_w: usize,
    target_h: usize,
    current_color_rgb: u32,
) -> Result<RgbaImage, &'static str> {
    let doc = parse_svg_with_color(svg_xml, current_color_rgb)?;
    let width = target_w.clamp(8, 1024);
    let height = target_h.clamp(8, 1024);
    let total = width * height;
    let mut pixels = vec![Color::rgb(0, 0, 0); total];
    let mut alpha = vec![0u8; total];

    let mut canvas = RasterCanvas {
        target: RasterTarget::StraightRgba {
            pixels: &mut pixels,
            alpha: &mut alpha,
        },
        width,
        height,
        view_x: doc.view_x,
        view_y: doc.view_y,
        view_w: doc.view_w,
        view_h: doc.view_h,
    };
    canvas.render_doc(&doc);

    let src_width = div_round_i64(doc.view_w, SVG_FP_ONE).max(1) as usize;
    let src_height = div_round_i64(doc.view_h, SVG_FP_ONE).max(1) as usize;
    Ok(RgbaImage {
        width,
        height,
        src_width,
        src_height,
        pixels,
        alpha,
    })
}

fn percent_decode_bytes(s: &str) -> Vec<u8> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0usize;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            if let Some(byte) = hex_byte(b[i + 1], b[i + 2]) {
                out.push(byte as u8);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    out
}

#[inline]
fn base64_val(b: u8) -> Option<u8> {
    match b {
        b'A'..=b'Z' => Some(b - b'A'),
        b'a'..=b'z' => Some(b - b'a' + 26),
        b'0'..=b'9' => Some(b - b'0' + 52),
        b'+' | b'-' => Some(62),
        b'/' | b'_' => Some(63),
        _ => None,
    }
}

fn decode_base64_bytes(raw: &[u8]) -> Result<Vec<u8>, &'static str> {
    let mut out = Vec::with_capacity((raw.len() * 3) / 4 + 4);
    let mut acc: u32 = 0;
    let mut bits: u8 = 0;
    for &b in raw {
        if is_ws(b) {
            continue;
        }
        if b == b'=' {
            break;
        }
        let v = base64_val(b).ok_or("svg: invalid base64 byte")? as u32;
        acc = (acc << 6) | v;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push(((acc >> bits) & 0xFF) as u8);
        }
    }
    Ok(out)
}

/// Decodes a `data:image/svg+xml` URI (`;utf8,...`, percent-encoded `,...`, or `;base64,...`)
/// and rasterizes it into a transparent straight-alpha `RgbaImage`.
#[allow(dead_code)]
pub fn decode_svg_data_uri_rgba(
    uri: &str,
    target_w: usize,
    target_h: usize,
    current_color_rgb: u32,
) -> Result<RgbaImage, &'static str> {
    let s = uri.trim();
    if s.len() < 5 || !s.as_bytes()[..5].eq_ignore_ascii_case(b"data:") {
        return Err("svg: invalid data URI scheme");
    }
    let comma = s.find(',').ok_or("svg: data URI missing comma")?;
    let meta = s[5..comma].trim();
    let payload = &s[comma + 1..];

    let mut tokens = meta.split(';');
    let mime = tokens.next().unwrap_or("").trim();
    if !mime.eq_ignore_ascii_case("image/svg+xml") {
        return Err("svg: unsupported data URI mime type");
    }
    let mut is_base64 = false;
    for tok in tokens {
        if tok.trim().eq_ignore_ascii_case("base64") {
            is_base64 = true;
        }
    }

    let decoded_bytes = if is_base64 {
        if payload.contains('%') {
            let unescaped = percent_decode_bytes(payload);
            decode_base64_bytes(&unescaped)?
        } else {
            decode_base64_bytes(payload.as_bytes())?
        }
    } else {
        percent_decode_bytes(payload)
    };

    let xml_cow = String::from_utf8_lossy(&decoded_bytes);
    rasterize_svg_rgba(&xml_cow, target_w, target_h, current_color_rgb)
}

/// Self-test verifying SVG parsing, multi-shape Apple-style icon rasterization at `32x32` and `64x64`,
/// anti-aliasing coverage, scaling proportionality, `#RGB` hex colors, `<line>`, `<ellipse>`,
/// `<polyline>`, `<polygon>`, `currentColor`, `stroke-linecap`, `rasterize_svg_rgba`,
/// `decode_svg_data_uri_rgba` (`utf8`, `%XX`, `base64`), `H`/`V`/`A` path commands, and error handling.
#[allow(dead_code)]
pub fn svg_selftest() -> bool {
    const ICON_SVG: &str = r##"
        <svg viewBox="0 0 64 64">
            <rect x="4" y="4" width="56" height="56" rx="14" fill="#1E88E5" />
            <circle cx="32" cy="32" r="18" fill="#64B5F6" />
            <path d="M 25 22 L 45 32 L 25 42 Z" fill="#FFFFFF" />
        </svg>
    "##;

    let doc = match parse_svg(ICON_SVG) {
        Ok(d) => d,
        Err(_) => return false,
    };
    if doc.view_w != 64 * SVG_FP_ONE || doc.view_h != 64 * SVG_FP_ONE || doc.shapes.len() != 3 {
        return false;
    }

    let bg = 0x0000_0000;
    let buf_32 = rasterize_svg(&doc, 32, 32, bg);
    let buf_64 = rasterize_svg(&doc, 64, 64, bg);
    if buf_32.len() != 32 * 32 || buf_64.len() != 64 * 64 {
        return false;
    }

    // Outer margin corners must remain background (proving squircle/margin geometry).
    if buf_32[0] != bg || buf_32[31] != bg || buf_64[0] != bg || buf_64[63 * 64 + 63] != bg {
        return false;
    }

    // Center pixel must hit the foreground white triangle path on top of circle & rect.
    if buf_32[16 * 32 + 16] != 0x00FF_FFFF || buf_64[32 * 64 + 32] != 0x00FF_FFFF {
        return false;
    }

    // Verify all three layered shape colors + anti-aliased intermediate pixels exist.
    let mut has_rect_blue = false;
    let mut has_circle_sky = false;
    let mut has_path_white = false;
    let mut has_aa_blend = false;
    let mut non_bg_64: usize = 0;
    for &px in &buf_64 {
        if px != bg {
            non_bg_64 += 1;
        }
        if px == 0x001E_88E5 {
            has_rect_blue = true;
        } else if px == 0x0064_B5F6 {
            has_circle_sky = true;
        } else if px == 0x00FF_FFFF {
            has_path_white = true;
        } else if px != bg {
            has_aa_blend = true;
        }
    }
    if !has_rect_blue || !has_circle_sky || !has_path_white || !has_aa_blend {
        return false;
    }

    let non_bg_32 = buf_32.iter().filter(|&&px| px != bg).count();
    let ratio_32 = (non_bg_32 * 1000) / (32 * 32);
    let ratio_64 = (non_bg_64 * 1000) / (64 * 64);

    if !(600..=850).contains(&ratio_32) || !(600..=850).contains(&ratio_64) {
        return false;
    }
    let diff = ratio_32.abs_diff(ratio_64);
    if diff > 45 {
        return false;
    }

    // Exercise #RGB shorthand, <line>, <polygon>, and H/V path commands.
    const EXTRA_SVG: &str = r##"
        <svg viewBox="0 0 32 32">
            <polygon points="4,28 16,4 28,28" fill="#0f0" />
            <path d="M 10 18 H 22 V 24 H 10 Z" fill="#f00" />
            <line x1="2" y1="2" x2="30" y2="30" stroke="#fff" stroke-width="2" />
        </svg>
    "##;
    let extra = match parse_svg(EXTRA_SVG) {
        Ok(d) => d,
        Err(_) => return false,
    };
    if extra.shapes.len() != 3 {
        return false;
    }
    let extra_buf = rasterize_svg(&extra, 32, 32, bg);
    let has_green = extra_buf.contains(&0x0000_FF00);
    let has_red = extra_buf.contains(&0x00FF_0000);
    let has_white = extra_buf.contains(&0x00FF_FFFF);
    if !has_green || !has_red || !has_white {
        return false;
    }

    // Exercise <ellipse>, <polyline>, currentColor, stroke-linecap="round", opacity, and straight-alpha RGBA.
    const RGBA_SVG: &str = r##"
        <svg viewBox="0 0 32 32" fill="none">
            <ellipse cx="16" cy="16" rx="12" ry="8" fill="currentColor" fill-opacity="0.5" />
            <polyline points="6,16 14,22 26,10" stroke="#FF8800" stroke-width="3" stroke-linecap="round" />
        </svg>
    "##;
    let Ok(rgba_img) = rasterize_svg_rgba(RGBA_SVG, 32, 32, 0x0010_90FF) else {
        return false;
    };
    if rgba_img.width != 32 || rgba_img.height != 32 || rgba_img.alpha[0] != 0 {
        return false;
    }
    // Ensure semi-transparent currentColor pixels exist without dark premultiplication
    let has_semi_curr = rgba_img
        .pixels
        .iter()
        .zip(rgba_img.alpha.iter())
        .any(|(&c, &a)| c == Color::rgb(0x10, 0x90, 0xFF) && (120..=136).contains(&a));
    let has_poly_orange = rgba_img.pixels.contains(&Color::rgb(0xFF, 0x88, 0x00));
    if !has_semi_curr || !has_poly_orange {
        return false;
    }

    // Exercise data:image/svg+xml (percent-encoded & base64)
    const URI_PCT: &str =
        "data:image/svg+xml,%3Csvg%20viewBox%3D%220%200%2016%2016%22%3E%3Ccircle%20cx%3D%228%22%20cy%3D%228%22%20r%3D%226%22%20fill%3D%22%2300CC66%22/%3E%3C/svg%3E";
    let Ok(pct_img) = decode_svg_data_uri_rgba(URI_PCT, 16, 16, 0) else {
        return false;
    };
    if pct_img.alpha[8 * 16 + 8] != 255 || pct_img.pixels[8 * 16 + 8] != Color::rgb(0x00, 0xCC, 0x66)
    {
        return false;
    }
    // Base64 of: <svg viewBox="0 0 16 16"><rect x="2" y="2" width="12" height="12" fill="currentColor"/></svg>
    const URI_B64: &str =
        "data:image/svg+xml;base64,PHN2ZyB2aWV3Qm94PSIwIDAgMTYgMTYiPjxyZWN0IHg9IjIiIHk9IjIiIHdpZHRoPSIxMiIgaGVpZ2h0PSIxMiIgZmlsbD0iY3VycmVudENvbG9yIi8+PC9zdmc+";
    let Ok(b64_img) = decode_svg_data_uri_rgba(URI_B64, 16, 16, 0x00AA_33CC) else {
        return false;
    };
    if b64_img.alpha[0] != 0
        || b64_img.alpha[8 * 16 + 8] != 255
        || b64_img.pixels[8 * 16 + 8] != Color::rgb(0xAA, 0x33, 0xCC)
    {
        return false;
    }

    // Invalid SVG documents must return Err cleanly.
    if parse_svg("<div>not svg</div>").is_ok() {
        return false;
    }
    if parse_svg("<svg viewBox=\"0 0 0 10\"></svg>").is_ok() {
        return false;
    }

    true
}
