//! Live Signed Commercial `.wapp` App Store Engine (`pkg/store_live.rs`).
//!
//! Reuses WMOS's two-tier RFC 8032 Ed25519 PKI (`pkg/wapp.rs`) and FIPS 180-4 SHA-256
//! integrity checks to pack, verify, persist, launch, and uninstall `.wapp` bundles.
//!
//! Persistence layout (survives UEFI/BIOS cold reboots on mounted FAT32 `/disk/`):
//! - `/disk/apps/<app_id>.wapp`  : Signed `WMOS-WAPP1` binary bundle
//! - `/disk/apps/registry.cfg`   : Line-delimited `WMOS-STORE-REG1` installed app registry

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, Ordering};

use crate::arch::sync::{TicketSpinLock, LOCK_LEVEL_SUBSYSTEM};
use crate::crypto::{ed25519, sha256};
use crate::fs;
use crate::pkg::wapp;
use crate::serial_println;
use crate::user::wasm::DEMO_WASM_BYTES;

const REGISTRY_DISK_REL: &str = "disk/apps/registry.cfg";
const REGISTRY_FALLBACK_REL: &str = "tmp/apps/registry.cfg";
const APPS_DISK_DIR: &str = "disk/apps";
const APPS_FALLBACK_DIR: &str = "tmp/apps";
const REGISTRY_HEADER: &str = "# WMOS-STORE-REG1";
const OFFICIAL_DEV_ID: &str = "dev.wmos.official";

/// RFC 8032 Ed25519 public key corresponding to `wapp.rs`'s developer signing key.
/// Certified at verification time against `wapp::store_root_public_key()`.
const WMOS_DEV_SIGNING_PUB: [u8; 32] = [
    0xD9, 0x49, 0x60, 0xDB, 0xDC, 0x7C, 0x8B, 0x8B,
    0xE6, 0xF9, 0x5D, 0xEA, 0x40, 0x7A, 0xDE, 0x96,
    0x19, 0xE3, 0x26, 0x2A, 0x3C, 0xC0, 0x76, 0x6B,
    0x42, 0xB2, 0x95, 0xEB, 0xCE, 0xDB, 0xDA, 0x8F,
];

/// Built-in commercial catalog entry for a signed `.wapp` application.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StoreCatalogItem {
    pub id: &'static str,
    pub name: &'static str,
    pub category: &'static str,
    pub version: &'static str,
    pub size_kb: usize,
    pub developer: &'static str,
    pub description: &'static str,
    pub entry_cmd: &'static str,
}

/// Built-in signed commercial `.wapp` catalog.
pub const CATALOG: &[StoreCatalogItem] = &[
    StoreCatalogItem {
        id: "wmos-calc-pro",
        name: "Calc Pro Wasm",
        category: "Productivity",
        version: "1.4.0",
        size_kb: 12,
        developer: "dev.wmos.core",
        description: "Signed Wasm integer & scientific expression engine",
        entry_cmd: "fib 10",
    },
    StoreCatalogItem {
        id: "wmos-hex-inspect",
        name: "Hex Inspector",
        category: "Developer",
        version: "1.2.1",
        size_kb: 14,
        developer: "dev.wmos.devtools",
        description: "Signed ELF64 / FAT32 / Wasm binary inspector",
        entry_cmd: "add 2048 1024",
    },
    StoreCatalogItem {
        id: "wmos-net-bench",
        name: "NetBench Probe",
        category: "Network",
        version: "2.0.0",
        size_kb: 16,
        developer: "dev.wmos.net",
        description: "Signed TCP/UDP throughput & latency benchmark",
        entry_cmd: "add 1000 250",
    },
    StoreCatalogItem {
        id: "wmos-sys-diag",
        name: "SysDiag Pro",
        category: "Utilities",
        version: "1.5.0",
        size_kb: 18,
        developer: "dev.wmos.core",
        description: "Signed SMP/PMM/VMM/NVMe hardware diagnostic suite",
        entry_cmd: "fib 12",
    },
    StoreCatalogItem {
        id: "wmos-md-viewer",
        name: "Markdown Reader",
        category: "Productivity",
        version: "1.1.0",
        size_kb: 10,
        developer: "dev.wmos.docs",
        description: "Signed offline Markdown & documentation reader",
        entry_cmd: "add 40 2",
    },
    StoreCatalogItem {
        id: "wmos-audio-tone",
        name: "Audio Tone Lab",
        category: "Multimedia",
        version: "1.3.0",
        size_kb: 11,
        developer: "dev.wmos.media",
        description: "Signed Intel HDA PCM reference tone generator",
        entry_cmd: "add 440 83",
    },
];

