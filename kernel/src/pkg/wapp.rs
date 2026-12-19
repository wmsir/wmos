//! Signed Commercial `.wapp` Application Package Format (`pkg/wapp.rs`).
//!
//! Binary layout (`WMOS-WAPP1`):
//!   - `[0..8]`   Magic `b"WMOSWAPP"`
//!   - `[8..12]`  `manifest_len` (LE u32)
//!   - `[12..16]` `payload_len` (LE u32)
//!   - `[16..80]` RFC 8032 Ed25519 signature over `SHA-256("WMOS-WAPP1:" || manifest_len || payload_len || manifest || payload)`
//!   - `[80..]`   UTF-8 `manifest` (`id`, `name`, `version`, `runtime`, `permissions`) followed by ELF64 or Wasm payload.
//!
//! Two-Tier Developer PKI (`WMOS-DEV-CERT1`):
//!   - WMOS Store Root CA Ed25519 key signs `WmosDevCert` over
//!     `"WMOS-DEV-CERT1:" || dev_id || dev_pub || issued_year(LE u16) || expires_year(LE u16)`.
//!   - Developers sign `.wapp` package digests with their certified Ed25519 private key.
//!   - `verify_wapp_chain` enforces Root CA trust, developer revocation list checks, and Ed25519 signature validation.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use crate::arch::sync::{TicketSpinLock, LOCK_LEVEL_SUBSYSTEM};
use crate::auth::keychain;
use crate::crypto::{ed25519, sha256};
use crate::fs;
use crate::serial_println;
use crate::user::elf::{self, SandboxPolicy};
use crate::user::proc;
use crate::user::wasm::WasmModule;

const WAPP_MAGIC: &[u8; 8] = b"WMOSWAPP";
const WAPP_HDR_LEN: usize = 80;
const APPS_DIR: &str = "disk/apps";
const DEV_CERT_DOMAIN: &[u8] = b"WMOS-DEV-CERT1:";

/// Embedded WMOS Store Root CA Ed25519 seed (signs `WmosDevCert` developer certificates).
const WMOS_STORE_ROOT_CA_SEED: [u8; 32] = [
    0x57, 0x4D, 0x4F, 0x53, 0x52, 0x4F, 0x4F, 0x54,
    0x43, 0x41, 0x56, 0x31, 0x20, 0x26, 0xA7, 0xB8,
    0xC9, 0xDA, 0xEB, 0xFC, 0x0D, 0x1E, 0x2F, 0x3A,
    0x4B, 0x5C, 0x6D, 0x7E, 0x8F, 0x90, 0xA1, 0xB2,
];

/// Embedded WMOS Developer Signing Key (Ed25519 RFC 8032 seed for on-device `wapp pack` & verification).
const WMOS_DEV_SIGNING_SEED: [u8; 32] = [
    0x57, 0x4D, 0x4F, 0x53, 0x38, 0x00, 0xA1, 0xB2,
    0xC3, 0xD4, 0xE5, 0xF6, 0x19, 0x28, 0x37, 0x46,
    0x55, 0x64, 0x73, 0x82, 0x91, 0xA0, 0xAF, 0xBE,
    0xCD, 0xDC, 0xEB, 0xFA, 0x01, 0x12, 0x23, 0x34,
];

/// Two-tier Ed25519 Developer Certificate issued by the WMOS Store Root CA.
#[derive(Clone, Debug, PartialEq, Eq)]
#[allow(dead_code)]
pub struct WmosDevCert {
    pub dev_id: String,
    pub dev_pub: [u8; 32],
    pub issued_year: u16,
    pub expires_year: u16,
    pub root_sig: [u8; 64],
}

/// IRQ-safe global developer certificate revocation list (normalized lowercase `dev_id`s).
static REVOKED_DEVS: TicketSpinLock<Vec<String>> =
    TicketSpinLock::with_level(Vec::new(), LOCK_LEVEL_SUBSYSTEM, "wapp_revocations");

#[derive(Clone)]
pub struct WappMeta {
    pub id: String,
    pub name: String,
    pub version: String,
    pub runtime: String, // "elf" or "wasm"
    pub permissions: Vec<String>,
    pub payload_bytes: usize,
    pub sig_prefix: String,
}

