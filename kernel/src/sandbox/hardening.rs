//! Kernel Production Security Hardening & RCU Reclamation (`sandbox/hardening.rs`).
//!
//! Pure-Rust `#![no_std]` implementations of four production hardening subsystems:
//! 1. **Mandatory Syscall Policy Enforcer (`MandatorySecurityGate`)**: combines
//!    PID/MNT/NET/IPC/USER namespace isolation, Cgroup v2 hard memory/CPU/PID
//!    quotas (`-ENOMEM` / `-EAGAIN` rejection), and classic BPF `seccomp-bpf`
//!    filter evaluation (`crate::user::linux_abi_ext`) in one atomic gate.
//! 2. **zRAM Compressed Swap Pool (`ZramSwapPool`)**: pure-integer LZ77 + RLE
//!    compressor/decompressor over 4 KiB pages with SHA-256 integrity checks.
//! 3. **TPM 2.0 PCR-Sealed FDE Auto-Unseal & dm-verity Root Merkle Verifier**:
//!    ChaCha20-Poly1305 PCR0+PCR7 key sealing/unsealing plus domain-separated
//!    SHA-256 Merkle verification over 4 KiB read-only root blocks (`DmVerityTree`).
//! 4. **Multi-Core RCU Epoch Reclamation (`RcuDomain`)**: per-CPU reader tracking,
//!    monotonic grace-period epochs, and deferred callback retirement.

#![allow(dead_code)]

use alloc::boxed::Box;
use alloc::collections::BTreeMap;
use alloc::vec;
use alloc::vec::Vec;
use core::cell::UnsafeCell;
use core::sync::atomic::{fence, AtomicBool, AtomicU32, AtomicU64, Ordering};

use crate::crypto::chacha20;
use crate::crypto::hmac::ct_eq;
use crate::crypto::sha256::{self, Sha256};
use crate::sandbox::cgroup::{self, CgroupLimits};
use crate::user::linux_abi_ext::{
    eval_seccomp_bpf, validate_bpf_program, SeccompData, SockFilter, AUDIT_ARCH_X86_64, BPF_ABS,
    BPF_JEQ, BPF_JMP, BPF_K, BPF_LD, BPF_RET, BPF_W, EAGAIN, EINVAL, ENOMEM, EPERM,
    SECCOMP_DATA_NR_OFF, SECCOMP_RET_ACTION_FULL, SECCOMP_RET_ALLOW, SECCOMP_RET_DATA,
    SECCOMP_RET_ERRNO, SECCOMP_RET_LOG, SECCOMP_RET_TRACE,
};

// ============================================================================
// 1. Mandatory Syscall Policy Enforcer (Namespaces + Cgroup v2 + seccomp-bpf)
// ============================================================================

/// Isolated PID namespace (`CLONE_NEWPID`).
pub const NS_PID: u32 = cgroup::NS_PID;
/// Isolated network namespace (`CLONE_NEWNET`).
pub const NS_NET: u32 = cgroup::NS_NET;
/// Isolated mount namespace (`CLONE_NEWNS`).
pub const NS_MNT: u32 = cgroup::NS_MNT;
/// Isolated IPC namespace (`CLONE_NEWIPC`).
pub const NS_IPC: u32 = cgroup::NS_IPC;
/// Isolated user namespace (`CLONE_NEWUSER`).
pub const NS_USER: u32 = 1 << 5;
/// Bitmask covering all five hardened isolation namespaces.
pub const NS_ALL: u32 = NS_PID | NS_NET | NS_MNT | NS_IPC | NS_USER;

/// Assigned namespace identifiers for a sandbox domain.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NamespaceIds {
    pub pid_ns: u32,
    pub mnt_ns: u32,
    pub net_ns: u32,
    pub ipc_ns: u32,
    pub user_ns: u32,
}

impl NamespaceIds {
    /// Returns the default host root namespace tuple (all IDs `0`).
    pub const fn host() -> Self {
        Self {
            pid_ns: 0,
            mnt_ns: 0,
            net_ns: 0,
            ipc_ns: 0,
            user_ns: 0,
        }
    }
}

/// Hard resource quotas and active namespace isolation flags for a sandbox domain.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SandboxResourceQuota {
    pub mem_max_bytes: u64,
    pub cpu_max_us_per_100ms: u32,
    pub max_pids: u16,
    pub io_max_bps: u64,
    pub isolation_mask: u32,
}

impl SandboxResourceQuota {
    /// Converts the cgroup-visible fields into a [`CgroupLimits`] descriptor.
    pub const fn to_cgroup_limits(self) -> CgroupLimits {
        CgroupLimits {
            cpu_max_us_per_100ms: self.cpu_max_us_per_100ms,
            mem_max_bytes: self.mem_max_bytes,
            max_pids: self.max_pids,
            io_max_bps: self.io_max_bps,
            namespaces: self.isolation_mask & cgroup::NS_ALL,
        }
    }
}

/// Live accounting and security-gate enforcement counters for a sandbox domain.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SandboxResourceState {
    pub mem_current_bytes: u64,
    pub period_cpu_us: u64,
    pub cpu_used_us: u64,
    pub active_pids: u16,
    pub oom_rejects: u64,
    pub pid_rejects: u64,
    pub cpu_throttles: u64,
    pub seccomp_denies: u64,
    pub ns_denies: u64,
    pub allowed_calls: u64,
}

/// Syscall operation class evaluated against namespace and Cgroup v2 gates.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SyscallClass {
    General,
    Alloc { bytes: u64 },
    Free { bytes: u64 },
    Fork,
    ExitPid,
    CpuCharge { us: u64 },
    NetAccess { target_ns_id: u32 },
    MountAccess { target_ns_id: u32 },
    IpcAccess { target_ns_id: u32 },
    PidSignal { target_ns_id: u32 },
    PrivilegeChange { target_uid: u32 },
}

struct SandboxDomain {
    ns: NamespaceIds,
    quota: SandboxResourceQuota,
    state: SandboxResourceState,
    user_ns_root_mapped: bool,
    seccomp_prog: Option<Vec<SockFilter>>,
}

/// Unified mandatory security enforcer combining namespace isolation, Cgroup v2
/// hard limits, and classic BPF `seccomp-bpf` syscall filtering.
pub struct MandatorySecurityGate {
    domains: BTreeMap<u32, SandboxDomain>,
}

impl Default for MandatorySecurityGate {
    fn default() -> Self {
        Self::new()
    }
}

