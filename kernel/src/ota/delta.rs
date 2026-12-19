//! Binary Delta OTA Patch Engine (`WMOSDLT1`, `ota/delta.rs`).
//!
//! Generates and atomically verifies/applies binary delta patches with FIPS 180-4 SHA-256
//! base-image and output-image integrity checks for 70-95%+ OTA bandwidth savings.
//!
//! Wire format `WMOSDLT1` (little-endian integers):
//! - `[0..8]`   Magic `b"WMOSDLT1"`
//! - `[8..12]`  `old_size: u32`
//! - `[12..16]` `new_size: u32`
//! - `[16..48]` `old_sha256: [u8; 32]`
//! - `[48..80]` `new_sha256: [u8; 32]`
//! - `[80..]`   Instruction stream:
//!   - `OP_COPY   (0x01)` + `old_off: u32` + `len: u32`
//!   - `OP_INSERT (0x02)` + `len: u32` + `raw_bytes[len]`
//!   - `OP_END    (0x00)`

use alloc::vec;
use alloc::vec::Vec;

use crate::crypto::sha256;

/// 8-byte wire format magic for WMOS Delta OTA v1 patches.
#[allow(dead_code)]
pub const DELTA_MAGIC: [u8; 8] = *b"WMOSDLT1";
/// Fixed header size in bytes (`8 + 4 + 4 + 32 + 32`).
#[allow(dead_code)]
pub const DELTA_HEADER_SIZE: usize = 80;

/// Instruction opcode: end of delta stream.
#[allow(dead_code)]
pub const OP_END: u8 = 0x00;
/// Instruction opcode: copy `len` bytes from `old_img[old_off..old_off + len]`.
#[allow(dead_code)]
pub const OP_COPY: u8 = 0x01;
/// Instruction opcode: insert `len` literal bytes from patch stream.
#[allow(dead_code)]
pub const OP_INSERT: u8 = 0x02;

/// Rolling hash window size and anchor indexing stride.
const HASH_WIN: usize = 32;
const ANCHOR_STEP: usize = 32;
/// Minimum matching span length emitted as `OP_COPY`.
const MIN_COPY_LEN: usize = 64;
/// Maximum hash-chain probes per bucket to avoid pathological O(N^2) on zero-filled binaries.
const MAX_CHAIN_PROBES: usize = 8;
/// Early-stop match length once an overwhelmingly good span is found.
const GOOD_MATCH_LEN: usize = 4096;
/// Odd polynomial base for 64-bit wrapping rolling hash.
const ROLL_BASE: u64 = 257;

/// Computes `ROLL_BASE^(HASH_WIN - 1) mod 2^64` at compile time.
const fn pow_u64(mut base: u64, mut exp: usize) -> u64 {
    let mut acc = 1u64;
    while exp > 0 {
        if (exp & 1) != 0 {
            acc = acc.wrapping_mul(base);
        }
        base = base.wrapping_mul(base);
        exp >>= 1;
    }
    acc
}

const ROLL_HIGH_POW: u64 = pow_u64(ROLL_BASE, HASH_WIN - 1);

/// Bandwidth reduction statistics for a `WMOSDLT1` binary delta patch.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DeltaStats {
    pub old_bytes: usize,
    pub new_bytes: usize,
    pub patch_bytes: usize,
    pub savings_pct: u8,
}

#[allow(dead_code)]
impl DeltaStats {
    /// Computes delta size statistics using integer arithmetic only.
    pub fn compute(old_bytes: usize, new_bytes: usize, patch_bytes: usize) -> Self {
        let savings_pct = if new_bytes == 0 || patch_bytes >= new_bytes {
            0u8
        } else {
            let saved = (new_bytes - patch_bytes) as u64;
            ((saved.saturating_mul(100)) / (new_bytes as u64)).min(100) as u8
        };
        Self {
            old_bytes,
            new_bytes,
            patch_bytes,
            savings_pct,
        }
    }
}

#[inline]
fn hash_window(slice: &[u8]) -> u64 {
    let mut h = 0u64;
    for &b in &slice[..HASH_WIN] {
        h = h.wrapping_mul(ROLL_BASE).wrapping_add(b as u64);
    }
    h
}

#[inline]
fn roll_window(h: u64, out_byte: u8, in_byte: u8) -> u64 {
    h.wrapping_sub((out_byte as u64).wrapping_mul(ROLL_HIGH_POW))
        .wrapping_mul(ROLL_BASE)
        .wrapping_add(in_byte as u64)
}

