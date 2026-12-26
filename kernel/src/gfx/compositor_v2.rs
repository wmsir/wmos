//! Compositor v2: Pure-integer `#![no_std]` Display-P3/sRGB Color Management,
//! LCD RGB Subpixel Anti-Aliased Font Rasterizer, Cubic Bézier 2D Path Engine,
//! and BSP Tiling Window Manager with multi-monitor DPI migration.
//!
//! Strictly integer arithmetic throughout (zero floating-point instructions, zero `unsafe`).

use alloc::vec;
use alloc::vec::Vec;
use crate::drivers::edid::DisplayOutput;

/// Q14 fixed-point unit (`16384` = `1.0`).
#[allow(dead_code)]
pub const COLOR_Q14_ONE: i64 = 1 << 14;

/// Linear Display-P3 -> Linear sRGB 3x3 matrix (D65) in Q14 fixed-point.
/// Every row sums strictly to `16384` so black, neutral gray, and white are preserved.
#[allow(dead_code)]
pub const P3_TO_SRGB_Q14: [[i32; 3]; 3] = [
    [20069, -3685, 0],
    [-689, 17073, 0],
    [-322, -1288, 17994],
];

/// Linear sRGB -> Linear Display-P3 3x3 matrix (D65) in Q14 fixed-point.
/// Every row sums strictly to `16384` so black, neutral gray, and white are preserved.
#[allow(dead_code)]
pub const SRGB_TO_P3_Q14: [[i32; 3]; 3] = [
    [13475, 2909, 0],
    [544, 15840, 0],
    [280, 1186, 14918],
];

/// 256-entry sRGB / Display-P3 EOTF (gamma decode) LUT mapping `0..=255` to linear Q14 (`0..=16384`).
#[allow(dead_code)]
pub const SRGB_TO_LINEAR_Q14: [u16; 256] = [
    0, 5, 10, 15, 20, 25, 30, 35, 40, 45, 50, 55, 60, 66, 72, 78,
    85, 92, 99, 107, 115, 123, 131, 140, 150, 159, 169, 180, 190, 201, 213, 224,
    237, 249, 262, 275, 289, 303, 318, 332, 348, 363, 379, 396, 413, 430, 448, 466,
    484, 503, 523, 542, 563, 583, 604, 626, 648, 670, 693, 717, 740, 765, 789, 814,
    840, 866, 893, 920, 947, 975, 1003, 1032, 1062, 1092, 1122, 1153, 1184, 1216, 1248, 1281,
    1314, 1348, 1382, 1417, 1453, 1488, 1525, 1562, 1599, 1637, 1675, 1714, 1753, 1793, 1834, 1875,
    1916, 1959, 2001, 2044, 2088, 2132, 2177, 2222, 2268, 2314, 2361, 2409, 2457, 2506, 2555, 2604,
    2655, 2706, 2757, 2809, 2861, 2915, 2968, 3022, 3077, 3133, 3189, 3245, 3302, 3360, 3418, 3477,
    3537, 3597, 3657, 3719, 3780, 3843, 3906, 3970, 4034, 4099, 4164, 4230, 4297, 4364, 4432, 4500,
    4569, 4639, 4709, 4780, 4852, 4924, 4997, 5070, 5144, 5219, 5294, 5370, 5447, 5524, 5602, 5680,
    5760, 5839, 5920, 6001, 6082, 6165, 6248, 6331, 6416, 6500, 6586, 6672, 6759, 6847, 6935, 7024,
    7113, 7203, 7294, 7386, 7478, 7571, 7664, 7758, 7853, 7949, 8045, 8142, 8239, 8338, 8436, 8536,
    8636, 8737, 8839, 8941, 9044, 9148, 9252, 9357, 9463, 9570, 9677, 9785, 9893, 10002, 10112, 10223,
    10334, 10446, 10559, 10673, 10787, 10902, 11017, 11134, 11251, 11368, 11487, 11606, 11726, 11847, 11968, 12090,
    12213, 12336, 12460, 12585, 12711, 12837, 12965, 13092, 13221, 13350, 13481, 13611, 13743, 13875, 14008, 14142,
    14276, 14412, 14548, 14684, 14822, 14960, 15099, 15239, 15379, 15521, 15663, 15805, 15949, 16093, 16238, 16384,
];

/// 256-entry linear -> sRGB / Display-P3 OETF (gamma encode) LUT over `0..=255`.
/// Interpolated linearly for Q14 inputs above the sRGB linear toe (`lin_q14 > 51`).
#[allow(dead_code)]
pub const LINEAR_TO_SRGB_U8: [u8; 256] = [
    0, 13, 22, 28, 34, 38, 42, 46, 50, 53, 56, 59, 61, 64, 66, 69,
    71, 73, 75, 77, 79, 81, 83, 85, 86, 88, 90, 92, 93, 95, 96, 98,
    99, 101, 102, 104, 105, 106, 108, 109, 110, 112, 113, 114, 115, 117, 118, 119,
    120, 121, 122, 124, 125, 126, 127, 128, 129, 130, 131, 132, 133, 134, 135, 136,
    137, 138, 139, 140, 141, 142, 143, 144, 145, 146, 147, 148, 148, 149, 150, 151,
    152, 153, 154, 155, 155, 156, 157, 158, 159, 159, 160, 161, 162, 163, 163, 164,
    165, 166, 167, 167, 168, 169, 170, 170, 171, 172, 173, 173, 174, 175, 175, 176,
    177, 178, 178, 179, 180, 180, 181, 182, 182, 183, 184, 185, 185, 186, 187, 187,
    188, 189, 189, 190, 190, 191, 192, 192, 193, 194, 194, 195, 196, 196, 197, 197,
    198, 199, 199, 200, 200, 201, 202, 202, 203, 203, 204, 205, 205, 206, 206, 207,
    208, 208, 209, 209, 210, 210, 211, 212, 212, 213, 213, 214, 214, 215, 215, 216,
    216, 217, 218, 218, 219, 219, 220, 220, 221, 221, 222, 222, 223, 223, 224, 224,
    225, 226, 226, 227, 227, 228, 228, 229, 229, 230, 230, 231, 231, 232, 232, 233,
    233, 234, 234, 235, 235, 236, 236, 237, 237, 238, 238, 238, 239, 239, 240, 240,
    241, 241, 242, 242, 243, 243, 244, 244, 245, 245, 246, 246, 246, 247, 247, 248,
    248, 249, 249, 250, 250, 251, 251, 251, 252, 252, 253, 253, 254, 254, 255, 255,
];

#[inline]
fn linear_q14_to_srgb_u8(lin_q14: i64) -> u8 {
    if lin_q14 <= 0 {
        return 0;
    }
    if lin_q14 >= COLOR_Q14_ONE {
        return 255;
    }
    // Exact sRGB linear toe below ~0.0031308 (51 / 16384): 12.92 * lin * 255.
    if lin_q14 <= 51 {
        return ((lin_q14 * 1292 * 255 + 819_200) / 1_638_400) as u8;
    }
    let pos = lin_q14 * 255;
    let idx = (pos >> 14) as usize;
    if idx >= 255 {
        return 255;
    }
    let frac = pos & (COLOR_Q14_ONE - 1);
    let a = LINEAR_TO_SRGB_U8[idx] as i64;
    let b = LINEAR_TO_SRGB_U8[idx + 1] as i64;
    let out = (a * (COLOR_Q14_ONE - frac) + b * frac + (COLOR_Q14_ONE >> 1)) >> 14;
    out.clamp(0, 255) as u8
}

#[inline]
fn apply_color_matrix_q14(r: u8, g: u8, b: u8, mat: &[[i32; 3]; 3]) -> (u8, u8, u8) {
    let lr = SRGB_TO_LINEAR_Q14[r as usize] as i64;
    let lg = SRGB_TO_LINEAR_Q14[g as usize] as i64;
    let lb = SRGB_TO_LINEAR_Q14[b as usize] as i64;
    let half = COLOR_Q14_ONE >> 1;

    let out_r = (mat[0][0] as i64 * lr + mat[0][1] as i64 * lg + mat[0][2] as i64 * lb + half) >> 14;
    let out_g = (mat[1][0] as i64 * lr + mat[1][1] as i64 * lg + mat[1][2] as i64 * lb + half) >> 14;
    let out_b = (mat[2][0] as i64 * lr + mat[2][1] as i64 * lg + mat[2][2] as i64 * lb + half) >> 14;

    (
        linear_q14_to_srgb_u8(out_r),
        linear_q14_to_srgb_u8(out_g),
        linear_q14_to_srgb_u8(out_b),
    )
}

/// Converts a Display-P3 RGB8 triplet into gamut-clamped sRGB RGB8 via Q14 fixed-point math.
#[allow(dead_code)]
#[inline]
pub fn convert_p3_to_srgb_rgb8(r: u8, g: u8, b: u8) -> (u8, u8, u8) {
    apply_color_matrix_q14(r, g, b, &P3_TO_SRGB_Q14)
}

/// Converts an sRGB RGB8 triplet into Display-P3 RGB8 via Q14 fixed-point math.
#[allow(dead_code)]
#[inline]
pub fn convert_srgb_to_p3_rgb8(r: u8, g: u8, b: u8) -> (u8, u8, u8) {
    apply_color_matrix_q14(r, g, b, &SRGB_TO_P3_Q14)
}

/// Converts a packed `0xAARRGGBB` pixel (BGRA byte order on little-endian x86_64) from
/// Display-P3 to sRGB, preserving the upper alpha/X byte.
#[allow(dead_code)]
#[inline]
pub fn convert_p3_to_srgb_u32(pixel: u32) -> u32 {
    let top = pixel & 0xFF00_0000;
    let (r, g, b) = convert_p3_to_srgb_rgb8(
        ((pixel >> 16) & 0xFF) as u8,
        ((pixel >> 8) & 0xFF) as u8,
        (pixel & 0xFF) as u8,
    );
    top | ((r as u32) << 16) | ((g as u32) << 8) | (b as u32)
}

/// Converts a packed `0xAARRGGBB` pixel from sRGB to Display-P3, preserving the upper byte.
#[allow(dead_code)]
#[inline]
pub fn convert_srgb_to_p3_u32(pixel: u32) -> u32 {
    let top = pixel & 0xFF00_0000;
    let (r, g, b) = convert_srgb_to_p3_rgb8(
        ((pixel >> 16) & 0xFF) as u8,
        ((pixel >> 8) & 0xFF) as u8,
        (pixel & 0xFF) as u8,
    );
    top | ((r as u32) << 16) | ((g as u32) << 8) | (b as u32)
}

/// Applies the symmetric 3-tap LCD subpixel FIR filter `[1, 2, 1] / 4` to one horizontal
/// subpixel coverage row (`3 * glyph_w` bytes) to suppress single-subpixel color fringing.
#[allow(dead_code)]
pub fn filter_subpixel_row_fir(src: &[u8], dst: &mut [u8]) {
    let len = src.len().min(dst.len());
    for i in 0..len {
        let prev = if i > 0 { src[i - 1] as u32 } else { 0 };
        let curr = src[i] as u32;
        let next = if i + 1 < len { src[i + 1] as u32 } else { 0 };
        let filtered = (prev + (curr << 1) + next + 2) >> 2;
        dst[i] = filtered.min(255) as u8;
    }
}

#[inline]
fn blend_channel(fg: u32, dst: u32, cov: u32) -> u32 {
    if cov == 0 {
        return dst;
    }
    if cov >= 255 {
        return fg;
    }
    (fg * cov + dst * (255 - cov) + 127) / 255
}

/// Composites an LCD RGB subpixel coverage glyph onto a `u32` BGRA (`0xAARRGGBB` little-endian)
/// framebuffer using a 3-tap horizontal FIR filter `[1, 2, 1] / 4` across the `3 * glyph_w`
/// subpixel coverage stream per row.
///
/// `coverage_3x` layout: `[R0, G0, B0, R1, G1, B1, ...]` per row, length >= `glyph_w * glyph_h * 3`.
/// `fg_rgb`: foreground color `0x00RRGGBB`. Upper alpha/X byte of `fb` is preserved.
#[allow(dead_code, clippy::too_many_arguments)]
pub fn blend_subpixel_rgb(
    fb: &mut [u32],
    fb_w: usize,
    fb_h: usize,
    dst_x: usize,
    dst_y: usize,
    coverage_3x: &[u8],
    glyph_w: usize,
    glyph_h: usize,
    fg_rgb: u32,
) {
    if fb_w == 0 || fb_h == 0 || glyph_w == 0 || glyph_h == 0 {
        return;
    }
    if dst_x >= fb_w || dst_y >= fb_h {
        return;
    }
    let Some(fb_needed) = fb_w.checked_mul(fb_h) else {
        return;
    };
    let Some(row_subpixels) = glyph_w.checked_mul(3) else {
        return;
    };
    let Some(cov_needed) = row_subpixels.checked_mul(glyph_h) else {
        return;
    };
    if fb.len() < fb_needed || coverage_3x.len() < cov_needed {
        return;
    }

    let fg_r = (fg_rgb >> 16) & 0xFF;
    let fg_g = (fg_rgb >> 8) & 0xFF;
    let fg_b = fg_rgb & 0xFF;

    let max_rows = glyph_h.min(fb_h - dst_y);
    let max_cols = glyph_w.min(fb_w - dst_x);

    for gy in 0..max_rows {
        let row_start = gy * row_subpixels;
        let row = &coverage_3x[row_start..row_start + row_subpixels];
        let py = dst_y + gy;
        let fb_row = py * fb_w;

        for gx in 0..max_cols {
            let s0 = gx * 3;
            let cov_at = |s: usize| -> u32 {
                let prev = if s > 0 { row[s - 1] as u32 } else { 0 };
                let curr = row[s] as u32;
                let next = if s + 1 < row_subpixels {
                    row[s + 1] as u32
                } else {
                    0
                };
                ((prev + (curr << 1) + next + 2) >> 2).min(255)
            };
            let cr = cov_at(s0);
            let cg = cov_at(s0 + 1);
            let cb = cov_at(s0 + 2);
            if cr == 0 && cg == 0 && cb == 0 {
                continue;
            }
            let idx = fb_row + dst_x + gx;
            let dst = fb[idx];
            let top = dst & 0xFF00_0000;
            let dr = (dst >> 16) & 0xFF;
            let dg = (dst >> 8) & 0xFF;
            let db = dst & 0xFF;
            let r = blend_channel(fg_r, dr, cr);
            let g = blend_channel(fg_g, dg, cg);
            let b = blend_channel(fg_b, db, cb);
            fb[idx] = top | (r << 16) | (g << 8) | b;
        }
    }
}

/// Fixed-point fractional shift used by [`Path2D`] (`8` bits = `256` subpixels per pixel).
#[allow(dead_code)]
pub const PATH_FP_SHIFT: u32 = 8;
const PATH_FP_ONE: i64 = 1 << PATH_FP_SHIFT;
const PATH_FP_HALF: i64 = PATH_FP_ONE >> 1;
/// Two extra guard bits used during De Casteljau midpoint subdivision (Q10).
const BEZIER_GUARD_SHIFT: u32 = 2;
/// Maximum iterative De Casteljau subdivision depth.
const MAX_BEZIER_DEPTH: u8 = 10;
/// Default flattening tolerance in Q8 (`64` = `0.25` pixel).
#[allow(dead_code)]
pub const DEFAULT_FLATNESS_Q8: i64 = 64;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Pt {
    x: i64,
    y: i64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PathCmd {
    MoveTo(Pt),
    LineTo(Pt),
    CubicTo(Pt, Pt, Pt),
    Close,
}

#[derive(Clone, Copy, Debug)]
struct Edge {
    x0: i64,
    y0: i64,
    x1: i64,
    y1: i64,
    dir: i32,
}

/// 2D vector path supporting integer `move_to`, `line_to`, `cubic_to`, adaptive integer
/// De Casteljau flattening, and non-zero winding scanline rasterization onto BGRA buffers.
#[allow(dead_code)]
#[derive(Clone, Debug, Default)]
pub struct Path2D {
    commands: Vec<PathCmd>,
    flatness_q8: i64,
}

#[allow(dead_code)]
impl Path2D {
    /// Creates an empty path with the default flattening tolerance (`0.25` px in Q8).
    pub fn new() -> Self {
        Self {
            commands: Vec::new(),
            flatness_q8: DEFAULT_FLATNESS_Q8,
        }
    }

    /// Sets the adaptive flattening tolerance in Q8 subpixels (clamped to `>= 8`).
    pub fn set_flatness_q8(&mut self, tol_q8: i64) {
        self.flatness_q8 = tol_q8.max(8);
    }

    /// Clears all recorded path commands.
    pub fn clear(&mut self) {
        self.commands.clear();
    }

    /// Starts a new subpath at integer pixel coordinate `(x, y)`.
    pub fn move_to(&mut self, x: i32, y: i32) {
        self.move_to_fp((x as i64) << PATH_FP_SHIFT, (y as i64) << PATH_FP_SHIFT);
    }

    /// Starts a new subpath at Q8 fixed-point coordinate `(x_q8, y_q8)`.
    pub fn move_to_fp(&mut self, x_q8: i64, y_q8: i64) {
        self.commands.push(PathCmd::MoveTo(Pt { x: x_q8, y: y_q8 }));
    }

    /// Appends a straight line segment to integer pixel coordinate `(x, y)`.
    pub fn line_to(&mut self, x: i32, y: i32) {
        self.line_to_fp((x as i64) << PATH_FP_SHIFT, (y as i64) << PATH_FP_SHIFT);
    }

    /// Appends a straight line segment to Q8 fixed-point coordinate `(x_q8, y_q8)`.
    pub fn line_to_fp(&mut self, x_q8: i64, y_q8: i64) {
        self.commands.push(PathCmd::LineTo(Pt { x: x_q8, y: y_q8 }));
    }

    /// Appends a cubic Bézier curve with control points `(c1x, c1y)`, `(c2x, c2y)` and endpoint `(x, y)`.
    pub fn cubic_to(&mut self, c1x: i32, c1y: i32, c2x: i32, c2y: i32, x: i32, y: i32) {
        self.cubic_to_fp(
            (c1x as i64) << PATH_FP_SHIFT,
            (c1y as i64) << PATH_FP_SHIFT,
            (c2x as i64) << PATH_FP_SHIFT,
            (c2y as i64) << PATH_FP_SHIFT,
            (x as i64) << PATH_FP_SHIFT,
            (y as i64) << PATH_FP_SHIFT,
        );
    }

    /// Appends a cubic Bézier curve using Q8 fixed-point coordinates.
    pub fn cubic_to_fp(
        &mut self,
        c1x_q8: i64,
        c1y_q8: i64,
        c2x_q8: i64,
        c2y_q8: i64,
        x_q8: i64,
        y_q8: i64,
    ) {
        self.commands.push(PathCmd::CubicTo(
            Pt {
                x: c1x_q8,
                y: c1y_q8,
            },
            Pt {
                x: c2x_q8,
                y: c2y_q8,
            },
            Pt { x: x_q8, y: y_q8 },
        ));
    }

    /// Closes the current subpath back to its initial `move_to` vertex.
    pub fn close(&mut self) {
        self.commands.push(PathCmd::Close);
    }

    /// Flattens all subpaths via iterative integer De Casteljau subdivision into Q8 polylines.
    pub fn flatten_subpaths(&self) -> Vec<Vec<(i64, i64)>> {
        let mut subpaths: Vec<Vec<(i64, i64)>> = Vec::new();
        let mut current: Option<Vec<(i64, i64)>> = None;
        let mut cur_pt = Pt { x: 0, y: 0 };
        let mut start_pt = Pt { x: 0, y: 0 };
        let mut stack: Vec<(Pt, Pt, Pt, Pt, u8)> = Vec::new();
        let tol_limit = (self.flatness_q8 << BEZIER_GUARD_SHIFT).saturating_mul(4);

        for &cmd in &self.commands {
            match cmd {
                PathCmd::MoveTo(p) => {
                    if let Some(sp) = current.take() {
                        if sp.len() >= 2 {
                            subpaths.push(sp);
                        }
                    }
                    cur_pt = p;
                    start_pt = p;
                    current = Some(vec![(p.x, p.y)]);
                }
                PathCmd::LineTo(p) => {
                    let sp = current.get_or_insert_with(|| {
                        start_pt = cur_pt;
                        vec![(cur_pt.x, cur_pt.y)]
                    });
                    sp.push((p.x, p.y));
                    cur_pt = p;
                }
                PathCmd::CubicTo(p1, p2, p3) => {
                    let sp = current.get_or_insert_with(|| {
                        start_pt = cur_pt;
                        vec![(cur_pt.x, cur_pt.y)]
                    });
                    stack.clear();
                    let up = |p: Pt| Pt {
                        x: p.x << BEZIER_GUARD_SHIFT,
                        y: p.y << BEZIER_GUARD_SHIFT,
                    };
                    stack.push((up(cur_pt), up(p1), up(p2), up(p3), 0));

                    while let Some((a, b, c, d, depth)) = stack.pop() {
                        // Exact bound: |B(t) - L(t)| <= (1/4) * max(|3b - 2a - d|, |3c - 2d - a|).
                        let ux = (3 * b.x - 2 * a.x - d.x).unsigned_abs() as i128;
                        let uy = (3 * b.y - 2 * a.y - d.y).unsigned_abs() as i128;
                        let vx = (3 * c.x - 2 * d.x - a.x).unsigned_abs() as i128;
                        let vy = (3 * c.y - 2 * d.y - a.y).unsigned_abs() as i128;
                        let max_dev = ux.max(uy).max(vx).max(vy);

                        if depth >= MAX_BEZIER_DEPTH || max_dev <= tol_limit as i128 {
                            let round_dn = |v: i64| (v + (1 << (BEZIER_GUARD_SHIFT - 1))) >> BEZIER_GUARD_SHIFT;
                            sp.push((round_dn(d.x), round_dn(d.y)));
                        } else {
                            let mid = |p: Pt, q: Pt| Pt {
                                x: (p.x + q.x) >> 1,
                                y: (p.y + q.y) >> 1,
                            };
                            let ab = mid(a, b);
                            let bc = mid(b, c);
                            let cd = mid(c, d);
                            let abc = mid(ab, bc);
                            let bcd = mid(bc, cd);
                            let abcd = mid(abc, bcd);
                            // Push right half first so left half pops next (preserves curve order).
                            stack.push((abcd, bcd, cd, d, depth + 1));
                            stack.push((a, ab, abc, abcd, depth + 1));
                        }
                    }
                    cur_pt = p3;
                }
                PathCmd::Close => {
                    if let Some(mut sp) = current.take() {
                        if let Some(&last) = sp.last() {
                            if last != (start_pt.x, start_pt.y) {
                                sp.push((start_pt.x, start_pt.y));
                            }
                        }
                        if sp.len() >= 2 {
                            subpaths.push(sp);
                        }
                    }
                    cur_pt = start_pt;
                }
            }
        }

        if let Some(sp) = current.take() {
            if sp.len() >= 2 {
                subpaths.push(sp);
            }
        }
        subpaths
    }

    /// Rasterizes the path onto a `u32` BGRA framebuffer using the non-zero winding rule.
    /// `color_rgb` is `0x00RRGGBB`, `alpha` is `0..=255`.
    pub fn fill_nonzero(&self, fb: &mut [u32], fb_w: usize, fb_h: usize, color_rgb: u32, alpha: u8) {
        if fb_w == 0 || fb_h == 0 || alpha == 0 {
            return;
        }
        let Some(fb_needed) = fb_w.checked_mul(fb_h) else {
            return;
        };
        if fb.len() < fb_needed {
            return;
        }

        let subpaths = self.flatten_subpaths();
        let mut edges: Vec<Edge> = Vec::new();
        let mut min_y_fp = i64::MAX;
        let mut max_y_fp = i64::MIN;

        for sp in &subpaths {
            if sp.len() < 2 {
                continue;
            }
            let count = sp.len();
            let first = sp[0];
            let last = sp[count - 1];
            let implicit_close = last != first;
            let seg_count = if implicit_close { count } else { count - 1 };

            for i in 0..seg_count {
                let (x0, y0) = sp[i];
                let (x1, y1) = if i + 1 < count { sp[i + 1] } else { first };
                if y0 == y1 {
                    continue;
                }
                let dir = if y1 > y0 { 1 } else { -1 };
                min_y_fp = min_y_fp.min(y0.min(y1));
                max_y_fp = max_y_fp.max(y0.max(y1));
                edges.push(Edge {
                    x0,
                    y0,
                    x1,
                    y1,
                    dir,
                });
            }
        }

        if edges.is_empty() || min_y_fp >= max_y_fp {
            return;
        }

        let start_y = (min_y_fp >> PATH_FP_SHIFT).max(0);
        let end_y = ((max_y_fp + PATH_FP_ONE - 1) >> PATH_FP_SHIFT).min(fb_h as i64);
        if start_y >= end_y {
            return;
        }

        let fg_r = (color_rgb >> 16) & 0xFF;
        let fg_g = (color_rgb >> 8) & 0xFF;
        let fg_b = color_rgb & 0xFF;
        let a = alpha as u32;
        let opaque_px = 0xFF00_0000 | (color_rgb & 0x00FF_FFFF);

        let mut crossings: Vec<(i64, i32)> = Vec::new();
        for y in start_y..end_y {
            let sy = (y << PATH_FP_SHIFT) + PATH_FP_HALF;
            crossings.clear();

            for e in &edges {
                let active = (e.y0 <= sy && sy < e.y1) || (e.y1 <= sy && sy < e.y0);
                if !active {
                    continue;
                }
                let num = (sy - e.y0) as i128 * (e.x1 - e.x0) as i128;
                let den = (e.y1 - e.y0) as i128;
                let ix = e.x0 + (num / den) as i64;
                crossings.push((ix, e.dir));
            }
            if crossings.len() < 2 {
                continue;
            }
            crossings.sort_unstable_by_key(|c| c.0);

            let row_off = (y as usize) * fb_w;
            let mut winding = crossings[0].1;
            let mut span_x0 = crossings[0].0;

            for &(cx, dir) in &crossings[1..] {
                if winding != 0 && cx > span_x0 {
                    let sx = (span_x0 + PATH_FP_HALF - 1).div_euclid(PATH_FP_ONE).max(0);
                    let ex = (cx + PATH_FP_HALF - 1).div_euclid(PATH_FP_ONE).min(fb_w as i64);
                    if sx < ex {
                        for x in sx as usize..ex as usize {
                            let idx = row_off + x;
                            if a == 255 {
                                fb[idx] = opaque_px;
                            } else {
                                let dst = fb[idx];
                                let top = dst & 0xFF00_0000;
                                let r = blend_channel(fg_r, (dst >> 16) & 0xFF, a);
                                let g = blend_channel(fg_g, (dst >> 8) & 0xFF, a);
                                let b = blend_channel(fg_b, dst & 0xFF, a);
                                fb[idx] = top | (r << 16) | (g << 8) | b;
                            }
                        }
                    }
                }
                winding += dir;
                span_x0 = cx;
            }
        }
    }
}

/// Axis-aligned integer window rectangle.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

impl Rect {
    #[allow(dead_code)]
    #[inline]
    pub const fn new(x: i32, y: i32, w: i32, h: i32) -> Self {
        Self { x, y, w, h }
    }

    #[allow(dead_code)]
    #[inline]
    pub fn area(self) -> i64 {
        if self.w <= 0 || self.h <= 0 {
            return 0;
        }
        self.w as i64 * self.h as i64
    }

    #[allow(dead_code)]
    #[inline]
    pub fn overlaps(self, other: Rect) -> bool {
        if self.w <= 0 || self.h <= 0 || other.w <= 0 || other.h <= 0 {
            return false;
        }
        self.x < other.x + other.w
            && other.x < self.x + self.w
            && self.y < other.y + other.h
            && other.y < self.y + self.h
    }
}

/// Split orientation of an internal BSP tiling node.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SplitAxis {
    Vertical,
    Horizontal,
}

