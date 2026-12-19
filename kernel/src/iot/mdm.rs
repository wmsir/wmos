//! Enterprise MDM Agent, RFC 8032 Ed25519 Signed Remote Policy, and Canary OTA Cohort Engine.
//!
//! Cryptographic contract shared with `tools/wmos_mdm_server.py`:
//! - Root trust anchor: [`MDM_ROOT_SEED`] / [`mdm_root_public_key`] (RFC 8032 Ed25519).
//! - Canonical signed payload: `"WMOS-MDM-POLICY1:v=<ver>|ch=<ch>|canary=<pct>|fde=<0|1>|nousb=<0|1>|locksec=<sec>|rlock=<0|1>|rwipe=<0|1>|revoked=<n>[|<byte_len>:<id>]*"`
//!   with `revoked_licenses` sorted ascending by UTF-8 code-point order.
//! - Deterministic Canary OTA bucketing: `SHA-256("WMOS-CANARY:" || device_id)[0] % 100`.

use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use core::fmt::Write as _;

use crate::arch::sync::{TicketSpinLock, LOCK_LEVEL_SUBSYSTEM};
use crate::crypto::{ed25519, sha256};
use crate::serial_println;

/// Embedded WMOS Enterprise MDM Root Ed25519 Signing Seed (32 bytes, RFC 8032).
/// Matches `MDM_ROOT_SEED` in `tools/wmos_mdm_server.py`.
#[allow(dead_code)]
pub const MDM_ROOT_SEED: [u8; 32] = [
    0x57, 0x4D, 0x4F, 0x53, 0x4D, 0x44, 0x4D, 0x31,
    0x90, 0xA1, 0xB2, 0xC3, 0xD4, 0xE5, 0xF6, 0x07,
    0x18, 0x29, 0x3A, 0x4B, 0x5C, 0x6D, 0x7E, 0x8F,
    0x45, 0x56, 0x67, 0x78, 0x89, 0x9A, 0xAB, 0xBC,
];

const POLICY_DOMAIN_PREFIX: &str = "WMOS-MDM-POLICY1:";
const CANARY_DOMAIN_PREFIX: &[u8] = b"WMOS-CANARY:";

/// Release channel controlled by Enterprise MDM policy.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MdmChannel {
    Stable,
    Beta,
    Canary,
}

impl MdmChannel {
    /// Returns the canonical lowercase channel identifier used in signed policy payloads.
    #[allow(dead_code)]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Stable => "stable",
            Self::Beta => "beta",
            Self::Canary => "canary",
        }
    }

    /// Parses a channel name (`stable`, `beta`, or `canary`, ASCII case-insensitive).
    #[allow(dead_code)]
    pub fn parse(raw: &str) -> Option<Self> {
        let s = raw.trim();
        if s.eq_ignore_ascii_case("stable") {
            Some(Self::Stable)
        } else if s.eq_ignore_ascii_case("beta") {
            Some(Self::Beta)
        } else if s.eq_ignore_ascii_case("canary") {
            Some(Self::Canary)
        } else {
            None
        }
    }
}

/// Signed enterprise security, compliance, OTA rollout, and license revocation policy.
#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MdmPolicy {
    pub policy_version: u32,
    pub channel: MdmChannel,
    pub canary_pct: u8,
    pub require_fde: bool,
    pub disallow_usb_storage: bool,
    pub screen_lock_timeout_sec: u32,
    pub remote_lock: bool,
    pub remote_wipe: bool,
    pub revoked_licenses: Vec<String>,
}

impl Default for MdmPolicy {
    fn default() -> Self {
        Self {
            policy_version: 0,
            channel: MdmChannel::Stable,
            canary_pct: 0,
            require_fde: false,
            disallow_usb_storage: false,
            screen_lock_timeout_sec: 300,
            remote_lock: false,
            remote_wipe: false,
            revoked_licenses: Vec::new(),
        }
    }
}

/// Active device MDM enrollment record and enforced runtime flags.
#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MdmEnrollment {
    pub enrolled: bool,
    pub org_id: String,
    pub device_id: String,
    pub server_url: String,
    pub policy_version: u32,
    pub channel: MdmChannel,
    pub remote_locked: bool,
    pub license_revoked: bool,
}

