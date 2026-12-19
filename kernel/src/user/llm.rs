//! Pure-Integer Q8_0 GGUF v3 Local Transformer LLM Inference Engine (`user/llm.rs`).
//!
//! 100% Rust Stable `#![no_std]` + `alloc` with zero floating-point arithmetic.
//! Implements:
//! - Strict GGUF v3 binary parser (`parse_gguf_v3`) and builder (`build_gguf_v3`)
//! - 34-byte GGML Q8_0 block quantization (2-byte LE Q15 scale + 32 `i8` quants) and `dot_q8_i16`
//! - Exact 64/128-bit integer square root (`isqrt_u64`, `isqrt_u128`) and `rmsnorm_q15`
//! - Rotary Positional Embedding (`apply_rope_q15`) using a 256-entry Q15 sin/cos LUT
//! - Grouped-Query Attention (`GroupedQueryAttention`) with persistent `KvCache`
//! - SwiGLU feed-forward network (`SwiGluFfn`, `silu_q15`, `swiglu_q15`)
//! - Byte-fallback + BPE merge tokenizer/detokenizer (`LlmTokenizer`)
//! - Greedy and deterministic top-k integer sampling (`sample_greedy`, `sample_top_k`)
//! - Semantic cosine similarity (`cosine_sim_q15`, `LlamaModel::embed_text`)
//! - Self-test (`llm_selftest`) verifying GGUF bounds checks, bit-for-bit KV-cache
//!   equivalence across 6 autoregressive steps, and semantic similarity ranking.

use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

/// GGUF container magic bytes (`b"GGUF"`).
#[allow(dead_code)]
pub const GGUF_MAGIC: [u8; 4] = *b"GGUF";

/// Supported GGUF format version (`3`).
#[allow(dead_code)]
pub const GGUF_VERSION_V3: u32 = 3;

/// GGML tensor storage type for Q8_0 blocks (`8`).
#[allow(dead_code)]
pub const GGML_TYPE_Q8_0: u32 = 8;

/// Number of quantized scalar elements per Q8_0 block.
#[allow(dead_code)]
pub const QK8_0: usize = 32;

/// Serialized size in bytes of one Q8_0 block (`2`-byte LE Q15 scale + `32` `i8` quants).
#[allow(dead_code)]
pub const Q8_0_BLOCK_BYTES: usize = 34;

/// Q15 fixed-point unity (`1.0 == 32768`).
#[allow(dead_code)]
pub const Q15_ONE: i32 = 32_768;

/// Default tensor payload alignment in bytes.
#[allow(dead_code)]
pub const GGUF_DEFAULT_ALIGNMENT: usize = 32;

/// Hard GGUF parser limits rejecting oversized or hostile blobs.
#[allow(dead_code)]
pub const MAX_GGUF_TENSORS: u64 = 4_096;
#[allow(dead_code)]
pub const MAX_GGUF_KV_ENTRIES: u64 = 4_096;
#[allow(dead_code)]
pub const MAX_GGUF_STR_LEN: u64 = 1_024;
#[allow(dead_code)]
pub const MAX_GGUF_DIMS: u32 = 4;
#[allow(dead_code)]
pub const MAX_GGUF_BYTES: usize = 64 * 1024 * 1024;
#[allow(dead_code)]
pub const MAX_GGUF_ARRAY_ELEMS: u64 = 65_536;

/// Hard model geometry caps for kernel-heap safety.
#[allow(dead_code)]
pub const MAX_LLM_DIM: usize = 1_024;
#[allow(dead_code)]
pub const MAX_LLM_LAYERS: usize = 32;
#[allow(dead_code)]
pub const MAX_LLM_HEADS: usize = 64;
#[allow(dead_code)]
pub const MAX_LLM_VOCAB: usize = 32_768;
#[allow(dead_code)]
pub const MAX_LLM_CTX: usize = 2_048;
#[allow(dead_code)]
pub const MAX_LLM_HIDDEN: usize = 4_096;

/// Reserved special tokenizer IDs.
#[allow(dead_code)]
pub const TOKEN_BOS: u32 = 0;
#[allow(dead_code)]
pub const TOKEN_EOS: u32 = 1;
#[allow(dead_code)]
pub const TOKEN_UNK: u32 = 2;
#[allow(dead_code)]
pub const TOKEN_PAD: u32 = 3;

const GGUF_HEADER_BYTES: usize = 24;
const GGUF_MAX_ALIGNMENT: usize = 4_096;
const Q15_SIN_QUARTER: u16 = 16_384;

/// Precomputed `round(sin(2 * pi * i / 256) * 32767)` for `i in 0..256`.
const SIN_Q15_LUT: [i16; 256] = [
         0,    804,   1608,   2410,   3212,   4011,   4808,   5602,   6393,   7179,   7962,   8739,   9512,  10278,  11039,  11793,
     12539,  13279,  14010,  14732,  15446,  16151,  16846,  17530,  18204,  18868,  19519,  20159,  20787,  21403,  22005,  22594,
     23170,  23731,  24279,  24811,  25329,  25832,  26319,  26790,  27245,  27683,  28105,  28510,  28898,  29268,  29621,  29956,
     30273,  30571,  30852,  31113,  31356,  31580,  31785,  31971,  32137,  32285,  32412,  32521,  32609,  32678,  32728,  32757,
     32767,  32757,  32728,  32678,  32609,  32521,  32412,  32285,  32137,  31971,  31785,  31580,  31356,  31113,  30852,  30571,
     30273,  29956,  29621,  29268,  28898,  28510,  28105,  27683,  27245,  26790,  26319,  25832,  25329,  24811,  24279,  23731,
     23170,  22594,  22005,  21403,  20787,  20159,  19519,  18868,  18204,  17530,  16846,  16151,  15446,  14732,  14010,  13279,
     12539,  11793,  11039,  10278,   9512,   8739,   7962,   7179,   6393,   5602,   4808,   4011,   3212,   2410,   1608,    804,
         0,   -804,  -1608,  -2410,  -3212,  -4011,  -4808,  -5602,  -6393,  -7179,  -7962,  -8739,  -9512, -10278, -11039, -11793,
    -12539, -13279, -14010, -14732, -15446, -16151, -16846, -17530, -18204, -18868, -19519, -20159, -20787, -21403, -22005, -22594,
    -23170, -23731, -24279, -24811, -25329, -25832, -26319, -26790, -27245, -27683, -28105, -28510, -28898, -29268, -29621, -29956,
    -30273, -30571, -30852, -31113, -31356, -31580, -31785, -31971, -32137, -32285, -32412, -32521, -32609, -32678, -32728, -32757,
    -32767, -32757, -32728, -32678, -32609, -32521, -32412, -32285, -32137, -31971, -31785, -31580, -31356, -31113, -30852, -30571,
    -30273, -29956, -29621, -29268, -28898, -28510, -28105, -27683, -27245, -26790, -26319, -25832, -25329, -24811, -24279, -23731,
    -23170, -22594, -22005, -21403, -20787, -20159, -19519, -18868, -18204, -17530, -16846, -16151, -15446, -14732, -14010, -13279,
    -12539, -11793, -11039, -10278,  -9512,  -8739,  -7962,  -7179,  -6393,  -5602,  -4808,  -4011,  -3212,  -2410,  -1608,   -804,
];

/// Precomputed `round(32768 * exp(-k / 16))` for `k in 0..177`.
/// For `k >= 177`, `32768 * exp(-k / 16) < 0.5`.
const EXP_NEG_Q4_LUT: [u16; 177] = [
    32768, 30783, 28918, 27166, 25520, 23974, 22521, 21157, 19875, 18671, 17539, 16477,
    15479, 14541, 13660, 12832, 12055, 11324, 10638,  9994,  9388,  8819,  8285,  7783,
     7312,  6869,  6452,  6061,  5694,  5349,  5025,  4721,  4435,  4166,  3914,  3676,
     3454,  3244,  3048,  2863,  2690,  2527,  2374,  2230,  2095,  1968,  1849,  1737,
     1631,  1533,  1440,  1352,  1271,  1194,  1121,  1053,   990,   930,   873,   820,
      771,   724,   680,   639,   600,   564,   530,   498,   467,   439,   412,   387,
      364,   342,   321,   302,   283,   266,   250,   235,   221,   207,   195,   183,
      172,   162,   152,   143,   134,   126,   118,   111,   104,    98,    92,    86,
       81,    76,    72,    67,    63,    59,    56,    52,    49,    46,    43,    41,
       38,    36,    34,    32,    30,    28,    26,    25,    23,    22,    21,    19,
       18,    17,    16,    15,    14,    13,    12,    12,    11,    10,    10,     9,
        9,     8,     8,     7,     7,     6,     6,     6,     5,     5,     5,     4,
        4,     4,     4,     3,     3,     3,     3,     3,     2,     2,     2,     2,
        2,     2,     2,     2,     1,     1,     1,     1,     1,     1,     1,     1,
        1,     1,     1,     1,     1,     1,     1,     1,     1,
];

/// Precomputed `round((65536 / (2 * pi)) * 10000^(-k / 16) * 256)` for RoPE base 10000.
const ROPE_BASE_POW_Q8: [u32; 17] = [
    2_670_177, 1_501_551, 844_384, 474_832, 267_018, 150_155, 84_438, 47_483, 26_702,
       15_016,     8_444,   4_748,   2_670,   1_502,     844,    475,    267,
];

/// Symmetric round-half-away-from-zero right shift on `i64`.
#[inline]
fn rounding_shr_i64(val: i64, shift: u8) -> i64 {
    if shift == 0 {
        return val;
    }
    if shift >= 63 {
        return 0;
    }
    let half = 1u64 << (shift - 1);
    let mag = (val.unsigned_abs().saturating_add(half)) >> shift;
    if val < 0 {
        -(mag as i64)
    } else {
        mag as i64
    }
}

/// Symmetric integer division rounding half away from zero (`num / den`, `den > 0`).
#[inline]
fn rounding_div_i64(num: i64, den: i64) -> i64 {
    debug_assert!(den > 0);
    let d = den as u64;
    let mag = num.unsigned_abs();
    let q = mag.saturating_add(d / 2) / d;
    if num < 0 {
        -(q as i64)
    } else {
        q as i64
    }
}

/// Aligns `val` upward to the next multiple of power-of-two `align`.
#[inline]
fn align_up(val: usize, align: usize) -> Option<usize> {
    if align == 0 || !align.is_power_of_two() {
        return None;
    }
    let mask = align - 1;
    val.checked_add(mask).map(|v| v & !mask)
}

/// Exact floor integer square root for `u64`.
#[allow(dead_code)]
pub fn isqrt_u64(n: u64) -> u64 {
    if n <= 1 {
        return n;
    }
    let shift = (64 - n.leading_zeros() + 1) / 2;
    let mut x = 1u64 << shift;
    loop {
        let next = (x + n / x) >> 1;
        if next >= x {
            return x;
        }
        x = next;
    }
}

/// Exact floor integer square root for `u128`.
#[allow(dead_code)]
pub fn isqrt_u128(n: u128) -> u128 {
    if n <= 1 {
        return n;
    }
    let shift = (128 - n.leading_zeros() + 1) / 2;
    let mut x = 1u128 << shift;
    loop {
        let next = (x + n / x) >> 1;
        if next >= x {
            return x;
        }
        x = next;
    }
}

/// Q15 sine lookup with linear interpolation (`phase = 65536` equals one full turn).
#[allow(dead_code)]
pub fn sin_q15(phase: u16) -> i16 {
    let idx = (phase >> 8) as usize;
    let next = (idx + 1) & 0xFF;
    let frac = (phase & 0xFF) as i64;
    let a = SIN_Q15_LUT[idx] as i64;
    let b = SIN_Q15_LUT[next] as i64;
    rounding_shr_i64(a * (256 - frac) + b * frac, 8).clamp(i16::MIN as i64, i16::MAX as i64) as i16
}

