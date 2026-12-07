//! Pure-Rust `#![no_std]` RFC 8032 Ed25519 digital signature engine (sign, public_key, verify).
//!
//! Uses 5-limb radix-2^51 field arithmetic over GF(2^255 - 19) with `u128` intermediates
//! and extended twisted Edwards coordinates `(X, Y, Z, T)` — zero floating point, zero deps.

use alloc::string::String;

use crate::crypto::sha512::Sha512;

const MASK51: u64 = (1u64 << 51) - 1;

/// Field element in GF(2^255 - 19) represented in 5 limbs of 51 bits each.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Fe([u64; 5]);

impl Fe {
    const ZERO: Self = Self([0, 0, 0, 0, 0]);
    const ONE: Self = Self([1, 0, 0, 0, 0]);

    #[inline]
    fn reduce(mut h: [u64; 5]) -> Self {
        for _ in 0..2 {
            let c0 = h[0] >> 51;
            h[0] &= MASK51;
            h[1] += c0;
            let c1 = h[1] >> 51;
            h[1] &= MASK51;
            h[2] += c1;
            let c2 = h[2] >> 51;
            h[2] &= MASK51;
            h[3] += c2;
            let c3 = h[3] >> 51;
            h[3] &= MASK51;
            h[4] += c3;
            let c4 = h[4] >> 51;
            h[4] &= MASK51;
            h[0] += c4 * 19;
        }
        Self(h)
    }

