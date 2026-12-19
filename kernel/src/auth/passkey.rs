//! Pure-Rust `#![no_std]` FIDO2 / WebAuthn CTAP2 Platform Passkeys Authenticator.
//!
//! Generates CSPRNG-backed RFC 8032 Ed25519 credentials stored inside an IRQ-safe kernel table
//! (up to 32 resident passkeys), produces 37-byte WebAuthn `authenticatorData` assertions with
//! `UP|UV` flags and strictly monotonic signature counters, and verifies assertions against
//! relying-party hashes, challenge bindings, clone-detection counters, and Ed25519 signatures.

use alloc::string::String;
use alloc::vec::Vec;
use core::cell::UnsafeCell;
use core::sync::atomic::{compiler_fence, AtomicBool, Ordering};

use crate::crypto;
use crate::crypto::ed25519;
use crate::crypto::hmac::ct_eq;
use crate::crypto::sha256::{self, Sha256};

/// Maximum number of resident platform passkey credentials stored in the kernel table.
#[allow(dead_code)]
pub const MAX_PASSKEYS: usize = 32;

/// WebAuthn `authenticatorData` User Present (UP) flag bit (`0x01`).
#[allow(dead_code)]
pub const AUTH_FLAG_UP: u8 = 0x01;

/// WebAuthn `authenticatorData` User Verified (UV) flag bit (`0x04`).
#[allow(dead_code)]
pub const AUTH_FLAG_UV: u8 = 0x04;

/// Combined WebAuthn `UP | UV` flags (`0x05`) required for platform passkey assertions.
#[allow(dead_code)]
pub const AUTH_FLAGS_UP_UV: u8 = AUTH_FLAG_UP | AUTH_FLAG_UV;

/// Public metadata for a registered FIDO2 / WebAuthn platform passkey (never exposes private key material).
#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PasskeyCredential {
    pub cred_id: [u8; 16],
    pub rp_id: String,
    pub rp_id_hash: [u8; 32],
    pub user_name: String,
    pub pub_key: [u8; 32],
    pub sign_count: u32,
}

/// Signed WebAuthn CTAP2 assertion response bound to a relying party and challenge.
#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WebAuthnAssertion {
    pub cred_id: [u8; 16],
    /// `rp_id_hash (32) || flags (1, UP|UV) || sign_count_be (4)`.
    pub authenticator_data: [u8; 37],
    pub client_data_hash: [u8; 32],
    pub signature: [u8; 64],
}

struct StoredPasskey {
    cred_id: [u8; 16],
    rp_id: String,
    rp_id_hash: [u8; 32],
    user_name: String,
    priv_seed: [u8; 32],
    pub_key: [u8; 32],
    sign_count: u32,
}

impl StoredPasskey {
    fn to_public(&self) -> PasskeyCredential {
        PasskeyCredential {
            cred_id: self.cred_id,
            rp_id: self.rp_id.clone(),
            rp_id_hash: self.rp_id_hash,
            user_name: self.user_name.clone(),
            pub_key: self.pub_key,
            sign_count: self.sign_count,
        }
    }
}

impl Drop for StoredPasskey {
    fn drop(&mut self) {
        zeroize_32(&mut self.priv_seed);
    }
}

#[inline]
fn zeroize_32(buf: &mut [u8; 32]) {
    for b in buf.iter_mut() {
        unsafe {
            core::ptr::write_volatile(b, 0);
        }
    }
    compiler_fence(Ordering::SeqCst);
}

#[cfg(target_os = "none")]
#[inline]
fn irq_disable_save() -> bool {
    let rflags: u64;
    unsafe {
        core::arch::asm!("pushfq", "pop {}", out(reg) rflags, options(nomem, preserves_flags));
    }
    crate::arch::cpu::cli();
    (rflags & 0x200) != 0
}

#[cfg(not(target_os = "none"))]
#[inline]
fn irq_disable_save() -> bool {
    false
}

#[cfg(target_os = "none")]
#[inline]
fn irq_restore(saved_if: bool) {
    if saved_if {
        crate::arch::cpu::sti();
    }
}

#[cfg(not(target_os = "none"))]
#[inline]
fn irq_restore(_saved_if: bool) {}

struct PasskeyLock {
    locked: AtomicBool,
    inner: UnsafeCell<Option<Vec<StoredPasskey>>>,
}

unsafe impl Sync for PasskeyLock {}

static PASSKEYS: PasskeyLock = PasskeyLock {
    locked: AtomicBool::new(false),
    inner: UnsafeCell::new(None),
};