#[inline]
fn bucket_index(h: u64, shift: u32) -> usize {
    (h.wrapping_mul(0x9e37_79b9_7f4a_7c15) >> shift) as usize
}

#[inline]
fn ct_eq32(a: &[u8; 32], b: &[u8]) -> bool {
    if b.len() != 32 {
        return false;
    }
    let mut diff = 0u8;
    for i in 0..32 {
        diff |= a[i] ^ b[i];
    }
    diff == 0
}

fn emit_insert(out: &mut Vec<u8>, bytes: &[u8]) {
    if bytes.is_empty() {
        return;
    }
    out.push(OP_INSERT);
    out.extend_from_slice(&(bytes.len() as u32).to_le_bytes());
    out.extend_from_slice(bytes);
}

fn emit_copy(out: &mut Vec<u8>, old_off: usize, len: usize) {
    if len == 0 {
        return;
    }
    out.push(OP_COPY);
    out.extend_from_slice(&(old_off as u32).to_le_bytes());
    out.extend_from_slice(&(len as u32).to_le_bytes());
}

/// Inspects a `WMOSDLT1` patch header and returns its `DeltaStats` without applying it.
#[allow(dead_code)]
pub fn inspect_delta(patch: &[u8]) -> Result<DeltaStats, &'static str> {
    if patch.len() < DELTA_HEADER_SIZE {
        return Err("Delta patch shorter than WMOSDLT1 header");
    }
    if patch[0..8] != DELTA_MAGIC {
        return Err("Invalid WMOSDLT1 magic");
    }
    let old_size = u32::from_le_bytes([patch[8], patch[9], patch[10], patch[11]]) as usize;
    let new_size = u32::from_le_bytes([patch[12], patch[13], patch[14], patch[15]]) as usize;
    Ok(DeltaStats::compute(old_size, new_size, patch.len()))
}

