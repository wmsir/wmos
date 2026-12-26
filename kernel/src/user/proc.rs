//! POSIX Ring-3 Process Control Table (`PID`/`PPID`/`UID`/`CPU`/exit status/stdout)
//! supporting nested parent-child process spawning (`SYS_WMOS_SPAWN`) and `wait4` reaping.

use alloc::string::String;
use alloc::vec::Vec;
use core::arch::asm;
use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use crate::arch::cpu::Ring3FxSaveArea;
use crate::arch::{apic, cpu, pit};
use crate::auth;
use crate::fs;
use crate::user::elf::{self, SandboxPolicy};

const MAX_PROCS: usize = 128;
const MAX_STORED_STDOUT: usize = 4096;

/// Lifecycle state of a tracked Ring-3 POSIX process.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ProcState {
    Running,
    Exited,
    Killed,
}

impl ProcState {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Running => "RUN ",
            Self::Exited => "EXIT",
            Self::Killed => "KILL",
        }
    }
}

/// Public snapshot of a tracked Ring-3 POSIX process entry.
#[derive(Clone)]
pub struct ProcInfo {
    pub pid: u32,
    pub ppid: u32,
    pub uid: u32,
    pub gid: u32,
    pub cpu_id: u32,
    pub state: ProcState,
    pub exit_code: i64,
    pub reaped: bool,
    pub start_tick: u64,
    pub end_tick: u64,
    pub program: String,
    pub stdout: String,
}

struct ProcEntry {
    info: ProcInfo,
    fx_state: Ring3FxSaveArea,
}

struct ProcLock {
    locked: AtomicBool,
    inner: UnsafeCell<Option<Vec<ProcEntry>>>,
}

unsafe impl Sync for ProcLock {}

static PROCS: ProcLock = ProcLock {
    locked: AtomicBool::new(false),
    inner: UnsafeCell::new(None),
};

static NEXT_PID: AtomicU32 = AtomicU32::new(100);

struct Guard<'a> {
    lock: &'a ProcLock,
    saved_if: bool,
}