    fn from_bytes(b: &[u8; 32]) -> Self {
        let l0 = u64::from_le_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]]);
        let l1 = u64::from_le_bytes([b[6], b[7], b[8], b[9], b[10], b[11], b[12], b[13]]);
        let l2 = u64::from_le_bytes([b[12], b[13], b[14], b[15], b[16], b[17], b[18], b[19]]);
        let l3 = u64::from_le_bytes([b[19], b[20], b[21], b[22], b[23], b[24], b[25], b[26]]);
        let l4 = u64::from_le_bytes([b[24], b[25], b[26], b[27], b[28], b[29], b[30], b[31]]);

        Self::reduce([
            l0 & MASK51,
            (l1 >> 3) & MASK51,
            (l2 >> 6) & MASK51,
            (l3 >> 1) & MASK51,
            (l4 >> 12) & MASK51,
        ])
    }

    fn to_bytes(self) -> [u8; 32] {
        let mut h = Self::reduce(self.0).0;

        // Canonical reduction mod p = 2^255 - 19: compute q = (h + 19) >> 255
        let mut q = (h[0] + 19) >> 51;
        q = (h[1] + q) >> 51;
        q = (h[2] + q) >> 51;
        q = (h[3] + q) >> 51;
        q = (h[4] + q) >> 51;

        h[0] += 19 * q;
        let c0 = h[0] >> 51;
        h[0] &= MASK51;
        h[1] += c0;
        let c1 = h[1] >> 51;
        h[1] &= MASK51;
        h[2] += c1;
        let c2 = h[2] >> 51;
        h[2] &= MASK51;
        h[3] += c2;
        let c3 = h[3] >> 51;
        h[3] &= MASK51;
        h[4] += c3;
        h[4] &= MASK51;

        let mut out = [0u8; 32];
        let w0 = h[0] | (h[1] << 51);
        let w1 = (h[1] >> 13) | (h[2] << 38);
        let w2 = (h[2] >> 26) | (h[3] << 25);
        let w3 = (h[3] >> 39) | (h[4] << 12);
        out[0..8].copy_from_slice(&w0.to_le_bytes());
        out[8..16].copy_from_slice(&w1.to_le_bytes());
        out[16..24].copy_from_slice(&w2.to_le_bytes());
        out[24..32].copy_from_slice(&w3.to_le_bytes());
        out
    }

    #[inline]
    fn add(self, rhs: Self) -> Self {
        Self::reduce([
            self.0[0] + rhs.0[0],
            self.0[1] + rhs.0[1],
            self.0[2] + rhs.0[2],
            self.0[3] + rhs.0[3],
            self.0[4] + rhs.0[4],
        ])
    }

    #[inline]
    fn sub(self, rhs: Self) -> Self {
        let a = Self::reduce(self.0).0;
        let b = Self::reduce(rhs.0).0;
        // Add 2p before subtracting reduced b so every limb remains positive
        const TWO_P0: u64 = 0xFFFF_FFFF_FFFD_A;
        const TWO_PN: u64 = 0xFFFF_FFFF_FFFF_E;
        Self::reduce([
            a[0] + TWO_P0 - b[0],
            a[1] + TWO_PN - b[1],
            a[2] + TWO_PN - b[2],
            a[3] + TWO_PN - b[3],
            a[4] + TWO_PN - b[4],
        ])
    }

    #[inline]
    fn neg(self) -> Self {
        Self::ZERO.sub(self)
    }

    fn mul(self, rhs: Self) -> Self {
        let a = Self::reduce(self.0).0;
        let b = Self::reduce(rhs.0).0;
        let a0 = a[0] as u128;
        let a1 = a[1] as u128;
        let a2 = a[2] as u128;
        let a3 = a[3] as u128;
        let a4 = a[4] as u128;

        let b0 = b[0] as u128;
        let b1 = b[1] as u128;
        let b2 = b[2] as u128;
        let b3 = b[3] as u128;
        let b4 = b[4] as u128;

        let b1_19 = b1 * 19;
        let b2_19 = b2 * 19;
        let b3_19 = b3 * 19;
        let b4_19 = b4 * 19;

        let mut c0 = a0 * b0 + a1 * b4_19 + a2 * b3_19 + a3 * b2_19 + a4 * b1_19;
        let mut c1 = a0 * b1 + a1 * b0 + a2 * b4_19 + a3 * b3_19 + a4 * b2_19;
        let mut c2 = a0 * b2 + a1 * b1 + a2 * b0 + a3 * b4_19 + a4 * b3_19;
        let mut c3 = a0 * b3 + a1 * b2 + a2 * b1 + a3 * b0 + a4 * b4_19;
        let mut c4 = a0 * b4 + a1 * b3 + a2 * b2 + a3 * b1 + a4 * b0;

        let carry = c0 >> 51;
        c0 &= MASK51 as u128;
        c1 += carry;
        let carry = c1 >> 51;
        c1 &= MASK51 as u128;
        c2 += carry;
        let carry = c2 >> 51;
        c2 &= MASK51 as u128;
        c3 += carry;
        let carry = c3 >> 51;
        c3 &= MASK51 as u128;
        c4 += carry;
        let carry = c4 >> 51;
        c4 &= MASK51 as u128;
        c0 += carry * 19;

        let carry = c0 >> 51;
        c0 &= MASK51 as u128;
        c1 += carry;

        Self::reduce([c0 as u64, c1 as u64, c2 as u64, c3 as u64, c4 as u64])
    }

    #[inline]
    fn sq(self) -> Self {
        self.mul(self)
    }

    fn pow_p_minus_2(self) -> Self {
        // p - 2 = 2^255 - 21 = 0x7fff...ffeb
        let mut res = Self::ONE;
        let mut base = self;
        // bits 0..5: 0x0b = 01011 (for 2^255 - 21: low byte is 0xEB = 1110_1011)
        for bit in 0..255usize {
            let set = match bit {
                2 | 4 => false,
                _ => true,
            };
            if set {
                res = res.mul(base);
            }
            base = base.sq();
        }
        res
    }

    fn pow_22523(self) -> Self {
        // (p - 5) / 8 = 2^252 - 3 = 0x0fff...fffd (bit 1 is 0, bits 0 and 2..251 are 1)
        let mut res = Self::ONE;
        let mut base = self;
        for bit in 0..252usize {
            if bit != 1 {
                res = res.mul(base);
            }
            base = base.sq();
        }
        res
    }

    #[inline]
    fn is_negative(self) -> bool {
        (self.to_bytes()[0] & 1) != 0
    }

    #[inline]
    fn is_zero(self) -> bool {
        self.to_bytes() == [0u8; 32]
    }
}

