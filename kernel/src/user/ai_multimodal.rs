//! On-Device Multimodal AI Engine (`user/ai_multimodal.rs`).
//!
//! 100% Rust Stable `#![no_std]` with zero floating-point types or instructions.
//! Implements three deterministic pure-integer subsystems:
//! 1. `VisionEncoderInt8`: `8x8` spatial patch extractor combining luminance, RGB/Y
//!    channel histograms, and Sobel edge gradients into an L2-normalized 64-dim INT8
//!    embedding using exact integer square root.
//! 2. `IntRagIndex`: Local pure-integer RAG vector index with deterministic FNV-1a
//!    hash-projection text embedding (`embed_text_64`), two-stage quantized dot +
//!    exact Q15 cosine Top-K search, and bounded grounded prompt formatting.
//! 3. `JsonGrammarMask`: Finite-state JSON schema automaton that masks invalid next
//!    tokens out of candidate logit tables so constrained decoding emits syntactically
//!    valid tool-call JSON and rejects unbalanced braces, unquoted keys, and trailing
//!    commas.

use alloc::string::String;
use alloc::vec::Vec;
use core::fmt::Write;

/// Fixed embedding dimension across vision and text modalities.
#[allow(dead_code)]
pub const EMBED_DIM: usize = 64;

/// Q15 fixed-point unity (`1.0 == 32_768`).
#[allow(dead_code)]
pub const Q15_ONE: i32 = 32_768;

/// Target L2 sphere radius for quantized INT8 embeddings (keeps components in `[-127, 127]`).
const L2_TARGET_NORM: i128 = 127;

/// Spatial patch grid side length (`8x8 = 64` patches).
#[allow(dead_code)]
pub const PATCH_GRID: usize = 8;

/// Total number of spatial patches in the `8x8` grid.
#[allow(dead_code)]
pub const PATCH_COUNT: usize = PATCH_GRID * PATCH_GRID;

/// Maximum thumbnail sampling dimension for bounded runtime on large framebuffers.
const MAX_SAMPLE_DIM: usize = 64;

/// Maximum JSON container nesting depth supported by `JsonGrammarMask`.
const MAX_JSON_DEPTH: usize = 8;

/// Maximum key length tracked when enforcing an allowed-key tool schema.
const MAX_KEY_LEN: usize = 32;

/// Sentinel logit assigned to tokens masked out by the JSON grammar automaton.
#[allow(dead_code)]
pub const MASKED_LOGIT: i32 = i32::MIN;

/// Exact floor integer square root of a `u128`, returning `u64` (`floor(sqrt(u128::MAX)) == u64::MAX`).
#[inline]
pub fn isqrt_u128(n: u128) -> u64 {
    let mut x = n;
    let mut res: u128 = 0;
    let mut bit: u128 = 1u128 << 126;
    while bit > x {
        bit >>= 2;
    }
    while bit != 0 {
        if x >= res + bit {
            x -= res + bit;
            res = (res >> 1) + bit;
        } else {
            res >>= 1;
        }
        bit >>= 2;
    }
    res as u64
}

/// Exact floor integer square root of a `u64`.
#[inline]
fn isqrt_u64(n: u64) -> u64 {
    let mut x = n;
    let mut res: u64 = 0;
    let mut bit: u64 = 1u64 << 62;
    while bit > x {
        bit >>= 2;
    }
    while bit != 0 {
        if x >= res + bit {
            x -= res + bit;
            res = (res >> 1) + bit;
        } else {
            res >>= 1;
        }
        bit >>= 2;
    }
    res
}

/// Symmetric round-half-away-from-zero division for `i128 / u64`.
#[inline]
fn round_div_i128(num: i128, den: u64) -> i128 {
    if den == 0 {
        return 0;
    }
    let d = den as u128;
    let mag = num.unsigned_abs().saturating_add(d >> 1) / d;
    if num < 0 {
        -(mag as i128)
    } else {
        mag as i128
    }
}

/// L2-normalizes a 64-dim integer accumulator into `[-127, 127]` using exact `isqrt_u128`.
#[allow(dead_code)]
pub fn l2_normalize_i8(raw: &[i64; EMBED_DIM]) -> [i8; EMBED_DIM] {
    let mut max_abs: u64 = 0;
    for &v in raw {
        let m = v.unsigned_abs();
        if m > max_abs {
            max_abs = m;
        }
    }
    if max_abs == 0 {
        return [0i8; EMBED_DIM];
    }

    // Prescale extreme accumulators so sum of 64 squares fits comfortably in u128.
    let mut shift: u32 = 0;
    let mut probe = max_abs;
    while probe > (1u64 << 58) {
        probe >>= 1;
        shift += 1;
    }

    let mut norm_sq: u128 = 0;
    let mut scaled_vals = [0i64; EMBED_DIM];
    for (i, &v) in raw.iter().enumerate() {
        let sv = if shift == 0 { v } else { v >> shift };
        scaled_vals[i] = sv;
        let m = sv.unsigned_abs() as u128;
        norm_sq = norm_sq.saturating_add(m * m);
    }

    let norm = isqrt_u128(norm_sq);
    if norm == 0 {
        return [0i8; EMBED_DIM];
    }

    let mut out = [0i8; EMBED_DIM];
    for (i, &sv) in scaled_vals.iter().enumerate() {
        let num = (sv as i128) * L2_TARGET_NORM;
        let q = round_div_i128(num, norm).clamp(-127, 127);
        out[i] = q as i8;
    }
    out
}

/// Computes exact squared L2 norm of an INT8 embedding (`<= 64 * 128 * 128 = 1_048_576`).
#[inline]
#[allow(dead_code)]
pub fn norm_sq_i8(v: &[i8; EMBED_DIM]) -> u64 {
    let mut sum: u64 = 0;
    for &x in v {
        let m = (x as i64).unsigned_abs();
        sum += m * m;
    }
    sum
}

/// Exact integer dot product of two 64-dim INT8 embeddings.
#[inline]
#[allow(dead_code)]
pub fn dot_i8_i32(a: &[i8; EMBED_DIM], b: &[i8; EMBED_DIM]) -> i32 {
    let mut acc: i32 = 0;
    for i in 0..EMBED_DIM {
        acc += (a[i] as i32) * (b[i] as i32);
    }
    acc
}

/// Computes exact Q15 cosine similarity using precomputed squared norms.
#[inline]
fn cosine_with_norms_q15(dot: i32, norm_a_sq: u64, norm_b_sq: u64) -> i32 {
    if norm_a_sq == 0 || norm_b_sq == 0 {
        return 0;
    }
    let denom = isqrt_u128((norm_a_sq as u128) * (norm_b_sq as u128));
    if denom == 0 {
        return 0;
    }
    let num = (dot as i128) * (Q15_ONE as i128);
    round_div_i128(num, denom).clamp(-(Q15_ONE as i128), Q15_ONE as i128) as i32
}

/// Exact Q15 cosine similarity between two 64-dim INT8 embeddings in `[-32_768, 32_768]`.
#[allow(dead_code)]
pub fn cosine_similarity_q15(a: &[i8; EMBED_DIM], b: &[i8; EMBED_DIM]) -> i32 {
    let dot = dot_i8_i32(a, b);
    let na = norm_sq_i8(a);
    let nb = norm_sq_i8(b);
    cosine_with_norms_q15(dot, na, nb)
}

// ============================================================================
// 1. Pure-Integer INT8 Vision Patch Encoder
// ============================================================================

/// Pixel byte layout accepted by `VisionEncoderInt8`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PixelFormat {
    Bgra,
    Rgb,
}

impl PixelFormat {
    #[inline]
    const fn bytes_per_pixel(self) -> usize {
        match self {
            Self::Bgra => 4,
            Self::Rgb => 3,
        }
    }

    #[inline]
    fn load_rgb(self, fb: &[u8], offset: usize) -> (u8, u8, u8) {
        match self {
            Self::Bgra => (fb[offset + 2], fb[offset + 1], fb[offset]),
            Self::Rgb => (fb[offset], fb[offset + 1], fb[offset + 2]),
        }
    }
}

/// Exact integer BT.601 luminance in `0..=255` (`(77*R + 150*G + 29*B) >> 8`).
#[inline]
fn rgb_to_luma(r: u8, g: u8, b: u8) -> u8 {
    let y = (77u32 * r as u32 + 150u32 * g as u32 + 29u32 * b as u32) >> 8;
    y as u8
}

