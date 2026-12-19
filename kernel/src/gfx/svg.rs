//! Pure-integer `#![no_std]` SVG vector icon & scene rasterizer (`gfx/svg.rs`).
//!
//! Parses lightweight XML/SVG documents (`<svg viewBox>`, `<g>`, `<rect>`, `<circle>`,
//! `<line>`, `<polygon>`, `<path>` with `M/m/L/l/H/h/V/v/Q/q/C/c/Z/z`, plus `#RRGGBB`,
//! `#RGB`, `#RRGGBBAA`, `#RGBA`, `rgb(...)`, and named colors), scales coordinates cleanly
//! from `viewBox` to any target `(width, height)` buffer in 64-bit Q53.10 fixed-point
//! integer math (zero floating-point instructions), and rasterizes anti-aliased shapes
//! into `Vec<u32>` (`0x00RRGGBB` / `ARGB`).

use alloc::vec;
use alloc::vec::Vec;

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
    Line {
        x1: i64,
        y1: i64,
        x2: i64,
        y2: i64,
        stroke: Option<SvgPaint>,
        stroke_width: i64,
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
}

impl GroupStyle {
    const fn root() -> Self {
        Self {
            fill: Some(SvgPaint::new(0x0000_0000, 255)),
            stroke: None,
            stroke_width: SVG_FP_ONE,
            opacity: 255,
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
    let mut aa = a;
    let mut dd = den;
    while aa.checked_mul(b).is_none() && dd.abs() > 1 {
        aa >>= 1;
        dd >>= 1;
    }
    if dd == 0 {
        return 0;
    }
    div_round_i64(aa.saturating_mul(b), dd)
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

/// Parses a decimal number string (optional sign, optional decimal point, optional `px`)
/// into Q53.10 fixed-point integer math without floating-point operations.
fn parse_fp(raw: &str) -> Option<i64> {
    let mut s = raw.trim();
    if let Some(stripped) = s.strip_suffix("px") {
        s = stripped.trim();
    } else if let Some(stripped) = s.strip_suffix("PX") {
        s = stripped.trim();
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
    Some(if neg { -combined } else { combined })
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
    let fp = parse_fp(raw)?;
    Some(div_round_i64(fp, SVG_FP_ONE).clamp(0, 255) as u8)
}

/// Parses an SVG color attribute (`#RRGGBB`, `#RGB`, `#RRGGBBAA`, `#RGBA`, `rgb(...)`,
/// `none`, `transparent`, or standard CSS named colors).
/// Returns `Some(None)` for `"none"`/`"transparent"`, `Some(Some(paint))` for valid colors,
/// or `None` if unparseable.
fn parse_color(raw: &str) -> Option<Option<SvgPaint>> {
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }
    if s.eq_ignore_ascii_case("none") || s.eq_ignore_ascii_case("transparent") {
        return Some(None);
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
        if parts.next().is_some() {
            return None;
        }
        return Some(Some(SvgPaint::new((r << 16) | (g << 8) | b, 255)));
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
        while self.pos < self.bytes.len() && (is_ws(self.bytes[self.pos]) || self.bytes[self.pos] == b',')
        {
            self.pos += 1;
        }
    }

    fn peek_byte(&mut self) -> Option<u8> {
        self.skip_sep();
        self.bytes.get(self.pos).copied()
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
        let combined = int_part.saturating_mul(SVG_FP_ONE).saturating_add(frac_fp);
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

    let flush_subpath = |subpaths: &mut Vec<SvgSubpath>, pts: &mut Vec<SvgPoint>, closed: &mut bool| {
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
                cmd = 0;
                continue;
            }
        } else if cmd == 0 {
            return Err("svg: path missing command");
        }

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
                // Per SVG spec, subsequent coordinate pairs after M/m are implicit L/l.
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
                    active_pts.push(p0);
                }
                subdivide_quad(&mut active_pts, p0, p1, p2);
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
                    active_pts.push(p0);
                }
                subdivide_cubic(&mut active_pts, p0, p1, p2, p3);
                cur_x = p3.x;
                cur_y = p3.y;
            }
            _ => return Err("svg: unsupported path command"),
        }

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