struct PasskeyGuard<'a> {
    lock: &'a PasskeyLock,
    saved_if: bool,
}

impl<'a> PasskeyGuard<'a> {
    fn acquire(lock: &'a PasskeyLock) -> Self {
        let saved_if = irq_disable_save();
        while lock
            .locked
            .compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            core::hint::spin_loop();
        }
        Self { lock, saved_if }
    }

    fn entries_mut(&mut self) -> &mut Vec<StoredPasskey> {
        let slot = unsafe { &mut *self.lock.inner.get() };
        slot.get_or_insert_with(Vec::new)
    }
}

impl Drop for PasskeyGuard<'_> {
    fn drop(&mut self) {
        self.lock.locked.store(false, Ordering::Release);
        irq_restore(self.saved_if);
    }
}

fn valid_rp_id(rp_id: &str) -> bool {
    !rp_id.is_empty()
        && rp_id.len() <= 128
        && rp_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_' | b':'))
}

fn valid_user_name(user_name: &str) -> bool {
    !user_name.is_empty()
        && user_name.len() <= 64
        && !user_name.bytes().any(|b| b < 0x20 || b == 0x7F)
}

/// Streams RFC 4648 §5 unpadded base64url encoding of `input` directly into `hasher`.
fn hash_base64url(hasher: &mut Sha256, input: &[u8]) {
    const TABLE: &[u8; 64] =
        b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut i = 0usize;
    while i + 3 <= input.len() {
        let b0 = input[i];
        let b1 = input[i + 1];
        let b2 = input[i + 2];
        let out = [
            TABLE[(b0 >> 2) as usize],
            TABLE[(((b0 & 0x03) << 4) | (b1 >> 4)) as usize],
            TABLE[(((b1 & 0x0F) << 2) | (b2 >> 6)) as usize],
            TABLE[(b2 & 0x3F) as usize],
        ];
        hasher.update(&out);
        i += 3;
    }
    let rem = input.len() - i;
    if rem == 1 {
        let b0 = input[i];
        let out = [TABLE[(b0 >> 2) as usize], TABLE[((b0 & 0x03) << 4) as usize]];
        hasher.update(&out);
    } else if rem == 2 {
        let b0 = input[i];
        let b1 = input[i + 1];
        let out = [
            TABLE[(b0 >> 2) as usize],
            TABLE[(((b0 & 0x03) << 4) | (b1 >> 4)) as usize],
            TABLE[((b1 & 0x0F) << 2) as usize],
        ];
        hasher.update(&out);
    }
}

/// Computes `SHA-256(CollectedClientData)` for a WebAuthn `webauthn.get` assertion.
fn compute_client_data_hash(rp_id: &str, challenge: &[u8]) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(b"{\"type\":\"webauthn.get\",\"challenge\":\"");
    hash_base64url(&mut hasher, challenge);
    hasher.update(b"\",\"origin\":\"https://");
    hasher.update(rp_id.as_bytes());
    hasher.update(b"\"}");
    hasher.finalize()
}

#[inline]
fn build_authenticator_data(rp_id_hash: &[u8; 32], flags: u8, sign_count: u32) -> [u8; 37] {
    let mut auth = [0u8; 37];
    auth[0..32].copy_from_slice(rp_id_hash);
    auth[32] = flags;
    auth[33..37].copy_from_slice(&sign_count.to_be_bytes());
    auth
}

#[inline]
fn build_signed_payload(auth_data: &[u8; 37], client_data_hash: &[u8; 32]) -> [u8; 69] {
    let mut msg = [0u8; 69];
    msg[0..37].copy_from_slice(auth_data);
    msg[37..69].copy_from_slice(client_data_hash);
    msg
}

