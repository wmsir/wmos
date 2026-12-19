//! Commercial 2.0 Linux Cgroup v2 & Container Namespace Isolation Controller.
//!
//! Provides IRQ-safe per-container accounting and enforcement for PID namespaces, network/mount/
//! IPC/UTS isolation masks, PID ceilings, memory limits with OOM event tracking, CFS-style
//! 100 ms CPU quota throttling, and I/O bandwidth ceiling checks.

use alloc::string::String;
use alloc::vec::Vec;
use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicBool, Ordering};

/// Maximum number of concurrent active cgroups managed by the kernel controller.
#[allow(dead_code)]
pub const MAX_CGROUPS: usize = 32;

/// Isolated PID namespace (`CLONE_NEWPID`).
#[allow(dead_code)]
pub const NS_PID: u32 = 1 << 0;

/// Isolated network namespace (`CLONE_NEWNET`).
#[allow(dead_code)]
pub const NS_NET: u32 = 1 << 1;

/// Isolated mount namespace (`CLONE_NEWNS`).
#[allow(dead_code)]
pub const NS_MNT: u32 = 1 << 2;

/// Isolated SysV/POSIX IPC namespace (`CLONE_NEWIPC`).
#[allow(dead_code)]
pub const NS_IPC: u32 = 1 << 3;

/// Isolated UTS hostname/domain namespace (`CLONE_NEWUTS`).
#[allow(dead_code)]
pub const NS_UTS: u32 = 1 << 4;

/// Bitmask covering all five supported container namespaces.
#[allow(dead_code)]
pub const NS_ALL: u32 = NS_PID | NS_NET | NS_MNT | NS_IPC | NS_UTS;

/// Container namespace isolation mask wrapper and flag definitions.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct NamespaceMask(pub u32);

#[allow(dead_code)]
impl NamespaceMask {
    pub const NS_PID: u32 = NS_PID;
    pub const NS_NET: u32 = NS_NET;
    pub const NS_MNT: u32 = NS_MNT;
    pub const NS_IPC: u32 = NS_IPC;
    pub const NS_UTS: u32 = NS_UTS;
    pub const ALL: u32 = NS_ALL;

    #[inline]
    pub const fn new(bits: u32) -> Self {
        Self(bits & NS_ALL)
    }

    #[inline]
    pub const fn bits(self) -> u32 {
        self.0
    }

    #[inline]
    pub const fn contains(self, flags: u32) -> bool {
        (self.0 & flags) == flags
    }

    /// Formats active namespace bits as a comma-separated list (e.g. `"pid,net,mnt"` or `"none"`).
    pub fn format_labels(bits: u32) -> String {
        let mut out = String::new();
        for &(flag, label) in &[
            (NS_PID, "pid"),
            (NS_NET, "net"),
            (NS_MNT, "mnt"),
            (NS_IPC, "ipc"),
            (NS_UTS, "uts"),
        ] {
            if (bits & flag) != 0 {
                if !out.is_empty() {
                    out.push(',');
                }
                out.push_str(label);
            }
        }
        if out.is_empty() {
            out.push_str("none");
        }
        out
    }
}

/// Cgroup v2 resource limits and namespace isolation policy for a container.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CgroupLimits {
    pub cpu_max_us_per_100ms: u32,
    pub mem_max_bytes: u64,
    pub max_pids: u16,
    pub io_max_bps: u64,
    pub namespaces: u32,
}

/// Live Cgroup v2 resource consumption and enforcement counters.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct CgroupUsage {
    pub cpu_used_us: u64,
    pub mem_current_bytes: u64,
    pub active_pids: u16,
    pub oom_events: u64,
    pub throttled_periods: u64,
}

struct CgroupEntry {
    id: usize,
    name: String,
    limits: CgroupLimits,
    usage: CgroupUsage,
    pids: Vec<u32>,
    period_cpu_us: u64,
}