impl Default for MdmEnrollment {
    fn default() -> Self {
        Self {
            enrolled: false,
            org_id: String::new(),
            device_id: String::new(),
            server_url: String::new(),
            policy_version: 0,
            channel: MdmChannel::Stable,
            remote_locked: false,
            license_revoked: false,
        }
    }
}

#[derive(Clone, Default)]
struct MdmState {
    enrollment: MdmEnrollment,
    policy: MdmPolicy,
}

static MDM_STATE: TicketSpinLock<Option<MdmState>> =
    TicketSpinLock::with_level(None, LOCK_LEVEL_SUBSYSTEM, "mdm_state");

#[allow(dead_code)]
fn matches_revoked_list(list: &[String], hw_id: &str) -> bool {
    let target = hw_id.trim();
    if target.is_empty() {
        return false;
    }
    list.iter()
        .any(|entry| entry.trim().eq_ignore_ascii_case(target))
}

/// Derives the 32-byte RFC 8032 Ed25519 MDM root public key from [`MDM_ROOT_SEED`].
#[allow(dead_code)]
pub fn mdm_root_public_key() -> [u8; 32] {
    ed25519::public_key(&MDM_ROOT_SEED)
}

/// Encodes `policy` into the unambiguous `"WMOS-MDM-POLICY1:"` canonical byte stream signed by Ed25519.
#[allow(dead_code)]
pub fn policy_canonical_bytes(policy: &MdmPolicy) -> Vec<u8> {
    let mut sorted_revoked: Vec<&str> = policy
        .revoked_licenses
        .iter()
        .map(|s| s.as_str())
        .collect();
    sorted_revoked.sort_unstable();

    let mut out = String::with_capacity(128 + sorted_revoked.len() * 24);
    out.push_str(POLICY_DOMAIN_PREFIX);
    let _ = write!(
        &mut out,
        "v={}|ch={}|canary={}|fde={}|nousb={}|locksec={}|rlock={}|rwipe={}|revoked={}",
        policy.policy_version,
        policy.channel.as_str(),
        policy.canary_pct,
        u8::from(policy.require_fde),
        u8::from(policy.disallow_usb_storage),
        policy.screen_lock_timeout_sec,
        u8::from(policy.remote_lock),
        u8::from(policy.remote_wipe),
        sorted_revoked.len(),
    );
    for id in sorted_revoked {
        let _ = write!(&mut out, "|{}:{}", id.len(), id);
    }
    out.into_bytes()
}

/// Produces a deterministic 64-byte RFC 8032 Ed25519 signature over `policy` using [`MDM_ROOT_SEED`].
#[allow(dead_code)]
pub fn sign_policy(policy: &MdmPolicy) -> [u8; 64] {
    let canonical = policy_canonical_bytes(policy);
    ed25519::sign(&MDM_ROOT_SEED, &canonical)
}

/// Pure cryptographic verification of `sig` over `policy` against [`mdm_root_public_key`].
#[allow(dead_code)]
pub fn verify_policy(policy: &MdmPolicy, sig: &[u8; 64]) -> bool {
    if policy.canary_pct > 100 {
        return false;
    }
    let pubkey = mdm_root_public_key();
    let canonical = policy_canonical_bytes(policy);
    ed25519::verify(&pubkey, &canonical, sig)
}

/// Verifies the Ed25519 signature and monotonic version of `policy`, then atomically applies it.
#[allow(dead_code)]
pub fn verify_and_apply_policy(
    policy: MdmPolicy,
    sig: &[u8; 64],
) -> Result<(), &'static str> {
    if policy.canary_pct > 100 {
        return Err("Invalid MDM canary_pct (must be 0..=100)");
    }
    let pubkey = mdm_root_public_key();
    let canonical = policy_canonical_bytes(&policy);
    if !ed25519::verify(&pubkey, &canonical, sig) {
        return Err("MDM policy Ed25519 signature verification failed");
    }

    let mut guard = MDM_STATE.lock();
    let st = guard.get_or_insert_with(MdmState::default);
    if policy.policy_version < st.policy.policy_version {
        return Err("MDM policy rollback rejected");
    }

    st.enrollment.policy_version = policy.policy_version;
    st.enrollment.channel = policy.channel;
    st.enrollment.remote_locked = policy.remote_lock;
    st.enrollment.license_revoked =
        matches_revoked_list(&policy.revoked_licenses, &st.enrollment.device_id);
    st.policy = policy;
    Ok(())
}

