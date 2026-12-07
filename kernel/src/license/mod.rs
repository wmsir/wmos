use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::arch::asm;
use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicBool, Ordering};

use crate::arch::cpu;
use crate::crypto::sha256;
use crate::drivers::nic;
use crate::fs;
use crate::serial_println;

/// Commercial edition tier unlocked by the offline hardware-bound license key.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum LicenseTier {
    Community,
    Pro,
    Enterprise,
}

impl LicenseTier {
    /// Returns the human-readable tier label.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Community => "Community",
            Self::Pro => "Pro",
            Self::Enterprise => "Enterprise",
        }
    }

    /// Returns the short uppercase tier tag used in license keys and serial logs.
    pub const fn code(self) -> &'static str {
        match self {
            Self::Community => "COM",
            Self::Pro => "PRO",
            Self::Enterprise => "ENT",
        }
    }
}

/// Turnkey appliance operating persona.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ApplianceMode {
    Desktop,
    Nas,
    Router,
    ThinClient,
    Sandbox,
}

impl ApplianceMode {
    /// Returns the lowercase mode identifier.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Desktop => "desktop",
            Self::Nas => "nas",
            Self::Router => "router",
            Self::ThinClient => "thinclient",
            Self::Sandbox => "sandbox",
        }
    }
}

/// Active hardware identity, license tier, appliance mode, and license key.
#[derive(Clone)]
pub struct LicenseInfo {
    pub hw_id: String,
    pub tier: LicenseTier,
    pub mode: ApplianceMode,
    pub key: String,
}

struct LicenseLock {
    locked: AtomicBool,
    inner: UnsafeCell<Option<LicenseInfo>>,
}

unsafe impl Sync for LicenseLock {}

static LICENSE: LicenseLock = LicenseLock {
    locked: AtomicBool::new(false),
    inner: UnsafeCell::new(None),
};

struct IrqGuard<'a> {
    lock: &'a LicenseLock,
    saved_if: bool,
}

impl<'a> IrqGuard<'a> {
    fn acquire(lock: &'a LicenseLock) -> Self {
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

    #[inline]
    fn slot_mut(&mut self) -> &mut Option<LicenseInfo> {
        unsafe { &mut *self.lock.inner.get() }
    }
}

impl Drop for IrqGuard<'_> {
    fn drop(&mut self) {
        self.lock.locked.store(false, Ordering::Release);
        if self.saved_if {
            cpu::sti();
        }
    }
}

#[inline]
fn cpuid(leaf: u32) -> (u32, u32, u32, u32) {
    let eax: u32;
    let ebx: u32;
    let ecx: u32;
    let edx: u32;
    unsafe {
        asm!(
            "push rbx",
            "cpuid",
            "mov {ebx_out:e}, ebx",
            "pop rbx",
            inout("eax") leaf => eax,
            ebx_out = out(reg) ebx,
            out("ecx") ecx,
            out("edx") edx,
            options(nomem, preserves_flags)
        );
    }
    (eax, ebx, ecx, edx)
}

fn derive_hw_id() -> String {
    let mut seed = Vec::with_capacity(32);
    let (_, b0, c0, d0) = cpuid(0);
    let (a1, _, _, _) = cpuid(1);
    seed.extend_from_slice(&b0.to_le_bytes());
    seed.extend_from_slice(&d0.to_le_bytes());
    seed.extend_from_slice(&c0.to_le_bytes());
    seed.extend_from_slice(&a1.to_le_bytes());

    if let Some(nic_info) = nic::info() {
        seed.extend_from_slice(&nic_info.mac);
    } else {
        seed.extend_from_slice(b"WMOS-HW");
    }

    let hex = sha256::hex(&seed);
    let mut out = String::with_capacity(12);
    for ch in hex.chars().take(12) {
        out.push(ch.to_ascii_uppercase());
    }
    out
}

