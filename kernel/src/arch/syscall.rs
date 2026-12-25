//! Ring-3 `syscall`/`sysret` Linux-compatible ABI + SSE2/x87 enablement + `SandboxPolicy` quotas.

use alloc::string::String;
use alloc::vec::Vec;
use core::arch::{asm, global_asm};
use core::cell::UnsafeCell;
use core::ptr::{copy_nonoverlapping, write_bytes};
use core::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

use crate::arch::{apic, cpu, pit, rtc};
use crate::auth;
use crate::fs;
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
const SYS_SCHED_YIELD: u64 = 24;
const SYS_MREMAP: u64 = 25;
const SYS_MADVISE: u64 = 28;
const SYS_DUP: u64 = 32;
const SYS_DUP2: u64 = 33;
const SYS_GETPID: u64 = 39;
const SYS_SOCKET: u64 = 41;
const SYS_CONNECT: u64 = 42;
const SYS_ACCEPT: u64 = 43;
const SYS_SENDTO: u64 = 44;
const SYS_RECVFROM: u64 = 45;
const SYS_BIND: u64 = 49;
const SYS_LISTEN: u64 = 50;
const SYS_SOCKETPAIR: u64 = 53;
const SYS_CLONE: u64 = 56;
const SYS_FORK: u64 = 57;
const SYS_EXIT: u64 = 60;
const SYS_WAIT4: u64 = 61;
const SYS_KILL: u64 = 62;
const SYS_UNAME: u64 = 63;
const SYS_FCNTL: u64 = 72;
const SYS_GETCWD: u64 = 79;
const SYS_RENAME: u64 = 82;
const SYS_MKDIR: u64 = 83;
const SYS_RMDIR: u64 = 84;
const SYS_UNLINK: u64 = 87;
const SYS_READLINK: u64 = 89;
const SYS_CHMOD: u64 = 90;
const SYS_FCHMOD: u64 = 91;
const SYS_GETTIMEOFDAY_OR_LEGACY_UPTIME: u64 = 96;
const SYS_GETRLIMIT: u64 = 97;
const SYS_SYSINFO: u64 = 99;
const SYS_GETUID: u64 = 102;
const SYS_GETGID: u64 = 104;
const SYS_GETEUID: u64 = 107;
const SYS_GETEGID: u64 = 108;
const SYS_GETPPID: u64 = 110;
const SYS_SIGALTSTACK: u64 = 131;
const SYS_ARCH_PRCTL: u64 = 158;
const SYS_GETTID: u64 = 186;
const SYS_TKILL: u64 = 200;
const SYS_FUTEX: u64 = 202;
const SYS_SCHED_GETAFFINITY: u64 = 204;
const SYS_EPOLL_CREATE: u64 = 213;
const SYS_GETDENTS64: u64 = 217;
const SYS_SET_TID_ADDRESS: u64 = 218;
const SYS_CLOCK_GETTIME: u64 = 228;
const SYS_EXIT_GROUP: u64 = 231;
const SYS_EPOLL_WAIT: u64 = 232;
const SYS_EPOLL_CTL: u64 = 233;
const SYS_TGKILL: u64 = 234;
const SYS_OPENAT: u64 = 257;
const SYS_MKDIRAT: u64 = 258;
const SYS_NEWFSTATAT: u64 = 262;
const SYS_UNLINKAT: u64 = 263;
const SYS_READLINKAT: u64 = 267;
const SYS_FACCESSAT: u64 = 269;
const SYS_PPOLL: u64 = 271;
const SYS_SET_ROBUST_LIST: u64 = 273;
const SYS_EPOLL_PWAIT: u64 = 281;
const SYS_ACCEPT4: u64 = 288;
const SYS_EPOLL_CREATE1: u64 = 291;
const SYS_PIPE2: u64 = 293;
const SYS_PRLIMIT64: u64 = 302;
const SYS_SCHED_GETCPU: u64 = 309;
const SYS_GETRANDOM: u64 = 318;
const SYS_STATX: u64 = 332;
const SYS_RSEQ: u64 = 334;
const SYS_WMOS_SPAWN: u64 = 450;
const SYS_WMOS_WIN_OPEN: u64 = 510;
const SYS_WMOS_WIN_PRESENT: u64 = 511;
const SYS_WMOS_WIN_POLL: u64 = 512;
const SYS_WMOS_WIN_CLOSE: u64 = 513;
const SYS_WMOS_CLIPBOARD: u64 = 514;
const SYS_WMOS_WIN_IME: u64 = 515;

const AF_UNIX: u64 = 1;
const POLLIN: u16 = 0x0001;
const POLLOUT: u16 = 0x0004;
const POLLHUP: u16 = 0x0010;
const EPOLL_CTL_ADD: u64 = 1;
const EPOLL_CTL_DEL: u64 = 2;
const EPOLL_CTL_MOD: u64 = 3;
const CLONE_VM: u64 = 0x0000_0100;
const CLONE_SETTLS: u64 = 0x0008_0000;
const EAFNOSUPPORT: i64 = -97;
const EADDRINUSE: i64 = -98;
const ECONNREFUSED: i64 = -111;
const ENOTCONN: i64 = -107;

const ARCH_SET_FS: u64 = 0x1002;
const ARCH_GET_FS: u64 = 0x1003;

const PROT_WRITE: u64 = 0x2;
const PROT_EXEC: u64 = 0x4;
const MAP_FIXED: u64 = 0x10;
const MAP_ANONYMOUS: u64 = 0x20;

const ENOENT: i64 = -2;
const ESRCH: i64 = -3;
const EBADF: i64 = -9;
const ECHILD: i64 = -10;
const EAGAIN: i64 = -11;
const ENOMEM: i64 = -12;
const EFAULT: i64 = -14;
const EEXIST: i64 = -17;
const ENOTDIR: i64 = -20;
const EISDIR: i64 = -21;
const EINVAL: i64 = -22;
const ENOTTY: i64 = -25;
const EPIPE: i64 = -32;
const ENOSYS: i64 = -38;
const ENOTEMPTY: i64 = -39;