impl SplitAxis {
    #[inline]
    const fn toggle(self) -> Self {
        match self {
            Self::Vertical => Self::Horizontal,
            Self::Horizontal => Self::Vertical,
        }
    }
}

/// Multi-monitor output descriptor with DPI scale percentage (`100` = 1x, `200` = 2x).
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Monitor {
    pub id: u32,
    pub bounds: Rect,
    pub dpi_scale_pct: u32,
}

#[derive(Clone, Copy, Debug)]
enum BspNodeKind {
    Leaf {
        win_id: u32,
    },
    Split {
        axis: SplitAxis,
        ratio_permille: u16,
        first: usize,
        second: usize,
    },
}

#[derive(Clone, Copy, Debug)]
struct BspNode {
    parent: Option<usize>,
    kind: BspNodeKind,
}

#[derive(Clone, Copy, Debug)]
struct WindowMeta {
    win_id: u32,
    monitor_id: u32,
    dpi_scale_pct: u32,
}

/// Verifies that `rects` strictly partition `bounds`: every rect lies within `bounds`,
/// no pair overlaps, and the summed area equals `bounds.area()`.
#[allow(dead_code)]
pub fn rects_cover_exact(bounds: Rect, rects: &[Rect]) -> bool {
    if bounds.w < 0 || bounds.h < 0 {
        return false;
    }
    let bx1 = bounds.x + bounds.w;
    let by1 = bounds.y + bounds.h;
    let mut sum_area: i64 = 0;

    for (i, &r) in rects.iter().enumerate() {
        if r.w < 0 || r.h < 0 {
            return false;
        }
        if r.x < bounds.x || r.y < bounds.y || r.x + r.w > bx1 || r.y + r.h > by1 {
            return false;
        }
        for &other in &rects[i + 1..] {
            if r.overlaps(other) {
                return false;
            }
        }
        sum_area += r.area();
    }
    sum_area == bounds.area()
}

/// Scales a rectangle between integer DPI percentages (`100` = 1x, `150` = 1.5x, `200` = 2x).
#[allow(dead_code)]
pub fn migrate_dpi_rect(rect: Rect, from_dpi_pct: u32, to_dpi_pct: u32) -> Rect {
    let from = from_dpi_pct.max(1) as i64;
    let to = to_dpi_pct.max(1) as i64;
    let scale = |v: i32| -> i32 {
        let num = v as i64 * to;
        let rounded = if num >= 0 {
            (num + from / 2) / from
        } else {
            (num - from / 2) / from
        };
        rounded as i32
    };
    Rect::new(scale(rect.x), scale(rect.y), scale(rect.w), scale(rect.h))
}

/// Arena-backed Binary Space Partitioning (BSP) Tiling Window Manager with
/// per-window monitor/DPI metadata and migration helpers.
#[allow(dead_code)]
#[derive(Clone, Debug, Default)]
pub struct BspTilingWm {
    nodes: Vec<Option<BspNode>>,
    root: Option<usize>,
    last_inserted: Option<u32>,
    window_meta: Vec<WindowMeta>,
    monitors: Vec<Monitor>,
}

#[allow(dead_code)]
impl BspTilingWm {
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers or updates a monitor descriptor (idempotent by `monitor.id`).
    pub fn register_monitor(&mut self, monitor: Monitor) {
        if let Some(m) = self.monitors.iter_mut().find(|m| m.id == monitor.id) {
            *m = monitor;
        } else {
            self.monitors.push(monitor);
        }
    }

    /// Returns the number of tiled windows currently tracked.
    pub fn window_count(&self) -> usize {
        self.window_meta.len()
    }

    fn alloc_node(&mut self, node: BspNode) -> usize {
        if let Some(idx) = self.nodes.iter().position(|n| n.is_none()) {
            self.nodes[idx] = Some(node);
            idx
        } else {
            let idx = self.nodes.len();
            self.nodes.push(Some(node));
            idx
        }
    }

    fn find_leaf(&self, win_id: u32) -> Option<usize> {
        for (idx, slot) in self.nodes.iter().enumerate() {
            if let Some(BspNode {
                kind: BspNodeKind::Leaf { win_id: id },
                ..
            }) = slot
            {
                if *id == win_id {
                    return Some(idx);
                }
            }
        }
        None
    }

    /// Inserts `win_id` by splitting `target` (or the last inserted window if `target` is `None`).
    /// Returns `false` if `win_id` already exists or `target` does not exist when non-empty.
    pub fn insert_window(&mut self, win_id: u32, target: Option<u32>, axis: SplitAxis) -> bool {
        if self.find_leaf(win_id).is_some() {
            return false;
        }
        let (default_mon, default_dpi) = self
            .monitors
            .first()
            .map_or((0, 100), |m| (m.id, m.dpi_scale_pct.max(1)));

        let Some(root_idx) = self.root else {
            let leaf = self.alloc_node(BspNode {
                parent: None,
                kind: BspNodeKind::Leaf { win_id },
            });
            self.root = Some(leaf);
            self.last_inserted = Some(win_id);
            self.window_meta.push(WindowMeta {
                win_id,
                monitor_id: default_mon,
                dpi_scale_pct: default_dpi,
            });
            return true;
        };

        let split_target = if let Some(tid) = target {
            match self.find_leaf(tid) {
                Some(idx) => idx,
                None => return false,
            }
        } else if let Some(last) = self.last_inserted {
            self.find_leaf(last).unwrap_or(root_idx)
        } else {
            let mut cur = root_idx;
            loop {
                match self.nodes[cur] {
                    Some(BspNode {
                        kind: BspNodeKind::Split { second, .. },
                        ..
                    }) => cur = second,
                    _ => break cur,
                }
            }
        };

        let Some(target_node) = self.nodes[split_target] else {
            return false;
        };
        let BspNodeKind::Leaf { win_id: old_win_id } = target_node.kind else {
            return false;
        };
        let inherited_meta = self
            .window_meta
            .iter()
            .find(|m| m.win_id == old_win_id)
            .copied()
            .unwrap_or(WindowMeta {
                win_id: old_win_id,
                monitor_id: default_mon,
                dpi_scale_pct: default_dpi,
            });

        let old_leaf_idx = self.alloc_node(BspNode {
            parent: Some(split_target),
            kind: BspNodeKind::Leaf { win_id: old_win_id },
        });
        let new_leaf_idx = self.alloc_node(BspNode {
            parent: Some(split_target),
            kind: BspNodeKind::Leaf { win_id },
        });

        self.nodes[split_target] = Some(BspNode {
            parent: target_node.parent,
            kind: BspNodeKind::Split {
                axis,
                ratio_permille: 500,
                first: old_leaf_idx,
                second: new_leaf_idx,
            },
        });
        self.last_inserted = Some(win_id);
        self.window_meta.push(WindowMeta {
            win_id,
            monitor_id: inherited_meta.monitor_id,
            dpi_scale_pct: inherited_meta.dpi_scale_pct,
        });
        true
    }

    /// Removes `win_id` from the BSP tree and promotes its sibling into the parent slot.
    pub fn close_window(&mut self, win_id: u32) -> bool {
        let Some(leaf_idx) = self.find_leaf(win_id) else {
            return false;
        };
        let Some(leaf_node) = self.nodes[leaf_idx] else {
            return false;
        };

        self.window_meta.retain(|m| m.win_id != win_id);
        if self.last_inserted == Some(win_id) {
            self.last_inserted = self.window_meta.last().map(|m| m.win_id);
        }

        let Some(parent_idx) = leaf_node.parent else {
            self.nodes[leaf_idx] = None;
            self.root = None;
            return true;
        };

        let Some(parent_node) = self.nodes[parent_idx] else {
            return false;
        };
        let BspNodeKind::Split { first, second, .. } = parent_node.kind else {
            return false;
        };
        let sibling_idx = if first == leaf_idx { second } else { first };
        let Some(mut promoted) = self.nodes[sibling_idx] else {
            return false;
        };

        promoted.parent = parent_node.parent;
        self.nodes[parent_idx] = Some(promoted);
        self.nodes[leaf_idx] = None;
        self.nodes[sibling_idx] = None;

        // Reparent promoted subtree children to point to `parent_idx`.
        if let BspNodeKind::Split { first: c1, second: c2, .. } = promoted.kind {
            if let Some(ref mut child1) = self.nodes[c1] {
                child1.parent = Some(parent_idx);
            }
            if let Some(ref mut child2) = self.nodes[c2] {
                child2.parent = Some(parent_idx);
            }
        }
        true
    }

    /// Toggles the split axis (`Vertical <-> Horizontal`) of `win_id`'s parent split.
    pub fn toggle_split_axis(&mut self, win_id: u32) -> bool {
        let Some(leaf_idx) = self.find_leaf(win_id) else {
            return false;
        };
        let Some(parent_idx) = self.nodes[leaf_idx].and_then(|n| n.parent) else {
            return false;
        };
        if let Some(BspNode {
            kind: BspNodeKind::Split { ref mut axis, .. },
            ..
        }) = self.nodes[parent_idx]
        {
            *axis = axis.toggle();
            return true;
        }
        false
    }

    /// Adjusts `win_id`'s share of its parent split by `delta_permille` (`100..=900` clamped).
    /// Positive values grow `win_id` relative to its sibling.
    pub fn resize_ratio(&mut self, win_id: u32, delta_permille: i32) -> bool {
        let Some(leaf_idx) = self.find_leaf(win_id) else {
            return false;
        };
        let Some(parent_idx) = self.nodes[leaf_idx].and_then(|n| n.parent) else {
            return false;
        };
        if let Some(BspNode {
            kind:
                BspNodeKind::Split {
                    ref mut ratio_permille,
                    first,
                    ..
                },
            ..
        }) = self.nodes[parent_idx]
        {
            let delta = if first == leaf_idx {
                delta_permille
            } else {
                -delta_permille
            };
            let next = (*ratio_permille as i32 + delta).clamp(100, 900);
            *ratio_permille = next as u16;
            return true;
        }
        false
    }

    /// Migrates `win_id` onto `target_monitor_id` with `new_dpi_pct`, returning `(old_dpi_pct, new_dpi_pct)`.
    pub fn migrate_window_monitor(
        &mut self,
        win_id: u32,
        target_monitor_id: u32,
        new_dpi_pct: u32,
    ) -> Option<(u32, u32)> {
        let resolved_dpi = if new_dpi_pct > 0 {
            new_dpi_pct
        } else {
            self.monitors
                .iter()
                .find(|m| m.id == target_monitor_id)
                .map_or(100, |m| m.dpi_scale_pct.max(1))
        };
        let meta = self.window_meta.iter_mut().find(|m| m.win_id == win_id)?;
        let old = meta.dpi_scale_pct;
        meta.monitor_id = target_monitor_id;
        meta.dpi_scale_pct = resolved_dpi;
        Some((old, resolved_dpi))
    }

    /// Returns `(monitor_id, dpi_scale_pct)` for `win_id` if present.
    pub fn window_monitor_dpi(&self, win_id: u32) -> Option<(u32, u32)> {
        self.window_meta
            .iter()
            .find(|m| m.win_id == win_id)
            .map(|m| (m.monitor_id, m.dpi_scale_pct))
    }

    /// Computes non-overlapping, exact-covering window rectangles within `bounds`.
    pub fn compute_layout(&self, bounds: Rect) -> Vec<(u32, Rect)> {
        let mut out = Vec::new();
        let Some(root_idx) = self.root else {
            return out;
        };
        if bounds.w <= 0 || bounds.h <= 0 {
            return out;
        }
        let mut stack = vec![(root_idx, bounds)];
        while let Some((idx, rect)) = stack.pop() {
            let Some(node) = self.nodes[idx] else {
                continue;
            };
            match node.kind {
                BspNodeKind::Leaf { win_id } => out.push((win_id, rect)),
                BspNodeKind::Split {
                    axis,
                    ratio_permille,
                    first,
                    second,
                } => {
                    let ratio = ratio_permille as i64;
                    let (r1, r2) = match axis {
                        SplitAxis::Vertical => {
                            let w1 = ((rect.w as i64 * ratio + 500) / 1000).clamp(0, rect.w as i64)
                                as i32;
                            let w2 = rect.w - w1;
                            (
                                Rect::new(rect.x, rect.y, w1, rect.h),
                                Rect::new(rect.x + w1, rect.y, w2, rect.h),
                            )
                        }
                        SplitAxis::Horizontal => {
                            let h1 = ((rect.h as i64 * ratio + 500) / 1000).clamp(0, rect.h as i64)
                                as i32;
                            let h2 = rect.h - h1;
                            (
                                Rect::new(rect.x, rect.y, rect.w, h1),
                                Rect::new(rect.x, rect.y + h1, rect.w, h2),
                            )
                        }
                    };
                    stack.push((second, r2));
                    stack.push((first, r1));
                }
            }
        }
        out
    }

    /// Computes exact-covering physical-pixel layout for `logical_bounds` at `target_dpi_pct`.
    pub fn compute_scaled_layout(&self, logical_bounds: Rect, target_dpi_pct: u32) -> Vec<(u32, Rect)> {
        let physical = migrate_dpi_rect(logical_bounds, 100, target_dpi_pct);
        self.compute_layout(physical)
    }
}

/// Maximum simultaneous physical displays managed by [`DisplayTopology`].
#[allow(dead_code)]
pub const MAX_DISPLAYS: usize = 4;

/// Multi-display spatial arrangement policy.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DisplayArrangement {
    ExtendedRight,
    ExtendedLeft,
    Mirror,
}

/// Scales a logical-coordinate [`Rect`] into physical pixels using an integer `scale_x100`
/// factor (`100` = 1x, `150` = 1.5x, `200` = 2x) with symmetric half-up rounding.
#[allow(dead_code)]
pub fn scale_logical_rect(logical: Rect, scale_x100: u16) -> Rect {
    let scale = scale_x100.max(50) as i64;
    let scale_axis = |v: i32| -> i32 {
        let num = (v as i64) * scale;
        let rounded = if num >= 0 {
            (num + 50) / 100
        } else {
            (num - 50) / 100
        };
        rounded.clamp(i32::MIN as i64, i32::MAX as i64) as i32
    };
    Rect::new(
        scale_axis(logical.x),
        scale_axis(logical.y),
        scale_axis(logical.w).max(0),
        scale_axis(logical.h).max(0),
    )
}

/// Multi-display topology manager supporting up to 4 displays with independent Retina HiDPI scaling.
#[allow(dead_code)]
#[derive(Clone, Debug)]
pub struct DisplayTopology {
    displays: Vec<DisplayOutput>,
    arrangement: DisplayArrangement,
}

impl Default for DisplayTopology {
    fn default() -> Self {
        Self::new()
    }
}

#[allow(dead_code)]
impl DisplayTopology {
    /// Creates an empty multi-display topology defaulting to [`DisplayArrangement::ExtendedRight`].
    pub fn new() -> Self {
        Self {
            displays: Vec::new(),
            arrangement: DisplayArrangement::ExtendedRight,
        }
    }

    /// Returns the active [`DisplayArrangement`].
    pub const fn arrangement(&self) -> DisplayArrangement {
        self.arrangement
    }

    /// Returns all tracked display output slots (connected and disconnected).
    pub fn displays(&self) -> &[DisplayOutput] {
        &self.displays
    }

    /// Returns the number of currently connected displays.
    pub fn connected_count(&self) -> usize {
        self.displays.iter().filter(|d| d.connected).count()
    }

    /// Looks up a display by its identifier.
    pub fn get_display(&self, display_id: u8) -> Option<&DisplayOutput> {
        self.displays.iter().find(|d| d.id == display_id)
    }

    /// Adds or hot-plugs a display output (up to [`MAX_DISPLAYS`] active displays) and recomputes origins.
    pub fn add_display(&mut self, mut output: DisplayOutput) -> bool {
        if output.phys_w == 0 || output.phys_h == 0 || output.scale_x100 < 50 {
            return false;
        }
        output.connected = true;

        if output.primary {
            for d in &mut self.displays {
                d.primary = false;
            }
        }

        if let Some(slot) = self.displays.iter_mut().find(|d| d.id == output.id) {
            *slot = output;
        } else if self.displays.len() < MAX_DISPLAYS {
            self.displays.push(output);
        } else if let Some(slot) = self.displays.iter_mut().find(|d| !d.connected) {
            *slot = output;
        } else {
            return false;
        }

        self.relayout();
        true
    }

    /// Marks `display_id` disconnected, promotes a new primary if needed, and recomputes origins.
    pub fn hotplug_disconnect(&mut self, display_id: u8) -> bool {
        let Some(slot) = self
            .displays
            .iter_mut()
            .find(|d| d.id == display_id && d.connected)
        else {
            return false;
        };
        slot.connected = false;
        slot.primary = false;
        self.relayout();
        true
    }

    /// Changes the multi-display arrangement policy and immediately recomputes display origins.
    pub fn set_arrangement(&mut self, arrangement: DisplayArrangement) {
        self.arrangement = arrangement;
        self.relayout();
    }

    /// Updates the independent HiDPI scale (`scale_x100` in `50..=400`) of a connected display.
    pub fn set_display_scale(&mut self, display_id: u8, scale_x100: u16) -> bool {
        if !(50..=400).contains(&scale_x100) {
            return false;
        }
        let Some(slot) = self
            .displays
            .iter_mut()
            .find(|d| d.id == display_id && d.connected)
        else {
            return false;
        };
        slot.scale_x100 = scale_x100;
        self.relayout();
        true
    }

    fn relayout(&mut self) {
        let primary_idx = match self.displays.iter().position(|d| d.connected && d.primary) {
            Some(idx) => idx,
            None => match self.displays.iter().position(|d| d.connected) {
                Some(idx) => {
                    self.displays[idx].primary = true;
                    idx
                }
                None => return,
            },
        };

        for (idx, d) in self.displays.iter_mut().enumerate() {
            if idx != primary_idx {
                d.primary = false;
            }
        }

        self.displays[primary_idx].origin_x = 0;
        self.displays[primary_idx].origin_y = 0;

        match self.arrangement {
            DisplayArrangement::Mirror => {
                for (idx, d) in self.displays.iter_mut().enumerate() {
                    if idx != primary_idx && d.connected {
                        d.origin_x = 0;
                        d.origin_y = 0;
                    }
                }
            }
            DisplayArrangement::ExtendedRight => {
                let mut cursor_x = self.displays[primary_idx].logical_width() as i32;
                for (idx, d) in self.displays.iter_mut().enumerate() {
                    if idx != primary_idx && d.connected {
                        d.origin_x = cursor_x;
                        d.origin_y = 0;
                        cursor_x = cursor_x.saturating_add(d.logical_width() as i32);
                    }
                }
            }
            DisplayArrangement::ExtendedLeft => {
                let mut cursor_x: i32 = 0;
                for (idx, d) in self.displays.iter_mut().enumerate() {
                    if idx != primary_idx && d.connected {
                        cursor_x = cursor_x.saturating_sub(d.logical_width() as i32);
                        d.origin_x = cursor_x;
                        d.origin_y = 0;
                    }
                }
            }
        }
    }

    /// Returns the total logical bounding `(width, height)` of the virtual desktop across connected displays.
    pub fn virtual_bounds(&self) -> (u32, u32) {
        if self.arrangement == DisplayArrangement::Mirror {
            return self
                .displays
                .iter()
                .find(|d| d.connected && d.primary)
                .or_else(|| self.displays.iter().find(|d| d.connected))
                .map_or((0, 0), DisplayOutput::logical_size);
        }

        let mut min_x = i64::MAX;
        let mut min_y = i64::MAX;
        let mut max_x = i64::MIN;
        let mut max_y = i64::MIN;
        let mut any = false;

        for d in self.displays.iter().filter(|d| d.connected) {
            let (lw, lh) = d.logical_size();
            let x0 = d.origin_x as i64;
            let y0 = d.origin_y as i64;
            let x1 = x0 + (lw as i64);
            let y1 = y0 + (lh as i64);
            min_x = min_x.min(x0);
            min_y = min_y.min(y0);
            max_x = max_x.max(x1);
            max_y = max_y.max(y1);
            any = true;
        }

        if !any || max_x <= min_x || max_y <= min_y {
            return (0, 0);
        }
        (
            (max_x - min_x).min(u32::MAX as i64) as u32,
            (max_y - min_y).min(u32::MAX as i64) as u32,
        )
    }

    fn map_point_on_display(d: &DisplayOutput, gx: i32, gy: i32) -> Option<(u8, u32, u32, u16)> {
        let (lw, lh) = d.logical_size();
        let lx = (gx as i64) - (d.origin_x as i64);
        let ly = (gy as i64) - (d.origin_y as i64);
        if lx < 0 || ly < 0 || lx >= (lw as i64) || ly >= (lh as i64) {
            return None;
        }
        let scale = d.scale_x100.max(50) as u64;
        let phys_x = (((lx as u64) * scale + 50) / 100)
            .min(d.phys_w.saturating_sub(1) as u64) as u32;
        let phys_y = (((ly as u64) * scale + 50) / 100)
            .min(d.phys_h.saturating_sub(1) as u64) as u32;
        Some((d.id, phys_x, phys_y, d.scale_x100))
    }