/// Pure-integer INT8 vision patch encoder producing L2-normalized 64-dim descriptors.
///
/// Descriptor layout (64 dims = 4 balanced 16-dim blocks):
/// - `0..16`:  `4x4` macro-grid mean luminance (pooled from `8x8` spatial patches), centered.
/// - `16..32`: 4-bin quantized Y, R, G, B histograms (centered around uniform expectation).
/// - `32..48`: `4x4` macro-grid mean Sobel edge magnitude (pooled from `8x8` spatial patches).
/// - `48..56`: 8-bin Sobel edge orientation histogram (45-degree integer octants).
/// - `56..64`: 4 horizontal-band + 4 vertical-band `|Gx| - |Gy|` edge anisotropy cues.
#[allow(dead_code)]
pub struct VisionEncoderInt8;

#[allow(dead_code)]
impl VisionEncoderInt8 {
    /// Encodes a tightly packed BGRA framebuffer (`4` bytes/pixel) into a 64-dim INT8 embedding.
    pub fn encode_image_bgra(fb: &[u8], w: usize, h: usize) -> [i8; EMBED_DIM] {
        Self::encode_with_format(fb, w, h, PixelFormat::Bgra)
    }

    /// Encodes a tightly packed RGB framebuffer (`3` bytes/pixel) into a 64-dim INT8 embedding.
    pub fn encode_image_rgb(fb: &[u8], w: usize, h: usize) -> [i8; EMBED_DIM] {
        Self::encode_with_format(fb, w, h, PixelFormat::Rgb)
    }

    /// Extracts an `8x8` spatial patch mean luminance map (`0..=255`) from a BGRA framebuffer.
    pub fn extract_patch_luminance_8x8(fb: &[u8], w: usize, h: usize) -> [u8; PATCH_COUNT] {
        let mut out = [0u8; PATCH_COUNT];
        let Some((sw, sh, luma, _r, _g, _b)) = Self::sample_thumbnail(fb, w, h, PixelFormat::Bgra)
        else {
            return out;
        };
        let mut sums = [0u64; PATCH_COUNT];
        let mut counts = [0u64; PATCH_COUNT];
        for y in 0..sh {
            let py = (y * PATCH_GRID) / sh;
            for x in 0..sw {
                let px = (x * PATCH_GRID) / sw;
                let idx = py * PATCH_GRID + px;
                sums[idx] += luma[y * sw + x] as u64;
                counts[idx] += 1;
            }
        }
        for i in 0..PATCH_COUNT {
            if counts[i] > 0 {
                out[i] = (sums[i] / counts[i]) as u8;
            }
        }
        out
    }

    /// Computes exact Q15 cosine similarity between two embeddings.
    #[inline]
    pub fn cosine_similarity_q15(a: &[i8; EMBED_DIM], b: &[i8; EMBED_DIM]) -> i32 {
        cosine_similarity_q15(a, b)
    }

    fn sample_thumbnail(
        fb: &[u8],
        w: usize,
        h: usize,
        fmt: PixelFormat,
    ) -> Option<(usize, usize, [u8; MAX_SAMPLE_DIM * MAX_SAMPLE_DIM], [u32; 4], [u32; 4], [u32; 4])>
    {
        if w == 0 || h == 0 {
            return None;
        }
        let bpp = fmt.bytes_per_pixel();
        let required = w.checked_mul(h)?.checked_mul(bpp)?;
        if fb.len() < required {
            return None;
        }

        let sw = w.min(MAX_SAMPLE_DIM);
        let sh = h.min(MAX_SAMPLE_DIM);
        let mut luma = [0u8; MAX_SAMPLE_DIM * MAX_SAMPLE_DIM];
        let mut hist_r = [0u32; 4];
        let mut hist_g = [0u32; 4];
        let mut hist_b = [0u32; 4];

        for sy in 0..sh {
            let src_y = (sy * h) / sh;
            let row_base = src_y * w;
            for sx in 0..sw {
                let src_x = (sx * w) / sw;
                let off = (row_base + src_x) * bpp;
                let (r, g, b) = fmt.load_rgb(fb, off);
                luma[sy * sw + sx] = rgb_to_luma(r, g, b);
                hist_r[(r >> 6) as usize] += 1;
                hist_g[(g >> 6) as usize] += 1;
                hist_b[(b >> 6) as usize] += 1;
            }
        }
        Some((sw, sh, luma, hist_r, hist_g, hist_b))
    }

    fn encode_with_format(fb: &[u8], w: usize, h: usize, fmt: PixelFormat) -> [i8; EMBED_DIM] {
        let Some((sw, sh, luma, hist_r, hist_g, hist_b)) = Self::sample_thumbnail(fb, w, h, fmt)
        else {
            return [0i8; EMBED_DIM];
        };

        let total_px = (sw * sh) as i64;
        if total_px == 0 {
            return [0i8; EMBED_DIM];
        }

        // Accumulate 8x8 spatial patch luminance & global 4-bin luminance histogram.
        let mut patch_y_sum = [0u64; PATCH_COUNT];
        let mut patch_cnt = [0u64; PATCH_COUNT];
        let mut hist_y = [0u32; 4];

        for sy in 0..sh {
            let py = (sy * PATCH_GRID) / sh;
            for sx in 0..sw {
                let px = (sx * PATCH_GRID) / sw;
                let yv = luma[sy * sw + sx];
                let pidx = py * PATCH_GRID + px;
                patch_y_sum[pidx] += yv as u64;
                patch_cnt[pidx] += 1;
                hist_y[(yv >> 6) as usize] += 1;
            }
        }

        // Compute 3x3 Sobel gradients on the sampled luminance plane and pool into 8x8 patches.
        let mut patch_g_sum = [0u64; PATCH_COUNT];
        let mut patch_aniso_sum = [0i64; PATCH_COUNT];
        let mut orient_hist = [0u64; 8];
        let mut total_edge: u64 = 0;

        let sample_clamped = |x: isize, y: isize| -> i32 {
            let cx = x.clamp(0, (sw - 1) as isize) as usize;
            let cy = y.clamp(0, (sh - 1) as isize) as usize;
            luma[cy * sw + cx] as i32
        };

        for sy in 0..sh {
            let iy = sy as isize;
            let py = (sy * PATCH_GRID) / sh;
            for sx in 0..sw {
                let ix = sx as isize;
                let px = (sx * PATCH_GRID) / sw;
                let pidx = py * PATCH_GRID + px;

                let p00 = sample_clamped(ix - 1, iy - 1);
                let p10 = sample_clamped(ix, iy - 1);
                let p20 = sample_clamped(ix + 1, iy - 1);
                let p01 = sample_clamped(ix - 1, iy);
                let p21 = sample_clamped(ix + 1, iy);
                let p02 = sample_clamped(ix - 1, iy + 1);
                let p12 = sample_clamped(ix, iy + 1);
                let p22 = sample_clamped(ix + 1, iy + 1);

                let gx = -p00 + p20 - 2 * p01 + 2 * p21 - p02 + p22;
                let gy = -p00 - 2 * p10 - p20 + p02 + 2 * p12 + p22;

                let agx = gx.unsigned_abs() as u64;
                let agy = gy.unsigned_abs() as u64;
                let mag = isqrt_u64(agx * agx + agy * agy);

                patch_g_sum[pidx] += mag;
                patch_aniso_sum[pidx] += (agx as i64) - (agy as i64);

                if mag > 0 {
                    let bin = sobel_octant(gx, gy);
                    orient_hist[bin] += mag;
                    total_edge += mag;
                }
            }
        }

        let mut raw = [0i64; EMBED_DIM];

        // Block 0 (0..16): 4x4 macro-grid pooled luminance from 8x8 patches, centered at 128.
        for my in 0..4usize {
            for mx in 0..4usize {
                let mut sum_y: u64 = 0;
                let mut cnt: u64 = 0;
                for dy in 0..2usize {
                    for dx in 0..2usize {
                        let pidx = (my * 2 + dy) * PATCH_GRID + (mx * 2 + dx);
                        sum_y += patch_y_sum[pidx];
                        cnt += patch_cnt[pidx];
                    }
                }
                let mean_y = if cnt > 0 { (sum_y / cnt) as i64 } else { 0 };
                raw[my * 4 + mx] = mean_y - 128;
            }
        }

        // Block 1 (16..32): 4-bin Y, R, G, B histograms scaled to [0, 256] and centered at 64.
        let fill_hist = |dst: &mut [i64], hist: &[u32; 4]| {
            for i in 0..4 {
                let scaled = ((hist[i] as i64) * 256) / total_px;
                dst[i] = scaled - 64;
            }
        };
        fill_hist(&mut raw[16..20], &hist_y);
        fill_hist(&mut raw[20..24], &hist_r);
        fill_hist(&mut raw[24..28], &hist_g);
        fill_hist(&mut raw[28..32], &hist_b);

        // Block 2 (32..48): 4x4 macro-grid Sobel edge magnitude pooled from 8x8 patches.
        for my in 0..4usize {
            for mx in 0..4usize {
                let mut sum_g: u64 = 0;
                let mut cnt: u64 = 0;
                for dy in 0..2usize {
                    for dx in 0..2usize {
                        let pidx = (my * 2 + dy) * PATCH_GRID + (mx * 2 + dx);
                        sum_g += patch_g_sum[pidx];
                        cnt += patch_cnt[pidx];
                    }
                }
                let mean_g = if cnt > 0 { (sum_g / cnt) as i64 } else { 0 };
                raw[32 + my * 4 + mx] = (mean_g >> 2).min(255);
            }
        }

        // Block 3a (48..56): 8-bin Sobel edge orientation histogram (weighted by total edge energy).
        if total_edge > 0 {
            for bin in 0..8usize {
                raw[48 + bin] = ((orient_hist[bin] * 256) / total_edge) as i64;
            }
        }

        // Block 3b (56..64): 4 horizontal-band + 4 vertical-band |Gx|-|Gy| anisotropy scores.
        for band in 0..4usize {
            let mut h_aniso: i64 = 0;
            let mut h_cnt: i64 = 0;
            let mut v_aniso: i64 = 0;
            let mut v_cnt: i64 = 0;
            for step in 0..2usize {
                let row = band * 2 + step;
                let col = band * 2 + step;
                for k in 0..PATCH_GRID {
                    let hidx = row * PATCH_GRID + k;
                    h_aniso += patch_aniso_sum[hidx];
                    h_cnt += patch_cnt[hidx] as i64;

                    let vidx = k * PATCH_GRID + col;
                    v_aniso += patch_aniso_sum[vidx];
                    v_cnt += patch_cnt[vidx] as i64;
                }
            }
            raw[56 + band] = if h_cnt > 0 {
                (h_aniso / (h_cnt * 4)).clamp(-255, 255)
            } else {
                0
            };
            raw[60 + band] = if v_cnt > 0 {
                (v_aniso / (v_cnt * 4)).clamp(-255, 255)
            } else {
                0
            };
        }

        l2_normalize_i8(&raw)
    }
}

