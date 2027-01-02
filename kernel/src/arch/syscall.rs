//! Ring-3 `syscall`/`sysret` Linux-compatible ABI + SSE2/x87 enablement + `SandboxPolicy` quotas.

use alloc::boxed::Box;
use alloc::collections::VecDeque;
use alloc::format;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::arch::{asm, global_asm};
use core::cell::UnsafeCell;
use core::mem::size_of;
use core::ptr::{copy_nonoverlapping, read_volatile, write_bytes, write_volatile};
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};

use crate::arch::{apic, cpu, pit, rtc};
use crate::auth;
use crate::fs;
use crate::mem::pmm;
use crate::mem::vmm::{self, UserAddressSpace};
use crate::serial_println;
use crate::task;
use crate::user::proc;

const IA32_EFER: u32 = 0xC000_0080;
const IA32_STAR: u32 = 0xC000_0081;
const IA32_LSTAR: u32 = 0xC000_0082;
const IA32_FMASK: u32 = 0xC000_0084;
const IA32_FS_BASE: u32 = 0xC000_0100;

// Linux x86_64 syscall numbers (preserving legacy WMOS hello.S compatibility on 20 & 96)
const SYS_READ: u64 = 0;
const SYS_WRITE: u64 = 1;
const SYS_OPEN: u64 = 2;
const SYS_CLOSE: u64 = 3;
const SYS_STAT: u64 = 4;
const SYS_FSTAT: u64 = 5;
const SYS_LSTAT: u64 = 6;
const SYS_POLL: u64 = 7;
const SYS_LSEEK: u64 = 8;
const SYS_MMAP: u64 = 9;
const SYS_MPROTECT: u64 = 10;
const SYS_MUNMAP: u64 = 11;
const SYS_BRK: u64 = 12;
const SYS_RT_SIGACTION: u64 = 13;
const SYS_RT_SIGPROCMASK: u64 = 14;
const SYS_RT_SIGRETURN: u64 = 15;
const SYS_IOCTL: u64 = 16;
const SYS_PREAD64: u64 = 17;
const SYS_PWRITE64: u64 = 18;
const SYS_READV: u64 = 19;
const SYS_WRITEV_OR_LEGACY_GETPID: u64 = 20;
const SYS_ACCESS: u64 = 21;
const SYS_PIPE: u64 = 22;
const SYS_SELECT: u64 = 23;
const SYS_SCHED_YIELD: u64 = 24;
const SYS_MREMAP: u64 = 25;
const SYS_MADVISE: u64 = 28;
const SYS_DUP: u64 = 32;
const SYS_DUP2: u64 = 33;
const SYS_NANOSLEEP: u64 = 35;
const SYS_GETPID: u64 = 39;
const SYS_SOCKET: u64 = 41;
const SYS_CONNECT: u64 = 42;
const SYS_ACCEPT: u64 = 43;
const SYS_SENDTO: u64 = 44;
const SYS_RECVFROM: u64 = 45;
const SYS_SENDMSG: u64 = 46;
const SYS_RECVMSG: u64 = 47;
const SYS_SHUTDOWN: u64 = 48;
const SYS_BIND: u64 = 49;
const SYS_LISTEN: u64 = 50;
const SYS_GETSOCKNAME: u64 = 51;
const SYS_GETPEERNAME: u64 = 52;
const SYS_SOCKETPAIR: u64 = 53;
const SYS_SETSOCKOPT: u64 = 54;
const SYS_GETSOCKOPT: u64 = 55;
const SYS_CLONE: u64 = 56;
const SYS_FORK: u64 = 57;
const SYS_VFORK: u64 = 58;
const SYS_EXECVE: u64 = 59;
const SYS_EXIT: u64 = 60;
const SYS_WAIT4: u64 = 61;
const SYS_KILL: u64 = 62;
const SYS_UNAME: u64 = 63;
const SYS_FCNTL: u64 = 72;
const SYS_FSYNC: u64 = 74;
const SYS_FDATASYNC: u64 = 75;
const SYS_FTRUNCATE: u64 = 77;
const SYS_GETCWD: u64 = 79;
const SYS_CHDIR: u64 = 80;
const SYS_FCHDIR: u64 = 81;
const SYS_RENAME: u64 = 82;
const SYS_MKDIR: u64 = 83;
const SYS_RMDIR: u64 = 84;
const SYS_UNLINK: u64 = 87;
const SYS_SYMLINK: u64 = 88;
const SYS_READLINK: u64 = 89;
const SYS_CHMOD: u64 = 90;
const SYS_FCHMOD: u64 = 91;
const SYS_UMASK: u64 = 95;
const SYS_GETTIMEOFDAY_OR_LEGACY_UPTIME: u64 = 96;
const SYS_GETRLIMIT: u64 = 97;
const SYS_GETRUSAGE: u64 = 98;
const SYS_SYSINFO: u64 = 99;
const SYS_TIMES: u64 = 100;
const SYS_GETUID: u64 = 102;
const SYS_GETGID: u64 = 104;
const SYS_GETEUID: u64 = 107;
const SYS_GETEGID: u64 = 108;
const SYS_SETPGID: u64 = 109;
const SYS_GETPPID: u64 = 110;
const SYS_GETPGRP: u64 = 111;
const SYS_SETSID: u64 = 112;
const SYS_GETPGID: u64 = 121;
const SYS_GETSID: u64 = 124;
const SYS_SIGALTSTACK: u64 = 131;
const SYS_STATFS: u64 = 137;
const SYS_FSTATFS: u64 = 138;
const SYS_ARCH_PRCTL: u64 = 158;
const SYS_SETRLIMIT: u64 = 160;
const SYS_GETTID: u64 = 186;
const SYS_TKILL: u64 = 200;
const SYS_FUTEX: u64 = 202;
const SYS_SCHED_GETAFFINITY: u64 = 204;
const SYS_EPOLL_CREATE: u64 = 213;
const SYS_GETDENTS64: u64 = 217;
const SYS_SET_TID_ADDRESS: u64 = 218;
const SYS_CLOCK_GETTIME: u64 = 228;
const SYS_CLOCK_GETRES: u64 = 229;
const SYS_CLOCK_NANOSLEEP: u64 = 230;
const SYS_EXIT_GROUP: u64 = 231;
const SYS_EPOLL_WAIT: u64 = 232;
const SYS_EPOLL_CTL: u64 = 233;
const SYS_TGKILL: u64 = 234;
const SYS_WAITID: u64 = 247;
const SYS_INOTIFY_INIT: u64 = 253;
const SYS_INOTIFY_ADD_WATCH: u64 = 254;
const SYS_INOTIFY_RM_WATCH: u64 = 255;
const SYS_OPENAT: u64 = 257;
const SYS_MKDIRAT: u64 = 258;
const SYS_NEWFSTATAT: u64 = 262;
const SYS_UNLINKAT: u64 = 263;
const SYS_RENAMEAT: u64 = 264;
const SYS_SYMLINKAT: u64 = 266;
const SYS_READLINKAT: u64 = 267;
const SYS_FCHMODAT: u64 = 268;
const SYS_FACCESSAT: u64 = 269;
const SYS_PSELECT6: u64 = 270;
const SYS_PPOLL: u64 = 271;
const SYS_SET_ROBUST_LIST: u64 = 273;
const SYS_GET_ROBUST_LIST: u64 = 274;
const SYS_UTIMENSAT: u64 = 280;
const SYS_EPOLL_PWAIT: u64 = 281;
const SYS_SIGNALFD: u64 = 282;
const SYS_TIMERFD_CREATE: u64 = 283;
const SYS_EVENTFD: u64 = 284;
const SYS_TIMERFD_SETTIME: u64 = 286;
const SYS_TIMERFD_GETTIME: u64 = 287;
const SYS_ACCEPT4: u64 = 288;
const SYS_SIGNALFD4: u64 = 289;
const SYS_EVENTFD2: u64 = 290;
const SYS_EPOLL_CREATE1: u64 = 291;
const SYS_DUP3: u64 = 292;
const SYS_PIPE2: u64 = 293;
const SYS_INOTIFY_INIT1: u64 = 294;
const SYS_PRLIMIT64: u64 = 302;
const SYS_SCHED_GETCPU: u64 = 309;
const SYS_RENAMEAT2: u64 = 316;
const SYS_GETRANDOM: u64 = 318;
const SYS_MEMFD_CREATE: u64 = 319;
const SYS_MEMBARRIER: u64 = 324;
const SYS_STATX: u64 = 332;
const SYS_RSEQ: u64 = 334;
const SYS_IO_URING_SETUP: u64 = 425;
const SYS_IO_URING_ENTER: u64 = 426;
const SYS_IO_URING_REGISTER: u64 = 427;
const SYS_FACCESSAT2: u64 = 439;
const SYS_WMOS_SPAWN: u64 = 450;
const SYS_WMOS_WIN_OPEN: u64 = 510;
const SYS_WMOS_WIN_PRESENT: u64 = 511;
const SYS_WMOS_WIN_POLL: u64 = 512;
const SYS_WMOS_WIN_CLOSE: u64 = 513;
const SYS_WMOS_CLIPBOARD: u64 = 514;
const SYS_WMOS_WIN_IME: u64 = 515;

const AF_UNIX: u64 = 1;
const AF_INET: u64 = 2;
const AF_NETLINK: u64 = 16;
const SOCK_STREAM: u64 = 1;
const SOCK_DGRAM: u64 = 2;
const SOCK_NONBLOCK: u64 = 0x800;
const NETLINK_ROUTE: u32 = 0;
const SOL_SOCKET: i32 = 1;
const IPPROTO_TCP: i32 = 6;
const SO_REUSEADDR: i32 = 2;
const SO_ERROR: i32 = 4;
const SO_RCVTIMEO: i32 = 20;
const SO_SNDTIMEO: i32 = 21;
const TCP_NODELAY: i32 = 1;
const SHUT_RD: i32 = 0;
const SHUT_WR: i32 = 1;
const SHUT_RDWR: i32 = 2;
const FIONBIO: u64 = 0x5421;
const SCM_RIGHTS: i32 = 1;
const MSG_CTRUNC: i32 = 0x08;

const POLLIN: u16 = 0x0001;
const POLLOUT: u16 = 0x0004;
const POLLERR: u16 = 0x0008;
const POLLHUP: u16 = 0x0010;
const POLLNVAL: u16 = 0x0020;
const STATX_BASIC_STATS: u32 = 0x0000_07FF;
const STATX_BTIME: u32 = 0x0000_0800;
const STATX__RESERVED: u32 = 0x8000_0000;
const MAX_FUTEX_WAIT_MS: u64 = 250;
const EPOLL_CTL_ADD: u64 = 1;
const EPOLL_CTL_DEL: u64 = 2;
const EPOLL_CTL_MOD: u64 = 3;
const CLONE_VM: u64 = 0x0000_0100;
const CLONE_VFORK: u64 = 0x0000_4000;
const CLONE_THREAD: u64 = 0x0001_0000;
const CLONE_SETTLS: u64 = 0x0008_0000;
const CLONE_PARENT_SETTID: u64 = 0x0010_0000;
const CLONE_CHILD_CLEARTID: u64 = 0x0020_0000;
const CLONE_CHILD_SETTID: u64 = 0x0100_0000;
const EDESTADDRREQ: i64 = -89;
const EMSGSIZE: i64 = -90;
const EPROTONOSUPPORT: i64 = -93;
const EOPNOTSUPP: i64 = -95;
const EAFNOSUPPORT: i64 = -97;
const EADDRINUSE: i64 = -98;
const EADDRNOTAVAIL: i64 = -99;
const EISCONN: i64 = -106;
const ENOTCONN: i64 = -107;
const ETIMEDOUT: i64 = -110;
const ECONNREFUSED: i64 = -111;
const EINPROGRESS: i64 = -115;
const ECANCELED: i64 = -125;

const ARCH_SET_FS: u64 = 0x1002;
const ARCH_GET_FS: u64 = 0x1003;

#[allow(dead_code)]
const PROT_READ: u64 = 0x1;
const PROT_WRITE: u64 = 0x2;
const PROT_EXEC: u64 = 0x4;
const MAP_SHARED: u64 = 0x01;
const MAP_FIXED: u64 = 0x10;
const MAP_ANONYMOUS: u64 = 0x20;

const EPERM: i64 = -1;
const ENOENT: i64 = -2;
const ESRCH: i64 = -3;
const ENOEXEC: i64 = -8;
const EBADF: i64 = -9;
const ECHILD: i64 = -10;
const EAGAIN: i64 = -11;
const ENOMEM: i64 = -12;
const EFAULT: i64 = -14;
const EEXIST: i64 = -17;
const ENOTDIR: i64 = -20;
const EISDIR: i64 = -21;
const EINVAL: i64 = -22;
const EMFILE: i64 = -24;
const ENOTTY: i64 = -25;
const EPIPE: i64 = -32;
const ERANGE: i64 = -34;
const ENOSYS: i64 = -38;
const ENOTEMPTY: i64 = -39;

const PAGE_SIZE: u64 = 4096;
const USER_ADDR_LIMIT: u64 = 0x0000_7FFF_FFFF_0000;
const USER_MMAP_BASE: u64 = 0x0000_2000_0000;
const USER_MAX_DYNAMIC_BYTES: u64 = 256 * 1024 * 1024;
const SYSCALL_STACK_SIZE: usize = 64 * 1024;
const MAX_NEST_DEPTH: usize = 8;
const MAX_PROCESS_THREADS: usize = 32;
const THREAD_COOP_YIELD_BUDGET: u32 = 8;
const MAX_USER_STDOUT_BYTES: usize = 1024 * 1024;
const MAX_OPEN_FDS: usize = 128;
const MAX_PIPE_BYTES: usize = 256 * 1024;
const MAX_WRITE_FILE_BYTES: usize = 64 * 1024 * 1024;
const MAX_MEMFD_BYTES: usize = 16 * 1024 * 1024;
const MAX_IO_URING_RINGS: usize = 8;
const MAX_EXEC_ARGS: usize = 128;
const MAX_EXEC_ENVS: usize = 128;
const MAX_EXEC_STR_LEN: usize = 2048;
const MAX_USER_PATH_LEN: usize = 512;

// fcntl commands & memfd flags/seals
const F_DUPFD: u64 = 0;
const F_GETFD: u64 = 1;
const F_SETFD: u64 = 2;
const F_GETFL: u64 = 3;
const F_SETFL: u64 = 4;
const F_DUPFD_CLOEXEC: u64 = 1030;
/// Linux `fcntl(2)` command to add seals to a `memfd`.
#[allow(dead_code)]
pub const F_ADD_SEALS: u64 = 1033;
/// Linux `fcntl(2)` command to query seals on a `memfd`.
#[allow(dead_code)]
pub const F_GET_SEALS: u64 = 1034;

/// `memfd_create` close-on-exec flag.
#[allow(dead_code)]
pub const MFD_CLOEXEC: u32 = 0x0001;
/// `memfd_create` allow-sealing flag.
#[allow(dead_code)]
pub const MFD_ALLOW_SEALING: u32 = 0x0002;

/// Prevent adding further seals.
#[allow(dead_code)]
pub const F_SEAL_SEAL: u32 = 0x0001;
/// Prevent shrinking via `ftruncate`.
#[allow(dead_code)]
pub const F_SEAL_SHRINK: u32 = 0x0002;
/// Prevent growing via `write` / `ftruncate`.
#[allow(dead_code)]
pub const F_SEAL_GROW: u32 = 0x0004;
/// Prevent modifying bytes via `write` / `pwrite64` / `MAP_SHARED` `PROT_WRITE`.
#[allow(dead_code)]
pub const F_SEAL_WRITE: u32 = 0x0008;
const F_SEAL_FUTURE_WRITE: u32 = 0x0010;
const ALL_VALID_SEALS: u32 =
    F_SEAL_SEAL | F_SEAL_SHRINK | F_SEAL_GROW | F_SEAL_WRITE | F_SEAL_FUTURE_WRITE;

// inotify event masks & init flags
#[allow(dead_code)]
pub const IN_ACCESS: u32 = 0x0000_0001;
#[allow(dead_code)]
pub const IN_MODIFY: u32 = 0x0000_0002;
#[allow(dead_code)]
pub const IN_ATTRIB: u32 = 0x0000_0004;
#[allow(dead_code)]
pub const IN_CLOSE_WRITE: u32 = 0x0000_0008;
#[allow(dead_code)]
pub const IN_CLOSE_NOWRITE: u32 = 0x0000_0010;
#[allow(dead_code)]
pub const IN_OPEN: u32 = 0x0000_0020;
#[allow(dead_code)]
pub const IN_MOVED_FROM: u32 = 0x0000_0040;
#[allow(dead_code)]
pub const IN_MOVED_TO: u32 = 0x0000_0080;
#[allow(dead_code)]
pub const IN_CREATE: u32 = 0x0000_0100;
#[allow(dead_code)]
pub const IN_DELETE: u32 = 0x0000_0200;
#[allow(dead_code)]
pub const IN_DELETE_SELF: u32 = 0x0000_0400;
#[allow(dead_code)]
pub const IN_MOVE_SELF: u32 = 0x0000_0800;
#[allow(dead_code)]
pub const IN_Q_OVERFLOW: u32 = 0x0000_4000;
#[allow(dead_code)]
pub const IN_MASK_ADD: u32 = 0x2000_0000;
#[allow(dead_code)]
pub const IN_ISDIR: u32 = 0x4000_0000;
#[allow(dead_code)]
pub const IN_NONBLOCK: u32 = 0x0000_0800;
#[allow(dead_code)]
pub const IN_CLOEXEC: u32 = 0x0008_0000;

// eventfd2 / signalfd4 / timerfd flags
#[allow(dead_code)]
pub const EFD_SEMAPHORE: u32 = 0x0000_0001;
#[allow(dead_code)]
pub const EFD_NONBLOCK: u32 = 0x0000_0800;
#[allow(dead_code)]
pub const EFD_CLOEXEC: u32 = 0x0008_0000;
#[allow(dead_code)]
pub const SFD_NONBLOCK: u32 = 0x0000_0800;
#[allow(dead_code)]
pub const SFD_CLOEXEC: u32 = 0x0008_0000;
#[allow(dead_code)]
pub const TFD_NONBLOCK: u32 = 0x0000_0800;
#[allow(dead_code)]
pub const TFD_CLOEXEC: u32 = 0x0008_0000;
#[allow(dead_code)]
pub const TFD_TIMER_ABSTIME: u32 = 0x0000_0001;
#[allow(dead_code)]
pub const TFD_TIMER_CANCEL_ON_SET: u32 = 0x0000_0002;

// io_uring opcodes, mmap offsets, setup/enter/register constants
#[allow(dead_code)]
pub const IORING_OP_NOP: u8 = 0;
#[allow(dead_code)]
pub const IORING_OP_READV: u8 = 1;
#[allow(dead_code)]
pub const IORING_OP_WRITEV: u8 = 2;
#[allow(dead_code)]
pub const IORING_OP_FSYNC: u8 = 3;
#[allow(dead_code)]
pub const IORING_OP_READ_FIXED: u8 = 4;
#[allow(dead_code)]
pub const IORING_OP_WRITE_FIXED: u8 = 5;
#[allow(dead_code)]
pub const IORING_OP_POLL_ADD: u8 = 6;
#[allow(dead_code)]
pub const IORING_OP_CLOSE: u8 = 19;
#[allow(dead_code)]
pub const IORING_OP_READ: u8 = 22;
#[allow(dead_code)]
pub const IORING_OP_WRITE: u8 = 23;

#[allow(dead_code)]
pub const IOSQE_FIXED_FILE: u8 = 1 << 0;
#[allow(dead_code)]
pub const IOSQE_IO_LINK: u8 = 1 << 2;

#[allow(dead_code)]
pub const IORING_SETUP_CQSIZE: u32 = 1 << 3;
#[allow(dead_code)]
pub const IORING_SETUP_CLAMP: u32 = 1 << 4;
#[allow(dead_code)]
pub const IORING_FEAT_SINGLE_MMAP: u32 = 1 << 0;
#[allow(dead_code)]
pub const IORING_FEAT_NODROP: u32 = 1 << 1;
#[allow(dead_code)]
pub const IORING_FEAT_SUBMIT_STABLE: u32 = 1 << 2;
#[allow(dead_code)]
pub const IORING_FEAT_RW_CUR_POS: u32 = 1 << 3;
#[allow(dead_code)]
pub const IORING_FEAT_FAST_POLL: u32 = 1 << 5;

#[allow(dead_code)]
pub const IORING_ENTER_GETEVENTS: u32 = 1 << 0;

#[allow(dead_code)]
pub const IORING_OFF_SQ_RING: u64 = 0;
#[allow(dead_code)]
pub const IORING_OFF_CQ_RING: u64 = 0x0800_0000;
#[allow(dead_code)]
pub const IORING_OFF_SQES: u64 = 0x1000_0000;

#[allow(dead_code)]
pub const IORING_REGISTER_BUFFERS: u32 = 0;
#[allow(dead_code)]
pub const IORING_UNREGISTER_BUFFERS: u32 = 1;
#[allow(dead_code)]
pub const IORING_REGISTER_FILES: u32 = 2;
#[allow(dead_code)]
pub const IORING_UNREGISTER_FILES: u32 = 3;
#[allow(dead_code)]
pub const IORING_REGISTER_FILES_UPDATE: u32 = 6;

/// Linux `struct io_sqring_offsets` (40 bytes).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct IoSqringOffsets {
    pub head: u32,
    pub tail: u32,
    pub ring_mask: u32,
    pub ring_entries: u32,
    pub flags: u32,
    pub dropped: u32,
    pub array: u32,
    pub resv1: u32,
    pub user_addr: u64,
}

/// Linux `struct io_cqring_offsets` (40 bytes).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct IoCqringOffsets {
    pub head: u32,
    pub tail: u32,
    pub ring_mask: u32,
    pub ring_entries: u32,
    pub overflow: u32,
    pub cqes: u32,
    pub flags: u32,
    pub resv1: u32,
    pub user_addr: u64,
}

/// Linux `struct io_uring_params` (120 bytes).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct IoUringParams {
    pub sq_entries: u32,
    pub cq_entries: u32,
    pub flags: u32,
    pub sq_thread_cpu: u32,
    pub sq_thread_idle: u32,
    pub features: u32,
    pub wq_fd: u32,
    pub resv: [u32; 3],
    pub sq_off: IoSqringOffsets,
    pub cq_off: IoCqringOffsets,
}

/// Linux `struct io_uring_sqe` (64 bytes).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct IoUringSqe {
    pub opcode: u8,
    pub flags: u8,
    pub ioprio: u16,
    pub fd: i32,
    pub off: u64,
    pub addr: u64,
    pub len: u32,
    pub rw_flags: u32,
    pub user_data: u64,
    pub buf_index: u16,
    pub personality: u16,
    pub splice_fd_in: i32,
    pub pad2: [u64; 2],
}

/// Linux `struct io_uring_cqe` (16 bytes).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct IoUringCqe {
    pub user_data: u64,
    pub res: i32,
    pub flags: u32,
}

/// Linux `struct signalfd_siginfo` (128 bytes).
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SignalfdSiginfo {
    pub ssi_signo: u32,
    pub ssi_errno: i32,
    pub ssi_code: i32,
    pub ssi_pid: u32,
    pub ssi_uid: u32,
    pub ssi_fd: i32,
    pub ssi_tid: u32,
    pub ssi_band: u32,
    pub ssi_overrun: u32,
    pub ssi_trapno: u32,
    pub ssi_status: i32,
    pub ssi_int: i32,
    pub ssi_ptr: u64,
    pub ssi_utime: u64,
    pub ssi_stime: u64,
    pub ssi_addr: u64,
    pub ssi_addr_lsb: u16,
    pub pad2: u16,
    pub ssi_syscall: i32,
    pub ssi_call_addr: u64,
    pub ssi_arch: u32,
    pub pad: [u8; 28],
}

impl SignalfdSiginfo {
    pub const fn zeroed() -> Self {
        Self {
            ssi_signo: 0,
            ssi_errno: 0,
            ssi_code: 0,
            ssi_pid: 0,
            ssi_uid: 0,
            ssi_fd: 0,
            ssi_tid: 0,
            ssi_band: 0,
            ssi_overrun: 0,
            ssi_trapno: 0,
            ssi_status: 0,
            ssi_int: 0,
            ssi_ptr: 0,
            ssi_utime: 0,
            ssi_stime: 0,
            ssi_addr: 0,
            ssi_addr_lsb: 0,
            pad2: 0,
            ssi_syscall: 0,
            ssi_call_addr: 0,
            ssi_arch: 0,
            pad: [0u8; 28],
        }
    }
}

/// Linux `struct timespec` (16 bytes on x86_64).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LinuxTimespec {
    pub tv_sec: i64,
    pub tv_nsec: i64,
}

/// Linux `struct itimerspec` (32 bytes on x86_64).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LinuxItimerspec {
    pub it_interval: LinuxTimespec,
    pub it_value: LinuxTimespec,
}

/// Linux x86_64 `struct msghdr` (56 bytes).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LinuxMsgHdr {
    pub msg_name: u64,
    pub msg_namelen: u32,
    pub pad0: u32,
    pub msg_iov: u64,
    pub msg_iovlen: u64,
    pub msg_control: u64,
    pub msg_controllen: u64,
    pub msg_flags: i32,
    pub pad1: i32,
}

/// Linux x86_64 `struct cmsghdr` header (16 bytes).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LinuxCmsgHdr {
    pub cmsg_len: u64,
    pub cmsg_level: i32,
    pub cmsg_type: i32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LinuxStatxTimestamp {
    pub tv_sec: i64,
    pub tv_nsec: u32,
    pub reserved: i32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LinuxStatx {
    pub stx_mask: u32,
    pub stx_blksize: u32,
    pub stx_attributes: u64,
    pub stx_nlink: u32,
    pub stx_uid: u32,
    pub stx_gid: u32,
    pub stx_mode: u16,
    pub __spare0: u16,
    pub stx_ino: u64,
    pub stx_size: u64,
    pub stx_blocks: u64,
    pub stx_attributes_mask: u64,
    pub stx_atime: LinuxStatxTimestamp,
    pub stx_btime: LinuxStatxTimestamp,
    pub stx_ctime: LinuxStatxTimestamp,
    pub stx_mtime: LinuxStatxTimestamp,
    pub stx_rdev_major: u32,
    pub stx_rdev_minor: u32,
    pub stx_dev_major: u32,
    pub stx_dev_minor: u32,
    pub stx_mnt_id: u64,
    pub stx_dio_mem_align: u32,
    pub stx_dio_offset_align: u32,
    pub __spare3: [u64; 12],
}

const _: () = assert!(size_of::<IoSqringOffsets>() == 40);
const _: () = assert!(size_of::<IoCqringOffsets>() == 40);
const _: () = assert!(size_of::<IoUringParams>() == 120);
const _: () = assert!(size_of::<IoUringSqe>() == 64);
const _: () = assert!(size_of::<IoUringCqe>() == 16);
const _: () = assert!(size_of::<SignalfdSiginfo>() == 128);
const _: () = assert!(size_of::<LinuxTimespec>() == 16);
const _: () = assert!(size_of::<LinuxItimerspec>() == 32);
const _: () = assert!(size_of::<LinuxMsgHdr>() == 56);
const _: () = assert!(size_of::<LinuxCmsgHdr>() == 16);
const _: () = assert!(size_of::<LinuxStatxTimestamp>() == 16);
const _: () = assert!(size_of::<LinuxStatx>() == 256);
const O_WRONLY: u64 = 0x1;
const O_RDWR: u64 = 0x2;
const O_CREAT: u64 = 0x40;
const O_EXCL: u64 = 0x80;
const O_TRUNC: u64 = 0x200;
const O_APPEND: u64 = 0x400;
const O_NONBLOCK: u64 = 0x800;
const O_DIRECTORY: u64 = 0x10000;
const O_CLOEXEC: u64 = 0x80000;
const SOCK_CLOEXEC: u64 = 0x80000;
const AT_FDCWD: i32 = -100;
const AT_SYMLINK_NOFOLLOW: u64 = 0x100;
const AT_REMOVEDIR: u64 = 0x200;
const AT_EMPTY_PATH: u64 = 0x1000;
const RENAME_NOREPLACE: u64 = 1;
const EACCES: i64 = -13;

/// Per-execution Ring-3 syscall quota and write policy.
#[derive(Clone, Copy, Debug)]
pub struct SandboxPolicy {
    pub max_syscalls: u64,
    pub allow_write: bool,
}

impl SandboxPolicy {
    /// Returns an unrestricted policy matching standard Ring-3 ELF execution.
    pub const fn default_unrestricted() -> Self {
        Self {
            max_syscalls: u64::MAX,
            allow_write: true,
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct SyscallRegs {
    pub rax: u64,
    pub rdi: u64,
    pub rdx: u64,
    pub rsi: u64,
    pub r8: u64,
    pub r9: u64,
    pub r10: u64,
    pub r15: u64,
    pub r14: u64,
    pub r13: u64,
    pub r12: u64,
    pub rbx: u64,
    pub rbp: u64,
    pub r11: u64,
    pub rcx: u64,
    pub user_rsp: u64,
}

impl SyscallRegs {
    const fn zeroed() -> Self {
        Self {
            rax: 0,
            rdi: 0,
            rdx: 0,
            rsi: 0,
            r8: 0,
            r9: 0,
            r10: 0,
            r15: 0,
            r14: 0,
            r13: 0,
            r12: 0,
            rbx: 0,
            rbp: 0,
            r11: 0x202,
            rcx: 0,
            user_rsp: 0,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum UserThreadState {
    Runnable,
    BlockedFutex(u64),
    BlockedFutexTimed(u64, u64),
    Exited,
}

impl UserThreadState {
    #[inline]
    fn is_blocked_on_futex(self, uaddr: u64) -> bool {
        matches!(
            self,
            UserThreadState::BlockedFutex(a) | UserThreadState::BlockedFutexTimed(a, _)
                if a == uaddr
        )
    }
}

struct UserThreadSlot {
    tid: u32,
    state: UserThreadState,
    regs: SyscallRegs,
    fs_base: u64,
    fxsave: Box<crate::arch::cpu::Ring3FxSaveArea>,
    clear_child_tid: u64,
}

impl UserThreadSlot {
    fn new_main(tid: u32, fs_base: u64) -> Self {
        Self {
            tid,
            state: UserThreadState::Runnable,
            regs: SyscallRegs::zeroed(),
            fs_base,
            fxsave: Box::new(crate::arch::cpu::Ring3FxSaveArea::default_user_state()),
            clear_child_tid: 0,
        }
    }
}

#[repr(C, align(16))]
struct SyscallStack([u8; SYSCALL_STACK_SIZE]);

struct SyncCell<T>(UnsafeCell<T>);
unsafe impl<T> Sync for SyncCell<T> {}

static SYSCALL_STACKS: [SyncCell<SyscallStack>; MAX_NEST_DEPTH] =
    [const { SyncCell(UnsafeCell::new(SyscallStack([0; SYSCALL_STACK_SIZE]))) }; MAX_NEST_DEPTH];
static NEST_DEPTH: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(0);

static USER_RUNTIME: SyncCell<Option<UserRuntime>> = SyncCell(UnsafeCell::new(None));
static USER_RUNTIME_PTR: AtomicUsize = AtomicUsize::new(0);
static ACTIVE_POLICY: SyncCell<SandboxPolicy> =
    SyncCell(UnsafeCell::new(SandboxPolicy::default_unrestricted()));
static SYSCALL_COUNT: AtomicU64 = AtomicU64::new(0);
static TOTAL_DEMAND_FAULTS: AtomicU64 = AtomicU64::new(0);
static TOTAL_FILE_MMAPS: AtomicU64 = AtomicU64::new(0);

/// Returns cumulative `(demand_page_faults_resolved, file_backed_mmaps)` across Ring-3 processes.
pub fn vm_stats() -> (u64, u64) {
    (
        TOTAL_DEMAND_FAULTS.load(Ordering::Acquire),
        TOTAL_FILE_MMAPS.load(Ordering::Acquire),
    )
}

#[derive(Clone, Copy)]
pub(crate) struct UserVma {
    pub start: u64,
    pub end: u64,
    pub writable: bool,
    pub executable: bool,
}

#[derive(Clone)]
enum OpenFileKind {
    Buffer(Arc<Vec<u8>>),
    WriteFile(Arc<WriteFileLock>),
    Dir { entries: Arc<Vec<(String, u8)>> },
    DevNull,
    DevRandom,
    DevZero,
    PipeRead(Arc<PipeLock>),
    PipeWrite(Arc<PipeLock>),
    UnixSocket(usize),
    InetSocket(Arc<InetSocketLock>),
    NetlinkSocket(usize),
    Epoll(usize),
    Memfd(usize),
    Inotify(u32),
    EventFd(usize),
    SignalFd(usize),
    TimerFd(usize),
    IoUring(usize),
    StdinDup,
    StdoutDup,
}

#[derive(Clone)]
struct OpenFile {
    kind: OpenFileKind,
    pos: usize,
    fd_flags: u32,
    fl_flags: u32,
    path: Option<String>,
}

impl OpenFile {
    fn new(kind: OpenFileKind, pos: usize) -> Self {
        Self {
            kind,
            pos,
            fd_flags: 0,
            fl_flags: 0,
            path: None,
        }
    }

    fn with_meta(
        kind: OpenFileKind,
        pos: usize,
        fd_flags: u32,
        fl_flags: u32,
        path: Option<String>,
    ) -> Self {
        Self {
            kind,
            pos,
            fd_flags,
            fl_flags,
            path,
        }
    }
}

struct PipeChannel {
    buf: Vec<u8>,
    read_pos: usize,
    readers: usize,
    writers: usize,
}

struct PipeLock {
    locked: AtomicBool,
    inner: UnsafeCell<PipeChannel>,
}

unsafe impl Sync for PipeLock {}
unsafe impl Send for PipeLock {}

impl PipeLock {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            locked: AtomicBool::new(false),
            inner: UnsafeCell::new(PipeChannel {
                buf: Vec::new(),
                read_pos: 0,
                readers: 1,
                writers: 1,
            }),
        })
    }

    fn with_lock<R>(&self, f: impl FnOnce(&mut PipeChannel) -> R) -> R {
        let rflags: u64;
        unsafe {
            asm!("pushfq", "pop {}", out(reg) rflags, options(nomem, preserves_flags));
        }
        let saved_if = (rflags & 0x200) != 0;
        cpu::cli();
        while self
            .locked
            .compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            core::hint::spin_loop();
        }
        let res = unsafe { f(&mut *self.inner.get()) };
        self.locked.store(false, Ordering::Release);
        if saved_if {
            cpu::sti();
        }
        res
    }
}

struct SharedWriteFile {
    path: String,
    buf: Vec<u8>,
    pos: usize,
    append: bool,
    dirty: bool,
    refs: usize,
}

struct WriteFileLock {
    locked: AtomicBool,
    inner: UnsafeCell<SharedWriteFile>,
}

unsafe impl Sync for WriteFileLock {}
unsafe impl Send for WriteFileLock {}

impl WriteFileLock {
    fn new(path: String, buf: Vec<u8>, pos: usize, append: bool) -> Arc<Self> {
        Arc::new(Self {
            locked: AtomicBool::new(false),
            inner: UnsafeCell::new(SharedWriteFile {
                path,
                buf,
                pos,
                append,
                dirty: false,
                refs: 1,
            }),
        })
    }

    fn with_lock<R>(&self, f: impl FnOnce(&mut SharedWriteFile) -> R) -> R {
        let rflags: u64;
        unsafe {
            asm!("pushfq", "pop {}", out(reg) rflags, options(nomem, preserves_flags));
        }
        let saved_if = (rflags & 0x200) != 0;
        cpu::cli();
        while self
            .locked
            .compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            core::hint::spin_loop();
        }
        let res = unsafe { f(&mut *self.inner.get()) };
        self.locked.store(false, Ordering::Release);
        if saved_if {
            cpu::sti();
        }
        res
    }
}

struct UnixSocket {
    bound_path: Option<String>,
    listening: bool,
    pending: Vec<usize>,
    peer: Option<usize>,
    rx_buf: Vec<u8>,
    rx_pos: usize,
    scm_queue: VecDeque<Vec<OpenFile>>,
    closed: bool,
}

// ---- AF_INET (TCP/UDP) loopback & net::sock bridged Berkeley sockets ----

const INET_RING_CAP: usize = 64 * 1024;
const INET_MAX_DGRAMS: usize = 64;
const INET_MAX_BACKLOG: usize = 16;
const INET_EPHEMERAL_MIN: u16 = 49152;
const INET_EPHEMERAL_MAX: u16 = 60999;

struct ByteRingInner {
    buf: VecDeque<u8>,
    write_closed: bool,
}

struct ByteRingLock {
    locked: AtomicBool,
    inner: UnsafeCell<ByteRingInner>,
}

unsafe impl Sync for ByteRingLock {}
unsafe impl Send for ByteRingLock {}

impl ByteRingLock {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            locked: AtomicBool::new(false),
            inner: UnsafeCell::new(ByteRingInner {
                buf: VecDeque::new(),
                write_closed: false,
            }),
        })
    }

    fn with_lock<R>(&self, f: impl FnOnce(&mut ByteRingInner) -> R) -> R {
        let rflags: u64;
        unsafe {
            asm!("pushfq", "pop {}", out(reg) rflags, options(nomem, preserves_flags));
        }
        let saved_if = (rflags & 0x200) != 0;
        cpu::cli();
        while self
            .locked
            .compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            core::hint::spin_loop();
        }
        let res = unsafe { f(&mut *self.inner.get()) };
        self.locked.store(false, Ordering::Release);
        if saved_if {
            cpu::sti();
        }
        res
    }
}

struct DgramQueueLock {
    locked: AtomicBool,
    inner: UnsafeCell<VecDeque<(Vec<u8>, [u8; 4], u16)>>,
}

unsafe impl Sync for DgramQueueLock {}
unsafe impl Send for DgramQueueLock {}

impl DgramQueueLock {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            locked: AtomicBool::new(false),
            inner: UnsafeCell::new(VecDeque::new()),
        })
    }

    fn with_lock<R>(&self, f: impl FnOnce(&mut VecDeque<(Vec<u8>, [u8; 4], u16)>) -> R) -> R {
        let rflags: u64;
        unsafe {
            asm!("pushfq", "pop {}", out(reg) rflags, options(nomem, preserves_flags));
        }
        let saved_if = (rflags & 0x200) != 0;
        cpu::cli();
        while self
            .locked
            .compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            core::hint::spin_loop();
        }
        let res = unsafe { f(&mut *self.inner.get()) };
        self.locked.store(false, Ordering::Release);
        if saved_if {
            cpu::sti();
        }
        res
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum InetSockState {
    Init,
    Bound,
    Listening,
    Established,
    Closed,
}

struct InetSocketInner {
    sock_id: u64,
    sock_type: u16,
    nonblock: bool,
    reuse_addr: bool,
    tcp_nodelay: bool,
    rcv_timeo_ms: u64,
    snd_timeo_ms: u64,
    state: InetSockState,
    local_ip: [u8; 4],
    local_port: u16,
    remote_ip: [u8; 4],
    remote_port: u16,
    shut_rd: bool,
    shut_wr: bool,
    backlog_cap: usize,
    pending_accept: VecDeque<Arc<InetSocketLock>>,
    rx: Option<Arc<ByteRingLock>>,
    tx: Option<Arc<ByteRingLock>>,
    udp_rx: Option<Arc<DgramQueueLock>>,
    bridge_id: Option<usize>,
    refs: usize,
}

struct InetSocketLock {
    locked: AtomicBool,
    inner: UnsafeCell<InetSocketInner>,
}

unsafe impl Sync for InetSocketLock {}
unsafe impl Send for InetSocketLock {}

impl InetSocketLock {
    fn new(sock_id: u64, sock_type: u16, nonblock: bool) -> Arc<Self> {
        let udp_rx = if sock_type == SOCK_DGRAM as u16 {
            Some(DgramQueueLock::new())
        } else {
            None
        };
        Arc::new(Self {
            locked: AtomicBool::new(false),
            inner: UnsafeCell::new(InetSocketInner {
                sock_id,
                sock_type,
                nonblock,
                reuse_addr: false,
                tcp_nodelay: false,
                rcv_timeo_ms: 0,
                snd_timeo_ms: 0,
                state: InetSockState::Init,
                local_ip: [0; 4],
                local_port: 0,
                remote_ip: [0; 4],
                remote_port: 0,
                shut_rd: false,
                shut_wr: false,
                backlog_cap: INET_MAX_BACKLOG,
                pending_accept: VecDeque::new(),
                rx: None,
                tx: None,
                udp_rx,
                bridge_id: None,
                refs: 1,
            }),
        })
    }

    fn with_lock<R>(&self, f: impl FnOnce(&mut InetSocketInner) -> R) -> R {
        let rflags: u64;
        unsafe {
            asm!("pushfq", "pop {}", out(reg) rflags, options(nomem, preserves_flags));
        }
        let saved_if = (rflags & 0x200) != 0;
        cpu::cli();
        while self
            .locked
            .compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            core::hint::spin_loop();
        }
        let res = unsafe { f(&mut *self.inner.get()) };
        self.locked.store(false, Ordering::Release);
        if saved_if {
            cpu::sti();
        }
        res
    }

    fn inc_ref(&self) {
        self.with_lock(|s| {
            s.refs = s.refs.saturating_add(1);
        });
    }
}

struct InetRegistryInner {
    next_id: u64,
    next_ephemeral: u16,
    tcp_listeners: Vec<(u64, [u8; 4], u16, Arc<InetSocketLock>)>,
    udp_bindings: Vec<(u64, [u8; 4], u16, Arc<DgramQueueLock>)>,
}

struct InetRegistryLock {
    locked: AtomicBool,
    inner: UnsafeCell<InetRegistryInner>,
}

unsafe impl Sync for InetRegistryLock {}

static INET_REGISTRY: InetRegistryLock = InetRegistryLock {
    locked: AtomicBool::new(false),
    inner: UnsafeCell::new(InetRegistryInner {
        next_id: 1,
        next_ephemeral: INET_EPHEMERAL_MIN,
        tcp_listeners: Vec::new(),
        udp_bindings: Vec::new(),
    }),
};

fn with_inet_registry<R>(f: impl FnOnce(&mut InetRegistryInner) -> R) -> R {
    let rflags: u64;
    unsafe {
        asm!("pushfq", "pop {}", out(reg) rflags, options(nomem, preserves_flags));
    }
    let saved_if = (rflags & 0x200) != 0;
    cpu::cli();
    while INET_REGISTRY
        .locked
        .compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed)
        .is_err()
    {
        core::hint::spin_loop();
    }
    let res = unsafe { f(&mut *INET_REGISTRY.inner.get()) };
    INET_REGISTRY.locked.store(false, Ordering::Release);
    if saved_if {
        cpu::sti();
    }
    res
}

fn inet_alloc_id() -> u64 {
    with_inet_registry(|reg| {
        let id = reg.next_id;
        reg.next_id = reg.next_id.saturating_add(1).max(1);
        id
    })
}

fn inet_is_loopback_or_any(ip: [u8; 4]) -> bool {
    ip[0] == 127 || ip == [0; 4]
}

fn inet_ip_matches(bound_ip: [u8; 4], dst_ip: [u8; 4]) -> bool {
    bound_ip == dst_ip
        || bound_ip == [0; 4]
        || (dst_ip == [0; 4] && bound_ip[0] == 127)
}

fn inet_port_in_use(reg: &InetRegistryInner, sock_type: u16, ip: [u8; 4], port: u16) -> bool {
    if sock_type == SOCK_STREAM as u16 {
        reg.tcp_listeners
            .iter()
            .any(|(_, bip, bp, _)| *bp == port && (inet_ip_matches(*bip, ip) || inet_ip_matches(ip, *bip)))
    } else {
        reg.udp_bindings
            .iter()
            .any(|(_, bip, bp, _)| *bp == port && (inet_ip_matches(*bip, ip) || inet_ip_matches(ip, *bip)))
    }
}

fn inet_alloc_ephemeral_port(reg: &mut InetRegistryInner, sock_type: u16, ip: [u8; 4]) -> Result<u16, i64> {
    let span = (INET_EPHEMERAL_MAX - INET_EPHEMERAL_MIN) as usize + 1;
    for _ in 0..span {
        let p = reg.next_ephemeral;
        reg.next_ephemeral = if p >= INET_EPHEMERAL_MAX {
            INET_EPHEMERAL_MIN
        } else {
            p + 1
        };
        if !inet_port_in_use(reg, sock_type, ip, p) {
            return Ok(p);
        }
    }
    Err(EADDRINUSE)
}

fn inet_unregister_sock(sock_id: u64) {
    with_inet_registry(|reg| {
        reg.tcp_listeners.retain(|(id, _, _, _)| *id != sock_id);
        reg.udp_bindings.retain(|(id, _, _, _)| *id != sock_id);
    });
}

fn inet_parse_sockaddr_in(addr_ptr: u64, addrlen: u64) -> Option<([u8; 4], u16)> {
    if addr_ptr == 0 || addrlen < 16 || addrlen > 128 || !verify_user_range(addr_ptr, 16, 128) {
        return None;
    }
    let mut raw = [0u8; 16];
    unsafe {
        copy_nonoverlapping(addr_ptr as *const u8, raw.as_mut_ptr(), 16);
    }
    let family = u16::from_le_bytes([raw[0], raw[1]]);
    if family as u64 != AF_INET {
        return None;
    }
    let port = u16::from_be_bytes([raw[2], raw[3]]);
    let ip = [raw[4], raw[5], raw[6], raw[7]];
    Some((ip, port))
}

fn inet_write_sockaddr_in(addr_ptr: u64, addrlen_ptr: u64, ip: [u8; 4], port: u16) -> Result<(), i64> {
    if addrlen_ptr == 0 || !verify_user_write_range(addrlen_ptr, 4, 4) {
        return Err(EFAULT);
    }
    let cap = unsafe { core::ptr::read_unaligned(addrlen_ptr as *const u32) };
    let write_len = (cap as u64).min(16);
    if write_len > 0 {
        if addr_ptr == 0 || !verify_user_write_range(addr_ptr, write_len, 128) {
            return Err(EFAULT);
        }
        let mut raw = [0u8; 16];
        raw[0..2].copy_from_slice(&(AF_INET as u16).to_le_bytes());
        raw[2..4].copy_from_slice(&port.to_be_bytes());
        raw[4..8].copy_from_slice(&ip);
        unsafe {
            copy_nonoverlapping(raw.as_ptr(), addr_ptr as *mut u8, write_len as usize);
        }
    }
    unsafe {
        core::ptr::write_unaligned(addrlen_ptr as *mut u32, 16u32);
    }
    Ok(())
}

fn inet_socket_poll_mask(sock: &InetSocketLock) -> u16 {
    let (sock_type, state, shut_rd, shut_wr, has_pending, rx_opt, tx_opt, udp_rx_opt, bridge_id) =
        sock.with_lock(|s| {
            (
                s.sock_type,
                s.state,
                s.shut_rd,
                s.shut_wr,
                !s.pending_accept.is_empty(),
                s.rx.clone(),
                s.tx.clone(),
                s.udp_rx.clone(),
                s.bridge_id,
            )
        });
    if let Some(bid) = bridge_id {
        return crate::net::sock::poll_events(bid) as u16;
    }
    match state {
        InetSockState::Closed => POLLHUP,
        InetSockState::Listening => {
            if has_pending { POLLIN } else { 0 }
        }
        InetSockState::Init | InetSockState::Bound | InetSockState::Established => {
            let mut m = 0u16;
            if sock_type == SOCK_DGRAM as u16 {
                let has_dgram = udp_rx_opt
                    .as_ref()
                    .map_or(false, |q| q.with_lock(|dq| !dq.is_empty()));
                if has_dgram || shut_rd {
                    m |= POLLIN;
                }
                if !shut_wr {
                    m |= POLLOUT;
                }
                return m;
            }
            if state == InetSockState::Established {
                let (rx_nonempty, peer_wr_closed) = rx_opt
                    .as_ref()
                    .map_or((false, false), |r| r.with_lock(|ri| (!ri.buf.is_empty(), ri.write_closed)));
                if rx_nonempty || peer_wr_closed || shut_rd {
                    m |= POLLIN;
                }
                let (tx_avail, tx_closed) = tx_opt
                    .as_ref()
                    .map_or((false, true), |t| t.with_lock(|ti| (ti.buf.len() < INET_RING_CAP, ti.write_closed)));
                if tx_avail && !tx_closed && !shut_wr {
                    m |= POLLOUT;
                }
                if peer_wr_closed && (tx_closed || shut_wr) {
                    m |= POLLHUP;
                }
            } else if !shut_wr {
                m |= POLLOUT;
            }
            m
        }
    }
}

fn inet_socket_is_nonblock(rt: &UserRuntime, fd: u64) -> bool {
    let Some(f) = get_open_file(rt, fd) else {
        return false;
    };
    if (f.fl_flags & (O_NONBLOCK as u32)) != 0 {
        return true;
    }
    match &f.kind {
        OpenFileKind::InetSocket(s) => s.with_lock(|inner| inner.nonblock),
        _ => false,
    }
}

fn inet_is_fd_inet(rt: &UserRuntime, fd: u64) -> bool {
    matches!(
        get_open_file(rt, fd),
        Some(OpenFile { kind: OpenFileKind::InetSocket(_), .. })
    )
}

fn inet_send_bytes(
    rt: &mut UserRuntime,
    sock: &Arc<InetSocketLock>,
    slice: &[u8],
    dst_opt: Option<([u8; 4], u16)>,
) -> i64 {
    let (sock_id, sock_type, state, shut_wr, local_ip, mut local_port, remote_ip, remote_port, tx_opt, udp_rx_opt, bridge_id) =
        sock.with_lock(|s| {
            (
                s.sock_id,
                s.sock_type,
                s.state,
                s.shut_wr,
                s.local_ip,
                s.local_port,
                s.remote_ip,
                s.remote_port,
                s.tx.clone(),
                s.udp_rx.clone(),
                s.bridge_id,
            )
        });
    if state == InetSockState::Closed {
        return EBADF;
    }
    if shut_wr {
        return EPIPE;
    }
    if slice.is_empty() {
        return 0;
    }
    if let Some(bid) = bridge_id {
        let (dip, dport) = dst_opt.unwrap_or((remote_ip, remote_port));
        return match crate::net::sock::sendto_nb(bid, slice, dip, dport) {
            Ok(n) => {
                rt.inet_wait_yields = 0;
                n as i64
            }
            Err(e) => e,
        };
    }

    if sock_type == SOCK_DGRAM as u16 {
        let (dst_ip, dst_port) = match dst_opt {
            Some((ip, port)) if port != 0 => (ip, port),
            _ if remote_port != 0 => (remote_ip, remote_port),
            _ => return EDESTADDRREQ,
        };
        if slice.len() > 65507 {
            return EMSGSIZE;
        }
        if !inet_is_loopback_or_any(dst_ip) {
            let bid = match crate::net::sock::create(crate::net::sock::SOCK_DGRAM, true) {
                Ok(id) => id,
                Err(e) => return e,
            };
            sock.with_lock(|s| {
                if s.bridge_id.is_none() {
                    s.bridge_id = Some(bid);
                }
            });
            return match crate::net::sock::sendto_nb(bid, slice, dst_ip, dst_port) {
                Ok(n) => {
                    rt.inet_wait_yields = 0;
                    n as i64
                }
                Err(e) => e,
            };
        }
        if local_port == 0 {
            let assigned = with_inet_registry(|reg| {
                let p = inet_alloc_ephemeral_port(reg, SOCK_DGRAM as u16, local_ip)?;
                if let Some(q) = udp_rx_opt.clone() {
                    reg.udp_bindings.push((sock_id, local_ip, p, q));
                }
                Ok(p)
            });
            match assigned {
                Ok(p) => {
                    local_port = p;
                    sock.with_lock(|s| {
                        s.local_port = p;
                        if s.state == InetSockState::Init {
                            s.state = InetSockState::Bound;
                        }
                    });
                }
                Err(e) => return e,
            }
        }
        let eff_src_ip = if local_ip == [0; 4] {
            [127, 0, 0, 1]
        } else {
            local_ip
        };
        let target_q = with_inet_registry(|reg| {
            reg.udp_bindings
                .iter()
                .find(|(_, bip, bp, _)| *bp == dst_port && inet_ip_matches(*bip, dst_ip))
                .map(|(_, _, _, q)| Arc::clone(q))
        });
        if let Some(q) = target_q {
            let res = q.with_lock(|dq| {
                if dq.len() >= INET_MAX_DGRAMS {
                    return EAGAIN;
                }
                dq.push_back((slice.to_vec(), eff_src_ip, local_port));
                slice.len() as i64
            });
            if res > 0 {
                rt.inet_wait_yields = 0;
            }
            return res;
        }
        return ECONNREFUSED;
    }

    if state != InetSockState::Established {
        return ENOTCONN;
    }
    let Some(tx) = tx_opt else {
        return ENOTCONN;
    };
    let res = tx.with_lock(|ti| {
        if ti.write_closed {
            return EPIPE;
        }
        let avail = INET_RING_CAP.saturating_sub(ti.buf.len());
        if avail == 0 {
            return EAGAIN;
        }
        let take = slice.len().min(avail);
        ti.buf.extend(&slice[..take]);
        take as i64
    });
    if res > 0 {
        rt.inet_wait_yields = 0;
    }
    res
}

fn inet_recv_into(
    rt: &mut UserRuntime,
    sock: &Arc<InetSocketLock>,
    dst: &mut [u8],
) -> Result<(usize, [u8; 4], u16), i64> {
    let (sock_type, state, shut_rd, remote_ip, remote_port, rx_opt, udp_rx_opt, bridge_id) =
        sock.with_lock(|s| {
            (
                s.sock_type,
                s.state,
                s.shut_rd,
                s.remote_ip,
                s.remote_port,
                s.rx.clone(),
                s.udp_rx.clone(),
                s.bridge_id,
            )
        });
    if state == InetSockState::Closed {
        return Err(EBADF);
    }
    if state == InetSockState::Listening {
        return Err(EINVAL);
    }
    if shut_rd {
        return Ok((0, [0; 4], 0));
    }
    if let Some(bid) = bridge_id {
        let res = crate::net::sock::recvfrom_nb(bid, dst);
        if let Ok((n, _, _)) = res {
            if n > 0 {
                rt.inet_wait_yields = 0;
            }
        }
        return res;
    }
    if dst.is_empty() {
        return Ok((0, remote_ip, remote_port));
    }
    if sock_type == SOCK_DGRAM as u16 {
        let Some(q) = udp_rx_opt else {
            return Err(EAGAIN);
        };
        let res = q.with_lock(|dq| {
            let Some((payload, src_ip, src_port)) = dq.pop_front() else {
                return Err(EAGAIN);
            };
            let take = dst.len().min(payload.len());
            dst[..take].copy_from_slice(&payload[..take]);
            Ok((take, src_ip, src_port))
        });
        if res.is_ok() {
            rt.inet_wait_yields = 0;
        }
        return res;
    }
    if state != InetSockState::Established {
        return Err(ENOTCONN);
    }
    let Some(rx) = rx_opt else {
        return Err(ENOTCONN);
    };
    let res = rx.with_lock(|ri| {
        if ri.buf.is_empty() {
            return if ri.write_closed {
                Ok((0, [0; 4], 0))
            } else {
                Err(EAGAIN)
            };
        }
        let take = dst.len().min(ri.buf.len());
        for b in dst.iter_mut().take(take) {
            if let Some(v) = ri.buf.pop_front() {
                *b = v;
            }
        }
        Ok((take, remote_ip, remote_port))
    });
    if res.is_ok() {
        rt.inet_wait_yields = 0;
    }
    res
}

struct NetlinkSocket {
    proc_slot: Option<usize>,
    protocol: u32,
    port_pid: u32,
    groups: u32,
    bound: bool,
    rx_queue: VecDeque<Vec<u8>>,
    closed: bool,
}

struct MemfdObject {
    #[allow(dead_code)]
    name: String,
    #[allow(dead_code)]
    flags: u32,
    seals: u32,
    data: Vec<u8>,
    ref_count: usize,
}

struct EventFdObject {
    counter: u64,
    semaphore: bool,
    #[allow(dead_code)]
    nonblock: bool,
    ref_count: usize,
}

struct SignalFdObject {
    mask: u64,
    #[allow(dead_code)]
    nonblock: bool,
    ref_count: usize,
}

struct TimerFdObject {
    #[allow(dead_code)]
    clock_id: u32,
    #[allow(dead_code)]
    nonblock: bool,
    armed: bool,
    deadline_ns: u64,
    interval_ns: u64,
    pending_exp: u64,
    ref_count: usize,
}

impl TimerFdObject {
    fn is_expired_at(&self, now_ns: u64) -> bool {
        self.pending_exp > 0 || (self.armed && now_ns >= self.deadline_ns)
    }

    fn remaining_ns_at(&self, now_ns: u64) -> u64 {
        if !self.armed {
            return 0;
        }
        if now_ns >= self.deadline_ns {
            1
        } else {
            self.deadline_ns - now_ns
        }
    }

    fn consume_expirations(&mut self, now_ns: u64) -> u64 {
        if self.armed && now_ns >= self.deadline_ns {
            if self.interval_ns == 0 {
                self.pending_exp = self.pending_exp.saturating_add(1);
                self.armed = false;
                self.deadline_ns = 0;
            } else {
                let elapsed = now_ns - self.deadline_ns;
                let periods = (elapsed / self.interval_ns).saturating_add(1);
                self.pending_exp = self.pending_exp.saturating_add(periods);
                self.deadline_ns = self
                    .deadline_ns
                    .saturating_add(periods.saturating_mul(self.interval_ns));
            }
        }
        let out = self.pending_exp;
        self.pending_exp = 0;
        out
    }
}

/// In-kernel `io_uring` ring instance backed by shared physical page frames.
pub struct IoUringInstance {
    ring_frames: Vec<u64>,
    sqe_frames: Vec<u64>,
    sq_entries: u32,
    cq_entries: u32,
    sq_off_array: usize,
    cq_off_cqes: usize,
    fixed_bufs: Vec<(u64, u64)>,
    fixed_files: Vec<i32>,
    link_failed: bool,
    ref_count: usize,
}

impl IoUringInstance {
    fn release_frames(&mut self) {
        for phys in self.ring_frames.drain(..) {
            pmm::free_frame(phys);
        }
        for phys in self.sqe_frames.drain(..) {
            pmm::free_frame(phys);
        }
    }
}

struct EpollEntry {
    fd: i32,
    events: u32,
    data: u64,
}

// ============================================================================
// Kernel-wide IRQ-safe Inotify Watch Table & /proc/net/netlink Registry
// ============================================================================

const MAX_INOTIFY_INSTANCES: usize = 128;
const MAX_INOTIFY_QUEUE_EVENTS: usize = 512;
const MAX_NETLINK_PROC_ROWS: usize = 16;

struct InotifyWatchEntry {
    inotify_fd: i32,
    wd: i32,
    path: String,
    mask: u32,
}

struct InotifyQueuedEvent {
    wd: i32,
    mask: u32,
    cookie: u32,
    name: String,
}

struct InotifySlot {
    id: u32,
    ref_count: usize,
    next_wd: i32,
    #[allow(dead_code)]
    nonblock: bool,
    watches: Vec<InotifyWatchEntry>,
    queue: VecDeque<InotifyQueuedEvent>,
}

struct InotifyGlobalLock {
    locked: AtomicBool,
    next_id: UnsafeCell<u32>,
    slots: UnsafeCell<Option<Vec<InotifySlot>>>,
}

unsafe impl Sync for InotifyGlobalLock {}

static INOTIFY_GLOBAL: InotifyGlobalLock = InotifyGlobalLock {
    locked: AtomicBool::new(false),
    next_id: UnsafeCell::new(1),
    slots: UnsafeCell::new(None),
};

static NEXT_INOTIFY_COOKIE: AtomicU32 = AtomicU32::new(1);

struct InotifyGuard<'a> {
    lock: &'a InotifyGlobalLock,
    saved_if: bool,
}

impl<'a> InotifyGuard<'a> {
    fn acquire(lock: &'a InotifyGlobalLock) -> Self {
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

    fn slots_mut(&mut self) -> &mut Vec<InotifySlot> {
        unsafe { (*self.lock.slots.get()).get_or_insert_with(Vec::new) }
    }

    fn alloc_id(&mut self) -> u32 {
        unsafe {
            let p = self.lock.next_id.get();
            let id = *p;
            *p = id.wrapping_add(1).max(1);
            id
        }
    }
}

impl Drop for InotifyGuard<'_> {
    fn drop(&mut self) {
        self.lock.locked.store(false, Ordering::Release);
        if self.saved_if {
            cpu::sti();
        }
    }
}

/// Emits a Linux `inotify` event for normalized VFS path `norm_path` across all matching watches.
pub fn notify_vfs_inotify(norm_path: &str, mask: u32, cookie: u32) {
    if mask == 0 {
        return;
    }
    let clean = norm_path.trim_matches('/');
    let (parent_dir, child_name) = match clean.rsplit_once('/') {
        Some((p, c)) => (p, c),
        None => ("", clean),
    };

    let mut g = InotifyGuard::acquire(&INOTIFY_GLOBAL);
    for slot in g.slots_mut().iter_mut() {
        for w in &slot.watches {
            let _ = w.inotify_fd;
            if (w.mask & mask) == 0 {
                continue;
            }
            let ev_mask = (mask & w.mask) | (mask & IN_ISDIR);
            let push_name = if w.path == clean {
                Some(String::new())
            } else if !clean.is_empty() && w.path == parent_dir {
                Some(String::from(child_name))
            } else {
                None
            };
            if let Some(ev_name) = push_name {
                if slot.queue.len() < MAX_INOTIFY_QUEUE_EVENTS {
                    slot.queue.push_back(InotifyQueuedEvent {
                        wd: w.wd,
                        mask: ev_mask,
                        cookie,
                        name: ev_name,
                    });
                } else if slot.queue.back().map_or(true, |last| last.mask != IN_Q_OVERFLOW) {
                    slot.queue.pop_back();
                    slot.queue.push_back(InotifyQueuedEvent {
                        wd: -1,
                        mask: IN_Q_OVERFLOW,
                        cookie: 0,
                        name: String::new(),
                    });
                }
            }
        }
    }
}

fn inotify_has_events(inst_id: u32) -> bool {
    let mut g = InotifyGuard::acquire(&INOTIFY_GLOBAL);
    g.slots_mut()
        .iter()
        .any(|s| s.id == inst_id && !s.queue.is_empty())
}

fn inotify_inc_ref(inst_id: u32) {
    let mut g = InotifyGuard::acquire(&INOTIFY_GLOBAL);
    if let Some(s) = g.slots_mut().iter_mut().find(|s| s.id == inst_id) {
        s.ref_count = s.ref_count.saturating_add(1);
    }
}

fn inotify_dec_ref(inst_id: u32) {
    let mut g = InotifyGuard::acquire(&INOTIFY_GLOBAL);
    let slots = g.slots_mut();
    if let Some(pos) = slots.iter().position(|s| s.id == inst_id) {
        if slots[pos].ref_count <= 1 {
            slots.remove(pos);
        } else {
            slots[pos].ref_count -= 1;
        }
    }
}

#[derive(Clone, Copy)]
struct NetlinkProcRow {
    in_use: bool,
    protocol: u32,
    port_pid: u32,
    groups: u32,
    rmem: u32,
    inode: u32,
}

impl NetlinkProcRow {
    const fn empty() -> Self {
        Self {
            in_use: false,
            protocol: 0,
            port_pid: 0,
            groups: 0,
            rmem: 0,
            inode: 0,
        }
    }
}

struct NetlinkProcTable {
    locked: AtomicBool,
    next_inode: UnsafeCell<u32>,
    rows: UnsafeCell<[NetlinkProcRow; MAX_NETLINK_PROC_ROWS]>,
}

unsafe impl Sync for NetlinkProcTable {}

static NETLINK_PROC: NetlinkProcTable = NetlinkProcTable {
    locked: AtomicBool::new(false),
    next_inode: UnsafeCell::new(100),
    rows: UnsafeCell::new([NetlinkProcRow::empty(); MAX_NETLINK_PROC_ROWS]),
};

fn with_netlink_proc<R>(f: impl FnOnce(&mut [NetlinkProcRow; MAX_NETLINK_PROC_ROWS], &mut u32) -> R) -> R {
    let rflags: u64;
    unsafe {
        asm!("pushfq", "pop {}", out(reg) rflags, options(nomem, preserves_flags));
    }
    let saved_if = (rflags & 0x200) != 0;
    cpu::cli();
    while NETLINK_PROC
        .locked
        .compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed)
        .is_err()
    {
        core::hint::spin_loop();
    }
    let res = unsafe { f(&mut *NETLINK_PROC.rows.get(), &mut *NETLINK_PROC.next_inode.get()) };
    NETLINK_PROC.locked.store(false, Ordering::Release);
    if saved_if {
        cpu::sti();
    }
    res
}

/// Formats live `/proc/net/netlink` table entries matching Linux `netlink_seq_show`.
pub fn format_proc_net_netlink() -> String {
    let mut out = String::from(
        "sk       Eth Pid    Groups   Rmem     Wmem     Dump     Locks     Drops     Inode\n\
         ffff800000000001 0   0      00000000 0        0        0 2        0        1\n",
    );
    let snap = with_netlink_proc(|rows, _| *rows);
    for (idx, r) in snap.iter().enumerate() {
        if r.in_use {
            let sk = 0xFFFF_8000_0001_0000u64 + ((idx as u64) << 8);
            out.push_str(&format!(
                "{:016x} {:<3} {:<6} {:08x} {:<8} 0        0 2        0        {}\n",
                sk, r.protocol, r.port_pid, r.groups, r.rmem, r.inode
            ));
        }
    }
    out
}

static MONO_LAST_TICK: AtomicU64 = AtomicU64::new(0);
static MONO_TICK_BASE_TSC: AtomicU64 = AtomicU64::new(0);
static MONO_LAST_NS: AtomicU64 = AtomicU64::new(0);
static REALTIME_BOOT_OFFSET_NS: AtomicU64 = AtomicU64::new(0);

fn monotonic_now_ns() -> u64 {
    let tick = pit::ticks();
    let tsc = cpu::rdtsc();
    let prev_tick = MONO_LAST_TICK.load(Ordering::Acquire);
    if tick != prev_tick
        && MONO_LAST_TICK
            .compare_exchange(prev_tick, tick, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
    {
        MONO_TICK_BASE_TSC.store(tsc, Ordering::Release);
    }
    let mut base_tsc = MONO_TICK_BASE_TSC.load(Ordering::Acquire);
    if base_tsc == 0 {
        MONO_TICK_BASE_TSC.store(tsc, Ordering::Release);
        base_tsc = tsc;
    }
    let tick_ns = tick.saturating_mul(1_000_000_000 / pit::HZ);
    let sub_ns = (tsc.wrapping_sub(base_tsc) / 2).min((1_000_000_000 / pit::HZ) - 1);
    let cand = tick_ns.saturating_add(sub_ns);
    let mut prev = MONO_LAST_NS.load(Ordering::Acquire);
    loop {
        let next = cand.max(prev);
        match MONO_LAST_NS.compare_exchange_weak(prev, next, Ordering::AcqRel, Ordering::Acquire) {
            Ok(_) => return next,
            Err(obs) => prev = obs,
        }
    }
}

#[inline]
fn monotonic_now_ms() -> u64 {
    monotonic_now_ns() / 1_000_000
}

fn realtime_now_ns() -> u64 {
    let mono = monotonic_now_ns();
    let mut offset = REALTIME_BOOT_OFFSET_NS.load(Ordering::Acquire);
    if offset == 0 {
        let rtc_ns = (rtc::unix_timestamp().max(0) as u64).saturating_mul(1_000_000_000);
        let cand = rtc_ns.saturating_sub(mono).max(1);
        let _ = REALTIME_BOOT_OFFSET_NS.compare_exchange(
            0,
            cand,
            Ordering::AcqRel,
            Ordering::Acquire,
        );
        offset = REALTIME_BOOT_OFFSET_NS.load(Ordering::Acquire);
    }
    offset.saturating_add(mono)
}

pub(crate) struct UserRuntime {
    pub pid: u32,
    pub ppid: u32,
    pub app_id: String,
    pub cwd: String,
    pub exe_path: String,
    pub umask: u32,
    pub active_tid: u32,
    pub next_tid: u32,
    pub in_thread: bool,
    threads: Vec<UserThreadSlot>,
    active_thread_idx: usize,
    thread_syscall_budget: u32,
    inet_wait_yields: u32,
    pub uid: u32,
    pub gid: u32,
    pub stdout: Vec<u8>,
    pub line_buf: Vec<u8>,
    pub stdin: Vec<u8>,
    pub stdin_pos: usize,
    pub user_space: *mut UserAddressSpace,
    pub brk_base: u64,
    pub brk_cur: u64,
    pub mmap_next: u64,
    pub dynamic_mapped_bytes: u64,
    pub fs_base: u64,
    pub prng_state: u64,
    stdio_redir: [Option<OpenFile>; 3],
    files: Vec<Option<OpenFile>>,
    unix_socks: Vec<UnixSocket>,
    netlink_socks: Vec<NetlinkSocket>,
    epolls: Vec<Vec<EpollEntry>>,
    memfds: Vec<MemfdObject>,
    eventfds: Vec<EventFdObject>,
    signalfds: Vec<SignalFdObject>,
    timerfds: Vec<TimerFdObject>,
    io_urings: [Option<IoUringInstance>; MAX_IO_URING_RINGS],
    pub vmas: Vec<UserVma>,
    pub signals: crate::user::signal::SignalState,
    pub demand_faults: u64,
    pub log_stdout: bool,
}

impl UserRuntime {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new_for_process(
        pid: u32,
        ppid: u32,
        uid: u32,
        gid: u32,
        user_space: *mut UserAddressSpace,
        brk_base: u64,
        stdin: &[u8],
        log_stdout: bool,
    ) -> Self {
        let mut rbytes = [0u8; 8];
        crate::crypto::csprng_fill(&mut rbytes);
        let jitter = (u64::from_le_bytes(rbytes) % 256) * PAGE_SIZE;
        Self {
            pid,
            ppid,
            app_id: String::from("user_elf"),
            cwd: String::from("/"),
            exe_path: String::from("/wmos-app"),
            umask: 0o022,
            active_tid: pid,
            next_tid: pid.saturating_add(1),
            in_thread: false,
            threads: alloc::vec![UserThreadSlot::new_main(pid, 0)],
            active_thread_idx: 0,
            thread_syscall_budget: 0,
            inet_wait_yields: 0,
            uid,
            gid,
            stdout: Vec::new(),
            line_buf: Vec::new(),
            stdin: stdin.to_vec(),
            stdin_pos: 0,
            user_space,
            brk_base,
            brk_cur: brk_base,
            mmap_next: USER_MMAP_BASE + jitter,
            dynamic_mapped_bytes: 0,
            fs_base: 0,
            prng_state: 0x574D_4F53_3700_0001 ^ pit::ticks() ^ u64::from_le_bytes(rbytes) ^ (pid as u64),
            stdio_redir: [const { None }; 3],
            files: alloc::vec![None; MAX_OPEN_FDS],
            unix_socks: Vec::new(),
            netlink_socks: Vec::new(),
            epolls: Vec::new(),
            memfds: Vec::new(),
            eventfds: Vec::new(),
            signalfds: Vec::new(),
            timerfds: Vec::new(),
            io_urings: [const { None }; MAX_IO_URING_RINGS],
            vmas: Vec::new(),
            signals: crate::user::signal::SignalState::new(),
            demand_faults: 0,
            log_stdout,
        }
    }

    pub(crate) fn finish_and_take_stdout(&mut self) -> String {
        for fd in 0..3 {
            close_fd_slot(self, fd as u64);
        }
        for fd in 3..(3 + MAX_OPEN_FDS) {
            close_fd_slot(self, fd as u64);
        }
        for ring_opt in self.io_urings.iter_mut() {
            if let Some(mut ring) = ring_opt.take() {
                ring.release_frames();
            }
        }
        if self.log_stdout && !self.line_buf.is_empty() {
            let line = String::from_utf8_lossy(&self.line_buf);
            serial_println!("[wmos] user: {}", line);
            self.line_buf.clear();
        }
        let bytes = core::mem::take(&mut self.stdout);
        match String::from_utf8(bytes) {
            Ok(s) => s,
            Err(e) => String::from_utf8_lossy(e.as_bytes()).into_owned(),
        }
    }

    fn try_fault_vma_page(&mut self, addr: u64, is_write: bool, is_exec: bool) -> bool {
        if addr < PAGE_SIZE || addr >= USER_ADDR_LIMIT {
            return false;
        }
        let page = addr & !(PAGE_SIZE - 1);
        let Some(vma) = self.vmas.iter().find(|v| page >= v.start && page < v.end).copied() else {
            return false;
        };
        if (is_write && !vma.writable) || (is_exec && !vma.executable) {
            return false;
        }
        if self.dynamic_mapped_bytes.saturating_add(PAGE_SIZE) > USER_MAX_DYNAMIC_BYTES {
            return false;
        }
        let us = unsafe { &mut *self.user_space };
        if us.ensure_user_page_perms(page, vma.writable, vma.executable).is_err() {
            return false;
        }
        self.dynamic_mapped_bytes = self.dynamic_mapped_bytes.saturating_add(PAGE_SIZE);
        self.demand_faults = self.demand_faults.saturating_add(1);
        TOTAL_DEMAND_FAULTS.fetch_add(1, Ordering::Relaxed);
        true
    }

    fn map_range_perms(
        &mut self,
        start_va: u64,
        end_va: u64,
        writable: bool,
        executable: bool,
    ) -> Result<(), &'static str> {
        if start_va < PAGE_SIZE || end_va > USER_ADDR_LIMIT || end_va < start_va {
            return Err("Invalid virtual range");
        }
        let page_start = start_va & !(PAGE_SIZE - 1);
        let page_end = (end_va + PAGE_SIZE - 1) & !(PAGE_SIZE - 1);
        let us = unsafe { &mut *self.user_space };
        let mut va = page_start;
        let mut newly_mapped: u64 = 0;
        while va < page_end {
            let was_mapped = us.translate_user(va).is_some();
            if !was_mapped {
                if self
                    .dynamic_mapped_bytes
                    .saturating_add(newly_mapped)
                    .saturating_add(PAGE_SIZE)
                    > USER_MAX_DYNAMIC_BYTES
                {
                    return Err("Ring-3 memory quota exceeded");
                }
                newly_mapped = newly_mapped.saturating_add(PAGE_SIZE);
            }
            us.ensure_user_page_perms(va, writable, executable)?;
            va += PAGE_SIZE;
        }
        self.dynamic_mapped_bytes = self.dynamic_mapped_bytes.saturating_add(newly_mapped);
        Ok(())
    }

    fn map_range(&mut self, start_va: u64, end_va: u64) -> Result<(), &'static str> {
        self.map_range_perms(start_va, end_va, true, false)
    }

    fn reclaim_exited_threads(&mut self) -> usize {
        let cur_tid = self.active_tid;
        let before = self.threads.len();
        self.threads
            .retain(|slot| slot.tid == cur_tid || slot.state != UserThreadState::Exited);
        if let Some(new_idx) = self.threads.iter().position(|s| s.tid == cur_tid) {
            self.active_thread_idx = new_idx;
        } else {
            self.active_thread_idx = 0;
        }
        before.saturating_sub(self.threads.len())
    }

    fn reset_threads_for_exec(&mut self) {
        self.active_tid = self.pid;
        self.next_tid = self.pid.saturating_add(1);
        self.in_thread = false;
        self.fs_base = 0;
        self.threads.clear();
        self.threads.push(UserThreadSlot::new_main(self.pid, 0));
        self.active_thread_idx = 0;
        self.thread_syscall_budget = 0;
    }

    fn next_rand64(&mut self) -> u64 {
        let mut x = self.prng_state ^ cpu::rdtsc();
        if x == 0 {
            x = 0x574D_4F53_CAFE_1700;
        }
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.prng_state = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }
}

#[no_mangle]
static mut SYSCALL_STACK_TOP: u64 = 0;

#[no_mangle]
static mut USER_RSP_SCRATCH: u64 = 0;

#[no_mangle]
static mut KERNEL_SAVE_RSP: u64 = 0;

#[no_mangle]
static mut KERNEL_CR3_VAL: u64 = 0;

#[no_mangle]
static DEFAULT_MXCSR: u32 = 0x1F80;

global_asm!(
    r#"
.section .text,"ax",@progbits

.global syscall_entry
syscall_entry:
    mov [rip + USER_RSP_SCRATCH], rsp
    mov rsp, [rip + SYSCALL_STACK_TOP]

    push qword ptr [rip + USER_RSP_SCRATCH]
    push rcx
    push r11
    push rbp
    push rbx
    push r12
    push r13
    push r14
    push r15
    push r10
    push r9
    push r8
    push rsi
    push rdx
    push rdi
    push rax

    mov rdi, rsp
    cld
    call syscall_dispatch

    add rsp, 8
    pop rdi
    pop rdx
    pop rsi
    pop r8
    pop r9
    pop r10
    pop r15
    pop r14
    pop r13
    pop r12
    pop rbx
    pop rbp
    pop r11
    pop rcx
    pop rsp
    sysretq

.global enter_user_trampoline
enter_user_trampoline:
    push rbp
    push rbx
    push r12
    push r13
    push r14
    push r15
    mov [rip + KERNEL_SAVE_RSP], rsp

    fninit
    ldmxcsr [rip + DEFAULT_MXCSR]

    mov cr3, rdx

    push 0x1B
    push rsi
    push 0x202
    push 0x23
    push rdi
    iretq

.global enter_user_fork_trampoline
enter_user_fork_trampoline:
    push rbp
    push rbx
    push r12
    push r13
    push r14
    push r15
    mov [rip + KERNEL_SAVE_RSP], rsp

    mov cr3, rcx

    mov r11, [rdx + 104]
    or r11, 0x200
    and r11, ~0x3000

    push 0x1B
    push rsi
    push r11
    push 0x23
    push rdi

    mov rbx, [rdx + 88]
    mov rbp, [rdx + 96]
    mov r12, [rdx + 80]
    mov r13, [rdx + 72]
    mov r14, [rdx + 64]
    mov r15, [rdx + 56]
    mov r8,  [rdx + 32]
    mov r9,  [rdx + 40]
    mov r10, [rdx + 48]
    mov rsi, [rdx + 24]
    mov rdi, [rdx + 8]
    mov rdx, [rdx + 16]
    xor rax, rax
    iretq

.global resume_r3_task_trampoline
resume_r3_task_trampoline:
    cli
    mov cr3, rsi
    fxrstor [rdx]
    mov rax, rdi
    push qword ptr [rax + 152]
    push qword ptr [rax + 144]
    push qword ptr [rax + 136]
    push qword ptr [rax + 128]
    push qword ptr [rax + 120]
    mov r15, [rax + 0]
    mov r14, [rax + 8]
    mov r13, [rax + 16]
    mov r12, [rax + 24]
    mov r11, [rax + 32]
    mov r10, [rax + 40]
    mov r9,  [rax + 48]
    mov r8,  [rax + 56]
    mov rbp, [rax + 64]
    mov rdi, [rax + 72]
    mov rsi, [rax + 80]
    mov rdx, [rax + 88]
    mov rcx, [rax + 96]
    mov rbx, [rax + 104]
    mov rax, [rax + 112]
    iretq

.global enter_r3_sched_trampoline
enter_r3_sched_trampoline:
    push rbp
    push rbx
    push r12
    push r13
    push r14
    push r15
    mov [rip + KERNEL_SAVE_RSP], rsp
    jmp resume_r3_task_trampoline

.global syscall_return_to_kernel
syscall_return_to_kernel:
    cli
    mov rax, rdi
    mov rcx, [rip + KERNEL_CR3_VAL]
    mov cr3, rcx
    mov rsp, [rip + KERNEL_SAVE_RSP]
    pop r15
    pop r14
    pop r13
    pop r12
    pop rbx
    pop rbp
    ret
"#
);

extern "C" {
    fn syscall_entry();
    fn enter_user_trampoline(entry_rip: u64, user_rsp: u64, user_cr3: u64) -> i64;
    fn enter_user_fork_trampoline(
        child_rip: u64,
        child_rsp: u64,
        regs_ptr: u64,
        child_cr3: u64,
    ) -> i64;
    fn enter_r3_sched_trampoline(regs_ptr: u64, user_cr3: u64, fx_ptr: u64) -> i64;
    fn resume_r3_task_trampoline(regs_ptr: u64, user_cr3: u64, fx_ptr: u64) -> !;
    fn syscall_return_to_kernel(code: i64) -> !;
}

pub(crate) fn init_fx_state(fx_ptr: *mut u8) {
    unsafe {
        asm!(
            "fninit",
            "ldmxcsr [rip + DEFAULT_MXCSR]",
            "fxsave [{ptr}]",
            ptr = in(reg) fx_ptr,
            options(nostack, preserves_flags)
        );
    }
}

#[allow(dead_code)]
pub(crate) unsafe fn fx_save(fx_ptr: *mut u8) {
    unsafe {
        asm!("fxsave [{ptr}]", ptr = in(reg) fx_ptr, options(nostack, preserves_flags));
    }
}

#[allow(dead_code)]
pub(crate) unsafe fn fx_restore(fx_ptr: *const u8) {
    unsafe {
        asm!("fxrstor [{ptr}]", ptr = in(reg) fx_ptr, options(nostack, preserves_flags));
    }
}

pub(crate) fn read_fs_base() -> u64 {
    unsafe { rdmsr(IA32_FS_BASE) }
}

pub(crate) fn write_fs_base(val: u64) {
    unsafe { wrmsr(IA32_FS_BASE, val) }
}

pub(crate) fn set_active_runtime_ptr(ptr: *mut UserRuntime) {
    USER_RUNTIME_PTR.store(ptr as usize, Ordering::Release);
}

#[inline]
unsafe fn active_runtime_mut<'a>() -> Option<&'a mut UserRuntime> {
    let raw = USER_RUNTIME_PTR.load(Ordering::Acquire);
    if raw != 0 {
        return Some(unsafe { &mut *(raw as *mut UserRuntime) });
    }
    unsafe { (*USER_RUNTIME.0.get()).as_mut() }
}

pub(crate) struct SavedR3NestContext {
    depth: usize,
    kernel_save_rsp: u64,
    kernel_cr3: u64,
    syscall_stack_top: u64,
    user_rsp_scratch: u64,
    fs_base: u64,
    policy: SandboxPolicy,
    syscall_count: u64,
    runtime_ptr: usize,
    saved_if: bool,
}

pub(crate) fn begin_r3_sched_context(policy: SandboxPolicy) -> Result<SavedR3NestContext, &'static str> {
    let depth = NEST_DEPTH.load(Ordering::Acquire);
    if depth >= MAX_NEST_DEPTH {
        return Err("Maximum nested process depth exceeded");
    }
    let rflags: u64;
    unsafe {
        asm!("pushfq", "pop {}", out(reg) rflags, options(nomem, preserves_flags));
    }
    let saved_if = (rflags & 0x200) != 0;
    cpu::cli();
    let caller_cr3 = vmm::kernel_cr3();
    let saved = unsafe {
        let s = SavedR3NestContext {
            depth,
            kernel_save_rsp: KERNEL_SAVE_RSP,
            kernel_cr3: KERNEL_CR3_VAL,
            syscall_stack_top: SYSCALL_STACK_TOP,
            user_rsp_scratch: USER_RSP_SCRATCH,
            fs_base: rdmsr(IA32_FS_BASE),
            policy: *ACTIVE_POLICY.0.get(),
            syscall_count: SYSCALL_COUNT.load(Ordering::Acquire),
            runtime_ptr: USER_RUNTIME_PTR.load(Ordering::Acquire),
            saved_if,
        };
        NEST_DEPTH.store(depth + 1, Ordering::Release);
        SYSCALL_STACK_TOP = (SYSCALL_STACKS[depth].0.get() as u64) + SYSCALL_STACK_SIZE as u64;
        KERNEL_CR3_VAL = caller_cr3;
        wrmsr(IA32_FS_BASE, 0);
        *ACTIVE_POLICY.0.get() = policy;
        SYSCALL_COUNT.store(0, Ordering::Release);
        s
    };
    Ok(saved)
}

pub(crate) fn end_r3_sched_context(saved: SavedR3NestContext) {
    unsafe {
        KERNEL_SAVE_RSP = saved.kernel_save_rsp;
        KERNEL_CR3_VAL = saved.kernel_cr3;
        SYSCALL_STACK_TOP = saved.syscall_stack_top;
        USER_RSP_SCRATCH = saved.user_rsp_scratch;
        wrmsr(IA32_FS_BASE, saved.fs_base);
        *ACTIVE_POLICY.0.get() = saved.policy;
        SYSCALL_COUNT.store(saved.syscall_count, Ordering::Release);
        USER_RUNTIME_PTR.store(saved.runtime_ptr, Ordering::Release);
        NEST_DEPTH.store(saved.depth, Ordering::Release);
    }
    if saved.saved_if {
        cpu::sti();
    }
}

pub(crate) unsafe fn enter_r3_sched(regs_ptr: u64, user_cr3: u64, fx_ptr: u64) -> i64 {
    unsafe { enter_r3_sched_trampoline(regs_ptr, user_cr3, fx_ptr) }
}

pub(crate) unsafe fn resume_r3_task(regs_ptr: u64, user_cr3: u64, fx_ptr: u64) -> ! {
    unsafe { resume_r3_task_trampoline(regs_ptr, user_cr3, fx_ptr) }
}

pub(crate) unsafe fn return_to_kernel_from_r3(code: i64) -> ! {
    unsafe { syscall_return_to_kernel(code) }
}

#[inline]
unsafe fn rdmsr(msr: u32) -> u64 {
    let lo: u32;
    let hi: u32;
    unsafe {
        asm!(
            "rdmsr",
            in("ecx") msr,
            out("eax") lo,
            out("edx") hi,
            options(nomem, nostack, preserves_flags)
        );
    }
    ((hi as u64) << 32) | (lo as u64)
}

#[inline]
unsafe fn wrmsr(msr: u32, val: u64) {
    let lo = (val & 0xFFFF_FFFF) as u32;
    let hi = (val >> 32) as u32;
    unsafe {
        asm!(
            "wrmsr",
            in("ecx") msr,
            in("eax") lo,
            in("edx") hi,
            options(nomem, nostack, preserves_flags)
        );
    }
}

/// Enables hardware x87 FPU + SSE/SSE2 in CR0/CR4 so Ring-3 IEEE-754 binaries (e.g. QuickJS) execute natively.
fn enable_user_fpu_sse() {
    unsafe {
        let mut cr0: u64;
        asm!("mov {}, cr0", out(reg) cr0, options(nomem, nostack, preserves_flags));
        cr0 &= !((1u64 << 2) | (1u64 << 3)); // Clear EM (emulation) and TS (task switched)
        cr0 |= (1u64 << 1) | (1u64 << 5); // Set MP (monitor coprocessor) and NE (native exceptions)
        asm!("mov cr0, {}", in(reg) cr0, options(nomem, nostack, preserves_flags));

        let mut cr4: u64;
        asm!("mov {}, cr4", out(reg) cr4, options(nomem, nostack, preserves_flags));
        cr4 |= (1u64 << 9) | (1u64 << 10); // Set OSFXSR + OSXMMEXCPT
        asm!("mov cr4, {}", in(reg) cr4, options(nomem, nostack, preserves_flags));
    }
}

fn verify_user_range_ex(ptr: u64, len: u64, max_len: u64, for_write: bool) -> bool {
    if len == 0 {
        return true;
    }
    if ptr == 0 || ptr >= USER_ADDR_LIMIT || len > max_len {
        return false;
    }
    let Some(end) = ptr.checked_add(len) else {
        return false;
    };
    if end >= USER_ADDR_LIMIT {
        return false;
    }
    let mut page = ptr & !0xFFF;
    while page < end {
        if vmm::translate(page).is_none() {
            let faulted = unsafe {
                active_runtime_mut().is_some_and(|rt| rt.try_fault_vma_page(page, for_write, false))
            };
            if !faulted {
                return false;
            }
        } else if for_write {
            unsafe {
                if let Some(rt) = active_runtime_mut() {
                    if !rt.user_space.is_null() {
                        let _ = (&mut *rt.user_space).handle_cow_fault(page);
                    }
                }
            }
        }
        page += PAGE_SIZE;
    }
    true
}

fn verify_user_range(ptr: u64, len: u64, max_len: u64) -> bool {
    verify_user_range_ex(ptr, len, max_len, false)
}

fn verify_user_write_range(ptr: u64, len: u64, max_len: u64) -> bool {
    verify_user_range_ex(ptr, len, max_len, true)
}

/// Resolves a Ring-3 hardware `#PF` (vector 14) on either a CoW-shared page or a demand-paged anonymous VMA.
pub fn try_handle_user_page_fault(cr2: u64, error_code: u64) -> bool {
    let is_present = (error_code & 1) != 0;
    let is_write = (error_code & 2) != 0;
    let is_exec = (error_code & 16) != 0;
    if is_present {
        // Only resolve write-protection faults on explicit PTE_COW pages (never silently grant RO/NX).
        if is_write && !is_exec {
            return unsafe {
                active_runtime_mut().is_some_and(|rt| {
                    !rt.user_space.is_null() && (&mut *rt.user_space).handle_cow_fault(cr2)
                })
            };
        }
        return false;
    }
    unsafe {
        match active_runtime_mut() {
            Some(rt) => rt.try_fault_vma_page(cr2, is_write, is_exec),
            None => false,
        }
    }
}

fn read_user_cstr(ptr: u64, max_len: usize) -> Option<String> {
    if ptr == 0 || ptr >= USER_ADDR_LIMIT {
        return None;
    }
    let mut out = Vec::new();
    for i in 0..max_len {
        let addr = ptr.checked_add(i as u64)?;
        if addr >= USER_ADDR_LIMIT {
            return None;
        }
        let page = addr & !0xFFF;
        if vmm::translate(page).is_none() {
            let faulted = unsafe {
                active_runtime_mut().is_some_and(|rt| rt.try_fault_vma_page(page, false, false))
            };
            if !faulted {
                return None;
            }
        }
        let b = unsafe { *(addr as *const u8) };
        if b == 0 {
            return Some(String::from_utf8_lossy(&out).into_owned());
        }
        out.push(b);
    }
    None
}

#[inline]
fn path_ino_fnv1a(norm_path: &str) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in norm_path.as_bytes() {
        hash ^= b as u64;
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    if hash == 0 {
        1
    } else {
        hash
    }
}

#[inline]
fn get_open_file<'a>(rt: &'a UserRuntime, fd: u64) -> Option<&'a OpenFile> {
    if fd < 3 {
        rt.stdio_redir[fd as usize].as_ref()
    } else {
        let idx = (fd as usize) - 3;
        rt.files.get(idx).and_then(|s| s.as_ref())
    }
}

#[inline]
fn get_open_file_mut<'a>(rt: &'a mut UserRuntime, fd: u64) -> Option<&'a mut OpenFile> {
    if fd < 3 {
        rt.stdio_redir[fd as usize].as_mut()
    } else {
        let idx = (fd as usize) - 3;
        rt.files.get_mut(idx).and_then(|s| s.as_mut())
    }
}

#[inline]
fn take_open_file(rt: &mut UserRuntime, fd: u64) -> Option<OpenFile> {
    if fd < 3 {
        rt.stdio_redir[fd as usize].take()
    } else {
        let idx = (fd as usize) - 3;
        rt.files.get_mut(idx).and_then(|s| s.take())
    }
}

#[inline]
fn is_valid_fd(rt: &UserRuntime, fd: u64) -> bool {
    if fd < 3 {
        true
    } else {
        get_open_file(rt, fd).is_some()
    }
}

fn emit_user_stdout(rt: &mut UserRuntime, slice: &[u8]) {
    if rt.stdout.len() < MAX_USER_STDOUT_BYTES {
        let remain = MAX_USER_STDOUT_BYTES - rt.stdout.len();
        rt.stdout.extend_from_slice(&slice[..slice.len().min(remain)]);
    }
    if rt.log_stdout {
        for &b in slice {
            if b == b'\n' {
                let line = String::from_utf8_lossy(&rt.line_buf);
                serial_println!("[wmos] user: {}", line);
                rt.line_buf.clear();
            } else if b != b'\r' && rt.line_buf.len() < 256 {
                rt.line_buf.push(b);
            }
        }
    }
}

fn handle_sys_write(rt: &mut UserRuntime, fd: u64, ptr: u64, len: u64) -> i64 {
    if len == 0 {
        return 0;
    }
    let max_write = len.min(65536);
    if !verify_user_range(ptr, max_write, 65536) {
        return EFAULT;
    }
    let slice = unsafe { core::slice::from_raw_parts(ptr as *const u8, max_write as usize) };
    if fd < 3 && rt.stdio_redir[fd as usize].is_none() {
        if fd == 1 || fd == 2 {
            emit_user_stdout(rt, slice);
            return max_write as i64;
        }
        return EBADF;
    }
    if (fd as usize) >= 3 + MAX_OPEN_FDS {
        return EBADF;
    }
    let memfd_id_opt = match get_open_file(rt, fd) {
        Some(OpenFile { kind: OpenFileKind::Memfd(mid), .. }) => Some(*mid),
        _ => None,
    };
    if let Some(mid) = memfd_id_opt {
        let cur_pos = get_open_file(rt, fd).map_or(0, |f| f.pos);
        let Some(m) = rt.memfds.get_mut(mid) else {
            return EBADF;
        };
        if (m.seals & F_SEAL_WRITE) != 0 {
            return EPERM;
        }
        let end = cur_pos.saturating_add(slice.len());
        if end > MAX_MEMFD_BYTES {
            return ENOMEM;
        }
        if end > m.data.len() {
            if (m.seals & F_SEAL_GROW) != 0 {
                return EPERM;
            }
            m.data.resize(end, 0);
        }
        m.data[cur_pos..end].copy_from_slice(slice);
        if let Some(f) = get_open_file_mut(rt, fd) {
            f.pos = end;
        }
        return slice.len() as i64;
    }
    let efd_id_opt = match get_open_file(rt, fd) {
        Some(OpenFile { kind: OpenFileKind::EventFd(eid), .. }) => Some(*eid),
        _ => None,
    };
    if let Some(eid) = efd_id_opt {
        if slice.len() < 8 {
            return EINVAL;
        }
        let addend = u64::from_le_bytes([
            slice[0], slice[1], slice[2], slice[3], slice[4], slice[5], slice[6], slice[7],
        ]);
        if addend == u64::MAX {
            return EINVAL;
        }
        let Some(efd) = rt.eventfds.get_mut(eid) else {
            return EBADF;
        };
        if addend > 0 {
            if efd.counter > (u64::MAX - 1) - addend {
                return EAGAIN;
            }
            efd.counter += addend;
        }
        return 8;
    }
    let nl_id_opt = match get_open_file(rt, fd) {
        Some(OpenFile { kind: OpenFileKind::NetlinkSocket(nid), .. }) => Some(*nid),
        _ => None,
    };
    if let Some(nid) = nl_id_opt {
        return handle_netlink_send(rt, nid, slice);
    }
    let kind_clone = match get_open_file(rt, fd) {
        Some(f) => f.kind.clone(),
        None => return EBADF,
    };
    match kind_clone {
        OpenFileKind::StdoutDup => {
            emit_user_stdout(rt, slice);
            max_write as i64
        }
        OpenFileKind::DevNull | OpenFileKind::DevZero => max_write as i64,
        OpenFileKind::WriteFile(wf) => {
            let res = wf.with_lock(|w| {
                let write_pos = if w.append { w.buf.len() } else { w.pos };
                let end = write_pos.saturating_add(slice.len());
                if end > MAX_WRITE_FILE_BYTES {
                    return Err(ENOMEM);
                }
                if end > w.buf.len() {
                    w.buf.resize(end, 0);
                }
                w.buf[write_pos..end].copy_from_slice(slice);
                w.pos = end;
                w.dirty = true;
                Ok((slice.len() as i64, w.path.clone()))
            });
            match res {
                Ok((written, notify_path)) => {
                    notify_vfs_inotify(&notify_path, IN_MODIFY, 0);
                    written
                }
                Err(e) => e,
            }
        }
        OpenFileKind::PipeWrite(pipe) => pipe.with_lock(|ch| {
            if ch.readers == 0 {
                return EPIPE;
            }
            let avail_cap = MAX_PIPE_BYTES.saturating_sub(ch.buf.len().saturating_sub(ch.read_pos));
            let take = slice.len().min(avail_cap);
            ch.buf.extend_from_slice(&slice[..take]);
            take as i64
        }),
        OpenFileKind::UnixSocket(sid) => {
            let peer_opt = rt.unix_socks.get(sid).and_then(|s| s.peer);
            let Some(peer_id) = peer_opt else {
                return ENOTCONN;
            };
            if let Some(peer) = rt.unix_socks.get_mut(peer_id) {
                if peer.closed {
                    return EPIPE;
                }
                let avail_cap = MAX_PIPE_BYTES.saturating_sub(peer.rx_buf.len().saturating_sub(peer.rx_pos));
                let take = slice.len().min(avail_cap);
                peer.rx_buf.extend_from_slice(&slice[..take]);
                take as i64
            } else {
                EPIPE
            }
        }
        OpenFileKind::InetSocket(ref sock) => inet_send_bytes(rt, sock, slice, None),
        _ => EBADF,
    }
}

fn handle_sys_writev(rt: &mut UserRuntime, fd: u64, iov_ptr: u64, iovcnt: u64) -> i64 {
    if iovcnt == 0 {
        return 0;
    }
    if iovcnt > 64 || !verify_user_range(iov_ptr, iovcnt * 16, 4096) {
        return EFAULT;
    }
    let mut total: i64 = 0;
    for i in 0..iovcnt {
        let entry_ptr = (iov_ptr + i * 16) as *const u64;
        let base = unsafe { *entry_ptr };
        let len = unsafe { *entry_ptr.add(1) };
        if len == 0 {
            continue;
        }
        let n = handle_sys_write(rt, fd, base, len);
        if n < 0 {
            return if total > 0 { total } else { n };
        }
        total = total.saturating_add(n);
        if (n as u64) < len {
            break;
        }
    }
    total
}

fn handle_sys_read(rt: &mut UserRuntime, fd: u64, ptr: u64, len: u64) -> i64 {
    if len == 0 {
        return 0;
    }
    let max_read = len.min(65536);
    if !verify_user_write_range(ptr, max_read, 65536) {
        return EFAULT;
    }
    let dst = unsafe { core::slice::from_raw_parts_mut(ptr as *mut u8, max_read as usize) };
    if fd < 3 && rt.stdio_redir[fd as usize].is_none() {
        if fd == 0 {
            if rt.stdin_pos >= rt.stdin.len() {
                return 0;
            }
            let avail = (rt.stdin.len() - rt.stdin_pos).min(dst.len());
            dst[..avail].copy_from_slice(&rt.stdin[rt.stdin_pos..rt.stdin_pos + avail]);
            rt.stdin_pos += avail;
            return avail as i64;
        }
        return EBADF;
    }
    if (fd as usize) >= 3 + MAX_OPEN_FDS {
        return EBADF;
    }
    let kind_opt = get_open_file(rt, fd).map(|f| f.kind.clone());
    let Some(kind) = kind_opt else {
        return EBADF;
    };
    match kind {
        OpenFileKind::StdinDup => {
            if rt.stdin_pos >= rt.stdin.len() {
                return 0;
            }
            let avail = (rt.stdin.len() - rt.stdin_pos).min(dst.len());
            dst[..avail].copy_from_slice(&rt.stdin[rt.stdin_pos..rt.stdin_pos + avail]);
            rt.stdin_pos += avail;
            avail as i64
        }
        OpenFileKind::DevRandom => {
            let mut i = 0usize;
            while i < dst.len() {
                let r = rt.next_rand64().to_le_bytes();
                let take = (dst.len() - i).min(8);
                dst[i..i + take].copy_from_slice(&r[..take]);
                i += take;
            }
            dst.len() as i64
        }
        OpenFileKind::DevZero => {
            dst.fill(0);
            dst.len() as i64
        }
        OpenFileKind::PipeRead(pipe) => pipe.with_lock(|ch| {
            let avail = ch.buf.len().saturating_sub(ch.read_pos);
            if avail == 0 {
                return if ch.writers == 0 { 0 } else { EAGAIN };
            }
            let take = avail.min(dst.len());
            dst[..take].copy_from_slice(&ch.buf[ch.read_pos..ch.read_pos + take]);
            ch.read_pos += take;
            if ch.read_pos >= ch.buf.len() {
                ch.buf.clear();
                ch.read_pos = 0;
            }
            take as i64
        }),
        OpenFileKind::UnixSocket(sid) => {
            let peer_closed = rt
                .unix_socks
                .get(sid)
                .and_then(|s| s.peer)
                .and_then(|pid| rt.unix_socks.get(pid))
                .map_or(true, |p| p.closed);
            if let Some(sock) = rt.unix_socks.get_mut(sid) {
                let avail = sock.rx_buf.len().saturating_sub(sock.rx_pos);
                if avail == 0 {
                    return if peer_closed { 0 } else { EAGAIN };
                }
                let take = avail.min(dst.len());
                dst[..take].copy_from_slice(&sock.rx_buf[sock.rx_pos..sock.rx_pos + take]);
                sock.rx_pos += take;
                if sock.rx_pos >= sock.rx_buf.len() {
                    sock.rx_buf.clear();
                    sock.rx_pos = 0;
                }
                take as i64
            } else {
                EBADF
            }
        }
        OpenFileKind::NetlinkSocket(nid) => handle_netlink_recv_into(rt, nid, dst),
        OpenFileKind::InetSocket(ref sock) => match inet_recv_into(rt, sock, dst) {
            Ok((n, _, _)) => n as i64,
            Err(e) => e,
        },
        OpenFileKind::Memfd(mid) => {
            let cur_pos = get_open_file(rt, fd).map_or(0, |f| f.pos);
            let Some(m) = rt.memfds.get(mid) else {
                return EBADF;
            };
            if cur_pos >= m.data.len() {
                return 0;
            }
            let avail = (m.data.len() - cur_pos).min(dst.len());
            dst[..avail].copy_from_slice(&m.data[cur_pos..cur_pos + avail]);
            if let Some(f) = get_open_file_mut(rt, fd) {
                f.pos = cur_pos + avail;
            }
            avail as i64
        }
        OpenFileKind::Inotify(iid) => handle_inotify_read(iid, dst),
        OpenFileKind::EventFd(eid) => {
            if dst.len() < 8 {
                return EINVAL;
            }
            let Some(efd) = rt.eventfds.get_mut(eid) else {
                return EBADF;
            };
            if efd.counter == 0 {
                return EAGAIN;
            }
            let val = if efd.semaphore {
                efd.counter -= 1;
                1
            } else {
                let c = efd.counter;
                efd.counter = 0;
                c
            };
            dst[..8].copy_from_slice(&val.to_le_bytes());
            8
        }
        OpenFileKind::SignalFd(sid) => handle_signalfd_read(rt, sid, dst),
        OpenFileKind::TimerFd(tid) => {
            if dst.len() < 8 {
                return EINVAL;
            }
            let Some(tfd) = rt.timerfds.get_mut(tid) else {
                return EBADF;
            };
            let exp = tfd.consume_expirations(monotonic_now_ns());
            if exp == 0 {
                return EAGAIN;
            }
            dst[..8].copy_from_slice(&exp.to_le_bytes());
            8
        }
        OpenFileKind::Dir { .. } => EISDIR,
        OpenFileKind::DevNull => 0,
        OpenFileKind::Buffer(buf) => {
            let (avail, notify_path) = {
                let Some(f) = get_open_file_mut(rt, fd) else {
                    return EBADF;
                };
                if f.pos >= buf.len() {
                    return 0;
                }
                let avail = (buf.len() - f.pos).min(dst.len());
                dst[..avail].copy_from_slice(&buf[f.pos..f.pos + avail]);
                f.pos += avail;
                (avail, f.path.clone())
            };
            if avail > 0 {
                if let Some(p) = notify_path {
                    notify_vfs_inotify(&p, IN_ACCESS, 0);
                }
            }
            avail as i64
        }
        OpenFileKind::WriteFile(wf) => {
            let (avail, notify_path) = wf.with_lock(|w| {
                if w.pos >= w.buf.len() {
                    return (0usize, None);
                }
                let avail = (w.buf.len() - w.pos).min(dst.len());
                dst[..avail].copy_from_slice(&w.buf[w.pos..w.pos + avail]);
                w.pos += avail;
                (avail, Some(w.path.clone()))
            });
            if avail > 0 {
                if let Some(p) = notify_path {
                    notify_vfs_inotify(&p, IN_ACCESS, 0);
                }
            }
            avail as i64
        }
        _ => EBADF,
    }
}

fn handle_sys_pread64(rt: &mut UserRuntime, fd: u64, ptr: u64, len: u64, off: i64) -> i64 {
    if off < 0 {
        return EINVAL;
    }
    if len == 0 {
        return 0;
    }
    let max_read = len.min(65536);
    if !verify_user_write_range(ptr, max_read, 65536) {
        return EFAULT;
    }
    if (fd as usize) >= 3 + MAX_OPEN_FDS {
        return EBADF;
    }
    let dst = unsafe { core::slice::from_raw_parts_mut(ptr as *mut u8, max_read as usize) };
    let Some(f) = get_open_file(rt, fd) else {
        return EBADF;
    };
    let notify_path = f.path.clone();
    match &f.kind {
        OpenFileKind::Memfd(mid) => {
            let Some(m) = rt.memfds.get(*mid) else {
                return EBADF;
            };
            let start = off as usize;
            if start >= m.data.len() {
                return 0;
            }
            let avail = (m.data.len() - start).min(dst.len());
            dst[..avail].copy_from_slice(&m.data[start..start + avail]);
            avail as i64
        }
        OpenFileKind::Buffer(buf) => {
            let start = off as usize;
            if start >= buf.len() {
                return 0;
            }
            let avail = (buf.len() - start).min(dst.len());
            dst[..avail].copy_from_slice(&buf[start..start + avail]);
            if avail > 0 {
                if let Some(p) = notify_path.as_deref() {
                    notify_vfs_inotify(p, IN_ACCESS, 0);
                }
            }
            avail as i64
        }
        OpenFileKind::WriteFile(wf) => {
            let (avail, p) = wf.with_lock(|w| {
                let start = off as usize;
                if start >= w.buf.len() {
                    return (0usize, None);
                }
                let avail = (w.buf.len() - start).min(dst.len());
                dst[..avail].copy_from_slice(&w.buf[start..start + avail]);
                (avail, Some(w.path.clone()))
            });
            if avail > 0 {
                if let Some(path) = p {
                    notify_vfs_inotify(&path, IN_ACCESS, 0);
                }
            }
            avail as i64
        }
        _ => EBADF,
    }
}

fn handle_sys_pwrite64(rt: &mut UserRuntime, fd: u64, ptr: u64, len: u64, off: i64) -> i64 {
    if off < 0 {
        return EINVAL;
    }
    if len == 0 {
        return 0;
    }
    let max_write = len.min(65536);
    if !verify_user_range(ptr, max_write, 65536) {
        return EFAULT;
    }
    if (fd as usize) >= 3 + MAX_OPEN_FDS {
        return EBADF;
    }
    let slice = unsafe { core::slice::from_raw_parts(ptr as *const u8, max_write as usize) };
    let kind_opt = get_open_file(rt, fd).map(|f| f.kind.clone());
    match kind_opt {
        Some(OpenFileKind::Memfd(mid)) => {
            let Some(m) = rt.memfds.get_mut(mid) else {
                return EBADF;
            };
            if (m.seals & F_SEAL_WRITE) != 0 {
                return EPERM;
            }
            let start = off as usize;
            let end = start.saturating_add(slice.len());
            if end > MAX_MEMFD_BYTES {
                return ENOMEM;
            }
            if end > m.data.len() {
                if (m.seals & F_SEAL_GROW) != 0 {
                    return EPERM;
                }
                m.data.resize(end, 0);
            }
            m.data[start..end].copy_from_slice(slice);
            slice.len() as i64
        }
        Some(OpenFileKind::WriteFile(wf)) => {
            let res = wf.with_lock(|w| {
                let start = off as usize;
                let end = start.saturating_add(slice.len());
                if end > MAX_WRITE_FILE_BYTES {
                    return Err(ENOMEM);
                }
                if end > w.buf.len() {
                    w.buf.resize(end, 0);
                }
                w.buf[start..end].copy_from_slice(slice);
                w.dirty = true;
                Ok((slice.len() as i64, w.path.clone()))
            });
            match res {
                Ok((n, p)) => {
                    notify_vfs_inotify(&p, IN_MODIFY, 0);
                    n
                }
                Err(e) => e,
            }
        }
        _ => EBADF,
    }
}

fn handle_sys_readv(rt: &mut UserRuntime, fd: u64, iov_ptr: u64, iovcnt: u64) -> i64 {
    if iovcnt == 0 {
        return 0;
    }
    if iovcnt > 64 || !verify_user_range(iov_ptr, iovcnt * 16, 4096) {
        return EFAULT;
    }
    let mut total = 0i64;
    for i in 0..iovcnt {
        let entry_ptr = (iov_ptr + i * 16) as *const u64;
        let base = unsafe { *entry_ptr };
        let len = unsafe { *entry_ptr.add(1) };
        if len == 0 {
            continue;
        }
        let n = handle_sys_read(rt, fd, base, len);
        if n < 0 {
            return if total > 0 { total } else { n };
        }
        total += n;
        if (n as u64) < len {
            break;
        }
    }
    total
}

fn resolve_user_path(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.contains('\0') {
        return None;
    }
    let mut segs: Vec<&str> = Vec::new();
    for seg in trimmed.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                segs.pop();
            }
            s => segs.push(s),
        }
    }
    Some(segs.join("/"))
}

fn resolve_path_with_base(base_dir: &str, raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.contains('\0') {
        return None;
    }
    if trimmed.starts_with('/') {
        resolve_user_path(trimmed)
    } else {
        let base = base_dir.trim().trim_matches('/');
        if base.is_empty() {
            resolve_user_path(trimmed)
        } else {
            let combined = format!("{}/{}", base, trimmed);
            resolve_user_path(&combined)
        }
    }
}

fn resolve_user_path_at(rt: &UserRuntime, dirfd: i32, raw: &str) -> Result<String, i64> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.contains('\0') {
        return Err(ENOENT);
    }
    if trimmed.starts_with('/') {
        return resolve_user_path(trimmed).ok_or(ENOENT);
    }
    if dirfd == AT_FDCWD {
        return resolve_path_with_base(&rt.cwd, trimmed).ok_or(ENOENT);
    }
    if dirfd < 0 {
        return Err(EBADF);
    }
    let Some(f) = get_open_file(rt, dirfd as u64) else {
        return Err(EBADF);
    };
    if !matches!(f.kind, OpenFileKind::Dir { .. }) {
        return Err(ENOTDIR);
    }
    let base = f.path.as_deref().unwrap_or("");
    resolve_path_with_base(base, trimmed).ok_or(ENOENT)
}

fn is_proc_self_exe(rt: &UserRuntime, norm: &str) -> bool {
    if norm == "proc/self/exe" {
        return true;
    }
    if let Some(rest) = norm.strip_prefix("proc/") {
        if let Some(pid_str) = rest.strip_suffix("/exe") {
            if let Ok(p) = pid_str.parse::<u32>() {
                return p == rt.pid;
            }
        }
    }
    false
}

fn check_tcc_file_access(app_id: &str, norm: &str) -> bool {
    let is_system_rt = norm.starts_with("disk/lib/")
        || norm.starts_with("disk/sdk/")
        || norm.starts_with("disk/bin/")
        || norm.starts_with("disk/opt/")
        || norm.starts_with("opt/")
        || norm.starts_with("disk/plugins/")
        || norm.starts_with("disk/fonts/")
        || norm.starts_with("disk/apps/")
        || norm.starts_with("etc/")
        || norm.starts_with("dev/");
    if is_system_rt {
        return true;
    }
    if norm.starts_with("usb/") && !crate::auth::keychain::tcc_enforce(app_id, "usb") {
        return false;
    }
    if norm.starts_with("home/")
        || norm.starts_with("disk/")
        || norm.starts_with("ext4/")
        || norm.starts_with("usb/")
    {
        return crate::auth::keychain::tcc_enforce(app_id, "files");
    }
    true
}

fn handle_sys_open_at(
    rt: &mut UserRuntime,
    dirfd: i32,
    path_ptr: u64,
    flags: u64,
    allow_write: bool,
) -> i64 {
    let Some(raw_path) = read_user_cstr(path_ptr, MAX_USER_PATH_LEN) else {
        return EFAULT;
    };
    let wants_write = (flags & (O_WRONLY | O_RDWR | O_CREAT | O_TRUNC | O_APPEND)) != 0;
    let has_creat = (flags & O_CREAT) != 0;
    let has_excl = (flags & O_EXCL) != 0;
    let is_append = (flags & O_APPEND) != 0;
    let fd_flags: u32 = if (flags & O_CLOEXEC) != 0 { 1 } else { 0 };
    let mut init_pos = 0usize;
    let tracked_path: Option<String>;
    let kind = if raw_path == "/dev/null" {
        tracked_path = Some(String::from("dev/null"));
        OpenFileKind::DevNull
    } else if raw_path == "/dev/urandom" || raw_path == "/dev/random" {
        tracked_path = Some(String::from("dev/urandom"));
        OpenFileKind::DevRandom
    } else if raw_path == "/dev/zero" {
        tracked_path = Some(String::from("dev/zero"));
        OpenFileKind::DevZero
    } else if wants_write {
        if !allow_write {
            return EACCES;
        }
        let norm = match resolve_user_path_at(rt, dirfd, &raw_path) {
            Ok(n) => n,
            Err(e) => return e,
        };
        if norm.is_empty() {
            return EISDIR;
        }
        if !check_tcc_file_access(&rt.app_id, &norm) {
            return EACCES;
        }
        let existed_dir = fs::is_dir(&norm);
        let existed_file = fs::file_size(&norm).is_some();
        let existed = existed_file || existed_dir;
        if has_creat && has_excl && existed {
            return EEXIST;
        }
        if existed_dir {
            return EISDIR;
        }
        let initial = if (flags & O_TRUNC) != 0 {
            if !has_creat && !existed_file {
                return ENOENT;
            }
            Vec::new()
        } else if let Some(existing) = fs::read(&norm) {
            if is_append {
                init_pos = existing.len();
            }
            existing
        } else if has_creat {
            Vec::new()
        } else {
            return ENOENT;
        };
        if !existed_file && has_creat {
            let _ = fs::write(&norm, &initial);
            notify_vfs_inotify(&norm, IN_CREATE, 0);
        } else if (flags & O_TRUNC) != 0 {
            let _ = fs::write(&norm, &initial);
            notify_vfs_inotify(&norm, IN_MODIFY, 0);
        }
        notify_vfs_inotify(&norm, IN_OPEN, 0);
        tracked_path = Some(norm.clone());
        OpenFileKind::WriteFile(WriteFileLock::new(norm, initial, init_pos, is_append))
    } else {
        let norm = match resolve_user_path_at(rt, dirfd, &raw_path) {
            Ok(n) => n,
            Err(e) => return e,
        };
        if !norm.is_empty() && !check_tcc_file_access(&rt.app_id, &norm) {
            return EACCES;
        }
        if norm.is_empty() || fs::is_dir(&norm) {
            notify_vfs_inotify(&norm, IN_OPEN | IN_ISDIR, 0);
            tracked_path = Some(norm.clone());
            OpenFileKind::Dir {
                entries: Arc::new(collect_dir_entries(&norm)),
            }
        } else if (flags & O_DIRECTORY) != 0 {
            return if fs::file_size(&norm).is_some() {
                ENOTDIR
            } else {
                ENOENT
            };
        } else if let Some(data) = fs::read(&norm) {
            notify_vfs_inotify(&norm, IN_OPEN, 0);
            tracked_path = Some(norm);
            OpenFileKind::Buffer(Arc::new(data))
        } else {
            return ENOENT;
        }
    };
    for (i, slot) in rt.files.iter_mut().enumerate() {
        if slot.is_none() {
            *slot = Some(OpenFile::with_meta(
                kind,
                init_pos,
                fd_flags,
                flags as u32,
                tracked_path,
            ));
            return (i + 3) as i64;
        }
    }
    EMFILE
}

fn write_linux_stat(buf_ptr: u64, mode: u32, size: u64, ino: u64) -> i64 {
    if !verify_user_write_range(buf_ptr, 144, 144) {
        return EFAULT;
    }
    let eff_ino = if ino == 0 { 1 } else { ino };
    let nlink: u64 = if (mode & 0o170000) == 0o040000 { 2 } else { 1 };
    unsafe {
        write_bytes(buf_ptr as *mut u8, 0, 144);
        *(buf_ptr as *mut u64) = 1; // st_dev
        *((buf_ptr + 8) as *mut u64) = eff_ino; // st_ino
        *((buf_ptr + 16) as *mut u64) = nlink; // st_nlink
        *((buf_ptr + 24) as *mut u32) = mode; // st_mode
        *((buf_ptr + 48) as *mut i64) = size as i64; // st_size
        *((buf_ptr + 56) as *mut i64) = 4096; // st_blksize
        *((buf_ptr + 64) as *mut i64) = ((size + 511) / 512) as i64; // st_blocks
    }
    0
}

fn write_linux_statx(
    statx_ptr: u64,
    mode: u32,
    size: u64,
    ino: u64,
    uid: u32,
    gid: u32,
) -> i64 {
    if !verify_user_write_range(statx_ptr, 256, 256) {
        return EFAULT;
    }
    let eff_ino = if ino == 0 { 1 } else { ino };
    let nlink: u32 = if (mode & 0o170000) == 0o040000 { 2 } else { 1 };
    let now_ns = realtime_now_ns();
    let ts = LinuxStatxTimestamp {
        tv_sec: (now_ns / 1_000_000_000) as i64,
        tv_nsec: (now_ns % 1_000_000_000) as u32,
        reserved: 0,
    };
    let stx = LinuxStatx {
        stx_mask: STATX_BASIC_STATS | STATX_BTIME,
        stx_blksize: 4096,
        stx_attributes: 0,
        stx_nlink: nlink,
        stx_uid: uid,
        stx_gid: gid,
        stx_mode: (mode & 0xFFFF) as u16,
        __spare0: 0,
        stx_ino: eff_ino,
        stx_size: size,
        stx_blocks: (size + 511) / 512,
        stx_attributes_mask: 0,
        stx_atime: ts,
        stx_btime: ts,
        stx_ctime: ts,
        stx_mtime: ts,
        stx_rdev_major: 0,
        stx_rdev_minor: 0,
        stx_dev_major: 0,
        stx_dev_minor: 1,
        stx_mnt_id: 1,
        stx_dio_mem_align: 0,
        stx_dio_offset_align: 0,
        __spare3: [0u64; 12],
    };
    unsafe {
        core::ptr::write_unaligned(statx_ptr as *mut LinuxStatx, stx);
    }
    0
}

fn resolve_stat_meta_fd(rt: &UserRuntime, fd: u64) -> Result<(u32, u64, u64), i64> {
    if fd < 3 && rt.stdio_redir[fd as usize].is_none() {
        let ino = match fd {
            0 => path_ino_fnv1a("/dev/tty0"),
            1 => path_ino_fnv1a("/dev/tty1"),
            _ => path_ino_fnv1a("/dev/tty2"),
        };
        return Ok((0o020666, 0, ino)); // S_IFCHR
    }
    let Some(f) = get_open_file(rt, fd) else {
        return Err(EBADF);
    };
    let path_ino = |fallback: &str| {
        f.path
            .as_deref()
            .map(|p| if p.is_empty() { path_ino_fnv1a("/") } else { path_ino_fnv1a(p) })
            .unwrap_or_else(|| path_ino_fnv1a(fallback))
    };
    match &f.kind {
        OpenFileKind::Buffer(b) => Ok((0o100444, b.len() as u64, path_ino("/anon_ro"))),
        OpenFileKind::WriteFile(wf) => {
            let (sz, ino) = wf.with_lock(|w| (w.buf.len() as u64, path_ino_fnv1a(&w.path)));
            Ok((0o100644, sz, ino))
        }
        OpenFileKind::Memfd(mid) => {
            let sz = rt.memfds.get(*mid).map_or(0, |m| m.data.len() as u64);
            let ino = 0x4D46_4400_0000_0000u64 | ((*mid as u64) + 1);
            Ok((0o100666, sz, ino))
        }
        OpenFileKind::Dir { .. } => Ok((0o040755, 0, path_ino("/"))),
        OpenFileKind::PipeRead(p) | OpenFileKind::PipeWrite(p) => {
            Ok((0o010600, 0, (Arc::as_ptr(p) as u64).max(1)))
        }
        OpenFileKind::UnixSocket(sid) => {
            let ino = 0x5558_0000_0000_0000u64 | ((*sid as u64) + 1);
            Ok((0o140777, 0, ino))
        }
        OpenFileKind::InetSocket(sock) => {
            let id = sock.with_lock(|s| s.sock_id);
            let ino = 0x494E_4554_0000_0000u64 | id;
            Ok((0o140777, 0, ino))
        }
        _ => Ok((0o020666, 0, path_ino("/dev/chr"))),
    }
}

fn resolve_stat_meta_at(
    rt: &UserRuntime,
    dirfd: i32,
    path_ptr: u64,
    nofollow: bool,
    flags: u64,
) -> Result<(u32, u64, u64), i64> {
    let Some(raw) = read_user_cstr(path_ptr, MAX_USER_PATH_LEN) else {
        return Err(EFAULT);
    };
    if raw.is_empty() && (flags & AT_EMPTY_PATH) != 0 {
        if dirfd < 0 {
            return Err(EBADF);
        }
        return resolve_stat_meta_fd(rt, dirfd as u64);
    }
    if raw == "/dev/null" || raw == "/dev/urandom" || raw == "/dev/random" || raw == "/dev/zero" {
        return Ok((0o020666, 0, path_ino_fnv1a(&raw)));
    }
    let norm = resolve_user_path_at(rt, dirfd, &raw)?;
    if is_proc_self_exe(rt, &norm) {
        if nofollow {
            return Ok((
                0o120777,
                rt.exe_path.len() as u64,
                path_ino_fnv1a("proc/self/exe"),
            ));
        }
        let exe_norm = resolve_user_path(&rt.exe_path).unwrap_or_default();
        let sz = fs::file_size(&exe_norm).unwrap_or(0) as u64;
        return Ok((0o100755, sz, path_ino_fnv1a(&exe_norm)));
    }
    if norm.is_empty() || fs::is_dir(&norm) {
        let ino = if norm.is_empty() {
            path_ino_fnv1a("/")
        } else {
            path_ino_fnv1a(&norm)
        };
        return Ok((0o040755, 0, ino));
    }
    for slot in rt.files.iter().flatten() {
        if let OpenFileKind::WriteFile(wf) = &slot.kind {
            if let Some(live_sz) = wf.with_lock(|w| {
                if w.path == norm {
                    Some(w.buf.len() as u64)
                } else {
                    None
                }
            }) {
                return Ok((0o100644, live_sz, path_ino_fnv1a(&norm)));
            }
        }
    }
    if let Some(sz) = fs::file_size(&norm) {
        return Ok((0o100644, sz as u64, path_ino_fnv1a(&norm)));
    }
    Err(ENOENT)
}

fn handle_sys_fstat(rt: &UserRuntime, fd: u64, stat_ptr: u64) -> i64 {
    match resolve_stat_meta_fd(rt, fd) {
        Ok((mode, size, ino)) => write_linux_stat(stat_ptr, mode, size, ino),
        Err(e) => e,
    }
}

fn handle_sys_stat_at(
    rt: &UserRuntime,
    dirfd: i32,
    path_ptr: u64,
    stat_ptr: u64,
    nofollow: bool,
    flags: u64,
) -> i64 {
    match resolve_stat_meta_at(rt, dirfd, path_ptr, nofollow, flags) {
        Ok((mode, size, ino)) => write_linux_stat(stat_ptr, mode, size, ino),
        Err(e) => e,
    }
}

fn handle_sys_statx(
    rt: &UserRuntime,
    dirfd: i32,
    path_ptr: u64,
    flags: u64,
    mask: u32,
    statx_ptr: u64,
) -> i64 {
    if (mask & STATX__RESERVED) != 0 {
        return EINVAL;
    }
    if !verify_user_write_range(statx_ptr, 256, 256) {
        return EFAULT;
    }
    let nofollow = (flags & AT_SYMLINK_NOFOLLOW) != 0;
    match resolve_stat_meta_at(rt, dirfd, path_ptr, nofollow, flags) {
        Ok((mode, size, ino)) => write_linux_statx(statx_ptr, mode, size, ino, rt.uid, rt.gid),
        Err(e) => e,
    }
}

fn handle_sys_access_at(rt: &UserRuntime, dirfd: i32, path_ptr: u64) -> i64 {
    let Some(raw) = read_user_cstr(path_ptr, MAX_USER_PATH_LEN) else {
        return EFAULT;
    };
    if raw == "/dev/null" || raw == "/dev/urandom" || raw == "/dev/random" || raw == "/dev/zero" {
        return 0;
    }
    let norm = match resolve_user_path_at(rt, dirfd, &raw) {
        Ok(n) => n,
        Err(e) => return e,
    };
    if norm.is_empty()
        || is_proc_self_exe(rt, &norm)
        || fs::is_dir(&norm)
        || fs::file_size(&norm).is_some()
    {
        0
    } else {
        ENOENT
    }
}

fn handle_sys_unlink_at(rt: &UserRuntime, dirfd: i32, path_ptr: u64, allow_write: bool) -> i64 {
    if !allow_write {
        return EACCES;
    }
    let Some(raw) = read_user_cstr(path_ptr, MAX_USER_PATH_LEN) else {
        return EFAULT;
    };
    let norm = match resolve_user_path_at(rt, dirfd, &raw) {
        Ok(n) => n,
        Err(e) => return e,
    };
    if norm.is_empty() {
        return EINVAL;
    }
    if !check_tcc_file_access(&rt.app_id, &norm) {
        return EACCES;
    }
    if fs::is_dir(&norm) {
        return EISDIR;
    }
    match fs::remove(&norm) {
        Ok(()) => {
            notify_vfs_inotify(&norm, IN_DELETE, 0);
            0
        }
        Err(_) => ENOENT,
    }
}

fn handle_sys_rename_at(
    rt: &UserRuntime,
    olddirfd: i32,
    old_ptr: u64,
    newdirfd: i32,
    new_ptr: u64,
    flags: u64,
    allow_write: bool,
) -> i64 {
    if !allow_write {
        return EACCES;
    }
    let Some(old_raw) = read_user_cstr(old_ptr, MAX_USER_PATH_LEN) else {
        return EFAULT;
    };
    let Some(new_raw) = read_user_cstr(new_ptr, MAX_USER_PATH_LEN) else {
        return EFAULT;
    };
    let old_norm = match resolve_user_path_at(rt, olddirfd, &old_raw) {
        Ok(n) => n,
        Err(e) => return e,
    };
    let new_norm = match resolve_user_path_at(rt, newdirfd, &new_raw) {
        Ok(n) => n,
        Err(e) => return e,
    };
    if old_norm.is_empty() || new_norm.is_empty() {
        return EINVAL;
    }
    if !check_tcc_file_access(&rt.app_id, &old_norm)
        || !check_tcc_file_access(&rt.app_id, &new_norm)
    {
        return EACCES;
    }
    if (flags & RENAME_NOREPLACE) != 0
        && (fs::file_size(&new_norm).is_some() || fs::is_dir(&new_norm))
    {
        return EEXIST;
    }
    let is_dir_flag = if fs::is_dir(&old_norm) { IN_ISDIR } else { 0 };
    match fs::rename(&old_norm, &new_norm) {
        Ok(()) => {
            let cookie = NEXT_INOTIFY_COOKIE.fetch_add(1, Ordering::Relaxed).max(1);
            notify_vfs_inotify(&old_norm, IN_MOVED_FROM | is_dir_flag, cookie);
            notify_vfs_inotify(&new_norm, IN_MOVED_TO | is_dir_flag, cookie);
            0
        }
        Err(_) => ENOENT,
    }
}

fn handle_sys_symlink_at(
    rt: &UserRuntime,
    target_ptr: u64,
    newdirfd: i32,
    linkpath_ptr: u64,
    allow_write: bool,
) -> i64 {
    if !allow_write {
        return EACCES;
    }
    let Some(target_raw) = read_user_cstr(target_ptr, MAX_USER_PATH_LEN) else {
        return EFAULT;
    };
    let Some(link_raw) = read_user_cstr(linkpath_ptr, MAX_USER_PATH_LEN) else {
        return EFAULT;
    };
    let link_norm = match resolve_user_path_at(rt, newdirfd, &link_raw) {
        Ok(n) => n,
        Err(e) => return e,
    };
    if target_raw.is_empty() || link_norm.is_empty() {
        return EINVAL;
    }
    if !check_tcc_file_access(&rt.app_id, &link_norm) {
        return EACCES;
    }
    if fs::file_size(&link_norm).is_some() || fs::is_dir(&link_norm) {
        return EEXIST;
    }
    let target_base = match link_norm.rsplit_once('/') {
        Some((parent, _)) => parent,
        None => "",
    };
    if let Some(target_norm) = resolve_path_with_base(target_base, &target_raw) {
        if let Some(data) = fs::read(&target_norm) {
            if fs::write(&link_norm, &data).is_ok() {
                notify_vfs_inotify(&link_norm, IN_CREATE, 0);
            }
        }
    }
    0
}

fn handle_sys_readlink_at(
    rt: &UserRuntime,
    dirfd: i32,
    path_ptr: u64,
    buf_ptr: u64,
    bufsiz: u64,
) -> i64 {
    if bufsiz == 0 {
        return EINVAL;
    }
    let Some(raw) = read_user_cstr(path_ptr, MAX_USER_PATH_LEN) else {
        return EFAULT;
    };
    let norm = match resolve_user_path_at(rt, dirfd, &raw) {
        Ok(n) => n,
        Err(e) => return e,
    };
    if is_proc_self_exe(rt, &norm) {
        let exe = rt.exe_path.as_bytes();
        let take = exe.len().min((bufsiz as usize).min(4096));
        if take > 0 && !verify_user_write_range(buf_ptr, take as u64, 4096) {
            return EFAULT;
        }
        if take > 0 {
            unsafe {
                copy_nonoverlapping(exe.as_ptr(), buf_ptr as *mut u8, take);
            }
        }
        return take as i64;
    }
    if norm.is_empty() || fs::is_dir(&norm) || fs::file_size(&norm).is_some() {
        EINVAL
    } else {
        ENOENT
    }
}

fn handle_sys_chdir(rt: &mut UserRuntime, path_ptr: u64) -> i64 {
    let Some(raw) = read_user_cstr(path_ptr, MAX_USER_PATH_LEN) else {
        return EFAULT;
    };
    let norm = match resolve_user_path_at(rt, AT_FDCWD, &raw) {
        Ok(n) => n,
        Err(e) => return e,
    };
    if norm.is_empty() || fs::is_dir(&norm) {
        rt.cwd = if norm.is_empty() {
            String::from("/")
        } else {
            format!("/{}", norm)
        };
        0
    } else if fs::file_size(&norm).is_some() {
        ENOTDIR
    } else {
        ENOENT
    }
}

fn handle_sys_fchdir(rt: &mut UserRuntime, fd: u64) -> i64 {
    let Some(f) = get_open_file(rt, fd) else {
        return EBADF;
    };
    if !matches!(f.kind, OpenFileKind::Dir { .. }) {
        return ENOTDIR;
    }
    let dir_path = f.path.as_deref().unwrap_or("").trim_matches('/');
    rt.cwd = if dir_path.is_empty() {
        String::from("/")
    } else {
        format!("/{}", dir_path)
    };
    0
}

fn handle_sys_getcwd(rt: &UserRuntime, buf_ptr: u64, size: u64) -> i64 {
    if size == 0 {
        return EINVAL;
    }
    let cwd_bytes = rt.cwd.as_bytes();
    let need = cwd_bytes.len() + 1;
    if (size as usize) < need {
        return ERANGE;
    }
    if !verify_user_write_range(buf_ptr, need as u64, 4096) {
        return EFAULT;
    }
    unsafe {
        copy_nonoverlapping(cwd_bytes.as_ptr(), buf_ptr as *mut u8, cwd_bytes.len());
        *((buf_ptr + cwd_bytes.len() as u64) as *mut u8) = 0;
    }
    need as i64
}

fn handle_sys_fchmodat(rt: &UserRuntime, dirfd: i32, path_ptr: u64) -> i64 {
    let Some(raw) = read_user_cstr(path_ptr, MAX_USER_PATH_LEN) else {
        return EFAULT;
    };
    let norm = match resolve_user_path_at(rt, dirfd, &raw) {
        Ok(n) => n,
        Err(e) => return e,
    };
    if norm.is_empty() || fs::is_dir(&norm) || fs::file_size(&norm).is_some() {
        notify_vfs_inotify(&norm, IN_ATTRIB, 0);
        0
    } else {
        ENOENT
    }
}

fn handle_sys_utimensat(rt: &UserRuntime, dirfd: i32, path_ptr: u64) -> i64 {
    if path_ptr == 0 {
        if dirfd < 0 || !is_valid_fd(rt, dirfd as u64) {
            return EBADF;
        }
        return 0;
    }
    let Some(raw) = read_user_cstr(path_ptr, MAX_USER_PATH_LEN) else {
        return EFAULT;
    };
    let norm = match resolve_user_path_at(rt, dirfd, &raw) {
        Ok(n) => n,
        Err(e) => return e,
    };
    if norm.is_empty() || fs::is_dir(&norm) || fs::file_size(&norm).is_some() {
        notify_vfs_inotify(&norm, IN_ATTRIB, 0);
        0
    } else {
        ENOENT
    }
}

fn write_linux_statfs(buf_ptr: u64) -> i64 {
    if !verify_user_write_range(buf_ptr, 120, 120) {
        return EFAULT;
    }
    unsafe {
        write_bytes(buf_ptr as *mut u8, 0, 120);
        *(buf_ptr as *mut i64) = 0x4d44; // f_type
        *((buf_ptr + 8) as *mut i64) = 4096; // f_bsize
        *((buf_ptr + 16) as *mut u64) = 65536; // f_blocks
        *((buf_ptr + 24) as *mut u64) = 32768; // f_bfree
        *((buf_ptr + 32) as *mut u64) = 32768; // f_bavail
        *((buf_ptr + 40) as *mut u64) = 65536; // f_files
        *((buf_ptr + 48) as *mut u64) = 32768; // f_ffree
        *((buf_ptr + 64) as *mut i64) = 255; // f_namelen
        *((buf_ptr + 72) as *mut i64) = 4096; // f_frsize
    }
    0
}

fn handle_sys_statfs(rt: &UserRuntime, path_ptr: u64, buf_ptr: u64) -> i64 {
    let Some(raw) = read_user_cstr(path_ptr, MAX_USER_PATH_LEN) else {
        return EFAULT;
    };
    let norm = match resolve_user_path_at(rt, AT_FDCWD, &raw) {
        Ok(n) => n,
        Err(e) => return e,
    };
    if norm.is_empty() || fs::is_dir(&norm) || fs::file_size(&norm).is_some() {
        write_linux_statfs(buf_ptr)
    } else {
        ENOENT
    }
}

fn handle_sys_fstatfs(rt: &UserRuntime, fd: u64, buf_ptr: u64) -> i64 {
    if !is_valid_fd(rt, fd) {
        return EBADF;
    }
    write_linux_statfs(buf_ptr)
}

fn collect_dir_entries(norm: &str) -> Vec<(String, u8)> {
    const DT_DIR: u8 = 4;
    const DT_REG: u8 = 8;
    let mut children: Vec<(String, u8)> = Vec::new();
    let prefix = if norm.is_empty() {
        String::new()
    } else {
        alloc::format!("{}/", norm)
    };
    let mut push_entry = |name: &str, dtype: u8| {
        if name.is_empty() || name == "." || name == ".." {
            return;
        }
        if let Some(existing) = children.iter_mut().find(|(n, _)| n == name) {
            if dtype == DT_DIR {
                existing.1 = DT_DIR;
            }
        } else {
            children.push((String::from(name), dtype));
        }
    };
    if norm.is_empty() {
        if fs::is_disk_mounted() {
            push_entry("disk", DT_DIR);
        }
        if fs::is_usb_mounted() {
            push_entry("usb", DT_DIR);
        }
        if fs::is_ext4_mounted() {
            push_entry("ext4", DT_DIR);
        }
        if fs::has_gcc_disk() {
            push_entry("opt", DT_DIR);
        }
    } else if norm == "opt" && fs::has_gcc_disk() {
        push_entry("gcc", DT_DIR);
    }
    for d in fs::list_dirs() {
        let trimmed = d.trim_matches('/');
        if norm.is_empty() {
            if let Some(seg) = trimmed.split('/').next() {
                push_entry(seg, DT_DIR);
            }
        } else if let Some(rest) = trimmed.strip_prefix(prefix.as_str()) {
            if let Some(seg) = rest.split('/').next() {
                push_entry(seg, DT_DIR);
            }
        }
    }
    let mut files = fs::list();
    if norm == "disk" || norm.starts_with("disk/") {
        files.extend(fs::list_disk());
    } else if norm == "usb" || norm.starts_with("usb/") {
        files.extend(fs::list_usb());
    } else if norm == "ext4" || norm.starts_with("ext4/") {
        files.extend(fs::list_ext4());
    } else if norm == "opt/gcc" || norm.starts_with("opt/gcc/") {
        files.extend(fs::list_gcc());
    }
    for f in files {
        let trimmed = f.name.trim_matches('/');
        let rel = if norm.is_empty() {
            Some(trimmed)
        } else {
            trimmed.strip_prefix(prefix.as_str())
        };
        if let Some(rest) = rel {
            if let Some((dir_seg, _)) = rest.split_once('/') {
                push_entry(dir_seg, DT_DIR);
            } else {
                push_entry(rest, DT_REG);
            }
        }
    }
    children.sort_by(|a, b| a.0.cmp(&b.0));
    let mut out = Vec::with_capacity(children.len() + 2);
    out.push((String::from("."), DT_DIR));
    out.push((String::from(".."), DT_DIR));
    out.extend(children);
    out
}

fn handle_sys_mkdir_at(rt: &UserRuntime, dirfd: i32, path_ptr: u64, allow_write: bool) -> i64 {
    if !allow_write {
        return EACCES;
    }
    let Some(raw) = read_user_cstr(path_ptr, MAX_USER_PATH_LEN) else {
        return EFAULT;
    };
    let norm = match resolve_user_path_at(rt, dirfd, &raw) {
        Ok(n) => n,
        Err(e) => return e,
    };
    if norm.is_empty() {
        return EEXIST;
    }
    if !check_tcc_file_access(&rt.app_id, &norm) {
        return EACCES;
    }
    if fs::is_dir(&norm) || fs::file_size(&norm).is_some() {
        return EEXIST;
    }
    match fs::mkdir(&norm) {
        Ok(()) => {
            notify_vfs_inotify(&norm, IN_CREATE | IN_ISDIR, 0);
            0
        }
        Err("Read-only kiosk mode") => EACCES,
        Err("File exists at path") => EEXIST,
        Err(_) => ENOENT,
    }
}

fn handle_sys_rmdir_at(rt: &UserRuntime, dirfd: i32, path_ptr: u64, allow_write: bool) -> i64 {
    if !allow_write {
        return EACCES;
    }
    let Some(raw) = read_user_cstr(path_ptr, MAX_USER_PATH_LEN) else {
        return EFAULT;
    };
    let norm = match resolve_user_path_at(rt, dirfd, &raw) {
        Ok(n) => n,
        Err(e) => return e,
    };
    if norm.is_empty() {
        return EINVAL;
    }
    if !check_tcc_file_access(&rt.app_id, &norm) {
        return EACCES;
    }
    if !fs::is_dir(&norm) && fs::file_size(&norm).is_some() {
        return ENOTDIR;
    }
    match fs::rmdir(&norm) {
        Ok(()) => {
            notify_vfs_inotify(&norm, IN_DELETE | IN_ISDIR, 0);
            0
        }
        Err("Directory not empty") => ENOTEMPTY,
        Err("Directory not found") => ENOENT,
        Err(_) => EINVAL,
    }
}

fn handle_sys_getdents64(rt: &mut UserRuntime, fd: u64, dirp: u64, count: u64) -> i64 {
    if (fd as usize) >= 3 + MAX_OPEN_FDS {
        return EBADF;
    }
    if count == 0 {
        return 0;
    }
    let max_bytes = count.min(65536);
    if !verify_user_write_range(dirp, max_bytes, 65536) {
        return EFAULT;
    }
    let Some(OpenFile { kind: OpenFileKind::Dir { entries }, pos, path, .. }) =
        get_open_file_mut(rt, fd)
    else {
        return if get_open_file(rt, fd).is_some() {
            ENOTDIR
        } else {
            EBADF
        };
    };
    let dir_prefix = path.as_deref().unwrap_or("").trim_matches('/');
    let mut written = 0usize;
    let cap = max_bytes as usize;
    while *pos < entries.len() {
        let (name, dtype) = &entries[*pos];
        let name_bytes = name.as_bytes();
        let reclen = (19 + name_bytes.len() + 1 + 7) & !7;
        if written + reclen > cap {
            if written == 0 {
                return EINVAL;
            }
            break;
        }
        let d_ino = if name == "." {
            if dir_prefix.is_empty() {
                path_ino_fnv1a("/")
            } else {
                path_ino_fnv1a(dir_prefix)
            }
        } else if name == ".." {
            match dir_prefix.rsplit_once('/') {
                Some((parent, _)) if !parent.is_empty() => path_ino_fnv1a(parent),
                _ => path_ino_fnv1a("/"),
            }
        } else if dir_prefix.is_empty() {
            path_ino_fnv1a(name)
        } else {
            let full = format!("{}/{}", dir_prefix, name);
            path_ino_fnv1a(&full)
        };
        let base = (dirp as usize + written) as *mut u8;
        let next_pos = *pos + 1;
        unsafe {
            write_bytes(base, 0, reclen);
            (base as *mut u64).write_unaligned(d_ino);
            (base.add(8) as *mut i64).write_unaligned(next_pos as i64);
            (base.add(16) as *mut u16).write_unaligned(reclen as u16);
            base.add(18).write(*dtype);
            copy_nonoverlapping(name_bytes.as_ptr(), base.add(19), name_bytes.len());
        }
        *pos = next_pos;
        written += reclen;
    }
    written as i64
}

fn handle_sys_lseek(rt: &mut UserRuntime, fd: u64, offset: i64, whence: u64) -> i64 {
    if (fd as usize) >= 3 + MAX_OPEN_FDS {
        return EBADF;
    }
    let kind_opt = get_open_file(rt, fd).map(|f| f.kind.clone());
    match kind_opt {
        Some(OpenFileKind::Memfd(mid)) => {
            let m_len = rt.memfds.get(mid).map_or(0, |m| m.data.len());
            let Some(f) = get_open_file_mut(rt, fd) else {
                return EBADF;
            };
            let base: i64 = match whence {
                0 => 0,
                1 => f.pos as i64,
                2 => m_len as i64,
                _ => return EINVAL,
            };
            let next = base.saturating_add(offset);
            if next < 0 {
                return EINVAL;
            }
            f.pos = next as usize;
            f.pos as i64
        }
        Some(OpenFileKind::Buffer(buf)) => {
            let buf_len = buf.len();
            let Some(f) = get_open_file_mut(rt, fd) else {
                return EBADF;
            };
            let base: i64 = match whence {
                0 => 0,
                1 => f.pos as i64,
                2 => buf_len as i64,
                _ => return EINVAL,
            };
            let next = base.saturating_add(offset);
            if next < 0 {
                return EINVAL;
            }
            f.pos = (next as usize).min(buf_len);
            f.pos as i64
        }
        Some(OpenFileKind::WriteFile(wf)) => wf.with_lock(|w| {
            let base: i64 = match whence {
                0 => 0,
                1 => w.pos as i64,
                2 => w.buf.len() as i64,
                _ => return EINVAL,
            };
            let next = base.saturating_add(offset);
            if next < 0 {
                return EINVAL;
            }
            w.pos = next as usize;
            w.pos as i64
        }),
        Some(OpenFileKind::Dir { entries }) => {
            let dir_len = entries.len();
            let Some(f) = get_open_file_mut(rt, fd) else {
                return EBADF;
            };
            let base: i64 = match whence {
                0 => 0,
                1 => f.pos as i64,
                2 => dir_len as i64,
                _ => return EINVAL,
            };
            let next = base.saturating_add(offset);
            if next < 0 {
                return EINVAL;
            }
            f.pos = (next as usize).min(dir_len);
            f.pos as i64
        }
        _ => EBADF,
    }
}

fn handle_sys_brk(rt: &mut UserRuntime, req: u64) -> i64 {
    if req == 0 {
        return rt.brk_cur as i64;
    }
    if req < rt.brk_base || req > rt.brk_base.saturating_add(USER_MAX_DYNAMIC_BYTES) {
        return rt.brk_cur as i64;
    }
    if req > rt.brk_cur {
        let old_page = (rt.brk_cur + PAGE_SIZE - 1) & !(PAGE_SIZE - 1);
        let new_page = (req + PAGE_SIZE - 1) & !(PAGE_SIZE - 1);
        if new_page > old_page && rt.map_range(old_page, new_page).is_err() {
            return rt.brk_cur as i64;
        }
    }
    rt.brk_cur = req;
    rt.brk_cur as i64
}

fn handle_sys_mmap(
    rt: &mut UserRuntime,
    addr: u64,
    len: u64,
    prot: u64,
    flags: u64,
    fd: i64,
    offset: u64,
) -> i64 {
    if len == 0 {
        return EINVAL;
    }
    let aligned_len = (len + PAGE_SIZE - 1) & !(PAGE_SIZE - 1);
    if aligned_len == 0 || aligned_len > USER_MAX_DYNAMIC_BYTES {
        return ENOMEM;
    }
    let writable = (prot & PROT_WRITE) != 0;
    let executable = (prot & PROT_EXEC) != 0;
    let is_anon = (flags & MAP_ANONYMOUS) != 0;
    let is_fixed = (flags & MAP_FIXED) != 0 && addr >= PAGE_SIZE && (addr & (PAGE_SIZE - 1)) == 0;
    let target = if is_fixed {
        addr
    } else {
        let base = rt.mmap_next;
        rt.mmap_next = base.saturating_add(aligned_len);
        base
    };

    if !is_anon {
        if fd < 0 || (fd as usize) >= 3 + MAX_OPEN_FDS {
            return EBADF;
        }
        let f_kind = match get_open_file(rt, fd as u64) {
            Some(f) => f.kind.clone(),
            None => return EBADF,
        };
        if let OpenFileKind::IoUring(uid) = f_kind {
            return handle_io_uring_mmap(rt, uid, target, aligned_len, writable, offset);
        }
        let src_bytes: Vec<u8> = match f_kind {
            OpenFileKind::Buffer(buf) => (*buf).clone(),
            OpenFileKind::WriteFile(wf) => wf.with_lock(|w| w.buf.clone()),
            OpenFileKind::Memfd(mid) => {
                let Some(m) = rt.memfds.get(mid) else {
                    return EBADF;
                };
                if (flags & MAP_SHARED) != 0 && writable && (m.seals & F_SEAL_WRITE) != 0 {
                    return EPERM;
                }
                m.data.clone()
            }
            _ => return EINVAL,
        };
        if rt.map_range_perms(target, target.saturating_add(aligned_len), writable, executable).is_err() {
            return ENOMEM;
        }
        let off_usize = offset as usize;
        if off_usize < src_bytes.len() {
            let avail = (src_bytes.len() - off_usize).min(len as usize);
            let hhdm = vmm::hhdm_offset();
            let us = unsafe { &*rt.user_space };
            let mut copied = 0usize;
            while copied < avail {
                let va = target + copied as u64;
                if let Some(phys) = us.translate_user(va) {
                    let page_rem = (PAGE_SIZE - (va & (PAGE_SIZE - 1))) as usize;
                    let chunk = page_rem.min(avail - copied);
                    unsafe {
                        copy_nonoverlapping(
                            src_bytes.as_ptr().add(off_usize + copied),
                            (phys + hhdm) as *mut u8,
                            chunk,
                        );
                    }
                    copied += chunk;
                } else {
                    break;
                }
            }
        }
        TOTAL_FILE_MMAPS.fetch_add(1, Ordering::Relaxed);
        serial_println!(
            "[wmos] mmap file ok fd={} off={} len={} addr={:#x}",
            fd,
            offset,
            len,
            target
        );
        return target as i64;
    }

    // Demand-paged lazy anonymous VMA for non-fixed allocations >= 16 KiB (real hardware #PF fault-in!)
    if !is_fixed && aligned_len >= 4 * PAGE_SIZE && rt.vmas.len() < 512 {
        rt.vmas.push(UserVma {
            start: target,
            end: target.saturating_add(aligned_len),
            writable,
            executable,
        });
        return target as i64;
    }

    if rt.map_range_perms(target, target.saturating_add(aligned_len), writable, executable).is_err() {
        return ENOMEM;
    }
    if is_fixed {
        unsafe {
            write_bytes(target as *mut u8, 0, aligned_len as usize);
        }
    }
    target as i64
}

fn handle_sys_mprotect(rt: &mut UserRuntime, addr: u64, len: u64, prot: u64) -> i64 {
    if (addr & (PAGE_SIZE - 1)) != 0 || addr >= USER_ADDR_LIMIT {
        return EINVAL;
    }
    if len == 0 {
        return 0;
    }
    let aligned = (len + PAGE_SIZE - 1) & !(PAGE_SIZE - 1);
    let end = addr.saturating_add(aligned);
    let writable = (prot & PROT_WRITE) != 0;
    let executable = (prot & PROT_EXEC) != 0;
    let mut updated_vmas: Vec<UserVma> = Vec::with_capacity(rt.vmas.len() + 2);
    for v in rt.vmas.iter().copied() {
        if v.end <= addr || v.start >= end {
            updated_vmas.push(v);
            continue;
        }
        if v.start < addr {
            updated_vmas.push(UserVma {
                start: v.start,
                end: addr,
                writable: v.writable,
                executable: v.executable,
            });
        }
        updated_vmas.push(UserVma {
            start: v.start.max(addr),
            end: v.end.min(end),
            writable,
            executable,
        });
        if v.end > end {
            updated_vmas.push(UserVma {
                start: end,
                end: v.end,
                writable: v.writable,
                executable: v.executable,
            });
        }
    }
    rt.vmas = updated_vmas;
    let us = unsafe { &mut *rt.user_space };
    let mut page = addr;
    while page < end {
        us.protect_user_page(page, writable, executable);
        page += PAGE_SIZE;
    }
    0
}

fn handle_sys_munmap(rt: &mut UserRuntime, addr: u64, len: u64) -> i64 {
    if len == 0 || (addr & (PAGE_SIZE - 1)) != 0 || addr >= USER_ADDR_LIMIT {
        return EINVAL;
    }
    let aligned = (len + PAGE_SIZE - 1) & !(PAGE_SIZE - 1);
    let end = addr.saturating_add(aligned);
    let mut remaining_vmas: Vec<UserVma> = Vec::with_capacity(rt.vmas.len() + 1);
    for v in rt.vmas.iter().copied() {
        if v.end <= addr || v.start >= end {
            remaining_vmas.push(v);
            continue;
        }
        if v.start < addr {
            remaining_vmas.push(UserVma {
                start: v.start,
                end: addr,
                writable: v.writable,
                executable: v.executable,
            });
        }
        if v.end > end {
            remaining_vmas.push(UserVma {
                start: end,
                end: v.end,
                writable: v.writable,
                executable: v.executable,
            });
        }
    }
    rt.vmas = remaining_vmas;
    let us = unsafe { &mut *rt.user_space };
    let mut page = addr;
    while page < end {
        us.unmap_user_page(page);
        page += PAGE_SIZE;
    }
    0
}

fn handle_sys_mremap(rt: &mut UserRuntime, old_addr: u64, old_size: u64, new_size: u64) -> i64 {
    if old_addr == 0 || new_size == 0 {
        return EINVAL;
    }
    let new_addr = handle_sys_mmap(rt, 0, new_size, PROT_WRITE, MAP_ANONYMOUS, -1, 0);
    if new_addr < 0 {
        return new_addr;
    }
    let copy_len = old_size.min(new_size);
    if copy_len > 0 && verify_user_range(old_addr, copy_len, USER_MAX_DYNAMIC_BYTES) {
        if verify_user_range(new_addr as u64, copy_len, USER_MAX_DYNAMIC_BYTES) {
            unsafe {
                copy_nonoverlapping(old_addr as *const u8, new_addr as *mut u8, copy_len as usize);
            }
        }
    }
    new_addr
}

fn handle_sys_clock_gettime(clk_id: u64, ts_ptr: u64) -> i64 {
    if !verify_user_write_range(ts_ptr, 16, 16) {
        return EFAULT;
    }
    let now_ns = match clk_id {
        0 => realtime_now_ns(),
        _ => monotonic_now_ns(),
    };
    let sec = (now_ns / 1_000_000_000) as i64;
    let nsec = (now_ns % 1_000_000_000) as i64;
    unsafe {
        *(ts_ptr as *mut i64) = sec;
        *((ts_ptr + 8) as *mut i64) = nsec;
    }
    0
}

fn handle_sys_clock_getres(ts_ptr: u64) -> i64 {
    if ts_ptr != 0 {
        if !verify_user_write_range(ts_ptr, 16, 16) {
            return EFAULT;
        }
        let nsec_res = (1_000_000_000u64 / pit::HZ) as i64;
        unsafe {
            *(ts_ptr as *mut i64) = 0;
            *((ts_ptr + 8) as *mut i64) = nsec_res;
        }
    }
    0
}

fn handle_sys_nanosleep(
    rt: &mut UserRuntime,
    regs: &mut SyscallRegs,
    req_ptr: u64,
    rem_ptr: u64,
) -> i64 {
    if req_ptr == 0 || !verify_user_range(req_ptr, 16, 16) {
        return EFAULT;
    }
    let tv_sec = unsafe { *(req_ptr as *const i64) };
    let tv_nsec = unsafe { *((req_ptr + 8) as *const i64) };
    if tv_sec < 0 || tv_nsec < 0 || tv_nsec >= 1_000_000_000 {
        return EINVAL;
    }
    if rem_ptr != 0 {
        if !verify_user_write_range(rem_ptr, 16, 16) {
            return EFAULT;
        }
        unsafe {
            *(rem_ptr as *mut i64) = 0;
            *((rem_ptr + 8) as *mut i64) = 0;
        }
    }
    if let Some(next_rax) =
        switch_to_next_runnable_thread(rt, regs, 0, UserThreadState::Runnable)
    {
        return next_rax;
    }
    task::yield_now();
    0
}

fn handle_sys_gettimeofday(tv_ptr: u64) -> i64 {
    if !verify_user_write_range(tv_ptr, 16, 16) {
        return EFAULT;
    }
    let now_ns = realtime_now_ns();
    let sec = (now_ns / 1_000_000_000) as i64;
    let usec = ((now_ns % 1_000_000_000) / 1_000) as i64;
    unsafe {
        *(tv_ptr as *mut i64) = sec;
        *((tv_ptr + 8) as *mut i64) = usec;
    }
    0
}

fn alloc_fd_slot(rt: &mut UserRuntime, file: OpenFile) -> Option<usize> {
    for (i, slot) in rt.files.iter_mut().enumerate() {
        if slot.is_none() {
            *slot = Some(file);
            return Some(i + 3);
        }
    }
    None
}

fn release_open_file(rt: &mut UserRuntime, old: OpenFile) {
    match old.kind {
        OpenFileKind::WriteFile(wf) => {
            let (flush_opt, notify_close_path) = wf.with_lock(|w| {
                w.refs = w.refs.saturating_sub(1);
                let flush = if w.dirty {
                    w.dirty = false;
                    Some((w.path.clone(), w.buf.clone()))
                } else {
                    None
                };
                let notify = if w.refs == 0 {
                    Some(w.path.clone())
                } else {
                    None
                };
                (flush, notify)
            });
            if let Some((path, buf)) = flush_opt {
                let _ = fs::write(&path, &buf);
            }
            if let Some(path) = notify_close_path {
                notify_vfs_inotify(&path, IN_CLOSE_WRITE, 0);
            }
        }
        OpenFileKind::Buffer(_) => {
            if let Some(p) = old.path.as_deref() {
                notify_vfs_inotify(p, IN_CLOSE_NOWRITE, 0);
            }
        }
        OpenFileKind::Dir { .. } => {
            if let Some(p) = old.path.as_deref() {
                notify_vfs_inotify(p, IN_CLOSE_NOWRITE | IN_ISDIR, 0);
            }
        }
        OpenFileKind::PipeRead(pipe) => {
            pipe.with_lock(|ch| {
                ch.readers = ch.readers.saturating_sub(1);
            });
        }
        OpenFileKind::PipeWrite(pipe) => {
            pipe.with_lock(|ch| {
                ch.writers = ch.writers.saturating_sub(1);
            });
        }
        OpenFileKind::UnixSocket(sid) => {
            let drained_scm: Vec<Vec<OpenFile>> = if let Some(s) = rt.unix_socks.get_mut(sid) {
                s.closed = true;
                s.listening = false;
                s.bound_path = None;
                s.scm_queue.drain(..).collect()
            } else {
                Vec::new()
            };
            for batch in drained_scm {
                for f in batch {
                    release_open_file(rt, f);
                }
            }
        }
        OpenFileKind::NetlinkSocket(nid) => {
            if let Some(nl) = rt.netlink_socks.get_mut(nid) {
                nl.closed = true;
                nl.rx_queue.clear();
                if let Some(pslot) = nl.proc_slot.take() {
                    with_netlink_proc(|rows, _| {
                        if pslot < MAX_NETLINK_PROC_ROWS {
                            rows[pslot] = NetlinkProcRow::empty();
                        }
                    });
                }
            }
        }
        OpenFileKind::InetSocket(sock) => {
            let (should_close, sock_id, tx_opt, bridge_id, pending) = sock.with_lock(|s| {
                s.refs = s.refs.saturating_sub(1);
                if s.refs > 0 {
                    return (false, 0, None, None, Vec::new());
                }
                s.state = InetSockState::Closed;
                s.shut_rd = true;
                s.shut_wr = true;
                let drained: Vec<Arc<InetSocketLock>> = s.pending_accept.drain(..).collect();
                (true, s.sock_id, s.tx.clone(), s.bridge_id.take(), drained)
            });
            if should_close {
                inet_unregister_sock(sock_id);
                if let Some(tx) = tx_opt {
                    tx.with_lock(|ti| {
                        ti.write_closed = true;
                    });
                }
                for child in pending {
                    let child_tx = child.with_lock(|cs| {
                        cs.state = InetSockState::Closed;
                        cs.tx.clone()
                    });
                    if let Some(ctx) = child_tx {
                        ctx.with_lock(|ti| {
                            ti.write_closed = true;
                        });
                    }
                }
                if let Some(bid) = bridge_id {
                    let _ = crate::net::sock::close(bid);
                }
            }
        }
        OpenFileKind::Memfd(mid) => {
            if let Some(m) = rt.memfds.get_mut(mid) {
                m.ref_count = m.ref_count.saturating_sub(1);
                if m.ref_count == 0 {
                    m.data.clear();
                }
            }
        }
        OpenFileKind::Inotify(iid) => {
            inotify_dec_ref(iid);
        }
        OpenFileKind::EventFd(eid) => {
            if let Some(e) = rt.eventfds.get_mut(eid) {
                e.ref_count = e.ref_count.saturating_sub(1);
            }
        }
        OpenFileKind::SignalFd(sid) => {
            if let Some(s) = rt.signalfds.get_mut(sid) {
                s.ref_count = s.ref_count.saturating_sub(1);
            }
        }
        OpenFileKind::TimerFd(tid) => {
            if let Some(t) = rt.timerfds.get_mut(tid) {
                t.ref_count = t.ref_count.saturating_sub(1);
                if t.ref_count == 0 {
                    t.armed = false;
                }
            }
        }
        OpenFileKind::IoUring(uid) => {
            if uid < MAX_IO_URING_RINGS {
                let should_drop = match &mut rt.io_urings[uid] {
                    Some(ring) => {
                        ring.ref_count = ring.ref_count.saturating_sub(1);
                        ring.ref_count == 0
                    }
                    None => false,
                };
                if should_drop {
                    if let Some(mut ring) = rt.io_urings[uid].take() {
                        ring.release_frames();
                    }
                }
            }
        }
        _ => {}
    }
}

fn close_fd_slot(rt: &mut UserRuntime, fd: u64) {
    if let Some(old) = take_open_file(rt, fd) {
        release_open_file(rt, old);
    }
}

fn handle_sys_pipe2(rt: &mut UserRuntime, fds_ptr: u64, flags: u64) -> i64 {
    if (flags & !(O_CLOEXEC | O_NONBLOCK)) != 0 {
        return EINVAL;
    }
    if !verify_user_write_range(fds_ptr, 8, 8) {
        return EFAULT;
    }
    let fd_flags: u32 = if (flags & O_CLOEXEC) != 0 { 1 } else { 0 };
    let pipe = PipeLock::new();
    let Some(rfd) = alloc_fd_slot(
        rt,
        OpenFile::with_meta(
            OpenFileKind::PipeRead(Arc::clone(&pipe)),
            0,
            fd_flags,
            flags as u32,
            None,
        ),
    ) else {
        return EMFILE;
    };
    let Some(wfd) = alloc_fd_slot(
        rt,
        OpenFile::with_meta(
            OpenFileKind::PipeWrite(pipe),
            0,
            fd_flags,
            flags as u32,
            None,
        ),
    ) else {
        close_fd_slot(rt, rfd as u64);
        return EMFILE;
    };
    unsafe {
        *(fds_ptr as *mut i32) = rfd as i32;
        *((fds_ptr + 4) as *mut i32) = wfd as i32;
    }
    0
}

fn bump_cloned_open_file_refs(rt: &mut UserRuntime, f: &OpenFile) {
    match &f.kind {
        OpenFileKind::PipeRead(pipe) => {
            pipe.with_lock(|ch| {
                ch.readers = ch.readers.saturating_add(1);
            });
        }
        OpenFileKind::PipeWrite(pipe) => {
            pipe.with_lock(|ch| {
                ch.writers = ch.writers.saturating_add(1);
            });
        }
        OpenFileKind::InetSocket(sock) => {
            sock.inc_ref();
        }
        OpenFileKind::WriteFile(wf) => {
            wf.with_lock(|w| {
                w.refs = w.refs.saturating_add(1);
            });
        }
        OpenFileKind::Memfd(mid) => {
            if let Some(m) = rt.memfds.get_mut(*mid) {
                m.ref_count = m.ref_count.saturating_add(1);
            }
        }
        OpenFileKind::Inotify(iid) => {
            inotify_inc_ref(*iid);
        }
        OpenFileKind::EventFd(eid) => {
            if let Some(e) = rt.eventfds.get_mut(*eid) {
                e.ref_count = e.ref_count.saturating_add(1);
            }
        }
        OpenFileKind::SignalFd(sid) => {
            if let Some(s) = rt.signalfds.get_mut(*sid) {
                s.ref_count = s.ref_count.saturating_add(1);
            }
        }
        OpenFileKind::TimerFd(tid) => {
            if let Some(t) = rt.timerfds.get_mut(*tid) {
                t.ref_count = t.ref_count.saturating_add(1);
            }
        }
        OpenFileKind::IoUring(uid) => {
            if let Some(Some(ring)) = rt.io_urings.get_mut(*uid) {
                ring.ref_count = ring.ref_count.saturating_add(1);
            }
        }
        _ => {}
    }
}

fn clone_fd_entry(rt: &mut UserRuntime, oldfd: u64) -> Option<OpenFile> {
    if oldfd < 3 {
        if let Some(existing) = rt.stdio_redir[oldfd as usize].clone() {
            let mut cloned = existing;
            cloned.fd_flags &= !1;
            bump_cloned_open_file_refs(rt, &cloned);
            return Some(cloned);
        }
        return if oldfd == 0 {
            Some(OpenFile::new(OpenFileKind::StdinDup, 0))
        } else {
            Some(OpenFile::new(OpenFileKind::StdoutDup, 0))
        };
    }
    if (oldfd as usize) >= 3 + MAX_OPEN_FDS {
        return None;
    }
    let mut cloned = rt.files[(oldfd as usize) - 3].clone()?;
    cloned.fd_flags &= !1;
    bump_cloned_open_file_refs(rt, &cloned);
    Some(cloned)
}

fn clone_fd_for_fork(f: &OpenFile) -> Option<OpenFile> {
    match &f.kind {
        OpenFileKind::Buffer(_)
        | OpenFileKind::Dir { .. }
        | OpenFileKind::DevNull
        | OpenFileKind::DevRandom
        | OpenFileKind::DevZero
        | OpenFileKind::StdinDup
        | OpenFileKind::StdoutDup => Some(f.clone()),
        OpenFileKind::WriteFile(wf) => {
            wf.with_lock(|w| {
                w.refs = w.refs.saturating_add(1);
            });
            Some(f.clone())
        }
        OpenFileKind::PipeRead(pipe) => {
            pipe.with_lock(|ch| {
                ch.readers = ch.readers.saturating_add(1);
            });
            Some(f.clone())
        }
        OpenFileKind::PipeWrite(pipe) => {
            pipe.with_lock(|ch| {
                ch.writers = ch.writers.saturating_add(1);
            });
            Some(f.clone())
        }
        OpenFileKind::Inotify(iid) => {
            inotify_inc_ref(*iid);
            Some(f.clone())
        }
        OpenFileKind::InetSocket(sock) => {
            sock.inc_ref();
            Some(f.clone())
        }
        _ => None,
    }
}

fn handle_sys_dup(rt: &mut UserRuntime, oldfd: u64) -> i64 {
    let Some(cloned) = clone_fd_entry(rt, oldfd) else {
        return EBADF;
    };
    match alloc_fd_slot(rt, cloned) {
        Some(newfd) => newfd as i64,
        None => EMFILE,
    }
}

fn handle_sys_dup2(rt: &mut UserRuntime, oldfd: u64, newfd: u64) -> i64 {
    if !is_valid_fd(rt, oldfd) {
        return EBADF;
    }
    if (newfd as usize) >= 3 + MAX_OPEN_FDS {
        return EBADF;
    }
    if oldfd == newfd {
        return newfd as i64;
    }
    let Some(cloned) = clone_fd_entry(rt, oldfd) else {
        return EBADF;
    };
    close_fd_slot(rt, newfd);
    if newfd < 3 {
        rt.stdio_redir[newfd as usize] = Some(cloned);
    } else {
        rt.files[(newfd as usize) - 3] = Some(cloned);
    }
    newfd as i64
}

fn handle_sys_dup3(rt: &mut UserRuntime, oldfd: u64, newfd: u64, flags: u64) -> i64 {
    if oldfd == newfd || (flags & !O_CLOEXEC) != 0 {
        return EINVAL;
    }
    if !is_valid_fd(rt, oldfd) || (newfd as usize) >= 3 + MAX_OPEN_FDS {
        return EBADF;
    }
    let Some(mut cloned) = clone_fd_entry(rt, oldfd) else {
        return EBADF;
    };
    if (flags & O_CLOEXEC) != 0 {
        cloned.fd_flags |= 1;
    }
    close_fd_slot(rt, newfd);
    if newfd < 3 {
        rt.stdio_redir[newfd as usize] = Some(cloned);
    } else {
        rt.files[(newfd as usize) - 3] = Some(cloned);
    }
    newfd as i64
}

fn handle_sys_getrusage(usage_ptr: u64) -> i64 {
    if !verify_user_write_range(usage_ptr, 144, 144) {
        return EFAULT;
    }
    let ticks = pit::ticks();
    let sec = (ticks / pit::HZ) as i64;
    let usec = ((ticks % pit::HZ) * 1_000_000 / pit::HZ) as i64;
    unsafe {
        write_bytes(usage_ptr as *mut u8, 0, 144);
        *(usage_ptr as *mut i64) = sec;
        *((usage_ptr + 8) as *mut i64) = usec;
    }
    0
}

fn handle_sys_times(tms_ptr: u64) -> i64 {
    let ticks = pit::ticks() as i64;
    if tms_ptr != 0 {
        if !verify_user_write_range(tms_ptr, 32, 32) {
            return EFAULT;
        }
        unsafe {
            write_bytes(tms_ptr as *mut u8, 0, 32);
            *(tms_ptr as *mut i64) = ticks;
        }
    }
    ticks
}

fn rlimit_for_resource(resource: u64) -> (u64, u64) {
    match resource {
        3 => (8 * 1024 * 1024, 8 * 1024 * 1024), // RLIMIT_STACK = 8 MiB
        6 => (128, 128),                         // RLIMIT_NPROC = 128
        7 => (MAX_OPEN_FDS as u64, MAX_OPEN_FDS as u64), // RLIMIT_NOFILE = 128
        9 => (512 * 1024 * 1024, 512 * 1024 * 1024), // RLIMIT_AS = 512 MiB
        _ => (256 * 1024 * 1024, 256 * 1024 * 1024),
    }
}

fn handle_sys_wait4(rt: &UserRuntime, target_pid: i32, status_ptr: u64, rusage_ptr: u64) -> i64 {
    let Some((pid, code)) = proc::wait_child(target_pid, rt.pid) else {
        return ECHILD;
    };
    if status_ptr != 0 {
        if !verify_user_write_range(status_ptr, 4, 4) {
            return EFAULT;
        }
        let wstatus: i32 = if code < 0 {
            ((-code) as i32) & 0x7F
        } else {
            ((code as i32) & 0xFF) << 8
        };
        unsafe {
            *(status_ptr as *mut i32) = wstatus;
        }
    }
    if rusage_ptr != 0 {
        let _ = handle_sys_getrusage(rusage_ptr);
    }
    pid as i64
}

fn handle_sys_waitid(
    rt: &UserRuntime,
    idtype: u64,
    id: u64,
    infop: u64,
    options: u64,
    rusage_ptr: u64,
) -> i64 {
    const P_ALL: u64 = 0;
    const P_PID: u64 = 1;
    const P_PGID: u64 = 2;
    const WNOWAIT: u64 = 0x0100_0000;

    let target_pid: i32 = match idtype {
        P_ALL => -1,
        P_PID => id as i32,
        P_PGID => {
            if id == 0 {
                -1
            } else {
                -(id as i32)
            }
        }
        _ => return EINVAL,
    };
    let consume = (options & WNOWAIT) == 0;
    let Some((pid, code)) = proc::wait_child_ex(target_pid, rt.pid, consume) else {
        return ECHILD;
    };
    if infop != 0 {
        if !verify_user_write_range(infop, 128, 128) {
            return EFAULT;
        }
        let si_code: i32 = if code < 0 { 2 } else { 1 }; // CLD_KILLED / CLD_EXITED
        let si_status: i32 = if code < 0 {
            (-code) as i32
        } else {
            (code as i32) & 0xFF
        };
        unsafe {
            write_bytes(infop as *mut u8, 0, 128);
            *(infop as *mut i32) = 17; // SIGCHLD
            *((infop + 8) as *mut i32) = si_code;
            *((infop + 16) as *mut i32) = pid as i32;
            *((infop + 20) as *mut u32) = rt.uid;
            *((infop + 24) as *mut i32) = si_status;
        }
    }
    if rusage_ptr != 0 {
        let _ = handle_sys_getrusage(rusage_ptr);
    }
    0
}

fn handle_sys_spawn_child(path_ptr: u64, argv_ptr: u64, policy: SandboxPolicy) -> i64 {
    let Some(path) = read_user_cstr(path_ptr, 256) else {
        return EFAULT;
    };
    let mut arg_owned: Vec<String> = Vec::new();
    if argv_ptr != 0 {
        for idx in 0..16u64 {
            let slot_addr = argv_ptr + idx * 8;
            if !verify_user_range(slot_addr, 8, 8) {
                break;
            }
            let ptr = unsafe { *(slot_addr as *const u64) };
            if ptr == 0 {
                break;
            }
            if let Some(s) = read_user_cstr(ptr, 256) {
                arg_owned.push(s);
            }
        }
    }
    if arg_owned.is_empty() {
        arg_owned.push(path.clone());
    }
    let (parent_pid, log_stdout) = unsafe {
        match &*USER_RUNTIME.0.get() {
            Some(r) => (r.pid, r.log_stdout),
            None => (1, true),
        }
    };
    let arg_refs: Vec<&str> = arg_owned.iter().map(|s| s.as_str()).collect();
    match proc::spawn_path_sync(parent_pid, &path, &arg_refs, &[], policy, log_stdout) {
        Ok((child_pid, _code, _out)) => child_pid as i64,
        Err(_) => ENOENT,
    }
}

fn handle_sys_uname(buf_ptr: u64) -> i64 {
    if !verify_user_write_range(buf_ptr, 390, 390) {
        return EFAULT;
    }
    unsafe {
        write_bytes(buf_ptr as *mut u8, 0, 390);
        let fields: [&[u8]; 5] = [b"Linux", b"wmos-mac", b"6.1.0-wmos", b"WMOS v92.0.0", b"x86_64"];
        for (i, f) in fields.iter().enumerate() {
            copy_nonoverlapping(f.as_ptr(), (buf_ptr as *mut u8).add(i * 65), f.len());
        }
    }
    0
}

fn new_unix_sock(rt: &mut UserRuntime) -> usize {
    let id = rt.unix_socks.len();
    rt.unix_socks.push(UnixSocket {
        bound_path: None,
        listening: false,
        pending: Vec::new(),
        peer: None,
        rx_buf: Vec::new(),
        rx_pos: 0,
        scm_queue: VecDeque::new(),
        closed: false,
    });
    id
}

fn read_sockaddr_un_path(addr_ptr: u64, addrlen: u64) -> Option<String> {
    if addrlen < 3 || addrlen > 256 || !verify_user_range(addr_ptr, addrlen, 256) {
        return None;
    }
    let family = unsafe { *(addr_ptr as *const u16) };
    if family as u64 != AF_UNIX {
        return None;
    }
    let path_len = (addrlen as usize).saturating_sub(2).min(108);
    let raw = unsafe { core::slice::from_raw_parts((addr_ptr + 2) as *const u8, path_len) };
    let nul = raw.iter().position(|&b| b == 0).unwrap_or(raw.len());
    if nul == 0 {
        return None;
    }
    Some(String::from(String::from_utf8_lossy(&raw[..nul])))
}

fn fd_ready_mask(rt: &UserRuntime, fd: i32) -> u16 {
    if fd < 0 {
        return 0;
    }
    if fd < 3 && rt.stdio_redir[fd as usize].is_none() {
        return if fd == 0 {
            if rt.stdin_pos < rt.stdin.len() { POLLIN } else { 0 }
        } else {
            POLLOUT
        };
    }
    let Some(f) = get_open_file(rt, fd as u64) else {
        return 0;
    };
    match &f.kind {
        OpenFileKind::PipeRead(pipe) => pipe.with_lock(|ch| {
            let mut m = 0u16;
            if ch.read_pos < ch.buf.len() {
                m |= POLLIN;
            }
            if ch.writers == 0 {
                m |= POLLHUP;
            }
            m
        }),
        OpenFileKind::PipeWrite(pipe) => pipe.with_lock(|ch| {
            if ch.readers == 0 {
                POLLHUP
            } else if ch.buf.len().saturating_sub(ch.read_pos) < MAX_PIPE_BYTES {
                POLLOUT
            } else {
                0
            }
        }),
        OpenFileKind::UnixSocket(sid) => {
            if let Some(s) = rt.unix_socks.get(*sid) {
                let mut m = 0u16;
                if s.rx_pos < s.rx_buf.len()
                    || !s.scm_queue.is_empty()
                    || (s.listening && !s.pending.is_empty())
                {
                    m |= POLLIN;
                }
                if let Some(peer_id) = s.peer {
                    if let Some(peer) = rt.unix_socks.get(peer_id) {
                        if peer.closed {
                            m |= POLLHUP;
                        } else if peer.rx_buf.len().saturating_sub(peer.rx_pos) < MAX_PIPE_BYTES {
                            m |= POLLOUT;
                        }
                    }
                }
                m
            } else {
                0
            }
        }
        OpenFileKind::NetlinkSocket(nid) => {
            if let Some(nl) = rt.netlink_socks.get(*nid) {
                let mut m = POLLOUT;
                if !nl.rx_queue.is_empty() {
                    m |= POLLIN;
                }
                m
            } else {
                0
            }
        }
        OpenFileKind::InetSocket(sock) => inet_socket_poll_mask(sock),
        OpenFileKind::Memfd(mid) => {
            if let Some(m) = rt.memfds.get(*mid) {
                let mut mask = if f.pos < m.data.len() { POLLIN } else { 0 };
                if (m.seals & F_SEAL_WRITE) == 0 {
                    mask |= POLLOUT;
                }
                mask
            } else {
                0
            }
        }
        OpenFileKind::Inotify(iid) => {
            if inotify_has_events(*iid) { POLLIN } else { 0 }
        }
        OpenFileKind::EventFd(eid) => {
            if let Some(e) = rt.eventfds.get(*eid) {
                let mut m = 0u16;
                if e.counter > 0 {
                    m |= POLLIN;
                }
                if e.counter < u64::MAX - 1 {
                    m |= POLLOUT;
                }
                m
            } else {
                0
            }
        }
        OpenFileKind::SignalFd(sid) => {
            if let Some(s) = rt.signalfds.get(*sid) {
                if (rt.signals.pending_mask & s.mask) != 0 { POLLIN } else { 0 }
            } else {
                0
            }
        }
        OpenFileKind::TimerFd(tid) => {
            if let Some(t) = rt.timerfds.get(*tid) {
                if t.is_expired_at(monotonic_now_ns()) { POLLIN } else { 0 }
            } else {
                0
            }
        }
        OpenFileKind::IoUring(uid) => {
            if let Some(Some(ring)) = rt.io_urings.get(*uid) {
                if io_uring_cq_ready(ring) > 0 { POLLIN } else { 0 }
            } else {
                0
            }
        }
        OpenFileKind::Buffer(_) | OpenFileKind::WriteFile(_) => POLLIN | POLLOUT,
        OpenFileKind::StdinDup => {
            if rt.stdin_pos < rt.stdin.len() { POLLIN } else { 0 }
        }
        OpenFileKind::StdoutDup | OpenFileKind::DevNull => POLLOUT,
        OpenFileKind::Dir { .. } | OpenFileKind::DevRandom | OpenFileKind::DevZero => POLLIN,
        OpenFileKind::Epoll(_) => 0,
    }
}

fn handle_sys_socket(rt: &mut UserRuntime, domain: u64, sock_type: u64, protocol: u64) -> i64 {
    let fd_flags: u32 = if (sock_type & SOCK_CLOEXEC) != 0 { 1 } else { 0 };
    let nonblock = (sock_type & SOCK_NONBLOCK) != 0;
    let fl_flags: u32 = if nonblock { O_NONBLOCK as u32 } else { 0 };
    let base_type = sock_type & 0xF;
    if domain == AF_INET {
        if base_type != SOCK_STREAM && base_type != SOCK_DGRAM {
            return EPROTONOSUPPORT;
        }
        if base_type == SOCK_STREAM && protocol != 0 && protocol != IPPROTO_TCP as u64 {
            return EPROTONOSUPPORT;
        }
        if base_type == SOCK_DGRAM && protocol != 0 && protocol != 17 {
            return EPROTONOSUPPORT;
        }
        let id = inet_alloc_id();
        let sock = InetSocketLock::new(id, base_type as u16, nonblock);
        return match alloc_fd_slot(
            rt,
            OpenFile::with_meta(OpenFileKind::InetSocket(sock), 0, fd_flags, fl_flags, None),
        ) {
            Some(fd) => fd as i64,
            None => EMFILE,
        };
    }
    if domain == AF_NETLINK {
        if protocol as u32 != NETLINK_ROUTE {
            return EPROTONOSUPPORT;
        }
        let port_pid = rt.pid;
        let proc_slot = with_netlink_proc(|rows, next_ino| {
            for (idx, row) in rows.iter_mut().enumerate() {
                if !row.in_use {
                    let ino = *next_ino;
                    *next_ino = next_ino.wrapping_add(1).max(100);
                    *row = NetlinkProcRow {
                        in_use: true,
                        protocol: protocol as u32,
                        port_pid,
                        groups: 0,
                        rmem: 0,
                        inode: ino,
                    };
                    return Some(idx);
                }
            }
            None
        });
        let nid = rt.netlink_socks.len();
        rt.netlink_socks.push(NetlinkSocket {
            proc_slot,
            protocol: protocol as u32,
            port_pid,
            groups: 0,
            bound: false,
            rx_queue: VecDeque::new(),
            closed: false,
        });
        return match alloc_fd_slot(
            rt,
            OpenFile::with_meta(OpenFileKind::NetlinkSocket(nid), 0, fd_flags, 0, None),
        ) {
            Some(fd) => fd as i64,
            None => ENOMEM,
        };
    }
    if domain != AF_UNIX {
        return EAFNOSUPPORT;
    }
    let sid = new_unix_sock(rt);
    match alloc_fd_slot(
        rt,
        OpenFile::with_meta(OpenFileKind::UnixSocket(sid), 0, fd_flags, 0, None),
    ) {
        Some(fd) => fd as i64,
        None => ENOMEM,
    }
}

fn handle_sys_socketpair(rt: &mut UserRuntime, domain: u64, sock_type: u64, sv_ptr: u64) -> i64 {
    if domain != AF_UNIX {
        return EAFNOSUPPORT;
    }
    if !verify_user_write_range(sv_ptr, 8, 8) {
        return EFAULT;
    }
    let fd_flags: u32 = if (sock_type & SOCK_CLOEXEC) != 0 { 1 } else { 0 };
    let s0 = new_unix_sock(rt);
    let s1 = new_unix_sock(rt);
    rt.unix_socks[s0].peer = Some(s1);
    rt.unix_socks[s1].peer = Some(s0);
    let Some(fd0) = alloc_fd_slot(
        rt,
        OpenFile::with_meta(OpenFileKind::UnixSocket(s0), 0, fd_flags, 0, None),
    ) else {
        return ENOMEM;
    };
    let Some(fd1) = alloc_fd_slot(
        rt,
        OpenFile::with_meta(OpenFileKind::UnixSocket(s1), 0, fd_flags, 0, None),
    ) else {
        close_fd_slot(rt, fd0 as u64);
        return ENOMEM;
    };
    unsafe {
        *(sv_ptr as *mut i32) = fd0 as i32;
        *((sv_ptr + 4) as *mut i32) = fd1 as i32;
    }
    0
}

fn handle_sys_bind(rt: &mut UserRuntime, fd: u64, addr_ptr: u64, addrlen: u64) -> i64 {
    if fd < 3 || (fd as usize) >= 3 + MAX_OPEN_FDS {
        return EBADF;
    }
    let inet_opt = match &rt.files[(fd as usize) - 3] {
        Some(OpenFile { kind: OpenFileKind::InetSocket(s), .. }) => Some(Arc::clone(s)),
        _ => None,
    };
    if let Some(sock) = inet_opt {
        let Some((ip, port)) = inet_parse_sockaddr_in(addr_ptr, addrlen) else {
            return EINVAL;
        };
        if !inet_is_loopback_or_any(ip) {
            return EADDRNOTAVAIL;
        }
        let (sock_id, sock_type, state, reuse_addr, udp_rx_opt) = sock.with_lock(|s| {
            (s.sock_id, s.sock_type, s.state, s.reuse_addr, s.udp_rx.clone())
        });
        if state != InetSockState::Init {
            return EINVAL;
        }
        let assigned_res = with_inet_registry(|reg| {
            let eff_port = if port == 0 {
                inet_alloc_ephemeral_port(reg, sock_type, ip)?
            } else {
                if !reuse_addr && inet_port_in_use(reg, sock_type, ip, port) {
                    return Err(EADDRINUSE);
                }
                if reuse_addr {
                    if sock_type == SOCK_STREAM as u16 {
                        reg.tcp_listeners.retain(|(id, bip, bp, _)| {
                            !(*id != sock_id && *bp == port && inet_ip_matches(*bip, ip))
                        });
                    } else {
                        reg.udp_bindings.retain(|(id, bip, bp, _)| {
                            !(*id != sock_id && *bp == port && inet_ip_matches(*bip, ip))
                        });
                    }
                }
                port
            };
            if sock_type == SOCK_DGRAM as u16 {
                if let Some(q) = udp_rx_opt.clone() {
                    reg.udp_bindings.retain(|(id, _, _, _)| *id != sock_id);
                    reg.udp_bindings.push((sock_id, ip, eff_port, q));
                }
            }
            Ok(eff_port)
        });
        let assigned_port = match assigned_res {
            Ok(p) => p,
            Err(e) => return e,
        };
        sock.with_lock(|s| {
            s.local_ip = ip;
            s.local_port = assigned_port;
            s.state = InetSockState::Bound;
        });
        return 0;
    }
    let nl_id_opt = match &rt.files[(fd as usize) - 3] {
        Some(OpenFile { kind: OpenFileKind::NetlinkSocket(nid), .. }) => Some(*nid),
        _ => None,
    };
    if let Some(nid) = nl_id_opt {
        if addrlen < 12 || !verify_user_range(addr_ptr, 12, 128) {
            return EINVAL;
        }
        let family = unsafe { core::ptr::read_unaligned(addr_ptr as *const u16) };
        if family as u64 != AF_NETLINK {
            return EINVAL;
        }
        let req_pid = unsafe { core::ptr::read_unaligned((addr_ptr + 4) as *const u32) };
        let req_groups = unsafe { core::ptr::read_unaligned((addr_ptr + 8) as *const u32) };
        let eff_pid = if req_pid == 0 { rt.pid } else { req_pid };
        let Some(nl) = rt.netlink_socks.get_mut(nid) else {
            return EBADF;
        };
        nl.port_pid = eff_pid;
        nl.groups = req_groups;
        nl.bound = true;
        if let Some(pslot) = nl.proc_slot {
            with_netlink_proc(|rows, _| {
                if pslot < MAX_NETLINK_PROC_ROWS && rows[pslot].in_use {
                    rows[pslot].port_pid = eff_pid;
                    rows[pslot].groups = req_groups;
                }
            });
        }
        return 0;
    }
    let Some(path) = read_sockaddr_un_path(addr_ptr, addrlen) else {
        return EINVAL;
    };
    let Some(OpenFile { kind: OpenFileKind::UnixSocket(sid), .. }) = &rt.files[(fd as usize) - 3] else {
        return EBADF;
    };
    let sid = *sid;
    if rt.unix_socks.iter().any(|s| !s.closed && s.bound_path.as_deref() == Some(path.as_str())) {
        return EADDRINUSE;
    }
    if let Some(s) = rt.unix_socks.get_mut(sid) {
        s.bound_path = Some(path);
        0
    } else {
        EBADF
    }
}

fn handle_sys_listen(rt: &mut UserRuntime, fd: u64, backlog: i32) -> i64 {
    if fd < 3 || (fd as usize) >= 3 + MAX_OPEN_FDS {
        return EBADF;
    }
    let inet_opt = match &rt.files[(fd as usize) - 3] {
        Some(OpenFile { kind: OpenFileKind::InetSocket(s), .. }) => Some(Arc::clone(s)),
        _ => None,
    };
    if let Some(sock) = inet_opt {
        let cap = if backlog <= 0 {
            INET_MAX_BACKLOG
        } else {
            (backlog as usize).min(INET_MAX_BACKLOG)
        };
        let (sock_id, sock_type, state, local_ip, mut local_port) = sock.with_lock(|s| {
            (s.sock_id, s.sock_type, s.state, s.local_ip, s.local_port)
        });
        if sock_type != SOCK_STREAM as u16 {
            return EOPNOTSUPP;
        }
        if state != InetSockState::Init
            && state != InetSockState::Bound
            && state != InetSockState::Listening
        {
            return EINVAL;
        }
        if local_port == 0 {
            let p_res = with_inet_registry(|reg| {
                inet_alloc_ephemeral_port(reg, SOCK_STREAM as u16, local_ip)
            });
            match p_res {
                Ok(p) => local_port = p,
                Err(e) => return e,
            }
        }
        sock.with_lock(|s| {
            s.local_port = local_port;
            s.backlog_cap = cap;
            s.state = InetSockState::Listening;
        });
        let sock_arc = Arc::clone(&sock);
        with_inet_registry(|reg| {
            reg.tcp_listeners.retain(|(id, _, _, _)| *id != sock_id);
            reg.tcp_listeners.push((sock_id, local_ip, local_port, sock_arc));
        });
        return 0;
    }
    let Some(OpenFile { kind: OpenFileKind::UnixSocket(sid), .. }) = &rt.files[(fd as usize) - 3] else {
        return EBADF;
    };
    let sid = *sid;
    if let Some(s) = rt.unix_socks.get_mut(sid) {
        s.listening = true;
        0
    } else {
        EBADF
    }
}

fn handle_sys_connect(rt: &mut UserRuntime, fd: u64, addr_ptr: u64, addrlen: u64) -> i64 {
    if fd < 3 || (fd as usize) >= 3 + MAX_OPEN_FDS {
        return EBADF;
    }
    let inet_opt = match &rt.files[(fd as usize) - 3] {
        Some(OpenFile { kind: OpenFileKind::InetSocket(s), .. }) => Some(Arc::clone(s)),
        _ => None,
    };
    if let Some(sock) = inet_opt {
        let Some((dst_ip, dst_port)) = inet_parse_sockaddr_in(addr_ptr, addrlen) else {
            return EINVAL;
        };
        if dst_port == 0 {
            return ECONNREFUSED;
        }
        let (sock_id, sock_type, state, nonblock, mut local_ip, mut local_port, udp_rx_opt, existing_bridge) =
            sock.with_lock(|s| {
                (
                    s.sock_id,
                    s.sock_type,
                    s.state,
                    s.nonblock,
                    s.local_ip,
                    s.local_port,
                    s.udp_rx.clone(),
                    s.bridge_id,
                )
            });
        if state == InetSockState::Closed {
            return EBADF;
        }
        if state == InetSockState::Listening {
            return EINVAL;
        }
        if sock_type == SOCK_STREAM as u16 && state == InetSockState::Established {
            return EISCONN;
        }
        if !inet_is_loopback_or_any(dst_ip) {
            let bid = match existing_bridge {
                Some(b) => b,
                None => match crate::net::sock::create(sock_type, nonblock) {
                    Ok(id) => id,
                    Err(e) => return e,
                },
            };
            sock.with_lock(|s| {
                s.bridge_id = Some(bid);
                s.remote_ip = dst_ip;
                s.remote_port = dst_port;
            });
            return match crate::net::sock::connect_nb(bid, dst_ip, dst_port) {
                Ok(()) => {
                    sock.with_lock(|s| s.state = InetSockState::Established);
                    rt.inet_wait_yields = 0;
                    0
                }
                Err(EINPROGRESS) => EINPROGRESS,
                Err(e) => e,
            };
        }

        if local_port == 0 {
            let p_res = with_inet_registry(|reg| {
                let p = inet_alloc_ephemeral_port(reg, sock_type, local_ip)?;
                if sock_type == SOCK_DGRAM as u16 {
                    if let Some(q) = udp_rx_opt.clone() {
                        reg.udp_bindings.push((sock_id, local_ip, p, q));
                    }
                }
                Ok(p)
            });
            match p_res {
                Ok(p) => local_port = p,
                Err(e) => return e,
            }
        }
        if local_ip == [0; 4] {
            local_ip = [127, 0, 0, 1];
        }

        if sock_type == SOCK_DGRAM as u16 {
            sock.with_lock(|s| {
                s.local_ip = local_ip;
                s.local_port = local_port;
                s.remote_ip = dst_ip;
                s.remote_port = dst_port;
                s.state = InetSockState::Established;
            });
            rt.inet_wait_yields = 0;
            return 0;
        }

        let listener_opt = with_inet_registry(|reg| {
            reg.tcp_listeners
                .iter()
                .find(|(_, bip, bp, _)| *bp == dst_port && inet_ip_matches(*bip, dst_ip))
                .map(|(_, bip, _, l)| (*bip, Arc::clone(l)))
        });
        let Some((listener_ip, listener)) = listener_opt else {
            return ECONNREFUSED;
        };

        let srv_ip = if listener_ip == [0; 4] {
            if dst_ip == [0; 4] { [127, 0, 0, 1] } else { dst_ip }
        } else {
            listener_ip
        };
        let cli_to_srv = ByteRingLock::new();
        let srv_to_cli = ByteRingLock::new();
        let peer_id = inet_alloc_id();
        let peer = InetSocketLock::new(peer_id, SOCK_STREAM as u16, false);
        peer.with_lock(|ps| {
            ps.state = InetSockState::Established;
            ps.local_ip = srv_ip;
            ps.local_port = dst_port;
            ps.remote_ip = local_ip;
            ps.remote_port = local_port;
            ps.rx = Some(Arc::clone(&cli_to_srv));
            ps.tx = Some(Arc::clone(&srv_to_cli));
        });

        let queued = listener.with_lock(|ls| {
            if ls.state != InetSockState::Listening || ls.pending_accept.len() >= ls.backlog_cap {
                return false;
            }
            ls.pending_accept.push_back(peer);
            true
        });
        if !queued {
            return ECONNREFUSED;
        }
        sock.with_lock(|cs| {
            cs.local_ip = local_ip;
            cs.local_port = local_port;
            cs.remote_ip = srv_ip;
            cs.remote_port = dst_port;
            cs.rx = Some(srv_to_cli);
            cs.tx = Some(cli_to_srv);
            cs.state = InetSockState::Established;
        });
        rt.inet_wait_yields = 0;
        return 0;
    }

    let Some(path) = read_sockaddr_un_path(addr_ptr, addrlen) else {
        return EINVAL;
    };
    let Some(OpenFile { kind: OpenFileKind::UnixSocket(cli_sid), .. }) = &rt.files[(fd as usize) - 3] else {
        return EBADF;
    };
    let cli_sid = *cli_sid;
    let Some(srv_sid) = rt
        .unix_socks
        .iter()
        .position(|s| !s.closed && s.listening && s.bound_path.as_deref() == Some(path.as_str()))
    else {
        return ECONNREFUSED;
    };
    let acc_sid = new_unix_sock(rt);
    rt.unix_socks[cli_sid].peer = Some(acc_sid);
    rt.unix_socks[acc_sid].peer = Some(cli_sid);
    rt.unix_socks[srv_sid].pending.push(acc_sid);
    0
}

fn handle_sys_accept(
    rt: &mut UserRuntime,
    fd: u64,
    flags: u64,
    addr_ptr: u64,
    addrlen_ptr: u64,
) -> i64 {
    if fd < 3 || (fd as usize) >= 3 + MAX_OPEN_FDS {
        return EBADF;
    }
    let inet_opt = match &rt.files[(fd as usize) - 3] {
        Some(OpenFile { kind: OpenFileKind::InetSocket(s), .. }) => Some(Arc::clone(s)),
        _ => None,
    };
    if let Some(sock) = inet_opt {
        let peer_res = sock.with_lock(|s| {
            if s.sock_type != SOCK_STREAM as u16 || s.state != InetSockState::Listening {
                return Err(EINVAL);
            }
            if let Some(peer) = s.pending_accept.pop_front() {
                Ok(peer)
            } else {
                Err(EAGAIN)
            }
        });
        let peer = match peer_res {
            Ok(p) => p,
            Err(e) => return e,
        };
        let nonblock = (flags & SOCK_NONBLOCK) != 0;
        let fd_flags: u32 = if (flags & SOCK_CLOEXEC) != 0 { 1 } else { 0 };
        let fl_flags: u32 = if nonblock { O_NONBLOCK as u32 } else { 0 };
        let (rip, rport) = peer.with_lock(|ps| {
            ps.nonblock = nonblock;
            (ps.remote_ip, ps.remote_port)
        });
        if addr_ptr != 0 && addrlen_ptr != 0 {
            if let Err(e) = inet_write_sockaddr_in(addr_ptr, addrlen_ptr, rip, rport) {
                let tx_opt = peer.with_lock(|ps| {
                    ps.state = InetSockState::Closed;
                    ps.tx.clone()
                });
                if let Some(tx) = tx_opt {
                    tx.with_lock(|ti| ti.write_closed = true);
                }
                return e;
            }
        }
        rt.inet_wait_yields = 0;
        return match alloc_fd_slot(
            rt,
            OpenFile::with_meta(OpenFileKind::InetSocket(peer), 0, fd_flags, fl_flags, None),
        ) {
            Some(new_fd) => new_fd as i64,
            None => EMFILE,
        };
    }
    let Some(OpenFile { kind: OpenFileKind::UnixSocket(srv_sid), .. }) = &rt.files[(fd as usize) - 3] else {
        return EBADF;
    };
    let srv_sid = *srv_sid;
    let acc_sid = match rt.unix_socks.get_mut(srv_sid) {
        Some(s) if s.listening && !s.pending.is_empty() => s.pending.remove(0),
        Some(s) if s.listening => return EAGAIN,
        _ => return EINVAL,
    };
    let fd_flags: u32 = if (flags & SOCK_CLOEXEC) != 0 { 1 } else { 0 };
    match alloc_fd_slot(
        rt,
        OpenFile::with_meta(OpenFileKind::UnixSocket(acc_sid), 0, fd_flags, 0, None),
    ) {
        Some(new_fd) => new_fd as i64,
        None => ENOMEM,
    }
}

fn handle_sys_shutdown(rt: &mut UserRuntime, fd: u64, how: i32) -> i64 {
    if !(SHUT_RD..=SHUT_RDWR).contains(&how) {
        return EINVAL;
    }
    if fd < 3 || (fd as usize) >= 3 + MAX_OPEN_FDS {
        return EBADF;
    }
    match &rt.files[(fd as usize) - 3] {
        Some(OpenFile { kind: OpenFileKind::InetSocket(sock), .. }) => {
            let (tx_opt, bridge_id) = sock.with_lock(|s| {
                if how == SHUT_RD || how == SHUT_RDWR {
                    s.shut_rd = true;
                }
                if how == SHUT_WR || how == SHUT_RDWR {
                    s.shut_wr = true;
                }
                (s.tx.clone(), s.bridge_id)
            });
            if how == SHUT_WR || how == SHUT_RDWR {
                if let Some(tx) = tx_opt {
                    tx.with_lock(|ti| {
                        ti.write_closed = true;
                    });
                }
            }
            if let Some(bid) = bridge_id {
                let _ = crate::net::sock::shutdown(bid, how);
            }
            0
        }
        Some(OpenFile { kind: OpenFileKind::UnixSocket(_), .. }) => 0,
        _ => EBADF,
    }
}

fn handle_sys_poll(rt: &UserRuntime, fds_ptr: u64, nfds: u64) -> i64 {
    if nfds == 0 {
        return 0;
    }
    let max_fds = MAX_OPEN_FDS as u64;
    if nfds > max_fds || !verify_user_write_range(fds_ptr, nfds * 8, max_fds * 8) {
        return EFAULT;
    }
    let mut ready = 0i64;
    for i in 0..nfds {
        let base = fds_ptr + i * 8;
        let fd = unsafe { core::ptr::read_unaligned(base as *const i32) };
        let events = unsafe { core::ptr::read_unaligned((base + 4) as *const u16) };
        let revents = if fd < 0 {
            0
        } else if !is_valid_fd(rt, fd as u64) {
            POLLNVAL
        } else {
            let mask = fd_ready_mask(rt, fd);
            (mask & events) | (mask & (POLLERR | POLLHUP))
        };
        unsafe {
            core::ptr::write_unaligned((base + 6) as *mut u16, revents);
        }
        if revents != 0 {
            ready += 1;
        }
    }
    ready
}

fn handle_sys_select(
    rt: &UserRuntime,
    nfds_raw: i32,
    readfds_ptr: u64,
    writefds_ptr: u64,
    exceptfds_ptr: u64,
    timeout_ptr: u64,
    is_pselect: bool,
) -> i64 {
    const MAX_SELECT_FDS: usize = 1024;
    const MAX_SELECT_WORDS: usize = MAX_SELECT_FDS / 64;
    if nfds_raw < 0 || (nfds_raw as usize) > MAX_SELECT_FDS {
        return EINVAL;
    }
    let nfds = nfds_raw as usize;
    let nwords = nfds.div_ceil(64);
    let nbytes = (nwords * 8) as u64;

    let mut wait_ms: u64 = 0;
    if timeout_ptr != 0 {
        if !verify_user_range(timeout_ptr, 16, 16) {
            return EFAULT;
        }
        let sec = unsafe { core::ptr::read_unaligned(timeout_ptr as *const i64) };
        let sub = unsafe { core::ptr::read_unaligned((timeout_ptr + 8) as *const i64) };
        if sec < 0 || sub < 0 || (is_pselect && sub >= 1_000_000_000) {
            return EINVAL;
        }
        let sub_ms = if is_pselect {
            (sub as u64) / 1_000_000
        } else {
            (sub as u64) / 1_000
        };
        wait_ms = (sec as u64).saturating_mul(1000).saturating_add(sub_ms);
    }

    let mut in_r = [0u64; MAX_SELECT_WORDS];
    let mut in_w = [0u64; MAX_SELECT_WORDS];
    let mut in_e = [0u64; MAX_SELECT_WORDS];
    if nbytes > 0 {
        if readfds_ptr != 0 {
            if !verify_user_write_range(readfds_ptr, nbytes, (MAX_SELECT_WORDS * 8) as u64) {
                return EFAULT;
            }
            for (i, w) in in_r.iter_mut().take(nwords).enumerate() {
                *w = unsafe { core::ptr::read_unaligned((readfds_ptr + (i as u64) * 8) as *const u64) };
            }
        }
        if writefds_ptr != 0 {
            if !verify_user_write_range(writefds_ptr, nbytes, (MAX_SELECT_WORDS * 8) as u64) {
                return EFAULT;
            }
            for (i, w) in in_w.iter_mut().take(nwords).enumerate() {
                *w = unsafe { core::ptr::read_unaligned((writefds_ptr + (i as u64) * 8) as *const u64) };
            }
        }
        if exceptfds_ptr != 0 {
            if !verify_user_write_range(exceptfds_ptr, nbytes, (MAX_SELECT_WORDS * 8) as u64) {
                return EFAULT;
            }
            for (i, w) in in_e.iter_mut().take(nwords).enumerate() {
                *w = unsafe { core::ptr::read_unaligned((exceptfds_ptr + (i as u64) * 8) as *const u64) };
            }
        }
    }

    let scan_once = |out_r: &mut [u64; MAX_SELECT_WORDS],
                     out_w: &mut [u64; MAX_SELECT_WORDS],
                     out_e: &mut [u64; MAX_SELECT_WORDS]|
     -> Result<i64, i64> {
        for i in 0..nwords {
            out_r[i] = 0;
            out_w[i] = 0;
            out_e[i] = 0;
        }
        let mut total = 0i64;
        for fd in 0..nfds {
            let word = fd / 64;
            let bit = 1u64 << (fd % 64);
            let want_r = (in_r[word] & bit) != 0;
            let want_w = (in_w[word] & bit) != 0;
            let want_e = (in_e[word] & bit) != 0;
            if !(want_r || want_w || want_e) {
                continue;
            }
            if !is_valid_fd(rt, fd as u64) {
                return Err(EBADF);
            }
            let mask = fd_ready_mask(rt, fd as i32);
            if want_r && (mask & (POLLIN | POLLHUP | POLLERR)) != 0 {
                out_r[word] |= bit;
                total += 1;
            }
            if want_w && (mask & (POLLOUT | POLLHUP | POLLERR)) != 0 {
                out_w[word] |= bit;
                total += 1;
            }
            if want_e && (mask & POLLERR) != 0 {
                out_e[word] |= bit;
                total += 1;
            }
        }
        Ok(total)
    };

    let mut out_r = [0u64; MAX_SELECT_WORDS];
    let mut out_w = [0u64; MAX_SELECT_WORDS];
    let mut out_e = [0u64; MAX_SELECT_WORDS];
    let mut ready = match scan_once(&mut out_r, &mut out_w, &mut out_e) {
        Ok(n) => n,
        Err(e) => return e,
    };

    if ready == 0 && timeout_ptr != 0 && wait_ms > 0 && pit::ticks() > 0 {
        let deadline_ms = monotonic_now_ms().saturating_add(wait_ms.min(MAX_FUTEX_WAIT_MS));
        let _ = bounded_wait_until_ms(deadline_ms, None);
        if let Ok(n) = scan_once(&mut out_r, &mut out_w, &mut out_e) {
            ready = n;
        }
    }

    if nbytes > 0 {
        if readfds_ptr != 0 {
            for (i, &w) in out_r.iter().take(nwords).enumerate() {
                unsafe {
                    core::ptr::write_unaligned((readfds_ptr + (i as u64) * 8) as *mut u64, w);
                }
            }
        }
        if writefds_ptr != 0 {
            for (i, &w) in out_w.iter().take(nwords).enumerate() {
                unsafe {
                    core::ptr::write_unaligned((writefds_ptr + (i as u64) * 8) as *mut u64, w);
                }
            }
        }
        if exceptfds_ptr != 0 {
            for (i, &w) in out_e.iter().take(nwords).enumerate() {
                unsafe {
                    core::ptr::write_unaligned((exceptfds_ptr + (i as u64) * 8) as *mut u64, w);
                }
            }
        }
    }

    ready
}

fn handle_sys_epoll_create(rt: &mut UserRuntime, flags: u64) -> i64 {
    let fd_flags: u32 = if (flags & O_CLOEXEC) != 0 { 1 } else { 0 };
    let id = rt.epolls.len();
    rt.epolls.push(Vec::new());
    match alloc_fd_slot(
        rt,
        OpenFile::with_meta(OpenFileKind::Epoll(id), 0, fd_flags, 0, None),
    ) {
        Some(fd) => fd as i64,
        None => ENOMEM,
    }
}

fn handle_sys_epoll_ctl(rt: &mut UserRuntime, epfd: u64, op: u64, target_fd: i32, ev_ptr: u64) -> i64 {
    if epfd < 3 || (epfd as usize) >= 3 + MAX_OPEN_FDS {
        return EBADF;
    }
    let Some(OpenFile { kind: OpenFileKind::Epoll(eid), .. }) = &rt.files[(epfd as usize) - 3] else {
        return EINVAL;
    };
    let eid = *eid;
    let Some(list) = rt.epolls.get_mut(eid) else {
        return EBADF;
    };
    match op {
        EPOLL_CTL_ADD | EPOLL_CTL_MOD => {
            if !verify_user_range(ev_ptr, 12, 12) {
                return EFAULT;
            }
            let events = unsafe { core::ptr::read_unaligned(ev_ptr as *const u32) };
            let data = unsafe { core::ptr::read_unaligned((ev_ptr + 4) as *const u64) };
            if let Some(existing) = list.iter_mut().find(|e| e.fd == target_fd) {
                existing.events = events;
                existing.data = data;
            } else {
                list.push(EpollEntry {
                    fd: target_fd,
                    events,
                    data,
                });
            }
            0
        }
        EPOLL_CTL_DEL => {
            list.retain(|e| e.fd != target_fd);
            0
        }
        _ => EINVAL,
    }
}

fn handle_sys_epoll_wait(
    rt: &UserRuntime,
    epfd: u64,
    events_ptr: u64,
    maxevents: i32,
    timeout_ms: i32,
) -> i64 {
    if maxevents <= 0 {
        return EINVAL;
    }
    let cap = (maxevents as u64).min(64);
    if !verify_user_write_range(events_ptr, cap * 12, 768) {
        return EFAULT;
    }
    if epfd < 3 || (epfd as usize) >= 3 + MAX_OPEN_FDS {
        return EBADF;
    }
    let Some(OpenFile { kind: OpenFileKind::Epoll(eid), .. }) = &rt.files[(epfd as usize) - 3] else {
        return EINVAL;
    };
    let Some(list) = rt.epolls.get(*eid) else {
        return EBADF;
    };
    let scan_once = |out_ptr: u64| -> u64 {
        let mut count = 0u64;
        for entry in list {
            if count >= cap {
                break;
            }
            let mask = fd_ready_mask(rt, entry.fd) as u32;
            let hit = (mask & entry.events) | (mask & (POLLHUP as u32));
            if hit != 0 {
                let dst = out_ptr + count * 12;
                unsafe {
                    core::ptr::write_unaligned(dst as *mut u32, hit);
                    core::ptr::write_unaligned((dst + 4) as *mut u64, entry.data);
                }
                count += 1;
            }
        }
        count
    };
    let mut ready = scan_once(events_ptr);
    if ready == 0
        && timeout_ms > 0
        && rt.threads.len() <= 1
        && pit::ticks() > 0
    {
        let dl = monotonic_now_ms().saturating_add((timeout_ms as u64).min(MAX_FUTEX_WAIT_MS));
        let _ = bounded_wait_until_ms(dl, None);
        ready = scan_once(events_ptr);
    }
    ready as i64
}

fn can_replay_syscall(regs: &SyscallRegs) -> bool {
    regs.rcx >= PAGE_SIZE + 2
        && verify_user_range(regs.rcx - 2, 2, 2)
        && unsafe {
            read_volatile((regs.rcx - 2) as *const u8) == 0x0F
                && read_volatile((regs.rcx - 1) as *const u8) == 0x05
        }
}

fn try_coop_replay(
    rt: &mut UserRuntime,
    regs: &mut SyscallRegs,
    orig_num: u64,
) -> Option<i64> {
    if rt.threads.len() <= 1
        || rt.inet_wait_yields >= 256
        || !can_replay_syscall(regs)
        || find_next_runnable_thread_idx(rt).is_none()
    {
        return None;
    }
    rt.inet_wait_yields = rt.inet_wait_yields.saturating_add(1);
    let orig_rcx = regs.rcx;
    regs.rcx = orig_rcx - 2;
    let switched =
        switch_to_next_runnable_thread(rt, regs, orig_num as i64, UserThreadState::Runnable);
    if switched.is_none() {
        regs.rcx = orig_rcx;
    }
    switched
}

fn promote_expired_timed_futex_waiters(rt: &mut UserRuntime, now_ms: u64) -> usize {
    let mut promoted = 0usize;
    for slot in rt.threads.iter_mut() {
        if let UserThreadState::BlockedFutexTimed(_, deadline_ms) = slot.state {
            if now_ms >= deadline_ms {
                slot.state = UserThreadState::Runnable;
                slot.regs.rax = ETIMEDOUT as u64;
                promoted = promoted.saturating_add(1);
            }
        }
    }
    promoted
}

fn bounded_wait_until_ms(deadline_ms: u64, watch_uaddr: Option<(u64, u32)>) -> bool {
    let now = monotonic_now_ms();
    if now >= deadline_ms {
        return false;
    }
    let target_ms = deadline_ms.min(now.saturating_add(MAX_FUTEX_WAIT_MS));

    // Before pit::init() arms hardware IRQ0 (e.g., boot selftests), pit::ticks() == 0;
    // never execute sti+hlt when timer interrupts are not running.
    if pit::ticks() == 0 {
        task::yield_now();
        if let Some((uaddr, expected)) = watch_uaddr {
            if unsafe { read_volatile(uaddr as *const u32) } != expected {
                return true;
            }
        }
        return false;
    }

    let was_preempt = task::preempt_stats().enabled;
    let max_iters = (target_ms.saturating_sub(now) / 10)
        .saturating_mul(4)
        .saturating_add(16)
        .min(128);
    let mut iters = 0u64;
    while monotonic_now_ms() < target_ms && iters < max_iters {
        if let Some((uaddr, expected)) = watch_uaddr {
            if unsafe { read_volatile(uaddr as *const u32) } != expected {
                return true;
            }
        }
        if was_preempt {
            task::set_preempt_enabled(false);
        }
        cpu::sti_and_hlt();
        cpu::cli();
        if was_preempt {
            task::set_preempt_enabled(true);
        }
        task::yield_now();
        iters = iters.saturating_add(1);
    }
    if let Some((uaddr, expected)) = watch_uaddr {
        if unsafe { read_volatile(uaddr as *const u32) } != expected {
            return true;
        }
    }
    false
}

fn find_next_runnable_thread_idx(rt: &UserRuntime) -> Option<usize> {
    let n = rt.threads.len();
    if n <= 1 {
        return None;
    }
    let cur = rt.active_thread_idx % n;
    for step in 1..n {
        let idx = (cur + step) % n;
        if rt.threads[idx].state == UserThreadState::Runnable {
            return Some(idx);
        }
    }
    None
}

fn switch_to_next_runnable_thread(
    rt: &mut UserRuntime,
    regs: &mut SyscallRegs,
    save_ret: i64,
    new_state: UserThreadState,
) -> Option<i64> {
    let _ = promote_expired_timed_futex_waiters(rt, monotonic_now_ms());
    let next_idx = find_next_runnable_thread_idx(rt)?;
    let cur_idx = rt.active_thread_idx;
    if cur_idx >= rt.threads.len() || cur_idx == next_idx {
        return None;
    }

    let cur_fs = unsafe { rdmsr(IA32_FS_BASE) };
    {
        let cur = &mut rt.threads[cur_idx];
        cur.regs = *regs;
        cur.regs.rax = save_ret as u64;
        cur.state = new_state;
        cur.fs_base = cur_fs;
        cpu::fxsave64_to(&mut cur.fxsave);
    }

    let next_rax = {
        let next = &rt.threads[next_idx];
        *regs = next.regs;
        rt.active_thread_idx = next_idx;
        rt.active_tid = next.tid;
        rt.in_thread = next.tid != rt.pid;
        rt.fs_base = next.fs_base;
        unsafe { wrmsr(IA32_FS_BASE, next.fs_base) };
        cpu::fxrstor64_from(&next.fxsave);
        next.regs.rax as i64
    };
    rt.thread_syscall_budget = 0;

    Some(next_rax)
}

fn maybe_cooperative_thread_yield(
    rt: &mut UserRuntime,
    regs: &mut SyscallRegs,
    completed_ret: i64,
) -> i64 {
    if rt.threads.len() <= 1 {
        return completed_ret;
    }
    let _ = promote_expired_timed_futex_waiters(rt, monotonic_now_ms());
    if find_next_runnable_thread_idx(rt).is_none() {
        return completed_ret;
    }
    rt.thread_syscall_budget = rt.thread_syscall_budget.saturating_add(1);
    if rt.thread_syscall_budget >= THREAD_COOP_YIELD_BUDGET {
        rt.thread_syscall_budget = 0;
        if let Some(next_rax) =
            switch_to_next_runnable_thread(rt, regs, completed_ret, UserThreadState::Runnable)
        {
            return next_rax;
        }
    }
    completed_ret
}

fn wake_futex_waiters(rt: &mut UserRuntime, uaddr: u64, max_wake: u32) -> u32 {
    let n = rt.threads.len();
    if n <= 1 || max_wake == 0 {
        return 0;
    }
    let cur = rt.active_thread_idx % n;
    let mut woken: u32 = 0;
    for step in 1..n {
        if woken >= max_wake {
            break;
        }
        let idx = (cur + step) % n;
        if rt.threads[idx].state.is_blocked_on_futex(uaddr) {
            rt.threads[idx].state = UserThreadState::Runnable;
            rt.threads[idx].regs.rax = 0;
            woken = woken.saturating_add(1);
        }
    }
    if woken > 0 {
        crate::user::futex::record_wake(woken as u64);
    }
    woken
}

#[allow(clippy::too_many_arguments)]
fn handle_sys_futex(
    rt: &mut UserRuntime,
    regs: &mut SyscallRegs,
    uaddr: u64,
    op: u64,
    val: u32,
    a4_timeout_or_val2: u64,
    a5_uaddr2: u64,
    a6_val3: u64,
) -> i64 {
    use crate::user::futex::{
        FUTEX_CLOCK_REALTIME, FUTEX_CMD_MASK, FUTEX_CMP_REQUEUE, FUTEX_REQUEUE, FUTEX_WAIT,
        FUTEX_WAIT_BITSET, FUTEX_WAKE, FUTEX_WAKE_BITSET,
    };

    if uaddr == 0 || !verify_user_range(uaddr, 4, 4) {
        return EFAULT;
    }
    if (uaddr & 3) != 0 {
        return EINVAL;
    }

    let cmd = op & FUTEX_CMD_MASK;
    match cmd {
        FUTEX_WAIT | FUTEX_WAIT_BITSET => {
            let timed_spec: Option<(u64, u64)> = if a4_timeout_or_val2 != 0 {
                if !verify_user_range(a4_timeout_or_val2, 16, 16) {
                    return EFAULT;
                }
                let tv_sec = unsafe { core::ptr::read_unaligned(a4_timeout_or_val2 as *const i64) };
                let tv_nsec =
                    unsafe { core::ptr::read_unaligned((a4_timeout_or_val2 + 8) as *const i64) };
                if tv_sec < 0 || tv_nsec < 0 || tv_nsec >= 1_000_000_000 {
                    return EINVAL;
                }
                let start_ns = monotonic_now_ns();
                let start_ms = start_ns / 1_000_000;
                if cmd == FUTEX_WAIT_BITSET {
                    let target_ns = (tv_sec as u64)
                        .saturating_mul(1_000_000_000)
                        .saturating_add(tv_nsec as u64);
                    let clock_now_ns = if (op & FUTEX_CLOCK_REALTIME) != 0 {
                        realtime_now_ns()
                    } else {
                        start_ns
                    };
                    let rel_ns = target_ns.saturating_sub(clock_now_ns);
                    let wait_ms = rel_ns / 1_000_000;
                    let dl_ms = if wait_ms == 0 && rel_ns == 0 {
                        start_ms
                    } else {
                        start_ns
                            .saturating_add(rel_ns)
                            .saturating_add(999_999)
                            / 1_000_000
                    };
                    Some((wait_ms, dl_ms))
                } else {
                    let wait_ms = (tv_sec as u64)
                        .saturating_mul(1000)
                        .saturating_add((tv_nsec as u64) / 1_000_000);
                    let rel_ns = (tv_sec as u64)
                        .saturating_mul(1_000_000_000)
                        .saturating_add(tv_nsec as u64);
                    let dl_ms = if wait_ms == 0 {
                        start_ms
                    } else {
                        start_ns
                            .saturating_add(rel_ns)
                            .saturating_add(999_999)
                            / 1_000_000
                    };
                    Some((wait_ms, dl_ms))
                }
            } else {
                None
            };

            let cur = unsafe { read_volatile(uaddr as *const u32) };
            if cur != val {
                crate::user::futex::record_contention();
                return EAGAIN;
            }
            let has_other_waiter = rt
                .threads
                .iter()
                .any(|t| t.state.is_blocked_on_futex(uaddr));

            let _ = promote_expired_timed_futex_waiters(rt, monotonic_now_ms());

            if let Some((wait_ms, deadline_ms)) = timed_spec {
                if wait_ms > 0 && find_next_runnable_thread_idx(rt).is_some() {
                    if let Some(next_rax) = switch_to_next_runnable_thread(
                        rt,
                        regs,
                        0,
                        UserThreadState::BlockedFutexTimed(uaddr, deadline_ms),
                    ) {
                        crate::user::futex::record_wait(has_other_waiter);
                        return next_rax;
                    }
                }
                crate::user::futex::record_wait(has_other_waiter);
                if wait_ms == 0 {
                    task::yield_now();
                    if unsafe { read_volatile(uaddr as *const u32) } != val {
                        return 0;
                    }
                    return ETIMEDOUT;
                }
                if bounded_wait_until_ms(deadline_ms, Some((uaddr, val))) {
                    return 0;
                }
                return ETIMEDOUT;
            }

            if let Some(next_rax) = switch_to_next_runnable_thread(
                rt,
                regs,
                0,
                UserThreadState::BlockedFutex(uaddr),
            ) {
                crate::user::futex::record_wait(has_other_waiter);
                return next_rax;
            }
            crate::user::futex::record_wait(has_other_waiter);
            task::yield_now();
            EAGAIN
        }
        FUTEX_WAKE | FUTEX_WAKE_BITSET => {
            if val == 0 {
                return 0;
            }
            let woken = wake_futex_waiters(rt, uaddr, val);
            if woken > 0 {
                return woken as i64;
            }
            let user_cr3 = unsafe { (*rt.user_space).pml4_phys() };
            crate::user::futex::futex_wake(user_cr3, uaddr, val)
        }
        FUTEX_REQUEUE | FUTEX_CMP_REQUEUE => {
            if a5_uaddr2 == 0 || !verify_user_range(a5_uaddr2, 4, 4) {
                return EFAULT;
            }
            if (a5_uaddr2 & 3) != 0 {
                return EINVAL;
            }
            if cmd == FUTEX_CMP_REQUEUE {
                let cur = unsafe { read_volatile(uaddr as *const u32) };
                if cur != a6_val3 as u32 {
                    crate::user::futex::record_contention();
                    return EAGAIN;
                }
            }
            let n = rt.threads.len();
            let cur_idx = rt.active_thread_idx % n.max(1);
            let requeue_limit = a4_timeout_or_val2 as u32;
            let mut woken: u32 = 0;
            let mut requeued: u32 = 0;
            for step in 1..n {
                let idx = (cur_idx + step) % n;
                match rt.threads[idx].state {
                    UserThreadState::BlockedFutex(a) if a == uaddr => {
                        if woken < val {
                            rt.threads[idx].state = UserThreadState::Runnable;
                            rt.threads[idx].regs.rax = 0;
                            woken = woken.saturating_add(1);
                        } else if requeued < requeue_limit {
                            rt.threads[idx].state = UserThreadState::BlockedFutex(a5_uaddr2);
                            requeued = requeued.saturating_add(1);
                        } else {
                            break;
                        }
                    }
                    UserThreadState::BlockedFutexTimed(a, dl) if a == uaddr => {
                        if woken < val {
                            rt.threads[idx].state = UserThreadState::Runnable;
                            rt.threads[idx].regs.rax = 0;
                            woken = woken.saturating_add(1);
                        } else if requeued < requeue_limit {
                            rt.threads[idx].state =
                                UserThreadState::BlockedFutexTimed(a5_uaddr2, dl);
                            requeued = requeued.saturating_add(1);
                        } else {
                            break;
                        }
                    }
                    _ => {}
                }
            }
            if woken > 0 {
                crate::user::futex::record_wake(woken as u64);
            }
            (woken as i64).saturating_add(requeued as i64)
        }
        _ => ENOSYS,
    }
}

fn handle_sys_fork_common(
    rt: &mut UserRuntime,
    regs: &SyscallRegs,
    child_stack: u64,
    clone_flags: u64,
    parent_tid_ptr: u64,
    child_tid_ptr: u64,
) -> i64 {
    if child_stack != 0 && (child_stack < PAGE_SIZE || child_stack >= USER_ADDR_LIMIT) {
        return EINVAL;
    }
    let depth = NEST_DEPTH.load(Ordering::Acquire);
    if depth >= MAX_NEST_DEPTH {
        return EAGAIN;
    }
    let Some(mut child_space) = (unsafe { (*rt.user_space).clone_cow() }) else {
        return ENOMEM;
    };
    let parent_cr3 = unsafe { (*rt.user_space).pml4_phys() };
    let child_cr3 = child_space.pml4_phys();
    let child_pid = proc::register_start(rt.pid, &rt.exe_path);

    if (clone_flags & CLONE_PARENT_SETTID) != 0
        && parent_tid_ptr != 0
        && verify_user_write_range(parent_tid_ptr, 4, 4)
    {
        unsafe {
            core::ptr::write_unaligned(parent_tid_ptr as *mut i32, child_pid as i32);
        }
    }
    if (clone_flags & CLONE_CHILD_SETTID) != 0
        && child_tid_ptr >= PAGE_SIZE
        && child_tid_ptr.saturating_add(4) < USER_ADDR_LIMIT
    {
        let page = child_tid_ptr & !(PAGE_SIZE - 1);
        let off = (child_tid_ptr - page) as usize;
        if off + 4 <= PAGE_SIZE as usize {
            if let Ok(phys) = child_space.ensure_user_page(page, true) {
                let hhdm = vmm::hhdm_offset();
                unsafe {
                    core::ptr::write_unaligned(
                        ((phys + hhdm) as *mut u8).add(off) as *mut i32,
                        child_pid as i32,
                    );
                }
            }
        }
    }

    let mut child_rt = Box::new(UserRuntime::new_for_process(
        child_pid,
        rt.pid,
        rt.uid,
        rt.gid,
        &mut child_space as *mut UserAddressSpace,
        rt.brk_base,
        &rt.stdin,
        rt.log_stdout,
    ));
    child_rt.app_id = rt.app_id.clone();
    child_rt.cwd = rt.cwd.clone();
    child_rt.exe_path = rt.exe_path.clone();
    child_rt.umask = rt.umask;
    child_rt.stdin_pos = rt.stdin_pos;
    child_rt.brk_cur = rt.brk_cur;
    child_rt.mmap_next = rt.mmap_next;
    child_rt.dynamic_mapped_bytes = rt.dynamic_mapped_bytes;
    child_rt.fs_base = rt.fs_base;
    if let Some(main_slot) = child_rt.threads.get_mut(0) {
        main_slot.fs_base = rt.fs_base;
        if (clone_flags & CLONE_CHILD_CLEARTID) != 0
            && child_tid_ptr >= PAGE_SIZE
            && child_tid_ptr < USER_ADDR_LIMIT
        {
            main_slot.clear_child_tid = child_tid_ptr;
        }
    }
    child_rt.vmas = rt.vmas.clone();
    child_rt.signals = rt.signals;

    for i in 0..3 {
        if let Some(ref f) = rt.stdio_redir[i] {
            child_rt.stdio_redir[i] = clone_fd_for_fork(f);
        }
    }
    for i in 0..MAX_OPEN_FDS {
        if let Some(ref f) = rt.files[i] {
            child_rt.files[i] = clone_fd_for_fork(f);
        }
    }

    let child_rsp = if child_stack != 0 {
        child_stack
    } else {
        regs.user_rsp
    };

    let (
        saved_kernel_rsp,
        saved_kernel_cr3,
        saved_stack_top,
        saved_user_rsp,
        saved_fs_base,
        saved_runtime_ptr,
    ) = unsafe {
        let saved = (
            KERNEL_SAVE_RSP,
            KERNEL_CR3_VAL,
            SYSCALL_STACK_TOP,
            USER_RSP_SCRATCH,
            rdmsr(IA32_FS_BASE),
            USER_RUNTIME_PTR.load(Ordering::Acquire),
        );
        NEST_DEPTH.store(depth + 1, Ordering::Release);
        SYSCALL_STACK_TOP = (SYSCALL_STACKS[depth].0.get() as u64) + SYSCALL_STACK_SIZE as u64;
        KERNEL_CR3_VAL = parent_cr3;
        USER_RUNTIME_PTR.store(&mut *child_rt as *mut UserRuntime as usize, Ordering::Release);
        wrmsr(IA32_FS_BASE, child_rt.fs_base);
        saved
    };

    let child_exit = unsafe {
        enter_user_fork_trampoline(
            regs.rcx,
            child_rsp,
            regs as *const SyscallRegs as u64,
            child_cr3,
        )
    };

    unsafe {
        KERNEL_SAVE_RSP = saved_kernel_rsp;
        KERNEL_CR3_VAL = saved_kernel_cr3;
        SYSCALL_STACK_TOP = saved_stack_top;
        USER_RSP_SCRATCH = saved_user_rsp;
        wrmsr(IA32_FS_BASE, saved_fs_base);
        USER_RUNTIME_PTR.store(saved_runtime_ptr, Ordering::Release);
        NEST_DEPTH.store(depth, Ordering::Release);
    }

    let _ = crate::user::futex::clear_address_space(child_cr3);
    let child_out = child_rt.finish_and_take_stdout();
    if !child_out.is_empty() && rt.stdout.len() < MAX_USER_STDOUT_BYTES {
        let remain = MAX_USER_STDOUT_BYTES - rt.stdout.len();
        let bytes = child_out.as_bytes();
        rt.stdout.extend_from_slice(&bytes[..bytes.len().min(remain)]);
    }
    proc::mark_exit(child_pid, child_exit, &child_out);
    drop(child_rt);
    drop(child_space);
    child_pid as i64
}

fn resolve_exec_binary(
    rt: &UserRuntime,
    raw_path: &str,
    envp: &[String],
) -> Result<(String, Vec<u8>), i64> {
    if raw_path.contains('/') {
        let norm = resolve_user_path_at(rt, AT_FDCWD, raw_path)?;
        if norm.is_empty() || fs::is_dir(&norm) {
            return Err(EACCES);
        }
        if let Some(bytes) = fs::read(&norm) {
            return Ok((norm, bytes));
        }
        if let Some(rest) = norm.strip_prefix("bin/") {
            let alt = format!("disk/bin/{}", rest);
            if let Some(bytes) = fs::read(&alt) {
                return Ok((alt, bytes));
            }
        }
        return Err(ENOENT);
    }

    let path_env = envp
        .iter()
        .find_map(|e| e.strip_prefix("PATH="))
        .unwrap_or("/opt/gcc/bin:/disk/bin:/bin:/usr/bin");

    for dir in path_env.split(':') {
        let cand_norm = if dir.is_empty() {
            match resolve_user_path_at(rt, AT_FDCWD, raw_path) {
                Ok(n) => n,
                Err(_) => continue,
            }
        } else if dir.starts_with('/') {
            match resolve_path_with_base(dir, raw_path) {
                Some(n) => n,
                None => continue,
            }
        } else {
            let joined = format!("{}/{}", dir, raw_path);
            match resolve_user_path_at(rt, AT_FDCWD, &joined) {
                Ok(n) => n,
                Err(_) => continue,
            }
        };
        if cand_norm.is_empty() || fs::is_dir(&cand_norm) {
            continue;
        }
        if let Some(bytes) = fs::read(&cand_norm) {
            return Ok((cand_norm, bytes));
        }
        if let Some(rest) = cand_norm.strip_prefix("bin/") {
            let alt = format!("disk/bin/{}", rest);
            if let Some(bytes) = fs::read(&alt) {
                return Ok((alt, bytes));
            }
        }
    }
    Err(ENOENT)
}

fn handle_sys_execve(
    rt: &mut UserRuntime,
    path_ptr: u64,
    argv_ptr: u64,
    envp_ptr: u64,
    _policy: SandboxPolicy,
) -> i64 {
    let Some(raw_path) = read_user_cstr(path_ptr, MAX_USER_PATH_LEN) else {
        return EFAULT;
    };
    if raw_path.is_empty() {
        return ENOENT;
    }

    let mut argv_owned: Vec<String> = Vec::new();
    if argv_ptr != 0 {
        for idx in 0..MAX_EXEC_ARGS {
            let slot_addr = match argv_ptr.checked_add((idx as u64) * 8) {
                Some(a) => a,
                None => return EFAULT,
            };
            if !verify_user_range(slot_addr, 8, 8) {
                return EFAULT;
            }
            let ptr = unsafe { core::ptr::read_unaligned(slot_addr as *const u64) };
            if ptr == 0 {
                break;
            }
            let Some(s) = read_user_cstr(ptr, MAX_EXEC_STR_LEN) else {
                return EFAULT;
            };
            argv_owned.push(s);
        }
    }
    if argv_owned.is_empty() {
        argv_owned.push(raw_path.clone());
    }

    let mut envp_owned: Vec<String> = Vec::new();
    if envp_ptr != 0 {
        for idx in 0..MAX_EXEC_ENVS {
            let slot_addr = match envp_ptr.checked_add((idx as u64) * 8) {
                Some(a) => a,
                None => return EFAULT,
            };
            if !verify_user_range(slot_addr, 8, 8) {
                return EFAULT;
            }
            let ptr = unsafe { core::ptr::read_unaligned(slot_addr as *const u64) };
            if ptr == 0 {
                break;
            }
            let Some(s) = read_user_cstr(ptr, MAX_EXEC_STR_LEN) else {
                return EFAULT;
            };
            envp_owned.push(s);
        }
    }

    let depth = NEST_DEPTH.load(Ordering::Acquire);
    if depth >= MAX_NEST_DEPTH {
        return EAGAIN;
    }

    let (resolved_norm, bytes) = match resolve_exec_binary(rt, &raw_path, &envp_owned) {
        Ok(pair) => pair,
        Err(e) => return e,
    };
    if bytes.len() < 64 || &bytes[0..4] != b"\x7FELF" {
        return ENOEXEC;
    }

    let abs_exe_path = format!("/{}", resolved_norm);
    let argv_refs: Vec<&str> = argv_owned.iter().map(|s| s.as_str()).collect();
    let envp_refs: Vec<&str> = envp_owned.iter().map(|s| s.as_str()).collect();

    let mut prepared = match crate::user::elf::prepare_elf_image_full(
        &bytes,
        &argv_refs,
        &envp_refs,
        Some(&abs_exe_path),
    ) {
        Ok(p) => p,
        Err(_) => return ENOEXEC,
    };
    // Release raw ELF buffer immediately before entering Ring-3 so large tools (cc1/ld) reclaim kernel heap.
    drop(bytes);

    // Point of no return: reset multi-thread context and close FD_CLOEXEC descriptors
    rt.reset_threads_for_exec();
    for fd in 0..3 {
        if rt.stdio_redir[fd]
            .as_ref()
            .is_some_and(|f| (f.fd_flags & 1) != 0)
        {
            close_fd_slot(rt, fd as u64);
        }
    }
    for idx in 0..MAX_OPEN_FDS {
        if rt.files[idx]
            .as_ref()
            .is_some_and(|f| (f.fd_flags & 1) != 0)
        {
            close_fd_slot(rt, (idx + 3) as u64);
        }
    }

    proc::update_program(rt.pid, &abs_exe_path);

    let new_cr3 = prepared.user_space.pml4_phys();
    let mut exec_rt = Box::new(UserRuntime::new_for_process(
        rt.pid,
        rt.ppid,
        rt.uid,
        rt.gid,
        &mut *prepared.user_space as *mut UserAddressSpace,
        prepared.brk_base,
        &[],
        rt.log_stdout,
    ));
    exec_rt.app_id = rt.app_id.clone();
    exec_rt.cwd = rt.cwd.clone();
    exec_rt.exe_path = abs_exe_path;
    exec_rt.umask = rt.umask;
    exec_rt.stdin = core::mem::take(&mut rt.stdin);
    exec_rt.stdin_pos = rt.stdin_pos;
    exec_rt.stdio_redir = core::mem::replace(&mut rt.stdio_redir, [const { None }; 3]);
    exec_rt.files = core::mem::replace(&mut rt.files, alloc::vec![None; MAX_OPEN_FDS]);
    exec_rt.unix_socks = core::mem::take(&mut rt.unix_socks);
    exec_rt.netlink_socks = core::mem::take(&mut rt.netlink_socks);
    exec_rt.epolls = core::mem::take(&mut rt.epolls);
    exec_rt.memfds = core::mem::take(&mut rt.memfds);
    exec_rt.eventfds = core::mem::take(&mut rt.eventfds);
    exec_rt.signalfds = core::mem::take(&mut rt.signalfds);
    exec_rt.timerfds = core::mem::take(&mut rt.timerfds);
    exec_rt.io_urings = core::mem::replace(&mut rt.io_urings, [const { None }; MAX_IO_URING_RINGS]);
    exec_rt.signals.blocked_mask = rt.signals.blocked_mask;

    let caller_cr3 = unsafe { (*rt.user_space).pml4_phys() };
    let (
        saved_kernel_rsp,
        saved_kernel_cr3,
        saved_stack_top,
        saved_user_rsp,
        saved_fs_base,
        saved_runtime_ptr,
    ) = unsafe {
        let saved = (
            KERNEL_SAVE_RSP,
            KERNEL_CR3_VAL,
            SYSCALL_STACK_TOP,
            USER_RSP_SCRATCH,
            rdmsr(IA32_FS_BASE),
            USER_RUNTIME_PTR.load(Ordering::Acquire),
        );
        NEST_DEPTH.store(depth + 1, Ordering::Release);
        SYSCALL_STACK_TOP = (SYSCALL_STACKS[depth].0.get() as u64) + SYSCALL_STACK_SIZE as u64;
        KERNEL_CR3_VAL = caller_cr3;
        USER_RUNTIME_PTR.store(&mut *exec_rt as *mut UserRuntime as usize, Ordering::Release);
        wrmsr(IA32_FS_BASE, 0);
        saved
    };

    let exec_exit = unsafe { enter_user_trampoline(prepared.entry, prepared.user_rsp, new_cr3) };

    unsafe {
        KERNEL_SAVE_RSP = saved_kernel_rsp;
        KERNEL_CR3_VAL = saved_kernel_cr3;
        SYSCALL_STACK_TOP = saved_stack_top;
        USER_RSP_SCRATCH = saved_user_rsp;
        wrmsr(IA32_FS_BASE, saved_fs_base);
        USER_RUNTIME_PTR.store(saved_runtime_ptr, Ordering::Release);
        NEST_DEPTH.store(depth, Ordering::Release);
    }

    let _ = crate::user::futex::clear_address_space(new_cr3);
    let exec_out = exec_rt.finish_and_take_stdout();
    if !exec_out.is_empty() && rt.stdout.len() < MAX_USER_STDOUT_BYTES {
        let remain = MAX_USER_STDOUT_BYTES - rt.stdout.len();
        let out_bytes = exec_out.as_bytes();
        rt.stdout
            .extend_from_slice(&out_bytes[..out_bytes.len().min(remain)]);
    }
    drop(exec_rt);
    drop(prepared);

    if crate::user::r3sched::is_active() {
        crate::user::r3sched::on_active_task_exit(exec_exit);
    }
    unsafe { syscall_return_to_kernel(exec_exit) }
}

fn deliver_pending_signal(
    rt: &mut UserRuntime,
    regs: &mut SyscallRegs,
    syscall_ret: i64,
) -> Option<i64> {
    use crate::user::signal::{SigTrampolineFrame, SignalState, SIG_DFL, SIG_IGN};

    loop {
        let (sig, act) = rt.signals.pop_pending()?;
        if act.handler == SIG_IGN {
            continue;
        }
        if act.handler == SIG_DFL {
            if SignalState::is_default_fatal(sig) {
                if crate::user::r3sched::is_active() {
                    crate::user::r3sched::on_active_task_exit(-(sig as i64));
                }
                unsafe { syscall_return_to_kernel(-(sig as i64)) }
            }
            continue;
        }
        if act.handler < PAGE_SIZE
            || act.handler >= USER_ADDR_LIMIT
            || act.restorer < PAGE_SIZE
            || act.restorer >= USER_ADDR_LIMIT
        {
            return None;
        }
        let frame_size = core::mem::size_of::<SigTrampolineFrame>() as u64;
        // Skip the 128-byte System V red zone and align `frame_base % 16 == 8` so handler entry
        // matches `call` stack alignment (`(%rsp + 8) % 16 == 0`) with `restorer_ret` at `[%rsp]`.
        let aligned_top = regs
            .user_rsp
            .saturating_sub(128)
            .saturating_sub(frame_size)
            & !15;
        let frame_base = aligned_top.saturating_sub(8);
        if frame_base < PAGE_SIZE || !verify_user_write_range(frame_base, frame_size, frame_size) {
            return None;
        }

        let frame = SigTrampolineFrame {
            restorer_ret: act.restorer,
            signum: sig as u64,
            old_blocked_mask: rt.signals.blocked_mask,
            saved_rip: regs.rcx,
            saved_rsp: regs.user_rsp,
            saved_rflags: regs.r11,
            saved_rax: syscall_ret as u64,
            saved_rbx: regs.rbx,
            saved_rcx: regs.rcx,
            saved_rdx: regs.rdx,
            saved_rsi: regs.rsi,
            saved_rdi: regs.rdi,
            saved_rbp: regs.rbp,
            saved_r8: regs.r8,
            saved_r9: regs.r9,
            saved_r10: regs.r10,
            saved_r11: regs.r11,
            saved_r12: regs.r12,
            saved_r13: regs.r13,
            saved_r14: regs.r14,
            saved_r15: regs.r15,
        };
        unsafe {
            core::ptr::write(frame_base as *mut SigTrampolineFrame, frame);
        }
        rt.signals.blocked_mask = rt.signals.handler_mask(sig, act);
        regs.rcx = act.handler;
        regs.user_rsp = frame_base;
        regs.rdi = sig as u64;
        regs.rsi = 0;
        regs.rdx = 0;
        return Some(0);
    }
}

fn handle_sys_rt_sigaction(
    rt: &mut UserRuntime,
    sig: u64,
    act_ptr: u64,
    oldact_ptr: u64,
    sigsetsize: u64,
) -> i64 {
    use crate::user::signal::SigAction;

    if sigsetsize != 8 {
        return EINVAL;
    }
    let act_size = core::mem::size_of::<SigAction>() as u64;
    if (32..=64).contains(&sig) {
        if oldact_ptr != 0 {
            if !verify_user_write_range(oldact_ptr, act_size, act_size) {
                return EFAULT;
            }
            unsafe {
                core::ptr::write(oldact_ptr as *mut SigAction, SigAction::default_action());
            }
        }
        if act_ptr != 0 && !verify_user_range(act_ptr, act_size, act_size) {
            return EFAULT;
        }
        return 0;
    }
    if oldact_ptr != 0 {
        let old = match rt.signals.get_action(sig as u32) {
            Ok(a) => a,
            Err(e) => return e,
        };
        if !verify_user_write_range(oldact_ptr, act_size, act_size) {
            return EFAULT;
        }
        unsafe {
            core::ptr::write(oldact_ptr as *mut SigAction, old);
        }
    }
    if act_ptr != 0 {
        if !verify_user_range(act_ptr, act_size, act_size) {
            return EFAULT;
        }
        let act = unsafe { core::ptr::read(act_ptr as *const SigAction) };
        if let Err(e) = rt.signals.set_action(sig as u32, act) {
            return e;
        }
    }
    0
}

fn handle_sys_rt_sigprocmask(
    rt: &mut UserRuntime,
    regs: &mut SyscallRegs,
    how: u64,
    set_ptr: u64,
    oldset_ptr: u64,
    sigsetsize: u64,
) -> i64 {
    if sigsetsize != 8 {
        return EINVAL;
    }
    let old = rt.signals.blocked_mask;
    if oldset_ptr != 0 {
        if !verify_user_write_range(oldset_ptr, 8, 8) {
            return EFAULT;
        }
        unsafe {
            *(oldset_ptr as *mut u64) = old;
        }
    }
    if set_ptr != 0 {
        if !verify_user_range(set_ptr, 8, 8) {
            return EFAULT;
        }
        let set_val = unsafe { *(set_ptr as *const u64) };
        if let Err(e) = rt.signals.set_procmask(how, set_val) {
            return e;
        }
        if rt.signals.has_deliverable() {
            if let Some(ret) = deliver_pending_signal(rt, regs, 0) {
                return ret;
            }
        }
    }
    0
}

fn handle_sys_rt_sigreturn(rt: &mut UserRuntime, regs: &mut SyscallRegs) -> i64 {
    use crate::user::signal::SigTrampolineFrame;

    let frame_size = core::mem::size_of::<SigTrampolineFrame>() as u64;
    // Handler `ret` popped `restorer_ret` (8 bytes), so `frame_ptr = user_rsp - 8`.
    let frame_ptr = regs.user_rsp.wrapping_sub(8);
    if frame_ptr < PAGE_SIZE || !verify_user_range(frame_ptr, frame_size, frame_size) {
        return EFAULT;
    }
    let frame = unsafe { core::ptr::read(frame_ptr as *const SigTrampolineFrame) };
    rt.signals.blocked_mask = frame.old_blocked_mask;
    regs.rcx = frame.saved_rip;
    regs.user_rsp = frame.saved_rsp;
    regs.r11 = (frame.saved_rflags | 0x200) & !0x3000;
    regs.rbx = frame.saved_rbx;
    regs.rbp = frame.saved_rbp;
    regs.rdx = frame.saved_rdx;
    regs.rsi = frame.saved_rsi;
    regs.rdi = frame.saved_rdi;
    regs.r8 = frame.saved_r8;
    regs.r9 = frame.saved_r9;
    regs.r10 = frame.saved_r10;
    regs.r12 = frame.saved_r12;
    regs.r13 = frame.saved_r13;
    regs.r14 = frame.saved_r14;
    regs.r15 = frame.saved_r15;
    frame.saved_rax as i64
}

fn handle_sys_kill(rt: &mut UserRuntime, regs: &mut SyscallRegs, target_pid: i32, sig: u32) -> i64 {
    if target_pid as u32 == rt.pid {
        if sig == 0 {
            return 0;
        }
        if let Err(e) = rt.signals.queue_signal(sig) {
            return e;
        }
        if let Some(ret) = deliver_pending_signal(rt, regs, 0) {
            return ret;
        }
        return 0;
    }
    match proc::kill_pid(target_pid as u32, sig as i32) {
        Ok(()) => 0,
        Err(_) => ESRCH,
    }
}

fn handle_sys_clone(
    rt: &mut UserRuntime,
    regs: &SyscallRegs,
    flags: u64,
    child_stack: u64,
    parent_tid_ptr: u64,
    child_tid_ptr: u64,
    tls_ptr: u64,
) -> i64 {
    // Process-creation clone (musl posix_spawn CLONE_VM|CLONE_VFORK|SIGCHLD, or fork-like clone without CLONE_VM)
    if (flags & CLONE_THREAD) == 0 && ((flags & CLONE_VFORK) != 0 || (flags & CLONE_VM) == 0) {
        return handle_sys_fork_common(rt, regs, child_stack, flags, parent_tid_ptr, child_tid_ptr);
    }
    if (flags & CLONE_VM) == 0 || child_stack < PAGE_SIZE || child_stack >= USER_ADDR_LIMIT {
        return EINVAL;
    }
    if (flags & CLONE_SETTLS) != 0 && tls_ptr >= USER_ADDR_LIMIT {
        return EINVAL;
    }
    if rt.threads.len() >= MAX_PROCESS_THREADS {
        rt.reclaim_exited_threads();
    }
    if rt.threads.len() >= MAX_PROCESS_THREADS {
        return EAGAIN;
    }

    let child_tid = rt.next_tid;
    rt.next_tid = rt.next_tid.saturating_add(1);

    if (flags & CLONE_PARENT_SETTID) != 0
        && parent_tid_ptr != 0
        && verify_user_write_range(parent_tid_ptr, 4, 4)
    {
        unsafe {
            core::ptr::write_unaligned(parent_tid_ptr as *mut i32, child_tid as i32);
        }
    }
    if (flags & CLONE_CHILD_SETTID) != 0
        && child_tid_ptr != 0
        && verify_user_write_range(child_tid_ptr, 4, 4)
    {
        unsafe {
            core::ptr::write_unaligned(child_tid_ptr as *mut i32, child_tid as i32);
        }
    }

    let mut child_regs = *regs;
    child_regs.rax = 0;
    child_regs.user_rsp = child_stack;

    let child_fs = if (flags & CLONE_SETTLS) != 0 && tls_ptr != 0 {
        tls_ptr
    } else {
        rt.fs_base
    };
    let child_clear_tid = if (flags & CLONE_CHILD_CLEARTID) != 0
        && child_tid_ptr >= PAGE_SIZE
        && child_tid_ptr < USER_ADDR_LIMIT
    {
        child_tid_ptr
    } else {
        0
    };

    rt.threads.push(UserThreadSlot {
        tid: child_tid,
        state: UserThreadState::Runnable,
        regs: child_regs,
        fs_base: child_fs,
        fxsave: Box::new(crate::arch::cpu::Ring3FxSaveArea::default_user_state()),
        clear_child_tid: child_clear_tid,
    });

    child_tid as i64
}

fn handle_sys_exit_thread(rt: &mut UserRuntime, regs: &mut SyscallRegs, exit_code: i64) -> i64 {
    let clear_tid = rt
        .threads
        .get(rt.active_thread_idx)
        .map(|s| s.clear_child_tid)
        .unwrap_or(0);
    if clear_tid != 0 && verify_user_write_range(clear_tid, 4, 4) {
        unsafe {
            if (clear_tid & 3) == 0 {
                write_volatile(clear_tid as *mut u32, 0u32);
            } else {
                core::ptr::write_unaligned(clear_tid as *mut u32, 0u32);
            }
        }
        let _ = wake_futex_waiters(rt, clear_tid, 1);
    }

    if let Some(next_rax) =
        switch_to_next_runnable_thread(rt, regs, exit_code, UserThreadState::Exited)
    {
        return next_rax;
    }

    // If another thread is parked in BlockedFutexTimed, wait for its earliest deadline and resume it
    // instead of terminating the whole process prematurely.
    let mut earliest_dl: Option<u64> = None;
    for (idx, slot) in rt.threads.iter().enumerate() {
        if idx == rt.active_thread_idx {
            continue;
        }
        if let UserThreadState::BlockedFutexTimed(_, dl) = slot.state {
            earliest_dl = Some(match earliest_dl {
                Some(cur_min) => cur_min.min(dl),
                None => dl,
            });
        }
    }
    if let Some(dl) = earliest_dl {
        let _ = bounded_wait_until_ms(dl, None);
        let _ = promote_expired_timed_futex_waiters(rt, monotonic_now_ms().max(dl));
        if let Some(next_rax) =
            switch_to_next_runnable_thread(rt, regs, exit_code, UserThreadState::Exited)
        {
            return next_rax;
        }
    }

    if let Some(slot) = rt.threads.get_mut(rt.active_thread_idx) {
        slot.state = UserThreadState::Exited;
    }
    if crate::user::r3sched::is_active() {
        crate::user::r3sched::on_active_task_exit(exit_code);
    }
    unsafe { syscall_return_to_kernel(exit_code) }
}

fn handle_sys_tgkill(
    rt: &mut UserRuntime,
    regs: &mut SyscallRegs,
    tgid: i32,
    tid: i32,
    sig: u64,
    check_tgid: bool,
) -> i64 {
    if check_tgid && tgid != 0 && tgid as u32 != rt.pid {
        return ESRCH;
    }
    let target_exists = tid == rt.pid as i32
        || rt
            .threads
            .iter()
            .any(|t| t.tid == tid as u32 && t.state != UserThreadState::Exited);
    if sig == 0 {
        return if target_exists { 0 } else { ESRCH };
    }
    // musl internal SIGTIMER (32) / SIGCANCEL (33) / SIGSYNCCALL (34)
    if sig == 32 || sig == 33 || sig == 34 {
        return 0;
    }
    if !target_exists {
        return ESRCH;
    }
    if sig < 32 {
        if let Ok(act) = rt.signals.get_action(sig as u32) {
            if act.handler == crate::user::signal::SIG_IGN {
                return 0;
            }
            if act.has_user_handler() {
                return handle_sys_kill(rt, regs, rt.pid as i32, sig as u32);
            }
        }
    }
    let exit_sig = -(sig as i64);
    if crate::user::r3sched::is_active() {
        crate::user::r3sched::on_active_task_exit(exit_sig);
    }
    unsafe { syscall_return_to_kernel(exit_sig) }
}

fn handle_sys_win_open(rt: &UserRuntime, title_ptr: u64, w: u64, h: u64) -> i64 {
    if !crate::auth::keychain::tcc_enforce(&rt.app_id, "gui") {
        return EACCES;
    }
    let title = read_user_cstr(title_ptr, 96).unwrap_or_else(|| String::from("WMOS Ring-3 App"));
    match crate::gfx::winsrv::open_window(rt.pid, &title, w as usize, h as usize) {
        Ok(id) => id as i64,
        Err(_) => ENOMEM,
    }
}

fn handle_sys_clipboard(rt: &UserRuntime, op: u64, buf_ptr: u64, len: u64) -> i64 {
    if !crate::auth::keychain::tcc_enforce(&rt.app_id, "clipboard") {
        return EACCES;
    }
    let cap = len.min(4096);
    if cap == 0 || !verify_user_range(buf_ptr, cap, 4096) {
        return EFAULT;
    }
    if op == 1 {
        let slice = unsafe { core::slice::from_raw_parts(buf_ptr as *const u8, cap as usize) };
        let text = String::from_utf8_lossy(slice);
        crate::gfx::clipboard::set(&text);
        cap as i64
    } else {
        let cur = crate::gfx::clipboard::get();
        let bytes = cur.as_bytes();
        let take = bytes.len().min(cap as usize);
        if take > 0 {
            unsafe {
                copy_nonoverlapping(bytes.as_ptr(), buf_ptr as *mut u8, take);
            }
        }
        take as i64
    }
}

fn handle_sys_win_ime(win_id: u64, buf_ptr: u64, cap: u64) -> i64 {
    let lim = cap.min(256);
    if lim == 0 || !verify_user_range(buf_ptr, lim, 256) {
        return EFAULT;
    }
    let Some(txt) = crate::gfx::winsrv::poll_ime_text(win_id as u32) else {
        return 0;
    };
    let bytes = txt.as_bytes();
    let take = bytes.len().min(lim as usize);
    if take > 0 {
        unsafe {
            copy_nonoverlapping(bytes.as_ptr(), buf_ptr as *mut u8, take);
        }
    }
    take as i64
}

fn handle_sys_win_present(win_id: u64, pixels_ptr: u64, count: u64) -> i64 {
    let max_px = (crate::gfx::winsrv::MAX_WIN_W * crate::gfx::winsrv::MAX_WIN_H) as u64;
    if count == 0 || count > max_px {
        return EINVAL;
    }
    let byte_len = count.saturating_mul(4);
    if !verify_user_range(pixels_ptr, byte_len, max_px * 4) {
        return EFAULT;
    }
    let slice = unsafe { core::slice::from_raw_parts(pixels_ptr as *const u32, count as usize) };
    match crate::gfx::winsrv::present_pixels(win_id as u32, slice) {
        Ok(n) => n as i64,
        Err(_) => EINVAL,
    }
}

fn handle_sys_win_poll(win_id: u64, ev_ptr: u64) -> i64 {
    if !verify_user_range(ev_ptr, 12, 12) {
        return EFAULT;
    }
    if let Some(ev) = crate::gfx::winsrv::poll_event(win_id as u32) {
        unsafe {
            *(ev_ptr as *mut u32) = ev.kind;
            *((ev_ptr + 4) as *mut i32) = ev.a;
            *((ev_ptr + 8) as *mut i32) = ev.b;
        }
        1
    } else {
        unsafe {
            *(ev_ptr as *mut u32) = 0;
            *((ev_ptr + 4) as *mut i32) = 0;
            *((ev_ptr + 8) as *mut i32) = 0;
        }
        0
    }
}

// ============================================================================
// Linux ABI v80 Expansion: inotify, memfd+seals, SCM_RIGHTS, AF_NETLINK,
// eventfd2 / signalfd4 / timerfd, and io_uring (425 / 426 / 427)
// ============================================================================

fn handle_inotify_read(inst_id: u32, dst: &mut [u8]) -> i64 {
    let mut g = InotifyGuard::acquire(&INOTIFY_GLOBAL);
    let Some(slot) = g.slots_mut().iter_mut().find(|s| s.id == inst_id) else {
        return EBADF;
    };
    if slot.queue.is_empty() {
        return EAGAIN;
    }
    let mut written = 0usize;
    while let Some(front) = slot.queue.front() {
        let name_bytes = front.name.as_bytes();
        let padded_name_len = if name_bytes.is_empty() {
            0usize
        } else {
            (name_bytes.len() + 1 + 3) & !3
        };
        let rec_len = 16 + padded_name_len;
        if written + rec_len > dst.len() {
            if written == 0 {
                return EINVAL;
            }
            break;
        }
        let Some(ev) = slot.queue.pop_front() else {
            break;
        };
        let nb = ev.name.as_bytes();
        dst[written..written + 4].copy_from_slice(&ev.wd.to_le_bytes());
        dst[written + 4..written + 8].copy_from_slice(&ev.mask.to_le_bytes());
        dst[written + 8..written + 12].copy_from_slice(&ev.cookie.to_le_bytes());
        dst[written + 12..written + 16].copy_from_slice(&(padded_name_len as u32).to_le_bytes());
        if padded_name_len > 0 {
            let name_off = written + 16;
            dst[name_off..name_off + nb.len()].copy_from_slice(nb);
            for b in &mut dst[name_off + nb.len()..written + rec_len] {
                *b = 0;
            }
        }
        written += rec_len;
    }
    written as i64
}

fn handle_sys_inotify_init1(rt: &mut UserRuntime, flags: u64) -> i64 {
    let valid = (IN_NONBLOCK | IN_CLOEXEC) as u64;
    if (flags & !valid) != 0 {
        return EINVAL;
    }
    let nonblock = (flags & (IN_NONBLOCK as u64)) != 0;
    let cloexec = (flags & (IN_CLOEXEC as u64)) != 0;
    let inst_id = {
        let mut g = InotifyGuard::acquire(&INOTIFY_GLOBAL);
        if g.slots_mut().len() >= MAX_INOTIFY_INSTANCES {
            return EMFILE;
        }
        let id = g.alloc_id();
        g.slots_mut().push(InotifySlot {
            id,
            ref_count: 1,
            next_wd: 1,
            nonblock,
            watches: Vec::new(),
            queue: VecDeque::new(),
        });
        id
    };
    let file = OpenFile::with_meta(
        OpenFileKind::Inotify(inst_id),
        0,
        if cloexec { 1 } else { 0 },
        flags as u32,
        None,
    );
    match alloc_fd_slot(rt, file) {
        Some(fd) => fd as i64,
        None => {
            inotify_dec_ref(inst_id);
            ENOMEM
        }
    }
}

fn handle_sys_inotify_add_watch(rt: &UserRuntime, fd: u64, path_ptr: u64, mask: u32) -> i64 {
    if fd < 3 || (fd as usize) >= 3 + MAX_OPEN_FDS {
        return EBADF;
    }
    let Some(OpenFile { kind: OpenFileKind::Inotify(inst_id), .. }) = &rt.files[(fd as usize) - 3]
    else {
        return EBADF;
    };
    let eff_mask = mask & !IN_MASK_ADD;
    if eff_mask == 0 {
        return EINVAL;
    }
    let Some(raw) = read_user_cstr(path_ptr, MAX_USER_PATH_LEN) else {
        return EFAULT;
    };
    let norm = match resolve_user_path_at(rt, AT_FDCWD, &raw) {
        Ok(n) => n,
        Err(e) => return e,
    };
    if !norm.is_empty() && !fs::is_dir(&norm) && fs::file_size(&norm).is_none() {
        return ENOENT;
    }
    let inst_id = *inst_id;
    let mut g = InotifyGuard::acquire(&INOTIFY_GLOBAL);
    let Some(slot) = g.slots_mut().iter_mut().find(|s| s.id == inst_id) else {
        return EBADF;
    };
    if let Some(existing) = slot.watches.iter_mut().find(|w| w.path == norm) {
        if (mask & IN_MASK_ADD) != 0 {
            existing.mask |= eff_mask;
        } else {
            existing.mask = eff_mask;
        }
        existing.inotify_fd = fd as i32;
        return existing.wd as i64;
    }
    if slot.watches.len() >= 65536 || slot.next_wd == i32::MAX {
        return ENOMEM;
    }
    let wd = slot.next_wd;
    slot.next_wd += 1;
    slot.watches.push(InotifyWatchEntry {
        inotify_fd: fd as i32,
        wd,
        path: norm,
        mask: eff_mask,
    });
    wd as i64
}

fn handle_sys_inotify_rm_watch(rt: &UserRuntime, fd: u64, wd: i32) -> i64 {
    if fd < 3 || (fd as usize) >= 3 + MAX_OPEN_FDS {
        return EBADF;
    }
    if wd <= 0 {
        return EINVAL;
    }
    let Some(OpenFile { kind: OpenFileKind::Inotify(inst_id), .. }) = &rt.files[(fd as usize) - 3]
    else {
        return EBADF;
    };
    let inst_id = *inst_id;
    let mut g = InotifyGuard::acquire(&INOTIFY_GLOBAL);
    let Some(slot) = g.slots_mut().iter_mut().find(|s| s.id == inst_id) else {
        return EBADF;
    };
    let Some(pos) = slot.watches.iter().position(|w| w.wd == wd) else {
        return EINVAL;
    };
    slot.watches.remove(pos);
    0
}

fn handle_sys_memfd_create(rt: &mut UserRuntime, name_ptr: u64, flags: u32) -> i64 {
    if (flags & !(MFD_CLOEXEC | MFD_ALLOW_SEALING)) != 0 {
        return EINVAL;
    }
    let Some(name) = read_user_cstr(name_ptr, 250) else {
        return EFAULT;
    };
    let initial_seals = if (flags & MFD_ALLOW_SEALING) != 0 {
        0
    } else {
        F_SEAL_SEAL
    };
    let mid = rt.memfds.len();
    rt.memfds.push(MemfdObject {
        name,
        flags,
        seals: initial_seals,
        data: Vec::new(),
        ref_count: 1,
    });
    let fd_flags = if (flags & MFD_CLOEXEC) != 0 { 1 } else { 0 };
    let file = OpenFile::with_meta(
        OpenFileKind::Memfd(mid),
        0,
        fd_flags,
        O_RDWR as u32,
        None,
    );
    match alloc_fd_slot(rt, file) {
        Some(fd) => fd as i64,
        None => {
            if let Some(m) = rt.memfds.get_mut(mid) {
                m.ref_count = 0;
            }
            ENOMEM
        }
    }
}

fn handle_sys_fcntl(rt: &mut UserRuntime, fd: u64, cmd: u64, arg: u64) -> i64 {
    if !is_valid_fd(rt, fd) || (fd as usize) >= 3 + MAX_OPEN_FDS {
        return EBADF;
    }
    match cmd {
        F_DUPFD | F_DUPFD_CLOEXEC => {
            if arg >= (3 + MAX_OPEN_FDS) as u64 {
                return EINVAL;
            }
            let Some(mut cloned) = clone_fd_entry(rt, fd) else {
                return EBADF;
            };
            if cmd == F_DUPFD_CLOEXEC {
                cloned.fd_flags |= 1;
            }
            let min_slot = (arg as usize).saturating_sub(3);
            for i in min_slot..MAX_OPEN_FDS {
                if rt.files[i].is_none() {
                    rt.files[i] = Some(cloned);
                    return (i + 3) as i64;
                }
            }
            release_open_file(rt, cloned);
            EMFILE
        }
        F_GETFD => match get_open_file(rt, fd) {
            Some(f) => f.fd_flags as i64,
            None => 0,
        },
        F_SETFD => {
            if let Some(f) = get_open_file_mut(rt, fd) {
                f.fd_flags = (arg as u32) & 1;
            }
            0
        }
        F_GETFL => match get_open_file(rt, fd) {
            Some(f) => f.fl_flags as i64,
            None => {
                if fd == 0 {
                    0
                } else {
                    O_WRONLY as i64
                }
            }
        },
        F_SETFL => {
            if let Some(f) = get_open_file_mut(rt, fd) {
                f.fl_flags = arg as u32;
                if let OpenFileKind::InetSocket(ref sock) = f.kind {
                    let nb = (arg & O_NONBLOCK) != 0;
                    sock.with_lock(|s| s.nonblock = nb);
                }
            }
            0
        }
        F_ADD_SEALS => {
            let Some(OpenFile { kind: OpenFileKind::Memfd(mid), .. }) = get_open_file(rt, fd) else {
                return EINVAL;
            };
            let mid = *mid;
            let seals = arg as u32;
            if (arg >> 32) != 0 || (seals & !ALL_VALID_SEALS) != 0 {
                return EINVAL;
            }
            let Some(m) = rt.memfds.get_mut(mid) else {
                return EBADF;
            };
            if (m.seals & F_SEAL_SEAL) != 0 {
                return EPERM;
            }
            m.seals |= seals;
            0
        }
        F_GET_SEALS => {
            let Some(OpenFile { kind: OpenFileKind::Memfd(mid), .. }) = get_open_file(rt, fd) else {
                return EINVAL;
            };
            rt.memfds.get(*mid).map_or(EBADF, |m| m.seals as i64)
        }
        _ => 0,
    }
}

fn handle_sys_ftruncate(rt: &mut UserRuntime, fd: u64, length: i64) -> i64 {
    if length < 0 {
        return EINVAL;
    }
    if (fd as usize) >= 3 + MAX_OPEN_FDS {
        return EBADF;
    }
    let new_len = length as usize;
    let kind_opt = get_open_file(rt, fd).map(|f| f.kind.clone());
    match kind_opt {
        Some(OpenFileKind::Memfd(mid)) => {
            if new_len > MAX_MEMFD_BYTES {
                return ENOMEM;
            }
            let Some(m) = rt.memfds.get_mut(mid) else {
                return EBADF;
            };
            if (m.seals & F_SEAL_WRITE) != 0 {
                return EPERM;
            }
            let cur_len = m.data.len();
            if new_len < cur_len && (m.seals & F_SEAL_SHRINK) != 0 {
                return EPERM;
            }
            if new_len > cur_len && (m.seals & F_SEAL_GROW) != 0 {
                return EPERM;
            }
            m.data.resize(new_len, 0);
            0
        }
        Some(OpenFileKind::WriteFile(wf)) => {
            if new_len > MAX_WRITE_FILE_BYTES {
                return ENOMEM;
            }
            let p = wf.with_lock(|w| {
                w.buf.resize(new_len, 0);
                w.dirty = true;
                w.path.clone()
            });
            notify_vfs_inotify(&p, IN_MODIFY, 0);
            0
        }
        Some(_) => EINVAL,
        None => EBADF,
    }
}

fn handle_sys_fsync(rt: &mut UserRuntime, fd: u64) -> i64 {
    if !is_valid_fd(rt, fd) || (fd as usize) >= 3 + MAX_OPEN_FDS {
        return EBADF;
    }
    if let Some(OpenFile { kind: OpenFileKind::WriteFile(wf), .. }) = get_open_file(rt, fd) {
        let (path, buf) = wf.with_lock(|w| {
            w.dirty = false;
            (w.path.clone(), w.buf.clone())
        });
        let _ = fs::write(&path, &buf);
    }
    0
}

// ---- AF_NETLINK (NETLINK_ROUTE = 0) RTM_GETLINK / RTM_GETADDR framing ----

const NLMSG_ERROR: u16 = 2;
const NLMSG_DONE: u16 = 3;
const RTM_NEWLINK: u16 = 16;
const RTM_GETLINK: u16 = 18;
const RTM_NEWADDR: u16 = 20;
const RTM_GETADDR: u16 = 22;
const NLM_F_MULTI: u16 = 0x0002;
const NLM_F_ROOT: u16 = 0x0100;

const IFLA_ADDRESS: u16 = 1;
const IFLA_IFNAME: u16 = 3;
const IFLA_MTU: u16 = 4;

const IFA_ADDRESS: u16 = 1;
const IFA_LOCAL: u16 = 2;
const IFA_LABEL: u16 = 3;

const ARPHRD_ETHER: u16 = 1;
const ARPHRD_LOOPBACK: u16 = 772;
const IFF_UP: u32 = 1 << 0;
const IFF_BROADCAST: u32 = 1 << 1;
const IFF_LOOPBACK: u32 = 1 << 3;
const IFF_RUNNING: u32 = 1 << 6;
const IFF_MULTICAST: u32 = 1 << 12;

fn nl_align4(n: usize) -> usize {
    (n + 3) & !3
}

fn nl_push_attr(buf: &mut Vec<u8>, nla_type: u16, payload: &[u8]) {
    let raw_len = 4 + payload.len();
    let aligned = nl_align4(raw_len);
    buf.extend_from_slice(&(raw_len as u16).to_le_bytes());
    buf.extend_from_slice(&nla_type.to_le_bytes());
    buf.extend_from_slice(payload);
    for _ in raw_len..aligned {
        buf.push(0);
    }
}

fn nl_push_msg(out: &mut Vec<u8>, msg_type: u16, flags: u16, seq: u32, pid: u32, body: &[u8]) {
    let aligned_body = nl_align4(body.len());
    let total_len = 16 + aligned_body;
    out.extend_from_slice(&(total_len as u32).to_le_bytes());
    out.extend_from_slice(&msg_type.to_le_bytes());
    out.extend_from_slice(&flags.to_le_bytes());
    out.extend_from_slice(&seq.to_le_bytes());
    out.extend_from_slice(&pid.to_le_bytes());
    out.extend_from_slice(body);
    for _ in body.len()..aligned_body {
        out.push(0);
    }
}

fn netmask_prefix_len(mask: [u8; 4]) -> u8 {
    let v = u32::from_be_bytes(mask);
    if v == 0 {
        24
    } else {
        (v.leading_ones() as u8).clamp(1, 32)
    }
}

fn build_netlink_route_reply(req: &[u8], port_pid: u32) -> Vec<u8> {
    let mut out = Vec::new();
    if req.len() < 16 {
        let mut err_body = Vec::with_capacity(20);
        err_body.extend_from_slice(&(EINVAL as i32).to_le_bytes());
        err_body.resize(20, 0);
        nl_push_msg(&mut out, NLMSG_ERROR, 0, 0, port_pid, &err_body);
        return out;
    }
    let nlmsg_len = u32::from_le_bytes([req[0], req[1], req[2], req[3]]) as usize;
    let nlmsg_type = u16::from_le_bytes([req[4], req[5]]);
    let nlmsg_flags = u16::from_le_bytes([req[6], req[7]]);
    let nlmsg_seq = u32::from_le_bytes([req[8], req[9], req[10], req[11]]);
    if nlmsg_len < 16 || nlmsg_len > req.len() {
        let mut err_body = Vec::with_capacity(20);
        err_body.extend_from_slice(&(EINVAL as i32).to_le_bytes());
        err_body.extend_from_slice(&req[..16]);
        nl_push_msg(&mut out, NLMSG_ERROR, 0, nlmsg_seq, port_pid, &err_body);
        return out;
    }

    let live_mac = {
        let m = crate::net::local_mac();
        if m == [0; 6] {
            [0x52, 0x54, 0x00, 0x12, 0x34, 0x56]
        } else {
            m
        }
    };
    let cfg = crate::net::config();
    let live_ip = if cfg.ip == [0; 4] {
        [10, 0, 2, 15]
    } else {
        cfg.ip
    };
    let eth_prefix = netmask_prefix_len(cfg.netmask);
    let _ = nlmsg_flags & NLM_F_ROOT;

    match nlmsg_type {
        RTM_GETLINK => {
            // 1. Loopback interface "lo" (index 1)
            let mut b_lo = Vec::with_capacity(64);
            b_lo.push(0); // ifi_family = AF_UNSPEC
            b_lo.push(0); // ifi_pad
            b_lo.extend_from_slice(&ARPHRD_LOOPBACK.to_le_bytes());
            b_lo.extend_from_slice(&1i32.to_le_bytes());
            b_lo.extend_from_slice(&(IFF_UP | IFF_LOOPBACK | IFF_RUNNING).to_le_bytes());
            b_lo.extend_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
            nl_push_attr(&mut b_lo, IFLA_IFNAME, b"lo\0");
            nl_push_attr(&mut b_lo, IFLA_ADDRESS, &[0, 0, 0, 0, 0, 0]);
            nl_push_attr(&mut b_lo, IFLA_MTU, &65536u32.to_le_bytes());
            nl_push_msg(&mut out, RTM_NEWLINK, NLM_F_MULTI, nlmsg_seq, port_pid, &b_lo);

            // 2. Ethernet interface "eth0" (index 2)
            let mut b_eth = Vec::with_capacity(64);
            b_eth.push(0);
            b_eth.push(0);
            b_eth.extend_from_slice(&ARPHRD_ETHER.to_le_bytes());
            b_eth.extend_from_slice(&2i32.to_le_bytes());
            b_eth.extend_from_slice(
                &(IFF_UP | IFF_BROADCAST | IFF_RUNNING | IFF_MULTICAST).to_le_bytes(),
            );
            b_eth.extend_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
            nl_push_attr(&mut b_eth, IFLA_IFNAME, b"eth0\0");
            nl_push_attr(&mut b_eth, IFLA_ADDRESS, &live_mac);
            nl_push_attr(&mut b_eth, IFLA_MTU, &1500u32.to_le_bytes());
            nl_push_msg(&mut out, RTM_NEWLINK, NLM_F_MULTI, nlmsg_seq, port_pid, &b_eth);

            // 3. NLMSG_DONE terminator
            nl_push_msg(
                &mut out,
                NLMSG_DONE,
                NLM_F_MULTI,
                nlmsg_seq,
                port_pid,
                &0i32.to_le_bytes(),
            );
        }
        RTM_GETADDR => {
            // 1. Loopback IPv4 127.0.0.1/8 on "lo" (index 1)
            let mut a_lo = Vec::with_capacity(48);
            a_lo.push(2); // AF_INET
            a_lo.push(8); // prefixlen
            a_lo.push(0x80); // IFA_F_PERMANENT
            a_lo.push(254); // RT_SCOPE_HOST
            a_lo.extend_from_slice(&1u32.to_le_bytes());
            nl_push_attr(&mut a_lo, IFA_ADDRESS, &[127, 0, 0, 1]);
            nl_push_attr(&mut a_lo, IFA_LOCAL, &[127, 0, 0, 1]);
            nl_push_attr(&mut a_lo, IFA_LABEL, b"lo\0");
            nl_push_msg(&mut out, RTM_NEWADDR, NLM_F_MULTI, nlmsg_seq, port_pid, &a_lo);

            // 2. Primary IPv4 on "eth0" (index 2)
            let mut a_eth = Vec::with_capacity(48);
            a_eth.push(2); // AF_INET
            a_eth.push(eth_prefix);
            a_eth.push(0x80);
            a_eth.push(0); // RT_SCOPE_UNIVERSE
            a_eth.extend_from_slice(&2u32.to_le_bytes());
            nl_push_attr(&mut a_eth, IFA_ADDRESS, &live_ip);
            nl_push_attr(&mut a_eth, IFA_LOCAL, &live_ip);
            nl_push_attr(&mut a_eth, IFA_LABEL, b"eth0\0");
            nl_push_msg(&mut out, RTM_NEWADDR, NLM_F_MULTI, nlmsg_seq, port_pid, &a_eth);

            // 3. NLMSG_DONE terminator
            nl_push_msg(
                &mut out,
                NLMSG_DONE,
                NLM_F_MULTI,
                nlmsg_seq,
                port_pid,
                &0i32.to_le_bytes(),
            );
        }
        _ => {
            let mut err_body = Vec::with_capacity(20);
            err_body.extend_from_slice(&(EOPNOTSUPP as i32).to_le_bytes());
            err_body.extend_from_slice(&req[..16]);
            nl_push_msg(&mut out, NLMSG_ERROR, 0, nlmsg_seq, port_pid, &err_body);
        }
    }
    out
}

fn sync_netlink_proc_rmem(nl: &NetlinkSocket) {
    if let Some(pslot) = nl.proc_slot {
        let rmem: usize = nl.rx_queue.iter().map(|m| m.len()).sum();
        with_netlink_proc(|rows, _| {
            if pslot < MAX_NETLINK_PROC_ROWS && rows[pslot].in_use {
                rows[pslot].rmem = rmem as u32;
                rows[pslot].protocol = nl.protocol;
            }
        });
    }
}

fn handle_netlink_send(rt: &mut UserRuntime, nid: usize, req: &[u8]) -> i64 {
    let Some(nl) = rt.netlink_socks.get_mut(nid) else {
        return EBADF;
    };
    if nl.closed {
        return EBADF;
    }
    let reply = build_netlink_route_reply(req, nl.port_pid);
    if !reply.is_empty() {
        nl.rx_queue.push_back(reply);
        sync_netlink_proc_rmem(nl);
    }
    req.len() as i64
}

fn handle_netlink_recv_into(rt: &mut UserRuntime, nid: usize, dst: &mut [u8]) -> i64 {
    let Some(nl) = rt.netlink_socks.get_mut(nid) else {
        return EBADF;
    };
    let Some(front) = nl.rx_queue.pop_front() else {
        return EAGAIN;
    };
    if front.len() <= dst.len() {
        let n = front.len();
        dst[..n].copy_from_slice(&front);
        sync_netlink_proc_rmem(nl);
        return n as i64;
    }
    // Split on Netlink nlmsghdr boundary if caller supplied a small buffer
    let mut split = 0usize;
    while split + 16 <= front.len() {
        let mlen = nl_align4(u32::from_le_bytes([
            front[split],
            front[split + 1],
            front[split + 2],
            front[split + 3],
        ]) as usize);
        if mlen < 16 || split + mlen > front.len() || split + mlen > dst.len() {
            break;
        }
        split += mlen;
    }
    if split == 0 {
        let n = dst.len();
        dst.copy_from_slice(&front[..n]);
        sync_netlink_proc_rmem(nl);
        return n as i64;
    }
    dst[..split].copy_from_slice(&front[..split]);
    nl.rx_queue.push_front(front[split..].to_vec());
    sync_netlink_proc_rmem(nl);
    split as i64
}

fn write_kernel_sockaddr_nl(addr_ptr: u64, cap: u32) -> u32 {
    if addr_ptr != 0 && cap >= 12 && verify_user_write_range(addr_ptr, 12, 128) {
        unsafe {
            write_bytes(addr_ptr as *mut u8, 0, 12);
            core::ptr::write_unaligned(addr_ptr as *mut u16, AF_NETLINK as u16);
        }
        12
    } else {
        0
    }
}

fn handle_sys_sendto(
    rt: &mut UserRuntime,
    fd: u64,
    buf_ptr: u64,
    len: u64,
    dest_addr: u64,
    addrlen: u64,
) -> i64 {
    if fd >= 3 && (fd as usize) < 3 + MAX_OPEN_FDS {
        let inet_opt = match &rt.files[(fd as usize) - 3] {
            Some(OpenFile { kind: OpenFileKind::InetSocket(s), .. }) => Some(Arc::clone(s)),
            _ => None,
        };
        if let Some(sock) = inet_opt {
            let max_write = len.min(65536);
            if max_write > 0 && !verify_user_range(buf_ptr, max_write, 65536) {
                return EFAULT;
            }
            let slice = if max_write == 0 {
                &[]
            } else {
                unsafe { core::slice::from_raw_parts(buf_ptr as *const u8, max_write as usize) }
            };
            let dst_opt = if dest_addr != 0 && addrlen > 0 {
                match inet_parse_sockaddr_in(dest_addr, addrlen) {
                    Some(d) => Some(d),
                    None => return EINVAL,
                }
            } else {
                None
            };
            return inet_send_bytes(rt, &sock, slice, dst_opt);
        }
    }
    handle_sys_write(rt, fd, buf_ptr, len)
}

fn handle_sys_recvfrom(
    rt: &mut UserRuntime,
    fd: u64,
    buf_ptr: u64,
    len: u64,
    src_addr: u64,
    addrlen_ptr: u64,
) -> i64 {
    if fd >= 3 && (fd as usize) < 3 + MAX_OPEN_FDS {
        let inet_opt = match &rt.files[(fd as usize) - 3] {
            Some(OpenFile { kind: OpenFileKind::InetSocket(s), .. }) => Some(Arc::clone(s)),
            _ => None,
        };
        if let Some(sock) = inet_opt {
            let max_read = len.min(65536);
            if max_read > 0 && !verify_user_write_range(buf_ptr, max_read, 65536) {
                return EFAULT;
            }
            let dst = if max_read == 0 {
                &mut []
            } else {
                unsafe { core::slice::from_raw_parts_mut(buf_ptr as *mut u8, max_read as usize) }
            };
            return match inet_recv_into(rt, &sock, dst) {
                Ok((n, sip, sport)) => {
                    if src_addr != 0 && addrlen_ptr != 0 {
                        let _ = inet_write_sockaddr_in(src_addr, addrlen_ptr, sip, sport);
                    }
                    n as i64
                }
                Err(e) => e,
            };
        }
    }
    let n = handle_sys_read(rt, fd, buf_ptr, len);
    if n >= 0 && src_addr != 0 && addrlen_ptr != 0 && fd >= 3 && (fd as usize) < 3 + MAX_OPEN_FDS {
        let is_nl = matches!(
            rt.files[(fd as usize) - 3],
            Some(OpenFile { kind: OpenFileKind::NetlinkSocket(_), .. })
        );
        if is_nl && verify_user_write_range(addrlen_ptr, 4, 4) {
            let cap = unsafe { core::ptr::read_unaligned(addrlen_ptr as *const u32) };
            let _ = write_kernel_sockaddr_nl(src_addr, cap);
            unsafe {
                core::ptr::write_unaligned(addrlen_ptr as *mut u32, 12);
            }
        }
    }
    n
}

fn handle_sys_getsockname(rt: &UserRuntime, fd: u64, addr_ptr: u64, addrlen_ptr: u64) -> i64 {
    if fd < 3 || (fd as usize) >= 3 + MAX_OPEN_FDS {
        return EBADF;
    }
    if !verify_user_write_range(addrlen_ptr, 4, 4) {
        return EFAULT;
    }
    let cap = unsafe { core::ptr::read_unaligned(addrlen_ptr as *const u32) };
    match &rt.files[(fd as usize) - 3] {
        Some(OpenFile { kind: OpenFileKind::InetSocket(sock), .. }) => {
            let (ip, port) = sock.with_lock(|s| (s.local_ip, s.local_port));
            match inet_write_sockaddr_in(addr_ptr, addrlen_ptr, ip, port) {
                Ok(()) => 0,
                Err(e) => e,
            }
        }
        Some(OpenFile { kind: OpenFileKind::NetlinkSocket(nid), .. }) => {
            let Some(nl) = rt.netlink_socks.get(*nid) else {
                return EBADF;
            };
            let write_len = (cap as u64).min(12);
            if write_len > 0 {
                if !verify_user_write_range(addr_ptr, write_len, 128) {
                    return EFAULT;
                }
                let mut raw = [0u8; 12];
                raw[0..2].copy_from_slice(&(AF_NETLINK as u16).to_le_bytes());
                raw[4..8].copy_from_slice(&nl.port_pid.to_le_bytes());
                raw[8..12].copy_from_slice(&nl.groups.to_le_bytes());
                unsafe {
                    copy_nonoverlapping(raw.as_ptr(), addr_ptr as *mut u8, write_len as usize);
                }
            }
            unsafe {
                core::ptr::write_unaligned(addrlen_ptr as *mut u32, 12);
            }
            0
        }
        Some(OpenFile { kind: OpenFileKind::UnixSocket(_), .. }) => {
            if cap >= 2 && verify_user_write_range(addr_ptr, 2, 128) {
                unsafe {
                    core::ptr::write_unaligned(addr_ptr as *mut u16, AF_UNIX as u16);
                }
            }
            unsafe {
                core::ptr::write_unaligned(addrlen_ptr as *mut u32, 2);
            }
            0
        }
        _ => EBADF,
    }
}

fn handle_sys_getpeername(rt: &UserRuntime, fd: u64, addr_ptr: u64, addrlen_ptr: u64) -> i64 {
    if fd < 3 || (fd as usize) >= 3 + MAX_OPEN_FDS {
        return EBADF;
    }
    match &rt.files[(fd as usize) - 3] {
        Some(OpenFile { kind: OpenFileKind::InetSocket(sock), .. }) => {
            let (state, ip, port) = sock.with_lock(|s| (s.state, s.remote_ip, s.remote_port));
            if state != InetSockState::Established || port == 0 {
                return ENOTCONN;
            }
            match inet_write_sockaddr_in(addr_ptr, addrlen_ptr, ip, port) {
                Ok(()) => 0,
                Err(e) => e,
            }
        }
        Some(OpenFile { kind: OpenFileKind::UnixSocket(sid), .. }) => {
            if rt.unix_socks.get(*sid).and_then(|s| s.peer).is_none() {
                return ENOTCONN;
            }
            if !verify_user_write_range(addrlen_ptr, 4, 4) {
                return EFAULT;
            }
            let cap = unsafe { core::ptr::read_unaligned(addrlen_ptr as *const u32) };
            if cap >= 2 && verify_user_write_range(addr_ptr, 2, 128) {
                unsafe {
                    core::ptr::write_unaligned(addr_ptr as *mut u16, AF_UNIX as u16);
                }
            }
            unsafe {
                core::ptr::write_unaligned(addrlen_ptr as *mut u32, 2);
            }
            0
        }
        _ => EBADF,
    }
}

fn handle_sys_setsockopt(
    rt: &UserRuntime,
    fd: u64,
    level: i32,
    optname: i32,
    optval_ptr: u64,
    optlen: u64,
) -> i64 {
    if fd < 3 || (fd as usize) >= 3 + MAX_OPEN_FDS {
        return EBADF;
    }
    match &rt.files[(fd as usize) - 3] {
        Some(OpenFile { kind: OpenFileKind::InetSocket(sock), .. }) => {
            if level == SOL_SOCKET && optname == SO_REUSEADDR {
                if optlen < 4 || !verify_user_range(optval_ptr, 4, 64) {
                    return EINVAL;
                }
                let val = unsafe { core::ptr::read_unaligned(optval_ptr as *const i32) };
                sock.with_lock(|s| s.reuse_addr = val != 0);
                0
            } else if level == IPPROTO_TCP && optname == TCP_NODELAY {
                if optlen < 4 || !verify_user_range(optval_ptr, 4, 64) {
                    return EINVAL;
                }
                let val = unsafe { core::ptr::read_unaligned(optval_ptr as *const i32) };
                sock.with_lock(|s| s.tcp_nodelay = val != 0);
                0
            } else if level == SOL_SOCKET && (optname == SO_RCVTIMEO || optname == SO_SNDTIMEO) {
                if optlen < 16 || !verify_user_range(optval_ptr, 16, 64) {
                    return EINVAL;
                }
                let sec = unsafe { core::ptr::read_unaligned(optval_ptr as *const i64) };
                let usec = unsafe { core::ptr::read_unaligned((optval_ptr + 8) as *const i64) };
                if sec < 0 || usec < 0 || usec >= 1_000_000 {
                    return EINVAL;
                }
                let ms = (sec as u64)
                    .saturating_mul(1000)
                    .saturating_add((usec as u64) / 1000);
                sock.with_lock(|s| {
                    if optname == SO_RCVTIMEO {
                        s.rcv_timeo_ms = ms;
                    } else {
                        s.snd_timeo_ms = ms;
                    }
                });
                0
            } else {
                0
            }
        }
        Some(OpenFile {
            kind: OpenFileKind::UnixSocket(_) | OpenFileKind::NetlinkSocket(_),
            ..
        }) => 0,
        _ => EBADF,
    }
}

fn handle_sys_getsockopt(
    rt: &UserRuntime,
    fd: u64,
    level: i32,
    optname: i32,
    optval_ptr: u64,
    optlen_ptr: u64,
) -> i64 {
    if fd < 3 || (fd as usize) >= 3 + MAX_OPEN_FDS {
        return EBADF;
    }
    match &rt.files[(fd as usize) - 3] {
        Some(OpenFile { kind: OpenFileKind::InetSocket(sock), .. }) => {
            if !verify_user_write_range(optlen_ptr, 4, 4) {
                return EFAULT;
            }
            let cap = unsafe { core::ptr::read_unaligned(optlen_ptr as *const u32) };
            let (reuse_addr, tcp_nodelay, rcv_ms, snd_ms, sock_type) = sock.with_lock(|s| {
                (s.reuse_addr, s.tcp_nodelay, s.rcv_timeo_ms, s.snd_timeo_ms, s.sock_type)
            });
            if level == SOL_SOCKET && (optname == SO_RCVTIMEO || optname == SO_SNDTIMEO) {
                let ms = if optname == SO_RCVTIMEO { rcv_ms } else { snd_ms };
                if cap >= 16 && verify_user_write_range(optval_ptr, 16, 64) {
                    let sec = (ms / 1000) as i64;
                    let usec = ((ms % 1000) * 1000) as i64;
                    unsafe {
                        core::ptr::write_unaligned(optval_ptr as *mut i64, sec);
                        core::ptr::write_unaligned((optval_ptr + 8) as *mut i64, usec);
                    }
                }
                unsafe {
                    core::ptr::write_unaligned(optlen_ptr as *mut u32, 16u32);
                }
                return 0;
            }
            let val: i32 = match (level, optname) {
                (SOL_SOCKET, SO_REUSEADDR) => if reuse_addr { 1 } else { 0 },
                (SOL_SOCKET, SO_ERROR) => 0,
                (SOL_SOCKET, 3) => sock_type as i32,
                (IPPROTO_TCP, TCP_NODELAY) => if tcp_nodelay { 1 } else { 0 },
                _ => 0,
            };
            if cap >= 4 && verify_user_write_range(optval_ptr, 4, 64) {
                unsafe {
                    core::ptr::write_unaligned(optval_ptr as *mut i32, val);
                }
            }
            unsafe {
                core::ptr::write_unaligned(optlen_ptr as *mut u32, 4u32);
            }
            0
        }
        Some(OpenFile {
            kind: OpenFileKind::UnixSocket(_) | OpenFileKind::NetlinkSocket(_),
            ..
        }) => {
            if optlen_ptr != 0 && verify_user_write_range(optlen_ptr, 4, 4) {
                let cap = unsafe { core::ptr::read_unaligned(optlen_ptr as *const u32) };
                if cap >= 4 && optval_ptr != 0 && verify_user_write_range(optval_ptr, 4, 64) {
                    unsafe {
                        core::ptr::write_unaligned(optval_ptr as *mut i32, 0i32);
                    }
                }
                unsafe {
                    core::ptr::write_unaligned(optlen_ptr as *mut u32, 4u32);
                }
            }
            0
        }
        _ => EBADF,
    }
}

// ---- AF_UNIX SCM_RIGHTS sendmsg (46) / recvmsg (47) ----

fn handle_sys_sendmsg(rt: &mut UserRuntime, fd: u64, msg_ptr: u64, _flags: u64) -> i64 {
    if fd < 3 || (fd as usize) >= 3 + MAX_OPEN_FDS {
        return EBADF;
    }
    let msg_sz = size_of::<LinuxMsgHdr>() as u64;
    if !verify_user_range(msg_ptr, msg_sz, msg_sz) {
        return EFAULT;
    }
    let hdr = unsafe { core::ptr::read_unaligned(msg_ptr as *const LinuxMsgHdr) };
    if hdr.msg_iovlen > 64 {
        return EINVAL;
    }
    if hdr.msg_iovlen > 0 && !verify_user_range(hdr.msg_iov, hdr.msg_iovlen * 16, 4096) {
        return EFAULT;
    }

    let mut payload = Vec::new();
    for i in 0..hdr.msg_iovlen {
        let ep = (hdr.msg_iov + i * 16) as *const u64;
        let base = unsafe { core::ptr::read_unaligned(ep) };
        let len = unsafe { core::ptr::read_unaligned(ep.add(1)) };
        if len == 0 {
            continue;
        }
        if len > 65536
            || payload.len().saturating_add(len as usize) > MAX_PIPE_BYTES
            || !verify_user_range(base, len, 65536)
        {
            return EFAULT;
        }
        let s = unsafe { core::slice::from_raw_parts(base as *const u8, len as usize) };
        payload.extend_from_slice(s);
    }

    let inet_opt = match &rt.files[(fd as usize) - 3] {
        Some(OpenFile { kind: OpenFileKind::InetSocket(s), .. }) => Some(Arc::clone(s)),
        _ => None,
    };
    if let Some(sock) = inet_opt {
        let dst_opt = if hdr.msg_name != 0 && hdr.msg_namelen > 0 {
            match inet_parse_sockaddr_in(hdr.msg_name, hdr.msg_namelen as u64) {
                Some(d) => Some(d),
                None => return EINVAL,
            }
        } else {
            None
        };
        return inet_send_bytes(rt, &sock, &payload, dst_opt);
    }

    let nl_id_opt = match &rt.files[(fd as usize) - 3] {
        Some(OpenFile { kind: OpenFileKind::NetlinkSocket(nid), .. }) => Some(*nid),
        _ => None,
    };
    if let Some(nid) = nl_id_opt {
        return handle_netlink_send(rt, nid, &payload);
    }

    let Some(OpenFile { kind: OpenFileKind::UnixSocket(sid), .. }) = &rt.files[(fd as usize) - 3]
    else {
        return EBADF;
    };
    let sid = *sid;
    let Some(peer_id) = rt.unix_socks.get(sid).and_then(|s| s.peer) else {
        return ENOTCONN;
    };
    if rt.unix_socks.get(peer_id).map_or(true, |p| p.closed) {
        return EPIPE;
    }

    let mut scm_files: Vec<OpenFile> = Vec::new();
    if hdr.msg_control != 0 && hdr.msg_controllen > 0 {
        if hdr.msg_controllen < 16
            || hdr.msg_controllen > 4096
            || !verify_user_range(hdr.msg_control, hdr.msg_controllen, 4096)
        {
            return EINVAL;
        }
        let ctrl_len = hdr.msg_controllen as usize;
        let mut off = 0usize;
        while off + 16 <= ctrl_len {
            let cmsg = unsafe {
                core::ptr::read_unaligned((hdr.msg_control + off as u64) as *const LinuxCmsgHdr)
            };
            let clen = cmsg.cmsg_len as usize;
            if clen < 16 || off + clen > ctrl_len {
                for f in scm_files {
                    release_open_file(rt, f);
                }
                return EINVAL;
            }
            if cmsg.cmsg_level == SOL_SOCKET && cmsg.cmsg_type == SCM_RIGHTS {
                let data_bytes = clen - 16;
                if (data_bytes & 3) != 0 || data_bytes / 4 > MAX_OPEN_FDS {
                    for f in scm_files {
                        release_open_file(rt, f);
                    }
                    return EINVAL;
                }
                let fd_count = data_bytes / 4;
                let fds_base = hdr.msg_control + (off as u64) + 16;
                for k in 0..fd_count {
                    let raw_fd = unsafe {
                        core::ptr::read_unaligned((fds_base + (k as u64) * 4) as *const i32)
                    };
                    if raw_fd < 0 {
                        for f in scm_files {
                            release_open_file(rt, f);
                        }
                        return EBADF;
                    }
                    let Some(mut cloned) = clone_fd_entry(rt, raw_fd as u64) else {
                        for f in scm_files {
                            release_open_file(rt, f);
                        }
                        return EBADF;
                    };
                    if matches!(cloned.kind, OpenFileKind::Memfd(_)) {
                        cloned.pos = 0;
                    }
                    scm_files.push(cloned);
                }
            }
            off += (clen + 7) & !7;
        }
    }

    let Some(peer) = rt.unix_socks.get_mut(peer_id) else {
        for f in scm_files {
            release_open_file(rt, f);
        }
        return EPIPE;
    };
    let avail_cap = MAX_PIPE_BYTES.saturating_sub(peer.rx_buf.len().saturating_sub(peer.rx_pos));
    let take = payload.len().min(avail_cap);
    if take == 0 && !payload.is_empty() && scm_files.is_empty() {
        return EAGAIN;
    }
    peer.rx_buf.extend_from_slice(&payload[..take]);
    if !scm_files.is_empty() {
        peer.scm_queue.push_back(scm_files);
    }
    take as i64
}

fn handle_sys_recvmsg(rt: &mut UserRuntime, fd: u64, msg_ptr: u64, _flags: u64) -> i64 {
    if fd < 3 || (fd as usize) >= 3 + MAX_OPEN_FDS {
        return EBADF;
    }
    let msg_sz = size_of::<LinuxMsgHdr>() as u64;
    if !verify_user_write_range(msg_ptr, msg_sz, msg_sz) {
        return EFAULT;
    }
    let mut hdr = unsafe { core::ptr::read_unaligned(msg_ptr as *const LinuxMsgHdr) };
    if hdr.msg_iovlen > 64 {
        return EINVAL;
    }
    if hdr.msg_iovlen > 0 && !verify_user_range(hdr.msg_iov, hdr.msg_iovlen * 16, 4096) {
        return EFAULT;
    }

    let mut iovs: Vec<(u64, usize)> = Vec::new();
    let mut total_cap = 0usize;
    for i in 0..hdr.msg_iovlen {
        let ep = (hdr.msg_iov + i * 16) as *const u64;
        let base = unsafe { core::ptr::read_unaligned(ep) };
        let len = unsafe { core::ptr::read_unaligned(ep.add(1)) };
        if len == 0 {
            continue;
        }
        let capped = (len as usize).min(65536);
        if !verify_user_write_range(base, capped as u64, 65536) {
            return EFAULT;
        }
        total_cap = total_cap.saturating_add(capped);
        iovs.push((base, capped));
    }

    let inet_opt = match &rt.files[(fd as usize) - 3] {
        Some(OpenFile { kind: OpenFileKind::InetSocket(s), .. }) => Some(Arc::clone(s)),
        _ => None,
    };
    if let Some(sock) = inet_opt {
        let mut tmp = alloc::vec![0u8; total_cap.min(65536)];
        let (got, sip, sport) = match inet_recv_into(rt, &sock, &mut tmp) {
            Ok(v) => v,
            Err(e) => return e,
        };
        let mut copied = 0usize;
        for (base, cap) in iovs {
            if copied >= got {
                break;
            }
            let chunk = cap.min(got - copied);
            unsafe {
                copy_nonoverlapping(tmp.as_ptr().add(copied), base as *mut u8, chunk);
            }
            copied += chunk;
        }
        if hdr.msg_name != 0 && hdr.msg_namelen >= 16 && verify_user_write_range(hdr.msg_name, 16, 128) {
            let mut raw = [0u8; 16];
            raw[0..2].copy_from_slice(&(AF_INET as u16).to_le_bytes());
            raw[2..4].copy_from_slice(&sport.to_be_bytes());
            raw[4..8].copy_from_slice(&sip);
            unsafe {
                copy_nonoverlapping(raw.as_ptr(), hdr.msg_name as *mut u8, 16);
            }
            hdr.msg_namelen = 16;
        }
        hdr.msg_controllen = 0;
        hdr.msg_flags = 0;
        unsafe {
            core::ptr::write_unaligned(msg_ptr as *mut LinuxMsgHdr, hdr);
        }
        return got as i64;
    }

    let nl_id_opt = match &rt.files[(fd as usize) - 3] {
        Some(OpenFile { kind: OpenFileKind::NetlinkSocket(nid), .. }) => Some(*nid),
        _ => None,
    };
    if let Some(nid) = nl_id_opt {
        let mut tmp = alloc::vec![0u8; total_cap.min(65536)];
        let n = handle_netlink_recv_into(rt, nid, &mut tmp);
        if n < 0 {
            return n;
        }
        let mut copied = 0usize;
        let got = n as usize;
        for (base, cap) in iovs {
            if copied >= got {
                break;
            }
            let chunk = cap.min(got - copied);
            unsafe {
                copy_nonoverlapping(tmp.as_ptr().add(copied), base as *mut u8, chunk);
            }
            copied += chunk;
        }
        if hdr.msg_name != 0 && hdr.msg_namelen >= 12 {
            hdr.msg_namelen = write_kernel_sockaddr_nl(hdr.msg_name, hdr.msg_namelen);
        }
        hdr.msg_controllen = 0;
        hdr.msg_flags = 0;
        unsafe {
            core::ptr::write_unaligned(msg_ptr as *mut LinuxMsgHdr, hdr);
        }
        return n;
    }

    let Some(OpenFile { kind: OpenFileKind::UnixSocket(sid), .. }) = &rt.files[(fd as usize) - 3]
    else {
        return EBADF;
    };
    let sid = *sid;
    let peer_closed = rt
        .unix_socks
        .get(sid)
        .and_then(|s| s.peer)
        .and_then(|pid| rt.unix_socks.get(pid))
        .map_or(true, |p| p.closed);

    let (bytes_out, scm_batch_opt) = {
        let Some(sock) = rt.unix_socks.get_mut(sid) else {
            return EBADF;
        };
        let avail = sock.rx_buf.len().saturating_sub(sock.rx_pos);
        if avail == 0 && sock.scm_queue.is_empty() {
            return if peer_closed { 0 } else { EAGAIN };
        }
        let take = avail.min(total_cap);
        let chunk = sock.rx_buf[sock.rx_pos..sock.rx_pos + take].to_vec();
        sock.rx_pos += take;
        if sock.rx_pos >= sock.rx_buf.len() {
            sock.rx_buf.clear();
            sock.rx_pos = 0;
        }
        let batch = sock.scm_queue.pop_front();
        (chunk, batch)
    };

    let mut copied = 0usize;
    for (base, cap) in iovs {
        if copied >= bytes_out.len() {
            break;
        }
        let chunk = cap.min(bytes_out.len() - copied);
        unsafe {
            copy_nonoverlapping(bytes_out.as_ptr().add(copied), base as *mut u8, chunk);
        }
        copied += chunk;
    }

    hdr.msg_flags = 0;
    if let Some(batch) = scm_batch_opt {
        if hdr.msg_control != 0
            && hdr.msg_controllen >= 20
            && verify_user_write_range(hdr.msg_control, hdr.msg_controllen.min(4096), 4096)
        {
            let ctrl_cap = (hdr.msg_controllen as usize).min(4096);
            let max_fds = (ctrl_cap - 16) / 4;
            let mut installed_fds: Vec<i32> = Vec::new();
            for (idx, f) in batch.into_iter().enumerate() {
                if idx < max_fds {
                    if let Some(new_fd) = alloc_fd_slot(rt, f) {
                        installed_fds.push(new_fd as i32);
                    } else {
                        hdr.msg_flags |= MSG_CTRUNC;
                    }
                } else {
                    hdr.msg_flags |= MSG_CTRUNC;
                    release_open_file(rt, f);
                }
            }
            if !installed_fds.is_empty() {
                let raw_cmsg_len = 16 + installed_fds.len() * 4;
                let aligned_cmsg_len = ((raw_cmsg_len + 7) & !7).min(ctrl_cap);
                let out_hdr = LinuxCmsgHdr {
                    cmsg_len: raw_cmsg_len as u64,
                    cmsg_level: SOL_SOCKET,
                    cmsg_type: SCM_RIGHTS,
                };
                unsafe {
                    write_bytes(hdr.msg_control as *mut u8, 0, aligned_cmsg_len);
                    core::ptr::write_unaligned(hdr.msg_control as *mut LinuxCmsgHdr, out_hdr);
                    for (k, &nfd) in installed_fds.iter().enumerate() {
                        core::ptr::write_unaligned(
                            (hdr.msg_control + 16 + (k as u64) * 4) as *mut i32,
                            nfd,
                        );
                    }
                }
                hdr.msg_controllen = aligned_cmsg_len as u64;
            } else {
                hdr.msg_controllen = 0;
            }
        } else {
            hdr.msg_flags |= MSG_CTRUNC;
            hdr.msg_controllen = 0;
            for f in batch {
                release_open_file(rt, f);
            }
        }
    } else {
        hdr.msg_controllen = 0;
    }

    unsafe {
        core::ptr::write_unaligned(msg_ptr as *mut LinuxMsgHdr, hdr);
    }
    copied as i64
}

// ---- eventfd2 (290), signalfd4 (289), timerfd (283 / 286 / 287) ----

fn handle_sys_eventfd2(rt: &mut UserRuntime, initval: u32, flags: u32) -> i64 {
    let valid = EFD_SEMAPHORE | EFD_NONBLOCK | EFD_CLOEXEC;
    if (flags & !valid) != 0 {
        return EINVAL;
    }
    let eid = rt.eventfds.len();
    rt.eventfds.push(EventFdObject {
        counter: initval as u64,
        semaphore: (flags & EFD_SEMAPHORE) != 0,
        nonblock: (flags & EFD_NONBLOCK) != 0,
        ref_count: 1,
    });
    let fd_flags = if (flags & EFD_CLOEXEC) != 0 { 1 } else { 0 };
    let file = OpenFile::with_meta(OpenFileKind::EventFd(eid), 0, fd_flags, flags, None);
    match alloc_fd_slot(rt, file) {
        Some(fd) => fd as i64,
        None => {
            if let Some(e) = rt.eventfds.get_mut(eid) {
                e.ref_count = 0;
            }
            ENOMEM
        }
    }
}

fn handle_sys_signalfd4(
    rt: &mut UserRuntime,
    ufd: i32,
    mask_ptr: u64,
    sizemask: u64,
    flags: u32,
) -> i64 {
    if sizemask != 8 || (flags & !(SFD_NONBLOCK | SFD_CLOEXEC)) != 0 {
        return EINVAL;
    }
    if !verify_user_range(mask_ptr, 8, 8) {
        return EFAULT;
    }
    let raw_mask = unsafe { core::ptr::read_unaligned(mask_ptr as *const u64) };
    let uncatchable = (1u64 << 8) | (1u64 << 18); // SIGKILL (9) | SIGSTOP (19)
    let clean_mask = raw_mask & !uncatchable;
    if ufd == -1 {
        let sid = rt.signalfds.len();
        rt.signalfds.push(SignalFdObject {
            mask: clean_mask,
            nonblock: (flags & SFD_NONBLOCK) != 0,
            ref_count: 1,
        });
        let fd_flags = if (flags & SFD_CLOEXEC) != 0 { 1 } else { 0 };
        let file = OpenFile::with_meta(OpenFileKind::SignalFd(sid), 0, fd_flags, flags, None);
        return match alloc_fd_slot(rt, file) {
            Some(fd) => fd as i64,
            None => {
                if let Some(s) = rt.signalfds.get_mut(sid) {
                    s.ref_count = 0;
                }
                ENOMEM
            }
        };
    }
    if ufd < 3 || (ufd as usize) >= 3 + MAX_OPEN_FDS {
        return EBADF;
    }
    let Some(OpenFile { kind: OpenFileKind::SignalFd(sid), .. }) = &rt.files[(ufd as usize) - 3]
    else {
        return EINVAL;
    };
    if let Some(s) = rt.signalfds.get_mut(*sid) {
        s.mask = clean_mask;
        ufd as i64
    } else {
        EBADF
    }
}

fn handle_signalfd_read(rt: &mut UserRuntime, sid: usize, dst: &mut [u8]) -> i64 {
    if dst.len() < 128 {
        return EINVAL;
    }
    let Some(sfd) = rt.signalfds.get(sid) else {
        return EBADF;
    };
    let mask = sfd.mask;
    let max_recs = dst.len() / 128;
    let mut written_recs = 0usize;
    while written_recs < max_recs {
        let deliverable = rt.signals.pending_mask & mask;
        if deliverable == 0 {
            break;
        }
        let bit_idx = deliverable.trailing_zeros();
        let sig = bit_idx + 1;
        rt.signals.pending_mask &= !(1u64 << bit_idx);
        let mut info = SignalfdSiginfo::zeroed();
        info.ssi_signo = sig;
        info.ssi_code = 0; // SI_USER
        info.ssi_pid = rt.pid;
        info.ssi_uid = rt.uid;
        info.ssi_tid = rt.active_tid;
        info.ssi_arch = 0xC000_003E; // AUDIT_ARCH_X86_64
        unsafe {
            core::ptr::write_unaligned(
                dst.as_mut_ptr().add(written_recs * 128) as *mut SignalfdSiginfo,
                info,
            );
        }
        written_recs += 1;
    }
    if written_recs == 0 {
        EAGAIN
    } else {
        (written_recs * 128) as i64
    }
}

fn timespec_to_ns(ts: LinuxTimespec) -> Option<u64> {
    if ts.tv_sec < 0 || ts.tv_nsec < 0 || ts.tv_nsec >= 1_000_000_000 {
        return None;
    }
    (ts.tv_sec as u64)
        .checked_mul(1_000_000_000)
        .and_then(|s| s.checked_add(ts.tv_nsec as u64))
}

fn ns_to_timespec(ns: u64) -> LinuxTimespec {
    LinuxTimespec {
        tv_sec: (ns / 1_000_000_000) as i64,
        tv_nsec: (ns % 1_000_000_000) as i64,
    }
}

fn handle_sys_timerfd_create(rt: &mut UserRuntime, clock_id: u32, flags: u32) -> i64 {
    if !matches!(clock_id, 0 | 1 | 7) {
        return EINVAL;
    }
    if (flags & !(TFD_NONBLOCK | TFD_CLOEXEC)) != 0 {
        return EINVAL;
    }
    let tid = rt.timerfds.len();
    rt.timerfds.push(TimerFdObject {
        clock_id,
        nonblock: (flags & TFD_NONBLOCK) != 0,
        armed: false,
        deadline_ns: 0,
        interval_ns: 0,
        pending_exp: 0,
        ref_count: 1,
    });
    let fd_flags = if (flags & TFD_CLOEXEC) != 0 { 1 } else { 0 };
    let file = OpenFile::with_meta(OpenFileKind::TimerFd(tid), 0, fd_flags, flags, None);
    match alloc_fd_slot(rt, file) {
        Some(fd) => fd as i64,
        None => {
            if let Some(t) = rt.timerfds.get_mut(tid) {
                t.ref_count = 0;
            }
            ENOMEM
        }
    }
}

fn handle_sys_timerfd_settime(
    rt: &mut UserRuntime,
    fd: u64,
    flags: u32,
    new_ptr: u64,
    old_ptr: u64,
) -> i64 {
    if (flags & !(TFD_TIMER_ABSTIME | TFD_TIMER_CANCEL_ON_SET)) != 0 {
        return EINVAL;
    }
    if !verify_user_range(new_ptr, 32, 32) {
        return EFAULT;
    }
    if old_ptr != 0 && !verify_user_write_range(old_ptr, 32, 32) {
        return EFAULT;
    }
    if fd < 3 || (fd as usize) >= 3 + MAX_OPEN_FDS {
        return EBADF;
    }
    let Some(OpenFile { kind: OpenFileKind::TimerFd(tid), .. }) = &rt.files[(fd as usize) - 3]
    else {
        return EINVAL;
    };
    let tid = *tid;
    let new_spec = unsafe { core::ptr::read_unaligned(new_ptr as *const LinuxItimerspec) };
    let (Some(interval_ns), Some(value_ns)) = (
        timespec_to_ns(new_spec.it_interval),
        timespec_to_ns(new_spec.it_value),
    ) else {
        return EINVAL;
    };
    let now_ns = monotonic_now_ns();
    let Some(tfd) = rt.timerfds.get_mut(tid) else {
        return EBADF;
    };
    if old_ptr != 0 {
        let old_spec = LinuxItimerspec {
            it_interval: ns_to_timespec(tfd.interval_ns),
            it_value: ns_to_timespec(tfd.remaining_ns_at(now_ns)),
        };
        unsafe {
            core::ptr::write_unaligned(old_ptr as *mut LinuxItimerspec, old_spec);
        }
    }
    tfd.pending_exp = 0;
    tfd.interval_ns = interval_ns;
    if value_ns == 0 {
        tfd.armed = false;
        tfd.deadline_ns = 0;
    } else {
        tfd.armed = true;
        tfd.deadline_ns = if (flags & TFD_TIMER_ABSTIME) != 0 {
            if tfd.clock_id == 0 {
                let rtc_ns = (rtc::unix_timestamp().max(0) as u64).saturating_mul(1_000_000_000);
                now_ns.saturating_add(value_ns.saturating_sub(rtc_ns))
            } else {
                value_ns
            }
        } else {
            now_ns.saturating_add(value_ns)
        };
    }
    0
}

fn handle_sys_timerfd_gettime(rt: &UserRuntime, fd: u64, curr_ptr: u64) -> i64 {
    if !verify_user_write_range(curr_ptr, 32, 32) {
        return EFAULT;
    }
    if fd < 3 || (fd as usize) >= 3 + MAX_OPEN_FDS {
        return EBADF;
    }
    let Some(OpenFile { kind: OpenFileKind::TimerFd(tid), .. }) = &rt.files[(fd as usize) - 3]
    else {
        return EINVAL;
    };
    let Some(tfd) = rt.timerfds.get(*tid) else {
        return EBADF;
    };
    let now_ns = monotonic_now_ns();
    let curr_spec = LinuxItimerspec {
        it_interval: ns_to_timespec(tfd.interval_ns),
        it_value: ns_to_timespec(tfd.remaining_ns_at(now_ns)),
    };
    unsafe {
        core::ptr::write_unaligned(curr_ptr as *mut LinuxItimerspec, curr_spec);
    }
    0
}

// ---- io_uring (425 setup, 426 enter, 427 register + shared mmap) ----

fn uring_frames_read(frames: &[u64], off: usize, dst: &mut [u8]) -> bool {
    let hhdm = vmm::hhdm_offset();
    let mut done = 0usize;
    while done < dst.len() {
        let cur = off + done;
        let page_idx = cur / (PAGE_SIZE as usize);
        let page_off = cur % (PAGE_SIZE as usize);
        let Some(&phys) = frames.get(page_idx) else {
            return false;
        };
        let chunk = ((PAGE_SIZE as usize) - page_off).min(dst.len() - done);
        unsafe {
            copy_nonoverlapping(
                ((phys + hhdm) as *const u8).add(page_off),
                dst.as_mut_ptr().add(done),
                chunk,
            );
        }
        done += chunk;
    }
    true
}

fn uring_frames_write(frames: &[u64], off: usize, src: &[u8]) -> bool {
    let hhdm = vmm::hhdm_offset();
    let mut done = 0usize;
    while done < src.len() {
        let cur = off + done;
        let page_idx = cur / (PAGE_SIZE as usize);
        let page_off = cur % (PAGE_SIZE as usize);
        let Some(&phys) = frames.get(page_idx) else {
            return false;
        };
        let chunk = ((PAGE_SIZE as usize) - page_off).min(src.len() - done);
        unsafe {
            copy_nonoverlapping(
                src.as_ptr().add(done),
                ((phys + hhdm) as *mut u8).add(page_off),
                chunk,
            );
        }
        done += chunk;
    }
    true
}

fn uring_read_u32(ring: &IoUringInstance, off: usize) -> u32 {
    let hhdm = vmm::hhdm_offset();
    let page_idx = off / (PAGE_SIZE as usize);
    let page_off = off % (PAGE_SIZE as usize);
    if let Some(&phys) = ring.ring_frames.get(page_idx) {
        if page_off + 4 <= PAGE_SIZE as usize {
            return unsafe { read_volatile(((phys + hhdm) as *const u8).add(page_off) as *const u32) };
        }
    }
    let mut b = [0u8; 4];
    let _ = uring_frames_read(&ring.ring_frames, off, &mut b);
    u32::from_le_bytes(b)
}

fn uring_write_u32(ring: &IoUringInstance, off: usize, val: u32) {
    let hhdm = vmm::hhdm_offset();
    let page_idx = off / (PAGE_SIZE as usize);
    let page_off = off % (PAGE_SIZE as usize);
    if let Some(&phys) = ring.ring_frames.get(page_idx) {
        if page_off + 4 <= PAGE_SIZE as usize {
            unsafe {
                write_volatile(((phys + hhdm) as *mut u8).add(page_off) as *mut u32, val);
            }
            return;
        }
    }
    let _ = uring_frames_write(&ring.ring_frames, off, &val.to_le_bytes());
}

fn io_uring_cq_ready(ring: &IoUringInstance) -> u32 {
    let cq_head = uring_read_u32(ring, 32);
    let cq_tail = uring_read_u32(ring, 36);
    cq_tail.wrapping_sub(cq_head)
}

fn alloc_zeroed_frames(count: usize) -> Option<Vec<u64>> {
    let hhdm = vmm::hhdm_offset();
    let mut out = Vec::with_capacity(count);
    for _ in 0..count {
        let Some(phys) = pmm::alloc_frame() else {
            for p in out {
                pmm::free_frame(p);
            }
            return None;
        };
        unsafe {
            write_bytes((phys + hhdm) as *mut u8, 0, PAGE_SIZE as usize);
        }
        out.push(phys);
    }
    Some(out)
}

fn handle_sys_io_uring_setup(rt: &mut UserRuntime, entries: u32, params_ptr: u64) -> i64 {
    if entries == 0 {
        return EINVAL;
    }
    let params_sz = size_of::<IoUringParams>() as u64;
    if !verify_user_write_range(params_ptr, params_sz, params_sz) {
        return EFAULT;
    }
    let mut params = unsafe { core::ptr::read_unaligned(params_ptr as *const IoUringParams) };
    if params.resv != [0, 0, 0] {
        return EINVAL;
    }
    let max_sq = 256u32;
    if entries > max_sq && (params.flags & IORING_SETUP_CLAMP) == 0 {
        return EINVAL;
    }
    let sq_entries = entries.min(max_sq).next_power_of_two();
    let cq_raw = if (params.flags & IORING_SETUP_CQSIZE) != 0 {
        if params.cq_entries == 0 {
            return EINVAL;
        }
        params.cq_entries.min(max_sq * 2)
    } else {
        sq_entries.saturating_mul(2)
    };
    let cq_entries = cq_raw.next_power_of_two().max(sq_entries);

    let Some(uid) = rt.io_urings.iter().position(|s| s.is_none()) else {
        return EMFILE;
    };

    let sq_off_array = 64usize;
    let cq_off_cqes = (sq_off_array + (sq_entries as usize) * 4 + 15) & !15;
    let ring_bytes = cq_off_cqes + (cq_entries as usize) * size_of::<IoUringCqe>();
    let sqe_bytes = (sq_entries as usize) * size_of::<IoUringSqe>();
    let ring_pages = (ring_bytes + (PAGE_SIZE as usize) - 1) / (PAGE_SIZE as usize);
    let sqe_pages = (sqe_bytes + (PAGE_SIZE as usize) - 1) / (PAGE_SIZE as usize);

    let Some(ring_frames) = alloc_zeroed_frames(ring_pages.max(1)) else {
        return ENOMEM;
    };
    let Some(sqe_frames) = alloc_zeroed_frames(sqe_pages.max(1)) else {
        for p in ring_frames {
            pmm::free_frame(p);
        }
        return ENOMEM;
    };

    let inst = IoUringInstance {
        ring_frames,
        sqe_frames,
        sq_entries,
        cq_entries,
        sq_off_array,
        cq_off_cqes,
        fixed_bufs: Vec::new(),
        fixed_files: Vec::new(),
        link_failed: false,
        ref_count: 1,
    };

    // Initialize ring masks, entry counts, and default identity sq_array[i] = i
    uring_write_u32(&inst, 8, sq_entries - 1);
    uring_write_u32(&inst, 12, sq_entries);
    uring_write_u32(&inst, 40, cq_entries - 1);
    uring_write_u32(&inst, 44, cq_entries);
    for i in 0..sq_entries {
        uring_write_u32(&inst, sq_off_array + (i as usize) * 4, i);
    }

    rt.io_urings[uid] = Some(inst);

    params.sq_entries = sq_entries;
    params.cq_entries = cq_entries;
    params.features = IORING_FEAT_SINGLE_MMAP
        | IORING_FEAT_NODROP
        | IORING_FEAT_SUBMIT_STABLE
        | IORING_FEAT_RW_CUR_POS
        | IORING_FEAT_FAST_POLL;
    params.sq_off = IoSqringOffsets {
        head: 0,
        tail: 4,
        ring_mask: 8,
        ring_entries: 12,
        flags: 16,
        dropped: 20,
        array: sq_off_array as u32,
        resv1: 0,
        user_addr: 0,
    };
    params.cq_off = IoCqringOffsets {
        head: 32,
        tail: 36,
        ring_mask: 40,
        ring_entries: 44,
        overflow: 48,
        cqes: cq_off_cqes as u32,
        flags: 52,
        resv1: 0,
        user_addr: 0,
    };

    let Some(ring_fd) = alloc_fd_slot(
        rt,
        OpenFile::with_meta(OpenFileKind::IoUring(uid), 0, 1, 0, None),
    ) else {
        if let Some(mut r) = rt.io_urings[uid].take() {
            r.release_frames();
        }
        return ENOMEM;
    };

    unsafe {
        core::ptr::write_unaligned(params_ptr as *mut IoUringParams, params);
    }
    ring_fd as i64
}

fn handle_io_uring_mmap(
    rt: &mut UserRuntime,
    uid: usize,
    target: u64,
    aligned_len: u64,
    writable: bool,
    offset: u64,
) -> i64 {
    if uid >= MAX_IO_URING_RINGS {
        return EBADF;
    }
    let frames: Vec<u64> = match &rt.io_urings[uid] {
        Some(ring) => match offset {
            IORING_OFF_SQ_RING | IORING_OFF_CQ_RING => ring.ring_frames.clone(),
            IORING_OFF_SQES => ring.sqe_frames.clone(),
            _ => return EINVAL,
        },
        None => return EBADF,
    };
    let req_pages = (aligned_len / PAGE_SIZE) as usize;
    if req_pages == 0 || frames.is_empty() {
        return EINVAL;
    }
    let map_pages = req_pages.min(frames.len());
    let end_va = target.saturating_add((map_pages as u64) * PAGE_SIZE);
    if target < PAGE_SIZE || end_va > USER_ADDR_LIMIT {
        return ENOMEM;
    }
    let us = unsafe { &mut *rt.user_space };
    for (i, &phys) in frames.iter().take(map_pages).enumerate() {
        let va = target + (i as u64) * PAGE_SIZE;
        let _ = us.unmap_user_page(va);
        pmm::inc_ref(phys);
        if us.map_user_page_perms(va, phys, writable, false).is_err() {
            pmm::dec_ref(phys);
            for j in 0..i {
                let _ = us.unmap_user_page(target + (j as u64) * PAGE_SIZE);
            }
            return ENOMEM;
        }
    }
    target as i64
}

fn is_seekable_fd(rt: &UserRuntime, fd: i32) -> bool {
    if fd < 0 || (fd as usize) >= 3 + MAX_OPEN_FDS {
        return false;
    }
    matches!(
        get_open_file(rt, fd as u64),
        Some(OpenFile {
            kind: OpenFileKind::Buffer(_)
                | OpenFileKind::WriteFile(_)
                | OpenFileKind::Memfd(_),
            ..
        })
    )
}

fn execute_one_sqe(
    rt: &mut UserRuntime,
    ring_fd: i32,
    fixed_files: &[i32],
    fixed_bufs: &[(u64, u64)],
    sqe: IoUringSqe,
) -> i32 {
    if sqe.opcode == IORING_OP_NOP {
        return 0;
    }
    let eff_fd = if (sqe.flags & IOSQE_FIXED_FILE) != 0 {
        if sqe.fd < 0 {
            return EBADF as i32;
        }
        match fixed_files.get(sqe.fd as usize).copied() {
            Some(f) if f >= 0 => f,
            _ => return EBADF as i32,
        }
    } else {
        sqe.fd
    };
    if eff_fd < 0 {
        return EBADF as i32;
    }

    match sqe.opcode {
        IORING_OP_READ => {
            if sqe.off != u64::MAX && is_seekable_fd(rt, eff_fd) {
                handle_sys_pread64(rt, eff_fd as u64, sqe.addr, sqe.len as u64, sqe.off as i64)
                    as i32
            } else {
                handle_sys_read(rt, eff_fd as u64, sqe.addr, sqe.len as u64) as i32
            }
        }
        IORING_OP_WRITE => {
            if sqe.off != u64::MAX && is_seekable_fd(rt, eff_fd) {
                handle_sys_pwrite64(rt, eff_fd as u64, sqe.addr, sqe.len as u64, sqe.off as i64)
                    as i32
            } else {
                handle_sys_write(rt, eff_fd as u64, sqe.addr, sqe.len as u64) as i32
            }
        }
        IORING_OP_READ_FIXED => {
            let Some(&(b_base, b_len)) = fixed_bufs.get(sqe.buf_index as usize) else {
                return EFAULT as i32;
            };
            if sqe.addr < b_base
                || sqe.addr.saturating_add(sqe.len as u64) > b_base.saturating_add(b_len)
            {
                return EFAULT as i32;
            }
            if sqe.off != u64::MAX && is_seekable_fd(rt, eff_fd) {
                handle_sys_pread64(rt, eff_fd as u64, sqe.addr, sqe.len as u64, sqe.off as i64)
                    as i32
            } else {
                handle_sys_read(rt, eff_fd as u64, sqe.addr, sqe.len as u64) as i32
            }
        }
        IORING_OP_WRITE_FIXED => {
            let Some(&(b_base, b_len)) = fixed_bufs.get(sqe.buf_index as usize) else {
                return EFAULT as i32;
            };
            if sqe.addr < b_base
                || sqe.addr.saturating_add(sqe.len as u64) > b_base.saturating_add(b_len)
            {
                return EFAULT as i32;
            }
            if sqe.off != u64::MAX && is_seekable_fd(rt, eff_fd) {
                handle_sys_pwrite64(rt, eff_fd as u64, sqe.addr, sqe.len as u64, sqe.off as i64)
                    as i32
            } else {
                handle_sys_write(rt, eff_fd as u64, sqe.addr, sqe.len as u64) as i32
            }
        }
        IORING_OP_READV => {
            let iovcnt = sqe.len as u64;
            if sqe.off == u64::MAX || !is_seekable_fd(rt, eff_fd) {
                return handle_sys_readv(rt, eff_fd as u64, sqe.addr, iovcnt) as i32;
            }
            if iovcnt == 0 {
                return 0;
            }
            if iovcnt > 64 || !verify_user_range(sqe.addr, iovcnt * 16, 4096) {
                return EFAULT as i32;
            }
            let mut total = 0i64;
            let mut cur_off = sqe.off as i64;
            for i in 0..iovcnt {
                let ep = (sqe.addr + i * 16) as *const u64;
                let base = unsafe { core::ptr::read_unaligned(ep) };
                let len = unsafe { core::ptr::read_unaligned(ep.add(1)) };
                if len == 0 {
                    continue;
                }
                let n = handle_sys_pread64(rt, eff_fd as u64, base, len, cur_off);
                if n < 0 {
                    return (if total > 0 { total } else { n }) as i32;
                }
                total += n;
                cur_off = cur_off.saturating_add(n);
                if (n as u64) < len {
                    break;
                }
            }
            total as i32
        }
        IORING_OP_WRITEV => {
            let iovcnt = sqe.len as u64;
            if sqe.off == u64::MAX || !is_seekable_fd(rt, eff_fd) {
                return handle_sys_writev(rt, eff_fd as u64, sqe.addr, iovcnt) as i32;
            }
            if iovcnt == 0 {
                return 0;
            }
            if iovcnt > 64 || !verify_user_range(sqe.addr, iovcnt * 16, 4096) {
                return EFAULT as i32;
            }
            let mut total = 0i64;
            let mut cur_off = sqe.off as i64;
            for i in 0..iovcnt {
                let ep = (sqe.addr + i * 16) as *const u64;
                let base = unsafe { core::ptr::read_unaligned(ep) };
                let len = unsafe { core::ptr::read_unaligned(ep.add(1)) };
                if len == 0 {
                    continue;
                }
                let n = handle_sys_pwrite64(rt, eff_fd as u64, base, len, cur_off);
                if n < 0 {
                    return (if total > 0 { total } else { n }) as i32;
                }
                total += n;
                cur_off = cur_off.saturating_add(n);
                if (n as u64) < len {
                    break;
                }
            }
            total as i32
        }
        IORING_OP_FSYNC => handle_sys_fsync(rt, eff_fd as u64) as i32,
        IORING_OP_POLL_ADD => {
            let ready = fd_ready_mask(rt, eff_fd) as u32;
            let want = if sqe.rw_flags == 0 {
                0xFFFF
            } else {
                sqe.rw_flags
            };
            (ready & (want | (POLLHUP as u32))) as i32
        }
        IORING_OP_CLOSE => {
            if (sqe.flags & IOSQE_FIXED_FILE) != 0 || eff_fd == ring_fd {
                return EBADF as i32;
            }
            if eff_fd < 3
                || (eff_fd as usize) >= 3 + MAX_OPEN_FDS
                || rt.files[(eff_fd as usize) - 3].is_none()
            {
                return EBADF as i32;
            }
            close_fd_slot(rt, eff_fd as u64);
            0
        }
        _ => EINVAL as i32,
    }
}

fn handle_sys_io_uring_enter(
    rt: &mut UserRuntime,
    fd: u64,
    to_submit: u32,
    min_complete: u32,
    flags: u32,
) -> i64 {
    if fd < 3 || (fd as usize) >= 3 + MAX_OPEN_FDS {
        return EBADF;
    }
    let Some(OpenFile { kind: OpenFileKind::IoUring(uid), .. }) = &rt.files[(fd as usize) - 3]
    else {
        return EBADF;
    };
    let uid = *uid;
    if uid >= MAX_IO_URING_RINGS || rt.io_urings[uid].is_none() {
        return EBADF;
    }

    let (
        ring_frames,
        sqe_frames,
        sq_entries,
        cq_entries,
        sq_off_array,
        cq_off_cqes,
        fixed_files,
        fixed_bufs,
        mut link_failed,
    ) = {
        let Some(ring) = &rt.io_urings[uid] else {
            return EBADF;
        };
        (
            ring.ring_frames.clone(),
            ring.sqe_frames.clone(),
            ring.sq_entries,
            ring.cq_entries,
            ring.sq_off_array,
            ring.cq_off_cqes,
            ring.fixed_files.clone(),
            ring.fixed_bufs.clone(),
            ring.link_failed,
        )
    };

    let sq_mask = sq_entries - 1;
    let cq_mask = cq_entries - 1;

    let mut sq_head = {
        let Some(ring) = &rt.io_urings[uid] else {
            return EBADF;
        };
        uring_read_u32(ring, 0)
    };
    let sq_tail = {
        let Some(ring) = &rt.io_urings[uid] else {
            return EBADF;
        };
        uring_read_u32(ring, 4)
    };

    let avail = sq_tail.wrapping_sub(sq_head).min(sq_entries);
    let count = to_submit.min(avail);
    let mut submitted = 0u32;

    while submitted < count {
        let arr_off = sq_off_array + ((sq_head & sq_mask) as usize) * 4;
        let mut idx_bytes = [0u8; 4];
        let _ = uring_frames_read(&ring_frames, arr_off, &mut idx_bytes);
        let sqe_idx = u32::from_le_bytes(idx_bytes) & sq_mask;

        let mut sqe_raw = [0u8; size_of::<IoUringSqe>()];
        let _ = uring_frames_read(
            &sqe_frames,
            (sqe_idx as usize) * size_of::<IoUringSqe>(),
            &mut sqe_raw,
        );
        let sqe = unsafe { core::ptr::read_unaligned(sqe_raw.as_ptr() as *const IoUringSqe) };

        sq_head = sq_head.wrapping_add(1);
        submitted += 1;
        if let Some(ring) = &rt.io_urings[uid] {
            uring_write_u32(ring, 0, sq_head);
        }

        let res = if link_failed {
            ECANCELED as i32
        } else {
            execute_one_sqe(rt, fd as i32, &fixed_files, &fixed_bufs, sqe)
        };

        if (sqe.flags & IOSQE_IO_LINK) != 0 {
            if res < 0 {
                link_failed = true;
            }
        } else {
            link_failed = false;
        }

        let cqe = IoUringCqe {
            user_data: sqe.user_data,
            res,
            flags: 0,
        };
        if let Some(ring) = &rt.io_urings[uid] {
            let cq_head = uring_read_u32(ring, 32);
            let cq_tail = uring_read_u32(ring, 36);
            if cq_tail.wrapping_sub(cq_head) < cq_entries {
                let cqe_off =
                    cq_off_cqes + ((cq_tail & cq_mask) as usize) * size_of::<IoUringCqe>();
                let cqe_bytes = unsafe {
                    core::slice::from_raw_parts(
                        &cqe as *const IoUringCqe as *const u8,
                        size_of::<IoUringCqe>(),
                    )
                };
                let _ = uring_frames_write(&ring_frames, cqe_off, cqe_bytes);
                uring_write_u32(ring, 36, cq_tail.wrapping_add(1));
            } else {
                let ov = uring_read_u32(ring, 48).saturating_add(1);
                uring_write_u32(ring, 48, ov);
            }
        }
    }

    if let Some(ring) = &mut rt.io_urings[uid] {
        ring.link_failed = link_failed;
    }

    if (flags & IORING_ENTER_GETEVENTS) != 0 && min_complete > 0 {
        let ready = rt.io_urings[uid]
            .as_ref()
            .map_or(0, |ring| io_uring_cq_ready(ring));
        if ready < min_complete && submitted == 0 {
            return EAGAIN;
        }
    }
    submitted as i64
}

fn handle_sys_io_uring_register(
    rt: &mut UserRuntime,
    fd: u64,
    opcode: u32,
    arg: u64,
    nr_args: u32,
) -> i64 {
    if fd < 3 || (fd as usize) >= 3 + MAX_OPEN_FDS {
        return EBADF;
    }
    let Some(OpenFile { kind: OpenFileKind::IoUring(uid), .. }) = &rt.files[(fd as usize) - 3]
    else {
        return EBADF;
    };
    let uid = *uid;
    if uid >= MAX_IO_URING_RINGS || rt.io_urings[uid].is_none() {
        return EBADF;
    }

    match opcode {
        IORING_REGISTER_BUFFERS => {
            if nr_args == 0 || nr_args > 64 {
                return EINVAL;
            }
            if !verify_user_range(arg, (nr_args as u64) * 16, 4096) {
                return EFAULT;
            }
            let mut bufs = Vec::with_capacity(nr_args as usize);
            for i in 0..(nr_args as u64) {
                let ep = (arg + i * 16) as *const u64;
                let base = unsafe { core::ptr::read_unaligned(ep) };
                let len = unsafe { core::ptr::read_unaligned(ep.add(1)) };
                if len > 0 && !verify_user_range(base, len, USER_MAX_DYNAMIC_BYTES) {
                    return EFAULT;
                }
                bufs.push((base, len));
            }
            if let Some(ring) = &mut rt.io_urings[uid] {
                ring.fixed_bufs = bufs;
            }
            0
        }
        IORING_UNREGISTER_BUFFERS => {
            if arg != 0 || nr_args != 0 {
                return EINVAL;
            }
            if let Some(ring) = &mut rt.io_urings[uid] {
                ring.fixed_bufs.clear();
            }
            0
        }
        IORING_REGISTER_FILES => {
            if nr_args == 0 || nr_args > 64 {
                return EINVAL;
            }
            if !verify_user_range(arg, (nr_args as u64) * 4, 4096) {
                return EFAULT;
            }
            let mut files = Vec::with_capacity(nr_args as usize);
            for i in 0..(nr_args as u64) {
                let f = unsafe { core::ptr::read_unaligned((arg + i * 4) as *const i32) };
                if f != -1 {
                    if f < 0
                        || (f >= 3
                            && ((f as usize) >= 3 + MAX_OPEN_FDS
                                || rt.files[(f as usize) - 3].is_none()))
                    {
                        return EBADF;
                    }
                }
                files.push(f);
            }
            if let Some(ring) = &mut rt.io_urings[uid] {
                ring.fixed_files = files;
            }
            0
        }
        IORING_UNREGISTER_FILES => {
            if arg != 0 || nr_args != 0 {
                return EINVAL;
            }
            if let Some(ring) = &mut rt.io_urings[uid] {
                ring.fixed_files.clear();
            }
            0
        }
        IORING_REGISTER_FILES_UPDATE => {
            if nr_args == 0 || nr_args > 64 || !verify_user_range(arg, 16, 16) {
                return EINVAL;
            }
            let offset = unsafe { core::ptr::read_unaligned(arg as *const u32) } as usize;
            let fds_ptr = unsafe { core::ptr::read_unaligned((arg + 8) as *const u64) };
            if !verify_user_range(fds_ptr, (nr_args as u64) * 4, 4096) {
                return EFAULT;
            }
            let cur_len = rt.io_urings[uid]
                .as_ref()
                .map_or(0, |ring| ring.fixed_files.len());
            if offset.saturating_add(nr_args as usize) > cur_len {
                return EINVAL;
            }
            let mut updates = Vec::with_capacity(nr_args as usize);
            for i in 0..(nr_args as u64) {
                let f = unsafe { core::ptr::read_unaligned((fds_ptr + i * 4) as *const i32) };
                if f != -1 {
                    if f < 0
                        || (f >= 3
                            && ((f as usize) >= 3 + MAX_OPEN_FDS
                                || rt.files[(f as usize) - 3].is_none()))
                    {
                        return EBADF;
                    }
                }
                updates.push(f);
            }
            if let Some(ring) = &mut rt.io_urings[uid] {
                for (i, f) in updates.into_iter().enumerate() {
                    ring.fixed_files[offset + i] = f;
                }
            }
            nr_args as i64
        }
        _ => EINVAL,
    }
}

/// Dispatches Ring-3 `syscall` requests under the active [`SandboxPolicy`].
#[no_mangle]
pub extern "C" fn syscall_dispatch(regs: &mut SyscallRegs) -> i64 {
    let policy = unsafe { *ACTIVE_POLICY.0.get() };
    let count = SYSCALL_COUNT.fetch_add(1, Ordering::Relaxed) + 1;

    if count > policy.max_syscalls {
        serial_println!("[wmos] sandbox quota exceeded");
        unsafe { syscall_return_to_kernel(-2) }
    }

    let num = regs.rax;
    let a1 = regs.rdi;
    let a2 = regs.rsi;
    let a3 = regs.rdx;
    let a4 = regs.r10;
    let a5 = regs.r8;
    let a6 = regs.r9;

    if (num == SYS_WRITE || (num == SYS_WRITEV_OR_LEGACY_GETPID && (a1 == 1 || a1 == 2) && a2 != 0))
        && !policy.allow_write
    {
        serial_println!("[wmos] sandbox quota exceeded");
        unsafe { syscall_return_to_kernel(-2) }
    }

    if num == SYS_WMOS_SPAWN {
        return handle_sys_spawn_child(a1, a2, policy);
    }

    let rt = unsafe {
        match active_runtime_mut() {
            Some(r) => r,
            None => return ENOSYS,
        }
    };

    match num {
        SYS_READ => {
            let ret = handle_sys_read(rt, a1, a2, a3);
            if ret == EAGAIN && inet_is_fd_inet(rt, a1) && !inet_socket_is_nonblock(rt, a1) {
                if let Some(next_rax) = try_coop_replay(rt, regs, SYS_READ) {
                    return next_rax;
                }
            }
            ret
        }
        SYS_WRITE => {
            let ret = handle_sys_write(rt, a1, a2, a3);
            maybe_cooperative_thread_yield(rt, regs, ret)
        }
        SYS_OPEN => handle_sys_open_at(rt, AT_FDCWD, a1, a2, policy.allow_write),
        SYS_OPENAT => handle_sys_open_at(rt, a1 as i32, a2, a3, policy.allow_write),
        SYS_CLOSE => {
            close_fd_slot(rt, a1);
            0
        }
        SYS_STAT => handle_sys_stat_at(rt, AT_FDCWD, a1, a2, false, 0),
        SYS_LSTAT => handle_sys_stat_at(rt, AT_FDCWD, a1, a2, true, 0),
        SYS_FSTAT => handle_sys_fstat(rt, a1, a2),
        SYS_NEWFSTATAT => {
            handle_sys_stat_at(rt, a1 as i32, a2, a3, (a4 & AT_SYMLINK_NOFOLLOW) != 0, a4)
        }
        SYS_POLL | SYS_PPOLL => {
            let ret = handle_sys_poll(rt, a1, a2);
            let want_wait = if num == SYS_POLL {
                (a3 as i32) != 0
            } else {
                a3 != 0
            };
            if ret > 0 {
                rt.inet_wait_yields = 0;
            } else if ret == 0 && want_wait {
                if let Some(next_rax) = try_coop_replay(rt, regs, num) {
                    return next_rax;
                }
            }
            ret
        }
        SYS_SELECT => {
            let ret = handle_sys_select(rt, a1 as i32, a2, a3, a4, a5, false);
            if ret > 0 {
                rt.inet_wait_yields = 0;
            } else if ret == 0 && a5 != 0 {
                if let Some(next_rax) = try_coop_replay(rt, regs, num) {
                    return next_rax;
                }
            }
            ret
        }
        SYS_PSELECT6 => {
            let ret = handle_sys_select(rt, a1 as i32, a2, a3, a4, a5, true);
            if ret > 0 {
                rt.inet_wait_yields = 0;
            } else if ret == 0 && a5 != 0 {
                if let Some(next_rax) = try_coop_replay(rt, regs, num) {
                    return next_rax;
                }
            }
            ret
        }
        SYS_LSEEK => handle_sys_lseek(rt, a1, a2 as i64, a3),
        SYS_MMAP => handle_sys_mmap(rt, a1, a2, a3, a4, a5 as i64, a6),
        SYS_MPROTECT => handle_sys_mprotect(rt, a1, a2, a3),
        SYS_MUNMAP => handle_sys_munmap(rt, a1, a2),
        SYS_MADVISE => 0,
        SYS_MREMAP => handle_sys_mremap(rt, a1, a2, a3),
        SYS_BRK => handle_sys_brk(rt, a1),
        SYS_RT_SIGACTION => handle_sys_rt_sigaction(rt, a1, a2, a3, a4),
        SYS_RT_SIGPROCMASK => handle_sys_rt_sigprocmask(rt, regs, a1, a2, a3, a4),
        SYS_RT_SIGRETURN => handle_sys_rt_sigreturn(rt, regs),
        SYS_SIGALTSTACK | SYS_SET_ROBUST_LIST | SYS_MEMBARRIER => 0,
        SYS_GET_ROBUST_LIST => {
            if a2 != 0 && verify_user_write_range(a2, 8, 8) {
                unsafe {
                    *(a2 as *mut u64) = 0;
                }
            }
            if a3 != 0 && verify_user_write_range(a3, 8, 8) {
                unsafe {
                    *(a3 as *mut u64) = 0;
                }
            }
            0
        }
        SYS_IOCTL => {
            if a2 == FIONBIO && a3 != 0 && verify_user_range(a3, 4, 4) {
                if let Some(OpenFile { kind: OpenFileKind::InetSocket(sock), fl_flags, .. }) =
                    get_open_file_mut(rt, a1)
                {
                    let on = unsafe { core::ptr::read_unaligned(a3 as *const i32) } != 0;
                    if on {
                        *fl_flags |= O_NONBLOCK as u32;
                    } else {
                        *fl_flags &= !(O_NONBLOCK as u32);
                    }
                    sock.with_lock(|s| s.nonblock = on);
                    return 0;
                }
            }
            ENOTTY
        }
        SYS_PREAD64 => handle_sys_pread64(rt, a1, a2, a3, a4 as i64),
        SYS_PWRITE64 => handle_sys_pwrite64(rt, a1, a2, a3, a4 as i64),
        SYS_READV => handle_sys_readv(rt, a1, a2, a3),
        SYS_WRITEV_OR_LEGACY_GETPID => {
            // Backwards compatibility: legacy user/hello.S calls syscall 20 with (0,0,0) for getpid,
            // while Linux musl libc calls syscall 20 with (fd, iov_ptr!=0, iovcnt>0) for writev.
            if (a1 >= 1 || rt.stdio_redir[0].is_some()) && a2 != 0 && a3 > 0 {
                let ret = handle_sys_writev(rt, a1, a2, a3);
                maybe_cooperative_thread_yield(rt, regs, ret)
            } else {
                rt.pid as i64
            }
        }
        SYS_ACCESS => handle_sys_access_at(rt, AT_FDCWD, a1),
        SYS_FACCESSAT | SYS_FACCESSAT2 => handle_sys_access_at(rt, a1 as i32, a2),
        SYS_UNLINK => handle_sys_unlink_at(rt, AT_FDCWD, a1, policy.allow_write),
        SYS_UNLINKAT => {
            if (a3 & AT_REMOVEDIR) != 0 {
                handle_sys_rmdir_at(rt, a1 as i32, a2, policy.allow_write)
            } else {
                handle_sys_unlink_at(rt, a1 as i32, a2, policy.allow_write)
            }
        }
        SYS_MKDIR => handle_sys_mkdir_at(rt, AT_FDCWD, a1, policy.allow_write),
        SYS_MKDIRAT => handle_sys_mkdir_at(rt, a1 as i32, a2, policy.allow_write),
        SYS_RMDIR => handle_sys_rmdir_at(rt, AT_FDCWD, a1, policy.allow_write),
        SYS_GETDENTS64 => handle_sys_getdents64(rt, a1, a2, a3),
        SYS_RENAME => handle_sys_rename_at(rt, AT_FDCWD, a1, AT_FDCWD, a2, 0, policy.allow_write),
        SYS_RENAMEAT => {
            handle_sys_rename_at(rt, a1 as i32, a2, a3 as i32, a4, 0, policy.allow_write)
        }
        SYS_RENAMEAT2 => {
            handle_sys_rename_at(rt, a1 as i32, a2, a3 as i32, a4, a5, policy.allow_write)
        }
        SYS_SYMLINK => handle_sys_symlink_at(rt, a1, AT_FDCWD, a2, policy.allow_write),
        SYS_SYMLINKAT => handle_sys_symlink_at(rt, a1, a2 as i32, a3, policy.allow_write),
        SYS_CHMOD => {
            if let Some(raw) = read_user_cstr(a1, MAX_USER_PATH_LEN) {
                if let Ok(norm) = resolve_user_path_at(rt, AT_FDCWD, &raw) {
                    notify_vfs_inotify(&norm, IN_ATTRIB, 0);
                }
            }
            0
        }
        SYS_FCHMOD => {
            if let Some(p) = get_open_file(rt, a1).and_then(|f| f.path.clone()) {
                notify_vfs_inotify(&p, IN_ATTRIB, 0);
            }
            0
        }
        SYS_FCHMODAT => handle_sys_fchmodat(rt, a1 as i32, a2),
        SYS_UTIMENSAT => handle_sys_utimensat(rt, a1 as i32, a2),
        SYS_UMASK => {
            let old = rt.umask;
            rt.umask = (a1 as u32) & 0o777;
            old as i64
        }
        SYS_READLINK => handle_sys_readlink_at(rt, AT_FDCWD, a1, a2, a3),
        SYS_READLINKAT => handle_sys_readlink_at(rt, a1 as i32, a2, a3, a4),
        SYS_PIPE => handle_sys_pipe2(rt, a1, 0),
        SYS_PIPE2 => handle_sys_pipe2(rt, a1, a2),
        SYS_SCHED_YIELD => {
            if rt.threads.len() > 1 {
                if let Some(next_rax) =
                    switch_to_next_runnable_thread(rt, regs, 0, UserThreadState::Runnable)
                {
                    return next_rax;
                }
            }
            task::yield_now();
            0
        }
        SYS_NANOSLEEP => handle_sys_nanosleep(rt, regs, a1, a2),
        SYS_CLOCK_NANOSLEEP => handle_sys_nanosleep(rt, regs, a3, a4),
        SYS_DUP => handle_sys_dup(rt, a1),
        SYS_DUP2 => handle_sys_dup2(rt, a1, a2),
        SYS_DUP3 => handle_sys_dup3(rt, a1, a2, a3),
        SYS_GETPID => rt.pid as i64,
        SYS_SET_TID_ADDRESS => {
            let clear_tid = if a1 != 0 && verify_user_write_range(a1, 4, 4) {
                a1
            } else {
                0
            };
            if let Some(slot) = rt.threads.get_mut(rt.active_thread_idx) {
                slot.clear_child_tid = clear_tid;
            }
            rt.active_tid as i64
        }
        SYS_GETTID => {
            let ret = rt.active_tid as i64;
            maybe_cooperative_thread_yield(rt, regs, ret)
        }
        SYS_SOCKET => handle_sys_socket(rt, a1, a2, a3),
        SYS_CONNECT => handle_sys_connect(rt, a1, a2, a3),
        SYS_ACCEPT => {
            let ret = handle_sys_accept(rt, a1, 0, a2, a3);
            if ret == EAGAIN && inet_is_fd_inet(rt, a1) && !inet_socket_is_nonblock(rt, a1) {
                if let Some(next_rax) = try_coop_replay(rt, regs, SYS_ACCEPT) {
                    return next_rax;
                }
            }
            ret
        }
        SYS_ACCEPT4 => {
            let ret = handle_sys_accept(rt, a1, a4, a2, a3);
            if ret == EAGAIN && inet_is_fd_inet(rt, a1) && !inet_socket_is_nonblock(rt, a1) {
                if let Some(next_rax) = try_coop_replay(rt, regs, SYS_ACCEPT4) {
                    return next_rax;
                }
            }
            ret
        }
        SYS_SENDTO => handle_sys_sendto(rt, a1, a2, a3, a5, a6),
        SYS_RECVFROM => {
            let ret = handle_sys_recvfrom(rt, a1, a2, a3, a5, a6);
            if ret == EAGAIN && inet_is_fd_inet(rt, a1) && !inet_socket_is_nonblock(rt, a1) {
                if let Some(next_rax) = try_coop_replay(rt, regs, SYS_RECVFROM) {
                    return next_rax;
                }
            }
            ret
        }
        SYS_SENDMSG => handle_sys_sendmsg(rt, a1, a2, a3),
        SYS_RECVMSG => handle_sys_recvmsg(rt, a1, a2, a3),
        SYS_SHUTDOWN => handle_sys_shutdown(rt, a1, a2 as i32),
        SYS_BIND => handle_sys_bind(rt, a1, a2, a3),
        SYS_LISTEN => handle_sys_listen(rt, a1, a2 as i32),
        SYS_GETSOCKNAME => handle_sys_getsockname(rt, a1, a2, a3),
        SYS_GETPEERNAME => handle_sys_getpeername(rt, a1, a2, a3),
        SYS_SOCKETPAIR => handle_sys_socketpair(rt, a1, a2, a4),
        SYS_SETSOCKOPT => handle_sys_setsockopt(rt, a1, a2 as i32, a3 as i32, a4, a5),
        SYS_GETSOCKOPT => handle_sys_getsockopt(rt, a1, a2 as i32, a3 as i32, a4, a5),
        SYS_CLONE => handle_sys_clone(rt, regs, a1, a2, a3, a4, a5),
        SYS_FORK | SYS_VFORK => handle_sys_fork_common(rt, regs, 0, 0, 0, 0),
        SYS_EXECVE => handle_sys_execve(rt, a1, a2, a3, policy),
        SYS_EPOLL_CREATE => handle_sys_epoll_create(rt, 0),
        SYS_EPOLL_CREATE1 => handle_sys_epoll_create(rt, a1),
        SYS_EPOLL_CTL => handle_sys_epoll_ctl(rt, a1, a2, a3 as i32, a4),
        SYS_EPOLL_WAIT | SYS_EPOLL_PWAIT => {
            let ret = handle_sys_epoll_wait(rt, a1, a2, a3 as i32, a4 as i32);
            if ret > 0 {
                rt.inet_wait_yields = 0;
            } else if ret == 0 && (a4 as i32) != 0 {
                if let Some(next_rax) = try_coop_replay(rt, regs, num) {
                    return next_rax;
                }
            }
            ret
        }
        SYS_INOTIFY_INIT => handle_sys_inotify_init1(rt, 0),
        SYS_INOTIFY_INIT1 => handle_sys_inotify_init1(rt, a1),
        SYS_INOTIFY_ADD_WATCH => handle_sys_inotify_add_watch(rt, a1, a2, a3 as u32),
        SYS_INOTIFY_RM_WATCH => handle_sys_inotify_rm_watch(rt, a1, a2 as i32),
        SYS_SIGNALFD => handle_sys_signalfd4(rt, a1 as i32, a2, a3, 0),
        SYS_SIGNALFD4 => handle_sys_signalfd4(rt, a1 as i32, a2, a3, a4 as u32),
        SYS_EVENTFD => handle_sys_eventfd2(rt, a1 as u32, 0),
        SYS_EVENTFD2 => handle_sys_eventfd2(rt, a1 as u32, a2 as u32),
        SYS_TIMERFD_CREATE => handle_sys_timerfd_create(rt, a1 as u32, a2 as u32),
        SYS_TIMERFD_SETTIME => handle_sys_timerfd_settime(rt, a1, a2 as u32, a3, a4),
        SYS_TIMERFD_GETTIME => handle_sys_timerfd_gettime(rt, a1, a2),
        SYS_MEMFD_CREATE => handle_sys_memfd_create(rt, a1, a2 as u32),
        SYS_IO_URING_SETUP => handle_sys_io_uring_setup(rt, a1 as u32, a2),
        SYS_IO_URING_ENTER => {
            handle_sys_io_uring_enter(rt, a1, a2 as u32, a3 as u32, a4 as u32)
        }
        SYS_IO_URING_REGISTER => {
            handle_sys_io_uring_register(rt, a1, a2 as u32, a3, a4 as u32)
        }
        SYS_WMOS_WIN_OPEN => handle_sys_win_open(rt, a1, a2, a3),
        SYS_WMOS_WIN_PRESENT => handle_sys_win_present(a1, a2, a3),
        SYS_WMOS_WIN_POLL => handle_sys_win_poll(a1, a2),
        SYS_WMOS_WIN_CLOSE => {
            if crate::gfx::winsrv::close_window(a1 as u32) { 0 } else { EINVAL }
        }
        SYS_WMOS_CLIPBOARD => handle_sys_clipboard(rt, a1, a2, a3),
        SYS_WMOS_WIN_IME => handle_sys_win_ime(a1, a2, a3),
        SYS_GETPPID => rt.ppid as i64,
        SYS_GETUID | SYS_GETEUID => rt.uid as i64,
        SYS_GETGID | SYS_GETEGID => rt.gid as i64,
        SYS_SETPGID => 0,
        SYS_GETPGRP | SYS_SETSID => rt.pid as i64,
        SYS_GETPGID | SYS_GETSID => (if a1 == 0 { rt.pid } else { a1 as u32 }) as i64,
        SYS_WAIT4 => handle_sys_wait4(rt, a1 as i32, a2, a4),
        SYS_WAITID => handle_sys_waitid(rt, a1, a2, a3, a4, a5),
        SYS_KILL => handle_sys_kill(rt, regs, a1 as i32, a2 as u32),
        SYS_SCHED_GETCPU => {
            if a1 != 0 && verify_user_write_range(a1, 4, 4) {
                unsafe {
                    *(a1 as *mut u32) = apic::lapic_id();
                }
            }
            if a2 != 0 && verify_user_write_range(a2, 4, 4) {
                unsafe {
                    *(a2 as *mut u32) = 0;
                }
            }
            0
        }
        SYS_UNAME => handle_sys_uname(a1),
        SYS_FCNTL => handle_sys_fcntl(rt, a1, a2, a3),
        SYS_FSYNC | SYS_FDATASYNC => handle_sys_fsync(rt, a1),
        SYS_FTRUNCATE => handle_sys_ftruncate(rt, a1, a2 as i64),
        SYS_GETCWD => handle_sys_getcwd(rt, a1, a2),
        SYS_CHDIR => handle_sys_chdir(rt, a1),
        SYS_FCHDIR => handle_sys_fchdir(rt, a1),
        SYS_STATFS => handle_sys_statfs(rt, a1, a2),
        SYS_FSTATFS => handle_sys_fstatfs(rt, a1, a2),
        SYS_GETTIMEOFDAY_OR_LEGACY_UPTIME => {
            if a1 != 0 {
                handle_sys_gettimeofday(a1)
            } else {
                pit::uptime_secs() as i64
            }
        }
        SYS_GETRLIMIT => {
            if a2 != 0 {
                if !verify_user_write_range(a2, 16, 16) {
                    return EFAULT;
                }
                let (cur, max) = rlimit_for_resource(a1);
                unsafe {
                    *(a2 as *mut u64) = cur;
                    *((a2 + 8) as *mut u64) = max;
                }
            }
            0
        }
        SYS_SETRLIMIT => {
            if a2 != 0 && !verify_user_range(a2, 16, 16) {
                return EFAULT;
            }
            0
        }
        SYS_GETRUSAGE => handle_sys_getrusage(a2),
        SYS_TIMES => handle_sys_times(a1),
        SYS_SYSINFO => {
            if !verify_user_write_range(a1, 112, 112) {
                return EFAULT;
            }
            unsafe {
                write_bytes(a1 as *mut u8, 0, 112);
                *(a1 as *mut i64) = pit::uptime_secs() as i64; // uptime
                *((a1 + 32) as *mut u64) = 256 * 1024 * 1024; // totalram
                *((a1 + 40) as *mut u64) = 128 * 1024 * 1024; // freeram
                *((a1 + 104) as *mut u32) = 1; // mem_unit
            }
            0
        }
        SYS_ARCH_PRCTL => match a1 {
            ARCH_SET_FS => {
                if a2 >= USER_ADDR_LIMIT {
                    return EINVAL;
                }
                rt.fs_base = a2;
                if let Some(slot) = rt.threads.get_mut(rt.active_thread_idx) {
                    slot.fs_base = a2;
                }
                unsafe { wrmsr(IA32_FS_BASE, a2) };
                0
            }
            ARCH_GET_FS => {
                if !verify_user_write_range(a2, 8, 8) {
                    return EFAULT;
                }
                unsafe { *(a2 as *mut u64) = rt.fs_base };
                0
            }
            _ => EINVAL,
        },
        SYS_FUTEX => handle_sys_futex(rt, regs, a1, a2, a3 as u32, a4, a5, a6),
        SYS_SCHED_GETAFFINITY => {
            if a2 < 8 || !verify_user_write_range(a3, 8, 4096) {
                return EINVAL;
            }
            unsafe {
                write_bytes(a3 as *mut u8, 0, (a2 as usize).min(64));
                *(a3 as *mut u64) = 1u64;
            }
            8
        }
        SYS_CLOCK_GETTIME => {
            let ret = handle_sys_clock_gettime(a1, a2);
            maybe_cooperative_thread_yield(rt, regs, ret)
        }
        SYS_CLOCK_GETRES => handle_sys_clock_getres(a2),
        SYS_PRLIMIT64 => {
            if a3 != 0 && !verify_user_range(a3, 16, 16) {
                return EFAULT;
            }
            if a4 != 0 {
                if !verify_user_write_range(a4, 16, 16) {
                    return EFAULT;
                }
                let (cur, max) = rlimit_for_resource(a2);
                unsafe {
                    *(a4 as *mut u64) = cur;
                    *((a4 + 8) as *mut u64) = max;
                }
            }
            0
        }
        SYS_GETRANDOM => {
            let n = a2.min(4096);
            if !verify_user_write_range(a1, n, 4096) {
                return EFAULT;
            }
            let dst = unsafe { core::slice::from_raw_parts_mut(a1 as *mut u8, n as usize) };
            let mut i = 0usize;
            while i < dst.len() {
                let bytes = rt.next_rand64().to_le_bytes();
                let take = (dst.len() - i).min(8);
                dst[i..i + take].copy_from_slice(&bytes[..take]);
                i += take;
            }
            n as i64
        }
        SYS_EXIT => handle_sys_exit_thread(rt, regs, a1 as i64),
        SYS_EXIT_GROUP => {
            if crate::user::r3sched::is_active() {
                crate::user::r3sched::on_active_task_exit(a1 as i64);
            }
            unsafe { syscall_return_to_kernel(a1 as i64) }
        }
        SYS_TKILL => handle_sys_tgkill(rt, regs, 0, a1 as i32, a2, false),
        SYS_TGKILL => handle_sys_tgkill(rt, regs, a1 as i32, a2 as i32, a3, true),
        SYS_STATX => handle_sys_statx(rt, a1 as i32, a2, a3, a4 as u32, a5),
        SYS_RSEQ => ENOSYS,
        other => {
            serial_println!("[wmos] user unhandled syscall={}", other);
            ENOSYS
        }
    }
}

/// Enables Ring-3 FPU/SSE2, `IA32_EFER.SCE`, and programs `STAR`, `LSTAR`, and `FMASK`.
pub fn init() {
    enable_user_fpu_sse();
    unsafe {
        SYSCALL_STACK_TOP = (SYSCALL_STACKS[0].0.get() as u64) + SYSCALL_STACK_SIZE as u64;

        let efer = rdmsr(IA32_EFER);
        wrmsr(IA32_EFER, efer | 1);

        let star = (0x0010u64 << 48) | (0x0008u64 << 32);
        wrmsr(IA32_STAR, star);

        let lstar = syscall_entry as *const () as usize as u64;
        wrmsr(IA32_LSTAR, lstar);

        wrmsr(IA32_FMASK, 0x200);
    }
}

/// Enters CPL=3 user mode with nestable per-depth syscall stacks, full POSIX IPC pipes,
/// TCC `app_id`, and explicit `exe_path` (used by `/proc/self/exe` and `AT_EXECFN`).
#[allow(clippy::too_many_arguments)]
pub fn enter_user_mode_with_io_app_exe(
    pid: u32,
    ppid: u32,
    app_id: &str,
    exe_path: &str,
    entry_rip: u64,
    user_rsp: u64,
    user_space: &mut UserAddressSpace,
    brk_base: u64,
    stdin: &[u8],
    policy: SandboxPolicy,
    log_stdout: bool,
) -> (i64, String) {
    let depth = NEST_DEPTH.load(Ordering::Acquire);
    if depth >= MAX_NEST_DEPTH {
        return (-1, String::from("Maximum nested process depth exceeded"));
    }

    let rflags: u64;
    unsafe {
        asm!("pushfq", "pop {}", out(reg) rflags, options(nomem, preserves_flags));
    }
    let saved_if = (rflags & 0x200) != 0;
    let cur_user = auth::current_user();

    cpu::cli();
    let user_cr3 = user_space.pml4_phys();
    let caller_cr3 = vmm::kernel_cr3();

    let (
        prev_kernel_save_rsp,
        prev_kernel_cr3,
        prev_syscall_stack_top,
        prev_user_rsp_scratch,
        prev_fs_base,
        prev_policy,
        prev_syscall_count,
        prev_runtime_ptr,
        prev_runtime,
    ) = unsafe {
        let saved = (
            KERNEL_SAVE_RSP,
            KERNEL_CR3_VAL,
            SYSCALL_STACK_TOP,
            USER_RSP_SCRATCH,
            rdmsr(IA32_FS_BASE),
            *ACTIVE_POLICY.0.get(),
            SYSCALL_COUNT.load(Ordering::Acquire),
            USER_RUNTIME_PTR.load(Ordering::Acquire),
            (*USER_RUNTIME.0.get()).take(),
        );

        NEST_DEPTH.store(depth + 1, Ordering::Release);
        SYSCALL_STACK_TOP = (SYSCALL_STACKS[depth].0.get() as u64) + SYSCALL_STACK_SIZE as u64;
        KERNEL_CR3_VAL = caller_cr3;
        wrmsr(IA32_FS_BASE, 0);
        *ACTIVE_POLICY.0.get() = policy;
        SYSCALL_COUNT.store(0, Ordering::Release);
        USER_RUNTIME_PTR.store(0, Ordering::Release);
        let mut new_rt = UserRuntime::new_for_process(
            pid,
            ppid,
            cur_user.uid,
            cur_user.gid,
            user_space as *mut UserAddressSpace,
            brk_base,
            stdin,
            log_stdout,
        );
        new_rt.app_id = String::from(app_id);
        if !exe_path.is_empty() {
            new_rt.exe_path = if exe_path.starts_with('/') {
                String::from(exe_path)
            } else {
                format!("/{}", exe_path)
            };
        }
        *USER_RUNTIME.0.get() = Some(new_rt);
        saved
    };

    let exit_code = unsafe { enter_user_trampoline(entry_rip, user_rsp, user_cr3) };
    let _ = crate::user::futex::clear_address_space(user_cr3);

    let stdout = unsafe {
        let out = match (*USER_RUNTIME.0.get()).take() {
            Some(mut rt) => rt.finish_and_take_stdout(),
            None => String::new(),
        };

        KERNEL_SAVE_RSP = prev_kernel_save_rsp;
        KERNEL_CR3_VAL = prev_kernel_cr3;
        SYSCALL_STACK_TOP = prev_syscall_stack_top;
        USER_RSP_SCRATCH = prev_user_rsp_scratch;
        wrmsr(IA32_FS_BASE, prev_fs_base);
        *ACTIVE_POLICY.0.get() = prev_policy;
        SYSCALL_COUNT.store(prev_syscall_count, Ordering::Release);
        USER_RUNTIME_PTR.store(prev_runtime_ptr, Ordering::Release);
        *USER_RUNTIME.0.get() = prev_runtime;
        NEST_DEPTH.store(depth, Ordering::Release);
        out
    };

    if saved_if {
        cpu::sti();
    }

    (exit_code, stdout)
}

/// Enters CPL=3 user mode with nestable per-depth syscall stacks, full POSIX IPC pipes, and TCC `app_id`.
#[allow(clippy::too_many_arguments)]
#[allow(dead_code)]
pub fn enter_user_mode_with_io_app(
    pid: u32,
    ppid: u32,
    app_id: &str,
    entry_rip: u64,
    user_rsp: u64,
    user_space: &mut UserAddressSpace,
    brk_base: u64,
    stdin: &[u8],
    policy: SandboxPolicy,
    log_stdout: bool,
) -> (i64, String) {
    enter_user_mode_with_io_app_exe(
        pid,
        ppid,
        app_id,
        "/wmos-app",
        entry_rip,
        user_rsp,
        user_space,
        brk_base,
        stdin,
        policy,
        log_stdout,
    )
}

/// Enters CPL=3 user mode under the default `"user_elf"` TCC app identity.
#[allow(clippy::too_many_arguments)]
#[allow(dead_code)]
pub fn enter_user_mode_with_io_pid(
    pid: u32,
    ppid: u32,
    entry_rip: u64,
    user_rsp: u64,
    user_space: &mut UserAddressSpace,
    brk_base: u64,
    stdin: &[u8],
    policy: SandboxPolicy,
    log_stdout: bool,
) -> (i64, String) {
    enter_user_mode_with_io_app(
        pid,
        ppid,
        "user_elf",
        entry_rip,
        user_rsp,
        user_space,
        brk_base,
        stdin,
        policy,
        log_stdout,
    )
}

/// Aborts the active Ring-3 process after a CPL=3 CPU fault and returns to the kernel caller.
pub fn abort_user_from_fault(code: i64) -> ! {
    if crate::user::r3sched::is_active() {
        crate::user::r3sched::on_active_task_exit(code);
    }
    unsafe { syscall_return_to_kernel(code) }
}

// ============================================================================
// Wave 3 (v92.0.0) End-to-End Linux ABI Expansion Self-Test
// ============================================================================

#[allow(dead_code)]
struct SelftestCr3Guard {
    caller_cr3: u64,
    prev_runtime_ptr: usize,
    prev_policy: SandboxPolicy,
    prev_syscall_count: u64,
    saved_if: bool,
}

impl Drop for SelftestCr3Guard {
    fn drop(&mut self) {
        unsafe {
            USER_RUNTIME_PTR.store(self.prev_runtime_ptr, Ordering::Release);
            *ACTIVE_POLICY.0.get() = self.prev_policy;
            SYSCALL_COUNT.store(self.prev_syscall_count, Ordering::Release);
            vmm::write_cr3(self.caller_cr3);
        }
        if self.saved_if {
            cpu::sti();
        }
    }
}

#[allow(dead_code)]
fn dispatch_sc(
    num: u64,
    a1: u64,
    a2: u64,
    a3: u64,
    a4: u64,
    a5: u64,
    a6: u64,
) -> i64 {
    let mut regs = SyscallRegs {
        rax: num,
        rdi: a1,
        rsi: a2,
        rdx: a3,
        r10: a4,
        r8: a5,
        r9: a6,
        r15: 0,
        r14: 0,
        r13: 0,
        r12: 0,
        rbx: 0,
        rbp: 0,
        r11: 0x202,
        rcx: 0x1000_0000,
        user_rsp: 0x1000_7F00,
    };
    syscall_dispatch(&mut regs)
}

#[allow(dead_code)]
fn write_u_cstr(addr: u64, s: &[u8]) {
    unsafe {
        copy_nonoverlapping(s.as_ptr(), addr as *mut u8, s.len());
        *((addr + s.len() as u64) as *mut u8) = 0;
    }
}

/// Runs the Wave 3 (`v92.0.0`) Linux ABI expansion verification across `io_uring`,
/// `inotify`, `memfd_create` + file sealing + `AF_UNIX` `SCM_RIGHTS`, `AF_NETLINK`
/// (`RTM_GETLINK` / `RTM_GETADDR`), `eventfd2` / `signalfd4` / `timerfd`, and `/proc/sys`.
#[allow(dead_code)]
pub fn linux_abi_v80_selftest() -> bool {
    // 0. Direct procfs checks before entering isolated user address space
    let proc_direct_ok = fs::procfs::read_virtual("/proc/sys/kernel/io_uring_disabled").as_deref()
        == Some(b"0\n".as_slice())
        && fs::procfs::read_virtual("/proc/sys/fs/inotify/max_user_watches").as_deref()
            == Some(b"65536\n".as_slice())
        && fs::procfs::read_virtual("/proc/sys/fs/inotify/max_user_instances").as_deref()
            == Some(b"128\n".as_slice())
        && fs::procfs::read_virtual("/proc/net/netlink")
            .and_then(|b| alloc::string::String::from_utf8(b).ok())
            .is_some_and(|s| s.starts_with("sk       Eth Pid"));
    if !proc_direct_ok {
        return false;
    }

    let Ok(mut user_space) = UserAddressSpace::create_user_space() else {
        return false;
    };
    const SCRATCH_BASE: u64 = 0x0000_0000_1000_0000;
    for p in 0..8u64 {
        if user_space
            .ensure_user_page(SCRATCH_BASE + p * PAGE_SIZE, true)
            .is_err()
        {
            return false;
        }
    }

    let cur_user = auth::current_user();
    let mut rt = alloc::boxed::Box::new(UserRuntime::new_for_process(
        8080,
        1,
        cur_user.uid,
        cur_user.gid,
        &mut user_space as *mut UserAddressSpace,
        0x0000_0000_1200_0000,
        &[],
        false,
    ));

    let rflags: u64;
    unsafe {
        asm!("pushfq", "pop {}", out(reg) rflags, options(nomem, preserves_flags));
    }
    let saved_if = (rflags & 0x200) != 0;
    cpu::cli();
    let caller_cr3 = vmm::kernel_cr3();
    let guard = unsafe {
        let g = SelftestCr3Guard {
            caller_cr3,
            prev_runtime_ptr: USER_RUNTIME_PTR.load(Ordering::Acquire),
            prev_policy: *ACTIVE_POLICY.0.get(),
            prev_syscall_count: SYSCALL_COUNT.load(Ordering::Acquire),
            saved_if,
        };
        *ACTIVE_POLICY.0.get() = SandboxPolicy::default_unrestricted();
        SYSCALL_COUNT.store(0, Ordering::Release);
        vmm::write_cr3(user_space.pml4_phys());
        USER_RUNTIME_PTR.store(&mut *rt as *mut UserRuntime as usize, Ordering::Release);
        g
    };

    // Verify Ring-3 open() + read() on /proc/sys/kernel/io_uring_disabled
    let proc_path_va = SCRATCH_BASE;
    let proc_buf_va = SCRATCH_BASE + 0x100;
    write_u_cstr(proc_path_va, b"/proc/sys/kernel/io_uring_disabled");
    let pfd = dispatch_sc(SYS_OPEN, proc_path_va, 0, 0, 0, 0, 0);
    let pn = if pfd >= 3 {
        let r = dispatch_sc(SYS_READ, pfd as u64, proc_buf_va, 16, 0, 0, 0);
        let _ = dispatch_sc(SYS_CLOSE, pfd as u64, 0, 0, 0, 0, 0);
        r
    } else {
        -1
    };
    let proc_syscall_ok = pn == 2
        && unsafe { core::slice::from_raw_parts(proc_buf_va as *const u8, 2) } == b"0\n";

    // ========================================================================
    // 1. io_uring multi-SQE batch read/write/nop/fsync/poll/close + register
    // ========================================================================
    let io_uring_ok = {
        let params_va = SCRATCH_BASE + 0x200;
        let name_va = SCRATCH_BASE + 0x300;
        let wbuf_va = SCRATCH_BASE + 0x400;
        let rbuf_va = SCRATCH_BASE + 0x500;
        let iov_va = SCRATCH_BASE + 0x600;
        let fds_va = SCRATCH_BASE + 0x700;
        let pipe_va = SCRATCH_BASE + 0x780;

        unsafe {
            write_bytes(params_va as *mut u8, 0, size_of::<IoUringParams>());
        }
        let ring_fd = dispatch_sc(SYS_IO_URING_SETUP, 8, params_va, 0, 0, 0, 0);
        let params = unsafe { core::ptr::read_unaligned(params_va as *const IoUringParams) };

        write_u_cstr(name_va, b"uring_target");
        let target_fd = dispatch_sc(
            SYS_MEMFD_CREATE,
            name_va,
            (MFD_CLOEXEC | MFD_ALLOW_SEALING) as u64,
            0,
            0,
            0,
            0,
        );
        let pipe_rc = dispatch_sc(SYS_PIPE2, pipe_va, 0, 0, 0, 0, 0);
        let pipe_r = unsafe { *(pipe_va as *const i32) };
        let pipe_w = unsafe { *((pipe_va + 4) as *const i32) };

        let ring_map = if ring_fd >= 3 {
            dispatch_sc(
                SYS_MMAP,
                0,
                PAGE_SIZE,
                PROT_READ | PROT_WRITE,
                MAP_SHARED,
                ring_fd as u64,
                IORING_OFF_SQ_RING,
            )
        } else {
            -1
        };
        let sqe_map = if ring_fd >= 3 {
            dispatch_sc(
                SYS_MMAP,
                0,
                PAGE_SIZE,
                PROT_READ | PROT_WRITE,
                MAP_SHARED,
                ring_fd as u64,
                IORING_OFF_SQES,
            )
        } else {
            -1
        };

        if ring_fd >= 3
            && target_fd >= 3
            && pipe_rc == 0
            && ring_map > 0
            && sqe_map > 0
            && params.sq_entries == 8
            && params.cq_entries == 16
        {
            let payload = b"WMOS_URING_V80_OK";
            unsafe {
                copy_nonoverlapping(payload.as_ptr(), wbuf_va as *mut u8, payload.len());
                write_bytes(rbuf_va as *mut u8, 0, 32);
                *(iov_va as *mut u64) = wbuf_va;
                *((iov_va + 8) as *mut u64) = 64;
                *(fds_va as *mut i32) = target_fd as i32;
            }
            let reg_b = dispatch_sc(
                SYS_IO_URING_REGISTER,
                ring_fd as u64,
                IORING_REGISTER_BUFFERS as u64,
                iov_va,
                1,
                0,
                0,
            );
            let reg_f = dispatch_sc(
                SYS_IO_URING_REGISTER,
                ring_fd as u64,
                IORING_REGISTER_FILES as u64,
                fds_va,
                1,
                0,
                0,
            );

            let sqes: [IoUringSqe; 6] = [
                IoUringSqe {
                    opcode: IORING_OP_NOP,
                    user_data: 0xA001,
                    ..IoUringSqe::default()
                },
                IoUringSqe {
                    opcode: IORING_OP_WRITE,
                    flags: IOSQE_FIXED_FILE,
                    fd: 0,
                    off: 0,
                    addr: wbuf_va,
                    len: payload.len() as u32,
                    user_data: 0xA002,
                    ..IoUringSqe::default()
                },
                IoUringSqe {
                    opcode: IORING_OP_FSYNC,
                    fd: target_fd as i32,
                    user_data: 0xA003,
                    ..IoUringSqe::default()
                },
                IoUringSqe {
                    opcode: IORING_OP_READ,
                    fd: target_fd as i32,
                    off: 0,
                    addr: rbuf_va,
                    len: payload.len() as u32,
                    user_data: 0xA004,
                    ..IoUringSqe::default()
                },
                IoUringSqe {
                    opcode: IORING_OP_POLL_ADD,
                    fd: pipe_w,
                    rw_flags: POLLOUT as u32,
                    user_data: 0xA005,
                    ..IoUringSqe::default()
                },
                IoUringSqe {
                    opcode: IORING_OP_CLOSE,
                    fd: pipe_r,
                    user_data: 0xA006,
                    ..IoUringSqe::default()
                },
            ];
            let ring_u = ring_map as u64;
            let sqe_u = sqe_map as u64;
            unsafe {
                for (idx, s) in sqes.iter().enumerate() {
                    core::ptr::write_unaligned(
                        (sqe_u + (idx as u64) * 64) as *mut IoUringSqe,
                        *s,
                    );
                }
                write_volatile((ring_u + params.sq_off.tail as u64) as *mut u32, 6);
            }
            let entered = dispatch_sc(
                SYS_IO_URING_ENTER,
                ring_fd as u64,
                6,
                6,
                IORING_ENTER_GETEVENTS as u64,
                0,
                0,
            );
            let cq_head =
                unsafe { read_volatile((ring_u + params.cq_off.head as u64) as *const u32) };
            let cq_tail =
                unsafe { read_volatile((ring_u + params.cq_off.tail as u64) as *const u32) };
            let mut cqe_ok = entered == 6 && reg_b == 0 && reg_f == 0 && (cq_tail - cq_head) == 6;
            if cqe_ok {
                let expected: [(u64, i32); 6] = [
                    (0xA001, 0),
                    (0xA002, payload.len() as i32),
                    (0xA003, 0),
                    (0xA004, payload.len() as i32),
                    (0xA005, POLLOUT as i32),
                    (0xA006, 0),
                ];
                for (k, &(ud, want_res)) in expected.iter().enumerate() {
                    let cqe = unsafe {
                        core::ptr::read_unaligned(
                            (ring_u + params.cq_off.cqes as u64 + (k as u64) * 16)
                                as *const IoUringCqe,
                        )
                    };
                    if cqe.user_data != ud || cqe.res != want_res {
                        cqe_ok = false;
                    }
                }
                unsafe {
                    write_volatile((ring_u + params.cq_off.head as u64) as *mut u32, 6);
                }
            }
            let read_slice =
                unsafe { core::slice::from_raw_parts(rbuf_va as *const u8, payload.len()) };
            let data_ok = read_slice == payload;

            // Exercise IORING_OP_WRITEV + IORING_OP_READV
            let rbuf2_va = SCRATCH_BASE + 0x580;
            let iov_r_va = SCRATCH_BASE + 0x640;
            unsafe {
                write_bytes(rbuf2_va as *mut u8, 0, 32);
                *(iov_va as *mut u64) = wbuf_va;
                *((iov_va + 8) as *mut u64) = 9;
                *(iov_r_va as *mut u64) = rbuf2_va;
                *((iov_r_va + 8) as *mut u64) = 9;
                core::ptr::write_unaligned(
                    (sqe_u + 6 * 64) as *mut IoUringSqe,
                    IoUringSqe {
                        opcode: IORING_OP_WRITEV,
                        fd: target_fd as i32,
                        off: 32,
                        addr: iov_va,
                        len: 1,
                        user_data: 0xA007,
                        ..IoUringSqe::default()
                    },
                );
                core::ptr::write_unaligned(
                    (sqe_u + 7 * 64) as *mut IoUringSqe,
                    IoUringSqe {
                        opcode: IORING_OP_READV,
                        fd: target_fd as i32,
                        off: 32,
                        addr: iov_r_va,
                        len: 1,
                        user_data: 0xA008,
                        ..IoUringSqe::default()
                    },
                );
                write_volatile((ring_u + params.sq_off.tail as u64) as *mut u32, 8);
            }
            let entered2 = dispatch_sc(
                SYS_IO_URING_ENTER,
                ring_fd as u64,
                2,
                2,
                IORING_ENTER_GETEVENTS as u64,
                0,
                0,
            );
            let vec_slice = unsafe { core::slice::from_raw_parts(rbuf2_va as *const u8, 9) };
            let vec_ok = entered2 == 2 && vec_slice == &payload[..9];

            let _ = dispatch_sc(SYS_CLOSE, pipe_w as u64, 0, 0, 0, 0, 0);
            let _ = dispatch_sc(SYS_CLOSE, target_fd as u64, 0, 0, 0, 0, 0);
            let _ = dispatch_sc(SYS_CLOSE, ring_fd as u64, 0, 0, 0, 0, 0);
            cqe_ok && data_ok && vec_ok
        } else {
            false
        }
    };

    // ========================================================================
    // 2. inotify watch + VFS events + poll/epoll_wait + binary event read
    // ========================================================================
    let inotify_ok = {
        let dir_va = SCRATCH_BASE + 0x1000;
        let f1_va = SCRATCH_BASE + 0x1100;
        let f2_va = SCRATCH_BASE + 0x1200;
        let ev_buf_va = SCRATCH_BASE + 0x1300;
        let pollfd_va = SCRATCH_BASE + 0x1700;
        let epev_va = SCRATCH_BASE + 0x1740;

        write_u_cstr(dir_va, b"/tmp_v80_inotify");
        write_u_cstr(f1_va, b"/tmp_v80_inotify/alpha.txt");
        write_u_cstr(f2_va, b"/tmp_v80_inotify/beta.txt");
        let _ = fs::remove_tree("tmp_v80_inotify");

        let mk = dispatch_sc(SYS_MKDIR, dir_va, 0o755, 0, 0, 0, 0);
        let ifd = dispatch_sc(
            SYS_INOTIFY_INIT1,
            (IN_NONBLOCK | IN_CLOEXEC) as u64,
            0,
            0,
            0,
            0,
            0,
        );
        let watch_mask = IN_ACCESS
            | IN_MODIFY
            | IN_ATTRIB
            | IN_CLOSE_WRITE
            | IN_OPEN
            | IN_MOVED_FROM
            | IN_MOVED_TO
            | IN_CREATE
            | IN_DELETE;
        let wd = if ifd >= 3 {
            dispatch_sc(
                SYS_INOTIFY_ADD_WATCH,
                ifd as u64,
                dir_va,
                watch_mask as u64,
                0,
                0,
                0,
            )
        } else {
            -1
        };
        let epfd = dispatch_sc(SYS_EPOLL_CREATE1, 0, 0, 0, 0, 0, 0);
        if epfd >= 3 && ifd >= 3 {
            unsafe {
                core::ptr::write_unaligned(epev_va as *mut u32, POLLIN as u32);
                core::ptr::write_unaligned((epev_va + 4) as *mut u64, 0x77);
            }
            let _ = dispatch_sc(
                SYS_EPOLL_CTL,
                epfd as u64,
                EPOLL_CTL_ADD,
                ifd as u64,
                epev_va,
                0,
                0,
            );
        }

        let wfd = dispatch_sc(
            SYS_OPEN,
            f1_va,
            O_CREAT | O_RDWR | O_TRUNC,
            0o644,
            0,
            0,
            0,
        );
        if wfd >= 3 {
            write_u_cstr(ev_buf_va, b"inotify-v80");
            let _ = dispatch_sc(SYS_WRITE, wfd as u64, ev_buf_va, 11, 0, 0, 0);
            let _ = dispatch_sc(SYS_CHMOD, f1_va, 0o600, 0, 0, 0, 0);
            let _ = dispatch_sc(SYS_CLOSE, wfd as u64, 0, 0, 0, 0, 0);
        }
        let _ = dispatch_sc(SYS_RENAME, f1_va, f2_va, 0, 0, 0, 0);
        let _ = dispatch_sc(SYS_UNLINK, f2_va, 0, 0, 0, 0, 0);

        unsafe {
            *(pollfd_va as *mut i32) = ifd as i32;
            *((pollfd_va + 4) as *mut u16) = POLLIN;
            *((pollfd_va + 6) as *mut u16) = 0;
        }
        let poll_ready = dispatch_sc(SYS_POLL, pollfd_va, 1, 0, 0, 0, 0);
        let ep_ready = if epfd >= 3 {
            dispatch_sc(SYS_EPOLL_WAIT, epfd as u64, epev_va + 16, 4, 0, 0, 0)
        } else {
            0
        };

        unsafe {
            write_bytes(ev_buf_va as *mut u8, 0, 512);
        }
        let nread = if ifd >= 3 {
            dispatch_sc(SYS_READ, ifd as u64, ev_buf_va, 512, 0, 0, 0)
        } else {
            -1
        };

        let mut agg_mask = 0u32;
        let mut from_cookie = 0u32;
        let mut to_cookie = 0u32;
        let mut saw_alpha = false;
        let mut saw_beta = false;
        let mut all_wd_match = nread >= 16;
        if nread >= 16 {
            let raw = unsafe { core::slice::from_raw_parts(ev_buf_va as *const u8, nread as usize) };
            let mut pos = 0usize;
            while pos + 16 <= raw.len() {
                let r_wd = i32::from_le_bytes([raw[pos], raw[pos + 1], raw[pos + 2], raw[pos + 3]]);
                let r_mask =
                    u32::from_le_bytes([raw[pos + 4], raw[pos + 5], raw[pos + 6], raw[pos + 7]]);
                let r_cookie =
                    u32::from_le_bytes([raw[pos + 8], raw[pos + 9], raw[pos + 10], raw[pos + 11]]);
                let r_len = u32::from_le_bytes([
                    raw[pos + 12],
                    raw[pos + 13],
                    raw[pos + 14],
                    raw[pos + 15],
                ]) as usize;
                if r_wd != wd as i32 || pos + 16 + r_len > raw.len() {
                    all_wd_match = false;
                    break;
                }
                agg_mask |= r_mask;
                if (r_mask & IN_MOVED_FROM) != 0 {
                    from_cookie = r_cookie;
                }
                if (r_mask & IN_MOVED_TO) != 0 {
                    to_cookie = r_cookie;
                }
                if r_len > 0 {
                    let nb = &raw[pos + 16..pos + 16 + r_len];
                    let nul = nb.iter().position(|&b| b == 0).unwrap_or(nb.len());
                    if &nb[..nul] == b"alpha.txt" {
                        saw_alpha = true;
                    }
                    if &nb[..nul] == b"beta.txt" {
                        saw_beta = true;
                    }
                }
                pos += 16 + r_len;
            }
        }

        let rm_rc = if ifd >= 3 && wd > 0 {
            dispatch_sc(SYS_INOTIFY_RM_WATCH, ifd as u64, wd as u64, 0, 0, 0, 0)
        } else {
            -1
        };
        if epfd >= 3 {
            let _ = dispatch_sc(SYS_CLOSE, epfd as u64, 0, 0, 0, 0, 0);
        }
        if ifd >= 3 {
            let _ = dispatch_sc(SYS_CLOSE, ifd as u64, 0, 0, 0, 0, 0);
        }
        let _ = dispatch_sc(SYS_RMDIR, dir_va, 0, 0, 0, 0, 0);

        let need_bits = IN_CREATE
            | IN_OPEN
            | IN_MODIFY
            | IN_ATTRIB
            | IN_CLOSE_WRITE
            | IN_MOVED_FROM
            | IN_MOVED_TO
            | IN_DELETE;
        mk == 0
            && wd >= 1
            && poll_ready == 1
            && ep_ready == 1
            && all_wd_match
            && (agg_mask & need_bits) == need_bits
            && from_cookie != 0
            && from_cookie == to_cookie
            && saw_alpha
            && saw_beta
            && rm_rc == 0
    };

    // ========================================================================
    // 3. memfd_create + F_ADD_SEALS / F_SEAL_WRITE + AF_UNIX SCM_RIGHTS FD pass
    // ========================================================================
    let scm_rights_memfd_ok = {
        let mname_va = SCRATCH_BASE + 0x2000;
        let mdata_va = SCRATCH_BASE + 0x2100;
        let mread_va = SCRATCH_BASE + 0x2200;
        let sv_va = SCRATCH_BASE + 0x2300;
        let iov_tx_va = SCRATCH_BASE + 0x2320;
        let iov_rx_va = SCRATCH_BASE + 0x2340;
        let tag_tx_va = SCRATCH_BASE + 0x2360;
        let tag_rx_va = SCRATCH_BASE + 0x2370;
        let cmsg_tx_va = SCRATCH_BASE + 0x2400;
        let cmsg_rx_va = SCRATCH_BASE + 0x2440;
        let msg_tx_va = SCRATCH_BASE + 0x2500;
        let msg_rx_va = SCRATCH_BASE + 0x2580;

        write_u_cstr(mname_va, b"wayland_shm_v80");
        let mfd = dispatch_sc(
            SYS_MEMFD_CREATE,
            mname_va,
            (MFD_CLOEXEC | MFD_ALLOW_SEALING) as u64,
            0,
            0,
            0,
            0,
        );
        let shm_bytes = b"WAYLAND_SCM_RIGHTS_SHARED_V80";
        unsafe {
            copy_nonoverlapping(shm_bytes.as_ptr(), mdata_va as *mut u8, shm_bytes.len());
            write_bytes(mread_va as *mut u8, 0, 64);
        }
        let wn = if mfd >= 3 {
            dispatch_sc(SYS_WRITE, mfd as u64, mdata_va, shm_bytes.len() as u64, 0, 0, 0)
        } else {
            -1
        };
        let want_seals = (F_SEAL_WRITE | F_SEAL_SHRINK | F_SEAL_GROW) as u64;
        let seal_rc = if mfd >= 3 {
            dispatch_sc(SYS_FCNTL, mfd as u64, F_ADD_SEALS, want_seals, 0, 0, 0)
        } else {
            -1
        };
        let got_seals = if mfd >= 3 {
            dispatch_sc(SYS_FCNTL, mfd as u64, F_GET_SEALS, 0, 0, 0, 0)
        } else {
            -1
        };
        let write_blocked = if mfd >= 3 {
            dispatch_sc(SYS_WRITE, mfd as u64, mdata_va, 4, 0, 0, 0) == EPERM
        } else {
            false
        };
        let trunc_blocked = if mfd >= 3 {
            dispatch_sc(SYS_FTRUNCATE, mfd as u64, 4, 0, 0, 0, 0) == EPERM
        } else {
            false
        };

        let sp_rc = dispatch_sc(SYS_SOCKETPAIR, AF_UNIX, 1, 0, sv_va, 0, 0);
        let u0 = unsafe { *(sv_va as *const i32) };
        let u1 = unsafe { *((sv_va + 4) as *const i32) };

        if mfd >= 3
            && wn == shm_bytes.len() as i64
            && seal_rc == 0
            && got_seals == want_seals as i64
            && write_blocked
            && trunc_blocked
            && sp_rc == 0
        {
            unsafe {
                *(tag_tx_va as *mut u8) = b'W';
                *(tag_rx_va as *mut u8) = 0;
                *(iov_tx_va as *mut u64) = tag_tx_va;
                *((iov_tx_va + 8) as *mut u64) = 1;
                *(iov_rx_va as *mut u64) = tag_rx_va;
                *((iov_rx_va + 8) as *mut u64) = 1;

                write_bytes(cmsg_tx_va as *mut u8, 0, 24);
                core::ptr::write_unaligned(
                    cmsg_tx_va as *mut LinuxCmsgHdr,
                    LinuxCmsgHdr {
                        cmsg_len: 20,
                        cmsg_level: SOL_SOCKET,
                        cmsg_type: SCM_RIGHTS,
                    },
                );
                core::ptr::write_unaligned((cmsg_tx_va + 16) as *mut i32, mfd as i32);

                core::ptr::write_unaligned(
                    msg_tx_va as *mut LinuxMsgHdr,
                    LinuxMsgHdr {
                        msg_name: 0,
                        msg_namelen: 0,
                        pad0: 0,
                        msg_iov: iov_tx_va,
                        msg_iovlen: 1,
                        msg_control: cmsg_tx_va,
                        msg_controllen: 24,
                        msg_flags: 0,
                        pad1: 0,
                    },
                );

                write_bytes(cmsg_rx_va as *mut u8, 0, 24);
                core::ptr::write_unaligned(
                    msg_rx_va as *mut LinuxMsgHdr,
                    LinuxMsgHdr {
                        msg_name: 0,
                        msg_namelen: 0,
                        pad0: 0,
                        msg_iov: iov_rx_va,
                        msg_iovlen: 1,
                        msg_control: cmsg_rx_va,
                        msg_controllen: 24,
                        msg_flags: 0,
                        pad1: 0,
                    },
                );
            }

            let sent = dispatch_sc(SYS_SENDMSG, u0 as u64, msg_tx_va, 0, 0, 0, 0);
            // Close original sender FD before recvmsg to prove in-flight kernel object reference!
            let _ = dispatch_sc(SYS_CLOSE, mfd as u64, 0, 0, 0, 0, 0);
            let recvd = dispatch_sc(SYS_RECVMSG, u1 as u64, msg_rx_va, 0, 0, 0, 0);

            let rx_hdr = unsafe { core::ptr::read_unaligned(msg_rx_va as *const LinuxMsgHdr) };
            let rx_cmsg = unsafe { core::ptr::read_unaligned(cmsg_rx_va as *const LinuxCmsgHdr) };
            let rx_fd = unsafe { core::ptr::read_unaligned((cmsg_rx_va + 16) as *const i32) };
            let rx_tag = unsafe { *(tag_rx_va as *const u8) };

            let mut transfer_ok = sent == 1
                && recvd == 1
                && rx_tag == b'W'
                && rx_hdr.msg_controllen >= 20
                && rx_cmsg.cmsg_level == SOL_SOCKET
                && rx_cmsg.cmsg_type == SCM_RIGHTS
                && rx_fd >= 3;
            if transfer_ok {
                let rx_seals = dispatch_sc(SYS_FCNTL, rx_fd as u64, F_GET_SEALS, 0, 0, 0, 0);
                let rx_w_err = dispatch_sc(SYS_WRITE, rx_fd as u64, mdata_va, 2, 0, 0, 0);
                let rx_rn = dispatch_sc(
                    SYS_READ,
                    rx_fd as u64,
                    mread_va,
                    shm_bytes.len() as u64,
                    0,
                    0,
                    0,
                );
                let got_slice = unsafe {
                    core::slice::from_raw_parts(mread_va as *const u8, shm_bytes.len())
                };
                transfer_ok = rx_seals == want_seals as i64
                    && rx_w_err == EPERM
                    && rx_rn == shm_bytes.len() as i64
                    && got_slice == shm_bytes;
                let _ = dispatch_sc(SYS_CLOSE, rx_fd as u64, 0, 0, 0, 0, 0);
            }
            let _ = dispatch_sc(SYS_CLOSE, u0 as u64, 0, 0, 0, 0, 0);
            let _ = dispatch_sc(SYS_CLOSE, u1 as u64, 0, 0, 0, 0, 0);
            transfer_ok
        } else {
            false
        }
    };

    // ========================================================================
    // 4. AF_NETLINK (NETLINK_ROUTE = 0) RTM_GETLINK & RTM_GETADDR framing
    // ========================================================================
    let netlink_rtm_ok = {
        let sa_va = SCRATCH_BASE + 0x3000;
        let req_va = SCRATCH_BASE + 0x3040;
        let resp_va = SCRATCH_BASE + 0x3100;
        let iov_va = SCRATCH_BASE + 0x3500;
        let msg_va = SCRATCH_BASE + 0x3540;
        let peer_sa_va = SCRATCH_BASE + 0x35C0;

        let nlfd = dispatch_sc(SYS_SOCKET, AF_NETLINK, 3, NETLINK_ROUTE as u64, 0, 0, 0);
        unsafe {
            write_bytes(sa_va as *mut u8, 0, 12);
            core::ptr::write_unaligned(sa_va as *mut u16, AF_NETLINK as u16);
        }
        let brc = if nlfd >= 3 {
            dispatch_sc(SYS_BIND, nlfd as u64, sa_va, 12, 0, 0, 0)
        } else {
            -1
        };

        // Check /proc/net/netlink includes the live open socket too
        let proc_nl_live = fs::procfs::read_virtual("/proc/net/netlink")
            .and_then(|b| alloc::string::String::from_utf8(b).ok())
            .is_some_and(|s| s.lines().count() >= 3);

        // Send RTM_GETLINK (18)
        unsafe {
            write_bytes(req_va as *mut u8, 0, 32);
            core::ptr::write_unaligned(req_va as *mut u32, 32); // nlmsg_len
            core::ptr::write_unaligned((req_va + 4) as *mut u16, RTM_GETLINK);
            core::ptr::write_unaligned((req_va + 6) as *mut u16, 0x0301); // NLM_F_REQUEST | NLM_F_DUMP
            core::ptr::write_unaligned((req_va + 8) as *mut u32, 101);
        }
        let s1 = if nlfd >= 3 {
            dispatch_sc(SYS_SENDTO, nlfd as u64, req_va, 32, 0, 0, 0)
        } else {
            -1
        };
        unsafe {
            write_bytes(resp_va as *mut u8, 0, 512);
            *(iov_va as *mut u64) = resp_va;
            *((iov_va + 8) as *mut u64) = 512;
            core::ptr::write_unaligned(
                msg_va as *mut LinuxMsgHdr,
                LinuxMsgHdr {
                    msg_name: peer_sa_va,
                    msg_namelen: 12,
                    pad0: 0,
                    msg_iov: iov_va,
                    msg_iovlen: 1,
                    msg_control: 0,
                    msg_controllen: 0,
                    msg_flags: 0,
                    pad1: 0,
                },
            );
        }
        let r1 = if nlfd >= 3 {
            dispatch_sc(SYS_RECVMSG, nlfd as u64, msg_va, 0, 0, 0, 0)
        } else {
            -1
        };

        let mut saw_lo_link = false;
        let mut saw_eth_link = false;
        let mut saw_eth_mac = false;
        let mut saw_link_done = false;
        if r1 >= 20 {
            let buf = unsafe { core::slice::from_raw_parts(resp_va as *const u8, r1 as usize) };
            let mut off = 0usize;
            while off + 16 <= buf.len() {
                let mlen = u32::from_le_bytes([buf[off], buf[off + 1], buf[off + 2], buf[off + 3]])
                    as usize;
                let mtype = u16::from_le_bytes([buf[off + 4], buf[off + 5]]);
                if mlen < 16 || off + mlen > buf.len() {
                    break;
                }
                if mtype == RTM_NEWLINK && mlen >= 32 {
                    let mut aoff = off + 32;
                    let mut ifname: &[u8] = &[];
                    let mut mac_len = 0usize;
                    while aoff + 4 <= off + mlen {
                        let alen =
                            u16::from_le_bytes([buf[aoff], buf[aoff + 1]]) as usize;
                        let atype = u16::from_le_bytes([buf[aoff + 2], buf[aoff + 3]]);
                        if alen < 4 || aoff + alen > off + mlen {
                            break;
                        }
                        let aval = &buf[aoff + 4..aoff + alen];
                        if atype == IFLA_IFNAME {
                            let nul = aval.iter().position(|&b| b == 0).unwrap_or(aval.len());
                            ifname = &aval[..nul];
                        } else if atype == IFLA_ADDRESS {
                            mac_len = aval.len();
                        }
                        aoff += nl_align4(alen);
                    }
                    if ifname == b"lo" {
                        saw_lo_link = true;
                    } else if ifname == b"eth0" {
                        saw_eth_link = true;
                        if mac_len == 6 {
                            saw_eth_mac = true;
                        }
                    }
                } else if mtype == NLMSG_DONE {
                    saw_link_done = true;
                }
                off += nl_align4(mlen);
            }
        }

        // Send RTM_GETADDR (22)
        unsafe {
            write_bytes(req_va as *mut u8, 0, 24);
            core::ptr::write_unaligned(req_va as *mut u32, 24);
            core::ptr::write_unaligned((req_va + 4) as *mut u16, RTM_GETADDR);
            core::ptr::write_unaligned((req_va + 6) as *mut u16, 0x0301);
            core::ptr::write_unaligned((req_va + 8) as *mut u32, 102);
        }
        let s2 = if nlfd >= 3 {
            dispatch_sc(SYS_SENDTO, nlfd as u64, req_va, 24, 0, 0, 0)
        } else {
            -1
        };
        unsafe {
            write_bytes(resp_va as *mut u8, 0, 512);
        }
        let r2 = if nlfd >= 3 {
            dispatch_sc(SYS_RECVMSG, nlfd as u64, msg_va, 0, 0, 0, 0)
        } else {
            -1
        };

        let mut saw_lo_addr = false;
        let mut saw_eth_addr = false;
        let mut saw_addr_done = false;
        if r2 >= 20 {
            let buf = unsafe { core::slice::from_raw_parts(resp_va as *const u8, r2 as usize) };
            let mut off = 0usize;
            while off + 16 <= buf.len() {
                let mlen = u32::from_le_bytes([buf[off], buf[off + 1], buf[off + 2], buf[off + 3]])
                    as usize;
                let mtype = u16::from_le_bytes([buf[off + 4], buf[off + 5]]);
                if mlen < 16 || off + mlen > buf.len() {
                    break;
                }
                if mtype == RTM_NEWADDR && mlen >= 24 {
                    let mut aoff = off + 24;
                    while aoff + 4 <= off + mlen {
                        let alen =
                            u16::from_le_bytes([buf[aoff], buf[aoff + 1]]) as usize;
                        let atype = u16::from_le_bytes([buf[aoff + 2], buf[aoff + 3]]);
                        if alen < 4 || aoff + alen > off + mlen {
                            break;
                        }
                        let aval = &buf[aoff + 4..aoff + alen];
                        if (atype == IFA_LOCAL || atype == IFA_ADDRESS) && aval.len() == 4 {
                            if aval == [127, 0, 0, 1] {
                                saw_lo_addr = true;
                            } else if aval != [0, 0, 0, 0] {
                                saw_eth_addr = true;
                            }
                        }
                        aoff += nl_align4(alen);
                    }
                } else if mtype == NLMSG_DONE {
                    saw_addr_done = true;
                }
                off += nl_align4(mlen);
            }
        }

        if nlfd >= 3 {
            let _ = dispatch_sc(SYS_CLOSE, nlfd as u64, 0, 0, 0, 0, 0);
        }
        brc == 0
            && proc_nl_live
            && s1 == 32
            && s2 == 24
            && saw_lo_link
            && saw_eth_link
            && saw_eth_mac
            && saw_link_done
            && saw_lo_addr
            && saw_eth_addr
            && saw_addr_done
    };

    // ========================================================================
    // 5. eventfd2 (290), signalfd4 (289), timerfd (283 / 286 / 287)
    // ========================================================================
    let event_timer_sigfd_ok = {
        let u64_va = SCRATCH_BASE + 0x4000;
        let mask_va = SCRATCH_BASE + 0x4020;
        let oldmask_va = SCRATCH_BASE + 0x4030;
        let sinfo_va = SCRATCH_BASE + 0x4100;
        let tspec_va = SCRATCH_BASE + 0x4200;
        let tcurr_va = SCRATCH_BASE + 0x4240;

        // 5a. eventfd2 with EFD_SEMAPHORE | EFD_NONBLOCK
        let efd = dispatch_sc(
            SYS_EVENTFD2,
            0,
            (EFD_SEMAPHORE | EFD_NONBLOCK) as u64,
            0,
            0,
            0,
            0,
        );
        unsafe {
            *(u64_va as *mut u64) = 2;
        }
        let ew = if efd >= 3 {
            dispatch_sc(SYS_WRITE, efd as u64, u64_va, 8, 0, 0, 0)
        } else {
            -1
        };
        let er1 = if efd >= 3 {
            dispatch_sc(SYS_READ, efd as u64, u64_va, 8, 0, 0, 0)
        } else {
            -1
        };
        let ev1 = unsafe { *(u64_va as *const u64) };
        let er2 = if efd >= 3 {
            dispatch_sc(SYS_READ, efd as u64, u64_va, 8, 0, 0, 0)
        } else {
            -1
        };
        let ev2 = unsafe { *(u64_va as *const u64) };
        let er3 = if efd >= 3 {
            dispatch_sc(SYS_READ, efd as u64, u64_va, 8, 0, 0, 0)
        } else {
            0
        };
        if efd >= 3 {
            let _ = dispatch_sc(SYS_CLOSE, efd as u64, 0, 0, 0, 0, 0);
        }
        let efd_ok = ew == 8 && er1 == 8 && ev1 == 1 && er2 == 8 && ev2 == 1 && er3 == EAGAIN;

        // 5b. signalfd4 (128-byte SignalfdSiginfo)
        let sigusr1_bit = 1u64 << (crate::user::signal::SIGUSR1 - 1);
        unsafe {
            *(mask_va as *mut u64) = sigusr1_bit;
            *(oldmask_va as *mut u64) = 0;
            write_bytes(sinfo_va as *mut u8, 0, 128);
        }
        let pm1 = dispatch_sc(
            SYS_RT_SIGPROCMASK,
            crate::user::signal::SIG_BLOCK,
            mask_va,
            oldmask_va,
            8,
            0,
            0,
        );
        let sfd = dispatch_sc(
            SYS_SIGNALFD4,
            (-1i32) as u64,
            mask_va,
            8,
            SFD_NONBLOCK as u64,
            0,
            0,
        );
        let krc = dispatch_sc(
            SYS_KILL,
            8080,
            crate::user::signal::SIGUSR1 as u64,
            0,
            0,
            0,
            0,
        );
        let sr = if sfd >= 3 {
            dispatch_sc(SYS_READ, sfd as u64, sinfo_va, 128, 0, 0, 0)
        } else {
            -1
        };
        let sinfo = unsafe { core::ptr::read_unaligned(sinfo_va as *const SignalfdSiginfo) };
        if sfd >= 3 {
            let _ = dispatch_sc(SYS_CLOSE, sfd as u64, 0, 0, 0, 0, 0);
        }
        let _ = dispatch_sc(
            SYS_RT_SIGPROCMASK,
            crate::user::signal::SIG_SETMASK,
            oldmask_va,
            0,
            8,
            0,
            0,
        );
        let sfd_ok = pm1 == 0
            && krc == 0
            && sr == 128
            && sinfo.ssi_signo == crate::user::signal::SIGUSR1
            && sinfo.ssi_pid == 8080;

        // 5c. timerfd_create / timerfd_settime / timerfd_gettime
        let tfd = dispatch_sc(SYS_TIMERFD_CREATE, 1, TFD_NONBLOCK as u64, 0, 0, 0, 0);
        unsafe {
            core::ptr::write_unaligned(
                tspec_va as *mut LinuxItimerspec,
                LinuxItimerspec {
                    it_interval: LinuxTimespec { tv_sec: 0, tv_nsec: 0 },
                    it_value: LinuxTimespec { tv_sec: 5, tv_nsec: 0 },
                },
            );
            write_bytes(tcurr_va as *mut u8, 0, 32);
        }
        let ts1 = if tfd >= 3 {
            dispatch_sc(SYS_TIMERFD_SETTIME, tfd as u64, 0, tspec_va, 0, 0, 0)
        } else {
            -1
        };
        let tg1 = if tfd >= 3 {
            dispatch_sc(SYS_TIMERFD_GETTIME, tfd as u64, tcurr_va, 0, 0, 0, 0)
        } else {
            -1
        };
        let curr_long = unsafe { core::ptr::read_unaligned(tcurr_va as *const LinuxItimerspec) };
        let tr_early = if tfd >= 3 {
            dispatch_sc(SYS_READ, tfd as u64, u64_va, 8, 0, 0, 0)
        } else {
            0
        };

        // Re-arm a 100 ns timer and harvest expiration count
        unsafe {
            core::ptr::write_unaligned(
                tspec_va as *mut LinuxItimerspec,
                LinuxItimerspec {
                    it_interval: LinuxTimespec { tv_sec: 0, tv_nsec: 0 },
                    it_value: LinuxTimespec { tv_sec: 0, tv_nsec: 100 },
                },
            );
            *(u64_va as *mut u64) = 0;
        }
        let ts2 = if tfd >= 3 {
            dispatch_sc(SYS_TIMERFD_SETTIME, tfd as u64, 0, tspec_va, tcurr_va, 0, 0)
        } else {
            -1
        };
        for _ in 0..4096 {
            core::hint::spin_loop();
        }
        let tr_done = if tfd >= 3 {
            dispatch_sc(SYS_READ, tfd as u64, u64_va, 8, 0, 0, 0)
        } else {
            -1
        };
        let t_exp = unsafe { *(u64_va as *const u64) };
        if tfd >= 3 {
            let _ = dispatch_sc(SYS_CLOSE, tfd as u64, 0, 0, 0, 0, 0);
        }
        let tfd_ok = ts1 == 0
            && tg1 == 0
            && curr_long.it_value.tv_sec >= 4
            && tr_early == EAGAIN
            && ts2 == 0
            && tr_done == 8
            && t_exp >= 1;

        efd_ok && sfd_ok && tfd_ok
    };

    let _ = rt.finish_and_take_stdout();
    drop(guard);
    drop(rt);
    drop(user_space);

    let all_ok = proc_syscall_ok
        && io_uring_ok
        && inotify_ok
        && scm_rights_memfd_ok
        && netlink_rtm_ok
        && event_timer_sigfd_ok;
    if all_ok {
        serial_println!(
            "[wmos] linux_abi_v80 selftest ok io_uring=ok inotify=ok scm_rights_memfd=ok netlink_rtm=ok event_timer_sigfd=ok"
        );
    } else {
        serial_println!(
            "[wmos] linux_abi_v80 selftest fail proc={} io_uring={} inotify={} scm_rights_memfd={} netlink_rtm={} event_timer_sigfd={}",
            proc_syscall_ok,
            io_uring_ok,
            inotify_ok,
            scm_rights_memfd_ok,
            netlink_rtm_ok,
            event_timer_sigfd_ok
        );
    }
    all_ok
}


/// Runs the WMOS `v92.0.0` GNU GCC Ring-3 Linux/POSIX ABI self-test verifying:
/// unique FNV-1a `st_ino` hashing & `O_EXCL`, per-process `cwd` + `dirfd` path resolution,
/// shared `Arc<PipeLock>` `O_CLOEXEC` EOF & `dup2`/`dup3` `stdio_redir`, `umask`,
/// `/proc/self/exe` `readlink`/`readlinkat`, `statfs`, `getrusage`, `times`, and `prlimit64`.
#[allow(dead_code)]
pub fn posix_execve_gcc_abi_v87_selftest() -> bool {
    let Ok(mut user_space) = UserAddressSpace::create_user_space() else {
        return false;
    };
    const SCRATCH_BASE: u64 = 0x0000_0000_1100_0000;
    for p in 0..4u64 {
        if user_space
            .ensure_user_page(SCRATCH_BASE + p * PAGE_SIZE, true)
            .is_err()
        {
            return false;
        }
    }

    let cur_user = auth::current_user();
    let mut rt = Box::new(UserRuntime::new_for_process(
        8787,
        1,
        cur_user.uid,
        cur_user.gid,
        &mut user_space as *mut UserAddressSpace,
        0x0000_0000_1300_0000,
        &[],
        false,
    ));
    rt.exe_path = String::from("/opt/gcc/bin/gcc");

    let rflags: u64;
    unsafe {
        asm!("pushfq", "pop {}", out(reg) rflags, options(nomem, preserves_flags));
    }
    let saved_if = (rflags & 0x200) != 0;
    cpu::cli();
    let caller_cr3 = vmm::kernel_cr3();
    let guard = unsafe {
        let g = SelftestCr3Guard {
            caller_cr3,
            prev_runtime_ptr: USER_RUNTIME_PTR.load(Ordering::Acquire),
            prev_policy: *ACTIVE_POLICY.0.get(),
            prev_syscall_count: SYSCALL_COUNT.load(Ordering::Acquire),
            saved_if,
        };
        *ACTIVE_POLICY.0.get() = SandboxPolicy::default_unrestricted();
        SYSCALL_COUNT.store(0, Ordering::Release);
        vmm::write_cr3(user_space.pml4_phys());
        USER_RUNTIME_PTR.store(&mut *rt as *mut UserRuntime as usize, Ordering::Release);
        g
    };

    let dir_va = SCRATCH_BASE;
    let fa_va = SCRATCH_BASE + 0x100;
    let fb_va = SCRATCH_BASE + 0x200;
    let rel_a_va = SCRATCH_BASE + 0x300;
    let rel_b_va = SCRATCH_BASE + 0x340;
    let dot_va = SCRATCH_BASE + 0x380;
    let root_va = SCRATCH_BASE + 0x3A0;
    let stat_a_va = SCRATCH_BASE + 0x400;
    let stat_b_va = SCRATCH_BASE + 0x500;
    let buf_va = SCRATCH_BASE + 0x600;
    let pipe_va = SCRATCH_BASE + 0x800;
    let proc_exe_va = SCRATCH_BASE + 0x840;
    let missing_va = SCRATCH_BASE + 0x880;
    let statfs_va = SCRATCH_BASE + 0x900;
    let rusage_va = SCRATCH_BASE + 0xA00;
    let tms_va = SCRATCH_BASE + 0xB00;
    let rlim_va = SCRATCH_BASE + 0xB40;

    let _ = fs::remove_tree("tmp_v87_gcc_abi");
    write_u_cstr(dir_va, b"/tmp_v87_gcc_abi");
    write_u_cstr(fa_va, b"/tmp_v87_gcc_abi/hdr_a.h");
    write_u_cstr(fb_va, b"/tmp_v87_gcc_abi/hdr_b.h");
    write_u_cstr(rel_a_va, b"hdr_a.h");
    write_u_cstr(rel_b_va, b"hdr_b.h");
    write_u_cstr(dot_va, b".");
    write_u_cstr(root_va, b"/");
    write_u_cstr(proc_exe_va, b"/proc/self/exe");
    write_u_cstr(missing_va, b"/tmp_v87_gcc_abi/does_not_exist");

    // 1. Unique st_ino hashing + O_CREAT | O_EXCL -> EEXIST
    let mk_rc = dispatch_sc(SYS_MKDIR, dir_va, 0o755, 0, 0, 0, 0);
    let fd_a = dispatch_sc(
        SYS_OPEN,
        fa_va,
        O_CREAT | O_EXCL | O_RDWR | O_CLOEXEC,
        0o644,
        0,
        0,
        0,
    );
    let clo_a = if fd_a >= 3 {
        dispatch_sc(SYS_FCNTL, fd_a as u64, F_GETFD, 0, 0, 0, 0)
    } else {
        -1
    };
    if fd_a >= 3 {
        write_u_cstr(buf_va, b"#define HDR_A 1\n");
        let _ = dispatch_sc(SYS_WRITE, fd_a as u64, buf_va, 16, 0, 0, 0);
        let _ = dispatch_sc(SYS_CLOSE, fd_a as u64, 0, 0, 0, 0, 0);
    }
    let excl_rc = dispatch_sc(SYS_OPEN, fa_va, O_CREAT | O_EXCL | O_RDWR, 0o644, 0, 0, 0);

    let fd_b = dispatch_sc(SYS_OPEN, fb_va, O_CREAT | O_EXCL | O_RDWR, 0o644, 0, 0, 0);
    if fd_b >= 3 {
        write_u_cstr(buf_va, b"#define HDR_B 2\n");
        let _ = dispatch_sc(SYS_WRITE, fd_b as u64, buf_va, 16, 0, 0, 0);
        let _ = dispatch_sc(SYS_CLOSE, fd_b as u64, 0, 0, 0, 0, 0);
    }

    let st_a_rc = dispatch_sc(SYS_STAT, fa_va, stat_a_va, 0, 0, 0, 0);
    let st_b_rc = dispatch_sc(SYS_STAT, fb_va, stat_b_va, 0, 0, 0, 0);
    let ino_a = unsafe { *((stat_a_va + 8) as *const u64) };
    let ino_b = unsafe { *((stat_b_va + 8) as *const u64) };
    let st_a2_rc = dispatch_sc(SYS_STAT, fa_va, stat_b_va, 0, 0, 0, 0);
    let ino_a2 = unsafe { *((stat_b_va + 8) as *const u64) };
    let st_ino_ok = mk_rc == 0
        && fd_a >= 3
        && clo_a == 1
        && excl_rc == EEXIST
        && fd_b >= 3
        && st_a_rc == 0
        && st_b_rc == 0
        && st_a2_rc == 0
        && ino_a != 0
        && ino_b != 0
        && ino_a != ino_b
        && ino_a == ino_a2;

    // 2. Per-process cwd + chdir/fchdir/getcwd + dirfd relative openat
    let cwd1 = dispatch_sc(SYS_GETCWD, buf_va, 128, 0, 0, 0, 0);
    let cwd1_ok = cwd1 == 2 && unsafe { core::slice::from_raw_parts(buf_va as *const u8, 2) } == b"/\0";
    let ch1 = dispatch_sc(SYS_CHDIR, dir_va, 0, 0, 0, 0, 0);
    let cwd2 = dispatch_sc(SYS_GETCWD, buf_va, 128, 0, 0, 0, 0);
    let cwd2_ok = cwd2 == 17
        && unsafe { core::slice::from_raw_parts(buf_va as *const u8, 17) } == b"/tmp_v87_gcc_abi\0";
    let rel_fd = dispatch_sc(SYS_OPEN, rel_a_va, 0, 0, 0, 0, 0);
    let rel_n = if rel_fd >= 3 {
        let n = dispatch_sc(SYS_READ, rel_fd as u64, buf_va, 32, 0, 0, 0);
        let _ = dispatch_sc(SYS_CLOSE, rel_fd as u64, 0, 0, 0, 0, 0);
        n
    } else {
        -1
    };
    let rel_read_ok = rel_n == 16
        && unsafe { core::slice::from_raw_parts(buf_va as *const u8, 16) } == b"#define HDR_A 1\n";

    let dir_fd = dispatch_sc(SYS_OPEN, dot_va, O_DIRECTORY, 0, 0, 0, 0);
    let ch_root = dispatch_sc(SYS_CHDIR, root_va, 0, 0, 0, 0, 0);
    let at_fd = if dir_fd >= 3 {
        dispatch_sc(SYS_OPENAT, dir_fd as u64, rel_b_va, 0, 0, 0, 0)
    } else {
        -1
    };
    let at_n = if at_fd >= 3 {
        let n = dispatch_sc(SYS_READ, at_fd as u64, buf_va, 32, 0, 0, 0);
        let _ = dispatch_sc(SYS_CLOSE, at_fd as u64, 0, 0, 0, 0, 0);
        n
    } else {
        -1
    };
    let fch_rc = if dir_fd >= 3 {
        dispatch_sc(SYS_FCHDIR, dir_fd as u64, 0, 0, 0, 0, 0)
    } else {
        -1
    };
    let cwd3 = dispatch_sc(SYS_GETCWD, buf_va, 128, 0, 0, 0, 0);
    let cwd3_ok = cwd3 == 17
        && unsafe { core::slice::from_raw_parts(buf_va as *const u8, 17) } == b"/tmp_v87_gcc_abi\0";
    if dir_fd >= 3 {
        let _ = dispatch_sc(SYS_CLOSE, dir_fd as u64, 0, 0, 0, 0, 0);
    }
    let _ = dispatch_sc(SYS_CHDIR, root_va, 0, 0, 0, 0, 0);
    let cwd_ok = cwd1_ok && ch1 == 0 && cwd2_ok && rel_read_ok && ch_root == 0 && at_n == 16 && fch_rc == 0 && cwd3_ok;

    // 3. Shared Arc<PipeLock> + O_CLOEXEC + dup2/dup3 stdio_redir + EOF on last writer close
    let pipe_rc = dispatch_sc(SYS_PIPE2, pipe_va, O_CLOEXEC, 0, 0, 0, 0);
    let p_r = unsafe { *(pipe_va as *const i32) };
    let p_w = unsafe { *((pipe_va + 4) as *const i32) };
    let p_r_clo = if pipe_rc == 0 {
        dispatch_sc(SYS_FCNTL, p_r as u64, F_GETFD, 0, 0, 0, 0)
    } else {
        -1
    };
    let p_w_clo = if pipe_rc == 0 {
        dispatch_sc(SYS_FCNTL, p_w as u64, F_GETFD, 0, 0, 0, 0)
    } else {
        -1
    };
    // Simulate vfork child inheriting shared Arc<PipeLock> write end
    let sim_child_w = if pipe_rc == 0 {
        get_open_file(&rt, p_w as u64).and_then(clone_fd_for_fork)
    } else {
        None
    };
    // Redirect stdout (fd 1) -> p_w via dup2, write through fd 1, then close fd 1
    let d2_rc = if pipe_rc == 0 {
        dispatch_sc(SYS_DUP2, p_w as u64, 1, 0, 0, 0, 0)
    } else {
        -1
    };
    let payload = b"GCC_V87_PIPE";
    write_u_cstr(buf_va, payload);
    let w1_n = if d2_rc == 1 {
        dispatch_sc(SYS_WRITE, 1, buf_va, payload.len() as u64, 0, 0, 0)
    } else {
        -1
    };
    let _ = dispatch_sc(SYS_CLOSE, 1, 0, 0, 0, 0, 0);
    // Test dup3 validation & O_CLOEXEC propagation
    let dup3_same = if pipe_rc == 0 {
        dispatch_sc(SYS_DUP3, p_r as u64, p_r as u64, 0, 0, 0, 0)
    } else {
        0
    };
    let dup3_fd = if pipe_rc == 0 {
        dispatch_sc(SYS_DUP3, p_r as u64, 20, O_CLOEXEC, 0, 0, 0)
    } else {
        -1
    };
    let dup3_clo = if dup3_fd == 20 {
        dispatch_sc(SYS_FCNTL, 20, F_GETFD, 0, 0, 0, 0)
    } else {
        -1
    };
    if dup3_fd == 20 {
        let _ = dispatch_sc(SYS_CLOSE, 20, 0, 0, 0, 0, 0);
    }
    // Close simulated child O_CLOEXEC write end (as execve does), then parent write end -> EOF!
    if let Some(child_w) = sim_child_w {
        release_open_file(&mut rt, child_w);
    }
    // While parent p_w is still open, read payload succeeds, then empty read returns EAGAIN
    let pr1 = if pipe_rc == 0 {
        dispatch_sc(SYS_READ, p_r as u64, buf_va + 64, 32, 0, 0, 0)
    } else {
        -1
    };
    let pipe_data_ok = pr1 == payload.len() as i64
        && unsafe { core::slice::from_raw_parts((buf_va + 64) as *const u8, payload.len()) } == payload;
    let pr_before_close = if pipe_rc == 0 {
        dispatch_sc(SYS_READ, p_r as u64, buf_va + 64, 32, 0, 0, 0)
    } else {
        0
    };
    if pipe_rc == 0 {
        let _ = dispatch_sc(SYS_CLOSE, p_w as u64, 0, 0, 0, 0, 0);
    }
    let pr_eof = if pipe_rc == 0 {
        dispatch_sc(SYS_READ, p_r as u64, buf_va + 64, 32, 0, 0, 0)
    } else {
        -1
    };
    if pipe_rc == 0 {
        let _ = dispatch_sc(SYS_CLOSE, p_r as u64, 0, 0, 0, 0, 0);
    }
    let arc_pipe_cloexec_ok = pipe_rc == 0
        && p_r_clo == 1
        && p_w_clo == 1
        && d2_rc == 1
        && w1_n == payload.len() as i64
        && dup3_same == EINVAL
        && dup3_fd == 20
        && dup3_clo == 1
        && pipe_data_ok
        && pr_before_close == EAGAIN
        && pr_eof == 0;

    // 4. umask round-trip
    let um1 = dispatch_sc(SYS_UMASK, 0o077, 0, 0, 0, 0, 0);
    let um2 = dispatch_sc(SYS_UMASK, 0o022, 0, 0, 0, 0, 0);
    let umask_ok = um1 == 0o022 && um2 == 0o077;

    // 5. /proc/self/exe readlink/readlinkat + statfs + getrusage + times + prlimit64
    let rl1 = dispatch_sc(SYS_READLINK, proc_exe_va, buf_va, 128, 0, 0, 0);
    let rl1_ok = rl1 == 16
        && unsafe { core::slice::from_raw_parts(buf_va as *const u8, 16) } == b"/opt/gcc/bin/gcc";
    let rl2 = dispatch_sc(
        SYS_READLINKAT,
        (AT_FDCWD as i64) as u64,
        proc_exe_va,
        buf_va + 64,
        128,
        0,
        0,
    );
    let rl2_ok = rl2 == 16
        && unsafe { core::slice::from_raw_parts((buf_va + 64) as *const u8, 16) } == b"/opt/gcc/bin/gcc";
    let rl_reg = dispatch_sc(SYS_READLINK, fa_va, buf_va, 128, 0, 0, 0);
    let rl_miss = dispatch_sc(SYS_READLINK, missing_va, buf_va, 128, 0, 0, 0);

    let sfs_rc = dispatch_sc(SYS_STATFS, root_va, statfs_va, 0, 0, 0, 0);
    let sfs_type = unsafe { *(statfs_va as *const i64) };
    let sfs_bsize = unsafe { *((statfs_va + 8) as *const i64) };
    let sfs_namelen = unsafe { *((statfs_va + 64) as *const i64) };
    let ru_rc = dispatch_sc(SYS_GETRUSAGE, 0, rusage_va, 0, 0, 0, 0);
    let tms_rc = dispatch_sc(SYS_TIMES, tms_va, 0, 0, 0, 0, 0);
    let prl_rc = dispatch_sc(SYS_PRLIMIT64, 0, 7, 0, rlim_va, 0, 0);
    let nofile_cur = unsafe { *(rlim_va as *const u64) };

    let proc_self_exe_ok = rl1_ok
        && rl2_ok
        && rl_reg == EINVAL
        && rl_miss == ENOENT
        && sfs_rc == 0
        && sfs_type == 0x4d44
        && sfs_bsize == 4096
        && sfs_namelen == 255
        && ru_rc == 0
        && tms_rc >= 0
        && prl_rc == 0
        && nofile_cur == MAX_OPEN_FDS as u64;

    let _ = fs::remove_tree("tmp_v87_gcc_abi");
    let _ = rt.finish_and_take_stdout();
    drop(guard);
    drop(rt);
    drop(user_space);

    let all_ok = st_ino_ok && cwd_ok && arc_pipe_cloexec_ok && umask_ok && proc_self_exe_ok;
    if all_ok {
        serial_println!(
            "[wmos] posix_execve_gcc_abi_v87 selftest ok st_ino=ok cwd=ok arc_pipe_cloexec=ok umask=ok proc_self_exe=ok"
        );
    } else {
        serial_println!(
            "[wmos] posix_execve_gcc_abi_v87 selftest fail st_ino={} cwd={} arc_pipe_cloexec={} umask={} proc_self_exe={}",
            st_ino_ok,
            cwd_ok,
            arc_pipe_cloexec_ok,
            umask_ok,
            proc_self_exe_ok
        );
    }
    all_ok
}


// ============================================================================
// Wave 5 (v92.0.0) Ring-3 POSIX Threads & Futex Cooperative Context Self-Test
// ============================================================================

#[allow(dead_code)]
fn dispatch_with_regs(
    regs: &mut SyscallRegs,
    num: u64,
    a1: u64,
    a2: u64,
    a3: u64,
    a4: u64,
    a5: u64,
    a6: u64,
) -> i64 {
    regs.rax = num;
    regs.rdi = a1;
    regs.rsi = a2;
    regs.rdx = a3;
    regs.r10 = a4;
    regs.r8 = a5;
    regs.r9 = a6;
    syscall_dispatch(regs)
}

#[allow(dead_code)]
struct ThreadSelftestCpuGuard {
    prev_fs_base: u64,
    saved_fx: Box<crate::arch::cpu::Ring3FxSaveArea>,
}

impl Drop for ThreadSelftestCpuGuard {
    fn drop(&mut self) {
        unsafe {
            wrmsr(IA32_FS_BASE, self.prev_fs_base);
        }
        cpu::fxrstor64_from(&self.saved_fx);
    }
}

/// Deterministic kernel boot self-test verifying Ring-3 POSIX threads (`CLONE_THREAD`),
/// per-thread `SyscallRegs`/`FS_BASE`/`FXSAVE` round-robin switching, `FUTEX_WAIT`/`WAKE`/
/// `CMP_REQUEUE` state transitions, `CLONE_CHILD_CLEARTID` exit wakeup, and `Exited` slot
/// reclamation across `> MAX_PROCESS_THREADS` thread lifecycles.
#[allow(dead_code)]
pub fn posix_pthreads_futex_v89_selftest() -> bool {
    use crate::user::futex::{
        FUTEX_CLOCK_REALTIME, FUTEX_CMP_REQUEUE, FUTEX_PRIVATE_FLAG, FUTEX_WAIT,
        FUTEX_WAIT_BITSET, FUTEX_WAKE, FUTEX_WAKE_BITSET,
    };

    let Ok(mut user_space) = UserAddressSpace::create_user_space() else {
        return false;
    };
    const SCRATCH_BASE: u64 = 0x0000_0000_1000_0000;
    for p in 0..6u64 {
        if user_space
            .ensure_user_page(SCRATCH_BASE + p * PAGE_SIZE, true)
            .is_err()
        {
            return false;
        }
    }

    const MAIN_CTID: u64 = SCRATCH_BASE + 0x080;
    const T1_TID: u64 = SCRATCH_BASE + 0x084;
    const T2_TID: u64 = SCRATCH_BASE + 0x088;
    const T3_TID: u64 = SCRATCH_BASE + 0x08C;
    const TLS_0: u64 = SCRATCH_BASE + 0x100;
    const TLS_1: u64 = SCRATCH_BASE + 0x200;
    const TLS_2: u64 = SCRATCH_BASE + 0x300;
    const TLS_3: u64 = SCRATCH_BASE + 0x400;
    const FUTEX_A: u64 = SCRATCH_BASE + 0x500;
    const FUTEX_B: u64 = SCRATCH_BASE + 0x504;
    const TIMESPEC_VA: u64 = SCRATCH_BASE + 0x520;
    const ROBUST_HEAD_VA: u64 = SCRATCH_BASE + 0x540;
    const ROBUST_LEN_VA: u64 = SCRATCH_BASE + 0x548;
    const CYCLE_TID_VA: u64 = SCRATCH_BASE + 0x560;
    const STACK_0: u64 = SCRATCH_BASE + 0x0F00;
    const STACK_1: u64 = SCRATCH_BASE + 0x1F00;
    const STACK_2: u64 = SCRATCH_BASE + 0x2F00;
    const STACK_3: u64 = SCRATCH_BASE + 0x3F00;
    const CYCLE_STACK: u64 = SCRATCH_BASE + 0x4F00;
    const CYCLE_TLS: u64 = SCRATCH_BASE + 0x5100;

    let cur_user = auth::current_user();
    let mut rt = Box::new(UserRuntime::new_for_process(
        8900,
        1,
        cur_user.uid,
        cur_user.gid,
        &mut user_space as *mut UserAddressSpace,
        0x0000_0000_1200_0000,
        &[],
        false,
    ));

    let rflags: u64;
    unsafe {
        asm!("pushfq", "pop {}", out(reg) rflags, options(nomem, preserves_flags));
    }
    let saved_if = (rflags & 0x200) != 0;
    cpu::cli();
    let caller_cr3 = vmm::kernel_cr3();

    let mut saved_fx = Box::new(crate::arch::cpu::Ring3FxSaveArea::default_user_state());
    cpu::fxsave64_to(&mut saved_fx);
    let prev_fs_base = unsafe { rdmsr(IA32_FS_BASE) };

    let cr3_guard = unsafe {
        let g = SelftestCr3Guard {
            caller_cr3,
            prev_runtime_ptr: USER_RUNTIME_PTR.load(Ordering::Acquire),
            prev_policy: *ACTIVE_POLICY.0.get(),
            prev_syscall_count: SYSCALL_COUNT.load(Ordering::Acquire),
            saved_if,
        };
        *ACTIVE_POLICY.0.get() = SandboxPolicy::default_unrestricted();
        SYSCALL_COUNT.store(0, Ordering::Release);
        vmm::write_cr3(user_space.pml4_phys());
        USER_RUNTIME_PTR.store(&mut *rt as *mut UserRuntime as usize, Ordering::Release);
        g
    };
    let cpu_guard = ThreadSelftestCpuGuard {
        prev_fs_base,
        saved_fx,
    };

    let mut regs = SyscallRegs::zeroed();
    regs.rcx = 0x0040_1000;
    regs.user_rsp = STACK_0;
    regs.rbx = 0xAAAA_0000;
    regs.r12 = 0x1000;

    // 1. Multi-thread CLONE_THREAD creation + ARCH_SET_FS + SET_TID_ADDRESS + distinct TLS/stacks
    let fs0_rc = dispatch_with_regs(&mut regs, SYS_ARCH_PRCTL, ARCH_SET_FS, TLS_0, 0, 0, 0, 0);
    let stid_rc = dispatch_with_regs(&mut regs, SYS_SET_TID_ADDRESS, MAIN_CTID, 0, 0, 0, 0, 0);
    let bad_vm_rc = dispatch_with_regs(&mut regs, SYS_CLONE, CLONE_THREAD, STACK_1, 0, 0, 0, 0);
    let bad_sp_rc = dispatch_with_regs(
        &mut regs,
        SYS_CLONE,
        CLONE_VM | CLONE_THREAD,
        0,
        0,
        0,
        0,
        0,
    );

    let thread_flags = CLONE_VM
        | CLONE_THREAD
        | CLONE_SETTLS
        | CLONE_PARENT_SETTID
        | CLONE_CHILD_SETTID
        | CLONE_CHILD_CLEARTID;
    let tid1 = dispatch_with_regs(
        &mut regs,
        SYS_CLONE,
        thread_flags,
        STACK_1,
        T1_TID,
        T1_TID,
        TLS_1,
        0x0040_A001,
    );
    let tid2 = dispatch_with_regs(
        &mut regs,
        SYS_CLONE,
        thread_flags,
        STACK_2,
        T2_TID,
        T2_TID,
        TLS_2,
        0x0040_A002,
    );
    let tid3 = dispatch_with_regs(
        &mut regs,
        SYS_CLONE,
        thread_flags,
        STACK_3,
        T3_TID,
        T3_TID,
        TLS_3,
        0x0040_A003,
    );

    let clone_thread_ok = fs0_rc == 0
        && stid_rc == 8900
        && bad_vm_rc == EINVAL
        && bad_sp_rc == EINVAL
        && tid1 == 8901
        && tid2 == 8902
        && tid3 == 8903
        && unsafe { *(T1_TID as *const i32) } == 8901
        && unsafe { *(T2_TID as *const i32) } == 8902
        && unsafe { *(T3_TID as *const i32) } == 8903
        && rt.threads.len() == 4
        && rt.active_tid == 8900
        && rt.threads[0].fs_base == TLS_0
        && rt.threads[0].clear_child_tid == MAIN_CTID
        && rt.threads[1].state == UserThreadState::Runnable
        && rt.threads[1].regs.rax == 0
        && rt.threads[1].regs.user_rsp == STACK_1
        && rt.threads[1].regs.r9 == 0x0040_A001
        && rt.threads[1].fs_base == TLS_1
        && rt.threads[1].clear_child_tid == T1_TID
        && rt.threads[2].regs.rax == 0
        && rt.threads[2].regs.user_rsp == STACK_2
        && rt.threads[2].regs.r9 == 0x0040_A002
        && rt.threads[2].fs_base == TLS_2
        && rt.threads[2].clear_child_tid == T2_TID
        && rt.threads[3].regs.rax == 0
        && rt.threads[3].regs.user_rsp == STACK_3
        && rt.threads[3].regs.r9 == 0x0040_A003
        && rt.threads[3].fs_base == TLS_3
        && rt.threads[3].clear_child_tid == T3_TID;

    // 2. Round-robin runnable selection & SyscallRegs + FS_BASE swap preservation across 4 threads
    unsafe {
        *(TIMESPEC_VA as *mut i64) = 0;
        *((TIMESPEC_VA + 8) as *mut i64) = 1000;
    }
    regs.rbx = 0xAAAA_0000;
    regs.r12 = 0x1000;
    regs.user_rsp = STACK_0;

    let y0 = dispatch_with_regs(&mut regs, SYS_SCHED_YIELD, 0, 0, 0, 0, 0, 0);
    let t1_ok = y0 == 0
        && rt.active_tid == 8901
        && rt.in_thread
        && regs.user_rsp == STACK_1
        && regs.r9 == 0x0040_A001
        && unsafe { rdmsr(IA32_FS_BASE) } == TLS_1
        && dispatch_with_regs(&mut regs, SYS_GETPID, 0, 0, 0, 0, 0, 0) == 8900
        && dispatch_with_regs(&mut regs, SYS_GETTID, 0, 0, 0, 0, 0, 0) == 8901;
    regs.rbx = 0xBBBB_1111;
    regs.r13 = 0x2222;

    let y1 = dispatch_with_regs(&mut regs, SYS_SCHED_YIELD, 0, 0, 0, 0, 0, 0);
    let t2_ok = y1 == 0
        && rt.active_tid == 8902
        && regs.user_rsp == STACK_2
        && regs.r9 == 0x0040_A002
        && unsafe { rdmsr(IA32_FS_BASE) } == TLS_2;
    regs.rbx = 0xCCCC_2222;
    regs.r14 = 0x3333;

    let y2 = dispatch_with_regs(&mut regs, SYS_NANOSLEEP, TIMESPEC_VA, 0, 0, 0, 0, 0);
    let t3_ok = y2 == 0
        && rt.active_tid == 8903
        && regs.user_rsp == STACK_3
        && regs.r9 == 0x0040_A003
        && unsafe { rdmsr(IA32_FS_BASE) } == TLS_3;
    regs.rbx = 0xDDDD_3333;
    regs.r15 = 0x4444;

    let y3 = dispatch_with_regs(&mut regs, SYS_SCHED_YIELD, 0, 0, 0, 0, 0, 0);
    let back_t0_ok = y3 == 0
        && rt.active_tid == 8900
        && !rt.in_thread
        && regs.user_rsp == STACK_0
        && regs.rbx == 0xAAAA_0000
        && regs.r12 == 0x1000
        && unsafe { rdmsr(IA32_FS_BASE) } == TLS_0;

    // Cooperative fairness budget check: 8th SYS_GETTID on T0 yields to T1 with T0's rax=8900 saved
    let mut coop_pre_ok = true;
    for _ in 0..(THREAD_COOP_YIELD_BUDGET - 1) {
        if dispatch_with_regs(&mut regs, SYS_GETTID, 0, 0, 0, 0, 0, 0) != 8900
            || rt.active_tid != 8900
        {
            coop_pre_ok = false;
        }
    }
    let coop_sw = dispatch_with_regs(&mut regs, SYS_GETTID, 0, 0, 0, 0, 0, 0);
    let coop_t1_ok = coop_pre_ok
        && coop_sw == 0
        && rt.active_tid == 8901
        && regs.rbx == 0xBBBB_1111
        && regs.r13 == 0x2222
        && rt.threads[0].regs.rax == 8900;
    let cy1 = dispatch_with_regs(&mut regs, SYS_SCHED_YIELD, 0, 0, 0, 0, 0, 0);
    let coop_t2_ok = cy1 == 0 && rt.active_tid == 8902 && regs.rbx == 0xCCCC_2222 && regs.r14 == 0x3333;
    let cy2 = dispatch_with_regs(&mut regs, SYS_SCHED_YIELD, 0, 0, 0, 0, 0, 0);
    let coop_t3_ok = cy2 == 0 && rt.active_tid == 8903 && regs.rbx == 0xDDDD_3333 && regs.r15 == 0x4444;
    let cy3 = dispatch_with_regs(&mut regs, SYS_SCHED_YIELD, 0, 0, 0, 0, 0, 0);
    let coop_back_ok = cy3 == 8900 && rt.active_tid == 8900 && regs.rbx == 0xAAAA_0000;

    let rr_regs_ok =
        t1_ok && t2_ok && t3_ok && back_t0_ok && coop_t1_ok && coop_t2_ok && coop_t3_ok && coop_back_ok;

    // 3. BlockedFutex(uaddr) wait / wake / requeue exact state transitions
    unsafe {
        write_volatile(FUTEX_A as *mut u32, 7u32);
        write_volatile(FUTEX_B as *mut u32, 0u32);
    }
    let fw_mismatch = dispatch_with_regs(
        &mut regs,
        SYS_FUTEX,
        FUTEX_A,
        FUTEX_WAIT | FUTEX_PRIVATE_FLAG,
        99,
        0,
        0,
        0,
    );
    let _fw0 = dispatch_with_regs(
        &mut regs,
        SYS_FUTEX,
        FUTEX_A,
        FUTEX_WAIT | FUTEX_PRIVATE_FLAG,
        7,
        0,
        0,
        0,
    );
    let after_fw0_t1 = rt.active_tid == 8901;
    let _fw1 = dispatch_with_regs(
        &mut regs,
        SYS_FUTEX,
        FUTEX_A,
        FUTEX_WAIT_BITSET | FUTEX_PRIVATE_FLAG | FUTEX_CLOCK_REALTIME,
        7,
        0,
        0,
        0xFFFF_FFFF,
    );
    let after_fw1_t2 = rt.active_tid == 8902;
    let _fw2 = dispatch_with_regs(
        &mut regs,
        SYS_FUTEX,
        FUTEX_A,
        FUTEX_WAIT | FUTEX_PRIVATE_FLAG,
        7,
        0,
        0,
        0,
    );
    let all_three_blocked = rt.active_tid == 8903
        && rt.threads[0].state == UserThreadState::BlockedFutex(FUTEX_A)
        && rt.threads[1].state == UserThreadState::BlockedFutex(FUTEX_A)
        && rt.threads[2].state == UserThreadState::BlockedFutex(FUTEX_A);

    let cmp_bad = dispatch_with_regs(
        &mut regs,
        SYS_FUTEX,
        FUTEX_A,
        FUTEX_CMP_REQUEUE | FUTEX_PRIVATE_FLAG,
        1,
        2,
        FUTEX_B,
        99,
    );
    let cmp_ok = dispatch_with_regs(
        &mut regs,
        SYS_FUTEX,
        FUTEX_A,
        FUTEX_CMP_REQUEUE | FUTEX_PRIVATE_FLAG,
        1,
        2,
        FUTEX_B,
        7,
    );
    let post_requeue_ok = cmp_bad == EAGAIN
        && cmp_ok == 3
        && rt.threads[0].state == UserThreadState::Runnable
        && rt.threads[0].regs.rax == 0
        && rt.threads[1].state == UserThreadState::BlockedFutex(FUTEX_B)
        && rt.threads[2].state == UserThreadState::BlockedFutex(FUTEX_B);

    let wake_b1 = dispatch_with_regs(
        &mut regs,
        SYS_FUTEX,
        FUTEX_B,
        FUTEX_WAKE_BITSET | FUTEX_PRIVATE_FLAG,
        1,
        0,
        0,
        0xFFFF_FFFF,
    );
    let mid_wake_ok = wake_b1 == 1
        && rt.threads[1].state == UserThreadState::Runnable
        && rt.threads[2].state == UserThreadState::BlockedFutex(FUTEX_B);
    let wake_b2 = dispatch_with_regs(
        &mut regs,
        SYS_FUTEX,
        FUTEX_B,
        FUTEX_WAKE | FUTEX_PRIVATE_FLAG,
        10,
        0,
        0,
        0,
    );
    let aux_syscalls_ok = dispatch_with_regs(&mut regs, SYS_MEMBARRIER, 0, 0, 0, 0, 0, 0) == 0
        && dispatch_with_regs(
            &mut regs,
            SYS_GET_ROBUST_LIST,
            0,
            ROBUST_HEAD_VA,
            ROBUST_LEN_VA,
            0,
            0,
            0,
        ) == 0
        && dispatch_with_regs(&mut regs, SYS_TGKILL, 8900, 8901, 0, 0, 0, 0) == 0
        && dispatch_with_regs(&mut regs, SYS_TGKILL, 8900, 8901, 33, 0, 0, 0) == 0
        && dispatch_with_regs(&mut regs, SYS_RT_SIGACTION, 33, 0, 0, 8, 0, 0) == 0;

    let futex_requeue_ok = fw_mismatch == EAGAIN
        && after_fw0_t1
        && after_fw1_t2
        && all_three_blocked
        && post_requeue_ok
        && mid_wake_ok
        && wake_b2 == 1
        && rt.threads[2].state == UserThreadState::Runnable
        && aux_syscalls_ok;

    // 4. Thread SYS_EXIT clear_child_tid wakeup & Exited slot reclamation (> MAX_PROCESS_THREADS)
    // Switch T3 -> T0, block T0 on T3_TID (simulating pthread_join), then exit T1, T2, T3.
    let _ = dispatch_with_regs(&mut regs, SYS_SCHED_YIELD, 0, 0, 0, 0, 0, 0);
    let on_t0 = rt.active_tid == 8900;
    let _ = dispatch_with_regs(
        &mut regs,
        SYS_FUTEX,
        T3_TID,
        FUTEX_WAIT | FUTEX_PRIVATE_FLAG,
        8903,
        0,
        0,
        0,
    );
    let join_sw_t1 = rt.active_tid == 8901 && rt.threads[0].state == UserThreadState::BlockedFutex(T3_TID);
    let _ = dispatch_with_regs(&mut regs, SYS_EXIT, 0, 0, 0, 0, 0, 0);
    let after_t1_exit = rt.active_tid == 8902
        && rt.threads[1].state == UserThreadState::Exited
        && unsafe { read_volatile(T1_TID as *const u32) } == 0;
    let _ = dispatch_with_regs(&mut regs, SYS_EXIT, 0, 0, 0, 0, 0, 0);
    let after_t2_exit = rt.active_tid == 8903
        && rt.threads[2].state == UserThreadState::Exited
        && unsafe { read_volatile(T2_TID as *const u32) } == 0;
    let exit_t3_ret = dispatch_with_regs(&mut regs, SYS_EXIT, 0, 0, 0, 0, 0, 0);
    let cleartid_wake_ok = on_t0
        && join_sw_t1
        && after_t1_exit
        && after_t2_exit
        && exit_t3_ret == 0
        && rt.active_tid == 8900
        && rt.threads[3].state == UserThreadState::Exited
        && unsafe { read_volatile(T3_TID as *const u32) } == 0;

    // Verify single-runnable FUTEX_WAIT never hangs (EAGAIN without timeout, ETIMEDOUT with timeout)
    let solo_eagain = dispatch_with_regs(
        &mut regs,
        SYS_FUTEX,
        FUTEX_A,
        FUTEX_WAIT | FUTEX_PRIVATE_FLAG,
        7,
        0,
        0,
        0,
    );
    let solo_etimedout = dispatch_with_regs(
        &mut regs,
        SYS_FUTEX,
        FUTEX_A,
        FUTEX_WAIT | FUTEX_PRIVATE_FLAG,
        7,
        TIMESPEC_VA,
        0,
        0,
    );

    // Run > MAX_PROCESS_THREADS sequential spawn-switch-exit cycles to verify Exited reclamation
    let mut cycles_ok = true;
    for _ in 0..(MAX_PROCESS_THREADS + 8) {
        let ctid = dispatch_with_regs(
            &mut regs,
            SYS_CLONE,
            thread_flags,
            CYCLE_STACK,
            CYCLE_TID_VA,
            CYCLE_TID_VA,
            CYCLE_TLS,
            0x0040_B000,
        );
        if ctid <= 0 {
            cycles_ok = false;
            break;
        }
        let sw = dispatch_with_regs(&mut regs, SYS_SCHED_YIELD, 0, 0, 0, 0, 0, 0);
        if sw != 0 || rt.active_tid != ctid as u32 {
            cycles_ok = false;
            break;
        }
        let ex = dispatch_with_regs(&mut regs, SYS_EXIT, 0, 0, 0, 0, 0, 0);
        if ex != 0
            || rt.active_tid != 8900
            || unsafe { read_volatile(CYCLE_TID_VA as *const u32) } != 0
        {
            cycles_ok = false;
            break;
        }
    }
    let within_cap = rt.threads.len() <= MAX_PROCESS_THREADS;

    // Verify live MAX_PROCESS_THREADS cap returns EAGAIN when all slots are active
    let _ = rt.reclaim_exited_threads();
    let mut cap_fill_ok = rt.threads.len() == 1;
    for _ in 1..MAX_PROCESS_THREADS {
        let ctid = dispatch_with_regs(
            &mut regs,
            SYS_CLONE,
            CLONE_VM | CLONE_THREAD | CLONE_SETTLS,
            CYCLE_STACK,
            0,
            0,
            CYCLE_TLS,
            0,
        );
        if ctid <= 0 {
            cap_fill_ok = false;
            break;
        }
    }
    let cap_overflow_rc = dispatch_with_regs(
        &mut regs,
        SYS_CLONE,
        CLONE_VM | CLONE_THREAD | CLONE_SETTLS,
        CYCLE_STACK,
        0,
        0,
        CYCLE_TLS,
        0,
    );
    let cleartid_reclaim_ok = cleartid_wake_ok
        && solo_eagain == EAGAIN
        && solo_etimedout == ETIMEDOUT
        && cycles_ok
        && within_cap
        && cap_fill_ok
        && cap_overflow_rc == EAGAIN;

    let _ = rt.finish_and_take_stdout();
    drop(cpu_guard);
    drop(cr3_guard);
    drop(rt);
    drop(user_space);

    let all_ok = clone_thread_ok && rr_regs_ok && futex_requeue_ok && cleartid_reclaim_ok;
    if all_ok {
        serial_println!(
            "[wmos] posix_pthreads_futex_v89 selftest ok clone_thread=ok rr_regs=ok futex_requeue=ok cleartid_reclaim=ok"
        );
    } else {
        serial_println!(
            "[wmos] posix_pthreads_futex_v89 selftest fail clone_thread={} rr_regs={} futex_requeue={} cleartid_reclaim={}",
            clone_thread_ok,
            rr_regs_ok,
            futex_requeue_ok,
            cleartid_reclaim_ok
        );
    }
    all_ok
}


/// Deterministic kernel boot self-test verifying `SYS_STATX (332)`, C++20 `<filesystem>` VFS ops
/// (`mkdirat`/`getdents64`/`rename`/`unlinkat(AT_REMOVEDIR)`), timed `FUTEX_WAIT`/`FUTEX_WAIT_BITSET`
/// (`BlockedFutexTimed` wake + auto-expire to `ETIMEDOUT`), pipe-aware `SYS_POLL`, and
/// `SYS_SELECT (23)` / `SYS_PSELECT6 (270)` `fd_set` bitmask filtering.
#[allow(dead_code)]
pub fn posix_statx_fs_chrono_v91_selftest() -> bool {
    use crate::user::futex::{
        FUTEX_PRIVATE_FLAG, FUTEX_WAIT, FUTEX_WAIT_BITSET, FUTEX_WAKE,
    };

    let Ok(mut user_space) = UserAddressSpace::create_user_space() else {
        return false;
    };
    const SCRATCH_BASE: u64 = 0x0000_0000_1100_0000;
    for p in 0..6u64 {
        if user_space
            .ensure_user_page(SCRATCH_BASE + p * PAGE_SIZE, true)
            .is_err()
        {
            return false;
        }
    }

    const PATH_ROOT_VA: u64 = SCRATCH_BASE + 0x000;
    const PATH_SUB_VA: u64 = SCRATCH_BASE + 0x060;
    const PATH_ALPHA_VA: u64 = SCRATCH_BASE + 0x0C0;
    const PATH_BETA_VA: u64 = SCRATCH_BASE + 0x120;
    const PATH_GAMMA_VA: u64 = SCRATCH_BASE + 0x180;
    const PATH_EMPTY_VA: u64 = SCRATCH_BASE + 0x1E0;
    const DATA_VA: u64 = SCRATCH_BASE + 0x200;
    const STATX_VA: u64 = SCRATCH_BASE + 0x300;
    const DIRENT_VA: u64 = SCRATCH_BASE + 0x500;
    const FUTEX_A: u64 = SCRATCH_BASE + 0x900;
    const FUTEX_B: u64 = SCRATCH_BASE + 0x904;
    const TS_VA: u64 = SCRATCH_BASE + 0x920;
    const PIPE_FDS_VA: u64 = SCRATCH_BASE + 0x960;
    const POLLFD_VA: u64 = SCRATCH_BASE + 0x980;
    const RFDS_VA: u64 = SCRATCH_BASE + 0x9C0;
    const WFDS_VA: u64 = SCRATCH_BASE + 0x9E0;
    const EFDS_VA: u64 = SCRATCH_BASE + 0xA00;
    const TV_VA: u64 = SCRATCH_BASE + 0xA20;
    const TLS_0: u64 = SCRATCH_BASE + 0xB00;
    const TLS_1: u64 = SCRATCH_BASE + 0xC00;
    const TLS_2: u64 = SCRATCH_BASE + 0xD00;
    const STACK_0: u64 = SCRATCH_BASE + 0x1F00;
    const STACK_1: u64 = SCRATCH_BASE + 0x2F00;
    const STACK_2: u64 = SCRATCH_BASE + 0x3F00;

    let _ = fs::remove_tree("tmp/wmos_v91_st");

    let cur_user = auth::current_user();
    let mut rt = Box::new(UserRuntime::new_for_process(
        9100,
        1,
        cur_user.uid,
        cur_user.gid,
        &mut user_space as *mut UserAddressSpace,
        0x0000_0000_1300_0000,
        &[],
        false,
    ));

    let rflags: u64;
    unsafe {
        asm!("pushfq", "pop {}", out(reg) rflags, options(nomem, preserves_flags));
    }
    let saved_if = (rflags & 0x200) != 0;
    cpu::cli();
    let caller_cr3 = vmm::kernel_cr3();

    let mut saved_fx = Box::new(crate::arch::cpu::Ring3FxSaveArea::default_user_state());
    cpu::fxsave64_to(&mut saved_fx);
    let prev_fs_base = unsafe { rdmsr(IA32_FS_BASE) };

    let cr3_guard = unsafe {
        let g = SelftestCr3Guard {
            caller_cr3,
            prev_runtime_ptr: USER_RUNTIME_PTR.load(Ordering::Acquire),
            prev_policy: *ACTIVE_POLICY.0.get(),
            prev_syscall_count: SYSCALL_COUNT.load(Ordering::Acquire),
            saved_if,
        };
        *ACTIVE_POLICY.0.get() = SandboxPolicy::default_unrestricted();
        SYSCALL_COUNT.store(0, Ordering::Release);
        vmm::write_cr3(user_space.pml4_phys());
        USER_RUNTIME_PTR.store(&mut *rt as *mut UserRuntime as usize, Ordering::Release);
        g
    };
    let cpu_guard = ThreadSelftestCpuGuard {
        prev_fs_base,
        saved_fx,
    };

    let write_u_cstr = |dst: u64, s: &[u8]| unsafe {
        copy_nonoverlapping(s.as_ptr(), dst as *mut u8, s.len());
        *((dst + s.len() as u64) as *mut u8) = 0;
    };

    let mut regs = SyscallRegs::zeroed();
    regs.rcx = 0x0040_2000;
    regs.user_rsp = STACK_0;

    // 1. SYS_STATX (332) 256-byte struct serialization + directory/rename/unlinkat(AT_REMOVEDIR)
    write_u_cstr(PATH_ROOT_VA, b"/tmp/wmos_v91_st");
    write_u_cstr(PATH_SUB_VA, b"/tmp/wmos_v91_st/sub");
    write_u_cstr(PATH_ALPHA_VA, b"/tmp/wmos_v91_st/sub/alpha.txt");
    write_u_cstr(PATH_BETA_VA, b"/tmp/wmos_v91_st/sub/beta.txt");
    write_u_cstr(PATH_GAMMA_VA, b"/tmp/wmos_v91_st/sub/gamma.txt");
    write_u_cstr(PATH_EMPTY_VA, b"");

    let mk1 = dispatch_with_regs(
        &mut regs,
        SYS_MKDIRAT,
        (AT_FDCWD as i64) as u64,
        PATH_ROOT_VA,
        0o755,
        0,
        0,
        0,
    );
    let mk2 = dispatch_with_regs(
        &mut regs,
        SYS_MKDIRAT,
        (AT_FDCWD as i64) as u64,
        PATH_SUB_VA,
        0o755,
        0,
        0,
        0,
    );

    let alpha_data = b"wmos-cpp20-fs91\n";
    let beta_data = b"0123456789abcdef0123456\n";
    let fd_a = dispatch_with_regs(
        &mut regs,
        SYS_OPENAT,
        (AT_FDCWD as i64) as u64,
        PATH_ALPHA_VA,
        O_WRONLY | O_CREAT | O_TRUNC,
        0o644,
        0,
        0,
    );
    let mut write_ok = fd_a >= 3;
    if fd_a >= 3 {
        unsafe {
            copy_nonoverlapping(alpha_data.as_ptr(), DATA_VA as *mut u8, alpha_data.len());
        }
        write_ok &= dispatch_with_regs(
            &mut regs,
            SYS_WRITE,
            fd_a as u64,
            DATA_VA,
            alpha_data.len() as u64,
            0,
            0,
            0,
        ) == alpha_data.len() as i64;
        let _ = dispatch_with_regs(&mut regs, SYS_CLOSE, fd_a as u64, 0, 0, 0, 0, 0);
    }

    let fd_b = dispatch_with_regs(
        &mut regs,
        SYS_OPENAT,
        (AT_FDCWD as i64) as u64,
        PATH_BETA_VA,
        O_WRONLY | O_CREAT | O_TRUNC,
        0o644,
        0,
        0,
    );
    write_ok &= fd_b >= 3;
    if fd_b >= 3 {
        unsafe {
            copy_nonoverlapping(beta_data.as_ptr(), DATA_VA as *mut u8, beta_data.len());
        }
        write_ok &= dispatch_with_regs(
            &mut regs,
            SYS_WRITE,
            fd_b as u64,
            DATA_VA,
            beta_data.len() as u64,
            0,
            0,
            0,
        ) == beta_data.len() as i64;
        let _ = dispatch_with_regs(&mut regs, SYS_CLOSE, fd_b as u64, 0, 0, 0, 0, 0);
    }

    let stx_alpha_rc = dispatch_with_regs(
        &mut regs,
        SYS_STATX,
        (AT_FDCWD as i64) as u64,
        PATH_ALPHA_VA,
        0,
        STATX_BASIC_STATS as u64,
        STATX_VA,
        0,
    );
    let stx_alpha = unsafe { core::ptr::read_unaligned(STATX_VA as *const LinuxStatx) };

    let stx_dir_rc = dispatch_with_regs(
        &mut regs,
        SYS_STATX,
        (AT_FDCWD as i64) as u64,
        PATH_SUB_VA,
        0,
        STATX_BASIC_STATS as u64,
        STATX_VA,
        0,
    );
    let stx_dir = unsafe { core::ptr::read_unaligned(STATX_VA as *const LinuxStatx) };

    let fd_b_ro = dispatch_with_regs(
        &mut regs,
        SYS_OPENAT,
        (AT_FDCWD as i64) as u64,
        PATH_BETA_VA,
        0,
        0,
        0,
        0,
    );
    let stx_empty_rc = if fd_b_ro >= 3 {
        let rc = dispatch_with_regs(
            &mut regs,
            SYS_STATX,
            fd_b_ro as u64,
            PATH_EMPTY_VA,
            AT_EMPTY_PATH,
            STATX_BASIC_STATS as u64,
            STATX_VA,
            0,
        );
        let _ = dispatch_with_regs(&mut regs, SYS_CLOSE, fd_b_ro as u64, 0, 0, 0, 0, 0);
        rc
    } else {
        -1
    };
    let stx_beta = unsafe { core::ptr::read_unaligned(STATX_VA as *const LinuxStatx) };

    let stx_bad_mask = dispatch_with_regs(
        &mut regs,
        SYS_STATX,
        (AT_FDCWD as i64) as u64,
        PATH_ALPHA_VA,
        0,
        STATX__RESERVED as u64,
        STATX_VA,
        0,
    );

    let dir_fd = dispatch_with_regs(
        &mut regs,
        SYS_OPENAT,
        (AT_FDCWD as i64) as u64,
        PATH_SUB_VA,
        O_DIRECTORY,
        0,
        0,
        0,
    );
    let mut reg_entries = 0usize;
    let mut saw_dot = false;
    let mut saw_dotdot = false;
    let mut gd_eof_ok = false;
    if dir_fd >= 3 {
        let n = dispatch_with_regs(&mut regs, SYS_GETDENTS64, dir_fd as u64, DIRENT_VA, 1024, 0, 0, 0);
        if n > 0 {
            let mut off = 0usize;
            while off + 19 < n as usize {
                let p = (DIRENT_VA as usize + off) as *const u8;
                let reclen = unsafe { core::ptr::read_unaligned(p.add(16) as *const u16) } as usize;
                let dtype = unsafe { *p.add(18) };
                if reclen < 20 || off + reclen > n as usize {
                    break;
                }
                let mut name_len = 0usize;
                while off + 19 + name_len < off + reclen && unsafe { *p.add(19 + name_len) } != 0 {
                    name_len += 1;
                }
                let name_slice = unsafe { core::slice::from_raw_parts(p.add(19), name_len) };
                if name_slice == b"." && dtype == 4 {
                    saw_dot = true;
                } else if name_slice == b".." && dtype == 4 {
                    saw_dotdot = true;
                } else if dtype == 8 {
                    reg_entries += 1;
                }
                off += reclen;
            }
        }
        gd_eof_ok =
            dispatch_with_regs(&mut regs, SYS_GETDENTS64, dir_fd as u64, DIRENT_VA, 1024, 0, 0, 0)
                == 0;
        let _ = dispatch_with_regs(&mut regs, SYS_CLOSE, dir_fd as u64, 0, 0, 0, 0, 0);
    }

    let ren_rc = dispatch_with_regs(&mut regs, SYS_RENAME, PATH_BETA_VA, PATH_GAMMA_VA, 0, 0, 0, 0);
    let stx_gamma_rc = dispatch_with_regs(
        &mut regs,
        SYS_STATX,
        (AT_FDCWD as i64) as u64,
        PATH_GAMMA_VA,
        0,
        STATX_BASIC_STATS as u64,
        STATX_VA,
        0,
    );
    let stx_beta_gone = dispatch_with_regs(
        &mut regs,
        SYS_STATX,
        (AT_FDCWD as i64) as u64,
        PATH_BETA_VA,
        0,
        STATX_BASIC_STATS as u64,
        STATX_VA,
        0,
    );
    let unlink_dir_eisdir = dispatch_with_regs(
        &mut regs,
        SYS_UNLINKAT,
        (AT_FDCWD as i64) as u64,
        PATH_SUB_VA,
        0,
        0,
        0,
        0,
    );
    let rmdir_nonempty = dispatch_with_regs(
        &mut regs,
        SYS_UNLINKAT,
        (AT_FDCWD as i64) as u64,
        PATH_SUB_VA,
        AT_REMOVEDIR,
        0,
        0,
        0,
    );
    let unl_a = dispatch_with_regs(
        &mut regs,
        SYS_UNLINKAT,
        (AT_FDCWD as i64) as u64,
        PATH_ALPHA_VA,
        0,
        0,
        0,
        0,
    );
    let unl_g = dispatch_with_regs(
        &mut regs,
        SYS_UNLINKAT,
        (AT_FDCWD as i64) as u64,
        PATH_GAMMA_VA,
        0,
        0,
        0,
        0,
    );
    let rmd_sub = dispatch_with_regs(
        &mut regs,
        SYS_UNLINKAT,
        (AT_FDCWD as i64) as u64,
        PATH_SUB_VA,
        AT_REMOVEDIR,
        0,
        0,
        0,
    );
    let rmd_root = dispatch_with_regs(
        &mut regs,
        SYS_UNLINKAT,
        (AT_FDCWD as i64) as u64,
        PATH_ROOT_VA,
        AT_REMOVEDIR,
        0,
        0,
        0,
    );
    let root_gone = dispatch_with_regs(
        &mut regs,
        SYS_STATX,
        (AT_FDCWD as i64) as u64,
        PATH_ROOT_VA,
        0,
        STATX_BASIC_STATS as u64,
        STATX_VA,
        0,
    );

    let statx_ok = mk1 == 0
        && mk2 == 0
        && write_ok
        && stx_alpha_rc == 0
        && (stx_alpha.stx_mask & STATX_BASIC_STATS) == STATX_BASIC_STATS
        && stx_alpha.stx_blksize == 4096
        && stx_alpha.stx_mode == 0o100644
        && stx_alpha.stx_size == 16
        && stx_alpha.stx_ino != 0
        && stx_alpha.stx_blocks == 1
        && stx_dir_rc == 0
        && (stx_dir.stx_mode & 0o170000) == 0o040000
        && stx_dir.stx_nlink == 2
        && stx_empty_rc == 0
        && stx_beta.stx_size == 24
        && stx_beta.stx_ino != 0
        && stx_bad_mask == EINVAL
        && saw_dot
        && saw_dotdot
        && reg_entries == 2
        && gd_eof_ok
        && ren_rc == 0
        && stx_gamma_rc == 0
        && stx_beta_gone == ENOENT
        && unlink_dir_eisdir == EISDIR
        && rmdir_nonempty == ENOTEMPTY
        && unl_a == 0
        && unl_g == 0
        && rmd_sub == 0
        && rmd_root == 0
        && root_gone == ENOENT;

    // 2. BlockedFutexTimed(uaddr, deadline): wake-on-futex-wake AND auto-expire-to-ETIMEDOUT
    let _ = dispatch_with_regs(&mut regs, SYS_ARCH_PRCTL, ARCH_SET_FS, TLS_0, 0, 0, 0, 0);
    let t_flags = CLONE_VM | CLONE_THREAD | CLONE_SETTLS;
    let tid1 = dispatch_with_regs(&mut regs, SYS_CLONE, t_flags, STACK_1, 0, 0, TLS_1, 0);
    let tid2 = dispatch_with_regs(&mut regs, SYS_CLONE, t_flags, STACK_2, 0, 0, TLS_2, 0);

    unsafe {
        write_volatile(FUTEX_A as *mut u32, 42u32);
        write_volatile(FUTEX_B as *mut u32, 7u32);
        core::ptr::write_unaligned(TS_VA as *mut i64, -1);
        core::ptr::write_unaligned((TS_VA + 8) as *mut i64, 0);
    }
    let bad_ts_rc = dispatch_with_regs(
        &mut regs,
        SYS_FUTEX,
        FUTEX_A,
        FUTEX_WAIT | FUTEX_PRIVATE_FLAG,
        42,
        TS_VA,
        0,
        0,
    );

    // Relative 5s timeout -> T0 parks in BlockedFutexTimed(FUTEX_A, dl), T1 wakes T0 with rax=0
    unsafe {
        core::ptr::write_unaligned(TS_VA as *mut i64, 5);
        core::ptr::write_unaligned((TS_VA + 8) as *mut i64, 0);
    }
    let _ = dispatch_with_regs(
        &mut regs,
        SYS_FUTEX,
        FUTEX_A,
        FUTEX_WAIT | FUTEX_PRIVATE_FLAG,
        42,
        TS_VA,
        0,
        0,
    );
    let t0_timed_parked = rt.active_tid == tid1 as u32
        && matches!(rt.threads[0].state, UserThreadState::BlockedFutexTimed(a, dl) if a == FUTEX_A && dl > monotonic_now_ms());
    let wake_t0 = dispatch_with_regs(
        &mut regs,
        SYS_FUTEX,
        FUTEX_A,
        FUTEX_WAKE | FUTEX_PRIVATE_FLAG,
        1,
        0,
        0,
        0,
    );
    let t0_woken_ok = wake_t0 == 1
        && rt.threads[0].state == UserThreadState::Runnable
        && rt.threads[0].regs.rax == 0;

    // Absolute FUTEX_WAIT_BITSET -> T1 parks in BlockedFutexTimed(FUTEX_B, dl), then expires to ETIMEDOUT
    let abs_future_ns = monotonic_now_ns().saturating_add(5_000_000_000);
    unsafe {
        core::ptr::write_unaligned(TS_VA as *mut i64, (abs_future_ns / 1_000_000_000) as i64);
        core::ptr::write_unaligned((TS_VA + 8) as *mut i64, (abs_future_ns % 1_000_000_000) as i64);
    }
    let _ = dispatch_with_regs(
        &mut regs,
        SYS_FUTEX,
        FUTEX_B,
        FUTEX_WAIT_BITSET | FUTEX_PRIVATE_FLAG,
        7,
        TS_VA,
        0,
        0xFFFF_FFFF,
    );
    let t1_timed_parked = rt.active_tid == tid2 as u32
        && matches!(rt.threads[1].state, UserThreadState::BlockedFutexTimed(a, dl) if a == FUTEX_B && dl > monotonic_now_ms());

    // Simulate deadline reached (now_ms >= deadline) and verify switch_to_next_runnable_thread promotes T1 with ETIMEDOUT
    rt.threads[1].state = UserThreadState::BlockedFutexTimed(FUTEX_B, monotonic_now_ms());
    let y_t2_to_t0 = dispatch_with_regs(&mut regs, SYS_SCHED_YIELD, 0, 0, 0, 0, 0, 0);
    let t1_promoted_etimedout = y_t2_to_t0 == 0
        && rt.active_tid == 9100
        && rt.threads[1].state == UserThreadState::Runnable
        && rt.threads[1].regs.rax == ETIMEDOUT as u64;
    let y_t0_to_t1 = dispatch_with_regs(&mut regs, SYS_SCHED_YIELD, 0, 0, 0, 0, 0, 0);
    let t1_resumed_etimedout = y_t0_to_t1 == ETIMEDOUT && rt.active_tid == tid1 as u32;

    // Exit T1 and T2 cleanly back to T0, then verify solo zero-timeout returns ETIMEDOUT
    let _ = dispatch_with_regs(&mut regs, SYS_EXIT, 0, 0, 0, 0, 0, 0);
    let _ = dispatch_with_regs(&mut regs, SYS_EXIT, 0, 0, 0, 0, 0, 0);
    unsafe {
        core::ptr::write_unaligned(TS_VA as *mut i64, 0);
        core::ptr::write_unaligned((TS_VA + 8) as *mut i64, 0);
    }
    let solo_to = dispatch_with_regs(
        &mut regs,
        SYS_FUTEX,
        FUTEX_A,
        FUTEX_WAIT | FUTEX_PRIVATE_FLAG,
        42,
        TS_VA,
        0,
        0,
    );

    let futex_timed_ok = tid1 == 9101
        && tid2 == 9102
        && bad_ts_rc == EINVAL
        && t0_timed_parked
        && t0_woken_ok
        && t1_timed_parked
        && t1_promoted_etimedout
        && t1_resumed_etimedout
        && rt.active_tid == 9100
        && solo_to == ETIMEDOUT;

    // 3. Pipe-aware SYS_POLL (POLLIN/POLLOUT/POLLHUP) + regular file + SYS_SELECT / SYS_PSELECT6
    let p_rc = dispatch_with_regs(&mut regs, SYS_PIPE2, PIPE_FDS_VA, 0, 0, 0, 0, 0);
    let rfd = unsafe { core::ptr::read_unaligned(PIPE_FDS_VA as *const i32) };
    let wfd = unsafe { core::ptr::read_unaligned((PIPE_FDS_VA + 4) as *const i32) };
    let mut poll_select_ok = p_rc == 0 && rfd >= 3 && wfd >= 3;

    if poll_select_ok {
        let nfds = (rfd.max(wfd) + 1) as u64;
        unsafe {
            // pollfd[0] = (rfd, POLLIN), pollfd[1] = (wfd, POLLOUT)
            core::ptr::write_unaligned(POLLFD_VA as *mut i32, rfd);
            core::ptr::write_unaligned((POLLFD_VA + 4) as *mut u16, POLLIN);
            core::ptr::write_unaligned((POLLFD_VA + 6) as *mut u16, 0);
            core::ptr::write_unaligned((POLLFD_VA + 8) as *mut i32, wfd);
            core::ptr::write_unaligned((POLLFD_VA + 12) as *mut u16, POLLOUT);
            core::ptr::write_unaligned((POLLFD_VA + 14) as *mut u16, 0);
            core::ptr::write_unaligned(TV_VA as *mut i64, 0);
            core::ptr::write_unaligned((TV_VA + 8) as *mut i64, 0);
        }
        let poll1 = dispatch_with_regs(&mut regs, SYS_POLL, POLLFD_VA, 2, 0, 0, 0, 0);
        let r_rev1 = unsafe { core::ptr::read_unaligned((POLLFD_VA + 6) as *const u16) };
        let w_rev1 = unsafe { core::ptr::read_unaligned((POLLFD_VA + 14) as *const u16) };

        let rbit = 1u64 << (rfd as u32);
        let wbit = 1u64 << (wfd as u32);
        unsafe {
            core::ptr::write_unaligned(RFDS_VA as *mut u64, rbit);
            core::ptr::write_unaligned(WFDS_VA as *mut u64, wbit);
            core::ptr::write_unaligned(EFDS_VA as *mut u64, rbit | wbit);
        }
        let sel1 = dispatch_with_regs(
            &mut regs,
            SYS_SELECT,
            nfds,
            RFDS_VA,
            WFDS_VA,
            EFDS_VA,
            TV_VA,
            0,
        );
        let sel1_r = unsafe { core::ptr::read_unaligned(RFDS_VA as *const u64) };
        let sel1_w = unsafe { core::ptr::read_unaligned(WFDS_VA as *const u64) };
        let sel1_e = unsafe { core::ptr::read_unaligned(EFDS_VA as *const u64) };

        // Write 2 bytes to pipe -> both rfd (POLLIN) and wfd (POLLOUT) ready
        unsafe {
            copy_nonoverlapping(b"hi".as_ptr(), DATA_VA as *mut u8, 2);
        }
        let pw = dispatch_with_regs(&mut regs, SYS_WRITE, wfd as u64, DATA_VA, 2, 0, 0, 0);
        let poll2 = dispatch_with_regs(&mut regs, SYS_POLL, POLLFD_VA, 2, 0, 0, 0, 0);
        let r_rev2 = unsafe { core::ptr::read_unaligned((POLLFD_VA + 6) as *const u16) };
        let w_rev2 = unsafe { core::ptr::read_unaligned((POLLFD_VA + 14) as *const u16) };

        unsafe {
            core::ptr::write_unaligned(RFDS_VA as *mut u64, rbit);
            core::ptr::write_unaligned(WFDS_VA as *mut u64, wbit);
        }
        let psel2 = dispatch_with_regs(
            &mut regs,
            SYS_PSELECT6,
            nfds,
            RFDS_VA,
            WFDS_VA,
            0,
            TV_VA,
            0,
        );
        let psel2_r = unsafe { core::ptr::read_unaligned(RFDS_VA as *const u64) };
        let psel2_w = unsafe { core::ptr::read_unaligned(WFDS_VA as *const u64) };

        // Close write end and drain pipe -> POLLHUP on rfd, still readable in select
        let _ = dispatch_with_regs(&mut regs, SYS_CLOSE, wfd as u64, 0, 0, 0, 0, 0);
        let _ = dispatch_with_regs(&mut regs, SYS_READ, rfd as u64, DATA_VA, 8, 0, 0, 0);
        let poll3 = dispatch_with_regs(&mut regs, SYS_POLL, POLLFD_VA, 1, 0, 0, 0, 0);
        let r_rev3 = unsafe { core::ptr::read_unaligned((POLLFD_VA + 6) as *const u16) };

        unsafe {
            core::ptr::write_unaligned(RFDS_VA as *mut u64, rbit);
        }
        let sel3 = dispatch_with_regs(
            &mut regs,
            SYS_SELECT,
            (rfd + 1) as u64,
            RFDS_VA,
            0,
            0,
            TV_VA,
            0,
        );
        let sel3_r = unsafe { core::ptr::read_unaligned(RFDS_VA as *const u64) };

        // Closed wfd in select must return EBADF
        unsafe {
            core::ptr::write_unaligned(WFDS_VA as *mut u64, wbit);
        }
        let sel_ebadf = dispatch_with_regs(&mut regs, SYS_SELECT, nfds, 0, WFDS_VA, 0, TV_VA, 0);
        let _ = dispatch_with_regs(&mut regs, SYS_CLOSE, rfd as u64, 0, 0, 0, 0, 0);

        // Regular file read-only Buffer must report POLLIN | POLLOUT
        let _ = fs::write("tmp/wmos_v91_reg.txt", b"ok");
        write_u_cstr(PATH_ALPHA_VA, b"/tmp/wmos_v91_reg.txt");
        let reg_fd = dispatch_with_regs(
            &mut regs,
            SYS_OPENAT,
            (AT_FDCWD as i64) as u64,
            PATH_ALPHA_VA,
            0,
            0,
            0,
            0,
        );
        let reg_rev = if reg_fd >= 3 {
            unsafe {
                core::ptr::write_unaligned(POLLFD_VA as *mut i32, reg_fd as i32);
                core::ptr::write_unaligned((POLLFD_VA + 4) as *mut u16, POLLIN | POLLOUT);
                core::ptr::write_unaligned((POLLFD_VA + 6) as *mut u16, 0);
            }
            let _ = dispatch_with_regs(&mut regs, SYS_POLL, POLLFD_VA, 1, 0, 0, 0, 0);
            let rev = unsafe { core::ptr::read_unaligned((POLLFD_VA + 6) as *const u16) };
            let _ = dispatch_with_regs(&mut regs, SYS_CLOSE, reg_fd as u64, 0, 0, 0, 0, 0);
            rev
        } else {
            0
        };
        let _ = fs::remove("tmp/wmos_v91_reg.txt");

        poll_select_ok = poll1 == 1
            && r_rev1 == 0
            && w_rev1 == POLLOUT
            && sel1 == 1
            && sel1_r == 0
            && sel1_w == wbit
            && sel1_e == 0
            && pw == 2
            && poll2 == 2
            && r_rev2 == POLLIN
            && w_rev2 == POLLOUT
            && psel2 == 2
            && psel2_r == rbit
            && psel2_w == wbit
            && poll3 == 1
            && r_rev3 == POLLHUP
            && sel3 == 1
            && sel3_r == rbit
            && sel_ebadf == EBADF
            && reg_rev == (POLLIN | POLLOUT);
    }

    let _ = rt.finish_and_take_stdout();
    drop(cpu_guard);
    drop(cr3_guard);
    drop(rt);
    drop(user_space);
    let _ = fs::remove_tree("tmp/wmos_v91_st");

    let all_ok = statx_ok && futex_timed_ok && poll_select_ok;
    if all_ok {
        serial_println!(
            "[wmos] posix_statx_fs_chrono_v91 selftest ok statx=ok futex_timed=ok poll_select=ok"
        );
    } else {
        serial_println!(
            "[wmos] posix_statx_fs_chrono_v91 selftest fail statx={} futex_timed={} poll_select={}",
            statx_ok,
            futex_timed_ok,
            poll_select_ok
        );
    }
    all_ok
}

// ============================================================================
// Wave 5 (v92.0.0) Ring-3 AF_INET (TCP/UDP) + epoll + brew/open/osascript Self-Test
// ============================================================================

/// Deterministic kernel boot self-test exercising Ring-3 `AF_INET` loopback TCP
/// (`socket`/`setsockopt`/`getsockopt`/`bind(0)`/`getsockname`/`listen`/`epoll`/`connect`/
/// `getpeername`/`accept`/`send`/`recv`/`shutdown` EOF), loopback UDP (`sendto`/`recvfrom`
/// preserving source address), and `macos_cli` `brew doctor`/`open -a`/`osascript` paths.
#[allow(dead_code)]
pub fn posix_inet_epoll_brew_v92_selftest() -> bool {
    let Ok(mut user_space) = UserAddressSpace::create_user_space() else {
        return false;
    };
    const SCRATCH_BASE: u64 = 0x0000_0000_1140_0000;
    for p in 0..2u64 {
        if user_space
            .ensure_user_page(SCRATCH_BASE + p * PAGE_SIZE, true)
            .is_err()
        {
            return false;
        }
    }

    const SRV_ADDR_VA: u64 = SCRATCH_BASE + 0x000;
    const CLI_ADDR_VA: u64 = SCRATCH_BASE + 0x020;
    const PEER_ADDR_VA: u64 = SCRATCH_BASE + 0x040;
    const FROM_ADDR_VA: u64 = SCRATCH_BASE + 0x060;
    const LEN_VA: u64 = SCRATCH_BASE + 0x080;
    const OPT_VA: u64 = SCRATCH_BASE + 0x090;
    const OPTLEN_VA: u64 = SCRATCH_BASE + 0x0A0;
    const EV_VA: u64 = SCRATCH_BASE + 0x0C0;
    const EVS_VA: u64 = SCRATCH_BASE + 0x100;
    const BUF_VA: u64 = SCRATCH_BASE + 0x200;

    let write_sockaddr_in = |va: u64, ip: [u8; 4], port: u16| {
        let mut raw = [0u8; 16];
        raw[0..2].copy_from_slice(&(AF_INET as u16).to_le_bytes());
        raw[2..4].copy_from_slice(&port.to_be_bytes());
        raw[4..8].copy_from_slice(&ip);
        unsafe {
            copy_nonoverlapping(raw.as_ptr(), va as *mut u8, 16);
        }
    };
    let read_port = |va: u64| -> u16 {
        let mut b = [0u8; 2];
        unsafe {
            copy_nonoverlapping((va + 2) as *const u8, b.as_mut_ptr(), 2);
        }
        u16::from_be_bytes(b)
    };

    let cur_user = auth::current_user();
    let mut rt = Box::new(UserRuntime::new_for_process(
        9200,
        1,
        cur_user.uid,
        cur_user.gid,
        &mut user_space as *mut UserAddressSpace,
        0x0000_0000_1340_0000,
        &[],
        false,
    ));

    let rflags: u64;
    unsafe {
        asm!("pushfq", "pop {}", out(reg) rflags, options(nomem, preserves_flags));
    }
    let saved_if = (rflags & 0x200) != 0;
    cpu::cli();
    let caller_cr3 = vmm::kernel_cr3();

    let mut saved_fx = Box::new(crate::arch::cpu::Ring3FxSaveArea::default_user_state());
    cpu::fxsave64_to(&mut saved_fx);
    let prev_fs_base = unsafe { rdmsr(IA32_FS_BASE) };

    let cr3_guard = unsafe {
        let g = SelftestCr3Guard {
            caller_cr3,
            prev_runtime_ptr: USER_RUNTIME_PTR.load(Ordering::Acquire),
            prev_policy: *ACTIVE_POLICY.0.get(),
            prev_syscall_count: SYSCALL_COUNT.load(Ordering::Acquire),
            saved_if,
        };
        *ACTIVE_POLICY.0.get() = SandboxPolicy::default_unrestricted();
        SYSCALL_COUNT.store(0, Ordering::Release);
        vmm::write_cr3(user_space.pml4_phys());
        USER_RUNTIME_PTR.store(&mut *rt as *mut UserRuntime as usize, Ordering::Release);
        g
    };
    let cpu_guard = ThreadSelftestCpuGuard {
        prev_fs_base,
        saved_fx,
    };

    let mut regs = SyscallRegs::zeroed();
    let mut tcp_epoll_ok = false;
    let mut sockopt_ok = false;
    let mut udp_ok = false;

    // 1. TCP loopback + epoll + setsockopt/getsockopt + getpeername + shutdown EOF
    let srv = dispatch_with_regs(&mut regs, SYS_SOCKET, AF_INET, SOCK_STREAM | SOCK_CLOEXEC, 0, 0, 0, 0);
    let cli = dispatch_with_regs(&mut regs, SYS_SOCKET, AF_INET, SOCK_STREAM, 0, 0, 0, 0);
    let ep = dispatch_with_regs(&mut regs, SYS_EPOLL_CREATE1, O_CLOEXEC, 0, 0, 0, 0, 0);
    if srv >= 3 && cli >= 3 && ep >= 3 {
        unsafe {
            core::ptr::write_unaligned(OPT_VA as *mut i32, 1i32);
            core::ptr::write_unaligned(OPTLEN_VA as *mut u32, 4u32);
        }
        let s1 = dispatch_with_regs(&mut regs, SYS_SETSOCKOPT, srv as u64, SOL_SOCKET as u64, SO_REUSEADDR as u64, OPT_VA, 4, 0);
        let s2 = dispatch_with_regs(&mut regs, SYS_SETSOCKOPT, cli as u64, IPPROTO_TCP as u64, TCP_NODELAY as u64, OPT_VA, 4, 0);
        unsafe {
            core::ptr::write_unaligned(OPT_VA as *mut i32, 0i32);
            core::ptr::write_unaligned(OPTLEN_VA as *mut u32, 4u32);
        }
        let g1 = dispatch_with_regs(&mut regs, SYS_GETSOCKOPT, srv as u64, SOL_SOCKET as u64, SO_REUSEADDR as u64, OPT_VA, OPTLEN_VA, 0);
        let g1_val = unsafe { core::ptr::read_unaligned(OPT_VA as *const i32) };
        unsafe {
            core::ptr::write_unaligned(OPT_VA as *mut i32, 99i32);
            core::ptr::write_unaligned(OPTLEN_VA as *mut u32, 4u32);
        }
        let g2 = dispatch_with_regs(&mut regs, SYS_GETSOCKOPT, cli as u64, SOL_SOCKET as u64, SO_ERROR as u64, OPT_VA, OPTLEN_VA, 0);
        let g2_val = unsafe { core::ptr::read_unaligned(OPT_VA as *const i32) };
        unsafe {
            core::ptr::write_unaligned(OPT_VA as *mut i32, 0i32);
            core::ptr::write_unaligned(OPTLEN_VA as *mut u32, 4u32);
        }
        let g3 = dispatch_with_regs(&mut regs, SYS_GETSOCKOPT, cli as u64, IPPROTO_TCP as u64, TCP_NODELAY as u64, OPT_VA, OPTLEN_VA, 0);
        let g3_val = unsafe { core::ptr::read_unaligned(OPT_VA as *const i32) };
        sockopt_ok = s1 == 0 && s2 == 0 && g1 == 0 && g1_val == 1 && g2 == 0 && g2_val == 0 && g3 == 0 && g3_val == 1;

        write_sockaddr_in(SRV_ADDR_VA, [127, 0, 0, 1], 0);
        let b_rc = dispatch_with_regs(&mut regs, SYS_BIND, srv as u64, SRV_ADDR_VA, 16, 0, 0, 0);
        unsafe {
            core::ptr::write_unaligned(LEN_VA as *mut u32, 16u32);
        }
        let gn_rc = dispatch_with_regs(&mut regs, SYS_GETSOCKNAME, srv as u64, SRV_ADDR_VA, LEN_VA, 0, 0, 0);
        let srv_port = read_port(SRV_ADDR_VA);
        let l_rc = dispatch_with_regs(&mut regs, SYS_LISTEN, srv as u64, 8, 0, 0, 0, 0);

        unsafe {
            core::ptr::write_unaligned(EV_VA as *mut u32, POLLIN as u32);
            core::ptr::write_unaligned((EV_VA + 4) as *mut u64, srv as u64);
        }
        let ec1 = dispatch_with_regs(&mut regs, SYS_EPOLL_CTL, ep as u64, EPOLL_CTL_ADD, srv as u64, EV_VA, 0, 0);
        let ew0 = dispatch_with_regs(&mut regs, SYS_EPOLL_WAIT, ep as u64, EVS_VA, 4, 0, 0, 0);

        write_sockaddr_in(CLI_ADDR_VA, [127, 0, 0, 1], srv_port);
        let c_rc = dispatch_with_regs(&mut regs, SYS_CONNECT, cli as u64, CLI_ADDR_VA, 16, 0, 0, 0);
        unsafe {
            core::ptr::write_unaligned(LEN_VA as *mut u32, 16u32);
        }
        let gp_rc = dispatch_with_regs(&mut regs, SYS_GETPEERNAME, cli as u64, PEER_ADDR_VA, LEN_VA, 0, 0, 0);
        let peer_port_from_cli = read_port(PEER_ADDR_VA);

        let ew1 = dispatch_with_regs(&mut regs, SYS_EPOLL_WAIT, ep as u64, EVS_VA, 4, 0, 0, 0);
        let ev1_fd = unsafe { core::ptr::read_unaligned((EVS_VA + 4) as *const u64) };
        let ev1_mask = unsafe { core::ptr::read_unaligned(EVS_VA as *const u32) };

        unsafe {
            core::ptr::write_unaligned(LEN_VA as *mut u32, 16u32);
        }
        let conn = dispatch_with_regs(&mut regs, SYS_ACCEPT, srv as u64, PEER_ADDR_VA, LEN_VA, 0, 0, 0);
        if conn >= 3 {
            unsafe {
                core::ptr::write_unaligned(EV_VA as *mut u32, POLLIN as u32);
                core::ptr::write_unaligned((EV_VA + 4) as *mut u64, conn as u64);
            }
            let ec2 = dispatch_with_regs(&mut regs, SYS_EPOLL_CTL, ep as u64, EPOLL_CTL_ADD, conn as u64, EV_VA, 0, 0);
            const PAYLOAD: &[u8] = b"WMOS92_TCP";
            unsafe {
                copy_nonoverlapping(PAYLOAD.as_ptr(), BUF_VA as *mut u8, PAYLOAD.len());
            }
            let tx_n = dispatch_with_regs(&mut regs, SYS_SENDTO, cli as u64, BUF_VA, PAYLOAD.len() as u64, 0, 0, 0);
            let ew2 = dispatch_with_regs(&mut regs, SYS_EPOLL_WAIT, ep as u64, EVS_VA, 4, 0, 0, 0);
            let ev2_fd = unsafe { core::ptr::read_unaligned((EVS_VA + 4) as *const u64) };
            unsafe {
                write_bytes(BUF_VA as *mut u8, 0, 32);
            }
            let rx_n = dispatch_with_regs(&mut regs, SYS_RECVFROM, conn as u64, BUF_VA, 32, 0, 0, 0);
            let mut got = [0u8; 10];
            unsafe {
                copy_nonoverlapping(BUF_VA as *const u8, got.as_mut_ptr(), 10);
            }
            let sh_rc = dispatch_with_regs(&mut regs, SYS_SHUTDOWN, cli as u64, SHUT_WR as u64, 0, 0, 0, 0);
            let eof_n = dispatch_with_regs(&mut regs, SYS_RECVFROM, conn as u64, BUF_VA, 32, 0, 0, 0);
            let _ = dispatch_with_regs(&mut regs, SYS_CLOSE, conn as u64, 0, 0, 0, 0, 0);

            tcp_epoll_ok = b_rc == 0
                && gn_rc == 0
                && srv_port >= INET_EPHEMERAL_MIN
                && l_rc == 0
                && ec1 == 0
                && ew0 == 0
                && c_rc == 0
                && gp_rc == 0
                && peer_port_from_cli == srv_port
                && ew1 == 1
                && ev1_fd == srv as u64
                && (ev1_mask & (POLLIN as u32)) != 0
                && ec2 == 0
                && tx_n == PAYLOAD.len() as i64
                && ew2 == 1
                && ev2_fd == conn as u64
                && rx_n == PAYLOAD.len() as i64
                && got.as_slice() == PAYLOAD
                && sh_rc == 0
                && eof_n == 0;
        }
    }
    if ep >= 3 {
        let _ = dispatch_with_regs(&mut regs, SYS_CLOSE, ep as u64, 0, 0, 0, 0, 0);
    }
    if cli >= 3 {
        let _ = dispatch_with_regs(&mut regs, SYS_CLOSE, cli as u64, 0, 0, 0, 0, 0);
    }
    if srv >= 3 {
        let _ = dispatch_with_regs(&mut regs, SYS_CLOSE, srv as u64, 0, 0, 0, 0, 0);
    }

    // 2. UDP loopback sendto / recvfrom round-trip preserving source port
    let usrv = dispatch_with_regs(&mut regs, SYS_SOCKET, AF_INET, SOCK_DGRAM, 0, 0, 0, 0);
    let ucli = dispatch_with_regs(&mut regs, SYS_SOCKET, AF_INET, SOCK_DGRAM, 0, 0, 0, 0);
    if usrv >= 3 && ucli >= 3 {
        write_sockaddr_in(SRV_ADDR_VA, [127, 0, 0, 1], 0);
        write_sockaddr_in(CLI_ADDR_VA, [127, 0, 0, 1], 0);
        let b1 = dispatch_with_regs(&mut regs, SYS_BIND, usrv as u64, SRV_ADDR_VA, 16, 0, 0, 0);
        let b2 = dispatch_with_regs(&mut regs, SYS_BIND, ucli as u64, CLI_ADDR_VA, 16, 0, 0, 0);
        unsafe {
            core::ptr::write_unaligned(LEN_VA as *mut u32, 16u32);
        }
        let g1 = dispatch_with_regs(&mut regs, SYS_GETSOCKNAME, usrv as u64, SRV_ADDR_VA, LEN_VA, 0, 0, 0);
        unsafe {
            core::ptr::write_unaligned(LEN_VA as *mut u32, 16u32);
        }
        let g2 = dispatch_with_regs(&mut regs, SYS_GETSOCKNAME, ucli as u64, CLI_ADDR_VA, LEN_VA, 0, 0, 0);
        let cli_port = read_port(CLI_ADDR_VA);

        const UDP_MSG: &[u8] = b"WMOS92";
        unsafe {
            copy_nonoverlapping(UDP_MSG.as_ptr(), BUF_VA as *mut u8, UDP_MSG.len());
        }
        let s1 = dispatch_with_regs(&mut regs, SYS_SENDTO, ucli as u64, BUF_VA, 6, 0, SRV_ADDR_VA, 16);
        unsafe {
            write_bytes(BUF_VA as *mut u8, 0, 16);
            core::ptr::write_unaligned(LEN_VA as *mut u32, 16u32);
        }
        let r1 = dispatch_with_regs(&mut regs, SYS_RECVFROM, usrv as u64, BUF_VA, 16, 0, FROM_ADDR_VA, LEN_VA);
        let from_port = read_port(FROM_ADDR_VA);
        let mut r1_buf = [0u8; 6];
        unsafe {
            copy_nonoverlapping(BUF_VA as *const u8, r1_buf.as_mut_ptr(), 6);
        }
        let s2 = dispatch_with_regs(&mut regs, SYS_SENDTO, usrv as u64, BUF_VA, 6, 0, FROM_ADDR_VA, 16);
        unsafe {
            write_bytes(BUF_VA as *mut u8, 0, 16);
            core::ptr::write_unaligned(LEN_VA as *mut u32, 16u32);
        }
        let r2 = dispatch_with_regs(&mut regs, SYS_RECVFROM, ucli as u64, BUF_VA, 16, 0, FROM_ADDR_VA, LEN_VA);
        let mut r2_buf = [0u8; 6];
        unsafe {
            copy_nonoverlapping(BUF_VA as *const u8, r2_buf.as_mut_ptr(), 6);
        }
        udp_ok = b1 == 0
            && b2 == 0
            && g1 == 0
            && g2 == 0
            && s1 == 6
            && r1 == 6
            && from_port == cli_port
            && r1_buf.as_slice() == UDP_MSG
            && s2 == 6
            && r2 == 6
            && r2_buf.as_slice() == UDP_MSG;
    }
    if ucli >= 3 {
        let _ = dispatch_with_regs(&mut regs, SYS_CLOSE, ucli as u64, 0, 0, 0, 0, 0);
    }
    if usrv >= 3 {
        let _ = dispatch_with_regs(&mut regs, SYS_CLOSE, usrv as u64, 0, 0, 0, 0, 0);
    }

    let _ = rt.finish_and_take_stdout();
    drop(cpu_guard);
    drop(cr3_guard);
    drop(rt);
    drop(user_space);

    // 3. macOS brew doctor / open -a / osascript CLI checks
    let summary = crate::boot_info::BootSummary {
        limine_revision: 3,
        hhdm_offset: 0xFFFF_8000_0000_0000,
        memmap_entries: 8,
        total_ram_bytes: 512 * 1024 * 1024,
        usable_ram_bytes: 500 * 1024 * 1024,
        fb: crate::boot_info::FramebufferInfo {
            addr: core::ptr::null_mut(),
            width: 1280,
            height: 720,
            pitch: 1280 * 4,
            bpp: 32,
            red_mask_size: 8,
            red_mask_shift: 16,
            green_mask_size: 8,
            green_mask_shift: 8,
            blue_mask_size: 8,
            blue_mask_shift: 0,
        },
    };
    let mut cwd = String::from("/");
    let mut prev_cwd = String::from("/");
    let mut env = alloc::collections::BTreeMap::new();
    let mut aliases = alloc::collections::BTreeMap::new();
    let history: Vec<String> = Vec::new();
    let mut dir_stack: Vec<String> = Vec::new();
    let mut ctx = crate::shell_compat::ShellContext {
        cwd: &mut cwd,
        prev_cwd: &mut prev_cwd,
        env: &mut env,
        aliases: &mut aliases,
        history: &history,
        dir_stack: &mut dir_stack,
        last_exit_code: 0,
        active_ui: crate::gfx::plugin::UiPluginId::MacOs,
        active_theme: crate::gfx::color::Theme::Dark,
        summary: &summary,
    };
    let run_cli = |c: &mut crate::shell_compat::ShellContext<'_>, prog: &str, args: &[&str]| {
        let owned: Vec<String> = args.iter().map(|s| String::from(*s)).collect();
        crate::shell_compat::macos_cli::dispatch(prog, &owned, None, c)
    };
    let brew_ok = run_cli(&mut ctx, "brew", &["doctor"])
        .map(|r| {
            r.exit_code == 0
                && r.lines
                    .iter()
                    .any(|(l, _)| l.contains("Your system is ready to brew."))
        })
        .unwrap_or(false);
    let open_apps_ok = [
        ("Passwords", 7usize),
        ("Reminders", 12usize),
        ("Clock", 12usize),
        ("Freeform", 3usize),
        ("Time Machine", 0usize),
        ("iPhone Mirroring", 8usize),
        ("Code Studio", 1usize),
    ]
    .iter()
    .all(|(name, idx)| {
        run_cli(&mut ctx, "open", &["-a", name])
            .map(|r| r.exit_code == 0 && r.action == crate::shell::ShellAction::OpenApp(*idx))
            .unwrap_or(false)
    });
    let osa_ok = run_cli(
        &mut ctx,
        "osascript",
        &["-e", "tell application \"System Events\" to get every window"],
    )
    .map(|r| r.exit_code == 0 && r.lines.iter().any(|(l, _)| l.contains("Finder")))
    .unwrap_or(false);
    let brew_open_ok = brew_ok && open_apps_ok && osa_ok;

    let all_ok = tcp_epoll_ok && udp_ok && sockopt_ok && brew_open_ok;
    if all_ok {
        serial_println!(
            "[wmos] posix_inet_epoll_brew_v92 selftest ok tcp_epoll=ok udp=ok sockopt=ok brew_open=ok"
        );
    } else {
        serial_println!(
            "[wmos] posix_inet_epoll_brew_v92 selftest fail tcp_epoll={} udp={} sockopt={} brew_open={}",
            tcp_epoll_ok,
            udp_ok,
            sockopt_ok,
            brew_open_ok
        );
    }
    all_ok
}