impl MandatorySecurityGate {
    /// Creates an empty mandatory security gate.
    pub fn new() -> Self {
        Self {
            domains: BTreeMap::new(),
        }
    }

    /// Registers a sandbox domain with explicit namespace IDs, hard quotas, and
    /// an optional validated classic BPF `seccomp-bpf` filter program.
    pub fn register_sandbox(
        &mut self,
        sandbox_id: u32,
        ns: NamespaceIds,
        quota: SandboxResourceQuota,
        user_ns_root_mapped: bool,
        seccomp_prog: Option<Vec<SockFilter>>,
    ) -> Result<(), &'static str> {
        if (quota.isolation_mask & !NS_ALL) != 0 {
            return Err("hardening: invalid namespace isolation mask");
        }
        if self.domains.contains_key(&sandbox_id) {
            return Err("hardening: sandbox already registered");
        }
        if let Some(ref prog) = seccomp_prog {
            validate_bpf_program(prog)?;
        }
        self.domains.insert(
            sandbox_id,
            SandboxDomain {
                ns,
                quota,
                state: SandboxResourceState::default(),
                user_ns_root_mapped,
                seccomp_prog,
            },
        );
        Ok(())
    }

    /// Installs or replaces the validated `seccomp-bpf` filter for `sandbox_id`.
    pub fn attach_seccomp_filter(
        &mut self,
        sandbox_id: u32,
        prog: Vec<SockFilter>,
    ) -> Result<(), &'static str> {
        validate_bpf_program(&prog)?;
        let domain = self
            .domains
            .get_mut(&sandbox_id)
            .ok_or("hardening: sandbox not found")?;
        domain.seccomp_prog = Some(prog);
        Ok(())
    }

    /// Removes `sandbox_id` and its policy state.
    pub fn unregister_sandbox(&mut self, sandbox_id: u32) -> bool {
        self.domains.remove(&sandbox_id).is_some()
    }

    /// Replenishes the active 100 ms CFS CPU quota window for `sandbox_id`.
    pub fn reset_cpu_period(&mut self, sandbox_id: u32) -> bool {
        let Some(domain) = self.domains.get_mut(&sandbox_id) else {
            return false;
        };
        domain.state.period_cpu_us = 0;
        true
    }

    /// Returns a copy of live resource accounting and rejection counters.
    pub fn state(&self, sandbox_id: u32) -> Option<SandboxResourceState> {
        self.domains.get(&sandbox_id).map(|d| d.state)
    }

    /// Authorizes a single syscall against `seccomp-bpf`, namespace boundaries,
    /// and Cgroup v2 hard quotas without mutating counters on denial.
    ///
    /// Returns `Ok(())` when permitted, or a negated Linux errno (`-EPERM`,
    /// `-ENOMEM`, `-EAGAIN`, or the filter's `SECCOMP_RET_ERRNO` payload).
    pub fn authorize_syscall(
        &mut self,
        sandbox_id: u32,
        nr: u32,
        args: [u64; 6],
        class: SyscallClass,
    ) -> Result<(), i64> {
        let Some(domain) = self.domains.get_mut(&sandbox_id) else {
            return Err(EPERM);
        };

        // 1. Evaluate classic BPF seccomp-bpf filter first (fail closed).
        if let Some(ref prog) = domain.seccomp_prog {
            let data = SeccompData {
                nr,
                arch: AUDIT_ARCH_X86_64,
                instruction_pointer: 0,
                args,
            };
            let verdict = eval_seccomp_bpf(prog, &data);
            let action = verdict & SECCOMP_RET_ACTION_FULL;
            match action {
                SECCOMP_RET_ALLOW | SECCOMP_RET_LOG | SECCOMP_RET_TRACE => {}
                SECCOMP_RET_ERRNO => {
                    domain.state.seccomp_denies = domain.state.seccomp_denies.saturating_add(1);
                    let code = (verdict & SECCOMP_RET_DATA) as i64;
                    return Err(if code == 0 { EPERM } else { -code });
                }
                _ => {
                    domain.state.seccomp_denies = domain.state.seccomp_denies.saturating_add(1);
                    return Err(EPERM);
                }
            }
        }

        // 2. Enforce PID / MNT / NET / IPC / USER namespace boundaries.
        let mask = domain.quota.isolation_mask;
        let ns_allowed = match class {
            SyscallClass::NetAccess { target_ns_id } => {
                (mask & NS_NET) == 0 || target_ns_id == domain.ns.net_ns
            }
            SyscallClass::MountAccess { target_ns_id } => {
                (mask & NS_MNT) == 0 || target_ns_id == domain.ns.mnt_ns
            }
            SyscallClass::IpcAccess { target_ns_id } => {
                (mask & NS_IPC) == 0 || target_ns_id == domain.ns.ipc_ns
            }
            SyscallClass::PidSignal { target_ns_id } => {
                (mask & NS_PID) == 0 || target_ns_id == domain.ns.pid_ns
            }
            SyscallClass::PrivilegeChange { target_uid } => {
                (mask & NS_USER) == 0 || target_uid != 0 || domain.user_ns_root_mapped
            }
            SyscallClass::General
            | SyscallClass::Alloc { .. }
            | SyscallClass::Free { .. }
            | SyscallClass::Fork
            | SyscallClass::ExitPid
            | SyscallClass::CpuCharge { .. } => true,
        };
        if !ns_allowed {
            domain.state.ns_denies = domain.state.ns_denies.saturating_add(1);
            return Err(EPERM);
        }

        // 3. Enforce Cgroup v2 memory, PID, and CPU hard quotas.
        match class {
            SyscallClass::Alloc { bytes } => match domain.state.mem_current_bytes.checked_add(bytes)
            {
                Some(next) if next <= domain.quota.mem_max_bytes => {
                    domain.state.mem_current_bytes = next;
                }
                _ => {
                    domain.state.oom_rejects = domain.state.oom_rejects.saturating_add(1);
                    return Err(ENOMEM);
                }
            },
            SyscallClass::Free { bytes } => {
                domain.state.mem_current_bytes = domain.state.mem_current_bytes.saturating_sub(bytes);
            }
            SyscallClass::Fork => {
                if domain.state.active_pids >= domain.quota.max_pids {
                    domain.state.pid_rejects = domain.state.pid_rejects.saturating_add(1);
                    return Err(EAGAIN);
                }
                domain.state.active_pids = domain.state.active_pids.saturating_add(1);
            }
            SyscallClass::ExitPid => {
                domain.state.active_pids = domain.state.active_pids.saturating_sub(1);
            }
            SyscallClass::CpuCharge { us } => {
                let quota = domain.quota.cpu_max_us_per_100ms as u64;
                match domain.state.period_cpu_us.checked_add(us) {
                    Some(next) if next <= quota => {
                        domain.state.period_cpu_us = next;
                        domain.state.cpu_used_us = domain.state.cpu_used_us.saturating_add(us);
                    }
                    _ => {
                        domain.state.cpu_throttles = domain.state.cpu_throttles.saturating_add(1);
                        return Err(EAGAIN);
                    }
                }
            }
            SyscallClass::General
            | SyscallClass::NetAccess { .. }
            | SyscallClass::MountAccess { .. }
            | SyscallClass::IpcAccess { .. }
            | SyscallClass::PidSignal { .. }
            | SyscallClass::PrivilegeChange { .. } => {}
        }

        domain.state.allowed_calls = domain.state.allowed_calls.saturating_add(1);
        Ok(())
    }
}

