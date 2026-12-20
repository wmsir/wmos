//! Pure-Rust `#![no_std]` NIST P-256 (`secp256r1` / `prime256v1`) ECDSA-SHA256 verification and ECDHE key exchange.
//!
//! Uses 4-limb (`[u64; 4]`) CIOS Montgomery arithmetic over both the curve field `Fp`
//! and scalar order field `Fn`, with Jacobian projective coordinates (`a = -3 mod p`).

use crate::crypto::sha256;

type U256 = [u64; 4];

const ZERO: U256 = [0, 0, 0, 0];
const ONE: U256 = [1, 0, 0, 0];

/// NIST P-256 field prime `p = 2^256 - 2^224 + 2^192 + 2^96 - 1`.
const P: U256 = [
    0xFFFF_FFFF_FFFF_FFFF,
    0x0000_0000_FFFF_FFFF,
    0x0000_0000_0000_0000,
    0xFFFF_FFFF_0000_0001,
];
const P_N0_INV: u64 = 0x0000_0000_0000_0001;
const P_R: U256 = [
    0x0000_0000_0000_0001,
    0xFFFF_FFFF_0000_0000,
    0xFFFF_FFFF_FFFF_FFFF,
    0x0000_0000_FFFF_FFFE,
];
const P_R2: U256 = [
    0x0000_0000_0000_0003,
    0xFFFF_FFFB_FFFF_FFFF,
    0xFFFF_FFFF_FFFF_FFFE,
    0x0000_0004_FFFF_FFFD,
];
const P_MINUS_2: U256 = [
    0xFFFF_FFFF_FFFF_FFFD,
    0x0000_0000_FFFF_FFFF,
    0x0000_0000_0000_0000,
    0xFFFF_FFFF_0000_0001,
];

/// NIST P-256 curve order `n`.
const N: U256 = [
    0xF3B9_CAC2_FC63_2551,
    0xBCE6_FAAD_A717_9E84,
    0xFFFF_FFFF_FFFF_FFFF,
    0xFFFF_FFFF_0000_0000,
];
const N_N0_INV: u64 = 0xCCD1_C8AA_EE00_BC4F;
const N_R: U256 = [
    0x0C46_353D_039C_DAAF,
    0x4319_0552_58E8_617B,
    0x0000_0000_0000_0000,
    0x0000_0000_FFFF_FFFF,
];
const N_R2: U256 = [
    0x8324_4C95_BE79_EEA2,
    0x4699_799C_49BD_6FA6,
    0x2845_B239_2B6B_EC59,
    0x66E1_2D94_F3D9_5620,
];
const N_MINUS_2: U256 = [
    0xF3B9_CAC2_FC63_254F,
    0xBCE6_FAAD_A717_9E84,
    0xFFFF_FFFF_FFFF_FFFF,
    0xFFFF_FFFF_0000_0000,
];

/// NIST P-256 curve constant `b` (`y^2 = x^3 - 3x + b mod p`).
const CURVE_B: U256 = [
    0x3BCE_3C3E_27D2_604B,
    0x651D_06B0_CC53_B0F6,
    0xB3EB_BD55_7698_86BC,
    0x5AC6_35D8_AA3A_93E7,
];

/// NIST P-256 generator point `G = (GX, GY)`.
const GX: U256 = [
    0xF4A1_3945_D898_C296,
    0x7703_7D81_2DEB_33A0,
    0xF8BC_E6E5_63A4_40F2,
    0x6B17_D1F2_E12C_4247,
];
const GY: U256 = [
    0xCBB6_4068_37BF_51F5,
    0x2BCE_3357_6B31_5ECE,
    0x8EE7_EB4A_7C0F_9E16,
    0x4FE3_42E2_FE1A_7F9B,
];

#[inline]
fn ge256(a: &U256, b: &U256) -> bool {
    for i in (0..4).rev() {
        if a[i] != b[i] {
            return a[i] > b[i];
        }
    }
    true
}

#[inline]
fn add256(a: &U256, b: &U256) -> (U256, u64) {
    let mut out = [0u64; 4];
    let mut c: u128 = 0;
    for i in 0..4 {
        let s = (a[i] as u128) + (b[i] as u128) + c;
        out[i] = s as u64;
        c = s >> 64;
    }
    (out, c as u64)
}