impl<'a> Guard<'a> {
    fn acquire(lock: &'a ProcLock) -> Self {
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

    fn table_mut(&mut self) -> &mut Vec<ProcEntry> {
        let slot = unsafe { &mut *self.lock.inner.get() };
        slot.get_or_insert_with(Vec::new)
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

/// Allocates a new PID and registers a running Ring-3 process in the global table.
pub fn register_start(ppid: u32, program: &str) -> u32 {
    let pid = NEXT_PID.fetch_add(1, Ordering::AcqRel);
    let user = auth::current_user();
    let cpu_id = apic::lapic_id();
    let now = pit::ticks();

    let mut g = Guard::acquire(&PROCS);
    let tab = g.table_mut();
    if tab.len() >= MAX_PROCS {
        if let Some(pos) = tab
            .iter()
            .position(|p| p.info.state != ProcState::Running && p.info.reaped)
        {
            tab.remove(pos);
        } else if let Some(pos) = tab.iter().position(|p| p.info.state != ProcState::Running) {
            tab.remove(pos);
        } else {
            tab.remove(0);
        }
    }

    tab.push(ProcEntry {
        info: ProcInfo {
            pid,
            ppid,
            uid: user.uid,
            gid: user.gid,
            cpu_id,
            state: ProcState::Running,
            exit_code: 0,
            reaped: false,
            start_tick: now,
            end_tick: now,
            program: String::from(program),
            stdout: String::new(),
        },
        fx_state: Ring3FxSaveArea::default_user_state(),
    });
    pid
}

/// Saves a Ring-3 process's `FXSAVE64` SIMD/FPU context buffer into its process slot.
#[allow(dead_code)]
pub fn save_fx_state(pid: u32, area: &Ring3FxSaveArea) -> bool {
    let mut g = Guard::acquire(&PROCS);
    if let Some(entry) = g.table_mut().iter_mut().find(|p| p.info.pid == pid) {
        entry.fx_state = *area;
        return true;
    }
    false
}

/// Loads a copy of a Ring-3 process's saved `FXSAVE64` SIMD/FPU context buffer.
#[allow(dead_code)]
pub fn load_fx_state(pid: u32) -> Option<Ring3FxSaveArea> {
    let mut g = Guard::acquire(&PROCS);
    g.table_mut()
        .iter()
        .find(|p| p.info.pid == pid)
        .map(|entry| entry.fx_state)
}

/// Resets a Ring-3 process's SIMD/FPU context to the clean default state (`FCW=0x037F`, `MXCSR=0x1F80`).
#[allow(dead_code)]
pub fn reset_fx_state(pid: u32) -> bool {
    let mut g = Guard::acquire(&PROCS);
    if let Some(entry) = g.table_mut().iter_mut().find(|p| p.info.pid == pid) {
        entry.fx_state = Ring3FxSaveArea::default_user_state();
        return true;
    }
    false
}

/// Copies `FXSAVE64` state from `src_pid` to `dst_pid` for fork/clone inheritance.
#[allow(dead_code)]
pub fn clone_fx_state(src_pid: u32, dst_pid: u32) -> bool {
    let mut g = Guard::acquire(&PROCS);
    let tab = g.table_mut();
    let Some(src_fx) = tab
        .iter()
        .find(|p| p.info.pid == src_pid)
        .map(|entry| entry.fx_state)
    else {
        return false;
    };
    if let Some(dst) = tab.iter_mut().find(|p| p.info.pid == dst_pid) {
        dst.fx_state = src_fx;
        return true;
    }
    false
}

/// Performs hardware `FXSAVE64` for `outgoing_pid` and `FXRSTOR64` for `incoming_pid`.
#[allow(dead_code)]
pub fn switch_fx_state(outgoing_pid: u32, incoming_pid: u32) -> bool {
    if outgoing_pid == incoming_pid {
        return true;
    }
    let mut g = Guard::acquire(&PROCS);
    let tab = g.table_mut();
    if let Some(out_entry) = tab.iter_mut().find(|p| p.info.pid == outgoing_pid) {
        cpu::fxsave64_to(&mut out_entry.fx_state);
    }
    if let Some(in_entry) = tab.iter().find(|p| p.info.pid == incoming_pid) {
        cpu::fxrstor64_from(&in_entry.fx_state);
        return true;
    }
    false
}

/// Updates the recorded executable path for an existing process (used by `SYS_EXECVE`).
pub fn update_program(pid: u32, program: &str) {
    let mut g = Guard::acquire(&PROCS);
    if let Some(entry) = g.table_mut().iter_mut().find(|p| p.info.pid == pid) {
        entry.info.program = String::from(program);
    }
}

/// Updates process `pid` with its exit code and captured stdout.
pub fn mark_exit(pid: u32, exit_code: i64, stdout: &str) {
    let now = pit::ticks();
    let mut g = Guard::acquire(&PROCS);
    let tab = g.table_mut();
    if let Some(entry) = tab.iter_mut().find(|p| p.info.pid == pid) {
        let p = &mut entry.info;
        p.state = if exit_code < 0 {
            ProcState::Killed
        } else {
            ProcState::Exited
        };
        p.exit_code = exit_code;
        p.end_tick = now;
        let capped = if stdout.len() > MAX_STORED_STDOUT {
            &stdout[..MAX_STORED_STDOUT]
        } else {
            stdout
        };
        p.stdout = String::from(capped);
    }
}

/// Records process `pid` exit status without replacing existing captured stdout.
#[allow(dead_code)]
pub fn register_exit(pid: u32, exit_code: i64) {
    mark_exit(pid, exit_code, "");
}

/// Inspects or reaps a completed child process matching `target_pid`
/// (`-1` or `0` or `< -1` matches any unreaped child of `ppid`).
pub fn wait_child_ex(target_pid: i32, ppid: u32, consume: bool) -> Option<(u32, i64)> {
    let mut g = Guard::acquire(&PROCS);
    let tab = g.table_mut();
    let idx = if target_pid <= 0 {
        tab.iter().position(|p| {
            p.info.ppid == ppid && p.info.state != ProcState::Running && !p.info.reaped
        })
    } else {
        let want = target_pid as u32;
        tab.iter().position(|p| {
            p.info.pid == want && p.info.state != ProcState::Running && !p.info.reaped
        })
    }?;

    if consume {
        tab[idx].info.reaped = true;
    }
    Some((tab[idx].info.pid, tab[idx].info.exit_code))
}

/// Reaps a completed child process matching `target_pid` (`-1` or `0` matches any unreaped child of `ppid`).
pub fn wait_child(target_pid: i32, ppid: u32) -> Option<(u32, i64)> {
    wait_child_ex(target_pid, ppid, true)
}

/// Marks a tracked process as killed/reaped by PID (for `kill <pid>` and `SYS_KILL`).
pub fn kill_pid(pid: u32, signal: i32) -> Result<(), &'static str> {
    let mut g = Guard::acquire(&PROCS);
    let tab = g.table_mut();
    let Some(entry) = tab.iter_mut().find(|p| p.info.pid == pid) else {
        return Err("No such process");
    };
    let p = &mut entry.info;
    if p.state == ProcState::Running {
        p.state = ProcState::Killed;
        p.exit_code = -(signal.abs().max(1) as i64);
        p.end_tick = pit::ticks();
    } else {
        p.state = ProcState::Killed;
    }
    Ok(())
}

/// Returns a single tracked process snapshot by PID.
pub fn get(pid: u32) -> Option<ProcInfo> {
    let mut g = Guard::acquire(&PROCS);
    g.table_mut()
        .iter()
        .find(|p| p.info.pid == pid)
        .map(|entry| entry.info.clone())
}

/// Returns a cloned snapshot of all tracked Ring-3 POSIX processes.
pub fn list() -> Vec<ProcInfo> {
    let mut g = Guard::acquire(&PROCS);
    g.table_mut()
        .iter()
        .map(|entry| entry.info.clone())
        .collect()
}

struct BgJob {
    pid: u32,
    ppid: u32,
    path: String,
    args: Vec<String>,
    policy: SandboxPolicy,
}

struct BgLock {
    locked: AtomicBool,
    queue: UnsafeCell<Option<Vec<BgJob>>>,
}

unsafe impl Sync for BgLock {}

static BG_JOBS: BgLock = BgLock {
    locked: AtomicBool::new(false),
    queue: UnsafeCell::new(None),
};

struct BgGuard<'a> {
    lock: &'a BgLock,
    saved_if: bool,
}

impl<'a> BgGuard<'a> {
    fn acquire(lock: &'a BgLock) -> Self {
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

    fn queue_mut(&mut self) -> &mut Vec<BgJob> {
        let slot = unsafe { &mut *self.lock.queue.get() };
        slot.get_or_insert_with(Vec::new)
    }
}

impl Drop for BgGuard<'_> {
    fn drop(&mut self) {
        self.lock.locked.store(false, Ordering::Release);
        if self.saved_if {
            cpu::sti();
        }
    }
}

/// Queues a Ring-3 ELF binary for asynchronous background execution and returns its PID immediately.
pub fn spawn_bg(
    ppid: u32,
    path: &str,
    args: &[&str],
    policy: SandboxPolicy,
) -> Result<u32, &'static str> {
    let norm = path.trim_start_matches('/');
    let exists = fs::read(norm).is_some()
        || norm
            .strip_prefix("bin/")
            .and_then(|rest| fs::read(&alloc::format!("disk/bin/{}", rest)))
            .is_some();
    if !exists {
        return Err("ELF binary not found");
    }
    let pid = register_start(ppid, path);
    let mut owned_args: Vec<String> = Vec::with_capacity(args.len().max(1));
    if args.is_empty() {
        owned_args.push(String::from(path));
    } else {
        for &a in args {
            owned_args.push(String::from(a));
        }
    }
    {
        let mut g = BgGuard::acquire(&BG_JOBS);
        g.queue_mut().push(BgJob {
            pid,
            ppid,
            path: String::from(path),
            args: owned_args,
            policy,
        });
    }
    crate::serial_println!("[wmos] proc bg start pid={} prog={}", pid, path);
    Ok(pid)
}