    /// Maps a global virtual-desktop logical point `(gx, gy)` to
    /// `(display_id, physical_x, physical_y, scale_x100)` on the hit connected display.
    pub fn map_global_to_display(&self, gx: i32, gy: i32) -> Option<(u8, u32, u32, u16)> {
        if let Some(primary) = self.displays.iter().find(|d| d.connected && d.primary) {
            if let Some(hit) = Self::map_point_on_display(primary, gx, gy) {
                return Some(hit);
            }
        }
        for d in self.displays.iter().filter(|d| d.connected && !d.primary) {
            if let Some(hit) = Self::map_point_on_display(d, gx, gy) {
                return Some(hit);
            }
        }
        None
    }
}

/// Self-test verifying Display-P3/sRGB color conversion, LCD RGB subpixel FIR blending,
/// cubic Bézier adaptive flattening with non-zero winding fill, and BSP tiling invariants.
#[allow(dead_code)]
pub fn compositor_v2_selftest() -> bool {
    // 1. Display-P3 <-> sRGB color management: white, black, neutral gray, gamut clamping.
    if convert_p3_to_srgb_rgb8(0, 0, 0) != (0, 0, 0)
        || convert_p3_to_srgb_rgb8(255, 255, 255) != (255, 255, 255)
        || convert_srgb_to_p3_rgb8(0, 0, 0) != (0, 0, 0)
        || convert_srgb_to_p3_rgb8(255, 255, 255) != (255, 255, 255)
    {
        return false;
    }
    if convert_srgb_to_p3_rgb8(128, 128, 128) != (128, 128, 128)
        || convert_p3_to_srgb_rgb8(128, 128, 128) != (128, 128, 128)
    {
        return false;
    }
    // sRGB pure red maps into narrower coordinates inside Display-P3, then round-trips to (255,0,0).
    let p3_red = convert_srgb_to_p3_rgb8(255, 0, 0);
    if !(p3_red.0 < 250 && p3_red.1 > 30 && p3_red.2 > 20) {
        return false;
    }
    if convert_p3_to_srgb_rgb8(p3_red.0, p3_red.1, p3_red.2) != (255, 0, 0) {
        return false;
    }
    // Out-of-sRGB Display-P3 saturated primaries must clamp cleanly to sRGB boundary.
    if convert_p3_to_srgb_rgb8(255, 0, 0) != (255, 0, 0)
        || convert_p3_to_srgb_rgb8(0, 255, 0) != (0, 255, 0)
        || convert_p3_to_srgb_rgb8(0, 0, 255) != (0, 0, 255)
    {
        return false;
    }
    if convert_p3_to_srgb_u32(0xABFF_FFFF) != 0xABFF_FFFF {
        return false;
    }
    // Verify monotonic 256-entry LUTs and exact row sums.
    for row in &P3_TO_SRGB_Q14 {
        if row[0] + row[1] + row[2] != COLOR_Q14_ONE as i32 {
            return false;
        }
    }
    for row in &SRGB_TO_P3_Q14 {
        if row[0] + row[1] + row[2] != COLOR_Q14_ONE as i32 {
            return false;
        }
    }
    for i in 0..255 {
        if SRGB_TO_LINEAR_Q14[i] > SRGB_TO_LINEAR_Q14[i + 1]
            || LINEAR_TO_SRGB_U8[i] > LINEAR_TO_SRGB_U8[i + 1]
        {
            return false;
        }
    }

    // 2. LCD RGB subpixel 3-tap FIR [1,2,1]/4 filter & framebuffer composite.
    let impulse = [0u8, 0, 255, 0, 0, 0];
    let mut filtered = [0u8; 6];
    filter_subpixel_row_fir(&impulse, &mut filtered);
    if filtered != [0, 64, 128, 64, 0, 0] {
        return false;
    }
    let mut sub_fb = vec![0xFF00_0000u32; 8 * 4];
    // 2-pixel-wide, 1-row glyph with impulse on first pixel's B subpixel.
    blend_subpixel_rgb(&mut sub_fb, 8, 4, 2, 1, &impulse, 2, 1, 0x00FF_FFFF);
    let p0 = sub_fb[8 + 2];
    let p1 = sub_fb[8 + 3];
    if p0 != 0xFF00_4080 || p1 != 0xFF40_0000 {
        return false;
    }

    // 3. Cubic Bézier adaptive De Casteljau flattening + non-zero winding fill.
    let mut curved = Path2D::new();
    curved.move_to(16, 4);
    curved.cubic_to(26, 4, 28, 16, 16, 28);
    curved.cubic_to(4, 16, 6, 4, 16, 4);
    curved.close();
    let flattened = curved.flatten_subpaths();
    if flattened.len() != 1 || flattened[0].len() < 8 {
        return false;
    }
    let mut vec_fb = vec![0xFF00_0000u32; 32 * 32];
    curved.fill_nonzero(&mut vec_fb, 32, 32, 0x0011_88FF, 255);
    if vec_fb[16 * 32 + 16] != 0xFF11_88FF || vec_fb[0] != 0xFF00_0000 || vec_fb[31] != 0xFF00_0000 {
        return false;
    }

    // Non-zero winding proof: concentric same-direction squares fill interior (+2 != 0).
    let mut same_dir = Path2D::new();
    same_dir.move_to(2, 2);
    same_dir.line_to(28, 2);
    same_dir.line_to(28, 28);
    same_dir.line_to(2, 28);
    same_dir.close();
    same_dir.move_to(8, 8);
    same_dir.line_to(22, 8);
    same_dir.line_to(22, 22);
    same_dir.line_to(8, 22);
    same_dir.close();
    let mut nz_fb = vec![0xFF00_0000u32; 32 * 32];
    same_dir.fill_nonzero(&mut nz_fb, 32, 32, 0x00FF_4400, 255);
    if nz_fb[15 * 32 + 15] != 0xFFFF_4400 {
        return false;
    }

    // Opposite-direction inner square punches a hole (+1 - 1 = 0).
    let mut hole = Path2D::new();
    hole.move_to(2, 2);
    hole.line_to(28, 2);
    hole.line_to(28, 28);
    hole.line_to(2, 28);
    hole.close();
    hole.move_to(8, 8);
    hole.line_to(8, 22);
    hole.line_to(22, 22);
    hole.line_to(22, 8);
    hole.close();
    let mut hole_fb = vec![0xFF00_0000u32; 32 * 32];
    hole.fill_nonzero(&mut hole_fb, 32, 32, 0x0000_FF44, 255);
    if hole_fb[5 * 32 + 15] != 0xFF00_FF44 || hole_fb[15 * 32 + 15] != 0xFF00_0000 {
        return false;
    }

    // 4. BSP Tiling Window Manager invariants & multi-monitor DPI migration.
    let mut wm = BspTilingWm::new();
    wm.register_monitor(Monitor {
        id: 1,
        bounds: Rect::new(0, 0, 1920, 1080),
        dpi_scale_pct: 100,
    });
    wm.register_monitor(Monitor {
        id: 2,
        bounds: Rect::new(1920, 0, 3840, 2160),
        dpi_scale_pct: 200,
    });

    let bounds = Rect::new(0, 0, 1280, 720);
    if !wm.insert_window(1, None, SplitAxis::Vertical)
        || wm.insert_window(1, None, SplitAxis::Vertical)
        || !wm.insert_window(2, Some(1), SplitAxis::Vertical)
        || !wm.insert_window(3, Some(2), SplitAxis::Horizontal)
        || !wm.insert_window(4, Some(1), SplitAxis::Horizontal)
    {
        return false;
    }

    let layout = wm.compute_layout(bounds);
    let rects: Vec<Rect> = layout.iter().map(|&(_, r)| r).collect();
    if layout.len() != 4 || !rects_cover_exact(bounds, &rects) {
        return false;
    }

    // Resize window 1 upward and toggle split axis of window 3, verifying exact tiling persists.
    if !wm.resize_ratio(1, 150) || !wm.toggle_split_axis(3) {
        return false;
    }
    let layout2 = wm.compute_layout(bounds);
    let rects2: Vec<Rect> = layout2.iter().map(|&(_, r)| r).collect();
    if !rects_cover_exact(bounds, &rects2) {
        return false;
    }
    let r1 = layout2.iter().find(|&&(id, _)| id == 1).map(|&(_, r)| r);
    let r1_prev = layout.iter().find(|&&(id, _)| id == 1).map(|&(_, r)| r);
    if match (r1, r1_prev) {
        (Some(a), Some(b)) => a.h <= b.h,
        _ => true,
    } {
        return false;
    }

    // Multi-monitor DPI migration: 100% -> 200% doubles physical coordinates cleanly.
    if wm.migrate_window_monitor(2, 2, 0) != Some((100, 200))
        || wm.window_monitor_dpi(2) != Some((2, 200))
    {
        return false;
    }
    let scaled_bounds = Rect::new(0, 0, 2560, 1440);
    let scaled_layout = wm.compute_scaled_layout(bounds, 200);
    let scaled_rects: Vec<Rect> = scaled_layout.iter().map(|&(_, r)| r).collect();
    if !rects_cover_exact(scaled_bounds, &scaled_rects) {
        return false;
    }

    // Close inner window and confirm sibling promotion keeps exact coverage.
    if !wm.close_window(2) || wm.window_count() != 3 {
        return false;
    }
    let layout3 = wm.compute_layout(bounds);
    let rects3: Vec<Rect> = layout3.iter().map(|&(_, r)| r).collect();
    if layout3.len() != 3 || !rects_cover_exact(bounds, &rects3) {
        return false;
    }

    true
}

/// End-to-end WMOS v76 hardware display, Retina HiDPI topology, Precision I2C-HID touchpad
/// gesture, and ACPI EC battery/lid/PWM backlight self-test.
#[allow(dead_code)]
pub fn hw_display_power_v76_selftest() -> bool {
    use crate::drivers::acpi_ec::{
        self, BatteryDischargeTracker, LidPolicy, SuspendResumeContext, complete_s3_resume,
        handle_lid_event, perceptual_backlight_pwm,
    };
    use crate::drivers::edid::{
        DisplayConnectorKind, EdidModeSelector, build_sample_edid,
    };
    use crate::drivers::i2c_hid::{
        PrecisionGestureEvent, PrecisionTouchpadEngine, TouchContact, is_palm_contact,
    };
    use crate::serial_println;

    // 1. Multi-Display Extended + Mirror + Hotplug Disconnect + 1x/1.5x/2x Retina HiDPI from EDID.
    let edid_retina = build_sample_edid(*b"APP", "Retina 14", 2560, 1600, 60, 30, 19);
    let edid_1080p = build_sample_edid(*b"DEL", "DELL U2422H", 1920, 1080, 60, 53, 30);
    let edid_1440p = build_sample_edid(*b"DEL", "DELL U2722D", 2560, 1440, 60, 60, 34);
    let edid_4k = build_sample_edid(*b"LGD", "UltraFine 4K", 3840, 2160, 60, 60, 34);

    let Some(d0) = EdidModeSelector::select_display_output(
        0,
        DisplayConnectorKind::EdpInternal,
        &edid_retina,
        true,
    ) else {
        return false;
    };
    let Some(d1) = EdidModeSelector::select_display_output(
        1,
        DisplayConnectorKind::Hdmi,
        &edid_1080p,
        false,
    ) else {
        return false;
    };
    let Some(d2) = EdidModeSelector::select_display_output(
        2,
        DisplayConnectorKind::DisplayPort,
        &edid_1440p,
        false,
    ) else {
        return false;
    };
    let Some(d3) = EdidModeSelector::select_display_output(
        3,
        DisplayConnectorKind::UsbCAltDp,
        &edid_4k,
        false,
    ) else {
        return false;
    };

    if d0.scale_x100 != 200
        || d1.scale_x100 != 100
        || d2.scale_x100 != 150
        || d3.scale_x100 != 200
        || d0.logical_size() != (1280, 800)
        || d1.logical_size() != (1920, 1080)
        || d2.logical_size() != (1707, 960)
        || d3.logical_size() != (1920, 1080)
    {
        return false;
    }

    let mut topo = DisplayTopology::new();
    if !topo.add_display(d0)
        || !topo.add_display(d1)
        || !topo.add_display(d2)
        || !topo.add_display(d3)
    {
        return false;
    }
    // 5th simultaneous display must be rejected by MAX_DISPLAYS = 4 cap.
    let Some(d4_overflow) = EdidModeSelector::select_display_output(
        4,
        DisplayConnectorKind::Hdmi,
        &edid_1080p,
        false,
    ) else {
        return false;
    };
    if topo.add_display(d4_overflow) || topo.connected_count() != 4 {
        return false;
    }

    // ExtendedRight bounds & per-display independent HiDPI mapping.
    if topo.virtual_bounds() != (1280 + 1920 + 1707 + 1920, 1080) {
        return false;
    }
    if topo.map_global_to_display(100, 50) != Some((0, 200, 100, 200))
        || topo.map_global_to_display(1280 + 100, 50) != Some((1, 100, 50, 100))
        || topo.map_global_to_display(1280 + 1920 + 100, 60) != Some((2, 150, 90, 150))
        || topo.map_global_to_display(1280 + 1920 + 1707 + 100, 50) != Some((3, 200, 100, 200))
        || topo.map_global_to_display(9999, 50).is_some()
    {
        return false;
    }

    // ExtendedLeft positions secondary outputs to negative X while preserving virtual span.
    topo.set_arrangement(DisplayArrangement::ExtendedLeft);
    if topo.virtual_bounds() != (1280 + 1920 + 1707 + 1920, 1080)
        || topo.map_global_to_display(-100, 50) != Some((1, 1820, 50, 100))
    {
        return false;
    }

    // Mirror overlaps all outputs at (0, 0) with primary logical bounds.
    topo.set_arrangement(DisplayArrangement::Mirror);
    if topo.virtual_bounds() != (1280, 800)
        || topo.map_global_to_display(100, 50) != Some((0, 200, 100, 200))
    {
        return false;
    }
    if topo
        .displays()
        .iter()
        .any(|d| d.connected && (d.origin_x != 0 || d.origin_y != 0))
    {
        return false;
    }

    // Hotplug disconnect + dynamic scale update.
    topo.set_arrangement(DisplayArrangement::ExtendedRight);
    if !topo.hotplug_disconnect(3) || topo.hotplug_disconnect(3) || topo.connected_count() != 3 {
        return false;
    }
    if topo.virtual_bounds() != (1280 + 1920 + 1707, 1080) {
        return false;
    }
    if !topo.set_display_scale(1, 150) || topo.set_display_scale(1, 10) {
        return false;
    }
    if topo.virtual_bounds() != (1280 + 1280 + 1707, 960) {
        return false;
    }

    // Pure-integer HiDPI logical rect scaling across 1x / 1.5x / 2x.
    let base_rect = Rect::new(100, 50, 800, 600);
    if scale_logical_rect(base_rect, 100) != Rect::new(100, 50, 800, 600)
        || scale_logical_rect(base_rect, 150) != Rect::new(150, 75, 1200, 900)
        || scale_logical_rect(base_rect, 200) != Rect::new(200, 100, 1600, 1200)
    {
        return false;
    }

    // 2. Precision I2C-HID Touchpad: palm rejection, 2-finger tap & inertial scroll, pinch, 3-finger swipes, 4-finger spread.
    let palm_left = TouchContact::active_with_width(0, 40, 500, 95, 24);
    let palm_right = TouchContact::active_with_width(1, 950, 500, 95, 22);
    let center_wide = TouchContact::active_with_width(2, 500, 500, 90, 24);
    let edge_finger = TouchContact::active_with_width(3, 40, 500, 60, 10);
    if !is_palm_contact(&palm_left, 1000, 1000)
        || !is_palm_contact(&palm_right, 1000, 1000)
        || is_palm_contact(&center_wide, 1000, 1000)
        || is_palm_contact(&edge_finger, 1000, 1000)
    {
        return false;
    }

    let mut pad = PrecisionTouchpadEngine::new(1000, 1000);
    // Palm on left border + one finger in center must NOT trigger a 2-finger tap on release.
    if pad
        .process_frame(&[palm_left, TouchContact::active(1, 500, 500, 65)], 10)
        .is_some()
        || pad.process_frame(&[], 60).is_some()
        || pad.rejected_palm_count() == 0
    {
        return false;
    }

    // Two-finger tap -> right-click / context menu.
    if pad
        .process_frame(
            &[
                TouchContact::active(0, 420, 500, 70),
                TouchContact::active(1, 580, 500, 70),
            ],
            100,
        )
        .is_some()
        || pad.process_frame(&[], 180) != Some(PrecisionGestureEvent::TwoFingerTap)
    {
        return false;
    }

    // Two-finger scroll + exponential Q8 inertial decay (`v = (v * 224) >> 8`).
    if pad
        .process_frame(
            &[
                TouchContact::active(0, 420, 500, 70),
                TouchContact::active(1, 580, 500, 70),
            ],
            300,
        )
        .is_some()
    {
        return false;
    }
    if pad.process_frame(
        &[
            TouchContact::active(0, 420, 540, 70),
            TouchContact::active(1, 580, 540, 70),
        ],
        316,
    ) != Some(PrecisionGestureEvent::TwoFingerScroll {
        dx: 0,
        dy: 40,
        inertial: false,
    }) {
        return false;
    }
    if pad.process_frame(&[], 332).is_some() {
        return false;
    }
    let Some((0, first_dy)) = pad.tick_inertia() else {
        return false;
    };
    let Some((0, second_dy)) = pad.tick_inertia() else {
        return false;
    };
    if first_dy != 35 || second_dy != 30 {
        return false;
    }
    let mut prev_dy = second_dy;
    let mut ticks = 2u32;
    while let Some((ix, iy)) = pad.tick_inertia() {
        if ix != 0 || iy <= 0 || iy > prev_dy || ticks > 64 {
            return false;
        }
        prev_dy = iy;
        ticks += 1;
    }
    if ticks < 10 || pad.inertia_state().active {
        return false;
    }

    // Pinch zoom expansion: dist 100 -> 150 => +500 permille.
    if pad
        .process_frame(
            &[
                TouchContact::active(0, 450, 500, 75),
                TouchContact::active(1, 550, 500, 75),
            ],
            500,
        )
        .is_some()
    {
        return false;
    }
    if pad.process_frame(
        &[
            TouchContact::active(0, 425, 500, 75),
            TouchContact::active(1, 575, 500, 75),
        ],
        520,
    ) != Some(PrecisionGestureEvent::PinchZoom {
        scale_delta_permille: 500,
    }) {
        return false;
    }
    let _ = pad.process_frame(&[], 540);

    // Three-finger Mission Control swipe up & Spaces left/right swipes.
    let f3_base = [
        TouchContact::active(0, 380, 550, 75),
        TouchContact::active(1, 500, 550, 75),
        TouchContact::active(2, 620, 550, 75),
    ];
    let f3_up = [
        TouchContact::active(0, 380, 470, 75),
        TouchContact::active(1, 500, 470, 75),
        TouchContact::active(2, 620, 470, 75),
    ];
    if pad.process_frame(&f3_base, 600).is_some()
        || pad.process_frame(&f3_up, 640) != Some(PrecisionGestureEvent::ThreeFingerSwipeUp)
    {
        return false;
    }
    let _ = pad.process_frame(&[], 660);

    let f3_left = [
        TouchContact::active(0, 300, 550, 75),
        TouchContact::active(1, 420, 550, 75),
        TouchContact::active(2, 540, 550, 75),
    ];
    if pad.process_frame(&f3_base, 700).is_some()
        || pad.process_frame(&f3_left, 740) != Some(PrecisionGestureEvent::ThreeFingerSwipeLeft)
    {
        return false;
    }
    let _ = pad.process_frame(&[], 760);

    let f3_right = [
        TouchContact::active(0, 460, 550, 75),
        TouchContact::active(1, 580, 550, 75),
        TouchContact::active(2, 700, 550, 75),
    ];
    if pad.process_frame(&f3_base, 800).is_some()
        || pad.process_frame(&f3_right, 840) != Some(PrecisionGestureEvent::ThreeFingerSwipeRight)
    {
        return false;
    }
    let _ = pad.process_frame(&[], 860);

    // Four-finger spread -> Show Desktop.
    let f4_clustered = [
        TouchContact::active(0, 450, 450, 75),
        TouchContact::active(1, 550, 450, 75),
        TouchContact::active(2, 450, 550, 75),
        TouchContact::active(3, 550, 550, 75),
    ];
    let f4_spread = [
        TouchContact::active(0, 320, 320, 75),
        TouchContact::active(1, 680, 320, 75),
        TouchContact::active(2, 320, 680, 75),
        TouchContact::active(3, 680, 680, 75),
    ];
    if pad.process_frame(&f4_clustered, 900).is_some()
        || pad.process_frame(&f4_spread, 960) != Some(PrecisionGestureEvent::FourFingerSpread)
    {
        return false;
    }
    let _ = pad.process_frame(&[], 980);

    // 3. ACPI EC Battery discharge ETA, Lid S3/S0ix suspend/resume token integrity, and PWM curve.
    let mut tracker = BatteryDischargeTracker::new(11_400);
    tracker.record_sample(0, 5000);
    tracker.record_sample(300, 4917);
    tracker.record_sample(600, 4833);
    tracker.record_sample(900, 4750);
    if tracker.sample_count() != 4
        || tracker.discharge_rate_mw() != 11_400
        || tracker.eta_minutes() != Some(285)
    {
        return false;
    }

    let orig_bl = acpi_ec::backlight_state().level_pct;
    let _ = acpi_ec::set_backlight(80);
    let mut suspend_ctx = SuspendResumeContext::new(2, false, true);

    if handle_lid_event(true, LidPolicy::SleepS3, &mut suspend_ctx) != "s3_suspended"
        || !suspend_ctx.lid_closed
        || !suspend_ctx.s3_token.active
        || acpi_ec::backlight_state().level_pct != 0
        || suspend_ctx.saved_backlight_pct != 80
        || suspend_ctx.saved_display_count != 2
        || suspend_ctx.saved_audio_muted
        || !suspend_ctx.saved_nic_up
    {
        let _ = handle_lid_event(false, LidPolicy::SleepS3, &mut suspend_ctx);
        let _ = acpi_ec::set_backlight(orig_bl);
        return false;
    }
    let consumed_token = suspend_ctx.s3_token;
    if handle_lid_event(false, LidPolicy::SleepS3, &mut suspend_ctx) != "s3_resumed"
        || suspend_ctx.lid_closed
        || suspend_ctx.s3_token.active
        || acpi_ec::backlight_state().level_pct != 80
        || complete_s3_resume(consumed_token)
    {
        let _ = acpi_ec::set_backlight(orig_bl);
        return false;
    }

    if handle_lid_event(true, LidPolicy::SleepS0ix, &mut suspend_ctx) != "s0ix_suspended"
        || acpi_ec::backlight_state().level_pct != 0
        || handle_lid_event(false, LidPolicy::SleepS0ix, &mut suspend_ctx) != "s0ix_resumed"
        || acpi_ec::backlight_state().level_pct != 80
    {
        let _ = acpi_ec::set_backlight(orig_bl);
        return false;
    }

    if handle_lid_event(true, LidPolicy::LockOnly, &mut suspend_ctx) != "screen_locked_lid_closed"
        || acpi_ec::backlight_state().level_pct != 0
        || handle_lid_event(false, LidPolicy::LockOnly, &mut suspend_ctx) != "screen_unlocked_lid_open"
        || acpi_ec::backlight_state().level_pct != 80
        || handle_lid_event(true, LidPolicy::Ignore, &mut suspend_ctx) != "lid_ignored_closed"
        || handle_lid_event(false, LidPolicy::Ignore, &mut suspend_ctx) != "lid_ignored_open"
    {
        let _ = acpi_ec::set_backlight(orig_bl);
        return false;
    }
    let _ = acpi_ec::set_backlight(orig_bl);

    // Strictly monotonic perceptual quadratic gamma PWM backlight curve across common PWM resolutions.
    for max_pwm in [255u16, 1000u16, 4095u16, 65535u16] {
        if perceptual_backlight_pwm(0, max_pwm) != 0
            || perceptual_backlight_pwm(100, max_pwm) != max_pwm
        {
            return false;
        }
        let mid = perceptual_backlight_pwm(50, max_pwm) as u32;
        let expected_mid = (max_pwm as u32) / 4;
        let tol = ((max_pwm as u32) / 50).max(2);
        if mid.abs_diff(expected_mid) > tol {
            return false;
        }
        let mut prev = perceptual_backlight_pwm(0, max_pwm);
        for pct in 1u8..=100u8 {
            let cur = perceptual_backlight_pwm(pct, max_pwm);
            if cur <= prev {
                return false;
            }
            prev = cur;
        }
    }

    serial_println!(
        "[wmos] hw_display_power_v76 selftest ok multi_disp_hidpi=ok touchpad_gestures=ok s3_backlight=ok"
    );
    true
}