/// Builds a classic BPF `seccomp-bpf` allowlist permitting only `allowed_nrs`
/// (up to 255 entries due to 8-bit classic BPF jump offsets) and returning
/// `SECCOMP_RET_ERRNO | (-EPERM)` for every other syscall number.
pub fn build_syscall_allowlist_bpf(allowed_nrs: &[u32]) -> Vec<SockFilter> {
    assert!(
        allowed_nrs.len() <= u8::MAX as usize,
        "seccomp allowlist exceeds classic BPF 8-bit jump range"
    );
    let mut prog = Vec::with_capacity(allowed_nrs.len() + 3);
    prog.push(SockFilter::stmt(BPF_LD | BPF_W | BPF_ABS, SECCOMP_DATA_NR_OFF));
    let total = allowed_nrs.len();
    for (idx, &nr) in allowed_nrs.iter().enumerate() {
        let jump_to_allow = (total - idx) as u8;
        prog.push(SockFilter::jump(BPF_JMP | BPF_JEQ | BPF_K, nr, jump_to_allow, 0));
    }
    let eperm_errno = (-EPERM) as u32 & SECCOMP_RET_DATA;
    prog.push(SockFilter::stmt(BPF_RET | BPF_K, SECCOMP_RET_ERRNO | eperm_errno));
    prog.push(SockFilter::stmt(BPF_RET | BPF_K, SECCOMP_RET_ALLOW));
    prog
}

// ============================================================================
// 2. zRAM Compressed Swap Pool (Pure-Integer LZ77 + RLE over 4 KiB Pages)
// ============================================================================

/// Page size managed by the zRAM compressed swap pool (4 KiB).
pub const PAGE_SIZE: usize = 4096;

const ZRAM_MAGIC: &[u8; 4] = b"ZR10";
const ZRAM_HDR_LEN: usize = 8;
const ZRAM_FLAG_RAW: u8 = 0;
const ZRAM_FLAG_COMPRESSED: u8 = 1;
const ZRAM_HASH_BITS: usize = 10;
const ZRAM_HASH_SIZE: usize = 1 << ZRAM_HASH_BITS;
const ZRAM_MAX_LIT: usize = 128;
const ZRAM_MIN_RUN: usize = 3;
const ZRAM_MAX_SHORT_RUN: usize = 66;
const ZRAM_MIN_MATCH: usize = 4;
const ZRAM_MAX_MATCH: usize = 65;

/// Runtime telemetry snapshot for [`ZramSwapPool`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ZramStats {
    pub active_slots: usize,
    pub capacity_slots: usize,
    pub used_compressed_bytes: usize,
    pub max_compressed_bytes: usize,
    pub total_orig_bytes: u64,
    pub total_compressed_bytes: u64,
    pub savings_pct: u32,
    pub swap_outs: u64,
    pub swap_ins: u64,
}

struct ZramSlot {
    compressed: Vec<u8>,
    sha256: [u8; 32],
}

/// In-memory zRAM compressed swap pool storing SHA-256-verified 4 KiB pages.
pub struct ZramSwapPool {
    capacity_slots: usize,
    max_compressed_bytes: usize,
    used_compressed_bytes: usize,
    next_slot_id: u32,
    slots: BTreeMap<u32, ZramSlot>,
    total_orig_bytes: u64,
    total_compressed_bytes: u64,
    swap_outs: u64,
    swap_ins: u64,
}

#[inline]
fn hash3(src: &[u8], pos: usize) -> usize {
    let v = (src[pos] as u32) | ((src[pos + 1] as u32) << 8) | ((src[pos + 2] as u32) << 16);
    ((v.wrapping_mul(0x9E37_79B1)) >> (32 - ZRAM_HASH_BITS)) as usize
}

fn flush_literals(out: &mut Vec<u8>, lits: &mut Vec<u8>) {
    let mut off = 0usize;
    while off < lits.len() {
        let take = (lits.len() - off).min(ZRAM_MAX_LIT);
        out.push((take - 1) as u8);
        out.extend_from_slice(&lits[off..off + take]);
        off += take;
    }
    lits.clear();
}