/// Q15 cosine lookup with linear interpolation (`phase = 65536` equals one full turn).
#[allow(dead_code)]
pub fn cos_q15(phase: u16) -> i16 {
    sin_q15(phase.wrapping_add(Q15_SIN_QUARTER))
}

/// Evaluates `round(32768 * exp(x_q15 / 32768))` for `x_q15 <= 0` using `EXP_NEG_Q4_LUT`.
/// Positive inputs clamp to `Q15_ONE`.
#[allow(dead_code)]
pub fn exp_neg_q15(x_q15: i32) -> u16 {
    if x_q15 >= 0 {
        return Q15_ONE as u16;
    }
    let mag = x_q15.unsigned_abs();
    let idx = (mag >> 11) as usize;
    if idx >= EXP_NEG_Q4_LUT.len() {
        return 0;
    }
    let a = EXP_NEG_Q4_LUT[idx] as u32;
    let b = if idx + 1 < EXP_NEG_Q4_LUT.len() {
        EXP_NEG_Q4_LUT[idx + 1] as u32
    } else {
        0
    };
    let frac = mag & 0x7FF;
    let interp = (a * (2_048 - frac) + b * frac + 1_024) >> 11;
    interp.min(Q15_ONE as u32) as u16
}

/// Pure-integer GGML Q8_0 quantized block (`34` bytes on wire: 2-byte LE Q15 scale + 32 `i8`).
///
/// Dequantized Q15 element value is `(qs[i] as i32) * (scale_q15 as i32)`.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Q8Block {
    pub scale_q15: i16,
    pub qs: [i8; QK8_0],
}

#[allow(dead_code)]
impl Q8Block {
    /// Zero-initialized Q8_0 block.
    pub const fn zero() -> Self {
        Self {
            scale_q15: 0,
            qs: [0i8; QK8_0],
        }
    }

    /// Quantizes 32 Q15 `i16` values into a Q8_0 block using symmetric integer scaling.
    pub fn quantize(src: &[i16; QK8_0]) -> Self {
        let mut max_abs = 0u32;
        for &v in src {
            let m = (v as i32).unsigned_abs();
            if m > max_abs {
                max_abs = m;
            }
        }
        if max_abs == 0 {
            return Self::zero();
        }
        let scale = ((max_abs + 126) / 127).clamp(1, i16::MAX as u32) as i16;
        let den = scale as i64;
        let mut qs = [0i8; QK8_0];
        for i in 0..QK8_0 {
            let q = rounding_div_i64(src[i] as i64, den).clamp(-127, 127);
            qs[i] = q as i8;
        }
        Self {
            scale_q15: scale,
            qs,
        }
    }

    /// Dequantizes this Q8_0 block back into clamped Q15 `i16` values.
    pub fn dequant_i16(&self) -> [i16; QK8_0] {
        let s = self.scale_q15 as i32;
        let mut out = [0i16; QK8_0];
        for i in 0..QK8_0 {
            let v = (self.qs[i] as i32) * s;
            out[i] = v.clamp(i16::MIN as i32, i16::MAX as i32) as i16;
        }
        out
    }

    /// Encodes into the 34-byte little-endian Q8_0 wire format.
    pub fn encode_le(&self, out: &mut [u8; Q8_0_BLOCK_BYTES]) {
        let sb = self.scale_q15.to_le_bytes();
        out[0] = sb[0];
        out[1] = sb[1];
        for i in 0..QK8_0 {
            out[2 + i] = self.qs[i] as u8;
        }
    }

    /// Decodes from the 34-byte little-endian Q8_0 wire format.
    pub fn decode_le(bytes: &[u8; Q8_0_BLOCK_BYTES]) -> Self {
        let scale_q15 = i16::from_le_bytes([bytes[0], bytes[1]]);
        let mut qs = [0i8; QK8_0];
        for i in 0..QK8_0 {
            qs[i] = bytes[2 + i] as i8;
        }
        Self { scale_q15, qs }
    }
}

/// Computes the Q15 fixed-point dot product between one Q8_0 weight block and 32 Q15 `i16` inputs.
#[allow(dead_code)]
#[inline]
pub fn dot_q8_i16(block: &Q8Block, x: &[i16; QK8_0]) -> i64 {
    let mut acc: i64 = 0;
    for i in 0..QK8_0 {
        acc += (block.qs[i] as i64) * (x[i] as i64);
    }
    rounding_shr_i64(acc * (block.scale_q15 as i64), 15)
}

/// Matrix-vector multiply (`rows x cols` Q8_0 weights * `x[cols]`) returning unclamped Q15 `i32`.
#[allow(dead_code)]
pub fn q8_matvec_i32(
    weights: &[Q8Block],
    rows: usize,
    cols: usize,
    x: &[i16],
    out: &mut [i32],
) -> Result<(), &'static str> {
    if cols == 0 || cols % QK8_0 != 0 {
        return Err("q8_matvec requires cols divisible by 32");
    }
    let blocks_per_row = cols / QK8_0;
    let needed_blocks = rows
        .checked_mul(blocks_per_row)
        .ok_or("q8_matvec block count overflow")?;
    if weights.len() != needed_blocks {
        return Err("q8_matvec weight block count mismatch");
    }
    if x.len() != cols || out.len() != rows {
        return Err("q8_matvec vector length mismatch");
    }

    for r in 0..rows {
        let row_base = r * blocks_per_row;
        let mut sum: i64 = 0;
        for b in 0..blocks_per_row {
            let x_start = b * QK8_0;
            let mut x_blk = [0i16; QK8_0];
            x_blk.copy_from_slice(&x[x_start..x_start + QK8_0]);
            sum = sum.saturating_add(dot_q8_i16(&weights[row_base + b], &x_blk));
        }
        out[r] = sum.clamp(i32::MIN as i64, i32::MAX as i64) as i32;
    }
    Ok(())
}

/// Matrix-vector multiply (`rows x cols` Q8_0 weights * `x[cols]`) returning clamped Q15 `i16`.
#[allow(dead_code)]
pub fn q8_matvec_i16(
    weights: &[Q8Block],
    rows: usize,
    cols: usize,
    x: &[i16],
    out: &mut [i16],
) -> Result<(), &'static str> {
    if cols == 0 || cols % QK8_0 != 0 {
        return Err("q8_matvec requires cols divisible by 32");
    }
    let blocks_per_row = cols / QK8_0;
    let needed_blocks = rows
        .checked_mul(blocks_per_row)
        .ok_or("q8_matvec block count overflow")?;
    if weights.len() != needed_blocks {
        return Err("q8_matvec weight block count mismatch");
    }
    if x.len() != cols || out.len() != rows {
        return Err("q8_matvec vector length mismatch");
    }

    for r in 0..rows {
        let row_base = r * blocks_per_row;
        let mut sum: i64 = 0;
        for b in 0..blocks_per_row {
            let x_start = b * QK8_0;
            let mut x_blk = [0i16; QK8_0];
            x_blk.copy_from_slice(&x[x_start..x_start + QK8_0]);
            sum = sum.saturating_add(dot_q8_i16(&weights[row_base + b], &x_blk));
        }
        out[r] = sum.clamp(i16::MIN as i64, i16::MAX as i64) as i16;
    }
    Ok(())
}

/// Pure-integer Q15 RMSNorm using exact 64-bit integer square root (`eps = 1` in variance units).
///
/// Computes `out[i] = clamp_i16((x[i] * weight[i]) / isqrt(mean(x^2) + 1))`.
#[allow(dead_code)]
pub fn rmsnorm_q15(x: &[i16], weight: &[i16], out: &mut [i16]) -> Result<(), &'static str> {
    if x.is_empty() || x.len() != weight.len() || x.len() != out.len() {
        return Err("rmsnorm_q15 length mismatch");
    }
    let mut sum_sq: u64 = 0;
    for &v in x {
        let s = v as i64;
        sum_sq = sum_sq.saturating_add((s * s) as u64);
    }
    let mean_sq = sum_sq / (x.len() as u64);
    let rms = isqrt_u64(mean_sq.saturating_add(1)).max(1) as i64;
    for i in 0..x.len() {
        let val = ((x[i] as i64) * (weight[i] as i64)) / rms;
        out[i] = val.clamp(i16::MIN as i64, i16::MAX as i64) as i16;
    }
    Ok(())
}

/// Computes Q8 RoPE phase step per token position for pair `pair_idx` inside `head_dim`.
fn rope_phase_step_q8(pair_idx: usize, half_dim: usize) -> u32 {
    let scaled = pair_idx * 16;
    let idx = (scaled / half_dim).min(ROPE_BASE_POW_Q8.len() - 1);
    let rem = (scaled % half_dim) as u64;
    if idx + 1 >= ROPE_BASE_POW_Q8.len() || rem == 0 {
        return ROPE_BASE_POW_Q8[idx];
    }
    let a = ROPE_BASE_POW_Q8[idx] as u64;
    let b = ROPE_BASE_POW_Q8[idx + 1] as u64;
    let hd = half_dim as u64;
    ((a * (hd - rem) + b * rem + hd / 2) / hd) as u32
}

/// Applies pure-integer Rotary Positional Embedding (RoPE) in-place across all heads in `vec`.
#[allow(dead_code)]
pub fn apply_rope_q15(vec: &mut [i16], head_dim: usize, pos: usize) -> Result<(), &'static str> {
    if head_dim < 2 || head_dim % 2 != 0 {
        return Err("apply_rope_q15 requires even head_dim >= 2");
    }
    if vec.is_empty() || vec.len() % head_dim != 0 {
        return Err("apply_rope_q15 vector length must be a multiple of head_dim");
    }
    let half_dim = head_dim / 2;
    let n_heads = vec.len() / head_dim;
    for h in 0..n_heads {
        let base = h * head_dim;
        for i in 0..half_dim {
            let step_q8 = rope_phase_step_q8(i, half_dim) as u64;
            let phase = (((pos as u64).wrapping_mul(step_q8).wrapping_add(128)) >> 8) as u16;
            let c = cos_q15(phase) as i64;
            let s = sin_q15(phase) as i64;
            let x0 = vec[base + 2 * i] as i64;
            let x1 = vec[base + 2 * i + 1] as i64;
            let y0 = rounding_shr_i64(x0 * c - x1 * s, 15);
            let y1 = rounding_shr_i64(x0 * s + x1 * c, 15);
            vec[base + 2 * i] = y0.clamp(i16::MIN as i64, i16::MAX as i64) as i16;
            vec[base + 2 * i + 1] = y1.clamp(i16::MIN as i64, i16::MAX as i64) as i16;
        }
    }
    Ok(())
}

/// Pure-integer Q15 Softmax over Q15 `i32` logits (`sum(out) ~= 32768`).
#[allow(dead_code)]
pub fn softmax_q15(logits: &[i32], out: &mut [u16]) -> Result<(), &'static str> {
    if logits.is_empty() || logits.len() != out.len() {
        return Err("softmax_q15 length mismatch");
    }
    let mut max_val = logits[0];
    for &v in &logits[1..] {
        if v > max_val {
            max_val = v;
        }
    }
    let mut sum: u64 = 0;
    for i in 0..logits.len() {
        let diff = (max_val as i64) - (logits[i] as i64);
        let neg = if diff >= i32::MAX as i64 {
            i32::MIN
        } else {
            -(diff as i32)
        };
        let w = exp_neg_q15(neg);
        out[i] = w;
        sum = sum.saturating_add(w as u64);
    }
    if sum == 0 {
        out[0] = Q15_ONE as u16;
        return Ok(());
    }
    for slot in out.iter_mut() {
        let p = (((*slot as u64) * (Q15_ONE as u64)) + (sum / 2)) / sum;
        *slot = p.min(Q15_ONE as u64) as u16;
    }
    Ok(())
}

