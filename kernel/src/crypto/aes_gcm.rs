//! NIST FIPS 197 AES-128 & NIST SP 800-38D AES-128-GCM Authenticated Encryption (AEAD).

use alloc::vec::Vec;

use crate::crypto::hmac::ct_eq;

const SBOX: [u8; 256] = [
    0x63, 0x7c, 0x77, 0x7b, 0xf2, 0x6b, 0x6f, 0xc5, 0x30, 0x01, 0x67, 0x2b, 0xfe, 0xd7, 0xab, 0x76,
    0xca, 0x82, 0xc9, 0x7d, 0xfa, 0x59, 0x47, 0xf0, 0xad, 0xd4, 0xa2, 0xaf, 0x9c, 0xa4, 0x72, 0xc0,
    0xb7, 0xfd, 0x93, 0x26, 0x36, 0x3f, 0xf7, 0xcc, 0x34, 0xa5, 0xe5, 0xf1, 0x71, 0xd8, 0x31, 0x15,
    0x04, 0xc7, 0x23, 0xc3, 0x18, 0x96, 0x05, 0x9a, 0x07, 0x12, 0x80, 0xe2, 0xeb, 0x27, 0xb2, 0x75,
    0x09, 0x83, 0x2c, 0x1a, 0x1b, 0x6e, 0x5a, 0xa0, 0x52, 0x3b, 0xd6, 0xb3, 0x29, 0xe3, 0x2f, 0x84,
    0x53, 0xd1, 0x00, 0xed, 0x20, 0xfc, 0xb1, 0x5b, 0x6a, 0xcb, 0xbe, 0x39, 0x4a, 0x4c, 0x58, 0xcf,
    0xd0, 0xef, 0xaa, 0xfb, 0x43, 0x4d, 0x33, 0x85, 0x45, 0xf9, 0x02, 0x7f, 0x50, 0x3c, 0x9f, 0xa8,
    0x51, 0xa3, 0x40, 0x8f, 0x92, 0x9d, 0x38, 0xf5, 0xbc, 0xb6, 0xda, 0x21, 0x10, 0xff, 0xf3, 0xd2,
    0xcd, 0x0c, 0x13, 0xec, 0x5f, 0x97, 0x44, 0x17, 0xc4, 0xa7, 0x7e, 0x3d, 0x64, 0x5d, 0x19, 0x73,
    0x60, 0x81, 0x4f, 0xdc, 0x22, 0x2a, 0x90, 0x88, 0x46, 0xee, 0xb8, 0x14, 0xde, 0x5e, 0x0b, 0xdb,
    0xe0, 0x32, 0x3a, 0x0a, 0x49, 0x06, 0x24, 0x5c, 0xc2, 0xd3, 0xac, 0x62, 0x91, 0x95, 0xe4, 0x79,
    0xe7, 0xc8, 0x37, 0x6d, 0x8d, 0xd5, 0x4e, 0xa9, 0x6c, 0x56, 0xf4, 0xea, 0x65, 0x7a, 0xae, 0x08,
    0xba, 0x78, 0x25, 0x2e, 0x1c, 0xa6, 0xb4, 0xc6, 0xe8, 0xdd, 0x74, 0x1f, 0x4b, 0xbd, 0x8b, 0x8a,
    0x70, 0x3e, 0xb5, 0x66, 0x48, 0x03, 0xf6, 0x0e, 0x61, 0x35, 0x57, 0xb9, 0x86, 0xc1, 0x1d, 0x9e,
    0xe1, 0xf8, 0x98, 0x11, 0x69, 0xd9, 0x8e, 0x94, 0x9b, 0x1e, 0x87, 0xe9, 0xce, 0x55, 0x28, 0xdf,
    0x8c, 0xa1, 0x89, 0x0d, 0xbf, 0xe6, 0x42, 0x68, 0x41, 0x99, 0x2d, 0x0f, 0xb0, 0x54, 0xbb, 0x16,
];

const RCON: [u8; 10] = [0x01, 0x02, 0x04, 0x08, 0x10, 0x20, 0x40, 0x80, 0x1b, 0x36];

#[inline]
fn xtime(x: u8) -> u8 {
    (x << 1) ^ (if (x & 0x80) != 0 { 0x1b } else { 0 })
}