fn wapp_digest(manifest_len: u32, payload_len: u32, manifest: &[u8], payload: &[u8]) -> [u8; 32] {
    let mut h = sha256::Sha256::new();
    h.update(b"WMOS-WAPP1:");
    h.update(&manifest_len.to_le_bytes());
    h.update(&payload_len.to_le_bytes());
    h.update(manifest);
    h.update(payload);
    h.finalize()
}

fn dev_public_key() -> [u8; 32] {
    ed25519::public_key(&WMOS_DEV_SIGNING_SEED)
}

fn parse_manifest(text: &str, payload_bytes: usize, sig: &[u8; 64]) -> Result<WappMeta, &'static str> {
    let mut id = String::new();
    let mut name = String::new();
    let mut version = String::from("1.0.0");
    let mut runtime = String::from("elf");
    let mut permissions = Vec::new();

    for line in text.lines() {
        let t = line.trim();
        if t.is_empty() || t.starts_with('#') {
            continue;
        }
        if let Some((k, v)) = t.split_once('=') {
            let val = v.trim();
            match k.trim() {
                "id" => id = String::from(val),
                "name" => name = String::from(val),
                "version" => version = String::from(val),
                "runtime" => runtime = String::from(val),
                "permissions" => {
                    for p in val.split(',') {
                        let c = p.trim().to_ascii_lowercase();
                        if !c.is_empty() {
                            permissions.push(c);
                        }
                    }
                }
                _ => {}
            }
        }
    }
    if id.is_empty() {
        return Err("Invalid .wapp manifest (missing id)");
    }
    if name.is_empty() {
        name = id.clone();
    }
    let sig_prefix = ed25519::hex_encode(&sig[..8]);
    Ok(WappMeta {
        id,
        name,
        version,
        runtime,
        permissions,
        payload_bytes,
        sig_prefix,
    })
}

/// Packs an ELF64 or WebAssembly `.wasm` binary into an Ed25519-signed `.wapp` bundle.
pub fn pack(
    id: &str,
    name: &str,
    perms_csv: &str,
    src_fs_path: &str,
    out_fs_path: &str,
) -> Result<WappMeta, &'static str> {
    let clean_id = id.trim().to_ascii_lowercase();
    if clean_id.is_empty() || clean_id.contains('/') || clean_id.contains(' ') {
        return Err("Invalid app id (use lowercase alphanumeric/underscore)");
    }
    let payload = fs::read(src_fs_path).ok_or("Source binary not found")?;
    let runtime = if payload.len() >= 4 && &payload[..4] == b"\x00asm" {
        "wasm"
    } else if payload.len() >= 4 && &payload[..4] == b"\x7FELF" {
        "elf"
    } else {
        return Err("Payload must be a valid ELF64 or WebAssembly (.wasm) binary");
    };

    let manifest = format!(
        "id={}\nname={}\nversion=1.0.0\nruntime={}\npermissions={}\n",
        clean_id,
        name.trim(),
        runtime,
        perms_csv.trim()
    );
    let m_bytes = manifest.as_bytes();
    let m_len = m_bytes.len() as u32;
    let p_len = payload.len() as u32;
    let digest = wapp_digest(m_len, p_len, m_bytes, &payload);
    let sig = ed25519::sign(&WMOS_DEV_SIGNING_SEED, &digest);

    let mut out = Vec::with_capacity(WAPP_HDR_LEN + m_bytes.len() + payload.len());
    out.extend_from_slice(WAPP_MAGIC);
    out.extend_from_slice(&m_len.to_le_bytes());
    out.extend_from_slice(&p_len.to_le_bytes());
    out.extend_from_slice(&sig);
    out.extend_from_slice(m_bytes);
    out.extend_from_slice(&payload);

    fs::write(out_fs_path, &out)?;
    let meta = parse_manifest(&manifest, payload.len(), &sig)?;
    serial_println!(
        "[wmos] wapp pack ok id={} runtime={} bytes={} sig={}",
        meta.id,
        meta.runtime,
        out.len(),
        meta.sig_prefix
    );
    Ok(meta)
}