/// Pure-integer Q15 SiLU (`x * sigmoid(x)`) without floating-point operations.
#[allow(dead_code)]
pub fn silu_q15(x_q15: i32) -> i32 {
    let sig_q15: u64 = if x_q15 >= 0 {
        let e = exp_neg_q15(x_q15.saturating_neg()) as u64;
        ((Q15_ONE as u64) * (Q15_ONE as u64) + (Q15_ONE as u64 + e) / 2) / (Q15_ONE as u64 + e)
    } else {
        let e = exp_neg_q15(x_q15) as u64;
        (e * (Q15_ONE as u64) + (Q15_ONE as u64 + e) / 2) / (Q15_ONE as u64 + e)
    };
    rounding_shr_i64((x_q15 as i64) * (sig_q15 as i64), 15)
        .clamp(i32::MIN as i64, i32::MAX as i64) as i32
}

/// Elementwise pure-integer SwiGLU (`out[i] = silu_q15(gate[i]) * up[i] / 32768`).
#[allow(dead_code)]
pub fn swiglu_q15(gate: &[i32], up: &[i32], out: &mut [i16]) -> Result<(), &'static str> {
    if gate.len() != up.len() || gate.len() != out.len() {
        return Err("swiglu_q15 length mismatch");
    }
    for i in 0..gate.len() {
        let g = silu_q15(gate[i]) as i64;
        let u = up[i] as i64;
        out[i] = rounding_shr_i64(g * u, 15).clamp(i16::MIN as i64, i16::MAX as i64) as i16;
    }
    Ok(())
}

/// Pure-integer Q15 cosine similarity in `[-32768, +32768]`.
/// Returns `32768` (`Q15_ONE`) for identical non-zero vectors, `0` if either norm is zero.
#[allow(dead_code)]
pub fn cosine_sim_q15(a: &[i16], b: &[i16]) -> Result<i32, &'static str> {
    if a.is_empty() || a.len() != b.len() {
        return Err("cosine_sim_q15 length mismatch");
    }
    let mut dot: i128 = 0;
    let mut na: u128 = 0;
    let mut nb: u128 = 0;
    for i in 0..a.len() {
        let ai = a[i] as i128;
        let bi = b[i] as i128;
        dot += ai * bi;
        na += (ai * ai) as u128;
        nb += (bi * bi) as u128;
    }
    if na == 0 || nb == 0 {
        return Ok(0);
    }
    let denom = match na.checked_mul(nb) {
        Some(prod) => isqrt_u128(prod),
        None => isqrt_u128(na).saturating_mul(isqrt_u128(nb)),
    };
    if denom == 0 {
        return Ok(0);
    }
    let num = dot * (Q15_ONE as i128);
    let q = num / (denom as i128);
    Ok(q.clamp(-Q15_ONE as i128, Q15_ONE as i128) as i32)
}

/// Supported pure-integer GGUF v3 metadata value types.
#[allow(dead_code)]
#[repr(u32)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GgufValueType {
    Uint8 = 0,
    Int8 = 1,
    Uint16 = 2,
    Int16 = 3,
    Uint32 = 4,
    Int32 = 5,
    Bool = 7,
    String = 8,
    Array = 9,
    Uint64 = 10,
    Int64 = 11,
}

impl GgufValueType {
    fn from_u32(raw: u32) -> Result<Self, &'static str> {
        match raw {
            0 => Ok(Self::Uint8),
            1 => Ok(Self::Int8),
            2 => Ok(Self::Uint16),
            3 => Ok(Self::Int16),
            4 => Ok(Self::Uint32),
            5 => Ok(Self::Int32),
            7 => Ok(Self::Bool),
            8 => Ok(Self::String),
            9 => Ok(Self::Array),
            10 => Ok(Self::Uint64),
            11 => Ok(Self::Int64),
            _ => Err("Unsupported GGUF metadata value type"),
        }
    }
}

/// Decoded GGUF v3 metadata value.
#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GgufMetaValue {
    Uint8(u8),
    Int8(i8),
    Uint16(u16),
    Int16(i16),
    Uint32(u32),
    Int32(i32),
    Bool(bool),
    String(String),
    Uint64(u64),
    Int64(i64),
    ArrayLen(usize),
}

impl GgufMetaValue {
    fn as_usize(&self) -> Option<usize> {
        match *self {
            Self::Uint8(v) => Some(v as usize),
            Self::Uint16(v) => Some(v as usize),
            Self::Uint32(v) => Some(v as usize),
            Self::Uint64(v) => usize::try_from(v).ok(),
            Self::Int32(v) if v >= 0 => Some(v as usize),
            Self::Int64(v) if v >= 0 => usize::try_from(v).ok(),
            _ => None,
        }
    }

    fn as_str(&self) -> Option<&str> {
        match self {
            Self::String(s) => Some(s.as_str()),
            _ => None,
        }
    }
}

/// Key/value metadata entry from a GGUF v3 header.
#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GgufMetadataKv {
    pub key: String,
    pub value: GgufMetaValue,
}

/// Parsed GGUF v3 tensor descriptor.
#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GgufTensorDesc {
    pub name: String,
    pub n_dims: u32,
    pub dims: [u64; 4],
    pub ggml_type: u32,
    pub offset: u64,
    pub elem_count: u64,
    pub byte_len: usize,
}

/// Validated Llama architecture configuration extracted from GGUF v3 metadata.
#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LlamaConfig {
    pub context_length: usize,
    pub embedding_length: usize,
    pub block_count: usize,
    pub head_count: usize,
    pub head_count_kv: usize,
    pub hidden_dim: usize,
    pub vocab_size: usize,
}

#[allow(dead_code)]
impl LlamaConfig {
    /// Validates all Llama architectural invariants.
    pub fn validate(&self) -> Result<(), &'static str> {
        if self.context_length == 0 || self.context_length > MAX_LLM_CTX {
            return Err("Invalid llama.context_length");
        }
        if self.embedding_length == 0
            || self.embedding_length > MAX_LLM_DIM
            || self.embedding_length % QK8_0 != 0
        {
            return Err("Invalid llama.embedding_length (must be multiple of 32)");
        }
        if self.block_count == 0 || self.block_count > MAX_LLM_LAYERS {
            return Err("Invalid llama.block_count");
        }
        if self.head_count == 0 || self.head_count > MAX_LLM_HEADS {
            return Err("Invalid llama.attention.head_count");
        }
        if self.embedding_length % self.head_count != 0 {
            return Err("embedding_length not divisible by head_count");
        }
        let head_dim = self.embedding_length / self.head_count;
        if head_dim < 2 || head_dim % 2 != 0 {
            return Err("head_dim must be even and >= 2 for RoPE");
        }
        if self.head_count_kv == 0
            || self.head_count_kv > self.head_count
            || self.head_count % self.head_count_kv != 0
        {
            return Err("Invalid llama.attention.head_count_kv for GQA");
        }
        if self.hidden_dim == 0
            || self.hidden_dim > MAX_LLM_HIDDEN
            || self.hidden_dim % QK8_0 != 0
        {
            return Err("Invalid llama.feed_forward_length (must be multiple of 32)");
        }
        if self.vocab_size == 0 || self.vocab_size > MAX_LLM_VOCAB {
            return Err("Invalid vocab_size");
        }
        Ok(())
    }

    /// Returns query/key/value per-head dimension (`embedding_length / head_count`).
    #[inline]
    pub fn head_dim(&self) -> usize {
        self.embedding_length / self.head_count
    }

    /// Returns total key/value projection dimension (`head_count_kv * head_dim`).
    #[inline]
    pub fn kv_dim(&self) -> usize {
        self.head_count_kv * self.head_dim()
    }

    /// Returns query heads sharing each key/value head (`head_count / head_count_kv`).
    #[inline]
    pub fn gqa_group_size(&self) -> usize {
        self.head_count / self.head_count_kv
    }
}

/// Parsed and bounds-checked GGUF v3 file borrowing the underlying tensor payload.
#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GgufFile<'a> {
    pub version: u32,
    pub tensor_count: u64,
    pub metadata_kv_count: u64,
    pub alignment: usize,
    pub metadata: Vec<GgufMetadataKv>,
    pub tensors: Vec<GgufTensorDesc>,
    pub data_offset: usize,
    pub tensor_data: &'a [u8],
    pub config: LlamaConfig,
}

#[allow(dead_code)]
impl<'a> GgufFile<'a> {
    /// Looks up a tensor descriptor by exact name.
    pub fn find_tensor(&self, name: &str) -> Option<&GgufTensorDesc> {
        self.tensors.iter().find(|t| t.name == name)
    }

    /// Decodes a Q8_0 tensor matching expected GGML dims into owned `Q8Block` storage.
    pub fn decode_q8_tensor(
        &self,
        name: &str,
        expected_dims: &[u64],
    ) -> Result<Vec<Q8Block>, &'static str> {
        let desc = self.find_tensor(name).ok_or("Missing required GGUF tensor")?;
        if desc.ggml_type != GGML_TYPE_Q8_0 {
            return Err("Tensor is not GGML_TYPE_Q8_0");
        }
        if desc.n_dims as usize != expected_dims.len() {
            return Err("Tensor rank mismatch");
        }
        for (i, &want) in expected_dims.iter().enumerate() {
            if desc.dims[i] != want {
                return Err("Tensor dimension mismatch");
            }
        }
        let start = desc.offset as usize;
        let end = start
            .checked_add(desc.byte_len)
            .ok_or("Tensor slice overflow")?;
        let raw = self
            .tensor_data
            .get(start..end)
            .ok_or("Tensor payload out of bounds")?;
        if raw.len() % Q8_0_BLOCK_BYTES != 0 {
            return Err("Tensor byte length not aligned to Q8_0 block size");
        }
        let n_blocks = raw.len() / Q8_0_BLOCK_BYTES;
        let mut blocks = Vec::with_capacity(n_blocks);
        for b in 0..n_blocks {
            let off = b * Q8_0_BLOCK_BYTES;
            let mut buf = [0u8; Q8_0_BLOCK_BYTES];
            buf.copy_from_slice(&raw[off..off + Q8_0_BLOCK_BYTES]);
            blocks.push(Q8Block::decode_le(&buf));
        }
        Ok(blocks)
    }
}