/// Generates a self-verifying `WMOSDLT1` binary delta patch transforming `old_img` into `new_img`.
///
/// Uses a rolling polynomial hash index over `old_img` with backward+forward byte extension
/// to detect matching `64B+` spans even across unaligned insertions/deletions.
#[allow(dead_code)]
pub fn generate_delta(old_img: &[u8], new_img: &[u8]) -> Vec<u8> {
    assert!(
        old_img.len() <= u32::MAX as usize && new_img.len() <= u32::MAX as usize,
        "WMOSDLT1 supports images up to 4 GiB"
    );

    let old_sha = sha256::digest(old_img);
    let new_sha = sha256::digest(new_img);

    let mut patch = Vec::with_capacity(DELTA_HEADER_SIZE + 64);
    patch.extend_from_slice(&DELTA_MAGIC);
    patch.extend_from_slice(&(old_img.len() as u32).to_le_bytes());
    patch.extend_from_slice(&(new_img.len() as u32).to_le_bytes());
    patch.extend_from_slice(&old_sha);
    patch.extend_from_slice(&new_sha);

    // Small images cannot contain a MIN_COPY_LEN match: emit direct insert + end.
    if old_img.len() < MIN_COPY_LEN || new_img.len() < MIN_COPY_LEN {
        emit_insert(&mut patch, new_img);
        patch.push(OP_END);
        return patch;
    }

    // Build chained anchor hash table over `old_img` at `ANCHOR_STEP` intervals.
    let num_anchors = (old_img.len() - HASH_WIN) / ANCHOR_STEP + 1;
    let table_size = (num_anchors.next_power_of_two().saturating_mul(2)).clamp(256, 65_536);
    let table_bits = table_size.trailing_zeros();
    let hash_shift = 64 - table_bits;

    let mut heads = vec![u32::MAX; table_size];
    let mut next = vec![u32::MAX; num_anchors];
    // Insert in reverse order so earliest anchors (longest remaining spans) sit at chain heads.
    for idx in (0..num_anchors).rev() {
        let off = idx * ANCHOR_STEP;
        let h = hash_window(&old_img[off..off + HASH_WIN]);
        let b = bucket_index(h, hash_shift);
        next[idx] = heads[b];
        heads[b] = idx as u32;
    }

    let mut pos = 0usize;
    let mut insert_start = 0usize;
    let mut last_old_end = 0usize;
    let mut last_new_end = 0usize;
    let mut h = hash_window(&new_img[0..HASH_WIN]);
    let mut h_pos = 0usize;

    while pos + HASH_WIN <= new_img.len() {
        if h_pos != pos {
            if pos == h_pos + 1 {
                h = roll_window(h, new_img[h_pos], new_img[pos + HASH_WIN - 1]);
            } else {
                h = hash_window(&new_img[pos..pos + HASH_WIN]);
            }
            h_pos = pos;
        }

        let mut best_old = 0usize;
        let mut best_new = 0usize;
        let mut best_len = 0usize;

        // First probe the continuity-predicted offset in `old_img` (fast path for in-place deltas).
        let pred_old = last_old_end.saturating_add(pos.saturating_sub(last_new_end));
        if pred_old + HASH_WIN <= old_img.len()
            && old_img[pred_old..pred_old + HASH_WIN] == new_img[pos..pos + HASH_WIN]
        {
            let max_back = (pos - insert_start).min(pred_old);
            let mut back = 0usize;
            while back < max_back && old_img[pred_old - 1 - back] == new_img[pos - 1 - back] {
                back += 1;
            }
            let max_fwd = (old_img.len() - pred_old).min(new_img.len() - pos);
            let mut fwd = HASH_WIN;
            while fwd < max_fwd && old_img[pred_old + fwd] == new_img[pos + fwd] {
                fwd += 1;
            }
            best_len = back + fwd;
            best_old = pred_old - back;
            best_new = pos - back;
        }

        if best_len < GOOD_MATCH_LEN && best_new + best_len < new_img.len() {
            let b = bucket_index(h, hash_shift);
            let mut cand = heads[b];
            let mut probes = 0usize;

            while cand != u32::MAX && probes < MAX_CHAIN_PROBES {
                probes += 1;
                let anchor_idx = cand as usize;
                cand = next[anchor_idx];

                let old_anchor = anchor_idx * ANCHOR_STEP;
                if old_img[old_anchor..old_anchor + HASH_WIN] != new_img[pos..pos + HASH_WIN] {
                    continue;
                }

                // Extend backward up to `insert_start` to recover unaligned match prefixes.
                let max_back = (pos - insert_start).min(old_anchor);
                let mut back = 0usize;
                while back < max_back && old_img[old_anchor - 1 - back] == new_img[pos - 1 - back] {
                    back += 1;
                }

                // Extend forward as far as bytes match.
                let max_fwd = (old_img.len() - old_anchor).min(new_img.len() - pos);
                let mut fwd = HASH_WIN;
                while fwd < max_fwd && old_img[old_anchor + fwd] == new_img[pos + fwd] {
                    fwd += 1;
                }

                let total_len = back + fwd;
                if total_len > best_len {
                    best_len = total_len;
                    best_old = old_anchor - back;
                    best_new = pos - back;
                    if best_len >= GOOD_MATCH_LEN || pos + fwd == new_img.len() {
                        break;
                    }
                }
            }
        }

        if best_len >= MIN_COPY_LEN {
            if best_new > insert_start {
                emit_insert(&mut patch, &new_img[insert_start..best_new]);
            }
            emit_copy(&mut patch, best_old, best_len);
            pos = best_new + best_len;
            insert_start = pos;
            last_old_end = best_old + best_len;
            last_new_end = pos;
        } else {
            pos += 1;
        }
    }

    if insert_start < new_img.len() {
        emit_insert(&mut patch, &new_img[insert_start..]);
    }
    patch.push(OP_END);
    patch
}

