//! Pure-Rust `#![no_std]` RFC 7693 BLAKE2s-256/128 and Kernel WireGuard VPN (`wg0`)
//! implementing `Noise_IKpsk2_25519_ChaChaPoly_BLAKE2s` handshakes, Type 4 ChaCha20-Poly1305
//! transport framing, and 64-bit sliding anti-replay window protection.

use alloc::string::String;
use alloc::vec::Vec;

use crate::arch::sync::{TicketSpinLock, LOCK_LEVEL_SUBSYSTEM};
use crate::arch::{pit, rtc};
use crate::crypto::hmac::ct_eq;
use crate::crypto::{chacha20, csprng_fill, x25519};

/// WireGuard default UDP listen port.
#[allow(dead_code)]
pub const WG_DEFAULT_PORT: u16 = 51820;
/// WireGuard message type 1: Handshake Initiation (148 bytes).
#[allow(dead_code)]
pub const WG_MSG_INITIATION: u8 = 1;
/// WireGuard message type 2: Handshake Response (92 bytes).
#[allow(dead_code)]
pub const WG_MSG_RESPONSE: u8 = 2;
/// WireGuard message type 3: Cookie Reply.
#[allow(dead_code)]
pub const WG_MSG_COOKIE_REPLY: u8 = 3;
/// WireGuard message type 4: Transport Data (`16 + plaintext.len() + 16` bytes).
#[allow(dead_code)]
pub const WG_MSG_TRANSPORT_DATA: u8 = 4;

/// Fixed byte length of a WireGuard Type 1 Handshake Initiation packet.
#[allow(dead_code)]
pub const WG_INITIATION_LEN: usize = 148;
/// Fixed byte length of a WireGuard Type 2 Handshake Response packet.
#[allow(dead_code)]
pub const WG_RESPONSE_LEN: usize = 92;
/// Fixed header length of a WireGuard Type 4 Transport Data packet.
#[allow(dead_code)]
pub const WG_TRANSPORT_HEADER_LEN: usize = 16;

const WG_CONSTRUCTION: &[u8] = b"Noise_IKpsk2_25519_ChaChaPoly_BLAKE2s";
const WG_IDENTIFIER: &[u8] = b"WireGuard v1 zx2c4 Jason@zx2c4.com";
const WG_LABEL_MAC1: &[u8] = b"mac1----";

const BLAKE2S_IV: [u32; 8] = [
    0x6A09_E667,
    0xBB67_AE85,
    0x3C6E_F372,
    0xA54F_F53A,
    0x510E_527F,
    0x9B05_688C,
    0x1F83_D9AB,
    0x5BE0_CD19,
];

const BLAKE2S_SIGMA: [[usize; 16]; 10] = [
    [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15],
    [14, 10, 4, 8, 9, 15, 13, 6, 1, 12, 0, 2, 11, 7, 5, 3],
    [11, 8, 12, 0, 5, 2, 15, 13, 10, 14, 3, 6, 7, 1, 9, 4],
    [7, 9, 3, 1, 13, 12, 11, 14, 2, 6, 5, 10, 4, 0, 15, 8],
    [9, 0, 5, 7, 2, 4, 10, 15, 14, 1, 11, 12, 6, 8, 3, 13],
    [2, 12, 6, 10, 0, 11, 8, 3, 4, 13, 7, 5, 15, 14, 1, 9],
    [12, 5, 1, 15, 14, 13, 4, 10, 0, 7, 6, 3, 9, 2, 8, 11],
    [13, 11, 7, 14, 12, 1, 3, 9, 5, 0, 15, 4, 8, 6, 2, 10],
    [6, 15, 14, 9, 11, 3, 0, 8, 12, 2, 13, 7, 1, 4, 10, 5],
    [10, 2, 8, 4, 7, 6, 1, 5, 15, 11, 9, 14, 3, 12, 13, 0],
];

/// Streaming RFC 7693 BLAKE2s hasher (1..=32 byte digest, 0..=32 byte key).
#[allow(dead_code)]
#[derive(Clone)]
pub struct Blake2s {
    h: [u32; 8],
    t: u64,
    buf: [u8; 64],
    buf_len: usize,
    out_len: usize,
}

#[allow(dead_code)]
impl Blake2s {
    /// Initializes a BLAKE2s hasher with `out_len` in `1..=32` and optional `key` (`<= 32` bytes).
    pub fn new(key: &[u8], out_len: usize) -> Self {
        let nn = out_len.clamp(1, 32);
        let key_bytes: &[u8] = if key.len() > 32 { &key[..32] } else { key };
        let kk = key_bytes.len();

        let mut h = BLAKE2S_IV;
        h[0] ^= 0x0101_0000 ^ ((kk as u32) << 8) ^ (nn as u32);

        let mut buf = [0u8; 64];
        let buf_len = if kk > 0 {
            buf[..kk].copy_from_slice(key_bytes);
            64
        } else {
            0
        };

        Self {
            h,
            t: 0,
            buf,
            buf_len,
            out_len: nn,
        }
    }

    #[inline]
    fn g(v: &mut [u32; 16], a: usize, b: usize, c: usize, d: usize, x: u32, y: u32) {
        v[a] = v[a].wrapping_add(v[b]).wrapping_add(x);
        v[d] = (v[d] ^ v[a]).rotate_right(16);
        v[c] = v[c].wrapping_add(v[d]);
        v[b] = (v[b] ^ v[c]).rotate_right(12);
        v[a] = v[a].wrapping_add(v[b]).wrapping_add(y);
        v[d] = (v[d] ^ v[a]).rotate_right(8);
        v[c] = v[c].wrapping_add(v[d]);
        v[b] = (v[b] ^ v[c]).rotate_right(7);
    }