/// Maps a non-zero Sobel gradient `(gx, gy)` to one of 8 45-degree integer octants (`0..8`).
#[inline]
fn sobel_octant(gx: i32, gy: i32) -> usize {
    let agx = gx.unsigned_abs();
    let agy = gy.unsigned_abs();
    match (gx >= 0, gy >= 0, agx >= agy) {
        (true, true, true) => 0,
        (true, true, false) => 1,
        (false, true, false) => 2,
        (false, true, true) => 3,
        (false, false, true) => 4,
        (false, false, false) => 5,
        (true, false, false) => 6,
        (true, false, true) => 7,
    }
}

// ============================================================================
// 2. Local Pure-Integer RAG Vector Index
// ============================================================================

/// 64-bit FNV-1a hash over a byte slice.
#[inline]
fn fnv1a_64(bytes: &[u8], seed: u64) -> u64 {
    let mut h = seed;
    for &b in bytes {
        h ^= b as u64;
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

/// Projects a single signed feature into 2 independent coordinates of `acc`.
#[inline]
fn project_feature(acc: &mut [i64; EMBED_DIM], bytes: &[u8], weight: i64) {
    const FNV_OFFSET_A: u64 = 0xcbf2_9ce4_8422_2325;
    const FNV_OFFSET_B: u64 = 0x8422_2325_cbf2_9ce4;

    let h1 = fnv1a_64(bytes, FNV_OFFSET_A);
    let idx1 = (h1 as usize) & (EMBED_DIM - 1);
    let sign1 = if ((h1 >> 32) & 1) == 0 { 1i64 } else { -1i64 };
    acc[idx1] += sign1 * weight;

    let h2 = fnv1a_64(bytes, FNV_OFFSET_B);
    let idx2 = (h2 as usize) & (EMBED_DIM - 1);
    let sign2 = if ((h2 >> 33) & 1) == 0 { 1i64 } else { -1i64 };
    acc[idx2] += sign2 * weight;
}

/// Returns true if byte belongs to a lexical token (ASCII alphanumeric, `_`, or UTF-8 lead/cont).
#[inline]
fn is_token_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b >= 0x80
}

/// Deterministic pure-integer signed hash-projection text embedder (`embed_text_64`).
///
/// Combines word-level signed projections (weight 16) with character/byte 3-gram
/// projections (weight 4), then L2-normalizes to an INT8 embedding via `isqrt_u128`.
#[allow(dead_code)]
pub fn embed_text_64(text: &str) -> [i8; EMBED_DIM] {
    let mut acc = [0i64; EMBED_DIM];
    let mut token_buf = [0u8; 64];
    let mut token_len: usize = 0;

    let flush_token = |buf: &[u8], acc: &mut [i64; EMBED_DIM]| {
        if buf.is_empty() {
            return;
        }
        project_feature(acc, buf, 16);
        if buf.len() >= 3 {
            for win in buf.windows(3) {
                project_feature(acc, win, 4);
            }
        }
    };

    for &b in text.as_bytes() {
        if is_token_byte(b) {
            let norm = if b.is_ascii_uppercase() { b + 32 } else { b };
            if token_len < token_buf.len() {
                token_buf[token_len] = norm;
                token_len += 1;
            }
        } else if token_len > 0 {
            flush_token(&token_buf[..token_len], &mut acc);
            token_len = 0;
        }
    }
    if token_len > 0 {
        flush_token(&token_buf[..token_len], &mut acc);
    }

    l2_normalize_i8(&acc)
}

/// Stored document entry inside `IntRagIndex`.
#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RagDoc {
    pub doc_id: u32,
    pub title: String,
    pub chunk_text: String,
    pub embedding: [i8; EMBED_DIM],
    pub norm_sq: u64,
}

/// Ranked Top-K retrieval result from `IntRagIndex::search_top_k`.
#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RagHit {
    pub doc_id: u32,
    pub title: String,
    pub chunk_text: String,
    pub score_q15: i32,
    pub dot_q: i32,
}

/// Local pure-integer vector index supporting multimodal text & image embeddings.
#[allow(dead_code)]
#[derive(Clone, Debug, Default)]
pub struct IntRagIndex {
    docs: Vec<RagDoc>,
}

#[allow(dead_code)]
impl IntRagIndex {
    /// Creates an empty vector index.
    pub fn new() -> Self {
        Self { docs: Vec::new() }
    }

    /// Number of indexed chunks.
    #[inline]
    pub fn len(&self) -> usize {
        self.docs.len()
    }