fn expand_key(key: &[u8; 16]) -> [[u8; 16]; 11] {
    let mut rk = [[0u8; 16]; 11];
    rk[0] = *key;
    for r in 1..=10 {
        let prev = rk[r - 1];
        let mut next = [0u8; 16];
        next[0] = prev[0] ^ SBOX[prev[13] as usize] ^ RCON[r - 1];
        next[1] = prev[1] ^ SBOX[prev[14] as usize];
        next[2] = prev[2] ^ SBOX[prev[15] as usize];
        next[3] = prev[3] ^ SBOX[prev[12] as usize];
        for i in 4..16 {
            next[i] = prev[i] ^ next[i - 4];
        }
        rk[r] = next;
    }
    rk
}

fn aes128_encrypt_block(rk: &[[u8; 16]; 11], input: &[u8; 16]) -> [u8; 16] {
    let mut s = *input;
    for i in 0..16 {
        s[i] ^= rk[0][i];
    }

    for round in 1..=10 {
        for b in &mut s {
            *b = SBOX[*b as usize];
        }
        // ShiftRows (column-major state: s[col*4 + row])
        let t = s[1];
        s[1] = s[5];
        s[5] = s[9];
        s[9] = s[13];
        s[13] = t;

        s.swap(2, 10);
        s.swap(6, 14);

        let t3 = s[15];
        s[15] = s[11];
        s[11] = s[7];
        s[7] = s[3];
        s[3] = t3;

        if round < 10 {
            for col in 0..4 {
                let c = col * 4;
                let a0 = s[c];
                let a1 = s[c + 1];
                let a2 = s[c + 2];
                let a3 = s[c + 3];
                let xr = a0 ^ a1 ^ a2 ^ a3;
                s[c] ^= xr ^ xtime(a0 ^ a1);
                s[c + 1] ^= xr ^ xtime(a1 ^ a2);
                s[c + 2] ^= xr ^ xtime(a2 ^ a3);
                s[c + 3] ^= xr ^ xtime(a3 ^ a0);
            }
        }

        for i in 0..16 {
            s[i] ^= rk[round][i];
        }
    }
    s
}

fn gf128_mul(x: u128, y: u128) -> u128 {
    let mut z: u128 = 0;
    let mut v = y;
    for i in 0..128 {
        if ((x >> (127 - i)) & 1) != 0 {
            z ^= v;
        }
        let lsb = v & 1;
        v >>= 1;
        if lsb != 0 {
            v ^= 0xE100_0000_0000_0000_0000_0000_0000_0000u128;
        }
    }
    z
}

fn ghash(h: u128, aad: &[u8], ct: &[u8]) -> [u8; 16] {
    let mut y: u128 = 0;

    let mut feed = |data: &[u8]| {
        let mut off = 0usize;
        while off < data.len() {
            let mut blk = [0u8; 16];
            let take = (data.len() - off).min(16);
            blk[..take].copy_from_slice(&data[off..off + take]);
            y ^= u128::from_be_bytes(blk);
            y = gf128_mul(y, h);
            off += take;
        }
    };

    feed(aad);
    feed(ct);

    let mut len_blk = [0u8; 16];
    len_blk[0..8].copy_from_slice(&((aad.len() as u64).wrapping_mul(8)).to_be_bytes());
    len_blk[8..16].copy_from_slice(&((ct.len() as u64).wrapping_mul(8)).to_be_bytes());
    y ^= u128::from_be_bytes(len_blk);
    y = gf128_mul(y, h);
    y.to_be_bytes()
}

fn gctr(rk: &[[u8; 16]; 11], iv: &[u8; 12], data: &mut [u8]) {
    let mut counter: u32 = 2;
    let mut off = 0usize;
    let mut cb = [0u8; 16];
    cb[0..12].copy_from_slice(iv);

    while off < data.len() {
        cb[12..16].copy_from_slice(&counter.to_be_bytes());
        let ks = aes128_encrypt_block(rk, &cb);
        let take = (data.len() - off).min(16);
        for i in 0..take {
            data[off + i] ^= ks[i];
        }
        off += take;
        counter = counter.wrapping_add(1);
    }
}

/// Encrypts `plaintext` with AES-128-GCM, returning `ciphertext || tag(16)`.
pub fn seal(key: &[u8; 16], iv: &[u8; 12], aad: &[u8], plaintext: &[u8]) -> Vec<u8> {
    let rk = expand_key(key);
    let h = u128::from_be_bytes(aes128_encrypt_block(&rk, &[0u8; 16]));

    let mut j0 = [0u8; 16];
    j0[0..12].copy_from_slice(iv);
    j0[15] = 1;
    let s0 = aes128_encrypt_block(&rk, &j0);

    let mut out = Vec::with_capacity(plaintext.len() + 16);
    out.extend_from_slice(plaintext);
    gctr(&rk, iv, &mut out);

    let mut tag = ghash(h, aad, &out);
    for i in 0..16 {
        tag[i] ^= s0[i];
    }
    out.extend_from_slice(&tag);
    out
}

