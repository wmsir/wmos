//! Transparent Sector-Level Full-Disk / Data-Volume Encryption (`WMOSFDE1`, `drivers/fde.rs`).
//!
//! Encrypts and authenticates fixed 512-byte user sectors on `/disk/fde_vault.img` using:
//! - PBKDF2-HMAC-SHA256 (1,024 iterations) deriving a 256-bit volume master key from user passphrase + 16-byte salt
//! - Per-sector unique 96-bit nonce (`salt[0..4] || le64(sector_index)`) + RFC 8439 ChaCha20-Poly1305 AEAD
//!   with sector index bound as AAD (preventing sector-swap and evil-maid tampering)
//! - Zero plaintext ever written to disk (`WMOSFDE1` header + sealed 528-byte slots).

use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use core::arch::asm;
use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicBool, Ordering};

use crate::arch::{cpu, pit};
use crate::crypto::{chacha20, hmac, sha256};
use crate::fs;
use crate::serial_println;

const FDE_VAULT_PATH: &str = "disk/fde_vault.img";
const FDE_MAGIC: &[u8; 8] = b"WMOSFDE1";
const FDE_HDR_BYTES: usize = 64;
const SECTOR_PLAIN: usize = 512;
const SECTOR_TAG: usize = 16;
const SECTOR_SEALED: usize = SECTOR_PLAIN + SECTOR_TAG; // 528 bytes per encrypted sector
const MAX_SECTORS: usize = 64; // 32 KiB encrypted volume
const PBKDF2_ITERS: u32 = 1024;

#[derive(Clone)]
pub struct FdeStatus {
    pub initialized: bool,
    pub unlocked: bool,
    pub sectors: usize,
    pub key_fp: String,
}

struct FdeState {
    key: Option<[u8; 32]>,
    salt: [u8; 16],
    key_fp: String,
    sectors: usize,
}

struct FdeLock {
    locked: AtomicBool,
    inner: UnsafeCell<Option<FdeState>>,
}

unsafe impl Sync for FdeLock {}

static FDE: FdeLock = FdeLock {
    locked: AtomicBool::new(false),
    inner: UnsafeCell::new(None),
};

struct Guard<'a> {
    lock: &'a FdeLock,
    saved_if: bool,
}

impl<'a> Guard<'a> {
    fn acquire(lock: &'a FdeLock) -> Self {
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

    fn state_mut(&mut self) -> &mut FdeState {
        let slot = unsafe { &mut *self.lock.inner.get() };
        slot.get_or_insert_with(|| FdeState {
            key: None,
            salt: [0u8; 16],
            key_fp: String::new(),
            sectors: MAX_SECTORS,
        })
    }
}

impl Drop for Guard<'_> {
    fn drop(&mut self) {
        self.lock.locked.store(false, Ordering::Release);
        if self.saved_if {
            cpu::sti();
        }
    }
}

fn pbkdf2_hmac_sha256_32(pass: &[u8], salt: &[u8]) -> [u8; 32] {
    let mut s1 = Vec::with_capacity(salt.len() + 4);
    s1.extend_from_slice(salt);
    s1.extend_from_slice(&1u32.to_be_bytes());
    let mut u = hmac::hmac_sha256(pass, &s1);
    let mut out = u;
    for _ in 1..PBKDF2_ITERS {
        u = hmac::hmac_sha256(pass, &u);
        for i in 0..32 {
            out[i] ^= u[i];
        }
    }
    out
}

fn sector_nonce(salt: &[u8; 16], sector: usize) -> [u8; 12] {
    let mut n = [0u8; 12];
    n[0..4].copy_from_slice(&salt[0..4]);
    n[4..12].copy_from_slice(&(sector as u64).to_le_bytes());
    n
}

fn key_verifier(key: &[u8; 32], salt: &[u8; 16]) -> [u8; 32] {
    let mut msg = [0u8; 48];
    msg[0..32].copy_from_slice(key);
    msg[32..48].copy_from_slice(salt);
    sha256::digest(&msg)
}