/// Atomically verifies and applies a `WMOSDLT1` binary delta patch to `old_img`.
///
/// Enforces:
/// 1. `WMOSDLT1` magic & fixed 80-byte header bounds.
/// 2. Exact `old_size` and FIPS 180-4 `old_sha256` verification before patching.
/// 3. Checked bounds & overflow verification on every `OP_COPY` and `OP_INSERT` instruction.
/// 4. Strict `OP_END` termination with no trailing garbage bytes.
/// 5. Exact `new_size` and FIPS 180-4 `new_sha256` verification of the reconstructed image.
#[allow(dead_code)]
pub fn apply_delta(old_img: &[u8], patch: &[u8]) -> Result<Vec<u8>, &'static str> {
    if patch.len() < DELTA_HEADER_SIZE {
        return Err("Delta patch shorter than WMOSDLT1 header");
    }
    if patch[0..8] != DELTA_MAGIC {
        return Err("Invalid WMOSDLT1 magic");
    }

    let old_size = u32::from_le_bytes([patch[8], patch[9], patch[10], patch[11]]) as usize;
    let new_size = u32::from_le_bytes([patch[12], patch[13], patch[14], patch[15]]) as usize;
    let expected_old_sha = &patch[16..48];
    let expected_new_sha = &patch[48..80];

    if old_img.len() != old_size {
        return Err("Base image size does not match delta old_size");
    }
    let actual_old_sha = sha256::digest(old_img);
    if !ct_eq32(&actual_old_sha, expected_old_sha) {
        return Err("Base image SHA-256 mismatch");
    }

    // Cap initial reservation against untrusted header `new_size` before verifying instructions.
    let initial_cap = new_size.min(old_size.saturating_add(patch.len()).saturating_add(4096));
    let mut out = Vec::with_capacity(initial_cap);

    let mut pos = DELTA_HEADER_SIZE;
    let mut saw_end = false;

    while pos < patch.len() {
        let op = patch[pos];
        pos += 1;
        match op {
            OP_END => {
                if pos != patch.len() {
                    return Err("Trailing bytes after OP_END in delta patch");
                }
                saw_end = true;
                break;
            }
            OP_COPY => {
                let hdr_end = pos.checked_add(8).ok_or("OP_COPY header overflow")?;
                if hdr_end > patch.len() {
                    return Err("Truncated OP_COPY instruction");
                }
                let old_off = u32::from_le_bytes([
                    patch[pos],
                    patch[pos + 1],
                    patch[pos + 2],
                    patch[pos + 3],
                ]) as usize;
                let len = u32::from_le_bytes([
                    patch[pos + 4],
                    patch[pos + 5],
                    patch[pos + 6],
                    patch[pos + 7],
                ]) as usize;
                pos = hdr_end;

                if len == 0 {
                    return Err("Zero-length OP_COPY instruction");
                }
                let src_end = old_off.checked_add(len).ok_or("OP_COPY range overflow")?;
                if src_end > old_img.len() {
                    return Err("OP_COPY out of old image bounds");
                }
                let dst_end = out.len().checked_add(len).ok_or("Delta output size overflow")?;
                if dst_end > new_size {
                    return Err("OP_COPY exceeds declared new_size");
                }
                out.extend_from_slice(&old_img[old_off..src_end]);
            }
            OP_INSERT => {
                let hdr_end = pos.checked_add(4).ok_or("OP_INSERT header overflow")?;
                if hdr_end > patch.len() {
                    return Err("Truncated OP_INSERT header");
                }
                let len = u32::from_le_bytes([
                    patch[pos],
                    patch[pos + 1],
                    patch[pos + 2],
                    patch[pos + 3],
                ]) as usize;
                pos = hdr_end;

                if len == 0 {
                    return Err("Zero-length OP_INSERT instruction");
                }
                let data_end = pos.checked_add(len).ok_or("OP_INSERT length overflow")?;
                if data_end > patch.len() {
                    return Err("Truncated OP_INSERT payload");
                }
                let dst_end = out.len().checked_add(len).ok_or("Delta output size overflow")?;
                if dst_end > new_size {
                    return Err("OP_INSERT exceeds declared new_size");
                }
                out.extend_from_slice(&patch[pos..data_end]);
                pos = data_end;
            }
            _ => return Err("Unknown WMOSDLT1 opcode"),
        }
    }

    if !saw_end {
        return Err("Truncated delta instruction stream (missing OP_END)");
    }
    if out.len() != new_size {
        return Err("Reconstructed image size does not match new_size");
    }

    let actual_new_sha = sha256::digest(&out);
    if !ct_eq32(&actual_new_sha, expected_new_sha) {
        return Err("Reconstructed image SHA-256 mismatch");
    }

    Ok(out)
}

/// Deterministic xorshift64 byte generator for realistic high-entropy kernel image testing.
fn make_synthetic_image(len: usize, mut seed: u64) -> Vec<u8> {
    let mut buf = Vec::with_capacity(len);
    for _ in 0..len {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        buf.push((seed & 0xFF) as u8);
    }
    buf
}

