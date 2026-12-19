//! Pure-Integer INT8 Quantized On-Device Neural Inference Engine (`user/ml.rs`).
//!
//! 100% Rust Stable `#![no_std]` with zero floating-point instructions.
//! Implements affine INT8 matrix multiplication (`qmatmul_i8`), quantized ReLU (`relu_i8`),
//! `argmax_i8`, Q15 fixed-point LUT Softmax (`softmax_q15`), 1D quantized convolution
//! (`Conv1dLayerI8`), and a 2-layer quantized MLP classifier (`MlpModelI8`).

use alloc::vec;
use alloc::vec::Vec;

/// Q15 fixed-point unity (`1.0 == 32768`).
#[allow(dead_code)]
pub const Q15_ONE: i32 = 32_768;

/// Precomputed `round(32768 * exp(-k / 8))` for `k in 0..89` (Q3 logit difference -> Q15 weight).
/// For `k >= 89`, `exp(-k / 8) * 32768 < 0.5`, which rounds to `0`.
const EXP_NEG_Q3_LUT: [u16; 89] = [
    32768, 28918, 25520, 22521, 19875, 17539, 15479, 13660,
    12055, 10638,  9388,  8285,  7312,  6452,  5694,  5025,
     4435,  3914,  3454,  3048,  2690,  2374,  2095,  1849,
     1631,  1440,  1271,  1121,   990,   873,   771,   680,
      600,   530,   467,   412,   364,   321,   283,   250,
      221,   195,   172,   152,   134,   118,   104,    92,
       81,    72,    63,    56,    49,    43,    38,    34,
       30,    26,    23,    21,    18,    16,    14,    12,
       11,    10,     9,     8,     7,     6,     5,     5,
        4,     4,     3,     3,     2,     2,     2,     2,
        1,     1,     1,     1,     1,     1,     1,     1,
        1,
];

/// Symmetric round-half-away-from-zero right shift on `i64` without signed overflow.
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

/// Computes effective output Q15 scale `(sa * sb * 2^out_shift) / 2^15` with saturation.
#[inline]
fn combined_scale_q15(sa: i32, sb: i32, out_shift: u8) -> i32 {
    if sa <= 0 || sb <= 0 {
        return 0;
    }
    let prod = (sa as u64).saturating_mul(sb as u64);
    let scaled = if out_shift >= 15 {
        let lshift = (out_shift - 15) as u32;
        if lshift >= 63 {
            u64::MAX
        } else {
            prod.saturating_mul(1u64 << lshift)
        }
    } else {
        let rshift = (15 - out_shift) as u32;
        (prod.saturating_add(1u64 << (rshift - 1))) >> rshift
    };
    scaled.clamp(1, i32::MAX as u64) as i32
}

/// 2D row-major affine-quantized INT8 tensor (`real ~= (q - zero_point) * scale_q15 / 32768`).
#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TensorI8 {
    pub rows: usize,
    pub cols: usize,
    pub scale_q15: i32,
    pub zero_point: i8,
    pub data: Vec<i8>,
}