// ============================================================================
// Tear-Free VSync Pacer, Hardware Cursor Plane Fast-Path & Hotplug (v84.0.0)
// ============================================================================

/// Desktop dirty-tile side dimension in pixels (`64x64` tiles; `64 * 32 = 2048` tiles cover 4K UHD).
#[allow(dead_code)]
pub const COMPOSITOR_TILE_PX: u32 = 64;
const COMPOSITOR_TILE_COLS: u32 = 64;
const COMPOSITOR_TILE_ROWS: u32 = 32;
const COMPOSITOR_TILE_WORDS: usize = 32;

/// Tear-free VSync compositor frame pacer coupling [`crate::drivers::virtio_gpu::VsyncFlipRing`],
/// zero-dirty-tile [`crate::drivers::virtio_gpu::HwCursorPlane`] pointer fast-path, and
/// live DP/HDMI [`crate::drivers::edid::HotplugDisplayManager`] topology reconfiguration.
#[allow(dead_code)]
pub struct CompositorVsyncPacer {
    pub flip_ring: crate::drivers::virtio_gpu::VsyncFlipRing,
    pub cursor_plane: crate::drivers::virtio_gpu::HwCursorPlane,
    pub topology: DisplayTopology,
    pub hotplug_mgr: crate::drivers::edid::HotplugDisplayManager,
    pub aux_sink: crate::drivers::edid::DpcdAuxSink,
    dirty_tiles: [u64; COMPOSITOR_TILE_WORDS],
    pub cursor_fastpath_moves: u64,
    pub last_cursor_mmio: Option<(u32, u32)>,
    pub submitted_frames: u64,
}

#[allow(dead_code)]
impl CompositorVsyncPacer {
    /// Creates a tear-free compositor VSync pacer bound to `arch` and triple-buffer `surfaces`.
    pub fn new(
        arch: crate::drivers::virtio_gpu::GpuDisplayPipeArch,
        surfaces: [u64; 3],
        v_active: u32,
        v_total: u32,
    ) -> Self {
        use crate::drivers::edid::{
            DisplayConnectorKind, DpLaneRate, DpcdAuxSink, HotplugDisplayManager,
        };
        use crate::drivers::virtio_gpu::{HwCursorPlane, VsyncFlipRing};

        Self {
            flip_ring: VsyncFlipRing::new(arch, surfaces, v_active, v_total),
            cursor_plane: HwCursorPlane::new(),
            topology: DisplayTopology::new(),
            hotplug_mgr: HotplugDisplayManager::new(0, DisplayConnectorKind::DisplayPort),
            aux_sink: DpcdAuxSink::new(DpLaneRate::Hbr2_5400Mbps, 4, 1, 1),
            dirty_tiles: [0u64; COMPOSITOR_TILE_WORDS],
            cursor_fastpath_moves: 0,
            last_cursor_mmio: None,
            submitted_frames: 0,
        }
    }

    /// Marks every `64x64` desktop tile overlapping `rect` dirty for the next VSync frame.
    pub fn mark_rect_dirty(&mut self, rect: Rect) {
        if rect.w <= 0 || rect.h <= 0 {
            return;
        }
        let x0 = rect.x.max(0) as u32;
        let y0 = rect.y.max(0) as u32;
        let x1 = rect.x.saturating_add(rect.w).max(0) as u32;
        let y1 = rect.y.saturating_add(rect.h).max(0) as u32;
        if x1 <= x0 || y1 <= y0 {
            return;
        }

        let tx0 = (x0 / COMPOSITOR_TILE_PX).min(COMPOSITOR_TILE_COLS - 1);
        let ty0 = (y0 / COMPOSITOR_TILE_PX).min(COMPOSITOR_TILE_ROWS - 1);
        let tx1 = ((x1 - 1) / COMPOSITOR_TILE_PX).min(COMPOSITOR_TILE_COLS - 1);
        let ty1 = ((y1 - 1) / COMPOSITOR_TILE_PX).min(COMPOSITOR_TILE_ROWS - 1);

        for ty in ty0..=ty1 {
            let word = &mut self.dirty_tiles[ty as usize];
            for tx in tx0..=tx1 {
                *word |= 1u64 << tx;
            }
        }
    }

    /// Number of `64x64` background desktop tiles currently marked dirty.
    pub fn dirty_tile_count(&self) -> u32 {
        let mut total = 0u32;
        for &w in &self.dirty_tiles {
            total += w.count_ones();
        }
        total
    }

    /// Clears all dirty-tile bits after compositing a frame into the next backbuffer.
    pub fn clear_dirty_tiles(&mut self) {
        self.dirty_tiles = [0u64; COMPOSITOR_TILE_WORDS];
    }

    /// Hardware cursor plane fast-path: updates cursor coordinates and computes the Intel/AMD
    /// MMIO cursor position register value **without** marking any background desktop tiles dirty
    /// or scheduling a primary surface flip.
    pub fn move_cursor_fastpath(&mut self, x: i32, y: i32) -> Option<(u32, u32)> {
        self.cursor_plane.set_position(x, y);
        self.cursor_fastpath_moves = self.cursor_fastpath_moves.saturating_add(1);
        let mmio = self.cursor_plane.pack_mmio_position(self.flip_ring.arch);
        self.last_cursor_mmio = mmio;
        mmio
    }

    /// Submits `backbuffer_phys` to the [`crate::drivers::virtio_gpu::VsyncFlipRing`] only when
    /// at least one desktop tile is dirty, clearing dirty tiles and returning target `vblank_seq`.
    pub fn submit_frame_if_dirty(&mut self, backbuffer_phys: u64) -> Option<u64> {
        if self.dirty_tile_count() == 0 {
            return None;
        }
        self.clear_dirty_tiles();
        self.submitted_frames = self.submitted_frames.saturating_add(1);
        Some(self.flip_ring.submit_page_flip(backbuffer_phys))
    }

    /// Latches any pending page flip when `scanline` falls within the active VBlank window.
    pub fn on_vblank_irq(&mut self, scanline: u32) -> bool {
        self.flip_ring.on_vblank_irq(scanline)
    }

    /// Reconfigures output geometry, VSync vertical scanline bounds, and integer Retina HiDPI
    /// scale (`100` / `150` / `200` percent) on a DP/HDMI hotplug event (`edid_bytes`, `lanes`).
    pub fn apply_hotplug_edid_reconfig(&mut self, edid_bytes: &[u8], lanes: u8) -> DisplayOutput {
        use crate::drivers::edid::{DpLaneRate, HpdPulseEvent};

        let output = if edid_bytes.is_empty() || lanes == 0 {
            self.aux_sink.simulate_link_drop(false);
            let fallback = self.hotplug_mgr.process_hpd_event(
                HpdPulseEvent::LongPulseDisconnect,
                &mut self.aux_sink,
                DpLaneRate::Hbr2_5400Mbps,
                0,
                &[],
            );
            let _ = self.topology.hotplug_disconnect(fallback.id);
            let mut safe_connected = fallback.clone();
            safe_connected.connected = true;
            let _ = self.topology.add_display(safe_connected);
            fallback
        } else {
            self.aux_sink.connected = true;
            self.aux_sink.max_lanes = lanes.clamp(1, 4);
            let negotiated = self.hotplug_mgr.process_hpd_event(
                HpdPulseEvent::LongPulseConnect,
                &mut self.aux_sink,
                DpLaneRate::Hbr2_5400Mbps,
                lanes.clamp(1, 4),
                edid_bytes,
            );
            let _ = self.topology.add_display(negotiated.clone());
            negotiated
        };

        let timing = self.hotplug_mgr.active_timing;
        let v_act = timing.v_active as u32;
        let v_tot = v_act.saturating_add(timing.v_blank.max(1) as u32);
        self.flip_ring.set_vertical_timing(v_act, v_tot);
        let (vw, vh) = self.topology.virtual_bounds();
        if vw > 0 && vh > 0 {
            self.mark_rect_dirty(Rect::new(0, 0, vw as i32, vh as i32));
        }
        output
    }
}

/// Negotiates a hotplug display configuration from `edid_bytes` (128-byte base + optional
/// 128-byte CEA-861 extension) across `lanes` DisplayPort HBR2 lanes, returning the resulting
/// [`DisplayOutput`] with integer HiDPI scale (`100` / `150` / `200` percent).
#[allow(dead_code)]
pub fn apply_hotplug_edid_reconfig(edid_bytes: &[u8], lanes: u8) -> DisplayOutput {
    use crate::drivers::virtio_gpu::GpuDisplayPipeArch;

    let mut pacer = CompositorVsyncPacer::new(
        GpuDisplayPipeArch::IntelGen9XePipeA,
        [0x1000_0000, 0x1100_0000, 0x1200_0000],
        1080,
        1125,
    );
    pacer.apply_hotplug_edid_reconfig(edid_bytes, lanes)
}

/// Deterministic WMOS v79 bare-metal Intel Gen9/Xe & AMD DCN GPU display pipeline, VSync
/// triple-buffer flip ring, `64x64` hardware cursor plane, and DP/CEA-861 HPD self-test.
#[allow(dead_code)]
pub fn gpu_vsync_hpd_v79_selftest() -> bool {
    use crate::drivers::edid::{
        DisplayConnectorKind, DpLaneRate, DpLinkState, DpLinkTrainer, DpcdAuxSink,
        HotplugDisplayManager, HpdPulseEvent, build_sample_edid, build_sample_edid_with_cea861,
        parse_cea861_extension, safe_vesa_1024x768_60,
    };
    use crate::drivers::virtio_gpu::{
        AMD_DCN_CRTC_STATUS_FRAME_COUNT, AMD_DCN_CUR_CONTROL, AMD_DCN_CUR_POSITION,
        AMD_DCN_GRPH_PRIMARY_SURFACE_ADDR, AMD_DCN_HPD_INT_STATUS, CUR_POS_X_SIGN_BIT,
        CUR_POS_Y_SIGN_BIT, GpuDisplayPipeArch, HW_CURSOR_PIXEL_COUNT, HwCursorPlane,
        INTEL_CUR_BASE_A, INTEL_CUR_CTL_A, INTEL_CUR_POS_A, INTEL_GEN8_DE_PIPE_A_ISR,
        INTEL_PIPE_CONF_A, INTEL_PIPE_SCANLINE_A, INTEL_PLANE_CTL_1_A, INTEL_PLANE_SURF_1_A,
        VsyncFlipRing,
    };
    use crate::serial_println;

    // ------------------------------------------------------------------------
    // (a) Intel Xe & AMD DCN MMIO contracts + VsyncFlipRing zero-tear latching
    // ------------------------------------------------------------------------
    if INTEL_PIPE_CONF_A != 0x70008
        || INTEL_PLANE_CTL_1_A != 0x70180
        || INTEL_PLANE_SURF_1_A != 0x7019C
        || INTEL_PIPE_SCANLINE_A != 0x70000
        || INTEL_GEN8_DE_PIPE_A_ISR != 0x44400
        || INTEL_CUR_CTL_A != 0x70080
        || INTEL_CUR_BASE_A != 0x70084
        || INTEL_CUR_POS_A != 0x70088
        || AMD_DCN_CRTC_STATUS_FRAME_COUNT != 0x6E98
        || AMD_DCN_GRPH_PRIMARY_SURFACE_ADDR != 0x6810
        || AMD_DCN_CUR_CONTROL != 0x6998
        || AMD_DCN_CUR_POSITION != 0x69A8
        || AMD_DCN_HPD_INT_STATUS != 0x601C
    {
        return false;
    }

    if GpuDisplayPipeArch::IntelGen9XePipeA.primary_surface_reg() != Some(INTEL_PLANE_SURF_1_A)
        || GpuDisplayPipeArch::AmdDcnPipe0.primary_surface_reg()
            != Some(AMD_DCN_GRPH_PRIMARY_SURFACE_ADDR)
        || GpuDisplayPipeArch::VirtioGpuScanout.primary_surface_reg().is_some()
        || GpuDisplayPipeArch::EfifbLinearFallback.cursor_position_reg().is_some()
    {
        return false;
    }

    let mut intel_ring = VsyncFlipRing::new(
        GpuDisplayPipeArch::IntelGen9XePipeA,
        [0x2000_0000, 0x2080_0000, 0x2100_0000],
        1080,
        1125,
    );
    let target_seq1 = intel_ring.submit_page_flip(0x2080_0000);
    if target_seq1 != 1 || !intel_ring.pending_flip || intel_ring.front_surface() != 0x2000_0000 {
        return false;
    }
    // Mid-scanout (line 540 < 1080) MUST NOT latch queued surface (tearing prevention!).
    if intel_ring.on_vblank_irq(540)
        || intel_ring.front_surface() != 0x2000_0000
        || intel_ring.vblank_seq != 0
        || intel_ring.tear_prevented != 1
    {
        return false;
    }
    // Triple-buffer mailbox: submitting a newer frame before VBlank replaces queued slot cleanly.
    let target_seq1_b = intel_ring.submit_page_flip(0x2100_0000);
    if target_seq1_b != 1
        || intel_ring.dropped_flips != 1
        || intel_ring.front_surface() != 0x2000_0000
        || intel_ring.queued_surface() != 0x2100_0000
    {
        return false;
    }
    // VBlank scanline (1092 in 1080..1125) latches 0x2100_0000 atomically and advances seq -> 1.
    if !intel_ring.on_vblank_irq(1092)
        || intel_ring.vblank_seq != 1
        || intel_ring.pending_flip
        || intel_ring.front_surface() != 0x2100_0000
        || intel_ring.encode_primary_surface_mmio() != Some((INTEL_PLANE_SURF_1_A, 0x2100_0000))
    {
        return false;
    }

    let mut amd_ring = VsyncFlipRing::new(
        GpuDisplayPipeArch::AmdDcnPipe0,
        [0x4000_0000, 0x4100_0000, 0x4200_0000],
        2160,
        2250,
    );
    if amd_ring.submit_page_flip(0x4100_0000) != 1
        || amd_ring.on_vblank_irq(1400)
        || !amd_ring.on_vblank_irq(2180)
        || amd_ring.vblank_seq != 1
        || amd_ring.front_surface() != 0x4100_0000
        || amd_ring.encode_primary_surface_mmio()
            != Some((AMD_DCN_GRPH_PRIMARY_SURFACE_ADDR, 0x0041_0000))
    {
        return false;
    }
    // Idle VBlank advances sequence counter without claiming a surface flip latched.
    if amd_ring.on_vblank_irq(2200) || amd_ring.vblank_seq != 2 {
        return false;
    }

    // ------------------------------------------------------------------------
    // (b) HwCursorPlane 64x64 ARGB load, negative-edge clip, MMIO & 0-dirty move
    // ------------------------------------------------------------------------
    let mut pacer = CompositorVsyncPacer::new(
        GpuDisplayPipeArch::IntelGen9XePipeA,
        [0x3000_0000, 0x3080_0000, 0x3100_0000],
        1080,
        1125,
    );
    let mut sprite = vec![0u32; HW_CURSOR_PIXEL_COUNT];
    for cy in 0..16usize {
        for cx in 0..16usize {
            sprite[cy * 64 + cx] = if cx < 8 {
                0xFF10_90FF // Opaque pointer body
            } else {
                0x8040_2010 // 50% premultiplied drop-shadow
            };
        }
    }
    pacer.cursor_plane.load_premultiplied_argb(&sprite);
    pacer.cursor_plane.set_hotspot(8, 6);

    // Move pointer to (3, 2) -> sprite origin is (-5, -4) (negative top-left hotspot overhang).
    let intel_mmio = pacer.move_cursor_fastpath(3, 2);
    let expected_neg_pos = CUR_POS_Y_SIGN_BIT | (4 << 16) | CUR_POS_X_SIGN_BIT | 5;
    if intel_mmio != Some((INTEL_CUR_POS_A, expected_neg_pos))
        || pacer.cursor_plane.pack_mmio_position(GpuDisplayPipeArch::AmdDcnPipe0)
            != Some((AMD_DCN_CUR_POSITION, expected_neg_pos))
    {
        return false;
    }

    // Clipped scanline blend at screen row y = 0 (maps to sprite row cy = 0 - (-4) = 4).
    // With ox = -5, sprite columns 0..5 clip off-screen; columns 5..8 (3 opaque) + 8..16 (8 shadow)
    // composite onto screen columns 0..11 (11 pixels total).
    let mut scanline = [0xFF20_4060u32; 32];
    let blended = pacer.cursor_plane.composite_cursor_scanline(0, &mut scanline);
    if blended != 11
        || scanline[0] != 0xFF10_90FF
        || scanline[2] != 0xFF10_90FF
        || scanline[3] == 0xFF20_4060
        || scanline[11] != 0xFF20_4060
    {
        return false;
    }
    // Out-of-range scanline must blend 0 pixels.
    if pacer.cursor_plane.composite_cursor_scanline(40, &mut scanline) != 0 {
        return false;
    }

    // Positive coordinates + zero-tile-dirty cursor fast-path verification.
    pacer.mark_rect_dirty(Rect::new(0, 0, 128, 128));
    if pacer.dirty_tile_count() != 4
        || pacer.submit_frame_if_dirty(0x3080_0000) != Some(1)
        || pacer.dirty_tile_count() != 0
        || !pacer.on_vblank_irq(1090)
    {
        return false;
    }
    for step in 0..8i32 {
        let _ = pacer.move_cursor_fastpath(308 + step * 12, 206 + step * 8);
    }
    let mut amd_cur = HwCursorPlane::new();
    amd_cur.set_hotspot(8, 6);
    amd_cur.set_position(308, 206); // sprite origin (300, 200)
    if pacer.dirty_tile_count() != 0
        || pacer.flip_ring.pending_flip
        || pacer.submit_frame_if_dirty(0x3100_0000).is_some()
        || amd_cur.pack_mmio_position(GpuDisplayPipeArch::AmdDcnPipe0)
            != Some((AMD_DCN_CUR_POSITION, (200 << 16) | 300))
    {
        return false;
    }

    // ------------------------------------------------------------------------
    // (c) DP 4-lane HBR2 CR+EQ, CEA-861 4K60/1080p60 HPD, downshift & 1024x768
    // ------------------------------------------------------------------------
    if DpLaneRate::Rbr1620Mbps.max_pixel_clock_khz(4, 24) != 216_000
        || DpLaneRate::Hbr2700Mbps.max_pixel_clock_khz(4, 24) != 360_000
        || DpLaneRate::Hbr2_5400Mbps.max_pixel_clock_khz(4, 24) != 720_000
        || DpLaneRate::Hbr3_8100Mbps.max_pixel_clock_khz(4, 24) != 1_080_000
    {
        return false;
    }

    // Sink requiring voltage swing 2 + pre-emphasis 1 across 4-lane HBR2 (TPS1 -> TPS3).
    let mut sink_4k = DpcdAuxSink::new(DpLaneRate::Hbr2_5400Mbps, 4, 2, 1);
    let mut trainer = DpLinkTrainer::new();
    if !trainer.train_link(&mut sink_4k, DpLaneRate::Hbr2_5400Mbps, 4)
        || trainer.state
            != (DpLinkState::Trained {
                rate: DpLaneRate::Hbr2_5400Mbps,
                lanes: 4,
                vswing: 2,
                preemph: 1,
            })
        || trainer.cr_attempts < 3
        || trainer.downshifts != 0
    {
        return false;
    }

    // Build 256-byte EDID + CEA-861 (0x02) extension advertising HDMI 4K60 (VIC 97 native),
    // 1080p60 (VIC 16), 720p60 (VIC 4), and Basic Audio = true.
    let edid_4k_cea = build_sample_edid_with_cea861(
        *b"LGD",
        "LG UltraHD",
        1920,
        1080,
        60,
        60,
        34,
        &[(97, true), (16, false), (4, false)],
        true,
    );
    let mut cea_slice = [0u8; 128];
    cea_slice.copy_from_slice(&edid_4k_cea[128..256]);
    let Some(parsed_cea) = parse_cea861_extension(&cea_slice) else {
        return false;
    };
    if !parsed_cea.basic_audio || !parsed_cea.hdmi_vsdb || parsed_cea.vic_modes.len() != 3 {
        return false;
    }

    // Hotplug connect over 4-lane HBR2 (720 MHz budget >= 594 MHz 4K60) -> selects 3840x2160@60, 200% HiDPI.
    let mut hpd_mgr = HotplugDisplayManager::new(0, DisplayConnectorKind::DisplayPort);
    let out_4k = hpd_mgr.process_hpd_event(
        HpdPulseEvent::LongPulseConnect,
        &mut sink_4k,
        DpLaneRate::Hbr2_5400Mbps,
        4,
        &edid_4k_cea,
    );
    if out_4k.phys_w != 3840
        || out_4k.phys_h != 2160
        || out_4k.refresh_hz != 60
        || out_4k.scale_x100 != 200
        || !hpd_mgr.basic_audio
        || hpd_mgr.negotiated_vic != Some(97)
    {
        return false;
    }

    // Pacer integration: 4-lane HBR2 -> 4K60 (200%), 1440p -> 150%, 1-lane HBR2 -> 1080p60 (100%).
    let pacer_4k = pacer.apply_hotplug_edid_reconfig(&edid_4k_cea, 4);
    let edid_qhd = build_sample_edid(*b"DEL", "DELL U2723QE", 2560, 1440, 60, 60, 34);
    let pacer_qhd = apply_hotplug_edid_reconfig(&edid_qhd, 4);
    if pacer_4k.phys_w != 3840
        || pacer_4k.scale_x100 != 200
        || pacer.topology.virtual_bounds() != (1920, 1080)
        || pacer_qhd.phys_w != 2560
        || pacer_qhd.scale_x100 != 150
    {
        return false;
    }

    // Bandwidth down-shift: sink link limited to RBR (1.62 Gbps x 4 = 216 MHz < 594 MHz 4K60).
    // Trainer down-shifts HBR2 -> HBR -> RBR (2 downshifts) and selects VIC 16 1920x1080@60 (148.5 MHz, 100%).
    let mut sink_rbr = DpcdAuxSink::new(DpLaneRate::Rbr1620Mbps, 4, 1, 0);
    let out_downshift = hpd_mgr.process_hpd_event(
        HpdPulseEvent::LongPulseConnect,
        &mut sink_rbr,
        DpLaneRate::Hbr2_5400Mbps,
        4,
        &edid_4k_cea,
    );
    if hpd_mgr.trainer.downshifts != 2
        || out_downshift.phys_w != 1920
        || out_downshift.phys_h != 1080
        || out_downshift.refresh_hz != 60
        || out_downshift.scale_x100 != 100
        || hpd_mgr.negotiated_vic != Some(16)
    {
        return false;
    }

    // Short HPD IRQ pulse after transient link drop triggers automatic DPCD retrain.
    sink_rbr.simulate_link_drop(true);
    let out_retrained = hpd_mgr.process_hpd_event(
        HpdPulseEvent::from_pulse_us(true, 800),
        &mut sink_rbr,
        DpLaneRate::Rbr1620Mbps,
        4,
        &edid_4k_cea,
    );
    if out_retrained.phys_w != 1920 || !hpd_mgr.trainer.verify_link_locked(&mut sink_rbr) {
        return false;
    }

    // Long HPD unplug / link-loss -> safe VESA 1024x768@60 fallback (65 MHz, 100%).
    let safe_ref = safe_vesa_1024x768_60();
    let out_unplug = pacer.apply_hotplug_edid_reconfig(&[], 0);
    if out_unplug.phys_w != (safe_ref.h_active as u32)
        || out_unplug.phys_h != (safe_ref.v_active as u32)
        || out_unplug.refresh_hz != 60
        || out_unplug.scale_x100 != 100
        || pacer.hotplug_mgr.trainer.state != DpLinkState::SafeFallback1024x768
    {
        return false;
    }

    serial_println!(
        "[wmos] gpu_vsync_hpd_v79 selftest ok vsync_flip=ok hw_cursor=ok dp_hpd_cea861=ok"
    );
    true
}

// ============================================================================
// Bare-Metal SPIR-V (0x07230203) Binary Validator, Pure-Integer Q16.16 Fixed-Point
// Shader Lowering Engine & 64x64 Tile DMA-BUF 3D Offload Compositor (v84.0.0)
// ============================================================================