/// Compresses a 4 KiB page using pure-integer LZ77 back-references and RLE runs.
///
/// Format: 8-byte header (`"ZR10"`, `u16` LE original length, `flags`, `0`),
/// followed by raw bytes (`flags = 0`) or token stream (`flags = 1`):
/// - `0x00..=0x7F`: literal run of `(tag + 1)` bytes
/// - `0x80..=0xBF`: RLE run of `((tag & 0x3F) + 3)` copies of next byte
/// - `0xC0..=0xFE`: LZ back-reference of `((tag - 0xC0) + 3)` bytes at `u16` LE distance
/// - `0xFF`: extended RLE run of `u16` LE count copies of next byte
pub fn compress_page(page: &[u8; PAGE_SIZE]) -> Vec<u8> {
    let mut stream = Vec::with_capacity(PAGE_SIZE / 2);
    let mut lits = Vec::with_capacity(ZRAM_MAX_LIT);
    let mut head = [u16::MAX; ZRAM_HASH_SIZE];
    let mut pos = 0usize;

    while pos < PAGE_SIZE {
        // Check byte run length first (handles zero padding and repeated fill bytes).
        let b = page[pos];
        let mut run_len = 1usize;
        while pos + run_len < PAGE_SIZE && page[pos + run_len] == b {
            run_len += 1;
        }
        if run_len >= ZRAM_MIN_RUN {
            flush_literals(&mut stream, &mut lits);
            if run_len <= ZRAM_MAX_SHORT_RUN {
                stream.push(0x80 | ((run_len - ZRAM_MIN_RUN) as u8));
                stream.push(b);
            } else {
                stream.push(0xFF);
                stream.extend_from_slice(&(run_len as u16).to_le_bytes());
                stream.push(b);
            }
            if pos + 3 <= PAGE_SIZE {
                head[hash3(page, pos)] = pos as u16;
            }
            pos += run_len;
            continue;
        }

        // Probe LZ77 back-reference table for matches of length >= ZRAM_MIN_MATCH.
        let mut best_len = 0usize;
        let mut best_dist = 0usize;
        if pos + ZRAM_MIN_MATCH <= PAGE_SIZE {
            let h = hash3(page, pos);
            let cand = head[h];
            head[h] = pos as u16;
            if cand != u16::MAX {
                let cpos = cand as usize;
                let dist = pos - cpos;
                if dist >= 1 && dist <= PAGE_SIZE {
                    let max_len = (PAGE_SIZE - pos).min(ZRAM_MAX_MATCH);
                    let mut m = 0usize;
                    while m < max_len && page[cpos + m] == page[pos + m] {
                        m += 1;
                    }
                    if m >= ZRAM_MIN_MATCH {
                        best_len = m;
                        best_dist = dist;
                    }
                }
            }
        }

        if best_len >= ZRAM_MIN_MATCH {
            flush_literals(&mut stream, &mut lits);
            stream.push(0xC0 + ((best_len - 3) as u8));
            stream.extend_from_slice(&(best_dist as u16).to_le_bytes());
            pos += best_len;
        } else {
            lits.push(b);
            if lits.len() == ZRAM_MAX_LIT {
                flush_literals(&mut stream, &mut lits);
            }
            pos += 1;
        }
    }
    flush_literals(&mut stream, &mut lits);

    let mut out = Vec::with_capacity(ZRAM_HDR_LEN + stream.len().min(PAGE_SIZE));
    out.extend_from_slice(ZRAM_MAGIC);
    out.extend_from_slice(&(PAGE_SIZE as u16).to_le_bytes());
    if stream.len() < PAGE_SIZE {
        out.push(ZRAM_FLAG_COMPRESSED);
        out.push(0);
        out.extend_from_slice(&stream);
    } else {
        out.push(ZRAM_FLAG_RAW);
        out.push(0);
        out.extend_from_slice(page);
    }
    out
}

/// Decompresses a frame produced by [`compress_page`] back into an exact 4 KiB page.
pub fn decompress_page(compressed: &[u8]) -> Result<[u8; PAGE_SIZE], &'static str> {
    if compressed.len() < ZRAM_HDR_LEN {
        return Err("zram: frame truncated");
    }
    if &compressed[0..4] != ZRAM_MAGIC {
        return Err("zram: invalid frame magic");
    }
    let orig_len = u16::from_le_bytes([compressed[4], compressed[5]]) as usize;
    if orig_len != PAGE_SIZE {
        return Err("zram: unexpected uncompressed page length");
    }
    let flags = compressed[6];
    let payload = &compressed[ZRAM_HDR_LEN..];

    let mut out = [0u8; PAGE_SIZE];
    if flags == ZRAM_FLAG_RAW {
        if payload.len() != PAGE_SIZE {
            return Err("zram: invalid raw payload length");
        }
        out.copy_from_slice(payload);
        return Ok(out);
    }
    if flags != ZRAM_FLAG_COMPRESSED {
        return Err("zram: unknown compression flag");
    }

    let mut ip = 0usize;
    let mut op = 0usize;
    while ip < payload.len() {
        let tag = payload[ip];
        ip += 1;
        if tag <= 0x7F {
            let count = (tag as usize) + 1;
            if ip + count > payload.len() || op + count > PAGE_SIZE {
                return Err("zram: literal token out of bounds");
            }
            out[op..op + count].copy_from_slice(&payload[ip..ip + count]);
            ip += count;
            op += count;
        } else if tag <= 0xBF {
            let count = ((tag & 0x3F) as usize) + ZRAM_MIN_RUN;
            if ip >= payload.len() || op + count > PAGE_SIZE {
                return Err("zram: RLE token out of bounds");
            }
            let val = payload[ip];
            ip += 1;
            out[op..op + count].fill(val);
            op += count;
        } else if tag <= 0xFE {
            let count = ((tag - 0xC0) as usize) + 3;
            if ip + 2 > payload.len() {
                return Err("zram: back-reference truncated");
            }
            let dist = u16::from_le_bytes([payload[ip], payload[ip + 1]]) as usize;
            ip += 2;
            if dist == 0 || dist > op || op + count > PAGE_SIZE {
                return Err("zram: back-reference out of bounds");
            }
            for _ in 0..count {
                out[op] = out[op - dist];
                op += 1;
            }
        } else {
            if ip + 3 > payload.len() {
                return Err("zram: extended RLE token truncated");
            }
            let count = u16::from_le_bytes([payload[ip], payload[ip + 1]]) as usize;
            let val = payload[ip + 2];
            ip += 3;
            if count == 0 || op + count > PAGE_SIZE {
                return Err("zram: extended RLE run out of bounds");
            }
            out[op..op + count].fill(val);
            op += count;
        }
    }

    if op != PAGE_SIZE {
        return Err("zram: incomplete decompressed page");
    }
    Ok(out)
}

impl ZramSwapPool {
    /// Creates a bounded zRAM compressed swap pool.
    pub fn new(capacity_slots: usize, max_compressed_bytes: usize) -> Self {
        Self {
            capacity_slots,
            max_compressed_bytes,
            used_compressed_bytes: 0,
            next_slot_id: 1,
            slots: BTreeMap::new(),
            total_orig_bytes: 0,
            total_compressed_bytes: 0,
            swap_outs: 0,
            swap_ins: 0,
        }
    }