    /// Returns `true` when no documents are indexed.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.docs.is_empty()
    }

    /// Inserts or replaces a document chunk with an explicit 64-dim INT8 embedding.
    pub fn upsert(&mut self, doc_id: u32, title: &str, chunk_text: &str, vec64: [i8; EMBED_DIM]) {
        let norm_sq = norm_sq_i8(&vec64);
        if let Some(existing) = self.docs.iter_mut().find(|d| d.doc_id == doc_id) {
            existing.title.clear();
            existing.title.push_str(title);
            existing.chunk_text.clear();
            existing.chunk_text.push_str(chunk_text);
            existing.embedding = vec64;
            existing.norm_sq = norm_sq;
            return;
        }
        self.docs.push(RagDoc {
            doc_id,
            title: String::from(title),
            chunk_text: String::from(chunk_text),
            embedding: vec64,
            norm_sq,
        });
    }

    /// Inserts or replaces a text chunk using `embed_text_64(title + " " + chunk_text)`.
    pub fn upsert_text(&mut self, doc_id: u32, title: &str, chunk_text: &str) {
        let mut combined = String::with_capacity(title.len() + 1 + chunk_text.len());
        combined.push_str(title);
        combined.push(' ');
        combined.push_str(chunk_text);
        let vec64 = embed_text_64(&combined);
        self.upsert(doc_id, title, chunk_text, vec64);
    }

    /// Executes two-stage Top-K search:
    /// - Stage 1: quantized INT8 dot-product shortlist (`max(k * 4, k + 8)` candidates).
    /// - Stage 2: exact Q15 cosine re-ranking using `isqrt_u128`.
    pub fn search_top_k(&self, query_vec: &[i8; EMBED_DIM], k: usize) -> Vec<RagHit> {
        if k == 0 || self.docs.is_empty() {
            return Vec::new();
        }
        let q_norm_sq = norm_sq_i8(query_vec);
        if q_norm_sq == 0 {
            return Vec::new();
        }

        // Stage 1: quantized INT8 dot product scoring.
        let mut stage1: Vec<(usize, i32, u32)> = self
            .docs
            .iter()
            .enumerate()
            .filter(|(_, doc)| doc.norm_sq > 0)
            .map(|(idx, doc)| (idx, dot_i8_i32(query_vec, &doc.embedding), doc.doc_id))
            .collect();

        stage1.sort_unstable_by(|a, b| b.1.cmp(&a.1).then_with(|| a.2.cmp(&b.2)));

        let shortlist_cap = k.saturating_mul(4).max(k.saturating_add(8));
        if stage1.len() > shortlist_cap {
            stage1.truncate(shortlist_cap);
        }

        // Stage 2: exact Q15 cosine re-ranking.
        let mut ranked: Vec<(usize, i32, i32, u32)> = stage1
            .into_iter()
            .map(|(idx, dot_q, doc_id)| {
                let score_q15 = cosine_with_norms_q15(dot_q, q_norm_sq, self.docs[idx].norm_sq);
                (idx, score_q15, dot_q, doc_id)
            })
            .collect();

        ranked.sort_unstable_by(|a, b| {
            b.1.cmp(&a.1)
                .then_with(|| b.2.cmp(&a.2))
                .then_with(|| a.3.cmp(&b.3))
        });
        ranked.truncate(k);

        ranked
            .into_iter()
            .map(|(idx, score_q15, dot_q, _)| {
                let doc = &self.docs[idx];
                RagHit {
                    doc_id: doc.doc_id,
                    title: doc.title.clone(),
                    chunk_text: doc.chunk_text.clone(),
                    score_q15,
                    dot_q,
                }
            })
            .collect()
    }

    /// Formats retrieved hits into a compact grounded context block bounded by `max_chars` bytes.
    pub fn format_rag_context(hits: &[RagHit], max_chars: usize) -> String {
        const HEADER: &str = "[RAG]\n";
        const FOOTER: &str = "[/RAG]";

        if hits.is_empty() || max_chars == 0 {
            return String::new();
        }
        let min_envelope = HEADER.len() + FOOTER.len();
        if max_chars < min_envelope {
            return String::new();
        }

        let body_limit = max_chars - FOOTER.len();
        let mut out = String::with_capacity(max_chars.min(512));
        out.push_str(HEADER);

        let mut line = String::new();
        for (rank, hit) in hits.iter().enumerate() {
            line.clear();
            let _ = write!(
                &mut line,
                "#{} doc={} s={} {}: {}\n",
                rank + 1,
                hit.doc_id,
                hit.score_q15,
                hit.title,
                hit.chunk_text
            );
            let remaining = body_limit.saturating_sub(out.len());
            if remaining == 0 {
                break;
            }
            if line.len() <= remaining {
                out.push_str(&line);
            } else if remaining >= 2 {
                // Append UTF-8-safe truncated line keeping trailing newline inside budget.
                let slice_budget = remaining - 1;
                push_utf8_prefix(&mut out, &line, slice_budget);
                out.push('\n');
                break;
            } else {
                break;
            }
        }

        out.push_str(FOOTER);
        out
    }
}

/// Appends the longest valid UTF-8 prefix of `src` whose byte length is `<= max_bytes`.
fn push_utf8_prefix(dst: &mut String, src: &str, max_bytes: usize) {
    if max_bytes == 0 {
        return;
    }
    let mut end = src.len().min(max_bytes);
    while end > 0 && !src.is_char_boundary(end) {
        end -= 1;
    }
    dst.push_str(&src[..end]);
}

// ============================================================================
// 3. Grammar-Constrained JSON Tool-Calling Sampler
// ============================================================================