/// Fractional bit shift for Q16.16 signed fixed-point shader arithmetic (`65536 = 1.0`).
#[allow(dead_code)]
pub const Q16_SHIFT: u32 = 16;
/// Unit value (`1.0`) in Q16.16 fixed-point (`65536`).
#[allow(dead_code)]
pub const Q16_ONE: i32 = 1 << Q16_SHIFT;
/// Half unit (`0.5`) in Q16.16 fixed-point (`32768`).
#[allow(dead_code)]
pub const Q16_HALF: i32 = 1 << (Q16_SHIFT - 1);

/// Khronos SPIR-V binary module magic word (`0x0723_0203`).
#[allow(dead_code)]
pub const SPIRV_MAGIC: u32 = 0x0723_0203;
/// Number of 32-bit words in a Khronos SPIR-V module header (`5`).
#[allow(dead_code)]
pub const SPIRV_HEADER_WORDS: usize = 5;
/// Upper bound cap on SPIR-V SSA `<id>` count enforced by the kernel validator.
#[allow(dead_code)]
pub const SPIRV_MAX_BOUND: u32 = 2048;

/// SPIR-V `ExecutionModel` `Vertex` (`0`).
#[allow(dead_code)]
pub const SPIRV_EXEC_MODEL_VERTEX: u32 = 0;
/// SPIR-V `ExecutionModel` `Fragment` (`4`).
#[allow(dead_code)]
pub const SPIRV_EXEC_MODEL_FRAGMENT: u32 = 4;

/// SPIR-V `StorageClass` `UniformConstant` (`0`).
#[allow(dead_code)]
pub const SPIRV_STORAGE_UNIFORM_CONSTANT: u32 = 0;
/// SPIR-V `StorageClass` `Input` (`1`).
#[allow(dead_code)]
pub const SPIRV_STORAGE_INPUT: u32 = 1;
/// SPIR-V `StorageClass` `Uniform` (`2`).
#[allow(dead_code)]
pub const SPIRV_STORAGE_UNIFORM: u32 = 2;
/// SPIR-V `StorageClass` `Output` (`3`).
#[allow(dead_code)]
pub const SPIRV_STORAGE_OUTPUT: u32 = 3;
/// SPIR-V `StorageClass` `Function` (`7`).
#[allow(dead_code)]
pub const SPIRV_STORAGE_FUNCTION: u32 = 7;

/// SPIR-V `Decoration` `Location` (`30`).
#[allow(dead_code)]
pub const SPIRV_DECORATION_LOCATION: u32 = 30;
/// SPIR-V `Decoration` `Binding` (`33`).
#[allow(dead_code)]
pub const SPIRV_DECORATION_BINDING: u32 = 33;

// Core Khronos SPIR-V opcodes supported by the Q16.16 lowering compiler
#[allow(dead_code)]
pub const SPIRV_OP_NOP: u16 = 0;
#[allow(dead_code)]
pub const SPIRV_OP_NAME: u16 = 5;
#[allow(dead_code)]
pub const SPIRV_OP_MEMORY_MODEL: u16 = 14;
#[allow(dead_code)]
pub const SPIRV_OP_ENTRY_POINT: u16 = 15;
#[allow(dead_code)]
pub const SPIRV_OP_EXECUTION_MODE: u16 = 16;
#[allow(dead_code)]
pub const SPIRV_OP_CAPABILITY: u16 = 17;
#[allow(dead_code)]
pub const SPIRV_OP_TYPE_VOID: u16 = 19;
#[allow(dead_code)]
pub const SPIRV_OP_TYPE_INT: u16 = 21;
#[allow(dead_code)]
pub const SPIRV_OP_TYPE_FLOAT: u16 = 22;
#[allow(dead_code)]
pub const SPIRV_OP_TYPE_VECTOR: u16 = 23;
#[allow(dead_code)]
pub const SPIRV_OP_TYPE_POINTER: u16 = 32;
#[allow(dead_code)]
pub const SPIRV_OP_TYPE_FUNCTION: u16 = 33;
#[allow(dead_code)]
pub const SPIRV_OP_CONSTANT: u16 = 43;
#[allow(dead_code)]
pub const SPIRV_OP_CONSTANT_COMPOSITE: u16 = 44;
#[allow(dead_code)]
pub const SPIRV_OP_FUNCTION: u16 = 54;
#[allow(dead_code)]
pub const SPIRV_OP_FUNCTION_END: u16 = 56;
#[allow(dead_code)]
pub const SPIRV_OP_VARIABLE: u16 = 59;
#[allow(dead_code)]
pub const SPIRV_OP_LOAD: u16 = 61;
#[allow(dead_code)]
pub const SPIRV_OP_STORE: u16 = 62;
#[allow(dead_code)]
pub const SPIRV_OP_DECORATE: u16 = 71;
#[allow(dead_code)]
pub const SPIRV_OP_COMPOSITE_CONSTRUCT: u16 = 80;
#[allow(dead_code)]
pub const SPIRV_OP_COMPOSITE_EXTRACT: u16 = 81;
#[allow(dead_code)]
pub const SPIRV_OP_FADD: u16 = 129;
#[allow(dead_code)]
pub const SPIRV_OP_FSUB: u16 = 131;
#[allow(dead_code)]
pub const SPIRV_OP_FMUL: u16 = 133;
#[allow(dead_code)]
pub const SPIRV_OP_FDIV: u16 = 136;
#[allow(dead_code)]
pub const SPIRV_OP_VECTOR_TIMES_SCALAR: u16 = 142;
#[allow(dead_code)]
pub const SPIRV_OP_DOT: u16 = 148;
#[allow(dead_code)]
pub const SPIRV_OP_LABEL: u16 = 248;
#[allow(dead_code)]
pub const SPIRV_OP_RETURN: u16 = 253;

/// Packs a SPIR-V instruction header word (`(word_count << 16) | opcode`).
#[allow(dead_code)]
#[inline]
pub const fn spirv_word0(word_count: u16, opcode: u16) -> u32 {
    ((word_count as u32) << 16) | (opcode as u32)
}

/// Converts an IEEE-754 32-bit binary32 bit-pattern (`bits`) into signed Q16.16 fixed-point (`i32`)
/// using pure integer bit shifts and masks (zero hardware floating-point instructions).
///
/// Subnormals and NaN map to `0`; magnitudes overflowing signed Q16.16 saturate to
/// `i32::MAX` / `i32::MIN`.
#[allow(dead_code)]
#[inline]
pub const fn ieee754_bits_to_q16(bits: u32) -> i32 {
    let sign = (bits >> 31) != 0;
    let exp = ((bits >> 23) & 0xFF) as i32;
    let mant = (bits & 0x007F_FFFF) as u64;

    if exp == 0 {
        return 0;
    }
    if exp == 255 {
        if mant != 0 {
            return 0;
        }
        return if sign { i32::MIN } else { i32::MAX };
    }

    let e = exp - 127;
    if e > 15 {
        return if sign { i32::MIN } else { i32::MAX };
    }
    let sig24 = (1u64 << 23) | mant;
    let shift = e - 7;
    if shift >= 0 {
        let mag = sig24 << (shift as u32);
        if sign {
            if mag >= 0x8000_0000 {
                i32::MIN
            } else {
                -(mag as i32)
            }
        } else if mag >= 0x7FFF_FFFF {
            i32::MAX
        } else {
            mag as i32
        }
    } else {
        let rshift = (-shift) as u32;
        if rshift >= 25 {
            return 0;
        }
        let half = 1u64 << (rshift - 1);
        let mag = (sig24 + half) >> rshift;
        if mag == 0 {
            0
        } else if sign {
            -(mag as i32)
        } else {
            mag as i32
        }
    }
}

/// Pure-integer rounded Q16.16 fixed-point multiplication with `i32` saturation.
#[allow(dead_code)]
#[inline]
pub const fn q16_mul(a: i32, b: i32) -> i32 {
    let prod = (a as i64) * (b as i64);
    let shifted = if prod >= 0 {
        (prod + (Q16_HALF as i64)) >> Q16_SHIFT
    } else {
        -((-prod + (Q16_HALF as i64)) >> Q16_SHIFT)
    };
    if shifted > (i32::MAX as i64) {
        i32::MAX
    } else if shifted < (i32::MIN as i64) {
        i32::MIN
    } else {
        shifted as i32
    }
}

/// Zero-guarded pure-integer Q16.16 fixed-point division (`b == 0` saturates cleanly without trap).
#[allow(dead_code)]
#[inline]
pub const fn q16_div_guarded(a: i32, b: i32) -> i32 {
    if b == 0 {
        return if a == 0 {
            0
        } else if a > 0 {
            i32::MAX
        } else {
            i32::MIN
        };
    }
    let num = (a as i64) << Q16_SHIFT;
    let quot = num / (b as i64);
    if quot > (i32::MAX as i64) {
        i32::MAX
    } else if quot < (i32::MIN as i64) {
        i32::MIN
    } else {
        quot as i32
    }
}

/// 4-lane Q16.16 fixed-point SIMD-style vector register (`x, y, z, w` / `r, g, b, a`).
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Vec4Q16 {
    pub x: i32,
    pub y: i32,
    pub z: i32,
    pub w: i32,
}

#[allow(dead_code)]
impl Vec4Q16 {
    pub const ZERO: Self = Self {
        x: 0,
        y: 0,
        z: 0,
        w: 0,
    };

    #[inline]
    pub const fn new(x: i32, y: i32, z: i32, w: i32) -> Self {
        Self { x, y, z, w }
    }

    #[inline]
    pub const fn splat(v: i32) -> Self {
        Self {
            x: v,
            y: v,
            z: v,
            w: v,
        }
    }

    /// Unpacks `0xAARRGGBB` into normalized `[0, Q16_ONE]` `(r, g, b, a)` channels.
    #[inline]
    pub const fn from_argb8888(argb: u32) -> Self {
        let a = ((argb >> 24) & 0xFF) as i32;
        let r = ((argb >> 16) & 0xFF) as i32;
        let g = ((argb >> 8) & 0xFF) as i32;
        let b = (argb & 0xFF) as i32;
        Self {
            x: (r * Q16_ONE + 127) / 255,
            y: (g * Q16_ONE + 127) / 255,
            z: (b * Q16_ONE + 127) / 255,
            w: (a * Q16_ONE + 127) / 255,
        }
    }

    /// Clamps `(r, g, b, a)` to `[0, Q16_ONE]` and packs into `0xAARRGGBB`.
    #[inline]
    pub fn to_argb8888(self) -> u32 {
        let to_u8 = |v: i32| -> u32 {
            let clamped = v.clamp(0, Q16_ONE) as i64;
            (((clamped * 255 + (Q16_HALF as i64)) >> Q16_SHIFT).clamp(0, 255)) as u32
        };
        let r = to_u8(self.x);
        let g = to_u8(self.y);
        let b = to_u8(self.z);
        let a = to_u8(self.w);
        (a << 24) | (r << 16) | (g << 8) | b
    }

    #[inline]
    pub const fn component(self, idx: usize) -> i32 {
        match idx {
            0 => self.x,
            1 => self.y,
            2 => self.z,
            3 => self.w,
            _ => 0,
        }
    }

    #[inline]
    pub const fn add(self, rhs: Self) -> Self {
        Self {
            x: self.x.saturating_add(rhs.x),
            y: self.y.saturating_add(rhs.y),
            z: self.z.saturating_add(rhs.z),
            w: self.w.saturating_add(rhs.w),
        }
    }

    #[inline]
    pub const fn sub(self, rhs: Self) -> Self {
        Self {
            x: self.x.saturating_sub(rhs.x),
            y: self.y.saturating_sub(rhs.y),
            z: self.z.saturating_sub(rhs.z),
            w: self.w.saturating_sub(rhs.w),
        }
    }

    #[inline]
    pub const fn mul(self, rhs: Self) -> Self {
        Self {
            x: q16_mul(self.x, rhs.x),
            y: q16_mul(self.y, rhs.y),
            z: q16_mul(self.z, rhs.z),
            w: q16_mul(self.w, rhs.w),
        }
    }

    #[inline]
    pub const fn div_guarded(self, rhs: Self) -> Self {
        Self {
            x: q16_div_guarded(self.x, rhs.x),
            y: q16_div_guarded(self.y, rhs.y),
            z: q16_div_guarded(self.z, rhs.z),
            w: q16_div_guarded(self.w, rhs.w),
        }
    }

    #[inline]
    pub const fn scale(self, scalar_q16: i32) -> Self {
        Self {
            x: q16_mul(self.x, scalar_q16),
            y: q16_mul(self.y, scalar_q16),
            z: q16_mul(self.z, scalar_q16),
            w: q16_mul(self.w, scalar_q16),
        }
    }

    #[inline]
    pub const fn dot(self, rhs: Self, lanes: u8) -> i32 {
        let mut acc = (self.x as i64) * (rhs.x as i64);
        if lanes >= 2 {
            acc += (self.y as i64) * (rhs.y as i64);
        }
        if lanes >= 3 {
            acc += (self.z as i64) * (rhs.z as i64);
        }
        if lanes >= 4 {
            acc += (self.w as i64) * (rhs.w as i64);
        }
        let shifted = if acc >= 0 {
            (acc + (Q16_HALF as i64)) >> Q16_SHIFT
        } else {
            -((-acc + (Q16_HALF as i64)) >> Q16_SHIFT)
        };
        if shifted > (i32::MAX as i64) {
            i32::MAX
        } else if shifted < (i32::MIN as i64) {
            i32::MIN
        } else {
            shifted as i32
        }
    }
}