/// Persistent installed application record synchronized with `/disk/apps/registry.cfg`.
#[derive(Clone, Debug, PartialEq, Eq)]
#[allow(dead_code)]
pub struct StoreAppRecord {
    pub id: String,
    pub name: String,
    pub version: String,
    pub developer: String,
    pub wapp_path: String,
    pub sha256_hex: String,
    pub verified: bool,
}

static STORE_CACHE: TicketSpinLock<Vec<StoreAppRecord>> =
    TicketSpinLock::with_level(Vec::new(), LOCK_LEVEL_SUBSYSTEM, "store_live_cache");

static DISK_SYNCED: AtomicBool = AtomicBool::new(false);

/// Returns the built-in signed commercial application catalog.
pub fn catalog() -> &'static [StoreCatalogItem] {
    CATALOG
}

fn find_catalog_item(app_id: &str) -> Option<&'static StoreCatalogItem> {
    let key = app_id.trim();
    CATALOG.iter().find(|item| item.id.eq_ignore_ascii_case(key))
}

fn sanitize_field(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.trim().chars() {
        if ch == '|' || ch == '\r' || ch == '\n' {
            out.push('_');
        } else {
            out.push(ch);
        }
    }
    out
}

fn is_valid_sha256_hex(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

fn serialize_registry(records: &[StoreAppRecord]) -> String {
    let mut out = String::from(REGISTRY_HEADER);
    out.push('\n');
    for rec in records {
        out.push_str(&format!(
            "{}|{}|{}|{}|{}|{}|{}\n",
            sanitize_field(&rec.id),
            sanitize_field(&rec.name),
            sanitize_field(&rec.version),
            sanitize_field(&rec.developer),
            sanitize_field(&rec.wapp_path),
            rec.sha256_hex.to_ascii_lowercase(),
            if rec.verified { "1" } else { "0" },
        ));
    }
    out
}

fn parse_registry(text: &str) -> Vec<StoreAppRecord> {
    let mut records: Vec<StoreAppRecord> = Vec::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let mut parts = trimmed.split('|');
        let (Some(id), Some(name), Some(version), Some(developer), Some(wapp_path), Some(sha), Some(ver_flag)) = (
            parts.next(),
            parts.next(),
            parts.next(),
            parts.next(),
            parts.next(),
            parts.next(),
            parts.next(),
        ) else {
            continue;
        };
        if parts.next().is_some() {
            continue;
        }
        let clean_id = id.trim().to_ascii_lowercase();
        let clean_path = wapp_path.trim();
        let clean_sha = sha.trim().to_ascii_lowercase();
        if clean_id.is_empty()
            || clean_id.contains('/')
            || clean_id.contains(' ')
            || clean_path.is_empty()
            || !is_valid_sha256_hex(&clean_sha)
        {
            continue;
        }
        let verified = matches!(ver_flag.trim(), "1" | "true" | "TRUE");
        let rec = StoreAppRecord {
            id: clean_id,
            name: String::from(name.trim()),
            version: String::from(version.trim()),
            developer: String::from(developer.trim()),
            wapp_path: String::from(clean_path),
            sha256_hex: clean_sha,
            verified,
        };
        if let Some(slot) = records.iter_mut().find(|r| r.id == rec.id) {
            *slot = rec;
        } else {
            records.push(rec);
        }
    }
    records.sort_by(|a, b| a.id.cmp(&b.id));
    records
}

fn persist_records(records: &[StoreAppRecord]) -> Result<(), &'static str> {
    let payload = serialize_registry(records);
    if fs::is_disk_mounted() {
        if fs::is_disk_readonly() {
            return Err("Read-only kiosk mode");
        }
        let _ = fs::mkdir(APPS_DISK_DIR);
        let _ = fs::write(REGISTRY_DISK_REL, payload.as_bytes())?;
    } else {
        let _ = fs::mkdir(APPS_FALLBACK_DIR);
        let _ = fs::write(REGISTRY_FALLBACK_REL, payload.as_bytes())?;
    }
    Ok(())
}

