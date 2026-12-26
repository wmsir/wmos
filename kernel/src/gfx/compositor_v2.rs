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
// Tear-Free VSync Pacer, Hardware Cursor Plane Fast-Path & Hotplug (v81.0.0)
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
