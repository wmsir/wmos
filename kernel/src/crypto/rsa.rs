//! Pure-Rust `#![no_std]` RSA-2048/4096 public-key signature verification
//! supporting RFC 8017 RSASSA-PKCS1-v1_5 (SHA-256) and RSASSA-PSS (SHA-256 / MGF1-SHA256).
//!
//! Uses 64-bit limb CIOS Montgomery multiplication (zero floating-point instructions).

use alloc::vec;
use alloc::vec::Vec;

use crate::crypto::hmac::ct_eq;
use crate::crypto::sha256::{self, Sha256};

/// Maximum supported RSA modulus length in bytes (4096 bits = 512 bytes).
const MAX_MODULUS_BYTES: usize = 512;
/// Minimum accepted RSA modulus length in bytes (1024 bits = 128 bytes).
const MIN_MODULUS_BYTES: usize = 128;

/// RFC 8017 §9.2 ASN.1 DER DigestInfo prefix for SHA-256.
const DIGEST_INFO_SHA256: [u8; 19] = [
    0x30, 0x31, 0x30, 0x0d, 0x06, 0x09, 0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x02, 0x01,
    0x05, 0x00, 0x04, 0x20,
];

fn strip_leading_zeros(bytes: &[u8]) -> &[u8] {
    let mut i = 0usize;
    while i < bytes.len() && bytes[i] == 0 {
        i += 1;
    }
    &bytes[i..]
}

fn be_to_limbs(bytes: &[u8], k: usize) -> Vec<u64> {
    let mut limbs = vec![0u64; k];
    let len = bytes.len();
    for (idx, &b) in bytes.iter().enumerate() {
        let rev = len - 1 - idx;
        let limb_idx = rev / 8;
        let shift = (rev % 8) * 8;
        if limb_idx < k {
            limbs[limb_idx] |= (b as u64) << shift;
        }
    }
    limbs
}

fn limbs_to_be(limbs: &[u64], out_len: usize) -> Vec<u8> {
    let mut out = vec![0u8; out_len];
    for i in 0..out_len {
        let rev = out_len - 1 - i;
        let limb_idx = rev / 8;
        let shift = (rev % 8) * 8;
        let v = if limb_idx < limbs.len() {
            limbs[limb_idx]
        } else {
            0
        };
        out[i] = ((v >> shift) & 0xFF) as u8;
    }
    out
}

fn ge_limbs(a: &[u64], b: &[u64]) -> bool {
    for i in (0..a.len()).rev() {
        if a[i] != b[i] {
            return a[i] > b[i];
        }
    }
    true
}

fn sub_limbs_in_place(a: &mut [u64], b: &[u64]) {
    let mut borrow: u128 = 0;
    for i in 0..a.len() {
        let ai = a[i] as u128;
        let bi = (b[i] as u128) + borrow;
        if ai >= bi {
            a[i] = (ai - bi) as u64;
            borrow = 0;
        } else {
            a[i] = ((1u128 << 64) + ai - bi) as u64;
            borrow = 1;
        }
    }
}

fn double_mod(a: &mut [u64], n: &[u64]) {
    let mut carry = 0u64;
    for x in a.iter_mut() {
        let next = *x >> 63;
        *x = (*x << 1) | carry;
        carry = next;
    }
    if carry != 0 || ge_limbs(a, n) {
        sub_limbs_in_place(a, n);
    }
}

/// Computes `-n0^{-1} mod 2^64` for odd `n0` using 6-step Newton-Raphson iteration.
fn mont_n0_inv(n0: u64) -> u64 {
    let mut inv = 1u64;
    for _ in 0..6 {
        inv = inv.wrapping_mul(2u64.wrapping_sub(n0.wrapping_mul(inv)));
    }
    inv.wrapping_neg()
}

