//! RFC 8439 ChaCha20-Poly1305 Authenticated Encryption with Associated Data (AEAD).

use alloc::vec::Vec;

use crate::crypto::hmac::ct_eq;

#[inline]
fn quarter_round(s: &mut [u32; 16], a: usize, b: usize, c: usize, d: usize) {
    s[a] = s[a].wrapping_add(s[b]);
    s[d] = (s[d] ^ s[a]).rotate_left(16);
    s[c] = s[c].wrapping_add(s[d]);
    s[b] = (s[b] ^ s[c]).rotate_left(12);
    s[a] = s[a].wrapping_add(s[b]);
    s[d] = (s[d] ^ s[a]).rotate_left(8);
    s[c] = s[c].wrapping_add(s[d]);
    s[b] = (s[b] ^ s[c]).rotate_left(7);
}

fn chacha20_block(key: &[u8; 32], counter: u32, nonce: &[u8; 12]) -> [u8; 64] {
    let mut init = [0u32; 16];
    init[0] = 0x6170_7865;
    init[1] = 0x3320_646e;
    init[2] = 0x7962_2d32;
    init[3] = 0x6b20_6574;
    for i in 0..8 {
        init[4 + i] = u32::from_le_bytes([
            key[i * 4],
            key[i * 4 + 1],
            key[i * 4 + 2],
            key[i * 4 + 3],
        ]);
    }
    init[12] = counter;
    init[13] = u32::from_le_bytes([nonce[0], nonce[1], nonce[2], nonce[3]]);
    init[14] = u32::from_le_bytes([nonce[4], nonce[5], nonce[6], nonce[7]]);
    init[15] = u32::from_le_bytes([nonce[8], nonce[9], nonce[10], nonce[11]]);

    let mut state = init;
    for _ in 0..10 {
        quarter_round(&mut state, 0, 4, 8, 12);
        quarter_round(&mut state, 1, 5, 9, 13);
        quarter_round(&mut state, 2, 6, 10, 14);
        quarter_round(&mut state, 3, 7, 11, 15);
        quarter_round(&mut state, 0, 5, 10, 15);
        quarter_round(&mut state, 1, 6, 11, 12);
        quarter_round(&mut state, 2, 7, 8, 13);
        quarter_round(&mut state, 3, 4, 9, 14);
    }

    let mut out = [0u8; 64];
    for i in 0..16 {
        let w = state[i].wrapping_add(init[i]);
        out[i * 4..i * 4 + 4].copy_from_slice(&w.to_le_bytes());
    }
    out
}

fn chacha20_xor(key: &[u8; 32], mut counter: u32, nonce: &[u8; 12], data: &mut [u8]) {
    let mut off = 0usize;
    while off < data.len() {
        let block = chacha20_block(key, counter, nonce);
        let take = (data.len() - off).min(64);
        for i in 0..take {
            data[off + i] ^= block[i];
        }
        off += take;
        counter = counter.wrapping_add(1);
    }
}

struct Poly1305 {
    r: [u32; 5],
    h: [u32; 5],
    pad: [u32; 4],
}

impl Poly1305 {
    fn new(key: &[u8; 32]) -> Self {
        let t0 = u32::from_le_bytes([key[0], key[1], key[2], key[3]]);
        let t1 = u32::from_le_bytes([key[4], key[5], key[6], key[7]]);
        let t2 = u32::from_le_bytes([key[8], key[9], key[10], key[11]]);
        let t3 = u32::from_le_bytes([key[12], key[13], key[14], key[15]]);

        let r0 = t0 & 0x03FF_FFFF;
        let r1 = ((t0 >> 26) | (t1 << 6)) & 0x03FF_FF03;
        let r2 = ((t1 >> 20) | (t2 << 12)) & 0x03FF_C0FF;
        let r3 = ((t2 >> 14) | (t3 << 18)) & 0x03F0_3FFF;
        let r4 = (t3 >> 8) & 0x000F_FFFF;

        Self {
            r: [r0, r1, r2, r3, r4],
            h: [0; 5],
            pad: [
                u32::from_le_bytes([key[16], key[17], key[18], key[19]]),
                u32::from_le_bytes([key[20], key[21], key[22], key[23]]),
                u32::from_le_bytes([key[24], key[25], key[26], key[27]]),
                u32::from_le_bytes([key[28], key[29], key[30], key[31]]),
            ],
        }
    }