const D_BYTES: [u8; 32] = [
    0xa3, 0x78, 0x59, 0x13, 0xca, 0x4d, 0xeb, 0x75,
    0xab, 0xd8, 0x41, 0x41, 0x4d, 0x0a, 0x70, 0x00,
    0x98, 0xe8, 0x79, 0x77, 0x79, 0x40, 0xc7, 0x8c,
    0x73, 0xfe, 0x6f, 0x2b, 0xee, 0x6c, 0x03, 0x52,
];

const SQRT_M1_BYTES: [u8; 32] = [
    0xb0, 0xa0, 0x0e, 0x4a, 0x27, 0x1b, 0xee, 0xc4,
    0x78, 0xe4, 0x2f, 0xad, 0x06, 0x18, 0x43, 0x2f,
    0xa7, 0xd7, 0xfb, 0x3d, 0x99, 0x00, 0x4d, 0x2b,
    0x0b, 0xdf, 0xc1, 0x4f, 0x80, 0x24, 0x83, 0x2b,
];

const BX_BYTES: [u8; 32] = [
    0x1a, 0xd5, 0x25, 0x8f, 0x60, 0x2d, 0x56, 0xc9,
    0xb2, 0xa7, 0x25, 0x95, 0x60, 0xc7, 0x2c, 0x69,
    0x5c, 0xdc, 0xd6, 0xfd, 0x31, 0xe2, 0xa4, 0xc0,
    0xfe, 0x53, 0x6e, 0xcd, 0xd3, 0x36, 0x69, 0x21,
];

const BY_BYTES: [u8; 32] = [
    0x58, 0x66, 0x66, 0x66, 0x66, 0x66, 0x66, 0x66,
    0x66, 0x66, 0x66, 0x66, 0x66, 0x66, 0x66, 0x66,
    0x66, 0x66, 0x66, 0x66, 0x66, 0x66, 0x66, 0x66,
    0x66, 0x66, 0x66, 0x66, 0x66, 0x66, 0x66, 0x66,
];

/// Extended twisted Edwards point `(X, Y, Z, T)` with `x = X/Z`, `y = Y/Z`, `xy = T/Z`.
#[derive(Clone, Copy)]
struct ExtPoint {
    x: Fe,
    y: Fe,
    z: Fe,
    t: Fe,
}

impl ExtPoint {
    const IDENTITY: Self = Self {
        x: Fe::ZERO,
        y: Fe::ONE,
        z: Fe::ONE,
        t: Fe::ZERO,
    };

    fn basepoint() -> Self {
        let x = Fe::from_bytes(&BX_BYTES);
        let y = Fe::from_bytes(&BY_BYTES);
        Self {
            x,
            y,
            z: Fe::ONE,
            t: x.mul(y),
        }
    }

    /// Complete unified twisted Edwards addition (RFC 8032 §5.1.4; valid for doubling & identity).
    fn add(self, other: Self) -> Self {
        let d = Fe::from_bytes(&D_BYTES);
        let d2 = d.add(d);

        let a = self.y.sub(self.x).mul(other.y.sub(other.x));
        let b = self.y.add(self.x).mul(other.y.add(other.x));
        let c = self.t.mul(d2).mul(other.t);
        let dd = self.z.mul(other.z);
        let dd = dd.add(dd);

        let e = b.sub(a);
        let f = dd.sub(c);
        let g = dd.add(c);
        let h = b.add(a);

        Self {
            x: e.mul(f),
            y: g.mul(h),
            t: e.mul(h),
            z: f.mul(g),
        }
    }

    fn scalar_mul(self, scalar: &[u8; 32]) -> Self {
        let mut acc = Self::IDENTITY;
        let mut addend = self;
        for byte in scalar.iter() {
            for bit in 0..8 {
                if ((byte >> bit) & 1) != 0 {
                    acc = acc.add(addend);
                }
                addend = addend.add(addend);
            }
        }
        acc
    }

    fn compress(self) -> [u8; 32] {
        let z_inv = self.z.pow_p_minus_2();
        let x = self.x.mul(z_inv);
        let y = self.y.mul(z_inv);
        let mut out = y.to_bytes();
        if x.is_negative() {
            out[31] |= 0x80;
        }
        out
    }