/// Bounds-checked binary cursor over a byte slice.
struct Cursor<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Cursor<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }

    fn take(&mut self, n: usize) -> Result<&'a [u8], &'static str> {
        let end = self.pos.checked_add(n).ok_or("GGUF cursor overflow")?;
        if end > self.data.len() {
            return Err("Truncated GGUF blob");
        }
        let slice = &self.data[self.pos..end];
        self.pos = end;
        Ok(slice)
    }

    fn read_u8(&mut self) -> Result<u8, &'static str> {
        Ok(self.take(1)?[0])
    }

    fn read_i8(&mut self) -> Result<i8, &'static str> {
        Ok(self.take(1)?[0] as i8)
    }

    fn read_u16(&mut self) -> Result<u16, &'static str> {
        let b = self.take(2)?;
        Ok(u16::from_le_bytes([b[0], b[1]]))
    }

    fn read_i16(&mut self) -> Result<i16, &'static str> {
        let b = self.take(2)?;
        Ok(i16::from_le_bytes([b[0], b[1]]))
    }

    fn read_u32(&mut self) -> Result<u32, &'static str> {
        let b = self.take(4)?;
        Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    fn read_i32(&mut self) -> Result<i32, &'static str> {
        let b = self.take(4)?;
        Ok(i32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    fn read_u64(&mut self) -> Result<u64, &'static str> {
        let b = self.take(8)?;
        Ok(u64::from_le_bytes([
            b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
        ]))
    }

    fn read_i64(&mut self) -> Result<i64, &'static str> {
        let b = self.take(8)?;
        Ok(i64::from_le_bytes([
            b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
        ]))
    }

    fn read_string(&mut self) -> Result<String, &'static str> {
        let len_u64 = self.read_u64()?;
        if len_u64 > MAX_GGUF_STR_LEN {
            return Err("GGUF string exceeds MAX_GGUF_STR_LEN");
        }
        let raw = self.take(len_u64 as usize)?;
        let s = core::str::from_utf8(raw).map_err(|_| "GGUF string is not valid UTF-8")?;
        Ok(String::from(s))
    }

    fn read_value(&mut self, vtype: GgufValueType, depth: u8) -> Result<GgufMetaValue, &'static str> {
        match vtype {
            GgufValueType::Uint8 => Ok(GgufMetaValue::Uint8(self.read_u8()?)),
            GgufValueType::Int8 => Ok(GgufMetaValue::Int8(self.read_i8()?)),
            GgufValueType::Uint16 => Ok(GgufMetaValue::Uint16(self.read_u16()?)),
            GgufValueType::Int16 => Ok(GgufMetaValue::Int16(self.read_i16()?)),
            GgufValueType::Uint32 => Ok(GgufMetaValue::Uint32(self.read_u32()?)),
            GgufValueType::Int32 => Ok(GgufMetaValue::Int32(self.read_i32()?)),
            GgufValueType::Bool => {
                let b = self.read_u8()?;
                if b > 1 {
                    return Err("Invalid GGUF boolean byte");
                }
                Ok(GgufMetaValue::Bool(b == 1))
            }
            GgufValueType::String => Ok(GgufMetaValue::String(self.read_string()?)),
            GgufValueType::Uint64 => Ok(GgufMetaValue::Uint64(self.read_u64()?)),
            GgufValueType::Int64 => Ok(GgufMetaValue::Int64(self.read_i64()?)),
            GgufValueType::Array => {
                if depth >= 1 {
                    return Err("Nested GGUF arrays are rejected");
                }
                let elem_type = GgufValueType::from_u32(self.read_u32()?)?;
                let count = self.read_u64()?;
                if count > MAX_GGUF_ARRAY_ELEMS {
                    return Err("GGUF array exceeds MAX_GGUF_ARRAY_ELEMS");
                }
                for _ in 0..count {
                    let _ = self.read_value(elem_type, depth + 1)?;
                }
                Ok(GgufMetaValue::ArrayLen(count as usize))
            }
        }
    }
}

/// Strictly parses and validates a pure-integer Q8_0 GGUF v3 Llama container.
#[allow(dead_code)]
pub fn parse_gguf_v3(bytes: &[u8]) -> Result<GgufFile<'_>, &'static str> {
    if bytes.len() < GGUF_HEADER_BYTES {
        return Err("GGUF blob shorter than 24-byte header");
    }
    if bytes.len() > MAX_GGUF_BYTES {
        return Err("GGUF blob exceeds MAX_GGUF_BYTES");
    }

    let mut cur = Cursor::new(bytes);
    let magic = cur.take(4)?;
    if magic != GGUF_MAGIC {
        return Err("Invalid GGUF magic");
    }
    let version = cur.read_u32()?;
    if version != GGUF_VERSION_V3 {
        return Err("Unsupported GGUF version (expected v3)");
    }
    let tensor_count = cur.read_u64()?;
    if tensor_count > MAX_GGUF_TENSORS {
        return Err("GGUF tensor_count exceeds limit");
    }
    let metadata_kv_count = cur.read_u64()?;
    if metadata_kv_count > MAX_GGUF_KV_ENTRIES {
        return Err("GGUF metadata_kv_count exceeds limit");
    }

    let mut metadata = Vec::with_capacity(metadata_kv_count as usize);
    let mut arch_is_llama = false;
    let mut alignment = GGUF_DEFAULT_ALIGNMENT;
    let mut context_length: Option<usize> = None;
    let mut embedding_length: Option<usize> = None;
    let mut block_count: Option<usize> = None;
    let mut head_count: Option<usize> = None;
    let mut head_count_kv: Option<usize> = None;
    let mut hidden_dim: Option<usize> = None;
    let mut vocab_size: Option<usize> = None;

    for _ in 0..metadata_kv_count {
        let key = cur.read_string()?;
        let vtype = GgufValueType::from_u32(cur.read_u32()?)?;
        let value = cur.read_value(vtype, 0)?;

        match key.as_str() {
            "general.architecture" => {
                if value.as_str() != Some("llama") {
                    return Err("Unsupported GGUF general.architecture (expected llama)");
                }
                arch_is_llama = true;
            }
            "general.alignment" => {
                let a = value.as_usize().ok_or("Invalid general.alignment value")?;
                if a == 0 || a > GGUF_MAX_ALIGNMENT || !a.is_power_of_two() {
                    return Err("general.alignment must be a power of two in 1..=4096");
                }
                alignment = a;
            }
            "llama.context_length" => {
                context_length = Some(value.as_usize().ok_or("Invalid llama.context_length")?);
            }
            "llama.embedding_length" => {
                embedding_length = Some(value.as_usize().ok_or("Invalid llama.embedding_length")?);
            }
            "llama.block_count" => {
                block_count = Some(value.as_usize().ok_or("Invalid llama.block_count")?);
            }
            "llama.attention.head_count" => {
                head_count = Some(
                    value
                        .as_usize()
                        .ok_or("Invalid llama.attention.head_count")?,
                );
            }
            "llama.attention.head_count_kv" => {
                head_count_kv = Some(
                    value
                        .as_usize()
                        .ok_or("Invalid llama.attention.head_count_kv")?,
                );
            }
            "llama.feed_forward_length" => {
                hidden_dim = Some(value.as_usize().ok_or("Invalid llama.feed_forward_length")?);
            }
            "llama.vocab_size" => {
                vocab_size = Some(value.as_usize().ok_or("Invalid llama.vocab_size")?);
            }
            _ => {}
        }
        metadata.push(GgufMetadataKv { key, value });
    }

    if !arch_is_llama {
        return Err("Missing general.architecture = llama metadata");
    }

    let mut tensors = Vec::with_capacity(tensor_count as usize);
    let mut ranges: Vec<(usize, usize)> = Vec::with_capacity(tensor_count as usize);

    for _ in 0..tensor_count {
        let name = cur.read_string()?;
        if name.is_empty() {
            return Err("Empty GGUF tensor name");
        }
        let n_dims = cur.read_u32()?;
        if n_dims == 0 || n_dims > MAX_GGUF_DIMS {
            return Err("GGUF tensor n_dims out of range");
        }
        let mut dims = [1u64; 4];
        let mut elem_count = 1u64;
        for d in 0..(n_dims as usize) {
            let dv = cur.read_u64()?;
            if dv == 0 {
                return Err("GGUF tensor dimension cannot be zero");
            }
            dims[d] = dv;
            elem_count = elem_count
                .checked_mul(dv)
                .ok_or("GGUF tensor element count overflow")?;
        }
        let ggml_type = cur.read_u32()?;
        if ggml_type != GGML_TYPE_Q8_0 {
            return Err("Unsupported GGML tensor type (expected Q8_0 = 8)");
        }
        let offset = cur.read_u64()?;
        if offset % (alignment as u64) != 0 {
            return Err("GGUF tensor offset violates alignment");
        }
        if elem_count % (QK8_0 as u64) != 0 {
            return Err("Q8_0 tensor element count must be divisible by 32");
        }
        let n_blocks = elem_count / (QK8_0 as u64);
        let byte_len_u64 = n_blocks
            .checked_mul(Q8_0_BLOCK_BYTES as u64)
            .ok_or("GGUF tensor byte size overflow")?;
        let byte_len =
            usize::try_from(byte_len_u64).map_err(|_| "GGUF tensor byte size exceeds usize")?;
        let start = usize::try_from(offset).map_err(|_| "GGUF tensor offset exceeds usize")?;
        let end = start
            .checked_add(byte_len)
            .ok_or("GGUF tensor end offset overflow")?;
        ranges.push((start, end));

        if name == "token_embd.weight" && vocab_size.is_none() && n_dims >= 2 {
            vocab_size = usize::try_from(dims[1]).ok();
        }

        tensors.push(GgufTensorDesc {
            name,
            n_dims,
            dims,
            ggml_type,
            offset,
            elem_count,
            byte_len,
        });
    }

    let data_offset =
        align_up(cur.pos, alignment).ok_or("GGUF tensor data offset alignment overflow")?;
    if data_offset > bytes.len() {
        return Err("Truncated GGUF padding before tensor payload");
    }
    let tensor_data = &bytes[data_offset..];

    ranges.sort_unstable_by_key(|&(s, _)| s);
    let mut prev_end = 0usize;
    for &(start, end) in &ranges {
        if end > tensor_data.len() {
            return Err("GGUF tensor payload extends past end of file");
        }
        if start < prev_end {
            return Err("Overlapping GGUF tensor payloads detected");
        }
        prev_end = end;
    }

    let dim = embedding_length.ok_or("Missing llama.embedding_length")?;
    let n_heads = head_count.ok_or("Missing llama.attention.head_count")?;
    let config = LlamaConfig {
        context_length: context_length.ok_or("Missing llama.context_length")?,
        embedding_length: dim,
        block_count: block_count.ok_or("Missing llama.block_count")?,
        head_count: n_heads,
        head_count_kv: head_count_kv.unwrap_or(n_heads),
        hidden_dim: hidden_dim.unwrap_or(dim.saturating_mul(2)),
        vocab_size: vocab_size.ok_or("Missing vocab_size metadata or token_embd.weight")?,
    };
    config.validate()?;

    Ok(GgufFile {
        version,
        tensor_count,
        metadata_kv_count,
        alignment,
        metadata,
        tensors,
        data_offset,
        tensor_data,
        config,
    })
}

/// Tensor specification accepted by `build_gguf_v3`.
#[allow(dead_code)]
pub struct GgufTensorBuild<'a> {
    pub name: &'a str,
    pub dims: &'a [u64],
    pub blocks: &'a [Q8Block],
}

fn push_string(buf: &mut Vec<u8>, s: &str) {
    buf.extend_from_slice(&(s.len() as u64).to_le_bytes());
    buf.extend_from_slice(s.as_bytes());
}

fn push_kv_u32(buf: &mut Vec<u8>, key: &str, val: u32) {
    push_string(buf, key);
    buf.extend_from_slice(&(GgufValueType::Uint32 as u32).to_le_bytes());
    buf.extend_from_slice(&val.to_le_bytes());
}

fn push_kv_str(buf: &mut Vec<u8>, key: &str, val: &str) {
    push_string(buf, key);
    buf.extend_from_slice(&(GgufValueType::String as u32).to_le_bytes());
    push_string(buf, val);
}