    fn compress(&mut self, block: &[u8; 64], last: bool) {
        let mut m = [0u32; 16];
        for i in 0..16 {
            m[i] = u32::from_le_bytes([
                block[i * 4],
                block[i * 4 + 1],
                block[i * 4 + 2],
                block[i * 4 + 3],
            ]);
        }

        let mut v = [0u32; 16];
        v[..8].copy_from_slice(&self.h);
        v[8..16].copy_from_slice(&BLAKE2S_IV);
        v[12] ^= (self.t & 0xFFFF_FFFF) as u32;
        v[13] ^= (self.t >> 32) as u32;
        if last {
            v[14] ^= 0xFFFF_FFFF;
        }

        for s in &BLAKE2S_SIGMA {
            Self::g(&mut v, 0, 4, 8, 12, m[s[0]], m[s[1]]);
            Self::g(&mut v, 1, 5, 9, 13, m[s[2]], m[s[3]]);
            Self::g(&mut v, 2, 6, 10, 14, m[s[4]], m[s[5]]);
            Self::g(&mut v, 3, 7, 11, 15, m[s[6]], m[s[7]]);

            Self::g(&mut v, 0, 5, 10, 15, m[s[8]], m[s[9]]);
            Self::g(&mut v, 1, 6, 11, 12, m[s[10]], m[s[11]]);
            Self::g(&mut v, 2, 7, 8, 13, m[s[12]], m[s[13]]);
            Self::g(&mut v, 3, 4, 9, 14, m[s[14]], m[s[15]]);
        }

        for i in 0..8 {
            self.h[i] ^= v[i] ^ v[i + 8];
        }
    }

    /// Absorbs `data` into the BLAKE2s state.
    pub fn update(&mut self, data: &[u8]) {
        let mut off = 0usize;
        while off < data.len() {
            if self.buf_len == 64 {
                self.t = self.t.wrapping_add(64);
                let blk = self.buf;
                self.compress(&blk, false);
                self.buf_len = 0;
            }
            let take = (64 - self.buf_len).min(data.len() - off);
            self.buf[self.buf_len..self.buf_len + take].copy_from_slice(&data[off..off + take]);
            self.buf_len += take;
            off += take;
        }
    }

    /// Finalizes the BLAKE2s hash into `out` (writing `self.out_len` bytes).
    pub fn finalize_into(mut self, out: &mut [u8]) {
        self.t = self.t.wrapping_add(self.buf_len as u64);
        for b in &mut self.buf[self.buf_len..64] {
            *b = 0;
        }
        let blk = self.buf;
        self.compress(&blk, true);

        let mut full = [0u8; 32];
        for (i, &w) in self.h.iter().enumerate() {
            full[i * 4..i * 4 + 4].copy_from_slice(&w.to_le_bytes());
        }
        let n = self.out_len.min(out.len());
        out[..n].copy_from_slice(&full[..n]);
    }
}

/// Computes RFC 7693 BLAKE2s-256 with optional `key` (`0..=32` bytes; longer keys hashed first).
#[allow(dead_code)]
pub fn blake2s_256(key: &[u8], data: &[u8]) -> [u8; 32] {
    let hashed_key;
    let effective_key = if key.len() > 32 {
        hashed_key = blake2s_256(&[], key);
        &hashed_key[..]
    } else {
        key
    };
    let mut h = Blake2s::new(effective_key, 32);
    h.update(data);
    let mut out = [0u8; 32];
    h.finalize_into(&mut out);
    out
}

/// Computes RFC 7693 keyed BLAKE2s-128 (16-byte MAC used for WireGuard `mac1`/`mac2`).
#[allow(dead_code)]
pub fn blake2s_128(key: &[u8], data: &[u8]) -> [u8; 16] {
    let hashed_key;
    let effective_key = if key.len() > 32 {
        hashed_key = blake2s_256(&[], key);
        &hashed_key[..]
    } else {
        key
    };
    let mut h = Blake2s::new(effective_key, 16);
    h.update(data);
    let mut out = [0u8; 16];
    h.finalize_into(&mut out);
    out
}

fn blake2s_hash2(a: &[u8], b: &[u8]) -> [u8; 32] {
    let mut h = Blake2s::new(&[], 32);
    h.update(a);
    h.update(b);
    let mut out = [0u8; 32];
    h.finalize_into(&mut out);
    out
}

/// Computes RFC 2104 HMAC-BLAKE2s-256 (64-byte block size) used by WireGuard HKDF.
#[allow(dead_code)]
pub fn hmac_blake2s(key: &[u8], data: &[u8]) -> [u8; 32] {
    let mut k_block = [0u8; 64];
    if key.len() > 64 {
        let kd = blake2s_256(&[], key);
        k_block[..32].copy_from_slice(&kd);
    } else {
        k_block[..key.len()].copy_from_slice(key);
    }

    let mut ipad = [0x36u8; 64];
    let mut opad = [0x5Cu8; 64];
    for i in 0..64 {
        ipad[i] ^= k_block[i];
        opad[i] ^= k_block[i];
    }

    let mut inner = Blake2s::new(&[], 32);
    inner.update(&ipad);
    inner.update(data);
    let mut inner_hash = [0u8; 32];
    inner.finalize_into(&mut inner_hash);

    let mut outer = Blake2s::new(&[], 32);
    outer.update(&opad);
    outer.update(&inner_hash);
    let mut out = [0u8; 32];
    outer.finalize_into(&mut out);
    out
}

fn wg_kdf1(key: &[u8; 32], input: &[u8]) -> [u8; 32] {
    let t0 = hmac_blake2s(key, input);
    hmac_blake2s(&t0, &[0x01])
}

fn wg_kdf2(key: &[u8; 32], input: &[u8]) -> ([u8; 32], [u8; 32]) {
    let t0 = hmac_blake2s(key, input);
    let t1 = hmac_blake2s(&t0, &[0x01]);
    let mut m2 = [0u8; 33];
    m2[..32].copy_from_slice(&t1);
    m2[32] = 0x02;
    let t2 = hmac_blake2s(&t0, &m2);
    (t1, t2)
}