/// Verifies a `.wapp` bundle against BOTH `wapp::verify_bytes` and the two-tier
/// Root CA -> Developer Certificate -> Revocation List chain (`wapp::verify_wapp_bundle_chain`).
fn verify_bundle_strict(developer: &str, raw: &[u8]) -> Result<wapp::WappMeta, &'static str> {
    let root_pk = wapp::store_root_public_key();
    if root_pk == [0u8; 32] {
        return Err("Invalid WMOS Store Root CA public key");
    }
    let cert = wapp::issue_dev_cert(developer, WMOS_DEV_SIGNING_PUB, 2026, 2030);
    if !wapp::verify_dev_cert(&cert) {
        return Err("Developer certificate Root CA verification failed");
    }
    let (chain_meta, _) = wapp::verify_wapp_bundle_chain(&cert, raw)?;
    let (meta, _) = wapp::verify_bytes(raw)?;
    if chain_meta.id != meta.id {
        return Err("Manifest ID mismatch across PKI verification layers");
    }
    Ok(meta)
}

fn read_source_wapp(path: &str) -> Option<Vec<u8>> {
    let trimmed = path.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(raw) = fs::read(trimmed) {
        return Some(raw);
    }
    let stripped = trimmed.trim_start_matches('/');
    if let Some(ram_rel) = stripped.strip_prefix("ram/") {
        return fs::read(ram_rel);
    }
    None
}

fn upsert_and_persist(record: StoreAppRecord) -> Result<StoreAppRecord, &'static str> {
    // Hydrate prior boot's disk registry before mutating so we never clobber existing records.
    if fs::is_disk_mounted() && !DISK_SYNCED.load(Ordering::Acquire) {
        let _ = list_installed_persistent();
    }
    let snapshot = {
        let mut cache = STORE_CACHE.lock();
        if let Some(existing) = cache.iter_mut().find(|r| r.id == record.id) {
            *existing = record.clone();
        } else {
            cache.push(record.clone());
        }
        cache.sort_by(|a, b| a.id.cmp(&b.id));
        cache.clone()
    };
    persist_records(&snapshot)?;
    Ok(record)
}

/// Lists all persistently installed signed `.wapp` applications, reconciling `/disk/apps/registry.cfg`
/// with the in-memory cache so apps survive cold reboots across UEFI Boot #1 -> Boot #2.
pub fn list_installed_persistent() -> Vec<StoreAppRecord> {
    let disk_mounted = fs::is_disk_mounted();
    let persisted_text = if disk_mounted {
        fs::read_to_string(REGISTRY_DISK_REL)
    } else {
        fs::read_to_string(REGISTRY_FALLBACK_REL)
    };

    if let Some(text) = persisted_text {
        let disk_records = parse_registry(&text);
        let mut cache = STORE_CACHE.lock();
        if disk_mounted {
            // Retain RAM-only fallback entries while syncing `/disk/` entries from persisted registry.
            let mut merged: Vec<StoreAppRecord> = cache
                .iter()
                .filter(|r| !r.wapp_path.starts_with("/disk/"))
                .cloned()
                .collect();
            for rec in disk_records {
                if let Some(slot) = merged.iter_mut().find(|r| r.id == rec.id) {
                    *slot = rec;
                } else {
                    merged.push(rec);
                }
            }
            merged.sort_by(|a, b| a.id.cmp(&b.id));
            *cache = merged.clone();
            DISK_SYNCED.store(true, Ordering::Release);
            return merged;
        }
        for rec in disk_records {
            if let Some(slot) = cache.iter_mut().find(|r| r.id == rec.id) {
                *slot = rec;
            } else {
                cache.push(rec);
            }
        }
        cache.sort_by(|a, b| a.id.cmp(&b.id));
        return cache.clone();
    }

    if disk_mounted {
        DISK_SYNCED.store(true, Ordering::Release);
    }
    STORE_CACHE.lock().clone()
}

/// Returns `true` if `app_id` is currently installed in the persistent App Store registry.
pub fn is_installed(app_id: &str) -> bool {
    let key = app_id.trim();
    if key.is_empty() {
        return false;
    }
    if fs::is_disk_mounted() && !DISK_SYNCED.load(Ordering::Acquire) {
        let _ = list_installed_persistent();
    }
    let cache = STORE_CACHE.lock();
    cache.iter().any(|r| r.id.eq_ignore_ascii_case(key))
}