#[allow(dead_code)]
impl TensorI8 {
    /// Constructs a validated 2D INT8 tensor from owned row-major storage.
    pub fn new(
        rows: usize,
        cols: usize,
        scale_q15: i32,
        zero_point: i8,
        data: Vec<i8>,
    ) -> Result<Self, &'static str> {
        let expected = rows.checked_mul(cols).ok_or("Tensor shape overflow")?;
        if data.len() != expected {
            return Err("Tensor data length does not match rows * cols");
        }
        if scale_q15 < 0 {
            return Err("Tensor scale_q15 must be non-negative");
        }
        Ok(Self {
            rows,
            cols,
            scale_q15,
            zero_point,
            data,
        })
    }

    /// Constructs a validated 2D INT8 tensor by copying `slice`.
    pub fn from_slice(
        rows: usize,
        cols: usize,
        scale_q15: i32,
        zero_point: i8,
        slice: &[i8],
    ) -> Result<Self, &'static str> {
        Self::new(rows, cols, scale_q15, zero_point, slice.to_vec())
    }

    /// Allocates a `rows x cols` tensor filled with raw `0i8`.
    pub fn zeros(rows: usize, cols: usize, scale_q15: i32, zero_point: i8) -> Self {
        let len = rows.saturating_mul(cols);
        Self {
            rows,
            cols,
            scale_q15: scale_q15.max(0),
            zero_point,
            data: vec![0i8; len],
        }
    }

    /// Validates internal shape invariants (`rows * cols == data.len()`).
    pub fn validate(&self) -> Result<(), &'static str> {
        let expected = self
            .rows
            .checked_mul(self.cols)
            .ok_or("Tensor shape overflow")?;
        if self.data.len() != expected {
            return Err("Tensor data length mismatch");
        }
        if self.scale_q15 < 0 {
            return Err("Tensor scale_q15 must be non-negative");
        }
        Ok(())
    }

    /// Returns the element at `(r, c)`, or `None` if out of bounds.
    #[inline]
    pub fn get(&self, r: usize, c: usize) -> Option<i8> {
        if r >= self.rows || c >= self.cols {
            return None;
        }
        self.data.get(r * self.cols + c).copied()
    }

    /// Sets the element at `(r, c)`.
    #[inline]
    pub fn set(&mut self, r: usize, c: usize, val: i8) -> Result<(), &'static str> {
        if r >= self.rows || c >= self.cols {
            return Err("Tensor index out of bounds");
        }
        let idx = r * self.cols + c;
        let slot = self.data.get_mut(idx).ok_or("Tensor storage out of bounds")?;
        *slot = val;
        Ok(())
    }
}

/// Exact affine INT8 quantized matrix multiply:
/// `out[r, c] = clamp_i8(round_shr(bias[c] + sum_k (a[r, k] - zp_a) * (b[k, c] - zp_b), out_shift))`.
#[allow(dead_code)]
pub fn qmatmul_i8(
    a: &TensorI8,
    b: &TensorI8,
    bias: Option<&[i32]>,
    out_shift: u8,
) -> Result<TensorI8, &'static str> {
    a.validate()?;
    b.validate()?;
    if a.rows == 0 || a.cols == 0 || b.cols == 0 {
        return Err("qmatmul_i8 requires non-empty dimensions");
    }
    if a.cols != b.rows {
        return Err("qmatmul_i8 inner dimension mismatch (a.cols != b.rows)");
    }
    if out_shift >= 63 {
        return Err("qmatmul_i8 out_shift must be < 63");
    }
    if let Some(bv) = bias {
        if bv.len() != b.cols {
            return Err("qmatmul_i8 bias length must equal b.cols");
        }
    }

    let m = a.rows;
    let k_dim = a.cols;
    let n = b.cols;
    let out_len = m.checked_mul(n).ok_or("qmatmul_i8 output size overflow")?;
    let mut out = Vec::with_capacity(out_len);

    let zp_a = a.zero_point as i64;
    let zp_b = b.zero_point as i64;

    for r in 0..m {
        let a_row = &a.data[r * k_dim..(r + 1) * k_dim];
        for c in 0..n {
            let mut acc: i64 = bias.map_or(0i64, |bv| bv[c] as i64);
            for k in 0..k_dim {
                let av = (a_row[k] as i64) - zp_a;
                let bv = (b.data[k * n + c] as i64) - zp_b;
                acc += av * bv;
            }
            let shifted = rounding_shr_i64(acc, out_shift);
            let clamped = shifted.clamp(i8::MIN as i64, i8::MAX as i64) as i8;
            out.push(clamped);
        }
    }

    let out_scale = combined_scale_q15(a.scale_q15, b.scale_q15, out_shift);
    Ok(TensorI8 {
        rows: m,
        cols: n,
        scale_q15: out_scale,
        zero_point: 0,
        data: out,
    })
}

/// In-place quantized ReLU clamping every element below `t.zero_point` up to `t.zero_point`.
#[allow(dead_code)]
pub fn relu_i8(t: &mut TensorI8) {
    let zp = t.zero_point;
    for v in t.data.iter_mut() {
        if *v < zp {
            *v = zp;
        }
    }
}