#[inline]
fn sub256(a: &U256, b: &U256) -> (U256, u64) {
    let mut out = [0u64; 4];
    let mut borrow: u128 = 0;
    for i in 0..4 {
        let ai = a[i] as u128;
        let bi = (b[i] as u128) + borrow;
        if ai >= bi {
            out[i] = (ai - bi) as u64;
            borrow = 0;
        } else {
            out[i] = ((1u128 << 64) + ai - bi) as u64;
            borrow = 1;
        }
    }
    (out, borrow as u64)
}

#[inline]
fn mod_add(a: &U256, b: &U256, m: &U256) -> U256 {
    let (s, carry) = add256(a, b);
    if carry != 0 || ge256(&s, m) {
        sub256(&s, m).0
    } else {
        s
    }
}

#[inline]
fn mod_sub(a: &U256, b: &U256, m: &U256) -> U256 {
    let (d, borrow) = sub256(a, b);
    if borrow != 0 {
        add256(&d, m).0
    } else {
        d
    }
}

/// 4-limb CIOS Montgomery multiplication: `a * b * R^{-1} mod m`.
fn mont_mul4(a: &U256, b: &U256, m: &U256, m0_inv: u64) -> U256 {
    let mut t = [0u64; 6];
    for &ai_u64 in a.iter() {
        let ai = ai_u64 as u128;
        let mut c: u128 = 0;
        for j in 0..4 {
            let sum = (t[j] as u128) + ai * (b[j] as u128) + c;
            t[j] = sum as u64;
            c = sum >> 64;
        }
        let sum = (t[4] as u128) + c;
        t[4] = sum as u64;
        t[5] = (sum >> 64) as u64;

        let q = t[0].wrapping_mul(m0_inv) as u128;
        let mut c2: u128 = ((t[0] as u128) + q * (m[0] as u128)) >> 64;
        for j in 1..4 {
            let sum2 = (t[j] as u128) + q * (m[j] as u128) + c2;
            t[j - 1] = sum2 as u64;
            c2 = sum2 >> 64;
        }
        let sum2 = (t[4] as u128) + c2;
        t[3] = sum2 as u64;
        t[4] = t[5] + ((sum2 >> 64) as u64);
        t[5] = 0;
    }

    let out = [t[0], t[1], t[2], t[3]];
    if t[4] != 0 || ge256(&out, m) {
        sub256(&out, m).0
    } else {
        out
    }
}

fn mont_pow4(base_m: &U256, exp: &U256, m: &U256, m0_inv: u64, r_mod_m: &U256) -> U256 {
    let mut acc = *r_mod_m;
    for limb_idx in (0..4).rev() {
        let w = exp[limb_idx];
        for bit in (0..64).rev() {
            acc = mont_mul4(&acc, &acc, m, m0_inv);
            if ((w >> bit) & 1) != 0 {
                acc = mont_mul4(&acc, base_m, m, m0_inv);
            }
        }
    }
    acc
}

// --- Field Fp (mod P) helpers (values stored in Montgomery form) ---

#[inline]
fn fp_to_mont(x: &U256) -> U256 {
    mont_mul4(x, &P_R2, &P, P_N0_INV)
}

#[inline]
fn fp_from_mont(x: &U256) -> U256 {
    mont_mul4(x, &ONE, &P, P_N0_INV)
}

#[inline]
fn fp_mul(a: &U256, b: &U256) -> U256 {
    mont_mul4(a, b, &P, P_N0_INV)
}

#[inline]
fn fp_sq(a: &U256) -> U256 {
    mont_mul4(a, a, &P, P_N0_INV)
}

#[inline]
fn fp_add(a: &U256, b: &U256) -> U256 {
    mod_add(a, b, &P)
}

#[inline]
fn fp_sub(a: &U256, b: &U256) -> U256 {
    mod_sub(a, b, &P)
}

#[inline]
fn fp_dbl(a: &U256) -> U256 {
    fp_add(a, a)
}

fn fp_inv(a_m: &U256) -> U256 {
    mont_pow4(a_m, &P_MINUS_2, &P, P_N0_INV, &P_R)
}

// --- Scalar field Fn (mod N) helpers ---

#[inline]
fn fn_to_mont(x: &U256) -> U256 {
    mont_mul4(x, &N_R2, &N, N_N0_INV)
}

#[inline]
fn fn_from_mont(x: &U256) -> U256 {
    mont_mul4(x, &ONE, &N, N_N0_INV)
}