fn seal_sector(key: &[u8; 32], salt: &[u8; 16], sector: usize, plain: &[u8; SECTOR_PLAIN]) -> [u8; SECTOR_SEALED] {
    let nonce = sector_nonce(salt, sector);
    let aad = (sector as u64).to_le_bytes();
    let sealed = chacha20::seal(key, &nonce, &aad, plain);
    let mut out = [0u8; SECTOR_SEALED];
    out.copy_from_slice(&sealed[..SECTOR_SEALED]);
    out
}

fn open_sector(key: &[u8; 32], salt: &[u8; 16], sector: usize, sealed: &[u8]) -> Option<[u8; SECTOR_PLAIN]> {
    if sealed.len() != SECTOR_SEALED {
        return None;
    }
    let nonce = sector_nonce(salt, sector);
    let aad = (sector as u64).to_le_bytes();
    let pt = chacha20::open(key, &nonce, &aad, sealed).ok()?;
    let mut out = [0u8; SECTOR_PLAIN];
    out.copy_from_slice(&pt[..SECTOR_PLAIN]);
    Some(out)
}

pub fn status() -> FdeStatus {
    let disk_hdr = fs::read(FDE_VAULT_PATH);
    let initialized = matches!(disk_hdr.as_deref(), Some(b) if b.len() >= FDE_HDR_BYTES && &b[0..8] == FDE_MAGIC);
    let mut g = Guard::acquire(&FDE);
    let st = g.state_mut();
    FdeStatus {
        initialized,
        unlocked: st.key.is_some(),
        sectors: st.sectors,
        key_fp: st.key_fp.clone(),
    }
}

/// Initializes a new authenticated ChaCha20-Poly1305 encrypted data volume at `/disk/fde_vault.img`.
pub fn init_volume(passphrase: &str) -> Result<FdeStatus, &'static str> {
    let pass = passphrase.trim();
    if pass.len() < 4 {
        return Err("FDE passphrase must be at least 4 characters");
    }
    let seed = pit::ticks().to_le_bytes();
    let mut salt_in = Vec::with_capacity(pass.len() + 16);
    salt_in.extend_from_slice(b"WMOS-FDE-SALT-V40");
    salt_in.extend_from_slice(&seed);
    salt_in.extend_from_slice(pass.as_bytes());
    let salt_hash = sha256::digest(&salt_in);
    let mut salt = [0u8; 16];
    salt.copy_from_slice(&salt_hash[..16]);

    let key = pbkdf2_hmac_sha256_32(pass.as_bytes(), &salt);
    let verifier = key_verifier(&key, &salt);
    let key_fp = String::from(&sha256::hex(&verifier)[..16]);

    // Build header (64 B) + 64 zero-initialized encrypted sectors (64 * 528 = 33,792 B)
    let mut img = vec![0u8; FDE_HDR_BYTES + MAX_SECTORS * SECTOR_SEALED];
    img[0..8].copy_from_slice(FDE_MAGIC);
    img[8..12].copy_from_slice(&(MAX_SECTORS as u32).to_le_bytes());
    img[12..16].copy_from_slice(&PBKDF2_ITERS.to_le_bytes());
    img[16..32].copy_from_slice(&salt);
    img[32..64].copy_from_slice(&verifier);

    let zero_plain = [0u8; SECTOR_PLAIN];
    for s in 0..MAX_SECTORS {
        let sealed = seal_sector(&key, &salt, s, &zero_plain);
        let off = FDE_HDR_BYTES + s * SECTOR_SEALED;
        img[off..off + SECTOR_SEALED].copy_from_slice(&sealed);
    }

    fs::write(FDE_VAULT_PATH, &img)?;
    {
        let mut g = Guard::acquire(&FDE);
        let st = g.state_mut();
        st.key = Some(key);
        st.salt = salt;
        st.key_fp = key_fp.clone();
        st.sectors = MAX_SECTORS;
    }

    serial_println!(
        "[wmos] fde init ok sectors={} cipher=chacha20-poly1305-sector key_fp={}",
        MAX_SECTORS,
        key_fp
    );
    Ok(status())
}