/// Returns the flat index of the first maximum element in `t`, or `None` if empty.
#[allow(dead_code)]
pub fn argmax_i8(t: &TensorI8) -> Option<usize> {
    if t.data.is_empty() {
        return None;
    }
    let mut best_idx = 0usize;
    let mut best_val = t.data[0];
    for (i, &v) in t.data.iter().enumerate().skip(1) {
        if v > best_val {
            best_val = v;
            best_idx = i;
        }
    }
    Some(best_idx)
}

/// Pure-integer Q15 Softmax using the Q3 exponential lookup table.
///
/// Normalizes probabilities over `logits` so that `sum(probs) == 32768` (`Q15_ONE`) for any
/// non-empty slice, preserving `argmax(probs) == argmax(logits)` without floating-point ops.
#[allow(dead_code)]
pub fn softmax_q15(logits: &[i32]) -> Vec<u16> {
    if logits.is_empty() {
        return Vec::new();
    }

    let mut max_idx = 0usize;
    let mut max_val = logits[0];
    for (i, &x) in logits.iter().enumerate().skip(1) {
        if x > max_val {
            max_val = x;
            max_idx = i;
        }
    }

    let mut weights = Vec::with_capacity(logits.len());
    let mut sum_w: u64 = 0;
    for &x in logits {
        let diff = (max_val as i64 - x as i64) as u64;
        let w = if (diff as usize) < EXP_NEG_Q3_LUT.len() {
            EXP_NEG_Q3_LUT[diff as usize] as u32
        } else {
            0u32
        };
        weights.push(w);
        sum_w += w as u64;
    }

    let mut probs = Vec::with_capacity(logits.len());
    let mut total: i64 = 0;
    for &w in &weights {
        let p = (((w as u64) * (Q15_ONE as u64) + (sum_w / 2)) / sum_w) as u16;
        probs.push(p);
        total += p as i64;
    }

    let mut rem = (Q15_ONE as i64) - total;
    if rem > 0 {
        probs[max_idx] = (probs[max_idx] as i64 + rem) as u16;
    } else if rem < 0 {
        // Subtract rounding overshoot from non-maximum entries so argmax is strictly preserved.
        for i in (0..probs.len()).rev() {
            if rem == 0 {
                break;
            }
            if i == max_idx || probs[i] == 0 {
                continue;
            }
            let dec = (probs[i] as i64).min(-rem);
            probs[i] = (probs[i] as i64 - dec) as u16;
            rem += dec;
        }
    }

    probs
}

/// 1D quantized convolution layer operating on INT8 signal sequences.
#[allow(dead_code)]
#[derive(Clone, Debug)]
pub struct Conv1dLayerI8 {
    pub kernel: Vec<i8>,
    pub bias: i32,
    pub stride: usize,
    pub padding: usize,
    pub shift: u8,
    pub relu: bool,
}

#[allow(dead_code)]
impl Conv1dLayerI8 {
    /// Creates a validated 1D quantized convolution layer.
    pub fn new(
        kernel: Vec<i8>,
        bias: i32,
        stride: usize,
        padding: usize,
        shift: u8,
        relu: bool,
    ) -> Result<Self, &'static str> {
        if kernel.is_empty() {
            return Err("Conv1d kernel must be non-empty");
        }
        if stride == 0 {
            return Err("Conv1d stride must be >= 1");
        }
        if shift >= 63 {
            return Err("Conv1d shift must be < 63");
        }
        Ok(Self {
            kernel,
            bias,
            stride,
            padding,
            shift,
            relu,
        })
    }

    /// Runs 1D integer convolution with symmetric rounding shift, INT8 clamping, and optional ReLU.
    pub fn forward(&self, input: &[i8]) -> Vec<i8> {
        if self.kernel.is_empty() || self.stride == 0 {
            return Vec::new();
        }
        let k_len = self.kernel.len();
        let padded_len = input.len().saturating_add(self.padding.saturating_mul(2));
        if padded_len < k_len {
            return Vec::new();
        }
        let out_len = (padded_len - k_len) / self.stride + 1;
        let mut out = Vec::with_capacity(out_len);

        for o in 0..out_len {
            let base = o * self.stride;
            let mut acc: i64 = self.bias as i64;
            for k in 0..k_len {
                let pos = base + k;
                if pos >= self.padding {
                    let src = pos - self.padding;
                    if src < input.len() {
                        acc += (input[src] as i64) * (self.kernel[k] as i64);
                    }
                }
            }
            let mut q = rounding_shr_i64(acc, self.shift)
                .clamp(i8::MIN as i64, i8::MAX as i64) as i8;
            if self.relu && q < 0 {
                q = 0;
            }
            out.push(q);
        }

        out
    }
}