fn wg_kdf3(key: &[u8; 32], input: &[u8]) -> ([u8; 32], [u8; 32], [u8; 32]) {
    let t0 = hmac_blake2s(key, input);
    let t1 = hmac_blake2s(&t0, &[0x01]);
    let mut m2 = [0u8; 33];
    m2[..32].copy_from_slice(&t1);
    m2[32] = 0x02;
    let t2 = hmac_blake2s(&t0, &m2);
    let mut m3 = [0u8; 33];
    m3[..32].copy_from_slice(&t2);
    m3[32] = 0x03;
    let t3 = hmac_blake2s(&t0, &m3);
    (t1, t2, t3)
}

#[inline]
fn wg_nonce(counter: u64) -> [u8; 12] {
    let mut n = [0u8; 12];
    n[4..12].copy_from_slice(&counter.to_le_bytes());
    n
}

fn is_all_zero_32(b: &[u8; 32]) -> bool {
    let mut acc = 0u8;
    for &x in b {
        acc |= x;
    }
    acc == 0
}

fn dh_checked(priv_key: &[u8; 32], peer_pub: &[u8; 32]) -> Result<[u8; 32], &'static str> {
    let shared = x25519::x25519(priv_key, peer_pub);
    if is_all_zero_32(&shared) {
        return Err("WireGuard rejected low-order X25519 public key");
    }
    Ok(shared)
}

/// Builds a 12-byte TAI64N timestamp from kernel RTC + PIT ticks (zero floating point).
#[allow(dead_code)]
pub fn tai64n_now() -> [u8; 12] {
    let unix_secs = rtc::unix_timestamp() as u64;
    let tai_secs = 0x4000_0000_0000_000Au64.wrapping_add(unix_secs);
    let nanos = ((pit::ticks() % 100) as u32).wrapping_mul(10_000_000);
    let mut out = [0u8; 12];
    out[..8].copy_from_slice(&tai_secs.to_be_bytes());
    out[8..12].copy_from_slice(&nanos.to_be_bytes());
    out
}

/// Formats a 32-byte WireGuard key as a 64-character lowercase hex string.
#[allow(dead_code)]
pub fn key_hex(key: &[u8; 32]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(64);
    for &b in key {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0F) as usize] as char);
    }
    out
}

/// Parses a 64-character hexadecimal string into a 32-byte WireGuard key.
#[allow(dead_code)]
pub fn parse_key_hex(s: &str) -> Option<[u8; 32]> {
    let t = s.trim();
    if t.len() != 64 {
        return None;
    }
    let bytes = t.as_bytes();
    let mut out = [0u8; 32];
    for i in 0..32 {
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

/// X25519 static or ephemeral WireGuard keypair.
#[allow(dead_code)]
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct WgKeypair {
    pub private: [u8; 32],
    pub public: [u8; 32],
}

#[allow(dead_code)]
impl WgKeypair {
    /// Derives a WireGuard keypair from a 32-byte private key (clamped per RFC 7748).
    pub fn from_private(mut private: [u8; 32]) -> Self {
        private[0] &= 248;
        private[31] &= 127;
        private[31] |= 64;
        let public = x25519::x25519_base(&private);
        Self { private, public }
    }

    /// Generates a fresh X25519 keypair from the kernel CSPRNG.
    pub fn generate() -> Self {
        let mut raw = [0u8; 32];
        csprng_fill(&mut raw);
        Self::from_private(raw)
    }
}

/// Initiator handshake transcript state held between Type 1 Initiation and Type 2 Response.
#[allow(dead_code)]
#[derive(Clone, Copy)]
pub struct WgHandshakeState {
    pub sender_index: u32,
    pub ephemeral_private: [u8; 32],
    pub chaining_key: [u8; 32],
    pub hash: [u8; 32],
    pub preshared_key: [u8; 32],
}

/// Active WireGuard symmetric transport session with 64-bit sliding anti-replay window.
#[allow(dead_code)]
#[derive(Clone)]
pub struct WgSession {
    pub local_index: u32,
    pub remote_index: u32,
    pub send_key: [u8; 32],
    pub recv_key: [u8; 32],
    pub send_nonce: u64,
    pub recv_nonce_max: u64,
    pub replay_bitmap: u64,
    pub recv_initialized: bool,
}

#[allow(dead_code)]
impl WgSession {
    /// Creates a new transport session from derived send/receive keys and peer session indices.
    pub const fn new(
        local_index: u32,
        remote_index: u32,
        send_key: [u8; 32],
        recv_key: [u8; 32],
    ) -> Self {
        Self {
            local_index,
            remote_index,
            send_key,
            recv_key,
            send_nonce: 0,
            recv_nonce_max: 0,
            replay_bitmap: 0,
            recv_initialized: false,
        }
    }

    /// Read-only anti-replay predicate: verifies `counter` has not been seen and fits within the
    /// 64-packet sliding window without mutating state (RFC 6479).
    pub fn check_replay(&self, counter: u64) -> bool {
        if !self.recv_initialized {
            return true;
        }
        if counter > self.recv_nonce_max {
            return true;
        }
        let diff = self.recv_nonce_max - counter;
        if diff >= 64 {
            return false;
        }
        ((self.replay_bitmap >> diff) & 1) == 0
    }

    /// Records `counter` in the 64-bit anti-replay window AFTER Poly1305 authentication succeeds.
    fn accept_replay(&mut self, counter: u64) {
        if !self.recv_initialized {
            self.recv_initialized = true;
            self.recv_nonce_max = counter;
            self.replay_bitmap = 1;
            return;
        }
        if counter > self.recv_nonce_max {
            let shift = counter - self.recv_nonce_max;
            if shift >= 64 {
                self.replay_bitmap = 1;
            } else {
                self.replay_bitmap = (self.replay_bitmap << shift) | 1;
            }
            self.recv_nonce_max = counter;
        } else {
            let diff = self.recv_nonce_max - counter;
            if diff < 64 {
                self.replay_bitmap |= 1u64 << diff;
            }
        }
    }

    /// Encrypts `plaintext` into a WireGuard Type 4 Transport Data packet:
    /// `[type=4, 0, 0, 0, receiver_idx:u32 LE, counter:u64 LE, ciphertext || poly1305_tag(16)]`.
    pub fn encrypt_transport(&mut self, plaintext: &[u8]) -> Vec<u8> {
        let counter = self.send_nonce;
        self.send_nonce = self.send_nonce.wrapping_add(1);
        let nonce = wg_nonce(counter);
        let sealed = chacha20::seal(&self.send_key, &nonce, &[], plaintext);

        let mut pkt = Vec::with_capacity(WG_TRANSPORT_HEADER_LEN + sealed.len());
        pkt.push(WG_MSG_TRANSPORT_DATA);
        pkt.extend_from_slice(&[0, 0, 0]);
        pkt.extend_from_slice(&self.remote_index.to_le_bytes());
        pkt.extend_from_slice(&counter.to_le_bytes());
        pkt.extend_from_slice(&sealed);
        pkt
    }

    /// Authenticates, anti-replay checks, and decrypts a WireGuard Type 4 Transport Data packet.
    pub fn decrypt_transport(&mut self, packet: &[u8]) -> Result<Vec<u8>, &'static str> {
        if packet.len() < WG_TRANSPORT_HEADER_LEN + 16 {
            return Err("WireGuard transport packet truncated");
        }
        if packet[0] != WG_MSG_TRANSPORT_DATA || packet[1..4] != [0, 0, 0] {
            return Err("WireGuard invalid transport packet header");
        }
        let receiver_idx = u32::from_le_bytes([packet[4], packet[5], packet[6], packet[7]]);
        if receiver_idx != self.local_index {
            return Err("WireGuard receiver index mismatch");
        }
        let counter = u64::from_le_bytes([
            packet[8], packet[9], packet[10], packet[11], packet[12], packet[13], packet[14],
            packet[15],
        ]);
        if !self.check_replay(counter) {
            return Err("WireGuard anti-replay rejected duplicate or stale counter");
        }

        let nonce = wg_nonce(counter);
        let plaintext = chacha20::open(&self.recv_key, &nonce, &[], &packet[16..])?;
        self.accept_replay(counter);
        Ok(plaintext)
    }
}

/// Creates a WireGuard Type 1 Handshake Initiation (148 bytes) per `Noise_IKpsk2_25519_ChaChaPoly_BLAKE2s`.
#[allow(dead_code)]
pub fn create_handshake_initiation(
    initiator_static: &WgKeypair,
    responder_pub: &[u8; 32],
    psk: &[u8; 32],
    sender_index: u32,
    tai64n: [u8; 12],
) -> Result<(WgHandshakeState, [u8; WG_INITIATION_LEN]), &'static str> {
    let eph = WgKeypair::generate();
    create_handshake_initiation_with_ephemeral(
        initiator_static,
        &eph,
        responder_pub,
        psk,
        sender_index,
        tai64n,
    )
}