fn resolve_style(attrs: &[(&str, &str)], parent: GroupStyle) -> (Option<SvgPaint>, Option<SvgPaint>, i64, u8) {
    let elem_opacity = find_attr(attrs, "opacity")
        .and_then(parse_opacity)
        .unwrap_or(255);
    let combined_opacity = ((parent.opacity as u16 * elem_opacity as u16 + 127) / 255) as u8;
    let fill_opacity = find_attr(attrs, "fill-opacity")
        .and_then(parse_opacity)
        .unwrap_or(255);
    let stroke_opacity = find_attr(attrs, "stroke-opacity")
        .and_then(parse_opacity)
        .unwrap_or(255);

    let fill_base = match find_attr(attrs, "fill").and_then(parse_color) {
        Some(explicit) => explicit,
        None => parent.fill,
    };
    let fill = fill_base.map(|p| {
        let op = ((combined_opacity as u16 * fill_opacity as u16 + 127) / 255) as u8;
        p.with_opacity(op)
    });

    let stroke_base = match find_attr(attrs, "stroke").and_then(parse_color) {
        Some(explicit) => explicit,
        None => parent.stroke,
    };
    let stroke = stroke_base.map(|p| {
        let op = ((combined_opacity as u16 * stroke_opacity as u16 + 127) / 255) as u8;
        p.with_opacity(op)
    });

    let stroke_width = find_attr(attrs, "stroke-width")
        .and_then(parse_fp)
        .filter(|&v| v > 0)
        .unwrap_or(parent.stroke_width);

    (fill, stroke, stroke_width, combined_opacity)
}