/// Creates a new CSPRNG-backed Ed25519 platform passkey for `(rp_id, user_name)` and stores it in the IRQ-safe table.
#[allow(dead_code)]
pub fn create_passkey(rp_id: &str, user_name: &str) -> Result<PasskeyCredential, &'static str> {
    if !valid_rp_id(rp_id) {
        return Err("Invalid relying party ID (1..=128 ASCII [A-Za-z0-9._:-])");
    }
    if !valid_user_name(user_name) {
        return Err("Invalid user name (1..=64 printable characters)");
    }

    let mut priv_seed = [0u8; 32];
    crypto::csprng_fill(&mut priv_seed);
    let pub_key = ed25519::public_key(&priv_seed);

    let mut cred_id = [0u8; 16];
    crypto::csprng_fill(&mut cred_id);
    let rp_id_hash = sha256::digest(rp_id.as_bytes());

    let mut guard = PasskeyGuard::acquire(&PASSKEYS);
    let entries = guard.entries_mut();

    while entries.iter().any(|e| ct_eq(&e.cred_id, &cred_id)) {
        let rehashed = sha256::digest(&cred_id);
        cred_id.copy_from_slice(&rehashed[0..16]);
    }

    let stored = StoredPasskey {
        cred_id,
        rp_id: String::from(rp_id),
        rp_id_hash,
        user_name: String::from(user_name),
        priv_seed,
        pub_key,
        sign_count: 0,
    };
    zeroize_32(&mut priv_seed);

    let public = stored.to_public();
    if let Some(existing) = entries
        .iter_mut()
        .find(|e| e.rp_id == rp_id && e.user_name == user_name)
    {
        *existing = stored;
    } else {
        if entries.len() >= MAX_PASSKEYS {
            drop(stored);
            return Err("Passkey table full (max 32 credentials)");
        }
        entries.push(stored);
    }

    Ok(public)
}

/// Signs a WebAuthn assertion for `rp_id` over `challenge` using the resident Ed25519 passkey.
#[allow(dead_code)]
pub fn sign_assertion(rp_id: &str, challenge: &[u8]) -> Result<WebAuthnAssertion, &'static str> {
    if !valid_rp_id(rp_id) {
        return Err("Invalid relying party ID");
    }
    if challenge.is_empty() {
        return Err("Challenge cannot be empty");
    }

    let rp_id_hash = sha256::digest(rp_id.as_bytes());

    let (cred_id, stored_rp_hash, mut priv_seed, next_count) = {
        let mut guard = PasskeyGuard::acquire(&PASSKEYS);
        let entries = guard.entries_mut();
        let entry = entries
            .iter_mut()
            .rev()
            .find(|e| ct_eq(&e.rp_id_hash, &rp_id_hash) && e.rp_id == rp_id)
            .ok_or("No passkey credential registered for relying party")?;
        let next = entry
            .sign_count
            .checked_add(1)
            .ok_or("Passkey signature counter exhausted")?;
        entry.sign_count = next;
        (entry.cred_id, entry.rp_id_hash, entry.priv_seed, next)
    };

    let authenticator_data =
        build_authenticator_data(&stored_rp_hash, AUTH_FLAGS_UP_UV, next_count);
    let client_data_hash = compute_client_data_hash(rp_id, challenge);
    let signed_payload = build_signed_payload(&authenticator_data, &client_data_hash);
    let signature = ed25519::sign(&priv_seed, &signed_payload);
    zeroize_32(&mut priv_seed);

    Ok(WebAuthnAssertion {
        cred_id,
        authenticator_data,
        client_data_hash,
        signature,
    })
}

/// Verifies a WebAuthn assertion's `rp_id_hash`, `UP|UV` flags, strictly monotonic `sign_count`,
/// `client_data_hash`, and RFC 8032 Ed25519 signature.
#[allow(dead_code)]
pub fn verify_assertion(
    rp_id: &str,
    challenge: &[u8],
    pub_key: &[u8; 32],
    assertion: &WebAuthnAssertion,
    prev_sign_count: u32,
) -> bool {
    if !valid_rp_id(rp_id) || challenge.is_empty() {
        return false;
    }

    let expected_rp_hash = sha256::digest(rp_id.as_bytes());
    if !ct_eq(&assertion.authenticator_data[0..32], &expected_rp_hash) {
        return false;
    }

    let flags = assertion.authenticator_data[32];
    if (flags & AUTH_FLAGS_UP_UV) != AUTH_FLAGS_UP_UV {
        return false;
    }

    let sign_count = u32::from_be_bytes([
        assertion.authenticator_data[33],
        assertion.authenticator_data[34],
        assertion.authenticator_data[35],
        assertion.authenticator_data[36],
    ]);
    if sign_count <= prev_sign_count {
        return false;
    }

    let expected_client_hash = compute_client_data_hash(rp_id, challenge);
    if !ct_eq(&assertion.client_data_hash, &expected_client_hash) {
        return false;
    }

    let signed_payload =
        build_signed_payload(&assertion.authenticator_data, &assertion.client_data_hash);
    ed25519::verify(pub_key, &signed_payload, &assertion.signature)
}

/// Returns public metadata for all resident platform passkeys.
#[allow(dead_code)]
pub fn list_passkeys() -> Vec<PasskeyCredential> {
    let mut guard = PasskeyGuard::acquire(&PASSKEYS);
    guard.entries_mut().iter().map(StoredPasskey::to_public).collect()
}