/// Self-test verifying >75% bandwidth savings on a 16 KiB image with 3 scattered mutations
/// (256 B total), byte-for-byte reconstruction, shifted-image reconstruction, and strict
/// rejection of wrong base images and tampered patches.
#[allow(dead_code)]
pub fn delta_ota_selftest() -> bool {
    // 1. Build 16 KiB high-entropy synthetic base kernel image
    let old_img = make_synthetic_image(16 * 1024, 0x574D_4F53_444C_5431);
    let mut new_img = old_img.clone();

    // Mutate 3 scattered regions totaling 256 bytes (64 + 96 + 96 = 256 B)
    for b in &mut new_img[1024..1024 + 64] {
        *b ^= 0xA5;
    }
    for b in &mut new_img[6144..6144 + 96] {
        *b = b.wrapping_add(0x3D);
    }
    for b in &mut new_img[12_288..12_288 + 96] {
        *b ^= 0x5C;
    }

    let patch = generate_delta(&old_img, &new_img);
    let Ok(stats) = inspect_delta(&patch) else {
        return false;
    };
    if stats.old_bytes != old_img.len()
        || stats.new_bytes != new_img.len()
        || stats.patch_bytes != patch.len()
    {
        return false;
    }
    // Require >75% bandwidth savings (`patch_bytes < old_bytes / 4`)
    if stats.patch_bytes >= stats.old_bytes / 4 || stats.savings_pct < 75 {
        return false;
    }

    // 2. Verify exact byte-for-byte reconstruction
    let Ok(reconstructed) = apply_delta(&old_img, &patch) else {
        return false;
    };
    if reconstructed != new_img {
        return false;
    }

    // 3. Verify unaligned insertion shift (real ELF section growth) preserves >75% savings & exactness
    let mut shifted_new = Vec::with_capacity(old_img.len() + 37);
    shifted_new.extend_from_slice(&old_img[..4099]);
    shifted_new.extend_from_slice(&[0x90u8; 37]);
    shifted_new.extend_from_slice(&old_img[4099..]);
    let shifted_patch = generate_delta(&old_img, &shifted_new);
    if shifted_patch.len() >= old_img.len() / 4 {
        return false;
    }
    let Ok(shifted_out) = apply_delta(&old_img, &shifted_patch) else {
        return false;
    };
    if shifted_out != shifted_new {
        return false;
    }

    // 4. Reject wrong base image (1-bit flip)
    let mut wrong_base = old_img.clone();
    wrong_base[777] ^= 0x01;
    if apply_delta(&wrong_base, &patch).is_ok() {
        return false;
    }

    // 5. Reject wrong base image size
    if apply_delta(&old_img[..old_img.len() - 1], &patch).is_ok() {
        return false;
    }

    // 6. Reject tampered patch payload byte (structurally valid, caught by output SHA-256)
    let mut insert_byte_pos = None;
    let mut scan = DELTA_HEADER_SIZE;
    while scan < patch.len() {
        match patch[scan] {
            OP_END => break,
            OP_COPY => scan += 9,
            OP_INSERT => {
                insert_byte_pos = Some(scan + 5);
                break;
            }
            _ => return false,
        }
    }
    let Some(tamper_payload_idx) = insert_byte_pos else {
        return false;
    };
    let mut tampered_payload = patch.clone();
    tampered_payload[tamper_payload_idx] ^= 0x80;
    if apply_delta(&old_img, &tampered_payload).is_ok() {
        return false;
    }

    // 7. Reject tampered patch instruction metadata byte
    let mut tampered_patch = patch.clone();
    let tamper_idx = tampered_patch.len() - 2;
    tampered_patch[tamper_idx] ^= 0x01;
    if apply_delta(&old_img, &tampered_patch).is_ok() {
        return false;
    }

    // 8. Reject tampered magic header
    let mut bad_magic = patch.clone();
    bad_magic[7] = b'2';
    if apply_delta(&old_img, &bad_magic).is_ok() {
        return false;
    }

    // 9. Reject forged out-of-bounds OP_COPY instruction
    let mut forged = Vec::from(&patch[..DELTA_HEADER_SIZE]);
    forged.push(OP_COPY);
    forged.extend_from_slice(&(old_img.len() as u32).to_le_bytes());
    forged.extend_from_slice(&64u32.to_le_bytes());
    forged.push(OP_END);
    if apply_delta(&old_img, &forged).is_ok() {
        return false;
    }

    true
}