/// Computes the deterministic Canary OTA cohort bucket (`0..=99`) for `device_id` via
/// `SHA-256("WMOS-CANARY:" || device_id)[0] % 100`.
#[allow(dead_code)]
pub fn device_canary_bucket(device_id: &str) -> u8 {
    let mut hasher = sha256::Sha256::new();
    hasher.update(CANARY_DOMAIN_PREFIX);
    hasher.update(device_id.as_bytes());
    let digest = hasher.finalize();
    digest[0] % 100
}

/// Returns `true` when `device_id` falls inside the active Canary rollout cohort (`0..rollout_pct`).
#[allow(dead_code)]
pub fn is_eligible_for_canary(device_id: &str, rollout_pct: u8) -> bool {
    if rollout_pct == 0 {
        return false;
    }
    if rollout_pct >= 100 {
        return true;
    }
    device_canary_bucket(device_id) < rollout_pct
}

/// Checks whether `hw_id` is listed in the active signed MDM policy's license revocation list.
#[allow(dead_code)]
pub fn is_license_revoked(hw_id: &str) -> bool {
    let mut guard = MDM_STATE.lock();
    let st = guard.get_or_insert_with(MdmState::default);
    matches_revoked_list(&st.policy.revoked_licenses, hw_id)
}

/// Enrolls this device into an enterprise MDM organization and returns the updated enrollment state.
#[allow(dead_code)]
pub fn enroll(org_id: &str, device_id: &str, server_url: &str) -> MdmEnrollment {
    let clean_org = String::from(org_id.trim());
    let clean_dev = String::from(device_id.trim());
    let clean_url = String::from(server_url.trim());

    let mut guard = MDM_STATE.lock();
    let st = guard.get_or_insert_with(MdmState::default);
    st.enrollment = MdmEnrollment {
        enrolled: true,
        org_id: clean_org,
        device_id: clean_dev.clone(),
        server_url: clean_url,
        policy_version: st.policy.policy_version,
        channel: st.policy.channel,
        remote_locked: st.policy.remote_lock,
        license_revoked: matches_revoked_list(&st.policy.revoked_licenses, &clean_dev),
    };
    st.enrollment.clone()
}

/// Returns a cloned snapshot of the current [`MdmEnrollment`] status.
#[allow(dead_code)]
pub fn status() -> MdmEnrollment {
    let mut guard = MDM_STATE.lock();
    guard.get_or_insert_with(MdmState::default).enrollment.clone()
}

/// Returns a cloned snapshot of the active verified [`MdmPolicy`].
#[allow(dead_code)]
pub fn policy() -> MdmPolicy {
    let mut guard = MDM_STATE.lock();
    guard.get_or_insert_with(MdmState::default).policy.clone()
}