struct CgroupTable {
    next_id: usize,
    groups: Vec<CgroupEntry>,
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

struct CgroupLock {
    locked: AtomicBool,
    inner: UnsafeCell<Option<CgroupTable>>,
}

unsafe impl Sync for CgroupLock {}

static CGROUPS: CgroupLock = CgroupLock {
    locked: AtomicBool::new(false),
    inner: UnsafeCell::new(None),
};

struct CgroupGuard<'a> {
    lock: &'a CgroupLock,
    saved_if: bool,
}

impl<'a> CgroupGuard<'a> {
    fn acquire(lock: &'a CgroupLock) -> Self {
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

    fn table_mut(&mut self) -> &mut CgroupTable {
        let slot = unsafe { &mut *self.lock.inner.get() };
        slot.get_or_insert_with(|| CgroupTable {
            next_id: 1,
            groups: Vec::new(),
        })
    }
}

impl Drop for CgroupGuard<'_> {
    fn drop(&mut self) {
        self.lock.locked.store(false, Ordering::Release);
        irq_restore(self.saved_if);
    }
}

fn valid_cgroup_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 32
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
}

/// Creates a new Cgroup v2 container entry with the requested limits and namespace mask.
#[allow(dead_code)]
pub fn create_cgroup(name: &str, limits: CgroupLimits) -> Result<usize, &'static str> {
    let clean = name.trim();
    if !valid_cgroup_name(clean) {
        return Err("Invalid cgroup name (1..=32 ASCII [A-Za-z0-9_.-])");
    }
    if (limits.namespaces & !NS_ALL) != 0 {
        return Err("Invalid namespace mask bits");
    }

    let mut guard = CgroupGuard::acquire(&CGROUPS);
    let tbl = guard.table_mut();

    if tbl.groups.len() >= MAX_CGROUPS {
        return Err("Maximum cgroups reached (32)");
    }
    if tbl.groups.iter().any(|g| g.name == clean) {
        return Err("Cgroup name already exists");
    }

    let id = tbl.next_id;
    tbl.next_id = tbl.next_id.checked_add(1).ok_or("Cgroup ID space exhausted")?;
    tbl.groups.push(CgroupEntry {
        id,
        name: String::from(clean),
        limits,
        usage: CgroupUsage::default(),
        pids: Vec::new(),
        period_cpu_us: 0,
    });
    Ok(id)
}

/// Attaches `pid` to cgroup `cg_id`, enforcing `limits.max_pids` and single-cgroup membership.
#[allow(dead_code)]
pub fn attach_pid(cg_id: usize, pid: u32) -> Result<(), &'static str> {
    let mut guard = CgroupGuard::acquire(&CGROUPS);
    let tbl = guard.table_mut();

    if tbl.groups.iter().any(|g| g.id != cg_id && g.pids.contains(&pid)) {
        return Err("PID already attached to another cgroup");
    }

    let entry = tbl
        .groups
        .iter_mut()
        .find(|g| g.id == cg_id)
        .ok_or("Cgroup not found")?;

    if entry.pids.contains(&pid) {
        return Ok(());
    }
    if entry.usage.active_pids >= entry.limits.max_pids {
        return Err("Cgroup PID limit reached");
    }

    entry.pids.push(pid);
    entry.usage.active_pids = entry.pids.len() as u16;
    Ok(())
}

/// Detaches `pid` from cgroup `cg_id` and updates `active_pids`.
#[allow(dead_code)]
pub fn detach_pid(cg_id: usize, pid: u32) -> bool {
    let mut guard = CgroupGuard::acquire(&CGROUPS);
    let tbl = guard.table_mut();
    let Some(entry) = tbl.groups.iter_mut().find(|g| g.id == cg_id) else {
        return false;
    };
    let Some(pos) = entry.pids.iter().position(|&p| p == pid) else {
        return false;
    };
    entry.pids.remove(pos);
    entry.usage.active_pids = entry.pids.len() as u16;
    true
}