    fn block(&mut self, msg: &[u8], full: bool) {
        let mut buf = [0u8; 16];
        buf[..msg.len()].copy_from_slice(msg);
        if !full {
            buf[msg.len()] = 1;
        }
        let hibit: u32 = if full { 1 << 24 } else { 0 };

        let t0 = u32::from_le_bytes([buf[0], buf[1], buf[2], buf[3]]);
        let t1 = u32::from_le_bytes([buf[4], buf[5], buf[6], buf[7]]);
        let t2 = u32::from_le_bytes([buf[8], buf[9], buf[10], buf[11]]);
        let t3 = u32::from_le_bytes([buf[12], buf[13], buf[14], buf[15]]);

        let h0 = self.h[0].wrapping_add(t0 & 0x03FF_FFFF) as u64;
        let h1 = self.h[1].wrapping_add(((t0 >> 26) | (t1 << 6)) & 0x03FF_FFFF) as u64;
        let h2 = self.h[2].wrapping_add(((t1 >> 20) | (t2 << 12)) & 0x03FF_FFFF) as u64;
        let h3 = self.h[3].wrapping_add(((t2 >> 14) | (t3 << 18)) & 0x03FF_FFFF) as u64;
        let h4 = self.h[4].wrapping_add((t3 >> 8) | hibit) as u64;

        let r0 = self.r[0] as u64;
        let r1 = self.r[1] as u64;
        let r2 = self.r[2] as u64;
        let r3 = self.r[3] as u64;
        let r4 = self.r[4] as u64;

        let s1 = r1 * 5;
        let s2 = r2 * 5;
        let s3 = r3 * 5;
        let s4 = r4 * 5;

        let mut d0 = h0 * r0 + h1 * s4 + h2 * s3 + h3 * s2 + h4 * s1;
        let mut d1 = h0 * r1 + h1 * r0 + h2 * s4 + h3 * s3 + h4 * s2;
        let mut d2 = h0 * r2 + h1 * r1 + h2 * r0 + h3 * s4 + h4 * s3;
        let mut d3 = h0 * r3 + h1 * r2 + h2 * r1 + h3 * r0 + h4 * s4;
        let mut d4 = h0 * r4 + h1 * r3 + h2 * r2 + h3 * r1 + h4 * r0;

        let mut c = d0 >> 26;
        d0 &= 0x03FF_FFFF;
        d1 += c;
        c = d1 >> 26;
        d1 &= 0x03FF_FFFF;
        d2 += c;
        c = d2 >> 26;
        d2 &= 0x03FF_FFFF;
        d3 += c;
        c = d3 >> 26;
        d3 &= 0x03FF_FFFF;
        d4 += c;
        c = d4 >> 26;
        d4 &= 0x03FF_FFFF;
        d0 += c * 5;
        c = d0 >> 26;
        d0 &= 0x03FF_FFFF;
        d1 += c;

        self.h = [d0 as u32, d1 as u32, d2 as u32, d3 as u32, d4 as u32];
    }

    fn mac(mut self, data: &[u8]) -> [u8; 16] {
        let mut off = 0usize;
        while off + 16 <= data.len() {
            self.block(&data[off..off + 16], true);
            off += 16;
        }
        if off < data.len() {
            self.block(&data[off..], false);
        }

        let mut h0 = self.h[0];
        let mut h1 = self.h[1];
        let mut h2 = self.h[2];
        let mut h3 = self.h[3];
        let mut h4 = self.h[4];

        let mut c = h1 >> 26;
        h1 &= 0x03FF_FFFF;
        h2 += c;
        c = h2 >> 26;
        h2 &= 0x03FF_FFFF;
        h3 += c;
        c = h3 >> 26;
        h3 &= 0x03FF_FFFF;
        h4 += c;
        c = h4 >> 26;
        h4 &= 0x03FF_FFFF;
        h0 += c * 5;
        c = h0 >> 26;
        h0 &= 0x03FF_FFFF;
        h1 += c;

        let mut g0 = h0.wrapping_add(5);
        c = g0 >> 26;
        g0 &= 0x03FF_FFFF;
        let mut g1 = h1.wrapping_add(c);
        c = g1 >> 26;
        g1 &= 0x03FF_FFFF;
        let mut g2 = h2.wrapping_add(c);
        c = g2 >> 26;
        g2 &= 0x03FF_FFFF;
        let mut g3 = h3.wrapping_add(c);
        c = g3 >> 26;
        g3 &= 0x03FF_FFFF;
        let g4 = h4.wrapping_add(c).wrapping_sub(1 << 26);

        let mask = (g4 >> 31).wrapping_sub(1);
        let nmask = !mask;
        h0 = (h0 & nmask) | (g0 & mask);
        h1 = (h1 & nmask) | (g1 & mask);
        h2 = (h2 & nmask) | (g2 & mask);
        h3 = (h3 & nmask) | (g3 & mask);
        h4 = (h4 & nmask) | (g4 & mask);

        let f0 = ((h0 | (h1 << 26)) as u64) + (self.pad[0] as u64);
        let f1 = (((h1 >> 6) | (h2 << 20)) as u64) + (self.pad[1] as u64) + (f0 >> 32);
        let f2 = (((h2 >> 12) | (h3 << 14)) as u64) + (self.pad[2] as u64) + (f1 >> 32);
        let f3 = (((h3 >> 18) | (h4 << 8)) as u64) + (self.pad[3] as u64) + (f2 >> 32);

        let mut tag = [0u8; 16];
        tag[0..4].copy_from_slice(&(f0 as u32).to_le_bytes());
        tag[4..8].copy_from_slice(&(f1 as u32).to_le_bytes());
        tag[8..12].copy_from_slice(&(f2 as u32).to_le_bytes());
        tag[12..16].copy_from_slice(&(f3 as u32).to_le_bytes());
        tag
    }
}