/// Decrypts and authenticates `ciphertext_and_tag` (`ct || tag(16)`) with AES-128-GCM.
pub fn open(
    key: &[u8; 16],
    iv: &[u8; 12],
    aad: &[u8],
    ciphertext_and_tag: &[u8],
) -> Result<Vec<u8>, &'static str> {
    if ciphertext_and_tag.len() < 16 {
        return Err("AES-128-GCM ciphertext truncated");
    }
    let ct_len = ciphertext_and_tag.len() - 16;
    let ct = &ciphertext_and_tag[..ct_len];
    let tag = &ciphertext_and_tag[ct_len..];

    let rk = expand_key(key);
    let h = u128::from_be_bytes(aes128_encrypt_block(&rk, &[0u8; 16]));

    let mut j0 = [0u8; 16];
    j0[0..12].copy_from_slice(iv);
    j0[15] = 1;
    let s0 = aes128_encrypt_block(&rk, &j0);

    let mut expected = ghash(h, aad, ct);
    for i in 0..16 {
        expected[i] ^= s0[i];
    }
    if !ct_eq(&expected, tag) {
        return Err("AES-128-GCM authentication failed");
    }

    let mut pt = ct.to_vec();
    gctr(&rk, iv, &mut pt);
    Ok(pt)
}

/// Verifies AES-128 (FIPS 197) and AES-128-GCM (NIST SP 800-38D Test Cases 1 & 2).
pub fn self_test() -> bool {
    // FIPS 197 Appendix B
    let fips_key: [u8; 16] = [
        0x2b, 0x7e, 0x15, 0x16, 0x28, 0xae, 0xd2, 0xa6, 0xab, 0xf7, 0x15, 0x88, 0x09, 0xcf, 0x4f,
        0x3c,
    ];
    let fips_pt: [u8; 16] = [
        0x32, 0x43, 0xf6, 0xa8, 0x88, 0x5a, 0x30, 0x8d, 0x31, 0x31, 0x98, 0xa2, 0xe0, 0x37, 0x07,
        0x34,
    ];
    let fips_ct: [u8; 16] = [
        0x39, 0x25, 0x84, 0x1d, 0x02, 0xdc, 0x09, 0xfb, 0xdc, 0x11, 0x85, 0x97, 0x19, 0x6a, 0x0b,
        0x32,
    ];
    if aes128_encrypt_block(&expand_key(&fips_key), &fips_pt) != fips_ct {
        return false;
    }

    // NIST SP 800-38D Test Case 1
    let zero_k = [0u8; 16];
    let zero_iv = [0u8; 12];
    let tc1 = seal(&zero_k, &zero_iv, &[], &[]);
    let tc1_exp: [u8; 16] = [
        0x58, 0xe2, 0xfc, 0xce, 0xfa, 0x7e, 0x30, 0x61, 0x36, 0x7f, 0x1d, 0x57, 0xa4, 0xe7, 0x45,
        0x5a,
    ];
    if !ct_eq(&tc1, &tc1_exp) {
        return false;
    }

    // NIST SP 800-38D Test Case 2
    let tc2 = seal(&zero_k, &zero_iv, &[], &[0u8; 16]);
    let tc2_exp: [u8; 32] = [
        0x03, 0x88, 0xda, 0xce, 0x60, 0xb6, 0xa3, 0x92, 0xf3, 0x28, 0xc2, 0xb9, 0x71, 0xb2, 0xfe,
        0x78, 0xab, 0x6e, 0x47, 0xd4, 0x2c, 0xec, 0x13, 0xbd, 0xf5, 0x3a, 0x67, 0xb2, 0x12, 0x57,
        0xbd, 0xdf,
    ];
    if !ct_eq(&tc2, &tc2_exp) {
        return false;
    }

    let Ok(opened) = open(&zero_k, &zero_iv, &[], &tc2) else {
        return false;
    };
    if opened.as_slice() != &[0u8; 16] {
        return false;
    }

    let mut bad = tc2;
    bad[16] ^= 1;
    open(&zero_k, &zero_iv, &[], &bad).is_err()
}
