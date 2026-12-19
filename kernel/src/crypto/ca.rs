//! Commercial WebPKI Root CA trust store and X.509 certificate chain verification engine.
//!
//! Ships built-in SHA-256 trust anchors for major global WebPKI Root CAs (ISRG Root X1,
//! DigiCert Global Root G2, Google Trust Services Root R1, GlobalSign Root CA) and
//! persists custom enterprise / Ed25519 Root CAs in `/disk/ca_roots.cfg`.

use alloc::string::String;
use alloc::vec::Vec;
use core::arch::asm;
use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicBool, Ordering};

use crate::arch::cpu;
use crate::crypto::{ed25519, p256, rsa};
use crate::crypto::x509::{CertSigAlg, X509Info};
use crate::fs;
use crate::serial_println;

const CA_DISK_PATH: &str = "disk/ca_roots.cfg";

/// Built-in commercial WebPKI Root CA SHA-256 DER trust anchors.
const BUILTIN_ROOTS: [(&str, &str); 4] = [
    (
        "ISRG Root X1",
        "96bcec06264976f37460779acf28c5a7cfe8a3c0aae11a8ffcee05c0bddf08c6",
    ),
    (
        "DigiCert Global Root G2",
        "cb3ccbb76031e5e0138f8dd39a23f9de47ffc35e43c1144cea27d46a5ab1cb5f",
    ),
    (
        "GTS Root R1",
        "d947432abde7b6fa90fc2e6b59101b1280e0e1c7e4e40fa3c6887fff57a7f4cf",
    ),
    (
        "GlobalSign Root CA",
        "ebd41040e4bb3ec742c9e381d31ef2a41a48b6685c96e7cef3c1df6cd4331c99",
    ),
];

#[derive(Clone)]
pub struct RootCa {
    pub name: String,
    pub sha256_hex: String,
    pub ed25519_pub: Option<[u8; 32]>,
    pub builtin: bool,
}

#[derive(Clone)]
pub struct ChainTrustResult {
    pub trusted: bool,
    pub matched_ca: Option<String>,
    pub sig_verified_ed25519: bool,
    pub sig_verified: bool,
    pub sig_alg: &'static str,
    pub chain_len: usize,
}

struct CaStoreLock {
    locked: AtomicBool,
    custom: UnsafeCell<Option<Vec<RootCa>>>,
}

unsafe impl Sync for CaStoreLock {}

static CA_STORE: CaStoreLock = CaStoreLock {
    locked: AtomicBool::new(false),
    custom: UnsafeCell::new(None),
};

struct CaGuard<'a> {
    lock: &'a CaStoreLock,
    saved_if: bool,
}

impl<'a> CaGuard<'a> {
    fn acquire(lock: &'a CaStoreLock) -> Self {
        let rflags: u64;
        unsafe {
            asm!("pushfq", "pop {}", out(reg) rflags, options(nomem, preserves_flags));
        }
        let saved_if = (rflags & 0x200) != 0;
        cpu::cli();
        while lock
            .locked
            .compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            core::hint::spin_loop();
        }
        Self { lock, saved_if }
    }

    fn custom_mut(&mut self) -> &mut Vec<RootCa> {
        let slot = unsafe { &mut *self.lock.custom.get() };
        slot.get_or_insert_with(Vec::new)
    }
}

impl Drop for CaGuard<'_> {
    fn drop(&mut self) {
        self.lock.locked.store(false, Ordering::Release);
        if self.saved_if {
            cpu::sti();
        }
    }
}

/// Loads persisted custom enterprise Root CAs from `/disk/ca_roots.cfg`.
pub fn load_from_disk() {
    let Some(bytes) = fs::read(CA_DISK_PATH) else {
        return;
    };
    let text = String::from_utf8_lossy(&bytes);
    let mut g = CaGuard::acquire(&CA_STORE);
    let list = g.custom_mut();
    list.clear();
    for line in text.lines() {
        let t = line.trim();
        if t.is_empty() || t.starts_with('#') {
            continue;
        }
        let mut parts = t.split('|');
        let Some(name) = parts.next() else { continue };
        let Some(fp) = parts.next() else { continue };
        let pub_str = parts.next().unwrap_or("-");
        let name_c = name.trim();
        let fp_c = fp.trim().to_ascii_lowercase();
        if name_c.is_empty() || fp_c.len() != 64 || !fp_c.bytes().all(|b| b.is_ascii_hexdigit()) {
            continue;
        }
        let ed_pub = if pub_str.trim() == "-" || pub_str.trim().is_empty() {
            None
        } else {
            ed25519::parse_hex::<32>(pub_str)
        };
        list.push(RootCa {
            name: String::from(name_c),
            sha256_hex: fp_c,
            ed25519_pub: ed_pub,
            builtin: false,
        });
    }
}

