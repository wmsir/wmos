//! Pure-Rust `#![no_std]` commercial cryptography suite (SHA-256, SHA-512, Ed25519, RSA-2048/4096 PKCS#1 v1.5 & PSS, NIST P-256 ECDSA, HMAC/HKDF/PBKDF2, X25519, ChaCha20-Poly1305, AES-128-GCM, X.509, WebPKI CA, CSPRNG).

pub mod aes_gcm;
pub mod ca;
pub mod chacha20;
pub mod ed25519;
pub mod hmac;
pub mod p256;
pub mod rsa;
pub mod sha256;
pub mod sha512;
pub mod x25519;
pub mod x509;

use core::sync::atomic::{AtomicU64, Ordering};

use crate::arch::{cpu, pit, rtc};

static CSPRNG_COUNTER: AtomicU64 = AtomicU64::new(1);

/// Fills `dst` with cryptographically mixed pseudorandom bytes (SHA-256 CTR DRBG).
pub fn csprng_fill(dst: &mut [u8]) {
    let mut off = 0usize;
    while off < dst.len() {
        let ctr = CSPRNG_COUNTER.fetch_add(1, Ordering::Relaxed);
        let tsc = cpu::rdtsc();
        let ticks = pit::ticks();
        let unix = rtc::unix_timestamp() as u64;
        let net_ip = crate::net::config().ip;
        let free_frames = crate::mem::pmm::stats().free_frames;

        let mut h = sha256::Sha256::new();
        h.update(b"WMOS-CSPRNG-v18");
        h.update(&ctr.to_le_bytes());
        h.update(&tsc.to_le_bytes());
        h.update(&ticks.to_le_bytes());
        h.update(&unix.to_le_bytes());
        h.update(&net_ip);
        h.update(&free_frames.to_le_bytes());
        let block = h.finalize();

        let take = (dst.len() - off).min(32);
        dst[off..off + take].copy_from_slice(&block[..take]);
        off += take;
    }
}

/// Runs boot-time RFC/NIST test vectors across SHA-256, SHA-512, Ed25519, RSA-2048, P-256 ECDSA, HKDF, X25519, ChaCha20-Poly1305, and AES-128-GCM.
pub fn self_test_all() -> bool {
    sha256::self_test()
        && sha512::self_test()
        && ed25519::self_test()
        && rsa::self_test()
        && p256::self_test()
        && hmac::self_test()
        && x25519::self_test()
        && chacha20::self_test()
        && aes_gcm::self_test()
}