#[inline]
fn fn_mul(a_m: &U256, b_m: &U256) -> U256 {
    mont_mul4(a_m, b_m, &N, N_N0_INV)
}

fn fn_inv(a_m: &U256) -> U256 {
    mont_pow4(a_m, &N_MINUS_2, &N, N_N0_INV, &N_R)
}

// --- Jacobian curve point arithmetic over Fp (Montgomery coordinates) ---

#[derive(Clone, Copy)]
struct JacPoint {
    x: U256,
    y: U256,
    z: U256,
}

impl JacPoint {
    const INFINITY: Self = Self {
        x: ZERO,
        y: P_R,
        z: ZERO,
    };

    #[inline]
    fn is_infinity(&self) -> bool {
        self.z == ZERO
    }

    fn from_affine_raw(x: &U256, y: &U256) -> Self {
        Self {
            x: fp_to_mont(x),
            y: fp_to_mont(y),
            z: P_R,
        }
    }

    /// Jacobian point doubling for `a = -3` (EFD `dbl-2001-b`).
    fn double(&self) -> Self {
        if self.is_infinity() || self.y == ZERO {
            return Self::INFINITY;
        }
        let delta = fp_sq(&self.z);
        let gamma = fp_sq(&self.y);
        let beta = fp_mul(&self.x, &gamma);
        let x_minus_d = fp_sub(&self.x, &delta);
        let x_plus_d = fp_add(&self.x, &delta);
        let prod = fp_mul(&x_minus_d, &x_plus_d);
        let alpha = fp_add(&fp_dbl(&prod), &prod); // 3 * (X - delta) * (X + delta)

        let beta4 = fp_dbl(&fp_dbl(&beta));
        let beta8 = fp_dbl(&beta4);
        let x3 = fp_sub(&fp_sq(&alpha), &beta8);

        let y_plus_z = fp_add(&self.y, &self.z);
        let z3 = fp_sub(&fp_sub(&fp_sq(&y_plus_z), &gamma), &delta);

        let gamma_sq = fp_sq(&gamma);
        let gamma_sq8 = fp_dbl(&fp_dbl(&fp_dbl(&gamma_sq)));
        let y3 = fp_sub(&fp_mul(&alpha, &fp_sub(&beta4, &x3)), &gamma_sq8);

        Self {
            x: x3,
            y: y3,
            z: z3,
        }
    }

    /// General Jacobian point addition handling infinity, equal, and negated points.
    fn add(&self, other: &Self) -> Self {
        if self.is_infinity() {
            return *other;
        }
        if other.is_infinity() {
            return *self;
        }
        let z1z1 = fp_sq(&self.z);
        let z2z2 = fp_sq(&other.z);
        let u1 = fp_mul(&self.x, &z2z2);
        let u2 = fp_mul(&other.x, &z1z1);
        let s1 = fp_mul(&self.y, &fp_mul(&other.z, &z2z2));
        let s2 = fp_mul(&other.y, &fp_mul(&self.z, &z1z1));

        if u1 == u2 {
            if s1 == s2 {
                return self.double();
            }
            return Self::INFINITY;
        }

        let h = fp_sub(&u2, &u1);
        let i = fp_sq(&fp_dbl(&h));
        let j = fp_mul(&h, &i);
        let r = fp_dbl(&fp_sub(&s2, &s1));
        let v = fp_mul(&u1, &i);

        let x3 = fp_sub(&fp_sub(&fp_sq(&r), &j), &fp_dbl(&v));
        let y3 = fp_sub(&fp_mul(&r, &fp_sub(&v, &x3)), &fp_dbl(&fp_mul(&s1, &j)));
        let z_sum = fp_add(&self.z, &other.z);
        let z3 = fp_mul(&fp_sub(&fp_sub(&fp_sq(&z_sum), &z1z1), &z2z2), &h);

        Self {
            x: x3,
            y: y3,
            z: z3,
        }
    }
}

/// Computes `u1 * G + u2 * Q` via Shamir's trick (single 256-bit double-and-add loop).
fn mul_add(u1: &U256, g: &JacPoint, u2: &U256, q: &JacPoint) -> JacPoint {
    let g_plus_q = g.add(q);
    let mut acc = JacPoint::INFINITY;
    for limb_idx in (0..4).rev() {
        let w1 = u1[limb_idx];
        let w2 = u2[limb_idx];
        for bit in (0..64).rev() {
            acc = acc.double();
            let b1 = ((w1 >> bit) & 1) != 0;
            let b2 = ((w2 >> bit) & 1) != 0;
            match (b1, b2) {
                (true, true) => acc = acc.add(&g_plus_q),
                (true, false) => acc = acc.add(g),
                (false, true) => acc = acc.add(q),
                (false, false) => {}
            }
        }
    }
    acc
}