fn save_to_disk(custom: &[RootCa]) {
    if !fs::is_disk_mounted() || fs::is_disk_readonly() {
        return;
    }
    let mut out = String::from("# WMOS WebPKI Custom Enterprise Root CAs (name|sha256|ed25519_pub)\n");
    for ca in custom {
        out.push_str(&ca.name);
        out.push('|');
        out.push_str(&ca.sha256_hex);
        out.push('|');
        if let Some(pk) = ca.ed25519_pub {
            out.push_str(&ed25519::hex_encode(&pk));
        } else {
            out.push('-');
        }
        out.push('\n');
    }
    let _ = fs::write(CA_DISK_PATH, out.as_bytes());
}

/// Returns all trusted Root CAs (built-in commercial WebPKI roots + custom enterprise roots).
pub fn list() -> Vec<RootCa> {
    let mut out = Vec::with_capacity(BUILTIN_ROOTS.len() + 4);
    for (name, fp) in BUILTIN_ROOTS {
        out.push(RootCa {
            name: String::from(name),
            sha256_hex: String::from(fp),
            ed25519_pub: None,
            builtin: true,
        });
    }
    let mut g = CaGuard::acquire(&CA_STORE);
    out.extend(g.custom_mut().iter().cloned());
    out
}

/// Installs or updates a custom Enterprise Root CA (with optional 32-byte Ed25519 public key).
pub fn add_custom(
    name: &str,
    sha256_hex: &str,
    ed25519_pub_hex: Option<&str>,
) -> Result<(), &'static str> {
    let clean_name = name.trim();
    let clean_fp = sha256_hex.trim().to_ascii_lowercase();
    if clean_name.is_empty()
        || clean_name.contains('|')
        || clean_fp.len() != 64
        || !clean_fp.bytes().all(|b| b.is_ascii_hexdigit())
    {
        return Err("Usage: ca add <name> <64-hex-sha256> [64-hex-ed25519-pub]");
    }
    let ed_pub = match ed25519_pub_hex {
        Some(s) if !s.trim().is_empty() && s.trim() != "-" => {
            Some(ed25519::parse_hex::<32>(s).ok_or("Malformed 64-hex Ed25519 public key")?)
        }
        _ => None,
    };

    let snapshot = {
        let mut g = CaGuard::acquire(&CA_STORE);
        let list = g.custom_mut();
        if let Some(existing) = list
            .iter_mut()
            .find(|c| c.name.eq_ignore_ascii_case(clean_name))
        {
            existing.sha256_hex = clean_fp.clone();
            existing.ed25519_pub = ed_pub;
        } else {
            if list.len() >= 16 {
                return Err("Custom CA store full (max 16)");
            }
            list.push(RootCa {
                name: String::from(clean_name),
                sha256_hex: clean_fp.clone(),
                ed25519_pub: ed_pub,
                builtin: false,
            });
        }
        list.clone()
    };
    save_to_disk(&snapshot);
    serial_println!(
        "[wmos] ca add name={} fp={} ed25519={}",
        clean_name,
        &clean_fp[..16],
        ed_pub.is_some()
    );
    Ok(())
}

/// Removes a custom Root CA by name.
pub fn remove_custom(name: &str) -> bool {
    let clean = name.trim();
    let (removed, snapshot) = {
        let mut g = CaGuard::acquire(&CA_STORE);
        let list = g.custom_mut();
        let before = list.len();
        list.retain(|c| !c.name.eq_ignore_ascii_case(clean));
        (list.len() < before, list.clone())
    };
    if removed {
        save_to_disk(&snapshot);
        serial_println!("[wmos] ca rm name={} ok", clean);
    }
    removed
}

fn verify_ed25519_cert_sig(child: &X509Info, issuer_pub: &[u8; 32]) -> bool {
    if !child.sig_alg_ed25519 || child.tbs_der.is_empty() || child.sig_bytes.len() != 64 {
        return false;
    }
    let mut sig = [0u8; 64];
    sig.copy_from_slice(&child.sig_bytes[..64]);
    ed25519::verify(issuer_pub, &child.tbs_der, &sig)
}

