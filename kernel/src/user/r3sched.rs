//! Hardware-Timer Preemptive Ring-3 Multi-Process Scheduler (`user/r3sched.rs`).
//!
//! Runs multiple isolated Ring-3 ELF64 processes concurrently under true involuntary
//! PIT IRQ0 (100 Hz) hardware timer preemption: saves/restores all 15 GPRs, RIP/RSP/RFLAGS,
//! per-process `CR3` page tables, `IA32_FS_BASE`, and 512-byte `FXSAVE`/`FXRSTOR` SSE/x87 state
//! directly inside the Ring-3 interrupt frame before `iretq`.

use alloc::boxed::Box;
use alloc::string::String;
use alloc::vec::Vec;
use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use crate::arch::gdt;
use crate::arch::idt::InterruptFrame;
use crate::arch::syscall::{self, SandboxPolicy, UserRuntime};
use crate::auth;
use crate::mem::vmm::{self, UserAddressSpace};
use crate::serial_println;
use crate::user::elf;
use crate::user::proc;

const DEFAULT_QUANTUM_TICKS: u64 = 2; // 20 ms hardware slice at 100 Hz PIT

#[repr(C, align(16))]
struct FxSaveArea([u8; 512]);

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct SavedUserRegs {
    r15: u64,
    r14: u64,
    r13: u64,
    r12: u64,
    r11: u64,
    r10: u64,
    r9: u64,
    r8: u64,
    rbp: u64,
    rdi: u64,
    rsi: u64,
    rdx: u64,
    rcx: u64,
    rbx: u64,
    rax: u64,
    rip: u64,
    cs: u64,
    rflags: u64,
    rsp: u64,
    ss: u64,
}

impl SavedUserRegs {
    fn from_entry(rip: u64, rsp: u64) -> Self {
        Self {
            rip,
            cs: gdt::USER_CS as u64,
            rflags: 0x202, // IF=1 so hardware timer IRQ0 preempts Ring-3 involuntarily
            rsp,
            ss: gdt::USER_DS as u64,
            ..Self::default()
        }
    }

    fn save_from_frame(&mut self, f: &InterruptFrame) {
        self.r15 = f.r15;
        self.r14 = f.r14;
        self.r13 = f.r13;
        self.r12 = f.r12;
        self.r11 = f.r11;
        self.r10 = f.r10;
        self.r9 = f.r9;
        self.r8 = f.r8;
        self.rbp = f.rbp;
        self.rdi = f.rdi;
        self.rsi = f.rsi;
        self.rdx = f.rdx;
        self.rcx = f.rcx;
        self.rbx = f.rbx;
        self.rax = f.rax;
        self.rip = f.rip;
        self.cs = f.cs;
        self.rflags = f.rflags;
        self.rsp = f.rsp;
        self.ss = f.ss;
    }

