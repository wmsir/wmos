//! Extended Linux x86_64 ABI v2 Subsystems (`user/linux_abi_v2.rs`).
//!
//! Pure `#![no_std]` (plus `alloc`), pure-integer implementations of four Linux
//! userspace ABI subsystems:
//! 1. POSIX Job Control & Sessions (`JobControlTable`: `setsid`, `setpgid`,
//!    `getpgrp`, `getsid`, `tcgetpgrp`, `tcsetpgrp`, process-group signaling).
//! 2. `io_uring` Asynchronous Submission/Completion Engine (`IoUringInstance`:
//!    `io_uring_setup`, `io_uring_enter`, NOP/READ/WRITE/FSYNC/POLL_ADD,
//!    linked SQEs, monotonic `user_data` CQE matching, overflow accounting).
//! 3. `AF_NETLINK` (`NETLINK_ROUTE`) binary encoder/decoder answering
//!    `RTM_GETLINK` and `RTM_GETADDR` for `lo`, `eth0`, and `wg0`.
//! 4. Extended Attributes (`XattrStore`: `setxattr`/`getxattr`/`listxattr`/
//!    `removexattr` with `XATTR_CREATE`/`XATTR_REPLACE`) and runtime
//!    `dlopen`/`dlsym`/`dlclose` registry (`DynLibRegistry`) with x86_64
//!    Variant-II TLS relocation calculation (`R_X86_64_TPOFF64`,
//!    `R_X86_64_DTPMOD64`, `R_X86_64_DTPOFF64`).

use alloc::collections::{BTreeMap, VecDeque};
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use core::mem::size_of;

// ============================================================================
// Common Linux x86_64 Syscall Numbers, Signals & Negated Errnos
// ============================================================================

#[allow(dead_code)]
pub const SYS_SETPGID: u64 = 109;
#[allow(dead_code)]
pub const SYS_GETPGRP: u64 = 111;
#[allow(dead_code)]
pub const SYS_SETSID: u64 = 112;
#[allow(dead_code)]
pub const SYS_GETSID: u64 = 124;
#[allow(dead_code)]
pub const SYS_SETXATTR: u64 = 188;
#[allow(dead_code)]
pub const SYS_GETXATTR: u64 = 191;
#[allow(dead_code)]
pub const SYS_LISTXATTR: u64 = 194;
#[allow(dead_code)]
pub const SYS_REMOVEXATTR: u64 = 197;
#[allow(dead_code)]
pub const SYS_IO_URING_SETUP: u64 = 425;
#[allow(dead_code)]
pub const SYS_IO_URING_ENTER: u64 = 426;

#[allow(dead_code)]
pub const EPERM: i64 = -1;
#[allow(dead_code)]
pub const ENOENT: i64 = -2;
#[allow(dead_code)]
pub const ESRCH: i64 = -3;
#[allow(dead_code)]
pub const EBADF: i64 = -9;
#[allow(dead_code)]
pub const EAGAIN: i64 = -11;
#[allow(dead_code)]
pub const ENOMEM: i64 = -12;
#[allow(dead_code)]
pub const EACCES: i64 = -13;
#[allow(dead_code)]
pub const EEXIST: i64 = -17;
#[allow(dead_code)]
pub const EINVAL: i64 = -22;
#[allow(dead_code)]
pub const ENOTTY: i64 = -25;
#[allow(dead_code)]
pub const ERANGE: i64 = -34;
#[allow(dead_code)]
pub const ENODATA: i64 = -61;
#[allow(dead_code)]
pub const EOPNOTSUPP: i64 = -95;
#[allow(dead_code)]
pub const ECANCELED: i64 = -125;

#[allow(dead_code)]
pub const SIGHUP: u32 = 1;
#[allow(dead_code)]
pub const SIGINT: u32 = 2;
#[allow(dead_code)]
pub const SIGKILL: u32 = 9;
#[allow(dead_code)]
pub const SIGCONT: u32 = 18;
#[allow(dead_code)]
pub const SIGSTOP: u32 = 19;
#[allow(dead_code)]
pub const SIGTSTP: u32 = 20;
#[allow(dead_code)]
pub const SIGTTIN: u32 = 21;
#[allow(dead_code)]
pub const SIGTTOU: u32 = 22;

const MAX_SIGNAL_NR: u32 = 32;

#[inline]
const fn sig_mask(sig: u32) -> u64 {
    if sig == 0 || sig >= MAX_SIGNAL_NR {
        0
    } else {
        1u64 << (sig - 1)
    }
}

const STOP_SIGNALS_MASK: u64 =
    sig_mask(SIGSTOP) | sig_mask(SIGTSTP) | sig_mask(SIGTTIN) | sig_mask(SIGTTOU);

// ============================================================================
// 1. POSIX Job Control & Sessions
// ============================================================================

/// Scheduling lifecycle state tracked for job-control signaling.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(dead_code)]
pub enum JobProcState {
    Running,
    Stopped,
    Zombie,
}

#[derive(Clone, Debug)]
struct JobProcess {
    pid: u32,
    ppid: u32,
    pgid: u32,
    sid: u32,
    tty_id: Option<u32>,
    state: JobProcState,
    pending_signals: u64,
    execed: bool,
}

#[derive(Clone, Copy, Debug)]
struct ControllingTty {
    session_id: u32,
    fg_pgid: u32,
}

/// Kernel table tracking POSIX sessions, process groups, controlling TTYs,
/// and job-control signal delivery (`SIGHUP`, `SIGTSTP`, `SIGCONT`).
#[allow(dead_code)]
pub struct JobControlTable {
    procs: BTreeMap<u32, JobProcess>,
    ttys: BTreeMap<u32, ControllingTty>,
}

#[allow(dead_code)]
impl JobControlTable {
    /// Creates an empty job-control table.
    pub fn new() -> Self {
        Self {
            procs: BTreeMap::new(),
            ttys: BTreeMap::new(),
        }
    }

    /// Registers an initial or synthetic process entry.
    pub fn register_process(
        &mut self,
        pid: u32,
        ppid: u32,
        pgid: u32,
        sid: u32,
    ) -> Result<(), i64> {
        if pid == 0 || pgid == 0 || sid == 0 {
            return Err(EINVAL);
        }
        if self.procs.contains_key(&pid) {
            return Err(EEXIST);
        }
        self.procs.insert(
            pid,
            JobProcess {
                pid,
                ppid,
                pgid,
                sid,
                tty_id: None,
                state: JobProcState::Running,
                pending_signals: 0,
                execed: false,
            },
        );
        Ok(())
    }

    /// Forks a child process inheriting parent's `pgid`, `sid`, and controlling TTY.
    pub fn fork_child(&mut self, parent_pid: u32, child_pid: u32) -> Result<(), i64> {
        if child_pid == 0 {
            return Err(EINVAL);
        }
        if self.procs.contains_key(&child_pid) {
            return Err(EEXIST);
        }
        let parent = self.procs.get(&parent_pid).ok_or(ESRCH)?;
        let child = JobProcess {
            pid: child_pid,
            ppid: parent_pid,
            pgid: parent.pgid,
            sid: parent.sid,
            tty_id: parent.tty_id,
            state: JobProcState::Running,
            pending_signals: 0,
            execed: false,
        };
        self.procs.insert(child_pid, child);
        Ok(())
    }

    /// Marks a process as having executed a new image (restricts parent `setpgid`).
    pub fn mark_execed(&mut self, pid: u32) -> Result<(), i64> {
        let proc_entry = self.procs.get_mut(&pid).ok_or(ESRCH)?;
        proc_entry.execed = true;
        Ok(())
    }

    /// Attaches a controlling terminal to a session and sets its foreground process group.
    pub fn attach_tty(&mut self, tty_id: u32, session_id: u32, fg_pgid: u32) -> Result<(), i64> {
        if tty_id == 0 || session_id == 0 || fg_pgid == 0 {
            return Err(EINVAL);
        }
        let leader = self.procs.get(&session_id).ok_or(ESRCH)?;
        if leader.sid != session_id {
            return Err(EPERM);
        }
        let has_fg_group = self
            .procs
            .values()
            .any(|p| p.sid == session_id && p.pgid == fg_pgid && p.state != JobProcState::Zombie);
        if !has_fg_group {
            return Err(EPERM);
        }
        self.ttys.insert(
            tty_id,
            ControllingTty {
                session_id,
                fg_pgid,
            },
        );
        for proc_entry in self.procs.values_mut() {
            if proc_entry.sid == session_id {
                proc_entry.tty_id = Some(tty_id);
            }
        }
        Ok(())
    }

    /// POSIX `setsid(2)` (`SYS_SETSID = 112`).
    ///
    /// Fails with `EPERM` if `pid` is already a process-group leader.
    pub fn setsid(&mut self, pid: u32) -> Result<u32, i64> {
        let is_group_leader = self
            .procs
            .values()
            .any(|p| p.pgid == pid && p.state != JobProcState::Zombie);
        let proc_entry = self.procs.get_mut(&pid).ok_or(ESRCH)?;
        if proc_entry.pgid == pid || is_group_leader {
            return Err(EPERM);
        }
        proc_entry.sid = pid;
        proc_entry.pgid = pid;
        proc_entry.tty_id = None;
        Ok(pid)
    }