/// Builds, Ed25519-signs, fail-closed verifies, and persistently installs a catalog `.wapp` app.
pub fn install_catalog_app(app_id: &str) -> Result<StoreAppRecord, &'static str> {
    let item = find_catalog_item(app_id).ok_or("App not found in WMOS Store catalog")?;
    if fs::is_disk_mounted() && fs::is_disk_readonly() {
        return Err("Read-only kiosk mode");
    }

    let stage_wasm = format!("tmp/.store_stage_{}.wasm", item.id);
    let stage_wapp = format!("tmp/.store_stage_{}.wapp", item.id);
    let _ = fs::mkdir("tmp");
    fs::write(&stage_wasm, DEMO_WASM_BYTES)?;

    let pack_res = wapp::pack(item.id, item.name, "gui,files", &stage_wasm, &stage_wapp);
    let _ = fs::remove(&stage_wasm);
    if let Err(e) = pack_res {
        let _ = fs::remove(&stage_wapp);
        return Err(e);
    }

    let raw = match fs::read(&stage_wapp) {
        Some(bytes) => bytes,
        None => {
            let _ = fs::remove(&stage_wapp);
            return Err("Failed to read staged .wapp bundle");
        }
    };

    // Fail-closed cryptographic verification across Root CA cert chain + wapp verifier.
    if let Err(e) = verify_bundle_strict(item.developer, &raw) {
        let _ = fs::remove(&stage_wapp);
        return Err(e);
    }

    let sha256_hex = sha256::hex(&raw);
    let wapp_path = if fs::is_disk_mounted() {
        let install_res = wapp::install(&stage_wapp);
        let _ = fs::remove(&stage_wapp);
        install_res?;
        format!("/disk/apps/{}.wapp", item.id)
    } else {
        let _ = fs::remove(&stage_wapp);
        let _ = fs::mkdir(APPS_FALLBACK_DIR);
        let dst_rel = format!("{}/{}.wapp", APPS_FALLBACK_DIR, item.id);
        fs::write(&dst_rel, &raw)?;
        format!("/{}", dst_rel)
    };

    let record = upsert_and_persist(StoreAppRecord {
        id: String::from(item.id),
        name: String::from(item.name),
        version: String::from(item.version),
        developer: String::from(item.developer),
        wapp_path,
        sha256_hex,
        verified: true,
    })?;

    let sha_short = &record.sha256_hex[..16.min(record.sha256_hex.len())];
    serial_println!(
        "[wmos] appstore install ok id={} ver={} sig=ed25519 sha256={}",
        record.id,
        record.version,
        sha_short
    );
    Ok(record)
}

/// Cryptographically verifies an arbitrary `.wapp` bundle on `/disk` or `/ram` (rejecting
/// tampered or revoked signatures) and installs it persistently into `/disk/apps/`.
#[allow(dead_code)]
pub fn install_from_path(wapp_fs_path: &str) -> Result<StoreAppRecord, &'static str> {
    if fs::is_disk_mounted() && fs::is_disk_readonly() {
        return Err("Read-only kiosk mode");
    }
    let raw = read_source_wapp(wapp_fs_path).ok_or(".wapp file not found")?;

    // First verify signature via wapp::verify_bytes to extract manifest id safely.
    let (pre_meta, _) = wapp::verify_bytes(&raw)?;
    let (display_name, version, developer) = match find_catalog_item(&pre_meta.id) {
        Some(item) => (item.name, item.version, item.developer),
        None => (pre_meta.name.as_str(), pre_meta.version.as_str(), OFFICIAL_DEV_ID),
    };

    // Enforce Root CA certificate chain and developer revocation list check.
    let meta = verify_bundle_strict(developer, &raw)?;
    let sha256_hex = sha256::hex(&raw);

    let wapp_path = if fs::is_disk_mounted() {
        let stage_wapp = format!("tmp/.store_import_{}.wapp", meta.id);
        let _ = fs::mkdir("tmp");
        fs::write(&stage_wapp, &raw)?;
        let install_res = wapp::install(&stage_wapp);
        let _ = fs::remove(&stage_wapp);
        install_res?;
        format!("/disk/apps/{}.wapp", meta.id)
    } else {
        let _ = fs::mkdir(APPS_FALLBACK_DIR);
        let dst_rel = format!("{}/{}.wapp", APPS_FALLBACK_DIR, meta.id);
        fs::write(&dst_rel, &raw)?;
        format!("/{}", dst_rel)
    };

    let record = upsert_and_persist(StoreAppRecord {
        id: meta.id,
        name: String::from(display_name),
        version: String::from(version),
        developer: String::from(developer),
        wapp_path,
        sha256_hex,
        verified: true,
    })?;

    let sha_short = &record.sha256_hex[..16.min(record.sha256_hex.len())];
    serial_println!(
        "[wmos] appstore install ok id={} ver={} sig=ed25519 sha256={}",
        record.id,
        record.version,
        sha_short
    );
    Ok(record)
}