/// Cryptographically verifies an Ed25519-signed `.wapp` package and extracts `(metadata, payload)`.
pub fn verify_bytes(raw: &[u8]) -> Result<(WappMeta, Vec<u8>), &'static str> {
    if raw.len() < WAPP_HDR_LEN || &raw[0..8] != WAPP_MAGIC {
        return Err("Invalid .wapp magic header");
    }
    let m_len = u32::from_le_bytes([raw[8], raw[9], raw[10], raw[11]]) as usize;
    let p_len = u32::from_le_bytes([raw[12], raw[13], raw[14], raw[15]]) as usize;
    if WAPP_HDR_LEN.saturating_add(m_len).saturating_add(p_len) != raw.len() {
        return Err("Corrupted .wapp bundle lengths");
    }
    let mut sig = [0u8; 64];
    sig.copy_from_slice(&raw[16..80]);
    let manifest_bytes = &raw[80..80 + m_len];
    let payload_bytes = &raw[80 + m_len..];

    let digest = wapp_digest(m_len as u32, p_len as u32, manifest_bytes, payload_bytes);
    let pk = dev_public_key();
    if !ed25519::verify(&pk, &digest, &sig) {
        serial_println!("[wmos] wapp verify FAILED (Ed25519 signature mismatch)");
        return Err("Ed25519 signature verification failed (tampered package rejected)");
    }

    let manifest_str = core::str::from_utf8(manifest_bytes).map_err(|_| "Non-UTF8 manifest")?;
    let meta = parse_manifest(manifest_str, payload_bytes.len(), &sig)?;
    serial_println!(
        "[wmos] wapp verify ok id={} runtime={} payload={} sig={}",
        meta.id,
        meta.runtime,
        meta.payload_bytes,
        meta.sig_prefix
    );
    Ok((meta, payload_bytes.to_vec()))
}

/// Verifies and installs a signed `.wapp` bundle into `/disk/apps/<id>.wapp` and registers its TCC policies.
pub fn install(wapp_fs_path: &str) -> Result<WappMeta, &'static str> {
    let raw = fs::read(wapp_fs_path).ok_or(".wapp file not found")?;
    let (meta, _) = verify_bytes(&raw)?;
    let _ = fs::mkdir(APPS_DIR);
    let dst = format!("{}/{}.wapp", APPS_DIR, meta.id);
    fs::write(&dst, &raw)?;
    for cap in &["files", "network", "audio", "usb", "clipboard", "gui"] {
        let granted = meta.permissions.iter().any(|p| p == cap);
        keychain::tcc_set(&meta.id, cap, granted);
    }
    serial_println!(
        "[wmos] wapp install ok id={} perms={}",
        meta.id,
        meta.permissions.join(",")
    );
    Ok(meta)
}

/// Lists all verified installed `.wapp` bundles in `/disk/apps/`.
pub fn list_installed() -> Vec<WappMeta> {
    let mut out = Vec::new();
    for entry in fs::list_disk() {
        let lower = entry.name.to_ascii_lowercase();
        if lower.starts_with("disk/apps/") && lower.ends_with(".wapp") {
            if let Some(raw) = fs::read(&entry.name) {
                if let Ok((meta, _)) = verify_bytes(&raw) {
                    out.push(meta);
                }
            }
        }
    }
    out
}

