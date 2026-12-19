//! Priority-weighted preemptive & cooperative kernel task scheduler with hardware timer quanta and watchdog.

pub mod launchd;

use alloc::boxed::Box;
use alloc::vec;
use alloc::vec::Vec;
use core::arch::{asm, global_asm};
use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use crate::arch::{cpu, pit};

const TASK_STACK_SIZE: usize = 16 * 1024;

/// Priority class assigned to a kernel task (determines hardware timer preemption quantum).
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum TaskPriority {
    Critical,
    Normal,
    Idle,
}

impl TaskPriority {
    const fn quantum_ticks(self) -> u64 {
        match self {
            Self::Critical => 6, // 60 ms slice at 100 Hz PIT
            Self::Normal => 3,   // 30 ms slice
            Self::Idle => 1,     // 10 ms slice
        }
    }
}

/// Scheduling state of a kernel task.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum TaskState {
    Ready,
    Running,
}

/// Snapshot metadata for a kernel task.
#[derive(Clone, Copy)]
pub struct TaskInfo {
    pub id: usize,
    pub name: &'static str,
    pub priority: TaskPriority,
    pub state: TaskState,
    pub switches: u64,
    pub ticks: u64,
}

/// Hardware timer preemption statistics.
#[derive(Clone, Copy)]
pub struct PreemptStats {
    pub enabled: bool,
    pub preemptions: u64,
    pub total_switches: u64,
    pub quantum_ms: u64,
}

/// Software watchdog health counters updated by the main desktop loop.
#[derive(Clone, Copy)]
pub struct WdtStats {
    pub kicks: u64,
    pub last_tick: u64,
    pub healthy: bool,
}

struct TaskControlBlock {
    id: usize,
    name: &'static str,
    priority: TaskPriority,
    state: TaskState,
    rsp: u64,
    switches: u64,
    ticks: u64,
    quantum_left: u64,
    _stack: Option<Box<[u8]>>,
}

struct SchedulerInner {
    tasks: Vec<TaskControlBlock>,
    current: usize,
}

struct SchedLock {
    locked: AtomicBool,
    inner: UnsafeCell<Option<SchedulerInner>>,
}

unsafe impl Sync for SchedLock {}

static SCHED: SchedLock = SchedLock {
    locked: AtomicBool::new(false),
    inner: UnsafeCell::new(None),
};

static TOTAL_SWITCHES: AtomicU64 = AtomicU64::new(0);
static PREEMPT_SWITCHES: AtomicU64 = AtomicU64::new(0);
static PREEMPT_ENABLED: AtomicBool = AtomicBool::new(false);
static WDT_KICKS: AtomicU64 = AtomicU64::new(0);
static WDT_LAST_TICK: AtomicU64 = AtomicU64::new(0);

global_asm!(
    r#"
.section .text,"ax",@progbits

.global switch_context
switch_context:
    push rbp
    push rbx
    push r12
    push r13
    push r14
    push r15
    mov [rdi], rsp
    mov rsp, rsi
    pop r15
    pop r14
    pop r13
    pop r12
    pop rbx
    pop rbp
    ret

.global task_trampoline
task_trampoline:
    call r12
1:
    hlt
    jmp 1b
"#
);

extern "C" {
    fn switch_context(old_rsp: *mut u64, new_rsp: u64);
    fn task_trampoline();
}

#[inline]
fn save_if_and_cli() -> bool {
    let rflags: u64;
    unsafe {
        asm!("pushfq", "pop {}", out(reg) rflags, options(nomem, preserves_flags));
    }
    cpu::cli();
    (rflags & 0x200) != 0
}

#[inline]
fn acquire_raw() {
    while SCHED
        .locked
        .compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed)
        .is_err()
    {
        core::hint::spin_loop();
    }
}

#[inline]
fn release_raw() {
    SCHED.locked.store(false, Ordering::Release);
}