/// Computes `k * p` in Jacobian coordinates over `Fp`.
fn scalar_mul(k: &U256, p: &JacPoint) -> JacPoint {
    let mut acc = JacPoint::INFINITY;
    for limb_idx in (0..4).rev() {
        let w = k[limb_idx];
        for bit in (0..64).rev() {
            acc = acc.double();
            if ((w >> bit) & 1) != 0 {
                acc = acc.add(p);
            }
        }
    }
    acc
}

fn u256_to_bytes32(v: &U256) -> [u8; 32] {
    let mut out = [0u8; 32];
    for i in 0..4 {
        let off = (3 - i) * 8;
        out[off..off + 8].copy_from_slice(&v[i].to_be_bytes());
    }
    out
}

fn bytes32_to_u256(b: &[u8]) -> U256 {
    let mut out = [0u64; 4];
    for i in 0..4 {
        let off = (3 - i) * 8;
        out[i] = u64::from_be_bytes([
            b[off],
            b[off + 1],
            b[off + 2],
            b[off + 3],
            b[off + 4],
            b[off + 5],
            b[off + 6],
            b[off + 7],
        ]);
    }
    out
}

fn read_der_tlv(data: &[u8]) -> Option<(u8, &[u8], &[u8])> {
    if data.len() < 2 {
        return None;
    }
    let tag = data[0];
    let lb = data[1];
    let (len, hdr) = if (lb & 0x80) == 0 {
        (lb as usize, 2usize)
    } else {
        let n = (lb & 0x7F) as usize;
        if n == 0 || n > 2 || data.len() < 2 + n {
            return None;
        }
        let mut l = 0usize;
        for i in 0..n {
            l = (l << 8) | (data[2 + i] as usize);
        }
        (l, 2 + n)
    };
    let end = hdr.checked_add(len)?;
    if data.len() < end {
        return None;
    }
    Some((tag, &data[hdr..end], &data[end..]))
}

fn parse_der_u256(val: &[u8]) -> Option<U256> {
    if val.is_empty() {
        return None;
    }
    // Reject negative ASN.1 INTEGER
    if (val[0] & 0x80) != 0 {
        return None;
    }
    let trimmed = if val[0] == 0 && val.len() > 1 {
        &val[1..]
    } else {
        val
    };
    if trimmed.is_empty() || trimmed.len() > 32 {
        return None;
    }
    let mut buf = [0u8; 32];
    buf[32 - trimmed.len()..].copy_from_slice(trimmed);
    Some(bytes32_to_u256(&buf))
}

fn parse_der_ecdsa_sig(der: &[u8]) -> Option<(U256, U256)> {
    let (0x30, seq, rem) = read_der_tlv(der)? else {
        return None;
    };
    if !rem.is_empty() {
        return None;
    }
    let (0x02, r_bytes, rest) = read_der_tlv(seq)? else {
        return None;
    };
    let (0x02, s_bytes, tail) = read_der_tlv(rest)? else {
        return None;
    };
    if !tail.is_empty() {
        return None;
    }
    let r = parse_der_u256(r_bytes)?;
    let s = parse_der_u256(s_bytes)?;
    Some((r, s))
}

fn is_on_p256_curve(x: &U256, y: &U256) -> bool {
    if ge256(x, &P) || ge256(y, &P) {
        return false;
    }
    let xm = fp_to_mont(x);
    let ym = fp_to_mont(y);
    let bm = fp_to_mont(&CURVE_B);

    let lhs = fp_sq(&ym);
    let x2 = fp_sq(&xm);
    let x3 = fp_mul(&x2, &xm);
    let x3_m3x = fp_sub(&x3, &fp_add(&fp_dbl(&xm), &xm));
    let rhs = fp_add(&x3_m3x, &bm);
    lhs == rhs
}