/// Validation failure reason reported by [`SpirvQ16Module::parse_and_lower`].
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SpirvValidateError {
    HeaderTooShort,
    InvalidMagic,
    UnsupportedVersion,
    InvalidBound,
    NonZeroSchema,
    InvalidWordCount,
    SsaIdOutOfBounds,
    DuplicateSsaId,
    UndefinedOperand,
    MalformedOperands,
    MalformedControlFlow,
    UnsupportedOpcode(u16),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SpirvSsaKind {
    Unset,
    TypeVoid,
    TypeInt,
    TypeScalarQ16,
    TypeVectorQ16(u8),
    TypePointer(u32),
    TypeFunction,
    Constant(u8),
    Variable { storage_class: u32, slot: u16 },
    Value(u8),
    Function,
    Label,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Q16IrOp {
    Load {
        dst: u16,
        storage_class: u32,
        slot: u16,
    },
    Store {
        storage_class: u32,
        slot: u16,
        src: u16,
    },
    CompositeConstruct {
        dst: u16,
        count: u8,
        srcs: [u16; 4],
        src_lanes: [u8; 4],
    },
    CompositeExtract {
        dst: u16,
        src: u16,
        index: u8,
    },
    Add {
        dst: u16,
        lhs: u16,
        rhs: u16,
    },
    Sub {
        dst: u16,
        lhs: u16,
        rhs: u16,
    },
    Mul {
        dst: u16,
        lhs: u16,
        rhs: u16,
    },
    DivGuarded {
        dst: u16,
        lhs: u16,
        rhs: u16,
    },
    VectorTimesScalar {
        dst: u16,
        vec_id: u16,
        scalar_id: u16,
    },
    Dot {
        dst: u16,
        lhs: u16,
        rhs: u16,
        lanes: u8,
    },
    Return,
}

/// Validated Khronos SPIR-V (`0x0723_0203`) shader module lowered to pure-integer Q16.16 SSA IR.
#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SpirvQ16Module {
    pub version: u32,
    pub generator: u32,
    pub bound: u32,
    pub execution_model: u32,
    pub entry_point_id: u32,
    const_regs: Vec<Vec4Q16>,
    ops: Vec<Q16IrOp>,
    local_count: usize,
}

impl SpirvQ16Module {
    #[inline]
    fn check_id(id: u32, bound: u32) -> Result<usize, SpirvValidateError> {
        if id == 0 || id >= bound {
            Err(SpirvValidateError::SsaIdOutOfBounds)
        } else {
            Ok(id as usize)
        }
    }

    #[inline]
    fn define_id(
        kinds: &mut [SpirvSsaKind],
        id: u32,
        bound: u32,
        kind: SpirvSsaKind,
    ) -> Result<usize, SpirvValidateError> {
        let idx = Self::check_id(id, bound)?;
        if kinds[idx] != SpirvSsaKind::Unset {
            return Err(SpirvValidateError::DuplicateSsaId);
        }
        kinds[idx] = kind;
        Ok(idx)
    }

    #[inline]
    fn value_lanes(kinds: &[SpirvSsaKind], idx: usize) -> Result<u8, SpirvValidateError> {
        match kinds[idx] {
            SpirvSsaKind::Constant(n) | SpirvSsaKind::Value(n) => Ok(n),
            _ => Err(SpirvValidateError::UndefinedOperand),
        }
    }

    #[inline]
    fn type_lanes(kinds: &[SpirvSsaKind], idx: usize) -> Result<u8, SpirvValidateError> {
        match kinds[idx] {
            SpirvSsaKind::TypeScalarQ16 | SpirvSsaKind::TypeInt => Ok(1),
            SpirvSsaKind::TypeVectorQ16(n) => Ok(n),
            _ => Err(SpirvValidateError::MalformedOperands),
        }
    }

    #[inline]
    fn word_has_nul_byte(w: u32) -> bool {
        (w & 0x0000_00FF) == 0
            || (w & 0x0000_FF00) == 0
            || (w & 0x00FF_0000) == 0
            || (w & 0xFF00_0000) == 0
    }

    /// Validates a Khronos SPIR-V binary word stream (`magic == 0x0723_0203`) and lowers all
    /// IEEE-754 32-bit constants and floating-point vector instructions into Q16.16 fixed-point IR.
    #[allow(dead_code)]
    pub fn parse_and_lower(words: &[u32]) -> Result<Self, SpirvValidateError> {
        if words.len() < SPIRV_HEADER_WORDS {
            return Err(SpirvValidateError::HeaderTooShort);
        }
        if words[0] != SPIRV_MAGIC {
            return Err(SpirvValidateError::InvalidMagic);
        }
        let version = words[1];
        if (version >> 16) != 1 {
            return Err(SpirvValidateError::UnsupportedVersion);
        }
        let generator = words[2];
        let bound = words[3];
        if bound < 2 || bound > SPIRV_MAX_BOUND {
            return Err(SpirvValidateError::InvalidBound);
        }
        if words[4] != 0 {
            return Err(SpirvValidateError::NonZeroSchema);
        }

        let cap = bound as usize;
        let mut kinds = vec![SpirvSsaKind::Unset; cap];
        let mut const_regs = vec![Vec4Q16::ZERO; cap];
        let mut decorated_slot: Vec<Option<u16>> = vec![None; cap];
        let mut ops: Vec<Q16IrOp> = Vec::new();
        let mut iface_ids: Vec<u32> = Vec::new();

        let mut has_entry = false;
        let mut execution_model = SPIRV_EXEC_MODEL_FRAGMENT;
        let mut entry_point_id = 0u32;
        let mut in_function = false;
        let mut saw_label = false;
        let mut saw_return = false;

        let mut next_input_slot = 0u16;
        let mut next_output_slot = 0u16;
        let mut next_uniform_slot = 0u16;
        let mut next_local_slot = 0u16;

        let mut pc = SPIRV_HEADER_WORDS;
        while pc < words.len() {
            let inst_word = words[pc];
            let word_count = (inst_word >> 16) as usize;
            let opcode = (inst_word & 0xFFFF) as u16;
            if word_count == 0 || pc + word_count > words.len() {
                return Err(SpirvValidateError::InvalidWordCount);
            }
            let w = &words[pc..pc + word_count];

            match opcode {
                SPIRV_OP_NOP => {
                    if word_count != 1 {
                        return Err(SpirvValidateError::MalformedOperands);
                    }
                }
                SPIRV_OP_NAME => {
                    if word_count < 3 {
                        return Err(SpirvValidateError::MalformedOperands);
                    }
                    let _ = Self::check_id(w[1], bound)?;
                }
                SPIRV_OP_CAPABILITY => {
                    if word_count != 2 {
                        return Err(SpirvValidateError::MalformedOperands);
                    }
                }
                SPIRV_OP_MEMORY_MODEL => {
                    if word_count != 3 {
                        return Err(SpirvValidateError::MalformedOperands);
                    }
                }
                SPIRV_OP_ENTRY_POINT => {
                    if word_count < 4 {
                        return Err(SpirvValidateError::MalformedOperands);
                    }
                    let model = w[1];
                    if model != SPIRV_EXEC_MODEL_VERTEX && model != SPIRV_EXEC_MODEL_FRAGMENT {
                        return Err(SpirvValidateError::MalformedOperands);
                    }
                    let _ = Self::check_id(w[2], bound)?;
                    let mut str_end = None;
                    for (offset, &sw) in w[3..].iter().enumerate() {
                        if Self::word_has_nul_byte(sw) {
                            str_end = Some(3 + offset + 1);
                            break;
                        }
                    }
                    let Some(iface_start) = str_end else {
                        return Err(SpirvValidateError::MalformedOperands);
                    };
                    for &iid in &w[iface_start..] {
                        let _ = Self::check_id(iid, bound)?;
                        iface_ids.push(iid);
                    }
                    has_entry = true;
                    execution_model = model;
                    entry_point_id = w[2];
                }
                SPIRV_OP_EXECUTION_MODE => {
                    if word_count < 3 {
                        return Err(SpirvValidateError::MalformedOperands);
                    }
                    let _ = Self::check_id(w[1], bound)?;
                }
                SPIRV_OP_DECORATE => {
                    if word_count < 3 {
                        return Err(SpirvValidateError::MalformedOperands);
                    }
                    let target_idx = Self::check_id(w[1], bound)?;
                    let dec = w[2];
                    if (dec == SPIRV_DECORATION_LOCATION || dec == SPIRV_DECORATION_BINDING)
                        && word_count >= 4
                    {
                        decorated_slot[target_idx] = Some((w[3].min(63)) as u16);
                    }
                }
                SPIRV_OP_TYPE_VOID => {
                    if word_count != 2 {
                        return Err(SpirvValidateError::MalformedOperands);
                    }
                    let _ = Self::define_id(&mut kinds, w[1], bound, SpirvSsaKind::TypeVoid)?;
                }
                SPIRV_OP_TYPE_INT => {
                    if word_count != 4 || (w[2] != 32 && w[2] != 16 && w[2] != 8) {
                        return Err(SpirvValidateError::MalformedOperands);
                    }
                    let _ = Self::define_id(&mut kinds, w[1], bound, SpirvSsaKind::TypeInt)?;
                }
                SPIRV_OP_TYPE_FLOAT => {
                    if word_count != 3 || w[2] != 32 {
                        return Err(SpirvValidateError::MalformedOperands);
                    }
                    let _ = Self::define_id(&mut kinds, w[1], bound, SpirvSsaKind::TypeScalarQ16)?;
                }
                SPIRV_OP_TYPE_VECTOR => {
                    if word_count != 4 {
                        return Err(SpirvValidateError::MalformedOperands);
                    }
                    let comp_idx = Self::check_id(w[2], bound)?;
                    if kinds[comp_idx] != SpirvSsaKind::TypeScalarQ16
                        && kinds[comp_idx] != SpirvSsaKind::TypeInt
                    {
                        return Err(SpirvValidateError::MalformedOperands);
                    }
                    let lanes = w[3];
                    if !(2..=4).contains(&lanes) {
                        return Err(SpirvValidateError::MalformedOperands);
                    }
                    let _ = Self::define_id(
                        &mut kinds,
                        w[1],
                        bound,
                        SpirvSsaKind::TypeVectorQ16(lanes as u8),
                    )?;
                }
                SPIRV_OP_TYPE_POINTER => {
                    if word_count != 4 {
                        return Err(SpirvValidateError::MalformedOperands);
                    }
                    let pointee_idx = Self::check_id(w[3], bound)?;
                    if kinds[pointee_idx] == SpirvSsaKind::Unset {
                        return Err(SpirvValidateError::UndefinedOperand);
                    }
                    let _ =
                        Self::define_id(&mut kinds, w[1], bound, SpirvSsaKind::TypePointer(w[2]))?;
                }
                SPIRV_OP_TYPE_FUNCTION => {
                    if word_count < 3 {
                        return Err(SpirvValidateError::MalformedOperands);
                    }
                    for &tid in &w[2..] {
                        let tidx = Self::check_id(tid, bound)?;
                        if kinds[tidx] == SpirvSsaKind::Unset {
                            return Err(SpirvValidateError::UndefinedOperand);
                        }
                    }
                    let _ = Self::define_id(&mut kinds, w[1], bound, SpirvSsaKind::TypeFunction)?;
                }
                SPIRV_OP_CONSTANT => {
                    if word_count != 4 {
                        return Err(SpirvValidateError::MalformedOperands);
                    }
                    let ty_idx = Self::check_id(w[1], bound)?;
                    let val_q16 = match kinds[ty_idx] {
                        SpirvSsaKind::TypeScalarQ16 => ieee754_bits_to_q16(w[3]),
                        SpirvSsaKind::TypeInt => w[3] as i32,
                        _ => return Err(SpirvValidateError::MalformedOperands),
                    };
                    let dst_idx =
                        Self::define_id(&mut kinds, w[2], bound, SpirvSsaKind::Constant(1))?;
                    const_regs[dst_idx] = Vec4Q16::new(val_q16, 0, 0, 0);
                }
                SPIRV_OP_CONSTANT_COMPOSITE => {
                    if !(4..=7).contains(&word_count) {
                        return Err(SpirvValidateError::MalformedOperands);
                    }
                    let ty_idx = Self::check_id(w[1], bound)?;
                    let lanes = Self::type_lanes(&kinds, ty_idx)?;
                    let elem_count = word_count - 3;
                    if elem_count != (lanes as usize) {
                        return Err(SpirvValidateError::MalformedOperands);
                    }
                    let mut elems = [0i32; 4];
                    for (k, &cid) in w[3..].iter().enumerate() {
                        let cidx = Self::check_id(cid, bound)?;
                        if !matches!(kinds[cidx], SpirvSsaKind::Constant(1)) {
                            return Err(SpirvValidateError::MalformedOperands);
                        }
                        elems[k] = const_regs[cidx].x;
                    }
                    let dst_idx =
                        Self::define_id(&mut kinds, w[2], bound, SpirvSsaKind::Constant(lanes))?;
                    const_regs[dst_idx] = Vec4Q16::new(elems[0], elems[1], elems[2], elems[3]);
                }
                SPIRV_OP_VARIABLE => {
                    if word_count != 4 && word_count != 5 {
                        return Err(SpirvValidateError::MalformedOperands);
                    }
                    let ty_idx = Self::check_id(w[1], bound)?;
                    if !matches!(
                        kinds[ty_idx],
                        SpirvSsaKind::TypePointer(_)
                            | SpirvSsaKind::TypeScalarQ16
                            | SpirvSsaKind::TypeVectorQ16(_)
                            | SpirvSsaKind::TypeInt
                    ) {
                        return Err(SpirvValidateError::MalformedOperands);
                    }
                    let var_idx = Self::check_id(w[2], bound)?;
                    let sc = w[3];
                    let slot = if let Some(explicit) = decorated_slot[var_idx] {
                        explicit
                    } else {
                        match sc {
                            SPIRV_STORAGE_INPUT => {
                                let s = next_input_slot;
                                next_input_slot = next_input_slot.saturating_add(1);
                                s
                            }
                            SPIRV_STORAGE_OUTPUT => {
                                let s = next_output_slot;
                                next_output_slot = next_output_slot.saturating_add(1);
                                s
                            }
                            SPIRV_STORAGE_UNIFORM_CONSTANT | SPIRV_STORAGE_UNIFORM => {
                                let s = next_uniform_slot;
                                next_uniform_slot = next_uniform_slot.saturating_add(1);
                                s
                            }
                            SPIRV_STORAGE_FUNCTION => {
                                let s = next_local_slot;
                                next_local_slot = next_local_slot.saturating_add(1);
                                s
                            }
                            _ => return Err(SpirvValidateError::MalformedOperands),
                        }
                    };
                    if sc == SPIRV_STORAGE_FUNCTION && (slot as usize) >= (next_local_slot as usize)
                    {
                        next_local_slot = slot.saturating_add(1);
                    }
                    let _ = Self::define_id(
                        &mut kinds,
                        w[2],
                        bound,
                        SpirvSsaKind::Variable {
                            storage_class: sc,
                            slot,
                        },
                    )?;
                }
                SPIRV_OP_FUNCTION => {
                    if word_count != 5 || in_function {
                        return Err(SpirvValidateError::MalformedControlFlow);
                    }
                    let ret_ty = Self::check_id(w[1], bound)?;
                    let fn_ty = Self::check_id(w[4], bound)?;
                    if kinds[ret_ty] != SpirvSsaKind::TypeVoid
                        || (kinds[fn_ty] != SpirvSsaKind::TypeFunction
                            && kinds[fn_ty] != SpirvSsaKind::TypeVoid)
                    {
                        return Err(SpirvValidateError::MalformedOperands);
                    }
                    let _ = Self::define_id(&mut kinds, w[2], bound, SpirvSsaKind::Function)?;
                    in_function = true;
                    saw_label = false;
                    saw_return = false;
                }
                SPIRV_OP_LABEL => {
                    if word_count != 2 || !in_function {
                        return Err(SpirvValidateError::MalformedControlFlow);
                    }
                    let _ = Self::define_id(&mut kinds, w[1], bound, SpirvSsaKind::Label)?;
                    saw_label = true;
                }
                SPIRV_OP_LOAD => {
                    if word_count < 4 || !in_function || !saw_label {
                        return Err(SpirvValidateError::MalformedControlFlow);
                    }
                    let ty_idx = Self::check_id(w[1], bound)?;
                    let lanes = Self::type_lanes(&kinds, ty_idx)?;
                    let ptr_idx = Self::check_id(w[3], bound)?;
                    let SpirvSsaKind::Variable {
                        storage_class,
                        slot,
                    } = kinds[ptr_idx]
                    else {
                        return Err(SpirvValidateError::MalformedOperands);
                    };
                    let dst_idx =
                        Self::define_id(&mut kinds, w[2], bound, SpirvSsaKind::Value(lanes))?;
                    ops.push(Q16IrOp::Load {
                        dst: dst_idx as u16,
                        storage_class,
                        slot,
                    });
                }
                SPIRV_OP_STORE => {
                    if word_count < 3 || !in_function || !saw_label {
                        return Err(SpirvValidateError::MalformedControlFlow);
                    }
                    let ptr_idx = Self::check_id(w[1], bound)?;
                    let src_idx = Self::check_id(w[2], bound)?;
                    let _ = Self::value_lanes(&kinds, src_idx)?;
                    let SpirvSsaKind::Variable {
                        storage_class,
                        slot,
                    } = kinds[ptr_idx]
                    else {
                        return Err(SpirvValidateError::MalformedOperands);
                    };
                    ops.push(Q16IrOp::Store {
                        storage_class,
                        slot,
                        src: src_idx as u16,
                    });
                }
                SPIRV_OP_COMPOSITE_CONSTRUCT => {
                    if !(4..=7).contains(&word_count) || !in_function || !saw_label {
                        return Err(SpirvValidateError::MalformedControlFlow);
                    }
                    let ty_idx = Self::check_id(w[1], bound)?;
                    let target_lanes = Self::type_lanes(&kinds, ty_idx)?;
                    let mut srcs = [0u16; 4];
                    let mut src_lanes = [0u8; 4];
                    let mut total_lanes = 0u8;
                    for (k, &sid) in w[3..].iter().enumerate() {
                        let sidx = Self::check_id(sid, bound)?;
                        let sl = Self::value_lanes(&kinds, sidx)?;
                        srcs[k] = sidx as u16;
                        src_lanes[k] = sl;
                        total_lanes = total_lanes.saturating_add(sl);
                    }
                    if total_lanes != target_lanes {
                        return Err(SpirvValidateError::MalformedOperands);
                    }
                    let dst_idx = Self::define_id(
                        &mut kinds,
                        w[2],
                        bound,
                        SpirvSsaKind::Value(target_lanes),
                    )?;
                    ops.push(Q16IrOp::CompositeConstruct {
                        dst: dst_idx as u16,
                        count: (word_count - 3) as u8,
                        srcs,
                        src_lanes,
                    });
                }
                SPIRV_OP_COMPOSITE_EXTRACT => {
                    if word_count != 5 || !in_function || !saw_label {
                        return Err(SpirvValidateError::MalformedControlFlow);
                    }
                    let ty_idx = Self::check_id(w[1], bound)?;
                    if Self::type_lanes(&kinds, ty_idx)? != 1 {
                        return Err(SpirvValidateError::MalformedOperands);
                    }
                    let src_idx = Self::check_id(w[3], bound)?;
                    let vec_lanes = Self::value_lanes(&kinds, src_idx)?;
                    let comp_idx = w[4];
                    if comp_idx >= (vec_lanes as u32) || comp_idx >= 4 {
                        return Err(SpirvValidateError::MalformedOperands);
                    }
                    let dst_idx = Self::define_id(&mut kinds, w[2], bound, SpirvSsaKind::Value(1))?;
                    ops.push(Q16IrOp::CompositeExtract {
                        dst: dst_idx as u16,
                        src: src_idx as u16,
                        index: comp_idx as u8,
                    });
                }
                SPIRV_OP_FADD | SPIRV_OP_FSUB | SPIRV_OP_FMUL | SPIRV_OP_FDIV => {
                    if word_count != 5 || !in_function || !saw_label {
                        return Err(SpirvValidateError::MalformedControlFlow);
                    }
                    let ty_idx = Self::check_id(w[1], bound)?;
                    let lanes = Self::type_lanes(&kinds, ty_idx)?;
                    let lhs_idx = Self::check_id(w[3], bound)?;
                    let rhs_idx = Self::check_id(w[4], bound)?;
                    if Self::value_lanes(&kinds, lhs_idx)? != lanes
                        || Self::value_lanes(&kinds, rhs_idx)? != lanes
                    {
                        return Err(SpirvValidateError::MalformedOperands);
                    }
                    let dst_idx =
                        Self::define_id(&mut kinds, w[2], bound, SpirvSsaKind::Value(lanes))?;
                    let ir = match opcode {
                        SPIRV_OP_FADD => Q16IrOp::Add {
                            dst: dst_idx as u16,
                            lhs: lhs_idx as u16,
                            rhs: rhs_idx as u16,
                        },
                        SPIRV_OP_FSUB => Q16IrOp::Sub {
                            dst: dst_idx as u16,
                            lhs: lhs_idx as u16,
                            rhs: rhs_idx as u16,
                        },
                        SPIRV_OP_FMUL => Q16IrOp::Mul {
                            dst: dst_idx as u16,
                            lhs: lhs_idx as u16,
                            rhs: rhs_idx as u16,
                        },
                        _ => Q16IrOp::DivGuarded {
                            dst: dst_idx as u16,
                            lhs: lhs_idx as u16,
                            rhs: rhs_idx as u16,
                        },
                    };
                    ops.push(ir);
                }
                SPIRV_OP_VECTOR_TIMES_SCALAR => {
                    if word_count != 5 || !in_function || !saw_label {
                        return Err(SpirvValidateError::MalformedControlFlow);
                    }
                    let ty_idx = Self::check_id(w[1], bound)?;
                    let lanes = Self::type_lanes(&kinds, ty_idx)?;
                    let vec_idx = Self::check_id(w[3], bound)?;
                    let sc_idx = Self::check_id(w[4], bound)?;
                    if lanes < 2
                        || Self::value_lanes(&kinds, vec_idx)? != lanes
                        || Self::value_lanes(&kinds, sc_idx)? != 1
                    {
                        return Err(SpirvValidateError::MalformedOperands);
                    }
                    let dst_idx =
                        Self::define_id(&mut kinds, w[2], bound, SpirvSsaKind::Value(lanes))?;
                    ops.push(Q16IrOp::VectorTimesScalar {
                        dst: dst_idx as u16,
                        vec_id: vec_idx as u16,
                        scalar_id: sc_idx as u16,
                    });
                }
                SPIRV_OP_DOT => {
                    if word_count != 5 || !in_function || !saw_label {
                        return Err(SpirvValidateError::MalformedControlFlow);
                    }
                    let ty_idx = Self::check_id(w[1], bound)?;
                    if Self::type_lanes(&kinds, ty_idx)? != 1 {
                        return Err(SpirvValidateError::MalformedOperands);
                    }
                    let lhs_idx = Self::check_id(w[3], bound)?;
                    let rhs_idx = Self::check_id(w[4], bound)?;
                    let vlanes = Self::value_lanes(&kinds, lhs_idx)?;
                    if vlanes < 2 || Self::value_lanes(&kinds, rhs_idx)? != vlanes {
                        return Err(SpirvValidateError::MalformedOperands);
                    }
                    let dst_idx = Self::define_id(&mut kinds, w[2], bound, SpirvSsaKind::Value(1))?;
                    ops.push(Q16IrOp::Dot {
                        dst: dst_idx as u16,
                        lhs: lhs_idx as u16,
                        rhs: rhs_idx as u16,
                        lanes: vlanes,
                    });
                }
                SPIRV_OP_RETURN => {
                    if word_count != 1 || !in_function || !saw_label {
                        return Err(SpirvValidateError::MalformedControlFlow);
                    }
                    saw_return = true;
                    ops.push(Q16IrOp::Return);
                }
                SPIRV_OP_FUNCTION_END => {
                    if word_count != 1 || !in_function || !saw_return {
                        return Err(SpirvValidateError::MalformedControlFlow);
                    }
                    in_function = false;
                }
                other => return Err(SpirvValidateError::UnsupportedOpcode(other)),
            }

            pc += word_count;
        }

        if !has_entry || in_function || kinds[entry_point_id as usize] != SpirvSsaKind::Function {
            return Err(SpirvValidateError::MalformedControlFlow);
        }
        for iid in iface_ids {
            if !matches!(kinds[iid as usize], SpirvSsaKind::Variable { .. }) {
                return Err(SpirvValidateError::UndefinedOperand);
            }
        }

        Ok(Self {
            version,
            generator,
            bound,
            execution_model,
            entry_point_id,
            const_regs,
            ops,
            local_count: next_local_slot as usize,
        })
    }

    /// Number of lowered Q16.16 SSA instructions in the entry block.
    #[allow(dead_code)]
    pub fn instruction_count(&self) -> usize {
        self.ops.len()
    }

    /// Executes the lowered Q16.16 SSA shader program using caller-supplied scratch slices
    /// (zero heap allocations during per-pixel tile rasterization).
    #[allow(dead_code)]
    pub fn execute_with_scratch(
        &self,
        uniforms: &[Vec4Q16],
        inputs: &[Vec4Q16],
        outputs: &mut [Vec4Q16],
        scratch_regs: &mut [Vec4Q16],
        scratch_locals: &mut [Vec4Q16],
    ) -> bool {
        let cap = self.const_regs.len();
        if scratch_regs.len() < cap || scratch_locals.len() < self.local_count {
            return false;
        }
        scratch_regs[..cap].copy_from_slice(&self.const_regs);
        for loc in scratch_locals.iter_mut().take(self.local_count) {
            *loc = Vec4Q16::ZERO;
        }

        for &op in &self.ops {
            match op {
                Q16IrOp::Load {
                    dst,
                    storage_class,
                    slot,
                } => {
                    let s = slot as usize;
                    let val = match storage_class {
                        SPIRV_STORAGE_INPUT => inputs.get(s).copied().unwrap_or(Vec4Q16::ZERO),
                        SPIRV_STORAGE_UNIFORM_CONSTANT | SPIRV_STORAGE_UNIFORM => {
                            uniforms.get(s).copied().unwrap_or(Vec4Q16::ZERO)
                        }
                        SPIRV_STORAGE_OUTPUT => outputs.get(s).copied().unwrap_or(Vec4Q16::ZERO),
                        SPIRV_STORAGE_FUNCTION => {
                            scratch_locals.get(s).copied().unwrap_or(Vec4Q16::ZERO)
                        }
                        _ => Vec4Q16::ZERO,
                    };
                    scratch_regs[dst as usize] = val;
                }
                Q16IrOp::Store {
                    storage_class,
                    slot,
                    src,
                } => {
                    let s = slot as usize;
                    let val = scratch_regs[src as usize];
                    match storage_class {
                        SPIRV_STORAGE_OUTPUT => {
                            if let Some(out_slot) = outputs.get_mut(s) {
                                *out_slot = val;
                            }
                        }
                        SPIRV_STORAGE_FUNCTION => {
                            if let Some(loc_slot) = scratch_locals.get_mut(s) {
                                *loc_slot = val;
                            }
                        }
                        _ => {}
                    }
                }
                Q16IrOp::CompositeConstruct {
                    dst,
                    count,
                    srcs,
                    src_lanes,
                } => {
                    let mut packed = [0i32; 4];
                    let mut cursor = 0usize;
                    for k in 0..(count as usize) {
                        let v = scratch_regs[srcs[k] as usize];
                        let n = src_lanes[k] as usize;
                        for lane in 0..n {
                            if cursor < 4 {
                                packed[cursor] = v.component(lane);
                                cursor += 1;
                            }
                        }
                    }
                    scratch_regs[dst as usize] =
                        Vec4Q16::new(packed[0], packed[1], packed[2], packed[3]);
                }
                Q16IrOp::CompositeExtract { dst, src, index } => {
                    let c = scratch_regs[src as usize].component(index as usize);
                    scratch_regs[dst as usize] = Vec4Q16::new(c, 0, 0, 0);
                }
                Q16IrOp::Add { dst, lhs, rhs } => {
                    scratch_regs[dst as usize] =
                        scratch_regs[lhs as usize].add(scratch_regs[rhs as usize]);
                }
                Q16IrOp::Sub { dst, lhs, rhs } => {
                    scratch_regs[dst as usize] =
                        scratch_regs[lhs as usize].sub(scratch_regs[rhs as usize]);
                }
                Q16IrOp::Mul { dst, lhs, rhs } => {
                    scratch_regs[dst as usize] =
                        scratch_regs[lhs as usize].mul(scratch_regs[rhs as usize]);
                }
                Q16IrOp::DivGuarded { dst, lhs, rhs } => {
                    scratch_regs[dst as usize] =
                        scratch_regs[lhs as usize].div_guarded(scratch_regs[rhs as usize]);
                }
                Q16IrOp::VectorTimesScalar {
                    dst,
                    vec_id,
                    scalar_id,
                } => {
                    let sc = scratch_regs[scalar_id as usize].x;
                    scratch_regs[dst as usize] = scratch_regs[vec_id as usize].scale(sc);
                }
                Q16IrOp::Dot {
                    dst,
                    lhs,
                    rhs,
                    lanes,
                } => {
                    let d = scratch_regs[lhs as usize].dot(scratch_regs[rhs as usize], lanes);
                    scratch_regs[dst as usize] = Vec4Q16::new(d, 0, 0, 0);
                }
                Q16IrOp::Return => return true,
            }
        }
        true
    }

    /// Executes the lowered Q16.16 SSA shader program across `uniforms`, `inputs`, and `outputs`.
    #[allow(dead_code)]
    pub fn execute(
        &self,
        uniforms: &[Vec4Q16],
        inputs: &[Vec4Q16],
        outputs: &mut [Vec4Q16],
    ) -> bool {
        let mut regs = vec![Vec4Q16::ZERO; self.const_regs.len()];
        let mut locals = vec![Vec4Q16::ZERO; self.local_count];
        self.execute_with_scratch(uniforms, inputs, outputs, &mut regs, &mut locals)
    }
}

/// Constructs a valid Khronos SPIR-V (`0x0723_0203`) Fragment shader binary computing
/// `out_color = base_color * scalar + bias` via `OpVectorTimesScalar` (`142`) and `OpFAdd` (`129`),
/// with IEEE-754 binary32 constants `scalar = 0.75` (`0x3F40_0000`) and
/// `bias = vec4(0.125, 0.125, 0.25, 0.25)` (`0x3E00_0000`, `0x3E80_0000`).
#[allow(dead_code)]
pub fn build_demo_spirv_fragment_shader() -> Vec<u32> {
    vec![
        // 5-word SPIR-V header: magic, v1.0, WMOS v82 generator, bound=18, schema=0
        SPIRV_MAGIC,
        0x0001_0000,
        0x574D_0082,
        18,
        0,
        // OpCapability Shader(1)
        spirv_word0(2, SPIRV_OP_CAPABILITY),
        1,
        // OpMemoryModel Logical(0) GLSL450(1)
        spirv_word0(3, SPIRV_OP_MEMORY_MODEL),
        0,
        1,
        // OpEntryPoint Fragment(4) %13 "main\0" %7 %8
        spirv_word0(7, SPIRV_OP_ENTRY_POINT),
        SPIRV_EXEC_MODEL_FRAGMENT,
        13,
        0x6E69_616D,
        0x0000_0000,
        7,
        8,
        // OpExecutionMode %13 OriginUpperLeft(7)
        spirv_word0(3, SPIRV_OP_EXECUTION_MODE),
        13,
        7,
        // OpDecorate %7 Location 0; OpDecorate %8 Location 0
        spirv_word0(4, SPIRV_OP_DECORATE),
        7,
        SPIRV_DECORATION_LOCATION,
        0,
        spirv_word0(4, SPIRV_OP_DECORATE),
        8,
        SPIRV_DECORATION_LOCATION,
        0,
        // Types: %1=void, %2=fn()->void, %3=scalar32, %4=vec4, %5=ptr_in_vec4, %6=ptr_out_vec4
        spirv_word0(2, SPIRV_OP_TYPE_VOID),
        1,
        spirv_word0(3, SPIRV_OP_TYPE_FUNCTION),
        2,
        1,
        spirv_word0(3, SPIRV_OP_TYPE_FLOAT),
        3,
        32,
        spirv_word0(4, SPIRV_OP_TYPE_VECTOR),
        4,
        3,
        4,
        spirv_word0(4, SPIRV_OP_TYPE_POINTER),
        5,
        SPIRV_STORAGE_INPUT,
        4,
        spirv_word0(4, SPIRV_OP_TYPE_POINTER),
        6,
        SPIRV_STORAGE_OUTPUT,
        4,
        // Interface variables: %7=in_base_color, %8=out_color
        spirv_word0(4, SPIRV_OP_VARIABLE),
        5,
        7,
        SPIRV_STORAGE_INPUT,
        spirv_word0(4, SPIRV_OP_VARIABLE),
        6,
        8,
        SPIRV_STORAGE_OUTPUT,
        // IEEE-754 constants: %9=0.75, %10=0.125, %11=0.25, %12=vec4(0.125, 0.125, 0.25, 0.25)
        spirv_word0(4, SPIRV_OP_CONSTANT),
        3,
        9,
        0x3F40_0000,
        spirv_word0(4, SPIRV_OP_CONSTANT),
        3,
        10,
        0x3E00_0000,
        spirv_word0(4, SPIRV_OP_CONSTANT),
        3,
        11,
        0x3E80_0000,
        spirv_word0(7, SPIRV_OP_CONSTANT_COMPOSITE),
        4,
        12,
        10,
        10,
        11,
        11,
        // Entry function %13
        spirv_word0(5, SPIRV_OP_FUNCTION),
        1,
        13,
        0,
        2,
        spirv_word0(2, SPIRV_OP_LABEL),
        14,
        // %15 = OpLoad %4 %7
        spirv_word0(4, SPIRV_OP_LOAD),
        4,
        15,
        7,
        // %16 = OpVectorTimesScalar %4 %15 %9
        spirv_word0(5, SPIRV_OP_VECTOR_TIMES_SCALAR),
        4,
        16,
        15,
        9,
        // %17 = OpFAdd %4 %16 %12
        spirv_word0(5, SPIRV_OP_FADD),
        4,
        17,
        16,
        12,
        // OpStore %8 %17; OpReturn; OpFunctionEnd
        spirv_word0(3, SPIRV_OP_STORE),
        8,
        17,
        spirv_word0(1, SPIRV_OP_RETURN),
        spirv_word0(1, SPIRV_OP_FUNCTION_END),
    ]
}

/// Constructs a Khronos SPIR-V (`0x0723_0203`) Liquid Glass frosted-tint Fragment shader exercising
/// `OpCompositeExtract`, `OpFSub`, `OpFMul`, zero-guarded `OpFDiv`, `OpVectorTimesScalar`,
/// `OpFAdd`, and `OpCompositeConstruct`.
///
/// Inputs: `Location 0` = sampled background RGBA, `Location 1` = `(rim_glow.rgb, sdf_cov)`.
/// Uniforms: `Binding 0` = frosted tint RGBA, `Binding 1` = `(bg_atten, tint_gain, norm_div, one)`.
#[allow(dead_code)]
pub fn build_liquid_glass_spirv_fragment_shader() -> Vec<u32> {
    vec![
        SPIRV_MAGIC,
        0x0001_0000,
        0x574D_0082,
        32,
        0,
        spirv_word0(2, SPIRV_OP_CAPABILITY),
        1,
        spirv_word0(3, SPIRV_OP_MEMORY_MODEL),
        0,
        1,
        // OpEntryPoint Fragment(4) %15 "main\0" %9 %10 %11
        spirv_word0(8, SPIRV_OP_ENTRY_POINT),
        SPIRV_EXEC_MODEL_FRAGMENT,
        15,
        0x6E69_616D,
        0x0000_0000,
        9,
        10,
        11,
        spirv_word0(3, SPIRV_OP_EXECUTION_MODE),
        15,
        7,
        spirv_word0(4, SPIRV_OP_DECORATE),
        9,
        SPIRV_DECORATION_LOCATION,
        0,
        spirv_word0(4, SPIRV_OP_DECORATE),
        10,
        SPIRV_DECORATION_LOCATION,
        1,
        spirv_word0(4, SPIRV_OP_DECORATE),
        11,
        SPIRV_DECORATION_LOCATION,
        0,
        spirv_word0(4, SPIRV_OP_DECORATE),
        12,
        SPIRV_DECORATION_BINDING,
        0,
        spirv_word0(4, SPIRV_OP_DECORATE),
        13,
        SPIRV_DECORATION_BINDING,
        1,
        // %1=void, %2=fn, %3=scalar32, %4=vec4, %5=int32, %6=ptr_in, %7=ptr_out, %8=ptr_uni
        spirv_word0(2, SPIRV_OP_TYPE_VOID),
        1,
        spirv_word0(3, SPIRV_OP_TYPE_FUNCTION),
        2,
        1,
        spirv_word0(3, SPIRV_OP_TYPE_FLOAT),
        3,
        32,
        spirv_word0(4, SPIRV_OP_TYPE_VECTOR),
        4,
        3,
        4,
        spirv_word0(4, SPIRV_OP_TYPE_INT),
        5,
        32,
        1,
        spirv_word0(4, SPIRV_OP_TYPE_POINTER),
        6,
        SPIRV_STORAGE_INPUT,
        4,
        spirv_word0(4, SPIRV_OP_TYPE_POINTER),
        7,
        SPIRV_STORAGE_OUTPUT,
        4,
        spirv_word0(4, SPIRV_OP_TYPE_POINTER),
        8,
        SPIRV_STORAGE_UNIFORM_CONSTANT,
        4,
        // %9=in_bg, %10=in_rim_cov, %11=out_color, %12=u_tint, %13=u_params, %14=const_zero(0.0)
        spirv_word0(4, SPIRV_OP_VARIABLE),
        6,
        9,
        SPIRV_STORAGE_INPUT,
        spirv_word0(4, SPIRV_OP_VARIABLE),
        6,
        10,
        SPIRV_STORAGE_INPUT,
        spirv_word0(4, SPIRV_OP_VARIABLE),
        7,
        11,
        SPIRV_STORAGE_OUTPUT,
        spirv_word0(4, SPIRV_OP_VARIABLE),
        8,
        12,
        SPIRV_STORAGE_UNIFORM_CONSTANT,
        spirv_word0(4, SPIRV_OP_VARIABLE),
        8,
        13,
        SPIRV_STORAGE_UNIFORM_CONSTANT,
        spirv_word0(4, SPIRV_OP_CONSTANT),
        3,
        14,
        0x0000_0000,
        // Function %15
        spirv_word0(5, SPIRV_OP_FUNCTION),
        1,
        15,
        0,
        2,
        spirv_word0(2, SPIRV_OP_LABEL),
        16,
        spirv_word0(4, SPIRV_OP_LOAD),
        4,
        17,
        9, // bg
        spirv_word0(4, SPIRV_OP_LOAD),
        4,
        18,
        10, // rim_cov
        spirv_word0(4, SPIRV_OP_LOAD),
        4,
        19,
        12, // tint
        spirv_word0(4, SPIRV_OP_LOAD),
        4,
        20,
        13, // params (atten, tint_gain, div_norm, one)
        spirv_word0(5, SPIRV_OP_COMPOSITE_EXTRACT),
        3,
        21,
        20,
        0, // atten
        spirv_word0(5, SPIRV_OP_COMPOSITE_EXTRACT),
        3,
        22,
        20,
        1, // tint_gain
        spirv_word0(5, SPIRV_OP_COMPOSITE_EXTRACT),
        3,
        23,
        20,
        2, // div_norm
        // %24 = zero-guarded OpFDiv(tint_gain, div_norm)
        spirv_word0(5, SPIRV_OP_FDIV),
        3,
        24,
        22,
        23,
        // %25 = OpFSub(atten, 0.0)
        spirv_word0(5, SPIRV_OP_FSUB),
        3,
        25,
        21,
        14,
        // %26 = bg * atten; %27 = tint * tint_gain; %28 = OpFMul(rim_cov, tint)
        spirv_word0(5, SPIRV_OP_VECTOR_TIMES_SCALAR),
        4,
        26,
        17,
        25,
        spirv_word0(5, SPIRV_OP_VECTOR_TIMES_SCALAR),
        4,
        27,
        19,
        22,
        spirv_word0(5, SPIRV_OP_FMUL),
        4,
        28,
        18,
        19,
        // %29 = %26 + %27; %30 = %29 + %28; %31 = OpCompositeConstruct(atten, tint_gain, %24, %25)
        spirv_word0(5, SPIRV_OP_FADD),
        4,
        29,
        26,
        27,
        spirv_word0(5, SPIRV_OP_FADD),
        4,
        30,
        29,
        28,
        spirv_word0(7, SPIRV_OP_COMPOSITE_CONSTRUCT),
        4,
        31,
        21,
        22,
        24,
        25,
        spirv_word0(3, SPIRV_OP_STORE),
        11,
        30,
        spirv_word0(1, SPIRV_OP_RETURN),
        spirv_word0(1, SPIRV_OP_FUNCTION_END),
    ]
}

/// Constructs a Khronos SPIR-V (`0x0723_0203`) Vertex shader (`ExecutionModel = 0`) computing
/// Lambertian directional lighting `out_lit = albedo * dot(normal, light_dir) + ambient`
/// via `OpDot` (`148`), `OpVectorTimesScalar` (`142`), and `OpFAdd` (`129`).
#[allow(dead_code)]
pub fn build_lit_vertex_spirv_shader() -> Vec<u32> {
    vec![
        SPIRV_MAGIC,
        0x0001_0000,
        0x574D_0082,
        22,
        0,
        spirv_word0(2, SPIRV_OP_CAPABILITY),
        1,
        spirv_word0(3, SPIRV_OP_MEMORY_MODEL),
        0,
        1,
        // OpEntryPoint Vertex(0) %13 "main\0" %8 %9 %10
        spirv_word0(8, SPIRV_OP_ENTRY_POINT),
        SPIRV_EXEC_MODEL_VERTEX,
        13,
        0x6E69_616D,
        0x0000_0000,
        8,
        9,
        10,
        spirv_word0(4, SPIRV_OP_DECORATE),
        8,
        SPIRV_DECORATION_LOCATION,
        0,
        spirv_word0(4, SPIRV_OP_DECORATE),
        9,
        SPIRV_DECORATION_LOCATION,
        1,
        spirv_word0(4, SPIRV_OP_DECORATE),
        10,
        SPIRV_DECORATION_LOCATION,
        0,
        spirv_word0(4, SPIRV_OP_DECORATE),
        11,
        SPIRV_DECORATION_BINDING,
        0,
        spirv_word0(4, SPIRV_OP_DECORATE),
        12,
        SPIRV_DECORATION_BINDING,
        1,
        spirv_word0(2, SPIRV_OP_TYPE_VOID),
        1,
        spirv_word0(3, SPIRV_OP_TYPE_FUNCTION),
        2,
        1,
        spirv_word0(3, SPIRV_OP_TYPE_FLOAT),
        3,
        32,
        spirv_word0(4, SPIRV_OP_TYPE_VECTOR),
        4,
        3,
        4,
        spirv_word0(4, SPIRV_OP_TYPE_POINTER),
        5,
        SPIRV_STORAGE_INPUT,
        4,
        spirv_word0(4, SPIRV_OP_TYPE_POINTER),
        6,
        SPIRV_STORAGE_OUTPUT,
        4,
        spirv_word0(4, SPIRV_OP_TYPE_POINTER),
        7,
        SPIRV_STORAGE_UNIFORM_CONSTANT,
        4,
        spirv_word0(4, SPIRV_OP_VARIABLE),
        5,
        8,
        SPIRV_STORAGE_INPUT,
        spirv_word0(4, SPIRV_OP_VARIABLE),
        5,
        9,
        SPIRV_STORAGE_INPUT,
        spirv_word0(4, SPIRV_OP_VARIABLE),
        6,
        10,
        SPIRV_STORAGE_OUTPUT,
        spirv_word0(4, SPIRV_OP_VARIABLE),
        7,
        11,
        SPIRV_STORAGE_UNIFORM_CONSTANT,
        spirv_word0(4, SPIRV_OP_VARIABLE),
        7,
        12,
        SPIRV_STORAGE_UNIFORM_CONSTANT,
        spirv_word0(5, SPIRV_OP_FUNCTION),
        1,
        13,
        0,
        2,
        spirv_word0(2, SPIRV_OP_LABEL),
        14,
        spirv_word0(4, SPIRV_OP_LOAD),
        4,
        15,
        8, // normal
        spirv_word0(4, SPIRV_OP_LOAD),
        4,
        16,
        9, // albedo
        spirv_word0(4, SPIRV_OP_LOAD),
        4,
        17,
        11, // light_dir
        spirv_word0(4, SPIRV_OP_LOAD),
        4,
        18,
        12, // ambient
        spirv_word0(5, SPIRV_OP_DOT),
        3,
        19,
        15,
        17,
        spirv_word0(5, SPIRV_OP_VECTOR_TIMES_SCALAR),
        4,
        20,
        16,
        19,
        spirv_word0(5, SPIRV_OP_FADD),
        4,
        21,
        20,
        18,
        spirv_word0(3, SPIRV_OP_STORE),
        10,
        21,
        spirv_word0(1, SPIRV_OP_RETURN),
        spirv_word0(1, SPIRV_OP_FUNCTION_END),
    ]
}

#[inline]
const fn isqrt_u64(mut n: u64) -> u64 {
    if n < 2 {
        return n;
    }
    let mut res = 0u64;
    let mut bit = 1u64 << 62;
    while bit > n {
        bit >>= 2;
    }
    while bit != 0 {
        if n >= res + bit {
            n -= res + bit;
            res = (res >> 1) + bit;
        } else {
            res >>= 1;
        }
        bit >>= 2;
    }
    res
}

/// Evaluates the signed distance field (`SDF`) in Q16.16 pixel units from pixel center
/// `(px, py)` to rounded rectangle `rect` with corner radius `radius_px`.
///
/// Negative values lie strictly inside the rounded rectangle; `[-Q16_ONE, 0]` spans the 1px
/// specular glass rim; `(0, Q16_ONE)` spans the 1px anti-aliased outer edge.
#[allow(dead_code)]
pub fn rounded_rect_sdf_q16(px: i32, py: i32, rect: Rect, radius_px: i32) -> i32 {
    if rect.w <= 0 || rect.h <= 0 {
        return Q16_ONE * 1024;
    }
    let hx = (rect.w as i64) << (Q16_SHIFT - 1);
    let hy = (rect.h as i64) << (Q16_SHIFT - 1);
    let cx = ((rect.x as i64) << Q16_SHIFT) + hx;
    let cy = ((rect.y as i64) << Q16_SHIFT) + hy;
    let sx = ((px as i64) << Q16_SHIFT) + (Q16_HALF as i64);
    let sy = ((py as i64) << Q16_SHIFT) + (Q16_HALF as i64);

    let r = ((radius_px.max(0) as i64) << Q16_SHIFT).min(hx).min(hy);
    let dx = (sx - cx).abs() - (hx - r);
    let dy = (sy - cy).abs() - (hy - r);

    let qx = dx.max(0) as u64;
    let qy = dy.max(0) as u64;
    let sq = qx.saturating_mul(qx).saturating_add(qy.saturating_mul(qy));
    let outside = isqrt_u64(sq) as i64;
    let inside = dx.max(dy).min(0);
    let sdf = outside + inside - r;
    sdf.clamp(i32::MIN as i64, i32::MAX as i64) as i32
}

/// Hardware 3D command ring family selected by [`Gpu3dTileCompositor`].
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Gpu3dRingBackend {
    IntelXeRcs,
    AmdRdnaPm4,
}

/// Pure-integer Q16.16 3D vertex carrying screen-space `(x_q16, y_q16, z_q16)`, surface normal,
/// and base material albedo.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Vertex3dQ16 {
    pub x_q16: i32,
    pub y_q16: i32,
    pub z_q16: i32,
    pub normal: Vec4Q16,
    pub albedo: Vec4Q16,
}