    fn decompress(bytes: &[u8; 32]) -> Option<Self> {
        let sign = (bytes[31] >> 7) != 0;
        let mut y_bytes = *bytes;
        y_bytes[31] &= 0x7F;

        // Reject non-canonical y >= p = 2^255 - 19
        const P_LE: [u8; 32] = [
            0xed, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff,
            0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff,
            0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff,
            0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x7f,
        ];
        if !lt_le_32(&y_bytes, &P_LE) {
            return None;
        }

        let y = Fe::from_bytes(&y_bytes);
        let y2 = y.sq();
        let d = Fe::from_bytes(&D_BYTES);
        let u = y2.sub(Fe::ONE);
        let v = d.mul(y2).add(Fe::ONE);

        // RFC 8032 §5.1.3: x = u * v^3 * (u * v^7)^((p - 5) / 8)
        let v3 = v.sq().mul(v);
        let v7 = v3.sq().mul(v);
        let uv7 = u.mul(v7);
        let mut x = u.mul(v3).mul(uv7.pow_22523());

        let vx2 = v.mul(x.sq());
        if vx2.to_bytes() != u.to_bytes() {
            if vx2.to_bytes() == u.neg().to_bytes() {
                x = x.mul(Fe::from_bytes(&SQRT_M1_BYTES));
            } else {
                return None;
            }
        }
        if x.is_zero() && sign {
            return None;
        }
        if x.is_negative() != sign {
            x = x.neg();
        }
        Some(Self {
            x,
            y,
            z: Fe::ONE,
            t: x.mul(y),
        })
    }

    fn eq_point(self, other: Self) -> bool {
        self.x.mul(other.z).to_bytes() == other.x.mul(self.z).to_bytes()
            && self.y.mul(other.z).to_bytes() == other.y.mul(self.z).to_bytes()
    }
}

/// Group order `L = 2^252 + 27742317777372353535851937790883648493` in little-endian bytes.
const L_BYTES: [u8; 32] = [
    0xed, 0xd3, 0xf5, 0x5c, 0x1a, 0x63, 0x12, 0x58,
    0xd6, 0x9c, 0xf7, 0xa2, 0xde, 0xf9, 0xde, 0x14,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x10,
];

const L_WORDS: [u64; 4] = [
    0x5812_631a_5cf5_d3ed,
    0x14de_f9de_a2f7_9cd6,
    0x0000_0000_0000_0000,
    0x1000_0000_0000_0000,
];

fn lt_le_32(a: &[u8; 32], b: &[u8; 32]) -> bool {
    for i in (0..32).rev() {
        if a[i] != b[i] {
            return a[i] < b[i];
        }
    }
    false
}

/// Reduces a 576-bit little-endian integer `[u64; 9]` modulo `L` into 32 canonical LE bytes.
fn reduce_576_mod_l(mut n: [u64; 9]) -> [u8; 32] {
    // Shift L up to bit offset `shift` (from 323 down to 0) and subtract whenever n >= (L << shift).
    for shift in (0..=323usize).rev() {
        let word_off = shift / 64;
        let bit_off = shift % 64;

        let mut shifted = [0u64; 9];
        for i in 0..4 {
            let idx = word_off + i;
            if idx < 9 {
                shifted[idx] |= L_WORDS[i] << bit_off;
            }
            if bit_off > 0 && idx + 1 < 9 {
                shifted[idx + 1] |= L_WORDS[i] >> (64 - bit_off);
            }
        }

        // Compare n >= shifted
        let mut ge = true;
        for i in (0..9).rev() {
            if n[i] != shifted[i] {
                ge = n[i] > shifted[i];
                break;
            }
        }
        if ge {
            let mut borrow = 0u128;
            for i in 0..9 {
                let lhs = n[i] as u128;
                let rhs = (shifted[i] as u128) + borrow;
                if lhs >= rhs {
                    n[i] = (lhs - rhs) as u64;
                    borrow = 0;
                } else {
                    n[i] = ((1u128 << 64) + lhs - rhs) as u64;
                    borrow = 1;
                }
            }
        }
    }

    let mut out = [0u8; 32];
    for i in 0..4 {
        out[i * 8..(i + 1) * 8].copy_from_slice(&n[i].to_le_bytes());
    }
    out
}