/// Computes the uncompressed SEC1 NIST P-256 public key `0x04 || X || Y` for `priv_scalar * G`.
/// Returns `None` if `priv_scalar` is `0` or `>= n`.
pub fn ecdh_public_key(priv_scalar: &[u8; 32]) -> Option<[u8; 65]> {
    let k = bytes32_to_u256(priv_scalar);
    if k == ZERO || ge256(&k, &N) {
        return None;
    }
    let g = JacPoint::from_affine_raw(&GX, &GY);
    let pt = scalar_mul(&k, &g);
    if pt.is_infinity() {
        return None;
    }
    let z_inv = fp_inv(&pt.z);
    let z_inv2 = fp_sq(&z_inv);
    let z_inv3 = fp_mul(&z_inv2, &z_inv);
    let x_aff = fp_from_mont(&fp_mul(&pt.x, &z_inv2));
    let y_aff = fp_from_mont(&fp_mul(&pt.y, &z_inv3));
    if !is_on_p256_curve(&x_aff, &y_aff) {
        return None;
    }
    let mut out = [0u8; 65];
    out[0] = 0x04;
    out[1..33].copy_from_slice(&u256_to_bytes32(&x_aff));
    out[33..65].copy_from_slice(&u256_to_bytes32(&y_aff));
    Some(out)
}

/// Computes the NIST P-256 ECDHE shared secret (affine X coordinate, 32-byte big-endian)
/// for `priv_scalar * peer_pub65`, validating that `peer_pub65` is an uncompressed point on P-256.
pub fn ecdh_shared_secret(priv_scalar: &[u8; 32], peer_pub65: &[u8; 65]) -> Option<[u8; 32]> {
    let k = bytes32_to_u256(priv_scalar);
    if k == ZERO || ge256(&k, &N) || peer_pub65[0] != 0x04 {
        return None;
    }
    let qx = bytes32_to_u256(&peer_pub65[1..33]);
    let qy = bytes32_to_u256(&peer_pub65[33..65]);
    if !is_on_p256_curve(&qx, &qy) {
        return None;
    }
    let q = JacPoint::from_affine_raw(&qx, &qy);
    let pt = scalar_mul(&k, &q);
    if pt.is_infinity() {
        return None;
    }
    let z_inv = fp_inv(&pt.z);
    let z_inv2 = fp_sq(&z_inv);
    let x_aff = fp_from_mont(&fp_mul(&pt.x, &z_inv2));
    Some(u256_to_bytes32(&x_aff))
}

/// Verifies a NIST P-256 (`secp256r1`) ECDSA-SHA256 ASN.1 DER signature against an uncompressed 65-byte public key.
pub fn verify_ecdsa_sha256(pubkey65: &[u8; 65], msg: &[u8], der_sig: &[u8]) -> bool {
    if pubkey65[0] != 0x04 {
        return false;
    }
    let qx = bytes32_to_u256(&pubkey65[1..33]);
    let qy = bytes32_to_u256(&pubkey65[33..65]);
    if !is_on_p256_curve(&qx, &qy) {
        return false;
    }

    let Some((r, s)) = parse_der_ecdsa_sig(der_sig) else {
        return false;
    };
    if r == ZERO || ge256(&r, &N) || s == ZERO || ge256(&s, &N) {
        return false;
    }

    let digest = sha256::digest(msg);
    let mut z = bytes32_to_u256(&digest);
    if ge256(&z, &N) {
        z = sub256(&z, &N).0;
    }

    let s_m = fn_to_mont(&s);
    let w_m = fn_inv(&s_m);
    let u1 = fn_from_mont(&fn_mul(&fn_to_mont(&z), &w_m));
    let u2 = fn_from_mont(&fn_mul(&fn_to_mont(&r), &w_m));

    let g = JacPoint::from_affine_raw(&GX, &GY);
    let q = JacPoint::from_affine_raw(&qx, &qy);
    let pt = mul_add(&u1, &g, &u2, &q);
    if pt.is_infinity() {
        return false;
    }

    let z_inv = fp_inv(&pt.z);
    let z_inv2 = fp_sq(&z_inv);
    let x_aff = fp_from_mont(&fp_mul(&pt.x, &z_inv2));
    let x_mod_n = if ge256(&x_aff, &N) {
        sub256(&x_aff, &N).0
    } else {
        x_aff
    };

    x_mod_n == r
}