/// Charges `bytes` of memory to cgroup `cg_id`; rejects and increments `oom_events` when exceeding `mem_max_bytes`.
#[allow(dead_code)]
pub fn charge_memory(cg_id: usize, bytes: u64) -> Result<(), &'static str> {
    let mut guard = CgroupGuard::acquire(&CGROUPS);
    let tbl = guard.table_mut();
    let entry = tbl
        .groups
        .iter_mut()
        .find(|g| g.id == cg_id)
        .ok_or("Cgroup not found")?;

    match entry.usage.mem_current_bytes.checked_add(bytes) {
        Some(next) if next <= entry.limits.mem_max_bytes => {
            entry.usage.mem_current_bytes = next;
            Ok(())
        }
        _ => {
            entry.usage.oom_events = entry.usage.oom_events.saturating_add(1);
            Err("Cgroup OOM: memory limit exceeded")
        }
    }
}

/// Releases `bytes` of previously charged memory from cgroup `cg_id`.
#[allow(dead_code)]
pub fn uncharge_memory(cg_id: usize, bytes: u64) -> Result<(), &'static str> {
    let mut guard = CgroupGuard::acquire(&CGROUPS);
    let tbl = guard.table_mut();
    let entry = tbl
        .groups
        .iter_mut()
        .find(|g| g.id == cg_id)
        .ok_or("Cgroup not found")?;
    entry.usage.mem_current_bytes = entry.usage.mem_current_bytes.saturating_sub(bytes);
    Ok(())
}

/// Charges `us` microseconds of CPU time within the active 100 ms quota window.
/// Returns `false` and increments `throttled_periods` when the charge would exceed `cpu_max_us_per_100ms`.
#[allow(dead_code)]
pub fn charge_cpu(cg_id: usize, us: u64) -> bool {
    let mut guard = CgroupGuard::acquire(&CGROUPS);
    let tbl = guard.table_mut();
    let Some(entry) = tbl.groups.iter_mut().find(|g| g.id == cg_id) else {
        return false;
    };

    let quota = entry.limits.cpu_max_us_per_100ms as u64;
    match entry.period_cpu_us.checked_add(us) {
        Some(next_period) if next_period <= quota => {
            entry.period_cpu_us = next_period;
            entry.usage.cpu_used_us = entry.usage.cpu_used_us.saturating_add(us);
            true
        }
        _ => {
            entry.usage.throttled_periods = entry.usage.throttled_periods.saturating_add(1);
            false
        }
    }
}

/// Replenishes the 100 ms CFS CPU quota window for `cg_id` while retaining cumulative `cpu_used_us`.
#[allow(dead_code)]
pub fn reset_cpu_period(cg_id: usize) -> bool {
    let mut guard = CgroupGuard::acquire(&CGROUPS);
    let tbl = guard.table_mut();
    let Some(entry) = tbl.groups.iter_mut().find(|g| g.id == cg_id) else {
        return false;
    };
    entry.period_cpu_us = 0;
    true
}

/// Checks whether a requested I/O rate `bytes_per_sec` fits within `io_max_bps` (`0` means unlimited).
#[allow(dead_code)]
pub fn check_io_bandwidth(cg_id: usize, bytes_per_sec: u64) -> bool {
    let mut guard = CgroupGuard::acquire(&CGROUPS);
    let tbl = guard.table_mut();
    let Some(entry) = tbl.groups.iter().find(|g| g.id == cg_id) else {
        return false;
    };
    entry.limits.io_max_bps == 0 || bytes_per_sec <= entry.limits.io_max_bps
}

/// Returns a point-in-time snapshot of `(name, limits, usage)` for cgroup `cg_id`.
#[allow(dead_code)]
pub fn snapshot(cg_id: usize) -> Option<(String, CgroupLimits, CgroupUsage)> {
    let mut guard = CgroupGuard::acquire(&CGROUPS);
    let tbl = guard.table_mut();
    tbl.groups
        .iter()
        .find(|g| g.id == cg_id)
        .map(|g| (g.name.clone(), g.limits, g.usage))
}