/// Serializes a validated Llama configuration and Q8_0 tensors into a GGUF v3 binary blob.
#[allow(dead_code)]
pub fn build_gguf_v3(
    config: &LlamaConfig,
    tensors: &[GgufTensorBuild<'_>],
) -> Result<Vec<u8>, &'static str> {
    config.validate()?;
    if tensors.len() as u64 > MAX_GGUF_TENSORS {
        return Err("Too many tensors for GGUF v3 builder");
    }

    let mut out = Vec::new();
    out.extend_from_slice(&GGUF_MAGIC);
    out.extend_from_slice(&GGUF_VERSION_V3.to_le_bytes());
    out.extend_from_slice(&(tensors.len() as u64).to_le_bytes());
    out.extend_from_slice(&9u64.to_le_bytes());

    push_kv_str(&mut out, "general.architecture", "llama");
    push_kv_u32(&mut out, "general.alignment", GGUF_DEFAULT_ALIGNMENT as u32);
    push_kv_u32(&mut out, "llama.context_length", config.context_length as u32);
    push_kv_u32(
        &mut out,
        "llama.embedding_length",
        config.embedding_length as u32,
    );
    push_kv_u32(&mut out, "llama.block_count", config.block_count as u32);
    push_kv_u32(
        &mut out,
        "llama.attention.head_count",
        config.head_count as u32,
    );
    push_kv_u32(
        &mut out,
        "llama.attention.head_count_kv",
        config.head_count_kv as u32,
    );
    push_kv_u32(
        &mut out,
        "llama.feed_forward_length",
        config.hidden_dim as u32,
    );
    push_kv_u32(&mut out, "llama.vocab_size", config.vocab_size as u32);

    let mut running_offset = 0usize;
    let mut offsets = Vec::with_capacity(tensors.len());
    for t in tensors {
        if t.name.is_empty() || t.dims.is_empty() || t.dims.len() > MAX_GGUF_DIMS as usize {
            return Err("Invalid tensor metadata in build_gguf_v3");
        }
        let mut elem_count = 1u64;
        for &d in t.dims {
            if d == 0 {
                return Err("Zero tensor dimension in build_gguf_v3");
            }
            elem_count = elem_count
                .checked_mul(d)
                .ok_or("Tensor element count overflow in build_gguf_v3")?;
        }
        if elem_count % (QK8_0 as u64) != 0
            || (t.blocks.len() as u64) != elem_count / (QK8_0 as u64)
        {
            return Err("Tensor block count does not match dims in build_gguf_v3");
        }
        offsets.push(running_offset);
        push_string(&mut out, t.name);
        out.extend_from_slice(&(t.dims.len() as u32).to_le_bytes());
        for &d in t.dims {
            out.extend_from_slice(&d.to_le_bytes());
        }
        out.extend_from_slice(&GGML_TYPE_Q8_0.to_le_bytes());
        out.extend_from_slice(&(running_offset as u64).to_le_bytes());

        let byte_len = t
            .blocks
            .len()
            .checked_mul(Q8_0_BLOCK_BYTES)
            .ok_or("Tensor byte length overflow in build_gguf_v3")?;
        let next = running_offset
            .checked_add(byte_len)
            .ok_or("Tensor offset overflow in build_gguf_v3")?;
        running_offset =
            align_up(next, GGUF_DEFAULT_ALIGNMENT).ok_or("Alignment overflow in build_gguf_v3")?;
    }

    let data_start =
        align_up(out.len(), GGUF_DEFAULT_ALIGNMENT).ok_or("Header alignment overflow")?;
    out.resize(data_start, 0u8);

    for (t, &rel_off) in tensors.iter().zip(offsets.iter()) {
        let abs_off = data_start + rel_off;
        if out.len() < abs_off {
            out.resize(abs_off, 0u8);
        }
        let mut raw = [0u8; Q8_0_BLOCK_BYTES];
        for blk in t.blocks {
            blk.encode_le(&mut raw);
            out.extend_from_slice(&raw);
        }
    }
    Ok(out)
}

/// Deterministic `xorshift64*` PRNG for reproducible weights and top-k sampling.
#[allow(dead_code)]
#[derive(Clone, Debug)]
pub struct LlmRng {
    state: u64,
}

#[allow(dead_code)]
impl LlmRng {
    /// Seeds a deterministic generator (zero seeds remap to a fixed non-zero constant).
    pub const fn new(seed: u64) -> Self {
        Self {
            state: if seed == 0 {
                0x9E37_79B9_7F4A_7C15
            } else {
                seed
            },
        }
    }

    /// Generates the next deterministic `u64`.
    #[inline]
    pub fn next_u64(&mut self) -> u64 {
        let mut x = self.state;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.state = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    /// Generates a symmetric Q15 `i16` in `[-amp, +amp]`.
    fn next_i16(&mut self, amp: i16) -> i16 {
        let span = (amp as u64) * 2 + 1;
        let v = (self.next_u64() % span) as i64;
        (v - amp as i64) as i16
    }
}

/// Quantizes a matrix stored in row-major `[rows, cols]` Q15 `i16` values into `Q8Block`s.
fn quantize_matrix(rows: usize, cols: usize, rng: &mut LlmRng, amp: i16) -> Vec<Q8Block> {
    let bpr = cols / QK8_0;
    let mut blocks = Vec::with_capacity(rows * bpr);
    let mut tmp = [0i16; QK8_0];
    for _ in 0..rows {
        for _ in 0..bpr {
            for slot in &mut tmp {
                *slot = rng.next_i16(amp);
            }
            blocks.push(Q8Block::quantize(&tmp));
        }
    }
    blocks
}

/// Quantizes a positive RMSNorm gain vector centered at `base` with jitter `±jitter`.
fn quantize_norm(dim: usize, rng: &mut LlmRng, base: i16, jitter: i16) -> Vec<Q8Block> {
    let bpr = dim / QK8_0;
    let mut blocks = Vec::with_capacity(bpr);
    let mut tmp = [0i16; QK8_0];
    for _ in 0..bpr {
        for slot in &mut tmp {
            *slot = base.saturating_add(rng.next_i16(jitter));
        }
        blocks.push(Q8Block::quantize(&tmp));
    }
    blocks
}

/// Builds a compact valid Q8_0 GGUF v3 Llama model (`dim=32, layers=2, heads=4, kv_heads=2, vocab=64`).
#[allow(dead_code)]
pub fn build_demo_llama_gguf() -> Result<Vec<u8>, &'static str> {
    let config = LlamaConfig {
        context_length: 64,
        embedding_length: 32,
        block_count: 2,
        head_count: 4,
        head_count_kv: 2,
        hidden_dim: 64,
        vocab_size: 64,
    };
    config.validate()?;

    let dim = config.embedding_length;
    let kv_dim = config.kv_dim();
    let hidden = config.hidden_dim;
    let vocab = config.vocab_size;

    let mut rng = LlmRng::new(0x574D_4F53_4C4C_4D31);

    let mut owned: Vec<(String, Vec<u64>, Vec<Q8Block>)> = Vec::new();
    owned.push((
        String::from("token_embd.weight"),
        vec![dim as u64, vocab as u64],
        quantize_matrix(vocab, dim, &mut rng, 16_384),
    ));
    owned.push((
        String::from("output_norm.weight"),
        vec![dim as u64],
        quantize_norm(dim, &mut rng, 8_192, 512),
    ));
    owned.push((
        String::from("output.weight"),
        vec![dim as u64, vocab as u64],
        quantize_matrix(vocab, dim, &mut rng, 10_240),
    ));

    for l in 0..config.block_count {
        owned.push((
            format!("blk.{}.attn_norm.weight", l),
            vec![dim as u64],
            quantize_norm(dim, &mut rng, 8_192, 512),
        ));
        owned.push((
            format!("blk.{}.attn_q.weight", l),
            vec![dim as u64, dim as u64],
            quantize_matrix(dim, dim, &mut rng, 10_240),
        ));
        owned.push((
            format!("blk.{}.attn_k.weight", l),
            vec![dim as u64, kv_dim as u64],
            quantize_matrix(kv_dim, dim, &mut rng, 10_240),
        ));
        owned.push((
            format!("blk.{}.attn_v.weight", l),
            vec![dim as u64, kv_dim as u64],
            quantize_matrix(kv_dim, dim, &mut rng, 6_144),
        ));
        owned.push((
            format!("blk.{}.attn_output.weight", l),
            vec![dim as u64, dim as u64],
            quantize_matrix(dim, dim, &mut rng, 4_096),
        ));
        owned.push((
            format!("blk.{}.ffn_norm.weight", l),
            vec![dim as u64],
            quantize_norm(dim, &mut rng, 8_192, 512),
        ));
        owned.push((
            format!("blk.{}.ffn_gate.weight", l),
            vec![dim as u64, hidden as u64],
            quantize_matrix(hidden, dim, &mut rng, 8_192),
        ));
        owned.push((
            format!("blk.{}.ffn_up.weight", l),
            vec![dim as u64, hidden as u64],
            quantize_matrix(hidden, dim, &mut rng, 8_192),
        ));
        owned.push((
            format!("blk.{}.ffn_down.weight", l),
            vec![hidden as u64, dim as u64],
            quantize_matrix(dim, hidden, &mut rng, 3_072),
        ));
    }

    let refs: Vec<GgufTensorBuild<'_>> = owned
        .iter()
        .map(|(name, dims, blocks)| GgufTensorBuild {
            name: name.as_str(),
            dims: dims.as_slice(),
            blocks: blocks.as_slice(),
        })
        .collect();
    build_gguf_v3(&config, &refs)
}

/// Decodes a Q8_0 1D norm tensor into owned Q15 `i16` weights.
fn decode_norm_vec(blocks: &[Q8Block], dim: usize) -> Vec<i16> {
    let mut out = Vec::with_capacity(dim);
    for blk in blocks {
        let d = blk.dequant_i16();
        out.extend_from_slice(&d);
    }
    out.truncate(dim);
    out
}

/// Persistent Key/Value cache across autoregressive generation steps.
#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KvCache {
    layers: usize,
    max_seq: usize,
    kv_dim: usize,
    head_dim: usize,
    len: usize,
    keys: Vec<i16>,
    values: Vec<i16>,
}

#[allow(dead_code)]
impl KvCache {
    /// Allocates an empty KV cache sized to `config`.
    pub fn new(config: &LlamaConfig) -> Self {
        let kv_dim = config.kv_dim();
        let total = config.block_count * config.context_length * kv_dim;
        Self {
            layers: config.block_count,
            max_seq: config.context_length,
            kv_dim,
            head_dim: config.head_dim(),
            len: 0,
            keys: vec![0i16; total],
            values: vec![0i16; total],
        }
    }

    /// Clears cached sequence state without reallocating backing buffers.
    pub fn reset(&mut self) {
        self.len = 0;
    }

    /// Returns the number of cached token positions.
    #[inline]
    pub fn seq_len(&self) -> usize {
        self.len
    }

    /// Writes RoPE-rotated `k` and raw `v` projections for `(layer, pos)`.
    pub fn store(
        &mut self,
        layer: usize,
        pos: usize,
        k: &[i16],
        v: &[i16],
    ) -> Result<(), &'static str> {
        if layer >= self.layers || pos >= self.max_seq {
            return Err("KvCache store index out of bounds");
        }
        if k.len() != self.kv_dim || v.len() != self.kv_dim {
            return Err("KvCache projection length mismatch");
        }
        let off = (layer * self.max_seq + pos) * self.kv_dim;
        self.keys[off..off + self.kv_dim].copy_from_slice(k);
        self.values[off..off + self.kv_dim].copy_from_slice(v);
        if pos + 1 > self.len {
            self.len = pos + 1;
        }
        Ok(())
    }

    /// Returns the cached key slice for `(layer, pos, kv_head)`.
    pub fn k_head(&self, layer: usize, pos: usize, kv_head: usize) -> Option<&[i16]> {
        if layer >= self.layers || pos >= self.max_seq {
            return None;
        }
        let off = (layer * self.max_seq + pos) * self.kv_dim + kv_head * self.head_dim;
        self.keys.get(off..off + self.head_dim)
    }

    /// Returns the cached value slice for `(layer, pos, kv_head)`.
    pub fn v_head(&self, layer: usize, pos: usize, kv_head: usize) -> Option<&[i16]> {
        if layer >= self.layers || pos >= self.max_seq {
            return None;
        }
        let off = (layer * self.max_seq + pos) * self.kv_dim + kv_head * self.head_dim;
        self.values.get(off..off + self.head_dim)
    }
}