fn hex_to_vec(hex: &str, out: &mut [u8]) {
    let b = hex.as_bytes();
    for i in 0..out.len() {
        let hi = match b[2 * i] {
            b'0'..=b'9' => b[2 * i] - b'0',
            b'a'..=b'f' => b[2 * i] - b'a' + 10,
            _ => 0,
        };
        let lo = match b[2 * i + 1] {
            b'0'..=b'9' => b[2 * i + 1] - b'0',
            b'a'..=b'f' => b[2 * i + 1] - b'a' + 10,
            _ => 0,
        };
        out[i] = (hi << 4) | lo;
    }
}

/// Boot-time NIST P-256 ECDSA-SHA256 verification, tamper-rejection, and ECDHE commutativity self-test.
pub fn self_test() -> bool {
    const PUB65_HEX: &str = "0460fed4ba255a9d31c961eb74c6356d68c049b8923b61fa6ce669622e60f29fb6\
        7903fe1008b8bc99a41ae9e95628bc64f2f1b20c2d7e9f5177a3c294d4462299";
    const DER_SIG_HEX: &str = "3045022100efd48b2aacb6a8fd1140dd9cd45e81d69d2c877b56aaf991c34d0ea84eaf3716\
        022014f3ef1bec7d5e6972d7c4de7563c4122aa24e364db7792e411f285275b9dff2";

    let mut pub65 = [0u8; 65];
    hex_to_vec(PUB65_HEX, &mut pub65);
    let mut der_sig = [0u8; 71];
    hex_to_vec(DER_SIG_HEX, &mut der_sig);

    let msg = b"WMOS v31 WebPKI P-256 ECDSA-SHA256 self-test";
    let bad_msg = b"WMOS v31 WebPKI P-256 ECDSA-SHA256 tampered!";

    if !verify_ecdsa_sha256(&pub65, msg, &der_sig) || verify_ecdsa_sha256(&pub65, bad_msg, &der_sig)
    {
        return false;
    }

    // ECDHE commutativity & boundary validation: a*(b*G) == b*(a*G)
    let priv_a: [u8; 32] = [
        0xC9, 0xAF, 0xA9, 0xD8, 0x45, 0xBA, 0x75, 0x16, 0x6B, 0x5C, 0x21, 0x57, 0x67, 0xB1, 0xD6,
        0x93, 0x4E, 0x50, 0xC3, 0xDB, 0x36, 0xE8, 0x9B, 0x12, 0x7B, 0x8A, 0x62, 0x2B, 0x12, 0x0F,
        0x67, 0x21,
    ];
    let priv_b: [u8; 32] = [
        0x51, 0x9B, 0x42, 0x3D, 0x71, 0x5F, 0x8B, 0x58, 0x1F, 0x4F, 0xA8, 0xEE, 0x59, 0xF4, 0x77,
        0x1A, 0x5B, 0x44, 0xC8, 0x13, 0x0B, 0x4E, 0x3E, 0xAC, 0xCA, 0x54, 0xA5, 0x6D, 0xDA, 0x72,
        0xB4, 0x64,
    ];
    let (Some(pub_a), Some(pub_b)) = (ecdh_public_key(&priv_a), ecdh_public_key(&priv_b)) else {
        return false;
    };
    let (Some(s_ab), Some(s_ba)) = (
        ecdh_shared_secret(&priv_a, &pub_b),
        ecdh_shared_secret(&priv_b, &pub_a),
    ) else {
        return false;
    };
    if s_ab != s_ba || s_ab == [0u8; 32] {
        return false;
    }
    const EXPECTED_SHARED_HEX: &str =
        "874cc88baf56772eba61b4ccb240ed93d96f2345b346d0e7f9d58a3a555535d0";
    let mut expected_shared = [0u8; 32];
    hex_to_vec(EXPECTED_SHARED_HEX, &mut expected_shared);
    if pub_a != pub65 || s_ab != expected_shared {
        return false;
    }

    // Reject zero/out-of-range scalars, compressed prefix, and off-curve points
    let zero_scalar = [0u8; 32];
    let n_scalar = u256_to_bytes32(&N);
    let mut bad_prefix = pub_b;
    bad_prefix[0] = 0x02;
    let mut off_curve = pub_b;
    off_curve[64] ^= 0x01;

    ecdh_public_key(&zero_scalar).is_none()
        && ecdh_public_key(&n_scalar).is_none()
        && ecdh_shared_secret(&priv_a, &bad_prefix).is_none()
        && ecdh_shared_secret(&priv_a, &off_curve).is_none()
}