    /// Compresses and stores a 4 KiB page, returning its allocated slot ID or `-ENOMEM`.
    pub fn swap_out(&mut self, page: &[u8; PAGE_SIZE]) -> Result<u32, i64> {
        if self.slots.len() >= self.capacity_slots {
            return Err(ENOMEM);
        }
        let compressed = compress_page(page);
        let next_used = self
            .used_compressed_bytes
            .checked_add(compressed.len())
            .ok_or(ENOMEM)?;
        if next_used > self.max_compressed_bytes {
            return Err(ENOMEM);
        }
        let checksum = sha256::digest(page);
        let slot_id = self.next_slot_id;
        self.next_slot_id = self.next_slot_id.checked_add(1).ok_or(ENOMEM)?;

        self.used_compressed_bytes = next_used;
        self.total_orig_bytes = self.total_orig_bytes.saturating_add(PAGE_SIZE as u64);
        self.total_compressed_bytes = self
            .total_compressed_bytes
            .saturating_add(compressed.len() as u64);
        self.swap_outs = self.swap_outs.saturating_add(1);
        self.slots.insert(
            slot_id,
            ZramSlot {
                compressed,
                sha256: checksum,
            },
        );
        Ok(slot_id)
    }

    /// Restores, decompresses, and SHA-256-verifies a swapped-out 4 KiB page, releasing the slot.
    pub fn swap_in(&mut self, slot_id: u32) -> Result<[u8; PAGE_SIZE], i64> {
        let slot = self.slots.remove(&slot_id).ok_or(EINVAL)?;
        self.used_compressed_bytes = self
            .used_compressed_bytes
            .saturating_sub(slot.compressed.len());
        let page = decompress_page(&slot.compressed).map_err(|_| EPERM)?;
        let digest = sha256::digest(&page);
        if !ct_eq(&digest, &slot.sha256) {
            return Err(EPERM);
        }
        self.swap_ins = self.swap_ins.saturating_add(1);
        Ok(page)
    }

    /// Returns aggregate compression ratio and pool utilization statistics.
    pub fn stats(&self) -> ZramStats {
        let savings_pct = if self.total_orig_bytes == 0
            || self.total_compressed_bytes >= self.total_orig_bytes
        {
            0
        } else {
            (((self.total_orig_bytes - self.total_compressed_bytes) * 100) / self.total_orig_bytes)
                as u32
        };
        ZramStats {
            active_slots: self.slots.len(),
            capacity_slots: self.capacity_slots,
            used_compressed_bytes: self.used_compressed_bytes,
            max_compressed_bytes: self.max_compressed_bytes,
            total_orig_bytes: self.total_orig_bytes,
            total_compressed_bytes: self.total_compressed_bytes,
            savings_pct,
            swap_outs: self.swap_outs,
            swap_ins: self.swap_ins,
        }
    }
}

// ============================================================================
// 3. TPM 2.0 PCR-Sealed FDE Auto-Unseal + dm-verity Root Merkle Verifier
// ============================================================================

/// Read-only dm-verity block size (4 KiB).
pub const VERITY_BLOCK_SIZE: usize = 4096;

/// Sealed 32-byte FDE master key bound to expected TPM 2.0 `PCR0` and `PCR7` digests.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SealedFdeKey {
    pub nonce: [u8; 12],
    pub expected_pcr_digest: [u8; 32],
    pub ciphertext_and_tag: Vec<u8>,
}

/// Computes the domain-separated composite digest over TPM 2.0 `PCR0` and `PCR7`.
pub fn compute_pcr07_digest(pcr0: &[u8; 32], pcr7: &[u8; 32]) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(b"WMOS-PCR07-DIGEST-V1");
    h.update(pcr0);
    h.update(pcr7);
    h.finalize()
}

fn derive_pcr_seal_key(pcr0: &[u8; 32], pcr7: &[u8; 32]) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(b"WMOS-TPM2-PCR-SEAL-V1");
    h.update(pcr0);
    h.update(pcr7);
    h.finalize()
}

/// Seals a 32-byte FDE master key with ChaCha20-Poly1305 bound to `(pcr0, pcr7)`.
pub fn seal_fde_key(
    master_key: &[u8; 32],
    pcr0: &[u8; 32],
    pcr7: &[u8; 32],
    nonce: &[u8; 12],
) -> SealedFdeKey {
    let seal_key = derive_pcr_seal_key(pcr0, pcr7);
    let expected_pcr_digest = compute_pcr07_digest(pcr0, pcr7);
    let ciphertext_and_tag = chacha20::seal(&seal_key, nonce, &expected_pcr_digest, master_key);
    SealedFdeKey {
        nonce: *nonce,
        expected_pcr_digest,
        ciphertext_and_tag,
    }
}

/// Unseals a [`SealedFdeKey`] only when `(pcr0, pcr7)` match the sealed policy and
/// Poly1305 authentication succeeds.
pub fn unseal_fde_key(
    blob: &SealedFdeKey,
    pcr0: &[u8; 32],
    pcr7: &[u8; 32],
) -> Result<[u8; 32], &'static str> {
    let actual_pcr_digest = compute_pcr07_digest(pcr0, pcr7);
    if !ct_eq(&actual_pcr_digest, &blob.expected_pcr_digest) {
        return Err("tpm2-fde: PCR0+PCR7 policy mismatch");
    }
    let seal_key = derive_pcr_seal_key(pcr0, pcr7);
    let plain = chacha20::open(
        &seal_key,
        &blob.nonce,
        &actual_pcr_digest,
        &blob.ciphertext_and_tag,
    )?;
    if plain.len() != 32 {
        return Err("tpm2-fde: unsealed key length mismatch");
    }
    let mut key = [0u8; 32];
    key.copy_from_slice(&plain);
    Ok(key)
}

/// Single step along a dm-verity SHA-256 Merkle inclusion proof.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MerkleProofStep {
    /// Sibling digest, or `None` for a promoted odd trailing node.
    pub sibling: Option<[u8; 32]>,
    /// `true` when `sibling` is the right child of the parent node.
    pub is_right_sibling: bool,
}

fn merkle_leaf_hash(block_index: usize, block_data: &[u8]) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(&[0x00]);
    h.update(&(block_index as u64).to_le_bytes());
    h.update(block_data);
    h.finalize()
}

fn merkle_parent_hash(left: &[u8; 32], right: &[u8; 32]) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(&[0x01]);
    h.update(left);
    h.update(right);
    h.finalize()
}

fn merkle_promote_hash(child: &[u8; 32]) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(&[0x02]);
    h.update(child);
    h.finalize()
}

/// Domain-separated SHA-256 Merkle tree authenticating 4 KiB read-only root blocks.
#[derive(Clone, Debug)]
pub struct DmVerityTree {
    block_count: usize,
    levels: Vec<Vec<[u8; 32]>>,
    root_hash: [u8; 32],
}