/// Deterministic variant of [`create_handshake_initiation`] accepting an explicit ephemeral keypair.
#[allow(dead_code)]
pub fn create_handshake_initiation_with_ephemeral(
    initiator_static: &WgKeypair,
    initiator_ephemeral: &WgKeypair,
    responder_pub: &[u8; 32],
    psk: &[u8; 32],
    sender_index: u32,
    tai64n: [u8; 12],
) -> Result<(WgHandshakeState, [u8; WG_INITIATION_LEN]), &'static str> {
    let mut ck = blake2s_256(&[], WG_CONSTRUCTION);
    let mut h = blake2s_hash2(&ck, WG_IDENTIFIER);
    h = blake2s_hash2(&h, responder_pub);

    // Ephemeral public key
    ck = wg_kdf1(&ck, &initiator_ephemeral.public);
    h = blake2s_hash2(&h, &initiator_ephemeral.public);

    // DH(e_i, s_r) -> encrypt static public key
    let dh_es = dh_checked(&initiator_ephemeral.private, responder_pub)?;
    let (ck_next, k_es) = wg_kdf2(&ck, &dh_es);
    ck = ck_next;
    let enc_static = chacha20::seal(&k_es, &[0u8; 12], &h, &initiator_static.public);
    h = blake2s_hash2(&h, &enc_static);

    // DH(s_i, s_r) -> encrypt TAI64N timestamp
    let dh_ss = dh_checked(&initiator_static.private, responder_pub)?;
    let (ck_next, k_ss) = wg_kdf2(&ck, &dh_ss);
    ck = ck_next;
    let enc_ts = chacha20::seal(&k_ss, &[0u8; 12], &h, &tai64n);
    h = blake2s_hash2(&h, &enc_ts);

    let mut pkt = [0u8; WG_INITIATION_LEN];
    pkt[0] = WG_MSG_INITIATION;
    pkt[4..8].copy_from_slice(&sender_index.to_le_bytes());
    pkt[8..40].copy_from_slice(&initiator_ephemeral.public);
    pkt[40..88].copy_from_slice(&enc_static);
    pkt[88..116].copy_from_slice(&enc_ts);

    let mac1_key = blake2s_hash2(WG_LABEL_MAC1, responder_pub);
    let mac1 = blake2s_128(&mac1_key, &pkt[..116]);
    pkt[116..132].copy_from_slice(&mac1);

    let state = WgHandshakeState {
        sender_index,
        ephemeral_private: initiator_ephemeral.private,
        chaining_key: ck,
        hash: h,
        preshared_key: *psk,
    };
    Ok((state, pkt))
}