#[allow(dead_code)]
impl Vertex3dQ16 {
    pub const fn new_px(x_px: i32, y_px: i32, z_q16: i32, normal: Vec4Q16, albedo: Vec4Q16) -> Self {
        Self {
            x_q16: x_px << Q16_SHIFT,
            y_q16: y_px << Q16_SHIFT,
            z_q16,
            normal,
            albedo,
        }
    }
}

#[derive(Clone, Copy, Debug)]
enum QueuedTileDraw {
    LiquidGlass {
        rect: Rect,
        corner_radius_px: i32,
        tint: Vec4Q16,
        opacity_q16: i32,
    },
    LitTriangle {
        v: [Vertex3dQ16; 3],
        shaded: [Vec4Q16; 3],
        bbox: Rect,
    },
}

/// 64x64 Tile Hardware-Style 3D Offload Compositor coupling compiled [`SpirvQ16Module`]
/// vertex/fragment shaders, zero-copy [`crate::drivers::virtio_gpu::DmaBufExport`] surfaces,
/// and bare-metal [`crate::drivers::virtio_gpu::XeRcsCommandRing`] /
/// [`crate::drivers::virtio_gpu::AmdRdnaPm4Ring`] command submission.
#[allow(dead_code)]
pub struct Gpu3dTileCompositor {
    pub backend: Gpu3dRingBackend,
    pub width: u32,
    pub height: u32,
    pub xe_ring: alloc::boxed::Box<crate::drivers::virtio_gpu::XeRcsCommandRing>,
    pub amd_ring: alloc::boxed::Box<crate::drivers::virtio_gpu::AmdRdnaPm4Ring>,
    vertex_shader: Option<SpirvQ16Module>,
    fragment_shader: Option<SpirvQ16Module>,
    pub uniforms: [Vec4Q16; 8],
    pub bound_dmabuf_fd: Option<u64>,
    pub bound_scanout_phys: u64,
    dirty_tiles: [u64; COMPOSITOR_TILE_WORDS],
    draw_queue: Vec<QueuedTileDraw>,
    pub rasterized_tiles: u64,
    pub completed_batches: u64,
}

#[allow(dead_code)]
impl Gpu3dTileCompositor {
    /// Creates a 64x64 tile 3D compositor targeting `width x height` scanout dimensions.
    pub fn new(backend: Gpu3dRingBackend, width: u32, height: u32) -> Self {
        use alloc::boxed::Box;
        use crate::drivers::virtio_gpu::{AmdRdnaPm4Ring, XeRcsCommandRing};

        Self {
            backend,
            width: width.max(1),
            height: height.max(1),
            xe_ring: Box::new(XeRcsCommandRing::new(0x8000_0000)),
            amd_ring: Box::new(AmdRdnaPm4Ring::new(0x9000_0000)),
            vertex_shader: None,
            fragment_shader: None,
            uniforms: [
                Vec4Q16::new(0, 0, Q16_ONE, 0),                       // slot 0: default light / tint
                Vec4Q16::new(Q16_HALF, Q16_HALF, Q16_ONE, Q16_ONE),   // slot 1: default params / ambient
                Vec4Q16::ZERO,
                Vec4Q16::ZERO,
                Vec4Q16::ZERO,
                Vec4Q16::ZERO,
                Vec4Q16::ZERO,
                Vec4Q16::ZERO,
            ],
            bound_dmabuf_fd: None,
            bound_scanout_phys: 0,
            dirty_tiles: [0u64; COMPOSITOR_TILE_WORDS],
            draw_queue: Vec::new(),
            rasterized_tiles: 0,
            completed_batches: 0,
        }
    }

    /// Switches command-ring dispatch between Intel Gen12/Xe GuC/RCS and AMD RDNA PM4.
    pub fn set_backend(&mut self, backend: Gpu3dRingBackend) {
        self.backend = backend;
    }

    /// Binds a validated SPIR-V Q16.16 Vertex shader (`execution_model == 0`).
    pub fn bind_vertex_shader(&mut self, module: SpirvQ16Module) -> bool {
        if module.execution_model != SPIRV_EXEC_MODEL_VERTEX {
            return false;
        }
        self.vertex_shader = Some(module);
        true
    }

    /// Binds a validated SPIR-V Q16.16 Fragment shader (`execution_model == 4`).
    pub fn bind_fragment_shader(&mut self, module: SpirvQ16Module) -> bool {
        if module.execution_model != SPIRV_EXEC_MODEL_FRAGMENT {
            return false;
        }
        self.fragment_shader = Some(module);
        true
    }

    /// Sets a shader `Vec4Q16` uniform binding slot (`0..8`).
    pub fn set_uniform(&mut self, slot: usize, value: Vec4Q16) {
        if slot < self.uniforms.len() {
            self.uniforms[slot] = value;
        }
    }

    /// Imports `dmabuf_fd_id` from `registry` across both `Gpu3dEngine` and `DisplayScanout`
    /// domains with **0 byte copies**, latching the physical scatter-gather base address.
    pub fn bind_dmabuf_zero_copy(
        &mut self,
        registry: &mut crate::drivers::virtio_gpu::DmaBufRegistry,
        dmabuf_fd_id: u64,
    ) -> bool {
        use crate::drivers::virtio_gpu::{DRM_FOURCC_AR24, DRM_FOURCC_XR24, DmaBufImporter};

        let Some(gpu_view) = registry.attach_import(dmabuf_fd_id, DmaBufImporter::Gpu3dEngine)
        else {
            return false;
        };
        if (gpu_view.fourcc != DRM_FOURCC_AR24 && gpu_view.fourcc != DRM_FOURCC_XR24)
            || gpu_view.width < self.width
            || gpu_view.height < self.height
        {
            return false;
        }
        let Some(scanout_view) =
            registry.attach_import(dmabuf_fd_id, DmaBufImporter::DisplayScanout)
        else {
            return false;
        };
        let Some(phys) = scanout_view.first_phys_addr() else {
            return false;
        };
        self.bound_dmabuf_fd = Some(dmabuf_fd_id);
        self.bound_scanout_phys = phys;
        true
    }

    fn mark_dirty_rect(&mut self, rect: Rect) {
        let rx0 = rect.x.max(0);
        let ry0 = rect.y.max(0);
        let rx1 = rect.x.saturating_add(rect.w).min(self.width as i32);
        let ry1 = rect.y.saturating_add(rect.h).min(self.height as i32);
        if rx1 <= rx0 || ry1 <= ry0 {
            return;
        }
        let tx0 = ((rx0 as u32) / COMPOSITOR_TILE_PX).min(COMPOSITOR_TILE_COLS - 1);
        let ty0 = ((ry0 as u32) / COMPOSITOR_TILE_PX).min(COMPOSITOR_TILE_ROWS - 1);
        let tx1 = (((rx1 - 1) as u32) / COMPOSITOR_TILE_PX).min(COMPOSITOR_TILE_COLS - 1);
        let ty1 = (((ry1 - 1) as u32) / COMPOSITOR_TILE_PX).min(COMPOSITOR_TILE_ROWS - 1);
        for ty in ty0..=ty1 {
            let word = &mut self.dirty_tiles[ty as usize];
            for tx in tx0..=tx1 {
                *word |= 1u64 << tx;
            }
        }
    }

    /// Number of dirty `64x64` tiles currently queued for 3D rasterization.
    pub fn dirty_tile_count(&self) -> u32 {
        let mut total = 0u32;
        for &w in &self.dirty_tiles {
            total += w.count_ones();
        }
        total
    }

    /// Queues a Liquid Glass rounded-rectangle SDF + frosted-tint panel draw into intersecting
    /// `64x64` tiles.
    pub fn enqueue_liquid_glass_panel(
        &mut self,
        rect: Rect,
        corner_radius_px: i32,
        tint: Vec4Q16,
        opacity_q16: i32,
    ) {
        if rect.w <= 0 || rect.h <= 0 {
            return;
        }
        let expanded = Rect::new(rect.x - 1, rect.y - 1, rect.w + 2, rect.h + 2);
        self.mark_dirty_rect(expanded);
        self.draw_queue.push(QueuedTileDraw::LiquidGlass {
            rect,
            corner_radius_px: corner_radius_px.max(0),
            tint,
            opacity_q16: opacity_q16.clamp(0, Q16_ONE),
        });
    }

    /// Runs the bound SPIR-V Q16.16 vertex shader across 3 vertices (`v0, v1, v2`) using
    /// `light_dir` and `ambient`, and queues the shaded triangle across intersecting `64x64` tiles.
    pub fn enqueue_lit_triangle_3d(
        &mut self,
        v0: Vertex3dQ16,
        v1: Vertex3dQ16,
        v2: Vertex3dQ16,
        light_dir: Vec4Q16,
        ambient: Vec4Q16,
    ) {
        let verts = [v0, v1, v2];
        let vs_uniforms = [light_dir, ambient];
        let mut shaded = [Vec4Q16::ZERO; 3];
        for (i, vt) in verts.iter().enumerate() {
            if let Some(ref vs) = self.vertex_shader {
                let mut out = [Vec4Q16::ZERO; 1];
                let _ = vs.execute(&vs_uniforms, &[vt.normal, vt.albedo], &mut out);
                shaded[i] = Vec4Q16::new(
                    out[0].x.clamp(0, Q16_ONE),
                    out[0].y.clamp(0, Q16_ONE),
                    out[0].z.clamp(0, Q16_ONE),
                    Q16_ONE,
                );
            } else {
                let ndotl = vt.normal.dot(light_dir, 3).max(0);
                shaded[i] = vt.albedo.scale(ndotl).add(ambient);
            }
        }

        let min_x = (v0.x_q16.min(v1.x_q16).min(v2.x_q16) >> Q16_SHIFT) - 1;
        let min_y = (v0.y_q16.min(v1.y_q16).min(v2.y_q16) >> Q16_SHIFT) - 1;
        let max_x = ((v0.x_q16.max(v1.x_q16).max(v2.x_q16) + Q16_ONE - 1) >> Q16_SHIFT) + 1;
        let max_y = ((v0.y_q16.max(v1.y_q16).max(v2.y_q16) + Q16_ONE - 1) >> Q16_SHIFT) + 1;
        let bbox = Rect::new(min_x, min_y, (max_x - min_x).max(0), (max_y - min_y).max(0));
        if bbox.w > 0 && bbox.h > 0 {
            self.mark_dirty_rect(bbox);
            self.draw_queue.push(QueuedTileDraw::LitTriangle {
                v: verts,
                shaded,
                bbox,
            });
        }
    }

    #[inline]
    fn edge_q8(ax_q8: i64, ay_q8: i64, bx_q8: i64, by_q8: i64, px_q8: i64, py_q8: i64) -> i64 {
        (bx_q8 - ax_q8) * (py_q8 - ay_q8) - (by_q8 - ay_q8) * (px_q8 - ax_q8)
    }