impl DmVerityTree {
    /// Builds a dm-verity Merkle tree over `data` partitioned into 4 KiB blocks.
    pub fn build(data: &[u8]) -> Self {
        let mut leaves = Vec::new();
        if data.is_empty() {
            leaves.push(merkle_leaf_hash(0, &[]));
        } else {
            for (idx, chunk) in data.chunks(VERITY_BLOCK_SIZE).enumerate() {
                leaves.push(merkle_leaf_hash(idx, chunk));
            }
        }
        let block_count = if data.is_empty() { 0 } else { leaves.len() };
        let mut levels = vec![leaves];

        while levels.last().map_or(0, Vec::len) > 1 {
            let prev = levels.last().unwrap();
            let mut next = Vec::with_capacity(prev.len().div_ceil(2));
            let mut i = 0usize;
            while i < prev.len() {
                if i + 1 < prev.len() {
                    next.push(merkle_parent_hash(&prev[i], &prev[i + 1]));
                } else {
                    next.push(merkle_promote_hash(&prev[i]));
                }
                i += 2;
            }
            levels.push(next);
        }

        let root_hash = levels[levels.len() - 1][0];
        Self {
            block_count,
            levels,
            root_hash,
        }
    }

    /// Returns the authenticated 32-byte Merkle root digest.
    pub fn root_hash(&self) -> [u8; 32] {
        self.root_hash
    }

    /// Returns the number of authenticated 4 KiB blocks covered by this tree.
    pub fn block_count(&self) -> usize {
        self.block_count
    }

    /// Generates a Merkle inclusion proof for `block_index`.
    pub fn proof_for(&self, block_index: usize) -> Option<Vec<MerkleProofStep>> {
        if block_index >= self.block_count {
            return None;
        }
        let mut idx = block_index;
        let mut proof = Vec::with_capacity(self.levels.len().saturating_sub(1));
        for level in &self.levels[..self.levels.len() - 1] {
            if (idx & 1) == 0 {
                if idx + 1 < level.len() {
                    proof.push(MerkleProofStep {
                        sibling: Some(level[idx + 1]),
                        is_right_sibling: true,
                    });
                } else {
                    proof.push(MerkleProofStep {
                        sibling: None,
                        is_right_sibling: false,
                    });
                }
            } else {
                proof.push(MerkleProofStep {
                    sibling: Some(level[idx - 1]),
                    is_right_sibling: false,
                });
            }
            idx /= 2;
        }
        Some(proof)
    }

    /// Statelessly verifies a single block against `expected_root` and its proof path.
    pub fn verify_proof(
        expected_root: &[u8; 32],
        block_index: usize,
        block_data: &[u8],
        proof: &[MerkleProofStep],
    ) -> bool {
        let mut cur = merkle_leaf_hash(block_index, block_data);
        for step in proof {
            cur = match step.sibling {
                None => merkle_promote_hash(&cur),
                Some(sib) if step.is_right_sibling => merkle_parent_hash(&cur, &sib),
                Some(sib) => merkle_parent_hash(&sib, &cur),
            };
        }
        ct_eq(&cur, expected_root)
    }

    /// Verifies `block_data` at `block_index` against the stored Merkle root.
    pub fn verify_block(&self, block_index: usize, block_data: &[u8]) -> bool {
        let Some(proof) = self.proof_for(block_index) else {
            return false;
        };
        Self::verify_proof(&self.root_hash, block_index, block_data, &proof)
    }

    /// Verifies every 4 KiB block in `image`, returning `Err(bad_block_index)` on corruption.
    pub fn verify_image(&self, image: &[u8]) -> Result<(), usize> {
        let count = if image.is_empty() {
            0
        } else {
            image.len().div_ceil(VERITY_BLOCK_SIZE)
        };
        if count != self.block_count {
            return Err(count.min(self.block_count));
        }
        for (idx, chunk) in image.chunks(VERITY_BLOCK_SIZE).enumerate() {
            if !self.verify_block(idx, chunk) {
                return Err(idx);
            }
        }
        Ok(())
    }
}

// ============================================================================
// 4. Multi-Core RCU Epoch Reclamation (`RcuDomain`)
// ============================================================================

/// Maximum logical CPU slots tracked by an [`RcuDomain`].
pub const RCU_MAX_CPUS: usize = 16;

type RcuCallback = Box<dyn FnOnce() + Send + 'static>;

struct RcuCpuSlot {
    active_readers: AtomicU32,
    observed_epoch: AtomicU64,
}

impl RcuCpuSlot {
    const fn new() -> Self {
        Self {
            active_readers: AtomicU32::new(0),
            observed_epoch: AtomicU64::new(0),
        }
    }
}

struct RetiredEntry {
    retire_epoch: u64,
    callback: RcuCallback,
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

struct QueueLock {
    locked: AtomicBool,
    inner: UnsafeCell<Vec<RetiredEntry>>,
}

unsafe impl Sync for QueueLock {}

struct QueueGuard<'a> {
    lock: &'a QueueLock,
    saved_if: bool,
}

impl<'a> QueueGuard<'a> {
    fn acquire(lock: &'a QueueLock) -> Self {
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

    fn vec_mut(&mut self) -> &mut Vec<RetiredEntry> {
        unsafe { &mut *self.lock.inner.get() }
    }
}

impl Drop for QueueGuard<'_> {
    fn drop(&mut self) {
        self.lock.locked.store(false, Ordering::Release);
        irq_restore(self.saved_if);
    }
}

/// Multi-core epoch-based Read-Copy-Update (RCU) reclamation domain.
pub struct RcuDomain {
    epoch: AtomicU64,
    completed_epoch: AtomicU64,
    reclaimed_total: AtomicU64,
    cpus: [RcuCpuSlot; RCU_MAX_CPUS],
    retired: QueueLock,
}

impl Default for RcuDomain {
    fn default() -> Self {
        Self::new()
    }
}

impl RcuDomain {
    /// Creates a new RCU domain initialized at grace-period epoch `1`.
    pub const fn new() -> Self {
        const EMPTY_SLOT: RcuCpuSlot = RcuCpuSlot::new();
        Self {
            epoch: AtomicU64::new(1),
            completed_epoch: AtomicU64::new(0),
            reclaimed_total: AtomicU64::new(0),
            cpus: [EMPTY_SLOT; RCU_MAX_CPUS],
            retired: QueueLock {
                locked: AtomicBool::new(false),
                inner: UnsafeCell::new(Vec::new()),
            },
        }
    }