/// Outer finite-state automaton states for tool-call JSON generation.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JsonState {
    ExpectObjectStart,
    ExpectKey,
    ExpectColon,
    ExpectValue,
    ExpectCommaOrEnd,
    Complete,
    Rejected,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Container {
    Object,
    Array,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SubState {
    Ready,
    InKeyString { escaped: bool, unicode_hex: u8 },
    InValString { escaped: bool, unicode_hex: u8 },
    InNumber { seen_digit: bool, leading_zero: bool },
    InLiteral { target: &'static [u8], pos: usize },
}

/// Finite-state JSON schema automaton that masks invalid candidate tokens out of LLM logits.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug)]
pub struct JsonGrammarMask {
    state: JsonState,
    sub: SubState,
    stack: [Container; MAX_JSON_DEPTH],
    depth: usize,
    just_saw_comma: bool,
    allow_empty_object: bool,
    allowed_keys: Option<&'static [&'static str]>,
    key_buf: [u8; MAX_KEY_LEN],
    key_len: usize,
}

#[inline]
fn is_json_ws(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\r' | b'\n')
}

#[inline]
fn is_simple_escape(b: u8) -> bool {
    matches!(b, b'"' | b'\\' | b'/' | b'b' | b'f' | b'n' | b'r' | b't')
}

#[allow(dead_code)]
impl JsonGrammarMask {
    /// Creates a general-purpose JSON object automaton (`{ ... }`).
    pub const fn new() -> Self {
        Self {
            state: JsonState::ExpectObjectStart,
            sub: SubState::Ready,
            stack: [Container::Object; MAX_JSON_DEPTH],
            depth: 0,
            just_saw_comma: false,
            allow_empty_object: true,
            allowed_keys: None,
            key_buf: [0u8; MAX_KEY_LEN],
            key_len: 0,
        }
    }

    /// Creates a strict tool-call schema automaton requiring a non-empty object whose keys
    /// all belong to `allowed_keys`.
    pub const fn for_tool_call(allowed_keys: &'static [&'static str]) -> Self {
        Self {
            allow_empty_object: false,
            allowed_keys: Some(allowed_keys),
            ..Self::new()
        }
    }

    /// Current outer automaton state.
    #[inline]
    pub const fn state(&self) -> JsonState {
        self.state
    }

    /// Returns `true` when a balanced, syntactically complete JSON object has been emitted.
    #[inline]
    pub const fn is_complete(&self) -> bool {
        matches!(self.state, JsonState::Complete)
    }

    /// Current nesting depth of open objects and arrays.
    #[inline]
    pub const fn depth(&self) -> usize {
        self.depth
    }

    /// Returns `true` if `token` is a legal non-empty continuation from the current state.
    pub fn is_token_allowed(&self, token: &str) -> bool {
        if token.is_empty() || matches!(self.state, JsonState::Complete | JsonState::Rejected) {
            return false;
        }
        let mut trial = *self;
        for &b in token.as_bytes() {
            if trial.step_byte(b).is_err() {
                return false;
            }
        }
        true
    }

    /// Advances the automaton atomically over all bytes of `token`.
    /// On error, `self` is left unchanged so callers can sample another candidate.
    pub fn advance(&mut self, token: &str) -> Result<JsonState, &'static str> {
        if token.is_empty() {
            return Err("Empty token cannot advance JSON grammar");
        }
        let mut trial = *self;
        for &b in token.as_bytes() {
            trial.step_byte(b)?;
        }
        *self = trial;
        Ok(self.state)
    }

    /// Masks all invalid candidate tokens in `vocab` by replacing their logits with `MASKED_LOGIT`.
    pub fn mask_logits(&self, vocab: &[&str], logits: &[i32]) -> Result<Vec<i32>, &'static str> {
        if vocab.len() != logits.len() {
            return Err("vocab and logits length mismatch");
        }
        let mut masked = Vec::with_capacity(logits.len());
        for (tok, &logit) in vocab.iter().zip(logits.iter()) {
            if self.is_token_allowed(tok) {
                masked.push(logit);
            } else {
                masked.push(MASKED_LOGIT);
            }
        }
        Ok(masked)
    }

    /// Selects the highest-logit grammar-valid token from `(vocab, logits)`.
    pub fn select_next_token<'a>(&self, vocab: &[&'a str], logits: &[i32]) -> Option<(usize, &'a str)> {
        if vocab.len() != logits.len() {
            return None;
        }
        let mut best: Option<(usize, i32, &'a str)> = None;
        for (idx, (&tok, &logit)) in vocab.iter().zip(logits.iter()).enumerate() {
            if !self.is_token_allowed(tok) {
                continue;
            }
            match best {
                None => best = Some((idx, logit, tok)),
                Some((_, best_logit, _)) if logit > best_logit => best = Some((idx, logit, tok)),
                _ => {}
            }
        }
        best.map(|(idx, _, tok)| (idx, tok))
    }

    /// Checks whether `text` is a single complete syntactically valid JSON object.
    pub fn validate_json(text: &str) -> bool {
        Self::validate_with_schema(text, None)
    }

    /// Checks whether `text` is a complete valid JSON object satisfying optional `allowed_keys`.
    pub fn validate_with_schema(text: &str, allowed_keys: Option<&'static [&'static str]>) -> bool {
        let mut mask = match allowed_keys {
            Some(keys) => Self::for_tool_call(keys),
            None => Self::new(),
        };
        if mask.advance(text).is_err() {
            return false;
        }
        mask.is_complete()
    }

    fn key_prefix_allowed(&self) -> bool {
        let Some(keys) = self.allowed_keys else {
            return true;
        };
        let prefix = &self.key_buf[..self.key_len];
        keys.iter().any(|k| k.as_bytes().starts_with(prefix))
    }

    fn key_exact_allowed(&self) -> bool {
        if self.key_len == 0 {
            return false;
        }
        let Some(keys) = self.allowed_keys else {
            return true;
        };
        let key = &self.key_buf[..self.key_len];
        keys.iter().any(|k| k.as_bytes() == key)
    }

    fn push_container(&mut self, c: Container) -> Result<(), &'static str> {
        if self.depth >= MAX_JSON_DEPTH {
            return Err("JSON nesting depth exceeded");
        }
        self.stack[self.depth] = c;
        self.depth += 1;
        Ok(())
    }

    fn pop_container(&mut self, expected: Container) -> Result<(), &'static str> {
        if self.depth == 0 || self.stack[self.depth - 1] != expected {
            return Err("Unbalanced JSON closing delimiter");
        }
        self.depth -= 1;
        self.just_saw_comma = false;
        self.state = if self.depth == 0 {
            JsonState::Complete
        } else {
            JsonState::ExpectCommaOrEnd
        };
        Ok(())
    }

    fn step_byte(&mut self, b: u8) -> Result<(), &'static str> {
        match self.sub {
            SubState::Ready => self.step_ready(b),
            SubState::InKeyString { escaped, unicode_hex } => {
                self.step_key_string(b, escaped, unicode_hex)
            }
            SubState::InValString { escaped, unicode_hex } => {
                self.step_val_string(b, escaped, unicode_hex)
            }
            SubState::InNumber { seen_digit, leading_zero } => {
                self.step_number(b, seen_digit, leading_zero)
            }
            SubState::InLiteral { target, pos } => self.step_literal(b, target, pos),
        }
    }

    fn step_ready(&mut self, b: u8) -> Result<(), &'static str> {
        match self.state {
            JsonState::ExpectObjectStart => {
                if is_json_ws(b) {
                    Ok(())
                } else if b == b'{' {
                    self.push_container(Container::Object)?;
                    self.just_saw_comma = false;
                    self.state = JsonState::ExpectKey;
                    Ok(())
                } else {
                    Err("Expected '{' at JSON object start")
                }
            }
            JsonState::ExpectKey => {
                if is_json_ws(b) {
                    Ok(())
                } else if b == b'"' {
                    self.key_len = 0;
                    self.sub = SubState::InKeyString {
                        escaped: false,
                        unicode_hex: 0,
                    };
                    Ok(())
                } else if b == b'}' && !self.just_saw_comma && self.allow_empty_object {
                    self.pop_container(Container::Object)
                } else {
                    Err("Expected quoted key")
                }
            }
            JsonState::ExpectColon => {
                if is_json_ws(b) {
                    Ok(())
                } else if b == b':' {
                    self.state = JsonState::ExpectValue;
                    Ok(())
                } else {
                    Err("Expected ':' after key")
                }
            }
            JsonState::ExpectValue => {
                if is_json_ws(b) {
                    return Ok(());
                }
                let in_array = self.depth > 0 && self.stack[self.depth - 1] == Container::Array;
                match b {
                    b'"' => {
                        self.sub = SubState::InValString {
                            escaped: false,
                            unicode_hex: 0,
                        };
                        Ok(())
                    }
                    b't' => {
                        self.sub = SubState::InLiteral {
                            target: b"true",
                            pos: 1,
                        };
                        Ok(())
                    }
                    b'f' => {
                        self.sub = SubState::InLiteral {
                            target: b"false",
                            pos: 1,
                        };
                        Ok(())
                    }
                    b'n' => {
                        self.sub = SubState::InLiteral {
                            target: b"null",
                            pos: 1,
                        };
                        Ok(())
                    }
                    b'-' => {
                        self.sub = SubState::InNumber {
                            seen_digit: false,
                            leading_zero: false,
                        };
                        Ok(())
                    }
                    b'0' => {
                        self.sub = SubState::InNumber {
                            seen_digit: true,
                            leading_zero: true,
                        };
                        Ok(())
                    }
                    b'1'..=b'9' => {
                        self.sub = SubState::InNumber {
                            seen_digit: true,
                            leading_zero: false,
                        };
                        Ok(())
                    }
                    b'{' => {
                        self.push_container(Container::Object)?;
                        self.just_saw_comma = false;
                        self.state = JsonState::ExpectKey;
                        Ok(())
                    }
                    b'[' => {
                        self.push_container(Container::Array)?;
                        self.just_saw_comma = false;
                        self.state = JsonState::ExpectValue;
                        Ok(())
                    }
                    b']' if in_array && !self.just_saw_comma => {
                        self.pop_container(Container::Array)
                    }
                    _ => Err("Expected valid JSON value"),
                }
            }
            JsonState::ExpectCommaOrEnd => {
                if is_json_ws(b) {
                    return Ok(());
                }
                if self.depth == 0 {
                    return Err("Unexpected token outside root object");
                }
                let top = self.stack[self.depth - 1];
                match (top, b) {
                    (Container::Object, b',') => {
                        self.just_saw_comma = true;
                        self.state = JsonState::ExpectKey;
                        Ok(())
                    }
                    (Container::Object, b'}') => self.pop_container(Container::Object),
                    (Container::Array, b',') => {
                        self.just_saw_comma = true;
                        self.state = JsonState::ExpectValue;
                        Ok(())
                    }
                    (Container::Array, b']') => self.pop_container(Container::Array),
                    _ => Err("Expected ',' or matching closing delimiter"),
                }
            }
            JsonState::Complete => Err("JSON object already complete"),
            JsonState::Rejected => Err("JSON grammar rejected"),
        }
    }

    fn step_key_string(
        &mut self,
        b: u8,
        escaped: bool,
        unicode_hex: u8,
    ) -> Result<(), &'static str> {
        if unicode_hex > 0 {
            if !b.is_ascii_hexdigit() || self.allowed_keys.is_some() {
                return Err("Invalid unicode escape in key");
            }
            self.sub = SubState::InKeyString {
                escaped: false,
                unicode_hex: unicode_hex - 1,
            };
            return Ok(());
        }
        if escaped {
            if self.allowed_keys.is_some() {
                return Err("Escapes disallowed in schema-constrained key");
            }
            if b == b'u' {
                self.sub = SubState::InKeyString {
                    escaped: false,
                    unicode_hex: 4,
                };
                return Ok(());
            }
            if is_simple_escape(b) {
                self.sub = SubState::InKeyString {
                    escaped: false,
                    unicode_hex: 0,
                };
                return Ok(());
            }
            return Err("Invalid escape sequence in key");
        }
        if b == b'"' {
            if !self.key_exact_allowed() {
                return Err("Empty or schema-disallowed key");
            }
            self.sub = SubState::Ready;
            self.just_saw_comma = false;
            self.state = JsonState::ExpectColon;
            return Ok(());
        }
        if b == b'\\' {
            if self.allowed_keys.is_some() {
                return Err("Escapes disallowed in schema-constrained key");
            }
            self.sub = SubState::InKeyString {
                escaped: true,
                unicode_hex: 0,
            };
            return Ok(());
        }
        if b < 0x20 {
            return Err("Unescaped control byte in key");
        }
        if self.key_len < MAX_KEY_LEN {
            self.key_buf[self.key_len] = b;
            self.key_len += 1;
            if !self.key_prefix_allowed() {
                return Err("Key does not match tool schema");
            }
        } else if self.allowed_keys.is_some() {
            return Err("Key exceeds schema max length");
        }
        Ok(())
    }

    fn step_val_string(
        &mut self,
        b: u8,
        escaped: bool,
        unicode_hex: u8,
    ) -> Result<(), &'static str> {
        if unicode_hex > 0 {
            if !b.is_ascii_hexdigit() {
                return Err("Invalid unicode escape in string value");
            }
            self.sub = SubState::InValString {
                escaped: false,
                unicode_hex: unicode_hex - 1,
            };
            return Ok(());
        }
        if escaped {
            if b == b'u' {
                self.sub = SubState::InValString {
                    escaped: false,
                    unicode_hex: 4,
                };
                return Ok(());
            }
            if is_simple_escape(b) {
                self.sub = SubState::InValString {
                    escaped: false,
                    unicode_hex: 0,
                };
                return Ok(());
            }
            return Err("Invalid escape sequence in string value");
        }
        if b == b'"' {
            self.sub = SubState::Ready;
            self.just_saw_comma = false;
            self.state = JsonState::ExpectCommaOrEnd;
            Ok(())
        } else if b == b'\\' {
            self.sub = SubState::InValString {
                escaped: true,
                unicode_hex: 0,
            };
            Ok(())
        } else if b < 0x20 {
            Err("Unescaped control byte in string value")
        } else {
            Ok(())
        }
    }

    fn step_number(
        &mut self,
        b: u8,
        seen_digit: bool,
        leading_zero: bool,
    ) -> Result<(), &'static str> {
        if b == b'0' {
            if seen_digit && leading_zero {
                return Err("Leading zeros disallowed in JSON number");
            }
            self.sub = SubState::InNumber {
                seen_digit: true,
                leading_zero: !seen_digit,
            };
            Ok(())
        } else if b.is_ascii_digit() {
            if leading_zero {
                return Err("Leading zeros disallowed in JSON number");
            }
            self.sub = SubState::InNumber {
                seen_digit: true,
                leading_zero: false,
            };
            Ok(())
        } else if seen_digit && (is_json_ws(b) || matches!(b, b',' | b'}' | b']')) {
            self.sub = SubState::Ready;
            self.just_saw_comma = false;
            self.state = JsonState::ExpectCommaOrEnd;
            self.step_ready(b)
        } else {
            Err("Invalid byte in JSON integer number")
        }
    }

    fn step_literal(
        &mut self,
        b: u8,
        target: &'static [u8],
        pos: usize,
    ) -> Result<(), &'static str> {
        if pos >= target.len() || b != target[pos] {
            return Err("Invalid JSON literal");
        }
        let next = pos + 1;
        if next == target.len() {
            self.sub = SubState::Ready;
            self.just_saw_comma = false;
            self.state = JsonState::ExpectCommaOrEnd;
        } else {
            self.sub = SubState::InLiteral { target, pos: next };
        }
        Ok(())
    }
}