/// Processes a Type 1 Handshake Initiation on the responder, builds a Type 2 Handshake Response
/// (92 bytes), and derives the responder's [`WgSession`] transport keys.
#[allow(dead_code)]
pub fn consume_initiation_create_response(
    responder_static: &WgKeypair,
    expected_initiator_pub: &[u8; 32],
    psk: &[u8; 32],
    responder_index: u32,
    initiation: &[u8],
) -> Result<(WgSession, [u8; WG_RESPONSE_LEN]), &'static str> {
    let eph = WgKeypair::generate();
    consume_initiation_create_response_with_ephemeral(
        responder_static,
        &eph,
        expected_initiator_pub,
        psk,
        responder_index,
        initiation,
    )
}

/// Deterministic variant of [`consume_initiation_create_response`] with explicit responder ephemeral keypair.
#[allow(dead_code)]
pub fn consume_initiation_create_response_with_ephemeral(
    responder_static: &WgKeypair,
    responder_ephemeral: &WgKeypair,
    expected_initiator_pub: &[u8; 32],
    psk: &[u8; 32],
    responder_index: u32,
    initiation: &[u8],
) -> Result<(WgSession, [u8; WG_RESPONSE_LEN]), &'static str> {
    if initiation.len() != WG_INITIATION_LEN
        || initiation[0] != WG_MSG_INITIATION
        || initiation[1..4] != [0, 0, 0]
    {
        return Err("WireGuard invalid initiation packet");
    }

    let mac1_key = blake2s_hash2(WG_LABEL_MAC1, &responder_static.public);
    let expected_mac1 = blake2s_128(&mac1_key, &initiation[..116]);
    if !ct_eq(&expected_mac1, &initiation[116..132]) {
        return Err("WireGuard initiation MAC1 verification failed");
    }

    let initiator_index =
        u32::from_le_bytes([initiation[4], initiation[5], initiation[6], initiation[7]]);
    let mut e_i_pub = [0u8; 32];
    e_i_pub.copy_from_slice(&initiation[8..40]);

    let mut ck = blake2s_256(&[], WG_CONSTRUCTION);
    let mut h = blake2s_hash2(&ck, WG_IDENTIFIER);
    h = blake2s_hash2(&h, &responder_static.public);

    ck = wg_kdf1(&ck, &e_i_pub);
    h = blake2s_hash2(&h, &e_i_pub);

    let dh_es = dh_checked(&responder_static.private, &e_i_pub)?;
    let (ck_next, k_es) = wg_kdf2(&ck, &dh_es);
    ck = ck_next;
    let dec_static = chacha20::open(&k_es, &[0u8; 12], &h, &initiation[40..88])?;
    if dec_static.len() != 32 {
        return Err("WireGuard invalid decrypted initiator static key length");
    }
    let mut initiator_pub = [0u8; 32];
    initiator_pub.copy_from_slice(&dec_static);
    if !ct_eq(&initiator_pub, expected_initiator_pub) {
        return Err("WireGuard unknown peer static public key");
    }
    h = blake2s_hash2(&h, &initiation[40..88]);

    let dh_ss = dh_checked(&responder_static.private, &initiator_pub)?;
    let (ck_next, k_ss) = wg_kdf2(&ck, &dh_ss);
    ck = ck_next;
    let dec_ts = chacha20::open(&k_ss, &[0u8; 12], &h, &initiation[88..116])?;
    if dec_ts.len() != 12 {
        return Err("WireGuard invalid decrypted TAI64N timestamp");
    }
    h = blake2s_hash2(&h, &initiation[88..116]);

    // Build Type 2 Response
    ck = wg_kdf1(&ck, &responder_ephemeral.public);
    h = blake2s_hash2(&h, &responder_ephemeral.public);

    let dh_ee = dh_checked(&responder_ephemeral.private, &e_i_pub)?;
    ck = wg_kdf1(&ck, &dh_ee);

    let dh_se = dh_checked(&responder_ephemeral.private, &initiator_pub)?;
    ck = wg_kdf1(&ck, &dh_se);

    let (ck_next, tau, k_empty) = wg_kdf3(&ck, psk);
    ck = ck_next;
    h = blake2s_hash2(&h, &tau);

    let enc_empty = chacha20::seal(&k_empty, &[0u8; 12], &h, &[]);

    let mut pkt = [0u8; WG_RESPONSE_LEN];
    pkt[0] = WG_MSG_RESPONSE;
    pkt[4..8].copy_from_slice(&responder_index.to_le_bytes());
    pkt[8..12].copy_from_slice(&initiator_index.to_le_bytes());
    pkt[12..44].copy_from_slice(&responder_ephemeral.public);
    pkt[44..60].copy_from_slice(&enc_empty);

    let resp_mac1_key = blake2s_hash2(WG_LABEL_MAC1, &initiator_pub);
    let resp_mac1 = blake2s_128(&resp_mac1_key, &pkt[..60]);
    pkt[60..76].copy_from_slice(&resp_mac1);

    // Derive transport keys: (T_i_send, T_i_recv) = KDF2(ck, "")
    // Responder receives with T_i_send and sends with T_i_recv.
    let (t_recv, t_send) = wg_kdf2(&ck, &[]);
    let session = WgSession::new(responder_index, initiator_index, t_send, t_recv);
    Ok((session, pkt))
}