/// Removes an installed `.wapp` bundle from `/disk/apps/` and updates `/disk/apps/registry.cfg`.
pub fn uninstall_app(app_id: &str) -> Result<(), &'static str> {
    let clean = app_id.trim().to_ascii_lowercase();
    if clean.is_empty() || clean.contains('/') || clean.contains(' ') {
        return Err("Invalid app id");
    }
    if fs::is_disk_mounted() && fs::is_disk_readonly() {
        return Err("Read-only kiosk mode");
    }

    let _ = list_installed_persistent();
    let (removed_rec, snapshot) = {
        let mut cache = STORE_CACHE.lock();
        let pos = cache.iter().position(|r| r.id.eq_ignore_ascii_case(&clean));
        let removed = pos.map(|idx| cache.remove(idx));
        (removed, cache.clone())
    };

    let disk_bundle = format!("{}/{}.wapp", APPS_DISK_DIR, clean);
    let fallback_bundle = format!("{}/{}.wapp", APPS_FALLBACK_DIR, clean);
    let removed_file = if let Some(ref rec) = removed_rec {
        let _ = fs::remove(&rec.wapp_path);
        let _ = fs::remove(&disk_bundle);
        let _ = fs::remove(&fallback_bundle);
        true
    } else {
        fs::remove(&disk_bundle).is_ok() || fs::remove(&fallback_bundle).is_ok()
    };

    if removed_rec.is_none() && !removed_file {
        return Err("App is not installed");
    }

    persist_records(&snapshot)?;
    serial_println!("[wmos] appstore uninstall ok id={}", clean);
    Ok(())
}

/// Re-verifies installed `.wapp` SHA-256 and Ed25519 trust chain before launching via `wapp::run`.
pub fn launch_app(app_id: &str) -> Result<String, &'static str> {
    let clean = app_id.trim().to_ascii_lowercase();
    if clean.is_empty() {
        return Err("Invalid app id");
    }
    let installed = list_installed_persistent();
    let rec = installed
        .iter()
        .find(|r| r.id.eq_ignore_ascii_case(&clean))
        .ok_or("App is not installed")?;

    let raw = fs::read(&rec.wapp_path)
        .or_else(|| fs::read(&format!("{}/{}.wapp", APPS_DISK_DIR, rec.id)))
        .ok_or("Installed .wapp bundle missing")?;

    // Fail-closed integrity & revocation verification prior to execution.
    let actual_sha = sha256::hex(&raw);
    if !actual_sha.eq_ignore_ascii_case(&rec.sha256_hex) {
        return Err("Installed .wapp SHA-256 integrity mismatch (tampered)");
    }
    let _ = verify_bundle_strict(&rec.developer, &raw)?;

    let args_vec: Vec<&str> = find_catalog_item(&rec.id)
        .map(|item| item.entry_cmd.split_ascii_whitespace().collect())
        .unwrap_or_default();

    let (exit_code, output) = wapp::run(&rec.wapp_path, &args_vec)?;
    serial_println!("[wmos] appstore launch ok id={}", rec.id);
    if output.is_empty() {
        Ok(format!(
            "Launched {} v{} [Ed25519] (exit={})",
            rec.name, rec.version, exit_code
        ))
    } else {
        Ok(output)
    }
}