/// 2-layer INT8 quantized MLP classifier (`Linear1 -> ReLU -> Linear2`).
#[allow(dead_code)]
#[derive(Clone, Debug)]
pub struct MlpModelI8 {
    pub w1: TensorI8,
    pub b1: Vec<i32>,
    pub shift1: u8,
    pub w2: TensorI8,
    pub b2: Vec<i32>,
    pub shift2: u8,
}

#[allow(dead_code)]
impl MlpModelI8 {
    /// Constructs a validated 2-layer INT8 MLP.
    pub fn new(
        w1: TensorI8,
        b1: Vec<i32>,
        shift1: u8,
        w2: TensorI8,
        b2: Vec<i32>,
        shift2: u8,
    ) -> Result<Self, &'static str> {
        w1.validate()?;
        w2.validate()?;
        if w1.cols != w2.rows {
            return Err("MLP hidden dimension mismatch (w1.cols != w2.rows)");
        }
        if b1.len() != w1.cols {
            return Err("MLP b1 length must equal w1.cols");
        }
        if b2.len() != w2.cols {
            return Err("MLP b2 length must equal w2.cols");
        }
        if shift1 >= 63 || shift2 >= 63 {
            return Err("MLP shifts must be < 63");
        }
        Ok(Self {
            w1,
            b1,
            shift1,
            w2,
            b2,
            shift2,
        })
    }

    /// Runs `input -> Linear1 -> ReLU -> Linear2`, returning the output quantized tensor.
    pub fn forward(&self, input: &TensorI8) -> Result<TensorI8, &'static str> {
        let mut hidden = qmatmul_i8(input, &self.w1, Some(&self.b1), self.shift1)?;
        relu_i8(&mut hidden);
        qmatmul_i8(&hidden, &self.w2, Some(&self.b2), self.shift2)
    }

    /// Runs single-sample inference from a feature slice and returns integer logits.
    pub fn forward_logits(&self, features: &[i8]) -> Result<Vec<i32>, &'static str> {
        if features.len() != self.w1.rows {
            return Err("MLP input feature length mismatch");
        }
        let inp = TensorI8::from_slice(1, features.len(), Q15_ONE / 64, 0, features)?;
        let out = self.forward(&inp)?;
        Ok(out.data.iter().map(|&v| v as i32).collect())
    }

    /// Predicts `(class_id, probs_q15)` for a single INT8 feature vector.
    pub fn predict(&self, features: &[i8]) -> Result<(usize, Vec<u16>), &'static str> {
        let logits = self.forward_logits(features)?;
        let probs = softmax_q15(&logits);
        let mut best = 0usize;
        for (i, &p) in probs.iter().enumerate().skip(1) {
            if p > probs[best] {
                best = i;
            }
        }
        Ok((best, probs))
    }

    /// Built-in 2-layer INT8 XOR classifier (2 inputs -> 4 ReLU hidden -> 2 classes).
    /// Bipolar Q6 inputs `(-64, +64)` classify XOR with 100% accuracy (non-linearly separable).
    pub fn builtin_xor() -> Self {
        let w1 = TensorI8 {
            rows: 2,
            cols: 4,
            scale_q15: Q15_ONE / 64,
            zero_point: 0,
            data: vec![
                -64, -64,  64,  64,
                -64,  64, -64,  64,
            ],
        };
        let b1 = vec![-4096, -4096, -4096, -4096];
        let w2 = TensorI8 {
            rows: 4,
            cols: 2,
            scale_q15: Q15_ONE / 64,
            zero_point: 0,
            data: vec![
                 64, -64,
                -64,  64,
                -64,  64,
                 64, -64,
            ],
        };
        let b2 = vec![0, 0];
        Self {
            w1,
            b1,
            shift1: 6,
            w2,
            b2,
            shift2: 6,
        }
    }

    /// Built-in 2-layer INT8 4-class telemetry/intent classifier:
    /// features `[cpu, mem, net, io]` -> `0=Idle, 1=ComputeBurst, 2=NetIoAnomaly, 3=Overload`.
    pub fn builtin_intent_classifier() -> Self {
        let w1 = TensorI8 {
            rows: 4,
            cols: 4,
            scale_q15: Q15_ONE / 64,
            zero_point: 0,
            data: vec![
                -32,  32, -32,  32,
                -32,  32, -32,  32,
                -32, -32,  32,  32,
                -32, -32,  32,  32,
            ],
        };
        let b1 = vec![-2048, -2048, -2048, -4096];
        let w2 = TensorI8 {
            rows: 4,
            cols: 4,
            scale_q15: Q15_ONE / 64,
            zero_point: 0,
            data: vec![
                 48, -16, -16, -16,
                -16,  48, -16, -16,
                -16, -16,  48, -16,
                -16, -16, -16,  48,
            ],
        };
        let b2 = vec![0, 0, 0, 0];
        Self {
            w1,
            b1,
            shift1: 6,
            w2,
            b2,
            shift2: 6,
        }
    }
}