    /// Enters an RCU read-side critical section on `cpu_id`, latching the active
    /// grace-period epoch for outermost nesting and returning that snapshot epoch.
    pub fn rcu_read_lock(&self, cpu_id: usize) -> u64 {
        assert!(cpu_id < RCU_MAX_CPUS, "RCU cpu_id out of range");
        let slot = &self.cpus[cpu_id];
        let prev = slot.active_readers.load(Ordering::Relaxed);
        if prev == 0 {
            slot.observed_epoch.store(0, Ordering::Relaxed);
            slot.active_readers.fetch_add(1, Ordering::SeqCst);
            let snap = self.epoch.load(Ordering::SeqCst);
            slot.observed_epoch.store(snap, Ordering::Release);
            snap
        } else {
            slot.active_readers.fetch_add(1, Ordering::Acquire);
            slot.observed_epoch.load(Ordering::Acquire)
        }
    }

    /// Exits an RCU read-side critical section on `cpu_id`.
    pub fn rcu_read_unlock(&self, cpu_id: usize) {
        assert!(cpu_id < RCU_MAX_CPUS, "RCU cpu_id out of range");
        let slot = &self.cpus[cpu_id];
        let prev = slot.active_readers.fetch_sub(1, Ordering::Release);
        assert!(prev > 0, "RCU read unlock without matching lock");
    }

    /// Queues a reclamation callback to execute only after every active reader
    /// from the current epoch has reached a quiescent state.
    pub fn call_rcu<F>(&self, callback: F) -> u64
    where
        F: FnOnce() + Send + 'static,
    {
        let retire_epoch = self.epoch.fetch_add(1, Ordering::SeqCst);
        let mut guard = QueueGuard::acquire(&self.retired);
        guard.vec_mut().push(RetiredEntry {
            retire_epoch,
            callback: Box::new(callback),
        });
        retire_epoch
    }

    fn min_active_epoch(&self) -> u64 {
        fence(Ordering::SeqCst);
        let mut min_epoch = u64::MAX;
        for slot in &self.cpus {
            if slot.active_readers.load(Ordering::Acquire) > 0 {
                let obs = slot.observed_epoch.load(Ordering::Acquire);
                if obs == 0 {
                    return 0;
                }
                if obs < min_epoch {
                    min_epoch = obs;
                }
            }
        }
        min_epoch
    }

    /// Non-blockingly invokes all deferred callbacks whose grace period has elapsed.
    pub fn try_reclaim(&self) -> usize {
        let safe_before = self.min_active_epoch();
        if safe_before == 0 {
            return 0;
        }
        let mut ready = Vec::new();
        {
            let mut guard = QueueGuard::acquire(&self.retired);
            let queue = guard.vec_mut();
            let mut i = 0usize;
            while i < queue.len() {
                if queue[i].retire_epoch < safe_before {
                    ready.push(queue.swap_remove(i));
                } else {
                    i += 1;
                }
            }
        }
        let count = ready.len();
        for entry in ready {
            self.completed_epoch
                .fetch_max(entry.retire_epoch, Ordering::AcqRel);
            (entry.callback)();
        }
        if count > 0 {
            self.reclaimed_total
                .fetch_add(count as u64, Ordering::Release);
        }
        count
    }

    /// Advances the global grace-period epoch, spins until every CPU holding an
    /// older read-side lock exits, then executes all eligible deferred callbacks.
    pub fn synchronize_rcu(&self) -> u64 {
        let target = self.epoch.fetch_add(1, Ordering::SeqCst);
        loop {
            let safe_before = self.min_active_epoch();
            if safe_before > target {
                break;
            }
            core::hint::spin_loop();
        }
        self.completed_epoch.fetch_max(target, Ordering::AcqRel);
        let _ = self.try_reclaim();
        target
    }

    /// Returns the current global grace-period epoch.
    pub fn epoch(&self) -> u64 {
        self.epoch.load(Ordering::Acquire)
    }

    /// Returns the highest completed grace-period epoch.
    pub fn completed_epoch(&self) -> u64 {
        self.completed_epoch.load(Ordering::Acquire)
    }

    /// Returns the number of retired callbacks still awaiting grace-period completion.
    pub fn pending_callbacks(&self) -> usize {
        let mut guard = QueueGuard::acquire(&self.retired);
        guard.vec_mut().len()
    }

    /// Returns total retired callbacks executed since creation.
    pub fn reclaimed_callbacks(&self) -> u64 {
        self.reclaimed_total.load(Ordering::Acquire)
    }
}

// ============================================================================
// 5. Self-Test Suite (Positive + Negative Tampering & Quota Rejection)
// ============================================================================