fn sign_key(hw_id: &str, tier: LicenseTier) -> String {
    let payload = format!("WMOS-V7-LIC|{}|{}", hw_id, tier.code());
    let digest = sha256::hex(payload.as_bytes());
    let mut sig = String::with_capacity(12);
    for ch in digest.chars().take(12) {
        sig.push(ch.to_ascii_uppercase());
    }
    format!("WMOS-{}-{}", tier.code(), sig)
}

fn verify_key_for_hw(hw_id: &str, key: &str) -> Option<(LicenseTier, String)> {
    let normalized = key.trim().to_ascii_uppercase();
    for tier in [
        LicenseTier::Enterprise,
        LicenseTier::Pro,
        LicenseTier::Community,
    ] {
        let expected = sign_key(hw_id, tier);
        if normalized == expected {
            return Some((tier, expected));
        }
    }
    None
}

/// Initializes the hardware-bound offline license engine and loads `/disk/license.key` if present.
pub fn init() {
    let hw_id = derive_hw_id();
    let mut tier = LicenseTier::Community;
    let mut key = sign_key(&hw_id, LicenseTier::Community);

    if let Some(saved) = fs::read_to_string("disk/license.key") {
        if let Some((loaded_tier, canonical_key)) = verify_key_for_hw(&hw_id, &saved) {
            tier = loaded_tier;
            key = canonical_key;
        }
    }

    {
        let mut guard = IrqGuard::acquire(&LICENSE);
        *guard.slot_mut() = Some(LicenseInfo {
            hw_id: hw_id.clone(),
            tier,
            mode: ApplianceMode::Desktop,
            key,
        });
    }

    serial_println!("[wmos] license ok hw={} tier={}", hw_id, tier.code());
}

/// Returns a snapshot of the active [`LicenseInfo`].
pub fn info() -> LicenseInfo {
    let mut guard = IrqGuard::acquire(&LICENSE);
    guard.slot_mut().clone().unwrap_or(LicenseInfo {
        hw_id: String::from("000000000000"),
        tier: LicenseTier::Community,
        mode: ApplianceMode::Desktop,
        key: String::new(),
    })
}

/// Generates a valid hardware-bound offline license key for `tier`.
pub fn generate_key(tier: LicenseTier) -> String {
    let hw_id = info().hw_id;
    sign_key(&hw_id, tier)
}

/// Validates and activates a case-insensitive license key, persisting `/disk/license.key` when writable.
pub fn activate(key: &str) -> Result<LicenseTier, &'static str> {
    let hw_id = info().hw_id;
    let Some((tier, canonical)) = verify_key_for_hw(&hw_id, key) else {
        return Err("Invalid hardware-bound license key");
    };

    {
        let mut guard = IrqGuard::acquire(&LICENSE);
        if let Some(st) = guard.slot_mut() {
            st.tier = tier;
            st.key = canonical.clone();
        }
    }

    if fs::is_disk_mounted() && !fs::is_disk_readonly() {
        let _ = fs::write("disk/license.key", canonical.as_bytes());
    }

    let tier_label = match tier {
        LicenseTier::Community => "COMMUNITY",
        LicenseTier::Pro => "PRO",
        LicenseTier::Enterprise => "ENTERPRISE",
    };
    serial_println!("[wmos] license activated tier={}", tier_label);
    Ok(tier)
}

/// Sets the active turnkey appliance operating persona.
pub fn set_mode(mode: ApplianceMode) {
    {
        let mut guard = IrqGuard::acquire(&LICENSE);
        if let Some(st) = guard.slot_mut() {
            st.mode = mode;
        }
    }
    serial_println!("[wmos] appliance mode={}", mode.as_str());
}

/// Runs a non-mutating license signature self-test against the derived hardware ID.
pub fn self_test() -> bool {
    let hw = info().hw_id;
    let pro_key = sign_key(&hw, LicenseTier::Pro);
    let lower_key = pro_key.to_ascii_lowercase();
    let valid_lower = matches!(
        verify_key_for_hw(&hw, &lower_key),
        Some((LicenseTier::Pro, _))
    );
    let invalid_rejected = verify_key_for_hw(&hw, "WMOS-PRO-000000000000").is_none();
    valid_lower && invalid_rejected
}