/// Comprehensive self-test verifying exact INT8 qmatmul, ReLU, Q15 Softmax, Conv1d,
/// and 100% classification accuracy on both the 2-layer XOR and 4-class intent MLPs.
#[allow(dead_code)]
pub fn ml_selftest() -> bool {
    // 1. Exact INT8 quantized matmul with zero-point, bias, rounding shift, and saturation clamp
    let Ok(a) = TensorI8::from_slice(2, 3, 1024, 2, &[4, 0, 6, 127, 127, 127]) else {
        return false;
    };
    let Ok(b) = TensorI8::from_slice(3, 2, 1024, -1, &[1, -3, 3, 1, -1, 5]) else {
        return false;
    };
    // Row 0: a-zp_a = [2, -2, 4]
    //   Col 0: b-zp_b = [2, 4, 0]   -> dot = 4 - 8 + 0 = -4; +bias(10) = 6; round_shr(6, 2) = 2
    //   Col 1: b-zp_b = [-2, 2, 6]  -> dot = -4 - 4 + 24 = 16; +bias(-3) = 13; round_shr(13, 2) = 3
    // Row 1: a-zp_a = [125, 125, 125]
    //   Col 0: dot = 125*(2+4+0) = 750; +10 = 760; >>2 = 190 -> clamp 127
    //   Col 1: dot = 125*(-2+2+6) = 750; -3 = 747; round_shr(747, 2) = 187 -> clamp 127
    let Ok(c) = qmatmul_i8(&a, &b, Some(&[10, -3]), 2) else {
        return false;
    };
    if c.rows != 2 || c.cols != 2 || c.data != [2, 3, 127, 127] {
        return false;
    }

    // Negative clamping check: -500 >> 1 = -250 -> clamp -128
    let Ok(neg_a) = TensorI8::from_slice(1, 2, Q15_ONE, 0, &[-100, -100]) else {
        return false;
    };
    let Ok(neg_b) = TensorI8::from_slice(2, 1, Q15_ONE, 0, &[5, 5]) else {
        return false;
    };
    let Ok(neg_c) = qmatmul_i8(&neg_a, &neg_b, None, 1) else {
        return false;
    };
    if neg_c.data != [-128] {
        return false;
    }

    // Mismatched dimension rejection
    if qmatmul_i8(&a, &neg_a, None, 0).is_ok() {
        return false;
    }

    // 2. ReLU clamping (symmetric & asymmetric zero_point) and argmax_i8
    let Ok(mut r_sym) = TensorI8::from_slice(1, 5, Q15_ONE, 0, &[-128, -1, 0, 42, 127]) else {
        return false;
    };
    relu_i8(&mut r_sym);
    if r_sym.data != [0, 0, 0, 42, 127] || argmax_i8(&r_sym) != Some(4) {
        return false;
    }
    let Ok(mut r_asym) = TensorI8::from_slice(1, 4, Q15_ONE, -10, &[-50, -10, -5, 20]) else {
        return false;
    };
    relu_i8(&mut r_asym);
    if r_asym.data != [-10, -10, -5, 20] || argmax_i8(&r_asym) != Some(3) {
        return false;
    }

    // 3. Q15 Softmax normalization (sum == 32768, monotonic, argmax matches max logit)
    let logits_a = [-12, 4, 20, 8];
    let probs_a = softmax_q15(&logits_a);
    let sum_a: u32 = probs_a.iter().map(|&p| p as u32).sum();
    if probs_a.len() != 4 || sum_a != Q15_ONE as u32 {
        return false;
    }
    if !(probs_a[2] > probs_a[3] && probs_a[3] > probs_a[1] && probs_a[1] > probs_a[0]) {
        return false;
    }
    // Equal-logit tie case (3-way rounding test) + extreme i32 bounds
    let probs_tie = softmax_q15(&[5, 5, 5]);
    if probs_tie.iter().map(|&p| p as u32).sum::<u32>() != Q15_ONE as u32
        || probs_tie[0] < probs_tie[1]
        || probs_tie[0] < probs_tie[2]
    {
        return false;
    }
    let probs_ext = softmax_q15(&[i32::MIN, 0, i32::MAX]);
    if probs_ext != [0, 0, Q15_ONE as u16] {
        return false;
    }

    // 4. 1D quantized convolution (edge detector kernel [-1, 0, 1] with padding=1, shift=0, relu=true)
    let Ok(conv) = Conv1dLayerI8::new(vec![-1, 0, 1], 0, 1, 1, 0, true) else {
        return false;
    };
    // Input [10, 20, 50, 50, 10], padded [0, 10, 20, 50, 50, 10, 0]
    // Outputs before ReLU: [20, 40, 30, -40, -50] -> after ReLU: [20, 40, 30, 0, 0]
    let conv_out = conv.forward(&[10, 20, 50, 50, 10]);
    if conv_out != [20, 40, 30, 0, 0] {
        return false;
    }

    // 5. Trained 2-layer INT8 XOR MLP (4/4 non-linear patterns = 100% accuracy)
    let xor_model = MlpModelI8::builtin_xor();
    let xor_cases: [([i8; 2], usize); 4] = [
        ([-64, -64], 0),
        ([-64,  64], 1),
        ([ 64, -64], 1),
        ([ 64,  64], 0),
    ];
    for &(feats, expected_cls) in &xor_cases {
        let Ok((pred, probs)) = xor_model.predict(&feats) else {
            return false;
        };
        let sum: u32 = probs.iter().map(|&p| p as u32).sum();
        if pred != expected_cls || sum != Q15_ONE as u32 || probs[pred] < 30_000 {
            return false;
        }
    }

    // 6. Trained 2-layer INT8 4-class intent MLP (4/4 patterns = 100% accuracy)
    let intent_model = MlpModelI8::builtin_intent_classifier();
    let intent_cases: [([i8; 4], usize); 4] = [
        ([-48, -48, -48, -48], 0),
        ([ 64,  48, -48, -48], 1),
        ([-48, -48,  64,  48], 2),
        ([ 64,  64,  64,  64], 3),
    ];
    for &(feats, expected_cls) in &intent_cases {
        let Ok((pred, probs)) = intent_model.predict(&feats) else {
            return false;
        };
        let sum: u32 = probs.iter().map(|&p| p as u32).sum();
        if pred != expected_cls || sum != Q15_ONE as u32 || probs[pred] < 30_000 {
            return false;
        }
    }

    true
}