    /// POSIX `setpgid(2)` (`SYS_SETPGID = 109`).
    pub fn setpgid(
        &mut self,
        caller_pid: u32,
        target_pid: u32,
        new_pgid: u32,
    ) -> Result<(), i64> {
        let caller = self.procs.get(&caller_pid).ok_or(ESRCH)?;
        let caller_sid = caller.sid;

        let resolved_pid = if target_pid == 0 {
            caller_pid
        } else {
            target_pid
        };
        let resolved_pgid = if new_pgid == 0 {
            resolved_pid
        } else {
            new_pgid
        };

        let target = self.procs.get(&resolved_pid).ok_or(ESRCH)?;
        let is_self = resolved_pid == caller_pid;
        let is_child = target.ppid == caller_pid;
        if !is_self && !is_child {
            return Err(ESRCH);
        }
        if is_child && target.execed {
            return Err(EACCES);
        }
        if target.sid == target.pid {
            return Err(EPERM);
        }
        if is_child && target.sid != caller_sid {
            return Err(EPERM);
        }
        let target_sid = target.sid;

        if resolved_pgid != resolved_pid {
            let valid_existing_group = self.procs.values().any(|p| {
                p.pgid == resolved_pgid && p.sid == target_sid && p.state != JobProcState::Zombie
            });
            if !valid_existing_group {
                return Err(EPERM);
            }
        }

        if let Some(entry) = self.procs.get_mut(&resolved_pid) {
            entry.pgid = resolved_pgid;
            Ok(())
        } else {
            Err(ESRCH)
        }
    }

    /// POSIX `getpgrp(2)` (`SYS_GETPGRP = 111`).
    pub fn getpgrp(&self, pid: u32) -> Result<u32, i64> {
        self.procs.get(&pid).map(|p| p.pgid).ok_or(ESRCH)
    }

    /// POSIX `getsid(2)` (`SYS_GETSID = 124`).
    pub fn getsid(&self, caller_pid: u32, target_pid: u32) -> Result<u32, i64> {
        let caller = self.procs.get(&caller_pid).ok_or(ESRCH)?;
        let resolved_pid = if target_pid == 0 {
            caller_pid
        } else {
            target_pid
        };
        let target = self.procs.get(&resolved_pid).ok_or(ESRCH)?;
        if target.sid != caller.sid {
            return Err(EPERM);
        }
        Ok(target.sid)
    }

    /// POSIX `tcgetpgrp(3)` returning the foreground process group of `tty_id`.
    pub fn tcgetpgrp(&self, caller_pid: u32, tty_id: u32) -> Result<u32, i64> {
        let caller = self.procs.get(&caller_pid).ok_or(ESRCH)?;
        let tty = self.ttys.get(&tty_id).ok_or(ENOTTY)?;
        if caller.sid != tty.session_id {
            return Err(ENOTTY);
        }
        Ok(tty.fg_pgid)
    }

    /// POSIX `tcsetpgrp(3)` assigning foreground ownership of `tty_id` to `pgid`.
    pub fn tcsetpgrp(&mut self, caller_pid: u32, tty_id: u32, pgid: u32) -> Result<(), i64> {
        if pgid == 0 {
            return Err(EINVAL);
        }
        let caller = self.procs.get(&caller_pid).ok_or(ESRCH)?;
        let caller_sid = caller.sid;
        let tty_sid = self.ttys.get(&tty_id).ok_or(ENOTTY)?.session_id;
        if caller_sid != tty_sid {
            return Err(EPERM);
        }
        let valid_group = self
            .procs
            .values()
            .any(|p| p.pgid == pgid && p.sid == tty_sid && p.state != JobProcState::Zombie);
        if !valid_group {
            return Err(EPERM);
        }
        if let Some(tty) = self.ttys.get_mut(&tty_id) {
            tty.fg_pgid = pgid;
            Ok(())
        } else {
            Err(ENOTTY)
        }
    }

    /// Sends `sig` to every non-zombie process belonging to process group `pgid`.
    ///
    /// Implements job-control state transitions for `SIGTSTP`/`SIGSTOP` (stop),
    /// `SIGCONT` (resume & clear queued stop signals), and `SIGHUP`/`SIGKILL`.
    pub fn signal_pgroup(&mut self, pgid: u32, sig: u32) -> Result<usize, i64> {
        if pgid == 0 || sig == 0 || sig >= MAX_SIGNAL_NR {
            return Err(EINVAL);
        }
        let bit = sig_mask(sig);
        let mut delivered = 0usize;
        for proc_entry in self.procs.values_mut() {
            if proc_entry.pgid == pgid && proc_entry.state != JobProcState::Zombie {
                delivered += 1;
                if sig == SIGCONT {
                    proc_entry.pending_signals &= !STOP_SIGNALS_MASK;
                    proc_entry.pending_signals |= bit;
                    if proc_entry.state == JobProcState::Stopped {
                        proc_entry.state = JobProcState::Running;
                    }
                } else if (bit & STOP_SIGNALS_MASK) != 0 {
                    proc_entry.pending_signals &= !sig_mask(SIGCONT);
                    proc_entry.pending_signals |= bit;
                    proc_entry.state = JobProcState::Stopped;
                } else if sig == SIGKILL {
                    proc_entry.pending_signals |= bit;
                    proc_entry.state = JobProcState::Zombie;
                } else {
                    proc_entry.pending_signals |= bit;
                }
            }
        }
        if delivered == 0 {
            Err(ESRCH)
        } else {
            Ok(delivered)
        }
    }

    /// Performs POSIX controlling-TTY hangup: delivers `SIGHUP` to the session's
    /// foreground process group (and `SIGCONT` to stopped members) and detaches the TTY.
    pub fn hangup_tty(&mut self, tty_id: u32) -> Result<usize, i64> {
        let tty = self.ttys.remove(&tty_id).ok_or(ENOTTY)?;
        let mut affected = 0usize;
        for proc_entry in self.procs.values_mut() {
            if proc_entry.sid == tty.session_id && proc_entry.state != JobProcState::Zombie {
                proc_entry.tty_id = None;
                if proc_entry.pgid == tty.fg_pgid {
                    proc_entry.pending_signals |= sig_mask(SIGHUP);
                    if proc_entry.state == JobProcState::Stopped {
                        proc_entry.pending_signals &= !STOP_SIGNALS_MASK;
                        proc_entry.pending_signals |= sig_mask(SIGCONT);
                        proc_entry.state = JobProcState::Running;
                    }
                    affected += 1;
                }
            }
        }
        Ok(affected)
    }

    /// Reads the current job-control state of `pid`.
    pub fn process_state(&self, pid: u32) -> Result<JobProcState, i64> {
        self.procs.get(&pid).map(|p| p.state).ok_or(ESRCH)
    }

    /// Reads the pending signal bitmask of `pid`.
    pub fn pending_signals(&self, pid: u32) -> Result<u64, i64> {
        self.procs.get(&pid).map(|p| p.pending_signals).ok_or(ESRCH)
    }

    /// Clears a single consumed pending signal bit on `pid`.
    pub fn take_signal(&mut self, pid: u32, sig: u32) -> Result<bool, i64> {
        let proc_entry = self.procs.get_mut(&pid).ok_or(ESRCH)?;
        let bit = sig_mask(sig);
        if bit == 0 {
            return Err(EINVAL);
        }
        let was_set = (proc_entry.pending_signals & bit) != 0;
        proc_entry.pending_signals &= !bit;
        Ok(was_set)
    }
}

impl Default for JobControlTable {
    fn default() -> Self {
        Self::new()
    }
}

// ============================================================================
// 2. io_uring Asynchronous Submission / Completion Engine
// ============================================================================

#[allow(dead_code)]
pub const IORING_OP_NOP: u8 = 0;
#[allow(dead_code)]
pub const IORING_OP_FSYNC: u8 = 3;
#[allow(dead_code)]
pub const IORING_OP_POLL_ADD: u8 = 6;
#[allow(dead_code)]
pub const IORING_OP_READ: u8 = 22;
#[allow(dead_code)]
pub const IORING_OP_WRITE: u8 = 23;

#[allow(dead_code)]
pub const IOSQE_IO_DRAIN: u8 = 1 << 1;
#[allow(dead_code)]
pub const IOSQE_IO_LINK: u8 = 1 << 2;

#[allow(dead_code)]
pub const IORING_ENTER_GETEVENTS: u32 = 1 << 0;
#[allow(dead_code)]
pub const IORING_FEAT_SINGLE_MMAP: u32 = 1 << 0;
#[allow(dead_code)]
pub const IORING_FEAT_NODROP: u32 = 1 << 1;

const IORING_MAX_ENTRIES: u32 = 4096;

/// Linux `struct io_uring_sqe` (64 bytes).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[allow(dead_code)]
pub struct IoUringSqe {
    pub opcode: u8,
    pub flags: u8,
    pub ioprio: u16,
    pub fd: i32,
    pub off: u64,
    pub addr: u64,
    pub len: u32,
    pub op_flags: u32,
    pub user_data: u64,
    pub buf_index: u16,
    pub personality: u16,
    pub splice_fd_in: i32,
    pub pad: [u64; 2],
}

/// Linux `struct io_uring_cqe` (16 bytes).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[allow(dead_code)]
pub struct IoUringCqe {
    pub user_data: u64,
    pub res: i32,
    pub flags: u32,
}

/// Subset of Linux `struct io_uring_params` returned by `io_uring_setup`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[allow(dead_code)]
pub struct IoUringParams {
    pub sq_entries: u32,
    pub cq_entries: u32,
    pub flags: u32,
    pub features: u32,
    pub sq_dropped: u32,
    pub cq_overflow: u32,
}

const _: () = assert!(size_of::<IoUringSqe>() == 64);
const _: () = assert!(size_of::<IoUringCqe>() == 16);

struct RingFdState {
    data: Vec<u8>,
    poll_revents: u32,
    fsync_count: u64,
}