impl Default for JsonGrammarMask {
    fn default() -> Self {
        Self::new()
    }
}

// ============================================================================
// 4. Comprehensive Self-Test
// ============================================================================

/// Exercises `VisionEncoderInt8`, `IntRagIndex`, and `JsonGrammarMask` end-to-end.
#[allow(dead_code)]
pub fn ai_multimodal_selftest() -> bool {
    // 0. Exact integer sqrt & L2 norm sanity.
    if isqrt_u128(0) != 0
        || isqrt_u128(1) != 1
        || isqrt_u128(15) != 3
        || isqrt_u128(16) != 4
        || isqrt_u128(u128::MAX) != u64::MAX
    {
        return false;
    }

    // 1. VisionEncoderInt8: identical & shifted frames score > 24_000 / 32_768;
    //    structurally distinct frames score strictly lower.
    let w = 32usize;
    let h = 32usize;
    let make_box_frame = |ox: usize, oy: usize, fg: (u8, u8, u8), bg: (u8, u8, u8)| -> Vec<u8> {
        let mut buf = Vec::with_capacity(w * h * 4);
        for y in 0..h {
            for x in 0..w {
                let inside = x >= ox && x < ox + 12 && y >= oy && y < oy + 12;
                let (r, g, b) = if inside { fg } else { bg };
                buf.push(b);
                buf.push(g);
                buf.push(r);
                buf.push(255);
            }
        }
        buf
    };
    let make_hstripes_frame = || -> Vec<u8> {
        let mut buf = Vec::with_capacity(w * h * 4);
        for y in 0..h {
            let dark = (y / 2) % 2 == 0;
            for _x in 0..w {
                let (r, g, b) = if dark { (15, 25, 40) } else { (240, 235, 220) };
                buf.push(b);
                buf.push(g);
                buf.push(r);
                buf.push(255);
            }
        }
        buf
    };
    let make_vstripes_frame = || -> Vec<u8> {
        let mut buf = Vec::with_capacity(w * h * 4);
        for _y in 0..h {
            for x in 0..w {
                let dark = (x / 2) % 2 == 0;
                let (r, g, b) = if dark { (10, 60, 200) } else { (25, 230, 80) };
                buf.push(b);
                buf.push(g);
                buf.push(r);
                buf.push(255);
            }
        }
        buf
    };

    let img_base = make_box_frame(8, 8, (230, 60, 40), (20, 30, 50));
    let img_shift = make_box_frame(9, 9, (230, 60, 40), (20, 30, 50));
    let img_hstripes = make_hstripes_frame();
    let img_vstripes = make_vstripes_frame();

    let emb_base = VisionEncoderInt8::encode_image_bgra(&img_base, w, h);
    let emb_same = VisionEncoderInt8::encode_image_bgra(&img_base, w, h);
    let emb_shift = VisionEncoderInt8::encode_image_bgra(&img_shift, w, h);
    let emb_hstripes = VisionEncoderInt8::encode_image_bgra(&img_hstripes, w, h);
    let emb_vstripes = VisionEncoderInt8::encode_image_bgra(&img_vstripes, w, h);

    // Non-degenerate embeddings within L2 sphere bound.
    let base_norm_sq = norm_sq_i8(&emb_base);
    if base_norm_sq == 0 || base_norm_sq > 130 * 130 {
        return false;
    }

    let sim_ident = VisionEncoderInt8::cosine_similarity_q15(&emb_base, &emb_same);
    let sim_shift = VisionEncoderInt8::cosine_similarity_q15(&emb_base, &emb_shift);
    let sim_diff_h = VisionEncoderInt8::cosine_similarity_q15(&emb_base, &emb_hstripes);
    let sim_diff_v = VisionEncoderInt8::cosine_similarity_q15(&emb_base, &emb_vstripes);
    let sim_hv = VisionEncoderInt8::cosine_similarity_q15(&emb_hstripes, &emb_vstripes);

    if sim_ident != Q15_ONE {
        return false;
    }
    if sim_shift <= 24_000 {
        return false;
    }
    if sim_diff_h >= sim_shift || sim_diff_v >= sim_shift || sim_hv >= sim_shift {
        return false;
    }

    // Verify 8x8 patch extraction sees the bright box patch vs dark background corner.
    let patches = VisionEncoderInt8::extract_patch_luminance_8x8(&img_base, w, h);
    if patches[3 * 8 + 3] <= patches[0] {
        return false;
    }

    // Invalid/truncated framebuffer boundary returns zero embedding safely.
    if VisionEncoderInt8::encode_image_bgra(&[0u8; 8], w, h) != [0i8; EMBED_DIM] {
        return false;
    }
    if VisionEncoderInt8::encode_image_bgra(&[], 0, 0) != [0i8; EMBED_DIM] {
        return false;
    }

    // 2. IntRagIndex: deterministic text embeddings, multimodal upsert, Top-K search & context.
    let mut rag = IntRagIndex::new();
    rag.upsert_text(
        1,
        "Click OK Button",
        "Confirm dialog prompt by clicking ok button with user consent",
    );
    rag.upsert_text(
        2,
        "TCP Socket Firewall",
        "Drop malformed ipv4 packet headers on ingress network port",
    );
    rag.upsert_text(
        3,
        "Display Compositor",
        "Dirty rectangle damage tracking avoids full framebuffer redraw",
    );
    rag.upsert_text(
        4,
        "Kernel Timer Tick",
        "Programmable interval timer drives preemptive thread scheduling",
    );
    // Upsert idempotency: updating doc_id=2 replaces content in place without growing len.
    rag.upsert_text(
        2,
        "Network Firewall Rule",
        "Drop malformed tcp packet headers on ingress socket port",
    );
    if rag.len() != 4 {
        return false;
    }
    // Index image embedding alongside text documents.
    rag.upsert(10, "Dialog Snapshot", "Captured OK dialog thumbnail", emb_base);
    if rag.len() != 5 {
        return false;
    }

    let q_text = embed_text_64("click ok button confirm dialog");
    let q_text_repeat = embed_text_64("click ok button confirm dialog");
    if q_text != q_text_repeat {
        return false;
    }
    let text_hits = rag.search_top_k(&q_text, 2);
    if text_hits.len() != 2 || text_hits[0].doc_id != 1 || text_hits[0].score_q15 <= text_hits[1].score_q15 {
        return false;
    }

    let img_hits = rag.search_top_k(&emb_shift, 2);
    if img_hits.len() != 2 || img_hits[0].doc_id != 10 || img_hits[0].score_q15 <= 24_000 {
        return false;
    }

    let ctx = IntRagIndex::format_rag_context(&text_hits, 96);
    if !ctx.starts_with("[RAG]\n") || !ctx.ends_with("[/RAG]") || ctx.len() > 96 {
        return false;
    }
    if !ctx.contains("doc=1") {
        return false;
    }
    if !IntRagIndex::format_rag_context(&text_hits, 5).is_empty() {
        return false;
    }

    // 3. JsonGrammarMask: exact state progression + adversarial logit masking + rejection checks.
    static TOOL_KEYS: &[&str] = &["action", "target", "consent"];
    let mut gm = JsonGrammarMask::for_tool_call(TOOL_KEYS);
    if gm.state() != JsonState::ExpectObjectStart {
        return false;
    }

    // Deliberately rank invalid tokens ABOVE valid tokens at every step to prove masking wins.
    let vocab: &[&str] = &[
        "{",
        "}",
        ":",
        ",",
        "\"action\"",
        "\"target\"",
        "\"consent\"",
        "\"click\"",
        "\"ok_btn\"",
        "true",
        "false",
        "42",
        "action",
        "}}",
        "{{",
        ",}",
        "\"unknown\"",
        "tru",
        "]",
    ];
    let step_plans: &[(&str, JsonState)] = &[
        ("{", JsonState::ExpectKey),
        ("\"action\"", JsonState::ExpectColon),
        (":", JsonState::ExpectValue),
        ("\"click\"", JsonState::ExpectCommaOrEnd),
        (",", JsonState::ExpectKey),
        ("\"target\"", JsonState::ExpectColon),
        (":", JsonState::ExpectValue),
        ("\"ok_btn\"", JsonState::ExpectCommaOrEnd),
        (",", JsonState::ExpectKey),
        ("\"consent\"", JsonState::ExpectColon),
        (":", JsonState::ExpectValue),
        ("true", JsonState::ExpectCommaOrEnd),
        ("}", JsonState::Complete),
    ];

    let mut emitted = String::new();
    for &(expected_tok, expected_state) in step_plans {
        let mut logits = [100i32; 19];
        for (i, &tok) in vocab.iter().enumerate() {
            let boost_invalid = matches!(tok, "action" | "}}" | "{{" | ",}" | "]")
                || (gm.state() != JsonState::ExpectValue && matches!(tok, "\"unknown\"" | "tru"));
            if boost_invalid {
                logits[i] = 10_000;
            } else if tok == expected_tok {
                logits[i] = 500;
            }
        }
        let Ok(masked) = gm.mask_logits(vocab, &logits) else {
            return false;
        };
        // Every known syntactically/schema-invalid token must be masked at this state.
        for (i, &tok) in vocab.iter().enumerate() {
            let always_invalid = matches!(tok, "action" | "}}" | "{{" | ",}" | "]");
            let key_invalid = gm.state() == JsonState::ExpectKey && tok == "\"unknown\"";
            if (always_invalid || key_invalid) && masked[i] != MASKED_LOGIT {
                return false;
            }
        }
        let Some((_, chosen)) = gm.select_next_token(vocab, &logits) else {
            return false;
        };
        if chosen != expected_tok {
            return false;
        }
        let Ok(next_state) = gm.advance(chosen) else {
            return false;
        };
        if next_state != expected_state {
            return false;
        }
        emitted.push_str(chosen);
    }

    let expected_json = "{\"action\":\"click\",\"target\":\"ok_btn\",\"consent\":true}";
    if emitted != expected_json || !gm.is_complete() {
        return false;
    }
    if gm.is_token_allowed("}") || gm.is_token_allowed(" ") {
        return false;
    }
    if !JsonGrammarMask::validate_with_schema(&emitted, Some(TOOL_KEYS)) {
        return false;
    }

    // Reject malformed, unbalanced, unquoted-key, trailing-comma, and schema-violating JSON.
    let invalid_samples: &[&str] = &[
        "",
        "{action:\"click\"}",
        "{\"action\":\"click\"",
        "{\"action\":\"click\"}}",
        "{{\"action\":\"click\"}",
        "{\"action\":\"click\",}",
        "{\"action\":}",
        "{\"action\":tru}",
        "{\"action\":01}",
        "{\"action\":-}",
        "{\"action\":[1,2}",
        "{\"action\":[1,]}",
        "{\"action\":\"click\"} extra",
        "{\"\x01\":1}",
    ];
    for &bad in invalid_samples {
        if JsonGrammarMask::validate_json(bad) {
            return false;
        }
    }
    if JsonGrammarMask::validate_with_schema("{\"evil\":true}", Some(TOOL_KEYS)) {
        return false;
    }
    if JsonGrammarMask::validate_with_schema("{}", Some(TOOL_KEYS)) {
        return false;
    }

    // General-purpose JSON supports empty object, nested object, arrays, negative int, null, escapes.
    let complex_valid = "{\"ok\":true,\"n\":-7,\"empty\":{},\"arr\":[0,12,null,\"a\\\"b\\u0041\"]}";
    if !JsonGrammarMask::validate_json(complex_valid) {
        return false;
    }

    true
}

