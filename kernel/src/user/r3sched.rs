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

use crate::arch::cpu::{self, Ring3FxSaveArea};
use crate::arch::gdt;
use crate::arch::idt::InterruptFrame;
use crate::arch::syscall::{self, SandboxPolicy, UserRuntime};
use crate::auth;
use crate::mem::vmm::{self, UserAddressSpace};
use crate::serial_println;
use crate::user::elf;
use crate::user::proc;

const DEFAULT_QUANTUM_TICKS: u64 = 2; // 20 ms hardware slice at 100 Hz PIT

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
    fx: Box<Ring3FxSaveArea>,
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
        cpu::fxsave64_to(&mut cur.fx);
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
    }
    cpu::fxrstor64_from(&nxt.fx);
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
        proc::save_fx_state(cur.pid, &cur.fx);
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
    let _ = cpu::enable_user_fxsave_sse();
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
        let mut fx = Box::new(Ring3FxSaveArea::default_user_state());
        syscall::init_fx_state(fx.0.as_mut_ptr());
        let _ = proc::reset_fx_state(pid);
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

#[allow(dead_code)]
fn verify_musl_pt_interp_resolution() -> bool {
    let Some(musl_so) = crate::user::wayland_sysroot::resolve_sysroot_so("ld-musl-x86_64.so.1")
    else {
        return false;
    };
    if musl_so.len() < 64 || &musl_so[0..4] != b"\x7FELF" || musl_so[4] != 2 || musl_so[5] != 1 {
        return false;
    }

    // Minimal valid ELF64 header + single PT_INTERP program header referencing musl dynamic linker.
    const INTERP_BYTES: &[u8] = b"/lib/ld-musl-x86_64.so.1\0";
    let mut probe = [0u8; 160];
    probe[0..4].copy_from_slice(b"\x7FELF");
    probe[4] = 2; // ELFCLASS64
    probe[5] = 1; // ELFDATA2LSB
    probe[6] = 1; // EV_CURRENT
    probe[16..18].copy_from_slice(&3u16.to_le_bytes()); // ET_DYN
    probe[18..20].copy_from_slice(&62u16.to_le_bytes()); // EM_X86_64
    probe[32..40].copy_from_slice(&64u64.to_le_bytes()); // e_phoff = 64
    probe[52..54].copy_from_slice(&64u16.to_le_bytes()); // e_ehsize = 64
    probe[54..56].copy_from_slice(&56u16.to_le_bytes()); // e_phentsize = 56
    probe[56..58].copy_from_slice(&1u16.to_le_bytes()); // e_phnum = 1
    // Phdr[0]: PT_INTERP at file offset 120
    probe[64..68].copy_from_slice(&elf::PT_INTERP.to_le_bytes());
    probe[68..72].copy_from_slice(&4u32.to_le_bytes()); // PF_R
    probe[72..80].copy_from_slice(&120u64.to_le_bytes()); // p_offset
    probe[96..104].copy_from_slice(&(INTERP_BYTES.len() as u64).to_le_bytes()); // p_filesz
    probe[104..112].copy_from_slice(&(INTERP_BYTES.len() as u64).to_le_bytes()); // p_memsz
    probe[120..120 + INTERP_BYTES.len()].copy_from_slice(INTERP_BYTES);

    matches!(
        elf::extract_pt_interp(&probe),
        Ok(Some(ref path)) if path == "/lib/ld-musl-x86_64.so.1"
    )
}

/// Boot self-test (`v86.0.0` H1) verifying 16-byte-aligned Ring-3 `FXSAVE64`/`FXRSTOR64`
/// default state, live hardware `XMM0`/`XMM1` isolation between two simulated thread contexts,
/// and `musl 1.2.5` `PT_INTERP` sysroot resolution (`ld-musl-x86_64.so.1`).
#[allow(dead_code)]
pub fn ring3_fxsave_musl_v85_selftest() -> bool {
    if !cpu::enable_user_fxsave_sse() {
        return false;
    }

    let mut def = Ring3FxSaveArea::default_user_state();
    let aligned_ok = ((def.0.as_ptr() as usize) & 0xF) == 0;
    let defaults_ok = def.fcw() == 0x037F && def.mxcsr() == 0x1F80;
    let bounds_ok = def.get_xmm_u128(16).is_none() && !def.set_xmm_u128(16, 0);
    if !aligned_ok || !defaults_ok || !bounds_ok {
        return false;
    }

    const PAT_A0: u128 = 0x1122_3344_5566_7788_99AA_BBCC_DDEE_FF01;
    const PAT_A1: u128 = 0x0123_4567_89AB_CDEF_FEDC_BA98_7654_3210;
    const PAT_B0: u128 = 0xAABB_CCDD_EEFF_0011_2233_4455_6677_8899;
    const PAT_B1: u128 = 0xDECA_FBAD_CAFE_BABE_1357_9BDF_2468_ACE0;

    let mut ctx_a = Ring3FxSaveArea::default_user_state();
    let mut ctx_b = Ring3FxSaveArea::default_user_state();
    if !ctx_a.set_xmm_u128(0, PAT_A0)
        || !ctx_a.set_xmm_u128(1, PAT_A1)
        || !ctx_b.set_xmm_u128(0, PAT_B0)
        || !ctx_b.set_xmm_u128(1, PAT_B1)
    {
        return false;
    }

    let mut saved_caller = Ring3FxSaveArea::default_user_state();
    let mut out_a = Ring3FxSaveArea::default_user_state();
    let mut out_b = Ring3FxSaveArea::default_user_state();
    let mut out_a2 = Ring3FxSaveArea::default_user_state();

    // Preserve caller hardware XMM/x87/MXCSR state across the live round-trip isolation check.
    cpu::fxsave64_to(&mut saved_caller);
    cpu::fxrstor64_from(&ctx_a);
    cpu::fxsave64_to(&mut out_a);
    cpu::fxrstor64_from(&ctx_b);
    cpu::fxsave64_to(&mut out_b);
    cpu::fxrstor64_from(&out_a);
    cpu::fxsave64_to(&mut out_a2);
    cpu::fxrstor64_from(&saved_caller);

    let xmm_ok = out_a.get_xmm_u128(0) == Some(PAT_A0)
        && out_a.get_xmm_u128(1) == Some(PAT_A1)
        && out_b.get_xmm_u128(0) == Some(PAT_B0)
        && out_b.get_xmm_u128(1) == Some(PAT_B1)
        && out_a2.get_xmm_u128(0) == Some(PAT_A0)
        && out_a2.get_xmm_u128(1) == Some(PAT_A1)
        && out_a.get_xmm_u128(0) != out_b.get_xmm_u128(0);
    if !xmm_ok {
        return false;
    }

    if !verify_musl_pt_interp_resolution() {
        return false;
    }

    serial_println!(
        "[wmos] ring3_fxsave_v85 selftest ok fxsave64_ctx=ok xmm_isolation=ok musl_pt_interp=ok"
    );
    true
}