/// In-kernel `io_uring` instance with power-of-two SQ/CQ ring buffers,
/// bounds-checked IO slab memory, `IOSQE_IO_LINK` chain propagation,
/// monotonic `user_data` CQE completion matching, and CQ overflow accounting.
#[allow(dead_code)]
pub struct IoUringInstance {
    sq_ring: Vec<IoUringSqe>,
    sq_head: u32,
    sq_tail: u32,
    sq_mask: u32,
    cq_ring: Vec<IoUringCqe>,
    cq_head: u32,
    cq_tail: u32,
    cq_mask: u32,
    cq_overflow: u32,
    sq_dropped: u32,
    overflow_backlog: VecDeque<IoUringCqe>,
    io_slab: Vec<u8>,
    fds: BTreeMap<i32, RingFdState>,
    last_submitted_user_data: Option<u64>,
    link_failed: bool,
}

#[allow(dead_code)]
impl IoUringInstance {
    /// Creates an `io_uring` instance (`SYS_IO_URING_SETUP = 425`).
    ///
    /// `entries` is rounded up to a power of two in `1..=4096`. `cq_entries`
    /// defaults to `sq_entries * 2` when `None`.
    pub fn io_uring_setup(
        entries: u32,
        cq_entries_opt: Option<u32>,
        io_slab_bytes: usize,
    ) -> Result<(Self, IoUringParams), i64> {
        if entries == 0 || entries > IORING_MAX_ENTRIES {
            return Err(EINVAL);
        }
        let sq_entries = entries.next_power_of_two();
        let cq_raw = match cq_entries_opt {
            Some(c) if c == 0 || c > IORING_MAX_ENTRIES * 2 => return Err(EINVAL),
            Some(c) => c,
            None => sq_entries.saturating_mul(2),
        };
        let cq_entries = cq_raw.next_power_of_two();
        let params = IoUringParams {
            sq_entries,
            cq_entries,
            flags: 0,
            features: IORING_FEAT_SINGLE_MMAP | IORING_FEAT_NODROP,
            sq_dropped: 0,
            cq_overflow: 0,
        };
        let inst = Self {
            sq_ring: vec![IoUringSqe::default(); sq_entries as usize],
            sq_head: 0,
            sq_tail: 0,
            sq_mask: sq_entries - 1,
            cq_ring: vec![IoUringCqe::default(); cq_entries as usize],
            cq_head: 0,
            cq_tail: 0,
            cq_mask: cq_entries - 1,
            cq_overflow: 0,
            sq_dropped: 0,
            overflow_backlog: VecDeque::new(),
            io_slab: vec![0u8; io_slab_bytes],
            fds: BTreeMap::new(),
            last_submitted_user_data: None,
            link_failed: false,
        };
        Ok((inst, params))
    }

    /// Registers an in-memory file descriptor target for `READ`/`WRITE`/`FSYNC`/`POLL_ADD`.
    pub fn register_fd(&mut self, fd: i32, initial_data: Vec<u8>, poll_revents: u32) -> Result<(), i64> {
        if fd < 0 {
            return Err(EBADF);
        }
        self.fds.insert(
            fd,
            RingFdState {
                data: initial_data,
                poll_revents,
                fsync_count: 0,
            },
        );
        Ok(())
    }

    /// Copies bytes into the ring's bounds-checked IO slab at `offset`.
    pub fn write_slab(&mut self, offset: usize, src: &[u8]) -> Result<(), i64> {
        let end = offset.checked_add(src.len()).ok_or(EINVAL)?;
        if end > self.io_slab.len() {
            return Err(EINVAL);
        }
        self.io_slab[offset..end].copy_from_slice(src);
        Ok(())
    }

    /// Reads bytes from the ring's bounds-checked IO slab.
    pub fn read_slab(&self, offset: usize, len: usize) -> Result<&[u8], i64> {
        let end = offset.checked_add(len).ok_or(EINVAL)?;
        if end > self.io_slab.len() {
            return Err(EINVAL);
        }
        Ok(&self.io_slab[offset..end])
    }

    /// Returns a snapshot of an FD's current backing bytes.
    pub fn fd_data(&self, fd: i32) -> Result<&[u8], i64> {
        self.fds.get(&fd).map(|f| f.data.as_slice()).ok_or(EBADF)
    }

    /// Returns the number of `IORING_OP_FSYNC` operations completed on `fd`.
    pub fn fd_fsync_count(&self, fd: i32) -> Result<u64, i64> {
        self.fds.get(&fd).map(|f| f.fsync_count).ok_or(EBADF)
    }

    /// Enqueues an SQE into the submission ring. Returns `EAGAIN` if the SQ ring is full.
    pub fn push_sqe(&mut self, sqe: IoUringSqe) -> Result<(), i64> {
        let pending = self.sq_tail.wrapping_sub(self.sq_head);
        if pending >= self.sq_ring.len() as u32 {
            self.sq_dropped = self.sq_dropped.saturating_add(1);
            return Err(EAGAIN);
        }
        let slot = (self.sq_tail & self.sq_mask) as usize;
        self.sq_ring[slot] = sqe;
        self.sq_tail = self.sq_tail.wrapping_add(1);
        Ok(())
    }

    fn push_cqe(&mut self, cqe: IoUringCqe) {
        let in_ring = self.cq_tail.wrapping_sub(self.cq_head);
        if in_ring >= self.cq_ring.len() as u32 {
            self.cq_overflow = self.cq_overflow.saturating_add(1);
            self.overflow_backlog.push_back(cqe);
            return;
        }
        let slot = (self.cq_tail & self.cq_mask) as usize;
        self.cq_ring[slot] = cqe;
        self.cq_tail = self.cq_tail.wrapping_add(1);
    }

    fn execute_sqe(&mut self, sqe: IoUringSqe) -> i32 {
        match sqe.opcode {
            IORING_OP_NOP => 0,
            IORING_OP_READ => {
                let fd_state = match self.fds.get(&sqe.fd) {
                    Some(f) => f,
                    None => return EBADF as i32,
                };
                let dst_off = sqe.addr as usize;
                let req_len = sqe.len as usize;
                let dst_end = match dst_off.checked_add(req_len) {
                    Some(v) if v <= self.io_slab.len() => v,
                    _ => return EINVAL as i32,
                };
                let src_off = sqe.off as usize;
                if src_off >= fd_state.data.len() {
                    return 0;
                }
                let avail = fd_state.data.len() - src_off;
                let n = core::cmp::min(req_len, avail);
                self.io_slab[dst_off..dst_off + n].copy_from_slice(&fd_state.data[src_off..src_off + n]);
                let _ = dst_end;
                n as i32
            }
            IORING_OP_WRITE => {
                let src_off = sqe.addr as usize;
                let req_len = sqe.len as usize;
                let src_end = match src_off.checked_add(req_len) {
                    Some(v) if v <= self.io_slab.len() => v,
                    _ => return EINVAL as i32,
                };
                let fd_state = match self.fds.get_mut(&sqe.fd) {
                    Some(f) => f,
                    None => return EBADF as i32,
                };
                let dst_off = sqe.off as usize;
                let dst_end = match dst_off.checked_add(req_len) {
                    Some(v) => v,
                    None => return EINVAL as i32,
                };
                if dst_end > fd_state.data.len() {
                    fd_state.data.resize(dst_end, 0);
                }
                fd_state.data[dst_off..dst_end].copy_from_slice(&self.io_slab[src_off..src_end]);
                req_len as i32
            }
            IORING_OP_FSYNC => {
                let fd_state = match self.fds.get_mut(&sqe.fd) {
                    Some(f) => f,
                    None => return EBADF as i32,
                };
                fd_state.fsync_count = fd_state.fsync_count.saturating_add(1);
                0
            }
            IORING_OP_POLL_ADD => {
                let fd_state = match self.fds.get(&sqe.fd) {
                    Some(f) => f,
                    None => return EBADF as i32,
                };
                let matched = fd_state.poll_revents & sqe.op_flags;
                matched as i32
            }
            _ => EINVAL as i32,
        }
    }

    /// Processes up to `to_submit` SQEs (`SYS_IO_URING_ENTER = 426`), emitting CQEs
    /// with preserved `user_data` and handling `IOSQE_IO_LINK` cancellation and
    /// CQ overflow accounting.
    pub fn io_uring_enter(
        &mut self,
        to_submit: u32,
        min_complete: u32,
        flags: u32,
    ) -> Result<u32, i64> {
        let mut submitted = 0u32;
        while submitted < to_submit && self.sq_head != self.sq_tail {
            let slot = (self.sq_head & self.sq_mask) as usize;
            let sqe = self.sq_ring[slot];
            self.sq_head = self.sq_head.wrapping_add(1);
            submitted += 1;

            let res = if self.link_failed {
                ECANCELED as i32
            } else {
                self.execute_sqe(sqe)
            };

            if (sqe.flags & IOSQE_IO_LINK) != 0 {
                if res < 0 {
                    self.link_failed = true;
                }
            } else {
                self.link_failed = false;
            }

            self.last_submitted_user_data = Some(sqe.user_data);
            self.push_cqe(IoUringCqe {
                user_data: sqe.user_data,
                res,
                flags: 0,
            });
        }

        if (flags & IORING_ENTER_GETEVENTS) != 0 {
            let ready = self.cq_ready();
            if ready < min_complete {
                return Err(EAGAIN);
            }
        }
        Ok(submitted)
    }

    /// Pops the next CQE from the completion ring, refilling from overflow backlog.
    pub fn pop_cqe(&mut self) -> Option<IoUringCqe> {
        if self.cq_head == self.cq_tail {
            return None;
        }
        let slot = (self.cq_head & self.cq_mask) as usize;
        let cqe = self.cq_ring[slot];
        self.cq_head = self.cq_head.wrapping_add(1);
        if let Some(backlog) = self.overflow_backlog.pop_front() {
            let tail_slot = (self.cq_tail & self.cq_mask) as usize;
            self.cq_ring[tail_slot] = backlog;
            self.cq_tail = self.cq_tail.wrapping_add(1);
        }
        Some(cqe)
    }