/// Re-verifies Ed25519 signature and runs an installed or file-path `.wapp` bundle under its TCC `app_id`.
pub fn run(target: &str, args: &[&str]) -> Result<(i64, String), &'static str> {
    let candidate_installed = format!("{}/{}.wapp", APPS_DIR, target.trim().to_ascii_lowercase());
    let raw = fs::read(&candidate_installed)
        .or_else(|| fs::read(target.trim_start_matches('/')))
        .ok_or(".wapp package not found")?;

    let (meta, payload) = verify_bytes(&raw)?;
    if meta.runtime == "wasm" {
        let module = WasmModule::parse(&payload)?;
        let exports = module.export_names();
        let fn_name = args
            .first()
            .copied()
            .or_else(|| exports.first().map(|s| s.as_str()))
            .unwrap_or("main");
        let mut wargs = Vec::new();
        for a in args.iter().skip(1) {
            if let Ok(v) = a.parse::<i64>() {
                wargs.push(v);
            }
        }
        let res = module.invoke(fn_name, &wargs)?;
        serial_println!("[wmos] wapp run ok id={} runtime=wasm res={}", meta.id, res);
        return Ok((0, format!("WAPP {} [wasm] {}() -> {}", meta.id, fn_name, res)));
    }

    let pid = proc::register_start(1, &meta.id);
    let mut argv = Vec::with_capacity(args.len() + 1);
    argv.push(meta.id.as_str());
    argv.extend_from_slice(args);
    match elf::run_elf_for_app(
        pid,
        1,
        &meta.id,
        &payload,
        &argv,
        &[],
        SandboxPolicy::default_unrestricted(),
        true,
    ) {
        Ok(out) => {
            proc::mark_exit(pid, out.exit_code, &out.stdout);
            serial_println!(
                "[wmos] wapp run ok id={} runtime=elf exit={}",
                meta.id,
                out.exit_code
            );
            Ok((out.exit_code, out.stdout))
        }
        Err(e) => {
            proc::mark_exit(pid, -1, e);
            Err(e)
        }
    }
}

/// Returns the 32-byte RFC 8032 Ed25519 public key of the WMOS Store Root CA.
#[allow(dead_code)]
pub fn store_root_public_key() -> [u8; 32] {
    ed25519::public_key(&WMOS_STORE_ROOT_CA_SEED)
}

fn dev_cert_signing_message(
    dev_id: &str,
    dev_pub: &[u8; 32],
    issued_year: u16,
    expires_year: u16,
) -> Vec<u8> {
    let mut msg = Vec::with_capacity(DEV_CERT_DOMAIN.len() + dev_id.len() + 32 + 4);
    msg.extend_from_slice(DEV_CERT_DOMAIN);
    msg.extend_from_slice(dev_id.as_bytes());
    msg.extend_from_slice(dev_pub);
    msg.extend_from_slice(&issued_year.to_le_bytes());
    msg.extend_from_slice(&expires_year.to_le_bytes());
    msg
}

/// Issues a WMOS Store Root CA-signed developer certificate binding `dev_id` to `dev_pub`.
#[allow(dead_code)]
pub fn issue_dev_cert(
    dev_id: &str,
    dev_pub: [u8; 32],
    issued_year: u16,
    expires_year: u16,
) -> WmosDevCert {
    let clean_id = dev_id.trim();
    let msg = dev_cert_signing_message(clean_id, &dev_pub, issued_year, expires_year);
    let root_sig = ed25519::sign(&WMOS_STORE_ROOT_CA_SEED, &msg);
    WmosDevCert {
        dev_id: String::from(clean_id),
        dev_pub,
        issued_year,
        expires_year,
        root_sig,
    }
}

/// Verifies a developer certificate's structural bounds and WMOS Store Root CA Ed25519 signature.
#[allow(dead_code)]
pub fn verify_dev_cert(cert: &WmosDevCert) -> bool {
    let trimmed = cert.dev_id.trim();
    if trimmed.is_empty() || trimmed.len() != cert.dev_id.len() {
        return false;
    }
    if cert.issued_year == 0 || cert.expires_year < cert.issued_year {
        return false;
    }
    let msg = dev_cert_signing_message(
        &cert.dev_id,
        &cert.dev_pub,
        cert.issued_year,
        cert.expires_year,
    );
    let root_pk = store_root_public_key();
    ed25519::verify(&root_pk, &msg, &cert.root_sig)
}

/// Adds `dev_id` to the kernel developer certificate revocation list (idempotent).
#[allow(dead_code)]
pub fn revoke_dev(dev_id: &str) {
    let clean = dev_id.trim().to_ascii_lowercase();
    if clean.is_empty() {
        return;
    }
    let mut list = REVOKED_DEVS.lock();
    if !list.iter().any(|existing| existing == &clean) {
        list.push(clean);
    }
}