fn reduce_64_mod_l(x: &[u8; 64]) -> [u8; 32] {
    let mut n = [0u64; 9];
    for i in 0..8 {
        let o = i * 8;
        n[i] = u64::from_le_bytes([
            x[o],
            x[o + 1],
            x[o + 2],
            x[o + 3],
            x[o + 4],
            x[o + 5],
            x[o + 6],
            x[o + 7],
        ]);
    }
    reduce_576_mod_l(n)
}

fn mul_add_mod_l(a: &[u8; 32], b: &[u8; 32], c: &[u8; 32]) -> [u8; 32] {
    let mut aw = [0u64; 4];
    let mut bw = [0u64; 4];
    let mut cw = [0u64; 4];
    for i in 0..4 {
        let o = i * 8;
        aw[i] = u64::from_le_bytes([
            a[o], a[o + 1], a[o + 2], a[o + 3], a[o + 4], a[o + 5], a[o + 6], a[o + 7],
        ]);
        bw[i] = u64::from_le_bytes([
            b[o], b[o + 1], b[o + 2], b[o + 3], b[o + 4], b[o + 5], b[o + 6], b[o + 7],
        ]);
        cw[i] = u64::from_le_bytes([
            c[o], c[o + 1], c[o + 2], c[o + 3], c[o + 4], c[o + 5], c[o + 6], c[o + 7],
        ]);
    }

    let mut acc = [0u64; 9];
    for i in 0..4 {
        let mut carry = 0u128;
        for j in 0..4 {
            let prod = (aw[i] as u128) * (bw[j] as u128) + (acc[i + j] as u128) + carry;
            acc[i + j] = prod as u64;
            carry = prod >> 64;
        }
        let mut k = i + 4;
        while carry > 0 && k < 9 {
            let s = (acc[k] as u128) + carry;
            acc[k] = s as u64;
            carry = s >> 64;
            k += 1;
        }
    }

    // Add c
    let mut carry = 0u128;
    for i in 0..4 {
        let s = (acc[i] as u128) + (cw[i] as u128) + carry;
        acc[i] = s as u64;
        carry = s >> 64;
    }
    let mut k = 4;
    while carry > 0 && k < 9 {
        let s = (acc[k] as u128) + carry;
        acc[k] = s as u64;
        carry = s >> 64;
        k += 1;
    }

    reduce_576_mod_l(acc)
}

fn clamp_scalar(mut s: [u8; 32]) -> [u8; 32] {
    s[0] &= 248;
    s[31] &= 127;
    s[31] |= 64;
    s
}

/// Derives the 32-byte Ed25519 public key from a 32-byte private seed (RFC 8032 §5.1.5).
pub fn public_key(seed: &[u8; 32]) -> [u8; 32] {
    let mut h = Sha512::new();
    h.update(seed);
    let digest = h.finalize();
    let mut s = [0u8; 32];
    s.copy_from_slice(&digest[0..32]);
    let clamped = clamp_scalar(s);
    ExtPoint::basepoint().scalar_mul(&clamped).compress()
}

/// Produces a deterministic 64-byte RFC 8032 Ed25519 signature over `msg` using `seed`.
pub fn sign(seed: &[u8; 32], msg: &[u8]) -> [u8; 64] {
    let mut h = Sha512::new();
    h.update(seed);
    let digest = h.finalize();

    let mut s_raw = [0u8; 32];
    s_raw.copy_from_slice(&digest[0..32]);
    let s = clamp_scalar(s_raw);
    let prefix = &digest[32..64];
    let pk = ExtPoint::basepoint().scalar_mul(&s).compress();

    let mut hr = Sha512::new();
    hr.update(prefix);
    hr.update(msg);
    let r = reduce_64_mod_l(&hr.finalize());
    let r_enc = ExtPoint::basepoint().scalar_mul(&r).compress();

    let mut hk = Sha512::new();
    hk.update(&r_enc);
    hk.update(&pk);
    hk.update(msg);
    let k = reduce_64_mod_l(&hk.finalize());

    let s_sig = mul_add_mod_l(&k, &s, &r);

    let mut sig = [0u8; 64];
    sig[0..32].copy_from_slice(&r_enc);
    sig[32..64].copy_from_slice(&s_sig);
    sig
}