    /// Submits the queued 3D draw batch through [`crate::drivers::virtio_gpu::XeRcsCommandRing`]
    /// or [`crate::drivers::virtio_gpu::AmdRdnaPm4Ring`], rasterizes ONLY dirty `64x64` tiles
    /// into `scanout_argb`, signals the bound [`crate::drivers::virtio_gpu::DmaBufFence`], and
    /// optionally queues a zero-copy page flip onto `flip_ring`.
    pub fn flush_dirty_tiles(
        &mut self,
        registry: &mut crate::drivers::virtio_gpu::DmaBufRegistry,
        scanout_argb: &mut [u32],
        mut flip_ring: Option<&mut crate::drivers::virtio_gpu::VsyncFlipRing>,
    ) -> Option<u64> {
        let needed_px = (self.width as usize).checked_mul(self.height as usize)?;
        if scanout_argb.len() < needed_px {
            return None;
        }
        let dirty_count = self.dirty_tile_count();
        if dirty_count == 0 || self.draw_queue.is_empty() {
            return None;
        }

        let target_fence = if let Some(fd) = self.bound_dmabuf_fd {
            registry.arm_fence(fd)
        } else {
            None
        };

        // Total vertex budget across queued primitives (6 vertices per quad panel, 3 per triangle).
        let mut total_vertices = 0u32;
        for cmd in &self.draw_queue {
            total_vertices = total_vertices.saturating_add(match cmd {
                QueuedTileDraw::LiquidGlass { .. } => 6,
                QueuedTileDraw::LitTriangle { .. } => 3,
            });
        }

        let fence_va = self.bound_scanout_phys.max(0x7000_0000) + 0x1000;
        let retired_seq = match self.backend {
            Gpu3dRingBackend::IntelXeRcs => {
                let seq = self.xe_ring.submit_3d_draw_batch(
                    0x0000_0010_0000_0000,
                    0x0000_0010_0001_0000,
                    0x0000_0010_0002_0000,
                    0x0100,
                    total_vertices,
                    0,
                    1,
                    fence_va,
                )?;
                let done = self.xe_ring.retire_to_tail();
                if done < seq {
                    return None;
                }
                done
            }
            Gpu3dRingBackend::AmdRdnaPm4 => {
                let seq = self.amd_ring.submit_3d_draw_batch(
                    0x0000_0020_0001_0000,
                    0x0000_0020_0002_0000,
                    self.width.min(u16::MAX as u32) as u16,
                    self.height.min(u16::MAX as u32) as u16,
                    total_vertices,
                    fence_va,
                )?;
                let done = self.amd_ring.retire_to_wptr();
                if done < seq {
                    return None;
                }
                done
            }
        };

        let reg_cap = self
            .fragment_shader
            .as_ref()
            .map_or(0, |m| m.const_regs.len());
        let loc_cap = self.fragment_shader.as_ref().map_or(0, |m| m.local_count);
        let mut scratch_regs = vec![Vec4Q16::ZERO; reg_cap];
        let mut scratch_locals = vec![Vec4Q16::ZERO; loc_cap];

        let max_tx = (self.width + COMPOSITOR_TILE_PX - 1) / COMPOSITOR_TILE_PX;
        let max_ty = (self.height + COMPOSITOR_TILE_PX - 1) / COMPOSITOR_TILE_PX;

        for ty in 0..max_ty.min(COMPOSITOR_TILE_ROWS) {
            let mut word = self.dirty_tiles[ty as usize];
            if word == 0 {
                continue;
            }
            while word != 0 {
                let tx = word.trailing_zeros();
                word &= word - 1;
                if tx >= max_tx {
                    continue;
                }
                let x0 = (tx * COMPOSITOR_TILE_PX) as i32;
                let y0 = (ty * COMPOSITOR_TILE_PX) as i32;
                let x1 = ((tx + 1) * COMPOSITOR_TILE_PX).min(self.width) as i32;
                let y1 = ((ty + 1) * COMPOSITOR_TILE_PX).min(self.height) as i32;
                let tile_rect = Rect::new(x0, y0, x1 - x0, y1 - y0);

                for cmd in &self.draw_queue {
                    match *cmd {
                        QueuedTileDraw::LiquidGlass {
                            rect,
                            corner_radius_px,
                            tint,
                            opacity_q16,
                        } => {
                            let exp = Rect::new(rect.x - 1, rect.y - 1, rect.w + 2, rect.h + 2);
                            if !tile_rect.overlaps(exp) {
                                continue;
                            }
                            let px0 = x0.max(exp.x);
                            let py0 = y0.max(exp.y);
                            let px1 = x1.min(exp.x + exp.w);
                            let py1 = y1.min(exp.y + exp.h);
                            let u_glass = [
                                tint,
                                Vec4Q16::new(
                                    Q16_ONE - opacity_q16,
                                    opacity_q16,
                                    Q16_ONE,
                                    Q16_ONE,
                                ),
                            ];

                            for py in py0..py1 {
                                let row_off = (py as usize) * (self.width as usize);
                                for px in px0..px1 {
                                    let sdf = rounded_rect_sdf_q16(px, py, rect, corner_radius_px);
                                    if sdf >= Q16_ONE {
                                        continue;
                                    }
                                    let cov_q16 = if sdf <= 0 {
                                        Q16_ONE
                                    } else {
                                        Q16_ONE - sdf
                                    };
                                    let rim_q16 = if sdf >= -(Q16_ONE * 2) && sdf <= 0 {
                                        (Q16_ONE * 2 + sdf) / 6
                                    } else {
                                        0
                                    };
                                    let bg_px = scanout_argb[row_off + (px as usize)];
                                    let bg_v = Vec4Q16::from_argb8888(bg_px);
                                    let rim_v = Vec4Q16::new(rim_q16, rim_q16, rim_q16, cov_q16);

                                    let shaded_v = if let Some(ref fs) = self.fragment_shader {
                                        let mut out = [Vec4Q16::ZERO; 1];
                                        let _ = fs.execute_with_scratch(
                                            &u_glass,
                                            &[bg_v, rim_v],
                                            &mut out,
                                            &mut scratch_regs,
                                            &mut scratch_locals,
                                        );
                                        out[0]
                                    } else {
                                        bg_v.scale(Q16_ONE - opacity_q16)
                                            .add(tint.scale(opacity_q16))
                                            .add(rim_v)
                                    };

                                    let final_v = if cov_q16 >= Q16_ONE {
                                        Vec4Q16::new(shaded_v.x, shaded_v.y, shaded_v.z, Q16_ONE)
                                    } else {
                                        let blended = bg_v
                                            .scale(Q16_ONE - cov_q16)
                                            .add(shaded_v.scale(cov_q16));
                                        Vec4Q16::new(blended.x, blended.y, blended.z, Q16_ONE)
                                    };
                                    scanout_argb[row_off + (px as usize)] = final_v.to_argb8888();
                                }
                            }
                        }
                        QueuedTileDraw::LitTriangle { v, shaded, bbox } => {
                            if !tile_rect.overlaps(bbox) {
                                continue;
                            }
                            let ax = (v[0].x_q16 >> 8) as i64;
                            let ay = (v[0].y_q16 >> 8) as i64;
                            let bx = (v[1].x_q16 >> 8) as i64;
                            let by = (v[1].y_q16 >> 8) as i64;
                            let cx = (v[2].x_q16 >> 8) as i64;
                            let cy = (v[2].y_q16 >> 8) as i64;
                            let area = Self::edge_q8(ax, ay, bx, by, cx, cy);
                            if area == 0 {
                                continue;
                            }
                            let abs_area = area.abs();
                            let px0 = x0.max(bbox.x);
                            let py0 = y0.max(bbox.y);
                            let px1 = x1.min(bbox.x + bbox.w);
                            let py1 = y1.min(bbox.y + bbox.h);

                            for py in py0..py1 {
                                let row_off = (py as usize) * (self.width as usize);
                                let sy_q8 = ((py as i64) << 8) + 128;
                                for px in px0..px1 {
                                    let sx_q8 = ((px as i64) << 8) + 128;
                                    let w0 = Self::edge_q8(bx, by, cx, cy, sx_q8, sy_q8);
                                    let w1 = Self::edge_q8(cx, cy, ax, ay, sx_q8, sy_q8);
                                    let w2 = Self::edge_q8(ax, ay, bx, by, sx_q8, sy_q8);
                                    let inside = if area > 0 {
                                        w0 >= 0 && w1 >= 0 && w2 >= 0
                                    } else {
                                        w0 <= 0 && w1 <= 0 && w2 <= 0
                                    };
                                    if !inside {
                                        continue;
                                    }
                                    let b0 = ((w0.abs() << Q16_SHIFT) / abs_area) as i32;
                                    let b1 = ((w1.abs() << Q16_SHIFT) / abs_area) as i32;
                                    let b2 = (Q16_ONE - b0 - b1).max(0);
                                    let interp = shaded[0]
                                        .scale(b0)
                                        .add(shaded[1].scale(b1))
                                        .add(shaded[2].scale(b2));
                                    let out_px = Vec4Q16::new(interp.x, interp.y, interp.z, Q16_ONE)
                                        .to_argb8888();
                                    scanout_argb[row_off + (px as usize)] = out_px;
                                }
                            }
                        }
                    }
                }
                self.rasterized_tiles = self.rasterized_tiles.saturating_add(1);
            }
        }

        self.dirty_tiles = [0u64; COMPOSITOR_TILE_WORDS];
        self.draw_queue.clear();
        self.completed_batches = self.completed_batches.saturating_add(1);

        let signaled_point = if let (Some(fd), Some(target)) = (self.bound_dmabuf_fd, target_fence) {
            let point = target.max(retired_seq);
            let _ = registry.signal_fence(fd, point);
            point
        } else {
            retired_seq
        };

        if let (Some(ref mut ring), Some(fd)) = (&mut flip_ring, self.bound_dmabuf_fd) {
            if let Some(exp) = registry.get(fd) {
                if exp.fence.is_signaled() && self.bound_scanout_phys != 0 {
                    let _ = ring.submit_page_flip(self.bound_scanout_phys);
                }
            }
        }

        Some(signaled_point)
    }
}

/// Deterministic WMOS v82 bare-metal Intel Xe GuC/RCS & AMD RDNA PM4 3D command rings,
/// Khronos SPIR-V (`0x0723_0203`) Q16.16 fixed-point shader validator/compiler, and
/// zero-copy DMA-BUF Prime 64x64 tile compositor self-test.
#[allow(dead_code)]
pub fn gpu_3d_spirv_dmabuf_v82_selftest() -> bool {
    use alloc::boxed::Box;
    use crate::drivers::virtio_gpu::{
        AMD_GFX10_DOORBELL_MMIO, AmdRdnaPm4Ring, DRM_FOURCC_AR24, DRM_FOURCC_NV12,
        DRM_FOURCC_XR24, DmaBufImporter, DmaBufRegistry, GpuDisplayPipeArch,
        PM4_PACKET3_CONTEXT_CONTROL, PM4_PACKET3_DRAW_INDEX_AUTO, PM4_PACKET3_RELEASE_MEM,
        VsyncFlipRing, XE_3DPRIM_TRILIST, XE_3DPRIMITIVE, XE_3DSTATE_PIPELINE_SELECT,
        XE_3DSTATE_PS, XE_3DSTATE_VIEWPORT_STATE_POINTERS, XE_3DSTATE_VS, XE_GUC_DOORBELL_MMIO,
        XE_MI_BATCH_BUFFER_END, XE_MI_BATCH_BUFFER_START, XE_MI_BATCH_PPGTT_BIT, XE_MI_NOOP,
        XE_PIPE_CONTROL, XE_RCS0_RING_HEAD, XE_RCS0_RING_TAIL, XeRcsCommandRing, pm4_type3_header,
    };
    use crate::serial_println;

    // ------------------------------------------------------------------------
    // (a) Intel Xe MI_BATCH_BUFFER_START/3DPRIMITIVE/PIPE_CONTROL &
    //     AMD RDNA PM4 DRAW_INDEX_AUTO/RELEASE_MEM command-ring + fence
    // ------------------------------------------------------------------------
    let mut xe = Box::new(XeRcsCommandRing::new(0x8000_0000));
    if !xe.is_ring_4k_aligned() || XE_GUC_DOORBELL_MMIO != 0x0C40 {
        return false;
    }
    let Some(xe_seq1) = xe.submit_3d_draw_batch(
        0x0000_1234_5678_9000,
        0x0000_0001_0000_0040,
        0x0000_0001_0000_0800,
        0x0200,
        36,
        0,
        1,
        0x0000_0002_0000_1000,
    ) else {
        return false;
    };
    if xe_seq1 != 1
        || xe.doorbell_kicks != 1
        || xe.draw_calls != 1
        || xe.used_dwords() != 42
        || xe.ring_tail_mmio() != (XE_RCS0_RING_TAIL, 42 * 4)
        || xe.ring[0] != (XE_3DSTATE_PIPELINE_SELECT | (0x3 << 8))
        || xe.ring[1] != XE_3DSTATE_VIEWPORT_STATE_POINTERS
        || xe.ring[3] != (XE_3DSTATE_VS | 7)
        || xe.ring[12] != (XE_3DSTATE_PS | 10)
        || xe.ring[24] != (XE_MI_BATCH_BUFFER_START | XE_MI_BATCH_PPGTT_BIT)
        || xe.ring[25] != 0x5678_9000
        || xe.ring[26] != 0x0000_1234
        || xe.ring[27] != (XE_3DPRIMITIVE | 5)
        || xe.ring[28] != XE_3DPRIM_TRILIST
        || xe.ring[29] != 36
        || xe.ring[34] != XE_MI_BATCH_BUFFER_END
        || xe.ring[35] != (XE_PIPE_CONTROL | 4)
        || xe.ring[41] != XE_MI_NOOP
    {
        return false;
    }
    if xe.retire_to_tail() != 1
        || xe.completed_fence_seqno != 1
        || xe.last_fence_gpu_va != 0x0000_0002_0000_1000
        || xe.used_dwords() != 0
        || xe.ring_head_mmio() != (XE_RCS0_RING_HEAD, 42 * 4)
    {
        return false;
    }

    let mut amd = Box::new(AmdRdnaPm4Ring::new(0x9000_0000));
    if !amd.is_ring_4k_aligned()
        || AMD_GFX10_DOORBELL_MMIO != 0x1000
        || pm4_type3_header(PM4_PACKET3_CONTEXT_CONTROL, 2)
            != (0xC000_0000 | (1 << 16) | (0x28 << 8))
        || pm4_type3_header(PM4_PACKET3_DRAW_INDEX_AUTO, 2)
            != (0xC000_0000 | (1 << 16) | (0x2D << 8))
        || pm4_type3_header(PM4_PACKET3_RELEASE_MEM, 6)
            != (0xC000_0000 | (5 << 16) | (0x49 << 8))
    {
        return false;
    }
    let Some(amd_seq1) = amd.submit_3d_draw_batch(
        0x0000_0004_0010_0000,
        0x0000_0004_0020_0000,
        1920,
        1080,
        18,
        0x0000_0005_0000_2000,
    ) else {
        return false;
    };
    if amd_seq1 != 1
        || amd.doorbell_kicks != 1
        || amd.draw_calls != 1
        || amd.used_dwords() != 27
        || amd.ring[0] != pm4_type3_header(PM4_PACKET3_CONTEXT_CONTROL, 2)
        || amd.ring[17] != pm4_type3_header(PM4_PACKET3_DRAW_INDEX_AUTO, 2)
        || amd.ring[18] != 18
        || amd.ring[20] != pm4_type3_header(PM4_PACKET3_RELEASE_MEM, 6)
    {
        return false;
    }
    if amd.retire_to_wptr() != 1
        || amd.completed_fence_seqno != 1
        || amd.last_eop_fence_va != 0x0000_0005_0000_2000
        || amd.used_dwords() != 0
    {
        return false;
    }

    // ------------------------------------------------------------------------
    // (b) SPIR-V 0x07230203 validation, malformed/out-of-bound SSA rejection,
    //     IEEE-754-bits -> Q16.16 lowering, and shader execution
    // ------------------------------------------------------------------------
    if ieee754_bits_to_q16(0x0000_0000) != 0
        || ieee754_bits_to_q16(0x3F80_0000) != Q16_ONE
        || ieee754_bits_to_q16(0xBF80_0000) != -Q16_ONE
        || ieee754_bits_to_q16(0x3F40_0000) != 49152
        || ieee754_bits_to_q16(0x3E00_0000) != 8192
        || ieee754_bits_to_q16(0x7FC0_0000) != 0
        || ieee754_bits_to_q16(0x7F80_0000) != i32::MAX
        || ieee754_bits_to_q16(0xFF80_0000) != i32::MIN
        || q16_div_guarded(Q16_ONE, 0) != i32::MAX
        || q16_div_guarded(-Q16_ONE, 0) != i32::MIN
    {
        return false;
    }

    let demo_words = build_demo_spirv_fragment_shader();
    if demo_words[0] != SPIRV_MAGIC {
        return false;
    }

    let mut bad_magic = demo_words.clone();
    bad_magic[0] = 0xDEAD_BEEF;
    let mut bad_schema = demo_words.clone();
    bad_schema[4] = 1;
    let mut bad_bound = demo_words.clone();
    bad_bound[3] = 6; // SSA IDs up to %17 exceed bound=6
    let mut bad_word_count = demo_words.clone();
    if let Some(last) = bad_word_count.last_mut() {
        *last = spirv_word0(99, SPIRV_OP_FUNCTION_END);
    }
    if SpirvQ16Module::parse_and_lower(&bad_magic) != Err(SpirvValidateError::InvalidMagic)
        || SpirvQ16Module::parse_and_lower(&bad_schema) != Err(SpirvValidateError::NonZeroSchema)
        || SpirvQ16Module::parse_and_lower(&bad_bound) != Err(SpirvValidateError::SsaIdOutOfBounds)
        || SpirvQ16Module::parse_and_lower(&bad_word_count)
            != Err(SpirvValidateError::InvalidWordCount)
    {
        return false;
    }

    let Ok(demo_mod) = SpirvQ16Module::parse_and_lower(&demo_words) else {
        return false;
    };
    let mut demo_out = [Vec4Q16::ZERO; 1];
    let base_col = Vec4Q16::new(32768, 16384, 49152, 49152);
    if !demo_mod.execute(&[], &[base_col], &mut demo_out)
        || demo_out[0] != Vec4Q16::new(32768, 20480, 53248, 53248)
    {
        return false;
    }

    let Ok(glass_fs) = SpirvQ16Module::parse_and_lower(&build_liquid_glass_spirv_fragment_shader())
    else {
        return false;
    };
    let Ok(lit_vs) = SpirvQ16Module::parse_and_lower(&build_lit_vertex_spirv_shader()) else {
        return false;
    };
    // Verify zero-guarded OpFDiv(136) inside Liquid Glass SPIR-V shader when divisor=0.
    let mut glass_out = [Vec4Q16::ZERO; 1];
    if !glass_fs.execute(
        &[
            Vec4Q16::new(Q16_HALF, Q16_HALF, Q16_ONE, Q16_ONE),
            Vec4Q16::new(Q16_HALF, Q16_HALF, 0, Q16_ONE),
        ],
        &[
            Vec4Q16::new(16384, 16384, 16384, Q16_ONE),
            Vec4Q16::new(4096, 4096, 4096, Q16_ONE),
        ],
        &mut glass_out,
    ) || glass_out[0].z <= 16384
    {
        return false;
    }

    // ------------------------------------------------------------------------
    // (c) Zero-copy DmaBufRegistry export -> compositor import -> 64x64 tile
    //     render -> scanout flip without copying backing frames
    // ------------------------------------------------------------------------
    let mut dmabuf_reg = DmaBufRegistry::new();
    // Undersized backing must be rejected.
    if dmabuf_reg
        .export_surface(vec![(0x5000_0000, 4096)], 128, 128, 512, DRM_FOURCC_AR24, 1)
        .is_some()
    {
        return false;
    }

    // 128x128 AR24 surface = 65536 bytes across 16 x 4 KiB scatter-gather physical frames.
    let mut sg_ar24 = Vec::with_capacity(16);
    for i in 0..16u64 {
        sg_ar24.push((0x5000_0000 + i * 0x1000, 4096u32));
    }
    let Some(fd_ar24) = dmabuf_reg.export_surface(sg_ar24, 128, 128, 512, DRM_FOURCC_AR24, 7)
    else {
        return false;
    };
    // 320x180 NV12 video decode surface = 320 * (180 + 90) = 86400 bytes (22 x 4 KiB frames).
    let Some(fd_nv12) = dmabuf_reg.export_surface(
        vec![(0x6000_0000, 90_112)],
        320,
        180,
        320,
        DRM_FOURCC_NV12,
        8,
    ) else {
        return false;
    };
    let Some(fd_xr24) = dmabuf_reg.export_surface(
        vec![(0x6100_0000, 65_536)],
        128,
        128,
        512,
        DRM_FOURCC_XR24,
        9,
    ) else {
        return false;
    };
    if fd_ar24 != 1
        || fd_nv12 != 2
        || fd_xr24 != 3
        || dmabuf_reg
            .attach_import(fd_nv12, DmaBufImporter::VideoDecoder)
            .is_none()
    {
        return false;
    }

    let mut comp = Gpu3dTileCompositor::new(Gpu3dRingBackend::IntelXeRcs, 128, 128);
    if !comp.bind_vertex_shader(lit_vs)
        || !comp.bind_fragment_shader(glass_fs)
        || !comp.bind_dmabuf_zero_copy(&mut dmabuf_reg, fd_ar24)
        || comp.bound_scanout_phys != 0x5000_0000
    {
        return false;
    }

    let bg_fill = 0xFF10_2030u32;
    let mut scanout = vec![bg_fill; 128 * 128];
    let mut flip_ring = VsyncFlipRing::new(
        GpuDisplayPipeArch::IntelGen9XePipeA,
        [0x4000_0000, 0x4100_0000, 0x4200_0000],
        1080,
        1125,
    );

    // Enqueue Liquid Glass panel strictly inside top-left 64x64 tile (0, 0) and
    // 3D lit triangle strictly inside bottom-right 64x64 tile (1, 1) -> 2 dirty tiles, 2 clean tiles.
    comp.enqueue_liquid_glass_panel(
        Rect::new(8, 8, 44, 44),
        10,
        Vec4Q16::new(40000, 52000, Q16_ONE, Q16_ONE),
        32768,
    );
    let n_z = Vec4Q16::new(0, 0, Q16_ONE, 0);
    let tri_albedo = Vec4Q16::new(58000, 24000, 16000, Q16_ONE);
    comp.enqueue_lit_triangle_3d(
        Vertex3dQ16::new_px(72, 114, 0, n_z, tri_albedo),
        Vertex3dQ16::new_px(116, 114, 0, n_z, tri_albedo),
        Vertex3dQ16::new_px(94, 74, 0, n_z, tri_albedo),
        Vec4Q16::new(0, 0, Q16_ONE, 0),
        Vec4Q16::new(6553, 6553, 6553, Q16_ONE),
    );
    if comp.dirty_tile_count() != 2 {
        return false;
    }

    let Some(fence_pt1) = comp.flush_dirty_tiles(&mut dmabuf_reg, &mut scanout, Some(&mut flip_ring))
    else {
        return false;
    };
    // Latch zero-copy DMA-BUF physical scanout address on VBlank.
    if fence_pt1 < 1
        || comp.rasterized_tiles != 2
        || comp.dirty_tile_count() != 0
        || !flip_ring.on_vblank_irq(1090)
        || flip_ring.front_surface() != 0x5000_0000
    {
        return false;
    }
    // Verify dirty tiles were shaded while clean tiles (top-right (96,16), bottom-left (16,96)) stayed untouched.
    if scanout[30 * 128 + 30] == bg_fill
        || scanout[100 * 128 + 94] == bg_fill
        || scanout[16 * 128 + 96] != bg_fill
        || scanout[96 * 128 + 16] != bg_fill
    {
        return false;
    }

    // Switch compositor backend to AMD RDNA PM4 and dispatch a second zero-copy tile pass.
    comp.set_backend(Gpu3dRingBackend::AmdRdnaPm4);
    comp.enqueue_liquid_glass_panel(
        Rect::new(72, 12, 40, 40),
        8,
        Vec4Q16::new(30000, Q16_ONE, 48000, Q16_ONE),
        28000,
    );
    let Some(fence_pt2) = comp.flush_dirty_tiles(&mut dmabuf_reg, &mut scanout, Some(&mut flip_ring))
    else {
        return false;
    };
    let Some(exp_after) = dmabuf_reg.get(fd_ar24) else {
        return false;
    };
    if fence_pt2 < 2
        || !exp_after.fence.is_signaled()
        || exp_after.fence.signaled_seqno < 2
        || !exp_after.is_attached(DmaBufImporter::Gpu3dEngine)
        || !exp_after.is_attached(DmaBufImporter::DisplayScanout)
        || exp_after.copied_bytes != 0
        || dmabuf_reg.total_copied_bytes != 0
        || scanout[32 * 128 + 92] == bg_fill
        || comp.amd_ring.completed_fence_seqno != 1
        || comp.xe_ring.completed_fence_seqno != 1
    {
        return false;
    }

    serial_println!(
        "[wmos] gpu_3d_v82 selftest ok xe_rdna_ring=ok spirv_q16_shader=ok dmabuf_zerocopy=ok"
    );
    true
}