    fn restore_to_frame(&self, f: &mut InterruptFrame) {
        f.r15 = self.r15;
        f.r14 = self.r14;
        f.r13 = self.r13;
        f.r12 = self.r12;
        f.r11 = self.r11;
        f.r10 = self.r10;
        f.r9 = self.r9;
        f.r8 = self.r8;
        f.rbp = self.rbp;
        f.rdi = self.rdi;
        f.rsi = self.rsi;
        f.rdx = self.rdx;
        f.rcx = self.rcx;
        f.rbx = self.rbx;
        f.rax = self.rax;
        f.rip = self.rip;
        f.cs = self.cs;
        f.rflags = self.rflags;
        f.rsp = self.rsp;
        f.ss = self.ss;
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum R3State {
    Ready,
    Running,
    Exited,
}

struct PreemptTask {
    pid: u32,
    state: R3State,
    exit_code: i64,
    quantum_left: u64,
    quantum_max: u64,
    preemptions: u64,
    ticks_used: u64,
    regs: Box<SavedUserRegs>,
    fx: Box<FxSaveArea>,
    user_space: Box<UserAddressSpace>,
    runtime: Box<UserRuntime>,
    finished_stdout: String,
}

struct R3SchedState {
    tasks: Vec<PreemptTask>,
    current: usize,
    batch_preemptions: u64,
}

struct R3Cell(UnsafeCell<Option<R3SchedState>>);
unsafe impl Sync for R3Cell {}

static R3_STATE: R3Cell = R3Cell(UnsafeCell::new(None));
static R3_ACTIVE: AtomicBool = AtomicBool::new(false);
static TOTAL_R3_PREEMPTIONS: AtomicU64 = AtomicU64::new(0);
static TOTAL_R3_TASKS: AtomicU64 = AtomicU64::new(0);

/// Public outcome for one process executed inside a hardware-preemptive Ring-3 batch.
pub struct PreemptTaskResult {
    pub pid: u32,
    pub exit_code: i64,
    pub preemptions: u64,
    pub ticks_used: u64,
    pub stdout: String,
}

/// Summary statistics for the Ring-3 preemptive scheduler.
#[derive(Clone, Copy)]
pub struct R3SchedStats {
    pub total_preemptions: u64,
    pub total_tasks: u64,
    pub quantum_ms: u64,
}

pub fn stats() -> R3SchedStats {
    R3SchedStats {
        total_preemptions: TOTAL_R3_PREEMPTIONS.load(Ordering::Acquire),
        total_tasks: TOTAL_R3_TASKS.load(Ordering::Acquire),
        quantum_ms: DEFAULT_QUANTUM_TICKS * 10,
    }
}

#[inline]
pub fn is_active() -> bool {
    R3_ACTIVE.load(Ordering::Acquire)
}

/// Called from IDT vector 32 (PIT IRQ0, 100 Hz) when interrupting Ring-3 (`(frame.cs & 3) == 3`).
/// Performs true involuntary context switching across isolated Ring-3 `CR3` address spaces.
pub fn on_timer_irq(frame: &mut InterruptFrame) {
    if !R3_ACTIVE.load(Ordering::Acquire) {
        return;
    }
    let st = unsafe {
        match &mut *R3_STATE.0.get() {
            Some(s) => s,
            None => return,
        }
    };
    let n = st.tasks.len();
    if n <= 1 || st.current >= n {
        return;
    }

    let cur_idx = st.current;
    st.tasks[cur_idx].ticks_used = st.tasks[cur_idx].ticks_used.saturating_add(1);
    if st.tasks[cur_idx].quantum_left > 1 {
        st.tasks[cur_idx].quantum_left -= 1;
        return;
    }

    // Find next Ready Ring-3 task in round-robin order
    let mut next_idx = None;
    for off in 1..n {
        let cand = (cur_idx + off) % n;
        if st.tasks[cand].state == R3State::Ready {
            next_idx = Some(cand);
            break;
        }
    }
    let Some(next) = next_idx else {
        st.tasks[cur_idx].quantum_left = st.tasks[cur_idx].quantum_max;
        return;
    };

    // Save current Ring-3 CPU + SSE + FS_BASE state
    {
        let cur = &mut st.tasks[cur_idx];
        cur.regs.save_from_frame(frame);
        unsafe { syscall::fx_save(cur.fx.0.as_mut_ptr()) };
        cur.runtime.fs_base = syscall::read_fs_base();
        cur.state = R3State::Ready;
        cur.preemptions = cur.preemptions.saturating_add(1);
    }

    // Activate next Ring-3 task's CR3, FS_BASE, SSE state, UserRuntime pointer, and InterruptFrame
    st.current = next;
    st.batch_preemptions = st.batch_preemptions.saturating_add(1);
    TOTAL_R3_PREEMPTIONS.fetch_add(1, Ordering::Relaxed);

    let nxt = &mut st.tasks[next];
    nxt.state = R3State::Running;
    nxt.quantum_left = nxt.quantum_max;
    let next_cr3 = nxt.user_space.pml4_phys();
    let next_fs = nxt.runtime.fs_base;
    let next_rt_ptr: *mut UserRuntime = &mut *nxt.runtime;
    syscall::set_active_runtime_ptr(next_rt_ptr);
    unsafe {
        vmm::write_cr3(next_cr3);
        syscall::fx_restore(nxt.fx.0.as_ptr());
    }
    syscall::write_fs_base(next_fs);
    nxt.regs.restore_to_frame(frame);
}

/// Called when the active Ring-3 task executes `SYS_EXIT`/`SYS_EXIT_GROUP` or faults while `r3sched` is active.
pub fn on_active_task_exit(code: i64) -> ! {
    let st = unsafe {
        match &mut *R3_STATE.0.get() {
            Some(s) => s,
            None => syscall::return_to_kernel_from_r3(code),
        }
    };
    let cur_idx = st.current;
    if cur_idx < st.tasks.len() {
        let cur = &mut st.tasks[cur_idx];
        cur.state = R3State::Exited;
        cur.exit_code = code;
        cur.finished_stdout = cur.runtime.finish_and_take_stdout();
        proc::mark_exit(cur.pid, code, &cur.finished_stdout);
    }

    // Switch immediately to the next remaining Ready task if any exist
    let n = st.tasks.len();
    for off in 1..=n {
        let cand = (cur_idx + off) % n;
        if st.tasks[cand].state == R3State::Ready {
            st.current = cand;
            let nxt = &mut st.tasks[cand];
            nxt.state = R3State::Running;
            nxt.quantum_left = nxt.quantum_max;
            let next_cr3 = nxt.user_space.pml4_phys();
            let next_fs = nxt.runtime.fs_base;
            let next_rt_ptr: *mut UserRuntime = &mut *nxt.runtime;
            let regs_ptr = (&*nxt.regs as *const SavedUserRegs) as u64;
            let fx_ptr = nxt.fx.0.as_ptr() as u64;
            syscall::set_active_runtime_ptr(next_rt_ptr);
            syscall::write_fs_base(next_fs);
            unsafe { syscall::resume_r3_task(regs_ptr, next_cr3, fx_ptr) }
        }
    }

    // All concurrent Ring-3 tasks completed! Return cleanly to kernel caller.
    R3_ACTIVE.store(false, Ordering::Release);
    unsafe { syscall::return_to_kernel_from_r3(0) }
}

/// Launches `specs` concurrently as separate Ring-3 ELF64 processes under real hardware PIT preemption.
pub fn run_concurrent_batch(
    specs: &[(&[u8], &[&str])],
    policy: SandboxPolicy,
    log_stdout: bool,
) -> Result<(Vec<PreemptTaskResult>, u64), &'static str> {
    if specs.is_empty() {
        return Err("No Ring-3 tasks specified");
    }
    if R3_ACTIVE.load(Ordering::Acquire) {
        return Err("Ring-3 preemptive scheduler already active");
    }

    let cur_user = auth::current_user();
    let mut tasks = Vec::with_capacity(specs.len());

    for &(elf_bytes, args) in specs {
        let prog = args.first().copied().unwrap_or("wmos-r3");
        let pid = proc::register_start(1, prog);
        let mut prepared = elf::prepare_elf(elf_bytes, args)?;
        let us_ptr: *mut UserAddressSpace = &mut *prepared.user_space;
        let runtime = Box::new(UserRuntime::new_for_process(
            pid,
            1,
            cur_user.uid,
            cur_user.gid,
            us_ptr,
            prepared.brk_base,
            &[],
            log_stdout,
        ));
        let mut fx = Box::new(FxSaveArea([0u8; 512]));
        syscall::init_fx_state(fx.0.as_mut_ptr());
        let regs = Box::new(SavedUserRegs::from_entry(prepared.entry, prepared.user_rsp));

        tasks.push(PreemptTask {
            pid,
            state: R3State::Ready,
            exit_code: 0,
            quantum_left: DEFAULT_QUANTUM_TICKS,
            quantum_max: DEFAULT_QUANTUM_TICKS,
            preemptions: 0,
            ticks_used: 0,
            regs,
            fx,
            user_space: prepared.user_space,
            runtime,
            finished_stdout: String::new(),
        });
        TOTAL_R3_TASKS.fetch_add(1, Ordering::Relaxed);
    }

    let saved = syscall::begin_r3_sched_context(policy)?;
    tasks[0].state = R3State::Running;
    let first_cr3 = tasks[0].user_space.pml4_phys();
    let first_regs_ptr = (&*tasks[0].regs as *const SavedUserRegs) as u64;
    let first_fx_ptr = tasks[0].fx.0.as_ptr() as u64;
    let first_rt_ptr: *mut UserRuntime = &mut *tasks[0].runtime;

    unsafe {
        *R3_STATE.0.get() = Some(R3SchedState {
            tasks,
            current: 0,
            batch_preemptions: 0,
        });
    }
    syscall::set_active_runtime_ptr(first_rt_ptr);
    R3_ACTIVE.store(true, Ordering::Release);

    let _ = unsafe { syscall::enter_r3_sched(first_regs_ptr, first_cr3, first_fx_ptr) };

    R3_ACTIVE.store(false, Ordering::Release);
    let finished_state = unsafe { (*R3_STATE.0.get()).take() };
    syscall::end_r3_sched_context(saved);

    let mut results = Vec::new();
    let mut batch_preempts = 0u64;
    if let Some(st) = finished_state {
        batch_preempts = st.batch_preemptions;
        for t in st.tasks {
            results.push(PreemptTaskResult {
                pid: t.pid,
                exit_code: t.exit_code,
                preemptions: t.preemptions,
                ticks_used: t.ticks_used,
                stdout: t.finished_stdout,
            });
        }
    }

    serial_println!(
        "[wmos] r3 preempt batch ok tasks={} preemptions={} quantum_ms={}",
        results.len(),
        batch_preempts,
        DEFAULT_QUANTUM_TICKS * 10
    );
    Ok((results, batch_preempts))
}