/// Computes scaled integer attention score `dot(q, k) / sqrt(head_dim)` in Q15.
#[inline]
fn scaled_attn_score_q15(q: &[i16], k: &[i16], sqrt_head_dim_q8: i64) -> i32 {
    let mut dot: i64 = 0;
    for i in 0..q.len() {
        dot += (q[i] as i64) * (k[i] as i64);
    }
    let dot_q15 = rounding_shr_i64(dot, 15);
    let score = (dot_q15 << 8) / sqrt_head_dim_q8;
    score.clamp(i32::MIN as i64, i32::MAX as i64) as i32
}

/// Pure-integer Grouped-Query Attention (GQA) layer with RoPE and `KvCache` support.
#[allow(dead_code)]
#[derive(Clone, Debug)]
pub struct GroupedQueryAttention {
    dim: usize,
    kv_dim: usize,
    head_count: usize,
    head_count_kv: usize,
    head_dim: usize,
    sqrt_head_dim_q8: i64,
    wq: Vec<Q8Block>,
    wk: Vec<Q8Block>,
    wv: Vec<Q8Block>,
    wo: Vec<Q8Block>,
}

#[allow(dead_code)]
impl GroupedQueryAttention {
    /// Constructs a validated GQA layer from Q8_0 projection blocks.
    pub fn new(
        config: &LlamaConfig,
        wq: Vec<Q8Block>,
        wk: Vec<Q8Block>,
        wv: Vec<Q8Block>,
        wo: Vec<Q8Block>,
    ) -> Result<Self, &'static str> {
        let dim = config.embedding_length;
        let kv_dim = config.kv_dim();
        let bpr = dim / QK8_0;
        if wq.len() != dim * bpr
            || wk.len() != kv_dim * bpr
            || wv.len() != kv_dim * bpr
            || wo.len() != dim * bpr
        {
            return Err("GQA weight block count mismatch");
        }
        let head_dim = config.head_dim();
        let sqrt_head_dim_q8 = isqrt_u64((head_dim as u64) << 16).max(1) as i64;
        Ok(Self {
            dim,
            kv_dim,
            head_count: config.head_count,
            head_count_kv: config.head_count_kv,
            head_dim,
            sqrt_head_dim_q8,
            wq,
            wk,
            wv,
            wo,
        })
    }

    /// Runs causal GQA for a single token at `pos`, updating and reading `cache`.
    pub fn forward_cached(
        &self,
        layer: usize,
        pos: usize,
        norm_x: &[i16],
        cache: &mut KvCache,
        out: &mut [i16],
    ) -> Result<(), &'static str> {
        let mut q = vec![0i16; self.dim];
        let mut k = vec![0i16; self.kv_dim];
        let mut v = vec![0i16; self.kv_dim];

        q8_matvec_i16(&self.wq, self.dim, self.dim, norm_x, &mut q)?;
        q8_matvec_i16(&self.wk, self.kv_dim, self.dim, norm_x, &mut k)?;
        q8_matvec_i16(&self.wv, self.kv_dim, self.dim, norm_x, &mut v)?;

        apply_rope_q15(&mut q, self.head_dim, pos)?;
        apply_rope_q15(&mut k, self.head_dim, pos)?;
        cache.store(layer, pos, &k, &v)?;

        let seq_len = pos + 1;
        let group_size = self.head_count / self.head_count_kv;
        let mut ctx = vec![0i16; self.dim];
        let mut scores = vec![0i32; seq_len];
        let mut probs = vec![0u16; seq_len];

        for h in 0..self.head_count {
            let kv_h = h / group_size;
            let q_off = h * self.head_dim;
            let q_head = &q[q_off..q_off + self.head_dim];

            for t in 0..seq_len {
                let k_t = cache
                    .k_head(layer, t, kv_h)
                    .ok_or("Missing cached key head")?;
                scores[t] = scaled_attn_score_q15(q_head, k_t, self.sqrt_head_dim_q8);
            }
            softmax_q15(&scores, &mut probs)?;

            for d in 0..self.head_dim {
                let mut acc: i64 = 0;
                for t in 0..seq_len {
                    let v_t = cache
                        .v_head(layer, t, kv_h)
                        .ok_or("Missing cached value head")?;
                    acc += (probs[t] as i64) * (v_t[d] as i64);
                }
                ctx[q_off + d] =
                    rounding_shr_i64(acc, 15).clamp(i16::MIN as i64, i16::MAX as i64) as i16;
            }
        }

        q8_matvec_i16(&self.wo, self.dim, self.dim, &ctx, out)
    }

    /// Runs causal GQA over a full sequence without a persistent `KvCache`.
    pub fn forward_uncached(
        &self,
        norm_seq: &[Vec<i16>],
    ) -> Result<Vec<Vec<i16>>, &'static str> {
        let seq_len = norm_seq.len();
        let group_size = self.head_count / self.head_count_kv;

        let mut q_all = Vec::with_capacity(seq_len);
        let mut k_all = Vec::with_capacity(seq_len);
        let mut v_all = Vec::with_capacity(seq_len);

        for (pos, norm_x) in norm_seq.iter().enumerate() {
            let mut q = vec![0i16; self.dim];
            let mut k = vec![0i16; self.kv_dim];
            let mut v = vec![0i16; self.kv_dim];
            q8_matvec_i16(&self.wq, self.dim, self.dim, norm_x, &mut q)?;
            q8_matvec_i16(&self.wk, self.kv_dim, self.dim, norm_x, &mut k)?;
            q8_matvec_i16(&self.wv, self.kv_dim, self.dim, norm_x, &mut v)?;
            apply_rope_q15(&mut q, self.head_dim, pos)?;
            apply_rope_q15(&mut k, self.head_dim, pos)?;
            q_all.push(q);
            k_all.push(k);
            v_all.push(v);
        }

        let mut out_all = Vec::with_capacity(seq_len);
        for pos in 0..seq_len {
            let span = pos + 1;
            let mut ctx = vec![0i16; self.dim];
            let mut scores = vec![0i32; span];
            let mut probs = vec![0u16; span];

            for h in 0..self.head_count {
                let kv_h = h / group_size;
                let q_off = h * self.head_dim;
                let k_off = kv_h * self.head_dim;
                let q_head = &q_all[pos][q_off..q_off + self.head_dim];

                for t in 0..span {
                    let k_t = &k_all[t][k_off..k_off + self.head_dim];
                    scores[t] = scaled_attn_score_q15(q_head, k_t, self.sqrt_head_dim_q8);
                }
                softmax_q15(&scores, &mut probs)?;

                for d in 0..self.head_dim {
                    let mut acc: i64 = 0;
                    for t in 0..span {
                        acc += (probs[t] as i64) * (v_all[t][k_off + d] as i64);
                    }
                    ctx[q_off + d] =
                        rounding_shr_i64(acc, 15).clamp(i16::MIN as i64, i16::MAX as i64) as i16;
                }
            }

            let mut out = vec![0i16; self.dim];
            q8_matvec_i16(&self.wo, self.dim, self.dim, &ctx, &mut out)?;
            out_all.push(out);
        }
        Ok(out_all)
    }
}

/// Pure-integer SwiGLU feed-forward network (`w_down(silu(w_gate(x)) * w_up(x))`).
#[allow(dead_code)]
#[derive(Clone, Debug)]
pub struct SwiGluFfn {
    dim: usize,
    hidden_dim: usize,
    w_gate: Vec<Q8Block>,
    w_up: Vec<Q8Block>,
    w_down: Vec<Q8Block>,
}

#[allow(dead_code)]
impl SwiGluFfn {
    /// Constructs a validated SwiGLU FFN from Q8_0 projection blocks.
    pub fn new(
        config: &LlamaConfig,
        w_gate: Vec<Q8Block>,
        w_up: Vec<Q8Block>,
        w_down: Vec<Q8Block>,
    ) -> Result<Self, &'static str> {
        let dim = config.embedding_length;
        let hidden = config.hidden_dim;
        if w_gate.len() != hidden * (dim / QK8_0)
            || w_up.len() != hidden * (dim / QK8_0)
            || w_down.len() != dim * (hidden / QK8_0)
        {
            return Err("SwiGLU weight block count mismatch");
        }
        Ok(Self {
            dim,
            hidden_dim: hidden,
            w_gate,
            w_up,
            w_down,
        })
    }

    /// Evaluates `w_down(swiglu_q15(w_gate(norm_x), w_up(norm_x)))`.
    pub fn forward(&self, norm_x: &[i16], out: &mut [i16]) -> Result<(), &'static str> {
        let mut gate = vec![0i32; self.hidden_dim];
        let mut up = vec![0i32; self.hidden_dim];
        let mut act = vec![0i16; self.hidden_dim];

        q8_matvec_i32(&self.w_gate, self.hidden_dim, self.dim, norm_x, &mut gate)?;
        q8_matvec_i32(&self.w_up, self.hidden_dim, self.dim, norm_x, &mut up)?;
        swiglu_q15(&gate, &up, &mut act)?;
        q8_matvec_i16(&self.w_down, self.dim, self.hidden_dim, &act, out)
    }
}

/// One pre-norm Llama Transformer block (RMSNorm -> GQA -> residual -> RMSNorm -> SwiGLU -> residual).
#[allow(dead_code)]
#[derive(Clone, Debug)]
pub struct TransformerBlock {
    pub attn_norm: Vec<i16>,
    pub attn: GroupedQueryAttention,
    pub ffn_norm: Vec<i16>,
    pub ffn: SwiGluFfn,
}

/// Pure-integer Q8_0 Llama Transformer LLM loaded from a validated GGUF v3 file.
#[allow(dead_code)]
#[derive(Clone, Debug)]
pub struct LlamaModel {
    config: LlamaConfig,
    token_embd: Vec<i16>,
    output_norm: Vec<i16>,
    output_weight: Vec<Q8Block>,
    layers: Vec<TransformerBlock>,
}