/// Processes a Type 2 Handshake Response on the initiator and derives the initiator's [`WgSession`].
#[allow(dead_code)]
pub fn consume_handshake_response(
    initiator_static: &WgKeypair,
    hs: &WgHandshakeState,
    response: &[u8],
) -> Result<WgSession, &'static str> {
    if response.len() != WG_RESPONSE_LEN
        || response[0] != WG_MSG_RESPONSE
        || response[1..4] != [0, 0, 0]
    {
        return Err("WireGuard invalid response packet");
    }

    let mac1_key = blake2s_hash2(WG_LABEL_MAC1, &initiator_static.public);
    let expected_mac1 = blake2s_128(&mac1_key, &response[..60]);
    if !ct_eq(&expected_mac1, &response[60..76]) {
        return Err("WireGuard response MAC1 verification failed");
    }

    let responder_index =
        u32::from_le_bytes([response[4], response[5], response[6], response[7]]);
    let receiver_index =
        u32::from_le_bytes([response[8], response[9], response[10], response[11]]);
    if receiver_index != hs.sender_index {
        return Err("WireGuard response receiver index mismatch");
    }

    let mut e_r_pub = [0u8; 32];
    e_r_pub.copy_from_slice(&response[12..44]);

    let mut ck = wg_kdf1(&hs.chaining_key, &e_r_pub);
    let mut h = blake2s_hash2(&hs.hash, &e_r_pub);

    let dh_ee = dh_checked(&hs.ephemeral_private, &e_r_pub)?;
    ck = wg_kdf1(&ck, &dh_ee);

    let dh_se = dh_checked(&initiator_static.private, &e_r_pub)?;
    ck = wg_kdf1(&ck, &dh_se);

    let (ck_next, tau, k_empty) = wg_kdf3(&ck, &hs.preshared_key);
    ck = ck_next;
    h = blake2s_hash2(&h, &tau);

    let dec_empty = chacha20::open(&k_empty, &[0u8; 12], &h, &response[44..60])?;
    if !dec_empty.is_empty() {
        return Err("WireGuard response encrypted payload not empty");
    }

    let (t_send, t_recv) = wg_kdf2(&ck, &[]);
    Ok(WgSession::new(hs.sender_index, responder_index, t_send, t_recv))
}

/// WireGuard peer configuration and live session counters on interface `wg0`.
#[allow(dead_code)]
#[derive(Clone)]
pub struct WgPeer {
    pub public_key: [u8; 32],
    pub preshared_key: [u8; 32],
    pub endpoint_ip: [u8; 4],
    pub endpoint_port: u16,
    pub allowed_ip: [u8; 4],
    pub allowed_prefix: u8,
    pub tx_bytes: u64,
    pub rx_bytes: u64,
    pub handshakes: u64,
    pub session: Option<WgSession>,
}

/// Public snapshot of a single peer attached to `wg0`.
#[allow(dead_code)]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct WgPeerInfo {
    pub public_key: [u8; 32],
    pub endpoint_ip: [u8; 4],
    pub endpoint_port: u16,
    pub allowed_ip: [u8; 4],
    pub allowed_prefix: u8,
    pub tx_bytes: u64,
    pub rx_bytes: u64,
    pub handshakes: u64,
    pub has_session: bool,
}

/// Snapshot of kernel WireGuard interface `wg0` state.
#[allow(dead_code)]
#[derive(Clone, Debug)]
pub struct WgStatus {
    pub up: bool,
    pub name: &'static str,
    pub local_ip: [u8; 4],
    pub listen_port: u16,
    pub public_key: [u8; 32],
    pub peer_count: usize,
    pub total_tx_bytes: u64,
    pub total_rx_bytes: u64,
    pub total_handshakes: u64,
    pub peers: Vec<WgPeerInfo>,
}

#[derive(Clone)]
struct WgInterfaceState {
    up: bool,
    local_ip: [u8; 4],
    listen_port: u16,
    keypair: WgKeypair,
    peers: Vec<WgPeer>,
}

impl WgInterfaceState {
    const fn uninitialized() -> Self {
        Self {
            up: false,
            local_ip: [0; 4],
            listen_port: WG_DEFAULT_PORT,
            keypair: WgKeypair {
                private: [0; 32],
                public: [0; 32],
            },
            peers: Vec::new(),
        }
    }
}

static WG0: TicketSpinLock<WgInterfaceState> =
    TicketSpinLock::with_level(WgInterfaceState::uninitialized(), LOCK_LEVEL_SUBSYSTEM, "wg0");

fn ip_matches_cidr(ip: [u8; 4], net: [u8; 4], prefix: u8) -> bool {
    if prefix == 0 {
        return true;
    }
    let bits = prefix.min(32);
    let mask = if bits == 32 {
        u32::MAX
    } else {
        !((1u32 << (32 - bits)) - 1)
    };
    let a = u32::from_be_bytes(ip);
    let b = u32::from_be_bytes(net);
    (a & mask) == (b & mask)
}

/// Initializes kernel WireGuard interface `wg0` with a freshly generated X25519 keypair.
#[allow(dead_code)]
pub fn init_interface(local_ip: [u8; 4], listen_port: u16) -> [u8; 32] {
    let kp = WgKeypair::generate();
    let mut st = WG0.lock();
    st.up = true;
    st.local_ip = local_ip;
    st.listen_port = if listen_port == 0 {
        WG_DEFAULT_PORT
    } else {
        listen_port
    };
    st.keypair = kp;
    st.peers.clear();
    kp.public
}

/// Initializes kernel WireGuard interface `wg0` using a caller-supplied 32-byte private key.
#[allow(dead_code)]
pub fn init_interface_with_key(
    local_ip: [u8; 4],
    listen_port: u16,
    private_key: [u8; 32],
) -> [u8; 32] {
    let kp = WgKeypair::from_private(private_key);
    let mut st = WG0.lock();
    st.up = true;
    st.local_ip = local_ip;
    st.listen_port = if listen_port == 0 {
        WG_DEFAULT_PORT
    } else {
        listen_port
    };
    st.keypair = kp;
    st.peers.clear();
    kp.public
}