/// Cryptographically verifies `child`'s X.509 signature using `parent`'s SPKI (Ed25519, RSA-PKCS1/PSS-SHA256, or ECDSA-P256-SHA256).
/// Returns `Some((alg_name, ok))` if a matching issuer public key is available, or `None` if unsupported.
fn verify_cert_sig_with_parent(
    child: &X509Info,
    parent: &X509Info,
    ca_ed25519: Option<[u8; 32]>,
) -> Option<(&'static str, bool)> {
    if child.tbs_der.is_empty() || child.sig_bytes.is_empty() {
        return None;
    }
    match child.sig_alg {
        CertSigAlg::Ed25519 => {
            let pk = ca_ed25519.or(parent.ed25519_pubkey)?;
            Some(("ed25519", verify_ed25519_cert_sig(child, &pk)))
        }
        CertSigAlg::RsaPkcs1Sha256 => {
            let (ref n, ref e) = parent.rsa_pubkey.as_ref()?;
            Some((
                "rsa-pkcs1-sha256",
                rsa::verify_pkcs1v15_sha256(n, e, &child.tbs_der, &child.sig_bytes),
            ))
        }
        CertSigAlg::RsaPssSha256 => {
            let (ref n, ref e) = parent.rsa_pubkey.as_ref()?;
            Some((
                "rsa-pss-sha256",
                rsa::verify_pss_sha256(n, e, &child.tbs_der, &child.sig_bytes),
            ))
        }
        CertSigAlg::EcdsaP256Sha256 => {
            let pk = parent.p256_pubkey.as_ref()?;
            Some((
                "ecdsa-p256-sha256",
                p256::verify_ecdsa_sha256(pk, &child.tbs_der, &child.sig_bytes),
            ))
        }
        CertSigAlg::Unknown => None,
    }
}

/// Verifies a parsed TLS X.509 certificate chain against the trusted WebPKI & Enterprise Root CA store.
pub fn verify_chain(chain: &[X509Info]) -> ChainTrustResult {
    let chain_len = chain.len();
    if chain_len == 0 {
        return ChainTrustResult {
            trusted: false,
            matched_ca: None,
            sig_verified_ed25519: false,
            sig_verified: false,
            sig_alg: "none",
            chain_len: 0,
        };
    }

    let roots = list();
    let leaf = &chain[0];

    // 1. Check if any certificate in the presented chain matches a trusted Root CA SHA-256 fingerprint
    for (idx, cert) in chain.iter().enumerate() {
        if let Some(ca) = roots
            .iter()
            .find(|r| r.sha256_hex.eq_ignore_ascii_case(&cert.fingerprint_sha256))
        {
            if idx == 0 {
                // Leaf itself is a trusted root anchor
                let (sig_alg, sig_ok) =
                    verify_cert_sig_with_parent(leaf, cert, ca.ed25519_pub).unwrap_or(("none", false));
                return ChainTrustResult {
                    trusted: true,
                    matched_ca: Some(ca.name.clone()),
                    sig_verified_ed25519: sig_alg == "ed25519" && sig_ok,
                    sig_verified: sig_ok,
                    sig_alg,
                    chain_len,
                };
            }

            // Validate issuer-to-subject linkage and cryptographic signatures (Ed25519 / RSA / P-256) along chain[0..=idx]
            let mut chain_ok = true;
            let mut all_ed_ok = true;
            let mut any_ed_sig = false;
            let mut all_crypto_ok = true;
            let mut any_crypto_sig = false;
            let mut leaf_sig_alg = "none";

            for step in 0..idx {
                let child = &chain[step];
                let parent = &chain[step + 1];
                if !child.issuer_cn.is_empty()
                    && !parent.subject_cn.is_empty()
                    && !child.issuer_cn.eq_ignore_ascii_case(&parent.subject_cn)
                {
                    chain_ok = false;
                    break;
                }
                let ca_ed = if step + 1 == idx { ca.ed25519_pub } else { None };
                match verify_cert_sig_with_parent(child, parent, ca_ed) {
                    Some((alg, ok)) => {
                        any_crypto_sig = true;
                        if step == 0 {
                            leaf_sig_alg = alg;
                        }
                        if alg == "ed25519" {
                            any_ed_sig = true;
                        } else {
                            all_ed_ok = false;
                        }
                        if !ok {
                            chain_ok = false;
                            all_crypto_ok = false;
                            all_ed_ok = false;
                            break;
                        }
                    }
                    None => {
                        all_crypto_ok = false;
                        all_ed_ok = false;
                    }
                }
            }

            if chain_ok {
                return ChainTrustResult {
                    trusted: true,
                    matched_ca: Some(ca.name.clone()),
                    sig_verified_ed25519: any_ed_sig && all_ed_ok,
                    sig_verified: any_crypto_sig && all_crypto_ok,
                    sig_alg: leaf_sig_alg,
                    chain_len,
                };
            }
        }
    }

    // 2. Direct cryptographic Ed25519 verification against any registered Enterprise Root CA public key
    //    (covers TLS servers presenting only the leaf cert without sending the root cert on the wire)
    if leaf.sig_alg_ed25519 {
        for ca in &roots {
            if let Some(pk) = ca.ed25519_pub {
                if verify_ed25519_cert_sig(leaf, &pk) {
                    return ChainTrustResult {
                        trusted: true,
                        matched_ca: Some(ca.name.clone()),
                        sig_verified_ed25519: true,
                        sig_verified: true,
                        sig_alg: "ed25519",
                        chain_len,
                    };
                }
            }
        }
    }

    ChainTrustResult {
        trusted: false,
        matched_ca: None,
        sig_verified_ed25519: false,
        sig_verified: false,
        sig_alg: "none",
        chain_len,
    }
}