/// Parses a lightweight XML/SVG document into an `SvgDoc`.
#[allow(dead_code)]
pub fn parse_svg(xml: &str) -> Result<SvgDoc, &'static str> {
    let bytes = xml.as_bytes();
    let mut pos = 0usize;
    let mut saw_svg = false;
    let mut view_x: i64 = 0;
    let mut view_y: i64 = 0;
    let mut view_w: i64 = 0;
    let mut view_h: i64 = 0;
    let mut shapes: Vec<SvgShape> = Vec::new();
    let mut style_stack: Vec<GroupStyle> = vec![GroupStyle::root()];
    let mut defs_depth: usize = 0;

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
            if name == "defs" && defs_depth > 0 {
                defs_depth -= 1;
            } else if name == "g" && defs_depth == 0 && style_stack.len() > 1 {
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
        let tag_name = &inner[..name_end];
        let attr_str = inner[name_end..].trim();

        if tag_name == "defs" {
            if !self_closing {
                defs_depth += 1;
            }
            continue;
        }
        if defs_depth > 0 {
            continue;
        }

        let attrs = parse_attrs(attr_str);

        if tag_name == "svg" {
            saw_svg = true;
            if let Some(vb) = find_attr_ci(&attrs, "viewBox") {
                let (vx, vy, vw, vh) = parse_viewbox(vb).ok_or("svg: invalid viewBox")?;
                view_x = vx;
                view_y = vy;
                view_w = vw;
                view_h = vh;
            } else {
                let w = find_attr(&attrs, "width").and_then(parse_fp).unwrap_or(0);
                let h = find_attr(&attrs, "height").and_then(parse_fp).unwrap_or(0);
                if w <= 0 || h <= 0 {
                    return Err("svg: missing viewBox or positive width/height");
                }
                view_x = 0;
                view_y = 0;
                view_w = w;
                view_h = h;
            }
            let cur_style = style_stack[0];
            let (fill, stroke, sw, opacity) = resolve_style(&attrs, cur_style);
            style_stack[0] = GroupStyle {
                fill,
                stroke,
                stroke_width: sw,
                opacity,
            };
            continue;
        }

        if !saw_svg {
            continue;
        }

        let parent = *style_stack.last().unwrap_or(&GroupStyle::root());

        if tag_name == "g" {
            if !self_closing && style_stack.len() < MAX_GROUP_DEPTH {
                let (fill, stroke, sw, opacity) = resolve_style(&attrs, parent);
                style_stack.push(GroupStyle {
                    fill,
                    stroke,
                    stroke_width: sw,
                    opacity,
                });
            }
            continue;
        }

        if shapes.len() >= MAX_SHAPES {
            continue;
        }

        let (fill, stroke, stroke_width, _) = resolve_style(&attrs, parent);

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
                        fill,
                        stroke,
                        stroke_width,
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
                        fill,
                        stroke,
                        stroke_width,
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
                    stroke,
                    stroke_width,
                });
            }
            "polygon" => {
                if let Some(pts_str) = find_attr(&attrs, "points") {
                    let points = parse_points(pts_str);
                    if points.len() >= 3 {
                        shapes.push(SvgShape::Polygon {
                            points,
                            fill,
                            stroke,
                            stroke_width,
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
                            fill,
                            stroke,
                            stroke_width,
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

struct RasterCanvas<'a> {
    buf: &'a mut [u32],
    width: usize,
    height: usize,
    preserve_argb: bool,
    view_x: i64,
    view_y: i64,
    view_w: i64,
    view_h: i64,
}

impl<'a> RasterCanvas<'a> {
    #[inline]
    fn map_x(&self, svg_x: i64) -> i64 {
        mul_div_round(svg_x - self.view_x, (self.width as i64) * SVG_FP_ONE, self.view_w)
    }

    #[inline]
    fn map_y(&self, svg_y: i64) -> i64 {
        mul_div_round(svg_y - self.view_y, (self.height as i64) * SVG_FP_ONE, self.view_h)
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
        let alpha = if paint.alpha == 255 {
            cov
        } else if cov == 255 {
            paint.alpha
        } else {
            ((paint.alpha as u16 * cov as u16 + 127) / 255) as u8
        };
        if alpha == 0 {
            return;
        }
        let idx = py * self.width + px;
        let dst = self.buf[idx];
        let sr = (paint.rgb >> 16) & 0xFF;
        let sg = (paint.rgb >> 8) & 0xFF;
        let sb = paint.rgb & 0xFF;

        let (out_r, out_g, out_b) = if alpha == 255 {
            (sr, sg, sb)
        } else {
            let a = alpha as u32;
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

        let out_a = if self.preserve_argb {
            let dst_a = (dst >> 24) & 0xFF;
            let a = alpha as u32;
            let comp_a = a + (dst_a * (255 - a) + 127) / 255;
            comp_a.min(255) << 24
        } else {
            0
        };
        self.buf[idx] = out_a | (out_r << 16) | (out_g << 8) | out_b;
    }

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

    fn stroke_segments(&mut self, segments: &[(SvgPoint, SvgPoint)], paint: SvgPaint, stroke_width: i64) {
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
        let pad = half_w + SVG_FP_ONE;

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

        let mut row_cov = vec![0u8; max_px - min_px];
        for py in min_py..max_py {
            row_cov.fill(0);
            let cy = (py as i64) * SVG_FP_ONE + SVG_FP_HALF;
            for &(a, b) in segments {
                let seg_min_y = a.y.min(b.y) - pad;
                let seg_max_y = a.y.max(b.y) + pad;
                if cy < seg_min_y || cy > seg_max_y {
                    continue;
                }
                let seg_min_px = (((a.x.min(b.x) - pad) >> SVG_FP_SHIFT).max(min_px as i64)) as usize;
                let seg_max_px =
                    ((((a.x.max(b.x) + pad) >> SVG_FP_SHIFT) + 1).min(max_px as i64)) as usize;
                if seg_min_px >= seg_max_px {
                    continue;
                }
                let vx = b.x - a.x;
                let vy = b.y - a.y;
                let len_sq = vx.saturating_mul(vx).saturating_add(vy.saturating_mul(vy));
                for px in seg_min_px..seg_max_px {
                    let cx = (px as i64) * SVG_FP_ONE + SVG_FP_HALF;
                    let wx = cx - a.x;
                    let wy = cy - a.y;
                    let (dx, dy) = if len_sq == 0 {
                        (wx, wy)
                    } else {
                        let dot = wx.saturating_mul(vx).saturating_add(wy.saturating_mul(vy));
                        if dot <= 0 {
                            (wx, wy)
                        } else if dot >= len_sq {
                            (cx - b.x, cy - b.y)
                        } else {
                            let t = mul_div_round(dot, SVG_FP_ONE, len_sq);
                            let proj_x = a.x + div_round_i64(vx.saturating_mul(t), SVG_FP_ONE);
                            let proj_y = a.y + div_round_i64(vy.saturating_mul(t), SVG_FP_ONE);
                            (cx - proj_x, cy - proj_y)
                        }
                    };
                    let d2 = (dx.unsigned_abs())
                        .saturating_mul(dx.unsigned_abs())
                        .saturating_add((dy.unsigned_abs()).saturating_mul(dy.unsigned_abs()));
                    let dist = isqrt_u64(d2) as i64 - half_w;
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
                            let px_end = (((x_hi - 1) >> SVG_FP_SHIFT) as usize).min(self.width - 1);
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

    let mut canvas = RasterCanvas {
        buf: &mut buf,
        width,
        height,
        preserve_argb: (bg >> 24) != 0,
        view_x: doc.view_x,
        view_y: doc.view_y,
        view_w: doc.view_w,
        view_h: doc.view_h,
    };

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
                canvas.draw_rect(*x, *y, *rw, *rh, *rx, *ry, *fill, *stroke, *stroke_width);
            }
            SvgShape::Circle {
                cx,
                cy,
                r,
                fill,
                stroke,
                stroke_width,
            } => {
                canvas.draw_circle(*cx, *cy, *r, *fill, *stroke, *stroke_width);
            }
            SvgShape::Line {
                x1,
                y1,
                x2,
                y2,
                stroke,
                stroke_width,
            } => {
                if let Some(spaint) = *stroke {
                    let a = SvgPoint {
                        x: canvas.map_x(*x1),
                        y: canvas.map_y(*y1),
                    };
                    let b = SvgPoint {
                        x: canvas.map_x(*x2),
                        y: canvas.map_y(*y2),
                    };
                    canvas.stroke_segments(&[(a, b)], spaint, *stroke_width);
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
                            x: canvas.map_x(p0.x),
                            y: canvas.map_y(p0.y),
                        },
                        SvgPoint {
                            x: canvas.map_x(p1.x),
                            y: canvas.map_y(p1.y),
                        },
                    ));
                }
                if let Some(fpaint) = *fill {
                    canvas.fill_edges(&edges, fpaint);
                }
                if let Some(spaint) = *stroke {
                    canvas.stroke_segments(&edges, spaint, *stroke_width);
                }
            }
            SvgShape::Path {
                subpaths,
                fill,
                stroke,
                stroke_width,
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
                                    x: canvas.map_x(sp.points[i].x),
                                    y: canvas.map_y(sp.points[i].y),
                                },
                                SvgPoint {
                                    x: canvas.map_x(sp.points[i + 1].x),
                                    y: canvas.map_y(sp.points[i + 1].y),
                                },
                            ));
                        }
                        // Implicit close for filled subpaths per SVG spec.
                        let first = sp.points[0];
                        let last = sp.points[sp.points.len() - 1];
                        if first != last {
                            fill_segs.push((
                                SvgPoint {
                                    x: canvas.map_x(last.x),
                                    y: canvas.map_y(last.y),
                                },
                                SvgPoint {
                                    x: canvas.map_x(first.x),
                                    y: canvas.map_y(first.y),
                                },
                            ));
                        }
                    }
                    canvas.fill_edges(&fill_segs, fpaint);
                }
                if let Some(spaint) = *stroke {
                    let mut stroke_segs = Vec::new();
                    for sp in subpaths {
                        if sp.points.len() < 2 {
                            continue;
                        }
                        for i in 0..sp.points.len() - 1 {
                            stroke_segs.push((
                                SvgPoint {
                                    x: canvas.map_x(sp.points[i].x),
                                    y: canvas.map_y(sp.points[i].y),
                                },
                                SvgPoint {
                                    x: canvas.map_x(sp.points[i + 1].x),
                                    y: canvas.map_y(sp.points[i + 1].y),
                                },
                            ));
                        }
                        if sp.closed {
                            let first = sp.points[0];
                            let last = sp.points[sp.points.len() - 1];
                            if first != last {
                                stroke_segs.push((
                                    SvgPoint {
                                        x: canvas.map_x(last.x),
                                        y: canvas.map_y(last.y),
                                    },
                                    SvgPoint {
                                        x: canvas.map_x(first.x),
                                        y: canvas.map_y(first.y),
                                    },
                                ));
                            }
                        }
                    }
                    canvas.stroke_segments(&stroke_segs, spaint, *stroke_width);
                }
            }
        }
    }

    buf
}