#[allow(dead_code)]
impl LlamaModel {
    /// Instantiates a `LlamaModel` by decoding and shape-checking every tensor from `gguf`.
    pub fn from_gguf(gguf: &GgufFile<'_>) -> Result<Self, &'static str> {
        gguf.config.validate()?;
        let cfg = gguf.config.clone();
        let dim = cfg.embedding_length;
        let kv_dim = cfg.kv_dim();
        let hidden = cfg.hidden_dim;
        let vocab = cfg.vocab_size;

        let emb_blocks = gguf.decode_q8_tensor("token_embd.weight", &[dim as u64, vocab as u64])?;
        let mut token_embd = Vec::with_capacity(vocab * dim);
        for blk in &emb_blocks {
            let dec = blk.dequant_i16();
            token_embd.extend_from_slice(&dec);
        }

        let out_norm_blocks = gguf.decode_q8_tensor("output_norm.weight", &[dim as u64])?;
        let output_norm = decode_norm_vec(&out_norm_blocks, dim);
        let output_weight = gguf.decode_q8_tensor("output.weight", &[dim as u64, vocab as u64])?;

        let mut layers = Vec::with_capacity(cfg.block_count);
        for l in 0..cfg.block_count {
            let an_name = format!("blk.{}.attn_norm.weight", l);
            let wq_name = format!("blk.{}.attn_q.weight", l);
            let wk_name = format!("blk.{}.attn_k.weight", l);
            let wv_name = format!("blk.{}.attn_v.weight", l);
            let wo_name = format!("blk.{}.attn_output.weight", l);
            let fn_name = format!("blk.{}.ffn_norm.weight", l);
            let wg_name = format!("blk.{}.ffn_gate.weight", l);
            let wu_name = format!("blk.{}.ffn_up.weight", l);
            let wd_name = format!("blk.{}.ffn_down.weight", l);

            let attn_norm =
                decode_norm_vec(&gguf.decode_q8_tensor(&an_name, &[dim as u64])?, dim);
            let wq = gguf.decode_q8_tensor(&wq_name, &[dim as u64, dim as u64])?;
            let wk = gguf.decode_q8_tensor(&wk_name, &[dim as u64, kv_dim as u64])?;
            let wv = gguf.decode_q8_tensor(&wv_name, &[dim as u64, kv_dim as u64])?;
            let wo = gguf.decode_q8_tensor(&wo_name, &[dim as u64, dim as u64])?;
            let ffn_norm =
                decode_norm_vec(&gguf.decode_q8_tensor(&fn_name, &[dim as u64])?, dim);
            let w_gate = gguf.decode_q8_tensor(&wg_name, &[dim as u64, hidden as u64])?;
            let w_up = gguf.decode_q8_tensor(&wu_name, &[dim as u64, hidden as u64])?;
            let w_down = gguf.decode_q8_tensor(&wd_name, &[hidden as u64, dim as u64])?;

            layers.push(TransformerBlock {
                attn_norm,
                attn: GroupedQueryAttention::new(&cfg, wq, wk, wv, wo)?,
                ffn_norm,
                ffn: SwiGluFfn::new(&cfg, w_gate, w_up, w_down)?,
            });
        }

        Ok(Self {
            config: cfg,
            token_embd,
            output_norm,
            output_weight,
            layers,
        })
    }

    /// Returns the model's validated Llama configuration.
    #[inline]
    pub fn config(&self) -> &LlamaConfig {
        &self.config
    }

    /// Allocates a fresh persistent `KvCache` sized for this model.
    #[inline]
    pub fn new_kv_cache(&self) -> KvCache {
        KvCache::new(&self.config)
    }

    fn copy_token_embd(&self, token_id: usize, dst: &mut [i16]) -> Result<(), &'static str> {
        if token_id >= self.config.vocab_size {
            return Err("Token ID exceeds vocab_size");
        }
        let dim = self.config.embedding_length;
        let start = token_id * dim;
        dst.copy_from_slice(&self.token_embd[start..start + dim]);
        Ok(())
    }

    /// Runs one token forward step using `cache` and returns the final normalized hidden state.
    pub fn forward_hidden_cached(
        &self,
        token_id: usize,
        pos: usize,
        cache: &mut KvCache,
    ) -> Result<Vec<i16>, &'static str> {
        let dim = self.config.embedding_length;
        let mut x = vec![0i16; dim];
        let mut norm_x = vec![0i16; dim];
        let mut delta = vec![0i16; dim];

        self.copy_token_embd(token_id, &mut x)?;
        for (l, blk) in self.layers.iter().enumerate() {
            rmsnorm_q15(&x, &blk.attn_norm, &mut norm_x)?;
            blk.attn.forward_cached(l, pos, &norm_x, cache, &mut delta)?;
            for i in 0..dim {
                x[i] = x[i].saturating_add(delta[i]);
            }

            rmsnorm_q15(&x, &blk.ffn_norm, &mut norm_x)?;
            blk.ffn.forward(&norm_x, &mut delta)?;
            for i in 0..dim {
                x[i] = x[i].saturating_add(delta[i]);
            }
        }

        rmsnorm_q15(&x, &self.output_norm, &mut norm_x)?;
        Ok(norm_x)
    }

    /// Runs one token forward step using `cache` and returns Q15 vocabulary logits.
    pub fn forward_token_cached(
        &self,
        token_id: usize,
        pos: usize,
        cache: &mut KvCache,
    ) -> Result<Vec<i32>, &'static str> {
        let hidden = self.forward_hidden_cached(token_id, pos, cache)?;
        let mut logits = vec![0i32; self.config.vocab_size];
        q8_matvec_i32(
            &self.output_weight,
            self.config.vocab_size,
            self.config.embedding_length,
            &hidden,
            &mut logits,
        )?;
        Ok(logits)
    }

    /// Runs a full uncached causal forward pass over `tokens`, returning logits at the last token.
    pub fn forward_uncached(&self, tokens: &[usize]) -> Result<Vec<i32>, &'static str> {
        if tokens.is_empty() || tokens.len() > self.config.context_length {
            return Err("Invalid token sequence length for forward_uncached");
        }
        let dim = self.config.embedding_length;
        let seq_len = tokens.len();

        let mut x_all = Vec::with_capacity(seq_len);
        for &tok in tokens {
            let mut row = vec![0i16; dim];
            self.copy_token_embd(tok, &mut row)?;
            x_all.push(row);
        }

        let mut norm_seq = vec![vec![0i16; dim]; seq_len];
        let mut ffn_out = vec![0i16; dim];

        for blk in &self.layers {
            for t in 0..seq_len {
                rmsnorm_q15(&x_all[t], &blk.attn_norm, &mut norm_seq[t])?;
            }
            let attn_all = blk.attn.forward_uncached(&norm_seq)?;
            for t in 0..seq_len {
                for i in 0..dim {
                    x_all[t][i] = x_all[t][i].saturating_add(attn_all[t][i]);
                }
                rmsnorm_q15(&x_all[t], &blk.ffn_norm, &mut norm_seq[t])?;
                blk.ffn.forward(&norm_seq[t], &mut ffn_out)?;
                for i in 0..dim {
                    x_all[t][i] = x_all[t][i].saturating_add(ffn_out[i]);
                }
            }
        }

        let mut final_norm = vec![0i16; dim];
        rmsnorm_q15(&x_all[seq_len - 1], &self.output_norm, &mut final_norm)?;
        let mut logits = vec![0i32; self.config.vocab_size];
        q8_matvec_i32(
            &self.output_weight,
            self.config.vocab_size,
            dim,
            &final_norm,
            &mut logits,
        )?;
        Ok(logits)
    }

    /// Autoregressively generates `max_new_tokens` token IDs using `KvCache`.
    /// Passing `top_k <= 1` selects greedy decoding; `top_k > 1` uses deterministic `rng`.
    pub fn generate(
        &self,
        prompt: &[u32],
        max_new_tokens: usize,
        top_k: usize,
        rng: &mut LlmRng,
    ) -> Result<Vec<u32>, &'static str> {
        if prompt.is_empty() {
            return Err("Prompt must be non-empty");
        }
        let total_needed = prompt
            .len()
            .checked_add(max_new_tokens)
            .ok_or("Generation length overflow")?;
        if total_needed > self.config.context_length {
            return Err("Prompt + max_new_tokens exceeds context_length");
        }

        let mut cache = self.new_kv_cache();
        let mut logits = Vec::new();
        for (pos, &tok) in prompt.iter().enumerate() {
            logits = self.forward_token_cached(tok as usize, pos, &mut cache)?;
        }

        let mut out = Vec::with_capacity(max_new_tokens);
        for step in 0..max_new_tokens {
            let next = if top_k <= 1 {
                sample_greedy(&logits)
            } else {
                sample_top_k(&logits, top_k, rng)
            };
            out.push(next as u32);
            if step + 1 < max_new_tokens {
                logits = self.forward_token_cached(next, prompt.len() + step, &mut cache)?;
            }
        }
        Ok(out)
    }

    /// Embeds `text` by mean-pooling the model's final normalized hidden states over its tokens.
    pub fn embed_text(
        &self,
        tokenizer: &LlmTokenizer,
        text: &str,
    ) -> Result<Vec<i16>, &'static str> {
        let dim = self.config.embedding_length;
        let mut tokens = tokenizer.encode(text, false);
        if tokens.is_empty() {
            return Ok(vec![0i16; dim]);
        }
        if tokens.len() > self.config.context_length {
            tokens.truncate(self.config.context_length);
        }

        let mut cache = self.new_kv_cache();
        let mut accum = vec![0i64; dim];
        for (pos, &tok) in tokens.iter().enumerate() {
            let h = self.forward_hidden_cached(tok as usize, pos, &mut cache)?;
            for i in 0..dim {
                accum[i] += h[i] as i64;
            }
        }
        let n = tokens.len() as i64;
        let mut pooled = vec![0i16; dim];
        for i in 0..dim {
            pooled[i] = rounding_div_i64(accum[i], n).clamp(i16::MIN as i64, i16::MAX as i64) as i16;
        }
        Ok(pooled)
    }

    /// Computes offline semantic cosine similarity in Q15 (`[-32768, +32768]`) between two texts.
    pub fn semantic_similarity_q15(
        &self,
        tokenizer: &LlmTokenizer,
        a: &str,
        b: &str,
    ) -> Result<i32, &'static str> {
        let va = self.embed_text(tokenizer, a)?;
        let vb = self.embed_text(tokenizer, b)?;
        cosine_sim_q15(&va, &vb)
    }
}

/// Deterministic greedy argmax sampler (lowest token ID wins ties).
#[allow(dead_code)]
pub fn sample_greedy(logits: &[i32]) -> usize {
    if logits.is_empty() {
        return 0;
    }
    let mut best_idx = 0usize;
    let mut best_val = logits[0];
    for (idx, &val) in logits.iter().enumerate().skip(1) {
        if val > best_val {
            best_val = val;
            best_idx = idx;
        }
    }
    best_idx
}

/// Deterministic integer top-k sampler using Q15 Softmax and `LlmRng`.
#[allow(dead_code)]
pub fn sample_top_k(logits: &[i32], k: usize, rng: &mut LlmRng) -> usize {
    if logits.is_empty() {
        return 0;
    }
    let eff_k = k.clamp(1, logits.len());
    if eff_k == 1 {
        return sample_greedy(logits);
    }
    let mut cands: Vec<(i32, usize)> = logits.iter().enumerate().map(|(i, &v)| (v, i)).collect();
    cands.sort_unstable_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    cands.truncate(eff_k);

    let top_logits: Vec<i32> = cands.iter().map(|&(v, _)| v).collect();
    let mut probs = vec![0u16; eff_k];
    if softmax_q15(&top_logits, &mut probs).is_err() {
        return cands[0].1;
    }
    let total: u64 = probs.iter().map(|&p| p as u64).sum();
    if total == 0 {
        return cands[0].1;
    }
    let draw = rng.next_u64() % total;
    let mut running = 0u64;
    for (i, &p) in probs.iter().enumerate() {
        running += p as u64;
        if draw < running {
            return cands[i].1;
        }
    }
    cands[0].1
}

/// Compact ASCII table for vocabularies with `vocab_size < 260` (60 printable entries in `4..64`).
const COMPACT_VOCAB_BYTES: [u8; 60] = [
    b' ', b'a', b'b', b'c', b'd', b'e', b'f', b'g', b'h', b'i', b'j', b'k',
    b'l', b'm', b'n', b'o', b'p', b'q', b'r', b's', b't', b'u', b'v', b'w',
    b'x', b'y', b'z', b'0', b'1', b'2', b'3', b'4', b'5', b'6', b'7', b'8',
    b'9', b'.', b',', b'!', b'?', b'-', b'_', b':', b';', b'/', b'(', b')',
    b'[', b']', b'"', b'\'', b'+', b'=', b'*', b'#', b'@', b'%', b'\n', b'\t',
];