/// Unlocks `/disk/fde_vault.img` by verifying the PBKDF2-derived key against the stored header verifier.
pub fn unlock(passphrase: &str) -> Result<FdeStatus, &'static str> {
    let img = fs::read(FDE_VAULT_PATH).ok_or("No FDE vault on /disk/fde_vault.img (run 'fde init <pass>')")?;
    if img.len() < FDE_HDR_BYTES || &img[0..8] != FDE_MAGIC {
        return Err("Corrupt FDE volume header");
    }
    let sectors = u32::from_le_bytes([img[8], img[9], img[10], img[11]]) as usize;
    let mut salt = [0u8; 16];
    salt.copy_from_slice(&img[16..32]);
    let expected_ver = &img[32..64];
    let key = pbkdf2_hmac_sha256_32(passphrase.trim().as_bytes(), &salt);
    let actual_ver = key_verifier(&key, &salt);
    if !hmac::ct_eq(&actual_ver, expected_ver) {
        serial_println!("[wmos] fde unlock DENIED (wrong passphrase)");
        return Err("Invalid FDE passphrase");
    }
    let key_fp = String::from(&sha256::hex(&actual_ver)[..16]);
    {
        let mut g = Guard::acquire(&FDE);
        let st = g.state_mut();
        st.key = Some(key);
        st.salt = salt;
        st.key_fp = key_fp.clone();
        st.sectors = sectors.min(MAX_SECTORS);
    }
    serial_println!("[wmos] fde unlock ok sectors={} key_fp={}", sectors, key_fp);
    Ok(status())
}

/// Locks the FDE volume by zeroizing the in-memory master key.
pub fn lock() {
    let mut g = Guard::acquire(&FDE);
    let st = g.state_mut();
    if let Some(ref mut k) = st.key {
        k.fill(0);
    }
    st.key = None;
    serial_println!("[wmos] fde locked");
}

/// Transparently encrypts and persists `data` (up to 512 B) into encrypted sector `sector`.
pub fn write_sector(sector: usize, data: &[u8]) -> Result<usize, &'static str> {
    let (key, salt, max_sec) = {
        let mut g = Guard::acquire(&FDE);
        let st = g.state_mut();
        let k = st.key.ok_or("FDE volume is locked (run 'fde unlock <pass>')")?;
        (k, st.salt, st.sectors)
    };
    if sector >= max_sec {
        return Err("FDE sector out of bounds");
    }
    let mut img = fs::read(FDE_VAULT_PATH).ok_or("Missing /disk/fde_vault.img")?;
    let off = FDE_HDR_BYTES + sector * SECTOR_SEALED;
    if off + SECTOR_SEALED > img.len() {
        return Err("FDE volume truncated");
    }
    let mut plain = [0u8; SECTOR_PLAIN];
    let n = data.len().min(SECTOR_PLAIN - 2);
    plain[0..2].copy_from_slice(&(n as u16).to_le_bytes());
    plain[2..2 + n].copy_from_slice(&data[..n]);
    let sealed = seal_sector(&key, &salt, sector, &plain);
    img[off..off + SECTOR_SEALED].copy_from_slice(&sealed);
    fs::write(FDE_VAULT_PATH, &img)?;
    serial_println!("[wmos] fde write ok sector={} bytes={}", sector, n);
    Ok(n)
}

/// Transparently reads, authenticates (Poly1305 MAC), and decrypts encrypted sector `sector`.
pub fn read_sector(sector: usize) -> Result<Vec<u8>, &'static str> {
    let (key, salt, max_sec) = {
        let mut g = Guard::acquire(&FDE);
        let st = g.state_mut();
        let k = st.key.ok_or("FDE volume is locked (run 'fde unlock <pass>')")?;
        (k, st.salt, st.sectors)
    };
    if sector >= max_sec {
        return Err("FDE sector out of bounds");
    }
    let img = fs::read(FDE_VAULT_PATH).ok_or("Missing /disk/fde_vault.img")?;
    let off = FDE_HDR_BYTES + sector * SECTOR_SEALED;
    if off + SECTOR_SEALED > img.len() {
        return Err("FDE volume truncated");
    }
    let plain = open_sector(&key, &salt, sector, &img[off..off + SECTOR_SEALED])
        .ok_or("FDE sector Poly1305 authentication failed (tampering detected)")?;
    let len = (u16::from_le_bytes([plain[0], plain[1]]) as usize).min(SECTOR_PLAIN - 2);
    serial_println!("[wmos] fde read ok sector={} bytes={}", sector, len);
    Ok(plain[2..2 + len].to_vec())
}