/// Self-test verifying SVG parsing, multi-shape Apple-style icon rasterization at `32x32` and `64x64`,
/// anti-aliasing coverage, scaling proportionality, `#RGB` hex colors, `<line>`, `<polygon>`,
/// `H`/`V` path commands, and error handling.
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
    let buf32 = rasterize_svg(&doc, 32, 32, bg);
    let buf64 = rasterize_svg(&doc, 64, 64, bg);
    if buf32.len() != 32 * 32 || buf64.len() != 64 * 64 {
        return false;
    }

    // Outer margin corners must remain background (proving squircle/margin geometry).
    if buf32[0] != bg || buf32[31] != bg || buf64[0] != bg || buf64[63 * 64 + 63] != bg {
        return false;
    }

    // Center pixel must hit the foreground white triangle path on top of circle & rect.
    if buf32[16 * 32 + 16] != 0x00FF_FFFF || buf64[32 * 64 + 32] != 0x00FF_FFFF {
        return false;
    }

    // Verify all three layered shape colors + anti-aliased intermediate pixels exist.
    let mut has_rect_blue = false;
    let mut has_circle_sky = false;
    let mut has_path_white = false;
    let mut has_aa_blend = false;
    let mut non_bg_64: usize = 0;
    for &px in &buf64 {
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

    let non_bg_32 = buf32.iter().filter(|&&px| px != bg).count();
    let ratio_32 = (non_bg_32 * 1000) / (32 * 32);
    let ratio_64 = (non_bg_64 * 1000) / (64 * 64);

    // Icon area is ~56x56 minus rounded corners (~2960/4096 ≈ 72.3% coverage).
    if !(600..=850).contains(&ratio_32) || !(600..=850).contains(&ratio_64) {
        return false;
    }
    // Scaling proportionality: normalized area coverage across 32x32 and 64x64 agrees within 4.5%.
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

    // Invalid SVG documents must return Err cleanly.
    if parse_svg("<div>not svg</div>").is_ok() {
        return false;
    }
    if parse_svg("<svg viewBox=\"0 0 0 10\"></svg>").is_ok() {
        return false;
    }

    true
}