fn poly1305_aead_tag(otk: &[u8; 32], aad: &[u8], ct: &[u8]) -> [u8; 16] {
    let aad_pad = (16 - (aad.len() % 16)) % 16;
    let ct_pad = (16 - (ct.len() % 16)) % 16;
    let mut mac_data = Vec::with_capacity(aad.len() + aad_pad + ct.len() + ct_pad + 16);
    mac_data.extend_from_slice(aad);
    mac_data.resize(mac_data.len() + aad_pad, 0);
    mac_data.extend_from_slice(ct);
    mac_data.resize(mac_data.len() + ct_pad, 0);
    mac_data.extend_from_slice(&(aad.len() as u64).to_le_bytes());
    mac_data.extend_from_slice(&(ct.len() as u64).to_le_bytes());
    Poly1305::new(otk).mac(&mac_data)
}

/// Encrypts `plaintext` with RFC 8439 ChaCha20-Poly1305, returning `ciphertext || tag(16)`.
pub fn seal(key: &[u8; 32], nonce: &[u8; 12], aad: &[u8], plaintext: &[u8]) -> Vec<u8> {
    let blk0 = chacha20_block(key, 0, nonce);
    let mut otk = [0u8; 32];
    otk.copy_from_slice(&blk0[..32]);

    let mut out = Vec::with_capacity(plaintext.len() + 16);
    out.extend_from_slice(plaintext);
    chacha20_xor(key, 1, nonce, &mut out);
    let tag = poly1305_aead_tag(&otk, aad, &out);
    out.extend_from_slice(&tag);
    out
}

/// Decrypts and authenticates `ciphertext_and_tag` (`ct || tag(16)`) with ChaCha20-Poly1305.
pub fn open(
    key: &[u8; 32],
    nonce: &[u8; 12],
    aad: &[u8],
    ciphertext_and_tag: &[u8],
) -> Result<Vec<u8>, &'static str> {
    if ciphertext_and_tag.len() < 16 {
        return Err("ChaCha20-Poly1305 ciphertext truncated");
    }
    let ct_len = ciphertext_and_tag.len() - 16;
    let ct = &ciphertext_and_tag[..ct_len];
    let tag = &ciphertext_and_tag[ct_len..];

    let blk0 = chacha20_block(key, 0, nonce);
    let mut otk = [0u8; 32];
    otk.copy_from_slice(&blk0[..32]);

    let expected_tag = poly1305_aead_tag(&otk, aad, ct);
    if !ct_eq(&expected_tag, tag) {
        return Err("ChaCha20-Poly1305 authentication failed");
    }

    let mut pt = ct.to_vec();
    chacha20_xor(key, 1, nonce, &mut pt);
    Ok(pt)
}

/// Verifies Poly1305 against RFC 8439 §2.5.2 and ChaCha20-Poly1305 AEAD seal/open/tamper rejection.
pub fn self_test() -> bool {
    let poly_key: [u8; 32] = [
        0x85, 0xd6, 0xbe, 0x78, 0x57, 0x55, 0x6d, 0x33, 0x7f, 0x44, 0x52, 0xfe, 0x42, 0xd5, 0x06,
        0xa8, 0x01, 0x03, 0x80, 0x8a, 0xfb, 0x0d, 0xb2, 0xfd, 0x4a, 0xbf, 0xf6, 0xaf, 0x41, 0x49,
        0xf5, 0x1b,
    ];
    let poly_expected: [u8; 16] = [
        0xa8, 0x06, 0x1d, 0xc1, 0x30, 0x51, 0x36, 0xc6, 0xc2, 0x2b, 0x8b, 0xaf, 0x0c, 0x01, 0x27,
        0xa9,
    ];
    let tag = Poly1305::new(&poly_key).mac(b"Cryptographic Forum Research Group");
    if !ct_eq(&tag, &poly_expected) {
        return false;
    }

    let key = [0x42u8; 32];
    let nonce = [0x07u8; 12];
    let aad = b"tls13-aad";
    let msg = b"WMOS Commercial TLS 1.3 ChaCha20-Poly1305";
    let mut sealed = seal(&key, &nonce, aad, msg);
    let Ok(opened) = open(&key, &nonce, aad, &sealed) else {
        return false;
    };
    if opened.as_slice() != msg {
        return false;
    }
    sealed[0] ^= 1;
    open(&key, &nonce, aad, &sealed).is_err()
}