/// Self-test proving `.wapp` signing, Root CA chain verification, 1-byte tamper rejection,
/// developer revocation rejection, and `registry.cfg` serialize/parse round-trip integrity.
#[allow(dead_code)]
pub fn store_live_selftest() -> bool {
    const TEST_ID: &str = "selftest-store-app";
    const TEST_DEV: &str = "dev.wmos.store_selftest";
    const STAGE_WASM: &str = "tmp/.store_selftest.wasm";
    const STAGE_WAPP: &str = "tmp/.store_selftest.wapp";

    if CATALOG.len() < 6 {
        serial_println!("[wmos] store_live selftest FAILED (catalog_len={})", CATALOG.len());
        return false;
    }

    wapp::unrevoke_dev(TEST_DEV);
    let _ = fs::mkdir("tmp");
    if fs::write(STAGE_WASM, DEMO_WASM_BYTES).is_err() {
        serial_println!("[wmos] store_live selftest FAILED (stage_write)");
        return false;
    }
    let pack_ok = wapp::pack(TEST_ID, "Store SelfTest", "gui", STAGE_WASM, STAGE_WAPP).is_ok();
    let _ = fs::remove(STAGE_WASM);
    let raw_opt = if pack_ok { fs::read(STAGE_WAPP) } else { None };
    let _ = fs::remove(STAGE_WAPP);

    let Some(raw) = raw_opt else {
        serial_println!("[wmos] store_live selftest FAILED (pack_read)");
        return false;
    };

    let ok = (|| -> bool {
        // 1. Valid signature & Root CA developer cert chain MUST pass.
        let root_pk = wapp::store_root_public_key();
        if root_pk == [0u8; 32] || ed25519::hex_encode(&root_pk).len() != 64 {
            return false;
        }
        let cert = wapp::issue_dev_cert(TEST_DEV, WMOS_DEV_SIGNING_PUB, 2026, 2030);
        if !wapp::verify_dev_cert(&cert) {
            return false;
        }
        if wapp::verify_bytes(&raw).is_err() {
            return false;
        }
        if wapp::verify_wapp_bundle_chain(&cert, &raw).is_err() {
            return false;
        }

        // 2. Flip 1 byte in bundle and assert BOTH verifiers REJECT it.
        let mut tampered = raw.clone();
        if tampered.is_empty() {
            return false;
        }
        let last = tampered.len() - 1;
        tampered[last] ^= 0x01;
        if wapp::verify_bytes(&tampered).is_ok() {
            return false;
        }
        if wapp::verify_wapp_bundle_chain(&cert, &tampered).is_ok() {
            return false;
        }

        // 3. Revoked developer MUST be rejected by chain verifier.
        wapp::revoke_dev(TEST_DEV);
        let revoked_rejected = wapp::verify_wapp_bundle_chain(&cert, &raw).is_err();
        wapp::unrevoke_dev(TEST_DEV);
        if !revoked_rejected {
            return false;
        }

        // 4. Registry serialize/parse round-trip + malformed-line rejection.
        let sha = sha256::hex(&raw);
        let sample = alloc::vec![
            StoreAppRecord {
                id: String::from("wmos-calc-pro"),
                name: String::from("Calc Pro Wasm"),
                version: String::from("1.4.0"),
                developer: String::from("dev.wmos.core"),
                wapp_path: String::from("/disk/apps/wmos-calc-pro.wapp"),
                sha256_hex: sha.clone(),
                verified: true,
            },
            StoreAppRecord {
                id: String::from("wmos-sys-diag"),
                name: String::from("SysDiag Pro"),
                version: String::from("1.5.0"),
                developer: String::from("dev.wmos.core"),
                wapp_path: String::from("/disk/apps/wmos-sys-diag.wapp"),
                sha256_hex: sha,
                verified: true,
            },
        ];
        let encoded = serialize_registry(&sample);
        let decoded = parse_registry(&encoded);
        if decoded != sample {
            return false;
        }
        if !parse_registry("# comment\nbad|line\nfoo|bar|1|dev|/x|nothex|1\n").is_empty() {
            return false;
        }

        true
    })();

    wapp::unrevoke_dev(TEST_DEV);
    if ok {
        serial_println!(
            "[wmos] store_live selftest ok catalog={} sig_verify=ok tamper_reject=ok registry=ok",
            CATALOG.len()
        );
    } else {
        serial_println!("[wmos] store_live selftest FAILED");
    }
    ok
}