    /// Returns total CQEs ready in ring plus overflow backlog.
    pub fn cq_ready(&self) -> u32 {
        self.cq_tail
            .wrapping_sub(self.cq_head)
            .saturating_add(self.overflow_backlog.len() as u32)
    }

    /// Returns total number of CQ overflow events recorded since setup.
    pub fn cq_overflow(&self) -> u32 {
        self.cq_overflow
    }

    /// Returns total number of SQ drops recorded when the SQ ring was full.
    pub fn sq_dropped(&self) -> u32 {
        self.sq_dropped
    }
}

// ============================================================================
// 3. AF_NETLINK (NETLINK_ROUTE) Binary Encoder / Decoder
// ============================================================================

#[allow(dead_code)]
pub const AF_UNSPEC: u8 = 0;
#[allow(dead_code)]
pub const AF_INET: u8 = 2;
#[allow(dead_code)]
pub const AF_INET6: u8 = 10;
#[allow(dead_code)]
pub const AF_NETLINK: u16 = 16;
#[allow(dead_code)]
pub const NETLINK_ROUTE: u32 = 0;

#[allow(dead_code)]
pub const NLMSG_NOOP: u16 = 1;
#[allow(dead_code)]
pub const NLMSG_ERROR: u16 = 2;
#[allow(dead_code)]
pub const NLMSG_DONE: u16 = 3;

#[allow(dead_code)]
pub const RTM_NEWLINK: u16 = 16;
#[allow(dead_code)]
pub const RTM_GETLINK: u16 = 18;
#[allow(dead_code)]
pub const RTM_NEWADDR: u16 = 20;
#[allow(dead_code)]
pub const RTM_GETADDR: u16 = 22;

#[allow(dead_code)]
pub const NLM_F_REQUEST: u16 = 0x0001;
#[allow(dead_code)]
pub const NLM_F_MULTI: u16 = 0x0002;
#[allow(dead_code)]
pub const NLM_F_ROOT: u16 = 0x0100;
#[allow(dead_code)]
pub const NLM_F_MATCH: u16 = 0x0200;
#[allow(dead_code)]
pub const NLM_F_DUMP: u16 = NLM_F_ROOT | NLM_F_MATCH;

#[allow(dead_code)]
pub const IFLA_ADDRESS: u16 = 1;
#[allow(dead_code)]
pub const IFLA_IFNAME: u16 = 3;
#[allow(dead_code)]
pub const IFLA_MTU: u16 = 4;

#[allow(dead_code)]
pub const IFA_ADDRESS: u16 = 1;
#[allow(dead_code)]
pub const IFA_LOCAL: u16 = 2;
#[allow(dead_code)]
pub const IFA_LABEL: u16 = 3;

#[allow(dead_code)]
pub const ARPHRD_ETHER: u16 = 1;
#[allow(dead_code)]
pub const ARPHRD_LOOPBACK: u16 = 772;
#[allow(dead_code)]
pub const ARPHRD_NONE: u16 = 65534;

#[allow(dead_code)]
pub const IFF_UP: u32 = 1 << 0;
#[allow(dead_code)]
pub const IFF_LOOPBACK: u32 = 1 << 3;
#[allow(dead_code)]
pub const IFF_RUNNING: u32 = 1 << 6;
#[allow(dead_code)]
pub const IFF_NOARP: u32 = 1 << 7;

#[allow(dead_code)]
pub const RT_SCOPE_UNIVERSE: u8 = 0;
#[allow(dead_code)]
pub const RT_SCOPE_HOST: u8 = 254;

#[allow(dead_code)]
pub const NLMSG_HDRLEN: usize = 16;
#[allow(dead_code)]
pub const IFINFOMSG_LEN: usize = 16;
#[allow(dead_code)]
pub const IFADDRMSG_LEN: usize = 8;
#[allow(dead_code)]
pub const NLA_HDRLEN: usize = 4;

#[inline]
#[allow(dead_code)]
pub const fn nlmsg_align(len: usize) -> usize {
    (len + 3) & !3
}

/// Linux `struct nlmsghdr` (16 bytes, little-endian).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(dead_code)]
pub struct NlMsgHdr {
    pub nlmsg_len: u32,
    pub nlmsg_type: u16,
    pub nlmsg_flags: u16,
    pub nlmsg_seq: u32,
    pub nlmsg_pid: u32,
}

#[allow(dead_code)]
impl NlMsgHdr {
    pub fn encode(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.nlmsg_len.to_le_bytes());
        out.extend_from_slice(&self.nlmsg_type.to_le_bytes());
        out.extend_from_slice(&self.nlmsg_flags.to_le_bytes());
        out.extend_from_slice(&self.nlmsg_seq.to_le_bytes());
        out.extend_from_slice(&self.nlmsg_pid.to_le_bytes());
    }

    pub fn decode(buf: &[u8]) -> Result<Self, i64> {
        if buf.len() < NLMSG_HDRLEN {
            return Err(EINVAL);
        }
        let nlmsg_len = u32::from_le_bytes([buf[0], buf[1], buf[2], buf[3]]);
        let nlmsg_type = u16::from_le_bytes([buf[4], buf[5]]);
        let nlmsg_flags = u16::from_le_bytes([buf[6], buf[7]]);
        let nlmsg_seq = u32::from_le_bytes([buf[8], buf[9], buf[10], buf[11]]);
        let nlmsg_pid = u32::from_le_bytes([buf[12], buf[13], buf[14], buf[15]]);
        if (nlmsg_len as usize) < NLMSG_HDRLEN || (nlmsg_len as usize) > buf.len() {
            return Err(EINVAL);
        }
        Ok(Self {
            nlmsg_len,
            nlmsg_type,
            nlmsg_flags,
            nlmsg_seq,
            nlmsg_pid,
        })
    }
}

/// Linux `struct ifinfomsg` (16 bytes, little-endian).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(dead_code)]
pub struct IfInfoMsg {
    pub ifi_family: u8,
    pub ifi_pad: u8,
    pub ifi_type: u16,
    pub ifi_index: i32,
    pub ifi_flags: u32,
    pub ifi_change: u32,
}

#[allow(dead_code)]
impl IfInfoMsg {
    pub fn encode(&self, out: &mut Vec<u8>) {
        out.push(self.ifi_family);
        out.push(self.ifi_pad);
        out.extend_from_slice(&self.ifi_type.to_le_bytes());
        out.extend_from_slice(&self.ifi_index.to_le_bytes());
        out.extend_from_slice(&self.ifi_flags.to_le_bytes());
        out.extend_from_slice(&self.ifi_change.to_le_bytes());
    }

    pub fn decode(buf: &[u8]) -> Result<Self, i64> {
        if buf.len() < IFINFOMSG_LEN {
            return Err(EINVAL);
        }
        Ok(Self {
            ifi_family: buf[0],
            ifi_pad: buf[1],
            ifi_type: u16::from_le_bytes([buf[2], buf[3]]),
            ifi_index: i32::from_le_bytes([buf[4], buf[5], buf[6], buf[7]]),
            ifi_flags: u32::from_le_bytes([buf[8], buf[9], buf[10], buf[11]]),
            ifi_change: u32::from_le_bytes([buf[12], buf[13], buf[14], buf[15]]),
        })
    }
}

/// Linux `struct ifaddrmsg` (8 bytes, little-endian).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(dead_code)]
pub struct IfAddrMsg {
    pub ifa_family: u8,
    pub ifa_prefixlen: u8,
    pub ifa_flags: u8,
    pub ifa_scope: u8,
    pub ifa_index: u32,
}

#[allow(dead_code)]
impl IfAddrMsg {
    pub fn encode(&self, out: &mut Vec<u8>) {
        out.push(self.ifa_family);
        out.push(self.ifa_prefixlen);
        out.push(self.ifa_flags);
        out.push(self.ifa_scope);
        out.extend_from_slice(&self.ifa_index.to_le_bytes());
    }

    pub fn decode(buf: &[u8]) -> Result<Self, i64> {
        if buf.len() < IFADDRMSG_LEN {
            return Err(EINVAL);
        }
        Ok(Self {
            ifa_family: buf[0],
            ifa_prefixlen: buf[1],
            ifa_flags: buf[2],
            ifa_scope: buf[3],
            ifa_index: u32::from_le_bytes([buf[4], buf[5], buf[6], buf[7]]),
        })
    }
}

/// Encodes a single 4-byte-aligned Netlink attribute (`struct nlattr`).
#[allow(dead_code)]
pub fn encode_nlattr(out: &mut Vec<u8>, attr_type: u16, payload: &[u8]) {
    let raw_len = NLA_HDRLEN + payload.len();
    let aligned_len = nlmsg_align(raw_len);
    out.extend_from_slice(&(raw_len as u16).to_le_bytes());
    out.extend_from_slice(&attr_type.to_le_bytes());
    out.extend_from_slice(payload);
    for _ in raw_len..aligned_len {
        out.push(0);
    }
}

