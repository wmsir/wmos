use alloc::format;
use alloc::string::String;

use crate::crypto;
use crate::fs;
use crate::net::tcp;
use crate::serial_println;

/// Metadata returned after a SHA-256 verified OTA download.
pub struct OtaResult {
    pub dest_path: String,
    pub bytes: usize,
    pub sha256: String,
}

/// Downloads `path` and `path.sha256` over HTTP, verifies SHA-256, and stores the verified binary.
pub fn pull_verified(
    ip: [u8; 4],
    port: u16,
    path: &str,
    dest_name: &str,
) -> Result<OtaResult, &'static str> {
    let payload = tcp::http_get_body(ip, port, path)?;
    let sha_path = format!("{}.sha256", path);
    let sha_bytes = tcp::http_get_body(ip, port, &sha_path)?;

    let sha_text = String::from_utf8_lossy(&sha_bytes);
    let expected = sha_text
        .split_whitespace()
        .next()
        .ok_or("Empty OTA SHA-256 file")?;

    if expected.len() != 64 || !expected.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("Malformed OTA SHA-256 digest");
    }

    let actual = crypto::sha256::hex(&payload);
    if !actual.eq_ignore_ascii_case(expected) {
        return Err("OTA SHA-256 verification failed");
    }

    let clean_dest = dest_name.trim().trim_start_matches('/');
    if clean_dest.is_empty() || clean_dest.contains("..") {
        return Err("Invalid OTA destination name");
    }

    let dest_path = if fs::is_disk_mounted() && !fs::is_disk_readonly() {
        let disk_key = format!("disk/{}", clean_dest);
        fs::write(&disk_key, &payload)?;
        format!("/disk/{}", clean_dest)
    } else {
        fs::write(clean_dest, &payload)?;
        String::from(clean_dest)
    };

    serial_println!(
        "[wmos] ota verified sha256={} dest={} bytes={}",
        actual,
        dest_path,
        payload.len()
    );

    Ok(OtaResult {
        dest_path,
        bytes: payload.len(),
        sha256: actual,
    })
}