fn spawn_task(
    id: usize,
    name: &'static str,
    priority: TaskPriority,
    entry: extern "C" fn() -> !,
) -> TaskControlBlock {
    let mut stack = vec![0u8; TASK_STACK_SIZE].into_boxed_slice();
    let base = stack.as_mut_ptr() as usize;
    let top = (base + TASK_STACK_SIZE) & !0xF;

    unsafe {
        let top_ptr = top as *mut u64;
        top_ptr.sub(1).write(task_trampoline as *const () as usize as u64);
        top_ptr.sub(2).write(0);
        top_ptr.sub(3).write(0);
        top_ptr.sub(4).write(entry as *const () as usize as u64);
        top_ptr.sub(5).write(0);
        top_ptr.sub(6).write(0);
        top_ptr.sub(7).write(0);
    }

    TaskControlBlock {
        id,
        name,
        priority,
        state: TaskState::Ready,
        rsp: (top - 7 * 8) as u64,
        switches: 0,
        ticks: 0,
        quantum_left: priority.quantum_ticks(),
        _stack: Some(stack),
    }
}

extern "C" fn sys_monitor_task() -> ! {
    loop {
        yield_now();
    }
}

extern "C" fn idle_worker_task() -> ! {
    loop {
        yield_now();
    }
}

/// Initializes the priority-weighted 3-task scheduler and performs 2 initial verification yields.
pub fn init() {
    let saved_if = save_if_and_cli();
    acquire_raw();

    let tasks = vec![
        TaskControlBlock {
            id: 0,
            name: "desktop-ui",
            priority: TaskPriority::Critical,
            state: TaskState::Running,
            rsp: 0,
            switches: 0,
            ticks: 0,
            quantum_left: TaskPriority::Critical.quantum_ticks(),
            _stack: None,
        },
        spawn_task(1, "sys-monitor", TaskPriority::Normal, sys_monitor_task),
        spawn_task(2, "idle-worker", TaskPriority::Idle, idle_worker_task),
    ];

    unsafe {
        *SCHED.inner.get() = Some(SchedulerInner { tasks, current: 0 });
    }
    TOTAL_SWITCHES.store(0, Ordering::Release);
    PREEMPT_SWITCHES.store(0, Ordering::Release);
    PREEMPT_ENABLED.store(false, Ordering::Release);

    release_raw();
    if saved_if {
        cpu::sti();
    }

    yield_now();
    yield_now();
}

/// Enables or disables hardware PIT IRQ0 preemptive context switching.
pub fn set_preempt_enabled(enabled: bool) {
    PREEMPT_ENABLED.store(enabled, Ordering::Release);
}

/// Called from PIT IRQ0 (Vector `32`) after PIC EOI to account ticks and perform safe Ring-0 preemption.
pub fn on_timer_irq(interrupted_ring0: bool) {
    if !interrupted_ring0 || !PREEMPT_ENABLED.load(Ordering::Acquire) {
        return;
    }
    if SCHED
        .locked
        .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
        .is_err()
    {
        return;
    }

    let transition = unsafe {
        match &mut *SCHED.inner.get() {
            Some(inner) if inner.tasks.len() >= 2 => {
                let cur = inner.current;
                inner.tasks[cur].ticks = inner.tasks[cur].ticks.saturating_add(1);
                if inner.tasks[cur].quantum_left > 1 {
                    inner.tasks[cur].quantum_left -= 1;
                    None
                } else {
                    let next = (cur + 1) % inner.tasks.len();
                    inner.tasks[cur].quantum_left = inner.tasks[cur].priority.quantum_ticks();
                    inner.tasks[cur].state = TaskState::Ready;
                    inner.tasks[next].state = TaskState::Running;
                    inner.tasks[next].quantum_left = inner.tasks[next].priority.quantum_ticks();
                    inner.tasks[next].switches = inner.tasks[next].switches.saturating_add(1);
                    inner.current = next;

                    TOTAL_SWITCHES.fetch_add(1, Ordering::Relaxed);
                    PREEMPT_SWITCHES.fetch_add(1, Ordering::Relaxed);

                    let old_rsp_ptr = core::ptr::addr_of_mut!(inner.tasks[cur].rsp);
                    let new_rsp = inner.tasks[next].rsp;
                    Some((old_rsp_ptr, new_rsp))
                }
            }
            _ => None,
        }
    };

    release_raw();

    if let Some((old_rsp_ptr, new_rsp)) = transition {
        unsafe {
            switch_context(old_rsp_ptr, new_rsp);
        }
    }
}