const PAGE_SIZE: u64 = 4096;
const USER_ADDR_LIMIT: u64 = 0x0000_7FFF_FFFF_0000;
const USER_MMAP_BASE: u64 = 0x0000_2000_0000;
const USER_MAX_DYNAMIC_BYTES: u64 = 64 * 1024 * 1024;
const SYSCALL_STACK_SIZE: usize = 32 * 1024;
const MAX_NEST_DEPTH: usize = 4;
const MAX_USER_STDOUT_BYTES: usize = 256 * 1024;
const MAX_OPEN_FDS: usize = 32;
const MAX_PIPE_BYTES: usize = 65536;
const MAX_WRITE_FILE_BYTES: usize = 24 * 1024 * 1024;
const O_WRONLY: u64 = 0x1;
const O_RDWR: u64 = 0x2;
const O_CREAT: u64 = 0x40;
const O_TRUNC: u64 = 0x200;
const O_APPEND: u64 = 0x400;
const O_DIRECTORY: u64 = 0x10000;
const AT_REMOVEDIR: u64 = 0x200;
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

#[repr(C, align(16))]
struct SyscallStack([u8; SYSCALL_STACK_SIZE]);

struct SyncCell<T>(UnsafeCell<T>);
unsafe impl<T> Sync for SyncCell<T> {}

static SYSCALL_STACKS: [SyncCell<SyscallStack>; MAX_NEST_DEPTH] = [
    SyncCell(UnsafeCell::new(SyscallStack([0; SYSCALL_STACK_SIZE]))),
    SyncCell(UnsafeCell::new(SyscallStack([0; SYSCALL_STACK_SIZE]))),
    SyncCell(UnsafeCell::new(SyscallStack([0; SYSCALL_STACK_SIZE]))),
    SyncCell(UnsafeCell::new(SyscallStack([0; SYSCALL_STACK_SIZE]))),
];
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
    Buffer(Vec<u8>),
    WriteFile { path: String, buf: Vec<u8> },
    Dir { entries: Vec<(String, u8)> },
    DevNull,
    DevRandom,
    PipeRead(usize),
    PipeWrite(usize),
    UnixSocket(usize),
    Epoll(usize),
    StdoutDup,
}

#[derive(Clone)]
struct OpenFile {
    kind: OpenFileKind,
    pos: usize,
}

struct PipeChannel {
    buf: Vec<u8>,
    read_pos: usize,
    readers: usize,
    writers: usize,
}

struct UnixSocket {
    bound_path: Option<String>,
    listening: bool,
    pending: Vec<usize>,
    peer: Option<usize>,
    rx_buf: Vec<u8>,
    rx_pos: usize,
    closed: bool,
}

struct EpollEntry {
    fd: i32,
    events: u32,
    data: u64,
}