/// Returns the number of queued background Ring-3 jobs awaiting execution.
pub fn bg_pending_count() -> usize {
    let mut g = BgGuard::acquire(&BG_JOBS);
    g.queue_mut().len()
}

/// Polls and runs one queued asynchronous background Ring-3 process per desktop tick.
pub fn poll_bg_jobs() -> Option<(u32, i64)> {
    let job = {
        let mut g = BgGuard::acquire(&BG_JOBS);
        let q = g.queue_mut();
        if q.is_empty() {
            return None;
        }
        q.remove(0)
    };
    let norm = job.path.trim_start_matches('/');
    let Some(bytes) = fs::read(norm).or_else(|| {
        norm.strip_prefix("bin/")
            .and_then(|rest| fs::read(&alloc::format!("disk/bin/{}", rest)))
    }) else {
        mark_exit(job.pid, -1, "ELF binary not found");
        crate::serial_println!("[wmos] proc bg done pid={} exit=-1", job.pid);
        return Some((job.pid, -1));
    };
    let arg_refs: Vec<&str> = job.args.iter().map(|s| s.as_str()).collect();
    match elf::run_elf_for_pid(job.pid, job.ppid, &bytes, &arg_refs, &[], job.policy, true) {
        Ok(out) => {
            mark_exit(job.pid, out.exit_code, &out.stdout);
            crate::serial_println!(
                "[wmos] proc bg done pid={} exit={} bytes={}",
                job.pid,
                out.exit_code,
                out.stdout.len()
            );
            Some((job.pid, out.exit_code))
        }
        Err(e) => {
            mark_exit(job.pid, -1, e);
            crate::serial_println!("[wmos] proc bg done pid={} exit=-1", job.pid);
            Some((job.pid, -1))
        }
    }
}

/// Resolves an ELF binary path from VFS (`/disk/...` or RAMFS) and executes it as a tracked child PID.
pub fn spawn_path_sync(
    ppid: u32,
    path: &str,
    args: &[&str],
    stdin: &[u8],
    policy: SandboxPolicy,
    log_stdout: bool,
) -> Result<(u32, i64, String), &'static str> {
    let norm = path.trim_start_matches('/');
    let bytes = fs::read(norm)
        .or_else(|| {
            if let Some(rest) = norm.strip_prefix("bin/") {
                let alt = alloc::format!("disk/bin/{}", rest);
                fs::read(&alt)
            } else {
                None
            }
        })
        .ok_or("ELF binary not found")?;

    let pid = register_start(ppid, path);
    let mut eff_args: Vec<&str> = Vec::with_capacity(args.len().max(1));
    if args.is_empty() {
        eff_args.push(path);
    } else {
        eff_args.extend_from_slice(args);
    }

    match elf::run_elf_for_pid(pid, ppid, &bytes, &eff_args, stdin, policy, log_stdout) {
        Ok(out) => {
            mark_exit(pid, out.exit_code, &out.stdout);
            Ok((pid, out.exit_code, out.stdout))
        }
        Err(e) => {
            mark_exit(pid, -1, e);
            Err(e)
        }
    }
}