/// Decodes a sequence of 4-byte-aligned Netlink attributes into `(type, payload)` slices.
#[allow(dead_code)]
pub fn decode_nlattrs(mut buf: &[u8]) -> Result<Vec<(u16, &[u8])>, i64> {
    let mut attrs = Vec::new();
    while !buf.is_empty() {
        if buf.len() < NLA_HDRLEN {
            return Err(EINVAL);
        }
        let nla_len = u16::from_le_bytes([buf[0], buf[1]]) as usize;
        let nla_type = u16::from_le_bytes([buf[2], buf[3]]);
        if nla_len < NLA_HDRLEN || nla_len > buf.len() {
            return Err(EINVAL);
        }
        attrs.push((nla_type, &buf[NLA_HDRLEN..nla_len]));
        let step = nlmsg_align(nla_len);
        if step > buf.len() {
            break;
        }
        buf = &buf[step..];
    }
    Ok(attrs)
}

#[derive(Clone, Debug)]
struct NetlinkIface {
    index: u32,
    name: &'static str,
    hw_type: u16,
    flags: u32,
    mtu: u32,
    mac: Option<[u8; 6]>,
    ipv4: [u8; 4],
    prefix_len: u8,
    scope: u8,
}

/// Kernel `NETLINK_ROUTE` responder providing binary `RTM_GETLINK` and `RTM_GETADDR`
/// replies for `lo`, `eth0`, and `wg0`.
#[allow(dead_code)]
pub struct NetlinkRouteSocket {
    ifaces: [NetlinkIface; 3],
}

#[allow(dead_code)]
impl NetlinkRouteSocket {
    /// Initializes the standard WMOS interface table (`lo`, `eth0`, `wg0`).
    pub fn new() -> Self {
        Self {
            ifaces: [
                NetlinkIface {
                    index: 1,
                    name: "lo",
                    hw_type: ARPHRD_LOOPBACK,
                    flags: IFF_UP | IFF_LOOPBACK | IFF_RUNNING,
                    mtu: 65536,
                    mac: Some([0x00, 0x00, 0x00, 0x00, 0x00, 0x00]),
                    ipv4: [127, 0, 0, 1],
                    prefix_len: 8,
                    scope: RT_SCOPE_HOST,
                },
                NetlinkIface {
                    index: 2,
                    name: "eth0",
                    hw_type: ARPHRD_ETHER,
                    flags: IFF_UP | IFF_RUNNING,
                    mtu: 1500,
                    mac: Some([0x52, 0x54, 0x00, 0x12, 0x34, 0x56]),
                    ipv4: [10, 0, 2, 15],
                    prefix_len: 24,
                    scope: RT_SCOPE_UNIVERSE,
                },
                NetlinkIface {
                    index: 3,
                    name: "wg0",
                    hw_type: ARPHRD_NONE,
                    flags: IFF_UP | IFF_RUNNING | IFF_NOARP,
                    mtu: 1420,
                    mac: None,
                    ipv4: [10, 8, 0, 2],
                    prefix_len: 24,
                    scope: RT_SCOPE_UNIVERSE,
                },
            ],
        }
    }

    fn push_nlmsg_error(out: &mut Vec<u8>, errno: i32, seq: u32, pid: u32, orig_hdr: Option<NlMsgHdr>) {
        let payload_len = 4 + NLMSG_HDRLEN;
        let hdr = NlMsgHdr {
            nlmsg_len: (NLMSG_HDRLEN + payload_len) as u32,
            nlmsg_type: NLMSG_ERROR,
            nlmsg_flags: 0,
            nlmsg_seq: seq,
            nlmsg_pid: pid,
        };
        hdr.encode(out);
        out.extend_from_slice(&errno.to_le_bytes());
        let echoed = orig_hdr.unwrap_or(NlMsgHdr {
            nlmsg_len: NLMSG_HDRLEN as u32,
            nlmsg_type: 0,
            nlmsg_flags: 0,
            nlmsg_seq: seq,
            nlmsg_pid: pid,
        });
        echoed.encode(out);
    }

    fn push_nlmsg_done(out: &mut Vec<u8>, seq: u32, pid: u32) {
        let hdr = NlMsgHdr {
            nlmsg_len: (NLMSG_HDRLEN + 4) as u32,
            nlmsg_type: NLMSG_DONE,
            nlmsg_flags: NLM_F_MULTI,
            nlmsg_seq: seq,
            nlmsg_pid: pid,
        };
        hdr.encode(out);
        out.extend_from_slice(&0i32.to_le_bytes());
    }

    /// Processes a binary `NETLINK_ROUTE` request and returns the serialized reply stream.
    pub fn handle_request(&self, req: &[u8], port_pid: u32) -> Vec<u8> {
        let mut out = Vec::new();
        let hdr = match NlMsgHdr::decode(req) {
            Ok(h) => h,
            Err(_) => {
                Self::push_nlmsg_error(&mut out, EINVAL as i32, 0, port_pid, None);
                return out;
            }
        };
        let payload = &req[NLMSG_HDRLEN..hdr.nlmsg_len as usize];
        let is_dump = (hdr.nlmsg_flags & NLM_F_DUMP) == NLM_F_DUMP;

        match hdr.nlmsg_type {
            RTM_GETLINK => {
                let filter_index = if payload.len() >= IFINFOMSG_LEN {
                    match IfInfoMsg::decode(payload) {
                        Ok(m) => m.ifi_index,
                        Err(_) => {
                            Self::push_nlmsg_error(&mut out, EINVAL as i32, hdr.nlmsg_seq, port_pid, Some(hdr));
                            return out;
                        }
                    }
                } else {
                    0
                };
                let mut matched = 0usize;
                for iface in &self.ifaces {
                    if !is_dump && filter_index > 0 && iface.index as i32 != filter_index {
                        continue;
                    }
                    matched += 1;
                    let mut body = Vec::new();
                    IfInfoMsg {
                        ifi_family: AF_UNSPEC,
                        ifi_pad: 0,
                        ifi_type: iface.hw_type,
                        ifi_index: iface.index as i32,
                        ifi_flags: iface.flags,
                        ifi_change: 0xFFFF_FFFF,
                    }
                    .encode(&mut body);
                    let mut name_z = iface.name.as_bytes().to_vec();
                    name_z.push(0);
                    encode_nlattr(&mut body, IFLA_IFNAME, &name_z);
                    encode_nlattr(&mut body, IFLA_MTU, &iface.mtu.to_le_bytes());
                    if let Some(mac) = iface.mac {
                        encode_nlattr(&mut body, IFLA_ADDRESS, &mac);
                    }
                    let msg_hdr = NlMsgHdr {
                        nlmsg_len: (NLMSG_HDRLEN + body.len()) as u32,
                        nlmsg_type: RTM_NEWLINK,
                        nlmsg_flags: if is_dump { NLM_F_MULTI } else { 0 },
                        nlmsg_seq: hdr.nlmsg_seq,
                        nlmsg_pid: port_pid,
                    };
                    msg_hdr.encode(&mut out);
                    out.extend_from_slice(&body);
                }
                if is_dump {
                    Self::push_nlmsg_done(&mut out, hdr.nlmsg_seq, port_pid);
                } else if matched == 0 {
                    Self::push_nlmsg_error(&mut out, ENOENT as i32, hdr.nlmsg_seq, port_pid, Some(hdr));
                }
            }
            RTM_GETADDR => {
                let (filter_family, filter_index) = if payload.len() >= IFADDRMSG_LEN {
                    match IfAddrMsg::decode(payload) {
                        Ok(m) => (m.ifa_family, m.ifa_index),
                        Err(_) => {
                            Self::push_nlmsg_error(&mut out, EINVAL as i32, hdr.nlmsg_seq, port_pid, Some(hdr));
                            return out;
                        }
                    }
                } else {
                    (AF_UNSPEC, 0)
                };
                let mut matched = 0usize;
                for iface in &self.ifaces {
                    if filter_family != AF_UNSPEC && filter_family != AF_INET {
                        continue;
                    }
                    if !is_dump && filter_index > 0 && iface.index != filter_index {
                        continue;
                    }
                    matched += 1;
                    let mut body = Vec::new();
                    IfAddrMsg {
                        ifa_family: AF_INET,
                        ifa_prefixlen: iface.prefix_len,
                        ifa_flags: 0,
                        ifa_scope: iface.scope,
                        ifa_index: iface.index,
                    }
                    .encode(&mut body);
                    encode_nlattr(&mut body, IFA_ADDRESS, &iface.ipv4);
                    encode_nlattr(&mut body, IFA_LOCAL, &iface.ipv4);
                    let mut label_z = iface.name.as_bytes().to_vec();
                    label_z.push(0);
                    encode_nlattr(&mut body, IFA_LABEL, &label_z);

                    let msg_hdr = NlMsgHdr {
                        nlmsg_len: (NLMSG_HDRLEN + body.len()) as u32,
                        nlmsg_type: RTM_NEWADDR,
                        nlmsg_flags: if is_dump { NLM_F_MULTI } else { 0 },
                        nlmsg_seq: hdr.nlmsg_seq,
                        nlmsg_pid: port_pid,
                    };
                    msg_hdr.encode(&mut out);
                    out.extend_from_slice(&body);
                }
                if is_dump {
                    Self::push_nlmsg_done(&mut out, hdr.nlmsg_seq, port_pid);
                } else if matched == 0 {
                    Self::push_nlmsg_error(&mut out, ENOENT as i32, hdr.nlmsg_seq, port_pid, Some(hdr));
                }
            }
            _ => {
                Self::push_nlmsg_error(
                    &mut out,
                    EOPNOTSUPP as i32,
                    hdr.nlmsg_seq,
                    port_pid,
                    Some(hdr),
                );
            }
        }
        out
    }
}

impl Default for NetlinkRouteSocket {
    fn default() -> Self {
        Self::new()
    }
}

// ============================================================================
// 4. Extended Attributes (xattr) & Runtime dlopen / dlsym / TLS Registry
// ============================================================================