/// Removes a resident passkey by 16-byte credential ID and zeroizes its private key seed.
#[allow(dead_code)]
pub fn delete_passkey(cred_id: &[u8; 16]) -> bool {
    let mut guard = PasskeyGuard::acquire(&PASSKEYS);
    let entries = guard.entries_mut();
    if let Some(pos) = entries.iter().position(|e| ct_eq(&e.cred_id, cred_id)) {
        entries.remove(pos);
        true
    } else {
        false
    }
}

/// Runs end-to-end FIDO2/WebAuthn self-test (create, sign, verify, replay rejection, wrong RP rejection, cleanup).
#[allow(dead_code)]
pub fn passkey_selftest() -> bool {
    const TEST_RP: &str = "selftest.wmos.local";
    const TEST_USER: &str = "wmos-selftest";
    const CHALLENGE_1: &[u8] = b"wmos-webauthn-selftest-challenge-01";
    const CHALLENGE_2: &[u8] = b"wmos-webauthn-selftest-challenge-02";

    let initial_len = list_passkeys().len();
    let Ok(cred) = create_passkey(TEST_RP, TEST_USER) else {
        return false;
    };

    let ok = (|| -> bool {
        if cred.rp_id != TEST_RP
            || cred.user_name != TEST_USER
            || cred.sign_count != 0
            || !ct_eq(&cred.rp_id_hash, &sha256::digest(TEST_RP.as_bytes()))
        {
            return false;
        }
        if !list_passkeys().iter().any(|c| ct_eq(&c.cred_id, &cred.cred_id)) {
            return false;
        }

        let Ok(a1) = sign_assertion(TEST_RP, CHALLENGE_1) else {
            return false;
        };
        if !ct_eq(&a1.cred_id, &cred.cred_id) || a1.authenticator_data[32] != AUTH_FLAGS_UP_UV {
            return false;
        }
        let sc1 = u32::from_be_bytes([
            a1.authenticator_data[33],
            a1.authenticator_data[34],
            a1.authenticator_data[35],
            a1.authenticator_data[36],
        ]);
        if sc1 != 1 {
            return false;
        }

        // Valid assertion with prev_sign_count=0 must PASS.
        if !verify_assertion(TEST_RP, CHALLENGE_1, &cred.pub_key, &a1, 0) {
            return false;
        }
        // Replay with equal or higher prev_sign_count must be REJECTED (clone detection).
        if verify_assertion(TEST_RP, CHALLENGE_1, &cred.pub_key, &a1, 1) {
            return false;
        }
        if verify_assertion(TEST_RP, CHALLENGE_1, &cred.pub_key, &a1, 2) {
            return false;
        }
        // Wrong relying party ID must be REJECTED.
        if verify_assertion("evil.example.org", CHALLENGE_1, &cred.pub_key, &a1, 0) {
            return false;
        }
        // Wrong challenge must be REJECTED.
        if verify_assertion(TEST_RP, CHALLENGE_2, &cred.pub_key, &a1, 0) {
            return false;
        }
        // Tampered signature must be REJECTED.
        let mut bad_sig = a1.clone();
        bad_sig.signature[0] ^= 0x01;
        if verify_assertion(TEST_RP, CHALLENGE_1, &cred.pub_key, &bad_sig, 0) {
            return false;
        }
        // Missing UV flag must be REJECTED.
        let mut bad_flags = a1;
        bad_flags.authenticator_data[32] &= !AUTH_FLAG_UV;
        if verify_assertion(TEST_RP, CHALLENGE_1, &cred.pub_key, &bad_flags, 0) {
            return false;
        }

        // Second assertion must increment sign_count monotonically and verify against prev=1.
        let Ok(a2) = sign_assertion(TEST_RP, CHALLENGE_2) else {
            return false;
        };
        let sc2 = u32::from_be_bytes([
            a2.authenticator_data[33],
            a2.authenticator_data[34],
            a2.authenticator_data[35],
            a2.authenticator_data[36],
        ]);
        sc2 == 2 && verify_assertion(TEST_RP, CHALLENGE_2, &cred.pub_key, &a2, 1)
    })();

    let removed = delete_passkey(&cred.cred_id);
    let after = list_passkeys();
    let cleaned = removed
        && after.len() == initial_len
        && !after.iter().any(|c| ct_eq(&c.cred_id, &cred.cred_id));

    ok && cleaned
}