pub(crate) struct UserRuntime {
    pub pid: u32,
    pub ppid: u32,
    pub app_id: String,
    pub active_tid: u32,
    pub next_tid: u32,
    pub in_thread: bool,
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
    files: [Option<OpenFile>; MAX_OPEN_FDS],
    pipes: Vec<PipeChannel>,
    unix_socks: Vec<UnixSocket>,
    epolls: Vec<Vec<EpollEntry>>,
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
            active_tid: pid,
            next_tid: pid.saturating_add(1),
            in_thread: false,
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
            files: [const { None }; MAX_OPEN_FDS],
            pipes: Vec::new(),
            unix_socks: Vec::new(),
            epolls: Vec::new(),
            vmas: Vec::new(),
            signals: crate::user::signal::SignalState::new(),
            demand_faults: 0,
            log_stdout,
        }
    }

    pub(crate) fn finish_and_take_stdout(&mut self) -> String {
        for fd_slot in self.files.iter_mut() {
            if let Some(OpenFile { kind: OpenFileKind::WriteFile { path, buf }, .. }) = fd_slot.take() {
                let _ = fs::write(&path, &buf);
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

.global enter_user_thread_trampoline
enter_user_thread_trampoline:
    push rbp
    push rbx
    push r12
    push r13
    push r14
    push r15
    mov [rip + KERNEL_SAVE_RSP], rsp

    mov rbx, [rdx + 88]
    mov rbp, [rdx + 96]
    mov r12, [rdx + 80]
    mov r13, [rdx + 72]
    mov r14, [rdx + 64]
    mov r15, [rdx + 56]
    xor rax, rax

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
    fn enter_user_thread_trampoline(child_rip: u64, child_rsp: u64, regs_ptr: u64) -> i64;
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

pub(crate) unsafe fn fx_save(fx_ptr: *mut u8) {
    unsafe {
        asm!("fxsave [{ptr}]", ptr = in(reg) fx_ptr, options(nostack, preserves_flags));
    }
}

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
        if addr >= USER_ADDR_LIMIT || vmm::translate(addr & !0xFFF).is_none() {
            return None;
        }
        let b = unsafe { *(addr as *const u8) };
        if b == 0 {
            return Some(String::from_utf8_lossy(&out).into_owned());
        }
        out.push(b);
    }
    None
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
    if fd == 1 || fd == 2 {
        emit_user_stdout(rt, slice);
        return max_write as i64;
    }
    if fd < 3 || (fd as usize) >= 3 + MAX_OPEN_FDS {
        return EBADF;
    }
    let slot = (fd as usize) - 3;
    match &mut rt.files[slot] {
        Some(OpenFile { kind: OpenFileKind::StdoutDup, .. }) => {
            emit_user_stdout(rt, slice);
            max_write as i64
        }
        Some(OpenFile { kind: OpenFileKind::DevNull, .. }) => max_write as i64,
        Some(OpenFile { kind: OpenFileKind::WriteFile { buf, .. }, pos }) => {
            let end = (*pos).saturating_add(slice.len());
            if end > MAX_WRITE_FILE_BYTES {
                return ENOMEM;
            }
            if end > buf.len() {
                buf.resize(end, 0);
            }
            buf[*pos..end].copy_from_slice(slice);
            *pos = end;
            slice.len() as i64
        }
        Some(OpenFile { kind: OpenFileKind::PipeWrite(pid), .. }) => {
            let pid = *pid;
            if let Some(ch) = rt.pipes.get_mut(pid) {
                if ch.readers == 0 {
                    return EPIPE;
                }
                let avail_cap = MAX_PIPE_BYTES.saturating_sub(ch.buf.len().saturating_sub(ch.read_pos));
                let take = slice.len().min(avail_cap);
                ch.buf.extend_from_slice(&slice[..take]);
                take as i64
            } else {
                EBADF
            }
        }
        Some(OpenFile { kind: OpenFileKind::UnixSocket(sid), .. }) => {
            let sid = *sid;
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
    if fd == 0 {
        if rt.stdin_pos >= rt.stdin.len() {
            return 0;
        }
        let avail = (rt.stdin.len() - rt.stdin_pos).min(dst.len());
        dst[..avail].copy_from_slice(&rt.stdin[rt.stdin_pos..rt.stdin_pos + avail]);
        rt.stdin_pos += avail;
        return avail as i64;
    }
    if fd < 3 || (fd as usize) >= 3 + MAX_OPEN_FDS {
        return EBADF;
    }
    let slot = (fd as usize) - 3;
    let is_rand = matches!(rt.files[slot], Some(OpenFile { kind: OpenFileKind::DevRandom, .. }));
    if is_rand {
        let mut i = 0usize;
        while i < dst.len() {
            let r = rt.next_rand64().to_le_bytes();
            let take = (dst.len() - i).min(8);
            dst[i..i + take].copy_from_slice(&r[..take]);
            i += take;
        }
        return dst.len() as i64;
    }
    let pipe_id_opt = match &rt.files[slot] {
        Some(OpenFile { kind: OpenFileKind::PipeRead(pid), .. }) => Some(*pid),
        _ => None,
    };
    if let Some(pid) = pipe_id_opt {
        if let Some(ch) = rt.pipes.get_mut(pid) {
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
            return take as i64;
        }
        return EBADF;
    }
    let sock_id_opt = match &rt.files[slot] {
        Some(OpenFile { kind: OpenFileKind::UnixSocket(sid), .. }) => Some(*sid),
        _ => None,
    };
    if let Some(sid) = sock_id_opt {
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
            return take as i64;
        }
        return EBADF;
    }
    match &mut rt.files[slot] {
        Some(OpenFile { kind: OpenFileKind::Dir { .. }, .. }) => EISDIR,
        Some(OpenFile { kind: OpenFileKind::DevNull, .. }) => 0,
        Some(OpenFile { kind: OpenFileKind::Buffer(buf), pos })
        | Some(OpenFile { kind: OpenFileKind::WriteFile { buf, .. }, pos }) => {
            if *pos >= buf.len() {
                return 0;
            }
            let avail = (buf.len() - *pos).min(dst.len());
            dst[..avail].copy_from_slice(&buf[*pos..*pos + avail]);
            *pos += avail;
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
    if fd < 3 || (fd as usize) >= 3 + MAX_OPEN_FDS {
        return EBADF;
    }
    let slot = (fd as usize) - 3;
    let dst = unsafe { core::slice::from_raw_parts_mut(ptr as *mut u8, max_read as usize) };
    match &rt.files[slot] {
        Some(OpenFile { kind: OpenFileKind::Buffer(buf), .. })
        | Some(OpenFile { kind: OpenFileKind::WriteFile { buf, .. }, .. }) => {
            let start = off as usize;
            if start >= buf.len() {
                return 0;
            }
            let avail = (buf.len() - start).min(dst.len());
            dst[..avail].copy_from_slice(&buf[start..start + avail]);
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
    if fd < 3 || (fd as usize) >= 3 + MAX_OPEN_FDS {
        return EBADF;
    }
    let slot = (fd as usize) - 3;
    let slice = unsafe { core::slice::from_raw_parts(ptr as *const u8, max_write as usize) };
    match &mut rt.files[slot] {
        Some(OpenFile { kind: OpenFileKind::WriteFile { buf, .. }, .. }) => {
            let start = off as usize;
            let end = start.saturating_add(slice.len());
            if end > MAX_WRITE_FILE_BYTES {
                return ENOMEM;
            }
            if end > buf.len() {
                buf.resize(end, 0);
            }
            buf[start..end].copy_from_slice(slice);
            slice.len() as i64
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

fn check_tcc_file_access(app_id: &str, norm: &str) -> bool {
    let is_system_rt = norm.starts_with("disk/lib/")
        || norm.starts_with("disk/sdk/")
        || norm.starts_with("disk/bin/")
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

fn handle_sys_open_path(rt: &mut UserRuntime, path_ptr: u64, flags: u64, allow_write: bool) -> i64 {
    let Some(raw_path) = read_user_cstr(path_ptr, 256) else {
        return EFAULT;
    };
    let wants_write = (flags & (O_WRONLY | O_RDWR | O_CREAT | O_TRUNC | O_APPEND)) != 0;
    let has_creat = (flags & O_CREAT) != 0;
    let is_append = (flags & O_APPEND) != 0;
    let mut init_pos = 0usize;
    let kind = if raw_path == "/dev/null" {
        OpenFileKind::DevNull
    } else if raw_path == "/dev/urandom" || raw_path == "/dev/random" {
        OpenFileKind::DevRandom
    } else if wants_write {
        if !allow_write {
            return EACCES;
        }
        let Some(norm) = resolve_user_path(&raw_path) else {
            return EINVAL;
        };
        if norm.is_empty() {
            return EINVAL;
        }
        if !check_tcc_file_access(&rt.app_id, &norm) {
            return EACCES;
        }
        let initial = if (flags & O_TRUNC) != 0 {
            if !has_creat && fs::file_size(&norm).is_none() {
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
        OpenFileKind::WriteFile {
            path: norm,
            buf: initial,
        }
    } else {
        let Some(norm) = resolve_user_path(&raw_path) else {
            return ENOENT;
        };
        if !norm.is_empty() && !check_tcc_file_access(&rt.app_id, &norm) {
            return EACCES;
        }
        if norm.is_empty() || fs::is_dir(&norm) {
            OpenFileKind::Dir {
                entries: collect_dir_entries(&norm),
            }
        } else if (flags & O_DIRECTORY) != 0 {
            return if fs::file_size(&norm).is_some() {
                ENOTDIR
            } else {
                ENOENT
            };
        } else if let Some(data) = fs::read(&norm) {
            OpenFileKind::Buffer(data)
        } else {
            return ENOENT;
        }
    };
    for (i, slot) in rt.files.iter_mut().enumerate() {
        if slot.is_none() {
            *slot = Some(OpenFile { kind, pos: init_pos });
            return (i + 3) as i64;
        }
    }
    ENOMEM
}

fn write_linux_stat(buf_ptr: u64, mode: u32, size: u64) -> i64 {
    if !verify_user_range(buf_ptr, 144, 144) {
        return EFAULT;
    }
    unsafe {
        write_bytes(buf_ptr as *mut u8, 0, 144);
        *(buf_ptr as *mut u64) = 1; // st_dev
        *((buf_ptr + 8) as *mut u64) = 1; // st_ino
        *((buf_ptr + 16) as *mut u64) = 1; // st_nlink
        *((buf_ptr + 24) as *mut u32) = mode; // st_mode
        *((buf_ptr + 48) as *mut i64) = size as i64; // st_size
        *((buf_ptr + 56) as *mut i64) = 4096; // st_blksize
        *((buf_ptr + 64) as *mut i64) = ((size + 511) / 512) as i64; // st_blocks
    }
    0
}

fn handle_sys_fstat(rt: &UserRuntime, fd: u64, stat_ptr: u64) -> i64 {
    if fd <= 2 {
        return write_linux_stat(stat_ptr, 0o020666, 0); // S_IFCHR
    }
    let idx = (fd as usize).saturating_sub(3);
    if idx >= MAX_OPEN_FDS {
        return EBADF;
    }
    match &rt.files[idx] {
        Some(OpenFile { kind: OpenFileKind::Buffer(b), .. }) => {
            write_linux_stat(stat_ptr, 0o100444, b.len() as u64)
        }
        Some(OpenFile { kind: OpenFileKind::WriteFile { buf, .. }, .. }) => {
            write_linux_stat(stat_ptr, 0o100644, buf.len() as u64)
        }
        Some(OpenFile { kind: OpenFileKind::Dir { .. }, .. }) => {
            write_linux_stat(stat_ptr, 0o040755, 0)
        }
        Some(_) => write_linux_stat(stat_ptr, 0o020666, 0),
        None => EBADF,
    }
}

fn handle_sys_stat_path(path_ptr: u64, stat_ptr: u64) -> i64 {
    let Some(raw) = read_user_cstr(path_ptr, 256) else {
        return EFAULT;
    };
    if raw == "/dev/null" || raw == "/dev/urandom" || raw == "/dev/random" {
        return write_linux_stat(stat_ptr, 0o020666, 0);
    }
    let Some(norm) = resolve_user_path(&raw) else {
        return ENOENT;
    };
    if norm.is_empty() || fs::is_dir(&norm) {
        return write_linux_stat(stat_ptr, 0o040755, 0);
    }
    if let Some(sz) = fs::file_size(&norm) {
        return write_linux_stat(stat_ptr, 0o100644, sz as u64);
    }
    ENOENT
}

fn handle_sys_access_path(path_ptr: u64) -> i64 {
    let Some(raw) = read_user_cstr(path_ptr, 256) else {
        return EFAULT;
    };
    let Some(norm) = resolve_user_path(&raw) else {
        return ENOENT;
    };
    if norm.is_empty() || fs::is_dir(&norm) || fs::file_size(&norm).is_some() {
        0
    } else {
        ENOENT
    }
}

fn handle_sys_unlink_path(app_id: &str, path_ptr: u64, allow_write: bool) -> i64 {
    if !allow_write {
        return EACCES;
    }
    let Some(raw) = read_user_cstr(path_ptr, 256) else {
        return EFAULT;
    };
    let Some(norm) = resolve_user_path(&raw) else {
        return ENOENT;
    };
    if norm.is_empty() {
        return EINVAL;
    }
    if !check_tcc_file_access(app_id, &norm) {
        return EACCES;
    }
    match fs::remove(&norm) {
        Ok(()) => 0,
        Err(_) => ENOENT,
    }
}

fn handle_sys_rename_path(app_id: &str, old_ptr: u64, new_ptr: u64, allow_write: bool) -> i64 {
    if !allow_write {
        return EACCES;
    }
    let Some(old_raw) = read_user_cstr(old_ptr, 256) else {
        return EFAULT;
    };
    let Some(new_raw) = read_user_cstr(new_ptr, 256) else {
        return EFAULT;
    };
    let (Some(old_norm), Some(new_norm)) = (resolve_user_path(&old_raw), resolve_user_path(&new_raw)) else {
        return EINVAL;
    };
    if old_norm.is_empty() || new_norm.is_empty() {
        return EINVAL;
    }
    if !check_tcc_file_access(app_id, &old_norm) || !check_tcc_file_access(app_id, &new_norm) {
        return EACCES;
    }
    match fs::rename(&old_norm, &new_norm) {
        Ok(()) => 0,
        Err(_) => ENOENT,
    }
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

fn handle_sys_mkdir_path(app_id: &str, path_ptr: u64, allow_write: bool) -> i64 {
    if !allow_write {
        return EACCES;
    }
    let Some(raw) = read_user_cstr(path_ptr, 256) else {
        return EFAULT;
    };
    let Some(norm) = resolve_user_path(&raw) else {
        return EINVAL;
    };
    if norm.is_empty() {
        return EEXIST;
    }
    if !check_tcc_file_access(app_id, &norm) {
        return EACCES;
    }
    if fs::is_dir(&norm) || fs::file_size(&norm).is_some() {
        return EEXIST;
    }
    match fs::mkdir(&norm) {
        Ok(()) => 0,
        Err("Read-only kiosk mode") => EACCES,
        Err("File exists at path") => EEXIST,
        Err(_) => ENOENT,
    }
}

fn handle_sys_rmdir_path(app_id: &str, path_ptr: u64, allow_write: bool) -> i64 {
    if !allow_write {
        return EACCES;
    }
    let Some(raw) = read_user_cstr(path_ptr, 256) else {
        return EFAULT;
    };
    let Some(norm) = resolve_user_path(&raw) else {
        return ENOENT;
    };
    if norm.is_empty() {
        return EINVAL;
    }
    if !check_tcc_file_access(app_id, &norm) {
        return EACCES;
    }
    match fs::rmdir(&norm) {
        Ok(()) => 0,
        Err("Directory not empty") => ENOTEMPTY,
        Err("Directory not found") => ENOENT,
        Err(_) => EINVAL,
    }
}

fn handle_sys_getdents64(rt: &mut UserRuntime, fd: u64, dirp: u64, count: u64) -> i64 {
    if fd < 3 || (fd as usize) >= 3 + MAX_OPEN_FDS {
        return EBADF;
    }
    if count == 0 {
        return 0;
    }
    let max_bytes = count.min(65536);
    if !verify_user_write_range(dirp, max_bytes, 65536) {
        return EFAULT;
    }
    let slot = (fd as usize) - 3;
    let Some(OpenFile { kind: OpenFileKind::Dir { entries }, pos }) = &mut rt.files[slot] else {
        return ENOTDIR;
    };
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
        let base = (dirp as usize + written) as *mut u8;
        let next_pos = *pos + 1;
        unsafe {
            write_bytes(base, 0, reclen);
            (base as *mut u64).write_unaligned(next_pos as u64);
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
    let idx = (fd as usize).saturating_sub(3);
    if fd < 3 || idx >= MAX_OPEN_FDS {
        return EBADF;
    }
    let (buf_len, pos) = match &mut rt.files[idx] {
        Some(OpenFile { kind: OpenFileKind::Buffer(buf), pos }) => (buf.len(), pos),
        Some(OpenFile { kind: OpenFileKind::WriteFile { buf, .. }, pos }) => (buf.len(), pos),
        _ => return EBADF,
    };
    let base: i64 = match whence {
        0 => 0,
        1 => *pos as i64,
        2 => buf_len as i64,
        _ => return EINVAL,
    };
    let next = base.saturating_add(offset);
    if next < 0 {
        return EINVAL;
    }
    *pos = (next as usize).min(buf_len);
    *pos as i64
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
        if fd < 3 || (fd as usize) >= 3 + MAX_OPEN_FDS {
            return EBADF;
        }
        let src_bytes: Vec<u8> = match &rt.files[(fd as usize) - 3] {
            Some(OpenFile { kind: OpenFileKind::Buffer(buf), .. }) => buf.clone(),
            Some(OpenFile { kind: OpenFileKind::WriteFile { buf, .. }, .. }) => buf.clone(),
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
    if !is_fixed && aligned_len >= 4 * PAGE_SIZE && rt.vmas.len() < 64 {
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
    if len == 0 || (addr & (PAGE_SIZE - 1)) != 0 || addr >= USER_ADDR_LIMIT {
        return EINVAL;
    }
    let aligned = (len + PAGE_SIZE - 1) & !(PAGE_SIZE - 1);
    let end = addr.saturating_add(aligned);
    let writable = (prot & PROT_WRITE) != 0;
    let executable = (prot & PROT_EXEC) != 0;
    for v in &mut rt.vmas {
        if v.start < end && v.end > addr {
            v.writable = writable;
            v.executable = executable;
        }
    }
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
    rt.vmas.retain(|v| v.end <= addr || v.start >= end);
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
    if !verify_user_range(ts_ptr, 16, 16) {
        return EFAULT;
    }
    let ticks = pit::ticks();
    let (sec, nsec) = match clk_id {
        0 => {
            // CLOCK_REALTIME backed by real hardware CMOS RTC
            let s = rtc::unix_timestamp();
            let ns = ((ticks % pit::HZ) * 1_000_000_000 / pit::HZ) as i64;
            (s, ns)
        }
        _ => {
            // CLOCK_MONOTONIC backed by 100 Hz PIT
            let s = (ticks / pit::HZ) as i64;
            let ns = ((ticks % pit::HZ) * 1_000_000_000 / pit::HZ) as i64;
            (s, ns)
        }
    };
    unsafe {
        *(ts_ptr as *mut i64) = sec;
        *((ts_ptr + 8) as *mut i64) = nsec;
    }
    0
}

fn handle_sys_gettimeofday(tv_ptr: u64) -> i64 {
    if !verify_user_range(tv_ptr, 16, 16) {
        return EFAULT;
    }
    let ticks = pit::ticks();
    let sec = rtc::unix_timestamp();
    let usec = ((ticks % pit::HZ) * 1_000_000 / pit::HZ) as i64;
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

fn close_fd_slot(rt: &mut UserRuntime, fd: u64) {
    if fd >= 3 && (fd as usize) < 3 + MAX_OPEN_FDS {
        if let Some(old) = rt.files[(fd as usize) - 3].take() {
            match old.kind {
                OpenFileKind::WriteFile { path, buf } => {
                    let _ = fs::write(&path, &buf);
                }
                OpenFileKind::PipeRead(pid) => {
                    if let Some(ch) = rt.pipes.get_mut(pid) {
                        ch.readers = ch.readers.saturating_sub(1);
                    }
                }
                OpenFileKind::PipeWrite(pid) => {
                    if let Some(ch) = rt.pipes.get_mut(pid) {
                        ch.writers = ch.writers.saturating_sub(1);
                    }
                }
                OpenFileKind::UnixSocket(sid) => {
                    if let Some(s) = rt.unix_socks.get_mut(sid) {
                        s.closed = true;
                        s.listening = false;
                        s.bound_path = None;
                    }
                }
                _ => {}
            }
        }
    }
}

fn handle_sys_pipe(rt: &mut UserRuntime, fds_ptr: u64) -> i64 {
    if !verify_user_range(fds_ptr, 8, 8) {
        return EFAULT;
    }
    let pipe_id = rt.pipes.len();
    rt.pipes.push(PipeChannel {
        buf: Vec::new(),
        read_pos: 0,
        readers: 1,
        writers: 1,
    });
    let Some(rfd) = alloc_fd_slot(
        rt,
        OpenFile {
            kind: OpenFileKind::PipeRead(pipe_id),
            pos: 0,
        },
    ) else {
        rt.pipes.pop();
        return ENOMEM;
    };
    let Some(wfd) = alloc_fd_slot(
        rt,
        OpenFile {
            kind: OpenFileKind::PipeWrite(pipe_id),
            pos: 0,
        },
    ) else {
        close_fd_slot(rt, rfd as u64);
        rt.pipes.pop();
        return ENOMEM;
    };
    unsafe {
        *(fds_ptr as *mut i32) = rfd as i32;
        *((fds_ptr + 4) as *mut i32) = wfd as i32;
    }
    0
}

fn clone_fd_entry(rt: &mut UserRuntime, oldfd: u64) -> Option<OpenFile> {
    if oldfd == 1 || oldfd == 2 {
        return Some(OpenFile {
            kind: OpenFileKind::StdoutDup,
            pos: 0,
        });
    }
    if oldfd < 3 || (oldfd as usize) >= 3 + MAX_OPEN_FDS {
        return None;
    }
    let cloned = rt.files[(oldfd as usize) - 3].clone()?;
    match cloned.kind {
        OpenFileKind::PipeRead(pid) => {
            if let Some(ch) = rt.pipes.get_mut(pid) {
                ch.readers = ch.readers.saturating_add(1);
            }
        }
        OpenFileKind::PipeWrite(pid) => {
            if let Some(ch) = rt.pipes.get_mut(pid) {
                ch.writers = ch.writers.saturating_add(1);
            }
        }
        _ => {}
    }
    Some(cloned)
}

fn handle_sys_dup(rt: &mut UserRuntime, oldfd: u64) -> i64 {
    let Some(cloned) = clone_fd_entry(rt, oldfd) else {
        return EBADF;
    };
    match alloc_fd_slot(rt, cloned) {
        Some(newfd) => newfd as i64,
        None => ENOMEM,
    }
}

fn handle_sys_dup2(rt: &mut UserRuntime, oldfd: u64, newfd: u64) -> i64 {
    if oldfd == newfd {
        return newfd as i64;
    }
    if newfd < 3 || (newfd as usize) >= 3 + MAX_OPEN_FDS {
        return EBADF;
    }
    let Some(cloned) = clone_fd_entry(rt, oldfd) else {
        return EBADF;
    };
    close_fd_slot(rt, newfd);
    rt.files[(newfd as usize) - 3] = Some(cloned);
    newfd as i64
}

fn handle_sys_wait4(rt: &UserRuntime, target_pid: i32, status_ptr: u64) -> i64 {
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
    pid as i64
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
        let fields: [&[u8]; 5] = [b"Linux", b"wmos-mac", b"6.1.0-wmos", b"WMOS v74.0.0", b"x86_64"];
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
    if fd == 0 {
        return if rt.stdin_pos < rt.stdin.len() { POLLIN } else { 0 };
    }
    if fd == 1 || fd == 2 {
        return POLLOUT;
    }
    let idx = (fd as usize).saturating_sub(3);
    let Some(ref f) = rt.files.get(idx).and_then(|s| s.as_ref()) else {
        return 0;
    };
    match &f.kind {
        OpenFileKind::PipeRead(pid) => {
            if let Some(ch) = rt.pipes.get(*pid) {
                let mut m = 0u16;
                if ch.read_pos < ch.buf.len() {
                    m |= POLLIN;
                }
                if ch.writers == 0 {
                    m |= POLLHUP;
                }
                m
            } else {
                0
            }
        }
        OpenFileKind::PipeWrite(pid) => {
            if let Some(ch) = rt.pipes.get(*pid) {
                if ch.readers == 0 {
                    POLLHUP
                } else if ch.buf.len().saturating_sub(ch.read_pos) < MAX_PIPE_BYTES {
                    POLLOUT
                } else {
                    0
                }
            } else {
                0
            }
        }
        OpenFileKind::UnixSocket(sid) => {
            if let Some(s) = rt.unix_socks.get(*sid) {
                let mut m = 0u16;
                if s.rx_pos < s.rx_buf.len() || (s.listening && !s.pending.is_empty()) {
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
        OpenFileKind::Buffer(buf) => {
            if f.pos < buf.len() { POLLIN } else { 0 }
        }
        OpenFileKind::WriteFile { .. } | OpenFileKind::StdoutDup | OpenFileKind::DevNull => POLLOUT,
        OpenFileKind::Dir { .. } | OpenFileKind::DevRandom => POLLIN,
        OpenFileKind::Epoll(_) => 0,
    }
}

fn handle_sys_socket(rt: &mut UserRuntime, domain: u64) -> i64 {
    if domain != AF_UNIX {
        return EAFNOSUPPORT;
    }
    let sid = new_unix_sock(rt);
    match alloc_fd_slot(
        rt,
        OpenFile {
            kind: OpenFileKind::UnixSocket(sid),
            pos: 0,
        },
    ) {
        Some(fd) => fd as i64,
        None => ENOMEM,
    }
}

fn handle_sys_socketpair(rt: &mut UserRuntime, domain: u64, sv_ptr: u64) -> i64 {
    if domain != AF_UNIX {
        return EAFNOSUPPORT;
    }
    if !verify_user_range(sv_ptr, 8, 8) {
        return EFAULT;
    }
    let s0 = new_unix_sock(rt);
    let s1 = new_unix_sock(rt);
    rt.unix_socks[s0].peer = Some(s1);
    rt.unix_socks[s1].peer = Some(s0);
    let Some(fd0) = alloc_fd_slot(rt, OpenFile { kind: OpenFileKind::UnixSocket(s0), pos: 0 }) else {
        return ENOMEM;
    };
    let Some(fd1) = alloc_fd_slot(rt, OpenFile { kind: OpenFileKind::UnixSocket(s1), pos: 0 }) else {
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
    let Some(path) = read_sockaddr_un_path(addr_ptr, addrlen) else {
        return EINVAL;
    };
    if fd < 3 || (fd as usize) >= 3 + MAX_OPEN_FDS {
        return EBADF;
    }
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

fn handle_sys_listen(rt: &mut UserRuntime, fd: u64) -> i64 {
    if fd < 3 || (fd as usize) >= 3 + MAX_OPEN_FDS {
        return EBADF;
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
    let Some(path) = read_sockaddr_un_path(addr_ptr, addrlen) else {
        return EINVAL;
    };
    if fd < 3 || (fd as usize) >= 3 + MAX_OPEN_FDS {
        return EBADF;
    }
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

fn handle_sys_accept(rt: &mut UserRuntime, fd: u64) -> i64 {
    if fd < 3 || (fd as usize) >= 3 + MAX_OPEN_FDS {
        return EBADF;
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
    match alloc_fd_slot(
        rt,
        OpenFile {
            kind: OpenFileKind::UnixSocket(acc_sid),
            pos: 0,
        },
    ) {
        Some(new_fd) => new_fd as i64,
        None => ENOMEM,
    }
}

fn handle_sys_poll(rt: &UserRuntime, fds_ptr: u64, nfds: u64) -> i64 {
    if nfds == 0 {
        return 0;
    }
    if nfds > 64 || !verify_user_range(fds_ptr, nfds * 8, 512) {
        return EFAULT;
    }
    let mut ready = 0i64;
    for i in 0..nfds {
        let base = fds_ptr + i * 8;
        let fd = unsafe { *(base as *const i32) };
        let events = unsafe { *((base + 4) as *const u16) };
        let mask = fd_ready_mask(rt, fd);
        let revents = (mask & events) | (mask & POLLHUP);
        unsafe {
            *((base + 6) as *mut u16) = revents;
        }
        if revents != 0 {
            ready += 1;
        }
    }
    ready
}

fn handle_sys_epoll_create(rt: &mut UserRuntime) -> i64 {
    let id = rt.epolls.len();
    rt.epolls.push(Vec::new());
    match alloc_fd_slot(rt, OpenFile { kind: OpenFileKind::Epoll(id), pos: 0 }) {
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

fn handle_sys_epoll_wait(rt: &UserRuntime, epfd: u64, events_ptr: u64, maxevents: i32) -> i64 {
    if maxevents <= 0 {
        return EINVAL;
    }
    let cap = (maxevents as u64).min(64);
    if !verify_user_range(events_ptr, cap * 12, 768) {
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
    let mut count = 0u64;
    for entry in list {
        if count >= cap {
            break;
        }
        let mask = fd_ready_mask(rt, entry.fd) as u32;
        let hit = (mask & entry.events) | (mask & (POLLHUP as u32));
        if hit != 0 {
            let dst = events_ptr + count * 12;
            unsafe {
                core::ptr::write_unaligned(dst as *mut u32, hit);
                core::ptr::write_unaligned((dst + 4) as *mut u64, entry.data);
            }
            count += 1;
        }
    }
    count as i64
}

fn handle_sys_futex(rt: &UserRuntime, uaddr: u64, op: u64, val: u32) -> i64 {
    if uaddr == 0 || !verify_user_range(uaddr, 4, 4) {
        return EFAULT;
    }
    let user_cr3 = unsafe { (*rt.user_space).pml4_phys() };
    let cmd = op & crate::user::futex::FUTEX_CMD_MASK;
    let cur = if cmd == crate::user::futex::FUTEX_WAIT {
        unsafe { core::ptr::read_volatile(uaddr as *const u32) }
    } else {
        0
    };
    crate::user::futex::futex_dispatch(user_cr3, uaddr, op, val, cur)
}

fn handle_sys_fork(rt: &mut UserRuntime, regs: &SyscallRegs) -> i64 {
    let depth = NEST_DEPTH.load(Ordering::Acquire);
    if depth >= MAX_NEST_DEPTH {
        return EAGAIN;
    }
    let Some(mut child_space) = (unsafe { (*rt.user_space).clone_cow() }) else {
        return ENOMEM;
    };
    let parent_cr3 = unsafe { (*rt.user_space).pml4_phys() };
    let child_cr3 = child_space.pml4_phys();
    let child_pid = proc::register_start(rt.pid, "fork-child");

    let mut child_rt = UserRuntime::new_for_process(
        child_pid,
        rt.pid,
        rt.uid,
        rt.gid,
        &mut child_space as *mut UserAddressSpace,
        rt.brk_base,
        &[],
        rt.log_stdout,
    );
    child_rt.app_id = rt.app_id.clone();
    child_rt.brk_cur = rt.brk_cur;
    child_rt.mmap_next = rt.mmap_next;
    child_rt.dynamic_mapped_bytes = rt.dynamic_mapped_bytes;
    child_rt.fs_base = rt.fs_base;
    child_rt.vmas = rt.vmas.clone();
    child_rt.signals = rt.signals;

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
        USER_RUNTIME_PTR.store(&mut child_rt as *mut UserRuntime as usize, Ordering::Release);
        wrmsr(IA32_FS_BASE, child_rt.fs_base);
        saved
    };

    let child_exit = unsafe {
        enter_user_fork_trampoline(
            regs.rcx,
            regs.user_rsp,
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
    drop(child_space);
    child_pid as i64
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
    tls_ptr: u64,
) -> i64 {
    if (flags & CLONE_VM) == 0 || child_stack < PAGE_SIZE || child_stack >= USER_ADDR_LIMIT {
        return EINVAL;
    }
    let depth = NEST_DEPTH.load(Ordering::Acquire);
    if depth >= MAX_NEST_DEPTH {
        return EAGAIN;
    }
    let child_tid = rt.next_tid;
    rt.next_tid = rt.next_tid.saturating_add(1);
    let prev_tid = rt.active_tid;
    let prev_in_thread = rt.in_thread;
    let prev_rt_fs_base = rt.fs_base;
    let user_cr3 = unsafe { (*rt.user_space).pml4_phys() };

    let (saved_kernel_rsp, saved_kernel_cr3, saved_stack_top, saved_user_rsp, saved_fs_base) =
        unsafe {
            let saved = (
                KERNEL_SAVE_RSP,
                KERNEL_CR3_VAL,
                SYSCALL_STACK_TOP,
                USER_RSP_SCRATCH,
                rdmsr(IA32_FS_BASE),
            );
            NEST_DEPTH.store(depth + 1, Ordering::Release);
            SYSCALL_STACK_TOP = (SYSCALL_STACKS[depth].0.get() as u64) + SYSCALL_STACK_SIZE as u64;
            KERNEL_CR3_VAL = user_cr3;
            if (flags & CLONE_SETTLS) != 0 && tls_ptr != 0 {
                rt.fs_base = tls_ptr;
                wrmsr(IA32_FS_BASE, tls_ptr);
            }
            saved
        };

    rt.active_tid = child_tid;
    rt.in_thread = true;
    let _child_exit = unsafe {
        enter_user_thread_trampoline(regs.rcx, child_stack, regs as *const SyscallRegs as u64)
    };
    rt.active_tid = prev_tid;
    rt.in_thread = prev_in_thread;
    rt.fs_base = prev_rt_fs_base;

    unsafe {
        KERNEL_SAVE_RSP = saved_kernel_rsp;
        KERNEL_CR3_VAL = saved_kernel_cr3;
        SYSCALL_STACK_TOP = saved_stack_top;
        USER_RSP_SCRATCH = saved_user_rsp;
        wrmsr(IA32_FS_BASE, saved_fs_base);
        NEST_DEPTH.store(depth, Ordering::Release);
    }
    child_tid as i64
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
        SYS_READ => handle_sys_read(rt, a1, a2, a3),
        SYS_WRITE => handle_sys_write(rt, a1, a2, a3),
        SYS_OPEN => handle_sys_open_path(rt, a1, a2, policy.allow_write),
        SYS_OPENAT => handle_sys_open_path(rt, a2, a3, policy.allow_write),
        SYS_CLOSE => {
            close_fd_slot(rt, a1);
            0
        }
        SYS_STAT | SYS_LSTAT => handle_sys_stat_path(a1, a2),
        SYS_FSTAT => handle_sys_fstat(rt, a1, a2),
        SYS_NEWFSTATAT => handle_sys_stat_path(a2, a3),
        SYS_POLL | SYS_PPOLL => handle_sys_poll(rt, a1, a2),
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
        SYS_SIGALTSTACK | SYS_SET_ROBUST_LIST => 0,
        SYS_IOCTL => ENOTTY,
        SYS_PREAD64 => handle_sys_pread64(rt, a1, a2, a3, a4 as i64),
        SYS_PWRITE64 => handle_sys_pwrite64(rt, a1, a2, a3, a4 as i64),
        SYS_READV => handle_sys_readv(rt, a1, a2, a3),
        SYS_WRITEV_OR_LEGACY_GETPID => {
            // Backwards compatibility: legacy user/hello.S calls syscall 20 with (0,0,0) for getpid,
            // while Linux musl libc calls syscall 20 with (fd>=1, iov_ptr!=0, iovcnt>0) for writev.
            if a1 >= 1 && a2 != 0 && a3 > 0 {
                handle_sys_writev(rt, a1, a2, a3)
            } else {
                rt.pid as i64
            }
        }
        SYS_ACCESS => handle_sys_access_path(a1),
        SYS_FACCESSAT => handle_sys_access_path(a2),
        SYS_UNLINK => handle_sys_unlink_path(&rt.app_id, a1, policy.allow_write),
        SYS_UNLINKAT => {
            if (a3 & AT_REMOVEDIR) != 0 {
                handle_sys_rmdir_path(&rt.app_id, a2, policy.allow_write)
            } else {
                handle_sys_unlink_path(&rt.app_id, a2, policy.allow_write)
            }
        }
        SYS_MKDIR => handle_sys_mkdir_path(&rt.app_id, a1, policy.allow_write),
        SYS_MKDIRAT => handle_sys_mkdir_path(&rt.app_id, a2, policy.allow_write),
        SYS_RMDIR => handle_sys_rmdir_path(&rt.app_id, a1, policy.allow_write),
        SYS_GETDENTS64 => handle_sys_getdents64(rt, a1, a2, a3),
        SYS_RENAME => handle_sys_rename_path(&rt.app_id, a1, a2, policy.allow_write),
        SYS_CHMOD | SYS_FCHMOD => 0,
        SYS_READLINK | SYS_READLINKAT => EINVAL,
        SYS_PIPE | SYS_PIPE2 => handle_sys_pipe(rt, a1),
        SYS_SCHED_YIELD => {
            task::yield_now();
            0
        }
        SYS_DUP => handle_sys_dup(rt, a1),
        SYS_DUP2 => handle_sys_dup2(rt, a1, a2),
        SYS_GETPID | SYS_SET_TID_ADDRESS => rt.pid as i64,
        SYS_GETTID => rt.active_tid as i64,
        SYS_SOCKET => handle_sys_socket(rt, a1),
        SYS_CONNECT => handle_sys_connect(rt, a1, a2, a3),
        SYS_ACCEPT | SYS_ACCEPT4 => handle_sys_accept(rt, a1),
        SYS_SENDTO => handle_sys_write(rt, a1, a2, a3),
        SYS_RECVFROM => handle_sys_read(rt, a1, a2, a3),
        SYS_BIND => handle_sys_bind(rt, a1, a2, a3),
        SYS_LISTEN => handle_sys_listen(rt, a1),
        SYS_SOCKETPAIR => handle_sys_socketpair(rt, a1, a4),
        SYS_CLONE => handle_sys_clone(rt, regs, a1, a2, a5),
        SYS_FORK => handle_sys_fork(rt, regs),
        SYS_EPOLL_CREATE | SYS_EPOLL_CREATE1 => handle_sys_epoll_create(rt),
        SYS_EPOLL_CTL => handle_sys_epoll_ctl(rt, a1, a2, a3 as i32, a4),
        SYS_EPOLL_WAIT | SYS_EPOLL_PWAIT => handle_sys_epoll_wait(rt, a1, a2, a3 as i32),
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
        SYS_WAIT4 => handle_sys_wait4(rt, a1 as i32, a2),
        SYS_KILL => handle_sys_kill(rt, regs, a1 as i32, a2 as u32),
        SYS_SCHED_GETCPU => {
            if a1 != 0 && verify_user_range(a1, 4, 4) {
                unsafe {
                    *(a1 as *mut u32) = apic::lapic_id();
                }
            }
            if a2 != 0 && verify_user_range(a2, 4, 4) {
                unsafe {
                    *(a2 as *mut u32) = 0;
                }
            }
            0
        }
        SYS_UNAME => handle_sys_uname(a1),
        SYS_FCNTL => 0,
        SYS_GETCWD => {
            if a2 < 2 || !verify_user_range(a1, 2, 4096) {
                return EFAULT;
            }
            unsafe {
                *(a1 as *mut u8) = b'/';
                *((a1 + 1) as *mut u8) = 0;
            }
            2
        }
        SYS_GETTIMEOFDAY_OR_LEGACY_UPTIME => {
            if a1 != 0 {
                handle_sys_gettimeofday(a1)
            } else {
                pit::uptime_secs() as i64
            }
        }
        SYS_GETRLIMIT => {
            if a2 != 0 && verify_user_range(a2, 16, 16) {
                unsafe {
                    *(a2 as *mut u64) = 64 * 1024 * 1024;
                    *((a2 + 8) as *mut u64) = 64 * 1024 * 1024;
                }
            }
            0
        }
        SYS_SYSINFO => {
            if !verify_user_range(a1, 112, 112) {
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
                rt.fs_base = a2;
                unsafe { wrmsr(IA32_FS_BASE, a2) };
                0
            }
            ARCH_GET_FS => {
                if !verify_user_range(a2, 8, 8) {
                    return EFAULT;
                }
                unsafe { *(a2 as *mut u64) = rt.fs_base };
                0
            }
            _ => EINVAL,
        },
        SYS_FUTEX => handle_sys_futex(rt, a1, a2, a3 as u32),
        SYS_SCHED_GETAFFINITY => {
            if a2 < 8 || !verify_user_range(a3, 8, 4096) {
                return EINVAL;
            }
            unsafe {
                write_bytes(a3 as *mut u8, 0, (a2 as usize).min(64));
                *(a3 as *mut u64) = 1u64;
            }
            8
        }
        SYS_CLOCK_GETTIME => handle_sys_clock_gettime(a1, a2),
        SYS_PRLIMIT64 => {
            if a4 != 0 && verify_user_range(a4, 16, 16) {
                unsafe {
                    *(a4 as *mut u64) = 8 * 1024 * 1024;
                    *((a4 + 8) as *mut u64) = 8 * 1024 * 1024;
                }
            }
            0
        }
        SYS_GETRANDOM => {
            let n = a2.min(4096);
            if !verify_user_range(a1, n, 4096) {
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
        SYS_EXIT | SYS_EXIT_GROUP => {
            if crate::user::r3sched::is_active() {
                crate::user::r3sched::on_active_task_exit(a1 as i64);
            }
            unsafe { syscall_return_to_kernel(a1 as i64) }
        }
        SYS_TKILL | SYS_TGKILL => {
            if crate::user::r3sched::is_active() {
                crate::user::r3sched::on_active_task_exit(-6);
            }
            unsafe { syscall_return_to_kernel(-6) }
        }
        SYS_STATX | SYS_RSEQ => ENOSYS,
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

/// Enters CPL=3 user mode with nestable per-depth syscall stacks, full POSIX IPC pipes, and TCC `app_id`.
#[allow(clippy::too_many_arguments)]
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