/// Cooperatively yields the CPU to the next ready kernel task in round-robin order.
pub fn yield_now() {
    let saved_if = save_if_and_cli();
    acquire_raw();

    let transition = unsafe {
        match &mut *SCHED.inner.get() {
            Some(inner) if inner.tasks.len() >= 2 => {
                let cur = inner.current;
                let next = (cur + 1) % inner.tasks.len();

                inner.tasks[cur].ticks = inner.tasks[cur].ticks.saturating_add(1);
                inner.tasks[cur].quantum_left = inner.tasks[cur].priority.quantum_ticks();
                inner.tasks[cur].state = TaskState::Ready;
                inner.tasks[next].state = TaskState::Running;
                inner.tasks[next].quantum_left = inner.tasks[next].priority.quantum_ticks();
                inner.tasks[next].switches = inner.tasks[next].switches.saturating_add(1);
                inner.current = next;

                TOTAL_SWITCHES.fetch_add(1, Ordering::Relaxed);

                let old_rsp_ptr = core::ptr::addr_of_mut!(inner.tasks[cur].rsp);
                let new_rsp = inner.tasks[next].rsp;
                Some((old_rsp_ptr, new_rsp))
            }
            _ => None,
        }
    };

    release_raw();

    if let Some((old_rsp_ptr, new_rsp)) = transition {
        unsafe {
            switch_context(old_rsp_ptr, new_rsp);
        }
    }

    if saved_if {
        cpu::sti();
    }
}

/// Returns a snapshot list of all kernel tasks.
pub fn list() -> Vec<TaskInfo> {
    let saved_if = save_if_and_cli();
    acquire_raw();

    let out = unsafe {
        match &*SCHED.inner.get() {
            Some(inner) => inner
                .tasks
                .iter()
                .map(|t| TaskInfo {
                    id: t.id,
                    name: t.name,
                    priority: t.priority,
                    state: t.state,
                    switches: t.switches,
                    ticks: t.ticks,
                })
                .collect(),
            None => Vec::new(),
        }
    };

    release_raw();
    if saved_if {
        cpu::sti();
    }
    out
}

/// Returns current hardware timer preemption metrics.
pub fn preempt_stats() -> PreemptStats {
    PreemptStats {
        enabled: PREEMPT_ENABLED.load(Ordering::Acquire),
        preemptions: PREEMPT_SWITCHES.load(Ordering::Acquire),
        total_switches: TOTAL_SWITCHES.load(Ordering::Acquire),
        quantum_ms: TaskPriority::Critical.quantum_ticks() * 10,
    }
}

/// Returns the cumulative number of context switches since scheduler init.
#[inline]
pub fn total_switches() -> u64 {
    TOTAL_SWITCHES.load(Ordering::Acquire)
}

/// Kicks the software watchdog timer from the active event loop.
#[inline]
pub fn wdt_kick() {
    WDT_LAST_TICK.store(pit::ticks(), Ordering::Release);
    WDT_KICKS.fetch_add(1, Ordering::Relaxed);
}

/// Returns the current software watchdog health status.
#[inline]
pub fn wdt_stats() -> WdtStats {
    let kicks = WDT_KICKS.load(Ordering::Acquire);
    let last_tick = WDT_LAST_TICK.load(Ordering::Acquire);
    let healthy = kicks > 0 && pit::ticks().wrapping_sub(last_tick) < 500;
    WdtStats {
        kicks,
        last_tick,
        healthy,
    }
}