/// Adds or updates a peer on `wg0`, returning its peer table index.
#[allow(dead_code)]
pub fn add_peer(
    public_key: [u8; 32],
    endpoint_ip: [u8; 4],
    endpoint_port: u16,
    allowed_ip: [u8; 4],
    allowed_prefix: u8,
) -> usize {
    let prefix = allowed_prefix.min(32);
    let mut st = WG0.lock();
    for (idx, p) in st.peers.iter_mut().enumerate() {
        if p.public_key == public_key {
            p.endpoint_ip = endpoint_ip;
            p.endpoint_port = endpoint_port;
            p.allowed_ip = allowed_ip;
            p.allowed_prefix = prefix;
            return idx;
        }
    }
    st.peers.push(WgPeer {
        public_key,
        preshared_key: [0; 32],
        endpoint_ip,
        endpoint_port,
        allowed_ip,
        allowed_prefix: prefix,
        tx_bytes: 0,
        rx_bytes: 0,
        handshakes: 0,
        session: None,
    });
    st.peers.len() - 1
}

/// Performs cryptokey routing (longest-prefix CIDR match) to locate the peer owning `dst_ip`.
#[allow(dead_code)]
pub fn lookup_peer_for_ip(dst_ip: [u8; 4]) -> Option<usize> {
    let st = WG0.lock();
    let mut best: Option<(usize, u8)> = None;
    for (idx, peer) in st.peers.iter().enumerate() {
        if ip_matches_cidr(dst_ip, peer.allowed_ip, peer.allowed_prefix) {
            match best {
                Some((_, best_pfx)) if peer.allowed_prefix <= best_pfx => {}
                _ => best = Some((idx, peer.allowed_prefix)),
            }
        }
    }
    best.map(|(idx, _)| idx)
}

/// Installs an established [`WgSession`] on `peer_idx` and increments its handshake counter.
#[allow(dead_code)]
pub fn install_peer_session(peer_idx: usize, session: WgSession) -> bool {
    let mut st = WG0.lock();
    let Some(peer) = st.peers.get_mut(peer_idx) else {
        return false;
    };
    peer.session = Some(session);
    peer.handshakes = peer.handshakes.wrapping_add(1);
    true
}

/// Encrypts a plaintext IP packet for `peer_idx` in Type 4 transport format and updates TX bytes.
#[allow(dead_code)]
pub fn encrypt_for_peer(peer_idx: usize, plaintext: &[u8]) -> Result<Vec<u8>, &'static str> {
    let mut st = WG0.lock();
    let Some(peer) = st.peers.get_mut(peer_idx) else {
        return Err("WireGuard peer index out of range");
    };
    let Some(ref mut sess) = peer.session else {
        return Err("WireGuard peer has no active session");
    };
    let pkt = sess.encrypt_transport(plaintext);
    peer.tx_bytes = peer.tx_bytes.wrapping_add(plaintext.len() as u64);
    Ok(pkt)
}

/// Decrypts an incoming Type 4 transport packet from `peer_idx` and updates RX bytes.
#[allow(dead_code)]
pub fn decrypt_from_peer(peer_idx: usize, packet: &[u8]) -> Result<Vec<u8>, &'static str> {
    let mut st = WG0.lock();
    let Some(peer) = st.peers.get_mut(peer_idx) else {
        return Err("WireGuard peer index out of range");
    };
    let Some(ref mut sess) = peer.session else {
        return Err("WireGuard peer has no active session");
    };
    let pt = sess.decrypt_transport(packet)?;
    peer.rx_bytes = peer.rx_bytes.wrapping_add(pt.len() as u64);
    Ok(pt)
}

/// Returns a status snapshot of kernel WireGuard interface `wg0` and all configured peers.
#[allow(dead_code)]
pub fn status() -> WgStatus {
    let st = WG0.lock();
    let mut total_tx = 0u64;
    let mut total_rx = 0u64;
    let mut total_hs = 0u64;
    let mut peers = Vec::with_capacity(st.peers.len());
    for p in &st.peers {
        total_tx = total_tx.wrapping_add(p.tx_bytes);
        total_rx = total_rx.wrapping_add(p.rx_bytes);
        total_hs = total_hs.wrapping_add(p.handshakes);
        peers.push(WgPeerInfo {
            public_key: p.public_key,
            endpoint_ip: p.endpoint_ip,
            endpoint_port: p.endpoint_port,
            allowed_ip: p.allowed_ip,
            allowed_prefix: p.allowed_prefix,
            tx_bytes: p.tx_bytes,
            rx_bytes: p.rx_bytes,
            handshakes: p.handshakes,
            has_session: p.session.is_some(),
        });
    }
    WgStatus {
        up: st.up,
        name: "wg0",
        local_ip: st.local_ip,
        listen_port: st.listen_port,
        public_key: st.keypair.public,
        peer_count: peers.len(),
        total_tx_bytes: total_tx,
        total_rx_bytes: total_rx,
        total_handshakes: total_hs,
        peers,
    }
}

/// Self-test verifying RFC 7693 BLAKE2s-256 vectors, full two-peer WireGuard Noise_IKpsk2
/// Type 1 -> Type 2 handshake key derivation, Type 4 IPv4 tunnel AEAD encryption/decryption,
/// 64-bit sliding anti-replay rejection, and Poly1305 1-bit tamper rejection.
#[allow(dead_code)]
pub fn self_test() -> bool {
    let saved = WG0.lock().clone();
    let ok = run_self_test();
    *WG0.lock() = saved;
    ok
}