/// Simple BPE / word-piece tokenizer with byte fallback (`vocab >= 260`) or compact ASCII table.
#[allow(dead_code)]
#[derive(Clone, Debug)]
pub struct LlmTokenizer {
    vocab_size: usize,
    tokens: Vec<Vec<u8>>,
    merges: Vec<(u32, u32, u32)>,
    compact_mode: bool,
}

#[allow(dead_code)]
impl LlmTokenizer {
    /// Builds a default vocabulary supporting special tokens (`0..4`), byte fallback (`vocab >= 260`),
    /// or compact ASCII folding (`4 < vocab < 260`).
    pub fn with_default_vocab(vocab_size: usize) -> Result<Self, &'static str> {
        if vocab_size <= 4 || vocab_size > MAX_LLM_VOCAB {
            return Err("Tokenizer vocab_size must be in 5..=32768");
        }
        let mut tokens = Vec::with_capacity(vocab_size);
        tokens.push(b"<bos>".to_vec());
        tokens.push(b"<eos>".to_vec());
        tokens.push(b"<unk>".to_vec());
        tokens.push(b"<pad>".to_vec());

        let compact_mode = vocab_size < 260;
        if compact_mode {
            let slots = vocab_size - 4;
            for i in 0..slots {
                let b = COMPACT_VOCAB_BYTES[i % COMPACT_VOCAB_BYTES.len()];
                tokens.push(vec![b]);
            }
        } else {
            for b in 0u8..=255u8 {
                tokens.push(vec![b]);
            }
            while tokens.len() < vocab_size {
                tokens.push(Vec::new());
            }
        }

        Ok(Self {
            vocab_size,
            tokens,
            merges: Vec::new(),
            compact_mode,
        })
    }

    /// Returns the configured vocabulary size.
    #[inline]
    pub fn vocab_size(&self) -> usize {
        self.vocab_size
    }

    /// Registers a BPE merge pair `(left, right) -> merged_id` for byte-fallback vocabularies.
    pub fn add_merge(
        &mut self,
        left: u32,
        right: u32,
        merged_id: u32,
    ) -> Result<(), &'static str> {
        if self.compact_mode {
            return Err("BPE merges require vocab_size >= 260");
        }
        if (left as usize) >= self.vocab_size
            || (right as usize) >= self.vocab_size
            || (merged_id as usize) < 260
            || (merged_id as usize) >= self.vocab_size
        {
            return Err("Invalid BPE merge token ID");
        }
        let mut combined = self.tokens[left as usize].clone();
        combined.extend_from_slice(&self.tokens[right as usize]);
        self.tokens[merged_id as usize] = combined;
        self.merges.push((left, right, merged_id));
        Ok(())
    }

    fn byte_to_token(&self, b: u8) -> u32 {
        if !self.compact_mode {
            return 4 + b as u32;
        }
        let lowered = b.to_ascii_lowercase();
        let slots = (self.vocab_size - 4).min(COMPACT_VOCAB_BYTES.len());
        for (i, &c) in COMPACT_VOCAB_BYTES[..slots].iter().enumerate() {
            if c == lowered {
                return (4 + i) as u32;
            }
        }
        (4 + (lowered as usize % (self.vocab_size - 4))) as u32
    }

    /// Encodes UTF-8 text into token IDs, greedily applying registered BPE merges in rank order.
    pub fn encode(&self, text: &str, add_bos: bool) -> Vec<u32> {
        let mut ids = Vec::with_capacity(text.len() + usize::from(add_bos));
        if add_bos {
            ids.push(TOKEN_BOS);
        }
        let start = ids.len();
        for &b in text.as_bytes() {
            ids.push(self.byte_to_token(b));
        }
        for &(left, right, merged) in &self.merges {
            let mut i = start;
            while i + 1 < ids.len() {
                if ids[i] == left && ids[i + 1] == right {
                    ids[i] = merged;
                    ids.remove(i + 1);
                } else {
                    i += 1;
                }
            }
        }
        ids
    }

    /// Decodes token IDs back into UTF-8 text, skipping reserved special tokens (`0..4`).
    pub fn decode(&self, tokens: &[u32]) -> String {
        let mut bytes = Vec::new();
        for &tok in tokens {
            if tok < 4 {
                continue;
            }
            if let Some(piece) = self.tokens.get(tok as usize) {
                bytes.extend_from_slice(piece);
            }
        }
        String::from_utf8_lossy(&bytes).into_owned()
    }
}

/// Comprehensive runtime self-test for the pure-integer Q8_0 GGUF v3 LLM engine.
///
/// Verifies:
/// 1. GGUF v3 round-trip build/parse (`dim=32, layers=2, heads=4, kv_heads=2, vocab=64`)
/// 2. Rejection of bad magic, wrong version, truncated header/payload, oversized count,
///    invalid GGML type, and misaligned/out-of-bounds tensor descriptors
/// 3. Integer Q8_0 quantization, `dot_q8_i16`, `rmsnorm_q15`, and RoPE `pos = 0` identity
/// 4. 6-token autoregressive generation with `KvCache` matching uncached recompute bit-for-bit
/// 5. Deterministic top-k sampling and tokenizer encode/decode round-trip (including BPE merge)
/// 6. Semantic cosine similarity ranking (`identical > similar > unrelated`).
#[allow(dead_code)]
pub fn llm_selftest() -> bool {
    let Ok(blob) = build_demo_llama_gguf() else {
        return false;
    };
    let Ok(gguf) = parse_gguf_v3(&blob) else {
        return false;
    };
    let cfg = gguf.config();
    if cfg.embedding_length != 32
        || cfg.block_count != 2
        || cfg.head_count != 4
        || cfg.head_count_kv != 2
        || cfg.vocab_size != 64
        || cfg.context_length != 64
    {
        return false;
    }

    // Negative GGUF v3 parser tests.
    if parse_gguf_v3(&blob[..16]).is_ok() || parse_gguf_v3(&blob[..blob.len() - 1]).is_ok() {
        return false;
    }
    let mut bad_magic = blob.clone();
    bad_magic[0..4].copy_from_slice(b"NOPE");
    if parse_gguf_v3(&bad_magic).is_ok() {
        return false;
    }
    let mut bad_ver = blob.clone();
    bad_ver[4..8].copy_from_slice(&2u32.to_le_bytes());
    if parse_gguf_v3(&bad_ver).is_ok() {
        return false;
    }
    let mut huge_tc = blob.clone();
    huge_tc[8..16].copy_from_slice(&u64::MAX.to_le_bytes());
    if parse_gguf_v3(&huge_tc).is_ok() {
        return false;
    }

    // Corrupt first tensor's ggml_type and offset to confirm strict descriptor rejection.
    let mut cur = Cursor::new(&blob);
    let _ = cur.take(16);
    let Ok(kv_count) = cur.read_u64() else {
        return false;
    };
    for _ in 0..kv_count {
        if cur.read_string().is_err() {
            return false;
        }
        let Ok(vt) = cur.read_u32().and_then(GgufValueType::from_u32) else {
            return false;
        };
        if cur.read_value(vt, 0).is_err() {
            return false;
        }
    }
    if cur.read_string().is_err() {
        return false;
    }
    let Ok(n_dims) = cur.read_u32() else {
        return false;
    };
    if cur.take((n_dims as usize) * 8).is_err() {
        return false;
    }
    let type_pos = cur.pos;
    let mut bad_type = blob.clone();
    bad_type[type_pos..type_pos + 4].copy_from_slice(&99u32.to_le_bytes());
    if parse_gguf_v3(&bad_type).is_ok() {
        return false;
    }
    let mut bad_off = blob.clone();
    bad_off[type_pos + 4..type_pos + 12].copy_from_slice(&13u64.to_le_bytes());
    if parse_gguf_v3(&bad_off).is_ok() {
        return false;
    }

    // Q8_0 dot product & RoPE pos=0 identity sanity.
    let ones_half = [16_384i16; QK8_0];
    let qblk = Q8Block::quantize(&ones_half);
    let dot = dot_q8_i16(&qblk, &ones_half);
    if !(260_000..=264_000).contains(&dot) {
        return false;
    }
    let mut rope_vec = [1_000i16, -2_000, 3_000, -4_000, 5_000, -6_000, 7_000, -8_000];
    let rope_orig = rope_vec;
    if apply_rope_q15(&mut rope_vec, 8, 0).is_err() || rope_vec != rope_orig {
        return false;
    }
    let mut norm_out = [0i16; 8];
    let norm_w = [8_192i16; 8];
    if rmsnorm_q15(&rope_orig, &norm_w, &mut norm_out).is_err() {
        return false;
    }

    // Load model and prove 6-token KV-cache generation matches uncached recompute bit-for-bit.
    let Ok(model) = LlamaModel::from_gguf(&gguf) else {
        return false;
    };
    let mut cache = model.new_kv_cache();
    let mut seq: Vec<usize> = vec![4, 11, 23];
    let mut cached_logits = Vec::new();
    for (pos, &tok) in seq.iter().enumerate() {
        let Ok(l) = model.forward_token_cached(tok, pos, &mut cache) else {
            return false;
        };
        cached_logits = l;
    }
    for step in 0..6usize {
        let Ok(uncached_logits) = model.forward_uncached(&seq) else {
            return false;
        };
        if cached_logits != uncached_logits {
            return false;
        }
        let next_tok = sample_greedy(&cached_logits);
        seq.push(next_tok);
        if step + 1 < 6 {
            let Ok(l) = model.forward_token_cached(next_tok, seq.len() - 1, &mut cache) else {
                return false;
            };
            cached_logits = l;
        }
    }

    // Deterministic top-k sampling check.
    let mut rng_a = LlmRng::new(0x1234_5678);
    let mut rng_b = LlmRng::new(0x1234_5678);
    if sample_top_k(&cached_logits, 5, &mut rng_a) != sample_top_k(&cached_logits, 5, &mut rng_b) {
        return false;
    }

    // Tokenizer checks (compact vocab=64 + byte-fallback BPE merge vocab=264).
    let Ok(tok_compact) = LlmTokenizer::with_default_vocab(cfg.vocab_size) else {
        return false;
    };
    let enc = tok_compact.encode("kernel os 42", false);
    if enc.is_empty() || enc.iter().any(|&id| (id as usize) >= cfg.vocab_size) {
        return false;
    }
    if tok_compact.decode(&enc) != "kernel os 42" {
        return false;
    }
    let Ok(mut tok_bpe) = LlmTokenizer::with_default_vocab(264) else {
        return false;
    };
    let o_id = tok_bpe.encode("o", false)[0];
    let s_id = tok_bpe.encode("s", false)[0];
    if tok_bpe.add_merge(o_id, s_id, 260).is_err() {
        return false;
    }
    let bpe_ids = tok_bpe.encode("wmos", false);
    if !bpe_ids.contains(&260) || tok_bpe.decode(&bpe_ids) != "wmos" {
        return false;
    }

    // Semantic cosine similarity ranking check.
    let Ok(sim_identical) =
        model.semantic_similarity_q15(&tok_compact, "alpha beta gamma", "alpha beta gamma")
    else {
        return false;
    };
    let Ok(sim_similar) =
        model.semantic_similarity_q15(&tok_compact, "alpha beta gamma", "alpha beta delta")
    else {
        return false;
    };
    let Ok(sim_unrelated) =
        model.semantic_similarity_q15(&tok_compact, "alpha beta gamma", "zzzz 9999 qq")
    else {
        return false;
    };
    if sim_identical != Q15_ONE || !(sim_identical > sim_similar && sim_similar > sim_unrelated) {
        return false;
    }

    true
}

impl GgufFile<'_> {
    /// Returns the validated Llama model configuration.
    #[allow(dead_code)]
    #[inline]
    pub fn config(&self) -> &LlamaConfig {
        &self.config
    }
}