/// Runs end-to-end verification across all four kernel hardening subsystems:
/// 1. `MandatorySecurityGate` namespace isolation, Cgroup v2 `-ENOMEM`/`-EAGAIN`
///    quotas, and `seccomp-bpf` allowlist rejection.
/// 2. `ZramSwapPool` lossless 4 KiB roundtrip, >50% compression savings on
///    zero-padded structured pages, capacity limit, and corruption rejection.
/// 3. TPM 2.0 PCR0+PCR7 FDE seal/unseal + tampered PCR rejection + `DmVerityTree`
///    authentic verification and single-bit corruption detection.
/// 4. `RcuDomain` deferred reclamation blocked during active read-side section
///    and drained upon `synchronize_rcu`.
pub fn hardening_selftest() -> bool {
    // 1. MandatorySecurityGate
    let mut gate = MandatorySecurityGate::new();
    let allowlist = build_syscall_allowlist_bpf(&[0, 1, 9, 56, 60]);
    let quota = SandboxResourceQuota {
        mem_max_bytes: 8192,
        cpu_max_us_per_100ms: 50_000,
        max_pids: 2,
        io_max_bps: 4 * 1024 * 1024,
        isolation_mask: NS_ALL,
    };
    let ns = NamespaceIds {
        pid_ns: 10,
        mnt_ns: 11,
        net_ns: 12,
        ipc_ns: 13,
        user_ns: 14,
    };
    if gate
        .register_sandbox(1, ns, quota, false, Some(allowlist))
        .is_err()
    {
        return false;
    }
    // Allowed syscalls inside own namespaces and quotas.
    if gate
        .authorize_syscall(1, 9, [0; 6], SyscallClass::Alloc { bytes: 4096 })
        .is_err()
        || gate
            .authorize_syscall(1, 9, [0; 6], SyscallClass::Alloc { bytes: 4096 })
            .is_err()
        || gate
            .authorize_syscall(1, 9, [0; 6], SyscallClass::Alloc { bytes: 1 })
            != Err(ENOMEM)
        || gate
            .authorize_syscall(1, 56, [0; 6], SyscallClass::Fork)
            .is_err()
        || gate
            .authorize_syscall(1, 56, [0; 6], SyscallClass::Fork)
            .is_err()
        || gate.authorize_syscall(1, 56, [0; 6], SyscallClass::Fork) != Err(EAGAIN)
        || gate
            .authorize_syscall(1, 1, [0; 6], SyscallClass::CpuCharge { us: 50_000 })
            .is_err()
        || gate.authorize_syscall(1, 1, [0; 6], SyscallClass::CpuCharge { us: 1 }) != Err(EAGAIN)
        || gate
            .authorize_syscall(1, 0, [0; 6], SyscallClass::NetAccess { target_ns_id: 12 })
            .is_err()
        || gate.authorize_syscall(1, 0, [0; 6], SyscallClass::NetAccess { target_ns_id: 99 })
            != Err(EPERM)
        || gate.authorize_syscall(1, 0, [0; 6], SyscallClass::MountAccess { target_ns_id: 99 })
            != Err(EPERM)
        || gate.authorize_syscall(1, 0, [0; 6], SyscallClass::IpcAccess { target_ns_id: 99 })
            != Err(EPERM)
        || gate.authorize_syscall(1, 0, [0; 6], SyscallClass::PidSignal { target_ns_id: 99 })
            != Err(EPERM)
        || gate.authorize_syscall(1, 0, [0; 6], SyscallClass::PrivilegeChange { target_uid: 0 })
            != Err(EPERM)
        // Disallowed syscall rejected by seccomp-bpf filter (e.g. ptrace = 101).
        || gate.authorize_syscall(1, 101, [0; 6], SyscallClass::General) != Err(EPERM)
    {
        return false;
    }
    let Some(st) = gate.state(1) else {
        return false;
    };
    if st.oom_rejects != 1
        || st.pid_rejects != 1
        || st.cpu_throttles != 1
        || st.ns_denies != 5
        || st.seccomp_denies != 1
    {
        return false;
    }

    // 2. zRAM Compressed Swap Pool
    let mut page = [0u8; PAGE_SIZE];
    let pattern = b"WMOS-KERNEL-STRUCT-RECORD-0123456789ABCDEF";
    for i in 0..16 {
        let start = i * pattern.len();
        page[start..start + pattern.len()].copy_from_slice(pattern);
    }
    let comp = compress_page(&page);
    if comp.len() * 2 >= PAGE_SIZE {
        return false;
    }
    let Ok(decomp) = decompress_page(&comp) else {
        return false;
    };
    if decomp != page {
        return false;
    }
    // Single-bit corruption inside compressed stream or raw check fails cleanly.
    let mut pool = ZramSwapPool::new(4, 4096);
    let Ok(slot_id) = pool.swap_out(&page) else {
        return false;
    };
    let zstats = pool.stats();
    if zstats.savings_pct <= 50 || zstats.active_slots != 1 {
        return false;
    }
    let Ok(restored) = pool.swap_in(slot_id) else {
        return false;
    };
    if restored != page || pool.stats().active_slots != 0 {
        return false;
    }
    // Corrupt stored slot byte and verify swap_in rejects it.
    let Ok(bad_slot) = pool.swap_out(&page) else {
        return false;
    };
    if let Some(entry) = pool.slots.get_mut(&bad_slot) {
        let idx = entry.compressed.len() - 1;
        entry.compressed[idx] ^= 0x01;
    } else {
        return false;
    }
    if pool.swap_in(bad_slot).is_ok() {
        return false;
    }

    // 3. TPM 2.0 PCR-Sealed FDE Auto-Unseal + dm-verity Root Merkle Tree
    let fde_master = [0xA5u8; 32];
    let pcr0 = sha256::digest(b"WMOS-UEFI-FIRMWARE-PCR0");
    let pcr7 = sha256::digest(b"WMOS-SECUREBOOT-POLICY-PCR7");
    let nonce = [0x33u8; 12];
    let sealed = seal_fde_key(&fde_master, &pcr0, &pcr7, &nonce);
    match unseal_fde_key(&sealed, &pcr0, &pcr7) {
        Ok(k) if k == fde_master => {}
        _ => return false,
    }
    let mut tampered_pcr7 = pcr7;
    tampered_pcr7[0] ^= 0x01;
    if unseal_fde_key(&sealed, &pcr0, &tampered_pcr7).is_ok() {
        return false;
    }

    let mut image = vec![0u8; VERITY_BLOCK_SIZE * 5];
    for blk in 0..5 {
        let fill = (0x20 + blk as u8).wrapping_mul(3);
        let start = blk * VERITY_BLOCK_SIZE;
        image[start..start + VERITY_BLOCK_SIZE].fill(fill);
    }
    let tree = DmVerityTree::build(&image);
    if tree.block_count() != 5 || tree.verify_image(&image).is_err() {
        return false;
    }
    for blk in 0..5 {
        let start = blk * VERITY_BLOCK_SIZE;
        if !tree.verify_block(blk, &image[start..start + VERITY_BLOCK_SIZE]) {
            return false;
        }
    }
    // Flip 1 bit in block 2 (index 2 * 4096 + 77) and verify detection.
    image[2 * VERITY_BLOCK_SIZE + 77] ^= 0x01;
    if tree.verify_image(&image) != Err(2) {
        return false;
    }
    if tree.verify_block(2, &image[2 * VERITY_BLOCK_SIZE..3 * VERITY_BLOCK_SIZE]) {
        return false;
    }

    // 4. Multi-Core RCU Epoch Reclamation
    let rcu = RcuDomain::new();
    let reclaimed_flag = alloc::sync::Arc::new(AtomicBool::new(false));
    let flag_clone = alloc::sync::Arc::clone(&reclaimed_flag);
    let _snap = rcu.rcu_read_lock(0);
    let _retire_ep = rcu.call_rcu(move || {
        flag_clone.store(true, Ordering::Release);
    });
    // Callback MUST remain deferred while CPU 0 holds the read-side critical section.
    if rcu.try_reclaim() != 0 || reclaimed_flag.load(Ordering::Acquire) {
        return false;
    }
    if rcu.pending_callbacks() != 1 {
        return false;
    }
    rcu.rcu_read_unlock(0);
    let _done_ep = rcu.synchronize_rcu();
    if !reclaimed_flag.load(Ordering::Acquire)
        || rcu.pending_callbacks() != 0
        || rcu.reclaimed_callbacks() != 1
    {
        return false;
    }

    true
}