#[allow(dead_code)]
pub const XATTR_CREATE: u32 = 1;
#[allow(dead_code)]
pub const XATTR_REPLACE: u32 = 2;

const MAX_XATTR_NAME_LEN: usize = 255;
const MAX_XATTR_VAL_LEN: usize = 65536;

fn validate_xattr_name(name: &str) -> Result<(), i64> {
    if name.is_empty() || name.len() > MAX_XATTR_NAME_LEN || name.as_bytes().contains(&0) {
        return Err(EINVAL);
    }
    let valid_ns = name.starts_with("user.")
        || name.starts_with("security.")
        || name.starts_with("system.")
        || name.starts_with("trusted.");
    if !valid_ns {
        return Err(EOPNOTSUPP);
    }
    Ok(())
}

/// Per-inode extended attribute store supporting `XATTR_CREATE` and `XATTR_REPLACE`.
#[allow(dead_code)]
pub struct XattrStore {
    inodes: BTreeMap<u64, BTreeMap<String, Vec<u8>>>,
}

#[allow(dead_code)]
impl XattrStore {
    /// Creates an empty extended attribute store.
    pub fn new() -> Self {
        Self {
            inodes: BTreeMap::new(),
        }
    }

    /// Sets or replaces an extended attribute on inode `ino`.
    pub fn setxattr(
        &mut self,
        ino: u64,
        name: &str,
        value: &[u8],
        flags: u32,
    ) -> Result<(), i64> {
        validate_xattr_name(name)?;
        if (flags & !(XATTR_CREATE | XATTR_REPLACE)) != 0
            || flags == (XATTR_CREATE | XATTR_REPLACE)
        {
            return Err(EINVAL);
        }
        if value.len() > MAX_XATTR_VAL_LEN {
            return Err(EINVAL);
        }
        let map = self.inodes.entry(ino).or_default();
        let exists = map.contains_key(name);
        if (flags & XATTR_CREATE) != 0 && exists {
            return Err(EEXIST);
        }
        if (flags & XATTR_REPLACE) != 0 && !exists {
            return Err(ENODATA);
        }
        map.insert(String::from(name), value.to_vec());
        Ok(())
    }

    /// Reads an extended attribute into `out` (passing an empty slice queries length).
    pub fn getxattr(&self, ino: u64, name: &str, out: &mut [u8]) -> Result<usize, i64> {
        validate_xattr_name(name)?;
        let val = self
            .inodes
            .get(&ino)
            .and_then(|m| m.get(name))
            .ok_or(ENODATA)?;
        if out.is_empty() {
            return Ok(val.len());
        }
        if out.len() < val.len() {
            return Err(ERANGE);
        }
        out[..val.len()].copy_from_slice(val);
        Ok(val.len())
    }

    /// Lists all NUL-terminated attribute names for inode `ino` (empty `out` queries size).
    pub fn listxattr(&self, ino: u64, out: &mut [u8]) -> Result<usize, i64> {
        let map = match self.inodes.get(&ino) {
            Some(m) => m,
            None => return Ok(0),
        };
        let total: usize = map.keys().map(|k| k.len() + 1).sum();
        if out.is_empty() {
            return Ok(total);
        }
        if out.len() < total {
            return Err(ERANGE);
        }
        let mut cursor = 0usize;
        for name in map.keys() {
            let bytes = name.as_bytes();
            out[cursor..cursor + bytes.len()].copy_from_slice(bytes);
            cursor += bytes.len();
            out[cursor] = 0;
            cursor += 1;
        }
        Ok(total)
    }

    /// Removes an extended attribute from inode `ino` (`ENODATA` if absent).
    pub fn removexattr(&mut self, ino: u64, name: &str) -> Result<(), i64> {
        validate_xattr_name(name)?;
        let map = self.inodes.get_mut(&ino).ok_or(ENODATA)?;
        if map.remove(name).is_none() {
            return Err(ENODATA);
        }
        if map.is_empty() {
            self.inodes.remove(&ino);
        }
        Ok(())
    }
}

impl Default for XattrStore {
    fn default() -> Self {
        Self::new()
    }
}

#[allow(dead_code)]
pub const RTLD_LAZY: u32 = 0x0001;
#[allow(dead_code)]
pub const RTLD_NOW: u32 = 0x0002;
#[allow(dead_code)]
pub const RTLD_GLOBAL: u32 = 0x0100;
#[allow(dead_code)]
pub const RTLD_LOCAL: u32 = 0x0000;

#[allow(dead_code)]
pub const R_X86_64_DTPMOD64: u32 = 16;
#[allow(dead_code)]
pub const R_X86_64_DTPOFF64: u32 = 17;
#[allow(dead_code)]
pub const R_X86_64_TPOFF64: u32 = 18;

/// Catalog entry describing a loadable shared library image.
#[derive(Clone, Debug)]
#[allow(dead_code)]
pub struct SharedLibSpec {
    pub name: String,
    pub base_addr: u64,
    pub tls_size: u64,
    pub tls_align: u64,
    pub symbols: BTreeMap<String, u64>,
}

#[derive(Clone, Debug)]
struct LoadedLib {
    name: String,
    base_addr: u64,
    refcount: u32,
    tls_modid: u64,
    tls_tpoff_base: i64,
    tls_size: u64,
    symbols: BTreeMap<String, u64>,
}

/// Refcounted runtime dynamic library registry implementing `dlopen`, `dlsym`,
/// `dlclose`, and x86_64 Variant-II TLS relocation calculation.
#[allow(dead_code)]
pub struct DynLibRegistry {
    catalog: BTreeMap<String, SharedLibSpec>,
    loaded_by_handle: BTreeMap<u64, LoadedLib>,
    handle_by_name: BTreeMap<String, u64>,
    next_handle: u64,
    next_tls_modid: u64,
    static_tls_used: u64,
}

#[allow(dead_code)]
impl DynLibRegistry {
    /// Creates an empty runtime dynamic-library registry.
    pub fn new() -> Self {
        Self {
            catalog: BTreeMap::new(),
            loaded_by_handle: BTreeMap::new(),
            handle_by_name: BTreeMap::new(),
            next_handle: 1,
            next_tls_modid: 1,
            static_tls_used: 0,
        }
    }

    /// Registers an available shared library descriptor in the catalog.
    pub fn register_available(&mut self, spec: SharedLibSpec) -> Result<(), i64> {
        if spec.name.is_empty() {
            return Err(EINVAL);
        }
        if spec.tls_align != 0 && !spec.tls_align.is_power_of_two() {
            return Err(EINVAL);
        }
        self.catalog.insert(spec.name.clone(), spec);
        Ok(())
    }

    /// Opens a shared library (`dlopen`), incrementing refcount if already resident.
    pub fn dlopen(&mut self, name: &str, flags: u32) -> Result<u64, i64> {
        if (flags & (RTLD_LAZY | RTLD_NOW)) == 0 {
            return Err(EINVAL);
        }
        if let Some(&existing_handle) = self.handle_by_name.get(name) {
            if let Some(lib) = self.loaded_by_handle.get_mut(&existing_handle) {
                lib.refcount = lib.refcount.checked_add(1).ok_or(ENOMEM)?;
                return Ok(existing_handle);
            }
        }
        let spec = self.catalog.get(name).ok_or(ENOENT)?.clone();
        let align = if spec.tls_align < 8 {
            8
        } else {
            spec.tls_align
        };
        let tls_tpoff_base = if spec.tls_size > 0 {
            let needed = self
                .static_tls_used
                .checked_add(spec.tls_size)
                .ok_or(ENOMEM)?;
            let aligned = needed
                .checked_add(align - 1)
                .ok_or(ENOMEM)?
                & !(align - 1);
            self.static_tls_used = aligned;
            -(aligned as i64)
        } else {
            0
        };
        let handle = self.next_handle;
        self.next_handle = self.next_handle.wrapping_add(1).max(1);
        let modid = self.next_tls_modid;
        self.next_tls_modid = self.next_tls_modid.wrapping_add(1).max(1);

        self.handle_by_name.insert(spec.name.clone(), handle);
        self.loaded_by_handle.insert(
            handle,
            LoadedLib {
                name: spec.name,
                base_addr: spec.base_addr,
                refcount: 1,
                tls_modid: modid,
                tls_tpoff_base,
                tls_size: spec.tls_size,
                symbols: spec.symbols,
            },
        );
        Ok(handle)
    }

    /// Resolves an exported symbol address (`dlsym`) relative to the library load base.
    pub fn dlsym(&self, handle: u64, symbol: &str) -> Result<u64, i64> {
        let lib = self.loaded_by_handle.get(&handle).ok_or(EBADF)?;
        let offset = lib.symbols.get(symbol).copied().ok_or(ENOENT)?;
        lib.base_addr.checked_add(offset).ok_or(EINVAL)
    }

    /// Decrements a library refcount (`dlclose`), unloading when the count hits zero.
    pub fn dlclose(&mut self, handle: u64) -> Result<u32, i64> {
        let remaining = {
            let lib = self.loaded_by_handle.get_mut(&handle).ok_or(EBADF)?;
            lib.refcount = lib.refcount.saturating_sub(1);
            lib.refcount
        };
        if remaining == 0 {
            if let Some(removed) = self.loaded_by_handle.remove(&handle) {
                self.handle_by_name.remove(&removed.name);
            }
        }
        Ok(remaining)
    }