/// CIOS Montgomery multiplication: computes `a * b * R^{-1} mod n` where `R = 2^(64*k)`.
fn mont_mul(a: &[u64], b: &[u64], n: &[u64], n0_inv: u64) -> Vec<u64> {
    let k = n.len();
    let mut t = vec![0u64; k + 2];

    for &ai_u64 in a.iter().take(k) {
        let ai = ai_u64 as u128;
        let mut c: u128 = 0;
        for j in 0..k {
            let sum = (t[j] as u128) + ai * (b[j] as u128) + c;
            t[j] = sum as u64;
            c = sum >> 64;
        }
        let sum = (t[k] as u128) + c;
        t[k] = sum as u64;
        t[k + 1] = (sum >> 64) as u64;

        let m = t[0].wrapping_mul(n0_inv) as u128;
        let mut c2: u128 = ((t[0] as u128) + m * (n[0] as u128)) >> 64;
        for j in 1..k {
            let sum2 = (t[j] as u128) + m * (n[j] as u128) + c2;
            t[j - 1] = sum2 as u64;
            c2 = sum2 >> 64;
        }
        let sum2 = (t[k] as u128) + c2;
        t[k - 1] = sum2 as u64;
        t[k] = t[k + 1] + ((sum2 >> 64) as u64);
        t[k + 1] = 0;
    }

    if t[k] != 0 || ge_limbs(&t[..k], n) {
        sub_limbs_in_place(&mut t[..k], n);
    }
    t.truncate(k);
    t
}

/// Computes `base^exp mod modulus` returning a big-endian byte vector of exact length `modulus.len()`.
pub fn modpow_be(base_be: &[u8], exp_be: &[u8], mod_be: &[u8]) -> Option<Vec<u8>> {
    let n_bytes = strip_leading_zeros(mod_be);
    let e_bytes = strip_leading_zeros(exp_be);
    if n_bytes.len() < MIN_MODULUS_BYTES || n_bytes.len() > MAX_MODULUS_BYTES || e_bytes.is_empty() {
        return None;
    }
    // RSA modulus must be odd and >= 3
    if (n_bytes[n_bytes.len() - 1] & 1) == 0 {
        return None;
    }

    let k = (n_bytes.len() + 7) / 8;
    let n = be_to_limbs(n_bytes, k);

    let b_trimmed = strip_leading_zeros(base_be);
    if b_trimmed.len() > n_bytes.len() {
        return None;
    }
    let base = be_to_limbs(b_trimmed, k);
    if ge_limbs(&base, &n) {
        return None;
    }

    let n0_inv = mont_n0_inv(n[0]);

    // Compute R mod N and R^2 mod N via repeated modular doubling
    let mut r_mod_n = vec![0u64; k];
    r_mod_n[0] = 1;
    for _ in 0..(64 * k) {
        double_mod(&mut r_mod_n, &n);
    }
    let mut r2_mod_n = r_mod_n.clone();
    for _ in 0..(64 * k) {
        double_mod(&mut r2_mod_n, &n);
    }

    let base_m = mont_mul(&base, &r2_mod_n, &n, n0_inv);
    let mut acc_m = r_mod_n;

    for &eb in e_bytes {
        for bit in (0..8).rev() {
            acc_m = mont_mul(&acc_m, &acc_m, &n, n0_inv);
            if ((eb >> bit) & 1) != 0 {
                acc_m = mont_mul(&acc_m, &base_m, &n, n0_inv);
            }
        }
    }

    let mut one = vec![0u64; k];
    one[0] = 1;
    let res = mont_mul(&acc_m, &one, &n, n0_inv);
    Some(limbs_to_be(&res, n_bytes.len()))
}

fn mgf1_sha256(seed: &[u8], out_len: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(out_len + 32);
    let mut counter: u32 = 0;
    while out.len() < out_len {
        let mut h = Sha256::new();
        h.update(seed);
        h.update(&counter.to_be_bytes());
        out.extend_from_slice(&h.finalize());
        counter = counter.wrapping_add(1);
    }
    out.truncate(out_len);
    out
}