/// Removes `dev_id` from the kernel developer certificate revocation list (idempotent).
#[allow(dead_code)]
pub fn unrevoke_dev(dev_id: &str) {
    let clean = dev_id.trim().to_ascii_lowercase();
    if clean.is_empty() {
        return;
    }
    let mut list = REVOKED_DEVS.lock();
    list.retain(|existing| existing != &clean);
}

/// Returns `true` if `dev_id` is currently present on the developer certificate revocation list.
#[allow(dead_code)]
pub fn is_dev_revoked(dev_id: &str) -> bool {
    let clean = dev_id.trim().to_ascii_lowercase();
    if clean.is_empty() {
        return false;
    }
    let list = REVOKED_DEVS.lock();
    list.iter().any(|existing| existing == &clean)
}

/// Returns a snapshot of all currently revoked developer IDs.
#[allow(dead_code)]
pub fn revoked_devs() -> Vec<String> {
    REVOKED_DEVS.lock().clone()
}

/// Signs a `.wapp` `(manifest_bytes, payload_bytes)` digest with a developer's Ed25519 seed.
#[allow(dead_code)]
pub fn sign_wapp_payload(
    dev_seed: &[u8; 32],
    manifest_bytes: &[u8],
    payload_bytes: &[u8],
) -> Result<[u8; 64], &'static str> {
    let m_len = u32::try_from(manifest_bytes.len()).map_err(|_| "Manifest exceeds u32 length")?;
    let p_len = u32::try_from(payload_bytes.len()).map_err(|_| "Payload exceeds u32 length")?;
    let digest = wapp_digest(m_len, p_len, manifest_bytes, payload_bytes);
    Ok(ed25519::sign(dev_seed, &digest))
}

/// Verifies a full two-tier `.wapp` PKI trust chain:
///   (a) WMOS Store Root CA Ed25519 signature over `cert`,
///   (b) `cert.dev_id` is not revoked, and
///   (c) `dev_sig` verifies under `cert.dev_pub` over the `WMOS-WAPP1` SHA-256 package digest.
#[allow(dead_code)]
pub fn verify_wapp_chain(
    cert: &WmosDevCert,
    manifest_bytes: &[u8],
    payload_bytes: &[u8],
    dev_sig: &[u8; 64],
) -> Result<(), &'static str> {
    if !verify_dev_cert(cert) {
        return Err("Developer certificate Root CA verification failed");
    }
    if is_dev_revoked(&cert.dev_id) {
        return Err("Developer certificate has been revoked");
    }
    let m_len = u32::try_from(manifest_bytes.len()).map_err(|_| "Manifest exceeds u32 length")?;
    let p_len = u32::try_from(payload_bytes.len()).map_err(|_| "Payload exceeds u32 length")?;
    let digest = wapp_digest(m_len, p_len, manifest_bytes, payload_bytes);
    if !ed25519::verify(&cert.dev_pub, &digest, dev_sig) {
        return Err("Developer Ed25519 signature verification failed");
    }
    Ok(())
}

/// Parses a raw `WMOS-WAPP1` binary bundle and validates it against a Root CA-certified developer cert.
#[allow(dead_code)]
pub fn verify_wapp_bundle_chain(
    cert: &WmosDevCert,
    raw: &[u8],
) -> Result<(WappMeta, Vec<u8>), &'static str> {
    if raw.len() < WAPP_HDR_LEN || &raw[0..8] != WAPP_MAGIC {
        return Err("Invalid .wapp magic header");
    }
    let m_len = u32::from_le_bytes([raw[8], raw[9], raw[10], raw[11]]) as usize;
    let p_len = u32::from_le_bytes([raw[12], raw[13], raw[14], raw[15]]) as usize;
    if WAPP_HDR_LEN.saturating_add(m_len).saturating_add(p_len) != raw.len() {
        return Err("Corrupted .wapp bundle lengths");
    }
    let mut sig = [0u8; 64];
    sig.copy_from_slice(&raw[16..80]);
    let manifest_bytes = &raw[80..80 + m_len];
    let payload_bytes = &raw[80 + m_len..];

    verify_wapp_chain(cert, manifest_bytes, payload_bytes, &sig)?;
    let manifest_str = core::str::from_utf8(manifest_bytes).map_err(|_| "Non-UTF8 manifest")?;
    let meta = parse_manifest(manifest_str, payload_bytes.len(), &sig)?;
    Ok((meta, payload_bytes.to_vec()))
}