    /// Computes an x86_64 ELF64 TLS relocation value for `handle`.
    ///
    /// - `R_X86_64_DTPMOD64` -> module TLS index (`1..`)
    /// - `R_X86_64_DTPOFF64` -> intra-module offset + `addend`
    /// - `R_X86_64_TPOFF64` -> Variant-II negative thread-pointer offset + `sym_tls_offset + addend`
    pub fn resolve_tls_reloc(
        &self,
        handle: u64,
        reloc_type: u32,
        sym_tls_offset: u64,
        addend: i64,
    ) -> Result<u64, i64> {
        let lib = self.loaded_by_handle.get(&handle).ok_or(EBADF)?;
        match reloc_type {
            R_X86_64_DTPMOD64 => Ok(lib.tls_modid),
            R_X86_64_DTPOFF64 => {
                let off = (sym_tls_offset as i64)
                    .checked_add(addend)
                    .ok_or(EINVAL)?;
                Ok(off as u64)
            }
            R_X86_64_TPOFF64 => {
                if lib.tls_size == 0 || sym_tls_offset >= lib.tls_size {
                    return Err(EINVAL);
                }
                let tpoff = lib
                    .tls_tpoff_base
                    .checked_add(sym_tls_offset as i64)
                    .and_then(|v| v.checked_add(addend))
                    .ok_or(EINVAL)?;
                Ok(tpoff as u64)
            }
            _ => Err(EINVAL),
        }
    }

    /// Queries the active refcount of `handle`.
    pub fn refcount(&self, handle: u64) -> Option<u32> {
        self.loaded_by_handle.get(&handle).map(|l| l.refcount)
    }

    /// Returns whether a shared library is currently mapped.
    pub fn is_loaded(&self, name: &str) -> bool {
        self.handle_by_name.contains_key(name)
    }

    /// Returns the loaded TLS module id for `handle`.
    pub fn tls_modid(&self, handle: u64) -> Result<u64, i64> {
        self.loaded_by_handle
            .get(&handle)
            .map(|l| l.tls_modid)
            .ok_or(EBADF)
    }
}

impl Default for DynLibRegistry {
    fn default() -> Self {
        Self::new()
    }
}

// ============================================================================
// Comprehensive Self-Test (Positive + Negative Error Cases)
// ============================================================================