/// Verifies an RFC 8017 RSASSA-PKCS1-v1_5 SHA-256 signature (`sha256WithRSAEncryption`).
pub fn verify_pkcs1v15_sha256(n_be: &[u8], e_be: &[u8], msg: &[u8], sig: &[u8]) -> bool {
    let n_bytes = strip_leading_zeros(n_be);
    let k = n_bytes.len();
    if k < MIN_MODULUS_BYTES || k > MAX_MODULUS_BYTES || sig.len() != k {
        return false;
    }
    let Some(em) = modpow_be(sig, e_be, n_bytes) else {
        return false;
    };
    let t_len = DIGEST_INFO_SHA256.len() + 32;
    if k < t_len + 11 || em.len() != k {
        return false;
    }
    if em[0] != 0x00 || em[1] != 0x01 {
        return false;
    }
    let sep_idx = k - t_len - 1;
    for &b in &em[2..sep_idx] {
        if b != 0xFF {
            return false;
        }
    }
    if em[sep_idx] != 0x00 {
        return false;
    }
    if &em[k - t_len..k - 32] != DIGEST_INFO_SHA256.as_slice() {
        return false;
    }
    let digest = sha256::digest(msg);
    ct_eq(&em[k - 32..k], &digest)
}

/// Verifies an RFC 8017 / RFC 8446 RSASSA-PSS SHA-256 signature (`rsa_pss_rsae_sha256`, MGF1-SHA256, saltLen=32).
pub fn verify_pss_sha256(n_be: &[u8], e_be: &[u8], msg: &[u8], sig: &[u8]) -> bool {
    let n_bytes = strip_leading_zeros(n_be);
    let k = n_bytes.len();
    if k < MIN_MODULUS_BYTES || k > MAX_MODULUS_BYTES || sig.len() != k {
        return false;
    }
    let mod_bits = (k - 1) * 8 + (8 - n_bytes[0].leading_zeros() as usize);
    if mod_bits < 1024 {
        return false;
    }
    let em_bits = mod_bits - 1;
    let em_len = (em_bits + 7) / 8;

    let Some(em_full) = modpow_be(sig, e_be, n_bytes) else {
        return false;
    };
    if em_full.len() != k || em_len > k {
        return false;
    }
    let lead = k - em_len;
    if em_full[..lead].iter().any(|&b| b != 0) {
        return false;
    }
    let em = &em_full[lead..];

    const H_LEN: usize = 32;
    const S_LEN: usize = 32;
    if em_len < H_LEN + S_LEN + 2 || em[em_len - 1] != 0xBC {
        return false;
    }

    let db_len = em_len - H_LEN - 1;
    let masked_db = &em[..db_len];
    let h = &em[db_len..db_len + H_LEN];

    let top_zero_bits = 8 * em_len - em_bits;
    if top_zero_bits > 0 {
        let mask = 0xFFu8.wrapping_shl((8 - top_zero_bits) as u32);
        if (masked_db[0] & mask) != 0 {
            return false;
        }
    }

    let db_mask = mgf1_sha256(h, db_len);
    let mut db = vec![0u8; db_len];
    for i in 0..db_len {
        db[i] = masked_db[i] ^ db_mask[i];
    }
    if top_zero_bits > 0 {
        db[0] &= 0xFFu8 >> top_zero_bits;
    }

    let ps_len = db_len - S_LEN - 1;
    if db[..ps_len].iter().any(|&b| b != 0) || db[ps_len] != 0x01 {
        return false;
    }
    let salt = &db[ps_len + 1..];

    let m_hash = sha256::digest(msg);
    let mut h_in = Sha256::new();
    h_in.update(&[0u8; 8]);
    h_in.update(&m_hash);
    h_in.update(salt);
    let h_prime = h_in.finalize();

    ct_eq(&h_prime, h)
}

fn hex_to_bytes(hex: &str) -> Vec<u8> {
    let b = hex.as_bytes();
    let mut out = Vec::with_capacity(b.len() / 2);
    let mut i = 0;
    while i + 1 < b.len() {
        let hi = match b[i] {
            b'0'..=b'9' => b[i] - b'0',
            b'a'..=b'f' => b[i] - b'a' + 10,
            b'A'..=b'F' => b[i] - b'A' + 10,
            _ => 0,
        };
        let lo = match b[i + 1] {
            b'0'..=b'9' => b[i + 1] - b'0',
            b'a'..=b'f' => b[i + 1] - b'a' + 10,
            b'A'..=b'F' => b[i + 1] - b'A' + 10,
            _ => 0,
        };
        out.push((hi << 4) | lo);
        i += 2;
    }
    out
}