/// Verifies a 64-byte RFC 8032 Ed25519 signature over `msg` against 32-byte `pubkey`.
pub fn verify(pubkey: &[u8; 32], msg: &[u8], sig: &[u8; 64]) -> bool {
    let mut r_bytes = [0u8; 32];
    let mut s_bytes = [0u8; 32];
    r_bytes.copy_from_slice(&sig[0..32]);
    s_bytes.copy_from_slice(&sig[32..64]);

    // RFC 8032 §5.1.7: S MUST be strictly less than L
    if !lt_le_32(&s_bytes, &L_BYTES) {
        return false;
    }

    let Some(a_pt) = ExtPoint::decompress(pubkey) else {
        return false;
    };
    let Some(r_pt) = ExtPoint::decompress(&r_bytes) else {
        return false;
    };

    let mut hk = Sha512::new();
    hk.update(&r_bytes);
    hk.update(pubkey);
    hk.update(msg);
    let k = reduce_64_mod_l(&hk.finalize());

    let lhs = ExtPoint::basepoint().scalar_mul(&s_bytes);
    let rhs = r_pt.add(a_pt.scalar_mul(&k));
    lhs.eq_point(rhs)
}

pub fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0F) as usize] as char);
    }
    out
}

pub fn parse_hex<const N: usize>(s: &str) -> Option<[u8; N]> {
    let trimmed = s.trim();
    if trimmed.len() != N * 2 {
        return None;
    }
    let bytes = trimmed.as_bytes();
    let mut out = [0u8; N];
    for i in 0..N {
        let hi = hex_nibble(bytes[i * 2])?;
        let lo = hex_nibble(bytes[i * 2 + 1])?;
        out[i] = (hi << 4) | lo;
    }
    Some(out)
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Runs official RFC 8032 §7.1 Ed25519 test vectors (TV1 empty message, TV2 0x72, + tamper rejection).
pub fn self_test() -> bool {
    // RFC 8032 §7.1 TEST 1 (empty message)
    let Some(sk1) = parse_hex::<32>(
        "9d61b19deffd5a60ba844af492ec2cc44449c5697b326919703bac031cae7f60",
    ) else {
        return false;
    };
    let Some(pk1_exp) = parse_hex::<32>(
        "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a",
    ) else {
        return false;
    };
    let Some(sig1_exp) = parse_hex::<64>(
        "e5564300c360ac729086e2cc806e828a84877f1eb8e5d974d873e06522490155\
         5fb8821590a33bacc61e39701cf9b46bd25bf5f0595bbe24655141438e7a100b",
    ) else {
        return false;
    };

    let pk1 = public_key(&sk1);
    if pk1 != pk1_exp {
        return false;
    }
    let sig1 = sign(&sk1, b"");
    if sig1 != sig1_exp {
        return false;
    }
    if !verify(&pk1, b"", &sig1) {
        return false;
    }
    // Tampered message & tampered signature must fail
    if verify(&pk1, b"x", &sig1) {
        return false;
    }
    let mut bad_sig = sig1;
    bad_sig[0] ^= 0x01;
    if verify(&pk1, b"", &bad_sig) {
        return false;
    }

    // RFC 8032 §7.1 TEST 2 (1-byte message 0x72)
    let Some(sk2) = parse_hex::<32>(
        "4ccd089b28ff96da9db6c346ec114e0f5b8a319f35aba624da8cf6ed4fb8a6fb",
    ) else {
        return false;
    };
    let Some(pk2_exp) = parse_hex::<32>(
        "3d4017c3e843895a92b70aa74d1b7ebc9c982ccf2ec4968cc0cd55f12af4660c",
    ) else {
        return false;
    };
    let Some(sig2_exp) = parse_hex::<64>(
        "92a009a9f0d4cab8720e820b5f642540a2b27b5416503f8fb3762223ebdb69da\
         085ac1e43e15996e458f3613d0f11d8c387b2eaeb4302aeeb00d291612bb0c00",
    ) else {
        return false;
    };

    let pk2 = public_key(&sk2);
    if pk2 != pk2_exp {
        return false;
    }
    let sig2 = sign(&sk2, &[0x72]);
    if sig2 != sig2_exp {
        return false;
    }
    verify(&pk2, &[0x72], &sig2)
}