/// Exercises all four `linux_abi_v2` subsystems end-to-end, verifying negative
/// errno semantics (`EPERM`, `ESRCH`, `ENODATA`, `EEXIST`) alongside normal paths.
#[allow(dead_code)]
pub fn linux_abi_v2_selftest() -> bool {
    // ---- 1. POSIX Job Control & Sessions ----
    let mut jc = JobControlTable::new();
    if jc.register_process(1, 0, 1, 1).is_err() {
        return false;
    }
    if jc.fork_child(1, 10).is_err() || jc.fork_child(10, 11).is_err() {
        return false;
    }
    // Group leader (pid 1) cannot call setsid -> EPERM.
    if jc.setsid(1) != Err(EPERM) {
        return false;
    }
    // Unknown pid -> ESRCH.
    if jc.setsid(999) != Err(ESRCH) || jc.getpgrp(999) != Err(ESRCH) {
        return false;
    }
    // Non-leader child pid 10 starts a new session (sid=10, pgid=10).
    if jc.setsid(10) != Ok(10) {
        return false;
    }
    if jc.getsid(10, 0) != Ok(10) || jc.getpgrp(10) != Ok(10) {
        return false;
    }
    // Cross-session getsid from pid 1 -> EPERM.
    if jc.getsid(1, 10) != Err(EPERM) {
        return false;
    }
    // Fork worker 12 in session 10, place it in its own foreground job group 12.
    if jc.fork_child(10, 12).is_err() || jc.fork_child(10, 13).is_err() {
        return false;
    }
    if jc.setpgid(10, 12, 12).is_err() || jc.setpgid(10, 13, 12).is_err() {
        return false;
    }
    if jc.attach_tty(1, 10, 10).is_err() {
        return false;
    }
    if jc.tcgetpgrp(10, 1) != Ok(10) {
        return false;
    }
    if jc.tcsetpgrp(10, 1, 12) != Ok(()) || jc.tcgetpgrp(12, 1) != Ok(12) {
        return false;
    }
    // Session 1 process cannot hijack session 10 TTY -> EPERM.
    if jc.tcsetpgrp(1, 1, 1) != Err(EPERM) {
        return false;
    }
    // Parent cannot setpgid on a child belonging to another session -> EPERM.
    if jc.setpgid(1, 10, 1) != Err(EPERM) {
        return false;
    }
    // Mark worker 12 execed: parent setpgid must fail with EACCES.
    if jc.mark_execed(12).is_err() || jc.setpgid(10, 12, 10) != Err(EACCES) {
        return false;
    }
    // Stop foreground group 12 with SIGTSTP, verify Stopped, then resume with SIGCONT.
    if jc.signal_pgroup(12, SIGTSTP) != Ok(2) {
        return false;
    }
    if jc.process_state(12) != Ok(JobProcState::Stopped)
        || jc.process_state(13) != Ok(JobProcState::Stopped)
    {
        return false;
    }
    if jc.signal_pgroup(12, SIGCONT) != Ok(2) {
        return false;
    }
    if jc.process_state(12) != Ok(JobProcState::Running) {
        return false;
    }
    // Signal unknown group -> ESRCH.
    if jc.signal_pgroup(777, SIGHUP) != Err(ESRCH) {
        return false;
    }
    // Re-stop group 12, hang up TTY -> receives SIGHUP + SIGCONT, returns Running.
    if jc.signal_pgroup(12, SIGTSTP) != Ok(2) {
        return false;
    }
    if jc.hangup_tty(1) != Ok(2) {
        return false;
    }
    let pend12 = match jc.pending_signals(12) {
        Ok(m) => m,
        Err(_) => return false,
    };
    if (pend12 & sig_mask(SIGHUP)) == 0 || (pend12 & sig_mask(SIGCONT)) == 0 {
        return false;
    }
    if jc.process_state(12) != Ok(JobProcState::Running) {
        return false;
    }

    // ---- 2. io_uring Asynchronous Submission / Completion Engine ----
    if IoUringInstance::io_uring_setup(0, None, 64).is_ok() {
        return false;
    }
    let (mut ring, params) = match IoUringInstance::io_uring_setup(4, Some(2), 256) {
        Ok(pair) => pair,
        Err(_) => return false,
    };
    if params.sq_entries != 4 || params.cq_entries != 2 {
        return false;
    }
    if ring.register_fd(7, b"hello-io-uring".to_vec(), 0x0005).is_err() {
        return false;
    }
    if ring.write_slab(64, b"ASYNC!").is_err() {
        return false;
    }
    // Queue 4 ops into a CQ ring of size 2 to force cq_overflow == 2 while preserving CQEs.
    let sqes = [
        IoUringSqe {
            opcode: IORING_OP_NOP,
            user_data: 101,
            ..IoUringSqe::default()
        },
        IoUringSqe {
            opcode: IORING_OP_READ,
            fd: 7,
            off: 6,
            addr: 0,
            len: 8,
            user_data: 102,
            ..IoUringSqe::default()
        },
        IoUringSqe {
            opcode: IORING_OP_WRITE,
            fd: 7,
            off: 0,
            addr: 64,
            len: 6,
            user_data: 103,
            ..IoUringSqe::default()
        },
        IoUringSqe {
            opcode: IORING_OP_FSYNC,
            fd: 7,
            user_data: 104,
            ..IoUringSqe::default()
        },
    ];
    for sqe in sqes {
        if ring.push_sqe(sqe).is_err() {
            return false;
        }
    }
    if ring.io_uring_enter(4, 4, IORING_ENTER_GETEVENTS) != Ok(4) {
        return false;
    }
    if ring.cq_overflow() != 2 || ring.cq_ready() != 4 {
        return false;
    }
    let expected = [(101u64, 0i32), (102, 8), (103, 6), (104, 0)];
    for (exp_ud, exp_res) in expected {
        match ring.pop_cqe() {
            Some(cqe) if cqe.user_data == exp_ud && cqe.res == exp_res => {}
            _ => return false,
        }
    }
    if ring.read_slab(0, 8) != Ok(b"io-uring") {
        return false;
    }
    if ring.fd_data(7) != Ok(b"ASYNC!io-uring") || ring.fd_fsync_count(7) != Ok(1) {
        return false;
    }
    // Poll add + linked SQE failure cancellation.
    if ring
        .push_sqe(IoUringSqe {
            opcode: IORING_OP_POLL_ADD,
            fd: 7,
            op_flags: 0x0001,
            user_data: 201,
            ..IoUringSqe::default()
        })
        .is_err()
        || ring
            .push_sqe(IoUringSqe {
                opcode: IORING_OP_READ,
                flags: IOSQE_IO_LINK,
                fd: 99, // invalid fd -> EBADF
                addr: 0,
                len: 4,
                user_data: 202,
                ..IoUringSqe::default()
            })
            .is_err()
        || ring
            .push_sqe(IoUringSqe {
                opcode: IORING_OP_NOP,
                user_data: 203,
                ..IoUringSqe::default()
            })
            .is_err()
    {
        return false;
    }
    if ring.io_uring_enter(3, 3, IORING_ENTER_GETEVENTS) != Ok(3) {
        return false;
    }
    match (ring.pop_cqe(), ring.pop_cqe(), ring.pop_cqe()) {
        (Some(a), Some(b), Some(c))
            if a.user_data == 201
                && a.res == 1
                && b.user_data == 202
                && b.res == EBADF as i32
                && c.user_data == 203
                && c.res == ECANCELED as i32 => {}
        _ => return false,
    }

    // ---- 3. AF_NETLINK (NETLINK_ROUTE) ----
    let nl = NetlinkRouteSocket::new();
    let mut link_req = Vec::new();
    NlMsgHdr {
        nlmsg_len: (NLMSG_HDRLEN + IFINFOMSG_LEN) as u32,
        nlmsg_type: RTM_GETLINK,
        nlmsg_flags: NLM_F_REQUEST | NLM_F_DUMP,
        nlmsg_seq: 42,
        nlmsg_pid: 1001,
    }
    .encode(&mut link_req);
    IfInfoMsg {
        ifi_family: AF_UNSPEC,
        ifi_pad: 0,
        ifi_type: 0,
        ifi_index: 0,
        ifi_flags: 0,
        ifi_change: 0,
    }
    .encode(&mut link_req);
    let link_resp = nl.handle_request(&link_req, 1001);
    let mut cursor = 0usize;
    let mut found_ifaces = Vec::new();
    let mut saw_done = false;
    while cursor < link_resp.len() {
        let h = match NlMsgHdr::decode(&link_resp[cursor..]) {
            Ok(v) => v,
            Err(_) => return false,
        };
        let end = cursor + h.nlmsg_len as usize;
        if h.nlmsg_type == NLMSG_DONE {
            saw_done = true;
            break;
        }
        if h.nlmsg_type != RTM_NEWLINK || h.nlmsg_seq != 42 {
            return false;
        }
        let attrs = match decode_nlattrs(&link_resp[cursor + NLMSG_HDRLEN + IFINFOMSG_LEN..end]) {
            Ok(a) => a,
            Err(_) => return false,
        };
        let mut name = String::new();
        let mut mtu = 0u32;
        for (t, v) in attrs {
            if t == IFLA_IFNAME && !v.is_empty() {
                let raw = if v[v.len() - 1] == 0 {
                    &v[..v.len() - 1]
                } else {
                    v
                };
                name = match core::str::from_utf8(raw) {
                    Ok(s) => String::from(s),
                    Err(_) => return false,
                };
            } else if t == IFLA_MTU && v.len() == 4 {
                mtu = u32::from_le_bytes([v[0], v[1], v[2], v[3]]);
            }
        }
        found_ifaces.push((name, mtu));
        cursor = end;
    }
    if !saw_done
        || found_ifaces.len() != 3
        || found_ifaces[0] != (String::from("lo"), 65536)
        || found_ifaces[1] != (String::from("eth0"), 1500)
        || found_ifaces[2] != (String::from("wg0"), 1420)
    {
        return false;
    }

    let mut addr_req = Vec::new();
    NlMsgHdr {
        nlmsg_len: (NLMSG_HDRLEN + IFADDRMSG_LEN) as u32,
        nlmsg_type: RTM_GETADDR,
        nlmsg_flags: NLM_F_REQUEST | NLM_F_DUMP,
        nlmsg_seq: 43,
        nlmsg_pid: 1001,
    }
    .encode(&mut addr_req);
    IfAddrMsg {
        ifa_family: AF_INET,
        ifa_prefixlen: 0,
        ifa_flags: 0,
        ifa_scope: 0,
        ifa_index: 0,
    }
    .encode(&mut addr_req);
    let addr_resp = nl.handle_request(&addr_req, 1001);
    let mut found_addrs = Vec::new();
    cursor = 0;
    saw_done = false;
    while cursor < addr_resp.len() {
        let h = match NlMsgHdr::decode(&addr_resp[cursor..]) {
            Ok(v) => v,
            Err(_) => return false,
        };
        let end = cursor + h.nlmsg_len as usize;
        if h.nlmsg_type == NLMSG_DONE {
            saw_done = true;
            break;
        }
        if h.nlmsg_type != RTM_NEWADDR {
            return false;
        }
        let attrs = match decode_nlattrs(&addr_resp[cursor + NLMSG_HDRLEN + IFADDRMSG_LEN..end]) {
            Ok(a) => a,
            Err(_) => return false,
        };
        let mut ip = [0u8; 4];
        for (t, v) in attrs {
            if t == IFA_ADDRESS && v.len() == 4 {
                ip.copy_from_slice(v);
            }
        }
        found_addrs.push(ip);
        cursor = end;
    }
    if !saw_done
        || found_addrs != vec![[127, 0, 0, 1], [10, 0, 2, 15], [10, 8, 0, 2]]
    {
        return false;
    }

    // Truncated request -> NLMSG_ERROR with EINVAL.
    let err_resp = nl.handle_request(&[1, 2, 3], 1001);
    let err_hdr = match NlMsgHdr::decode(&err_resp) {
        Ok(h) => h,
        Err(_) => return false,
    };
    if err_hdr.nlmsg_type != NLMSG_ERROR {
        return false;
    }
    let err_code = i32::from_le_bytes([
        err_resp[NLMSG_HDRLEN],
        err_resp[NLMSG_HDRLEN + 1],
        err_resp[NLMSG_HDRLEN + 2],
        err_resp[NLMSG_HDRLEN + 3],
    ]);
    if err_code != EINVAL as i32 {
        return false;
    }

    // ---- 4. Extended Attributes (xattr) & dlopen/dlsym/TLS Registry ----
    let mut xattrs = XattrStore::new();
    let mut buf = [0u8; 64];
    if xattrs.getxattr(42, "user.tag", &mut buf) != Err(ENODATA) {
        return false;
    }
    if xattrs.setxattr(42, "user.tag", b"alpha", XATTR_REPLACE) != Err(ENODATA) {
        return false;
    }
    if xattrs.setxattr(42, "user.tag", b"alpha", XATTR_CREATE).is_err() {
        return false;
    }
    if xattrs.setxattr(42, "user.tag", b"beta", XATTR_CREATE) != Err(EEXIST) {
        return false;
    }
    if xattrs.setxattr(42, "user.tag", b"beta", XATTR_REPLACE).is_err() {
        return false;
    }
    if xattrs.setxattr(42, "security.sel", b"wmos:t", XATTR_CREATE).is_err() {
        return false;
    }
    let n = match xattrs.getxattr(42, "user.tag", &mut buf) {
        Ok(sz) => sz,
        Err(_) => return false,
    };
    if &buf[..n] != b"beta" {
        return false;
    }
    let list_len = match xattrs.listxattr(42, &mut buf) {
        Ok(sz) => sz,
        Err(_) => return false,
    };
    if &buf[..list_len] != b"security.sel\0user.tag\0" {
        return false;
    }
    if xattrs.removexattr(42, "user.tag").is_err() {
        return false;
    }
    if xattrs.removexattr(42, "user.tag") != Err(ENODATA) {
        return false;
    }
    if xattrs.setxattr(42, "invalid.ns", b"x", 0) != Err(EOPNOTSUPP) {
        return false;
    }

    let mut dynlib = DynLibRegistry::new();
    let mut syms_a = BTreeMap::new();
    syms_a.insert(String::from("wmos_add"), 0x1200);
    let mut syms_b = BTreeMap::new();
    syms_b.insert(String::from("tls_init"), 0x0400);
    if dynlib
        .register_available(SharedLibSpec {
            name: String::from("libmath.so"),
            base_addr: 0x0060_0000,
            tls_size: 24,
            tls_align: 16,
            symbols: syms_a,
        })
        .is_err()
        || dynlib
            .register_available(SharedLibSpec {
                name: String::from("libtls.so"),
                base_addr: 0x0070_0000,
                tls_size: 40,
                tls_align: 16,
                symbols: syms_b,
            })
            .is_err()
    {
        return false;
    }
    if dynlib.dlopen("missing.so", RTLD_NOW) != Err(ENOENT) {
        return false;
    }
    let h1 = match dynlib.dlopen("libmath.so", RTLD_NOW | RTLD_GLOBAL) {
        Ok(h) => h,
        Err(_) => return false,
    };
    let h1_dup = match dynlib.dlopen("libmath.so", RTLD_LAZY) {
        Ok(h) => h,
        Err(_) => return false,
    };
    if h1 != h1_dup || dynlib.refcount(h1) != Some(2) {
        return false;
    }
    let h2 = match dynlib.dlopen("libtls.so", RTLD_NOW) {
        Ok(h) => h,
        Err(_) => return false,
    };
    if dynlib.dlsym(h1, "wmos_add") != Ok(0x0060_1200)
        || dynlib.dlsym(h1, "absent_sym") != Err(ENOENT)
    {
        return false;
    }
    // Variant-II TLS: libmath (size 24, align 16) -> aligned 32 => tpoff_base = -32
    // libtls (used 32 + 40 = 72, align 16) -> aligned 80 => tpoff_base = -80
    if dynlib.resolve_tls_reloc(h1, R_X86_64_DTPMOD64, 0, 0) != Ok(1)
        || dynlib.resolve_tls_reloc(h1, R_X86_64_DTPOFF64, 8, 4) != Ok(12)
        || dynlib.resolve_tls_reloc(h1, R_X86_64_TPOFF64, 8, 0) != Ok((-24i64) as u64)
        || dynlib.resolve_tls_reloc(h2, R_X86_64_DTPMOD64, 0, 0) != Ok(2)
        || dynlib.resolve_tls_reloc(h2, R_X86_64_TPOFF64, 16, 0) != Ok((-64i64) as u64)
    {
        return false;
    }
    if dynlib.dlclose(h1) != Ok(1) || !dynlib.is_loaded("libmath.so") {
        return false;
    }
    if dynlib.dlclose(h1) != Ok(0) || dynlib.is_loaded("libmath.so") {
        return false;
    }
    if dynlib.dlclose(h1) != Err(EBADF) || dynlib.dlsym(h1, "wmos_add") != Err(EBADF) {
        return false;
    }

    crate::serial_println!(
        "[wmos] linux_abi_v2 selftest ok jobctrl=ok io_uring=ok netlink=ok xattr_dlopen=ok"
    );
    true
}