/// Boot-time RSA-2048 PKCS#1 v1.5 + RSASSA-PSS-SHA256 verification and tamper-rejection self-test.
pub fn self_test() -> bool {
    const N_HEX: &str = "ad058064bdd9052f02f3ec54cdc20aba9e2401194c3407b18a0f6b2eb24c1df3\
        579837e864cf50127984979c40653d116ba7a91cc5f07a5d9e86d59440119313\
        d27277b0aa146a1a3daed1e61a2333a84fa25d38090046858a08334f5a145605\
        a95150f1aecc85af4906c889a8127a9da7cb357d3208d89e8f4493501587df48\
        c2cb46847539c950bf23132df2ae50b24b84b1c639d55a56ee690655b0c6f2e4\
        767ac1287b1150484a6b9ce66e6f01e3c46b1c0511098d93e256a5ea83685256\
        1048f243d64e5faba9f1b09c97aa5eaded74ec8e4b8255e745c41698bbe68ea5\
        262569179063d4c4d7d3ac02c212c0b7e9a1bd3812e2b5e34e636d05abe45b5d";
    const PKCS1_HEX: &str = "33e5f20fe37bc0a96add65183059852f4cb619d04ce9651d83feb28cb548baec\
        cffd9d0c857c7351aba20248e70898e2b9b9fe7ab1cbace238f628fb9358c0f5\
        d5043d2d1bc3e58045e36642ab4b726bc5658eb162710c6971c76752a5ae1630\
        bea706dd8dc42c303f08bdc2f5d8a13b5debf74597d83840a5c568ae4510cfbf\
        b7e2aa2d04fbbc9cb14918997ead05eea761d061927d490236409daf5cf6c3d0\
        7b98d4e54da04a5f3b92ae58b45ba453a5788149fb87f084178a15818ef3d9c9\
        f5089b9233eee84203b4e0a24370b8d843dfeac083e8636093a1e3b557f85c6f\
        91c159a379c69a4efb0b9537f1949e787677132c1fa4ca0cb6dc5566392b8475";
    const PSS_HEX: &str = "5249f54edea3f51e2b428dc081f5d1118cd20f1ea461721722310879e3289f85\
        290a645745361fb25d36f32a845474b5e448908c7ee32982af7758f980e5e1ef\
        7b351df38298964c3fdf6b975b35cfd0fbce97830e0c720add45f07ce9462094\
        9e1682eff75d0fb3a7e97b4fca15ca76fb50223fa3bcc317278666fd48773f92\
        3fe9c0def2da4f7571b68119ad5eeb0ad022393c03b813f6347c140f602aec03\
        c4b9bb13b3488affe94acbfb7f0ff8dbe02e7158c917a99423dd6fa42f9864a6\
        b36596d809079956c30e863c1c34be30325b5a2a969d83ebcc41525946899fe5\
        d159c713ded6519b2632437b6e6f766a5c00fa1f41d36a45cb104784c47072e7";

    let n = hex_to_bytes(N_HEX);
    let e = [0x01u8, 0x00, 0x01];
    let msg = b"WMOS v31 WebPKI RSA-2048 self-test";
    let bad_msg = b"WMOS v31 WebPKI RSA-2048 tampered!";
    let sig_pkcs1 = hex_to_bytes(PKCS1_HEX);
    let sig_pss = hex_to_bytes(PSS_HEX);

    verify_pkcs1v15_sha256(&n, &e, msg, &sig_pkcs1)
        && !verify_pkcs1v15_sha256(&n, &e, bad_msg, &sig_pkcs1)
        && verify_pss_sha256(&n, &e, msg, &sig_pss)
        && !verify_pss_sha256(&n, &e, bad_msg, &sig_pss)
}