/// Lists snapshots of all active cgroups as `(cg_id, name, limits, usage)`.
#[allow(dead_code)]
pub fn list_cgroups() -> Vec<(usize, String, CgroupLimits, CgroupUsage)> {
    let mut guard = CgroupGuard::acquire(&CGROUPS);
    guard
        .table_mut()
        .groups
        .iter()
        .map(|g| (g.id, g.name.clone(), g.limits, g.usage))
        .collect()
}

/// Tears down and removes cgroup `cg_id`, returning `true` if it existed.
#[allow(dead_code)]
pub fn remove_cgroup(cg_id: usize) -> bool {
    let mut guard = CgroupGuard::acquire(&CGROUPS);
    let tbl = guard.table_mut();
    if let Some(pos) = tbl.groups.iter().position(|g| g.id == cg_id) {
        tbl.groups.remove(pos);
        true
    } else {
        false
    }
}

/// Runs end-to-end Cgroup v2 container self-test (create, PID cap, memory OOM rejection, CPU throttling, teardown).
#[allow(dead_code)]
pub fn cgroup_selftest() -> bool {
    let limits = CgroupLimits {
        cpu_max_us_per_100ms: 50_000,
        mem_max_bytes: 64 * 1024 * 1024,
        max_pids: 2,
        io_max_bps: 10 * 1024 * 1024,
        namespaces: NamespaceMask::NS_PID
            | NamespaceMask::NS_NET
            | NamespaceMask::NS_MNT
            | NamespaceMask::NS_IPC
            | NamespaceMask::NS_UTS,
    };

    let Ok(cg_id) = create_cgroup("selftest-ctr", limits) else {
        return false;
    };

    let ok = (|| -> bool {
        let Some((name, snap_lim, snap_use)) = snapshot(cg_id) else {
            return false;
        };
        if name != "selftest-ctr"
            || snap_lim != limits
            || !NamespaceMask::new(snap_lim.namespaces).contains(NS_ALL)
            || snap_use != CgroupUsage::default()
        {
            return false;
        }

        // PID limit enforcement (max_pids = 2) + idempotent re-attach.
        if attach_pid(cg_id, 9001).is_err()
            || attach_pid(cg_id, 9001).is_err()
            || attach_pid(cg_id, 9002).is_err()
            || attach_pid(cg_id, 9003).is_ok()
        {
            return false;
        }

        // Memory ceiling enforcement + OOM event increment.
        if charge_memory(cg_id, 40 * 1024 * 1024).is_err()
            || charge_memory(cg_id, 24 * 1024 * 1024).is_err()
            || charge_memory(cg_id, 1).is_ok()
        {
            return false;
        }

        // CPU quota throttling within 100 ms period + replenishment.
        if !charge_cpu(cg_id, 30_000)
            || !charge_cpu(cg_id, 20_000)
            || charge_cpu(cg_id, 5_000)
        {
            return false;
        }

        // I/O bandwidth gate check.
        if !check_io_bandwidth(cg_id, 8 * 1024 * 1024)
            || check_io_bandwidth(cg_id, 16 * 1024 * 1024)
        {
            return false;
        }

        let Some((_, _, usage)) = snapshot(cg_id) else {
            return false;
        };
        if usage.active_pids != 2
            || usage.mem_current_bytes != 64 * 1024 * 1024
            || usage.oom_events != 1
            || usage.cpu_used_us != 50_000
            || usage.throttled_periods != 1
        {
            return false;
        }

        if !reset_cpu_period(cg_id) || !charge_cpu(cg_id, 10_000) {
            return false;
        }
        if !detach_pid(cg_id, 9002) || attach_pid(cg_id, 9003).is_err() {
            return false;
        }
        if uncharge_memory(cg_id, 4 * 1024 * 1024).is_err() {
            return false;
        }
        let Some((_, _, after)) = snapshot(cg_id) else {
            return false;
        };
        after.cpu_used_us == 60_000
            && after.active_pids == 2
            && after.mem_current_bytes == 60 * 1024 * 1024
    })();

    let removed = remove_cgroup(cg_id);
    let gone = snapshot(cg_id).is_none() && !remove_cgroup(cg_id);
    ok && removed && gone
}