// ============================================================================
// 4. Photos Semantic Search Index & Memories Slideshow Builder (v92.0.0)
// ============================================================================

/// Metadata record stored inside [`PhotoSemanticIndex`].
#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PhotoMetadata {
    pub id: u32,
    pub path: String,
    pub title: String,
    pub date: String,
    pub dominant_rgb: (u8, u8, u8),
    pub tags: Vec<String>,
    pub embedding: [i8; EMBED_DIM],
}

/// Ranked semantic photo search result.
#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PhotoSearchHit {
    pub id: u32,
    pub path: String,
    pub title: String,
    pub date: String,
    pub score_i32: i32,
    pub matched_reason: String,
}

/// Descriptor for an auto-curated Photos Memories slideshow.
#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MemoriesSlideshow {
    pub title: String,
    pub subtitle: String,
    pub query_tag: String,
    pub photo_ids: Vec<u32>,
    pub frame_duration_ms: u32,
    pub total_duration_ms: u32,
    pub transition_style: &'static str,
}

/// Derives semantic scene/color descriptors from a dominant RGB sample using integer math.
fn derive_color_scene_tags(r: u8, g: u8, b: u8) -> &'static [&'static str] {
    let luma = rgb_to_luma(r, g, b);
    if luma < 56 {
        &["night", "dark", "evening", "shadow"]
    } else if b >= r.saturating_add(36) && b >= g.saturating_add(16) {
        &["ocean", "sea", "sky", "blue", "water"]
    } else if r >= b.saturating_add(52) && g >= b.saturating_add(16) {
        &["sunset", "warm", "golden", "dusk", "orange"]
    } else if g >= r.saturating_add(24) && g >= b.saturating_add(24) {
        &["forest", "nature", "green", "tree", "park"]
    } else if luma > 208 && r.abs_diff(g) < 22 && g.abs_diff(b) < 22 {
        &["snow", "bright", "white", "cloud", "minimal"]
    } else if r >= g.saturating_add(48) && r >= b.saturating_add(48) {
        &["red", "autumn", "warm", "vivid"]
    } else {
        &["scene", "photo", "everyday"]
    }
}

/// Expands a normalized lowercase query token to related scene/color synonyms.
fn semantic_synonyms(token: &str) -> &'static [&'static str] {
    match token {
        "ocean" | "sea" | "beach" | "water" | "wave" | "sky" | "blue" => {
            &["ocean", "sea", "beach", "water", "sky", "blue", "coast"]
        }
        "sunset" | "sunrise" | "dusk" | "dawn" | "golden" | "warm" | "orange" => {
            &["sunset", "sunrise", "dusk", "dawn", "golden", "warm", "orange"]
        }
        "night" | "dark" | "moon" | "star" | "stars" | "midnight" | "evening" => {
            &["night", "dark", "moon", "star", "midnight", "evening"]
        }
        "forest" | "tree" | "trees" | "nature" | "park" | "green" | "mountain" => {
            &["forest", "tree", "nature", "park", "green", "mountain", "leaf"]
        }
        "snow" | "winter" | "ice" | "cloud" | "white" => {
            &["snow", "winter", "ice", "cloud", "white", "bright"]
        }
        "city" | "street" | "urban" | "building" | "neon" => {
            &["city", "street", "urban", "building", "neon", "architecture"]
        }
        "food" | "coffee" | "meal" | "dinner" | "cafe" => {
            &["food", "coffee", "meal", "dinner", "cafe"]
        }
        "people" | "portrait" | "family" | "friend" | "smile" => {
            &["people", "portrait", "family", "friend", "smile"]
        }
        _ => &[],
    }
}