fn run_self_test() -> bool {
    // 1. RFC 7693 BLAKE2s-256 test vectors: "" and "abc".
    let empty_digest = blake2s_256(&[], &[]);
    if key_hex(&empty_digest)
        != "69217a3079908094e11121d042354a7c1f55b6482ca1a51e1b250dfd1ed0eef9"
    {
        return false;
    }
    let abc_digest = blake2s_256(&[], b"abc");
    if key_hex(&abc_digest)
        != "508c5e8c327c14e2e1a72ba34eeb452f37458b209ed63a294d999b4c86675982"
    {
        return false;
    }

    // 2. Generate Initiator and Responder WireGuard keypairs & execute Type 1 -> Type 2 handshake.
    let initiator = WgKeypair::from_private([0x1Au8; 32]);
    let responder = WgKeypair::from_private([0x2Bu8; 32]);
    let init_eph = WgKeypair::from_private([0x3Cu8; 32]);
    let resp_eph = WgKeypair::from_private([0x4Du8; 32]);
    let psk = [0x5Eu8; 32];
    let tai64n = [0x40, 0x00, 0x00, 0x00, 0x67, 0x64, 0x10, 0x00, 0x00, 0x00, 0x00, 0x01];

    let Ok((hs_state, msg1)) = create_handshake_initiation_with_ephemeral(
        &initiator,
        &init_eph,
        &responder.public,
        &psk,
        0x1122_3344,
        tai64n,
    ) else {
        return false;
    };
    if msg1[0] != WG_MSG_INITIATION || msg1.len() != WG_INITIATION_LEN {
        return false;
    }

    let Ok((mut resp_sess, msg2)) = consume_initiation_create_response_with_ephemeral(
        &responder,
        &resp_eph,
        &initiator.public,
        &psk,
        0x5566_7788,
        &msg1,
    ) else {
        return false;
    };
    if msg2[0] != WG_MSG_RESPONSE || msg2.len() != WG_RESPONSE_LEN {
        return false;
    }

    let Ok(mut init_sess) = consume_handshake_response(&initiator, &hs_state, &msg2) else {
        return false;
    };

    // Confirm symmetric transport keys match in opposite directions and are non-zero.
    if !ct_eq(&init_sess.send_key, &resp_sess.recv_key)
        || !ct_eq(&init_sess.recv_key, &resp_sess.send_key)
        || is_all_zero_32(&init_sess.send_key)
        || is_all_zero_32(&init_sess.recv_key)
    {
        return false;
    }

    // 3. Encrypt & decrypt a real IPv4 payload packet in WireGuard Type 4 transport format.
    let ipv4_payload: [u8; 32] = [
        0x45, 0x00, 0x00, 0x20, 0x00, 0x01, 0x40, 0x00, 0x40, 0x11, 0x00, 0x00, // IPv4 hdr
        10, 10, 0, 1, // src 10.10.0.1
        10, 10, 0, 2, // dst 10.10.0.2
        b'W', b'M', b'O', b'S', b'-', b'W', b'G', b'0', b'-', b'V', b'P', b'N',
    ];
    let pkt0 = init_sess.encrypt_transport(&ipv4_payload);
    if pkt0[0] != WG_MSG_TRANSPORT_DATA || pkt0.len() != WG_TRANSPORT_HEADER_LEN + 32 + 16 {
        return false;
    }
    let Ok(dec0) = resp_sess.decrypt_transport(&pkt0) else {
        return false;
    };
    if dec0.as_slice() != ipv4_payload.as_slice() {
        return false;
    }

    // 4. Anti-replay window must reject replayed nonce 0, accept out-of-order (2 then 1),
    //    and reject replayed nonce 1.
    if resp_sess.decrypt_transport(&pkt0).is_ok() {
        return false;
    }
    let pkt1 = init_sess.encrypt_transport(b"packet-1");
    let pkt2 = init_sess.encrypt_transport(b"packet-2");
    if resp_sess.decrypt_transport(&pkt2).ok().as_deref() != Some(&b"packet-2"[..]) {
        return false;
    }
    if resp_sess.decrypt_transport(&pkt1).ok().as_deref() != Some(&b"packet-1"[..]) {
        return false;
    }
    if resp_sess.decrypt_transport(&pkt1).is_ok() {
        return false;
    }

    // 5. Poly1305 must reject a 1-bit tampered ciphertext AND must NOT advance the replay window.
    let pkt3 = init_sess.encrypt_transport(b"integrity-check");
    let mut tampered = pkt3.clone();
    tampered[WG_TRANSPORT_HEADER_LEN] ^= 0x01;
    if resp_sess.decrypt_transport(&tampered).is_ok() {
        return false;
    }
    if resp_sess.decrypt_transport(&pkt3).ok().as_deref() != Some(&b"integrity-check"[..]) {
        return false;
    }

    // 6. Verify reverse direction (Responder -> Initiator) and wg0 interface state + routing.
    let reply_pkt = resp_sess.encrypt_transport(b"pong-from-wg-responder");
    if init_sess.decrypt_transport(&reply_pkt).ok().as_deref()
        != Some(&b"pong-from-wg-responder"[..])
    {
        return false;
    }

    let pub_key = init_interface_with_key([10, 10, 0, 1], WG_DEFAULT_PORT, initiator.private);
    if pub_key != initiator.public {
        return false;
    }
    let peer_idx = add_peer(responder.public, [198, 51, 100, 1], 51820, [10, 10, 0, 0], 24);
    if lookup_peer_for_ip([10, 10, 0, 2]) != Some(peer_idx)
        || lookup_peer_for_ip([192, 168, 1, 1]).is_some()
    {
        return false;
    }
    if !install_peer_session(peer_idx, init_sess) {
        return false;
    }
    let Ok(wire_tx) = encrypt_for_peer(peer_idx, &ipv4_payload) else {
        return false;
    };
    if resp_sess.decrypt_transport(&wire_tx).ok().as_deref() != Some(ipv4_payload.as_slice()) {
        return false;
    }

    let st = status();
    st.up
        && st.name == "wg0"
        && st.local_ip == [10, 10, 0, 1]
        && st.listen_port == WG_DEFAULT_PORT
        && st.peer_count == 1
        && st.total_handshakes == 1
        && st.total_tx_bytes == ipv4_payload.len() as u64
}