/// Self-test verifying Root CA -> Developer Cert issuance, `.wapp` chain pass,
/// developer revocation rejection, tampered payload/cert rejection, and clean state teardown.
#[allow(dead_code)]
pub fn pki_chain_selftest() -> bool {
    const TEST_DEV_ID: &str = "dev.selftest.wmos";
    const TEST_DEV_SEED: [u8; 32] = [
        0xD1, 0xE2, 0xF3, 0x04, 0x15, 0x26, 0x37, 0x48,
        0x59, 0x6A, 0x7B, 0x8C, 0x9D, 0xAE, 0xBF, 0xC0,
        0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88,
        0x99, 0xAA, 0xBB, 0xCC, 0xDD, 0xEE, 0xFF, 0x01,
    ];

    unrevoke_dev(TEST_DEV_ID);
    let dev_pub = ed25519::public_key(&TEST_DEV_SEED);
    let cert = issue_dev_cert(TEST_DEV_ID, dev_pub, 2026, 2030);
    let manifest = b"id=selftest_app\nname=SelfTest App\nversion=1.0.0\nruntime=wasm\npermissions=gui\n";
    let payload = b"\x00asm\x01\x00\x00\x00";

    let ok = (|| -> bool {
        if !verify_dev_cert(&cert) {
            return false;
        }
        let Ok(dev_sig) = sign_wapp_payload(&TEST_DEV_SEED, manifest, payload) else {
            return false;
        };
        if verify_wapp_chain(&cert, manifest, payload, &dev_sig).is_err() {
            return false;
        }

        // Tampered payload must be rejected.
        let mut tampered_payload = payload.to_vec();
        tampered_payload[4] ^= 0xFF;
        if verify_wapp_chain(&cert, manifest, &tampered_payload, &dev_sig).is_ok() {
            return false;
        }

        // Revoked developer must be rejected.
        revoke_dev(TEST_DEV_ID);
        if !is_dev_revoked(TEST_DEV_ID) {
            return false;
        }
        if verify_wapp_chain(&cert, manifest, payload, &dev_sig).is_ok() {
            return false;
        }

        // Unrevoking restores trust cleanly.
        unrevoke_dev(TEST_DEV_ID);
        if is_dev_revoked(TEST_DEV_ID) {
            return false;
        }
        if verify_wapp_chain(&cert, manifest, payload, &dev_sig).is_err() {
            return false;
        }

        // Tampered Root CA signature must be rejected.
        let mut bad_sig_cert = cert.clone();
        bad_sig_cert.root_sig[0] ^= 0x80;
        if verify_dev_cert(&bad_sig_cert)
            || verify_wapp_chain(&bad_sig_cert, manifest, payload, &dev_sig).is_ok()
        {
            return false;
        }

        // Tampered developer public key must be rejected.
        let mut bad_pub_cert = cert.clone();
        bad_pub_cert.dev_pub[0] ^= 0x01;
        if verify_dev_cert(&bad_pub_cert)
            || verify_wapp_chain(&bad_pub_cert, manifest, payload, &dev_sig).is_ok()
        {
            return false;
        }

        // Tampered expiry year must be rejected.
        let mut bad_exp_cert = cert.clone();
        bad_exp_cert.expires_year = 2035;
        if verify_dev_cert(&bad_exp_cert)
            || verify_wapp_chain(&bad_exp_cert, manifest, payload, &dev_sig).is_ok()
        {
            return false;
        }

        true
    })();

    // Always clean up test revocation state regardless of pass/fail.
    unrevoke_dev(TEST_DEV_ID);
    if ok {
        serial_println!("[wmos] wapp pki_chain_selftest ok dev_id={}", TEST_DEV_ID);
    } else {
        serial_println!("[wmos] wapp pki_chain_selftest FAILED");
    }
    ok
}