/// Computes integer lowercase ASCII conversion into a `String`.
fn to_lower_string(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        if ch.is_ascii_uppercase() {
            out.push((ch as u8 + 32) as char);
        } else {
            out.push(ch);
        }
    }
    out
}

/// Computes average RGB color of a tightly packed RGBA buffer using pure integer sums.
fn average_rgba_rgb(rgba: &[u8], width: usize, height: usize) -> (u8, u8, u8) {
    let Some(total) = width.checked_mul(height) else {
        return (128, 128, 128);
    };
    let Some(req) = total.checked_mul(4) else {
        return (128, 128, 128);
    };
    if total == 0 || rgba.len() < req {
        return (128, 128, 128);
    }
    let stride = (total / 4096).max(1);
    let mut sr: u64 = 0;
    let mut sg: u64 = 0;
    let mut sb: u64 = 0;
    let mut count: u64 = 0;
    let mut i = 0usize;
    while i < total {
        let off = i * 4;
        sr += rgba[off] as u64;
        sg += rgba[off + 1] as u64;
        sb += rgba[off + 2] as u64;
        count += 1;
        i += stride;
    }
    if count == 0 {
        return (128, 128, 128);
    }
    ((sr / count) as u8, (sg / count) as u8, (sb / count) as u8)
}

/// Pure-integer natural-language Photos semantic search & Memories slideshow index.
#[allow(dead_code)]
#[derive(Clone, Debug, Default)]
pub struct PhotoSemanticIndex {
    photos: Vec<PhotoMetadata>,
}

#[allow(dead_code)]
impl PhotoSemanticIndex {
    /// Creates an empty photo semantic index.
    pub fn new() -> Self {
        Self { photos: Vec::new() }
    }

    /// Number of indexed photos.
    #[inline]
    pub fn len(&self) -> usize {
        self.photos.len()
    }

    /// Returns `true` if no photos are indexed.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.photos.is_empty()
    }

    /// Indexes or replaces a photo entry with explicit metadata and dominant color.
    pub fn add_photo(
        &mut self,
        id: u32,
        path: &str,
        title: &str,
        date: &str,
        dominant_rgb: (u8, u8, u8),
        tags: &[&str],
    ) {
        let mut all_tags: Vec<String> = Vec::with_capacity(tags.len() + 6);
        let mut corpus = String::with_capacity(title.len() + date.len() + 64);
        corpus.push_str(title);
        corpus.push(' ');
        corpus.push_str(date);
        for &t in tags {
            let norm = to_lower_string(t.trim());
            if !norm.is_empty() {
                corpus.push(' ');
                corpus.push_str(&norm);
                all_tags.push(norm);
            }
        }
        for &auto_tag in derive_color_scene_tags(dominant_rgb.0, dominant_rgb.1, dominant_rgb.2) {
            if !all_tags.iter().any(|existing| existing == auto_tag) {
                corpus.push(' ');
                corpus.push_str(auto_tag);
                all_tags.push(String::from(auto_tag));
            }
        }
        let embedding = embed_text_64(&corpus);
        self.upsert_record(PhotoMetadata {
            id,
            path: String::from(path),
            title: String::from(title),
            date: String::from(date),
            dominant_rgb,
            tags: all_tags,
            embedding,
        });
    }

    /// Indexes a photo directly from an RGBA buffer, fusing color cues and `VisionEncoderInt8`.
    #[allow(clippy::too_many_arguments)]
    pub fn add_photo_with_rgba(
        &mut self,
        id: u32,
        path: &str,
        title: &str,
        date: &str,
        rgba: &[u8],
        width: usize,
        height: usize,
        tags: &[&str],
    ) {
        let dom = average_rgba_rgb(rgba, width, height);
        self.add_photo(id, path, title, date, dom, tags);
        if let Some(total) = width.checked_mul(height) {
            if let Some(req) = total.checked_mul(4) {
                if total > 0 && rgba.len() >= req {
                    let mut rgb = Vec::with_capacity(total.saturating_mul(3));
                    for px in 0..total {
                        let off = px * 4;
                        rgb.push(rgba[off]);
                        rgb.push(rgba[off + 1]);
                        rgb.push(rgba[off + 2]);
                    }
                    let vis = VisionEncoderInt8::encode_image_rgb(&rgb, width, height);
                    if let Some(entry) = self.photos.iter_mut().find(|p| p.id == id) {
                        let mut fused = [0i64; EMBED_DIM];
                        for i in 0..EMBED_DIM {
                            fused[i] = (entry.embedding[i] as i64) * 3 + (vis[i] as i64);
                        }
                        entry.embedding = l2_normalize_i8(&fused);
                    }
                }
            }
        }
    }

    fn upsert_record(&mut self, record: PhotoMetadata) {
        if let Some(existing) = self.photos.iter_mut().find(|p| p.id == record.id) {
            *existing = record;
        } else {
            self.photos.push(record);
        }
    }

    /// Matches photos by natural-language scene, color, title, tag, or date query.
    pub fn search(&self, query: &str, limit: usize) -> Vec<PhotoSearchHit> {
        let trimmed = query.trim();
        if limit == 0 || trimmed.is_empty() || self.photos.is_empty() {
            return Vec::new();
        }
        let q_lower = to_lower_string(trimmed);
        let q_vec = embed_text_64(&q_lower);
        let q_tokens: Vec<&str> = q_lower
            .split(|c: char| !c.is_alphanumeric() && c != '_' && c != '-')
            .filter(|tok| !tok.is_empty())
            .collect();

        let mut hits: Vec<PhotoSearchHit> = Vec::new();
        for photo in &self.photos {
            let title_lower = to_lower_string(&photo.title);
            let date_lower = to_lower_string(&photo.date);
            let mut score: i32 = 0;
            let mut reason = String::new();

            for &tok in &q_tokens {
                if date_lower.contains(tok) {
                    score += 650;
                    if reason.is_empty() {
                        let _ = write!(&mut reason, "date:{}", tok);
                    }
                }
                if title_lower.contains(tok) {
                    score += 550;
                    if reason.is_empty() {
                        let _ = write!(&mut reason, "title:{}", tok);
                    }
                }
                if photo.tags.iter().any(|t| t == tok) {
                    score += 500;
                    if reason.is_empty() {
                        let _ = write!(&mut reason, "tag:{}", tok);
                    }
                } else if photo.tags.iter().any(|t| t.contains(tok)) {
                    score += 260;
                    if reason.is_empty() {
                        let _ = write!(&mut reason, "tag~{}", tok);
                    }
                }
                for &syn in semantic_synonyms(tok) {
                    if syn != tok
                        && (photo.tags.iter().any(|t| t == syn) || title_lower.contains(syn))
                    {
                        score += 220;
                        if reason.is_empty() {
                            let _ = write!(&mut reason, "scene:{}", syn);
                        }
                        break;
                    }
                }
            }

            let cos_q15 = cosine_similarity_q15(&q_vec, &photo.embedding);
            if cos_q15 > 4_000 {
                score += cos_q15 / 64;
                if reason.is_empty() {
                    let _ = write!(&mut reason, "embed:{}", cos_q15);
                }
            }

            if score >= 180 {
                hits.push(PhotoSearchHit {
                    id: photo.id,
                    path: photo.path.clone(),
                    title: photo.title.clone(),
                    date: photo.date.clone(),
                    score_i32: score,
                    matched_reason: reason,
                });
            }
        }

        hits.sort_unstable_by(|a, b| b.score_i32.cmp(&a.score_i32).then_with(|| a.id.cmp(&b.id)));
        hits.truncate(limit);
        hits
    }

    /// Builds a curated Memories slideshow descriptor matching `query`.
    pub fn build_memories_slideshow(
        &self,
        title: &str,
        query: &str,
        frame_duration_ms: u32,
    ) -> MemoriesSlideshow {
        let clamped_dur = frame_duration_ms.clamp(1_000, 15_000);
        let hits = self.search(query, 24);
        let photo_ids: Vec<u32> = hits.iter().map(|h| h.id).collect();
        let total_duration_ms = (photo_ids.len() as u32).saturating_mul(clamped_dur);
        let transition_style = if photo_ids.len() >= 4 {
            "KenBurnsSlow"
        } else if photo_ids.len() >= 2 {
            "CrossFade"
        } else {
            "Dissolve"
        };
        let mut subtitle = String::new();
        let _ = write!(&mut subtitle, "{} photos · {}", photo_ids.len(), query.trim());
        MemoriesSlideshow {
            title: String::from(title),
            subtitle,
            query_tag: String::from(query.trim()),
            photo_ids,
            frame_duration_ms: clamped_dur,
            total_duration_ms,
            transition_style,
        }
    }
}