#[allow(dead_code)]
fn run_selftest_inner() -> (bool, u8) {
    const TEST_ORG: &str = "wmos-enterprise";
    const TEST_DEV: &str = "WMOS-HW-SELFTEST-01";
    const TEST_URL: &str = "http://10.0.2.2:18095";
    const REVOKED_LIC: &str = "WMOS-LIC-REVOKED-01";
    const VALID_LIC: &str = "WMOS-LIC-ACTIVE-99";

    let enr = enroll(TEST_ORG, TEST_DEV, TEST_URL);
    if !enr.enrolled
        || enr.org_id != TEST_ORG
        || enr.device_id != TEST_DEV
        || enr.server_url != TEST_URL
        || enr.remote_locked
        || enr.license_revoked
    {
        return (false, 0);
    }

    let signed_policy = MdmPolicy {
        policy_version: 1,
        channel: MdmChannel::Canary,
        canary_pct: 25,
        require_fde: true,
        disallow_usb_storage: true,
        screen_lock_timeout_sec: 120,
        remote_lock: false,
        remote_wipe: false,
        revoked_licenses: vec![String::from(REVOKED_LIC)],
    };

    let sig = sign_policy(&signed_policy);
    if !verify_policy(&signed_policy, &sig) {
        return (false, 0);
    }
    if verify_and_apply_policy(signed_policy.clone(), &sig).is_err() {
        return (false, 0);
    }

    let applied = policy();
    let cur_status = status();
    if applied != signed_policy
        || !applied.require_fde
        || applied.canary_pct != 25
        || cur_status.policy_version != 1
        || cur_status.channel != MdmChannel::Canary
    {
        return (false, 0);
    }

    // 1-bit signature tamper MUST be rejected.
    let mut tampered_sig = sig;
    tampered_sig[0] ^= 0x01;
    if verify_and_apply_policy(signed_policy.clone(), &tampered_sig).is_ok() {
        return (false, 0);
    }

    // Payload tamper with original signature MUST be rejected.
    let mut tampered_policy = signed_policy.clone();
    tampered_policy.require_fde = false;
    if verify_and_apply_policy(tampered_policy, &sig).is_ok() {
        return (false, 0);
    }

    // Policy version rollback MUST be rejected even with a valid signature.
    let mut rollback_policy = signed_policy.clone();
    rollback_policy.policy_version = 0;
    let rollback_sig = sign_policy(&rollback_policy);
    if verify_and_apply_policy(rollback_policy, &rollback_sig).is_ok() {
        return (false, 0);
    }

    // Deterministic Canary OTA cohort bucketing and threshold boundaries.
    let bucket_a = device_canary_bucket(TEST_DEV);
    let bucket_b = device_canary_bucket(TEST_DEV);
    if bucket_a != bucket_b || bucket_a >= 100 {
        return (false, bucket_a);
    }
    if is_eligible_for_canary(TEST_DEV, 0) || !is_eligible_for_canary(TEST_DEV, 100) {
        return (false, bucket_a);
    }
    if is_eligible_for_canary(TEST_DEV, bucket_a)
        || !is_eligible_for_canary(TEST_DEV, bucket_a + 1)
    {
        return (false, bucket_a);
    }

    // License revocation check against active policy.
    if !is_license_revoked(REVOKED_LIC) || is_license_revoked(VALID_LIC) {
        return (false, bucket_a);
    }

    // Remote lock transitions enrollment into locked state before final cleanup.
    let mut lock_policy = signed_policy;
    lock_policy.policy_version = 2;
    lock_policy.remote_lock = true;
    let lock_sig = sign_policy(&lock_policy);
    if verify_and_apply_policy(lock_policy, &lock_sig).is_err() || !status().remote_locked {
        return (false, bucket_a);
    }

    (true, bucket_a)
}

/// Runs end-to-end MDM enrollment, RFC 8032 Ed25519 policy verification, tamper rejection,
/// canary cohort determinism, and license revocation self-tests, then restores clean non-locked state.
#[allow(dead_code)]
pub fn mdm_selftest() -> bool {
    let saved = {
        let mut guard = MDM_STATE.lock();
        let prev = guard.clone();
        *guard = Some(MdmState::default());
        prev
    };

    let (ok, bucket) = run_selftest_inner();

    // Always restore clean non-locked state regardless of test outcome.
    {
        let mut guard = MDM_STATE.lock();
        let mut restored = saved.unwrap_or_default();
        restored.enrollment.remote_locked = false;
        restored.policy.remote_lock = false;
        restored.policy.remote_wipe = false;
        *guard = Some(restored);
    }

    let clean = !status().remote_locked && !policy().remote_lock && !policy().remote_wipe;
    let passed = ok && clean;
    if passed {
        let pub_hex = ed25519::hex_encode(&mdm_root_public_key());
        serial_println!(
            "[wmos] mdm selftest ok bucket={} pub={}",
            bucket,
            &pub_hex[..16]
        );
    }
    passed
}
